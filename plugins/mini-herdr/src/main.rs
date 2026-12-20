//! mini-herdr: the Claude chats running in herdr, grouped by project like
//! herdr's sidebar. Enter opens one: its transcript as a chat, and what you
//! type goes to it with `herdr agent prompt`.
//!
//! Transcripts come from Claude Code's session files
//! (`~/.claude/projects/<dir>/<session>.jsonl`), found through the session
//! herdr reports for the pane, or Claude's `~/.claude/sessions/<pid>.json`.
//! When neither exists (older Claude Code), the chat shows the terminal.

use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use barkley_plugin::{Event, Item, Node, Speaker, TextStyle, View, chat};
use serde_json::Value;

const ICON: &str = "bubble.left.and.text.bubble.right";
/// How often an open chat asks again: fast while Claude works, slowly otherwise.
const REFRESH_WORKING_MS: u64 = 500;
const REFRESH_IDLE_MS: u64 = 2000;
/// Messages shown in a chat, newest last.
const MAX_MESSAGES: usize = 40;
/// How long a sent message shows before the transcript has it.
const SENT_GRACE: Duration = Duration::from_secs(20);

/// A message sent from Barkley that the transcript doesn't show yet.
struct Sent {
    pane: String,
    text: String,
    at: Instant,
}

fn main() {
    let mut sent: Option<Sent> = None;
    // Per pane: sent while Claude was busy, waiting their turn. ↑ takes the newest back.
    let mut queues: HashMap<String, VecDeque<String>> = HashMap::new();
    barkley_plugin::run_view(|req| {
        let snapshot = match herdr(&["api", "snapshot"]) {
            Ok(v) => v,
            Err(e) => {
                return View::list(vec![Item::new("Can't reach herdr").subtitle(e).symbol("exclamationmark.triangle")]);
            }
        };
        let chats = chats(&snapshot["result"]["snapshot"]);
        let Some(pane) = req.scope.as_deref() else {
            return View::list(list(&chats, &req.query)).placeholder("Filter chats…");
        };
        let Some(chat) = chats.into_iter().find(|c| c.pane == pane) else {
            return View::default()
                .above(Node::styled("This chat has ended. Type h to see the others.", TextStyle::Error))
                .placeholder("Reply…");
        };
        let text = req.query.trim();
        let queue = queues.entry(pane.to_string()).or_default();
        let mut error = None;
        let mut recalled = None;
        let menu = chat.menu();
        let busy = chat.status == "working"
            || sent.as_ref().is_some_and(|s| s.pane == pane && s.at.elapsed() < BUSY_AFTER_SEND);
        if req.event == Event::Recall {
            recalled = queue.pop_back();
        } else if req.event == Event::Submit && !text.is_empty() {
            // While Claude shows a menu, what you send picks an answer.
            error = match &menu {
                Some(menu) => menu.answer(pane, text).err(),
                None if busy || !queue.is_empty() => {
                    queue.push_back(text.to_string());
                    None
                }
                None => send(pane, text, &mut sent).err(),
            };
        } else if !busy
            && menu.is_none()
            && chat.status != "blocked"
            && let Some(next) = queue.pop_front()
        {
            // Claude is free again: the oldest queued message goes now.
            error = send(pane, &next, &mut sent).err();
        }
        let view = chat.view(&mut sent, menu, queue, error);
        match recalled {
            Some(text) => view.input(text),
            None => view,
        }
    });
}

/// How long after sending Claude counts as busy, before herdr has seen it start.
const BUSY_AFTER_SEND: Duration = Duration::from_secs(3);

fn send(pane: &str, text: &str, sent: &mut Option<Sent>) -> Result<(), String> {
    herdr(&["agent", "prompt", pane, text])?;
    *sent = Some(Sent { pane: pane.into(), text: text.into(), at: Instant::now() });
    Ok(())
}

/// One Claude running in a herdr pane.
#[derive(Debug, Clone, PartialEq)]
struct Chat {
    pane: String,
    /// The project it's grouped under: the repo, or the workspace's name.
    project: String,
    status: String,
    /// What herdr shows for the pane, e.g. Claude's terminal title.
    herdr_title: Option<String>,
    session: Option<Session>,
}

#[derive(Debug, Clone, PartialEq)]
struct Session {
    path: PathBuf,
    /// Claude's own name for the session, when it has one.
    name: Option<String>,
}

