//! A tiny Telegram server for tests: real MTProto encryption over a local socket, with just the
//! API methods the bot uses. The session starts with a shared key, which skips the key exchange.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::Read;
use std::net::SocketAddrV4;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use grammers_client::{Client, SenderPool, tl};
use grammers_crypto::{AuthKey, aes};
use grammers_mtsender::UpdatesConfiguration;
use grammers_session::Session;
use grammers_session::types::{PeerAuth, PeerId, PeerInfo};
use sha2::{Digest, Sha256};
use tl::{Deserializable, Identifiable, Serializable};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

use crate::app::{App, Me};
use crate::config::Config;
use crate::session::FileSession;

pub const ME: i64 = 100;
/// A supergroup in which the owner is admin.
pub const GROUP: i64 = 7000;
/// The channel that the bot creates for its log.
pub const LOG: i64 = 8000;
pub const HELPER: i64 = 600;
/// A public channel, @kanal, for the "must join" rule.
pub const CHANNEL: i64 = 8100;
const KEY: [u8; 256] = [9; 256];

type Reply = Result<Vec<u8>, &'static str>;
/// The answer comes later, from someone else.
const LATER: &str = "LATER";

#[derive(Default)]
pub struct World {
    pub users: HashMap<i64, tl::enums::User>,
    pub messages: HashMap<i32, tl::types::Message>,
    /// What `messages.search` finds: earlier messages of the owner.
    pub history: Vec<tl::types::Message>,
    /// Service messages in the history of the group, by ID.
    pub events: BTreeMap<i32, tl::enums::MessageAction>,
    /// (user ID, or ME for Saved Messages; text), in order.
    pub sent: Vec<(i64, String)>,
    pub edits: Vec<String>,
    pub deleted: Vec<i32>,
    pub blocked: Vec<i64>,
    /// Pack short name -> title and emoji of its stickers.
    pub packs: HashMap<String, (String, Vec<String>)>,
    pub pack_limit: usize,
    /// Refuse documents that were not uploaded by this account.
    pub only_own_files: bool,
    pub file: Vec<u8>,
    pub uploaded: Vec<u8>,
    pub uploaded_mime: String,
    uploads: HashMap<i64, Vec<u8>>,
    /// Files sent as messages.
    pub media: Vec<Sent>,
    /// `(channel, up to this message)`
    pub read: Vec<(i64, i32)>,
    /// How many stickers the pack of other people has.
    pub foreign_pack: i64,
    pub unhandled: Vec<u32>,
    /// `(user, rights)` of every change in the group.
    pub banned: Vec<(i64, tl::types::ChatBannedRights)>,
    pub default_rights: Option<tl::types::ChatBannedRights>,
    /// Each channel counts its own updates.
    channel_pts: HashMap<i64, i32>,
    pts: i32,
    pub last_id: i32,
    pub channels_made: usize,
    /// The log channel was deleted.
    pub log_gone: bool,
    /// Views posted through the helper bot: chat, text, buttons.
    pub shown: Vec<(i64, String, Buttons)>,
    /// What the helper bot turned them into.
    pub changed: Vec<(String, Buttons)>,
    pub toasts: Vec<String>,
    /// Messages handed to Telegram for later: chat, time, text.
    pub scheduled: Vec<(i64, i32, String)>,
    /// What the helper bot wrote to the owner. Fails until the owner has pressed Start.
    pub told: Vec<(String, Buttons)>,
    pub started: bool,
    /// What the helper bot sent to others: user, text, buttons, file, replied message.
    pub bot_sent: Vec<BotSent>,
    /// Messages the helper bot forwarded to the owner, with their new IDs.
    pub forwarded: Vec<(i32, i32)>,
    /// Private messages as the helper bot sees them.
    bot_box: HashMap<i32, tl::types::Message>,
    bot_pts: i32,
    pub bot_commands: Vec<(String, String)>,
    pub last_name: String,
    pub bio: String,
    pub profile_changes: usize,
    /// Members of [`CHANNEL`].
    pub members: Vec<i64>,
    /// When people joined [`GROUP`].
    pub joined: HashMap<i64, i32>,
    /// Admins of [`GROUP`] besides the owner.
    pub admins: Vec<i64>,
    /// How often the admin list was requested.
    pub admin_lookups: usize,
    /// The bot's answer to the inline query, and who waits for it.
    inline: Option<tl::types::InputBotInlineResult>,
    /// Buttons of every non-empty answer to an inline query.
    pub inline_results: Vec<Buttons>,
    /// Rich messages by who sent them: "akun" or "bot".
    pub rich: Vec<(&'static str, tl::types::RichMessage)>,
    /// Refuses rich messages, as an account without Premium or a picky server would.
    pub no_rich: bool,
    /// How long every answer takes, as over a real network.
    pub lag: Duration,
    /// When each request came, what it was, and whether the helper bot sent it.
    pub calls: Vec<(Instant, String, bool)>,
    /// Refuses to turn a rich message into a normal one.
    pub stay_rich: bool,
    /// Complete content of rich messages that were delivered in part.
    pub whole: Option<tl::enums::Message>,
    waiting: Option<i64>,
    to_user: Option<mpsc::UnboundedSender<Vec<u8>>>,
    to_bot: Option<mpsc::UnboundedSender<Vec<u8>>>,
}

pub struct Sent {
    pub bytes: Vec<u8>,
    pub photo: bool,
    pub mime: String,
    pub attributes: Vec<tl::enums::DocumentAttribute>,
    pub thumb: Option<Vec<u8>>,
}

#[derive(Debug, PartialEq)]
pub struct BotSent {
    pub to: i64,
    pub text: String,
    pub keys: Buttons,
    pub file: Option<i64>,
    pub reply_to: Option<i32>,
}

/// Rows of `(label, data or link)`.
pub type Buttons = Vec<Vec<(String, String)>>;

fn buttons(m: Option<tl::enums::ReplyMarkup>) -> Buttons {
    let Some(tl::enums::ReplyMarkup::ReplyInlineMarkup(m)) = m else { return vec![] };
    let one = |x: tl::enums::KeyboardInlineButton| {
        let tl::enums::KeyboardInlineButton::Button(x) = x;
        let to = match x.r#type {
            tl::enums::InlineButtonType::Callback(c) => String::from_utf8(c.data).unwrap(),
            tl::enums::InlineButtonType::Url(u) => u.url,
            other => panic!("{other:?}"),
        };
        (x.text, to)
    };
    m.rows
        .into_iter()
        .map(|tl::enums::KeyboardInlineButtonRow::Row(r)| r.buttons.into_iter().map(one).collect())
        .collect()
}

pub struct Server {
    pub world: Arc<Mutex<World>>,
    pub app: Arc<App>,
    push: mpsc::UnboundedSender<Vec<u8>>,
    pub control: Mutex<mpsc::Receiver<crate::app::Control>>,
    _dir: tempfile::TempDir,
}

fn bytes(x: &impl Serializable) -> Vec<u8> {
    x.to_bytes()
}

fn no_updates() -> Vec<u8> {
    tl::enums::Updates::Updates(tl::types::Updates {
        updates: vec![],
        users: vec![],
        chats: vec![],
        date: 1,
        seq: 0,
    })
    .to_bytes()
}

pub fn user(id: i64, name: &str, contact: bool, bot: bool) -> tl::enums::User {
    let mut buf = vec![];
    let mut b = |x: &[u8]| buf.extend_from_slice(x);
    tl::types::User::CONSTRUCTOR_ID.serialize(&mut b);
    let on = |x: bool, n: u32| u32::from(x) << n;
    (0b1011 | on(id == ME, 10) | on(contact, 11) | on(bot, 14)).serialize(&mut b);
    0u32.serialize(&mut b);
    id.serialize(&mut b);
    (id * 7).serialize(&mut b);
    name.to_string().serialize(&mut b);
    name.to_lowercase().serialize(&mut b);
    if bot {
        1i32.serialize(&mut b);
    }
    tl::enums::User::from_bytes(&buf).unwrap()
}

