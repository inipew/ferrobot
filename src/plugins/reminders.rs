use std::sync::Arc;

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use grammers_session::types::PeerKind;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::app::App;
use crate::ctx::{Ctx, split_first};
use crate::plugin::{ActionFn, Answer, Command, Plugin, Press};
use crate::ui::{Button, CLOSE, Keyboard, Text, View, link, plain, raw, truncate};
use crate::util::{esc, parse_duration};
use crate::when::{self, Every, When};
use crate::{action, cmd};

const NS: &str = "remind";
/// Reminders that went off stay for a while, for their buttons.
const KEEP_FIRED: i64 = 7 * 86400;

pub struct Reminders;

#[derive(Serialize, Deserialize, Clone)]
struct Reminder {
    html: String,
    at: i64,
    every: Option<Every>,
    /// Went off and waits for "done" or a snooze.
    #[serde(default)]
    fired: bool,
}

#[async_trait]
impl Plugin for Reminders {
    fn name(&self) -> &'static str {
        "reminders"
    }
    fn commands(&self) -> Vec<Command> {
        vec![
            cmd!(
                Owner,
                ["remind", "ingatkan"],
                "<waktu> <teks>",
                "Buat pengingat. Isinya bisa diambil dari pesan yang dibalas. Contoh waktu: 10m, 1h30m, 18:30, besok 08:00, senin 9:00, 25-12 07:00, atau tiap hari 07:00",
                remind
            ),
            cmd!(Owner, ["reminders"], "", "Tampilkan daftar pengingat", reminders),
            cmd!(Owner, ["unremind"], "<nomor>", "Hapus sebuah pengingat", unremind),
        ]
    }

    fn actions(&self) -> Vec<(&'static str, ActionFn)> {
        vec![action!("rem", press), action!("rems", press_list)]
    }

    async fn on_tick(&self, app: &Arc<App>) -> Result<()> {
        let now = app.now().timestamp().as_second();
        for id in app.store.keys(NS) {
            let Some(mut r) = app.store.get::<Reminder>(NS, &id) else { continue };
            if r.fired {
                if r.at + KEEP_FIRED < now {
                    app.store.remove(NS, &id)?;
                }
                continue;
            }
            if r.at > now {
                continue;
            }
            let was = r.at;
            match r.every {
                Some(e) => match e.next(r.at, &app.now()) {
                    Ok(at) => r.at = at,
                    // Rung for the last time.
                    Err(_) => r.fired = true,
                },
                None => r.fired = true,
            }
            // Marked before sending, so that a crash cannot repeat it forever.
            app.store.set(NS, &id, &r)?;
            if let Err(e) = app.notify(&alarm(&id, &r, was, now)).await {
                warn!("pengingat {id} gagal dikirim, dicoba lagi: {e:#}");
                r.fired = false;
                r.at = now + 60;
                // Unless it was deleted meanwhile.
                if app.store.has(NS, &id) {
                    app.store.set(NS, &id, &r)?;
                }
            }
        }
        Ok(())
    }
}

fn alarm(id: &str, r: &Reminder, due: i64, now: i64) -> View {
    let late = now - due > 300;
    let text = Text::new()
        .title("⏰ Pengingat")
        .line(raw(&r.html))
        .when(late, |t| t.hint("Terlambat, karena bot sedang mati saat waktunya tiba."));
    let call = |label: &str, what: &str| Button::call(label, "rem", format!("{id} {what}"));
    let keys = Keyboard::new()
        .row([call("+10 menit", "10m"), call("+1 jam", "1h"), call("Besok", "1d")])
        .row([call("✅ Selesai", "done")]);
    View::new(text).keys(keys)
}

fn add(app: &App, r: &Reminder) -> Result<String> {
    let id = app.store.number(NS)?;
    app.store.set(NS, &id, r)?;
    Ok(id)
}

