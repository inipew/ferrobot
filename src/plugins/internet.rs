use std::path::Path;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use grammers_client::media::Media;
use serde::Deserialize;

use super::files::{PROGRESS_EVERY, Part, fetch, progress};
use crate::cmd;
use crate::ctx::{Ctx, split_first};
use crate::plugin::{Command, Plugin};
use crate::ui::{Button, Keyboard, Text, View, truncate};
use crate::util::{esc, fmt_bytes, safe_file_name};
use crate::when::day_name;

const MAX_PASTE: usize = 1024 * 1024;
const MAX_FILE: u64 = 2 * 1024 * 1024 * 1024;
const WIKIS: [&str; 16] = [
    "id", "en", "ms", "jv", "su", "ar", "ja", "de", "fr", "es", "nl", "zh", "ko", "ru", "it", "pt",
];

pub struct Internet;

impl Plugin for Internet {
    fn name(&self) -> &'static str {
        "internet"
    }
    fn commands(&self) -> Vec<Command> {
        vec![
            cmd!(
                Sudo,
                ["cuaca", "weather"],
                "<kota>",
                "Tampilkan cuaca sekarang dan tiga hari ke depan",
                weather
            ),
            cmd!(
                Sudo,
                ["wiki"],
                "[bahasa] <judul>",
                "Tampilkan ringkasan artikel Wikipedia. Untuk bahasa lain, tulis kodenya dulu, misalnya `.wiki en rust`",
                wiki
            ),
            cmd!(
                Sudo,
                ["kurs"],
                "[jumlah] <dari> [ke]",
                "Ubah nilai uang ke mata uang lain, misalnya `.kurs 100 usd idr`",
                currency
            ),
            cmd!(
                Owner,
                ["paste"],
                "[teks]",
                "Unggah teks atau file teks yang dibalas ke paste.rs. Siapa pun yang punya link-nya bisa membacanya",
                paste
            ),
            cmd!(
                Owner,
                ["web"],
                "<url> [nama]",
                "Unduh file dari web ke folder downloads",
                download
            ),
        ]
    }
}

/// Without `results` if there is no such place.
#[derive(Deserialize)]
struct Places {
    #[serde(default)]
    results: Vec<Place>,
}

#[derive(Deserialize)]
struct Place {
    name: String,
    admin1: Option<String>,
    country: Option<String>,
    latitude: f64,
    longitude: f64,
}

/// Single values are `null` where the weather model has none.
#[derive(Deserialize)]
struct Forecast {
    current: Current,
    daily: Daily,
}

#[derive(Deserialize)]
struct Current {
    weather_code: Option<i64>,
    temperature_2m: Option<f64>,
    apparent_temperature: Option<f64>,
    relative_humidity_2m: Option<f64>,
    wind_speed_10m: Option<f64>,
}

/// One entry per day in each list.
#[derive(Deserialize)]
struct Daily {
    time: Vec<String>,
    weather_code: Vec<Option<i64>>,
    temperature_2m_min: Vec<Option<f64>>,
    temperature_2m_max: Vec<Option<f64>>,
    precipitation_probability_max: Vec<Option<f64>>,
}

/// Without `query` if nothing was found.
#[derive(Deserialize)]
struct Articles {
    #[serde(default)]
    query: Pages,
}

#[derive(Deserialize, Default)]
struct Pages {
    #[serde(default)]
    pages: Vec<Article>,
}

#[derive(Deserialize)]
struct Article {
    title: String,
    extract: Option<String>,
    fullurl: Option<String>,
}

#[derive(Deserialize)]
struct Rate {
    rate: Option<f64>,
    date: Option<String>,
}

