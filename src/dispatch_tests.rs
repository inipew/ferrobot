//! Feeds hand-built Telegram messages through the dispatcher, without a network.

use std::sync::Arc;
use std::time::Instant;

use grammers_client::message::{InputMessage, Message};
use grammers_client::peer::Peer;
use grammers_client::{Client, SenderPool, tl};
use grammers_session::types::PeerId;
use tl::{Deserializable, Identifiable, Serializable};
use tokio::sync::mpsc;

use crate::app::{App, MARK, Me};
use crate::config::Config;
use crate::ctx::{reply_id_of, topic_of};
use crate::dispatch::{SUDO, handle};
use crate::plugin::Registry;
use crate::script::Scripts;
use crate::session::FileSession;
use crate::store::Store;

const ME: i64 = 100;
const FRIEND: i64 = 200;

fn app(dir: &std::path::Path) -> Arc<App> {
    let mut config: Config = toml::from_str("api_id = 1\napi_hash = 'x'").unwrap();
    config.data_dir = dir.into();
    let session = Arc::new(FileSession::open(config.session_file()).unwrap());
    // The runner is dropped, so every request fails at once instead of going out.
    let client = Client::new(SenderPool::new(session.clone(), 1).handle);
    let store = Arc::new(Store::open(config.store_file()).unwrap());
    Arc::new(App {
        client,
        session,
        scripts: Scripts::new(config.scripts_dir(), store.clone()),
        store,
        config,
        me: Me { id: PeerId::user(ME).unwrap(), name: "me".into() },
        started: Instant::now(),
        registry: Registry::new(crate::plugins::all()),
        control: mpsc::channel(1).0,
        users: Default::default(),
    })
}

#[derive(Default)]
struct M {
    text: String,
    out: bool,
    chat: i64,
    forwarded: bool,
    via_bot: bool,
    /// (forum topic flag, reply_to_msg_id, reply_to_top_id)
    reply: Option<(bool, i32, Option<i32>)>,
}

impl M {
    fn build(&self, app: &App) -> Message {
        let mut buf = vec![];
        let mut b = |bytes: &[u8]| buf.extend_from_slice(bytes);
        tl::types::Message::CONSTRUCTOR_ID.serialize(&mut b);
        let bit = |on: bool, n: u32| u32::from(on) << n;
        (bit(self.out, 1)
            | bit(self.forwarded, 2)
            | bit(self.via_bot, 11)
            | bit(self.reply.is_some(), 3))
        .serialize(&mut b);
        0u32.serialize(&mut b);
        7i32.serialize(&mut b);
        tl::enums::Peer::User(tl::types::PeerUser { user_id: self.chat }).serialize(&mut b);
        if self.forwarded {
            tl::types::MessageFwdHeader::CONSTRUCTOR_ID.serialize(&mut b);
            0u32.serialize(&mut b);
            1i32.serialize(&mut b);
        }
        if self.via_bot {
            5i64.serialize(&mut b);
        }
        if let Some((forum, id, top)) = self.reply {
            tl::types::MessageReplyHeader::CONSTRUCTOR_ID.serialize(&mut b);
            (bit(forum, 3) | bit(true, 4) | bit(top.is_some(), 1)).serialize(&mut b);
            id.serialize(&mut b);
            if let Some(t) = top {
                t.serialize(&mut b);
            }
        }
        1i32.serialize(&mut b);
        self.text.serialize(&mut b);
        let raw = tl::enums::Message::from_bytes(&buf).unwrap();
        // The only public constructor that needs no peer map; its content is replaced right away.
        let short = tl::types::UpdateShortSentMessage {
            out: true,
            id: 7,
            pts: 0,
            pts_count: 0,
            date: 1,
            media: None,
            entities: None,
            ttl_period: None,
        };
        let peer = PeerId::user(self.chat).unwrap().to_ambient_ref();
        let mut m =
            Message::from_raw_short_updates(&app.client, short, InputMessage::new(), peer);
        m.raw = raw;
        m
    }
}

/// `.afk` stores its state before it talks to Telegram, which shows whether it ran.
async fn runs(app: &Arc<App>, m: M) -> bool {
    app.store.remove("afk", "state").unwrap();
    handle(app.clone(), m.build(app)).await;
    app.store.has("afk", "state")
}

#[tokio::test]
async fn only_the_owner_can_trigger_owner_commands() {
    let d = tempfile::tempdir().unwrap();
    let app = app(d.path());
    let cmd = || M { text: ".afk tidur".into(), out: true, chat: FRIEND, ..M::default() };

    assert!(runs(&app, cmd()).await);
    // Saved Messages come without the outgoing flag.
    assert!(runs(&app, M { out: false, chat: ME, ..cmd() }).await);

    assert!(!runs(&app, M { out: false, ..cmd() }).await, "incoming");
    assert!(!runs(&app, M { forwarded: true, ..cmd() }).await, "forwarded by the owner");
    assert!(!runs(&app, M { forwarded: true, out: false, chat: ME, ..cmd() }).await, "saved forward");
    assert!(!runs(&app, M { via_bot: true, ..cmd() }).await, "inline bot result");
    assert!(!runs(&app, M { text: format!("{MARK}.afk"), ..cmd() }).await, "automated output");

    let friend = PeerId::user(FRIEND).unwrap().to_string();
    app.store.set(SUDO, &friend, &"friend").unwrap();
    assert!(!runs(&app, M { out: false, ..cmd() }).await, "sudo user, owner-only command");
}

#[tokio::test]
async fn afk_ends_on_own_message_but_not_on_automated_ones() {
    let d = tempfile::tempdir().unwrap();
    let app = app(d.path());
    let say = |t: String| M { text: t, out: true, chat: FRIEND, ..M::default() };
    assert!(runs(&app, say(".afk".into())).await);
    handle(app.clone(), say(format!("{MARK}lagi AFK")).build(&app)).await;
    assert!(app.store.has("afk", "state"));
    handle(app.clone(), say("aku balik".into()).build(&app)).await;
    assert!(!app.store.has("afk", "state"));
}

#[tokio::test]
async fn forum_topics_are_not_mistaken_for_replies() {
    let d = tempfile::tempdir().unwrap();
    let app = app(d.path());
    let ids = |reply| {
        let m = M { chat: FRIEND, reply, ..M::default() }.build(&app);
        (topic_of(&m), reply_id_of(&m))
    };
    assert_eq!(ids(None), (None, None));
    assert_eq!(ids(Some((false, 5, None))), (None, Some(5)));
    assert_eq!(ids(Some((false, 5, Some(3)))), (None, Some(5)));
    assert_eq!(ids(Some((true, 3, None))), (Some(3), None));
    assert_eq!(ids(Some((true, 5, Some(3)))), (Some(3), Some(5)));
}

#[tokio::test]
async fn unknown_peer_details_do_not_crash_the_watchers() {
    let d = tempfile::tempdir().unwrap();
    let app = app(d.path());
    app.store.set("pmpermit", "on", &true).unwrap();
    let m = M { text: "halo".into(), chat: FRIEND, ..M::default() }.build(&app);
    assert!(!matches!(m.peer(), Some(Peer::User(_))));
    handle(app.clone(), m).await;
}
