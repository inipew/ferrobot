//! Makes sure that messages arrive right after a start.
//!
//! Telegram sends updates to the connection that was active last, and those of bots to any of
//! the active ones. A restart connects again within milliseconds, when the previous connection
//! may still count: what is sent there is lost, and would only be noticed with the next update.

use std::time::Duration;

use grammers_session::updates::UpdatesLike;
use tokio::sync::mpsc;
use tokio::time::{Instant, MissedTickBehavior, interval_at};

/// Between closing the old connection and opening the new one, in a restart.
pub const PAUSE: Duration = Duration::from_secs(3);
const EVERY: Duration = Duration::from_secs(3);
const ROUNDS: u32 = 20;

/// Passes the updates on, and for the first minute has the stream ask for missed ones again and
/// again. Asking also marks this connection as the active one.
pub fn watch(from: mpsc::Receiver<UpdatesLike>) -> mpsc::Receiver<UpdatesLike> {
    watch_every(from, EVERY)
}

fn watch_every(
    mut from: mpsc::Receiver<UpdatesLike>,
    every: Duration,
) -> mpsc::Receiver<UpdatesLike> {
    let (tx, rx) = mpsc::channel(from.max_capacity());
    tokio::spawn(async move {
        let mut tick = interval_at(Instant::now() + every, every);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut rounds = ROUNDS;
        loop {
            let next = tokio::select! {
                u = from.recv() => match u {
                    Some(u) => u,
                    None => return,
                },
                _ = tick.tick(), if rounds > 0 => {
                    rounds -= 1;
                    // Read as "something may be missing", nothing else.
                    UpdatesLike::ConnectionClosed
                }
            };
            if tx.send(next).await.is_err() {
                return;
            }
        }
    });
    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn asks_for_a_while_and_ends_with_the_source() {
        let (tx, rx) = mpsc::channel(4);
        let mut rx = watch_every(rx, Duration::from_millis(1));
        for _ in 0..ROUNDS {
            assert!(matches!(rx.recv().await, Some(UpdatesLike::ConnectionClosed)));
        }
        let quiet = tokio::time::timeout(Duration::from_millis(50), rx.recv()).await;
        assert!(quiet.is_err());
        tx.send(UpdatesLike::MalformedUpdates).await.unwrap();
        assert!(matches!(rx.recv().await, Some(UpdatesLike::MalformedUpdates)));
        drop(tx);
        assert!(rx.recv().await.is_none());
    }
}
