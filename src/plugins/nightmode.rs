use std::sync::Arc;

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use grammers_client::tl;
use grammers_session::types::PeerRef;
use serde::{Deserialize, Serialize};
use tl::{Deserializable, Serializable};
use tracing::{info, warn};

use super::admin::{default_rights, need_group, set_default_rights, set_lock};
use crate::app::App;
use crate::cmd;
use crate::ctx::Ctx;
use crate::plugin::{Command, Plugin};
use crate::ui::Text;

const NS: &str = "night";
/// After a failure, in seconds.
const RETRY: i64 = 600;

/// Closes groups at night and opens them again in the morning.
pub struct NightMode;

#[derive(Serialize, Deserialize, Clone)]
struct Night {
    chat: PeerRef,
    /// Minutes since midnight.
    from: u16,
    to: u16,
    /// Permissions before closing, as Telegram encodes them. Present while closed.
    before: Option<Vec<u8>>,
    #[serde(default)]
    retry_at: i64,
}

fn parse_time(s: &str) -> Option<u16> {
    let (h, m) = s.split_once([':', '.']).unwrap_or((s, "0"));
    let (h, m): (u16, u16) = (h.parse().ok()?, m.parse().ok()?);
    (h < 24 && m < 60).then_some(h * 60 + m)
}

fn show_time(t: u16) -> String {
    format!("{:02}:{:02}", t / 60, t % 60)
}

/// Whether `now` lies in the period, which usually passes midnight.
fn inside(now: u16, from: u16, to: u16) -> bool {
    if from <= to { (from..to).contains(&now) } else { now >= from || now < to }
}

async fn close(app: &App, n: &mut Night) -> Result<()> {
    let before = default_rights(app, n.chat).await?;
    let mut closed = before.clone();
    for kind in ["pesan", "media", "sticker", "polling"] {
        set_lock(&mut closed, kind, true);
    }
    // Remembered first: if the program stops right after closing, it can still open again.
    n.before = Some(before.to_bytes());
    app.store.set(NS, &n.chat.id.to_string(), n)?;
    if let Err(e) = set_default_rights(app, n.chat, closed).await {
        n.before = None;
        return Err(e);
    }
    let text = format!("🌙 Grup ditutup sampai jam {}. Selamat malam!", show_time(n.to));
    app.send(n.chat, None, &text, None).await?;
    Ok(())
}

async fn open(app: &App, n: &mut Night) -> Result<()> {
    if let Some(b) = &n.before {
        let before = tl::types::ChatBannedRights::from_bytes(b)?;
        set_default_rights(app, n.chat, before).await?;
        n.before = None;
        app.send(n.chat, None, "☀️ Grup dibuka lagi. Selamat pagi!", None).await?;
    }
    Ok(())
}

#[async_trait]
impl Plugin for NightMode {
    fn name(&self) -> &'static str {
        "nightmode"
    }
    fn commands(&self) -> Vec<Command> {
        vec![cmd!(
            Owner,
            ["nightmode"],
            "[23:00 06:00 | off]",
            "Tutup grup ini tiap malam, lalu kembalikan izinnya seperti semula pada pagi hari",
            nightmode
        )]
    }

    async fn on_tick(&self, app: &Arc<App>) -> Result<()> {
        let time = app.now();
        let now = time.hour() as u16 * 60 + time.minute() as u16;
        let secs = time.timestamp().as_second();
        for key in app.store.keys(NS) {
            let Some(mut n) = app.store.get::<Night>(NS, &key) else { continue };
            let night = inside(now, n.from, n.to);
            if night == n.before.is_some() || secs < n.retry_at {
                continue;
            }
            info!("night mode: {} {key}", if night { "menutup" } else { "membuka" });
            let was_closed = n.before.is_some();
            let done = if night { close(app, &mut n).await } else { open(app, &mut n).await };
            // Only a change of permissions that did not happen needs a retry; a greeting that
            // could not be sent does not.
            let failed = n.before.is_some() == was_closed;
            n.retry_at = if failed { secs + RETRY } else { 0 };
            // Switched off meanwhile: nothing to remember.
            if app.store.has(NS, &key) {
                app.store.set(NS, &key, &n)?;
            }
            if let Err(e) = done {
                warn!("night mode {key}: {e:#}");
                if failed {
                    let what = if night { "menutup" } else { "membuka" };
                    let note = format!(
                        "🌙 Night mode gagal {what} grup <code>{key}</code>: {}\nDicoba lagi 10 menit lagi.",
                        crate::util::esc(&crate::dispatch::explain(&e))
                    );
                    // The other groups are still due.
                    if let Err(e) = app.log(&note).await {
                        warn!("{e:#}");
                    }
                }
            }
        }
        Ok(())
    }
}

async fn nightmode(c: &Ctx) -> Result<()> {
    need_group(c)?;
    let key = c.chat_key();
    let old = c.app.store.get::<Night>(NS, &key);
    if c.args == "off" {
        if let Some(mut n) = old {
            // Removed first: without the right to open the group it could never be switched off.
            c.app.store.remove(NS, &key)?;
            open(&c.app, &mut n)
                .await
                .context("night mode dimatikan, tapi izin grup tidak bisa dikembalikan")?;
        }
        return c.say("☀️ Night mode dimatikan").await;
    }
    if !c.args.is_empty() {
        let times: Vec<_> = c.args.split([' ', '-']).filter(|s| !s.is_empty()).collect();
        let [from, to] = times[..] else { bail!("contoh: nightmode 23:00 06:00") };
        let from = parse_time(from)
            .context("jam mulainya tidak dikenali. Contoh: `.nightmode 23:00 06:00`")?;
        let to = parse_time(to)
            .context("jam selesainya tidak dikenali. Contoh: `.nightmode 23:00 06:00`")?;
        if from == to {
            bail!("jam mulai dan jam selesai tidak boleh sama");
        }
        // Fails now rather than at night if the owner may not change permissions.
        let now = default_rights(&c.app, c.chat().await?).await?;
        let before = old.and_then(|n| n.before);
        if before.is_none() {
            set_default_rights(&c.app, c.chat().await?, now).await?;
        }
        let n = Night { chat: c.chat().await?, from, to, before, retry_at: 0 };
        c.app.store.set(NS, &key, &n)?;
    }
    let text = Text::new().title("🌙 Night mode");
    let text = match c.app.store.get::<Night>(NS, &key) {
        Some(n) => text
            .field("Ditutup", format!("{} sampai {}", show_time(n.from), show_time(n.to)))
            .field("Sekarang", if n.before.is_some() { "tertutup" } else { "terbuka" }),
        None => text.line("Mati di grup ini"),
    };
    let zone = c.app.now();
    c.show(text.field("Jam bot", zone.strftime("%H:%M (%Z)").to_string())).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        assert_eq!(parse_time("23:30"), Some(1410));
        assert_eq!(parse_time("6"), Some(360));
        assert_eq!(parse_time("06.15"), Some(375));
        assert_eq!(parse_time("24:00"), None);
        assert_eq!(parse_time("x"), None);
        assert_eq!(show_time(375), "06:15");
        let night = |t| inside(parse_time(t).unwrap(), 1380, 360);
        assert!(night("23:00") && night("0:10") && night("5:59"));
        assert!(!night("6:00") && !night("22:59"));
        assert!(inside(700, 600, 800) && !inside(800, 600, 800));
    }
}
