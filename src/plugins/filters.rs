use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use async_trait::async_trait;

use super::content::Content;
use crate::cmd;
use crate::ctx::Ctx;
use crate::plugin::{Command, Event, Flow, Plugin};
use crate::ui::{Text, code};
use crate::util::{esc, lock};

/// Marker in an answer that removes the message it answers.
const DELETE: &str = "{hapus}";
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
///
/// `=hai` only matches a message that is exactly that. Both have to be in lowercase already:
/// one text is compared with many triggers.
pub fn matches(text: &str, trigger: &str) -> bool {
    if let Some(exact) = trigger.strip_prefix('=').filter(|t| !t.is_empty()) {
        return text.trim() == exact;
    }
    let word = |c: char| c.is_alphanumeric() || c == '_';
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
            cmd!(
                Owner,
                ["filter"],
                "<kata, kata> | <jawaban>",
                "Jawab otomatis di chat ini; jawaban bisa dari reply. =kata berarti pesan harus persis sama. {hapus} di jawaban menghapus pesannya. Isian, tombol dan variasi sama seperti di save",
                add
            ),
            cmd!(Owner, ["filters"], "", "Daftar filter chat ini", list),
            cmd!(Owner, ["stop"], "<kata>", "Hapus filter", stop),
            cmd!(Owner, ["stopall"], "", "Hapus semua filter di chat ini", stop_all),
        ]
    }

    async fn on_message(&self, ev: &Event<'_>) -> Result<Flow> {
        if ev.mine || ev.msg.text().is_empty() {
            return Ok(Flow::Continue);
        }
        let ns = ns(&ev.msg.peer_id().to_string());
        if ev.app.store.is_empty(&ns) {
            return Ok(Flow::Continue);
        }
        let text = ev.app.whole(ev.msg).await.text().to_lowercase();
        let Some(key) = ev.app.store.find(&ns, |k| matches(&text, k)) else {
            return Ok(Flow::Continue);
        };
        // Only asked once a trigger matched: it may need a request to Telegram.
        if ev.app.sender(ev.msg).await?.is_some_and(|u| u.is_bot()) {
            return Ok(Flow::Continue);
        }
        let Some(mut content) = ev.app.store.get::<Content>(&ns, &key) else {
            return Ok(Flow::Continue);
        };
        // Before the cooldown: every matching message has to go, not just the first.
        if content.html.contains(DELETE) {
            content.html = content.html.replace(DELETE, "").trim().to_string();
            ev.msg.delete().await?;
            if content.html.is_empty() && content.media.is_none() {
                return Ok(Flow::Stop);
            }
        }
        {
            let mut last = lock(&self.last);
            last.retain(|_, t| t.elapsed() < COOLDOWN);
            if last.insert(format!("{ns}/{key}"), Instant::now()).is_some() {
                return Ok(Flow::Continue);
            }
        }
        content.send(ev.app, ev.app.chat_of(ev.msg).await?, Some(ev.msg.id()), ev.msg).await?;
        Ok(Flow::Continue)
    }
}

async fn add(c: &Ctx) -> Result<()> {
    let (key, text) = c.args.split_once('|').unwrap_or((&c.args, ""));
    let keys: Vec<_> =
        key.split(',').map(|k| k.trim().to_lowercase()).filter(|k| !k.is_empty()).collect();
    if keys.is_empty() {
        bail!("kata pemicunya belum ditulis. Contoh: `.filter halo | Hai {{name}}`");
    }
    let content = Content::capture(c, text.trim()).await?;
    for key in &keys {
        c.app.store.set(&ns(&c.chat_key()), key, &content)?;
    }
    let shown: Vec<_> = keys.iter().map(|k| format!("<code>{}</code>", esc(k))).collect();
    c.say(format!("✅ Filter aktif di chat ini: {}", shown.join(", "))).await
}

async fn stop_all(c: &Ctx) -> Result<()> {
    let n = c.app.store.clear(&ns(&c.chat_key()))?;
    c.say(format!("🗑 {n} filter dihapus")).await
}

async fn list(c: &Ctx) -> Result<()> {
    let keys = c.app.store.keys(&ns(&c.chat_key()));
    if keys.is_empty() {
        return c.say("Belum ada filter di chat ini").await;
    }
    c.show(Text::new().title("Filter").items(keys.iter().map(code))).await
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
    fn matches(text: &str, trigger: &str) -> bool {
        super::matches(&text.to_lowercase(), trigger)
    }

    #[test]
    fn whole_words() {
        assert!(matches("Hai semua", "hai"));
        assert!(matches("oh, HAI!", "hai"));
        assert!(!matches("sahaina", "hai"));
        assert!(matches("sahaina hai", "hai"));
        assert!(matches("link grup dong", "link grup"));
        assert!(matches("c++?", "c++"));
        assert!(matches("😀😀", "😀"));
        assert!(matches(" Hai ", "=hai"));
        assert!(!matches("hai semua", "=hai"));
    }
}
