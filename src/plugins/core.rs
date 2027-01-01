use std::fmt::Write;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use grammers_client::tl;
use grammers_session::types::{PeerKind, PeerRef};

use super::status::{load, proc_bytes};
use crate::app::{App, Control, LOG};
use crate::ctx::{Ctx, peer_name, reply_id_of, split_first};
use crate::dispatch::{ALIAS, SUDO};
use crate::plugin::{Access, ActionFn, Answer, Command, Plugin, Press};
use crate::tasks::Task;
use crate::ui::{Button, CLOSE, Keyboard, Text, View, b, code, prose, raw};
use crate::util::{esc, fmt_bytes, fmt_duration};
use crate::{action, cmd};

pub struct Core;

impl Plugin for Core {
    fn name(&self) -> &'static str {
        "core"
    }
    fn commands(&self) -> Vec<Command> {
        vec![
            cmd!(
                Sudo,
                ["help"],
                "[perintah|plugin|kelompok]",
                "Tampilkan menu perintah, isi satu plugin, atau detail satu perintah",
                help
            ),
            cmd!(Sudo, ["ping"], "", "Ukur kecepatan respons Telegram", ping),
            cmd!(Sudo, ["alive"], "", "Tampilkan status userbot dan mesinnya", alive),
            cmd!(
                Owner,
                ["sudo"],
                "[add|del]",
                "Atur siapa saja yang boleh memakai sebagian perintahmu",
                sudo
            ),
            cmd!(
                Owner,
                ["alias"],
                "[nama] [perintah]",
                "Buat singkatan perintah, misalnya `.alias b ban 1d`",
                alias
            ),
            cmd!(Owner, ["unalias"], "<nama>", "Hapus singkatan perintah", unalias),
            cmd!(Owner, ["tasks"], "", "Tampilkan perintah yang sedang berjalan", tasks),
            cmd!(
                Owner,
                ["cancel"],
                "[nomor|semua]",
                "Batalkan perintah yang sedang berjalan. Balas pesannya, atau pakai nomor dari `.tasks`",
                cancel
            ),
            cmd!(Owner, ["logs"], "", "Kirim log program ke chat log", logs),
            cmd!(
                Owner,
                ["logchat"],
                "[sini|saved|baru]",
                "Pilih chat tujuan untuk ringkasan, backup, dan salinan media",
                logchat
            ),
            cmd!(Owner, ["restart"], "", "Mulai ulang userbot", restart),
            cmd!(Owner, ["shutdown"], "", "Matikan userbot", shutdown),
        ]
    }
    fn actions(&self) -> Vec<(&'static str, ActionFn)> {
        vec![
            action!("help", press_help),
            action!("alive", press_alive),
            action!("tasks", press_tasks),
            action!("task", press_task),
        ]
    }
}

/// The groups of the help menu: no more than fit on a phone at once, in alphabetical order.
const GROUPS: &[(&str, &[&str])] = &[
    (
        "Grup",
        &[
            "admin",
            "antispam",
            "captcha",
            "filters",
            "globals",
            "greetings",
            "guard",
            "nightmode",
            "warns",
        ],
    ),
    (
        "Pesan",
        &[
            "afk",
            "botpm",
            "notes",
            "pmpermit",
            "reminders",
            "schedule",
            "snips",
            "taglog",
            "whisper",
        ],
    ),
    ("Media", &["archive", "clips", "files", "ocr", "pdf", "pictures", "stickers", "tts", "ytdlp"]),
    ("Alat", &["ai", "feeds", "internet", "misc", "profile", "scripts", "shell"]),
    ("Sistem", &["autodel", "backup", "core", "deps", "speedtest", "status", "sysinfo", "update"]),
];

/// Leads to a group instead of a plugin.
const GROUP: char = '@';

fn group_button(name: &str) -> Button {
    Button::call(format!("• {name} •"), "help", format!("{GROUP}{}", name.to_lowercase()))
}

/// The last row, which leads one step up.
fn back(keys: Keyboard, to: &str) -> Keyboard {
    keys.row([Button::call("« Kembali", "help", to), Button::call("• Tutup •", CLOSE, "")])
}

