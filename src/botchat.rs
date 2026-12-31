//! What the helper bot does in private chats: it passes messages between strangers and the
//! owner, answers custom commands, and hands out shared files.
//!
//! Everything stored here belongs to one bot, because message IDs mean nothing to another one.
//! Hence the bot's ID in the namespaces.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use grammers_client::media::Media;
use grammers_client::message::{InputMessage, Message};
use grammers_client::peer::{Peer, User};
use grammers_client::tl;
use grammers_session::types::{PeerId, PeerKind, PeerRef};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

use crate::app::{App, MARK, guard};
use crate::assistant::Assistant;
use crate::ctx::{html_of, mention};
use crate::dispatch::explain;
use crate::plugins::content::Content;
use crate::ui::{Button, Keyboard, Text, View, code, plain, raw, truncate};
use crate::util::esc;

/// Forwarded messages that can still be answered.
const REMEMBER: usize = 1000;
/// Messages one person may send per minute before the bot stops reacting to them.
const PER_MINUTE: usize = 20;
/// After this long, or when someone else writes, the bot says again who is writing.
const INTRODUCE: Duration = Duration::from_secs(1800);
/// Names the owner uses in the chat with the bot.
pub const RESERVED: [&str; 3] = ["ban", "unban", "info"];

/// Something the bot can send: the media is the ID of a copy in the owner's chat with the bot.
/// The bot cannot use files that only the account has seen.
#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Item {
    pub html: String,
    pub media: Option<i32>,
}

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Share {
    pub items: Vec<Item>,
    pub opened: u64,
}

/// A message in the owner's chat with the bot, and the one it stands for.
#[derive(Serialize, Deserialize, Clone)]
struct Link {
    here: i32,
    user: PeerId,
    there: i32,
}

#[derive(Default)]
pub struct State {
    /// Copies of files on their way to the bot, by the ID of the file. That one is the same for
    /// every account, unlike the ID of the message.
    saving: Mutex<HashMap<i64, oneshot::Sender<i32>>>,
    recent: Mutex<HashMap<PeerId, VecDeque<Instant>>>,
    last: Mutex<Option<(PeerId, Instant)>>,
    /// Keeps introductions and messages in order.
    passing: tokio::sync::Mutex<()>,
}

fn file_id(m: &Media) -> Option<i64> {
    match m {
        Media::Photo(p) => Some(p.id()),
        Media::Document(d) => Some(d.id()),
        Media::Sticker(s) => Some(s.document.id()),
        _ => None,
    }
}

/// The file in a message, if it is of a kind that can be copied.
pub fn file_of(m: &Message) -> Option<Media> {
    m.media().filter(|x| file_id(x).is_some())
}

/// `/name@bot args`
fn parse(text: &str) -> Option<(String, &str)> {
    let body = text.strip_prefix('/')?;
    let (head, args) = body.split_once(char::is_whitespace).unwrap_or((body, ""));
    let name = head.split('@').next().unwrap_or_default();
    (!name.is_empty()).then(|| (name.to_lowercase(), args.trim()))
}

impl State {
    /// `Some(true)` the first time someone is over the limit, `Some(false)` after that.
    fn too_fast(&self, who: PeerId) -> Option<bool> {
        let minute = Duration::from_secs(60);
        let mut all = self.recent.lock().unwrap_or_else(|e| e.into_inner());
        if all.len() > 2000 {
            all.retain(|_, q| q.back().is_some_and(|t| t.elapsed() < minute));
        }
        let q = all.entry(who).or_default();
        while q.front().is_some_and(|t| t.elapsed() >= minute) {
            q.pop_front();
        }
        if q.len() > PER_MINUTE {
            return Some(false);
        }
        q.push_back(Instant::now());
        (q.len() > PER_MINUTE).then_some(true)
    }

    fn must_introduce(&self, who: PeerId) -> bool {
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        let known = last.is_some_and(|(id, at)| id == who && at.elapsed() < INTRODUCE);
        *last = Some((who, Instant::now()));
        !known
    }
}

impl Assistant {
    /// Settings, namely `on` for passing on messages.
    pub fn ns(&self) -> String {
        format!("bot:{}", self.id)
    }
    pub fn ns_commands(&self) -> String {
        format!("bot:{}:commands", self.id)
    }
    pub fn ns_shares(&self) -> String {
        format!("bot:{}:shares", self.id)
    }
    /// User ID -> name.
    pub fn ns_banned(&self) -> String {
        format!("bot:{}:banned", self.id)
    }

