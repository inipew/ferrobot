//! MyXL: manage XL prepaid numbers over the same API the official app uses — log in by OTP, read
//! balance and quota, browse and buy packages (pulsa, e-wallet, QRIS, decoy), and keep the login
//! token fresh on a schedule. Owner only: it holds full account access and spends real money.

pub mod client;
pub mod crypto;
mod format;
mod menu;
mod repo;
mod types;

use std::sync::{Arc, OnceLock};

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use grammers_client::message::InputMessage;
use grammers_session::types::{PeerKind, PeerRef};

use crate::app::App;
use crate::ctx::{Ctx, split_first};
use crate::plugin::{ActionFn, Answer, Command, Plugin, Press};
use crate::tasks::Single;
use crate::ui::{Button, CLOSE, Keyboard, Text, View, code, raw};
use crate::util::{Turns, esc};
use crate::{action, cmd};

use client::{Client, normalize_msisdn};
use repo::{Db, now};
use types::*;

const NS: &str = "myxl";
/// Default hours between scheduled token refreshes.
const DEFAULT_REFRESH_HOURS: i64 = 6;
/// Seconds between quota-low checks.
const ALERT_EVERY: i64 = 30 * 60;
/// Warn when remaining data drops below this many MB.
const DEFAULT_ALERT_MB: i64 = 1024;
const ALERT_NS: &str = "myxl:alert";

/// The one HTTP client, built on first use from the configured web proxy.
fn http(app: &App) -> &'static Client {
    static C: OnceLock<Client> = OnceLock::new();
    C.get_or_init(|| {
        Client::new(app.config.web_proxy.as_deref())
            .or_else(|_| Client::new(None))
            .expect("build myxl http client")
    })
}

/// One token refresh per number at a time.
fn refresh_lock() -> &'static Turns<String> {
    static L: OnceLock<Turns<String>> = OnceLock::new();
    L.get_or_init(Turns::default)
}

#[derive(Default)]
pub struct MyXl {
    job: Single,
    alert_job: Single,
}

fn masked(c: &Ctx) -> bool {
    c.msg.peer_id().kind() != PeerKind::User
}

/// Saves an account back after a call that may have refreshed its token.
fn persist_if_refreshed(db: &Db, acc: Account, refreshed: bool) {
    if refreshed {
        let _ = db.save(acc, false);
    }
}

#[async_trait]
impl Plugin for MyXl {
    fn name(&self) -> &'static str {
        "myxl"
    }

    fn commands(&self) -> Vec<Command> {
        vec![
            cmd!(Owner, ["myxl", "xlcli"], "[login|otp|refresh|schedule|accounts|use|alias|status|del|kuota|family|paket|saved|buy|qris]",
                "Kelola akun MyXL: login, cek kuota, cari dan beli paket. Ketik .myxl untuk menu",
                handle_myxl),
            cmd!(Owner, ["kuota", "myquota", "xl"], "[nomor/alias]", "Cek pulsa dan kuota MyXL", handle_kuota),
            cmd!(Owner, ["beli", "mybuy"], "<option_code> [metode] [harga] [nomor]", "Beli paket MyXL", handle_beli),
        ]
    }

    fn actions(&self) -> Vec<(&'static str, ActionFn)> {
        vec![action!("myxlbuy", press_confirm), action!("myxlq", press_quota), action!("myxlm", menu::press)]
    }

    async fn on_tick(&self, app: &Arc<App>) -> Result<()> {
        // Quota alerts run on their own clock, even when scheduled token refresh is off.
        self.maybe_alert(app);
        if let Some(cfg) = scheduled(&app.store)
            && now() >= cfg.next_at
        {
            // Push the next run forward first, so a slow round cannot pile up.
            let _ = app.store.set(NS, "maint_next", &(now() + cfg.interval_hours * 3600));
            let app2 = app.clone();
            self.job.start("myxl refresh token", async move { refresh_all(&app2).await });
        }
        Ok(())
    }
}

impl MyXl {
    /// Fires the quota-low check when it is due, on its own background job.
    fn maybe_alert(&self, app: &Arc<App>) {
        if !app.store.get::<bool>(NS, "alert_on").unwrap_or(false) {
            return;
        }
        if now() < app.store.get::<i64>(NS, "alert_next").unwrap_or(0) {
            return;
        }
        let _ = app.store.set(NS, "alert_next", &(now() + ALERT_EVERY));
        let app = app.clone();
        self.alert_job.start("myxl quota alert", async move { check_alerts(&app).await });
    }
}

// --- command dispatch ---

async fn handle_myxl(c: &Ctx) -> Result<()> {
    let (sub, rest) = split_first(&c.args);
    let args: Vec<&str> = rest.split_whitespace().collect();
    match sub.to_lowercase().as_str() {
        "" | "menu" => menu::open(c).await,
        "help" => help(c).await,
        "notif" | "notifications" => notif(c, &args).await,
        "login" => login(c, &args).await,
        "otp" => otp(c, &args).await,
        "refresh" => refresh_token(c, &args).await,
        "schedule" | "jadwal" => schedule(c, &args).await,
        "alert" | "alerts" | "peringatan" => alert_cmd(c, &args).await,
        "accounts" | "list" => accounts(c).await,
        "use" | "switch" => use_account(c, &args).await,
        "alias" => set_alias(c, &args).await,
        "status" | "info" => status(c).await,
        "del" | "delete" | "rm" => delete_account(c, &args).await,
        "kuota" | "quota" | "balance" => show_quota(c, &args).await,
        "family" | "cari" => search_family(c, &args).await,
        "paket" | "package" | "detail" => package_detail(c, &args).await,
        "saved" | "bookmark" => saved(c, &args).await,
        "buy" | "beli" => buy(c, &args).await,
        "qris" | "pending" => pending_qris(c, &args).await,
        other => {
            c.say(format!("Subperintah <code>{}</code> tidak dikenal. Ketik <code>{}myxl</code>.", esc(other), c.app.config.prefix))
                .await
        }
    }
}

