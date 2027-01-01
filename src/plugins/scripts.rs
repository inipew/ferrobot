use std::fmt::Write;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use grammers_client::media::Media;
use rhai::Map;
use tokio::sync::mpsc;

use super::files::fetch;
use crate::cmd;
use crate::ctx::{Ctx, peer_name};
use crate::dispatch::explain;
use crate::plugin::{Command, Plugin};
use crate::script::{Ask, Output, Request};
use crate::ui::{Text, code, prose, raw};
use crate::util::esc;

const MAX_SCRIPT: usize = 256 * 1024;
/// Limits for one run, on top of those of the engine.
const MAX_TIME: Duration = Duration::from_secs(120);
const MAX_REQUESTS: usize = 10;
const MAX_EDITS: usize = 40;
/// Telegram answers faster edits with a long pause.
const EDIT_EVERY: Duration = Duration::from_millis(1100);

macro_rules! bundle {
    ($($name:literal),+ $(,)?) => {
        &[$(($name, include_str!(concat!("../../scripts/", $name, ".rhai")))),+]
    };
}

/// Scripts that come with the program, for `.paket`.
pub const BUNDLED: &[(&str, &str)] = bundle![
    "anime", "azan", "dadu", "font", "ganti", "gh", "hack", "kalender", "kamus", "kata", "ketik",
    "morse", "pilih", "sandi", "tod", "todo",
];

pub struct ScriptPlugin;

impl Plugin for ScriptPlugin {
    fn name(&self) -> &'static str {
        "scripts"
    }
    fn commands(&self) -> Vec<Command> {
        vec![
            cmd!(
                Owner,
                ["eval", "calc"],
                "<kode>",
                "Hitung sesuatu, misalnya `.calc 10 / 4`, atau jalankan kode Rhai",
                eval
            ),
            cmd!(
                Owner,
                ["install"],
                "",
                "Pasang file .rhai yang dibalas sebagai perintah baru",
                install
            ),
            cmd!(
                Owner,
                ["paket"],
                "[nama ... | semua | perbarui]",
                "Pasang skrip siap pakai, seperti font, azan, dan kamus. Tanpa nama, daftarnya ditampilkan. Dengan perbarui, skrip yang sudah terpasang diganti dengan versi terbaru",
                package
            ),
            cmd!(Owner, ["uninstall"], "<nama>", "Hapus sebuah skrip", uninstall),
            cmd!(Owner, ["reload"], "", "Baca ulang folder scripts", reload),
        ]
    }
}

pub async fn run_script(c: &Ctx, name: &str) -> Result<()> {
    let reply = c.reply().await?;
    let mut m = Map::new();
    let mut put = |k: &str, v: String| m.insert(k.into(), v.into());
    put("args", c.args.clone());
    put("chat_id", c.msg.peer_id().to_string());
    put("chat", c.msg.peer().map(peer_name).unwrap_or_default());
    put("me", c.app.me.name.clone());
    put("reply", reply.as_ref().map(|r| r.text().to_string()).unwrap_or_default());
    put("reply_name", reply.as_ref().and_then(|r| r.sender()).map(peer_name).unwrap_or_default());
    let hosts = c.app.scripts.hosts(name);
    let (tx, mut asked) = mpsc::channel::<Request>(1);
    let serve = async {
        let (mut edits, mut requests, mut shown) = (0, 0, None::<Instant>);
        while let Some((what, answer)) = asked.recv().await {
            let done = match what {
                Ask::Sleep(ms) => {
                    tokio::time::sleep(Duration::from_millis(ms).min(MAX_TIME)).await;
                    Ok(String::new())
                }
                Ask::Edit(_) if edits >= MAX_EDITS => {
                    Err(format!("terlalu banyak edit, maksimal {MAX_EDITS}"))
                }
                Ask::Edit(o) => {
                    edits += 1;
                    if let Some(t) = shown {
                        tokio::time::sleep(EDIT_EVERY.saturating_sub(t.elapsed())).await;
                    }
                    let done = say(c, &o).await;
                    shown = Some(Instant::now());
                    done.map(|()| String::new()).map_err(|e| explain(&e))
                }
                Ask::Get(..) if requests >= MAX_REQUESTS => {
                    Err(format!("terlalu banyak permintaan internet, maksimal {MAX_REQUESTS}"))
                }
                Ask::Get(url, query, also) => {
                    requests += 1;
                    c.app.web.fetch(&url, &query, &hosts, also).await.map_err(|e| format!("{e:#}"))
                }
            };
            let _ = answer.send(done);
        }
        // The last edit and the result count as edits in a row, too.
        if let Some(t) = shown {
            tokio::time::sleep(EDIT_EVERY.saturating_sub(t.elapsed())).await;
        }
    };
    let both = async { tokio::join!(c.app.scripts.run(name, m, Some(tx)), serve).0 };
    let out =
        tokio::time::timeout(MAX_TIME, both).await.context("skrip berjalan terlalu lama")??;
    match out {
        None => c.delete_command().await,
        Some(o) if o.text.trim().is_empty() => bail!("skrip tidak menghasilkan teks"),
        Some(o) => say(c, &o).await,
    }
}

async fn say(c: &Ctx, o: &Output) -> Result<()> {
    match o.html {
        true => c.say(&o.text).await,
        false => c.say(esc(&o.text)).await,
    }
}

