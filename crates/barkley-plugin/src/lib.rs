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
//! Persistent plugins can also hold conversations: a row with a
//! [`Action::Chat`] action switches the panel into a chat view, which then
//! sends [`ChatRequest`]s (in [`Request::chat`]) and renders the
//! [`ChatState`] that comes back (in [`Response::chat`]). See [`run_chat`].
//!
//! ```no_run
//! use barkley_plugin::{Item, run};
//!
//! fn main() {
//!     run(|query| vec![Item::new(format!("You typed {query}")).copy(query)]);
//! }
//! ```

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Output {
    pub items: Vec<Item>,
}

/// Persistent mode: one line on the plugin's stdin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub id: u64,
    #[serde(default)]
    pub query: String,
    /// Set instead of `query` when the chat view talks to the plugin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat: Option<ChatRequest>,
}

/// Persistent mode: one line on the plugin's stdout, answering [`Request`] `id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Response {
    pub id: u64,
    #[serde(default)]
    pub items: Vec<Item>,
    /// The answer to a [`Request::chat`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat: Option<ChatState>,
}

/// From the chat view: send a message, or (with `send` unset) just ask for
/// the current state. The plugin must answer at once and do slow work in the
/// background; the view polls while [`ChatState::busy`] is true.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatRequest {
    /// Unset: start a new conversation (then `send` is its first message).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send: Option<String>,
}

/// A conversation as the chat view shows it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatState {
    pub session: String,
    pub messages: Vec<ChatMessage>,
    /// A reply is still being written; the view keeps polling.
    #[serde(default)]
    pub busy: bool,
    /// Shown under the messages, e.g. "claude exited".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: Role,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub title: String,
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
    /// Open the chat view on conversation `session` (persistent plugins only).
    /// Without `session`, start a new one whose first message is `message`.
    Chat {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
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

    /// Open conversation `session` in the chat view.
    pub fn open_chat(mut self, session: impl Into<String>) -> Self {
        self.action = Some(Action::Chat { session: Some(session.into()), message: None });
        self
    }

    /// Start a new conversation with `message` as its first message.
    pub fn new_chat(mut self, message: impl Into<String>) -> Self {
        self.action = Some(Action::Chat { session: None, message: Some(message.into()) });
        self
    }
}

/// The query Barkley passed: `argv[1]`, falling back to `$BARKLEY_QUERY`.
pub fn query() -> String {
    std::env::args().nth(1).or_else(|| std::env::var("BARKLEY_QUERY").ok()).unwrap_or_default()
}

/// Print items as the protocol JSON.
pub fn print(items: Vec<Item>) {
    let out = serde_json::to_string(&Output { items }).expect("items serialize");
    println!("{out}");
}

/// Read the query, call `f`, print its items. In persistent mode, keep
/// answering requests from stdin until it closes.
pub fn run(mut f: impl FnMut(&str) -> Vec<Item>) {
    if std::env::var_os("BARKLEY_PERSISTENT").is_some_and(|v| v == "1") {
        serve(std::io::stdin().lock(), std::io::stdout().lock(), f);
    } else {
        print(f(&query()));
    }
}

/// Like [`run`], for a plugin with a chat view: `chat` answers [`ChatRequest`]s.
/// Chat needs persistent mode (`persistent = true`), since conversations live
/// in the plugin process.
pub fn run_chat(mut f: impl FnMut(&str) -> Vec<Item>, chat: impl FnMut(ChatRequest) -> ChatState) {
    if std::env::var_os("BARKLEY_PERSISTENT").is_some_and(|v| v == "1") {
        serve_chat(std::io::stdin().lock(), std::io::stdout().lock(), f, chat);
    } else {
        print(f(&query()));
    }
}

/// The persistent-mode loop over any line reader/writer (testable).
pub fn serve(input: impl std::io::BufRead, output: impl std::io::Write, f: impl FnMut(&str) -> Vec<Item>) {
    serve_chat(input, output, f, |req| ChatState {
        session: req.session.unwrap_or_default(),
        error: Some("this plugin has no chat".into()),
        ..ChatState::default()
    });
}

/// [`serve`] plus chat requests.
pub fn serve_chat(
    input: impl std::io::BufRead,
    mut output: impl std::io::Write,
    mut f: impl FnMut(&str) -> Vec<Item>,
    mut chat: impl FnMut(ChatRequest) -> ChatState,
) {
    for line in input.lines() {
        let Ok(line) = line else { break };
        let Ok(req) = serde_json::from_str::<Request>(&line) else { continue };
        let resp = match req.chat {
            Some(c) => Response { id: req.id, items: Vec::new(), chat: Some(chat(c)) },
            None => Response { id: req.id, items: f(&req.query), chat: None },
        };
        let json = serde_json::to_string(&resp).expect("items serialize");
        if writeln!(output, "{json}").and_then(|()| output.flush()).is_err() {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_every_shape() {
        let items = vec![
            Item::new("a").open_url("https://x").symbol("star"),
            Item::new("b").subtitle("s").run("say", ["hi"]),
            Item::new("c").copy("t").score(5),
            Item { icon: Some(Icon::Path { path: "i.png".into() }), ..Item::new("d") },
        ];
        let json = serde_json::to_string(&Output { items: items.clone() }).unwrap();
        let back: Output = serde_json::from_str(&json).unwrap();
        assert_eq!(back.items, items);
    }

    #[test]
    fn minimal_json_parses() {
        let out: Output = serde_json::from_str(r#"{"items":[{"title":"x"}]}"#).unwrap();
        assert_eq!(out.items, [Item::new("x")]);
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
                Response { id: 7, items: vec![Item::new("A")], chat: None },
                Response { id: 8, items: vec![Item::new("B")], chat: None },
            ]
        );
    }

    #[test]
    fn serve_chat_routes_chat_requests() {
        let input = "{\"id\":1,\"chat\":{\"send\":\"hi\"}}\n{\"id\":2,\"query\":\"q\"}\n";
        let mut out = Vec::new();
        serve_chat(
            input.as_bytes(),
            &mut out,
            |q| vec![Item::new(q)],
            |req| ChatState {
                session: "s1".into(),
                messages: vec![ChatMessage { role: Role::User, text: req.send.unwrap_or_default() }],
                busy: true,
                error: None,
            },
        );
        let lines: Vec<Response> =
            String::from_utf8(out).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        let chat = lines[0].chat.as_ref().unwrap();
        assert_eq!((chat.session.as_str(), chat.messages[0].text.as_str(), chat.busy), ("s1", "hi", true));
        assert_eq!(lines[1].items, [Item::new("q")]);
        assert!(lines[1].chat.is_none());
    }

    #[test]
    fn chat_actions_round_trip() {
        let items = vec![Item::new("a").open_chat("s1"), Item::new("b").new_chat("hello")];
        let json = serde_json::to_string(&Output { items: items.clone() }).unwrap();
        assert!(json.contains(r#""type":"chat","session":"s1""#), "{json}");
        let back: Output = serde_json::from_str(&json).unwrap();
        assert_eq!(back.items, items);
    }

    #[test]
    fn skips_empty_fields_when_printing() {
        let json = serde_json::to_string(&Item::new("x")).unwrap();
        assert_eq!(json, r#"{"title":"x"}"#);
    }
}