/// The Claude panes of a herdr snapshot, in workspace order.
fn chats(snap: &Value) -> Vec<Chat> {
    let empty = Vec::new();
    let workspaces = snap["workspaces"].as_array().unwrap_or(&empty);
    let project = |ws: &str| {
        workspaces.iter().find(|w| w["workspace_id"] == ws).map(|w| {
            let repo = w["worktree"]["repo_name"].as_str().filter(|s| !s.is_empty());
            repo.or(w["label"].as_str()).unwrap_or(ws).to_string()
        })
    };
    let order = |ws: &str| workspaces.iter().position(|w| w["workspace_id"] == ws).unwrap_or(usize::MAX);
    let mut out: Vec<(usize, Chat)> = snap["agents"]
        .as_array()
        .unwrap_or(&empty)
        .iter()
        .filter(|a| a["agent"] == "claude")
        .filter_map(|a| {
            let pane = a["pane_id"].as_str()?.to_string();
            let ws = a["workspace_id"].as_str().unwrap_or_default();
            let title = ["title", "terminal_title_stripped"]
                .iter()
                .find_map(|k| a[*k].as_str().map(clean_title).filter(|t| !t.is_empty()));
            let chat = Chat {
                project: project(ws).unwrap_or_else(|| ws.to_string()),
                status: a["agent_status"].as_str().unwrap_or("unknown").to_string(),
                herdr_title: title,
                session: session(&pane, &a["agent_session"]),
                pane,
            };
            Some((order(ws), chat))
        })
        .collect();
    out.sort_by_key(|(o, _)| *o);
    out.into_iter().map(|(_, c)| c).collect()
}

/// `h` alone: every chat. `h <text>`: those whose title, project or last
/// reply contains it (case-insensitive).
fn list(chats: &[Chat], query: &str) -> Vec<Item> {
    if chats.is_empty() {
        return vec![Item::new("No Claude chats in herdr").subtitle("Start Claude in a herdr pane").symbol(ICON)];
    }
    let needle = query.trim().to_lowercase();
    chats
        .iter()
        .map(|c| (c, Transcript::read(c.session.as_ref(), 256 * 1024)))
        .filter(|(c, t)| {
            needle.is_empty()
                || [c.title(t), c.project.clone(), t.last_reply()].iter().any(|s| s.to_lowercase().contains(&needle))
        })
        .map(|(c, t)| {
            // Without a reply yet, the pane tells same-titled chats apart.
            let reply = t.last_reply();
            let subtitle =
                if reply.is_empty() { format!("{} · pane {}", capitalized(&c.status), c.pane) } else { reply };
            let item =
                Item::new(c.title(&t)).subtitle(subtitle).symbol(ICON).verb("Open").group(&c.project).enter(&c.pane);
            match status_tag(&c.status) {
                Some(tag) => item.tag(tag),
                None => item,
            }
        })
        .collect()
}

fn capitalized(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

fn status_tag(status: &str) -> Option<&'static str> {
    match status {
        "working" => Some("Working…"),
        "blocked" => Some("Needs you"),
        "done" => Some("Done"),
        _ => None,
    }
}

