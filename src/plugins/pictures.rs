use std::collections::HashMap;
use std::io::Cursor;

use anyhow::{Context, Result, bail};
use grammers_client::media::{Media, Uploaded};
use grammers_client::message::{InputMessage, Message};
use grammers_client::peer::Peer;
use grammers_client::tl;
use grammers_session::types::PeerId;

use super::files::protected;
use super::stickers::{convert_image, fetch, sticker_media};
use crate::cmd;
use crate::ctx::{Ctx, peer_name, reply_id_of};
use crate::draw::{self, Look, Quote};
use crate::plugin::{Command, Plugin};
use crate::ui::{Text, code, truncate};

const MAX_IMAGE: usize = 20 * 1024 * 1024;
const MAX_QUOTES: usize = 10;

/// Pictures made by the bot itself.
pub struct Pictures;

impl Plugin for Pictures {
    fn name(&self) -> &'static str {
        "pictures"
    }
    fn commands(&self) -> Vec<Command> {
        vec![
            cmd!(
                Owner,
                ["q", "quote"],
                "[jumlah] [foto]",
                "Jadikan pesan yang di-reply sticker kutipan; 3 berarti tiga pesan mulai dari situ. foto: kirim sebagai gambar PNG",
                quote
            ),
            cmd!(Owner, ["meme"], "<atas> | <bawah>", "Tulis teks meme di foto atau sticker yang di-reply", meme),
            cmd!(
                Owner,
                ["qr"],
                "[teks]",
                "Buat QR dari teks, atau baca QR di gambar yang di-reply",
                qr
            ),
        ]
    }
}

/// Cuts a text with entities (offsets in UTF-16 units) into runs of the same look.
fn styled(text: &str, entities: &[tl::enums::MessageEntity]) -> Vec<(String, Look)> {
    use tl::enums::MessageEntity as E;
    let mut out: Vec<(String, Look)> = vec![];
    let mut at = 0i32;
    for c in text.chars() {
        let mut look = Look::default();
        let mut hidden = false;
        for e in entities {
            let (from, len) = (e.offset(), e.length());
            if at < from || at >= from + len {
                continue;
            }
            match e {
                E::Bold(_) => look.bold = true,
                E::Italic(_) => look.italic = true,
                E::Code(_) | E::Pre(_) => look.code = true,
                E::Url(_) | E::TextUrl(_) | E::Mention(_) | E::MentionName(_) | E::Hashtag(_)
                | E::Email(_) | E::BotCommand(_) => look.link = true,
                // Someone hid this on purpose; a picture has no way to reveal it on tap.
                E::Spoiler(_) => hidden = true,
                _ => {}
            }
        }
        at += c.len_utf16() as i32;
        let c = if hidden && !c.is_whitespace() { '▒' } else { c };
        match out.last_mut() {
            Some((s, l)) if *l == look => s.push(c),
            _ => out.push((c.to_string(), look)),
        }
    }
    out
}

/// What stands for a message without text in a one-line preview.
pub fn kind_of(m: &Message) -> &'static str {
    match m.media() {
        Some(Media::Photo(_)) => "🖼 Foto",
        Some(Media::Sticker(_)) => "Sticker",
        Some(Media::Document(d)) => match d.mime_type().unwrap_or("") {
            t if t.starts_with("video/") => "🎬 Video",
            t if t.starts_with("audio/") => "🎵 Audio",
            t if t.starts_with("image/") => "🖼 Gambar",
            _ => "📎 File",
        },
        Some(Media::Poll(_)) => "📊 Polling",
        Some(Media::Contact(_)) => "👤 Kontak",
        Some(Media::Geo(_) | Media::GeoLive(_) | Media::Venue(_)) => "📍 Lokasi",
        Some(Media::Dice(_)) => "🎲 Dadu",
        _ => "Pesan",
    }
}

async fn author(c: &Ctx, m: &Message) -> Result<(String, i64, Option<Peer>)> {
    // A forward from someone who hides their account has just a name.
    if let Some(tl::enums::MessageFwdHeader::Header(h)) = m.forward_header() {
        if let Some(name) = h.from_name {
            return Ok((name, 0, None));
        }
        if let Some(id) = h.from_id.map(PeerId::from)
            && let Ok(p) = c.app.known_peer(id).await
            && let Ok(p) = c.app.client.resolve_peer(p).await
        {
            return Ok((peer_name(&p), id.bare_id().unwrap_or(0), Some(p)));
        }
    }
    let peer = if c.app.is_mine(m) {
        Some(c.app.client.resolve_peer(c.app.me.peer).await?)
    } else {
        match c.app.sender(m).await? {
            Some(u) => Some(Peer::User(u)),
            None => m.sender().or(m.peer()).cloned(),
        }
    };
    let name = peer.as_ref().map_or_else(|| "?".into(), peer_name);
    let id = peer.as_ref().and_then(|p| p.id().bare_id()).unwrap_or(0);
    Ok((name, id, peer))
}

