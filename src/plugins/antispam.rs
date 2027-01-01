//! Keeps out accounts that public databases know as spammers.
//!
//! LoLs (lols.bot) answers without registration. CAS (cas.chat) needs a key since October 2026.
//! When neither answers, people are let in: an outage must not close a group.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use grammers_client::message::Message;
use grammers_client::peer::Peer;
use grammers_session::types::{PeerId, PeerKind, PeerRef};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Semaphore;
use tracing::{info, warn};

use super::admin::need_group;
use super::captcha::{Member, member};
use super::globals;
use super::greetings::joined;
use crate::app::App;
use crate::cmd;
use crate::ctx::{Ctx, mention, peer_name, split_first};
use crate::groups::Punish;
use crate::plugin::{Command, Event, Flow, Plugin};
use crate::ui::Text;
use crate::util::{PerMinute, Rate, esc, lock};

/// Settings, by group.
const NS: &str = "antispam";
/// People whom the owner trusts although they are listed.
const TRUSTED: &str = "antispam:trusted";
const LOLS: &str = "https://api.lols.bot/account";
const CAS: &str = "https://api.cas.chat/check";

const PATIENCE: Duration = Duration::from_secs(4);
/// How long answers are believed. Fresh spam accounts are reported within hours.
const LISTED: Duration = Duration::from_secs(24 * 3600);
const CLEAN: Duration = Duration::from_secs(6 * 3600);
const UNKNOWN: Duration = Duration::from_secs(120);
/// Notes per minute in the log chat, which a raid would fill otherwise.
const NOTES: usize = 10;

#[derive(Serialize, Deserialize, Clone)]
struct Rule {
    action: Punish,
    /// Whoever was there before is left alone, and not looked up either.
    since: i64,
}

/// What the databases say.
#[derive(Clone, Debug, PartialEq)]
enum Verdict {
    /// By these.
    Listed(String),
    Clean,
    Unknown,
}

pub struct AntiSpam {
    verdicts: Mutex<HashMap<PeerId, (Verdict, Instant)>>,
    /// Members who need no look for now.
    settled: Mutex<HashMap<(PeerId, PeerId), Instant>>,
    notes: PerMinute<PeerId>,
}

impl Default for AntiSpam {
    fn default() -> Self {
        Self { verdicts: Mutex::default(), settled: Mutex::default(), notes: PerMinute::new(NOTES) }
    }
}

/// `Some` with the number of reports, if it gives one, for a listed account.
fn read_lols(v: &Value, id: i64) -> Result<Option<String>> {
    let listed = v["banned"].as_bool().filter(|_| v["ok"] == true && v["user_id"] == id);
    let listed = listed.context("jawabannya tidak dikenali")?;
    Ok((listed || v["scammer"] == true).then(|| reports("LoLs", &v["offenses"])))
}

fn read_cas(v: &Value) -> Result<Option<String>> {
    match v["ok"].as_bool() {
        Some(true) => Ok(Some(reports("CAS", &v["result"]["offenses"]))),
        Some(false) if v["error_code"].is_null() || v["error_code"] == 404 => Ok(None),
        _ => bail!("{}", v["description"].as_str().unwrap_or("jawabannya tidak dikenali")),
    }
}

fn reports(name: &str, n: &Value) -> String {
    match n.as_u64().filter(|n| *n > 0) {
        Some(n) => format!("{name} ({n} laporan)"),
        None => name.into(),
    }
}

type Answer = Result<Option<String>>;

async fn patient<T>(ask: impl Future<Output = Result<T>>) -> Result<T> {
    tokio::time::timeout(PATIENCE, ask).await.context("tidak menjawab")?
}

/// Asks both at once. The second answer is missing without a key for CAS.
async fn ask(app: &App, id: i64) -> (Answer, Option<Answer>) {
    // A raid should not turn into hundreds of requests at the same time.
    static TURNS: Semaphore = Semaphore::const_new(4);
    let _turn = TURNS.acquire().await;
    let text = id.to_string();
    let lols = patient(async {
        read_lols(&app.web.json(LOLS, &[("id", &text), ("quick", "1")]).await?, id)
    });
    let cas = async {
        let key = app.config.cas_key.as_deref()?;
        Some(
            patient(async {
                read_cas(&app.web.json_with_key(CAS, &[("user_id", &text)], key).await?)
            })
            .await,
        )
    };
    tokio::join!(lols, cas)
}

