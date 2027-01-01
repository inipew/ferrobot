use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use grammers_client::media::Media;
use grammers_session::types::PeerRef;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;
use tracing::{info, warn};

use super::files::fetch;
use crate::app::App;
use crate::cmd;
use crate::ctx::{Ctx, split_first};
use crate::dispatch::explain;
use crate::plugin::{Command, Plugin};
use crate::tasks::Single;
use crate::ui::{Text, View};
use crate::when::{self, Every, When};

const MAX: usize = 20 * 1024 * 1024;
const FORMAT: &str = "ferrobot-backup-1";

const NS: &str = "backup";
/// Automatic backups that stay in the log chat.
const KEEP: usize = 7;
const RETRY: i64 = 3600;
/// Failures in a row before the owner hears about it.
const COMPLAIN: u32 = 3;

#[derive(Default)]
pub struct Backup {
    job: Single,
}

/// When to make one, under `auto`.
#[derive(Serialize, Deserialize, Clone)]
struct Auto {
    at: i64,
    every: Every,
}

/// What was made, under `state`. Belongs to this installation, so it is not part of a backup.
#[derive(Serialize, Deserialize, Clone, Default)]
struct State {
    kept: Vec<(PeerRef, i32)>,
    /// Of the content of the last one, to skip the next if nothing changed.
    hash: u64,
    last: Option<i64>,
    failures: u32,
}

#[async_trait]
impl Plugin for Backup {
    fn name(&self) -> &'static str {
        "backup"
    }
    fn commands(&self) -> Vec<Command> {
        vec![
            cmd!(
                Owner,
                ["backup"],
                "[auto [tiap hari 03:00 | off]]",
                "Kirim backup pengaturan, note, filter, dan skrip ke chat log. Login Telegram tidak ikut. Dengan auto, backup dibuat berkala dan 7 yang terakhir disimpan",
                backup
            ),
            cmd!(
                Owner,
                ["restore"],
                "",
                "Pulihkan data dari file backup yang dibalas. Semua data yang sekarang akan diganti",
                restore
            ),
        ]
    }

    async fn on_tick(&self, app: &Arc<App>) -> Result<()> {
        let Some(auto) = app.store.get::<Auto>(NS, "auto") else { return Ok(()) };
        if app.now().timestamp().as_second() >= auto.at {
            // On its own: a slow upload must not hold up reminders.
            let app = app.clone();
            self.job.start("backup otomatis", async move { run_auto(&app, &auto).await });
        }
        Ok(())
    }
}

async fn run_auto(app: &App, auto: &Auto) -> Result<()> {
    let now = app.now();
    let secs = now.timestamp().as_second();
    let mut state: State = app.store.get(NS, "state").unwrap_or_default();
    let made = make(app, &mut state).await;
    let at = match &made {
        Ok(_) => auto.every.next(auto.at, &now)?,
        Err(_) => secs + RETRY,
    };
    match &made {
        Ok(new) => {
            info!("backup otomatis: {}", if *new { "terkirim" } else { "tidak ada perubahan" });
            (state.last, state.failures) = (Some(secs), 0);
        }
        Err(_) => state.failures += 1,
    }
    app.store.set(NS, "state", &state)?;
    // Unless it was switched off or changed meanwhile.
    if app.store.get::<Auto>(NS, "auto").is_some_and(|a| a.at == auto.at && a.every == auto.every) {
        app.store.set(NS, "auto", &Auto { at, every: auto.every })?;
    }
    let Err(e) = made else { return Ok(()) };
    if state.failures == COMPLAIN {
        // Not to the log chat: that may be the very problem.
        let text = Text::new()
            .title("💾 Backup otomatis terus gagal")
            .line(explain(&e))
            .hint("Dicoba lagi tiap jam. Periksa chat log dengan logchat.");
        app.notify(&View::new(text)).await?;
    }
    Err(e)
}

/// Sends a backup unless nothing changed, then deletes the oldest ones. Returns whether it sent.
async fn make(app: &App, state: &mut State) -> Result<bool> {
    // Creating the log chat is a change too, so that comes first.
    app.log_chat().await?;
    let a = archive(app)?;
    let mut h = DefaultHasher::new();
    // Without its own schedule, which moves on every time.
    for (ns, v) in a.store.as_object().into_iter().flatten().filter(|(ns, _)| *ns != NS) {
        (ns, v.to_string()).hash(&mut h);
    }
    a.scripts.hash(&mut h);
    let hash = h.finish();
    // The last one may have been lost together with the log chat, or deleted by hand.
    if hash == state.hash
        && let Some((chat, id)) = state.kept.last()
        && let Ok(found) = app.client.get_messages_by_id(*chat, &[*id]).await
        && found.into_iter().flatten().any(|m| m.media().is_some())
    {
        return Ok(false);
    }
    state.kept.push(app.log_file(&file_name(app), &serde_json::to_vec_pretty(&a)?).await?);
    state.hash = hash;
    while state.kept.len() > KEEP {
        let (chat, id) = state.kept.remove(0);
        if let Err(e) = app.client.delete_messages(chat, &[id]).await {
            warn!("backup lama tidak bisa dihapus: {e}");
        }
    }
    Ok(true)
}

