use std::sync::Arc;

use anyhow::{Result, bail};
use async_trait::async_trait;
use grammers_client::{InvocationError, tl};
use jiff::Zoned;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use super::content::pick;
use crate::app::App;
use crate::cmd;
use crate::ctx::Ctx;
use crate::plugin::{Command, Plugin};
use crate::ui::{Text, truncate};
use crate::util::fill;
use crate::when::day_name;

const NS: &str = "autoprofile";
/// Telegram limits how often a profile may change, so this is as fast as it gets.
const STEP: i64 = 600;

/// Keeps the last name or the bio up to date with a template.
pub struct Profile;

#[derive(Serialize, Deserialize, Clone)]
struct Auto {
    template: String,
    /// What was there before, for `off`.
    original: String,
    last: String,
    /// No update before this time.
    next: i64,
}

#[derive(Clone, Copy, PartialEq)]
enum Field {
    LastName,
    Bio,
}

impl Field {
    const ALL: [Self; 2] = [Self::LastName, Self::Bio];

    fn key(self) -> &'static str {
        match self {
            Self::LastName => "name",
            Self::Bio => "bio",
        }
    }

    fn max(self) -> usize {
        match self {
            Self::LastName => 64,
            Self::Bio => 70,
        }
    }

    async fn current(self, app: &App) -> Result<String> {
        Ok(match self {
            Self::LastName => {
                app.client.get_me().await?.last_name().unwrap_or_default().to_string()
            }
            Self::Bio => {
                let request = tl::functions::users::GetFullUser { id: app.me.peer.into() };
                let tl::enums::users::UserFull::Full(f) = app.client.invoke(&request).await?;
                let tl::enums::UserFull::Full(f) = f.full_user;
                f.about.unwrap_or_default()
            }
        })
    }

    async fn write(self, app: &App, value: &str) -> Result<(), InvocationError> {
        let v = Some(value.to_string());
        let (last_name, about) = match self {
            Self::LastName => (v, None),
            Self::Bio => (None, v),
        };
        let request = tl::functions::account::UpdateProfile { first_name: None, last_name, about };
        app.client.invoke(&request).await.map(drop)
    }
}

fn render(template: &str, max: usize, now: &Zoned) -> String {
    // Rounded down to the update interval: a clock that is minutes off would look broken.
    let jam = format!("{:02}:{:02}", now.hour(), now.minute() / 10 * 10);
    let values = [
        ("jam", jam.as_str()),
        ("tanggal", &now.strftime("%d-%m-%Y").to_string()),
        ("hari", day_name(now.weekday())),
    ];
    truncate(&fill(pick(template), &values), max)
}

async fn update(app: &App, field: Field, a: &mut Auto) -> Result<()> {
    let now = app.now();
    let secs = now.timestamp().as_second();
    a.next = (secs / STEP + 1) * STEP;
    let value = render(&a.template, field.max(), &now);
    if value == a.last {
        return Ok(());
    }
    match field.write(app, &value).await {
        Ok(()) => a.last = value,
        Err(InvocationError::Rpc(e)) if e.is("FLOOD_WAIT") => {
            a.next = secs + e.value.unwrap_or(3600) as i64 + 60;
            warn!("profil: Telegram minta menunggu {} detik", e.value.unwrap_or(0));
        }
        Err(e) if e.is("ABOUT_NOT_MODIFIED") => a.last = value,
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

#[async_trait]
impl Plugin for Profile {
    fn name(&self) -> &'static str {
        "profile"
    }
    fn commands(&self) -> Vec<Command> {
        vec![
            cmd!(
                Owner,
                ["autoname"],
                "[teks|off]",
                "Ubah nama belakangmu secara otomatis tiap 10 menit. Isian yang tersedia: {jam} {tanggal} {hari}. Beberapa variasi dipisah dengan %%%",
                autoname
            ),
            cmd!(
                Owner,
                ["autobio"],
                "[teks|off]",
                "Ubah bio secara otomatis. Isiannya sama seperti `.autoname`",
                autobio
            ),
        ]
    }

    async fn on_tick(&self, app: &Arc<App>) -> Result<()> {
        let now = app.now().timestamp().as_second();
        for field in Field::ALL {
            let Some(mut a) = app.store.get::<Auto>(NS, field.key()) else { continue };
            if a.next > now {
                continue;
            }
            let done = update(app, field, &mut a).await;
            // Switched off meanwhile: do not bring it back.
            if app.store.has(NS, field.key()) {
                app.store.set(NS, field.key(), &a)?;
            }
            // The other field is still due.
            if let Err(e) = done {
                warn!("profil otomatis: {e:#}");
            }
        }
        Ok(())
    }
}

async fn set(c: &Ctx, field: Field, label: &str) -> Result<()> {
    let old = c.app.store.get::<Auto>(NS, field.key());
    match (c.args.as_str(), old) {
        ("", None) => c.say(format!("{label} otomatis tidak aktif")).await,
        ("", Some(a)) => {
            let text = Text::new()
                .title(format!("{label} otomatis"))
                .field("Pola", a.template)
                .field("Sekarang", a.last)
                .field(
                    "Aslinya",
                    if a.original.is_empty() { "(kosong)".into() } else { a.original },
                );
            c.show(text).await
        }
        ("off", None) => bail!("{label} otomatis memang tidak aktif"),
        ("off", Some(a)) => {
            c.app.store.remove(NS, field.key())?;
            field.write(&c.app, &a.original).await?;
            info!("{label} dikembalikan");
            c.say(format!("✅ {label} dikembalikan seperti semula")).await
        }
        (template, old) => {
            // Changing the template keeps the first original, not the previous automatic text.
            let original = match old {
                Some(a) => a.original,
                None => field.current(&c.app).await?,
            };
            let mut a =
                Auto { template: template.into(), last: original.clone(), original, next: 0 };
            // Stored first, so that the original survives whatever happens next.
            c.app.store.set(NS, field.key(), &a)?;
            update(&c.app, field, &mut a).await?;
            c.app.store.set(NS, field.key(), &a)?;
            let text = Text::new()
                .title(format!("✅ {label} otomatis aktif"))
                .field("Sekarang", a.last)
                .field("Matikan", format!("{}auto{} off", c.app.config.prefix, field.key()));
            c.show(text).await
        }
    }
}

async fn autoname(c: &Ctx) -> Result<()> {
    set(c, Field::LastName, "Nama belakang").await
}

async fn autobio(c: &Ctx) -> Result<()> {
    set(c, Field::Bio, "Bio").await
}

#[cfg(test)]
mod tests {
    use super::render;

    #[test]
    fn templates() {
        let now = "2026-12-31T22:46:30+07:00[Asia/Jakarta]".parse().unwrap();
        assert_eq!(render("⏰ {jam} · {hari}", 64, &now), "⏰ 22:40 · kamis");
        assert_eq!(render(&"x".repeat(90), 70, &now).chars().count(), 70);
    }
}
