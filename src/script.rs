//! User plugins written in Rhai (an embedded, sandboxed scripting language in pure Rust).
//!
//! `data/scripts/hello.rhai` becomes the command `.hello`. No recompiling needed.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine as _;
use base64::prelude::{BASE64_STANDARD as STANDARD, BASE64_STANDARD_NO_PAD as STANDARD_NO_PAD};
use rhai::module_resolvers::DummyModuleResolver;
use rhai::{AST, Array, Dynamic, Engine, EvalAltResult, Map, Scope};

use tokio::sync::{mpsc, oneshot};

use crate::store::Store;

const NS: &str = "script";

struct Script {
    ast: AST,
    help: String,
    /// Hosts it may reach, from a line such as `//! internet: api.example.com`.
    hosts: Vec<String>,
}

/// What a running script asks of the bot. The script waits for the answer on its own thread.
#[derive(Debug)]
pub enum Ask {
    Edit(Output),
    Sleep(u64),
    /// An address, its query, and an error status whose body is wanted as well. The answer is the
    /// body.
    Get(String, Vec<(String, String)>, Option<u16>),
}

pub type Request = (Ask, oneshot::Sender<Result<String, String>>);
type Fail = Box<EvalAltResult>;

thread_local! {
    /// The way to the bot, while a script runs on this thread.
    static BOT: RefCell<Option<mpsc::Sender<Request>>> = const { RefCell::new(None) };
}

fn ask(what: Ask) -> Result<String, Fail> {
    let bot = BOT
        .with_borrow(Clone::clone)
        .ok_or("fungsi ini hanya bisa dipakai di skrip yang terpasang")?;
    let (tx, rx) = oneshot::channel();
    // The other side disappears when the command is cancelled, which ends the script here.
    bot.blocking_send((what, tx)).map_err(|_| "dibatalkan")?;
    Ok(rx.blocking_recv().map_err(|_| "dibatalkan")??)
}

fn get(url: &str, query: Map) -> Result<String, Fail> {
    get_also(url, query, None)
}

fn get_also(url: &str, query: Map, status: Option<u16>) -> Result<String, Fail> {
    let query = query.into_iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    ask(Ask::Get(url.into(), query, status))
}

fn json(text: &str) -> Result<Dynamic, Fail> {
    serde_json::from_str(text).map_err(|_| "jawaban server bukan JSON".into())
}

/// A plain host name: no scheme, port, or number that could be an address on the local network.
fn valid_host(h: &str) -> bool {
    let last = h.rsplit('.').next().unwrap_or_default();
    h.contains('.')
        && h.split('.')
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
        && last.starts_with(|c: char| c.is_ascii_alphabetic())
        && !["local", "localhost", "internal", "lan", "home"].contains(&last)
}

fn hosts(src: &str) -> Result<Vec<String>> {
    let mut out = vec![];
    for line in src.lines().filter_map(|l| l.trim().strip_prefix("//!")) {
        let Some(list) = line.trim().strip_prefix("internet:") else { continue };
        for h in list.split(',').map(|h| h.trim().to_lowercase()) {
            if !valid_host(&h) {
                bail!(
                    "alamat internet tidak valid: \"{h}\". Tulis nama situsnya saja, seperti api.contoh.com"
                );
            }
            out.push(h);
        }
    }
    Ok(out)
}

type Loaded = BTreeMap<String, Arc<Script>>;

pub struct Scripts {
    dir: PathBuf,
    engine: Arc<Engine>,
    loaded: RwLock<Loaded>,
}

/// What a script wants to happen.
#[derive(Debug, PartialEq)]
pub struct Output {
    pub text: String,
    pub html: bool,
}

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

