use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use grammers_client::media::Media;
use grammers_client::message::{InputMessage, InputRichMessage, Message};
use grammers_client::parsers::parse_html_message;
use grammers_client::peer::{Peer, User};
use grammers_client::{Client, InvocationError, tl};
use grammers_session::Session;
use grammers_session::types::{PeerId, PeerKind, PeerRef};
use tokio::sync::mpsc;

use crate::assistant::Assistant;
use crate::config::Config;
use crate::groups::Cache;
use crate::plugin::Registry;
use crate::script::Scripts;
use crate::session::FileSession;
use crate::store::Store;
use crate::tasks::Tasks;
use crate::ui::{View, complete, is_partial};
use crate::util::lock;
use crate::web::Web;

/// Invisible WORD JOINER put in front of everything the bot sends by itself.
///
/// The bot sees its own messages as updates. Without the mark, a saved note or an auto-reply
/// whose text looks like `.sh ...` would run as if the owner had typed it.
pub const MARK: char = '\u{2060}';

/// How long details of a sender (name, contact, bot...) are reused.
const USER_TTL: Duration = Duration::from_secs(300);

/// Store namespace of the log chat.
pub const LOG: &str = "log";

pub enum Control {
    Restart,
    Shutdown,
}

pub struct Me {
    pub id: PeerId,
    pub name: String,
    /// Saved Messages. Always this, never `PeerId::self_user()`: that placeholder has a
    /// different ID, so grammers would not find messages and details fetched with it.
    pub peer: PeerRef,
    /// Premium accounts may send rich messages themselves.
    pub premium: AtomicBool,
}

pub struct App {
    pub client: Client,
    pub session: Arc<FileSession>,
    pub store: Arc<Store>,
    pub config: Config,
    pub me: Me,
    pub started: Instant,
    pub registry: Registry,
    pub scripts: Scripts,
    pub control: mpsc::Sender<Control>,
    /// This program, which `.update` replaces.
    pub exe: PathBuf,
    users: Mutex<HashMap<PeerId, (User, Instant)>>,
    pub tasks: Tasks,
    pub web: Web,
    pub cache: Cache,
    zone: jiff::tz::TimeZone,
    pub assistant: OnceLock<Arc<Assistant>>,
    /// Creating the log chat must happen once only.
    log_turn: tokio::sync::Mutex<()>,
    /// Texts of the last commands and their messages, see `dispatch::edited`.
    pub ran: Mutex<VecDeque<((PeerId, i32), String)>>,
    /// Messages recently sent by `send`.
    sent: Mutex<VecDeque<(PeerId, i32)>>,
}

impl App {
    pub fn new(
        client: Client,
        session: Arc<FileSession>,
        config: Config,
        me: Me,
        control: mpsc::Sender<Control>,
    ) -> Result<Self> {
        let store = Arc::new(Store::open(config.store_file())?);
        let zone = config.zone()?;
        let web = Web::new(config.web_proxy.as_deref())?;
        Ok(Self {
            client,
            session,
            scripts: Scripts::new(config.scripts_dir(), store.clone(), zone.clone()),
            store,
            config,
            me,
            started: Instant::now(),
            registry: Registry::new(crate::plugins::all()),
            control,
            exe: crate::update::exe()?.into(),
            users: Mutex::default(),
            tasks: Tasks::default(),
            web,
            cache: Cache::default(),
            zone,
            ran: Mutex::default(),
            sent: Mutex::default(),
            assistant: OnceLock::new(),
            log_turn: Default::default(),
        })
    }

    pub fn now(&self) -> jiff::Zoned {
        jiff::Zoned::now().with_time_zone(self.zone.clone())
    }

    pub fn is_reserved(&self, command: &str) -> bool {
        self.registry.find(command).is_some()
    }

    /// Whether the logged-in account wrote this message. Telegram does not set the outgoing flag
    /// in Saved Messages, hence the second check.
    pub fn is_mine(&self, m: &Message) -> bool {
        m.outgoing() || (m.peer_id() == self.me.id && m.forward_header().is_none())
    }

