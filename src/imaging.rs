//! Turns pictures and clips into files that Telegram accepts as stickers.
//!
//! Limits: one side exactly 512 px and the other at most that. Static: WebP. Video: WebM with
//! VP9, no sound, up to 3 seconds, 30 FPS and 256 KB.

use std::io::Cursor;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use image::codecs::webp::WebPEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, ImageDecoder, ImageReader, Limits, RgbaImage};
use tokio::process::Command;

const SIDE: u32 = 512;
const MAX_STATIC: usize = 512 * 1024;
const MAX_VIDEO: u64 = 256 * 1024;

pub struct Sticker {
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// Scales so that the longer side is exactly [`SIDE`].
fn fit(w: u32, h: u32) -> (u32, u32) {
    let long = w.max(h).max(1) as f64;
    let scale = |x: u32| ((x as f64 * SIDE as f64 / long).round() as u32).clamp(1, SIDE);
    (scale(w), scale(h))
}

pub fn decode(bytes: &[u8]) -> Result<DynamicImage> {
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    // Small files can claim enormous dimensions.
    let mut limits = Limits::default();
    limits.max_image_width = Some(12_000);
    limits.max_image_height = Some(12_000);
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().context("format gambar tidak didukung")?;
    // Phone photos are often stored sideways, with a note to rotate them.
    let orientation = decoder.orientation()?;
    let mut img = DynamicImage::from_decoder(decoder).context("gambar rusak")?;
    img.apply_orientation(orientation);
    Ok(img)
}

fn encode(img: &RgbaImage) -> Result<Vec<u8>> {
    let mut out = vec![];
    WebPEncoder::new_lossless(&mut out).encode(
        img,
        img.width(),
        img.height(),
        image::ExtendedColorType::Rgba8,
    )?;
    Ok(out)
}

/// CPU-heavy: call from a blocking thread.
pub fn static_sticker(bytes: &[u8]) -> Result<Sticker> {
    let img = decode(bytes)?;
    let (width, height) = fit(img.width(), img.height());
    let full = img.resize_exact(width, height, FilterType::Lanczos3).to_rgba8();
    // Lossless WebP of a detailed photo can exceed the limit. Dropping the lowest bits of each
    // color shrinks it a lot and is hardly visible at first.
    for bits in 0..=5u32 {
        let mut img = full.clone();
        if bits > 0 {
            let (mask, half) = (0xffu8 << bits, 1u8 << (bits - 1));
            for px in img.pixels_mut() {
                for c in &mut px.0[..3] {
                    *c = (*c & mask) | half;
                }
            }
        }
        let out = encode(&img)?;
        if out.len() <= MAX_STATIC {
            return Ok(Sticker { bytes: out, width, height });
        }
    }
    bail!("gambar terlalu rumit untuk sticker")
}

pub fn to_png(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut out = Cursor::new(vec![]);
    decode(bytes)?.write_to(&mut out, image::ImageFormat::Png)?;
    Ok(out.into_inner())
}

/// Converts a video or GIF with ffmpeg, lowering the bitrate until it fits.
pub async fn video_sticker(input: &Path, dir: &Path) -> Result<Sticker> {
    let out = dir.join("sticker.webm");
    for kbps in ["500", "300", "160"] {
        let run = Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-t", "2.95"])
            // The file comes from a stranger: a playlist in it must not reach the network.
            .args(["-protocol_whitelist", "file", "-i"])
            .arg(input)
            .args(["-map", "0:v:0", "-an", "-sn", "-map_metadata", "-1", "-t", "2.95"])
            .args(["-vf", "scale=512:512:force_original_aspect_ratio=decrease:flags=lanczos,fps=30,format=yuva420p"])
            .args(["-c:v", "libvpx-vp9", "-deadline", "good", "-cpu-used", "4", "-crf", "34"])
            .args(["-b:v", &format!("{kbps}k"), "-maxrate", &format!("{kbps}k"), "-bufsize", &format!("{kbps}k")])
            .arg(&out)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .output();
        let done = match tokio::time::timeout(Duration::from_secs(120), run).await {
            Err(_) => bail!("ffmpeg terlalu lama"),
            Ok(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => {
                bail!("sticker video dari video/GIF butuh ffmpeg, dan itu belum terpasang di sini. Coba deps pasang")
            }
            Ok(r) => r?,
        };
        if !done.status.success() {
            let err = String::from_utf8_lossy(&done.stderr);
            bail!("ffmpeg gagal: {}", err.lines().last().unwrap_or("tanpa pesan"));
        }
        if tokio::fs::metadata(&out).await?.len() <= MAX_VIDEO {
            // The exact size only matters for the preview; clients read it from the file.
            return Ok(Sticker { bytes: tokio::fs::read(&out).await?, width: SIDE, height: SIDE });
        }
    }
    bail!("video terlalu rumit untuk batas 256 KB")
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    fn png(w: u32, h: u32, f: impl Fn(u32, u32) -> Rgba<u8>) -> Vec<u8> {
        let mut out = Cursor::new(vec![]);
        RgbaImage::from_fn(w, h, f).write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    #[test]
    fn dimensions() {
        assert_eq!(fit(1920, 1080), (512, 288));
        assert_eq!(fit(100, 200), (256, 512));
        assert_eq!(fit(5000, 1), (512, 1));
        assert_eq!(fit(512, 512), (512, 512));
    }

    #[test]
    fn keeps_transparency_and_upscales() {
        let s = static_sticker(&png(64, 32, |x, _| Rgba([255, 0, 0, if x < 32 { 0 } else { 255 }])))
            .unwrap();
        assert_eq!((s.width, s.height), (512, 256));
        let img = image::load_from_memory_with_format(&s.bytes, image::ImageFormat::WebP).unwrap();
        let img = img.to_rgba8();
        assert_eq!(img.dimensions(), (512, 256));
        assert_eq!(img.get_pixel(10, 10)[3], 0);
        assert_eq!(img.get_pixel(500, 10)[3], 255);
        assert!(to_png(&s.bytes).unwrap().starts_with(b"\x89PNG"));
    }

    #[test]
    fn noise_is_squeezed_under_the_limit() {
        // Pure noise is the worst case for lossless compression.
        let rng = std::cell::RefCell::new(fastrand::Rng::with_seed(1));
        let noise = png(512, 512, |_, _| {
            let mut r = rng.borrow_mut();
            Rgba([r.u8(..), r.u8(..), r.u8(..), 255])
        });
        assert!(static_sticker(&noise).unwrap().bytes.len() <= MAX_STATIC);
        assert!(static_sticker(b"not an image").is_err());
    }

    #[tokio::test]
    async fn video_meets_the_rules() {
        let have = std::process::Command::new("ffmpeg").arg("-version").output().is_ok();
        if !have {
            eprintln!("ffmpeg missing, skipped");
            return;
        }
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("in.mp4");
        let ok = std::process::Command::new("ffmpeg")
            .args(["-loglevel", "error", "-f", "lavfi", "-i", "testsrc2=s=640x360:r=60:d=6"])
            .args(["-f", "lavfi", "-i", "sine=d=6", "-pix_fmt", "yuv420p"])
            .arg(&src)
            .status()
            .unwrap();
        assert!(ok.success());
        let s = video_sticker(&src, d.path()).await.unwrap();
        assert!(s.bytes.len() as u64 <= MAX_VIDEO);
        let probe = std::process::Command::new("ffprobe")
            .args(["-v", "error", "-show_entries", "stream=codec_name,width,height,r_frame_rate:format=duration", "-of", "csv=p=0"])
            .arg(d.path().join("sticker.webm"))
            .output()
            .unwrap();
        let info = String::from_utf8_lossy(&probe.stdout).to_string();
        let mut lines = info.lines();
        assert_eq!(lines.next(), Some("vp9,512,288,30/1"), "{info}");
        assert!(lines.next().unwrap().parse::<f64>().unwrap() <= 3.0, "{info}");
    }
}
