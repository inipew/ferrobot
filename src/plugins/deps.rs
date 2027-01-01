use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use tokio::process::Command as Process;
use tokio::sync::mpsc;
use tracing::{info, warn};

use super::archive::extract;
use super::files::{Part, Scratch};
use super::status::{Tool, YTDLP_DAYS, age, disk, numbers, run, version};
use crate::app::App;
use crate::ctx::Ctx;
use crate::github::{Asset, Release, download, executable};
use crate::plugin::{ActionFn, Answer, Command, Plugin, Press};
use crate::tasks::Single;
use crate::ui::{Button, Keyboard, Text, View};
use crate::util::fmt_bytes;
use crate::{action, cmd, process};

const NS: &str = "deps";
const DAY: i64 = 86400;
/// The first look, once the bot has settled.
const SETTLE: Duration = Duration::from_secs(60);
/// Pause after a failure before trying by itself again, in seconds.
const RETRY: i64 = 7 * DAY;
const YTDLP_REPO: &str = "yt-dlp/yt-dlp";
const ASK_AGAIN: i64 = 6 * 3600;
const MAX_SIZE: u64 = 400 * 1024 * 1024;
const MAX_RUN: Duration = Duration::from_secs(30 * 60);

/// Indonesian for tesseract: a fixed version, with its checksum.
const IND_URL: &str =
    "https://raw.githubusercontent.com/tesseract-ocr/tessdata_fast/4.1.0/ind.traineddata";
const IND_SHA256: &str = "69786901da87ab8766c1ea7fbb10b28f2110c14da3f6c8f2735df131fba95d88";

/// Installs the programs that other plugins use.
#[derive(Default)]
pub struct Deps {
    job: Single,
}

#[async_trait]
impl Plugin for Deps {
    fn name(&self) -> &'static str {
        "deps"
    }
    fn commands(&self) -> Vec<Command> {
        vec![cmd!(
            Owner,
            ["deps"],
            "[pasang | auto on | auto off]",
            "Periksa program pendukung: ffmpeg, yt-dlp, Deno, tesseract, Poppler, dan espeak-ng. Dengan pasang, yang belum ada dipasang. Dengan auto on (bawaan), semuanya diperiksa dan dipasang sendiri sekali sehari",
            deps
        )]
    }
    fn actions(&self) -> Vec<(&'static str, ActionFn)> {
        vec![action!("deps", press)]
    }

    async fn on_tick(&self, app: &Arc<App>) -> Result<()> {
        let now = app.now().timestamp().as_second();
        let due = app.started.elapsed() > SETTLE
            && automatic(app)
            && app.store.get::<i64>(NS, "next").is_none_or(|t| now >= t);
        if !due {
            return Ok(());
        }
        let app = app.clone();
        self.job.start("program pendukung", async move {
            app.store.set(NS, "next", &(now + DAY))?;
            let done = install_all(&app, true, None).await?;
            if done.is_empty() {
                return Ok(());
            }
            app.log(&describe(&done).html()).await
        });
        Ok(())
    }
}

fn automatic(app: &App) -> bool {
    app.store.get(NS, "auto").unwrap_or(true)
}

/// Where downloaded programs go. In front of `PATH`, see `add_to_path`.
fn bin(data_dir: &Path) -> PathBuf {
    let dir = data_dir.join("bin");
    std::path::absolute(&dir).unwrap_or(dir)
}

/// Lets this process, and what it starts, find downloaded programs.
///
/// # Safety
/// Nothing else may read or change the environment at the same time: call it before starting
/// threads that do.
pub unsafe fn add_to_path(data_dir: &Path) {
    let old = std::env::var_os("PATH").unwrap_or_default();
    let own = bin(data_dir);
    let mut all = vec![own.clone()];
    // Kept once only, also after `.restart`, which hands the environment on.
    all.extend(std::env::split_paths(&old).filter(|p| *p != own));
    if let Ok(new) = std::env::join_paths(all) {
        // SAFETY: promised by the caller.
        unsafe { std::env::set_var("PATH", new) };
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Dep {
    Ffmpeg,
    YtDlp,
    Js,
    Tesseract,
    /// After tesseract: some systems install it with English only.
    Indonesian,
    Poppler,
    Speech,
}
use Dep::*;

const ALL: [Dep; 7] = [Ffmpeg, YtDlp, Js, Tesseract, Indonesian, Poppler, Speech];

impl Dep {
    fn label(self) -> &'static str {
        match self {
            Ffmpeg => "ffmpeg",
            YtDlp => "yt-dlp",
            Js => "JavaScript",
            Tesseract => "tesseract",
            Indonesian => "bahasa Indonesia untuk tesseract",
            Poppler => "Poppler",
            Speech => "espeak-ng",
        }
    }
    fn purpose(self) -> &'static str {
        match self {
            Ffmpeg => "video, audio, stiker video",
            YtDlp => "yt, song",
            Js => "YouTube",
            Tesseract | Indonesian => "ocr",
            Poppler => "pdf",
            Speech => "tts",
        }
    }
}

