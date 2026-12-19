//! The search panel: a transparent non-activating NSPanel holding one Liquid
//! Glass shape (macOS 26+). With no results it is a capsule search bar; with
//! results it grows downward into a rounded panel, Spotlight-style. In chat
//! mode it grows upward instead, keeping the input under the latest message.

use std::cell::Cell;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{AnyThread, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAnimatablePropertyContainer, NSBackingStoreType, NSBezierPath, NSBox, NSBoxType, NSColor, NSEvent,
    NSEventModifierFlags, NSEventType, NSFocusRingType, NSFont, NSFontWeightMedium, NSFontWeightRegular,
    NSGlassEffectView, NSGlassEffectViewStyle, NSImage, NSImageScaling, NSImageSymbolConfiguration, NSImageView,
    NSLineBreakMode, NSPanel, NSScreen, NSScrollView, NSTableCellView, NSTableColumn, NSTableRowView, NSTableView,
    NSTableViewStyle, NSTextAlignment, NSTextField, NSView, NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
use objc2_quartz_core::CALayer;

use barkley_core::{Action, ChatState, Icon, Item};

use crate::anim;
use crate::chat_view::ChatView;
use crate::controller::{self, Controller};

/// Width of the glass panel.
pub const WIDTH: f64 = 680.0;
/// Transparent border around the glass so its edge highlight and shadow aren't clipped.
const MARGIN: f64 = 24.0;
const WINDOW_W: f64 = WIDTH + 2.0 * MARGIN;
const FIELD_H: f64 = 64.0;
/// Half the bar height: a capsule when collapsed, a soft rounded panel when open.
const CORNER: f64 = FIELD_H / 2.0;
const LIST_PAD: f64 = 8.0;
pub const ROW_H: f64 = 56.0;
const MAX_ROWS: usize = barkley_core::dispatch::MAX_RESULTS;
/// The window spans the screen's full height so the glass can grow down
/// (results) or up (chat); everything outside the glass is transparent and
/// lets clicks through.
const WINDOW_H_FALLBACK: f64 = 900.0;
/// Chat never takes more than this share of the screen height.
const CHAT_MAX_SHARE: f64 = 0.6;

/// Horizontal inset of the selection pill inside the panel.
const PILL_INSET: f64 = 10.0;
const ICON: f64 = 30.0;

define_class!(
    // SAFETY: NSPanel has no subclassing requirements; no Drop impl.
    #[unsafe(super(NSPanel))]
    #[thread_kind = MainThreadOnly]
    #[name = "BarkleyPanel"]
    pub struct Panel;

    impl Panel {
        // Borderless windows refuse key status by default; we need typing.
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key_window(&self) -> bool {
            true
        }

        // ⌘1…⌘9 run the matching row. ⌘A selects the query: as a menu-bar app
        // there is no Edit menu to supply it.
        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> bool {
            if let Some(n) = command_digit(event) {
                controller::run_row(n - 1);
                true
            } else if is_command(event, "a") {
                controller::select_query();
                true
            } else {
                unsafe { msg_send![super(self), performKeyEquivalent: event] }
            }
        }

        // Holding ⌘ reveals the ⌘1…⌘9 hints.
        #[unsafe(method(flagsChanged:))]
        fn flags_changed(&self, event: &NSEvent) {
            let flags = event.modifierFlags() & NSEventModifierFlags::DeviceIndependentFlagsMask;
            controller::set_command_held(flags == NSEventModifierFlags::Command);
            unsafe { msg_send![super(self), flagsChanged: event] }
        }

        // Hover selects. Caught here because the field editor, as first
        // responder, would otherwise swallow mouse-moved events.
        #[unsafe(method(sendEvent:))]
        fn send_event(&self, event: &NSEvent) {
            if event.r#type() == NSEventType::MouseMoved {
                controller::hover(event.locationInWindow());
            }
            unsafe { msg_send![super(self), sendEvent: event] }
        }

        // Esc when the field editor isn't first responder.
        #[unsafe(method(cancelOperation:))]
        fn cancel_operation(&self, _sender: Option<&objc2::runtime::AnyObject>) {
            controller::hide_panel();
        }
    }
);

