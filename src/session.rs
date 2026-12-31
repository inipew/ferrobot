//! Pure-Rust session storage: everything lives in memory and is flushed to one JSON file.
//!
//! grammers ships an SQLite storage, but that pulls in a C library. A userbot has a single
//! process and little state, so a file is enough and keeps cross-compiling (Android!) trivial.

use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::Context;
use grammers_session::types::{
    ChannelState, DcOption, PeerId, PeerInfo, UpdateState, UpdatesState,
};
use grammers_session::{BoxFuture, Session, SessionData};
use serde::{Deserialize, Serialize};

use crate::util::{lock, write_private};

/// How often mere progress in the stream of updates is written.
const LAZY: Duration = Duration::from_secs(300);

#[derive(Serialize, Deserialize)]
struct OnDisk {
    home_dc: i32,
    dc_options: Vec<DcOption>,
    peers: Vec<PeerInfo>,
    updates: UpdatesState,
}

pub struct FileSession {
    path: PathBuf,
    data: Mutex<SessionData>,
    dirty: AtomicBool,
    /// Only the position in the stream of updates changed. That happens with every message and
    /// matters little, so it alone is written less often: flash memory wears out.
    moved: AtomicBool,
    written: Mutex<Instant>,
    /// Serializes writers so that an older snapshot never replaces a newer one.
    flushing: Mutex<()>,
}

#[derive(Debug)]
pub struct SessionError(String);

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "session storage: {}", self.0)
    }
}
impl std::error::Error for SessionError {}

type Res<T> = Result<T, SessionError>;

impl FileSession {
    pub fn open(path: PathBuf) -> anyhow::Result<Self> {
        let mut data = SessionData::default();
        match std::fs::read(&path) {
            Ok(bytes) => {
                let disk: OnDisk = serde_json::from_slice(&bytes)
                    .with_context(|| format!("{} is damaged", path.display()))?;
                data.home_dc = disk.home_dc;
                data.dc_options.extend(disk.dc_options.into_iter().map(|o| (o.id, o)));
                data.peer_infos = disk.peers.into_iter().map(|p| (p.id(), p)).collect();
                data.updates_state = disk.updates;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
        }
        Ok(Self {
            path,
            data: Mutex::new(data),
            dirty: AtomicBool::new(false),
            moved: AtomicBool::new(false),
            written: Mutex::new(Instant::now()),
            flushing: Mutex::new(()),
        })
    }

    fn data(&self) -> Res<MutexGuard<'_, SessionData>> {
        self.data.lock().map_err(|_| SessionError("lock poisoned".into()))
    }

    /// Writes the file if anything changed since the last flush.
    pub fn flush(&self) -> Res<()> {
        let _writer = self.flushing.lock().map_err(|_| SessionError("lock poisoned".into()))?;
        let dirty = self.dirty.swap(false, Ordering::SeqCst);
        if !self.moved.swap(false, Ordering::SeqCst) && !dirty {
            return Ok(());
        }
        let bytes = {
            let d = self.data()?;
            serde_json::to_vec(&OnDisk {
                home_dc: d.home_dc,
                dc_options: d.dc_options.values().cloned().collect(),
                peers: d.peer_infos.values().cloned().collect(),
                updates: d.updates_state.clone(),
            })
        };
        bytes.map_err(anyhow::Error::from).and_then(|b| write_private(&self.path, &b)).map_err(
            |e| {
                self.dirty.store(true, Ordering::SeqCst);
                SessionError(format!("{e:#}"))
            },
        )
    }

    /// Like `flush`, but leaves mere progress in the stream for later.
    pub fn flush_due(&self) -> Res<()> {
        let mut written = lock(&self.written);
        if !self.dirty.load(Ordering::SeqCst) && written.elapsed() < LAZY {
            return Ok(());
        }
        self.flush()?;
        *written = Instant::now();
        Ok(())
    }

    fn touch(&self) {
        self.dirty.store(true, Ordering::SeqCst);
    }
}

impl Session for FileSession {
    type Error = SessionError;

    fn home_dc_id(&self) -> Res<i32> {
        Ok(self.data()?.home_dc)
    }

