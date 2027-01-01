//! Keeps the updates of an account coming, whatever the network does.
//!
//! The library reconnects by itself when a connection is closed. This module deals with the rest:
//!
//! - A connection that is dead without having been closed, as after a phone moved from Wi-Fi to
//!   mobile data. Writing to it seems to work for many minutes. So there is a question now and
//!   then, and without an answer the connection is dropped.
//! - A chat whose missed messages cannot be fetched. The library would ask for them again and
//!   again and deliver nothing else. Then it starts over from the present.
//! - Updates sent to the previous connection right after a restart.

use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use anyhow::{Result, anyhow};
use grammers_client::client::UpdateStream;
use grammers_client::update::Update;
use grammers_client::{Client, InvocationError, tl};
use grammers_mtsender::{SenderPoolHandle, UpdatesConfiguration};
use grammers_session::Session;
use grammers_session::updates::UpdatesLike;
use tokio::sync::mpsc;
use tokio::task::AbortHandle;
use tokio::time::{Instant, MissedTickBehavior, interval_at, sleep, timeout};
use tracing::{info, warn};

use crate::session::FileSession;
use crate::util::lock;

/// Between closing the old connection and opening the new one, in a restart.
pub const PAUSE: Duration = Duration::from_secs(3);
/// Updates that may wait. The library throws away what does not fit, and then has to fetch it.
pub const CAPACITY: NonZeroUsize = NonZeroUsize::new(5000).unwrap();

/// How often the stream looks for missed updates after a start, and how many times. Asking also
/// marks this connection as the active one, which is where Telegram sends updates.
const NUDGE: Duration = Duration::from_secs(3);
const NUDGES: u32 = 20;

/// After this long without any update the connection is tested.
const SILENCE: Duration = Duration::from_secs(45);
const LOOK: Duration = Duration::from_secs(5);
const PATIENCE: Duration = Duration::from_secs(12);
/// A running upload can fill the line, and everything else has to queue behind it.
const PATIENCE_BUSY: Duration = Duration::from_secs(120);

/// Where updates go now. `None` once there will be no more.
type Target = Arc<Mutex<Option<mpsc::Sender<UpdatesLike>>>>;

struct Stop(AbortHandle);

impl Drop for Stop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn run(f: impl Future<Output = ()> + Send + 'static) -> Stop {
    Stop(tokio::spawn(f).abort_handle())
}

/// Read as "something may be missing", nothing else.
async fn nudge(to: &Target) {
    let now = lock(to).clone();
    if let Some(tx) = now {
        let _ = tx.send(UpdatesLike::ConnectionClosed).await;
    }
}

async fn forward(mut from: mpsc::Receiver<UpdatesLike>, to: Target, heard: Arc<AtomicBool>) {
    let mut tick = interval_at(Instant::now() + NUDGE, NUDGE);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut left = NUDGES;
    loop {
        tokio::select! {
            u = from.recv() => {
                let Some(u) = u else {
                    *lock(&to) = None;
                    return;
                };
                heard.store(true, Ordering::Relaxed);
                let now = lock(&to).clone();
                if let Some(tx) = now {
                    // Fails only while the stream is being replaced, which starts afresh anyway.
                    let _ = tx.send(u).await;
                }
            }
            _ = tick.tick(), if left > 0 => {
                left -= 1;
                nudge(&to).await;
            }
        }
    }
}

/// What it takes to get updates.
pub struct Source {
    pub client: Client,
    pub handle: SenderPoolHandle,
    pub session: Arc<FileSession>,
    pub updates: mpsc::Receiver<UpdatesLike>,
}

/// Starts to listen. An error is final and comes last. `busy` tells whether something may be
/// using the connection heavily.
pub fn listen(
    s: Source,
    busy: impl Fn() -> bool + Send + Sync + 'static,
) -> mpsc::Receiver<Result<Update>> {
    let (tx, rx) = mpsc::channel(CAPACITY.get());
    let (to, heard) = (Target::default(), Arc::new(AtomicBool::new(true)));
    let helpers = [
        run(forward(s.updates, to.clone(), heard.clone())),
        run(watch(s.client.clone(), s.handle, s.session, to.clone(), heard, busy)),
    ];
    // A task of its own: waiting for the next update must not be interrupted half-way, or the
    // stream loses track of where it was.
    tokio::spawn(async move {
        let _helpers = helpers;
        if let Err(e) = read(&s.client, &to, &tx).await {
            let _ = tx.send(Err(e)).await;
        }
    });
    rx
}

/// A stream that starts in the present.
async fn open(client: &Client, to: &Target) -> Result<UpdateStream> {
    let (tx, rx) = mpsc::channel(CAPACITY.get());
    {
        let mut to = lock(to);
        // The very first time there is none yet either, but then nothing has ended.
        *to = Some(tx);
    }
    // catch_up is off on purpose: commands sent while the bot was down should not run hours later.
    let config = UpdatesConfiguration { catch_up: false };
    client.stream_updates(rx, config).await.map_err(|e| anyhow!("{e}"))
}

