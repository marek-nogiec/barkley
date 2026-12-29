//! App delegate + panel/table/field delegate. Lives on the main thread only;
//! other modules reach it through the free functions at the bottom.

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use barkley_core::{Action, Dispatcher, Event, Item, Mode, Settings, View};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplicationDelegate, NSControl, NSControlStateValueOff, NSControlStateValueOn, NSControlTextEditingDelegate,
    NSMenuItem, NSMenuItemValidation, NSStatusItem, NSTableColumn, NSTableRowView, NSTableView, NSTableViewDataSource,
    NSTableViewDelegate, NSTextFieldDelegate, NSTextView, NSView, NSWindowDelegate,
};
use objc2_foundation::{
    NSDistributedNotificationCenter, NSIndexSet, NSInteger, NSMutableIndexSet, NSNotification,
    NSNotificationSuspensionBehavior, NSString,
};

use crate::bridge::Source;
use crate::hotkey::{self, Hotkeys, Recorder};
use crate::panel::{self, Accessory, PanelUi, RowView};
use crate::{actions, bridge, login_item, status_item};

pub struct Ivars {
    ui: OnceCell<PanelUi>,
    status: OnceCell<Retained<NSStatusItem>>,
    /// `None` until launched, and while `recorder` is on.
    hotkeys: RefCell<Option<Rc<RefCell<Hotkeys>>>>,
    /// Waiting for a shortcut to give to the plugin (its view has `record`).
    recorder: RefCell<Option<Recorder>>,
    /// The row that opened the scope just left, to select it again in a menu.
    came_from: RefCell<Option<String>>,
    settings: RefCell<Settings>,
    dispatcher: RefCell<Arc<Dispatcher>>,
    /// Config / plugin load problems, shown as rows while the query is empty.
    problems: RefCell<Vec<Item>>,
    /// The selectable rows of `view`.
    items: RefCell<Vec<Item>>,
    /// What's on screen.
    view: RefCell<View>,
    /// When you picked an answer in a chat: the input stays locked and the
    /// pick marked until its reply arrives, and at least `CHOSEN_MIN`.
    answering: Cell<Option<Instant>>,
    /// The plugin list is showing (↓ on an empty input): the arrows put the
    /// highlighted plugin's keyword in the input without searching for it.
    browsing: Cell<bool>,
    /// Logical visibility; the window stays on screen while it fades out.
    shown: Cell<bool>,
    /// Bumped on every show/hide so a stale fade-out can't close a reopened panel.
    visibility: Cell<u64>,
    /// Row whose cell currently shows the ↩ accessory.
    selected: Cell<Option<usize>>,
    command_held: Cell<bool>,
    /// What you opened (`Action::Enter`), outermost first; the input belongs to
    /// the last one, and stepping back returns to the one before.
    scopes: RefCell<Vec<Scope>>,
    /// What the next reply quotes (⌘R on a block); shown as a card above the input.
    quote: RefCell<Option<String>>,
    /// Set while the input is pinned to a plugin; a scope is always inside a pin.
    pin: RefCell<Option<Pin>>,
    /// Files dropped on the input (absolute paths), sent with the next submit.
    files: RefCell<Vec<String>>,
    /// Bumped on every request; answers and refreshes for older tokens are dropped.
    token: Arc<AtomicU64>,
    /// The last token whose answer was shown; behind `token` while one is on its way.
    answered: Cell<u64>,
}

/// The keyword the input is pinned to (shown as a pill): text goes to its
/// plugin without the prefix until ⌫ on an empty input removes it.
struct Pin {
    keyword: String,
    label: String,
    /// The plugin's modes the input is in, outermost first.
    modes: Vec<Mode>,
}

impl Pin {
    fn new(keyword: String, label: String) -> Self {
        Self { keyword, label, modes: Vec::new() }
    }

    fn mode_path(&self) -> Vec<String> {
        self.modes.iter().map(|m| m.keyword.clone()).collect()
    }
}

/// Whose input it is: plugin id and the scope it chose.
struct Scope {
    plugin: String,
    id: String,
    /// Its pill: the title of the row that opened it.
    label: String,
}

const PLACEHOLDER: &str = "Woof?";

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no Drop impl.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "BarkleyController"]
    #[ivars = Ivars]
    pub struct Controller;

    unsafe impl NSObjectProtocol for Controller {}

    unsafe impl NSApplicationDelegate for Controller {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn did_finish_launching(&self, _n: &NSNotification) {
            std::thread::spawn(crate::attach::clean_up_drops);
            let mtm = self.mtm();
            let _ = self.ivars().ui.set(PanelUi::build(mtm, self));
            let _ = self.ivars().status.set(status_item::install(mtm, self));
            self.install_hotkeys(true);
            if !self.ivars().problems.borrow().is_empty() {
                self.show();
            }
            self.observe_other_launches();
            #[cfg(debug_assertions)]
            if let Ok(q) = std::env::var("BARKLEY_SMOKE") {
                self.smoke_test(q);
            }
        }

        /// Launching the app again (Finder, Spotlight) while it runs opens the panel.
        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn should_handle_reopen(&self, _app: &AnyObject, _visible: bool) -> bool {
            self.show();
            false
        }
    }

    impl Controller {
        #[unsafe(method(otherInstanceLaunched:))]
        fn other_instance_launched(&self, _n: &NSNotification) {
            self.show();
        }
    }

    unsafe impl NSWindowDelegate for Controller {
        #[unsafe(method(windowDidResignKey:))]
        fn window_did_resign_key(&self, _n: &NSNotification) {
            self.focus_lost();
        }
    }

    unsafe impl NSControlTextEditingDelegate for Controller {
        #[unsafe(method(controlTextDidChange:))]
        fn control_text_did_change(&self, _n: &NSNotification) {
            // Typing leaves the plugin list for a normal search ("c " pins).
            self.ivars().browsing.set(false);
            if self.pick_by_number() {
                return;
            }
            self.select_block(None);
            self.ui().fit_field(true);
            self.query_changed();
        }

        #[unsafe(method(control:textView:doCommandBySelector:))]
        fn do_command(&self, _control: &NSControl, tv: &NSTextView, cmd: Sel) -> bool {
            self.handle_command(cmd, tv)
        }
    }

    unsafe impl NSTextFieldDelegate for Controller {}

    unsafe impl NSTableViewDataSource for Controller {
        #[unsafe(method(numberOfRowsInTableView:))]
        fn number_of_rows(&self, _t: &NSTableView) -> NSInteger {
            self.ivars().items.borrow().len() as NSInteger
        }
    }

    unsafe impl NSTableViewDelegate for Controller {
        #[unsafe(method_id(tableView:viewForTableColumn:row:))]
        fn view_for_row(&self, table: &NSTableView, _col: Option<&NSTableColumn>, row: NSInteger) -> Option<Retained<NSView>> {
            self.cell_for_row(table, row as usize)
        }

        #[unsafe(method(tableView:heightOfRow:))]
        fn height_of_row(&self, _table: &NSTableView, row: NSInteger) -> f64 {
            panel::row_height(&self.ivars().items.borrow(), row as usize)
        }

        #[unsafe(method_id(tableView:rowViewForRow:))]
        fn row_view(&self, _table: &NSTableView, row: NSInteger) -> Option<Retained<NSTableRowView>> {
            Some(Retained::into_super(RowView::new(self.mtm(), panel::header_height(&self.ivars().items.borrow(), row as usize))))
        }
    }

    impl Controller {
        #[unsafe(method(scrollToBottom:))]
        fn scroll_to_bottom_clicked(&self, _sender: Option<&AnyObject>) {
            self.ui().scroll_above_to_bottom();
        }

        #[unsafe(method(aboveScrolled:))]
        fn above_scrolled(&self, _n: &NSNotification) {
            if let Some(ui) = self.ivars().ui.get() {
                ui.update_to_bottom();
            }
        }

        #[unsafe(method(rowClicked:))]
        fn row_clicked(&self, _sender: Option<&AnyObject>) {
            let row = self.ui().table.clickedRow();
            if row >= 0 {
                self.run_row(row as usize);
            }
        }

        #[unsafe(method(togglePanel:))]
        fn toggle_panel_action(&self, _sender: Option<&AnyObject>) {
            self.toggle();
        }

        #[unsafe(method(openConfig:))]
        fn open_config(&self, _sender: Option<&AnyObject>) {
            let path = barkley_core::settings::config_path();
            let _ = Settings::load_or_create(&path);
            actions::run("/usr/bin/open", &["-t".into(), path.to_string_lossy().into_owned()], "Open config".into());
        }

        #[unsafe(method(openPluginsFolder:))]
        fn open_plugins_folder(&self, _sender: Option<&AnyObject>) {
            let dir = self.ivars().settings.borrow().plugins_dir();
            let _ = std::fs::create_dir_all(&dir);
            actions::run("/usr/bin/open", &[dir.to_string_lossy().into_owned()], "Open plugins folder".into());
        }

        #[unsafe(method(reloadPlugins:))]
        fn reload_plugins(&self, _sender: Option<&AnyObject>) {
            self.reload();
            let n = self.ivars().dispatcher.borrow().plugins().len();
            eprintln!("barkley: reloaded, {n} plugins");
            self.show();
        }

        #[unsafe(method(toggleLaunchAtLogin:))]
        fn toggle_launch_at_login(&self, _sender: Option<&AnyObject>) {
            if let Err(e) = login_item::toggle() {
                self.action_failed("Launch at Login", &e);
            }
        }
    }

    unsafe impl NSMenuItemValidation for Controller {
        #[unsafe(method(validateMenuItem:))]
        fn validate_menu_item(&self, item: &NSMenuItem) -> bool {
            self.validate_menu_item_state(item)
        }
    }
);

