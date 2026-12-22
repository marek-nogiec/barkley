//! The search panel: a transparent non-activating NSPanel holding one Liquid
//! Glass shape (macOS 26+). With no results it is a capsule search bar; with
//! results it grows downward into a rounded panel, Spotlight-style. A plugin's
//! view can also fill a region above the input: the glass then grows upward.

use std::cell::{Cell, RefCell};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAnimatablePropertyContainer, NSAttributedStringNSExtendedStringDrawing, NSBackingStoreType, NSBezelStyle,
    NSBezierPath, NSBox, NSBoxType, NSButton, NSColor, NSDragOperation, NSDraggingDestination, NSDraggingInfo, NSEvent,
    NSEventModifierFlags, NSEventType, NSFocusRingType, NSFont, NSFontAttributeName, NSFontWeightMedium,
    NSFontWeightRegular, NSFontWeightSemibold, NSForegroundColorAttributeName, NSGlassEffectView,
    NSGlassEffectViewStyle, NSImage, NSImageScaling, NSImageSymbolConfiguration, NSImageView, NSLineBreakMode,
    NSMutableParagraphStyle, NSPanel, NSParagraphStyleAttributeName, NSPasteboardTypeFileURL, NSScreen, NSScrollView,
    NSStringDrawingOptions, NSTableCellView, NSTableColumn, NSTableRowView, NSTableView, NSTableViewStyle,
    NSTextAlignment, NSTextField, NSTextView, NSView, NSViewBoundsDidChangeNotification, NSWindowCollectionBehavior,
    NSWindowStyleMask,
};
use objc2_foundation::{
    NSArray, NSAttributedString, NSDictionary, NSNotificationCenter, NSPoint, NSRange, NSRect, NSSize, NSString,
};
use objc2_quartz_core::CALayer;

use barkley_core::{Action, Icon, Item, Node, Status, View};

use crate::controller::{self, Controller};
use crate::render::{self, Region};
use crate::{anim, attach};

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
/// Room above the first row of a group for its name.
pub const HEADER_H: f64 = 30.0;
/// What each subtitle line after the first adds to a row.
const SUBTITLE_LINE_H: f64 = 17.0;
/// A group header that is a row of its own (`Item::header`): selectable.
pub const HEADER_ROW_H: f64 = 38.0;
const MAX_ROWS: usize = barkley_core::dispatch::MAX_RESULTS;
/// The window spans the screen's full height so the glass can grow down
/// (results) or up (chat); everything outside the glass is transparent and
/// lets clicks through.
const WINDOW_H_FALLBACK: f64 = 900.0;
/// Neither region takes more than this share of the screen height.
const REGION_MAX_SHARE: f64 = 0.6;

/// Where the query text starts (after the magnifier), and its height.
const FIELD_X: f64 = 64.0;
const FIELD_TEXT_H: f64 = 34.0;
/// The input grows to about 6 lines, then scrolls.
const FIELD_TEXT_MAX: f64 = 190.0;
/// The plugin pill left of the query.
const PILL_H: f64 = 30.0;
const PILL_PAD: f64 = 12.0;
/// The input's text: big for search, smaller with roomy lines in a chat.
const SEARCH_FONT: f64 = 26.0;
const CHAT_FONT: f64 = 18.0;
const CHAT_LINE_HEIGHT: f64 = 1.3;
/// How much of the window background tints the glass: search, and chats.
const GLASS_TINT: f64 = 0.55;
/// The glass tint's gray in dark mode (0 black, 1 white): charcoal, between
/// the window background (0.09) and a soft gray (0.28), so the panel reads
/// gray rather than black.
const GLASS_GRAY_DARK: f64 = 0.18;
/// In light mode: the light window background.
const GLASS_GRAY_LIGHT: f64 = 0.93;

/// The glass tint at `alpha`, gray for dark or light mode as the panel's
/// appearance changes.
/// Text-colored ink at `alpha` (black in light mode, white in dark) that
/// follows appearance changes. `labelColor().colorWithAlphaComponent` gets
/// fixed to the appearance it was made in, so a chat built in dark mode stayed
/// white after the switch to light.
pub fn label_alpha(alpha: f64) -> Retained<NSColor> {
    let provider = block2::RcBlock::new(move |appearance: std::ptr::NonNull<objc2_app_kit::NSAppearance>| {
        let white = if is_dark(unsafe { appearance.as_ref() }) { 1.0 } else { 0.0 };
        let color = Retained::autorelease_return(NSColor::colorWithWhite_alpha(white, alpha));
        std::ptr::NonNull::new(color).expect("a color")
    });
    // SAFETY: the provider returns a valid, autoreleased color.
    unsafe { NSColor::colorWithName_dynamicProvider(None, &provider) }
}

fn is_dark(appearance: &objc2_app_kit::NSAppearance) -> bool {
    let names = objc2_foundation::NSArray::from_slice(&[unsafe { objc2_app_kit::NSAppearanceNameAqua }, unsafe {
        objc2_app_kit::NSAppearanceNameDarkAqua
    }]);
    let best = appearance.bestMatchFromAppearancesWithNames(&names);
    best.is_some_and(|n| &*n == unsafe { objc2_app_kit::NSAppearanceNameDarkAqua })
}

fn glass_tint(alpha: f64) -> Retained<NSColor> {
    let provider = block2::RcBlock::new(move |appearance: std::ptr::NonNull<objc2_app_kit::NSAppearance>| {
        let white = if is_dark(unsafe { appearance.as_ref() }) { GLASS_GRAY_DARK } else { GLASS_GRAY_LIGHT };
        let color = Retained::autorelease_return(NSColor::colorWithWhite_alpha(white, alpha));
        std::ptr::NonNull::new(color).expect("a color")
    });
    // SAFETY: the provider returns a valid, autoreleased color.
    unsafe { NSColor::colorWithName_dynamicProvider(None, &provider) }
}
/// Room under an expanded input's text (or its files), like the top of the panel's content.
const INPUT_BOTTOM: f64 = 16.0;
/// The line under the input (a view's `footer`).
const FOOTER_H: f64 = 16.0;
/// Room between the input's last line and the footer under it.
const FOOTER_GAP: f64 = 10.0;
/// The expanded input's header strip, and the icon and pill in it.
const STRIP_H: f64 = 32.0;
const ICON_SMALL: f64 = 15.0;
const PILL_H_SMALL: f64 = 20.0;
const PILL_PAD_SMALL: f64 = 8.0;
/// Between pills, and the widest one in the strip (a longer label is cut off).
const PILL_GAP: f64 = 6.0;
const PILL_MAX_W: f64 = 200.0;

