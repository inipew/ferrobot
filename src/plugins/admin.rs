use std::collections::BTreeMap;
use std::fmt::Write;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use grammers_client::message::Message;
use grammers_client::tl;
use grammers_session::types::{PeerKind, PeerRef};

use crate::app::App;
use crate::ctx::{Ctx, Target, mention, split_first, topic_of};
use crate::dispatch::explain;
use crate::plugin::{ActionFn, Answer, Command, Plugin, Press};
use crate::ui::{Button, Keyboard, Text, View, code, raw};
use crate::util::{esc, fmt_duration, parse_duration};
use crate::{action, cmd, util};

/// A slip of the finger must not empty years of history.
const MAX_PURGE: usize = 5000;
/// Above this many messages, `.purge` asks first: a permanent mass-delete should never happen from
/// one mistaken reply.
const PURGE_CONFIRM: usize = 100;
/// How long that question stands.
const PURGE_WAIT: Duration = Duration::from_secs(300);

/// A large purge that waits for the owner's button press.
struct PendingPurge {
    chat: PeerRef,
    ids: Vec<i32>,
    since: Instant,
}

/// Only in memory, so that an old button does nothing after a restart.
static PURGES: Mutex<BTreeMap<String, PendingPurge>> = Mutex::new(BTreeMap::new());

pub struct Admin;