impl Controller {
    pub fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars {
            ui: OnceCell::new(),
            status: OnceCell::new(),
            hotkeys: RefCell::new(None),
            recorder: RefCell::new(None),
            came_from: RefCell::new(None),
            settings: RefCell::new(Settings::default()),
            dispatcher: RefCell::new(Arc::new(Dispatcher::default())),
            problems: RefCell::new(Vec::new()),
            items: RefCell::new(Vec::new()),
            view: RefCell::new(View::default()),
            shown: Cell::new(false),
            visibility: Cell::new(0),
            selected: Cell::new(None),
            command_held: Cell::new(false),
            scopes: RefCell::new(Vec::new()),
            pin: RefCell::new(None),
            files: RefCell::new(Vec::new()),
            answering: Cell::new(None),
            browsing: Cell::new(false),
            quote: RefCell::new(None),
            token: Arc::new(AtomicU64::new(0)),
            answered: Cell::new(0),
        });
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        this.reload();
        this
    }

    /// Refresh checkmarks as the status menu opens; the login item can change in System Settings.
    fn validate_menu_item_state(&self, item: &NSMenuItem) -> bool {
        if item.action() == Some(sel!(toggleLaunchAtLogin:)) {
            let on = login_item::is_enabled();
            item.setState(if on { NSControlStateValueOn } else { NSControlStateValueOff });
        }
        true
    }

    /// Read config.toml and apply it. The plugins are rebuilt only if their
    /// settings changed (or `rebuild`), which ends whatever they're doing.
    fn read_config(&self, rebuild: bool) {
        let (settings, config_err) = Settings::load_or_create(&barkley_core::settings::config_path());
        let old = self.ivars().settings.replace(settings.clone());
        crate::render::set_chat_style(settings.chat.clone());
        let rebuild =
            rebuild || config_err.is_some() || old.plugins != settings.plugins || old.plugin != settings.plugin;
        if rebuild {
            let (dispatcher, plugin_errs) = barkley_core::build_dispatcher(&settings, &bundled_plugin_dirs());
            let problems = config_err
                .into_iter()
                .map(|e| Item::error("Config error (using defaults)", e))
                .chain(plugin_errs.into_iter().map(|e| Item::error("Plugin failed to load", e)))
                .collect();
            *self.ivars().dispatcher.borrow_mut() = Arc::new(dispatcher);
            *self.ivars().problems.borrow_mut() = problems;
        }
        // Not before launch has installed them. After a rebuild too, to list a
        // chord that doesn't work among the new problems.
        if (rebuild || old.hotkey != settings.hotkey) && self.ivars().ui.get().is_some() {
            self.install_hotkeys(settings.hotkey.double_cmd && !old.hotkey.double_cmd);
        }
    }

    /// (Re)start the global hotkeys from the settings; off while recording one.
    fn install_hotkeys(&self, prompt: bool) {
        self.ivars().hotkeys.take(); // first, so the same chord is free again
        if self.ivars().recorder.borrow().is_some() {
            return;
        }
        let hk = self.ivars().settings.borrow().hotkey.clone();
        let (hotkeys, problem) = Hotkeys::install(hk.double_cmd, &hk.chord, prompt, toggle_panel);
        *self.ivars().hotkeys.borrow_mut() = Some(hotkeys);
        const TITLE: &str = "Hotkey doesn't work";
        let mut problems = self.ivars().problems.borrow_mut();
        problems.retain(|p| p.title != TITLE);
        problems.extend(problem.map(|e| Item::error(TITLE, format!("{}: {e}", hk.chord))));
    }

    /// Start or stop catching the next shortcut for the plugin.
    fn set_recording(&self, on: bool) {
        if self.ivars().recorder.borrow().is_some() == on {
            return;
        }
        *self.ivars().recorder.borrow_mut() = on.then(|| Recorder::start(chord_pressed));
        self.install_hotkeys(false);
    }

    fn chord_pressed(&self, chord: &str) {
        match hotkey::check(chord) {
            Ok(()) => self.send_key(chord),
            Err(_) => self
                .ui()
                .set_footer(Some(&format!("{} is taken, press another", barkley_core::settings::chord_label(chord)))),
        }
    }

    /// (Re)read config.toml and rebuild plugins, back at the start.
    fn reload(&self) {
        self.read_config(true);
        self.reset_chat();
        self.ivars().pin.borrow_mut().take();
        if let Some(ui) = self.ivars().ui.get() {
            ui.set_pills(self.mtm(), &[]);
            self.query_changed();
        }
    }

    /// Keyboard commands from the query field's editor.
    fn handle_command(&self, cmd: Sel, tv: &NSTextView) -> bool {
        let scoped = self.in_chat();
        let rows = !self.ivars().items.borrow().is_empty();
        let multiline = self.ui().field.stringValue().to_string().contains('\n');
        if (cmd == sel!(moveUp:) || cmd == sel!(moveDown:)) && multiline && self.ui().selected_block().is_none() {
            return false; // move the caret between lines
        }
        let bare = !scoped && self.ivars().pin.borrow().is_none() && self.ivars().files.borrow().is_empty();
        if self.ivars().browsing.get() && self.browse_command(cmd) {
            // The plugin list handled it.
        } else if cmd == sel!(moveDown:) && bare && self.ui().field.stringValue().length() == 0 {
            // ↓ on a bare, empty input: the installed plugins.
            self.show_plugins();
        } else if (cmd == sel!(insertTab:) || cmd == sel!(moveRight:)) && scoped && self.take_suggestion() {
            // Tab or → on an empty input: the suggested message, to edit or send.
        } else if let Some(key) = key_name(cmd).filter(|k| self.view_wants_key(k)) {
            self.send_key(key);
        } else if cmd == sel!(moveRight:) && !scoped && self.caret_at_end() && self.selected_enters() {
            // → on a row that opens something (a chat): open it, like Enter.
            self.run_selected();
        } else if cmd == sel!(moveUp:) && self.can_recall() {
            self.recall();
        } else if cmd == sel!(moveUp:) && !rows && self.ui().block_count() > 0 {
            self.move_block(-1);
        } else if cmd == sel!(moveDown:) && !rows && self.ui().selected_block().is_some() {
            self.move_block(1);
        } else if cmd == sel!(moveUp:) {
            self.move_selection(-1);
        } else if cmd == sel!(moveDown:) {
            self.move_selection(1);
        } else if cmd == sel!(insertNewline:) && shift_held() {
            // Shift-Enter adds a line, like ⌥-Enter (insertNewlineIgnoringFieldEditor:).
            // SAFETY: a standard responder action on the field editor; the sender may be nil.
            unsafe { objc2_app_kit::NSStandardKeyBindingResponding::insertNewlineIgnoringFieldEditor(tv, None) };
        } else if cmd == sel!(cancelOperation:) && self.ui().selected_block().is_some() {
            self.select_block(None);
        } else if cmd == sel!(insertNewline:) {
            // Outside a chat, the selected row runs. In a chat, typed text (or
            // attached files) is sent, even with a row hovered; a row runs only
            // from an empty input.
            let typed =
                !self.ui().field.stringValue().to_string().trim().is_empty() || !self.ivars().files.borrow().is_empty();
            if !scoped || (!typed && self.ui().table.selectedRow() >= 0) {
                self.run_selected();
            } else {
                self.submit();
            }
        } else if cmd == sel!(cancelOperation:) {
            self.hide();
        } else if cmd == sel!(insertTab:) {
            // `c` + Tab pins like `c ` does, and enters a mode the same way.
            let text = format!("{} ", self.ui().field.stringValue().to_string().trim());
            let pinned = self.ivars().pin.borrow().is_some();
            if scoped || !(if pinned { self.try_mode(&text) } else { self.try_pin(&text) }) {
                return false;
            }
            self.query_changed();
        } else if cmd == sel!(moveLeft:) && self.ui().field.stringValue().length() == 0 && self.step_back() {
            // ← on an empty input: one pill back.
        } else if cmd == sel!(deleteBackward:) && self.ui().field.stringValue().length() == 0 {
            // ⌫ on an empty input steps out: quote → queued text back into the
            // input → one pill back at a time.
            if self.ivars().quote.borrow().is_some() {
                self.set_quote(None);
            } else if self.can_recall() {
                self.recall();
            } else {
                return self.step_back();
            }
        } else {
            return false;
        }
        true
    }

    /// The plugins you can pin, each with its keyword, the first highlighted
    /// and its keyword in the input (not searched for yet).
    fn show_plugins(&self) {
        let dispatcher = self.ivars().dispatcher.borrow().clone();
        let mut items: Vec<Item> = dispatcher
            .plugins()
            .iter()
            .filter_map(|p| {
                let keyword = p.keyword()?.to_string();
                let about = p.description().map_or(String::new(), |d| format!(" · {d}"));
                let mut item = Item::new(p.name(), format!("{keyword}{about}"), Action::Pin(keyword));
                item.icon =
                    Some(p.icon().unwrap_or_else(|| barkley_core::Icon::Symbol("puzzlepiece.extension".into())));
                Some(item)
            })
            .collect();
        items.sort_by_key(|it| it.title.to_lowercase());
        if items.is_empty() {
            return;
        }
        self.ivars().token.fetch_add(1, Ordering::SeqCst); // drop in-flight results
        self.set_view(View::list(items));
        self.ivars().browsing.set(true);
        self.browse_to(0);
    }

    /// In the plugin list: ↑/↓ move and fill in the keyword (↑ from the
    /// first row leaves it); Enter and → pin the plugin. False: not ours.
    fn browse_command(&self, cmd: Sel) -> bool {
        let row = self.ui().table.selectedRow().max(0) as usize;
        let n = self.ivars().items.borrow().len();
        if cmd == sel!(moveDown:) {
            self.browse_to((row + 1) % n.max(1));
        } else if cmd == sel!(moveUp:) && row == 0 {
            self.ivars().browsing.set(false);
            self.set_field("");
            self.query_changed();
        } else if cmd == sel!(moveUp:) {
            self.browse_to(row - 1);
        } else if cmd == sel!(insertNewline:) || cmd == sel!(moveRight:) || cmd == sel!(insertTab:) {
            self.run_row(row);
        } else {
            return false;
        }
        true
    }

    fn browse_to(&self, row: usize) {
        let keyword = match self.ivars().items.borrow().get(row).map(|it| &it.action) {
            Some(Action::Pin(k)) => k.clone(),
            _ => return,
        };
        self.select_row(row);
        self.set_field(&keyword);
        // Caret after it, so Space adds to it (and pins) instead of replacing it.
        self.focus_field_at_end();
    }

    /// Pin the input to the plugin with `keyword`, showing its own view.
    fn pin_keyword(&self, keyword: &str) {
        self.ivars().browsing.set(false);
        if self.try_pin(&format!("{keyword} ")) {
            self.query_changed();
        }
    }

    /// Replace the input's text, resizing the bar to fit.
    fn clear_input(&self) -> bool {
        if self.ui().field.stringValue().length() == 0 {
            return false;
        }
        self.set_field("");
        self.query_changed();
        true
    }

    fn set_field(&self, text: &str) {
        let ui = self.ui();
        ui.field.setStringValue(&NSString::from_str(text));
        ui.fit_field(self.ivars().shown.get());
    }

    /// ↑/↓ through the view's selectable blocks; ↓ past the last one goes back to the input.
    fn move_block(&self, delta: isize) {
        let ui = self.ui();
        let n = ui.block_count();
        let next = match (ui.selected_block(), delta < 0) {
            (None, true) => n.checked_sub(1),
            (None, false) => None,
            (Some(i), true) => Some(i.saturating_sub(1)),
            (Some(i), false) => (i + 1 < n).then_some(i + 1),
        };
        self.select_block(next);
    }

    /// Highlight a block; while one is, the placeholder lists what it can do.
    fn select_block(&self, i: Option<usize>) {
        let ui = self.ui();
        if i.is_none() && ui.selected_block().is_none() {
            return;
        }
        ui.select_block(i);
        let placeholder = self.ivars().view.borrow().placeholder.clone();
        let placeholder = placeholder.as_deref().unwrap_or(PLACEHOLDER);
        ui.set_placeholder(if i.is_some() { "⌘C copy · ⌘R reply quoting it · Esc back" } else { placeholder });
    }

    /// ⌘C with a block selected: copy its text. False = not handled.
    pub fn copy_block(&self) -> bool {
        let ui = self.ui();
        let Some(text) = ui.selected_block().and_then(|i| ui.block_text(i)) else { return false };
        actions::copy(&text);
        ui.set_placeholder("Copied");
        true
    }

    /// ⌘R with a block selected: quote it in the next reply (a card above the input).
    /// Only in a scope, where Enter sends to the plugin.
    pub fn quote_block(&self) -> bool {
        let ui = self.ui();
        let Some(text) = ui.selected_block().and_then(|i| ui.block_text(i)) else { return false };
        if !self.in_scope() {
            return false;
        }
        self.select_block(None);
        self.set_quote(Some(text));
        true
    }

    /// Set or clear what the next reply quotes; the card shows a short preview.
    fn set_quote(&self, quote: Option<String>) {
        if quote.is_none() && self.ivars().quote.borrow().is_none() {
            return;
        }
        let preview = quote.as_deref().map(quote_preview);
        self.ui().set_quote(self.mtm(), preview.as_deref(), self.ivars().shown.get());
        *self.ivars().quote.borrow_mut() = quote;
    }

    /// Ask for a view off the main thread; anything older is dropped.
    fn request(&self, source: Source) {
        let token = self.ivars().token.fetch_add(1, Ordering::SeqCst) + 1;
        let dispatcher = Arc::clone(&self.ivars().dispatcher.borrow());
        bridge::view(dispatcher, source, Arc::clone(&self.ivars().token), token, std::time::Duration::ZERO);
    }

    /// Hand the input to plugin `plugin` under `scope`, optionally submitting
    /// `submit`. `label` names it in the pills.
    fn enter(&self, plugin: String, scope: String, submit: Option<String>, label: String) {
        self.set_field("");
        self.set_quote(None);
        if self.ivars().pin.borrow().is_none()
            && let Some(p) = self.ivars().dispatcher.borrow().plugin(&plugin)
        {
            self.set_pin(Some(Pin::new(p.keyword().unwrap_or("").to_string(), p.name().to_string())));
        }
        {
            let mut scopes = self.ivars().scopes.borrow_mut();
            // Already open (e.g. a row that answers in its own chat): back to it.
            match scopes.iter().position(|s| s.plugin == plugin && s.id == scope) {
                Some(i) => scopes.truncate(i + 1),
                None => scopes.push(Scope { plugin: plugin.clone(), id: scope.clone(), label }),
            }
        }
        self.update_pills();
        // The list's selection doesn't carry into the chat (Enter would rerun it).
        unsafe { self.ui().table.deselectAll(None) };
        self.ivars().selected.set(None);
        // One menu page opens another; a chat's input would only flash by.
        self.ui().set_chat_input(!self.ivars().view.borrow().menu);
        let (event, text) = match submit {
            Some(text) => (Event::Submit, text),
            None => (Event::Query, String::new()),
        };
        self.request(Source::Scoped { plugin, scope, event, text, files: Vec::new(), key: None });
    }

    /// Enter in a scope: send the field's text to its plugin.
    fn submit(&self) {
        let ui = self.ui();
        let mut text = ui.field.stringValue().to_string();
        if text.trim().is_empty() && self.ivars().files.borrow().is_empty() {
            return;
        }
        let Some((plugin, scope)) = self.scope_ids() else { return };
        // The plugin gets the quote as `> ` lines above the reply.
        if let Some(q) = self.ivars().quote.borrow().as_deref() {
            let quoted: String = q.trim_end().lines().map(|l| format!("> {l}\n")).collect();
            text = format!("{quoted}\n{text}");
        }
        self.set_quote(None);
        self.set_field("");
        let files = std::mem::take(&mut *self.ivars().files.borrow_mut());
        self.files_changed();
        self.request(Source::Scoped { plugin, scope, event: Event::Submit, text, files, key: None });
    }

    /// ↑ takes queued text back: the view offers it, the input is empty and
    /// no block is selected.
    fn can_recall(&self) -> bool {
        self.in_scope()
            && self.ivars().view.borrow().recall
            && self.ui().field.stringValue().to_string().is_empty()
            && self.ui().selected_block().is_none()
    }

    /// Ask the plugin for its last queued text; its answer puts it in the input.
    /// Put the view's suggestion in the empty input. False: nothing to take.
    fn take_suggestion(&self) -> bool {
        if self.ui().field.stringValue().length() > 0 {
            return false;
        }
        let Some(text) = self.ivars().view.borrow().suggestion.clone() else { return false };
        self.set_field(&text);
        self.focus_field_at_end();
        true
    }

    fn view_wants_key(&self, key: &str) -> bool {
        self.in_scope() && self.ivars().view.borrow().keys.iter().any(|k| k == key)
    }

    /// One of the view's `keys`: the plugin handles it.
    fn send_key(&self, key: &str) {
        let Some((plugin, scope)) = self.scope_ids() else { return };
        let text = self.ui().field.stringValue().to_string();
        let key = Some(key.to_string());
        self.request(Source::Scoped { plugin, scope, event: Event::Key, text, files: Vec::new(), key });
    }

    /// The caret is after the last character (nothing selected).
    fn caret_at_end(&self) -> bool {
        let ui = self.ui();
        let len = ui.field.stringValue().length();
        ui.field.currentEditor().is_none_or(|e| {
            let r = e.selectedRange();
            r.length == 0 && r.location == len
        })
    }

    fn selected_enters(&self) -> bool {
        let row = self.ui().table.selectedRow();
        row >= 0
            && self.ivars().items.borrow().get(row as usize).is_some_and(|i| matches!(i.action, Action::Enter { .. }))
    }

    fn recall(&self) {
        let Some((plugin, scope)) = self.scope_ids() else { return };
        self.request(Source::Scoped {
            plugin,
            scope,
            event: Event::Recall,
            text: String::new(),
            files: Vec::new(),
            key: None,
        });
    }

    fn scope_ids(&self) -> Option<(String, String)> {
        self.ivars().scopes.borrow().last().map(|s| (s.plugin.clone(), s.id.clone()))
    }

    /// An answer row in a chat: checkmark it, lock the input until the reply.
    fn mark_chosen(&self, row: usize) {
        if let Some(item) = self.ivars().items.borrow_mut().get_mut(row) {
            item.icon = Some(barkley_core::Icon::Symbol("checkmark.circle.fill".into()));
            item.tag = Some("Chosen".into());
        }
        self.ivars().answering.set(Some(Instant::now()));
        let ui = self.ui();
        ui.table.selectRowIndexes_byExtendingSelection(&NSIndexSet::indexSetWithIndex(row), false);
        self.refresh_rows(&[row]);
        ui.field.setEditable(false);
    }

    /// A view for request `token` arrived.
    pub fn view_ready(&self, token: u64, source: Source, view: View) {
        if self.ivars().token.load(Ordering::SeqCst) != token {
            return;
        }
        if let Some(at) = self.ivars().answering.get() {
            let left = CHOSEN_MIN.saturating_sub(at.elapsed());
            if !left.is_zero() {
                // Keep the pick marked a moment, so you see what was sent.
                let held = RefCell::new(Some((source, view)));
                let block = block2::RcBlock::new(move |_t: std::ptr::NonNull<objc2_foundation::NSTimer>| {
                    if let Some((source, view)) = held.borrow_mut().take() {
                        with(|c| c.view_ready(token, source, view));
                    }
                });
                unsafe {
                    objc2_foundation::NSTimer::scheduledTimerWithTimeInterval_repeats_block(
                        left.as_secs_f64(),
                        false,
                        &block,
                    )
                };
                return;
            }
            self.ivars().answering.set(None);
            self.ui().field.setEditable(true);
            self.focus_field_at_end();
        }
        self.ivars().answered.set(token);
        if view.done {
            self.step_back();
            return;
        }
        if let (Some(new), Some(scope)) = (&view.scope, self.ivars().scopes.borrow_mut().last_mut()) {
            scope.id = new.clone();
        }
        let refresh = bridge::refresh_delay(&view).filter(|_| self.ivars().shown.get());
        self.set_view(view);
        if let Some(delay) = refresh {
            // Same token: any newer request cancels the refresh.
            let source = match (source.refresh(), self.scope_ids()) {
                (Source::Scoped { event, text, files, key, .. }, Some((plugin, scope))) => {
                    Source::Scoped { plugin, scope, event, text, files, key }
                }
                (other, _) => other,
            };
            let dispatcher = Arc::clone(&self.ivars().dispatcher.borrow());
            bridge::view(dispatcher, source, Arc::clone(&self.ivars().token), token, delay);
        }
    }

    fn in_scope(&self) -> bool {
        !self.ivars().scopes.borrow().is_empty()
    }

    /// In a scope where Enter sends what you typed, not one that's a menu.
    fn in_chat(&self) -> bool {
        self.in_scope() && !self.ivars().view.borrow().menu
    }

    /// Undo the last step in: close what's open (back to what it was opened
    /// from), leave the mode, then the plugin. False: nothing to leave.
    fn step_back(&self) -> bool {
        *self.ivars().came_from.borrow_mut() = self.ivars().scopes.borrow().last().map(|s| s.label.clone());
        if self.ivars().scopes.borrow().len() > 1 {
            self.ivars().scopes.borrow_mut().pop();
            self.reset_input();
            self.set_field("");
            self.update_pills();
            self.query_changed();
        } else if self.in_scope() {
            self.leave_scope();
        } else if let Some(mut pin) = self.ivars().pin.take() {
            let in_mode = pin.modes.pop().is_some();
            self.set_pin(in_mode.then_some(pin));
            self.query_changed();
        } else {
            return false;
        }
        true
    }

    /// Out of every scope, back to the pinned plugin's list (or to plain search
    /// if the plugin has no keyword to pin).
    fn leave_scope(&self) {
        if !self.reset_chat() {
            return;
        }
        if self.ivars().pin.borrow().as_ref().is_some_and(|p| p.keyword.is_empty()) {
            self.set_pin(None);
        }
        self.set_field("");
        self.query_changed();
    }

    /// Out of any chat, dropping what belongs to it: the scope, chat input
    /// style, quote, attached files and a pending answer. False: wasn't in one.
    fn reset_chat(&self) -> bool {
        let was = !std::mem::take(&mut *self.ivars().scopes.borrow_mut()).is_empty();
        self.reset_input();
        if let Some(ui) = self.ivars().ui.get() {
            ui.set_chat_input(false);
            self.update_pills();
        }
        was
    }

    /// Drop what was about to be sent in a chat: quote, files, a pending answer.
    fn reset_input(&self) {
        self.set_quote(None);
        if !self.ivars().files.borrow().is_empty() {
            self.ivars().files.borrow_mut().clear();
            self.files_changed();
        }
        if self.ivars().answering.take().is_some() {
            self.ui().field.setEditable(true);
        }
    }

    /// Another app took focus. If that was a click that may become a drag
    /// (a file from Finder), wait for the button to come up: over the panel
    /// it's a drop, so stay; anywhere else, hide as usual.
    fn focus_lost(&self) {
        if objc2_app_kit::NSEvent::pressedMouseButtons() & 1 == 0 {
            return self.hide();
        }
        let block = block2::RcBlock::new(|timer: std::ptr::NonNull<objc2_foundation::NSTimer>| {
            if objc2_app_kit::NSEvent::pressedMouseButtons() & 1 != 0 {
                return;
            }
            unsafe { timer.as_ref().invalidate() };
            with(|c| {
                let ui = c.ui();
                if ui.panel.isKeyWindow() {
                    return; // you clicked back into the panel
                }
                if ui.contains_screen_point(objc2_app_kit::NSEvent::mouseLocation()) {
                    // A drop (or a click) on the panel: take focus back for typing.
                    ui.panel.makeKeyAndOrderFront(None);
                    c.focus_field_at_end();
                } else {
                    c.hide();
                }
            });
        });
        unsafe { objc2_foundation::NSTimer::scheduledTimerWithTimeInterval_repeats_block(0.05, true, &block) };
    }

    /// Files dropped on the panel: attached to the next message, in a chat
    /// only (elsewhere there's nothing to send them with).
    fn drop_files(&self, paths: Vec<String>) -> bool {
        if !self.in_chat() || paths.is_empty() {
            return false;
        }
        {
            let mut files = self.ivars().files.borrow_mut();
            for p in paths {
                if !files.contains(&p) {
                    files.push(p);
                }
            }
        }
        self.files_changed();
        self.focus_field_at_end();
        true
    }

    /// Focus the input with the caret after its text (focusing selects it all).
    fn focus_field_at_end(&self) {
        let ui = self.ui();
        ui.panel.makeFirstResponder(Some(&ui.field));
        if let Some(editor) = ui.field.currentEditor() {
            editor.setSelectedRange(objc2_foundation::NSRange::new(ui.field.stringValue().length(), 0));
        }
    }

    fn remove_file(&self, index: usize) {
        let removed = {
            let mut files = self.ivars().files.borrow_mut();
            (index < files.len()).then(|| files.remove(index))
        };
        if removed.is_some() {
            self.files_changed();
        }
    }

    fn files_changed(&self) {
        self.ui().set_files(self.mtm(), &self.ivars().files.borrow());
    }

    fn set_pin(&self, pin: Option<Pin>) {
        *self.ivars().pin.borrow_mut() = pin;
        self.update_pills();
    }

    /// Where the input is: the plugin, its modes, then what's open.
    fn crumbs(&self) -> Vec<String> {
        let pin = self.ivars().pin.borrow();
        let pin = pin.iter().flat_map(|p| std::iter::once(&p.label).chain(p.modes.iter().map(|m| &m.name)));
        pin.chain(self.ivars().scopes.borrow().iter().map(|s| &s.label)).cloned().collect()
    }

    fn update_pills(&self) {
        self.ui().set_pills(self.mtm(), &self.crumbs());
    }

    /// If `text` starts with a mode's keyword and a space, enter it and keep the rest.
    fn try_mode(&self, text: &str) -> bool {
        let entered = {
            let mut pin = self.ivars().pin.borrow_mut();
            let Some(pin) = pin.as_mut() else { return false };
            let dispatcher = self.ivars().dispatcher.borrow();
            let Some(plugin) = dispatcher.by_keyword(&pin.keyword) else { return false };
            Mode::typed(Mode::inside(plugin.modes(), &pin.mode_path()), text).map(|(mode, rest)| {
                pin.modes.push(mode.clone());
                rest.to_string()
            })
        };
        let Some(rest) = entered else { return false };
        self.set_field(&rest);
        self.update_pills();
        true
    }

    /// If `text` starts with a plugin keyword and a space, pin it and keep the rest.
    fn try_pin(&self, text: &str) -> bool {
        let q = barkley_core::Query::parse(text);
        let Some(keyword) = q.keyword else { return false };
        let Some(label) = self.ivars().dispatcher.borrow().by_keyword(&keyword).map(|p| p.name().to_string()) else {
            return false;
        };
        let rest = text.trim_start()[keyword.len()..].trim_start().to_string();
        self.set_pin(Some(Pin::new(keyword, label)));
        self.set_field(&rest);
        true
    }

    fn cell_for_row(&self, table: &NSTableView, row: usize) -> Option<Retained<NSView>> {
        let items = self.ivars().items.borrow();
        let accessory = if self.ivars().command_held.get() {
            Accessory::Shortcut
        } else if self.ivars().selected.get() == Some(row) {
            Accessory::Enter
        } else {
            Accessory::None
        };
        let cell = panel::make_cell(self.mtm(), &items, row, table.bounds().size.width, accessory)?;
        Some(Retained::into_super(cell))
    }

    /// Rebuild just these rows' cells (accessories changed).
    fn refresh_rows(&self, rows: &[usize]) {
        let table = &self.ui().table;
        let n = table.numberOfRows().max(0) as usize;
        let set = NSMutableIndexSet::new();
        for &r in rows.iter().filter(|&&r| r < n) {
            set.addIndex(r);
        }
        table.reloadDataForRowIndexes_columnIndexes(&set, &NSIndexSet::indexSetWithIndex(0));
    }

    pub fn set_command_held(&self, held: bool) {
        if self.ivars().command_held.replace(held) != held {
            let n = self.ivars().items.borrow().len();
            self.refresh_rows(&(0..n).collect::<Vec<_>>());
        }
    }

    fn ui(&self) -> &PanelUi {
        self.ivars().ui.get().expect("panel built in applicationDidFinishLaunching")
    }

    fn toggle(&self) {
        if self.ivars().shown.get() { self.hide() } else { self.show() }
    }

    fn observe_other_launches(&self) {
        let center = NSDistributedNotificationCenter::defaultCenter();
        // SAFETY: the controller lives for the whole process, so it never dangles as an observer.
        unsafe {
            center.addObserver_selector_name_object_suspensionBehavior(
                self,
                sel!(otherInstanceLaunched:),
                Some(&NSString::from_str(SHOW_NOTIFICATION)),
                None,
                // Accessory apps are usually inactive, which suspends normal delivery.
                NSNotificationSuspensionBehavior::DeliverImmediately,
            );
        }
    }

    fn show(&self) {
        if self.ivars().ui.get().is_none() {
            return; // Not finished launching yet.
        }
        if self.restores() {
            self.open();
            self.focus_field_at_end();
            return self.catch_up();
        }
        self.start_over();
        self.open();
        self.query_changed();
    }

    /// Whether the plugin the input is in returns to where you were (`restore`
    /// in its manifest or config.toml).
    fn restores(&self) -> bool {
        let dispatcher = self.ivars().dispatcher.borrow();
        if let Some((plugin, _)) = self.scope_ids() {
            return dispatcher.plugin(&plugin).is_some_and(|p| p.restore());
        }
        let pin = self.ivars().pin.borrow();
        pin.as_ref().and_then(|p| dispatcher.by_keyword(&p.keyword)).is_some_and(|p| p.restore())
    }

    /// Refresh what was showing when the panel hid.
    fn catch_up(&self) {
        if self.ivars().answered.get() != self.ivars().token.load(Ordering::SeqCst) {
            return; // An answer (say, to a message just sent) is still coming; don't drop it.
        }
        match self.scope_ids() {
            Some((plugin, scope)) => self.request(Source::Scoped {
                plugin,
                scope,
                event: Event::Refresh,
                text: self.ui().field.stringValue().to_string(),
                files: Vec::new(),
                key: None,
            }),
            None => self.query_changed(),
        }
    }

    /// Empty the panel: into the default plugin, or plain search without one.
    fn start_over(&self) {
        self.reset_chat();
        self.set_pin(None);
        self.set_field("");
        self.set_view(View::default());
        // (Not in smoke runs: their query names the plugin itself.)
        if std::env::var_os("BARKLEY_SMOKE").is_none() {
            let keyword = self.ivars().settings.borrow().default_plugin.clone();
            let label = self.ivars().dispatcher.borrow().by_keyword(&keyword).map(|p| p.name().to_string());
            if let Some(label) = label.filter(|_| !keyword.is_empty()) {
                self.set_pin(Some(Pin::new(keyword, label)));
            }
        }
    }

    /// Put the panel on screen as it is, its text selected.
    fn open(&self) {
        let ui = self.ui();
        let started = Instant::now();
        self.ivars().shown.set(true);
        self.ivars().visibility.set(self.ivars().visibility.get() + 1);
        ui.position(self.mtm());
        ui.present();
        ui.panel.makeFirstResponder(Some(&ui.field));
        unsafe { ui.field.selectText(None) };
        eprintln!("barkley: panel shown in {:.2} ms", started.elapsed().as_secs_f64() * 1000.0);
    }

    fn hide(&self) {
        let Some(ui) = self.ivars().ui.get() else { return };
        if !self.ivars().shown.replace(false) {
            return;
        }
        self.ivars().browsing.set(false);
        if self.ivars().answering.take().is_some() {
            ui.field.setEditable(true); // its reply may never come back here
        }
        self.ivars().command_held.set(false);
        self.set_recording(false);
        // Drop what's on its way, unless you'll come back to it. (Refreshing
        // stops by itself: `view_ready` asks for no more while hidden.)
        if !self.restores() {
            self.ivars().token.fetch_add(1, Ordering::SeqCst);
        }
        let token = self.ivars().visibility.get() + 1;
        self.ivars().visibility.set(token);
        ui.dismiss(move || {
            with(|c| {
                if c.ivars().visibility.get() == token {
                    c.ui().panel.orderOut(None);
                }
            });
        });
    }

    fn query_changed(&self) {
        let text = self.ui().field.stringValue().to_string();
        if let Some((plugin, scope)) = self.scope_ids() {
            return self.request(Source::Scoped {
                plugin,
                scope,
                event: Event::Query,
                text,
                files: Vec::new(),
                key: None,
            });
        }
        if self.ivars().pin.borrow().is_none() && self.try_pin(&text) {
            return self.query_changed();
        }
        if self.try_mode(&text) {
            return self.query_changed();
        }
        let pinned = self.ivars().pin.borrow().as_ref().map(|p| (p.keyword.clone(), p.mode_path()));
        if let Some((keyword, modes)) = pinned.filter(|(k, _)| !k.is_empty()) {
            return self.request(Source::Pinned { keyword, modes, text });
        }
        if text.trim().is_empty() {
            self.ivars().token.fetch_add(1, Ordering::SeqCst); // drop in-flight results
            let problems = self.ivars().problems.borrow().clone();
            self.set_view(View::list(problems));
            return;
        }
        self.request(Source::Search(text));
    }

    fn set_view(&self, view: View) {
        let ui = self.ui();
        self.set_recording(view.record && self.ivars().shown.get());
        if self.in_scope() {
            ui.set_chat_input(!view.menu);
        }
        let came_from = self.ivars().came_from.take().filter(|_| view.menu);
        let came_from = came_from.and_then(|label| view.items().iter().position(|it| it.title == label));
        if let Some(text) = &view.input {
            self.set_field(text);
        }
        let items = view.items().to_vec();
        let n = items.len();
        let was_empty = self.ivars().items.borrow().is_empty();
        // A refresh with the same rows keeps the one you moved to.
        let same_rows = {
            let old = self.ivars().items.borrow();
            old.len() == n && old.iter().zip(&items).all(|(a, b)| a.title == b.title)
        };
        let keep = self.ivars().selected.get().filter(|_| same_rows);
        *self.ivars().items.borrow_mut() = items;
        self.ivars().selected.set(None);
        ui.table.reloadData();
        let placeholder = view.suggestion.as_deref().or(view.placeholder.as_deref()).unwrap_or(PLACEHOLDER);
        ui.set_placeholder(placeholder);
        ui.set_footer(view.footer.as_deref());
        ui.show_view(self.mtm(), &view, self.ivars().shown.get());
        // In a chat, rows wait for the arrows, so Enter still submits.
        if let Some(row) = came_from.or(keep) {
            self.select_row(row);
        } else if n > 0 && (view.menu || !self.in_scope()) {
            // The first real row, not a group's header row above it.
            let first = self.ivars().items.borrow().iter().position(|it| !it.header).unwrap_or(0);
            self.select_row(first);
        }
        if n > 0 && was_empty && self.ivars().shown.get() {
            ui.cascade_rows();
        }
        *self.ivars().view.borrow_mut() = view;
    }

    fn select_row(&self, row: usize) {
        let table = &self.ui().table;
        table.selectRowIndexes_byExtendingSelection(&NSIndexSet::indexSetWithIndex(row), false);
        table.scrollRowToVisible(row as NSInteger);
        let old = self.ivars().selected.replace(Some(row));
        self.refresh_rows(&old.into_iter().chain([row]).collect::<Vec<_>>());
    }

    fn move_selection(&self, delta: isize) {
        let n = self.ivars().items.borrow().len() as isize;
        if n == 0 {
            return;
        }
        let cur = self.ui().table.selectedRow();
        let next = (cur + delta).rem_euclid(n);
        self.select_row(next as usize);
    }

    /// In a chat showing choices (rows), a digit typed into the empty input
    /// picks that row, like clicking it. True: it did.
    fn pick_by_number(&self) -> bool {
        if !self.in_chat() {
            return false;
        }
        let text = self.ui().field.stringValue().to_string();
        let Some(n) = text.parse::<usize>().ok().filter(|n| (1..=9).contains(n)) else { return false };
        // Only rows that answer something; others leave the digit as typed text.
        let answers = self
            .ivars()
            .items
            .borrow()
            .get(n - 1)
            .is_some_and(|i| matches!(i.action, Action::Enter { submit: Some(_), .. }));
        if !answers {
            return false;
        }
        self.set_field("");
        self.run_row(n - 1);
        true
    }

    fn run_selected(&self) {
        let row = self.ui().table.selectedRow();
        if row >= 0 {
            self.run_row(row as usize);
        }
    }

    pub fn run_row(&self, row: usize) {
        let Some(item) = self.ivars().items.borrow().get(row).cloned() else { return };
        if self.ivars().answering.get().is_some() {
            return; // one answer at a time
        }
        if self.in_chat() && matches!(item.action, Action::Enter { submit: Some(_), .. }) {
            self.mark_chosen(row);
        }
        if let Action::Enter { plugin, scope, submit } = item.action {
            self.enter(plugin, scope, submit, item.title);
        } else if let Action::Pin(keyword) = &item.action {
            self.pin_keyword(keyword);
        } else if item.action != Action::Nothing {
            self.hide();
            let verb = crate::panel::verb(&item).unwrap_or("Run");
            actions::perform(&item.action, format!("{verb} {}", item.title));
        }
    }

    /// A background action failed: reopen the panel with the reason.
    pub fn action_failed(&self, what: &str, detail: &str) {
        self.reset_chat();
        self.set_pin(None);
        if !self.ivars().shown.get() {
            self.open(); // with the query that failed
        }
        self.ivars().token.fetch_add(1, Ordering::SeqCst); // drop in-flight results
        self.set_view(View::error(format!("{what} failed"), detail));
    }

    /// ⌘A: select the whole query, wherever focus is.
    pub fn select_query(&self) {
        unsafe { self.ui().field.selectText(None) };
    }

    /// Mouse moved over the results: select the row under it, Spotlight-style.
    pub fn hover(&self, window_point: objc2_foundation::NSPoint) {
        let table = &self.ui().table;
        let row = table.rowAtPoint(table.convertPoint_fromView(window_point, None));
        if row >= 0 && self.ivars().selected.get() != Some(row as usize) {
            self.select_row(row as usize);
        }
    }
}

