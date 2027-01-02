//! The whole bot against the fake server in `testserver.rs`.

use std::io::Cursor;

use grammers_client::tl;

use crate::app::MARK;
use crate::testserver::{
    GROUP, LOG, ME, Server, document, in_group, in_topic, message, replying, rich,
    sticker_attribute,
};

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
    assert!(t.starts_with(MARK) && t.contains("tidur") && t.contains("Kira-kira kembali"), "{t}");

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
    assert!(s.sent_to(LOG).is_empty());
    s.short(7, SARI, true, "ayo");
    s.until("summary", |w| w.sent.iter().any(|(p, _)| *p == LOG)).await;
    let sum = s.sent_to(LOG)[0].clone();
    assert!(sum.contains("Budi (2 pesan)") && sum.contains("Sari (1 pesan)"), "{sum}");
    s.short(8, BUDI, false, "halo?");
    s.settle().await;
    assert_eq!(s.sent_to(BUDI).len(), 1);
}

#[tokio::test]
async fn afk_can_be_limited_to_groups_and_expires() {
    let s = start().await;
    command(&s, 1, ".afkset pm off").await;
    command(&s, 2, ".afk 3s sebentar").await;
    s.short(3, BUDI, false, "halo");
    s.settle().await;
    assert!(s.sent_to(BUDI).is_empty());
    tokio::time::sleep(std::time::Duration::from_millis(3200)).await;
    s.short(4, BUDI, false, "halo");
    s.until("summary after the time is up", |w| !w.sent.is_empty()).await;
    assert!(s.sent_to(LOG)[0].contains("Budi (1 pesan)"));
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
    s.until("log", |w| w.sent.iter().any(|(p, _)| *p == LOG)).await;
    s.settle().await;
    assert_eq!(s.world.lock().unwrap().blocked, [BUDI]);
    assert_eq!(s.sent_to(BUDI).len(), 3);
    assert!(s.sent_to(LOG)[0].contains("unblock 200"));
}

#[tokio::test]
async fn the_invisible_mark_is_no_way_around_pmpermit() {
    let s = start().await;
    command(&s, 1, ".pmpermit on").await;
    s.short(10, BUDI, false, &format!("{MARK}halo"));
    s.until("notice", |w| w.sent.len() == 1).await;
    assert!(s.sent_to(BUDI)[0].contains("Halo Budi"));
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
    s.until("kang result", |w| w.edits[before..].last().is_some_and(|e| !e.ends_with('…'))).await;
    s.world.lock().unwrap().edits.last().unwrap().clone()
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
    assert!(kang(&s, 21, ".kang", 20).await.contains("❌"));
    assert!(s.world.lock().unwrap().packs.is_empty());
}

fn now() -> i32 {
    std::time::UNIX_EPOCH.elapsed().unwrap().as_secs() as i32
}

fn edits(s: &Server) -> usize {
    s.world.lock().unwrap().edits.len()
}

#[tokio::test]
async fn a_mistyped_command_runs_after_editing_it() {
    let s = start().await;
    let msg = |id, chat, out, text: &str| {
        let mut m = message(id, chat, out, text);
        m.date = now();
        m
    };
    s.full(msg(1, BUDI, true, ".pnig"));
    s.settle().await;
    assert_eq!(edits(&s), 0);
    s.edit(msg(1, BUDI, true, ".ping"));
    s.until("ping", |w| w.edits.iter().any(|e| e.contains("Pong"))).await;

    // The same text again is a link preview or a reaction, not a new wish.
    let n = edits(&s);
    s.edit(msg(1, BUDI, true, ".ping"));
    // Somebody else's message, and an old one of ours.
    s.edit(msg(2, BUDI, false, ".ping"));
    s.edit(message(3, BUDI, true, ".ping"));
    s.settle().await;
    assert_eq!(edits(&s), n);
}

#[tokio::test]
async fn results_are_marked_so_that_they_never_run() {
    let s = start().await;
    let t = command(&s, 1, ".eval \".shutdown\"").await;
    assert!(t.starts_with(MARK), "{t}");
}

#[tokio::test]
async fn aliases_and_suggestions() {
    let s = start().await;
    assert!(command(&s, 1, ".alias h help").await.contains(".h → .help"));
    assert!(command(&s, 2, ".h ban").await.contains(".ban"));
    assert!(command(&s, 3, ".alias ping help").await.contains("❌"));
    assert!(command(&s, 4, ".help pnig").await.contains("Maksudmu .ping?"));
    assert!(command(&s, 5, ".help notes").await.contains("save"));
    let t = command(&s, 16, ".help media").await;
    assert!(t.contains("pdf: pdf") && !t.contains("admin: "), "{t}");
    command(&s, 6, ".unalias h").await;
    s.full(message(7, ME, false, ".h ban"));
    s.settle().await;
    assert_eq!(edits(&s), 7);
}

#[tokio::test]
async fn running_commands_can_be_cancelled() {
    let s = start().await;
    s.full(message(1, ME, false, ".sh echo mulai; sleep 30"));
    s.until("start", |w| !w.edits.is_empty()).await;
    s.until_slow("live output", |w| w.edits.iter().any(|e| e.contains("mulai\n⏳"))).await;
    s.full(message(2, ME, false, ".tasks"));
    s.until("list", |w| w.edits.iter().any(|e| e.contains("sh echo mulai"))).await;
    s.full(replying(message(3, ME, false, ".cancel"), 1));
    s.until("cancelled", |w| w.edits.iter().any(|e| e.contains("❌ Dibatalkan"))).await;
    // `.cancel` itself is on the list until it has answered.
    s.until("nothing left", |_| s.app.tasks.list().is_empty()).await;
}

#[tokio::test]
async fn backup_and_restore() {
    let s = start().await;
    command(&s, 1, ".save hai Halo").await;
    command(&s, 2, ".backup").await;
    let file = s.world.lock().unwrap().uploaded.clone();
    assert!(String::from_utf8_lossy(&file).contains("Halo"));
    command(&s, 3, ".clear hai").await;

    s.world.lock().unwrap().file = file.clone();
    let doc = || Some(document(1, "application/json", file.len(), vec![]));
    // Someone else's file could make them a sudo user.
    let mut m = message(4, BUDI, false, "");
    m.media = doc();
    s.full(m);
    s.full(replying(message(5, BUDI, true, ".restore"), 4));
    s.until("refusal", |w| w.edits.last().is_some_and(|e| e.contains("kiriman kamu sendiri")))
        .await;
    assert!(!s.app.store.has("notes", "hai"));

    let mut m = message(6, ME, false, "");
    m.media = doc();
    s.full(m);
    s.full(replying(message(7, ME, false, ".restore"), 6));
    s.until("restored", |w| w.edits.last().is_some_and(|e| e.contains("dipulihkan"))).await;
    assert!(s.app.store.has("notes", "hai"));
}

#[tokio::test]
async fn group_moderation() {
    let s = start().await;
    let last = |t: &'static str| {
        move |w: &crate::testserver::World| {
            w.edits.last().is_some_and(|e| e.contains(t))
                || w.sent.last().is_some_and(|(_, e)| e.contains(t))
        }
    };
    s.full(in_group(1, BUDI, "spam"));
    s.full(in_group(2, ME, ".warnset limit 2"));
    s.until("limit", last("Batas: 2")).await;
    s.full(replying(in_group(3, ME, ".warn iklan"), 1));
    s.until("first", last("(1/2)")).await;
    assert!(s.world.lock().unwrap().banned.is_empty());

    // A sudo user can warn, but not change the rules.
    s.app.store.set("sudo", &SARI.to_string(), &"Sari").unwrap();
    s.full(in_group(4, SARI, ".warnset limit 1"));
    s.settle().await;
    assert!(s.sent_to(GROUP).is_empty());
    s.full(replying(in_group(5, SARI, ".warn lagi"), 1));
    s.until("second", last("Batas tercapai, di-mute")).await;
    {
        let w = s.world.lock().unwrap();
        assert_eq!(w.banned.len(), 1);
        assert!(
            w.banned[0].0 == BUDI && w.banned[0].1.send_messages && !w.banned[0].1.view_messages
        );
    }

    s.full(replying(in_group(6, ME, ".dban 1d spam"), 1));
    s.until("dban", |w| w.deleted == [1]).await;
    s.until("ban", |w| w.banned.last().is_some_and(|b| b.1.view_messages && b.1.until_date > 0))
        .await;

    s.full(in_group(7, ME, ".lock sticker"));
    s.until("lock", last("🔒 stiker")).await;
    let r = s.world.lock().unwrap().default_rights.clone().unwrap();
    assert!(r.send_stickers && !r.send_messages);
}

#[tokio::test]
async fn filters_delete_and_fill_in_names() {
    let s = start().await;
    s.full(in_group(1, ME, ".filter judi, slot | {hapus}"));
    s.until("filter", |w| w.edits.len() == 1).await;
    s.full(in_group(2, ME, ".filter =halo | Hai {name} di {chat}"));
    s.until("filter", |w| w.edits.len() == 2).await;

    s.full(in_group(3, BUDI, "main SLOT yuk"));
    s.full(in_group(4, BUDI, "judi"));
    s.until("both deleted", |w| w.deleted.len() == 2).await;
    s.full(in_group(5, BUDI, "halo semua"));
    s.full(in_group(6, BUDI, "Halo"));
    s.until("answer", |w| !w.sent.is_empty()).await;
    s.settle().await;
    assert_eq!(s.sent_to(GROUP), [format!("{MARK}Hai Budi di Grup Uji")]);
}

#[tokio::test]
async fn downloads_by_link_respect_protected_content() {
    let s = start().await;
    s.world.lock().unwrap().file = b"isi file".to_vec();
    let mut m = in_group(10, BUDI, "");
    m.media = Some(document(1, "text/plain", 8, vec![]));
    s.full(m.clone());
    m.id = 11;
    m.noforwards = true;
    s.full(m);
    s.full(message(1, ME, false, ".dl https://t.me/c/7000/10 a.txt"));
    s.until("download", |w| w.edits.last().is_some_and(|e| e.contains("✅"))).await;
    let dir = s.app.config.downloads_dir();
    assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"isi file");

    s.full(message(2, ME, false, ".dl https://t.me/c/7000/11"));
    s.until("refusal", |w| w.edits.last().is_some_and(|e| e.contains("melarang"))).await;
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);

    let n = edits(&s);
    s.full(message(3, ME, false, &format!(".ul {}", dir.join("a.txt").display())));
    s.until("upload", |w| w.uploaded == b"isi file" && !w.sent.is_empty()).await;
    assert!(edits(&s) > n);
}

#[tokio::test]
async fn media_in_notes_filters_and_afk() {
    let s = start().await;
    let mut m = message(1, BUDI, false, "");
    m.media = Some(document(77, "image/png", 5, vec![]));
    s.full(m);
    s.full(replying(message(2, BUDI, true, ".save foto"), 1));
    s.until("saved", |w| w.edits.len() == 1).await;
    s.short(3, BUDI, true, "#foto");
    s.until("note", |w| w.sent.iter().any(|(p, t)| *p == BUDI && t.starts_with("[media]"))).await;

    s.full(replying(message(4, BUDI, true, ".filter oke"), 1));
    s.until("filter", |w| w.edits.len() == 2).await;
    s.full(replying(message(5, BUDI, true, ".afk makan"), 1));
    s.until("afk", |w| w.edits.len() == 3).await;
    // Both the filter and AFK answer; neither answer counts as the owner being back.
    s.short(6, BUDI, false, "oke");
    s.until("answers", |w| w.sent.iter().filter(|(p, _)| *p == BUDI).count() == 3).await;
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    assert!(s.app.store.has("afk", "state"));
    assert!(s.sent_to(BUDI).iter().all(|t| t.starts_with("[media]")));
}

#[tokio::test]
async fn whois_without_arguments_shows_the_owner() {
    let s = start().await;
    let t = command(&s, 1, ".whois").await;
    assert!(t.contains("Pew") && t.contains("ID: 100"), "{t}");
}

#[tokio::test]
async fn log_channel_is_created_once_and_replaced_when_deleted() {
    let s = start().await;
    command(&s, 1, ".afk").await;
    assert_eq!(s.world.lock().unwrap().channels_made, 0);
    // Two at the same moment.
    let (a, b) = tokio::join!(s.app.log("a"), s.app.log("b"));
    a.unwrap();
    b.unwrap();
    assert_eq!(s.world.lock().unwrap().channels_made, 1);
    // The bot's own posts there do not end AFK.
    s.settle().await;
    assert!(s.app.store.has("afk", "state"));

    s.world.lock().unwrap().log_gone = true;
    s.app.log("c").await.unwrap();
    assert_eq!(s.world.lock().unwrap().channels_made, 2);
    assert_eq!(s.sent_to(LOG).len(), 3);
    assert!(s.sent_to(ME).is_empty());

    s.full(message(2, BUDI, true, ".logchat sini"));
    s.until("refusal", |w| w.edits.last().is_some_and(|e| e.contains("data pribadimu"))).await;
    assert!(command(&s, 3, ".logchat saved").await.contains("Saved Messages"));
    s.app.log("d").await.unwrap();
    assert_eq!(s.sent_to(ME).len(), 1);
}

#[tokio::test]
async fn menus_work_with_the_helper_bot() {
    let s = start().await.with_helper().await;
    s.full(message(1, BUDI, true, ".help"));
    s.until("menu", |w| !w.shown.is_empty() && w.deleted == [1]).await;
    {
        let w = s.world.lock().unwrap();
        let (to, text, keys) = &w.shown[0];
        assert!(*to == BUDI && text.starts_with(MARK) && text.contains("Ferrobot"));
        assert!(keys[0].len() == 2 && keys[0][0] == ("• Grup •".into(), "help:@grup".into()));
        assert!(w.edits.is_empty());
    }
    s.press(ME, "help:@grup");
    s.until("group page", |w| w.changed.len() == 1).await;
    {
        let keys = s.world.lock().unwrap().changed.remove(0).1;
        assert_eq!(keys[0][0], ("✘ admin ✘".into(), "help:admin".into()));
        assert_eq!(keys.last().unwrap()[0], ("« Kembali".into(), "help:".into()));
    }
    s.press(ME, "help:admin");
    s.until("plugin page", |w| w.changed.len() == 1).await;
    assert_eq!(s.world.lock().unwrap().changed[0].1.last().unwrap()[0].1, "help:@grup");
    s.press(ME, "help:admin/1");
    s.until("next page", |w| w.changed.len() == 2).await;
    {
        let w = s.world.lock().unwrap();
        assert!(
            w.changed[0].0.contains(".ban") && w.changed[0].1[0].len() == 3,
            "{:?}",
            w.changed[0]
        );
        assert_ne!(w.changed[0].0, w.changed[1].0);
    }

    // Other people can see the buttons but not use them, nor ask the bot for views.
    s.press(BUDI, "pm:on");
    s.until("refusal", |w| w.toasts.iter().any(|t| t.contains("pemilik"))).await;
    assert!(!s.app.store.has("pmpermit", "on"));
    s.press(ME, "nggak:ada");
    s.until("unknown", |w| w.toasts.len() == 2).await;
    s.press(ME, "x:");
    s.until("closed", |w| {
        w.changed.last().is_some_and(|c| c.0.contains("Ditutup") && c.1.is_empty())
    })
    .await;
}

