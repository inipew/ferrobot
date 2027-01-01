//! Files from GitHub releases, checked against the checksum that GitHub states.

use std::io::BufRead;
use std::path::Path;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use serde::Deserialize;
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
    assets: Vec<File>,
}

/// A release as GitHub describes it.
#[derive(Deserialize)]
pub struct Reply {
    tag_name: String,
    html_url: String,
    /// `null` for a release without notes.
    body: Option<String>,
    assets: Vec<File>,
}

#[derive(Debug, Clone, Deserialize)]
struct File {
    name: String,
    size: u64,
    browser_download_url: String,
    /// `null` for files from before GitHub computed checksums.
    digest: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Asset {
    pub url: String,
    pub size: u64,
    /// In hex.
    pub sha256: String,
}

impl Release {
    pub fn new(r: Reply, repo: &str) -> Self {
        Self {
            tag: r.tag_name,
            page: r.html_url,
            notes: r.body.unwrap_or_default(),
            repo: repo.into(),
            assets: r.assets,
        }
    }

    /// `tag`: a fixed one, or `None` for the newest release.
    pub async fn get(app: &App, repo: &str, tag: Option<&str>) -> Result<Self> {
        let which = tag.map_or("latest".into(), |t| format!("tags/{t}"));
        let url = format!("https://api.github.com/repos/{repo}/releases/{which}");
        let reply = app.web.json(&url, &[]).await.map_err(|e| match e.to_string() {
            s if s.contains(" 404") => anyhow::anyhow!("belum ada rilis di github.com/{repo}"),
            _ => e.context("GitHub"),
        })?;
        Ok(Self::new(reply, repo))
    }

    pub fn asset(&self, name: &str) -> Result<Asset> {
        let file = self.assets.iter().find(|a| a.name == name);
        let file = file.with_context(|| format!("rilis {} tidak punya {name}", self.tag))?;
        let url = &file.browser_download_url;
        if !url.starts_with(&format!("https://github.com/{}/releases/download/", self.repo)) {
            bail!("alamat file di rilis {} tidak dikenal", self.tag);
        }
        let sha256 = file.digest.as_deref().and_then(|d| d.strip_prefix("sha256:"));
        Ok(Asset {
            url: url.clone(),
            size: file.size,
            sha256: sha256.context("rilis itu tidak punya checksum")?.to_lowercase(),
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
