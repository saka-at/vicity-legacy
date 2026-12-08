//! `gameinput.dll`: input devices from the host. Gamepads come from XInput
//! (host slots 0-3); the keyboard and the mouse drive one stand-in gamepad
//! by the user's controls ([`controls`]). The keyboard is a device of its own
//! too. A poll thread turns host state into readings (a new one per change)
//! and runs device callbacks on connect and disconnect.
#![allow(non_snake_case)]
// Title code calls these through the objects, passing pointers the real API
// would trust.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::VecDeque;
use std::ffi::c_void;
use std::ops::Deref;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Condvar, LazyLock, Mutex, MutexGuard, PoisonError};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use super::xasync::{E_INVALIDARG, E_NOTIMPL};
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleExport, HleModule};

mod hid;
#[cfg(any(test, windows))]
mod touchpad;
#[cfg(windows)]
pub use hid::map_motion;
/// Recording, replay, timed scripts and auto-advance (`VICTORY_INPUT_*`).
mod script;
/// Which keys and mouse buttons press what on the stand-in pad
/// (`controls.txt`); the launcher edits them.
pub mod controls;

use controls::{Controls, Target};

/// The documented errors.
pub const DEVICE_DISCONNECTED: HRESULT = 0x838A_0001_u32 as i32;
pub const DEVICE_NOT_FOUND: HRESULT = 0x838A_0002_u32 as i32;
pub const READING_NOT_FOUND: HRESULT = 0x838A_0003_u32 as i32;
pub const REFERENCE_TOO_OLD: HRESULT = 0x838A_0004_u32 as i32;
const E_NOINTERFACE: HRESULT = 0x8000_4002_u32 as i32;

/// Input kinds (bits) our devices have.
const KEYBOARD_KIND: u32 = 0x10;
const GAMEPAD_KIND: u32 = 0x4_0000;
/// Device status of a connected device: connected, input enabled.
const STATUS_CONNECTED: u32 = 0x3;
const ASYNC_ENUMERATION: u32 = 1;

/// Gamepad buttons; the title maps each bit to one of its pad buttons.
const MENU: u32 = 0x1;
const VIEW: u32 = 0x2;
const A: u32 = 0x4;
const B: u32 = 0x8;
const X: u32 = 0x10;
const Y: u32 = 0x20;
const UP: u32 = 0x40;
const DOWN: u32 = 0x80;
const LEFT: u32 = 0x100;
const RIGHT: u32 = 0x200;
const LEFT_SHOULDER: u32 = 0x400;
const RIGHT_SHOULDER: u32 = 0x800;
const LEFT_STICK: u32 = 0x1000;
const RIGHT_STICK: u32 = 0x2000;

/// Devices: host pad slots, the keyboard's stand-in pad, the keyboard.
const PADS: usize = 4;
const FALLBACK: usize = PADS;
const KEYBOARD: usize = PADS + 1;
const DEVICES: usize = PADS + 2;

/// Readings kept per device for next/previous lookups.
const HISTORY: usize = 256;
const POLL: Duration = Duration::from_millis(8);

/// Whether mouse look has the cursor (hidden and kept in the middle of the
/// title's window); read by `lifecycle` on `WM_SETCURSOR` to hide it.
#[cfg(windows)]
static CURSOR_LOCKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether mouse look has the cursor, which is then hidden in the client
/// area.
#[cfg(windows)]
pub(crate) fn cursor_locked() -> bool {
    CURSOR_LOCKED.load(Ordering::Relaxed)
}

/// Whether the overlay's menu has the keyboard and the mouse
/// (`victory_gpu::overlay`): the title then reads nothing held.
fn overlay_captured() -> bool {
    #[cfg(windows)]
    {
        victory_gpu::overlay::captured()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// The keyboard and mouse controls of this run (`controls.txt`), read once.
#[cfg(not(test))]
fn controls() -> &'static Controls {
    static CONTROLS: LazyLock<Controls> = LazyLock::new(controls::load);
    &CONTROLS
}

/// Tests see the defaults, whatever the user's file says.
#[cfg(test)]
fn controls() -> &'static Controls {
    static CONTROLS: LazyLock<Controls> = LazyLock::new(Controls::default);
    &CONTROLS
}

/// Mouse moves to the right stick. Each move is owed to the title as stick
/// time (`pending`, in stick seconds) and paid off at a rate that halves
/// what is owed every [`MouseLook::HALF_LIFE_SECS`], at most a full push at
/// a time: a flick faster than the stick can turn keeps the stick at its
/// end until it is paid, instead of being cut off there. The title turns the
/// camera by the stick over time, so the turn follows how far the mouse
/// went, not the frame rate nor how often this runs (the poll's 8 ms, or
/// later when it is late).
#[cfg(any(windows, test))]
#[derive(Default)]
struct MouseLook {
    pending: [f32; 2],
    /// The push given at the last step, held by the title since.
    out: [f32; 2],
}

#[cfg(any(windows, test))]
impl MouseLook {
    const BASE_SENS: f32 = 0.022;
    const HALF_LIFE_SECS: f32 = 0.045;
    /// Below this push with the mouse at rest, what is owed is let go.
    const DEADZONE: f32 = 0.015;

    fn reset(&mut self) {
        *self = MouseLook::default();
    }

    /// `dx`, `dy`: the mouse's move since the last step, `dt` ago. The
    /// stick's push, up positive (before [`lift`]).
    fn step(&mut self, dx: i32, dy: i32, dt: Duration, sens: f32, invert_y: bool) -> (f32, f32) {
        let dt = dt.as_secs_f32().clamp(0.001, 0.25);
        let rate = std::f32::consts::LN_2 / Self::HALF_LIFE_SECS;
        let scale = Self::BASE_SENS * sens;
        let y_sign = if invert_y { 1.0 } else { -1.0 };
        let moved = [dx as f32 * scale, dy as f32 * scale * y_sign];
        for axis in 0..2 {
            // What the title had since the last step is paid, never past
            // zero.
            let owed = self.pending[axis];
            let paid = self.out[axis] * dt;
            self.pending[axis] = if (owed - paid) * owed > 0.0 { owed - paid } else { 0.0 };
            self.pending[axis] += moved[axis] / rate;
            let mut push = (self.pending[axis] * rate).clamp(-1.0, 1.0);
            // At rest a small remainder goes, so that the stick settles; a
            // slow move of one count is never dropped.
            if moved[axis] == 0.0 && push.abs() < Self::DEADZONE {
                self.pending[axis] = 0.0;
                push = 0.0;
            }
            self.out[axis] = push;
        }
        (self.out[0], self.out[1])
    }
}

/// A push of the stick lifted past the title's dead zone: none stays none,
/// the least push becomes `deadzone`, a full one stays full; along the
/// push's own direction.
#[cfg(any(windows, test))]
fn lift(x: f32, y: f32, deadzone: f32) -> (f32, f32) {
    let len = x.hypot(y);
    if len <= 0.0 || deadzone <= 0.0 {
        return (x, y);
    }
    let gain = (deadzone + (1.0 - deadzone) * len.min(1.0)) / len;
    (x * gain, y * gain)
}

/// The mouse wheel's notches as short presses of the keys
/// [`controls::WHEEL_UP`] and [`controls::WHEEL_DOWN`]: each notch held
/// [`WheelPulses::ON`], then [`WheelPulses::GAP`] released, one after the
/// other (at most [`WheelPulses::MOST`] waiting), so that the title sees
/// every notch as a press of its own even at a low frame rate.
#[cfg(any(windows, test))]
#[derive(Default)]
struct WheelPulses {
    /// Notches waiting, in order: `true` up.
    queued: VecDeque<bool>,
    /// Wheel movement short of a notch (high resolution wheels).
    part: i32,
    /// The notch held now, and until when.
    held: Option<(bool, Instant)>,
    /// No press before this.
    gap_until: Option<Instant>,
}

#[cfg(any(windows, test))]
impl WheelPulses {
    const ON: Duration = Duration::from_millis(70);
    const GAP: Duration = Duration::from_millis(40);
    const MOST: usize = 16;
    /// A notch in the system's units.
    const NOTCH: i32 = 120;

    fn reset(&mut self) {
        self.queued.clear();
        self.part = 0;
        self.held = None;
        self.gap_until = None;
    }

    /// The wheel moved `delta` (120 a notch, up positive).
    fn add(&mut self, delta: i32) {
        if delta == 0 {
            return;
        }
        // Turned the other way: what was short of a notch goes.
        if self.part != 0 && (self.part > 0) != (delta > 0) {
            self.part = 0;
        }
        self.part += delta;
        while self.part.abs() >= Self::NOTCH {
            let up = self.part > 0;
            self.part -= if up { Self::NOTCH } else { -Self::NOTCH };
            if self.queued.len() < Self::MOST {
                self.queued.push_back(up);
            }
        }
    }

    /// Whether the wheel's up and down keys are held at `now`.
    fn step(&mut self, now: Instant) -> [bool; 2] {
        if let Some((up, until)) = self.held {
            if now < until {
                return [up, !up];
            }
            self.held = None;
            self.gap_until = Some(until + Self::GAP);
        }
        if self.gap_until.is_some_and(|t| now < t) {
            return [false; 2];
        }
        match self.queued.pop_front() {
            Some(up) => {
                self.held = Some((up, now + Self::ON));
                [up, !up]
            }
            None => [false; 2],
        }
    }
}

/// Keys held when the title's window comes back in front (or the
/// overlay's menu lets the input go) count only once they are let go and
/// pressed again: the Tab of an Alt+Tab back, or the Esc that closed the
/// menu, presses nothing in the title, and no key stays held across.
#[cfg(any(windows, test))]
#[derive(Default)]
struct KeyGate {
    open: bool,
    /// Held when it opened, and not let go since.
    stale: Vec<u8>,
}

#[cfg(any(windows, test))]
impl KeyGate {
    /// The keys `held` that count; `open`: the title's window is in front
    /// and has the input.
    fn pass(&mut self, open: bool, mut held: Vec<u8>) -> Vec<u8> {
        if !open {
            self.open = false;
            self.stale.clear();
            return Vec::new();
        }
        if !self.open {
            self.open = true;
            self.stale.clone_from(&held);
        }
        self.stale.retain(|vk| held.contains(vk));
        held.retain(|vk| !self.stale.contains(vk));
        held
    }
}

/// Mouse buttons (`Mouse1` to `Mouse5`).
const MOUSE_BUTTONS: usize = controls::MOUSE_BUTTONS.len();

/// Edge-captured mouse buttons ([`controls::MOUSE_BUTTONS`]): a button
/// counts from a press made while `eligible`, so holding one on window
/// chrome or in another app and dragging into the client area never presses
/// anything, nor does the click that gives mouse look the cursor.
#[cfg(any(windows, test))]
#[derive(Default)]
struct MouseButtons {
    seeded: bool,
    prev: [bool; MOUSE_BUTTONS],
    captured: [bool; MOUSE_BUTTONS],
}

#[cfg(any(windows, test))]
impl MouseButtons {
    fn reset(&mut self) {
        self.seeded = false;
        self.prev = [false; MOUSE_BUTTONS];
        self.captured = [false; MOUSE_BUTTONS];
    }

    fn update(&mut self, down: [bool; MOUSE_BUTTONS], eligible: bool) -> [bool; MOUSE_BUTTONS] {
        if !self.seeded {
            self.seeded = true;
            self.prev = down;
            self.captured = [false; MOUSE_BUTTONS];
            return self.captured;
        }
        for ((&is_down, prev), captured) in down.iter().zip(&mut self.prev).zip(&mut self.captured) {
            if !is_down {
                *captured = false;
            } else if !*prev && eligible {
                *captured = true;
            }
            *prev = is_down;
        }
        self.captured
    }
}

/// What mouse look sees at one poll ([`MouseGrab::step`]).
#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, Default)]
struct GrabInput {
    /// The stand-in pad is in use and the overlay's menu does not have the
    /// input.
    active: bool,
    /// Why the title's window cannot have the mouse now (another window in
    /// front, ...); `None` when it can.
    lost: Option<&'static str>,
    /// The cursor is in the window's client area.
    in_client: bool,
    /// Esc or a key bound to Menu is held.
    menu: bool,
    /// `mouse_look` of controls.txt.
    mouse_look: bool,
    /// F2 was pressed (an odd number of times) since the last poll.
    toggle: bool,
    /// [`controls::MOUSE_BUTTONS`] held, wherever.
    down: [bool; MOUSE_BUTTONS],
}

/// What changed at a poll of [`MouseGrab`].
#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq)]
enum Grab {
    Kept,
    /// Mouse look took the cursor (hide it, put it in the middle).
    Taken,
    /// It let the cursor go, and why.
    Released(&'static str),
}

/// Mouse look's hold on the cursor, without the host: a left, right or
/// middle click in the title's client area takes it (that click presses
/// nothing), and so does F2; F2 again, Esc or a key bound to Menu, the
/// overlay's menu, another window in front or the stand-in pad going out of
/// use let it go. With `mouse_look=0` a click does not take it (F2 still
/// does) and, while it is not taken, the buttons count from presses in the
/// client area.
#[cfg(any(windows, test))]
#[derive(Default)]
struct MouseGrab {
    locked: bool,
    /// Buttons held at the last poll, whichever window had them: a click
    /// is a press since then.
    before: [bool; MOUSE_BUTTONS],
    buttons: MouseButtons,
}

#[cfg(any(windows, test))]
impl MouseGrab {
    /// One poll: what changed and the mouse buttons that count as held.
    fn step(&mut self, i: &GrabInput) -> (Grab, [bool; MOUSE_BUTTONS]) {
        let clicked = i.down.iter().zip(self.before).take(3).any(|(&now, before)| now && !before);
        self.before = i.down;
        let lost = if i.active { i.lost } else { Some("stand-in inactive") };
        if let Some(why) = lost {
            self.buttons.reset();
            return (self.release(why), [false; MOUSE_BUTTONS]);
        }
        let mut grab = Grab::Kept;
        if self.locked && (i.menu || i.toggle) {
            // Esc always frees the cursor, so nobody is ever trapped.
            grab = self.release(if i.toggle { "F2" } else { "menu key" });
            self.buttons.reset();
        } else if !self.locked && !i.menu && (i.toggle || (i.mouse_look && clicked && i.in_client)) {
            self.locked = true;
            grab = Grab::Taken;
        }
        let eligible = if self.locked { grab != Grab::Taken } else { !i.mouse_look && i.in_client };
        (grab, self.buttons.update(i.down, eligible))
    }

    /// Lets the cursor go (the host could not keep it, ...).
    fn release(&mut self, why: &'static str) -> Grab {
        if std::mem::take(&mut self.locked) { Grab::Released(why) } else { Grab::Kept }
    }
}

/// What the mouse gives the stand-in pad: mouse look's right stick, the
/// buttons that count as held ([`MouseButtons`]) and the wheel's up and
/// down keys ([`WheelPulses`]).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct MouseState {
    right_x: f32,
    right_y: f32,
    buttons: [bool; MOUSE_BUTTONS],
    wheel: [bool; 2],
}

/// A gamepad reading: triggers 0 to 1, sticks -1 to 1 (up positive).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct PadState {
    buttons: u32,
    left_trigger: f32,
    right_trigger: f32,
    left_x: f32,
    left_y: f32,
    right_x: f32,
    right_y: f32,
}

/// One key held down: scan code (0xE0xx when extended), character, key.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct KeyState {
    scan_code: u32,
    code_point: u32,
    virtual_key: u8,
    dead_key: bool,
}

const _: () = assert!(size_of::<KeyState>() == 12 && size_of::<PadState>() == 28);

/// Host input, or a fake in tests.
trait Source: Send {
    /// The pad in host slot `slot`, `None` when the slot is empty.
    fn pad(&mut self, slot: usize, observe: bool) -> Option<PadState>;
    /// A valid diagnostic key sequence is still scheduled in this sample.
    fn scripted_keys_pending(&self) -> bool {
        false
    }

