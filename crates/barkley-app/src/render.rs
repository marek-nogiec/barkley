//! Element renderer: turns a plugin's `Node` tree into AppKit views. Knows
//! nothing about what the elements mean; the panel only asks a [`Region`] for
//! its height and places it above or below the input.

use std::cell::RefCell;

use barkley_core::{Align, Node, TextStyle};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{AnyThread, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSBezierPath, NSBox, NSBoxType, NSColor, NSControlSize, NSFont, NSFontAttributeName,
    NSFontDescriptorSymbolicTraits, NSFontWeightRegular, NSForegroundColorAttributeName, NSProgressIndicator,
    NSProgressIndicatorStyle, NSScrollView, NSTextField, NSView,
};
use objc2_foundation::{
    NSAttributedString, NSDictionary, NSMutableAttributedString, NSPoint, NSRect, NSSize, NSString,
};

use crate::panel::{self, Accessory, ROW_H, WIDTH};

const PAD_X: f64 = 24.0;
const PAD_Y: f64 = 16.0;
const BODY: f64 = 15.0;
const SECONDARY: f64 = 13.0;
/// Insets inside a bubble.
const BUBBLE_X: f64 = 12.0;
const BUBBLE_Y: f64 = 7.0;

define_class!(
    // SAFETY: NSView has no subclassing requirements; no Drop impl.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "BarkleyElementView"]
    /// Top-left origin, so children stack downward.
    struct Flipped;

    impl Flipped {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }
    }
);

impl Flipped {
    fn new(mtm: MainThreadMarker, size: NSSize) -> Retained<Self> {
        unsafe { msg_send![super(Self::alloc(mtm).set_ivars(())), initWithFrame: NSRect::new(NSPoint::ZERO, size)] }
    }
}

define_class!(
    // SAFETY: NSView has no subclassing requirements; no Drop impl.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "BarkleyElementHairline"]
    struct Hairline;

    impl Hairline {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            NSColor::separatorColor().setFill();
            NSBezierPath::fillRect(self.bounds());
        }
    }
);

/// A scrolling area showing one node tree, padded, at the panel's width.
pub struct Region {
    pub scroll: Retained<NSScrollView>,
    shown: RefCell<Option<Node>>,
}

impl Region {
    pub fn new(mtm: MainThreadMarker) -> Self {
        let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), NSRect::ZERO);
        scroll.setDrawsBackground(false);
        scroll.setHasVerticalScroller(true);
        scroll.setAutohidesScrollers(true);
        scroll.setDocumentView(Some(&Flipped::new(mtm, NSSize::ZERO)));
        Self { scroll, shown: RefCell::new(None) }
    }

    /// Render `node` (skipped if unchanged) and return the height it needs.
    pub fn show(&self, mtm: MainThreadMarker, node: &Node) -> f64 {
        if self.shown.borrow().as_ref() == Some(node) {
            return self.scroll.documentView().map_or(0.0, |d| d.frame().size.height);
        }
        *self.shown.borrow_mut() = Some(node.clone());
        let built = build(mtm, node, WIDTH - 2.0 * PAD_X);
        let height = built.size.height + 2.0 * PAD_Y;
        let doc = Flipped::new(mtm, NSSize::new(WIDTH, height));
        built.view.setFrameOrigin(NSPoint::new(PAD_X, PAD_Y));
        doc.addSubview(&built.view);
        self.scroll.setDocumentView(Some(&doc));
        height
    }

    pub fn clear(&self) {
        *self.shown.borrow_mut() = None;
    }

    /// Show the end of the content (the newest part of a growing transcript).
    pub fn scroll_to_bottom(&self) {
        if let Some(doc) = self.scroll.documentView() {
            let visible = self.scroll.contentSize().height;
            doc.scrollPoint(NSPoint::new(0.0, (doc.frame().size.height - visible).max(0.0)));
        }
    }
}

/// A rendered element: its view (already sized) and how it wants to be aligned.
struct Built {
    view: Retained<NSView>,
    size: NSSize,
    align: Align,
}

