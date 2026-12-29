//! Global hotkeys: double-tap ⌘ (needs Accessibility) and a chord fallback
//! via Carbon `RegisterEventHotKey` (needs no permission).

use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::rc::{Rc, Weak};
use std::str::FromStr;

use block2::RcBlock;
use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{NSEvent, NSEventMask, NSEventModifierFlags, NSEventType};
use objc2_foundation::{NSDictionary, NSNumber, NSString, NSTimer};

/// Max gap between taps, and max length of each tap, in seconds.
const TAP_WINDOW: f64 = 0.3;

#[derive(Debug, Clone, Copy, PartialEq)]
enum TapState {
    Idle,
    FirstDown(f64),
    FirstUp(f64),
}

/// ⌘down → ⌘up → ⌘down, each step within `TAP_WINDOW`, no other key or
/// modifier in between.
#[derive(Debug)]
pub struct DoubleTap {
    state: TapState,
    cmd_down: bool,
}

impl Default for DoubleTap {
    fn default() -> Self {
        Self { state: TapState::Idle, cmd_down: false }
    }
}

impl DoubleTap {
    /// Feed a modifier change. Returns `true` when a double tap completes.
    pub fn flags_changed(&mut self, t: f64, cmd: bool, other_modifiers: bool) -> bool {
        let was_down = std::mem::replace(&mut self.cmd_down, cmd);
        if other_modifiers {
            self.state = TapState::Idle;
            return false;
        }
        match (was_down, cmd) {
            (false, true) => match self.state {
                TapState::FirstUp(up) if t - up <= TAP_WINDOW => {
                    self.state = TapState::Idle;
                    return true;
                }
                _ => self.state = TapState::FirstDown(t),
            },
            (true, false) => {
                self.state = match self.state {
                    TapState::FirstDown(down) if t - down <= TAP_WINDOW => TapState::FirstUp(t),
                    _ => TapState::Idle,
                }
            }
            _ => {}
        }
        false
    }

    pub fn key_down(&mut self) {
        self.state = TapState::Idle;
    }
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXIsProcessTrustedWithOptions(options: *const c_void) -> bool;
    static kAXTrustedCheckOptionPrompt: *const c_void;
}

/// Whether we have Accessibility trust; with `prompt`, macOS asks for it if not.
fn accessibility(prompt: bool) -> bool {
    if !prompt {
        // SAFETY: takes nothing, only reads the trust state.
        return unsafe { AXIsProcessTrusted() };
    }
    // SAFETY: kAXTrustedCheckOptionPrompt is a CFStringRef constant, toll-free
    // bridged to NSString; the dictionary outlives the call.
    unsafe {
        let key: &NSString = &*kAXTrustedCheckOptionPrompt.cast::<NSString>();
        let yes = NSNumber::new_bool(true);
        let opts = NSDictionary::from_slices(&[key], &[&*yes]);
        AXIsProcessTrustedWithOptions(Retained::as_ptr(&opts).cast())
    }
}

/// The active hotkeys; dropping it turns them off.
#[derive(Default)]
pub struct Hotkeys {
    monitors: Vec<Retained<AnyObject>>,
    _manager: Option<GlobalHotKeyManager>,
}

impl Drop for Hotkeys {
    fn drop(&mut self) {
        remove_monitors(&self.monitors);
    }
}

fn remove_monitors(monitors: &[Retained<AnyObject>]) {
    for m in monitors {
        // SAFETY: `m` came from add…MonitorForEvents and is removed once, on drop.
        unsafe { NSEvent::removeMonitor(m) };
    }
}

impl Hotkeys {
    /// The hotkeys, and why the chord didn't work, if it didn't. `prompt`: ask
    /// for Accessibility when double-⌘ needs it.
    pub fn install(
        double_cmd: bool,
        chord: &str,
        prompt: bool,
        on_trigger: impl Fn() + Clone + 'static,
    ) -> (Rc<RefCell<Self>>, Option<String>) {
        let this = Rc::new(RefCell::new(Self::default()));
        let mut problem = None;

        if !chord.trim().is_empty() {
            match install_chord(chord) {
                Ok(m) => this.borrow_mut()._manager = Some(m),
                Err(e) => {
                    eprintln!("barkley: chord hotkey {chord:?} unavailable: {e}");
                    problem = Some(e);
                }
            }
        }

        if double_cmd {
            if accessibility(prompt) {
                this.borrow_mut().monitors = install_double_cmd(on_trigger);
            } else {
                // Monitors only receive events once trusted; poll until the
                // user flips the switch in System Settings.
                eprintln!("barkley: waiting for Accessibility permission for double-⌘");
                let hotkeys: Weak<RefCell<Self>> = Rc::downgrade(&this);
                let block = RcBlock::new(move |timer: NonNull<NSTimer>| {
                    let Some(hotkeys) = hotkeys.upgrade() else {
                        return unsafe { timer.as_ref() }.invalidate(); // replaced since
                    };
                    if accessibility(false) {
                        unsafe { timer.as_ref() }.invalidate();
                        hotkeys.borrow_mut().monitors = install_double_cmd(on_trigger.clone());
                        eprintln!("barkley: Accessibility granted, double-⌘ active");
                    }
                });
                unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(2.0, true, &block) };
            }
        }
        (this, problem)
    }
}

