//! A button-navigated dashboard for MyXL: home → quota, accounts, notifications, favourites and
//! the token schedule. Every screen is a message the buttons replace, so it works entirely
//! through `Answer::View`; only the QRIS image needs a command (it has to send a photo).

use std::sync::Arc;

use anyhow::{Context, Result};

use super::format;
use super::repo::{Db, now};
use super::{DEFAULT_REFRESH_HOURS, NS, http, make_confirm_view, refresh_accounts};
use crate::app::App;
use crate::ctx::Ctx;
use crate::plugin::{Answer, Press};
use crate::ui::{Button, Keyboard, Text, View, code, raw};
use crate::util::esc;

/// Opens the dashboard from the `.myxl` command.
pub async fn open(c: &Ctx) -> Result<()> {
    c.show(home(&c.app, super::masked(c))).await
}

fn back() -> Button {
    Button::call("🔙 Menu", "myxlm", "home")
}

fn home(app: &Arc<App>, mask: bool) -> View {
    let db = Db::new(&app.store);
    let Some(acc) = db.active() else {
        let t = Text::new()
            .title("📱 MyXL")
            .blank()
            .line(raw("<i>Belum ada akun. Login dulu:</i>"))
            .line(code(format!("{}myxl login <nomor>", app.config.prefix)));
        return View::new(t).keys(Keyboard::new().close());
    };
    let num = if mask { format::mask(&acc.msisdn) } else { acc.msisdn.clone() };
    let mut t = Text::new().title("📱 MyXL").blank().field("Akun aktif", code(&num));
    if !acc.alias.is_empty() {
        t = t.field("Alias", acc.alias.as_str());
    }
    if db.pending_qris(&acc.msisdn).is_some() {
        t = t.blank().line(raw(format!("⏳ <i>Ada QRIS aktif — lihat gambarnya: <code>{}myxl qris</code></i>", app.config.prefix)));
    }
    let keys = Keyboard::new()
        .row([Button::call("💰 Kuota & Pulsa", "myxlm", "kuota"), Button::call("🔔 Notifikasi", "myxlm", "notif")])
        .row([Button::call("👥 Akun", "myxlm", "accounts"), Button::call("⭐ Favorit", "myxlm", "saved")])
        .row([Button::call("🕒 Jadwal Token", "myxlm", "sched")])
        .close();
    View::new(t).keys(keys)
}

pub async fn press(p: &Press) -> Result<Answer> {
    if p.from != p.app.me.id {
        return Ok(Answer::Alert("Menu ini hanya untuk pemilik.".into()));
    }
    let (head, arg) = p.arg.split_once(':').unwrap_or((p.arg.as_str(), ""));
    match head {
        "home" => Ok(Answer::View(home(&p.app, false))),
        "kuota" => quota(p).await,
        "accounts" => Ok(Answer::View(accounts(&p.app))),
        "use" => {
            Db::new(&p.app.store).set_active(arg)?;
            Ok(Answer::View(accounts(&p.app)))
        }
        "notif" => notif(p).await,
        "notifread" => {
            mark_all_read(p).await;
            notif(p).await
        }
        "saved" => Ok(Answer::View(saved(&p.app))),
        "buy" => buy(p, arg).await,
        "sched" => Ok(Answer::View(sched(&p.app))),
        "schedtoggle" => {
            let on = !p.app.store.get::<bool>(NS, "maint_on").unwrap_or(false);
            p.app.store.set(NS, "maint_on", &on)?;
            if on {
                let h = p.app.store.get::<i64>(NS, "maint_interval").unwrap_or(DEFAULT_REFRESH_HOURS);
                p.app.store.set(NS, "maint_next", &(now() + h * 3600))?;
            }
            Ok(Answer::View(sched(&p.app)))
        }
        "schedrun" => {
            let (ok, fail) = refresh_accounts(&p.app).await;
            let mut v = sched(&p.app);
            v.html = format!("🔄 <b>Refresh selesai:</b> {ok} berhasil, {fail} gagal.\n\n{}", v.html);
            Ok(Answer::View(v))
        }
        _ => Ok(Answer::Toast("Tombol tidak dikenal.".into())),
    }
}

async fn quota(p: &Press) -> Result<Answer> {
    let db = Db::new(&p.app.store);
    let Some(mut acc) = db.active() else {
        return Ok(Answer::Toast("Tidak ada akun aktif.".into()));
    };
    let client = http(&p.app);
    let mut refreshed = false;
    let balance = client.balance(&mut acc, &mut refreshed).await;
    let quota = client.quota(&mut acc, &mut refreshed).await;
    super::persist_if_refreshed(&db, acc.clone(), refreshed);
    let text = format::quota_screen(&acc, balance.as_ref().map_err(|_| ()), quota.as_ref().map_err(|_| ()), false);
    let keys = Keyboard::new().row([Button::call("🔄 Muat ulang", "myxlm", "kuota"), back()]).close();
    Ok(Answer::View(View::html(text).keys(keys)))
}

