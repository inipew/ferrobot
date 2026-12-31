use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use grammers_client::media::{Attribute, Media};
use grammers_client::message::InputMessage;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command as Process;

use super::files::{Scratch, describe, protected, save, upload};
use crate::cmd;
use crate::ctx::{Ctx, split_first};
use crate::plugin::{Command, Plugin};
use crate::ui::Text;
use crate::util::{fmt_bytes, fmt_duration, safe_file_name};

/// Bigger files take too long on the machines this usually runs on.
const MAX_INPUT: u64 = 1024 * 1024 * 1024;
const MAX_RUN: Duration = Duration::from_secs(30 * 60);
const SHOW_EVERY: Duration = Duration::from_secs(5);

/// Tools for video and audio, on top of the ffmpeg of the machine.
pub struct Clips;

impl Plugin for Clips {
    fn name(&self) -> &'static str {
        "clips"
    }
    fn commands(&self) -> Vec<Command> {
        vec![
            cmd!(Owner, ["trim"], "<mulai> <selesai>", "Potong video atau audio, misalnya: trim 0:10 1:25", trim),
            cmd!(
                Owner,
                ["compress"],
                "[kecil|sedang|besar]",
                "Perkecil video. kecil: 480p, sedang (default): 720p, besar: resolusi tetap",
                compress
            ),
            cmd!(Owner, ["audio"], "", "Ambil suara dari video sebagai MP3", audio),
            cmd!(Owner, ["voice"], "", "Jadikan audio atau video pesan suara", voice),
            cmd!(Owner, ["gif"], "", "Jadikan video GIF tanpa suara, maksimal 30 detik", gif),
            cmd!(Owner, ["bulat"], "", "Jadikan video pesan video bulat, maksimal 60 detik", round),
            cmd!(Owner, ["frame"], "[waktu]", "Ambil satu gambar dari video, misalnya: frame 0:05", frame),
            cmd!(Owner, ["mediainfo"], "", "Detail teknis file media", mediainfo),
        ]
    }
}

/// `83`, `1:23`, `1:02:03.5` in seconds
fn seconds(s: &str) -> Option<f64> {
    let parts: Vec<&str> = s.split(':').collect();
    if parts.len() > 3 {
        return None;
    }
    let mut total = 0.0;
    for (i, p) in parts.iter().enumerate() {
        let plain = p.chars().all(|c| c.is_ascii_digit() || c == '.');
        let n: f64 = p.parse().ok().filter(|_| plain && !p.is_empty())?;
        if i > 0 && n >= 60.0 {
            return None;
        }
        total = total * 60.0 + n;
    }
    Some(total)
}

#[derive(Debug, Default, PartialEq)]
struct Probe {
    duration: f64,
    size: u64,
    format: String,
    /// Codec, width, height, frames per second.
    video: Option<(String, i32, i32, f64)>,
    /// Codec, sample rate, channels.
    audio: Option<(String, String, i64)>,
}

fn read_probe(v: &Value) -> Probe {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let num = |v: &Value| v.as_str().and_then(|s| s.parse().ok()).unwrap_or(0.0);
    let streams = v["streams"].as_array().cloned().unwrap_or_default();
    let of = |kind: &str| streams.iter().find(|s| s["codec_type"] == kind).cloned();
    Probe {
        duration: num(&v["format"]["duration"]),
        size: num(&v["format"]["size"]) as u64,
        format: text(&v["format"]["format_long_name"]),
        video: of("video").map(|s| {
            let rate = text(&s["avg_frame_rate"]);
            let (a, b) = rate.split_once('/').unwrap_or((&rate, "1"));
            let fps = a.parse().unwrap_or(0.0) / b.parse::<f64>().unwrap_or(1.0).max(1.0);
            let side = |k: &str| s[k].as_i64().unwrap_or(0) as i32;
            (text(&s["codec_name"]), side("width"), side("height"), fps)
        }),
        audio: of("audio").map(|s| {
            (text(&s["codec_name"]), text(&s["sample_rate"]), s["channels"].as_i64().unwrap_or(0))
        }),
    }
}

fn missing(tool: &str, e: std::io::Error) -> anyhow::Error {
    match e.kind() {
        std::io::ErrorKind::NotFound => anyhow!("{tool} belum terpasang di mesin bot, coba deps pasang"),
        _ => e.into(),
    }
}

async fn probe(path: &Path) -> Result<Probe> {
    let run = Process::new("ffprobe")
        .args(["-v", "error", "-protocol_whitelist", "file", "-of", "json"])
        .args(["-show_format", "-show_streams"])
        .arg(path)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(Duration::from_secs(60), run)
        .await
        .context("ffprobe terlalu lama")?
        .map_err(|e| missing("ffprobe", e))?;
    if !out.status.success() {
        bail!("file itu bukan media yang bisa dibaca");
    }
    Ok(read_probe(&serde_json::from_slice(&out.stdout)?))
}

