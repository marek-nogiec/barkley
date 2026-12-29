//! Barkley's own settings: `config` lists them, Enter or → on one shows its
//! choices, and a pick is written to config.toml and applied at once.

mod edit;

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use barkley_core::script_plugin::{ScriptPlugin, find_all};
use barkley_core::settings::{ChatSettings, HotkeySettings, PluginSettings, chord_label, config_path, expand_tilde};
use barkley_core::{Icon, Plugin, Settings};
use barkley_plugin::{Event, Item, Node, Request, View};
use toml_edit::Value;

/// This plugin's own folder: it doesn't offer to turn itself off.
const SELF: &str = "config";
/// Typed keywords have no spaces, so this can't be one.
const NO_KEYWORD: &str = " ";

fn main() {
    let ctx = Ctx::from_app();
    barkley_plugin::run_view(|req| ctx.answer(req));
}

struct Ctx {
    config: PathBuf,
    /// Where the bundled plugins are.
    bundled: PathBuf,
    /// Barkley itself, which answers for its login item.
    app: Option<PathBuf>,
    /// Its last answer: asking takes ~40 ms, too long for every keystroke.
    login: Cell<Option<(Instant, bool)>>,
}

/// How long to trust `login`; it can also change in System Settings.
const LOGIN_FRESH: Duration = Duration::from_secs(5);

/// What a page changes in config.toml.
type Changes<'a> = Vec<(Vec<&'a str>, Option<Value>)>;

impl Ctx {
    fn from_app() -> Self {
        // Barkley.app/Contents/Resources/plugins/config/barkley-config
        let exe = std::env::current_exe().and_then(|p| p.canonicalize()).unwrap_or_default();
        let bundled = exe.ancestors().nth(2).map(Path::to_path_buf).unwrap_or_default();
        let app = exe.ancestors().nth(4).map(|c| c.join("MacOS/Barkley")).filter(|p| p.is_file());
        Self { config: config_path(), bundled, app, login: Cell::new(None) }
    }

    fn answer(&self, req: &Request) -> View {
        let (settings, broken) = Settings::load_or_create(&self.config);
        if let Some(e) = broken {
            let open = open_config(&self.config).subtitle("Fix it there, then reload from the menu-bar icon");
            return menu(vec![error("Barkley can't read its config", &e), open]);
        }
        let query = req.query.trim();
        let Some(scope) = req.scope.as_deref() else { return menu(filter(self.settings_list(&settings), query)) };
        // A picked row or pressed shortcut; what was typed is only a filter.
        let picked = match req.event {
            Event::Submit => Some(req.query.as_str()),
            Event::Key => req.key.as_deref(),
            _ => None,
        };
        match picked.map(|value| self.change(&settings, scope, value)) {
            Some(Ok(())) => View::saved(),
            Some(Err(e)) => {
                let mut view = self.page(&settings, scope, "");
                if let Some(Node::List { items }) = &mut view.below {
                    items.insert(0, error("Not changed", &e));
                }
                view
            }
            None => self.page(&settings, scope, query),
        }
    }

