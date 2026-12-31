use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use async_trait::async_trait;
use grammers_client::peer::Peer;
use grammers_session::types::{PeerId, PeerKind};
use serde::{Deserialize, Serialize};

use crate::cmd;
use crate::ctx::Ctx;
use crate::plugin::{Command, Event, Flow, Plugin};
use crate::util::{esc, fmt_duration};

const COOLDOWN: Duration = Duration::from_secs(300);

#[derive(Default)]
pub struct Afk {
    last: Mutex<HashMap<PeerId, Instant>>,
}

#[derive(Serialize, Deserialize)]
struct State {
    since: u64,
    reason: String,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

#[async_trait]
impl Plugin for Afk {
    fn name(&self) -> &'static str {
        "afk"
    }
    fn commands(&self) -> Vec<Command> {
        vec![cmd!(
            Owner,
            ["afk"],
            "[alasan]",
            "Jawab otomatis PM dan mention sampai kamu menulis pesan lagi",
            afk
        )]
    }

    async fn on_message(&self, ev: &Event<'_>) -> Result<Flow> {
        let Some(st) = ev.app.store.get::<State>("afk", "state") else {
            return Ok(Flow::Continue);
        };
        if ev.mine {
            ev.app.store.remove("afk", "state")?;
            self.last.lock().unwrap_or_else(|e| e.into_inner()).clear();
            return Ok(Flow::Continue);
        }
        let private = ev.msg.peer_id().kind() == PeerKind::User;
        // Only people: bots, channels and service accounts get no reply.
        let human = matches!(ev.msg.sender(), Some(Peer::User(u))
            if !u.is_bot() && !u.verified() && !u.support());
        if !human || !(private || ev.msg.mentioned()) {
            return Ok(Flow::Continue);
        }
        {
            let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
            last.retain(|_, t| t.elapsed() < COOLDOWN);
            if last.contains_key(&ev.msg.peer_id()) {
                return Ok(Flow::Continue);
            }
            last.insert(ev.msg.peer_id(), Instant::now());
        }
        let gone = fmt_duration(Duration::from_secs(now().saturating_sub(st.since)));
        let mut text = format!("💤 Lagi AFK sejak {gone} lalu");
        if !st.reason.is_empty() {
            text += &format!("\n{}", esc(&st.reason));
        }
        ev.app
            .send(ev.app.chat_of(ev.msg).await?, Some(ev.msg.id()), &text, None)
            .await?;
        Ok(Flow::Continue)
    }
}

async fn afk(c: &Ctx) -> Result<()> {
    let st = State { since: now(), reason: c.args.clone() };
    c.app.store.set("afk", "state", &st)?;
    c.say("💤 AFK aktif. Kirim pesan apa saja untuk mematikannya.").await
}
