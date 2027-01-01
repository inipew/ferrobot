//! The helper bot that makes buttons possible.
//!
//! Telegram does not let user accounts send buttons, only bots. So for a view with buttons the
//! account asks its own bot for an inline result and posts that ("via @bot"). Presses come back
//! to the bot, which runs the matching action and edits the message.
//!
//! Without a `bot_token` nothing here runs and views are shown as plain text.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use grammers_client::message::InputMessage;
use grammers_client::update::{Article, CallbackQuery, InlineQuery, Update};
use grammers_client::{Client, InvocationError, SenderPool, tl};
use grammers_mtsender::ConnectionParams;
use grammers_session::types::{PeerId, PeerRef};
use tokio::sync::OnceCell;
use tracing::{debug, info, warn};

use crate::app::{App, MARK, guard};
use crate::dispatch::explain;
use crate::link;
use crate::plugin::{Answer, Press};
use crate::plugins::whisper;
use crate::session::FileSession;
use crate::ui::{CLOSE, Rich, View, flatten, plain, prose, truncate};
use crate::util::{PANICKED, caught, lock};

/// How long the bot has for an answer, which normally takes a fraction of this.
const ANSWER: Duration = Duration::from_millis(2500);

/// A view on its way. Forgotten in any case, also when nobody waits for it anymore.
struct Waiting<'a> {
    all: &'a Mutex<HashMap<String, View>>,
    query: String,
}

impl<'a> Waiting<'a> {
    fn new(all: &'a Mutex<HashMap<String, View>>, query: String, view: View) -> Self {
        lock(all).insert(query.clone(), view);
        Self { all, query }
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        lock(self.all).remove(&self.query);
    }
}

pub struct Assistant {
    pub client: Client,
    pub id: PeerId,
    /// For its private chats, see `botchat`.
    pub state: crate::botchat::State,
    session: Arc<FileSession>,
    pub username: String,
    /// Views on their way: query text -> view.
    pending: Mutex<HashMap<String, View>>,
    /// Counts the inline queries of the owner.
    typed: AtomicU64,
    /// The bot as the user account sees it.
    peer: OnceCell<PeerRef>,
}

fn message(app: &App, view: &View) -> Result<InputMessage> {
    let mut m = InputMessage::new().html(guard(&view.html, app.config.prefix)).link_preview(false);
    if let Some(k) = view.keys.markup()? {
        m = m.reply_markup(k);
    }
    Ok(m)
}

/// Signs the bot in and starts listening. The bot is then available as `app.assistant`.
pub async fn start(app: Arc<App>, token: &str, params: ConnectionParams) -> Result<()> {
    let id = token.split(':').next().filter(|s| s.parse::<i64>().is_ok());
    let id = id.context("bot_token tidak valid")?;
    // One file per bot, so that another token never meets the wrong login.
    let file = app.config.data_dir.join(format!("assistant-{id}.json"));
    let session = Arc::new(FileSession::open(file)?);
    connect(app, session, token, params).await
}

