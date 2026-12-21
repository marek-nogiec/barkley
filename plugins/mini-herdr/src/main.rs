//! mini-herdr: the Claude Code terminals of the Herdr app, grouped by space
//! (project) in the app's order. Enter opens one: its transcript as a chat,
//! and what you type goes to it with `hc send`. Claude's menus (permission
//! requests, "trust this folder?") show as rows to answer with `hc keys`.
//!
//! Transcripts come from Claude Code's session files
//! (`~/.claude/projects/<dir>/<session>.jsonl`), found through the terminal's
//! process and Claude's `~/.claude/sessions/<pid>.json`. Without one (older
//! Claude Code), the chat shows the terminal instead.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use barkley_plugin::{Event, Item, Node, Speaker, Status, TextStyle, View, chat};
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
    terminal: String,
    text: String,
    at: Instant,
}

/// What the request handler and the queue sender share.
struct Outbox {
    sent: Option<Sent>,
    /// Per terminal: sent while Claude was busy, waiting their turn. ↑ takes the
    /// newest back. Saved to disk, so a Barkley restart doesn't lose them.
    /// Left over from older Barkleys: new messages go to Claude Code's own queue.
    queues: HashMap<String, VecDeque<String>>,
    /// Per terminal: sent while Claude was working, so held in Claude Code's
    /// own queue (shown as queued here until Claude takes them).
    handed: HashMap<String, Vec<(String, Instant)>>,
}

impl Outbox {
    fn recently_sent(&self, terminal: &str) -> bool {
        self.sent.as_ref().is_some_and(|s| s.terminal == terminal && s.at.elapsed() < BUSY_AFTER_SEND)
    }
}

fn main() {
    // Sends run in the background (`hc send` waits while you're mid-draft in
    // that terminal); their errors show on the next view.
    let failures: Failures = Arc::default();
    let outbox = Arc::new(Mutex::new(Outbox { sent: None, queues: load_queues(), handed: HashMap::new() }));
    send_queued_when_free(Arc::clone(&outbox), Arc::clone(&failures));
    // Finished chats you've opened here: no longer "done" (blue) in the list.
    // Herdr only clears that when you focus the terminal in its window.
    let mut seen: HashSet<String> = HashSet::new();
    // Chats just started from a project's header row: terminal → (project,
    // when), until Herdr lists them as Claude.
    let mut starting: HashMap<String, (String, Instant)> = HashMap::new();
    barkley_plugin::run_view(|req| {
        if let Some(project) = req.scope.as_deref().and_then(|s| s.strip_prefix(NEW_IN)) {
            return start_chat(project, &mut starting);
        }
        let mut chats = match load_chats() {
            Ok(c) => c,
            Err(e) => {
                return View::list(vec![Item::new("Can't reach Herdr").subtitle(e).symbol("exclamationmark.triangle")]);
            }
        };
        mark_seen(&mut chats, &mut seen, req.scope.as_deref());
        let Some(terminal) = req.scope.as_deref() else {
            return View::list(list(&chats, &req.query)).placeholder("Filter chats…");
        };
        let Some(chat) = chats.into_iter().find(|c| c.terminal == terminal) else {
            if let Some((project, _)) = starting.get(terminal).filter(|(_, at)| at.elapsed() < START_WAIT) {
                return View::default()
                    .above(Node::spinner(Some(&format!("Starting Claude in {project}…"))))
                    .placeholder("Reply…")
                    .input(req.query.clone())
                    .refresh_ms(500);
            }
            return View::default()
                .above(Node::styled("This chat has ended. Type h to see the others.", TextStyle::Error))
                .placeholder("Reply…");
        };
        let message = with_paths(req.query.trim(), &req.files);
        // A menu row's pick, told apart from a typed number.
        let (text, picked) = match message.strip_prefix(PICK) {
            Some(n) => (n, true),
            None => (message.as_str(), false),
        };
        let menu = chat.menu();
        let screen = read_screen(terminal, 0).ok().unwrap_or_default();
        // A failed send stays shown until the next one.
        let mut error = failures
            .lock()
            .ok()
            .and_then(|mut f| if req.event == Event::Submit { f.remove(terminal) } else { f.get(terminal).cloned() });
        let mut guard = lock(&outbox);
        let Outbox { sent, queues, handed } = &mut *guard;
        // A send that failed isn't pending any more: its bubble goes, the error stays.
        if error.as_deref().is_some_and(|e| e.starts_with("Not sent"))
            && sent.as_ref().is_some_and(|s| s.terminal == terminal)
        {
            *sent = None;
        }
        // Claude Code shows its own queue's hint in the input box; once it's
        // gone, Claude took what we handed it (a moment's grace for the send).
        let claude_queued = has_claude_queue(&screen);
        let handed_here = handed.entry(terminal.to_string()).or_default();
        if !claude_queued {
            handed_here.retain(|(_, at)| at.elapsed() < BUSY_AFTER_SEND);
        }
        let busy = chat.status == "working"
            || sent.as_ref().is_some_and(|s| s.terminal == terminal && s.at.elapsed() < BUSY_AFTER_SEND);
        let before = queues.get(terminal).cloned().unwrap_or_default();
        let queue = queues.entry(terminal.to_string()).or_default();
        let mut recalled = None;
        if req.event == Event::Key && req.key.as_deref() == Some("shift+tab") {
            // Claude Code's own mode switch: default → accept edits → plan → …
            error = cycle_mode(terminal).err();
        } else if req.event == Event::Recall {
            recalled = queue.pop_back();
            if recalled.is_none() && claude_queued {
                // Claude Code's own queue: ↑ there, then take the text over.
                let ours: Vec<String> = handed_here.iter().map(|(t, _)| t.clone()).collect();
                match take_back_queued(terminal, &ours) {
                    Ok(text) => {
                        handed_here.clear();
                        recalled = Some(text);
                    }
                    Err(e) => error = Some(e),
                }
            }
        } else if req.event == Event::Submit && !text.is_empty() {
            // While Claude asks something, the answer comes first: a menu's
            // number picks it; nothing else is sent until it's answered.
            error = match &menu {
                Some(menu) => menu.answer(terminal, text).err(),
                // That menu has gone (answered in Herdr): don't send its number as a prompt.
                None if picked => Some("That question was already answered.".into()),
                None if chat.status == "blocked" => {
                    recalled = Some(text.to_string()); // keep it in the input
                    Some("Claude is asking something first: answer it in Herdr, then send this.".into())
                }
                // Saved from an older Barkley: they go first, in order.
                None if !queue.is_empty() => {
                    queue.push_back(text.to_string());
                    None
                }
                // Claude Code queues it until the turn ends.
                None if busy => {
                    handed_here.push((text.to_string(), Instant::now()));
                    hand_over(terminal, text, &failures);
                    None
                }
                None => {
                    send(terminal, text, sent, &failures);
                    None
                }
            };
        } else if !busy
            && menu.is_none()
            && chat.status != "blocked"
            && let Some(next) = queue.pop_front()
        {
            // Claude is free again: the oldest queued message goes now.
            send(terminal, &next, sent, &failures);
        }
        let shown: VecDeque<String> = handed_here.iter().map(|(t, _)| t.clone()).chain(queue.iter().cloned()).collect();
        let mut view = chat.view(sent, menu, &shown, error).key("shift+tab");
        view.recall |= claude_queued;
        let view = match mode_line(&screen) {
            Some(mode) => view.footer(mode),
            None => view,
        };
        // What Claude proposes typing next, while it waits for you.
        let idle = matches!(chat.status.as_str(), "idle" | "done");
        let view = match suggestion(&screen).filter(|_| idle && queue.is_empty()) {
            Some(text) => view.suggestion(text),
            None => view,
        };
        if *queue != before {
            queues.retain(|_, q| !q.is_empty());
            save_queues(queues);
        }
        match recalled {
            Some(text) => view.input(text),
            None => view,
        }
    });
}