async fn quote(c: &Ctx) -> Result<()> {
    let first = c.need_reply().await?;
    let (mut count, mut as_photo) = (1, false);
    for w in c.args.split_whitespace() {
        match w.parse::<usize>() {
            Ok(n) if (1..=MAX_QUOTES).contains(&n) => count = n,
            _ if w == "foto" => as_photo = true,
            _ => bail!("pakai: q, q 3 (maksimal {MAX_QUOTES}), q foto"),
        }
    }
    let mut messages = vec![first.clone()];
    if count > 1 {
        // Newest first, from the command back to the replied message.
        let mut it = c.app.client.iter_messages(c.chat().await?).offset_id(c.msg.id()).limit(300);
        let mut later = vec![];
        while let Some(m) = it.next().await? {
            if m.id() <= first.id() {
                break;
            }
            if m.action().is_none() {
                later.push(m);
            }
        }
        messages.extend(later.into_iter().rev().take(count - 1));
    }

    let mut avatars: HashMap<i64, Option<Vec<u8>>> = HashMap::new();
    let mut items = vec![];
    for m in &messages {
        let (name, id, peer) = author(c, m).await?;
        if let std::collections::hash_map::Entry::Vacant(slot) = avatars.entry(id) {
            // A missing or unreadable picture is no reason to fail: there are initials.
            let photo = match &peer {
                Some(p) => p.photo(false).await.ok().flatten(),
                None => None,
            };
            slot.insert(match photo {
                Some(p) => fetch(c, &p, MAX_IMAGE).await.ok(),
                None => None,
            });
        }
        let picture = match m.media() {
            Some(x @ Media::Photo(_)) => Some(fetch(c, &x, MAX_IMAGE).await?),
            Some(Media::Sticker(s)) if s.document.mime_type() == Some("image/webp") => {
                Some(fetch(c, &s.document, MAX_IMAGE).await?)
            }
            _ => None,
        };
        let text = truncate(m.text(), 1200);
        let mut spans = styled(&text, m.fmt_entities().map_or(&[], Vec::as_slice));
        if text.is_empty() && picture.is_none() {
            spans = vec![(kind_of(m).into(), Look { italic: true, ..Look::default() })];
        }
        let reply = match reply_id_of(m) {
            Some(_) => match m.get_reply().await {
                Ok(Some(r)) => {
                    let text = if r.text().is_empty() { kind_of(&r).into() } else { r.text().into() };
                    Some((author(c, &r).await?.0, text))
                }
                _ => None,
            },
            None => None,
        };
        items.push(Quote {
            name,
            seed: id,
            avatar: avatars.get(&id).cloned().flatten(),
            text: spans,
            reply,
            picture,
        });
    }
    let png = tokio::task::spawn_blocking(move || draw::png(draw::quote(&items)?)).await??;
    let msg = if as_photo {
        InputMessage::new().text("").file(put(c, png, "quote.png").await?)
    } else {
        let s = convert_image(png).await?;
        let up = put(c, s.bytes.clone(), "sticker.webp").await?;
        InputMessage::new().text("").media(sticker_media(up, &s, "image/webp", "💬"))
    };
    finish(c, msg).await
}

async fn put(c: &Ctx, bytes: Vec<u8>, name: &str) -> Result<Uploaded> {
    let n = bytes.len();
    Ok(c.app.client.upload_stream(&mut Cursor::new(bytes), n, name.into()).await?)
}

async fn finish(c: &Ctx, msg: InputMessage) -> Result<()> {
    c.app.client.send_message(c.chat().await?, msg.reply_to(c.anchor())).await?;
    c.delete_command().await
}

