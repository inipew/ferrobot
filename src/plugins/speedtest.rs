//! Internet speed of the machine, measured against the public test servers of Cloudflare. No
//! other program is needed.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use reqwest::{Method, StatusCode};
use tokio::task::JoinSet;

use crate::app::App;
use crate::cmd;
use crate::ctx::Ctx;
use crate::plugin::{Command, Plugin};
use crate::ui::Text;
use crate::util::fmt_bytes;

const DOWN: &str = "https://speed.cloudflare.com/__down";
const UP: &str = "https://speed.cloudflare.com/__up";
/// Per direction.
const TIME: Duration = Duration::from_secs(8);
const FULL: u64 = 100 * MB;
const LIGHT: u64 = 10 * MB;
const MB: u64 = 1_000_000;
/// Connections at once: one alone rarely fills a fast line.
const LINES: u64 = 4;
const PINGS: usize = 8;
const STEP: Duration = Duration::from_millis(100);
/// How long sending a piece should take at least.
const PIECE: Duration = Duration::from_millis(400);

pub struct SpeedTest;

impl Plugin for SpeedTest {
    fn name(&self) -> &'static str {
        "speedtest"
    }
    fn commands(&self) -> Vec<Command> {
        vec![cmd!(
            Owner,
            ["speedtest", "speed"],
            "[ringan]",
            "Ukur kecepatan internet mesin bot lewat server Cloudflare, paling banyak 200 MB. \
             Dengan ringan, paling banyak 20 MB",
            speedtest
        )]
    }
}

/// `(milliseconds, their variation, data center)`
async fn ping(app: &App) -> Result<(f64, f64, Option<String>)> {
    let (mut times, mut place) = (vec![], None);
    for n in 0..=PINGS {
        let start = Instant::now();
        let r = app.web.request(Method::GET, DOWN)?.query(&[("bytes", "0")]).send().await;
        let r = refused(r.map_err(crate::web::tidy)?)?;
        let took = start.elapsed().as_secs_f64() * 1000.0;
        // Such as 8f0c1a2b3c4d5e6f-CGK
        let ray = r.headers().get("cf-ray").and_then(|v| v.to_str().ok());
        place = ray.and_then(|v| Some(v.rsplit_once('-')?.1.to_string()));
        let timing = r.headers().get("server-timing").and_then(|v| v.to_str().ok());
        let own = timing.and_then(server_time).unwrap_or(0.0);
        // Reads to the end, or the connection could not be used again.
        let _ = r.bytes().await;
        // The first one includes opening the connection.
        if n > 0 {
            times.push((took - own).max(0.0));
        }
    }
    let steps = times.windows(2).map(|w| (w[1] - w[0]).abs()).sum::<f64>();
    let jitter = steps / (times.len() - 1) as f64;
    times.sort_by(f64::total_cmp);
    Ok((times[times.len() / 2], jitter, place))
}

/// The time that the server itself took, from `cfReqDur;dur=12.3`.
fn server_time(header: &str) -> Option<f64> {
    let part = header.split(',').find(|p| p.trim().to_lowercase().starts_with("cfreqdur"))?;
    part.split(';').find_map(|x| x.trim().strip_prefix("dur=")?.parse().ok())
}

fn refused(r: reqwest::Response) -> Result<reqwest::Response> {
    match r.status() {
        s if s.is_success() => Ok(r),
        StatusCode::TOO_MANY_REQUESTS | StatusCode::FORBIDDEN => {
            bail!("Cloudflare sedang membatasi koneksi ini, coba lagi beberapa menit lagi")
        }
        s => bail!("server menjawab {s}"),
    }
}

async fn download(app: Arc<App>, size: u64, count: Arc<Count>) -> Result<()> {
    let r = app.web.request(Method::GET, DOWN)?.query(&[("bytes", size)]).send().await;
    let mut r = refused(r.map_err(crate::web::tidy)?)?;
    while let Some(chunk) = r.chunk().await.map_err(crate::web::tidy)? {
        count.done.fetch_add(chunk.len() as u64, Ordering::Relaxed);
    }
    Ok(())
}

/// Sends one piece after the other. Only what the server has confirmed counts: the system takes
/// megabytes at once and sends them later, which would look like an endlessly fast line.
async fn upload(app: Arc<App>, max: u64, count: Arc<Count>) -> Result<()> {
    let (mut left, mut size) = (max, 50_000);
    while left > 0 {
        size = size.min(left);
        left -= size;
        count.sent.fetch_add(size, Ordering::Relaxed);
        let start = Instant::now();
        let r = app
            .web
            .request(Method::POST, UP)?
            .query(&[("bytes", size)])
            .header("content-type", "application/octet-stream")
            .body(vec![b'x'; size as usize])
            .send()
            .await;
        let _ = refused(r.map_err(crate::web::tidy)?)?.bytes().await;
        count.done.fetch_add(size, Ordering::Relaxed);
        // Large enough that waiting for the confirmation hardly matters.
        if start.elapsed() < PIECE {
            size = (size * 2).min(4 * MB);
        }
    }
    Ok(())
}

