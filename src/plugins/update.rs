use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use std::sync::Arc;
use tracing::warn;

use super::files::Part;
use crate::app::{App, Control};
use crate::ctx::Ctx;
use crate::github::{Asset, Release, download, executable};
use crate::plugin::{ActionFn, Answer, Command, Plugin, Press};
use crate::tasks::Single;
use crate::ui::{Button, Keyboard, Text, View, link, raw};
use crate::update::{self, VERSION, parse};
use crate::util::{esc, fmt_bytes};
use crate::{action, cmd};

const NS: &str = "update";
const MAX_SIZE: u64 = 200 * 1024 * 1024;
const DAY: i64 = 86400;

/// Installs new versions from GitHub, see `update` for how it goes back.
#[derive(Default)]
pub struct Updates {
    job: Single,
}

#[async_trait]
impl Plugin for Updates {
    fn name(&self) -> &'static str {
        "update"
    }
    fn commands(&self) -> Vec<Command> {
        vec![cmd!(
            Owner,
            ["update"],
            "[pasang | balik | kabari on | kabari off]",
            "Periksa versi baru di GitHub. Dengan pasang, versi baru diunduh dan dipasang, lalu bot mulai ulang; kalau gagal menyala, bot kembali sendiri ke versi lama. Dengan balik, bot kembali ke versi sebelumnya. Dengan kabari on, kamu diberi tahu kalau ada versi baru",
            command
        )]
    }
    fn actions(&self) -> Vec<(&'static str, ActionFn)> {
        vec![action!("update", press)]
    }

    async fn on_tick(&self, app: &Arc<App>) -> Result<()> {
        let now = app.now().timestamp().as_second();
        let due = app.store.get::<i64>(NS, "next").is_some_and(|t| now >= t);
        if due {
            let app = app.clone();
            self.job.start("cek update", async move {
                app.store.set(NS, "next", &(now + DAY))?;
                tell(&app).await
            });
        }
        Ok(())
    }
}

#[derive(Debug)]
struct Found {
    version: String,
    release: Release,
    asset: Asset,
}

fn read(release: Release, name: &str) -> Result<Found> {
    let tag = &release.tag;
    parse(tag).with_context(|| format!("nama rilis \"{tag}\" bukan versi seperti v1.2.3"))?;
    let (version, asset) = (tag.trim_start_matches('v').into(), release.asset(name)?);
    Ok(Found { version, release, asset })
}

async fn latest(app: &App) -> Result<Found> {
    let name = update::asset()
        .context("tidak ada rilis untuk jenis mesin ini, jadi harus dibangun sendiri")?;
    read(Release::get(app, &app.config.update_repo, None).await?, name)
}

fn describe(app: &App, r: &Found) -> View {
    let newer = parse(&r.version) > parse(VERSION);
    let failed = app.store.get::<String>(NS, "failed").is_some_and(|v| v == r.version);
    let mut text = Text::new()
        .title(if newer { "🆕 Ada versi baru" } else { "✅ Sudah versi terbaru" })
        .field("Terpasang", VERSION)
        .field("Di GitHub", link(&r.version, &r.release.page));
    if !newer {
        return View::new(text).keys(Keyboard::new().close());
    }
    text = text.field("Ukuran", fmt_bytes(r.asset.size));
    let notes = crate::ui::from_markdown(&crate::ui::truncate(&r.release.notes, 1500));
    if !notes.is_empty() {
        text = text.blank().line(raw(notes));
    }
    if failed {
        text = text.blank().line("⚠️ Versi ini pernah gagal menyala di sini.");
    }
    let hint = format!("Pasang dengan {}update pasang", app.config.prefix);
    let button = Button::call("⬇️ Pasang", "update", &r.version);
    View::new(text.hint(hint)).keys(Keyboard::new().row([button]).close())
}

async fn command(c: &Ctx) -> Result<()> {
    match c.args.as_str() {
        "" => {
            c.progress("🔎 Memeriksa GitHub…").await;
            let r = latest(&c.app).await?;
            c.show(describe(&c.app, &r)).await
        }
        "pasang" => {
            let r = latest(&c.app).await?;
            if parse(&r.version) <= parse(VERSION) {
                return c.say(format!("✅ Sudah versi terbaru: {VERSION}")).await;
            }
            install(&c.app, &r, Some(c)).await?;
            let done = format!("♻️ {VERSION} → {}, memulai ulang…", r.version);
            c.say(done).await?;
            restart(&c.app, Some(c)).await
        }
        "balik" => {
            let old = update::old(&c.app.exe);
            if !old.exists() {
                bail!("tidak ada versi sebelumnya");
            }
            let to = update::version_of(&old).await?;
            update::install(&c.app.exe, &old, &to)?;
            c.say(format!("♻️ {VERSION} → {to}, memulai ulang…")).await?;
            restart(&c.app, Some(c)).await
        }
        "kabari on" => {
            c.app.store.set(NS, "next", &c.app.now().timestamp().as_second())?;
            c.say("🔔 Kamu akan diberi tahu kalau ada versi baru. Diperiksa sekali sehari").await
        }
        "kabari off" => {
            c.app.store.remove(NS, "next")?;
            c.say("🔕 Versi baru tidak lagi diperiksa otomatis").await
        }
        _ => bail!(
            "pilihannya `.update`, `.update pasang`, `.update balik`, atau `.update kabari on`"
        ),
    }
}