/// Plugins shipped inside the app: `Barkley.app/Contents/Resources/plugins`.
fn bundled_plugin_dirs() -> Vec<std::path::PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.parent()?.join("Resources/plugins")))
        .into_iter()
        .collect()
}

#[cfg(debug_assertions)]
impl Controller {
    /// Debug-only: `BARKLEY_SMOKE="10 km to mi"` shows the panel, runs the query
    /// through the real UI path, logs what rendered, and exits.
    fn smoke_test(&self, query: String) {
        self.show();
        self.set_field(&query);
        self.query_changed();
        // `BARKLEY_SMOKE_KEYS=down,down,enter`: the plugin list's keys, in order.
        let keys = std::env::var("BARKLEY_SMOKE_KEYS").unwrap_or_default();
        for key in keys.split(',').map(str::trim).filter(|k| !k.is_empty()) {
            let cmd = match key {
                "up" => sel!(moveUp:),
                "right" => sel!(moveRight:),
                "enter" => sel!(insertNewline:),
                _ => sel!(moveDown:),
            };
            if !(self.ivars().browsing.get() && self.browse_command(cmd)) && cmd == sel!(moveDown:) {
                self.show_plugins();
            }
            eprintln!("smoke: key {key} → field={:?}", self.ui().field.stringValue().to_string());
        }
        // `BARKLEY_SMOKE_WAIT=<seconds>` for a plugin that's slow to start.
        let wait = std::env::var("BARKLEY_SMOKE_WAIT").ok().and_then(|s| s.parse().ok()).unwrap_or(0.5);
        let block = block2::RcBlock::new(|_t: std::ptr::NonNull<objc2_foundation::NSTimer>| {
            with(|c| {
                let ui = c.ui();
                let f = ui.panel.frame();
                eprintln!(
                    "smoke: key={} visible={} rows={} selected={} frame=({:.0},{:.0} {:.0}x{:.0})",
                    ui.panel.isKeyWindow(),
                    ui.panel.isVisible(),
                    ui.table.numberOfRows(),
                    ui.table.selectedRow(),
                    f.origin.x,
                    f.origin.y,
                    f.size.width,
                    f.size.height
                );
                eprintln!("smoke: pills={:?} field={:?}", c.crumbs(), ui.field.stringValue().to_string());
                for it in c.ivars().items.borrow().iter() {
                    eprintln!("smoke:   {} | {} | {:?} | {:?}", it.title, it.subtitle, it.icon, it.action);
                }
                if let Ok(secs) = std::env::var("BARKLEY_SMOKE_ENTER") {
                    return c.smoke_enter(secs.parse().unwrap_or(10.0));
                }
                if std::env::var_os("BARKLEY_SMOKE_REOPEN").is_some() {
                    return c.smoke_reopen();
                }
                if std::env::var_os("BARKLEY_SMOKE_KEYS").is_none() {
                    c.move_selection(1);
                    eprintln!("smoke: after down, selected={}", ui.table.selectedRow());
                }
                if let Ok(path) = std::env::var("BARKLEY_SMOKE_PNG") {
                    ui.snapshot(&path);
                }
                c.hide();
                let after_hide = block2::RcBlock::new(|_t: std::ptr::NonNull<objc2_foundation::NSTimer>| {
                    with(|c| eprintln!("smoke: after hide, visible={}", c.ui().panel.isVisible()));
                    std::process::exit(0);
                });
                unsafe {
                    objc2_foundation::NSTimer::scheduledTimerWithTimeInterval_repeats_block(0.4, false, &after_hide)
                };
            });
        });
        unsafe { objc2_foundation::NSTimer::scheduledTimerWithTimeInterval_repeats_block(wait, false, &block) };
    }
}