#[derive(Debug, PartialEq)]
enum State {
    Ready(String),
    Missing,
    /// Works, but too old to be useful.
    Old(String),
    /// Nothing to do: the owner chose another program, or it does not apply.
    Skip,
}

/// The newest release of yt-dlp, asked again after a few hours. `None` if GitHub does not answer.
pub async fn newest_ytdlp(app: &App) -> Option<String> {
    let now = app.now().timestamp().as_second();
    let known: Option<(String, i64)> = app.store.get(NS, "newest");
    if let Some((tag, at)) = known
        && (0..ASK_AGAIN).contains(&(now - at))
    {
        return Some(tag);
    }
    let ask = Release::get(app, YTDLP_REPO, None);
    match tokio::time::timeout(Duration::from_secs(10), ask).await {
        Ok(Ok(r)) => {
            let _ = app.store.set(NS, "newest", &(&r.tag, now));
            Some(r.tag)
        }
        Ok(Err(e)) => {
            warn!("versi terbaru yt-dlp tidak diketahui: {e:#}");
            None
        }
        Err(_) => None,
    }
}

/// Whether there is something better than version `v` of yt-dlp. It releases irregularly, so the
/// age alone does not tell. `own`: we installed it, so we keep it up to date.
pub fn outdated(v: &str, newest: Option<&str>, own: bool, now: &jiff::Zoned) -> bool {
    let date = |v: &str| v.split('.').map(|n| n.parse().ok()).collect::<Option<Vec<u32>>>();
    let old = age(v, now).is_some_and(|days| days > YTDLP_DAYS);
    match newest {
        Some(n) => (own || old) && date(v) < date(n),
        None => old,
    }
}