fn engine(store: Arc<Store>, zone: jiff::tz::TimeZone) -> Engine {
    let mut e = Engine::new();
    // Bounded work and memory: a runaway script ends with an error instead of hanging the bot.
    e.set_max_operations(5_000_000);
    e.set_max_call_levels(48);
    // The defaults differ between debug and release builds.
    e.set_max_expr_depths(64, 32);
    e.set_max_string_size(256 * 1024);
    e.set_max_array_size(20_000);
    e.set_max_map_size(20_000);
    // No `import`, so scripts cannot read files.
    e.set_module_resolver(DummyModuleResolver::new());
    e.on_print(|s| tracing::info!(target: "script", "{s}"));
    e.on_debug(|s, _, _| tracing::debug!(target: "script", "{s}"));

    e.register_fn("now", || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0)
    });
    e.register_fn("rand", |lo: i64, hi: i64| if lo < hi { fastrand::i64(lo..=hi) } else { lo });
    e.register_fn("esc", |s: &str| crate::util::esc(s));
    e.register_fn("date", move |format: &str| -> Result<String, Fail> {
        let now = jiff::Zoned::now().with_time_zone(zone.clone());
        jiff::fmt::strtime::format(format, &now).map_err(|e| e.to_string().into())
    });
    e.register_fn("to_char", |n: i64| -> Result<char, Fail> {
        u32::try_from(n).ok().and_then(char::from_u32).ok_or_else(|| "bukan kode huruf".into())
    });
    // Unlike `parse_int`, no error: () for anything that is not a number.
    e.register_fn("number", |s: &str| -> Dynamic {
        s.trim().parse::<i64>().map_or(Dynamic::UNIT, Dynamic::from)
    });
    e.register_fn("split_first", |s: &str| -> Array {
        let (a, b) = crate::ctx::split_first(s);
        vec![a.into(), b.into()]
    });
    let text = |b: Vec<u8>| String::from_utf8(b).map_err(|_| Fail::from("hasilnya bukan teks"));
    e.register_fn("b64", |s: &str| STANDARD.encode(s));
    e.register_fn("unb64", move |s: &str| -> Result<String, Fail> {
        // Also the form for links, and without the signs at the end.
        let s: String = s.chars().filter(|c| !c.is_whitespace() && *c != '=').collect();
        let s = s.replace('-', "+").replace('_', "/");
        text(STANDARD_NO_PAD.decode(s).map_err(|_| "itu bukan Base64")?)
    });
    e.register_fn("hex", |s: &str| s.bytes().map(|b| format!("{b:02x}")).collect::<String>());
    e.register_fn("unhex", move |s: &str| -> Result<String, Fail> {
        let digits: Option<Vec<u8>> =
            s.chars().filter(|c| !c.is_whitespace()).map(|c| Some(c.to_digit(16)? as u8)).collect();
        let digits = digits.filter(|d| d.len() % 2 == 0).ok_or("itu bukan hex")?;
        text(digits.chunks(2).map(|p| p[0] * 16 + p[1]).collect())
    });
    // These need the bot, see `Ask`.
    e.register_fn("edit", |v: Dynamic| -> Result<(), Fail> {
        match output(v) {
            Some(o) if !o.text.trim().is_empty() => ask(Ask::Edit(o)).map(drop),
            _ => Ok(()),
        }
    });
    // Replaces the built-in one, which could not be cancelled.
    e.register_fn("sleep", |ms: i64| -> Result<(), Fail> {
        ask(Ask::Sleep(ms.max(0) as u64)).map(drop)
    });
    e.register_fn("http_text", |url: &str| get(url, Map::new()));
    e.register_fn("http_text", get);
    e.register_fn("http_json", |url: &str| json(&get(url, Map::new())?));
    e.register_fn("http_json", |url: &str, query: Map| json(&get(url, query)?));
    // With a status such as 404, its answer is returned instead of ending the script.
    e.register_fn("http_json", |url: &str, query: Map, status: i64| {
        json(&get_also(url, query, u16::try_from(status).ok())?)
    });
    let s = store.clone();
    e.register_fn("store_get", move |k: &str| -> Dynamic {
        s.get::<Dynamic>(NS, k).unwrap_or(Dynamic::UNIT)
    });
    e.register_fn(
        "store_set",
        move |k: &str, v: Dynamic| -> Result<(), Box<rhai::EvalAltResult>> {
            store.set(NS, k, &v).map_err(|e| format!("{e:#}").into())
        },
    );
    e
}

impl Scripts {
    pub fn new(dir: PathBuf, store: Arc<Store>, zone: jiff::tz::TimeZone) -> Self {
        Self { dir, engine: Arc::new(engine(store, zone)), loaded: RwLock::default() }
    }

