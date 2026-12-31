use std::sync::Arc;
use std::time::Instant;

use anyhow::{Result, anyhow};
use grammers_client::Client;
use grammers_client::media::Media;
use grammers_client::message::{InputMessage, Message};
use grammers_client::parsers::parse_html_message;
use grammers_session::Session;
use grammers_session::types::{PeerId, PeerRef};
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
        self.known_peer(m.peer_id()).await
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
