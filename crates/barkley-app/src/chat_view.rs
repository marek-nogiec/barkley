//! Chat view: the conversation as a scrolling column above the input field.
//! Your messages are right-aligned bubbles, replies plain text. Rebuilt from
//! the plugin's `ChatState` whenever it changes.

use barkley_core::{ChatState, Role};
use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSBox, NSBoxType, NSColor, NSControlSize, NSFont, NSProgressIndicator, NSProgressIndicatorStyle, NSScrollView,
    NSTextField, NSView,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};

use crate::panel::WIDTH;

const PAD_X: f64 = 24.0;
const PAD_Y: f64 = 16.0;
const GAP: f64 = 14.0;
const FONT: f64 = 15.0;
/// Bubble insets around your own messages.
const BUBBLE_X: f64 = 12.0;
const BUBBLE_Y: f64 = 7.0;

define_class!(
    // SAFETY: NSView has no subclassing requirements; no Drop impl.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "BarkleyChatDocument"]
    /// Top-left origin, so messages stack downward.
    struct Document;

    impl Document {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }
    }
);

impl Document {
    fn new(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
        unsafe { msg_send![super(Self::alloc(mtm).set_ivars(())), initWithFrame: frame] }
    }
}

pub struct ChatView {
    pub scroll: Retained<NSScrollView>,
    shown: std::cell::RefCell<Option<ChatState>>,
}

impl ChatView {
    pub fn build(mtm: MainThreadMarker) -> Self {
        let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), NSRect::ZERO);
        scroll.setDrawsBackground(false);
        scroll.setHasVerticalScroller(true);
        scroll.setAutohidesScrollers(true);
        scroll.setDocumentView(Some(&Document::new(mtm, NSRect::ZERO)));
        Self { scroll, shown: std::cell::RefCell::new(None) }
    }

    /// Render `state` (no-op if unchanged) and return the content height.
    pub fn show(&self, mtm: MainThreadMarker, state: &ChatState) -> f64 {
        if self.shown.borrow().as_ref() == Some(state) {
            return self.scroll.documentView().map_or(0.0, |d| d.frame().size.height);
        }
        *self.shown.borrow_mut() = Some(state.clone());

        let doc = Document::new(mtm, NSRect::ZERO);
        let mut y = PAD_Y;
        let full_w = WIDTH - 2.0 * PAD_X;
        for m in &state.messages {
            match m.role {
                Role::User => {
                    let l = wrapping_label(mtm, &m.text, FONT);
                    let size = fit(&l, full_w * 0.75 - 2.0 * BUBBLE_X);
                    let (bw, bh) = (size.width + 2.0 * BUBBLE_X, size.height + 2.0 * BUBBLE_Y);
                    let bubble = bubble(mtm, NSRect::new(NSPoint::new(WIDTH - PAD_X - bw, y), NSSize::new(bw, bh)));
                    l.setFrame(NSRect::new(NSPoint::new(BUBBLE_X, BUBBLE_Y), size));
                    bubble.addSubview(&l);
                    doc.addSubview(&bubble);
                    y += bh + GAP;
                }
                Role::Assistant if m.text.is_empty() => {}
                Role::Assistant => {
                    let l = wrapping_label(mtm, m.text.trim_end(), FONT);
                    let size = fit(&l, full_w);
                    l.setFrame(NSRect::new(NSPoint::new(PAD_X, y), NSSize::new(full_w, size.height)));
                    doc.addSubview(&l);
                    y += size.height + GAP;
                }
            }
        }
        let waiting = state.busy && state.messages.last().is_none_or(|m| m.role == Role::User || m.text.is_empty());
        let footer = match (&state.error, waiting) {
            (Some(e), _) => Some((e.as_str(), NSColor::systemRedColor())),
            (None, true) => Some(("Thinking…", NSColor::secondaryLabelColor())),
            _ => None,
        };
        if let Some((text, color)) = footer {
            let l = wrapping_label(mtm, text, FONT - 1.0);
            l.setTextColor(Some(&color));
            let mut x = PAD_X;
            if waiting && state.error.is_none() {
                let s = spinner(mtm, NSRect::new(NSPoint::new(PAD_X, y + 1.0), NSSize::new(16.0, 16.0)));
                doc.addSubview(&s);
                x += 24.0;
            }
            let size = fit(&l, full_w - (x - PAD_X));
            l.setFrame(NSRect::new(NSPoint::new(x, y), NSSize::new(full_w - (x - PAD_X), size.height)));
            doc.addSubview(&l);
            y += size.height + GAP;
        }
        let height = y - GAP + PAD_Y;
        doc.setFrame(NSRect::new(NSPoint::ZERO, NSSize::new(WIDTH, height)));
        self.scroll.setDocumentView(Some(&doc));
        height
    }

    /// Keep the latest message in view.
    pub fn scroll_to_bottom(&self) {
        if let Some(doc) = self.scroll.documentView() {
            let visible = self.scroll.contentSize().height;
            doc.scrollPoint(NSPoint::new(0.0, (doc.frame().size.height - visible).max(0.0)));
        }
    }

    pub fn clear(&self) {
        *self.shown.borrow_mut() = None;
    }
}

/// Small indeterminate spinner, already running.
pub fn spinner(mtm: MainThreadMarker, frame: NSRect) -> Retained<NSProgressIndicator> {
    let s = NSProgressIndicator::initWithFrame(NSProgressIndicator::alloc(mtm), frame);
    s.setStyle(NSProgressIndicatorStyle::Spinning);
    s.setControlSize(NSControlSize::Small);
    s.setIndeterminate(true);
    s.setDisplayedWhenStopped(false);
    unsafe { s.startAnimation(None) };
    s
}

fn wrapping_label(mtm: MainThreadMarker, text: &str, size: f64) -> Retained<NSTextField> {
    let l = NSTextField::wrappingLabelWithString(&NSString::from_str(text), mtm);
    l.setFont(Some(&NSFont::systemFontOfSize(size)));
    l.setTextColor(Some(&NSColor::labelColor()));
    l.setSelectable(true);
    l
}

/// The size `label` needs at most `max_w` wide.
fn fit(label: &NSTextField, max_w: f64) -> NSSize {
    let Some(cell) = label.cell() else { return NSSize::new(max_w, FONT * 1.4) };
    let s = cell.cellSizeForBounds(NSRect::new(NSPoint::ZERO, NSSize::new(max_w, 1.0e6)));
    NSSize::new(s.width.min(max_w).ceil(), s.height.ceil())
}

fn bubble(mtm: MainThreadMarker, frame: NSRect) -> Retained<NSBox> {
    let b = NSBox::initWithFrame(NSBox::alloc(mtm), frame);
    b.setBoxType(NSBoxType::Custom);
    b.setBorderWidth(0.0);
    b.setCornerRadius(14.0);
    b.setFillColor(&NSColor::labelColor().colorWithAlphaComponent(0.09));
    b.setContentViewMargins(NSSize::new(0.0, 0.0));
    b.setTitlePosition(objc2_app_kit::NSTitlePosition::NoTitle);
    b
}
