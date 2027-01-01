use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::Result;
use grammers_client::tl;
use grammers_session::types::PeerRef;
use tokio::process::Command as Process;

use super::{backup, deps};
use crate::app::{App, LOG};
use crate::ctx::Ctx;
use crate::plugin::{ActionFn, Answer, Command, Plugin, Press};
use crate::ui::{Button, Keyboard, Text, View, prose};
use crate::util::{fmt_bytes, fmt_duration};
use crate::{action, cmd, process};

/// yt-dlp older than this often no longer works with YouTube.
pub const YTDLP_DAYS: i64 = 60;
const LOW_DISK: u64 = 500 * 1024 * 1024;

/// Whether everything the bot relies on is there and works.
pub struct Status;

impl Plugin for Status {
    fn name(&self) -> &'static str {
        "status"
    }
    fn commands(&self) -> Vec<Command> {
        vec![cmd!(
            Owner,
            ["status"],
            "",
            "Periksa koneksi, mesin, program pendukung, cookies, dan backup, lalu sebutkan apa yang perlu dibenahi",
            status
        )]
    }
    fn actions(&self) -> Vec<(&'static str, ActionFn)> {
        vec![action!("status", press)]
    }
}

/// A value from a file like /proc/meminfo, in bytes.
pub fn proc_bytes(file: &str, key: &str) -> Option<u64> {
    let text = std::fs::read_to_string(file).ok()?;
    let line = text.lines().find(|l| l.starts_with(key))?;
    line.split_whitespace().nth(1)?.parse::<u64>().ok().map(|kib| kib * 1024)
}

pub fn load() -> Option<String> {
    let l = std::fs::read_to_string("/proc/loadavg").ok()?;
    Some(l.split_whitespace().take(3).collect::<Vec<_>>().join(" "))
}

/// Free for us, and total, on the disk that holds `path`.
#[cfg(unix)]
#[allow(clippy::unnecessary_cast)] // The types differ between systems.
pub fn disk(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut s = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: the path ends with a zero byte, and `s` is only read after success.
    let s = unsafe {
        if libc::statvfs(path.as_ptr(), s.as_mut_ptr()) != 0 {
            return None;
        }
        s.assume_init()
    };
    let unit = s.f_frsize as u64;
    Some((s.f_bavail as u64 * unit, s.f_blocks as u64 * unit))
}

#[cfg(not(unix))]
pub fn disk(_: &Path) -> Option<(u64, u64)> {
    None
}

/// Size of everything below a folder. Links are not followed.
fn size_of(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    entries
        .flatten()
        .filter_map(|e| {
            let kind = e.file_type().ok()?;
            Some(if kind.is_dir() { size_of(&e.path()) } else { e.metadata().ok()?.len() })
        })
        .sum()
}

/// The first thing that looks like `1.2` or `2026.12.12` in the first line.
pub fn version(output: &str) -> Option<&str> {
    output.lines().next()?.split(|c: char| c.is_whitespace() || c == '-').find_map(|w| {
        let w = w.trim_start_matches(['v', 'n']);
        let ok = w.starts_with(|c: char| c.is_ascii_digit()) && w.contains('.');
        ok.then_some(w)
    })
}

/// `(major, minor)`
pub fn numbers(v: &str) -> (u32, u32) {
    let mut p = v.split('.').map(|x| x.parse().unwrap_or(0));
    (p.next().unwrap_or(0), p.next().unwrap_or(0))
}

pub enum Tool {
    Missing,
    /// Installed, but it does not run.
    Broken,
    /// What it printed.
    Works(String),
}

pub async fn run(program: &Path, arg: &str) -> Tool {
    match process::output(Process::new(program).arg(arg), Duration::from_secs(15)).await {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Tool::Missing,
        Ok(o) if o.status.success() => Tool::Works(String::from_utf8_lossy(&o.stdout).into_owned()),
        _ => Tool::Broken,
    }
}