/// The picture in a message, for tools that work on one.
pub async fn picture(c: &Ctx, m: &Message) -> Result<(Vec<u8>, bool)> {
    if protected(m) && !c.app.is_mine(m) {
        bail!("pemilik chat itu melarang menyimpan konten");
    }
    match m.media() {
        Some(x @ Media::Photo(_)) => Ok((fetch(c, &x, MAX_IMAGE).await?, false)),
        Some(Media::Sticker(s)) if s.document.mime_type() == Some("image/webp") => {
            Ok((fetch(c, &s.document, MAX_IMAGE).await?, true))
        }
        Some(Media::Document(d)) if d.mime_type().is_some_and(|t| t.starts_with("image/")) => {
            Ok((fetch(c, &d, MAX_IMAGE).await?, false))
        }
        _ => bail!("reply ke foto, gambar atau sticker biasa"),
    }
}

async fn meme(c: &Ctx) -> Result<()> {
    let (top, bottom) = c.args.split_once('|').unwrap_or((&c.args, ""));
    if top.trim().is_empty() && bottom.trim().is_empty() {
        bail!("pakai: meme <atas> | <bawah>");
    }
    let (top, bottom) = (truncate(top, 200), truncate(bottom, 200));
    let (bytes, sticker) = picture(c, &c.need_reply().await?).await?;
    let img = tokio::task::spawn_blocking(move || {
        let img = draw::meme(&bytes, &top, &bottom)?;
        if sticker { draw::png(img) } else { draw::jpeg(&img) }
    })
    .await??;
    let msg = if sticker {
        let s = convert_image(img).await?;
        let up = put(c, s.bytes.clone(), "sticker.webp").await?;
        InputMessage::new().text("").media(sticker_media(up, &s, "image/webp", "😂"))
    } else {
        InputMessage::new().text("").photo(put(c, img, "meme.jpg").await?)
    };
    finish(c, msg).await
}

/// Fields of a merchant QR (EMV): two digits for the tag, two for the length, then the value.
fn emv(s: &str) -> Option<HashMap<&str, &str>> {
    let (mut rest, mut out) = (s, HashMap::new());
    while !rest.is_empty() {
        let n: usize = rest.get(2..4)?.parse().ok()?;
        out.insert(rest.get(..2)?, rest.get(4..4 + n)?);
        rest = rest.get(4 + n..)?;
    }
    (out.get("00") == Some(&"01")).then_some(out)
}

async fn qr(c: &Ctx) -> Result<()> {
    let reply = c.reply().await?;
    if c.args.is_empty()
        && let Some(r) = &reply
        && r.media().is_some()
    {
        let (bytes, _) = picture(c, r).await?;
        let found = tokio::task::spawn_blocking(move || draw::read_qr(&bytes)).await??;
        if found.is_empty() {
            bail!("tidak ada QR yang terbaca di gambar itu");
        }
        let mut text = Text::new().title("🔳 Isi QR");
        for s in &found {
            if let Some(f) = emv(s) {
                text = text
                    .field_opt("Merchant", f.get("59").copied())
                    .field_opt("Kota", f.get("60").copied())
                    .field_opt("Nominal", f.get("54").copied());
            }
            text = text.line(code(s));
        }
        return c.show(text).await;
    }
    let text = match reply {
        Some(r) if c.args.is_empty() => r.text().to_string(),
        _ => c.args.clone(),
    };
    if text.is_empty() {
        bail!("tulis teksnya, atau reply ke gambar QR");
    }
    let png = tokio::task::spawn_blocking(move || draw::png(draw::qr(&text)?)).await??;
    let up = put(c, png, "qr.png").await.context("tidak bisa mengunggah")?;
    finish(c, InputMessage::new().text("").photo(up)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entities_become_looks() {
        let bold = tl::types::MessageEntityBold { offset: 3, length: 2 }.into();
        let hide = tl::types::MessageEntitySpoiler { offset: 6, length: 3 }.into();
        // The emoji takes two units.
        let s = styled("😀 ab x y", &[bold, hide]);
        assert_eq!(s.len(), 3);
        assert_eq!(s[0], ("😀 ".into(), Look::default()));
        assert_eq!(s[1], ("ab".into(), Look { bold: true, ..Look::default() }));
        assert_eq!(s[2].0, " ▒ ▒");
    }

    #[test]
    fn merchant_codes() {
        let f = emv("0002015907Toko Pw6007Bandung").unwrap();
        assert_eq!((f["59"], f["60"]), ("Toko Pw", "Bandung"));
        assert!(emv("https://a.b").is_none() && emv("").is_none() && emv("0002").is_none());
    }
}