    /// Keys held down; none while the title's window lacks focus.
    fn poll_keys(&mut self, one_pad: bool, stand_in: bool, captured: bool) -> Vec<KeyState>;
    /// Motor speeds: low frequency (left), high frequency (right).
    fn rumble(&mut self, slot: usize, low: u16, high: u16);
    /// The mouse's part of the stand-in pad. When `active` is false (the
    /// overlay's menu has the input, or a host pad owns it) mouse look lets
    /// the cursor go, without moving it.
    fn mouse(&mut self, _active: bool) -> MouseState {
        MouseState::default()
    }
}

fn fallback(keys: &[KeyState], mouse: &MouseState) -> PadState {
    fallback_for(keys, mouse, controls())
}

/// The stand-in pad from the keys held and the mouse, by `controls`.
fn fallback_for(keys: &[KeyState], mouse: &MouseState, controls: &Controls) -> PadState {
    let held = |vk: u8| match vk {
        // Devices report left and right modifiers only.
        0x10..=0x12 => {
            let left = 0xA0 + (vk - 0x10) * 2;
            keys.iter().any(|k| k.virtual_key == left || k.virtual_key == left + 1)
        }
        controls::WHEEL_UP => mouse.wheel[0],
        controls::WHEEL_DOWN => mouse.wheel[1],
        _ => match controls::MOUSE_BUTTONS.iter().position(|&m| m == vk) {
            Some(button) => mouse.buttons[button],
            None => keys.iter().any(|k| k.virtual_key == vk),
        },
    };
    let mut pad = PadState::default();
    for (binding, bound) in controls::BINDINGS.iter().zip(&controls.keys) {
        if !bound.iter().any(|&vk| held(vk)) {
            continue;
        }
        match binding.target {
            Target::Button(bit) => pad.buttons |= bit,
            Target::LeftTrigger => pad.left_trigger = 1.0,
            Target::RightTrigger => pad.right_trigger = 1.0,
            Target::LeftStick(x, y) => {
                pad.left_x += f32::from(x);
                pad.left_y += f32::from(y);
            }
            Target::RightStick(x, y) => {
                pad.right_x += f32::from(x);
                pad.right_y += f32::from(y);
            }
        }
    }
    for axis in [&mut pad.left_x, &mut pad.left_y, &mut pad.right_x, &mut pad.right_y] {
        *axis = axis.clamp(-1.0, 1.0);
    }
    let look = PadState { right_x: mouse.right_x, right_y: mouse.right_y, ..Default::default() };
    merged(pad, look)
}

/// Two pads as one: buttons of both, and of each axis and trigger the one
/// pushed further.
fn merged(a: PadState, b: PadState) -> PadState {
    let further = |x: f32, y: f32| if y.abs() > x.abs() { y } else { x };
    PadState {
        buttons: a.buttons | b.buttons,
        left_trigger: further(a.left_trigger, b.left_trigger),
        right_trigger: further(a.right_trigger, b.right_trigger),
        left_x: further(a.left_x, b.left_x),
        left_y: further(a.left_y, b.left_y),
        right_x: further(a.right_x, b.right_x),
        right_y: further(a.right_y, b.right_y),
    }
}

/// Whether the title sees one pad that is always there, fed by the keyboard
/// and by every host pad (on by default; `VICTORY_ONE_PAD=0` shows each host
/// pad as a device of its own, and the stand-in only while there is none).
/// The title keeps to the pad it started with: with the stand-in taken away
/// when a pad was switched on, it showed its controller-disconnected screen
/// until the pad was off again. It also keeps a pad the host lists twice (its
/// own slot and a remapper's) from being two players.
fn one_pad() -> bool {
    std::env::var_os("VICTORY_ONE_PAD").is_none_or(|v| v != "0")
}

#[repr(C)]
struct Table<const N: usize>([*const (); N]);
// SAFETY: function addresses only.
unsafe impl<const N: usize> Sync for Table<N> {}

/// The input object; one per hub.
#[repr(C)]
pub struct Object {
    vtable: &'static Table<22>,
    hub: *const Hub,
}

#[repr(C)]
pub struct Device {
    vtable: &'static Table<22>,
    hub: *const Hub,
    index: usize,
    info: DeviceInfo,
}

/// What a device says about itself. The title reads `id` (+0x20); the rest
/// follows the public layout and is zero where we have nothing to say.
#[repr(C)]
#[derive(Default)]
#[allow(dead_code)] // read by title code
struct DeviceInfo {
    size: u32,
    vendor: u16,
    product: u16,
    revision: u16,
    interface: u8,
    collection: u8,
    usage: [u16; 2],
    versions: [u16; 8],
    id: [u8; 32],
    root_id: [u8; 32],
    family: i32,
    capabilities: u32,
    supported_input: u32,
    rumble_motors: u32,
    /// Counts and optional detail pointers.
    rest: [u64; 26],
}

const _: () = assert!(std::mem::offset_of!(DeviceInfo, id) == 0x20);

fn kind(index: usize) -> u32 {
    if index == KEYBOARD {
        KEYBOARD_KIND
    } else {
        GAMEPAD_KIND
    }
}

impl Device {
    fn new(index: usize) -> Device {
        let mut id = [0; 32];
        id[..7].copy_from_slice(b"victory");
        id[31] = index as u8 + 1;
        let info = DeviceInfo {
            size: size_of::<DeviceInfo>() as u32,
            id,
            root_id: id,
            supported_input: kind(index),
            // Low and high frequency.
            rumble_motors: if index <= FALLBACK { 0x3 } else { 0 },
            ..Default::default()
        };
        Device {
            vtable: &DEVICE,
            hub: std::ptr::null(),
            index,
            info,
        }
    }

    fn hub(&self) -> &'static Hub {
        // SAFETY: set by `Hub::new`; hubs are never freed.
        unsafe { &*self.hub }
    }
}

#[derive(PartialEq)]
enum Value {
    Pad(PadState),
    Keys(Vec<KeyState>),
}

#[repr(C)]
pub struct Reading {
    vtable: &'static Table<25>,
    refs: AtomicU32,
    device: *const Device,
    sequence: u64,
    timestamp: u64,
    value: Value,
}

impl Reading {
    fn kind(&self) -> u32 {
        match self.value {
            Value::Pad(_) => GAMEPAD_KIND,
            Value::Keys(_) => KEYBOARD_KIND,
        }
    }
}

/// A counted reference to a reading.
struct Ref(NonNull<Reading>);

impl Ref {
    fn new(reading: Reading) -> Ref {
        Ref(NonNull::from(Box::leak(Box::new(reading))))
    }

    /// Another reference, for the title.
    fn share(&self) -> *const Reading {
        reading_add_ref(self.0.as_ptr());
        self.0.as_ptr()
    }
}

impl Deref for Ref {
    type Target = Reading;
    fn deref(&self) -> &Reading {
        // SAFETY: we hold a reference, so it is alive.
        unsafe { self.0.as_ref() }
    }
}

impl Drop for Ref {
    fn drop(&mut self) {
        reading_release(self.0.as_ptr());
    }
}

type DeviceCallback = extern "system" fn(u64, *mut c_void, *const Device, u64, u32, u32);

#[derive(Clone, Copy)]
struct Registration {
    token: u64,
    /// One device's address, or 0 for any.
    device: usize,
    kind: u32,
    status: u32,
    context: usize,
    callback: DeviceCallback,
}

impl Registration {
    fn matches(&self, devices: &[Device; DEVICES], index: usize) -> bool {
        kind(index) & self.kind != 0
            && (self.device == 0 || self.device == &devices[index] as *const Device as usize)
    }

    fn event(&self, device: usize, timestamp: u64, current: u32, previous: u32) -> Event {
        Event {
            registration: *self,
            device,
            timestamp,
            current,
            previous,
        }
    }
}

struct Event {
    registration: Registration,
    device: usize,
    timestamp: u64,
    current: u32,
    previous: u32,
}

#[derive(Default)]
struct Slot {
    connected: bool,
    sequence: u64,
    history: VecDeque<Ref>,
}

struct State {
    slots: [Slot; DEVICES],
    callbacks: Vec<Registration>,
    /// Asynchronous enumerations, delivered by the next poll.
    pending: Vec<Event>,
    /// Device callbacks running now: token and thread.
    running: Vec<(u64, ThreadId)>,
    /// Scripted input (`script`), when a `VICTORY_INPUT_*` switch asks.
    script: Option<script::Driver>,
}

pub struct Hub {
    object: Object,
    devices: [Device; DEVICES],
    /// Apart from the state: XInput can be slow, and the title reads
    /// readings every frame.
    source: Mutex<Box<dyn Source>>,
    /// The title sees one pad ([`one_pad`]).
    one_pad: bool,
    state: Mutex<State>,
    /// A device callback returned.
    returned: Condvar,
}

fn lock<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// SAFETY: the back pointers are set before the hub is shared and never
// change; what changes sits behind the mutex or is atomic.
unsafe impl Send for Hub {}
// SAFETY: as above.
unsafe impl Sync for Hub {}

static START: LazyLock<Instant> = LazyLock::new(Instant::now);

/// Microseconds, the clock of every timestamp we hand out.
fn now() -> u64 {
    START.elapsed().as_micros() as u64
}

impl Hub {
    fn new(source: Box<dyn Source>, one_pad: bool, script: Option<script::Driver>) -> &'static Hub {
        let hub = Box::into_raw(Box::new(Hub {
            object: Object {
                vtable: &INPUT,
                hub: std::ptr::null(),
            },
            devices: std::array::from_fn(Device::new),
            source: Mutex::new(source),
            one_pad,
            state: Mutex::new(State {
                slots: Default::default(),
                callbacks: Vec::new(),
                pending: Vec::new(),
                running: Vec::new(),
                script,
            }),
            returned: Condvar::new(),
        }));
        // SAFETY: just allocated and never freed; nothing else sees it yet.
        unsafe {
            (*hub).object.hub = hub;
            for device in &mut (*hub).devices {
                device.hub = hub;
            }
            &*hub
        }
    }

    /// A hub over the host's input, polled from now on.
    fn start(source: Box<dyn Source>) -> &'static Hub {
        let hub = Hub::new(source, one_pad(), script::from_env(signals));
        hub.poll();
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(POLL);
                hub.poll();
            }
        });
        hub
    }

    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    /// Reads the host once; device callbacks run on the calling thread.
    /// While the overlay's menu has the input every pad reads as at rest
    /// (still connected), no key as held, and the mouse stand-in lets the
    /// cursor go.
    fn poll(&self) {
        let captured = overlay_captured();
        let (pads, keys, mouse, _scripted_keys) = {
            let mut source = lock(&self.source);
            let pads: [_; PADS] =
                std::array::from_fn(|slot| source.pad(slot, true).map(|pad| if captured { PadState::default() } else { pad }));
            let stand_in_active = self.one_pad || pads.iter().all(Option::is_none);
            let keys = source.poll_keys(self.one_pad, stand_in_active, captured);
            let mouse = source.mouse(stand_in_active && !captured);
            (pads, keys, mouse, source.scripted_keys_pending())
        };
        let mut state = self.state();
        let events = state.poll(&self.devices, self.one_pad, pads, keys, mouse, captured);
        #[cfg(windows)]
        if victory_loader::map_touch::installed() {
            let driving = state.script.as_ref().is_some_and(|s| s.driving);
            hid::capture_map_touch(captured || !host::focused() || driving || _scripted_keys);
        }
        drop(state);
        self.deliver(events);
    }

    /// Runs callbacks, never under our lock: they call back into us. One
    /// unregistered since the event was taken does not run, and
    /// `UnregisterCallback` waits for one that runs.
    fn deliver(&self, events: Vec<Event>) {
        let me = std::thread::current().id();
        for e in events {
            let r = e.registration;
            {
                let mut state = self.state();
                if !state.callbacks.iter().any(|c| c.token == r.token) {
                    continue;
                }
                state.running.push((r.token, me));
            }
            (r.callback)(
                r.token,
                r.context as *mut c_void,
                &self.devices[e.device],
                e.timestamp,
                e.current,
                e.previous,
            );
            let mut state = self.state();
            if let Some(i) = state.running.iter().position(|&x| x == (r.token, me)) {
                state.running.swap_remove(i);
            }
            self.returned.notify_all();
        }
    }

    fn index(&self, device: *const Device) -> Option<usize> {
        self.devices.iter().position(|d| std::ptr::eq(d, device))
    }
}

impl State {
    fn poll(
        &mut self,
        devices: &[Device; DEVICES],
        one_pad: bool,
        mut pads: [Option<PadState>; PADS],
        keys: Vec<KeyState>,
        mouse: MouseState,
        captured: bool,
    ) -> Vec<Event> {
        let now = now();
        let mut events = std::mem::take(&mut self.pending);
        let mut stand_in = fallback(&keys, &mouse);
        if one_pad {
            let mut pad = pads.into_iter().flatten().fold(stand_in, merged);
            if let Some(script) = &mut self.script {
                pad = script.step(pad, &keys, captured);
            }
            self.update(devices, FALLBACK, Some(Value::Pad(pad)), now, &mut events);
            self.update(devices, KEYBOARD, Some(Value::Keys(keys)), now, &mut events);
            return events;
        }
        // Pads of their own: scripted input goes to the first host pad, or
        // to the stand-in while there is none.
        if let Some(script) = &mut self.script {
            match pads.iter_mut().flatten().next() {
                Some(pad) => *pad = script.step(*pad, &keys, captured),
                None => stand_in = script.step(stand_in, &keys, captured),
            }
        }
        let any_pad = pads.iter().any(Option::is_some);
        for (slot, pad) in pads.into_iter().enumerate() {
            self.update(devices, slot, pad.map(Value::Pad), now, &mut events);
        }
        let fallback = (!any_pad).then_some(Value::Pad(stand_in));
        self.update(devices, FALLBACK, fallback, now, &mut events);
        self.update(devices, KEYBOARD, Some(Value::Keys(keys)), now, &mut events);
        events
    }

    /// Records a device's state: a reading when it changed, callbacks when
    /// the device came or went.
    fn update(
        &mut self,
        devices: &[Device; DEVICES],
        index: usize,
        value: Option<Value>,
        now: u64,
        events: &mut Vec<Event>,
    ) {
        let slot = &mut self.slots[index];
        let was = slot.connected;
        slot.connected = value.is_some();
        if let Some(value) = value
            && (!was || slot.history.back().is_none_or(|r| r.value != value))
        {
            slot.sequence += 1;
            if slot.history.len() == HISTORY {
                slot.history.pop_front();
            }
            slot.history.push_back(Ref::new(Reading {
                vtable: &READING,
                refs: AtomicU32::new(1),
                device: &devices[index],
                sequence: slot.sequence,
                timestamp: now,
                value,
            }));
        }
        if was != slot.connected {
            tracing::info!(device = index, connected = !was, "input device");
            let (current, previous) = if was {
                (0, STATUS_CONNECTED)
            } else {
                (STATUS_CONNECTED, 0)
            };
            events.extend(
                self.callbacks
                    .iter()
                    .filter(|r| r.matches(devices, index) && r.status & STATUS_CONNECTED != 0)
                    .map(|r| r.event(index, now, current, previous)),
            );
        }
    }
}

#[cfg(windows)]
fn prompt_rows(controls: &Controls) -> Vec<victory_gpu::overlay::prompts::Prompt> {
    [("a", "Cross"), ("y", "Triangle"), ("lt", "L2"), ("rt", "R2")]
        .into_iter()
        .map(|(name, playstation)| {
            let i = Controls::index(name).expect("known on-foot action");
            let binding = &controls::BINDINGS[i];
            let keys = controls.names(i).first().copied().unwrap_or("Unbound");
            victory_gpu::overlay::prompts::Prompt { action: binding.action, keys, xbox: binding.pad, playstation }
        })
        .collect()
}