/// Runs ffmpeg and shows how far it is. `length`: seconds of output to expect.
async fn convert(
    c: &Ctx,
    before: &[&str],
    input: &Path,
    after: &[&str],
    out: &Path,
    length: f64,
) -> Result<()> {
    let mut child = Process::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y"])
        .args(["-progress", "pipe:1", "-nostats"])
        .args(before)
        // The file comes from a stranger: a playlist in it must not reach the network.
        .args(["-protocol_whitelist", "file", "-i"])
        .arg(input)
        .args(after)
        .args(["-map_metadata", "-1"])
        .arg(out)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| missing("ffmpeg", e))?;
    let mut lines = BufReader::new(child.stdout.take().context("stdout")?).lines();
    let mut stderr = child.stderr.take().context("stderr")?;
    // Read all the time, or a talkative ffmpeg would block on a full pipe.
    let errors = tokio::spawn(async move {
        let mut buf = vec![];
        let _ = (&mut stderr).take(64 * 1024).read_to_end(&mut buf).await;
        let _ = tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await;
        String::from_utf8_lossy(&buf).into_owned()
    });
    let work = async {
        let mut shown = Instant::now();
        while let Some(line) = lines.next_line().await? {
            let Some(us) = line.strip_prefix("out_time_us=").and_then(|s| s.parse::<f64>().ok())
            else {
                continue;
            };
            if shown.elapsed() > SHOW_EVERY && length > 0.0 {
                shown = Instant::now();
                let text = Text::new().line("⚙️ Memproses…").bar(us as u64, (length * 1e6) as u64);
                let _ = c.say(text.html()).await;
            }
        }
        anyhow::Ok(child.wait().await?)
    };
    let status = tokio::time::timeout(MAX_RUN, work).await.context("ffmpeg terlalu lama")??;
    if !status.success() {
        let e = errors.await.unwrap_or_default();
        bail!("ffmpeg gagal: {}", e.lines().last().unwrap_or("tanpa pesan"));
    }
    Ok(())
}

struct Input {
    dir: Scratch,
    path: std::path::PathBuf,
    /// Without extension, for naming the result.
    stem: String,
    info: Probe,
}

async fn load(c: &Ctx) -> Result<Input> {
    let m = c.need_reply().await?;
    if protected(&m) && !c.app.is_mine(&m) {
        bail!("pemilik chat itu melarang menyimpan konten");
    }
    let media = match m.media() {
        Some(x @ (Media::Document(_) | Media::Sticker(_))) => x,
        _ => bail!("reply ke video atau audio"),
    };
    let (name, size) = describe(&media, m.id()).context("reply ke video atau audio")?;
    if size.is_none_or(|s| s > MAX_INPUT) {
        bail!("file terlalu besar, maksimal {}", fmt_bytes(MAX_INPUT));
    }
    let dir = Scratch::new(c)?;
    let path = dir.0.join("input");
    save(c, &media, &path, &name, size).await?;
    let info = probe(&path).await?;
    let stem = Path::new(&safe_file_name(&name))
        .file_stem()
        .map_or("media".into(), |s| s.to_string_lossy().into_owned());
    c.say("⚙️ Memproses…").await?;
    Ok(Input { dir, path, stem, info })
}

impl Input {
    fn need_video(&self) -> Result<()> {
        self.info.video.as_ref().map(drop).context("file itu tidak punya gambar video")
    }
    fn need_audio(&self) -> Result<()> {
        self.info.audio.as_ref().map(drop).context("file itu tidak punya suara")
    }
}

/// H.264 with an even size, which every phone plays.
const VIDEO: [&str; 8] =
    ["-c:v", "libx264", "-preset", "veryfast", "-pix_fmt", "yuv420p", "-movflags", "+faststart"];

/// `dir` is for the preview picture, `name` goes without extension.
pub async fn send_video(
    c: &Ctx,
    dir: &Path,
    out: &Path,
    name: &str,
    round_message: bool,
    caption: &str,
) -> Result<()> {
    let info = probe(out).await?;
    let (w, h) = info.video.as_ref().map_or((0, 0), |v| (v.1, v.2));
    // Telegram makes no preview by itself for videos sent this way.
    let thumb = dir.join("thumb.jpg");
    let scale = "scale=320:320:force_original_aspect_ratio=decrease";
    let made =
        convert(c, &[], out, &["-frames:v", "1", "-vf", scale, "-f", "mjpeg"], &thumb, 0.0).await;
    let up = upload(c, out, &format!("{name}.mp4")).await?;
    let mut msg = InputMessage::new().html(caption).document(up).mime_type("video/mp4").attribute(
        Attribute::Video {
            round_message,
            supports_streaming: true,
            duration: Duration::from_secs_f64(info.duration.max(0.0)),
            w,
            h,
        },
    );
    if made.is_ok() {
        msg = msg.thumbnail(c.app.client.upload_file(&thumb).await?);
    }
    finish(c, msg).await
}