    fn set_home_dc_id(&self, dc_id: i32) -> BoxFuture<'_, Res<()>> {
        Box::pin(async move {
            self.data()?.home_dc = dc_id;
            self.touch();
            self.flush()
        })
    }

    fn dc_option(&self, dc_id: i32) -> Res<Option<DcOption>> {
        Ok(self.data()?.dc_options.get(&dc_id).cloned())
    }

    fn set_dc_option(&self, dc_option: &DcOption) -> BoxFuture<'_, Res<()>> {
        let dc_option = dc_option.clone();
        Box::pin(async move {
            self.data()?.dc_options.insert(dc_option.id, dc_option);
            self.touch();
            // Carries the authorization key: losing it means logging in again.
            self.flush()
        })
    }

    fn peer(&self, peer: PeerId) -> BoxFuture<'_, Res<Option<PeerInfo>>> {
        Box::pin(async move {
            let d = self.data()?;
            if peer == PeerId::self_user() {
                return Ok(d
                    .peer_infos
                    .values()
                    .find(|p| matches!(p, PeerInfo::User { is_self: Some(true), .. }))
                    .cloned());
            }
            Ok(d.peer_infos.get(&peer).cloned())
        })
    }

    fn cache_peer(&self, peer: PeerInfo) -> BoxFuture<'_, Res<()>> {
        Box::pin(async move {
            let mut d = self.data()?;
            // Called for everyone in every update, nearly always without anything new.
            let changed = match d.peer_infos.get_mut(&peer.id()) {
                Some(known) => {
                    let before = known.clone();
                    known.extend_info(&peer);
                    *known != before
                }
                None => {
                    d.peer_infos.insert(peer.id(), peer);
                    true
                }
            };
            drop(d);
            if changed {
                self.touch();
            }
            Ok(())
        })
    }

    fn updates_state(&self) -> BoxFuture<'_, Res<UpdatesState>> {
        Box::pin(async move { Ok(self.data()?.updates_state.clone()) })
    }

    fn set_update_state(&self, update: UpdateState) -> BoxFuture<'_, Res<()>> {
        Box::pin(async move {
            let mut d = self.data()?;
            let st = &mut d.updates_state;
            match update {
                UpdateState::All(all) => *st = all,
                UpdateState::Primary { pts, date, seq } => {
                    (st.pts, st.date, st.seq) = (pts, date, seq);
                }
                UpdateState::Secondary { qts } => st.qts = qts,
                UpdateState::Channel { id, pts } => {
                    match st.channels.iter_mut().find(|c| c.id == id) {
                        Some(c) => c.pts = pts,
                        None => st.channels.push(ChannelState { id, pts }),
                    }
                }
            }
            drop(d);
            self.moved.store(true, Ordering::SeqCst);
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use grammers_session::types::PeerAuth;

    #[tokio::test]
    async fn survives_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let s = FileSession::open(path.clone()).unwrap();
        assert_eq!(s.peer(PeerId::self_user()).await.unwrap(), None);

        let mut dc = s.dc_option(4).unwrap().unwrap();
        dc.auth_key = Some([7; 256]);
        s.set_dc_option(&dc).await.unwrap();
        s.set_home_dc_id(4).await.unwrap();
        let me = PeerInfo::User {
            id: 42,
            auth: Some(PeerAuth::from_hash(-9)),
            bot: Some(false),
            is_self: Some(true),
        };
        s.cache_peer(me.clone()).await.unwrap();
        s.set_update_state(UpdateState::Channel { id: 5, pts: 1 }).await.unwrap();
        s.set_update_state(UpdateState::Channel { id: 5, pts: 2 }).await.unwrap();
        s.flush().unwrap();

        let s = FileSession::open(path.clone()).unwrap();
        assert_eq!(s.home_dc_id().unwrap(), 4);
        assert_eq!(s.dc_option(4).unwrap(), Some(dc));
        assert!(s.dc_option(1).unwrap().is_some());
        assert_eq!(s.peer(PeerId::self_user()).await.unwrap(), Some(me));
        let r = s.peer_ref(PeerId::user(42).unwrap()).await.unwrap().unwrap();
        assert_eq!(r.auth.hash(), -9);
        assert_eq!(s.updates_state().await.unwrap().channels, vec![ChannelState { id: 5, pts: 2 }]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn damaged_file_is_an_error_not_a_silent_logout() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        std::fs::write(&path, "{").unwrap();
        assert!(FileSession::open(path).is_err());
    }
}
