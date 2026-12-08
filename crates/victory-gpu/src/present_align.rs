//! `VICTORY_PRESENT_ALIGN=1` (off by default; `0` or unset: presents as
//! before, byte for byte): pictures land evenly on the screen when our frame
//! interval (`VICTORY_FRAME_INTERVAL_MS`, the launcher's cap) is a whole
//! number N of the display's refreshes (33.333 ms at 60 Hz: 2; 50 ms: 3;
//! 16.667 ms: 1).
//!
//! Why: with the cap the frame times are even, but every present went out
//! at sync interval 0 and was shown at the first refresh after it was done.
//! The cap is a timer of ours, not tied to the display; at 60.00 Hz its
//! 33.333 ms sit on the display's 33.333 ms with no drift to speak of, so a
//! scene whose presents happened to be done near a refresh had them land on
//! either side of it by a fraction of a millisecond: a picture up 3
//! refreshes (50 ms) and the next 1 (17 ms), 7 to 17 % of pictures in the
//! club and Chapter 3 (the opening, done away from a refresh, 99 % at 33 ms).
//!
//! How (three parts):
//! - A pacer on our presenting thread lets each present go only after the
//!   refresh before its slot: the previous picture went up at refresh S
//!   (the swap chain's frame statistics, read before each present; the
//!   refresh it was let go for while the statistics do not show it yet), so
//!   this one is let go once refresh S + N - 1 has passed (0.5 ms after it,
//!   on the refresh grid of the statistics' last sync refresh and the period
//!   measured) and goes up at S + N, N refreshes after the one before. A
//!   frame done later than that goes at once and up at the first refresh
//!   after it: the picture before stays one refresh more, once (50 ms), and
//!   the next one is held to N after the late one (33 ms, not 17). The
//!   present itself is as before (sync interval 0).
//!   While the statistics do not show the picture before yet, the refresh
//!   it was let go for stands in for it; if they still do not show it a
//!   refresh after that (0.15 refresh of their lag allowed), it is late (the
//!   card finished it after its slot) and the present is held a refresh
//!   more, once: in run pace-club-c30-on (paceP5, without this) such late
//!   pictures were up 1 refresh after 3, 11 % of them, as many as without
//!   the switch (paceP6: none). The statistics' present count may run
//!   ahead of ours (FidelityFX's swap chain counts presents of its own);
//!   the offset is learnt from the last 32 presents (the largest
//!   difference), and should most holds in a 5 s window still not see the
//!   picture before, the wait for it is switched off (said): run
//!   pace-ch3-c30-on7 (paceP6, before the offset was learnt) held every
//!   present 78 ms and made 10 fps.
//!   First tried (build paceP1): `Present` at sync interval N. It did not
//!   hold: run pace-ch3-c30-on2 still had pictures up 1 refresh beside ones
//!   up 3 (43 and 44 in one 5 s window); the windowed, composed swap chain
//!   through FidelityFX's frame generation proxy (the presenter's swap chain
//!   in every run with the PC upscaler) does not keep a picture up N.
//!   With frame generation asked for at the start (`VICTORY_FSR_FRAMEGEN`)
//!   the switch is off (said once): FFX's own thread paces the real and the
//!   generated pictures. A present with a generated frame (generation
//!   switched on in the menu) is not held. With `VICTORY_TEARING` (a present
//!   shown at once, not at a refresh) it is off too.
//! - The frame clock (`crate::frame`) is locked to N refreshes of the
//!   output the swap chain is on, longer by a hair
//!   (`VICTORY_PRESENT_ALIGN_SLACK`, percent, 0.1 by default): a clock even
//!   a little faster than the display would have frames come earlier and
//!   earlier against their refreshes and the pacer hold each longer, up to
//!   a whole frame; a little slower, frames come later against the
//!   refreshes by the slack each frame until one misses its refresh, is up
//!   one refresh more (one 50 ms picture), and the next ones come a whole
//!   refresh before theirs again: with 0.1 % at N = 2 one late picture in
//!   about 500 (17 s), the time from a present to its refresh about the same
//!   on average as before (half a refresh plus the card's and the
//!   compositor's part). The refresh period starts at the output's mode
//!   (`EnumDisplaySettingsW`, whole Hz) and is measured from the swap
//!   chain's frame statistics (the sync refreshes over their performance
//!   counter times) after 60 refreshes and every 5 s; a measured rate that
//!   makes the interval no whole number of refreshes (the window on another
//!   screen) pauses it.
//! - A backlog is not drained by a slower clock (paceP3 and paceP4 ran it
//!   1 % slow while the last 16 pictures each waited more than 1.25
//!   refreshes from `Present` to the screen; with the pacer that is the
//!   usual wait, a present goes just after the refresh before its slot, so
//!   in run pace-ch3-c30-on5 it stayed on and the run made 29.7 fps): the
//!   clock moves back instead (below).
//! - The clock follows the display at once (run pace-ch3-c30-on3: while the
//!   scene loaded, pictures went up later than their slots and the next
//!   presents were held 26 ms each, 42 ms from `Present` to the screen):
//!   a present the pacer would hold more than 1.25 refreshes past its
//!   margin moves the frame clock's ticks back by whole refreshes, so it
//!   would wait 0.25 to 1.25 (`crate::frame::follow_display`); not again
//!   for the next 3 presents (their frames may be begun already). A late
//!   present does not move it: the next comes with its usual lead.
//!
//! Not on: without our frame interval (the title's own 30 is left as it
//! is), with an interval that is not 1 to 4 whole refreshes within 5 % of
//! one (25 ms at 60 Hz: 1.5; 33.333 ms at 144 Hz: 4.8), or with frame
//! generation asked for; each said once at the start. A change of the
//! interval in the overlay's menu is followed (said). Read once.
//!
//! A line every 5 s: presents held for their refresh and let go at once,
//! the time held, the pictures up N refreshes, longer (late) and shorter by
//! the frame statistics, present to screen, the clock's moves
//! back, the time spent in
//! `Present`, the refresh rate measured and the clock's interval.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dxgi::*;

pub(crate) const SWITCH: &str = "VICTORY_PRESENT_ALIGN";

/// The most refreshes a picture is paced to.
const MOST: u32 = 4;