#[cfg(all(test, windows))]
#[test]
fn prompt_rows_follow_primary_and_unbound_controls() {
    let (controls, warnings) = Controls::parse("a=Mouse5,Space\ny=");
    assert!(warnings.is_empty());
    let rows = prompt_rows(&controls);
    assert_eq!((rows[0].action, rows[0].keys), ("Jump / Climb", "Mouse5"));
    assert_eq!((rows[1].action, rows[1].keys), ("Interact / Enter vehicle", "Unbound"));
}

#[cfg(windows)]
fn host() -> Box<dyn Source> {
    use victory_gpu::overlay::prompts;
    if prompts::enabled() {
        prompts::ACTIONS.get_or_init(|| prompt_rows(controls()));
    }
    Box::new(host::Host::default())
}

#[cfg(not(windows))]
fn host() -> Box<dyn Source> {
    struct Nothing;
    impl Source for Nothing {
        fn pad(&mut self, _: usize, _: bool) -> Option<PadState> {
            None
        }
        fn poll_keys(&mut self, _: bool, _: bool, _: bool) -> Vec<KeyState> {
            Vec::new()
        }
        fn rumble(&mut self, _: usize, _: u16, _: u16) {}
    }
    Box::new(Nothing)
}

static HUB: LazyLock<&'static Hub> = LazyLock::new(|| Hub::start(host()));

/// What the scripted input's clocks run on: our clock, the title's presents,
/// the draws the host ran and the work it dropped (no host pipeline), so far.
fn signals() -> script::Signals {
    #[cfg(windows)]
    let (presents, drawn, dropped) = victory_gpu::frame_progress();
    // Elsewhere nothing presents: the menu clock starts at once.
    #[cfg(not(windows))]
    let (presents, drawn, dropped) = (1, 0, 0);
    script::Signals { ms: now() / 1000, presents, drawn, dropped }
}

/// Starts the scripted input's play clock (`VICTORY_INPUT_SCRIPT`,
/// `VICTORY_INPUT_PLAY`) now, if it has not started: for a hook that knows
/// when gameplay starts better than the draw count does. Does nothing
/// without those switches.
pub fn mark_gameplay_started() {
    script::mark_play();
}

/// Whether the scripted input's play clock has started (the title has drawn
/// its world for a while; false without scripted input): for code of ours
/// that must not act before the world is in (`victory_loader::bench_route`).
pub fn play_clock_started() -> bool {
    script::play_started()
}

type This = *const Object;
type Out = *mut *const c_void;

/// The DLL's only export (ordinal 1): the input object, static and shared.
pub extern "system" fn GameInputCreate(out: *mut This) -> HRESULT {
    tracing::info!("GameInputCreate");
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null; the title passes room for a pointer.
    unsafe { out.write(&HUB.object) };
    S_OK
}

fn hub(this: This) -> &'static Hub {
    // SAFETY: `this` is a hub's object; hubs are never freed.
    unsafe { &*(*this).hub }
}

/// Clears a COM out pointer and returns `hr`.
fn fail(out: Out, hr: HRESULT) -> HRESULT {
    if !out.is_null() {
        // SAFETY: checked non-null; the title passes room for a pointer.
        unsafe { out.write(std::ptr::null()) };
    }
    hr
}

/// Gives the title a reference to `reading`, or fails as with none.
fn hand(out: Out, reading: Option<&Ref>) -> HRESULT {
    match reading {
        _ if out.is_null() => E_INVALIDARG,
        Some(reading) => {
            // SAFETY: checked non-null; the title passes room for a pointer.
            unsafe { out.write(reading.share().cast()) };
            S_OK
        }
        None => fail(out, READING_NOT_FOUND),
    }
}

extern "system" fn no_interface(_: *const c_void, _iid: *const c_void, out: Out) -> HRESULT {
    tracing::warn!("input QueryInterface not implemented");
    fail(out, E_NOINTERFACE)
}
/// The input object and devices live as long as the process.
extern "system" fn add_ref(_: *const c_void) -> u32 {
    1
}

extern "system" fn timestamp(_: This) -> u64 {
    now()
}

extern "system" fn current_reading(
    this: This,
    kind: u32,
    device: *const Device,
    out: Out,
) -> HRESULT {
    // A change of the title's settings the overlay's menu asked for may be
    // taken here, on the title's thread (one load while none waits).
    #[cfg(windows)]
    victory_gpu::overlay::feed::title_thread_point();
    // The tick meter counts the readings and their thread
    // (`VICTORY_TICK_METER`; off: one load).
    #[cfg(windows)]
    victory_gpu::antilag::input_read();
    let hub = hub(this);
    let state = hub.state();
    let newest = |i: usize| {
        state.slots[i]
            .history
            .back()
            .filter(|r| r.kind() & kind != 0)
    };
    let found = if device.is_null() {
        (0..DEVICES)
            .filter(|&i| state.slots[i].connected)
            .filter_map(newest)
            .max_by_key(|r| r.timestamp)
    } else {
        match hub.index(device) {
            None => return fail(out, E_INVALIDARG),
            Some(i) if !state.slots[i].connected => return fail(out, DEVICE_DISCONNECTED),
            Some(i) => newest(i),
        }
    };
    tracing::trace!(
        kind = format_args!("{kind:#x}"),
        device = ?hub.index(device),
        sequence = found.map(|r| r.sequence),
        "current reading"
    );
    hand(out, found)
}

/// The reading after (`forward`) or before `reference` on its device.
fn relative(
    this: This,
    reference: *const Reading,
    kind: u32,
    device: *const Device,
    out: Out,
    forward: bool,
) -> HRESULT {
    if reference.is_null() {
        return fail(out, E_INVALIDARG);
    }
    let hub = hub(this);
    // SAFETY: a reading we handed out and the title still holds.
    let reference = unsafe { &*reference };
    // shortcut: with no device given only the reference's device is walked,
    // not every device's readings in time order; the title walks
    // only keyboard readings (one device) and the current pad's previous one.
    let Some(index) = hub.index(reference.device) else {
        return fail(out, E_INVALIDARG);
    };
    if !device.is_null() && !std::ptr::eq(device, reference.device) {
        return fail(out, E_INVALIDARG);
    }
    let state = hub.state();
    let history = &state.slots[index].history;
    if history
        .front()
        .is_none_or(|oldest| reference.sequence < oldest.sequence)
    {
        return fail(out, REFERENCE_TOO_OLD);
    }
    let wanted = |r: &&Ref| r.kind() & kind != 0;
    let found = if forward {
        history
            .iter()
            .filter(|r| r.sequence > reference.sequence)
            .find(wanted)
    } else {
        history
            .iter()
            .rev()
            .filter(|r| r.sequence < reference.sequence)
            .find(wanted)
    };
    hand(out, found)
}
extern "system" fn next_reading(
    this: This,
    reference: *const Reading,
    kind: u32,
    device: *const Device,
    out: Out,
) -> HRESULT {
    relative(this, reference, kind, device, out, true)
}
extern "system" fn previous_reading(
    this: This,
    reference: *const Reading,
    kind: u32,
    device: *const Device,
    out: Out,
) -> HRESULT {
    relative(this, reference, kind, device, out, false)
}
/// The device's reading at `time`, among those still kept.
extern "system" fn temporal_reading(
    this: This,
    time: u64,
    device: *const Device,
    out: Out,
) -> HRESULT {
    let hub = hub(this);
    let Some(index) = hub.index(device) else {
        return fail(out, E_INVALIDARG);
    };
    let state = hub.state();
    let history = &state.slots[index].history;
    hand(out, history.iter().rev().find(|r| r.timestamp <= time))
}

static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

fn token(out: *mut u64) -> HRESULT {
    if !out.is_null() {
        // SAFETY: checked non-null.
        unsafe { out.write(NEXT_TOKEN.fetch_add(1, Ordering::Relaxed)) };
    }
    S_OK
}

// shortcut: reading callbacks never run; the title registers none
// (it polls).
extern "system" fn register_reading(
    _: This,
    _device: *const c_void,
    _kind: u32,
    _threshold: f32,
    _context: *mut c_void,
    _callback: *const c_void,
    out: *mut u64,
) -> HRESULT {
    tracing::warn!("input reading callbacks are never called");
    token(out)
}

/// Device callbacks run on our poll thread when a device comes or goes.
/// Enumeration reports the devices already there: blocking on the caller's
/// thread before we return (the title registers holding a lock its callback
/// takes again), asynchronous on the next poll.
extern "system" fn register_device(
    this: This,
    device: *const Device,
    kind: u32,
    status: u32,
    enumeration: u32,
    context: *mut c_void,
    callback: Option<DeviceCallback>,
    out: *mut u64,
) -> HRESULT {
    let Some(callback) = callback else {
        return E_INVALIDARG;
    };
    let hub = hub(this);
    let registration = Registration {
        token: NEXT_TOKEN.fetch_add(1, Ordering::Relaxed),
        device: device as usize,
        kind,
        status,
        context: context as usize,
        callback,
    };
    let mut found = Vec::new();
    {
        let mut state = hub.state();
        if enumeration != 0 && status & STATUS_CONNECTED != 0 {
            let now = now();
            found = (0..DEVICES)
                .filter(|&i| state.slots[i].connected && registration.matches(&hub.devices, i))
                .map(|i| registration.event(i, now, STATUS_CONNECTED, 0))
                .collect();
        }
        tracing::info!(
            kind = format_args!("{kind:#x}"),
            enumeration,
            devices = found.len(),
            "input device callback"
        );
        state.callbacks.push(registration);
        if enumeration == ASYNC_ENUMERATION {
            state.pending.append(&mut found);
        }
    }
    if !out.is_null() {
        // SAFETY: checked non-null.
        unsafe { out.write(registration.token) };
    }
    hub.deliver(found);
    S_OK
}
/// Guide button and keyboard layout callbacks: neither ever changes here.
extern "system" fn register_other(
    _: This,
    _device: *const c_void,
    _context: *mut c_void,
    _callback: *const c_void,
    out: *mut u64,
) -> HRESULT {
    token(out)
}

fn forget(this: This, token: u64) {
    let mut state = hub(this).state();
    state.callbacks.retain(|r| r.token != token);
    state.pending.retain(|e| e.registration.token != token);
}
extern "system" fn stop_callback(this: This, token: u64) {
    forget(this, token);
}
/// Stops the callback, then waits up to `timeout` µs for a call of it that
/// is running; false on time-out, or from inside that callback (it cannot
/// wait for itself), as documented. Either way it is never called again.
extern "system" fn unregister_callback(this: This, token: u64, timeout: u64) -> bool {
    forget(this, token);
    let hub = hub(this);
    let me = std::thread::current().id();
    let deadline = Instant::now().checked_add(Duration::from_micros(timeout));
    let mut state = hub.state();
    loop {
        let running = state.running.iter().filter(|r| r.0 == token);
        if running.clone().any(|r| r.1 == me) {
            return false;
        }
        if running.count() == 0 {
            return true;
        }
        state = match deadline {
            None => hub.returned.wait(state).unwrap_or_else(PoisonError::into_inner),
            Some(deadline) => {
                let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                    return false;
                };
                let waited = hub.returned.wait_timeout(state, left);
                waited.unwrap_or_else(PoisonError::into_inner).0
            }
        };
    }
}

/// Dispatcher and aggregate device: no title of ours asks for them.
extern "system" fn create_dispatcher(_: This, out: Out) -> HRESULT {
    tracing::warn!("input dispatcher not implemented");
    fail(out, E_NOTIMPL)
}
extern "system" fn create_aggregate(_: This, _kind: u32, out: Out) -> HRESULT {
    tracing::warn!("aggregate input device not implemented");
    fail(out, E_NOTIMPL)
}
extern "system" fn find_by_id(this: This, id: *const [u8; 32], out: Out) -> HRESULT {
    if id.is_null() || out.is_null() {
        return fail(out, E_INVALIDARG);
    }
    // SAFETY: checked non-null; the title passes a device id.
    let id = unsafe { &*id };
    match hub(this).devices.iter().find(|d| d.info.id == *id) {
        Some(device) => {
            // SAFETY: checked non-null.
            unsafe { out.write((device as *const Device).cast()) };
            S_OK
        }
        None => fail(out, DEVICE_NOT_FOUND),
    }
}
/// Lookup by object, platform handle or platform string: our devices have
/// none of these.
extern "system" fn find_device(_: This, _value: *const c_void, out: Out) -> HRESULT {
    fail(out, DEVICE_NOT_FOUND)
}
extern "system" fn enable_oem_device(
    _: This,
    _vendor: u16,
    _product: u16,
    _interface: u8,
    _collection: u8,
) -> HRESULT {
    S_OK
}
extern "system" fn set_focus_policy(_: This, _policy: u32) {}

static INPUT: Table<22> = Table([
    no_interface as *const (),        // 0x00
    add_ref as *const (),             // 0x08 AddRef
    add_ref as *const (),             // 0x10 Release
    timestamp as *const (),           // 0x18
    current_reading as *const (),     // 0x20
    next_reading as *const (),        // 0x28
    previous_reading as *const (),    // 0x30
    temporal_reading as *const (),    // 0x38
    register_reading as *const (),    // 0x40
    register_device as *const (),     // 0x48
    register_other as *const (),      // 0x50 guide button
    register_other as *const (),      // 0x58 keyboard layout
    stop_callback as *const (),       // 0x60
    unregister_callback as *const (), // 0x68
    create_dispatcher as *const (),   // 0x70
    create_aggregate as *const (),    // 0x78
    find_by_id as *const (),          // 0x80
    find_device as *const (),         // 0x88 by object
    find_device as *const (),         // 0x90 by platform handle
    find_device as *const (),         // 0x98 by platform string
    enable_oem_device as *const (),   // 0xa0
    set_focus_policy as *const (),    // 0xa8
]);

extern "system" fn device_info(this: *const Device) -> *const DeviceInfo {
    // SAFETY: one of our devices.
    unsafe { &(*this).info }
}
extern "system" fn device_status(this: *const Device) -> u32 {
    // SAFETY: one of our devices.
    let device = unsafe { &*this };
    if device.hub().state().slots[device.index].connected {
        STATUS_CONNECTED
    } else {
        0
    }
}
// shortcut: trigger motors are dropped (XInput has none). The host API that
// drives them without a redistributable is Windows.Gaming.Input (WinRT
// `Gamepad.Vibration`), which needs WinRT bindings this crate lacks outside
// diagnostics builds; the title sends trigger levels in slot 0x50.
extern "system" fn set_rumble(this: *const Device, params: *const [f32; 4]) {
    // SAFETY: one of our devices.
    let device = unsafe { &*this };
    let one_pad = device.hub().one_pad;
    if device.index >= PADS && !(one_pad && device.index == FALLBACK) {
        return;
    }
    let [low, high, ..] = if params.is_null() {
        [0.0; 4]
    } else {
        // SAFETY: checked non-null; four motor levels.
        unsafe { *params }
    };
    let speed = |level: f32| (level.clamp(0.0, 1.0) * f32::from(u16::MAX)) as u16;
    let mut source = lock(&device.hub().source);
    if one_pad {
        // The one pad is every host pad.
        for slot in 0..PADS {
            if source.pad(slot, false).is_some() {
                source.rumble(slot, speed(low), speed(high));
            }
        }
    } else {
        source.rumble(device.index, speed(low), speed(high));
    }
}
extern "system" fn unsupported<const SLOT: usize>(_: *const c_void) -> HRESULT {
    tracing::warn!(
        slot = format_args!("{SLOT:#x}"),
        "input device method not implemented"
    );
    E_NOTIMPL
}