#[derive(Default)]
struct Count {
    /// Arrived for certain.
    done: AtomicU64,
    /// Includes uploads that were cut off in the end.
    sent: AtomicU64,
}

/// Bytes per second, and how many it took to find out.
async fn measure(app: &Arc<App>, max: u64, up: bool) -> Result<(f64, u64)> {
    let count = Arc::new(Count::default());
    // Ends with this function, also when the command is cancelled.
    let mut lines = JoinSet::new();
    for _ in 0..LINES {
        let (app, count) = (app.clone(), count.clone());
        lines.spawn(async move {
            match up {
                true => upload(app, max / LINES, count).await,
                false => download(app, max / LINES, count).await,
            }
        });
    }
    let start = Instant::now();
    let mut seen = vec![(0.0, 0)];
    let mut step = tokio::time::interval(STEP);
    while start.elapsed() < TIME {
        let ended = tokio::select! {
            _ = step.tick() => None,
            ended = lines.join_next() => Some(ended),
        };
        seen.push((start.elapsed().as_secs_f64(), count.done.load(Ordering::Relaxed)));
        match ended {
            None => {}
            Some(None) => break,
            Some(Some(r)) => {
                r??;
                // From here on fewer lines are busy, which says nothing about the speed.
                if start.elapsed() > TIME / 8 {
                    break;
                }
            }
        }
    }
    let done = count.done.load(Ordering::Relaxed);
    if done == 0 {
        bail!("koneksi terlalu lambat untuk diukur dalam {} detik", TIME.as_secs());
    }
    Ok((speed(&seen), done.max(count.sent.load(Ordering::Relaxed))))
}

/// Without the first quarter, in which connections open and speed up.
fn speed(seen: &[(f64, u64)]) -> f64 {
    let end = seen[seen.len() - 1];
    let from = seen.iter().rfind(|s| s.0 <= end.0 / 4.0).unwrap_or(&seen[0]);
    (end.1 - from.1) as f64 / (end.0 - from.0).max(0.001)
}

fn mbps(bytes_per_second: f64) -> String {
    let m = bytes_per_second * 8.0 / 1e6;
    format!("{m:.*} Mbps", if m < 100.0 { 1 } else { 0 })
}

async fn speedtest(c: &Ctx) -> Result<()> {
    static BUSY: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let max = match c.args.as_str() {
        "" => FULL,
        "ringan" => LIGHT,
        _ => bail!("pilihannya `.speedtest`, atau `.speedtest ringan` untuk kuota terbatas"),
    };
    let Ok(_turn) = BUSY.try_lock() else { bail!("speedtest lain sedang berjalan") };
    c.progress("⚡ Mengukur ping…").await;
    let (ms, jitter, place) = ping(&c.app).await?;
    let ping = format!("{ms:.0} ms, jitter {jitter:.0} ms");
    c.say(format!("⚡ Ping {ping}\n⬇️ Mengukur unduhan…")).await?;
    let (down, a) = measure(&c.app, max, false).await?;
    c.say(format!("⚡ Ping {ping}\n⬇️ {}\n⬆️ Mengukur unggahan…", mbps(down))).await?;
    let (up, b) = measure(&c.app, max, true).await?;
    let text = Text::new()
        .title("⚡ Speedtest")
        .field("⬇️ Unduh", mbps(down))
        .field("⬆️ Unggah", mbps(up))
        .field("🏓 Ping", ping)
        .field("Server", format!("Cloudflare {}", place.unwrap_or_default()).trim())
        .field("Data terpakai", fmt_bytes(a + b))
        .when(c.app.config.web_proxy.is_some(), |t| {
            t.hint("Lewat web_proxy, jadi yang terukur adalah kecepatan proxy.")
        });
    c.show(text).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers() {
        // Slow for a second, then 10 per second.
        let seen: Vec<_> = (0..=8u64).map(|t| (t as f64, t.saturating_sub(1) * 10)).collect();
        assert_eq!(speed(&seen), 10.0);
        assert_eq!(speed(&[(0.0, 0), (0.5, 50)]), 100.0);
        assert_eq!(mbps(1_250_000.0), "10.0 Mbps");
        assert_eq!(mbps(125_000_000.0), "1000 Mbps");
        assert_eq!(server_time("cfL4;desc=\"x\", cfReqDur;dur=12.5"), Some(12.5));
        assert_eq!(server_time("x"), None);
    }
}
