use std::fmt::Write;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use grammers_client::tl;
use grammers_session::types::PeerKind;

use crate::cmd;
use crate::ctx::{Ctx, Target, mention, split_first, topic_of};
use crate::plugin::{Command, Plugin};
use crate::util::{esc, fmt_duration, parse_duration};

pub struct Admin;

impl Plugin for Admin {
    fn name(&self) -> &'static str {
        "admin"
    }
    fn commands(&self) -> Vec<Command> {
        vec![
            cmd!(Sudo, ["ban"], "<user> [durasi] [alasan]", "Ban; durasi seperti 30m, 2h, 7d", ban),
            cmd!(Sudo, ["unban"], "<user>", "Cabut ban", unban),
            cmd!(Sudo, ["kick"], "<user>", "Keluarkan, boleh masuk lagi", kick),
            cmd!(Sudo, ["mute"], "<user> [durasi] [alasan]", "Larang mengirim pesan", mute),
            cmd!(Sudo, ["unmute"], "<user>", "Izinkan mengirim pesan lagi", unmute),
            cmd!(Owner, ["promote"], "<user> [gelar]", "Jadikan admin", promote),
            cmd!(Owner, ["demote"], "<user>", "Cabut admin", demote),
            cmd!(Sudo, ["admins"], "", "Daftar admin grup", admins),
            cmd!(Sudo, ["pin"], "", "Pin pesan yang di-reply", pin),
            cmd!(Sudo, ["unpin"], "", "Lepas pin pesan yang di-reply", unpin),
            cmd!(Sudo, ["del"], "", "Hapus pesan yang di-reply", del),
            cmd!(Owner, ["purge"], "", "Hapus semua pesan dari yang di-reply sampai sini", purge),
            cmd!(Owner, ["purgeme"], "<jumlah>", "Hapus N pesan terakhirmu di chat ini", purgeme),
        ]
    }
}

/// Telegram treats bans shorter than 30 seconds or longer than 366 days as permanent.
fn split_duration(rest: &str) -> Result<(Option<Duration>, &str)> {
    let (first, reason) = split_first(rest);
    // A bare number would be ambiguous ("ban 3 strikes"), so a unit is required.
    if !first.ends_with(|c: char| c.is_ascii_alphabetic()) {
        return Ok((None, rest));
    }
    match parse_duration(first) {
        Some(d) if !(30..=366 * 86400).contains(&d.as_secs()) => {
            bail!("durasi harus antara 30 detik dan 366 hari")
        }
        Some(d) => Ok((Some(d), reason)),
        None => Ok((None, rest)),
    }
}

fn need_group(c: &Ctx) -> Result<()> {
    if c.msg.peer_id().kind() == PeerKind::User {
        bail!("ini hanya untuk grup");
    }
    Ok(())
}

fn summary(what: &str, t: &Target, d: Option<Duration>, reason: &str) -> String {
    let mut s = format!("{what} {}", t.link());
    if let Some(d) = d {
        s += &format!(" selama {}", fmt_duration(d));
    }
    if !reason.is_empty() {
        s += &format!("\nAlasan: {}", esc(reason));
    }
    s
}

async fn ban(c: &Ctx) -> Result<()> {
    need_group(c)?;
    let t = c.other_target().await?;
    let (dur, reason) = split_duration(&t.rest)?;
    let mut req = c.app.client.set_banned_rights(c.chat().await?, t.peer).view_messages(false);
    if let Some(d) = dur {
        req = req.duration(d);
    }
    req.await?;
    c.say(summary("🔨 Banned", &t, dur, reason)).await
}

async fn unban(c: &Ctx) -> Result<()> {
    need_group(c)?;
    let t = c.other_target().await?;
    c.app.client.set_banned_rights(c.chat().await?, t.peer).await?;
    c.say(format!("✅ Ban {} dicabut", t.link())).await
}

async fn kick(c: &Ctx) -> Result<()> {
    need_group(c)?;
    let t = c.other_target().await?;
    c.app.client.kick_participant(c.chat().await?, t.peer).await?;
    c.say(format!("👢 {} dikeluarkan", t.link())).await
}

async fn mute(c: &Ctx) -> Result<()> {
    need_group(c)?;
    let t = c.other_target().await?;
    let (dur, reason) = split_duration(&t.rest)?;
    let mut req = c.app.client.set_banned_rights(c.chat().await?, t.peer).send_messages(false);
    if let Some(d) = dur {
        req = req.duration(d);
    }
    req.await?;
    c.say(summary("🔇 Muted", &t, dur, reason)).await
}

