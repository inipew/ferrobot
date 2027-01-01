use std::collections::HashMap;
use std::fmt::Write;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Result, bail};
use async_trait::async_trait;
use grammers_client::message::Message;
use grammers_client::peer::User;
use grammers_session::types::{PeerId, PeerKind};
use serde::{Deserialize, Serialize};
use tracing::info;

use super::content::Content;
use crate::app::App;
use crate::ctx::{Ctx, mention, peer_name, split_first};
use crate::plugin::{ActionFn, Answer, Command, Event, Flow, Plugin, Press};
use crate::ui::{Button, Keyboard, Text, View, raw};
use crate::util::{esc, fmt_duration, lock, parse_duration};
use crate::{action, cmd};

const NS: &str = "afk";
const SETTINGS: &str = "afkset";
/// Senders listed in the summary; more are only counted.
const MAX_MISSED: usize = 40;
const MAX_KEPT: usize = 500;

#[derive(Default)]
pub struct Afk {
    /// Last reply per chat and sender, so that a second person in a group gets one too.
    last: Mutex<HashMap<(PeerId, PeerId), Instant>>,
}

#[derive(Serialize, Deserialize, Clone)]
struct State {
    since: u64,
    #[serde(default)]
    until: Option<u64>,
    #[serde(default)]
    note: Content,
}

/// Messages of one person in one chat while away.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
struct Missed {
    chat: String,
    sender: String,
    /// Ready-made HTML: who, and where.
    label: String,
    count: u32,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn setting(app: &App, key: &str) -> bool {
    app.store.get(SETTINGS, key).unwrap_or(true)
}

fn cooldown(app: &App) -> Duration {
    Duration::from_secs(app.store.get(SETTINGS, "jeda").unwrap_or(300))
}

/// The current state. An AFK whose time is up ends here.
async fn state(app: &App) -> Result<Option<State>> {
    let Some(st) = app.store.get::<State>(NS, "state") else { return Ok(None) };
    if st.until.is_some_and(|t| t <= now()) {
        finish(app).await?;
        return Ok(None);
    }
    Ok(Some(st))
}

fn describe(st: &State) -> String {
    let secs = |s| fmt_duration(Duration::from_secs(s));
    let mut out = format!("💤 Sedang AFK sejak {} yang lalu", secs(now().saturating_sub(st.since)));
    if !st.note.html.is_empty() {
        out += &format!("\n{}", st.note.html);
    }
    if let Some(t) = st.until {
        out += &format!("\nKira-kira kembali {} lagi", secs(t.saturating_sub(now())));
    }
    out
}

/// For pmpermit, whose notice to a stranger also mentions the absence. Records the message too.
pub async fn stranger(app: &App, m: &Message, u: &User) -> Result<Option<String>> {
    let Some(st) = state(app).await? else { return Ok(None) };
    record(app, m, u)?;
    Ok(setting(app, "pm").then(|| describe(&st)))
}

fn record(app: &App, m: &Message, u: &User) -> Result<()> {
    let mut who = mention(u.id(), &u.full_name());
    if m.peer_id().kind() != PeerKind::User {
        let chat = m.peer().map(peer_name).unwrap_or_else(|| "grup".into());
        // Links work in supergroups only.
        match (m.peer_id().kind(), m.peer_id().bare_id()) {
            (PeerKind::Channel, Some(id)) => {
                write!(who, " di <a href=\"https://t.me/c/{id}/{}\">{}</a>", m.id(), esc(&chat))?;
            }
            _ => write!(who, " di {}", esc(&chat))?,
        }
    }
    let new =
        Missed { chat: m.peer_id().to_string(), sender: u.id().to_string(), label: who, count: 1 };
    app.store.update(NS, "missed", |list: &mut Vec<Missed>| add_missed(list, new))
}

fn add_missed(list: &mut Vec<Missed>, new: Missed) {
    let full = list.len() >= MAX_KEPT;
    match list.iter_mut().find(|x| x.chat == new.chat && x.sender == new.sender) {
        // Keeps the first link: that is where to start reading.
        Some(x) => x.count += 1,
        // Everyone in a busy group could mention us for days.
        None if full => {}
        None => list.push(new),
    }
}

/// Ends AFK and puts a summary in the log chat. Safe to call from several tasks: only the one
/// that removes the state goes on.
async fn finish(app: &App) -> Result<()> {
    let st: Option<State> = app.store.get(NS, "state");
    if !app.store.remove(NS, "state")? {
        return Ok(());
    }
    let missed: Vec<Missed> = app.store.get(NS, "missed").unwrap_or_default();
    app.store.remove(NS, "missed")?;
    let gone = st.map_or(0, |s| now().saturating_sub(s.since));
    info!("AFK selesai, {} pengirim tercatat", missed.len());
    app.log(&summary(Duration::from_secs(gone), &missed)).await
}

fn summary(gone: Duration, missed: &[Missed]) -> String {
    let mut out = format!("👋 AFK selesai setelah {}", fmt_duration(gone));
    if missed.is_empty() {
        return out + "\nTidak ada yang mencarimu.";
    }
    out += "\n<b>Yang mencarimu</b>";
    for m in missed.iter().take(MAX_MISSED) {
        out += &format!("\n• {} ({} pesan)", m.label, m.count);
    }
    if missed.len() > MAX_MISSED {
        out += &format!("\n…dan {} lagi", missed.len() - MAX_MISSED);
    }
    out
}

#[async_trait]
impl Plugin for Afk {
    fn name(&self) -> &'static str {
        "afk"
    }
    fn commands(&self) -> Vec<Command> {
        vec![
            cmd!(
                Owner,
                ["afk"],
                "[durasi] [alasan]",
                "Jawab PM dan mention secara otomatis saat kamu tidak di tempat. Berhenti sendiri begitu kamu menulis pesan atau waktunya habis. Balas foto atau stiker untuk melampirkannya",
                afk
            ),
            cmd!(
                Owner,
                ["afkset"],
                "[pm|grup on|off] [jeda 5m]",
                "Atur di mana AFK menjawab, serta jeda sebelum menjawab orang yang sama lagi",
                afkset
            ),
        ]
    }

