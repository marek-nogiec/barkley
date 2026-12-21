//! Claude Code sessions that belong to a project: the Claude desktop app's
//! Code sessions (read from its records) and new ones started here from a
//! project's header row.
//!
//! Opening one only reads its transcript. A `claude --resume` process starts
//! when you send the first message, in the session's folder with its model,
//! effort and permission mode, and appends to the same transcript the app
//! shows. Nothing is sent while the app itself is working on that session.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use barkley_plugin::claude_code::{Transcript, session_file};
use barkley_plugin::{Node, Speaker, Status, TextStyle, View, chat};
use claude_codes::{ClaudeOutput, SyncClient};

use crate::{Launch, input, lock, spawn_claude};

/// A transcript that changed this recently, with no turn of ours running,
/// means the Claude app is working on that session.
pub const APP_WORKING: Duration = Duration::from_secs(8);
/// How often an open session is read again while something is happening,
/// and when nothing is (to notice the app starting a turn).
const REFRESH_BUSY_MS: u64 = 500;
const REFRESH_IDLE_MS: u64 = 2000;
/// The end of a transcript that's read for a chat, and for a row's summary.
const CHAT_BYTES: u64 = 2 * 1024 * 1024;

/// One Code session of the Claude desktop app, from its record.
#[derive(Debug, Clone, PartialEq)]
pub struct Desk {
    /// The app's id (`local_…`).
    pub id: String,
    /// Claude Code's session id: its transcript's name.
    pub cli_id: String,
    /// Where it runs (a worktree, maybe), and the project folder it's in.
    pub cwd: String,
    pub origin: String,
    pub title: String,
    /// Last activity and when you last looked at it in the app, in ms.
    pub activity: u64,
    pub focused: u64,
    pub error: bool,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission: Option<String>,
}

/// The fields of an app record Barkley reads; serde skips the rest (some
/// records are large), which keeps the first load of hundreds quick.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    session_id: Option<String>,
    cli_session_id: Option<String>,
    cwd: Option<String>,
    origin_cwd: Option<String>,
    title: Option<String>,
    last_activity_at: Option<u64>,
    last_focused_at: Option<u64>,
    #[serde(default)]
    is_archived: bool,
    error: Option<serde::de::IgnoredAny>,
    model: Option<String>,
    effort: Option<String>,
    permission_mode: Option<String>,
}

impl Desk {
    /// A record, unless it's archived or has no Claude Code session.
    pub fn parse(text: &str) -> Option<Self> {
        let r: Record = serde_json::from_str(text).ok()?;
        if r.is_archived {
            return None;
        }
        let some = |s: Option<String>| s.filter(|s| !s.is_empty());
        let cwd = some(r.cwd)?;
        Some(Self {
            id: some(r.session_id)?,
            cli_id: some(r.cli_session_id)?,
            origin: some(r.origin_cwd).unwrap_or_else(|| cwd.clone()),
            cwd,
            title: some(r.title).unwrap_or_else(|| "Untitled".into()),
            activity: r.last_activity_at.unwrap_or(0),
            focused: r.last_focused_at.unwrap_or(0),
            error: r.error.is_some(),
            model: some(r.model),
            effort: some(r.effort),
            permission: some(r.permission_mode),
        })
    }

    pub fn project(&self) -> String {
        project_name(&self.origin)
    }

    /// Its transcript: where it ran, else in its project's folder.
    pub fn transcript(&self) -> PathBuf {
        let here = session_file(&self.cwd, &self.cli_id);
        if here.is_file() {
            return here;
        }
        let origin = session_file(&self.origin, &self.cli_id);
        if origin.is_file() { origin } else { here }
    }

    pub fn launch(&self) -> Launch {
        Launch::Session {
            cwd: self.cwd.clone(),
            resume: Some(self.cli_id.clone()),
            model: self.model.clone(),
            effort: self.effort.clone(),
            permission: self.permission.clone(),
        }
    }
}

/// A project's name: its folder's, or "Scratch" for the app's scratch folders.
pub fn project_name(dir: &str) -> String {
    if dir.contains("/scratch-workspaces/") {
        return "Scratch".into();
    }
    Path::new(dir).file_name().and_then(|n| n.to_str()).unwrap_or(dir).to_string()
}

/// The app's session records, parsed once per change of each file.
#[derive(Default)]
pub struct Records {
    files: HashMap<PathBuf, (SystemTime, Option<Desk>)>,
}