#[cfg(debug_assertions)]
impl Controller {
    /// Debug-only: with `BARKLEY_SMOKE_ENTER=<seconds>`, run the first row that
    /// enters a scope (header rows aside), wait, then log the view (and snapshot) and exit.
    fn smoke_enter(&self, secs: f64) {
        // Never a header row: in the chat plugins that starts a real new chat.
        let enters = |i: &Item| !i.header && matches!(i.action, Action::Enter { .. });
        let Some(row) = self.ivars().items.borrow().iter().position(enters) else {
            eprintln!("smoke: no row enters a scope");
            std::process::exit(1);
        };
        self.run_row(row);
        // `BARKLEY_SMOKE_FILES=a,b`: attach these as if dropped; `BARKLEY_SMOKE_TEXT`: type this.
        if let Ok(files) = std::env::var("BARKLEY_SMOKE_FILES") {
            self.drop_files(files.split(',').map(str::to_string).collect());
        }
        if let Ok(text) = std::env::var("BARKLEY_SMOKE_TEXT") {
            self.set_field(&text);
            self.ui().fit_field(false);
        }
        let block = block2::RcBlock::new(|_t: std::ptr::NonNull<objc2_foundation::NSTimer>| {
            with(|c| {
                let ui = c.ui();
                let f = ui.panel.frame();
                let scope = c.scope_ids().map(|(p, s)| format!("{p}/{s}"));
                eprintln!(
                    "smoke: scope={scope:?} window=({:.0},{:.0} {:.0}x{:.0})",
                    f.origin.x, f.origin.y, f.size.width, f.size.height
                );
                let view = c.ivars().view.borrow();
                eprintln!(
                    "smoke:   busy={} refresh={:?} placeholder={:?}",
                    view.busy, view.refresh_ms, view.placeholder
                );
                for (region, node) in [("above", &view.above), ("below", &view.below)] {
                    if let Some(node) = node {
                        eprintln!("smoke:   {region}: {}", describe(node).replace('\n', " / "));
                    }
                }
                drop(view);
                if let Ok(path) = std::env::var("BARKLEY_SMOKE_PNG") {
                    ui.snapshot(&path);
                }
                if let Ok(steps) = std::env::var("BARKLEY_SMOKE_STEPS") {
                    return c.smoke_steps(steps.split(',').map(str::to_string).collect());
                }
                if std::env::var_os("BARKLEY_SMOKE_BLOCKS").is_some() {
                    return c.smoke_blocks();
                }
                if std::env::var_os("BARKLEY_SMOKE_REOPEN").is_some() {
                    return c.smoke_reopen();
                }
                std::process::exit(0);
            });
        });
        unsafe { objc2_foundation::NSTimer::scheduledTimerWithTimeInterval_repeats_block(secs, false, &block) };
    }

