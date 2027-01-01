use std::sync::Arc;

use anyhow::{Result, anyhow};
use grammers_client::InvocationError;
use grammers_client::message::Message;
use grammers_client::update::Update;
use grammers_session::types::PeerId;
use tokio::task::JoinHandle;
use tracing::{debug, warn};

use crate::app::{App, MARK};
use crate::ctx::{Ctx, split_first};
use crate::plugin::{Access, BoxFuture, Event, Flow, parse_command};
use crate::tasks::Single;
use crate::ui::flatten;
use crate::util::{PANICKED, caught, esc, lock};

pub const SUDO: &str = "sudo";
pub const ALIAS: &str = "alias";
/// Seconds after sending in which an edit can still start a command.
const EDIT_WINDOW: i64 = 600;

pub async fn on_update(app: Arc<App>, update: Update) {
    match update {
        Update::NewMessage(m) => handle(app, m.into_inner()).await,
        Update::MessageEdited(m) => edited(app, m.into_inner()).await,
        _ => {}
    }
}

pub async fn handle(app: Arc<App>, msg: Message) {
    let msg = flatten(msg);
    let mine = app.is_mine(&msg);
    if automatic(&app, &msg, mine) {
        return;
    }
    if let Some(call) = find(&app, &msg, mine) {
        return run(app, msg, mine, call).await;
    }

    let ev = Event { app: &app, msg: &msg, mine };
    for (plugin, _) in &app.registry.plugins {
        let Some(done) = caught(plugin.on_message(&ev)).await else { continue };
        match done {
            Ok(Flow::Continue) => {}
            Ok(Flow::Stop) => break,
            Err(e) => warn!(plugin = plugin.name(), "{e:#}"),
        }
    }
}

/// Our own automated output, see `MARK`. Only from us: anyone can put that character into a
/// message, and must not get past pmpermit, captcha and the group rules with it.
fn automatic(app: &App, msg: &Message, mine: bool) -> bool {
    let ours = || mine || app.assistant.get().is_some_and(|b| Some(b.id) == msg.sender_id());
    // In a rich message, something like a bullet may come before it.
    let marked = match msg.rich_message() {
        Some(_) => msg.text().contains(MARK),
        None => msg.text().starts_with(MARK),
    };
    marked && ours()
}

/// Lets the owner fix a mistyped command by editing it.
///
/// Telegram also reports an "edit" when a link preview loads or someone reacts. The text is then
/// the same as before, and running it again could repeat something like a ban or a download.
async fn edited(app: Arc<App>, msg: Message) {
    let msg = flatten(msg);
    let mine = app.is_mine(&msg);
    if msg.edit_hide() || automatic(&app, &msg, mine) {
        return;
    }
    if !mine {
        let ev = Event { app: &app, msg: &msg, mine: false };
        for (plugin, _) in &app.registry.plugins {
            if let Some(Err(e)) = caught(plugin.on_edit(&ev)).await {
                warn!(plugin = plugin.name(), "{e:#}");
            }
        }
        return;
    }
    if app.now().timestamp().as_second() - msg.date().as_second() >= EDIT_WINDOW {
        return;
    }
    let key = (msg.peer_id(), msg.id());
    let same = lock(&app.ran).iter().any(|(k, text)| *k == key && text == msg.text());
    if !same && let Some(call) = find(&app, &msg, true) {
        run(app, msg, true, call).await;
    }
}

enum What {
    Builtin(for<'a> fn(&'a Ctx) -> BoxFuture<'a, Result<()>>),
    Script,
}

struct Call {
    name: String,
    args: String,
    what: What,
}

/// The command in a message, if its author may use it.
fn find(app: &App, msg: &Message, mine: bool) -> Option<Call> {
    // Commands are typed. A rich message is a document, perhaps written by someone else.
    if !may_command(msg) || msg.rich_message().is_some() {
        return None;
    }
    let (mut name, args) = parse_command(msg.text(), app.config.prefix)?;
    let mut args = args.to_string();
    // Aliases are for the owner: a sudo user must not reach anything through them.
    if mine && let Some(target) = app.store.get::<String>(ALIAS, &name) {
        (name, args) = expand(&target, &args);
    }
    if let Some(cmd) = app.registry.find(&name) {
        let ok = allowed(mine, cmd.access, is_sudo(app, msg.sender_id()));
        return ok.then_some(Call { name, args, what: What::Builtin(cmd.run) });
    }
    (mine && app.scripts.has(&name)).then_some(Call { name, args, what: What::Script })
}

