use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use grammers_client::message::Message;
use grammers_client::tl;
use grammers_session::types::{PeerId, PeerKind, PeerRef};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use super::admin::need_group;
use super::greetings::{joined, left, welcome};
use crate::app::App;
use crate::ctx::{Ctx, mention, peer_name};
use crate::dispatch::explain;
use crate::plugin::{ActionFn, Answer, Command, Event, Flow, Plugin, Press};
use crate::ui::{Button, Keyboard, Text, View};
use crate::util::{PerMinute, Rate, esc, fmt_duration, lock, parse_duration};
use crate::{action, cmd};

/// Settings, by group.
const NS: &str = "captcha";
/// People who still have to answer, by `group:user`.
const WAIT: &str = "captcha:wait";
/// When someone was let through, with the same key.
const PASSED: &str = "captcha:passed";
/// When someone was removed, with the same key.
const FAILED: &str = "captcha:failed";

const DAY: i64 = 86400;
/// Questions posted per minute and group, so that a raid does not flood it.
const PER_MINUTE: usize = 5;
/// Someone whose turn did not come by then has to leave as well.
const MAX_QUEUE: i64 = 600;
/// The bot was off for a while if a deadline is over by this much.
const LATE: i64 = 120;
const TRIES: u8 = 2;

const PICTURES: [(&str, &str); 12] = [
    ("🍎", "apel"),
    ("🐱", "kucing"),
    ("🚗", "mobil"),
    ("⚽", "bola"),
    ("🌙", "bulan"),
    ("🐟", "ikan"),
    ("🏠", "rumah"),
    ("🌵", "kaktus"),
    ("🍌", "pisang"),
    ("✈️", "pesawat"),
    ("🎸", "gitar"),
    ("🐘", "gajah"),
];

#[derive(Serialize, Deserialize, Clone)]
struct Rule {
    secs: u64,
    /// Whoever joined before this is left alone.
    since: i64,
}

#[derive(Serialize, Deserialize, Clone)]
struct Waiting {
    chat: PeerRef,
    title: String,
    user: PeerRef,
    name: String,
    joined: i64,
    /// Index into [`PICTURES`].
    answer: usize,
    tries: u8,
    /// Set once the question is posted.
    until: Option<i64>,
    message: Option<i32>,
}

/// New members stay muted until they press the right button.
pub struct Captcha {
    /// People who may write, and how long to believe that.
    known: Mutex<HashMap<String, Instant>>,
    posted: PerMinute<PeerId>,
    /// One newcomer at a time: the join and the first message can arrive together.
    turn: tokio::sync::Mutex<()>,
}

fn key(chat: PeerId, user: PeerId) -> String {
    format!("{chat}:{user}")
}

/// Whether this person has yet to answer, or was removed because they did not.
pub fn holds(app: &App, chat: PeerId, user: PeerId) -> bool {
    let key = key(chat, user);
    app.store.has(WAIT, &key) || app.store.has(FAILED, &key)
}

#[derive(PartialEq, Debug)]
pub enum Member {
    Gone,
    /// Has restrictions of their own, which must stay.
    Restricted,
    Admin,
    Since(i64),
}

pub async fn member(app: &App, chat: PeerRef, user: PeerRef) -> Result<Member> {
    let request =
        tl::functions::channels::GetParticipant { channel: chat.into(), participant: user.into() };
    let found = match app.client.invoke(&request).await {
        Err(e) if e.is("USER_NOT_PARTICIPANT") => return Ok(Member::Gone),
        other => other?,
    };
    let tl::enums::channels::ChannelParticipant::Participant(p) = found;
    use tl::enums::ChannelParticipant as P;
    Ok(match p.participant {
        P::Participant(p) => Member::Since(p.date as i64),
        P::ParticipantSelf(_) | P::Creator(_) | P::Admin(_) => Member::Admin,
        P::Banned(p) if p.left => Member::Gone,
        P::Banned(_) => Member::Restricted,
        P::Left(_) => Member::Gone,
    })
}

fn question(w: &Waiting, secs: u64) -> View {
    let key = key(w.chat.id, w.user.id);
    let mut shown: Vec<usize> = (0..PICTURES.len()).filter(|i| *i != w.answer).collect();
    fastrand::shuffle(&mut shown);
    shown.truncate(5);
    shown.push(w.answer);
    fastrand::shuffle(&mut shown);
    let time = fmt_duration(Duration::from_secs(secs));
    let html = format!(
        "👋 {}, tekan gambar <b>{}</b> dalam {time} supaya bisa menulis di sini.",
        mention(w.user.id, &w.name),
        PICTURES[w.answer].1
    );
    let button = |i: usize| Button::call(PICTURES[i].0, "captcha", format!("{key}:{i}"));
    let keys = Keyboard::new().grid(3, shown.into_iter().map(button)).row([Button::call(
        "Loloskan (admin)",
        "captcha",
        format!("{key}:ok"),
    )]);
    View::html(html).keys(keys)
}

