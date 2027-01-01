use anyhow::{Result, bail};
use async_trait::async_trait;

use super::content::Content;
use crate::cmd;
use crate::ctx::{Ctx, reply_id_of, split_first, topic_of};
use crate::plugin::{Command, Event, Flow, Plugin};
use crate::ui::{Text, code};
use crate::util::esc;

/// Notes are global: saved once, usable in every chat.
const NS: &str = "notes";

pub struct Notes;

#[async_trait]
impl Plugin for Notes {
    fn name(&self) -> &'static str {
        "notes"
    }
    fn commands(&self) -> Vec<Command> {
        vec![
            cmd!(
                Owner,
                ["save"],
                "<nama> [teks]",
                "Simpan teks atau pesan yang di-reply. Bisa memakai {name} {mention} {username} {id} {chat} {tanggal} {jam}, tombol [[Teks | https://...]], dan %%% di antara beberapa variasi. Dengan # Judul atau tabel Markdown, hasilnya pesan rich",
                save
            ),
            cmd!(Owner, ["get"], "<nama>", "Kirim note; bisa juga dengan #nama", get),
            cmd!(Owner, ["notes"], "[cari]", "Daftar note", list),
            cmd!(Owner, ["clear"], "<nama>", "Hapus note", clear),
        ]
    }

    async fn on_message(&self, ev: &Event<'_>) -> Result<Flow> {
        if !ev.mine || ev.msg.forward_header().is_some() {
            return Ok(Flow::Continue);
        }
        let Some(name) = ev.msg.text().strip_prefix('#') else { return Ok(Flow::Continue) };
        let Some(note) = ev.app.store.get::<Content>(NS, &name.to_lowercase()) else {
            return Ok(Flow::Continue);
        };
        let anchor = reply_id_of(ev.msg).or_else(|| topic_of(ev.msg));
        let replied = match reply_id_of(ev.msg) {
            Some(_) => ev.msg.get_reply().await?,
            None => None,
        };
        let about = replied.as_ref().unwrap_or(ev.msg);
        note.send(ev.app, ev.app.chat_of(ev.msg).await?, anchor, about).await?;
        ev.msg.delete().await?;
        Ok(Flow::Stop)
    }
}

async fn save(c: &Ctx) -> Result<()> {
    let (name, text) = split_first(&c.args);
    let name = name.trim_start_matches('#').to_lowercase();
    if name.is_empty() {
        bail!("beri nama: save <nama> [teks]");
    }
    let note = Content::capture(c, text).await?;
    c.app.store.set(NS, &name, &note)?;
    c.say(format!("💾 Tersimpan, panggil dengan <code>#{}</code>", esc(&name))).await
}

async fn get(c: &Ctx) -> Result<()> {
    let name = c.args.trim_start_matches('#').to_lowercase();
    let Some(note) = c.app.store.get::<Content>(NS, &name) else {
        bail!("tidak ada note bernama {name}");
    };
    let replied = c.reply().await?;
    note.send(&c.app, c.chat().await?, c.anchor(), replied.as_ref().unwrap_or(&c.msg)).await?;
    c.delete_command().await
}

async fn list(c: &Ctx) -> Result<()> {
    let find = c.args.to_lowercase();
    let keys: Vec<_> = c.app.store.keys(NS).into_iter().filter(|k| k.contains(&find)).collect();
    if keys.is_empty() {
        return c.say("Tidak ada note").await;
    }
    let names = keys.iter().map(|k| code(format!("#{k}")));
    c.show(Text::new().title("Notes").items(names)).await
}

async fn clear(c: &Ctx) -> Result<()> {
    let name = c.args.trim_start_matches('#').to_lowercase();
    if !c.app.store.remove(NS, &name)? {
        bail!("tidak ada note bernama {name}");
    }
    c.say(format!("🗑 <code>#{}</code> dihapus", esc(&name))).await
}
