use std::fmt::Write;

use anyhow::{Context, Result, bail};
use grammers_client::peer::Peer;
use grammers_client::tl;
use grammers_session::types::{PeerId, PeerKind};

use crate::cmd;
use crate::ctx::{Ctx, peer_name, split_first, topic_of};
use crate::plugin::{Command, Plugin};
use crate::ui::{Text, code};
use crate::util::esc;

pub struct Misc;

impl Plugin for Misc {
    fn name(&self) -> &'static str {
        "misc"
    }
    fn commands(&self) -> Vec<Command> {
        vec![
            cmd!(Sudo, ["id"], "", "Tampilkan ID chat, pesan, dan pengirimnya", id),
            cmd!(Sudo, ["whois", "info"], "[orang]", "Tampilkan info sebuah akun", whois),
            cmd!(Sudo, ["chatinfo"], "", "Tampilkan info grup atau channel ini", chatinfo),
            cmd!(
                Owner,
                ["tr"],
                "[bahasa] [teks]",
                "Terjemahkan teks atau pesan yang dibalas. Tanpa kode bahasa, hasilnya bahasa Indonesia",
                translate
            ),
            cmd!(Owner, ["react"], "<emoji>", "Beri reaksi pada pesan yang dibalas", react),
            cmd!(Owner, ["fsave"], "", "Teruskan pesan yang dibalas ke Saved Messages", fsave),
        ]
    }
}

async fn id(c: &Ctx) -> Result<()> {
    let mut out = format!("Chat: <code>{}</code>", c.msg.peer_id());
    if let Some(t) = topic_of(&c.msg) {
        write!(out, "\nTopik: <code>{t}</code>")?;
    }
    if let Some(r) = c.reply().await? {
        write!(out, "\nPesan: <code>{}</code>", r.id())?;
        if let Some(s) = r.sender_id() {
            let s = if s == PeerId::self_user() { c.app.me.id } else { s };
            write!(out, "\nPengirim: <code>{s}</code>")?;
        }
    } else {
        write!(out, "\nPesan: <code>{}</code>", c.msg.id())?;
    }
    c.say(out).await
}

async fn whois(c: &Ctx) -> Result<()> {
    let peer = if c.args.is_empty() && c.reply().await?.is_none() {
        c.app.me.peer
    } else {
        c.target().await?.peer
    };
    let Peer::User(u) = c.app.client.resolve_peer(peer).await? else {
        bail!("itu bukan akun pengguna");
    };
    let tl::enums::users::UserFull::Full(full) =
        c.app.client.invoke(&tl::functions::users::GetFullUser { id: peer.into() }).await?;
    let tl::enums::UserFull::Full(full) = full.full_user;

    let names: Vec<_> = u.usernames().iter().map(|n| format!("@{n}")).collect();
    let flags: Vec<_> = [
        (u.is_bot(), "bot"),
        (u.verified(), "terverifikasi"),
        (u.scam(), "SCAM"),
        (u.contact(), "kontak"),
        (u.deleted(), "akun terhapus"),
    ]
    .iter()
    .filter(|(on, _)| *on)
    .map(|(_, l)| *l)
    .collect();
    let text = Text::new()
        .title(u.full_name())
        .field("ID", code(u.id().to_string()))
        .field_opt("Username", some(names.join(", ")))
        .field_opt("Status", some(flags.join(", ")))
        .field_opt("Grup bersama", positive(Some(full.common_chats_count)))
        .field_opt("Bio", full.about.and_then(some));
    c.show(text).await
}

fn some(s: String) -> Option<String> {
    Some(s).filter(|s| !s.is_empty())
}

fn positive(n: Option<i32>) -> Option<String> {
    n.filter(|n| *n > 0).map(|n| n.to_string())
}

async fn chatinfo(c: &Ctx) -> Result<()> {
    let chat = c.chat().await?;
    let peer = c.app.client.resolve_peer(chat).await?;
    let full = match &peer {
        Peer::User(_) => return whois(c).await,
        _ if chat.id.kind() == PeerKind::Channel => {
            c.app
                .client
                .invoke(&tl::functions::channels::GetFullChannel { channel: chat.into() })
                .await?
        }
        _ => {
            c.app
                .client
                .invoke(&tl::functions::messages::GetFullChat { chat_id: chat.into() })
                .await?
        }
    };
    let tl::enums::messages::ChatFull::Full(full) = full;
    let names: Vec<_> = peer.usernames().iter().map(|n| format!("@{n}")).collect();
    let text = Text::new()
        .title(peer_name(&peer))
        .field("ID", code(chat.id.to_string()))
        .field_opt("Username", some(names.join(", ")));
    let (text, about) = match full.full_chat {
        tl::enums::ChatFull::ChannelFull(f) => (
            text.field_opt("Anggota", positive(f.participants_count))
                .field_opt("Online", positive(f.online_count))
                .field_opt("Admin", positive(f.admins_count))
                .field_opt("Diban", positive(f.kicked_count))
                .field_opt("Slow mode (detik)", positive(f.slowmode_seconds)),
            f.about,
        ),
        tl::enums::ChatFull::Full(f) => {
            let n = match &f.participants {
                tl::enums::ChatParticipants::Participants(p) => Some(p.participants.len() as i32),
                _ => None,
            };
            (text.field_opt("Anggota", positive(n)), f.about)
        }
        _ => (text, String::new()),
    };
    c.show(text.when(!about.is_empty(), |t| t.blank().line(about))).await
}

/// `en halo` -> (en, halo); `halo dunia` -> (id, halo dunia)
fn split_lang(args: &str) -> (&str, &str) {
    let (first, rest) = split_first(args);
    let code = first.len() == 2 && first.chars().all(|c| c.is_ascii_lowercase());
    if code { (first, rest) } else { ("id", args) }
}

async fn translate(c: &Ctx) -> Result<()> {
    let (lang, text) = split_lang(&c.args);
    let text = match c.reply().await? {
        Some(r) if text.is_empty() => r.text().to_string(),
        _ => text.to_string(),
    };
    if text.is_empty() {
        bail!("teksnya belum ada. Tulis setelah perintahnya, atau balas sebuah pesan");
    }
    let tl::enums::messages::TranslatedText::TranslateResult(res) = c
        .app
        .client
        .invoke(&tl::functions::messages::TranslateText {
            peer: None,
            id: None,
            text: Some(vec![tl::types::TextWithEntities { text, entities: vec![] }.into()]),
            to_lang: lang.into(),
            tone: None,
        })
        .await?;
    let tl::enums::TextWithEntities::Entities(t) =
        res.result.into_iter().next().context("Telegram tidak memberi terjemahan")?;
    c.say(format!("🌐 <b>{lang}</b>\n{}", esc(&t.text))).await
}

async fn react(c: &Ctx) -> Result<()> {
    if c.args.is_empty() {
        bail!("emojinya belum ditulis. Contoh: `.react 👍`");
    }
    c.need_reply().await?.react(c.args.as_str()).await?;
    c.delete_command().await
}

async fn fsave(c: &Ctx) -> Result<()> {
    c.need_reply().await?.forward_to(c.app.me.peer).await?;
    c.delete_command().await
}

#[cfg(test)]
mod tests {
    use super::split_lang;

    #[test]
    fn languages() {
        assert_eq!(split_lang("en apa kabar"), ("en", "apa kabar"));
        assert_eq!(split_lang("good morning"), ("id", "good morning"));
        assert_eq!(split_lang("ja"), ("ja", ""));
        assert_eq!(split_lang(""), ("id", ""));
    }
}
