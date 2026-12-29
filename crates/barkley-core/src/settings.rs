use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const DEFAULT_CONFIG: &str = r##"# Barkley config. Change it in Barkley (type "config "), or here and then
# menu-bar icon → Reload Config & Plugins.

# Keyword of a plugin the panel opens in, e.g. "h". ⌫ or ← on an empty input
# leaves it for plain search. "" opens plain search.
default_plugin = ""

[hotkey]
# Double-tap Command to toggle the panel. Needs Accessibility permission.
double_cmd = true
# Chord fallback, works without any permission. Set to "" to disable.
chord = "alt+space"

[chat]
# How chats look. Leave a line out (or commented) for the default.
# font = "New York"         # reply font family, e.g. "Charter", "Avenir Next"; "" = New York
# weight = 400              # text weight, 100 (thin) to 900 (black); fonts without it use the closest
# bold_weight = 700         # **bold** text
# text_opacity = 0.54       # 0–1; the glass brightens text, so 0.54 reads as 85% of full
# glass_opacity = 0.9       # how solid a chat's glass is, 0 (clear) to 1 (solid)
# glass_color = ""          # glass tint as "#rrggbb"; "" = charcoal in dark mode, light in light mode

[plugins]
# Your own plugins. A folder here with the same name as a bundled plugin replaces it.
dir = "~/Library/Application Support/Barkley/plugins"

# Per-plugin overrides, keyed by plugin folder name (bundled or yours):
#
# [plugin.web-search]
# keyword = "s"                 # "" removes the keyword
# env = { BARKLEY_SEARCH_URL = "https://duckduckgo.com/?q={query}", BARKLEY_SEARCH_NAME = "DuckDuckGo" }
#
# [plugin.audio]
# enabled = false
#
# [plugin.claude]
# restore = false               # true: reopening the panel returns to where you were in it
"##;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Keyword of the plugin the panel opens pinned to; empty: plain search.
    pub default_plugin: String,
    pub hotkey: HotkeySettings,
    pub chat: ChatSettings,
    pub plugins: PluginSettings,
    /// `[plugin.<folder-name>]` sections.
    pub plugin: BTreeMap<String, PluginOverride>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HotkeySettings {
    pub double_cmd: bool,
    pub chord: String,
}

/// Overrides for one plugin's manifest.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PluginOverride {
    pub keyword: Option<String>,
    pub enabled: Option<bool>,
    /// Reopening the panel returns to where you were in this plugin.
    pub restore: Option<bool>,
    /// Merged over the manifest's `[env]`.
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PluginSettings {
    pub dir: String,
}

/// `[chat]`: how chats look.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChatSettings {
    /// Reply font family; "" or "New York": the system serif.
    pub font: String,
    /// 100–900, as in CSS.
    pub weight: u16,
    pub bold_weight: u16,
    /// Reply text opacity, 0–1.
    pub text_opacity: f64,
    /// Chat glass tint opacity, 0–1.
    pub glass_opacity: f64,
    /// Glass tint "#rrggbb"; "": the built-in charcoal / light.
    pub glass_color: String,
}

impl Default for ChatSettings {
    fn default() -> Self {
        Self {
            font: String::new(),
            weight: 400,
            bold_weight: 700,
            text_opacity: 0.54,
            glass_opacity: 0.9,
            glass_color: String::new(),
        }
    }
}

impl ChatSettings {
    /// `glass_color` as 0–1 RGB, if it's a valid "#rrggbb".
    pub fn glass_rgb(&self) -> Option<(f64, f64, f64)> {
        let hex = self.glass_color.trim().strip_prefix('#')?;
        if hex.len() != 6 || !hex.is_ascii() {
            return None;
        }
        let part = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok().map(|v| f64::from(v) / 255.0);
        Some((part(0)?, part(2)?, part(4)?))
    }
}

impl Default for HotkeySettings {
    fn default() -> Self {
        Self { double_cmd: true, chord: "alt+space".into() }
    }
}

impl Default for PluginSettings {
    fn default() -> Self {
        Self { dir: "~/Library/Application Support/Barkley/plugins".into() }
    }
}

impl Settings {
    pub fn parse(src: &str) -> Result<Self, toml::de::Error> {
        toml::from_str(src)
    }

    /// Load from `path`, writing the default config there first if it doesn't exist.
    /// A malformed file yields defaults plus the error message, so the app still starts.
    pub fn load_or_create(path: &Path) -> (Self, Option<String>) {
        match std::fs::read_to_string(path) {
            Ok(src) => match Self::parse(&src) {
                Ok(s) => (s, None),
                Err(e) => (Self::default(), Some(format!("{}: {e}", path.display()))),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let err = path
                    .parent()
                    .map_or(Ok(()), std::fs::create_dir_all)
                    .and_then(|()| std::fs::write(path, DEFAULT_CONFIG))
                    .err()
                    .map(|e| format!("{}: {e}", path.display()));
                (Self::default(), err)
            }
            Err(e) => (Self::default(), Some(format!("{}: {e}", path.display()))),
        }
    }

    pub fn plugins_dir(&self) -> PathBuf {
        expand_tilde(&self.plugins.dir)
    }
}

/// `~/Library/Application Support/Barkley`
pub fn app_support_dir() -> PathBuf {
    dirs::data_dir().unwrap_or_else(|| expand_tilde("~/Library/Application Support")).join("Barkley")
}