    pub fn relays(&self, app: &App) -> bool {
        app.store.get(&self.ns(), "on").unwrap_or(false)
    }

    /// Gives the bot a copy of a file and returns the ID it has there.
    pub async fn save_file(&self, app: &App, media: &Media) -> Result<i32> {
        let id = file_id(media).context("jenis media itu tidak bisa disimpan")?;
        let (tx, rx) = oneshot::channel();
        let lock = || self.state.saving.lock().unwrap_or_else(|e| e.into_inner());
        if lock().insert(id, tx).is_some() {
            bail!("file itu sedang disimpan");
        }
        let note = guard("📎 Salinan untuk bot, jangan dihapus", app.config.prefix);
        let out = InputMessage::new().html(note).copy_media(media);
        let sent = match self.peer(app).await {
            Ok(bot) => app.client.send_message(bot, out).await.map_err(Into::into),
            Err(e) => Err(e),
        };
        if let Err(e) = sent {
            lock().remove(&id);
            return Err(e);
        }
        let got = tokio::time::timeout(Duration::from_secs(20), rx).await;
        lock().remove(&id);
        got.ok().and_then(Result::ok).context("bot asisten tidak menerima salinan filenya")
    }

    async fn deliver(
        &self,
        app: &App,
        to: PeerId,
        reply_to: Option<i32>,
        view: &View,
        media: Option<i32>,
    ) -> Result<()> {
        let mut out = InputMessage::new()
            .html(guard(&view.html, app.config.prefix))
            .link_preview(false)
            .reply_to(reply_to);
        if let Some(k) = view.keys.markup()? {
            out = out.reply_markup(k);
        }
        if let Some(id) = media {
            let owner = app.me.id.to_ambient_ref();
            let found = self.client.get_messages_by_id(owner, &[id]).await?;
            let m = found.into_iter().next().flatten().and_then(|m| m.media());
            out = out.copy_media(&m.context("salinan filenya di chat bot sudah terhapus")?);
        }
        self.client.send_message(to.to_ambient_ref(), out).await?;
        Ok(())
    }

    async fn say(&self, app: &App, to: PeerId, html: &str) -> Result<()> {
        self.deliver(app, to, None, &View::html(html), None).await
    }

    /// The person on the other side. Short updates come without details, as in `App::sender`.
    async fn person(&self, m: &Message) -> Result<Option<User>> {
        if let Some(Peer::User(u)) = m.peer() {
            return Ok(Some(u.clone()));
        }
        let chat: PeerRef = m.peer_id().to_ambient_ref();
        let found = self.client.get_messages_by_id(chat, &[m.id()]).await?;
        Ok(match found.into_iter().next().flatten().as_ref().and_then(|m| m.peer()) {
            Some(Peer::User(u)) => Some(u.clone()),
            _ => None,
        })
    }

    pub async fn on_message(&self, app: &Arc<App>, m: &Message) -> Result<()> {
        if m.outgoing() || m.action().is_some() || m.peer_id().kind() != PeerKind::User {
            return Ok(());
        }
        if m.peer_id() == app.me.id {
            if let Err(e) = self.owner_wrote(app, m).await {
                self.say(app, app.me.id, &format!("❌ {}", esc(&explain(&e)))).await?;
            }
            return Ok(());
        }
        self.stranger_wrote(app, m).await
    }

    async fn stranger_wrote(&self, app: &Arc<App>, m: &Message) -> Result<()> {
        let from = m.peer_id();
        if app.store.has(&self.ns_banned(), &from.to_string()) {
            return Ok(());
        }
        if let Some(first) = self.state.too_fast(from) {
            if first {
                self.say(app, from, "⏳ Terlalu cepat. Tunggu sebentar, lalu kirim lagi.").await?;
            }
            return Ok(());
        }
        if let Some((name, args)) = parse(m.text()) {
            if name == "start" && !args.is_empty() {
                return self.open(app, from, args).await;
            }
            if self.command(app, m, &name).await? {
                return Ok(());
            }
            if name == "start" {
                // Without anything to offer the bot stays silent.
                return match self.relays(app) {
                    true => self.say(app, from, "👋 Halo! Tulis pesanmu di sini, nanti diteruskan.").await,
                    false => Ok(()),
                };
            }
        }
        if !self.relays(app) {
            return Ok(());
        }
        self.pass_on(app, m).await
    }

