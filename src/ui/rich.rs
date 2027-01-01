//! Rich messages: headings, real tables, nested lists and more, in up to 32768 characters.
//!
//! Telegram keeps their content apart from the normal text, which stays empty. So [`flatten`]
//! turns what arrives into ordinary text with formatting, for everything that reads messages.
//! In the other direction [`Rich`] is built from Markdown.

use base64::Engine;
use grammers_client::message::{InputRichMessage, Message};
use grammers_client::parsers::parse_html_message;
use grammers_client::tl::{
    self, Deserializable, Serializable, enums::PageBlock as B, enums::RichText as T, types as t,
};

use super::Keyboard;
use crate::util::{MAX_MESSAGE, esc, utf16_len};

/// Limits of Telegram.
const MAX_TEXT: usize = 32_768;
const MAX_BLOCKS: usize = 500;
const MAX_COLUMNS: usize = 20;

/// Something to send as a rich message.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Rich {
    blocks: Vec<B>,
}

impl Rich {
    pub fn markdown(markdown: &str) -> Self {
        Self { blocks: super::markdown::blocks(markdown) }
    }

    /// The content of a message that arrived. What only its sender can send again, like
    /// pictures, becomes text.
    pub fn received(m: &Message) -> Option<Self> {
        let Some(tl::enums::RichMessage::Message(r)) = m.rich_message() else { return None };
        Some(Self { blocks: r.blocks.clone() }.map(&|s| s))
    }

    /// For the store, see `decode`.
    pub fn encode(&self) -> String {
        base64::engine::general_purpose::STANDARD.encode(self.blocks.to_bytes())
    }

    /// Nothing if it was written in a form that Telegram has since changed.
    pub fn decode(s: &str) -> Option<Self> {
        let bytes = base64::engine::general_purpose::STANDARD.decode(s).ok()?;
        Some(Self { blocks: Vec::<B>::from_bytes(&bytes).ok()? })
    }

    pub fn has_table(&self) -> bool {
        self.blocks.iter().any(|b| matches!(b, B::Table(_)))
    }

    /// Changes every text in it, given and returned as HTML.
    pub fn map(mut self, f: &dyn Fn(String) -> String) -> Self {
        self.blocks.iter_mut().for_each(|b| edit(b, f));
        self.blocks.retain(|b| !matches!(b, B::Paragraph(p) if p.text == T::TextEmpty));
        self
    }

    /// The parts between the paragraphs that hold only `mark`.
    pub fn split(&self, mark: &str) -> Vec<Self> {
        let is_mark = |b: &B| matches!(b, B::Paragraph(p) if words(&p.text).trim() == mark);
        let parts = self.blocks.split(is_mark).filter(|p| !p.is_empty());
        parts.map(|p| Self { blocks: p.to_vec() }).collect()
    }

    /// Puts several together with such paragraphs in between.
    pub fn join(parts: impl IntoIterator<Item = Self>, mark: &str) -> Self {
        let mut all = Self::default();
        for p in parts {
            if !all.blocks.is_empty() {
                all.blocks.push(paragraph(plain(mark)));
            }
            all.blocks.extend(p.blocks);
        }
        all
    }

    /// Takes `[[Label | https://...]]` out of its paragraphs.
    pub fn extract(self) -> (Self, Keyboard) {
        let (mut out, mut keys) = (Self::default(), Keyboard::new());
        for b in self.blocks {
            if let B::Paragraph(p) = &b {
                let (html, found) = Keyboard::extract(&inline(&p.text));
                if !found.is_empty() {
                    keys = keys.join(found);
                    out = out.line(&html);
                    continue;
                }
            }
            out.blocks.push(b);
        }
        (out, keys)
    }

    fn push(mut self, b: impl Into<B>) -> Self {
        self.blocks.push(b.into());
        self
    }

    /// A paragraph, from HTML like everything below. Nothing if it is empty.
    pub fn line(self, html: &str) -> Self {
        let text = from_html(html.trim());
        if text == T::TextEmpty { self } else { self.push(t::PageBlockParagraph { text }) }
    }

