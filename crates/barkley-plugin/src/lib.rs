//! Barkley plugin protocol, plus helpers for writing plugins in Rust.
//!
//! A plugin is a folder with a `manifest.toml` and an executable. Barkley runs
//! the executable with the query as `argv[1]` (and `$BARKLEY_QUERY`) and reads
//! `{"items": [...]}` from stdout. These types are that JSON, used by both the
//! app (to parse) and Rust plugins (to print).
//!
//! With `persistent = true` in the manifest, Barkley starts the plugin once
//! (with `BARKLEY_PERSISTENT=1`) and sends one [`Request`] per line on stdin;
//! the plugin answers each with one [`Response`] line. [`run`] handles both
//! modes, so plugin code doesn't change.
//!
//! ## Views
//!
//! `items` is shorthand for the common case: a list of rows under the input.
//! A plugin can instead return a [`View`]: element trees ([`Node`]) for the
//! regions above and below the input. Barkley lays them out, sizes and
//! animates the panel; it doesn't know what the elements mean.
//!
//! A row with [`Action::Enter`] hands the input to its plugin under a
//! *scope* (an id the plugin picks). Until you leave, typing sends
//! [`Event::Query`] and Enter sends [`Event::Submit`], both with that scope.
//! A view with `refresh_ms` is asked for again ([`Event::Refresh`]) after that
//! long, which is how a plugin shows work in progress. See [`run_view`].
//!
//! ```no_run
//! use barkley_plugin::{Item, run};
//!
//! fn main() {
//!     run(|query| vec![Item::new(format!("You typed {query}")).copy(query)]);
//! }
//! ```

use serde::{Deserialize, Serialize};

pub mod chat;
pub mod claude_code;
pub use chat::Speaker;

/// What a plugin prints: `items` (rows under the input) or a whole `view`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Output {
    #[serde(default)]
    pub items: Vec<Item>,
    /// Wins over `items` when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<View>,
}

/// Persistent mode: one line on the plugin's stdin.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub id: u64,
    /// The text in the input (keyword stripped when routed by keyword).
    #[serde(default)]
    pub query: String,
    /// The manifest's `[[modes]]` the input is in, outermost first (their keywords).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modes: Vec<String>,
    /// The scope the input belongs to, after an [`Action::Enter`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default, skip_serializing_if = "Event::is_query")]
    pub event: Event,
    /// With [`Event::Submit`]: files you dropped on the input, as absolute paths.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    /// With [`Event::Key`]: which key, e.g. `"shift+tab"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

/// Why Barkley is asking.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    /// The input changed (or the view opened).
    #[default]
    Query,
    /// Enter in a scope with no row selected; `query` is the text sent.
    Submit,
    /// The previous view asked to be refreshed (`refresh_ms`).
    Refresh,
    /// ↑ or ⌫ in the empty input of a view with `recall`: hand back the last
    /// queued text (in the answer's `input`) and forget it.
    Recall,
    /// One of the view's `keys` was pressed; the request's `key` names it.
    Key,
}

impl Event {
    fn is_query(&self) -> bool {
        *self == Event::Query
    }
}

/// Persistent mode: one line on the plugin's stdout, answering [`Request`] `id`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Response {
    pub id: u64,
    #[serde(default)]
    pub items: Vec<Item>,
    /// Wins over `items` when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<View>,
}

