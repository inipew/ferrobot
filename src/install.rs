//! `ferrobot install`: sets the bot up as a service of the system, so that it starts by itself.
//!
//! May be run again at any time: it then replaces the program and keeps login and settings.
//! Nothing is taken away from the folder that it was started from.

use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, bail};

use crate::config::Config;
use crate::plugins::deps;
use crate::util::write_private;
use crate::{setup, update};

const HOME: &str = "/opt/ferrobot";
const UNIT: &str = "/etc/systemd/system/ferrobot.service";
const SERVICE: &str = "ferrobot";
/// The service file names these places, too.
const SERVICE_FILE: &str = include_str!("../deploy/ferrobot.service");

/// Runs a program to its end and returns what it printed.
fn run(program: &str, args: &[&str]) -> Result<String> {
    let out = Command::new(program)
        .args(args)
        .env("DEBIAN_FRONTEND", "noninteractive")
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("{program} tidak bisa dijalankan"))?;
    if !out.status.success() {
        bail!("{program} {}: {}", args.join(" "), crate::process::last_line(&out.stderr));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn systemctl(args: &[&str]) -> Result<String> {
    run("systemctl", args)
}

fn step(text: &str) {
    println!("• {text}");
}

/// Whether the service can be set up here at all.
fn possible(what: &str) -> Result<()> {
    if cfg!(target_os = "android") || std::env::var_os("TERMUX_VERSION").is_some() {
        bail!("{what} hanya untuk Linux dengan systemd. Di Android, jalankan bot lewat Termux");
    }
    if !Path::new("/run/systemd/system").exists() {
        bail!("mesin ini tidak memakai systemd, jadi {what} tidak bisa dipakai di sini");
    }
    // SAFETY: always succeeds and touches no memory.
    if unsafe { libc::geteuid() } != 0 {
        bail!("butuh root. Jalankan: sudo {} {what}", update::exe()?.display());
    }
    Ok(())
}

/// Another running bot, apart from the service. Two with the same login get in each other's way.
fn other_bot(service: &str) -> Option<String> {
    let own = std::process::id().to_string();
    std::fs::read_dir("/proc").ok()?.flatten().find_map(|e| {
        let pid = e.file_name().into_string().ok()?;
        if pid == own || pid == service || !pid.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        // The name of the program file, cut off after 15 characters. Threads do not show up here.
        let exe = std::fs::read_link(e.path().join("exe")).ok()?;
        let name = exe.file_name()?.to_string_lossy().into_owned();
        name.starts_with("ferrobot").then_some(pid)
    })
}

/// Puts the program in place. Also works while the old one is running.
fn place_program(from: &Path, to: &Path) -> Result<()> {
    if from == to {
        return Ok(());
    }
    let new = to.with_extension("new");
    std::fs::copy(from, &new).with_context(|| format!("tidak bisa menyalin ke {HOME}"))?;
    std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755))?;
    std::fs::rename(&new, to)?;
    Ok(())
}

/// Whether the service runs. Right after the start it may still fail, hence the wait.
fn came_up() -> bool {
    std::thread::sleep(Duration::from_secs(6));
    systemctl(&["is-active", SERVICE]).is_ok_and(|s| s == "active")
}

/// `login` signs in with the config in the current folder, or finds that this is done already.
pub fn install(config: &Path, login: impl FnOnce() -> Result<()>) -> Result<()> {
    possible("install")?;
    let old_pid = systemctl(&["show", "-p", "MainPID", "--value", SERVICE]).unwrap_or_default();
    if let Some(pid) = other_bot(&old_pid) {
        bail!("Ferrobot masih berjalan (PID {pid}). Hentikan dulu dengan .shutdown atau Ctrl+C");
    }
    let home = Path::new(HOME);
    let (new_config, new_data) = (home.join("config.toml"), home.join("data"));
    // Everything that could be wrong with the old place shows before anything is changed.
    let had_config = new_config.exists();
    if had_config {
        Config::load(&new_config)?;
    }
    let (text, old_data) = match had_config {
        true => (None, None),
        false => {
            let c = setup::read(config)?;
            if !c.new {
                Config::load(config)?;
            }
            let table = c.text.parse::<toml::Table>()?;
            let data = table.get("data_dir").and_then(|v| v.as_str()).unwrap_or("data");
            let data = PathBuf::from(data);
            (Some(c.text), Some(data))
        }
    };
    let signed_in = new_data.join("session.json").exists();

    let running = systemctl(&["is-active", SERVICE]).is_ok();
    if running {
        step("Menghentikan service yang lama");
        systemctl(&["stop", SERVICE])?;
    }
    let done = set_up(home, text, old_data, signed_in, login);
    if done.is_err() && running {
        // Better the old state than nothing.
        let _ = systemctl(&["start", SERVICE]);
    }
    done
}

