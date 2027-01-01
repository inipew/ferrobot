use grammers_client::tl::{self, enums::PageBlock, enums::RichText, types as t};
use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag};

use super::rich::{html, is_web, paragraph, plain};

/// Deeper than this only the text counts. Telegram allows 16 levels.
const DEPTH: usize = 12;

/// Markdown, as language models write it, to Telegram's HTML. The parser in grammers loses line
/// breaks, bullets and unknown tags, and panics on malformed `tg://` links.
pub fn from_markdown(markdown: &str) -> String {
    html(&blocks(markdown))
}

/// Markdown to the blocks of a rich message.
pub(super) fn blocks(markdown: &str) -> Vec<PageBlock> {
    let options = Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TABLES
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_MATH;
    Reader { events: Parser::new_ext(markdown, options), depth: 0, task: None }.blocks()
}

struct Reader<'a> {
    events: Parser<'a>,
    depth: usize,
    /// The checkbox of the current list item.
    task: Option<bool>,
}

fn join(mut all: Vec<RichText>) -> RichText {
    match all.len() {
        0 => RichText::TextEmpty,
        1 => all.remove(0),
        _ => t::TextConcat { texts: all }.into(),
    }
}

/// Ends the paragraph that is being collected.
fn flush(line: &mut Vec<RichText>, out: &mut Vec<PageBlock>) {
    if !line.is_empty() {
        out.push(paragraph(join(std::mem::take(line))));
    }
}

fn leaf(e: Event) -> RichText {
    match e {
        Event::Code(s) => t::TextFixed { text: plain(&s) }.into(),
        Event::SoftBreak | Event::HardBreak => plain("\n"),
        // Prices look like this as well.
        Event::InlineMath(s) => plain(&format!("${s}$")),
        Event::DisplayMath(s) => t::TextMath { source: s.trim().into() }.into(),
        Event::Text(s) | Event::Html(s) | Event::InlineHtml(s) => plain(&s),
        _ => RichText::TextEmpty,
    }
}