impl Plugin for Admin {
    fn name(&self) -> &'static str {
        "admin"
    }
    fn commands(&self) -> Vec<Command> {
        vec![
            cmd!(
                Sudo,
                ["ban"],
                "<orang> [durasi] [alasan]",
                "Ban seseorang, bisa dengan durasi seperti 30m, 2h, atau 7d",
                ban
            ),
            cmd!(
                Sudo,
                ["dban"],
                "[durasi] [alasan]",
                "Hapus pesan yang dibalas, lalu ban pengirimnya",
                dban
            ),
            cmd!(Sudo, ["unban"], "<orang>", "Cabut ban seseorang", unban),
            cmd!(
                Sudo,
                ["kick"],
                "<orang>",
                "Keluarkan seseorang. Dia masih boleh masuk lagi",
                kick
            ),
            cmd!(
                Sudo,
                ["mute"],
                "<orang> [durasi] [alasan]",
                "Larang seseorang mengirim pesan",
                mute
            ),
            cmd!(Sudo, ["unmute"], "<orang>", "Izinkan seseorang mengirim pesan lagi", unmute),
            cmd!(
                Sudo,
                ["lock"],
                "[jenis]",
                "Larang semua anggota melakukan sesuatu. Pilihannya pesan, media, stiker, link, polling, undang, pin, info, atau semua",
                lock
            ),
            cmd!(Sudo, ["unlock"], "<jenis>", "Buka larangan dari `.lock`", unlock),
            cmd!(
                Owner,
                ["zombies"],
                "[hapus]",
                "Hitung akun terhapus di grup ini, atau keluarkan semuanya",
                zombies
            ),
            cmd!(
                Owner,
                ["promote"],
                "<orang> [gelar]",
                "Jadikan seseorang admin, bisa dengan gelar",
                promote
            ),
            cmd!(Owner, ["demote"], "<orang>", "Cabut status admin seseorang", demote),
            cmd!(Sudo, ["admins"], "", "Tampilkan daftar admin grup", admins),
            cmd!(Sudo, ["pin"], "", "Sematkan pesan yang dibalas", pin),
            cmd!(Sudo, ["unpin"], "", "Lepas sematan pesan yang dibalas", unpin),
            cmd!(Sudo, ["del"], "", "Hapus pesan yang dibalas", del),
            cmd!(
                Owner,
                ["purge"],
                "[yakin]",
                "Hapus semua pesan, dari yang dibalas sampai yang terbaru",
                purge
            ),
            cmd!(
                Owner,
                ["purgeme"],
                "<jumlah>",
                "Hapus beberapa pesan terakhirmu di chat ini",
                purgeme
            ),
        ]
    }
    fn actions(&self) -> Vec<(&'static str, ActionFn)> {
        vec![action!("purge", press_purge)]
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

pub fn need_group(c: &Ctx) -> Result<()> {
    if c.msg.peer_id().kind() == PeerKind::User {
        bail!("perintah ini hanya untuk grup");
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

/// `mute`: may not write, else: may not be there.
async fn restrict(c: &Ctx, mute: bool) -> Result<()> {
    need_group(c)?;
    let t = c.other_target().await?;
    let (dur, reason) = split_duration(&t.rest)?;
    let req = c.app.client.set_banned_rights(c.chat().await?, t.peer);
    let mut req = if mute { req.send_messages(false) } else { req.view_messages(false) };
    if let Some(d) = dur {
        req = req.duration(d);
    }
    req.await?;
    c.say(summary(if mute { "🔇 Muted" } else { "🔨 Banned" }, &t, dur, reason)).await
}

async fn ban(c: &Ctx) -> Result<()> {
    restrict(c, false).await
}

async fn mute(c: &Ctx) -> Result<()> {
    restrict(c, true).await
}

/// Without any restriction set, all are lifted. Returns who it was.
async fn lift(c: &Ctx) -> Result<String> {
    need_group(c)?;
    let t = c.other_target().await?;
    c.app.client.set_banned_rights(c.chat().await?, t.peer).await?;
    Ok(t.link())
}

async fn unban(c: &Ctx) -> Result<()> {
    c.say(format!("✅ Ban {} dicabut", lift(c).await?)).await
}

async fn unmute(c: &Ctx) -> Result<()> {
    c.say(format!("🔊 {} boleh mengirim pesan lagi", lift(c).await?)).await
}

async fn dban(c: &Ctx) -> Result<()> {
    need_group(c)?;
    let m = c.need_reply().await?;
    ban(c).await?;
    Ok(m.delete().await?)
}

pub type Rights = tl::types::ChatBannedRights;

type Switches = fn(&mut Rights) -> Vec<&mut bool>;

/// Name, and the switches it stands for. In Telegram's terms `true` means forbidden.
const LOCKS: [(&str, Switches); 8] = [
    ("pesan", |r| vec![&mut r.send_messages, &mut r.send_plain]),
    ("media", |r| {
        vec![
            &mut r.send_media,
            &mut r.send_photos,
            &mut r.send_videos,
            &mut r.send_roundvideos,
            &mut r.send_audios,
            &mut r.send_voices,
            &mut r.send_docs,
        ]
    }),
    ("sticker", |r| {
        vec![&mut r.send_stickers, &mut r.send_gifs, &mut r.send_games, &mut r.send_inline]
    }),
    ("link", |r| vec![&mut r.embed_links]),
    ("polling", |r| vec![&mut r.send_polls]),
    ("undang", |r| vec![&mut r.invite_users]),
    ("pin", |r| vec![&mut r.pin_messages]),
    ("info", |r| vec![&mut r.change_info]),
];

pub fn set_lock(r: &mut Rights, kind: &str, on: bool) -> bool {
    let mut found = false;
    for (name, get) in LOCKS {
        if kind == name || (kind == "stiker" && name == "sticker") || kind == "semua" {
            get(r).into_iter().for_each(|b| *b = on);
            found = true;
        }
    }
    found
}

/// What ordinary members may currently not do.
pub async fn default_rights(app: &App, chat: PeerRef) -> Result<Rights> {
    use grammers_client::peer::Peer;
    use tl::Deserializable;
    let raw = match app.client.resolve_peer(chat).await? {
        Peer::Group(g) => match g.raw {
            tl::enums::Chat::Chat(x) => x.default_banned_rights,
            tl::enums::Chat::Channel(x) => x.default_banned_rights,
            _ => None,
        },
        _ => bail!("perintah ini hanya untuk grup"),
    };
    Ok(match raw {
        Some(tl::enums::ChatBannedRights::Rights(r)) => r,
        // No flags and no end date.
        None => Rights::from_bytes(&[0; 8])?,
    })
}

pub async fn set_default_rights(app: &App, chat: PeerRef, rights: Rights) -> Result<()> {
    let done = app
        .client
        .invoke(&tl::functions::messages::EditChatDefaultBannedRights {
            peer: chat.into(),
            banned_rights: rights.into(),
        })
        .await;
    match done {
        // Already in that state.
        Err(e) if e.is("CHAT_NOT_MODIFIED") => Ok(()),
        other => Ok(other.map(drop)?),
    }
}

async fn change_lock(c: &Ctx, on: bool) -> Result<()> {
    need_group(c)?;
    let mut rights = default_rights(&c.app, c.chat().await?).await?;
    let kind = c.args.to_lowercase();
    if !kind.is_empty() || !on {
        if !set_lock(&mut rights, &kind, on) {
            let all: Vec<_> = LOCKS.iter().map(|(n, _)| n.replace("sticker", "stiker")).collect();
            bail!("jenisnya tidak dikenali. Pilihannya {}, atau semua", all.join(", "));
        }
        set_default_rights(&c.app, c.chat().await?, rights.clone()).await?;
    }
    let mut out = String::from("<b>Izin anggota</b>");
    for (name, get) in LOCKS {
        let icon = if get(&mut rights).iter().any(|b| **b) { "🔒" } else { "🔓" };
        write!(out, "\n{icon} {}", name.replace("sticker", "stiker"))?;
    }
    c.say(out).await
}

async fn lock(c: &Ctx) -> Result<()> {
    change_lock(c, true).await
}

async fn unlock(c: &Ctx) -> Result<()> {
    change_lock(c, false).await
}

async fn zombies(c: &Ctx) -> Result<()> {
    need_group(c)?;
    let remove = match c.args.as_str() {
        "" => false,
        "hapus" => true,
        _ => bail!("pilihannya `.zombies`, atau `.zombies hapus`"),
    };
    let chat = c.chat().await?;
    c.progress("🧟 Memeriksa anggota…").await;
    let mut dead = vec![];
    let mut seen = 0;
    let mut it = c.app.client.iter_participants(chat);
    while let Some(p) = it.next().await? {
        seen += 1;
        if p.user.deleted() {
            dead.push(p.user);
        }
    }
    if !remove || dead.is_empty() {
        let mut out = format!("🧟 {} akun terhapus dari {seen} anggota yang terlihat", dead.len());
        if !dead.is_empty() {
            write!(out, "\nKeluarkan: <code>{}zombies hapus</code>", c.app.config.prefix)?;
        }
        return c.say(out).await;
    }
    let (total, mut gone, mut failed) = (dead.len(), 0, 0);
    let mut shown = std::time::Instant::now();
    for u in dead {
        let peer = u.to_ref().await.map_err(|e| anyhow::anyhow!("{e}"))?;
        let ok = match peer {
            Some(p) => match c.app.client.kick_participant(chat, p).await {
                Err(e) if e.is("CHAT_ADMIN_REQUIRED") => return Err(e.into()),
                r => r.is_ok(),
            },
            None => false,
        };
        if ok {
            gone += 1
        } else {
            failed += 1
        }
        if shown.elapsed() > Duration::from_secs(5) {
            shown = std::time::Instant::now();
            let _ = c.say(format!("🧟 {}/{total}", gone + failed)).await;
        }
    }
    let mut out = format!("🧹 {gone} akun terhapus dikeluarkan");
    if failed > 0 {
        write!(out, ", {failed} gagal")?;
    }
    c.say(out).await
}

async fn kick(c: &Ctx) -> Result<()> {
    need_group(c)?;
    let t = c.other_target().await?;
    c.app.client.kick_participant(c.chat().await?, t.peer).await?;
    c.say(format!("👢 {} dikeluarkan", t.link())).await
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
    c.app.cache.forget_admins(c.msg.peer_id());
    c.say(format!("⬆️ {} sekarang admin", t.link())).await
}

async fn demote(c: &Ctx) -> Result<()> {
    need_group(c)?;
    let t = c.other_target().await?;
    c.app.client.set_admin_rights(c.chat().await?, t.peer).await?;
    c.app.cache.forget_admins(c.msg.peer_id());
    c.say(format!("⬇️ {} tidak lagi menjadi admin", t.link())).await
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
    c.say("📌 Pesan disematkan").await
}

async fn unpin(c: &Ctx) -> Result<()> {
    c.need_reply().await?.unpin().await?;
    c.say("📌 Sematan dilepas").await
}

async fn del(c: &Ctx) -> Result<()> {
    c.need_reply().await?.delete().await?;
    c.delete_command().await
}

/// Whether a clean-up in `topic` may remove this message. Topics share one ID sequence, and
/// `None` is "General".
fn removable(m: &Message, topic: Option<i32>) -> bool {
    // The message that starts a topic does not say that it belongs there, so it looks like one of
    // "General". Without it the topic itself could be gone.
    let start = matches!(m.action(), Some(tl::enums::MessageAction::TopicCreate(_)));
    topic_of(m) == topic && !start
}

async fn purge(c: &Ctx) -> Result<()> {
    let sure = match c.args.as_str() {
        "" => false,
        "yakin" => true,
        _ => {
            bail!("pilihannya `.purge`, atau `.purge yakin` untuk lebih dari {PURGE_CONFIRM} pesan")
        }
    };
    let first = c.need_reply().await?;
    let chat = c.chat().await?;
    let topic = topic_of(&c.msg);
    // A reply can reach into another chat or topic, whose IDs say nothing about where to start.
    if first.peer_id() != c.msg.peer_id() || !removable(&first, topic) {
        bail!("pesan yang dibalas harus dari topik yang sama");
    }
    let first = first.id();
    let mut ids = vec![];
    let mut it = c.app.client.iter_messages(chat).offset_id(c.msg.id());
    while let Some(m) = it.next().await? {
        if m.id() < first {
            break;
        }
        if removable(&m, topic) {
            ids.push(m.id());
        }
        if ids.len() > MAX_PURGE {
            bail!("jumlahnya lebih dari {MAX_PURGE} pesan. Balas pesan yang lebih baru");
        }
    }
    if ids.len() > PURGE_CONFIRM && !sure {
        return confirm_purge(c, ids).await;
    }
    delete_and_report(c, ids).await
}

/// Shows how much would go, and a button to go ahead.
async fn confirm_purge(c: &Ctx, ids: Vec<i32>) -> Result<()> {
    let chat = c.chat().await?;
    let n = ids.len();
    let key = format!("{}:{}", chat.id, c.msg.id());
    {
        let mut all = util::lock(&PURGES);
        all.retain(|_, p| p.since.elapsed() < PURGE_WAIT);
        all.insert(key.clone(), PendingPurge { chat, ids, since: Instant::now() });
    }
    let text = Text::new()
        .title("⚠️ Hapus banyak pesan")
        .line(format!("{n} pesan akan dihapus permanen dan tidak bisa dipulihkan."));
    let again = format!("{}purge yakin", c.app.config.prefix);
    let typed = text
        .clone()
        .blank()
        .line(raw(format!("Kalau yakin, balas lagi pesan yang sama dengan {}", code(again))));
    let button = Button::call(format!("🗑 Hapus {n} pesan"), "purge", &key);
    let view = View::new(text.hint("Tombol ini berlaku 5 menit."))
        .keys(Keyboard::new().row([button]).close())
        .without_buttons(typed);
    c.show(view).await
}

async fn press_purge(p: &Press) -> Result<Answer> {
    let held = util::lock(&PURGES).remove(&p.arg).filter(|x| x.since.elapsed() < PURGE_WAIT);
    let Some(PendingPurge { chat, ids, .. }) = held else {
        let text = "⌛ Konfirmasi ini sudah kedaluwarsa, jadi tidak ada yang dihapus.";
        return Ok(Answer::View(View::html(text)));
    };
    let n = ids.len();
    let app = p.app.clone();
    let mut work = tokio::spawn(async move { delete_ids(&app, chat, &ids).await });
    // Telegram waits only a few seconds for the answer to a press.
    if let Ok(done) = tokio::time::timeout(Duration::from_secs(5), &mut work).await {
        return Ok(Answer::View(View::html(format!("🧹 {} pesan dihapus", done??))));
    }
    let app = p.app.clone();
    tokio::spawn(async move {
        let text = match work.await.unwrap_or_else(|e| Err(e.into())) {
            Ok(n) => format!("🧹 Purge selesai: {n} pesan dihapus"),
            Err(e) => format!("❌ Purge berhenti di tengah jalan: {}", esc(&explain(&e))),
        };
        if let Err(e) = app.notify(&View::html(text)).await {
            tracing::warn!("{e:#}");
        }
    });
    Ok(Answer::View(View::html(format!(
        "🧹 Menghapus {n} pesan… Nanti dikabari kalau sudah selesai."
    ))))
}

async fn purgeme(c: &Ctx) -> Result<()> {
    let n: usize =
        c.args.parse().ok().filter(|n| (1..=1000).contains(n)).context("jumlah 1-1000")?;
    let chat = c.chat().await?;
    let topic = topic_of(&c.msg);
    let mut ids = vec![];
    let mut it = c.app.client.search_messages(chat).sent_by_self().offset_id(c.msg.id());
    while ids.len() < n
        && let Some(m) = it.next().await?
    {
        if removable(&m, topic) {
            ids.push(m.id());
        }
    }
    delete_and_report(c, ids).await
}

async fn delete_and_report(c: &Ctx, ids: Vec<i32>) -> Result<()> {
    let chat = c.chat().await?;
    let deleted = delete_ids(&c.app, chat, &ids).await?;
    c.say(format!("🧹 {deleted} pesan dihapus")).await?;
    tokio::time::sleep(Duration::from_secs(3)).await;
    c.delete_command().await
}

/// Telegram accepts at most 100 message IDs per delete call.
async fn delete_ids(app: &App, chat: PeerRef, ids: &[i32]) -> Result<usize> {
    let mut deleted = 0;
    for part in ids.chunks(100) {
        deleted += app.client.delete_messages(chat, part).await?;
    }
    Ok(deleted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locks_change_only_their_kind() {
        use tl::Deserializable;
        let mut r = Rights::from_bytes(&[0; 8]).unwrap();
        assert!(set_lock(&mut r, "media", true));
        assert!(r.send_photos && r.send_docs && !r.send_messages && !r.pin_messages);
        assert!(set_lock(&mut r, "semua", false));
        assert!(!r.send_photos);
        assert!(!set_lock(&mut r, "apa", true));
    }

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
