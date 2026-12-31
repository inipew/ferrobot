use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command as Process;

use crate::cmd;
use crate::ctx::Ctx;
use crate::plugin::{Command, Plugin};
use crate::util::esc;

/// Output kept per stream; the rest is read and dropped so that the process does not block.
const MAX_OUTPUT: usize = 512 * 1024;

pub struct Shell;

impl Plugin for Shell {
    fn name(&self) -> &'static str {
        "shell"
    }
    fn commands(&self) -> Vec<Command> {
        vec![cmd!(Owner, ["sh", "exec"], "<perintah>", "Jalankan perintah shell (perlu enable_shell)", sh)]
    }
}

struct Finished {
    stdout: String,
    stderr: String,
    /// `None` when it hit the time limit or died from a signal.
    code: Option<i32>,
    timed_out: bool,
}

async fn drain(r: impl AsyncRead + Unpin) -> String {
    let mut r = r;
    let (mut kept, mut buf) = (vec![], [0u8; 8192]);
    while let Ok(n @ 1..) = r.read(&mut buf).await {
        let room = MAX_OUTPUT.saturating_sub(kept.len());
        kept.extend_from_slice(&buf[..n.min(room)]);
    }
    String::from_utf8_lossy(&kept).trim_end().to_string()
}

async fn run(line: &str, limit: Duration) -> Result<Finished> {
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
    // Its own group, so that a timeout also ends whatever the shell started.
    #[cfg(unix)]
    p.process_group(0);
    let mut child = p.spawn().context("tidak bisa menjalankan shell")?;
    let pid = child.id();
    let out = tokio::spawn(drain(child.stdout.take().context("stdout")?));
    let err = tokio::spawn(drain(child.stderr.take().context("stderr")?));

    let status = tokio::time::timeout(limit, child.wait()).await;
    let timed_out = status.is_err();
    // Also after a normal exit: a leftover background job would keep the pipes open forever.
    #[cfg(unix)]
    if let Some(pid) = pid {
        // SAFETY: plain syscall on the process group created above.
        unsafe { libc::kill(-(pid as i32), libc::SIGKILL) };
    }
    #[cfg(not(unix))]
    let _ = pid;
    if timed_out {
        let _ = child.kill().await;
    }
    Ok(Finished {
        stdout: out.await?,
        stderr: err.await?,
        code: status.ok().transpose()?.and_then(|s| s.code()),
        timed_out,
    })
}

async fn sh(c: &Ctx) -> Result<()> {
    let cfg = &c.app.config;
    if !cfg.enable_shell {
        bail!("shell dimatikan. Set enable_shell = true di config.toml lalu restart");
    }
    if c.args.is_empty() {
        bail!("pakai: sh <perintah>");
    }
    let head = format!("<pre>$ {}</pre>", esc(&c.args));
    c.say(format!("{head}\n⏳")).await?;
    let t = Instant::now();
    let f = run(&c.args, Duration::from_secs(cfg.shell_timeout_secs)).await?;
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

    #[tokio::test]
    async fn captures_output_and_status() {
        let f = run("echo a; echo b >&2; exit 3", Duration::from_secs(5)).await.unwrap();
        assert_eq!((f.stdout.as_str(), f.stderr.as_str(), f.code), ("a", "b", Some(3)));
    }

    #[tokio::test]
    async fn timeout_ends_the_whole_group() {
        let t = Instant::now();
        let f = run("echo hi; sleep 30 | sleep 30", Duration::from_millis(300)).await.unwrap();
        assert!(f.timed_out && f.stdout == "hi");
        assert!(t.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn background_job_and_huge_output_do_not_hang() {
        let t = Instant::now();
        let f = run("sleep 30 & head -c 3000000 /dev/zero | tr '\\0' x", Duration::from_secs(10))
            .await
            .unwrap();
        assert_eq!(f.stdout.len(), MAX_OUTPUT);
        assert!(t.elapsed() < Duration::from_secs(5));
    }
}
