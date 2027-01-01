//! Building blocks for what the bot shows.
//!
//! - [`Text`]: messages from titles, fields, lists, tables... with escaping built in
//! - [`Keyboard`]: rows and grids of buttons, pagers, toggles
//! - [`View`]: both together. `ctx.show(view)` finds the best way to display it
//!
//! ```ignore
//! let text = Text::new().title("Menu").field("Uptime", "3h");
//! let keys = Keyboard::new().grid(2, [Button::call("Admin", "help", "admin")]).close();
//! ctx.show(View::new(text).keys(keys)).await
//! ```

// A toolkit for plugins: not every piece is in use at all times.
#![allow(dead_code, unused_imports)]

mod entities;
mod keys;
mod markdown;
mod rich;
mod text;

pub use entities::{after, to_html, to_markdown};
pub use keys::{Button, CLOSE, Keyboard};
pub use markdown::from_markdown;
pub use rich::{Rich, complete, flatten, is_partial};
pub use text::{Html, Text, b, code, i, link, plain, prose, raw, truncate};

/// A message with optional buttons.
#[derive(Clone, Debug, Default)]
pub struct View {
    pub html: String,
    pub keys: Keyboard,
    /// Shown instead of `html` where buttons are not possible.
    fallback: Option<String>,
    /// Sent instead of `html` by the helper bot.
    pub rich: Option<Rich>,
}

impl View {
    pub fn new(text: Text) -> Self {
        Self { html: text.html(), ..Self::default() }
    }

    pub fn html(html: impl Into<String>) -> Self {
        Self { html: html.into(), ..Self::default() }
    }

    pub fn rich(rich: Rich) -> Self {
        Self { html: rich.html(), rich: Some(rich), ..Self::default() }
    }

    /// The same content for both kinds of messages. Rich ones need the helper bot.
    pub fn both(text: Text) -> Self {
        let rich = Some(text.rich()).filter(Rich::fits);
        Self { rich, ..Self::new(text) }
    }

    pub fn keys(mut self, keys: Keyboard) -> Self {
        self.keys = keys;
        self
    }

    /// For menus, whose text says little without their buttons.
    pub fn without_buttons(mut self, text: Text) -> Self {
        self.fallback = Some(text.html());
        self
    }

    /// One page of a long text, with a pager that calls `route` with `arg/<page>`.
    /// Without buttons the whole text is shown.
    pub fn paged(text: &Text, page: usize, route: &str, arg: &str) -> Self {
        let mut pages = text.pages(PAGE);
        let n = pages.len();
        let page = page.min(n - 1);
        Self {
            html: pages.swap_remove(page),
            keys: Keyboard::new().pager(route, arg, page, n),
            fallback: Some(text.html()),
            rich: None,
        }
    }

    /// Everything as text, with link buttons turned into links.
    pub fn as_text(&self) -> String {
        let html = self.fallback.as_ref().unwrap_or(&self.html);
        let links = self.keys.links();
        if links.is_empty() { html.clone() } else { format!("{html}\n\n{links}") }
    }
}

impl From<Text> for View {
    fn from(t: Text) -> Self {
        Self::new(t)
    }
}

/// Comfortable to read on a phone, well below the limit of a message.
const PAGE: usize = 600;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn views_degrade_to_text() {
        let v = View::new(Text::new().line("hai")).keys(
            Keyboard::new().row([Button::url("Situs", "https://a.b"), Button::call("X", "r", "")]),
        );
        assert_eq!(v.as_text(), "hai\n\n🔗 <a href=\"https://a.b\">Situs</a>");
        let v = v.without_buttons(Text::new().line("lengkap"));
        assert!(v.as_text().starts_with("lengkap"));
    }

    #[test]
    fn paging() {
        let mut t = Text::new();
        for n in 0..200 {
            t = t.item(format!("baris nomor {n}"));
        }
        let v = View::paged(&t, 999, "help", "x");
        assert!(v.html.contains("nomor 199") && !v.html.contains("nomor 0\n"));
        assert!(v.as_text().contains("nomor 0\n"));
        assert!(!v.keys.is_empty());
        assert!(View::paged(&Text::new().line("a"), 0, "help", "x").keys.is_empty());
    }
}