async fn handle_kuota(c: &Ctx) -> Result<()> {
    let args: Vec<&str> = c.args.split_whitespace().collect();
    show_quota(c, &args).await
}

async fn handle_beli(c: &Ctx) -> Result<()> {
    let args: Vec<&str> = c.args.split_whitespace().collect();
    buy(c, &args).await
}

async fn help(c: &Ctx) -> Result<()> {
    let p = c.app.config.prefix;
    let text = Text::new()
        .title("📱 MyXL")
        .blank()
        .line(raw(format!("• <code>{p}myxl login &lt;nomor&gt;</code> — minta OTP SMS")))
        .line(raw(format!("• <code>{p}myxl otp &lt;nomor&gt; &lt;kode&gt;</code> — verifikasi & simpan")))
        .line(raw(format!("• <code>{p}kuota</code> — cek pulsa & kuota")))
        .line(raw(format!("• <code>{p}myxl accounts</code> / <code>use</code> / <code>alias</code> / <code>del</code>")))
        .line(raw(format!("• <code>{p}myxl refresh</code> — perbarui token")))
        .line(raw(format!("• <code>{p}myxl schedule on|off|status|interval &lt;jam&gt;</code>")))
        .line(raw(format!("• <code>{p}myxl alert on|off|here|threshold &lt;gb&gt;|status</code>")))
        .line(raw(format!("• <code>{p}myxl family &lt;family_code&gt;</code> — cari paket")))
        .line(raw(format!("• <code>{p}myxl paket &lt;option_code&gt;</code> — detail")))
        .line(raw(format!("• <code>{p}myxl saved [list|add|del|buy]</code> — favorit")))
        .line(raw(format!("• <code>{p}myxl buy &lt;kode&gt; [metode] [harga] [nomor]</code>")))
        .line(raw(format!("• <code>{p}myxl qris [cancel]</code> — QRIS aktif")));
    c.show(text).await
}

async fn login(c: &Ctx, args: &[&str]) -> Result<()> {
    let Some(raw_num) = args.first() else {
        return c.say(format!("Format: <code>{}myxl login &lt;nomor&gt;</code>", c.app.config.prefix)).await;
    };
    let msisdn = normalize_msisdn(raw_num)?;
    c.say(format!("Mengirim OTP ke <code>{}</code>…", esc(&msisdn))).await?;
    let sub_id = http(&c.app).request_otp(&msisdn).await?;
    let db = Db::new(&c.app.store);
    let mut acc = db.get(&msisdn).unwrap_or(Account { msisdn: msisdn.clone(), ..Default::default() });
    if !sub_id.is_empty() {
        acc.subscriber_id = sub_id;
    }
    db.save(acc, false)?;
    c.say(format!(
        "✅ <b>OTP dikirim via SMS</b> ke <code>{m}</code>.\nMasukkan: <code>{p}myxl otp {m} &lt;kode&gt;</code>",
        m = esc(&msisdn), p = c.app.config.prefix
    ))
    .await
}

async fn otp(c: &Ctx, args: &[&str]) -> Result<()> {
    if args.len() < 2 {
        return c.say(format!("Format: <code>{}myxl otp &lt;nomor&gt; &lt;kode&gt;</code>", c.app.config.prefix)).await;
    }
    let msisdn = normalize_msisdn(args[0])?;
    c.say(format!("Memverifikasi OTP untuk <code>{}</code>…", esc(&msisdn))).await?;
    let tokens = http(&c.app).submit_otp(&msisdn, args[1]).await?;
    let db = Db::new(&c.app.store);
    let mut acc = db.get(&msisdn).unwrap_or(Account { msisdn: msisdn.clone(), ..Default::default() });
    acc.access_token = tokens.access_token;
    acc.id_token = tokens.id_token;
    acc.refresh_token = tokens.refresh_token;
    acc.token_expires_at = now() + if tokens.expires_in > 0 { tokens.expires_in } else { 3600 };
    db.save(acc, true)?;
    c.say(format!(
        "✅ <b>Login berhasil!</b>\nNomor <code>{m}</code> tersimpan dan jadi akun aktif.\nCek: <code>{p}kuota</code>",
        m = esc(&msisdn), p = c.app.config.prefix
    ))
    .await
}

async fn refresh_token(c: &Ctx, args: &[&str]) -> Result<()> {
    let db = Db::new(&c.app.store);
    let mut acc = pick_account(&db, args)?;
    c.say(format!("Memperbarui token untuk <code>{}</code>…", esc(&format::mask(&acc.msisdn)))).await?;
    let _turn = refresh_lock().wait(acc.msisdn.clone()).await;
    http(&c.app).refresh(&mut acc).await?;
    db.save(acc, false)?;
    c.say("✅ Token diperbarui dan disimpan.").await
}

