use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use grammers_client::media::{Attribute, Media};
use grammers_client::message::InputMessage;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command as Process;

use super::clips::send_video;
use super::files::{PROGRESS_EVERY, Scratch, progress, upload};
use super::shell::Group;
use crate::cmd;
use crate::ctx::{Ctx, split_first};
use crate::plugin::{Command, Plugin};
use crate::ui::{Text, link, raw, truncate};
use crate::util::{esc, fmt_duration, safe_file_name, write_private};

const MAX_RUN: Duration = Duration::from_secs(60 * 60);
const HEIGHTS: [&str; 6] = ["240", "360", "480", "720", "1080", "1440"];

/// YouTube and the many other sites that yt-dlp knows.
pub struct YtDlp;

impl Plugin for YtDlp {
    fn name(&self) -> &'static str {
        "ytdlp"
    }
    fn commands(&self) -> Vec<Command> {
        vec![
            cmd!(
                Owner,
                ["yt", "video"],
                "[720] <link atau judul>",
                "Unduh video dari YouTube dan ratusan situs lain, lalu kirim ke sini. Resolusi maksimal 720p kecuali disebut",
                video
            ),
            cmd!(Owner, ["song", "lagu"], "<link atau judul>", "Unduh suaranya saja sebagai MP3", song),
            cmd!(Owner, ["yts"], "<judul>", "Cari di YouTube", search),
            cmd!(
                Owner,
                ["ytcookies"],
                "[semua|hapus]",
                "Pasang cookies.txt yang di-reply untuk situs yang minta login. Hanya cookie YouTube dan Google yang disimpan, kecuali dengan semua. Pesan filenya dihapus setelah tersimpan",
                cookies
            ),
        ]
    }
}

/// A link stays a link; anything else is searched on YouTube. Never starts with `-`, so it cannot
/// be taken for an option.
fn target(s: &str) -> String {
    let link = s.starts_with("https://") || s.starts_with("http://");
    if link { s.to_string() } else { format!("ytsearch1:{s}") }
}

fn base(c: &Ctx) -> Process {
    let mut p = Process::new(&c.app.config.ytdlp);
    p.args(["--no-warnings", "--no-playlist", "--socket-timeout", "30"]);
    // YouTube needs a JavaScript runtime. Deno is on by default; this also allows Node.
    p.args(["--js-runtimes", "deno", "--js-runtimes", "node"]);
    if let Some(proxy) = &c.app.config.web_proxy {
        p.args(["--proxy", proxy]);
    }
    let jar = c.app.config.cookies_file();
    if jar.exists() {
        // yt-dlp also writes renewed cookies back to this file.
        p.arg("--cookies").arg(jar);
    }
    p.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    // It starts ffmpeg, which has to end together with it.
    #[cfg(unix)]
    p.process_group(0);
    p
}

fn missing(e: std::io::Error) -> anyhow::Error {
    match e.kind() {
        std::io::ErrorKind::NotFound => {
            anyhow!("yt-dlp belum terpasang di mesin bot. Pasang: pip install -U \"yt-dlp[default]\"")
        }
        _ => e.into(),
    }
}

/// The part of the error output that helps.
fn complaint(stderr: &str) -> String {
    let line = stderr.lines().rev().find(|l| l.starts_with("ERROR")).or(stderr.lines().last());
    let line = line.unwrap_or("tanpa pesan").trim_start_matches("ERROR:").trim();
    let mut out = truncate(line, 300);
    let lower = line.to_lowercase();
    if ["cookies", "sign in", "log in", "login"].iter().any(|w| lower.contains(w)) {
        out += "\n\nSitus itu minta login. Pasang cookies: reply .ytcookies ke file cookies.txt, caranya ada di README.";
    }
    out
}

