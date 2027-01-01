use anyhow::{Context, Result, bail};
use grammers_session::types::PeerId;
use serde::{Deserialize, Serialize};

use crate::app::App;
use crate::ctx::{Ctx, reply_id_of, split_first};
use crate::plugin::{ActionFn, Answer, Command, Plugin, Press};
use crate::ui::{Button, Keyboard, Text, View};
use crate::util::utf16_len;
use crate::{action, cmd};

const NS: &str = "whisper";
/// What fits in the window that opens; Telegram allows 200 characters.
const MAX: usize = 190;
const KEEP_SECS: i64 = 7 * 86400;
const KEEP_COUNT: usize = 200;

/// Messages in a group that only one person can open.
pub struct Whispers;

#[derive(Serialize, Deserialize, Clone)]
struct Whisper {
    /// At least one of the two is known.
    id: Option<PeerId>,
    /// Lowercase, without `@`.
    username: Option<String>,
    text: String,
    at: i64,
}

impl Plugin for Whispers {
    fn name(&self) -> &'static str {
        "whisper"
    }
    fn commands(&self) -> Vec<Command> {
        vec![cmd!(
            Owner,
            ["wspr", "bisik"],
            "<orang> <pesan>",
            "Kirim pesan rahasia yang hanya bisa dibuka orang itu. Perintahnya sempat terlihat sebelum terhapus. Supaya tidak terlihat sama sekali, ketik @bot_asisten w @user pesan",
            wspr
        )]
    }

    fn public_actions(&self) -> Vec<(&'static str, ActionFn)> {
        vec![action!("w", open)]
    }
}

fn save(app: &App, w: Whisper, name: &str) -> Result<View> {
    let now = w.at;
    let mut old: Vec<(i64, String)> = app
        .store
        .keys(NS)
        .into_iter()
        .map(|k| (app.store.get::<Whisper>(NS, &k).map_or(0, |w| w.at), k))
        .collect();
    old.sort_by(|a, b| b.cmp(a));
    for (i, (at, key)) in old.iter().enumerate() {
        if i >= KEEP_COUNT || at + KEEP_SECS < now {
            app.store.remove(NS, key)?;
        }
    }
    let key = format!("{:016x}", fastrand::u64(..));
    app.store.set(NS, &key, &w)?;
    let text = Text::new().line(format!("🤫 Bisikan untuk {name}"));
    let keys = Keyboard::new().row([Button::call("🔒 Buka", "w", key)]);
    Ok(View::new(text).keys(keys))
}

fn check(text: &str) -> Result<()> {
    if text.is_empty() {
        bail!("pesannya belum ditulis. Tulis setelah nama orangnya");
    }
    if utf16_len(text) > MAX {
        bail!("bisikan maksimal {MAX} karakter");
    }
    Ok(())
}

/// For `@bot w @user pesan`, typed in the message field of any chat. `None` if it is not that,
/// or not complete yet.
pub fn from_inline(app: &App, query: &str) -> Option<Result<View>> {
    let (user, text) = split_first(query.strip_prefix("w ")?);
    let id = user.parse().ok().and_then(PeerId::user);
    let username = user.strip_prefix('@').filter(|n| n.len() > 3).map(str::to_lowercase);
    if (id.is_none() && username.is_none()) || check(text).is_err() {
        return None;
    }
    let at = app.now().timestamp().as_second();
    Some(save(app, Whisper { id, username, text: text.into(), at }, user))
}

async fn wspr(c: &Ctx) -> Result<()> {
    let Some(bot) = c.app.assistant.get() else {
        bail!("bisikan perlu bot asisten. Isi bot_token di config.toml, caranya ada di README");
    };
    // Gone from the chat as soon as possible. Only a reply has to be looked up before that.
    let replying = reply_id_of(&c.msg).is_some();
    if !replying {
        check(split_first(&c.args).1)?;
        c.delete_command().await?;
    }
    let t = c.other_target().await?;
    check(&t.rest)?;
    if replying {
        c.delete_command().await?;
    }
    let at = c.app.now().timestamp().as_second();
    let w = Whisper { id: Some(t.peer.id), username: None, text: t.rest, at };
    bot.show(&c.app, c.chat().await?, c.anchor(), &save(&c.app, w, &t.name)?).await.map(drop)
}

async fn open(p: &Press) -> Result<Answer> {
    let w: Whisper = p.app.store.get(NS, &p.arg).context("bisikan ini sudah kedaluwarsa")?;
    let name = p.username.as_deref().map(str::to_lowercase);
    let theirs = w.id == Some(p.from) || (w.username.is_some() && w.username == name);
    Ok(Answer::Alert(if theirs || p.from == p.app.me.id {
        w.text
    } else {
        "🔒 Bisikan ini bukan untukmu.".into()
    }))
}