fn helper() -> tl::enums::User {
    let mut buf = vec![];
    let mut b = |x: &[u8]| buf.extend_from_slice(x);
    tl::types::User::CONSTRUCTOR_ID.serialize(&mut b);
    (0b1011u32 | (1 << 14) | (1 << 19)).serialize(&mut b);
    0u32.serialize(&mut b);
    HELPER.serialize(&mut b);
    (HELPER * 7).serialize(&mut b);
    "Asisten".to_string().serialize(&mut b);
    "asisten_bot".to_string().serialize(&mut b);
    1i32.serialize(&mut b);
    String::new().serialize(&mut b);
    tl::enums::User::from_bytes(&buf).unwrap()
}

fn group() -> tl::enums::Chat {
    chat(GROUP, "Grup Uji", 8)
}

/// `kind`: 5 for a channel, 8 for a supergroup.
fn chat(id: i64, title: &str, kind: u32) -> tl::enums::Chat {
    let mut buf = vec![];
    let mut b = |x: &[u8]| buf.extend_from_slice(x);
    tl::types::Channel::CONSTRUCTOR_ID.serialize(&mut b);
    // The owner created everything here.
    (1 | (1u32 << kind) | (1 << 13)).serialize(&mut b);
    0u32.serialize(&mut b);
    id.serialize(&mut b);
    (id * 7).serialize(&mut b);
    title.to_string().serialize(&mut b);
    tl::enums::ChatPhoto::Empty.serialize(&mut b);
    1i32.serialize(&mut b);
    tl::enums::Chat::from_bytes(&buf).unwrap()
}

/// A message in [`GROUP`].
pub fn in_group(id: i32, from: i64, text: &str) -> tl::types::Message {
    in_chat(GROUP, id, from, text)
}

fn in_chat(chat: i64, id: i32, from: i64, text: &str) -> tl::types::Message {
    let mut m = message(id, from, from == ME, text);
    m.peer_id = tl::types::PeerChannel { channel_id: chat }.into();
    m.from_id = Some(tl::types::PeerUser { user_id: from }.into());
    m
}

/// A private message as stored by the server.
pub fn message(id: i32, chat: i64, out: bool, text: &str) -> tl::types::Message {
    let mut buf = vec![];
    let mut b = |x: &[u8]| buf.extend_from_slice(x);
    tl::types::Message::CONSTRUCTOR_ID.serialize(&mut b);
    (u32::from(out) << 1).serialize(&mut b);
    0u32.serialize(&mut b);
    id.serialize(&mut b);
    tl::enums::Peer::User(tl::types::PeerUser { user_id: chat }).serialize(&mut b);
    1i32.serialize(&mut b);
    text.to_string().serialize(&mut b);
    match tl::enums::Message::from_bytes(&buf).unwrap() {
        tl::enums::Message::Message(m) => m,
        _ => unreachable!(),
    }
}

/// What the server makes of rich content.
fn stored(x: tl::enums::InputRichMessage) -> tl::types::RichMessage {
    let tl::enums::InputRichMessage::Message(x) = x else { panic!("{x:?}") };
    let (photos, documents) = (vec![], vec![]);
    tl::types::RichMessage { rtl: false, part: false, blocks: x.blocks, photos, documents }
}

/// The message with its text as rich content instead.
pub fn rich(mut m: tl::types::Message, part: bool) -> tl::types::Message {
    let text = tl::types::TextPlain { text: std::mem::take(&mut m.message) }.into();
    let blocks = vec![tl::types::PageBlockHeading1 { text }.into()];
    let (photos, documents) = (vec![], vec![]);
    let all = tl::types::RichMessage { rtl: false, part, blocks, photos, documents };
    m.rich_message = Some(all.into());
    m
}

/// A service message in the group.
fn event(id: i32, from: i64, action: tl::enums::MessageAction) -> tl::enums::Message {
    let mut buf = vec![];
    let mut b = |x: &[u8]| buf.extend_from_slice(x);
    tl::types::MessageService::CONSTRUCTOR_ID.serialize(&mut b);
    (1u32 << 8).serialize(&mut b);
    id.serialize(&mut b);
    tl::enums::Peer::User(tl::types::PeerUser { user_id: from }).serialize(&mut b);
    tl::enums::Peer::Channel(tl::types::PeerChannel { channel_id: GROUP }).serialize(&mut b);
    1i32.serialize(&mut b);
    action.serialize(&mut b);
    tl::enums::Message::from_bytes(&buf).unwrap()
}

/// In a forum topic, as an answer to `to` or just written there.
pub fn in_topic(mut m: tl::types::Message, topic: i32, to: Option<i32>) -> tl::types::Message {
    let mut buf = vec![];
    let mut b = |x: &[u8]| buf.extend_from_slice(x);
    tl::types::MessageReplyHeader::CONSTRUCTOR_ID.serialize(&mut b);
    (1u32 << 3 | 1 << 4 | u32::from(to.is_some()) << 1).serialize(&mut b);
    to.unwrap_or(topic).serialize(&mut b);
    if to.is_some() {
        topic.serialize(&mut b);
    }
    m.reply_to = Some(tl::enums::MessageReplyHeader::from_bytes(&buf).unwrap());
    m
}

pub fn replying(mut m: tl::types::Message, to: i32) -> tl::types::Message {
    let mut buf = vec![];
    let mut b = |x: &[u8]| buf.extend_from_slice(x);
    tl::types::MessageReplyHeader::CONSTRUCTOR_ID.serialize(&mut b);
    (1u32 << 4).serialize(&mut b);
    to.serialize(&mut b);
    m.reply_to = Some(tl::enums::MessageReplyHeader::from_bytes(&buf).unwrap());
    m
}

pub fn document(
    id: i64,
    mime: &str,
    size: usize,
    attributes: Vec<tl::enums::DocumentAttribute>,
) -> tl::enums::MessageMedia {
    tl::types::MessageMediaDocument {
        nopremium: false,
        spoiler: false,
        video: false,
        round: false,
        voice: false,
        document: Some(
            tl::types::Document {
                id,
                access_hash: 1,
                file_reference: vec![1],
                date: 1,
                mime_type: mime.into(),
                size: size as i64,
                thumbs: None,
                video_thumbs: None,
                dc_id: 2,
                attributes,
            }
            .into(),
        ),
        alt_documents: None,
        video_cover: None,
        video_timestamp: None,
        ttl_seconds: None,
    }
    .into()
}

pub fn sticker_attribute(emoji: &str) -> tl::enums::DocumentAttribute {
    tl::types::DocumentAttributeSticker {
        mask: false,
        alt: emoji.into(),
        stickerset: tl::enums::InputStickerSet::Empty,
        mask_coords: None,
    }
    .into()
}

fn config() -> Vec<u8> {
    let mut buf = vec![];
    let mut b = |x: &[u8]| buf.extend_from_slice(x);
    tl::types::Config::CONSTRUCTOR_ID.serialize(&mut b);
    0u32.serialize(&mut b);
    (1i32, 2i32).0.serialize(&mut b);
    2i32.serialize(&mut b);
    false.serialize(&mut b);
    2i32.serialize(&mut b);
    Vec::<tl::enums::DcOption>::new().serialize(&mut b);
    String::new().serialize(&mut b);
    for _ in 0..21 {
        0i32.serialize(&mut b);
    }
    String::new().serialize(&mut b);
    for _ in 0..3 {
        0i32.serialize(&mut b);
    }
    buf
}