/// config.toml, or `$BARKLEY_CONFIG` (e.g. a throwaway copy for a test run).
pub fn config_path() -> PathBuf {
    match std::env::var("BARKLEY_CONFIG") {
        Ok(p) if !p.is_empty() => expand_tilde(&p),
        _ => app_support_dir().join("config.toml"),
    }
}

/// A chord from config.toml the way macOS writes it: `"alt+space"` → `"⌥Space"`.
pub fn chord_label(chord: &str) -> String {
    let (mut control, mut option, mut shift, mut command, mut key) = ("", "", "", "", String::new());
    for token in chord.split('+').map(str::trim).filter(|t| !t.is_empty()) {
        match token.to_lowercase().as_str() {
            "ctrl" | "control" => control = "⌃",
            "alt" | "option" => option = "⌥",
            "shift" => shift = "⇧",
            "cmd" | "command" | "super" | "cmdorctrl" | "cmdorcontrol" | "commandorctrl" | "commandorcontrol" => {
                command = "⌘"
            }
            k => key = key_label(k),
        }
    }
    format!("{control}{option}{shift}{command}{key}")
}

fn key_label(key: &str) -> String {
    let named = match key {
        "enter" => "↩",
        "tab" => "⇥",
        "backspace" => "⌫",
        "delete" => "⌦",
        "left" | "arrowleft" => "←",
        "right" | "arrowright" => "→",
        "up" | "arrowup" => "↑",
        "down" | "arrowdown" => "↓",
        "pageup" => "Page Up",
        "pagedown" => "Page Down",
        "backquote" => "`",
        "minus" => "-",
        "equal" => "=",
        "bracketleft" => "[",
        "bracketright" => "]",
        "backslash" => "\\",
        "semicolon" => ";",
        "quote" => "'",
        "comma" => ",",
        "period" => ".",
        "slash" => "/",
        _ => "",
    };
    if !named.is_empty() {
        return named.into();
    }
    let key = key.strip_prefix("key").or_else(|| key.strip_prefix("digit")).filter(|k| k.len() == 1).unwrap_or(key);
    let mut chars = key.chars();
    chars.next().map_or(String::new(), |c| c.to_uppercase().chain(chars).collect())
}

pub fn expand_tilde(p: &str) -> PathBuf {
    match p.strip_prefix("~/") {
        Some(rest) => dirs::home_dir().map_or_else(|| PathBuf::from(p), |h| h.join(rest)),
        None if p == "~" => dirs::home_dir().unwrap_or_else(|| PathBuf::from(p)),
        None => PathBuf::from(p),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_settings_default_and_override() {
        let s = Settings::parse("").unwrap();
        assert_eq!(s.chat, ChatSettings::default());
        let s = Settings::parse("[chat]\nfont = \"Charter\"\nweight = 300\nglass_color = \"#2e2e2e\"\n").unwrap();
        assert_eq!((s.chat.font.as_str(), s.chat.weight, s.chat.bold_weight), ("Charter", 300, 700));
        let (r, g, b) = s.chat.glass_rgb().unwrap();
        assert!((r - 46.0 / 255.0).abs() < 1e-9 && r == g && g == b);
        assert_eq!(ChatSettings { glass_color: "nope".into(), ..ChatSettings::default() }.glass_rgb(), None);
    }

    #[test]
    fn default_config_text_matches_default_struct() {
        assert_eq!(Settings::parse(DEFAULT_CONFIG).unwrap(), Settings::default());
    }

    #[test]
    fn partial_config_fills_defaults() {
        let s = Settings::parse("[hotkey]\ndouble_cmd = false\n").unwrap();
        assert!(!s.hotkey.double_cmd);
        assert_eq!(s.hotkey.chord, "alt+space");
        assert!(s.plugin.is_empty());
    }

    #[test]
    fn parses_plugin_overrides_and_ignores_legacy_search() {
        let s = Settings::parse(
            "[search]\nengine = \"x\"\n[plugin.web-search]\nkeyword = \"s\"\nenv = { A = \"b\" }\n[plugin.audio]\nenabled = false\n",
        )
        .unwrap();
        assert_eq!(s.plugin["web-search"].keyword.as_deref(), Some("s"));
        assert_eq!(s.plugin["web-search"].env["A"], "b");
        assert_eq!(s.plugin["audio"].enabled, Some(false));
    }

    #[test]
    fn chords_read_like_macos_shortcuts() {
        assert_eq!(chord_label("alt+space"), "⌥Space");
        assert_eq!(chord_label("cmd+shift+KeyK"), "⇧⌘K");
        assert_eq!(chord_label("ctrl+alt+comma"), "⌃⌥,");
        assert_eq!(chord_label("f5"), "F5");
        assert_eq!(chord_label(""), "");
    }

    #[test]
    fn expands_tilde() {
        let home = dirs::home_dir().unwrap();
        assert_eq!(expand_tilde("~/x/y"), home.join("x/y"));
        assert_eq!(expand_tilde("/abs"), PathBuf::from("/abs"));
    }

    #[test]
    fn load_or_create_writes_defaults_then_reads_them() {
        let dir = std::env::temp_dir().join(format!("barkley-settings-{}", std::process::id()));
        let path = dir.join("nested/config.toml");
        let _ = std::fs::remove_dir_all(&dir);

        let (s, err) = Settings::load_or_create(&path);
        assert_eq!(err, None);
        assert_eq!(s, Settings::default());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), DEFAULT_CONFIG);

        std::fs::write(&path, "not = [valid").unwrap();
        let (s, err) = Settings::load_or_create(&path);
        assert_eq!(s, Settings::default());
        assert!(err.is_some());

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
