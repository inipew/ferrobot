use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use grammers_client::message::Message;
use grammers_client::peer::Peer;
use grammers_client::tl;
use grammers_session::types::{PeerId, PeerRef};
use tracing::info;

use super::admin::need_group;
use super::captcha;
use super::content::Content;
use crate::app::App;
use crate::cmd;
use crate::ctx::{Ctx, peer_name};
use crate::plugin::{Command, Event, Flow, Plugin};
use crate::ui::{Text, raw};
use crate::util::{PerMinute, Rate};

const WELCOME: &str = "welcome";
const GOODBYE: &str = "goodbye";
/// Greetings per minute and group. A raid of hundreds of accounts must not turn into hundreds
/// of messages from the owner.
const PER_MINUTE: usize = 5;

pub struct Greetings {
    sent: PerMinute<PeerId>,
}

/// Who joined according to a service message.
pub fn joined(m: &Message) -> Vec<PeerId> {
    use tl::enums::MessageAction as A;
    match m.action() {
        Some(A::ChatAddUser(a)) => a.users.iter().filter_map(|id| PeerId::user(*id)).collect(),
        Some(A::ChatJoinedByLink(_) | A::ChatJoinedByRequest) => {
            m.sender_id().into_iter().collect()
        }
        _ => vec![],
    }
}

pub fn left(m: &Message) -> Option<PeerId> {
    match m.action() {
        Some(tl::enums::MessageAction::ChatDeleteUser(a)) => PeerId::user(a.user_id),
        _ => None,
    }
}

async fn greet(
    app: &Arc<App>,
    content: &Content,
    chat: PeerRef,
    title: &str,
    id: PeerId,
) -> Result<()> {
    let Ok(p) = app.known_peer(id).await else { return Ok(()) };
    let Peer::User(user) = app.client.resolve_peer(p).await? else { return Ok(()) };
    if user.is_bot() || user.deleted() {
        return Ok(());
    }
    content.send_about(app, chat, None, Some(&user), title).await
}

/// Greets someone after the captcha, if the group has a greeting.
pub async fn welcome(app: &Arc<App>, chat: PeerRef, title: &str, id: PeerId) -> Result<()> {
    match app.store.get::<Content>(WELCOME, &chat.id.to_string()) {
        Some(content) => greet(app, &content, chat, title, id).await,
        None => Ok(()),
    }
}

impl Default for Greetings {
    fn default() -> Self {
        Self { sent: PerMinute::new(PER_MINUTE) }
    }
}

#[async_trait]
impl Plugin for Greetings {
    fn name(&self) -> &'static str {
        "greetings"
    }
    fn commands(&self) -> Vec<Command> {
        vec![
            cmd!(
                Owner,
                ["setwelcome"],
                "<teks>",
                "Sambut anggota baru di grup ini. Isinya bisa diambil dari pesan yang dibalas. Isian, tombol, dan variasi sama seperti di `.save`",
                set_welcome
            ),
            cmd!(
                Owner,
                ["setgoodbye"],
                "<teks>",
                "Kirim pesan saat ada anggota yang keluar. Caranya sama seperti `.setwelcome`",
                set_goodbye
            ),
            cmd!(Owner, ["clearwelcome"], "", "Matikan sambutan di grup ini", clear_welcome),
            cmd!(Owner, ["cleargoodbye"], "", "Matikan pesan keluar di grup ini", clear_goodbye),
            cmd!(
                Owner,
                ["greetings"],
                "",
                "Tampilkan sambutan dan pesan keluar grup ini",
                greetings
            ),
        ]
    }

    async fn on_message(&self, ev: &Event<'_>) -> Result<Flow> {
        let (app, m) = (ev.app, ev.msg);
        let (ns, people) = match (joined(m), left(m)) {
            (j, _) if !j.is_empty() => (WELCOME, j),
            (_, Some(l)) => (GOODBYE, vec![l]),
            _ => return Ok(Flow::Continue),
        };
        let key = m.peer_id().to_string();
        let Some(content) = app.store.get::<Content>(ns, &key) else { return Ok(Flow::Continue) };
        // Fetching the message loads the details of everyone in it.
        app.sender(m).await?;
        let chat = app.chat_of(m).await?;
        let title = m.peer().map(peer_name).unwrap_or_default();
        for id in people.into_iter().filter(|id| *id != app.me.id) {
            // Greeted once they have answered; and who never did gets no farewell.
            if captcha::holds(app, chat.id, id) {
                continue;
            }
            if self.sent.hit(chat.id) != Rate::Fine {
                info!("terlalu banyak anggota baru di {key}, sambutan dilewati");
                break;
            }
            greet(app, &content, chat, &title, id).await?;
        }
        Ok(Flow::Continue)
    }
}

async fn set(c: &Ctx, ns: &str, what: &str) -> Result<()> {
    need_group(c)?;
    let content = Content::capture(c, &c.args).await?;
    c.app.store.set(ns, &c.chat_key(), &content)?;
    let me = c.app.client.get_me().await?;
    let title = c.msg.peer().map(peer_name).unwrap_or_default();
    c.say(format!("✅ {what} aktif di grup ini. Contohnya:")).await?;
    // As a new message, so that its buttons and media are visible.
    content.send_about(&c.app, c.chat().await?, c.anchor(), Some(&me), &title).await
}

async fn clear(c: &Ctx, ns: &str, what: &str) -> Result<()> {
    need_group(c)?;
    let had = c.app.store.remove(ns, &c.chat_key())?;
    c.say(format!("🗑 {what} {}", if had { "dimatikan" } else { "memang belum ada" })).await
}

async fn set_welcome(c: &Ctx) -> Result<()> {
    set(c, WELCOME, "Sambutan").await
}
async fn set_goodbye(c: &Ctx) -> Result<()> {
    set(c, GOODBYE, "Pesan keluar").await
}
async fn clear_welcome(c: &Ctx) -> Result<()> {
    clear(c, WELCOME, "Sambutan").await
}
async fn clear_goodbye(c: &Ctx) -> Result<()> {
    clear(c, GOODBYE, "Pesan keluar").await
}

async fn greetings(c: &Ctx) -> Result<()> {
    need_group(c)?;
    let mut text = Text::new().title("👋 Sambutan grup ini");
    for (ns, label) in [(WELCOME, "Masuk"), (GOODBYE, "Keluar")] {
        text = text.section(label);
        text = match c.app.store.get::<Content>(ns, &c.chat_key()) {
            Some(x) if x.html.is_empty() => text.line("(hanya media)"),
            Some(x) => text.line(raw(x.html)),
            None => text.line("mati"),
        };
    }
    c.show(text.hint(
        "Di grup besar, Telegram tidak memberi tahu siapa yang masuk atau keluar, jadi sambutan tidak muncul di sana.",
    ))
    .await
}