define_class!(
    // SAFETY: NSView has no subclassing requirements; no Drop impl.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "BarkleyFlippedView"]
    /// Top-left origin, so content stays pinned to the top while the glass
    /// around it changes height.
    struct FlippedView;

    impl FlippedView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }
    }
);

impl FlippedView {
    fn new(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
        unsafe { msg_send![super(Self::alloc(mtm).set_ivars(())), initWithFrame: frame] }
    }
}

define_class!(
    // SAFETY: NSView has no subclassing requirements; no Drop impl.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "BarkleyHairline"]
    /// 1 px line in the system separator colour (re-resolved on appearance change).
    struct Hairline;

    impl Hairline {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            NSColor::separatorColor().setFill();
            NSBezierPath::fillRect(self.bounds());
        }
    }
);

impl Hairline {
    fn new(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
        unsafe { msg_send![super(Self::alloc(mtm).set_ivars(())), initWithFrame: frame] }
    }
}

define_class!(
    // SAFETY: NSTableRowView has no subclassing requirements; no Drop impl.
    #[unsafe(super(NSTableRowView, NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "BarkleyRowView"]
    pub struct RowView;

    impl RowView {
        // Keep normal text colours on the selected row; the pill is subtle.
        #[unsafe(method(isEmphasized))]
        fn is_emphasized(&self) -> bool {
            false
        }

        /// Soft translucent pill instead of the stock accent bar.
        #[unsafe(method(drawSelectionInRect:))]
        fn draw_selection(&self, _dirty: NSRect) {
            let b = self.bounds();
            let r = NSRect::new(
                NSPoint::new(b.origin.x + PILL_INSET, b.origin.y + 2.0),
                NSSize::new(b.size.width - 2.0 * PILL_INSET, b.size.height - 4.0),
            );
            NSColor::labelColor().colorWithAlphaComponent(0.11).setFill();
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(r, 16.0, 16.0).fill();
        }
    }
);

impl RowView {
    pub fn new(mtm: MainThreadMarker) -> Retained<Self> {
        unsafe { msg_send![super(Self::alloc(mtm).set_ivars(())), init] }
    }
}

/// ⌘1…⌘9 → Some(1…9)
fn command_digit(event: &NSEvent) -> Option<usize> {
    let n: usize = command_chars(event)?.parse().ok()?;
    (1..=9).contains(&n).then_some(n)
}

/// ⌘ plus exactly `key` (no other modifiers).
fn is_command(event: &NSEvent, key: &str) -> bool {
    command_chars(event).is_some_and(|c| c.eq_ignore_ascii_case(key))
}

/// The key pressed with ⌘ alone, or None if other modifiers are held.
fn command_chars(event: &NSEvent) -> Option<String> {
    let flags = event.modifierFlags() & NSEventModifierFlags::DeviceIndependentFlagsMask;
    if flags != NSEventModifierFlags::Command {
        return None;
    }
    Some(event.charactersIgnoringModifiers()?.to_string())
}

/// What the glass is currently shaped for.
#[derive(Clone, Copy, PartialEq)]
enum Layout {
    /// Search bar with `n` result rows below it.
    List(usize),
    /// `height` of conversation above the input.
    Chat(f64),
}

pub struct PanelUi {
    pub panel: Retained<Panel>,
    pub field: Retained<NSTextField>,
    pub table: Retained<NSTableView>,
    glass: Retained<NSGlassEffectView>,
    content: Retained<FlippedView>,
    /// Magnifier + field; moves to the bottom of the glass in chat mode.
    bar: Retained<NSView>,
    separator: Retained<Hairline>,
    results: Retained<NSScrollView>,
    chat: ChatView,
    layout: Cell<Layout>,
    /// Right edge of the bar: spins while Claude is still writing.
    busy: Retained<objc2_app_kit::NSProgressIndicator>,
    /// Window height (the screen's visible height).
    win_h: Cell<f64>,
}

