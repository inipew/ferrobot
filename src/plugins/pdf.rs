use std::fmt::Write;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use grammers_client::media::Media;
use grammers_client::message::{InputMessage, Message};
use image::imageops::FilterType;
use tokio::process::Command as Process;

use super::archive::album;
use super::files::{Scratch, describe, protected, save, upload};
use super::pictures::picture;
use crate::ctx::{Ctx, split_first};
use crate::plugin::{Command, Plugin};
use crate::ui::Text;
use crate::util::{esc, fmt_bytes, safe_file_name};
use crate::{cmd, draw, imaging};

const MAX_INPUT: u64 = 100 * 1024 * 1024;
const MAX_RUN: Duration = Duration::from_secs(120);
/// More text than this helps nobody, and a small file can hold gigabytes of it.
const MAX_TEXT: u64 = 5 * 1024 * 1024;
const MAX_PICTURES: usize = 10;
const MAX_PAGES: usize = 200;
const MAX_MERGE: usize = 20;
/// How many messages back `gabung` may start.
const MAX_BACK: i32 = 200;
/// Longer side of pictures, in pixels.
const SIDE: u32 = 2200;

/// PDF tools, on top of the Poppler programs of the machine.
pub struct Pdf;

impl Plugin for Pdf {
    fn name(&self) -> &'static str {
        "pdf"
    }
    fn commands(&self) -> Vec<Command> {
        vec![cmd!(
            Owner,
            ["pdf"],
            "[teks | foto | ambil | gabung]",
            "Reply foto atau album: jadikan PDF. Reply PDF: pdf untuk info, pdf teks [2-5], pdf foto [1-3], pdf ambil 2-5,8. pdf gabung: reply ke PDF pertama, semua PDF dari situ sampai sekarang disatukan",
            pdf
        )]
    }
}

/// `2-5,8` as page numbers, in that order. Must fit a document of `count` pages.
fn pages(s: &str, count: usize, max: usize) -> Result<Vec<usize>> {
    let mut out = vec![];
    for part in s.split([',', ' ']).filter(|p| !p.is_empty()) {
        let (a, b) = part.split_once('-').unwrap_or((part, part));
        let (a, b) = a.parse::<usize>().ok().zip(b.parse::<usize>().ok()).context("contoh halaman: 2-5,8")?;
        if a < 1 || a > b || b > count {
            bail!("halaman {part} tidak ada, PDF ini punya {count} halaman");
        }
        if out.len() + (b - a + 1) > max {
            bail!("terlalu banyak halaman, maksimal {max}");
        }
        out.extend(a..=b);
    }
    Ok(out)
}

/// Runs a program in `dir`. File names are ours, never those of a stranger.
async fn run(dir: &Path, program: &str, args: &[&str]) -> Result<String> {
    let run = Process::new(program)
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(MAX_RUN, run).await.with_context(|| format!("{program} terlalu lama"))?;
    let out = out.map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => anyhow!("{program} belum terpasang di mesin bot, pasang poppler-utils"),
        _ => e.into(),
    })?;
    if !out.status.success() {
        let errors = String::from_utf8_lossy(&out.stderr);
        if errors.contains("Incorrect password") {
            bail!("PDF itu bersandi");
        }
        bail!("PDF itu rusak atau tidak bisa dibaca");
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Name and size, if the message is a PDF.
fn pdf_of(m: &Message) -> Option<(Media, String, Option<u64>)> {
    let media = m.media()?;
    let Media::Document(d) = &media else { return None };
    let (name, size) = describe(&media, m.id())?;
    let is = d.mime_type() == Some("application/pdf") || name.to_lowercase().ends_with(".pdf");
    is.then_some((media, name, size))
}

async fn fetch(c: &Ctx, m: &Message, to: &Path) -> Result<String> {
    if protected(m) && !c.app.is_mine(m) {
        bail!("pemilik chat itu melarang menyimpan konten");
    }
    let (media, name, size) = pdf_of(m).context("reply ke file PDF")?;
    if size.is_none_or(|s| s > MAX_INPUT) {
        bail!("{name} terlalu besar, maksimal {}", fmt_bytes(MAX_INPUT));
    }
    save(c, &media, to, &name, size).await?;
    let name = safe_file_name(&name);
    Ok(Path::new(&name).file_stem().unwrap_or_default().to_string_lossy().into_owned())
}

fn field<'a>(info: &'a str, name: &str) -> Option<&'a str> {
    let line = info.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix(':'))?;
    Some(line.trim()).filter(|v| !v.is_empty())
}