    pub fn heading(self, html: &str, level: u8) -> Self {
        // Bold by itself.
        let text = plain(&super::plain(html));
        match level {
            1 => self.push(t::PageBlockHeading1 { text }),
            2 => self.push(t::PageBlockHeading2 { text }),
            _ => self.push(t::PageBlockHeading3 { text }),
        }
    }

    pub fn code(self, text: &str) -> Self {
        self.push(t::PageBlockPreformatted { text: plain(text), language: String::new() })
    }

    /// Nothing without rows. With `head`, the first one names the columns.
    pub fn table(self, rows: &[Vec<String>], head: bool) -> Self {
        if rows.is_empty() {
            return self;
        }
        let row = |(n, cells): (usize, &Vec<String>)| {
            let cell = |html: &String| {
                t::PageTableCell {
                    header: head && n == 0,
                    align_center: false,
                    align_right: false,
                    valign_middle: false,
                    valign_bottom: false,
                    text: Some(from_html(html)),
                    colspan: None,
                    rowspan: None,
                }
                .into()
            };
            t::PageTableRow { cells: cells.iter().map(cell).collect() }.into()
        };
        self.push(t::PageBlockTable {
            bordered: true,
            striped: true,
            compact: false,
            title: T::TextEmpty,
            rows: rows.iter().enumerate().map(row).collect(),
        })
    }

    pub fn list(self, items: &[String]) -> Self {
        if items.is_empty() {
            return self;
        }
        let item = |html: &String| {
            t::PageListItemText { checkbox: false, checked: false, text: from_html(html) }.into()
        };
        self.push(t::PageBlockList { items: items.iter().map(item).collect() })
    }

    /// A part that opens when its title is pressed.
    pub fn details(self, title: &str, inside: Rich) -> Self {
        self.push(t::PageBlockDetails {
            open: false,
            blocks: inside.blocks,
            title: plain(&super::plain(title)),
        })
    }

    /// The same content for a normal message.
    pub fn html(&self) -> String {
        html(&self.blocks)
    }

    /// Whether Telegram would take it.
    pub fn fits(&self) -> bool {
        let (mut blocks, mut columns) = (0, 0);
        measure(&self.blocks, &mut blocks, &mut columns);
        let text = parse_html_message(&self.html()).0;
        !text.trim().is_empty()
            && utf16_len(&text) <= MAX_TEXT
            && blocks <= MAX_BLOCKS
            && columns <= MAX_COLUMNS
    }

    /// Whether a normal message would lose something.
    pub fn needed(&self) -> bool {
        self.blocks.iter().any(|b| matches!(b, B::Table(_)) || level(b).is_some())
            || utf16_len(&parse_html_message(&self.html()).0) > MAX_MESSAGE
    }

    /// Puts `icon` in front, on the same line if it starts with one.
    pub fn icon(mut self, icon: &str) -> Self {
        match self.blocks.first_mut() {
            Some(B::Paragraph(p)) => prepend(&mut p.text, &format!("{icon} ")),
            _ => self.blocks.insert(0, paragraph(plain(icon))),
        }
        self
    }

    /// A paragraph in bold at the top.
    pub fn headline(mut self, text: &str) -> Self {
        let bold = t::TextBold { text: plain(text) };
        self.blocks.insert(0, paragraph(bold.into()));
        self
    }

    /// Carries `mark` in its first text, like everything that the bot sends by itself.
    pub fn marked(mut self, mark: char) -> Self {
        if let Some(text) = self.blocks.iter_mut().find_map(first_text) {
            prepend(text, &mark.to_string());
        }
        self
    }

    pub fn input(&self) -> tl::enums::InputRichMessage {
        InputRichMessage::blocks(self.blocks.clone()).raw
    }
}

pub(super) fn plain(s: &str) -> T {
    t::TextPlain { text: s.into() }.into()
}