impl PanelUi {
    pub fn build(mtm: MainThreadMarker, controller: &Controller) -> Self {
        let rect = NSRect::new(NSPoint::ZERO, NSSize::new(WINDOW_W, WINDOW_H_FALLBACK));
        let style = NSWindowStyleMask::Borderless
            | NSWindowStyleMask::NonactivatingPanel
            | NSWindowStyleMask::FullSizeContentView;
        let panel: Retained<Panel> = unsafe {
            msg_send![
                super(Panel::alloc(mtm).set_ivars(())),
                initWithContentRect: rect,
                styleMask: style,
                backing: NSBackingStoreType::Buffered,
                defer: false,
            ]
        };
        unsafe { panel.setReleasedWhenClosed(false) };
        panel.setFloatingPanel(true);
        panel.setLevel(objc2_app_kit::NSFloatingWindowLevel);
        panel.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::Transient,
        );
        // Fully transparent window; the glass draws its own edge and shadow.
        panel.setOpaque(false);
        panel.setBackgroundColor(Some(&NSColor::clearColor()));
        panel.setHasShadow(false);
        panel.setHidesOnDeactivate(false);
        panel.setAcceptsMouseMovedEvents(true);
        panel.setDelegate(Some(ProtocolObject::from_ref(controller)));

        let root = NSView::initWithFrame(NSView::alloc(mtm), rect);
        root.setWantsLayer(true);
        panel.setContentView(Some(&root));

        let glass = NSGlassEffectView::new(mtm);
        glass.setStyle(NSGlassEffectViewStyle::Regular);
        glass.setCornerRadius(CORNER);
        // Frost it more than the default so text behind doesn't compete with results.
        glass.setTintColor(Some(&NSColor::windowBackgroundColor().colorWithAlphaComponent(0.55)));
        root.addSubview(&glass);

        let content = FlippedView::new(mtm, NSRect::new(NSPoint::ZERO, NSSize::new(WIDTH, FIELD_H)));
        content.setClipsToBounds(true);
        glass.setContentView(Some(&content));

        // Search row.
        let bar = NSView::initWithFrame(NSView::alloc(mtm), NSRect::new(NSPoint::ZERO, NSSize::new(WIDTH, FIELD_H)));
        content.addSubview(&bar);
        if let Some(icon) = symbol("magnifyingglass", 22.0, unsafe { NSFontWeightMedium }) {
            let iv = NSImageView::imageViewWithImage(&icon, mtm);
            iv.setFrame(NSRect::new(NSPoint::new(24.0, (FIELD_H - 28.0) / 2.0), NSSize::new(28.0, 28.0)));
            iv.setContentTintColor(Some(&NSColor::secondaryLabelColor()));
            bar.addSubview(&iv);
        }
        let text_h = 34.0;
        let field = NSTextField::initWithFrame(
            NSTextField::alloc(mtm),
            NSRect::new(NSPoint::new(64.0, (FIELD_H - text_h) / 2.0), NSSize::new(WIDTH - 64.0 - 24.0, text_h)),
        );
        field.setBezeled(false);
        field.setBordered(false);
        field.setDrawsBackground(false);
        field.setFocusRingType(NSFocusRingType::None);
        field.setFont(Some(&NSFont::systemFontOfSize(26.0)));
        field.setPlaceholderString(Some(&NSString::from_str("Woof?")));
        field.setLineBreakMode(NSLineBreakMode::ByTruncatingHead);
        field.setUsesSingleLineMode(true);
        // SAFETY: delegate is weak; the controller lives for the whole process.
        unsafe { field.setDelegate(Some(ProtocolObject::from_ref(controller))) };
        bar.addSubview(&field);

        // Hairline between the query and the results.
        let separator = Hairline::new(mtm, NSRect::new(NSPoint::new(20.0, FIELD_H), NSSize::new(WIDTH - 40.0, 1.0)));
        separator.setAlphaValue(0.0);
        content.addSubview(&separator);

