use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use async_trait::async_trait;

use super::content::Content;
use crate::cmd;
use crate::ctx::Ctx;
use crate::plugin::{Command, Event, Flow, Plugin};
use crate::util::esc;

/// Keeps two auto-responders from talking to each other forever.
const COOLDOWN: Duration = Duration::from_secs(10);

#[derive(Default)]
pub struct Filters {
    last: Mutex<HashMap<String, Instant>>,
}

fn ns(chat: &str) -> String {
    format!("filters:{chat}")
}

/// Case-insensitive match on whole words, so `hai` does not fire inside "sahaina".
fn matches(text: &str, trigger: &str) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let text = text.to_lowercase();
    text.match_indices(trigger).any(|(i, m)| {
        let before = text[..i].chars().next_back();
        let after = text[i + m.len()..].chars().next();
        !(before.is_some_and(word) && trigger.starts_with(word))
            && !(after.is_some_and(word) && trigger.ends_with(word))
    })
}

#[async_trait]
impl Plugin for Filters {
    fn name(&self) -> &'static str {
        "filters"
    }
    fn commands(&self) -> Vec<Command> {
        vec![
            cmd!(Owner, ["filter"], "<kata> | <jawaban>", "Jawab otomatis di chat ini; jawaban bisa dari reply", add),
            cmd!(Owner, ["filters"], "", "Daftar filter chat ini", list),
            cmd!(Owner, ["stop"], "<kata>", "Hapus filter", stop),
        ]
    }

    async fn on_message(&self, ev: &Event<'_>) -> Result<Flow> {
        if ev.mine || ev.msg.text().is_empty() {
            return Ok(Flow::Continue);
        }
        let ns = ns(&ev.msg.peer_id().to_string());
        let keys = ev.app.store.keys(&ns);
        let Some(key) = keys.into_iter().find(|k| matches(ev.msg.text(), k)) else {
            return Ok(Flow::Continue);
        };
        // Only asked once a trigger matched: it may need a request to Telegram.
        if ev.app.sender(ev.msg).await?.is_some_and(|u| u.is_bot()) {
            return Ok(Flow::Continue);
        }
        {
            let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
            last.retain(|_, t| t.elapsed() < COOLDOWN);
            if last.insert(format!("{ns}/{key}"), Instant::now()).is_some() {
                return Ok(Flow::Continue);
            }
        }
        if let Some(content) = ev.app.store.get::<Content>(&ns, &key) {
            content.send(ev.app, ev.app.chat_of(ev.msg).await?, Some(ev.msg.id())).await?;
        }
        Ok(Flow::Continue)
    }
}

async fn add(c: &Ctx) -> Result<()> {
    let (key, text) = c.args.split_once('|').unwrap_or((&c.args, ""));
    let key = key.trim().to_lowercase();
    if key.is_empty() {
        bail!("pakai: filter <kata> | <jawaban>");
    }
    let content = Content::capture(c, text.trim()).await?;
    c.app.store.set(&ns(&c.chat_key()), &key, &content)?;
    c.say(format!("✅ Filter <code>{}</code> aktif di chat ini", esc(&key))).await
}

async fn list(c: &Ctx) -> Result<()> {
    let keys = c.app.store.keys(&ns(&c.chat_key()));
    if keys.is_empty() {
        return c.say("Belum ada filter di chat ini").await;
    }
    let l: Vec<_> = keys.iter().map(|k| format!("• <code>{}</code>", esc(k))).collect();
    c.say(format!("<b>Filter</b>\n{}", l.join("\n"))).await
}

async fn stop(c: &Ctx) -> Result<()> {
    let key = c.args.to_lowercase();
    if !c.app.store.remove(&ns(&c.chat_key()), &key)? {
        bail!("tidak ada filter {key} di chat ini");
    }
    c.say(format!("🗑 Filter <code>{}</code> dihapus", esc(&key))).await
}

#[cfg(test)]
mod tests {
    use super::matches;

    #[test]
    fn whole_words() {
        assert!(matches("Hai semua", "hai"));
        assert!(matches("oh, HAI!", "hai"));
        assert!(!matches("sahaina", "hai"));
        assert!(matches("sahaina hai", "hai"));
        assert!(matches("link grup dong", "link grup"));
        assert!(matches("c++?", "c++"));
        assert!(matches("😀😀", "😀"));
    }
}