    /// `config `: every setting with its value.
    fn settings_list(&self, s: &Settings) -> Vec<Item> {
        let plugins = self.plugins(s);
        let default = match s.default_plugin.as_str() {
            "" => "None".to_string(),
            k => match plugins.iter().find(|p| p.enabled && p.plugin.keyword() == Some(k)) {
                Some(p) => p.plugin.name().to_string(),
                None => format!("{k} (not found)"),
            },
        };
        let chord = if s.hotkey.chord.trim().is_empty() { "Off".into() } else { chord_label(&s.hotkey.chord) };
        let off = plugins.iter().filter(|p| !p.enabled).count();
        let row = |title: &str, about: &str, symbol: &str, scope: &str, value: String| {
            with_value(Item::new(title).subtitle(about).symbol(symbol).enter(scope), value)
        };
        let c = &s.chat;
        let mut items = vec![
            row("Default plugin", "The panel opens in it", "star", "default-plugin", default),
            row("Hotkey", "Opens and hides Barkley", "keyboard", "hotkey", chord),
            row(
                "Double-tap ⌘",
                "Opens and hides Barkley; needs Accessibility",
                "command",
                "double-cmd",
                on_off(s.hotkey.double_cmd),
            ),
        ];
        if let Some(on) = self.login_item("status") {
            items.push(row("Launch at Login", "Start Barkley when you log in", "power", "login", on_off(on)));
        }
        let general = items.len();
        items.extend([
            row("Reply font", "Text of the replies in chats", "textformat", "font", or(&c.font, "New York")),
            row("Text weight", "Of the replies", "textformat.size", "weight", c.weight.to_string()),
            row("Bold weight", "Of bold text in replies", "bold", "bold_weight", c.bold_weight.to_string()),
            row("Text opacity", "Of the replies", "circle.lefthalf.filled", "text_opacity", percent(c.text_opacity)),
            row(
                "Glass opacity",
                "How solid a chat's glass is",
                "square.on.square",
                "glass_opacity",
                percent(c.glass_opacity),
            ),
            row(
                "Glass colour",
                "Tint of a chat's glass",
                "paintpalette",
                "glass_color",
                or(&c.glass_color, "Automatic"),
            ),
        ]);
        let chat = items.len();
        items.extend([
            row(
                "Plugins",
                "Turn them on or off, change their keywords and what reopening does",
                "puzzlepiece.extension",
                "plugins",
                if off == 0 { "All on".into() } else { format!("{off} off") },
            ),
            row("Plugins folder", &s.plugins.dir, "folder", "plugins-dir", String::new()),
            open_config(&self.config).subtitle("For everything else, like a plugin's env"),
        ]);
        items[general..chat].iter_mut().for_each(|i| i.group = Some("Chats".into()));
        items[chat..].iter_mut().for_each(|i| i.group = Some("Plugins and files".into()));
        items[..general].iter_mut().for_each(|i| i.group = Some("Barkley".into()));
        items
    }