async fn finish(c: &Ctx, msg: InputMessage) -> Result<()> {
    c.app.client.send_message(c.chat().await?, msg.reply_to(c.anchor())).await?;
    c.delete_command().await
}

async fn trim(c: &Ctx) -> Result<()> {
    let (a, b) = split_first(&c.args);
    let (from, to) = seconds(a).zip(seconds(b)).context("pakai: trim 0:10 1:25")?;
    if to <= from {
        bail!("waktu selesai harus setelah waktu mulai");
    }
    let i = load(c).await?;
    if from >= i.info.duration {
        bail!("media itu hanya {}", fmt_duration(Duration::from_secs_f64(i.info.duration)));
    }
    let length = to.min(i.info.duration) - from;
    let (start, take) = (format!("{from}"), format!("{length}"));
    let before = ["-ss", &start, "-t", &take];
    if i.info.video.is_some() {
        let out = i.dir.0.join("out.mp4");
        let even = "scale=trunc(iw/2)*2:trunc(ih/2)*2";
        let after = [&VIDEO[..], &["-crf", "21", "-c:a", "aac", "-vf", even]].concat();
        convert(c, &before, &i.path, &after, &out, length).await?;
        send_video(c, &i.dir.0, &out, &i.stem, false, "").await
    } else {
        send_mp3(c, &i, &before, length).await
    }
}

async fn send_mp3(c: &Ctx, i: &Input, before: &[&str], length: f64) -> Result<()> {
    let out = i.dir.0.join("out.mp3");
    let after = ["-vn", "-c:a", "libmp3lame", "-q:a", "2"];
    convert(c, before, &i.path, &after, &out, length).await?;
    let up = upload(c, &out, &format!("{}.mp3", i.stem)).await?;
    let sound = Attribute::Audio {
        duration: Duration::from_secs_f64(length.max(0.0)),
        title: Some(i.stem.clone()),
        performer: None,
    };
    let msg = InputMessage::new().text("").document(up).mime_type("audio/mpeg").attribute(sound);
    finish(c, msg).await
}

async fn compress(c: &Ctx) -> Result<()> {
    let (side, crf) = match c.args.as_str() {
        "kecil" => (480, "30"),
        "" | "sedang" => (720, "28"),
        "besar" => (10_000, "26"),
        _ => bail!("pakai: compress kecil|sedang|besar"),
    };
    let i = load(c).await?;
    i.need_video()?;
    let out = i.dir.0.join("out.mp4");
    // The shorter side gets the limit, so that upright videos are treated the same.
    let scale = format!(
        "scale='if(gt(iw,ih),-2,min({side},trunc(iw/2)*2))':'if(gt(iw,ih),min({side},trunc(ih/2)*2),-2)'"
    );
    let after = [&VIDEO[..], &["-crf", crf, "-c:a", "aac", "-b:a", "96k", "-vf", &scale]].concat();
    convert(c, &[], &i.path, &after, &out, i.info.duration).await?;
    let (old, new) = (tokio::fs::metadata(&i.path).await?.len(), tokio::fs::metadata(&out).await?.len());
    if new >= old {
        bail!("video itu sudah padat: hasilnya {} dari {}", fmt_bytes(new), fmt_bytes(old));
    }
    send_video(c, &i.dir.0, &out, &i.stem, false, "").await
}

async fn audio(c: &Ctx) -> Result<()> {
    let i = load(c).await?;
    i.need_audio()?;
    send_mp3(c, &i, &[], i.info.duration).await
}

async fn voice(c: &Ctx) -> Result<()> {
    let i = load(c).await?;
    i.need_audio()?;
    send_voice_of(c, &i.dir.0, &i.path, i.info.duration).await
}

/// Sends any audio file as a voice message. `dir` is for the result.
pub async fn send_voice(c: &Ctx, dir: &Path, input: &Path) -> Result<()> {
    let info = probe(input).await?;
    send_voice_of(c, dir, input, info.duration).await
}