/// How far from a whole number of refreshes an interval may be (a share of
/// one refresh).
const WHOLE_WITHIN: f64 = 0.05;

/// The clock's interval over N refreshes, unless set (a share).
const SLACK: f64 = 0.001;

/// Refreshes of frame statistics before the measured period is used.
const MEASURED_AFTER: u64 = 60;

/// A measured period this much off the one in use (a share) replaces it.
const REFINE_AT: f64 = 2e-5;

/// A line every this long.
const EVERY: Duration = Duration::from_secs(5);

/// Presents whose call time is kept (their number as the statistics count).
const CALLED: usize = 16;

/// Moves of the statistics' counts larger than this are not read (the
/// window was hidden, the mode changed).
const GAP: u32 = 10_000;

/// A present is let go this long after the refresh before its slot.
const MARGIN: Duration = Duration::from_micros(500);

/// A present that waits more than this many refreshes past the margin is
/// behind a backlog (pictures went up later than the clock's ticks foresaw:
/// the card was slow, or the slow clock's lead ran out the other way): the
/// clock moves back whole refreshes, until it would wait [`PUSH_KEEP`] to
/// [`PUSH_AT`] refreshes.
const PUSH_AT: f64 = 1.25;
const PUSH_KEEP: f64 = 0.25;

/// After the clock moved back, presents not to move it again for (the title
/// can be that many frames ahead of the presenting thread: their ticks were
/// taken before the move).
const PUSH_AFTER: u32 = 3;

/// How long after a refresh the frame statistics may not tell of it yet
/// (refreshes).
const LAG: f64 = 0.15;

/// Rounds of holding a present for a picture before it that is late (the
/// first hold and one more refresh).
const ROUNDS: u32 = 2;

/// Readings whose present counts give the statistics' offset from ours.
const DIFFS: usize = 32;

/// Differences of present counts beyond this are not an offset (a reset).
const DIFF_MOST: i32 = 8;

/// Intervals this close are the same asked interval.
const SAME: Duration = Duration::from_micros(10);

/// Whether the switch is on (read once).
pub(crate) fn asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on(SWITCH))
}

/// `VICTORY_PRESENT_ALIGN_SLACK` (percent, 0 to 2; 0.1 by default) as a
/// share (read once).
fn slack() -> f64 {
    static SLACK_READ: OnceLock<f64> = OnceLock::new();
    *SLACK_READ.get_or_init(|| parse_slack(std::env::var("VICTORY_PRESENT_ALIGN_SLACK").ok().as_deref()))
}

/// `0.1` (percent) -> 0.001; unset, not a number or out of 0 to 2 -> the
/// default (said).
fn parse_slack(text: Option<&str>) -> f64 {
    let Some(text) = text else {
        return SLACK;
    };
    match text.trim().parse::<f64>().ok().filter(|p| p.is_finite() && (0.0..=2.0).contains(p)) {
        Some(percent) => percent / 100.0,
        None => {
            tracing::warn!(text, default_percent = SLACK * 100.0, "VICTORY_PRESENT_ALIGN_SLACK: expected percent from 0 to 2; the default kept");
            SLACK
        }
    }
}

/// How many refreshes of `refresh` a frame of `interval` is: N from 1 to 4
/// when it is within 5 % of a refresh of N whole ones; else the ratio
/// (`Err`), for the line that says why not.
pub(crate) fn refreshes_per_frame(interval: Duration, refresh: Duration) -> Result<u32, f64> {
    let (i, p) = (interval.as_secs_f64(), refresh.as_secs_f64());
    if p <= 0.0 || i <= 0.0 {
        return Err(0.0);
    }
    let ratio = i / p;
    let n = ratio.round();
    if (1.0..=f64::from(MOST)).contains(&n) && (ratio - n).abs() <= WHOLE_WITHIN {
        Ok(n as u32)
    } else {
        Err(ratio)
    }
}

/// The clock's interval for N refreshes of `refresh`: longer by `slack` (a
/// share), so the clock is never the faster of the two.
pub(crate) fn locked_interval(n: u32, refresh: Duration, slack: f64) -> Duration {
    refresh.mul_f64(f64::from(n) * (1.0 + slack))
}

/// What a picture up `refreshes` refreshes was, against N = `n` refreshes a picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Up {
    /// Up N: its successor came in time.
    OnTime,
    /// Up N and this many more: its successor was late.
    Late(u32),
    /// Up fewer than N by this many (the pacer should never let this happen).
    Short(u32),
}

pub(crate) fn judge(refreshes: u32, n: u32) -> Up {
    match refreshes.cmp(&n) {
        std::cmp::Ordering::Equal => Up::OnTime,
        std::cmp::Ordering::Greater => Up::Late(refreshes - n),
        std::cmp::Ordering::Less => Up::Short(n - refreshes),
    }
}

/// When the pacer lets a present go.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Release {
    /// Held until this time (refreshes from the anchor); `None`: at once.
    pub(crate) hold_until: Option<f64>,
    /// The refresh it goes up at, if its card work is done by then.
    pub(crate) up_at: i64,
    /// It comes after its slot: the picture before stays longer than N.
    pub(crate) late: bool,
    /// Whole refreshes the frame clock is ahead of the display (held more
    /// than [`PUSH_AT`] refreshes): it moves back by them.
    pub(crate) behind: u32,
}

/// The pacer's rule, in refreshes counted from the last sync refresh read
/// (refresh k at time k): the picture before went up at `prev_up` (or was
/// let go for it; `None`: none known), it is `now`; with N = `n` this one is
/// held until refresh `prev_up + n - 1` has passed by `margin` and goes up
/// at `prev_up + n`, or, later than that, goes at once and up at the next
/// refresh (late). A hold longer than N + 1 refreshes means the counts are
/// off: none. A late present leaves the clock as it is: the next one comes
/// with its usual lead before its slot.
pub(crate) fn release(prev_up: Option<i64>, n: u32, now: f64, margin: f64) -> Release {
    let passed = now.floor() as i64;
    let at_once = Release { hold_until: None, up_at: passed + 1, late: false, behind: 0 };
    let Some(prev) = prev_up else {
        return at_once;
    };
    let before = prev + i64::from(n) - 1;
    let until = before as f64 + margin;
    if now < until {
        if until - now > f64::from(n) + 1.0 {
            return at_once;
        }
        let lead = until - now - margin;
        let behind = if lead >= PUSH_AT { (lead - PUSH_KEEP).floor() as u32 } else { 0 };
        return Release { hold_until: Some(until), up_at: before + 1, late: false, behind };
    }
    Release { late: passed + 1 > prev + i64::from(n), ..at_once }
}

