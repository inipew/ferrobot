use std::fmt::Write;

use anyhow::{Context, Result, bail};
use grammers_client::media::Media;
use rhai::Map;

use crate::cmd;
use crate::ctx::{Ctx, peer_name};
use crate::plugin::{Command, Plugin};
use crate::util::esc;

const MAX_SCRIPT: usize = 256 * 1024;

pub struct ScriptPlugin;

impl Plugin for ScriptPlugin {
    fn name(&self) -> &'static str {
        "scripts"
    }
    fn commands(&self) -> Vec<Command> {
        vec![
            cmd!(Owner, ["eval", "calc"], "<kode>", "Jalankan ekspresi Rhai, misalnya 2 ** 10", eval),
            cmd!(Owner, ["install"], "", "Pasang file .rhai yang di-reply sebagai command", install),
            cmd!(Owner, ["uninstall"], "<nama>", "Hapus script", uninstall),
            cmd!(Owner, ["reload"], "", "Baca ulang folder scripts", reload),
        ]
    }
}

pub async fn run_script(c: &Ctx, name: &str) -> Result<()> {
    let reply = c.reply().await?;
    let mut m = Map::new();
    let mut put = |k: &str, v: String| m.insert(k.into(), v.into());
    put("args", c.args.clone());
    put("chat_id", c.msg.peer_id().to_string());
    put("chat", c.msg.peer().map(peer_name).unwrap_or_default());
    put("me", c.app.me.name.clone());
    put("reply", reply.as_ref().map(|r| r.text().to_string()).unwrap_or_default());
    put("reply_name", reply.as_ref().and_then(|r| r.sender()).map(peer_name).unwrap_or_default());
    match c.app.scripts.run(name, m).await? {
        None => c.delete_command().await,
        Some(o) if o.text.trim().is_empty() => bail!("script tidak menghasilkan teks"),
        Some(o) if o.html => c.say(o.text).await,
        Some(o) => c.say(esc(&o.text)).await,
    }
}

async fn eval(c: &Ctx) -> Result<()> {
    if c.args.is_empty() {
        bail!("pakai: eval <kode>");
    }
    let out = c.app.scripts.eval(c.args.clone()).await?;
    c.say(format!(
        "<pre>{}</pre>\n<b>=</b> <code>{}</code>",
        esc(&c.args),
        esc(if out.is_empty() { "()" } else { &out })
    ))
    .await
}

async fn install(c: &Ctx) -> Result<()> {
    let m = c.need_reply().await?;
    let Some(Media::Document(doc)) = m.media() else { bail!("reply ke file .rhai") };
    let name = doc
        .name()
        .and_then(|n| n.strip_suffix(".rhai"))
        .context("reply ke file .rhai")?
        .to_lowercase();
    if c.app.registry.find(&name).is_some() {
        bail!("{name} bentrok dengan command bawaan");
    }
    if doc.size().is_none_or(|s| s > MAX_SCRIPT) {
        bail!("script terlalu besar");
    }
    let mut src = vec![];
    let mut it = c.app.client.iter_download(&doc);
    while let Some(chunk) = it.next().await? {
        src.extend(chunk);
        if src.len() > MAX_SCRIPT {
            bail!("script terlalu besar");
        }
    }
    let src = String::from_utf8(src).context("file itu bukan teks UTF-8")?;
    c.app.scripts.install(&name, &src)?;
    c.say(format!("🧩 Terpasang: <code>{}{name}</code>", c.app.config.prefix)).await
}

async fn uninstall(c: &Ctx) -> Result<()> {
    let name = c.args.to_lowercase();
    c.app.scripts.uninstall(&name)?;
    c.say(format!("🗑 <code>{}</code> dihapus", esc(&name))).await
}

async fn reload(c: &Ctx) -> Result<()> {
    let (n, errors) = c.app.scripts.reload(|n| c.app.registry.find(n).is_some())?;
    let mut out = format!("🧩 {n} script dimuat");
    for e in errors {
        write!(out, "\n⚠️ {}", esc(&e))?;
    }
    c.say(out).await
}