        // Results. Always laid out at full height; the glass reveals as much as needed.
        let table = NSTableView::initWithFrame(NSTableView::alloc(mtm), NSRect::ZERO);
        let column = NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm), &NSString::from_str("main"));
        column.setWidth(WIDTH);
        table.addTableColumn(&column);
        table.setHeaderView(None);
        table.setStyle(NSTableViewStyle::FullWidth);
        table.setIntercellSpacing(NSSize::new(0.0, 0.0));
        table.setRowHeight(ROW_H);
        table.setBackgroundColor(&NSColor::clearColor());
        table.setRefusesFirstResponder(true);
        table.setFocusRingType(NSFocusRingType::None);
        unsafe {
            table.setDataSource(Some(ProtocolObject::from_ref(controller)));
            table.setDelegate(Some(ProtocolObject::from_ref(controller)));
            table.setTarget(Some(controller));
            table.setAction(Some(sel!(rowClicked:)));
        }
        let scroll = NSScrollView::initWithFrame(
            NSScrollView::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, FIELD_H + 1.0 + LIST_PAD), NSSize::new(WIDTH, MAX_ROWS as f64 * ROW_H)),
        );
        scroll.setDocumentView(Some(&table));
        scroll.setDrawsBackground(false);
        scroll.setHasVerticalScroller(false);
        content.addSubview(&scroll);

        let busy = crate::chat_view::spinner(
            mtm,
            NSRect::new(NSPoint::new(WIDTH - 24.0 - 18.0, (FIELD_H - 18.0) / 2.0), NSSize::new(18.0, 18.0)),
        );
        unsafe { busy.stopAnimation(None) };
        bar.addSubview(&busy);

        let chat = ChatView::build(mtm);
        chat.scroll.setHidden(true);
        content.addSubview(&chat.scroll);

        let ui = Self {
            panel,
            field,
            table,
            glass,
            content,
            bar,
            separator,
            results: scroll,
            chat,
            layout: Cell::new(Layout::List(0)),
            busy,
            win_h: Cell::new(WINDOW_H_FALLBACK),
        };
        ui.apply(Layout::List(0), false);
        ui
    }

    /// Grow or shrink the glass to fit `rows`, top edge fixed.
    pub fn fit_rows(&self, rows: usize, animate: bool) {
        self.apply(Layout::List(rows), animate);
    }

    /// Show `state` above the input, growing upward to fit.
    pub fn show_chat(&self, mtm: MainThreadMarker, state: &ChatState, animate: bool) {
        let content_h = self.chat.show(mtm, state);
        let height = content_h.min(self.win_h.get() * CHAT_MAX_SHARE).round();
        self.apply(Layout::Chat(height), animate);
        self.chat.scroll_to_bottom();
        self.set_busy(state.busy);
    }

    fn set_busy(&self, busy: bool) {
        unsafe { if busy { self.busy.startAnimation(None) } else { self.busy.stopAnimation(None) } }
    }

    pub fn in_chat(&self) -> bool {
        matches!(self.layout.get(), Layout::Chat(_))
    }

    /// Back to the search layout; forgets the rendered conversation.
    pub fn leave_chat(&self) {
        self.chat.clear();
        self.set_busy(false);
        self.apply(Layout::List(0), false);
    }

    /// Window-space y of the glass top in list mode: 25 % down the screen.
    fn bar_top(&self) -> f64 {
        (self.win_h.get() * 0.75).round()
    }

    /// Glass frame (window coordinates) and where the bar sits inside it (from the top).
    fn frames(&self, layout: Layout) -> (NSRect, f64) {
        match layout {
            Layout::List(rows) => {
                let h = glass_height(rows);
                (NSRect::new(NSPoint::new(MARGIN, self.bar_top() - h), NSSize::new(WIDTH, h)), 0.0)
            }
            Layout::Chat(chat_h) => {
                let above = if chat_h > 0.0 { chat_h + 1.0 } else { 0.0 };
                let h = above + FIELD_H;
                // Grow upward from the bar; past the screen top, push the bar down instead.
                let top = (self.bar_top() + above).min(self.win_h.get() - MARGIN);
                (NSRect::new(NSPoint::new(MARGIN, top - h), NSSize::new(WIDTH, h)), above)
            }
        }
    }

    fn apply(&self, layout: Layout, animate: bool) {
        let before = self.layout.replace(layout);
        let (frame, bar_y) = self.frames(layout);
        let bounds = NSRect::new(NSPoint::ZERO, frame.size);
        let bar = NSRect::new(NSPoint::new(0.0, bar_y), NSSize::new(WIDTH, FIELD_H));
        let (separator, separator_alpha) = match layout {
            Layout::List(rows) => (FIELD_H, if rows == 0 { 0.0 } else { 1.0 }),
            Layout::Chat(h) => (bar_y - 1.0, if h > 0.0 { 1.0 } else { 0.0 }),
        };
        let separator = NSRect::new(NSPoint::new(20.0, separator), NSSize::new(WIDTH - 40.0, 1.0));
        let chat_frame = NSRect::new(NSPoint::ZERO, NSSize::new(WIDTH, (bar_y - 1.0).max(0.0)));
        self.results.setHidden(matches!(layout, Layout::Chat(_)));
        self.chat.scroll.setHidden(matches!(layout, Layout::List(_)));
        self.chat.scroll.setFrame(chat_frame);

        let mode_change = std::mem::discriminant(&before) != std::mem::discriminant(&layout);
        if !animate || anim::reduce_motion() || before == layout || mode_change {
            self.glass.setFrame(frame);
            self.content.setFrame(bounds);
            self.bar.setFrame(bar);
            self.separator.setFrame(separator);
            self.separator.setAlphaValue(separator_alpha);
            return;
        }
        let (glass, content, bar_view, sep) =
            (self.glass.clone(), self.content.clone(), self.bar.clone(), self.separator.clone());
        let shrinking = frame.size.height < self.glass.frame().size.height;
        anim::group(
            if shrinking { 0.18 } else { 0.26 },
            move || {
                glass.animator().setFrame(frame);
                content.animator().setFrame(bounds);
                bar_view.animator().setFrame(bar);
                sep.animator().setFrame(separator);
                sep.animator().setAlphaValue(separator_alpha);
            },
            || {},
        );
    }

    /// The point the panel pops out of: the centre of the search bar.
    fn pop_anchor(&self) -> (f64, f64) {
        let (frame, bar_y) = self.frames(self.layout.get());
        (MARGIN + WIDTH / 2.0, frame.origin.y + frame.size.height - bar_y - FIELD_H / 2.0)
    }

    fn root_layer(&self) -> Option<Retained<CALayer>> {
        self.panel.contentView()?.layer()
    }

    /// Order front with a springy pop + fade.
    pub fn present(&self) {
        let panel = &self.panel;
        panel.setAlphaValue(0.0);
        panel.makeKeyAndOrderFront(None);
        if !anim::reduce_motion()
            && let Some(layer) = self.root_layer()
        {
            let (x, y) = self.pop_anchor();
            anim::pop_in(&layer, 0.9, x, y);
        }
        let p = panel.clone();
        anim::group(0.14, move || p.animator().setAlphaValue(1.0), || {});
    }

    /// Fade and shrink slightly, then call `done` (which orders the panel out).
    pub fn dismiss(&self, done: impl Fn() + 'static) {
        if !anim::reduce_motion()
            && let Some(layer) = self.root_layer()
        {
            let (x, y) = self.pop_anchor();
            anim::shrink_out(&layer, 0.96, x, y, 0.12);
        }
        let p = self.panel.clone();
        anim::group(0.12, move || p.animator().setAlphaValue(0.0), done);
    }

    /// Fade/slide visible rows in one after another.
    pub fn cascade_rows(&self) {
        if anim::reduce_motion() {
            return;
        }
        for row in 0..self.table.numberOfRows() {
            if let Some(layer) = self.table.rowViewAtRow_makeIfNecessary(row, false).and_then(|v| v.layer()) {
                anim::reveal(&layer, 0.04 + row as f64 * 0.025, -6.0);
            }
        }
    }

    /// Debug: render the panel's view tree (minus the glass blur) to a PNG.
    #[cfg(debug_assertions)]
    pub fn snapshot(&self, path: &str) {
        let view: &NSView = &self.glass;
        let b = view.bounds();
        let Some(rep) = view.bitmapImageRepForCachingDisplayInRect(b) else { return };
        view.cacheDisplayInRect_toBitmapImageRep(b, &rep);
        let props = objc2_foundation::NSDictionary::new();
        if let Some(data) =
            unsafe { rep.representationUsingType_properties(objc2_app_kit::NSBitmapImageFileType::PNG, &props) }
        {
            data.writeToFile_atomically(&NSString::from_str(path), true);
        }
    }

    /// Cover the full height of the screen under the mouse, centred
    /// horizontally; the search bar's top sits 25 % down.
    pub fn position(&self, mtm: MainThreadMarker) {
        let mouse = NSEvent::mouseLocation();
        let screens = NSScreen::screens(mtm);
        let screen = screens.iter().find(|s| point_in_rect(mouse, s.frame())).or_else(|| NSScreen::mainScreen(mtm));
        let Some(screen) = screen else { return };
        let vf = screen.visibleFrame();
        let x = vf.origin.x + (vf.size.width - WINDOW_W) / 2.0;
        self.win_h.set(vf.size.height);
        self.panel
            .setFrame_display(NSRect::new(NSPoint::new(x, vf.origin.y), NSSize::new(WINDOW_W, vf.size.height)), true);
        self.apply(self.layout.get(), false);
    }

    /// Placeholder text: the search prompt, or the reply prompt in chat mode.
    pub fn set_placeholder(&self, text: &str) {
        self.field.setPlaceholderString(Some(&NSString::from_str(text)));
    }
}

