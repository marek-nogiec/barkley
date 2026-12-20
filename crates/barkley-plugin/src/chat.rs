//! Chat messages, shared by every plugin that shows a conversation.
//!
//! A plugin sends [`Node::Message`]; Barkley expands it with [`expand`] into
//! plain elements: yours as a bubble (a leading `> ` quote above the text),
//! replies as selectable paragraphs and fenced code blocks.

use serde::{Deserialize, Serialize};
use serde_json::Value;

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

/// A tool call as the elements Barkley draws: a spinner while it runs,
/// else "● **Name** detail" with "⎿ result" under it.
pub fn expand_tool(name: &str, detail: &str, result: Option<&str>, error: bool, running: bool) -> Node {
    let name = pretty_tool_name(name);
    if running {
        let label = if detail.is_empty() { name } else { format!("{name} {detail}") };
        return Node::spinner(Some(&label));
    }
    let head =
        if detail.is_empty() { format!("● **{name}**") } else { format!("● **{name}** {}", markdown_safe(detail)) };
    let mut children = vec![Node::Text {
        text: head,
        style: TextStyle::Secondary,
        align: Align::Leading,
        markdown: true,
        selectable: false,
    }];
    if let Some(result) = result.filter(|r| !r.is_empty()) {
        children
            .push(Node::styled(format!("  ⎿  {result}"), if error { TextStyle::Error } else { TextStyle::Secondary }));
    }
    Node::Column { children, gap: 2 }
}

/// A tool call from its name and JSON input, as a [`Node::Tool`]. `result` is
/// the tool's output (text) and whether it failed; `None` while it runs.
pub fn tool_use(name: &str, input: &Value, result: Option<(&str, bool)>, running: bool) -> Node {
    Node::Tool {
        name: name.to_string(),
        detail: tool_detail(name, input),
        result: result.map(|(text, _)| result_summary(text)),
        error: result.is_some_and(|(_, e)| e),
        running,
    }
}

/// The part of a tool's input worth a glance: the command, path, query or URL.
pub fn tool_detail(name: &str, input: &Value) -> String {
    let key = match name {
        "Bash" => "command",
        "Read" | "Write" | "Edit" | "MultiEdit" | "NotebookEdit" => "file_path",
        "Grep" | "Glob" => "pattern",
        "WebSearch" => "query",
        "WebFetch" => "url",
        "Task" | "Agent" => "description",
        "Skill" => "skill",
        _ => "",
    };
    let value = input.get(key).and_then(Value::as_str).or_else(|| {
        // Anything else: its first short text field.
        input.as_object()?.values().filter_map(Value::as_str).find(|v| !v.is_empty())
    });
    let mut text = one_line(value.unwrap_or_default());
    if let Some(home) = std::env::var("HOME").ok().filter(|h| !h.is_empty()) {
        text = text.replace(&home, "~");
    }
    shorten(&text, 90)
}

/// A tool's output for the chat: its first non-empty line, and how many more.
pub fn result_summary(text: &str) -> String {
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let Some(first) = lines.first() else { return String::new() };
    // Shown as plain text: markup would stay as literal ** and `.
    let first = shorten(&first.replace("**", "").replace('`', ""), 110);
    match lines.len() {
        1 => first,
        n => format!("{first} (+{} lines)", n - 1),
    }
}

/// "WebSearch" → "Web Search"; an MCP tool by its own name ("mcp__x__send" → "send").
fn pretty_tool_name(name: &str) -> String {
    let name = name.rsplit("__").next().unwrap_or(name);
    let mut out = String::new();
    for (i, c) in name.chars().enumerate() {
        if i > 0 && c.is_uppercase() && !out.ends_with(' ') {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn shorten(s: &str, max: usize) -> String {
    if s.chars().count() <= max { s.to_string() } else { format!("{}…", s.chars().take(max - 1).collect::<String>()) }
}

/// Inline markup characters in a detail would restyle it; drop them.
fn markdown_safe(s: &str) -> String {
    s.replace(['*', '`'], "")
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
        return reading(text, false);
    }
    let quote: Vec<&str> = quoted.iter().map(|l| l.strip_prefix("> ").unwrap_or(&l[1..])).collect();
    let rest: Vec<&str> = text.lines().skip(quoted.len()).collect();
    Node::Column {
        children: vec![
            Node::quote(Node::styled(quote.join("\n"), TextStyle::Secondary)),
            reading(rest.join("\n").trim(), false),
        ],
        gap: 6,
    }
}

/// A reply as selectable blocks: paragraphs (split on blank lines) and
/// fenced code. A fence still open (the reply is streaming) shows as code.
pub fn blocks(text: &str) -> Vec<Node> {
    fn flush(para: &mut String, out: &mut Vec<Node>) {
        if !para.is_empty() {
            out.push(reading(std::mem::take(para), true));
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

/// Message text: the reading font, reachable with the arrow keys.
fn reading(text: impl Into<String>, markdown: bool) -> Node {
    Node::Text { text: text.into(), style: TextStyle::Reading, align: Align::Leading, markdown, selectable: true }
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
                reading("First **para**\nsame para", true),
                Node::code("fn main() {}\n\nlet x = 1;").selectable(),
                reading("After.", true),
                Node::code("ls").selectable(),
            ]
        );
    }

    #[test]
    fn quoted_message_shows_the_quote_above_the_text() {
        assert_eq!(question("plain"), reading("plain", false));
        assert_eq!(
            question("> fn main() {}\n>     x\n\nwhy?"),
            Node::Column {
                children: vec![
                    Node::quote(Node::styled("fn main() {}\n    x", TextStyle::Secondary)),
                    reading("why?", false),
                ],
                gap: 6,
            }
        );
    }

    #[test]
    fn user_message_is_a_trailing_bubble() {
        assert_eq!(expand(Speaker::User, "hi"), Node::bubble(reading("hi", false), Align::Trailing));
    }

    #[test]
    fn tool_shows_name_detail_and_first_result_line() {
        let input = serde_json::json!({"command": "cargo   test\n--all", "description": "x"});
        assert_eq!(tool_detail("Bash", &input), "cargo test --all");
        assert_eq!(result_summary("\nok: 3 passed\nmore\n"), "ok: 3 passed (+1 lines)");
        assert_eq!(pretty_tool_name("WebSearch"), "Web Search");
        assert_eq!(pretty_tool_name("mcp__gmail__search_threads"), "search_threads");
        let Node::Column { children, .. } =
            expand_tool("WebSearch", "rust *fonts*", Some("Did 1 search"), false, false)
        else {
            panic!()
        };
        assert!(matches!(&children[0], Node::Text { text, .. } if text == "● **Web Search** rust fonts"));
        assert!(matches!(&children[1], Node::Text { text, .. } if text.ends_with("Did 1 search")));
        assert_eq!(expand_tool("Read", "~/x.rs", None, false, true), Node::spinner(Some("Read ~/x.rs")));
    }

    #[test]
    fn summary_skips_quotes_and_markup() {
        assert_eq!(summary("> quoted\n\n```\ncode\n```"), "code");
        assert_eq!(summary("\n> q\n**Bold**  `x`\nmore"), "Bold x");
    }
}
