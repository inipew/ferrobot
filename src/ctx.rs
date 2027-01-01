use std::io::Cursor;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use grammers_client::message::{InputMessage, Message};
use grammers_client::parsers::parse_html_message;
use grammers_client::peer::Peer;
use grammers_client::{InvocationError, tl};
use grammers_session::types::{PeerId, PeerKind, PeerRef};
use tokio::sync::{Mutex, OnceCell, oneshot};
use tokio::task::JoinHandle;

use crate::app::{App, MARK, guard};
use crate::ui::{Rich, View, after, flatten, plain, to_html};
use crate::util::{MAX_MESSAGE, esc, lock, utf16_len};

/// Everything a command handler needs.
pub struct Ctx {
    pub app: Arc<App>,
    pub msg: Message,
    pub mine: bool,
    pub args: String,
    replied: OnceCell<Option<Message>>,
    /// The reply being used as output when the command came from a sudo user.
    output: Mutex<Option<Message>>,
    /// The message with the result and its text, for `autodel`.
    shown: std::sync::Mutex<Option<(i32, String)>>,
    /// The notice of `progress`: what calls it off, and the task that shows it.
    notice: std::sync::Mutex<Option<(oneshot::Sender<()>, JoinHandle<()>)>>,
}

/// How long work may take before it is announced.
const QUIET: Duration = Duration::from_millis(250);

/// A user (or channel) that a command acts upon.
pub struct Target {
    pub peer: PeerRef,
    pub name: String,
    /// Arguments left after the part that named the target.
    pub rest: String,
}

impl Target {
    pub fn link(&self) -> String {
        mention(self.peer.id, &self.name)
    }
}

pub fn mention(id: PeerId, name: &str) -> String {
    match (id.kind(), id.bare_id()) {
        (PeerKind::User, Some(n)) => format!("<a href=\"tg://user?id={n}\">{}</a>", esc(name)),
        _ => format!("<b>{}</b>", esc(name)),
    }
}

pub fn peer_name(p: &Peer) -> String {
    match p {
        Peer::User(u) => u.full_name(),
        p => p.name().unwrap_or("?").to_string(),
    }
}

/// The message's text with its formatting, safe to send again.
pub fn html_of(m: &Message) -> String {
    to_html(m.text(), m.fmt_entities().map_or(&[], Vec::as_slice))
}

/// The forum topic a message belongs to, `None` outside of forums and in "General".
pub fn topic_of(m: &Message) -> Option<i32> {
    match m.reply_header()? {
        tl::enums::MessageReplyHeader::Header(h) if h.forum_topic => {
            h.reply_to_top_id.or(h.reply_to_msg_id)
        }
        _ => None,
    }
}

/// The message explicitly replied to. A plain message in a topic also has a reply header, which
/// points to the topic itself; that one is not a reply.
pub fn reply_id_of(m: &Message) -> Option<i32> {
    match m.reply_header()? {
        tl::enums::MessageReplyHeader::Header(h) => {
            if h.forum_topic && h.reply_to_top_id.is_none() { None } else { h.reply_to_msg_id }
        }
        _ => None,
    }
}

impl Ctx {
    pub fn new(app: Arc<App>, msg: Message, mine: bool, args: String) -> Self {
        Self {
            app,
            msg,
            mine,
            args,
            replied: OnceCell::new(),
            output: Mutex::new(None),
            shown: Default::default(),
            notice: Default::default(),
        }
    }

    pub async fn chat(&self) -> Result<PeerRef> {
        self.app.chat_of(&self.msg).await
    }

    /// Key for per-chat data in the store.
    pub fn chat_key(&self) -> String {
        self.msg.peer_id().to_string()
    }

    pub async fn reply(&self) -> Result<Option<Message>> {
        if reply_id_of(&self.msg).is_none() {
            return Ok(None);
        }
        // Many commands ask for it more than once, and each time would be a request.
        let get = async || match self.msg.get_reply().await? {
            Some(m) => Ok::<_, anyhow::Error>(Some(self.app.whole(&flatten(m)).await.into_owned())),
            None => Ok(None),
        };
        Ok(self.replied.get_or_try_init(get).await?.clone())
    }

    /// The end of the command with the formatting that it was typed with. `text` is some last
    /// part of `args`; if an alias put it there, it has none.
    pub fn typed(&self, text: &str) -> (String, Vec<tl::enums::MessageEntity>) {
        let entities = match self.msg.text().trim_end().strip_suffix(text) {
            Some(before) => {
                let all = self.msg.fmt_entities().map_or(&[][..], Vec::as_slice);
                after(all, utf16_len(before) as i32)
            }
            None => vec![],
        };
        (text.to_string(), entities)
    }

    pub async fn need_reply(&self) -> Result<Message> {
        self.reply().await?.context("balas sebuah pesan dulu")
    }

