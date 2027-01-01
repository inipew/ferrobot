use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub api_id: i32,
    #[serde(default)]
    pub api_hash: String,
    /// One character that starts a command, e.g. `.ping`.
    #[serde(default = "default_prefix")]
    pub prefix: char,
    /// Holds the session, database, downloads and scripts.
    #[serde(default = "default_data_dir")]
    pub data_dir: PathBuf,
    /// socks5://[user:pass@]host:port
    #[serde(default)]
    pub proxy: Option<String>,
    /// Token of a helper bot from @BotFather, which makes buttons possible.
    #[serde(default)]
    pub bot_token: Option<String>,
    /// For everything except Telegram, which has its own `proxy`. http:// or socks5://
    #[serde(default)]
    pub web_proxy: Option<String>,
    /// API key from combot.org, for the CAS spammer list. FERROBOT_CAS_KEY overrides it.
    #[serde(default)]
    pub cas_key: Option<String>,
    /// The yt-dlp program.
    #[serde(default = "default_ytdlp")]
    pub ytdlp: PathBuf,
    /// The program for `.tts`: a path to edge-tts or espeak-ng. Default: whichever is installed.
    #[serde(default)]
    pub tts: Option<PathBuf>,
    /// Where `.update` looks for releases, as owner/name on GitHub.
    #[serde(default = "default_update_repo")]
    pub update_repo: String,
    #[serde(default)]
    pub ai: Option<Ai>,
    /// Such as "Asia/Jakarta", for night mode and `{jam}`. Default: that of the system.
    #[serde(default)]
    pub timezone: Option<String>,
    /// Enables `.sh`. Anyone who can use your Telegram account can then run shell commands here.
    #[serde(default)]
    pub enable_shell: bool,
    #[serde(default = "default_shell_timeout")]
    pub shell_timeout_secs: u64,
}

/// A language model behind an OpenAI-compatible API.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ai {
    /// Up to and including the version, such as https://host/v1
    pub url: String,
    pub model: String,
    /// Not needed for a model on the same machine. FERROBOT_AI_KEY overrides it.
    #[serde(default)]
    pub key: Option<String>,
    /// Instructions for the model.
    #[serde(default)]
    pub prompt: Option<String>,
}

fn default_update_repo() -> String {
    "inipew/ferrobot".into()
}

fn default_ytdlp() -> PathBuf {
    "yt-dlp".into()
}
fn default_prefix() -> char {
    '.'
}
fn default_data_dir() -> PathBuf {
    "data".into()
}
fn default_shell_timeout() -> u64 {
    60
}

impl Config {
    /// Reads the TOML file (optional), then lets TG_API_ID / TG_API_HASH / FERROBOT_PROXY override it.
    pub fn load(path: &Path) -> Result<Self> {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
        };
        let mut cfg: Config =
            toml::from_str(&text).with_context(|| format!("invalid config {}", path.display()))?;
        if let Ok(v) = std::env::var("TG_API_ID") {
            cfg.api_id = v.parse().context("TG_API_ID is not a number")?;
        }
        if let Ok(v) = std::env::var("TG_API_HASH") {
            cfg.api_hash = v;
        }
        if let Ok(v) = std::env::var("FERROBOT_PROXY") {
            cfg.proxy = Some(v).filter(|v| !v.is_empty());
        }
        if let Ok(v) = std::env::var("FERROBOT_BOT_TOKEN") {
            cfg.bot_token = Some(v);
        }
        if let (Some(ai), Ok(v)) = (cfg.ai.as_mut(), std::env::var("FERROBOT_AI_KEY")) {
            ai.key = Some(v);
        }
        if let Ok(v) = std::env::var("FERROBOT_CAS_KEY") {
            cfg.cas_key = Some(v);
        }
        cfg.cas_key = cfg.cas_key.filter(|k| !k.trim().is_empty());
        cfg.bot_token = cfg.bot_token.filter(|t| !t.trim().is_empty());
        cfg.validate()?;
        cfg.zone()?;
        Ok(cfg)
    }

    fn validate(&self) -> Result<()> {
        if self.api_id <= 0 || self.api_hash.is_empty() {
            bail!(
                "api_id and api_hash are missing. Get them at https://my.telegram.org/apps, \
                 then set them in config.toml or TG_API_ID / TG_API_HASH"
            );
        }
        if self.prefix.is_alphanumeric() || self.prefix.is_whitespace() || self.prefix == '#' {
            bail!("prefix must be a symbol other than '#' (that one opens notes)");
        }
        Ok(())
    }

    pub fn zone(&self) -> Result<jiff::tz::TimeZone> {
        match &self.timezone {
            Some(name) => jiff::tz::TimeZone::get(name)
                .with_context(|| format!("timezone tidak dikenal: {name}")),
            None => Ok(jiff::tz::TimeZone::system()),
        }
    }

    pub fn session_file(&self) -> PathBuf {
        self.data_dir.join("session.json")
    }
    /// Logins for yt-dlp. As sensitive as the session.
    pub fn cookies_file(&self) -> PathBuf {
        self.data_dir.join("ytdlp-cookies.txt")
    }
    pub fn store_file(&self) -> PathBuf {
        self.data_dir.join("store.json")
    }
    pub fn downloads_dir(&self) -> PathBuf {
        self.data_dir.join("downloads")
    }
    pub fn scripts_dir(&self) -> PathBuf {
        self.data_dir.join("scripts")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_validation() {
        let c: Config = toml::from_str("api_id = 1\napi_hash = 'x'").unwrap();
        assert_eq!(c.prefix, '.');
        assert!(!c.enable_shell);
        c.validate().unwrap();
        let bad: Config = toml::from_str("api_id = 1\napi_hash = 'x'\nprefix = 'a'").unwrap();
        assert!(bad.validate().is_err());
        assert!(toml::from_str::<Config>("api_idd = 1").is_err());
    }

    #[test]
    fn example_config_parses() {
        toml::from_str::<Config>(include_str!("../config.example.toml")).unwrap();
    }
}
