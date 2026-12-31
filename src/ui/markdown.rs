use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};

use crate::util::esc;

/// Markdown, as language models write it, to Telegram's HTML. The parser in grammers loses line
/// breaks, bullets and unknown tags, and panics on malformed `tg://` links.
pub fn from_markdown(markdown: &str) -> String {
    let mut out = String::with_capacity(markdown.len());
    // Number of the next item for each open list, `None` for bullets.
    let mut lists: Vec<Option<u64>> = vec![];
    // Whether each open link was written out as a tag.
    let mut links: Vec<bool> = vec![];
    for event in Parser::new_ext(markdown, Options::ENABLE_STRIKETHROUGH) {
        match event {
            Event::Text(s) | Event::Html(s) | Event::InlineHtml(s) => out.push_str(&esc(&s)),
            Event::Code(s) => out.push_str(&format!("<code>{}</code>", esc(&s))),
            Event::SoftBreak | Event::HardBreak => out.push('\n'),
            Event::Rule => out.push_str("———\n\n"),
            Event::Start(tag) => match tag {
                Tag::Strong => out.push_str("<b>"),
                Tag::Emphasis => out.push_str("<i>"),
                Tag::Strikethrough => out.push_str("<s>"),
                Tag::Heading { .. } => out.push_str("<b>"),
                Tag::BlockQuote(_) => out.push_str("<blockquote>"),
                Tag::CodeBlock(CodeBlockKind::Fenced(lang)) if !lang.is_empty() => {
                    let lang = lang.split_whitespace().next().unwrap_or_default();
                    out.push_str(&format!("<pre><code class=\"language-{}\">", esc(lang)));
                }
                Tag::CodeBlock(_) => out.push_str("<pre><code>"),
                Tag::Link { dest_url, .. } => {
                    let web = dest_url.starts_with("https://") || dest_url.starts_with("http://");
                    links.push(web);
                    if web {
                        out.push_str(&format!("<a href=\"{}\">", esc(&dest_url)));
                    }
                }
                Tag::List(first) => {
                    // A list inside an item starts on its own line.
                    if !lists.is_empty() && !out.ends_with('\n') {
                        out.push('\n');
                    }
                    lists.push(first);
                }
                Tag::Item => {
                    out.push_str(&"   ".repeat(lists.len().saturating_sub(1)));
                    match lists.last_mut() {
                        Some(Some(n)) => {
                            out.push_str(&format!("{n}. "));
                            *n += 1;
                        }
                        _ => out.push_str("• "),
                    }
                }
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Strong => out.push_str("</b>"),
                TagEnd::Emphasis => out.push_str("</i>"),
                TagEnd::Strikethrough => out.push_str("</s>"),
                TagEnd::Heading(_) => out.push_str("</b>\n\n"),
                TagEnd::Paragraph => out.push_str("\n\n"),
                TagEnd::BlockQuote(_) => {
                    out.truncate(out.trim_end().len());
                    out.push_str("</blockquote>\n");
                }
                TagEnd::CodeBlock => {
                    out.truncate(out.trim_end().len());
                    out.push_str("</code></pre>\n\n");
                }
                TagEnd::Link if links.pop() == Some(true) => out.push_str("</a>"),
                TagEnd::Item => {
                    out.truncate(out.trim_end().len());
                    out.push('\n');
                }
                TagEnd::List(_) => {
                    lists.pop();
                    if lists.is_empty() {
                        out.push('\n');
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
    out.truncate(out.trim_end().len());
    out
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
}