fn verdict(lols: &Answer, cas: &Option<Answer>) -> Verdict {
    let all = || std::iter::once(lols).chain(cas.as_ref());
    let listed: Vec<_> = all().filter_map(|a| a.as_ref().ok()?.clone()).collect();
    if !listed.is_empty() {
        Verdict::Listed(listed.join(", "))
    } else if all().any(|a| a.is_ok()) {
        Verdict::Clean
    } else {
        Verdict::Unknown
    }
}

impl AntiSpam {
    async fn look_up(&self, app: &App, user: PeerId) -> Verdict {
        if let Some((v, until)) = lock(&self.verdicts).get(&user)
            && Instant::now() < *until
        {
            return v.clone();
        }
        let Some(id) = user.bare_id() else { return Verdict::Unknown };
        let (lols, cas) = ask(app, id).await;
        for e in [Some(&lols), cas.as_ref()].into_iter().flatten().filter_map(|a| a.as_ref().err())
        {
            warn!("antispam: {e:#}");
        }
        let v = verdict(&lols, &cas);
        let ttl = match v {
            Verdict::Listed(_) => LISTED,
            Verdict::Clean => CLEAN,
            Verdict::Unknown => UNKNOWN,
        };
        let mut known = lock(&self.verdicts);
        if known.len() > 5000 {
            known.retain(|_, (_, until)| Instant::now() < *until);
        }
        known.insert(user, (v.clone(), Instant::now() + ttl));
        v
    }

    fn settle(&self, chat: PeerId, user: PeerId, time: Duration) {
        let mut all = lock(&self.settled);
        if all.len() > 5000 {
            all.retain(|_, until| Instant::now() < *until);
        }
        all.insert((chat, user), Instant::now() + time);
    }

    fn is_settled(&self, chat: PeerId, user: PeerId) -> bool {
        lock(&self.settled).get(&(chat, user)).is_some_and(|until| Instant::now() < *until)
    }

    /// Returns whether this person was a spammer, and has been dealt with.
    async fn check(
        &self,
        app: &Arc<App>,
        m: &Message,
        chat: PeerRef,
        user: PeerId,
        rule: &Rule,
        announced: bool,
    ) -> Result<bool> {
        if app.store.has(TRUSTED, &user.to_string()) || app.is_immune(chat, user).await? {
            self.settle(chat.id, user, CLEAN);
            return Ok(false);
        }
        // Loads the details needed to act on them.
        app.author(m).await?;
        let peer = match app.known_peer(user).await {
            Ok(p) => p,
            Err(_) => {
                app.refetch(m).await?;
                app.known_peer(user).await?
            }
        };
        if !announced {
            let new = match member(app, chat, peer).await? {
                Member::Since(t) => t >= rule.since,
                // Restricted by something else, such as the captcha: still new to us.
                Member::Restricted => true,
                Member::Admin => false,
                // Comments of people who are not in the group: spam comes this way, too.
                Member::Gone => true,
            };
            if !new {
                self.settle(chat.id, user, CLEAN);
                return Ok(false);
            }
        }
        let by = match self.look_up(app, user).await {
            Verdict::Listed(by) => by,
            v => {
                let time = if v == Verdict::Clean { CLEAN } else { UNKNOWN };
                self.settle(chat.id, user, time);
                return Ok(false);
            }
        };
        globals::one(app, chat, peer, rule.action).await?;
        info!("antispam: {user} {} di {}, {by}", rule.action.label(), chat.id);
        if self.notes.hit(chat.id) == Rate::Fine {
            let name = match app.client.resolve_peer(peer).await {
                Ok(p @ Peer::User(_)) => peer_name(&p),
                _ => user.to_string(),
            };
            let group = m.peer().map(peer_name).unwrap_or_default();
            app.log(&format!(
                "🛡 {} ({}) di <b>{}</b>: {}\nTerdaftar sebagai spammer di {by}. Kalau keliru: \
                 <code>{}antispam izinkan {user}</code> di grup itu.",
                mention(user, &name),
                user,
                esc(&group),
                rule.action.label(),
                app.config.prefix,
            ))
            .await?;
        }
        Ok(true)
    }
}