/// Horizontal inset of the selection pill inside the panel.
const PILL_INSET: f64 = 10.0;
const ICON: f64 = 30.0;
/// A status dot without an icon.
const DOT: f64 = 9.0;
/// Trees: how far each level moves right, the connecting lines' width and
/// their gap to an icon. Deeper rows than `MAX_DEPTH` don't move further.
const TREE_STEP: f64 = 36.0;
const TREE_LINE: f64 = 1.5;
const TREE_GAP: f64 = 4.0;
const MAX_DEPTH: u32 = 6;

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
        // there is no Edit menu to supply it. With a block selected, ⌘C copies
        // it and ⌘R quotes it in the input. In a chat, ⌘V with a copied file or
        // image attaches it.
        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> bool {
            if let Some(n) = command_digit(event) {
                controller::run_row(n - 1);
                true
            } else if is_command(event, "a") {
                controller::select_query();
                true
            } else if (is_command(event, "c") && controller::copy_block())
                || (is_command(event, "r") && controller::quote_block())
                || (is_control(event, "c") && controller::clear_input())
                || (is_command(event, "v") && controller::paste_files())
            {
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

    unsafe impl NSObjectProtocol for FlippedView {}

    // Only the panel's content registers for drags: files dropped there are
    // attached to the next message in a chat.
    unsafe impl NSDraggingDestination for FlippedView {
        #[unsafe(method(draggingEntered:))]
        fn dragging_entered(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
            Self::drop_operation(sender)
        }

        #[unsafe(method(draggingUpdated:))]
        fn dragging_updated(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
            Self::drop_operation(sender)
        }

        #[unsafe(method(performDragOperation:))]
        fn perform_drag_operation(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> bool {
            controller::drop_files(attach::dragged_files(sender).iter().map(|p| attach::keep(p)).collect())
        }
    }
);

impl FlippedView {
    fn drop_operation(sender: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
        if controller::accepts_files() && !attach::dragged_files(sender).is_empty() {
            NSDragOperation::Copy
        } else {
            NSDragOperation::None
        }
    }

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
    #[ivars = f64]
    /// Its ivar: the height of the group header above the row.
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
            // Only the row itself, not a group header above it.
            let b = self.bounds();
            let h = b.size.height - self.ivars();
            let y = if self.isFlipped() { b.origin.y + b.size.height - h } else { b.origin.y };
            let r = NSRect::new(
                NSPoint::new(b.origin.x + PILL_INSET, y + 2.0),
                NSSize::new(b.size.width - 2.0 * PILL_INSET, h - 4.0),
            );
            let radius = 16.0_f64.min((h - 4.0) / 2.0);
            label_alpha(0.11).setFill();
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(r, radius, radius).fill();
        }
    }
);

