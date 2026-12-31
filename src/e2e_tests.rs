//! The whole bot against the fake server in `testserver.rs`.

use std::io::Cursor;

use crate::app::MARK;
use crate::testserver::{ME, Server, document, message, replying, sticker_attribute};

const BUDI: i64 = 200;
const SARI: i64 = 300;
const BOT: i64 = 400;

async fn start() -> Server {
    let s = Server::start().await;
    s.add_user(BUDI, "Budi", false, false);
    s.add_user(SARI, "Sari", true, false);
    s.add_user(BOT, "Robot", false, true);
    s
}

/// Sends a command in Saved Messages and waits for its result.
async fn command(s: &Server, id: i32, text: &str) -> String {
    let before = s.world.lock().unwrap().edits.len();
    s.full(message(id, ME, false, text));
    s.until(text, |w| w.edits.len() > before).await;
    s.world.lock().unwrap().edits[before].clone()
}

#[tokio::test]
async fn afk_answers_private_messages() {
    let s = start().await;
    assert!(command(&s, 1, ".afk 2h tidur").await.contains("AFK aktif"));

    s.short(2, BUDI, false, "halo");
    s.until("reply to Budi", |w| !w.sent.is_empty()).await;
    let t = s.sent_to(BUDI)[0].clone();
    assert!(t.starts_with(MARK) && t.contains("tidur") && t.contains("Kira-kira balik"), "{t}");

    // The same person again: within the pause. A bot: never.
    s.short(3, BUDI, false, "oi");
    s.short(4, BOT, false, "promo");
    s.short(5, SARI, false, "makan yuk");
    s.until("reply to Sari", |w| w.sent.len() == 2).await;
    s.settle().await;
    assert_eq!((s.sent_to(BUDI).len(), s.sent_to(SARI).len(), s.sent_to(BOT).len()), (1, 1, 0));

    // Notes to self do not end it, a real message does.
    s.full(message(6, ME, false, "catatan"));
    s.settle().await;
    assert!(s.sent_to(ME).is_empty());
    s.short(7, SARI, true, "ayo");
    s.until("summary", |w| w.sent.iter().any(|(p, _)| *p == ME)).await;
    let sum = s.sent_to(ME)[0].clone();
    assert!(sum.contains("Budi (2 pesan)") && sum.contains("Sari (1 pesan)"), "{sum}");
    s.short(8, BUDI, false, "halo?");
    s.settle().await;
    assert_eq!(s.sent_to(BUDI).len(), 1);
}

#[tokio::test]
async fn afk_can_be_limited_to_groups_and_expires() {
    let s = start().await;
    command(&s, 1, ".afkset pm off").await;
    command(&s, 2, ".afk 1s sebentar").await;
    s.short(3, BUDI, false, "halo");
    s.settle().await;
    assert!(s.sent_to(BUDI).is_empty());
    tokio::time::sleep(std::time::Duration::from_millis(1700)).await;
    s.short(4, BUDI, false, "halo");
    s.until("summary after the time is up", |w| !w.sent.is_empty()).await;
    assert!(s.sent_to(ME)[0].contains("Budi (1 pesan)"));
}

#[tokio::test]
async fn pmpermit_warns_then_blocks_strangers() {
    let s = start().await;
    command(&s, 1, ".pmpermit on").await;
    command(&s, 2, ".pmpermit limit 2").await;

    s.short(10, BUDI, false, "halo");
    s.until("first notice", |w| w.sent.len() == 1).await;
    let t = s.sent_to(BUDI)[0].clone();
    assert!(t.contains("Halo Budi") && t.contains("1 dari 2"), "{t}");

    s.short(11, BUDI, false, "woi");
    s.until("second notice", |w| w.sent.len() == 2).await;
    assert!(s.sent_to(BUDI)[1].contains("2 dari 2"));
    assert_eq!(s.world.lock().unwrap().deleted, [9001], "the old notice goes away");

    // Two at once: one block, one goodbye.
    s.short(12, BUDI, false, "a");
    s.short(13, BUDI, false, "b");
    s.until("block", |w| w.blocked == [BUDI]).await;
    s.until("log", |w| w.sent.iter().any(|(p, _)| *p == ME)).await;
    s.settle().await;
    assert_eq!(s.world.lock().unwrap().blocked, [BUDI]);
    assert_eq!(s.sent_to(BUDI).len(), 3);
    assert!(s.sent_to(ME)[0].contains("unblock 200"));
}

#[tokio::test]
async fn pmpermit_lets_the_right_people_through() {
    let s = start().await;
    command(&s, 1, ".pmpermit on").await;

    s.short(10, SARI, false, "kontak");
    s.short(11, BOT, false, "bot");
    s.settle().await;
    assert!(s.world.lock().unwrap().sent.is_empty());

    // An answer from the owner approves, and clears the notice.
    s.short(12, BUDI, false, "halo");
    s.until("notice", |w| w.sent.len() == 1).await;
    s.short(13, BUDI, true, "ya, kenapa?");
    s.until("notice removed", |w| w.deleted == [9001]).await;
    s.short(14, BUDI, false, "makasih");
    s.settle().await;
    assert_eq!(s.sent_to(BUDI).len(), 1);

    // An explicit refusal beats the contact list.
    s.short(15, SARI, true, ".da");
    s.until("refusal", |w| w.edits.iter().any(|e| e.contains("Sari sekarang disaring"))).await;
    s.short(16, SARI, false, "loh");
    s.until("notice to Sari", |w| w.sent.iter().any(|(p, _)| *p == SARI)).await;
    s.short(17, SARI, true, ".pmpermit");
    s.until("status", |w| w.edits.iter().any(|e| e.contains("Sari: disaring, 1 pesan"))).await;
}

