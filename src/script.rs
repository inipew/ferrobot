//! User plugins written in Rhai (an embedded, sandboxed scripting language in pure Rust).
//!
//! `data/scripts/hello.rhai` becomes the command `.hello`. No recompiling needed.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use anyhow::{Context, Result, anyhow, bail};
use rhai::module_resolvers::DummyModuleResolver;
use rhai::{AST, Dynamic, Engine, Map, Scope};

use crate::store::Store;

const NS: &str = "script";

struct Script {
    ast: AST,
    help: String,
}

pub struct Scripts {
    dir: PathBuf,
    engine: Arc<Engine>,
    loaded: RwLock<BTreeMap<String, Arc<Script>>>,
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
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

fn engine(store: Arc<Store>) -> Engine {
    let mut e = Engine::new();
    // Bounded work and memory: a runaway script ends with an error instead of hanging the bot.
    e.set_max_operations(5_000_000);
    e.set_max_call_levels(48);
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
    pub fn new(dir: PathBuf, store: Arc<Store>) -> Self {
        Self { dir, engine: Arc::new(engine(store)), loaded: RwLock::default() }
    }

    fn compile(&self, src: &str) -> Result<Script> {
        let ast = self.engine.compile(src).map_err(|e| anyhow!("{e}"))?;
        if !ast.iter_functions().any(|f| f.name == "run" && f.params.len() == 1) {
            bail!("script harus punya `fn run(ctx)`");
        }
        let help = src
            .lines()
            .find_map(|l| l.trim().strip_prefix("//!"))
            .unwrap_or("")
            .trim()
            .to_string();
        Ok(Script { ast, help })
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
                Err(anyhow!("nama harus huruf kecil, angka atau _"))
            } else if reserved(&name) {
                Err(anyhow!("bentrok dengan command bawaan"))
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
        *self.loaded.write().unwrap_or_else(|e| e.into_inner()) = map;
        Ok((n, errors))
    }

    /// Checks the source, then writes it to the script folder and loads it.
    pub fn install(&self, name: &str, src: &str) -> Result<()> {
        if !valid_name(name) {
            bail!("nama script harus huruf kecil, angka atau _");
        }
        let script = self.compile(src)?;
        std::fs::create_dir_all(&self.dir)?;
        std::fs::write(self.dir.join(format!("{name}.rhai")), src)?;
        self.loaded
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(name.into(), Arc::new(script));
        Ok(())
    }

    pub fn uninstall(&self, name: &str) -> Result<()> {
        if !valid_name(name) || !self.has(name) {
            bail!("tidak ada script bernama {name}");
        }
        std::fs::remove_file(self.dir.join(format!("{name}.rhai")))?;
        self.loaded.write().unwrap_or_else(|e| e.into_inner()).remove(name);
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
        self.loaded.read().unwrap_or_else(|e| e.into_inner()).contains_key(name)
    }

    pub fn list(&self) -> Vec<(String, String)> {
        let l = self.loaded.read().unwrap_or_else(|e| e.into_inner());
        l.iter().map(|(n, s)| (n.clone(), s.help.clone())).collect()
    }

    /// Runs `run(ctx)`. `None` means that the script returned nothing.
    pub async fn run(&self, name: &str, ctx: Map) -> Result<Option<Output>> {
        let script = self
            .loaded
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(name)
            .cloned()
            .with_context(|| format!("tidak ada script bernama {name}"))?;
        let engine = self.engine.clone();
        tokio::task::spawn_blocking(move || {
            let out: Dynamic = engine
                .call_fn(&mut Scope::new(), &script.ast, "run", (ctx,))
                .map_err(|e| anyhow!("{e}"))?;
            Ok(output(out))
        })
        .await?
    }

    pub async fn eval(&self, code: String) -> Result<String> {
        let engine = self.engine.clone();
        tokio::task::spawn_blocking(move || {
            engine
                .eval::<Dynamic>(&code)
                .map(|v| v.to_string())
                .map_err(|e| anyhow!("{e}"))
        })
        .await?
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
        let s = Scripts::new(d.path().join("scripts"), store);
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
        let out = s.run("hi", ctx("pew")).await.unwrap().unwrap();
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
        s.run("count", ctx("")).await.unwrap();
        let out = s.run("count", ctx("")).await.unwrap().unwrap();
        assert_eq!(out, Output { text: "<b>2</b>".into(), html: true });
        assert!(s.eval("loop {}".into()).await.is_err());
        assert!(s.eval("import \"x\" as x;".into()).await.is_err());
        assert_eq!(s.eval("2 ** 10 + 1".into()).await.unwrap(), "1025");
        assert!(s.eval("1 / 0".into()).await.is_err());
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
        let n: i64 = {
            let t = s.run("dadu", ctx("1")).await.unwrap().unwrap().text;
            t.chars().filter(|c| c.is_ascii_digit()).collect::<String>().parse().unwrap()
        };
        assert_eq!(n, 1);
        s.run("todo", ctx("beli <kopi>")).await.unwrap();
        s.run("todo", ctx("cuci")).await.unwrap();
        let t = s.run("todo", ctx("")).await.unwrap().unwrap();
        assert!(t.html && t.text.contains("beli &lt;kopi&gt;") && t.text.contains("2. cuci"));
        s.run("todo", ctx("done 1")).await.unwrap();
        let t = s.run("todo", ctx("")).await.unwrap().unwrap().text;
        assert!(t.contains("1. cuci") && !t.contains("kopi"));
        let t = s.run("todo", ctx("done 9")).await.unwrap().unwrap().text;
        assert!(t.contains("tidak ada"));
    }
}
