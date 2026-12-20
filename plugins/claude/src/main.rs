//! `cl <question>`: chat with Claude in the Barkley panel.
//!
//! Each conversation is one long-running `claude -p` process (Claude Code CLI,
//! stream-json in and out, driven through the `claude-codes` crate), so it
//! keeps going while the panel is hidden. `cl` alone lists the conversations.
//! Everything lives in this persistent plugin process; quitting Barkley ends them.

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, MutexGuard};

use barkley_plugin::{Align, Event, Item, Node, TextStyle, View};
use claude_codes::io::{ContentBlock, ContentDelta, StreamEvent};
use claude_codes::{ClaudeInput, ClaudeOutput, SyncClient};

const SYSTEM_PROMPT: &str = "You are Claude, answering in Barkley, a small macOS launcher panel. \
Be concise: short paragraphs and simple dash lists. Inline **bold**, *italic* and `code` render, \
and so do fenced code blocks (```); headings and tables don't, so avoid them.";

const ICON: &str = "bubble.left.and.text.bubble.right";
/// The scope of a conversation that doesn't exist yet; the first submit creates it.
const NEW: &str = "new";
/// How often the panel asks again while a reply is being written.
const REFRESH_MS: u64 = 120;

fn main() {
    let convs: Mutex<Vec<Arc<Conv>>> = Mutex::new(Vec::new());
    let next_id = std::cell::Cell::new(1u64);
    barkley_plugin::run_view(|req| {
        let mut convs = lock(&convs);
        let Some(scope) = req.scope.as_deref() else {
            return View::list(list(&convs, &req.query)).placeholder("Ask Claude…");
        };
        let text = req.query.trim();
        let submit = req.event == Event::Submit && !text.is_empty();
        if scope == NEW {
            if !submit {
                return View::default().placeholder("Ask Claude…");
            }
            let id = format!("c{}-{}", std::process::id(), next_id.replace(next_id.get() + 1));
            let conv = Conv::start(id.clone());
            conv.send(text.to_string());
            convs.push(Arc::clone(&conv));
            return conv.view().scope(id);
        }
        match convs.iter().find(|c| c.id == scope) {
            Some(conv) => {
                if submit {
                    conv.send(text.to_string());
                }
                conv.view()
            }
            None => View::default()
                .above(Node::styled("This conversation has ended. Start a new one with cl.", TextStyle::Error)),
        }
    });
}