const OWN_FILE: i64 = 5555;

/// Bots may leave out the access hash.
fn bot_target(p: &tl::enums::InputPeer) -> i64 {
    match p {
        tl::enums::InputPeer::User(u) => u.user_id,
        other => panic!("{other:?}"),
    }
}

fn replied(r: Option<tl::enums::InputReplyTo>) -> Option<i32> {
    match r? {
        tl::enums::InputReplyTo::Message(m) => Some(m.reply_to_msg_id),
        other => panic!("{other:?}"),
    }
}

impl World {
    fn ask_bot(&self, from: i64, query: &str) {
        self.tell_bot(
            tl::types::UpdateBotInlineQuery {
                query_id: 1,
                user_id: from,
                query: query.into(),
                geo: None,
                peer_type: None,
                offset: String::new(),
            }
            .into(),
        );
    }

    fn tell_bot(&self, update: tl::enums::Update) {
        let u = tl::enums::Updates::Updates(tl::types::Updates {
            updates: vec![update],
            users: self.users.values().cloned().collect(),
            chats: vec![],
            date: 1,
            seq: 0,
        });
        self.to_bot.as_ref().unwrap().send(u.to_bytes()).unwrap();
    }

    /// A private message to the helper bot. Real IDs differ between accounts, too.
    fn write_to_bot(&mut self, mut m: tl::types::Message, from: i64) {
        m.out = false;
        m.peer_id = tl::types::PeerUser { user_id: from }.into();
        self.bot_box.insert(m.id, m.clone());
        self.bot_pts += 1;
        let pts = self.bot_pts;
        self.tell_bot(tl::types::UpdateNewMessage { message: m.into(), pts, pts_count: 1 }.into());
    }

    /// The answer to something the helper bot sent.
    fn bot_wrote(&mut self, to: i64, text: &str, random_id: i64) -> (i32, Reply) {
        self.last_id += 1;
        self.bot_pts += 1;
        let (id, pts) = (self.last_id, self.bot_pts);
        let m = message(id, to, true, text);
        self.bot_box.insert(id, m.clone());
        let new = tl::types::UpdateNewMessage { message: m.into(), pts, pts_count: 1 }.into();
        let u = tl::enums::Updates::Updates(tl::types::Updates {
            updates: vec![tl::types::UpdateMessageId { id, random_id }.into(), new],
            users: self.users.values().cloned().collect(),
            chats: vec![],
            date: 1,
            seq: 0,
        });
        (id, Ok(u.to_bytes()))
    }

    fn next_channel_pts(&mut self, channel: i64, by: i32) -> i32 {
        let pts = self.channel_pts.entry(channel).or_insert(1);
        *pts += by;
        *pts
    }

    fn next_pts(&mut self) -> i32 {
        self.pts += 1;
        self.pts
    }

    fn peer(p: &tl::enums::InputPeer) -> i64 {
        match p {
            tl::enums::InputPeer::PeerSelf => ME,
            tl::enums::InputPeer::User(u) => {
                assert_eq!(u.access_hash, u.user_id * 7, "wrong access hash");
                u.user_id
            }
            tl::enums::InputPeer::Channel(c) => {
                assert_eq!(c.access_hash, c.channel_id * 7, "wrong access hash");
                c.channel_id
            }
            _ => panic!("unexpected peer {p:?}"),
        }
    }

    /// Answers a send like Telegram: short for plain text to a user, else with the whole
    /// message, which the client then also treats as an update.
    fn sent(
        &mut self,
        peer: &tl::enums::InputPeer,
        text: String,
        media: Option<tl::enums::MessageMedia>,
        random_id: i64,
    ) -> Reply {
        let to = Self::peer(peer);
        let channel = to == GROUP || to == LOG;
        if to == LOG && self.log_gone {
            return Err("CHANNEL_PRIVATE");
        }
        let label = if media.is_some() { "[media]" } else { "" };
        self.sent.push((to, format!("{label}{text}")));
        self.last_id += 1;
        let id = self.last_id;
        if media.is_none() && !channel {
            let pts = self.next_pts();
            self.messages.insert(id, message(id, to, to != ME, &text));
            return Ok(tl::enums::Updates::UpdateShortSentMessage(
                tl::types::UpdateShortSentMessage {
                    out: true,
                    id,
                    pts,
                    pts_count: 1,
                    date: 1,
                    media: None,
                    entities: None,
                    ttl_period: None,
                },
            )
            .to_bytes());
        }
        let mut m =
            if channel { in_chat(to, id, ME, &text) } else { message(id, to, to != ME, &text) };
        m.media = media;
        self.messages.insert(id, m.clone());
        let new = if channel {
            let pts = self.next_channel_pts(to, 1);
            tl::types::UpdateNewChannelMessage { message: m.into(), pts, pts_count: 1 }.into()
        } else {
            let pts = self.next_pts();
            tl::types::UpdateNewMessage { message: m.into(), pts, pts_count: 1 }.into()
        };
        Ok(tl::enums::Updates::Updates(tl::types::Updates {
            updates: vec![tl::types::UpdateMessageId { id, random_id }.into(), new],
            users: self.users.values().cloned().collect(),
            chats: vec![group(), chat(LOG, "Ferrobot Log", 5)],
            date: 1,
            seq: 0,
        })
        .to_bytes())
    }

    fn listing(&self, messages: Vec<tl::types::Message>) -> Reply {
        self.listing_of(messages.into_iter().map(tl::enums::Message::Message).collect())
    }

    fn listing_of(&self, messages: Vec<tl::enums::Message>) -> Reply {
        Ok(bytes(&tl::enums::messages::Messages::Messages(tl::types::messages::Messages {
            messages,
            topics: vec![],
            chats: vec![group()],
            users: self.users.values().cloned().collect(),
        })))
    }