async fn send(c: &Ctx, path: &Path, name: &str, caption: &str) -> Result<()> {
    let up = upload(c, path, name).await?;
    let msg = InputMessage::new()
        .text(caption)
        .document(up)
        .mime_type("application/pdf")
        .reply_to(c.anchor());
    c.app.client.send_message(c.chat().await?, msg).await?;
    c.delete_command().await
}

async fn pdf(c: &Ctx) -> Result<()> {
    let (what, rest) = split_first(&c.args);
    let r = c.need_reply().await?;
    if what == "gabung" {
        return merge(c, r).await;
    }
    if pdf_of(&r).is_none() {
        return match what {
            "teks" | "foto" | "ambil" => bail!("reply ke file PDF"),
            _ => from_pictures(c, r).await,
        };
    }
    let dir = Scratch::new(c)?;
    let stem = fetch(c, &r, &dir.0.join("in.pdf")).await?;
    let info = run(&dir.0, "pdfinfo", &["in.pdf"]).await?;
    let count = field(&info, "Pages").and_then(|n| n.parse().ok()).unwrap_or(0);
    match what {
        "" => {
            let text = Text::new()
                .title(format!("📕 {stem}.pdf"))
                .field("Halaman", count.to_string())
                .field_opt("Judul", field(&info, "Title"))
                .field_opt("Penulis", field(&info, "Author"))
                .field_opt("Ukuran halaman", field(&info, "Page size"))
                .hint("pdf teks, pdf foto 1-3, pdf ambil 2-5, pdf gabung");
            c.show(text).await
        }
        "teks" => {
            let list = pages(rest, count, usize::MAX)?;
            let (mut from, mut to) = (1, count);
            if let (Some(a), Some(b)) = (list.first(), list.last()) {
                (from, to) = (*a, *b);
                if !list.iter().copied().eq(from..=to) {
                    bail!("untuk teks, tulis satu rentang seperti 2-5");
                }
            }
            let (from, to) = (from.to_string(), to.to_string());
            let args = ["-enc", "UTF-8", "-nopgbrk", "-f", &from, "-l", &to, "in.pdf", "out.txt"];
            run(&dir.0, "pdftotext", &args).await?;
            let out = dir.0.join("out.txt");
            if tokio::fs::metadata(&out).await?.len() > MAX_TEXT {
                bail!("teksnya terlalu panjang, tulis halamannya: pdf teks 1-20");
            }
            let text = String::from_utf8_lossy(&tokio::fs::read(&out).await?).into_owned();
            if text.trim().is_empty() {
                bail!("tidak ada teks di situ, mungkin hasil scan. Coba pdf foto, lalu ocr di gambarnya");
            }
            c.say(esc(text.trim())).await
        }
        "foto" => {
            let list = pages(if rest.is_empty() { "1" } else { rest }, count, MAX_PICTURES)?;
            let side = SIDE.to_string();
            for n in list {
                let page = n.to_string();
                // A fixed size: a page may claim to be kilometers wide.
                let args = ["-f", &page, "-l", &page, "-singlefile", "-jpeg", "-scale-to", &side, "in.pdf", "page"];
                run(&dir.0, "pdftoppm", &args).await?;
                let up = upload(c, &dir.0.join("page.jpg"), &format!("{stem}-{n}.jpg")).await?;
                let msg = InputMessage::new().text(format!("Halaman {n}")).photo(up).reply_to(c.anchor());
                c.app.client.send_message(c.chat().await?, msg).await?;
            }
            c.delete_command().await
        }
        "ambil" => {
            let list = pages(rest, count, MAX_PAGES)?;
            if list.is_empty() {
                bail!("halaman berapa? Contoh: pdf ambil 2-5,8");
            }
            let mut parts = vec![];
            for n in &list {
                let page = n.to_string();
                let file = format!("p{n}.pdf");
                if !parts.contains(&file) {
                    run(&dir.0, "pdfseparate", &["-f", &page, "-l", &page, "in.pdf", "p%d.pdf"]).await?;
                }
                parts.push(file);
            }
            unite(&dir.0, &parts).await?;
            let caption = format!("📕 {} dari {count} halaman", list.len());
            send(c, &dir.0.join("out.pdf"), &format!("{stem}-potongan.pdf"), &caption).await
        }
        _ => bail!("pakai: pdf teks, pdf foto 1-3, pdf ambil 2-5, atau pdf gabung"),
    }
}