impl Records {
    /// Every session the app lists, most recently active first.
    pub fn load(&mut self) -> Vec<Desk> {
        let mut found = HashSet::new();
        for path in record_files(&desktop_dir()) {
            let Ok(modified) = std::fs::metadata(&path).and_then(|m| m.modified()) else { continue };
            found.insert(path.clone());
            if self.files.get(&path).is_some_and(|(at, _)| *at == modified) {
                continue;
            }
            let desk =
                if archived(&path) { None } else { std::fs::read_to_string(&path).ok().and_then(|t| Desk::parse(&t)) };
            self.files.insert(path, (modified, desk));
        }
        self.files.retain(|p, _| found.contains(p));
        let mut desks: Vec<Desk> = self.files.values().filter_map(|(_, d)| d.clone()).collect();
        desks.sort_by_key(|d| std::cmp::Reverse(d.activity));
        desks
    }
}

/// An archived record, told from its start: records run to hundreds of KB,
/// most are archived, and the app writes `isArchived` in the first few KB.
fn archived(path: &Path) -> bool {
    use std::io::Read;
    let mut head = vec![0; 8 * 1024];
    let n = std::fs::File::open(path).and_then(|mut f| f.read(&mut head)).unwrap_or(0);
    let head = String::from_utf8_lossy(&head[..n]);
    head.contains("\"isArchived\":true") || head.contains("\"isArchived\": true")
}

/// `$BARKLEY_CLAUDE_DESKTOP_DIR`, else the app's `claude-code-sessions` folder.
fn desktop_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("BARKLEY_CLAUDE_DESKTOP_DIR").filter(|d| !d.is_empty()) {
        return PathBuf::from(dir);
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    home.join("Library/Application Support/Claude/claude-code-sessions")
}

/// `<account>/<org>/local_*.json` under `dir`.
fn record_files(dir: &Path) -> Vec<PathBuf> {
    let subdirs = |d: &Path| -> Vec<PathBuf> {
        std::fs::read_dir(d).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect()
    };
    subdirs(dir)
        .iter()
        .flat_map(|a| subdirs(a))
        .flat_map(|b| std::fs::read_dir(b).into_iter().flatten().flatten().map(|e| e.path()))
        .filter(|p| {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            name.starts_with("local_") && name.ends_with(".json")
        })
        .collect()
}

/// When a file last changed, in ms since 1970 (0 if it doesn't exist).
pub fn modified_ms(path: &Path) -> u64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis() as u64)
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// A session Barkley is sending to: one `claude` process, started with the
/// first message, working through what you send in order.
pub struct Live {
    pub cwd: String,
    pub project: String,
    /// Known from the start when resuming; a new chat learns it from Claude.
    cli_id: Mutex<Option<String>>,
    state: Mutex<LiveState>,
    wake: Sender<()>,
    pub created: u64,
}

#[derive(Default)]
struct LiveState {
    queued: VecDeque<String>,
    running: bool,
    /// What you sent, for a new chat whose transcript doesn't exist yet.
    sent: Vec<String>,
    /// The process is gone (or never started).
    error: Option<String>,
    /// The last turn's problem, e.g. a refused tool; the session goes on.
    note: Option<String>,
    ended: Option<Instant>,
    unread: bool,
}

impl Live {
    pub fn start(launch: Launch, project: String) -> Arc<Self> {
        let (cwd, cli_id) = match &launch {
            Launch::Session { cwd, resume, .. } => (cwd.clone(), resume.clone()),
            Launch::Quick => (String::new(), None),
        };
        let (wake, rx) = mpsc::channel::<()>();
        let live = Arc::new(Self {
            cwd,
            project,
            cli_id: Mutex::new(cli_id),
            state: Mutex::new(LiveState::default()),
            wake,
            created: now_ms(),
        });
        let worker = Arc::clone(&live);
        std::thread::spawn(move || {
            let (mut client, stderr) = match spawn_claude(&launch) {
                Ok(c) => c,
                Err(e) => return worker.fail(e),
            };
            for () in rx {
                while let Some(text) = worker.next() {
                    if let Err(e) = worker.turn(&mut client, &text) {
                        let detail = lock(&stderr).clone();
                        return worker.fail(if detail.is_empty() { e } else { format!("{e}: {detail}") });
                    }
                }
            }
        });
        live
    }

