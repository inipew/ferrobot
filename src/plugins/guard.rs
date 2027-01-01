use std::collections::{HashMap, VecDeque};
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
use super::filters::matches;
use super::warns;
use crate::app::App;
use crate::ctx::{Ctx, mention, split_first, topic_of};
use crate::groups::Punish;
use crate::plugin::{ActionFn, Answer, Command, Event, Flow, Plugin, Press};
use crate::ui::{Button, Keyboard, Text, View, code};
use crate::util::{esc, lock};
use crate::{action, cmd};

const NS: &str = "guard";
/// Between two reminders to the same person to join a channel.
const REMIND_EVERY: Duration = Duration::from_secs(60);

/// Rules of one group.
#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct Rules {
    flood: bool,
    /// More than `flood_count` messages within `flood_secs`.
    flood_count: usize,
    flood_secs: u64,
    flood_action: Punish,
    /// Lowercase; matched like filters.
    words: Vec<String>,
    words_action: Punish,
    /// Remove "X joined", "X left" and similar.
    clean: bool,
    must_join: Option<MustJoin>,
}

#[derive(Serialize, Deserialize, Clone)]
struct MustJoin {
    peer: PeerRef,
    username: String,
}

impl Default for Rules {
    fn default() -> Self {
        Self {
            flood: false,
            flood_count: 6,
            flood_secs: 8,
            flood_action: Punish::Mute(Some(3600)),
            words: vec![],
            words_action: Punish::Delete,
            clean: false,
            must_join: None,
        }
    }
}

impl Rules {
    fn load(app: &App, chat: PeerId) -> Option<Self> {
        app.store.get(NS, &chat.to_string())
    }
}

fn change(app: &App, chat: PeerId, f: impl FnOnce(&mut Rules)) -> Result<()> {
    app.store.update(NS, &chat.to_string(), f)
}

/// Recent messages of one person in one group.
#[derive(Default)]
struct Recent {
    /// `(message, when, counts)`; the later parts of an album do not count.
    messages: VecDeque<(i32, Instant, bool)>,
    album: Option<i64>,
    /// Being dealt with until then: what still arrives is only removed.
    caught: Option<Instant>,
}

enum Verdict {
    Fine,
    /// Just crossed the line, with these messages.
    Flood(Vec<i32>),
    /// Late arrival of someone already dealt with.
    Late,
}

impl Recent {
    fn add(&mut self, id: i32, album: Option<i64>, r: &Rules, now: Instant) -> Verdict {
        if self.caught.is_some_and(|t| now < t) {
            return Verdict::Late;
        }
        self.caught = None;
        let counts = album.is_none() || album != self.album;
        self.album = album;
        let window = Duration::from_secs(r.flood_secs);
        self.messages.push_back((id, now, counts));
        while self.messages.front().is_some_and(|(_, t, _)| now.duration_since(*t) > window) {
            self.messages.pop_front();
        }
        if self.messages.iter().filter(|m| m.2).count() <= r.flood_count {
            return Verdict::Fine;
        }
        self.caught = Some(now + Duration::from_secs(10));
        Verdict::Flood(self.messages.drain(..).map(|m| m.0).collect())
    }
}

#[derive(Default)]
pub struct Guard {
    recent: Mutex<HashMap<(PeerId, PeerId), Recent>>,
    reminded: Mutex<HashMap<(PeerId, PeerId), Instant>>,
}

/// Announcements about members and pins, not things like a video chat or a new title.
fn is_noise(a: &tl::enums::MessageAction) -> bool {
    use tl::enums::MessageAction as A;
    matches!(
        a,
        A::ChatAddUser(_)
            | A::ChatDeleteUser(_)
            | A::ChatJoinedByLink(_)
            | A::ChatJoinedByRequest
            | A::PinMessage
    )
}