/// What the owner should know about a script before using it.
fn access(c: &Ctx, name: &str) -> String {
    let hosts = c.app.scripts.hosts(name);
    if hosts.is_empty() { String::new() } else { format!("🌐 {}", hosts.join(", ")) }
}

async fn package(c: &Ctx) -> Result<()> {
    let p = c.app.config.prefix;
    if c.args.is_empty() {
        let lines = BUNDLED.iter().map(|(name, src)| {
            let mark = match c.app.scripts.source(name) {
                None => "",
                Some(own) if own == *src => "✅ ",
                Some(_) => "🔄 ",
            };
            let help = src.lines().next().unwrap_or_default().trim_start_matches("//!");
            raw(format!("{mark}{}: {}", code(*name), prose(help, p)))
        });
        let text = Text::new()
            .title("📦 Paket skrip")
            .items(lines)
            .blank()
            .line("✅ sudah terpasang, 🔄 terpasang tetapi berbeda dari versi di sini.")
            .line(prose(
                "pasang dengan `.paket font azan`, atau `.paket semua`. Perbarui yang berbeda \
                 dengan `.paket perbarui`",
                p,
            ));
        return c.show(text).await;
    }
    let (all, renew) = (c.args == "semua", c.args == "perbarui");
    let names: Vec<_> = match all || renew {
        true => BUNDLED.iter().map(|x| x.0).filter(|n| all || c.app.scripts.has(n)).collect(),
        false => c.args.split_whitespace().collect(),
    };
    // All known before any is installed.
    let mut wanted = vec![];
    for n in names {
        let found = BUNDLED.iter().find(|x| x.0 == n.trim_start_matches(p));
        wanted.push(found.with_context(|| format!("tidak ada skrip {n} di paket"))?);
    }
    let (mut new, mut changed, mut other) = (vec![], vec![], false);
    for (name, src) in wanted {
        let own = c.app.scripts.source(name);
        // After installing: only then is known what it may reach.
        let line = || raw(format!("{} {}", code(format!("{p}{name}")), access(c, name)));
        match own {
            Some(own) if own == *src => {
                if !renew && !all {
                    new.push(line());
                }
            }
            // The owner may have changed theirs; that takes asking for it.
            Some(_) if all => other = true,
            Some(_) => {
                c.app.scripts.replace(name, src)?;
                changed.push(line());
            }
            None => {
                c.app.scripts.install(name, src)?;
                new.push(line());
            }
        }
    }
    if new.is_empty() && changed.is_empty() && !other {
        return c.say("✅ Semua skrip dari paket sudah versi terbaru").await;
    }
    let mut text = Text::new();
    if !new.is_empty() {
        text = text.section("📦 Terpasang").items(new);
    }
    if !changed.is_empty() {
        text = text.section("🔄 Diperbarui").items(changed);
        text = text.hint("Versi sebelumnya disimpan di folder scripts dengan akhiran .bak.");
    }
    if other {
        let how = "sebagian skripmu berbeda dari paket dan tidak diubah. Perbarui dengan \
                   `.paket perbarui`";
        text = text.blank().line(prose(how, p));
    }
    c.show(text).await
}

async fn eval(c: &Ctx) -> Result<()> {
    if c.args.is_empty() {
        bail!("kodenya belum ditulis. Contoh: `.eval 2 + 2`");
    }
    let out = c.app.scripts.eval(c.args.clone()).await?;
    c.say(format!(
        "<pre>{}</pre>\n<b>=</b> <code>{}</code>",
        esc(&c.args),
        esc(if out.is_empty() { "()" } else { &out })
    ))
    .await
}

async fn install(c: &Ctx) -> Result<()> {
    let m = c.need_reply().await?;
    let Some(Media::Document(doc)) = m.media() else { bail!("balas pesan yang berisi file .rhai") };
    let name = doc
        .name()
        .and_then(|n| n.strip_suffix(".rhai"))
        .context("balas pesan yang berisi file .rhai")?
        .to_lowercase();
    if c.app.is_reserved(&name) {
        bail!("{name} sudah dipakai sebagai perintah bawaan");
    }
    if doc.size().is_none_or(|s| s > MAX_SCRIPT) {
        bail!("skrip terlalu besar");
    }
    let src = fetch(c, &doc, MAX_SCRIPT).await?;
    let src = String::from_utf8(src).context("file itu bukan teks UTF-8")?;
    c.app.scripts.install(&name, &src)?;
    let access = access(c, &name);
    let text = Text::new()
        .line(raw(format!("🧩 Terpasang: {}", code(format!("{}{name}", c.app.config.prefix)))))
        .when(!access.is_empty(), |t| t.line(format!("Boleh membuka: {access}")));
    c.show(text).await
}

async fn uninstall(c: &Ctx) -> Result<()> {
    let name = c.args.to_lowercase();
    c.app.scripts.uninstall(&name)?;
    c.say(format!("🗑 <code>{}</code> dihapus", esc(&name))).await
}

async fn reload(c: &Ctx) -> Result<()> {
    let (n, errors) = c.app.scripts.reload(|n| c.app.is_reserved(n))?;
    let mut out = format!("🧩 {n} skrip dimuat");
    for e in errors {
        write!(out, "\n⚠️ {}", esc(&e))?;
    }
    c.say(out).await
}
