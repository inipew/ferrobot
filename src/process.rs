//! Programs of the machine, such as ffmpeg.

use std::io::{Error, ErrorKind};
use std::path::Path;
use std::process::{Output, Stdio};
use std::time::Duration;

use anyhow::{Result, anyhow};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::task::JoinHandle;

/// Runs a program to its end, without input. It is killed when the time is up (`TimedOut`) or
/// when nobody waits for it anymore.
pub async fn output(p: &mut Command, limit: Duration) -> std::io::Result<Output> {
    let run = p.stdin(Stdio::null()).kill_on_drop(true).output();
    tokio::time::timeout(limit, run).await.unwrap_or_else(|_| Err(ErrorKind::TimedOut.into()))
}

/// Like [`output`], with errors that tell the user what to do.
pub async fn run(p: &mut Command, limit: Duration) -> Result<Output> {
    let done = output(p, limit).await;
    done.map_err(|e| explain(Path::new(p.as_std().get_program()), e))
}

/// Why a program could not be started or finished.
pub fn explain(program: &Path, e: Error) -> anyhow::Error {
    let name = program.file_name().unwrap_or_default().to_string_lossy();
    match e.kind() {
        ErrorKind::NotFound => {
            anyhow!("{name} belum terpasang di mesin bot. Pasang dengan `.deps pasang`")
        }
        ErrorKind::TimedOut => anyhow!("{name} terlalu lama"),
        _ => anyhow!(e).context(format!("{name} tidak bisa dijalankan")),
    }
}

/// The last thing a program said, which is usually why it failed.
pub fn last_line(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    text.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("tanpa pesan").trim().to_string()
}

/// Reads a stream all the time, or a talkative program would block on a full pipe. Keeps only
/// the start.
pub fn collect(mut from: impl AsyncRead + Unpin + Send + 'static) -> JoinHandle<Vec<u8>> {
    tokio::spawn(async move {
        let mut buf = vec![];
        let _ = (&mut from).take(64 * 1024).read_to_end(&mut buf).await;
        let _ = tokio::io::copy(&mut from, &mut tokio::io::sink()).await;
        buf
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn outcomes() {
        let sh = async |line: &str, ms| {
            run(Command::new("sh").args(["-c", line]), Duration::from_millis(ms)).await
        };
        let done = sh("echo a; echo b >&2; echo >&2; exit 2", 5000).await.unwrap();
        assert!(!done.status.success() && done.stdout == b"a\n");
        assert_eq!(last_line(&done.stderr), "b");
        assert_eq!(sh("sleep 9", 50).await.unwrap_err().to_string(), "sh terlalu lama");
        let gone = run(&mut Command::new("/tidak/ada"), Duration::from_secs(1)).await;
        assert!(gone.unwrap_err().to_string().starts_with("ada belum terpasang"));
    }
}