/// `cl` alone: the conversations, newest first. `cl <text>`: a row that asks
/// it, then the conversations containing it (case-insensitive).
fn list(convs: &[Arc<Conv>], query: &str) -> Vec<Item> {
    let query = query.trim();
    if query.is_empty() && convs.is_empty() {
        return vec![Item::new("Ask Claude").subtitle("Type your question").symbol("sparkle")];
    }
    let ask = (!query.is_empty())
        .then(|| Item::new(query).subtitle("Ask Claude").symbol("sparkle").verb("Ask").enter_and_submit(NEW, query));
    let needle = query.to_lowercase();
    let matching = convs.iter().rev().filter(|c| needle.is_empty() || c.contains(&needle)).map(|c| c.row());
    ask.into_iter().chain(matching).collect()
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// One conversation: its transcript, plus a worker thread that owns the
/// `claude` process and works through `queue`.
struct Conv {
    id: String,
    state: Mutex<Transcript>,
    queue: Sender<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    User,
    Assistant,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Message {
    role: Role,
    text: String,
}

#[derive(Default)]
struct Transcript {
    messages: Vec<Message>,
    /// Messages sent but not answered yet.
    pending: usize,
    /// What the reply is waiting on, e.g. a web search.
    activity: Option<String>,
    error: Option<String>,
}

impl Conv {
    fn start(id: String) -> Arc<Self> {
        let (queue, rx) = mpsc::channel::<String>();
        let conv = Arc::new(Self { id, state: Mutex::new(Transcript::default()), queue });
        let worker = Arc::clone(&conv);
        std::thread::spawn(move || {
            let (mut client, stderr) = match spawn_claude() {
                Ok(c) => c,
                Err(e) => return worker.fail(e),
            };
            for text in rx {
                if let Err(e) = worker.turn(&mut client, text) {
                    let detail = lock(&stderr).clone();
                    return worker.fail(if detail.is_empty() { e } else { format!("{e}: {detail}") });
                }
            }
        });
        conv
    }

    fn send(&self, text: String) {
        let mut s = lock(&self.state);
        if s.error.is_some() {
            return; // the worker is gone
        }
        s.messages.push(Message { role: Role::User, text: text.clone() });
        s.pending += 1;
        drop(s);
        let _ = self.queue.send(text);
    }

    /// One question → one answer, streamed into the last message. A turn that
    /// uses tools spans several API messages; their texts join as paragraphs.
    fn turn(&self, client: &mut SyncClient, text: String) -> Result<(), String> {
        lock(&self.state).messages.push(Message { role: Role::Assistant, text: String::new() });
        let stream = client.query_stream(ClaudeInput::user_message_without_session(text)).map_err(|e| e.to_string())?;
        let mut done = false;
        // Where the current API message's text starts in the answer.
        let mut start = 0;
        for out in stream {
            match out.map_err(|e| e.to_string())? {
                ClaudeOutput::StreamEvent(ev) => match ev.event {
                    StreamEvent::MessageStart(_) => self.with_answer(|a| start = a.len()),
                    StreamEvent::ContentBlockStart(b) => {
                        if let ContentBlock::ToolUse(t) = b.content_block {
                            self.set_activity(Some(activity(&t.name, &t.input)));
                        }
                    }
                    StreamEvent::ContentBlockDelta(d) => {
                        if let ContentDelta::Text(t) = d.delta {
                            self.set_activity(None);
                            self.with_answer(|a| {
                                if a.len() == start && start > 0 {
                                    a.push_str("\n\n");
                                }
                                a.push_str(&t.text);
                            });
                        }
                    }
                    _ => {}
                },
                // The finished message is authoritative (covers missed deltas).
                ClaudeOutput::Assistant(msg) => {
                    let full: String = msg
                        .message
                        .content
                        .iter()
                        .filter_map(|b| if let ContentBlock::Text(t) = b { Some(t.text.as_str()) } else { None })
                        .collect();
                    if !full.is_empty() {
                        self.with_answer(|a| {
                            a.truncate(start);
                            if start > 0 {
                                a.push_str("\n\n");
                            }
                            a.push_str(&full);
                        });
                    }
                    // The tool's input is complete here, so the label can name it.
                    if let Some(t) = msg.message.content.iter().rev().find_map(|b| match b {
                        ContentBlock::ToolUse(t) => Some(t),
                        _ => None,
                    }) {
                        self.set_activity(Some(activity(&t.name, &t.input)));
                    }
                }
                ClaudeOutput::Error(e) => self.with_answer(|a| {
                    if a.is_empty() {
                        *a = format!("Error: {}", e.error.message);
                    }
                }),
                ClaudeOutput::Result(r) => {
                    if r.is_error {
                        let why = r.result.clone().or_else(|| r.errors.first().cloned());
                        let why = why.unwrap_or_else(|| "Claude Code reported an error".into());
                        self.with_answer(|a| {
                            if a.is_empty() {
                                *a = format!("Error: {why}");
                            }
                        });
                    }
                    done = true;
                }
                _ => {}
            }
        }
        let mut s = lock(&self.state);
        s.pending = s.pending.saturating_sub(1);
        s.activity = None;
        if done { Ok(()) } else { Err("claude exited".into()) }
    }

    fn set_activity(&self, activity: Option<String>) {
        lock(&self.state).activity = activity;
    }

    fn with_answer(&self, f: impl FnOnce(&mut String)) {
        if let Some(m) = lock(&self.state).messages.last_mut().filter(|m| m.role == Role::Assistant) {
            f(&mut m.text);
        }
    }

    fn fail(&self, error: String) {
        let mut s = lock(&self.state);
        s.pending = 0;
        s.error = Some(error);
    }

    /// The conversation above the input: your messages as bubbles, replies as text.
    fn view(&self) -> View {
        let s = lock(&self.state);
        let mut nodes: Vec<Node> = s
            .messages
            .iter()
            .filter(|m| !m.text.is_empty())
            .map(|m| match m.role {
                Role::User => Node::bubble(question(&m.text), Align::Trailing),
                Role::Assistant => Node::Column { children: blocks(&m.text), gap: 8 },
            })
            .collect();
        let busy = s.pending > 0 && s.error.is_none();
        let waiting = s.messages.last().is_none_or(|m| m.role == Role::User || m.text.is_empty());
        if let Some(e) = &s.error {
            nodes.push(Node::styled(e, TextStyle::Error));
        } else if busy && let Some(a) = &s.activity {
            nodes.push(Node::spinner(Some(a.as_str())));
        } else if busy && waiting {
            nodes.push(Node::spinner(Some("Thinking…")));
        }
        let view = View::default().above(Node::column(nodes)).placeholder("Reply…").busy(busy);
        if busy { view.refresh_ms(REFRESH_MS) } else { view }
    }

    /// Whether any message contains `needle` (already lowercased).
    fn contains(&self, needle: &str) -> bool {
        lock(&self.state).messages.iter().any(|m| m.text.to_lowercase().contains(needle))
    }

    fn row(&self) -> Item {
        let s = lock(&self.state);
        let title = s.messages.first().map_or("New conversation", |m| m.text.as_str());
        // A quoting reply is titled by what was asked, not by the quote.
        let asked: Vec<&str> = title.lines().skip_while(|l| l.starts_with('>')).collect();
        let asked = asked.join("\n");
        let title = if asked.trim().is_empty() { title } else { asked.as_str() };
        let last_answer = s.messages.iter().rev().find(|m| m.role == Role::Assistant && !m.text.is_empty());
        let subtitle = match (&s.error, last_answer) {
            (Some(e), _) => e.clone(),
            (None, Some(m)) => {
                m.text.lines().find(|l| !l.trim().is_empty() && !l.starts_with("```")).unwrap_or("").to_string()
            }
            (None, None) => String::new(),
        };
        let item = Item::new(one_line(title)).subtitle(one_line(&subtitle)).symbol(ICON).verb("Open");
        let item = if s.pending > 0 { item.tag("Writing…") } else { item };
        item.enter(&self.id)
    }
}

/// Your message; leading `> ` lines (a reply quoting a block) show as a quote above it.
fn question(text: &str) -> Node {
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

/// An answer as selectable blocks: paragraphs (split on blank lines) and
/// fenced code. A fence still open (the reply is streaming) shows as code.
fn blocks(text: &str) -> Vec<Node> {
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

/// The spinner label while a tool runs, e.g. "Searching the web: rust 2026".
fn activity(tool: &str, input: &serde_json::Value) -> String {
    let arg = |k: &str| input.get(k).and_then(|v| v.as_str()).filter(|v| !v.is_empty());
    match tool {
        "WebSearch" => arg("query").map_or("Searching the web…".into(), |q| format!("Searching the web: {q}")),
        "WebFetch" => arg("url").map_or("Reading a page…".into(), |u| {
            let host = u.split("://").nth(1).unwrap_or(u).split('/').next().unwrap_or(u);
            format!("Reading {host}")
        }),
        other => format!("Using {other}…"),
    }
}

/// Text squeezed onto one row: whitespace collapsed, inline markup removed.
fn one_line(s: &str) -> String {
    s.replace("**", "").replace(['*', '`'], "").split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Start `claude` for one conversation. Also returns its last stderr line, for errors.
fn spawn_claude() -> Result<(SyncClient, Arc<Mutex<String>>), String> {
    let env = |k: &str, default: &str| std::env::var(k).ok().filter(|v| !v.is_empty()).unwrap_or(default.into());
    let bin = claude_bin().ok_or("Claude Code (claude) not found. Install it, or set BARKLEY_CLAUDE_BIN.")?;
    let tools = env("BARKLEY_CLAUDE_TOOLS", "WebSearch,WebFetch");
    let mut cmd = Command::new(&bin);
    cmd.args(["--print", "--verbose", "--output-format", "stream-json", "--input-format", "stream-json"])
        .arg("--include-partial-messages")
        .args(["--model", &env("BARKLEY_CLAUDE_MODEL", "sonnet")])
        .args(["--effort", &env("BARKLEY_CLAUDE_EFFORT", "medium")])
        // Web search and fetch only (allowed up front: `--print` can't ask), no MCP
        // servers, nothing saved to `claude --resume`. BARKLEY_CLAUDE_TOOLS widens it.
        .args(["--tools", &tools])
        .args(["--allowedTools", &tools])
        .arg("--strict-mcp-config")
        .arg("--no-session-persistence")
        .args(["--system-prompt", SYSTEM_PROMPT]);
    if env("BARKLEY_CLAUDE_FAST", "0") == "1" {
        cmd.args(["--settings", r#"{"fastMode":true}"#]);
    }
    // Outside any project, so no project CLAUDE.md is pulled in.
    if let Some(home) = std::env::var_os("HOME") {
        cmd.current_dir(home);
    }
    // When Barkley itself was started from inside Claude Code.
    for k in ["CLAUDECODE", "CLAUDE_CODE_ENTRYPOINT", "CLAUDE_CODE_SESSION_ID", "CLAUDE_CODE_CHILD_SESSION"] {
        cmd.env_remove(k);
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("can't start {}: {e}", bin.display()))?;

    let last_err = Arc::new(Mutex::new(String::new()));
    if let Some(stderr) = child.stderr.take() {
        let last = Arc::clone(&last_err);
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if !line.trim().is_empty() {
                    *lock(&last) = line.trim().to_string();
                }
            }
        });
    }
    Ok((SyncClient::new(child).map_err(|e| e.to_string())?, last_err))
}

/// `$BARKLEY_CLAUDE_BIN`, then `$PATH`, then the usual install spots: apps
/// started from Finder get a minimal `$PATH`.
fn claude_bin() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("BARKLEY_CLAUDE_BIN").filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(p));
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .chain([
            home.join(".local/bin"),
            home.join(".claude/local"),
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/usr/local/bin"),
        ])
        .map(|dir| dir.join("claude"))
        .find(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conv(id: &str, messages: &[(Role, &str)], pending: usize) -> Arc<Conv> {
        let (queue, _rx) = mpsc::channel();
        let transcript = Transcript {
            messages: messages.iter().map(|(role, t)| Message { role: *role, text: t.to_string() }).collect(),
            pending,
            activity: None,
            error: None,
        };
        Arc::new(Conv { id: id.into(), state: Mutex::new(transcript), queue })
    }

    #[test]
    fn tool_activity_names_what_it_does() {
        let q = serde_json::json!({"query": "rust 2026"});
        assert_eq!(activity("WebSearch", &q), "Searching the web: rust 2026");
        let u = serde_json::json!({"url": "https://docs.rs/serde/latest"});
        assert_eq!(activity("WebFetch", &u), "Reading docs.rs");
        assert_eq!(activity("WebSearch", &serde_json::json!({})), "Searching the web…");
    }

    #[test]
    fn running_tool_shows_in_the_spinner() {
        let c = conv("c1", &[(Role::User, "news?"), (Role::Assistant, "")], 1);
        lock(&c.state).activity = Some("Searching the web: news".into());
        let json = serde_json::to_string(&c.view()).unwrap();
        assert!(json.contains("Searching the web: news"), "{json}");
    }

    #[test]
    fn question_offers_a_new_chat() {
        let items = list(&[], " why is the sky blue ");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "why is the sky blue");
        assert_eq!(
            items[0].action,
            Some(barkley_plugin::Action::Enter { scope: NEW.into(), submit: Some("why is the sky blue".into()) })
        );
    }

    #[test]
    fn bare_keyword_lists_conversations_newest_first() {
        let a = conv("a", &[(Role::User, "first q"), (Role::Assistant, "\n**answer** `one`\nmore")], 0);
        let b = conv("b", &[(Role::User, "second\nq")], 1);
        let items = list(&[a, b], "");
        let rows: Vec<_> = items.iter().map(|i| (i.title.as_str(), i.subtitle.as_str(), i.tag.as_deref())).collect();
        assert_eq!(rows, [("second q", "", Some("Writing…")), ("first q", "answer one", None)]);
        assert_eq!(items[1].action, Some(barkley_plugin::Action::Enter { scope: "a".into(), submit: None }));
    }

    #[test]
    fn query_filters_conversations_case_insensitively() {
        let a = conv("a", &[(Role::User, "Rust lifetimes"), (Role::Assistant, "They track borrows")], 0);
        let b = conv("b", &[(Role::User, "capital of France")], 0);
        let titles = |q| list(&[Arc::clone(&a), Arc::clone(&b)], q).into_iter().map(|i| i.title).collect::<Vec<_>>();
        assert_eq!(titles("BORROW"), ["BORROW", "Rust lifetimes"]);
        assert_eq!(titles("france"), ["france", "capital of France"]);
        assert_eq!(titles("zzz"), ["zzz"]);
        assert_eq!(titles(""), ["capital of France", "Rust lifetimes"]);
    }

    #[test]
    fn answer_splits_into_paragraphs_and_code() {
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
    fn quoted_reply_shows_the_quote_above_the_text() {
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
    fn no_conversations_shows_a_hint() {
        let items = list(&[], "");
        assert_eq!(items[0].title, "Ask Claude");
        assert!(items[0].action.is_none());
    }

    #[test]
    fn sending_shows_the_question_and_a_spinner() {
        let c = conv("x", &[], 0);
        c.send("hi".into());
        let v = c.view();
        assert!(v.busy);
        assert_eq!(v.refresh_ms, Some(REFRESH_MS));
        assert_eq!(
            v.above,
            Some(Node::column(vec![
                Node::bubble(Node::text("hi").selectable(), Align::Trailing),
                Node::spinner(Some("Thinking…"))
            ]))
        );
    }

    #[test]
    fn finished_reply_stops_refreshing() {
        let c = conv("x", &[(Role::User, "q"), (Role::Assistant, "**a**\n")], 0);
        let v = c.view();
        assert!(!v.busy);
        assert_eq!(v.refresh_ms, None);
        assert_eq!(
            v.above,
            Some(Node::column(vec![
                Node::bubble(Node::text("q").selectable(), Align::Trailing),
                Node::Column { children: vec![Node::markdown("**a**").selectable()], gap: 8 }
            ]))
        );
    }
}