#[tokio::test]
async fn panels_change_settings() {
    let s = start().await.with_helper().await;
    s.full(message(1, ME, false, ".pmpermit"));
    s.until("panel", |w| w.shown.len() == 1).await;
    s.press(ME, "pm:on");
    s.until("on", |w| w.changed.len() == 1).await;
    s.press(ME, "pm:limit 1");
    s.until("limit", |w| w.changed.len() == 2).await;
    let t = s.world.lock().unwrap().changed[1].0.clone();
    assert!(t.contains("✅ PM permit aktif") && t.contains("Batas pesan: 6"), "{t}");
    s.press(ME, "afk:jeda 60");
    s.until("afk panel", |w| w.changed.last().is_some_and(|c| c.0.contains("Jeda per orang: 1m")))
        .await;
}

#[tokio::test]
async fn notes_with_buttons() {
    let text = ".save info Baca dulu\n[[Situs | https://a.b]] [[Grup | https://t.me/x]]";
    // With the helper bot: real buttons.
    let s = start().await.with_helper().await;
    command(&s, 1, text).await;
    s.short(2, BUDI, true, "#info");
    s.until("buttons", |w| w.shown.len() == 1).await;
    {
        let w = s.world.lock().unwrap();
        assert_eq!(w.shown[0].1, format!("{MARK}Baca dulu"));
        assert_eq!(w.shown[0].2[0][1], ("Grup".into(), "https://t.me/x".into()));
    }
    // Without it: links.
    let s = start().await;
    command(&s, 1, text).await;
    s.short(2, BUDI, true, "#info");
    s.until("links", |w| !w.sent.is_empty()).await;
    assert_eq!(s.sent_to(BUDI)[0], format!("{MARK}Baca dulu\n\n🔗 Situs  🔗 Grup"));
}

#[tokio::test]
async fn strangers_get_nothing_from_the_helper_bot() {
    let s = start().await.with_helper().await;
    s.inline_query(BUDI, "0123456789abcdef");
    s.settle().await;
    assert!(s.world.lock().unwrap().shown.is_empty());
}

use grammers_client::tl::enums::MessageAction;
use grammers_client::tl::types::{MessageActionChatAddUser, MessageActionChatDeleteUser};

/// Sends a command in the group and waits for its result.
async fn in_group_command(s: &Server, id: i32, text: &str) -> String {
    let before = edits(s);
    s.full(in_group(id, ME, text));
    s.until(text, |w| w.edits.len() > before).await;
    s.world.lock().unwrap().edits[before].clone()
}

/// Topic 100 starts between messages of "General", and all of them share one ID sequence.
#[tokio::test]
async fn purge_stays_in_its_topic() {
    let s = start().await;
    {
        let mut w = s.world.lock().unwrap();
        let created = grammers_client::tl::types::MessageActionTopicCreate {
            title_missing: false,
            title: "Jual beli".into(),
            icon_color: 0,
            icon_emoji_id: None,
        };
        w.events.insert(100, created.into());
        for id in [90, 95, 103, 106] {
            w.messages.insert(id, in_group(id, BUDI, "umum"));
        }
        for id in [101, 102, 104, 105] {
            w.messages.insert(id, in_topic(in_group(id, BUDI, "topik"), 100, None));
        }
        w.messages.insert(107, in_topic(in_group(107, SARI, "topik lain"), 80, None));
    }
    let run = async |m: grammers_client::tl::types::Message| {
        let before = edits(&s);
        s.world.lock().unwrap().deleted.clear();
        s.full(m);
        s.until("purge", |w| w.edits.len() > before).await;
        let w = s.world.lock().unwrap();
        let mut gone = w.deleted.clone();
        gone.sort();
        (w.edits[before].clone(), gone)
    };
    let purge = |id| in_group(id, ME, ".purge");
    // Just written in a topic: that is no reply, although Telegram marks it like one.
    let (t, gone) = run(in_topic(purge(200), 100, None)).await;
    assert!(t.contains("Balas sebuah pesan") && gone.is_empty(), "{t}");
    let (_, gone) = run(in_topic(purge(201), 100, Some(102))).await;
    assert_eq!(gone, [102, 104, 105, 200]);
    // "General": neither messages of a topic nor its beginning.
    let (_, gone) = run(replying(purge(202), 90)).await;
    assert_eq!(gone, [90, 95, 103, 106]);
    // From one topic to a message of another.
    let (t, gone) = run(in_topic(purge(203), 100, Some(90))).await;
    assert!(t.contains("topik yang sama") && gone.is_empty(), "{t}");
}

fn many(s: &Server) {
    let mut w = s.world.lock().unwrap();
    for id in 1000..1150 {
        w.messages.insert(id, in_group(id, BUDI, "ramai"));
    }
}

#[tokio::test]
async fn big_purges_ask_first() {
    let s = start().await.with_helper().await;
    many(&s);
    s.full(replying(in_group(2000, ME, ".purge"), 1000));
    s.until("question", |w| !w.shown.is_empty() && w.deleted == [2000]).await;
    let (text, data) = {
        let w = s.world.lock().unwrap();
        let (_, text, keys) = &w.shown[0];
        (text.clone(), keys[0][0].1.clone())
    };
    assert!(text.contains("150 pesan"), "{text}");
    s.press(ME, &data);
    s.until("done", |w| w.changed.len() == 1).await;
    s.press(ME, &data);
    s.until("only once", |w| w.changed.len() == 2).await;
    let w = s.world.lock().unwrap();
    assert!(w.changed[0].0.contains("150 pesan dihapus"), "{:?}", w.changed[0]);
    assert!(w.changed[1].0.contains("kedaluwarsa"));
    let mut gone = w.deleted[1..].to_vec();
    gone.sort();
    assert_eq!(gone, (1000..1150).collect::<Vec<_>>());
}

#[tokio::test]
async fn big_purges_work_without_buttons() {
    let s = start().await;
    many(&s);
    s.full(replying(in_group(3000, ME, ".purge"), 1000));
    s.until("question", |w| w.edits.len() == 1).await;
    {
        let w = s.world.lock().unwrap();
        assert!(w.edits[0].contains(".purge yakin") && w.deleted.is_empty(), "{}", w.edits[0]);
    }
    s.full(replying(in_group(3001, ME, ".purge yakin"), 1000));
    s.until("done", |w| w.edits.len() == 2).await;
    // With the question, which is in between.
    assert!(s.world.lock().unwrap().edits[1].contains("151 pesan dihapus"));
}

#[tokio::test]
async fn small_results_go_away() {
    let s = start().await;
    s.full(message(1, ME, false, ".ping"));
    // It edits twice; the second must not pass for the answer to the next command.
    s.until("pong", |w| w.edits.last().is_some_and(|e| e.contains("Edit:"))).await;
    // The bot decides about a result only after showing it: still with `autodel` off here.
    s.settle().await;
    // Without the command: its own result would go as well, after 30 seconds or after 2,
    // depending on which the bot sees first.
    s.app.store.set("autodel", "on", &true).unwrap();
    s.app.store.set("autodel", "delay", &2).unwrap();
    s.full(message(3, ME, false, ".ping"));
    s.full(message(4, ME, false, ".whois"));
    s.full(message(5, ME, false, ".cuaca"));
    s.full(message(6, ME, false, ".cuaca"));
    s.until("errors", |w| w.edits.iter().filter(|e| e.contains(".cuaca bandung")).count() == 2)
        .await;
    // Corrected into an ordinary message before the time is up.
    s.world.lock().unwrap().messages.get_mut(&6).unwrap().message = "besok ya".into();
    s.until("removed", |w| w.deleted.contains(&3) && w.deleted.contains(&5)).await;
    tokio::time::sleep(std::time::Duration::from_millis(2500)).await;
    let mut gone = s.world.lock().unwrap().deleted.clone();
    gone.sort();
    assert_eq!(gone, [3, 5]);

    let t = command(&s, 2, ".autodel 30s").await;
    assert!(t.contains("aktif") && t.contains("30s") && t.contains("ping"), "{t}");
    assert!(command(&s, 7, ".autodel whois").await.contains("whois"));
    assert!(!command(&s, 8, ".autodel ping").await.contains("ping"));
    assert!(command(&s, 9, ".autodel off").await.contains("mati"));
}

#[tokio::test]
async fn panels_go_away_unless_used() {
    let s = start().await.with_helper().await;
    s.app.store.set("autodel", "on", &true).unwrap();
    s.app.store.set("autodel", "delay", &2).unwrap();
    s.full(message(1, BUDI, true, ".help"));
    s.until("menu", |w| !w.shown.is_empty() && w.deleted == [1]).await;
    let id = s.world.lock().unwrap().last_id;
    s.until("gone", |w| w.deleted.contains(&id)).await;
    s.full(message(2, BUDI, true, ".help"));
    s.until("used", |w| w.shown.len() == 2).await;
    let id = {
        let mut w = s.world.lock().unwrap();
        let id = w.last_id;
        w.messages.get_mut(&id).unwrap().message = "halaman lain".into();
        id
    };
    tokio::time::sleep(std::time::Duration::from_millis(2600)).await;
    assert!(!s.world.lock().unwrap().deleted.contains(&id));
}

#[tokio::test]
async fn known_spammers_stay_out() {
    let s = start().await;
    let json = |v: serde_json::Value| serde_json::to_vec(&v).unwrap();
    let (address, log) = http(vec![
        (
            "api.lols.bot/account?id=200&",
            200,
            json(serde_json::json!({"ok": true, "user_id": BUDI, "banned": true, "offenses": 4})),
        ),
        (
            "api.lols.bot/account?id=300&",
            200,
            json(serde_json::json!({"ok": true, "user_id": SARI, "banned": false})),
        ),
        // Any other: the service is down.
    ])
    .await;
    *s.app.web.reroute.lock().unwrap() = Some(address);
    let asked = |id: i64| {
        let want = format!("id={id}&");
        log.lock().unwrap().iter().filter(|r| r.contains(&want)).count()
    };
    let t = in_group_command(&s, 1, ".antispam on").await;
    assert!(t.contains("✅ Aktif di grup ini") && t.contains("Aksi: ban"), "{t}");
    assert!(t.contains("CAS: perlu cas_key"), "{t}");
    let now = now();
    {
        let mut w = s.world.lock().unwrap();
        w.joined = [(BUDI, now + 5), (SARI, now - 9999), (BOT, now + 5)].into();
    }

    // There already: neither looked up nor touched.
    s.full(in_group(10, SARI, "halo"));
    // Cannot be looked up: stays.
    s.full(in_group(11, BOT, "halo"));
    s.settle().await;
    assert_eq!((asked(SARI), asked(BOT)), (0, 1));
    assert!(s.world.lock().unwrap().banned.is_empty());

    // Silent join, then a message.
    s.full(in_group(12, BUDI, "promo"));
    s.until("banned", |w| w.banned.len() == 1 && w.deleted == [12]).await;
    s.until("note", |w| w.sent.iter().any(|(p, _)| *p == LOG)).await;
    {
        let w = s.world.lock().unwrap();
        assert!(w.banned[0].0 == BUDI && w.banned[0].1.view_messages);
    }
    let note = s.sent_to(LOG)[0].clone();
    assert!(note.contains("LoLs (4 laporan)") && note.contains(".antispam izinkan 200"), "{note}");

    // Comes back: the answer is still known. Added by an admin: that is their choice.
    let add = |by, id| {
        s.service(
            id,
            by,
            MessageAction::ChatAddUser(MessageActionChatAddUser { users: vec![BUDI] }),
        )
    };
    add(BUDI, 13);
    s.until("banned again", |w| w.banned.len() == 2).await;
    add(ME, 14);
    s.settle().await;
    assert_eq!((asked(BUDI), s.world.lock().unwrap().banned.len()), (1, 2));

    let t = in_group_command(&s, 20, ".antispam izinkan 200").await;
    s.until("lifted", |w| w.banned.len() == 3).await;
    assert!(!s.world.lock().unwrap().banned[2].1.view_messages, "{t}");
    add(BUDI, 21);
    s.settle().await;
    assert_eq!(s.world.lock().unwrap().banned.len(), 3);

    let t = last_edit(&s, 30, ".antispam cek 200", "LoLs: 🚫").await;
    assert!(t.contains("sudah mengizinkan"), "{t}");
    assert!(in_group_command(&s, 31, ".antispam off").await.contains("▫️ Aktif"));
}

