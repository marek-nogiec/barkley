//! Files dropped on the input: reading them off a drag, and the chips that
//! show them in the tray under the text (✕ on hover removes one).

use std::cell::{Cell, OnceCell};
use std::path::Path;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSBitmapImageFileType, NSBitmapImageRep, NSBox, NSBoxType, NSButton, NSColor, NSDraggingInfo, NSEvent, NSFont,
    NSImage, NSImageScaling, NSImageView, NSLineBreakMode, NSPasteboard, NSPasteboardTypeFileURL, NSPasteboardTypePNG,
    NSPasteboardTypeString, NSPasteboardTypeTIFF, NSTextField, NSTrackingArea, NSTrackingAreaOptions, NSView,
    NSWorkspace,
};
use objc2_foundation::{NSDictionary, NSPoint, NSRect, NSSize, NSString, NSURL};

use crate::controller;

/// A chip's height, and the gap between chips (and rows of them).
pub const CHIP_H: f64 = 26.0;
pub const CHIP_GAP: f64 = 6.0;
const THUMB: f64 = 20.0;
const CLOSE: f64 = 15.0;
const NAME_MAX_W: f64 = 180.0;

/// The file paths on a drag, if it carries files. Called on every mouse
/// move of a drag, so nothing is copied here: the drop runs [`keep`].
pub fn dragged_files(sender: &ProtocolObject<dyn NSDraggingInfo>) -> Vec<String> {
    let pb = sender.draggingPasteboard();
    let Some(items) = pb.pasteboardItems() else { return Vec::new() };
    items
        .iter()
        .filter_map(|item| item.stringForType(unsafe { NSPasteboardTypeFileURL }))
        .filter_map(|url| NSURL::URLWithString(&url))
        .filter_map(|url| url.path())
        .map(|p| p.to_string())
        .collect()
}

/// `path`, or a copy of it in Barkley's cache when it's a temporary file
/// that may soon be gone (a screenshot's floating thumbnail, an app's drag
/// promise), so the chat can still show it later.
pub fn keep(path: &str) -> String {
    if !is_temporary(path) || !Path::new(path).is_file() {
        return path.to_string();
    }
    let copy = || -> Option<String> {
        let name = Path::new(path).file_name()?;
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_millis();
        clean_up_drops();
        let dir = cache_dir("dropped")?.join(stamp.to_string());
        std::fs::create_dir_all(&dir).ok()?;
        let to = dir.join(name);
        std::fs::copy(path, &to).ok()?;
        Some(to.to_string_lossy().into_owned())
    };
    copy().unwrap_or_else(|| path.to_string())
}

/// How long copied drops and pasted images are kept.
const DROP_TTL: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// Barkley's cache folder `name` (`dropped`, `pasted`).
fn cache_dir(name: &str) -> Option<std::path::PathBuf> {
    Some(Path::new(&std::env::var_os("HOME")?).join("Library/Caches/barkley").join(name))
}

/// Forget copied drops and pasted images older than a day (their chats then
/// show the path as text).
pub fn clean_up_drops() {
    for dir in ["dropped", "pasted"].into_iter().filter_map(cache_dir) {
        clean_up(&dir, DROP_TTL);
    }
}

/// Delete `dir`'s entries (one folder per drop) last changed over `ttl` ago.
fn clean_up(dir: &Path, ttl: std::time::Duration) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let old = entry.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|age| age > ttl));
        if old {
            let path = entry.path();
            let _ = if path.is_dir() { std::fs::remove_dir_all(&path) } else { std::fs::remove_file(&path) };
        }
    }
}

/// Under the system's temporary folders (`/var/folders`, `/tmp`).
fn is_temporary(path: &str) -> bool {
    let path = path.strip_prefix("/private").unwrap_or(path);
    ["/var/folders/", "/tmp/"].iter().any(|t| path.starts_with(t))
}