/// Picks the usable lines of a cookies.txt (Netscape format): seven columns separated by tabs.
/// Returns the new file and how many cookies each site has.
fn read_cookies(text: &str, all: bool) -> Result<(String, BTreeMap<String, usize>)> {
    let known = |site: &str| {
        ["youtube.com", "google.com"].iter().any(|d| {
            site == *d || site.strip_suffix(d).is_some_and(|rest| rest.ends_with('.'))
        })
    };
    let (mut out, mut sites) = (String::from("# Netscape HTTP Cookie File\n"), BTreeMap::new());
    let mut any = false;
    // `lines` also removes the carriage returns of Windows, which servers would reject.
    for line in text.lines() {
        // Such a line is a cookie, although it starts like a comment.
        let body = line.strip_prefix("#HttpOnly_").unwrap_or(line);
        if body.starts_with('#') || body.split('\t').count() != 7 {
            continue;
        }
        any = true;
        let site = body.split('\t').next().unwrap_or_default().trim_start_matches('.');
        if all || known(site) {
            out.push_str(line);
            out.push('\n');
            *sites.entry(site.to_string()).or_insert(0) += 1;
        }
    }
    if !any {
        bail!("itu bukan cookies.txt format Netscape. Ekspor dengan ekstensi browser, bukan JSON");
    }
    if sites.is_empty() {
        bail!("tidak ada cookie YouTube atau Google di file itu. Untuk situs lain: ytcookies semua");
    }
    Ok((out, sites))
}

fn describe_cookies(sites: &BTreeMap<String, usize>) -> Text {
    let list = sites.iter().take(15).map(|(s, n)| format!("{s} ({n})"));
    let more = sites.len().saturating_sub(15);
    Text::new()
        .items(list)
        .when(more > 0, |t| t.line(format!("…dan {more} situs lagi")))
}

async fn cookies(c: &Ctx) -> Result<()> {
    let jar = c.app.config.cookies_file();
    let all = match c.args.as_str() {
        "" => false,
        "semua" => true,
        "hapus" => {
            return match tokio::fs::remove_file(&jar).await {
                Ok(()) => c.say("🗑 Cookies dihapus").await,
                Err(_) => bail!("belum ada cookies"),
            };
        }
        _ => bail!("pakai: ytcookies, ytcookies semua, ytcookies hapus"),
    };
    let Some(m) = c.reply().await? else {
        let Ok(text) = tokio::fs::read_to_string(&jar).await else {
            bail!("belum ada cookies. Reply ke file cookies.txt untuk memasangnya");
        };
        let (_, sites) = read_cookies(&text, true)?;
        // Names of sites only, never the cookies.
        let text = Text::new().title("🍪 Cookies terpasang").line(raw(describe_cookies(&sites).html()));
        return c.show(text).await;
    };
    if !c.app.is_mine(&m) || m.forward_header().is_some() {
        bail!("file cookies harus kiriman kamu sendiri");
    }
    let Some(Media::Document(doc)) = m.media() else { bail!("reply ke file cookies.txt") };
    let bytes = super::stickers::fetch(c, &doc, 2 * 1024 * 1024).await?;
    let (file, sites) = read_cookies(&String::from_utf8_lossy(&bytes), all)?;
    write_private(&jar, file.as_bytes())?;
    // It is a login: the copy in the chat should not stay.
    let deleted = m.delete().await;
    let text = Text::new()
        .title("🍪 Cookies tersimpan")
        .line(raw(describe_cookies(&sites).html()))
        .when(deleted.is_err(), |t| t.hint("Pesan filenya gagal dihapus, hapus sendiri ya."));
    c.show(text).await
}

struct Found {
    path: PathBuf,
    title: String,
    by: Option<String>,
    duration: f64,
    url: Option<String>,
}

fn read_info(v: &Value) -> Option<Found> {
    let text = |k: &str| v[k].as_str().filter(|s| !s.is_empty()).map(str::to_string);
    Some(Found {
        path: text("filepath")?.into(),
        title: text("title").unwrap_or_else(|| "Tanpa judul".into()),
        by: text("uploader"),
        duration: v["duration"].as_f64().unwrap_or(0.0),
        url: text("webpage_url").filter(|u| u.starts_with("http")),
    })
}

/// `P <done> <total>`; fields that are not known read `NA`.
fn read_progress(line: &str) -> Option<(u64, Option<u64>)> {
    let mut parts = line.strip_prefix("P ")?.split_whitespace();
    let n = |s: Option<&str>| s?.parse::<f64>().ok().map(|n| n as u64);
    let done = n(parts.next())?;
    let exact = n(parts.next());
    Some((done, exact.or_else(|| n(parts.next()))))
}