/// Text with formatting, from our own HTML.
fn from_html(html: &str) -> T {
    use tl::enums::MessageEntity as E;
    let (text, entities) = parse_html_message(html);
    let units: Vec<u16> = text.encode_utf16().collect();
    let mut edges: Vec<usize> = entities
        .iter()
        .flat_map(|e| [e.offset(), e.offset() + e.length()])
        .filter_map(|n| usize::try_from(n).ok())
        .chain([0, units.len()])
        .filter(|n| *n <= units.len())
        .collect();
    edges.sort_unstable();
    edges.dedup();
    // Between two edges the formatting stays the same.
    let part = |w: &[usize]| {
        let inside =
            |e: &&E| e.offset() as usize <= w[0] && w[1] <= (e.offset() + e.length()) as usize;
        let part = plain(&String::from_utf16_lossy(&units[w[0]..w[1]]));
        entities.iter().filter(inside).fold(part, |text, e| match e {
            E::Bold(_) => t::TextBold { text }.into(),
            E::Italic(_) => t::TextItalic { text }.into(),
            E::Underline(_) => t::TextUnderline { text }.into(),
            E::Strike(_) => t::TextStrike { text }.into(),
            E::Code(_) => t::TextFixed { text }.into(),
            E::TextUrl(u) if is_web(&u.url) => {
                t::TextUrl { text, url: u.url.clone(), webpage_id: 0 }.into()
            }
            _ => text,
        })
    };
    let mut texts: Vec<T> = edges.windows(2).map(part).collect();
    match texts.len() {
        0 => T::TextEmpty,
        1 => texts.remove(0),
        _ => t::TextConcat { texts }.into(),
    }
}

pub(super) fn paragraph(text: T) -> B {
    t::PageBlockParagraph { text }.into()
}

/// Passes every text through `f`. Kinds of blocks that we do not build ourselves become
/// paragraphs.
fn edit(b: &mut B, f: &dyn Fn(String) -> String) {
    let text = |x: &mut T| *x = from_html(&f(inline(x)));
    match b {
        B::Divider => {}
        B::Paragraph(x) => text(&mut x.text),
        B::Heading1(x) => text(&mut x.text),
        B::Heading2(x) => text(&mut x.text),
        B::Heading3(x) => text(&mut x.text),
        B::Heading4(x) => text(&mut x.text),
        B::Heading5(x) => text(&mut x.text),
        B::Heading6(x) => text(&mut x.text),
        B::Preformatted(x) => x.text = plain(&super::plain(&f(inline(&x.text)))),
        B::Math(_) => {}
        B::Blockquote(x) => {
            text(&mut x.text);
            text(&mut x.caption);
        }
        B::BlockquoteBlocks(x) => {
            x.blocks.iter_mut().for_each(|b| edit(b, f));
            text(&mut x.caption);
        }
        B::Details(x) => {
            text(&mut x.title);
            x.blocks.iter_mut().for_each(|b| edit(b, f));
        }
        B::List(x) => x.items.iter_mut().for_each(|i| match i {
            tl::enums::PageListItem::Text(i) => text(&mut i.text),
            tl::enums::PageListItem::Blocks(i) => i.blocks.iter_mut().for_each(|b| edit(b, f)),
        }),
        B::OrderedList(x) => x.items.iter_mut().for_each(|i| match i {
            tl::enums::PageListOrderedItem::Text(i) => text(&mut i.text),
            tl::enums::PageListOrderedItem::Blocks(i) => {
                i.blocks.iter_mut().for_each(|b| edit(b, f))
            }
        }),
        B::Table(x) => {
            text(&mut x.title);
            for tl::enums::PageTableRow::Row(r) in &mut x.rows {
                for tl::enums::PageTableCell::Cell(c) in &mut r.cells {
                    if let Some(x) = &mut c.text {
                        text(x);
                    }
                }
            }
        }
        other => *other = paragraph(from_html(&f(block(other, 0)))),
    }
}

fn prepend(text: &mut T, s: &str) {
    let old = std::mem::replace(text, T::TextEmpty);
    *text = t::TextConcat { texts: vec![plain(s), old] }.into();
}

