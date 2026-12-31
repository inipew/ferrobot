use std::fmt::Write;
use std::time::Instant;

use anyhow::{Result, bail};
use grammers_client::tl;

use crate::app::Control;
use crate::cmd;
use crate::ctx::{Ctx, split_first};
use crate::dispatch::SUDO;
use crate::plugin::{Access, Command, Plugin};
use crate::util::{esc, fmt_bytes, fmt_duration};

pub struct Core;

impl Plugin for Core {
    fn name(&self) -> &'static str {
        "core"
    }
    fn commands(&self) -> Vec<Command> {
        vec![
            cmd!(Sudo, ["help"], "[command]", "Daftar command atau detail satu command", help),
            cmd!(Sudo, ["ping"], "", "Ukur latensi MTProto", ping),
            cmd!(Sudo, ["alive"], "", "Status userbot dan mesin", alive),
            cmd!(Owner, ["sudo"], "[add|del]", "Kelola user yang boleh memakai command", sudo),
            cmd!(Owner, ["restart"], "", "Mulai ulang userbot", restart),
            cmd!(Owner, ["shutdown"], "", "Matikan userbot", shutdown),
        ]
    }
}

async fn help(c: &Ctx) -> Result<()> {
    let p = c.app.config.prefix;
    let wanted = c.args.trim_start_matches(p).to_lowercase();
    if !wanted.is_empty() {
        let Some(cmd) = c.app.registry.find(&wanted) else {
            if let Some((n, h)) = c.app.scripts.list().into_iter().find(|(n, _)| *n == wanted) {
                return c.say(format!("<code>{p}{n}</code> (script)\n{}", esc(&h))).await;
            }
            bail!("tidak ada command {wanted}");
        };
        let mut out =
            format!("<code>{p}{} {}</code>\n{}", cmd.names[0], esc(cmd.usage), esc(cmd.help));
        if cmd.names.len() > 1 {
            write!(out, "\nAlias: {}", cmd.names[1..].join(", "))?;
        }
        if cmd.access == Access::Sudo {
            out += "\nBisa dipakai sudo user";
        }
        return c.say(out).await;
    }
    let mut out = String::from("<b>🦀 Ferrobot</b>\n");
    for (plugin, cmds) in &c.app.registry.plugins {
        let names: Vec<_> = cmds.iter().map(|c| format!("<code>{}</code>", c.names[0])).collect();
        write!(out, "\n<b>{}</b>: {}", plugin.name(), names.join(" "))?;
    }
    let scripts = c.app.scripts.list();
    if !scripts.is_empty() {
        let names: Vec<_> = scripts.iter().map(|(n, _)| format!("<code>{n}</code>")).collect();
        write!(out, "\n<b>script kamu</b>: {}", names.join(" "))?;
    }
    write!(out, "\n\nDetail: <code>{p}help ban</code>")?;
    c.say(out).await
}

async fn ping(c: &Ctx) -> Result<()> {
    let t = Instant::now();
    c.app.client.invoke(&tl::functions::help::GetNearestDc {}).await?;
    let rpc = t.elapsed();
    let t = Instant::now();
    c.say("🏓 …").await?;
    let edit = t.elapsed();
    c.say(format!(
        "🏓 <b>Pong</b>\nRPC: <code>{} ms</code>\nEdit: <code>{} ms</code>",
        rpc.as_millis(),
        edit.as_millis()
    ))
    .await
}

fn proc_kib(file: &str, key: &str) -> Option<u64> {
    let text = std::fs::read_to_string(file).ok()?;
    let line = text.lines().find(|l| l.starts_with(key))?;
    line.split_whitespace().nth(1)?.parse().ok()
}

async fn alive(c: &Ctx) -> Result<()> {
    let mut out = format!(
        "<b>🦀 Ferrobot {}</b>\nAkun: {}\nUptime: {}\nPlatform: {} {}",
        env!("CARGO_PKG_VERSION"),
        esc(&c.app.me.name),
        fmt_duration(c.app.started.elapsed()),
        std::env::consts::OS,
        std::env::consts::ARCH,
    );
    // Linux and Android only; other systems just skip these lines.
    if let Some(rss) = proc_kib("/proc/self/status", "VmRSS:") {
        write!(out, "\nRAM bot: {}", fmt_bytes(rss * 1024))?;
    }
    if let (Some(total), Some(free)) = (
        proc_kib("/proc/meminfo", "MemTotal:"),
        proc_kib("/proc/meminfo", "MemAvailable:"),
    ) {
        let used = total.saturating_sub(free) * 1024;
        write!(out, "\nRAM mesin: {} / {}", fmt_bytes(used), fmt_bytes(total * 1024))?;
    }
    if let Ok(load) = std::fs::read_to_string("/proc/loadavg") {
        let l: Vec<_> = load.split_whitespace().take(3).collect();
        write!(out, "\nLoad: {}", l.join(" "))?;
    }
    c.say(out).await
}

async fn sudo(c: &Ctx) -> Result<()> {
    let (action, _) = split_first(&c.args);
    match action {
        "" => {
            let mut out = String::from("<b>Sudo user</b>");
            for id in c.app.store.keys(SUDO) {
                let name: String = c.app.store.get(SUDO, &id).unwrap_or_default();
                write!(out, "\n• {} <code>{id}</code>", esc(&name))?;
            }
            write!(out, "\n\nReply: <code>{}sudo add</code>", c.app.config.prefix)?;
            c.say(out).await
        }
        "add" | "del" => {
            // Reply only: a permission this broad should not hinge on a typed name.
            if c.reply().await?.is_none() {
                bail!("reply ke pesan orangnya");
            }
            let t = c.other_target().await?;
            let key = t.peer.id.to_string();
            if action == "add" {
                c.app.store.set(SUDO, &key, &t.name)?;
                c.say(format!("✅ {} sekarang sudo user", t.link())).await
            } else {
                c.app.store.remove(SUDO, &key)?;
                c.say(format!("✅ {} bukan lagi sudo user", t.link())).await
            }
        }
        _ => bail!("pakai: sudo [add|del]"),
    }
}

async fn restart(c: &Ctx) -> Result<()> {
    if cfg!(not(unix)) {
        bail!("restart hanya didukung di Linux/Android");
    }
    c.say("♻️ Memulai ulang…").await?;
    c.app.store.set("core", "restarted_from", &(c.chat().await?, c.msg.id()))?;
    c.app.control.send(Control::Restart).await?;
    Ok(())
}

async fn shutdown(c: &Ctx) -> Result<()> {
    c.say("👋 Userbot dimatikan").await?;
    c.app.control.send(Control::Shutdown).await?;
    Ok(())
}
