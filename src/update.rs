//! Replaces the program with another version, and goes back if that one does not come up.
//!
//! The old program stays next to the new one as `ferrobot.old`, and `ferrobot.trial` says that a
//! version is on trial. The trial ends well once the bot has been connected for a while. If it
//! fails before that, for whatever reason, the new program itself puts the old one back and
//! starts it: there may be nothing else on the machine that would.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use tracing::{error, warn};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// How long a new version has to run, connected, before it is trusted.
pub const PROVE: Duration = Duration::from_secs(20);
/// Not connected by then: something hangs.
const HANG: Duration = Duration::from_secs(300);
/// Starts that may end without a word, such as a crash or a power cut.
const STARTS: u32 = 3;

/// The release file for this machine. The static Linux builds run on every distribution.
pub fn asset() -> Option<&'static str> {
    let arm = cfg!(target_arch = "aarch64");
    match std::env::consts::OS {
        "android" if arm => Some("ferrobot-aarch64-linux-android"),
        "linux" if arm => Some("ferrobot-aarch64-unknown-linux-musl"),
        "linux" if cfg!(target_arch = "x86_64") => Some("ferrobot-x86_64-unknown-linux-musl"),
        _ => None,
    }
}

/// This program. Asked once at the start: the system reports another path after the file was
/// replaced or renamed.
pub fn exe() -> Result<&'static Path> {
    static EXE: OnceLock<Option<PathBuf>> = OnceLock::new();
    let exe = EXE.get_or_init(|| std::env::current_exe().ok());
    exe.as_deref().context("lokasi program tidak diketahui")
}

fn beside(exe: &Path, ending: &str) -> PathBuf {
    let mut name = exe.as_os_str().to_owned();
    name.push(ending);
    name.into()
}

/// The previous version, if it is still there.
pub fn old(exe: &Path) -> PathBuf {
    beside(exe, ".old")
}

/// Where to put a new version before [`install`]. The same folder, because renaming only works
/// within one disk.
pub fn new(exe: &Path) -> PathBuf {
    beside(exe, ".new")
}

fn trial_file(exe: &Path) -> PathBuf {
    beside(exe, ".trial")
}

