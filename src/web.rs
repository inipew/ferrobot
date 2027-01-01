//! HTTP for everything that is not Telegram.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use reqwest::redirect::Policy;
use reqwest::{Client, Method, RequestBuilder, Response};
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::io::AsyncWriteExt;

pub struct Web {
    client: Client,
    /// Does not follow redirects by itself.
    strict: Client,
    /// Sends every request to a local server instead, as `http://<this>/<original host>/<path>`.
    #[cfg(test)]
    pub reroute: std::sync::Mutex<Option<String>>,
}

const LIMIT: usize = 5 * 1024 * 1024;

/// Without the address, which may be long and is known to whoever asked.
pub fn tidy(e: reqwest::Error) -> anyhow::Error {
    if e.is_timeout() {
        return anyhow!("server tidak menjawab tepat waktu");
    }
    if e.is_connect() {
        return anyhow!("tidak bisa terhubung ke server");
    }
    e.without_url().into()
}

impl Web {
    pub fn new(proxy: Option<&str>) -> Result<Self> {
        let builder = || -> Result<_> {
            let b = Client::builder()
                .user_agent(concat!("Ferrobot/", env!("CARGO_PKG_VERSION"), " (Telegram userbot)"))
                .connect_timeout(Duration::from_secs(10))
                .read_timeout(Duration::from_secs(30));
            Ok(match proxy {
                Some(p) => b.proxy(reqwest::Proxy::all(p).context("web_proxy tidak valid")?),
                None => b,
            })
        };
        Ok(Self {
            client: builder()?.build()?,
            strict: builder()?.redirect(Policy::none()).timeout(Duration::from_secs(20)).build()?,
            #[cfg(test)]
            reroute: Default::default(),
        })
    }

    fn address(&self, url: &str) -> Result<reqwest::Url> {
        let u = reqwest::Url::parse(url).context("alamat web tidak valid")?;
        if !matches!(u.scheme(), "http" | "https") {
            bail!("hanya alamat http dan https yang didukung");
        }
        #[cfg(test)]
        if let Some(to) = self.reroute.lock().unwrap().as_ref() {
            let query = u.query().map(|q| format!("?{q}")).unwrap_or_default();
            let host = u.host_str().unwrap_or_default();
            return Ok(format!("http://{to}/{host}{}{query}", u.path()).parse()?);
        }
        Ok(u)
    }

    /// For requests that need more than the methods here offer.
    pub fn request(&self, method: Method, url: &str) -> Result<RequestBuilder> {
        Ok(self.client.request(method, self.address(url)?))
    }

    async fn send(&self, r: RequestBuilder) -> Result<Response> {
        r.send().await.map_err(tidy)
    }

    pub async fn get(&self, url: &str) -> Result<Response> {
        let r = self.send(self.client.get(self.address(url)?)).await?;
        if !r.status().is_success() {
            bail!("server menjawab {}", r.status());
        }
        Ok(r)
    }

    /// `query` is encoded here; never paste user input into `url`.
    pub async fn json<T: DeserializeOwned>(&self, url: &str, query: &[(&str, &str)]) -> Result<T> {
        let r = self.send(self.client.get(self.address(url)?).query(query)).await?;
        serde_json::from_value(read_json(r).await?).context("jawaban server tidak dikenali")
    }

    /// The key goes into a header: addresses end up in logs.
    pub async fn json_with_key(
        &self,
        url: &str,
        query: &[(&str, &str)],
        key: &str,
    ) -> Result<Value> {
        let r = self.client.get(self.address(url)?).query(query).bearer_auth(key);
        read_json(self.send(r).await?).await
    }

    pub async fn post_text(&self, url: &str, text: String) -> Result<(u16, String)> {
        let r = self.send(self.client.post(self.address(url)?).body(text)).await?;
        let status = r.status();
        if !status.is_success() {
            bail!("server menjawab {status}");
        }
        Ok((status.as_u16(), String::from_utf8_lossy(&body(r, 10_000).await?).trim().to_string()))
    }