async fn send_voice_of(c: &Ctx, dir: &Path, input: &Path, length: f64) -> Result<()> {
    let out = dir.join("out.ogg");
    let after = ["-vn", "-ac", "1", "-c:a", "libopus", "-b:a", "48k", "-f", "ogg"];
    convert(c, &[], input, &after, &out, length).await?;
    let up = upload(c, &out, "voice.ogg").await?;
    let duration = Duration::from_secs_f64(length.max(0.0));
    let msg = InputMessage::new()
        .text("")
        .document(up)
        .mime_type("audio/ogg")
        .attribute(Attribute::Voice { duration, waveform: None });
    finish(c, msg).await
}

async fn gif(c: &Ctx) -> Result<()> {
    let i = load(c).await?;
    i.need_video()?;
    let out = i.dir.0.join("out.mp4");
    let scale = "scale='min(480,trunc(iw/2)*2)':-2";
    // Telegram treats a silent MP4 as a GIF.
    let after = [&VIDEO[..], &["-an", "-crf", "26", "-vf", scale]].concat();
    convert(c, &["-t", "30"], &i.path, &after, &out, i.info.duration.min(30.0)).await?;
    send_video(c, &i.dir.0, &out, &i.stem, false, "").await
}

async fn round(c: &Ctx) -> Result<()> {
    let i = load(c).await?;
    i.need_video()?;
    let out = i.dir.0.join("out.mp4");
    let crop = "crop='min(iw,ih)':'min(iw,ih)',scale=384:384";
    let after = [&VIDEO[..], &["-crf", "26", "-c:a", "aac", "-b:a", "64k", "-vf", crop]].concat();
    convert(c, &["-t", "60"], &i.path, &after, &out, i.info.duration.min(60.0)).await?;
    send_video(c, &i.dir.0, &out, &i.stem, true, "").await
}

async fn frame(c: &Ctx) -> Result<()> {
    let at = match c.args.as_str() {
        "" => 0.0,
        s => seconds(s).context("pakai: frame 0:05")?,
    };
    let i = load(c).await?;
    i.need_video()?;
    if at > i.info.duration {
        bail!("video itu hanya {}", fmt_duration(Duration::from_secs_f64(i.info.duration)));
    }
    let out = i.dir.0.join("out.png");
    let start = format!("{at}");
    convert(c, &["-ss", &start], &i.path, &["-frames:v", "1"], &out, 0.0).await?;
    if !out.exists() {
        bail!("tidak ada gambar di waktu itu");
    }
    let up = upload(c, &out, "frame.png").await?;
    finish(c, InputMessage::new().text("").photo(up)).await
}

async fn mediainfo(c: &Ctx) -> Result<()> {
    let i = load(c).await?;
    let p = &i.info;
    let rate = p.size as f64 * 8.0 / p.duration.max(0.001) / 1000.0;
    let mut text = Text::new()
        .title("🎞 Info media")
        .field("Format", p.format.as_str())
        .field("Ukuran", fmt_bytes(p.size));
    if p.duration > 0.0 {
        text = text
            .field("Durasi", fmt_duration(Duration::from_secs_f64(p.duration)))
            .field("Bitrate", format!("{rate:.0} kbps"));
    }
    if let Some((codec, w, h, fps)) = &p.video {
        text = text.section("Video").field("Codec", codec.as_str()).field("Resolusi", format!("{w}×{h}"));
        text = text.when(*fps > 0.0, |t| t.field("FPS", format!("{fps:.2}")));
    }
    if let Some((codec, hz, channels)) = &p.audio {
        text = text
            .section("Audio")
            .field("Codec", codec.as_str())
            .field("Sample rate", format!("{hz} Hz"))
            .field("Channel", channels.to_string());
    }
    c.show(text).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        assert_eq!(seconds("83"), Some(83.0));
        assert_eq!(seconds("1:23"), Some(83.0));
        assert_eq!(seconds("1:02:03.5"), Some(3723.5));
        for bad in ["", "1:", "a", "-5", "1:75", "1:2:3:4", "1e3", "inf"] {
            assert_eq!(seconds(bad), None, "{bad}");
        }
    }

    #[test]
    fn probing() {
        let v = serde_json::json!({
            "format": {"duration": "12.5", "size": "1000", "format_long_name": "MP4"},
            "streams": [{"codec_type": "video", "codec_name": "h264", "width": 640, "height": 360,
                "avg_frame_rate": "30000/1001"}],
        });
        let p = read_probe(&v);
        assert_eq!((p.duration, p.size, p.audio), (12.5, 1000, None));
        let (codec, w, h, fps) = p.video.unwrap();
        assert!(codec == "h264" && (w, h) == (640, 360) && (fps - 29.97).abs() < 0.01);
        assert_eq!(read_probe(&Value::Null), Probe::default());
    }
}
