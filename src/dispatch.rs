use std::sync::Arc;

use anyhow::Result;
use grammers_client::InvocationError;
use grammers_client::message::Message;
use grammers_session::types::PeerId;
use tracing::{debug, warn};

use crate::app::{App, MARK};
use crate::ctx::Ctx;
use crate::plugin::{Access, Event, Flow, parse_command};
use crate::util::esc;

pub const SUDO: &str = "sudo";

pub async fn handle(app: Arc<App>, msg: Message) {
    // Our own automated output, see `MARK`.
    if msg.text().starts_with(MARK) {
        return;
    }
    let mine = app.is_mine(&msg);

    if may_command(&msg)
        && let Some((name, args)) = parse_command(msg.text(), app.config.prefix)
    {
        let args = args.to_string();
        if let Some(cmd) = app.registry.find(&name) {
            if allowed(mine, cmd.access, is_sudo(&app, msg.sender_id())) {
                debug!(command = name, "running");
                let ctx = Ctx::new(app.clone(), msg, mine, args);
                let result = (cmd.run)(&ctx).await;
                report(&ctx, &name, result).await;
                return;
            }
        } else if mine && app.scripts.has(&name) {
            let ctx = Ctx::new(app.clone(), msg, mine, args);
            let result = crate::plugins::scripts::run_script(&ctx, &name).await;
            report(&ctx, &name, result).await;
            return;
        }
    }

    let ev = Event { app: &app, msg: &msg, mine };
    for (plugin, _) in &app.registry.plugins {
        match plugin.on_message(&ev).await {
            Ok(Flow::Continue) => {}
            Ok(Flow::Stop) => break,
            Err(e) => warn!(plugin = plugin.name(), "{e:#}"),
        }
    }
}

/// Forwards and inline-bot results carry text the owner did not write, although Telegram marks
/// them as outgoing. Running them would let anyone hand the owner a command to forward.
fn may_command(msg: &Message) -> bool {
    msg.forward_header().is_none() && msg.via_bot_id().is_none() && msg.action().is_none()
}

pub fn allowed(mine: bool, access: Access, sudo: bool) -> bool {
    mine || (sudo && access == Access::Sudo)
}

fn is_sudo(app: &App, sender: Option<PeerId>) -> bool {
    sender.is_some_and(|id| app.store.has(SUDO, &id.to_string()))
}

async fn report(ctx: &Ctx, name: &str, result: Result<()>) {
    let Err(e) = result else { return };
    warn!(command = name, "{e:#}");
    if let Err(e) = ctx.say(format!("❌ {}", esc(&explain(&e)))).await {
        warn!(command = name, "could not report the error: {e:#}");
    }
}

/// Turns the most common Telegram errors into something readable.
fn explain(e: &anyhow::Error) -> String {
    if let Some(InvocationError::Rpc(rpc)) = e.downcast_ref::<InvocationError>() {
        let known = match rpc.name.as_str() {
            "CHAT_ADMIN_REQUIRED" | "RIGHT_FORBIDDEN" => "butuh hak admin untuk itu",
            "USER_ADMIN_INVALID" => "tidak bisa: dia admin",
            "USER_NOT_PARTICIPANT" => "dia bukan anggota grup ini",
            "CHAT_INVALID" => "grup biasa tidak mendukung ini, ubah dulu ke supergroup",
            "MESSAGE_DELETE_FORBIDDEN" => "pesan itu tidak bisa dihapus",
            "CHAT_FORWARDS_RESTRICTED" => "chat ini melarang forward/simpan konten",
            "FLOOD_WAIT" => {
                return format!("kena limit Telegram, coba lagi {} detik", rpc.value.unwrap_or(0));
            }
            "STICKER_EMOJI_INVALID" => "emoji itu tidak bisa dipakai untuk sticker",
            "PACK_TITLE_INVALID" => "judul pack tidak valid",
            "STICKER_INVALID" | "STICKERSET_INVALID" => "sticker itu bukan dari pack milikmu",
            _ => return format!("Telegram: {}", rpc.name),
        };
        return known.into();
    }
    format!("{e:#}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn access_rules() {
        assert!(allowed(true, Access::Owner, false));
        assert!(!allowed(false, Access::Owner, true));
        assert!(allowed(false, Access::Sudo, true));
        assert!(!allowed(false, Access::Sudo, false));
    }
}
