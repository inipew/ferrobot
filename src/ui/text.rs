use std::fmt;

use grammers_client::parsers::parse_html_message;

use super::Rich;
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

/// Programs and the like that are written small, also at the start of a sentence.
const SMALL: &[&str] = &[
    "apt-get",
    "bot_token",
    "cas_key",
    "deno",
    "edge-tts",
    "espeak-ng",
    "ffmpeg",
    "ffprobe",
    "node",
    "tesseract",
    "xz",
    "yt-dlp",
];

/// A capital at the start and a period at the end. Errors are written without, because some
/// continue a sentence.
fn sentence(s: &str) -> String {
    let s = s.trim();
    let first = s.split([' ', ':']).next().unwrap_or_default();
    let mut out = String::with_capacity(s.len() + 1);
    let mut rest = s.chars();
    if first.contains(['.', '/', '=', '@']) || SMALL.contains(&first) {
        out.push_str(s);
    } else if let Some(c) = rest.next() {
        out.extend(c.to_uppercase());
        out.push_str(rest.as_str());
    }
    // Not after an address or the output of a program, where it would seem to belong to it.
    let last = s.rsplit(char::is_whitespace).next().unwrap_or_default();
    let open = s.ends_with(|c: char| c.is_alphanumeric() || ")\"%>}]`".contains(c));
    if open && !last.contains("://") && !s.contains('\n') {
        out.push('.');
    }
    out
}

/// A text in which commands are written as `` `.ban 1d` ``. They are shown with the real prefix,
/// and as code, which a tap copies.
pub fn prose(text: &str, prefix: char) -> Html {
    let text = sentence(text);
    let mut out = String::new();
    let mut rest = text.as_str();
    while let Some((before, after)) = rest.split_once("`.")
        && let Some((command, tail)) = after.split_once('`')
    {
        out += &format!("{}<code>{}</code>", esc(before), esc(&format!("{prefix}{command}")));
        rest = tail;
    }
    out.push_str(&esc(rest));
    Html(out)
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
    /// A title or the head of a section. What follows a folded one is hidden until pressed.
    Head {
        html: String,
        section: bool,
        folded: bool,
    },
    Item(String),
    /// A label with its value, and how full it is.
    Field {
        label: String,
        value: String,
        share: Option<u64>,
    },
    Table(Vec<Vec<String>>),
}

impl Block {
    /// As it looks in a normal message: `Html` or `Pre`.
    fn simple(&self) -> Block {
        Block::Html(match self {
            Block::Html(s) => s.clone(),
            Block::Pre(s) => return Block::Pre(s.clone()),
            Block::Table(rows) => return Block::Pre(columns(rows)),
            Block::Head { html, section: true, .. } => format!("\n{html}"),
            Block::Head { html, .. } => html.clone(),
            Block::Item(s) => format!("• {s}"),
            Block::Field { label, value, share } => {
                let value = if value.is_empty() { String::new() } else { format!(" {value}") };
                let bar = share.map(|s| format!("\n{}", bar(s))).unwrap_or_default();
                format!("{label}:{value}{bar}")
            }
        })
    }
}

/// `██████░░░░ 60%`
fn bar(share: u64) -> String {
    let full = (share / 10) as usize;
    format!("{}{} {share}%", "█".repeat(full), "░".repeat(10 - full))
}

fn percent(done: u64, total: u64) -> u64 {
    done.min(total) * 100 / total.max(1)
}

