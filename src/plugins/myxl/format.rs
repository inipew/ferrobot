//! Turns MyXL data into the HTML the bot shows: the quota visualizer with its progress bars, the
//! package lists, and the purchase result.

use super::types::*;
use crate::util::esc;

const BLOCKS: [&str; 8] = ["▏", "▎", "▍", "▌", "▋", "▊", "▉", "█"];

/// Human-readable data size.
pub fn bytes(n: f64) -> String {
    if n <= 0.0 || !n.is_finite() {
        return "0 B".into();
    }
    let (kb, mb, gb, tb) = (1024.0, 1024.0f64.powi(2), 1024.0f64.powi(3), 1024.0f64.powi(4));
    if n >= tb {
        format!("{:.2} TB", n / tb)
    } else if n >= gb {
        format!("{:.2} GB", n / gb)
    } else if n >= mb {
        format!("{:.2} MB", n / mb)
    } else if n >= kb {
        format!("{:.2} KB", n / kb)
    } else {
        format!("{n:.0} B")
    }
}

/// A sub-block-resolution progress bar, plus its percentage.
pub fn bar(remaining: f64, total: f64, width: usize) -> (String, String) {
    let width = width.clamp(1, 64);
    if total <= 0.0 || remaining <= 0.0 || !remaining.is_finite() || !total.is_finite() {
        return (format!("[{}]", "░".repeat(width)), "0.0%".into());
    }
    let clamped = remaining.clamp(0.0, total);
    let pct = clamped / total * 100.0;
    let fractions = ((pct / 100.0) * (width * 8) as f64).round() as usize;
    let mut full = fractions / 8;
    let rem = fractions % 8;
    let mut b = String::from("[");
    for _ in 0..full.min(width) {
        b.push('█');
    }
    if rem > 0 && full < width {
        b.push_str(BLOCKS[rem - 1]);
        full += 1;
    }
    if width > full {
        b.push_str(&"░".repeat(width - full));
    }
    b.push(']');
    (b, format!("{pct:.1}%"))
}

/// A grouped-thousands rupiah amount: `16543500` → `16.543.500`.
pub fn rupiah(amount: i64) -> String {
    let neg = amount < 0;
    let s = amount.unsigned_abs().to_string();
    let mut out = String::new();
    let n = s.len();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (n - i).is_multiple_of(3) {
            out.push('.');
        }
        out.push(c);
    }
    if neg { format!("-{out}") } else { out }
}

/// Masks the middle of a number: `6281912345678` → `6281****5678`.
pub fn mask(msisdn: &str) -> String {
    let s = msisdn.trim();
    if s.len() <= 7 {
        return s.into();
    }
    format!("{}****{}", &s[..4], &s[s.len() - 4..])
}

fn wib_time(epoch: f64) -> String {
    if epoch <= 0.0 || !epoch.is_finite() {
        return "N/A".into();
    }
    let secs = if epoch > 4_102_444_800.0 { epoch / 1000.0 } else { epoch } as i64;
    let Ok(ts) = jiff::Timestamp::from_second(secs) else { return "N/A".into() };
    let wib = ts.to_zoned(jiff::tz::TimeZone::fixed(jiff::tz::offset(7)));
    format!("{}", wib.strftime("%d %b %Y %H:%M WIB"))
}

fn num_display(msisdn: &str, masked: bool) -> String {
    if masked { mask(msisdn) } else { msisdn.into() }
}

/// The balance + active-quota screen.
pub fn quota_screen(
    acc: &Account,
    balance: Result<&BalanceData, ()>,
    quota: Result<&QuotaDetails, ()>,
    masked: bool,
) -> String {
    let mut b = String::new();
    b.push_str(&format!("📱 <b>MyXL Account:</b> <code>{}</code>", esc(&num_display(&acc.msisdn, masked))));
    if !acc.alias.is_empty() {
        b.push_str(&format!(" ({})", esc(&acc.alias)));
    }
    b.push('\n');

    match balance {
        Err(_) => b.push_str("⚠️ <b>Pulsa:</b> <i>gagal dimuat</i>\n"),
        Ok(bal) => {
            b.push_str(&format!("💰 <b>Pulsa:</b> <code>Rp {}</code>\n", rupiah(bal.remaining as i64)));
            if bal.expired_at > 0.0 {
                b.push_str(&format!("⏳ <b>Masa Aktif:</b> <code>{}</code>\n", wib_time(bal.expired_at)));
            }
        }
    }

    b.push('\n');
    match quota {
        Err(_) => b.push_str("⚠️ <b>Kuota:</b> <i>gagal dimuat</i>\n"),
        Ok(q) if q.quotas.is_empty() => b.push_str("<i>Tidak ada paket kuota aktif ditemukan.</i>\n"),
        Ok(q) => {
            b.push_str("📦 <b>Paket Aktif:</b>\n");
            for (i, pkg) in q.quotas.iter().enumerate() {
                let name = non_empty(&pkg.name, "Paket Internet");
                b.push_str(&format!("\n<b>{}. {}</b>\n", i + 1, esc(&name)));
                if pkg.expired_at > 0.0 {
                    b.push_str(&format!("   ⏳ <i>Berlaku s/d: {}</i>\n", wib_time(pkg.expired_at)));
                }
                let mut any = false;
                for ben in &pkg.benefits {
                    let bname = non_empty(&non_empty(&ben.name, &ben.data_type), "Kuota");
                    if ben.data_type.eq_ignore_ascii_case("DATA") || ben.total > 1000.0 {
                        let (bar_str, pct) = bar(ben.remaining, ben.total, 10);
                        b.push_str(&format!("   ▫️ <b>{}:</b>\n", esc(&bname)));
                        b.push_str(&format!("      <code>{bar_str} {pct}</code>\n"));
                        b.push_str(&format!("      <i>{} / {}</i>\n", bytes(ben.remaining), bytes(ben.total)));
                        any = true;
                    } else if ben.total > 0.0 {
                        b.push_str(&format!(
                            "   ▫️ <b>{}:</b> <code>{:.0} / {:.0} {}</code>\n",
                            esc(&bname), ben.remaining, ben.total, esc(&ben.data_type)
                        ));
                        any = true;
                    }
                }
                if !any {
                    b.push_str("   <i>Tidak ada rincian benefit.</i>\n");
                }
            }
        }
    }
    b
}

