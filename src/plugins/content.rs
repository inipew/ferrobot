//! Saved message content, shared by notes and filters.

use anyhow::{Context, Result, bail};
use grammers_client::media::Media;
use grammers_client::message::Message;
use grammers_session::types::{PeerId, PeerRef};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

use crate::app::App;
use crate::ctx::Ctx;
use crate::util::esc;

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Content {
    pub html: String,
    /// ID of a copy in Saved Messages. File references expire, so the media is looked up fresh
    /// each time, and the copy survives deletion of the original.
    pub media: Option<i32>,
}

fn has_file(m: &Message) -> bool {
    matches!(m.media(), Some(Media::Photo(_) | Media::Document(_) | Media::Sticker(_)))
}

impl Content {
    /// Takes the replied message if there is one, else `text`.
    pub async fn capture(c: &Ctx, text: &str) -> Result<Self> {
        let Some(r) = c.reply().await? else {
            if text.is_empty() {
                bail!("tulis isinya, atau reply ke sebuah pesan");
            }
            return Ok(Self { html: esc(text), media: None });
        };
        let media = if has_file(&r) {
            let me = PeerId::self_user().to_ambient_ref();
            Some(r.forward_to(me).await?.id())
        } else {
            None
        };
        let html = r.html_text();
        if html.is_empty() && media.is_none() {
            bail!("jenis pesan itu tidak bisa disimpan");
        }
        Ok(Self { html, media })
    }

    pub async fn send(&self, app: &Arc<App>, chat: PeerRef, reply_to: Option<i32>) -> Result<()> {
        app.send(chat, reply_to, &self.html, self.load_media(app).await?.as_ref()).await?;
        Ok(())
    }

    pub async fn load_media(&self, app: &App) -> Result<Option<Media>> {
        Ok(match self.media {
            None => None,
            Some(id) => {
                let me = PeerId::self_user().to_ambient_ref();
                let found = app.client.get_messages_by_id(me, &[id]).await?;
                let m = found.into_iter().next().flatten().and_then(|m| m.media());
                Some(m.context("salinan medianya di Saved Messages sudah terhapus")?)
            }
        })
    }
}