/// Meaning of the WMO weather codes.
fn sky(code: Option<i64>) -> &'static str {
    let Some(code) = code else { return "🌡 Tidak diketahui" };
    match code {
        0 => "☀️ Cerah",
        1 => "🌤 Cerah berawan",
        2 => "⛅ Berawan sebagian",
        3 => "☁️ Mendung",
        45 | 48 => "🌫 Berkabut",
        51..=57 => "🌦 Gerimis",
        61 | 66 | 80 => "🌧 Hujan ringan",
        63 | 81 => "🌧 Hujan",
        65 | 67 | 82 => "🌧 Hujan lebat",
        71..=77 | 85 | 86 => "🌨 Salju",
        95..=99 => "⛈ Badai petir",
        _ => "🌡 Tidak diketahui",
    }
}

async fn weather(c: &Ctx) -> Result<()> {
    if c.args.is_empty() {
        bail!("kotanya belum ditulis. Contoh: `.cuaca bandung`");
    }
    let web = &c.app.web;
    let query = [("name", c.args.as_str()), ("count", "1"), ("language", "id")];
    let found: Places = web.json("https://geocoding-api.open-meteo.com/v1/search", &query).await?;
    let place = found.results.first();
    let place = place.with_context(|| format!("tidak ada tempat bernama {}", c.args))?;
    let (lat, lon) = (place.latitude.to_string(), place.longitude.to_string());
    let query = [
        ("latitude", lat.as_str()),
        ("longitude", &lon),
        (
            "current",
            "temperature_2m,relative_humidity_2m,apparent_temperature,weather_code,wind_speed_10m",
        ),
        (
            "daily",
            "weather_code,temperature_2m_max,temperature_2m_min,precipitation_probability_max",
        ),
        ("timezone", "auto"),
        ("forecast_days", "4"),
    ];
    let Forecast { current: now, daily } =
        web.json("https://api.open-meteo.com/v1/forecast", &query).await?;

    let parts = [Some(&place.name), place.admin1.as_ref(), place.country.as_ref()];
    let mut names: Vec<&str> =
        parts.into_iter().flatten().map(String::as_str).filter(|s| !s.is_empty()).collect();
    names.dedup();
    let n = |x: Option<f64>| x.map_or("?".into(), |n| format!("{n:.0}"));
    let mut text = Text::new()
        .title(names.join(", "))
        .line(sky(now.weather_code))
        .field(
            "Suhu",
            format!("{}°C, terasa {}°C", n(now.temperature_2m), n(now.apparent_temperature)),
        )
        .field("Kelembapan", format!("{}%", n(now.relative_humidity_2m)))
        .field("Angin", format!("{} km/jam", n(now.wind_speed_10m)))
        .blank();
    let at = |list: &[Option<f64>], i: usize| n(list.get(i).copied().flatten());
    // The first day is today.
    for (i, day) in daily.time.iter().enumerate().skip(1) {
        let d: jiff::civil::Date = day.parse().context("jawaban server tidak dikenali")?;
        text = text.line(format!(
            "{}: {} {}–{}°C, hujan {}%",
            day_name(d.weekday()),
            sky(daily.weather_code.get(i).copied().flatten()),
            at(&daily.temperature_2m_min, i),
            at(&daily.temperature_2m_max, i),
            at(&daily.precipitation_probability_max, i),
        ));
    }
    c.show(text.hint("Data: Open-Meteo.com")).await
}