/// `admin: ban kick mute`, for where there are no buttons.
fn summary(app: &App, plugins: &[&str]) -> Vec<String> {
    let all = &app.registry.plugins;
    let found = plugins.iter().filter_map(|n| all.iter().find(|(p, _)| p.name() == *n));
    let line = |(p, cmds): &(Box<dyn Plugin>, Vec<Command>)| {
        let names: Vec<_> = cmds.iter().map(|c| code(c.names[0]).to_string()).collect();
        format!("{}: {}", b(p.name()), names.join(" "))
    };
    found.map(line).collect()
}

fn details(app: &App) -> crate::ui::Html {
    let p = app.config.prefix;
    raw(format!("Detail: {} atau {}", code(format!("{p}help ban")), code(format!("{p}help admin"))))
}

/// The main menu.
pub fn menu(app: &App) -> View {
    let scripts = app.scripts.list();
    let plugins = &app.registry.plugins;
    let total: usize = plugins.iter().map(|(_, c)| c.len()).sum();
    let text = Text::new()
        .title("🦀 Menu bantuan Ferrobot")
        .blank()
        .field("Pemilik", app.me.name.as_str())
        .field("Plugin", plugins.len().to_string())
        .field("Command", total.to_string())
        .field("Script", scripts.len().to_string());
    let mut buttons: Vec<_> = GROUPS.iter().map(|(name, _)| group_button(name)).collect();
    if !scripts.is_empty() {
        buttons.push(Button::call("• Skrip kamu •", "help", OWN_SCRIPTS));
    }
    let keys = Keyboard::new().grid(2, buttons).row([Button::call("• Tutup •", CLOSE, "")]);

    let mut full = Text::new().title("🦀 Ferrobot");
    for (name, plugins) in GROUPS {
        full = full.section(*name);
        full = summary(app, plugins).into_iter().fold(full, |t, l| t.line(raw(l)));
    }
    if !scripts.is_empty() {
        let names: Vec<_> = scripts.iter().map(|(n, _)| code(n).to_string()).collect();
        full = full.section("Skrip kamu").line(raw(names.join(" ")));
    }
    View::new(text).keys(keys).without_buttons(full.blank().line(details(app)))
}

/// The plugins of one group.
fn group_page(app: &App, name: &str) -> Option<View> {
    let (name, plugins) = GROUPS.iter().find(|(n, _)| n.to_lowercase() == name)?;
    let commands: usize = plugins
        .iter()
        .filter_map(|n| app.registry.plugins.iter().find(|(p, _)| p.name() == *n))
        .map(|(_, c)| c.len())
        .sum();
    let text = Text::new()
        .title(*name)
        .blank()
        .field("Plugin", plugins.len().to_string())
        .field("Command", commands.to_string());
    let buttons = plugins.iter().map(|n| Button::call(format!("✘ {n} ✘"), "help", *n));
    let keys = back(Keyboard::new().grid(2, buttons), "");
    let full = summary(app, plugins)
        .into_iter()
        .fold(Text::new().title(*name).blank(), |t, l| t.line(raw(l)));
    Some(View::new(text).keys(keys).without_buttons(full.blank().line(details(app))))
}

/// Menu entry for the user's own scripts.
const OWN_SCRIPTS: &str = "skrip kamu";

/// The commands of one plugin.
fn plugin_page(app: &App, name: &str, page: usize) -> Option<View> {
    let p = app.config.prefix;
    let mut text = Text::new().title(name);
    let entry =
        |t: Text, line: String, help: &str| t.blank().line(code(line.trim())).line(prose(help, p));
    if name == OWN_SCRIPTS {
        for (n, help) in app.scripts.list() {
            text = entry(text, format!("{p}{n}"), &help);
        }
    } else {
        let (_, cmds) = app.registry.plugins.iter().find(|(x, _)| x.name() == name)?;
        for cmd in cmds {
            text = entry(text, format!("{p}{} {}", cmd.names[0], cmd.usage), cmd.help);
        }
    }
    let mut view = View::paged(&text, page, "help", name);
    let group = GROUPS.iter().find(|(_, all)| all.contains(&name));
    let up = group.map(|(g, _)| format!("{GROUP}{}", g.to_lowercase())).unwrap_or_default();
    view.keys = back(view.keys, &up);
    Some(view)
}

const GONE: &str = "menu itu sudah tidak ada";