fn glass_height(rows: usize) -> f64 {
    if rows == 0 { FIELD_H } else { FIELD_H + 1.0 + 2.0 * LIST_PAD + rows as f64 * ROW_H }
}

fn point_in_rect(p: NSPoint, r: NSRect) -> bool {
    p.x >= r.origin.x && p.x < r.origin.x + r.size.width && p.y >= r.origin.y && p.y < r.origin.y + r.size.height
}

fn symbol(name: &str, point_size: f64, weight: f64) -> Option<Retained<NSImage>> {
    let img = NSImage::imageWithSystemSymbolName_accessibilityDescription(&NSString::from_str(name), None)?;
    let cfg = NSImageSymbolConfiguration::configurationWithPointSize_weight(point_size, weight);
    img.imageWithSymbolConfiguration(&cfg)
}

/// What the right edge of a row shows.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Accessory {
    None,
    /// Selected row: action verb + ↩ badge.
    Enter,
    /// ⌘ held: ⌘N shortcut.
    Shortcut,
}

pub fn verb(item: &Item) -> Option<&str> {
    match &item.action {
        Action::Nothing => None,
        _ if item.verb.is_some() => item.verb.as_deref(),
        Action::OpenUrl(_) => Some("Open"),
        Action::Copy(_) => Some("Copy"),
        Action::Run { .. } => Some("Run"),
        Action::Chat { .. } => Some("Open"),
    }
}

