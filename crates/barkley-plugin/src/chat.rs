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
        Speaker::User => user_message(text),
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
    let shown = show_file_names(text);
    let text = shown.as_str();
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

/// Marks an attached file's line in a message: "📎 /path/to/file".
pub const FILE_MARK: &str = "📎 ";

/// `text` with `files` attached, one "📎 path" line each.
pub fn with_files(text: &str, files: &[String]) -> String {
    let mut out = text.trim_end().to_string();
    for f in files {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(FILE_MARK);
        out.push_str(f);
    }
    out
}

/// A message's text and its attached files, split apart again.
pub fn split_files(message: &str) -> (String, Vec<String>) {
    let (files, text): (Vec<&str>, Vec<&str>) = message.lines().partition(|l| l.starts_with(FILE_MARK));
    let files = files.iter().map(|l| l[FILE_MARK.len()..].trim().to_string()).collect();
    (text.join("\n").trim_end().to_string(), files)
}

/// A dropped file, read for sending to a model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Attachment {
    /// PNG, JPEG, GIF or WebP, base64-encoded.
    Image { media_type: &'static str, base64: String },
    /// Any UTF-8 file, by name.
    Text { name: String, text: String },
}

/// Files over this size aren't read.
pub const MAX_ATTACHMENT: u64 = 5 * 1024 * 1024;

/// Read the file at `path` as an image (by extension) or text; the error says
/// why it can't be sent.
pub fn attachment(path: &str) -> Result<Attachment, String> {
    let size = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    if size > MAX_ATTACHMENT {
        return Err("it's over 5 MB".into());
    }
    let ext = path.rsplit('.').next().unwrap_or_default().to_lowercase();
    let media_type = match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        _ => None,
    };
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    if let Some(media_type) = media_type {
        return Ok(Attachment::Image { media_type, base64: base64(&bytes) });
    }
    let text = String::from_utf8(bytes).map_err(|_| "it isn't text or a PNG, JPEG, GIF or WebP image".to_string())?;
    Ok(Attachment::Text { name: path.rsplit('/').next().unwrap_or(path).to_string(), text })
}

/// Standard base64 (with padding).
pub fn base64(bytes: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ABC[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Attached files by name only: the path is noise in a bubble.
/// Your message: its text in a bubble, attached images under it as
/// pictures, other files as "📎 name" lines in the bubble. Attachments are
/// `📎 ` lines or file paths in the text (as Claude Code gets dropped files,
/// spaces escaped), when the file exists.
fn user_message(text: &str) -> Node {
    let (text, files) = attachments(text);
    let (images, others): (Vec<String>, Vec<String>) = files.into_iter().partition(|f| is_image(f));
    let mut text = text;
    for f in &others {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(FILE_MARK);
        text.push_str(f.rsplit('/').next().unwrap_or(f));
    }
    let mut children = Vec::new();
    if !text.is_empty() {
        children.push(Node::bubble(question(&text), Align::Trailing));
    }
    children.extend(images.into_iter().map(|p| Node::image(p, Align::Trailing)));
    match children.len() {
        1 => children.remove(0),
        _ => Node::Column { children, gap: 6 },
    }
}

/// A message's text without its attachments, and the attached files' paths.
fn attachments(message: &str) -> (String, Vec<String>) {
    let (text, mut files) = split_files(message);
    let mut kept = String::new();
    let mut rest = text.as_str();
    while let Some(start) = rest.find('/') {
        let at_word = start == 0 || rest[..start].ends_with(char::is_whitespace);
        let (path, len) = escaped_path(&rest[start..]);
        if at_word && std::path::Path::new(&path).is_file() {
            kept.push_str(&rest[..start]);
            files.push(path);
        } else {
            kept.push_str(&rest[..start + 1]);
            rest = &rest[start + 1..];
            continue;
        }
        rest = &rest[start + len..];
    }
    kept.push_str(rest);
    if kept == text {
        return (text, files); // untouched, indentation and all
    }
    let kept = kept.lines().map(str::trim).collect::<Vec<_>>().join("\n");
    (kept.trim().to_string(), files)
}

/// A path at the start of `s` up to the first unescaped space: the path with
/// `\ ` unescaped, and its length in `s`.
fn escaped_path(s: &str) -> (String, usize) {
    let mut path = String::new();
    let mut chars = s.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        match c {
            '\\' if chars.peek().is_some_and(|(_, n)| *n == ' ') => {
                path.push(' ');
                chars.next();
            }
            c if c.is_whitespace() => return (path, i),
            c => path.push(c),
        }
    }
    (path, s.len())
}

fn is_image(path: &str) -> bool {
    let ext = path.rsplit('.').next().unwrap_or("").to_lowercase();
    ["png", "jpg", "jpeg", "gif", "webp", "heic", "tiff", "bmp"].contains(&ext.as_str())
}

fn show_file_names(text: &str) -> String {
    let lines: Vec<String> = text
        .lines()
        .map(|l| match l.strip_prefix(FILE_MARK) {
            Some(path) => format!("{FILE_MARK}{}", path.rsplit('/').next().unwrap_or(path)),
            None => l.to_string(),
        })
        .collect();
    lines.join("\n")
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
    fn user_message_pulls_out_attached_files() {
        let dir = std::env::temp_dir().join("barkley chat test");
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("shot 1.png");
        std::fs::write(&png, b"x").unwrap();
        let png = png.to_string_lossy().to_string();
        let escaped = png.replace(' ', "\\ ");
        let (text, files) = attachments(&format!("look at this\n{escaped} and /no/such/file"));
        assert_eq!(text, "look at this\nand /no/such/file");
        assert_eq!(files, std::slice::from_ref(&png));
        assert_eq!(
            user_message(&escaped),
            Node::image(png.clone(), Align::Trailing),
            "a message that's only a picture shows only the picture"
        );
        assert_eq!(attachments("a/b and 1/2"), ("a/b and 1/2".to_string(), vec![]));
    }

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
    fn base64_matches_the_standard_alphabet() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn files_ride_along_in_the_text() {
        let files = vec!["/tmp/a b.png".to_string(), "/x/notes.md".to_string()];
        let msg = with_files("look at these", &files);
        assert_eq!(msg, "look at these\n📎 /tmp/a b.png\n📎 /x/notes.md");
        assert_eq!(split_files(&msg), ("look at these".to_string(), files));
        assert_eq!(question(&msg), reading("look at these\n📎 a b.png\n📎 notes.md", false));
    }

    #[test]
    fn summary_skips_quotes_and_markup() {
        assert_eq!(summary("> quoted\n\n```\ncode\n```"), "code");
        assert_eq!(summary("\n> q\n**Bold**  `x`\nmore"), "Bold x");
    }
}