async fn accounts(c: &Ctx) -> Result<()> {
    let db = Db::new(&c.app.store);
    let list = db.list();
    if list.is_empty() {
        return c.say(format!("<i>Belum ada akun. <code>{}myxl login &lt;nomor&gt;</code></i>", c.app.config.prefix)).await;
    }
    let active = db.active_msisdn();
    let mut t = Text::new().title("📱 Akun MyXL").blank();
    for (i, a) in list.iter().enumerate() {
        let tag = if Some(&a.msisdn) == active.as_ref() { "🟢 [AKTIF]" } else { "▫️" };
        let num = if masked(c) { format::mask(&a.msisdn) } else { a.msisdn.clone() };
        let alias = if a.alias.is_empty() { String::new() } else { format!(" (<i>{}</i>)", esc(&a.alias)) };
        t = t.line(raw(format!("{}. {tag} <code>{}</code>{alias}", i + 1, esc(&num))));
    }
    c.show(t).await
}

async fn use_account(c: &Ctx, args: &[&str]) -> Result<()> {
    let Some(target) = args.first() else {
        return c.say("Masukkan nomor/alias. Contoh: <code>.myxl use Utama</code>").await;
    };
    Db::new(&c.app.store).set_active(target)?;
    c.say(format!("✅ Akun aktif: <code>{}</code>.", esc(target))).await
}

async fn set_alias(c: &Ctx, args: &[&str]) -> Result<()> {
    if args.len() < 2 {
        return c.say("Format: <code>.myxl alias &lt;nomor&gt; &lt;alias&gt;</code>").await;
    }
    let alias = args[1..].join(" ");
    if alias.chars().count() > 24 || alias.chars().any(|ch| ch.is_control()) {
        bail!("alias maksimal 24 karakter, tanpa karakter kontrol");
    }
    Db::new(&c.app.store).set_alias(args[0], &alias)?;
    c.say(format!("✅ Alias <code>{}</code> → <b>{}</b>.", esc(args[0]), esc(&alias))).await
}

async fn status(c: &Ctx) -> Result<()> {
    let db = Db::new(&c.app.store);
    let Some(acc) = db.active() else {
        return c.say("Tidak ada akun aktif. Login dulu.").await;
    };
    let num = if masked(c) { format::mask(&acc.msisdn) } else { acc.msisdn.clone() };
    let token = if acc.authenticated() { "🟢 Terautentikasi" } else { "🔴 Belum login" };
    let mut t = Text::new()
        .title("ℹ️ Status Akun MyXL")
        .blank()
        .field("Nomor", code(&num))
        .when(!acc.alias.is_empty(), |t| t.field("Alias", acc.alias.as_str()))
        .line(format!("Sesi: {token}"));
    if acc.token_expires_at > 0 {
        let left = acc.token_expires_at - now();
        let when = if left > 0 { format!("± {} menit lagi", left / 60) } else { "kedaluwarsa".into() };
        t = t.line(format!("Token: {when}"));
    }
    c.show(t).await
}

async fn delete_account(c: &Ctx, args: &[&str]) -> Result<()> {
    let Some(target) = args.first() else {
        return c.say("Masukkan nomor/alias. Contoh: <code>.myxl del 0819…</code>").await;
    };
    if Db::new(&c.app.store).delete(target)? {
        c.say(format!("🗑 Akun <code>{}</code> dihapus.", esc(target))).await
    } else {
        c.say("Akun tidak ditemukan.").await
    }
}

async fn show_quota(c: &Ctx, args: &[&str]) -> Result<()> {
    let db = Db::new(&c.app.store);
    let acc = match args.first() {
        Some(t) => db.get(&normalize_msisdn(t).unwrap_or_else(|_| t.to_string())),
        None => db.active(),
    };
    let Some(mut acc) = acc else {
        return c.say(format!("Tidak ada akun aktif. <code>{}myxl login &lt;nomor&gt;</code>", c.app.config.prefix)).await;
    };
    if !acc.authenticated() {
        return c.say(format!("Akun <code>{}</code> belum login.", esc(&acc.msisdn))).await;
    }
    c.say(format!("Mengambil kuota <code>{}</code>…", esc(&format::mask(&acc.msisdn)))).await?;
    let mut refreshed = false;
    let client = http(&c.app);
    let balance = client.balance(&mut acc, &mut refreshed).await;
    let quota = client.quota(&mut acc, &mut refreshed).await;
    persist_if_refreshed(&db, acc.clone(), refreshed);
    if balance.is_err() && quota.is_err() {
        bail!("gagal mengambil pulsa dan kuota MyXL");
    }
    let text = format::quota_screen(&acc, balance.as_ref().map_err(|_| ()), quota.as_ref().map_err(|_| ()), masked(c));
    let kb = Keyboard::new().row([Button::call("🔄 Muat ulang", "myxlq", &acc.msisdn)]).close();
    c.show(View::html(text).keys(kb)).await
}