    /// One setting's choices, filtered by `query` (or offering it as the value).
    fn page(&self, s: &Settings, scope: &str, query: &str) -> View {
        let c = &s.chat;
        let choices = |rows: Vec<Item>, hint: &str| menu(filter(rows, query)).placeholder(hint);
        let toggle = |on: bool, about_on: &str, about_off: &str| {
            choices(
                vec![
                    choice(scope, "On", "on", on).subtitle(about_on),
                    choice(scope, "Off", "off", !on).subtitle(about_off),
                ],
                "On or off",
            )
        };
        match scope {
            "default-plugin" => {
                let none = choice(scope, "None", "", s.default_plugin.is_empty())
                    .subtitle("Open in plain search")
                    .symbol("magnifyingglass");
                let plugins = self.plugins(s).into_iter().filter(|p| p.enabled).filter_map(|p| {
                    let k = p.plugin.keyword()?.to_string();
                    let row = choice(scope, p.plugin.name(), &k, s.default_plugin == k).subtitle(p.about());
                    Some(p.with_icon(row))
                });
                choices(std::iter::once(none).chain(plugins).collect(), "Which plugin?")
            }
            "hotkey" => {
                let default = HotkeySettings::default().chord;
                let off = match s.hotkey.double_cmd {
                    true => "Double-tapping ⌘ still opens Barkley",
                    false => "Then only the menu-bar icon opens Barkley",
                };
                let mut rows =
                    vec![choice(scope, "Off", "", s.hotkey.chord.trim().is_empty()).subtitle(off).symbol("nosign")];
                if s.hotkey.chord != default {
                    let row = choice(scope, &chord_label(&default), &default, false);
                    rows.insert(0, row.subtitle("Back to the default").symbol("arrow.uturn.backward"));
                }
                let now = chord_label(&s.hotkey.chord);
                let footer = if now.is_empty() { "Off now".into() } else { format!("Now {now}") };
                menu(rows).placeholder("Press the new shortcut…").footer(footer).record()
            }
            "double-cmd" => toggle(s.hotkey.double_cmd, "Needs Accessibility permission", "Use the hotkey instead"),
            "login" => toggle(self.login_item("status") == Some(true), "Start when you log in", "Start it yourself"),
            "font" => {
                let default = choice(scope, "New York", "", matches!(c.font.trim(), "" | "New York"));
                let fonts = fonts().iter().filter(|f| *f != "New York").map(|f| choice(scope, f, f, *f == c.font));
                choices(std::iter::once(default.subtitle("Default")).chain(fonts).collect(), "Which font?")
            }
            "weight" | "bold_weight" => {
                let d = ChatSettings::default();
                let (now, default) =
                    if scope == "weight" { (c.weight, d.weight) } else { (c.bold_weight, d.bold_weight) };
                let names = ["Thin", "Extra light", "Light", "Regular", "Medium", "Semibold", "Bold", "Heavy", "Black"];
                let rows = names.iter().zip(1u16..).map(|(name, i)| {
                    let w = i * 100;
                    let about = if w == default { format!("{name} · default") } else { name.to_string() };
                    choice(scope, &w.to_string(), &w.to_string(), w == now).subtitle(about)
                });
                let typed = weight(query).ok().map(|w| (w.to_string(), w == now));
                with_typed(scope, rows.collect(), query, typed, "Pick, or type 100–900")
            }
            "text_opacity" | "glass_opacity" => {
                let d = ChatSettings::default();
                let (now, default) = if scope == "text_opacity" {
                    (c.text_opacity, d.text_opacity)
                } else {
                    (c.glass_opacity, d.glass_opacity)
                };
                let mut steps: Vec<f64> = (1..=10).rev().map(|i| f64::from(i) / 10.0).collect();
                if !steps.contains(&default) {
                    steps.push(default);
                    steps.sort_by(|a, b| b.total_cmp(a));
                }
                let rows = steps.into_iter().map(|v| {
                    let row = choice(scope, &percent(v), &percent(v), percent(v) == percent(now));
                    if v == default { row.subtitle("Default") } else { row }
                });
                let typed = opacity(query).ok().map(|v| (percent(v), percent(v) == percent(now)));
                with_typed(scope, rows.collect(), query, typed, "Pick, or type 0–100")
            }
            "glass_color" => {
                let presets = [
                    ("Automatic", "", "Charcoal in dark mode, light in light mode"),
                    ("Navy", "#1b2436", "#1b2436"),
                    ("Forest", "#1c2b22", "#1c2b22"),
                    ("Plum", "#2c1f30", "#2c1f30"),
                    ("Espresso", "#2e2520", "#2e2520"),
                    ("Black", "#000000", "#000000"),
                ];
                let rows = presets.map(|(name, v, about)| {
                    choice(scope, name, v, c.glass_color.eq_ignore_ascii_case(v)).subtitle(about)
                });
                let typed = color(query).ok().filter(|v| !v.is_empty());
                let typed = typed.map(|v| (v.clone(), v == c.glass_color));
                with_typed(scope, rows.to_vec(), query, typed, "Pick, or type #rrggbb")
            }
            "plugins" => {
                let rows = self.plugins(s).into_iter().filter(|p| p.id != SELF).map(|p| {
                    let row = Item::new(p.plugin.name()).subtitle(p.about()).enter(format!("plugin:{}", p.id));
                    p.with_icon(with_value(row, on_off(p.enabled)))
                });
                choices(rows.collect(), "Which plugin?")
            }
            "plugins-dir" => {
                let default = PluginSettings::default().dir;
                let now = s.plugins.dir == default;
                let rows = vec![choice(scope, "Default", &default, now).subtitle(&default).symbol("folder")];
                let typed = folder(query).ok().map(|d| (d.clone(), d == s.plugins.dir));
                with_typed(scope, rows, query, typed, "Type a folder, like ~/dotfiles/barkley")
            }
            _ => self.plugin_page(s, scope, query),
        }
    }