/// Result row: icon, title over subtitle, and an accessory on the right.
pub fn make_cell(
    mtm: MainThreadMarker,
    item: &Item,
    row: usize,
    width: f64,
    accessory: Accessory,
) -> Retained<NSTableCellView> {
    let cell = NSTableCellView::initWithFrame(
        NSTableCellView::alloc(mtm),
        NSRect::new(NSPoint::ZERO, NSSize::new(width, ROW_H)),
    );
    let icon_x = PILL_INSET + 14.0;
    // Icon column is always reserved so titles line up across rows.
    let text_x = icon_x + ICON + 14.0;
    let right = width - PILL_INSET - 14.0;

    if let Some(image) = item.icon.as_ref().and_then(icon_image) {
        let iv = NSImageView::imageViewWithImage(&image, mtm);
        iv.setFrame(NSRect::new(NSPoint::new(icon_x, (ROW_H - ICON) / 2.0), NSSize::new(ICON, ICON)));
        iv.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
        let tint = if item.is_error { NSColor::systemRedColor() } else { NSColor::labelColor() };
        iv.setContentTintColor(Some(&tint));
        cell.addSubview(&iv);
    }

    // Accessory first, so the text knows how much room is left.
    let mut text_right = right;
    match (accessory, verb(item)) {
        (Accessory::Enter, Some(verb)) => {
            let badge = key_badge(mtm, "\u{21a9}", right);
            let badge_x = badge.frame().origin.x;
            cell.addSubview(&badge);
            let l = label(mtm, verb, 13.0, NSRect::new(NSPoint::new(badge_x - 108.0, 19.0), NSSize::new(100.0, 18.0)));
            l.setTextColor(Some(&NSColor::secondaryLabelColor()));
            l.setAlignment(NSTextAlignment::Right);
            cell.addSubview(&l);
            text_right = badge_x - 60.0;
        }
        (Accessory::Shortcut, _) if row < 9 => {
            let badge = key_badge(mtm, &format!("\u{2318}{}", row + 1), right);
            text_right = badge.frame().origin.x - 12.0;
            cell.addSubview(&badge);
        }
        _ => {
            if let Some(tag) = &item.tag {
                let badge = key_badge(mtm, tag, right);
                text_right = badge.frame().origin.x - 12.0;
                cell.addSubview(&badge);
            }
        }
    }
    let text_w = (text_right - text_x).max(40.0);

    let title = label(mtm, &item.title, 17.0, NSRect::new(NSPoint::new(text_x, 28.0), NSSize::new(text_w, 22.0)));
    if item.is_error {
        title.setTextColor(Some(&NSColor::systemRedColor()));
    }
    cell.addSubview(&title);
    unsafe { cell.setTextField(Some(&title)) };

    if !item.subtitle.is_empty() {
        let subtitle =
            label(mtm, &item.subtitle, 13.0, NSRect::new(NSPoint::new(text_x, 9.0), NSSize::new(text_w, 18.0)));
        subtitle.setTextColor(Some(&NSColor::secondaryLabelColor()));
        cell.addSubview(&subtitle);
    } else {
        title.setFrameOrigin(NSPoint::new(text_x, (ROW_H - 22.0) / 2.0));
    }
    cell
}

