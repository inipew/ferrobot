//! Saved message content, shared by notes and filters.

use anyhow::{Context, Result, bail};
use grammers_client::media::Media;
use grammers_client::message::Message;
use grammers_client::peer::User;
use grammers_session::types::PeerRef;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

use crate::app::App;
use crate::ctx::{Ctx, html_of, mention, peer_name};
use crate::ui::{Keyboard, View};
use crate::util::{esc, fill};

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Content {
    pub html: String,
    /// ID of a copy in `place`. File references expire, so the media is looked up fresh each
    /// time, and the copy survives deletion of the original.
    pub media: Option<i32>,
    /// `None` for content saved before version 0.3, which used Saved Messages.
    #[serde(default)]
    pub place: Option<PeerRef>,
}

/// One of several answers separated by `%%%`, at random.
pub fn pick(html: &str) -> &str {
    let all: Vec<_> = html.split("%%%").map(str::trim).filter(|s| !s.is_empty()).collect();
    if all.is_empty() { html } else { all[fastrand::usize(..all.len())] }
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
            return Ok(Self { html: esc(text), ..Self::default() });
        };
        let (place, media) = match has_file(&r) {
            true => c.app.keep(&r).await.map(|(p, id)| (Some(p), Some(id)))?,
            false => (None, None),
        };
        let html = html_of(&r);
        if html.is_empty() && media.is_none() {
            bail!("jenis pesan itu tidak bisa disimpan");
        }
        Ok(Self { html, media, place })
    }

    /// Sends it as a reaction to `about`, whose author fills the `{name}`-style markers.
    pub async fn send(
        &self,
        app: &Arc<App>,
        chat: PeerRef,
        reply_to: Option<i32>,
        about: &Message,
    ) -> Result<()> {
        // Only looked up when the text asks for it.
        let user = match self.html.contains('{') && !app.is_mine(about) {
            true => app.sender(about).await?,
            false => None,
        };
        let title = about.peer().map(peer_name).unwrap_or_else(|| app.me.name.clone());
        self.send_about(app, chat, reply_to, user.as_ref(), &title).await
    }

    /// `user` fills the markers; without one it is the owner.
    pub async fn send_about(
        &self,
        app: &Arc<App>,
        chat: PeerRef,
        reply_to: Option<i32>,
        user: Option<&User>,
        title: &str,
    ) -> Result<()> {
        let html = self.render(app, user, title);
        let (html, keys) = Keyboard::extract(&html);
        let view = View::html(html).keys(keys);
        match self.load_media(app).await? {
            // Inline results of a bot cannot carry the account's own files.
            Some(m) => app.send(chat, reply_to, &view.as_text(), Some(&m)).await.map(drop),
            None => app.present(chat, reply_to, &view).await,
        }
    }

    /// Picks one of the variants and fills the markers: `{name}`, `{mention}`, `{username}`,
    /// `{id}`, `{chat}`, `{tanggal}` and `{jam}`.
    pub fn render(&self, app: &App, user: Option<&User>, chat: &str) -> String {
        let html = pick(&self.html);
        if !html.contains('{') {
            return html.to_string();
        }
        let now = app.now();
        let (id, name) = match user {
            Some(u) => (u.id(), u.full_name()),
            None => (app.me.id, app.me.name.clone()),
        };
        let username = match user.and_then(|u| u.username()) {
            Some(n) => format!("@{}", esc(n)),
            None => esc(&name),
        };
        let values = [
            ("name", esc(&name)),
            ("mention", mention(id, &name)),
            ("username", username),
            ("id", id.to_string()),
            ("chat", esc(chat)),
            ("tanggal", now.strftime("%d-%m-%Y").to_string()),
            ("jam", now.strftime("%H:%M").to_string()),
        ];
        fill(html, &values.each_ref().map(|(k, v)| (*k, v.as_str())))
    }

    pub async fn load_media(&self, app: &App) -> Result<Option<Media>> {
        Ok(match self.media {
            None => None,
            Some(id) => {
                let found =
                    app.client.get_messages_by_id(self.place.unwrap_or(app.me.peer), &[id]).await?;
                let m = found.into_iter().next().flatten().and_then(|m| m.media());
                Some(m.context("salinan medianya di chat log sudah terhapus")?)
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::pick;

    #[test]
    fn variants() {
        assert_eq!(pick("satu"), "satu");
        assert_eq!(pick(""), "");
        let seen: std::collections::HashSet<_> =
            (0..200).map(|_| pick("a %%% b\n%%%\nc")).collect();
        assert_eq!(seen, ["a", "b", "c"].into());
    }
}