/// What ⌘V should attach: copied files, or a copied image (saved as a PNG)
/// when there's no text to paste instead. Empty: paste as usual.
pub fn pasted_files() -> Vec<String> {
    let pb = NSPasteboard::generalPasteboard();
    let files: Vec<String> = pb
        .pasteboardItems()
        .into_iter()
        .flatten()
        .filter_map(|item| item.stringForType(unsafe { NSPasteboardTypeFileURL }))
        .filter_map(|url| NSURL::URLWithString(&url))
        .filter(|url| url.isFileURL())
        .filter_map(|url| url.path())
        .map(|p| keep(&p.to_string()))
        .collect();
    if !files.is_empty() {
        return files;
    }
    // Text that also carries a picture of itself (rich text, web pages) pastes as text.
    if pb.stringForType(unsafe { NSPasteboardTypeString }).is_some() {
        return Vec::new();
    }
    let png = pb.dataForType(unsafe { NSPasteboardTypePNG }).map(|d| d.to_vec()).or_else(|| {
        let tiff = pb.dataForType(unsafe { NSPasteboardTypeTIFF })?;
        let rep = NSBitmapImageRep::imageRepWithData(&tiff)?;
        let props = NSDictionary::new();
        unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &props) }.map(|d| d.to_vec())
    });
    png.and_then(|bytes| save_pasted(&bytes)).into_iter().collect()
}

/// A pasted image as a file the plugin can read: in Barkley's cache folder.
fn save_pasted(png: &[u8]) -> Option<String> {
    clean_up_drops();
    let dir = cache_dir("pasted")?;
    std::fs::create_dir_all(&dir).ok()?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_millis();
    let path = dir.join(format!("Pasted image {stamp}.png"));
    std::fs::write(&path, png).ok()?;
    Some(path.to_string_lossy().into_owned())
}

pub struct ChipIvars {
    index: Cell<usize>,
    close: OnceCell<Retained<NSButton>>,
}

define_class!(
    // SAFETY: NSView has no subclassing requirements; no Drop impl.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "BarkleyChip"]
    #[ivars = ChipIvars]
    /// One dropped file: thumbnail or icon, name, and ✕ while hovered.
    pub struct Chip;

    impl Chip {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, _e: &NSEvent) {
            self.show_close(true);
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _e: &NSEvent) {
            self.show_close(false);
        }

        #[unsafe(method(removeChip:))]
        fn remove_chip(&self, _sender: Option<&AnyObject>) {
            controller::remove_file(self.ivars().index.get());
        }
    }
);

impl Chip {
    fn show_close(&self, on: bool) {
        if let Some(b) = self.ivars().close.get() {
            b.setHidden(!on);
        }
    }

    /// A chip for `path`, the `index`th file, at its natural width.
    pub fn new(mtm: MainThreadMarker, path: &str, index: usize) -> Retained<Self> {
        let name = Path::new(path).file_name().map_or(path.into(), |n| n.to_string_lossy().into_owned());
        let label = NSTextField::labelWithString(&NSString::from_str(&name), mtm);
        label.setFont(Some(&NSFont::systemFontOfSize(12.0)));
        label.setTextColor(Some(&NSColor::labelColor()));
        label.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
        let name_w = label.cell().map_or(80.0, |c| c.cellSize().width).ceil().min(NAME_MAX_W);
        let width = 4.0 + THUMB + 6.0 + name_w + 6.0 + CLOSE + 5.0;

        let this = Self::alloc(mtm).set_ivars(ChipIvars { index: Cell::new(index), close: OnceCell::new() });
        let frame = NSRect::new(NSPoint::ZERO, NSSize::new(width, CHIP_H));
        let chip: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };

        let bg = NSBox::initWithFrame(NSBox::alloc(mtm), NSRect::new(NSPoint::ZERO, frame.size));
        bg.setBoxType(NSBoxType::Custom);
        bg.setBorderWidth(0.0);
        bg.setCornerRadius(8.0);
        bg.setFillColor(&NSColor::labelColor().colorWithAlphaComponent(0.09));
        bg.setTitlePosition(objc2_app_kit::NSTitlePosition::NoTitle);
        chip.addSubview(&bg);

        let thumb = NSImageView::imageViewWithImage(&preview(path), mtm);
        thumb.setFrame(NSRect::new(NSPoint::new(4.0, (CHIP_H - THUMB) / 2.0), NSSize::new(THUMB, THUMB)));
        thumb.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
        thumb.setWantsLayer(true);
        if let Some(layer) = thumb.layer() {
            layer.setCornerRadius(4.0);
            layer.setMasksToBounds(true);
        }
        chip.addSubview(&thumb);