async fn wiki(c: &Ctx) -> Result<()> {
    let (first, rest) = split_first(&c.args);
    // Only known languages: this becomes part of the host name.
    let (lang, title) = match WIKIS.iter().find(|l| **l == first) {
        Some(l) if !rest.is_empty() => (*l, rest),
        _ => ("id", c.args.as_str()),
    };
    if title.is_empty() {
        bail!("judulnya belum ditulis. Contoh: `.wiki borobudur`, atau `.wiki en rust`");
    }
    let query = [
        ("action", "query"),
        ("generator", "search"),
        ("gsrsearch", title),
        ("gsrlimit", "1"),
        ("prop", "extracts|info"),
        ("exintro", "1"),
        ("explaintext", "1"),
        ("inprop", "url"),
        ("redirects", "1"),
        ("format", "json"),
        ("formatversion", "2"),
    ];
    let found: Articles =
        c.app.web.json(&format!("https://{lang}.wikipedia.org/w/api.php"), &query).await?;
    let page = found.query.pages.first();
    let page = page.with_context(|| format!("tidak ada artikel tentang {title}"))?;
    let extract = page.extract.as_deref().unwrap_or_default().trim();
    let text = Text::new().title(&page.title).line(if extract.is_empty() {
        "(tanpa ringkasan)".into()
    } else {
        truncate(extract, 1200)
    });
    let mut view = View::new(text);
    if let Some(url) = &page.fullurl {
        view = view.keys(Keyboard::new().row([Button::url("📖 Baca selengkapnya", url)]));
    }
    c.show(view).await
}

/// `16543.5` -> `16.543,50`
fn money(n: f64) -> String {
    // Small amounts need more digits to say anything.
    let digits = if n.abs() >= 1.0 || n == 0.0 { 2 } else { 6 };
    let s = format!("{:.digits$}", n.abs());
    let (whole, cents) = s.split_once('.').unwrap_or((&s, ""));
    let mut out = String::new();
    for (i, d) in whole.chars().enumerate() {
        if i > 0 && (whole.len() - i) % 3 == 0 {
            out.push('.');
        }
        out.push(d);
    }
    format!("{}{out},{cents}", if n < 0.0 { "-" } else { "" })
}

/// `100`, `1.500`, `1.500,50`, `2.5`
fn amount(s: &str) -> Option<f64> {
    let thousands = s.split('.').skip(1).all(|p| p.split(',').next().is_some_and(|p| p.len() == 3));
    let s = match s.contains(',') || (s.contains('.') && thousands) {
        true => s.replace('.', "").replace(',', "."),
        false => s.to_string(),
    };
    let plain = !s.is_empty() && s.chars().all(|c| c.is_ascii_digit() || c == '.');
    s.parse().ok().filter(|_| plain)
}

async fn currency(c: &Ctx) -> Result<()> {
    let words: Vec<&str> = c.args.split_whitespace().filter(|w| *w != "ke").collect();
    let (n, codes) = match words.first().and_then(|w| amount(w)) {
        Some(n) => (n, &words[1..]),
        None => (1.0, &words[..]),
    };
    let (from, to) = match codes {
        [from] => (*from, "idr"),
        [from, to] => (*from, *to),
        _ => bail!("mata uangnya belum jelas. Contoh: `.kurs 100 usd idr`"),
    };
    // They go into the path of the address.
    if [from, to].iter().any(|x| x.len() != 3 || !x.chars().all(|c| c.is_ascii_alphabetic())) {
        bail!("kode mata uang terdiri dari tiga huruf, misalnya usd");
    }
    let (from, to) = (from.to_uppercase(), to.to_uppercase());
    let url = format!("https://api.frankfurter.dev/v2/rate/{from}/{to}");
    let Rate { rate, date } = c.app.web.json(&url, &[]).await?;
    let rate = rate.context("kurs itu tidak tersedia")?;
    let date = date.unwrap_or_default();
    let text = Text::new()
        .title(format!("💱 {} {from} = {} {to}", money(n), money(n * rate)))
        .line(format!("1 {from} = {} {to}", money(rate)))
        .hint(format!("Kurs referensi {date} dari Frankfurter, bukan kurs jual beli bank."));
    c.show(text).await
}