/// Days since the release that a yt-dlp version names.
pub fn age(v: &str, now: &jiff::Zoned) -> Option<i64> {
    let p: Vec<i16> = v.split('.').take(3).map(|x| x.parse().ok()).collect::<Option<_>>()?;
    let [y, m, d] = p[..] else { return None };
    let day = jiff::civil::Date::new(y, m.try_into().ok()?, d.try_into().ok()?).ok()?;
    Some((now.date() - day).get_days() as i64)
}

/// Whether a cookies.txt has a YouTube login, and whether that is still valid by its own date.
/// YouTube may have ended it earlier; only a download can tell.
fn youtube_login(text: &str, now: i64) -> Option<bool> {
    let expires = text.lines().filter_map(|l| {
        let f: Vec<_> = l.strip_prefix("#HttpOnly_").unwrap_or(l).split('\t').collect();
        let here = f.len() == 7 && f[0].ends_with("youtube.com") && f[5] == "LOGIN_INFO";
        here.then(|| f[4].parse::<i64>().unwrap_or(0))
    });
    // 0: until the browser closes.
    expires.max().map(|t| t == 0 || t > now)
}

/// Results, and what to do about the bad ones.
struct Report {
    text: Text,
    todo: Vec<String>,
}

impl Report {
    fn row(mut self, state: State, label: &str, value: impl Into<String>, todo: &str) -> Self {
        let icon = match state {
            State::Good => "✅",
            State::Bad => "⚠️",
            State::Off => "▫️",
        };
        self.text = self.text.field(&format!("{icon} {label}"), value.into());
        if state == State::Bad {
            self.todo.push(todo.into());
        }
        self
    }
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    Good,
    Bad,
    /// Optional and not in use.
    Off,
}
use State::{Bad, Good, Off};

fn simple(r: Report, label: &str, tool: &Tool, need: &str) -> Report {
    match tool {
        Tool::Works(o) => r.row(Good, label, version(o).unwrap_or("terpasang"), ""),
        Tool::Missing => r.row(Off, label, format!("belum terpasang ({need})"), ""),
        Tool::Broken => r.row(
            Bad,
            label,
            "tidak bisa dijalankan",
            &format!("Pasang ulang {label} dengan `.deps pasang`"),
        ),
    }
}