/// A test server that lets through so many bytes per second on each connection.
async fn slow_line(rate: usize) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = l.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = l.accept().await {
            tokio::spawn(async move {
                let mut buf = vec![0; 16384];
                let mut inbox: Vec<u8> = vec![];
                loop {
                    let Some(end) = inbox.windows(4).position(|w| w == b"\r\n\r\n") else {
                        match sock.read(&mut buf).await {
                            Ok(n @ 1..) => inbox.extend(&buf[..n]),
                            _ => return,
                        }
                        continue;
                    };
                    let head = String::from_utf8_lossy(&inbox[..end]).into_owned();
                    let mut left: usize = head
                        .split("bytes=")
                        .nth(1)
                        .unwrap()
                        .split(' ')
                        .next()
                        .unwrap()
                        .parse()
                        .unwrap();
                    let up = head.starts_with("POST");
                    let extra = inbox.split_off(end + 4);
                    inbox = vec![];
                    let n = if up { 0 } else { left };
                    let top = format!(
                        "HTTP/1.1 200 OK\r\ncf-ray: abc-CGK\r\ncontent-length: {n}\r\n\r\n"
                    );
                    if !up {
                        sock.write_all(top.as_bytes()).await.unwrap();
                    } else {
                        left -= extra.len();
                    }
                    while left > 0 {
                        let n = left.min(rate / 50).min(buf.len());
                        let done = if up {
                            sock.read_exact(&mut buf[..n]).await.map(drop)
                        } else {
                            sock.write_all(&buf[..n]).await
                        };
                        if done.is_err() {
                            return;
                        }
                        left -= n;
                        tokio::time::sleep(std::time::Duration::from_secs_f64(
                            n as f64 / rate as f64,
                        ))
                        .await;
                    }
                    if up {
                        sock.write_all(top.as_bytes()).await.unwrap();
                    }
                }
            });
        }
    });
    address
}

#[tokio::test]
async fn internet_speed() {
    let s = start().await;
    // Four connections with 250 kB/s each: 8 Mbps, a little less because sleeping takes longer.
    *s.app.web.reroute.lock().unwrap() = Some(slow_line(250_000).await);
    s.full(message(1, ME, false, ".speedtest ringan"));
    s.until_slow("result", |w| w.edits.last().is_some_and(|e| e.contains("Data terpakai"))).await;
    let t = s.world.lock().unwrap().edits.last().unwrap().clone();
    println!("{t}");
    let value = |label: &str| {
        let rest = t.split(label).nth(1).unwrap();
        rest.split_whitespace().next().unwrap().parse::<f64>().unwrap()
    };
    assert!(t.contains("Cloudflare CGK"), "{t}");
    for label in ["Unduh: ", "Unggah: "] {
        assert!((3.0..=12.0).contains(&value(label)), "{t}");
    }
}

#[tokio::test]
async fn antiflood_punishes_members_only() {
    let s = start().await;
    s.world.lock().unwrap().admins = vec![SARI];
    let t = in_group_command(&s, 1, ".antiflood 3/8 aksi mute 1h").await;
    assert!(t.contains("✅ Antiflood: 3 pesan / 8 detik → mute 1h"), "{t}");

    for id in 10..16 {
        s.full(in_group(id, SARI, "admin boleh"));
    }
    s.settle().await;
    assert!(s.world.lock().unwrap().banned.is_empty());
    assert_eq!(s.world.lock().unwrap().admin_lookups, 1, "the admin list is cached");

    for id in 20..26 {
        s.full(in_group(id, BUDI, "spam"));
    }
    s.until("all removed", |w| w.deleted.len() == 6).await;
    s.until("notice", |w| !w.sent.is_empty()).await;
    s.settle().await;
    let w = s.world.lock().unwrap();
    assert_eq!(w.banned.len(), 1);
    assert!(w.banned[0].0 == BUDI && w.banned[0].1.send_messages && w.banned[0].1.until_date > 0);
    assert_eq!(w.sent.len(), 1);
    assert!(w.sent[0].1.contains("Budi di-mute 1h karena flood"));
}

const TABLE: &str = "| Kota | Suhu |\n|---|--:|\n| Medan | 31 |";

fn rich_text(r: &tl::types::RichMessage) -> String {
    format!("{:?}", r.blocks)
}

#[tokio::test]
async fn rich_answers_come_from_whoever_may_send_them() {
    let s = start().await.with_helper().await;
    let command = format!(".rich # Cuaca\n\n{TABLE}");
    // Without Premium the helper bot posts it, and the command goes.
    s.full(message(1, ME, false, &command));
    s.until("bot", |w| w.rich.len() == 1 && w.deleted == [1]).await;
    // With Premium the command itself becomes the message.
    s.app.me.premium.store(true, std::sync::atomic::Ordering::Relaxed);
    s.full(message(2, ME, false, &command));
    s.until("account", |w| w.rich.len() == 2).await;
    {
        let w = s.world.lock().unwrap();
        assert_eq!((w.rich[0].0, w.rich[1].0), ("bot", "akun"));
        for (_, r) in &w.rich {
            let t = rich_text(r);
            assert!(
                t.contains("Heading1") && t.contains("Medan") && t.contains("\\u{2060}"),
                "{t}"
            );
        }
    }
    // Where nobody may, it is normal text, and without a long wait.
    s.world.lock().unwrap().no_rich = true;
    let before = edits(&s);
    s.full(message(3, ME, false, &command));
    s.until("text", |w| w.edits.len() > before).await;
    let w = s.world.lock().unwrap();
    assert!(w.edits[before].ends_with("Cuaca\n\nKota   Suhu\nMedan  31"), "{:?}", w.edits);
    assert_eq!(w.rich.len(), 2);
    assert!(!s.app.me.premium.load(std::sync::atomic::Ordering::Relaxed));
}

#[tokio::test]
async fn formatting_typed_in_the_app_is_kept() {
    let s = start().await.with_helper().await;
    let mut m = message(1, ME, false, ".rich # A\ntebal");
    m.entities = Some(vec![tl::types::MessageEntityBold { offset: 10, length: 5 }.into()]);
    s.full(m);
    s.until("sent", |w| w.rich.len() == 1).await;
    let t = rich_text(&s.world.lock().unwrap().rich[0].1);
    assert!(t.contains("TextBold") && !t.contains("**"), "{t}");
    s.full(message(2, ME, false, ".rich"));
    s.until("usage", |w| w.edits.last().is_some_and(|e| e.contains(".rich # Judul"))).await;
}

#[tokio::test]
async fn answers_with_tables_are_rich() {
    let s = start().await.with_helper().await;
    let answer = serde_json::json!({"choices": [{"message": {"content": TABLE}}]});
    let (address, _) =
        http(vec![("ai.contoh/v1/chat/completions", 200, serde_json::to_vec(&answer).unwrap())])
            .await;
    *s.app.web.reroute.lock().unwrap() = Some(address);
    s.full(message(1, ME, false, ".ai cuaca?"));
    s.until("rich", |w| w.rich.len() == 1 && w.deleted == [1]).await;
    let t = rich_text(&s.world.lock().unwrap().rich[0].1);
    assert!(t.contains("❓ cuaca?") && t.contains("🤖") && t.contains("Medan"), "{t}");
}

#[tokio::test]
async fn rich_messages_do_not_slip_past_the_rules() {
    let s = start().await;
    in_group_command(&s, 1, ".blacklist judi").await;
    s.full(rich(in_group(2, BUDI, "ayo main JUDI"), false));
    s.until("removed", |w| w.deleted == [2]).await;
    // The word is in the part that Telegram leaves out.
    let whole = rich(in_group(3, BUDI, "panjang lalu judi"), false);
    s.world.lock().unwrap().whole = Some(whole.into());
    s.full(rich(in_group(3, BUDI, "panjang"), true));
    s.until("removed as well", |w| w.deleted == [2, 3]).await;
    s.full(rich(in_group(4, BUDI, "halo"), false));
    s.settle().await;
    assert_eq!(s.world.lock().unwrap().deleted, [2, 3]);
}

#[tokio::test]
async fn rich_messages_are_read_but_never_run() {
    let s = start().await;
    command(&s, 1, ".filter halo | hai juga").await;
    let before = edits(&s);
    s.full(rich(message(2, ME, false, ".ping"), false));
    s.settle().await;
    assert_eq!(edits(&s), before);
    s.full(rich(message(3, ME, false, "isi catatan"), false));
    s.full(replying(message(4, ME, false, ".save c"), 3));
    s.until("saved", |w| w.edits.len() > before).await;
    let saved: serde_json::Value = s.app.store.get("notes", "c").unwrap();
    assert_eq!(saved["html"], "<b>isi catatan</b>");
}

#[tokio::test]
async fn blacklist_covers_edits_and_can_warn() {
    let s = start().await;
    in_group_command(&s, 1, ".blacklist judi, slot gacor aksi warn").await;
    s.full(in_group(2, BUDI, "ayo main JUDI"));
    s.until("warned", |w| w.sent.iter().any(|(p, t)| *p == GROUP && t.contains("(1/3)"))).await;
    s.until("log", |w| w.sent.iter().any(|(p, _)| *p == LOG)).await;
    s.full(in_group(3, BUDI, "halo"));
    s.edit(in_group(3, BUDI, "slot gacor nih"));
    s.until("edit warned", |w| w.sent.iter().any(|(_, t)| t.contains("(2/3)"))).await;
    s.full(in_group(4, BUDI, "perjudian dibahas di berita"));
    s.settle().await;
    let w = s.world.lock().unwrap();
    assert_eq!(w.deleted, [2, 3]);
    // The word shows up in the log, not in the group.
    assert!(w.sent.iter().all(|(p, t)| *p != GROUP || !t.to_lowercase().contains("judi")));
    assert!(w.sent.iter().any(|(p, t)| *p == LOG && t.contains("judi")));
}

#[tokio::test]
async fn greetings_and_service_messages() {
    let s = start().await;
    let before = edits(&s);
    s.full(in_group(1, ME, ".setwelcome Selamat datang {name} di {chat}"));
    s.until("example", |w| w.edits.len() > before && w.sent.len() == 1).await;
    assert!(s.sent_to(GROUP)[0].contains("Selamat datang Pew di Grup Uji"));
    in_group_command(&s, 2, ".cleanservice on").await;

    s.service(
        10,
        SARI,
        MessageAction::ChatAddUser(MessageActionChatAddUser { users: vec![BUDI, BOT] }),
    );
    s.until("greeting", |w| w.sent.len() == 2 && w.deleted == [10]).await;
    assert!(s.sent_to(GROUP)[1].contains("Selamat datang Budi"));
    // No goodbye is set, but the message still goes.
    s.service(
        11,
        BUDI,
        MessageAction::ChatDeleteUser(MessageActionChatDeleteUser { user_id: BUDI }),
    );
    s.until("cleaned", |w| w.deleted == [10, 11]).await;

    // A raid.
    for id in 20..40 {
        s.service(id, BUDI, MessageAction::ChatJoinedByRequest);
    }
    s.until("cleaned", |w| w.deleted.len() == 22).await;
    s.settle().await;
    assert!(s.sent_to(GROUP).len() <= 6, "{:?}", s.sent_to(GROUP).len());
}

#[tokio::test]
async fn must_join_a_channel_first() {
    let s = start().await.with_helper().await;
    s.full(in_group(1, ME, ".fsub @kanal"));
    s.until("panel", |w| w.shown.iter().any(|x| x.1.contains("✅ Wajib gabung: @kanal"))).await;
    s.full(in_group(2, BUDI, "halo"));
    s.full(in_group(3, BUDI, "halo?"));
    s.until("removed", |w| w.deleted.contains(&2) && w.deleted.contains(&3)).await;
    s.until("reminder", |w| w.shown.len() == 2).await;
    {
        let w = s.world.lock().unwrap();
        assert!(w.shown[1].1.contains("Budi, bergabung dulu"));
        assert_eq!(w.shown[1].2[0][0].1, "https://t.me/kanal");
    }
    s.world.lock().unwrap().members.push(BUDI);
    tokio::time::sleep(std::time::Duration::from_millis(5200)).await;
    s.full(in_group(4, BUDI, "sudah"));
    s.settle().await;
    let w = s.world.lock().unwrap();
    assert!(!w.deleted.contains(&4));
    assert_eq!(w.shown.len(), 2);
}

#[tokio::test]
async fn guard_panel_buttons() {
    let s = start().await.with_helper().await;
    s.full(in_group(1, ME, ".guard"));
    s.until("panel", |w| !w.shown.is_empty()).await;
    let data = s.world.lock().unwrap().shown[0].2[0][0].1.clone();
    assert_eq!(data, "guard:-1000000007000 flood");
    s.press(ME, &data);
    s.until("on", |w| w.changed.iter().any(|c| c.0.contains("✅ Antiflood"))).await;
}

#[tokio::test]
async fn night_mode_closes_and_restores() {
    let s = start().await;
    let now = s.app.now();
    let at = |h: i64| {
        let t = now.checked_add(jiff::Span::new().hours(h)).unwrap();
        t.strftime("%H:%M").to_string()
    };
    in_group_command(&s, 1, &format!(".nightmode {} {}", at(-1), at(2))).await;
    crate::dispatch::tick(&s.app).await;
    crate::dispatch::tick(&s.app).await;
    {
        let w = s.world.lock().unwrap();
        let r = w.default_rights.as_ref().unwrap();
        assert!(r.send_messages && r.send_photos && !r.invite_users);
        assert_eq!(w.sent.len(), 1, "one announcement, not one per tick");
    }
    // Morning.
    in_group_command(&s, 2, &format!(".nightmode {} {}", at(-3), at(-1))).await;
    crate::dispatch::tick(&s.app).await;
    let w = s.world.lock().unwrap();
    assert!(!w.default_rights.as_ref().unwrap().send_messages);
    assert!(w.sent.last().unwrap().1.contains("dibuka lagi"));
}

#[tokio::test]
async fn global_ban_everywhere_and_on_sight() {
    let s = start().await;
    s.full(in_group(1, BUDI, "halo"));
    s.full(replying(in_group(2, ME, ".gban penipu"), 1));
    s.until("report", |w| w.edits.iter().any(|e| e.contains("1 dari 1 grup"))).await;
    assert_eq!(s.world.lock().unwrap().banned.len(), 1);
    // Back with an invitation.
    s.service(3, SARI, MessageAction::ChatAddUser(MessageActionChatAddUser { users: vec![BUDI] }));
    s.until("banned again", |w| w.banned.len() == 2 && w.deleted == [3]).await;
    assert!(s.world.lock().unwrap().banned.iter().all(|b| b.0 == BUDI && b.1.view_messages));

    let t = in_group_command(&s, 4, ".glist").await;
    assert!(t.contains("Gban (1)") && t.contains("Budi: penipu"), "{t}");
    s.full(replying(in_group(5, ME, ".ungban"), 1));
    s.until("lifted", |w| w.banned.len() == 3).await;
    s.full(in_group(6, BUDI, "makasih"));
    s.settle().await;
    assert_eq!(s.world.lock().unwrap().banned.len(), 3);
}