    /// `plugin:<id>`, and under it `plugin:<id>:enabled`, `:keyword`, `:restore`.
    fn plugin_page(&self, s: &Settings, scope: &str, query: &str) -> View {
        let mut parts = scope.splitn(3, ':').skip(1);
        let (id, setting) = (parts.next().unwrap_or_default(), parts.next());
        let Some(p) = self.plugins(s).into_iter().find(|p| p.id == id) else {
            return menu(vec![error("No such plugin", scope)]);
        };
        let keyword = p.plugin.keyword().unwrap_or_default().to_string();
        match setting {
            None => {
                let row = |title: &str, about: &str, symbol: &str, key: &str, value: String| {
                    let row = Item::new(title).subtitle(about).symbol(symbol).enter(format!("{scope}:{key}"));
                    with_value(row, value)
                };
                let rows = vec![
                    row("Enabled", "Off leaves it out of Barkley", "power", "enabled", on_off(p.enabled)),
                    row(
                        "Keyword",
                        "What you type to use it",
                        "character.cursor.ibeam",
                        "keyword",
                        or(&keyword, "None"),
                    ),
                    row(
                        "Pick up where you left off",
                        "Reopening the panel returns to where you were in it",
                        "arrow.uturn.backward",
                        "restore",
                        on_off(p.plugin.restore()),
                    ),
                ];
                menu(filter(rows, query)).placeholder(p.plugin.name())
            }
            Some("enabled") => menu(filter(on_off_rows(scope, p.enabled), query)).placeholder("On or off"),
            Some("restore") => menu(filter(on_off_rows(scope, p.plugin.restore()), query)).placeholder("On or off"),
            Some(_) => {
                let default = p.default_keyword.clone().unwrap_or_default();
                let mut rows = vec![
                    choice(scope, &or(&default, "None"), "", keyword == default)
                        .subtitle("The plugin's own")
                        .symbol("arrow.uturn.backward"),
                ];
                // Without a keyword, any other plugin would answer every search.
                if p.plugin.is_fallback() && !default.is_empty() {
                    let row = choice(scope, "None", NO_KEYWORD, keyword.is_empty());
                    rows.push(row.subtitle("Only when nothing else matches a search").symbol("nosign"));
                }
                if query.is_empty() {
                    return menu(rows).placeholder("Type a new keyword");
                }
                menu(match self.free_keyword(s, id, query) {
                    Ok(()) => vec![
                        choice(scope, query, query, query == keyword).subtitle(format!("Type “{query} ” to use it")),
                    ],
                    Err(e) => vec![Item::new(e).symbol("nosign")],
                })
            }
        }
    }

    /// Check `value` for the setting on page `scope`, and store it.
    fn change(&self, s: &Settings, scope: &str, value: &str) -> Result<(), String> {
        let value = if value == NO_KEYWORD { value } else { value.trim() };
        let on = || match value {
            "on" => Ok(true),
            "off" => Ok(false),
            _ => Err(format!("“{value}” isn't on or off")),
        };
        let changes: Changes = match scope {
            "default-plugin" => {
                let known = |k: &str| self.plugins(s).iter().any(|p| p.enabled && p.plugin.keyword() == Some(k));
                if !value.is_empty() && !known(value) {
                    return Err(format!("No plugin has the keyword “{value}”"));
                }
                vec![(vec!["default_plugin"], Some(value.into()))]
            }
            "hotkey" => vec![(vec!["hotkey", "chord"], Some(value.into()))],
            "double-cmd" => vec![(vec!["hotkey", "double_cmd"], Some(on()?.into()))],
            "login" => {
                let on = on()?;
                return match self.login_item(if on { "on" } else { "off" }) {
                    Some(now) if now == on => Ok(()),
                    _ => Err("macOS wants you to allow it in System Settings → Login Items".into()),
                };
            }
            "font" => {
                if !value.is_empty() && !fonts().iter().any(|f| f == value) {
                    return Err(format!("“{value}” isn't installed"));
                }
                vec![(vec!["chat", "font"], Some(value.into()))]
            }
            "weight" | "bold_weight" => vec![(vec!["chat", scope], Some(i64::from(weight(value)?).into()))],
            "text_opacity" | "glass_opacity" => vec![(vec!["chat", scope], Some(opacity(value)?.into()))],
            "glass_color" => vec![(vec!["chat", scope], Some(color(value)?.into()))],
            "plugins-dir" => {
                let dir = if value == PluginSettings::default().dir { value.into() } else { folder(value)? };
                vec![(vec!["plugins", "dir"], Some(dir.into()))]
            }
            _ => {
                let mut parts = scope.splitn(3, ':').skip(1);
                let (Some(id), Some(setting)) = (parts.next(), parts.next()) else {
                    return Err(format!("There's nothing to set on “{scope}”"));
                };
                let key = vec!["plugin", id, setting];
                if setting != "keyword" {
                    vec![(key, Some(on()?.into()))]
                } else {
                    let plugins = self.plugins(s);
                    let p = plugins.iter().find(|p| p.id == id).ok_or("No such plugin")?;
                    let new = match value {
                        "" => p.default_keyword.clone().unwrap_or_default(),
                        NO_KEYWORD => String::new(),
                        k => k.to_string(),
                    };
                    if !new.is_empty() {
                        self.free_keyword(s, id, &new)?;
                    }
                    let mut changes = vec![(key, (!value.is_empty()).then(|| new.as_str().into()))];
                    // The default plugin is stored by keyword; keep it the same plugin.
                    if !s.default_plugin.is_empty() && p.plugin.keyword() == Some(&s.default_plugin) {
                        changes.push((vec!["default_plugin"], Some(new.as_str().into())));
                    }
                    changes
                }
            }
        };
        edit::save(&self.config, changes)
    }

