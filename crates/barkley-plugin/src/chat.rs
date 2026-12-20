//! Chat messages, shared by every plugin that shows a conversation.
//!
//! A plugin sends [`Node::Message`]; Barkley expands it with [`expand`] into
//! plain elements: yours as a bubble (a leading `> ` quote above the text),
//! replies as selectable paragraphs and fenced code blocks.

use serde::{Deserialize, Serialize};

use crate::{Align, Node, TextStyle};

/// Who wrote a [`Node::Message`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Speaker {
    /// You: a bubble on the right.
    User,
    /// The other side: full-width paragraphs and code.
    Assistant,
}

/// A message as the elements Barkley draws.
pub fn expand(from: Speaker, text: &str) -> Node {
    match from {
        Speaker::User => Node::bubble(question(text), Align::Trailing),
        Speaker::Assistant => Node::Column { children: blocks(text), gap: 8 },
    }
}

/// Your message waiting its turn: the bubble, marked "Queued" under it.
pub fn queued(text: &str) -> Node {
    Node::Column {
        children: vec![
            Node::message(Speaker::User, text),
            Node::Text {
                text: "Queued".into(),
                style: TextStyle::Secondary,
                align: Align::Trailing,
                markdown: false,
                selectable: false,
            },
        ],
        gap: 4,
    }
}

/// Your message; leading `> ` lines (a reply quoting a block) show as a quote above it.
pub fn question(text: &str) -> Node {
    let quoted: Vec<&str> = text.lines().take_while(|l| l.starts_with('>')).collect();
    if quoted.is_empty() {
        return Node::text(text).selectable();
    }
    let quote: Vec<&str> = quoted.iter().map(|l| l.strip_prefix("> ").unwrap_or(&l[1..])).collect();
    let rest: Vec<&str> = text.lines().skip(quoted.len()).collect();
    Node::Column {
        children: vec![
            Node::quote(Node::styled(quote.join("\n"), TextStyle::Secondary)),
            Node::text(rest.join("\n").trim()).selectable(),
        ],
        gap: 6,
    }
}

/// A reply as selectable blocks: paragraphs (split on blank lines) and
/// fenced code. A fence still open (the reply is streaming) shows as code.
pub fn blocks(text: &str) -> Vec<Node> {
    fn flush(para: &mut String, out: &mut Vec<Node>) {
        if !para.is_empty() {
            out.push(Node::markdown(std::mem::take(para)).selectable());
        }
    }
    let (mut out, mut para, mut code) = (Vec::new(), String::new(), None::<String>);
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            match code.take() {
                Some(c) => out.push(Node::code(c.trim_end_matches('\n')).selectable()),
                None => {
                    flush(&mut para, &mut out);
                    code = Some(String::new());
                }
            }
        } else if let Some(c) = code.as_mut() {
            c.push_str(line);
            c.push('\n');
        } else if line.trim().is_empty() {
            flush(&mut para, &mut out);
        } else {
            if !para.is_empty() {
                para.push('\n');
            }
            para.push_str(line);
        }
    }
    if let Some(c) = code.filter(|c| !c.is_empty()) {
        out.push(Node::code(c.trim_end_matches('\n')).selectable());
    }
    flush(&mut para, &mut out);
    out
}

/// The first line worth showing in a list row: whitespace collapsed, inline
/// markup removed, quote and fence lines skipped.
pub fn summary(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('>') && !l.starts_with("```"))
        .unwrap_or("");
    line.replace("**", "").replace(['*', '`'], "").split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reply_splits_into_paragraphs_and_code() {
        let text = "First **para**\nsame para\n\n```rust\nfn main() {}\n\nlet x = 1;\n```\nAfter.\n\n```sh\nls";
        assert_eq!(
            blocks(text),
            [
                Node::markdown("First **para**\nsame para").selectable(),
                Node::code("fn main() {}\n\nlet x = 1;").selectable(),
                Node::markdown("After.").selectable(),
                Node::code("ls").selectable(),
            ]
        );
    }

    #[test]
    fn quoted_message_shows_the_quote_above_the_text() {
        assert_eq!(question("plain"), Node::text("plain").selectable());
        assert_eq!(
            question("> fn main() {}\n>     x\n\nwhy?"),
            Node::Column {
                children: vec![
                    Node::quote(Node::styled("fn main() {}\n    x", TextStyle::Secondary)),
                    Node::text("why?").selectable(),
                ],
                gap: 6,
            }
        );
    }

    #[test]
    fn user_message_is_a_trailing_bubble() {
        assert_eq!(expand(Speaker::User, "hi"), Node::bubble(Node::text("hi").selectable(), Align::Trailing));
    }

    #[test]
    fn summary_skips_quotes_and_markup() {
        assert_eq!(summary("> quoted\n\n```\ncode\n```"), "code");
        assert_eq!(summary("\n> q\n**Bold**  `x`\nmore"), "Bold x");
    }
}