pub fn family(res: &PackageList) -> String {
    if res.package_variants.is_empty() {
        return "<i>Tidak ada paket ditemukan dalam family ini.</i>".into();
    }
    let mut b = format!("<b>📦 Family: {}</b>\n", esc(&res.package_family.name));
    if !res.package_family.package_family_code.is_empty() {
        b.push_str(&format!("<code>{}</code>\n\n", esc(&res.package_family.package_family_code)));
    }
    let mut idx = 1;
    for v in &res.package_variants {
        b.push_str(&format!("📁 <b>{}</b> (<code>{}</code>)\n", esc(&v.name), esc(&v.package_variant_code)));
        for opt in &v.package_options {
            b.push_str(&format!(
                "  {idx}. <b>{}</b> — <code>Rp {}</code>\n     Kode: <code>{}</code>\n",
                esc(&opt.name), rupiah(opt.price as i64), esc(&opt.package_option_code)
            ));
            idx += 1;
        }
        b.push('\n');
    }
    b.push_str("<i>Gunakan <code>.myxl paket &lt;kode&gt;</code> untuk melihat detail.</i>");
    b
}

pub fn package_details(prefix: char, d: &PackageDetails) -> String {
    let mut b = String::from("<b>📦 Detail Paket MyXL</b>\n\n");
    if !d.package_family.name.is_empty() {
        b.push_str(&format!("<b>Family:</b> {}\n", esc(&d.package_family.name)));
    }
    if let Some(opt) = &d.package_option {
        b.push_str(&format!("<b>Nama:</b> {}\n", esc(&opt.name)));
        b.push_str(&format!("<b>Harga Resmi:</b> Rp {}\n", rupiah(opt.price as i64)));
        b.push_str(&format!("<b>Option Code:</b> <code>{}</code>\n", esc(&opt.package_option_code)));
        if !d.token_confirmation.is_empty() {
            b.push_str("<b>Status Konfirmasi:</b> Tersedia\n");
        }
        b.push_str(&format!(
            "\n<i>Beli: <code>{prefix}myxl buy {} [pulsa/qris/gopay/ovo/dana/shopeepay] [harga]</code></i>",
            esc(&opt.package_option_code)
        ));
    }
    b
}

pub fn saved(prefix: char, pkgs: &[SavedPackage]) -> String {
    if pkgs.is_empty() {
        return format!(
            "<i>Belum ada paket tersimpan.\nGunakan <code>{prefix}myxl saved add &lt;option_code&gt;</code>.</i>"
        );
    }
    let mut b = format!("<b>📑 Paket Tersimpan ({})</b>\n\n", pkgs.len());
    for (i, p) in pkgs.iter().enumerate() {
        b.push_str(&format!("{}. <b>{}</b> — <code>Rp {}</code>\n", i + 1, esc(&p.name), rupiah(p.price)));
        b.push_str(&format!("   Kode: <code>{}</code>\n", esc(&p.option_code)));
    }
    b.push_str(&format!("\n<i>Beli: <code>{prefix}myxl saved buy &lt;kode&gt; [metode] [harga]</code></i>"));
    b
}

