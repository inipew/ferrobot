use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use grammers_client::media::{Downloadable, Media, Uploaded};
use grammers_client::message::{InputMessage, Message};
use grammers_client::peer::Peer;
use grammers_client::tl;
use grammers_session::types::PeerId;
use tokio::io::{AsyncRead, AsyncWriteExt, ReadBuf};

use crate::app::App;
use crate::cmd;
use crate::config::Config;
use crate::ctx::{Ctx, split_first};
use crate::plugin::{Command, Plugin};
use crate::util::{esc, fmt_bytes, safe_file_name};

/// Slow enough to stay clear of the edit flood limit.
pub const PROGRESS_EVERY: Duration = Duration::from_secs(5);

pub struct Files;

impl Plugin for Files {
    fn name(&self) -> &'static str {
        "files"
    }
    fn commands(&self) -> Vec<Command> {
        vec![
            cmd!(
                Owner,
                ["dl"],
                "[link] [nama]",
                "Unduh media yang dibalas ke folder downloads. Bisa juga dari link pesan t.me",
                dl
            ),
            cmd!(
                Owner,
                ["ul"],
                "[foto] <path>",
                "Kirim file dari mesin bot ke chat ini. Tambahkan kata foto supaya dikirim sebagai gambar",
                ul
            ),
            cmd!(
                Owner,
                ["ls"],
                "[path]",
                "Tampilkan isi sebuah folder. Bawaannya folder downloads",
                ls
            ),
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
pub fn free_path(dir: &Path, name: &str) -> PathBuf {
    let p = Path::new(name);
    let stem = p.file_stem().unwrap_or_default().to_string_lossy();
    let ext = p.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    std::iter::once(name.to_string())
        .chain((1..).map(|i| format!("{stem} ({i}){ext}")))
        .map(|n| dir.join(n))
        .find(|p| !p.exists())
        .expect("endless iterator")
}

/// A download in progress; the unfinished file disappears if it does not get its final name.
pub struct Part(pub PathBuf);

impl Part {
    pub fn new(c: &Ctx, dir: &Path, name: &str) -> Self {
        Self(dir.join(format!("{name}.{}.part", c.msg.id())))
    }

    /// Gives the finished file its name, chosen only now: another download may have taken one
    /// meanwhile.
    pub fn place(self, dir: &Path, name: &str) -> Result<PathBuf> {
        let path = free_path(dir, name);
        std::fs::rename(&self.0, &path)?;
        Ok(path)
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// `⬇️ name`, amount, share and speed.
pub fn progress(icon: &str, name: &str, done: u64, total: Option<u64>, since: Instant) -> String {
    let speed = fmt_bytes((done as f64 / since.elapsed().as_secs_f64().max(0.001)) as u64);
    let of = total
        .map(|t| format!(" / {} ({}%)", fmt_bytes(t), done.min(t) * 100 / t.max(1)))
        .unwrap_or_default();
    format!("{icon} {}\n{}{of} · {speed}/s", esc(name), fmt_bytes(done))
}

#[derive(Debug, PartialEq)]
enum Place {
    Name(String),
    Channel(i64),
}

/// `https://t.me/name/12`, `t.me/c/1234/12`, also with a topic in between.
fn parse_link(s: &str) -> Option<(Place, i32)> {
    let s = s.strip_prefix("https://").or_else(|| s.strip_prefix("http://")).unwrap_or(s);
    let path = s.strip_prefix("t.me/").or_else(|| s.strip_prefix("telegram.me/"))?;
    let path = path.split(['?', '#']).next()?.trim_end_matches('/');
    let parts: Vec<_> = path.split('/').collect();
    let id = parts.last()?.parse().ok().filter(|n| *n > 0)?;
    match parts[..] {
        ["c", chat, _] | ["c", chat, _, _] => Some((Place::Channel(chat.parse().ok()?), id)),
        ["c", ..] | ["s", ..] => None,
        [name, _] | [name, _, _] => Some((Place::Name(name.into()), id)),
        _ => None,
    }
}

async fn linked(c: &Ctx, place: Place, id: i32) -> Result<Message> {
    let chat = match place {
        Place::Channel(n) => {
            c.app.known_peer(PeerId::channel(n).context("link tidak valid")?).await?
        }
        Place::Name(n) => c.app.by_username(&n).await?.1,
    };
    let found = c.app.client.get_messages_by_id(chat, &[id]).await?;
    found.into_iter().next().flatten().context("pesan di link itu tidak ditemukan")
}

/// Whether the chat's owner turned on "restrict saving content".
fn protected(m: &Message) -> bool {
    let message = matches!(&m.raw, tl::enums::Message::Message(r) if r.noforwards);
    let chat = match m.peer() {
        Some(Peer::Channel(x)) => x.raw.noforwards,
        Some(Peer::Group(g)) => match &g.raw {
            tl::enums::Chat::Chat(x) => x.noforwards,
            tl::enums::Chat::Channel(x) => x.noforwards,
            _ => false,
        },
        _ => false,
    };
    message || chat
}

/// Refuses content that its owner does not want to be saved.
pub fn may_save(app: &App, m: &Message) -> Result<()> {
    if protected(m) && !app.is_mine(m) {
        bail!("pemilik chat itu melarang isinya disimpan");
    }
    Ok(())
}

/// Downloads into memory.
pub async fn fetch<D: Downloadable>(c: &Ctx, media: &D, max: usize) -> Result<Vec<u8>> {
    let mut out = vec![];
    let mut it = c.app.client.iter_download(media);
    while let Some(chunk) = it.next().await? {
        out.extend(chunk);
        if out.len() > max {
            bail!("file terlalu besar, maksimal {}", fmt_bytes(max as u64));
        }
    }
    Ok(out)
}

/// Uploads from memory.
pub async fn put(c: &Ctx, bytes: &[u8], name: &str) -> Result<Uploaded> {
    let mut input = bytes;
    Ok(c.app.client.upload_stream(&mut input, bytes.len(), name.into()).await?)
}

async fn dl(c: &Ctx) -> Result<()> {
    let (first, rest) = split_first(&c.args);
    let (m, wanted) = match parse_link(first) {
        Some((place, id)) => (linked(c, place, id).await?, rest),
        None => (c.need_reply().await?, c.args.as_str()),
    };
    may_save(&c.app, &m)?;
    let media = m.media().context("pesan itu tidak punya media")?;
    let (default, total) =
        describe(&media, m.id()).context("jenis media itu tidak bisa diunduh")?;
    let name = safe_file_name(if wanted.is_empty() { &default } else { wanted });
    let dir = c.app.config.downloads_dir();
    tokio::fs::create_dir_all(&dir).await?;
    let part = Part::new(c, &dir, &name);
    let done = save(c, &media, &part.0, &name, total).await?;
    let path = part.place(&dir, &name)?;
    c.say(format!("✅ <code>{}</code>\n{}", esc(&path.display().to_string()), fmt_bytes(done)))
        .await
}

/// Downloads to a file and shows the progress. Returns the size.
pub async fn save(
    c: &Ctx,
    media: &Media,
    path: &Path,
    name: &str,
    total: Option<u64>,
) -> Result<u64> {
    c.say(format!("⬇️ {}", esc(name))).await?;
    let mut file = tokio::fs::File::create(path).await?;
    let mut it = c.app.client.iter_download(media);
    let (mut done, start, mut shown) = (0u64, Instant::now(), Instant::now());
    while let Some(chunk) = it.next().await? {
        file.write_all(&chunk).await?;
        done += chunk.len() as u64;
        if shown.elapsed() > PROGRESS_EVERY {
            shown = Instant::now();
            // Progress is cosmetic: a failed edit must not end the download.
            let _ = c.say(progress("⬇️", name, done, total, start)).await;
        }
    }
    file.flush().await?;
    Ok(done)
}

const SCRATCH: &str = ".tmp-";

/// Removes what a crash or a power cut left behind. Only at the start, before anything uses them.
pub fn sweep(config: &Config) {
    for dir in [config.data_dir.clone(), config.downloads_dir(), config.data_dir.join("bin")] {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            // The second form is that of versions before 0.16.
            let ours = name.strip_prefix(SCRATCH).or(name.strip_prefix("tmp-"));
            let ours = ours.is_some_and(|n| n.chars().all(|c| c.is_ascii_hexdigit() || c == '-'));
            if ours && e.file_type().is_ok_and(|t| t.is_dir()) {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    }
}

/// A folder that disappears again, whatever happens in between.
pub struct Scratch(pub PathBuf);

impl Scratch {
    pub fn new(c: &Ctx) -> Result<Self> {
        Self::inside(&c.app.config.data_dir)
    }

    /// In a folder other than that of the data, which may be on another disk.
    pub fn inside(dir: &Path) -> Result<Self> {
        let dir = dir.join(format!("{SCRATCH}{:016x}", fastrand::u64(..)));
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Counts what passes through, to show upload progress.
struct Counted<R> {
    inner: R,
    count: Arc<AtomicU64>,
}

impl<R: AsyncRead + Unpin> AsyncRead for Counted<R> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let r = Pin::new(&mut self.inner).poll_read(cx, buf);
        self.count.fetch_add((buf.filled().len() - before) as u64, Ordering::Relaxed);
        r
    }
}

/// Whether a file (its canonical path) is a login: to this account, the helper bot, or websites.
pub fn is_secret(app: &App, real: &Path) -> bool {
    let known = [app.config.session_file(), app.config.cookies_file()];
    if known.iter().any(|s| s.canonicalize().is_ok_and(|s| s == real)) {
        return true;
    }
    // Also their temporary files, and one session for each helper bot.
    let name = real.file_name().unwrap_or_default().to_string_lossy();
    let login = ["session.", "ytdlp-cookies.", "assistant-"].iter().any(|p| name.starts_with(p));
    login && app.config.data_dir.canonicalize().is_ok_and(|d| real.parent() == Some(&d))
}

async fn ul(c: &Ctx) -> Result<()> {
    let (photo, arg) = match split_first(&c.args) {
        ("foto", rest) if !rest.is_empty() => (true, rest),
        _ => (false, c.args.as_str()),
    };
    if arg.is_empty() {
        bail!("filenya belum disebut. Contoh: `.ul downloads/foto.jpg`");
    }
    let path = Path::new(arg);
    let meta = tokio::fs::metadata(path).await.with_context(|| arg.to_string())?;
    if !meta.is_file() {
        bail!("itu bukan file");
    }
    if is_secret(&c.app, &tokio::fs::canonicalize(path).await?) {
        bail!("file itu tidak boleh dikirim, karena bisa dipakai untuk masuk ke akunmu");
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let up = upload(c, path, &name).await?;
    let msg = InputMessage::new().text("");
    let msg = if photo { msg.photo(up) } else { msg.document(up) };
    c.answer(msg).await
}

/// Uploads a file and shows the progress.
pub async fn upload(c: &Ctx, path: &Path, name: &str) -> Result<Uploaded> {
    let (total, start) = (tokio::fs::metadata(path).await?.len(), Instant::now());
    c.say(format!("⬆️ {} ({})", esc(name), fmt_bytes(total))).await?;

    let count = Arc::new(AtomicU64::new(0));
    let mut input = Counted { inner: tokio::fs::File::open(path).await?, count: count.clone() };
    let mut work =
        std::pin::pin!(c.app.client.upload_stream(&mut input, total as usize, name.to_string()));
    loop {
        tokio::select! {
            r = &mut work => return Ok(r?),
            _ = tokio::time::sleep(PROGRESS_EVERY) => {
                let done = count.load(Ordering::Relaxed);
                let _ = c.say(progress("⬆️", name, done, Some(total), start)).await;
            }
        }
    }
}

async fn ls(c: &Ctx) -> Result<()> {
    let default = c.app.config.downloads_dir();
    let dir = if c.args.is_empty() { default.as_path() } else { Path::new(&c.args) };
    let mut rd = tokio::fs::read_dir(dir).await.with_context(|| dir.display().to_string())?;
    let mut items = vec![];
    while let Some(e) = rd.next_entry().await? {
        let name = e.file_name().to_string_lossy().into_owned();
        // A broken link has no details but is still worth listing.
        let meta = tokio::fs::metadata(e.path()).await.ok();
        let is_dir = meta.as_ref().is_some_and(|m| m.is_dir());
        items.push((!is_dir, name, meta.map_or(0, |m| m.len())));
    }
    items.sort();
    let mut out = format!("<b>{}</b>", esc(&dir.display().to_string()));
    if items.is_empty() {
        out += "\n(kosong)";
    }
    for (is_file, name, size) in items {
        out += &if is_file {
            format!("\n📄 <code>{}</code> {}", esc(&name), fmt_bytes(size))
        } else {
            format!("\n📁 <code>{}</code>", esc(&name))
        };
    }
    c.say(out).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        let name = |n: &str, id| Some((Place::Name(n.into()), id));
        assert_eq!(parse_link("https://t.me/durov/12"), name("durov", 12));
        assert_eq!(parse_link("t.me/grup/3/45?single"), name("grup", 45));
        assert_eq!(parse_link("https://t.me/c/123/45"), Some((Place::Channel(123), 45)));
        assert_eq!(parse_link("https://t.me/c/123/4/56"), Some((Place::Channel(123), 56)));
        for bad in
            ["t.me/durov", "https://t.me/c/123", "https://x.com/a/1", "foto.jpg", "", "t.me/s/a"]
        {
            assert_eq!(parse_link(bad), None, "{bad}");
        }
    }

    #[test]
    fn leftovers_are_swept() {
        let d = tempfile::tempdir().unwrap();
        let mut config: Config = toml::from_str("api_id = 1\napi_hash = 'x'").unwrap();
        config.data_dir = d.path().into();
        let left = Scratch::inside(&config.downloads_dir()).unwrap();
        for n in ["tmp-12-ab", ".tmp-ff", "tmp-foto", "scripts"] {
            std::fs::create_dir(d.path().join(n)).unwrap();
        }
        sweep(&config);
        assert!(!left.0.exists() && !d.path().join("tmp-12-ab").exists());
        assert!(!d.path().join(".tmp-ff").exists());
        assert!(d.path().join("tmp-foto").exists() && d.path().join("scripts").exists());
    }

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
