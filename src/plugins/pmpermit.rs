use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use grammers_client::peer::User;
use grammers_client::tl;
use grammers_session::types::{PeerId, PeerKind, PeerRef};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::{info, warn};

use super::{afk, content::Content};
use crate::app::{App, MARK};
use crate::ctx::{Ctx, Target, mention, peer_name, split_first};
use crate::plugin::{ActionFn, Answer, Command, Event, Flow, Plugin, Press, parse_command};
use crate::ui::{Button, Keyboard, Text, View, flatten, raw};
use crate::util::{Turns, esc, fill, lock};
use crate::{action, cmd};

/// Decisions about people: allowed or explicitly not.
const PEOPLE: &str = "pm_ok";
/// Message counters of strangers.
const WARNED: &str = "pm_warn";
const SETTINGS: &str = "pmpermit";

const DEFAULT_LIMIT: u32 = 5;
const DEFAULT_TEXT: &str = "👋 Halo {name}! PM ini disaring otomatis. Tunggu sampai saya balas, ya.\n\
     Pesan {count} dari {limit}.";
/// Official service chats: login codes and replies to channel comments arrive here.
const SERVICE: [i64; 4] = [777000, 42777, 333000, 1271266957];

#[derive(Default)]
pub struct PmPermit {
    /// Messages are handled in parallel; counting and warning one person must not be.
    turns: Turns<PeerId>,
    /// Just blocked: messages already under way need no further answer.
    blocked: Mutex<HashMap<PeerId, Instant>>,
}

#[derive(Serialize, Deserialize)]
struct Person {
    allowed: bool,
    name: String,
    why: String,
}

#[derive(Serialize, Deserialize, Default)]
struct Warned {
    count: u32,
    /// The notice currently shown in the chat.
    notice: Option<i32>,
    /// Last album seen: its parts arrive as separate messages but count once.
    album: Option<i64>,
}

fn flag(app: &App, key: &str, default: bool) -> bool {
    app.store.get(SETTINGS, key).unwrap_or(default)
}

fn limit(app: &App) -> u32 {
    app.store.get(SETTINGS, "limit").unwrap_or(DEFAULT_LIMIT)
}

fn person(app: &App, id: PeerId) -> Option<Person> {
    let v: Value = app.store.get(PEOPLE, &id.to_string())?;
    if v == Value::Bool(true) {
        // Written by version 0.1.
        return Some(Person { allowed: true, name: String::new(), why: "di-approve".into() });
    }
    serde_json::from_value(v).ok()
}

fn decide(app: &App, id: PeerId, allowed: bool, name: &str, why: &str) -> Result<()> {
    let p = Person { allowed, name: name.into(), why: why.into() };
    app.store.set(PEOPLE, &id.to_string(), &p)
}

/// Why someone may write, from what is known without asking Telegram. `None`: a stranger.
fn known_reason(app: &App, u: &User) -> Option<String> {
    // Checked first so that an explicit `.disapprove` also works on contacts.
    if let Some(p) = person(app, u.id()) {
        return p.allowed.then_some(p.why);
    }
    let service = u.id().bare_id().is_some_and(|id| SERVICE.contains(&id));
    if u.is_bot() || u.verified() || u.support() || service {
        return Some("bot atau akun resmi".into());
    }
    (u.contact() && flag(app, "kontak", true)).then(|| "ada di kontak".into())
}

/// Whether the owner wrote to this person before pmpermit first noticed them.
async fn has_history(app: &App, chat: PeerRef) -> Result<bool> {
    let mut it = app.client.search_messages(chat).sent_by_self().limit(20);
    while let Some(m) = it.next().await? {
        let m = flatten(m);
        let own_words = !m.text().contains(MARK)
            && parse_command(m.text(), app.config.prefix).is_none()
            && m.action().is_none();
        if own_words {
            return Ok(true);
        }
    }
    Ok(false)
}

fn notice(template: &str, name: &str, count: u32, limit: u32) -> String {
    let (count, limit) = (count.to_string(), limit.to_string());
    fill(template, &[("name", &esc(name)), ("count", &count), ("limit", &limit)])
}

async fn set_blocked(app: &App, peer: PeerRef, blocked: bool) -> Result<()> {
    let id = peer.into();
    if blocked {
        app.client.invoke(&tl::functions::contacts::Block { my_stories_from: false, id }).await?;
    } else {
        app.client.invoke(&tl::functions::contacts::Unblock { my_stories_from: false, id }).await?;
    }
    Ok(())
}

