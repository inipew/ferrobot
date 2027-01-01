//! Removes the results of small commands after a while, so that they do not pile up in chats.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use tracing::debug;

use crate::app::MARK;
use crate::cmd;
use crate::ctx::Ctx;
use crate::plugin::{Command, Plugin};
use crate::ui::{Text, code, flatten, raw};
use crate::util::{fmt_duration, parse_duration};

const NS: &str = "autodel";
/// Commands switched on or off one by one: name -> whether to remove.
const CHOICES: &str = "autodel:command";
const DEFAULT: Duration = Duration::from_secs(30);
/// Results that are looked at once. Nothing that someone may want to keep.
const SMALL: &[&str] = &[
    "help", "ping", "alive", "status", "tasks", "cancel", "id", "deps", "alias", "autodel",
    "sysinfo",
];
/// What the bot writes into a panel when its close button is pressed.
const CLOSED: &str = "✖️ Ditutup";

pub struct AutoDel;

impl Plugin for AutoDel {
    fn name(&self) -> &'static str {
        "autodel"
    }
    fn commands(&self) -> Vec<Command> {
        vec![cmd!(
            Owner,
            ["autodel"],
            "[on|off|30s|perintah]",
            "Hapus hasil perintah kecil dan pesan error secara otomatis setelah beberapa saat. Tulis \
             nama perintah untuk menambah atau mengeluarkannya",
            autodel
        )]
    }
}

fn delay(c: &Ctx) -> Duration {
    c.app.store.get(NS, "delay").map_or(DEFAULT, Duration::from_secs)
}

fn included(c: &Ctx, name: &str) -> bool {
    c.app.store.get(CHOICES, name).unwrap_or_else(|| SMALL.contains(&name))
}

async fn autodel(c: &Ctx) -> Result<()> {
    let p = c.app.config.prefix;
    let arg = c.args.trim_start_matches(p).to_lowercase();
    match arg.as_str() {
        "" => {}
        "on" => c.app.store.set(NS, "on", &true)?,
        "off" => drop(c.app.store.remove(NS, "on")?),
        a if a.starts_with(|x: char| x.is_ascii_digit()) => {
            let d = parse_duration(a)
                .filter(|d| (5..=86400).contains(&d.as_secs()))
                .context("waktunya antara 5 detik dan 1 hari. Contoh: `.autodel 30s`")?;
            c.app.store.set(NS, "delay", &d.as_secs())?;
            c.app.store.set(NS, "on", &true)?;
        }
        a => {
            let Some(cmd) = c.app.registry.find(a) else {
                bail!(
                    "tidak ada perintah {a}. Contoh: `.autodel on`, `.autodel 30s`, atau `.autodel ping`"
                );
            };
            let name = cmd.names[0];
            c.app.store.set(CHOICES, name, &!included(c, name))?;
        }
    }
    let on = c.app.store.has(NS, "on");
    let all = c.app.registry.plugins.iter().flat_map(|(_, cmds)| cmds);
    let names: Vec<_> = all
        .map(|cmd| cmd.names[0])
        .filter(|n| included(c, n))
        .map(|n| code(n).to_string())
        .collect();
    let text = Text::new()
        .title("🧽 Hapus otomatis")
        .field("Keadaan", if on { "aktif" } else { "mati" })
        .field("Setelah", fmt_duration(delay(c)))
        .blank()
        .line(raw(format!("Hasil {} dan semua pesan error", names.join(" "))))
        .hint(format!("Tambah atau keluarkan: {p}autodel whois"));
    c.show(text).await
}

/// Called after every command.
pub fn after(c: &Ctx, name: &str, failed: bool) {
    if !c.app.store.has(NS, "on") {
        return;
    }
    let name = c.app.registry.find(name).map_or(name, |cmd| cmd.names[0]);
    if !failed && !included(c, name) {
        return;
    }
    let Some((id, text)) = c.shown() else { return };
    let (app, msg, wait) = (c.app.clone(), c.msg.clone(), delay(c));
    tokio::spawn(async move {
        tokio::time::sleep(wait).await;
        let done: Result<()> = async {
            let chat = app.chat_of(&msg).await?;
            let found = app.client.get_messages_by_id(chat, &[id]).await?;
            // The owner may have corrected a mistyped command by editing it, or be using the
            // buttons of a panel. Then it is not the message any more that was to go.
            let Some(m) = found.into_iter().flatten().next().map(flatten) else { return Ok(()) };
            let m = app.whole(&m).await;
            // A rich message has no fixed line breaks, and carries the mark anywhere.
            let bare = |s: &str| s.replace(|c: char| c.is_whitespace() || c == MARK, "");
            if bare(m.text()) == bare(&text) || m.text().ends_with(CLOSED) {
                app.client.delete_messages(chat, &[id]).await?;
            }
            Ok(())
        }
        .await;
        if let Err(e) = done {
            debug!("autodel: {e:#}");
        }
    });
}