    /// Shows a stranger's message to the owner.
    async fn pass_on(&self, app: &App, m: &Message) -> Result<()> {
        let _turn = self.state.passing.lock().await;
        let from = m.peer_id();
        let owner = app.me.id.to_ambient_ref();
        if self.state.must_introduce(from) {
            let user = self.person(m).await?;
            let name = user.as_ref().map_or_else(|| from.to_string(), |u| u.full_name());
            let text = Text::new()
                .line(raw(format!("👤 {}", mention(from, &name))))
                .field_opt("Username", user.and_then(|u| u.username().map(|n| format!("@{n}"))))
                .field("ID", code(from.to_string()))
                .hint("Reply ke pesannya di bawah untuk menjawab.");
            let keys = Keyboard::new().row([Button::call("🚫 Blokir", "botban", from.to_string())]);
            let id = self.tell(app, &View::new(text).keys(keys)).await?;
            self.remember(app, id, m)?;
        }
        let sent = self.client.forward_messages(owner, &[m.id()], from.to_ambient_ref()).await?;
        let sent = sent.into_iter().next().flatten().context("pesan tidak bisa diteruskan")?;
        self.remember(app, sent.id(), m)
    }

    fn remember(&self, app: &App, here: i32, m: &Message) -> Result<()> {
        app.store.update(&self.ns(), "links", |l: &mut VecDeque<Link>| {
            l.push_back(Link { here, user: m.peer_id(), there: m.id() });
            while l.len() > REMEMBER {
                l.pop_front();
            }
        })
    }

    /// Whose message the owner replies to.
    fn origin(&self, app: &App, m: &Message) -> Option<Link> {
        let here = m.reply_to_message_id()?;
        let all: VecDeque<Link> = app.store.get(&self.ns(), "links")?;
        all.into_iter().rev().find(|l| l.here == here)
    }

    async fn owner_wrote(&self, app: &Arc<App>, m: &Message) -> Result<()> {
        if let Some(id) = m.media().as_ref().and_then(file_id) {
            let waiting = self.state.saving.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
            if let Some(tx) = waiting {
                let _ = tx.send(m.id());
                return Ok(());
            }
        }
        let origin = self.origin(app, m);
        if let Some((name, args)) = parse(m.text()) {
            match (name.as_str(), args) {
                ("start", "") => return self.tell_owner(app, &crate::plugins::core::menu(app)).await,
                ("start", code) => return self.open(app, app.me.id, code).await,
                ("ban" | "unban" | "info", _) => {
                    let who = match (&origin, args.parse()) {
                        (Some(l), _) => l.user,
                        (None, Ok(id)) => PeerId::user(id).context("ID tidak valid")?,
                        _ => bail!("reply ke pesan orangnya, atau tulis ID-nya"),
                    };
                    return self.manage(app, &name, who).await;
                }
                _ if origin.is_none() => {
                    if !self.command(app, m, &name).await? {
                        bail!("tidak ada command /{name}");
                    }
                    return Ok(());
                }
                _ => {}
            }
        }
        // The account handles these itself: its own commands, and what they put here.
        let text = m.text();
        let note = |n: &str| app.store.has("notes", &n.to_lowercase());
        if text.starts_with(app.config.prefix) || text.strip_prefix('#').is_some_and(note) {
            return Ok(());
        }
        let Some(to) = origin else {
            if self.relays(app) && !text.starts_with(MARK) && m.via_bot_id().is_none() {
                bail!("untuk siapa? Reply ke pesan orangnya");
            }
            return Ok(());
        };
        if m.via_bot_id().is_some() {
            bail!("pesan bertombol tidak bisa diteruskan");
        }
        let media = file_of(m);
        let html = html_of(m).trim_start_matches(MARK).to_string();
        if html.is_empty() && media.is_none() {
            bail!("jenis pesan itu tidak bisa diteruskan");
        }
        let id = media.map(|_| m.id());
        let sent = self.deliver(app, to.user, Some(to.there), &View::html(html), id).await;
        sent.map_err(|e| match e.downcast_ref::<grammers_client::InvocationError>() {
            Some(x) if x.is("USER_IS_BLOCKED") => anyhow!("tidak terkirim: orang itu memblokir bot"),
            _ => anyhow!("tidak terkirim: {}", explain(&e)),
        })
    }

