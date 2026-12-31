//! The helper bot that makes buttons possible.
//!
//! Telegram does not let user accounts send buttons, only bots. So for a view with buttons the
//! account asks its own bot for an inline result and posts that ("via @bot"). Presses come back
//! to the bot, which runs the matching action and edits the message.
//!
//! Without a `bot_token` nothing here runs and views are shown as plain text.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use grammers_client::message::InputMessage;
use grammers_client::update::{Article, CallbackQuery, InlineQuery, Update};
use grammers_client::{Client, InvocationError, SenderPool, tl};
use grammers_mtsender::{ConnectionParams, UpdatesConfiguration};
use grammers_session::types::{PeerId, PeerRef};
use tokio::sync::OnceCell;
use tracing::{debug, info, warn};

use crate::app::{App, guard};
use crate::dispatch::explain;
use crate::plugin::{Answer, Press};
use crate::session::FileSession;
use crate::ui::{CLOSE, View, truncate};

pub struct Assistant {
    client: Client,
    session: Arc<FileSession>,
    pub username: String,
    /// Views on their way: query text -> view.
    pending: Mutex<HashMap<String, View>>,
    /// The bot as the user account sees it.
    peer: OnceCell<PeerRef>,
}

fn message(app: &App, view: &View) -> Result<InputMessage> {
    let mut m = InputMessage::new()
        .html(guard(&view.html, app.config.prefix))
        .link_preview(false);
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
    let mut stream = client
        .stream_updates(updates, UpdatesConfiguration { catch_up: false })
        .await
        .map_err(|e| anyhow!("{e}"))?;
    let bot = Arc::new(Assistant {
        client,
        session,
        username,
        pending: Mutex::default(),
        peer: OnceCell::new(),
    });
    info!("Bot asisten @{} siap", bot.username);
    if app.assistant.set(bot.clone()).is_err() {
        bail!("bot asisten sudah berjalan");
    }
    let weak = Arc::downgrade(&app);
    drop(app);
    tokio::spawn(async move {
        let mut flush = tokio::time::interval(Duration::from_secs(30));
        loop {
            tokio::select! {
                _ = flush.tick() => {
                    if let Err(e) = bot.session.flush() {
                        warn!("{e}");
                    }
                }
                u = stream.next() => match u {
                    Ok(u) => {
                        let Some(app) = weak.upgrade() else { return };
                        tokio::spawn(on_update(app, bot.clone(), u));
                    }
                    Err(InvocationError::Dropped(_)) => return,
                    Err(e) => {
                        warn!("bot asisten: {e}");
                        tokio::time::sleep(Duration::from_secs(5)).await;
                    }
                }
            }
        }
    });
    Ok(())
}

async fn on_update(app: Arc<App>, bot: Arc<Assistant>, u: Update) {
    let done = match u {
        Update::InlineQuery(q) => bot.on_query(&app, q).await,
        Update::CallbackQuery(q) => bot.on_press(app, q).await,
        Update::NewMessage(m) if m.sender_id() == Some(app.me.id) && m.text() == "/start" => {
            let view = crate::plugins::core::menu(&app);
            match message(&app, &view) {
                // Bots do not need an access hash.
                Ok(x) => {
                    let to = app.me.id.to_ambient_ref();
                    bot.client.send_message(to, x).await.map(drop).map_err(Into::into)
                }
                Err(e) => Err(e),
            }
        }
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

    /// Posts a view with buttons as the user.
    pub async fn show(
        &self,
        app: &App,
        chat: PeerRef,
        reply_to: Option<i32>,
        view: &View,
    ) -> Result<()> {
        view.keys.markup()?;
        let bot = *self
            .peer
            .get_or_try_init(|| async {
                let p = app.client.resolve_username(&self.username).await?;
                let p = p.context("bot asisten tidak ditemukan")?;
                p.to_ref().await.map_err(|e| anyhow!("{e}"))?.context("bot tidak bisa diakses")
            })
            .await?;
        let query = format!("{:016x}", fastrand::u64(..));
        let lock = || self.pending.lock().unwrap_or_else(|e| e.into_inner());
        lock().insert(query.clone(), view.clone());
        let results = app
            .client
            .invoke(&tl::functions::messages::GetInlineBotResults {
                bot: bot.into(),
                peer: chat.into(),
                geo_point: None,
                query: query.clone(),
                offset: String::new(),
            })
            .await;
        lock().remove(&query);
        let tl::enums::messages::BotResults::Results(r) = results?;
        let id = r.results.first().context("bot asisten tidak menjawab")?.id();
        app.client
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
                random_id: fastrand::i64(..),
                query_id: r.query_id,
                id,
                schedule_date: None,
                send_as: None,
                quick_reply_shortcut: None,
                allow_paid_stars: None,
            })
            .await?;
        Ok(())
    }

    async fn on_query(&self, app: &App, q: InlineQuery) -> Result<()> {
        // Anyone can type "@bot ..." anywhere; only the owner's account gets an answer.
        let view = if q.sender_id() == app.me.id {
            self.pending.lock().unwrap_or_else(|e| e.into_inner()).get(q.text()).cloned()
        } else {
            None
        };
        let results = match view {
            Some(v) => vec![Article::new("Ferrobot", message(app, &v)?)],
            None => vec![],
        };
        Ok(q.answer(results).private().cache_time(0).send().await?)
    }

    async fn on_press(&self, app: Arc<App>, q: CallbackQuery) -> Result<()> {
        if q.sender_id() != app.me.id {
            return Ok(q.answer().alert("Tombol ini hanya untuk pemilik userbot.").send().await?);
        }
        let data = String::from_utf8_lossy(q.data()).into_owned();
        let (route, arg) = data.split_once(':').unwrap_or((&data, ""));
        debug!(route, arg, "button");
        let answer = if route == CLOSE {
            Ok(Answer::View(View::html("✖️ Ditutup")))
        } else {
            match app.registry.action(route) {
                Some(run) => run(&Press { app: app.clone(), arg: arg.into() }).await,
                None => Err(anyhow!("tombol ini dari versi lama")),
            }
        };
        match answer {
            Ok(Answer::View(v)) => {
                let m = message(&app, &v)?;
                // The button shows a spinner until this arrives, so it goes first.
                q.answer().send().await?;
                self.edit(&q, m, &v, &app).await
            }
            Ok(Answer::Toast(t)) => Ok(q.answer().text(truncate(&t, 190)).send().await?),
            Err(e) => {
                warn!(route, "{e:#}");
                Ok(q.answer().alert(truncate(&explain(&e), 190)).send().await?)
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
                let edit = tl::functions::messages::EditInlineBotMessage {
                    no_webpage: true,
                    invert_media: false,
                    id: u.msg_id.clone(),
                    message: Some(text),
                    media: None,
                    reply_markup: v.keys.markup()?.map(|k| k.raw),
                    entities: Some(entities),
                    rich_message: None,
                };
                self.invoke_at(u.msg_id.dc_id(), &edit).await.map(drop)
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