async fn report(app: &App) -> Result<View> {
    let ping = async {
        let start = Instant::now();
        let asked = app.client.invoke(&tl::functions::help::GetNearestDc {});
        let rpc = tokio::time::timeout(Duration::from_secs(10), asked).await;
        matches!(rpc, Ok(Ok(_))).then(|| start.elapsed().as_millis())
    };
    let at = |s: &'static str| Path::new(s);
    let (rpc, ytdlp, ffmpeg, ffprobe, deno, node, tesseract, languages, poppler, edge, espeak) = tokio::join!(
        ping,
        run(&app.config.ytdlp, "--version"),
        run(at("ffmpeg"), "-version"),
        run(at("ffprobe"), "-version"),
        run(at("deno"), "--version"),
        run(at("node"), "--version"),
        run(at("tesseract"), "--version"),
        run(at("tesseract"), "--list-langs"),
        run(at("pdfinfo"), "-v"),
        run(at("edge-tts"), "--version"),
        run(at("espeak-ng"), "--version"),
    );
    let data = app.config.data_dir.clone();
    let (used, disk) = tokio::task::spawn_blocking(move || (size_of(&data), disk(&data))).await?;
    let now = app.now();
    let secs = now.timestamp().as_second();

    let mut r = Report {
        text: Text::new().title(concat!("🩺 Ferrobot ", env!("CARGO_PKG_VERSION"))),
        todo: vec![],
    };
    r = match rpc {
        Some(ms) => r.row(Good, "Telegram", format!("{ms} ms"), ""),
        None => r.row(Bad, "Telegram", "tidak menjawab", "Periksa koneksi atau proxy"),
    };
    r = match app.assistant.get() {
        Some(b) => r.row(Good, "Bot asisten", format!("@{}", b.username), ""),
        None if app.config.bot_token.is_some() => r.row(
            Bad,
            "Bot asisten",
            "gagal menyala",
            "Bot asisten gagal menyala. Sebabnya ada di `.logs`",
        ),
        None => r.row(Off, "Bot asisten", "tidak dipakai", ""),
    };
    let log = match app.store.get::<PeerRef>(LOG, "chat") {
        Some(p) if p.id == app.me.id => "Saved Messages",
        Some(_) => "sudah ada",
        None => "dibuat saat dibutuhkan",
    };
    r = r.row(if log.starts_with("dibuat") { Off } else { Good }, "Chat log", log, "");
    let (auto, failures, line) = backup::summary(app);
    r = r.row(
        if failures > 0 {
            Bad
        } else if auto {
            Good
        } else {
            Off
        },
        "Backup otomatis",
        line,
        "Backup terakhir gagal. Sebabnya ada di `.logs`",
    );

    r.text = r.text.section("Mesin").field("Uptime bot", fmt_duration(app.started.elapsed()));
    r.text = r.text.field_opt("Load", load());
    r.text = r.text.field_opt("RAM bot", proc_bytes("/proc/self/status", "VmRSS:").map(fmt_bytes));
    let mem = |key| proc_bytes("/proc/meminfo", key);
    if let Some((total, free)) = mem("MemTotal:").zip(mem("MemAvailable:")) {
        let value = format!("{} bebas dari {}", fmt_bytes(free), fmt_bytes(total));
        r = r.row(
            if free < total / 20 { Bad } else { Good },
            "RAM",
            value,
            "RAM mesin hampir habis",
        );
    }
    if let Some((free, total)) = disk {
        let low = free < LOW_DISK || free < total / 20;
        let value = format!("{} bebas dari {}", fmt_bytes(free), fmt_bytes(total));
        r = r.row(
            if low { Bad } else { Good },
            "Disk",
            value,
            "Disk hampir penuh. Periksa folder downloads dengan `.ls`",
        );
    }
    r.text = r.text.field("Folder data", fmt_bytes(used));

    r.text = r.text.folded("Program");
    r = simple(r, "ffmpeg", &ffmpeg, "video, audio, yt");
    if !matches!(ffmpeg, Tool::Missing) {
        r = simple(r, "ffprobe", &ffprobe, "video, audio");
    }
    r = match &ytdlp {
        Tool::Works(o) => {
            let v = version(o).unwrap_or("terpasang");
            // Only asks GitHub when the age gives a reason.
            let old = deps::outdated(v, None, true, &now)
                && deps::outdated(v, deps::newest_ytdlp(app).await.as_deref(), true, &now);
            match old {
                true => r.row(
                    Bad,
                    "yt-dlp",
                    format!("{v}, ada yang lebih baru"),
                    "Perbarui yt-dlp dengan `.deps pasang`",
                ),
                false => r.row(Good, "yt-dlp", v, ""),
            }
        }
        other => simple(r, "yt-dlp", other, "yt, song"),
    };
    if let Tool::Works(_) = ytdlp {
        let found = |t: &Tool, name: &str, least: (u32, u32)| match t {
            Tool::Works(o) => version(o).map(|v| (format!("{name} {v}"), numbers(v) >= least)),
            _ => None,
        };
        let engines = [found(&deno, "Deno", (2, 3)), found(&node, "Node", (22, 0))];
        let todo = "YouTube perlu Deno 2.3+ atau Node 22+. Pasang dengan `.deps pasang`";
        let best = engines.iter().flatten().max_by_key(|x| x.1);
        r = match best {
            Some((v, true)) => r.row(Good, "JavaScript", v, ""),
            Some((v, false)) => r.row(Bad, "JavaScript", format!("{v}, terlalu lama"), todo),
            None => r.row(Bad, "JavaScript", "belum ada", todo),
        };
        let jar = tokio::fs::read_to_string(app.config.cookies_file()).await.ok();
        r = match jar.as_deref().map(|t| youtube_login(t, secs)) {
            None => r.row(Off, "Cookies", "belum dipasang", ""),
            Some(None) => r.row(Good, "Cookies", "terpasang, tanpa login YouTube", ""),
            Some(Some(true)) => r.row(Good, "Cookies", "ada login YouTube", ""),
            Some(Some(false)) => r.row(
                Bad,
                "Cookies",
                "login YouTube kedaluwarsa",
                "Ekspor cookies baru, lalu balas filenya dengan `.ytcookies`",
            ),
        };
    }
    r = match (&tesseract, &languages) {
        (Tool::Works(o), Tool::Works(l)) => {
            let l: Vec<_> = l.lines().skip(1).map(str::trim).filter(|x| *x != "osd").collect();
            let v = version(o).unwrap_or_default();
            match l.contains(&"ind") {
                true => r.row(Good, "tesseract", format!("{v}, {} bahasa", l.len()), ""),
                false => r.row(
                    Bad,
                    "tesseract",
                    format!("{v}, tanpa bahasa Indonesia"),
                    "Pasang bahasa Indonesia untuk tesseract dengan `.deps pasang`",
                ),
            }
        }
        (t, _) => simple(r, "tesseract", t, "ocr"),
    };
    r = simple(r, "poppler", &poppler, "pdf");
    let own = app.config.tts.as_ref().map(|p| p.display().to_string());
    let speech = match (own, &edge, &espeak) {
        (Some(p), ..) => Some(p),
        (None, Tool::Works(_), _) => Some("edge-tts, lewat Microsoft".into()),
        (None, _, Tool::Works(_)) => Some("espeak-ng, offline".into()),
        _ => None,
    };
    r = match speech {
        Some(name) => r.row(Good, "Suara", name, ""),
        None => r.row(Off, "Suara", "belum terpasang (tts)", ""),
    };
    r = match &app.config.ai {
        Some(ai) => r.row(Good, "AI", ai.model.as_str(), ""),
        None => r.row(Off, "AI", "belum diatur", ""),
    };

    let text = match r.todo.is_empty() {
        true => r.text.blank().line("Semua yang dipakai sudah siap."),
        false => r
            .text
            .section("Perlu dibenahi")
            .items(r.todo.iter().map(|t| prose(t, app.config.prefix))),
    };
    let keys = Keyboard::new().row([Button::call("🔄 Periksa lagi", "status", "")]).close();
    Ok(View::both(text).keys(keys))
}

