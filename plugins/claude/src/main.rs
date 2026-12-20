//! `cl <question>`: chat with Claude in the Barkley panel.
//!
//! Each conversation is one long-running `claude -p` process (Claude Code CLI,
//! stream-json in and out, driven through the `claude-codes` crate), so it
//! keeps going while the panel is hidden. `c` alone lists the conversations.
//! Everything lives in this persistent plugin process; quitting Barkley ends them.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, MutexGuard};

use barkley_plugin::{Event, Item, Node, Speaker, Status, TextStyle, View, chat};
use claude_codes::io::{
    ContentBlock, ContentDelta, ImageBlock, ImageSource, ImageSourceType, MediaType, StreamEvent, TextBlock,
};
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
        // Dropped files ride in the message as "📎 path" lines (see `input`).
        let message = chat::with_files(req.query.trim(), &req.files);
        let text = message.as_str();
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
                if req.event == Event::Recall
                    && let Some(text) = conv.recall()
                {
                    return conv.view().input(text);
                }
                conv.view()
            }
            None => View::default()
                .above(Node::styled("This conversation has ended. Start a new one with cl.", TextStyle::Error)),
        }
    });
}

/// What Claude gets for a message: its text, with attached images as images
/// and small text files inline (it has no tool to read files itself).
fn input(message: &str) -> ClaudeInput {
    let (text, files) = chat::split_files(message);
    let mut input = ClaudeInput::user_message_without_session(text.clone());
    if files.is_empty() {
        return input;
    }
    let mut blocks = Vec::new();
    let mut notes = Vec::new();
    for path in &files {
        match attachment(path) {
            Ok(block) => blocks.push(block),
            Err(why) => notes.push(format!("(Couldn't attach {path}: {why})")),
        }
    }
    let text = [text, notes.join("\n")].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n\n");
    if !text.is_empty() {
        blocks.push(ContentBlock::Text(TextBlock { text, citations: Vec::new() }));
    }
    if let ClaudeInput::User(m) = &mut input {
        m.message.content = blocks;
    }
    input
}

/// A dropped file as a content block for Claude.
fn attachment(path: &str) -> Result<ContentBlock, String> {
    Ok(match chat::attachment(path)? {
        chat::Attachment::Image { media_type, base64 } => {
            let media_type = match media_type {
                "image/png" => MediaType::Png,
                "image/jpeg" => MediaType::Jpeg,
                "image/gif" => MediaType::Gif,
                _ => MediaType::Webp,
            };
            let source = ImageSource { source_type: ImageSourceType::Base64, media_type, data: base64 };
            ContentBlock::Image(ImageBlock { source })
        }
        chat::Attachment::Text { name, text } => {
            ContentBlock::Text(TextBlock { text: format!("{name}:\n```\n{text}\n```"), citations: Vec::new() })
        }
    })
}

/// `c` alone: the conversations, newest first. `c <text>`: a row that asks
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
/// `claude` process and works through the queued messages.
struct Conv {
    id: String,
    state: Mutex<Transcript>,
    /// Wakes the worker when a message is queued.
    wake: Sender<()>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    User,
    Assistant,
    /// A tool call between the reply's messages; `Message::tool` holds it.
    Tool,
}

#[derive(Debug, Clone, PartialEq)]
struct Message {
    role: Role,
    text: String,
    tool: Option<ToolCall>,
}

#[derive(Debug, Clone, PartialEq)]
struct ToolCall {
    id: String,
    name: String,
    input: serde_json::Value,
    /// Its output and whether it failed; `None` while it runs.
    result: Option<(String, bool)>,
}

impl Message {
    fn said(role: Role, text: impl Into<String>) -> Self {
        Self { role, text: text.into(), tool: None }
    }
}

#[derive(Default)]
struct Transcript {
    messages: Vec<Message>,
    /// A reply is being written.
    running: bool,
    /// Sent while a reply was being written; they go next, oldest first,
    /// and ↑ takes the newest back to edit.
    queued: VecDeque<String>,
    error: Option<String>,
    /// A reply finished that you haven't seen yet (the chat wasn't open).
    unread: bool,
}