/// Forgets the counter and removes the notice from the chat.
async fn clear_warning(app: &App, chat: PeerRef) -> Result<()> {
    let key = chat.id.to_string();
    let old: Option<Warned> = app.store.get(WARNED, &key);
    app.store.remove(WARNED, &key)?;
    // The decision about the person stands, with or without the old notice.
    if let Some(id) = old.and_then(|w| w.notice)
        && let Err(e) = app.client.delete_messages(chat, &[id]).await
    {
        warn!("pmpermit: peringatan lama tidak terhapus: {e}");
    }
    Ok(())
}

impl PmPermit {
    async fn stranger(&self, ev: &Event<'_>, u: &User, chat: PeerRef) -> Result<()> {
        let app = ev.app;
        let key = u.id().to_string();
        let name = u.full_name();
        let mut w: Warned = app.store.get(WARNED, &key).unwrap_or_default();
        let away = afk::stranger(app, ev.msg, u).await?;

        let album = ev.msg.grouped_id();
        if album.is_some() && album == w.album {
            return Ok(());
        }
        w.album = album;
        w.count += 1;
        let limit = limit(app);
        info!("pmpermit: pesan {}/{limit} dari {name} ({key})", w.count);

        if let Some(old) = w.notice.take()
            && let Err(e) = app.client.delete_messages(chat, &[old]).await
        {
            warn!("pmpermit: peringatan lama tidak terhapus: {e}");
        }

        if w.count > limit {
            let block = flag(app, "blokir", true);
            if block {
                app.store.remove(WARNED, &key)?;
                lock(&self.blocked).insert(u.id(), Instant::now());
                // Blocking matters more than saying so.
                if let Err(e) =
                    app.send(chat, None, "🚫 Terlalu banyak pesan, kamu diblokir.", None).await
                {
                    warn!("pmpermit: {e:#}");
                }
                set_blocked(app, chat, true).await?;
                app.log(&format!(
                    "🚫 {} diblokir otomatis setelah {limit} pesan.\nBuka lagi: <code>{}unblock {}</code>",
                    mention(u.id(), &name),
                    app.config.prefix,
                    u.id().bare_id().unwrap_or_default()
                ))
                .await?;
            } else {
                app.store.set(WARNED, &key, &w)?;
            }
            return Ok(());
        }

        // Saved before sending, so that a failed send still counts.
        app.store.set(WARNED, &key, &w)?;
        let custom: Option<Content> = app.store.get(SETTINGS, "text");
        let template = custom.as_ref().map_or(DEFAULT_TEXT, |c| &c.html);
        let mut text = notice(template, &name, w.count, limit);
        // Links rather than buttons: this message is replaced later, so its ID is needed.
        let (html, keys) = Keyboard::extract(&text);
        text = View::html(html).keys(keys).as_text();
        if let Some(a) = away {
            text += &format!("\n\n{a}");
        }
        let media = match &custom {
            Some(c) => c.load_media(app).await.unwrap_or_else(|e| {
                warn!("pmpermit: lampiran dilewati: {e:#}");
                None
            }),
            None => None,
        };
        w.notice = Some(app.send(chat, None, &text, media.as_ref()).await?.id());
        app.store.set(WARNED, &key, &w)
    }
}

