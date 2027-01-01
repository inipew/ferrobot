//! Asks for what `config.toml` lacks, so that nobody has to write it by hand first.

use std::io::{IsTerminal, Write};
use std::path::Path;

use anyhow::{Context, Result, bail};

const EXAMPLE: &str = include_str!("../config.example.toml");

/// What the config is, or will be once it is saved.
pub struct Text {
    pub text: String,
    /// Just answered by the user, and not in the file yet.
    pub new: bool,
}

/// Reads the config, and asks for the access data if it has none.
pub fn read(path: &Path) -> Result<Text> {
    let found = match std::fs::read_to_string(path) {
        Ok(t) => Some(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e).with_context(|| format!("{} tidak bisa dibaca", path.display())),
    };
    let given = std::env::var_os("TG_API_ID").is_some();
    if given || found.as_deref().is_some_and(has_access) {
        return Ok(Text { text: found.unwrap_or_default(), new: false });
    }
    if !std::io::stdin().is_terminal() {
        bail!(
            "api_id dan api_hash belum diisi di {}. Jalankan di terminal supaya ditanyakan, atau \
             isi sendiri; ambil di https://my.telegram.org/apps",
            path.display()
        );
    }
    // A copy of the example may have been changed in other places already.
    let text = ask_access(found.as_deref().unwrap_or(EXAMPLE))?;
    Ok(Text { text, new: true })
}

/// `false` only if the access data is plainly missing. Anything else wrong is for the loader,
/// which can say where.
fn has_access(config: &str) -> bool {
    let Ok(t) = config.parse::<toml::Table>() else { return true };
    let id = t.get("api_id").is_some_and(|v| v.as_integer() != Some(0));
    let hash = t.get("api_hash").is_some_and(|v| v.as_str() != Some(""));
    id && hash
}

fn ask_access(config: &str) -> Result<String> {
    println!("\nAmbil api_id dan api_hash di https://my.telegram.org/apps");
    let id = ask_for("api_id: ", |s| s.parse::<i32>().ok().filter(|n| *n > 0))?;
    let hash = ask_for("api_hash: ", |s| is_hash(s).then(|| s.to_string()))?;
    let mut out = set(config, "api_id", &id.to_string());
    out = set(&out, "api_hash", &format!("\"{hash}\""));
    let known = config.parse::<toml::Table>().is_ok_and(|t| t.contains_key("bot_token"));
    if !known && std::env::var_os("FERROBOT_BOT_TOKEN").is_none() {
        println!("Bot asisten membuat tombol bisa dipakai. Buat di @BotFather, lalu /setinline.");
        let token = ask_for("bot_token (Enter untuk lewati): ", |s| {
            (s.is_empty() || is_token(s)).then(|| s.to_string())
        })?;
        if !token.is_empty() {
            out = set(&out, "bot_token", &format!("\"{token}\""));
        }
    }
    println!();
    Ok(out)
}

/// Sets a value at the top level and keeps everything else, comments included.
pub fn set(config: &str, key: &str, value: &str) -> String {
    let line = format!("{key} = {value}");
    let top = config.lines().take_while(|l| !l.trim_start().starts_with('['));
    let is = |l: &str| l.split_once('=').is_some_and(|(k, _)| k.trim() == key);
    let lines: Vec<_> = top.collect();
    // Else the place where the example shows it, as a comment.
    let at = lines
        .iter()
        .position(|l| is(l))
        .or_else(|| lines.iter().position(|l| l.trim_start().strip_prefix('#').is_some_and(is)));
    let Some(at) = at else { return format!("{line}\n{config}") };
    let all = config.lines().enumerate().map(|(i, l)| if i == at { line.as_str() } else { l });
    all.collect::<Vec<_>>().join("\n") + "\n"
}

fn ask(label: &str) -> Result<String> {
    print!("{label}");
    std::io::stdout().flush()?;
    let mut line = String::new();
    if std::io::stdin().read_line(&mut line)? == 0 {
        bail!("dibatalkan");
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    #[test]
    fn values_go_into_the_example() {
        assert!(!has_access(EXAMPLE) && !has_access("") && !has_access("api_id = 5"));
        // Not ours to repair.
        assert!(has_access("api_id = ="));
        let token = "123456:AAabcdefghijklmnopqrstuvwxyz-_12345";
        let mut text = set(EXAMPLE, "api_id", "7");
        text = set(&text, "api_hash", "\"x\"");
        assert!(has_access(&text));
        assert_eq!(toml::from_str::<Config>(&text).unwrap().bot_token, None);
        text = set(&text, "bot_token", &format!("\"{token}\""));
        let c: Config = toml::from_str(&text).unwrap();
        assert_eq!((c.api_id, c.bot_token.as_deref()), (7, Some(token)));
        assert_eq!(text.lines().count(), EXAMPLE.lines().count());
    }

    #[test]
    fn sections_are_left_alone() {
        let old = " prefix= '!'\n[ai]\nurl = 'a'\nmodel = 'b'\n";
        let c: Config = toml::from_str(&set(old, "prefix", "'?'")).unwrap();
        assert!(c.prefix == '?' && c.ai.is_some_and(|a| a.url == "a"));
        assert!(set(old, "url", "1").starts_with("url = 1\n prefix"));
    }

    #[test]
    fn answers() {
        assert!(is_hash("0123456789abcdef0123456789abcdef") && !is_hash("abc") && !is_hash(""));
        assert!(is_token("123456:AAabcdefghijklmnopqrstuvwxyz-_12345"));
        assert!(!is_token("123456") && !is_token("1:\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"));
    }
}
