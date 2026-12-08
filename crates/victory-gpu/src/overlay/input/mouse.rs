//! The title window's mouse for the stand-in pad's mouse look
//! (`victory_hle::modules::gameinput`, which [`take`]s it every poll): the
//! raw mouse's counts, the wheel's notches and F2 presses, gathered by the
//! window procedure ([`message`], ahead of the overlay's own keys).
//!
//! The raw mouse (`WM_INPUT`) gives the sensor's counts without the system's
//! pointer speed and acceleration, and keeps counting when the cursor is
//! held still in the middle of the window; registered for the title's
//! window on its own thread the first time a message comes through, unless
//! `VICTORY_RAW_MOUSE=0` (mouse look then measures the cursor's moves, as
//! before). Only while the window is in front: nothing is read from other
//! programs.

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicU32, Ordering::Relaxed};

use windows_sys::Win32::Foundation::{HANDLE, HWND};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_F2;
use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, WM_INPUT,WM_KEYDOWN, WM_KEYUP, WM_MOUSEWHEEL, WM_SYSKEYDOWN, WM_SYSKEYUP};

/// Counts and notches since the last [`take`].
static DX: AtomicI32 = AtomicI32::new(0);
static DY: AtomicI32 = AtomicI32::new(0);
/// Wheel movement in the system's units (120 a notch; up positive).
static WHEEL: AtomicI32 = AtomicI32::new(0);
/// F2 presses.
static TOGGLES: AtomicU32 = AtomicU32::new(0);
/// The window the raw mouse is registered for (0: none yet).
static REGISTERED: AtomicIsize = AtomicIsize::new(0);
/// A raw mouse message has come: mouse look can count on them.
static RAW_SEEN: AtomicBool = AtomicBool::new(false);

/// What the mouse did since the last [`take`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Feed {
    /// Raw counts, right and down positive.
    pub dx: i32,
    pub dy: i32,
    /// Wheel movement, 120 a notch, up positive.
    pub wheel: i32,
    /// F2 presses: each takes or frees the cursor.
    pub toggles: u32,
    /// The raw mouse works: `dx` and `dy` are the mouse's moves.
    pub raw: bool,
}

/// What the mouse did since the last call; the counts start again.
pub fn take() -> Feed {
    Feed {
        dx: DX.swap(0, Relaxed),
        dy: DY.swap(0, Relaxed),
        wheel: WHEEL.swap(0, Relaxed),
        toggles: TOGGLES.swap(0, Relaxed),
        // (A window made again has no raw mouse until it is in front once
        // more and a message of it comes.)
        // SAFETY: a plain query.
        raw: RAW_SEEN.load(Relaxed) && REGISTERED.load(Relaxed) == unsafe { GetForegroundWindow() } as isize,
    }
}

/// Whether the raw mouse is used (`VICTORY_RAW_MOUSE`, on unless `0`).
pub fn raw_wanted() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_RAW_MOUSE").is_none_or(|v| v != "0"))
}

/// The window procedure's part (any thread's window of ours): F2 is taken
/// (`Some`); the wheel and the raw mouse are counted and go on to the
/// overlay and the title.
pub(super) fn message(hwnd: HWND, msg: u32, wparam: usize, lparam: isize) -> Option<isize> {
    register(hwnd);
    match msg {
        WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP if wparam as u16 == VK_F2 => {
            let repeat = lparam & (1 << 30) != 0;
            if matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN) && !repeat {
                toggle_capture();
            }
            Some(0)
        }
        WM_MOUSEWHEEL if !super::super::captured() => {
            WHEEL.fetch_add(i32::from((wparam >> 16) as u16 as i16), Relaxed);
            None
        }
        WM_INPUT if REGISTERED.load(Relaxed) == hwnd as isize => {
            if let Some((dx, dy)) = read(lparam) {
                RAW_SEEN.store(true, Relaxed);
                DX.fetch_add(dx, Relaxed);
                DY.fetch_add(dy, Relaxed);
            }
            None
        }
        _ => None,
    }
}

/// F2: mouse look takes or frees the cursor.
pub(super) fn toggle_capture() {
    TOGGLES.fetch_add(1, Relaxed);
}

/// `RAWINPUTDEVICE` (`winuser.h`).
#[repr(C)]
struct Device {
    usage_page: u16,
    usage: u16,
    flags: u32,
    target: HWND,
}

/// `RAWINPUTHEADER`'s size; the mouse's part follows it.
const HEADER: usize = 8 + 2 * size_of::<usize>();
const RID_INPUT: u32 = 0x1000_0003;
const RIM_TYPEMOUSE: u32 = 0;
const MOUSE_MOVE_ABSOLUTE: u16 = 1;