    /// Whether plugin `id` can have `keyword`, or why not.
    fn free_keyword(&self, s: &Settings, id: &str, keyword: &str) -> Result<(), String> {
        if keyword.contains(char::is_whitespace) {
            return Err("A keyword is one word".into());
        }
        match self.plugins(s).iter().find(|p| p.id != id && p.enabled && p.plugin.keyword() == Some(keyword)) {
            Some(p) => Err(format!("“{keyword}” is taken by {}", p.plugin.name())),
            None => Ok(()),
        }
    }

    /// Every installed plugin as configured, also the ones turned off, by name.
    fn plugins(&self, s: &Settings) -> Vec<Installed> {
        let found = find_all(&[self.bundled.clone(), s.plugins_dir()]);
        let mut plugins: Vec<Installed> = found
            .into_iter()
            .filter_map(|(id, dir)| {
                let mut plugin = ScriptPlugin::load(&dir).ok()?;
                let default_keyword = plugin.keyword().map(str::to_string);
                let o = s.plugin.get(&id);
                if let Some(o) = o {
                    plugin.apply(o);
                }
                Some(Installed { id, plugin, default_keyword, enabled: o.and_then(|o| o.enabled) != Some(false) })
            })
            .collect();
        plugins.sort_by_key(|p| p.plugin.name().to_lowercase());
        plugins
    }

    /// Ask Barkley for (`status`) or change (`on`, `off`) its login item; `None`
    /// if it can't say.
    fn login_item(&self, what: &str) -> Option<bool> {
        if let Some((_, on)) = self.login.get().filter(|(at, _)| what == "status" && at.elapsed() < LOGIN_FRESH) {
            return Some(on);
        }
        let out = Command::new(self.app.as_ref()?).args(["--login-item", what]).output().ok()?;
        let on = match String::from_utf8_lossy(&out.stdout).trim() {
            "on" => Some(true),
            "off" => Some(false),
            _ => None,
        };
        self.login.set(on.map(|on| (Instant::now(), on)));
        on
    }
}

struct Installed {
    /// Its folder's name, which config.toml uses.
    id: String,
    plugin: ScriptPlugin,
    /// Its manifest's.
    default_keyword: Option<String>,
    enabled: bool,
}

impl Installed {
    fn about(&self) -> String {
        let parts = [self.plugin.keyword(), self.plugin.description()];
        parts.into_iter().flatten().collect::<Vec<_>>().join(" · ")
    }

    fn with_icon(&self, row: Item) -> Item {
        match self.plugin.icon() {
            Some(Icon::Symbol(s)) => row.symbol(s),
            Some(Icon::File(path)) => row.image(path.to_string_lossy()),
            None => row.symbol("puzzlepiece.extension"),
        }
    }
}

fn menu(items: Vec<Item>) -> View {
    View::list(items).menu()
}

/// A row that sets page `scope` to `value`.
fn choice(scope: &str, title: &str, value: &str, current: bool) -> Item {
    let row = Item::new(title).enter_and_submit(scope, value);
    if current { with_value(row, "Current".into()) } else { row.verb("Use") }
}

