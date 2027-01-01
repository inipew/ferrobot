use anyhow::{Context, Result, bail};
use grammers_session::types::{PeerId, PeerRef};

use super::admin::need_group;
use crate::app::App;
use crate::cmd;
use crate::ctx::{Ctx, split_first};
use crate::groups::Punish;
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
            cmd!(
                Sudo,
                ["warn"],
                "<orang> [alasan]",
                "Beri seseorang peringatan, bisa dengan alasan",
                warn
            ),
            cmd!(Sudo, ["unwarn"], "<orang>", "Cabut peringatan terakhir seseorang", unwarn),
            cmd!(Sudo, ["warns"], "<orang>", "Tampilkan peringatan seseorang", warns),
            cmd!(Sudo, ["resetwarn"], "<orang>", "Hapus semua peringatan seseorang", reset),
            cmd!(
                Owner,
                ["warnset"],
                "[limit 3 | aksi mute|kick|ban]",
                "Atur batas peringatan di grup ini, dan tindakan saat batasnya tercapai",
                warnset
            ),
        ]
    }
}

fn ns(chat: PeerId) -> String {
    format!("warns:{chat}")
}

fn rules(app: &App, chat: PeerId) -> (usize, String) {
    let chat = chat.to_string();
    (
        app.store.get("warnlimit", &chat).unwrap_or(DEFAULT_LIMIT),
        app.store.get("warnaction", &chat).unwrap_or_else(|| DEFAULT_ACTION.into()),
    )
}

/// Warns someone, and acts when the limit is reached. Returns the announcement.
pub async fn add(
    app: &App,
    chat: PeerRef,
    user: PeerRef,
    who: &str,
    reason: &str,
) -> Result<String> {
    let key = user.id.to_string();
    let mut count = 0;
    app.store.update(&ns(chat.id), &key, |l: &mut Vec<String>| {
        l.push(reason.into());
        count = l.len();
    })?;
    let (limit, action) = rules(app, chat.id);
    let head = format!("⚠️ {who} diperingatkan ({count}/{limit})\nAlasan: {}", esc(reason));
    if count < limit {
        return Ok(head);
    }
    // The warnings stay if this fails, so that the next one tries again.
    let done = Punish::parse(&action)?.apply(app, chat, user).await?;
    app.store.remove(&ns(chat.id), &key)?;
    Ok(format!("{head}\n🔨 Batas tercapai, {done}"))
}

async fn warn(c: &Ctx) -> Result<()> {
    need_group(c)?;
    let t = c.other_target().await?;
    let reason = if t.rest.is_empty() { "tanpa alasan" } else { &t.rest };
    let text = add(&c.app, c.chat().await?, t.peer, &t.link(), reason).await?;
    c.say(text).await
}

async fn unwarn(c: &Ctx) -> Result<()> {
    need_group(c)?;
    let t = c.other_target().await?;
    let (ns, key) = (ns(c.msg.peer_id()), t.peer.id.to_string());
    let mut l: Vec<String> = c.app.store.get(&ns, &key).unwrap_or_default();
    l.pop().context("dia belum punya peringatan")?;
    let left = l.len();
    if left == 0 {
        c.app.store.remove(&ns, &key)?;
    } else {
        c.app.store.set(&ns, &key, &l)?;
    }
    c.say(format!("✅ Peringatan terakhir {} dicabut, sisa {left}", t.link())).await
}

async fn warns(c: &Ctx) -> Result<()> {
    need_group(c)?;
    let t = c.target().await?;
    let l: Vec<String> =
        c.app.store.get(&ns(c.msg.peer_id()), &t.peer.id.to_string()).unwrap_or_default();
    let (limit, _) = rules(&c.app, c.msg.peer_id());
    let head = format!("⚠️ {}: {}/{limit}", t.link(), l.len());
    c.show(Text::new().line(raw(head)).numbered(l)).await
}

async fn reset(c: &Ctx) -> Result<()> {
    need_group(c)?;
    let t = c.other_target().await?;
    c.app.store.remove(&ns(c.msg.peer_id()), &t.peer.id.to_string())?;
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
        _ => bail!(
            "pengaturan itu tidak ada. Contoh: `.warnset limit 3`, atau `.warnset aksi mute` (bisa juga kick, ban)"
        ),
    }
    let (limit, action) = rules(&c.app, c.msg.peer_id());
    c.say(format!("<b>Peringatan di grup ini</b>\nBatas: {limit}\nTindakan: {action}")).await
}
