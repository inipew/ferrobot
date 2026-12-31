use std::fmt;

use grammers_client::parsers::parse_html_message;

use crate::util::{esc, utf16_len};

/// Text that is safe to put in a message. Plain strings are escaped on the way in, so a name like
/// `<b>` cannot break the layout; [`raw`] is the explicit way around that.
#[derive(Clone, Debug, PartialEq)]
pub struct Html(String);

impl fmt::Display for Html {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for Html {
    fn from(s: &str) -> Self {
        Self(esc(s))
    }
}
impl From<String> for Html {
    fn from(s: String) -> Self {
        Self(esc(&s))
    }
}
impl From<&String> for Html {
    fn from(s: &String) -> Self {
        Self(esc(s))
    }
}

/// Uses ready-made HTML as it is.
pub fn raw(html: impl Into<String>) -> Html {
    Html(html.into())
}
pub fn b(x: impl Into<Html>) -> Html {
    Html(format!("<b>{}</b>", x.into()))
}
pub fn i(x: impl Into<Html>) -> Html {
    Html(format!("<i>{}</i>", x.into()))
}
/// Tap to copy.
pub fn code(x: impl Into<Html>) -> Html {
    Html(format!("<code>{}</code>", x.into()))
}
pub fn link(text: impl Into<Html>, url: &str) -> Html {
    Html(format!("<a href=\"{}\">{}</a>", esc(url), text.into()))
}

/// HTML without its tags.
pub fn plain(html: &str) -> String {
    parse_html_message(html).0
}

/// Shortens to at most `max` UTF-16 units, Telegram's measure, ending in `…` if cut.
pub fn truncate(s: &str, max: usize) -> String {
    if utf16_len(s) <= max {
        return s.to_string();
    }
    let mut used = 1;
    let cut: String = s
        .chars()
        .take_while(|c| {
            used += c.len_utf16();
            used <= max
        })
        .collect();
    format!("{}…", cut.trim_end())
}

#[derive(Clone, Debug)]
enum Block {
    /// One or more lines whose tags all close within the block.
    Html(String),
    /// Unescaped fixed-width text; may be split between lines.
    Pre(String),
}

/// Builds a message block by block.
#[derive(Clone, Debug, Default)]
pub struct Text {
    blocks: Vec<Block>,
}

impl Text {
    pub fn new() -> Self {
        Self::default()
    }

    fn push(mut self, s: String) -> Self {
        self.blocks.push(Block::Html(s));
        self
    }

    pub fn line(self, x: impl Into<Html>) -> Self {
        self.push(x.into().0)
    }

    pub fn blank(self) -> Self {
        self.push(String::new())
    }

    pub fn title(self, x: impl Into<Html>) -> Self {
        self.push(b(x).0)
    }

    /// A heading with some room above it.
    pub fn section(self, x: impl Into<Html>) -> Self {
        let first = self.blocks.is_empty();
        let head = b(x).0;
        self.push(if first { head } else { format!("\n{head}") })
    }

    /// `Label: value`
    pub fn field(self, label: &str, value: impl Into<Html>) -> Self {
        self.push(format!("{}: {}", esc(label), value.into()))
    }

    /// Leaves the field out when there is nothing to say.
    pub fn field_opt(self, label: &str, value: Option<impl Into<Html>>) -> Self {
        match value {
            Some(v) => self.field(label, v),
            None => self,
        }
    }

    pub fn item(self, x: impl Into<Html>) -> Self {
        self.push(format!("• {}", x.into()))
    }

    pub fn items<T: Into<Html>>(self, xs: impl IntoIterator<Item = T>) -> Self {
        xs.into_iter().fold(self, |t, x| t.item(x))
    }

    pub fn numbered<T: Into<Html>>(self, xs: impl IntoIterator<Item = T>) -> Self {
        (1..).zip(xs).fold(self, |t, (n, x)| t.push(format!("{n}. {}", x.into())))
    }

    /// On or off, as a check mark.
    pub fn switch(self, label: &str, on: bool) -> Self {
        self.push(format!("{} {}", if on { "✅" } else { "▫️" }, esc(label)))
    }

    /// A remark in italics, with some room above it.
    pub fn hint(self, x: impl Into<Html>) -> Self {
        let s = format!("\n{}", i(x));
        self.push(s)
    }

    pub fn pre(mut self, s: impl Into<String>) -> Self {
        self.blocks.push(Block::Pre(s.into()));
        self
    }

    /// Aligned columns. Meant for short cells: wide tables wrap badly on phones.
    pub fn table<R: AsRef<[String]>>(self, rows: &[R]) -> Self {
        let columns = rows.iter().map(|r| r.as_ref().len()).max().unwrap_or(0);
        let width: Vec<usize> = (0..columns)
            .map(|c| {
                rows.iter()
                    .filter_map(|r| r.as_ref().get(c))
                    .map(|s| s.chars().count())
                    .max()
                    .unwrap_or(0)
            })
            .collect();
        let lines: Vec<String> = rows
            .iter()
            .map(|r| {
                let cells: Vec<_> =
                    r.as_ref().iter().zip(&width).map(|(s, w)| format!("{s:<w$}")).collect();
                cells.join("  ").trim_end().to_string()
            })
            .collect();
        self.pre(lines.join("\n"))
    }

