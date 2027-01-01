use std::collections::HashSet;

use grammers_client::tl::enums::MessageEntity as E;

use crate::util::esc;

/// Tags for one entity; `None` for kinds that Telegram recognizes by itself or that HTML cannot
/// express here.
fn tags(e: &E) -> Option<(String, &'static str)> {
    let simple = |open: &str, close| Some((open.to_string(), close));
    match e {
        E::Bold(_) => simple("<b>", "</b>"),
        E::Italic(_) => simple("<i>", "</i>"),
        E::Underline(_) => simple("<u>", "</u>"),
        E::Strike(_) => simple("<s>", "</s>"),
        E::Code(_) => simple("<code>", "</code>"),
        E::Pre(p) if p.language.is_empty() => simple("<pre>", "</pre>"),
        E::Pre(p) => {
            Some((format!("<pre><code class=\"language-{}\">", esc(&p.language)), "</code></pre>"))
        }
        E::Blockquote(q) if q.collapsed => simple("<blockquote expandable>", "</blockquote>"),
        E::Blockquote(_) => simple("<blockquote>", "</blockquote>"),
        E::TextUrl(u) => Some((format!("<a href=\"{}\">", esc(&u.url)), "</a>")),
        E::MentionName(m) => Some((format!("<a href=\"tg://user?id={}\">", m.user_id), "</a>")),
        _ => None,
    }
}

/// The formatting of what comes after the first `skip` units of a text.
pub fn after(entities: &[E], skip: i32) -> Vec<E> {
    let one = |e: &E| {
        macro_rules! moved {
            ($($kind:ident)*) => {
                match e {
                    $(E::$kind(x) => {
                        let mut x = x.clone();
                        x.offset -= skip;
                        E::$kind(x)
                    })*
                    _ => return None,
                }
            };
        }
        let moved = moved!(Bold Italic Underline Strike Code Pre Blockquote TextUrl MentionName);
        (moved.offset() >= 0).then_some(moved)
    };
    entities.iter().filter_map(one).collect()
}

/// Text and formatting of a message as HTML. The one in grammers does not escape the text, so
/// `a < b` or a literal `<b>` would come back as something else.
pub fn to_html(text: &str, entities: &[E]) -> String {
    weave(text, entities, tags, |c, out| match c {
        '&' => out.push_str("&amp;"),
        '<' => out.push_str("&lt;"),
        '>' => out.push_str("&gt;"),
        c => out.push(c),
    })
}

/// The Markdown someone typed. Telegram's apps turn parts of it, like `**bold**`, into
/// formatting before the message is sent; this puts the signs back.
pub fn to_markdown(text: &str, entities: &[E]) -> String {
    let signs = |e: &E| {
        let same = |s: &'static str| Some((s.to_string(), s.to_string()));
        match e {
            E::Bold(_) => same("**"),
            E::Italic(_) => same("*"),
            E::Strike(_) => same("~~"),
            E::Code(_) => same("`"),
            E::Pre(p) => Some((format!("\n```{}\n", p.language), "\n```\n".into())),
            E::TextUrl(u) => Some(("[".into(), format!("]({})", u.url))),
            _ => None,
        }
    };
    weave(text, entities, signs, |c, out| out.push(c))
}

fn weave<S: AsRef<str>>(
    text: &str,
    entities: &[E],
    tags: impl Fn(&E) -> Option<(String, S)>,
    put: impl Fn(char, &mut String),
) -> String {
    let mut spans: Vec<_> = entities
        .iter()
        .filter(|e| e.length() > 0)
        .filter_map(|e| tags(e).map(|t| (e.offset(), e.offset() + e.length(), t)))
        .collect();
    // Longer ones outside.
    spans.sort_by_key(|(from, to, _)| (*from, -*to));
    let edges: HashSet<i32> = spans.iter().flat_map(|s| [s.0, s.1]).collect();
    let mut out = String::with_capacity(text.len());
    let mut open: Vec<usize> = vec![];
    let mut at = 0;
    for c in text.chars().map(Some).chain([None]) {
        let end = c.is_none();
        // Nothing changes in between, so the spans are not compared for every letter.
        if end || edges.contains(&at) {
            let wanted: Vec<usize> = (0..spans.len())
                .filter(|i| !end && spans[*i].0 <= at && at < spans[*i].1)
                .collect();
            // Closed down to what stays the same, so that tags are always properly nested.
            let same = open.iter().zip(&wanted).take_while(|(a, b)| a == b).count();
            open.drain(same..).rev().for_each(|i| out.push_str(spans[i].2.1.as_ref()));
            wanted[same..].iter().for_each(|i| out.push_str(&spans[*i].2.0));
            open = wanted;
        }
        if let Some(c) = c {
            put(c, &mut out);
            at += c.len_utf16() as i32;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use grammers_client::parsers::parse_html_message;

    fn back(html: &str) -> String {
        let (text, entities) = parse_html_message(html);
        to_html(&text, &entities)
    }

    #[test]
    fn round_trips() {
        for s in [
            "biasa &lt;b&gt; 1 &lt; 2 &amp; 3",
            "<b>a<i>b</i></b>c 😀 <u>d</u>",
            "<a href=\"https://a.b/?x=1&amp;y=2\">t</a>",
            "<pre><code class=\"language-rust\">1 &lt; 2</code></pre>",
            "<blockquote>x\ny</blockquote>",
        ] {
            assert_eq!(back(s), s);
        }
    }

    #[test]
    fn typed_markdown_comes_back() {
        let (text, entities) = parse_html_message(
            "# A\n<b>x</b> &lt; <i>y</i> <a href=\"https://a.b\">t</a>\n<pre><code class=\"language-rust\">1;</code></pre>",
        );
        assert_eq!(
            to_markdown(&text, &entities),
            "# A\n**x** < *y* [t](https://a.b)\n\n```rust\n1;\n```\n"
        );
    }

    #[test]
    fn overlapping_entities_stay_nested() {
        use grammers_client::tl::types::{MessageEntityBold, MessageEntityItalic};
        let b = MessageEntityBold { offset: 0, length: 4 }.into();
        let i = MessageEntityItalic { offset: 2, length: 4 }.into();
        assert_eq!(to_html("abcdef", &[b, i]), "<b>ab<i>cd</i></b><i>ef</i>");
    }
}
