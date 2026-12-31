use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use tokio::process::Command as Process;

use super::clips::send_voice;
use super::files::Scratch;
use crate::cmd;
use crate::config::Config;
use crate::ctx::Ctx;
use crate::plugin::{Command, Plugin};

/// About three minutes of speech.
const MAX_CHARS: usize = 3000;
const MAX_RUN: Duration = Duration::from_secs(120);

/// Reads text out, with a program of the machine: espeak-ng, which works offline and sounds like
/// a robot, or edge-tts, which sounds natural but sends the text to Microsoft.
pub struct Tts;

impl Plugin for Tts {
    fn name(&self) -> &'static str {
        "tts"
    }
    fn commands(&self) -> Vec<Command> {
        vec![cmd!(
            Owner,
            ["tts", "ucapkan"],
            "[-en] [-cowok] <teks>",
            "Jadikan teks atau pesan yang di-reply pesan suara. Bahasa: -id (default), -en, -jv, -su, -ms, -ar, -ja, -ko, -zh. Suara: -cewek (default) atau -cowok",
            tts
        )]
    }
}

struct Voice {
    code: &'static str,
    /// For espeak-ng, empty if it cannot speak this language.
    local: &'static str,
    woman: &'static str,
    man: &'static str,
}

const fn voice(
    code: &'static str,
    local: &'static str,
    woman: &'static str,
    man: &'static str,
) -> Voice {
    Voice { code, local, woman, man }
}

const VOICES: [Voice; 9] = [
    voice("id", "id", "id-ID-GadisNeural", "id-ID-ArdiNeural"),
    voice("en", "en-us", "en-US-AriaNeural", "en-US-GuyNeural"),
    voice("jv", "", "jv-ID-SitiNeural", "jv-ID-DimasNeural"),
    voice("su", "", "su-ID-TutiNeural", "su-ID-JajangNeural"),
    voice("ms", "ms", "ms-MY-YasminNeural", "ms-MY-OsmanNeural"),
    voice("ar", "ar", "ar-SA-ZariyahNeural", "ar-SA-HamedNeural"),
    voice("ja", "ja", "ja-JP-NanamiNeural", "ja-JP-KeitaNeural"),
    voice("ko", "ko", "ko-KR-SunHiNeural", "ko-KR-InJoonNeural"),
    voice("zh", "cmn", "zh-CN-XiaoxiaoNeural", "zh-CN-YunxiNeural"),
];

/// Options at the start, then the text: `(voice, man, text)`.
fn parse(args: &str) -> (&'static Voice, bool, &str) {
    let (mut v, mut man, mut rest) = (&VOICES[0], false, args.trim());
    while let Some(option) = rest.strip_prefix('-') {
        let (word, after) = option.split_once(char::is_whitespace).unwrap_or((option, ""));
        match word {
            "cowok" => man = true,
            "cewek" => man = false,
            w => match VOICES.iter().find(|v| v.code == w) {
                Some(x) => v = x,
                // Not an option, so the text starts here.
                None => break,
            },
        }
        rest = after.trim_start();
    }
    (v, man, rest)
}

/// `None` if the program is not installed. Everything runs in `dir`, with fixed file names, so
/// that the text never shows up in a command line.
async fn speak(
    config: &Config,
    program: &Path,
    dir: &Path,
    v: &Voice,
    man: bool,
) -> Result<Option<&'static str>> {
    let mut p = Process::new(program);
    let local = program.file_name().is_some_and(|n| n.to_string_lossy().contains("espeak"));
    let out = if local {
        if v.local.is_empty() {
            bail!("espeak-ng tidak punya bahasa {}. Pasang edge-tts untuk itu", v.code);
        }
        let voice = format!("{}{}", v.local, if man { "" } else { "+f3" });
        p.args(["-v", &voice, "-s", "150", "-b", "1", "-f", "teks.txt", "-w", "suara.wav"]);
        "suara.wav"
    } else {
        p.args(["--file", "teks.txt", "--voice", if man { v.man } else { v.woman }]);
        p.args(["--write-media", "suara.mp3"]);
        if let Some(proxy) = config.web_proxy.as_ref().filter(|p| p.starts_with("http")) {
            p.args(["--proxy", proxy]);
        }
        "suara.mp3"
    };
    let run = p.current_dir(dir).stdin(Stdio::null()).kill_on_drop(true).output();
    let done = match tokio::time::timeout(MAX_RUN, run).await.context("pembuat suara terlalu lama")? {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        other => other?,
    };
    let size = std::fs::metadata(dir.join(out)).map_or(0, |m| m.len());
    if !done.status.success() || size == 0 {
        let errors = String::from_utf8_lossy(&done.stderr);
        let line = errors.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("tanpa pesan");
        bail!("gagal membuat suara: {line}");
    }
    Ok(Some(out))
}

async fn tts(c: &Ctx) -> Result<()> {
    let (v, man, text) = parse(&c.args);
    let text = match text {
        "" => c.reply().await?.map(|m| m.text().to_string()).unwrap_or_default(),
        t => t.to_string(),
    };
    if text.trim().is_empty() {
        bail!("tulis teksnya, atau reply ke sebuah pesan");
    }
    if text.chars().count() > MAX_CHARS {
        bail!("teks terlalu panjang, maksimal {MAX_CHARS} huruf");
    }
    c.say("🗣 Membuat suara…").await?;
    let dir = Scratch::new(c)?;
    tokio::fs::write(dir.0.join("teks.txt"), &text).await?;
    let config = &c.app.config;
    let programs = match &config.tts {
        Some(p) => vec![p.as_path()],
        None => vec![Path::new("edge-tts"), Path::new("espeak-ng")],
    };
    for p in programs {
        if let Some(out) = speak(config, p, &dir.0, v, man).await? {
            return send_voice(c, &dir.0, &dir.0.join(out)).await;
        }
    }
    Err(anyhow!("belum ada pembuat suara di mesin bot: pasang espeak-ng atau edge-tts"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options() {
        let p = |s: &'static str| {
            let (v, man, t) = parse(s);
            (v.code, man, t)
        };
        assert_eq!(p("halo semua"), ("id", false, "halo semua"));
        assert_eq!(p("-en -cowok  hi\nthere"), ("en", true, "hi\nthere"));
        assert_eq!(p("-cowok"), ("id", true, ""));
        assert_eq!(p("-5 derajat"), ("id", false, "-5 derajat"));
    }

    /// Stands in for edge-tts, whose service is not reachable in tests.
    #[cfg(unix)]
    #[tokio::test]
    async fn online_program() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let program = d.path().join("edge-tts");
        std::fs::write(&program, "#!/bin/sh\necho \"$@\" > args; cat teks.txt > suara.mp3\n").unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(d.path().join("teks.txt"), "halo").unwrap();
        let config: Config = toml::from_str("api_id = 1\napi_hash = 'x'").unwrap();
        let out = speak(&config, &program, d.path(), &VOICES[0], true).await.unwrap();
        assert_eq!(out, Some("suara.mp3"));
        let args = std::fs::read_to_string(d.path().join("args")).unwrap();
        assert_eq!(args.trim(), "--file teks.txt --voice id-ID-ArdiNeural --write-media suara.mp3");
        let gone = Path::new("/tidak/ada");
        assert_eq!(speak(&config, gone, d.path(), &VOICES[0], true).await.unwrap(), None);
        let espeak = Path::new("espeak-ng");
        assert!(speak(&config, espeak, d.path(), &VOICES[2], true).await.is_err());
    }
}