impl RowView {
    pub fn new(mtm: MainThreadMarker, header: f64) -> Retained<Self> {
        unsafe { msg_send![super(Self::alloc(mtm).set_ivars(header)), init] }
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

/// ⌃ plus exactly `key` (no other modifiers).
fn is_control(event: &NSEvent, key: &str) -> bool {
    let flags = event.modifierFlags() & NSEventModifierFlags::DeviceIndependentFlagsMask;
    flags == NSEventModifierFlags::Control
        && event.charactersIgnoringModifiers().is_some_and(|c| c.to_string().eq_ignore_ascii_case(key))
}

/// The key pressed with ⌘ alone, or None if other modifiers are held.
fn command_chars(event: &NSEvent) -> Option<String> {
    let flags = event.modifierFlags() & NSEventModifierFlags::DeviceIndependentFlagsMask;
    if flags != NSEventModifierFlags::Command {
        return None;
    }
    Some(event.charactersIgnoringModifiers()?.to_string())
}

/// One step of where the input is.
struct Pill {
    view: Retained<NSBox>,
    label: Retained<NSTextField>,
}

impl Pill {
    fn new(mtm: MainThreadMarker, text: &str) -> Self {
        let view = NSBox::initWithFrame(NSBox::alloc(mtm), NSRect::ZERO);
        view.setBoxType(NSBoxType::Custom);
        view.setBorderWidth(0.0);
        view.setFillColor(&NSColor::controlAccentColor().colorWithAlphaComponent(0.22));
        view.setContentViewMargins(NSSize::new(0.0, 0.0));
        view.setTitlePosition(objc2_app_kit::NSTitlePosition::NoTitle);
        let label = label(mtm, text, 17.0, NSRect::ZERO);
        view.addSubview(&label);
        Self { view, label }
    }

    /// Put it at `x`: small in the strip, or big beside the text. Returns its width.
    fn place(&self, x: f64, small: bool) -> f64 {
        let (font, h, pad, label_h, bar_h) = if small {
            (12.0, PILL_H_SMALL, PILL_PAD_SMALL, 16.0, STRIP_H)
        } else {
            (17.0, PILL_H, PILL_PAD, 22.0, FIELD_H)
        };
        self.label.setFont(Some(&NSFont::systemFontOfSize_weight(font, unsafe { NSFontWeightMedium })));
        let text_w = self.label.cell().map_or(80.0, |c| c.cellSize().width).ceil();
        let w = if small { (text_w + 2.0 * pad).min(PILL_MAX_W) } else { text_w + 2.0 * pad };
        self.view.setCornerRadius(h / 2.0);
        self.view.setFrame(NSRect::new(NSPoint::new(x, (bar_h - h) / 2.0), NSSize::new(w, h)));
        self.label.setFrame(NSRect::new(NSPoint::new(pad, (h - label_h) / 2.0), NSSize::new(w - 2.0 * pad, label_h)));
        self.view.setHidden(false);
        w
    }
}

/// Lay `pills` out in the strip from `x`. When they don't all fit before
/// `right`, the ones after the first give way: the plugin and the latest steps stay.
fn place_crumbs(pills: &[Pill], x: f64, right: f64) {
    let widths: Vec<f64> = pills.iter().map(|p| p.place(x, true) + PILL_GAP).collect();
    let skip = crumbs_to_skip(&widths, right - x + PILL_GAP);
    let mut x = x;
    for (i, pill) in pills.iter().enumerate() {
        if (1..=skip).contains(&i) {
            pill.view.setHidden(true);
        } else {
            x += pill.place(x, true) + PILL_GAP;
        }
    }
}

/// How many pills after the first to leave out so the rest fit in `room`.
fn crumbs_to_skip(widths: &[f64], room: f64) -> usize {
    let mut total: f64 = widths.iter().sum();
    let mut skip = 0;
    while total > room && skip + 2 < widths.len() {
        skip += 1;
        total -= widths[skip];
    }
    skip
}

/// What the glass is currently shaped for.
#[derive(Clone, Copy, PartialEq)]
struct Layout {
    /// Height of the region above the input (0 = none).
    above: f64,
    below: Below,
    /// Height of the input bar (grows with multi-line input).
    bar: f64,
    /// Height of the quote card on top of the bar (0 = none).
    quote: f64,
}

#[derive(Clone, Copy, PartialEq)]
enum Below {
    /// The selectable result list, this tall (headers included).
    Rows(f64),
    /// Any other element tree, this tall.
    Height(f64),
}

const EMPTY: Layout = Layout { above: 0.0, below: Below::Rows(0.0), bar: FIELD_H, quote: 0.0 };

/// Where everything goes for one layout.
struct Frames {
    glass: NSRect,
    /// Distances from the top of the glass.
    bar_y: f64,
    below_y: f64,
    below_h: f64,
}

pub struct PanelUi {
    pub panel: Retained<Panel>,
    pub field: Retained<NSTextField>,
    pub table: Retained<NSTableView>,
    glass: Retained<NSGlassEffectView>,
    content: Retained<FlippedView>,
    /// Magnifier + field; sits under the `above` region.
    bar: Retained<FlippedView>,
    separator_above: Retained<Hairline>,
    separator_below: Retained<Hairline>,
    results: Retained<NSScrollView>,
    above: Region,
    below: Region,
    /// What a reply will quote, shown above the input.
    quote: Region,
    layout: Cell<Layout>,
    /// Where the input is, outermost first: the plugin it's pinned to, then its
    /// modes and what's open. One sits left of the field; more get the strip.
    pills: RefCell<Vec<Pill>>,
    /// Right edge of the bar: spins while the view says it's busy.
    busy: Retained<objc2_app_kit::NSProgressIndicator>,
    /// The magnifier left of the field (small, in the header strip, when expanded).
    search_icon: Retained<NSImageView>,
    /// Expanded input (more than one line, or files attached): a tinted strip
    /// across the top holds the icon and the pill, so the text gets the full width.
    strip: Retained<NSBox>,
    /// Under the text: the dropped files as chips, on a rounded tray.
    tray: Retained<FlippedView>,
    tray_bg: Retained<NSBox>,
    chips: RefCell<Vec<Retained<attach::Chip>>>,
    /// In a chat the input is smaller text with roomier lines (search stays big).
    chat_input: Cell<bool>,
    /// The rows are taller than their room, so the list scrolls.
    rows_clipped: Cell<bool>,
    /// A small line under the input (the view's `footer`), hidden without one.
    footer: Retained<NSTextField>,
    /// Window height (the screen's visible height).
    win_h: Cell<f64>,
    /// Over the bottom of `above` once you've scrolled up: jumps back down.
    to_bottom: Retained<NSButton>,
}

/// Scrolled further than this from the end of `above`: stop following new
/// content and offer the back-to-bottom button.
const FOLLOW_SLACK: f64 = 40.0;
const TO_BOTTOM: f64 = 30.0;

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
        glass.setTintColor(Some(&glass_tint(GLASS_TINT)));
        root.addSubview(&glass);

        let content = FlippedView::new(mtm, NSRect::new(NSPoint::ZERO, NSSize::new(WIDTH, FIELD_H)));
        content.setClipsToBounds(true);
        glass.setContentView(Some(&content));

        // Search row.
        // Flipped: everything in it is placed from the top (`arrange_bar`).
        let bar = FlippedView::new(mtm, NSRect::new(NSPoint::ZERO, NSSize::new(WIDTH, FIELD_H)));
        content.addSubview(&bar);
        let strip = NSBox::initWithFrame(NSBox::alloc(mtm), NSRect::ZERO);
        strip.setBoxType(NSBoxType::Custom);
        strip.setBorderWidth(0.0);
        strip.setFillColor(&label_alpha(0.05));
        strip.setTitlePosition(objc2_app_kit::NSTitlePosition::NoTitle);
        strip.setHidden(true);
        bar.addSubview(&strip);
        let icon = symbol("magnifyingglass", 22.0, unsafe { NSFontWeightMedium }).expect("SF Symbol magnifyingglass");
        let search_icon = NSImageView::imageViewWithImage(&icon, mtm);
        search_icon.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
        search_icon.setContentTintColor(Some(&NSColor::secondaryLabelColor()));
        bar.addSubview(&search_icon);
        let field = NSTextField::initWithFrame(
            NSTextField::alloc(mtm),
            NSRect::new(
                NSPoint::new(FIELD_X, (FIELD_H - FIELD_TEXT_H) / 2.0),
                NSSize::new(WIDTH - FIELD_X - 24.0 - 18.0 - 8.0, FIELD_TEXT_H),
            ),
        );
        field.setBezeled(false);
        field.setBordered(false);
        field.setDrawsBackground(false);
        field.setFocusRingType(NSFocusRingType::None);
        field.setFont(Some(&NSFont::systemFontOfSize(SEARCH_FONT)));
        field.setPlaceholderString(Some(&NSString::from_str("Woof?")));
        // Multi-line: Shift/⌥-Enter adds a line, and the bar grows with it.
        field.setUsesSingleLineMode(false);
        field.setLineBreakMode(NSLineBreakMode::ByWordWrapping);
        if let Some(cell) = field.cell() {
            cell.setWraps(true);
            cell.setScrollable(false);
        }
        // SAFETY: delegate is weak; the controller lives for the whole process.
        unsafe { field.setDelegate(Some(ProtocolObject::from_ref(controller))) };
        bar.addSubview(&field);

        // Hairlines between the input and each region.
        let hairline = || {
            let h = Hairline::new(mtm, NSRect::new(NSPoint::new(20.0, 0.0), NSSize::new(WIDTH - 40.0, 1.0)));
            h.setAlphaValue(0.0);
            content.addSubview(&h);
            h
        };
        let (separator_above, separator_below) = (hairline(), hairline());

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

        let busy = render::spinner(
            mtm,
            NSRect::new(NSPoint::new(WIDTH - 24.0 - 18.0, (FIELD_H - 18.0) / 2.0), NSSize::new(18.0, 18.0)),
        );
        unsafe { busy.stopAnimation(None) };
        bar.addSubview(&busy);

        let footer = label(mtm, "", 12.0, NSRect::ZERO);
        footer.setTextColor(Some(&NSColor::secondaryLabelColor()));
        footer.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        footer.setHidden(true);
        bar.addSubview(&footer);

        let tray = FlippedView::new(mtm, NSRect::ZERO);
        let tray_bg = NSBox::initWithFrame(NSBox::alloc(mtm), NSRect::ZERO);
        tray_bg.setBoxType(NSBoxType::Custom);
        tray_bg.setBorderWidth(0.0);
        tray_bg.setCornerRadius(12.0);
        tray_bg.setFillColor(&label_alpha(0.05));
        tray_bg.setTitlePosition(objc2_app_kit::NSTitlePosition::NoTitle);
        tray.addSubview(&tray_bg);
        tray.setHidden(true);
        bar.addSubview(&tray);

        // Files dropped anywhere on the panel land in the tray; the field
        // would otherwise take them as text.
        content.registerForDraggedTypes(&NSArray::from_slice(&[unsafe { NSPasteboardTypeFileURL }]));
        field.unregisterDraggedTypes();

        let (above, below) = (Region::new(mtm), Region::new(mtm));
        content.addSubview(&above.scroll);
        content.addSubview(&below.scroll);
        let quote = Region::with_padding(mtm, 10.0);
        content.addSubview(&quote.scroll);

        let to_bottom = unsafe {
            NSButton::buttonWithImage_target_action(
                &symbol("arrow.down", 13.0, NSFontWeightSemibold).expect("SF Symbol arrow.down"),
                Some(controller),
                Some(sel!(scrollToBottom:)),
                mtm,
            )
        };
        to_bottom.setBezelStyle(NSBezelStyle::Glass);
        to_bottom.setBordered(true);
        to_bottom.setHidden(true);
        content.addSubview(&to_bottom);
        // Scrolling `above` (wheel, trackpad, selection) updates the button.
        let clip = above.scroll.contentView();
        clip.setPostsBoundsChangedNotifications(true);
        unsafe {
            NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
                controller,
                sel!(aboveScrolled:),
                Some(NSViewBoundsDidChangeNotification),
                Some(&clip),
            );
        }