    fn read(&self) -> RwLockReadGuard<'_, Loaded> {
        self.loaded.read().unwrap_or_else(|e| e.into_inner())
    }

    fn write(&self) -> RwLockWriteGuard<'_, Loaded> {
        self.loaded.write().unwrap_or_else(|e| e.into_inner())
    }

    fn compile(&self, src: &str) -> Result<Script> {
        let ast = self.engine.compile(src).map_err(|e| anyhow!("{e}"))?;
        if !ast.iter_functions().any(|f| f.name == "run" && f.params.len() == 1) {
            bail!("script harus punya `fn run(ctx)`");
        }
        let help =
            src.lines().find_map(|l| l.trim().strip_prefix("//!")).unwrap_or("").trim().to_string();
        Ok(Script { ast, help, hosts: hosts(src)? })
    }

    /// Re-reads the script folder. Returns the number loaded and the errors of the rest.
    pub fn reload(&self, reserved: impl Fn(&str) -> bool) -> Result<(usize, Vec<String>)> {
        std::fs::create_dir_all(&self.dir)?;
        let mut map = BTreeMap::new();
        let mut errors = vec![];
        for entry in std::fs::read_dir(&self.dir)? {
            let path = entry?.path();
            if path.extension().is_none_or(|e| e != "rhai") {
                continue;
            }
            let name = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            let loaded = if !valid_name(&name) {
                Err(anyhow!("namanya hanya boleh berisi huruf kecil, angka, dan _"))
            } else if reserved(&name) {
                Err(anyhow!("namanya sama dengan perintah bawaan"))
            } else {
                read(&path).and_then(|src| self.compile(&src))
            };
            match loaded {
                Ok(s) => {
                    map.insert(name, Arc::new(s));
                }
                Err(e) => errors.push(format!("{name}: {e:#}")),
            }
        }
        let n = map.len();
        *self.write() = map;
        Ok((n, errors))
    }

    /// Checks the source, then writes it to the script folder and loads it.
    pub fn install(&self, name: &str, src: &str) -> Result<()> {
        if !valid_name(name) {
            bail!("nama skrip hanya boleh berisi huruf kecil, angka, dan _");
        }
        let script = self.compile(src)?;
        std::fs::create_dir_all(&self.dir)?;
        std::fs::write(self.dir.join(format!("{name}.rhai")), src)?;
        self.write().insert(name.into(), Arc::new(script));
        Ok(())
    }

    /// The code of an installed script.
    pub fn source(&self, name: &str) -> Option<String> {
        if !self.has(name) {
            return None;
        }
        read(&self.dir.join(format!("{name}.rhai"))).ok()
    }

    /// Like `install`, keeping what was there as `<name>.rhai.bak`.
    pub fn replace(&self, name: &str, src: &str) -> Result<()> {
        if let Some(old) = self.source(name) {
            std::fs::write(self.dir.join(format!("{name}.rhai.bak")), old)?;
        }
        self.install(name, src)
    }

    pub fn uninstall(&self, name: &str) -> Result<()> {
        if !valid_name(name) || !self.has(name) {
            bail!("tidak ada skrip bernama {name}");
        }
        std::fs::remove_file(self.dir.join(format!("{name}.rhai")))?;
        self.write().remove(name);
        Ok(())
    }

    /// Name and source code of every loaded script.
    pub fn sources(&self) -> Result<BTreeMap<String, String>> {
        self.list()
            .into_iter()
            .map(|(n, _)| {
                let src = read(&self.dir.join(format!("{n}.rhai")))?;
                Ok((n, src))
            })
            .collect()
    }

    pub fn has(&self, name: &str) -> bool {
        self.read().contains_key(name)
    }

    pub fn list(&self) -> Vec<(String, String)> {
        let l = self.read();
        l.iter().map(|(n, s)| (n.clone(), s.help.clone())).collect()
    }

    /// Hosts that a script may reach.
    pub fn hosts(&self, name: &str) -> Vec<String> {
        let l = self.read();
        l.get(name).map(|s| s.hosts.clone()).unwrap_or_default()
    }

    /// Runs `run(ctx)`. `None` means that the script returned nothing. `bot` receives what the
    /// script asks for meanwhile.
    pub async fn run(
        &self,
        name: &str,
        ctx: Map,
        bot: Option<mpsc::Sender<Request>>,
    ) -> Result<Option<Output>> {
        let script = self
            .read()
            .get(name)
            .cloned()
            .with_context(|| format!("tidak ada skrip bernama {name}"))?;
        let engine = self.engine.clone();
        tokio::task::spawn_blocking(move || {
            BOT.set(bot);
            let out = engine.call_fn::<Dynamic>(&mut Scope::new(), &script.ast, "run", (ctx,));
            BOT.set(None);
            Ok(output(out.map_err(tidy)?))
        })
        .await?
    }

    pub async fn eval(&self, code: String) -> Result<String> {
        if let Some(n) = calculate(&self.engine, &code) {
            return Ok(n);
        }
        let engine = self.engine.clone();
        tokio::task::spawn_blocking(move || {
            engine.eval::<Dynamic>(&code).map(|v| v.to_string()).map_err(|e| anyhow!("{e}"))
        })
        .await?
    }
}