pub async fn connect(
    app: Arc<App>,
    session: Arc<FileSession>,
    token: &str,
    params: ConnectionParams,
) -> Result<()> {
    let SenderPool { runner, updates, handle } =
        SenderPool::with_configuration(session.clone(), app.config.api_id, params);
    let pool = handle.thin.clone();
    let client = Client::new(handle);
    tokio::spawn(runner.run());
    if !client.is_authorized().await? {
        client.bot_sign_in(token, &app.config.api_hash).await?;
        session.flush()?;
    }
    let me = client.get_me().await?;
    let username = me.username().context("bot tidak punya username")?.to_string();
    if me.bot_inline_placeholder().is_none() {
        bail!("mode inline @{username} belum aktif. Kirim /setinline ke @BotFather, lalu restart");
    }
    let source =
        link::Source { client: client.clone(), handle: pool, session: session.clone(), updates };
    let mut updates = link::listen(source, || false);
    let bot = Arc::new(Assistant {
        client,
        id: me.id(),
        state: Default::default(),
        session,
        username,
        pending: Mutex::default(),
        typed: AtomicU64::new(0),
        peer: OnceCell::new(),
    });
    info!("Bot asisten @{} siap", bot.username);
    if app.assistant.set(bot.clone()).is_err() {
        bail!("bot asisten sudah berjalan");
    }
    tokio::spawn({
        let (app, bot) = (app.clone(), bot.clone());
        // Looked up now instead of with the first menu.
        async move {
            if let Err(e) = bot.peer(&app).await {
                debug!("bot asisten: {e:#}");
            }
        }
    });
    let weak = Arc::downgrade(&app);
    drop(app);
    tokio::spawn(async move {
        let mut flush = tokio::time::interval(Duration::from_secs(30));
        loop {
            tokio::select! {
                _ = flush.tick() => {
                    let session = bot.session.clone();
                    tokio::task::spawn_blocking(move || {
                        if let Err(e) = session.flush_due() {
                            warn!("{e}");
                        }
                    });
                }
                u = updates.recv() => match u {
                    Some(Ok(u)) => {
                        let Some(app) = weak.upgrade() else { return };
                        // Numbered here, where the order is certain; the tasks run in parallel.
                        let turn = match &u {
                            Update::InlineQuery(q) if q.sender_id() == app.me.id => {
                                bot.typed.fetch_add(1, Ordering::SeqCst) + 1
                            }
                            _ => 0,
                        };
                        tokio::spawn(on_update(app, bot.clone(), u, turn));
                    }
                    Some(Err(e)) => {
                        // Also the normal end, with a reason that says so.
                        info!("bot asisten berhenti: {e:#}");
                        return;
                    }
                    None => return,
                }
            }
        }
    });
    Ok(())
}

async fn on_update(app: Arc<App>, bot: Arc<Assistant>, u: Update, turn: u64) {
    let done = match u {
        Update::InlineQuery(q) => bot.on_query(&app, q, turn).await,
        Update::CallbackQuery(q) => bot.on_press(app, q).await,
        Update::NewMessage(m) => bot.on_message(&app, &flatten(m.into_inner())).await,
        _ => Ok(()),
    };
    if let Err(e) = done {
        warn!("bot asisten: {e:#}");
    }
}

impl Assistant {
    pub fn stop(&self) {
        if let Err(e) = self.session.flush() {
            warn!("{e}");
        }
        self.client.disconnect();
    }

    /// Writes to the owner in the private chat with the bot, which makes the phone ring. Works
    /// once the owner has pressed Start there.
    pub async fn tell_owner(&self, app: &App, view: &View) -> Result<()> {
        self.tell(app, view).await.map(drop)
    }

    /// Like `tell_owner`, returning the ID of the message.
    pub async fn tell(&self, app: &App, view: &View) -> Result<i32> {
        // Bots do not need an access hash.
        let to = app.me.id.to_ambient_ref();
        Ok(self.client.send_message(to, message(app, view)?).await?.id())
    }

    /// The bot's chat as the account sees it.
    pub async fn peer(&self, app: &App) -> Result<PeerRef> {
        self.peer
            .get_or_try_init(|| async { Ok(app.by_username(&self.username).await?.1) })
            .await
            .copied()
    }

    /// Has the account ask the bot for a view, which makes it an inline result.
    async fn ask(
        &self,
        app: &App,
        chat: PeerRef,
        bot: PeerRef,
        view: &View,
    ) -> Result<tl::types::messages::BotResults> {
        let query = format!("{:016x}", fastrand::u64(..));
        let _waiting = Waiting::new(&self.pending, query.clone(), view.clone());
        let ask = tl::functions::messages::GetInlineBotResults {
            bot: bot.into(),
            peer: chat.into(),
            geo_point: None,
            query,
            offset: String::new(),
        };
        let tl::enums::messages::BotResults::Results(r) = app.client.invoke(&ask).await?;
        Ok(r)
    }