/// How long after sending Claude counts as busy, before Herdr has seen it start.
const BUSY_AFTER_SEND: Duration = Duration::from_secs(3);

/// Sends each terminal's oldest queued message once its Claude is free, even
/// with the panel closed (views are only asked for while it's open).
fn send_queued_when_free(outbox: Arc<Mutex<Outbox>>, failures: Failures) {
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(QUEUE_POLL);
            let waiting: Vec<String> =
                lock(&outbox).queues.iter().filter(|(_, q)| !q.is_empty()).map(|(t, _)| t.clone()).collect();
            for terminal in waiting {
                let Ok(info) = hc(&["get", &terminal]) else { continue };
                let status = info["status"]["state"].as_str().unwrap_or_default();
                if matches!(status, "working" | "blocked") {
                    continue;
                }
                let mut guard = lock(&outbox);
                if guard.recently_sent(&terminal) {
                    continue;
                }
                let Outbox { sent, queues, .. } = &mut *guard;
                if let Some(next) = queues.get_mut(&terminal).and_then(VecDeque::pop_front) {
                    send(&terminal, &next, sent, &failures);
                    queues.retain(|_, q| !q.is_empty());
                    save_queues(queues);
                }
            }
        }
    });
}

const QUEUE_POLL: Duration = Duration::from_secs(2);

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Why a background send failed, by terminal.
type Failures = Arc<Mutex<HashMap<String, String>>>;

/// Send `text` to the terminal in the background; it shows as sent right away.
/// Send `text` while Claude works: Claude Code queues it (no pending bubble).
fn hand_over(terminal: &str, text: &str, failures: &Failures) {
    let (terminal, text, failures) = (terminal.to_string(), text.to_string(), Arc::clone(failures));
    std::thread::spawn(move || {
        if let Err(e) = hc(&["send", &terminal, &text])
            && let Ok(mut f) = failures.lock()
        {
            f.insert(terminal, format!("Not sent: “{text}”: {e}"));
        }
    });
}

/// Starts what a menu row submits, so a pick of a menu that has since closed
/// isn't sent to Claude as the prompt "2".
const PICK: &str = "\u{2063}pick:";

/// Claude Code's input box says it holds queued messages.
fn has_claude_queue(screen: &str) -> bool {
    input_box(screen).is_some_and(|t| t.contains("Press up to edit queued messages"))
}

/// Take Claude Code's queued messages back: ↑ moves them into its input box,
/// then as many backspaces as they have characters empty it again (extra ones
/// do nothing; Esc and ⌃C would interrupt Claude, so neither is used). `ours`:
/// what Barkley queued there, used when it's what the box shows.
fn take_back_queued(terminal: &str, ours: &[String]) -> Result<String, String> {
    hc(&["keys", terminal, "up"])?;
    std::thread::sleep(Duration::from_millis(300));
    let screen = read_screen(terminal, 0)?;
    let shown = input_box(&screen).filter(|t| !t.is_empty()).ok_or("Claude's queue was already sent")?;
    let words = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let joined = ours.join("\n");
    let (text, presses) = if !ours.is_empty() && words(&joined) == words(&shown) {
        let n = joined.chars().count();
        (joined, n)
    } else {
        // Typed in Herdr: soft-wrapped lines may count a newline too many, which is harmless.
        let n = shown.chars().count() + shown.lines().count();
        (shown, n)
    };
    let mut args = vec!["keys", terminal];
    args.extend(std::iter::repeat_n("backspace", presses));
    hc(&args)?;
    Ok(text)
}

fn send(terminal: &str, text: &str, sent: &mut Option<Sent>, failures: &Failures) {
    *sent = Some(Sent { terminal: terminal.into(), text: text.into(), at: Instant::now() });
    let (terminal, text, failures) = (terminal.to_string(), text.to_string(), Arc::clone(failures));
    std::thread::spawn(move || {
        if let Err(e) = hc(&["send", &terminal, &text])
            && let Ok(mut f) = failures.lock()
        {
            f.insert(terminal, format!("Not sent: “{text}”: {e}"));
        }
    });
}