/// Everything around the input.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct View {
    /// Shown above the input; the panel grows upward to fit, newest at the bottom.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub above: Option<Node>,
    /// Shown below the input. A top-level [`Node::List`] here is the
    /// selectable result list (arrows, hover, ⌘1–9, Enter).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub below: Option<Node>,
    /// The input's placeholder while this view is up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    /// Ask again ([`Event::Refresh`]) after this many ms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_ms: Option<u64>,
    /// Shows a spinner in the input bar.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub busy: bool,
    /// Moves the input to another scope, e.g. from `"new"` to the id the
    /// plugin just created.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// There's queued text to take back: ↑ or ⌫ in the empty input sends
    /// [`Event::Recall`] (instead of selecting blocks or leaving the scope).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub recall: bool,
    /// Replaces the input's text, e.g. the message a [`Event::Recall`] took back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<String>,
    /// A small line under the input, e.g. a mode and how to change it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub footer: Option<String>,
    /// Keys the plugin handles while its view shows, e.g. `"shift+tab"`:
    /// pressing one sends [`Event::Key`] with its name in `key`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keys: Vec<String>,
    /// A proposed next message: shown in the empty input in place of the
    /// placeholder; Tab or → puts it in the input to edit or send.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<String>,
    /// The rows are a menu, also in a scope: the first is selected and Enter
    /// or → runs the selected one, while typing filters them. Without it, Enter
    /// in a scope submits what you typed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub menu: bool,
    /// The next shortcut pressed (one with ⌘, ⌥ or ⌃, or an F-key) comes as
    /// [`Event::Key`], its `key` written as in config.toml: `"alt+space"`.
    /// Barkley's own hotkeys are off meanwhile.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub record: bool,
    /// This scope is finished: step back to where it was opened from. Nothing
    /// else in the view shows.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub done: bool,
    /// The plugin changed config.toml: apply it now.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reload: bool,
}

/// One element of a view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Node {
    /// Rows, the same as `items`.
    List { items: Vec<Item> },
    /// Children stacked top to bottom, `gap` points apart.
    Column {
        children: Vec<Node>,
        #[serde(default = "default_gap")]
        gap: u32,
    },
    /// Children side by side, `gap` points apart, centred on each other. Each
    /// gets the width that's left, so one that fills it (text, a column) goes last.
    Row {
        children: Vec<Node>,
        #[serde(default = "default_gap")]
        gap: u32,
    },
    /// Wrapping text.
    Text {
        text: String,
        #[serde(default, skip_serializing_if = "TextStyle::is_body")]
        style: TextStyle,
        #[serde(default, skip_serializing_if = "Align::is_leading")]
        align: Align,
        /// Inline markup: `**bold**`, `*italic*`, `` `code` ``.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        markdown: bool,
        /// Reachable with the arrow keys, to copy (⌘C) or quote in a reply (⌘R).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        selectable: bool,
    },
    /// Preformatted monospaced text in a tinted box, e.g. a code snippet.
    Code {
        text: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        selectable: bool,
    },
    /// A rounded, tinted box around `child`, at most 3/4 of the width.
    Bubble {
        child: Box<Node>,
        #[serde(default, skip_serializing_if = "Align::is_leading")]
        align: Align,
    },
    /// Quoted content: `child` with an accent bar on its left.
    Quote { child: Box<Node> },
    /// A picture from a file (absolute, or relative to the plugin folder),
    /// scaled down to fit, rounded.
    Image {
        path: String,
        /// Show it this many points wide instead of its own size.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        width: Option<u32>,
        #[serde(default, skip_serializing_if = "Align::is_leading")]
        align: Align,
    },
    /// One chat message, drawn the same way in every plugin (see [`chat`]).
    Message { from: Speaker, text: String },
    /// One tool call in a chat, drawn the same in every plugin (see [`chat`]):
    /// "● **Web Search** query", then "⎿ " and the result's first line; a
    /// spinner while `running`.
    Tool {
        name: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        detail: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        error: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        running: bool,
    },
    /// An activity spinner, with an optional label next to it.
    Spinner {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    /// A hairline.
    Divider,
    /// An element this version of Barkley doesn't know; shown as a note.
    #[serde(other)]
    Unknown,
}