    /// Debug-only (`BARKLEY_SMOKE_STEPS=open,back,back` after `BARKLEY_SMOKE_ENTER`):
    /// open the first row, step back, `row:<title>`, `type:<text>`, `enter`,
    /// `right` or `press:<key code>`, logging the pills (and a snapshot) each time.
    fn smoke_steps(&self, mut steps: Vec<String>) {
        if steps.is_empty() {
            std::process::exit(0);
        }
        let step = steps.remove(0);
        match step.split_once(':') {
            None if step == "open" => self.run_row(0),
            None if step == "enter" || step == "right" => {
                let cmd = if step == "enter" { sel!(insertNewline:) } else { sel!(moveRight:) };
                let editor = self.ui().field.currentEditor().and_then(|e| e.downcast::<NSTextView>().ok());
                self.handle_command(cmd, &editor.expect("the input has focus"));
            }
            Some(("row", title)) => {
                let row = self.ivars().items.borrow().iter().position(|it| it.title == title);
                self.run_row(row.unwrap_or_else(|| panic!("no row {title:?}")));
            }
            Some(("type", text)) => {
                self.set_field(text);
                self.focus_field_at_end();
                self.query_changed();
            }
            // A key code pressed with ⌥⇧, sent only to this app.
            Some(("press", code)) => self.smoke_press(code.parse().expect("a key code")),
            _ => {
                self.step_back();
            }
        }
        let block = block2::RcBlock::new(move |_t: std::ptr::NonNull<objc2_foundation::NSTimer>| {
            with(|c| {
                eprintln!(
                    "smoke: {step} → pills={:?} rows={} selected={:?} recording={} hotkeys={}",
                    c.crumbs(),
                    c.ui().table.numberOfRows(),
                    c.ivars().selected.get().and_then(|r| Some(c.ivars().items.borrow().get(r)?.title.clone())),
                    c.ivars().recorder.borrow().is_some(),
                    c.ivars().hotkeys.borrow().is_some(),
                );
                for it in c.ivars().items.borrow().iter() {
                    eprintln!("smoke:   {} | {} | {:?}", it.title, it.subtitle, it.tag);
                }
                if let Ok(path) = std::env::var("BARKLEY_SMOKE_PNG") {
                    c.ui().snapshot(&path.replace(".png", &format!("-{}.png", steps.len())));
                }
                c.smoke_steps(steps.clone());
            });
        });
        unsafe { objc2_foundation::NSTimer::scheduledTimerWithTimeInterval_repeats_block(0.5, false, &block) };
    }

