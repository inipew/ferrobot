use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use grammers_client::message::Message;
use grammers_client::peer::User;
use grammers_client::tl;
use grammers_session::types::{PeerId, PeerKind};

use super::pictures::kind_of;
use crate::app::App;
use crate::ctx::{Ctx, mention, peer_name, reply_id_of, split_first, topic_of};
use crate::plugin::{ActionFn, Answer, Command, Event, Flow, Plugin, Press};
use crate::ui::{Button, Keyboard, Text, View, b, code, flatten, raw, truncate};
use crate::util::esc;
use crate::{action, cmd, when};

const NS: &str = "taglog";
/// Groups that are left out.
const QUIET: &str = "taglog_quiet";

/// Collects mentions and replies from groups in the log chat.
pub struct TagLog;

#[async_trait]
impl Plugin for TagLog {
    fn name(&self) -> &'static str {
        "taglog"
    }
    fn commands(&self) -> Vec<Command> {
        vec![cmd!(
            Owner,
            ["taglog"],
            "[on|off|sini]",
            "Catat mention dan balasan untukmu dari semua grup ke chat log. Tambahkan kata sini untuk mengecualikan grup ini, atau membatalkannya",
            taglog
        )]
    }

    fn actions(&self) -> Vec<(&'static str, ActionFn)> {
        vec![action!("tag", press)]
    }

    async fn on_message(&self, ev: &Event<'_>) -> Result<Flow> {
        let (app, m) = (ev.app, ev.msg);
        let id = m.peer_id();
        let wanted = m.mentioned()
            && !ev.mine
            && m.action().is_none()
            && id.kind() != PeerKind::User
            && !app.is_log_chat(id)
            && app.store.get(NS, "on").unwrap_or(false)
            && !app.store.has(QUIET, &id.to_string());
        if !wanted {
            return Ok(Flow::Continue);
        }
        let user = app.sender(m).await?;
        if user.as_ref().is_some_and(|u| u.is_bot()) {
            return Ok(Flow::Continue);
        }
        // Being answered counts as a mention too, and what was answered explains the message.
        let mine = match reply_id_of(m) {
            Some(_) => m.get_reply().await.ok().flatten().map(flatten).filter(|r| app.is_mine(r)),
            None => None,
        };
        app.log_view(&card(app, m, user.as_ref(), mine.as_ref())).await?;
        Ok(Flow::Continue)
    }
}

/// Address of a message; basic groups have none.
fn address(m: &Message, id: i32) -> Option<String> {
    let chat = m.peer_id();
    if chat.kind() != PeerKind::Channel {
        return None;
    }
    let topic = topic_of(m).map(|t| format!("{t}/")).unwrap_or_default();
    Some(match m.peer().and_then(|p| p.username()) {
        Some(name) => format!("https://t.me/{name}/{topic}{id}"),
        None => format!("https://t.me/c/{}/{topic}{id}", chat.bare_id()?),
    })
}

fn card(app: &App, m: &Message, user: Option<&User>, mine: Option<&Message>) -> View {
    let preview = |m: &Message, max| match m.text() {
        "" => kind_of(m).to_string(),
        t => truncate(t, max),
    };
    let quoted = |s: &str| raw(format!("<blockquote>{}</blockquote>", esc(s)));
    let name = match user {
        Some(u) => mention(u.id(), &u.full_name()),
        None => esc(&m.sender().map(peer_name).unwrap_or_else(|| "Admin anonim".into())),
    };
    let username = user.and_then(|u| u.username());
    let who = match username {
        Some(n) => format!("{name} (@{})", esc(n)),
        None => name,
    };
    let chat = m.peer().map(peer_name).unwrap_or_else(|| "grup".into());
    let mut text = Text::new()
        .title(if mine.is_some() { "↩️ Pesanmu dibalas" } else { "🔔 Ada yang menyebutmu" })
        .field("Dari", raw(who))
        .field_opt("ID", user.map(|u| code(u.id().to_string())))
        .field("Grup", b(chat))
        .field("Waktu", when::show(m.date().as_second(), &app.now()));
    if let Some(r) = mine {
        text = text.section("Pesanmu").line(quoted(&preview(r, 200)));
    }
    text = text.section(if mine.is_some() { "Balasannya" } else { "Pesannya" });
    text = text.line(quoted(&preview(m, 900)));
    if !m.text().is_empty() && m.media().is_some() {
        text = text.field("Lampiran", kind_of(m));
    }

    let id = m.peer_id();
    let url = |label: &str, to: Option<String>| to.map(|u| Button::url(label, u));
    let keys = Keyboard::new()
        .row(
            [
                url("💬 Buka pesan", address(m, m.id())),
                url("↩️ Pesanmu", mine.and_then(|r| address(m, r.id()))),
            ]
            .into_iter()
            .flatten(),
        )
        .row(url("👤 Profil", username.map(|n| format!("https://t.me/{n}"))))
        .row([
            Button::call("✓ Tandai dibaca", "tag", format!("read {id} {}", m.id())),
            Button::call("🔕 Bisukan grup", "tag", format!("mute {id}")),
        ]);
    View::new(text).keys(keys)
}

async fn press(p: &Press) -> Result<Answer> {
    let (what, rest) = split_first(&p.arg);
    let (chat, message) = split_first(rest);
    let id = PeerId::from_bot_api_dialog_id(chat.parse()?).context("grup itu tidak dikenali")?;
    let store = &p.app.store;
    Ok(Answer::Toast(match what {
        "read" => {
            let peer = p.app.known_peer(id).await?;
            let max_id = message.parse()?;
            if id.kind() == PeerKind::Channel {
                let request = tl::functions::channels::ReadHistory { channel: peer.into(), max_id };
                p.app.client.invoke(&request).await?;
            } else {
                let request = tl::functions::messages::ReadHistory { peer: peer.into(), max_id };
                p.app.client.invoke(&request).await?;
            }
            "✓ Dibaca sampai pesan itu".into()
        }
        "mute" if store.remove(QUIET, chat)? => "🔔 Grup ini dicatat lagi".into(),
        "mute" => {
            store.set(QUIET, chat, &true)?;
            "🔕 Grup ini tidak dicatat lagi. Tekan sekali lagi untuk membatalkan".into()
        }
        _ => bail!("tombol tidak dikenal"),
    }))
}

async fn taglog(c: &Ctx) -> Result<()> {
    let store = &c.app.store;
    let key = c.chat_key();
    match c.args.as_str() {
        "" => {}
        "on" => store.set(NS, "on", &true)?,
        "off" => store.set(NS, "on", &false)?,
        "sini" if c.msg.peer_id().kind() == PeerKind::User => {
            bail!("pakai perintah ini di dalam grup")
        }
        "sini" => {
            if !store.remove(QUIET, &key)? {
                store.set(QUIET, &key, &true)?;
            }
        }
        _ => bail!("pilihannya `.taglog on`, `.taglog off`, atau `.taglog sini`"),
    }
    let text = Text::new()
        .title("🔔 Log mention")
        .switch("Aktif", store.get(NS, "on").unwrap_or(false))
        .field("Grup dikecualikan", store.keys(QUIET).len().to_string())
        .when(store.has(QUIET, &key), |t| t.line("Grup ini dikecualikan."));
    c.show(text).await
}
