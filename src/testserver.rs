//! A tiny Telegram server for tests: real MTProto encryption over a local socket, with just the
//! API methods the bot uses. The session starts with a shared key, which skips the key exchange.

use std::collections::HashMap;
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
use crate::plugin::Registry;
use crate::script::Scripts;
use crate::session::FileSession;
use crate::store::Store;

pub const ME: i64 = 100;
const KEY: [u8; 256] = [9; 256];

type Reply = Result<Vec<u8>, &'static str>;

#[derive(Default)]
pub struct World {
    pub users: HashMap<i64, tl::enums::User>,
    pub messages: HashMap<i32, tl::types::Message>,
    /// What `messages.search` finds: earlier messages of the owner.
    pub history: Vec<tl::types::Message>,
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
    pub unhandled: Vec<u32>,
    pts: i32,
    last_id: i32,
}

pub struct Server {
    pub world: Arc<Mutex<World>>,
    _app: Arc<App>,
    push: mpsc::UnboundedSender<Vec<u8>>,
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
    (0b11 | on(id == ME, 10) | on(contact, 11) | on(bot, 14)).serialize(&mut b);
    0u32.serialize(&mut b);
    id.serialize(&mut b);
    (id * 7).serialize(&mut b);
    name.to_string().serialize(&mut b);
    if bot {
        1i32.serialize(&mut b);
    }
    tl::enums::User::from_bytes(&buf).unwrap()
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

impl World {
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
            _ => panic!("unexpected peer {p:?}"),
        }
    }

    fn sent(&mut self, peer: &tl::enums::InputPeer, text: String) -> Reply {
        self.sent.push((Self::peer(peer), text));
        self.last_id += 1;
        let pts = self.next_pts();
        Ok(tl::enums::Updates::UpdateShortSentMessage(tl::types::UpdateShortSentMessage {
            out: true,
            id: self.last_id,
            pts,
            pts_count: 1,
            date: 1,
            media: None,
            entities: None,
            ttl_period: None,
        })
        .to_bytes())
    }

    fn listing(&self, messages: Vec<tl::types::Message>) -> Reply {
        Ok(bytes(&tl::enums::messages::Messages::Messages(tl::types::messages::Messages {
            messages: messages.into_iter().map(tl::enums::Message::Message).collect(),
            topics: vec![],
            chats: vec![],
            users: self.users.values().cloned().collect(),
        })))
    }

    fn check_item(&self, item: &tl::enums::InputStickerSetItem) -> Result<String, &'static str> {
        let tl::enums::InputStickerSetItem::Item(i) = item;
        let tl::enums::InputDocument::Document(d) = &i.document else { return Err("STICKERS_EMPTY") };
        if self.only_own_files && d.id != OWN_FILE {
            return Err("STICKER_FILE_INVALID");
        }
        Ok(i.emoji.clone())
    }

    fn answer(&mut self, body: &[u8]) -> Reply {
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
                    pts: self.pts,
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
            f::messages::GetMessages::CONSTRUCTOR_ID => {
                let r = call!(f::messages::GetMessages);
                let found = r
                    .id
                    .iter()
                    .filter_map(|x| match x {
                        tl::enums::InputMessage::Id(x) => self.messages.get(&x.id).cloned(),
                        tl::enums::InputMessage::ReplyTo(x) => {
                            match self.messages.get(&x.id)?.reply_to.as_ref()? {
                                tl::enums::MessageReplyHeader::Header(h) => {
                                    self.messages.get(&h.reply_to_msg_id?).cloned()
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
            f::users::GetUsers::CONSTRUCTOR_ID => {
                let r = call!(f::users::GetUsers);
                let l: Vec<_> = r
                    .id
                    .iter()
                    .map(|u| match u {
                        tl::enums::InputUser::User(u) => self.users[&u.user_id].clone(),
                        _ => self.users[&ME].clone(),
                    })
                    .collect();
                Ok(bytes(&l))
            }
            f::messages::SendMessage::CONSTRUCTOR_ID => {
                let r = call!(f::messages::SendMessage);
                self.sent(&r.peer, r.message)
            }
            f::messages::SendMedia::CONSTRUCTOR_ID => {
                let r = call!(f::messages::SendMedia);
                self.sent(&r.peer, format!("[media]{}", r.message))
            }
            f::messages::EditMessage::CONSTRUCTOR_ID => {
                let r = call!(f::messages::EditMessage);
                self.edits.push(r.message.unwrap_or_default());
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
                let emoji = self.check_item(&r.stickers[0])?;
                self.packs.insert(r.short_name, (r.title, vec![emoji]));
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
) {
    let (mut rx, mut tx) = sock.split();
    let (mut session, mut seq, mut count) = ([0u8; 8], 0i32, 0i64);
    let mut inbox = vec![];
    let mut chunk = [0u8; 65536];
    loop {
        let mut outgoing = vec![];
        tokio::select! {
            n = rx.read(&mut chunk) => match n {
                Ok(n @ 1..) => inbox.extend_from_slice(&chunk[..n]),
                _ => return,
            },
            Some(p) = pushes.recv() => outgoing.push(p),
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
                match world.lock().unwrap().answer(&body) {
                    Ok(b) => r.extend(b),
                    Err(name) => {
                        r.extend(0x2144ca19u32.to_le_bytes());
                        r.extend(400i32.to_le_bytes());
                        r.extend(name.to_string().to_bytes());
                    }
                }
                outgoing.push(r);
            }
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

impl Server {
    /// Starts the server and a complete bot that is connected to it.
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let world = Arc::new(Mutex::new(World {
            pts: 1,
            last_id: 9000,
            pack_limit: 120,
            users: [(ME, user(ME, "Pew", false, false))].into(),
            ..World::default()
        }));
        let (push, pushes) = mpsc::unbounded_channel();
        let w = world.clone();
        tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            serve(sock, w, pushes).await;
        });

        let dir = tempfile::tempdir().unwrap();
        let mut config: Config = toml::from_str("api_id = 1\napi_hash = 'x'").unwrap();
        config.data_dir = dir.path().into();
        let session = Arc::new(FileSession::open(config.session_file()).unwrap());
        let mut dc = session.dc_option(2).unwrap().unwrap();
        dc.auth_key = Some(KEY);
        dc.ipv4 = SocketAddrV4::new([127, 0, 0, 1].into(), port);
        session.set_dc_option(&dc).await.unwrap();
        session.set_home_dc_id(2).await.unwrap();
        let me = PeerInfo::User {
            id: ME,
            auth: Some(PeerAuth::from_hash(ME * 7)),
            bot: Some(false),
            is_self: Some(true),
        };
        session.cache_peer(me).await.unwrap();

        let SenderPool { runner, updates, handle } = SenderPool::new(session.clone(), 1);
        tokio::spawn(runner.run());
        let client = Client::new(handle);
        assert!(client.is_authorized().await.unwrap());
        let store = Arc::new(Store::open(config.store_file()).unwrap());
        let app = Arc::new(App {
            client: client.clone(),
            session,
            scripts: Scripts::new(config.scripts_dir(), store.clone()),
            store,
            config,
            me: Me { id: PeerId::user(ME).unwrap(), name: "Pew".into() },
            started: Instant::now(),
            registry: Registry::new(crate::plugins::all()),
            control: mpsc::channel(1).0,
            users: Default::default(),
        });
        let mut stream = client
            .stream_updates(updates, UpdatesConfiguration { catch_up: false })
            .await
            .unwrap();
        let a = app.clone();
        tokio::spawn(async move {
            while let Ok(u) = stream.next().await {
                if let grammers_client::update::Update::NewMessage(m) = u {
                    tokio::spawn(crate::dispatch::handle(a.clone(), m.into_inner()));
                }
            }
        });
        // Lets the stream ask for its starting point before the first message arrives.
        tokio::time::sleep(Duration::from_millis(100)).await;
        Self { world, _app: app, push, _dir: dir }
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
    pub fn full(&self, m: tl::types::Message) {
        let mut w = self.world.lock().unwrap();
        w.messages.insert(m.id, m.clone());
        let pts = w.next_pts();
        let u = tl::types::Updates {
            updates: vec![
                tl::types::UpdateNewMessage { message: m.into(), pts, pts_count: 1 }.into(),
            ],
            users: w.users.values().cloned().collect(),
            chats: vec![],
            date: 1,
            seq: 0,
        };
        self.push.send(tl::enums::Updates::Updates(u).to_bytes()).unwrap();
    }

    /// Waits until the condition holds; fails with the server's state after 5 seconds.
    pub async fn until(&self, what: &str, f: impl Fn(&World) -> bool) {
        for _ in 0..250 {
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