fn build(mtm: MainThreadMarker, node: &Node, width: f64) -> Built {
    match node {
        Node::Text { text, style, align, markdown } => text_view(mtm, text, *style, *align, *markdown, width),
        Node::Column { children, gap } => {
            let col = Flipped::new(mtm, NSSize::new(width, 0.0));
            let mut y = 0.0;
            for (i, child) in children.iter().enumerate() {
                if i > 0 {
                    y += f64::from(*gap);
                }
                let b = build(mtm, child, width);
                let x = if b.align == Align::Trailing { width - b.size.width } else { 0.0 };
                b.view.setFrameOrigin(NSPoint::new(x, y));
                col.addSubview(&b.view);
                y += b.size.height;
            }
            let size = NSSize::new(width, y);
            col.setFrameSize(size);
            Built { view: Retained::into_super(col), size, align: Align::Leading }
        }
        Node::Bubble { child, align } => {
            let inner = build(mtm, child, width * 0.75 - 2.0 * BUBBLE_X);
            let size = NSSize::new(inner.size.width + 2.0 * BUBBLE_X, inner.size.height + 2.0 * BUBBLE_Y);
            let b = NSBox::initWithFrame(NSBox::alloc(mtm), NSRect::new(NSPoint::ZERO, size));
            b.setBoxType(NSBoxType::Custom);
            b.setBorderWidth(0.0);
            b.setCornerRadius(14.0);
            b.setFillColor(&NSColor::labelColor().colorWithAlphaComponent(0.09));
            b.setContentViewMargins(NSSize::new(0.0, 0.0));
            b.setTitlePosition(objc2_app_kit::NSTitlePosition::NoTitle);
            // NSBox content isn't flipped: place from the bottom.
            inner.view.setFrameOrigin(NSPoint::new(BUBBLE_X, BUBBLE_Y));
            b.addSubview(&inner.view);
            Built { view: Retained::into_super(b), size, align: *align }
        }
        Node::Spinner { label } => {
            let row = Flipped::new(mtm, NSSize::new(width, 20.0));
            row.addSubview(&spinner(mtm, NSRect::new(NSPoint::new(0.0, 2.0), NSSize::new(16.0, 16.0))));
            if let Some(label) = label {
                let t = text_view(mtm, label, TextStyle::Secondary, Align::Leading, false, width - 24.0);
                t.view.setFrameOrigin(NSPoint::new(24.0, (20.0 - t.size.height) / 2.0));
                row.addSubview(&t.view);
            }
            Built { view: Retained::into_super(row), size: NSSize::new(width, 20.0), align: Align::Leading }
        }
        Node::Divider => {
            let line: Retained<Hairline> = unsafe {
                msg_send![super(Hairline::alloc(mtm).set_ivars(())), initWithFrame: NSRect::new(NSPoint::ZERO, NSSize::new(width, 1.0))]
            };
            Built { view: Retained::into_super(line), size: NSSize::new(width, 1.0), align: Align::Leading }
        }
        // Static rows (the selectable list is the panel's own table).
        Node::List(items) => {
            let col = Flipped::new(mtm, NSSize::new(width, items.len() as f64 * ROW_H));
            for (i, item) in items.iter().enumerate() {
                let cell = panel::make_cell(mtm, item, i, width, Accessory::None);
                cell.setFrameOrigin(NSPoint::new(0.0, i as f64 * ROW_H));
                col.addSubview(&cell);
            }
            let size = col.frame().size;
            Built { view: Retained::into_super(col), size, align: Align::Leading }
        }
        Node::Unknown => text_view(
            mtm,
            "This plugin uses an element this version of Barkley can't show.",
            TextStyle::Secondary,
            Align::Leading,
            false,
            width,
        ),
    }
}

