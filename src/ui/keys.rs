use anyhow::{Result, bail};
use grammers_client::message::{Button as TgButton, ReplyMarkup};

use super::text::{plain, truncate};
use crate::util::esc;

/// Telegram's limit for the data of one button.
const MAX_DATA: usize = 64;

#[derive(Clone, Debug, PartialEq)]
enum Press {
    Url(String),
    /// `route:arg`, handled by a plugin's `actions`.
    Call(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Button {
    label: String,
    press: Press,
}

impl Button {
    pub fn url(label: impl Into<String>, url: impl Into<String>) -> Self {
        Self { label: label.into(), press: Press::Url(url.into()) }
    }

    /// Runs the action `route` with `arg` when pressed.
    pub fn call(label: impl Into<String>, route: &str, arg: impl AsRef<str>) -> Self {
        Self { label: label.into(), press: Press::Call(format!("{route}:{}", arg.as_ref())) }
    }

    /// A call whose label shows whether something is on.
    pub fn toggle(label: &str, on: bool, route: &str, arg: impl AsRef<str>) -> Self {
        Self::call(format!("{} {label}", if on { "✅" } else { "▫️" }), route, arg)
    }
}

/// Rows of buttons.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Keyboard {
    rows: Vec<Vec<Button>>,
}

impl Keyboard {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn row(mut self, buttons: impl IntoIterator<Item = Button>) -> Self {
        let row: Vec<_> = buttons.into_iter().collect();
        if !row.is_empty() {
            self.rows.push(row);
        }
        self
    }

    /// Fills rows of `columns` buttons each.
    pub fn grid(mut self, columns: usize, buttons: impl IntoIterator<Item = Button>) -> Self {
        let all: Vec<_> = buttons.into_iter().collect();
        self.rows.extend(all.chunks(columns.max(1)).map(<[_]>::to_vec));
        self
    }

    /// `◀️ 2/5 ▶️`, calling `route` with `arg/<page>`. Nothing if there is only one page.
    pub fn pager(self, route: &str, arg: &str, page: usize, pages: usize) -> Self {
        if pages < 2 {
            return self;
        }
        let to = |label: String, n: usize| Button::call(label, route, format!("{arg}/{n}"));
        self.row([
            to("◀️".into(), (page + pages - 1) % pages),
            to(format!("{}/{pages}", page + 1), page),
            to("▶️".into(), (page + 1) % pages),
        ])
    }

    /// A last row that leads back to another view and closes the menu.
    pub fn back(self, route: &str, arg: &str) -> Self {
        self.row([Button::call("⬅️ Kembali", route, arg), Button::call("✖️ Tutup", CLOSE, "")])
    }

    pub fn close(self) -> Self {
        self.row([Button::call("✖️ Tutup", CLOSE, "")])
    }

