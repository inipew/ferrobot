use std::io::Cursor;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use grammers_client::media::{Document, Downloadable, Media};
use grammers_client::message::InputMessage;
use grammers_client::{InvocationError, tl};
use grammers_session::types::PeerId;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::app::App;
use crate::cmd;
use crate::ctx::Ctx;
use crate::imaging::{self, Sticker};
use crate::plugin::{Command, Plugin};
use crate::ui::{Text, link};

const NS: &str = "stickers";
const MAX_IMAGE: usize = 20 * 1024 * 1024;
const MAX_CLIP: usize = 50 * 1024 * 1024;

pub struct Stickers;

/// Two kangs at once would race to create the same pack.
static TURN: Mutex<()> = Mutex::const_new(());

impl Plugin for Stickers {
    fn name(&self) -> &'static str {
        "stickers"
    }
    fn commands(&self) -> Vec<Command> {
        vec![
            cmd!(
                Owner,
                ["kang"],
                "[emoji]",
                "Masukkan sticker, foto, GIF atau video yang di-reply ke pack kamu",
                kang
            ),
            cmd!(Owner, ["unkang"], "", "Keluarkan sticker yang di-reply dari pack kamu", unkang),
            cmd!(
                Owner,
                ["pack"],
                "[judul <teks> | baru]",
                "Daftar pack kamu, ganti judul, atau mulai pack baru",
                pack
            ),
            cmd!(Owner, ["setemoji"], "<emoji>", "Ganti emoji sticker di pack kamu", set_emoji),
            cmd!(Owner, ["getsticker"], "", "Ubah sticker yang di-reply menjadi file", getsticker),
        ]
    }
}

/// Which pack is being filled. Short names are global on Telegram, hence the user ID in them.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
struct Current {
    number: u32,
    /// Packs known to exist, by short name.
    packs: Vec<String>,
    title: Option<String>,
}

impl Current {
    fn load(app: &App) -> Self {
        let none = Self { number: 1, packs: vec![], title: None };
        app.store.get(NS, "current").unwrap_or(none)
    }
    fn save(&self, app: &App) -> Result<()> {
        app.store.set(NS, "current", self)
    }
    fn short_name(&self, me: PeerId) -> String {
        format!("ferro_{}_{}", me.bare_id().unwrap_or_default(), self.number)
    }
    fn full_title(&self, owner: &str) -> String {
        let base = match &self.title {
            Some(t) => t.clone(),
            None => format!("Pack {owner}"),
        };
        let suffix = if self.number > 1 { format!(" #{}", self.number) } else { String::new() };
        let room = 64 - suffix.encode_utf16().count();
        let mut used = 0;
        let base: String = base
            .chars()
            .take_while(|c| {
                used += c.len_utf16();
                used <= room
            })
            .collect();
        format!("{}{suffix}", base.trim())
    }
}

fn by_name(short_name: &str) -> tl::enums::InputStickerSet {
    tl::types::InputStickerSetShortName { short_name: short_name.into() }.into()
}

/// The first word that looks like emoji: symbols outside ASCII, no letters.
fn emoji_in(args: &str) -> Option<&str> {
    args.split_whitespace()
        .find(|w| !w.is_ascii() && !w.chars().any(char::is_alphabetic))
}

async fn fetch<D: Downloadable>(c: &Ctx, media: &D, max: usize) -> Result<Vec<u8>> {
    let mut out = vec![];
    let mut it = c.app.client.iter_download(media);
    while let Some(chunk) = it.next().await? {
        out.extend(chunk);
        if out.len() > max {
            bail!("file terlalu besar, maksimal {} MB", max / 1024 / 1024);
        }
    }
    Ok(out)
}

/// A folder that disappears again, whatever happens in between.
struct Scratch(PathBuf);

