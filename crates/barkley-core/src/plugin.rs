/// A parsed user query.
///
/// `keyword` is the first whitespace-delimited word when the query contains a
/// space after it (`"g rust"` → keyword `g`, args `rust`). A single word with
/// no trailing space has no keyword: the user may still be typing it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Query {
    pub raw: String,
    pub keyword: Option<String>,
    pub args: String,
}

impl Query {
    pub fn parse(raw: &str) -> Self {
        let trimmed = raw.trim_start();
        let (keyword, args) = match trimmed.split_once(' ') {
            Some((kw, rest)) if !kw.is_empty() => (Some(kw.to_string()), rest.trim().to_string()),
            _ => (None, trimmed.trim().to_string()),
        };
        Self { raw: raw.to_string(), keyword, args }
    }

    /// The whole query, trimmed, regardless of keyword split.
    pub fn text(&self) -> &str {
        self.raw.trim()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    OpenUrl(String),
    Copy(String),
    Run {
        cmd: String,
        args: Vec<String>,
    },
    /// Hand the input to plugin `plugin` (its id) under `scope`; with
    /// `submit`, send that text straight away.
    Enter {
        plugin: String,
        scope: String,
        submit: Option<String>,
    },
    /// Pin the input to the plugin with this keyword (the app's own plugin
    /// list; plugins can't send it).
    Pin(String),
    Nothing,
}

/// Row icon. Kept UI-agnostic: the app turns it into an image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Icon {
    /// SF Symbol name, e.g. `"headphones"`.
    Symbol(String),
    /// Absolute path to an image file.
    File(std::path::PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub title: String,
    pub subtitle: String,
    pub score: u32,
    pub action: Action,
    pub icon: Option<Icon>,
    /// Overrides the default action label ("Open", "Copy", "Run").
    pub verb: Option<String>,
    /// Short status at the row's right edge, e.g. "Current".
    pub tag: Option<String>,
    /// Rows with the same group sit together under a header with this name.
    pub group: Option<String>,
    /// A status dot (see [`Status`]).
    pub status: Option<Status>,
    /// Drawn as its group's header, yet selectable; first in its group.
    pub header: bool,
    /// Nesting in a tree of rows; 0 = top level.
    pub depth: u32,
    /// The subtitle has inline markup.
    pub markdown: bool,
    /// Rendered as an error row (e.g. a script plugin failed).
    pub is_error: bool,
}

impl Item {
    pub fn new(title: impl Into<String>, subtitle: impl Into<String>, action: Action) -> Self {
        Self {
            title: title.into(),
            subtitle: subtitle.into(),
            score: 0,
            action,
            icon: None,
            verb: None,
            tag: None,
            group: None,
            status: None,
            header: false,
            depth: 0,
            markdown: false,
            is_error: false,
        }
    }

    pub fn with_score(mut self, score: u32) -> Self {
        self.score = score;
        self
    }

    pub fn with_symbol(mut self, name: &str) -> Self {
        self.icon = Some(Icon::Symbol(name.into()));
        self
    }

    pub fn error(title: impl Into<String>, subtitle: impl Into<String>) -> Self {
        Self {
            is_error: true,
            ..Self::new(title, subtitle, Action::Nothing).with_symbol("exclamationmark.triangle.fill")
        }
    }
}

/// A part of a plugin with its own trigger, from `[[modes]]` in its manifest:
/// its keyword and a space, typed while the input is pinned to the plugin (or
/// to the mode around it), puts the input in it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct Mode {
    pub keyword: String,
    /// Shown as a pill.
    pub name: String,
    /// Modes inside this one.
    #[serde(default)]
    pub modes: Vec<Mode>,
}

impl Mode {
    /// The modes that can be entered from `path` (keywords, outermost first).
    pub fn inside<'a>(modes: &'a [Mode], path: &[String]) -> &'a [Mode] {
        path.iter().fold(modes, |at, k| at.iter().find(|m| m.keyword == *k).map_or(&[], |m| &m.modes))
    }

    /// The mode `text` enters (a keyword, then a space), and what follows.
    pub fn typed<'a, 't>(modes: &'a [Mode], text: &'t str) -> Option<(&'a Mode, &'t str)> {
        let (word, rest) = text.trim_start().split_once(' ')?;
        Some((modes.iter().find(|m| m.keyword == word)?, rest.trim_start()))
    }
}

pub trait Plugin: Send + Sync {
    fn id(&self) -> &str;
    /// Display name, e.g. for the pill when the input is pinned to this plugin.
    fn name(&self) -> &str {
        self.id()
    }
    /// `Some("g")` = only consulted when the query starts with `"g "`.
    fn keyword(&self) -> Option<&str>;
    /// Consulted only when no other plugin produced results.
    fn is_fallback(&self) -> bool {
        false
    }
    /// Its icon in the plugin list.
    fn icon(&self) -> Option<Icon> {
        None
    }
    /// One line on what it does, for the plugin list.
    fn description(&self) -> Option<&str> {
        None
    }
    /// Reopening the panel returns to where you were in it.
    fn restore(&self) -> bool {
        false
    }
    /// Its parts with their own trigger.
    fn modes(&self) -> &[Mode] {
        &[]
    }
    /// The most rows a search by its keyword shows.
    fn max_results(&self) -> usize {
        crate::dispatch::MAX_RESULTS
    }
    /// Answer one request with a view. Must return quickly; slow work goes in
    /// the background and shows up through `refresh_ms`.
    fn view(&self, req: &ViewRequest) -> View;

