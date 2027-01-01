use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use grammers_session::types::PeerRef;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::Arc;
use tracing::{info, warn};

use crate::app::App;
use crate::cmd;
use crate::ctx::{Ctx, peer_name, split_first, topic_of};
use crate::plugin::{Command, Plugin};
use crate::tasks::Single;
use crate::ui::{Text, b, link, truncate};
use crate::util::esc;

const NS: &str = "rss";
const EVERY: i64 = 15 * 60;
/// New entries posted at once; a site that republishes its archive must not flood a chat.
const AT_ONCE: usize = 5;
const REMEMBER: usize = 300;
/// Failures in a row before the owner hears about it.
const COMPLAIN: u32 = 8;

#[derive(Default)]
pub struct Feeds {
    job: Single,
}

#[derive(Serialize, Deserialize, Clone)]
struct Feed {
    chat: PeerRef,
    chat_title: String,
    topic: Option<i32>,
    url: String,
    title: String,
    /// IDs of entries that need no post any more, newest last.
    seen: Vec<String>,
    next: i64,
    failures: u32,
}

#[derive(Debug, PartialEq)]
struct Entry {
    id: String,
    title: String,
    url: Option<String>,
}

/// Title and entries, oldest first.
fn parse(bytes: &[u8]) -> Result<(String, Vec<Entry>)> {
    let f = feed_rs::parser::parse(bytes).ok().context("alamat itu bukan feed RSS atau Atom")?;
    let title = f.title.map(|t| t.content).unwrap_or_else(|| "Tanpa judul".into());
    let entries = f.entries.into_iter().map(|e| Entry {
        title: e.title.map(|t| t.content).unwrap_or_else(|| "Tanpa judul".into()),
        url: e.links.into_iter().map(|l| l.href).find(|u| u.starts_with("http")),
        id: e.id,
    });
    let mut entries: Vec<_> = entries.collect();
    entries.reverse();
    Ok((title.trim().to_string(), entries))
}

/// Entries that are not in `seen` yet.
fn fresh<'a>(seen: &[String], entries: &'a [Entry]) -> Vec<&'a Entry> {
    let seen: HashSet<&str> = seen.iter().map(String::as_str).collect();
    entries.iter().filter(|e| !seen.contains(e.id.as_str())).collect()
}

/// Forgets the oldest ones, but never what the feed still shows: that would look new again.
fn trim(seen: &mut Vec<String>, shown: usize) {
    let extra = seen.len().saturating_sub(shown + REMEMBER);
    seen.drain(..extra);
}

async fn check(app: &App, f: &mut Feed) -> Result<()> {
    let (_, entries) = parse(&app.web.bytes(&f.url).await?)?;
    let new = fresh(&f.seen, &entries);
    // The newest ones, if there are too many.
    let (old, new) = new.split_at(new.len().saturating_sub(AT_ONCE));
    f.seen.extend(old.iter().map(|e| e.id.clone()));
    for e in new {
        let title = truncate(&e.title, 300);
        let text = Text::new().line(format!("📰 {}", f.title));
        let text = match &e.url {
            Some(u) => text.line(b(link(title, u))),
            None => text.line(b(title)),
        };
        app.send(f.chat, f.topic, &text.html(), None).await?;
        // Only now: what could not be sent is tried again.
        f.seen.push(e.id.clone());
    }
    trim(&mut f.seen, entries.len());
    Ok(())
}

async fn round(app: &App) -> Result<()> {
    let now = app.now().timestamp().as_second();
    for id in app.store.keys(NS) {
        let Some(mut f) = app.store.get::<Feed>(NS, &id) else { continue };
        if f.next > now {
            continue;
        }
        let done = check(app, &mut f).await;
        match &done {
            Ok(()) => f.failures = 0,
            Err(e) => {
                f.failures += 1;
                warn!("rss {id} ({}): {e:#}", f.url);
            }
        }
        // Slower and slower for a site that is down, up to once a day.
        f.next = now + EVERY * i64::from(f.failures.max(1)).min(96);
        // Removed meanwhile: do not bring it back.
        if app.store.has(NS, &id) {
            app.store.set(NS, &id, &f)?;
        }
        if let (Err(e), COMPLAIN) = (done, f.failures) {
            app.log(&format!(
                "📰 Feed {id} ({}) terus gagal dibuka: {}",
                esc(&f.title),
                esc(&format!("{e:#}"))
            ))
            .await?;
        }
    }
    Ok(())
}