/// `1.2.3` or `v1.2.3`, for comparing.
pub fn parse(v: &str) -> Option<(u32, u32, u32)> {
    let mut p = v.trim().trim_start_matches('v').split('.').map(|x| x.parse().ok());
    let v = (p.next()??, p.next()??, p.next()??);
    p.next().is_none().then_some(v)
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Trial {
    pub from: String,
    pub to: String,
    #[serde(default)]
    starts: u32,
    /// Why the new version was given up. Then the old one reads this.
    #[serde(default)]
    pub failed: Option<String>,
}

fn read(exe: &Path) -> Option<Trial> {
    serde_json::from_slice(&std::fs::read(trial_file(exe)).ok()?).ok()
}

fn write(exe: &Path, t: &Trial) -> Result<()> {
    crate::util::write_private(&trial_file(exe), &serde_json::to_vec(t)?)
}

/// Which version a program says it is. Also shows that it runs on this machine at all.
pub async fn version_of(program: &Path) -> Result<String> {
    let run = async {
        loop {
            let run = tokio::process::Command::new(program)
                .arg("--version")
                .stdin(std::process::Stdio::null())
                .kill_on_drop(true)
                .output();
            match run.await {
                // Another command that was started while the file was being written still has it
                // open for a moment.
                Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                other => break other,
            }
        }
    };
    let out = tokio::time::timeout(Duration::from_secs(20), run).await.context("program itu macet")?;
    let out = out.context("program itu tidak bisa dijalankan di mesin ini")?;
    let text = String::from_utf8_lossy(&out.stdout);
    match text.trim().strip_prefix("ferrobot ") {
        Some(v) if out.status.success() => Ok(v.to_string()),
        _ => bail!("program itu tidak bisa dijalankan di mesin ini"),
    }
}

/// Puts `program` in the place of `exe`, which becomes the old version. Takes effect with a
/// restart. There is no moment without a program at `exe`.
pub fn install(exe: &Path, program: &Path, to: &str) -> Result<()> {
    let spare = beside(exe, ".spare");
    let _ = std::fs::remove_file(&spare);
    std::fs::copy(exe, &spare).context("versi sekarang tidak bisa disalin")?;
    write(exe, &Trial { from: VERSION.into(), to: to.into(), starts: 0, failed: None })?;
    let swap = || -> std::io::Result<()> {
        // `program` may be the old version itself.
        std::fs::rename(program, exe)?;
        // Without a way back, rather no update.
        std::fs::rename(&spare, old(exe)).inspect_err(|_| {
            let _ = std::fs::rename(&spare, exe);
        })
    };
    swap().inspect_err(|_| {
        let _ = std::fs::remove_file(trial_file(exe));
        let _ = std::fs::remove_file(&spare);
    })?;
    Ok(())
}

static ON_TRIAL: AtomicBool = AtomicBool::new(false);

/// Whether this process is a new version that has not proven itself yet.
pub fn on_trial() -> bool {
    ON_TRIAL.load(Ordering::SeqCst)
}

/// To be called when the program starts, before anything that could fail.
pub fn begin() {
    let Ok(exe) = exe() else { return };
    let Some(mut t) = read(exe) else { return };
    if t.failed.is_some() {
        return;
    }
    if t.to != VERSION {
        // Something else was installed by hand meanwhile.
        let _ = std::fs::remove_file(trial_file(exe));
        return;
    }
    ON_TRIAL.store(true, Ordering::SeqCst);
    t.starts += 1;
    if t.starts > STARTS {
        go_back(&anyhow!("berhenti {STARTS} kali sebelum siap"));
        return;
    }
    if let Err(e) = write(exe, &t) {
        warn!("{e:#}");
    }
    std::thread::spawn(|| {
        std::thread::sleep(HANG);
        if on_trial() {
            go_back(&anyhow!("tidak tersambung dalam {} menit", HANG.as_secs() / 60));
        }
    });
}

/// Puts the old version back and starts it. Returns only if that does not work.
pub fn go_back(why: &anyhow::Error) {
    if !ON_TRIAL.swap(false, Ordering::SeqCst) {
        return;
    }
    let run = || -> Result<()> {
        let exe = exe()?;
        let t = read(exe).context("catatan update hilang")?;
        error!("versi {VERSION} gagal, kembali ke {}: {why:#}", t.from);
        restore(exe, t, why)?;
        restart()
    };
    if let Err(e) = run() {
        error!("tidak bisa kembali ke versi lama: {e:#}");
    }
}

fn restore(exe: &Path, t: Trial, why: &anyhow::Error) -> Result<()> {
    std::fs::rename(old(exe), exe).context("versi lama tidak ada")?;
    write(exe, &Trial { failed: Some(crate::ui::truncate(&format!("{why:#}"), 300)), ..t })
}

/// How the last update went, once. For a version on trial this is the moment it has passed.
pub fn finish(exe: &Path) -> Option<Trial> {
    let t = read(exe)?;
    ON_TRIAL.store(false, Ordering::SeqCst);
    let _ = std::fs::remove_file(trial_file(exe));
    Some(t)
}

/// Replaces this process with a fresh start of the program: same PID, so systemd does not notice.
#[cfg(unix)]
pub fn restart() -> Result<()> {
    use std::os::unix::process::CommandExt;
    let err = std::process::Command::new(exe()?).args(std::env::args_os().skip(1)).exec();
    Err(err).context("restart failed")
}

#[cfg(not(unix))]
pub fn restart() -> Result<()> {
    bail!("restart is not supported on this system")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert!(parse("v0.14.0") > parse("0.13.9") && parse("0.9.0") < parse("0.10.0"));
        for bad in ["", "1.2", "1.2.3.4", "v1.2.x", "1.2.3-beta"] {
            assert_eq!(parse(bad), None, "{bad}");
        }
        assert!(parse(VERSION).is_some());
    }

    #[test]
    fn there_and_back() {
        let d = tempfile::tempdir().unwrap();
        let exe = d.path().join("ferrobot");
        let content = |p: &Path| std::fs::read_to_string(p).unwrap();
        std::fs::write(&exe, "satu").unwrap();
        std::fs::write(new(&exe), "dua").unwrap();
        install(&exe, &new(&exe), "9.9.9").unwrap();
        assert_eq!((content(&exe), content(&old(&exe))), ("dua".into(), "satu".into()));
        let t = read(&exe).unwrap();
        assert_eq!((t.from.as_str(), t.to.as_str()), (VERSION, "9.9.9"));

        restore(&exe, t, &anyhow!("rusak")).unwrap();
        assert_eq!(content(&exe), "satu");
        assert_eq!(finish(&exe).unwrap().failed.as_deref(), Some("rusak"));
        assert_eq!(finish(&exe), None);

        // By hand to the old version, which then swaps places with this one.
        std::fs::write(old(&exe), "nol").unwrap();
        install(&exe, &old(&exe), "0.0.1").unwrap();
        assert_eq!((content(&exe), content(&old(&exe))), ("nol".into(), "satu".into()));

        assert!(install(&exe, &d.path().join("tidak ada"), "1.0.0").is_err());
        assert_eq!(content(&exe), "nol");
        assert_eq!(finish(&exe), None);
    }
}