    fn smoke_press(&self, code: u16) {
        use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSEventType};
        let chars = NSString::from_str("x");
        let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
            NSEventType::KeyDown,
            objc2_foundation::NSPoint::ZERO,
            NSEventModifierFlags::Option | NSEventModifierFlags::Shift,
            0.0,
            self.ui().panel.windowNumber(),
            None,
            &chars,
            &chars,
            false,
            code,
        );
        let app = objc2_app_kit::NSApplication::sharedApplication(self.mtm());
        app.postEvent_atStart(&event.expect("a key event"), false);
    }

    /// Debug-only (`BARKLEY_SMOKE_BLOCKS=1` after `BARKLEY_SMOKE_ENTER`): list the
    /// selectable blocks, select the second-to-last with ↑↑, snapshot, then
    /// quote it with ⌘R and snapshot the multi-line input. Never copies.
    fn smoke_blocks(&self) {
        let ui = self.ui();
        let n = ui.block_count();
        eprintln!("smoke: blocks={n}");
        for i in 0..n {
            eprintln!("smoke:   [{i}] {:?}", ui.block_text(i).unwrap_or_default());
        }
        self.move_block(-1);
        self.move_block(-1);
        eprintln!("smoke: selected={:?}", ui.selected_block());
        let png = std::env::var("BARKLEY_SMOKE_PNG").ok();
        let delayed = move |secs: f64, f: Box<dyn Fn(&Controller)>| {
            let block = block2::RcBlock::new(move |_t: std::ptr::NonNull<objc2_foundation::NSTimer>| with(|c| f(c)));
            unsafe { objc2_foundation::NSTimer::scheduledTimerWithTimeInterval_repeats_block(secs, false, &block) };
        };
        let p1 = png.clone();
        delayed(
            0.4,
            Box::new(move |c| {
                if let Some(p) = &p1 {
                    c.ui().snapshot(&p.replace(".png", "-selected.png"));
                }
                c.quote_block();
                eprintln!("smoke: quote={:?}", c.ivars().quote.borrow());
            }),
        );
        delayed(
            1.0,
            Box::new(move |c| {
                if let Some(p) = &png {
                    c.ui().snapshot(&p.replace(".png", "-quoted.png"));
                }
                if std::env::var_os("BARKLEY_SMOKE_REPLY").is_none() {
                    std::process::exit(0);
                }
                c.set_field("what does this do? one sentence");
                c.submit();
            }),
        );
        let png2 = std::env::var("BARKLEY_SMOKE_PNG").ok();
        delayed(
            12.0,
            Box::new(move |c| {
                if let Some(above) = &c.ivars().view.borrow().above {
                    eprintln!("smoke: after reply: {}", describe(above).replace('\n', " / "));
                }
                if let Some(p) = &png2 {
                    c.ui().snapshot(&p.replace(".png", "-sent.png"));
                }
                std::process::exit(0);
            }),
        );
    }

    /// Debug-only (`BARKLEY_SMOKE_REOPEN=1`, also after `BARKLEY_SMOKE_ENTER`): hide and
    /// reopen the panel, as you would to get back later, then log the rows it shows.
    fn smoke_reopen(&self) {
        self.hide();
        self.show();
        let block = block2::RcBlock::new(|_t: std::ptr::NonNull<objc2_foundation::NSTimer>| {
            with(|c| {
                let ui = c.ui();
                eprintln!(
                    "smoke: reopened, pills={:?} field={:?} scope={:?}",
                    c.crumbs(),
                    ui.field.stringValue().to_string(),
                    c.scope_ids()
                );
                for it in c.ivars().items.borrow().iter() {
                    eprintln!("smoke:   {} | {} | {:?} | {:?}", it.title, it.subtitle, it.tag, it.action);
                }
                if let Ok(path) = std::env::var("BARKLEY_SMOKE_PNG") {
                    ui.snapshot(&path.replace(".png", "-reopened.png"));
                }
                if std::env::var_os("BARKLEY_SMOKE_REOPEN_ENTER").is_some() {
                    c.run_row(0);
                    let block = block2::RcBlock::new(|_t: std::ptr::NonNull<objc2_foundation::NSTimer>| {
                        with(|c| {
                            let view = c.ivars().view.borrow();
                            eprintln!("smoke: back in scope={:?}", c.scope_ids());
                            if let Some(node) = &view.above {
                                eprintln!("smoke:   above: {}", describe(node).replace('\n', " / "));
                            }
                        });
                        std::process::exit(0);
                    });
                    unsafe {
                        objc2_foundation::NSTimer::scheduledTimerWithTimeInterval_repeats_block(1.0, false, &block)
                    };
                    return;
                }
                std::process::exit(0);
            });
        });
        unsafe { objc2_foundation::NSTimer::scheduledTimerWithTimeInterval_repeats_block(1.0, false, &block) };
    }
}