    fn check_item(&self, item: &tl::enums::InputStickerSetItem) -> Result<String, &'static str> {
        let tl::enums::InputStickerSetItem::Item(i) = item;
        let tl::enums::InputDocument::Document(d) = &i.document else {
            return Err("STICKERS_EMPTY");
        };
        if self.only_own_files && d.id != OWN_FILE {
            return Err("STICKER_FILE_INVALID");
        }
        Ok(i.emoji.clone())
    }

    /// `req` is the ID of the request, `bot` tells which account sent it.
    fn answer(&mut self, body: &[u8], req: i64, bot: bool) -> Reply {
        use tl::functions as f;
        let id = u32::from_le_bytes(body[..4].try_into().unwrap());
        macro_rules! call {
            ($t:ty) => {
                <$t>::from_bytes(&body[4..]).unwrap()
            };
        }
        const INVOKE_WITH_LAYER: u32 = 0xda9b0d0d;
        match id {
            INVOKE_WITH_LAYER => Ok(config()),
            f::updates::GetState::CONSTRUCTOR_ID => {
                Ok(bytes(&tl::enums::updates::State::State(tl::types::updates::State {
                    pts: if bot { self.bot_pts } else { self.pts },
                    qts: 0,
                    date: 1,
                    seq: 0,
                    unread_count: 0,
                })))
            }
            f::updates::GetDifference::CONSTRUCTOR_ID => {
                Ok(bytes(&tl::enums::updates::Difference::Empty(
                    tl::types::updates::DifferenceEmpty { date: 1, seq: 0 },
                )))
            }
            f::messages::GetMessages::CONSTRUCTOR_ID | f::channels::GetMessages::CONSTRUCTOR_ID => {
                let wanted = if id == f::messages::GetMessages::CONSTRUCTOR_ID {
                    call!(f::messages::GetMessages).id
                } else {
                    call!(f::channels::GetMessages).id
                };
                let messages = if bot { &self.bot_box } else { &self.messages };
                let found = wanted
                    .iter()
                    .filter_map(|x| match x {
                        tl::enums::InputMessage::Id(x) => messages.get(&x.id).cloned(),
                        tl::enums::InputMessage::ReplyTo(x) => {
                            match messages.get(&x.id)?.reply_to.as_ref()? {
                                tl::enums::MessageReplyHeader::Header(h) => {
                                    messages.get(&h.reply_to_msg_id?).cloned()
                                }
                                _ => None,
                            }
                        }
                        _ => None,
                    })
                    .collect();
                self.listing(found)
            }
            f::messages::Search::CONSTRUCTOR_ID => self.listing(self.history.clone()),
            f::messages::GetHistory::CONSTRUCTOR_ID => {
                let r = call!(f::messages::GetHistory);
                let own = self.messages.values().cloned().map(tl::enums::Message::Message);
                let events = self.events.iter().map(|(id, a)| event(*id, ME, a.clone()));
                let mut all: Vec<_> = own.chain(events).filter(|m| m.id() < r.offset_id).collect();
                all.sort_by_key(|m| -m.id());
                self.listing_of(all)
            }
            f::users::GetUsers::CONSTRUCTOR_ID => {
                let r = call!(f::users::GetUsers);
                let l: Vec<_> =
                    r.id.iter()
                        .map(|u| match u {
                            tl::enums::InputUser::User(u) => self.users[&u.user_id].clone(),
                            _ if bot => helper(),
                            _ => self.users[&ME].clone(),
                        })
                        .collect();
                Ok(bytes(&l))
            }
            f::messages::SendMessage::CONSTRUCTOR_ID => {
                let r = call!(f::messages::SendMessage);
                if bot {
                    let to = bot_target(&r.peer);
                    let keys = buttons(r.reply_markup);
                    if to != ME {
                        let reply_to = replied(r.reply_to);
                        let text = r.message.clone();
                        self.bot_sent.push(BotSent { to, text, keys, file: None, reply_to });
                    } else if !self.started {
                        return Err("PEER_ID_INVALID");
                    } else {
                        self.told.push((r.message.clone(), keys));
                    }
                    return self.bot_wrote(to, &r.message, r.random_id).1;
                }
                if let Some(date) = r.schedule_date {
                    let to = Self::peer(&r.peer);
                    self.scheduled.push((to, date, r.message.clone()));
                    let m = message(1, ME, false, &r.message);
                    return Ok(tl::enums::Updates::Updates(tl::types::Updates {
                        updates: vec![
                            tl::types::UpdateMessageId { id: 1, random_id: r.random_id }.into(),
                            tl::types::UpdateNewScheduledMessage { message: m.into() }.into(),
                        ],
                        users: vec![],
                        chats: vec![],
                        date: 1,
                        seq: 0,
                    })
                    .to_bytes());
                }
                if let Some(x) = r.rich_message {
                    if self.no_rich {
                        return Err("PREMIUM_ACCOUNT_REQUIRED");
                    }
                    self.rich.push(("akun", stored(x)));
                }
                self.sent(&r.peer, r.message, None, r.random_id)
            }
            f::messages::SendMedia::CONSTRUCTOR_ID => {
                let r = call!(f::messages::SendMedia);
                let bytes_of = |f: &tl::enums::InputFile| match f {
                    tl::enums::InputFile::File(f) => self.uploads[&f.id].clone(),
                    other => panic!("{other:?}"),
                };
                let sent = match &r.media {
                    tl::enums::InputMedia::UploadedDocument(d) => Some(Sent {
                        bytes: bytes_of(&d.file),
                        photo: false,
                        mime: d.mime_type.clone(),
                        attributes: d.attributes.clone(),
                        thumb: d.thumb.as_ref().map(bytes_of),
                    }),
                    tl::enums::InputMedia::UploadedPhoto(p) => Some(Sent {
                        bytes: bytes_of(&p.file),
                        photo: true,
                        mime: String::new(),
                        attributes: vec![],
                        thumb: None,
                    }),
                    _ => None,
                };
                self.media.extend(sent);
                let id = match &r.media {
                    tl::enums::InputMedia::Document(d) => match &d.id {
                        tl::enums::InputDocument::Document(d) => d.id,
                        _ => 0,
                    },
                    _ => OWN_FILE,
                };
                if bot {
                    let (to, text) = (bot_target(&r.peer), r.message.clone());
                    let (keys, reply_to) = (buttons(r.reply_markup), replied(r.reply_to));
                    self.bot_sent.push(BotSent { to, text, keys, file: Some(id), reply_to });
                    return self.bot_wrote(to, &r.message, r.random_id).1;
                }
                if Self::peer(&r.peer) == HELPER {
                    let mut m = message(self.last_id + 5000, ME, false, &r.message);
                    m.media = Some(document(id, "x/y", 1, vec![]));
                    self.write_to_bot(m, ME);
                }
                self.sent(&r.peer, r.message, Some(document(id, "x/y", 1, vec![])), r.random_id)
            }
            f::messages::ForwardMessages::CONSTRUCTOR_ID => {
                let r = call!(f::messages::ForwardMessages);
                if bot {
                    let text = self.bot_box[&r.id[0]].message.clone();
                    let (id, reply) = self.bot_wrote(bot_target(&r.to_peer), &text, r.random_id[0]);
                    self.forwarded.push((r.id[0], id));
                    return reply;
                }
                let m = self.messages[&r.id[0]].clone();
                self.sent(&r.to_peer, m.message, m.media, r.random_id[0])
            }
            f::messages::EditMessage::CONSTRUCTOR_ID => {
                let r = call!(f::messages::EditMessage);
                if let Some(x) = r.rich_message {
                    if self.no_rich {
                        return Err("PREMIUM_ACCOUNT_REQUIRED");
                    }
                    self.rich.push(("akun", stored(x)));
                    return Ok(no_updates());
                }
                let text = r.message.unwrap_or_default();
                if let Some(m) = self.messages.get_mut(&r.id) {
                    m.message = text.clone();
                }
                self.edits.push(text);
                Ok(no_updates())
            }
            f::messages::DeleteMessages::CONSTRUCTOR_ID => {
                let r = call!(f::messages::DeleteMessages);
                let n = r.id.len() as i32;
                self.deleted.extend(r.id);
                self.pts += n;
                Ok(bytes(&tl::enums::messages::AffectedMessages::Messages(
                    tl::types::messages::AffectedMessages { pts: self.pts, pts_count: n },
                )))
            }
            f::channels::DeleteMessages::CONSTRUCTOR_ID => {
                let r = call!(f::channels::DeleteMessages);
                let n = r.id.len() as i32;
                self.deleted.extend(r.id);
                let tl::enums::InputChannel::Channel(c) = r.channel else { panic!() };
                let pts = self.next_channel_pts(c.channel_id, n);
                Ok(bytes(&tl::enums::messages::AffectedMessages::Messages(
                    tl::types::messages::AffectedMessages { pts, pts_count: n },
                )))
            }
            f::channels::GetChannels::CONSTRUCTOR_ID => {
                Ok(bytes(&tl::enums::messages::Chats::Chats(tl::types::messages::Chats {
                    chats: vec![group()],
                })))
            }
            f::channels::EditBanned::CONSTRUCTOR_ID => {
                let r = call!(f::channels::EditBanned);
                let tl::enums::ChatBannedRights::Rights(rights) = r.banned_rights;
                self.banned.push((Self::peer(&r.participant), rights));
                Ok(no_updates())
            }
            f::messages::EditChatDefaultBannedRights::CONSTRUCTOR_ID => {
                let r = call!(f::messages::EditChatDefaultBannedRights);
                let tl::enums::ChatBannedRights::Rights(rights) = r.banned_rights;
                self.default_rights = Some(rights);
                Ok(no_updates())
            }
            f::channels::CreateChannel::CONSTRUCTOR_ID => {
                self.channels_made += 1;
                self.log_gone = false;
                Ok(tl::enums::Updates::Updates(tl::types::Updates {
                    updates: vec![],
                    users: vec![],
                    chats: vec![chat(LOG, "Ferrobot Log", 5)],
                    date: 1,
                    seq: 0,
                })
                .to_bytes())
            }
            f::channels::GetParticipants::CONSTRUCTOR_ID => {
                let r = call!(f::channels::GetParticipants);
                self.admin_lookups += 1;
                let mut participants = vec![];
                if r.offset == 0 {
                    for id in self.admins.iter().chain([&ME]) {
                        let mut buf = vec![];
                        let mut b = |x: &[u8]| buf.extend_from_slice(x);
                        tl::types::ChannelParticipantCreator::CONSTRUCTOR_ID.serialize(&mut b);
                        0u32.serialize(&mut b);
                        id.serialize(&mut b);
                        tl::types::ChatAdminRights::CONSTRUCTOR_ID.serialize(&mut b);
                        0u32.serialize(&mut b);
                        participants.push(tl::enums::ChannelParticipant::from_bytes(&buf).unwrap());
                    }
                }
                Ok(bytes(&tl::enums::channels::ChannelParticipants::Participants(
                    tl::types::channels::ChannelParticipants {
                        count: participants.len() as i32,
                        participants,
                        chats: vec![],
                        users: self.users.values().cloned().collect(),
                    },
                )))
            }
            f::channels::GetParticipant::CONSTRUCTOR_ID => {
                let r = call!(f::channels::GetParticipant);
                let user = Self::peer(&r.participant);
                let mut buf = vec![];
                let mut b = |x: &[u8]| buf.extend_from_slice(x);
                if user == ME {
                    tl::types::ChannelParticipantCreator::CONSTRUCTOR_ID.serialize(&mut b);
                    0u32.serialize(&mut b);
                    user.serialize(&mut b);
                    tl::types::ChatAdminRights::CONSTRUCTOR_ID.serialize(&mut b);
                    0u32.serialize(&mut b);
                } else if let Some(rights) = self
                    .banned
                    .iter()
                    .rev()
                    .find(|x| x.0 == user)
                    .map(|x| x.1.clone())
                    .filter(|x| x.send_messages && self.joined.contains_key(&user))
                {
                    tl::types::ChannelParticipantBanned::CONSTRUCTOR_ID.serialize(&mut b);
                    0u32.serialize(&mut b);
                    tl::enums::Peer::User(tl::types::PeerUser { user_id: user }).serialize(&mut b);
                    ME.serialize(&mut b);
                    1i32.serialize(&mut b);
                    tl::enums::ChatBannedRights::Rights(rights).serialize(&mut b);
                } else if self.members.contains(&user) || self.joined.contains_key(&user) {
                    tl::types::ChannelParticipant::CONSTRUCTOR_ID.serialize(&mut b);
                    0u32.serialize(&mut b);
                    user.serialize(&mut b);
                    self.joined.get(&user).copied().unwrap_or(1).serialize(&mut b);
                } else {
                    return Err("USER_NOT_PARTICIPANT");
                }
                Ok(bytes(&tl::enums::channels::ChannelParticipant::Participant(
                    tl::types::channels::ChannelParticipant {
                        participant: tl::enums::ChannelParticipant::from_bytes(&buf).unwrap(),
                        chats: vec![],
                        users: vec![],
                    },
                )))
            }
            f::messages::GetDialogs::CONSTRUCTOR_ID => {
                let mut buf = vec![];
                let mut b = |x: &[u8]| buf.extend_from_slice(x);
                tl::types::Dialog::CONSTRUCTOR_ID.serialize(&mut b);
                0u32.serialize(&mut b);
                tl::enums::Peer::Channel(tl::types::PeerChannel { channel_id: GROUP })
                    .serialize(&mut b);
                for _ in 0..7 {
                    0i32.serialize(&mut b);
                }
                tl::types::PeerNotifySettings::CONSTRUCTOR_ID.serialize(&mut b);
                0u32.serialize(&mut b);
                Ok(bytes(&tl::enums::messages::Dialogs::Dialogs(tl::types::messages::Dialogs {
                    dialogs: vec![tl::enums::Dialog::from_bytes(&buf).unwrap()],
                    messages: vec![],
                    chats: vec![group()],
                    users: vec![],
                })))
            }
            f::contacts::ResolveUsername::CONSTRUCTOR_ID
                if call!(f::contacts::ResolveUsername).username == "kanal" =>
            {
                Ok(bytes(&tl::enums::contacts::ResolvedPeer::Peer(
                    tl::types::contacts::ResolvedPeer {
                        peer: tl::types::PeerChannel { channel_id: CHANNEL }.into(),
                        chats: vec![chat(CHANNEL, "Kanal", 5)],
                        users: vec![],
                    },
                )))
            }
            f::contacts::ResolveUsername::CONSTRUCTOR_ID => Ok(bytes(
                &tl::enums::contacts::ResolvedPeer::Peer(tl::types::contacts::ResolvedPeer {
                    peer: tl::types::PeerUser { user_id: HELPER }.into(),
                    chats: vec![],
                    users: vec![helper()],
                }),
            )),
            f::messages::GetInlineBotResults::CONSTRUCTOR_ID => {
                let r = call!(f::messages::GetInlineBotResults);
                self.waiting = Some(req);
                self.ask_bot(ME, &r.query);
                Err(LATER)
            }
            f::messages::SetInlineBotResults::CONSTRUCTOR_ID => {
                assert!(bot);
                let r = call!(f::messages::SetInlineBotResults);
                if self.no_rich
                    && r.results.iter().any(|x| format!("{x:?}").contains("RichMessage("))
                {
                    return Err("RICH_MESSAGE_INVALID");
                }
                self.inline = r.results.into_iter().next().map(|x| match x {
                    tl::enums::InputBotInlineResult::Result(x) => x,
                    other => panic!("{other:?}"),
                });
                if let Some(x) = &self.inline
                    && let tl::enums::InputBotInlineMessage::Text(t) = &x.send_message
                {
                    self.inline_results.push(buttons(t.reply_markup.clone()));
                }
                if let Some(req) = self.waiting.take() {
                    let results = self.inline.iter().map(|x| {
                        tl::types::BotInlineResult {
                            id: x.id.clone(),
                            r#type: x.r#type.clone(),
                            title: None,
                            description: None,
                            url: None,
                            thumb: None,
                            content: None,
                            send_message: tl::types::BotInlineMessageText {
                                no_webpage: true,
                                invert_media: false,
                                message: String::new(),
                                entities: None,
                                reply_markup: None,
                            }
                            .into(),
                        }
                        .into()
                    });
                    let found = tl::types::messages::BotResults {
                        gallery: false,
                        query_id: 1,
                        next_offset: None,
                        switch_pm: None,
                        switch_webview: None,
                        results: results.collect(),
                        cache_time: 0,
                        users: vec![],
                    };
                    let mut b = 0xf35c6d01u32.to_le_bytes().to_vec();
                    b.extend(req.to_le_bytes());
                    b.extend(bytes(&tl::enums::messages::BotResults::Results(found)));
                    self.to_user.as_ref().unwrap().send(b).unwrap();
                }
                Ok(bytes(&true))
            }
            f::messages::SendInlineBotResult::CONSTRUCTOR_ID => {
                let r = call!(f::messages::SendInlineBotResult);
                let x = self.inline.take().unwrap();
                assert_eq!(x.id, r.id);
                let to = Self::peer(&r.peer);
                self.last_id += 1;
                match x.send_message {
                    tl::enums::InputBotInlineMessage::Text(t) => {
                        let m = message(self.last_id, to, true, &t.message);
                        self.messages.insert(self.last_id, m);
                        self.shown.push((to, t.message, buttons(t.reply_markup)));
                    }
                    tl::enums::InputBotInlineMessage::RichMessage(t) => {
                        let content = stored(t.rich_message);
                        let mut m = message(self.last_id, to, true, "");
                        m.rich_message = Some(content.clone().into());
                        self.messages.insert(self.last_id, m);
                        self.inline_results.push(buttons(t.reply_markup));
                        self.rich.push(("bot", content));
                    }
                    other => panic!("{other:?}"),
                }
                let id = tl::types::UpdateMessageId { id: self.last_id, random_id: r.random_id };
                Ok(tl::enums::Updates::Updates(tl::types::Updates {
                    updates: vec![id.into()],
                    users: vec![],
                    chats: vec![],
                    date: 1,
                    seq: 0,
                })
                .to_bytes())
            }
            f::messages::GetRichMessage::CONSTRUCTOR_ID => {
                let messages = self.whole.iter().cloned().collect();
                Ok(bytes(&tl::enums::messages::Messages::Messages(tl::types::messages::Messages {
                    messages,
                    topics: vec![],
                    chats: vec![],
                    users: vec![],
                })))
            }
            f::messages::EditInlineBotMessage::CONSTRUCTOR_ID => {
                assert!(bot);
                let r = call!(f::messages::EditInlineBotMessage);
                match (r.rich_message, r.message) {
                    (Some(_), _) if self.no_rich => return Err("RICH_MESSAGE_INVALID"),
                    (Some(x), _) => self.rich.push(("ubah", stored(x))),
                    (None, Some(_)) if self.stay_rich => return Err("MESSAGE_TYPE_INVALID"),
                    (None, text) => self.changed.push((text.unwrap(), buttons(r.reply_markup))),
                }
                Ok(bytes(&true))
            }
            f::messages::SetBotCallbackAnswer::CONSTRUCTOR_ID => {
                let r = call!(f::messages::SetBotCallbackAnswer);
                self.toasts.extend(r.message);
                Ok(bytes(&true))
            }
            f::bots::SetBotCommands::CONSTRUCTOR_ID => {
                let list = call!(f::bots::SetBotCommands).commands.into_iter();
                self.bot_commands = list
                    .map(|tl::enums::BotCommand::Command(c)| (c.command, c.description))
                    .collect();
                Ok(bytes(&true))
            }
            f::help::GetNearestDc::CONSTRUCTOR_ID => {
                Ok(bytes(&tl::enums::NearestDc::Dc(tl::types::NearestDc {
                    country: "ID".into(),
                    this_dc: 2,
                    nearest_dc: 2,
                })))
            }
            f::account::UpdateProfile::CONSTRUCTOR_ID => {
                let r = call!(f::account::UpdateProfile);
                self.profile_changes += 1;
                assert!(r.first_name.is_none());
                self.last_name = r.last_name.unwrap_or(std::mem::take(&mut self.last_name));
                self.bio = r.about.unwrap_or(std::mem::take(&mut self.bio));
                Ok(bytes(&self.users[&ME]))
            }
            f::users::GetFullUser::CONSTRUCTOR_ID => {
                let mut buf = vec![];
                let mut b = |x: &[u8]| buf.extend_from_slice(x);
                tl::types::UserFull::CONSTRUCTOR_ID.serialize(&mut b);
                2u32.serialize(&mut b);
                0u32.serialize(&mut b);
                ME.serialize(&mut b);
                self.bio.serialize(&mut b);
                tl::types::PeerSettings::CONSTRUCTOR_ID.serialize(&mut b);
                0u32.serialize(&mut b);
                tl::types::PeerNotifySettings::CONSTRUCTOR_ID.serialize(&mut b);
                0u32.serialize(&mut b);
                0i32.serialize(&mut b);
                Ok(bytes(&tl::enums::users::UserFull::Full(tl::types::users::UserFull {
                    full_user: tl::enums::UserFull::from_bytes(&buf).unwrap(),
                    chats: vec![],
                    users: vec![],
                })))
            }
            f::channels::ReadHistory::CONSTRUCTOR_ID => {
                let r = call!(f::channels::ReadHistory);
                let tl::enums::InputChannel::Channel(c) = r.channel else { panic!() };
                self.read.push((c.channel_id, r.max_id));
                Ok(bytes(&true))
            }
            f::messages::GetStickerSet::CONSTRUCTOR_ID => {
                let mut buf = vec![];
                let mut b = |x: &[u8]| buf.extend_from_slice(x);
                tl::types::StickerSet::CONSTRUCTOR_ID.serialize(&mut b);
                0u32.serialize(&mut b);
                1i64.serialize(&mut b);
                1i64.serialize(&mut b);
                "Kucing".to_string().serialize(&mut b);
                "kucing".to_string().serialize(&mut b);
                0i32.serialize(&mut b);
                0i32.serialize(&mut b);
                let documents = (1..=self.foreign_pack)
                    .map(|id| match document(id, "image/webp", 9, vec![]) {
                        tl::enums::MessageMedia::Document(d) => d.document.unwrap(),
                        _ => unreachable!(),
                    })
                    .collect();
                Ok(bytes(&tl::enums::messages::StickerSet::Set(tl::types::messages::StickerSet {
                    set: tl::enums::StickerSet::from_bytes(&buf).unwrap(),
                    packs: vec![
                        tl::types::StickerPack { emoticon: "😺".into(), documents: vec![1, 2] }
                            .into(),
                        tl::types::StickerPack { emoticon: "😸".into(), documents: vec![2] }.into(),
                    ],
                    keywords: vec![],
                    documents,
                })))
            }
            f::contacts::Block::CONSTRUCTOR_ID => {
                let r = call!(f::contacts::Block);
                self.blocked.push(Self::peer(&r.id));
                Ok(bytes(&true))
            }
            f::upload::GetFile::CONSTRUCTOR_ID => {
                let r = call!(f::upload::GetFile);
                let from = (r.offset as usize).min(self.file.len());
                let to = (from + r.limit as usize).min(self.file.len());
                Ok(bytes(&tl::enums::upload::File::File(tl::types::upload::File {
                    r#type: tl::enums::storage::FileType::FilePartial,
                    mtime: 1,
                    bytes: self.file[from..to].to_vec(),
                })))
            }
            f::upload::SaveFilePart::CONSTRUCTOR_ID => {
                let r = call!(f::upload::SaveFilePart);
                if r.file_part == 0 {
                    self.uploaded.clear();
                }
                self.uploads.entry(r.file_id).or_default().extend(&r.bytes);
                self.uploaded.extend(r.bytes);
                Ok(bytes(&true))
            }
            f::messages::UploadMedia::CONSTRUCTOR_ID => {
                let r = call!(f::messages::UploadMedia);
                let tl::enums::InputMedia::UploadedDocument(d) = r.media else {
                    return Err("MEDIA_INVALID");
                };
                self.uploaded_mime = d.mime_type.clone();
                Ok(bytes(&document(OWN_FILE, &d.mime_type, self.uploaded.len(), d.attributes)))
            }
            f::stickers::AddStickerToSet::CONSTRUCTOR_ID => {
                let r = call!(f::stickers::AddStickerToSet);
                let tl::enums::InputStickerSet::ShortName(n) = r.stickerset else {
                    return Err("STICKERSET_INVALID");
                };
                let emoji = self.check_item(&r.sticker);
                let limit = self.pack_limit;
                let Some(p) = self.packs.get_mut(&n.short_name) else {
                    return Err("STICKERSET_INVALID");
                };
                if p.1.len() >= limit {
                    return Err("STICKERS_TOO_MUCH");
                }
                p.1.push(emoji?);
                Ok(bytes(&tl::enums::messages::StickerSet::NotModified))
            }
            f::stickers::CreateStickerSet::CONSTRUCTOR_ID => {
                let r = call!(f::stickers::CreateStickerSet);
                let emoji =
                    r.stickers.iter().map(|x| self.check_item(x)).collect::<Result<Vec<_>, _>>()?;
                self.packs.insert(r.short_name, (r.title, emoji));
                Ok(bytes(&tl::enums::messages::StickerSet::NotModified))
            }
            other => {
                self.unhandled.push(other);
                Err("NOT_IN_TEST_SERVER")
            }
        }
    }
}