impl Guard {
    /// Removes a message with a blacklisted word and punishes its author.
    async fn check_words(
        &self,
        app: &Arc<App>,
        m: &Message,
        chat: PeerRef,
        user: PeerId,
        r: &Rules,
    ) -> Result<Flow> {
        if r.words.is_empty() {
            return Ok(Flow::Continue);
        }
        let text = app.whole(m).await.text().to_lowercase();
        let Some(word) = r.words.iter().find(|w| matches(&text, w)) else {
            return Ok(Flow::Continue);
        };
        if app.is_immune(chat, user).await? {
            return Ok(Flow::Continue);
        }
        m.delete().await?;
        info!("blacklist: pesan {user} di {} dihapus", chat.id);
        if r.words_action == Punish::Delete {
            return Ok(Flow::Stop);
        }
        let Some(peer) = app.author(m).await? else { return Ok(Flow::Stop) };
        let who = mention(user, &name_of(app, m).await?);
        let text = if r.words_action == Punish::Warn {
            // The word itself is not repeated in the group.
            warns::add(app, chat, peer, &who, "kata terlarang").await?
        } else {
            let done = r.words_action.apply(app, chat, peer).await?;
            format!("🚫 {who} {done} karena kata terlarang")
        };
        app.send(chat, topic_of(m), &text, None).await?;
        app.log(&format!("🚫 {who} memakai kata terlarang: <code>{}</code>", esc(word))).await?;
        Ok(Flow::Stop)
    }

    async fn check_flood(
        &self,
        app: &Arc<App>,
        m: &Message,
        chat: PeerRef,
        user: PeerId,
        r: &Rules,
    ) -> Result<Flow> {
        let verdict = {
            let mut all = lock(&self.recent);
            if all.len() > 2000 {
                let old = Duration::from_secs(120);
                all.retain(|_, x| x.messages.back().is_some_and(|(_, t, _)| t.elapsed() < old));
            }
            let recent = all.entry((chat.id, user)).or_default();
            recent.add(m.id(), m.grouped_id(), r, Instant::now())
        };
        let ids = match verdict {
            Verdict::Fine => return Ok(Flow::Continue),
            _ if app.is_immune(chat, user).await? => return Ok(Flow::Continue),
            Verdict::Late => {
                m.delete().await?;
                return Ok(Flow::Stop);
            }
            Verdict::Flood(ids) => ids,
        };
        let who = mention(user, &name_of(app, m).await?);
        // First the punishment, which ends the flood; then the cleaning.
        let text = match (r.flood_action, app.author(m).await?) {
            (Punish::Warn, Some(peer)) => warns::add(app, chat, peer, &who, "flood").await?,
            (action, Some(peer)) => {
                format!("🌊 {who} {} karena flood", action.apply(app, chat, peer).await?)
            }
            (_, None) => format!("🌊 {who} ditegur karena flood"),
        };
        app.client.delete_messages(chat, &ids).await?;
        app.send(chat, topic_of(m), &text, None).await?;
        Ok(Flow::Stop)
    }

    async fn check_membership(
        &self,
        app: &Arc<App>,
        m: &Message,
        chat: PeerRef,
        user: PeerId,
        need: &MustJoin,
    ) -> Result<Flow> {
        if app.is_immune(chat, user).await? {
            return Ok(Flow::Continue);
        }
        let Some(peer) = app.author(m).await? else { return Ok(Flow::Continue) };
        if app.is_member(need.peer, peer).await? {
            return Ok(Flow::Continue);
        }
        let who = match app.sender(m).await? {
            Some(u) if u.is_bot() => return Ok(Flow::Continue),
            Some(u) => u.full_name(),
            None => user.to_string(),
        };
        m.delete().await?;
        {
            let mut all = lock(&self.reminded);
            all.retain(|_, t| t.elapsed() < REMIND_EVERY);
            if all.insert((chat.id, user), Instant::now()).is_some() {
                return Ok(Flow::Stop);
            }
        }
        let text = format!(
            "👋 {}, bergabung dulu ke @{} supaya bisa menulis di sini.",
            mention(user, &who),
            esc(&need.username)
        );
        let keys = Keyboard::new()
            .row([Button::url("📢 Gabung", format!("https://t.me/{}", need.username))]);
        app.present(chat, topic_of(m), &View::html(text).keys(keys)).await?;
        Ok(Flow::Stop)
    }
}

async fn name_of(app: &App, m: &Message) -> Result<String> {
    let u = app.sender(m).await?;
    Ok(u.map(|u| u.full_name()).unwrap_or_else(|| "?".into()))
}

/// The author, if rules can apply to them: a person, in a group, who is not the owner.
fn subject(app: &App, m: &Message, mine: bool) -> Option<PeerId> {
    let group = m.peer_id().kind() != PeerKind::User && !app.is_log_chat(m.peer_id());
    m.sender_id().filter(|id| group && !mine && id.kind() == PeerKind::User)
}

