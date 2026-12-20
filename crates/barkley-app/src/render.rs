//! Element renderer: turns a plugin's `Node` tree into AppKit views. Knows
//! nothing about what the elements mean; the panel only asks a [`Region`] for
//! its height and places it above or below the input.

use std::cell::{Cell, RefCell};

use barkley_core::{Align, Node, TextStyle};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{AnyThread, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSBezierPath, NSBox, NSBoxType, NSColor, NSControlSize, NSFont, NSFontAttributeName,
    NSFontDescriptorSymbolicTraits, NSFontDescriptorSystemDesignSerif, NSFontWeightRegular,
    NSForegroundColorAttributeName, NSMutableParagraphStyle, NSParagraphStyleAttributeName, NSProgressIndicator,
    NSProgressIndicatorStyle, NSScrollView, NSTextField, NSView,
};
use objc2_foundation::{
    NSAttributedString, NSDictionary, NSMutableAttributedString, NSPoint, NSRect, NSSize, NSString,
};

use crate::panel::{self, Accessory, WIDTH};

const PAD_X: f64 = 24.0;
const PAD_Y: f64 = 16.0;
const BODY: f64 = 15.0;
const SECONDARY: f64 = 13.0;
/// The reading style (chat messages): New York, a size up, roomy lines.
const READING: f64 = 16.0;
const READING_LINE_HEIGHT: f64 = 1.3;
/// Insets inside a bubble.
const BUBBLE_X: f64 = 12.0;
const BUBBLE_Y: f64 = 7.0;
/// Code blocks: font size and insets.
const CODE: f64 = 13.0;
const CODE_X: f64 = 10.0;
const CODE_Y: f64 = 8.0;
/// Text in a quote starts this far right of its bar.
const QUOTE_INSET: f64 = 12.0;
/// A selected block's bar: its width and gap to the block.
const HL_W: f64 = 3.0;
const HL_GAP: f64 = 10.0;
/// Room kept above and below a block scrolled into view.
const HL_Y: f64 = 8.0;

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

/// A selectable element on screen: the arrow keys move between these.
struct Block {
    view: Retained<NSView>,
    highlight: Retained<NSBox>,
    text: String,
}

/// A scrolling area showing one node tree, padded, at the panel's width.
pub struct Region {
    pub scroll: Retained<NSScrollView>,
    shown: RefCell<Option<Node>>,
    /// Selectable elements, top to bottom.
    blocks: RefCell<Vec<Block>>,
    selected: Cell<Option<usize>>,
    /// Vertical padding around the content.
    pad_y: f64,
}

impl Region {
    pub fn new(mtm: MainThreadMarker) -> Self {
        Self::with_padding(mtm, PAD_Y)
    }