async fn fetch(c: &Ctx, dir: &Path, what: &str, options: &[&str]) -> Result<Found> {
    let mut child = base(c)
        .args(options)
        .args(["--max-filesize", "1900M", "--newline", "--progress"])
        .args(["--progress-template", "download:P %(progress.downloaded_bytes)s %(progress.total_bytes)s %(progress.total_bytes_estimate)s"])
        .args(["--print", "after_move:I %(.{filepath,title,uploader,duration,webpage_url})j"])
        .arg("-P")
        .arg(dir)
        .args(["-o", "media.%(ext)s", "--", &target(what)])
        .spawn()
        .map_err(missing)?;
    let _group = Group(child.id());
    let mut lines = BufReader::new(child.stdout.take().context("stdout")?).lines();
    let mut stderr = child.stderr.take().context("stderr")?;
    let errors = tokio::spawn(async move {
        let mut buf = vec![];
        let _ = (&mut stderr).take(64 * 1024).read_to_end(&mut buf).await;
        let _ = tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await;
        String::from_utf8_lossy(&buf).into_owned()
    });
    let work = async {
        let (start, mut shown, mut found) = (Instant::now(), Instant::now(), None);
        while let Some(line) = lines.next_line().await? {
            if let Some(json) = line.strip_prefix("I ") {
                found = serde_json::from_str(json).ok().as_ref().and_then(read_info);
            } else if let Some((done, total)) = read_progress(&line)
                && shown.elapsed() > PROGRESS_EVERY
            {
                shown = Instant::now();
                let _ = c.say(progress("⬇️", &truncate(what, 60), done, total, start)).await;
            }
        }
        anyhow::Ok((child.wait().await?, found))
    };
    let (status, found) =
        tokio::time::timeout(MAX_RUN, work).await.context("unduhan terlalu lama")??;
    if !status.success() {
        bail!("yt-dlp: {}", complaint(&errors.await.unwrap_or_default()));
    }
    // It ends without an error when a file is over the limit.
    let found = found.context("tidak ada yang diunduh; mungkin filenya terlalu besar")?;
    // yt-dlp answers with an absolute path, while `dir` is usually relative or behind a symlink.
    let (real, inside) = (tokio::fs::canonicalize(&found.path).await, tokio::fs::canonicalize(dir).await?);
    if !real.with_context(|| format!("file hasil tidak ada: {}", found.path.display()))?.starts_with(&inside) {
        bail!("yt-dlp menyimpan file di luar folder kerjanya: {}", found.path.display());
    }
    Ok(found)
}

fn caption(f: &Found) -> String {
    let title = truncate(&f.title, 200);
    let head = match &f.url {
        Some(u) => link(title, u).to_string(),
        None => esc(&title),
    };
    match &f.by {
        Some(by) => format!("{head}\n{}", esc(&truncate(by, 100))),
        None => head,
    }
}

async fn video(c: &Ctx) -> Result<()> {
    let (first, rest) = split_first(&c.args);
    let (height, what) = match HEIGHTS.contains(&first.trim_end_matches('p')) && !rest.is_empty() {
        true => (first.trim_end_matches('p'), rest),
        false => ("720", c.args.as_str()),
    };
    if what.is_empty() {
        bail!("pakai: yt <link atau judul>, atau yt 480 <link>");
    }
    c.say("🔎 Mencari…").await?;
    let dir = Scratch::new(c)?;
    // MP4 parts first: they play everywhere and need no conversion.
    let format = format!(
        "bv*[height<={height}][ext=mp4][vcodec^=avc]+ba[ext=m4a]/b[height<={height}][ext=mp4]/bv*[height<={height}]+ba/b[height<={height}]/b"
    );
    let options = ["-f", &format, "--merge-output-format", "mp4"];
    let f = fetch(c, &dir.0, what, &options).await?;
    let name = safe_file_name(&f.title);
    send_video(c, &dir.0, &f.path, &name, false, &caption(&f)).await
}