async fn unmute(app: &App, w: &Waiting) -> Result<()> {
    app.client.set_banned_rights(w.chat, w.user).await?;
    Ok(())
}

async fn delete_question(app: &App, w: &Waiting) {
    if let Some(id) = w.message
        && let Err(e) = app.client.delete_messages(w.chat, &[id]).await
    {
        warn!("captcha: pesan tidak bisa dihapus: {e}");
    }
}

/// Takes someone off the list. Only one caller gets them: a button and the timer may meet.
fn claim(app: &App, w: &Waiting) -> Result<bool> {
    app.store.remove(WAIT, &key(w.chat.id, w.user.id))
}

fn set_passed(app: &App, key: &str) -> Result<()> {
    app.store.set(PASSED, key, &app.now().timestamp().as_second())
}

async fn let_in(app: &Arc<App>, w: &Waiting) -> Result<()> {
    set_passed(app, &key(w.chat.id, w.user.id))?;
    unmute(app, w).await?;
    delete_question(app, w).await;
    welcome(app, w.chat, &w.title, w.user.id).await
}

async fn throw_out(app: &App, w: &Waiting, why: &str) -> Result<()> {
    let now = app.now().timestamp().as_second();
    app.store.set(FAILED, &key(w.chat.id, w.user.id), &now)?;
    delete_question(app, w).await;
    app.client.kick_participant(w.chat, w.user).await?;
    info!("captcha: {} dikeluarkan dari {}, {why}", w.user.id, w.chat.id);
    Ok(())
}

impl Default for Captcha {
    fn default() -> Self {
        Self {
            known: Mutex::default(),
            posted: PerMinute::new(PER_MINUTE),
            turn: Default::default(),
        }
    }
}

impl Captcha {
    fn is_known(&self, key: &str) -> bool {
        let known = lock(&self.known);
        known.get(key).is_some_and(|t| Instant::now() < *t)
    }

    fn know(&self, key: String, secs: u64) {
        let mut known = lock(&self.known);
        if known.len() > 5000 {
            known.retain(|_, t| Instant::now() < *t);
        }
        known.insert(key, Instant::now() + Duration::from_secs(secs));
    }

    fn forget(&self, key: &str) {
        lock(&self.known).remove(key);
    }

    /// Mutes a newcomer and asks the question. Returns whether they have to answer.
    async fn check(
        &self,
        app: &Arc<App>,
        m: &Message,
        chat: PeerRef,
        user: PeerId,
        rule: &Rule,
    ) -> Result<bool> {
        let _turn = self.turn.lock().await;
        let key = key(chat.id, user);
        if app.store.has(WAIT, &key) {
            return Ok(true);
        }
        if self.is_known(&key) {
            return Ok(false);
        }
        if app.is_immune(chat, user).await? {
            self.know(key, 3600);
            return Ok(false);
        }
        // Loads the details of everyone in the message.
        app.author(m).await?;
        let peer = match app.known_peer(user).await {
            Ok(p) => p,
            Err(_) => {
                app.refetch(m).await?;
                app.known_peer(user).await?
            }
        };
        let now = app.now().timestamp().as_second();
        let new = match member(app, chat, peer).await? {
            Member::Since(t) => t >= rule.since && t > now - DAY && !app.store.has(PASSED, &key),
            Member::Admin | Member::Restricted => false,
            Member::Gone => {
                // Comments of people who are not in the group. They may still join.
                self.know(key, 300);
                return Ok(false);
            }
        };
        if !new {
            self.know(key, 3600);
            return Ok(false);
        }
        let person = app.client.resolve_peer(peer).await?;
        if matches!(&person, grammers_client::peer::Peer::User(u) if u.is_bot()) {
            self.know(key, 3600);
            return Ok(false);
        }
        let w = Waiting {
            chat,
            title: m.peer().map(peer_name).unwrap_or_default(),
            user: peer,
            name: peer_name(&person),
            joined: now,
            answer: fastrand::usize(..PICTURES.len()),
            tries: 0,
            until: None,
            message: None,
        };
        // Remembered first: if muting fails or the bot stops now, nobody stays muted unnoticed.
        app.store.set(WAIT, &key, &w)?;
        // Ends by itself, in case this bot never comes back.
        let mute = app.client.set_banned_rights(chat, peer).send_messages(false);
        if let Err(e) = mute.duration(Duration::from_secs(DAY as u64)).await {
            app.store.remove(WAIT, &key)?;
            self.know(key, 600);
            return Err(e.into());
        }
        self.post(app, w, rule).await?;
        Ok(true)
    }