        let ui = Self {
            panel,
            field,
            table,
            glass,
            content,
            bar,
            separator_above,
            separator_below,
            results: scroll,
            above,
            below,
            quote,
            layout: Cell::new(EMPTY),
            pills: RefCell::new(Vec::new()),
            busy,
            search_icon,
            strip,
            tray,
            tray_bg,
            chips: RefCell::new(Vec::new()),
            chat_input: Cell::new(false),
            rows_clipped: Cell::new(false),
            footer,
            win_h: Cell::new(WINDOW_H_FALLBACK),
            to_bottom,
        };
        ui.apply(EMPTY, false);
        ui
    }

    /// Shape the glass for `view`. The controller has already loaded the
    /// table with the view's selectable rows.
    pub fn show_view(&self, mtm: MainThreadMarker, view: &View, animate: bool) {
        let max = (self.win_h.get() * REGION_MAX_SHARE).round();
        // Follow new content only if you were already at the end of it.
        let follow = self.layout.get().above <= 0.0 || self.above.distance_from_bottom() <= FOLLOW_SLACK;
        let above = match &view.above {
            Some(node) => self.above.show(mtm, node).min(max),
            None => {
                self.above.clear();
                0.0
            }
        };
        let below = match &view.below {
            None | Some(Node::List(_)) => {
                self.below.clear();
                let rows: f64 = (0..view.items().len()).map(|i| row_height(view.items(), i)).sum();
                let room = self.rows_room(above);
                self.rows_clipped.set(rows > room);
                Below::Rows(rows.min(room))
            }
            Some(node) => Below::Height(self.below.show(mtm, node).min(max)),
        };
        self.apply(Layout { above, below, ..self.layout.get() }, animate);
        // Follow the newest content, unless you scrolled up (a selected block
        // you moved to scrolls you up too).
        if follow {
            self.above.scroll_to_bottom();
        }
        self.update_to_bottom();
        unsafe { if view.busy { self.busy.startAnimation(None) } else { self.busy.stopAnimation(None) } }
    }

    /// Show the back-to-bottom button when `above` is scrolled up from its end.
    pub fn update_to_bottom(&self) {
        let h = self.layout.get().above;
        let away = h > 0.0 && self.above.distance_from_bottom() > FOLLOW_SLACK;
        if away {
            let size = NSSize::new(TO_BOTTOM, TO_BOTTOM);
            self.to_bottom.setFrame(NSRect::new(NSPoint::new((WIDTH - TO_BOTTOM) / 2.0, h - TO_BOTTOM - 10.0), size));
        }
        self.to_bottom.setHidden(!away);
    }

    /// Jump `above` to its newest content.
    pub fn scroll_above_to_bottom(&self) {
        self.above.scroll_to_bottom();
        self.update_to_bottom();
    }

    /// Show where the input is as pills, one per step in.
    pub fn set_pills(&self, mtm: MainThreadMarker, labels: &[String]) {
        {
            let mut pills = self.pills.borrow_mut();
            for pill in pills.drain(..) {
                pill.view.removeFromSuperview();
            }
            pills.extend(labels.iter().map(|l| Pill::new(mtm, l)));
            for pill in pills.iter() {
                self.bar.addSubview(&pill.view);
            }
        }
        self.fit_field(false);
    }

    /// Show `files` as chips in the tray under the text (none: no tray).
    pub fn set_files(&self, mtm: MainThreadMarker, files: &[String]) {
        for chip in self.chips.borrow_mut().drain(..) {
            chip.removeFromSuperview();
        }
        let chips: Vec<_> = files.iter().enumerate().map(|(i, f)| attach::Chip::new(mtm, f, i)).collect();
        for chip in &chips {
            self.tray.addSubview(chip);
        }
        *self.chips.borrow_mut() = chips;
        self.fit_field(false);
    }

    /// Whether `p` (screen coordinates) is on the glass.
    pub fn contains_screen_point(&self, p: NSPoint) -> bool {
        let origin = self.panel.frame().origin;
        let g = self.glass.frame();
        let (x, y) = (p.x - origin.x - g.origin.x, p.y - origin.y - g.origin.y);
        self.panel.isVisible() && (0.0..=g.size.width).contains(&x) && (0.0..=g.size.height).contains(&y)
    }

    /// The line under the input, or none.
    pub fn set_footer(&self, text: Option<&str>) {
        let text = text.filter(|t| !t.is_empty());
        if text.is_none() && self.footer.isHidden() {
            return;
        }
        self.footer.setStringValue(&NSString::from_str(text.unwrap_or_default()));
        self.footer.setHidden(text.is_none());
        self.fit_field(false);
    }

    /// Chat input (smaller, roomier text) or search input (big).
    pub fn set_chat_input(&self, on: bool) {
        if self.chat_input.replace(on) == on {
            return;
        }
        let size = if on { CHAT_FONT } else { SEARCH_FONT };
        self.field.setFont(Some(&NSFont::systemFontOfSize(size)));
        // Chats are for reading: less of what's behind shows through.
        // `[chat] glass_opacity` and `glass_color` in config.toml.
        let chat = crate::render::chat_style();
        let tint = match chat.glass_rgb().filter(|_| on) {
            Some((r, g, b)) => NSColor::colorWithSRGBRed_green_blue_alpha(r, g, b, chat.glass_opacity),
            None => glass_tint(if on { chat.glass_opacity } else { GLASS_TINT }),
        };
        self.glass.setTintColor(Some(&tint));
        self.fit_field(false);
    }

    fn input_paragraph(&self) -> Retained<NSMutableParagraphStyle> {
        let para = NSMutableParagraphStyle::new();
        para.setLineHeightMultiple(if self.chat_input.get() { CHAT_LINE_HEIGHT } else { 1.0 });
        para
    }

    /// `text` as the input lays it out: its font, and in a chat its line height.
    fn input_text(&self, text: &str) -> Retained<NSAttributedString> {
        let font = self.field.font().unwrap_or_else(|| NSFont::systemFontOfSize(SEARCH_FONT));
        let para = self.input_paragraph();
        let keys = unsafe { [NSFontAttributeName, NSParagraphStyleAttributeName] };
        let values: [&AnyObject; 2] = [&font, &para];
        let attrs = NSDictionary::from_slices(&keys, &values);
        unsafe {
            NSAttributedString::initWithString_attributes(
                NSAttributedString::alloc(),
                &NSString::from_str(text),
                Some(&attrs),
            )
        }
    }

    /// One line of input text, tall.
    fn line_height(&self) -> f64 {
        if !self.chat_input.get() {
            return FIELD_TEXT_H;
        }
        let size = NSSize::new(1.0e4, 1.0e6);
        let r = self.input_text("Xg").boundingRectWithSize_options_context(
            size,
            NSStringDrawingOptions::UsesLineFragmentOrigin | NSStringDrawingOptions::UsesFontLeading,
            None,
        );
        r.size.height.ceil() + 4.0
    }

    /// The field's text height at `width`, from one line up to ~6.
    fn text_height(&self, width: f64) -> f64 {
        let line = self.line_height();
        if self.chat_input.get() {
            let text = self.field.stringValue().to_string();
            let measured = if text.is_empty() { "X".to_string() } else { format!("{text}X") };
            // Wrapping width: the cell's text inset is about 2 pt a side.
            let r = self.input_text(&measured).boundingRectWithSize_options_context(
                NSSize::new(width - 4.0, 1.0e6),
                NSStringDrawingOptions::UsesLineFragmentOrigin | NSStringDrawingOptions::UsesFontLeading,
                None,
            );
            return (r.size.height.ceil() + 4.0).clamp(line, FIELD_TEXT_MAX);
        }
        let mut h = self.field.cell().map_or(FIELD_TEXT_H, |c| {
            c.cellSizeForBounds(NSRect::new(NSPoint::ZERO, NSSize::new(width, 1.0e6))).height.ceil()
        });
        // Measuring ignores a trailing newline, but the caret sits on that empty line.
        if self.field.stringValue().to_string().ends_with('\n')
            && let Some(font) = self.field.font()
        {
            h += (font.ascender() - font.descender() + font.leading()).ceil();
        }
        h.clamp(FIELD_TEXT_H, FIELD_TEXT_MAX)
    }

    /// Lay the bar out for its text, pill and files, and grow or shrink it.
    /// One line and no files: icon, pill and text in a row. Otherwise
    /// (expanded): a header strip with a small icon and pill, the text the
    /// full width under it, then the files.
    pub fn fit_field(&self, _animate: bool) {
        let pills = self.pills.borrow();
        let right = 24.0 + 18.0 + 8.0;

        // Whether the text fits on one line beside the icon and the pill.
        let row_x = match pills.first() {
            Some(pill) => FIELD_X + pill.place(FIELD_X, false) + 10.0,
            None => FIELD_X,
        };
        let line = self.line_height();
        let one_line = self.text_height(WIDTH - row_x - right) <= line;
        // Chats always use the roomy layout; search expands only when it needs
        // to, or when there's more than one pill.
        let expanded = self.chat_input.get() || pills.len() > 1 || !one_line || !self.chips.borrow().is_empty();
        self.strip.setHidden(!expanded);

        let (bar, field_frame) = if expanded {
            place_crumbs(&pills, 24.0 + ICON_SMALL + 8.0, WIDTH - 24.0 - 16.0 - 8.0);
            self.search_icon.setFrame(NSRect::new(
                NSPoint::new(24.0, (STRIP_H - ICON_SMALL) / 2.0),
                NSSize::new(ICON_SMALL, ICON_SMALL),
            ));
            self.busy.setFrame(NSRect::new(
                NSPoint::new(WIDTH - 24.0 - 16.0, (STRIP_H - 16.0) / 2.0),
                NSSize::new(16.0, 16.0),
            ));
            self.strip.setFrame(NSRect::new(NSPoint::ZERO, NSSize::new(WIDTH, STRIP_H)));

            let text_w = WIDTH - 48.0;
            let text_h = self.text_height(text_w);
            let field = NSRect::new(NSPoint::new(24.0, STRIP_H + 10.0), NSSize::new(text_w, text_h));
            let mut bottom = STRIP_H + 10.0 + text_h + INPUT_BOTTOM;
            let chips = self.chips.borrow();
            if chips.is_empty() {
                self.tray.setHidden(true);
            } else {
                let tray_w = WIDTH - 32.0;
                let tray_h = attach::flow(&chips, tray_w, 8.0);
                let frame = NSRect::new(NSPoint::new(16.0, bottom - INPUT_BOTTOM + 14.0), NSSize::new(tray_w, tray_h));
                self.tray.setFrame(frame);
                self.tray_bg.setFrame(NSRect::new(NSPoint::ZERO, frame.size));
                self.tray.setHidden(false);
                bottom += 14.0 - INPUT_BOTTOM + tray_h + INPUT_BOTTOM;
            }
            if !self.footer.isHidden() {
                let y = bottom - INPUT_BOTTOM + FOOTER_GAP;
                self.footer.setFrame(NSRect::new(NSPoint::new(24.0, y), NSSize::new(WIDTH - 48.0, FOOTER_H)));
                bottom += FOOTER_H + FOOTER_GAP - 2.0;
            }
            (bottom, field)
        } else {
            self.search_icon.setFrame(NSRect::new(NSPoint::new(24.0, (FIELD_H - 28.0) / 2.0), NSSize::new(28.0, 28.0)));
            self.busy.setFrame(NSRect::new(
                NSPoint::new(WIDTH - 24.0 - 18.0, (FIELD_H - 18.0) / 2.0),
                NSSize::new(18.0, 18.0),
            ));
            self.tray.setHidden(true);
            let field = NSRect::new(
                NSPoint::new(row_x, ((FIELD_H - line) / 2.0).round()),
                NSSize::new(WIDTH - row_x - right, line),
            );
            let mut bar = FIELD_H;
            if !self.footer.isHidden() {
                // Under the text, in the bar's bottom padding.
                let y = field.origin.y + field.size.height + 2.0;
                self.footer
                    .setFrame(NSRect::new(NSPoint::new(row_x + 2.0, y), NSSize::new(WIDTH - row_x - right, FOOTER_H)));
                bar = bar.max(y + FOOTER_H + 12.0);
            }
            (bar, field)
        };
        self.field.setFrame(field_frame);
        let layout = self.layout.get();
        if layout.bar != bar {
            // Not animated: the field editor has to match the field's new size at once.
            self.apply(Layout { bar, ..layout }, false);
        }
        // The field editor (and its clip view) don't follow the field's resize.
        if let Some(editor) = self.field.currentEditor() {
            let bounds = self.field.bounds();
            let rect = self.field.cell().map_or(bounds, |c| c.drawingRectForBounds(bounds));
            // SAFETY: the field editor is in the view tree while editing.
            if let Some(clip) = unsafe { editor.superview() } {
                clip.setFrame(rect);
            }
            editor.setFrameSize(NSSize::new(rect.size.width, editor.frame().size.height.max(rect.size.height)));
            editor.scrollRectToVisible(editor.bounds());
            editor.scrollRangeToVisible(editor.selectedRange());
            // The field editor takes dropped files as text; the panel wants them.
            editor.unregisterDraggedTypes();
            // Line height: on what's typed and what will be.
            if let Ok(tv) = editor.downcast::<NSTextView>() {
                let para = self.input_paragraph();
                tv.setDefaultParagraphStyle(Some(&para));
                if let Some(storage) = unsafe { tv.textStorage() } {
                    let range = NSRange::new(0, storage.length());
                    unsafe { storage.addAttribute_value_range(NSParagraphStyleAttributeName, &para, range) };
                }
                let font = self.field.font().unwrap_or_else(|| NSFont::systemFontOfSize(SEARCH_FONT));
                let keys =
                    unsafe { [NSFontAttributeName, NSParagraphStyleAttributeName, NSForegroundColorAttributeName] };
                let color = NSColor::labelColor();
                let values: [&AnyObject; 3] = [&font, &para, &color];
                unsafe { tv.setTypingAttributes(&NSDictionary::from_slices(&keys, &values)) };
            }
        }
    }

    /// Show `text` in a quote card above the input (what a reply will quote), or remove it.
    pub fn set_quote(&self, mtm: MainThreadMarker, text: Option<&str>, animate: bool) {
        let height = match text {
            Some(t) => self.quote.show(
                mtm,
                &Node::Quote {
                    child: Box::new(Node::Text {
                        text: t.to_string(),
                        style: barkley_core::TextStyle::Secondary,
                        align: barkley_core::Align::Leading,
                        markdown: false,
                        selectable: false,
                    }),
                },
            ),
            None => {
                self.quote.clear();
                0.0
            }
        };
        self.apply(Layout { quote: height, ..self.layout.get() }, animate);
    }

    /// Selectable blocks in both regions, numbered top to bottom.
    pub fn block_count(&self) -> usize {
        self.above.block_count() + self.below.block_count()
    }

    pub fn selected_block(&self) -> Option<usize> {
        let n = self.above.block_count();
        self.above.selected().or_else(|| self.below.selected().map(|i| i + n))
    }

    pub fn select_block(&self, i: Option<usize>) {
        let n = self.above.block_count();
        self.above.select(i.filter(|&i| i < n));
        self.below.select(i.filter(|&i| i >= n).map(|i| i - n));
    }

    pub fn block_text(&self, i: usize) -> Option<String> {
        let n = self.above.block_count();
        if i < n { self.above.block_text(i) } else { self.below.block_text(i - n) }
    }

    /// Window-space y of the bar's top when nothing is above it: 25 % down the screen.
    fn bar_top(&self) -> f64 {
        (self.win_h.get() * 0.75).round()
    }

    /// The height left for rows under the bar with `above` over it; a longer list scrolls.
    fn rows_room(&self, above: f64) -> f64 {
        let empty = self.frames(Layout { above, below: Below::Rows(0.0), ..self.layout.get() });
        (empty.glass.origin.y - MARGIN - 2.0 * LIST_PAD - 1.0).max(ROW_H)
    }

    fn frames(&self, layout: Layout) -> Frames {
        let above = if layout.above > 0.0 { layout.above + 1.0 } else { 0.0 };
        let below_h = match layout.below {
            Below::Rows(h) if h <= 0.0 => 0.0,
            Below::Rows(h) => 2.0 * LIST_PAD + h,
            Below::Height(h) => h,
        };
        let below = if below_h > 0.0 { below_h + 1.0 } else { 0.0 };
        let h = above + layout.quote + layout.bar + below;
        // Grow upward from the bar; past the screen top, push the bar down instead.
        let top = (self.bar_top() + above).min(self.win_h.get() - MARGIN);
        Frames {
            glass: NSRect::new(NSPoint::new(MARGIN, top - h), NSSize::new(WIDTH, h)),
            bar_y: above + layout.quote,
            below_y: above + layout.quote + layout.bar + 1.0,
            below_h,
        }
    }

    fn apply(&self, layout: Layout, animate: bool) {
        let before = self.layout.replace(layout);
        let f = self.frames(layout);
        let bounds = NSRect::new(NSPoint::ZERO, f.glass.size);
        let bar = NSRect::new(NSPoint::new(0.0, f.bar_y), NSSize::new(WIDTH, layout.bar));
        let line = |y: f64| NSRect::new(NSPoint::new(20.0, y), NSSize::new(WIDTH - 40.0, 1.0));
        let sep_above = (line(f.bar_y - layout.quote - 1.0), if layout.above > 0.0 { 1.0 } else { 0.0 });
        let quote = NSRect::new(NSPoint::new(0.0, f.bar_y - layout.quote), NSSize::new(WIDTH, layout.quote));
        let sep_below = (line(f.below_y - 1.0), if f.below_h > 0.0 { 1.0 } else { 0.0 });
        let above = NSRect::new(NSPoint::ZERO, NSSize::new(WIDTH, layout.above));
        let (rows, rows_h) = match layout.below {
            Below::Rows(h) => (true, h),
            Below::Height(_) => (false, 0.0),
        };
        // A clipped list is exactly as tall as what shows, so it can scroll to its last row.
        let results_h = if self.rows_clipped.get() { rows_h } else { (MAX_ROWS as f64 * ROW_H).max(rows_h) };
        let results = NSRect::new(NSPoint::new(0.0, f.below_y + LIST_PAD), NSSize::new(WIDTH, results_h));
        let below = NSRect::new(NSPoint::new(0.0, f.below_y), NSSize::new(WIDTH, if rows { 0.0 } else { f.below_h }));
        self.results.setHidden(!rows);
        self.below.scroll.setHidden(rows);

        let (glass, content, bar_view) = (self.glass.clone(), self.content.clone(), self.bar.clone());
        let (sa, sb) = (self.separator_above.clone(), self.separator_below.clone());
        let quote_view = self.quote.scroll.clone();
        let (above_view, below_view, results_view) =
            (self.above.scroll.clone(), self.below.scroll.clone(), self.results.clone());
        let set = move |animated: bool| {
            macro_rules! frame {
                ($v:expr, $f:expr) => {
                    if animated { $v.animator().setFrame($f) } else { $v.setFrame($f) }
                };
            }
            frame!(glass, f.glass);
            frame!(content, bounds);
            frame!(bar_view, bar);
            frame!(sa, sep_above.0);
            frame!(sb, sep_below.0);
            frame!(above_view, above);
            frame!(quote_view, quote);
            frame!(below_view, below);
            frame!(results_view, results);
            if animated {
                sa.animator().setAlphaValue(sep_above.1);
                sb.animator().setAlphaValue(sep_below.1);
            } else {
                sa.setAlphaValue(sep_above.1);
                sb.setAlphaValue(sep_below.1);
            }
        };
        if !animate || anim::reduce_motion() || before == layout {
            return set(false);
        }
        let shrinking = f.glass.size.height < self.glass.frame().size.height;
        anim::group(if shrinking { 0.18 } else { 0.26 }, move || set(true), || {});
    }

    /// The point the panel pops out of: the centre of the search bar.
    fn pop_anchor(&self) -> (f64, f64) {
        let f = self.frames(self.layout.get());
        (MARGIN + WIDTH / 2.0, f.glass.origin.y + f.glass.size.height - f.bar_y - FIELD_H / 2.0)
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
        Action::Enter { .. } => Some("Open"),
        Action::Pin(_) => Some("Use"),
    }
}

