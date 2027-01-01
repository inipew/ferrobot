use std::sync::Arc;

use anyhow::{Context, Result, bail};

use super::files::may_save;
use crate::app::App;
use crate::assistant::Assistant;
use crate::botchat::{Item, RESERVED, Share, file_of};
use crate::ctx::{Ctx, html_of, split_first};
use crate::plugin::{ActionFn, Answer, Command, Plugin, Press};
use crate::ui::{Button, Keyboard, Text, View, code, link, plain, raw, truncate};
use crate::util::esc;
use crate::{action, cmd};

/// Files behind one link.
const PER_LINK: usize = 10;

/// Settings of what the helper bot does for other people, see `botchat`.
pub struct BotPm;

impl Plugin for BotPm {
    fn name(&self) -> &'static str {
        "botpm"
    }
    fn commands(&self) -> Vec<Command> {
        vec![
            cmd!(
                Owner,
                ["botpm"],
                "[on|off]",
                "Teruskan pesan orang ke bot asisten, lalu balas di sana untuk menjawab. Di chat bot tersedia /ban, /unban, dan /info",
                botpm
            ),
            cmd!(
                Owner,
                ["botcmd"],
                "<nama> [teks]",
                "Buat perintah untuk bot asisten dari teks atau pesan yang dibalas. Isian, tombol, dan variasi sama seperti di `.save`. Pakai nama start untuk pesan sapaan",
                add
            ),
            cmd!(Owner, ["botcmds"], "", "Tampilkan daftar perintah bot asisten", list),
            cmd!(Owner, ["delbotcmd"], "<nama>", "Hapus perintah bot asisten", remove),
            cmd!(
                Owner,
                ["share"],
                "[kode]",
                "Buat link untuk pesan atau file yang dibalas. Siapa pun yang punya link itu bisa mengambilnya. Kalau kodenya sudah ada, isinya ditambah, paling banyak 10",
                share
            ),
            cmd!(Owner, ["shares"], "", "Tampilkan daftar link", shares),
            cmd!(Owner, ["unshare"], "<kode>", "Matikan sebuah link", unshare),
        ]
    }
    fn actions(&self) -> Vec<(&'static str, ActionFn)> {
        vec![action!("botpm", press), action!("botban", ban)]
    }
}

fn bot(app: &App) -> Result<Arc<Assistant>> {
    app.assistant
        .get()
        .cloned()
        .context("perlu bot asisten. Isi bot_token di config.toml, caranya ada di README")
}

fn panel(app: &App, bot: &Assistant) -> View {
    let on = bot.relays(app);
    let count = |ns: String| app.store.keys(&ns).len().to_string();
    let text = Text::new()
        .title(format!("📨 @{}", bot.username))
        .switch("Teruskan pesan orang ke kamu", on)
        .field("Command", count(bot.ns_commands()))
        .field("Link", count(bot.ns_shares()))
        .field("Diblokir", count(bot.ns_banned()))
        .hint("Ubah dengan botpm on atau botpm off.");
    let arg = if on { "off" } else { "on" };
    View::new(text)
        .keys(Keyboard::new().row([Button::toggle("Teruskan pesan", on, "botpm", arg)]).close())
}

async fn switch(app: &App, bot: &Assistant, to: &str) -> Result<()> {
    let on = match to {
        "on" => true,
        "off" => false,
        _ => bail!("pilihannya `.botpm on` atau `.botpm off`"),
    };
    if on && !bot.relays(app) {
        // Otherwise messages from other people would get lost.
        let hello =
            View::html("📨 Pesan orang ke bot ini akan muncul di sini. Balas untuk menjawab.");
        if let Err(e) = bot.tell_owner(app, &hello).await {
            tracing::warn!("{e:#}");
            bail!("bot belum bisa menulis kepadamu. Buka @{}, lalu tekan Start", bot.username);
        }
    }
    app.store.set(&bot.ns(), "on", &on)
}

async fn botpm(c: &Ctx) -> Result<()> {
    let bot = bot(&c.app)?;
    if !c.args.is_empty() {
        switch(&c.app, &bot, &c.args).await?;
    }
    c.show(panel(&c.app, &bot)).await
}

async fn press(p: &Press) -> Result<Answer> {
    let bot = bot(&p.app)?;
    switch(&p.app, &bot, &p.arg).await?;
    Ok(Answer::View(panel(&p.app, &bot)))
}

async fn ban(p: &Press) -> Result<Answer> {
    let id = p.arg.parse().ok().and_then(grammers_session::types::PeerId::user);
    Ok(Answer::View(View::html(bot(&p.app)?.ban(&p.app, id.context("ID tidak valid")?)?)))
}

/// Takes the replied message, with its file handed to the bot, else `text`.
async fn capture(c: &Ctx, bot: &Assistant, text: &str) -> Result<Item> {
    let Some(r) = c.reply().await? else {
        if text.is_empty() {
            bail!("isinya belum ada. Tulis setelah perintahnya, atau balas sebuah pesan");
        }
        return Ok(Item { html: esc(text), media: None });
    };
    may_save(&c.app, &r)?;
    let (html, file) = (html_of(&r), file_of(&r));
    if html.is_empty() && file.is_none() {
        bail!("jenis pesan itu tidak bisa disimpan");
    }
    let media = match file {
        Some(f) => Some(bot.save_file(&c.app, &f).await?),
        None => None,
    };
    Ok(Item { html, media })
}