#[tokio::test]
async fn pmpermit_respects_earlier_chats_but_not_its_own_notices() {
    let s = start().await;
    command(&s, 1, ".pmpermit on").await;
    s.world.lock().unwrap().history =
        vec![message(5, BUDI, true, &format!("{MARK}otomatis")), message(6, BUDI, true, ".ping")];
    s.short(10, BUDI, false, "halo");
    s.until("notice", |w| w.sent.len() == 1).await;

    s.add_user(500, "Lama", false, false);
    s.world.lock().unwrap().history = vec![message(7, 500, true, "sampai besok")];
    s.short(11, 500, false, "hai lagi");
    s.settle().await;
    assert!(s.sent_to(500).is_empty());
}

#[tokio::test]
async fn pmpermit_and_afk_work_together() {
    let s = start().await;
    command(&s, 1, ".pmpermit on").await;
    command(&s, 2, ".setpm Hai {name}, {count}/{limit}").await;
    command(&s, 3, ".afk rapat").await;
    s.short(10, BUDI, false, "halo");
    s.short(11, SARI, false, "halo");
    s.until("both", |w| w.sent.len() == 2).await;
    let (b, r) = (s.sent_to(BUDI)[0].clone(), s.sent_to(SARI)[0].clone());
    assert!(b.contains("Hai Budi, 1/5") && b.contains("rapat"), "{b}");
    assert!(r.contains("rapat") && !r.contains("Hai"), "{r}");
}

fn sticker(id: i32, emoji: &str) -> grammers_client::tl::types::Message {
    let mut m = message(id, ME, false, "");
    m.media = Some(document(1, "image/webp", 10, vec![sticker_attribute(emoji)]));
    m
}

async fn kang(s: &Server, id: i32, text: &str, target: i32) -> String {
    let before = s.world.lock().unwrap().edits.len();
    s.full(replying(message(id, ME, false, text), target));
    s.until("kang result", |w| w.edits.len() >= before + 2).await;
    s.world.lock().unwrap().edits[before + 1].clone()
}

#[tokio::test]
async fn kang_creates_fills_and_rolls_over_packs() {
    let s = start().await;
    s.world.lock().unwrap().pack_limit = 2;
    s.full(sticker(20, "😎"));
    assert!(kang(&s, 21, ".kang", 20).await.contains("Pack baru dibuat"));
    assert!(kang(&s, 22, ".kang 😂", 20).await.contains("Masuk ke pack"));
    assert!(kang(&s, 23, ".kang", 20).await.contains("Pack baru dibuat"));
    let w = s.world.lock().unwrap();
    assert_eq!(w.packs["ferro_100_1"], ("Pack Pew".into(), vec!["😎".into(), "😂".into()]));
    assert_eq!(w.packs["ferro_100_2"], ("Pack Pew #2".into(), vec!["😎".into()]));
    assert!(w.uploaded.is_empty(), "existing stickers are reused, not uploaded");
}

fn picture() -> Vec<u8> {
    let mut out = Cursor::new(vec![]);
    image::RgbaImage::from_fn(900, 300, |x, y| image::Rgba([x as u8, y as u8, 9, 255]))
        .write_to(&mut out, image::ImageFormat::Png)
        .unwrap();
    out.into_inner()
}

#[tokio::test]
async fn kang_converts_pictures() {
    let s = start().await;
    let file = picture();
    let mut m = message(20, ME, false, "");
    m.media = Some(document(1, "image/png", file.len(), vec![]));
    s.world.lock().unwrap().file = file;
    s.full(m);
    assert!(kang(&s, 21, ".kang 🔥", 20).await.contains("Pack baru dibuat"));
    let w = s.world.lock().unwrap();
    assert_eq!(w.uploaded_mime, "image/webp");
    let img = image::load_from_memory(&w.uploaded).unwrap();
    assert_eq!((img.width(), img.height()), (512, 171));
    assert_eq!(w.packs["ferro_100_1"].1, ["🔥"]);
}

#[tokio::test]
async fn kang_copies_a_sticker_that_cannot_be_reused() {
    let s = start().await;
    {
        let mut w = s.world.lock().unwrap();
        w.only_own_files = true;
        w.file = picture();
    }
    s.full(sticker(20, "😎"));
    assert!(kang(&s, 21, ".kang", 20).await.contains("Pack baru dibuat"));
    assert_eq!(s.world.lock().unwrap().uploaded_mime, "image/webp");
}

#[tokio::test]
async fn kang_refuses_other_files() {
    let s = start().await;
    let mut m = message(20, ME, false, "");
    m.media = Some(document(1, "application/pdf", 10, vec![]));
    s.full(m);
    assert!(kang(&s, 21, ".kang", 20).await.starts_with("❌"));
    assert!(s.world.lock().unwrap().packs.is_empty());
}