async fn search_family(c: &Ctx, args: &[&str]) -> Result<()> {
    let Some(code) = args.first() else {
        return c.say("Format: <code>.myxl family &lt;family_code&gt;</code>").await;
    };
    let db = Db::new(&c.app.store);
    let mut acc = db.active().context("tidak ada akun aktif")?;
    c.say(format!("Mencari paket family <code>{}</code>…", esc(code))).await?;
    let mut refreshed = false;
    let res = http(&c.app).packages_by_family(&mut acc, code, &mut refreshed).await;
    persist_if_refreshed(&db, acc, refreshed);
    c.show(View::html(format::family(&res?))).await
}

async fn package_detail(c: &Ctx, args: &[&str]) -> Result<()> {
    let Some(pkg) = args.first() else {
        return c.say("Format: <code>.myxl paket &lt;option_code&gt;</code>").await;
    };
    let db = Db::new(&c.app.store);
    let mut acc = db.active().context("tidak ada akun aktif")?;
    c.say(format!("Memuat paket <code>{}</code>…", esc(pkg))).await?;
    let mut refreshed = false;
    let d = http(&c.app).package_details(&mut acc, pkg, &mut refreshed).await;
    persist_if_refreshed(&db, acc, refreshed);
    c.show(View::html(format::package_details(c.app.config.prefix, &d?))).await
}

async fn saved(c: &Ctx, args: &[&str]) -> Result<()> {
    let db = Db::new(&c.app.store);
    let acc = db.active().context("tidak ada akun aktif")?;
    match args.first().copied().unwrap_or("list") {
        "add" | "save" => {
            let Some(pkg) = args.get(1) else {
                return c.say("Format: <code>.myxl saved add &lt;option_code&gt; [nama] [harga]</code>").await;
            };
            let mut acc2 = acc.clone();
            let mut refreshed = false;
            let (mut name, mut price, mut family) = (pkg.to_string(), 0i64, String::new());
            if let Ok(d) = http(&c.app).package_details(&mut acc2, pkg, &mut refreshed).await
                && let Some(opt) = d.package_option
            {
                name = opt.name;
                price = opt.price as i64;
                family = d.package_family.name;
            }
            persist_if_refreshed(&db, acc2, refreshed);
            if let Some(n) = args.get(2) {
                name = n.to_string();
            }
            if let Some(pr) = args.get(3).and_then(|p| p.parse().ok()) {
                price = pr;
            }
            db.save_package(&SavedPackage {
                msisdn: acc.msisdn.clone(),
                option_code: pkg.to_string(),
                name: name.clone(),
                price,
                family_code: family,
            })?;
            c.say(format!("✅ <b>{}</b> (<code>{}</code>) disimpan.", esc(&name), esc(pkg))).await
        }
        "del" | "delete" | "rm" => {
            let Some(pkg) = args.get(1) else {
                return c.say("Format: <code>.myxl saved del &lt;option_code&gt;</code>").await;
            };
            db.delete_package(&acc.msisdn, pkg)?;
            c.say(format!("🗑 <code>{}</code> dihapus dari favorit.", esc(pkg))).await
        }
        "buy" | "beli" => buy(c, &args[1..]).await,
        _ => c.show(View::html(format::saved(c.app.config.prefix, &db.saved(&acc.msisdn)))).await,
    }
}

async fn notif(c: &Ctx, args: &[&str]) -> Result<()> {
    let db = Db::new(&c.app.store);
    let mut acc = db.active().context("tidak ada akun aktif")?;
    if !acc.authenticated() {
        bail!("akun belum login");
    }
    c.say("Mengambil notifikasi…").await?;
    let client = http(&c.app);
    let mut refreshed = false;
    if matches!(args.first().map(|s| s.to_lowercase()).as_deref(), Some("read" | "baca")) {
        let items = client.notifications(&mut acc, &mut refreshed).await;
        let items = match items {
            Ok(i) => i,
            Err(e) => {
                persist_if_refreshed(&db, acc, refreshed);
                return Err(e);
            }
        };
        let (read, failed) = client.read_all_notifications(&mut acc, &items, &mut refreshed).await;
        persist_if_refreshed(&db, acc, refreshed);
        let extra = if failed > 0 { format!(", {failed} gagal") } else { String::new() };
        return c.say(format!("📖 {read} notifikasi ditandai dibaca{extra}.")).await;
    }
    let items = client.notifications(&mut acc, &mut refreshed).await;
    persist_if_refreshed(&db, acc, refreshed);
    let kb = Keyboard::new()
        .row([
            Button::call("📖 Tandai semua dibaca", "myxlm", "notifread"),
            Button::call("🔄 Muat ulang", "myxlm", "notif"),
        ])
        .close();
    c.show(View::html(format::notifications(&items?)).keys(kb)).await
}

// --- purchase ---

