//! Element renderer: turns a plugin's `Node` tree into AppKit views. Knows
//! nothing about what the elements mean; the panel only asks a [`Region`] for
//! its height and places it above or below the input.

use std::cell::{Cell, RefCell};

use barkley_core::settings::ChatSettings;
use barkley_core::{Align, Node, TextStyle};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{AnyThread, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSBezierPath, NSBox, NSBoxType, NSColor, NSControlSize, NSFont, NSFontAttributeName, NSFontDescriptor,
    NSFontDescriptorSymbolicTraits, NSFontDescriptorSystemDesignSerif, NSFontFamilyAttribute, NSFontSymbolicTrait,
    NSFontTraitsAttribute, NSFontWeightRegular, NSFontWeightTrait, NSForegroundColorAttributeName, NSImage,
    NSImageScaling, NSImageView, NSLinkAttributeName, NSMutableParagraphStyle, NSParagraphStyleAttributeName,
    NSProgressIndicator, NSProgressIndicatorStyle, NSScrollView, NSTextField, NSUnderlineStyleAttributeName, NSView,
};
use objc2_foundation::{
    NSArray, NSAttributedString, NSDictionary, NSMutableAttributedString, NSNumber, NSPoint, NSRange, NSRect, NSSize,
    NSString, NSURL,
};

use crate::panel::{self, Accessory, WIDTH};

const PAD_X: f64 = 24.0;
const PAD_Y: f64 = 16.0;
const BODY: f64 = 15.0;
const SECONDARY: f64 = 13.0;
thread_local! {
    /// `[chat]` from config.toml: reply font, weights, opacities.
    static CHAT: RefCell<ChatSettings> = RefCell::new(ChatSettings::default());
}

/// Use `chat` for chats from now on (values clamped to what makes sense).
pub fn set_chat_style(mut chat: ChatSettings) {
    chat.weight = chat.weight.clamp(100, 900);
    chat.bold_weight = chat.bold_weight.clamp(100, 900);
    chat.text_opacity = chat.text_opacity.clamp(0.0, 1.0);
    chat.glass_opacity = chat.glass_opacity.clamp(0.0, 1.0);
    CHAT.with(|c| *c.borrow_mut() = chat);
}