impl Chat {
    fn title(&self, t: &Transcript) -> String {
        let name = self.session.as_ref().and_then(|s| s.name.clone());
        name.or_else(|| t.title.clone())
            .or_else(|| self.herdr_title.clone())
            .or_else(|| t.messages.iter().find(|m| m.0 == Speaker::User).map(|m| chat::summary(&m.1)))
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| format!("Claude in {}", self.project))
    }

    /// The chat above the input, a spinner while Claude works, and a note
    /// when it waits for an answer only herdr can give.
    fn view(
        &self,
        sent: &mut Option<Sent>,
        menu: Option<Menu>,
        queue: &VecDeque<String>,
        error: Option<String>,
    ) -> View {
        let transcript = Transcript::read(self.session.as_ref(), 2 * 1024 * 1024);
        let mut nodes: Vec<Node> = Vec::new();
        if self.session.is_some() {
            nodes.extend(transcript.messages.iter().map(|(from, text)| Node::message(*from, text)));
        } else {
            nodes.push(Node::styled(
                "This Claude doesn't say where its transcript is, so here's its terminal. \
                 Updating Claude Code, or `herdr integration install claude`, fixes that.",
                TextStyle::Secondary,
            ));
            if let Ok(screen) = read_screen(&self.pane, "recent-unwrapped", 60) {
                nodes.push(Node::code(screen).selectable());
            }
        }
        // Show what was just sent until the transcript has it.
        let shown = |s: &Sent| {
            s.pane != self.pane
                || s.at.elapsed() > SENT_GRACE
                || transcript.messages.iter().rev().any(|(f, t)| *f == Speaker::User && t.trim() == s.text.trim())
        };
        if sent.as_ref().is_some_and(shown) {
            *sent = None;
        }
        let pending = sent.as_ref().filter(|s| s.pane == self.pane);
        if let Some(s) = pending {
            nodes.push(Node::message(Speaker::User, &s.text));
        }
        let working = (self.status == "working" || pending.is_some()) && menu.is_none();
        if let Some(m) = &menu {
            if !m.prompt.is_empty() {
                nodes.push(Node::code(&m.prompt).selectable());
            }
            nodes.push(Node::styled(
                format!("Claude is asking. Pick an answer below, or type its number (1–{}).", m.options.len()),
                TextStyle::Secondary,
            ));
        } else if self.status == "blocked" {
            // Blocked on something that isn't a menu we can read: show the screen.
            nodes.push(Node::styled("Claude is asking you something. Answer it in herdr:", TextStyle::Secondary));
            if let Ok(screen) = read_screen(&self.pane, "visible", 30) {
                nodes.push(Node::code(screen.trim_end()).selectable());
            }
        } else if working {
            nodes.push(Node::spinner(Some("Working…")));
        }
        nodes.extend(queue.iter().map(|t| chat::queued(t)));
        if let Some(e) = error {
            nodes.push(Node::styled(e, TextStyle::Error));
        }
        let fast = working || menu.is_some() || !queue.is_empty();
        let view = View::default()
            .above(Node::column(nodes))
            .busy(working)
            .recall(!queue.is_empty())
            .refresh_ms(if fast { REFRESH_WORKING_MS } else { REFRESH_IDLE_MS });
        match menu {
            Some(m) => View { below: View::list(m.rows(&self.pane)).below, ..view }.placeholder("Answer number…"),
            None if !queue.is_empty() => view.placeholder("Reply… (↑ edits the queued message)"),
            None => view.placeholder("Reply…"),
        }
    }

    /// The menu Claude shows in this pane right now, if any.
    fn menu(&self) -> Option<Menu> {
        if self.status == "working" {
            return None;
        }
        read_screen(&self.pane, "visible", 60).ok().and_then(|s| Menu::parse(&s))
    }
}

/// A numbered choice Claude shows in its terminal: a permission request,
/// "trust this folder?", a setting.
#[derive(Debug, PartialEq)]
struct Menu {
    /// The lines above the options: the question, and what it's about.
    prompt: String,
    options: Vec<String>,
    /// Which option the ❯ cursor is on.
    cursor: usize,
}

/// Lines of question kept above the options.
const MENU_PROMPT_LINES: usize = 14;

impl Menu {
    /// The last numbered list on `screen` with a ❯ cursor on one option and a
    /// key hint ("esc to …", "enter to …") below it. An answer listing steps
    /// has no cursor, and the input line has no hint, so neither counts.
    fn parse(screen: &str) -> Option<Self> {
        Self::parse_numbered(screen).or_else(|| Self::parse_plain(screen))
    }

