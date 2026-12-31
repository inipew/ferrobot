use anyhow::{Context, Result, bail};

use super::admin::need_group;
use crate::cmd;
use crate::ctx::{Ctx, split_first};
use crate::plugin::{Command, Plugin};
use crate::ui::{Text, raw};
use crate::util::esc;

const DEFAULT_LIMIT: usize = 3;
const DEFAULT_ACTION: &str = "mute";

/// Warnings per group, with an automatic measure when there are too many.
pub struct Warns;

impl Plugin for Warns {
    fn name(&self) -> &'static str {
        "warns"
    }
    fn commands(&self) -> Vec<Command> {
        vec![
            cmd!(Sudo, ["warn"], "<user> [alasan]", "Beri peringatan", warn),
            cmd!(Sudo, ["unwarn"], "<user>", "Cabut peringatan terakhir", unwarn),
            cmd!(Sudo, ["warns"], "<user>", "Lihat peringatan seseorang", warns),
            cmd!(Sudo, ["resetwarn"], "<user>", "Hapus semua peringatan seseorang", reset),
            cmd!(
                Owner,
                ["warnset"],
                "[limit 3 | aksi mute|kick|ban]",
                "Atur batas dan tindakan di grup ini",
                warnset
            ),
        ]
    }
}

fn ns(c: &Ctx) -> String {
    format!("warns:{}", c.chat_key())
}

fn rules(c: &Ctx) -> (usize, String) {
    let chat = c.chat_key();
    (
        c.app.store.get("warnlimit", &chat).unwrap_or(DEFAULT_LIMIT),
        c.app.store.get("warnaction", &chat).unwrap_or_else(|| DEFAULT_ACTION.into()),
    )
}

async fn warn(c: &Ctx) -> Result<()> {
    need_group(c)?;
    let t = c.other_target().await?;
    let key = t.peer.id.to_string();
    let reason = if t.rest.is_empty() { "tanpa alasan" } else { &t.rest };
    let mut count = 0;
    c.app.store.update(&ns(c), &key, |l: &mut Vec<String>| {
        l.push(reason.into());
        count = l.len();
    })?;
    let (limit, action) = rules(c);
    let head = format!("⚠️ {} diperingatkan ({count}/{limit})\nAlasan: {}", t.link(), esc(reason));
    if count < limit {
        return c.say(head).await;
    }
    let chat = c.chat().await?;
    let client = &c.app.client;
    // The warnings stay if this fails, so that the next one tries again.
    let done = match action.as_str() {
        "ban" => {
            client.set_banned_rights(chat, t.peer).view_messages(false).await?;
            "dibanned"
        }
        "kick" => {
            client.kick_participant(chat, t.peer).await?;
            "dikeluarkan"
        }
        _ => {
            client.set_banned_rights(chat, t.peer).send_messages(false).await?;
            "di-mute"
        }
    };
    c.app.store.remove(&ns(c), &key)?;
    c.say(format!("{head}\n🔨 Batas tercapai, {done}")).await
}

async fn unwarn(c: &Ctx) -> Result<()> {
    need_group(c)?;
    let t = c.other_target().await?;
    let mut left = None;
    c.app.store.update(&ns(c), &t.peer.id.to_string(), |l: &mut Vec<String>| {
        left = l.pop().map(|_| l.len());
    })?;
    let left = left.context("dia tidak punya peringatan")?;
    c.say(format!("✅ Peringatan terakhir {} dicabut, sisa {left}", t.link())).await
}

async fn warns(c: &Ctx) -> Result<()> {
    need_group(c)?;
    let t = c.target().await?;
    let l: Vec<String> = c.app.store.get(&ns(c), &t.peer.id.to_string()).unwrap_or_default();
    let (limit, _) = rules(c);
    let head = format!("⚠️ {}: {}/{limit}", t.link(), l.len());
    c.show(Text::new().line(raw(head)).numbered(l)).await
}

async fn reset(c: &Ctx) -> Result<()> {
    need_group(c)?;
    let t = c.other_target().await?;
    c.app.store.remove(&ns(c), &t.peer.id.to_string())?;
    c.say(format!("✅ Peringatan {} dihapus", t.link())).await
}

async fn warnset(c: &Ctx) -> Result<()> {
    need_group(c)?;
    let chat = c.chat_key();
    match split_first(&c.args) {
        ("", _) => {}
        ("limit", v) => {
            let n: usize = v.parse().ok().filter(|n| (1..=20).contains(n)).context("limit 1-20")?;
            c.app.store.set("warnlimit", &chat, &n)?;
        }
        ("aksi", v @ ("mute" | "kick" | "ban")) => c.app.store.set("warnaction", &chat, &v)?,
        _ => bail!("pakai: warnset limit 3, atau warnset aksi mute|kick|ban"),
    }
    let (limit, action) = rules(c);
    c.say(format!("<b>Peringatan di grup ini</b>\nBatas: {limit}\nTindakan: {action}")).await
}
