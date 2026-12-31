use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use grammers_client::media::Media;
use grammers_client::message::InputMessage;
use tokio::io::AsyncWriteExt;

use crate::cmd;
use crate::ctx::Ctx;
use crate::plugin::{Command, Plugin};
use crate::util::{esc, fmt_bytes, safe_file_name};

pub struct Files;

impl Plugin for Files {
    fn name(&self) -> &'static str {
        "files"
    }
    fn commands(&self) -> Vec<Command> {
        vec![
            cmd!(Owner, ["dl"], "[nama]", "Unduh media yang di-reply ke folder downloads", dl),
            cmd!(Owner, ["ul"], "<path>", "Unggah file dari mesin ini", ul),
        ]
    }
}

pub fn describe(media: &Media, msg_id: i32) -> Option<(String, Option<u64>)> {
    let size = |s: Option<usize>| s.map(|s| s as u64);
    Some(match media {
        Media::Photo(p) => (format!("photo_{msg_id}.jpg"), size(p.size())),
        Media::Document(d) => {
            let name = d.name().filter(|n| !n.is_empty()).map(str::to_string);
            let ext = d.mime_type().and_then(|m| m.rsplit('/').next()).unwrap_or("bin");
            (name.unwrap_or_else(|| format!("file_{msg_id}.{ext}")), size(d.size()))
        }
        Media::Sticker(s) => (format!("sticker_{msg_id}.webp"), size(s.document.size())),
        _ => return None,
    })
}

/// First free name among `a.txt`, `a (1).txt`, `a (2).txt`...
fn free_path(dir: &Path, name: &str) -> PathBuf {
    let p = Path::new(name);
    let stem = p.file_stem().unwrap_or_default().to_string_lossy();
    let ext = p.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    std::iter::once(name.to_string())
        .chain((1..).map(|i| format!("{stem} ({i}){ext}")))
        .map(|n| dir.join(n))
        .find(|p| !p.exists())
        .expect("endless iterator")
}

async fn dl(c: &Ctx) -> Result<()> {
    let m = c.need_reply().await?;
    let media = m.media().context("pesan itu tidak punya media")?;
    let (default, total) = describe(&media, m.id()).context("jenis media itu tidak bisa diunduh")?;
    let name = safe_file_name(if c.args.is_empty() { &default } else { &c.args });
    let dir = c.app.config.downloads_dir();
    tokio::fs::create_dir_all(&dir).await?;
    let path = free_path(&dir, &name);
    let part = path.with_file_name(format!("{name}.{}.part", c.msg.id()));

    c.say(format!("⬇️ {}", esc(&name))).await?;
    let result = async {
        let mut file = tokio::fs::File::create(&part).await?;
        let mut it = c.app.client.iter_download(&media);
        let (mut done, start, mut shown) = (0u64, Instant::now(), Instant::now());
        while let Some(chunk) = it.next().await? {
            file.write_all(&chunk).await?;
            done += chunk.len() as u64;
            // Slow enough to stay clear of the edit flood limit.
            if shown.elapsed() > Duration::from_secs(5) {
                shown = Instant::now();
                let speed = fmt_bytes((done as f64 / start.elapsed().as_secs_f64()) as u64);
                let of = total.map(|t| {
                    format!(" / {} ({}%)", fmt_bytes(t), done * 100 / t.max(1))
                });
                let line = format!(
                    "⬇️ {}\n{}{} · {speed}/s",
                    esc(&name),
                    fmt_bytes(done),
                    of.unwrap_or_default()
                );
                // Progress is cosmetic: a failed edit must not end the download.
                let _ = c.say(line).await;
            }
        }
        file.flush().await?;
        tokio::fs::rename(&part, &path).await?;
        anyhow::Ok(done)
    }
    .await;
    if result.is_err() {
        let _ = tokio::fs::remove_file(&part).await;
    }
    c.say(format!("✅ <code>{}</code>\n{}", esc(&path.display().to_string()), fmt_bytes(result?)))
        .await
}

async fn ul(c: &Ctx) -> Result<()> {
    if c.args.is_empty() {
        bail!("pakai: ul <path>");
    }
    let path = Path::new(&c.args);
    let meta = tokio::fs::metadata(path).await.with_context(|| c.args.clone())?;
    if !meta.is_file() {
        bail!("itu bukan file");
    }
    // The session file is a full login to the account.
    let real = tokio::fs::canonicalize(path).await?;
    if let Ok(session) = tokio::fs::canonicalize(c.app.config.session_file()).await
        && real == session
    {
        bail!("file session tidak boleh dikirim: isinya akses penuh ke akunmu");
    }
    c.say(format!("⬆️ {} ({})", esc(&c.args), fmt_bytes(meta.len()))).await?;
    let up = c.app.client.upload_file(path).await?;
    let msg = InputMessage::new().text("").document(up).reply_to(c.anchor());
    c.app.client.send_message(c.chat().await?, msg).await?;
    c.delete_command().await
}

#[cfg(test)]
mod tests {
    use super::free_path;

    #[test]
    fn never_overwrites() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(free_path(d.path(), "a.txt"), d.path().join("a.txt"));
        std::fs::write(d.path().join("a.txt"), "").unwrap();
        assert_eq!(free_path(d.path(), "a.txt"), d.path().join("a (1).txt"));
        std::fs::write(d.path().join("a (1).txt"), "").unwrap();
        assert_eq!(free_path(d.path(), "a.txt"), d.path().join("a (2).txt"));
    }
}