    /// Posts the question if the limit allows it; else the timer tries again.
    async fn post(&self, app: &Arc<App>, mut w: Waiting, rule: &Rule) -> Result<()> {
        if self.posted.hit(w.chat.id) != Rate::Fine {
            return Ok(());
        }
        let sent = match app.assistant.get() {
            Some(bot) => bot.show(app, w.chat, None, &question(&w, rule.secs)).await,
            None => Err(anyhow::anyhow!("bot asisten tidak aktif")),
        };
        let key = key(w.chat.id, w.user.id);
        match sent {
            Ok(id) => {
                w.message = id;
                w.until = Some(app.now().timestamp().as_second() + rule.secs as i64);
                // They may have answered or left in this moment.
                if app.store.has(WAIT, &key) {
                    app.store.set(WAIT, &key, &w)?;
                } else {
                    delete_question(app, &w).await;
                }
                Ok(())
            }
            Err(e) => {
                // Nobody should be stuck because of us.
                if claim(app, &w)? {
                    set_passed(app, &key)?;
                    unmute(app, &w).await?;
                }
                app.log(&format!(
                    "🧩 Captcha tidak bisa tampil di <b>{}</b>, jadi {} diloloskan: {}",
                    esc(&w.title),
                    mention(w.user.id, &w.name),
                    esc(&explain(&e))
                ))
                .await
            }
        }
    }

    async fn overdue(&self, app: &Arc<App>, mut w: Waiting, now: i64) -> Result<()> {
        let id = key(w.chat.id, w.user.id);
        let Some(rule) = app.store.get::<Rule>(NS, &w.chat.id.to_string()) else {
            // Switched off meanwhile.
            return if claim(app, &w)? { let_in(app, &w).await } else { Ok(()) };
        };
        let Some(until) = w.until else {
            if now > w.joined + MAX_QUEUE {
                return match claim(app, &w)? {
                    true => throw_out(app, &w, "antrean penuh").await,
                    false => Ok(()),
                };
            }
            return self.post(app, w, &rule).await;
        };
        if now < until {
            return Ok(());
        }
        if now > until + LATE {
            // Nobody could answer while the bot was off: ask again.
            delete_question(app, &w).await;
            (w.until, w.message, w.joined) = (None, None, now);
            app.store.set(WAIT, &id, &w)?;
            return self.post(app, w, &rule).await;
        }
        let state = member(app, w.chat, w.user).await?;
        if !claim(app, &w)? {
            return Ok(());
        }
        match state {
            Member::Restricted => throw_out(app, &w, "tidak menjawab").await,
            Member::Gone => {
                delete_question(app, &w).await;
                Ok(())
            }
            // An admin lifted the restriction by hand.
            _ => let_in(app, &w).await,
        }
    }
}

#[async_trait]
impl Plugin for Captcha {
    fn name(&self) -> &'static str {
        "captcha"
    }
    fn commands(&self) -> Vec<Command> {
        vec![cmd!(
            Owner,
            ["captcha"],
            "[on|off] [3m]",
            "Bisukan anggota baru sampai dia menekan gambar yang benar. Kalau waktunya habis, dia dikeluarkan. Perlu bot asisten",
            captcha
        )]
    }
    fn public_actions(&self) -> Vec<(&'static str, ActionFn)> {
        vec![action!("captcha", press)]
    }

    async fn on_message(&self, ev: &Event<'_>) -> Result<Flow> {
        let (app, m) = (ev.app, ev.msg);
        if m.peer_id().kind() != PeerKind::Channel {
            return Ok(Flow::Continue);
        }
        let group = m.peer_id();
        let Some(rule) = app.store.get::<Rule>(NS, &group.to_string()) else {
            return Ok(Flow::Continue);
        };
        if let Some(gone) = left(m) {
            if let Some(w) = app.store.get::<Waiting>(WAIT, &key(group, gone))
                && claim(app, &w)?
            {
                delete_question(app, &w).await;
            }
            return Ok(Flow::Continue);
        }
        let people = joined(m);
        if !people.is_empty() {
            let chat = app.chat_of(m).await?;
            // Whoever an admin adds is welcome.
            let by = m.sender_id().filter(|by| !people.contains(by));
            let trusted = match by {
                Some(by) => ev.mine || app.is_immune(chat, by).await?,
                None => false,
            };
            for id in people {
                let key = key(group, id);
                if trusted {
                    set_passed(app, &key)?;
                    continue;
                }
                self.forget(&key);
                app.store.remove(FAILED, &key)?;
                self.check(app, m, chat, id, &rule).await?;
            }
            return Ok(Flow::Continue);
        }
        // Large groups do not announce who joins, so a first message counts too.
        let user = m.sender_id().filter(|id| !ev.mine && id.kind() == PeerKind::User);
        let Some(user) = user.filter(|id| !self.is_known(&key(group, *id))) else {
            return Ok(Flow::Continue);
        };
        if m.action().is_some() || !self.check(app, m, app.chat_of(m).await?, user, &rule).await? {
            return Ok(Flow::Continue);
        }
        m.delete().await?;
        Ok(Flow::Stop)
    }

    async fn on_tick(&self, app: &Arc<App>) -> Result<()> {
        let now = app.now().timestamp().as_second();
        // A few at a time: other plugins wait for this.
        let mut busy = 0;
        // Someone is being asked right now: later. Otherwise they could get two questions.
        let Ok(_turn) = self.turn.try_lock() else { return Ok(()) };
        for key in app.store.keys(WAIT) {
            let Some(w) = app.store.get::<Waiting>(WAIT, &key) else { continue };
            if w.until.is_some_and(|t| now < t) && app.store.has(NS, &w.chat.id.to_string()) {
                continue;
            }
            busy += 1;
            if busy > 10 {
                break;
            }
            if let Err(e) = self.overdue(app, w, now).await {
                warn!("captcha {key}: {e:#}");
            }
        }
        for ns in [PASSED, FAILED] {
            app.store.retain(ns, |_, t: i64| t >= now - DAY)?;
        }
        Ok(())
    }
}