    /// A menu without numbers ("❯ No, exit" / "  Yes, I trust this folder"):
    /// the lines lined up with the ❯ line, just above a key hint.
    fn parse_plain(screen: &str) -> Option<Self> {
        let lines: Vec<&str> = screen.lines().collect();
        let hint = lines.iter().rposition(|l| is_hint(l))?;
        let cursor_line = (hint.saturating_sub(12)..hint).rev().find(|&i| lines[i].trim_start().starts_with('❯'))?;
        let indent = |l: &str| l.chars().take_while(|c| c.is_whitespace()).count();
        // Where the label starts on the ❯ line: past the marker and its spaces.
        let marker = lines[cursor_line];
        let after = marker.trim_start().trim_start_matches('❯');
        let col = indent(marker) + 1 + indent(after);
        let is_option = |l: &str| !l.trim().is_empty() && !is_hint(l) && indent(l) == col;
        let mut first = cursor_line;
        while first > 0 && is_option(lines[first - 1]) {
            first -= 1;
        }
        let mut last = cursor_line;
        while last + 1 < hint && is_option(lines[last + 1]) {
            last += 1;
        }
        if last == first {
            return None;
        }
        let options: Vec<String> = (first..=last)
            .map(|i| if i == cursor_line { after.trim() } else { lines[i].trim() })
            .map(|l| l.trim_end_matches('✔').trim().to_string())
            .collect();
        let above: Vec<&str> =
            lines[..first].iter().rev().map(|l| l.trim()).take_while(|l| !is_rule(l)).take(MENU_PROMPT_LINES).collect();
        let prompt = above.into_iter().rev().collect::<Vec<_>>().join("\n").trim().to_string();
        Some(Menu { prompt, options, cursor: cursor_line - first })
    }

    fn parse_numbered(screen: &str) -> Option<Self> {
        let lines: Vec<&str> = screen.lines().map(|l| l.trim().trim_matches('│').trim()).collect();
        let mut found = None;
        let mut i = 0;
        while i < lines.len() {
            let Some((1, _, _)) = option_line(lines[i]) else {
                i += 1;
                continue;
            };
            let start = i;
            let (mut options, mut cursor) = (Vec::new(), None);
            while i < lines.len() {
                match option_line(lines[i]) {
                    Some((n, selected, label)) if n == options.len() + 1 => {
                        if selected {
                            cursor = Some(options.len());
                        }
                        options.push(label.to_string());
                    }
                    // A long label wraps onto the next line.
                    None if !options.is_empty() && !lines[i].is_empty() && !is_hint(lines[i]) => {
                        let last = options.last_mut().expect("checked non-empty");
                        last.push(' ');
                        last.push_str(lines[i]);
                    }
                    _ => break,
                }
                i += 1;
            }
            let hinted = lines[i..].iter().take(4).any(|l| is_hint(l));
            if let (Some(cursor), true, true) = (cursor, options.len() >= 2, hinted) {
                let above: Vec<&str> = lines[..start].iter().rev().take_while(|l| !is_rule(l)).copied().collect();
                let above: Vec<&str> = above.into_iter().take(MENU_PROMPT_LINES).rev().collect();
                let prompt = above.join("\n").trim().to_string();
                found = Some(Menu { prompt, options, cursor });
            }
        }
        found
    }

    /// One row per option; picking it sends its number back as a submit.
    fn rows(&self, pane: &str) -> Vec<Item> {
        self.options
            .iter()
            .enumerate()
            .map(|(i, label)| {
                let n = i + 1;
                let item =
                    Item::new(label).symbol(format!("{n}.circle")).verb("Answer").enter_and_submit(pane, n.to_string());
                if i == self.cursor { item.tag("Current") } else { item }
            })
            .collect()
    }

    /// Pick option `text` (its number): arrow keys from the cursor, then Enter,
    /// so it doesn't matter how the menu treats typed digits.
    fn answer(&self, pane: &str, text: &str) -> Result<(), String> {
        let n = self.options.len();
        let pick = text.trim().parse::<usize>().ok().filter(|k| (1..=n).contains(k));
        let Some(pick) = pick else {
            return Err(format!("Claude is waiting for an answer: type 1–{n}, or pick one below."));
        };
        let mut args = vec!["pane", "send-keys", pane];
        let target = pick - 1;
        let (key, steps) =
            if target >= self.cursor { ("down", target - self.cursor) } else { ("up", self.cursor - target) };
        args.extend(std::iter::repeat_n(key, steps));
        args.push("enter");
        herdr(&args).map(|_| ())
    }
}

/// `❯ 2. Yes, and don't ask again` → (2, true, "Yes, and don't ask again").
fn option_line(line: &str) -> Option<(usize, bool, &str)> {
    let (selected, rest) = match line.strip_prefix('❯') {
        Some(rest) => (true, rest.trim_start()),
        None => (false, line),
    };
    let (num, label) = rest.split_once(". ")?;
    let n = num.parse().ok().filter(|_| num.len() <= 2)?;
    let label = label.trim().trim_end_matches('✔').trim();
    (!label.is_empty()).then_some((n, selected, label))
}