/// Why `chord` can't be the hotkey (another app has it, …). Call it with
/// Barkley's own hotkeys off.
pub fn check(chord: &str) -> Result<(), String> {
    let hotkey = HotKey::from_str(chord).map_err(|e| e.to_string())?;
    let manager = GlobalHotKeyManager::new().map_err(|e| e.to_string())?;
    manager.register(hotkey).map_err(|e| e.to_string()) // dropping it unregisters
}

/// Catches the shortcuts pressed in our own panel until dropped, before the
/// input or the menus see them.
pub struct Recorder {
    monitor: Option<Retained<AnyObject>>,
}

impl Recorder {
    pub fn start(on_chord: impl Fn(&str) + 'static) -> Self {
        let block = RcBlock::new(move |ev: NonNull<NSEvent>| -> *mut NSEvent {
            // SAFETY: AppKit passes a valid event for the length of the call.
            let event = unsafe { ev.as_ref() };
            let Some(chord) = chord(event.keyCode(), event.modifierFlags()) else { return ev.as_ptr() };
            if !event.isARepeat() {
                on_chord(&chord);
            }
            std::ptr::null_mut()
        });
        // SAFETY: the block returns the event it got, or null to swallow it.
        let monitor = unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::KeyDown, &block) };
        Self { monitor }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        remove_monitors(self.monitor.as_slice());
    }
}

/// A key press as config.toml writes it (`"alt+space"`). `None` when it can't be
/// a global hotkey: plain typing (no ⌘, ⌥ or ⌃), Esc, or a key we don't know.
fn chord(key_code: u16, flags: NSEventModifierFlags) -> Option<String> {
    let key = key_token(key_code)?;
    let mut chord = String::new();
    for (flag, name) in [
        (NSEventModifierFlags::Control, "ctrl+"),
        (NSEventModifierFlags::Option, "alt+"),
        (NSEventModifierFlags::Shift, "shift+"),
        (NSEventModifierFlags::Command, "cmd+"),
    ] {
        if flags.contains(flag) {
            chord.push_str(name);
        }
    }
    let modified =
        flags.intersects(NSEventModifierFlags::Control | NSEventModifierFlags::Option | NSEventModifierFlags::Command);
    let f_key = key.len() > 1 && key.starts_with('f');
    (modified || f_key).then(|| chord + key)
}

/// macOS virtual key code → the key's name in a chord.
fn key_token(code: u16) -> Option<&'static str> {
    Some(KEYS.iter().find(|(c, _)| *c == code)?.1)
}

#[rustfmt::skip]
const KEYS: &[(u16, &str)] = &[
    (0x00, "a"), (0x01, "s"), (0x02, "d"), (0x03, "f"), (0x04, "h"), (0x05, "g"), (0x06, "z"), (0x07, "x"),
    (0x08, "c"), (0x09, "v"), (0x0b, "b"), (0x0c, "q"), (0x0d, "w"), (0x0e, "e"), (0x0f, "r"), (0x10, "y"),
    (0x11, "t"), (0x12, "1"), (0x13, "2"), (0x14, "3"), (0x15, "4"), (0x16, "6"), (0x17, "5"), (0x18, "equal"),
    (0x19, "9"), (0x1a, "7"), (0x1b, "minus"), (0x1c, "8"), (0x1d, "0"), (0x1e, "bracketright"), (0x1f, "o"),
    (0x20, "u"), (0x21, "bracketleft"), (0x22, "i"), (0x23, "p"), (0x24, "enter"), (0x25, "l"), (0x26, "j"),
    (0x27, "quote"), (0x28, "k"), (0x29, "semicolon"), (0x2a, "backslash"), (0x2b, "comma"), (0x2c, "slash"),
    (0x2d, "n"), (0x2e, "m"), (0x2f, "period"), (0x30, "tab"), (0x31, "space"), (0x32, "backquote"),
    (0x33, "backspace"), (0x73, "home"), (0x74, "pageup"), (0x75, "delete"), (0x77, "end"), (0x79, "pagedown"),
    (0x7b, "left"), (0x7c, "right"), (0x7d, "down"), (0x7e, "up"),
    (0x7a, "f1"), (0x78, "f2"), (0x63, "f3"), (0x76, "f4"), (0x60, "f5"), (0x61, "f6"), (0x62, "f7"),
    (0x64, "f8"), (0x65, "f9"), (0x6d, "f10"), (0x67, "f11"), (0x6f, "f12"), (0x69, "f13"), (0x6b, "f14"),
    (0x71, "f15"), (0x6a, "f16"), (0x40, "f17"), (0x4f, "f18"), (0x50, "f19"),
];