async fn song(c: &Ctx) -> Result<()> {
    if c.args.is_empty() {
        bail!("pakai: song <link atau judul>");
    }
    c.say("🔎 Mencari…").await?;
    let dir = Scratch::new(c)?;
    let options =
        ["-f", "ba/b", "-x", "--audio-format", "mp3", "--audio-quality", "2", "--embed-metadata"];
    let f = fetch(c, &dir.0, &c.args, &options).await?;
    let up = upload(c, &f.path, &format!("{}.mp3", safe_file_name(&f.title))).await?;
    let sound = Attribute::Audio {
        duration: Duration::from_secs_f64(f.duration.clamp(0.0, 1e6)),
        title: Some(f.title.clone()),
        performer: f.by.clone(),
    };
    let msg = InputMessage::new().html(caption(&f)).document(up).mime_type("audio/mpeg");
    let msg = msg.attribute(sound).reply_to(c.anchor());
    c.app.client.send_message(c.chat().await?, msg).await?;
    c.delete_command().await
}

async fn search(c: &Ctx) -> Result<()> {
    if c.args.is_empty() {
        bail!("pakai: yts <judul>");
    }
    c.say("🔎 Mencari…").await?;
    let run = base(c)
        .args(["--flat-playlist", "--print", "%(.{title,uploader,duration,url})j", "--"])
        .arg(format!("ytsearch6:{}", c.args))
        .output();
    let out = tokio::time::timeout(Duration::from_secs(60), run)
        .await
        .context("pencarian terlalu lama")?
        .map_err(missing)?;
    if !out.status.success() {
        bail!("yt-dlp: {}", complaint(&String::from_utf8_lossy(&out.stderr)));
    }
    let mut text = Text::new().title(format!("🔎 {}", truncate(&c.args, 100)));
    let mut n = 0;
    for v in String::from_utf8_lossy(&out.stdout).lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()) {
        let (Some(title), Some(url)) = (v["title"].as_str(), v["url"].as_str()) else { continue };
        n += 1;
        let time = v["duration"].as_f64().map(|d| fmt_duration(Duration::from_secs_f64(d.max(0.0))));
        let by = v["uploader"].as_str().unwrap_or("?");
        text = text
            .line(raw(format!("{n}. {}", link(truncate(title, 100), url))))
            .line(format!("    {by} · {}", time.unwrap_or_else(|| "live".into())));
    }
    if n == 0 {
        bail!("tidak ada hasil");
    }
    c.show(text.hint(format!("Unduh: {}yt <link> atau {}song <link>", c.app.config.prefix, c.app.config.prefix)))
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_are_never_options() {
        assert_eq!(target("https://youtu.be/x"), "https://youtu.be/x");
        assert_eq!(target("--exec rm"), "ytsearch1:--exec rm");
        assert_eq!(target("file:///etc/passwd"), "ytsearch1:file:///etc/passwd");
    }

    #[test]
    fn cookie_files() {
        let line = |site: &str, name: &str| format!("{site}\tTRUE\t/\tTRUE\t2000000000\t{name}\tx");
        let text = [
            "# Netscape HTTP Cookie File".into(),
            line(".youtube.com", "A"),
            format!("#HttpOnly_{}", line(".google.com", "B")),
            line("accounts.google.com", "C"),
            line(".bank.example", "D"),
            line("notgoogle.com", "E"),
            "# komentar".into(),
        ]
        .join("\r\n");
        let (file, sites) = read_cookies(&text, false).unwrap();
        assert_eq!(file.lines().count(), 4);
        assert!(!file.contains('\r') && !file.contains("bank") && !file.contains("notgoogle"));
        assert_eq!(sites.len(), 3);
        assert_eq!(read_cookies(&text, true).unwrap().1.len(), 5);
        assert!(read_cookies("[{\"domain\": \"x\"}]", true).is_err());
        assert!(read_cookies(&line("a.b", "x"), false).is_err());
        assert!(complaint("ERROR: [youtube] x: Sign in to confirm you're not a bot").contains(".ytcookies"));
    }

    #[test]
    fn output_lines() {
        assert_eq!(read_progress("P 100 200 NA"), Some((100, Some(200))));
        assert_eq!(read_progress("P 100 NA 250.5"), Some((100, Some(250))));
        assert_eq!(read_progress("P 100 NA NA"), Some((100, None)));
        assert_eq!(read_progress("P NA NA NA"), None);
        assert_eq!(read_progress("lain"), None);
        assert_eq!(complaint("WARNING: a\nERROR: [x] Video unavailable\n"), "[x] Video unavailable");
        assert!(read_info(&serde_json::json!({"title": "a"})).is_none());
    }
}