async fn unmute(c: &Ctx) -> Result<()> {
    need_group(c)?;
    let t = c.other_target().await?;
    c.app.client.set_banned_rights(c.chat().await?, t.peer).await?;
    c.say(format!("🔊 {} boleh bicara lagi", t.link())).await
}

async fn promote(c: &Ctx) -> Result<()> {
    need_group(c)?;
    let t = c.other_target().await?;
    if t.rest.chars().count() > 16 {
        bail!("gelar maksimal 16 karakter");
    }
    // Deliberately without add_admins and anonymous.
    c.app
        .client
        .set_admin_rights(c.chat().await?, t.peer)
        .change_info(true)
        .delete_messages(true)
        .ban_users(true)
        .invite_users(true)
        .pin_messages(true)
        .manage_call(true)
        .rank(t.rest.clone())
        .await?;
    c.say(format!("⬆️ {} sekarang admin", t.link())).await
}

async fn demote(c: &Ctx) -> Result<()> {
    need_group(c)?;
    let t = c.other_target().await?;
    c.app.client.set_admin_rights(c.chat().await?, t.peer).await?;
    c.say(format!("⬇️ {} bukan admin lagi", t.link())).await
}

async fn admins(c: &Ctx) -> Result<()> {
    use grammers_client::peer::Role;
    need_group(c)?;
    let mut it = c
        .app
        .client
        .iter_participants(c.chat().await?)
        .filter(tl::enums::ChannelParticipantsFilter::ChannelParticipantsAdmins);
    let mut out = String::from("<b>Admin</b>");
    while let Some(p) = it.next().await? {
        // Basic groups ignore the filter and return everyone.
        let icon = match p.role {
            Role::Creator(_) => "👑",
            Role::Admin(_) => "•",
            _ => continue,
        };
        write!(out, "\n{icon} {}", mention(p.user.id(), &p.user.full_name()))?;
    }
    c.say(out).await
}

async fn pin(c: &Ctx) -> Result<()> {
    c.need_reply().await?.pin().await?;
    c.say("📌 Dipin").await
}

async fn unpin(c: &Ctx) -> Result<()> {
    c.need_reply().await?.unpin().await?;
    c.say("📌 Pin dilepas").await
}

async fn del(c: &Ctx) -> Result<()> {
    c.need_reply().await?.delete().await?;
    c.delete_command().await
}

async fn purge(c: &Ctx) -> Result<()> {
    let first = c.need_reply().await?.id();
    let chat = c.chat().await?;
    let topic = topic_of(&c.msg);
    let mut ids = vec![];
    let mut it = c.app.client.iter_messages(chat).offset_id(c.msg.id());
    while let Some(m) = it.next().await? {
        if m.id() < first {
            break;
        }
        // Topics share one ID sequence: leave the other topics alone.
        if topic_of(&m) == topic {
            ids.push(m.id());
        }
    }
    delete_and_report(c, ids).await
}

async fn purgeme(c: &Ctx) -> Result<()> {
    let n: usize = c.args.parse().ok().filter(|n| (1..=1000).contains(n)).context("jumlah 1-1000")?;
    let chat = c.chat().await?;
    let topic = topic_of(&c.msg);
    let mut ids = vec![];
    let mut it = c.app.client.search_messages(chat).sent_by_self().offset_id(c.msg.id());
    while ids.len() < n
        && let Some(m) = it.next().await?
    {
        if topic_of(&m) == topic {
            ids.push(m.id());
        }
    }
    delete_and_report(c, ids).await
}

async fn delete_and_report(c: &Ctx, ids: Vec<i32>) -> Result<()> {
    let chat = c.chat().await?;
    let mut deleted = 0;
    for part in ids.chunks(100) {
        deleted += c.app.client.delete_messages(chat, part).await?;
    }
    c.say(format!("🧹 {deleted} pesan dihapus")).await?;
    tokio::time::sleep(Duration::from_secs(3)).await;
    c.delete_command().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duration_and_reason() {
        let (d, r) = split_duration("2h spam iklan").unwrap();
        assert_eq!((d.unwrap().as_secs(), r), (7200, "spam iklan"));
        assert_eq!(split_duration("3 kali spam").unwrap(), (None, "3 kali spam"));
        assert_eq!(split_duration("spam").unwrap(), (None, "spam"));
        assert_eq!(split_duration("").unwrap(), (None, ""));
        assert!(split_duration("5s").is_err());
        assert!(split_duration("400d").is_err());
    }
}