fn install_chord(chord: &str) -> Result<GlobalHotKeyManager, String> {
    let hotkey = HotKey::from_str(chord).map_err(|e| e.to_string())?;
    let manager = GlobalHotKeyManager::new().map_err(|e| e.to_string())?;
    manager.register(hotkey).map_err(|e| e.to_string())?;
    GlobalHotKeyEvent::set_event_handler(Some(|e: GlobalHotKeyEvent| {
        if e.state() == HotKeyState::Pressed {
            dispatch2::DispatchQueue::main().exec_async(crate::controller::toggle_panel);
        }
    }));
    Ok(manager)
}

fn install_double_cmd(on_trigger: impl Fn() + 'static) -> Vec<Retained<AnyObject>> {
    let detector = Rc::new(RefCell::new(DoubleTap::default()));
    let handle = Rc::new(move |ev: &NSEvent| {
        let fire = match ev.r#type() {
            NSEventType::KeyDown => {
                detector.borrow_mut().key_down();
                false
            }
            NSEventType::FlagsChanged => {
                let flags = ev.modifierFlags();
                let others = flags.intersects(
                    NSEventModifierFlags::Shift | NSEventModifierFlags::Control | NSEventModifierFlags::Option,
                );
                detector.borrow_mut().flags_changed(
                    ev.timestamp(),
                    flags.contains(NSEventModifierFlags::Command),
                    others,
                )
            }
            _ => false,
        };
        if fire {
            on_trigger();
        }
    });

    let mask = NSEventMask::FlagsChanged | NSEventMask::KeyDown;
    let mut monitors = Vec::new();

    let h = Rc::clone(&handle);
    let global = RcBlock::new(move |ev: NonNull<NSEvent>| h(unsafe { ev.as_ref() }));
    monitors.extend(NSEvent::addGlobalMonitorForEventsMatchingMask_handler(mask, &global));

    // Our own panel's events never reach the global monitor.
    let h = Rc::clone(&handle);
    let local = RcBlock::new(move |ev: NonNull<NSEvent>| -> *mut NSEvent {
        h(unsafe { ev.as_ref() });
        ev.as_ptr()
    });
    monitors.extend(unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(mask, &local) });
    monitors
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tap(d: &mut DoubleTap, t: f64) -> bool {
        let fired = d.flags_changed(t, true, false);
        assert!(!d.flags_changed(t + 0.05, false, false));
        fired
    }

    #[test]
    fn records_only_chords_that_can_be_hotkeys() {
        use NSEventModifierFlags as M;
        assert_eq!(chord(0x31, M::Option).as_deref(), Some("alt+space"));
        assert_eq!(chord(0x28, M::Command | M::Shift | M::Control).as_deref(), Some("ctrl+shift+cmd+k"));
        assert_eq!(chord(0x60, M::empty()).as_deref(), Some("f5"));
        assert_eq!(chord(0x03, M::empty()), None, "typing f");
        assert_eq!(chord(0x28, M::Shift), None, "typing K");
        assert_eq!(chord(0x35, M::Command), None, "Esc always means Esc");
    }

    #[test]
    fn every_recordable_key_parses_back() {
        for (_, key) in KEYS {
            assert!(HotKey::from_str(&format!("cmd+{key}")).is_ok(), "{key}");
        }
    }

    #[test]
    fn double_tap_fires() {
        let mut d = DoubleTap::default();
        assert!(!tap(&mut d, 0.0));
        assert!(tap(&mut d, 0.2));
    }

    #[test]
    fn slow_second_tap_does_not_fire() {
        let mut d = DoubleTap::default();
        assert!(!tap(&mut d, 0.0));
        assert!(!tap(&mut d, 0.5));
        // ...but it starts a new sequence.
        assert!(tap(&mut d, 0.7));
    }

    #[test]
    fn long_hold_does_not_count_as_tap() {
        let mut d = DoubleTap::default();
        assert!(!d.flags_changed(0.0, true, false));
        assert!(!d.flags_changed(0.6, false, false));
        assert!(!tap(&mut d, 0.7));
    }

    #[test]
    fn key_between_taps_cancels() {
        let mut d = DoubleTap::default();
        assert!(!tap(&mut d, 0.0));
        d.key_down();
        assert!(!tap(&mut d, 0.15));
    }

    #[test]
    fn cmd_held_with_key_cancels() {
        // ⌘C then quick ⌘ tap must not fire.
        let mut d = DoubleTap::default();
        assert!(!d.flags_changed(0.0, true, false));
        d.key_down();
        assert!(!d.flags_changed(0.05, false, false));
        assert!(!tap(&mut d, 0.1));
    }

    #[test]
    fn other_modifier_cancels() {
        let mut d = DoubleTap::default();
        assert!(!tap(&mut d, 0.0));
        assert!(!d.flags_changed(0.1, true, true));
        assert!(!d.flags_changed(0.15, false, false));
        assert!(!tap(&mut d, 0.2));
    }

    #[test]
    fn triple_tap_fires_once() {
        let mut d = DoubleTap::default();
        assert!(!tap(&mut d, 0.0));
        assert!(tap(&mut d, 0.1));
        assert!(!tap(&mut d, 0.2));
    }
}