    /// Where a new message should be attached: the replied message, else the current topic.
    pub fn anchor(&self) -> Option<i32> {
        // The helper bot passes replies on to other people. Results of commands are not for them.
        if self.app.assistant.get().is_some_and(|b| b.id == self.msg.peer_id()) {
            return None;
        }
        reply_id_of(&self.msg).or_else(|| topic_of(&self.msg))
    }

    /// Shows the command's result: edits the owner's own message, or answers a sudo user's.
    /// May be called repeatedly to show progress. Text too long for a message goes out as a file.
    pub async fn say(&self, html: impl AsRef<str>) -> Result<()> {
        let html = html.as_ref();
        let (plain, _) = parse_html_message(html);
        if utf16_len(&plain) > MAX_MESSAGE {
            self.say_short(
                "📄 Hasilnya terlalu panjang untuk satu pesan, jadi dikirim sebagai file.",
            )
            .await?;
            return self.send_text_file("output.txt", &plain).await;
        }
        self.say_short(html).await
    }

    /// Says what is being worked on, without holding up the work. If the result comes right
    /// away, the notice is not shown at all, rather than for a blink.
    pub async fn progress(&self, html: impl Into<String>) {
        let html = html.into();
        if !self.mine {
            // Needs the message that `say` makes for a sudo user.
            let _ = self.say(html).await;
            return;
        }
        self.settle().await;
        let (stop, stopped) = oneshot::channel();
        let (msg, prefix) = (self.msg.clone(), self.app.config.prefix);
        let task = tokio::spawn(async move {
            // Also ends here when the command is gone.
            if tokio::time::timeout(QUIET, stopped).await.is_ok() {
                return;
            }
            let body = InputMessage::new().html(guard(&html, prefix)).link_preview(false);
            if let Err(e) = msg.edit(body).await {
                tracing::debug!("progress: {e}");
            }
        });
        *lock(&self.notice) = Some((stop, task));
    }

    /// After this no notice comes anymore that could replace a result.
    async fn settle(&self) {
        let notice = lock(&self.notice).take();
        if let Some((stop, task)) = notice {
            let _ = stop.send(());
            let _ = task.await;
        }
    }

    async fn say_short(&self, html: &str) -> Result<()> {
        self.settle().await;
        // Guarded because edited messages are read as commands too.
        let body =
            InputMessage::new().html(guard(html, self.app.config.prefix)).link_preview(false);
        let mut id = self.msg.id();
        let edited = if self.mine {
            self.msg.edit(body).await
        } else {
            let mut out = self.output.lock().await;
            match out.as_ref() {
                Some(m) => {
                    id = m.id();
                    m.edit(body).await
                }
                None => {
                    let sent =
                        self.app.send(self.chat().await?, Some(self.msg.id()), html, None).await?;
                    id = sent.id();
                    *out = Some(sent);
                    Ok(())
                }
            }
        };
        match edited {
            Err(InvocationError::Rpc(e)) if e.is("MESSAGE_NOT_MODIFIED") => {}
            other => other?,
        }
        self.remember(id, html);
        Ok(())
    }

    fn remember(&self, id: i32, html: &str) {
        let (text, _) = parse_html_message(&guard(html, self.app.config.prefix));
        *lock(&self.shown) = Some((id, text));
    }

    /// The message that shows the result, and its text.
    pub fn shown(&self) -> Option<(i32, String)> {
        lock(&self.shown).clone()
    }

    /// Shows a view. With buttons it becomes a new message, which replaces the command; where they
    /// are not possible, or for a sudo user (who could not press them), it is shown as text.
    pub async fn show(&self, view: impl Into<View>) -> Result<()> {
        let view = view.into();
        self.settle().await;
        if self.mine
            && !view.keys.is_empty()
            && let Some(bot) = self.app.assistant.get()
        {
            match bot.show(&self.app, self.chat().await?, self.anchor(), &view).await {
                Ok(id) => {
                    if let Some(id) = id {
                        match &view.rich {
                            // As `flatten` will read it.
                            Some(r) => *lock(&self.shown) = Some((id, plain(&r.html()))),
                            None => self.remember(id, &view.html),
                        }
                    }
                    return self.delete_command().await;
                }
                Err(e) => tracing::warn!("tombol tidak bisa ditampilkan di sini: {e:#}"),
            }
        }
        self.say(view.as_text()).await
    }