    pub fn join(mut self, other: Self) -> Self {
        self.rows.extend(other.rows);
        self
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// The link buttons as text, one row per line.
    pub fn links(&self) -> String {
        let rows: Vec<String> = self
            .rows
            .iter()
            .map(|r| {
                let links: Vec<_> = r
                    .iter()
                    .filter_map(|x| match &x.press {
                        Press::Url(u) => {
                            Some(format!("🔗 <a href=\"{}\">{}</a>", esc(u), esc(&x.label)))
                        }
                        Press::Call(_) => None,
                    })
                    .collect();
                links.join("  ")
            })
            .filter(|r| !r.is_empty())
            .collect();
        rows.join("\n")
    }

    pub fn markup(&self) -> Result<Option<ReplyMarkup>> {
        if self.is_empty() {
            return Ok(None);
        }
        let mut rows = vec![];
        for r in &self.rows {
            let mut row = vec![];
            for x in r {
                let label = truncate(&x.label, 60);
                row.push(match &x.press {
                    Press::Url(u) => TgButton::url(label, u.clone()),
                    Press::Call(d) if d.len() <= MAX_DATA => {
                        TgButton::data(label, d.as_bytes().to_vec())
                    }
                    Press::Call(d) => bail!("data tombol terlalu panjang: {d}"),
                });
            }
            rows.push(row);
        }
        Ok(Some(ReplyMarkup::from_buttons(&rows)))
    }

    /// Takes `[[Label | https://...]]` out of a text. Buttons on one line share a row.
    /// Anything that does not have this form stays in the text.
    pub fn extract(html: &str) -> (String, Self) {
        let mut keys = Self::new();
        let mut lines = vec![];
        for line in html.lines() {
            let (mut rest, mut kept, mut row) = (line, String::new(), vec![]);
            while let Some(start) = rest.find("[[") {
                let Some(len) = rest[start..].find("]]") else { break };
                let inner = &rest[start + 2..start + len];
                match user_button(inner) {
                    Some(x) => {
                        kept.push_str(&rest[..start]);
                        row.push(x);
                    }
                    None => kept.push_str(&rest[..start + len + 2]),
                }
                rest = &rest[start + len + 2..];
            }
            kept.push_str(rest);
            let had = !row.is_empty();
            keys = keys.row(row);
            if !had || !kept.trim().is_empty() {
                lines.push(if had { kept.trim().to_string() } else { kept });
            }
        }
        (lines.join("\n").trim().to_string(), keys)
    }
}

/// Route that every menu understands without a plugin.
pub const CLOSE: &str = "x";

fn user_button(inner: &str) -> Option<Button> {
    // Saved text is HTML: this undoes the escaping, and drops the link Telegram may have added.
    let inner = plain(inner);
    let (label, url) = inner.split_once('|')?;
    let (label, url) = (label.trim(), url.trim());
    let known = ["https://", "http://", "tg://"].iter().any(|p| url.starts_with(p));
    let ok = !label.is_empty() && known && !url.contains(char::is_whitespace);
    ok.then(|| Button::url(label, url))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape(k: &Keyboard) -> Vec<usize> {
        k.rows.iter().map(Vec::len).collect()
    }

    #[test]
    fn layouts() {
        let x = |n: usize| (0..n).map(|i| Button::call(i.to_string(), "r", i.to_string()));
        let k = Keyboard::new().grid(3, x(7)).row([]).pager("r", "a", 0, 3).back("r", "");
        assert_eq!(shape(&k), [3, 3, 1, 3, 2]);
        assert_eq!(k.rows[3][0], Button::call("◀️", "r", "a/2"));
        assert_eq!(shape(&Keyboard::new().pager("r", "a", 0, 1).close()), [1]);
        assert!(k.markup().unwrap().is_some());
        assert!(Keyboard::new().row([Button::call("a", "r", "x".repeat(70))]).markup().is_err());
    }

    #[test]
    fn buttons_in_user_text() {
        let (t, k) = Keyboard::extract(
            "Halo <b>semua</b>\n[[Situs | https://a.b/?x=1&amp;y=2]] [[Grup|tg://resolve?domain=x]]\n\
             lihat [[Ini | https://c.d]] ya\n[[bukan tombol]] [[jahat | javascript:x]]",
        );
        assert_eq!(t, "Halo <b>semua</b>\nlihat  ya\n[[bukan tombol]] [[jahat | javascript:x]]");
        assert_eq!(shape(&k), [2, 1]);
        assert_eq!(k.rows[0][0], Button::url("Situs", "https://a.b/?x=1&y=2"));
        // A link that Telegram recognized while the text was typed.
        let (t, k) = Keyboard::extract("[[A | <a href=\"https://a.b\">https://a.b</a>]]");
        assert!(t.is_empty() && k.rows[0][0] == Button::url("A", "https://a.b"));
        assert_eq!(Keyboard::extract("a\n\nb").0, "a\n\nb");
        assert_eq!(Keyboard::extract("[[ rusak").0, "[[ rusak");
    }
}