fn is_hint(line: &str) -> bool {
    let l = line.to_lowercase();
    l.contains("esc to") || l.contains("enter to")
}

/// A horizontal rule Claude draws above a dialog.
fn is_rule(line: &str) -> bool {
    line.chars().count() > 3 && line.chars().all(|c| matches!(c, '─' | '╌' | '━' | '-' | '…'))
}

/// What a session file says: its messages (oldest first) and title.
#[derive(Debug, Default)]
struct Transcript {
    messages: Vec<(Speaker, String)>,
    title: Option<String>,
}

impl Transcript {
    /// The last `bytes` of the session file, parsed. Missing file: empty.
    fn read(session: Option<&Session>, bytes: u64) -> Self {
        session.and_then(|s| tail(&s.path, bytes).ok()).map(|t| Self::parse(&t)).unwrap_or_default()
    }

    fn parse(jsonl: &str) -> Self {
        let mut t = Transcript::default();
        for line in jsonl.lines() {
            let Ok(e) = serde_json::from_str::<Value>(line) else { continue };
            if e["isSidechain"] == true || e["isMeta"] == true || e["isCompactSummary"] == true {
                continue;
            }
            match e["type"].as_str() {
                Some("ai-title") => t.title = e["aiTitle"].as_str().map(str::to_string),
                Some("user") => {
                    let text = text_of(&e["message"]["content"]);
                    // Tool results, slash commands and reminders aren't things you said.
                    if !text.trim().is_empty() && !text.trim_start().starts_with('<') {
                        t.messages.push((Speaker::User, text));
                    }
                }
                Some("assistant") => {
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
        t
    }

    fn last_reply(&self) -> String {
        self.messages.iter().rev().find(|m| m.0 == Speaker::Assistant).map(|m| chat::summary(&m.1)).unwrap_or_default()
    }
}

/// The text of a message's content: a string, or its `text` blocks joined.
fn text_of(content: &Value) -> String {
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

/// Claude Code's terminal title without its spinner glyph, e.g. "✳ Fix tests" → "Fix tests".
fn clean_title(t: &str) -> String {
    t.trim_start_matches(|c: char| !c.is_alphanumeric()).trim().to_string()
}

/// The session file of the Claude in `pane`: the one herdr reports, else the
/// one Claude Code records for its process.
fn session(pane: &str, reported: &Value) -> Option<Session> {
    let projects = home().join(".claude/projects");
    match (reported["kind"].as_str(), reported["value"].as_str()) {
        (Some("path"), Some(p)) => return Some(Session { path: PathBuf::from(p), name: None }),
        (Some("id"), Some(id)) => {
            if let Some(path) = find_session_file(&projects, id) {
                return Some(Session { path, name: None });
            }
        }
        _ => {}
    }
    let info = herdr(&["pane", "process-info", "--pane", pane]).ok()?;
    let procs = info["result"]["process_info"]["foreground_processes"].as_array()?.clone();
    procs.iter().filter_map(|p| p["pid"].as_u64()).find_map(|pid| {
        let file = std::fs::read_to_string(home().join(format!(".claude/sessions/{pid}.json"))).ok()?;
        let meta: Value = serde_json::from_str(&file).ok()?;
        let id = meta["sessionId"].as_str()?;
        let cwd = meta["cwd"].as_str().unwrap_or_default();
        let guess = projects.join(project_dir_name(cwd)).join(format!("{id}.jsonl"));
        let path = if guess.is_file() { guess } else { find_session_file(&projects, id)? };
        Some(Session { path, name: meta["name"].as_str().map(str::to_string) })
    })
}

/// Claude Code's folder name for a working directory: every other character as `-`.
fn project_dir_name(cwd: &str) -> String {
    cwd.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

fn find_session_file(projects: &Path, id: &str) -> Option<PathBuf> {
    std::fs::read_dir(projects).ok()?.flatten().map(|d| d.path().join(format!("{id}.jsonl"))).find(|p| p.is_file())
}

/// The last `bytes` of a file, from the first whole line.
fn tail(path: &Path, bytes: u64) -> std::io::Result<String> {
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    let start = len.saturating_sub(bytes);
    f.seek(SeekFrom::Start(start))?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf)?;
    let text = String::from_utf8_lossy(&buf).into_owned();
    Ok(if start > 0 { text.split_once('\n').map(|(_, rest)| rest.to_string()).unwrap_or_default() } else { text })
}

fn read_screen(pane: &str, source: &str, lines: u32) -> Result<String, String> {
    let lines = lines.to_string();
    // Plain text, not JSON.
    match herdr(&["agent", "read", pane, "--source", source, "--lines", &lines])? {
        Value::String(text) => Ok(text.trim_end().to_string()),
        other => Ok(other.to_string()),
    }
}

/// Run `herdr <args>` and parse its JSON. Errors carry herdr's message.
fn herdr(args: &[&str]) -> Result<Value, String> {
    let bin = herdr_bin().ok_or("herdr not found. Install it, or set BARKLEY_HERDR_BIN.")?;
    let out = Command::new(&bin).args(args).output().map_err(|e| format!("can't run herdr: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let msg = serde_json::from_str::<Value>(&err)
            .ok()
            .and_then(|v| v["error"]["message"].as_str().map(str::to_string))
            .unwrap_or_else(|| err.lines().last().unwrap_or("herdr failed").to_string());
        return Err(msg);
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    Ok(serde_json::from_str(&stdout).unwrap_or(Value::String(stdout.into_owned())))
}

fn herdr_bin() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("BARKLEY_HERDR_BIN").filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(p));
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .chain([
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/usr/local/bin"),
            home().join(".local/bin"),
            home().join(".cargo/bin"),
        ])
        .map(|dir| dir.join("herdr"))
        .find(|p| p.is_file())
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn snapshot() -> Value {
        json!({
            "workspaces": [
                {"workspace_id": "w1", "label": "home"},
                {"workspace_id": "w2", "label": "feature-x", "worktree": {"repo_name": "barkley"}},
            ],
            "agents": [
                {"pane_id": "w2:p1", "workspace_id": "w2", "agent": "claude", "agent_status": "working", "title": "✳ Fix tests"},
                {"pane_id": "w1:p1", "workspace_id": "w1", "agent": "claude", "agent_status": "idle"},
                {"pane_id": "w1:p2", "workspace_id": "w1", "agent": "codex", "agent_status": "idle"},
            ],
        })
    }

    fn chat(pane: &str, project: &str, status: &str, title: Option<&str>) -> Chat {
        Chat {
            pane: pane.into(),
            project: project.into(),
            status: status.into(),
            herdr_title: title.map(str::to_string),
            session: None,
        }
    }

    #[test]
    fn claude_panes_grouped_by_repo_or_workspace_in_workspace_order() {
        let mut got = chats(&snapshot());
        for c in &mut got {
            c.session = None; // no real processes behind the fake panes
        }
        assert_eq!(got, [chat("w1:p1", "home", "idle", None), chat("w2:p1", "barkley", "working", Some("Fix tests"))]);
    }

    #[test]
    fn rows_carry_group_status_and_enter_the_pane() {
        let rows = list(&[chat("w2:p1", "barkley", "blocked", Some("Fix tests"))], "");
        assert_eq!(rows[0].title, "Fix tests");
        assert_eq!(rows[0].group.as_deref(), Some("barkley"));
        assert_eq!(rows[0].tag.as_deref(), Some("Needs you"));
        assert!(matches!(&rows[0].action, Some(barkley_plugin::Action::Enter { scope, .. }) if scope == "w2:p1"));
    }

    #[test]
    fn query_filters_by_title_or_project() {
        let chats = [chat("a", "barkley", "idle", Some("Fix tests")), chat("b", "home", "idle", Some("Notes"))];
        assert_eq!(list(&chats, "BARK").len(), 1);
        assert_eq!(list(&chats, "notes")[0].title, "Notes");
    }

    #[test]
    fn transcript_keeps_what_was_said() {
        let jsonl = [
            json!({"type": "user", "message": {"content": "fix it"}}),
            json!({"type": "user", "isMeta": true, "message": {"content": "meta"}}),
            json!({"type": "user", "message": {"content": "<command-name>/clear</command-name>"}}),
            json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "Looking."}]}}),
            json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "name": "Bash"}]}}),
            json!({"type": "user", "message": {"content": [{"type": "tool_result", "content": "ok"}]}}),
            json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "Fixed."}]}}),
            json!({"type": "ai-title", "aiTitle": "Fix the build"}),
        ]
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
        let t = Transcript::parse(&jsonl);
        assert_eq!(
            t.messages,
            [(Speaker::User, "fix it".to_string()), (Speaker::Assistant, "Looking.\n\nFixed.".to_string())]
        );
        assert_eq!(t.title.as_deref(), Some("Fix the build"));
        assert_eq!(t.last_reply(), "Looking.");
    }

    const PERMISSION: &str = "\
 ⏺ Bash(rm -rf build)
╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌
 Bash command
   rm -rf build
   Remove the build folder
 Do you want to proceed?
 ❯ 1. Yes
   2. Yes, and don't ask again for rm commands in
      /Users/me/www/app
   3. No, and tell Claude what to do differently (esc)

 Esc to cancel · Tab to amend
";

    #[test]
    fn permission_menu_is_parsed_with_its_question() {
        let m = Menu::parse(PERMISSION).expect("a menu");
        assert_eq!(
            m.options,
            [
                "Yes",
                "Yes, and don't ask again for rm commands in /Users/me/www/app",
                "No, and tell Claude what to do differently (esc)"
            ]
        );
        assert_eq!(m.cursor, 0);
        assert_eq!(m.prompt, "Bash command\nrm -rf build\nRemove the build folder\nDo you want to proceed?");
    }

    #[test]
    fn cursor_can_sit_on_any_option() {
        let screen =
            " Trust this folder?\n ❯ 1. No, exit\n   2. Yes, I trust this folder ✔\n enter to confirm · esc to cancel";
        let m = Menu::parse(screen).unwrap();
        assert_eq!(m.options, ["No, exit", "Yes, I trust this folder"]);
        assert_eq!(m.cursor, 0);
        let screen = screen.replace("❯ 1.", "  1.").replace("   2. Yes", " ❯ 2. Yes");
        assert_eq!(Menu::parse(&screen).unwrap().cursor, 1);
    }

    #[test]
    fn unnumbered_menu_is_parsed_from_its_alignment() {
        let screen = "❯ claude\n─────────────\n Trust this folder?\n /Users/me\n Files here can run code.\n ❯ No, exit\n   Yes, I trust this folder\n enter to confirm · esc to cancel";
        let m = Menu::parse(screen).expect("a menu");
        assert_eq!(m.options, ["No, exit", "Yes, I trust this folder"]);
        assert_eq!(m.cursor, 0);
        assert_eq!(m.prompt, "Trust this folder?\n/Users/me\nFiles here can run code.");
    }

    #[test]
    fn numbered_answer_or_typed_input_is_not_a_menu() {
        // A reply listing steps: no cursor, no key hint.
        assert_eq!(Menu::parse("⏺ Do this:\n  1. Build\n  2. Test\n\n❯ \n? for shortcuts"), None);
        // Your input line starting with a number: one option, no hint.
        assert_eq!(Menu::parse("❯ 1. fix the thing"), None);
    }

    #[test]
    fn options_become_rows_that_answer_by_number() {
        let m = Menu::parse(PERMISSION).unwrap();
        let rows = m.rows("w1:p1");
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].tag.as_deref(), Some("Current"));
        assert!(matches!(&rows[2].action,
            Some(barkley_plugin::Action::Enter { scope, submit: Some(n) }) if scope == "w1:p1" && n == "3"));
    }

    #[test]
    fn non_numeric_answer_is_refused_without_sending() {
        let m = Menu::parse(PERMISSION).unwrap();
        assert!(m.answer("w9:p9", "yes please").unwrap_err().contains("1–3"));
        assert!(m.answer("w9:p9", "4").is_err());
    }

    #[test]
    fn project_dir_matches_claude_code() {
        assert_eq!(project_dir_name("/Users/me/www/my.app"), "-Users-me-www-my-app");
    }

    #[test]
    fn tail_starts_at_a_whole_line() {
        let path = std::env::temp_dir().join(format!("mini-herdr-tail-{}", std::process::id()));
        std::fs::write(&path, "first line\nsecond\nthird\n").unwrap();
        assert_eq!(tail(&path, 10).unwrap(), "third\n");
        assert_eq!(tail(&path, 1000).unwrap(), "first line\nsecond\nthird\n");
        std::fs::remove_file(&path).unwrap();
    }
}