#[async_trait]
impl Plugin for Guard {
    fn name(&self) -> &'static str {
        "guard"
    }
    fn commands(&self) -> Vec<Command> {
        vec![
            cmd!(Owner, ["guard"], "", "Buka panel penjaga grup ini", guard),
            cmd!(
                Owner,
                ["antiflood"],
                "[on|off] [6/8] [aksi mute 1h]",
                "Tindak anggota yang mengirim terlalu banyak pesan, misalnya 6/8 untuk lebih dari 6 pesan dalam 8 detik. Aksinya hapus, warn, mute, kick, atau ban",
                antiflood
            ),
            cmd!(
                Owner,
                ["blacklist"],
                "[kata, kata] [aksi warn]",
                "Hapus pesan anggota yang memuat kata ini, juga kalau ditambahkan lewat edit. Tanpa kata, daftarnya ditampilkan",
                blacklist
            ),
            cmd!(
                Owner,
                ["unblacklist"],
                "<kata, kata | semua>",
                "Keluarkan kata dari blacklist",
                unblacklist
            ),
            cmd!(
                Owner,
                ["cleanservice"],
                "[on|off]",
                "Hapus pemberitahuan tentang anggota yang masuk atau keluar, dan tentang pesan yang disematkan",
                cleanservice
            ),
            cmd!(
                Owner,
                ["fsub"],
                "[@channel|off]",
                "Wajibkan anggota bergabung ke sebuah channel sebelum bisa menulis. Kamu harus menjadi admin di channel itu",
                fsub
            ),
        ]
    }

    fn actions(&self) -> Vec<(&'static str, ActionFn)> {
        vec![action!("guard", press)]
    }

    async fn on_message(&self, ev: &Event<'_>) -> Result<Flow> {
        let (app, m) = (ev.app, ev.msg);
        if m.peer_id().kind() == PeerKind::User {
            return Ok(Flow::Continue);
        }
        let Some(r) = Rules::load(app, m.peer_id()) else { return Ok(Flow::Continue) };
        if let Some(a) = m.action() {
            if r.clean && is_noise(a) {
                m.delete().await?;
            }
            // Others, such as greetings, still want to know.
            return Ok(Flow::Continue);
        }
        let Some(user) = subject(app, m, ev.mine) else { return Ok(Flow::Continue) };
        let chat = app.chat_of(m).await?;
        if r.flood && self.check_flood(app, m, chat, user, &r).await? == Flow::Stop {
            return Ok(Flow::Stop);
        }
        if self.check_words(app, m, chat, user, &r).await? == Flow::Stop {
            return Ok(Flow::Stop);
        }
        match &r.must_join {
            Some(need) => self.check_membership(app, m, chat, user, need).await,
            None => Ok(Flow::Continue),
        }
    }

    async fn on_edit(&self, ev: &Event<'_>) -> Result<()> {
        let (app, m) = (ev.app, ev.msg);
        if let Some(user) = subject(app, m, ev.mine)
            && let Some(r) = Rules::load(app, m.peer_id())
        {
            self.check_words(app, m, app.chat_of(m).await?, user, &r).await?;
        }
        Ok(())
    }
}

/// Splits `rest aksi mute 1h` into the rest and the action.
fn split_action(args: &str) -> Result<(&str, Option<Punish>)> {
    let args = args.trim();
    if let Some(a) = args.strip_prefix("aksi ") {
        return Ok(("", Some(Punish::parse(a)?)));
    }
    match args.rsplit_once(" aksi ") {
        Some((rest, a)) => Ok((rest.trim(), Some(Punish::parse(a)?))),
        None => Ok((args, None)),
    }
}

/// `6/8` -> 6 messages in 8 seconds
fn parse_rate(s: &str) -> Option<(usize, u64)> {
    let (n, secs) = s.split_once('/')?;
    let (n, secs) = (n.trim().parse().ok()?, secs.trim().parse().ok()?);
    ((2..=100).contains(&n) && (1..=300).contains(&secs)).then_some((n, secs))
}

fn words(s: &str) -> Vec<String> {
    s.split(',').map(|w| w.trim().to_lowercase()).filter(|w| !w.is_empty()).collect()
}

