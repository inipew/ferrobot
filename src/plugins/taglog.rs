use anyhow::{Result, bail};
use async_trait::async_trait;
use grammers_session::types::PeerKind;

use crate::cmd;
use crate::ctx::{Ctx, mention, peer_name};
use crate::plugin::{Command, Event, Flow, Plugin};
use crate::ui::{Text, link, raw, truncate};
use crate::util::esc;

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
            "Catat mention dan reply ke kamu dari semua grup di chat log. sini: kecualikan grup ini, atau batalkan",
            taglog
        )]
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
        let who = match app.sender(m).await? {
            Some(u) if u.is_bot() => return Ok(Flow::Continue),
            Some(u) => mention(u.id(), &u.full_name()),
            None => esc(&m.sender().map(peer_name).unwrap_or_else(|| "Admin anonim".into())),
        };
        let chat = m.peer().map(peer_name).unwrap_or_else(|| "grup".into());
        let text = match m.text() {
            "" => "(media)".to_string(),
            t => truncate(t, 700),
        };
        let mut out = Text::new()
            .line(raw(format!("🔔 {who} di <b>{}</b>", esc(&chat))))
            .line(raw(format!("<blockquote>{}</blockquote>", esc(&text))));
        // Basic groups have no message links.
        if let (PeerKind::Channel, Some(n)) = (id.kind(), id.bare_id()) {
            out = out.line(link("Buka pesan", &format!("https://t.me/c/{n}/{}", m.id())));
        }
        app.log(&out.html()).await?;
        Ok(Flow::Continue)
    }
}

async fn taglog(c: &Ctx) -> Result<()> {
    let store = &c.app.store;
    let key = c.chat_key();
    match c.args.as_str() {
        "" => {}
        "on" => store.set(NS, "on", &true)?,
        "off" => store.set(NS, "on", &false)?,
        "sini" if c.msg.peer_id().kind() == PeerKind::User => bail!("pakai di dalam grup"),
        "sini" => {
            if !store.remove(QUIET, &key)? {
                store.set(QUIET, &key, &true)?;
            }
        }
        _ => bail!("pakai: taglog on|off|sini"),
    }
    let text = Text::new()
        .title("🔔 Log mention")
        .switch("Aktif", store.get(NS, "on").unwrap_or(false))
        .field("Grup dikecualikan", store.keys(QUIET).len().to_string())
        .when(store.has(QUIET, &key), |t| t.line("Grup ini dikecualikan."));
    c.show(text).await
}
