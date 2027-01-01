use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command as Process;

use crate::cmd;
use crate::ctx::Ctx;
use crate::plugin::{Command, Plugin};
use crate::util::{esc, lock};

/// Output kept per stream; the rest is read and dropped so that the process does not block.
const MAX_OUTPUT: usize = 512 * 1024;
/// Slow enough to stay clear of the edit flood limit.
const LIVE_EVERY: Duration = Duration::from_secs(4);
const LIVE_CHARS: usize = 2500;

pub struct Shell;

impl Plugin for Shell {
    fn name(&self) -> &'static str {
        "shell"
    }
    fn commands(&self) -> Vec<Command> {
        vec![cmd!(
            Owner,
            ["sh", "exec"],
            "<perintah>",
            "Jalankan perintah shell di mesin bot. Perlu enable_shell di config.toml",
            sh
        )]
    }
}

struct Finished {
    stdout: String,
    stderr: String,
    /// `None` when it hit the time limit or died from a signal.
    code: Option<i32>,
    timed_out: bool,
}

type Buffer = Arc<Mutex<Vec<u8>>>;

fn text(b: &Buffer) -> String {
    let b = lock(b);
    String::from_utf8_lossy(&b).trim_end().to_string()
}

async fn drain(mut r: impl AsyncRead + Unpin, into: Buffer) {
    let mut buf = [0u8; 8192];
    while let Ok(n @ 1..) = r.read(&mut buf).await {
        let mut kept = lock(&into);
        let room = MAX_OUTPUT.saturating_sub(kept.len());
        kept.extend_from_slice(&buf[..n.min(room)]);
    }
}

/// Ends the shell and everything it started, also when the command is cancelled half-way.
pub struct Group(#[cfg_attr(not(unix), allow(dead_code))] pub Option<u32>);

impl Drop for Group {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(pid) = self.0 {
            // SAFETY: plain syscall on the process group created in `run`.
            unsafe { libc::kill(-(pid as i32), libc::SIGKILL) };
        }
    }
}

async fn run(line: &str, limit: Duration, stdout: Buffer, stderr: Buffer) -> Result<Finished> {
    let mut p = if cfg!(windows) {
        let mut p = Process::new("cmd");
        p.args(["/C", line]);
        p
    } else {
        let mut p = Process::new("sh");
        p.args(["-c", line]);
        p
    };
    p.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    #[cfg(unix)]
    p.process_group(0);
    let mut child = p.spawn().context("tidak bisa menjalankan shell")?;
    let group = Group(child.id());
    let out = tokio::spawn(drain(child.stdout.take().context("stdout")?, stdout.clone()));
    let err = tokio::spawn(drain(child.stderr.take().context("stderr")?, stderr.clone()));

    let status = tokio::time::timeout(limit, child.wait()).await;
    let timed_out = status.is_err();
    // Also after a normal exit: a leftover background job would keep the pipes open forever.
    drop(group);
    if timed_out {
        let _ = child.kill().await;
    }
    out.await?;
    err.await?;
    Ok(Finished {
        stdout: text(&stdout),
        stderr: text(&stderr),
        code: status.ok().transpose()?.and_then(|s| s.code()),
        timed_out,
    })
}

/// The end of the output so far, short enough for one message.
fn tail(s: &str) -> String {
    let n = s.chars().count();
    if n <= LIVE_CHARS {
        return s.to_string();
    }
    let end: String = s.chars().skip(n - LIVE_CHARS).collect();
    // Starts at a full line where possible.
    let from = end.find('\n').map_or(0, |i| i + 1);
    format!("…\n{}", &end[from..])
}

async fn sh(c: &Ctx) -> Result<()> {
    let cfg = &c.app.config;
    if !cfg.enable_shell {
        bail!(
            "shell sedang dimatikan. Tulis enable_shell = true di config.toml, lalu mulai ulang bot"
        );
    }
    if c.args.is_empty() {
        bail!("perintahnya belum ditulis. Contoh: `.sh uptime`");
    }
    let head = format!("<pre>$ {}</pre>", esc(&c.args));
    c.say(format!("{head}\n⏳")).await?;
    let t = Instant::now();
    let (stdout, stderr) = (Buffer::default(), Buffer::default());
    let limit = Duration::from_secs(cfg.shell_timeout_secs);
    let mut work = std::pin::pin!(run(&c.args, limit, stdout.clone(), stderr.clone()));
    let mut shown = String::new();
    let f = loop {
        tokio::select! {
            f = &mut work => break f?,
            _ = tokio::time::sleep(LIVE_EVERY) => {
                let now = tail(&format!("{}\n{}", text(&stdout), text(&stderr)));
                if now != shown && !now.trim().is_empty() {
                    let secs = t.elapsed().as_secs();
                    // Only a preview: a failed edit must not end the command.
                    let _ = c.say(format!("{head}\n<pre>{}</pre>\n⏳ {secs}s", esc(now.trim()))).await;
                    shown = now;
                }
            }
        }
    };
    let mut out = head;
    if !f.stdout.is_empty() {
        out += &format!("\n<pre>{}</pre>", esc(&f.stdout));
    }
    if !f.stderr.is_empty() {
        out += &format!("\n<b>stderr</b>\n<pre>{}</pre>", esc(&f.stderr));
    }
    let status = match (f.timed_out, f.code) {
        (true, _) => format!("⏱ dihentikan setelah {} detik", cfg.shell_timeout_secs),
        (_, Some(0)) => "✅".into(),
        (_, Some(n)) => format!("❌ exit {n}"),
        _ => "❌ dihentikan sinyal".into(),
    };
    out += &format!("\n{status} · {:.1}s", t.elapsed().as_secs_f64());
    c.say(out).await
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    async fn go(line: &str, limit: Duration) -> Finished {
        run(line, limit, Buffer::default(), Buffer::default()).await.unwrap()
    }

    #[test]
    fn live_preview_is_short() {
        assert_eq!(tail("a"), "a");
        let long: String = (0..2000).map(|i| format!("line {i}\n")).collect();
        let t = tail(&long);
        assert!(t.starts_with("…\nline ") && t.ends_with("line 1999\n"));
        assert!(t.chars().count() <= LIVE_CHARS + 2);
    }

    #[tokio::test]
    async fn cancelling_ends_the_processes() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("alive");
        let line = format!("(sleep 1; touch {}) & wait", file.display());
        let work = run(&line, Duration::from_secs(9), Buffer::default(), Buffer::default());
        assert!(tokio::time::timeout(Duration::from_millis(300), work).await.is_err());
        tokio::time::sleep(Duration::from_millis(1200)).await;
        assert!(!file.exists());
    }

    #[tokio::test]
    async fn captures_output_and_status() {
        let f = go("echo a; echo b >&2; exit 3", Duration::from_secs(5)).await;
        assert_eq!((f.stdout.as_str(), f.stderr.as_str(), f.code), ("a", "b", Some(3)));
    }

    #[tokio::test]
    async fn timeout_ends_the_whole_group() {
        let t = Instant::now();
        let f = go("echo hi; sleep 30 | sleep 30", Duration::from_millis(300)).await;
        assert!(f.timed_out && f.stdout == "hi");
        assert!(t.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn background_job_and_huge_output_do_not_hang() {
        let t = Instant::now();
        let f =
            go("sleep 30 & head -c 3000000 /dev/zero | tr '\\0' x", Duration::from_secs(10)).await;
        assert_eq!(f.stdout.len(), MAX_OUTPUT);
        assert!(t.elapsed() < Duration::from_secs(5));
    }
}