    /// `██████░░░░ 60%`
    pub fn bar(self, done: u64, total: u64) -> Self {
        let share = done.min(total) * 100 / total.max(1);
        let full = (share / 10) as usize;
        self.push(format!("{}{} {share}%", "█".repeat(full), "░".repeat(10 - full)))
    }

    /// Continues with `f` only if the condition holds.
    pub fn when(self, on: bool, f: impl FnOnce(Self) -> Self) -> Self {
        if on { f(self) } else { self }
    }

    pub fn html(&self) -> String {
        let all: Vec<_> = self
            .blocks
            .iter()
            .map(|x| match x {
                Block::Html(s) => s.clone(),
                Block::Pre(s) => format!("<pre>{}</pre>", esc(s)),
            })
            .collect();
        all.join("\n")
    }

    /// Splits into parts of at most `max` UTF-16 units without cutting through formatting.
    /// There is always at least one page.
    pub fn pages(&self, max: usize) -> Vec<String> {
        let mut pages = vec![];
        let (mut page, mut used) = (String::new(), 0);
        let mut add = |html: String, size: usize| {
            if used > 0 && used + 1 + size > max {
                pages.push(std::mem::take(&mut page));
                used = 0;
            }
            if used > 0 {
                page.push('\n');
                used += 1;
            }
            page.push_str(&html);
            used += size;
        };
        for block in &self.blocks {
            match block {
                Block::Html(s) => {
                    let text = plain(s);
                    let size = utf16_len(&text);
                    if size <= max {
                        add(s.clone(), size);
                    } else {
                        // One endless line: its formatting is not worth saving.
                        for part in chunks(&text, max) {
                            add(esc(&part), utf16_len(&part));
                        }
                    }
                }
                Block::Pre(s) => {
                    for part in chunks(s, max) {
                        add(format!("<pre>{}</pre>", esc(&part)), utf16_len(&part));
                    }
                }
            }
        }
        if !page.is_empty() || pages.is_empty() {
            pages.push(page);
        }
        pages
    }
}

/// Cuts after line ends where possible, else in the middle of a line.
fn chunks(s: &str, max: usize) -> Vec<String> {
    let mut out = vec![];
    let (mut cur, mut used) = (String::new(), 0);
    for line in s.split_inclusive('\n') {
        let size = utf16_len(line);
        if used > 0 && used + size > max {
            out.push(std::mem::take(&mut cur));
            used = 0;
        }
        for c in line.chars() {
            if used + c.len_utf16() > max {
                out.push(std::mem::take(&mut cur));
                used = 0;
            }
            cur.push(c);
            used += c.len_utf16();
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out.iter().map(|s| s.trim_end_matches('\n').to_string()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_unless_told_otherwise() {
        let t = Text::new()
            .title("a<b")
            .field("x&y", code("1<2"))
            .field_opt("kosong", None::<String>)
            .item(link("Budi", "tg://user?id=1"))
            .line(raw("<u>ok</u>"));
        assert_eq!(
            t.html(),
            "<b>a&lt;b</b>\nx&amp;y: <code>1&lt;2</code>\n\
             • <a href=\"tg://user?id=1\">Budi</a>\n<u>ok</u>"
        );
        assert_eq!(b(code("x")).to_string(), "<b><code>x</code></b>");
    }

    #[test]
    fn layout() {
        let t = Text::new().section("Satu").numbered(["a", "b"]).section("Dua").bar(3, 5);
        assert_eq!(plain(&t.html()), "Satu\n1. a\n2. b\n\nDua\n██████░░░░ 60%");
        let rows = [["nama".to_string(), "x".into()], ["y".into(), "zz".into()]];
        assert_eq!(plain(&Text::new().table(&rows).html()), "nama  x\ny     zz");
        assert!(Text::new().bar(0, 0).html().ends_with(" 0%"));
    }

    #[test]
    fn truncating_counts_like_telegram() {
        assert_eq!(truncate("halo", 4), "halo");
        assert_eq!(truncate("halo dunia", 6), "halo…");
        assert_eq!(truncate("😀😀😀", 5), "😀😀…");
    }

    #[test]
    fn pages_are_complete_and_well_formed() {
        let mut t = Text::new().title("Judul");
        for n in 0..50 {
            t = t.line(b(format!("baris {n} <x>")));
        }
        t = t.pre("kode & lain\n".repeat(40)).line("p".repeat(250));
        let pages = t.pages(100);
        assert!(pages.iter().all(|p| utf16_len(&plain(p)) <= 100));
        assert!(pages.iter().all(|p| p.matches("<b>").count() == p.matches("</b>").count()));
        let all: String = pages.iter().map(|p| plain(p)).collect::<Vec<_>>().join("\n");
        assert!((0..50).all(|n| all.contains(&format!("baris {n} <x>"))));
        assert_eq!(all.matches("kode & lain").count(), 40);
        assert_eq!(all.matches('p').count(), 250);
        assert_eq!(Text::new().pages(10), [""]);
    }
}