impl Reader<'_> {
    /// Everything up to the end of the element whose start was read last.
    fn blocks(&mut self) -> Vec<PageBlock> {
        let (mut out, mut line) = (vec![], vec![]);
        while let Some(e) = self.events.next() {
            match e {
                Event::End(_) => break,
                Event::Rule => {
                    flush(&mut line, &mut out);
                    out.push(PageBlock::Divider);
                }
                Event::TaskListMarker(done) => self.task = Some(done),
                Event::Start(tag) if is_inline(&tag) => line.push(self.span(tag)),
                Event::Start(tag) => {
                    flush(&mut line, &mut out);
                    self.block(tag, &mut out);
                }
                e => line.push(leaf(e)),
            }
        }
        flush(&mut line, &mut out);
        out
    }

    /// Like `blocks`, for elements that hold only text.
    fn line(&mut self) -> RichText {
        let mut line = vec![];
        while let Some(e) = self.events.next() {
            match e {
                Event::End(_) => break,
                Event::TaskListMarker(done) => self.task = Some(done),
                Event::Start(tag) => line.push(self.span(tag)),
                e => line.push(leaf(e)),
            }
        }
        join(line)
    }

    fn span(&mut self, tag: Tag) -> RichText {
        if self.depth >= DEPTH {
            return plain(&self.raw());
        }
        self.depth += 1;
        let text = self.line();
        self.depth -= 1;
        match tag {
            Tag::Strong => t::TextBold { text }.into(),
            Tag::Emphasis => t::TextItalic { text }.into(),
            Tag::Strikethrough => t::TextStrike { text }.into(),
            Tag::Link { dest_url: url, .. } | Tag::Image { dest_url: url, .. } if is_web(&url) => {
                // An image without a description would leave nothing to press.
                let text = if text == RichText::TextEmpty { plain(&url) } else { text };
                t::TextUrl { text, url: url.into_string(), webpage_id: 0 }.into()
            }
            _ => text,
        }
    }

    /// The text of an element, whatever is in it.
    fn raw(&mut self) -> String {
        let (mut out, mut open) = (String::new(), 1);
        while open > 0
            && let Some(e) = self.events.next()
        {
            match e {
                Event::Start(_) => open += 1,
                Event::End(_) => open -= 1,
                Event::SoftBreak | Event::HardBreak => out.push('\n'),
                Event::Text(s) | Event::Code(s) | Event::Html(s) | Event::InlineHtml(s) => {
                    out.push_str(&s)
                }
                Event::InlineMath(s) | Event::DisplayMath(s) => out.push_str(&s),
                _ => {}
            }
        }
        out
    }

    fn block(&mut self, tag: Tag, out: &mut Vec<PageBlock>) {
        if self.depth >= DEPTH {
            return out.push(paragraph(plain(&self.raw())));
        }
        self.depth += 1;
        match tag {
            Tag::Paragraph => out.push(paragraph(self.line())),
            Tag::Heading { level, .. } => {
                let text = self.line();
                out.push(match level {
                    HeadingLevel::H1 => t::PageBlockHeading1 { text }.into(),
                    HeadingLevel::H2 => t::PageBlockHeading2 { text }.into(),
                    HeadingLevel::H3 => t::PageBlockHeading3 { text }.into(),
                    HeadingLevel::H4 => t::PageBlockHeading4 { text }.into(),
                    HeadingLevel::H5 => t::PageBlockHeading5 { text }.into(),
                    HeadingLevel::H6 => t::PageBlockHeading6 { text }.into(),
                });
            }
            Tag::CodeBlock(kind) => {
                let language = match &kind {
                    CodeBlockKind::Fenced(l) => l.split_whitespace().next().unwrap_or_default(),
                    CodeBlockKind::Indented => "",
                };
                let text = plain(self.raw().trim_end());
                out.push(t::PageBlockPreformatted { text, language: language.into() }.into());
            }
            Tag::HtmlBlock => out.push(paragraph(plain(self.raw().trim_end()))),
            Tag::BlockQuote(_) => {
                let blocks = self.blocks();
                let caption = RichText::TextEmpty;
                out.push(match &blocks[..] {
                    [PageBlock::Paragraph(p)] => {
                        let text = p.text.clone();
                        t::PageBlockBlockquote { collapsed: false, text, caption }.into()
                    }
                    _ => t::PageBlockBlockquoteBlocks { blocks, caption }.into(),
                });
            }
            Tag::List(first) => out.push(self.list(first)),
            Tag::Table(columns) => out.push(self.table(&columns)),
            _ => out.extend(self.blocks()),
        }
        self.depth -= 1;
    }

    fn list(&mut self, first: Option<u64>) -> PageBlock {
        let mut items = vec![];
        // Its items, until the end of the list itself.
        while let Some(Event::Start(_)) = self.events.next() {
            let outer = self.task.take();
            let blocks = self.blocks();
            items.push((std::mem::replace(&mut self.task, outer), blocks));
        }
        let Some(first) = first else {
            let items = items.into_iter().map(|(task, blocks)| {
                let (checkbox, checked) = (task.is_some(), task == Some(true));
                match &blocks[..] {
                    [PageBlock::Paragraph(p)] => {
                        t::PageListItemText { checkbox, checked, text: p.text.clone() }.into()
                    }
                    _ => t::PageListItemBlocks { checkbox, checked, blocks }.into(),
                }
            });
            return t::PageBlockList { items: items.collect() }.into();
        };
        let items = items.into_iter().map(|(task, blocks)| {
            let (checkbox, checked) = (task.is_some(), task == Some(true));
            let (num, value, r#type) = (None, None, None);
            match &blocks[..] {
                [PageBlock::Paragraph(p)] => {
                    let text = p.text.clone();
                    t::PageListOrderedItemText { checkbox, checked, num, text, value, r#type }
                        .into()
                }
                _ => t::PageListOrderedItemBlocks { checkbox, checked, num, blocks, value, r#type }
                    .into(),
            }
        });
        let start = i32::try_from(first).ok().filter(|n| *n != 1);
        t::PageBlockOrderedList { reversed: false, items: items.collect(), start, r#type: None }
            .into()
    }

    fn table(&mut self, columns: &[Alignment]) -> PageBlock {
        let mut rows: Vec<tl::enums::PageTableRow> = vec![];
        // The head, then each row.
        while let Some(Event::Start(row)) = self.events.next() {
            let mut cells: Vec<tl::enums::PageTableCell> = vec![];
            while let Some(Event::Start(_)) = self.events.next() {
                let align = columns.get(cells.len());
                let cell = t::PageTableCell {
                    header: matches!(row, Tag::TableHead),
                    align_center: align == Some(&Alignment::Center),
                    align_right: align == Some(&Alignment::Right),
                    valign_middle: false,
                    valign_bottom: false,
                    text: Some(self.line()),
                    colspan: None,
                    rowspan: None,
                };
                cells.push(cell.into());
            }
            rows.push(t::PageTableRow { cells }.into());
        }
        t::PageBlockTable {
            bordered: true,
            striped: true,
            compact: false,
            title: RichText::TextEmpty,
            rows,
        }
        .into()
    }
}

fn is_inline(tag: &Tag) -> bool {
    matches!(
        tag,
        Tag::Strong | Tag::Emphasis | Tag::Strikethrough | Tag::Link { .. } | Tag::Image { .. }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_layout_and_escapes() {
        let h = from_markdown(
            "# Judul\nsatu\ndua **tebal**\n\n- a `x<y`\n- b\n  1. c\n  2. d\n\n```rust\n1 < 2;\n```\n1 < 2 & <script>x",
        );
        assert_eq!(
            h,
            "<b>Judul</b>\n\nsatu\ndua <b>tebal</b>\n\n• a <code>x&lt;y</code>\n• b\n   1. c\n   2. d\n\n\
             <pre><code class=\"language-rust\">1 &lt; 2;</code></pre>\n\n1 &lt; 2 &amp; &lt;script&gt;x"
        );
        assert_eq!(from_markdown("<div>\nx"), "&lt;div&gt;\nx");
    }

    #[test]
    fn only_web_links() {
        assert_eq!(
            from_markdown("[a](https://b.c/?x=1&y=2)"),
            "<a href=\"https://b.c/?x=1&amp;y=2\">a</a>"
        );
        assert_eq!(from_markdown("[a](tg://user?id=abc) [b](javascript:x)"), "a b");
    }

    #[test]
    fn prices_are_no_formulas() {
        assert_eq!(from_markdown("dari $5-$6, atau $x$"), "dari $5-$6, atau $x$");
        assert_eq!(from_markdown("$$a<b$$"), "<code>a&lt;b</code>");
    }

    #[test]
    fn loose_lists_and_quotes() {
        assert_eq!(from_markdown("3. a\n\n4. b"), "3. a\n4. b");
        assert_eq!(from_markdown("> a\n>\n> b\n\nc"), "<blockquote>a\n\nb</blockquote>\nc");
        assert_eq!(from_markdown("- [x] a\n  - b\n- [ ] c"), "☑ a\n   • b\n☐ c");
    }
}
