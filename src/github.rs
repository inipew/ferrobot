//! Files from GitHub releases, checked against the checksum that GitHub states.

use std::io::BufRead;
use std::path::Path;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::app::App;
use crate::ctx::Ctx;
use crate::plugins::files::{PROGRESS_EVERY, progress};

#[derive(Debug, Clone)]
pub struct Release {
    pub tag: String,
    pub page: String,
    pub notes: String,
    repo: String,
    assets: Value,
}

#[derive(Debug, Clone)]
pub struct Asset {
    pub url: String,
    pub size: u64,
    /// In hex.
    pub sha256: String,
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

impl Release {
    pub fn read(v: &Value, repo: &str) -> Self {
        Self {
            tag: text(&v["tag_name"]),
            page: text(&v["html_url"]),
            notes: text(&v["body"]),
            repo: repo.into(),
            assets: v["assets"].clone(),
        }
    }

    /// `tag`: a fixed one, or `None` for the newest release.
    pub async fn get(app: &App, repo: &str, tag: Option<&str>) -> Result<Self> {
        let which = tag.map_or("latest".into(), |t| format!("tags/{t}"));
        let url = format!("https://api.github.com/repos/{repo}/releases/{which}");
        let v = app.web.json(&url, &[]).await.map_err(|e| match e.to_string() {
            s if s.contains(" 404") => anyhow::anyhow!("belum ada rilis di github.com/{repo}"),
            _ => e.context("GitHub"),
        })?;
        Ok(Self::read(&v, repo))
    }

    pub fn asset(&self, name: &str) -> Result<Asset> {
        let files = self.assets.as_array().map(Vec::as_slice).unwrap_or_default();
        let file = files.iter().find(|a| a["name"] == name);
        let file = file.with_context(|| format!("rilis {} tidak punya {name}", self.tag))?;
        let url = text(&file["browser_download_url"]);
        if !url.starts_with(&format!("https://github.com/{}/releases/download/", self.repo)) {
            bail!("alamat file di rilis {} tidak dikenal", self.tag);
        }
        let sha256 = text(&file["digest"]).strip_prefix("sha256:").map(str::to_lowercase);
        Ok(Asset {
            url,
            size: file["size"].as_u64().unwrap_or(0),
            sha256: sha256.context("rilis itu tidak punya checksum")?,
        })
    }
}

/// Downloads to `path` and checks the content. Shows progress in `c`.
pub async fn download(
    app: &App,
    from: &Asset,
    path: &Path,
    max: u64,
    name: &str,
    c: Option<&Ctx>,
) -> Result<()> {
    let (start, mut shown) = (Instant::now(), Instant::now());
    let answer = app.web.get(&from.url).await?;
    app.web
        .save(answer, path, max, |done, total| {
            let show = shown.elapsed() > PROGRESS_EVERY;
            if show {
                shown = Instant::now();
            }
            async move {
                if let Some(c) = c.filter(|_| show) {
                    let _ = c.say(progress("⬇️", name, done, total, start)).await;
                }
            }
        })
        .await?;
    let (file, want) = (path.to_path_buf(), from.sha256.clone());
    tokio::task::spawn_blocking(move || {
        let mut hash = Sha256::new();
        let mut input = std::io::BufReader::with_capacity(256 * 1024, std::fs::File::open(&file)?);
        loop {
            let chunk = input.fill_buf()?;
            if chunk.is_empty() {
                break;
            }
            hash.update(chunk);
            let n = chunk.len();
            input.consume(n);
        }
        let got: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
        if got != want {
            bail!("file yang terunduh tidak cocok dengan checksum-nya, jadi tidak dipakai");
        }
        Ok(())
    })
    .await?
}

/// Lets everyone run a file, and only us change it.
pub fn executable(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
    }
    let _ = path;
    Ok(())
}