fn default_gap() -> u32 {
    12
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextStyle {
    /// Smaller and dimmer.
    Secondary,
    Error,
    /// Long-form reading: the system serif (New York), a little larger, with
    /// roomier lines. Chat messages use it.
    Reading,
    /// Also what an older app shows for a style it doesn't know (`other`
    /// has to be the last variant).
    #[default]
    #[serde(other)]
    Body,
}

impl TextStyle {
    fn is_body(&self) -> bool {
        *self == TextStyle::Body
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Align {
    Trailing,
    /// Also an unknown alignment, in an older app.
    #[default]
    #[serde(other)]
    Leading,
}

impl Align {
    fn is_leading(&self) -> bool {
        *self == Align::Leading
    }
}

impl View {
    /// Rows under the input: what `items` means.
    pub fn list(items: Vec<Item>) -> Self {
        Self { below: Some(Node::List { items }), ..Self::default() }
    }

    pub fn above(mut self, node: Node) -> Self {
        self.above = Some(node);
        self
    }

    pub fn placeholder(mut self, p: impl Into<String>) -> Self {
        self.placeholder = Some(p.into());
        self
    }

    pub fn refresh_ms(mut self, ms: u64) -> Self {
        self.refresh_ms = Some(ms);
        self
    }

    pub fn busy(mut self, busy: bool) -> Self {
        self.busy = busy;
        self
    }

    /// Whether ↑ in the empty input can take queued text back ([`Event::Recall`]).
    pub fn recall(mut self, recall: bool) -> Self {
        self.recall = recall;
        self
    }

    /// Put `text` in the input.
    pub fn input(mut self, text: impl Into<String>) -> Self {
        self.input = Some(text.into());
        self
    }

    pub fn footer(mut self, text: impl Into<String>) -> Self {
        self.footer = Some(text.into());
        self
    }

    pub fn suggestion(mut self, text: impl Into<String>) -> Self {
        self.suggestion = Some(text.into());
        self
    }

    /// The rows are a menu (see [`View::menu`]).
    pub fn menu(mut self) -> Self {
        self.menu = true;
        self
    }

    /// Ask for the next shortcut pressed (see [`View::record`]).
    pub fn record(mut self) -> Self {
        self.record = true;
        self
    }

    /// config.toml changed and the scope is finished (see [`View::reload`], [`View::done`]).
    pub fn saved() -> Self {
        Self { done: true, reload: true, ..Self::default() }
    }

    /// Ask for `key` presses (see [`View::keys`]).
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.keys.push(key.into());
        self
    }

    pub fn scope(mut self, scope: impl Into<String>) -> Self {
        self.scope = Some(scope.into());
        self
    }
}

impl Node {
    pub fn column(children: Vec<Node>) -> Self {
        Node::Column { children, gap: default_gap() }
    }

    pub fn row(children: Vec<Node>) -> Self {
        Node::Row { children, gap: default_gap() }
    }

    pub fn text(text: impl Into<String>) -> Self {
        Node::Text {
            text: text.into(),
            style: TextStyle::Body,
            align: Align::Leading,
            markdown: false,
            selectable: false,
        }
    }

    pub fn styled(text: impl Into<String>, style: TextStyle) -> Self {
        Node::Text { text: text.into(), style, align: Align::Leading, markdown: false, selectable: false }
    }

    pub fn markdown(text: impl Into<String>) -> Self {
        Node::Text {
            text: text.into(),
            style: TextStyle::Body,
            align: Align::Leading,
            markdown: true,
            selectable: false,
        }
    }

    pub fn code(text: impl Into<String>) -> Self {
        Node::Code { text: text.into(), selectable: false }
    }

    /// Make a text or code element reachable with the arrow keys (copy, quote).
    /// Other elements are returned unchanged.
    pub fn selectable(mut self) -> Self {
        if let Node::Text { selectable, .. } | Node::Code { selectable, .. } = &mut self {
            *selectable = true;
        }
        self
    }

    pub fn bubble(child: Node, align: Align) -> Self {
        Node::Bubble { child: Box::new(child), align }
    }

    pub fn quote(child: Node) -> Self {
        Node::Quote { child: Box::new(child) }
    }

    /// A chat message: yours as a bubble, replies as paragraphs and code.
    pub fn message(from: Speaker, text: impl Into<String>) -> Self {
        Node::Message { from, text: text.into() }
    }

    pub fn image(path: impl Into<String>, align: Align) -> Self {
        Node::Image { path: path.into(), width: None, align }
    }

    pub fn spinner(label: Option<&str>) -> Self {
        Node::Spinner { label: label.map(str::to_string) }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub title: String,
    /// Under the title. Each line of it is a line in the row, which grows to fit.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub subtitle: String,
    /// Higher ranks first. Without it, items keep the order they were printed in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<Action>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<Icon>,
    /// Label shown next to ↩ on the selected row, e.g. `"Connect"`. Defaults by action type.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verb: Option<String>,
    /// Short status shown at the row's right edge, e.g. `"Current"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    /// Rows with the same group sit together under a header with this name,
    /// e.g. a project. Groups keep the order they first appear in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// A coloured dot in the icon column (or on the icon's corner), e.g. an
    /// agent's state. Barkley picks the colours.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<Status>,
    /// This row is its `group`'s header: drawn as the group name, but it can
    /// be selected and run like any row (e.g. "new chat in this project").
    /// It stays first in its group.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub header: bool,
    /// How deep this row sits in a tree: a row belongs to the closest row
    /// above it with a smaller depth. Barkley indents it and draws the lines.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub depth: u32,
    /// The subtitle has inline markup: `**bold**`, `*italic*`, `` `code` ``.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub markdown: bool,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// What a row's status dot says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Busy: green, pulsing.
    Running,
    /// Needs you (a question, a permission): orange.
    Waiting,
    /// Finished, not looked at yet: blue.
    Done,
    /// Red.
    Error,
    /// Nothing happening: grey. Also what an older app shows for a status it
    /// doesn't know (`other` has to be the last variant).
    #[serde(other)]
    Idle,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Action {
    OpenUrl {
        url: String,
    },
    Copy {
        text: String,
    },
    Run {
        cmd: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
    },
    /// Hand the input to this plugin under `scope` (persistent plugins).
    /// With `submit`, send that text as an [`Event::Submit`] right away.
    Enter {
        scope: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        submit: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Icon {
    /// SF Symbol name, e.g. `"headphones"`.
    Symbol { symbol: String },
    /// Image path, relative to the plugin folder.
    Path { path: String },
}

impl Item {
    pub fn new(title: impl Into<String>) -> Self {
        Self { title: title.into(), ..Self::default() }
    }

    pub fn tag(mut self, t: impl Into<String>) -> Self {
        self.tag = Some(t.into());
        self
    }

    /// Show this row under a header named `g`, with the other rows of that group.
    pub fn status(mut self, s: Status) -> Self {
        self.status = Some(s);
        self
    }

    pub fn group(mut self, g: impl Into<String>) -> Self {
        self.group = Some(g.into());
        self
    }

    /// Make this row the header of group `g` (see [`Item::header`]).
    pub fn header_of(mut self, g: impl Into<String>) -> Self {
        self.group = Some(g.into());
        self.header = true;
        self
    }

    /// The subtitle has inline markup (see [`Item::markdown`]).
    pub fn markdown(mut self) -> Self {
        self.markdown = true;
        self
    }

    /// Nest this row in a tree (see [`Item::depth`]).
    pub fn depth(mut self, depth: u32) -> Self {
        self.depth = depth;
        self
    }

    /// An image in the plugin folder as the icon.
    pub fn image(mut self, path: impl Into<String>) -> Self {
        self.icon = Some(Icon::Path { path: path.into() });
        self
    }

    pub fn verb(mut self, v: impl Into<String>) -> Self {
        self.verb = Some(v.into());
        self
    }

    pub fn subtitle(mut self, s: impl Into<String>) -> Self {
        self.subtitle = s.into();
        self
    }

    pub fn score(mut self, score: u32) -> Self {
        self.score = Some(score);
        self
    }

    pub fn symbol(mut self, name: impl Into<String>) -> Self {
        self.icon = Some(Icon::Symbol { symbol: name.into() });
        self
    }

    pub fn open_url(mut self, url: impl Into<String>) -> Self {
        self.action = Some(Action::OpenUrl { url: url.into() });
        self
    }

    pub fn copy(mut self, text: impl Into<String>) -> Self {
        self.action = Some(Action::Copy { text: text.into() });
        self
    }

    pub fn run(mut self, cmd: impl Into<String>, args: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.action = Some(Action::Run { cmd: cmd.into(), args: args.into_iter().map(Into::into).collect() });
        self
    }

    /// Hand the input to this plugin under `scope`.
    pub fn enter(mut self, scope: impl Into<String>) -> Self {
        self.action = Some(Action::Enter { scope: scope.into(), submit: None });
        self
    }

    /// Enter `scope` and submit `text` in it straight away.
    pub fn enter_and_submit(mut self, scope: impl Into<String>, text: impl Into<String>) -> Self {
        self.action = Some(Action::Enter { scope: scope.into(), submit: Some(text.into()) });
        self
    }
}

/// The query Barkley passed: `argv[1]`, falling back to `$BARKLEY_QUERY`.
pub fn query() -> String {
    std::env::args().nth(1).or_else(|| std::env::var("BARKLEY_QUERY").ok()).unwrap_or_default()
}

/// Print items as the protocol JSON.
pub fn print(items: Vec<Item>) {
    let out = serde_json::to_string(&Output { items, view: None }).expect("items serialize");
    println!("{out}");
}

/// Read the query, call `f`, print its items. In persistent mode, keep
/// answering requests from stdin until it closes.
pub fn run(mut f: impl FnMut(&str) -> Vec<Item>) {
    run_view(move |req| View::list(f(&req.query)));
}

/// Like [`run`], for a plugin that returns whole views and handles events.
/// Scopes and refreshes need persistent mode to keep state between calls;
/// in one-shot mode the request is rebuilt from argv and `$BARKLEY_SCOPE`.
pub fn run_view(mut f: impl FnMut(&Request) -> View) {
    if std::env::var_os("BARKLEY_PERSISTENT").is_some_and(|v| v == "1") {
        serve_view(std::io::stdin().lock(), std::io::stdout().lock(), f);
    } else {
        let req = Request {
            id: 0,
            query: query(),
            modes: std::env::var("BARKLEY_MODES")
                .map(|m| m.split_whitespace().map(str::to_string).collect())
                .unwrap_or_default(),
            scope: std::env::var("BARKLEY_SCOPE").ok(),
            event: Event::Query,
            files: Vec::new(),
            key: None,
        };
        let out = Output::from(f(&req));
        println!("{}", serde_json::to_string(&out).expect("view serializes"));
    }
}

impl From<View> for Output {
    /// A plain list prints as `items`, so the output stays readable.
    fn from(view: View) -> Self {
        match view {
            View {
                above: None,
                below: Some(Node::List { items }),
                placeholder: None,
                refresh_ms: None,
                busy: false,
                scope: None,
                recall: false,
                input: None,
                footer: None,
                keys,
                suggestion: None,
                menu: false,
                record: false,
                done: false,
                reload: false,
            } if keys.is_empty() => Output { items, view: None },
            view => Output { items: Vec::new(), view: Some(view) },
        }
    }
}

/// The persistent-mode loop for item plugins over any line reader/writer (testable).
pub fn serve(input: impl std::io::BufRead, output: impl std::io::Write, mut f: impl FnMut(&str) -> Vec<Item>) {
    serve_view(input, output, move |req| View::list(f(&req.query)));
}

/// The persistent-mode loop for view plugins.
pub fn serve_view(input: impl std::io::BufRead, mut output: impl std::io::Write, mut f: impl FnMut(&Request) -> View) {
    for line in input.lines() {
        let Ok(line) = line else { break };
        let Ok(req) = serde_json::from_str::<Request>(&line) else { continue };
        let out = Output::from(f(&req));
        let resp = Response { id: req.id, items: out.items, view: out.view };
        let json = serde_json::to_string(&resp).expect("view serializes");
        if writeln!(output, "{json}").and_then(|()| output.flush()).is_err() {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_style_align_and_status_fall_back() {
        let style: TextStyle = serde_json::from_str("\"shiny\"").unwrap();
        let align: Align = serde_json::from_str("\"center\"").unwrap();
        let status: Status = serde_json::from_str("\"paused\"").unwrap();
        assert_eq!((style, align, status), (TextStyle::Body, Align::Leading, Status::Idle));
    }

    #[test]
    fn round_trips_every_shape() {
        let items = vec![
            Item::new("a").open_url("https://x").symbol("star"),
            Item::new("b").subtitle("s").run("say", ["hi"]),
            Item::new("c").copy("t").score(5),
            Item { icon: Some(Icon::Path { path: "i.png".into() }), ..Item::new("d") },
            Item::new("e").enter("s1").depth(2).markdown(),
            Item::new("f").enter_and_submit("new", "hello"),
        ];
        let json = serde_json::to_string(&Output { items: items.clone(), view: None }).unwrap();
        let back: Output = serde_json::from_str(&json).unwrap();
        assert_eq!(back.items, items);
    }

    #[test]
    fn minimal_json_parses() {
        let out: Output = serde_json::from_str(r#"{"items":[{"title":"x"}]}"#).unwrap();
        assert_eq!(out.items, [Item::new("x")]);
        assert_eq!(out.view, None);
    }

    #[test]
    fn view_round_trips_and_unknown_elements_parse() {
        let view = View::default()
            .above(Node::column(vec![
                Node::bubble(Node::text("hi"), Align::Trailing),
                Node::markdown("**yo**"),
                Node::spinner(Some("Thinking…")),
                Node::Divider,
                Node::row(vec![Node::image("i.png", Align::Leading), Node::text("beside it")]),
                Node::markdown("para").selectable(),
                Node::code("fn main() {}").selectable(),
                Node::quote(Node::styled("quoted", TextStyle::Secondary)),
                Node::styled("oops", TextStyle::Error),
            ]))
            .placeholder("Reply…")
            .refresh_ms(100)
            .busy(true)
            .menu()
            .record()
            .scope("c1");
        let json = serde_json::to_string(&Output::from(view.clone())).unwrap();
        let back: Output = serde_json::from_str(&json).unwrap();
        assert_eq!(back.view, Some(view));

        assert!(json.contains(r#"{"type":"code","text":"fn main() {}","selectable":true}"#), "{json}");
        let future: Node = serde_json::from_str(r#"{"type":"chart","points":[1,2]}"#).unwrap();
        assert_eq!(future, Node::Unknown);
    }

    #[test]
    fn plain_list_view_prints_as_items() {
        let out = Output::from(View::list(vec![Item::new("x")]));
        assert_eq!(serde_json::to_string(&out).unwrap(), r#"{"items":[{"title":"x"}]}"#);
    }

    #[test]
    fn serve_answers_each_request_by_id() {
        let input = "{\"id\":7,\"query\":\"a\"}\nnot json\n{\"id\":8,\"query\":\"b\"}\n";
        let mut out = Vec::new();
        serve(input.as_bytes(), &mut out, |q| vec![Item::new(q.to_uppercase())]);
        let lines: Vec<Response> =
            String::from_utf8(out).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(
            lines,
            [
                Response { id: 7, items: vec![Item::new("A")], view: None },
                Response { id: 8, items: vec![Item::new("B")], view: None },
            ]
        );
    }

    #[test]
    fn serve_view_passes_scope_and_event() {
        let input = "{\"id\":1,\"query\":\"hi\",\"scope\":\"s\",\"event\":\"submit\"}\n{\"id\":2}\n";
        let mut out = Vec::new();
        serve_view(input.as_bytes(), &mut out, |req| {
            View::default().above(Node::text(format!("{:?} {:?} {}", req.event, req.scope, req.query)))
        });
        let lines: Vec<Response> =
            String::from_utf8(out).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(lines[0].view.as_ref().unwrap().above, Some(Node::text("Submit Some(\"s\") hi")));
        assert_eq!(lines[1].view.as_ref().unwrap().above, Some(Node::text("Query None ")));
    }

    #[test]
    fn skips_empty_fields_when_printing() {
        let json = serde_json::to_string(&Item::new("x")).unwrap();
        assert_eq!(json, r#"{"title":"x"}"#);
        let req = serde_json::to_string(&Request { id: 1, query: "q".into(), ..Request::default() }).unwrap();
        assert_eq!(req, r#"{"id":1,"query":"q"}"#);
    }
}