/// The confirmation the owner sees before a purchase runs.
pub fn confirmation(intent: &PendingIntent, masked: bool) -> String {
    let price = intent.overwrite.unwrap_or(intent.quoted_price);
    let mut b = String::from("🛒 <b>Konfirmasi Pembelian MyXL</b>\n\n");
    b.push_str(&format!("<b>Nomor:</b> <code>{}</code>\n", esc(&num_display(&intent.msisdn, masked))));
    b.push_str(&format!("<b>Paket:</b> {}\n", esc(&intent.package_name)));
    b.push_str(&format!("<b>Kode:</b> <code>{}</code>\n", esc(&intent.option_code)));
    b.push_str(&format!("<b>Metode:</b> <code>{}</code>\n", esc(&intent.method)));
    b.push_str(&format!("<b>Harga Resmi:</b> Rp {}\n", rupiah(intent.quoted_price)));
    if intent.overwrite.is_some() {
        b.push_str(&format!("<b>Harga Ditimpa:</b> Rp {}\n", rupiah(price)));
    }
    if intent.method.contains("gopay") || intent.method.contains("ovo") || intent.method.contains("dana") || intent.method.contains("shopeepay") {
        b.push_str(&format!("<b>Nomor E-Wallet:</b> <code>{}</code>\n", esc(&num_display(&intent.wallet_number, masked))));
    }
    b.push_str("\n<i>Tekan Konfirmasi untuk melanjutkan. Harga dicek ulang ke operator sebelum ditagih.</i>");
    b
}

pub fn purchase_result(res: &SettlementResult, name: &str, price: i64, method: &str) -> String {
    let pending_qris = res.is_success && method.to_lowercase().contains("qris");
    let mut b = String::new();
    if pending_qris {
        b.push_str("<b>⏳ Menunggu Pembayaran QRIS</b>\n\n");
    } else if res.is_success {
        b.push_str("<b>✅ Pembelian Berhasil</b>\n\n");
    } else {
        b.push_str(&format!("<b>❌ Pembelian Gagal: {}</b>\n\n", esc(&res.status)));
    }
    if !name.is_empty() {
        b.push_str(&format!("<b>Paket:</b> {}\n", esc(name)));
    }
    b.push_str(&format!("<b>Nominal:</b> Rp {}\n", rupiah(price)));
    b.push_str(&format!("<b>Metode:</b> <code>{}</code>\n", esc(method)));
    if !res.transaction_code.is_empty() {
        b.push_str(&format!("<b>ID Transaksi:</b> <code>{}</code>\n", esc(&res.transaction_code)));
    }
    if !res.message.is_empty() {
        b.push_str(&format!("<b>Pesan Operator:</b> {}\n", esc(&res.message)));
    }
    if !res.deeplink.is_empty() {
        b.push_str(&format!("\n🔗 <a href=\"{}\">Lanjutkan pembayaran</a>\n", esc(&res.deeplink)));
    }
    if pending_qris {
        b.push_str("\n<i>Tagihan ini tersimpan 5 menit di bot. Menghapusnya tidak membatalkan tagihan di operator.</i>\n");
    }
    b
}

fn non_empty(s: &str, fallback: &str) -> String {
    let s = s.trim();
    if s.is_empty() { fallback.into() } else { s.into() }
}


/// The notification inbox, newest entries first as the API returns them.
pub fn notifications(items: &[NotificationItem]) -> String {
    let unread = items.iter().filter(|i| !i.is_read).count();
    let mut b = String::from("🔔 <b>Notifikasi MyXL</b>\n");
    if items.is_empty() {
        b.push_str("\n<i>Tidak ada notifikasi.</i>\n");
    }
    for (i, item) in items.iter().take(15).enumerate() {
        let status = if item.is_read { "Dibaca" } else { "Belum dibaca" };
        b.push_str(&format!(
            "\n{}. <b>{}</b> — {status}\n🕐 {}\n{}\n",
            i + 1,
            esc(item.brief_message.trim()),
            esc(item.timestamp.trim()),
            esc(item.full_message.trim())
        ));
    }
    if items.len() > 15 {
        b.push_str("\n… item lain tidak ditampilkan");
    }
    b.push_str(&format!("\nTotal: {} · Belum dibaca: {unread}", items.len()));
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rupiah_groups() {
        assert_eq!(rupiah(16_543_500), "16.543.500");
        assert_eq!(rupiah(5000), "5.000");
        assert_eq!(rupiah(0), "0");
        assert_eq!(rupiah(-1500), "-1.500");
    }

    #[test]
    fn masking() {
        assert_eq!(mask("6281912345678"), "6281****5678");
        assert_eq!(mask("123"), "123");
    }

    #[test]
    fn human_bytes() {
        assert_eq!(bytes(0.0), "0 B");
        assert_eq!(bytes(1024.0), "1.00 KB");
        assert_eq!(bytes(1024.0 * 1024.0 * 3.0), "3.00 MB");
    }

    #[test]
    fn progress_bar() {
        let (b, pct) = bar(50.0, 100.0, 10);
        assert_eq!(pct, "50.0%");
        assert_eq!(b.chars().filter(|c| *c == '█').count(), 5);
        let (empty, pct0) = bar(0.0, 0.0, 10);
        assert!(empty.contains('░') && pct0 == "0.0%");
    }
}