#[tokio::test]
async fn moderation_does_not_end_afk() {
    let s = start().await;
    command(&s, 1, ".afk").await;
    s.service(2, ME, MessageAction::ChatDeleteUser(MessageActionChatDeleteUser { user_id: BUDI }));
    s.settle().await;
    assert!(s.app.store.has("afk", "state"));
}

fn secs() -> i64 {
    now() as i64
}

/// Moves the time of a stored entry, as if it had been waiting that long.
fn set_time(s: &Server, ns: &str, id: &str, at: i64) {
    s.app.store.update(ns, id, |v: &mut serde_json::Value| v["at"] = at.into()).unwrap();
}

#[tokio::test]
async fn reminders_ring_through_the_bot_and_can_be_snoozed() {
    let s = start().await.with_helper().await;
    s.world.lock().unwrap().started = true;
    s.full(message(1, ME, false, ".remind 10m minum <obat>"));
    s.until("saved", |w| w.edits.iter().any(|e| e.contains("Pengingat disimpan"))).await;
    crate::dispatch::tick(&s.app).await;
    assert!(s.world.lock().unwrap().told.is_empty());

    set_time(&s, "remind", "1", secs() - 1);
    crate::dispatch::tick(&s.app).await;
    crate::dispatch::tick(&s.app).await;
    {
        let w = s.world.lock().unwrap();
        assert_eq!(w.told.len(), 1);
        assert!(w.told[0].0.contains("minum <obat>") && !w.told[0].0.contains("Terlambat"));
        assert_eq!(w.told[0].1[0][0].1, "rem:1 10m");
        assert!(w.sent.is_empty() && w.scheduled.is_empty());
    }
    s.press(ME, "rem:1 1h");
    s.until("snoozed", |w| w.changed.iter().any(|c| c.0.contains("Diingatkan lagi"))).await;
    // The bot was off for a while.
    set_time(&s, "remind", "1", secs() - 4000);
    crate::dispatch::tick(&s.app).await;
    assert!(s.world.lock().unwrap().told[1].0.contains("Terlambat"));
    s.press(ME, "rem:1 done");
    s.until("done", |w| w.changed.iter().any(|c| c.0.contains("Selesai"))).await;
    assert!(!s.app.store.has("remind", "1"));
}

#[tokio::test]
async fn reminders_without_a_reachable_bot_become_telegram_reminders() {
    // The bot exists, but the owner never pressed Start.
    let s = start().await.with_helper().await;
    s.full(message(1, ME, false, ".remind tiap hari 07:00 olahraga"));
    s.until("saved", |w| !w.edits.is_empty()).await;
    set_time(&s, "remind", "1", secs() - 1);
    crate::dispatch::tick(&s.app).await;
    let w = s.world.lock().unwrap();
    let (to, date, text) = &w.scheduled[0];
    assert!(*to == ME && *date as i64 >= secs() + 10 && text.contains("olahraga"));
    drop(w);
    // It goes on.
    let v: serde_json::Value = s.app.store.get("remind", "1").unwrap();
    assert!(v["at"].as_i64().unwrap() > secs() && v["fired"] == false);
    assert!(s.app.store.has("remind", "1"));
}

#[tokio::test]
async fn scheduled_messages() {
    let s = start().await;
    s.short(1, BUDI, true, ".schedule 2h Halo nanti");
    s.until("handed over", |w| w.scheduled.len() == 1).await;
    {
        let w = s.world.lock().unwrap();
        assert_eq!((w.scheduled[0].0, w.scheduled[0].2.as_str()), (BUDI, "\u{2060}Halo nanti"));
        assert!((w.scheduled[0].1 as i64 - secs() - 7200).abs() < 5);
    }
    s.full(in_group(2, ME, ".schedule tiap 5m spam"));
    s.until("refused", |w| w.edits.last().is_some_and(|e| e.contains("paling cepat"))).await;
    s.full(in_group(3, ME, ".schedule tiap hari 07:00 Selamat pagi {chat}"));
    s.until("saved", |w| w.edits.last().is_some_and(|e| e.contains("tiap hari 07:00"))).await;
    set_time(&s, "schedule", "1", secs() - 5);
    crate::dispatch::tick(&s.app).await;
    crate::dispatch::tick(&s.app).await;
    assert_eq!(s.sent_to(GROUP), [format!("{MARK}Selamat pagi Grup Uji")]);
    // Hours late: "good morning" at noon helps nobody.
    set_time(&s, "schedule", "1", secs() - 9000);
    crate::dispatch::tick(&s.app).await;
    assert_eq!(s.sent_to(GROUP).len(), 1);
    assert!(command(&s, 4, ".unschedule 1").await.contains("dihentikan"));
}

#[tokio::test]
async fn mentions_are_logged() {
    let s = start().await;
    let at = |id, from, text: &str| {
        let mut m = in_group(id, from, text);
        m.mentioned = true;
        m
    };
    s.full(at(1, BUDI, "belum aktif"));
    s.settle().await;
    in_group_command(&s, 2, ".taglog on").await;
    s.full(at(3, BUDI, "cek <ini> dong"));
    s.full(at(4, BOT, "dari bot"));
    s.until("logged", |w| !w.sent.is_empty()).await;
    s.settle().await;
    let l = s.sent_to(LOG);
    assert_eq!(l.len(), 1);
    assert!(l[0].contains("Dari: Budi (@budi)") && l[0].contains("cek <ini> dong"), "{}", l[0]);
    // Without the helper bot the buttons are links.
    assert!(l[0].contains("🔗 💬 Buka pesan"), "{}", l[0]);
    in_group_command(&s, 5, ".taglog sini").await;
    s.full(at(6, BUDI, "lagi"));
    s.settle().await;
    assert_eq!(s.sent_to(LOG).len(), 1);
}

#[tokio::test]
async fn automatic_profile() {
    let s = start().await;
    s.world.lock().unwrap().bio = "bio asli".into();
    assert!(command(&s, 1, ".autobio Hari {hari}").await.contains("Bio otomatis aktif"));
    assert!(s.world.lock().unwrap().bio.starts_with("Hari "));
    command(&s, 2, ".autobio {tanggal}").await;
    for _ in 0..3 {
        crate::dispatch::tick(&s.app).await;
    }
    assert_eq!(s.world.lock().unwrap().profile_changes, 2, "not on every tick");
    // The very first bio comes back, not the previous template.
    command(&s, 3, ".autobio off").await;
    assert_eq!(s.world.lock().unwrap().bio, "bio asli");
}

#[tokio::test]
async fn snips_expand_and_never_run() {
    let s = start().await;
    command(&s, 1, ".snip rek 123-456").await;
    s.short(2, BUDI, true, "transfer ke $rek ya");
    s.until("expanded", |w| w.edits.iter().any(|e| e == &format!("{MARK}transfer ke 123-456 ya")))
        .await;
    s.short(3, BUDI, false, "$rek");
    s.settle().await;
    assert_eq!(edits(&s), 2);
    command(&s, 4, ".snip jahat .shutdown").await;
    s.short(5, BUDI, true, "$jahat");
    s.until("guarded", |w| w.edits.last().is_some_and(|e| e.starts_with(MARK) && e.contains("› ")))
        .await;
}

#[tokio::test]
async fn whispers_open_for_one_person() {
    let s = start().await.with_helper().await;
    s.full(in_group(1, BUDI, "hai"));
    s.full(replying(in_group(2, ME, ".wspr nanti malam jadi"), 1));
    s.until("posted", |w| w.shown.len() == 1 && w.deleted == [2]).await;
    let (text, data) = {
        let w = s.world.lock().unwrap();
        (w.shown[0].1.clone(), w.shown[0].2[0][0].1.clone())
    };
    assert!(text.contains("Bisikan untuk Budi") && !text.contains("nanti"));
    s.press(SARI, &data);
    s.until("refused", |w| w.toasts.iter().any(|t| t.contains("bukan untukmu"))).await;
    s.press(BUDI, &data);
    s.until("opened", |w| w.toasts.iter().any(|t| t == "nanti malam jadi")).await;

    // Typed inline, letter by letter, for a username.
    for q in ["w @sar", "w @sari ra", "w @sari rahasia"] {
        s.inline_query(ME, q);
    }
    s.inline_query(BUDI, "w @sari palsu");
    // The first result belongs to `.wspr` above.
    s.until("one more result", |w| w.inline_results.len() == 2).await;
    s.settle().await;
    let data = {
        let w = s.world.lock().unwrap();
        assert_eq!(w.inline_results.len(), 2);
        w.inline_results[1][0][0].1.clone()
    };
    s.press(SARI, &data);
    s.until("by username", |w| w.toasts.iter().any(|t| t == "rahasia")).await;
}