async fn restart(app: &App, c: Option<&Ctx>) -> Result<()> {
    if let Some(c) = c {
        app.store.set("core", "restarted_from", &(c.chat().await?, c.msg.id()))?;
    }
    app.control.send(Control::Restart).await?;
    Ok(())
}

async fn press(p: &Press) -> Result<Answer> {
    let r = latest(&p.app).await?;
    // What the button said, not something newer that nobody has read about.
    if r.version != p.arg {
        return Ok(Answer::View(describe(&p.app, &r)));
    }
    if parse(&r.version) <= parse(VERSION) {
        return Ok(Answer::Toast("Sudah versi terbaru".into()));
    }
    // Telegram waits only a few seconds for the answer to a press.
    let app = p.app.clone();
    let text = format!(
        "⬇️ Memasang {}. Bot akan mulai ulang sendiri, lalu mengabari hasilnya.",
        r.version
    );
    tokio::spawn(async move {
        let done = match install(&app, &r, None).await {
            Ok(()) => restart(&app, None).await,
            Err(e) => Err(e),
        };
        if let Err(e) = done {
            warn!("update: {e:#}");
            let text = format!("❌ Pembaruan gagal: {}", esc(&format!("{e:#}")));
            if let Err(e) = app.notify(&View::html(text)).await {
                warn!("{e:#}");
            }
        }
    });
    Ok(Answer::View(View::html(text)))
}

/// Downloads a version, checks it, and puts it in place. Shows progress in `c`.
async fn install(app: &App, r: &Found, c: Option<&Ctx>) -> Result<()> {
    static BUSY: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _busy = BUSY.try_lock().context("pembaruan lain sedang berjalan")?;
    let new = Part(update::new(&app.exe));
    let folder = app.exe.parent().unwrap_or(&app.exe).display().to_string();
    // Before the download, so that a folder without permission is noticed at once.
    std::fs::write(&new.0, "").with_context(|| format!("bot tidak boleh menulis di {folder}"))?;

    let name = format!("Ferrobot {}", r.version);
    if let Some(c) = c {
        c.say(format!("⬇️ {name}")).await?;
    }
    download(app, &r.asset, &new.0, MAX_SIZE, &name, c).await?;
    executable(&new.0)?;
    let is = update::version_of(&new.0).await?;
    if is != r.version {
        bail!("isi rilis {} ternyata versi {is}", r.version);
    }
    update::install(&app.exe, &new.0, &r.version)
}

/// The daily check: each version is mentioned once.
async fn tell(app: &App) -> Result<()> {
    let r = latest(app).await?;
    let known = [app.store.get::<String>(NS, "told"), app.store.get(NS, "failed")];
    if parse(&r.version) <= parse(VERSION) || known.contains(&Some(r.version.clone())) {
        return Ok(());
    }
    app.notify(&describe(app, &r)).await?;
    app.store.set(NS, "told", &r.version)
}

/// After a restart: what became of an update. `None` if there was none.
pub fn outcome(app: &App) -> Result<Option<String>> {
    let Some(t) = update::finish(&app.exe) else { return Ok(None) };
    Ok(Some(match &t.failed {
        None => {
            app.store.remove(NS, "failed")?;
            format!("✅ Ferrobot {} aktif (sebelumnya {})", t.to, t.from)
        }
        Some(why) => {
            app.store.set(NS, "failed", &t.to)?;
            format!(
                "⚠️ Versi {} gagal menyala, jadi kembali ke {VERSION}.\nSebab: {}",
                t.to,
                esc(why)
            )
        }
    }))
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    #[test]
    fn releases() {
        let of = |tag: &str, url: &str, digest: Value| {
            let v = serde_json::json!({"tag_name": tag, "html_url": "p", "body": "b", "assets": [
                {"name": "lain", "size": 1, "browser_download_url": "u", "digest": null}, {"name": "x", "size": 5, "browser_download_url": url, "digest": digest}]});
            read(Release::new(serde_json::from_value(v).unwrap(), "a/b"), "x")
                .map_err(|e| e.to_string())
        };
        let url = "https://github.com/a/b/releases/download/v1.2.3/x";
        let r = of("v1.2.3", url, "sha256:AB".into()).unwrap();
        assert_eq!((r.version.as_str(), r.asset.size, r.asset.sha256.as_str()), ("1.2.3", 5, "ab"));
        assert!(of("nightly", url, "sha256:ab".into()).unwrap_err().contains("bukan versi"));
        assert!(of("v1.2.3", url, Value::Null).unwrap_err().contains("checksum"));
        for bad in ["https://github.com/a/bb/releases/download/v1/x", "https://evil.com/x", ""] {
            assert!(of("v1.2.3", bad, "sha256:ab".into()).unwrap_err().contains("tidak dikenal"));
        }
    }
}