async fn buy(c: &Ctx, args: &[&str]) -> Result<()> {
    let Some(code) = args.first() else {
        return c
            .show(View::html(format!(
                "⚠️ Format: <code>{p}myxl buy &lt;option_code&gt; [metode] [harga] [nomor]</code>\n\n\
                 Metode: <code>pulsa</code> (default), <code>qris</code>, <code>gopay/ovo/dana/shopeepay</code>, \
                 <code>decoy_balance/decoy_qris/decoy_qris0</code>",
                p = c.app.config.prefix
            )))
            .await;
    };
    let db = Db::new(&c.app.store);
    let acc = db.active().context("tidak ada akun aktif")?;
    let option_code = code.to_string();

    let mut method = "balance".to_string();
    let mut overwrite: Option<i64> = None;
    let mut wallet = acc.msisdn.clone();
    for a in &args[1..] {
        let low = a.to_lowercase();
        if is_method(&low) {
            method = canonical_method(&low);
        } else if low.starts_with("08") || low.starts_with("628") || low.starts_with("+62") {
            if let Ok(clean) = normalize_msisdn(&low) {
                wallet = clean;
            }
        } else if let Ok(v) = low.parse::<i64>() {
            if v < 0 {
                bail!("nominal tidak boleh negatif");
            }
            overwrite = Some(v);
        }
    }

    c.say("Menyiapkan pembelian…").await?;
    let view = make_confirm_view(&c.app, &acc.msisdn, &option_code, method, overwrite, wallet, masked(c)).await?;
    c.show(view).await
}

/// Resolves the package, stores the pending intent, and returns the confirmation screen with its
/// Confirm/Cancel buttons. Shared by the `buy` command and the favourites menu.
async fn make_confirm_view(
    app: &Arc<App>,
    msisdn: &str,
    lookup_code: &str,
    method: String,
    overwrite: Option<i64>,
    wallet: String,
    mask: bool,
) -> Result<View> {
    let db = Db::new(&app.store);
    let mut acc = db.get(msisdn).context("akun tidak ditemukan")?;
    let mut refreshed = false;
    let details = http(app).package_details(&mut acc, lookup_code, &mut refreshed).await;
    persist_if_refreshed(&db, acc.clone(), refreshed);
    let details = details.context("gagal memuat detail paket")?;
    let opt = details.package_option.context("paket tidak ditemukan")?;
    if details.token_confirmation.is_empty() {
        bail!("token konfirmasi paket tidak tersedia");
    }
    let intent = PendingIntent {
        msisdn: acc.msisdn.clone(),
        option_code: opt.package_option_code.clone(),
        lookup_code: lookup_code.to_string(),
        method,
        wallet_number: wallet,
        quoted_price: opt.price as i64,
        overwrite,
        package_name: if opt.name.is_empty() { opt.package_option_code.clone() } else { opt.name.clone() },
        created_at: now(),
    };
    let id = crypto::uuid().replace('-', "").chars().take(16).collect::<String>();
    db.put_intent(&id, &intent)?;
    let kb = Keyboard::new().row([Button::call("✅ Konfirmasi", "myxlbuy", &id), Button::call("✖️ Batal", CLOSE, "")]);
    Ok(View::html(format::confirmation(&intent, mask)).keys(kb))
}

/// The owner pressed "Konfirmasi": re-check the price, reserve, and settle.
async fn press_confirm(p: &Press) -> Result<Answer> {
    if p.from != p.app.me.id {
        return Ok(Answer::Alert("Tombol ini hanya untuk pemilik.".into()));
    }
    let db = Db::new(&p.app.store);
    let Some(intent) = db.take_intent(&p.arg) else {
        return Ok(Answer::Toast("Konfirmasi ini sudah kedaluwarsa.".into()));
    };
    match execute_purchase(&p.app, &intent).await {
        Ok(text) => Ok(Answer::View(View::html(text))),
        Err(e) => Ok(Answer::View(View::html(format!("<b>❌ Gagal</b>\n{}", esc(&format!("{e:#}")))))),
    }
}

async fn execute_purchase(app: &Arc<App>, intent: &PendingIntent) -> Result<String> {
    let db = Db::new(&app.store);
    let client = http(app);
    let mut acc = db.get(&intent.msisdn).context("akun tidak ditemukan")?;
    let mut refreshed = false;

    // Fresh authority: resolve the package again right before charging.
    let details = client.package_details(&mut acc, &intent.lookup_code, &mut refreshed).await;
    persist_if_refreshed(&db, acc.clone(), refreshed);
    let details = details.context("gagal memuat ulang paket")?;
    let opt = details.package_option.context("paket tidak ditemukan")?;
    let token = details.token_confirmation;
    if token.is_empty() {
        bail!("token konfirmasi tidak tersedia");
    }
    let canonical = if opt.package_option_code.is_empty() { intent.option_code.clone() } else { opt.package_option_code.clone() };
    let price = opt.price as i64;
    if price != intent.quoted_price {
        bail!(
            "harga berubah (semula Rp {}, kini Rp {}). Ulangi .myxl buy.",
            format::rupiah(intent.quoted_price),
            format::rupiah(price)
        );
    }

    let idem = format!("{}:{}:{}", intent.msisdn, canonical, &token[..token.len().min(24)]);
    if !db.reserve_purchase(&idem, &intent.msisdn, &canonical)? {
        return Ok("<b>⏳ Pembelian serupa masih diproses atau baru saja berhasil.</b>".into());
    }

    let item = PurchaseItem {
        item_code: canonical.clone(),
        item_price: price,
        item_name: if opt.name.is_empty() { canonical.clone() } else { opt.name.clone() },
        tax: 0,
        token_confirmation: token,
    };
    let effective = intent.overwrite.unwrap_or(price);
    let mut refreshed = false;
    let result = settle(app, &mut acc, &item, intent, &mut refreshed).await;
    persist_if_refreshed(&db, acc.clone(), refreshed);
    let result = match result {
        Ok(r) => r,
        Err(e) => {
            let _ = db.finish_purchase(&idem, &intent.msisdn, &canonical, false);
            return Err(e);
        }
    };
    db.finish_purchase(&idem, &intent.msisdn, &canonical, result.is_success)?;

    if result.is_success && intent.method.contains("qris") && !result.qr_code.is_empty() {
        let _ = db.save_pending_qris(&PendingQris {
            transaction_code: result.transaction_code.clone(),
            msisdn: intent.msisdn.clone(),
            option_code: canonical.clone(),
            package_name: intent.package_name.clone(),
            price: effective,
            qr_code: result.qr_code.clone(),
            created_at: now(),
            expires_at: now() + 300,
        });
    }

    let mut text = format::purchase_result(&result, &intent.package_name, effective, &intent.method);
    if result.is_success && intent.method.contains("qris") {
        text.push_str(&format!("\n<i>Ambil gambar QR: <code>{}myxl qris</code></i>", app.config.prefix));
    }
    Ok(text)
}