async fn press_help(p: &Press) -> Result<Answer> {
    if p.arg.is_empty() {
        return Ok(Answer::View(menu(&p.app)));
    }
    if let Some(name) = p.arg.strip_prefix(GROUP) {
        return group_page(&p.app, name).map(Answer::View).context(GONE);
    }
    let (name, page) = p.page();
    plugin_page(&p.app, name, page).map(Answer::View).context(GONE)
}

async fn help(c: &Ctx) -> Result<()> {
    let p = c.app.config.prefix;
    let wanted = c.args.trim_start_matches(p).to_lowercase();
    if wanted.is_empty() {
        return c.show(menu(&c.app)).await;
    }
    // Checked first: the page of a plugin includes the command of the same name.
    if let Some(view) = plugin_page(&c.app, &wanted, 0) {
        return c.show(view).await;
    }
    let Some(cmd) = c.app.registry.find(&wanted) else {
        if let Some((n, h)) = c.app.scripts.list().into_iter().find(|(n, _)| *n == wanted) {
            return c.show(Text::new().line(code(format!("{p}{n}"))).line(prose(&h, p))).await;
        }
        if let Some(view) = group_page(&c.app, &wanted) {
            return c.show(view).await;
        }
        match c.app.registry.similar(&wanted) {
            Some(s) => bail!("tidak ada perintah {wanted}. Maksudmu `.{s}`?"),
            None => bail!("tidak ada perintah {wanted}"),
        }
    };
    let others = cmd.names[1..].join(", ");
    let text = Text::new()
        .line(code(format!("{p}{} {}", cmd.names[0], cmd.usage).trim()))
        .line(prose(cmd.help, p))
        .field_opt("Alias", (!others.is_empty()).then_some(others))
        .when(cmd.access == Access::Sudo, |t| t.hint("Juga bisa dipakai pengguna sudo."));
    c.show(text).await
}

async fn ping(c: &Ctx) -> Result<()> {
    // By whole seconds and two clocks, so a small difference means nothing. An edited command
    // is as old as its message.
    let late = c.app.now().timestamp().as_second() - c.msg.date().as_second();
    let late = (c.msg.edit_date().is_none() && late >= 2)
        .then(|| format!("\nTerlambat diterima: <code>{late} detik</code>"));
    let limited =
        crate::limits::last().filter(|l| l.at.elapsed() < Duration::from_secs(600)).map(|l| {
            let ago = fmt_duration(l.at.elapsed());
            let wait = fmt_duration(l.wait);
            format!(
                "\n⏳ Dibatasi Telegram {ago} lalu: tunggu <code>{wait}</code> ({})",
                esc(l.request)
            )
        });
    let t = Instant::now();
    c.app.client.invoke(&tl::functions::help::GetNearestDc {}).await?;
    let rpc = t.elapsed();
    let t = Instant::now();
    c.say("🏓 …").await?;
    let edit = t.elapsed();
    c.say(format!(
        "🏓 <b>Pong</b>\nRPC: <code>{} ms</code>\nEdit: <code>{} ms</code>{}{}",
        rpc.as_millis(),
        edit.as_millis(),
        late.unwrap_or_default(),
        limited.unwrap_or_default()
    ))
    .await
}

fn status(app: &App) -> View {
    // Linux and Android only; other systems just leave these fields out.
    let mem = |key| proc_bytes("/proc/meminfo", key);
    let memory = mem("MemTotal:").zip(mem("MemAvailable:"));
    let mut text = Text::new()
        .title(concat!("🦀 Ferrobot ", env!("CARGO_PKG_VERSION")))
        .field("Akun", app.me.name.as_str())
        .field("Uptime", fmt_duration(app.started.elapsed()))
        .field(
            "Bot asisten",
            match app.assistant.get() {
                Some(a) => format!("@{}", a.username),
                None => "tidak aktif".into(),
            },
        )
        .section("Mesin")
        .field("Platform", format!("{} {}", std::env::consts::OS, std::env::consts::ARCH))
        .field_opt("Load", load())
        .field_opt("RAM bot", proc_bytes("/proc/self/status", "VmRSS:").map(fmt_bytes));
    if let Some((total, free)) = memory {
        let used = total.saturating_sub(free);
        text = text
            .field("RAM mesin", format!("{} / {}", fmt_bytes(used), fmt_bytes(total)))
            .bar(used, total);
    }
    let keys = Keyboard::new().row([
        Button::call("🔄 Segarkan", "alive", ""),
        Button::call("🩺 Periksa", "status", ""),
        Button::call("📖 Command", "help", ""),
    ]);
    View::new(text).keys(keys.close())
}