#[async_trait]
impl Plugin for AntiSpam {
    fn name(&self) -> &'static str {
        "antispam"
    }
    fn commands(&self) -> Vec<Command> {
        vec![cmd!(
            Owner,
            ["antispam"],
            "[on [aksi] | off | cek <orang> | izinkan <orang> | batal <orang>]",
            "Tolak anggota baru yang terdaftar sebagai spammer di LoLs atau CAS. Aksinya \
             ban (bawaan), kick, atau mute. Pakai cek untuk memeriksa satu orang, dan izinkan \
             untuk orang yang salah terdaftar",
            antispam
        )]
    }

    async fn on_message(&self, ev: &Event<'_>) -> Result<Flow> {
        let (app, m) = (ev.app, ev.msg);
        let group = m.peer_id();
        if group.kind() == PeerKind::User {
            return Ok(Flow::Continue);
        }
        let Some(rule) = app.store.get::<Rule>(NS, &group.to_string()) else {
            return Ok(Flow::Continue);
        };
        let new = joined(m);
        let announced = !new.is_empty();
        // Large groups do not announce who joins, so a message counts too. Basic groups always
        // announce it, and do not tell since when someone is there.
        let writes = || {
            let id = m.sender_id().filter(|id| id.kind() == PeerKind::User);
            id.filter(|_| !ev.mine && m.action().is_none() && group.kind() == PeerKind::Channel)
        };
        let people = if announced { new } else { writes().into_iter().collect() };
        // Joining again is a new look; the databases are not asked again for it.
        let people: Vec<_> = people
            .into_iter()
            .filter(|id| *id != app.me.id && (announced || !self.is_settled(group, *id)))
            .collect();
        if people.is_empty() {
            return Ok(Flow::Continue);
        }
        let chat = app.chat_of(m).await?;
        // Whom an admin adds is their choice.
        if announced
            && let Some(by) = m.sender_id()
            && !people.contains(&by)
            && app.is_immune(chat, by).await?
        {
            for id in people {
                self.settle(group, id, CLEAN);
            }
            return Ok(Flow::Continue);
        }
        let (all, mut caught) = (people.len(), 0);
        for id in people {
            match self.check(app, m, chat, id, &rule, announced).await {
                Ok(true) => caught += 1,
                Ok(false) => {}
                // One failure must not spare the others who came along.
                Err(e) => warn!("antispam: {id} di {group}: {e:#}"),
            }
        }
        if caught == 0 || caught < all {
            return Ok(Flow::Continue);
        }
        m.delete().await?;
        Ok(Flow::Stop)
    }
}

async fn antispam(c: &Ctx) -> Result<()> {
    let (what, rest) = split_first(&c.args);
    match what {
        "cek" => return look(c, rest).await,
        "izinkan" | "batal" => return trust(c, rest, what == "izinkan").await,
        _ => need_group(c)?,
    }
    let key = c.chat_key();
    match what {
        "" => {}
        "off" => drop(c.app.store.remove(NS, &key)?),
        "on" | "ban" | "kick" | "mute" => {
            let action = match if what == "on" { rest } else { c.args.as_str() } {
                "" => Punish::Ban,
                a => Punish::parse(a)?,
            };
            if matches!(action, Punish::Delete | Punish::Warn) {
                bail!("aksinya ban, kick, atau mute. Contoh: `.antispam on kick`");
            }
            // The list is cached for an hour, and the owner may just have become admin.
            c.app.cache.forget_groups().await;
            if !c.app.managed_groups().await?.iter().any(|(g, _)| g.id == c.msg.peer_id()) {
                bail!("kamu harus menjadi admin dengan hak ban di grup ini");
            }
            let old = c.app.store.get::<Rule>(NS, &key);
            let since = old.map_or_else(|| c.app.now().timestamp().as_second(), |r| r.since);
            c.app.store.set(NS, &key, &Rule { action, since })?;
        }
        _ => bail!("pilihannya `.antispam on`, `.antispam off`, atau `.antispam cek @user`"),
    }
    let rule = c.app.store.get::<Rule>(NS, &key);
    let cas = if c.app.config.cas_key.is_some() { "aktif" } else { "perlu cas_key di config.toml" };
    let text = Text::new()
        .title("🛡 Antispam")
        .switch("Aktif di grup ini", rule.is_some())
        .field_opt("Aksi", rule.map(|r| r.action.label()))
        .field("LoLs", "aktif")
        .field("CAS", cas)
        .hint("Hanya anggota baru yang diperiksa. ID mereka dikirim ke layanan di atas.");
    c.show(text).await
}