    pub fn send(&self, text: String) {
        let mut s = lock(&self.state);
        if s.error.is_some() {
            return;
        }
        s.queued.push_back(text);
        drop(s);
        let _ = self.wake.send(());
    }

    fn next(&self) -> Option<String> {
        let mut s = lock(&self.state);
        let text = s.queued.pop_front()?;
        s.sent.push(text.clone());
        s.running = true;
        s.note = None;
        Some(text)
    }

    /// Take the newest message that hasn't gone yet back.
    pub fn recall(&self) -> Option<String> {
        lock(&self.state).queued.pop_back()
    }

    /// One message, answered. The transcript file is what shows it, so this
    /// only follows the turn to its end (and learns a new chat's id).
    fn turn(&self, client: &mut SyncClient, text: &str) -> Result<(), String> {
        let stream = client.query_stream(input(text)).map_err(|e| e.to_string())?;
        let mut done = false;
        for out in stream {
            match out.map_err(|e| e.to_string())? {
                ClaudeOutput::StreamEvent(ev) => {
                    let mut id = lock(&self.cli_id);
                    if id.is_none() && !ev.session_id.is_empty() {
                        *id = Some(ev.session_id.clone());
                    }
                }
                ClaudeOutput::Error(e) => lock(&self.state).note = Some(e.error.message.clone()),
                ClaudeOutput::Result(r) => {
                    if r.is_error {
                        let why = r.result.clone().or_else(|| r.errors.first().cloned());
                        lock(&self.state).note = Some(why.unwrap_or_else(|| "Claude Code reported an error".into()));
                    }
                    done = true;
                    break;
                }
                _ => {}
            }
        }
        let mut s = lock(&self.state);
        s.running = false;
        s.ended = Some(Instant::now());
        s.unread = true;
        drop(s);
        if done { Ok(()) } else { Err("claude exited".into()) }
    }

    fn fail(&self, error: String) {
        let mut s = lock(&self.state);
        s.running = false;
        s.queued.clear();
        s.error = Some(error);
    }

    pub fn busy(&self) -> bool {
        let s = lock(&self.state);
        s.error.is_none() && (s.running || !s.queued.is_empty())
    }

    /// A turn of ours ended so recently that the transcript's change is ours.
    fn just_ended(&self) -> bool {
        lock(&self.state).ended.is_some_and(|e| e.elapsed() < APP_WORKING)
    }

    pub fn failed(&self) -> bool {
        lock(&self.state).error.is_some()
    }

    pub fn transcript(&self) -> Option<PathBuf> {
        lock(&self.cli_id).as_deref().map(|id| session_file(&self.cwd, id))
    }

    /// What you sent first: a new chat's title until Claude names it.
    pub fn first_message(&self) -> Option<String> {
        lock(&self.state).sent.first().cloned()
    }

    pub fn take_unread(&self) -> bool {
        std::mem::take(&mut lock(&self.state).unread)
    }

    pub fn unread(&self) -> bool {
        lock(&self.state).unread
    }
}

/// The Claude app is working on the session in `path`: it changed just now,
/// and not because of a turn of ours.
pub fn app_working(path: &Path, live: Option<&Live>) -> bool {
    if live.is_some_and(|l| l.busy() || l.just_ended()) {
        return false;
    }
    now_ms().saturating_sub(modified_ms(path)) < APP_WORKING.as_millis() as u64
}

/// A session as a chat: its transcript (read-only until you send something),
/// then what's waiting, then what's happening.
pub fn view(path: Option<&Path>, live: Option<&Live>, project: &str, refused: Option<&str>) -> View {
    let transcript = path.map(|p| Transcript::read(p, CHAT_BYTES)).unwrap_or_default();
    let running = live.is_some_and(Live::busy);
    let app = path.is_some_and(|p| app_working(p, live));
    let (mut nodes, spinning) = transcript.nodes_while(running || app);
    if let Some(l) = live {
        l.take_unread(); // you're looking at it
    }
    let s = live.map(|l| lock(&l.state));
    // A new chat before Claude has written its transcript.
    if transcript.entries.is_empty()
        && let Some(s) = &s
    {
        nodes.extend(s.sent.iter().map(|t| Node::message(Speaker::User, t)));
    }
    if nodes.is_empty() {
        nodes.push(Node::styled(format!("New chat in {project}."), TextStyle::Secondary));
    }
    let error = s.as_ref().and_then(|s| s.error.clone().or_else(|| s.note.clone()));
    if let Some(e) = error.as_deref().or(refused) {
        nodes.push(Node::styled(e, TextStyle::Error));
    } else if (running || app) && !spinning {
        nodes.push(Node::spinner(Some(if app { "Working in the Claude app…" } else { "Thinking…" })));
    }
    let queued: Vec<String> = s.as_ref().map(|s| s.queued.iter().cloned().collect()).unwrap_or_default();
    drop(s);
    nodes.extend(queued.iter().map(|t| chat::queued(t)));
    let placeholder = match () {
        _ if !queued.is_empty() => "Reply… (↑ edits the queued message)",
        _ if live.is_none() => "Reply… (continues this session)",
        _ => "Reply…",
    };
    View::default()
        .above(Node::column(nodes))
        .placeholder(placeholder)
        .busy(running || app)
        .recall(!queued.is_empty())
        .refresh_ms(if running || app { REFRESH_BUSY_MS } else { REFRESH_IDLE_MS })
}