async fn check(app: &App, dep: Dep) -> State {
    let works = async |name: &str, arg: &str| match run(Path::new(name), arg).await {
        Tool::Works(o) => Some(version(&o).unwrap_or("terpasang").to_string()),
        _ => None,
    };
    let ready = |v: Option<String>| v.map_or(State::Missing, State::Ready);
    match dep {
        Ffmpeg => {
            let probe = works("ffprobe", "-version").await;
            ready(works("ffmpeg", "-version").await.filter(|_| probe.is_some()))
        }
        YtDlp if app.config.ytdlp != Path::new("yt-dlp") => State::Skip,
        YtDlp => {
            let Some(v) = works("yt-dlp", "--version").await else { return State::Missing };
            let own = bin(&app.config.data_dir).join("yt-dlp").exists();
            let newest = newest_ytdlp(app).await;
            match outdated(&v, newest.as_deref(), own, &app.now()) {
                true => State::Old(v),
                false => State::Ready(v),
            }
        }
        Js => {
            let (deno, node) = tokio::join!(works("deno", "--version"), works("node", "--version"));
            let good = |v: &Option<String>, least| v.as_ref().is_some_and(|v| numbers(v) >= least);
            match (deno, node) {
                (d, _) if good(&d, (2, 3)) => ready(d),
                (_, n) if good(&n, (22, 0)) => ready(n.map(|v| format!("Node {v}"))),
                (Some(v), _) => State::Old(v),
                (_, Some(v)) => State::Old(format!("Node {v}")),
                _ => State::Missing,
            }
        }
        Tesseract => ready(works("tesseract", "--version").await),
        Indonesian => match run(Path::new("tesseract"), "--list-langs").await {
            Tool::Works(l) if l.lines().any(|l| l.trim() == "ind") => State::Ready("ind".into()),
            Tool::Works(_) => State::Missing,
            _ => State::Skip,
        },
        Poppler => {
            let text = works("pdftotext", "-v").await;
            ready(works("pdfinfo", "-v").await.filter(|_| text.is_some()))
        }
        Speech if app.config.tts.is_some() => State::Skip,
        Speech => match works("espeak-ng", "--version").await {
            Some(v) => State::Ready(v),
            None => ready(works("edge-tts", "--version").await.map(|v| format!("edge-tts {v}"))),
        },
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Manager {
    Apt,
    Dnf,
    Pacman,
    Apk,
    /// Of Termux, which refuses to run as root.
    Pkg,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Rights {
    /// May install packages as it is.
    Direct,
    /// With sudo, which does not ask for a password here.
    Sudo,
    No,
}

/// What this machine offers.
#[derive(Clone, Debug)]
struct System {
    manager: Option<Manager>,
    rights: Rights,
    android: bool,
    /// `x86_64` or `aarch64`
    arch: &'static str,
    /// Alpine and the like, where most ready-made programs do not run.
    musl: bool,
}

fn which(name: &str) -> bool {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path).any(|d| d.join(name).is_file())
}

fn is_root() -> bool {
    #[cfg(unix)]
    // SAFETY: always succeeds and touches no memory.
    return unsafe { libc::geteuid() } == 0;
    #[cfg(not(unix))]
    false
}

impl System {
    async fn detect() -> Self {
        let termux =
            std::env::var("PREFIX").is_ok_and(|p| p.contains("com.termux")) && which("pkg");
        let manager = match () {
            () if termux => Some(Manager::Pkg),
            () if cfg!(target_os = "android") => None,
            () if which("apt-get") => Some(Manager::Apt),
            () if which("dnf") => Some(Manager::Dnf),
            () if which("pacman") => Some(Manager::Pacman),
            () if which("apk") => Some(Manager::Apk),
            () => None,
        };
        let rights = match (is_root(), termux) {
            (root, true) => {
                if root {
                    Rights::No
                } else {
                    Rights::Direct
                }
            }
            (true, false) => Rights::Direct,
            (false, false) => {
                let mut ask = Process::new("sudo");
                match process::output(ask.args(["-n", "true"]), Duration::from_secs(10)).await {
                    Ok(o) if o.status.success() => Rights::Sudo,
                    _ => Rights::No,
                }
            }
        };
        let musl = ["x86_64", "aarch64"]
            .iter()
            .any(|a| Path::new(&format!("/lib/ld-musl-{a}.so.1")).exists())
            && !Path::new("/lib/ld-linux-aarch64.so.1").exists()
            && !Path::new("/lib64/ld-linux-x86-64.so.2").exists();
        let android = termux || cfg!(target_os = "android");
        Self { manager, rights, android, arch: std::env::consts::ARCH, musl }
    }
}

fn packages(m: Manager, dep: Dep) -> &'static [&'static str] {
    use Manager::*;
    match (dep, m) {
        (Ffmpeg, Dnf) => &["ffmpeg-free"],
        (Ffmpeg, _) => &["ffmpeg"],
        (YtDlp, Pkg) => &["python-yt-dlp", "yt-dlp-ejs"],
        (Js, Pkg) => &["deno"],
        (Js, Apk) => &["nodejs"],
        // Those of distributions are usually too old.
        (YtDlp | Js, _) => &[],
        (Tesseract, Apt) => &["tesseract-ocr", "tesseract-ocr-ind"],
        (Tesseract, Dnf) => &["tesseract", "tesseract-langpack-ind"],
        (Tesseract, Pacman) => &["tesseract", "tesseract-data-eng", "tesseract-data-ind"],
        (Tesseract, Apk) => &["tesseract-ocr", "tesseract-ocr-data-eng", "tesseract-ocr-data-ind"],
        (Tesseract, Pkg) => &["tesseract"],
        (Indonesian, Apt) => &["tesseract-ocr-ind"],
        (Indonesian, Dnf) => &["tesseract-langpack-ind"],
        (Indonesian, Pacman) => &["tesseract-data-ind"],
        (Indonesian, Apk) => &["tesseract-ocr-data-ind"],
        (Indonesian, Pkg) => &[],
        (Poppler, Pacman | Pkg) => &["poppler"],
        (Poppler, _) => &["poppler-utils"],
        (Speech, Pkg) => &["espeak"],
        (Speech, _) => &["espeak-ng"],
    }
}

/// Commands that install what is missing, for `ferrobot install`, which runs as root. The service
/// itself could not do it.
pub fn missing_packages() -> Option<Vec<Vec<String>>> {
    let managers = [
        ("apt-get", Manager::Apt),
        ("dnf", Manager::Dnf),
        ("pacman", Manager::Pacman),
        ("apk", Manager::Apk),
    ];
    let m = managers.into_iter().find(|(program, _)| which(program))?.1;
    let indonesian = || {
        let out = std::process::Command::new("tesseract").arg("--list-langs").output();
        out.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).lines().any(|l| l.trim() == "ind"))
    };
    let there = |dep| match dep {
        Ffmpeg => which("ffmpeg") && which("ffprobe"),
        Tesseract => which("tesseract"),
        Indonesian => !which("tesseract") || indonesian(),
        Poppler => which("pdftotext") && which("pdfinfo"),
        Speech => which("espeak-ng") || which("edge-tts"),
        // The bot downloads these and keeps them up to date.
        YtDlp | Js => true,
    };
    let names: Vec<_> =
        ALL.into_iter().filter(|d| !there(*d)).flat_map(|d| packages(m, d)).copied().collect();
    if names.is_empty() {
        return None;
    }
    let update = ["apt-get", "-o", "DPkg::Lock::Timeout=120", "update"].map(String::from).to_vec();
    let mut lines = if m == Manager::Apt { vec![update] } else { vec![] };
    lines.push(install_line(m, &names));
    Some(lines)
}