#[tokio::test]
async fn mention_cards_lead_to_the_message() {
    let s = start().await.with_helper().await;
    s.app.store.set("taglog", "on", &true).unwrap();
    s.full(in_group(10, ME, "besok rapat jam 9"));
    let mut m = replying(in_group(11, BUDI, "oke siap"), 10);
    m.mentioned = true;
    s.full(m);
    s.until("card", |w| w.shown.len() == 1).await;
    let (to, text, keys) = s.world.lock().unwrap().shown[0].clone();
    assert_eq!(to, LOG);
    for part in [
        "Pesanmu dibalas",
        "Dari: Budi (@budi)",
        "ID: 200",
        "Grup: Grup Uji",
        "besok rapat jam 9",
        "oke siap",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    assert_eq!(keys[0][0].1, "https://t.me/c/7000/11");
    assert_eq!(keys[0][1].1, "https://t.me/c/7000/10");
    assert_eq!(keys[1][0].1, "https://t.me/budi");
    s.press(ME, &keys[2][0].1);
    s.until("read", |w| w.read == [(GROUP, 11)]).await;
    s.press(ME, &keys[2][1].1);
    s.until("muted", |w| w.toasts.iter().any(|t| t.contains("tidak dicatat lagi"))).await;
    let mut m = in_group(12, BUDI, "halo");
    m.mentioned = true;
    s.full(m);
    s.settle().await;
    assert_eq!(s.world.lock().unwrap().shown.len(), 1);
}

#[tokio::test]
async fn quotes_become_stickers() {
    let s = start().await;
    s.full(in_group(10, BUDI, "satu"));
    s.full(in_group(11, SARI, "dua 🎉"));
    s.full(replying(in_group(12, ME, ".q"), 10));
    s.until("sticker", |w| w.media.len() == 1 && w.deleted == [12]).await;
    {
        let w = s.world.lock().unwrap();
        let x = &w.media[0];
        assert_eq!(x.mime, "image/webp");
        assert!(
            x.attributes
                .iter()
                .any(|a| matches!(a, grammers_client::tl::enums::DocumentAttribute::Sticker(_)))
        );
        let img = image::load_from_memory(&x.bytes).unwrap();
        assert_eq!(img.width().max(img.height()), 512);
    }
    s.full(replying(in_group(13, ME, ".q foto"), 11));
    s.until("picture", |w| w.media.len() == 2).await;
    assert!(s.world.lock().unwrap().media[1].bytes.starts_with(b"\x89PNG"));
}

#[tokio::test]
async fn memes_and_qr_codes() {
    let s = start().await;
    let file = picture();
    let mut m = message(20, ME, false, "");
    m.media = Some(document(1, "image/png", file.len(), vec![]));
    s.world.lock().unwrap().file = file;
    s.full(m);
    s.full(replying(message(21, ME, false, ".meme atas | bawah"), 20));
    s.until("meme", |w| w.media.len() == 1).await;
    assert!(s.world.lock().unwrap().media[0].photo);

    s.full(message(22, ME, false, ".qr 0002015907Toko Pw6007Bandung"));
    s.until("qr", |w| w.media.len() == 2).await;
    {
        let mut w = s.world.lock().unwrap();
        w.file = w.media[1].bytes.clone();
    }
    s.full(replying(message(23, ME, false, ".qr"), 20));
    s.until("read", |w| w.edits.last().is_some_and(|e| e.contains("Merchant: Toko Pw"))).await;
}

#[tokio::test]
async fn whole_packs_are_copied() {
    let s = start().await;
    s.world.lock().unwrap().foreign_pack = 53;
    let mut m = message(20, ME, false, "");
    let grammers_client::tl::enums::DocumentAttribute::Sticker(mut a) = sticker_attribute("😺")
    else {
        panic!()
    };
    a.stickerset = grammers_client::tl::types::InputStickerSetId { id: 1, access_hash: 1 }.into();
    m.media = Some(document(1, "image/webp", 10, vec![a.into()]));
    s.full(m);
    s.full(replying(message(21, ME, false, ".kangpack"), 20));
    s.until("copied", |w| w.edits.last().is_some_and(|e| e.contains("53 stiker disalin"))).await;
    let w = s.world.lock().unwrap();
    let (title, emoji) = w.packs.values().next().unwrap();
    assert_eq!((title.as_str(), emoji.len()), ("Kucing", 53));
    assert_eq!(emoji[..3], ["😺", "😺", "🤔"]);
}

/// A short clip with picture and sound, or `None` without ffmpeg.
fn clip() -> Option<Vec<u8>> {
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("a.mp4");
    let ok = std::process::Command::new("ffmpeg")
        .args(["-loglevel", "error", "-f", "lavfi", "-i", "testsrc2=s=640x360:r=25:d=4"])
        .args([
            "-f",
            "lavfi",
            "-i",
            "sine=d=4",
            "-vf",
            "scale=641:361",
            "-pix_fmt",
            "yuv444p",
            "-c:a",
            "aac",
        ])
        .arg(&path)
        .status()
        .ok()?;
    ok.success().then(|| std::fs::read(&path).unwrap())
}

#[tokio::test]
async fn clips_are_cut_and_converted() {
    use grammers_client::tl::enums::DocumentAttribute as A;
    let Some(file) = clip() else {
        eprintln!("ffmpeg missing, skipped");
        return;
    };
    let s = start().await;
    let mut m = message(20, ME, false, "");
    m.media = Some(document(1, "video/mp4", file.len(), vec![]));
    s.world.lock().unwrap().file = file;
    s.full(m);
    let video = |w: &crate::testserver::World, i: usize| {
        w.media[i]
            .attributes
            .iter()
            .find_map(|a| match a {
                A::Video(v) => Some((v.duration, v.w, v.h, v.round_message)),
                _ => None,
            })
            .unwrap()
    };
    for (n, text) in
        [".trim 0:01 0:03", ".bulat", ".gif", ".audio", ".voice", ".frame 0:02"].iter().enumerate()
    {
        s.full(replying(message(30 + n as i32, ME, false, text), 20));
        s.until_slow(text, |w| w.media.len() == n + 1).await;
    }
    {
        let w = s.world.lock().unwrap();
        // Odd sizes become even, which the codec needs.
        let (d, width, height, round) = video(&w, 0);
        assert!(
            (d - 2.0).abs() < 0.2 && (width, height) == (640, 360) && !round,
            "{d} {width}x{height}"
        );
        assert!(w.media[0].thumb.as_ref().unwrap().starts_with(&[0xff, 0xd8]));
        let (_, width, height, round) = video(&w, 1);
        assert!((width, height) == (384, 384) && round);
        assert_eq!(video(&w, 2).1, 480);
        assert_eq!(w.media[3].mime, "audio/mpeg");
        assert!(w.media[4].bytes.starts_with(b"OggS"));
        assert!(
            w.media[4]
                .attributes
                .iter()
                .any(|a| matches!(a, A::Audio(x) if x.voice && x.duration == 4))
        );
        assert!(w.media[5].photo && w.media[5].bytes.starts_with(b"\x89PNG"));
    }
    s.full(replying(message(40, ME, false, ".mediainfo"), 20));
    s.until("info", |w| {
        w.edits.last().is_some_and(|e| e.contains("Resolusi: 641×361") && e.contains("aac"))
    })
    .await;
    s.full(replying(message(41, ME, false, ".trim 0:10 0:20"), 20));
    s.until("too late", |w| w.edits.last().is_some_and(|e| e.contains("hanya 4s"))).await;
    // Nothing is left behind.
    s.settle().await;
    let left: Vec<_> = std::fs::read_dir(&s.app.config.data_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.starts_with("tmp-"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

/// Serves fixed answers over HTTP and records the requests. The key is the start of the path,
/// which begins with the original host; see `Web::reroute`.
pub async fn http(
    answers: Vec<(&'static str, u16, Vec<u8>)>,
) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let log = std::sync::Arc::new(std::sync::Mutex::new(vec![]));
    let (requests, answers) = (log.clone(), std::sync::Arc::new(answers));
    tokio::spawn(async move {
        loop {
            let (mut sock, _) = listener.accept().await.unwrap();
            let (requests, answers) = (requests.clone(), answers.clone());
            tokio::spawn(async move {
                let (mut buf, mut chunk) = (vec![], [0u8; 65536]);
                let head = loop {
                    let n = sock.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break i + 4;
                    }
                };
                let text = String::from_utf8_lossy(&buf[..head]).to_lowercase();
                let length = text
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length: ")?.trim().parse().ok());
                while buf.len() < head + length.unwrap_or(0) {
                    let n = sock.read(&mut chunk).await.unwrap();
                    buf.extend_from_slice(&chunk[..n]);
                }
                let request = String::from_utf8_lossy(&buf).into_owned();
                let path = request.split_whitespace().nth(1).unwrap()[1..].to_string();
                requests.lock().unwrap().push(request);
                let (status, body) = answers
                    .iter()
                    .find(|a| path.starts_with(a.0))
                    .map_or((404, &b"{}"[..]), |a| (a.1, &a.2[..]));
                let kind = if path.ends_with(".mp4") { "video/mp4" } else { "application/json" };
                let head = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.write_all(body).await;
            });
        }
    });
    (address, log)
}

/// Waits for the final answer of a command that first shows a placeholder.
async fn last_edit(s: &Server, id: i32, text: &str, want: &str) -> String {
    s.full(message(id, ME, false, text));
    s.until(text, |w| w.edits.last().is_some_and(|e| e.contains(want))).await;
    s.world.lock().unwrap().edits.last().unwrap().clone()
}

#[tokio::test]
async fn weather_wiki_currency_and_paste() {
    let s = start().await;
    let json = |v: serde_json::Value| serde_json::to_vec(&v).unwrap();
    let (address, log) = http(vec![
        ("geocoding-api.open-meteo.com/v1/search", 200, json(serde_json::json!({"results": [
            {"name": "Bandung", "admin1": "Jawa Barat", "country": "Indonesia", "latitude": -6.9, "longitude": 107.6}]}))),
        ("api.open-meteo.com/v1/forecast", 200, json(serde_json::json!({
            "current": {"temperature_2m": 23.6, "relative_humidity_2m": 80, "apparent_temperature": 25.1,
                "weather_code": 63, "wind_speed_10m": 7.2},
            "daily": {"time": ["2026-12-31", "2027-01-01", "2027-01-02", "2027-01-03"],
                "weather_code": [63, 0, 95, 3], "temperature_2m_max": [27, 28.4, 26, 27],
                "temperature_2m_min": [19, 18.6, 19, 19], "precipitation_probability_max": [90, 10, 85, 40]}}))),
        ("en.wikipedia.org/w/api.php", 200, json(serde_json::json!({"query": {"pages": [
            {"title": "Rust", "extract": "Rust is a <language>.", "fullurl": "https://en.wikipedia.org/wiki/Rust"}]}}))),
        ("api.frankfurter.dev/v2/rate/USD/IDR", 200, json(serde_json::json!({"date": "2026-12-31", "rate": 16500.5}))),
        ("api.frankfurter.dev/v2/rate/USD/XYZ", 200, b"{}".to_vec()),
        ("api.frankfurter.dev/v2/rate/USD/ABC", 422, json(serde_json::json!({"status": 422, "message": "invalid currency: ABC"}))),
        ("paste.rs/", 201, b"https://paste.rs/abc\n".to_vec()),
    ]).await;
    *s.app.web.reroute.lock().unwrap() = Some(address);

    let t = last_edit(&s, 1, ".cuaca bandung & kota", "Bandung").await;
    assert!(
        t.contains("Bandung, Jawa Barat, Indonesia") && t.contains("🌧 Hujan") && t.contains("24°C"),
        "{t}"
    );
    assert!(t.contains("jumat: ☀️ Cerah 19–28°C, hujan 10%"), "{t}");
    assert!(log.lock().unwrap()[0].contains("name=bandung+%26+kota"));
    let t = last_edit(&s, 2, ".wiki en rust", "Rust is a <language>.").await;
    assert!(t.contains("Baca selengkapnya"));
    last_edit(&s, 3, ".kurs 100 usd ke idr", "100,00 USD = 1.650.050,00 IDR").await;
    last_edit(&s, 4, ".kurs usd abc", "invalid currency: ABC").await;
    last_edit(&s, 5, ".kurs usd ../", "tiga huruf").await;
    last_edit(&s, 6, ".paste rahasia\nbaris dua", "https://paste.rs/abc").await;
    assert!(log.lock().unwrap().last().unwrap().ends_with("rahasia\nbaris dua"));
    last_edit(&s, 7, ".kurs usd xyz", "urs itu tidak tersedia").await;
}

#[tokio::test]
async fn web_downloads() {
    let s = start().await;
    let (address, _) = http(vec![("contoh.com/a", 200, b"isi".to_vec())]).await;
    *s.app.web.reroute.lock().unwrap() = Some(address);
    last_edit(&s, 1, ".web https://contoh.com/a%20b.txt", "Kirim ke sini").await;
    let dir = s.app.config.downloads_dir();
    assert_eq!(std::fs::read(dir.join("a b.txt")).unwrap(), b"isi");
    last_edit(&s, 2, ".web https://contoh.com/tidakada", "404").await;
    last_edit(&s, 3, ".web file:///etc/passwd", "anya alamat http").await;
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "no leftovers");
}

#[tokio::test]
async fn questions_go_to_the_model() {
    let s = start().await;
    let answer =
        serde_json::json!({"choices": [{"message": {"content": "**Empat**, yaitu `2+2`"}}]});
    let (address, log) =
        http(vec![("ai.contoh/v1/chat/completions", 200, serde_json::to_vec(&answer).unwrap())])
            .await;
    *s.app.web.reroute.lock().unwrap() = Some(address);
    s.full(message(1, ME, false, "dua tambah dua"));
    s.full(replying(message(2, ME, false, ".ai berapa?"), 1));
    s.until("answer", |w| {
        w.edits.last().is_some_and(|e| e.contains("❓ berapa?\n\n🤖 Empat, yaitu 2+2"))
    })
    .await;
    let r = log.lock().unwrap()[0].clone();
    assert!(
        r.contains("authorization: Bearer kunci")
            && r.contains("dua tambah dua")
            && r.contains("\"model\":\"m\""),
        "{r}"
    );
}

#[tokio::test]
async fn feeds_post_new_entries_once() {
    let s = start().await;
    let feed = |n: u32| {
        let items: String = (1..=n).rev()
            .map(|i| format!("<item><title>Artikel {i}</title><link>https://a.b/{i}</link><guid>{i}</guid></item>"))
            .collect();
        format!("<rss version=\"2.0\"><channel><title>Kabar</title>{items}</channel></rss>")
            .into_bytes()
    };
    let (address, _) = http(vec![("a.b/feed", 200, feed(2))]).await;
    *s.app.web.reroute.lock().unwrap() = Some(address);
    in_group_command(&s, 1, ".rss https://a.b/feed").await;
    s.until("added", |w| w.edits.last().is_some_and(|e| e.contains("Terbaru: Artikel 2"))).await;

    let (address, _) = http(vec![("a.b/feed", 200, feed(12))]).await;
    *s.app.web.reroute.lock().unwrap() = Some(address);
    let due = |s: &Server| {
        s.app.store.update("rss", "1", |v: &mut serde_json::Value| v["next"] = 0.into()).unwrap()
    };
    due(&s);
    crate::dispatch::tick(&s.app).await;
    s.until("posts", |w| w.sent.len() == 5).await;
    let posts = s.sent_to(GROUP);
    assert!(posts[0].contains("Artikel 8") && posts[4].contains("Artikel 12"), "{posts:?}");
    s.settle().await;
    due(&s);
    crate::dispatch::tick(&s.app).await;
    s.settle().await;
    assert_eq!(s.sent_to(GROUP).len(), 5);
}

/// With the real yt-dlp, whose generic extractor takes a plain video file from our server.
#[tokio::test]
async fn ytdlp_downloads_video_and_sound() {
    use grammers_client::tl::enums::DocumentAttribute as A;
    let have = std::process::Command::new("yt-dlp").arg("--version").output().is_ok();
    let Some(file) = clip().filter(|_| have) else {
        eprintln!("yt-dlp or ffmpeg missing, skipped");
        return;
    };
    let s = start().await;
    let (address, log) = http(vec![("klip.mp4", 200, file)]).await;
    // A cookies.txt with a login for our server.
    let jar =
        "# Netscape HTTP Cookie File\r\n127.0.0.1\tFALSE\t/\tFALSE\t2000000000\tsid\trahasia\r\n";
    s.world.lock().unwrap().file = jar.as_bytes().to_vec();
    let mut m = message(10, ME, false, "");
    m.media = Some(document(1, "text/plain", jar.len(), vec![]));
    s.full(m);
    s.full(replying(message(11, ME, false, ".ytcookies"), 10));
    s.until("only known sites", |w| {
        w.edits.last().is_some_and(|e| e.contains("idak ada cookie YouTube"))
    })
    .await;
    s.full(replying(message(12, ME, false, ".ytcookies semua"), 10));
    s.until("stored", |w| w.edits.last().is_some_and(|e| e.contains("127.0.0.1 (1)"))).await;
    assert!(s.world.lock().unwrap().deleted.contains(&10));
    let stored = s.app.config.cookies_file();
    last_edit(&s, 13, &format!(".ul {}", stored.display()), "tidak boleh dikirim").await;
    s.full(message(1, ME, false, &format!(".yt 480 http://{address}/klip.mp4")));
    s.until_slow("video", |w| w.media.len() == 1).await;
    assert!(log.lock().unwrap().iter().any(|r| r.to_lowercase().contains("cookie: sid=rahasia")));
    s.full(message(2, ME, false, &format!(".song http://{address}/klip.mp4")));
    s.until_slow("song", |w| w.media.len() == 2).await;
    {
        let w = s.world.lock().unwrap();
        assert!(w.media[0].attributes.iter().any(|a| matches!(a, A::Video(v) if v.w == 641)));
        assert!(w.media[0].thumb.is_some());
        assert_eq!(w.media[1].mime, "audio/mpeg");
        assert!(
            w.media[1]
                .attributes
                .iter()
                .any(|a| matches!(a, A::Audio(x) if x.title.as_deref() == Some("klip")))
        );
        assert!(w.sent[0].1.contains("klip"));
    }
    last_edit(&s, 3, &format!(".yt http://{address}/hilang.mp4"), "404").await;
}

#[tokio::test]
async fn saved_messages_keep_their_characters() {
    let s = start().await;
    s.full(message(1, ME, false, "if a < b && c > d { <b>x</b> }"));
    s.full(replying(message(2, ME, false, ".save kode"), 1));
    s.until("saved", |w| !w.edits.is_empty()).await;
    s.short(3, BUDI, true, "#kode");
    s.until("sent", |w| !w.sent.is_empty()).await;
    assert_eq!(s.sent_to(BUDI)[0], format!("{MARK}if a < b && c > d {{ <b>x</b> }}"));
}

/// The helper bot gets a private message with this text.
fn to_bot(s: &Server, id: i32, from: i64, text: &str) {
    s.write_to_bot(from, message(id, from, false, text));
}

async fn relaying() -> Server {
    let s = start().await.with_helper().await;
    s.world.lock().unwrap().started = true;
    s.full(message(1, ME, false, ".botpm on"));
    s.until("panel", |w| w.shown.len() == 1).await;
    s.world.lock().unwrap().told.clear();
    s
}

#[tokio::test]
async fn helper_bot_passes_messages_both_ways() {
    let s = relaying().await;
    to_bot(&s, 50, BUDI, "halo, .sh id");
    s.until("first", |w| w.forwarded.len() == 1).await;
    to_bot(&s, 51, BUDI, "masih ada?");
    s.until("second", |w| w.forwarded.len() == 2).await;
    let here = {
        let w = s.world.lock().unwrap();
        assert_eq!(w.told.len(), 1, "introduced once");
        assert!(w.told[0].0.contains("Budi") && w.told[0].0.contains("@budi"), "{:?}", w.told[0]);
        assert_eq!(w.told[0].1[0][0].1, format!("botban:{BUDI}"));
        assert_eq!((w.forwarded[0].0, w.forwarded[1].0), (50, 51));
        w.forwarded[0].1
    };

    // Answers go to the message they belong to, also with a file.
    s.write_to_bot(ME, replying(message(60, ME, false, "ada, 1 < 2"), here));
    s.until("answer", |w| w.bot_sent.len() == 1).await;
    let mut m = replying(message(61, ME, false, "ini"), here);
    m.media = Some(document(77, "x/y", 1, vec![]));
    s.write_to_bot(ME, m);
    s.until("file", |w| w.bot_sent.len() == 2).await;
    {
        let w = s.world.lock().unwrap();
        let a = &w.bot_sent[0];
        assert_eq!(
            (a.to, a.text.as_str(), a.reply_to),
            (BUDI, &*format!("{MARK}ada, 1 < 2"), Some(50))
        );
        assert_eq!((w.bot_sent[1].file, w.bot_sent[1].to), (Some(77), BUDI));
    }

    // Commands of the account are not for Budi, and a message for nobody is refused.
    s.write_to_bot(ME, replying(message(62, ME, false, ".sh cat rahasia"), here));
    to_bot(&s, 63, ME, "untuk siapa ini");
    s.until("hint", |w| w.told.iter().any(|t| t.0.contains("Balas pesan orangnya"))).await;
    s.write_to_bot(ME, replying(message(64, ME, false, "/ban"), here));
    s.until("banned", |w| w.told.iter().any(|t| t.0.contains("diblokir dari bot"))).await;
    to_bot(&s, 52, BUDI, "halo?");
    s.settle().await;
    let w = s.world.lock().unwrap();
    assert_eq!((w.bot_sent.len(), w.forwarded.len()), (2, 2));
}

#[tokio::test]
async fn results_of_commands_are_not_replies_in_the_helper_chat() {
    let s = relaying().await;
    // The owner runs `.get` as a reply to a forwarded message there.
    command(&s, 2, ".save x rahasia").await;
    let mut m = replying(message(3, 600, true, ".get x"), 1);
    m.from_id = None;
    s.add_user(600, "Asisten", false, true);
    s.full(m);
    s.until("sent", |w| w.sent.iter().any(|x| x.0 == 600)).await;
    let bot = s.app.assistant.get().unwrap().id;
    let raw = s.app.client.get_messages_by_id(bot.to_ambient_ref(), &[3]).await.unwrap();
    let c = crate::ctx::Ctx::new(s.app.clone(), raw[0].clone().unwrap(), true, String::new());
    assert_eq!(c.anchor(), None);
}

#[tokio::test]
async fn relay_needs_start_and_is_off_by_default() {
    let s = start().await.with_helper().await;
    assert!(command(&s, 1, ".botpm on").await.contains("tekan Start"));
    for (id, text) in [(50, "halo"), (51, "/start"), (52, "/apa")] {
        to_bot(&s, id, BUDI, text);
    }
    s.settle().await;
    let w = s.world.lock().unwrap();
    assert!(w.bot_sent.is_empty() && w.forwarded.is_empty(), "{:?}", w.bot_sent);
}

#[tokio::test]
async fn helper_bot_ignores_floods() {
    let s = relaying().await;
    for id in 50..80 {
        to_bot(&s, id, BUDI, "spam");
    }
    s.until("warning", |w| w.bot_sent.len() == 1).await;
    s.settle().await;
    let w = s.world.lock().unwrap();
    assert!(w.bot_sent[0].text.contains("Terlalu cepat") && w.bot_sent.len() == 1);
    assert_eq!(w.forwarded.len(), 20);
}

#[tokio::test]
async fn helper_bot_has_custom_commands() {
    let s = start().await.with_helper().await;
    let t = command(&s, 1, ".botcmd /Harga Halo {name}\n[[Situs | https://a.b]]").await;
    assert!(t.contains("/harga tersimpan"), "{t}");
    assert!(command(&s, 2, ".botcmd ban x").await.contains("sudah dipakai"));
    s.until("list", |w| w.bot_commands == [("harga".into(), "Halo {name}".into())]).await;
    to_bot(&s, 50, BUDI, "/harga@asisten_bot");
    s.until("answer", |w| w.bot_sent.len() == 1).await;
    {
        let w = s.world.lock().unwrap();
        assert_eq!(w.bot_sent[0].text, format!("{MARK}Halo Budi"));
        assert_eq!(w.bot_sent[0].keys, [[("Situs".to_string(), "https://a.b".to_string())]]);
    }
    command(&s, 3, ".delbotcmd harga").await;
    s.until("empty list", |w| w.bot_commands.is_empty()).await;
    to_bot(&s, 51, BUDI, "/harga");
    s.settle().await;
    assert_eq!(s.world.lock().unwrap().bot_sent.len(), 1);
}

#[tokio::test]
async fn files_are_shared_by_link() {
    let s = start().await.with_helper().await;
    let mut m = message(1, ME, false, "a < b");
    m.media = Some(document(42, "x/y", 1, vec![]));
    s.full(m);
    s.full(replying(message(2, ME, false, ".share"), 1));
    s.until("link", |w| {
        w.edits.last().is_some_and(|e| e.contains("https://t.me/asisten_bot?start="))
    })
    .await;
    let edit = s.world.lock().unwrap().edits.last().unwrap().clone();
    let code = edit.rsplit("start=").next().unwrap().trim().to_string();
    assert_eq!(code.len(), 24);
    s.full(message(3, ME, false, "kedua"));
    s.full(replying(message(4, ME, false, &format!(".share {code}")), 3));
    s.until("two", |w| w.edits.last().is_some_and(|e| e.contains("Berisi 2 pesan"))).await;

    to_bot(&s, 50, BUDI, &format!("/start {code}"));
    s.until("both", |w| w.bot_sent.len() == 2).await;
    {
        let w = s.world.lock().unwrap();
        assert_eq!((w.bot_sent[0].to, w.bot_sent[0].file), (BUDI, Some(42)));
        assert_eq!(w.bot_sent[0].text, format!("{MARK}a < b"));
        assert_eq!(
            (w.bot_sent[1].text.as_str(), w.bot_sent[1].file),
            (&*format!("{MARK}kedua"), None)
        );
    }
    s.settle().await;
    assert!(command(&s, 5, ".shares").await.contains("2 pesan, dibuka 1×"));
    command(&s, 6, &format!(".unshare https://t.me/asisten_bot?start={code}")).await;
    to_bot(&s, 51, BUDI, &format!("/start {code}"));
    s.until("gone", |w| w.bot_sent.len() == 3).await;
    assert!(s.world.lock().unwrap().bot_sent[2].text.contains("tidak berlaku"));
}

#[tokio::test]
async fn archives_are_made_and_unpacked() {
    use std::io::{Read, Write};
    let s = start().await;
    let name = |n: &str| {
        grammers_client::tl::types::DocumentAttributeFilename { file_name: n.into() }.into()
    };
    // An album of two files with the same name.
    s.world.lock().unwrap().file = b"isi file".to_vec();
    for id in [20, 21] {
        let mut m = message(id, ME, false, "");
        m.media = Some(document(id as i64, "text/plain", 8, vec![name("a.txt")]));
        m.grouped_id = Some(9);
        s.full(m);
    }
    s.full(replying(message(22, ME, false, ".zip arsip.v1"), 21));
    s.until("zip", |w| w.media.len() == 1).await;
    let made = {
        let w = s.world.lock().unwrap();
        let n = format!("{:?}", w.media[0].attributes);
        assert!(n.contains("arsip.v1.zip"), "{n}");
        w.media[0].bytes.clone()
    };
    let mut z = zip::ZipArchive::new(Cursor::new(made)).unwrap();
    let mut names: Vec<_> = z.file_names().map(|n| n.unwrap().into_owned()).collect();
    names.sort();
    assert_eq!(names, ["a (1).txt", "a.txt"]);
    let mut text = String::new();
    z.by_name("a.txt").unwrap().read_to_string(&mut text).unwrap();
    assert_eq!(text, "isi file");

    let mut z = zip::ZipWriter::new(Cursor::new(vec![]));
    for n in ["folder/x.txt", "../y.txt"] {
        z.start_file(n, zip::write::SimpleFileOptions::default()).unwrap();
        z.write_all(n.as_bytes()).unwrap();
    }
    let bytes = z.finish().unwrap().into_inner();
    let mut m = message(30, ME, false, "");
    m.media = Some(document(30, "application/zip", bytes.len(), vec![name("paket.zip")]));
    s.world.lock().unwrap().file = bytes;
    s.full(m);
    s.full(replying(message(31, ME, false, ".unzip"), 30));
    s.until("list", |w| w.edits.last().is_some_and(|e| e.contains("folder/x.txt"))).await;
    let downloads = s.app.config.downloads_dir();
    assert_eq!(std::fs::read(downloads.join("paket/folder/x.txt")).unwrap(), b"folder/x.txt");
    s.full(replying(message(32, ME, false, ".unzip kirim"), 30));
    s.until("contents", |w| w.media.len() >= 2 && w.deleted.contains(&32)).await;
    assert_eq!(s.world.lock().unwrap().media[1].bytes, b"folder/x.txt");

    // Folders of the machine, but never the one with the logins.
    last_edit(&s, 40, &format!(".zip {}", s.app.config.data_dir.display()), "login bot").await;
    let before = s.world.lock().unwrap().media.len();
    s.full(message(41, ME, false, &format!(".zip {}", downloads.display())));
    s.until("folder", |w| w.media.len() == before + 1).await;
    s.settle().await;
    let left: Vec<_> = std::fs::read_dir(&s.app.config.data_dir)
        .unwrap()
        .filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().starts_with("tmp-"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

/// With the real tesseract.
#[tokio::test]
async fn text_is_read_from_pictures() {
    if std::process::Command::new("tesseract").arg("--version").output().is_err() {
        eprintln!("tesseract missing, skipped");
        return;
    }
    let s = start().await;
    let file = include_bytes!("../assets/test-ocr.png").to_vec();
    let mut m = message(1, ME, false, "");
    m.media = Some(document(1, "image/png", file.len(), vec![]));
    s.world.lock().unwrap().file = file;
    s.full(m);
    s.full(replying(message(2, ME, false, ".ocr eng"), 1));
    s.until_slow("text", |w| w.edits.last().is_some_and(|e| e.contains("Total 125.000"))).await;
    assert!(s.world.lock().unwrap().edits.last().unwrap().contains("Terima kasih"));
    s.full(replying(message(3, ME, false, ".ocr xyz"), 1));
    s.until("unknown language", |w| {
        w.edits.last().is_some_and(|e| e.contains("xyz belum terpasang"))
    })
    .await;
}

#[tokio::test]
async fn backups_are_made_regularly() {
    let s = start().await;
    let t = command(&s, 1, ".backup auto tiap hari 03:00").await;
    assert!(t.contains("tiap hari 03:00") && t.contains("belum pernah"), "{t}");
    assert!(command(&s, 2, ".backup auto tiap 10m").await.contains("tiap 1h"));
    let run = async |s: &Server| {
        s.app
            .store
            .update("backup", "auto", |v: &mut serde_json::Value| v["at"] = 0.into())
            .unwrap();
        crate::dispatch::tick(&s.app).await;
        for _ in 0..100 {
            let v: serde_json::Value = s.app.store.get("backup", "auto").unwrap();
            if v["at"] != 0 {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("no backup");
    };
    run(&s).await;
    assert_eq!(s.world.lock().unwrap().media.len(), 1);
    assert!(!String::from_utf8_lossy(&s.world.lock().unwrap().uploaded).contains("kept"));
    // Nothing changed, so nothing new.
    run(&s).await;
    assert_eq!(s.world.lock().unwrap().media.len(), 1);
    for n in 0..8 {
        s.app.store.set("notes", "n", &n).unwrap();
        run(&s).await;
    }
    let deleted = {
        let w = s.world.lock().unwrap();
        assert_eq!(w.media.len(), 9);
        w.deleted.len()
    };
    assert_eq!(deleted, 2, "seven stay");
    // The last one was deleted by hand: made again although nothing changed.
    let state: serde_json::Value = s.app.store.get("backup", "state").unwrap();
    let last = state["kept"].as_array().unwrap().last().unwrap()[1].as_i64().unwrap() as i32;
    s.world.lock().unwrap().messages.remove(&last);
    run(&s).await;
    assert_eq!(s.world.lock().unwrap().media.len(), 10);
    assert!(command(&s, 3, ".backup auto off").await.contains("mati"));
}

#[tokio::test]
async fn status_checks_everything() {
    let s = start().await;
    let old = "#HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t1000\tLOGIN_INFO\tx\n";
    std::fs::write(s.app.config.cookies_file(), old).unwrap();
    s.full(message(1, ME, false, ".status"));
    s.until_slow("report", |w| w.edits.last().is_some_and(|e| e.contains("Telegram:"))).await;
    let t = s.world.lock().unwrap().edits.last().unwrap().clone();
    println!("{t}");
    assert!(
        t.contains("✅ Telegram") && t.contains("Disk:") && t.contains("▫️ Bot asisten"),
        "{t}"
    );
    assert!(t.contains("▫️ Backup otomatis: mati"));
    if t.contains("✅ yt-dlp") {
        assert!(t.contains("⚠️ Cookies") && t.contains("Ekspor cookies baru"), "{t}");
    }
}

#[tokio::test]
async fn machine_info() {
    let s = start().await;
    let t = command(&s, 1, ".sysinfo").await;
    println!("{t}");
    assert!(
        t.contains("Info mesin") && t.contains("Disk:") && t.contains(".sysinfo proses"),
        "{t}"
    );
    let t = command(&s, 2, ".sys proses").await;
    println!("{t}");
    assert!(t.contains("Proses terberat") && t.contains("ferrobot"), "{t}");
    assert!(command(&s, 3, ".sysinfo x").await.contains("Pilihannya"));
}

#[tokio::test]
async fn reports_are_rich_with_the_helper_bot() {
    let s = start().await.with_helper().await;
    s.full(message(1, ME, false, ".sysinfo"));
    s.until("sysinfo", |w| w.rich.len() == 1 && w.deleted == [1]).await;
    {
        let w = s.world.lock().unwrap();
        let t = rich_text(&w.rich[0].1);
        assert!(t.contains("Info mesin") && t.contains("Table") && t.contains("Details"), "{t}");
        assert!(t.contains("Proses terberat") && t.contains("ferrobot"), "{t}");
        assert_eq!(w.inline_results[0].iter().flatten().count(), 2, "{:?}", w.inline_results);
    }
    s.press(ME, "sysinfo:");
    s.until("refreshed", |w| w.rich.len() == 2).await;
    assert_eq!(s.world.lock().unwrap().rich[1].0, "ubah");
    s.press(ME, crate::ui::CLOSE);
    s.until("closed", |w| w.changed.last().is_some_and(|c| c.0.contains("Ditutup"))).await;
    // Or as a rich message, if it has to stay one.
    s.world.lock().unwrap().stay_rich = true;
    s.press(ME, crate::ui::CLOSE);
    s.until("closed rich", |w| w.rich.len() == 3).await;
    assert!(rich_text(&s.world.lock().unwrap().rich[2].1).contains("Ditutup"));

    s.full(message(2, ME, false, ".status"));
    s.until_slow("status", |w| w.rich.len() == 4).await;
    let t = rich_text(&s.world.lock().unwrap().rich[3].1);
    assert!(t.contains("Telegram") && t.contains("Program") && t.contains("Details"), "{t}");

    // Refused: normal text, still with its buttons.
    s.world.lock().unwrap().no_rich = true;
    s.full(message(3, ME, false, ".sysinfo"));
    s.until("plain", |w| w.shown.len() == 1).await;
    let w = s.world.lock().unwrap();
    assert!(w.shown[0].1.contains("Info mesin") && !w.shown[0].2.is_empty());
}

#[tokio::test]
async fn notes_filters_and_greetings_can_be_rich() {
    let s = start().await.with_helper().await;
    let note = format!(".save info # Hai {{name}}\n\n{TABLE}\n[[Situs | https://a.b]]");
    assert!(command(&s, 1, &note).await.contains("#info"));
    s.short(2, BUDI, true, "#info");
    s.until("note", |w| w.rich.len() == 1).await;
    {
        let w = s.world.lock().unwrap();
        let t = rich_text(&w.rich[0].1);
        assert!(t.contains("Hai Pew") && t.contains("Medan") && !t.contains("[["), "{t}");
        assert_eq!(w.inline_results[0].len(), 1);
    }
    // A rich message that someone else wrote.
    s.full(rich(message(3, ME, false, "Dari {chat}"), false));
    s.full(replying(message(4, ME, false, ".save lain"), 3));
    s.until("saved", |w| w.edits.last().is_some_and(|e| e.contains("#lain"))).await;
    s.short(5, BUDI, true, "#lain");
    s.until("copy", |w| w.rich.len() == 2).await;
    assert!(rich_text(&s.world.lock().unwrap().rich[1].1).contains("Heading1"));

    in_group_command(&s, 10, ".filter aturan | {hapus}# Aturan\nbaca, {name}").await;
    s.full(in_group(11, BUDI, "mana aturan?"));
    s.until("filter", |w| w.rich.len() == 3 && w.deleted.contains(&11)).await;
    let t = rich_text(&s.world.lock().unwrap().rich[2].1);
    assert!(t.contains("Heading1") && t.contains("Budi") && !t.contains("hapus"), "{t}");

    in_group_command(&s, 12, ".setwelcome # Halo\n{name} di {chat}").await;
    s.until("example", |w| w.rich.len() == 4).await;
    assert!(rich_text(&s.world.lock().unwrap().rich[3].1).contains("Pew di Grup Uji"));

    // Nobody may send rich messages: normal text with the same content.
    s.world.lock().unwrap().no_rich = true;
    s.short(13, BUDI, true, "#lain");
    s.until("text", |w| w.sent.iter().any(|(p, t)| *p == BUDI && t.contains("Dari"))).await;
}

#[tokio::test]
async fn rich_notes_from_a_premium_account() {
    let s = start().await;
    s.app.me.premium.store(true, std::sync::atomic::Ordering::Relaxed);
    command(&s, 1, ".save a # Judul").await;
    s.short(2, BUDI, true, "#a");
    s.until("sent", |w| w.rich.len() == 1).await;
    assert_eq!(s.world.lock().unwrap().rich[0].0, "akun");
}

#[tokio::test]
async fn rich_panels_go_away_too() {
    let s = start().await.with_helper().await;
    s.app.store.set("autodel", "on", &true).unwrap();
    s.app.store.set("autodel", "delay", &2).unwrap();
    s.full(message(1, ME, false, ".sysinfo"));
    s.until("shown", |w| w.rich.len() == 1).await;
    let id = s.world.lock().unwrap().last_id;
    s.until("gone", |w| w.deleted.contains(&id)).await;
}

async fn with_captcha() -> Server {
    let s = start().await.with_helper().await;
    let t = in_group_command(&s, 1, ".captcha on").await;
    assert!(t.contains("✅ Aktif di grup ini") && t.contains("3m"), "{t}");
    s
}

fn joins(s: &Server, id: i32, user: i64) {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
    s.world.lock().unwrap().joined.insert(user, now.as_secs() as i32 + 1);
    s.service(id, user, MessageAction::ChatJoinedByRequest);
}

/// The right and a wrong button of the last question.
fn choices(s: &Server) -> (String, String) {
    let w = s.world.lock().unwrap();
    let (_, text, keys) = w.shown.last().unwrap();
    let pictures = [
        ("🍎", "apel"),
        ("🐱", "kucing"),
        ("🚗", "mobil"),
        ("⚽", "bola"),
        ("🌙", "bulan"),
        ("🐟", "ikan"),
        ("🏠", "rumah"),
        ("🌵", "kaktus"),
        ("🍌", "pisang"),
        ("✈️", "pesawat"),
        ("🎸", "gitar"),
        ("🐘", "gajah"),
    ];
    let right = pictures.iter().find(|p| text.contains(&format!("gambar {} ", p.1))).unwrap().0;
    let all: Vec<_> = keys[..2].iter().flatten().collect();
    assert_eq!(all.len(), 6);
    let of = |yes: bool| all.iter().find(|b| (b.0 == right) == yes).unwrap().1.clone();
    (of(true), of(false))
}

/// Whether the last change of rights allows writing and staying.
fn free(s: &Server, user: i64) -> bool {
    let w = s.world.lock().unwrap();
    let last = w.banned.iter().rev().find(|b| b.0 == user);
    last.is_none_or(|b| !b.1.send_messages && !b.1.view_messages)
}

#[tokio::test]
async fn captcha_lets_people_in() {
    let s = with_captcha().await;
    s.app
        .store
        .set(
            "welcome",
            &grammers_session::types::PeerId::channel(GROUP).unwrap().to_string(),
            &serde_json::json!({"html": "Selamat datang {name}", "media": null}),
        )
        .unwrap();
    joins(&s, 10, BUDI);
    s.until("question", |w| w.shown.len() == 1).await;
    s.settle().await;
    assert!(!free(&s, BUDI));
    assert!(s.sent_to(GROUP).is_empty(), "greeted only afterwards");
    // What still arrives goes.
    s.full(in_group(11, BUDI, "promo"));
    s.until("removed", |w| w.deleted.contains(&11)).await;

    let (right, wrong) = choices(&s);
    assert!(right.len() <= 64);
    s.press(SARI, &right);
    s.until("not theirs", |w| w.toasts.iter().any(|t| t.contains("bukan untukmu"))).await;
    s.press(SARI, &format!("{}:ok", right.rsplit_once(':').unwrap().0));
    s.until("not an admin", |w| w.toasts.iter().any(|t| t.contains("hanya untuk admin"))).await;
    s.press(BUDI, &wrong);
    s.until("second try", |w| w.toasts.iter().any(|t| t.contains("Sisa kesempatan: 1"))).await;
    s.press(BUDI, &right);
    s.until("in", |w| w.toasts.iter().any(|t| t.contains("Terverifikasi"))).await;
    assert!(free(&s, BUDI));
    assert!(s.sent_to(GROUP)[0].contains("Selamat datang Budi"));
    assert_eq!(s.world.lock().unwrap().deleted.len(), 2, "the question is gone");
    s.full(in_group(12, BUDI, "halo semua"));
    s.settle().await;
    let w = s.world.lock().unwrap();
    assert!(!w.deleted.contains(&12) && w.shown.len() == 1);
}

#[tokio::test]
async fn captcha_removes_those_who_fail() {
    let s = with_captcha().await;
    joins(&s, 10, BUDI);
    s.until("question", |w| w.shown.len() == 1).await;
    s.settle().await;
    let (_, wrong) = choices(&s);
    s.press(BUDI, &wrong);
    s.until("first", |w| w.toasts.len() == 1).await;
    s.press(BUDI, &wrong);
    s.until("kicked", |w| w.banned.iter().any(|b| b.0 == BUDI && b.1.view_messages)).await;

    // Time is up for Sari. The bot was off for long when Budi's time ran out: asked again.
    joins(&s, 20, SARI);
    s.until("question", |w| w.shown.len() == 2).await;
    s.settle().await;
    let key = s.app.store.keys("captcha:wait")[0].clone();
    let shift = |by: i64| {
        let now =
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()
                as i64;
        s.app
            .store
            .update("captcha:wait", &key, |v: &mut serde_json::Value| {
                v["until"] = (now - by).into()
            })
            .unwrap();
    };
    shift(5000);
    crate::dispatch::tick(&s.app).await;
    s.until("asked again", |w| w.shown.len() == 3).await;
    s.settle().await;
    shift(5);
    crate::dispatch::tick(&s.app).await;
    s.until("kicked", |w| w.banned.iter().any(|b| b.0 == SARI && b.1.view_messages)).await;
    assert!(s.app.store.keys("captcha:wait").is_empty());
}

#[tokio::test]
async fn captcha_spares_others() {
    let s = with_captcha().await;
    s.world.lock().unwrap().admins = vec![SARI];
    // Added by an admin.
    s.world.lock().unwrap().joined.insert(BUDI, i32::MAX);
    s.service(10, SARI, MessageAction::ChatAddUser(MessageActionChatAddUser { users: vec![BUDI] }));
    s.settle().await;
    s.full(in_group(11, BUDI, "halo"));
    // A bot, and someone who has been here for long.
    joins(&s, 12, BOT);
    s.add_user(900, "Lama", false, false);
    s.world.lock().unwrap().joined.insert(900, 1);
    s.full(in_group(13, 900, "halo"));
    // Muted by an admin: joining again must not lift that.
    s.add_user(901, "Bandel", false, false);
    let mute = grammers_client::tl::types::ChatBannedRights { send_messages: true, ..rights() };
    s.world.lock().unwrap().banned.push((901, mute));
    joins(&s, 14, 901);
    s.settle().await;
    let w = s.world.lock().unwrap();
    assert!(w.shown.is_empty() && w.banned.len() == 1 && w.deleted.is_empty(), "{:?}", w.shown);
}

fn rights() -> grammers_client::tl::types::ChatBannedRights {
    use grammers_client::tl::Deserializable;
    grammers_client::tl::types::ChatBannedRights::from_bytes(&[0; 8]).unwrap()
}

#[tokio::test]
async fn captcha_works_without_join_messages_and_limits_raids() {
    let s = with_captcha().await;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()
        as i32;
    s.world.lock().unwrap().joined.insert(BUDI, now + 1);
    s.full(in_group(10, BUDI, "promo"));
    s.until("asked", |w| w.shown.len() == 1 && w.deleted.contains(&10)).await;
    for n in 0..8 {
        s.add_user(1000 + n, "Raid", false, false);
        joins(&s, 20 + n as i32, 1000 + n);
    }
    s.until("all muted", |w| w.banned.len() == 9).await;
    s.settle().await;
    assert_eq!(s.world.lock().unwrap().shown.len(), 5);
    in_group_command(&s, 40, ".captcha off").await;
    crate::dispatch::tick(&s.app).await;
    s.until("released", |w| w.banned.len() == 18).await;
    assert!(free(&s, BUDI) && free(&s, 1007));
}

#[tokio::test]
async fn packaged_scripts_reach_their_sites_only() {
    let s = start().await;
    let json = |v: serde_json::Value| serde_json::to_vec(&v).unwrap();
    let (address, log) = http(vec![
        ("api.aladhan.com/v1/timingsByCity/", 200, json(serde_json::json!({"data": {"timings":
            {"Imsak": "04:02", "Fajr": "04:12 (WIB)", "Sunrise": "05:30", "Dhuhr": "11:50", "Asr": "15:15", "Maghrib": "18:05", "Isha": "19:20"}}}))),
        ("api.github.com/repos/a/b", 200, json(serde_json::json!({"html_url": "https://github.com/a/b", "full_name": "a/b",
            "description": "x < y", "stargazers_count": 5, "forks_count": 1, "open_issues_count": 0, "language": null,
            "license": null, "pushed_at": "2026-12-31T00:00:00Z"}))),
        ("api.dictionaryapi.dev/api/v2/entries/en/rust", 200, json(serde_json::json!([{"word": "rust", "phonetic": "/ɹʌst/",
            "meanings": [{"partOfSpeech": "noun", "definitions": [{"definition": "Iron oxide."}]}]}]))),
        ("api.dictionaryapi.dev/", 404, json(serde_json::json!({"title": "No Definitions Found", "message": "tak ada"}))),
        ("api.jikan.moe/v4/anime", 200, json(serde_json::json!({"data": [{"url": "https://m/1", "title": "Frieren", "title_english": null,
            "genres": [{"name": "Adventure"}, {"name": "Drama"}], "type": "TV", "episodes": 28, "status": "Finished", "score": 9.3,
            "year": 2023, "synopsis": "S".repeat(600)}]}))),
    ]).await;
    *s.app.web.reroute.lock().unwrap() = Some(address);
    let t = command(&s, 1, ".paket azan gh kamus anime").await;
    assert!(t.contains("🌐 api.aladhan.com"), "{t}");
    let t = last_edit(&s, 2, ".azan bandung", "Subuh").await;
    assert!(t.contains("Subuh: 04:12\n") && t.contains("Isya: 19:20"), "{t}");
    let r = log.lock().unwrap()[0].clone();
    assert!(r.contains("city=bandung") && r.contains("method=20"), "{r}");
    assert!(command(&s, 3, ".azan").await.contains("Jadwal salat Bandung"));
    let t = last_edit(&s, 4, ".gh https://github.com/a/b", "a/b").await;
    assert!(t.contains("x < y") && t.contains("⭐ 5") && !t.contains("Lisensi"), "{t}");
    last_edit(&s, 5, ".kamus Rust", "1. Iron oxide.").await;
    last_edit(&s, 6, ".kamus zzz", "idak ada arti untuk").await;
    let t = last_edit(&s, 7, ".anime frieren", "Frieren").await;
    assert!(t.contains("Adventure, Drama") && t.contains("9.3") && t.contains("SSS…"), "{t}");

    // Other sites, plain HTTP and too many requests are refused.
    let n = log.lock().unwrap().len();
    for (id, body, want) in [
        (10, "http_text(\"https://evil.com/\")", "tidak boleh membuka https://evil.com"),
        (11, "http_text(\"http://a.b/\")", "tidak boleh membuka http://a.b"),
        (12, "http_text(\"https://a.b:8443/\")", "tidak boleh membuka"),
        (13, "http_text(\"https://a.b@evil.com/\")", "tidak boleh membuka https://evil.com"),
    ] {
        s.app
            .scripts
            .install("nakal", &format!("//! x\n//! internet: a.b\nfn run(c) {{ {body} }}"))
            .unwrap();
        last_edit(&s, id, ".nakal", want).await;
    }
    assert_eq!(log.lock().unwrap().len(), n);
    s.app.scripts.install("banyak",
        "//! x\n//! internet: api.jikan.moe\nfn run(c) { for i in 0..20 { http_text(\"https://api.jikan.moe/v4/anime\"); } }").unwrap();
    last_edit(&s, 20, ".banyak", "maksimal 10").await;
    assert_eq!(log.lock().unwrap().len(), n + 10);
    last_edit(&s, 21, ".eval http_text(\"https://a.b\")", "skrip yang terpasang").await;
}

#[tokio::test]
async fn scripts_can_edit_and_be_cancelled() {
    let s = start().await;
    command(&s, 1, ".paket ketik").await;
    let from = edits(&s);
    s.full(message(2, ME, false, ".ketik abc"));
    s.until("typed", |w| w.edits.last().is_some_and(|e| e.ends_with("abc"))).await;
    let all: Vec<String> = s.world.lock().unwrap().edits[from..].to_vec();
    assert_eq!(all, ["a▌", "ab▌", "abc"].map(|t| format!("{MARK}{t}")));

    s.app
        .scripts
        .install(
            "lama",
            "//! x\nfn run(c) { edit(\"mulai\"); sleep(60000); edit(\"akhir\"); \"selesai\" }",
        )
        .unwrap();
    s.full(message(3, ME, false, ".lama"));
    s.until("started", |w| w.edits.last().is_some_and(|e| e.contains("mulai"))).await;
    assert!(command(&s, 4, ".cancel semua").await.contains("lama"));
    s.until("over", |_| s.app.tasks.list().is_empty()).await;
    s.settle().await;
    assert!(
        !s.world.lock().unwrap().edits.iter().any(|e| e.contains("akhir") || e.contains("selesai"))
    );
}

fn has(program: &str, arg: &str) -> bool {
    std::process::Command::new(program).arg(arg).output().is_ok()
}

/// With the real Poppler programs.
#[tokio::test]
async fn pdf_tools() {
    if !has("pdfinfo", "-v") {
        eprintln!("poppler missing, skipped");
        return;
    }
    let s = start().await;
    let name = |n: &str| {
        grammers_client::tl::types::DocumentAttributeFilename { file_name: n.into() }.into()
    };
    let last = |s: &Server| s.world.lock().unwrap().media.last().unwrap().bytes.clone();
    // Two pictures of an album make two pages.
    s.world.lock().unwrap().file = include_bytes!("../assets/test-ocr.png").to_vec();
    for id in [20, 21] {
        let mut m = message(id, ME, false, "");
        m.media = Some(document(id as i64, "image/png", 9, vec![]));
        m.grouped_id = Some(9);
        s.full(m);
    }
    s.full(replying(message(22, ME, false, ".pdf struk"), 20));
    s.until("pdf", |w| w.media.len() == 1).await;
    let made = last(&s);
    assert!(made.starts_with(b"%PDF-1.4"));
    assert!(format!("{:?}", s.world.lock().unwrap().media[0].attributes).contains("struk.pdf"));

    // All further documents have this content.
    s.world.lock().unwrap().file = made.clone();
    let mut m = message(30, ME, false, "");
    m.media = Some(document(30, "application/pdf", made.len(), vec![name("a.pdf")]));
    s.full(m);
    let run = |id: i32, text: &str| s.full(replying(message(id, ME, false, text), 30));
    run(31, ".pdf");
    s.until("info", |w| w.edits.last().is_some_and(|e| e.contains("Halaman: 2"))).await;
    run(32, ".pdf teks");
    s.until("no text", |w| w.edits.last().is_some_and(|e| e.contains("hasil pindaian"))).await;
    run(33, ".pdf foto 1-2");
    s.until("pictures", |w| w.media.len() == 3).await;
    {
        let w = s.world.lock().unwrap();
        assert!(w.media[2].photo);
        let img = image::load_from_memory(&w.media[2].bytes).unwrap();
        assert_eq!(img.width(), 2200, "the right way round and in proportion");
        assert!((img.height() as i32 - 660).abs() < 3);
        // White paper with a little ink, not black.
        let l = img.to_luma8();
        let mean = l.pixels().map(|p| p.0[0] as u64).sum::<u64>() / (l.width() * l.height()) as u64;
        assert!((200..255).contains(&mean), "{mean}");
    }
    run(34, ".pdf ambil 2,1,2");
    s.until("cut", |w| w.media.len() == 4).await;
    run(35, ".pdf ambil 3");
    s.until("no such page", |w| w.edits.last().is_some_and(|e| e.contains("punya 2 halaman")))
        .await;

    // The second PDF of the chat; the one of someone else's chat does not count.
    let mut m = message(36, ME, false, "");
    m.media = Some(document(36, "application/pdf", made.len(), vec![name("b.pdf")]));
    s.full(m);
    let mut m = message(37, BUDI, false, "");
    m.media = Some(document(37, "application/pdf", made.len(), vec![name("rahasia.pdf")]));
    s.full(m);
    run(38, ".pdf gabung");
    s.until("merged", |w| w.media.len() == 5).await;
    s.settle().await;
    let pages = |bytes: &[u8]| {
        let f = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(f.path(), bytes).unwrap();
        let o = std::process::Command::new("pdfinfo").arg(f.path()).output().unwrap();
        let o = String::from_utf8(o.stdout).unwrap();
        o.lines().find_map(|l| l.strip_prefix("Pages:")).unwrap().trim().parse::<u32>().unwrap()
    };
    let w = s.world.lock().unwrap();
    assert_eq!((pages(&w.media[3].bytes), pages(&w.media[4].bytes)), (3, 4));
    assert!(w.sent.last().unwrap().1.contains("1. a\n2. b"), "{:?}", w.sent.last());
}

/// With the real espeak-ng and ffmpeg.
#[tokio::test]
async fn text_becomes_a_voice_message() {
    use grammers_client::tl::enums::DocumentAttribute as A;
    if !has("espeak-ng", "--version") || !has("ffmpeg", "-version") {
        eprintln!("espeak-ng or ffmpeg missing, skipped");
        return;
    }
    let s = start().await;
    s.full(message(1, ME, false, "selamat pagi semuanya"));
    s.full(replying(message(2, ME, false, ".tts"), 1));
    s.until_slow("voice", |w| w.media.len() == 1).await;
    s.full(message(3, ME, false, ".tts -en -cowok good morning"));
    s.until_slow("second", |w| w.media.len() == 2).await;
    for m in &s.world.lock().unwrap().media {
        assert_eq!(m.mime, "audio/ogg");
        assert!(m.attributes.iter().any(|a| matches!(a, A::Audio(x) if x.voice && x.duration > 0)));
        assert!(m.bytes.starts_with(b"OggS"));
    }
    last_edit(&s, 4, ".tts -su wilujeng", "tidak punya bahasa su").await;
    last_edit(&s, 5, ".tts", "eksnya belum ada").await;
}

fn release(
    version: &str,
    file: &[u8],
    sha256: Option<String>,
) -> Vec<(&'static str, u16, Vec<u8>)> {
    use sha2::Digest;
    let hash = || sha2::Sha256::digest(file).iter().map(|b| format!("{b:02x}")).collect();
    let name = crate::update::asset().unwrap();
    let v = serde_json::json!({"tag_name": format!("v{version}"), "html_url": "https://github.com/inipew/ferrobot/releases/x",
        "body": "* **baru**\n* 1 < 2", "assets": [{"name": name, "size": file.len(),
        "digest": format!("sha256:{}", sha256.unwrap_or_else(hash)),
        "browser_download_url": format!("https://github.com/inipew/ferrobot/releases/download/v{version}/{name}")}]});
    vec![
        (
            "api.github.com/repos/inipew/ferrobot/releases/latest",
            200,
            serde_json::to_vec(&v).unwrap(),
        ),
        ("github.com/inipew/ferrobot/releases/download/", 200, file.to_vec()),
    ]
}

#[cfg(unix)]
#[tokio::test]
async fn updates_are_checked_and_installed() {
    let s = start().await;
    let exe = s.app.exe.clone();
    std::fs::write(&exe, "lama").unwrap();
    let serve = async |answers| *s.app.web.reroute.lock().unwrap() = Some(http(answers).await.0);
    let restarts = || s.control.lock().unwrap().try_recv().is_ok();
    let program = |v: &str| format!("#!/bin/sh\necho ferrobot {v}\n").into_bytes();

    serve(vec![]).await;
    last_edit(&s, 1, ".update", "elum ada rilis di github.com/inipew/ferrobot").await;
    serve(release(crate::update::VERSION, b"x", None)).await;
    last_edit(&s, 2, ".update", "Sudah versi terbaru").await;
    last_edit(&s, 3, ".update pasang", "Sudah versi terbaru: ").await;
    serve(release("99.0.0", &program("99.0.0"), None)).await;
    let t = last_edit(&s, 4, ".update", "Ada versi baru").await;
    assert!(t.contains("• baru\n• 1 < 2"), "{t}");

    // Damaged, not what it claims to be, or not made for this machine: nothing changes.
    serve(release("99.0.0", &program("99.0.0"), Some("00".into()))).await;
    last_edit(&s, 5, ".update pasang", "checksum").await;
    serve(release("99.0.0", &program("98.0.0"), None)).await;
    last_edit(&s, 6, ".update pasang", "ternyata versi 98.0.0").await;
    serve(release("99.0.0", b"\x7fELFrusak", None)).await;
    last_edit(&s, 7, ".update pasang", "tidak bisa dijalankan").await;
    assert_eq!(std::fs::read(&exe).unwrap(), b"lama");
    assert!(!crate::update::new(&exe).exists() && !restarts());
    last_edit(&s, 8, ".update balik", "idak ada versi sebelumnya").await;

    serve(release("99.0.0", &program("99.0.0"), None)).await;
    last_edit(&s, 9, ".update pasang", "→ 99.0.0, memulai ulang").await;
    s.until("restart", |_| restarts()).await;
    assert_eq!(std::fs::read(&exe).unwrap(), program("99.0.0"));
    assert_eq!(std::fs::read(crate::update::old(&exe)).unwrap(), b"lama");
    assert!(s.app.store.has("core", "restarted_from"));
    let t = crate::plugins::update::outcome(&s.app).unwrap().unwrap();
    assert!(t.contains("Ferrobot 99.0.0 aktif"), "{t}");
    assert_eq!(crate::plugins::update::outcome(&s.app).unwrap(), None);
}

#[tokio::test]
async fn new_versions_are_announced_once() {
    let s = start().await.with_helper().await;
    s.world.lock().unwrap().started = true;
    *s.app.web.reroute.lock().unwrap() = Some(http(release("99.0.0", b"x", None)).await.0);
    command(&s, 1, ".update kabari on").await;
    crate::dispatch::tick(&s.app).await;
    s.until("told", |w| w.told.iter().any(|t| t.0.contains("Ada versi baru"))).await;
    assert_eq!(s.world.lock().unwrap().told.last().unwrap().1[0][0].1, "update:99.0.0");
    s.settle().await;
    s.app.store.set("update", "next", &0).unwrap();
    crate::dispatch::tick(&s.app).await;
    s.settle().await;
    assert_eq!(s.world.lock().unwrap().told.len(), 1);
}

/// Over a real network every request takes its time, so they must not wait for each other
/// without need.
#[tokio::test]
async fn nothing_waits_without_need() {
    let s = start().await.with_helper().await;
    let feed = "<rss version=\"2.0\"><channel><title>Blog</title><item><title>A</title>\
                <guid>1</guid></item></channel></rss>";
    let (address, _) = http(vec![("contoh.com/feed", 200, feed.into())]).await;
    *s.app.web.reroute.lock().unwrap() = Some(address);
    s.settle().await;
    s.world.lock().unwrap().lag = std::time::Duration::from_millis(300);
    s.world.lock().unwrap().calls.clear();
    s.press(ME, "help:");
    s.until("pressed", |w| !w.changed.is_empty()).await;
    {
        let w = s.world.lock().unwrap();
        let at = |n: &str| w.calls.iter().find(|c| c.1.ends_with(n)).unwrap().0;
        let (answer, edit) = (at("setBotCallbackAnswer"), at("editInlineBotMessage"));
        let gap = answer.max(edit) - answer.min(edit);
        assert!(gap.as_millis() < 250, "{gap:?}");
        // The bot was looked up before anyone asked for a menu.
        assert!(!w.calls.iter().any(|c| c.1.ends_with("resolveUsername")));
    }
    // Quick work is not announced.
    let from = edits(&s);
    last_edit(&s, 1, ".rss https://contoh.com/feed", "Feed ditambahkan").await;
    assert_eq!(edits(&s), from + 1);
}