/// Result row: icon, title over subtitle, and an accessory on the right.
/// The group name to show above `row`: its group, when the row before has another.
pub fn row_header(items: &[Item], row: usize) -> Option<&str> {
    let item = items.get(row)?;
    if item.header {
        return None; // it is the header
    }
    let group = item.group.as_deref()?;
    let prev = row.checked_sub(1).and_then(|r| items.get(r)).and_then(|it| it.group.as_deref());
    (prev != Some(group)).then_some(group)
}

pub fn row_height(items: &[Item], row: usize) -> f64 {
    match items.get(row) {
        Some(it) if it.header => HEADER_ROW_H,
        Some(it) => body_height(it) + header_height(items, row),
        None => ROW_H,
    }
}

/// Room for the group name above `row`, if it shows one.
pub fn header_height(items: &[Item], row: usize) -> f64 {
    if row_header(items, row).is_some() { HEADER_H } else { 0.0 }
}

/// A row without the group name above it: taller with each extra subtitle line.
fn body_height(item: &Item) -> f64 {
    ROW_H + item.subtitle.lines().count().saturating_sub(1) as f64 * SUBTITLE_LINE_H
}

/// Whether a line runs down past `row` at tree `level` (1 = the lines under a
/// top-level row): a later sibling at that level is still to come.
fn tree_continues(items: &[Item], row: usize, level: u32) -> bool {
    items[row + 1..]
        .iter()
        .take_while(|it| it.group == items[row].group)
        .find(|it| it.depth <= level)
        .is_some_and(|it| it.depth == level)
}