async fn alive(c: &Ctx) -> Result<()> {
    c.show(status(&c.app)).await
}

async fn press_alive(p: &Press) -> Result<Answer> {
    Ok(Answer::View(status(&p.app)))
}

/// Where summaries, notices, backups and media copies go.
async fn logchat(c: &Ctx) -> Result<()> {
    let id = c.msg.peer_id();
    let set = |peer: PeerRef| c.app.store.set(LOG, "chat", &peer);
    match c.args.as_str() {
        "" => {}
        "sini" if id.kind() == PeerKind::User && id != c.app.me.id => {
            bail!("log berisi data pribadimu, jadi tidak bisa dikirim ke PM orang lain")
        }
        "sini" => set(c.chat().await?)?,
        "saved" => set(c.app.me.peer)?,
        "baru" => drop(c.app.store.remove(LOG, "chat")?),
        _ => bail!("pilihannya `.logchat sini`, `.logchat saved`, atau `.logchat baru`"),
    }
    let now = if c.args == "baru" {
        c.app.log("📒 Log Ferrobot dikirim ke sini").await?;
        "channel baru \"Ferrobot Log\"".to_string()
    } else {
        match c.app.store.get::<PeerRef>(LOG, "chat") {
            Some(p) if p.id == c.app.me.id => "Saved Messages".into(),
            Some(p) => peer_name(&c.app.client.resolve_peer(p).await?),
            None => "belum ada, channel \"Ferrobot Log\" dibuat saat pertama dibutuhkan".into(),
        }
    };
    let text = Text::new().title("📒 Chat log").field("Tujuan", now).when(c.args == "sini", |t| {
        t.hint("Semua anggota chat ini bisa melihat ringkasan AFK, backup, dan notes bermedia.")
    });
    c.show(text).await
}

async fn sudo(c: &Ctx) -> Result<()> {
    let (action, _) = split_first(&c.args);
    match action {
        "" => {
            let mut out = String::from("<b>Sudo user</b>");
            for id in c.app.store.keys(SUDO) {
                let name: String = c.app.store.get(SUDO, &id).unwrap_or_default();
                write!(out, "\n• {} <code>{id}</code>", esc(&name))?;
            }
            write!(out, "\n\nReply: <code>{}sudo add</code>", c.app.config.prefix)?;
            c.say(out).await
        }
        "add" | "del" => {
            // Reply only: a permission this broad should not hinge on a typed name.
            if c.reply().await?.is_none() {
                bail!("balas pesan orangnya");
            }
            let t = c.other_target().await?;
            let key = t.peer.id.to_string();
            if action == "add" {
                c.app.store.set(SUDO, &key, &t.name)?;
                c.say(format!("✅ {} sekarang menjadi pengguna sudo", t.link())).await
            } else {
                c.app.store.remove(SUDO, &key)?;
                c.say(format!("✅ {} bukan lagi pengguna sudo", t.link())).await
            }
        }
        _ => bail!("pilihannya `.sudo add` atau `.sudo del`, sambil membalas pesan orangnya"),
    }
}

async fn alias(c: &Ctx) -> Result<()> {
    let p = c.app.config.prefix;
    let (name, target) = split_first(&c.args);
    let name = name.trim_start_matches(p).to_lowercase();
    if name.is_empty() {
        let mut out = String::from("<b>Alias</b>");
        for k in c.app.store.keys(ALIAS) {
            let t: String = c.app.store.get(ALIAS, &k).unwrap_or_default();
            write!(out, "\n<code>{p}{}</code> → <code>{p}{}</code>", esc(&k), esc(&t))?;
        }
        write!(out, "\n\nContoh: <code>{p}alias b ban 1d</code>")?;
        return c.say(out).await;
    }
    let target = target.trim_start_matches(p);
    let command = split_first(target).0.to_lowercase();
    if !crate::script::valid_name(&name) {
        bail!("nama alias hanya boleh berisi huruf kecil, angka, dan _");
    }
    if c.app.is_reserved(&name) || c.app.scripts.has(&name) {
        bail!("{name} sudah dipakai sebagai nama perintah");
    }
    if !c.app.is_reserved(&command) && !c.app.scripts.has(&command) {
        bail!("tidak ada perintah {command}");
    }
    c.app.store.set(ALIAS, &name, &target)?;
    c.say(format!("✅ <code>{p}{name}</code> → <code>{p}{}</code>", esc(target))).await
}