impl Conv {
    fn start(id: String) -> Arc<Self> {
        let (wake, rx) = mpsc::channel::<()>();
        let conv = Arc::new(Self { id, state: Mutex::new(Transcript::default()), wake });
        let worker = Arc::clone(&conv);
        std::thread::spawn(move || {
            let (mut client, stderr) = match spawn_claude() {
                Ok(c) => c,
                Err(e) => return worker.fail(e),
            };
            for () in rx {
                while let Some(text) = worker.next() {
                    if let Err(e) = worker.turn(&mut client, text) {
                        let detail = lock(&stderr).clone();
                        return worker.fail(if detail.is_empty() { e } else { format!("{e}: {detail}") });
                    }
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
        s.queued.push_back(text);
        drop(s);
        let _ = self.wake.send(());
    }

    /// The next queued message, now part of the conversation and being answered.
    fn next(&self) -> Option<String> {
        let mut s = lock(&self.state);
        let text = s.queued.pop_front()?;
        s.messages.push(Message::said(Role::User, text.clone()));
        s.running = true;
        Some(text)
    }

    /// Take the newest queued message back, unsent.
    fn recall(&self) -> Option<String> {
        lock(&self.state).queued.pop_back()
    }

    /// One question → one answer, streamed in. A turn that uses tools spans
    /// several API messages: each gets its own reply entry, with the tool
    /// calls (and their results) between them.
    fn turn(&self, client: &mut SyncClient, text: String) -> Result<(), String> {
        let mut current = self.push(Message::said(Role::Assistant, ""));
        let stream = client.query_stream(input(&text)).map_err(|e| e.to_string())?;
        let mut done = false;
        for out in stream {
            match out.map_err(|e| e.to_string())? {
                ClaudeOutput::StreamEvent(ev) => match ev.event {
                    // A new API message after a tool call: a new reply entry.
                    StreamEvent::MessageStart(_) => {
                        let fresh = lock(&self.state)
                            .messages
                            .last()
                            .is_some_and(|m| m.role == Role::Assistant && m.text.is_empty());
                        if !fresh {
                            current = self.push(Message::said(Role::Assistant, ""));
                        }
                    }
                    StreamEvent::ContentBlockDelta(d) => {
                        if let ContentDelta::Text(t) = d.delta {
                            self.edit(current, |m| m.text.push_str(&t.text));
                        }
                    }
                    _ => {}
                },
                // The finished message is authoritative (covers missed deltas),
                // and its tool calls have their whole input.
                ClaudeOutput::Assistant(msg) => {
                    let full: String = msg
                        .message
                        .content
                        .iter()
                        .filter_map(|b| if let ContentBlock::Text(t) = b { Some(t.text.as_str()) } else { None })
                        .collect();
                    if !full.is_empty() {
                        self.edit(current, |m| m.text = full);
                    }
                    for block in &msg.message.content {
                        if let ContentBlock::ToolUse(t) = block {
                            self.add_tool(t);
                        }
                    }
                }
                ClaudeOutput::User(msg) => {
                    for block in &msg.message.content {
                        if let ContentBlock::ToolResult(r) = block {
                            self.finish_tool(r);
                        }
                    }
                }
                ClaudeOutput::Error(e) => self.edit(current, |m| {
                    if m.text.is_empty() {
                        m.text = format!("Error: {}", e.error.message);
                    }
                }),
                ClaudeOutput::Result(r) => {
                    if r.is_error {
                        let why = r.result.clone().or_else(|| r.errors.first().cloned());
                        let why = why.unwrap_or_else(|| "Claude Code reported an error".into());
                        self.edit(current, |m| {
                            if m.text.is_empty() {
                                m.text = format!("Error: {why}");
                            }
                        });
                    }
                    done = true;
                }
                _ => {}
            }
        }
        {
            let mut s = lock(&self.state);
            s.running = false;
            s.unread = true;
        }
        if done { Ok(()) } else { Err("claude exited".into()) }
    }

    /// Append a message; returns its index.
    fn push(&self, m: Message) -> usize {
        let mut s = lock(&self.state);
        s.messages.push(m);
        s.messages.len() - 1
    }

    fn edit(&self, index: usize, f: impl FnOnce(&mut Message)) {
        if let Some(m) = lock(&self.state).messages.get_mut(index) {
            f(m);
        }
    }

    /// A tool call, once (the CLI can repeat a message per content block).
    fn add_tool(&self, t: &claude_codes::io::ToolUseBlock) {
        let mut s = lock(&self.state);
        if s.messages.iter().any(|m| m.tool.as_ref().is_some_and(|c| c.id == t.id)) {
            return;
        }
        let call = ToolCall { id: t.id.clone(), name: t.name.clone(), input: t.input.clone(), result: None };
        s.messages.push(Message { role: Role::Tool, text: String::new(), tool: Some(call) });
    }

    fn finish_tool(&self, r: &claude_codes::io::ToolResultBlock) {
        let output = match &r.content {
            Some(claude_codes::io::ToolResultContent::Text(t)) => t.clone(),
            Some(claude_codes::io::ToolResultContent::Structured(blocks)) => {
                blocks.iter().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("\n")
            }
            None => String::new(),
        };
        let failed = r.is_error.unwrap_or(false);
        let mut s = lock(&self.state);
        if let Some(call) = s.messages.iter_mut().rev().filter_map(|m| m.tool.as_mut()).find(|c| c.id == r.tool_use_id)
        {
            call.result = Some((output, failed));
        }
    }

    fn fail(&self, error: String) {
        let mut s = lock(&self.state);
        s.running = false;
        s.queued.clear();
        s.error = Some(error);
    }

    /// The conversation above the input: your messages as bubbles, replies as text.
    fn view(&self) -> View {
        let mut s = lock(&self.state);
        s.unread = false; // you're looking at it
        let mut nodes: Vec<Node> = s
            .messages
            .iter()
            .filter(|m| !m.text.is_empty() || m.tool.is_some())
            .map(|m| match (m.role, &m.tool) {
                (Role::Tool, Some(c)) => {
                    let result = c.result.as_ref().map(|(t, e)| (t.as_str(), *e));
                    chat::tool_use(&c.name, &c.input, result, result.is_none() && s.running)
                }
                (Role::User, _) => Node::message(Speaker::User, &m.text),
                _ => Node::message(Speaker::Assistant, &m.text),
            })
            .collect();
        let busy = (s.running || !s.queued.is_empty()) && s.error.is_none();
        // Not running yet: the first queued message is about to start, so it shows as sent.
        if !s.running {
            nodes.extend(s.queued.iter().map(|t| Node::message(Speaker::User, t)));
        }
        // Waiting on the model, not on a running tool (that one has its own spinner).
        let waiting = s.messages.last().is_none_or(|m| match &m.tool {
            Some(c) => c.result.is_some(),
            None => m.role == Role::User || m.text.is_empty(),
        });
        if let Some(e) = &s.error {
            nodes.push(Node::styled(e, TextStyle::Error));
        } else if busy && waiting {
            nodes.push(Node::spinner(Some("Thinking…")));
        }
        if s.running {
            nodes.extend(s.queued.iter().map(|t| chat::queued(t)));
        }
        let placeholder = if s.queued.is_empty() { "Reply…" } else { "Reply… (↑ edits the queued message)" };
        let view = View::default().above(Node::column(nodes)).placeholder(placeholder).busy(busy);
        let view = view.recall(!s.queued.is_empty());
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
            (None, Some(m)) => chat::summary(&m.text),
            (None, None) => String::new(),
        };
        Item::new(one_line(title))
            .subtitle(one_line(&subtitle))
            .symbol(ICON)
            .verb("Open")
            .status(status(&s))
            .enter(&self.id)
    }
}

/// The row's dot: writing, failed, a reply you haven't read, or idle.
fn status(s: &Transcript) -> Status {
    match () {
        _ if s.running || !s.queued.is_empty() => Status::Running,
        _ if s.error.is_some() => Status::Error,
        _ if s.unread => Status::Done,
        _ => Status::Idle,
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
        let (wake, _rx) = mpsc::channel();
        let transcript = Transcript {
            messages: messages.iter().map(|(role, t)| Message::said(*role, *t)).collect(),
            running: pending > 0,
            queued: VecDeque::new(),
            error: None,
            unread: false,
        };
        Arc::new(Conv { id: id.into(), state: Mutex::new(transcript), wake })
    }

    #[test]
    fn attached_text_file_goes_inline() {
        let dir = std::env::temp_dir().join(format!("barkley-cl-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("notes.md");
        std::fs::write(&path, "hello").unwrap();
        let msg = chat::with_files("read this", &[path.to_string_lossy().into_owned()]);
        let json = serde_json::to_string(&input(&msg)).unwrap();
        assert!(json.contains("notes.md:\\n```\\nhello"), "{json}");
        assert!(json.contains("read this"), "{json}");
    }

    #[test]
    fn tool_calls_show_between_replies_with_their_result() {
        let c = conv("c1", &[(Role::User, "news?"), (Role::Assistant, "Let me look.")], 1);
        let call = ToolCall {
            id: "t1".into(),
            name: "WebSearch".into(),
            input: serde_json::json!({"query": "news today"}),
            result: None,
        };
        c.push(Message { role: Role::Tool, text: String::new(), tool: Some(call) });
        let json = serde_json::to_string(&c.view()).unwrap();
        assert!(json.contains(r#""detail":"news today","running":true"#), "{json}");
        if let Some(call) = lock(&c.state).messages[2].tool.as_mut() {
            call.result = Some(("Did 1 search".into(), false));
        }
        let json = serde_json::to_string(&c.view()).unwrap();
        assert!(json.contains("Did 1 search") && json.contains("Thinking"), "{json}");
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
        let rows: Vec<_> = items.iter().map(|i| (i.title.as_str(), i.subtitle.as_str(), i.status)).collect();
        assert_eq!(rows, [("second q", "", Some(Status::Running)), ("first q", "answer one", Some(Status::Idle))]);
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
            Some(Node::column(vec![Node::message(Speaker::User, "hi"), Node::spinner(Some("Thinking…"))]))
        );
    }

    #[test]
    fn message_sent_while_writing_queues_and_up_takes_it_back() {
        let c = conv("x", &[(Role::User, "q"), (Role::Assistant, "")], 1);
        c.send("first".into());
        c.send("second".into());
        let v = c.view();
        assert!(v.recall);
        let json = serde_json::to_string(&v).unwrap();
        assert!(json.contains("Queued"), "{json}");
        assert_eq!(c.recall().as_deref(), Some("second"));
        assert_eq!(c.recall().as_deref(), Some("first"));
        assert_eq!(c.recall(), None);
        assert!(!c.view().recall);
    }

    #[test]
    fn queued_message_joins_the_conversation_when_its_turn_comes() {
        let c = conv("x", &[], 0);
        c.send("hi".into());
        assert_eq!(c.next().as_deref(), Some("hi"));
        let s = lock(&c.state);
        assert!(s.running && s.queued.is_empty());
        assert_eq!(s.messages.last().map(|m| m.text.as_str()), Some("hi"));
    }

    #[test]
    fn finished_reply_stops_refreshing() {
        let c = conv("x", &[(Role::User, "q"), (Role::Assistant, "**a**\n")], 0);
        let v = c.view();
        assert!(!v.busy);
        assert_eq!(v.refresh_ms, None);
        assert_eq!(
            v.above,
            Some(Node::column(vec![Node::message(Speaker::User, "q"), Node::message(Speaker::Assistant, "**a**\n")]))
        );
    }
}