    /// Shows a rich message: from the account itself with Premium, else through the helper bot.
    /// Where neither works, the same content is shown as normal text.
    pub async fn show_rich(&self, rich: Rich) -> Result<()> {
        let html = rich.html();
        if !self.mine || !rich.fits() {
            return self.say(html).await;
        }
        self.settle().await;
        let chat = self.chat().await?;
        if self.app.me.premium.load(Ordering::Relaxed) {
            // The one in grammers leaves the rich content out.
            let edit = tl::functions::messages::EditMessage {
                no_webpage: true,
                invert_media: false,
                peer: chat.into(),
                id: self.msg.id(),
                message: None,
                media: None,
                reply_markup: None,
                entities: None,
                schedule_date: None,
                schedule_repeat_period: None,
                quick_reply_shortcut_id: None,
                rich_message: Some(rich.clone().marked(MARK).input()),
            };
            match self.app.client.invoke(&edit).await {
                Ok(_) => {
                    *lock(&self.shown) = None;
                    return Ok(());
                }
                Err(e) => {
                    if e.is("PREMIUM_ACCOUNT_REQUIRED") {
                        self.app.me.premium.store(false, Ordering::Relaxed);
                    }
                    tracing::warn!("akun tidak bisa mengirim pesan rich: {e}");
                }
            }
        }
        if let Some(bot) = self.app.assistant.get() {
            match bot.show(&self.app, chat, self.anchor(), &View::rich(rich)).await {
                Ok(_) => {
                    *lock(&self.shown) = None;
                    return self.delete_command().await;
                }
                Err(e) => tracing::warn!("bot asisten tidak bisa mengirim pesan rich: {e:#}"),
            }
        } else {
            tracing::warn!("pesan rich butuh Telegram Premium atau bot asisten");
        }
        self.say(html).await
    }

    pub async fn send_text_file(&self, name: &str, text: &str) -> Result<()> {
        let bytes = text.as_bytes();
        let up = self
            .app
            .client
            .upload_stream(&mut Cursor::new(bytes), bytes.len(), name.into())
            .await?;
        let msg = InputMessage::new().text("").file(up).reply_to(self.anchor());
        self.app.client.send_message(self.chat().await?, msg).await?;
        Ok(())
    }

    /// Sends something new in the place of the command.
    pub async fn answer(&self, msg: InputMessage) -> Result<()> {
        self.app.client.send_message(self.chat().await?, msg.reply_to(self.anchor())).await?;
        self.delete_command().await
    }

    /// Removes the command itself, when it is the owner's.
    pub async fn delete_command(&self) -> Result<()> {
        self.settle().await;
        if self.mine {
            self.msg.delete().await?;
        }
        Ok(())
    }

    /// Finds whom a command is about: the replied sender, `@username`, an ID, or a text mention.
    pub async fn target(&self) -> Result<Target> {
        if let Some(r) = self.reply().await? {
            let id = r
                .sender_id()
                .context("pengirim pesan itu tidak diketahui, mungkin admin anonim")?;
            let peer = match r.sender_ref().await.map_err(|e| anyhow!("{e}"))? {
                Some(p) => p,
                None => self.app.known_peer(id).await?,
            };
            let name = r.sender().map(peer_name).unwrap_or_else(|| id.to_string());
            return Ok(Target { peer, name, rest: self.args.clone() });
        }

        if let Some((user_id, end)) = self.text_mention() {
            let id = PeerId::user(user_id)
                .context("ID itu tidak dikenali. Pakai @username, atau balas pesannya")?;
            let units: Vec<u16> = self.msg.text().encode_utf16().skip(end).collect();
            let rest = String::from_utf16_lossy(&units).trim().to_string();
            return self.target_from_ref(self.app.known_peer(id).await?, rest).await;
        }

        let (first, rest) = split_first(&self.args);
        if let Some(name) = first.strip_prefix('@') {
            let (p, peer) = self.app.by_username(name).await?;
            return Ok(Target { peer, name: peer_name(&p), rest: rest.into() });
        }
        if let Ok(n) = first.parse::<i64>() {
            let id = PeerId::from_bot_api_dialog_id(n)
                .context("ID itu tidak dikenali. Pakai @username, atau balas pesannya")?;
            return self.target_from_ref(self.app.known_peer(id).await?, rest.into()).await;
        }
        bail!("orangnya belum disebut. Balas pesannya, atau tulis @username atau ID-nya")
    }

    /// Like [`Self::target`], but refuses the owner's own account.
    pub async fn other_target(&self) -> Result<Target> {
        let t = self.target().await?;
        if t.peer.id == self.app.me.id || t.peer.id == PeerId::self_user() {
            bail!("itu akunmu sendiri");
        }
        Ok(t)
    }

    async fn target_from_ref(&self, peer: PeerRef, rest: String) -> Result<Target> {
        let p = self.app.client.resolve_peer(peer).await?;
        Ok(Target { peer, name: peer_name(&p), rest })
    }

    /// First mention of a user without a username: `(user ID, end offset in UTF-16 units)`.
    fn text_mention(&self) -> Option<(i64, usize)> {
        self.msg.fmt_entities()?.iter().find_map(|e| match e {
            tl::enums::MessageEntity::MentionName(m) => {
                Some((m.user_id, (m.offset + m.length) as usize))
            }
            _ => None,
        })
    }
}

pub fn split_first(s: &str) -> (&str, &str) {
    let s = s.trim();
    match s.split_once(char::is_whitespace) {
        Some((a, b)) => (a, b.trim()),
        None => (s, ""),
    }
}