/// One Claude Code running in a Herdr terminal.
#[derive(Debug, Clone, PartialEq)]
struct Chat {
    terminal: String,
    /// The space it's grouped under, e.g. "barkley".
    project: String,
    status: String,
    /// Herdr's title for the pane: the name you gave it, else the terminal title.
    terminal_title: Option<String>,
    /// `terminal_title` is a name you gave the pane in Herdr.
    pane_named: bool,
    session: Option<Session>,
    /// While working: what Claude is doing, as Herdr reports it (the running
    /// tool's description), e.g. "Run the tests".
    step: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
struct Session {
    path: PathBuf,
    /// Claude's own name for the session, when it has one.
    name: Option<String>,
    /// The one-line summary the conv-brief mod keeps for it
    /// (`~/.claude/briefs/<session>.json`); Herdr shows it as the pane's title.
    brief: Option<String>,
}

/// The Claude terminals, in the app's space order.
fn load_chats() -> Result<Vec<Chat>, String> {
    let ls = hc(&["ls"])?;
    let mut chats = chats(&ls, &AppLayout::load(), |t| hc(&["get", t]).ok());
    sort_by_activity(&mut chats, |c| {
        let path = &c.session.as_ref()?.path;
        std::fs::metadata(path).and_then(|m| m.modified()).ok()
    });
    Ok(chats)
}

/// Projects with a working or waiting chat first, then the rest; each set,
/// and the chats in a project, most recently active first.
fn sort_by_activity(chats: &mut [Chat], last_active: impl Fn(&Chat) -> Option<SystemTime>) {
    let when: Vec<SystemTime> = chats.iter().map(|c| last_active(c).unwrap_or(SystemTime::UNIX_EPOCH)).collect();
    let mut projects: HashMap<&str, (bool, SystemTime)> = HashMap::new();
    for (c, t) in chats.iter().zip(&when) {
        let p = projects.entry(&c.project).or_insert((false, SystemTime::UNIX_EPOCH));
        p.0 |= matches!(c.status.as_str(), "working" | "blocked");
        p.1 = p.1.max(*t);
    }
    let key = |i: usize| {
        let (active, latest) = projects[chats[i].project.as_str()];
        (std::cmp::Reverse(active), std::cmp::Reverse(latest), chats[i].project.clone(), std::cmp::Reverse(when[i]))
    };
    let mut order: Vec<usize> = (0..chats.len()).collect();
    order.sort_by_key(|&i| key(i));
    let sorted: Vec<Chat> = order.iter().map(|&i| chats[i].clone()).collect();
    chats.clone_from_slice(&sorted);
}

/// What the Herdr app window shows: its spaces top to bottom, and the names
/// you gave panes, by terminal.
#[derive(Debug, Default)]
struct AppLayout {
    spaces: Vec<String>,
    /// Space name → its id and folder (for `tab.new`).
    space_ids: HashMap<String, (String, Option<String>)>,
    names: HashMap<String, String>,
}

impl AppLayout {
    /// From `herdr-app ls`; empty when the app isn't running.
    fn load() -> Self {
        run_json("herdr-app", &["ls"]).map(|ls| Self::parse(&ls)).unwrap_or_default()
    }