fn install_line(m: Manager, names: &[&str]) -> Vec<String> {
    let start: &[&str] = match m {
        Manager::Apt => &[
            "apt-get",
            "-o",
            "DPkg::Lock::Timeout=120",
            "install",
            "-y",
            "--no-install-recommends",
        ],
        Manager::Dnf => &["dnf", "install", "-y"],
        Manager::Pacman => &["pacman", "-S", "--needed", "--noconfirm"],
        Manager::Apk => &["apk", "add"],
        Manager::Pkg => &["pkg", "install", "-y"],
    };
    start.iter().chain(names).map(|s| s.to_string()).collect()
}

#[derive(Debug, PartialEq, Clone, Copy)]
enum Way {
    Packages(&'static [&'static str]),
    /// yt-dlp of its own project: name of the file.
    YtDlp(&'static str),
    Deno(&'static str),
    /// A build by the yt-dlp project.
    Ffmpeg(&'static str),
    /// The language file alone, into the folder that tesseract uses.
    Language,
}

/// Ways to get something here, best first.
fn ways(dep: Dep, s: &System) -> Vec<Way> {
    let mut out = vec![];
    if let Some(m) = s.manager.filter(|_| s.rights != Rights::No) {
        let names = packages(m, dep);
        if !names.is_empty() {
            out.push(Way::Packages(names));
        }
    }
    let arm = s.arch == "aarch64";
    if !s.android && (arm || s.arch == "x86_64") {
        out.extend(match dep {
            YtDlp => Some(Way::YtDlp(match (s.musl, arm) {
                (false, false) => "yt-dlp_linux",
                (false, true) => "yt-dlp_linux_aarch64",
                (true, false) => "yt-dlp_musllinux",
                (true, true) => "yt-dlp_musllinux_aarch64",
            })),
            Js if !s.musl => Some(Way::Deno(match arm {
                false => "deno-x86_64-unknown-linux-gnu.zip",
                true => "deno-aarch64-unknown-linux-gnu.zip",
            })),
            Ffmpeg if !s.musl => Some(Way::Ffmpeg(match arm {
                false => "ffmpeg-master-latest-linux64-gpl.tar.xz",
                true => "ffmpeg-master-latest-linuxarm64-gpl.tar.xz",
            })),
            _ => None,
        });
    }
    if dep == Indonesian {
        out.push(Way::Language);
    }
    out
}

/// What the owner has to do where the bot cannot.
fn by_hand(dep: Dep, s: &System) -> String {
    let Some(m) = s.manager else {
        return match s.android {
            true => "jalankan bot di dalam Termux supaya bisa dipasang".into(),
            false => format!("pasang {} sendiri di mesin ini", dep.label()),
        };
    };
    let names = packages(m, dep);
    if names.is_empty() {
        return format!("pasang {} sendiri di mesin ini", dep.label());
    }
    match m {
        Manager::Pkg => format!(
            "bot jalan sebagai root, dan Termux melarang itu. Di Termux biasa: pkg install {}",
            names.join(" ")
        ),
        Manager::Apt => format!("jalankan: sudo apt-get install -y {}", names.join(" ")),
        m => format!("jalankan: sudo {}", install_line(m, names).join(" ")),
    }
}

/// Runs a command that must not be cut off halfway, even if nobody waits for it anymore.
async fn command(s: &System, line: &[String]) -> Result<()> {
    let mut all: Vec<&str> = if s.rights == Rights::Sudo { vec!["sudo", "-n"] } else { vec![] };
    all.extend(line.iter().map(String::as_str));
    if s.rights == Rights::Sudo {
        // sudo does not pass our environment on.
        all.splice(2..2, ["env", "DEBIAN_FRONTEND=noninteractive"]);
    }
    let run = Process::new(all[0])
        .args(&all[1..])
        .env("DEBIAN_FRONTEND", "noninteractive")
        .stdin(Stdio::null())
        .output();
    let out = tokio::time::timeout(MAX_RUN, run).await.context("pemasangan terlalu lama")??;
    if !out.status.success() {
        let text = format!(
            "{}\n{}",
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        );
        warn!("{} gagal:\n{}", all.join(" "), text.trim());
        let line =
            text.lines().find(|l| l.starts_with("E: ") || l.to_lowercase().starts_with("error"));
        let line = line.or(text.lines().rfind(|l| !l.trim().is_empty())).unwrap_or("tanpa pesan");
        bail!("{}", crate::ui::truncate(line.trim(), 200));
    }
    Ok(())
}

/// Only if there is room for it, unpacked as well.
async fn fetch(app: &App, a: &Asset, to: &Path, name: &str) -> Result<()> {
    if let Some((free, _)) = disk(&app.config.data_dir)
        && free < a.size * 6
    {
        bail!("disk hampir penuh. Perlu {}, tersisa {}", fmt_bytes(a.size * 6), fmt_bytes(free));
    }
    download(app, a, to, MAX_SIZE, name, None).await
}

/// Puts a program in place once it has shown that it runs.
async fn place(dir: &Path, file: &Path, name: &str, arg: &str) -> Result<()> {
    executable(file)?;
    let mut tries = 0;
    while !matches!(run(file, arg).await, Tool::Works(_)) {
        // A command started while the file was being written may still have it open for a moment.
        tries += 1;
        if tries == 3 {
            bail!("{name} yang diunduh tidak bisa dijalankan di mesin ini");
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    tokio::fs::rename(file, dir.join(name)).await?;
    Ok(())
}

async fn follow(app: &App, s: &System, way: Way, updated: &mut bool) -> Result<()> {
    let dir = bin(&app.config.data_dir);
    tokio::fs::create_dir_all(&dir).await?;
    // Same disk as the final place, and a new name each time.
    let temp = Scratch::inside(&dir)?;
    let file = temp.0.join("file");
    match way {
        Way::Packages(names) => {
            let m = s.manager.context("tidak ada pengelola paket")?;
            if m == Manager::Apt && !*updated {
                // An old list of packages often still works, so a failure here is not the end.
                let line = ["apt-get", "-o", "DPkg::Lock::Timeout=120", "update"].map(String::from);
                if let Err(e) = command(s, &line).await {
                    warn!("apt-get update: {e:#}");
                }
                *updated = true;
            }
            command(s, &install_line(m, names)).await
        }
        Way::YtDlp(name) => {
            let r = Release::get(app, YTDLP_REPO, None).await?;
            fetch(app, &r.asset(name)?, &file, "yt-dlp").await?;
            place(&dir, &file, "yt-dlp", "--version").await
        }
        Way::Deno(name) => {
            let r = Release::get(app, "denoland/deno", None).await?;
            fetch(app, &r.asset(name)?, &file, "Deno").await?;
            let to = temp.0.clone();
            let open = std::fs::File::open(&file)?;
            tokio::task::spawn_blocking(move || extract(open, &to, None, 2 * MAX_SIZE)).await??;
            place(&dir, &temp.0.join("deno"), "deno", "--version").await
        }
        Way::Ffmpeg(name) => {
            let r = Release::get(app, "yt-dlp/FFmpeg-Builds", Some("latest")).await?;
            fetch(app, &r.asset(name)?, &file, "ffmpeg").await?;
            // Only the two programs, without the folders around them.
            let mut tar = Process::new("tar");
            tar.args([
                "-xJf",
                "file",
                "--strip-components=2",
                "--wildcards",
                "*/bin/ffmpeg",
                "*/bin/ffprobe",
            ])
            .current_dir(&temp.0);
            let out = process::run(&mut tar, MAX_RUN).await?;
            if !out.status.success() {
                bail!("arsip ffmpeg tidak bisa dibuka. Pasang dulu tar dan xz di mesin ini");
            }
            for p in ["ffmpeg", "ffprobe"] {
                place(&dir, &temp.0.join(p), p, "-version").await?;
            }
            Ok(())
        }
        Way::Language => {
            let Tool::Works(list) = run(Path::new("tesseract"), "--list-langs").await else {
                bail!("tesseract tidak bisa dijalankan");
            };
            let to = language_dir(&list).context("folder bahasa tesseract tidak diketahui")?;
            let to = Part(to.join("ind.traineddata.tmp"));
            std::fs::write(&to.0, "")
                .context("bot tidak boleh menulis di folder bahasa tesseract")?;
            let a = Asset { url: IND_URL.into(), size: 1_200_000, sha256: IND_SHA256.into() };
            fetch(app, &a, &to.0, "ind").await?;
            tokio::fs::rename(&to.0, to.0.with_extension("")).await?;
            Ok(())
        }
    }
}

/// From `List of available languages in "/usr/share/tessdata/" (2):`
fn language_dir(list: &str) -> Option<PathBuf> {
    let dir = list.lines().next()?.split('"').nth(1)?;
    Some(dir).filter(|d| d.starts_with('/')).map(PathBuf::from)
}

/// What became of one of them: the version, or why not.
type Done = Vec<(Dep, Result<String, String>)>;

/// Installs everything that is missing. `auto`: leaves out what failed not long ago.
async fn install_all(app: &App, auto: bool, say: Option<mpsc::Sender<String>>) -> Result<Done> {
    static BUSY: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _busy = BUSY.try_lock().context("pemasangan lain sedang berjalan")?;
    let s = System::detect().await;
    let now = app.now().timestamp().as_second();
    let (mut done, mut updated) = (vec![], false);
    for dep in ALL {
        let before = check(app, dep).await;
        if matches!(before, State::Ready(_) | State::Skip) {
            continue;
        }
        let key = format!("failed:{dep:?}");
        if auto && app.store.get::<i64>(NS, &key).is_some_and(|t| now < t + RETRY) {
            continue;
        }
        if let Some(say) = &say {
            let _ = say.send(format!("⚙️ Memasang {}…", dep.label())).await;
        }
        let mut errors = vec![];
        let mut got = None;
        for way in ways(dep, &s) {
            if let Err(e) = follow(app, &s, way, &mut updated).await {
                warn!("{} lewat {way:?}: {e:#}", dep.label());
                errors.push(format!("{e:#}"));
                continue;
            }
            match check(app, dep).await {
                State::Ready(v) => got = Some(v),
                _ => {
                    errors.push("sudah dipasang, tetapi belum berfungsi".into());
                    continue;
                }
            }
            break;
        }
        match got {
            Some(v) => {
                app.store.remove(NS, &key)?;
                info!("{} {v} terpasang", dep.label());
                done.push((dep, Ok(v)));
            }
            None => {
                app.store.set(NS, &key, &now)?;
                errors.push(by_hand(dep, &s));
                errors.dedup();
                done.push((dep, Err(errors.join("; "))));
            }
        }
    }
    Ok(done)
}

fn describe(done: &Done) -> Text {
    let mut text = Text::new().title("🧰 Program pendukung");
    for (dep, result) in done {
        text = text.line(match result {
            Ok(v) if v.starts_with(|c: char| c.is_ascii_digit()) => {
                format!("✅ {} {v} terpasang", dep.label())
            }
            Ok(_) => format!("✅ {} terpasang", dep.label()),
            Err(e) => format!("⚠️ {} belum terpasang: {e}", dep.label()),
        });
    }
    text
}

async fn overview(app: &App) -> View {
    let mut text = Text::new().title("🧰 Program pendukung");
    let mut lacking = false;
    let look = |i: usize| check(app, ALL[i]);
    // All at once: each of these programs takes a moment to start.
    let (s, a, b, c, d, e, f, g) = tokio::join!(
        System::detect(),
        look(0),
        look(1),
        look(2),
        look(3),
        look(4),
        look(5),
        look(6),
    );
    for (dep, state) in ALL.into_iter().zip([a, b, c, d, e, f, g]) {
        let line = match state {
            State::Skip => continue,
            State::Ready(_) if dep == Indonesian => continue,
            State::Ready(v) => format!("✅ {}: {v}", dep.label()),
            other => {
                lacking = true;
                let what = match other {
                    State::Old(v) => format!("{v}, ada yang lebih baru"),
                    _ => format!("belum ada ({})", dep.purpose()),
                };
                let hand = match ways(dep, &s).is_empty() {
                    true => format!("\n   {}", by_hand(dep, &s)),
                    false => String::new(),
                };
                format!("⚠️ {}: {what}{hand}", dep.label())
            }
        };
        text = text.line(line);
    }
    let auto = automatic(app);
    text = text.blank().switch("Otomatis, diperiksa sekali sehari", auto);
    let mut keys = Keyboard::new();
    if lacking {
        text = text.hint(format!("Pasang sekarang dengan {}deps pasang", app.config.prefix));
        keys = keys.row([Button::call("⬇️ Pasang", "deps", "pasang")]);
    }
    let to = if auto { "off" } else { "on" };
    View::new(text).keys(keys.row([Button::toggle("Pasang sendiri", auto, "deps", to)]).close())
}

async fn deps(c: &Ctx) -> Result<()> {
    match c.args.as_str() {
        "" => {
            c.progress("🧰 Memeriksa…").await;
            c.show(overview(&c.app).await).await
        }
        "auto on" | "auto off" => {
            c.app.store.set(NS, "auto", &(c.args == "auto on"))?;
            c.show(overview(&c.app).await).await
        }
        "pasang" => {
            c.progress("🧰 Memeriksa…").await;
            let (tx, mut steps) = mpsc::channel(4);
            // On its own: `.cancel` must not stop a package manager halfway.
            let app = c.app.clone();
            let work = tokio::spawn(async move { install_all(&app, false, Some(tx)).await });
            while let Some(step) = steps.recv().await {
                // The work goes on, and its result counts, whether or not this can be shown.
                let _ = c.say(step).await;
            }
            let done = work.await??;
            if done.is_empty() {
                return c.say("✅ Semua program pendukung sudah terpasang").await;
            }
            c.show(describe(&done)).await
        }
        _ => bail!("pilihannya `.deps`, `.deps pasang`, `.deps auto on`, atau `.deps auto off`"),
    }
}

async fn press(p: &Press) -> Result<Answer> {
    match p.arg.as_str() {
        "pasang" => {
            let app = p.app.clone();
            tokio::spawn(async move {
                let text = match install_all(&app, false, None).await {
                    Ok(done) if done.is_empty() => {
                        Text::new().line("✅ Semua program pendukung sudah terpasang")
                    }
                    Ok(done) => describe(&done),
                    Err(e) => Text::new().line(format!("❌ {e:#}")),
                };
                if let Err(e) = app.notify(&View::new(text)).await {
                    warn!("{e:#}");
                }
            });
            Ok(Answer::View(View::html(
                "⚙️ Sedang memasang. Ini bisa makan beberapa menit, nanti dikabari kalau sudah selesai.",
            )))
        }
        to => {
            p.app.store.set(NS, "auto", &(to == "on"))?;
            Ok(Answer::View(overview(&p.app).await))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::plain;

    fn system(manager: Option<Manager>, rights: Rights) -> System {
        System { manager, rights, android: false, arch: "x86_64", musl: false }
    }

    #[test]
    fn best_way_first() {
        let root = system(Some(Manager::Apt), Rights::Direct);
        let user = system(Some(Manager::Apt), Rights::No);
        let ffmpeg = Way::Ffmpeg("ffmpeg-master-latest-linux64-gpl.tar.xz");
        assert_eq!(ways(Ffmpeg, &root), [Way::Packages(&["ffmpeg"]), ffmpeg]);
        assert_eq!(ways(Ffmpeg, &user), [ffmpeg]);
        assert_eq!(ways(YtDlp, &root), [Way::YtDlp("yt-dlp_linux")]);
        assert!(ways(Tesseract, &user).is_empty() && ways(Poppler, &user).is_empty());
        assert_eq!(by_hand(Poppler, &user), "jalankan: sudo apt-get install -y poppler-utils");

        let alpine =
            System { musl: true, arch: "aarch64", ..system(Some(Manager::Apk), Rights::Direct) };
        assert_eq!(ways(YtDlp, &alpine), [Way::YtDlp("yt-dlp_musllinux_aarch64")]);
        assert_eq!(ways(Js, &alpine), [Way::Packages(&["nodejs"])]);

        let termux =
            System { android: true, arch: "aarch64", ..system(Some(Manager::Pkg), Rights::Direct) };
        assert_eq!(ways(YtDlp, &termux), [Way::Packages(&["python-yt-dlp", "yt-dlp-ejs"])]);
        assert_eq!(ways(Indonesian, &termux), [Way::Language]);
        let as_root = System { rights: Rights::No, ..termux.clone() };
        assert!(
            ways(Ffmpeg, &as_root).is_empty()
                && by_hand(Ffmpeg, &as_root).contains("pkg install ffmpeg")
        );
        let bare = System { manager: None, rights: Rights::Direct, ..termux };
        assert!(ways(Ffmpeg, &bare).is_empty() && by_hand(Ffmpeg, &bare).contains("Termux"));
    }

    #[test]
    fn folders() {
        let list = "List of available languages in \"/usr/share/tessdata/\" (2):\neng\nosd\n";
        assert_eq!(language_dir(list), Some("/usr/share/tessdata/".into()));
        assert_eq!(language_dir("List of available languages (2):\neng"), None);
    }

    fn release(
        repo: &str,
        tag: &str,
        name: &str,
        file: &[u8],
    ) -> Vec<(&'static str, u16, Vec<u8>)> {
        use sha2::Digest;
        let hash: String = sha2::Sha256::digest(file).iter().map(|b| format!("{b:02x}")).collect();
        let path = format!("github.com/{repo}/releases/download/{tag}/{name}");
        let v = serde_json::json!({"tag_name": tag, "html_url": "p", "body": null, "assets": [{"name": name, "size": file.len(),
            "digest": format!("sha256:{hash}"), "browser_download_url": format!("https://{path}")}]});
        let api = format!("api.github.com/repos/{repo}/releases/");
        vec![(api.leak(), 200, serde_json::to_vec(&v).unwrap()), (path.leak(), 200, file.to_vec())]
    }

    /// Small scripts in the place of the programs.
    #[cfg(unix)]
    #[tokio::test]
    async fn downloads_end_up_in_the_folder() {
        use std::io::Write;
        let s = crate::testserver::Server::start().await;
        let program = b"#!/bin/sh\necho 2.9.9\n";
        let mut z = zip::ZipWriter::new(std::io::Cursor::new(vec![]));
        z.start_file("deno", zip::write::SimpleFileOptions::default()).unwrap();
        z.write_all(program).unwrap();
        let deno = z.finish().unwrap().into_inner();
        let d = tempfile::tempdir().unwrap();
        let inner = d.path().join("ffmpeg-master/bin");
        std::fs::create_dir_all(&inner).unwrap();
        for p in ["ffmpeg", "ffprobe", "ffplay"] {
            std::fs::write(inner.join(p), program).unwrap();
        }
        let tar = std::process::Command::new("tar")
            .args(["-cJf", "a.tar.xz", "ffmpeg-master"])
            .current_dir(d.path())
            .status();
        assert!(tar.unwrap().success());
        let ffmpeg = std::fs::read(d.path().join("a.tar.xz")).unwrap();

        let mut all = release("yt-dlp/yt-dlp", "2027.01.01", "yt-dlp_linux", program);
        all.extend(release("denoland/deno", "v2.9.9", "deno.zip", &deno));
        all.extend(release("yt-dlp/FFmpeg-Builds", "latest", "ff.tar.xz", &ffmpeg));
        *s.app.web.reroute.lock().unwrap() = Some(crate::e2e_tests::http(all).await.0);
        let sys = system(None, Rights::No);
        for way in [Way::YtDlp("yt-dlp_linux"), Way::Deno("deno.zip"), Way::Ffmpeg("ff.tar.xz")] {
            follow(&s.app, &sys, way, &mut false).await.unwrap();
        }
        let list = || {
            let dir = std::fs::read_dir(bin(&s.app.config.data_dir)).unwrap();
            let mut l: Vec<_> =
                dir.map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
            l.sort();
            l
        };
        assert_eq!(list(), ["deno", "ffmpeg", "ffprobe", "yt-dlp"], "and nothing left over");

        // One that does not run leaves the old one alone.
        let bad = release("yt-dlp/yt-dlp", "2027.02.02", "yt-dlp_linux", b"\x7fELFrusak");
        *s.app.web.reroute.lock().unwrap() = Some(crate::e2e_tests::http(bad).await.0);
        let e = follow(&s.app, &sys, Way::YtDlp("yt-dlp_linux"), &mut false).await.unwrap_err();
        assert!(e.to_string().contains("tidak bisa dijalankan"), "{e}");
        assert_eq!(std::fs::read(bin(&s.app.config.data_dir).join("yt-dlp")).unwrap(), program);
        assert_eq!(list().len(), 4);
    }

    #[tokio::test]
    async fn failures_name_the_reason() {
        let s = system(Some(Manager::Apt), Rights::Direct);
        let line = |l: &str| ["sh", "-c", l].map(String::from);
        command(&s, &line("test $DEBIAN_FRONTEND = noninteractive")).await.unwrap();
        let e =
            command(&s, &line("echo mulai; echo 'E: Unable to locate package x' >&2; exit 100"))
                .await;
        assert_eq!(e.unwrap_err().to_string(), "E: Unable to locate package x");
    }

    #[test]
    fn age_alone_is_not_outdated() {
        let now: jiff::Zoned = "2027-01-01T06:20[Asia/Jakarta]".parse().unwrap();
        // 20 days old, and still the newest.
        assert!(!outdated("2026.12.12", Some("2026.12.12"), true, &now));
        assert!(!outdated("2026.12.20.1234", Some("2026.12.12"), true, &now), "a nightly");
        assert!(outdated("2026.12.06", Some("2026.12.12"), true, &now));
        // One of the distribution only when it is really old.
        assert!(!outdated("2026.12.06", Some("2026.12.12"), false, &now));
        assert!(outdated("2026.08.01", Some("2026.12.12"), false, &now));
        assert!(!outdated("2026.08.01", Some("2026.08.01"), false, &now));
        // GitHub does not answer.
        assert!(
            !outdated("2026.12.06", None, true, &now) && outdated("2026.08.01", None, true, &now)
        );
    }

    /// Changes this machine: `cargo test really_installs -- --ignored --nocapture`
    #[ignore]
    #[tokio::test]
    async fn really_installs() {
        let s = crate::testserver::Server::start().await;
        println!("{:?}", System::detect().await);
        let done = install_all(&s.app, false, None).await.unwrap();
        println!("{}", plain(&describe(&done).html()));
        println!("{}", overview(&s.app).await.html);
        // Again without the package manager, straight from the project.
        let list = System::detect().await;
        let Tool::Works(l) = run(Path::new("tesseract"), "--list-langs").await else { panic!() };
        std::fs::remove_file(language_dir(&l).unwrap().join("ind.traineddata")).unwrap();
        assert_eq!(check(&s.app, Indonesian).await, State::Missing);
        follow(&s.app, &list, Way::Language, &mut false).await.unwrap();
        assert_eq!(check(&s.app, Indonesian).await, State::Ready("ind".into()));
    }
}