/// The lines joining `row` to its parent, siblings and children in a tree,
/// each level a column under its parent's icon. In cell coordinates (y up).
fn tree_lines(items: &[Item], row: usize, icon_x: f64) -> Vec<NSRect> {
    let depth = items[row].depth.min(MAX_DEPTH);
    let column = |level: u32| icon_x + f64::from(level - 1) * TREE_STEP + ICON / 2.0;
    let vertical = |x: f64, from: f64, to: f64| NSRect::new(NSPoint::new(x, from), NSSize::new(TREE_LINE, to - from));
    // The icon sits at the top of a taller row.
    let height = body_height(&items[row]);
    let middle = (height - ROW_H / 2.0).round();
    let mut lines = Vec::new();
    for level in 1..=depth {
        let continues = tree_continues(items, row, level);
        if continues {
            lines.push(vertical(column(level), 0.0, height));
        } else if level == depth {
            lines.push(vertical(column(level), middle, height));
        }
        if level == depth {
            let start = NSPoint::new(column(level), middle);
            lines.push(NSRect::new(start, NSSize::new(TREE_STEP - ICON / 2.0 - TREE_GAP, TREE_LINE)));
        }
    }
    let parent = items.get(row + 1).is_some_and(|it| it.group == items[row].group && it.depth > items[row].depth);
    if parent && depth < MAX_DEPTH {
        lines.push(vertical(column(depth + 1), 0.0, height - (ROW_H + ICON) / 2.0 - TREE_GAP));
    }
    lines
}

