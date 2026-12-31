use std::io::Cursor;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use image::imageops::FilterType;
use tokio::io::AsyncWriteExt;
use tokio::process::Command as Process;

use super::pictures::picture;
use crate::cmd;
use crate::ctx::Ctx;
use crate::imaging;
use crate::plugin::{Command, Plugin};
use crate::util::esc;

const MAX_RUN: Duration = Duration::from_secs(120);
/// Smaller pictures are enlarged: tesseract wants letters of about 30 pixels.
const SMALL: u32 = 1200;

/// Reads text in pictures, with the tesseract program of the machine.
pub struct Ocr;

impl Plugin for Ocr {
    fn name(&self) -> &'static str {
        "ocr"
    }
    fn commands(&self) -> Vec<Command> {
        vec![cmd!(
            Owner,
            ["ocr"],
            "[bahasa]",
            "Ambil teks dari foto, gambar atau sticker yang di-reply. Default Indonesia dan Inggris; lainnya misalnya: ocr jpn, ocr ara+eng",
            ocr
        )]
    }
}

fn missing(e: std::io::Error) -> anyhow::Error {
    match e.kind() {
        std::io::ErrorKind::NotFound => anyhow!("tesseract belum terpasang di mesin bot, coba deps pasang"),
        _ => e.into(),
    }
}

/// Which of the installed languages to use for what the user wrote.
fn choose(wanted: &str, installed: &[&str]) -> Result<String> {
    let list = if wanted.is_empty() { "ind+eng" } else { wanted };
    let codes = list.split(['+', ' ', ',']).filter(|s| !s.is_empty()).map(|s| match s {
        "id" => "ind",
        "en" => "eng",
        "ja" | "jp" => "jpn",
        "ar" => "ara",
        "ko" => "kor",
        "zh" => "chi_sim",
        other => other,
    });
    // Compared with the list, so nothing else ever reaches the command line.
    let (have, lack): (Vec<_>, Vec<_>) = codes.partition(|c| installed.contains(c));
    if have.is_empty() || (!wanted.is_empty() && !lack.is_empty()) {
        bail!("data bahasa {} belum terpasang. Yang ada: {}", lack.join(", "), installed.join(", "));
    }
    Ok(have.join("+"))
}

fn prepare(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut img = imaging::decode(bytes)?;
    if img.width().max(img.height()) < SMALL {
        img = img.resize(img.width() * 2, img.height() * 2, FilterType::CatmullRom);
    }
    // Transparent parts of stickers would otherwise turn black.
    let mut flat = image::RgbaImage::from_pixel(img.width(), img.height(), image::Rgba([255; 4]));
    image::imageops::overlay(&mut flat, &img, 0, 0);
    let mut out = Cursor::new(vec![]);
    image::DynamicImage::ImageRgba8(flat).to_luma8().write_to(&mut out, image::ImageFormat::Png)?;
    Ok(out.into_inner())
}

async fn ocr(c: &Ctx) -> Result<()> {
    let r = c.need_reply().await?;
    let list = Process::new("tesseract").arg("--list-langs").output().await.map_err(missing)?;
    let list = String::from_utf8_lossy(&list.stdout).into_owned();
    // The first line is a heading; `osd` is not a language.
    let installed: Vec<_> = list.lines().skip(1).map(str::trim).filter(|l| !l.is_empty() && *l != "osd").collect();
    let languages = choose(&c.args.to_lowercase(), &installed)?;

    c.say("🔎 Membaca teks…").await?;
    let (bytes, _) = picture(c, &r).await?;
    let png = tokio::task::spawn_blocking(move || prepare(&bytes)).await??;
    let mut child = Process::new("tesseract")
        .args(["stdin", "stdout", "-l", &languages])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(missing)?;
    let mut input = child.stdin.take().context("stdin")?;
    let work = async {
        // Both at once. A write error only means that it stopped early; its output tells why.
        let write = async move {
            let _ = input.write_all(&png).await;
            drop(input);
        };
        tokio::join!(write, child.wait_with_output()).1
    };
    let out = tokio::time::timeout(MAX_RUN, work).await.context("tesseract terlalu lama")??;
    if !out.status.success() {
        let errors = String::from_utf8_lossy(&out.stderr);
        bail!("tesseract: {}", errors.lines().last().unwrap_or("gagal"));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let text = text.trim_matches(|x: char| x.is_whitespace() || x == '\u{c}');
    if text.is_empty() {
        bail!("tidak ada teks yang terbaca di gambar itu");
    }
    c.say(esc(text)).await
}

#[cfg(test)]
mod tests {
    use super::choose;

    #[test]
    fn languages() {
        let have = ["eng", "ind", "jpn"];
        assert_eq!(choose("", &have).unwrap(), "ind+eng");
        assert_eq!(choose("", &["eng"]).unwrap(), "eng");
        assert_eq!(choose("jp en", &have).unwrap(), "jpn+eng");
        assert!(choose("ara", &have).unwrap_err().to_string().contains("ara belum terpasang"));
        assert!(choose("eng+ara", &have).is_err());
        assert!(choose("--tessdata-dir", &have).is_err());
        assert!(choose("", &[]).is_err());
    }
}