#[async_trait]
impl Plugin for PmPermit {
    fn name(&self) -> &'static str {
        "pmpermit"
    }
    fn commands(&self) -> Vec<Command> {
        vec![
            cmd!(
                Owner,
                ["pmpermit"],
                "[on|off] [limit 5] [kontak|riwayat|blokir on|off]",
                "Saring PM dari orang yang tidak dikenal. Tanpa tambahan apa pun, pengaturannya ditampilkan, dan di PM juga status orang itu",
                settings
            ),
            cmd!(
                Owner,
                ["setpm"],
                "<teks> | reset",
                "Ganti teks peringatan. Bisa juga diambil dari pesan yang dibalas. Isian yang tersedia: {name} {count} {limit}",
                set_text
            ),
            cmd!(Owner, ["approve", "a"], "[orang]", "Izinkan orang ini mengirim PM", approve),
            cmd!(
                Owner,
                ["disapprove", "da"],
                "[orang]",
                "Saring orang ini, walaupun dia ada di kontak atau pernah chat",
                disapprove
            ),
            cmd!(Owner, ["approved"], "", "Tampilkan daftar orang yang diizinkan", approved),
            cmd!(Owner, ["block"], "[orang]", "Blokir seseorang", block),
            cmd!(Owner, ["unblock"], "[orang]", "Buka blokir seseorang", unblock),
        ]
    }

    fn actions(&self) -> Vec<(&'static str, ActionFn)> {
        vec![action!("pm", press)]
    }

    async fn on_message(&self, ev: &Event<'_>) -> Result<Flow> {
        let (app, id) = (ev.app, ev.msg.peer_id());
        if id.kind() != PeerKind::User || id == app.me.id || !flag(app, "on", false) {
            return Ok(Flow::Continue);
        }
        if ev.mine {
            // Answering a stranger counts as approval. An empty text is a file or sticker, which
            // the bot may have sent, and a refused person stays refused until `.approve`.
            if !ev.msg.text().is_empty() && person(app, id).is_none() {
                let _turn = self.turns.wait(id).await;
                // A command may have decided while this one waited.
                if person(app, id).is_none() {
                    decide(app, id, true, "", "kamu pernah membalas")?;
                    clear_warning(app, app.chat_of(ev.msg).await?).await?;
                }
            }
            return Ok(Flow::Continue);
        }

        let Some(u) = app.sender(ev.msg).await? else {
            // Blocking someone by mistake is worse than letting a message through.
            warn!("pmpermit: data pengirim {id} tidak tersedia, pesan dibiarkan lewat");
            return Ok(Flow::Continue);
        };
        if known_reason(app, &u).is_some() {
            return Ok(Flow::Continue);
        }
        let _turn = self.turns.wait(id).await;
        // Another message may have changed this while waiting.
        if known_reason(app, &u).is_some() {
            return Ok(Flow::Continue);
        }
        {
            let mut b = lock(&self.blocked);
            b.retain(|_, t| t.elapsed() < Duration::from_secs(30));
            if b.contains_key(&id) {
                return Ok(Flow::Stop);
            }
        }
        let chat = app.chat_of(ev.msg).await?;
        let first = !app.store.has(WARNED, &id.to_string()) && person(app, id).is_none();
        if first && flag(app, "riwayat", true) && has_history(app, chat).await? {
            decide(app, id, true, &u.full_name(), "sudah pernah chat")?;
            return Ok(Flow::Continue);
        }
        // From here on this is a stranger, even if telling them so fails.
        if let Err(e) = self.stranger(ev, &u, chat).await {
            warn!("pmpermit: {e:#}");
        }
        Ok(Flow::Stop)
    }
}

async fn settings(c: &Ctx) -> Result<()> {
    let (key, value) = split_first(&c.args);
    let store = &c.app.store;
    match (key, value) {
        ("", _) => {}
        ("on" | "off", "") => store.set(SETTINGS, "on", &(key == "on"))?,
        ("kontak" | "riwayat" | "blokir", "on" | "off") => {
            store.set(SETTINGS, key, &(value == "on"))?
        }
        ("limit", v) => {
            let n: u32 = v.parse().ok().filter(|n| (1..=50).contains(n)).context("limit 1-50")?;
            store.set(SETTINGS, "limit", &n)?;
        }
        _ => bail!("pengaturan itu tidak ada. Lihat `.help pmpermit`"),
    }
    let mut status = None;
    let id = c.msg.peer_id();
    if id.kind() == PeerKind::User && id != c.app.me.id {
        let peer = c.app.client.resolve_peer(c.chat().await?).await?;
        if let grammers_client::peer::Peer::User(u) = &peer {
            let what = match known_reason(&c.app, u) {
                Some(why) => format!("lolos ({why})"),
                None => {
                    let w: Warned = store.get(WARNED, &id.to_string()).unwrap_or_default();
                    format!("disaring, {} pesan", w.count)
                }
            };
            status = Some((peer_name(&peer), what));
        }
    }
    c.show(panel(&c.app, status)).await
}

const SWITCHES: [(&str, bool, &str, &str); 4] = [
    ("on", false, "Aktif", "PM permit aktif"),
    ("blokir", true, "Blokir", "Blokir setelah batas"),
    ("kontak", true, "Kontak", "Kontak langsung lolos"),
    ("riwayat", true, "Pernah chat", "Yang pernah chat langsung lolos"),
];