    fn parse(ls: &Value) -> Self {
        let mut layout = AppLayout::default();
        for space in ls["spaces"].as_array().into_iter().flatten() {
            layout.spaces.extend(space["name"].as_str().map(str::to_string));
            if let (Some(name), Some(id)) = (space["name"].as_str(), space["id"].as_str()) {
                let folder = space["folder"].as_str().map(str::to_string);
                layout.space_ids.entry(name.to_string()).or_insert_with(|| (id.to_string(), folder));
            }
            let terminals =
                space["tabs"].as_array().into_iter().flatten().flat_map(|t| t["terminals"].as_array()).flatten();
            for t in terminals {
                if let (Some(id), Some(name)) = (t["terminal"].as_str(), t["name"].as_str().filter(|n| !n.is_empty())) {
                    layout.names.insert(id.to_string(), name.to_string());
                }
            }
        }
        layout
    }
}

/// Claude Code's default terminal title, which says nothing about the chat.
const GENERIC_TITLE: &str = "Claude Code";

/// Claude Code terminals of `hc ls`, grouped by space (the part of `where`
/// before " / "), spaces in `order`. `get` looks up one terminal (`hc get`).
fn chats(ls: &Value, layout: &AppLayout, get: impl Fn(&str) -> Option<Value>) -> Vec<Chat> {
    let empty = Vec::new();
    let mut out: Vec<(usize, usize, Chat)> = ls["terminals"]
        .as_array()
        .unwrap_or(&empty)
        .iter()
        .enumerate()
        .filter(|(_, t)| t["agent"] == "claude-code" && t["state"] == "live")
        .filter_map(|(i, t)| {
            let terminal = t["address"].as_str()?.to_string();
            let space = t["where"].as_str().and_then(|w| w.split(" / ").next()).filter(|s| !s.is_empty());
            let folder = t["cwd"].as_str().and_then(|c| Path::new(c).file_name()).and_then(|n| n.to_str());
            let project = space.or(folder).unwrap_or(&terminal).to_string();
            let details = get(&terminal);
            // The pane's name in Herdr, else its title (what Claude calls the session).
            let pane_title = details.as_ref().and_then(|d| d["title"].as_str()).map(clean_title);
            let named = layout.names.get(&terminal).cloned();
            let pane_named = named.is_some();
            let title = named.or(pane_title).filter(|t| !t.is_empty() && t != GENERIC_TITLE);
            let pid = details.as_ref().and_then(|d| d["foreground"]["pid"].as_u64());
            let rank = layout.spaces.iter().position(|s| *s == project).unwrap_or(usize::MAX);
            let chat = Chat {
                project,
                status: t["status"].as_str().unwrap_or("idle").to_string(),
                terminal_title: title,
                pane_named,
                session: pid.and_then(session),
                step: details
                    .as_ref()
                    .filter(|d| d["status"]["state"] == "working")
                    .and_then(|d| d["status"]["msg"].as_str())
                    .map(str::trim)
                    .filter(|m| !m.is_empty())
                    .map(str::to_string),
                terminal,
            };
            Some((rank, i, chat))
        })
        .collect();
    out.sort_by_key(|(rank, i, _)| (*rank, *i));
    out.into_iter().map(|(_, _, c)| c).collect()
}

/// `h` alone: every chat. `h <text>`: those whose title, project or last
/// reply contains it (case-insensitive).
fn list(chats: &[Chat], query: &str) -> Vec<Item> {
    if chats.is_empty() {
        return vec![Item::new("No Claude chats in Herdr").subtitle("Start Claude in a Herdr terminal").symbol(ICON)];
    }
    let needle = query.to_lowercase();
    let rows: Vec<Item> = chats
        .iter()
        .map(|c| (c, Transcript::read(c.session.as_ref(), 256 * 1024)))
        .filter(|(c, t)| matches_words(&needle, &format!("{} {}", c.title(t), c.project).to_lowercase()))
        .map(|(c, t)| {
            // Without a reply yet, the terminal tells same-titled chats apart.
            let reply = t.last_reply();
            let subtitle = match (&c.step, reply.is_empty()) {
                (Some(step), _) => step.clone(),
                (None, true) => format!("{} · {}", capitalized(&c.status), c.terminal),
                (None, false) => reply,
            };
            Item::new(c.title(&t))
                .subtitle(subtitle)
                .status(status_dot(&c.status))
                .verb("Open")
                .group(&c.project)
                .enter(&c.terminal)
        })
        .collect();
    // Each project's header is a row too: Enter starts a fresh Claude there.
    let mut out = Vec::with_capacity(rows.len() + 4);
    for row in rows {
        if row.group.is_some() && out.iter().all(|r: &Item| r.group != row.group) {
            let project = row.group.clone().unwrap_or_default();
            out.push(Item::new(&project).header_of(&project).verb("New chat").enter(format!("{NEW_IN}{project}")));
        }
        out.push(row);
    }
    out
}

/// A project header row's scope: `new:<space name>`.
const NEW_IN: &str = "new:";
/// How long a just-started chat may take to show up as Claude in Herdr.
const START_WAIT: Duration = Duration::from_secs(60);

/// Start Claude in a new tab of the Herdr space `project` (in the background,
/// so the window keeps showing what it did), then move the chat there.
fn start_chat(project: &str, starting: &mut HashMap<String, (String, Instant)>) -> View {
    let failed = |e: String| {
        View::default()
            .above(Node::styled(format!("Couldn't start Claude in {project}: {e}"), TextStyle::Error))
            .placeholder("Type h to see the chats.")
    };
    let layout = AppLayout::load();
    let Some((space, folder)) = layout.space_ids.get(project) else {
        return failed("Herdr has no space by that name.".into());
    };
    // Without a folder, Herdr would use the focused terminal's, maybe another project's.
    let mut args = vec!["do", "tab.new", "--space", space, "--argv", r#"["claude"]"#, "--focus", "false"];
    if let Some(folder) = folder {
        args.extend(["--folder", folder]);
    }
    match run_json("herdr-app", &args) {
        Ok(made) => match made["terminal"].as_str() {
            Some(terminal) => {
                starting.retain(|_, (_, at)| at.elapsed() < START_WAIT);
                starting.insert(terminal.to_string(), (project.to_string(), Instant::now()));
                View::default()
                    .above(Node::spinner(Some(&format!("Starting Claude in {project}…"))))
                    .placeholder("Reply…")
                    .scope(terminal)
                    .refresh_ms(500)
            }
            None => failed("Herdr didn't say which terminal it made.".into()),
        },
        Err(e) => failed(e),
    }
}

fn capitalized(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

fn queues_file() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("HOME")?).join("Library/Caches/barkley/mini-herdr-queues.json"))
}