/// A group header row: the group name like a plain header, plus the verb
/// and ↩ when selected.
fn header_cell(mtm: MainThreadMarker, item: &Item, width: f64, selected: bool) -> Retained<NSTableCellView> {
    let h = HEADER_ROW_H;
    let cell =
        NSTableCellView::initWithFrame(NSTableCellView::alloc(mtm), NSRect::new(NSPoint::ZERO, NSSize::new(width, h)));
    let icon_x = PILL_INSET + 14.0;
    let right = width - PILL_INSET - 14.0;
    let mut text_right = right;
    if selected {
        let badge = key_badge(mtm, "\u{21a9}", right, 0.0);
        let mut f = badge.frame();
        f.origin.y = (h - f.size.height) / 2.0;
        badge.setFrame(f);
        cell.addSubview(&badge);
        let verb = verb(item).unwrap_or("Open");
        let l = label(
            mtm,
            verb,
            13.0,
            NSRect::new(NSPoint::new(f.origin.x - 108.0, (h - 18.0) / 2.0), NSSize::new(100.0, 18.0)),
        );
        l.setTextColor(Some(&NSColor::secondaryLabelColor()));
        l.setAlignment(NSTextAlignment::Right);
        cell.addSubview(&l);
        text_right = f.origin.x - 116.0;
    }
    let name = label(
        mtm,
        &item.title,
        12.0,
        NSRect::new(NSPoint::new(icon_x, (h - 16.0) / 2.0), NSSize::new((text_right - icon_x).max(40.0), 16.0)),
    );
    name.setFont(Some(&NSFont::systemFontOfSize_weight(12.0, unsafe { NSFontWeightSemibold })));
    name.setTextColor(Some(&NSColor::secondaryLabelColor()));
    cell.addSubview(&name);
    unsafe { cell.setTextField(Some(&name)) };
    cell
}