/// Debug: a node tree as one line of text.
#[cfg(debug_assertions)]
fn describe(node: &barkley_core::Node) -> String {
    use barkley_core::Node;
    match node {
        Node::List(items) => format!("list[{}]", items.iter().map(|i| i.title.as_str()).collect::<Vec<_>>().join(", ")),
        Node::Column { children, .. } => {
            format!("column[{}]", children.iter().map(describe).collect::<Vec<_>>().join(" | "))
        }
        Node::Row { children, .. } => {
            format!("row[{}]", children.iter().map(describe).collect::<Vec<_>>().join(" | "))
        }
        Node::Text { text, style, .. } => format!("text({style:?}: {text})"),
        Node::Code { text, .. } => format!("code({text})"),
        Node::Bubble { child, .. } => format!("bubble({})", describe(child)),
        Node::Quote { child } => format!("quote({})", describe(child)),
        Node::Spinner { label } => format!("spinner({})", label.as_deref().unwrap_or("")),
        Node::Image { path, .. } => format!("image({path})"),
        Node::Divider => "divider".into(),
        Node::Unknown => "unknown".into(),
    }
}

thread_local! {
    static CONTROLLER: OnceCell<Retained<Controller>> = const { OnceCell::new() };
}

pub fn set_global(c: Retained<Controller>) {
    CONTROLLER.with(|cell| {
        let _ = cell.set(c);
    });
}