/// The refresh the picture before went up at, as far as the pacer can tell
/// at `now` (refreshes): the one the statistics show (`shown`), or while
/// they do not, the one it was let go for (`foreseen`) until a refresh after
/// it is [`LAG`] old (the statistics tell of it by then): later, the picture
/// was not up when due (the card finished it late) and goes up at the next
/// refresh at the earliest.
pub(crate) fn picture_before(foreseen: i64, shown: Option<i64>, now: f64) -> i64 {
    shown.unwrap_or_else(|| foreseen.max((now - LAG).floor() as i64 + 1))
}

/// How far the statistics' present count runs ahead of ours
/// (`GetLastPresentCount`): FidelityFX's swap chain, the presenter's, may
/// count presents of its own (run pace-ch3-c30-on7: never equal, so every
/// picture before was taken for late and every present held 78 ms). From
/// `diffs` (the statistics' count less the number of the picture before,
/// read before each present): the largest, as the picture before is mostly
/// shown by then and else one before it; 0 without any.
pub(crate) fn count_offset(diffs: &[i32]) -> i32 {
    diffs.iter().copied().max().unwrap_or(0)
}

/// The output the swap chain is on (its device name) and its refresh rate
/// as its mode has it (whole Hz); the window's monitor if the swap chain
/// does not say.
fn output_refresh(swap_chain: &IDXGISwapChain3, hwnd: HWND) -> Option<(String, u32)> {
    // SAFETY: plain queries of our swap chain and its output.
    let from_output = unsafe { swap_chain.GetContainingOutput() }
        .and_then(|output| unsafe { output.GetDesc() })
        .map(|desc| desc.DeviceName);
    let name: [u16; 32] = match from_output {
        Ok(name) => name,
        Err(e) => {
            use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFOEXW, MonitorFromWindow};
            tracing::info!(error = %e, "present alignment: the swap chain names no output; the window's monitor is taken");
            let mut info = MONITORINFOEXW::default();
            info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
            // SAFETY: a window of this process and a sized structure.
            let known = unsafe {
                let monitor = MonitorFromWindow(hwnd.0, MONITOR_DEFAULTTONEAREST);
                !monitor.is_null() && GetMonitorInfoW(monitor, (&raw mut info).cast()) != 0
            };
            if !known {
                return None;
            }
            info.szDevice
        }
    };
    use windows_sys::Win32::Graphics::Gdi::{DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW};
    let mut mode = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
    // SAFETY: a NUL-terminated device name of 32 characters and a sized structure.
    let got = unsafe { EnumDisplaySettingsW(name.as_ptr(), ENUM_CURRENT_SETTINGS, &mut mode) } != 0;
    let device = String::from_utf16_lossy(&name).trim_end_matches('\0').to_owned();
    // (0 and 1 stand for the hardware's default rate.)
    (got && mode.dmDisplayFrequency > 1).then_some((device, mode.dmDisplayFrequency))
}

/// The performance counter's ticks a second.
fn frequency() -> f64 {
    let mut ticks = 0;
    // SAFETY: a valid out pointer.
    unsafe { windows_sys::Win32::System::Performance::QueryPerformanceFrequency(&mut ticks) };
    ticks.max(1) as f64
}

/// What one line sums up.
struct Window {
    since: Instant,
    /// Presents held for their refresh, let go at once, not paced (frame
    /// generation's, the interval not whole, no statistics), and late by
    /// the pacer's rule; the time held.
    held: u32,
    at_once: u32,
    not_paced: u32,
    paced_late: u32,
    held_for: Duration,
    on_time: u32,
    late: u32,
    late_refreshes: u32,
    short: u32,
    /// Readings with more than one new picture (not judged).
    spread: u32,
    in_present: Duration,
    longest: Duration,
    /// Sync refreshes and their counter ticks (the refresh period).
    refreshes: u64,
    ticks: i64,
    /// Present to screen (refreshes): sum, most, pictures.
    wait_sum: f64,
    wait_most: f64,
    waited: u32,
    /// The clock moved back: times, refreshes.
    pushes: u32,
    pushed: u32,
    /// Holds made a refresh longer: the picture before was not up when due.
    before_late: u32,
}

impl Window {
    fn new() -> Self {
        Window {
            since: Instant::now(),
            held: 0,
            at_once: 0,
            not_paced: 0,
            paced_late: 0,
            held_for: Duration::ZERO,
            on_time: 0,
            late: 0,
            late_refreshes: 0,
            short: 0,
            spread: 0,
            in_present: Duration::ZERO,
            longest: Duration::ZERO,
            refreshes: 0,
            ticks: 0,
            wait_sum: 0.0,
            wait_most: 0.0,
            waited: 0,
            pushes: 0,
            pushed: 0,
            before_late: 0,
        }
    }
}

/// The presenter's alignment (one per swap chain, in `crate::host`'s
/// presenter, behind its lock).
pub(crate) struct Align {
    n: u32,
    /// Our interval as asked (`None`: switched off in the menu since).
    asked: Option<Duration>,
    /// The refresh period: the mode's, then measured.
    period: Duration,
    nominal_hz: u32,
    measured: bool,
    slack: f64,
    output: String,
    /// The clock's interval now.
    clock: Duration,
    /// Presents are paced (else not: the interval is not whole now).
    active: bool,
    /// The last reading's sync refresh and its counter time; its present
    /// count and the refresh that present went up at.
    sync: Option<(u32, i64)>,
    shown: Option<(u32, u32)>,
    /// The last present was paced; the refresh it was let go for (as the
    /// statistics count refreshes), then with its number: the picture
    /// before the next one.
    paced: bool,
    pending: Option<u32>,
    prev: Option<(u32, u32)>,
    /// The last presents' numbers and their `Present` call times (the
    /// performance counter), a ring.
    called: [(u32, i64); CALLED],
    called_next: usize,
    /// Paced presents before the clock may move back again.
    push_after: u32,
    /// Count differences read (a ring), and the offset from them.
    diffs: [i32; DIFFS],
    diffs_len: usize,
    diffs_next: usize,
    offset: i32,
    /// Holds wait for the picture before to be seen up (else, as at first,
    /// for the refresh it was let go for): off once most were not seen.
    confirm: bool,
    window: Window,
}