fn set_up(
    home: &Path,
    config: Option<String>,
    old_data: Option<PathBuf>,
    signed_in: bool,
    login: impl FnOnce() -> Result<()>,
) -> Result<()> {
    step(&format!("Menyiapkan {HOME}"));
    std::fs::DirBuilder::new().recursive(true).mode(0o750).create(home)?;
    place_program(update::exe()?, &home.join("ferrobot"))?;
    if let Some(text) = config {
        // The service keeps everything in one folder.
        let text = setup::set(&text, "data_dir", "\"data\"");
        write_private(&home.join("config.toml"), text.as_bytes())?;
    }
    let data = home.join("data");
    if let Some(old) = old_data.filter(|d| d.exists() && !data.exists()) {
        step(&format!("Menyalin data dari {}", old.display()));
        let from = old.canonicalize()?;
        // To a name of its own first: a copy that was cut off must not pass for the whole.
        let part = home.join("data.part");
        let _ = std::fs::remove_dir_all(&part);
        run("cp", &["-a", "--", &from.to_string_lossy(), &part.to_string_lossy()])?;
        std::fs::rename(part, &data)?;
    }

    if let Some(lines) = deps::missing_packages() {
        step("Memasang program pendukung");
        for line in lines {
            let args: Vec<_> = line[1..].iter().map(String::as_str).collect();
            if let Err(e) = run(&line[0], &args) {
                // The bot works without them, and `.deps` explains the rest.
                println!("  ⚠️ {e:#}");
            }
        }
    }

    std::env::set_current_dir(home)?;
    if !signed_in {
        step("Login ke Telegram");
        login().with_context(|| {
            format!("login gagal. Periksa {HOME}/config.toml, lalu jalankan install lagi")
        })?;
        std::thread::sleep(crate::link::PAUSE);
    }

    step("Memasang service");
    if run("id", &["-u", SERVICE]).is_err() {
        run(
            "useradd",
            &["--system", "--user-group", "--home-dir", HOME, "--no-create-home", SERVICE],
        )?;
    }
    run("chown", &["-R", &format!("{SERVICE}:"), HOME])?;
    std::fs::write(UNIT, SERVICE_FILE).with_context(|| format!("tidak bisa menulis {UNIT}"))?;
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", SERVICE])?;
    // A limit on starts from earlier failures would count on.
    let _ = systemctl(&["reset-failed", SERVICE]);
    systemctl(&["start", SERVICE])?;
    if !came_up() {
        let log = run("journalctl", &["-u", SERVICE, "-n", "15", "--no-pager", "-o", "cat"]);
        bail!("service tidak bisa berjalan:\n{}", log.unwrap_or_default());
    }
    println!(
        "\n✅ Ferrobot {} terpasang dan menyala sendiri saat mesin hidup.\n\n\
         Tempat : {HOME}\n\
         Status : systemctl status {SERVICE}\n\
         Log    : journalctl -u {SERVICE} -f\n\
         Config : {HOME}/config.toml, lalu kirim .restart\n\
         Versi  : .update pasang",
        update::VERSION
    );
    Ok(())
}

/// How to start it at boot, where that is possible.
pub fn hint() -> Option<String> {
    let here = update::exe().ok()?;
    let fits = !cfg!(target_os = "android")
        && Path::new("/run/systemd/system").exists()
        && !here.starts_with(HOME);
    fits.then(|| format!("Supaya menyala sendiri saat boot: sudo {} install", here.display()))
}

pub fn uninstall() -> Result<()> {
    possible("uninstall")?;
    if !Path::new(UNIT).exists() {
        bail!("Ferrobot belum terpasang sebagai service");
    }
    systemctl(&["disable", "--now", SERVICE])?;
    std::fs::remove_file(UNIT)?;
    systemctl(&["daemon-reload"])?;
    println!(
        "✅ Service dihapus.\n\nLogin, config, dan data masih ada di {HOME}. Kalau tidak dipakai lagi:\n\
         \x20 cd {HOME} && ./ferrobot logout    # mengakhiri sesi di Telegram\n\
         \x20 rm -r {HOME} && userdel {SERVICE}"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_file_matches() {
        assert!(SERVICE_FILE.contains(&format!("ExecStart={HOME}/ferrobot\n")));
        assert!(SERVICE_FILE.contains(&format!("User={SERVICE}\n")));
    }
}
