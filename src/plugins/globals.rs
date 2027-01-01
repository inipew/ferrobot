use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use async_trait::async_trait;
use grammers_client::InvocationError;
use grammers_session::types::{PeerId, PeerKind, PeerRef};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use super::greetings::joined;
use crate::app::App;
use crate::cmd;
use crate::ctx::{Ctx, Target, mention};
use crate::groups::Punish;
use crate::plugin::{Command, Event, Flow, Plugin};
use crate::ui::{Text, raw};
use crate::util::esc;

const BANS: &str = "gban";
const MUTES: &str = "gmute";

/// Measures in every group the owner manages, also in groups the person joins later.
pub struct Globals;

#[derive(Serialize, Deserialize)]
struct Entry {
    name: String,
    reason: String,
}

#[async_trait]
impl Plugin for Globals {
    fn name(&self) -> &'static str {
        "globals"
    }
    fn commands(&self) -> Vec<Command> {
        vec![
            cmd!(
                Owner,
                ["gban"],
                "<orang> [alasan]",
                "Ban seseorang di semua grup yang kamu kelola, termasuk saat dia masuk ke grup lain milikmu nanti",
                gban
            ),
            cmd!(Owner, ["ungban"], "<orang>", "Cabut gban seseorang", ungban),
            cmd!(
                Owner,
                ["gmute"],
                "<orang> [alasan]",
                "Mute seseorang di semua grup yang kamu kelola",
                gmute
            ),
            cmd!(Owner, ["ungmute"], "<orang>", "Cabut gmute seseorang", ungmute),
            cmd!(
                Owner,
                ["gkick"],
                "<orang>",
                "Keluarkan seseorang dari semua grup yang kamu kelola",
                gkick
            ),
            cmd!(Owner, ["glist"], "", "Tampilkan daftar gban dan gmute", glist),
        ]
    }

    async fn on_message(&self, ev: &Event<'_>) -> Result<Flow> {
        let (app, m) = (ev.app, ev.msg);
        if ev.mine || m.peer_id().kind() == PeerKind::User {
            return Ok(Flow::Continue);
        }
        let mut people = joined(m);
        people.extend(m.sender_id());
        let mut dealt = false;
        for id in people {
            let key = id.to_string();
            let punish = if app.store.has(BANS, &key) {
                Punish::Ban
            } else if app.store.has(MUTES, &key) {
                Punish::Mute(None)
            } else {
                continue;
            };
            let chat = app.chat_of(m).await?;
            if !app.managed_groups().await?.iter().any(|(g, _)| g.id == chat.id) {
                return Ok(Flow::Continue);
            }
            // Loads the details needed to act on them.
            app.author(m).await?;
            let done = match app.known_peer(id).await {
                Ok(user) => one(app, chat, user, punish).await,
                Err(e) => Err(e),
            };
            // One failure must not spare the others who came along.
            match done {
                Ok(()) => info!("{key} ditindak di {} karena ada di daftar global", chat.id),
                Err(e) => warn!("{key} di {}: {e:#}", chat.id),
            }
            dealt = true;
        }
        if !dealt {
            return Ok(Flow::Continue);
        }
        m.delete().await?;
        Ok(Flow::Stop)
    }
}

/// In basic groups, which know neither bans nor mutes, a ban becomes a removal.
pub async fn one(app: &App, chat: PeerRef, user: PeerRef, p: Punish) -> Result<()> {
    let p = match (chat.id.kind(), p) {
        (PeerKind::Chat, Punish::Ban) => Punish::Kick,
        (PeerKind::Chat, Punish::Mute(_)) => return Ok(()),
        _ => p,
    };
    p.apply(app, chat, user).await.map(drop)
}

/// Not being in a group is no failure when removing someone from all of them.
fn harmless(e: &anyhow::Error) -> bool {
    matches!(e.downcast_ref::<InvocationError>(),
        Some(e) if e.is("USER_NOT_PARTICIPANT") || e.is("PARTICIPANT_ID_INVALID"))
}