/// The cell for `items[row]`, with its group's header above it when it starts one.
pub fn make_cell(
    mtm: MainThreadMarker,
    items: &[Item],
    row: usize,
    width: f64,
    accessory: Accessory,
) -> Option<Retained<NSTableCellView>> {
    let item = items.get(row)?;
    if item.header {
        return Some(header_cell(mtm, item, width, matches!(accessory, Accessory::Enter)));
    }
    let header = row_header(items, row);
    let cell = NSTableCellView::initWithFrame(
        NSTableCellView::alloc(mtm),
        NSRect::new(NSPoint::ZERO, NSSize::new(width, row_height(items, row))),
    );
    let icon_x = PILL_INSET + 14.0;
    // The cell isn't flipped. Everything but extra subtitle lines keeps its
    // place in the row's top ROW_H, which starts at `top`.
    let top = body_height(item) - ROW_H;
    if let Some(name) = header {
        let h = label(
            mtm,
            name,
            12.0,
            NSRect::new(NSPoint::new(icon_x, top + ROW_H + 4.0), NSSize::new(width - 2.0 * icon_x, 16.0)),
        );
        h.setFont(Some(&NSFont::systemFontOfSize_weight(12.0, unsafe { NSFontWeightSemibold })));
        h.setTextColor(Some(&NSColor::secondaryLabelColor()));
        cell.addSubview(&h);
    }
    for line in tree_lines(items, row, icon_x) {
        cell.addSubview(&Hairline::new(mtm, line));
    }
    let icon_x = icon_x + f64::from(item.depth.min(MAX_DEPTH)) * TREE_STEP;
    // Icon column is always reserved so titles line up across rows; a status
    // dot alone needs only a narrow one.
    let dot_only = item.icon.is_none() && item.status.is_some();
    let text_x = if dot_only { icon_x + DOT + 12.0 } else { icon_x + ICON + 14.0 };
    let right = width - PILL_INSET - 14.0;

    if let Some(image) = item.icon.as_ref().and_then(icon_image) {
        let iv = NSImageView::imageViewWithImage(&image, mtm);
        iv.setFrame(NSRect::new(NSPoint::new(icon_x, top + (ROW_H - ICON) / 2.0), NSSize::new(ICON, ICON)));
        iv.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
        let tint = if item.is_error { NSColor::systemRedColor() } else { NSColor::labelColor() };
        iv.setContentTintColor(Some(&tint));
        cell.addSubview(&iv);
    }
    if let Some(status) = item.status.filter(|_| item.icon.is_some()) {
        // With an icon, the dot sits on its corner.
        let center = NSPoint::new(icon_x + ICON - 4.0, top + (ROW_H - ICON) / 2.0 + 4.0);
        cell.addSubview(&status_dot(mtm, status, 9.0, center));
    }

    // Accessory first, so the text knows how much room is left.
    let mut text_right = right;
    match (accessory, verb(item)) {
        (Accessory::Enter, Some(verb)) => {
            let badge = key_badge(mtm, "\u{21a9}", right, top);
            let badge_x = badge.frame().origin.x;
            cell.addSubview(&badge);
            let l = label(
                mtm,
                verb,
                13.0,
                NSRect::new(NSPoint::new(badge_x - 108.0, top + 19.0), NSSize::new(100.0, 18.0)),
            );
            l.setTextColor(Some(&NSColor::secondaryLabelColor()));
            l.setAlignment(NSTextAlignment::Right);
            cell.addSubview(&l);
            text_right = badge_x - 60.0;
        }
        (Accessory::Shortcut, _) if row < 9 => {
            let badge = key_badge(mtm, &format!("\u{2318}{}", row + 1), right, top);
            text_right = badge.frame().origin.x - 12.0;
            cell.addSubview(&badge);
        }
        _ => {
            if let Some(tag) = &item.tag {
                let badge = key_badge(mtm, tag, right, top);
                text_right = badge.frame().origin.x - 12.0;
                cell.addSubview(&badge);
            }
        }
    }
    let text_w = (text_right - text_x).max(40.0);

    let title = label(mtm, &item.title, 17.0, NSRect::new(NSPoint::new(text_x, top + 26.0), NSSize::new(text_w, 22.0)));
    if item.is_error {
        title.setTextColor(Some(&NSColor::systemRedColor()));
    }
    cell.addSubview(&title);
    unsafe { cell.setTextField(Some(&title)) };

    // One label a line, so each is cut off on its own when it's too long.
    for (i, line) in item.subtitle.lines().enumerate() {
        let y = top + 7.0 - i as f64 * SUBTITLE_LINE_H;
        let subtitle = label(mtm, line, 13.0, NSRect::new(NSPoint::new(text_x, y), NSSize::new(text_w, 18.0)));
        subtitle.setTextColor(Some(&NSColor::secondaryLabelColor()));
        if item.markdown {
            subtitle.setAttributedStringValue(&crate::render::inline(line, 13.0, &NSColor::secondaryLabelColor()));
        }
        cell.addSubview(&subtitle);
    }
    if item.subtitle.is_empty() {
        title.setFrameOrigin(NSPoint::new(text_x, (ROW_H - 22.0) / 2.0));
    }
    if let Some(status) = item.status.filter(|_| dot_only) {
        // Alone, the dot lines up with the title.
        let t = title.frame();
        let center = NSPoint::new(icon_x + DOT / 2.0, t.origin.y + t.size.height / 2.0);
        cell.addSubview(&status_dot(mtm, status, DOT, center));
    }
    Some(cell)
}

/// Small rounded key cap, right-aligned at `right`, in the ROW_H from `top` up.
fn key_badge(mtm: MainThreadMarker, text: &str, right: f64, top: f64) -> Retained<NSBox> {
    let w = 14.0 + 9.0 * text.chars().count() as f64;
    let h = 22.0;
    let b = NSBox::initWithFrame(
        NSBox::alloc(mtm),
        NSRect::new(NSPoint::new(right - w, top + (ROW_H - h) / 2.0), NSSize::new(w, h)),
    );
    b.setBoxType(NSBoxType::Custom);
    b.setBorderWidth(0.0);
    b.setCornerRadius(6.0);
    b.setFillColor(&label_alpha(0.1));
    b.setContentViewMargins(NSSize::new(0.0, 0.0));
    b.setTitlePosition(objc2_app_kit::NSTitlePosition::NoTitle);
    let l = label(mtm, text, 12.5, NSRect::new(NSPoint::new(0.0, 3.0), NSSize::new(w, 16.0)));
    l.setFont(Some(&NSFont::systemFontOfSize_weight(12.5, unsafe { NSFontWeightMedium })));
    l.setTextColor(Some(&NSColor::secondaryLabelColor()));
    l.setAlignment(NSTextAlignment::Center);
    b.addSubview(&l);
    b
}

fn status_dot(mtm: MainThreadMarker, status: Status, d: f64, center: NSPoint) -> Retained<NSBox> {
    let color = match status {
        Status::Idle => NSColor::tertiaryLabelColor(),
        Status::Running => NSColor::systemGreenColor(),
        Status::Waiting => NSColor::systemOrangeColor(),
        Status::Done => NSColor::systemBlueColor(),
        Status::Error => NSColor::systemRedColor(),
    };
    let frame = NSRect::new(NSPoint::new(center.x - d / 2.0, center.y - d / 2.0), NSSize::new(d, d));
    let b = NSBox::initWithFrame(NSBox::alloc(mtm), frame);
    b.setBoxType(NSBoxType::Custom);
    b.setBorderWidth(0.0);
    b.setCornerRadius(d / 2.0);
    b.setFillColor(&color);
    b.setTitlePosition(objc2_app_kit::NSTitlePosition::NoTitle);
    if status == Status::Running {
        b.setWantsLayer(true);
        if let Some(layer) = b.layer() {
            anim::pulse(&layer);
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use barkley_core::Action;

    #[test]
    fn crumbs_keep_the_first_and_the_latest() {
        assert_eq!(crumbs_to_skip(&[100.0, 100.0], 300.0), 0);
        assert_eq!(crumbs_to_skip(&[100.0, 100.0, 100.0, 100.0], 300.0), 1);
        assert_eq!(crumbs_to_skip(&[200.0, 200.0, 200.0], 100.0), 1, "never the first or the last");
        assert_eq!(crumbs_to_skip(&[], 100.0), 0);
    }

    #[test]
    fn rows_grow_with_subtitle_lines() {
        let mut items = vec![Item::new("a", "", Action::Nothing), Item::new("b", "1\n2\n3", Action::Nothing)];
        assert_eq!((row_height(&items, 0), row_height(&items, 1)), (ROW_H, ROW_H + 2.0 * SUBTITLE_LINE_H));
        items[1].group = Some("g".into());
        assert_eq!(row_height(&items, 1), ROW_H + 2.0 * SUBTITLE_LINE_H + HEADER_H);
    }

    #[test]
    fn tree_lines_run_until_the_last_sibling() {
        // a ─ b ─ c, b2; then a second tree.
        let items: Vec<Item> =
            [0, 1, 2, 1, 0].iter().map(|&depth| Item { depth, ..Item::new("x", "", Action::Nothing) }).collect();
        assert!(tree_continues(&items, 1, 1), "b2 follows b");
        assert!(tree_continues(&items, 2, 1), "past c, down to b2");
        assert!(!tree_continues(&items, 2, 2), "c is b's last child");
        assert!(!tree_continues(&items, 3, 1), "the next row is another tree");
        assert!(tree_lines(&items, 4, 0.0).is_empty());
    }
}
