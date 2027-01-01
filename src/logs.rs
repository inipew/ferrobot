//! Logging to stderr, plus the last lines in memory for `.logs`.

use std::collections::VecDeque;
use std::io::{self, IsTerminal};
use std::sync::Mutex;

use tracing_subscriber::prelude::*;
use tracing_subscriber::{EnvFilter, fmt};

use crate::util::lock;

const KEEP: usize = 500;
static RECENT: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());

struct Memory;

impl io::Write for Memory {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut lines = lock(&RECENT);
        if lines.len() == KEEP {
            lines.pop_front();
        }
        lines.push_back(String::from_utf8_lossy(buf).into_owned());
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub fn init() {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("warn,ferrobot=info,script=info"));
    let color = io::stderr().is_terminal();
    tracing_subscriber::registry()
        .with(filter)
        .with(fmt::layer().with_ansi(color).with_writer(io::stderr))
        .with(fmt::layer().with_ansi(false).with_writer(|| Memory))
        .init();
    // Panics go into the log as well, where `.logs` finds them.
    std::panic::set_hook(Box::new(|p| {
        let payload = p.payload();
        let text = payload.downcast_ref::<&str>().copied();
        let text = text.or_else(|| payload.downcast_ref::<String>().map(String::as_str));
        let text = text.unwrap_or("tanpa pesan");
        let at = p.location().map(ToString::to_string).unwrap_or_default();
        tracing::error!("panic di {at}: {text}");
    }));
}

pub fn recent() -> String {
    lock(&RECENT).iter().map(String::as_str).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn keeps_only_the_last_lines() {
        for i in 0..KEEP + 5 {
            Memory.write_all(format!("line {i}\n").as_bytes()).unwrap();
        }
        let r = recent();
        assert_eq!(r.lines().count(), KEEP);
        assert!(r.starts_with("line 5\n"));
    }
}