fn load_queues() -> HashMap<String, VecDeque<String>> {
    let text = queues_file().and_then(|p| std::fs::read_to_string(p).ok());
    text.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn save_queues(queues: &HashMap<String, VecDeque<String>>) {
    let Some(path) = queues_file() else { return };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = serde_json::to_string(queues).map(|json| std::fs::write(path, json));
}

/// Press ⇧⇥ in Claude Code's terminal. `hc` checks key names before sending
/// anything, so a name it doesn't know is safe to retry with another.
fn cycle_mode(terminal: &str) -> Result<(), String> {
    hc(&["keys", terminal, "shift+tab"]).or_else(|_| hc(&["keys", terminal, "backtab"])).map(|_| ())
}

/// Claude Code's mode line (above its input), for the footer:
/// "⏵⏵ bypass permissions on (⇧⇥ to cycle) · PR #11". Hints for keys that
/// only work in the terminal are dropped.
fn mode_line(screen: &str) -> Option<String> {
    let line =
        screen.lines().rev().take(12).find(|l| l.contains("shift+tab to cycle") || l.contains("for shortcuts"))?;
    let parts: Vec<&str> = line
        .trim()
        .trim_matches('│')
        .split(" · ")
        .map(str::trim)
        .filter(|p| {
            !p.is_empty() && !p.starts_with("esc to") && !p.contains("for shortcuts") && !p.starts_with("ctrl+")
        })
        .collect();
    let mode = if line.contains("shift+tab to cycle") { None } else { Some("⏵ default mode (⇧⇥ to cycle)") };
    let mut out: Vec<String> = mode.into_iter().map(str::to_string).collect();
    out.extend(parts.iter().map(|p| p.replace("(shift+tab to cycle)", "(⇧⇥ to cycle)")));
    (!out.is_empty()).then(|| out.join(" · "))
}

/// The text in Claude Code's input box (`❯ …` between the two rules above
/// its mode line): a suggested prompt, or Claude's own `Try "…"` hint, unquoted.
fn suggestion(screen: &str) -> Option<String> {
    let text = input_box(screen)?.replace('\n', " ");
    if text.contains("Press up to edit queued messages") {
        return None;
    }
    let text = text.trim();
    let text = text.strip_prefix("Try \"").and_then(|t| t.strip_suffix('"')).unwrap_or(text);
    (!text.is_empty()).then(|| text.to_string())
}

/// The text in Claude Code's input box: between the two rules above its mode
/// line, after `❯ `, its lines joined with newlines. Empty when the box is.
fn input_box(screen: &str) -> Option<String> {
    let lines: Vec<&str> = screen.lines().collect();
    let mode = lines.iter().rposition(|l| l.contains("shift+tab to cycle") || l.contains("for shortcuts"))?;
    let bottom = (mode.saturating_sub(3)..mode).rev().find(|&i| is_rule(lines[i].trim()))?;
    let top = (bottom.saturating_sub(40)..bottom).rev().find(|&i| is_rule(lines[i].trim()))?;
    let mut out = Vec::new();
    for (i, line) in lines[top + 1..bottom].iter().enumerate() {
        // Claude Code sometimes draws a non-breaking space after ❯.
        let line = line.replace('\u{a0}', " ");
        let line = line.trim_end();
        let line = if i == 0 {
            line.trim_start().strip_prefix('❯')?.strip_prefix(' ').unwrap_or("")
        } else {
            line.strip_prefix("  ").unwrap_or(line)
        };
        out.push(line.to_string());
    }
    Some(out.join("\n").trim_end().to_string())
}

/// `text` then the dropped files' paths, as a terminal drop types them
/// (spaces escaped): Claude Code picks images up from their paths.
fn with_paths(text: &str, files: &[String]) -> String {
    let paths: Vec<String> = files.iter().map(|f| f.replace(' ', "\\ ")).collect();
    [text.to_string(), paths.join(" ")].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ")
}

/// Remember the open chat if it's finished; show finished chats you've opened
/// as idle. A chat leaves `seen` once it's no longer done, so its next finished
/// turn shows again.
fn mark_seen(chats: &mut [Chat], seen: &mut HashSet<String>, open: Option<&str>) {
    seen.retain(|t| chats.iter().any(|c| c.terminal == *t && c.status == "done"));
    if let Some(open) = open.filter(|o| chats.iter().any(|c| c.terminal == *o && c.status == "done")) {
        seen.insert(open.to_string());
    }
    for c in chats.iter_mut().filter(|c| c.status == "done" && seen.contains(&c.terminal)) {
        c.status = "idle".into();
    }
}

/// Herdr's agent state as a row's status dot.
fn status_dot(status: &str) -> Status {
    match status {
        "working" => Status::Running,
        "blocked" => Status::Waiting,
        "done" => Status::Done,
        "error" => Status::Error,
        _ => Status::Idle,
    }
}

impl Chat {
    fn title(&self, t: &Transcript) -> String {
        // Your name for the pane, then what Herdr's pane header shows (the brief's
        // summary), then the terminal title, then Claude's session name.
        let named = self.terminal_title.clone().filter(|_| self.pane_named);
        let brief = self.session.as_ref().and_then(|s| s.brief.clone());
        let name = self.session.as_ref().and_then(|s| s.name.clone());
        named
            .or(brief)
            .or_else(|| self.terminal_title.clone())
            .or(name)
            .or_else(|| t.title.clone())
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
        // A running tool call shows its own spinner; then Herdr's step would repeat it.
        let mut tool_spinner = false;
        if self.session.is_some() {
            // Only the newest unfinished call can still be running.
            let last_open = transcript.entries.iter().rposition(|e| matches!(e, Entry::Tool { result: None, .. }));
            nodes.extend(transcript.entries.iter().enumerate().map(|(i, e)| match e {
                Entry::Said(from, text) => Node::message(*from, text),
                Entry::Tool { name, input, result, .. } => {
                    let running = result.is_none() && Some(i) == last_open && self.status == "working";
                    tool_spinner |= running;
                    chat::tool_use(name, input, result.as_ref().map(|(t, e)| (t.as_str(), *e)), running)
                }
            }));
            if transcript.entries.is_empty() {
                nodes.push(Node::styled(format!("New chat in {}.", self.project), TextStyle::Secondary));
            }
        } else {
            nodes.push(Node::styled(
                "This Claude doesn't say where its transcript is, so here's its terminal. \
                 Restarting it with a current Claude Code fixes that.",
                TextStyle::Secondary,
            ));
            if let Ok(screen) = read_screen(&self.terminal, 60) {
                nodes.push(Node::code(screen).selectable());
            }
        }
        // Show what was just sent until the transcript has it.
        let shown = |s: &Sent| {
            s.terminal != self.terminal
                || s.at.elapsed() > SENT_GRACE
                || transcript.messages.iter().rev().any(|(f, t)| *f == Speaker::User && t.trim() == s.text.trim())
        };
        if sent.as_ref().is_some_and(shown) {
            *sent = None;
        }
        let pending = sent.as_ref().filter(|s| s.terminal == self.terminal);
        if let Some(s) = pending {
            nodes.push(Node::message(Speaker::User, &s.text));
        }
        let working = (self.status == "working" || pending.is_some()) && menu.is_none();
        if let Some(m) = &menu {
            if !m.prompt.is_empty() {
                nodes.push(Node::code(&m.prompt).selectable());
            }
            nodes.push(Node::styled(
                format!("Claude is asking. Pick an answer below, or press its number (1–{}).", m.options.len()),
                TextStyle::Secondary,
            ));
        } else if self.status == "blocked" {
            // Blocked on something that isn't a menu we can read: show the screen.
            nodes.push(Node::styled("Claude is asking you something. Answer it in Herdr:", TextStyle::Secondary));
            if let Ok(screen) = read_screen(&self.terminal, 0) {
                nodes.push(Node::code(screen.trim_end()).selectable());
            }
        } else if working {
            if !tool_spinner {
                nodes.push(Node::spinner(Some(self.step.as_deref().unwrap_or("Working…"))));
            }
            // Claude's own spinner line: how long, how many tokens.
            if let Some(line) = read_screen(&self.terminal, 0).ok().as_deref().and_then(spinner_line) {
                nodes.push(Node::styled(line, TextStyle::Secondary));
            }
        }
        // Claude Code can take a queued message mid-turn: once the transcript
        // has it (among your latest messages), it's no longer queued.
        let recent: Vec<&str> = transcript
            .messages
            .iter()
            .rev()
            .filter(|(f, _)| *f == Speaker::User)
            .take(5)
            .map(|(_, t)| t.trim())
            .collect();
        let queue: Vec<&String> = queue.iter().filter(|t| !recent.contains(&t.trim())).collect();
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
            Some(m) => View { below: View::list(m.rows(&self.terminal)).below, ..view }
                .placeholder("Press a number to answer…"),
            None if !queue.is_empty() => view.placeholder("Reply… (↑ edits the queued message)"),
            None => view.placeholder("Reply…"),
        }
    }

    /// The menu Claude shows in this terminal right now, if any.
    fn menu(&self) -> Option<Menu> {
        if self.status == "working" {
            return None;
        }
        read_screen(&self.terminal, 0).ok().and_then(|s| Menu::parse(&s))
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
    fn rows(&self, terminal: &str) -> Vec<Item> {
        self.options
            .iter()
            .enumerate()
            .map(|(i, label)| {
                let n = i + 1;
                let item = Item::new(label)
                    .symbol(format!("{n}.circle"))
                    .verb("Answer")
                    .enter_and_submit(terminal, format!("{PICK}{n}"));
                if i == self.cursor { item.tag("Current") } else { item }
            })
            .collect()
    }

    /// Pick option `text` (its number): arrow keys from the cursor, then Enter,
    /// so it doesn't matter how the menu treats typed digits.
    fn answer(&self, terminal: &str, text: &str) -> Result<(), String> {
        let n = self.options.len();
        let pick = text.trim().parse::<usize>().ok().filter(|k| (1..=n).contains(k));
        let Some(pick) = pick else {
            return Err(format!("Claude is waiting for an answer: type 1–{n}, or pick one below."));
        };
        let mut args = vec!["keys", terminal];
        let target = pick - 1;
        let (key, steps) =
            if target >= self.cursor { ("down", target - self.cursor) } else { ("up", self.cursor - target) };
        args.extend(std::iter::repeat_n(key, steps));
        args.push("enter");
        hc(&args).map(|_| ())
    }
}

/// Claude Code's spinner line on `screen`, e.g. "Channeling… (11s · ↓ 925 tokens)".
fn spinner_line(screen: &str) -> Option<String> {
    screen.lines().rev().find_map(|l| {
        let l = l.trim();
        let mut chars = l.chars();
        let glyph = chars.next()?;
        let rest = chars.as_str();
        ("·✢✳✶✻✽*".contains(glyph) && rest.starts_with(' ') && rest.contains('…'))
            .then(|| rest.trim_end_matches(|c: char| c.is_whitespace() || c == '│').trim().to_string())
    })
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

/// Every word of `needle` (lowercase) is in `haystack` (lowercase). Replies
/// aren't searched: a long one contains almost any short word.
fn matches_words(needle: &str, haystack: &str) -> bool {
    needle.split_whitespace().all(|w| haystack.contains(w))
}

/// A horizontal rule Claude draws above a dialog.
fn is_rule(line: &str) -> bool {
    line.chars().count() > 3 && line.chars().all(|c| matches!(c, '─' | '╌' | '━' | '-' | '…'))
}

/// What a session file says: its messages (oldest first) and title.
#[derive(Debug, Default)]
struct Transcript {
    /// What was said, a reply's pieces joined: for titles and summaries.
    messages: Vec<(Speaker, String)>,
    /// What the chat shows: messages with the tool calls between them.
    entries: Vec<Entry>,
    title: Option<String>,
}

#[derive(Debug, PartialEq)]
enum Entry {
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

/// The session file of the Claude Code process `pid`, from the record it
/// keeps in `~/.claude/sessions/<pid>.json`.
fn session(pid: u64) -> Option<Session> {
    let projects = home().join(".claude/projects");
    let file = std::fs::read_to_string(home().join(format!(".claude/sessions/{pid}.json"))).ok()?;
    let meta: Value = serde_json::from_str(&file).ok()?;
    let id = meta["sessionId"].as_str()?;
    let cwd = meta["cwd"].as_str().unwrap_or_default();
    let guess = projects.join(project_dir_name(cwd)).join(format!("{id}.jsonl"));
    // A new Claude writes its transcript only with the first prompt: until
    // then it's where it will be. Search the other folders only when Claude
    // names this one differently (that search reads every project folder).
    let path = if guess.is_file() || guess.parent().is_some_and(Path::is_dir) {
        guess
    } else {
        find_session_file(&projects, id).unwrap_or(guess)
    };
    Some(Session { path, name: meta["name"].as_str().map(str::to_string), brief: brief_summary(id) })
}

/// The conv-brief mod's summary of session `id`, if it keeps one.
fn brief_summary(id: &str) -> Option<String> {
    let file = std::fs::read_to_string(home().join(format!(".claude/briefs/{id}.json"))).ok()?;
    let brief: Value = serde_json::from_str(&file).ok()?;
    brief["summary"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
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

/// The terminal's text: the visible screen (`lines` 0) or that much history too.
fn read_screen(terminal: &str, lines: u32) -> Result<String, String> {
    let lines = lines.to_string();
    // Plain text, not JSON.
    match hc(&["read", terminal, "--lines", &lines])? {
        Value::String(text) => Ok(text.trim_end().to_string()),
        other => Ok(other.to_string()),
    }
}

fn hc(args: &[&str]) -> Result<Value, String> {
    run_json("hc", args)
}

/// Run one of Herdr's CLIs and parse its JSON (plain text stays a string).
/// Errors carry its message.
fn run_json(tool: &str, args: &[&str]) -> Result<Value, String> {
    let bin =
        find_bin(tool).ok_or(format!("{tool} not found. Install the Herdr app, or set BARKLEY_HERDR_BIN_DIR."))?;
    let out = Command::new(&bin).args(args).output().map_err(|e| format!("can't run {tool}: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let msg = serde_json::from_str::<Value>(&err)
            .ok()
            .and_then(|v| v["error"]["message"].as_str().map(str::to_string))
            .unwrap_or_else(|| err.lines().last().unwrap_or("failed").to_string());
        return Err(msg);
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    Ok(serde_json::from_str(&stdout).unwrap_or(Value::String(stdout.into_owned())))
}

/// Herdr's CLIs live in `~/.local/bin`, put there by the app.
fn find_bin(tool: &str) -> Option<PathBuf> {
    let dirs = std::env::var_os("BARKLEY_HERDR_BIN_DIR").map(PathBuf::from).into_iter();
    let path = std::env::var_os("PATH").unwrap_or_default();
    dirs.chain(std::env::split_paths(&path))
        .chain([home().join(".local/bin"), PathBuf::from("/opt/homebrew/bin"), PathBuf::from("/usr/local/bin")])
        .map(|dir| dir.join(tool))
        .find(|p| p.is_file())
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The chat rows of `list`, without the projects' header rows.
    fn chat_rows(chats: &[Chat], query: &str) -> Vec<Item> {
        list(chats, query).into_iter().filter(|r| !r.header).collect()
    }

    #[test]
    fn each_project_leads_with_a_header_row_that_starts_a_chat() {
        let chats = [
            chat("t1", "barkley", "idle", Some("A")),
            chat("t2", "barkley", "idle", Some("B")),
            chat("t3", "notes", "idle", Some("C")),
        ];
        let rows = list(&chats, "");
        let headers: Vec<&str> = rows.iter().filter(|r| r.header).map(|r| r.title.as_str()).collect();
        assert_eq!(headers, ["barkley", "notes"]);
        assert!(rows[0].header && !rows[1].header && rows[3].header);
        assert!(matches!(&rows[0].action,
            Some(barkley_plugin::Action::Enter { scope, submit: None }) if scope == "new:barkley"));
    }
    use serde_json::json;

    fn ls() -> Value {
        json!({"terminals": [
            {"address": "t2", "agent": "claude-code", "state": "live", "status": "working", "where": "barkley / agents", "cwd": "/w/barkley"},
            {"address": "t1", "agent": "claude-code", "state": "live", "status": "idle", "where": "home / 1", "cwd": "/Users/me"},
            {"address": "t3", "agent": "zsh", "state": "live", "where": "home / 1", "cwd": "/Users/me"},
            {"address": "t4", "agent": "claude-code", "state": "finished", "where": "home / 1"},
        ]})
    }

    fn chat(terminal: &str, project: &str, status: &str, title: Option<&str>) -> Chat {
        Chat {
            terminal: terminal.into(),
            project: project.into(),
            status: status.into(),
            terminal_title: title.map(str::to_string),
            pane_named: false,
            session: None,
            step: None,
        }
    }

    #[test]
    fn live_claude_terminals_grouped_by_space_in_app_order() {
        let get = |t: &str| (t == "t2").then(|| json!({"title": "✳ Fix tests", "foreground": {"pid": 0}}));
        let layout = AppLayout { spaces: vec!["home".into(), "barkley".into()], ..AppLayout::default() };
        let got = chats(&ls(), &layout, get);
        assert_eq!(got, [chat("t1", "home", "idle", None), chat("t2", "barkley", "working", Some("Fix tests"))]);
        // Without the app's order, the order hc lists them in.
        let got = chats(&ls(), &AppLayout::default(), |_| None);
        assert_eq!(got.iter().map(|c| c.terminal.as_str()).collect::<Vec<_>>(), ["t2", "t1"]);
    }

    #[test]
    fn pane_name_beats_terminal_title_and_generic_title_is_skipped() {
        let app = json!({"spaces": [{"name": "home", "tabs": [{"terminals": [
            {"terminal": "t1", "name": "Inbox triage"}, {"terminal": "t2", "name": null}
        ]}]}]});
        let layout = AppLayout::parse(&app);
        assert_eq!(layout.spaces, ["home"]);
        let get = |_: &str| Some(json!({"title": "Claude Code"}));
        let got = chats(&ls(), &layout, get);
        let titles: Vec<_> = got.iter().map(|c| (c.terminal.as_str(), c.terminal_title.as_deref())).collect();
        assert_eq!(titles, [("t1", Some("Inbox triage")), ("t2", None)]);
    }

    #[test]
    fn title_prefers_pane_name_then_brief_then_terminal_title() {
        let brief = Session { path: "/nope".into(), name: Some("slug-1".into()), brief: Some("Fix the build".into()) };
        let mut c = chat("t1", "home", "idle", Some("Terminal title"));
        let t = Transcript::default();
        assert_eq!(c.title(&t), "Terminal title");
        c.session = Some(brief);
        assert_eq!(c.title(&t), "Fix the build");
        c.pane_named = true;
        assert_eq!(c.title(&t), "Terminal title");
        c.terminal_title = None;
        c.pane_named = false;
        c.session.as_mut().unwrap().brief = None;
        assert_eq!(c.title(&t), "slug-1");
    }

    #[test]
    fn working_chat_shows_its_step() {
        let get = |_: &str| Some(json!({"status": {"state": "working", "msg": "Run the tests"}}));
        let got = chats(&ls(), &AppLayout::default(), get);
        assert_eq!(got[0].step.as_deref(), Some("Run the tests"));
        let row = &chat_rows(&got[..1], "")[0];
        assert_eq!(row.subtitle, "Run the tests");
        let idle = |_: &str| Some(json!({"status": {"state": "idle", "msg": "old step"}}));
        assert_eq!(chats(&ls(), &AppLayout::default(), idle)[0].step, None);
    }

    #[test]
    fn spinner_line_is_found_on_screen() {
        let screen = "⏺ Done.\n\n· Channeling… (11s · ↓ 925 tokens)      │\n  ⎿ Tip: use /plan\n────\n❯ \n";
        assert_eq!(spinner_line(screen).as_deref(), Some("Channeling… (11s · ↓ 925 tokens)"));
        assert_eq!(spinner_line("❯ hello…\n• a list item"), None);
    }

    #[test]
    fn filter_needs_every_word() {
        assert!(matches_words("", "anything"));
        assert!(matches_words("jelly lan", "dockerized lan-only jellyfin configs"));
        assert!(!matches_words("jelly barkley", "dockerized lan-only jellyfin configs"));
    }

    #[test]
    fn input_box_keeps_lines_and_spots_claudes_queue() {
        let rule = "─".repeat(40);
        let mode = "  ⏵⏵ bypass permissions on (shift+tab to cycle)";
        let screen = format!("x\n{rule}\n❯ queued one\n  queued two\n    indented\n{rule}\n{mode}\n");
        assert_eq!(input_box(&screen).as_deref(), Some("queued one\nqueued two\n  indented"));
        let hint = format!("x\n{rule}\n❯\u{a0}Press up to edit queued messages\n{rule}\n{mode}\n");
        assert!(has_claude_queue(&hint));
        assert_eq!(suggestion(&hint), None);
        assert_eq!(input_box(&format!("{rule}\n❯ \n{rule}\n{mode}\n")).as_deref(), Some(""));
    }

    #[test]
    fn suggestion_from_the_input_box() {
        let rule = "─".repeat(40);
        let screen = |input: &str| {
            format!("reply\n{rule}\n❯ {input}\n{rule}\n  ⏵⏵ bypass permissions on (shift+tab to cycle)\n")
        };
        assert_eq!(suggestion(&screen("fix the dead rows")).as_deref(), Some("fix the dead rows"));
        assert_eq!(suggestion(&screen("Try \"how does it work?\"")).as_deref(), Some("how does it work?"));
        assert_eq!(suggestion(&screen("")), None);
        assert_eq!(suggestion("just a shell\n$ "), None);
    }

    #[test]
    fn mode_line_for_the_footer() {
        let screen =
            "output\n────\n> \n────\n  ⏵⏵ bypass permissions on (shift+tab to cycle) · PR #11 · esc to interrupt\n";
        assert_eq!(mode_line(screen).as_deref(), Some("⏵⏵ bypass permissions on (⇧⇥ to cycle) · PR #11"));
        assert_eq!(mode_line("> \n  ? for shortcuts\n").as_deref(), Some("⏵ default mode (⇧⇥ to cycle)"));
        assert_eq!(mode_line("just a shell\n$ "), None);
    }

    #[test]
    fn dropped_files_follow_the_text_as_paths() {
        let files = vec!["/tmp/a b.png".to_string(), "/x/y.rs".to_string()];
        assert_eq!(with_paths("see", &files), r"see /tmp/a\ b.png /x/y.rs");
        assert_eq!(with_paths("", &files[1..]), "/x/y.rs");
    }

    #[test]
    fn active_projects_first_then_most_recent() {
        let mut chats = vec![
            chat("t1", "old", "idle", None),
            chat("t2", "recent", "idle", None),
            chat("t3", "busy", "idle", None),
            chat("t4", "busy", "working", None),
            chat("t5", "recent", "idle", None),
        ];
        let age = |c: &Chat| {
            let secs = match c.terminal.as_str() {
                "t1" => 10,
                "t2" => 50,
                "t3" => 30,
                "t4" => 20,
                _ => 40,
            };
            Some(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
        };
        sort_by_activity(&mut chats, age);
        let order: Vec<&str> = chats.iter().map(|c| c.terminal.as_str()).collect();
        assert_eq!(order, ["t3", "t4", "t2", "t5", "t1"]);
    }

    #[test]
    fn opened_finished_chats_show_idle_until_the_next_turn() {
        let mut seen = HashSet::new();
        let mut chats = vec![chat("t1", "p", "done", None), chat("t2", "p", "done", None)];
        mark_seen(&mut chats, &mut seen, Some("t1"));
        assert_eq!((chats[0].status.as_str(), chats[1].status.as_str()), ("idle", "done"));
        // It works again, then finishes: blue again.
        mark_seen(&mut [chat("t1", "p", "working", None)], &mut seen, None);
        let mut chats = vec![chat("t1", "p", "done", None)];
        mark_seen(&mut chats, &mut seen, None);
        assert_eq!(chats[0].status, "done");
    }

    #[test]
    fn rows_carry_group_status_and_enter_the_terminal() {
        let rows = chat_rows(&[chat("w2:p1", "barkley", "blocked", Some("Fix tests"))], "");
        assert_eq!(rows[0].title, "Fix tests");
        assert_eq!(rows[0].group.as_deref(), Some("barkley"));
        assert_eq!(rows[0].status, Some(Status::Waiting));
        assert_eq!(rows[0].tag, None, "the status dot says it");
        assert!(matches!(&rows[0].action, Some(barkley_plugin::Action::Enter { scope, .. }) if scope == "w2:p1"));
    }

    #[test]
    fn query_filters_by_title_or_project() {
        let chats = [chat("a", "barkley", "idle", Some("Fix tests")), chat("b", "home", "idle", Some("Notes"))];
        assert_eq!(chat_rows(&chats, "BARK").len(), 1);
        assert_eq!(chat_rows(&chats, "notes")[0].title, "Notes");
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
        let mid = r#"{"type":"attachment","attachment":{"type":"queued_command","prompt":"also this"}}"#;
        let t2 = Transcript::parse(&format!("{jsonl}\n{mid}"));
        assert_eq!(t2.entries.last(), Some(&Entry::Said(Speaker::User, "also this".into())));
        assert_eq!(t.entries.len(), 4, "{:?}", t.entries);
        assert!(
            matches!(&t.entries[2], Entry::Tool { name, result: Some((out, false)), .. } if name == "Bash" && out == "ok")
        );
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
            Some(barkley_plugin::Action::Enter { scope, submit: Some(n) }) if scope == "w1:p1" && *n == format!("{PICK}3")));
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