    /// Posts a view with buttons as the user. Returns the ID of the message.
    pub async fn show(
        &self,
        app: &App,
        chat: PeerRef,
        reply_to: Option<i32>,
        view: &View,
    ) -> Result<Option<i32>> {
        view.keys.markup()?;
        let bot = self.peer(app).await?;
        let start = Instant::now();
        let r = match tokio::time::timeout(ANSWER, self.ask(app, chat, bot, view)).await {
            Ok(r) => r?,
            // Asking again would only prolong it.
            Err(_) if crate::limits::last().is_some_and(|l| l.at >= start) => {
                bail!("Telegram sedang membatasi")
            }
            // Right after a restart Telegram may have sent the question to the previous
            // connection, and would take long to give up on it.
            Err(_) => tokio::time::timeout(ANSWER * 2, self.ask(app, chat, bot, view))
                .await
                .context("bot asisten tidak menjawab")??,
        };
        if r.results.is_empty() && view.rich.is_some() && !view.keys.is_empty() {
            // Refused. The buttons work with normal text as well.
            let mut simple = view.clone();
            simple.rich = None;
            return Box::pin(self.show(app, chat, reply_to, &simple)).await;
        }
        let id = r.results.first().context("bot asisten tidak menjawab")?.id();
        let random_id = fastrand::i64(..);
        let sent = app
            .client
            .invoke(&tl::functions::messages::SendInlineBotResult {
                silent: false,
                background: false,
                clear_draft: false,
                hide_via: false,
                peer: chat.into(),
                reply_to: reply_to.map(|id| {
                    tl::types::InputReplyToMessage {
                        reply_to_msg_id: id,
                        top_msg_id: None,
                        reply_to_peer_id: None,
                        quote_text: None,
                        quote_entities: None,
                        quote_offset: None,
                        monoforum_peer_id: None,
                        todo_item_id: None,
                        poll_option: None,
                        quote_rich: None,
                    }
                    .into()
                }),
                random_id,
                query_id: r.query_id,
                id,
                schedule_date: None,
                send_as: None,
                quick_reply_shortcut: None,
                allow_paid_stars: None,
            })
            .await?;
        let updates = match sent {
            tl::enums::Updates::Updates(u) => u.updates,
            tl::enums::Updates::Combined(u) => u.updates,
            _ => vec![],
        };
        Ok(updates.into_iter().find_map(|u| match u {
            tl::enums::Update::MessageId(x) if x.random_id == random_id => Some(x.id),
            _ => None,
        }))
    }

    async fn on_query(&self, app: &App, q: InlineQuery, turn: u64) -> Result<()> {
        // Anyone can type "@bot ..." anywhere; only the owner's account gets an answer.
        let text = q.text();
        let mine = q.sender_id() == app.me.id;
        let known = lock(&self.pending).get(text).filter(|_| mine).cloned();
        let view = if !mine || known.is_some() {
            known
        } else {
            // Typed by hand, so there is a query for every few letters. Only the one after which
            // the typing pauses counts.
            tokio::time::sleep(Duration::from_millis(600)).await;
            if self.typed.load(Ordering::SeqCst) != turn {
                return Ok(());
            }
            whisper::from_inline(app, text).transpose()?
        };
        let results = match view {
            Some(v) => {
                let title = truncate(&plain(&v.html), 60);
                let mut a = Article::new(title, message(app, &v)?);
                if let Some(rich) = &v.rich {
                    a.raw.send_message = tl::types::InputBotInlineMessageRichMessage {
                        reply_markup: v.keys.markup()?.map(|k| k.raw),
                        rich_message: rich.clone().marked(MARK).input(),
                    }
                    .into();
                }
                vec![a]
            }
            None => vec![],
        };
        let some = !results.is_empty();
        let sent = q.answer(results).private().cache_time(0).send().await;
        if some && sent.is_err() {
            // Else the account would wait for an answer that never comes.
            q.answer(Vec::<Article>::new()).private().cache_time(0).send().await?;
        }
        Ok(sent?)
    }

