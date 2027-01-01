use anyhow::{Result, bail};
use async_trait::async_trait;
use grammers_client::message::InputMessage;

use crate::app::guard;
use crate::cmd;
use crate::ctx::{Ctx, html_of, split_first};
use crate::plugin::{Command, Event, Flow, Plugin};
use crate::ui::{Text, code};
use crate::util::esc;

const NS: &str = "snips";

/// Short words that expand inside the owner's own messages: `rek: $bca`.
pub struct Snips;

fn is_name(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Replaces every known `$name` outside of tags. `None` if there was none.
fn expand(html: &str, lookup: impl Fn(&str) -> Option<String>) -> Option<String> {
    let mut out = String::new();
    let (mut rest, mut hit) = (html, false);
    while let Some(i) = rest.find(['$', '<']) {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        if rest.starts_with('<') {
            let end = rest.find('>').map_or(rest.len(), |e| e + 1);
            out.push_str(&rest[..end]);
            rest = &rest[end..];
            continue;
        }
        let end = rest[1..].find(|c| !is_name(c)).map_or(rest.len(), |e| e + 1);
        match lookup(&rest[1..end].to_lowercase()) {
            Some(v) => {
                out.push_str(&v);
                hit = true;
            }
            None => out.push_str(&rest[..end]),
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    hit.then_some(out)
}

#[async_trait]
impl Plugin for Snips {
    fn name(&self) -> &'static str {
        "snips"
    }
    fn commands(&self) -> Vec<Command> {
        vec![
            cmd!(
                Owner,
                ["snip"],
                "<nama> <teks>",
                "Simpan potongan teks. Setelah itu, tulis $nama di pesan mana pun, dan teksnya disisipkan. Isinya bisa diambil dari pesan yang dibalas",
                snip
            ),
            cmd!(Owner, ["snips"], "", "Tampilkan daftar potongan teks", snips),
            cmd!(Owner, ["unsnip"], "<nama>", "Hapus sebuah potongan teks", unsnip),
        ]
    }

    async fn on_message(&self, ev: &Event<'_>) -> Result<Flow> {
        let m = ev.msg;
        if !ev.mine
            || !m.text().contains('$')
            || m.forward_header().is_some()
            || m.via_bot_id().is_some()
            // The change would take away what makes it rich.
            || m.rich_message().is_some()
        {
            return Ok(Flow::Continue);
        }
        if let Some(html) = expand(&html_of(m), |n| ev.app.store.get(NS, n)) {
            // Guarded: a saved text must not turn the message into a command.
            m.edit(InputMessage::new().html(guard(&html, ev.app.config.prefix))).await?;
        }
        Ok(Flow::Continue)
    }
}

fn clean(name: &str) -> String {
    name.trim_start_matches('$').to_lowercase()
}

async fn snip(c: &Ctx) -> Result<()> {
    let (name, text) = split_first(&c.args);
    let name = clean(name);
    if name.is_empty() || !name.chars().all(is_name) {
        bail!("nama hanya boleh huruf, angka, dan _");
    }
    let html = match c.reply().await? {
        Some(r) if text.is_empty() => html_of(&r),
        _ => esc(text),
    };
    if html.is_empty() {
        bail!(
            "isinya belum ada. Contoh: `.snip rek 123-456`, atau balas pesan teks dengan `.snip rek`"
        );
    }
    c.app.store.set(NS, &name, &html)?;
    c.say(format!("✂️ Tersimpan. Tulis <code>${}</code> di pesanmu untuk memakainya", esc(&name)))
        .await
}

async fn snips(c: &Ctx) -> Result<()> {
    let names = c.app.store.keys(NS);
    if names.is_empty() {
        return c.say("Belum ada potongan teks").await;
    }
    c.show(Text::new().title("✂️ Potongan teks").items(names.iter().map(|n| code(format!("${n}")))))
        .await
}

async fn unsnip(c: &Ctx) -> Result<()> {
    let name = clean(&c.args);
    if !c.app.store.remove(NS, &name)? {
        bail!("tidak ada potongan teks bernama {name}");
    }
    c.say(format!("🗑 <code>${}</code> dihapus", esc(&name))).await
}

#[cfg(test)]
mod tests {
    use super::expand;

    #[test]
    fn expansion() {
        let look = |n: &str| (n == "bca").then(|| "<code>123</code>".to_string());
        assert_eq!(expand("rek $BCA, ya", look).unwrap(), "rek <code>123</code>, ya");
        assert_eq!(expand("$bca$bca", look).unwrap(), "<code>123</code><code>123</code>");
        assert_eq!(expand("harga $5 $bcaku $", look), None);
        let link = "<a href=\"x?$bca\">a</a>";
        assert_eq!(expand(link, look), None);
        assert_eq!(
            expand(&format!("{link} $bca"), look).unwrap(),
            format!("{link} <code>123</code>")
        );
    }
}