fn first_text(b: &mut B) -> Option<&mut T> {
    match b {
        B::Paragraph(x) => Some(&mut x.text),
        B::Heading1(x) => Some(&mut x.text),
        B::Heading2(x) => Some(&mut x.text),
        B::Heading3(x) => Some(&mut x.text),
        B::Heading4(x) => Some(&mut x.text),
        B::Heading5(x) => Some(&mut x.text),
        B::Heading6(x) => Some(&mut x.text),
        B::Preformatted(x) => Some(&mut x.text),
        B::Blockquote(x) => Some(&mut x.text),
        B::BlockquoteBlocks(x) => x.blocks.iter_mut().find_map(first_text),
        B::Details(x) => Some(&mut x.title),
        B::List(x) => x.items.iter_mut().find_map(|i| match i {
            tl::enums::PageListItem::Text(i) => Some(&mut i.text),
            tl::enums::PageListItem::Blocks(i) => i.blocks.iter_mut().find_map(first_text),
        }),
        B::OrderedList(x) => x.items.iter_mut().find_map(|i| match i {
            tl::enums::PageListOrderedItem::Text(i) => Some(&mut i.text),
            tl::enums::PageListOrderedItem::Blocks(i) => i.blocks.iter_mut().find_map(first_text),
        }),
        B::Table(x) => x.rows.iter_mut().find_map(|r| {
            let tl::enums::PageTableRow::Row(r) = r;
            r.cells.iter_mut().find_map(|c| {
                let tl::enums::PageTableCell::Cell(c) = c;
                c.text.as_mut()
            })
        }),
        _ => None,
    }
}

fn level(b: &B) -> Option<&T> {
    match b {
        B::Title(x) => Some(&x.text),
        B::Header(x) => Some(&x.text),
        B::Subheader(x) => Some(&x.text),
        B::Heading1(x) => Some(&x.text),
        B::Heading2(x) => Some(&x.text),
        B::Heading3(x) => Some(&x.text),
        B::Heading4(x) => Some(&x.text),
        B::Heading5(x) => Some(&x.text),
        B::Heading6(x) => Some(&x.text),
        _ => None,
    }
}

/// Counts generously: list items and table rows too.
fn measure(all: &[B], blocks: &mut usize, columns: &mut usize) {
    for b in all {
        *blocks += 1;
        match b {
            B::BlockquoteBlocks(x) => measure(&x.blocks, blocks, columns),
            B::Details(x) => measure(&x.blocks, blocks, columns),
            B::List(x) => x.items.iter().for_each(|i| match i {
                tl::enums::PageListItem::Text(_) => *blocks += 1,
                tl::enums::PageListItem::Blocks(i) => measure(&i.blocks, blocks, columns),
            }),
            B::OrderedList(x) => x.items.iter().for_each(|i| match i {
                tl::enums::PageListOrderedItem::Text(_) => *blocks += 1,
                tl::enums::PageListOrderedItem::Blocks(i) => measure(&i.blocks, blocks, columns),
            }),
            B::Table(x) => {
                *blocks += x.rows.len();
                for tl::enums::PageTableRow::Row(r) in &x.rows {
                    *columns = r.cells.len().max(*columns);
                }
            }
            _ => {}
        }
    }
}

/// Blocks as HTML for a normal message.
pub(super) fn html(blocks: &[B]) -> String {
    let mut out = String::new();
    for b in blocks {
        let s = block(b, 0);
        if s.is_empty() {
            continue;
        }
        if !out.is_empty() {
            // A quote is set apart by its own looks.
            out.push_str(if out.ends_with("</blockquote>") { "\n" } else { "\n\n" });
        }
        out.push_str(&s);
    }
    out
}

fn captioned(icon: &str, c: &tl::enums::PageCaption) -> String {
    let tl::enums::PageCaption::Caption(c) = c;
    [icon.to_string(), inline(&c.text), inline(&c.credit)].join(" ").trim().to_string()
}

