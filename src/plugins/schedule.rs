use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use anyhow::{Result, bail};
use async_trait::async_trait;
use grammers_client::message::InputMessage;
use grammers_session::types::PeerRef;
use serde::{Deserialize, Serialize};
use tracing::warn;

use super::content::Content;
use crate::app::{App, guard};
use crate::ctx::{Ctx, peer_name};
use crate::dispatch::explain;
use crate::plugin::{ActionFn, Answer, Command, Plugin, Press};
use crate::ui::{Button, CLOSE, Keyboard, Text, View, plain, truncate};
use crate::util::esc;
use crate::when::{self, Every, When};
use crate::{action, cmd};

const NS: &str = "schedule";
/// More often than this in someone else's chat is a nuisance.
const MIN_REPEAT: u64 = 3600;
/// A repeating message that is later than this is skipped, for example after the bot was down.
const TOO_LATE: i64 = 1800;

pub struct Schedule;

/// Only repeating messages; single ones are kept by Telegram itself.
#[derive(Serialize, Deserialize, Clone)]
struct Planned {
    chat: PeerRef,
    title: String,
    content: Content,
    at: i64,
    every: Every,
}

#[async_trait]
impl Plugin for Schedule {
    fn name(&self) -> &'static str {
        "schedule"
    }
    fn commands(&self) -> Vec<Command> {
        vec![
            cmd!(
                Owner,
                ["schedule", "jadwal"],
                "<waktu> <teks>",
                "Jadwalkan pesan untuk chat ini. Isinya bisa diambil dari pesan yang dibalas. Contoh waktu: 2h, 18:30, besok 08:00, tiap hari 07:00, atau tiap senin 9:00",
                schedule
            ),
            cmd!(Owner, ["schedules"], "", "Tampilkan daftar pesan berulang", schedules),
            cmd!(Owner, ["unschedule"], "<nomor>", "Hentikan sebuah pesan berulang", unschedule),
        ]
    }

    fn actions(&self) -> Vec<(&'static str, ActionFn)> {
        vec![action!("sched", press)]
    }

    async fn on_tick(&self, app: &Arc<App>) -> Result<()> {
        let now = app.now().timestamp().as_second();
        for id in app.store.keys(NS) {
            let Some(mut p) = app.store.get::<Planned>(NS, &id) else { continue };
            if p.at > now {
                continue;
            }
            let late = now - p.at;
            p.at = match p.every.next(p.at, &app.now()) {
                Ok(at) => at,
                Err(e) => {
                    warn!("pesan berulang {id} dihapus, tidak ada waktu berikutnya: {e:#}");
                    app.store.remove(NS, &id)?;
                    continue;
                }
            };
            // Moved on before sending: better one message missing than the same one twice.
            app.store.set(NS, &id, &p)?;
            if late > TOO_LATE {
                warn!("pesan berulang {id} dilewati, terlambat {late} detik");
                continue;
            }
            if let Err(e) = p.content.send_about(app, p.chat, None, None, &p.title).await {
                warn!("pesan berulang {id}: {e:#}");
                let note = format!(
                    "📅 Pesan berulang {id} ke {} gagal: {}",
                    esc(&p.title),
                    esc(&explain(&e))
                );
                // The others are still due.
                if let Err(e) = app.log(&note).await {
                    warn!("{e:#}");
                }
            }
        }
        Ok(())
    }
}

async fn schedule(c: &Ctx) -> Result<()> {
    let (When { at, every }, text) = when::parse(&c.args, &c.app.now())?;
    if matches!(every, Some(Every::Secs(n)) if n < MIN_REPEAT) {
        bail!("pengulangan paling cepat tiap 1h");
    }
    let mut content = Content::capture(c, text).await?;
    if !text.is_empty() && c.reply().await?.is_some() {
        // With a reply and a text, the text becomes the caption.
        content.html = esc(text);
        content.rich = None;
    }
    let shown = when::show(at, &c.app.now());
    let chat = c.chat().await?;
    let title = c.msg.peer().map(peer_name).unwrap_or_else(|| "chat ini".into());

    let Some(every) = every else {
        // Telegram keeps it, so it goes out even if the bot is not running by then.
        let html = content.render(&c.app, None, &title);
        let mut m = InputMessage::new()
            .html(guard(&html, c.app.config.prefix))
            .link_preview(false)
            .reply_to(c.anchor())
            .schedule_date(Some(UNIX_EPOCH + Duration::from_secs(at.max(0) as u64)));
        if let Some(x) = content.load_media(&c.app).await? {
            m = m.copy_media(&x);
        }
        c.app.client.send_message(chat, m).await?;
        let text = Text::new()
            .title("📅 Pesan dijadwalkan")
            .field("Waktu", shown)
            .hint("Ubah atau batalkan lewat ikon pesan terjadwal di chat ini.");
        return c.show(text).await;
    };

    let n = c.app.store.number(NS)?;
    c.app.store.set(NS, &n, &Planned { chat, title, content, at, every })?;
    let text = Text::new()
        .title("📅 Pesan berulang disimpan")
        .field("Ulang", every.label())
        .field("Berikutnya", shown)
        .line(format!("Hentikan: {}unschedule {n}", c.app.config.prefix));
    c.show(text).await
}

fn list(app: &App) -> View {
    let all = app.store.numbered::<Planned>(NS);
    if all.is_empty() {
        return Text::new().line("Belum ada pesan berulang").into();
    }
    let mut text = Text::new().title("📅 Pesan berulang");
    for (id, p) in &all {
        let what = plain(&p.content.html);
        let what = truncate(what.lines().next().unwrap_or("(media)"), 50);
        text = text.line(format!("{id}. {} → {}: {what}", p.every.label(), p.title));
    }
    let stop = all.iter().take(20).map(|(id, _)| Button::call(format!("🗑 {id}"), "sched", id));
    View::new(text).keys(Keyboard::new().grid(5, stop).row([Button::call("✖️ Tutup", CLOSE, "")]))
}

async fn schedules(c: &Ctx) -> Result<()> {
    c.show(list(&c.app)).await
}

async fn unschedule(c: &Ctx) -> Result<()> {
    if !c.app.store.remove(NS, &c.args)? {
        bail!("tidak ada pesan berulang nomor {}", c.args);
    }
    c.say("🗑 Pesan berulang dihentikan").await
}

async fn press(p: &Press) -> Result<Answer> {
    p.app.store.remove(NS, &p.arg)?;
    Ok(Answer::View(list(&p.app)))
}