/// Plain arithmetic, the way a calculator does it: for Rhai 10 / 4 is 2, and 2 ^ 3 is 1.
fn calculate(engine: &Engine, code: &str) -> Option<String> {
    let known = |c: char| c.is_ascii_digit() || " +-*/^%().x×÷".contains(c);
    if code.len() > 500 || !code.chars().all(known) || !code.contains(|c: char| c.is_ascii_digit())
    {
        return None;
    }
    let code = code.replace(['x', '×'], "*").replace('÷', "/").replace('^', "**");
    // All numbers as fractions.
    let (mut out, mut number) = (String::new(), String::new());
    for c in code.chars().chain([' ']) {
        if c.is_ascii_digit() || c == '.' {
            number.push(c);
            continue;
        }
        if !number.is_empty() {
            let n: f64 = std::mem::take(&mut number).parse().ok()?;
            out += &format!("{n:?}");
        }
        out.push(c);
    }
    let n = engine.eval_expression::<f64>(&out).ok()?;
    Some(match n {
        n if !n.is_finite() => "tidak terdefinisi".into(),
        // Hides what fractions in binary add: 0.1 + 0.2 is not 0.30000000000000004.
        n if n.abs() < 1e15 && (n == 0.0 || n.abs() > 1e-6) => {
            let s = format!("{n:.10}");
            let s = s.trim_end_matches('0').trim_end_matches('.');
            if s == "-0" { "0".into() } else { s.into() }
        }
        n => format!("{n:e}"),
    })
}

/// What a script says with `throw` is meant for the user, without the place in the code.
fn tidy(e: Fail) -> anyhow::Error {
    let mut inner = &*e;
    while let EvalAltResult::ErrorInFunctionCall(_, _, x, _) = inner {
        inner = x;
    }
    match inner {
        EvalAltResult::ErrorRuntime(v, _) if v.is_string() => anyhow!("{v}"),
        _ => anyhow!("{e}"),
    }
}

fn read(path: &Path) -> Result<String> {
    Ok(std::fs::read_to_string(path)?)
}

