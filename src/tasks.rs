//! Commands that are running right now, so that they can be listed and cancelled.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use grammers_session::types::PeerId;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use crate::util::lock;

#[derive(Default)]
pub struct Tasks(Arc<Mutex<Running>>);

#[derive(Default)]
struct Running {
    last: u32,
    map: BTreeMap<u32, Task>,
}

#[derive(Clone)]
pub struct Task {
    pub id: u32,
    pub label: String,
    pub started: Instant,
    pub chat: PeerId,
    pub message: i32,
    cancel: Arc<Notify>,
}

/// Membership in the list; ends when dropped.
pub struct Ticket {
    id: u32,
    cancel: Arc<Notify>,
    list: Arc<Mutex<Running>>,
}

impl Tasks {
    pub fn start(&self, name: &str, args: &str, chat: PeerId, message: i32) -> Ticket {
        let mut r = lock(&self.0);
        r.last += 1;
        let id = r.last;
        let cancel = Arc::new(Notify::new());
        let label: String = format!("{name} {args}").trim().chars().take(60).collect();
        let task =
            Task { id, label, started: Instant::now(), chat, message, cancel: cancel.clone() };
        r.map.insert(id, task);
        Ticket { id, cancel, list: self.0.clone() }
    }

    pub fn list(&self) -> Vec<Task> {
        lock(&self.0).map.values().cloned().collect()
    }

    /// Cancels every task that `which` picks and returns their labels.
    pub fn cancel(&self, which: impl Fn(&Task) -> bool) -> Vec<String> {
        let r = lock(&self.0);
        r.map
            .values()
            .filter(|t| which(t))
            .map(|t| {
                t.cancel.notify_one();
                t.label.clone()
            })
            .collect()
    }
}

/// A job in the background, at most once at a time.
#[derive(Default, Clone)]
pub struct Single(Arc<AtomicBool>);

struct Busy(Single);

impl Drop for Busy {
    // Also after a panic, or it would never run again.
    fn drop(&mut self) {
        self.0.0.store(false, Ordering::SeqCst);
    }
}

impl Single {
    /// Does nothing if it still runs. A slow job started this way does not hold up the timer.
    pub fn start(
        &self,
        what: &'static str,
        job: impl Future<Output = anyhow::Result<()>> + Send + 'static,
    ) -> Option<JoinHandle<()>> {
        if self.0.swap(true, Ordering::SeqCst) {
            return None;
        }
        let busy = Busy(self.clone());
        Some(tokio::spawn(async move {
            let _busy = busy;
            if let Err(e) = job.await {
                tracing::warn!("{what}: {e:#}");
            }
        }))
    }
}

impl Ticket {
    pub async fn cancelled(&self) {
        self.cancel.notified().await;
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        lock(&self.list).map.remove(&self.id);
    }
}