async fn unalias(c: &Ctx) -> Result<()> {
    let name = c.args.trim_start_matches(c.app.config.prefix).to_lowercase();
    if !c.app.store.remove(ALIAS, &name)? {
        bail!("tidak ada alias {name}");
    }
    c.say(format!("🗑 Alias <code>{}</code> dihapus", esc(&name))).await
}

/// Whether a task is the very command asking.
fn is_self(c: &Ctx, t: &Task) -> bool {
    t.chat == c.msg.peer_id() && t.message == c.msg.id()
}

fn task_list(list: Vec<Task>) -> View {
    if list.is_empty() {
        return Text::new().line("Tidak ada perintah yang sedang berjalan").into();
    }
    let mut text = Text::new().title("Sedang berjalan");
    for t in &list {
        let time = fmt_duration(t.started.elapsed());
        text = text.line(format!("{}. {} ({time})", t.id, t.label));
    }
    let stop = |t: &Task| Button::call(format!("🛑 {}", t.id), "task", t.id.to_string());
    let keys = Keyboard::new()
        .grid(4, list.iter().map(stop))
        .row([Button::call("🔄 Segarkan", "tasks", ""), Button::call("✖️ Tutup", CLOSE, "")]);
    View::new(text).keys(keys)
}

async fn tasks(c: &Ctx) -> Result<()> {
    let list = c.app.tasks.list().into_iter().filter(|t| !is_self(c, t)).collect();
    c.show(task_list(list)).await
}

async fn press_tasks(p: &Press) -> Result<Answer> {
    Ok(Answer::View(task_list(p.app.tasks.list())))
}

async fn press_task(p: &Press) -> Result<Answer> {
    let id: u32 = p.arg.parse()?;
    let stopped = p.app.tasks.cancel(|t| t.id == id);
    Ok(Answer::Toast(match stopped.first() {
        Some(name) => format!("Dibatalkan: {name}"),
        None => "Sudah selesai".into(),
    }))
}

async fn cancel(c: &Ctx) -> Result<()> {
    let replied = reply_id_of(&c.msg);
    let stopped = match c.args.as_str() {
        "semua" => c.app.tasks.cancel(|t| !is_self(c, t)),
        "" => {
            let id = replied.context("balas perintahnya, atau tulis nomor dari `.tasks`")?;
            c.app.tasks.cancel(|t| t.chat == c.msg.peer_id() && t.message == id)
        }
        n => {
            let n: u32 = n.parse().context("tulis nomor dari `.tasks`. Contoh: `.cancel 3`")?;
            c.app.tasks.cancel(|t| t.id == n && !is_self(c, t))
        }
    };
    if stopped.is_empty() {
        bail!("tidak ada yang bisa dibatalkan");
    }
    c.say(format!("🛑 Dibatalkan: {}", esc(&stopped.join(", ")))).await
}

async fn logs(c: &Ctx) -> Result<()> {
    let text = crate::logs::recent();
    if text.is_empty() {
        return c.say("Belum ada log").await;
    }
    c.app.log_file("ferrobot.log", text.as_bytes()).await?;
    c.say("📜 Log sudah dikirim ke chat log").await
}

async fn restart(c: &Ctx) -> Result<()> {
    if cfg!(not(unix)) {
        bail!("restart hanya didukung di Linux dan Android");
    }
    c.say("♻️ Memulai ulang…").await?;
    c.app.store.set("core", "restarted_from", &(c.chat().await?, c.msg.id()))?;
    c.app.control.send(Control::Restart).await?;
    Ok(())
}

async fn shutdown(c: &Ctx) -> Result<()> {
    c.say("👋 Userbot dimatikan").await?;
    c.app.control.send(Control::Shutdown).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_plugin_is_in_one_group() {
        let mut listed: Vec<_> = GROUPS.iter().flat_map(|(_, all)| all.iter().copied()).collect();
        let mut real: Vec<_> = crate::plugins::all().iter().map(|p| p.name()).collect();
        listed.sort_unstable();
        real.sort_unstable();
        assert_eq!(listed, real);
        for (name, all) in GROUPS {
            assert!(all.is_sorted() && all.len() <= 10, "{name}");
        }
    }
}
