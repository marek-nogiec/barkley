use barkley_plugin::Action;

use super::*;

/// A config and three plugins in a folder of their own.
fn ctx(name: &str, config: &str) -> Ctx {
    let dir = std::env::temp_dir().join(format!("barkley-config-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    for (id, manifest) in [
        ("audio", "name = \"Audio\"\nkeyword = \"audio\"\n"),
        ("claude", "name = \"Claude\"\nkeyword = \"c\"\nrestore = true\n"),
        ("config", "name = \"Config\"\nkeyword = \"config\"\n"),
        ("web", "name = \"Web\"\nkeyword = \"g\"\nfallback = true\n"),
    ] {
        std::fs::create_dir_all(dir.join("plugins").join(id)).unwrap();
        std::fs::write(dir.join("plugins").join(id).join("manifest.toml"), format!("{manifest}run = \"x\"\n")).unwrap();
    }
    let path = dir.join("config.toml");
    // No plugins of the machine running the test.
    std::fs::write(&path, format!("{config}\n[plugins]\ndir = \"/nonexistent\"\n")).unwrap();
    Ctx { config: path, bundled: dir.join("plugins"), app: None, login: Cell::new(None) }
}

impl Ctx {
    fn ask(&self, scope: Option<&str>, query: &str) -> View {
        self.answer(&Request { scope: scope.map(Into::into), query: query.into(), ..Default::default() })
    }

    /// Pick the row titled `title` on page `scope`, as Enter does.
    fn pick(&self, scope: &str, typed: &str, title: &str) -> View {
        let rows = rows(&self.ask(Some(scope), typed));
        let row = rows.iter().find(|r| r.title == title).unwrap_or_else(|| panic!("no {title:?} in {rows:?}"));
        let Some(Action::Enter { scope, submit: Some(value) }) = &row.action else { panic!("{row:?}") };
        self.submit(scope, value)
    }

    fn submit(&self, scope: &str, value: &str) -> View {
        let event = Event::Submit;
        self.answer(&Request { scope: Some(scope.into()), query: value.into(), event, ..Default::default() })
    }

    fn settings(&self) -> Settings {
        Settings::parse(&std::fs::read_to_string(&self.config).unwrap()).unwrap()
    }
}

impl Drop for Ctx {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.config.parent().unwrap());
    }
}

fn rows(v: &View) -> Vec<Item> {
    match &v.below {
        Some(Node::List { items }) => items.clone(),
        _ => Vec::new(),
    }
}

fn titles(v: &View) -> Vec<String> {
    rows(v).into_iter().map(|r| r.title).collect()
}

#[test]
fn lists_settings_with_their_values() {
    let c = ctx("list", "default_plugin = \"c\"");
    let list = rows(&c.ask(None, ""));
    let value = |title: &str| list.iter().find(|r| r.title == title).unwrap().tag.clone().unwrap();
    assert_eq!((value("Default plugin"), value("Hotkey")), ("Claude".into(), "⌥Space".into()));
    assert_eq!(titles(&c.ask(None, "hotk")), ["Hotkey"]);
}

#[test]
fn default_plugin_offers_none_and_enabled_plugins() {
    let c = ctx("default", "[plugin.audio]\nenabled = false");
    assert_eq!(titles(&c.ask(Some("default-plugin"), "")), ["None", "Claude", "Config", "Web"]);
    assert_eq!(c.pick("default-plugin", "cla", "Claude"), View::saved());
    assert_eq!(c.settings().default_plugin, "c");
    c.pick("default-plugin", "", "None");
    assert_eq!(c.settings().default_plugin, "");
    let refused = c.submit("default-plugin", "nope");
    assert!(!refused.reload && titles(&refused)[0] == "Not changed");
}