impl Align {
    /// For a new swap chain on `hwnd` (`tearing`: its presents are shown at
    /// once): `None` with the switch off (silent) or where it does not apply
    /// (said why).
    pub(crate) fn new(swap_chain: &IDXGISwapChain3, hwnd: HWND, tearing: bool) -> Option<Align> {
        if !asked() {
            return None;
        }
        if tearing {
            tracing::info!(
                "present alignment (VICTORY_PRESENT_ALIGN=1): off with tearing (VICTORY_TEARING): presents are shown as soon as they are made, not at a refresh; presents not paced, as before"
            );
            return None;
        }
        if crate::framegen::asked() {
            tracing::info!(
                "present alignment (VICTORY_PRESENT_ALIGN=1): off with frame generation (VICTORY_FSR_FRAMEGEN): FidelityFX's swap chain presents and paces the real and the generated pictures on its own thread; presents not paced, as before"
            );
            return None;
        }
        let Some(asked_interval) = crate::frame::base_interval() else {
            tracing::info!(
                "present alignment (VICTORY_PRESENT_ALIGN=1): no frame interval of ours (VICTORY_FRAME_INTERVAL_MS, the launcher's cap): off, presents as before"
            );
            return None;
        };
        let Some((output, hz)) = output_refresh(swap_chain, hwnd) else {
            tracing::warn!("present alignment (VICTORY_PRESENT_ALIGN=1): the refresh rate of the swap chain's output is not known: off, presents as before");
            return None;
        };
        let period = Duration::from_secs_f64(1.0 / f64::from(hz));
        let n = match refreshes_per_frame(asked_interval, period) {
            Ok(n) => n,
            Err(ratio) => {
                tracing::info!(
                    interval_ms = asked_interval.as_secs_f64() * 1e3,
                    hz,
                    %output,
                    refreshes = format_args!("{ratio:.3}"),
                    "present alignment (VICTORY_PRESENT_ALIGN=1): the frame interval is not a whole number (1 to 4) of the output's refreshes: off, presents as before"
                );
                return None;
            }
        };
        let slack = slack();
        let clock = locked_interval(n, period, slack);
        crate::frame::lock_to_display(asked_interval, Some(clock));
        tracing::info!(
            n,
            hz,
            %output,
            interval_ms = asked_interval.as_secs_f64() * 1e3,
            clock_ms = format_args!("{:.4}", clock.as_secs_f64() * 1e3),
            slack_percent = slack * 100.0,
            "present alignment (VICTORY_PRESENT_ALIGN=1): a pacer on the presenting thread lets each present go only after the refresh before its slot (N refreshes after the picture before went up, from the frame statistics; a late frame leaves the one before up one refresh more, once; presents at sync interval 0 as before), the frame clock locked to N refreshes of the swap chain's output plus the slack (the refresh period measured from the frame statistics after 60 refreshes and every 5 s); a line every 5 s"
        );
        Some(Align {
            n,
            asked: Some(asked_interval),
            period,
            nominal_hz: hz,
            measured: false,
            slack,
            output,
            clock,
            active: true,
            sync: None,
            shown: None,
            paced: false,
            pending: None,
            prev: None,
            called: [(0, 0); CALLED],
            called_next: 0,
            push_after: 0,
            diffs: [0; DIFFS],
            diffs_len: 0,
            diffs_next: 0,
            offset: 0,
            confirm: true,
            window: Window::new(),
        })
    }

    /// Before the host's `Present` (`generated`: frame generation made a
    /// frame before it, which FFX's thread paces): holds this thread until
    /// the present's slot (see the module's note). The present goes at sync
    /// interval 0, as before.
    pub(crate) fn before_present(&mut self, swap_chain: &IDXGISwapChain3, generated: bool) {
        self.follow_asked();
        // (Read here as well as after the present: right after a held
        // present the statistics have often not told of the picture before
        // yet, here they have.)
        let s = self.read(swap_chain);
        self.pending = None;
        self.paced = false;
        if generated || !self.active {
            self.window.not_paced += 1;
            return;
        }
        let Some(s) = s.filter(|s| s.SyncRefreshCount != 0 || s.SyncQPCTime != 0) else {
            self.window.not_paced += 1;
            return;
        };
        // Refreshes counted from the last sync refresh read.
        let anchor = s.SyncRefreshCount;
        let rel = |count: u32| i64::from(count.wrapping_sub(anchor) as i32);
        let near = |up: &i64| up.unsigned_abs() < u64::from(GAP);
        // The picture before: its number, the refresh it was let go for, and
        // the one it went up at once the statistics show it.
        let before = self.prev.map(|(number, up)| (number, rel(up))).filter(|(_, up)| near(up));
        if let Some((number, _)) = before {
            let diff = s.PresentCount.wrapping_sub(number) as i32;
            if diff.abs() <= DIFF_MOST {
                self.diffs[self.diffs_next] = diff;
                self.diffs_next = (self.diffs_next + 1) % DIFFS;
                self.diffs_len = (self.diffs_len + 1).min(DIFFS);
                self.offset = count_offset(&self.diffs[..self.diffs_len]);
            }
        }
        let (offset, confirm) = (self.offset as u32, self.confirm);
        let shown_in = |s: &DXGI_FRAME_STATISTICS| {
            before
                .and_then(|(number, _)| (s.PresentCount.wrapping_sub(offset) == number).then(|| rel(s.PresentRefreshCount)))
                .filter(near)
        };
        let mut shown = shown_in(&s);
        let refresh = self.period.as_secs_f64();
        let ticks = refresh * frequency();
        let margin = MARGIN.as_secs_f64() / refresh;
        let now = || (crate::shown::counter_now() - s.SyncQPCTime) as f64 / ticks;
        let mut held = Duration::ZERO;
        let mut first: Option<Release> = None;
        let mut rounds = 0;
        let r = loop {
            let at = now();
            let prev_up = before.map(|(_, foreseen)| if confirm { picture_before(foreseen, shown, at) } else { shown.unwrap_or(foreseen) });
            let r = release(prev_up, self.n, at, margin);
            first.get_or_insert(r);
            let Some(until) = r.hold_until else {
                break r;
            };
            let hold = Duration::from_secs_f64((until - at).max(0.0) * refresh);
            std::thread::sleep(hold);
            held += hold;
            rounds += 1;
            // Let go once the picture before is seen up, or after the last
            // round; else (not up when due, or not known yet) read again.
            if !confirm || shown.is_some() || before.is_none() || rounds >= ROUNDS {
                break r;
            }
            let mut again = DXGI_FRAME_STATISTICS::default();
            // SAFETY: a plain query of our swap chain.
            if unsafe { swap_chain.GetFrameStatistics(&mut again) }.is_err() {
                break r;
            }
            shown = shown_in(&again);
            if shown.is_none() {
                self.window.before_late += 1;
            }
        };
        let first = first.unwrap_or(r);
        let w = &mut self.window;
        if held > Duration::ZERO {
            w.held += 1;
            w.held_for += held;
        } else {
            w.at_once += 1;
        }
        w.paced_late += u32::from(r.late);
        if self.push_after > 0 {
            self.push_after -= 1;
        } else if first.behind > 0 {
            crate::frame::follow_display(self.period * first.behind);
            w.pushes += 1;
            w.pushed += first.behind;
            self.push_after = PUSH_AFTER;
        }
        self.pending = Some(anchor.wrapping_add(r.up_at as u32));
        self.paced = true;
    }