pub fn chat_style() -> ChatSettings {
    CHAT.with(|c| c.borrow().clone())
}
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
        Node::Row { children, gap } => {
            let mut built = Vec::new();
            let mut x = 0.0;
            for child in children {
                let b = build(mtm, child, (width - x).max(1.0), blocks);
                let at = x;
                x += b.size.width + f64::from(*gap);
                built.push((at, b));
            }
            let h = built.iter().map(|(_, b)| b.size.height).fold(0.0, f64::max);
            let size = NSSize::new((x - f64::from(*gap)).clamp(0.0, width), h);
            let row = Flipped::new(mtm, size);
            for (x, b) in built {
                b.view.setFrameOrigin(NSPoint::new(x, ((h - b.size.height) / 2.0).round()));
                row.addSubview(&b.view);
            }
            Built { view: Retained::into_super(row), size, align: Align::Leading }
        }
        Node::Bubble { child, align } => {
            let inner = build(mtm, child, width * 0.75 - 2.0 * BUBBLE_X, blocks);
            let size = NSSize::new(inner.size.width + 2.0 * BUBBLE_X, inner.size.height + 2.0 * BUBBLE_Y);
            let b = rounded_box(mtm, NSRect::new(NSPoint::ZERO, size), 14.0, &crate::panel::label_alpha(0.09));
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
        Node::Image { path, width: shown, align } => image_view(mtm, path, *shown, *align, width),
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
    let b = rounded_box(mtm, NSRect::new(NSPoint::ZERO, size), 8.0, &crate::panel::label_alpha(0.06));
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
        TextStyle::Body => NSColor::labelColor(),
        // Softer than body text, for long reads.
        TextStyle::Reading => crate::panel::label_alpha(chat_style().text_opacity),
        TextStyle::Secondary => NSColor::secondaryLabelColor(),
        TextStyle::Error => NSColor::systemRedColor(),
    };
    let font = if reading { reading_font(size, chat_style().weight, false) } else { NSFont::systemFontOfSize(size) };
    let l = NSTextField::wrappingLabelWithString(&NSString::from_str(text), mtm);
    l.setFont(Some(&font));
    l.setTextColor(Some(&color));
    l.setSelectable(true);
    if markdown || reading {
        // Without this, selecting the text drops its formatting.
        l.setAllowsEditingTextAttributes(true);
        let line_height = if reading { READING_LINE_HEIGHT } else { 1.0 };
        let plain = if markdown { None } else { Some(text) };
        l.setAttributedStringValue(&styled(text, &font, &color, line_height, plain, reading));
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
/// The chat reply font (`[chat] font`, New York by default) at a CSS-style
/// `weight` (100–900); fonts without that weight use their closest.
fn reading_font(size: f64, weight: u16, italic: bool) -> Retained<NSFont> {
    let chat = chat_style();
    let family = chat.font.trim();
    let sf = NSFont::systemFontOfSize(size);
    let base = if family.is_empty() || family.eq_ignore_ascii_case("New York") {
        sf.fontDescriptor().fontDescriptorWithDesign(unsafe { NSFontDescriptorSystemDesignSerif })
    } else {
        let keys = unsafe { [NSFontFamilyAttribute] };
        let name = NSString::from_str(family);
        let values: [&AnyObject; 1] = [&name];
        let attrs = NSDictionary::from_slices(&keys, &values);
        // SAFETY: the dictionary holds a valid font attribute (family: a string).
        Some(unsafe { NSFontDescriptor::fontDescriptorWithFontAttributes(Some(&attrs)) })
    };
    let Some(base) = base else { return sf };
    let mut symbolic = base.symbolicTraits();
    if italic {
        symbolic |= NSFontDescriptorSymbolicTraits::TraitItalic;
    }
    let symbolic = NSNumber::new_u32(symbolic.0);
    let weight = NSNumber::new_f64(ns_weight(weight));
    let trait_keys = unsafe { [NSFontSymbolicTrait, NSFontWeightTrait] };
    let trait_values: [&AnyObject; 2] = [&symbolic, &weight];
    let traits = NSDictionary::from_slices(&trait_keys, &trait_values);
    let keys = unsafe { [NSFontTraitsAttribute] };
    let values: [&AnyObject; 1] = [&traits];
    let attrs = NSDictionary::from_slices(&keys, &values);
    // SAFETY: traits is a dictionary of number-valued font traits, as AppKit expects.
    let desc = unsafe { base.fontDescriptorByAddingAttributes(&attrs) };
    NSFont::fontWithDescriptor_size(&desc, size).unwrap_or(sf)
}

/// CSS weight (100–900) → AppKit's weight trait (−1…1), between its named weights.
fn ns_weight(css: u16) -> f64 {
    const STOPS: [(f64, f64); 9] = [
        (100.0, -0.8),
        (200.0, -0.6),
        (300.0, -0.4),
        (400.0, 0.0),
        (500.0, 0.23),
        (600.0, 0.3),
        (700.0, 0.4),
        (800.0, 0.56),
        (900.0, 0.62),
    ];
    let css = f64::from(css).clamp(100.0, 900.0);
    let i = STOPS.iter().rposition(|(w, _)| *w <= css).unwrap_or(0).min(STOPS.len() - 2);
    let ((w0, t0), (w1, t1)) = (STOPS[i], STOPS[i + 1]);
    t0 + (t1 - t0) * (css - w0) / (w1 - w0)
}

/// Markdown → attributed string in `body`'s family and size, `color`, lines
/// `line_height` apart: inline `**bold**`, `*italic*`, `` `code` ``, links
/// (`[label](url)` and bare URLs), and per line lists, headings, quotes and
/// rules. `plain` text is taken as is, without markup.
fn styled(
    text: &str,
    body: &NSFont,
    color: &NSColor,
    line_height: f64,
    plain: Option<&str>,
    reading: bool,
) -> Retained<NSMutableAttributedString> {
    let out = NSMutableAttributedString::new();
    let size = body.pointSize();
    let lines: Vec<Line> = match plain {
        Some(p) => vec![Line { kind: LineKind::Plain, depth: 0, text: p.to_string() }],
        None => text.split('\n').map(parse_line).collect(),
    };
    let secondary = NSColor::secondaryLabelColor();
    for (n, line) in lines.iter().enumerate() {
        let para = NSMutableParagraphStyle::new();
        para.setLineHeightMultiple(line_height);
        let indent = LIST_INDENT * line.depth as f64;
        let (prefix, line_color, heading) = match &line.kind {
            LineKind::Bullet => ("•\t".to_string(), color, 0),
            LineKind::Number(num) => (format!("{num}.\t"), color, 0),
            LineKind::Heading(level) => (String::new(), color, *level),
            LineKind::Quote => ("▎ ".to_string(), &*secondary, 0),
            LineKind::Rule => ("――――――――".to_string(), &*secondary, 0),
            LineKind::Plain => (String::new(), color, 0),
        };
        if matches!(line.kind, LineKind::Bullet | LineKind::Number(_)) {
            // A hanging indent: wrapped lines start under the text, not the marker.
            para.setFirstLineHeadIndent(indent);
            para.setHeadIndent(indent + LIST_INDENT);
            para.setTabStops(Some(&NSArray::new()));
            para.setDefaultTabInterval(indent + LIST_INDENT);
        }
        if heading > 0 && n > 0 {
            para.setParagraphSpacingBefore(4.0);
        }
        let line_size = match heading {
            1 => size + 3.0,
            2 => size + 1.5,
            _ => size,
        };
        let mut pieces = vec![Span { text: prefix, ..Span::default() }];
        pieces.extend(if plain.is_some() {
            vec![Span { text: line.text.clone(), ..Span::default() }]
        } else {
            spans(&line.text)
        });
        if n + 1 < lines.len() {
            pieces.push(Span { text: "\n".into(), ..Span::default() });
        }
        for span in pieces.into_iter().filter(|s| !s.text.is_empty()) {
            let font = if span.code {
                NSFont::monospacedSystemFontOfSize_weight(line_size - 1.0, unsafe { NSFontWeightRegular })
            } else if reading {
                let chat = chat_style();
                let weight = if span.bold || heading > 0 { chat.bold_weight } else { chat.weight };
                reading_font(line_size, weight, span.italic || line.kind == LineKind::Quote)
            } else {
                let mut traits = NSFontDescriptorSymbolicTraits::empty();
                if span.bold || heading > 0 {
                    traits |= NSFontDescriptorSymbolicTraits::TraitBold;
                }
                if span.italic || line.kind == LineKind::Quote {
                    traits |= NSFontDescriptorSymbolicTraits::TraitItalic;
                }
                let desc = body.fontDescriptor().fontDescriptorWithSymbolicTraits(traits);
                NSFont::fontWithDescriptor_size(&desc, line_size).unwrap_or_else(|| objc2::Message::retain(body))
            };
            let link_color = NSColor::linkColor();
            let piece = NSMutableAttributedString::new();
            let base = {
                let keys =
                    unsafe { [NSFontAttributeName, NSForegroundColorAttributeName, NSParagraphStyleAttributeName] };
                let fg: &NSColor = if span.link.is_some() { &link_color } else { line_color };
                let values: [&AnyObject; 3] = [&font, fg, &para];
                NSDictionary::from_slices(&keys, &values)
            };
            let attributed = unsafe {
                NSAttributedString::initWithString_attributes(
                    NSAttributedString::alloc(),
                    &NSString::from_str(&span.text),
                    Some(&base),
                )
            };
            piece.appendAttributedString(&attributed);
            if let Some(url) = span.link.as_deref().and_then(|u| NSURL::URLWithString(&NSString::from_str(u))) {
                let range = NSRange::new(0, piece.length());
                unsafe {
                    piece.addAttribute_value_range(NSLinkAttributeName, &url, range);
                    piece.addAttribute_value_range(NSUnderlineStyleAttributeName, &NSNumber::new_isize(1), range);
                }
            }
            out.appendAttributedString(&piece);
        }
    }
    out
}

/// One line with inline markup only (`**bold**`, `*italic*`, `` `code` ``) in
/// the system font, cut off with "…" when it's too long.
pub fn inline(text: &str, size: f64, color: &NSColor) -> Retained<NSMutableAttributedString> {
    let para = NSMutableParagraphStyle::new();
    para.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingTail);
    let out = NSMutableAttributedString::new();
    let system = NSFont::systemFontOfSize(size);
    for span in spans(text) {
        let mut traits = NSFontDescriptorSymbolicTraits::empty();
        traits.set(NSFontDescriptorSymbolicTraits::TraitBold, span.bold);
        traits.set(NSFontDescriptorSymbolicTraits::TraitItalic, span.italic);
        let font = if span.code {
            NSFont::monospacedSystemFontOfSize_weight(size - 1.0, unsafe { NSFontWeightRegular })
        } else {
            let desc = system.fontDescriptor().fontDescriptorWithSymbolicTraits(traits);
            NSFont::fontWithDescriptor_size(&desc, size).unwrap_or_else(|| system.clone())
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

/// The tallest a picture in a view gets, and its corner radius.
const IMAGE_MAX_H: f64 = 180.0;
const IMAGE_RADIUS: f64 = 12.0;

/// A picture from `path`, scaled down to fit (never up), with rounded corners.
/// A file that won't load shows as "📎 name".
fn image_view(mtm: MainThreadMarker, path: &str, shown: Option<u32>, align: Align, width: f64) -> Built {
    let image = NSImage::initWithContentsOfFile(NSImage::alloc(), &NSString::from_str(path));
    let Some(image) = image.filter(|i| i.size().width > 0.0 && i.size().height > 0.0) else {
        let name = path.rsplit('/').next().unwrap_or(path);
        let mut b = text_view(mtm, &format!("📎 {name}"), TextStyle::Secondary, align, false, width);
        b.align = align;
        return b;
    };
    let natural = image.size();
    let wanted = shown.map_or(1.0, |w| f64::from(w) / natural.width);
    let scale = (width * 0.6 / natural.width).min(IMAGE_MAX_H / natural.height).min(wanted);
    let size = NSSize::new((natural.width * scale).round(), (natural.height * scale).round());
    let view = NSImageView::imageViewWithImage(&image, mtm);
    view.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
    view.setFrame(NSRect::new(NSPoint::ZERO, size));
    view.setWantsLayer(true);
    if let Some(layer) = view.layer() {
        layer.setCornerRadius(IMAGE_RADIUS.min(size.height / 6.0));
        layer.setMasksToBounds(true);
    }
    Built { view: Retained::into_super(Retained::into_super(view)), size, align }
}

/// How far a list item's text sits from its marker, and each nesting level.
const LIST_INDENT: f64 = 18.0;

#[derive(Debug, Clone, PartialEq)]
enum LineKind {
    Plain,
    Bullet,
    Number(u32),
    /// `#` count, 1–6.
    Heading(usize),
    Quote,
    Rule,
}

#[derive(Debug, Clone, PartialEq)]
struct Line {
    kind: LineKind,
    /// List nesting (two leading spaces a level).
    depth: usize,
    text: String,
}

/// What one line of Markdown is, and its text without the marker.
fn parse_line(raw: &str) -> Line {
    let trimmed = raw.trim_start();
    let depth = (raw.len() - trimmed.len()) / 2;
    let line = |kind, text: &str| Line { kind, depth, text: text.to_string() };
    if ["---", "***", "___"].contains(&trimmed.trim_end()) {
        return line(LineKind::Rule, "");
    }
    for bullet in ["- ", "* ", "+ "] {
        if let Some(rest) = trimmed.strip_prefix(bullet) {
            return line(LineKind::Bullet, rest);
        }
    }
    if let Some((num, rest)) = trimmed.split_once(". ")
        && !num.is_empty()
        && num.len() <= 3
        && let Ok(n) = num.parse()
    {
        return line(LineKind::Number(n), rest);
    }
    let hashes = trimmed.chars().take_while(|&c| c == '#').count();
    if (1..=6).contains(&hashes) && trimmed[hashes..].starts_with(' ') {
        return Line { kind: LineKind::Heading(hashes), depth: 0, text: trimmed[hashes..].trim().to_string() };
    }
    if let Some(rest) = trimmed.strip_prefix('>') {
        return line(LineKind::Quote, rest.trim_start());
    }
    Line { kind: LineKind::Plain, depth: 0, text: raw.to_string() }
}

#[derive(Debug, Default, Clone, PartialEq)]
struct Span {
    text: String,
    bold: bool,
    italic: bool,
    code: bool,
    /// Where the text links to.
    link: Option<String>,
}

/// `**bold**`, `*italic*` and `` `code` ``; a marker with no closing pair is
/// plain text, and nothing is parsed inside code.
fn spans(text: &str) -> Vec<Span> {
    let mut out: Vec<Span> = Vec::new();
    let mut cur = Span::default();
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        // Links: `[label](url)`, or a bare URL.
        if !cur.code
            && let Some((label, url, len)) = link_at(rest, cur.text.chars().last())
        {
            if !cur.text.is_empty() {
                out.push(std::mem::take(&mut cur.text).into_span(&cur));
            }
            out.push(Span { text: label, link: Some(url), ..cur.clone() });
            rest = &rest[len..];
            continue;
        }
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

/// A link starting at `rest`: its label, URL and length in bytes. A bare URL
/// needs a word boundary before it (`prev`) and ends before trailing punctuation.
fn link_at(rest: &str, prev: Option<char>) -> Option<(String, String, usize)> {
    if let Some(after) = rest.strip_prefix('[') {
        let close = after.find("](")?;
        let label = &after[..close];
        let url_start = &after[close + 2..];
        let end = url_start.find(')')?;
        let url = &url_start[..end];
        // Only web and mail links open: a reply can quote fetched pages, and a
        // harmless label over file:// or an app's scheme would launch things.
        let safe = ["https://", "http://", "mailto:"].iter().any(|p| url.starts_with(p));
        if label.contains('\n') || url.contains(char::is_whitespace) || !safe {
            return None;
        }
        return Some((label.replace("**", "").replace('`', ""), url.to_string(), 1 + close + 2 + end + 1));
    }
    if prev.is_some_and(|p| p.is_alphanumeric()) || !(rest.starts_with("https://") || rest.starts_with("http://")) {
        return None;
    }
    let end = rest.find(|c: char| c.is_whitespace() || c == '<' || c == '>').unwrap_or(rest.len());
    let url = rest[..end].trim_end_matches(['.', ',', ';', ':', '!', '?', ')', '\'', '"']);
    Some((url.to_string(), url.to_string(), url.len()))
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

    #[test]
    fn only_web_and_mail_links_open() {
        assert!(link_at("[docs](https://x.org)", None).is_some());
        assert!(link_at("[mail](mailto:a@b.c)", None).is_some());
        assert!(link_at("[docs](file:///Applications/Tool.app)", None).is_none());
        assert!(link_at("[docs](someapp://run)", None).is_none());
    }

    fn s(text: &str, bold: bool, italic: bool, code: bool) -> Span {
        Span { text: text.into(), bold, italic, code, link: None }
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
    fn css_weights_map_to_appkit_weights() {
        assert_eq!(ns_weight(400), 0.0);
        assert_eq!(ns_weight(700), 0.4);
        assert_eq!(ns_weight(50), -0.8);
        assert!((ns_weight(350) - -0.2).abs() < 1e-9);
        assert_eq!(ns_weight(950), 0.62);
    }

    #[test]
    fn parses_links() {
        let link = |t: &str, u: &str| Span { text: t.into(), link: Some(u.into()), ..Span::default() };
        assert_eq!(
            spans("see [Docs](https://a.b/c) or https://x.y/z."),
            [
                s("see ", false, false, false),
                link("Docs", "https://a.b/c"),
                s(" or ", false, false, false),
                link("https://x.y/z", "https://x.y/z"),
                s(".", false, false, false),
            ]
        );
        assert_eq!(spans("[not a link] (x)"), [s("[not a link] (x)", false, false, false)]);
    }

    #[test]
    fn parses_line_kinds() {
        assert_eq!(parse_line("- item").kind, LineKind::Bullet);
        assert_eq!(parse_line("  * nested").depth, 1);
        assert_eq!(parse_line("12. twelfth").kind, LineKind::Number(12));
        assert_eq!(parse_line("## Head").kind, LineKind::Heading(2));
        assert_eq!(parse_line("## Head").text, "Head");
        assert_eq!(parse_line("> quoted").kind, LineKind::Quote);
        assert_eq!(parse_line("---").kind, LineKind::Rule);
        assert_eq!(parse_line("#hashtag").kind, LineKind::Plain);
        assert_eq!(parse_line("3.14 is pi").kind, LineKind::Plain);
    }

    #[test]
    fn unclosed_markers_stay_literal() {
        assert_eq!(spans("2 * 3 = 6"), [s("2 * 3 = 6", false, false, false)]);
        assert_eq!(spans("**open"), [s("**open", false, false, false)]);
        assert_eq!(spans("ä **ö**"), [s("ä ", false, false, false), s("ö", true, false, false)]);
    }
}