/// Small rounded key cap, right-aligned at `right`.
fn key_badge(mtm: MainThreadMarker, text: &str, right: f64) -> Retained<NSBox> {
    let w = 14.0 + 9.0 * text.chars().count() as f64;
    let h = 22.0;
    let b = NSBox::initWithFrame(
        NSBox::alloc(mtm),
        NSRect::new(NSPoint::new(right - w, (ROW_H - h) / 2.0), NSSize::new(w, h)),
    );
    b.setBoxType(NSBoxType::Custom);
    b.setBorderWidth(0.0);
    b.setCornerRadius(6.0);
    b.setFillColor(&NSColor::labelColor().colorWithAlphaComponent(0.1));
    b.setContentViewMargins(NSSize::new(0.0, 0.0));
    b.setTitlePosition(objc2_app_kit::NSTitlePosition::NoTitle);
    let l = label(mtm, text, 12.5, NSRect::new(NSPoint::new(0.0, 3.0), NSSize::new(w, 16.0)));
    l.setFont(Some(&NSFont::systemFontOfSize_weight(12.5, unsafe { NSFontWeightMedium })));
    l.setTextColor(Some(&NSColor::secondaryLabelColor()));
    l.setAlignment(NSTextAlignment::Center);
    b.addSubview(&l);
    b
}

fn icon_image(icon: &Icon) -> Option<Retained<NSImage>> {
    match icon {
        Icon::Symbol(name) => symbol(name, 20.0, unsafe { NSFontWeightRegular }),
        Icon::File(path) => {
            let path = NSString::from_str(&path.to_string_lossy());
            NSImage::initWithContentsOfFile(NSImage::alloc(), &path)
        }
    }
}

fn label(mtm: MainThreadMarker, text: &str, size: f64, frame: NSRect) -> Retained<NSTextField> {
    let l = NSTextField::labelWithString(&NSString::from_str(text), mtm);
    l.setFrame(frame);
    l.setFont(Some(&NSFont::systemFontOfSize(size)));
    l.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    l
}