impl Scratch {
    fn new(c: &Ctx) -> Result<Self> {
        let name = format!("tmp-{}-{:x}", c.msg.id(), fastrand::u64(..));
        let dir = c.app.config.data_dir.join(name);
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn convert_image(bytes: Vec<u8>) -> Result<Sticker> {
    tokio::task::spawn_blocking(move || imaging::static_sticker(&bytes)).await?
}

/// Uploads a file as a sticker document that a pack can refer to.
async fn upload(c: &Ctx, s: Sticker, mime: &str, emoji: &str) -> Result<tl::enums::InputDocument> {
    let ext = match mime {
        "video/webm" => "webm",
        "application/x-tgsticker" => "tgs",
        _ => "webp",
    };
    let client = &c.app.client;
    let up = client
        .upload_stream(&mut Cursor::new(&s.bytes), s.bytes.len(), format!("sticker.{ext}"))
        .await?;
    let attributes = vec![
        tl::types::DocumentAttributeImageSize { w: s.width as i32, h: s.height as i32 }.into(),
        tl::types::DocumentAttributeSticker {
            mask: false,
            alt: emoji.into(),
            stickerset: tl::enums::InputStickerSet::Empty,
            mask_coords: None,
        }
        .into(),
        tl::types::DocumentAttributeFilename { file_name: format!("sticker.{ext}") }.into(),
    ];
    let media = tl::types::InputMediaUploadedDocument {
        nosound_video: false,
        force_file: false,
        spoiler: false,
        file: up.raw,
        thumb: None,
        mime_type: mime.into(),
        attributes,
        stickers: None,
        video_cover: None,
        video_timestamp: None,
        ttl_seconds: None,
    };
    let me = c.app.me.peer;
    let done = client
        .upload_media(me, tl::enums::InputMedia::UploadedDocument(media))
        .await?;
    match done {
        Some(Media::Sticker(s)) => Ok(s.document.to_raw_input_document()),
        Some(Media::Document(d)) => Ok(d.to_raw_input_document()),
        _ => bail!("Telegram tidak menerima file sticker"),
    }
}

/// Adds to the current pack, creating it if needed and moving on when it is full.
/// Returns the short name and whether the pack is new.
async fn add_to_pack(
    app: &App,
    document: tl::enums::InputDocument,
    emoji: &str,
) -> Result<(String, bool)> {
    let item: tl::enums::InputStickerSetItem = tl::types::InputStickerSetItem {
        document,
        emoji: emoji.into(),
        mask_coords: None,
        keywords: None,
    }
    .into();
    let mut cur = Current::load(app);
    for _ in 0..50 {
        let name = cur.short_name(app.me.id);
        let added = app
            .client
            .invoke(&tl::functions::stickers::AddStickerToSet {
                stickerset: by_name(&name),
                sticker: item.clone(),
            })
            .await;
        let created = match added {
            Ok(_) => false,
            Err(InvocationError::Rpc(e)) if e.is("*STICKERS_TOO_MUCH") => {
                cur.number += 1;
                continue;
            }
            Err(InvocationError::Rpc(e)) if e.is("STICKERSET_INVALID") => {
                let made = app
                    .client
                    .invoke(&tl::functions::stickers::CreateStickerSet {
                        masks: false,
                        emojis: false,
                        text_color: false,
                        user_id: tl::enums::InputUser::UserSelf,
                        title: cur.full_title(&app.me.name),
                        short_name: name.clone(),
                        thumb: None,
                        stickers: vec![item.clone()],
                        software: None,
                    })
                    .await;
                match made {
                    Ok(_) => true,
                    // Names of deleted packs can stay reserved.
                    Err(InvocationError::Rpc(e)) if e.is("*SHORT_NAME_OCCUPIED") => {
                        cur.number += 1;
                        continue;
                    }
                    Err(e) => return Err(e.into()),
                }
            }
            Err(e) => return Err(e.into()),
        };
        if !cur.packs.contains(&name) {
            cur.packs.push(name.clone());
        }
        cur.save(app)?;
        return Ok((name, created));
    }
    bail!("tidak menemukan nama pack yang kosong")
}

fn sticker_file_problem(e: &anyhow::Error) -> bool {
    matches!(e.downcast_ref::<InvocationError>(), Some(InvocationError::Rpc(r))
        if r.name.starts_with("STICKER_") && !r.is("STICKER_EMOJI_INVALID"))
}

fn doc_size(d: &Document) -> (u32, u32) {
    d.resolution().map_or((512, 512), |(w, h)| (w.max(1) as u32, h.max(1) as u32))
}

async fn kang(c: &Ctx) -> Result<()> {
    let r = c.need_reply().await?;
    let media = r.media().context("reply ke sticker, foto, GIF atau video")?;
    let chosen = emoji_in(&c.args);
    c.say("🎨 Mengambil…").await?;
    let _turn = TURN.lock().await;

    let (name, created) = match &media {
        // Already meets every rule: refer to the same file, no download needed.
        Media::Sticker(s) => {
            let emoji = chosen.unwrap_or(s.emoji());
            let emoji = if emoji.is_empty() { "🤔" } else { emoji };
            let doc = &s.document;
            match add_to_pack(&c.app, doc.to_raw_input_document(), emoji).await {
                Err(e) if sticker_file_problem(&e) => {
                    // Telegram did not take the file as it is: make a copy of our own.
                    let mime = doc.mime_type().unwrap_or("image/webp").to_string();
                    let bytes = fetch(c, doc, MAX_IMAGE).await?;
                    let (width, height) = doc_size(doc);
                    let s = if mime == "image/webp" || mime == "image/png" {
                        convert_image(bytes).await?
                    } else {
                        Sticker { bytes, width, height }
                    };
                    let mime = if mime == "image/png" { "image/webp" } else { &mime };
                    let up = upload(c, s, mime, emoji).await?;
                    add_to_pack(&c.app, up, emoji).await?
                }
                other => other?,
            }
        }
        other => {
            let emoji = chosen.unwrap_or("🤔");
            let mime = match other {
                Media::Photo(_) => "image/jpeg",
                Media::Document(d) => d.mime_type().unwrap_or(""),
                _ => "",
            };
            let (sticker, mime) = if mime == "image/gif" || mime.starts_with("video/") {
                if let Media::Document(d) = other
                    && d.size().is_some_and(|s| s > MAX_CLIP)
                {
                    bail!("video terlalu besar, maksimal {} MB", MAX_CLIP / 1024 / 1024);
                }
                let dir = Scratch::new(c)?;
                let input = dir.0.join("input");
                tokio::fs::write(&input, fetch(c, other, MAX_CLIP).await?).await?;
                (imaging::video_sticker(&input, &dir.0).await?, "video/webm")
            } else if mime.starts_with("image/") {
                (convert_image(fetch(c, other, MAX_IMAGE).await?).await?, "image/webp")
            } else {
                bail!("itu tidak bisa dijadikan sticker. Reply ke sticker, foto, GIF atau video");
            };
            let up = upload(c, sticker, mime, emoji).await?;
            add_to_pack(&c.app, up, emoji).await?
        }
    };
    let what = if created { "Pack baru dibuat" } else { "Masuk ke pack" };
    c.say(format!("✅ {what}: <a href=\"https://t.me/addstickers/{name}\">lihat pack</a>")).await
}

async fn replied_sticker(c: &Ctx) -> Result<grammers_client::media::Sticker> {
    match c.need_reply().await?.media() {
        Some(Media::Sticker(s)) => Ok(s),
        _ => bail!("reply ke sebuah sticker"),
    }
}

async fn unkang(c: &Ctx) -> Result<()> {
    let s = replied_sticker(c).await?;
    // Telegram itself refuses stickers from packs of other people.
    c.app
        .client
        .invoke(&tl::functions::stickers::RemoveStickerFromSet {
            sticker: s.document.to_raw_input_document(),
        })
        .await?;
    c.say("🗑 Sticker dikeluarkan dari pack").await
}

async fn set_emoji(c: &Ctx) -> Result<()> {
    let emoji = emoji_in(&c.args).context("pakai: setemoji <emoji>")?;
    let s = replied_sticker(c).await?;
    c.app
        .client
        .invoke(&tl::functions::stickers::ChangeSticker {
            sticker: s.document.to_raw_input_document(),
            emoji: Some(emoji.into()),
            mask_coords: None,
            keywords: None,
        })
        .await?;
    c.say(format!("✅ Emoji sticker menjadi {emoji}")).await
}

async fn pack(c: &Ctx) -> Result<()> {
    let mut cur = Current::load(&c.app);
    let (action, rest) = crate::ctx::split_first(&c.args);
    match action {
        "" => {}
        "judul" => {
            if rest.is_empty() {
                bail!("pakai: pack judul <teks>");
            }
            cur.title = Some(rest.into());
            let name = cur.short_name(c.app.me.id);
            if cur.packs.contains(&name) {
                c.app
                    .client
                    .invoke(&tl::functions::stickers::RenameStickerSet {
                        stickerset: by_name(&name),
                        title: cur.full_title(&c.app.me.name),
                    })
                    .await?;
            }
            cur.save(&c.app)?;
        }
        "baru" => {
            // An unused pack is new already.
            if cur.packs.contains(&cur.short_name(c.app.me.id)) {
                cur.number += 1;
                cur.save(&c.app)?;
            }
        }
        _ => bail!("pakai: pack, pack judul <teks>, atau pack baru"),
    }
    let packs = cur.packs.iter().map(|p| link(p, &format!("https://t.me/addstickers/{p}")));
    let text = Text::new()
        .title("🎨 Pack kamu")
        .field("Sedang diisi", cur.full_title(&c.app.me.name))
        .items(packs)
        .when(cur.packs.is_empty(), |t| {
            t.hint(format!("Belum ada isinya. Reply ke sticker atau foto: {}kang", c.app.config.prefix))
        });
    c.show(text).await
}

async fn getsticker(c: &Ctx) -> Result<()> {
    let s = replied_sticker(c).await?;
    let bytes = fetch(c, &s.document, MAX_IMAGE).await?;
    let (bytes, name) = match s.document.mime_type() {
        Some("video/webm") => (bytes, "sticker.webm"),
        Some("application/x-tgsticker") => (bytes, "sticker.tgs"),
        _ => (tokio::task::spawn_blocking(move || imaging::to_png(&bytes)).await??, "sticker.png"),
    };
    let up = c
        .app
        .client
        .upload_stream(&mut Cursor::new(&bytes), bytes.len(), name.into())
        .await?;
    let msg = InputMessage::new().text("").file(up).reply_to(c.anchor());
    c.app.client.send_message(c.chat().await?, msg).await?;
    c.delete_command().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emoji_arguments() {
        assert_eq!(emoji_in("😂"), Some("😂"));
        assert_eq!(emoji_in("lucu 👨‍👩‍👧 ya"), Some("👨‍👩‍👧"));
        assert_eq!(emoji_in("❤️"), Some("❤️"));
        assert_eq!(emoji_in("halo"), None);
        assert_eq!(emoji_in("é"), None);
        assert_eq!(emoji_in(""), None);
    }

    #[test]
    fn titles_fit_the_limit() {
        let mut c = Current { number: 1, packs: vec![], title: None };
        assert_eq!(c.full_title("Pew"), "Pack Pew");
        c.number = 12;
        c.title = Some("😀".repeat(60));
        let t = c.full_title("Pew");
        assert!(t.encode_utf16().count() <= 64 && t.ends_with(" #12"));
        assert_eq!(c.short_name(PeerId::user(42).unwrap()), "ferro_42_12");
    }
}