fn output(v: Dynamic) -> Option<Output> {
    if v.is_unit() {
        return None;
    }
    if let Some(m) = v.read_lock::<Map>()
        && let Some(html) = m.get("html")
    {
        return Some(Output { text: html.to_string(), html: true });
    }
    Some(Output { text: v.to_string(), html: false })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scripts() -> (tempfile::TempDir, Scripts) {
        let d = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(d.path().join("s.json")).unwrap());
        let s = Scripts::new(d.path().join("scripts"), store, jiff::tz::TimeZone::UTC);
        (d, s)
    }

    fn ctx(args: &str) -> Map {
        let mut m = Map::new();
        m.insert("args".into(), args.into());
        m.insert("reply".into(), "".into());
        m.insert("name".into(), "Pew".into());
        m
    }

    #[tokio::test]
    async fn install_run_reload_uninstall() {
        let (_d, s) = scripts();
        s.install("hi", "//! Say hi\nfn run(ctx) { `hi ${ctx.args}` }").unwrap();
        let out = s.run("hi", ctx("pew"), None).await.unwrap().unwrap();
        assert_eq!(out, Output { text: "hi pew".into(), html: false });
        assert_eq!(s.reload(|_| false).unwrap(), (1, vec![]));
        assert_eq!(s.list(), [("hi".to_string(), "Say hi".to_string())]);
        assert_eq!(s.reload(|n| n == "hi").unwrap().1.len(), 1);
        s.reload(|_| false).unwrap();
        s.uninstall("hi").unwrap();
        assert!(!s.has("hi"));
        assert!(s.install("../x", "fn run(ctx) {}").is_err());
        assert!(s.install("x", "fn nope() {}").is_err());
    }

    #[tokio::test]
    async fn store_html_and_limits() {
        let (_d, s) = scripts();
        s.install(
            "count",
            "fn run(ctx) { let n = store_get(\"n\"); if n == () { n = 0; } n += 1; \
             store_set(\"n\", n); #{ html: `<b>${n}</b>` } }",
        )
        .unwrap();
        s.run("count", ctx(""), None).await.unwrap();
        let out = s.run("count", ctx(""), None).await.unwrap().unwrap();
        assert_eq!(out, Output { text: "<b>2</b>".into(), html: true });
        assert!(s.eval("loop {}".into()).await.is_err());
        assert!(s.eval("import \"x\" as x;".into()).await.is_err());
        assert_eq!(s.eval("2 ** 10 + 1".into()).await.unwrap(), "1025");
        for (code, want) in [
            ("10/4", "2.5"),
            ("0.1+0.2", "0.3"),
            ("2^3", "8"),
            ("3 x (4 - 1) ÷ 2", "4.5"),
            ("1/0", "tidak terdefinisi"),
            ("-7 % 4", "-3"),
            ("2 ** 64", "1.8446744073709552e19"),
            ("1000000 * 1000000", "1000000000000"),
            // Everything else is code.
            ("let a = 10; a / 4", "2"),
        ] {
            assert_eq!(s.eval(code.into()).await.unwrap(), want, "{code}");
        }
        assert!(s.eval("let a = 0; 1 / a".into()).await.is_err());
    }

    #[tokio::test]
    async fn bundled_examples_work() {
        let (_d, s) = scripts();
        for (name, src) in [
            ("dadu", include_str!("../scripts/dadu.rhai")),
            ("todo", include_str!("../scripts/todo.rhai")),
        ] {
            s.install(name, src).unwrap();
        }
        let t = s.run("dadu", ctx("2"), None).await.unwrap().unwrap().text;
        assert!(["🎲 1", "🎲 2"].contains(&&*t), "{t}");
        s.run("todo", ctx("beli <kopi>"), None).await.unwrap();
        s.run("todo", ctx("cuci"), None).await.unwrap();
        let t = s.run("todo", ctx(""), None).await.unwrap().unwrap();
        assert_eq!(t.text, "<b>📝 Daftar tugas</b>\n1. beli &lt;kopi&gt;\n2. cuci");
        s.run("todo", ctx("done 1"), None).await.unwrap();
        let t = s.run("todo", ctx(""), None).await.unwrap().unwrap().text;
        assert!(t.contains("1. cuci") && !t.contains("kopi"));
        for bad in ["done 9", "done", "selesai x"] {
            let e = s.run("todo", ctx(bad), None).await.unwrap_err().to_string();
            assert!(e.contains("dari 1 sampai 1"), "{e}");
        }
    }

    /// Runs a script of the package without a bot.
    async fn bundled(s: &Scripts, name: &str, args: &str, reply: &str) -> Result<String, String> {
        let (_, src) = crate::plugins::scripts::BUNDLED.iter().find(|x| x.0 == name).unwrap();
        s.install(name, src).map_err(|e| e.to_string())?;
        let mut m = ctx(args);
        m.insert("reply".into(), reply.into());
        m.insert("reply_name".into(), "".into());
        s.run(name, m, None).await.map(|o| o.unwrap().text).map_err(|e| e.to_string())
    }

    #[tokio::test]
    async fn package() {
        let (_d, s) = scripts();
        let run = async |name, args, reply| bundled(&s, name, args, reply).await;
        assert_eq!(run("font", "tebal Ab 1<", "").await.unwrap(), "𝗔𝗯 𝟭<");
        assert_eq!(run("font", "bulat", "Zz").await.unwrap(), "Ⓩⓩ");
        assert_eq!(run("font", "<x", "").await.unwrap().lines().count(), 8);
        assert_eq!(run("morse", "SOS ok", "").await.unwrap(), "<code>... --- ... / --- -.-</code>");
        assert_eq!(run("morse", "... --- ... / --- -.-", "").await.unwrap(), "sos ok");
        assert_eq!(run("sandi", "b64 halo é", "").await.unwrap(), "<code>aGFsbyDDqQ==</code>");
        assert_eq!(run("sandi", "buka b64", "aGFsbyDDqQ==").await.unwrap(), "<code>halo é</code>");
        assert_eq!(run("sandi", "buka hex 68 69", "").await.unwrap(), "<code>hi</code>");
        assert_eq!(run("sandi", "rot13 Uryyb", "").await.unwrap(), "<code>Hello</code>");
        assert!(run("sandi", "buka hex zz", "").await.unwrap_err().contains("bukan hex"));
        assert!(run("sandi", "x y", "").await.unwrap_err().contains("sandi b64 halo"));
        let t = run("kata", "", "kopi, kopi dan teh.\nKopi!").await.unwrap();
        assert!(t.contains("Kata: 5") && t.contains("Baris: 2") && t.contains("kopi: 3×"), "{t}");
        assert_eq!(run("ganti", "a | o", "makan").await.unwrap(), "mokon");
        assert_eq!(
            run("ganti", "x | o", "makan").await.unwrap_err(),
            "\"x\" tidak ada di pesan itu"
        );
        assert!(["🎯 a", "🎯 b c"].contains(&&*run("pilih", "a, b c", "").await.unwrap()));
        assert!(run("tod", "jujur", "").await.unwrap().contains("🤔 Jujur"));
        let t = run("kalender", "1 2027", "").await.unwrap();
        assert!(t.contains("Januari 2027") && t.contains("\n             1  2  3\n 4  5"), "{t}");
        assert!(run("kalender", "2 2028", "").await.unwrap().contains("28 29</pre>"));
        assert!(run("kalender", "", "").await.unwrap().contains("hari ini tanggal"));
        assert!(run("kalender", "13", "").await.is_err());
        // Without a bot there is no internet, and nothing to edit.
        assert!(run("azan", "bandung", "").await.unwrap_err().contains("skrip yang terpasang"));
        assert!(run("gh", "../x", "").await.unwrap_err().contains("Contoh: `.gh"));
        // What the phone makes of typed dots and dashes.
        assert_eq!(run("morse", "… — …", "").await.unwrap(), "sms");
        assert!(run("dadu", "abc", "").await.unwrap_err().contains("harus angka"));
        assert!(run("dadu", "0", "").await.is_err());
        assert!(run("kalender", "feb 2028", "").await.unwrap().contains("Februari 2028"));
        assert_eq!(run("sandi", "buka b64 aGFsbyDDqQ", "").await.unwrap(), "<code>halo é</code>");
        assert!(run("tod", "apa", "").await.is_err());
        assert!(run("kamus", "a/b", "").await.unwrap_err().contains("satu kata"));
        for (name, src) in crate::plugins::scripts::BUNDLED {
            assert!(!s.compile(src).unwrap().help.is_empty(), "{name}");
        }
    }

    #[test]
    fn hosts_are_names_only() {
        let of = |l: &str| hosts(&format!("//! x\n//! internet: {l}\nfn run(c) {{}}"));
        assert_eq!(of("api.a.com, B.org").unwrap(), ["api.a.com", "b.org"]);
        for bad in [
            "127.0.0.1",
            "localhost",
            "a.com:80",
            "https://a.com",
            "router.lan",
            "*.a.com",
            "",
            "[::1]",
        ] {
            assert!(of(bad).is_err(), "{bad}");
        }
        assert!(hosts("fn run(c) {}").unwrap().is_empty());
    }
}