async fn settle(
    app: &Arc<App>,
    acc: &mut Account,
    item: &PurchaseItem,
    intent: &PendingIntent,
    refreshed: &mut bool,
) -> Result<SettlementResult> {
    let client = http(app);
    let ow = intent.overwrite;
    match intent.method.as_str() {
        "balance" => client.settlement_balance(acc, item, ow, refreshed).await,
        "qris" => client.settlement_qris(acc, item, ow, refreshed).await,
        "gopay" | "ovo" | "dana" | "shopeepay" => {
            client.settlement_ewallet(acc, item, &intent.method.to_uppercase(), &intent.wallet_number, ow, refreshed).await
        }
        "decoy_balance" | "decoy_qris" | "decoy_qris0" => {
            let kind = intent.method.trim_start_matches("decoy_"); // balance | qris | qris0
            let decoy = resolve_decoy(app, acc, kind, refreshed).await?;
            let mut name = decoy.option_code.clone();
            if let Ok(d) = client.package_details(acc, &decoy.option_code, refreshed).await
                && let Some(o) = d.package_option
            {
                name = o.name;
            }
            let pay = if kind == "balance" { "balance" } else { "qris" };
            client.settlement_decoy(acc, item, &decoy, &name, pay, ow, refreshed).await
        }
        other => bail!("metode tidak didukung: {other}"),
    }
}

/// Reads a decoy config and refreshes its option code and confirmation token when stale.
async fn resolve_decoy(app: &Arc<App>, acc: &mut Account, kind: &str, refreshed: &mut bool) -> Result<DecoyConfig> {
    let db = Db::new(&app.store);
    let key = db.decoy_key(acc, kind);
    let mut decoy = db.decoy(&key).with_context(|| format!("konfigurasi decoy tidak ada: {key}"))?;
    let stale = decoy.option_code.is_empty() || decoy.token_confirmation.is_empty() || now() - decoy.last_fetched_at > 300;
    if stale {
        match http(app)
            .package_details_by_variant(acc, &decoy.family_code, &decoy.variant_code, decoy.order_no, refreshed)
            .await
        {
            Ok(d) => {
                if let Some(o) = d.package_option {
                    decoy.option_code = o.package_option_code;
                }
                decoy.token_confirmation = d.token_confirmation;
                decoy.last_fetched_at = now();
                let _ = db.save_decoy(&key, &decoy);
            }
            Err(e) if decoy.option_code.is_empty() => return Err(e),
            Err(_) => {} // use the stale cache
        }
    }
    Ok(decoy)
}

async fn pending_qris(c: &Ctx, args: &[&str]) -> Result<()> {
    let db = Db::new(&c.app.store);
    let acc = db.active().context("tidak ada akun aktif")?;
    if matches!(args.first().map(|s| s.to_lowercase()).as_deref(), Some("cancel" | "batal" | "del")) {
        return if db.delete_pending_qris(&acc.msisdn)? {
            c.say("✅ Tagihan QRIS tersimpan dihapus dari bot (tidak membatalkan di operator).").await
        } else {
            c.say("Tidak ada QRIS aktif untuk dibatalkan.").await
        };
    }
    let Some(p) = db.pending_qris(&acc.msisdn) else {
        return c.say("Tidak ada transaksi QRIS aktif. QRIS kedaluwarsa setelah 5 menit.").await;
    };
    let left = (p.expires_at - now()).max(0);
    let mut t = Text::new()
        .title("📱 QRIS Aktif")
        .blank()
        .field("Paket", p.package_name.as_str())
        .line(format!("Total: Rp {}", format::rupiah(p.price)))
        .line(format!("Sisa waktu: {}m {}s", left / 60, left % 60));
    if !p.transaction_code.is_empty() {
        t = t.field("ID Transaksi", code(&p.transaction_code));
    }
    c.show(t).await?;
    send_qr(c, &p.qr_code, &p.package_name, p.price).await
}