fn with(f: impl FnOnce(&Controller)) {
    CONTROLLER.with(|cell| {
        if let Some(c) = cell.get() {
            f(c);
        }
    });
}

/// Posted by a second launch so the running instance opens its panel.
pub const SHOW_NOTIFICATION: &str = "dev.barkley.Barkley.show";

/// Asks the running instance (if any) to open its panel.
pub fn show_running_instance() {
    let center = NSDistributedNotificationCenter::defaultCenter();
    // SAFETY: plain post with no object or user info.
    unsafe {
        center.postNotificationName_object_userInfo_deliverImmediately(
            &NSString::from_str(SHOW_NOTIFICATION),
            None,
            None,
            true,
        );
    }
}

pub fn toggle_panel() {
    with(Controller::toggle);
}

/// config.toml changed: apply it, staying where you are.
pub fn apply_config() {
    with(|c| c.read_config(false));
}

fn chord_pressed(chord: &str) {
    with(|c| c.chord_pressed(chord));
}

pub fn hide_panel() {
    with(Controller::hide);
}

pub fn set_command_held(held: bool) {
    with(|c| c.set_command_held(held));
}

pub fn run_row(row: usize) {
    with(|c| c.run_row(row));
}

pub fn action_failed(what: &str, detail: &str) {
    with(|c| c.action_failed(what, detail));
}

pub fn select_query() {
    with(Controller::select_query);
}

pub fn hover(window_point: objc2_foundation::NSPoint) {
    with(|c| c.hover(window_point));
}

pub fn view_ready(token: u64, source: Source, view: View) {
    with(|c| c.view_ready(token, source, view));
}

/// At most 3 lines and 240 characters of `text`, with "…" if cut.
fn quote_preview(text: &str) -> String {
    let text = text.trim();
    let mut cut = text.lines().count() > 3;
    let mut out: String = text.lines().take(3).collect::<Vec<_>>().join("\n");
    if out.chars().count() > 240 {
        out = out.chars().take(240).collect::<String>().trim_end().to_string();
        cut = true;
    }
    if cut {
        out.push('…');
    }
    out
}

/// Whether Shift is held in the event being handled (Shift-Enter adds a line).
fn shift_held() -> bool {
    let mtm = MainThreadMarker::new().expect("main thread");
    objc2_app_kit::NSApplication::sharedApplication(mtm)
        .currentEvent()
        .is_some_and(|e| e.modifierFlags().contains(objc2_app_kit::NSEventModifierFlags::Shift))
}

/// ⌃C: empty the input, like a shell. False when it's already empty.
/// Whether the panel takes a drop of files now (only inside a chat).
pub fn accepts_files() -> bool {
    CONTROLLER.with(|cell| cell.get().is_some_and(|c| c.in_chat()))
}

/// ⌘V in a chat with copied files or an image: attach them. False: paste as usual.
pub fn paste_files() -> bool {
    accepts_files() && drop_files(crate::attach::pasted_files())
}

pub fn drop_files(paths: Vec<String>) -> bool {
    CONTROLLER.with(|cell| cell.get().is_some_and(|c| c.drop_files(paths)))
}

pub fn remove_file(index: usize) {
    with(|c| c.remove_file(index));
}

/// How long a picked answer stays marked, at least.
const CHOSEN_MIN: std::time::Duration = std::time::Duration::from_millis(500);

/// The name a view's `keys` use for an editing command, e.g. ⇧⇥ → "shift+tab".
fn key_name(cmd: Sel) -> Option<&'static str> {
    (cmd == sel!(insertBacktab:)).then_some("shift+tab")
}

pub fn clear_input() -> bool {
    CONTROLLER.with(|cell| cell.get().is_some_and(|c| c.clear_input()))
}

pub fn copy_block() -> bool {
    CONTROLLER.with(|cell| cell.get().is_some_and(|c| c.copy_block()))
}

pub fn quote_block() -> bool {
    CONTROLLER.with(|cell| cell.get().is_some_and(|c| c.quote_block()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quote_preview_marks_only_real_cuts() {
        assert_eq!(quote_preview("one\r\ntwo"), "one\ntwo");
        assert_eq!(quote_preview("a\nb\nc\nd"), "a\nb\nc…");
    }
}