/// A session row's dot: working (here or in the app), failed, a reply you
/// haven't seen, or idle.
pub fn status(path: Option<&Path>, live: Option<&Live>, unseen: bool, error: bool) -> Status {
    match () {
        _ if live.is_some_and(Live::busy) || path.is_some_and(|p| app_working(p, live)) => Status::Running,
        _ if error || live.is_some_and(Live::failed) => Status::Error,
        _ if unseen || live.is_some_and(Live::unread) => Status::Done,
        _ => Status::Idle,
    }
}

/// The last reply of a transcript, short, for a row's subtitle.
pub fn summary(path: &Path) -> String {
    Transcript::read(path, 128 * 1024).last_reply()
}

/// When you last looked at desktop sessions here, by their id: their
/// activity then. Newer activity makes them unread again.
pub type Seen = HashMap<String, u64>;

/// Active since you last looked, in the app or here. Only the app's own
/// activity time counts: its transcript is written just after it.
pub fn unseen(desk: &Desk, seen: &Seen) -> bool {
    desk.activity > desk.focused.max(seen.get(&desk.id).copied().unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_skip_archived_and_sessionless_ones() {
        let rec = |extra: &str| {
            let text = format!(
                r#"{{"sessionId":"local_1","cliSessionId":"abc","cwd":"/w/app/.claude/worktrees/x",
                "originCwd":"/w/app","title":"Fix it","lastActivityAt":5,"lastFocusedAt":3,
                "model":"claude-opus-5-5","permissionMode":"auto"{extra}}}"#
            );
            Desk::parse(&text)
        };
        let d = rec("").unwrap();
        assert_eq!((d.project().as_str(), d.title.as_str(), d.cli_id.as_str()), ("app", "Fix it", "abc"));
        assert!(unseen(&d, &Seen::new()));
        assert!(!unseen(&d, &[("local_1".to_string(), 5)].into()));
        assert!(rec(r#","isArchived":true"#).is_none());
        let none = r#"{"sessionId":"local_2","cwd":"/w"}"#;
        assert!(Desk::parse(none).is_none());
        assert_eq!(project_name("/Users/me/Library/Application Support/Claude/scratch-workspaces/s1"), "Scratch");
    }

    #[test]
    fn records_load_from_the_app_folder() {
        let root = std::env::temp_dir().join(format!("barkley-desk-{}", std::process::id()));
        let dir = root.join("acct/org");
        std::fs::create_dir_all(&dir).unwrap();
        for (id, at) in [("a", 1), ("b", 9)] {
            let rec =
                format!(r#"{{"sessionId":"local_{id}","cliSessionId":"{id}","cwd":"/w/p","lastActivityAt":{at}}}"#);
            std::fs::write(dir.join(format!("local_{id}.json")), rec).unwrap();
        }
        std::fs::write(dir.join("other.json"), "{}").unwrap();
        let mut records = Records::default();
        let found: Vec<String> =
            record_files(&root).iter().filter_map(|p| p.file_name()?.to_str().map(str::to_string)).collect();
        assert_eq!(found.len(), 2);
        // SAFETY: tests in this crate don't read this variable concurrently.
        unsafe { std::env::set_var("BARKLEY_CLAUDE_DESKTOP_DIR", &root) };
        let desks = records.load();
        assert_eq!(desks.iter().map(|d| d.id.as_str()).collect::<Vec<_>>(), ["local_b", "local_a"]);
        std::fs::remove_dir_all(root).unwrap();
    }
}