        label.setFrame(NSRect::new(NSPoint::new(4.0 + THUMB + 6.0, (CHIP_H - 16.0) / 2.0), NSSize::new(name_w, 16.0)));
        chip.addSubview(&label);

        if let Some(x) = NSImage::imageWithSystemSymbolName_accessibilityDescription(
            &NSString::from_str("xmark.circle.fill"),
            Some(&NSString::from_str("Remove")),
        ) {
            let close =
                unsafe { NSButton::buttonWithImage_target_action(&x, Some(&chip), Some(sel!(removeChip:)), mtm) };
            close.setBordered(false);
            close.setContentTintColor(Some(&NSColor::secondaryLabelColor()));
            close.setFrame(NSRect::new(
                NSPoint::new(width - CLOSE - 5.0, (CHIP_H - CLOSE) / 2.0),
                NSSize::new(CLOSE, CLOSE),
            ));
            close.setHidden(true);
            chip.addSubview(&close);
            let _ = chip.ivars().close.set(close);
        }

        let options = NSTrackingAreaOptions::MouseEnteredAndExited
            | NSTrackingAreaOptions::ActiveAlways
            | NSTrackingAreaOptions::InVisibleRect;
        let area = unsafe {
            NSTrackingArea::initWithRect_options_owner_userInfo(
                NSTrackingArea::alloc(),
                NSRect::ZERO,
                options,
                Some(&chip),
                None,
            )
        };
        chip.addTrackingArea(&area);
        chip
    }
}

/// An image's own picture, else the file's Finder icon.
fn preview(path: &str) -> Retained<NSImage> {
    let image_ext = ["png", "jpg", "jpeg", "gif", "heic", "webp", "tiff", "bmp"];
    let is_image = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| image_ext.contains(&e.to_lowercase().as_str()));
    let ns = NSString::from_str(path);
    is_image
        .then(|| NSImage::initWithContentsOfFile(NSImage::alloc(), &ns))
        .flatten()
        .unwrap_or_else(|| NSWorkspace::sharedWorkspace().iconForFile(&ns))
}

/// Lay `chips` out left to right in rows `width` wide, starting at `inset`;
/// returns the height they take (0 with none).
pub fn flow(chips: &[Retained<Chip>], width: f64, inset: f64) -> f64 {
    let (mut x, mut y) = (inset, inset);
    for chip in chips {
        let w = chip.frame().size.width.min(width - 2.0 * inset);
        if x > inset && x + w > width - inset {
            x = inset;
            y += CHIP_H + CHIP_GAP;
        }
        chip.setFrame(NSRect::new(NSPoint::new(x, y), NSSize::new(w, CHIP_H)));
        x += w + CHIP_GAP;
    }
    if chips.is_empty() { 0.0 } else { y + CHIP_H + inset }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temporary_files_are_copied_to_the_cache() {
        assert!(is_temporary("/private/var/folders/_k/x/T/TemporaryItems/shot.png"));
        assert!(is_temporary("/tmp/a.png"));
        assert!(!is_temporary("/Users/me/Desktop/shot.png"));
        let tmp = std::env::temp_dir().join("barkley-keep-test.txt");
        std::fs::write(&tmp, "hi").unwrap();
        let kept = keep(&tmp.to_string_lossy());
        assert!(kept.contains("Library/Caches/barkley/dropped/"), "{kept}");
        assert_eq!(std::fs::read_to_string(&kept).unwrap(), "hi");
        std::fs::remove_dir_all(Path::new(&kept).parent().unwrap()).unwrap();
        assert_eq!(keep("/Users/nobody/missing.png"), "/Users/nobody/missing.png");
    }

    #[test]
    fn clean_up_removes_only_old_entries() {
        let dir = std::env::temp_dir().join("barkley-clean-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("1")).unwrap();
        std::fs::write(dir.join("1/a.png"), "x").unwrap();
        clean_up(&dir, std::time::Duration::from_secs(3600));
        assert!(dir.join("1/a.png").exists(), "fresh drops stay");
        std::thread::sleep(std::time::Duration::from_millis(20));
        clean_up(&dir, std::time::Duration::from_millis(1));
        assert!(!dir.join("1").exists(), "old drops go");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