/// `depth` counts the lists around it.
fn block(b: &B, depth: usize) -> String {
    if let Some(title) = level(b) {
        return wrap("b", inline(title));
    }
    match b {
        B::Subtitle(x) => inline(&x.text),
        B::Kicker(x) => inline(&x.text),
        B::Paragraph(x) => inline(&x.text),
        B::Footer(x) => wrap("i", inline(&x.text)),
        B::Thinking(x) => wrap("i", inline(&x.text)),
        B::AuthorDate(x) => wrap("i", inline(&x.author)),
        B::Preformatted(x) => {
            let code = esc(words(&x.text).trim_end());
            match x.language.as_str() {
                _ if code.is_empty() => code,
                "" => format!("<pre><code>{code}</code></pre>"),
                l => format!("<pre><code class=\"language-{}\">{code}</code></pre>", esc(l)),
            }
        }
        B::Math(x) => wrap("code", esc(&x.source)),
        B::Divider => "———".into(),
        B::Blockquote(x) => quote(inline(&x.text), &x.caption),
        B::Pullquote(x) => quote(inline(&x.text), &x.caption),
        B::BlockquoteBlocks(x) => quote(html(&x.blocks), &x.caption),
        B::Details(x) => lines([wrap("b", inline(&x.title)), html(&x.blocks)]),
        B::Cover(x) => block(&x.cover, depth),
        B::Collage(x) => lines([html(&x.items), captioned("", &x.caption)]),
        B::Slideshow(x) => lines([html(&x.items), captioned("", &x.caption)]),
        B::EmbedPost(x) => lines([wrap("b", esc(&x.author)), html(&x.blocks)]),
        B::Photo(x) => captioned("🖼", &x.caption),
        B::Video(x) => captioned("🎬", &x.caption),
        B::Audio(x) => captioned("🎵", &x.caption),
        B::Document(x) => captioned("📎", &x.caption),
        B::Embed(x) => captioned("🔗", &x.caption),
        B::Map(x) => captioned("📍", &x.caption),
        B::RelatedArticles(x) => wrap("b", inline(&x.title)),
        B::ButtonRow(x) => {
            let all: Vec<_> =
                x.buttons.iter().map(|tl::enums::PageButton::Button(b)| inline(&b.text)).collect();
            all.join("  ")
        }
        B::List(x) => {
            let items = x.items.iter().map(|i| match i {
                tl::enums::PageListItem::Text(i) => {
                    item(depth, tick(i.checkbox, i.checked, "•"), inline(&i.text))
                }
                tl::enums::PageListItem::Blocks(i) => {
                    item(depth, tick(i.checkbox, i.checked, "•"), nested(&i.blocks, depth))
                }
            });
            lines(items)
        }
        B::OrderedList(x) => {
            let mut next = x.start.unwrap_or(1);
            let mut number = |num: &Option<String>, value: Option<i32>| {
                let n = value.unwrap_or(next);
                next = if x.reversed { n.saturating_sub(1) } else { n.saturating_add(1) };
                let n = num.clone().unwrap_or_else(|| n.to_string());
                format!("{}.", esc(n.trim_end_matches('.')))
            };
            let mut items = vec![];
            for i in &x.items {
                items.push(match i {
                    tl::enums::PageListOrderedItem::Text(i) => {
                        let n = number(&i.num, i.value);
                        item(depth, tick(i.checkbox, i.checked, &n), inline(&i.text))
                    }
                    tl::enums::PageListOrderedItem::Blocks(i) => {
                        let n = number(&i.num, i.value);
                        item(depth, tick(i.checkbox, i.checked, &n), nested(&i.blocks, depth))
                    }
                });
            }
            lines(items)
        }
        B::Table(x) => {
            let rows: Vec<Vec<String>> = x
                .rows
                .iter()
                .map(|tl::enums::PageTableRow::Row(r)| {
                    let cell = |tl::enums::PageTableCell::Cell(c): &tl::enums::PageTableCell| {
                        c.text.as_ref().map(words).unwrap_or_default().replace('\n', " ")
                    };
                    r.cells.iter().map(cell).collect()
                })
                .collect();
            let grid = if rows.is_empty() {
                String::new()
            } else {
                super::Text::new().table(&rows).html()
            };
            lines([wrap("b", inline(&x.title)), grid])
        }
        _ => String::new(),
    }
}

