use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use grammers_client::media::{Attribute, Media};
use grammers_client::message::InputMessage;
use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command as Process;

use super::clips::send_video;
use super::files::{PROGRESS_EVERY, Scratch, progress, upload};
use super::shell::Group;
use crate::cmd;
use crate::ctx::{Ctx, split_first};
use crate::plugin::{Command, Plugin};
use crate::process;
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
                "Unduh video dari YouTube atau ratusan situs lain, lalu kirim ke sini. Resolusinya paling tinggi 720p, kecuali kamu sebut sendiri",
                video
            ),
            cmd!(
                Owner,
                ["song", "lagu"],
                "<link atau judul>",
                "Unduh suara dari sebuah video sebagai MP3",
                song
            ),
            cmd!(Owner, ["yts"], "<judul>", "Cari video di YouTube", search),
            cmd!(
                Owner,
                ["ytcookies"],
                "[semua|hapus]",
                "Pasang file cookies.txt yang dibalas, untuk situs yang minta login. Hanya cookie YouTube dan Google yang disimpan, kecuali kamu menambahkan kata semua. Pesan filenya dihapus setelah tersimpan",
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

fn missing(c: &Ctx, e: std::io::Error) -> anyhow::Error {
    process::explain(&c.app.config.ytdlp, e)
}

/// The part of the error output that helps.
fn complaint(stderr: &str) -> String {
    let line = stderr.lines().rev().find(|l| l.starts_with("ERROR")).or(stderr.lines().last());
    let line = line.unwrap_or("tanpa pesan").trim_start_matches("ERROR:").trim();
    let mut out = truncate(line, 300);
    let lower = line.to_lowercase();
    if ["cookies", "sign in", "log in", "login"].iter().any(|w| lower.contains(w)) {
        out += "\n\nSitus itu minta login. Balas file cookies.txt dengan `.ytcookies`, caranya ada di README.";
    }
    out
}

/// Picks the usable lines of a cookies.txt (Netscape format): seven columns separated by tabs.
/// Returns the new file and how many cookies each site has.
fn read_cookies(text: &str, all: bool) -> Result<(String, BTreeMap<String, usize>)> {
    let known = |site: &str| {
        ["youtube.com", "google.com"]
            .iter()
            .any(|d| site == *d || site.strip_suffix(d).is_some_and(|rest| rest.ends_with('.')))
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
        bail!(
            "tidak ada cookie YouTube atau Google di file itu. Untuk situs lain, pakai `.ytcookies semua`"
        );
    }
    Ok((out, sites))
}

fn describe_cookies(sites: &BTreeMap<String, usize>) -> Text {
    let list = sites.iter().take(15).map(|(s, n)| format!("{s} ({n})"));
    let more = sites.len().saturating_sub(15);
    Text::new().items(list).when(more > 0, |t| t.line(format!("…dan {more} situs lagi")))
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
        _ => bail!("pilihannya `.ytcookies`, `.ytcookies semua`, atau `.ytcookies hapus`"),
    };
    let Some(m) = c.reply().await? else {
        let Ok(text) = tokio::fs::read_to_string(&jar).await else {
            bail!(
                "belum ada cookies. Balas file cookies.txt dengan `.ytcookies` untuk memasangnya"
            );
        };
        let (_, sites) = read_cookies(&text, true)?;
        // Names of sites only, never the cookies.
        let text =
            Text::new().title("🍪 Cookies terpasang").line(raw(describe_cookies(&sites).html()));
        return c.show(text).await;
    };
    if !c.app.is_mine(&m) || m.forward_header().is_some() {
        bail!("file cookies harus kiriman kamu sendiri");
    }
    let Some(Media::Document(doc)) = m.media() else {
        bail!("balas pesan yang berisi file cookies.txt")
    };
    let bytes = super::files::fetch(c, &doc, 2 * 1024 * 1024).await?;
    let (file, sites) = read_cookies(&String::from_utf8_lossy(&bytes), all)?;
    write_private(&jar, file.as_bytes())?;
    // It is a login: the copy in the chat should not stay.
    let deleted = m.delete().await;
    let text = Text::new()
        .title("🍪 Cookies tersimpan")
        .line(raw(describe_cookies(&sites).html()))
        .when(deleted.is_err(), |t| t.hint("Pesan filenya gagal dihapus. Tolong hapus sendiri."));
    c.show(text).await
}

struct Found {
    path: PathBuf,
    title: String,
    by: Option<String>,
    duration: f64,
    url: Option<String>,
}

/// What yt-dlp prints about a finished download. Sites leave out what they do not know.
#[derive(Deserialize)]
struct Info {
    filepath: PathBuf,
    title: Option<String>,
    uploader: Option<String>,
    duration: Option<f64>,
    webpage_url: Option<String>,
}

impl From<Info> for Found {
    fn from(i: Info) -> Self {
        let filled = |s: Option<String>| s.filter(|s| !s.is_empty());
        Self {
            path: i.filepath,
            title: filled(i.title).unwrap_or_else(|| "Tanpa judul".into()),
            by: filled(i.uploader),
            duration: i.duration.unwrap_or(0.0),
            url: i.webpage_url.filter(|u| u.starts_with("http")),
        }
    }
}