fn file_name(app: &App) -> String {
    format!("ferrobot-backup-{}.json", app.now().strftime("%Y-%m-%d-%H%M"))
}

fn archive(app: &App) -> Result<Archive> {
    let mut store = app.store.export();
    if let Some(own) = store.get_mut(NS).and_then(Value::as_object_mut) {
        own.remove("state");
    }
    Ok(Archive { format: FORMAT.into(), store, scripts: app.scripts.sources()? })
}

/// For `.status`: whether it is on, failures in a row, and a description.
pub fn summary(app: &App) -> (bool, u32, String) {
    let Some(auto) = app.store.get::<Auto>(NS, "auto") else {
        return (false, 0, "mati".into());
    };
    let state: State = app.store.get(NS, "state").unwrap_or_default();
    let now = app.now();
    let last = state.last.map_or("belum pernah".into(), |t| when::show(t, &now));
    let next = when::show(auto.at, &now);
    let line = format!("{}, terakhir {last}, berikutnya {next}", auto.every.label());
    (true, state.failures, line)
}

async fn automatic(c: &Ctx, args: &str) -> Result<()> {
    match args {
        "" => {}
        "off" => drop(c.app.store.remove(NS, "auto")?),
        _ => {
            let args = if args == "on" { "tiap hari 03:00" } else { args };
            let (When { at, every }, rest) = when::parse(args, &c.app.now())?;
            let every = every.filter(|_| rest.is_empty());
            let every = every.context("jadwalnya tidak dikenali. Contoh: `.backup auto tiap hari 03:00`, atau `.backup auto tiap 12h`")?;
            if matches!(every, Every::Secs(n) if n < 3600) {
                bail!("backup paling sering tiap 1h");
            }
            c.app.store.set(NS, "auto", &Auto { at, every })?;
        }
    }
    let (on, failures, line) = summary(&c.app);
    let text = Text::new()
        .title("💾 Backup otomatis")
        .line(line)
        .when(failures > 0, |t| t.line(format!("⚠️ Gagal {failures} kali berturut-turut")))
        .when(on, |t| {
            t.hint(format!("{KEEP} yang terakhir disimpan. Dilewati kalau tidak ada perubahan."))
        });
    c.show(text).await
}

#[derive(Serialize, Deserialize)]
struct Archive {
    format: String,
    store: Value,
    scripts: BTreeMap<String, String>,
}

async fn backup(c: &Ctx) -> Result<()> {
    match split_first(&c.args) {
        ("", _) => {}
        ("auto" | "otomatis", args) => return automatic(c, args).await,
        _ => bail!("pilihannya `.backup`, atau `.backup auto tiap hari 03:00`"),
    }
    let bytes = serde_json::to_vec_pretty(&archive(&c.app)?)?;
    c.app.log_file(&file_name(&c.app), &bytes).await?;
    c.say("💾 Backup dikirim ke chat log").await
}

async fn restore(c: &Ctx) -> Result<()> {
    let m = c.need_reply().await?;
    // A backup also decides who is a sudo user, so a file made by someone else is not accepted.
    if !c.app.is_mine(&m) || m.forward_header().is_some() || m.via_bot_id().is_some() {
        bail!("file backup harus kiriman kamu sendiri, bukan pesan terusan");
    }
    let Some(Media::Document(doc)) = m.media() else {
        bail!("balas pesan yang berisi file backup")
    };
    if doc.size().is_none_or(|s| s > MAX) {
        bail!("file terlalu besar");
    }
    let bytes = fetch(c, &doc, MAX).await?;
    let a: Archive = serde_json::from_slice(&bytes).context("itu bukan file backup Ferrobot")?;
    if a.format != FORMAT {
        bail!("format backup tidak dikenal: {}", a.format);
    }
    let state: Option<State> = c.app.store.get(NS, "state");
    c.app.store.import(a.store)?;
    if let Some(s) = state {
        c.app.store.set(NS, "state", &s)?;
    }
    let (mut done, mut failed) = (0, vec![]);
    for (name, src) in &a.scripts {
        match c.app.scripts.install(name, src) {
            Ok(()) => done += 1,
            Err(e) => failed.push(format!("{name}: {e:#}")),
        }
    }
    let mut out = format!("✅ Data dipulihkan, {done} skrip dipasang");
    for f in failed {
        out += &format!("\n⚠️ {}", crate::util::esc(&f));
    }
    c.say(out).await
}