/// Joins files in `dir` into `out.pdf`.
async fn unite(dir: &Path, parts: &[String]) -> Result<()> {
    if let [one] = parts {
        tokio::fs::copy(dir.join(one), dir.join("out.pdf")).await?;
        return Ok(());
    }
    let mut args: Vec<&str> = parts.iter().map(String::as_str).collect();
    args.push("out.pdf");
    run(dir, "pdfunite", &args).await.map(drop)
}

async fn merge(c: &Ctx, first: Message) -> Result<()> {
    if pdf_of(&first).is_none() {
        bail!("reply ke PDF yang pertama");
    }
    let end = c.msg.id();
    if end - first.id() > MAX_BACK {
        bail!("PDF itu terlalu jauh di atas. Kirim ulang berurutan, lalu reply yang pertama");
    }
    let ids: Vec<i32> = (first.id()..end).collect();
    let mut found: Vec<Message> = vec![];
    for some in ids.chunks(100) {
        let some = c.app.client.get_messages_by_id(c.chat().await?, some).await?;
        // Private chats and small groups share one count, so others turn up here as well.
        let here = some.into_iter().flatten().filter(|m| m.peer_id() == c.msg.peer_id());
        found.extend(here.filter(|m| pdf_of(m).is_some()));
    }
    found.sort_by_key(|m| m.id());
    if found.len() < 2 {
        bail!("hanya ada satu PDF dari situ sampai sini");
    }
    if found.len() > MAX_MERGE {
        bail!("ada {} PDF, maksimal {MAX_MERGE}", found.len());
    }
    let dir = Scratch::new(c)?;
    let (mut parts, mut names) = (vec![], String::new());
    for (i, m) in found.iter().enumerate() {
        let file = format!("m{i}.pdf");
        let stem = fetch(c, m, &dir.0.join(&file)).await?;
        run(&dir.0, "pdfinfo", &[&file]).await.with_context(|| stem.clone())?;
        write!(names, "\n{}. {stem}", i + 1)?;
        parts.push(file);
    }
    c.say(format!("📚 Menggabungkan {} PDF…", parts.len())).await?;
    unite(&dir.0, &parts).await?;
    let caption = crate::ui::truncate(&format!("📚 {} PDF:{names}", parts.len()), 900);
    send(c, &dir.0.join("out.pdf"), "gabungan.pdf", &caption).await
}

struct Page {
    jpeg: Vec<u8>,
    width: u32,
    height: u32,
}

fn page(bytes: &[u8]) -> Result<Page> {
    let mut img = imaging::decode(bytes)?;
    if img.width().max(img.height()) > SIDE {
        img = img.resize(SIDE, SIDE, FilterType::Lanczos3);
    }
    let (width, height) = (img.width(), img.height());
    // JPEG has no transparency: it would turn black.
    let mut flat = image::RgbaImage::from_pixel(width, height, image::Rgba([255; 4]));
    image::imageops::overlay(&mut flat, &img, 0, 0);
    Ok(Page { jpeg: draw::jpeg(&flat)?, width, height })
}