/// `status`: the person in whose chat the panel was opened, and what applies to them.
fn panel(app: &App, status: Option<(String, String)>) -> View {
    let mut text = Text::new().title("🛡 PM permit");
    for (key, default, _, long) in SWITCHES {
        text = text.switch(long, flag(app, key, default));
    }
    text = text.field("Batas pesan", limit(app).to_string());
    if let Some((name, what)) = status {
        text = text.blank().field(&name, what);
    }
    let keys = Keyboard::new()
        .grid(
            2,
            SWITCHES.map(|(key, d, short, _)| Button::toggle(short, flag(app, key, d), "pm", key)),
        )
        .row([
            Button::call("➖", "pm", "limit -1"),
            Button::call(format!("Batas {}", limit(app)), "pm", "limit 0"),
            Button::call("➕", "pm", "limit 1"),
        ])
        .close();
    View::new(text).keys(keys)
}

async fn press(p: &Press) -> Result<Answer> {
    let store = &p.app.store;
    match split_first(&p.arg) {
        ("limit", step) => {
            let n = limit(&p.app).saturating_add_signed(step.parse()?).clamp(1, 50);
            store.set(SETTINGS, "limit", &n)?;
        }
        (key, _) => match SWITCHES.iter().find(|x| x.0 == key) {
            Some((key, d, ..)) => store.set(SETTINGS, key, &!flag(&p.app, key, *d))?,
            None => bail!("tombol tidak dikenal"),
        },
    }
    Ok(Answer::View(panel(&p.app, None)))
}

async fn set_text(c: &Ctx) -> Result<()> {
    if c.args == "reset" {
        c.app.store.remove(SETTINGS, "text")?;
        return c.say("✅ Teks peringatan kembali ke bawaan").await;
    }
    let content = Content::capture(c, &c.args).await?;
    c.app.store.set(SETTINGS, "text", &content)?;
    let sample = notice(&content.html, "Budi", 1, limit(&c.app));
    c.say(format!("✅ Teks peringatan diganti. Contoh:\n\n{sample}")).await
}

/// In a private chat without a reply or argument, the target is the other person.
async fn who(c: &Ctx) -> Result<Target> {
    let id = c.msg.peer_id();
    if c.args.is_empty() && id.kind() == PeerKind::User && id != c.app.me.id {
        let peer = c.chat().await?;
        let name = peer_name(&c.app.client.resolve_peer(peer).await?);
        return Ok(Target { peer, name, rest: String::new() });
    }
    c.other_target().await
}

async fn approve(c: &Ctx) -> Result<()> {
    let t = who(c).await?;
    decide(&c.app, t.peer.id, true, &t.name, "di-approve")?;
    clear_warning(&c.app, t.peer).await?;
    c.say(format!("✅ {} boleh mengirim PM", t.link())).await
}

async fn disapprove(c: &Ctx) -> Result<()> {
    let t = who(c).await?;
    decide(&c.app, t.peer.id, false, &t.name, "ditolak")?;
    clear_warning(&c.app, t.peer).await?;
    c.say(format!("☑️ PM dari {} sekarang disaring", t.link())).await
}

async fn approved(c: &Ctx) -> Result<()> {
    let mut lines = vec![];
    for key in c.app.store.keys(PEOPLE) {
        let id = key.parse().ok().and_then(PeerId::from_bot_api_dialog_id);
        if let Some(id) = id
            && let Some(p) = person(&c.app, id).filter(|p| p.allowed)
        {
            let name = if p.name.is_empty() { &key } else { &p.name };
            lines.push(raw(format!("{} ({})", mention(id, name), esc(&p.why))));
        }
    }
    if lines.is_empty() {
        return c.say("Belum ada yang diizinkan secara khusus").await;
    }
    c.show(Text::new().title("Boleh PM").items(lines)).await
}

async fn block(c: &Ctx) -> Result<()> {
    let t = who(c).await?;
    set_blocked(&c.app, t.peer, true).await?;
    c.app.store.remove(PEOPLE, &t.peer.id.to_string())?;
    c.say(format!("🚫 {} diblokir", t.link())).await
}

async fn unblock(c: &Ctx) -> Result<()> {
    let t = who(c).await?;
    set_blocked(&c.app, t.peer, false).await?;
    c.say(format!("✅ Blokir {} dibuka", t.link())).await
}

#[cfg(test)]
mod tests {
    use super::notice;

    #[test]
    fn template() {
        assert_eq!(notice("{name} {count}/{limit}", "<b>", 2, 5), "&lt;b&gt; 2/5");
        assert_eq!(notice("{name} {limit}", "{limit}", 2, 5), "{limit} 5");
    }
}