async fn read(client: &Client, to: &Target, tx: &mpsc::Sender<Result<Update>>) -> Result<()> {
    let mut stream = open(client, to).await?;
    let mut errors = 0u32;
    loop {
        let e = match stream.next().await {
            Ok(u) => {
                errors = 0;
                if tx.send(Ok(u)).await.is_err() {
                    return Ok(());
                }
                continue;
            }
            Err(e) => e,
        };
        match &e {
            InvocationError::Rpc(e) if e.code == 401 => {
                return Err(anyhow!(
                    "sesi sudah tidak berlaku ({}). Jalankan `ferrobot login`",
                    e.name
                ));
            }
            InvocationError::Dropped(why) if is_final(why) => {
                return Err(anyhow!("koneksi berhenti: {why}"));
            }
            _ => {}
        }
        errors += 1;
        warn!("gagal mengambil update, coba lagi: {e}");
        if matches!(e, InvocationError::Rpc(_)) && errors >= 2 {
            warn!("pengambilan update diulang dari awal; pesan di sela itu bisa terlewat");
            stream = open(client, to).await?;
        }
        sleep(Duration::from_secs(1 << errors.min(5)).min(Duration::from_secs(30))).await;
    }
}

/// Whether the whole connection pool has ended. A single lost connection is opened again.
fn is_final(why: &str) -> bool {
    why.contains("channel was closed") || why.contains("dropped at send") || why.contains("at send")
}

async fn watch(
    client: Client,
    handle: SenderPoolHandle,
    session: Arc<FileSession>,
    to: Target,
    heard: Arc<AtomicBool>,
    busy: impl Fn() -> bool,
) {
    let mut last = Instant::now();
    let mut clock = (Instant::now(), SystemTime::now());
    loop {
        sleep(LOOK).await;
        if heard.swap(false, Ordering::Relaxed) {
            last = Instant::now();
        }
        // The machine slept if the time of day moved on without us. Connections rarely survive.
        let passed = clock.1.elapsed().unwrap_or_default();
        let slept = passed.saturating_sub(clock.0.elapsed()) > Duration::from_secs(20);
        clock = (Instant::now(), SystemTime::now());
        if !slept && last.elapsed() < SILENCE {
            continue;
        }
        last = Instant::now();
        let patience = if busy() { PATIENCE_BUSY } else { PATIENCE };
        let asked = client.invoke(&tl::functions::help::GetNearestDc {});
        // An error is an answer too: then it is known that the network is down.
        if timeout(patience, asked).await.is_ok() {
            continue;
        }
        let Ok(dc) = session.home_dc_id() else { continue };
        info!("koneksi tidak menjawab, disambung ulang");
        handle.disconnect_from_dc(dc);
        nudge(&to).await;
    }
}

/// Whether it is the network that failed, so that trying again makes sense.
pub fn is_network(e: &InvocationError) -> bool {
    matches!(
        e,
        InvocationError::Io(_) | InvocationError::Dropped(_) | InvocationError::Transport(_)
    )
}

/// Tries again until the network is there. Other errors are returned.
pub async fn patiently<T>(
    what: &str,
    ask: impl AsyncFn() -> Result<T, InvocationError>,
) -> Result<T, InvocationError> {
    let mut wait = 2;
    loop {
        match ask().await {
            Err(e) if is_network(&e) => {
                warn!("{what}, dicoba lagi {wait} detik lagi: {e}");
                sleep(Duration::from_secs(wait)).await;
                wait = (wait * 2).min(30);
            }
            other => return other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_ends_it() {
        assert!(is_final("updates channel was closed"));
        assert!(is_final("SenderPoolRunner was dropped at send"));
        assert!(is_final("SenderPoolRunner was dropped during retry at send"));
        assert!(!is_final("SenderPoolRunner was dropped during receive"));
    }

    #[tokio::test]
    async fn forwarding_survives_a_new_stream_and_ends_with_the_source() {
        let (source, from) = mpsc::channel(4);
        let to = Target::default();
        let _forward = run(forward(from, to.clone(), Default::default()));
        for _ in 0..2 {
            let (tx, mut rx) = mpsc::channel(4);
            *lock(&to) = Some(tx);
            source.send(UpdatesLike::MalformedUpdates).await.unwrap();
            assert!(matches!(rx.recv().await, Some(UpdatesLike::MalformedUpdates)));
            drop(rx);
            // Nobody listens: lost, without harm.
            source.send(UpdatesLike::MalformedUpdates).await.unwrap();
            sleep(Duration::from_millis(20)).await;
        }
        let (tx, mut rx) = mpsc::channel(4);
        *lock(&to) = Some(tx);
        drop(source);
        assert!(rx.recv().await.is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn waits_for_the_network_only() {
        let tries = std::cell::Cell::new(0);
        let io = || InvocationError::Dropped("x");
        let got = patiently("x", async || {
            tries.set(tries.get() + 1);
            if tries.get() < 4 { Err(io()) } else { Ok(7) }
        });
        assert_eq!(got.await.unwrap(), 7);
        let raw = tl::types::RpcError { error_code: 400, error_message: "API_ID_INVALID".into() };
        let bad = async || Err::<(), _>(InvocationError::Rpc(raw.clone().into()));
        assert!(patiently("x", bad).await.is_err());
    }
}