/// A search result. Removed and private videos have no title.
#[derive(Deserialize)]
struct Hit {
    title: Option<String>,
    uploader: Option<String>,
    /// Not there for a live stream.
    duration: Option<f64>,
    url: Option<String>,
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
        .map_err(|e| missing(c, e))?;
    let _group = Group(child.id());
    let mut lines = BufReader::new(child.stdout.take().context("stdout")?).lines();
    let errors = process::collect(child.stderr.take().context("stderr")?);
    let work = async {
        let (start, mut shown, mut found) = (Instant::now(), Instant::now(), None);
        while let Some(line) = lines.next_line().await? {
            if let Some(json) = line.strip_prefix("I ") {
                let info: Info =
                    serde_json::from_str(json).context("jawaban yt-dlp tidak dikenali")?;
                found = Some(Found::from(info));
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
        bail!("yt-dlp: {}", complaint(&String::from_utf8_lossy(&errors.await.unwrap_or_default())));
    }
    // It ends without an error when a file is over the limit.
    let found = found.context("tidak ada yang terunduh, mungkin karena filenya terlalu besar")?;
    // yt-dlp answers with an absolute path, while `dir` is usually relative or behind a symlink.
    let (real, inside) =
        (tokio::fs::canonicalize(&found.path).await, tokio::fs::canonicalize(dir).await?);
    if !real
        .with_context(|| format!("file hasil tidak ada: {}", found.path.display()))?
        .starts_with(&inside)
    {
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
        bail!(
            "link atau judulnya belum ditulis. Contoh: `.yt https://youtu.be/…`, atau `.yt 480 judul videonya`"
        );
    }
    c.progress("🔎 Mencari…").await;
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
        bail!("link atau judulnya belum ditulis. Contoh: `.song judul lagunya`");
    }
    c.progress("🔎 Mencari…").await;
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
    c.answer(msg.attribute(sound)).await
}

/// One result per line. One that cannot be read must not take the others with it.
fn read_hits(out: &str) -> Vec<Hit> {
    let read = |line: &str| {
        serde_json::from_str(line)
            .inspect_err(|e| tracing::warn!("hasil pencarian yt-dlp dilewati: {e}"))
            .ok()
    };
    out.lines().filter_map(read).collect()
}

async fn search(c: &Ctx) -> Result<()> {
    if c.args.is_empty() {
        bail!("judulnya belum ditulis. Contoh: `.yts belajar rust`");
    }
    c.progress("🔎 Mencari…").await;
    let mut p = base(c);
    p.args(["--flat-playlist", "--print", "%(.{title,uploader,duration,url})j", "--"])
        .arg(format!("ytsearch6:{}", c.args));
    let out = process::run(&mut p, Duration::from_secs(60)).await?;
    if !out.status.success() {
        bail!("yt-dlp: {}", complaint(&String::from_utf8_lossy(&out.stderr)));
    }
    let mut text = Text::new().title(format!("🔎 {}", truncate(&c.args, 100)));
    let mut n = 0;
    for hit in read_hits(&String::from_utf8_lossy(&out.stdout)) {
        let (Some(title), Some(url)) = (&hit.title, &hit.url) else { continue };
        n += 1;
        let time = hit.duration.map(|d| fmt_duration(Duration::from_secs_f64(d.max(0.0))));
        let by = hit.uploader.as_deref().unwrap_or("?");
        text = text
            .line(raw(format!("{n}. {}", link(truncate(title, 100), url))))
            .line(format!("    {by} · {}", time.unwrap_or_else(|| "live".into())));
    }
    if n == 0 {
        bail!("tidak ada hasil");
    }
    c.show(text.hint(format!(
        "Unduh: {}yt <link> atau {}song <link>",
        c.app.config.prefix, c.app.config.prefix
    )))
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
        assert!(
            complaint("ERROR: [youtube] x: Sign in to confirm you're not a bot")
                .contains(".ytcookies")
        );
    }

    #[test]
    fn output_lines() {
        assert_eq!(read_progress("P 100 200 NA"), Some((100, Some(200))));
        assert_eq!(read_progress("P 100 NA 250.5"), Some((100, Some(250))));
        assert_eq!(read_progress("P 100 NA NA"), Some((100, None)));
        assert_eq!(read_progress("P NA NA NA"), None);
        assert_eq!(read_progress("lain"), None);
        assert_eq!(
            complaint("WARNING: a\nERROR: [x] Video unavailable\n"),
            "[x] Video unavailable"
        );
    }

    #[test]
    fn unreadable_results_are_skipped() {
        let hits = read_hits(
            "{\"title\": \"a\", \"url\": \"u\"}\nlain\n{\"title\": 5}\n{\"title\": \"b\"}",
        );
        let titles: Vec<_> = hits.iter().map(|h| h.title.as_deref()).collect();
        assert_eq!(titles, [Some("a"), Some("b")]);
    }

    #[test]
    fn details_of_downloads() {
        let read = |s: &str| serde_json::from_str::<Info>(s).map(Found::from);
        let f = read(
            r#"{"filepath": "/x/media.mp4", "title": "", "uploader": null, "duration": 12,
            "webpage_url": "file:///x"}"#,
        )
        .unwrap();
        assert_eq!((f.title.as_str(), f.by, f.duration, f.url), ("Tanpa judul", None, 12.0, None));
        assert!(read(r#"{"title": "a"}"#).is_err());
    }
}