#[link(name = "user32")]
unsafe extern "system" {
    fn RegisterRawInputDevices(devices: *const Device, count: u32, size: u32) -> i32;
    fn GetRawInputData(input: HANDLE, command: u32, data: *mut u8, size: *mut u32, header: u32) -> u32;
}

/// Asks for the raw mouse in `hwnd` (once; again for a new window), on the
/// window's own thread: the messages then come to it while it is in front.
fn register(hwnd: HWND) {
    if hwnd.is_null() || !raw_wanted() || REGISTERED.load(Relaxed) == hwnd as isize {
        return;
    }
    // The window in front only: with two windows of ours their messages
    // would take it from each other.
    // SAFETY: a plain query.
    if unsafe { GetForegroundWindow() } != hwnd {
        return;
    }
    REGISTERED.store(hwnd as isize, Relaxed);
    // Generic desktop page, mouse; no flags: only in front, and the
    // window's usual mouse messages stay.
    let device = Device { usage_page: 1, usage: 2, flags: 0, target: hwnd };
    // SAFETY: one device of the documented layout, for a window of this
    // thread.
    let ok = unsafe { RegisterRawInputDevices(&device, 1, size_of::<Device>() as u32) } != 0;
    if ok {
        tracing::info!("mouse look: the raw mouse is registered for the title's window");
    } else {
        tracing::warn!(error = %std::io::Error::last_os_error(), "mouse look: no raw mouse; it measures the cursor's moves");
    }
}

/// A raw mouse message's relative move, if it is one.
fn read(lparam: isize) -> Option<(i32, i32)> {
    let mut data = [0u8; 64];
    let mut size = data.len() as u32;
    // SAFETY: the message's own handle and room for the record (48 bytes for
    // a mouse on 64-bit).
    let got = unsafe { GetRawInputData(lparam as HANDLE, RID_INPUT, data.as_mut_ptr(), &mut size, HEADER as u32) };
    if got == u32::MAX || got as usize > data.len() {
        return None;
    }
    relative(&data[..got as usize])
}

/// The relative move of a `RAWINPUT` record of a mouse: `lLastX` and
/// `lLastY` unless the move is absolute (a tablet, a remote desktop).
fn relative(record: &[u8]) -> Option<(i32, i32)> {
    let u32_at = |at: usize| Some(u32::from_le_bytes(record.get(at..at + 4)?.try_into().ok()?));
    if u32_at(0)? != RIM_TYPEMOUSE {
        return None;
    }
    let mouse = HEADER;
    let flags = u16::from_le_bytes(record.get(mouse..mouse + 2)?.try_into().ok()?);
    if flags & MOUSE_MOVE_ABSOLUTE != 0 {
        return None;
    }
    let (dx, dy) = (u32_at(mouse + 12)? as i32, u32_at(mouse + 16)? as i32);
    (dx != 0 || dy != 0).then_some((dx, dy))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(kind: u32, flags: u16, dx: i32, dy: i32) -> Vec<u8> {
        let mut r = vec![0u8; HEADER + 24];
        r[0..4].copy_from_slice(&kind.to_le_bytes());
        r[HEADER..HEADER + 2].copy_from_slice(&flags.to_le_bytes());
        r[HEADER + 12..HEADER + 16].copy_from_slice(&dx.to_le_bytes());
        r[HEADER + 16..HEADER + 20].copy_from_slice(&dy.to_le_bytes());
        r
    }

    #[test]
    fn raw_mouse_records_give_their_relative_moves() {
        assert_eq!(HEADER, 24);
        assert_eq!(size_of::<Device>(), 16);
        assert_eq!(relative(&record(0, 0, 5, -3)), Some((5, -3)));
        assert_eq!(relative(&record(0, 0, 0, 0)), None, "a button alone");
        assert_eq!(relative(&record(0, MOUSE_MOVE_ABSOLUTE, 30000, 2000)), None, "absolute");
        assert_eq!(relative(&record(1, 0, 5, 5)), None, "a keyboard");
        assert_eq!(relative(&record(0, 0, 5, 5)[..HEADER + 10]), None, "cut short");
    }

    #[test]
    fn the_feed_is_taken_once() {
        let _ = take();
        assert!(!take().raw, "no raw mouse in tests");
        DX.fetch_add(7, Relaxed);
        WHEEL.fetch_add(-240, Relaxed);
        toggle_capture();
        let f = take();
        assert_eq!((f.dx, f.dy, f.wheel, f.toggles), (7, 0, -240, 1));
        let f = take();
        assert_eq!((f.dx, f.wheel, f.toggles), (0, 0, 0));
    }
}