fn columns(rows: &[Vec<String>]) -> String {
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    let longest = |c| {
        rows.iter().filter_map(|r| r.get(c)).map(|s: &String| s.chars().count()).max().unwrap_or(0)
    };
    let width: Vec<usize> = (0..columns).map(longest).collect();
    let line = |r: &Vec<String>| {
        let cells: Vec<_> = r.iter().zip(&width).map(|(s, w)| format!("{s:<w$}")).collect();
        cells.join("  ").trim_end().to_string()
    };
    rows.iter().map(line).collect::<Vec<_>>().join("\n")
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

    pub fn title(mut self, x: impl Into<Html>) -> Self {
        self.blocks.push(Block::Head { html: b(x).0, section: false, folded: false });
        self
    }

    /// A heading with some room above it.
    pub fn section(mut self, x: impl Into<Html>) -> Self {
        let section = !self.blocks.is_empty();
        self.blocks.push(Block::Head { html: b(x).0, section, folded: false });
        self
    }

    /// A section for details. In a rich message it is closed until someone presses it.
    pub fn folded(mut self, x: impl Into<Html>) -> Self {
        let section = !self.blocks.is_empty();
        self.blocks.push(Block::Head { html: b(x).0, section, folded: true });
        self
    }

    /// `Label: value`
    pub fn field(mut self, label: &str, value: impl Into<Html>) -> Self {
        let (label, value) = (esc(label), value.into().0);
        self.blocks.push(Block::Field { label, value, share: None });
        self
    }

    /// A field with a bar that shows how much of `total` is used. `value` may be empty.
    pub fn meter(mut self, label: &str, value: &str, used: u64, total: u64) -> Self {
        let share = Some(percent(used, total));
        self.blocks.push(Block::Field { label: esc(label), value: esc(value), share });
        self
    }

    /// Leaves the field out when there is nothing to say.
    pub fn field_opt(self, label: &str, value: Option<impl Into<Html>>) -> Self {
        match value {
            Some(v) => self.field(label, v),
            None => self,
        }
    }

    pub fn item(mut self, x: impl Into<Html>) -> Self {
        self.blocks.push(Block::Item(x.into().0));
        self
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
    pub fn table<R: AsRef<[String]>>(mut self, rows: &[R]) -> Self {
        self.blocks.push(Block::Table(rows.iter().map(|r| r.as_ref().to_vec()).collect()));
        self
    }

    /// `██████░░░░ 60%`
    pub fn bar(self, done: u64, total: u64) -> Self {
        self.push(bar(percent(done, total)))
    }

    /// Followed by the sections of another.
    pub fn join(mut self, other: Self) -> Self {
        let sections = other.blocks.into_iter().map(|b| match b {
            Block::Head { html, folded, .. } => Block::Head { html, section: true, folded },
            b => b,
        });
        self.blocks.extend(sections);
        self
    }

    /// Continues with `f` only if the condition holds.
    pub fn when(self, on: bool, f: impl FnOnce(Self) -> Self) -> Self {
        if on { f(self) } else { self }
    }

    pub fn html(&self) -> String {
        let all: Vec<_> = self
            .blocks
            .iter()
            .map(|x| match x.simple() {
                Block::Pre(s) => format!("<pre>{}</pre>", esc(&s)),
                Block::Html(s) => s,
                _ => unreachable!("simple blocks are one of these"),
            })
            .collect();
        all.join("\n")
    }

    /// The same as a rich message: fields next to each other in a table, real tables and lists,
    /// and sections that fold.
    pub fn rich(&self) -> Rich {
        let mut out = Rich::default();
        let mut folded: Option<(String, Rich)> = None;
        let mut rest = &self.blocks[..];
        while let Some(first) = rest.first() {
            if let Block::Head { html, section, folded: fold } = first {
                if let Some((title, inside)) = folded.take() {
                    out = out.details(&title, inside);
                }
                match fold {
                    true => folded = Some((html.clone(), Rich::default())),
                    false => out = out.heading(html, if *section { 3 } else { 2 }),
                }
                rest = &rest[1..];
                continue;
            }
            // Neighbors of the same kind belong together.
            let kind = std::mem::discriminant(first);
            let n = rest.iter().take_while(|b| std::mem::discriminant(*b) == kind).count();
            let (some, later) = rest.split_at(n);
            rest = later;
            let to = folded.as_mut().map_or(&mut out, |f| &mut f.1);
            let mut r = std::mem::take(to);
            let (mut fields, mut items) = (vec![], vec![]);
            for b in some {
                match b {
                    Block::Html(s) => r = r.line(s),
                    Block::Pre(s) => r = r.code(s),
                    Block::Table(rows) => {
                        let cell = |s: &String| esc(s);
                        let rows: Vec<Vec<_>> =
                            rows.iter().map(|r| r.iter().map(cell).collect()).collect();
                        r = r.table(&rows, true);
                    }
                    Block::Item(s) => items.push(s.clone()),
                    Block::Field { label, value, share } => {
                        let value = match share {
                            Some(s) if value.is_empty() => format!("{s}%"),
                            Some(s) => format!("{value} ({s}%)"),
                            None => value.clone(),
                        };
                        fields.push(vec![label.clone(), value]);
                    }
                    Block::Head { .. } => {}
                }
            }
            *to = r.table(&fields, false).list(&items);
        }
        match folded {
            Some((title, inside)) => out.details(&title, inside),
            None => out,
        }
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
            match block.simple() {
                Block::Html(s) => {
                    let text = plain(&s);
                    let size = utf16_len(&text);
                    if size <= max {
                        add(s, size);
                    } else {
                        // One endless line: its formatting is not worth saving.
                        for part in chunks(&text, max) {
                            add(esc(&part), utf16_len(&part));
                        }
                    }
                }
                Block::Pre(s) => {
                    for part in chunks(&s, max) {
                        add(format!("<pre>{}</pre>", esc(&part)), utf16_len(&part));
                    }
                }
                _ => unreachable!("simple blocks are one of these"),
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
    fn sentences_with_commands() {
        let p = |s| prose(s, '!').to_string();
        assert_eq!(
            p("kota <?>. Contoh: `.cuaca a`, atau `.wiki b`."),
            "Kota &lt;?&gt;. Contoh: <code>!cuaca a</code>, atau <code>!wiki b</code>."
        );
        assert_eq!(p("a `b` `.c"), "A `b` `.c.");
        assert_eq!(p("grup ini"), "Grup ini.");
        assert_eq!(p("sudah?"), "Sudah?");
        assert_eq!(p("pakai `.x`"), "Pakai <code>!x</code>.");
        assert_eq!(p("yt-dlp belum terpasang"), "yt-dlp belum terpasang.");
        assert_eq!(p("ffmpeg gagal: a\nb"), "ffmpeg gagal: a\nb");
        assert_eq!(p("buka https://a.b/c"), "Buka https://a.b/c");
        assert_eq!(p(""), "");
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
    fn as_a_rich_message() {
        let rows = [["CPU".to_string(), "Proses".into()], ["3%".into(), "a<b".into()]];
        let t = Text::new()
            .title("Mesin")
            .field("OS", b("x&y"))
            .meter("RAM", "3 / 4", 3, 4)
            .meter("CPU", "", 1, 2)
            .line("catatan")
            .folded("Rincian")
            .table(&rows)
            .item("satu")
            .item("dua")
            .section("Akhir")
            .line("");
        assert!(
            t.html()
                .contains("RAM: 3 / 4\n███████░░░ 75%\nCPU:\n█████░░░░░ 50%\ncatatan\n\n<b>Rinc")
        );
        let r = t.rich();
        assert!(r.fits());
        assert_eq!(
            r.html(),
            "<b>Mesin</b>\n\n<pre>OS   x&amp;y\nRAM  3 / 4 (75%)\nCPU  50%</pre>\n\ncatatan\n\n\
             <b>Rincian</b>\n<pre>CPU  Proses\n3%   a&lt;b</pre>\n\n• satu\n• dua\n\n<b>Akhir</b>"
        );
        let blocks = format!("{r:?}");
        assert!(blocks.contains("Details") && blocks.contains("TextBold"), "{blocks}");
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