    async fn manage(&self, app: &App, what: &str, who: PeerId) -> Result<()> {
        let key = who.to_string();
        let banned = app.store.has(&self.ns_banned(), &key);
        let answer = match what {
            "ban" => self.ban(app, who)?,
            "unban" if app.store.remove(&self.ns_banned(), &key)? => "✅ Blokir dicabut".into(),
            "unban" => bail!("dia tidak diblokir"),
            _ => format!(
                "👤 {}\nID: <code>{key}</code>\nDiblokir: {}",
                mention(who, &key),
                if banned { "ya" } else { "tidak" }
            ),
        };
        self.say(app, app.me.id, &answer).await
    }

    pub fn ban(&self, app: &App, who: PeerId) -> Result<String> {
        if who == app.me.id {
            bail!("itu kamu sendiri");
        }
        app.store.set(&self.ns_banned(), &who.to_string(), &true)?;
        Ok(format!("🚫 <code>{who}</code> diblokir dari bot. Cabut dengan /unban {who}"))
    }

    /// Runs a custom command, `false` if there is none.
    async fn command(&self, app: &Arc<App>, m: &Message, name: &str) -> Result<bool> {
        let Some(item) = app.store.get::<Item>(&self.ns_commands(), name) else { return Ok(false) };
        let user = match item.html.contains('{') {
            true => self.person(m).await?,
            false => None,
        };
        let content = Content { html: item.html, ..Content::default() };
        let (html, keys) = Keyboard::extract(&content.render(app, user.as_ref(), &self.username));
        self.deliver(app, m.peer_id(), None, &View::html(html).keys(keys), item.media).await?;
        Ok(true)
    }

    /// Sends what is behind a link.
    async fn open(&self, app: &App, to: PeerId, code: &str) -> Result<()> {
        let ns = self.ns_shares();
        let Some(share) = app.store.get::<Share>(&ns, code) else {
            return self.say(app, to, "🔗 Link ini tidak berlaku lagi.").await;
        };
        for item in &share.items {
            if let Err(e) = self.deliver(app, to, None, &View::html(&item.html), item.media).await {
                self.say(app, to, "😕 Filenya sedang tidak bisa dikirim.").await?;
                return Err(e.context(format!("link {code}")));
            }
        }
        // Not `update`: it would bring back a link that was removed meanwhile.
        if to != app.me.id && app.store.has(&ns, code) {
            app.store.update(&ns, code, |s: &mut Share| s.opened += 1)?;
        }
        Ok(())
    }

    /// Updates the list that Telegram shows when someone types `/`.
    pub async fn publish_commands(&self, app: &App) -> Result<()> {
        let ns = self.ns_commands();
        let commands = app.store.keys(&ns).into_iter().take(100).map(|command| {
            let item: Item = app.store.get(&ns, &command).unwrap_or_default();
            let text = plain(&Keyboard::extract(&item.html).0);
            let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("Kirim file");
            let description = truncate(line, 60);
            tl::types::BotCommand { ephemeral: false, command, description }.into()
        });
        let request = tl::functions::bots::SetBotCommands {
            scope: tl::enums::BotCommandScope::Default,
            lang_code: String::new(),
            commands: commands.collect(),
        };
        self.client.invoke(&request).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands() {
        assert_eq!(parse("/Harga@asisten_bot  a b"), Some(("harga".into(), "a b")));
        assert_eq!(parse("/start"), Some(("start".into(), "")));
        for t in ["halo", "/", "/ x", ""] {
            assert_eq!(parse(t), None, "{t}");
        }
    }

    #[test]
    fn limits_are_per_person() {
        let (s, a, b) = (State::default(), PeerId::user(1).unwrap(), PeerId::user(2).unwrap());
        assert!((0..PER_MINUTE).all(|_| s.too_fast(a).is_none()));
        assert_eq!((s.too_fast(a), s.too_fast(a), s.too_fast(b)), (Some(true), Some(false), None));
        assert!(s.must_introduce(a) && !s.must_introduce(a) && s.must_introduce(b));
    }
}