    /// Someone or something with a public name, without the `@`.
    pub async fn by_username(&self, name: &str) -> Result<(Peer, PeerRef)> {
        let p = self.client.resolve_username(name).await?;
        let p = p.with_context(|| format!("@{name} tidak ditemukan"))?;
        let peer = p.to_ref().await.map_err(|e| anyhow!("{e}"))?;
        Ok((p, peer.with_context(|| format!("@{name} tidak bisa diakses"))?))
    }

    pub async fn chat_of(&self, m: &Message) -> Result<PeerRef> {
        if let Some(r) = m.peer_ref().await.map_err(|e| anyhow!("{e}"))? {
            return Ok(r);
        }
        if m.peer_id().kind() == PeerKind::User {
            // A stranger's first message, see `sender`: fetching it also stores their access hash.
            self.refetch(m).await?;
        }
        self.known_peer(m.peer_id()).await
    }

    /// The person who wrote `m`; `None` for channels and anonymous admins.
    ///
    /// Telegram delivers most private messages, and those of small groups, in a short form
    /// without any details about the sender. `m.sender()` is then `None` although there is one,
    /// so the message has to be fetched again in full.
    pub async fn sender(&self, m: &Message) -> Result<Option<User>> {
        let Some(id) = m.sender_id().filter(|id| id.kind() == PeerKind::User) else {
            return Ok(None);
        };
        if let Some(Peer::User(u)) = m.sender() {
            self.remember(u.clone());
            return Ok(Some(u.clone()));
        }
        let known = lock(&self.users).get(&id).cloned();
        if let Some((u, at)) = known
            && at.elapsed() < USER_TTL
        {
            return Ok(Some(u));
        }
        let full = self.refetch(m).await?;
        let user = match full.as_ref().and_then(|m| m.sender()) {
            Some(Peer::User(u)) => Some(u.clone()),
            _ => None,
        };
        if let Some(u) = &user {
            self.remember(u.clone());
        }
        Ok(user)
    }

    fn remember(&self, u: User) {
        let mut users = lock(&self.users);
        if users.len() > 2000 {
            users.retain(|_, (_, at)| at.elapsed() < USER_TTL);
        }
        users.insert(u.id(), (u, Instant::now()));
    }