    pub async fn post_json(&self, url: &str, key: Option<&str>, v: &Value) -> Result<Value> {
        // Language models take their time before the first byte.
        let slow = Duration::from_secs(180);
        let mut r = self.client.post(self.address(url)?).json(v).timeout(slow);
        if let Some(k) = key {
            r = r.bearer_auth(k);
        }
        let r = self.send(r).await?;
        read_json(r).await
    }

    /// For scripts: HTTPS to these hosts only, also after a redirect.
    pub async fn fetch(
        &self,
        url: &str,
        query: &[(String, String)],
        hosts: &[String],
        also: Option<u16>,
    ) -> Result<String> {
        let mut next = reqwest::Url::parse(url).context("alamat web tidak valid")?;
        if !query.is_empty() {
            next.query_pairs_mut().extend_pairs(query);
        }
        for _ in 0..4 {
            let host = next.host_str().unwrap_or_default();
            if next.scheme() != "https" || next.port().is_some() || !hosts.iter().any(|h| h == host)
            {
                bail!(
                    "skrip ini tidak boleh membuka {}://{host}. Yang diizinkan: {}",
                    next.scheme(),
                    if hosts.is_empty() { "tidak ada".into() } else { hosts.join(", ") }
                );
            }
            let r = self.send(self.strict.get(self.address(next.as_str())?)).await?;
            let status = r.status();
            if status.is_redirection()
                && let Some(to) = r.headers().get("location").and_then(|l| l.to_str().ok())
            {
                next = next.join(to).context("server mengalihkan ke alamat yang tidak valid")?;
                continue;
            }
            let body = body(r, 200 * 1024).await?;
            if !status.is_success() && also != Some(status.as_u16()) {
                bail!(
                    "server menjawab {status}{}",
                    reason(serde_json::from_slice(&body).ok().as_ref())
                );
            }
            return Ok(String::from_utf8_lossy(&body).into_owned());
        }
        bail!("server terus mengalihkan ke alamat lain")
    }

    pub async fn bytes(&self, url: &str) -> Result<Vec<u8>> {
        body(self.get(url).await?, LIMIT).await
    }

    /// Streams into a file. `progress` gets the bytes so far and the total, if known.
    pub async fn save<F: Future<Output = ()>>(
        &self,
        r: Response,
        path: &Path,
        max: u64,
        mut progress: impl FnMut(u64, Option<u64>) -> F,
    ) -> Result<u64> {
        let total = r.content_length();
        if total.is_some_and(|t| t > max) {
            bail!("file terlalu besar");
        }
        let mut file = tokio::fs::File::create(path).await?;
        let (mut r, mut done) = (r, 0);
        while let Some(chunk) = r.chunk().await.map_err(tidy)? {
            done += chunk.len() as u64;
            if done > max {
                bail!("file terlalu besar");
            }
            file.write_all(&chunk).await?;
            progress(done, total).await;
        }
        file.flush().await?;
        Ok(done)
    }
}

/// What the server says went wrong, in the forms that are common.
fn reason(v: Option<&Value>) -> String {
    let Some(v) = v else { return String::new() };
    let found =
        [&v["error"]["message"], &v["message"], &v["reason"], &v["error"], &v["description"]];
    let text = found.iter().find_map(|x| x.as_str()).unwrap_or_default();
    if text.is_empty() { String::new() } else { format!(": {}", crate::ui::truncate(text, 300)) }
}

async fn read_json(r: Response) -> Result<Value> {
    let status = r.status();
    let v: Option<Value> = serde_json::from_slice(&body(r, LIMIT).await?).ok();
    match v {
        Some(v) if status.is_success() => Ok(v),
        v => bail!("server menjawab {status}{}", reason(v.as_ref())),
    }
}

async fn body(mut r: Response, max: usize) -> Result<Vec<u8>> {
    let mut out = vec![];
    while let Some(chunk) = r.chunk().await.map_err(tidy)? {
        if out.len() + chunk.len() > max {
            bail!("jawaban server terlalu besar");
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}
