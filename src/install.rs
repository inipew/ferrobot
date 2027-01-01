//! `ferrobot install`: sets the bot up as a service of the system, so that it starts by itself.
//!
//! May be run again at any time: it then replaces the program and keeps login and settings.
//! Nothing is taken away from the folder that it was started from.

use std::io::{IsTerminal, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, bail};

use crate::config::Config;
use crate::plugins::deps;
use crate::update;
use crate::util::write_private;

const HOME: &str = "/opt/ferrobot";
const UNIT: &str = "/etc/systemd/system/ferrobot.service";
const SERVICE: &str = "ferrobot";
/// The service file names these places, too.
const SERVICE_FILE: &str = include_str!("../deploy/ferrobot.service");
const EXAMPLE: &str = include_str!("../config.example.toml");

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

/// The config for the new place, where the data is always in `data`.
fn adapt(config: &str) -> String {
    let mut top = true;
    let lines = config.lines().filter(|l| {
        let l = l.trim_start();
        top &= !l.starts_with('[');
        let key = l.split('=').next().unwrap_or_default().trim();
        !(top && key == "data_dir")
    });
    format!("data_dir = \"data\"\n{}\n", lines.collect::<Vec<_>>().join("\n"))
}

/// The example with the given values in it.
fn fill(id: i32, hash: &str, token: &str) -> String {
    let mut out = EXAMPLE.replacen("api_id = 0", &format!("api_id = {id}"), 1);
    out = out.replacen("api_hash = \"\"", &format!("api_hash = \"{hash}\""), 1);
    if !token.is_empty() {
        out =
            out.replacen("# bot_token = \"123456:ABC...\"", &format!("bot_token = \"{token}\""), 1);
    }
    out
}

fn ask(label: &str) -> Result<String> {
    print!("{label}");
    std::io::stdout().flush()?;
    let mut line = String::new();
    if std::io::stdin().read_line(&mut line)? == 0 {
        bail!("pemasangan dibatalkan");
    }
    Ok(line.trim().to_string())
}

/// Asks until the answer makes sense.
fn ask_for<T>(label: &str, read: impl Fn(&str) -> Option<T>) -> Result<T> {
    loop {
        match read(&ask(label)?) {
            Some(v) => return Ok(v),
            None => println!("  Itu tidak benar, coba lagi."),
        }
    }
}

fn is_hash(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_token(s: &str) -> bool {
    s.split_once(':').is_some_and(|(id, key)| {
        id.parse::<i64>().is_ok()
            && key.len() > 20
            && key.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
    })
}

fn ask_config() -> Result<String> {
    if !std::io::stdin().is_terminal() {
        bail!("config.toml belum ada. Jalankan di terminal, atau siapkan config.toml dulu");
    }
    println!("\nAmbil api_id dan api_hash di https://my.telegram.org/apps");
    let id = ask_for("api_id: ", |s| s.parse().ok().filter(|n| *n > 0))?;
    let hash = ask_for("api_hash: ", |s| is_hash(s).then(|| s.to_string()))?;
    println!("Bot asisten membuat tombol bisa dipakai. Buat di @BotFather, lalu /setinline.");
    let token = ask_for("bot_token (Enter untuk lewati): ", |s| {
        (s.is_empty() || is_token(s)).then(|| s.to_string())
    })?;
    println!();
    Ok(fill(id, &hash, &token))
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
    let text = match std::fs::read_to_string(config) {
        _ if had_config => None,
        Ok(t) => Some(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(ask_config()?),
        Err(e) => return Err(e).with_context(|| format!("{} tidak bisa dibaca", config.display())),
    };
    let old_data: Option<PathBuf> = match (config.exists() && !had_config, &text) {
        (true, _) => Some(Config::load(config)?.data_dir),
        _ => None,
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
        write_private(&home.join("config.toml"), adapt(&text).as_bytes())?;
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

pub fn uninstall() -> Result<()> {
    possible("uninstall")?;
    if !Path::new(UNIT).exists() {
        bail!("Ferrobot belum terpasang sebagai service");
    }
    systemctl(&["disable", "--now", SERVICE])?;
    std::fs::remove_file(UNIT)?;
    systemctl(&["daemon-reload"])?;
    println!(
        "✅ Service dihapus.\n\nLogin, config dan data masih ada di {HOME}. Kalau tidak dipakai lagi:\n\
         \x20 cd {HOME} && ./ferrobot logout    # mengakhiri sesi di Telegram\n\
         \x20 rm -r {HOME} && userdel {SERVICE}"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configs() {
        let token = "123456:AAabcdefghijklmnopqrstuvwxyz-_12345";
        let filled = fill(7, "0123456789abcdef0123456789abcdef", token);
        let text = adapt(&filled);
        let c: Config = toml::from_str(&text).unwrap();
        assert_eq!((c.api_id, c.bot_token.as_deref()), (7, Some(token)));
        assert_eq!(c.data_dir, Path::new("data"));
        let c: Config = toml::from_str(&fill(7, "x", "")).unwrap();
        assert_eq!(c.bot_token, None);

        let moved =
            adapt("api_id = 1\n data_dir= '/srv/x'\napi_hash = 'x'\n[ai]\nurl = 'a'\nmodel = 'b'");
        let c: Config = toml::from_str(&moved).unwrap();
        assert!(c.data_dir == Path::new("data") && c.ai.is_some());
    }

    #[test]
    fn answers() {
        assert!(is_hash("0123456789abcdef0123456789abcdef") && !is_hash("abc") && !is_hash(""));
        assert!(is_token("123456:AAabcdefghijklmnopqrstuvwxyz-_12345"));
        assert!(!is_token("123456") && !is_token("1:\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"));
    }

    #[test]
    fn service_file_matches() {
        assert!(SERVICE_FILE.contains(&format!("ExecStart={HOME}/ferrobot\n")));
        assert!(SERVICE_FILE.contains(&format!("User={SERVICE}\n")));
    }
}