#[test]
fn hotkey_is_recorded() {
    let c = ctx("hotkey", "");
    assert!(c.ask(Some("hotkey"), "").record);
    let key = Request {
        scope: Some("hotkey".into()),
        event: Event::Key,
        key: Some("ctrl+alt+k".into()),
        ..Default::default()
    };
    assert_eq!(c.answer(&key), View::saved());
    assert_eq!(c.settings().hotkey.chord, "ctrl+alt+k");
    c.pick("hotkey", "", "⌥Space");
    assert_eq!(c.settings().hotkey.chord, "alt+space");
    c.pick("hotkey", "", "Off");
    assert_eq!(c.settings().hotkey.chord, "");
    c.pick("double-cmd", "", "Off");
    assert!(!c.settings().hotkey.double_cmd);
}

#[test]
fn chat_values_can_be_picked_or_typed() {
    let c = ctx("chat", "");
    c.pick("weight", "", "300");
    c.pick("bold_weight", "650", "650");
    c.pick("text_opacity", "65", "65%");
    c.pick("glass_opacity", "", "80%");
    c.pick("glass_color", "1B2436", "Navy");
    let chat = c.settings().chat;
    assert_eq!((chat.weight, chat.bold_weight, chat.text_opacity, chat.glass_opacity), (300, 650, 0.65, 0.8));
    assert_eq!(chat.glass_color, "#1b2436");
    c.pick("glass_color", "abcdef", "#abcdef");
    assert_eq!(c.settings().chat.glass_color, "#abcdef");
    for (scope, bad) in [("weight", "50"), ("text_opacity", "101"), ("glass_color", "red"), ("plugins-dir", "/no/such")]
    {
        assert!(!c.submit(scope, bad).reload, "{scope} {bad}");
    }
}

#[test]
fn fonts_are_the_installed_ones() {
    let c = ctx("font", "");
    c.pick("font", "helvetica", "Helvetica");
    assert_eq!(c.settings().chat.font, "Helvetica");
    c.pick("font", "", "New York");
    assert_eq!(c.settings().chat.font, "");
    assert!(!c.submit("font", "No Such Font").reload);
}

#[test]
fn plugins_can_be_changed_but_not_this_one() {
    let c = ctx("plugins", "default_plugin = \"c\"");
    assert_eq!(titles(&c.ask(Some("plugins"), "")), ["Audio", "Claude", "Web"]);
    c.pick("plugin:audio:enabled", "", "Off");
    c.pick("plugin:claude:restore", "", "Off");
    let s = c.settings();
    assert_eq!((s.plugin["audio"].enabled, s.plugin["claude"].restore), (Some(false), Some(false)));
    // Turned off, it can still be turned on.
    assert!(titles(&c.ask(Some("plugins"), "")).contains(&"Audio".to_string()));
}

#[test]
fn a_new_keyword_is_free_and_keeps_the_default_plugin() {
    let c = ctx("keyword", "default_plugin = \"c\"");
    assert_eq!(titles(&c.ask(Some("plugin:claude:keyword"), "g")), ["“g” is taken by Web"]);
    assert!(!c.submit("plugin:claude:keyword", "g").reload);
    c.pick("plugin:claude:keyword", "ai", "ai");
    let s = c.settings();
    assert_eq!((s.plugin["claude"].keyword.as_deref(), s.default_plugin.as_str()), (Some("ai"), "ai"));
    c.pick("plugin:claude:keyword", "", "c");
    let s = c.settings();
    assert_eq!((s.plugin["claude"].keyword.clone(), s.default_plugin.as_str()), (None, "c"));
    // Only a fallback works without one.
    assert_eq!(titles(&c.ask(Some("plugin:claude:keyword"), "")), ["c"]);
    c.pick("plugin:web:keyword", "", "None");
    assert_eq!(c.settings().plugin["web"].keyword.as_deref(), Some(""));
}

#[test]
fn a_broken_config_is_left_alone() {
    let c = ctx("broken", "default_plugin = [");
    let before = std::fs::read_to_string(&c.config).unwrap();
    assert_eq!(titles(&c.submit("default-plugin", "c"))[0], "Barkley can't read its config");
    assert_eq!(std::fs::read_to_string(&c.config).unwrap(), before);
}