/// The device interface (`GameInput.h`, `IGameInputDevice`): 22 methods, up
/// to exclusive raw access taken (0xa0) and given back (0xa8).
static DEVICE: Table<22> = Table([
    no_interface as *const (),        // 0x00
    add_ref as *const (),             // 0x08 AddRef
    add_ref as *const (),             // 0x10 Release
    device_info as *const (),         // 0x18
    device_status as *const (),       // 0x20
    unsupported::<0x28> as *const (), // battery
    unsupported::<0x30> as *const (), // force feedback
    unsupported::<0x38> as *const (), //
    unsupported::<0x40> as *const (), //
    unsupported::<0x48> as *const (), // haptics
    set_rumble as *const (),          // 0x50
    unsupported::<0x58> as *const (), // input synchronization
    unsupported::<0x60> as *const (), //
    unsupported::<0x68> as *const (), // power off
    unsupported::<0x70> as *const (), // raw device access
    unsupported::<0x78> as *const (), //
    unsupported::<0x80> as *const (), //
    unsupported::<0x88> as *const (), //
    unsupported::<0x90> as *const (), //
    unsupported::<0x98> as *const (), //
    unsupported::<0xa0> as *const (), // exclusive raw access
    unsupported::<0xa8> as *const (), //
]);

fn reading<'a>(this: *const Reading) -> &'a Reading {
    // SAFETY: a reading we handed out and the title still holds.
    unsafe { &*this }
}
extern "system" fn reading_add_ref(this: *const Reading) -> u32 {
    reading(this).refs.fetch_add(1, Ordering::Relaxed) + 1
}
extern "system" fn reading_release(this: *const Reading) -> u32 {
    let left = reading(this).refs.fetch_sub(1, Ordering::AcqRel) - 1;
    if left == 0 {
        // SAFETY: the last reference is gone; `Ref::new` boxed it.
        drop(unsafe { Box::from_raw(this.cast_mut()) });
    }
    left
}
extern "system" fn input_kind(this: *const Reading) -> u32 {
    reading(this).kind()
}
extern "system" fn sequence_number(this: *const Reading, kind: u32) -> u64 {
    let reading = reading(this);
    if reading.kind() & kind != 0 {
        reading.sequence
    } else {
        0
    }
}
extern "system" fn reading_timestamp(this: *const Reading) -> u64 {
    reading(this).timestamp
}
extern "system" fn reading_device(this: *const Reading, out: *mut *const Device) {
    if !out.is_null() {
        // SAFETY: checked non-null; devices need no reference.
        unsafe { out.write(reading(this).device) };
    }
}
extern "system" fn key_count(this: *const Reading) -> u32 {
    match &reading(this).value {
        Value::Keys(keys) => keys.len() as u32,
        Value::Pad(_) => 0,
    }
}
extern "system" fn key_state(this: *const Reading, count: u32, out: *mut KeyState) -> u32 {
    let Value::Keys(keys) = &reading(this).value else {
        return 0;
    };
    if out.is_null() {
        return 0;
    }
    let n = keys.len().min(count as usize);
    // SAFETY: the title passes room for `count` keys.
    unsafe { std::ptr::copy_nonoverlapping(keys.as_ptr(), out, n) };
    n as u32
}
extern "system" fn gamepad_state(this: *const Reading, out: *mut PadState) -> bool {
    match &reading(this).value {
        Value::Pad(state) if !out.is_null() => {
            // SAFETY: checked non-null.
            unsafe { out.write(*state) };
            true
        }
        _ => false,
    }
}
/// Kinds our devices do not have: no count, no state.
extern "system" fn nothing(_: *const c_void) -> usize {
    0
}

static READING: Table<25> = Table([
    no_interface as *const (),      // 0x00
    reading_add_ref as *const (),   // 0x08
    reading_release as *const (),   // 0x10
    input_kind as *const (),        // 0x18
    sequence_number as *const (),   // 0x20
    reading_timestamp as *const (), // 0x28
    reading_device as *const (),    // 0x30
    nothing as *const (),           // 0x38 raw report
    nothing as *const (),           // 0x40 controller axes, buttons, switches
    nothing as *const (),           // 0x48
    nothing as *const (),           // 0x50
    nothing as *const (),           // 0x58
    nothing as *const (),           // 0x60
    nothing as *const (),           // 0x68
    key_count as *const (),         // 0x70
    key_state as *const (),         // 0x78
    nothing as *const (),           // 0x80 mouse
    nothing as *const (),           // 0x88 touch
    nothing as *const (),           // 0x90
    nothing as *const (),           // 0x98 motion
    nothing as *const (),           // 0xa0 arcade stick
    nothing as *const (),           // 0xa8 flight stick
    gamepad_state as *const (),     // 0xb0
    nothing as *const (),           // 0xb8 racing wheel
    nothing as *const (),           // 0xc0 UI navigation
]);

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "gameinput",
        dlls: &["gameinput.dll"],
        // Titles import it by ordinal only.
        exports: vec![HleExport {
            name: "#1",
            address: GameInputCreate as *const () as usize,
        }],
    }
}

/// Keep each analog direction latched until the axis returns near neutral.
#[cfg(any(test, windows))]
#[derive(Default)]
struct PromptPad {
    buttons: u32,
    directions: [i8; 6],
}

#[cfg(any(test, windows))]
impl PromptPad {
    fn activity(&mut self, pad: PadState) -> bool {
        let mut pressed = pad.buttons & !self.buttons != 0;
        self.buttons = pad.buttons;
        let axes = [pad.left_trigger, pad.right_trigger, pad.left_x, pad.left_y, pad.right_x, pad.right_y];
        for (direction, value) in self.directions.iter_mut().zip(axes) {
            let next = if value >= 0.40 {
                1
            } else if value <= -0.40 {
                -1
            } else if value * f32::from(*direction) <= 0.20 {
                0
            } else {
                *direction
            };
            pressed |= next != 0 && next != *direction;
            *direction = next;
        }
        pressed
    }
}

/// Accumulate net movement over a short interval. Small deliberate steps
/// can take over, while alternating jitter cancels and old motion expires.
#[cfg(any(test, windows))]
#[derive(Default)]
struct PromptMotion {
    start: Option<Instant>,
    x: i32,
    y: i32,
}

#[cfg(any(test, windows))]
impl PromptMotion {
    fn activity(&mut self, now: Instant, dx: i32, dy: i32) -> bool {
        if self.start.is_some_and(|start| now.duration_since(start) >= Duration::from_millis(180)) {
            *self = Self::default();
        }
        if dx == 0 && dy == 0 {
            return false;
        }
        self.start.get_or_insert(now);
        self.x = self.x.saturating_add(dx);
        self.y = self.y.saturating_add(dy);
        if self.x.unsigned_abs().max(self.y.unsigned_abs()) >= 12 {
            *self = Self::default();
            return true;
        }
        false
    }
}

#[cfg(test)]
#[test]
fn prompt_pad_edges_ignore_hold_release_and_drift() {
    let mut pad = PromptPad::default();
    let axis = |left_x| PadState { left_x, ..Default::default() };
    assert!(!pad.activity(axis(0.1)));
    assert!(pad.activity(axis(0.42)));
    assert!(!pad.activity(axis(0.38)));
    assert!(!pad.activity(axis(0.42)));
    assert!(pad.activity(axis(-0.7)));
    assert!(!pad.activity(axis(-0.18)));
    assert!(pad.activity(axis(-0.43)));
    let held = PadState { buttons: A, ..Default::default() };
    assert!(pad.activity(held));
    assert!(!pad.activity(held));
    assert!(!pad.activity(PadState::default()));
}

#[cfg(test)]
#[test]
fn prompt_mouse_motion_filters_jitter() {
    let mut motion = PromptMotion::default();
    let now = Instant::now();
    for _ in 0..10 {
        assert!(!motion.activity(now, 2, -2));
        assert!(!motion.activity(now, -2, 2));
    }
    assert!(!motion.activity(now, 8, 0));
    let later = now + Duration::from_millis(200);
    assert!(!motion.activity(later, 4, 0));
    assert!(motion.activity(later, 8, 0));
}

#[cfg(any(test, windows))]
fn prompt_key_press(previous: &mut Vec<u8>, held: &[u8], controls: &Controls, eligible: bool) -> bool {
    let pressed = eligible && bound_key_edge(previous, held, controls);
    previous.clear();
    previous.extend_from_slice(held);
    pressed
}

#[cfg(any(test, windows))]
fn bound_key_edge(previous: &[u8], held: &[u8], controls: &Controls) -> bool {
    // Alt/Windows chords belong to the desktop. F1/F3 and Escape can close
    // or change overlay UI before the polling thread sees the key.
    if held.iter().any(|vk| matches!(*vk, 0xA4 | 0xA5 | 0x5B | 0x5C)) {
        return false;
    }
    held.iter().copied().any(|vk| {
        !matches!(vk, 0x70 | 0x72 | 0x1B) && !previous.contains(&vk)
            && prompt_bound(vk, controls)
    })
}

#[cfg(any(test, windows))]
fn prompt_bound(vk: u8, controls: &Controls) -> bool {
    let generic = (0xA0..=0xA5).contains(&vk).then(|| 0x10 + (vk - 0xA0) / 2);
    controls.keys.iter().flatten().any(|&bound| bound == vk || Some(bound) == generic)
}

#[cfg(test)]
#[test]
fn prompt_keyboard_resumes_after_capture_without_replaying_held_keys() {
    let mut previous = Vec::new();
    let controls = Controls::default();
    let mut poll = |held: &[u8], eligible| prompt_key_press(&mut previous, held, &controls, eligible);
    assert!(!poll(b"W", false));
    assert!(!poll(b"W", true));
    assert!(!poll(&[], false));
    assert!(poll(b"W", true));
    assert!(!poll(&[0xA4, 0x09], true)); // Alt+Tab
    assert!(!poll(&[0x1B], true)); // Escape closing the overlay
}