async fn paste(c: &Ctx) -> Result<()> {
    let text = match c.reply().await? {
        Some(r) if c.args.is_empty() => match r.media() {
            Some(Media::Document(d)) => {
                if d.size().is_none_or(|s| s > MAX_PASTE) {
                    bail!("file terlalu besar, maksimal 1 MB");
                }
                String::from_utf8(fetch(c, &d, MAX_PASTE).await?)
                    .ok()
                    .context("itu bukan file teks")?
            }
            _ => r.text().to_string(),
        },
        _ => c.args.clone(),
    };
    if text.trim().is_empty() {
        bail!("teksnya belum ada. Tulis setelah perintahnya, atau balas pesan atau file teks");
    }
    let (status, url) = c.app.web.post_text("https://paste.rs/", text).await?;
    if !url.starts_with("https://") {
        bail!("jawaban paste.rs tidak dikenali");
    }
    let mut out = format!("📋 {}", esc(&url));
    if status == 206 {
        out += "\n⚠️ Teksnya terlalu panjang, hanya sebagian yang tersimpan.";
    }
    c.say(out).await
}

/// The last part of the path, or the host for a bare address.
fn name_from(url: &reqwest::Url) -> String {
    let last = url.path_segments().and_then(|mut s| s.next_back()).unwrap_or("");
    let last = percent_decode(last);
    safe_file_name(if last.is_empty() { url.host_str().unwrap_or("file") } else { &last })
}

fn percent_decode(s: &str) -> String {
    let (b, mut out, mut i) = (s.as_bytes(), vec![], 0);
    while i < b.len() {
        let hex = s.get(i + 1..i + 3).filter(|_| b[i] == b'%');
        match hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
            Some(x) => {
                out.push(x);
                i += 3;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

async fn download(c: &Ctx) -> Result<()> {
    let (url, wanted) = split_first(&c.args);
    let parsed = reqwest::Url::parse(url)
        .context("link-nya belum benar. Contoh: `.web https://contoh.com/file.zip`")?;
    let name = if wanted.is_empty() { name_from(&parsed) } else { safe_file_name(wanted) };
    let dir = c.app.config.downloads_dir();
    tokio::fs::create_dir_all(&dir).await?;
    c.say(format!("⬇️ {}", esc(&name))).await?;
    let r = c.app.web.get(url).await?;
    let part = Part::new(c, &dir, &name);
    let (start, mut shown) = (Instant::now(), Instant::now());
    let file: &Path = &part.0;
    let done = c
        .app
        .web
        .save(r, file, MAX_FILE, |done, total| {
            let due = shown.elapsed() > PROGRESS_EVERY;
            if due {
                shown = Instant::now();
            }
            let line = due.then(|| progress("⬇️", &name, done, total, start));
            async move {
                if let Some(l) = line {
                    let _ = c.say(l).await;
                }
            }
        })
        .await?;
    let path = part.place(&dir, &name)?;
    let shown = path.display().to_string();
    c.say(format!(
        "✅ <code>{}</code>\n{}\nKirim ke sini: <code>{}ul {}</code>",
        esc(&shown),
        fmt_bytes(done),
        c.app.config.prefix,
        esc(&shown)
    ))
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amounts() {
        assert_eq!(money(16543.5), "16.543,50");
        assert_eq!(money(1234567.0), "1.234.567,00");
        assert_eq!(money(0.000061), "0,000061");
        assert_eq!(money(5.0), "5,00");
        assert_eq!(amount("1.500"), Some(1500.0));
        assert_eq!(amount("1.500,50"), Some(1500.5));
        assert_eq!(amount("2.5"), Some(2.5));
        assert_eq!(amount("0,5"), Some(0.5));
        for bad in ["usd", "", "-5", "1e5", "inf"] {
            assert_eq!(amount(bad), None, "{bad}");
        }
    }

    #[test]
    fn names_of_downloads() {
        let n = |s: &str| name_from(&s.parse().unwrap());
        assert_eq!(n("https://a.b/x/lagu%20baru.mp3?t=1"), "lagu baru.mp3");
        assert_eq!(n("https://a.b/"), "a.b");
        assert_eq!(n("https://a.b/..%2F..%2Fetc%2Fpasswd"), "passwd");
        assert_eq!(percent_decode("100%é%2"), "100%é%2");
    }
}
