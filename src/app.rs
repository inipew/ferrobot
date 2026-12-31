use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use grammers_client::Client;
use grammers_client::media::Media;
use grammers_client::message::{InputMessage, Message};
use grammers_client::parsers::parse_html_message;
use grammers_client::peer::{Peer, User};
use grammers_session::Session;
use grammers_session::types::{PeerId, PeerKind, PeerRef};
use tokio::sync::mpsc;

use crate::config::Config;
use crate::plugin::Registry;
use crate::script::Scripts;
use crate::session::FileSession;
use crate::store::Store;

/// Invisible WORD JOINER put in front of everything the bot sends by itself.
///
/// The bot sees its own messages as updates. Without the mark, a saved note or an auto-reply
/// whose text looks like `.sh ...` would run as if the owner had typed it.
pub const MARK: char = '\u{2060}';

/// How long details of a sender (name, contact, bot...) are reused.
const USER_TTL: Duration = Duration::from_secs(300);

pub enum Control {
    Restart,
    Shutdown,
}

pub struct Me {
    pub id: PeerId,
    pub name: String,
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
    pub users: Mutex<HashMap<PeerId, (User, Instant)>>,
}

impl App {
    /// Whether the logged-in account wrote this message. Telegram does not set the outgoing flag
    /// in Saved Messages, hence the second check.
    pub fn is_mine(&self, m: &Message) -> bool {
        m.outgoing() || (m.peer_id() == self.me.id && m.forward_header().is_none())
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
        let known = self.users.lock().unwrap_or_else(|e| e.into_inner()).get(&id).cloned();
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
        let mut users = self.users.lock().unwrap_or_else(|e| e.into_inner());
        if users.len() > 2000 {
            users.retain(|_, (_, at)| at.elapsed() < USER_TTL);
        }
        users.insert(u.id(), (u, Instant::now()));
    }

    async fn refetch(&self, m: &Message) -> Result<Option<Message>> {
        let chat = match m.peer_id().kind() {
            PeerKind::Channel => self.known_peer(m.peer_id()).await?,
            // Only used to compare IDs: outside of channels, messages are found by ID alone.
            _ => m.peer_id().to_ambient_ref(),
        };
        let found = self.client.get_messages_by_id(chat, &[m.id()]).await?;
        Ok(found.into_iter().next().flatten())
    }

    /// Leaves a note for the owner in Saved Messages.
    pub async fn log(&self, html: &str) -> Result<()> {
        self.send(PeerId::self_user().to_ambient_ref(), None, html, None).await?;
        Ok(())
    }

    pub async fn known_peer(&self, id: PeerId) -> Result<PeerRef> {
        self.session.peer_ref(id).await?.ok_or_else(|| {
            anyhow!("akun ini belum pernah melihat peer tersebut; pakai @username atau reply")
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
        Ok(self.client.send_message(chat, out).await?)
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