async fn status(c: &Ctx) -> Result<()> {
    c.progress("🩺 Memeriksa…").await;
    c.show(report(&c.app).await?).await
}

async fn press(p: &Press) -> Result<Answer> {
    Ok(Answer::View(report(&p.app).await?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        for (out, v) in [
            ("ffmpeg version 6.1.1-3ubuntu5 Copyright", "6.1.1"),
            ("ffmpeg version n7.0 Copyright", "7.0"),
            ("v22.3.0\n", "22.3.0"),
            ("deno 2.3.1 (stable)", "2.3.1"),
            ("tesseract 5.3.4\n leptonica-1.82", "5.3.4"),
            ("2026.12.12\n", "2026.12.12"),
        ] {
            assert_eq!(version(out), Some(v));
        }
        assert_eq!(version("ffmpeg version git"), None);
        assert!(numbers("2.10.0") > (2, 3) && numbers("20.1") < (22, 0));
        let now: jiff::Zoned = "2027-01-01T08:00[Asia/Jakarta]".parse().unwrap();
        assert_eq!(age("2026.12.12", &now), Some(20));
        assert_eq!(age("2026.10.01.123", &now), Some(92));
        assert_eq!(age("6.1", &now), None);
    }

    #[test]
    fn cookies() {
        let line = |name, t| format!("#HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t{t}\t{name}\tx");
        assert_eq!(youtube_login(&line("LOGIN_INFO", 200), 100), Some(true));
        assert_eq!(youtube_login(&line("LOGIN_INFO", 50), 100), Some(false));
        assert_eq!(youtube_login(&line("PREF", 200), 100), None);
    }

    #[cfg(unix)]
    #[test]
    fn disks() {
        let (free, total) = disk(Path::new("/")).unwrap();
        assert!(free <= total && total > 0);
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("a")).unwrap();
        std::fs::write(d.path().join("a/b"), "12345").unwrap();
        assert_eq!(size_of(d.path()), 5);
    }
}