/// Host input: XInput pads, the keyboard while our process has focus.
#[cfg(windows)]
mod host {
    use victory_gpu::overlay::prompts::{self, Style};
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, MAPVK_VK_TO_VSC_EX, MapVirtualKeyW,
    };
    use windows_sys::Win32::UI::Input::XboxController::{
        XINPUT_GAMEPAD, XINPUT_GAMEPAD_A, XINPUT_GAMEPAD_B, XINPUT_GAMEPAD_BACK,
        XINPUT_GAMEPAD_DPAD_DOWN, XINPUT_GAMEPAD_DPAD_LEFT, XINPUT_GAMEPAD_DPAD_RIGHT,
        XINPUT_GAMEPAD_DPAD_UP, XINPUT_GAMEPAD_LEFT_SHOULDER, XINPUT_GAMEPAD_LEFT_THUMB,
        XINPUT_GAMEPAD_RIGHT_SHOULDER, XINPUT_GAMEPAD_RIGHT_THUMB, XINPUT_GAMEPAD_START,
        XINPUT_GAMEPAD_X, XINPUT_GAMEPAD_Y, XINPUT_STATE, XINPUT_VIBRATION, XInputGetState,
        XInputSetState,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        ClipCursor, GetCursorPos, GetForegroundWindow, GetWindowInfo, GetWindowThreadProcessId,
        HTCLIENT, PostMessageW, SetCursorPos, WINDOWINFO, WM_MOUSEMOVE, WM_SETCURSOR,
    };

    use super::*;

    /// Asking XInput about an empty slot is slow; look again this often.
    const EMPTY_SLOT_RECHECK: Duration = Duration::from_secs(1);

    const BUTTONS: [(u16, u32); 14] = [
        (XINPUT_GAMEPAD_START, MENU),
        (XINPUT_GAMEPAD_BACK, VIEW),
        (XINPUT_GAMEPAD_A, A),
        (XINPUT_GAMEPAD_B, B),
        (XINPUT_GAMEPAD_X, X),
        (XINPUT_GAMEPAD_Y, Y),
        (XINPUT_GAMEPAD_DPAD_UP, UP),
        (XINPUT_GAMEPAD_DPAD_DOWN, DOWN),
        (XINPUT_GAMEPAD_DPAD_LEFT, LEFT),
        (XINPUT_GAMEPAD_DPAD_RIGHT, RIGHT),
        (XINPUT_GAMEPAD_LEFT_SHOULDER, LEFT_SHOULDER),
        (XINPUT_GAMEPAD_RIGHT_SHOULDER, RIGHT_SHOULDER),
        (XINPUT_GAMEPAD_LEFT_THUMB, LEFT_STICK),
        (XINPUT_GAMEPAD_RIGHT_THUMB, RIGHT_STICK),
    ];

    /// Raw values, no dead zone: titles apply their own.
    pub(super) fn convert(pad: &XINPUT_GAMEPAD) -> PadState {
        let stick = |v: i16| (f32::from(v) / 32767.0).max(-1.0);
        PadState {
            buttons: BUTTONS
                .iter()
                .filter(|(host, _)| pad.wButtons & host != 0)
                .fold(0, |all, (_, bit)| all | bit),
            left_trigger: f32::from(pad.bLeftTrigger) / 255.0,
            right_trigger: f32::from(pad.bRightTrigger) / 255.0,
            left_x: stick(pad.sThumbLX),
            left_y: stick(pad.sThumbLY),
            right_x: stick(pad.sThumbRX),
            right_y: stick(pad.sThumbRY),
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum PadId {
        XInput(usize),
        Hid(u64),
    }

    #[derive(Default)]
    pub(super) struct Host {
        #[cfg(feature = "diagnostics")]
        scripted_keys: (Vec<u8>, bool),
        prompt_pad: [PromptPad; PADS],
        prompt_ids: [Option<PadId>; PADS],
        prompt_sony: [bool; PADS],
        prompt_edges: [bool; PADS],
        prompt_owner: Option<PadId>,
        prompt_motion: PromptMotion,
        prompt_keys: Vec<u8>,
        prompt_buttons: [bool; MOUSE_BUTTONS],
        empty_until: [Option<Instant>; PADS],
        /// Pads XInput does not list (a DualSense, a DualShock 4, other HID
        /// pads), and which of them sits in each slot XInput leaves empty.
        hid: super::hid::Pads,
        hid_slots: [Option<u64>; PADS],
        /// Mouse look's hold on the cursor.
        grab: MouseGrab,
        /// The cursor is hidden (as [`CURSOR_LOCKED`]): `grab` as last
        /// applied.
        mouse_locked: bool,
        /// Taken this poll: the cursor goes to the middle first.
        just_locked: bool,
        /// Where the cursor was put, to measure the next move from.
        anchor: (i32, i32),
        /// The client area the cursor is kept in (screen coordinates).
        clipped: Option<(i32, i32, i32, i32)>,
        /// When `clipped` was last set: set again now and then, as the
        /// system lets a clip go on its own at times (a prompt in front).
        clipped_at: Option<Instant>,
        mouse_last_poll: Option<Instant>,
        mouse_look: MouseLook,
        wheel: WheelPulses,
        /// Keys held from before the window came back ([`KeyGate`]).
        gate: KeyGate,
    }

    impl Host {
        fn set_mouse_locked(&mut self, locked: bool, hwnd: Option<HWND>) {
            if self.mouse_locked == locked {
                return;
            }
            self.prompt_motion = PromptMotion::default();
            self.mouse_locked = locked;
            CURSOR_LOCKED.store(locked, Ordering::Release);
            if !locked {
                self.clip(None);
            }
            if let Some(hwnd) = hwnd {
                // Prompt the window's UI thread to run WM_SETCURSOR right away
                // so the cursor hides or shows the moment it is taken or let
                // go, even before the mouse moves.
                let lparam = (HTCLIENT as isize) | ((WM_MOUSEMOVE as isize) << 16);
                // SAFETY: asynchronous post to our own process's foreground window.
                unsafe {
                    let _ = PostMessageW(hwnd, WM_SETCURSOR, hwnd as usize, lparam);
                }
            }
        }

        /// Keeps the cursor inside `client` (screen coordinates), so a fast
        /// move between two polls cannot leave the window and click
        /// elsewhere; `None` lets it go.
        fn clip(&mut self, client: Option<(i32, i32, i32, i32)>) {
            let stale = client.is_some() && self.clipped_at.is_none_or(|t| t.elapsed() >= Duration::from_millis(500));
            if self.clipped == client && !stale {
                return;
            }
            let rect = client.map(|(left, top, right, bottom)| RECT { left, top, right, bottom });
            // SAFETY: a rectangle of ours, or none to free the cursor.
            unsafe { ClipCursor(rect.as_ref().map_or(std::ptr::null(), |r| r as *const RECT)) };
            self.clipped = client;
            self.clipped_at = client.map(|_| Instant::now());
        }

        /// Shows what [`MouseGrab`] did: the cursor hidden and in the middle,
        /// or shown and free.
        fn apply(&mut self, grab: Grab, hwnd: Option<HWND>) {
            match grab {
                Grab::Kept => {}
                Grab::Taken => {
                    self.set_mouse_locked(true, hwnd);
                    self.just_locked = true;
                    self.mouse_look.reset();
                    tracing::info!("mouse look took the cursor");
                }
                Grab::Released(reason) => {
                    self.set_mouse_locked(false, hwnd);
                    self.just_locked = false;
                    self.mouse_look.reset();
                    tracing::info!(reason, "mouse look let the cursor go");
                }
            }
        }

        /// The cursor could not be put in the middle: mouse look lets it go.
        fn warp_failed(&mut self, hwnd: HWND) {
            let grab = self.grab.release("cursor warp failed");
            self.apply(grab, Some(hwnd));
        }
    }

    impl Host {
        fn route_pad(&mut self, one_pad: bool, eligible: bool) -> Option<Style> {
            let connected = (0..PADS).filter(|&i| self.prompt_ids[i].is_some());
            let first = connected.clone().next();
            let active = connected.take(if one_pad { PADS } else { 1 })
                .find(|&slot| eligible && self.prompt_edges[slot]);
            let owner_valid = self.prompt_owner.is_some() && if one_pad {
                self.prompt_ids.contains(&self.prompt_owner)
            } else {
                first.is_some_and(|i| self.prompt_ids[i] == self.prompt_owner)
            };
            if let Some(slot) = active.or(first.filter(|_| !owner_valid)) {
                self.prompt_owner = self.prompt_ids[slot];
                self.prompt_motion = PromptMotion::default();
                Some(if self.prompt_sony[slot] { Style::PlayStation } else { Style::Xbox })
            } else if first.is_none() && self.prompt_owner.take().is_some() {
                Some(Style::Keys)
            } else {
                None
            }
        }

        /// An XInput pad in this slot, or `None` while XInput leaves the
        /// slot empty.
        fn xinput(&mut self, slot: usize) -> Option<PadState> {
            if self.empty_until[slot].is_some_and(|until| Instant::now() < until) {
                return None;
            }
            let mut state = XINPUT_STATE::default();
            // SAFETY: room for the state.
            if unsafe { XInputGetState(slot as u32, &mut state) } != 0 {
                self.empty_until[slot] = Some(Instant::now() + EMPTY_SLOT_RECHECK);
                return None;
            }
            self.empty_until[slot] = None;
            Some(convert(&state.Gamepad))
        }

        /// The HID pad in this slot: the one it had while that one is still
        /// connected, else the oldest one in no slot yet.
        fn hid(&mut self, slot: usize) -> Option<(PadState, bool)> {
            let connected = self.hid.connected();
            let kept = self.hid_slots[slot].filter(|id| connected.iter().any(|(c, _, _)| c == id));
            let id = kept.or_else(|| {
                connected
                    .iter()
                    .map(|&(id, _, _)| id)
                    .find(|id| !self.hid_slots.contains(&Some(*id)))
            });
            if slot == 0 && id != self.hid_slots[slot] {
                self.hid.select_map_pad(id);
            }
            self.hid_slots[slot] = id;
            connected.into_iter().find(|&(c, _, _)| Some(c) == id).map(|(_, pad, sony)| (pad, sony))
        }
    }

    impl Source for Host {
        #[cfg(feature = "diagnostics")]
        fn scripted_keys_pending(&self) -> bool {
            self.scripted_keys.1
        }

        fn pad(&mut self, slot: usize, observe: bool) -> Option<PadState> {
            #[cfg(feature = "diagnostics")]
            if slot == 0 {
                self.scripted_keys = scripted();
            }
            #[allow(unused_mut)]
            let (mut pad, sony) = match self.xinput(slot) {
                Some(pad) => {
                    // An XInput pad takes the slot; a HID pad there moves
                    // to a free one.
                    if slot == 0 && self.hid_slots[slot].is_some() {
                        self.hid.select_map_pad(None);
                    }
                    self.hid_slots[slot] = None;
                    (pad, false)
                }
                None => match self.hid(slot) {
                    Some(pad) => pad,
                    None => {
                        if observe { self.prompt_ids[slot] = None; }
                        return None;
                    }
                },
            };
            if observe && prompts::automatic() {
                let id = self.hid_slots[slot].map_or(PadId::XInput(slot), PadId::Hid);
                let same = self.prompt_ids[slot] == Some(id);
                if !same {
                    self.prompt_pad[slot] = PromptPad::default();
                }
                self.prompt_edges[slot] = self.prompt_pad[slot].activity(pad) && same;
                self.prompt_ids[slot] = Some(id);
                self.prompt_sony[slot] = sony;
            }
            // The scripted keys (`VICTORY_KEYS`) also press the first
            // pad's inputs, by the controls: with a real pad connected the
            // stand-in is not there, and a title that listens to the pad
            // (the title's start screen) saw nothing.
            #[cfg(feature = "diagnostics")]
            if slot == 0 {
                let keys: Vec<KeyState> = self.scripted_keys.0.iter().copied()
                    .map(|virtual_key| KeyState { virtual_key, ..Default::default() })
                    .collect();
                if !keys.is_empty() {
                    pad = merged(pad, fallback(&keys, &MouseState::default()));
                }
            }
            Some(pad)
        }

        fn poll_keys(&mut self, one_pad: bool, stand_in: bool, captured: bool) -> Vec<KeyState> {
            let auto = prompts::automatic();
            if captured && !auto {
                return Vec::new();
            }
            let foreground = focused();
            let eligible = foreground && !captured;
            #[cfg(feature = "diagnostics")]
            let mut down = if captured { Vec::new() } else { self.scripted_keys.0.clone() };
            #[cfg(not(feature = "diagnostics"))]
            let mut down = Vec::new();
            // Left/right modifier keys only, as devices report them; no
            // mouse buttons (below 0x08). While the overlay's menu has the
            // input the title gets none anyway; keys held from then on
            // count again once pressed afresh.
            let open = eligible && !overlay_captured();
            if open || auto {
                // Sample even during suppression so a held key cannot become a new press.
                static ALL_KEYS: LazyLock<Vec<u8>> = LazyLock::new(|| (0x08..=0xFE).collect());
                static BOUND_KEYS: LazyLock<Vec<u8>> = LazyLock::new(|| {
                    ALL_KEYS.iter().copied().filter(|&vk| prompt_bound(vk, controls())).collect()
                });
                let observed = if open { &*ALL_KEYS } else { &*BOUND_KEYS };
                let held: Vec<u8> = observed.iter().copied()
                    .filter(|vk| !(0x10..=0x12).contains(vk) && !controls::is_wheel(*vk) && !down.contains(vk))
                    // SAFETY: plain queries.
                    .filter(|&vk| unsafe { GetAsyncKeyState(i32::from(vk)) } < 0)
                    .collect();
                if auto {
                    if let Some(style) = self.route_pad(one_pad, open) {
                        prompts::activity(style);
                    }
                    if prompt_key_press(&mut self.prompt_keys, &held, controls(), open && stand_in) {
                        prompts::activity(Style::Keys);
                    }
                }
                down.extend(self.gate.pass(open, if open { held } else { Vec::new() }));
                if victory_gpu::overlay::camera_key_reserved() {
                    down.retain(|&vk| vk != 0x71);
                }
            } else {
                down.extend(self.gate.pass(false, Vec::new()));
            }
            down.into_iter()
                .map(|vk| KeyState {
                    // SAFETY: plain query.
                    scan_code: unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC_EX) },
                    virtual_key: vk,
                    // shortcut: no characters (code point 0);
                    // the title reads scan codes and virtual keys only.
                    ..Default::default()
                })
                .collect()
        }

        fn rumble(&mut self, slot: usize, low: u16, high: u16) {
            let speeds = XINPUT_VIBRATION {
                wLeftMotorSpeed: low,
                wRightMotorSpeed: high,
            };
            // SAFETY: a valid vibration; an empty slot just fails.
            unsafe { XInputSetState(slot as u32, &speeds) };
            if let Some(id) = self.hid_slots[slot] {
                self.hid.rumble(id, low, high);
            }
        }

        /// Mouse look ([`MouseGrab`]) and the mouse buttons, from the host.
        fn mouse(&mut self, active: bool) -> MouseState {
            let key_down = |vk: u8| {
                if vk == 0x71 && victory_gpu::overlay::camera_key_reserved() {
                    return false;
                }
                // SAFETY: plain async key state query.
                unsafe { GetAsyncKeyState(i32::from(vk)) < 0 }
            };
            let settings = controls();
            // Taken at every poll, so that nothing from before counts later.
            let feed = victory_gpu::overlay::input::mouse::take();
            let mut input = GrabInput {
                active,
                down: controls::MOUSE_BUTTONS.map(key_down),
                mouse_look: settings.mouse_look,
                toggle: feed.toggles % 2 == 1,
                ..Default::default()
            };
            let title = foreground_window().filter(|&hwnd| crate::modules::lifecycle::title_window(hwnd));
            let mut place = None;
            match title {
                None => input.lost = Some("focus lost"),
                Some(hwnd) => match client_rect_screen(hwnd) {
                    None => input.lost = Some("client unavailable"),
                    Some(client) => {
                        let mut pos = POINT::default();
                        // SAFETY: valid pointer to our initialized POINT.
                        if unsafe { GetCursorPos(&mut pos) } == 0 {
                            input.lost = Some("cursor query failed");
                        } else {
                            let (left, top, right, bottom) = client;
                            input.in_client = (left..right).contains(&pos.x) && (top..bottom).contains(&pos.y);
                            place = Some((hwnd, client, pos));
                        }
                    }
                },
            }
            if input.active && input.lost.is_none() {
                input.menu = key_down(0x1B) || settings.keys[controls::MENU_BINDING].iter().any(|&vk| key_down(vk));
            }
            let (grab, buttons) = self.grab.step(&input);
            let pressed = prompts::automatic() && buttons.iter().zip(self.prompt_buttons).enumerate()
                .any(|(i, (&now, was))| now && !was && settings.keys.iter().any(|keys| keys.contains(&controls::MOUSE_BUTTONS[i])));
            self.prompt_buttons = buttons;
            self.apply(grab, title);
            let now = Instant::now();
            let wheel = if input.active && input.lost.is_none() {
                self.wheel.add(feed.wheel);
                self.wheel.step(now)
            } else {
                self.wheel.reset();
                [false; 2]
            };
            let Some((hwnd, client, pos)) = place.filter(|_| self.mouse_locked) else {
                self.mouse_look.reset();
                self.mouse_last_poll = None;
                if pressed { prompts::activity(Style::Keys); }
                return MouseState { buttons, wheel, ..Default::default() };
            };

            let dt = self
                .mouse_last_poll
                .replace(now)
                .map_or(POLL, |prev| now.saturating_duration_since(prev));
            let (c_left, c_top, c_right, c_bottom) = client;
            let cx = c_left + (c_right - c_left) / 2;
            let cy = c_top + (c_bottom - c_top) / 2;
            // The raw mouse counts on while the cursor is held in the middle;
            // without it the cursor's moves are measured and it is put back.
            self.clip(Some(if feed.raw && !self.just_locked { (cx, cy, cx + 1, cy + 1) } else { client }));
            let (dx, dy) = if feed.raw && !self.just_locked {
                (feed.dx, feed.dy)
            } else if self.just_locked {
                self.just_locked = false;
                match recenter_cursor(cx, cy) {
                    Some(anchor) => self.anchor = anchor,
                    None => self.warp_failed(hwnd),
                }
                (0, 0)
            } else {
                let (dx, dy) = (pos.x - self.anchor.0, pos.y - self.anchor.1);
                if dx == 0 && dy == 0 {
                    (0, 0)
                } else if let Some(anchor) = recenter_cursor(cx, cy) {
                    self.anchor = anchor;
                    (dx, dy)
                } else {
                    self.warp_failed(hwnd);
                    (0, 0)
                }
            };
            if !self.mouse_locked {
                return MouseState { buttons: [false; MOUSE_BUTTONS], wheel, ..Default::default() };
            }
            if prompts::automatic() && (self.prompt_motion.activity(now, dx, dy) || grab == Grab::Taken || pressed) {
                prompts::activity(Style::Keys);
            }
            let (x, y) = self.mouse_look.step(dx, dy, dt, settings.mouse_sens, settings.invert_y);
            let (right_x, right_y) = lift(x, y, settings.mouse_deadzone);
            MouseState { right_x, right_y, buttons, wheel }
        }
    }

    #[cfg(test)]
    #[test]
    fn prompt_separate_pads_and_merged_pads_route_different_edges() {
        let mut host = Host::default();
        host.prompt_ids[1] = Some(PadId::Hid(7));
        host.prompt_sony[1] = true;
        host.prompt_ids[2] = Some(PadId::XInput(2));
        assert_eq!(host.route_pad(false, true), Some(Style::PlayStation));
        host.prompt_edges[2] = true;
        assert_eq!(host.route_pad(false, true), None);
        assert_eq!(host.route_pad(true, false), None);
        assert_eq!(host.route_pad(true, true), Some(Style::Xbox));
        host.prompt_ids[2] = None;
        assert_eq!(host.route_pad(true, true), Some(Style::PlayStation));
        host.prompt_ids[1] = None;
        assert_eq!(host.route_pad(true, true), Some(Style::Keys));
    }

    /// Debugging aid: `VICTORY_KEYS=<seconds>:<key>,...` holds each key for
    /// 0.2 s that long after input starts (`<from>-<to>:<key>`: all that
    /// time), with or without focus. A key is a key name of controls.txt
    /// (`Enter`, `Esc`, `Back`, `Up`, `LShift`, a letter, ...; no mouse
    /// buttons), which the controls map to the pad.
    #[cfg(feature = "diagnostics")]
    fn scripted() -> (Vec<u8>, bool) {
        static SCRIPT: LazyLock<(Instant, Vec<(Duration, Duration, u8)>)> = LazyLock::new(|| {
            let list = std::env::var("VICTORY_KEYS").unwrap_or_default();
            let keys = list.split(',').filter_map(|entry| {
                let (at, key) = entry.split_once(':')?;
                let vk = controls::key_by_name(key).filter(|&vk| !controls::is_mouse(vk))?;
                let time = |t: &str| Duration::try_from_secs_f64(t.trim().parse().ok()?).ok();
                let (from, to) = match at.split_once('-') {
                    Some((from, to)) => (time(from)?, time(to)?),
                    None => (time(at)?, time(at)? + Duration::from_millis(200)),
                };
                Some((from, to, vk))
            });
            (Instant::now(), keys.collect())
        });
        let (start, keys) = &*SCRIPT;
        let now = start.elapsed();
        let down = keys.iter()
            .filter(|&&(from, to, _)| (from..to).contains(&now))
            .map(|&(_, _, vk)| vk)
            .collect();
        (down, keys.iter().any(|&(from, to, _)| from < to && now < to))
    }

    /// The foreground window if it belongs to our process.
    fn foreground_window() -> Option<HWND> {
        let mut process = 0;
        // SAFETY: plain queries; a null window gives process 0.
        unsafe {
            let hwnd = GetForegroundWindow();
            if hwnd.is_null() {
                return None;
            }
            GetWindowThreadProcessId(hwnd, &mut process);
            (process == GetCurrentProcessId()).then_some(hwnd)
        }
    }

    /// The foreground window is one of ours (the title's or our fallback).
    pub(super) fn focused() -> bool {
        foreground_window().is_some()
    }

    /// Recenters the cursor at `(cx, cy)` and reads back its actual screen
    /// position so fractional DPI scaling never introduces phantom drift.
    /// Returns `None` if either Win32 call fails.
    fn recenter_cursor(cx: i32, cy: i32) -> Option<(i32, i32)> {
        // SAFETY: recenters the cursor inside our own foreground window.
        if unsafe { SetCursorPos(cx, cy) } == 0 {
            return None;
        }
        let mut settled = POINT::default();
        // SAFETY: valid pointer to our initialized POINT.
        if unsafe { GetCursorPos(&mut settled) } == 0 {
            return None;
        }
        Some((settled.x, settled.y))
    }

    /// Client area in screen coordinates directly from Win32 `GetWindowInfo`.
    fn client_rect_screen(hwnd: HWND) -> Option<(i32, i32, i32, i32)> {
        let mut info = WINDOWINFO {
            cbSize: size_of::<WINDOWINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: valid initialized WINDOWINFO with cbSize set.
        if unsafe { GetWindowInfo(hwnd, &mut info) } == 0 {
            return None;
        }
        let rc = info.rcClient;
        if rc.right - rc.left < 64 || rc.bottom - rc.top < 64 {
            return None;
        }
        Some((rc.left, rc.top, rc.right, rc.bottom))
    }

    #[test]
    fn host_pads_convert_to_console_pads() {
        let pad = XINPUT_GAMEPAD {
            wButtons: XINPUT_GAMEPAD_A | XINPUT_GAMEPAD_START | XINPUT_GAMEPAD_DPAD_LEFT,
            bLeftTrigger: 255,
            sThumbLX: -32768,
            sThumbLY: 32767,
            ..Default::default()
        };
        let state = convert(&pad);
        assert_eq!(state.buttons, A | MENU | LEFT);
        assert_eq!(
            (
                state.left_trigger,
                state.left_x,
                state.left_y,
                state.right_x
            ),
            (1.0, -1.0, 1.0, 0.0)
        );
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    use crate::HleResolver;
    use crate::HostPolicy;
    use victory_loader::Provenance;
    use victory_pe::ImportSymbol;

    /// The interface tables are as long as the header's: input 22 (to
    /// 0xa8), device 22 (to 0xa8), reading 25 (to 0xc0).
    #[test]
    fn tables_are_the_headers_length() {
        assert_eq!(INPUT.0.len() * 8, 0xb0);
        assert_eq!(DEVICE.0.len() * 8, 0xb0);
        let device: extern "system" fn(*const c_void) -> HRESULT =
            // SAFETY: the slot holds a method of that shape.
            unsafe { std::mem::transmute(DEVICE.0[0xa8 / 8]) };
        assert_eq!(device(std::ptr::null()), E_NOTIMPL);
    }

    #[derive(Default)]
    struct FakeHost {
        pads: [Option<PadState>; PADS],
        keys: Vec<KeyState>,
        mouse: MouseState,
        mouse_active_log: Vec<bool>,
        rumble: Vec<(usize, u16, u16)>,
    }

    struct Fake(Arc<Mutex<FakeHost>>);

    impl Source for Fake {
        fn pad(&mut self, slot: usize, _: bool) -> Option<PadState> {
            self.0.lock().unwrap().pads[slot]
        }
        fn poll_keys(&mut self, _: bool, _: bool, captured: bool) -> Vec<KeyState> {
            if captured { Vec::new() } else { self.0.lock().unwrap().keys.clone() }
        }
        fn rumble(&mut self, slot: usize, low: u16, high: u16) {
            self.0.lock().unwrap().rumble.push((slot, low, high));
        }
        fn mouse(&mut self, active: bool) -> MouseState {
            let mut host = self.0.lock().unwrap();
            host.mouse_active_log.push(active);
            if active {
                host.mouse
            } else {
                MouseState::default()
            }
        }
    }

    fn fake() -> (&'static Hub, Arc<Mutex<FakeHost>>) {
        fake_with(false)
    }

    fn fake_with(one_pad: bool) -> (&'static Hub, Arc<Mutex<FakeHost>>) {
        let host = Arc::new(Mutex::new(FakeHost::default()));
        let hub = Hub::new(Box::new(Fake(Arc::clone(&host))), one_pad, None);
        hub.poll();
        (hub, host)
    }

    /// A run of the scripted input over a fake host: 1000 polls 8 ms apart,
    /// 30 presents a second from the 5th poll, the world (2,000 draws a
    /// frame) from 3 s on; `real` sets the host's input before each poll.
    /// The pad the title was given after each poll from the first present.
    fn scripted_run(
        driver: script::Driver,
        clock: &Arc<Mutex<script::Signals>>,
        mut real: impl FnMut(usize, &mut FakeHost),
    ) -> Vec<PadState> {
        let host = Arc::new(Mutex::new(FakeHost::default()));
        let hub = Hub::new(Box::new(Fake(Arc::clone(&host))), true, Some(driver));
        let mut given = Vec::new();
        for i in 0..1000 {
            {
                let mut c = clock.lock().unwrap();
                let presents = (i as u64 * 8 * 30).div_ceil(1000).saturating_sub(1);
                let frames = presents - c.presents;
                c.drawn += frames * if c.ms >= 3000 { 2000 } else { 50 };
                (c.ms, c.presents) = (i as u64 * 8, presents);
            }
            real(i, &mut host.lock().unwrap());
            hub.poll();
            if clock.lock().unwrap().presents > 0 {
                let state = hub.state();
                let Value::Pad(pad) = state.slots[FALLBACK].history.back().unwrap().value else { unreachable!() };
                given.push(pad);
            }
        }
        given
    }

    fn signals(clock: &Arc<Mutex<script::Signals>>) -> Box<dyn FnMut() -> script::Signals + Send> {
        let clock = Arc::clone(clock);
        Box::new(move || *clock.lock().unwrap())
    }

    #[test]
    fn gameinput_recording_replays_the_same_pad_states() {
        use script::{Driver, Phase, Playback, Recorder, SharedBuf, Signals};
        // Recorded: keys and a host pad changing in their own rhythms.
        let buf = SharedBuf::default();
        let clock = Arc::new(Mutex::new(Signals::default()));
        let recorder = Recorder::new(Box::new(buf.clone())).unwrap();
        let driver = Driver::new(signals(&clock), 1000, Vec::new(), None, Some(recorder));
        let recorded = scripted_run(driver, &clock, |i, host| {
            host.keys.clear();
            if (i / 37) % 3 == 0 {
                host.keys.push(key(b'W'));
            }
            if (i / 53) % 2 == 1 {
                host.keys.push(key(0x0D));
            }
            host.pads[0] = ((i / 90) % 2 == 0).then(|| PadState {
                buttons: if i % 7 < 3 { B } else { 0 },
                right_trigger: (i % 11) as f32 / 10.0,
                right_x: ((i / 5) % 21) as f32 / 10.0 - 1.0,
                left_y: -0.123_456_7,
                ..Default::default()
            });
        });
        let text = buf.text();
        let timeline = script::parse_recording(&text).unwrap();
        // The play clock started, and its first line says what was held.
        assert!(text.contains("\nplay 0 "), "{text}");
        assert!(timeline.at(Phase::Menu, 0) == recorded[0]);
        assert!(text.lines().count() > 100, "{text}");

        // Replayed with nobody at the pad: the same states, poll by poll.
        let clock = Arc::new(Mutex::new(Signals::default()));
        let playback = vec![Playback::new("test", timeline)];
        let driver = Driver::new(signals(&clock), 1000, playback, None, None);
        let replayed = scripted_run(driver, &clock, |_, _| {});
        assert_eq!(recorded.len(), replayed.len());
        for (i, (r, p)) in recorded.iter().zip(&replayed).enumerate() {
            assert_eq!(r, p, "poll {i} after the first present");
        }

        // F12 stops it: the real (empty) pad from then on.
        let clock = Arc::new(Mutex::new(Signals::default()));
        let timeline = script::parse_script("0-100: A LS=0,1").unwrap();
        let driver = Driver::new(signals(&clock), 1000, vec![Playback::new("test", timeline)], None, None);
        let given = scripted_run(driver, &clock, |i, host| {
            host.keys = if i == 500 { vec![key(0x7B)] } else { Vec::new() };
        });
        let held = PadState { buttons: A, left_y: 1.0, ..Default::default() };
        assert_eq!(given[0], held);
        assert_eq!(*given.last().unwrap(), PadState::default());
    }

    #[test]
    fn gameinput_auto_advance_taps_in_the_menus_only() {
        use script::{AutoAdvance, Driver, Signals};
        let clock = Arc::new(Mutex::new(Signals::default()));
        let advance = AutoAdvance::parse("A,1").unwrap();
        let driver = Driver::new(signals(&clock), 1000, Vec::new(), Some(advance), None);
        let given = scripted_run(driver, &clock, |_, _| {});
        // Polls from the first present (at 40 ms): taps each second of the
        // menu clock; none once the world has been drawn for 2 s (5 s on).
        let tapped = |from_ms: u64| given[(from_ms / 8) as usize - 5].buttons == A;
        assert!(!tapped(500) && tapped(1100) && !tapped(1500) && tapped(2100) && tapped(4100));
        assert!(given[(5200 / 8) - 5..].iter().all(|p| *p == PadState::default()));
    }

    fn key(virtual_key: u8) -> KeyState {
        KeyState {
            scan_code: u32::from(virtual_key) + 0x100,
            virtual_key,
            ..Default::default()
        }
    }

    fn slot<F: Copy, T>(object: *const T, offset: usize) -> F {
        // SAFETY: our objects start with their table, which has the slot.
        let f = unsafe { *(*(object as *const *const *const ())).add(offset / 8) };
        // SAFETY: the caller names the slot's signature.
        unsafe { std::mem::transmute_copy(&f) }
    }

    /// Device callbacks seen: device index, current and previous status.
    type Log = Mutex<Vec<(usize, u32, u32)>>;

    extern "system" fn record(
        _token: u64,
        context: *mut c_void,
        device: *const Device,
        _timestamp: u64,
        current: u32,
        previous: u32,
    ) {
        // SAFETY: the test passes its log and one of the hub's devices.
        let (log, index) = unsafe { (&*(context as *const Log), (*device).index) };
        log.lock().unwrap().push((index, current, previous));
    }

    fn register(hub: &Hub, kind: u32, enumeration: u32, log: &Log) -> u64 {
        type Register = extern "system" fn(
            This,
            *const Device,
            u32,
            u32,
            u32,
            *mut c_void,
            Option<DeviceCallback>,
            *mut u64,
        ) -> HRESULT;
        let mut token = 0;
        let context = log as *const Log as *mut c_void;
        let register = slot::<Register, _>(&hub.object, 0x48);
        let hr = register(
            &hub.object,
            std::ptr::null(),
            kind,
            1,
            enumeration,
            context,
            Some(record),
            &mut token,
        );
        assert_eq!(hr, S_OK);
        assert_ne!(token, 0);
        token
    }

    fn result(hr: HRESULT, out: *const c_void) -> Result<*const Reading, HRESULT> {
        if hr == S_OK {
            Ok(out.cast())
        } else {
            assert!(out.is_null());
            Err(hr)
        }
    }

    fn current(hub: &Hub, kind: u32, device: usize) -> Result<*const Reading, HRESULT> {
        type Current = extern "system" fn(This, u32, *const Device, Out) -> HRESULT;
        let mut out = std::ptr::null();
        let hr = slot::<Current, _>(&hub.object, 0x20)(
            &hub.object,
            kind,
            &hub.devices[device],
            &mut out,
        );
        result(hr, out)
    }

    fn walk(hub: &Hub, offset: usize, from: *const Reading) -> Result<*const Reading, HRESULT> {
        type Walk = extern "system" fn(This, *const Reading, u32, *const Device, Out) -> HRESULT;
        let mut out = std::ptr::null();
        let device = reading(from).device;
        let hr =
            slot::<Walk, _>(&hub.object, offset)(&hub.object, from, GAMEPAD_KIND, device, &mut out);
        result(hr, out)
    }

    fn pad(reading: *const Reading) -> PadState {
        let mut state = PadState::default();
        let get =
            slot::<extern "system" fn(*const Reading, *mut PadState) -> bool, _>(reading, 0xb0);
        assert!(get(reading, &mut state));
        state
    }

    fn stamp(reading: *const Reading) -> (u64, u64) {
        let time = slot::<extern "system" fn(*const Reading) -> u64, _>(reading, 0x28);
        let sequence = slot::<extern "system" fn(*const Reading, u32) -> u64, _>(reading, 0x20);
        (time(reading), sequence(reading, GAMEPAD_KIND))
    }

    fn release(reading: *const Reading) {
        slot::<extern "system" fn(*const Reading) -> u32, _>(reading, 0x10)(reading);
    }

    #[test]
    fn ordinal_one_resolves_to_create() {
        let r = HleResolver::new(HostPolicy::none());
        assert_eq!(
            r.classify("GameInput.dll", &ImportSymbol::Ordinal(1)),
            Some(Provenance::Hle)
        );
        assert_eq!(r.classify("GameInput.dll", &ImportSymbol::Ordinal(2)), None);
    }

    #[test]
    fn pads_connect_report_and_disconnect() {
        let (hub, host) = fake();
        let log = Log::default();
        register(hub, GAMEPAD_KIND, 2, &log);
        // Blocking enumeration ran before registration returned: with no
        // host pad the keyboard's stand-in is the only one.
        assert_eq!(*log.lock().unwrap(), [(FALLBACK, STATUS_CONNECTED, 0)]);

        host.lock().unwrap().pads[1] = Some(PadState {
            buttons: A,
            left_x: 0.5,
            ..Default::default()
        });
        hub.poll();
        assert_eq!(
            log.lock().unwrap()[1..],
            [(1, STATUS_CONNECTED, 0), (FALLBACK, 0, STATUS_CONNECTED)]
        );

        let first = current(hub, GAMEPAD_KIND, 1).unwrap();
        assert_eq!(pad(first).buttons, A);
        assert_eq!(pad(first).left_x, 0.5);
        // No change, no new reading.
        hub.poll();
        let again = current(hub, GAMEPAD_KIND, 1).unwrap();
        assert_eq!(again, first);
        release(again);

        std::thread::sleep(Duration::from_millis(2));
        host.lock().unwrap().pads[1].as_mut().unwrap().buttons = B;
        hub.poll();
        let second = current(hub, GAMEPAD_KIND, 1).unwrap();
        assert_eq!(pad(second).buttons, B);
        let (t1, s1) = stamp(first);
        let (t2, s2) = stamp(second);
        assert!(t2 > t1 && s2 == s1 + 1);
        assert!(t2 <= now());

        // The title's edge check: previous of current, and back again.
        assert_eq!(walk(hub, 0x30, second), Ok(first));
        assert_eq!(walk(hub, 0x28, first), Ok(second));
        assert_eq!(walk(hub, 0x28, second), Err(READING_NOT_FOUND));
        assert_eq!(walk(hub, 0x30, first), Err(READING_NOT_FOUND));
        for r in [first, first, second, second] {
            release(r);
        }

        host.lock().unwrap().pads[1] = None;
        hub.poll();
        assert_eq!(
            log.lock().unwrap()[3..],
            [(1, 0, STATUS_CONNECTED), (FALLBACK, STATUS_CONNECTED, 0)]
        );
        assert_eq!(current(hub, GAMEPAD_KIND, 1), Err(DEVICE_DISCONNECTED));
        // The stand-in is back, at rest.
        let rest = current(hub, GAMEPAD_KIND, FALLBACK).unwrap();
        assert_eq!(pad(rest), PadState::default());
        release(rest);
    }

    #[test]
    fn keys_feed_the_keyboard_and_the_stand_in_pad() {
        let (hub, host) = fake();
        let log = Log::default();
        register(hub, KEYBOARD_KIND, 2, &log);
        assert_eq!(*log.lock().unwrap(), [(KEYBOARD, STATUS_CONNECTED, 0)]);

        let keys = vec![key(b'W'), key(0x0D), key(b'L'), key(b'C')];
        host.lock().unwrap().keys = keys.clone();
        hub.poll();
        let r = current(hub, KEYBOARD_KIND, KEYBOARD).unwrap();
        let count = slot::<extern "system" fn(*const Reading) -> u32, _>(r, 0x70);
        let state =
            slot::<extern "system" fn(*const Reading, u32, *mut KeyState) -> u32, _>(r, 0x78);
        assert_eq!(count(r), 4);
        let mut got = [KeyState::default(); 8];
        assert_eq!(state(r, 8, got.as_mut_ptr()), 4);
        assert_eq!(got[..4], keys[..]);
        release(r);

        let r = current(hub, GAMEPAD_KIND, FALLBACK).unwrap();
        assert_eq!(
            pad(r),
            PadState {
                buttons: A | B,
                left_y: 1.0,
                right_x: 1.0,
                ..Default::default()
            }
        );
        release(r);
        // A keyboard reading is no gamepad reading.
        assert_eq!(current(hub, GAMEPAD_KIND, KEYBOARD), Err(READING_NOT_FOUND));
    }

    #[test]
    fn a_host_pad_feeds_the_one_pad_which_never_goes() {
        let (hub, host) = fake_with(true);
        let log = Log::default();
        register(hub, GAMEPAD_KIND, 2, &log);
        assert_eq!(*log.lock().unwrap(), [(FALLBACK, STATUS_CONNECTED, 0)]);
        let pad = |hub: &Hub| match &hub.state().slots[FALLBACK].history.back().unwrap().value {
            Value::Pad(p) => *p,
            Value::Keys(_) => unreachable!(),
        };
        host.lock().unwrap().keys = vec![key(b'D')];
        hub.poll();
        assert_eq!(pad(hub).left_x, 1.0);
        // A pad is switched on, in any slot: its input arrives, beside the
        // keyboard's, and no device comes or goes.
        host.lock().unwrap().pads[2] = Some(PadState { buttons: A, left_y: -0.5, ..Default::default() });
        hub.poll();
        let p = pad(hub);
        assert_eq!((p.buttons, p.left_x, p.left_y), (A, 1.0, -0.5));
        let device: *const Device = &hub.devices[FALLBACK];
        set_rumble(device, &[1.0, 0.0, 0.0, 0.0]);
        assert_eq!(host.lock().unwrap().rumble, [(2, u16::MAX, 0)]);
        // And off again.
        host.lock().unwrap().pads[2] = None;
        host.lock().unwrap().keys.clear();
        hub.poll();
        assert_eq!(pad(hub), PadState::default());
        assert_eq!(log.lock().unwrap().len(), 1);
        assert!(!hub.state().slots[2].connected);
    }

    #[test]
    fn async_enumeration_waits_for_the_poll_and_unregistering_stops_callbacks() {
        let (hub, host) = fake();
        let log = Log::default();
        let token = register(hub, GAMEPAD_KIND, ASYNC_ENUMERATION, &log);
        assert!(log.lock().unwrap().is_empty());
        hub.poll();
        assert_eq!(*log.lock().unwrap(), [(FALLBACK, STATUS_CONNECTED, 0)]);

        let unregister = slot::<extern "system" fn(This, u64, u64) -> bool, _>(&hub.object, 0x68);
        assert!(unregister(&hub.object, token, 5000));
        host.lock().unwrap().pads[0] = Some(PadState::default());
        hub.poll();
        assert_eq!(log.lock().unwrap().len(), 1);
    }

    #[test]
    fn unregistering_waits_for_a_running_callback() {
        use std::sync::atomic::AtomicBool;
        static INSIDE: AtomicBool = AtomicBool::new(false);
        static LEAVE: AtomicBool = AtomicBool::new(false);
        static FROM_INSIDE: AtomicU32 = AtomicU32::new(0);
        extern "system" fn slow(
            token: u64,
            context: *mut c_void,
            _: *const Device,
            _: u64,
            _: u32,
            _: u32,
        ) {
            // From inside its own callback, unregistering fails at once.
            let unregister = slot::<extern "system" fn(This, u64, u64) -> bool, _>(context, 0x68);
            if !unregister(context.cast(), token, 0) {
                FROM_INSIDE.fetch_add(1, Ordering::SeqCst);
            }
            INSIDE.store(true, Ordering::SeqCst);
            while !LEAVE.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        let (hub, host) = fake();
        type Register = extern "system" fn(
            This,
            *const Device,
            u32,
            u32,
            u32,
            *mut c_void,
            Option<DeviceCallback>,
            *mut u64,
        ) -> HRESULT;
        let register = slot::<Register, _>(&hub.object, 0x48);
        let mut token = 0;
        let context = (&raw const hub.object).cast_mut().cast();
        assert_eq!(
            register(&hub.object, std::ptr::null(), GAMEPAD_KIND, 1, 0, context, Some(slow), &mut token),
            S_OK
        );
        host.lock().unwrap().pads[1] = Some(PadState::default());
        let poller = std::thread::spawn(|| hub.poll());
        while !INSIDE.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(1));
        }
        let unregister = slot::<extern "system" fn(This, u64, u64) -> bool, _>(&hub.object, 0x68);
        assert!(!unregister(&hub.object, token, 5000), "times out while it runs");
        let leave = std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(50));
            LEAVE.store(true, Ordering::SeqCst);
        });
        let start = Instant::now();
        assert!(unregister(&hub.object, token, u64::MAX), "waits for it");
        assert!(start.elapsed() >= Duration::from_millis(40));
        assert_eq!(FROM_INSIDE.load(Ordering::SeqCst), 1);
        poller.join().unwrap();
        leave.join().unwrap();
    }

    #[test]
    fn devices_are_found_by_id_and_rumble_reaches_the_host() {
        let (hub, host) = fake();
        host.lock().unwrap().pads[2] = Some(PadState::default());
        hub.poll();
        let device = &hub.devices[2] as *const Device;
        let info = slot::<extern "system" fn(*const Device) -> *const u8, _>(device, 0x18);
        // SAFETY: the info has the id at +0x20.
        let id = unsafe { *(info(device).add(0x20) as *const [u8; 32]) };
        assert_ne!(id, [0; 32]);

        type Find = extern "system" fn(This, *const [u8; 32], Out) -> HRESULT;
        let find = slot::<Find, _>(&hub.object, 0x80);
        let mut out = std::ptr::null();
        assert_eq!(find(&hub.object, &id, &mut out), S_OK);
        assert_eq!(out, device.cast());
        assert_eq!(find(&hub.object, &[1; 32], &mut out), DEVICE_NOT_FOUND);
        assert!(out.is_null());

        type Rumble = extern "system" fn(*const Device, *const [f32; 4]);
        let rumble = slot::<Rumble, _>(device, 0x50);
        rumble(device, &[0.5, 1.0, 1.0, 1.0]);
        rumble(&hub.devices[FALLBACK], &[1.0; 4]);
        rumble(device, std::ptr::null());
        assert_eq!(host.lock().unwrap().rumble, [(2, 32767, 65535), (2, 0, 0)]);
    }

    #[test]
    fn the_pc_layout_maps_keys_and_mouse_buttons_to_the_pad() {
        let c = Controls::default();
        let none = MouseState::default();
        let press = |keys: &[u8]| fallback_for(&keys.iter().map(|&vk| key(vk)).collect::<Vec<_>>(), &none, &c);
        // Each default alone, the game's own pad layout on foot.
        for (vk, buttons) in [
            (0x20, A),           // Space: jump
            (0x0D, A),           // Enter: confirm in menus
            (b'C', B),           // C: crouch
            (0xA2, B),           // Left Ctrl: crouch
            (0x08, B),           // Backspace: back in menus
            (b'R', X),           // R: melee
            (b'E', Y),           // E: interact
            (b'F', Y),           // F: enter a vehicle
            (0x09, LEFT_SHOULDER),  // Tab: holster
            (b'Q', RIGHT_SHOULDER), // Q: cover
            (0xA0, LEFT_STICK),     // Left Shift: run
            (b'V', RIGHT_STICK),    // V: look behind
            (b'M', VIEW),           // M: map
            (0x1B, MENU),           // Esc: pause
            (0x26, UP),
            (0x28, DOWN),
            (0x25, LEFT),
            (0x27, RIGHT),
        ] {
            assert_eq!(press(&[vk]), PadState { buttons, ..Default::default() }, "{vk:#x}");
        }
        // Old keys of the stand-in press nothing now.
        for vk in [b'X', b'Y', b'Z', b'H', 0xA1, 0xA3, 0x71, 0x72] {
            assert_eq!(press(&[vk]), PadState::default(), "{vk:#x}");
        }
        // Sticks: opposite keys cancel, diagonals stay within the stick.
        let p = press(b"WDJ");
        assert_eq!((p.left_x, p.left_y, p.right_x, p.right_y), (1.0, 1.0, -1.0, 0.0));
        let p = press(b"WSI");
        assert_eq!((p.left_y, p.right_y), (0.0, 1.0));
        // Mouse buttons: right aims (LT), left shoots (RT), middle looks behind.
        let mouse = MouseState { right_x: 0.5, right_y: -0.25, buttons: [true, true, true, false, false], ..Default::default() };
        let p = fallback_for(&[key(b'L')], &mouse, &c);
        assert_eq!(
            p,
            PadState {
                buttons: RIGHT_STICK,
                left_trigger: 1.0,
                right_trigger: 1.0,
                // The L key's look is pushed further than the mouse's.
                right_x: 1.0,
                right_y: -0.25,
                ..Default::default()
            }
        );

        // Bindings from a file: a generic Shift is either one, a key can
        // press a trigger, and a mouse button a pad button.
        let (mine, warnings) = Controls::parse("a=Shift\nlt=Z\nview=Mouse4\nb=\n");
        assert!(warnings.is_empty(), "{warnings:?}");
        let pressed = |keys: &[u8], mouse: &MouseState| {
            fallback_for(&keys.iter().map(|&vk| key(vk)).collect::<Vec<_>>(), mouse, &mine)
        };
        assert_eq!(pressed(&[0xA1], &none).buttons, A);
        // (Left Shift is still Run too: a file may bind a key twice.)
        assert_eq!(pressed(&[0xA0], &none).buttons, A | LEFT_STICK);
        assert_eq!(pressed(&[0x20], &none).buttons, 0, "Space is no longer A");
        assert_eq!(pressed(&[b'C', 0x08], &none).buttons, 0, "B is unbound");
        assert_eq!(pressed(b"Z", &none).left_trigger, 1.0);
        let back = MouseState { buttons: [false, false, false, true, false], ..Default::default() };
        assert_eq!(pressed(&[], &back).buttons, VIEW);
        // The forward button is cover (RB) by default.
        let forward = MouseState { buttons: [false, false, false, false, true], ..Default::default() };
        assert_eq!(fallback_for(&[], &forward, &c).buttons, RIGHT_SHOULDER);

        // The mouse merges into the one pad beside the keyboard.
        let (hub, host) = fake_with(true);
        {
            let mut h = host.lock().unwrap();
            h.keys = vec![key(b'W')];
            h.mouse = MouseState { right_x: 0.75, right_y: -0.25, buttons: [true, false, true, false, false], ..Default::default() };
        }
        hub.poll();
        let r = current(hub, GAMEPAD_KIND, FALLBACK).unwrap();
        let got = pad(r);
        assert_eq!(got.buttons, RIGHT_STICK);
        assert_eq!(
            (got.left_y, got.left_trigger, got.right_trigger, got.right_x, got.right_y),
            (1.0, 0.0, 1.0, 0.75, -0.25)
        );
        release(r);
    }

    #[test]
    fn mouse_look_is_smoothed_and_mouse_buttons_count_from_their_press() {
        let mut look = MouseLook::default();
        let (rx, ry) = look.step(20, -10, POLL, 1.0, false);
        assert!(
            (0.3..=1.0).contains(&rx),
            "mouse right should push +right_x, got {rx}"
        );
        assert!(
            (0.15..=1.0).contains(&ry),
            "mouse up (-dy) should push +right_y, got {ry}"
        );
        // Inverted Y flips the vertical axis.
        look.reset();
        let (_, ry_inv) = look.step(0, -10, POLL, 1.0, true);
        assert!(ry_inv < -0.15, "invert_y should flip right_y, got {ry_inv}");
        // Sensitivity scales the push.
        look.reset();
        let (slow, _) = look.step(4, 0, POLL, 1.0, false);
        look.reset();
        let (fast, _) = look.step(4, 0, POLL, 2.0, false);
        assert!((fast - 2.0 * slow).abs() < 1e-6, "{slow} {fast}");
        // Decays back to zero when the mouse stops moving.
        for _ in 0..40 {
            look.step(0, 0, POLL, 1.0, false);
        }
        assert_eq!(look.step(0, 0, POLL, 1.0, false), (0.0, 0.0));
        // Low-sensitivity 1-pixel movement is not swallowed by the rest deadzone.
        let (fine_x, _) = look.step(1, 0, POLL, 0.3, false);
        assert!(
            fine_x > 0.0,
            "1px low-sens motion should stay non-zero, got {fine_x}"
        );

        // Dragging a held button from outside (chrome / another app) into the
        // client area, or the click that gives mouse look the cursor (not
        // eligible), presses nothing until released and pressed fresh.
        let l = |left: bool, middle: bool| [left, false, middle, false, false];
        let mut buttons = MouseButtons::default();
        assert_eq!(buttons.update(l(true, false), true), [false; 5]);
        assert_eq!(buttons.update(l(true, false), true), [false; 5]);
        assert_eq!(buttons.update(l(false, false), true), [false; 5]);
        assert_eq!(buttons.update(l(true, false), false), [false; 5]);
        assert_eq!(buttons.update(l(true, false), true), [false; 5]);
        assert_eq!(buttons.update(l(false, false), true), [false; 5]);
        assert_eq!(buttons.update(l(true, true), true), l(true, true));
        assert_eq!(buttons.update(l(true, true), false), l(true, true));
        assert_eq!(buttons.update(l(false, false), false), [false; 5]);
    }

    #[test]
    fn mouse_look_takes_the_cursor_on_a_click_and_gives_it_back() {
        const NONE: [bool; 5] = [false; 5];
        const LEFT: [bool; 5] = [true, false, false, false, false];
        const RIGHT: [bool; 5] = [false, true, false, false, false];
        let at = |down: [bool; 5]| GrabInput { active: true, in_client: true, mouse_look: true, down, ..Default::default() };
        let c = Controls::default();
        let pad = |buttons: [bool; 5]| fallback_for(&[], &MouseState { buttons, ..Default::default() }, &c);
        let mut g = MouseGrab::default();

        // Moving about and holding a button from before presses nothing.
        assert_eq!(g.step(&at(NONE)), (Grab::Kept, NONE));
        assert_eq!(g.step(&GrabInput { in_client: false, ..at(LEFT) }), (Grab::Kept, NONE), "a click outside");
        assert_eq!(g.step(&at(LEFT)), (Grab::Kept, NONE), "held from outside");
        assert!(!g.locked);
        assert_eq!(g.step(&at(NONE)), (Grab::Kept, NONE));

        // The click that takes the cursor shoots not, nor while it is held.
        let (grab, buttons) = g.step(&at(LEFT));
        assert_eq!((grab, buttons), (Grab::Taken, NONE));
        assert_eq!(pad(buttons), PadState::default());
        assert_eq!(g.step(&at(LEFT)), (Grab::Kept, NONE));
        assert_eq!(g.step(&at(NONE)), (Grab::Kept, NONE));
        // Now a click shoots (RT) and the right button aims (LT).
        let (_, buttons) = g.step(&at(LEFT));
        assert_eq!(pad(buttons), PadState { right_trigger: 1.0, ..Default::default() });
        let (_, buttons) = g.step(&at([true, true, false, false, false]));
        assert_eq!(pad(buttons), PadState { left_trigger: 1.0, right_trigger: 1.0, ..Default::default() });
        // Leaving the client area while held keeps the press (the cursor is
        // kept in the window anyway).
        assert_eq!(g.step(&GrabInput { in_client: false, ..at(LEFT) }).1, LEFT);

        // Esc (or a key bound to Menu) gives the cursor back and lets go of
        // the buttons; a click with it held takes nothing.
        assert_eq!(g.step(&GrabInput { menu: true, ..at(LEFT) }), (Grab::Released("menu key"), NONE));
        assert!(!g.locked);
        assert_eq!(g.step(&GrabInput { menu: true, ..at(NONE) }), (Grab::Kept, NONE));
        assert_eq!(g.step(&GrabInput { menu: true, ..at(RIGHT) }), (Grab::Kept, NONE));
        assert_eq!(g.step(&at(NONE)), (Grab::Kept, NONE));

        // Click again to go on; the right button takes it too.
        assert_eq!(g.step(&at(RIGHT)), (Grab::Taken, NONE));
        assert_eq!(g.step(&at(NONE)), (Grab::Kept, NONE));
        // Another window in front (Alt-Tab): let go, and nothing pressed.
        assert_eq!(g.step(&GrabInput { lost: Some("focus lost"), ..at(LEFT) }), (Grab::Released("focus lost"), NONE));
        // Back in front with the button still held: no new click, not taken.
        assert_eq!(g.step(&at(LEFT)), (Grab::Kept, NONE));
        assert!(!g.locked);
        assert_eq!(g.step(&at(NONE)), (Grab::Kept, NONE));
        assert_eq!(g.step(&at(LEFT)), (Grab::Taken, NONE));

        // The overlay's menu (F1) has the input: let go; a click in its menu
        // takes nothing.
        let overlay = |down| GrabInput { active: false, ..at(down) };
        assert_eq!(g.step(&overlay(NONE)), (Grab::Released("stand-in inactive"), NONE));
        assert_eq!(g.step(&overlay(LEFT)), (Grab::Kept, NONE));
        assert!(!g.locked);
        // When it closes, a click in the window takes the cursor again.
        assert_eq!(g.step(&at(NONE)), (Grab::Kept, NONE));
        assert_eq!(g.step(&at(LEFT)), (Grab::Taken, NONE));

        // The back and forward buttons take nothing (they may be bound).
        let mut g = MouseGrab::default();
        g.step(&at(NONE));
        assert_eq!(g.step(&at([false, false, false, true, false])), (Grab::Kept, NONE));

        // `mouse_look=0`: never taken; buttons count from presses in the
        // client area, the first click too.
        let off = |down| GrabInput { mouse_look: false, ..at(down) };
        let mut g = MouseGrab::default();
        assert_eq!(g.step(&off(NONE)), (Grab::Kept, NONE));
        assert_eq!(g.step(&off(LEFT)), (Grab::Kept, LEFT));
        assert!(!g.locked);
        assert_eq!(g.step(&off(NONE)), (Grab::Kept, NONE));
        assert_eq!(g.step(&GrabInput { in_client: false, ..off(LEFT) }), (Grab::Kept, NONE));
    }

    /// A recording from before the controls could be changed: replayed with
    /// nobody at the keyboard it gives the title exactly its pad states (the
    /// stand-in at rest adds nothing, whatever the controls), so recording
    /// the replay writes the same lines.
    #[test]
    fn a_recording_replays_by_its_pad_states_whatever_the_controls() {
        use script::{Driver, Playback, Recorder, SharedBuf, Signals};
        let recording = "# victory input recording 1: phase ms buttons lt rt lx ly rx ry\n\
            menu 0 - 0 0 0 0 0 0\n\
            menu 400 A 0 0 0 0 0 0\n\
            menu 800 - 0 0 0 0 0 0\n\
            menu 1200 MENU+VIEW 0 0 0 0 0 0\n\
            menu 1600 - 0.5 1 0 0 0 0\n\
            menu 2000 - 0 0 0 0 0 0\n\
            play 0 B+X+Y+LB+RB+L3+R3 0 0 0 1 0 0\n\
            play 200 UP+DOWN+LEFT+RIGHT 1 1 -1 0.25 0.75 -0.5\n\
            play 400 - 0 0 0 0 0 0\n\
            play 1000 A 0 0 0.123 -0.456 0 0\n\
            play 1200 - 0 0 0 0 0 0\n";
        let timeline = script::parse_recording(recording).unwrap();
        let buf = SharedBuf::default();
        let clock = Arc::new(Mutex::new(Signals::default()));
        let recorder = Recorder::new(Box::new(buf.clone())).unwrap();
        let driver = Driver::new(signals(&clock), 1000, vec![Playback::new("test", timeline)], None, Some(recorder));
        let given = scripted_run(driver, &clock, |_, _| {});
        assert!(given.iter().any(|p| p.buttons == UP | DOWN | LEFT | RIGHT));
        assert_eq!(buf.text(), recording);

        // The stand-in at rest is no input by any controls.
        let (mine, _) = Controls::parse("a=\nrt=Space\nlt=Mouse1\nmove_up=Up\nlook_left=W\nmouse_look=0\n");
        let empty = Controls { keys: vec![Vec::new(); controls::BINDINGS.len()], ..Controls::default() };
        for c in [Controls::default(), mine, empty] {
            assert_eq!(fallback_for(&[], &MouseState::default(), &c), PadState::default());
        }
    }

    #[test]
    fn physical_controller_takeover_disarms_mouse_pad_when_not_one_pad() {
        let (hub, host) = fake_with(false);
        host.lock().unwrap().pads[0] = Some(PadState {
            buttons: A,
            ..Default::default()
        });
        hub.poll();
        assert_eq!(host.lock().unwrap().mouse_active_log.last(), Some(&false));

        host.lock().unwrap().pads[0] = None;
        hub.poll();
        assert_eq!(host.lock().unwrap().mouse_active_log.last(), Some(&true));
    }

    /// F2 takes the cursor without a click and gives it back; Esc still
    /// frees it; the buttons held when F2 takes it press nothing until
    /// pressed again; with `mouse_look=0` F2 still takes it.
    #[test]
    fn f2_takes_and_frees_the_cursor() {
        const NONE: [bool; 5] = [false; 5];
        const LEFT: [bool; 5] = [true, false, false, false, false];
        let at = |down: [bool; 5], toggle: bool| GrabInput {
            active: true,
            in_client: false,
            mouse_look: true,
            toggle,
            down,
            ..Default::default()
        };
        let mut g = MouseGrab::default();
        assert_eq!(g.step(&at(NONE, false)), (Grab::Kept, NONE));
        // The cursor outside the window: F2 takes it all the same.
        assert_eq!(g.step(&at(LEFT, true)), (Grab::Taken, NONE));
        assert_eq!(g.step(&at(LEFT, false)), (Grab::Kept, NONE), "held from before F2");
        assert_eq!(g.step(&at(NONE, false)), (Grab::Kept, NONE));
        assert_eq!(g.step(&at(LEFT, false)), (Grab::Kept, LEFT), "a new press shoots");
        assert_eq!(g.step(&at(LEFT, true)), (Grab::Released("F2"), NONE));
        assert!(!g.locked);
        // Esc held: F2 takes nothing.
        assert_eq!(g.step(&GrabInput { menu: true, ..at(NONE, true) }), (Grab::Kept, NONE));
        assert_eq!(g.step(&at(NONE, true)), (Grab::Taken, NONE));
        assert_eq!(g.step(&GrabInput { menu: true, ..at(NONE, false) }), (Grab::Released("menu key"), NONE));
        // Focus lost wins over F2.
        assert_eq!(g.step(&at(NONE, true)), (Grab::Taken, NONE));
        assert_eq!(g.step(&GrabInput { lost: Some("focus lost"), ..at(NONE, true) }), (Grab::Released("focus lost"), NONE));
        assert_eq!(g.step(&GrabInput { lost: Some("focus lost"), ..at(NONE, true) }), (Grab::Kept, NONE));
        // The overlay's menu has the input: F2 takes nothing.
        assert_eq!(g.step(&GrabInput { active: false, ..at(NONE, true) }), (Grab::Kept, NONE));
        assert!(!g.locked);
        // `mouse_look=0`: a click takes nothing, F2 does, F2 frees.
        let mut g = MouseGrab::default();
        let off = |down, toggle| GrabInput { mouse_look: false, in_client: true, ..at(down, toggle) };
        g.step(&off(NONE, false));
        assert_eq!(g.step(&off(LEFT, false)), (Grab::Kept, LEFT));
        assert_eq!(g.step(&off(NONE, true)), (Grab::Taken, NONE));
        assert_eq!(g.step(&off(LEFT, false)), (Grab::Kept, LEFT));
        assert_eq!(g.step(&off(NONE, true)), (Grab::Released("F2"), NONE));
    }

    /// A flick faster than the stick turns it full for longer instead of
    /// being cut; the turn (the stick over time) follows how far the mouse
    /// went whether the poll comes every 8 ms or every 20 ms.
    #[test]
    fn mouse_look_turns_by_how_far_the_mouse_went() {
        let turn = |moves: &[i32], every: Duration, steps: usize| {
            let mut look = MouseLook::default();
            let mut total = 0.0f32;
            let mut most = 0.0f32;
            for i in 0..steps {
                let dx = moves.get(i).copied().unwrap_or(0);
                let (x, _) = look.step(dx, 0, every, 1.0, false);
                total += x * every.as_secs_f32();
                most = most.max(x);
            }
            (total, most)
        };
        // 40 counts over 4 polls of 8 ms, or 2 of 16 ms: the same turn.
        let (a, _) = turn(&[10, 10, 10, 10], Duration::from_millis(8), 200);
        let (b, _) = turn(&[20, 20], Duration::from_millis(16), 100);
        assert!((a - b).abs() / a < 0.08, "{a} {b}");
        // Twice the counts, twice the turn while the stick is not full.
        let (c, _) = turn(&[20, 20, 20, 20], Duration::from_millis(8), 200);
        assert!((c / a - 2.0).abs() < 0.05, "{a} {c}");
        // A flick of 400 counts in one poll: full for a while, and the turn
        // is still what the counts are worth (none cut off at the end).
        let (d, most) = turn(&[400], Duration::from_millis(8), 400);
        assert_eq!(most, 1.0);
        let worth = 400.0 * MouseLook::BASE_SENS * MouseLook::HALF_LIFE_SECS / std::f32::consts::LN_2;
        assert!((d - worth).abs() / worth < 0.08, "{d} {worth}");
        // And it comes to rest.
        let mut look = MouseLook::default();
        look.step(400, 300, POLL, 1.0, false);
        for _ in 0..200 {
            look.step(0, 0, POLL, 1.0, false);
        }
        assert_eq!(look.step(0, 0, POLL, 1.0, false), (0.0, 0.0));
    }

    #[test]
    fn mouse_look_is_lifted_past_the_dead_zone() {
        assert_eq!(lift(0.0, 0.0, 0.24), (0.0, 0.0));
        let (x, y) = lift(0.01, 0.0, 0.24);
        assert!((x - 0.2476).abs() < 1e-3 && y == 0.0, "{x}");
        let (x, y) = lift(0.0, -1.0, 0.24);
        assert!((x, (y + 1.0).abs() < 1e-6) == (0.0, true), "{y}");
        // The direction is kept.
        let (x, y) = lift(0.3, 0.4, 0.24);
        assert!((x / y - 0.75).abs() < 1e-5 && (x.hypot(y) - (0.24 + 0.76 * 0.5)).abs() < 1e-5);
        assert_eq!(lift(0.3, 0.4, 0.0), (0.3, 0.4));
    }

    #[test]
    fn wheel_notches_are_presses_of_their_own() {
        let t0 = Instant::now();
        let ms = |m: u64| t0 + Duration::from_millis(m);
        let mut w = WheelPulses::default();
        assert_eq!(w.step(ms(0)), [false; 2]);
        // Two notches down, one up: down, gap, down, gap, up.
        w.add(-240);
        w.add(120);
        assert_eq!(w.step(ms(0)), [false, true]);
        assert_eq!(w.step(ms(69)), [false, true]);
        assert_eq!(w.step(ms(70)), [false; 2]);
        assert_eq!(w.step(ms(109)), [false; 2]);
        assert_eq!(w.step(ms(110)), [false, true]);
        assert_eq!(w.step(ms(180)), [false; 2]);
        assert_eq!(w.step(ms(220)), [true, false]);
        assert_eq!(w.step(ms(290)), [false; 2]);
        assert_eq!(w.step(ms(1000)), [false; 2]);
        // A high resolution wheel: parts add up to a notch; turning back
        // drops the part.
        w.add(60);
        assert_eq!(w.step(ms(2000)), [false; 2]);
        w.add(60);
        assert_eq!(w.step(ms(2001)), [true, false]);
        w.add(100);
        w.add(-100);
        assert_eq!(w.step(ms(3000)), [false; 2]);
        // At most 16 wait.
        w.add(120 * 40);
        let mut presses = 0;
        let mut was = false;
        for m in (4000..12000).step_by(5) {
            let up = w.step(ms(m))[0];
            presses += usize::from(up && !was);
            was = up;
        }
        assert_eq!(presses, WheelPulses::MOST);
        // A notch presses the keys bound to the wheel: LB by default.
        let c = Controls::default();
        let mouse = MouseState { wheel: [true, false], ..Default::default() };
        assert_eq!(fallback_for(&[], &mouse, &c).buttons, LEFT_SHOULDER);
        let mouse = MouseState { wheel: [false, true], ..Default::default() };
        assert_eq!(fallback_for(&[], &mouse, &c).buttons, LEFT_SHOULDER);
        let (mine, _) = Controls::parse("lb=Tab\nup=WheelUp\ndown=WheelDown\n");
        assert_eq!(fallback_for(&[], &MouseState { wheel: [true, false], ..Default::default() }, &mine).buttons, UP);
        assert_eq!(fallback_for(&[], &MouseState { wheel: [false, true], ..Default::default() }, &mine).buttons, DOWN);
    }

    /// Alt+Tab back with Tab still down, or Esc closing the overlay's menu:
    /// those keys press nothing until let go; keys pressed after count.
    #[test]
    fn keys_held_across_focus_count_once_pressed_again() {
        let mut g = KeyGate::default();
        assert_eq!(g.pass(true, vec![b'W']), Vec::<u8>::new(), "held at the start");
        assert_eq!(g.pass(true, vec![]), Vec::<u8>::new());
        assert_eq!(g.pass(true, vec![b'W']), vec![b'W']);
        // Another window in front: nothing held.
        assert_eq!(g.pass(false, vec![b'W', 0x09]), Vec::<u8>::new());
        // Back with Alt+Tab: Tab (LB) and the W held all along press nothing.
        assert_eq!(g.pass(true, vec![b'W', 0x09, 0xA4]), Vec::<u8>::new());
        assert_eq!(g.pass(true, vec![b'W', 0x09, b'D']), vec![b'D']);
        assert_eq!(g.pass(true, vec![b'W', b'D']), vec![b'D']);
        assert_eq!(g.pass(true, vec![b'D']), vec![b'D']);
        assert_eq!(g.pass(true, vec![b'D', 0x09, b'W']), vec![b'D', 0x09, b'W']);
    }
}