    /// Our interval changed in the overlay's menu: aligned again for it, or
    /// not (said).
    fn follow_asked(&mut self) {
        let now = crate::frame::base_interval();
        let same = match (now, self.asked) {
            (Some(a), Some(b)) => a.abs_diff(b) <= SAME,
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        if let Some(old) = self.asked {
            crate::frame::lock_to_display(old, None);
        }
        self.asked = now;
        if now.is_none() {
            self.active = false;
            tracing::info!("present alignment (VICTORY_PRESENT_ALIGN=1): the frame interval of ours was switched off (the menu): presents not paced until one is set");
            return;
        }
        self.apply("the frame interval changed (the menu)");
    }

    /// Locks the clock for the interval asked at the period in use, or
    /// pauses (the interval not whole); said when that changes.
    fn apply(&mut self, why: &str) {
        let Some(asked) = self.asked else {
            return;
        };
        match refreshes_per_frame(asked, self.period) {
            Ok(n) => {
                let clock = locked_interval(n, self.period, self.slack);
                crate::frame::lock_to_display(asked, Some(clock));
                let changed = !self.active || n != self.n;
                (self.n, self.active, self.clock) = (n, true, clock);
                if changed {
                    tracing::info!(
                        why,
                        n,
                        interval_ms = asked.as_secs_f64() * 1e3,
                        clock_ms = format_args!("{:.4}", clock.as_secs_f64() * 1e3),
                        "present alignment (VICTORY_PRESENT_ALIGN=1): presents paced to N refreshes, the frame clock locked"
                    );
                }
            }
            Err(ratio) => {
                crate::frame::lock_to_display(asked, None);
                if self.active {
                    tracing::info!(
                        why,
                        interval_ms = asked.as_secs_f64() * 1e3,
                        refresh_ms = self.period.as_secs_f64() * 1e3,
                        refreshes = format_args!("{ratio:.3}"),
                        "present alignment (VICTORY_PRESENT_ALIGN=1): the frame interval is not a whole number (1 to 4) of the refreshes now: paused, presents not paced and the clock at the interval asked"
                    );
                }
                self.active = false;
            }
        }
    }

    /// After the host's `Present` (called at `called_at`, the performance
    /// counter; `took` in it; `presented`: it said so).
    pub(crate) fn after_present(&mut self, swap_chain: &IDXGISwapChain3, called_at: i64, took: Duration, presented: bool) {
        let w = &mut self.window;
        w.in_present += took;
        w.longest = w.longest.max(took);
        let pending = self.pending.take();
        self.prev = None;
        if presented {
            // SAFETY: a plain query of our swap chain.
            if let Ok(number) = unsafe { swap_chain.GetLastPresentCount() } {
                self.called[self.called_next] = (number, called_at);
                self.called_next = (self.called_next + 1) % CALLED;
                self.prev = pending.map(|up| (number, up));
            }
            self.read(swap_chain);
        }
        if !self.measured && self.window.refreshes >= MEASURED_AFTER {
            self.refine();
        }
        if self.window.since.elapsed() >= EVERY {
            self.refine();
            self.line();
            // More held for a picture before not seen than not, over enough
            // presents: the statistics do not tell of ours (an offset not
            // learnt): holds wait for the refresh it was let go for, as at
            // first.
            let paced = self.window.held + self.window.at_once;
            if self.confirm && paced >= 50 && self.window.before_late * 2 > paced {
                self.confirm = false;
                tracing::warn!(
                    not_seen = self.window.before_late,
                    paced,
                    offset = self.offset,
                    "present alignment (VICTORY_PRESENT_ALIGN=1): the picture before a present was mostly not seen up in the frame statistics: no longer waited for (holds to the refresh it was let go for)"
                );
            }
            self.window = Window::new();
        }
    }

    /// One reading of the frame statistics: the refresh period, how long
    /// the picture before the newest stayed up and the newest's present to
    /// screen; the reading (`None`: none).
    fn read(&mut self, swap_chain: &IDXGISwapChain3) -> Option<DXGI_FRAME_STATISTICS> {
        let mut s = DXGI_FRAME_STATISTICS::default();
        // SAFETY: a plain query of our swap chain.
        if unsafe { swap_chain.GetFrameStatistics(&mut s) }.is_err() {
            self.sync = None;
            self.shown = None;
            return None;
        }
        if s.PresentCount == 0 && s.SyncRefreshCount == 0 && s.SyncQPCTime == 0 {
            return Some(s);
        }
        if let Some((sync, at)) = self.sync {
            let moved = s.SyncRefreshCount.wrapping_sub(sync);
            let took = s.SyncQPCTime.wrapping_sub(at);
            if moved > 0 && moved < GAP && took > 0 {
                self.window.refreshes += u64::from(moved);
                self.window.ticks += took;
            }
        }
        self.sync = Some((s.SyncRefreshCount, s.SyncQPCTime));
        let now = (s.PresentCount, s.PresentRefreshCount);
        if let Some((count, refresh)) = self.shown {
            let k = now.0.wrapping_sub(count);
            if k == 0 {
                return Some(s);
            }
            let r = now.1.wrapping_sub(refresh);
            if k == 1 && r < GAP && self.active && self.paced {
                match judge(r, self.n) {
                    Up::OnTime => self.window.on_time += 1,
                    Up::Late(more) => {
                        self.window.late += 1;
                        self.window.late_refreshes += more;
                    }
                    Up::Short(_) => self.window.short += 1,
                }
            } else if k < GAP {
                self.window.spread += 1;
            }
        }
        self.shown = Some(now);
        self.waited(&s);
        Some(s)
    }

    /// The newest picture's present-to-screen time (from its `Present` call
    /// to the refresh it went up at, `behind` refreshes before the sync
    /// refresh read).
    fn waited(&mut self, s: &DXGI_FRAME_STATISTICS) {
        let behind = s.SyncRefreshCount.wrapping_sub(s.PresentRefreshCount);
        let number = s.PresentCount.wrapping_sub(self.offset as u32);
        let Some(&(_, at)) = self.called.iter().find(|&&(n, at)| n == number && at != 0) else {
            return;
        };
        if behind >= GAP || !self.active || !self.paced {
            return;
        }
        let refresh = self.period.as_secs_f64() * frequency();
        let up = s.SyncQPCTime as f64 - f64::from(behind) * refresh;
        let wait = (up - at as f64) / refresh;
        if !(0.0..60.0).contains(&wait) {
            return;
        }
        let w = &mut self.window;
        w.wait_sum += wait;
        w.wait_most = w.wait_most.max(wait);
        w.waited += 1;
    }

    /// The period measured over the window's readings, if there were
    /// enough, in place of the one in use when it differs.
    fn refine(&mut self) {
        let w = &self.window;
        if w.refreshes < MEASURED_AFTER || w.ticks <= 0 {
            return;
        }
        let measured = Duration::from_secs_f64(w.ticks as f64 / frequency() / w.refreshes as f64);
        let first = !self.measured;
        self.measured = true;
        let off = (measured.as_secs_f64() - self.period.as_secs_f64()).abs() / self.period.as_secs_f64();
        if off > REFINE_AT {
            self.period = measured;
            self.apply("the refresh period measured");
            if first || off > 0.01 {
                tracing::info!(
                    hz = format_args!("{:.3}", 1.0 / measured.as_secs_f64()),
                    nominal_hz = self.nominal_hz,
                    clock_ms = format_args!("{:.4}", self.clock.as_secs_f64() * 1e3),
                    active = self.active,
                    "present alignment (VICTORY_PRESENT_ALIGN=1): the refresh rate measured from the frame statistics; the clock follows it"
                );
            }
        }
    }

    fn line(&self) {
        let w = &self.window;
        let seconds = w.since.elapsed().as_secs_f64();
        let presents = (w.held + w.at_once + w.not_paced).max(1);
        let refresh_ms = self.period.as_secs_f64() * 1e3;
        tracing::info!(
            "present alignment (VICTORY_PRESENT_ALIGN=1) over {seconds:.1} s: presents held for their refresh {} ({:.2} ms a present held, of all), let go at once {} (late by the pacer's rule {}), not paced {} (frame generation's, the interval not whole, no statistics); pictures up {} refreshes {}, longer (late: the frame after them missed its refresh; one refresh more each, then {} again) {} ({} refreshes more), shorter {} (frame statistics, readings with one new picture; {} readings with more not judged); in Present {:.2} ms a present, longest {:.1} ms; present to screen (the host's present, before the hold, to the refresh its picture went up at, the newest picture of each reading) mean {:.1} ms, longest {:.1} ms, over {} pictures; the frame clock moved back {} times ({} refreshes: presents held more than {} refreshes, pictures up later than its ticks foresaw); holds made a refresh longer as the picture before was not up when due (the card finished it late) {}{}; the statistics' present count ahead of ours by {}; refresh {} on {} ({} Hz by its mode); the frame clock at {:.4} ms{}",
            w.held,
            w.held_for.as_secs_f64() * 1e3 / f64::from(presents),
            w.at_once,
            w.paced_late,
            w.not_paced,
            self.n,
            w.on_time,
            self.n,
            w.late,
            w.late_refreshes,
            w.short,
            w.spread,
            w.in_present.as_secs_f64() * 1e3 / f64::from(presents),
            w.longest.as_secs_f64() * 1e3,
            refresh_ms * w.wait_sum / f64::from(w.waited.max(1)),
            refresh_ms * w.wait_most,
            w.waited,
            w.pushes,
            w.pushed,
            PUSH_AT,
            w.before_late,
            if self.confirm { "" } else { " (not waited for: off)" },
            self.offset,
            if self.measured { format!("{:.3} Hz measured", 1.0 / self.period.as_secs_f64()) } else { "not measured yet".to_owned() },
            self.output,
            self.nominal_hz,
            self.clock.as_secs_f64() * 1e3,
            if self.active { "" } else { " (paused: presents not paced, the clock at the interval asked)" },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(v: f64) -> Duration {
        Duration::from_secs_f64(v / 1e3)
    }

    #[test]
    fn n_from_the_interval_and_the_refresh_rate() {
        let hz = |h: f64| Duration::from_secs_f64(1.0 / h);
        assert_eq!(refreshes_per_frame(ms(33.333), hz(60.0)), Ok(2));
        assert_eq!(refreshes_per_frame(ms(16.667), hz(60.0)), Ok(1));
        assert_eq!(refreshes_per_frame(ms(50.0), hz(60.0)), Ok(3));
        assert_eq!(refreshes_per_frame(ms(66.667), hz(60.0)), Ok(4));
        // A display a little off 60 Hz.
        assert_eq!(refreshes_per_frame(ms(33.333), hz(59.94)), Ok(2));
        assert_eq!(refreshes_per_frame(ms(33.333), hz(60.05)), Ok(2));
        assert_eq!(refreshes_per_frame(ms(33.333), hz(120.0)), Ok(4));
        // Not whole: off.
        let off = |r: Result<u32, f64>, ratio: f64| matches!(r, Err(x) if (x - ratio).abs() < 0.01);
        assert!(off(refreshes_per_frame(ms(25.0), hz(60.0)), 1.5));
        assert!(off(refreshes_per_frame(ms(33.333), hz(144.0)), 4.8));
        assert!(off(refreshes_per_frame(ms(27.78), hz(60.0)), 1.667));
        // More than 4 refreshes (DXGI's largest sync interval): off.
        assert!(off(refreshes_per_frame(ms(33.333), hz(480.0)), 16.0));
        assert!(off(refreshes_per_frame(ms(100.0), hz(60.0)), 6.0));
        // Shorter than a refresh, no wait at all, no rate: off.
        assert!(refreshes_per_frame(ms(8.333), hz(60.0)).is_err());
        assert!(refreshes_per_frame(Duration::ZERO, hz(60.0)).is_err());
        assert!(refreshes_per_frame(ms(33.333), Duration::ZERO).is_err());
    }

    #[test]
    fn the_clock_is_a_hair_slower_than_n_refreshes() {
        let p = Duration::from_secs_f64(1.0 / 60.0);
        let c = locked_interval(2, p, 0.001);
        assert!((c.as_secs_f64() * 1e3 - 33.3667).abs() < 1e-3, "{c:?}");
        assert!(c > p * 2);
        assert!(locked_interval(1, p, 0.0).abs_diff(p) <= Duration::from_nanos(1));
        assert_eq!(parse_slack(None), SLACK);
        assert!((parse_slack(Some("0.05")) - 0.0005).abs() < 1e-12);
        assert_eq!(parse_slack(Some(" 0 ")), 0.0);
        assert_eq!(parse_slack(Some("5")), SLACK);
        assert_eq!(parse_slack(Some("-1")), SLACK);
        assert_eq!(parse_slack(Some("fast")), SLACK);
    }

    #[test]
    fn pictures_are_judged_against_n() {
        assert_eq!(judge(2, 2), Up::OnTime);
        assert_eq!(judge(3, 2), Up::Late(1));
        assert_eq!(judge(5, 2), Up::Late(3));
        assert_eq!(judge(1, 2), Up::Short(1));
        assert_eq!(judge(1, 1), Up::OnTime);
        assert_eq!(judge(0, 3), Up::Short(3));
    }

    const M: f64 = 0.03;

    /// Which refresh a present is let go for, at N = 2, the picture before
    /// up at refresh 10 (all in refreshes).
    #[test]
    fn presents_are_let_go_after_the_refresh_before_their_slot() {
        // Came early (before refresh 11): held to 11 and a margin, up at 12.
        let r = release(Some(10), 2, 10.4, M);
        assert_eq!(r, Release { hold_until: Some(11.0 + M), up_at: 12, late: false, behind: 0 });
        // Right on refresh 11, within the margin: held the rest of it.
        assert_eq!(release(Some(10), 2, 11.01, M).hold_until, Some(11.0 + M));
        // After refresh 11: at once, up at 12.
        assert_eq!(release(Some(10), 2, 11.3, M), Release { hold_until: None, up_at: 12, late: false, behind: 0 });
        // After refresh 12 (its slot passed): late, up at 13.
        assert_eq!(release(Some(10), 2, 12.2, M), Release { hold_until: None, up_at: 13, late: true, behind: 0 });
        // N = 1: only after the refresh the picture before went up at.
        assert_eq!(release(Some(10), 1, 9.6, M).up_at, 11);
        assert_eq!(release(Some(10), 1, 10.5, M), Release { hold_until: None, up_at: 11, late: false, behind: 0 });
        // N = 3: up at 13, held to 12.
        assert_eq!(release(Some(10), 3, 10.2, M).hold_until, Some(12.0 + M));
        // No picture known before, or counts that would hold too long: at once.
        assert_eq!(release(None, 2, 4.5, M), Release { hold_until: None, up_at: 5, late: false, behind: 0 });
        assert_eq!(release(Some(40), 2, 4.5, M).hold_until, None);
    }

    /// The picture before was let go for refresh 10 (N = 2). Not shown by
    /// the statistics a refresh after it was due, it is late (the card): the
    /// next present is held a refresh more, so the late one is up 2, not 1.
    #[test]
    fn a_picture_not_up_when_due_holds_the_next_a_refresh_more() {
        // Shown: where it is shown.
        assert_eq!(picture_before(10, Some(11), 11.5), 11);
        // Not shown, its refresh only just passed: as let go for.
        assert_eq!(picture_before(10, None, 10.1), 10);
        // Not shown at the release point (refresh 11 and the margin): up
        // at 11 at the earliest; the present is held to 12, up at 13.
        assert_eq!(picture_before(10, None, 11.0 + M), 11);
        let r = release(Some(picture_before(10, None, 11.0 + M)), 2, 11.0 + M, M);
        assert_eq!((r.hold_until, r.up_at, r.late), (Some(12.0 + M), 13, false));
        // Then shown at 11: let go at once, up at 13.
        let r = release(Some(picture_before(10, Some(11), 12.0 + M)), 2, 12.0 + M, M);
        assert_eq!((r.hold_until, r.up_at, r.late), (None, 13, false));
        // Refresh 12 seen too and still not up: 13 at the earliest.
        assert_eq!(picture_before(10, None, 12.2), 13);
    }

    /// The statistics' count against ours: the largest difference read.
    #[test]
    fn the_count_offset_is_the_largest_difference() {
        assert_eq!(count_offset(&[]), 0);
        assert_eq!(count_offset(&[0, -1, 0, 0]), 0);
        // FFX's swap chain one present ahead: mostly 1, 0 when the picture
        // before was not up yet.
        assert_eq!(count_offset(&[1, 1, 0, 1]), 1);
        assert_eq!(count_offset(&[-1, -1]), -1);
    }

    /// A present held more than 1.25 refreshes past the margin: the clock
    /// is that many whole refreshes ahead, less a quarter.
    #[test]
    fn a_hold_past_a_refresh_and_a_quarter_moves_the_clock_back() {
        // Held 1.5 past the margin (to 11): one refresh back.
        assert_eq!(release(Some(10), 2, 9.5, M).behind, 1);
        // 1.2: kept (a hold under a refresh and a quarter is the lead).
        assert_eq!(release(Some(10), 2, 9.8, M).behind, 0);
        assert_eq!(release(Some(10), 2, 10.4, M).behind, 0);
        // N = 3, 3 refreshes: two back.
        assert_eq!(release(Some(10), 3, 9.0, M).behind, 2);
        // Late or at once: kept.
        assert_eq!(release(Some(10), 2, 12.2, M).behind, 0);
    }

    /// N = 2, frames on the clock 0.4 refreshes before the refresh ahead of
    /// their slot, the card's work 0.2 refreshes, one picture after another;
    /// for 10 frames it takes 2.4 (40 ms), so pictures go up later and later
    /// than their slots and the next presents wait. With the clock moved
    /// back (not again for 3 presents) holds past 1.25 refreshes end with
    /// the slow frames and the time from the present to the screen comes
    /// back to 1.4 refreshes; without, they stay (3.4).
    #[test]
    fn the_clock_moves_back_after_pictures_went_up_late() {
        let run = |moves: bool| {
            let (mut shift, mut after, mut last, mut card) = (0.0, 0, 0i64, 0.0f64);
            let (mut long_holds, mut ups, mut to_screen) = (vec![], [0u32; 6], 0.0);
            for k in 1..300i64 {
                let arrival = 2.0 * k as f64 - 1.4 + shift;
                let r = release(Some(last), 2, arrival, M);
                let at = r.hold_until.unwrap_or(arrival);
                if r.hold_until.is_some_and(|u| u - arrival - M > PUSH_AT) {
                    long_holds.push(k);
                }
                if after > 0 {
                    after -= 1;
                } else if moves && r.behind > 0 {
                    shift += f64::from(r.behind);
                    after = PUSH_AFTER;
                }
                card = card.max(at) + if (100..110).contains(&k) { 2.4 } else { 0.2 };
                let up = (card.ceil() as i64).max(last + 1);
                ups[((up - last) as usize).min(5)] += 1;
                to_screen = up as f64 - arrival;
                last = up;
            }
            (long_holds, ups, to_screen)
        };
        let (long_holds, ups, to_screen) = run(true);
        assert!(long_holds.len() <= 4 && long_holds.iter().all(|&k| (100..120).contains(&k)), "{long_holds:?}");
        // (Pictures the slow card finished late go up back to back once.)
        assert!(ups[1] <= 6 && ups[2] >= 280, "{ups:?}");
        assert!((to_screen - 1.4).abs() < 1e-9, "{to_screen}");
        let (long_holds, _, to_screen) = run(false);
        assert!(long_holds.len() > 150 && to_screen > 3.0, "{} {to_screen}", long_holds.len());
    }

    /// The pacer with the cards' part: a present let go at `at` goes up at
    /// the first refresh `tail` after it.
    fn paced(arrival: f64, prev: Option<i64>, n: u32, tail: f64) -> i64 {
        let r = release(prev, n, arrival, M);
        let at = r.hold_until.unwrap_or(arrival);
        (at + tail).ceil() as i64
    }

    /// A late frame costs one refresh once: the picture before is up 3, the
    /// late one 2 (the next frame, at its usual time, is held to 2 after it).
    #[test]
    fn a_late_frame_costs_one_refresh_once() {
        let (n, tail) = (2, 0.2);
        let mut last = Some(8);
        let mut up = vec![];
        // On time (0.3 before their slot, or early and held).
        for arrival in [9.5, 10.9, 13.2] {
            let at = paced(arrival, last, n, tail);
            up.push(at);
            last = Some(at);
        }
        assert_eq!(up, [10, 12, 14]);
        // Late: comes at 15.9, its card work done by 16.1: up at 17, the one
        // before 3 refreshes.
        let late = paced(15.9, last, n, tail);
        assert_eq!(late, 17);
        // The next at its usual time (17.5, before refresh 18) is held to
        // 18 and up at 19: the late one up 2, not 1.
        let next = paced(17.5, Some(late), n, tail);
        assert_eq!(next, 19);
    }

    /// The whole loop over 3000 frames at 60 Hz, N = 2: frames come a fixed
    /// time after their tick with +-2 ms of jitter, and go up the first
    /// refresh 0.2 refreshes after their present. Unpaced with the clock at
    /// 2 refreshes and the frames done near a refresh: pairs of 1 and 3.
    /// Paced, the clock 0.1 % slower than 2 refreshes: every picture 2
    /// refreshes but about one in 500 (3), never 1.
    #[test]
    fn locked_clock_and_pacer_even_the_pictures() {
        let p = 1.0 / 60.0;
        // A small deterministic noise in -1..1.
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut noise = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0
        };
        let frames = 3000;
        let mut ups = [0u32; 6];
        let mut last: Option<i64> = None;
        for k in 0..frames {
            let ready = (k as f64 * 2.0 * p + 0.002 * noise()) / p;
            let at = ready.ceil() as i64;
            if let Some(l) = last {
                ups[((at - l) as usize).min(5)] += 1;
            }
            last = Some(at);
        }
        assert!(ups[1] > 100 && ups[3] > 100, "{ups:?}");
        let clock = locked_interval(2, Duration::from_secs_f64(p), 0.001).as_secs_f64();
        let mut ups = [0u32; 6];
        let mut last: Option<i64> = None;
        for k in 0..frames {
            let arrival = (k as f64 * clock + 0.002 * noise()) / p + 0.5;
            let at = paced(arrival, last, 2, 0.2);
            if let Some(l) = last {
                ups[((at - l) as usize).min(5)] += 1;
            }
            last = Some(at);
        }
        let shown: u32 = ups.iter().sum();
        assert_eq!(ups[1], 0, "{ups:?}");
        assert!(f64::from(ups[2]) >= 0.99 * f64::from(shown), "{ups:?}");
        assert!(ups[3] >= 1 && ups[3] <= 12, "{ups:?}");
        assert_eq!(ups[4] + ups[5], 0, "{ups:?}");
    }
}
