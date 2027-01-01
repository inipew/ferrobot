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
use crate::ui::{Keyboard, Rich, View, to_html, to_markdown};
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
    /// The same as a rich message, if it has headings or tables. See `Rich::encode`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rich: Option<String>,
}

/// In the answer of a filter: remove the message that triggered it.
pub const DELETE: &str = "{hapus}";

/// Stands between several answers.
const OR: &str = "%%%";

/// What someone typed, if it is meant as more than a normal message can show.
fn rich(markdown: &str) -> Option<Rich> {
    // The marker of filters often comes first, where it would hide a heading.
    let markdown = &match markdown.strip_prefix(DELETE) {
        Some(rest) => format!("{DELETE}\n\n{rest}"),
        None => markdown.to_string(),
    };
    let part = |s: &str| {
        // Buttons get a paragraph of their own, out of the way of everything else.
        let line = |l: &str| match l.contains("[[") && l.contains("]]") {
            true => format!("\n{l}\n"),
            false => l.to_string(),
        };
        Rich::markdown(&s.lines().map(line).collect::<Vec<_>>().join("\n"))
    };
    let all = Rich::join(markdown.split(OR).map(part), OR);
    // A line of dashes below a text would be a heading too, but is mostly just decoration.
    let heading = markdown.lines().any(|l| {
        let rest = l.trim_start_matches('#');
        rest.len() < l.len() && rest.starts_with(' ')
    });
    (all.needed() && (heading || all.has_table())).then_some(all)
}

/// One of several answers separated by `%%%`, at random.
pub fn pick(html: &str) -> &str {
    let all: Vec<_> = html.split(OR).map(str::trim).filter(|s| !s.is_empty()).collect();
    if all.is_empty() { html } else { all[fastrand::usize(..all.len())] }
}

/// What the markers stand for, as HTML.
fn values(app: &App, user: Option<&User>, chat: &str) -> [(&'static str, String); 7] {
    let now = app.now();
    let (id, name) = match user {
        Some(u) => (u.id(), u.full_name()),
        None => (app.me.id, app.me.name.clone()),
    };
    let username = match user.and_then(|u| u.username()) {
        Some(n) => format!("@{}", esc(n)),
        None => esc(&name),
    };
    [
        ("name", esc(&name)),
        ("mention", mention(id, &name)),
        ("username", username),
        ("id", id.to_string()),
        ("chat", esc(chat)),
        ("tanggal", now.strftime("%d-%m-%Y").to_string()),
        ("jam", now.strftime("%H:%M").to_string()),
    ]
}

fn has_file(m: &Message) -> bool {
    matches!(m.media(), Some(Media::Photo(_) | Media::Document(_) | Media::Sticker(_)))
}

impl Content {
    /// Takes the replied message if there is one, else `text`.
    pub async fn capture(c: &Ctx, text: &str) -> Result<Self> {
        let Some(r) = c.reply().await? else {
            if text.is_empty() {
                bail!("isinya belum ada. Tulis setelah perintahnya, atau balas sebuah pesan");
            }
            let (text, entities) = c.typed(text);
            return Ok(match rich(&to_markdown(&text, &entities)) {
                Some(r) => Self { html: r.html(), rich: Some(r.encode()), ..Self::default() },
                None => Self { html: to_html(&text, &entities), ..Self::default() },
            });
        };
        let (place, media) = match has_file(&r) {
            true => c.app.keep(&r).await.map(|(p, id)| (Some(p), Some(id)))?,
            false => (None, None),
        };
        let html = html_of(&r);
        if html.is_empty() && media.is_none() {
            bail!("jenis pesan itu tidak bisa disimpan");
        }
        let rich = Rich::received(&r).filter(|_| media.is_none()).map(|r| r.encode());
        Ok(Self { html, media, place, rich })
    }

    /// Removes a marker from the text; whether it was there.
    pub fn take(&mut self, marker: &str) -> bool {
        let had = self.html.contains(marker);
        if had {
            let without = |s: String| s.replace(marker, "").trim().to_string();
            self.html = self.html.replace(marker, "").trim().to_string();
            let rich = self.rich.as_deref().and_then(Rich::decode);
            self.rich = rich.map(|r| r.map(&without).encode());
        }
        had
    }

    /// As a rich message, if it is one.
    fn rich_view(&self, app: &App, user: Option<&User>, chat: &str) -> Option<View> {
        let all = Rich::decode(self.rich.as_deref()?)?.split(OR);
        let one = all.get(fastrand::usize(..all.len().max(1)))?.clone();
        // Before filling in names, which could look like a button.
        let (one, keys) = one.extract();
        let mut values = values(app, user, chat);
        // A bot may not link to people by their ID, but a username becomes a link by itself.
        values[1].1 = values[2].1.clone();
        let values = values.each_ref().map(|(k, v)| (*k, v.as_str()));
        let one = one.map(&|s| fill(&s, &values));
        one.fits().then(|| View::rich(one).keys(keys))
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
        if let Some(view) = self.rich_view(app, user, title) {
            return app.present(chat, reply_to, &view).await;
        }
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
        let values = values(app, user, chat);
        fill(html, &values.each_ref().map(|(k, v)| (*k, v.as_str())))
    }

    pub async fn load_media(&self, app: &App) -> Result<Option<Media>> {
        Ok(match self.media {
            None => None,
            Some(id) => {
                let found =
                    app.client.get_messages_by_id(self.place.unwrap_or(app.me.peer), &[id]).await?;
                let m = found.into_iter().next().flatten().and_then(|m| m.media());
                Some(m.context("salinan media itu di chat log sudah terhapus. Simpan ulang")?)
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{OR, pick, rich};

    #[test]
    fn variants() {
        assert_eq!(pick("satu"), "satu");
        assert_eq!(pick(""), "");
        let seen: std::collections::HashSet<_> =
            (0..200).map(|_| pick("a %%% b\n%%%\nc")).collect();
        assert_eq!(seen, ["a", "b", "c"].into());
    }

    #[test]
    fn rich_only_when_meant() {
        assert!(rich("# Judul").is_some() && rich("|a|b|\n|-|-|\n|c|d|").is_some());
        for s in ["halo", "#tag", "Selamat datang\n------", "- a\n- b", "a | b", "```\n# x\n```"] {
            assert!(rich(s).is_none(), "{s}");
        }
        let r = rich("# A\n[[Situs | https://a.b]]\n%%%\nb").unwrap();
        assert_eq!(r.split(OR).len(), 2);
        assert!(!r.split(OR)[0].clone().extract().1.is_empty());
    }
}