/// AES key and IV of MTProto 2.0; `x` is 0 for client messages and 8 for server ones.
fn aes_key(msg_key: &[u8], x: usize) -> ([u8; 32], [u8; 32]) {
    let sha = |a: &[u8], b: &[u8]| Sha256::new().chain_update(a).chain_update(b).finalize();
    let a = sha(msg_key, &KEY[x..x + 36]);
    let b = sha(&KEY[40 + x..76 + x], msg_key);
    let mix = |p: &[u8], q: &[u8]| {
        let mut o = [0; 32];
        o[..8].copy_from_slice(&p[..8]);
        o[8..24].copy_from_slice(&q[8..24]);
        o[24..].copy_from_slice(&p[24..32]);
        o
    };
    (mix(&a, &b), mix(&b, &a))
}

/// Splits a container into `(message ID, body)` and unpacks compressed bodies.
fn unpack(id: i64, body: &[u8], out: &mut Vec<(i64, Vec<u8>)>) {
    let num = |b: &[u8]| u32::from_le_bytes(b[..4].try_into().unwrap());
    match num(body) {
        0x73f1f8dc => {
            let mut at = 8;
            for _ in 0..num(&body[4..]) {
                let id = i64::from_le_bytes(body[at..at + 8].try_into().unwrap());
                let len = num(&body[at + 12..]) as usize;
                unpack(id, &body[at + 16..at + 16 + len], out);
                at += 16 + len;
            }
        }
        0x3072cfa1 => {
            let packed = Vec::<u8>::from_bytes(&body[4..]).unwrap();
            let mut plain = vec![];
            flate2::read::GzDecoder::new(&packed[..]).read_to_end(&mut plain).unwrap();
            unpack(id, &plain, out);
        }
        _ => out.push((id, body.to_vec())),
    }
}

