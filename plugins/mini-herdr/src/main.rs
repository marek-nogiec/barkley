//! mini-herdr: the Claude chats running in herdr, grouped by project like
//! herdr's sidebar. Enter opens one: its transcript as a chat, and what you
//! type goes to it with `herdr agent prompt`.
//!
//! Transcripts come from Claude Code's session files
//! (`~/.claude/projects/<dir>/<session>.jsonl`), found through the session
//! herdr reports for the pane, or Claude's `~/.claude/sessions/<pid>.json`.
//! When neither exists (older Claude Code), the chat shows the terminal.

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
        let mut error = None;
        if req.event == Event::Submit && !text.is_empty() {
            match herdr(&["agent", "prompt", pane, text]) {
                Ok(_) => sent = Some(Sent { pane: pane.into(), text: text.into(), at: Instant::now() }),
                Err(e) => error = Some(e),
            }
        }
        chat.view(&mut sent, error)
    });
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
    fn view(&self, sent: &mut Option<Sent>, error: Option<String>) -> View {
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
        let working = self.status == "working" || pending.is_some();
        if let Some(e) = error {
            nodes.push(Node::styled(e, TextStyle::Error));
        } else if self.status == "blocked" {
            nodes.push(Node::styled("Claude is asking you something. Answer it in herdr:", TextStyle::Secondary));
            if let Ok(screen) = read_screen(&self.pane, "visible", 30) {
                nodes.push(Node::code(screen.trim_end()).selectable());
            }
        } else if working {
            nodes.push(Node::spinner(Some("Working…")));
        }
        View::default().above(Node::column(nodes)).placeholder("Reply…").busy(working).refresh_ms(if working {
            REFRESH_WORKING_MS
        } else {
            REFRESH_IDLE_MS
        })
    }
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
