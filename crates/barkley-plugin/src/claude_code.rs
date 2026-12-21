//! Claude Code's session files (`~/.claude/projects/<dir>/<id>.jsonl`): read
//! the end of one into what was said and the tool calls between, ready to
//! show as a chat. Shared by the plugins that show Claude Code sessions.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::Node;
use crate::chat::{self, Speaker};

/// Claude Code's folder name for a working directory: every other character as `-`.
pub fn project_dir_name(cwd: &str) -> String {
    cwd.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

/// Where Claude Code keeps session `id` that ran in `cwd`.
pub fn session_file(cwd: &str, id: &str) -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    home.join(".claude/projects").join(project_dir_name(cwd)).join(format!("{id}.jsonl"))
}

/// Messages kept for titles and summaries.
const MAX_MESSAGES: usize = 40;

/// What a session file says: its messages (oldest first) and title.
#[derive(Debug, Default)]
pub struct Transcript {
    /// What was said, a reply's pieces joined: for titles and summaries.
    pub messages: Vec<(Speaker, String)>,
    /// What the chat shows: messages with the tool calls between them.
    pub entries: Vec<Entry>,
    pub title: Option<String>,
}

#[derive(Debug, PartialEq)]
pub enum Entry {
    Said(Speaker, String),
    Tool {
        id: String,
        name: String,
        input: Value,
        /// Its output and whether it failed; `None` until it finishes.
        result: Option<(String, bool)>,
    },
}

/// Entries shown in a chat, newest last.
const MAX_ENTRIES: usize = 80;

impl Transcript {
    /// The last `bytes` of the session file, parsed. Missing file: empty.
    pub fn read(path: &Path, bytes: u64) -> Self {
        tail(path, bytes).ok().map(|t| Self::parse(&t)).unwrap_or_default()
    }

    /// The chat: messages as bubbles and text, tool calls between them. While
    /// `working`, the newest unfinished call shows a spinner; the second value
    /// says whether one does (then a separate "working" spinner would repeat it).
    pub fn nodes(&self) -> Vec<Node> {
        self.nodes_while(false).0
    }

    pub fn nodes_while(&self, working: bool) -> (Vec<Node>, bool) {
        let last_open = self.entries.iter().rposition(|e| matches!(e, Entry::Tool { result: None, .. }));
        let mut spinning = false;
        let nodes = self
            .entries
            .iter()
            .enumerate()
            .map(|(i, e)| match e {
                Entry::Said(from, text) => Node::message(*from, text),
                Entry::Tool { name, input, result, .. } => {
                    let running = working && result.is_none() && Some(i) == last_open;
                    spinning |= running;
                    chat::tool_use(name, input, result.as_ref().map(|(t, e)| (t.as_str(), *e)), running)
                }
            })
            .collect();
        (nodes, spinning)
    }

    pub fn parse(jsonl: &str) -> Self {
        let mut t = Transcript::default();
        for line in jsonl.lines() {
            let Ok(e) = serde_json::from_str::<Value>(line) else { continue };
            if e["isSidechain"] == true || e["isMeta"] == true || e["isCompactSummary"] == true {
                continue;
            }
            match e["type"].as_str() {
                Some("ai-title") => t.title = e["aiTitle"].as_str().map(str::to_string),
                // A message typed while Claude was working: delivered mid-turn as an attachment.
                Some("attachment") if e["attachment"]["type"] == "queued_command" => {
                    let text = e["attachment"]["prompt"].as_str().unwrap_or_default().to_string();
                    if !text.trim().is_empty() && !text.trim_start().starts_with('<') {
                        t.messages.push((Speaker::User, text.clone()));
                        t.entries.push(Entry::Said(Speaker::User, text));
                    }
                }
                Some("user") => {
                    t.fill_results(&e["message"]["content"]);
                    let text = text_of(&e["message"]["content"]);
                    // Tool results, slash commands and reminders aren't things you said.
                    if !text.trim().is_empty() && !text.trim_start().starts_with('<') {
                        t.messages.push((Speaker::User, text.clone()));
                        t.entries.push(Entry::Said(Speaker::User, text));
                    }
                }
                Some("assistant") => {
                    t.add_reply_blocks(&e["message"]["content"]);
                    let text = text_of(&e["message"]["content"]);
                    if text.trim().is_empty() {
                        continue;
                    }
                    // One reply spans several entries (text, tool calls, more text).
                    match t.messages.last_mut() {
                        Some((Speaker::Assistant, prev)) => {
                            prev.push_str("\n\n");
                            prev.push_str(&text);
                        }
                        _ => t.messages.push((Speaker::Assistant, text)),
                    }
                }
                _ => {}
            }
        }
        let skip = t.messages.len().saturating_sub(MAX_MESSAGES);
        t.messages.drain(..skip);
        let skip = t.entries.len().saturating_sub(MAX_ENTRIES);
        t.entries.drain(..skip);
        t
    }

    /// A reply's text and tool calls, in order; text right after text joins it.
    fn add_reply_blocks(&mut self, content: &Value) {
        for block in content.as_array().into_iter().flatten() {
            match block["type"].as_str() {
                Some("text") => {
                    let text = block["text"].as_str().unwrap_or_default();
                    if text.trim().is_empty() {
                        continue;
                    }
                    match self.entries.last_mut() {
                        Some(Entry::Said(Speaker::Assistant, prev)) => {
                            prev.push_str("\n\n");
                            prev.push_str(text);
                        }
                        _ => self.entries.push(Entry::Said(Speaker::Assistant, text.to_string())),
                    }
                }
                Some("tool_use") => self.entries.push(Entry::Tool {
                    id: block["id"].as_str().unwrap_or_default().to_string(),
                    name: block["name"].as_str().unwrap_or("tool").to_string(),
                    input: block["input"].clone(),
                    result: None,
                }),
                _ => {}
            }
        }
    }

    /// Tool results in a user entry, onto the calls they answer.
    fn fill_results(&mut self, content: &Value) {
        for block in content.as_array().into_iter().flatten().filter(|b| b["type"] == "tool_result") {
            let id = block["tool_use_id"].as_str().unwrap_or_default();
            let output = match &block["content"] {
                Value::String(s) => s.clone(),
                other => text_of(other),
            };
            let failed = block["is_error"] == true;
            if let Some(Entry::Tool { result, .. }) =
                self.entries.iter_mut().rev().find(|e| matches!(e, Entry::Tool { id: i, .. } if i == id))
            {
                *result = Some((output, failed));
            }
        }
    }

    pub fn last_reply(&self) -> String {
        self.messages.iter().rev().find(|m| m.0 == Speaker::Assistant).map(|m| chat::summary(&m.1)).unwrap_or_default()
    }
}

/// The text of a message's content: a string, or its `text` blocks joined.
pub fn text_of(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|b| b["type"] == "text")
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n\n"),
        _ => String::new(),
    }
}

/// The last `bytes` of a file, from the first whole line.
pub fn tail(path: &Path, bytes: u64) -> std::io::Result<String> {
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    let start = len.saturating_sub(bytes);
    f.seek(SeekFrom::Start(start))?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf)?;
    let text = String::from_utf8_lossy(&buf).into_owned();
    Ok(if start > 0 { text.split_once('\n').map(|(_, rest)| rest.to_string()).unwrap_or_default() } else { text })
}

/// Every word of `needle` (lowercase) is in `haystack` (lowercase). Replies
/// aren't searched: a long one contains almost any short word.
pub fn matches_words(needle: &str, haystack: &str) -> bool {
    needle.split_whitespace().all(|w| haystack.contains(w))
}