async fn serve(
    mut sock: TcpStream,
    world: Arc<Mutex<World>>,
    mut pushes: mpsc::UnboundedReceiver<Vec<u8>>,
    bot: bool,
) {
    let (mut rx, mut tx) = sock.split();
    let (mut session, mut seq, mut count) = ([0u8; 8], 0i32, 0i64);
    let mut inbox = vec![];
    let mut chunk = [0u8; 65536];
    let mut late = VecDeque::<(Instant, Vec<u8>)>::new();
    loop {
        let mut outgoing = vec![];
        let next = late.front().map_or_else(Instant::now, |l| l.0);
        tokio::select! {
            n = rx.read(&mut chunk) => match n {
                Ok(n @ 1..) => inbox.extend_from_slice(&chunk[..n]),
                _ => return,
            },
            Some(p) = pushes.recv() => {
                let at = Instant::now() + world.lock().unwrap().lag;
                late.push_back((at, p));
            }
            _ = tokio::time::sleep_until(next.into()), if !late.is_empty() => {}
        }
        while inbox.len() >= 4 {
            let len = u32::from_le_bytes(inbox[..4].try_into().unwrap()) as usize;
            if inbox.len() < len {
                break;
            }
            let frame: Vec<u8> = inbox.drain(..len).collect();
            let payload = &frame[8..len - 4];
            let (key, iv) = aes_key(&payload[8..24], 0);
            let mut plain = payload[24..].to_vec();
            aes::ige_decrypt(&mut plain, &key, &iv);
            session.copy_from_slice(&plain[8..16]);
            let id = i64::from_le_bytes(plain[16..24].try_into().unwrap());
            let size = u32::from_le_bytes(plain[28..32].try_into().unwrap()) as usize;
            let mut calls = vec![];
            unpack(id, &plain[32..32 + size], &mut calls);
            for (id, body) in calls {
                // Acknowledgements and pings need no answer here.
                let kind = u32::from_le_bytes(body[..4].try_into().unwrap());
                if [0x62d6b459, 0x7abe77ec, 0xf3427b8c].contains(&kind) {
                    continue;
                }
                let mut r = 0xf35c6d01u32.to_le_bytes().to_vec();
                r.extend(id.to_le_bytes());
                let mut w = world.lock().unwrap();
                let name = tl::name_for_id(kind).to_string();
                w.calls.push((Instant::now(), name, bot));
                let at = Instant::now() + w.lag;
                match w.answer(&body, id, bot) {
                    Err(LATER) => continue,
                    Ok(b) => r.extend(b),
                    Err(name) => {
                        r.extend(0x2144ca19u32.to_le_bytes());
                        r.extend(400i32.to_le_bytes());
                        r.extend(name.to_string().to_bytes());
                    }
                }
                late.push_back((at, r));
            }
        }
        while late.front().is_some_and(|l| l.0 <= Instant::now()) {
            outgoing.extend(late.pop_front().map(|l| l.1));
        }
        for body in outgoing {
            count += 1;
            let secs = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
            let mut plain = 0i64.to_le_bytes().to_vec();
            plain.extend(session);
            plain.extend(((secs << 32) | (count * 4 + 1)).to_le_bytes());
            plain.extend(((count * 2 - 1) as i32).to_le_bytes());
            plain.extend((body.len() as i32).to_le_bytes());
            plain.extend(&body);
            let pad = 12 + (16 - (plain.len() + 12) % 16) % 16;
            plain.extend(std::iter::repeat_n(0, pad));
            let large = Sha256::new().chain_update(&KEY[96..128]).chain_update(&plain).finalize();
            let (key, iv) = aes_key(&large[8..24], 8);
            aes::ige_encrypt(&mut plain, &key, &iv);
            let mut frame = ((plain.len() + 24 + 12) as i32).to_le_bytes().to_vec();
            frame.extend(seq.to_le_bytes());
            seq += 1;
            frame.extend(AuthKey::from_bytes(KEY).key_id());
            frame.extend(&large[8..24]);
            frame.extend(&plain);
            frame.extend(crc32fast::hash(&frame).to_le_bytes());
            if tx.write_all(&frame).await.is_err() {
                return;
            }
        }
    }
}

