use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tracing::warn;

use super::files::{PROGRESS_EVERY, Part, progress};
use crate::app::{App, Control};
use crate::ctx::Ctx;
use crate::plugin::{ActionFn, Answer, Command, Plugin, Press};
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
    busy: Arc<AtomicBool>,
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
            "Cek versi baru di GitHub. pasang: unduh, pasang dan mulai ulang; kembali sendiri kalau gagal menyala. balik: ke versi sebelumnya. kabari: beri tahu kalau ada versi baru",
            command
        )]
    }
    fn actions(&self) -> Vec<(&'static str, ActionFn)> {
        vec![action!("update", press)]
    }

    async fn on_tick(&self, app: &Arc<App>) -> Result<()> {
        let now = app.now().timestamp().as_second();
        let due = app.store.get::<i64>(NS, "next").is_some_and(|t| now >= t);
        if !due || self.busy.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        app.store.set(NS, "next", &(now + DAY))?;
        let (app, busy) = (app.clone(), self.busy.clone());
        tokio::spawn(async move {
            if let Err(e) = tell(&app).await {
                warn!("cek update: {e:#}");
            }
            busy.store(false, Ordering::SeqCst);
        });
        Ok(())
    }
}

#[derive(Debug)]
struct Release {
    version: String,
    page: String,
    notes: String,
    url: String,
    size: u64,
    /// In hex.
    sha256: String,
}

fn read_release(v: &Value, repo: &str, asset: &str) -> Result<Release> {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let tag = text(&v["tag_name"]);
    parse(&tag).with_context(|| format!("nama rilis \"{tag}\" bukan versi seperti v1.2.3"))?;
    let files = v["assets"].as_array().map(Vec::as_slice).unwrap_or_default();
    let file = files.iter().find(|a| a["name"] == asset);
    let file = file.with_context(|| format!("rilis {tag} tidak punya {asset}"))?;
    let url = text(&file["browser_download_url"]);
    if !url.starts_with(&format!("https://github.com/{repo}/releases/download/")) {
        bail!("alamat file di rilis {tag} tidak dikenal");
    }
    let sha256 = text(&file["digest"]).strip_prefix("sha256:").map(str::to_lowercase);
    Ok(Release {
        version: tag.trim_start_matches('v').into(),
        page: text(&v["html_url"]),
        notes: text(&v["body"]),
        url,
        size: file["size"].as_u64().unwrap_or(0),
        sha256: sha256.context("rilis itu tidak punya checksum")?,
    })
}

async fn latest(app: &App) -> Result<Release> {
    let asset = update::asset().context("tidak ada rilis untuk jenis mesin ini, build sendiri")?;
    let repo = &app.config.update_repo;
    let url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let v = app.web.json(&url, &[]).await.map_err(|e| match e.to_string() {
        s if s.contains(" 404") => anyhow::anyhow!("belum ada rilis di github.com/{repo}"),
        _ => e.context("GitHub"),
    })?;
    read_release(&v, repo, asset)
}

fn describe(app: &App, r: &Release) -> View {
    let newer = parse(&r.version) > parse(VERSION);
    let failed = app.store.get::<String>(NS, "failed").is_some_and(|v| v == r.version);
    let mut text = Text::new()
        .title(if newer { "🆕 Ada versi baru" } else { "✅ Sudah versi terbaru" })
        .field("Terpasang", VERSION)
        .field("Di GitHub", link(&r.version, &r.page));
    if !newer {
        return View::new(text).keys(Keyboard::new().close());
    }
    text = text.field("Ukuran", fmt_bytes(r.size));
    let notes = crate::ui::from_markdown(&crate::ui::truncate(&r.notes, 1500));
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
            c.say("🔎 Mengecek GitHub…").await?;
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
            c.say("🔔 Kamu diberi tahu kalau ada versi baru. Dicek sekali sehari").await
        }
        "kabari off" => {
            c.app.store.remove(NS, "next")?;
            c.say("🔕 Tidak lagi mengecek versi baru").await
        }
        _ => bail!("pakai: update, update pasang, update balik, atau update kabari on"),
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
    let text = format!("⬇️ Memasang {}. Bot mulai ulang sendiri, dan hasilnya dikabarkan.", r.version);
    tokio::spawn(async move {
        let done = match install(&app, &r, None).await {
            Ok(()) => restart(&app, None).await,
            Err(e) => Err(e),
        };
        if let Err(e) = done {
            warn!("update: {e:#}");
            let text = format!("❌ Update gagal: {}", esc(&format!("{e:#}")));
            if let Err(e) = app.notify(&View::html(text)).await {
                warn!("{e:#}");
            }
        }
    });
    Ok(Answer::View(View::html(text)))
}

/// Downloads a version, checks it, and puts it in place. Shows progress in `c`.
async fn install(app: &App, r: &Release, c: Option<&Ctx>) -> Result<()> {
    static BUSY: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _busy = BUSY.try_lock().context("update lain sedang berjalan")?;
    let new = Part(update::new(&app.exe));
    let folder = app.exe.parent().unwrap_or(&app.exe).display().to_string();
    // Before the download, so that a folder without permission is noticed at once.
    std::fs::write(&new.0, "").with_context(|| format!("bot tidak boleh menulis di {folder}"))?;

    let (start, mut shown) = (Instant::now(), Instant::now());
    let name = format!("Ferrobot {}", r.version);
    if let Some(c) = c {
        c.say(format!("⬇️ {name}")).await?;
    }
    let answer = app.web.get(&r.url).await?;
    let name = &name;
    app.web
        .save(answer, &new.0, MAX_SIZE, |done, total| {
            let show = shown.elapsed() > PROGRESS_EVERY;
            if show {
                shown = Instant::now();
            }
            async move {
                if let Some(c) = c.filter(|_| show) {
                    let _ = c.say(progress("⬇️", name, done, total, start)).await;
                }
            }
        })
        .await?;

    let (file, want) = (new.0.clone(), r.sha256.clone());
    tokio::task::spawn_blocking(move || -> Result<()> {
        let mut hash = Sha256::new();
        std::io::copy(&mut std::fs::File::open(&file)?, &mut hash)?;
        let got: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
        if got != want {
            bail!("file yang terunduh tidak cocok dengan checksum-nya");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755))?;
        }
        Ok(())
    })
    .await??;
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
            format!("⚠️ Versi {} gagal menyala, jadi kembali ke {VERSION}.\nSebab: {}", t.to, esc(why))
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn releases() {
        let of = |tag: &str, url: &str, digest: Value| {
            let v = serde_json::json!({"tag_name": tag, "html_url": "p", "body": "b", "assets": [
                {"name": "lain"}, {"name": "x", "size": 5, "browser_download_url": url, "digest": digest}]});
            read_release(&v, "a/b", "x").map_err(|e| e.to_string())
        };
        let url = "https://github.com/a/b/releases/download/v1.2.3/x";
        let r = of("v1.2.3", url, "sha256:AB".into()).unwrap();
        assert_eq!((r.version.as_str(), r.size, r.sha256.as_str()), ("1.2.3", 5, "ab"));
        assert!(of("nightly", url, "sha256:ab".into()).unwrap_err().contains("bukan versi"));
        assert!(of("v1.2.3", url, Value::Null).unwrap_err().contains("checksum"));
        for bad in ["https://github.com/a/bb/releases/download/v1/x", "https://evil.com/x", ""] {
            assert!(of("v1.2.3", bad, "sha256:ab".into()).unwrap_err().contains("tidak dikenal"));
        }
    }
}