    /// The message with all of its content: Telegram delivers only the start of a long rich
    /// message. If the rest is not to be had, that start has to do.
    pub async fn whole<'a>(&self, m: &'a Message) -> Cow<'a, Message> {
        if !is_partial(m) {
            return Cow::Borrowed(m);
        }
        let fetch = async {
            let peer = self.chat_of(m).await?.into();
            let ask = tl::functions::messages::GetRichMessage { peer, id: m.id() };
            use tl::enums::messages::Messages as M;
            let found = match self.client.invoke(&ask).await? {
                M::Messages(x) => x.messages,
                M::Slice(x) => x.messages,
                M::ChannelMessages(x) => x.messages,
                M::NotModified(_) => vec![],
            };
            let rich = found.into_iter().find_map(|m| match m {
                tl::enums::Message::Message(m) => m.rich_message,
                _ => None,
            });
            rich.context("isinya tidak ada")
        };
        match fetch.await {
            Ok(rich) => Cow::Owned(complete(m.clone(), rich)),
            Err(e) => {
                tracing::warn!("pesan panjang hanya terbaca sebagian: {e:#}");
                Cow::Borrowed(m)
            }
        }
    }

    pub async fn refetch(&self, m: &Message) -> Result<Option<Message>> {
        let chat = match m.peer_id().kind() {
            PeerKind::Channel => self.known_peer(m.peer_id()).await?,
            // Only used to compare IDs: outside of channels, messages are found by ID alone.
            _ => m.peer_id().to_ambient_ref(),
        };
        let found = self.client.get_messages_by_id(chat, &[m.id()]).await?;
        Ok(found.into_iter().next().flatten())
    }

    /// The chat for summaries, notices, backups and copies of media. Created on first use: a
    /// private channel with only the owner in it. `.logchat` picks another one.
    pub async fn log_chat(&self) -> Result<PeerRef> {
        let _turn = self.log_turn.lock().await;
        if let Some(p) = self.store.get(LOG, "chat") {
            return Ok(p);
        }
        let made = self
            .client
            .invoke(&tl::functions::channels::CreateChannel {
                broadcast: true,
                megagroup: false,
                for_import: false,
                forum: false,
                title: "Ferrobot Log".into(),
                about: "Catatan otomatis dan penyimpanan media Ferrobot. Jangan dihapus.".into(),
                geo_point: None,
                address: None,
                ttl_period: None,
            })
            .await
            .context("tidak bisa membuat channel log")?;
        let chat = match made {
            tl::enums::Updates::Updates(u) => u.chats.into_iter().next(),
            _ => None,
        };
        let chat = Peer::from_raw(&self.client, chat.context("channel log tidak ditemukan")?);
        let peer = chat.to_ref().await.map_err(|e| anyhow!("{e}"))?;
        let peer = peer.context("channel log tidak bisa diakses")?;
        self.store.set(LOG, "chat", &peer)?;
        tracing::info!("channel \"Ferrobot Log\" dibuat");
        Ok(peer)
    }

    pub fn is_log_chat(&self, id: PeerId) -> bool {
        self.store.get::<PeerRef>(LOG, "chat").is_some_and(|p| p.id == id)
    }

    /// Runs `f` with the log chat, and once more with a new one if the chat no longer exists.
    async fn with_log_chat<T, F>(&self, f: impl Fn(PeerRef) -> F) -> Result<T>
    where
        F: Future<Output = Result<T>>,
    {
        let gone = |e: &anyhow::Error| {
            matches!(e.downcast_ref::<InvocationError>(),
                Some(e) if e.is("CHANNEL_PRIVATE") || e.is("CHANNEL_INVALID"))
        };
        match f(self.log_chat().await?).await {
            Err(e) if gone(&e) => {
                tracing::warn!("chat log sudah tidak ada, membuat yang baru");
                self.store.remove(LOG, "chat")?;
                f(self.log_chat().await?).await
            }
            other => other,
        }
    }

    /// Leaves a note for the owner in the log chat.
    pub async fn log(&self, html: &str) -> Result<()> {
        self.with_log_chat(|to| async move { self.send(to, None, html, None).await.map(drop) })
            .await
    }

    /// Like `log`, with buttons.
    pub async fn log_view(&self, view: &View) -> Result<()> {
        self.with_log_chat(|to| self.present(to, None, view)).await
    }

    /// Returns where the file is.
    pub async fn log_file(&self, name: &str, bytes: &[u8]) -> Result<(PeerRef, i32)> {
        self.with_log_chat(|to| async move {
            let up = self
                .client
                .upload_stream(&mut std::io::Cursor::new(bytes), bytes.len(), name.into())
                .await?;
            let sent = self.client.send_message(to, InputMessage::new().text("").file(up)).await?;
            Ok((to, sent.id()))
        })
        .await
    }

    /// Keeps a copy of a message and returns where it is.
    pub async fn keep(&self, m: &Message) -> Result<(PeerRef, i32)> {
        self.with_log_chat(|to| async move { Ok((to, m.forward_to(to).await?.id())) }).await
    }

    /// Gets the owner's attention. An account gets no notification for its own messages, with
    /// one exception: scheduled messages in Saved Messages, which Telegram treats as reminders.
    /// So this goes through the helper bot, or else becomes such a reminder.
    pub async fn notify(&self, view: &View) -> Result<()> {
        if let Some(bot) = self.assistant.get() {
            match bot.tell_owner(self, view).await {
                Ok(()) => return Ok(()),
                Err(e) => tracing::warn!(
                    "bot asisten tidak bisa mengirim pesan, sudah tekan Start di sana? {e:#}"
                ),
            }
        }
        // Anything closer than 10 seconds would be sent at once, without a notification.
        let soon = std::time::SystemTime::now() + Duration::from_secs(12);
        let m = InputMessage::new()
            .html(guard(&view.as_text(), self.config.prefix))
            .link_preview(false)
            .schedule_date(Some(soon));
        self.client.send_message(self.me.peer, m).await?;
        Ok(())
    }

    /// Shows a view in a chat, with real buttons if there is a helper bot and the chat allows it.
    pub async fn present(&self, chat: PeerRef, reply_to: Option<i32>, view: &View) -> Result<()> {
        if let Some(rich) = &view.rich
            && view.keys.is_empty()
            && self.me.premium.load(Ordering::Relaxed)
        {
            let raw = rich.clone().marked(MARK).input();
            let m = InputMessage::new().rich_message(InputRichMessage { raw }).reply_to(reply_to);
            match self.client.send_message(chat, m).await {
                Ok(_) => return Ok(()),
                Err(e) => tracing::warn!("akun tidak bisa mengirim pesan rich: {e}"),
            }
        }
        if (!view.keys.is_empty() || view.rich.is_some())
            && let Some(bot) = self.assistant.get()
        {
            match bot.show(self, chat, reply_to, view).await {
                Ok(_) => return Ok(()),
                Err(e) => tracing::warn!("bot asisten tidak bisa mengirim di sini: {e:#}"),
            }
        }
        self.send(chat, reply_to, &view.as_text(), None).await.map(drop)
    }

    pub async fn known_peer(&self, id: PeerId) -> Result<PeerRef> {
        self.session.peer_ref(id).await?.ok_or_else(|| {
            anyhow!("akun ini belum pernah bertemu dia. Pakai @username, atau balas pesannya")
        })
    }

    /// Sends a message on the bot's own initiative. All automated sends go through here so that
    /// they carry [`MARK`].
    pub async fn send(
        &self,
        chat: PeerRef,
        reply_to: Option<i32>,
        html: &str,
        media: Option<&Media>,
    ) -> Result<Message> {
        let mut out = InputMessage::new()
            .html(guard(html, self.config.prefix))
            .link_preview(false)
            .reply_to(reply_to);
        if let Some(m) = media {
            out = out.copy_media(m);
        }
        let sent = self.client.send_message(chat, out).await?;
        let mut recent = lock(&self.sent);
        if recent.len() == 200 {
            recent.pop_front();
        }
        recent.push_back((chat.id, sent.id()));
        Ok(sent)
    }

    /// Whether the bot sent this message by itself. Only needed for media without a caption,
    /// where there is no text to carry [`MARK`]. The update about a message can arrive before
    /// the answer to the request that sent it, hence the wait.
    pub async fn sent_by_bot(&self, m: &Message) -> bool {
        if !m.text().trim_matches(MARK).is_empty() {
            return m.text().starts_with(MARK);
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        let recent = lock(&self.sent);
        recent.contains(&(m.peer_id(), m.id()))
    }
}

/// Makes sure that `html` can never be read back as a command, even if Telegram were to strip
/// the invisible mark: text starting with a trigger character also gets a visible one.
pub fn guard(html: &str, prefix: char) -> String {
    let (text, _) = parse_html_message(html);
    let shown = text.trim_start_matches(|c: char| c == MARK || c.is_whitespace());
    if shown.starts_with([prefix, '#']) {
        format!("{MARK}› {html}")
    } else {
        format!("{MARK}{html}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin::parse_command;

    #[test]
    fn guarded_text_is_never_a_command() {
        for evil in [".sh id", "<b>.sh</b> id", "  .sh id", "\u{2060}.sh id", "&#46;sh id"] {
            let (text, _) = parse_html_message(&guard(evil, '.'));
            assert!(text.starts_with(MARK));
            assert!(parse_command(&text, '.').is_none(), "{evil}");
            let stripped = text.trim_start_matches(MARK).trim();
            assert!(parse_command(stripped, '.').is_none(), "{evil}");
        }
        assert_eq!(guard("halo", '.'), format!("{MARK}halo"));
    }
}