async fn remind(c: &Ctx) -> Result<()> {
    let (When { at, every }, text) = when::parse(&c.args, &c.app.now())?;
    if matches!(every, Some(Every::Secs(n)) if n < 60) {
        bail!("pengulangan paling cepat tiap 1m");
    }
    let mut html = esc(text);
    if let Some(r) = c.reply().await? {
        if html.is_empty() {
            html = esc(&truncate(r.text(), 500));
        }
        // Only messages in supergroups and channels have links that work.
        if let (PeerKind::Channel, Some(id)) = (r.peer_id().kind(), r.peer_id().bare_id()) {
            let to = link("Buka pesan", &format!("https://t.me/c/{id}/{}", r.id()));
            html = format!("{html}\n{to}").trim().to_string();
        }
    }
    if html.is_empty() {
        bail!("isinya belum ada. Tulis apa yang perlu diingatkan, atau balas sebuah pesan");
    }
    let id = add(&c.app, &Reminder { html, at, every, fired: false })?;
    let mut text = Text::new()
        .title("⏰ Pengingat disimpan")
        .field("Waktu", when::show(at, &c.app.now()))
        .field_opt("Ulang", every.map(Every::label));
    if c.app.assistant.get().is_none() {
        text = text.hint("Dikirim ke Saved Messages sebagai pengingat, supaya muncul notifikasi.");
    }
    c.show(text.line(format!("Batal: {}unremind {id}", c.app.config.prefix))).await
}

fn list(app: &App) -> View {
    let now = app.now();
    let mut all = app.store.numbered::<Reminder>(NS);
    all.retain(|(_, r)| !r.fired);
    if all.is_empty() {
        return Text::new().line("Belum ada pengingat").into();
    }
    all.sort_by_key(|(_, r)| r.at);
    let mut text = Text::new().title("⏰ Pengingat");
    for (id, r) in &all {
        let repeat = r.every.map(|e| format!(" ({})", e.label())).unwrap_or_default();
        let what = truncate(plain(&r.html).lines().next().unwrap_or(""), 60);
        text = text.line(format!("{id}. {}{repeat}: {what}", when::show(r.at, &now)));
    }
    let del = all.iter().take(20).map(|(id, _)| Button::call(format!("🗑 {id}"), "rems", id));
    View::new(text).keys(Keyboard::new().grid(5, del).row([Button::call("✖️ Tutup", CLOSE, "")]))
}

async fn reminders(c: &Ctx) -> Result<()> {
    c.show(list(&c.app)).await
}

async fn unremind(c: &Ctx) -> Result<()> {
    if !c.app.store.remove(NS, &c.args)? {
        bail!("tidak ada pengingat nomor {}", c.args);
    }
    c.say("🗑 Pengingat dihapus").await
}

async fn press_list(p: &Press) -> Result<Answer> {
    p.app.store.remove(NS, &p.arg)?;
    Ok(Answer::View(list(&p.app)))
}

async fn press(p: &Press) -> Result<Answer> {
    let (id, what) = split_first(&p.arg);
    let r: Reminder = p.app.store.get(NS, id).context("pengingat ini sudah dihapus")?;
    let body = Text::new().line(raw(&r.html));
    if what == "done" {
        if r.every.is_none() {
            p.app.store.remove(NS, id)?;
        }
        return Ok(Answer::View(body.hint("✅ Selesai").into()));
    }
    let wait = parse_duration(what).context("tombol tidak dikenal")?;
    let now = p.app.now();
    let at = now.timestamp().as_second() + wait.as_secs() as i64;
    let again = Reminder { at, every: None, fired: false, html: r.html };
    // The series of a repeating reminder goes on; the snooze is an extra one.
    if r.every.is_some() {
        add(&p.app, &again)?;
    } else {
        p.app.store.set(NS, id, &again)?;
    }
    info!("pengingat {id} ditunda {what}");
    Ok(Answer::View(body.hint(format!("⏰ Diingatkan lagi {}", when::show(at, &now))).into()))
}