#[async_trait]
impl Plugin for Feeds {
    fn name(&self) -> &'static str {
        "feeds"
    }
    fn commands(&self) -> Vec<Command> {
        vec![
            cmd!(
                Owner,
                ["rss"],
                "<url>",
                "Kirim artikel baru dari feed RSS atau Atom ke chat ini. Diperiksa tiap 15 menit",
                add
            ),
            cmd!(Owner, ["feeds"], "", "Tampilkan daftar feed", list),
            cmd!(Owner, ["unrss"], "<nomor>", "Hentikan sebuah feed", remove),
        ]
    }

    async fn on_tick(&self, app: &Arc<App>) -> Result<()> {
        if !app.store.is_empty(NS) {
            // On its own, since slow sites must not hold up reminders.
            let app = app.clone();
            self.job.start("rss", async move { round(&app).await });
        }
        Ok(())
    }
}

async fn add(c: &Ctx) -> Result<()> {
    let (url, _) = split_first(&c.args);
    if url.is_empty() {
        bail!("link feed-nya belum ditulis. Contoh: `.rss https://contoh.com/feed`");
    }
    c.progress("📰 Membaca feed…").await;
    let (title, entries) = parse(&c.app.web.bytes(url).await?)?;
    let latest = entries.last().map(|e| e.title.clone());
    // What is there now is old news.
    let seen = entries.into_iter().map(|e| e.id).collect();
    let n = c.app.store.number(NS)?;
    let f = Feed {
        chat: c.chat().await?,
        chat_title: c.msg.peer().map(peer_name).unwrap_or_else(|| "chat ini".into()),
        topic: topic_of(&c.msg),
        url: url.into(),
        title: truncate(&title, 100),
        seen,
        next: c.app.now().timestamp().as_second() + EVERY,
        failures: 0,
    };
    c.app.store.set(NS, &n, &f)?;
    info!("feed {n} ditambahkan: {url}");
    let text = Text::new()
        .title("📰 Feed ditambahkan")
        .field("Nama", f.title)
        .field_opt("Terbaru", latest)
        .line(format!("Hentikan: {}unrss {n}", c.app.config.prefix));
    c.show(text).await
}

async fn list(c: &Ctx) -> Result<()> {
    let mut text = Text::new().title("📰 Feed");
    let all = c.app.store.numbered::<Feed>(NS);
    for (id, f) in &all {
        let trouble = if f.failures > 0 { " ⚠️ gagal dibuka" } else { "" };
        text = text.line(format!("{id}. {} → {}{trouble}", f.title, f.chat_title));
    }
    c.show(text.when(all.is_empty(), |t| t.line("Belum ada"))).await
}

async fn remove(c: &Ctx) -> Result<()> {
    if !c.app.store.remove(NS, &c.args)? {
        bail!("tidak ada feed nomor {}", c.args);
    }
    c.say("🗑 Feed dihentikan").await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rss_and_atom() {
        let rss = br#"<rss version="2.0"><channel><title> Kabar </title>
            <item><title>Dua &amp; tiga</title><link>https://a.b/2</link><guid>g2</guid></item>
            <item><title>Satu</title><link>https://a.b/1</link><guid>g1</guid></item></channel></rss>"#;
        let (title, e) = parse(rss).unwrap();
        assert_eq!((title.as_str(), e.len()), ("Kabar", 2));
        assert_eq!((e[0].id.as_str(), e[1].title.as_str()), ("g1", "Dua & tiga"));
        let atom = br#"<feed xmlns="http://www.w3.org/2005/Atom"><title>A</title>
            <entry><id>x</id><title>T</title><link href="https://a.b/x"/></entry></feed>"#;
        assert_eq!(parse(atom).unwrap().1[0].url.as_deref(), Some("https://a.b/x"));
        assert!(parse(b"<html></html>").is_err());
    }

    #[test]
    fn only_new_entries_count() {
        let e = |ids: &[u32]| -> Vec<Entry> {
            ids.iter().map(|i| Entry { id: i.to_string(), title: "".into(), url: None }).collect()
        };
        let old = ["1", "2"].map(String::from);
        assert_eq!(fresh(&old, &e(&[2, 3])), [&e(&[3])[0]]);
        // A feed longer than what is remembered must not come back again and again.
        let mut seen: Vec<String> = (0..2000).map(|n| n.to_string()).collect();
        trim(&mut seen, 1000);
        assert_eq!(seen.len(), 1000 + REMEMBER);
        let shown: Vec<u32> = (1000..2000).collect();
        assert!(fresh(&seen, &e(&shown)).is_empty());
    }
}
