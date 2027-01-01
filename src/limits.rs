//! Notices when Telegram slows us down.
//!
//! Too many messages or edits in a row are answered with "wait N seconds". The library then waits
//! without a word, which looks like a slow bot. Here it also leaves a trace.

use std::ops::ControlFlow;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use grammers_client::{InvocationError, tl};
use grammers_mtsender::{AutoSleep, RetryContext, RetryPolicy};
use tracing::warn;

use crate::util::lock;

#[derive(Clone, Copy, Debug)]
pub struct Limit {
    pub at: Instant,
    pub wait: Duration,
    /// What was asked for, such as `messages.editMessage`.
    pub request: &'static str,
}

static LAST: Mutex<Option<Limit>> = Mutex::new(None);

/// The last time that Telegram made us wait.
pub fn last() -> Option<Limit> {
    *lock(&LAST)
}

#[derive(Default)]
pub struct Noticing(AutoSleep);

impl RetryPolicy for Noticing {
    fn should_retry(&self, c: &RetryContext) -> ControlFlow<(), Duration> {
        if let InvocationError::Rpc(e) = &c.error
            && e.code == 420
            && let Some(secs) = e.value
        {
            let request = e.caused_by.map_or("?", tl::name_for_id);
            warn!("Telegram membatasi {request}: tunggu {secs} detik");
            let wait = Duration::from_secs(secs.into());
            *lock(&LAST) = Some(Limit { at: Instant::now(), wait, request });
        }
        self.0.should_retry(c)
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use grammers_mtsender::RpcError;

    use super::*;

    #[test]
    fn waits_are_noticed() {
        let ask = |code, name: &str| {
            let raw = tl::types::RpcError { error_code: code, error_message: name.into() };
            Noticing::default().should_retry(&RetryContext {
                fail_count: NonZeroU32::MIN,
                slept_so_far: Duration::ZERO,
                error: InvocationError::Rpc(RpcError::from(raw)),
            })
        };
        assert_eq!(ask(400, "MESSAGE_NOT_MODIFIED"), ControlFlow::Break(()));
        assert!(last().is_none());
        assert_eq!(ask(420, "FLOOD_WAIT_7"), ControlFlow::Continue(Duration::from_secs(7)));
        assert_eq!(last().unwrap().wait, Duration::from_secs(7));
        assert_eq!(ask(420, "FLOOD_WAIT_900"), ControlFlow::Break(()));
        assert_eq!(last().unwrap().wait, Duration::from_secs(900));
    }
}
