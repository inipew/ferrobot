use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

/// Telegram's limit, in UTF-16 code units, for one text message.
pub const MAX_MESSAGE: usize = 4096;

/// Locks, also after another holder panicked: nothing here is left half-changed by that.
pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// What to tell the user after a panic. The details are in the log.
pub const PANICKED: &str = "ada kesalahan di dalam bot. Rinciannya ada di `.logs`";

/// Runs to the end, or returns `None` if it panics: one mistake in one place must not take
/// anything else with it, nor leave the user without an answer.
pub async fn caught<T>(f: impl Future<Output = T>) -> Option<T> {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::task::Poll;
    let mut f = std::pin::pin!(f);
    std::future::poll_fn(|cx| match catch_unwind(AssertUnwindSafe(|| f.as_mut().poll(cx))) {
        Ok(p) => p.map(Some),
        Err(_) => Poll::Ready(None),
    })
    .await
}

/// One lock for each key, so that waiting for one of them does not hold up the others.
pub struct Turns<K>(Mutex<HashMap<K, Arc<tokio::sync::Mutex<()>>>>);

impl<K> Default for Turns<K> {
    fn default() -> Self {
        Self(Mutex::default())
    }
}

impl<K: Eq + Hash> Turns<K> {
    pub async fn wait(&self, key: K) -> tokio::sync::OwnedMutexGuard<()> {
        let turn = {
            let mut all = lock(&self.0);
            if all.len() > 100 {
                // Those that nobody holds or waits for.
                all.retain(|_, t| Arc::strong_count(t) > 1);
            }
            all.entry(key).or_default().clone()
        };
        turn.lock_owned().await
    }
}

/// Counts events per key within the last minute.
pub struct PerMinute<K> {
    max: usize,
    hits: Mutex<HashMap<K, VecDeque<Instant>>>,
}

#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Rate {
    Fine,
    /// Over the limit, for the first time.
    JustOver,
    Over,
}

impl<K: Eq + Hash> PerMinute<K> {
    pub fn new(max: usize) -> Self {
        Self { max, hits: Mutex::default() }
    }

    pub fn hit(&self, key: K) -> Rate {
        let recent = |t: &Instant| t.elapsed() < Duration::from_secs(60);
        let mut all = lock(&self.hits);
        if all.len() > 1000 {
            all.retain(|_, times| times.back().is_some_and(recent));
        }
        let times = all.entry(key).or_default();
        while times.front().is_some_and(|t| !recent(t)) {
            times.pop_front();
        }
        if times.len() > self.max {
            return Rate::Over;
        }
        times.push_back(Instant::now());
        if times.len() > self.max { Rate::JustOver } else { Rate::Fine }
    }
}

pub fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + s.len() / 8);
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
    out
}

/// Replaces `{key}` markers in one pass, so that a value is never itself expanded.
/// Unknown markers stay as they are.
pub fn fill(template: &str, values: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(i) = rest.find('{') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let hit = values.iter().find_map(|(k, v)| {
            let after = rest[1..].strip_prefix(k)?.strip_prefix('}')?;
            Some((v, after))
        });
        match hit {
            Some((v, after)) => {
                out.push_str(v);
                rest = after;
            }
            None => {
                out.push('{');
                rest = &rest[1..];
            }
        }
    }
    out + rest
}

pub fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// Parses `90`, `30s`, `10m`, `2h`, `1d`, `1w`. A bare number means seconds.
pub fn parse_duration(s: &str) -> Option<Duration> {
    let split = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let n: u64 = s[..split].parse().ok()?;
    let unit = match &s[split..] {
        "" | "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86400,
        "w" => 604800,
        _ => return None,
    };
    n.checked_mul(unit).map(Duration::from_secs)
}

pub fn fmt_duration(d: Duration) -> String {
    let s = d.as_secs();
    let parts = [(s / 86400, "d"), (s / 3600 % 24, "h"), (s / 60 % 60, "m"), (s % 60, "s")];
    let out: Vec<_> =
        parts.iter().filter(|(n, _)| *n > 0).map(|(n, u)| format!("{n}{u}")).collect();
    if out.is_empty() { "0s".into() } else { out.join(" ") }
}

pub fn fmt_bytes(n: u64) -> String {
    let mut v = n as f64;
    for unit in ["B", "KiB", "MiB", "GiB"] {
        if v < 1024.0 {
            return if unit == "B" { format!("{n} B") } else { format!("{v:.1} {unit}") };
        }
        v /= 1024.0;
    }
    format!("{v:.1} TiB")
}

/// Reduces a file name chosen by someone else to a single safe path component.
pub fn safe_file_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let clean: String = base
        .chars()
        .map(|c| if c.is_control() || r#"<>:"|?*"#.contains(c) { '_' } else { c })
        .take(120)
        .collect();
    let clean = clean.trim().trim_start_matches('.').to_string();
    if clean.is_empty() { "file".into() } else { clean }
}

/// Writes through a temporary file so that a crash never leaves a half-written one.
/// The file is readable by its owner only.
pub fn write_private(path: &Path, data: &[u8]) -> Result<()> {
    let tmp = path.with_extension("tmp");
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&tmp).with_context(|| format!("cannot write {}", tmp.display()))?;
    f.write_all(data)?;
    f.sync_all()?;
    std::fs::rename(&tmp, path).with_context(|| format!("cannot replace {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn panics_stay_inside() {
        assert_eq!(caught(async { 1 }).await, Some(1));
        let late = async {
            tokio::task::yield_now().await;
            if true {
                panic!("sengaja, untuk tes");
            }
        };
        assert_eq!(caught(late).await, None);
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("10m"), Some(Duration::from_secs(600)));
        assert_eq!(parse_duration("45"), Some(Duration::from_secs(45)));
        assert_eq!(parse_duration("m"), None);
        assert_eq!(parse_duration("5y"), None);
        assert_eq!(parse_duration("99999999999999999999w"), None);
        assert_eq!(parse_duration("9999999999999999999w"), None);
        assert_eq!(fmt_duration(Duration::from_secs(90061)), "1d 1h 1m 1s");
        assert_eq!(fmt_duration(Duration::ZERO), "0s");
    }

    #[test]
    fn file_names_cannot_escape() {
        assert_eq!(safe_file_name("../../etc/passwd"), "passwd");
        assert_eq!(safe_file_name("C:\\x\\a.txt"), "a.txt");
        assert_eq!(safe_file_name(".."), "file");
        assert_eq!(safe_file_name(".bashrc"), "bashrc");
        assert_eq!(safe_file_name("a/"), "file");
    }

    #[test]
    fn templates() {
        let v = [("name", "{count}"), ("count", "3")];
        assert_eq!(fill("{name} {count} {x} {", &v), "{count} 3 {x} {");
    }

    #[test]
    fn limits_are_per_key() {
        let r = PerMinute::new(3);
        assert!((0..3).all(|_| r.hit("a") == Rate::Fine));
        assert_eq!((r.hit("a"), r.hit("a"), r.hit("b")), (Rate::JustOver, Rate::Over, Rate::Fine));
    }

    #[test]
    fn bytes() {
        assert_eq!(fmt_bytes(1023), "1023 B");
        assert_eq!(fmt_bytes(1536), "1.5 KiB");
    }
}
