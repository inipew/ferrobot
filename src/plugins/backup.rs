use std::collections::BTreeMap;

use anyhow::{Context, Result, bail};
use grammers_client::media::Media;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::cmd;
use crate::ctx::Ctx;
use crate::plugin::{Command, Plugin};

const MAX: usize = 20 * 1024 * 1024;
const FORMAT: &str = "ferrobot-backup-1";

pub struct Backup;

impl Plugin for Backup {
    fn name(&self) -> &'static str {
        "backup"
    }
    fn commands(&self) -> Vec<Command> {
        vec![
            cmd!(
                Owner,
                ["backup"],
                "",
                "Kirim backup pengaturan, notes, filter dan script ke chat log (tanpa session)",
                backup
            ),
            cmd!(
                Owner,
                ["restore"],
                "",
                "Pulihkan dari file backup yang di-reply. Mengganti semua data sekarang",
                restore
            ),
        ]
    }
}

#[derive(Serialize, Deserialize)]
struct Archive {
    format: String,
    store: Value,
    scripts: BTreeMap<String, String>,
}

async fn backup(c: &Ctx) -> Result<()> {
    let a = Archive {
        format: FORMAT.into(),
        store: c.app.store.export(),
        scripts: c.app.scripts.sources()?,
    };
    c.app.log_file("ferrobot-backup.json", &serde_json::to_vec_pretty(&a)?).await?;
    c.say("💾 Backup dikirim ke chat log").await
}

async fn restore(c: &Ctx) -> Result<()> {
    let m = c.need_reply().await?;
    // A backup also decides who is a sudo user, so a file made by someone else is not accepted.
    if !c.app.is_mine(&m) || m.forward_header().is_some() || m.via_bot_id().is_some() {
        bail!("file backup harus kiriman kamu sendiri, bukan forward");
    }
    let Some(Media::Document(doc)) = m.media() else { bail!("reply ke file backup") };
    if doc.size().is_none_or(|s| s > MAX) {
        bail!("file terlalu besar");
    }
    let mut bytes = vec![];
    let mut it = c.app.client.iter_download(&doc);
    while let Some(chunk) = it.next().await? {
        bytes.extend(chunk);
        if bytes.len() > MAX {
            bail!("file terlalu besar");
        }
    }
    let a: Archive = serde_json::from_slice(&bytes).context("itu bukan file backup Ferrobot")?;
    if a.format != FORMAT {
        bail!("format backup tidak dikenal: {}", a.format);
    }
    c.app.store.import(a.store)?;
    let (mut done, mut failed) = (0, vec![]);
    for (name, src) in &a.scripts {
        match c.app.scripts.install(name, src) {
            Ok(()) => done += 1,
            Err(e) => failed.push(format!("{name}: {e:#}")),
        }
    }
    let mut out = format!("✅ Data dipulihkan, {done} script dipasang");
    for f in failed {
        out += &format!("\n⚠️ {}", crate::util::esc(&f));
    }
    c.say(out).await
}
