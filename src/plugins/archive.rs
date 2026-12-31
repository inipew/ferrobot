use std::fs::File;
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use grammers_client::media::Media;
use grammers_client::message::{InputMessage, Message};
use zip::result::ZipError;
use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

use super::files::{Scratch, describe, free_path, is_secret, protected, save, upload};
use crate::app::App;
use crate::cmd;
use crate::ctx::{Ctx, split_first};
use crate::plugin::{Command, Plugin};
use crate::ui::{Text, code, raw};
use crate::util::{esc, fmt_bytes, safe_file_name};

/// Close to the largest file Telegram accepts.
const MAX_TOTAL: u64 = 1900 * 1024 * 1024;
const MAX_FILES: usize = 2000;
/// Files that `unzip kirim` posts.
const MAX_SENT: usize = 10;

/// ZIP archives.
pub struct Archives;

impl Plugin for Archives {
    fn name(&self) -> &'static str {
        "archive"
    }
    fn commands(&self) -> Vec<Command> {
        vec![
            cmd!(
                Owner,
                ["zip"],
                "[nama]",
                "Jadikan file yang di-reply ZIP; dari sebuah album, semuanya. Tanpa reply: zip <path> untuk file atau folder di mesin bot",
                pack
            ),
            cmd!(
                Owner,
                ["unzip"],
                "[kirim] [sandi]",
                "Ekstrak ZIP yang di-reply ke folder downloads. Dengan kirim: isinya dikirim ke chat, paling banyak 10 file",
                unpack
            ),
        ]
    }
}

/// All messages of the album that `m` belongs to.
pub async fn album(c: &Ctx, m: Message) -> Result<Vec<Message>> {
    let Some(group) = m.grouped_id() else { return Ok(vec![m]) };
    // An album has at most 10 parts with IDs in a row.
    let ids: Vec<i32> = (m.id() - 9..=m.id() + 9).filter(|id| *id > 0).collect();
    let found = c.app.client.get_messages_by_id(c.chat().await?, &ids).await?;
    Ok(found.into_iter().flatten().filter(|x| x.grouped_id() == Some(group)).collect())
}