fn accounts(app: &Arc<App>) -> View {
    let db = Db::new(&app.store);
    let list = db.list();
    let active = db.active_msisdn();
    let mut t = Text::new().title("👥 Akun MyXL").blank();
    if list.is_empty() {
        t = t.line(raw(format!("<i>Belum ada akun. <code>{}myxl login &lt;nomor&gt;</code></i>", app.config.prefix)));
        return View::new(t).keys(Keyboard::new().row([back()]));
    }
    let mut keys = Keyboard::new();
    for a in &list {
        let tag = if Some(&a.msisdn) == active.as_ref() { "🟢" } else { "▫️" };
        let label = if a.alias.is_empty() { a.msisdn.clone() } else { format!("{} ({})", a.msisdn, a.alias) };
        t = t.line(raw(format!("{tag} <code>{}</code>", esc(&label))));
        if Some(&a.msisdn) != active.as_ref() {
            keys = keys.row([Button::call(format!("➡️ Pakai {}", a.msisdn), "myxlm", format!("use:{}", a.msisdn))]);
        }
    }
    View::new(t).keys(keys.row([back()]))
}

async fn notif(p: &Press) -> Result<Answer> {
    let db = Db::new(&p.app.store);
    let Some(mut acc) = db.active() else {
        return Ok(Answer::Toast("Tidak ada akun aktif.".into()));
    };
    let mut refreshed = false;
    let items = http(&p.app).notifications(&mut acc, &mut refreshed).await;
    super::persist_if_refreshed(&db, acc, refreshed);
    let text = match &items {
        Ok(items) => format::notifications(items),
        Err(e) => format!("⚠️ Gagal memuat notifikasi: {}", esc(&format!("{e:#}"))),
    };
    let keys = Keyboard::new()
        .row([Button::call("📖 Tandai dibaca", "myxlm", "notifread"), Button::call("🔄 Muat ulang", "myxlm", "notif")])
        .row([back()]);
    Ok(Answer::View(View::html(text).keys(keys)))
}

async fn mark_all_read(p: &Press) {
    let db = Db::new(&p.app.store);
    let Some(mut acc) = db.active() else { return };
    let client = http(&p.app);
    let mut refreshed = false;
    if let Ok(items) = client.notifications(&mut acc, &mut refreshed).await {
        client.read_all_notifications(&mut acc, &items, &mut refreshed).await;
    }
    super::persist_if_refreshed(&db, acc, refreshed);
}

fn saved(app: &Arc<App>) -> View {
    let db = Db::new(&app.store);
    let Some(acc) = db.active() else {
        return View::html("<i>Tidak ada akun aktif.</i>").keys(Keyboard::new().row([back()]));
    };
    let list = db.saved(&acc.msisdn);
    if list.is_empty() {
        let t = Text::new()
            .title("⭐ Favorit")
            .blank()
            .line(raw(format!("<i>Belum ada. Simpan: <code>{}myxl saved add &lt;kode&gt;</code></i>", app.config.prefix)));
        return View::new(t).keys(Keyboard::new().row([back()]));
    }
    let mut t = Text::new().title("⭐ Paket Favorit").blank();
    let mut keys = Keyboard::new();
    for (i, pkg) in list.iter().enumerate() {
        t = t.line(raw(format!("{}. <b>{}</b> — <code>Rp {}</code>", i + 1, esc(&pkg.name), format::rupiah(pkg.price))));
        keys = keys.row([Button::call(format!("🛒 {}", pkg.name), "myxlm", format!("buy:{i}"))]);
    }
    t = t.blank().line(raw("<i>Tekan untuk beli via pulsa; konfirmasi muncul sebelum ditagih.</i>"));
    View::new(t).keys(keys.row([back()]))
}

async fn buy(p: &Press, arg: &str) -> Result<Answer> {
    let db = Db::new(&p.app.store);
    let acc = db.active().context("tidak ada akun aktif")?;
    let idx: usize = arg.parse().context("indeks tidak valid")?;
    let list = db.saved(&acc.msisdn);
    let pkg = list.get(idx).context("paket favorit tidak ditemukan")?;
    let view = make_confirm_view(&p.app, &acc.msisdn, &pkg.option_code, "balance".into(), None, acc.msisdn.clone(), false).await?;
    Ok(Answer::View(view))
}

fn sched(app: &Arc<App>) -> View {
    let s = &app.store;
    let on = s.get::<bool>(NS, "maint_on").unwrap_or(false);
    let h = s.get::<i64>(NS, "maint_interval").unwrap_or(DEFAULT_REFRESH_HOURS);
    let next = s.get::<i64>(NS, "maint_next").unwrap_or(0);
    let when = if on && next > now() { format!("± {} menit lagi", (next - now()) / 60) } else { "-".into() };
    let t = Text::new()
        .title("🕒 Jadwal Refresh Token")
        .blank()
        .switch("Aktif", on)
        .field("Interval", format!("{h} jam"))
        .field("Berikutnya", when)
        .blank()
        .line(raw(format!("<i>Ubah interval: <code>{}myxl schedule interval &lt;jam&gt;</code></i>", app.config.prefix)));
    let toggle = if on { "⏸ Matikan" } else { "▶️ Aktifkan" };
    let keys = Keyboard::new()
        .row([Button::call(toggle, "myxlm", "schedtoggle"), Button::call("🔄 Jalankan", "myxlm", "schedrun")])
        .row([back()]);
    View::new(t).keys(keys)
}
