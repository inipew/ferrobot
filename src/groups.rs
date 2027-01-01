//! What the bot knows about groups: who their admins are, where the owner can ban, and how to
//! deal with a member. Lookups are cached, since every group message may need them.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use grammers_client::message::Message;
use grammers_client::peer::{Peer, Role};
use grammers_client::tl;
use grammers_session::Session;
use grammers_session::types::{PeerId, PeerKind, PeerRef};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex as AsyncMutex;

use crate::app::App;
use crate::dispatch::SUDO;
use crate::util::{fmt_duration, lock, parse_duration};

const ADMINS_TTL: Duration = Duration::from_secs(600);
/// Otherwise every message of a group would ask again.
const FAILED_TTL: Duration = Duration::from_secs(30);
const GROUPS_TTL: Duration = Duration::from_secs(3600);
const MEMBER_TTL: Duration = Duration::from_secs(3600);
/// Short: someone who just joined should not have to wait.
const STRANGER_TTL: Duration = Duration::from_secs(5);

/// A shared value and when it was fetched.
type Timed<T> = (Arc<T>, Instant);
/// References and titles.
type Groups = Vec<(PeerRef, String)>;
/// `None` after a failure, which is remembered for a moment as well.
type Admins = Arc<AsyncMutex<Option<(Option<Arc<HashSet<PeerId>>>, Instant)>>>;

#[derive(Default)]
pub struct Cache {
    // Async locks, held during the request: when many messages arrive at once, as in a flood,
    // the first one asks Telegram and the others wait for its answer. One lock per group, so that
    // a slow answer about one does not hold up all.
    admins: Mutex<HashMap<PeerId, Admins>>,
    groups: AsyncMutex<Option<Timed<Groups>>>,
    members: Mutex<HashMap<(PeerId, PeerId), (bool, Instant)>>,
}

impl Cache {
    /// After a change of admins.
    pub fn forget_admins(&self, chat: PeerId) {
        lock(&self.admins).remove(&chat);
    }

    pub async fn forget_groups(&self) {
        *self.groups.lock().await = None;
    }
}

impl App {
    async fn admins(&self, chat: PeerRef) -> Result<Arc<HashSet<PeerId>>> {
        let slot = lock(&self.cache.admins).entry(chat.id).or_default().clone();
        let mut cached = slot.lock().await;
        match cached.as_ref() {
            Some((Some(set), at)) if at.elapsed() < ADMINS_TTL => return Ok(set.clone()),
            Some((None, at)) if at.elapsed() < FAILED_TTL => {
                bail!("daftar admin tidak bisa dibaca")
            }
            _ => {}
        }
        let found = self.fetch_admins(chat).await.map(Arc::new);
        *cached = Some((found.as_ref().ok().cloned(), Instant::now()));
        found
    }

    async fn fetch_admins(&self, chat: PeerRef) -> Result<HashSet<PeerId>> {
        let mut set = HashSet::new();
        let mut it = self
            .client
            .iter_participants(chat)
            .filter(tl::enums::ChannelParticipantsFilter::ChannelParticipantsAdmins);
        while let Some(p) = it.next().await? {
            // Basic groups ignore the filter.
            if matches!(p.role, Role::Creator(_) | Role::Admin(_)) {
                set.insert(p.user.id());
            }
        }
        Ok(set)
    }

    /// Whether automatic measures must leave this member alone: the owner, sudo users, admins.
    pub async fn is_immune(&self, chat: PeerRef, user: PeerId) -> Result<bool> {
        Ok(user == self.me.id
            || user == PeerId::self_user()
            || self.store.has(SUDO, &user.to_string())
            || self.admins(chat).await?.contains(&user))
    }

    /// Groups in which the owner may ban.
    pub async fn managed_groups(&self) -> Result<Arc<Groups>> {
        let mut cached = self.cache.groups.lock().await;
        if let Some((list, at)) = cached.as_ref()
            && at.elapsed() < GROUPS_TTL
        {
            return Ok(list.clone());
        }
        let mut list = vec![];
        let mut it = self.client.iter_dialogs();
        while let Some(d) = it.next().await? {
            let Peer::Group(g) = d.peer() else { continue };
            let (creator, rights) = match &g.raw {
                tl::enums::Chat::Chat(x) if !x.left && !x.deactivated => {
                    (x.creator, &x.admin_rights)
                }
                tl::enums::Chat::Channel(x) if !x.left => (x.creator, &x.admin_rights),
                _ => continue,
            };
            let can = matches!(rights, Some(tl::enums::ChatAdminRights::Rights(r)) if r.ban_users);
            if creator || can {
                list.push((d.peer_ref(), g.title().unwrap_or("?").to_string()));
            }
        }
        let list = Arc::new(list);
        *cached = Some((list.clone(), Instant::now()));
        Ok(list)
    }