    async fn on_press(&self, app: Arc<App>, q: CallbackQuery) -> Result<()> {
        let data = String::from_utf8_lossy(q.data()).into_owned();
        let (route, arg) = data.split_once(':').unwrap_or((&data, ""));
        debug!(route, arg, "button");
        let action = app.registry.action(route);
        let public = action.is_some_and(|(_, public)| public);
        if q.sender_id() != app.me.id && !public {
            return Ok(q.answer().alert("Tombol ini hanya untuk pemilik userbot.").send().await?);
        }
        let answer = if route == CLOSE {
            Ok(Answer::View(View::html("✖️ Ditutup")))
        } else {
            match action {
                Some((run, _)) => {
                    let press = Press {
                        app: app.clone(),
                        arg: arg.into(),
                        from: q.sender_id(),
                        username: q.sender().and_then(|p| p.username()).map(str::to_string),
                    };
                    caught(run(&press)).await.unwrap_or_else(|| Err(anyhow!(PANICKED)))
                }
                None => Err(anyhow!("tombol ini berasal dari versi lama. Buka menunya lagi")),
            }
        };
        match answer {
            Ok(Answer::View(v)) => {
                let m = message(&app, &v)?;
                // At the same time. The first only ends the spinner on the button.
                let answer = q.answer();
                let (answered, edited) = tokio::join!(answer.send(), self.edit(&q, m, &v, &app));
                if let Err(e) = answered {
                    debug!("button: {e}");
                }
                edited
            }
            Ok(Answer::Toast(t)) => Ok(q.answer().text(truncate(&t, 190)).send().await?),
            Ok(Answer::Alert(t)) => Ok(q.answer().alert(truncate(&t, 199)).send().await?),
            Err(e) => {
                warn!(route, "{e:#}");
                Ok(q.answer()
                    .alert(truncate(
                        &plain(&prose(&explain(&e), app.config.prefix).to_string()),
                        190,
                    ))
                    .send()
                    .await?)
            }
        }
    }

    async fn edit(&self, q: &CallbackQuery, m: InputMessage, v: &View, app: &App) -> Result<()> {
        let done = match &q.raw {
            tl::enums::Update::InlineBotCallbackQuery(u) => {
                let (text, entities) = grammers_client::parsers::parse_html_message(&guard(
                    &v.html,
                    app.config.prefix,
                ));
                let simple = tl::functions::messages::EditInlineBotMessage {
                    no_webpage: true,
                    invert_media: false,
                    id: u.msg_id.clone(),
                    message: Some(text),
                    media: None,
                    reply_markup: v.keys.markup()?.map(|k| k.raw),
                    entities: Some(entities),
                    rich_message: None,
                };
                let rich = |r: &Rich| tl::functions::messages::EditInlineBotMessage {
                    message: None,
                    entities: None,
                    rich_message: Some(r.clone().marked(MARK).input()),
                    ..simple.clone()
                };
                // The other kind is for when Telegram refuses the first, for example because a
                // rich message has to stay one.
                let (first, other) = match &v.rich {
                    Some(r) => (rich(r), simple),
                    None => (simple.clone(), rich(&Rich::default().line(&v.html))),
                };
                let dc = u.msg_id.dc_id();
                match self.invoke_at(dc, &first).await {
                    Err(InvocationError::Rpc(e))
                        if e.code == 400 && !e.is("MESSAGE_NOT_MODIFIED") =>
                    {
                        warn!("pesan tidak bisa diubah, dicoba dengan cara lain: {e}");
                        self.invoke_at(dc, &other).await.map(drop)
                    }
                    other => other.map(drop),
                }
            }
            tl::enums::Update::BotCallbackQuery(u) => {
                let chat = PeerId::from(u.peer.clone()).to_ambient_ref();
                self.client.edit_message(chat, u.msg_id, m).await
            }
            _ => Ok(()),
        };
        match done {
            // For example the same page again.
            Err(e) if e.is("MESSAGE_NOT_MODIFIED") => Ok(()),
            other => Ok(other?),
        }
    }

    /// Inline messages live in the data center of whoever sent them and can only be edited
    /// there, which needs a login of its own the first time.
    async fn invoke_at<R: tl::RemoteCall>(
        &self,
        dc_id: i32,
        request: &R,
    ) -> Result<R::Return, InvocationError> {
        match self.client.invoke_in_dc(dc_id, request).await {
            Err(InvocationError::Rpc(e)) if e.code == 401 => {
                let tl::enums::auth::ExportedAuthorization::Authorization(a) =
                    self.client.invoke(&tl::functions::auth::ExportAuthorization { dc_id }).await?;
                let import = tl::functions::auth::ImportAuthorization { id: a.id, bytes: a.bytes };
                self.client.invoke_in_dc(dc_id, &import).await?;
                self.client.invoke_in_dc(dc_id, request).await
            }
            other => other,
        }
    }
}
