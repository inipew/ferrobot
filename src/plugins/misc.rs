use std::fmt::Write;

use anyhow::{Context, Result, bail};
use grammers_client::peer::Peer;
use grammers_client::tl;
use grammers_session::types::PeerId;

use crate::cmd;
use crate::ctx::{Ctx, split_first, topic_of};
use crate::plugin::{Command, Plugin};
use crate::util::esc;

pub struct Misc;

impl Plugin for Misc {
    fn name(&self) -> &'static str {
        "misc"
    }
    fn commands(&self) -> Vec<Command> {
        vec![
            cmd!(Sudo, ["id"], "", "ID chat, pesan dan pengirim", id),
            cmd!(Sudo, ["whois", "info"], "[user]", "Info sebuah akun", whois),
            cmd!(Owner, ["tr"], "[bahasa] [teks]", "Terjemahkan teks atau pesan yang di-reply (default: id)", translate),
            cmd!(Owner, ["react"], "<emoji>", "Beri reaksi ke pesan yang di-reply", react),
            cmd!(Owner, ["fsave"], "", "Teruskan pesan yang di-reply ke Saved Messages", fsave),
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
        PeerId::self_user().to_ambient_ref()
    } else {
        c.target().await?.peer
    };
    let Peer::User(u) = c.app.client.resolve_peer(peer).await? else {
        bail!("itu bukan akun user");
    };
    let tl::enums::users::UserFull::Full(full) =
        c.app.client.invoke(&tl::functions::users::GetFullUser { id: peer.into() }).await?;
    let tl::enums::UserFull::Full(full) = full.full_user;

    let mut out = format!("<b>{}</b>\nID: <code>{}</code>", esc(&u.full_name()), u.id());
    let names: Vec<_> = u.usernames().iter().map(|n| format!("@{}", esc(n))).collect();
    if !names.is_empty() {
        write!(out, "\nUsername: {}", names.join(", "))?;
    }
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
    if !flags.is_empty() {
        write!(out, "\nStatus: {}", flags.join(", "))?;
    }
    if full.common_chats_count > 0 {
        write!(out, "\nGrup bersama: {}", full.common_chats_count)?;
    }
    if let Some(bio) = full.about.filter(|b| !b.is_empty()) {
        write!(out, "\nBio: {}", esc(&bio))?;
    }
    c.say(out).await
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
        bail!("tidak ada teks untuk diterjemahkan");
    }
    let tl::enums::messages::TranslatedText::TranslateResult(res) = c
        .app
        .client
        .invoke(&tl::functions::messages::TranslateText {
            peer: None,
            id: None,
            text: Some(vec![
                tl::types::TextWithEntities { text, entities: vec![] }.into(),
            ]),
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
        bail!("pakai: react <emoji>");
    }
    c.need_reply().await?.react(c.args.as_str()).await?;
    c.delete_command().await
}

async fn fsave(c: &Ctx) -> Result<()> {
    c.need_reply().await?.forward_to(PeerId::self_user().to_ambient_ref()).await?;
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