    pub fn with_padding(mtm: MainThreadMarker, pad_y: f64) -> Self {
        let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), NSRect::ZERO);
        scroll.setDrawsBackground(false);
        scroll.setHasVerticalScroller(true);
        scroll.setAutohidesScrollers(true);
        scroll.setDocumentView(Some(&Flipped::new(mtm, NSSize::ZERO)));
        Self { scroll, shown: RefCell::new(None), blocks: RefCell::new(Vec::new()), selected: Cell::new(None), pad_y }
    }

    /// Render `node` (skipped if unchanged) and return the height it needs.
    pub fn show(&self, mtm: MainThreadMarker, node: &Node) -> f64 {
        if self.shown.borrow().as_ref() == Some(node) {
            return self.scroll.documentView().map_or(0.0, |d| d.frame().size.height);
        }
        *self.shown.borrow_mut() = Some(node.clone());
        let mut blocks = Vec::new();
        let built = build(mtm, node, WIDTH - 2.0 * PAD_X, &mut blocks);
        *self.blocks.borrow_mut() = blocks;
        let height = built.size.height + 2.0 * self.pad_y;
        let doc = Flipped::new(mtm, NSSize::new(WIDTH, height));
        built.view.setFrameOrigin(NSPoint::new(PAD_X, self.pad_y));
        doc.addSubview(&built.view);
        // A new document view starts at the top: keep where you'd scrolled to.
        let offset = self.scroll.contentView().bounds().origin;
        self.scroll.setDocumentView(Some(&doc));
        doc.scrollPoint(offset);
        // Keep the selection across re-renders (e.g. while a reply streams in).
        // Only highlighted: scrolling to it is for when you move the selection.
        let keep = self.selected.take().filter(|&i| i < self.block_count());
        self.highlight(keep, false);
        height
    }

    pub fn clear(&self) {
        if self.shown.borrow().is_some() {
            // Drop the old content, so the next one doesn't inherit its scroll position.
            self.scroll.setDocumentView(Some(&Flipped::new(MainThreadMarker::from(&*self.scroll), NSSize::ZERO)));
        }
        *self.shown.borrow_mut() = None;
        self.blocks.borrow_mut().clear();
        self.selected.set(None);
    }

    pub fn block_count(&self) -> usize {
        self.blocks.borrow().len()
    }

    pub fn selected(&self) -> Option<usize> {
        self.selected.get()
    }

    /// Highlight block `i` and scroll to it, or nothing.
    pub fn select(&self, i: Option<usize>) {
        self.highlight(i, true);
    }

    fn highlight(&self, i: Option<usize>, scroll: bool) {
        let blocks = self.blocks.borrow();
        if let Some(old) = self.selected.get().and_then(|o| blocks.get(o)) {
            old.highlight.setFillColor(&NSColor::clearColor());
        }
        let i = i.filter(|&i| i < blocks.len());
        self.selected.set(i);
        if let Some(b) = i.map(|i| &blocks[i]) {
            b.highlight.setFillColor(&NSColor::controlAccentColor());
            if scroll {
                let size = b.view.frame().size;
                let around = NSRect::new(NSPoint::new(0.0, -HL_Y), NSSize::new(size.width, size.height + 2.0 * HL_Y));
                b.view.scrollRectToVisible(around);
            }
        }
    }

    pub fn block_text(&self, i: usize) -> Option<String> {
        self.blocks.borrow().get(i).map(|b| b.text.clone())
    }

    /// How far the visible part ends above the content's end (0: at the bottom).
    pub fn distance_from_bottom(&self) -> f64 {
        let Some(doc) = self.scroll.documentView() else { return 0.0 };
        let clip = self.scroll.contentView().bounds();
        doc.frame().size.height - (clip.origin.y + clip.size.height)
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

fn build(mtm: MainThreadMarker, node: &Node, width: f64, blocks: &mut Vec<Block>) -> Built {
    match node {
        Node::Text { text, style, align, markdown, selectable } => {
            let built = text_view(mtm, text, *style, *align, *markdown, width);
            if *selectable { selectable_block(mtm, built, text, blocks) } else { built }
        }
        Node::Code { text, selectable } => {
            let built = code_view(mtm, text, width);
            if *selectable { selectable_block(mtm, built, text, blocks) } else { built }
        }
        Node::Column { children, gap } => {
            let col = Flipped::new(mtm, NSSize::new(width, 0.0));
            let mut y = 0.0;
            for (i, child) in children.iter().enumerate() {
                if i > 0 {
                    y += f64::from(*gap);
                }
                let b = build(mtm, child, width, blocks);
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
            let inner = build(mtm, child, width * 0.75 - 2.0 * BUBBLE_X, blocks);
            let size = NSSize::new(inner.size.width + 2.0 * BUBBLE_X, inner.size.height + 2.0 * BUBBLE_Y);
            let b = rounded_box(
                mtm,
                NSRect::new(NSPoint::ZERO, size),
                14.0,
                &NSColor::labelColor().colorWithAlphaComponent(0.09),
            );
            // NSBox content isn't flipped: place from the bottom.
            inner.view.setFrameOrigin(NSPoint::new(BUBBLE_X, BUBBLE_Y));
            b.addSubview(&inner.view);
            Built { view: Retained::into_super(b), size, align: *align }
        }
        Node::Quote { child } => {
            let inner = build(mtm, child, width - QUOTE_INSET, blocks);
            let size = NSSize::new(inner.size.width + QUOTE_INSET, inner.size.height);
            let wrap = Flipped::new(mtm, size);
            let bar = rounded_box(
                mtm,
                NSRect::new(NSPoint::ZERO, NSSize::new(3.0, size.height)),
                1.5,
                &NSColor::controlAccentColor().colorWithAlphaComponent(0.8),
            );
            wrap.addSubview(&bar);
            inner.view.setFrameOrigin(NSPoint::new(QUOTE_INSET, 0.0));
            wrap.addSubview(&inner.view);
            Built { view: Retained::into_super(wrap), size, align: Align::Leading }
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
            let heights: Vec<f64> = (0..items.len()).map(|i| panel::row_height(items, i)).collect();
            let col = Flipped::new(mtm, NSSize::new(width, heights.iter().sum()));
            let mut y = 0.0;
            for (i, h) in heights.iter().enumerate() {
                if let Some(cell) = panel::make_cell(mtm, items, i, width, Accessory::None) {
                    cell.setFrameOrigin(NSPoint::new(0.0, y));
                    col.addSubview(&cell);
                }
                y += h;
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

/// Wrap `built` with a highlight that shows when it's selected.
fn selectable_block(mtm: MainThreadMarker, built: Built, text: &str, blocks: &mut Vec<Block>) -> Built {
    let wrap = Flipped::new(mtm, built.size);
    // The highlight reaches past the element, so the wrapper must not clip.
    wrap.setClipsToBounds(false);
    // A slim bar in the margin, left of the element.
    let frame = NSRect::new(NSPoint::new(-HL_GAP - HL_W, 0.0), NSSize::new(HL_W, built.size.height));
    let highlight = rounded_box(mtm, frame, HL_W / 2.0, &NSColor::clearColor());
    wrap.addSubview(&highlight);
    wrap.addSubview(&built.view);
    let view: Retained<NSView> = Retained::into_super(wrap);
    blocks.push(Block { view: view.clone(), highlight, text: text.to_string() });
    Built { view, size: built.size, align: built.align }
}

fn rounded_box(mtm: MainThreadMarker, frame: NSRect, radius: f64, fill: &NSColor) -> Retained<NSBox> {
    let b = NSBox::initWithFrame(NSBox::alloc(mtm), frame);
    b.setBoxType(NSBoxType::Custom);
    b.setBorderWidth(0.0);
    b.setCornerRadius(radius);
    b.setFillColor(fill);
    b.setContentViewMargins(NSSize::new(0.0, 0.0));
    b.setTitlePosition(objc2_app_kit::NSTitlePosition::NoTitle);
    b
}

/// Monospaced, wrapping, in a tinted box the full width.
fn code_view(mtm: MainThreadMarker, text: &str, width: f64) -> Built {
    let l = NSTextField::wrappingLabelWithString(&NSString::from_str(text), mtm);
    l.setFont(Some(&NSFont::monospacedSystemFontOfSize_weight(CODE, unsafe { NSFontWeightRegular })));
    l.setTextColor(Some(&NSColor::labelColor()));
    l.setSelectable(true);
    let inner_w = width - 2.0 * CODE_X;
    let fit = l.cell().map_or(NSSize::new(inner_w, CODE * 1.4), |c| {
        c.cellSizeForBounds(NSRect::new(NSPoint::ZERO, NSSize::new(inner_w, 1.0e6)))
    });
    let h = fit.height.ceil();
    let size = NSSize::new(width, h + 2.0 * CODE_Y);
    let b =
        rounded_box(mtm, NSRect::new(NSPoint::ZERO, size), 8.0, &NSColor::labelColor().colorWithAlphaComponent(0.06));
    // NSBox content isn't flipped: place from the bottom.
    l.setFrame(NSRect::new(NSPoint::new(CODE_X, CODE_Y), NSSize::new(inner_w, h)));
    b.addSubview(&l);
    Built { view: Retained::into_super(b), size, align: Align::Leading }
}

fn text_view(mtm: MainThreadMarker, text: &str, style: TextStyle, align: Align, markdown: bool, width: f64) -> Built {
    let reading = style == TextStyle::Reading;
    let size = match style {
        TextStyle::Secondary => SECONDARY,
        TextStyle::Reading => READING,
        _ => BODY,
    };
    let color = match style {
        TextStyle::Body | TextStyle::Reading => NSColor::labelColor(),
        TextStyle::Secondary => NSColor::secondaryLabelColor(),
        TextStyle::Error => NSColor::systemRedColor(),
    };
    let font = if reading { serif(size) } else { NSFont::systemFontOfSize(size) };
    let l = NSTextField::wrappingLabelWithString(&NSString::from_str(text), mtm);
    l.setFont(Some(&font));
    l.setTextColor(Some(&color));
    l.setSelectable(true);
    if markdown || reading {
        // Without this, selecting the text drops its formatting.
        l.setAllowsEditingTextAttributes(true);
        let line_height = if reading { READING_LINE_HEIGHT } else { 1.0 };
        let plain = if markdown { None } else { Some(text) };
        l.setAttributedStringValue(&styled(text, &font, &color, line_height, plain));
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

/// The system serif (New York) at `size`; SF if it's missing.
fn serif(size: f64) -> Retained<NSFont> {
    let sf = NSFont::systemFontOfSize(size);
    let desc = sf.fontDescriptor().fontDescriptorWithDesign(unsafe { NSFontDescriptorSystemDesignSerif });
    desc.and_then(|d| NSFont::fontWithDescriptor_size(&d, size)).unwrap_or(sf)
}

/// Inline markup → attributed string in `body`'s family and size, `color`,
/// lines `line_height` apart. `plain` text is taken as is, without markup.
fn styled(
    text: &str,
    body: &NSFont,
    color: &NSColor,
    line_height: f64,
    plain: Option<&str>,
) -> Retained<NSMutableAttributedString> {
    let out = NSMutableAttributedString::new();
    let size = body.pointSize();
    let para = NSMutableParagraphStyle::new();
    para.setLineHeightMultiple(line_height);
    let pieces = match plain {
        Some(p) => vec![Span { text: p.to_string(), ..Span::default() }],
        None => spans(text),
    };
    for span in pieces {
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
            NSFont::fontWithDescriptor_size(&desc, size).unwrap_or_else(|| objc2::Message::retain(body))
        };
        let keys = unsafe { [NSFontAttributeName, NSForegroundColorAttributeName, NSParagraphStyleAttributeName] };
        let values: [&AnyObject; 3] = [&font, color, &para];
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