async fn show(c: &Ctx) -> Result<()> {
    c.show(panel(&c.app, c.msg.peer_id())).await
}

async fn guard(c: &Ctx) -> Result<()> {
    need_group(c)?;
    show(c).await
}

async fn antiflood(c: &Ctx) -> Result<()> {
    need_group(c)?;
    let (rest, action) = split_action(&c.args)?;
    let (mut on, mut rate) = (None, None);
    for w in rest.split_whitespace() {
        match w {
            "on" => on = Some(true),
            "off" => on = Some(false),
            w => {
                rate =
                    Some(parse_rate(w).context(
                        "batasnya tidak dikenali. Contoh: `.antiflood 6/8 aksi mute 1h`",
                    )?);
            }
        }
    }
    // Giving details means wanting it.
    let on = on.or((rate.is_some() || action.is_some()).then_some(true));
    change(&c.app, c.msg.peer_id(), |r| {
        r.flood = on.unwrap_or(r.flood);
        (r.flood_count, r.flood_secs) = rate.unwrap_or((r.flood_count, r.flood_secs));
        r.flood_action = action.unwrap_or(r.flood_action);
    })?;
    show(c).await
}

async fn blacklist(c: &Ctx) -> Result<()> {
    need_group(c)?;
    let (rest, action) = split_action(&c.args)?;
    let new = words(rest);
    if new.is_empty() && action.is_none() {
        let r = Rules::load(&c.app, c.msg.peer_id()).unwrap_or_default();
        let text = Text::new()
            .title("🚫 Blacklist grup ini")
            .field("Aksi", r.words_action.label())
            .items(r.words.iter().map(code))
            .when(r.words.is_empty(), |t| t.hint("Belum ada kata."));
        return c.show(text).await;
    }
    change(&c.app, c.msg.peer_id(), |r| {
        for w in new {
            if !r.words.contains(&w) {
                r.words.push(w);
            }
        }
        r.words_action = action.unwrap_or(r.words_action);
    })?;
    show(c).await
}

async fn unblacklist(c: &Ctx) -> Result<()> {
    need_group(c)?;
    let gone = words(&c.args);
    if gone.is_empty() {
        bail!(
            "katanya belum ditulis. Contoh: `.unblacklist judi, slot`, atau `.unblacklist semua`"
        );
    }
    let all = c.args == "semua";
    let mut n = 0;
    change(&c.app, c.msg.peer_id(), |r| {
        n = r.words.len();
        r.words.retain(|w| !all && !gone.contains(w));
        n -= r.words.len();
    })?;
    c.say(format!("🗑 {n} kata dikeluarkan dari blacklist")).await
}

async fn cleanservice(c: &Ctx) -> Result<()> {
    need_group(c)?;
    let on = match c.args.as_str() {
        "" => return show(c).await,
        "on" => true,
        "off" => false,
        _ => bail!("pilihannya `.cleanservice on` atau `.cleanservice off`"),
    };
    change(&c.app, c.msg.peer_id(), |r| r.clean = on)?;
    show(c).await
}

async fn fsub(c: &Ctx) -> Result<()> {
    need_group(c)?;
    let name = c.args.trim_start_matches("https://t.me/").trim_start_matches('@');
    match name {
        "" => return show(c).await,
        "off" => change(&c.app, c.msg.peer_id(), |r| r.must_join = None)?,
        name => {
            let (p, peer) = c.app.by_username(name).await?;
            if p.id().kind() != PeerKind::Channel {
                bail!("@{name} bukan channel atau grup publik");
            }
            // Only admins can look up members. Without this check everyone would be let through.
            let me = c.app.client.get_permissions(peer, c.app.me.peer).await;
            if !me.is_ok_and(|p| p.is_admin()) {
                bail!("kamu harus menjadi admin di @{name} supaya keanggotaannya bisa diperiksa");
            }
            let need = MustJoin { peer, username: name.into() };
            change(&c.app, c.msg.peer_id(), |r| r.must_join = Some(need))?;
        }
    }
    show(c).await
}

/// Actions offered by the buttons; others are possible by command.
const CYCLE: [Punish; 6] = [
    Punish::Delete,
    Punish::Warn,
    Punish::Mute(Some(3600)),
    Punish::Mute(Some(86400)),
    Punish::Kick,
    Punish::Ban,
];