/// A PDF with one picture on each page. JPEG files go into it as they are.
fn write_pdf(pages: &[Page]) -> Vec<u8> {
    let mut out = b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n".to_vec();
    let mut starts = vec![];
    let mut object = |out: &mut Vec<u8>, head: String, data: Option<&[u8]>| {
        starts.push(out.len());
        out.extend(format!("{} 0 obj\n{head}\n", starts.len()).bytes());
        if let Some(d) = data {
            out.extend(b"stream\n");
            out.extend(d);
            out.extend(b"\nendstream\n");
        }
        out.extend(b"endobj\n");
    };
    // 1: catalog, 2: list of pages, then three objects for each page.
    let kids: String = (0..pages.len()).map(|i| format!("{} 0 R ", 3 + i * 3)).collect();
    object(&mut out, "<< /Type /Catalog /Pages 2 0 R >>".into(), None);
    object(&mut out, format!("<< /Type /Pages /Count {} /Kids [ {kids}] >>", pages.len()), None);
    for (i, p) in pages.iter().enumerate() {
        let id = 3 + i * 3;
        // As wide, or as high, as A4.
        let (w, h) = (p.width as f64, p.height as f64);
        let scale = (595.0 / w.min(h)).min(842.0 / w.max(h));
        let (w, h) = (w * scale, h * scale);
        let content = format!("q {w:.2} 0 0 {h:.2} 0 0 cm /I Do Q");
        object(
            &mut out,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w:.2} {h:.2}] /Contents {} 0 R \
                 /Resources << /XObject << /I {} 0 R >> >> >>",
                id + 1,
                id + 2
            ),
            None,
        );
        object(&mut out, format!("<< /Length {} >>", content.len()), Some(content.as_bytes()));
        object(
            &mut out,
            format!(
                "<< /Type /XObject /Subtype /Image /Width {} /Height {} /ColorSpace /DeviceRGB \
                 /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>",
                p.width,
                p.height,
                p.jpeg.len()
            ),
            Some(&p.jpeg),
        );
    }
    let table = out.len();
    let mut end = format!("xref\n0 {}\n0000000000 65535 f \n", starts.len() + 1);
    for s in &starts {
        end += &format!("{s:010} 00000 n \n");
    }
    end += &format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{table}\n%%EOF\n",
        starts.len() + 1
    );
    out.extend(end.bytes());
    out
}

async fn from_pictures(c: &Ctx, r: Message) -> Result<()> {
    let name = match c.args.as_str() {
        "" => "foto.pdf".to_string(),
        a if a.to_lowercase().ends_with(".pdf") => safe_file_name(a),
        a => format!("{}.pdf", safe_file_name(a)),
    };
    c.say("📕 Membuat PDF…").await?;
    let mut list = vec![];
    for m in album(c, r).await? {
        let (bytes, _) = picture(c, &m).await?;
        list.push(tokio::task::spawn_blocking(move || page(&bytes)).await??);
    }
    let dir = Scratch::new(c)?;
    let out = dir.0.join("out.pdf");
    tokio::fs::write(&out, write_pdf(&list)).await?;
    send(c, &out, &name, &format!("📕 {} halaman", list.len())).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_lists() {
        assert_eq!(pages("2-4, 1,4", 5, 9).unwrap(), [2, 3, 4, 1, 4]);
        assert!(pages("", 5, 9).unwrap().is_empty());
        for bad in ["0", "4-2", "6", "a", "1-", "-3", "1-99999999999999999999"] {
            assert!(pages(bad, 5, 9).is_err(), "{bad}");
        }
        assert!(pages("1-5", 5, 4).is_err());
    }

    #[test]
    fn details() {
        let info = "Title:          \nAuthor:         Budi: A\nPages:          12\nPage size:      595 x 842 pts (A4)\n";
        assert_eq!(field(info, "Pages"), Some("12"));
        assert_eq!(field(info, "Author"), Some("Budi: A"));
        assert_eq!(field(info, "Title"), None);
        assert_eq!(field(info, "Page"), None);
    }
}