/// Runs over all managed groups. `None` lifts the restrictions.
async fn everywhere(c: &Ctx, user: PeerRef, p: Option<Punish>) -> Result<String> {
    c.progress("🌍 Mencari grup yang kamu kelola…").await;
    c.app.cache.forget_groups().await;
    let groups = c.app.managed_groups().await?;
    let (mut done, mut failed) = (0, vec![]);
    let mut shown = Instant::now();
    for (chat, title) in groups.iter() {
        let result = match p {
            Some(p) => one(&c.app, *chat, user, p).await,
            None if chat.id.kind() == PeerKind::Chat => Ok(()),
            None => c.app.client.set_banned_rights(*chat, user).await.map_err(Into::into),
        };
        match result {
            Ok(()) => done += 1,
            Err(e) if harmless(&e) => done += 1,
            Err(e) => failed.push(format!("{title}: {}", crate::dispatch::explain(&e))),
        }
        if shown.elapsed() > Duration::from_secs(5) {
            shown = Instant::now();
            let _ = c.say(format!("🌍 {}/{}", done + failed.len(), groups.len())).await;
        }
    }
    let mut out = format!("{done} dari {} grup", groups.len());
    for f in failed.iter().take(5) {
        out += &format!("\n⚠️ {}", esc(f));
    }
    if failed.len() > 5 {
        out += &format!("\n…dan {} gagal lainnya", failed.len() - 5);
    }
    Ok(out)
}

fn list(app: &App, ns: &str, t: &Target) -> Result<()> {
    let e = Entry { name: t.name.clone(), reason: t.rest.clone() };
    app.store.set(ns, &t.peer.id.to_string(), &e)
}

fn report(what: &str, t: &Target, result: &str) -> String {
    let reason =
        if t.rest.is_empty() { String::new() } else { format!("\nAlasan: {}", esc(&t.rest)) };
    format!("{what} {}: {result}{reason}", t.link())
}

async fn gban(c: &Ctx) -> Result<()> {
    let t = c.other_target().await?;
    // Listed first, so that cancelling half-way still covers the remaining groups on sight.
    list(&c.app, BANS, &t)?;
    let r = everywhere(c, t.peer, Some(Punish::Ban)).await?;
    c.say(report("🌍🔨 Gban", &t, &r)).await
}

async fn ungban(c: &Ctx) -> Result<()> {
    let t = c.other_target().await?;
    c.app.store.remove(BANS, &t.peer.id.to_string())?;
    let r = everywhere(c, t.peer, None).await?;
    c.say(report("🌍✅ Gban dicabut dari", &t, &r)).await
}

async fn gmute(c: &Ctx) -> Result<()> {
    let t = c.other_target().await?;
    list(&c.app, MUTES, &t)?;
    let r = everywhere(c, t.peer, Some(Punish::Mute(None))).await?;
    c.say(report("🌍🔇 Gmute", &t, &r)).await
}

async fn ungmute(c: &Ctx) -> Result<()> {
    let t = c.other_target().await?;
    c.app.store.remove(MUTES, &t.peer.id.to_string())?;
    let r = everywhere(c, t.peer, None).await?;
    c.say(report("🌍🔊 Gmute dicabut dari", &t, &r)).await
}

async fn gkick(c: &Ctx) -> Result<()> {
    let t = c.other_target().await?;
    let r = everywhere(c, t.peer, Some(Punish::Kick)).await?;
    c.say(report("🌍👢 Gkick", &t, &r)).await
}

async fn glist(c: &Ctx) -> Result<()> {
    let app: &Arc<App> = &c.app;
    let mut text = Text::new().title("🌍 Daftar global");
    for (ns, label) in [(BANS, "Gban"), (MUTES, "Gmute")] {
        let keys = app.store.keys(ns);
        text = text.section(format!("{label} ({})", keys.len()));
        for k in keys {
            let Some(e) = app.store.get::<Entry>(ns, &k) else { continue };
            let id = k.parse().ok().and_then(PeerId::from_bot_api_dialog_id);
            let who = id.map_or_else(|| esc(&e.name), |id| mention(id, &e.name));
            let why =
                if e.reason.is_empty() { String::new() } else { format!(": {}", esc(&e.reason)) };
            text = text.item(raw(format!("{who}{why}")));
        }
    }
    c.show(text).await
}