/// Files below `path` with their names in the archive. Links and logins are left out.
fn collect(app: &App, path: &Path) -> Result<Vec<(PathBuf, String)>> {
    let path = path.canonicalize().with_context(|| path.display().to_string())?;
    let data = app.config.data_dir.canonicalize()?;
    if data.starts_with(&path) {
        bail!("folder itu berisi data dan login bot, jadi tidak boleh dikirim");
    }
    if path.is_file() {
        if is_secret(app, &path) {
            bail!("file itu tidak boleh dikirim: isinya akses penuh ke akunmu");
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        return Ok(vec![(path, name)]);
    }
    let root = path.parent().unwrap_or(&path).to_path_buf();
    let (mut out, mut todo) = (vec![], vec![path]);
    while let Some(dir) = todo.pop() {
        for e in std::fs::read_dir(&dir)? {
            let e = e?;
            let (kind, p) = (e.file_type()?, e.path());
            if kind.is_dir() {
                todo.push(p);
            } else if kind.is_file() && !is_secret(app, &p) {
                let name = p.strip_prefix(&root)?.components();
                let name: Vec<_> = name.map(|x| x.as_os_str().to_string_lossy()).collect();
                let name = name.join("/");
                out.push((p, name));
                if out.len() > MAX_FILES {
                    bail!("terlalu banyak file, maksimal {MAX_FILES}");
                }
            }
        }
    }
    out.sort();
    Ok(out)
}

fn write_zip(files: &[(PathBuf, String)], to: &Path) -> Result<()> {
    let mut total = 0;
    let mut zip = ZipWriter::new(File::create_new(to)?);
    for (path, name) in files {
        let mut input = File::open(path)?;
        let size = input.metadata()?.len();
        total += size;
        if total > MAX_TOTAL {
            bail!("isinya terlalu besar, maksimal {}", fmt_bytes(MAX_TOTAL));
        }
        zip.start_file(name, SimpleFileOptions::default().large_file(size > u32::MAX as u64 / 2))?;
        std::io::copy(&mut input, &mut zip)?;
    }
    zip.finish()?;
    Ok(())
}

async fn pack(c: &Ctx) -> Result<()> {
    let dir = Scratch::new(c)?;
    let (files, default) = match c.reply().await? {
        Some(m) => {
            let input = dir.0.join("isi");
            std::fs::create_dir(&input)?;
            let mut files = vec![];
            for m in album(c, m).await? {
                if protected(&m) && !c.app.is_mine(&m) {
                    bail!("pemilik chat itu melarang menyimpan konten");
                }
                let Some(media) = m.media() else { continue };
                let Some((name, size)) = describe(&media, m.id()) else { continue };
                let path = free_path(&input, &safe_file_name(&name));
                save(c, &media, &path, &name, size).await?;
                let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                files.push((path, name));
            }
            let first = files.first().context("pesan itu tidak punya file")?.1.clone();
            (files, first)
        }
        None if c.args.is_empty() => bail!("reply ke sebuah file, atau tulis path-nya"),
        None => {
            let (app, path) = (c.app.clone(), PathBuf::from(&c.args));
            let name = path.canonicalize().ok();
            let name = name.as_deref().and_then(Path::file_name).unwrap_or_default();
            let name = name.to_string_lossy().into_owned();
            let files = tokio::task::spawn_blocking(move || collect(&app, &path)).await??;
            if files.is_empty() {
                bail!("folder itu tidak berisi file");
            }
            (files, name)
        }
    };
    let named = c.reply().await?.is_some() && !c.args.is_empty();
    let name = safe_file_name(if named { &c.args } else { &default });
    let stem = match named && !name.to_lowercase().ends_with(".zip") {
        true => name.clone(),
        false => Path::new(&name).file_stem().unwrap_or_default().to_string_lossy().into_owned(),
    };
    let name = format!("{stem}.zip");
    c.say(format!("🗜 Membuat <code>{}</code>…", esc(&name))).await?;
    let out = dir.0.join("hasil.zip");
    let to = out.clone();
    let n = files.len();
    tokio::task::spawn_blocking(move || write_zip(&files, &to)).await??;
    let up = upload(c, &out, &name).await?;
    let msg = InputMessage::new().text(format!("🗜 {n} file")).document(up).reply_to(c.anchor());
    c.app.client.send_message(c.chat().await?, msg).await?;
    c.delete_command().await
}

fn explain(e: ZipError) -> anyhow::Error {
    match e {
        ZipError::InvalidPassword => anyhow!("sandinya salah"),
        ZipError::UnsupportedArchive(m) if m == ZipError::PASSWORD_REQUIRED => {
            anyhow!("ZIP itu bersandi: unzip <sandi>")
        }
        ZipError::UnsupportedArchive(m) => anyhow!("jenis ZIP itu tidak didukung: {m}"),
        ZipError::InvalidArchive(_) => anyhow!("itu bukan file ZIP, atau rusak"),
        other => other.into(),
    }
}

/// Unpacks into `dir` and returns the files in it, relative to `dir`, with their sizes.
///
/// The archive comes from a stranger: names may point outside, links may lead there, and the
/// sizes it states may be lies, so what counts is what really comes out.
pub fn extract<R: Read + Seek>(
    input: R,
    dir: &Path,
    password: Option<&str>,
    max: u64,
) -> Result<Vec<(PathBuf, u64)>> {
    let mut zip = ZipArchive::new(input).map_err(explain)?;
    if zip.len() > MAX_FILES {
        bail!("terlalu banyak file di dalamnya, maksimal {MAX_FILES}");
    }
    let (mut out, mut left) = (vec![], max);
    for i in 0..zip.len() {
        let entry = match password {
            Some(p) => zip.by_index_decrypt(i, p.as_bytes()),
            None => zip.by_index(i),
        };
        let mut entry = entry.map_err(explain)?;
        if entry.is_dir() || entry.is_symlink() {
            continue;
        }
        let Some(name) = entry.enclosed_name() else { continue };
        let path = dir.join(&name);
        std::fs::create_dir_all(path.parent().unwrap_or(dir))?;
        // `create_new`: the same name twice must not overwrite.
        let mut file = File::create_new(&path).with_context(|| name.display().to_string())?;
        // Reading fails for a wrong password too, when the checksum does not match.
        let n = std::io::copy(&mut (&mut entry).take(left + 1), &mut file)
            .with_context(|| format!("{} rusak, atau sandinya salah", name.display()))?;
        file.flush()?;
        if n > left {
            bail!("isinya terlalu besar, maksimal {}", fmt_bytes(max));
        }
        left -= n;
        out.push((name, n));
    }
    if out.is_empty() {
        bail!("tidak ada file di dalamnya");
    }
    Ok(out)
}

async fn unpack(c: &Ctx) -> Result<()> {
    let (send, password) = match split_first(&c.args) {
        ("kirim", rest) => (true, rest.to_string()),
        _ => (false, c.args.clone()),
    };
    let r = c.need_reply().await?;
    if protected(&r) && !c.app.is_mine(&r) {
        bail!("pemilik chat itu melarang menyimpan konten");
    }
    let Some(media @ Media::Document(_)) = r.media() else { bail!("reply ke file ZIP") };
    let (name, size) = describe(&media, r.id()).context("reply ke file ZIP")?;
    if size.is_some_and(|s| s > MAX_TOTAL) {
        bail!("file itu terlalu besar, maksimal {}", fmt_bytes(MAX_TOTAL));
    }
    let dir = Scratch::new(c)?;
    let input = dir.0.join("isi.zip");
    let downloads = c.app.config.downloads_dir();
    tokio::fs::create_dir_all(&downloads).await?;
    // Next to its final place, which may be on another disk than the rest of the data.
    let out = Scratch(downloads.join(format!(".unzip-{}-{:x}", c.msg.id(), fastrand::u64(..))));
    save(c, &media, &input, &name, size).await?;
    c.say(format!("📦 Mengekstrak <code>{}</code>…", esc(&name))).await?;
    std::fs::create_dir(&out.0)?;
    let to = out.0.clone();
    let files = tokio::task::spawn_blocking(move || {
        let password = Some(password.as_str()).filter(|p| !p.is_empty());
        extract(File::open(input)?, &to, password, MAX_TOTAL)
    })
    .await??;

    if send {
        if files.len() > MAX_SENT {
            bail!("isinya {} file, terlalu banyak untuk dikirim. Pakai unzip tanpa kirim", files.len());
        }
        for (path, size) in &files {
            // Telegram refuses empty files.
            if *size == 0 {
                continue;
            }
            let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let up = upload(c, &out.0.join(path), &name).await?;
            let msg = InputMessage::new().text("").document(up).reply_to(c.anchor());
            c.app.client.send_message(c.chat().await?, msg).await?;
        }
        return c.delete_command().await;
    }

    let stem = Path::new(&name).file_stem().unwrap_or_default().to_string_lossy();
    let place = free_path(&downloads, &safe_file_name(&stem));
    tokio::fs::rename(&out.0, &place).await?;
    let total = files.iter().map(|f| f.1).sum();
    let lines = files.iter().take(20).map(|(p, size)| {
        raw(format!("{} {}", code(p.display().to_string()), fmt_bytes(*size)))
    });
    let more = files.len().saturating_sub(20);
    let text = Text::new()
        .title(format!("📦 {} file, {}", files.len(), fmt_bytes(total)))
        .line(code(place.display().to_string()))
        .items(lines)
        .when(more > 0, |t| t.line(format!("…dan {more} lagi")));
    c.show(text).await
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    fn archive(add: impl FnOnce(&mut ZipWriter<Cursor<Vec<u8>>>)) -> Cursor<Vec<u8>> {
        let mut z = ZipWriter::new(Cursor::new(vec![]));
        add(&mut z);
        z.finish().unwrap()
    }

    #[test]
    fn nothing_leaves_the_folder() {
        let o = SimpleFileOptions::default();
        let z = archive(|z| {
            for name in ["a/b.txt", "../luar.txt", "/tmp/mutlak-ferrobot.txt"] {
                z.start_file(name, o).unwrap();
                z.write_all(b"x").unwrap();
            }
            z.add_symlink("tautan", "/etc", o).unwrap();
        });
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("d");
        std::fs::create_dir(&dir).unwrap();
        let files = extract(z, &dir, None, 1000).unwrap();
        assert!(files.contains(&("a/b.txt".into(), 1)));
        assert!(!root.path().join("luar.txt").exists() && !dir.join("tautan").exists());
        assert!(!Path::new("/tmp/mutlak-ferrobot.txt").exists());
    }

    #[test]
    fn bombs_and_passwords() {
        let d = tempfile::tempdir().unwrap();
        let sub = |n: &str| {
            let p = d.path().join(n);
            std::fs::create_dir(&p).unwrap();
            p
        };
        let zeros = archive(|z| {
            z.start_file("nol", SimpleFileOptions::default()).unwrap();
            z.write_all(&vec![0; 5_000_000]).unwrap();
        });
        assert!(zeros.get_ref().len() < 50_000);
        let e = extract(zeros, &sub("a"), None, 1_000_000).unwrap_err();
        assert!(e.to_string().contains("terlalu besar"), "{e}");
        assert!(std::fs::metadata(d.path().join("a/nol")).unwrap().len() <= 1_000_001);

        let locked = archive(|z| {
            let o = SimpleFileOptions::default().with_aes_encryption(zip::AesMode::Aes256, "kunci");
            z.start_file("x", o).unwrap();
            z.write_all(b"isi").unwrap();
        });
        let run = |n: &str, p| extract(locked.clone(), &sub(n), p, 1000).map_err(|e| e.to_string());
        assert!(run("b", None).unwrap_err().contains("bersandi"));
        assert!(run("c", Some("salah")).unwrap_err().contains("salah"));
        assert_eq!(run("d", Some("kunci")).unwrap().len(), 1);
        assert!(extract(Cursor::new(b"bukan zip".to_vec()), d.path(), None, 9).is_err());
    }
}