    fn actions(&self) -> Vec<(&'static str, ActionFn)> {
        vec![action!("afk", press)]
    }

    /// Ends an AFK with a duration on time, also when nobody writes.
    async fn on_tick(&self, app: &Arc<App>) -> Result<()> {
        state(app).await.map(drop)
    }

    async fn on_message(&self, ev: &Event<'_>) -> Result<Flow> {
        let app: &Arc<App> = ev.app;
        if !app.store.has(NS, "state") {
            return Ok(Flow::Continue);
        }
        // Such as "X was removed", which the bot causes by itself when it moderates.
        if ev.mine && ev.msg.action().is_some() {
            return Ok(Flow::Continue);
        }
        if ev.mine {
            // Saved Messages do not count: a note to self is not a sign of being back. Nor does
            // the log chat, where the bot keeps copies of media.
            let id = ev.msg.peer_id();
            if id != app.me.id && !app.is_log_chat(id) && !app.sent_by_bot(ev.msg).await {
                lock(&self.last).clear();
                finish(app).await?;
            }
            return Ok(Flow::Continue);
        }
        let private = ev.msg.peer_id().kind() == PeerKind::User;
        if !(private || ev.msg.mentioned()) {
            return Ok(Flow::Continue);
        }
        let Some(st) = state(app).await? else { return Ok(Flow::Continue) };
        // Only people: bots and service accounts get no reply.
        let Some(user) = app.sender(ev.msg).await? else { return Ok(Flow::Continue) };
        if user.is_bot() || user.verified() || user.support() || user.is_self() {
            return Ok(Flow::Continue);
        }
        record(app, ev.msg, &user)?;
        if !setting(app, if private { "pm" } else { "grup" }) {
            return Ok(Flow::Continue);
        }
        {
            let pause = cooldown(app);
            let mut last = lock(&self.last);
            last.retain(|_, t| t.elapsed() < pause);
            let key = (ev.msg.peer_id(), user.id());
            if last.contains_key(&key) {
                return Ok(Flow::Continue);
            }
            last.insert(key, Instant::now());
        }
        let media = st.note.load_media(app).await.unwrap_or_else(|e| {
            info!("lampiran AFK dilewati: {e:#}");
            None
        });
        app.send(app.chat_of(ev.msg).await?, Some(ev.msg.id()), &describe(&st), media.as_ref())
            .await?;
        Ok(Flow::Continue)
    }
}