/// Like `Ctx::target`, for the part after the word.
async fn who(c: &Ctx, rest: &str) -> Result<(PeerRef, String)> {
    let mut named = Ctx::new(c.app.clone(), c.msg.clone(), c.mine, rest.into());
    named.args = rest.into();
    let t = named.other_target().await?;
    if t.peer.id.kind() != PeerKind::User {
        bail!("itu bukan akun orang");
    }
    Ok((t.peer, t.name))
}

async fn look(c: &Ctx, rest: &str) -> Result<()> {
    let (peer, name) = who(c, rest).await?;
    let id = peer.id.bare_id().context("ID itu tidak dikenali")?;
    c.progress("🛡 Memeriksa…").await;
    let (lols, cas) = ask(&c.app, id).await;
    let say = |a: &Answer| match a {
        Ok(Some(by)) => format!("🚫 terdaftar, {by}"),
        Ok(None) => "✅ bersih".into(),
        Err(e) => format!("⚠️ {e:#}"),
    };
    let mut out = format!("🛡 {} (<code>{id}</code>)", mention(peer.id, &name));
    out += &format!("\nLoLs: {}", esc(&say(&lols)));
    let cas = cas.as_ref().map_or("perlu cas_key di config.toml".into(), say);
    out += &format!("\nCAS: {}", esc(&cas));
    if c.app.store.has(TRUSTED, &peer.id.to_string()) {
        out += "\nKamu sudah mengizinkan orang ini.";
    }
    c.say(out).await
}

async fn trust(c: &Ctx, rest: &str, yes: bool) -> Result<()> {
    let (peer, name) = who(c, rest).await?;
    let (key, link) = (peer.id.to_string(), mention(peer.id, &name));
    if !yes {
        c.app.store.remove(TRUSTED, &key)?;
        return c.say(format!("✅ {link} diperiksa lagi seperti yang lain")).await;
    }
    c.app.store.set(TRUSTED, &key, &name)?;
    let mut out = format!("✅ {link} tidak lagi ditolak antispam");
    // Lifts what was done here.
    if c.msg.peer_id().kind() == PeerKind::Channel && c.app.store.has(NS, &c.chat_key()) {
        c.app.client.set_banned_rights(c.chat().await?, peer).await?;
        out += ". Ban di grup ini dicabut, jadi dia bisa gabung lagi";
    }
    c.say(out).await
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn answers() {
        let lols = |v| read_lols(&v, 5).map_err(|e| e.to_string());
        assert_eq!(lols(json!({"ok": true, "user_id": 5, "banned": false})), Ok(None));
        assert_eq!(
            lols(json!({"ok": true, "user_id": 5, "banned": true, "offenses": 3})),
            Ok(Some("LoLs (3 laporan)".into()))
        );
        // About someone else, or nothing at all: no reason to act, and none to trust.
        for bad in [
            json!({"ok": true, "user_id": 6, "banned": true}),
            json!({"ok": true, "user_id": 5}),
            json!({}),
        ] {
            assert!(lols(bad).is_err());
        }
        let cas = |v| read_cas(&v).map_err(|e| e.to_string());
        assert_eq!(
            cas(json!({"ok": true, "result": {"offenses": 1}})),
            Ok(Some("CAS (1 laporan)".into()))
        );
        assert_eq!(cas(json!({"ok": false, "description": "Record not found."})), Ok(None));
        assert_eq!(
            cas(json!({"ok": false, "error_code": 401, "description": "API key required"})),
            Err("API key required".into())
        );
    }

    #[test]
    fn outages_let_people_in() {
        let (down, clean) = (|| Err(anyhow::anyhow!("x")), || Ok(None));
        assert_eq!(verdict(&down(), &None), Verdict::Unknown);
        assert_eq!(verdict(&down(), &Some(down())), Verdict::Unknown);
        assert_eq!(verdict(&clean(), &Some(down())), Verdict::Clean);
        assert_eq!(verdict(&down(), &Some(Ok(Some("CAS".into())))), Verdict::Listed("CAS".into()));
    }
}