fn wrap(tag: &str, s: String) -> String {
    if s.trim().is_empty() { String::new() } else { format!("<{tag}>{s}</{tag}>") }
}

fn quote(body: String, caption: &T) -> String {
    wrap("blockquote", lines([body, wrap("i", inline(caption))]))
}

fn lines(all: impl IntoIterator<Item = String>) -> String {
    all.into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n")
}

fn tick(checkbox: bool, checked: bool, otherwise: &str) -> String {
    match (checkbox, checked) {
        (true, true) => "☑".into(),
        (true, false) => "☐".into(),
        _ => otherwise.into(),
    }
}

fn item(depth: usize, sign: String, body: String) -> String {
    format!("{}{sign} {body}", "   ".repeat(depth))
}

fn nested(blocks: &[B], depth: usize) -> String {
    lines(blocks.iter().map(|b| block(b, depth + 1)))
}

/// Only the words, without formatting or escaping.
fn words(x: &T) -> String {
    parse_html_message(&inline(x)).0
}

fn inline(x: &T) -> String {
    let tag = |name: &str, x: &T| {
        let s = inline(x);
        if s.is_empty() { s } else { format!("<{name}>{s}</{name}>") }
    };
    match x {
        T::TextEmpty | T::TextImage(_) => String::new(),
        T::TextPlain(x) => esc(&x.text),
        T::TextConcat(x) => x.texts.iter().map(inline).collect(),
        T::TextBold(x) => tag("b", &x.text),
        T::TextItalic(x) => tag("i", &x.text),
        T::TextUnderline(x) => tag("u", &x.text),
        T::TextStrike(x) => tag("s", &x.text),
        T::TextFixed(x) => tag("code", &x.text),
        T::TextMath(x) => wrap("code", esc(&x.source)),
        T::TextCustomEmoji(x) => esc(&x.alt),
        T::TextUrl(x) if is_web(&x.url) => {
            format!("<a href=\"{}\">{}</a>", esc(&x.url), inline(&x.text))
        }
        T::TextUrl(x) => inline(&x.text),
        T::TextMentionName(x) => {
            format!("<a href=\"tg://user?id={}\">{}</a>", x.user_id, inline(&x.text))
        }
        T::TextEmail(x) => inline(&x.text),
        T::TextSubscript(x) => inline(&x.text),
        T::TextSuperscript(x) => inline(&x.text),
        T::TextMarked(x) => inline(&x.text),
        T::TextPhone(x) => inline(&x.text),
        T::TextAnchor(x) => inline(&x.text),
        T::TextSpoiler(x) => inline(&x.text),
        T::TextMention(x) => inline(&x.text),
        T::TextHashtag(x) => inline(&x.text),
        T::TextBotCommand(x) => inline(&x.text),
        T::TextCashtag(x) => inline(&x.text),
        T::TextAutoUrl(x) => inline(&x.text),
        T::TextAutoEmail(x) => inline(&x.text),
        T::TextAutoPhone(x) => inline(&x.text),
        T::TextBankCard(x) => inline(&x.text),
        T::TextDate(x) => inline(&x.text),
        T::TextDiff(x) => inline(&x.text),
        T::TextButton(x) => inline(&x.text),
        T::TextTonAddress(x) => inline(&x.text),
    }
}