/// `2h tidur` -> (2 hours, "tidur"). A unit is required, so `.afk 5 menit` is just a reason.
fn split_time(args: &str) -> (Option<u64>, &str) {
    let (first, rest) = split_first(args);
    match parse_duration(first).filter(|_| first.ends_with(|c: char| c.is_ascii_alphabetic())) {
        Some(d) if !d.is_zero() => (Some(d.as_secs()), rest),
        _ => (None, args),
    }
}

async fn afk(c: &Ctx) -> Result<()> {
    let (secs, reason) = split_time(&c.args);
    let mut note = match c.reply().await? {
        Some(_) => Content::capture(c, "").await?,
        None => Content::default(),
    };
    if !reason.is_empty() {
        note.html = esc(reason);
    }
    let until = secs.map(|s| now().saturating_add(s));
    c.app.store.remove(NS, "missed")?;
    c.app.store.set(NS, "state", &State { since: now(), until, note })?;
    let end = match secs {
        Some(s) => format!("AFK berhenti {} lagi, atau saat", fmt_duration(Duration::from_secs(s))),
        None => "AFK berhenti saat".into(),
    };
    c.say(format!("💤 AFK aktif. {end} kamu menulis pesan di chat mana pun.")).await
}

async fn afkset(c: &Ctx) -> Result<()> {
    let (key, value) = split_first(&c.args);
    let key = if key == "group" { "grup" } else { key };
    match (key, value) {
        ("", _) => {}
        ("pm" | "grup", "on" | "off") => c.app.store.set(SETTINGS, key, &(value == "on"))?,
        ("jeda", v) => match parse_duration(v) {
            Some(d) => c.app.store.set(SETTINGS, "jeda", &d.as_secs())?,
            None => bail!("jedanya tidak dikenali. Contoh: `.afkset jeda 10m`"),
        },
        _ => bail!(
            "pengaturan itu tidak ada. Contoh: `.afkset pm off`, `.afkset grup on`, atau `.afkset jeda 10m`"
        ),
    }
    c.show(panel(&c.app).await?).await
}

const PAUSES: [u64; 4] = [60, 300, 900, 3600];

async fn panel(app: &App) -> Result<View> {
    let (pm, group) = (setting(app, "pm"), setting(app, "grup"));
    let pause = cooldown(app);
    let mut text = Text::new()
        .title("💤 Pengaturan AFK")
        .switch("Jawab PM", pm)
        .switch("Jawab mention di grup", group)
        .field("Jeda per orang", fmt_duration(pause))
        .blank();
    text = match state(app).await? {
        Some(st) => text.line(raw(describe(&st))),
        None => text.line("Saat ini kamu tidak AFK."),
    };
    let keys = Keyboard::new()
        .row([Button::toggle("PM", pm, "afk", "pm"), Button::toggle("Grup", group, "afk", "grup")])
        .grid(
            4,
            PAUSES.map(|s| {
                let d = Duration::from_secs(s);
                let mark = if d == pause { "• " } else { "" };
                Button::call(format!("{mark}{}", fmt_duration(d)), "afk", format!("jeda {s}"))
            }),
        )
        .close();
    Ok(View::new(text).keys(keys))
}

async fn press(p: &Press) -> Result<Answer> {
    let store = &p.app.store;
    match split_first(&p.arg) {
        (key @ ("pm" | "grup"), "") => store.set(SETTINGS, key, &!setting(&p.app, key))?,
        ("jeda", v) => store.set(SETTINGS, "jeda", &v.parse::<u64>()?)?,
        _ => bail!("tombol tidak dikenal"),
    }
    Ok(Answer::View(panel(&p.app).await?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_and_reason() {
        assert_eq!(split_time("2h tidur siang"), (Some(7200), "tidur siang"));
        assert_eq!(split_time("30m"), (Some(1800), ""));
        assert_eq!(split_time("5 menit lagi"), (None, "5 menit lagi"));
        assert_eq!(split_time("makan"), (None, "makan"));
        assert_eq!(split_time(""), (None, ""));
    }

    #[test]
    fn missed_messages_are_grouped() {
        let m = |chat: &str, sender: &str| Missed {
            chat: chat.into(),
            sender: sender.into(),
            label: sender.into(),
            count: 1,
        };
        let mut l = vec![];
        for x in [m("1", "a"), m("1", "a"), m("2", "a")] {
            add_missed(&mut l, x);
        }
        assert_eq!(l.iter().map(|x| x.count).collect::<Vec<_>>(), [2, 1]);
        assert!(summary(Duration::from_secs(60), &l).contains("a (2 pesan)"));
    }
}