async fn send_qr(c: &Ctx, payload: &str, name: &str, price: i64) -> Result<()> {
    let data = payload.trim().to_string();
    if data.is_empty() {
        return Ok(());
    }
    let png = tokio::task::spawn_blocking(move || crate::draw::png(crate::draw::qr(&data)?)).await??;
    let up = crate::plugins::files::put(c, &png, "qris.png").await?;
    let caption = format!(
        "📱 <b>QRIS MyXL</b>\n<b>Paket:</b> {}\n<b>Nominal:</b> Rp {}\n<i>Scan dari aplikasi e-wallet / m-banking.</i>",
        esc(name),
        format::rupiah(price)
    );
    let msg = InputMessage::new().html(caption).photo(up).reply_to(c.anchor());
    c.app.client.send_message(c.chat().await?, msg).await?;
    Ok(())
}

async fn press_quota(p: &Press) -> Result<Answer> {
    if p.from != p.app.me.id {
        return Ok(Answer::Alert("Tombol ini hanya untuk pemilik.".into()));
    }
    let db = Db::new(&p.app.store);
    let Some(mut acc) = db.get(&p.arg) else {
        return Ok(Answer::Toast("Akun tidak ditemukan.".into()));
    };
    let client = http(&p.app);
    let mut refreshed = false;
    let balance = client.balance(&mut acc, &mut refreshed).await;
    let quota = client.quota(&mut acc, &mut refreshed).await;
    persist_if_refreshed(&db, acc.clone(), refreshed);
    let text = format::quota_screen(&acc, balance.as_ref().map_err(|_| ()), quota.as_ref().map_err(|_| ()), false);
    let kb = Keyboard::new().row([Button::call("🔄 Muat ulang", "myxlq", &acc.msisdn)]).close();
    Ok(Answer::View(View::html(text).keys(kb)))
}

// --- scheduled token refresh ---

struct Sched {
    interval_hours: i64,
    next_at: i64,
}

fn scheduled(store: &crate::store::Store) -> Option<Sched> {
    if !store.get::<bool>(NS, "maint_on").unwrap_or(false) {
        return None;
    }
    Some(Sched {
        interval_hours: store.get::<i64>(NS, "maint_interval").unwrap_or(DEFAULT_REFRESH_HOURS).max(1),
        next_at: store.get::<i64>(NS, "maint_next").unwrap_or(0),
    })
}

async fn schedule(c: &Ctx, args: &[&str]) -> Result<()> {
    let s = &c.app.store;
    match args.first().copied().unwrap_or("status") {
        "on" | "enable" => {
            s.set(NS, "maint_on", &true)?;
            let h = s.get::<i64>(NS, "maint_interval").unwrap_or(DEFAULT_REFRESH_HOURS);
            s.set(NS, "maint_next", &(now() + h * 3600))?;
        }
        "off" | "disable" => {
            s.set(NS, "maint_on", &false)?;
        }
        "interval" => {
            let h: i64 = args
                .get(1)
                .and_then(|v| v.parse().ok())
                .filter(|h| (1..=24).contains(h))
                .context("interval 1-24 jam")?;
            s.set(NS, "maint_interval", &h)?;
            if s.get::<bool>(NS, "maint_on").unwrap_or(false) {
                s.set(NS, "maint_next", &(now() + h * 3600))?;
            }
        }
        "run" => {
            c.say("Menyegarkan token semua akun…").await?;
            return run_refresh_now(c).await;
        }
        "status" => {}
        _ => bail!("pakai: schedule on|off|status|interval <jam>|run"),
    }
    let on = s.get::<bool>(NS, "maint_on").unwrap_or(false);
    let h = s.get::<i64>(NS, "maint_interval").unwrap_or(DEFAULT_REFRESH_HOURS);
    let next = s.get::<i64>(NS, "maint_next").unwrap_or(0);
    let when = if on && next > now() { format!("± {} menit lagi", (next - now()) / 60) } else { "-".into() };
    let t = Text::new()
        .title("🛠 Jadwal Refresh Token MyXL")
        .blank()
        .switch("Aktif", on)
        .field("Interval", format!("{h} jam"))
        .field("Berikutnya", when);
    c.show(t).await
}

async fn run_refresh_now(c: &Ctx) -> Result<()> {
    let (ok, fail) = refresh_accounts(&c.app).await;
    c.say(format!("🔄 Token diperbarui: {ok} berhasil, {fail} gagal.")).await
}

/// Refreshes the token of every logged-in account. Returns (ok, failed).
pub(super) async fn refresh_accounts(app: &Arc<App>) -> (usize, usize) {
    let db = Db::new(&app.store);
    let client = http(app);
    let (mut ok, mut fail) = (0, 0);
    for mut acc in db.list() {
        if !acc.authenticated() {
            continue;
        }
        let _turn = refresh_lock().wait(acc.msisdn.clone()).await;
        match client.refresh(&mut acc).await {
            Ok(()) => {
                let _ = db.save(acc, false);
                ok += 1;
            }
            Err(_) => fail += 1,
        }
    }
    (ok, fail)
}

async fn refresh_all(app: &Arc<App>) -> Result<()> {
    let db = Db::new(&app.store);
    let _ = db.prune_qris();
    let _ = db.prune_intents();
    refresh_accounts(app).await;
    Ok(())
}