    pub async fn is_member(&self, chat: PeerRef, user: PeerRef) -> Result<bool> {
        let key = (chat.id, user.id);
        if let Some((yes, at)) = lock(&self.cache.members).get(&key)
            && at.elapsed() < if *yes { MEMBER_TTL } else { STRANGER_TTL }
        {
            return Ok(*yes);
        }
        let yes = match self.client.get_permissions(chat, user).await {
            Ok(p) => !p.has_left() && !p.is_banned(),
            Err(e) if e.is("USER_NOT_PARTICIPANT") => false,
            Err(e) => return Err(e.into()),
        };
        let mut members = lock(&self.cache.members);
        if members.len() > 5000 {
            members.retain(|_, (yes, at)| *yes && at.elapsed() < MEMBER_TTL);
        }
        members.insert(key, (yes, Instant::now()));
        Ok(yes)
    }

    /// A usable reference to the author of a message. Updates often describe people only
    /// partially, which is not enough to act on them; the full message has the rest.
    pub async fn author(&self, m: &Message) -> Result<Option<PeerRef>> {
        let Some(id) = m.sender_id().filter(|id| id.kind() == PeerKind::User) else {
            return Ok(None);
        };
        if let Some(r) = self.session.peer_ref(id).await? {
            return Ok(Some(r));
        }
        self.refetch(m).await?;
        Ok(self.session.peer_ref(id).await?)
    }
}

/// What happens to someone who breaks a rule.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Punish {
    /// Only their message goes.
    Delete,
    Warn,
    /// For some seconds, or until someone lifts it.
    Mute(Option<u64>),
    Kick,
    Ban,
}

impl Punish {
    /// `hapus`, `warn`, `mute`, `mute 1h`, `kick`, `ban`
    pub fn parse(s: &str) -> Result<Self> {
        let (name, rest) = crate::ctx::split_first(s);
        Ok(match (name, rest) {
            ("hapus", "") => Self::Delete,
            ("warn", "") => Self::Warn,
            ("kick", "") => Self::Kick,
            ("ban", "") => Self::Ban,
            ("mute", "") => Self::Mute(None),
            ("mute", d) => match parse_duration(d).map(|d| d.as_secs()) {
                // Outside of this range Telegram makes it permanent.
                Some(n) if (30..=366 * 86400).contains(&n) => Self::Mute(Some(n)),
                _ => bail!("durasi mute harus antara 30s dan 366d"),
            },
            _ => bail!("aksi: hapus, warn, mute, mute 1h, kick, ban"),
        })
    }

    pub fn label(self) -> String {
        match self {
            Self::Delete => "hapus".into(),
            Self::Warn => "warn".into(),
            Self::Kick => "kick".into(),
            Self::Ban => "ban".into(),
            Self::Mute(None) => "mute".into(),
            Self::Mute(Some(s)) => format!("mute {}", fmt_duration(Duration::from_secs(s))),
        }
    }

    /// Carries it out, except for `Delete` and `Warn`, which concern messages and the warn list.
    /// Returns what was done, as in "Budi *di-mute*".
    pub async fn apply(self, app: &App, chat: PeerRef, user: PeerRef) -> Result<String> {
        let client = &app.client;
        Ok(match self {
            Self::Delete | Self::Warn => "ditegur".into(),
            Self::Kick => {
                client.kick_participant(chat, user).await?;
                "dikeluarkan".into()
            }
            Self::Ban => {
                client.set_banned_rights(chat, user).view_messages(false).await?;
                "dibanned".into()
            }
            Self::Mute(secs) => {
                let mut req = client.set_banned_rights(chat, user).send_messages(false);
                if let Some(s) = secs {
                    req = req.duration(Duration::from_secs(s));
                }
                req.await?;
                match secs {
                    Some(s) => format!("di-mute {}", fmt_duration(Duration::from_secs(s))),
                    None => "di-mute".into(),
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn punishments() {
        assert_eq!(Punish::parse("mute 1h").unwrap(), Punish::Mute(Some(3600)));
        assert_eq!(Punish::parse("ban").unwrap().label(), "ban");
        assert_eq!(Punish::Mute(Some(3600)).label(), "mute 1h");
        for bad in ["", "mute 5s", "ban 1h", "x"] {
            assert!(Punish::parse(bad).is_err(), "{bad}");
        }
    }
}