pub(super) fn is_web(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

/// Gives a rich message the text and formatting that a normal one would have.
pub fn flatten(mut m: Message) -> Message {
    if let tl::enums::Message::Message(raw) = &mut m.raw
        && raw.message.is_empty()
        && let Some(tl::enums::RichMessage::Message(rich)) = &raw.rich_message
    {
        let (text, entities) = parse_html_message(&html(&rich.blocks));
        raw.message = text;
        raw.entities = Some(entities);
    }
    m
}

/// Whether Telegram left out the end of a long one.
pub fn is_partial(m: &Message) -> bool {
    matches!(m.rich_message(), Some(tl::enums::RichMessage::Message(r)) if r.part)
}

/// Puts the complete content in the place of a partial one.
pub fn complete(mut m: Message, whole: tl::enums::RichMessage) -> Message {
    if let tl::enums::Message::Message(raw) = &mut m.raw {
        raw.message.clear();
        raw.rich_message = Some(whole);
    }
    flatten(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: &str = "## Hasil\n\n| Nama | Umur |\n|:--|--:|\n| **Budi** | 7 |\n| Ani & Co | 12 |\n\n- [x] beres\n- [ ] belum\n\nAkhir";

    #[test]
    fn tables_and_ticks_survive_as_text() {
        let r = Rich::markdown(ALL);
        assert!(r.needed() && r.fits());
        assert_eq!(
            r.html(),
            "<b>Hasil</b>\n\n<pre>Nama      Umur\nBudi      7\nAni &amp; Co  12</pre>\n\n☑ beres\n☐ belum\n\nAkhir"
        );
    }

    #[test]
    fn only_where_it_helps() {
        assert!(!Rich::markdown("**Empat**\n\n- a\n- b\n\n`x`").needed());
        assert!(Rich::markdown(&"kata ".repeat(1000)).needed());
        assert!(!Rich::markdown(&"kata ".repeat(8000)).fits());
        assert!(!Rich::markdown(&"- a\n".repeat(600)).fits());
        assert!(!Rich::markdown("  ").fits());
        let wide = |c: &str| format!("|{}|", vec![c; 21].join("|"));
        assert!(!Rich::markdown(&format!("{}\n{}\n", wide("a"), wide("-"))).fits());
    }

    #[test]
    fn marked_and_decorated() {
        let shown = |md: &str| parse_html_message(&Rich::markdown(md).marked('*').html()).0;
        assert_eq!(shown("halo"), "*halo");
        assert_eq!(shown("- a\n- b"), "• *a\n• b");
        assert_eq!(shown("---\n> x"), "———\n\n*x");
        assert!(shown("|a|b|\n|-|-|\n|c|d|").starts_with("*a"));
        let r = Rich::markdown("halo").icon("🤖").headline("❓ x<y");
        assert_eq!(r.html(), "<b>❓ x&lt;y</b>\n\n🤖 halo");
        assert_eq!(Rich::markdown("# A").icon("🤖").html(), "🤖\n\n<b>A</b>");
    }

    #[test]
    fn stored_and_filled_in() {
        let md = "# Halo {name}\n\n| {name} | b |\n|--|--|\n| c | **{name}** |\n\n> q\n\n```\n{name}\n```\n1. a\n   - b";
        let r = Rich::markdown(md);
        let r2 = Rich::decode(&r.encode()).unwrap();
        assert_eq!(r, r2);
        assert_eq!(Rich::decode("AAAA"), None);
        assert_eq!(r2.clone().map(&|s| s), r2, "nothing of our own gets lost");
        let html = r2.map(&|s| s.replace("{name}", "&lt;Budi&gt;")).html();
        assert_eq!(html.matches("&lt;Budi&gt;").count(), 4, "{html}");
        assert!(!html.contains("{name}"));
    }

    #[test]
    fn variants_and_buttons() {
        let r =
            Rich::join(["# a", "b\n\n[[Situs | https://a.b]] [[X | y]]"].map(Rich::markdown), "%");
        let parts = r.split("%");
        assert_eq!(parts.len(), 2);
        let (rest, keys) = parts[1].clone().extract();
        assert_eq!(rest.html(), "b\n\n[[X | y]]");
        assert!(keys.links().contains("Situs") && !keys.links().contains('y'));
    }

    #[test]
    fn absurd_nesting_does_no_harm() {
        for md in [">".repeat(20_000) + "x", "*a **b ".repeat(5000), "- ".repeat(9000) + "x"] {
            assert!(Rich::markdown(&md).html().contains(['x', 'a']));
        }
    }
}