async fn add(c: &Ctx) -> Result<()> {
    let bot = bot(&c.app)?;
    let (name, text) = split_first(&c.args);
    let name = name.trim_start_matches('/').to_lowercase();
    let valid = (1..=32).contains(&name.len())
        && name.chars().all(|x| x.is_ascii_alphanumeric() || x == '_');
    if !valid {
        bail!("nama perintah terdiri dari 1–32 huruf, angka, atau garis bawah");
    }
    if RESERVED.contains(&name.as_str()) {
        bail!("/{name} sudah dipakai bot untuk pemiliknya");
    }
    let item = capture(c, &bot, text).await?;
    c.app.store.set(&bot.ns_commands(), &name, &item)?;
    publish(c, &bot).await;
    c.say(format!("🤖 /{name} tersimpan di @{}", bot.username)).await
}

/// The commands work without the list, so a failure is not the user's problem.
async fn publish(c: &Ctx, bot: &Assistant) {
    if let Err(e) = bot.publish_commands(&c.app).await {
        tracing::warn!("daftar perintah bot tidak bisa diperbarui: {e:#}");
    }
}

async fn list(c: &Ctx) -> Result<()> {
    let bot = bot(&c.app)?;
    let names = c.app.store.keys(&bot.ns_commands());
    if names.is_empty() {
        return c.say("Bot asisten belum punya perintah").await;
    }
    let names = names.iter().map(|n| code(format!("/{n}")));
    c.show(Text::new().title(format!("Command @{}", bot.username)).items(names)).await
}

async fn remove(c: &Ctx) -> Result<()> {
    let bot = bot(&c.app)?;
    let name = c.args.trim_start_matches('/').to_lowercase();
    if !c.app.store.remove(&bot.ns_commands(), &name)? {
        bail!("tidak ada perintah /{name}");
    }
    publish(c, &bot).await;
    c.say(format!("🗑 /{} dihapus", esc(&name))).await
}

fn url(bot: &Assistant, code: &str) -> String {
    format!("https://t.me/{}?start={code}", bot.username)
}

/// The code is all that protects a link, so it must not be guessable.
fn secret() -> Result<String> {
    let mut bytes = [0u8; 12];
    getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

async fn share(c: &Ctx) -> Result<()> {
    let bot = bot(&c.app)?;
    let code = match c.args.as_str() {
        "" => secret()?,
        a => a.to_string(),
    };
    let valid =
        code.len() <= 64 && code.chars().all(|x| x.is_ascii_alphanumeric() || x == '_' || x == '-');
    if !valid {
        bail!("kode terdiri dari paling banyak 64 huruf, angka, - atau _");
    }
    c.need_reply().await?;
    let ns = bot.ns_shares();
    let full = |s: &Share| s.items.len() >= PER_LINK;
    if c.app.store.get(&ns, &code).is_some_and(|s| full(&s)) {
        bail!("link itu sudah berisi {PER_LINK} pesan");
    }
    let item = capture(c, &bot, "").await?;
    let mut n = 0;
    c.app.store.update(&ns, &code, |s: &mut Share| {
        s.items.push(item);
        n = s.items.len();
    })?;
    let text = Text::new()
        .line(format!("🔗 {}", url(&bot, &code)))
        .when(n > 1, |t| t.hint(format!("Berisi {n} pesan.")));
    c.say(text.html()).await
}

async fn shares(c: &Ctx) -> Result<()> {
    let bot = bot(&c.app)?;
    let ns = bot.ns_shares();
    let codes = c.app.store.keys(&ns);
    if codes.is_empty() {
        return c.say("Belum ada link").await;
    }
    let lines = codes.iter().filter_map(|code| {
        let s: Share = c.app.store.get(&ns, code)?;
        let text = s.items.iter().map(|i| plain(&i.html)).find(|t| !t.trim().is_empty());
        let about = truncate(&text.unwrap_or_else(|| "file".into()).replace('\n', " "), 40);
        let (n, opened) = (s.items.len(), s.opened);
        Some(raw(format!(
            "{} · {n} pesan, dibuka {opened}×\n   {}",
            link(code, &url(&bot, code)),
            esc(&about)
        )))
    });
    c.show(Text::new().title("🔗 Link").items(lines)).await
}

async fn unshare(c: &Ctx) -> Result<()> {
    let bot = bot(&c.app)?;
    // The whole link works too.
    let code = c.args.rsplit("start=").next().unwrap_or_default();
    if !c.app.store.remove(&bot.ns_shares(), code)? {
        bail!("tidak ada link dengan kode itu");
    }
    c.say("🗑 Link dimatikan. Orang yang sudah mengambil filenya tetap memilikinya.").await
}