/// `b` = `ban 1d`, called as `.b spam` -> (`ban`, `1d spam`)
fn expand(target: &str, args: &str) -> (String, String) {
    let (name, preset) = split_first(target);
    (name.to_lowercase(), format!("{preset} {args}").trim().to_string())
}

async fn run(app: Arc<App>, msg: Message, mine: bool, call: Call) {
    debug!(command = call.name, "running");
    {
        let mut ran = lock(&app.ran);
        if ran.len() == 200 {
            ran.pop_front();
        }
        ran.push_back(((msg.peer_id(), msg.id()), msg.text().to_string()));
    }
    let ticket = app.tasks.start(&call.name, &call.args, msg.peer_id(), msg.id());
    let ctx = Ctx::new(app.clone(), msg, mine, call.args);
    let work = async {
        match call.what {
            What::Builtin(f) => f(&ctx).await,
            // Boxed like the commands: it is large, and would make every update as large.
            What::Script => Box::pin(crate::plugins::scripts::run_script(&ctx, &call.name)).await,
        }
    };
    // Dropping `work` is what stops it, so commands clean up after themselves in `Drop`.
    let result = tokio::select! {
        r = caught(work) => r.unwrap_or_else(|| Err(anyhow!(PANICKED))),
        _ = ticket.cancelled() => Err(anyhow!("dibatalkan")),
    };
    drop(ticket);
    let failed = result.is_err();
    report(&ctx, &call.name, result).await;
    crate::plugins::autodel::after(&ctx, &call.name, failed);
}

/// Timed work of the plugins. Each has its own, never more than once at a time: one that waits
/// for a slow network, or panics, must not hold up the others.
pub struct Timer(Vec<Single>);

impl Timer {
    pub fn new(app: &App) -> Self {
        Self(app.registry.plugins.iter().map(|_| Single::default()).collect())
    }

    /// Starts a round and returns what it started.
    pub fn round(&self, app: &Arc<App>) -> Vec<JoinHandle<()>> {
        let start = |(i, job): (usize, &Single)| {
            let app = app.clone();
            job.start(
                self.name(&app, i),
                async move { app.registry.plugins[i].0.on_tick(&app).await },
            )
        };
        self.0.iter().enumerate().filter_map(start).collect()
    }

    fn name(&self, app: &App, i: usize) -> &'static str {
        app.registry.plugins[i].0.name()
    }
}

/// One round, to its end.
#[cfg(test)]
pub async fn tick(app: &Arc<App>) {
    for job in Timer::new(app).round(app) {
        job.await.unwrap();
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
    if let Err(e) = ctx.say(format!("❌ {}", examples(&explain(&e), ctx.app.config.prefix))).await
    {
        warn!(command = name, "could not report the error: {e:#}");
    }
}

/// Error texts name commands as `` `.ban 1d` ``. Shown with the real prefix, and as code, which a
/// tap copies.
fn examples(text: &str, prefix: char) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once("`.")
        && let Some((command, tail)) = after.split_once('`')
    {
        out += &format!("{}<code>{}</code>", esc(before), esc(&format!("{prefix}{command}")));
        rest = tail;
    }
    out.push_str(&esc(rest));
    out
}

/// Turns the most common Telegram errors into something readable.
pub fn explain(e: &anyhow::Error) -> String {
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
    if e.downcast_ref().is_some_and(crate::link::is_network) {
        return "koneksi ke Telegram terputus, coba lagi".into();
    }
    format!("{e:#}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aliases() {
        assert_eq!(expand("ban 1d", "spam"), ("ban".into(), "1d spam".into()));
        assert_eq!(expand("Ping", ""), ("ping".into(), "".into()));
    }

    #[test]
    fn examples_in_errors() {
        assert_eq!(
            examples("kota <?>. Contoh: `.cuaca a`, atau `.wiki b`.", '!'),
            "kota &lt;?&gt;. Contoh: <code>!cuaca a</code>, atau <code>!wiki b</code>."
        );
        assert_eq!(examples("a `b` `.c", '.'), "a `b` `.c");
    }

    #[test]
    fn access_rules() {
        assert!(allowed(true, Access::Owner, false));
        assert!(!allowed(false, Access::Owner, true));
        assert!(allowed(false, Access::Sudo, true));
        assert!(!allowed(false, Access::Sudo, false));
    }
}