/// A session that is already logged in to the server at `port`.
async fn session(path: std::path::PathBuf, port: u16, id: i64) -> Arc<FileSession> {
    let session = Arc::new(FileSession::open(path).unwrap());
    let mut dc = session.dc_option(2).unwrap().unwrap();
    dc.auth_key = Some(KEY);
    dc.ipv4 = SocketAddrV4::new([127, 0, 0, 1].into(), port);
    session.set_dc_option(&dc).await.unwrap();
    session.set_home_dc_id(2).await.unwrap();
    let me = PeerInfo::User {
        id,
        auth: Some(PeerAuth::from_hash(id * 7)),
        bot: Some(id == HELPER),
        is_self: Some(true),
    };
    session.cache_peer(me).await.unwrap();
    session
}

impl Server {
    /// Adds the helper bot, with its own connection.
    pub async fn with_helper(self) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (push, pushes) = mpsc::unbounded_channel();
        self.world.lock().unwrap().to_bot = Some(push);
        let w = self.world.clone();
        tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            serve(sock, w, pushes, true).await;
        });
        let session = session(self.app.config.data_dir.join("bot.json"), port, HELPER).await;
        crate::assistant::connect(self.app.clone(), session, "", Default::default()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        self
    }

    /// Someone presses a button of a view.
    pub fn press(&self, from: i64, data: &str) {
        self.world.lock().unwrap().tell_bot(
            tl::types::UpdateInlineBotCallbackQuery {
                query_id: 2,
                user_id: from,
                msg_id: tl::types::InputBotInlineMessageId { dc_id: 2, id: 1, access_hash: 1 }
                    .into(),
                chat_instance: 1,
                data: Some(data.as_bytes().to_vec()),
                game_short_name: None,
            }
            .into(),
        );
    }

    /// Someone writes to the helper bot.
    pub fn write_to_bot(&self, from: i64, m: tl::types::Message) {
        self.world.lock().unwrap().write_to_bot(m, from);
    }

    /// Someone types `@asisten_bot query`.
    pub fn inline_query(&self, from: i64, query: &str) {
        self.world.lock().unwrap().ask_bot(from, query);
    }

    /// Starts the server and a complete bot that is connected to it.
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (push, pushes) = mpsc::unbounded_channel();
        let world = Arc::new(Mutex::new(World {
            pts: 1,
            bot_pts: 1,
            last_id: 9000,
            pack_limit: 120,
            to_user: Some(push.clone()),
            users: [(ME, user(ME, "Pew", false, false))].into(),
            ..World::default()
        }));
        let w = world.clone();
        tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            serve(sock, w, pushes, false).await;
        });

        let dir = tempfile::tempdir().unwrap();
        let mut config: Config = toml::from_str("api_id = 1\napi_hash = 'x'\nenable_shell = true\ntts = 'espeak-ng'\n[ai]\nurl = 'https://ai.contoh/v1/'\nmodel = 'm'\nkey = 'kunci'").unwrap();
        // Relative, as with the default `data`: programs may report absolute paths back.
        let up = std::env::current_dir()
            .unwrap()
            .components()
            .skip(1)
            .map(|_| "..")
            .collect::<std::path::PathBuf>();
        config.data_dir = up.join(dir.path().strip_prefix("/").unwrap());
        let session = session(config.session_file(), port, ME).await;

        let SenderPool { runner, updates, handle } = SenderPool::new(session.clone(), 1);
        tokio::spawn(runner.run());
        let client = Client::new(handle);
        assert!(client.is_authorized().await.unwrap());
        let id = PeerId::user(ME).unwrap();
        let peer = session.peer_ref(id).await.unwrap().unwrap();
        let me = Me { id, name: "Pew".into(), peer, premium: false.into() };
        let (control, commands) = mpsc::channel(1);
        let mut app = App::new(client.clone(), session, config, me, control).unwrap();
        // Never the test program itself.
        app.exe = dir.path().join("ferrobot");
        let app = Arc::new(app);
        let mut stream =
            client.stream_updates(updates, UpdatesConfiguration { catch_up: false }).await.unwrap();
        let a = app.clone();
        tokio::spawn(async move {
            while let Ok(u) = stream.next().await {
                tokio::spawn(crate::dispatch::on_update(a.clone(), u));
            }
        });
        // Lets the stream ask for its starting point before the first message arrives.
        tokio::time::sleep(Duration::from_millis(100)).await;
        Self { world, app, push, control: Mutex::new(commands), _dir: dir }
    }

    pub fn add_user(&self, id: i64, name: &str, contact: bool, bot: bool) {
        self.world.lock().unwrap().users.insert(id, user(id, name, contact, bot));
    }

    /// Delivers a private text message the way Telegram does: short, with no sender details.
    pub fn short(&self, id: i32, from: i64, out: bool, text: &str) {
        let mut w = self.world.lock().unwrap();
        w.messages.insert(id, message(id, from, out, text));
        let pts = w.next_pts();
        let u = tl::types::UpdateShortMessage {
            out,
            mentioned: false,
            media_unread: false,
            silent: false,
            id,
            user_id: from,
            message: text.into(),
            pts,
            pts_count: 1,
            date: 1,
            fwd_from: None,
            via_bot_id: None,
            reply_to: None,
            entities: None,
            ttl_period: None,
        };
        self.push.send(tl::enums::Updates::UpdateShortMessage(u).to_bytes()).unwrap();
    }

    /// Delivers a full message, with the details of everyone involved.
    /// Delivers "X joined" (or left) in [`GROUP`].
    pub fn service(&self, id: i32, from: i64, action: tl::enums::MessageAction) {
        self.announce(event(id, from, action), true, false);
    }

    pub fn full(&self, m: tl::types::Message) {
        self.deliver(m, false);
    }

    /// Reports an edit of a message.
    pub fn edit(&self, m: tl::types::Message) {
        self.deliver(m, true);
    }

    fn deliver(&self, m: tl::types::Message, edit: bool) {
        self.world.lock().unwrap().messages.insert(m.id, m.clone());
        let channel = matches!(m.peer_id, tl::enums::Peer::Channel(_));
        self.announce(m.into(), channel, edit);
    }

    fn announce(&self, message: tl::enums::Message, channel: bool, edit: bool) {
        let mut w = self.world.lock().unwrap();
        let update = if channel {
            let pts = w.next_channel_pts(GROUP, 1);
            if edit {
                tl::types::UpdateEditChannelMessage { message, pts, pts_count: 1 }.into()
            } else {
                tl::types::UpdateNewChannelMessage { message, pts, pts_count: 1 }.into()
            }
        } else {
            let pts = w.next_pts();
            if edit {
                tl::types::UpdateEditMessage { message, pts, pts_count: 1 }.into()
            } else {
                tl::types::UpdateNewMessage { message, pts, pts_count: 1 }.into()
            }
        };
        let u = tl::types::Updates {
            updates: vec![update],
            users: w.users.values().cloned().collect(),
            chats: vec![group()],
            date: 1,
            seq: 0,
        };
        self.push.send(tl::enums::Updates::Updates(u).to_bytes()).unwrap();
    }

    /// Waits until the condition holds; fails with the server's state after 5 seconds.
    pub async fn until(&self, what: &str, f: impl Fn(&World) -> bool) {
        // Far more than needed, except on a busy machine like that of GitHub Actions.
        self.wait(what, 1500, f).await;
    }

    /// For things that take a few seconds by design.
    pub async fn until_slow(&self, what: &str, f: impl Fn(&World) -> bool) {
        self.wait(what, 3000, f).await;
    }

    async fn wait(&self, what: &str, tries: u32, f: impl Fn(&World) -> bool) {
        for _ in 0..tries {
            if f(&self.world.lock().unwrap()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let w = self.world.lock().unwrap();
        panic!(
            "timeout: {what}\nsent: {:#?}\nedits: {:#?}\ndeleted: {:?} blocked: {:?}\nunhandled: {:x?}",
            w.sent, w.edits, w.deleted, w.blocked, w.unhandled
        );
    }

    /// Gives the bot time for something that should not happen.
    pub async fn settle(&self) {
        tokio::time::sleep(Duration::from_millis(400)).await;
    }

    pub fn sent_to(&self, id: i64) -> Vec<String> {
        let w = self.world.lock().unwrap();
        w.sent.iter().filter(|(p, _)| *p == id).map(|(_, t)| t.clone()).collect()
    }
}
