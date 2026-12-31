use std::collections::HashMap;
use std::sync::Mutex;

use anyhow::{Result, bail};
use async_trait::async_trait;
use grammers_client::peer::Peer;
use grammers_client::tl;
use grammers_session::types::{PeerId, PeerKind, PeerRef};

use crate::app::App;
use crate::cmd;
use crate::ctx::{Ctx, Target, peer_name};
use crate::plugin::{Command, Event, Flow, Plugin};

const NS: &str = "pm_ok";
const LIMIT: u32 = 5;

/// Holds back strangers in private chats: one notice, then a block after [`LIMIT`] messages.
#[derive(Default)]
pub struct PmPermit {
    count: Mutex<HashMap<PeerId, u32>>,
}

fn enabled(app: &App) -> bool {
    app.store.get("pmpermit", "on").unwrap_or(false)
}

async fn set_blocked(app: &App, peer: PeerRef, blocked: bool) -> Result<()> {
    let id = peer.into();
    if blocked {
        app.client.invoke(&tl::functions::contacts::Block { my_stories_from: false, id }).await?;
    } else {
        app.client.invoke(&tl::functions::contacts::Unblock { my_stories_from: false, id }).await?;
    }
    Ok(())
}

#[async_trait]
impl Plugin for PmPermit {
    fn name(&self) -> &'static str {
        "pmpermit"
    }
    fn commands(&self) -> Vec<Command> {
        vec![
            cmd!(Owner, ["pmpermit"], "[on|off]", "Saring PM dari orang tak dikenal", toggle),
            cmd!(Owner, ["approve", "a"], "[user]", "Izinkan PM dari orang ini", approve),
            cmd!(Owner, ["disapprove", "da"], "[user]", "Cabut izin PM", disapprove),
            cmd!(Owner, ["block"], "[user]", "Blokir", block),
            cmd!(Owner, ["unblock"], "[user]", "Buka blokir", unblock),
        ]
    }

    async fn on_message(&self, ev: &Event<'_>) -> Result<Flow> {
        let id = ev.msg.peer_id();
        if id.kind() != PeerKind::User || id == ev.app.me.id || !enabled(ev.app) {
            return Ok(Flow::Continue);
        }
        let key = id.to_string();
        if ev.app.store.has(NS, &key) {
            return Ok(Flow::Continue);
        }
        if ev.mine {
            // Writing to someone yourself counts as approval.
            if !ev.msg.text().is_empty() {
                ev.app.store.set(NS, &key, &true)?;
            }
            return Ok(Flow::Continue);
        }
        // Without details about the sender, do nothing rather than risk blocking a contact.
        let Some(Peer::User(u)) = ev.msg.peer() else { return Ok(Flow::Continue) };
        if u.contact() || u.is_bot() || u.verified() || u.support() {
            return Ok(Flow::Continue);
        }

        let n = {
            let mut count = self.count.lock().unwrap_or_else(|e| e.into_inner());
            let n = count.entry(id).or_insert(0);
            *n += 1;
            *n
        };
        let chat = ev.app.chat_of(ev.msg).await?;
        if n == 1 {
            let text = format!(
                "👋 Halo! PM ini difilter otomatis. Tunggu sampai saya balas, ya. \
                 Lebih dari {LIMIT} pesan sebelum itu akan diblokir."
            );
            ev.app.send(chat, None, &text, None).await?;
        } else if n > LIMIT {
            ev.app.send(chat, None, "🚫 Terlalu banyak pesan, kamu diblokir.", None).await?;
            set_blocked(ev.app, chat, true).await?;
            self.count.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
        }
        Ok(Flow::Stop)
    }
}

async fn toggle(c: &Ctx) -> Result<()> {
    match c.args.as_str() {
        "on" => c.app.store.set("pmpermit", "on", &true)?,
        "off" => c.app.store.set("pmpermit", "on", &false)?,
        "" => {}
        _ => bail!("pakai: pmpermit [on|off]"),
    }
    let st = if enabled(&c.app) { "aktif" } else { "mati" };
    c.say(format!("🛡 PM permit {st}")).await
}

/// In a private chat without a reply or argument, the target is the other person.
async fn who(c: &Ctx) -> Result<Target> {
    let id = c.msg.peer_id();
    if c.args.is_empty() && id.kind() == PeerKind::User && id != c.app.me.id {
        let name = c.msg.peer().map(peer_name).unwrap_or_else(|| id.to_string());
        return Ok(Target { peer: c.chat().await?, name, rest: String::new() });
    }
    c.other_target().await
}

async fn approve(c: &Ctx) -> Result<()> {
    let t = who(c).await?;
    c.app.store.set(NS, &t.peer.id.to_string(), &true)?;
    c.say(format!("✅ {} boleh PM", t.link())).await
}

async fn disapprove(c: &Ctx) -> Result<()> {
    let t = who(c).await?;
    c.app.store.remove(NS, &t.peer.id.to_string())?;
    c.say(format!("☑️ Izin PM {} dicabut", t.link())).await
}

async fn block(c: &Ctx) -> Result<()> {
    let t = who(c).await?;
    c.say(format!("🚫 {} diblokir", t.link())).await?;
    c.app.store.remove(NS, &t.peer.id.to_string())?;
    set_blocked(&c.app, t.peer, true).await
}

async fn unblock(c: &Ctx) -> Result<()> {
    let t = who(c).await?;
    set_blocked(&c.app, t.peer, false).await?;
    c.say(format!("✅ Blokir {} dibuka", t.link())).await
}