async fn alert_cmd(c: &Ctx, args: &[&str]) -> Result<()> {
    let s = &c.app.store;
    match args.first().copied().unwrap_or("status") {
        "on" | "enable" => {
            s.set(NS, "alert_on", &true)?;
            s.set(NS, "alert_next", &now())?;
        }
        "off" | "disable" => {
            s.set(NS, "alert_on", &false)?;
        }
        "here" | "sini" => {
            let peer = c.chat().await?;
            s.set(NS, "alert_chat", &peer)?;
        }
        "log" => {
            s.remove(NS, "alert_chat")?;
        }
        "threshold" | "batas" => {
            let gb: f64 = args
                .get(1)
                .and_then(|v| v.parse().ok())
                .filter(|g: &f64| *g > 0.0 && *g <= 1000.0)
                .context("batas dalam GB, misalnya 1 atau 0.5")?;
            s.set(NS, "alert_threshold_mb", &((gb * 1024.0) as i64))?;
        }
        "test" | "cek" => {
            c.say("Mengecek kuota semua akun…").await?;
            check_alerts(&c.app).await?;
            return c.say("✅ Pengecekan selesai. Peringatan terkirim jika ada yang menipis.").await;
        }
        "status" => {}
        _ => bail!("pakai: alert on|off|here|log|threshold <gb>|status|test"),
    }
    let on = s.get::<bool>(NS, "alert_on").unwrap_or(false);
    let mb = s.get::<i64>(NS, "alert_threshold_mb").unwrap_or(DEFAULT_ALERT_MB);
    let to = if s.get::<PeerRef>(NS, "alert_chat").is_some() { "chat ini (khusus)" } else { "chat log" };
    let t = Text::new()
        .title("⚠️ Peringatan Kuota Menipis")
        .blank()
        .switch("Aktif", on)
        .field("Batas", format::bytes(mb as f64 * 1024.0 * 1024.0))
        .field("Dikirim ke", to)
        .field("Diperiksa", "tiap 30 menit")
        .blank()
        .line(raw(format!("<i>Atur tujuan: <code>{p}myxl alert here</code>. Atur batas: <code>{p}myxl alert threshold 2</code>.</i>", p = c.app.config.prefix)));
    c.show(t).await
}

/// Checks every account's data quota and warns once when it drops below the threshold.
async fn check_alerts(app: &Arc<App>) -> Result<()> {
    let db = Db::new(&app.store);
    let threshold_mb = app.store.get::<i64>(NS, "alert_threshold_mb").unwrap_or(DEFAULT_ALERT_MB);
    let threshold = threshold_mb as f64 * 1024.0 * 1024.0;
    let client = http(app);
    for mut acc in db.list() {
        if !acc.authenticated() {
            continue;
        }
        let mut refreshed = false;
        let quota = client.quota(&mut acc, &mut refreshed).await;
        persist_if_refreshed(&db, acc.clone(), refreshed);
        let Ok(q) = quota else { continue };
        let remaining: f64 = q
            .quotas
            .iter()
            .flat_map(|p| &p.benefits)
            .filter(|b| b.data_type.eq_ignore_ascii_case("DATA") || b.total > 1000.0)
            .map(|b| b.remaining)
            .sum();
        let low = remaining < threshold;
        let mut st: AlertState = app.store.get(ALERT_NS, &acc.msisdn).unwrap_or_default();
        if low && (!st.low || now() - st.last > 12 * 3600) {
            let text = format!(
                "⚠️ <b>Kuota MyXL menipis</b>
Nomor: <code>{}</code>
Sisa data: <b>{}</b> (batas {})",
                esc(&acc.msisdn),
                format::bytes(remaining),
                format::bytes(threshold)
            );
            send_alert(app, &text).await;
            st.last = now();
        }
        st.low = low;
        let _ = app.store.set(ALERT_NS, &acc.msisdn, &st);
    }
    Ok(())
}

async fn send_alert(app: &Arc<App>, text: &str) {
    if let Some(peer) = app.store.get::<PeerRef>(NS, "alert_chat")
        && app.send(peer, None, text, None).await.is_ok()
    {
        return;
    }
    let _ = app.log(text).await;
}

// --- method parsing ---

fn is_method(low: &str) -> bool {
    matches!(
        low.replace('-', "_").as_str(),
        "pulsa" | "balance" | "qris" | "qris0" | "gopay" | "ovo" | "dana" | "shopeepay"
            | "decoy_balance" | "decoy_pulsa" | "decoy_qris" | "decoy_qris0"
    )
}

fn canonical_method(low: &str) -> String {
    let m = low.replace('-', "_");
    match m.as_str() {
        "pulsa" => "balance".into(),
        "decoy_pulsa" => "decoy_balance".into(),
        other => other.into(),
    }
}

fn pick_account(db: &Db, args: &[&str]) -> Result<Account> {
    match args.first() {
        Some(t) => db.get(&normalize_msisdn(t).unwrap_or_else(|_| t.to_string())).context("akun tidak ditemukan"),
        None => db.active().context("tidak ada akun aktif"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn method_parsing() {
        assert!(is_method("pulsa") && is_method("decoy-qris0") && is_method("GOPAY".to_lowercase().as_str()));
        assert!(!is_method("randomword") && !is_method("12000"));
        assert_eq!(canonical_method("pulsa"), "balance");
        assert_eq!(canonical_method("decoy-pulsa"), "decoy_balance");
        assert_eq!(canonical_method("qris0"), "qris0");
    }
}