    /// The rows for a search, with the keyword stripped when it routed here.
    fn query(&self, q: &Query) -> Vec<Item> {
        let arg = if q.keyword.is_some() && q.keyword.as_deref() == self.keyword() { &q.args } else { q.text() };
        self.view(&ViewRequest::query(arg)).into_items()
    }
}

pub use barkley_plugin::{Align, Event, Status, TextStyle};

/// What the app asks a plugin: the input text, the scope it belongs to, and why.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ViewRequest {
    pub query: String,
    /// The [`Mode`]s the input is in (keywords), outermost first.
    pub modes: Vec<String>,
    pub scope: Option<String>,
    pub event: Event,
    /// Dropped files (absolute paths), sent with a submit.
    pub files: Vec<String>,
    /// With `Event::Key`: which key.
    pub key: Option<String>,
}

impl ViewRequest {
    pub fn query(text: &str) -> Self {
        Self { query: text.to_string(), ..Self::default() }
    }
}

/// Everything around the input; see `barkley_plugin::View`. Icons are resolved
/// and actions know their plugin.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct View {
    pub above: Option<Node>,
    pub below: Option<Node>,
    pub placeholder: Option<String>,
    pub refresh_ms: Option<u64>,
    pub busy: bool,
    pub scope: Option<String>,
    /// ↑ in the empty input sends `Event::Recall`.
    pub recall: bool,
    /// Replaces the input's text.
    pub input: Option<String>,
    /// A small line under the input.
    pub footer: Option<String>,
    /// Keys the plugin handles (sent as `Event::Key`).
    pub keys: Vec<String>,
    /// A proposed next message (Tab or → takes it).
    pub suggestion: Option<String>,
    /// Enter runs the selected row, also in a scope.
    pub menu: bool,
    /// The next shortcut pressed goes to the plugin.
    pub record: bool,
    /// Step back out of the scope instead of showing this.
    pub done: bool,
    /// config.toml changed.
    pub reload: bool,
}

/// One element; see `barkley_plugin::Node`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    List(Vec<Item>),
    Column { children: Vec<Node>, gap: u32 },
    Row { children: Vec<Node>, gap: u32 },
    Text { text: String, style: TextStyle, align: Align, markdown: bool, selectable: bool },
    Code { text: String, selectable: bool },
    Bubble { child: Box<Node>, align: Align },
    Quote { child: Box<Node> },
    Image { path: String, width: Option<u32>, align: Align },
    Spinner { label: Option<String> },
    Divider,
    Unknown,
}

impl View {
    pub fn list(items: Vec<Item>) -> Self {
        Self { below: Some(Node::List(items)), ..Self::default() }
    }

    pub fn error(title: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::list(vec![Item::error(title, detail)])
    }

    /// The selectable rows: a list that is the whole `below` region.
    pub fn items(&self) -> &[Item] {
        match &self.below {
            Some(Node::List(items)) => items,
            _ => &[],
        }
    }

    pub fn items_mut(&mut self) -> Option<&mut Vec<Item>> {
        match &mut self.below {
            Some(Node::List(items)) => Some(items),
            _ => None,
        }
    }

    pub fn into_items(self) -> Vec<Item> {
        match self.below {
            Some(Node::List(items)) => items,
            _ => Vec::new(),
        }
    }

    /// Nothing to show (so fallbacks may run).
    pub fn is_empty(&self) -> bool {
        self.above.is_none()
            && self.items().is_empty()
            && !matches!(self.below, Some(ref n) if !matches!(n, Node::List(_)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_nest_and_need_a_space() {
        let mode = |k: &str, modes| Mode { keyword: k.into(), name: k.to_uppercase(), modes };
        let modes = [mode("h", vec![mode("s", vec![])]), mode("i", vec![])];
        assert_eq!(Mode::typed(&modes, "h").map(|m| m.1), None);
        assert_eq!(Mode::typed(&modes, "h axe").map(|(m, rest)| (m.name.as_str(), rest)), Some(("H", "axe")));
        assert!(Mode::typed(&modes, "s ").is_none(), "only inside h");
        assert!(Mode::typed(Mode::inside(&modes, &["h".into()]), "s ").is_some());
        assert!(Mode::inside(&modes, &["i".into()]).is_empty() && Mode::inside(&modes, &["x".into()]).is_empty());
    }

    #[test]
    fn parses_keyword_and_args() {
        let q = Query::parse("g rust lang");
        assert_eq!(q.keyword.as_deref(), Some("g"));
        assert_eq!(q.args, "rust lang");
    }

    #[test]
    fn single_word_has_no_keyword() {
        let q = Query::parse("rust");
        assert_eq!(q.keyword, None);
        assert_eq!(q.args, "rust");
    }

    #[test]
    fn keyword_with_trailing_space_and_empty_args() {
        let q = Query::parse("g ");
        assert_eq!(q.keyword.as_deref(), Some("g"));
        assert_eq!(q.args, "");
    }

    #[test]
    fn leading_whitespace_is_ignored() {
        let q = Query::parse("   echo  hi  ");
        assert_eq!(q.keyword.as_deref(), Some("echo"));
        assert_eq!(q.args, "hi");
        assert_eq!(q.text(), "echo  hi");
    }

    #[test]
    fn empty_query() {
        let q = Query::parse("");
        assert_eq!(q.keyword, None);
        assert_eq!(q.args, "");
    }
}