/// `value` at the row's right edge, also while it's selected (where the verb
/// takes the tag's place).
fn with_value(row: Item, value: String) -> Item {
    if value.is_empty() { row.verb("Change") } else { row.verb(value.clone()).tag(value) }
}

fn on_off_rows(scope: &str, on: bool) -> Vec<Item> {
    vec![choice(scope, "On", "on", on), choice(scope, "Off", "off", !on)]
}

/// The rows matching `query`, after what's typed itself if that's a valid value
/// (`typed`: how it's stored, and whether it's the current one).
fn with_typed(scope: &str, rows: Vec<Item>, query: &str, typed: Option<(String, bool)>, hint: &str) -> View {
    let mut rows = filter(rows, query);
    if let Some((value, current)) = typed.filter(|(v, _)| !query.is_empty() && !rows.iter().any(|r| r.title == *v)) {
        rows.insert(0, choice(scope, &value, &value, current).subtitle("What you typed"));
    }
    menu(rows).placeholder(hint)
}

/// Rows with every typed word in their title, subtitle or value.
fn filter(rows: Vec<Item>, query: &str) -> Vec<Item> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let matches = |i: &Item| {
        let text = format!("{} {} {}", i.title, i.subtitle, i.tag.as_deref().unwrap_or("")).to_lowercase();
        words.iter().all(|w| text.contains(w))
    };
    rows.into_iter().filter(matches).collect()
}

fn error(title: &str, detail: &str) -> Item {
    Item::new(title).subtitle(detail).symbol("exclamationmark.triangle.fill")
}

fn open_config(path: &Path) -> Item {
    let path = path.to_string_lossy();
    Item::new("Open config file").symbol("doc.text").run("/usr/bin/open", ["-t", &path]).verb("Open")
}

fn on_off(on: bool) -> String {
    if on { "On" } else { "Off" }.into()
}

fn or(value: &str, empty: &str) -> String {
    if value.trim().is_empty() { empty } else { value }.into()
}

fn percent(v: f64) -> String {
    format!("{}%", (v * 100.0).round())
}

fn weight(text: &str) -> Result<u16, String> {
    text.parse().ok().filter(|w| (100..=900).contains(w)).ok_or_else(|| "A weight is 100 to 900".into())
}

/// `54` or `54%` → 0.54.
fn opacity(text: &str) -> Result<f64, String> {
    let n: Option<u8> = text.trim_end_matches('%').trim().parse().ok();
    n.filter(|n| *n <= 100).map(|n| f64::from(n) / 100.0).ok_or_else(|| "An opacity is 0 to 100%".into())
}

/// `1B2436` or `#1b2436` → `#1b2436`; empty stays empty (automatic).
fn color(text: &str) -> Result<String, String> {
    if text.is_empty() {
        return Ok(String::new());
    }
    let hex = format!("#{}", text.trim_start_matches('#').to_lowercase());
    let valid = ChatSettings { glass_color: hex.clone(), ..Default::default() }.glass_rgb().is_some();
    valid.then_some(hex).ok_or_else(|| "A colour is #rrggbb".into())
}

fn folder(text: &str) -> Result<String, String> {
    let path = expand_tilde(text);
    (path.is_absolute() && path.is_dir()).then(|| text.to_string()).ok_or_else(|| format!("No folder at “{text}”"))
}

/// Installed font families, sorted.
fn fonts() -> &'static [String] {
    use objc2::rc::Retained;
    use objc2_foundation::{NSArray, NSString};

    #[link(name = "CoreText", kind = "framework")]
    unsafe extern "C" {
        fn CTFontManagerCopyAvailableFontFamilyNames() -> *mut NSArray<NSString>;
    }
    static FONTS: OnceLock<Vec<String>> = OnceLock::new();
    FONTS.get_or_init(|| {
        // SAFETY: returns a CFArray of CFStrings we own, toll-free bridged to NSArray.
        let names = unsafe { Retained::from_raw(CTFontManagerCopyAvailableFontFamilyNames()) };
        let mut names: Vec<String> = names.iter().flat_map(|a| a.iter()).map(|n| n.to_string()).collect();
        names.retain(|n| !n.starts_with('.')); // the system's private ones
        names.sort_by_key(|n| n.to_lowercase());
        names
    })
}

#[cfg(test)]
mod tests;