fn next(p: Punish) -> Punish {
    let i = CYCLE.iter().position(|x| *x == p).map_or(0, |i| (i + 1) % CYCLE.len());
    CYCLE[i]
}

fn panel(app: &App, chat: PeerId) -> View {
    let r = Rules::load(app, chat).unwrap_or_default();
    let p = app.config.prefix;
    let join = r.must_join.as_ref().map(|j| format!("@{}", j.username));
    let text = Text::new()
        .title("🛡 Penjaga grup")
        .switch(
            &format!(
                "Antiflood: {} pesan / {} detik → {}",
                r.flood_count,
                r.flood_secs,
                r.flood_action.label()
            ),
            r.flood,
        )
        .switch(
            &format!("Blacklist: {} kata → {}", r.words.len(), r.words_action.label()),
            !r.words.is_empty(),
        )
        .switch("Bersihkan pesan masuk, keluar, dan sematan", r.clean)
        .switch(&format!("Wajib gabung: {}", join.as_deref().unwrap_or("-")), join.is_some())
        .hint(format!("Admin dan pengguna sudo tidak terkena. Detail: {p}help guard"));
    let call = |label: String, key: &str| Button::call(label, "guard", format!("{chat} {key}"));
    let toggle =
        |label: &str, on, key: &str| Button::toggle(label, on, "guard", format!("{chat} {key}"));
    let keys = Keyboard::new()
        .row([toggle("Antiflood", r.flood, "flood"), toggle("Bersihkan", r.clean, "clean")])
        .row([call(format!("Flood: {}", r.flood_action.label()), "floodact")])
        .row([call(format!("Blacklist: {}", r.words_action.label()), "wordact")])
        .close();
    View::new(text).keys(keys)
}

async fn press(p: &Press) -> Result<Answer> {
    let (chat, key) = split_first(&p.arg);
    let chat = PeerId::from_bot_api_dialog_id(chat.parse()?).context("grup itu tidak dikenali")?;
    let mut known = true;
    change(&p.app, chat, |r| match key {
        "flood" => r.flood = !r.flood,
        "clean" => r.clean = !r.clean,
        "floodact" => r.flood_action = next(r.flood_action),
        "wordact" => r.words_action = next(r.words_action),
        _ => known = false,
    })?;
    if !known {
        warn!("tombol guard tidak dikenal: {key}");
    }
    Ok(Answer::View(panel(&p.app, chat)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments() {
        assert_eq!(
            split_action("6/8 aksi mute 1h").unwrap(),
            ("6/8", Some(Punish::Mute(Some(3600))))
        );
        assert_eq!(split_action("aksi ban").unwrap(), ("", Some(Punish::Ban)));
        assert_eq!(split_action("judi, slot").unwrap(), ("judi, slot", None));
        assert!(split_action("a aksi x").is_err());
        assert_eq!(parse_rate("6/8"), Some((6, 8)));
        assert_eq!(parse_rate("1/8"), None);
        assert_eq!(parse_rate("6"), None);
        assert_eq!(words("Judi, , SLOT "), ["judi", "slot"]);
    }

    #[test]
    fn flood_counting() {
        let r = Rules { flood_count: 3, flood_secs: 5, ..Rules::default() };
        let t = Instant::now();
        let at = |s| t + Duration::from_secs(s);
        let mut x = Recent::default();
        // An album of many parts is one message.
        for id in 0..8 {
            assert!(matches!(x.add(id, Some(1), &r, at(0)), Verdict::Fine));
        }
        assert!(matches!(x.add(10, None, &r, at(1)), Verdict::Fine));
        assert!(matches!(x.add(11, None, &r, at(1)), Verdict::Fine));
        let Verdict::Flood(ids) = x.add(12, None, &r, at(2)) else { panic!() };
        assert_eq!(ids.len(), 11);
        assert!(matches!(x.add(13, None, &r, at(3)), Verdict::Late));
        assert!(matches!(x.add(14, None, &r, at(20)), Verdict::Fine));
        // Slow writers are fine.
        let mut x = Recent::default();
        assert!((0..50).all(|n| matches!(x.add(n, None, &r, at(n as u64 * 2)), Verdict::Fine)));
    }
}