fn text_view(mtm: MainThreadMarker, text: &str, style: TextStyle, align: Align, markdown: bool, width: f64) -> Built {
    let size = if style == TextStyle::Secondary { SECONDARY } else { BODY };
    let color = match style {
        TextStyle::Body => NSColor::labelColor(),
        TextStyle::Secondary => NSColor::secondaryLabelColor(),
        TextStyle::Error => NSColor::systemRedColor(),
    };
    let l = NSTextField::wrappingLabelWithString(&NSString::from_str(text), mtm);
    l.setFont(Some(&NSFont::systemFontOfSize(size)));
    l.setTextColor(Some(&color));
    l.setSelectable(true);
    if markdown {
        // Without this, selecting the text drops its formatting.
        l.setAllowsEditingTextAttributes(true);
        l.setAttributedStringValue(&styled(text, size, &color));
    }
    let fit = l.cell().map_or(NSSize::new(width, size * 1.4), |c| {
        c.cellSizeForBounds(NSRect::new(NSPoint::ZERO, NSSize::new(width, 1.0e6)))
    });
    // Trailing text hugs its content; leading text takes the full width.
    let w = if align == Align::Trailing { fit.width.min(width).ceil() } else { width };
    let size = NSSize::new(w, fit.height.ceil());
    l.setFrame(NSRect::new(NSPoint::ZERO, size));
    Built { view: Retained::into_super(Retained::into_super(l)), size, align }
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

/// Inline markup → attributed string in the label's size and colour.
fn styled(text: &str, size: f64, color: &NSColor) -> Retained<NSMutableAttributedString> {
    let out = NSMutableAttributedString::new();
    let body = NSFont::systemFontOfSize(size);
    for span in spans(text) {
        let font = if span.code {
            NSFont::monospacedSystemFontOfSize_weight(size - 1.0, unsafe { NSFontWeightRegular })
        } else {
            let mut traits = NSFontDescriptorSymbolicTraits::empty();
            if span.bold {
                traits |= NSFontDescriptorSymbolicTraits::TraitBold;
            }
            if span.italic {
                traits |= NSFontDescriptorSymbolicTraits::TraitItalic;
            }
            let desc = body.fontDescriptor().fontDescriptorWithSymbolicTraits(traits);
            NSFont::fontWithDescriptor_size(&desc, size).unwrap_or_else(|| body.clone())
        };
        let keys = unsafe { [NSFontAttributeName, NSForegroundColorAttributeName] };
        let values: [&AnyObject; 2] = [&font, color];
        let attrs = NSDictionary::from_slices(&keys, &values);
        let piece = unsafe {
            NSAttributedString::initWithString_attributes(
                NSAttributedString::alloc(),
                &NSString::from_str(&span.text),
                Some(&attrs),
            )
        };
        out.appendAttributedString(&piece);
    }
    out
}

#[derive(Debug, Default, Clone, PartialEq)]
struct Span {
    text: String,
    bold: bool,
    italic: bool,
    code: bool,
}

/// `**bold**`, `*italic*` and `` `code` ``; a marker with no closing pair is
/// plain text, and nothing is parsed inside code.
fn spans(text: &str) -> Vec<Span> {
    let mut out: Vec<Span> = Vec::new();
    let mut cur = Span::default();
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        let marker = if cur.code {
            (c == '`').then_some("`")
        } else if rest.starts_with("**") {
            Some("**")
        } else if c == '*' || c == '`' {
            Some(&rest[..1])
        } else {
            None
        };
        if let Some(m) = marker {
            let opening = match m {
                "**" => !cur.bold,
                "*" => !cur.italic,
                _ => !cur.code,
            };
            // Only open a span that also closes.
            if !opening || rest[m.len()..].contains(m) {
                if !cur.text.is_empty() {
                    out.push(std::mem::take(&mut cur.text).into_span(&cur));
                }
                match m {
                    "**" => cur.bold = !cur.bold,
                    "*" => cur.italic = !cur.italic,
                    _ => cur.code = !cur.code,
                }
                rest = &rest[m.len()..];
                continue;
            }
        }
        cur.text.push(c);
        rest = &rest[c.len_utf8()..];
    }
    if !cur.text.is_empty() {
        let text = std::mem::take(&mut cur.text);
        out.push(text.into_span(&cur));
    }
    out
}

trait IntoSpan {
    fn into_span(self, style: &Span) -> Span;
}

impl IntoSpan for String {
    fn into_span(self, style: &Span) -> Span {
        Span { text: self, ..style.clone() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(text: &str, bold: bool, italic: bool, code: bool) -> Span {
        Span { text: text.into(), bold, italic, code }
    }

    #[test]
    fn parses_inline_markup() {
        assert_eq!(
            spans("a **b** *c* `d*e`"),
            [
                s("a ", false, false, false),
                s("b", true, false, false),
                s(" ", false, false, false),
                s("c", false, true, false),
                s(" ", false, false, false),
                s("d*e", false, false, true),
            ]
        );
    }

    #[test]
    fn unclosed_markers_stay_literal() {
        assert_eq!(spans("2 * 3 = 6"), [s("2 * 3 = 6", false, false, false)]);
        assert_eq!(spans("**open"), [s("**open", false, false, false)]);
        assert_eq!(spans("ä **ö**"), [s("ä ", false, false, false), s("ö", true, false, false)]);
    }
}
