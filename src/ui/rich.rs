//! Rich messages: headings, real tables, nested lists and more, in up to 32768 characters.
//!
//! Telegram keeps their content apart from the normal text, which stays empty. So [`flatten`]
//! turns what arrives into ordinary text with formatting, for everything that reads messages.
//! In the other direction [`Rich`] is built from Markdown.

use grammers_client::message::{InputRichMessage, Message};
use grammers_client::parsers::parse_html_message;
use grammers_client::tl::{self, enums::PageBlock as B, enums::RichText as T, types as t};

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

pub(super) fn paragraph(text: T) -> B {
    t::PageBlockParagraph { text }.into()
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
    fn absurd_nesting_does_no_harm() {
        for md in [">".repeat(20_000) + "x", "*a **b ".repeat(5000), "- ".repeat(9000) + "x"] {
            assert!(Rich::markdown(&md).html().contains(['x', 'a']));
        }
    }
}