async fn press(p: &Press) -> Result<Answer> {
    let (id, choice) = p.arg.rsplit_once(':').context("tombol tidak valid")?;
    let app = &p.app;
    let Some(mut w) = app.store.get::<Waiting>(WAIT, id) else {
        return Ok(Answer::Toast("Captcha ini sudah selesai".into()));
    };
    if choice == "ok" {
        if !app.is_immune(w.chat, p.from).await? {
            return Ok(Answer::Alert("Tombol ini hanya untuk admin grup.".into()));
        }
    } else if p.from != w.user.id {
        return Ok(Answer::Alert("Captcha ini bukan untukmu.".into()));
    } else if choice.parse() != Ok(w.answer) {
        w.tries += 1;
        if w.tries < TRIES {
            app.store.set(WAIT, id, &w)?;
            let left = TRIES - w.tries;
            return Ok(Answer::Alert(format!("❌ Bukan yang itu. Sisa kesempatan: {left}")));
        }
        if claim(app, &w)? {
            throw_out(app, &w, "salah menjawab").await?;
        }
        return Ok(Answer::Toast("❌ Salah. Gabung lagi kalau mau mencoba sekali lagi.".into()));
    }
    if claim(app, &w)?
        && let Err(e) = let_in(app, &w).await
    {
        app.store.set(WAIT, id, &w)?;
        return Err(e);
    }
    Ok(Answer::Toast("✅ Terverifikasi".into()))
}

async fn captcha(c: &Ctx) -> Result<()> {
    need_group(c)?;
    let group = c.chat_key();
    let old = c.app.store.get::<Rule>(NS, &group);
    let mut on = old.is_some();
    let mut secs = old.as_ref().map_or(180, |r| r.secs);
    for word in c.args.split_whitespace() {
        match word {
            "on" => on = true,
            "off" => on = false,
            w => {
                let d = parse_duration(w).map(|d| d.as_secs()).filter(|n| (60..=3600).contains(n));
                secs =
                    d.context("batas waktunya harus antara 1m dan 1h. Contoh: `.captcha on 3m`")?;
                on = true;
            }
        }
    }
    if !on {
        // The timer lets everyone in who is still waiting.
        c.app.store.remove(NS, &group)?;
    } else if !c.args.is_empty() {
        if c.msg.peer_id().kind() != PeerKind::Channel {
            bail!("grup biasa tidak mendukung ini. Ubah dulu menjadi supergroup");
        }
        if c.app.assistant.get().is_none() {
            bail!("perlu bot asisten. Isi bot_token di config.toml, caranya ada di README");
        }
        // The list is cached for an hour, and the owner may just have become admin.
        c.app.cache.forget_groups().await;
        if !c.app.managed_groups().await?.iter().any(|(g, _)| g.id == c.msg.peer_id()) {
            bail!("kamu harus menjadi admin dengan hak ban di grup ini");
        }
        let since = old.map_or_else(|| c.app.now().timestamp().as_second(), |r| r.since);
        c.app.store.set(NS, &group, &Rule { secs, since })?;
    }
    let queue = format!("{group}:");
    let n = c.app.store.keys(WAIT).iter().filter(|k| k.starts_with(&queue)).count();
    let text = Text::new()
        .title("🧩 Captcha")
        .switch("Aktif di grup ini", on)
        .field("Batas waktu", fmt_duration(Duration::from_secs(secs)))
        .when(on, |t| t.field("Sedang menunggu", n.to_string()));
    c.show(text.hint("Yang ditambahkan admin langsung lolos.")).await
}
