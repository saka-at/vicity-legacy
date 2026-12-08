//! The title's task-graph joins on its main thread, counted (`VICTORY_JOIN_REPORT=1`) and,
//! with `VICTORY_JOIN_WAKE=1`, parked job workers woken for the work queued in their pools
//! when the main thread starts to wait. Both off by default; nothing is patched without one
//! of them.
//!
//! What the title does (game_scarlett_master.exe 1.0.2.1, image offsets; read from our image,
//! names ours):
//!
//! - `TaskGraph_WaitAndReset(graph)` +0x5098940, called from 15 places (the world join
//!   +0x67b774 on the main thread among them): with the graph's count +0x48 not 0 it sets
//!   the count's top bit (`lock xadd`) and, if nodes were still out, waits on the graph's
//!   event +0x50 (+0x1784d0); then `mov dword [rcx+48h], 0` at +0x5098990 (the join's end,
//!   reached from the wait and from the `jz` at +0x509897c, a jump target only at its first
//!   byte) and back (`jmp +0x509894c`) to reset the graph. With the count 0 at its entry the
//!   join does not wait and does not pass +0x5098990.
//! - Job pools: `Job_CreatePool(i, config)` +0x582cab0 puts pool `i` at +0x71bfd00 + i *
//!   0x40; +0x221edc0 makes pools 0 (8 workers), 1 (5) and 3 (1) from the configs at
//!   +0x6188d28. Pool (+0x1ad0d60): worker records +0 (0x40 bytes each: busy +0x10, event
//!   +0x18), queues +8 (levels + 1 of them, 0x6008 bytes each, push cursor +0 and pop
//!   cursor +4, 2048 slots), index +0x10, workers +0x14, levels +0x18, the pool its excess
//!   spills to +0x28, the pool its idle workers take from +0x30.
//! - A worker (+0x221c1f0) that finds nothing clears its busy flag (`xchg [rsi+10h], eax`
//!   at +0x221c398), looks once more and waits on its event.
//! - `Job_PoolWakeWorkers(pool, ask)` +0x4da4240: `ask` capped at the workers, less the busy
//!   flags set; that many workers whose flag is clear get it set and their event signalled.
//!   `Job_PoolSignalPending(pool, weight)` +0x4da4200 calls it with `ceil(weight / 16)`
//!   whenever jobs are pushed, on the pushing thread (the main thread too), and the excess
//!   over the pool's workers on the pool at +0x28.
//!
//! The report (`VICTORY_JOIN_REPORT=1`): on the main thread (the thread of the first world
//! join, return +0x67b779), each join that will wait is timed from its entry to its end, and
//! at its entry each pool's workers, busy flags and queued jobs are read. A join is a "late
//! start" for a pool when that pool had jobs queued while one of its workers had its busy
//! flag clear. A line every 10 s and one at exit (`join report:`).
//!
//! The wake (`VICTORY_JOIN_WAKE=1`, also reports): at such a join's entry, for pools 0 and
//! 1 with jobs queued and a worker idle, the title's own `Job_PoolWakeWorkers(pool,
//! min(busy + queued, workers))`, and pool 0's excess over its workers to the pool at its
//! +0x28, as the title's own signal spills it. The same call the title makes from the same
//! thread when it pushes jobs; no job, dependency or order changes, only how many of the
//! same workers are awake when the main thread starts to wait.
//!
//! The patch: the join's first two instructions (`push rsi ; sub rsp, 20h`, five bytes)
//! become a jump to code of ours that calls [`entered`] with the graph and the return
//! address; the end's `mov dword [rcx+48h], 0` (seven bytes) a jump to code that calls
//! [`ended`] with the graph, then does that store. The whole function, the wake function and
//! every place the pool layout is read from are compared byte for byte first; another build
//! is left alone and said so in one line.

use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};

pub use crate::title_quality::Patched;

/// A place in the title's code compared before anything is written (image offset, what,
/// bytes).
#[derive(Debug)]
pub struct Site {
    pub at: usize,
    pub what: &'static str,
    pub bytes: &'static [u8],
}

/// `TaskGraph_WaitAndReset` whole (+0x5098940 to +0x50989a1).
pub const JOIN: Site = Site {
    at: 0x509_8940,
    what: "the task-graph join",
    bytes: &[
        0x56, 0x48, 0x83, 0xec, 0x20, 0x8b, 0x41, 0x48, 0x85, 0xc0, 0x75, 0x24, 0xc6, 0x81, 0xc1, 0x00, //
        0x00, 0x00, 0x00, 0x48, 0x8d, 0x15, 0x56, 0x00, 0x00, 0x00, 0x48, 0x8b, 0x01, 0x48, 0x8b, 0x40, //
        0x40, 0x48, 0x39, 0xd0, 0x75, 0x33, 0x48, 0x83, 0xc4, 0x20, 0x5e, 0xe9, 0x40, 0x00, 0x00, 0x00, //
        0xb8, 0x00, 0x00, 0x00, 0x80, 0xf0, 0x0f, 0xc1, 0x41, 0x48, 0x85, 0xc0, 0x74, 0x12, 0x48, 0x8b, //
        0x41, 0x50, 0x48, 0x89, 0xce, 0x48, 0x89, 0xc1, 0xe8, 0x43, 0xfb, 0x0d, 0xfb, 0x48, 0x89, 0xf1, //
        0xc7, 0x41, 0x48, 0x00, 0x00, 0x00, 0x00, 0xeb, 0xb3, 0x48, 0x83, 0xc4, 0x20, 0x5e, 0x48, 0xff, //
        0xe0,
    ],
};

/// `push rsi ; sub rsp, 20h`: the join's first bytes, replaced.
pub const PROLOGUE: [u8; 5] = [0x56, 0x48, 0x83, 0xec, 0x20];
/// The join's end in [`JOIN`]: `mov dword [rcx+48h], 0`, replaced.
pub const END_OFFSET: usize = 0x50;
pub const END_STORE: [u8; 7] = [0xc7, 0x41, 0x48, 0x00, 0x00, 0x00, 0x00];

/// The world join's call (+0x67b774, `call` the join): its return marks the main thread.
pub const MAIN_CALL: Site = Site { at: 0x67_b774, what: "the world join's call", bytes: &[0xe8, 0xc7, 0xd1, 0xa1, 0x04] };
/// Its return address (image offset).
pub const MAIN_RETURN: usize = 0x67_b779;

/// `Job_PoolWakeWorkers` whole (+0x4da4240, 150 bytes): the function the wake calls.
pub const WAKE: Site = Site {
    at: 0x4da_4240,
    what: "Job_PoolWakeWorkers",
    bytes: &[
        0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x20, 0x8b, 0x71, 0x14, 0x48, 0x85, 0xf6, //
        0x74, 0x79, 0x48, 0x8b, 0x01, 0x39, 0xf2, 0x49, 0x89, 0xf0, 0x0f, 0x4d, 0xd6, 0x49, 0xc1, 0xe0, //
        0x06, 0x45, 0x31, 0xc9, 0x66, 0x66, 0x66, 0x2e, 0x0f, 0x1f, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00, //
        0x46, 0x8b, 0x54, 0x08, 0x10, 0x49, 0x83, 0xc1, 0x40, 0x44, 0x29, 0xd2, 0x4d, 0x39, 0xc8, 0x75, //
        0xef, 0x85, 0xd2, 0x7e, 0x46, 0xbf, 0x01, 0x00, 0x00, 0x00, 0xbb, 0x10, 0x00, 0x00, 0x00, 0x48, //
        0x8b, 0x01, 0x44, 0x8b, 0x04, 0x18, 0x45, 0x85, 0xc0, 0x75, 0x20, 0xc7, 0x04, 0x18, 0x01, 0x00, //
        0x00, 0x00, 0xff, 0xca, 0x49, 0x89, 0xce, 0x48, 0x8b, 0x44, 0x18, 0x08, 0x89, 0xd5, 0x48, 0x89, //
        0xc1, 0xe8, 0x7a, 0x16, 0x26, 0xfb, 0x4c, 0x89, 0xf1, 0x89, 0xea, 0x48, 0x39, 0xf7, 0x73, 0x0b, //
        0x48, 0xff, 0xc7, 0x48, 0x83, 0xc3, 0x40, 0x85, 0xd2, 0x7f, 0xc4, 0x48, 0x83, 0xc4, 0x20, 0x5b, //
        0x5d, 0x5f, 0x5e, 0x41, 0x5e, 0xc3,
    ],
};

/// `Job_PoolSignalPending` whole (+0x4da4200, 60 bytes): the title's own use of the wake,
/// with the spill to the pool at +0x28.
pub const SIGNAL: Site = Site {
    at: 0x4da_4200,
    what: "Job_PoolSignalPending",
    bytes: &[
        0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x89, 0xd6, 0x48, 0x89, 0xcf, 0x83, 0xc6, 0x0f, 0xc1, 0xee, //
        0x04, 0x89, 0xf2, 0xe8, 0x28, 0x00, 0x00, 0x00, 0x2b, 0x77, 0x14, 0x85, 0xf6, 0x7e, 0x09, 0x48, //
        0x8b, 0x4f, 0x28, 0x48, 0x85, 0xc9, 0x75, 0x07, 0x48, 0x83, 0xc4, 0x28, 0x5f, 0x5e, 0xc3, 0x89, //
        0xf2, 0x48, 0x83, 0xc4, 0x28, 0x5f, 0x5e, 0xe9, 0x04, 0x00, 0x00, 0x00,
    ],
};

/// `Job_CreatePool` (+0x582cab0): `mov eax, ecx ; mov r8, rdx ; mov edx, ecx ; lea rcx,
/// [+0x71bfd00] ; shl rax, 6 ; add rcx, rax`.
pub const CREATE_POOL: Site = Site {
    at: 0x582_cab0,
    what: "Job_CreatePool",
    bytes: &[0x89, 0xc8, 0x49, 0x89, 0xd0, 0x89, 0xca, 0x48, 0x8d, 0x0d, 0x42, 0x32, 0x99, 0x01, 0x48, 0xc1, 0xe0, 0x06, 0x48, 0x01, 0xc1],
};

/// The pool's making (+0x1ad0d60), its head: index +0x10, levels +0x18 from the config's
/// +0, workers +0x14 from its +4, (levels + 1) * 0x6008 bytes of queues.
pub const INIT_POOL: Site = Site {
    at: 0x1ad_0d60,
    what: "the job pool's making (head)",
    bytes: &[
        0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x40, 0xc7, //
        0x41, 0x20, 0x01, 0x00, 0x00, 0x00, 0x89, 0x51, 0x10, 0xc7, 0x41, 0x1c, 0x00, 0x00, 0x00, 0x00, //
        0x48, 0x89, 0xcf, 0x4c, 0x89, 0xc6, 0x45, 0x8b, 0x20, 0x44, 0x89, 0x61, 0x18, 0x41, 0x8d, 0x44, //
        0x24, 0x01, 0x41, 0x8b, 0x58, 0x04, 0x4c, 0x69, 0xf0, 0x08, 0x60, 0x00, 0x00, 0x89, 0x59, 0x14,
    ],
};

/// The pool's making (+0x1ad0dd0): queues to +8, worker records (workers * 0x40) to +0,
/// +0x30 and +0x28 cleared.
pub const INIT_POOL_ARRAYS: Site = Site {
    at: 0x1ad_0dd0,
    what: "the job pool's making (arrays)",
    bytes: &[
        0x48, 0xc1, 0xe3, 0x06, 0xba, 0x40, 0x00, 0x00, 0x00, 0x4c, 0x89, 0x7f, 0x08, 0x48, 0x89, 0xd9, //
        0xe8, 0x7b, 0xb3, 0x2c, 0x03, 0x48, 0x89, 0x07, 0x48, 0xc7, 0x47, 0x30, 0x00, 0x00, 0x00, 0x00, //
        0x48, 0x8b, 0x47, 0x30, 0x48, 0x89, 0x47, 0x28,
    ],
};

/// `Job_PoolPop` (+0x4d9d9f0), its head: levels +0x18, queues +8, 0x6008 bytes a level.
pub const POOL_POP: Site = Site {
    at: 0x4d9_d9f0,
    what: "Job_PoolPop",
    bytes: &[
        0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20, 0x48, 0x63, 0x79, 0x18, 0x48, 0x85, 0xff, 0x78, 0x44, //
        0x48, 0x69, 0xdf, 0x08, 0x60, 0x00, 0x00, 0x48, 0x89, 0xce, 0x48, 0xff, 0xc7, 0x48, 0x8b, 0x4e, //
        0x08,
    ],
};

/// The queue's empty test (+0x4d9da50): push cursor +0 equal to pop cursor +4.
pub const QUEUE_EMPTY: Site = Site { at: 0x4d9_da50, what: "the job queue's empty test", bytes: &[0x8b, 0x01, 0x8b, 0x49, 0x04, 0x39, 0xc8, 0x0f, 0x94, 0xc0, 0xc3] };

/// The worker parking (+0x221c381): the pool at +0x30 looked at, then `xor eax, eax ; xchg
/// [rsi+10h], eax` (busy flag cleared), a last look, `mov dword [rsi+10h], 1` if it found.
pub const WORKER_PARK: Site = Site {
    at: 0x221_c381,
    what: "the job worker's parking",
    bytes: &[
        0x48, 0x8b, 0x4f, 0x30, 0x48, 0x85, 0xc9, 0x74, 0x0e, 0xe8, 0x61, 0x16, 0xb8, 0x02, 0x48, 0x85, //
        0xc0, 0x0f, 0x85, 0xd2, 0xfe, 0xff, 0xff, 0x31, 0xc0, 0x87, 0x46, 0x10, 0x48, 0x89, 0xf9, 0xe8, //
        0x4b, 0x16, 0xb8, 0x02, 0x48, 0x85, 0xc0, 0x74, 0x0f, 0x48, 0x89, 0xc3, 0xc7, 0x46, 0x10, 0x01, //
        0x00, 0x00, 0x00,
    ],
};

/// Every place compared, the join first.
pub const SITES: [&Site; 9] = [&JOIN, &MAIN_CALL, &WAKE, &SIGNAL, &CREATE_POOL, &INIT_POOL, &INIT_POOL_ARRAYS, &POOL_POP, &QUEUE_EMPTY];
/// And the worker's (kept apart for the tests' order only).
pub const MORE_SITES: [&Site; 1] = [&WORKER_PARK];

/// The four pool objects from +0x71bfd00 (pool 2 is made elsewhere or not at all).
pub const POOLS: usize = 0x71b_fd00;
pub const POOL_STRIDE: usize = 0x40;
const POOL_COUNT: usize = 4;
const WORKER_LEN: usize = 0x40;
const LEVEL_LEN: usize = 0x6008;
const RING: u32 = 2048;

/// What is asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Off,
    Report,
    Wake,
}

/// `VICTORY_JOIN_REPORT` and `VICTORY_JOIN_WAKE` (`1` on; anything else, or unset, off): the
/// wake reports too.
pub fn mode_from(report: Option<&str>, wake: Option<&str>) -> Mode {
    let on = |v: Option<&str>| v.map(str::trim).is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("on"));
    if on(wake) {
        Mode::Wake
    } else if on(report) {
        Mode::Report
    } else {
        Mode::Off
    }
}

/// The switches as set (`VICTORY_JOIN_TIMELINE` asks for the report too: it learns the long
/// world joins from it).
pub fn asked() -> Mode {
    let mode = mode_from(std::env::var("VICTORY_JOIN_REPORT").ok().as_deref(), std::env::var("VICTORY_JOIN_WAKE").ok().as_deref());
    if mode == Mode::Off && crate::job_trace::timeline_from(std::env::var("VICTORY_JOIN_TIMELINE").ok().as_deref()).is_some() { Mode::Report } else { mode }
}

/// A pool as read at a join's entry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PoolState {
    pub workers: u32,
    pub busy: u32,
    pub queued: u32,
}

impl PoolState {
    /// Jobs queued while a worker's busy flag was clear.
    pub fn late(self) -> bool {
        self.queued > 0 && self.busy < self.workers
    }

    /// What the wake asks the title's wake loop for: `min(busy + queued, workers)`, if that
    /// wakes anyone.
    pub fn ask(self) -> Option<u32> {
        let ask = (self.busy + self.queued).min(self.workers);
        (self.queued > 0 && ask > self.busy).then_some(ask)
    }
}

/// Jobs queued from each level's (push, pop) cursors; a pair read in the middle of a move,
/// or past the ring, counts nothing.
pub fn queued_from(cursors: &[(u32, u32)]) -> u32 {
    cursors.iter().map(|&(push, pop)| push.wrapping_sub(pop)).filter(|&d| d <= RING).sum()
}

static BASE: AtomicUsize = AtomicUsize::new(0);
static MODE: AtomicU8 = AtomicU8::new(0);
static MAIN: AtomicU32 = AtomicU32::new(0);
static FRAMES: OnceLock<fn() -> u64> = OnceLock::new();
static FREQ: AtomicU64 = AtomicU64::new(1);

/// Pool `i` as the title made it, if it is made (index +0x10 is `i`, 1-64 workers, 0-15
/// levels, both arrays set).
fn pool_state(i: usize) -> Option<PoolState> {
    let base = BASE.load(Relaxed);
    if base == 0 || i >= POOL_COUNT {
        return None;
    }
    let p = base + POOLS + i * POOL_STRIDE;
    // SAFETY: the pool objects are in the image's .data (the layout compared at install);
    // the arrays they point to are the title's, made once when the pool is made and kept.
    unsafe {
        let workers = (p as *const usize).read_volatile();
        let queues = ((p + 8) as *const usize).read_volatile();
        let index = ((p + 0x10) as *const u32).read_volatile();
        let n = ((p + 0x14) as *const u32).read_volatile();
        let levels = ((p + 0x18) as *const i32).read_volatile();
        if workers == 0 || queues == 0 || index as usize != i || !(1..=64).contains(&n) || !(0..16).contains(&levels) {
            return None;
        }
        let busy = (0..n as usize).map(|k| ((workers + k * WORKER_LEN + 0x10) as *const u32).read_volatile().min(1)).sum();
        let mut cursors = [(0u32, 0u32); 16];
        for (l, c) in cursors.iter_mut().enumerate().take(levels as usize + 1) {
            let q = queues + l * LEVEL_LEN;
            *c = ((q as *const u32).read_volatile(), ((q + 4) as *const u32).read_volatile());
        }
        Some(PoolState { workers: n, busy, queued: queued_from(&cursors[..levels as usize + 1]) })
    }
}

fn pool_at(i: usize) -> usize {
    BASE.load(Relaxed) + POOLS + i * POOL_STRIDE
}

#[cfg(windows)]
pub(crate) fn ticks() -> u64 {
    let mut t = 0i64;
    // SAFETY: a plain query.
    unsafe { windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut t) };
    t as u64
}

#[cfg(not(windows))]
pub(crate) fn ticks() -> u64 {
    0
}

#[cfg(windows)]
fn thread_id() -> u32 {
    // SAFETY: a plain query.
    unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }
}

#[cfg(not(windows))]
fn thread_id() -> u32 {
    1
}

/// The marks of the counters, in ms.
pub const MARKS_MS: [u64; 4] = [4, 8, 12, 20];
/// The mark the pools' state at the entry is summed for.
const LONG: usize = 2;
const SITES_KEPT: usize = 24;

/// Counters over joins longer than a mark.
struct Over {
    joins: AtomicU64,
    ticks: AtomicU64,
    /// Late start in any pool, and those joins' ticks.
    late: AtomicU64,
    late_ticks: AtomicU64,
    /// Late start by pool.
    late_pool: [AtomicU64; POOL_COUNT],
    /// No worker of pools 0 and 1 idle at the entry.
    all_busy: AtomicU64,
    /// Nothing queued in any pool at the entry.
    none_queued: AtomicU64,
}

struct PoolSums {
    joins: AtomicU64,
    workers: AtomicU64,
    busy: AtomicU64,
    queued: AtomicU64,
    idle_joins: AtomicU64,
    queued_joins: AtomicU64,
}

struct SiteCount {
    ret: AtomicU32,
    joins: AtomicU64,
    ticks: AtomicU64,
    long: AtomicU64,
    long_late: AtomicU64,
}

struct Counters {
    entered: AtomicU64,
    joins: AtomicU64,
    ticks: AtomicU64,
    late: AtomicU64,
    late_ticks: AtomicU64,
    over: [Over; MARKS_MS.len()],
    pools: [PoolSums; POOL_COUNT],
    sites: [SiteCount; SITES_KEPT],
    sites_full: AtomicU64,
    /// Ours: QPC ticks spent in our code on the main thread, and calls.
    cost: AtomicU64,
    calls: AtomicU64,
    /// The wake: calls of the title's wake loop, workers asked beyond the busy ones, the
    /// ticks the calls took.
    wake_calls: AtomicU64,
    wake_asked: AtomicU64,
    wake_ticks: AtomicU64,
    /// Must stay 0: a join entered while one was open, an end without its entry, a pool
    /// not as made after it was seen made.
    replaced: AtomicU64,
    unmatched: AtomicU64,
    bad_pool: AtomicU64,
}

#[allow(clippy::declare_interior_mutable_const)]
const Z: AtomicU64 = AtomicU64::new(0);
#[allow(clippy::declare_interior_mutable_const)]
const OVER: Over = Over { joins: Z, ticks: Z, late: Z, late_ticks: Z, late_pool: [Z; POOL_COUNT], all_busy: Z, none_queued: Z };
#[allow(clippy::declare_interior_mutable_const)]
const SUMS: PoolSums = PoolSums { joins: Z, workers: Z, busy: Z, queued: Z, idle_joins: Z, queued_joins: Z };
#[allow(clippy::declare_interior_mutable_const)]
const SITE: SiteCount = SiteCount { ret: AtomicU32::new(0), joins: Z, ticks: Z, long: Z, long_late: Z };

static C: Counters = Counters {
    entered: Z,
    joins: Z,
    ticks: Z,
    late: Z,
    late_ticks: Z,
    over: [OVER; MARKS_MS.len()],
    pools: [SUMS; POOL_COUNT],
    sites: [SITE; SITES_KEPT],
    sites_full: Z,
    cost: Z,
    calls: Z,
    wake_calls: Z,
    wake_asked: Z,
    wake_ticks: Z,
    replaced: Z,
    unmatched: Z,
    bad_pool: Z,
};

/// Pools seen made (a bit each): after that an unreadable one is counted.
static SEEN: AtomicU8 = AtomicU8::new(0);
static SAID_POOLS: AtomicBool = AtomicBool::new(false);

/// The join open on the main thread: graph, start, return offset, pools read at its entry.
#[derive(Clone, Copy)]
struct Open {
    graph: usize,
    start: u64,
    ret: u32,
    pools: [Option<PoolState>; POOL_COUNT],
}

thread_local! {
    static OPEN: Cell<Option<Open>> = const { Cell::new(None) };
}

fn add(c: &AtomicU64, v: u64) {
    // (Only the main thread writes; a plain load and store would do, the add costs little.)
    c.fetch_add(v, Relaxed);
}

/// The join's entry (from the stub, on any thread): `graph` in `rcx`, `ret` the return
/// address. Must not unwind.
pub extern "system" fn entered(graph: usize, ret: usize) {
    let tid = thread_id();
    let main = MAIN.load(Relaxed);
    let base = BASE.load(Relaxed);
    if main != tid {
        if main == 0 && ret == base + MAIN_RETURN {
            MAIN.store(tid, Relaxed);
            tracing::info!("join report: the main thread (its world join's) is thread {tid}");
        } else {
            return;
        }
    }
    let t0 = ticks();
    add(&C.entered, 1);
    // SAFETY: the graph the title is about to read +0x48 of.
    let count = unsafe { ((graph + 0x48) as *const u32).read_volatile() };
    if count == 0 {
        add(&C.calls, 1);
        add(&C.cost, ticks().saturating_sub(t0));
        return;
    }
    let mut pools = [None; POOL_COUNT];
    let seen = SEEN.load(Relaxed);
    for (i, p) in pools.iter_mut().enumerate() {
        *p = pool_state(i);
        if p.is_some() {
            if seen & (1 << i) == 0 {
                SEEN.fetch_or(1 << i, Relaxed);
            }
        } else if seen & (1 << i) != 0 {
            add(&C.bad_pool, 1);
        }
    }
    if !SAID_POOLS.load(Relaxed) && pools[0].is_some() && pools[1].is_some() {
        SAID_POOLS.store(true, Relaxed);
        say_pools(&pools);
    }
    let open = Open { graph, start: t0, ret: u32::try_from(ret.wrapping_sub(base)).unwrap_or(u32::MAX), pools };
    if OPEN.try_with(|o| o.replace(Some(open))).ok().flatten().is_some() {
        add(&C.replaced, 1);
    }
    let mut cost = ticks().saturating_sub(t0);
    if MODE.load(Relaxed) == 2 {
        cost += wake(&pools);
    }
    add(&C.calls, 1);
    add(&C.cost, cost);
}

/// The wake at a join's entry: our part's ticks (the title's calls not counted in them).
fn wake(pools: &[Option<PoolState>; POOL_COUNT]) -> u64 {
    let t0 = ticks();
    let mut asks: [(usize, u32); 3] = [(0, 0); 3];
    for i in 0..2 {
        if let Some(ask) = pools[i].and_then(PoolState::ask) {
            asks[i] = (pool_at(i), ask);
        }
    }
    // Pool 0's demand above its workers, to the pool it spills to (as the title's signal).
    if let Some(p) = pools[0] {
        let excess = (p.busy + p.queued).saturating_sub(p.workers);
        // SAFETY: pool 0's object (made: read just before).
        let link = unsafe { ((pool_at(0) + 0x28) as *const usize).read_volatile() };
        if excess > 0
            && let Some(k) = (1..POOL_COUNT).find(|&k| link != 0 && pool_at(k) == link)
            && let Some(q) = pools[k]
        {
            let ask = (q.busy + excess).min(q.workers);
            if ask > q.busy {
                if k == 1 && asks[1].0 != 0 {
                    asks[1].1 = asks[1].1.max(ask);
                } else {
                    asks[2] = (link, ask);
                }
            }
        }
    }
    let ours = ticks().saturating_sub(t0);
    let base = BASE.load(Relaxed);
    for &(pool, ask) in asks.iter().filter(|a| a.0 != 0) {
        let busy = (0..POOL_COUNT).find(|&k| pool_at(k) == pool).and_then(|k| pools[k]).map_or(0, |p| p.busy);
        let t = ticks();
        // SAFETY: the function compared whole at install, its convention read from it
        // (`rcx` the pool, `edx` the workers asked for, busy ones included); the pool is a
        // made pool object (read just before). The title calls it from this thread too.
        unsafe {
            let f: extern "system" fn(usize, u32) = std::mem::transmute::<usize, extern "system" fn(usize, u32)>(base + WAKE.at);
            f(pool, ask);
        }
        add(&C.wake_ticks, ticks().saturating_sub(t));
        add(&C.wake_calls, 1);
        add(&C.wake_asked, u64::from(ask.saturating_sub(busy)));
    }
    ours
}

/// The join's end (from the stub, on any thread): `graph` in `rcx`. Must not unwind.
pub extern "system" fn ended(graph: usize) {
    if MAIN.load(Relaxed) != thread_id() {
        return;
    }
    let t1 = ticks();
    let Some(open) = OPEN.try_with(Cell::take).ok().flatten() else {
        add(&C.unmatched, 1);
        return;
    };
    if open.graph != graph {
        add(&C.unmatched, 1);
        return;
    }
    let d = t1.saturating_sub(open.start);
    let ms = FREQ.load(Relaxed) / 1000;
    let late = |p: &Option<PoolState>| p.is_some_and(PoolState::late);
    let any_late = open.pools.iter().any(late);
    add(&C.joins, 1);
    add(&C.ticks, d);
    if any_late {
        add(&C.late, 1);
        add(&C.late_ticks, d);
    }
    for (k, over) in C.over.iter().enumerate() {
        if d <= MARKS_MS[k] * ms {
            break;
        }
        add(&over.joins, 1);
        add(&over.ticks, d);
        if any_late {
            add(&over.late, 1);
            add(&over.late_ticks, d);
        }
        for (i, p) in open.pools.iter().enumerate() {
            if late(p) {
                add(&over.late_pool[i], 1);
            }
        }
        if open.pools[..2].iter().flatten().all(|p| p.busy >= p.workers) {
            add(&over.all_busy, 1);
        }
        if open.pools.iter().flatten().all(|p| p.queued == 0) {
            add(&over.none_queued, 1);
        }
        if k == LONG {
            for (sums, p) in C.pools.iter().zip(open.pools.iter()) {
                if let Some(p) = p {
                    add(&sums.joins, 1);
                    add(&sums.workers, u64::from(p.workers));
                    add(&sums.busy, u64::from(p.busy));
                    add(&sums.queued, u64::from(p.queued));
                    add(&sums.idle_joins, u64::from(p.busy < p.workers));
                    add(&sums.queued_joins, u64::from(p.queued > 0));
                }
            }
        }
    }
    let long = d > MARKS_MS[LONG] * ms;
    if long && open.ret as usize == MAIN_RETURN {
        crate::job_trace::long_join(open.start, t1);
    }
    match C.sites.iter().find(|s| s.ret.load(Relaxed) == open.ret).or_else(|| {
        let free = C.sites.iter().find(|s| s.ret.load(Relaxed) == 0)?;
        free.ret.store(open.ret, Relaxed);
        Some(free)
    }) {
        Some(s) => {
            add(&s.joins, 1);
            add(&s.ticks, d);
            add(&s.long, u64::from(long));
            add(&s.long_late, u64::from(long && any_late));
        }
        None => add(&C.sites_full, 1),
    }
    add(&C.calls, 1);
    add(&C.cost, ticks().saturating_sub(t1));
}

fn say_pools(pools: &[Option<PoolState>; POOL_COUNT]) {
    let words: Vec<String> = (0..POOL_COUNT)
        .map(|i| match pools[i] {
            None => format!("pool {i} not made"),
            Some(p) => {
                // SAFETY: a made pool object (read just before).
                let (spill, take) = unsafe { (((pool_at(i) + 0x28) as *const usize).read_volatile(), ((pool_at(i) + 0x30) as *const usize).read_volatile()) };
                let name = |a: usize| (0..POOL_COUNT).find(|&k| a != 0 && pool_at(k) == a).map_or(if a == 0 { "none".to_owned() } else { format!("{a:#x}") }, |k| format!("pool {k}"));
                format!("pool {i} {} workers (spills to {}, its idle workers take from {})", p.workers, name(spill), name(take))
            }
        })
        .collect();
    tracing::info!("join report: the title's job pools at the first main-thread join: {}", words.join("; "));
}

/// The counters as numbers, in a fixed order (for the differences of a window).
fn take() -> Vec<u64> {
    let mut v = vec![
        C.entered.load(Relaxed),
        C.joins.load(Relaxed),
        C.ticks.load(Relaxed),
        C.late.load(Relaxed),
        C.late_ticks.load(Relaxed),
        C.cost.load(Relaxed),
        C.calls.load(Relaxed),
        C.wake_calls.load(Relaxed),
        C.wake_asked.load(Relaxed),
        C.wake_ticks.load(Relaxed),
        C.replaced.load(Relaxed),
        C.unmatched.load(Relaxed),
        C.bad_pool.load(Relaxed),
        C.sites_full.load(Relaxed),
    ];
    for o in &C.over {
        v.extend([o.joins.load(Relaxed), o.ticks.load(Relaxed), o.late.load(Relaxed), o.late_ticks.load(Relaxed), o.all_busy.load(Relaxed), o.none_queued.load(Relaxed)]);
        v.extend(o.late_pool.iter().map(|c| c.load(Relaxed)));
    }
    for p in &C.pools {
        v.extend([p.joins.load(Relaxed), p.workers.load(Relaxed), p.busy.load(Relaxed), p.queued.load(Relaxed), p.idle_joins.load(Relaxed), p.queued_joins.load(Relaxed)]);
    }
    v
}

/// One line over the window `d` (from [`take`]) of `frames` frames.
fn line(d: &[u64], frames: u64, when: &str, sites: bool) {
    let freq = FREQ.load(Relaxed).max(1) as f64;
    let ms = |t: u64| t as f64 * 1000.0 / freq;
    let f = frames.max(1) as f64;
    let [entered, joins, ticks, late, late_ticks, cost, calls, wake_calls, wake_asked, wake_ticks, replaced, unmatched, bad_pool, sites_full] = d[..14] else {
        return;
    };
    let per = 6 + POOL_COUNT;
    let over = |k: usize, j: usize| d[14 + k * per + j];
    let marks = |j: usize, show: &dyn Fn(u64) -> String| (0..MARKS_MS.len()).map(|k| show(over(k, j))).collect::<Vec<_>>().join("/");
    let count = |v: u64| v.to_string();
    let msv = |v: u64| format!("{:.0}", ms(v));
    let by_pool = (0..POOL_COUNT).map(|i| format!("pool {i} {}", marks(6 + i, &count))).collect::<Vec<_>>().join(", ");
    let pools_at = 14 + MARKS_MS.len() * per;
    let states = (0..POOL_COUNT)
        .filter_map(|i| {
            let p = &d[pools_at + i * 6..pools_at + i * 6 + 6];
            let n = p[0] as f64;
            (p[0] > 0).then(|| format!("pool {i} busy {:.1} of {:.1}, queued {:.1}, a worker idle in {:.0} %, jobs queued in {:.0} %", p[2] as f64 / n, p[1] as f64 / n, p[3] as f64 / n, p[4] as f64 * 100.0 / n, p[5] as f64 * 100.0 / n))
        })
        .collect::<Vec<_>>()
        .join("; ");
    let wake = if MODE.load(Relaxed) == 2 {
        format!("; wake (VICTORY_JOIN_WAKE): {wake_calls} calls of the title's wake loop, {wake_asked} workers asked beyond the busy ones, the calls {:.3} ms a frame", ms(wake_ticks) / f)
    } else {
        String::new()
    };
    let sites = if sites {
        format!("; by place since the start (return, joins, ms, over {} ms, of those late): {}", MARKS_MS[LONG], site_words())
    } else {
        String::new()
    };
    tracing::info!(
        "join report{when}: {frames} frames; main-thread joins that wait {:.2} a frame (entered {:.2}), parked {:.2} ms a frame, of it {:.2} ms in joins that began late ({late} of {joins}); \
         over {} ms: {} joins, {} ms, late start {} ({} ms), by pool {by_pool}; no worker idle in pools 0 and 1 {}, nothing queued {}; \
         at the entry of joins over {} ms: {states}; the hook {:.4} ms a frame ({:.2} us a call, {calls} calls){wake}; must be 0: {replaced} entered while open, {unmatched} ends unmatched, \
         {bad_pool} pools not as made, {sites_full} places not kept{sites}",
        joins as f64 / f,
        entered as f64 / f,
        ms(ticks) / f,
        ms(late_ticks) / f,
        MARKS_MS.map(|m| m.to_string()).join("/"),
        marks(0, &count),
        marks(1, &msv),
        marks(2, &count),
        marks(3, &msv),
        marks(4, &count),
        marks(5, &count),
        MARKS_MS[LONG],
        ms(cost) / f,
        if calls > 0 { ms(cost) * 1000.0 / calls as f64 } else { 0.0 },
    );
}

fn site_words() -> String {
    let freq = FREQ.load(Relaxed).max(1) as f64;
    let mut kept: Vec<(u32, u64, u64, u64, u64)> = C
        .sites
        .iter()
        .filter(|s| s.ret.load(Relaxed) != 0)
        .map(|s| (s.ret.load(Relaxed), s.joins.load(Relaxed), s.ticks.load(Relaxed), s.long.load(Relaxed), s.long_late.load(Relaxed)))
        .collect();
    kept.sort_by_key(|s| std::cmp::Reverse(s.2));
    kept.iter().map(|s| format!("+{:#x} {} {:.0} {} {}", s.0, s.1, s.2 as f64 * 1000.0 / freq, s.3, s.4)).collect::<Vec<_>>().join(", ")
}

/// The line since the start (at exit; nothing when not placed).
pub fn at_exit() {
    static SAID: std::sync::Once = std::sync::Once::new();
    if MODE.load(Relaxed) == 0 {
        return;
    }
    SAID.call_once(|| {
        let frames = FRAMES.get().map_or(0, |f| f());
        line(&take(), frames, " since the start (at exit)", true);
    });
}

/// `rel32` from the end of an instruction at `end` to `to`.
pub(crate) fn rel(end: usize, to: usize) -> Option<[u8; 4]> {
    Some(i32::try_from(to as i64 - end as i64).ok()?.to_le_bytes())
}

/// The entry stub at `stub`: `push rcx ; push rdx ; push r8 ; push r9 ; sub rsp, 28h ; mov
/// rdx, [rsp+48h] (the return address) ; mov rax, callback ; call rax ; add rsp, 28h ; pop r9
/// ; pop r8 ; pop rdx ; pop rcx`, the prologue, `jmp` back behind it. (At the entry the stack
/// is 8 off 16; four pushes and 28h make the call's aligned.)
fn entry_stub(stub: usize, function: usize, callback: usize) -> Option<Vec<u8>> {
    let mut code = vec![0x51, 0x52, 0x41, 0x50, 0x41, 0x51, 0x48, 0x83, 0xec, 0x28, 0x48, 0x8b, 0x54, 0x24, 0x48, 0x48, 0xb8];
    code.extend((callback as u64).to_le_bytes());
    code.extend([0xff, 0xd0, 0x48, 0x83, 0xc4, 0x28, 0x41, 0x59, 0x41, 0x58, 0x5a, 0x59]);
    code.extend(PROLOGUE);
    code.push(0xe9);
    let end = stub + code.len() + 4;
    code.extend(rel(end, function + PROLOGUE.len())?);
    Some(code)
}

/// The end stub at `stub`: `push rcx ; push rax ; push rdx ; push r8 ; push r9 ; push r10 ;
/// push r11 ; sub rsp, 28h ; mov rax, callback ; call rax ; add rsp, 28h`, the pops, the
/// store replaced, `jmp` back behind it. (At the end the stack is 16-aligned: the join's
/// `push rsi ; sub rsp, 20h`; seven pushes and 28h keep the call's aligned. Only `rcx` is
/// live there; the other volatile ones are kept anyway.)
fn end_stub(stub: usize, at: usize, callback: usize) -> Option<Vec<u8>> {
    let mut code = vec![0x51, 0x50, 0x52, 0x41, 0x50, 0x41, 0x51, 0x41, 0x52, 0x41, 0x53, 0x48, 0x83, 0xec, 0x28, 0x48, 0xb8];
    code.extend((callback as u64).to_le_bytes());
    code.extend([0xff, 0xd0, 0x48, 0x83, 0xc4, 0x28, 0x41, 0x5b, 0x41, 0x5a, 0x41, 0x59, 0x41, 0x58, 0x5a, 0x58, 0x59]);
    code.extend(END_STORE);
    code.push(0xe9);
    let end = stub + code.len() + 4;
    code.extend(rel(end, at + END_STORE.len())?);
    Some(code)
}

/// Places both hooks in the image of `size` bytes at `base`: the function at `join.at`
/// (starting with [`PROLOGUE`], with [`END_STORE`] at `end_offset`) calls `on_entry(graph,
/// return address)` first and `on_end(graph)` at its end; `more` are compared too.
///
/// # Safety
/// The image stays mapped and no thread runs its code yet; the callbacks are `extern
/// "system"` functions of those signatures that live as long as the image and do not unwind.
#[cfg(windows)]
pub unsafe fn apply<'a>(base: usize, size: usize, join: &'a Site, end_offset: usize, more: &[&'a Site], on_entry: usize, on_end: usize) -> Result<Patched, &'a Site> {
    use crate::constant_ring::{matches, write_code};
    if !join.bytes.starts_with(&PROLOGUE) || join.bytes.get(end_offset..end_offset + END_STORE.len()) != Some(&END_STORE[..]) {
        return Ok(Patched::Failed("the join's bytes are not the prologue and the end's store"));
    }
    for site in std::iter::once(join).chain(more.iter().copied()) {
        // SAFETY: as the caller says.
        match unsafe { matches(base, size, site.at, site.bytes) } {
            Err(why) => return Ok(Patched::Failed(why)),
            Ok(false) => return Err(site),
            Ok(true) => {}
        }
    }
    let function = base + join.at;
    let at = function + end_offset;
    let Some(stubs) = crate::console_insn::near(function) else {
        return Ok(Patched::Failed("no room for code near the title's"));
    };
    let Some(entry) = entry_stub(stubs, function, on_entry) else {
        return Ok(Patched::Failed("out of reach"));
    };
    let end_at = stubs + entry.len().next_multiple_of(16);
    let (Some(end), Some(to_entry), Some(to_end)) = (end_stub(end_at, at, on_end), rel(function + 5, stubs), rel(at + 5, end_at)) else {
        return Ok(Patched::Failed("out of reach"));
    };
    let mut jump_entry = vec![0xe9];
    jump_entry.extend(to_entry);
    let mut jump_end = vec![0xe9];
    jump_end.extend(to_end);
    jump_end.extend([0x90, 0x90]);
    // SAFETY: our own fresh code memory, which nothing runs yet; then the function's whole
    // instructions (compared above).
    unsafe {
        std::ptr::copy_nonoverlapping(entry.as_ptr(), stubs as *mut u8, entry.len());
        std::ptr::copy_nonoverlapping(end.as_ptr(), end_at as *mut u8, end.len());
        if let Err(why) = write_code(at, &jump_end) {
            return Ok(Patched::Failed(why));
        }
        if let Err(why) = write_code(function, &jump_entry) {
            return Ok(Patched::Failed(why));
        }
    }
    Ok(Patched::Done)
}

/// Reads the switches and places the hooks if asked, saying what was done in one line;
/// `frames` counts the title's frames (for the per-frame figures). A line every 10 s after.
///
/// # Safety
/// As [`apply`].
#[cfg(windows)]
pub unsafe fn apply_asked(base: usize, size: usize, frames: fn() -> u64) -> Mode {
    let mode = asked();
    if mode == Mode::Off {
        return mode;
    }
    let switch = if mode == Mode::Wake { "VICTORY_JOIN_WAKE" } else { "VICTORY_JOIN_REPORT" };
    let entry: extern "system" fn(usize, usize) = entered;
    let end: extern "system" fn(usize) = ended;
    let more: Vec<&Site> = SITES[1..].iter().chain(MORE_SITES.iter()).copied().collect();
    // SAFETY: as the caller says.
    let done = unsafe { apply(base, size, &JOIN, END_OFFSET, &more, entry as usize, end as usize) };
    match done {
        Ok(Patched::Done) => {}
        Err(site) => {
            tracing::warn!(at = format_args!("{:#x}", site.at), "join report ({switch}): not placed, the title's bytes at title+at ({}) are not the ones expected (another build?); the joins are left alone", site.what);
            println!("join report: not placed ({} at title+{:#x} is not the expected code; another build?)", site.what, site.at);
            return Mode::Off;
        }
        Ok(Patched::Differs) => return Mode::Off,
        Ok(Patched::Failed(why)) => {
            tracing::warn!(why, "join report ({switch}): not placed; the joins are left alone");
            return Mode::Off;
        }
    }
    let mut f = 0i64;
    // SAFETY: a plain query.
    unsafe { windows_sys::Win32::System::Performance::QueryPerformanceFrequency(&mut f) };
    FREQ.store((f as u64).max(1000), Relaxed);
    BASE.store(base, Relaxed);
    let _ = FRAMES.set(frames);
    MODE.store(if mode == Mode::Wake { 2 } else { 1 }, Relaxed);
    tracing::info!(
        "join report ({switch}): placed: the task-graph join title+{:#x} and its end title+{:#x} call ours (its bytes, the wake loop's and the pool layout's places compared); \
         main-thread joins (learned at the world join, return title+{MAIN_RETURN:#x}) are timed and the job pools read at their entry; {}; a line every 10 s and at exit",
        JOIN.at,
        JOIN.at + END_OFFSET,
        if mode == Mode::Wake {
            "at the entry of a join that waits, pools 0 and 1 with jobs queued and a worker idle ask the title's wake loop title+0x4da4240 for min(busy + queued, workers), pool 0's excess to its spill pool"
        } else {
            "report only: nothing is woken"
        }
    );
    let _ = std::thread::Builder::new().name("victory-join-report".into()).spawn(|| {
        let mut before = take();
        let mut frames_before = FRAMES.get().map_or(0, |f| f());
        let mut n = 0u64;
        loop {
            n += 1;
            std::thread::sleep(std::time::Duration::from_secs(10));
            let now = take();
            let frames_now = FRAMES.get().map_or(0, |f| f());
            let d: Vec<u64> = now.iter().zip(&before).map(|(a, b)| a.wrapping_sub(*b)).collect();
            if d[1] > 0 {
                // (Every minute the places too, counted since the start.)
                line(&d, frames_now.wrapping_sub(frames_before), " (10 s)", n.is_multiple_of(6));
            }
            before = now;
            frames_before = frames_now;
        }
    });
    mode
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Where the `rel32` that ends at `end` in `site` lands (image offset).
    fn target(site: &Site, end: usize) -> usize {
        let d = i32::from_le_bytes(site.bytes[end - 4..end].try_into().unwrap());
        (site.at as i64 + end as i64 + i64::from(d)) as usize
    }

    #[test]
    fn join_switches_are_read() {
        assert_eq!(mode_from(None, None), Mode::Off);
        assert_eq!(mode_from(Some("1"), None), Mode::Report);
        assert_eq!(mode_from(Some(" on "), Some("0")), Mode::Report);
        assert_eq!(mode_from(Some("0"), None), Mode::Off);
        assert_eq!(mode_from(Some("yes"), Some("")), Mode::Off);
        assert_eq!(mode_from(None, Some("1")), Mode::Wake, "the wake reports too");
        assert_eq!(mode_from(Some("1"), Some("1")), Mode::Wake);
    }

    #[test]
    fn join_places_are_the_ones_the_layout_names() {
        // The join: its prologue, the end's store at +0x50, the jz at +0x3c to it, the jmp
        // after it back to the reset at +0x0c, the wait's call to +0x1784d0.
        assert!(JOIN.bytes.starts_with(&PROLOGUE));
        assert_eq!(JOIN.bytes.len(), 97);
        assert_eq!(&JOIN.bytes[END_OFFSET..END_OFFSET + 7], &END_STORE);
        assert_eq!(&JOIN.bytes[0x3c..0x3e], &[0x74, 0x12]);
        assert_eq!(0x3e + 0x12, END_OFFSET);
        assert_eq!(JOIN.bytes[END_OFFSET + 7], 0xeb);
        assert_eq!(END_OFFSET as i64 + 9 + i64::from(JOIN.bytes[END_OFFSET + 8] as i8), 0x0c);
        assert_eq!(target(&JOIN, 0x4d), 0x17_84d0);
        // The count +0x48 read first; the graph's event +0x50 waited on.
        assert_eq!(&JOIN.bytes[5..8], &[0x8b, 0x41, 0x48]);
        assert_eq!(&JOIN.bytes[0x3e..0x42], &[0x48, 0x8b, 0x41, 0x50]);
        // The world join calls the join; its return is the main thread's mark.
        assert_eq!(target(&MAIN_CALL, 5), JOIN.at);
        assert_eq!(MAIN_CALL.at + 5, MAIN_RETURN);
        // The pools: `lea rcx, [+0x71bfd00]` and a shift by 6 (0x40 each).
        assert_eq!(target(&CREATE_POOL, 14), POOLS);
        assert_eq!(&CREATE_POOL.bytes[14..18], &[0x48, 0xc1, 0xe0, 0x06]);
        assert_eq!(1 << 6, POOL_STRIDE);
        // The signal calls the wake, and jumps to it for the spill pool at +0x28.
        assert_eq!(target(&SIGNAL, 0x18), WAKE.at);
        assert_eq!(target(&SIGNAL, 0x3c), WAKE.at);
        assert_eq!(&SIGNAL.bytes[0x18..0x1b], &[0x2b, 0x77, 0x14]);
        assert_eq!(&SIGNAL.bytes[0x1f..0x23], &[0x48, 0x8b, 0x4f, 0x28]);
        // The wake: workers +0x14, records 0x40 apart, busy +0x10, event +0x18 (rbx 0x10, +8).
        assert_eq!(&WAKE.bytes[10..13], &[0x8b, 0x71, 0x14]);
        assert_eq!(&WAKE.bytes[0x1d..0x21], &[0x49, 0xc1, 0xe0, 0x06]);
        assert_eq!(&WAKE.bytes[0x30..0x35], &[0x46, 0x8b, 0x54, 0x08, 0x10]);
        assert_eq!(&WAKE.bytes[0x4a..0x4f], &[0xbb, 0x10, 0x00, 0x00, 0x00]);
        assert_eq!(&WAKE.bytes[0x67..0x6c], &[0x48, 0x8b, 0x44, 0x18, 0x08]);
        // The pool's making: index +0x10, levels +0x18, workers +0x14, 0x6008 bytes a level,
        // queues +8, records +0, +0x28 from +0x30.
        assert_eq!(&INIT_POOL.bytes[0x16..0x19], &[0x89, 0x51, 0x10]);
        assert_eq!(&INIT_POOL.bytes[0x29..0x2d], &[0x44, 0x89, 0x61, 0x18]);
        assert_eq!(&INIT_POOL.bytes[0x3d..0x40], &[0x89, 0x59, 0x14]);
        assert_eq!(u32::from_le_bytes(INIT_POOL.bytes[0x39..0x3d].try_into().unwrap()) as usize, LEVEL_LEN);
        assert_eq!(&INIT_POOL_ARRAYS.bytes[9..13], &[0x4c, 0x89, 0x7f, 0x08]);
        assert_eq!(&INIT_POOL_ARRAYS.bytes[0x15..0x18], &[0x48, 0x89, 0x07]);
        assert_eq!(&INIT_POOL_ARRAYS.bytes[0x24..0x28], &[0x48, 0x89, 0x47, 0x28]);
        assert_eq!(u32::from_le_bytes(POOL_POP.bytes[0x13..0x17].try_into().unwrap()) as usize, LEVEL_LEN);
        // A worker clears its busy flag (+0x10) before it parks.
        assert_eq!(&WORKER_PARK.bytes[0x17..0x1c], &[0x31, 0xc0, 0x87, 0x46, 0x10]);
    }

    #[test]
    fn join_places_do_not_overlap() {
        let mut all: Vec<(usize, usize)> = SITES.iter().chain(MORE_SITES.iter()).map(|s| (s.at, s.bytes.len())).collect();
        all.sort_unstable();
        for w in all.windows(2) {
            assert!(w[0].0 + w[0].1 <= w[1].0, "{:x?}", w);
        }
    }

    #[test]
    fn pools_are_counted_as_the_title_counts_them() {
        assert_eq!(queued_from(&[(5, 2), (0, 0), (1, u32::MAX)]), 5, "a cursor wraps");
        assert_eq!(queued_from(&[(2, 5)]), 0, "a pair read in a move counts nothing");
        let p = PoolState { workers: 8, busy: 6, queued: 1 };
        assert!(p.late());
        assert_eq!(p.ask(), Some(7));
        assert_eq!(PoolState { workers: 8, busy: 6, queued: 5 }.ask(), Some(8), "at most the workers");
        assert_eq!(PoolState { workers: 8, busy: 8, queued: 5 }.ask(), None, "all busy: nobody to wake");
        assert!(!PoolState { workers: 8, busy: 8, queued: 5 }.late());
        assert_eq!(PoolState { workers: 8, busy: 2, queued: 0 }.ask(), None, "nothing queued: no call");
        assert!(!PoolState { workers: 8, busy: 2, queued: 0 }.late());
    }

    #[test]
    fn join_stubs_call_then_go_on() {
        let code = entry_stub(0x1000, 0x5000, 0x1122_3344_5566_7788).unwrap();
        assert_eq!(&code[10..15], &[0x48, 0x8b, 0x54, 0x24, 0x48], "the return address as the second argument");
        assert_eq!(u64::from_le_bytes(code[17..25].try_into().unwrap()), 0x1122_3344_5566_7788);
        assert_eq!(&code[37..42], &PROLOGUE);
        assert_eq!(0x1000 + code.len() as i64 + i64::from(i32::from_le_bytes(code[43..47].try_into().unwrap())), 0x5005);
        let code = end_stub(0x2000, 0x5050, 0x1122_3344_5566_7788).unwrap();
        assert_eq!(code[0], 0x51, "push rcx first");
        let store = code.len() - 12;
        assert_eq!(&code[store..store + 7], &END_STORE);
        assert_eq!(0x2000 + code.len() as i64 + i64::from(i32::from_le_bytes(code[code.len() - 4..].try_into().unwrap())), 0x5057);
    }

    #[cfg(windows)]
    #[test]
    fn the_patched_join_calls_ours_at_its_entry_and_its_end() {
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree};
        static ENTRY: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];
        static END: AtomicUsize = AtomicUsize::new(0);
        static ORDER: AtomicUsize = AtomicUsize::new(0);
        static COUNT_AT_END: AtomicUsize = AtomicUsize::new(0);
        extern "system" fn on_entry(graph: usize, ret: usize) {
            ENTRY[0].store(graph, SeqCst);
            ENTRY[1].store(ret, SeqCst);
            ORDER.store(1, SeqCst);
        }
        extern "system" fn on_end(graph: usize) {
            // SAFETY: the test's graph, whose count the end then clears.
            COUNT_AT_END.store(unsafe { ((graph + 0x48) as *const u32).read() } as usize, SeqCst);
            END.store(graph, SeqCst);
            ORDER.fetch_add(1, SeqCst);
        }
        // A fake join of the same shape: `push rsi ; sub rsp, 20h ; mov dword [rcx+48h], 0 ;
        // jmp +0 ; lea rax, [rcx+rdx] ; add rsp, 20h ; pop rsi ; ret`, the end at +5.
        let body: &'static [u8] = &[
            0x56, 0x48, 0x83, 0xec, 0x20, 0xc7, 0x41, 0x48, 0x00, 0x00, 0x00, 0x00, 0xeb, 0x00, 0x48, 0x8d, 0x04, 0x11, 0x48, 0x83, 0xc4, 0x20, 0x5e,
            0xc3,
        ];
        let site = Site { at: 0x100, what: "test join", bytes: body };
        let other = Site { at: 0x200, what: "test other", bytes: &[1, 2, 3] };
        // SAFETY: fresh memory of our own, written and run inside it.
        unsafe {
            let image = VirtualAlloc(std::ptr::null(), 0x10000, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) as *mut u8;
            assert!(!image.is_null());
            let base = image as usize;
            let run: extern "system" fn(usize, usize) -> usize = std::mem::transmute(image.add(0x100));
            let (entry, end) = (on_entry as extern "system" fn(usize, usize) as usize, on_end as extern "system" fn(usize) as usize);
            std::ptr::copy_nonoverlapping(body.as_ptr(), image.add(0x100), body.len());
            // Another place differs: refused, nothing written.
            assert!(matches!(apply(base, 0x10000, &site, 5, &[&other], entry, end), Err(s) if s.at == 0x200));
            assert_eq!(*image.add(0x100), 0x56);
            std::ptr::copy_nonoverlapping([1u8, 2, 3].as_ptr(), image.add(0x200), 3);
            let graph = vec![0u32; 32];
            let g = graph.as_ptr() as usize;
            assert!(matches!(apply(base, 0x10000, &site, 5, &[&other], entry, end), Ok(Patched::Done)));
            assert_eq!(*image.add(0x100), 0xe9);
            assert_eq!(&std::slice::from_raw_parts(image.add(0x105), 7)[5..], &[0x90, 0x90]);
            ((g + 0x48) as *mut u32).write(5);
            assert_eq!(run(g, 7), g + 7, "the join ran with its arguments");
            assert_eq!(ENTRY[0].load(SeqCst), g);
            assert_ne!(ENTRY[1].load(SeqCst), 0, "a return address");
            assert_eq!(END.load(SeqCst), g);
            assert_eq!(ORDER.load(SeqCst), 2, "the entry first, the end after");
            assert_eq!(COUNT_AT_END.load(SeqCst), 5, "ours ran before the end's store");
            assert_eq!(((g + 0x48) as *const u32).read(), 0, "the end's store done");
            // Placed once: the head is a jump now.
            assert!(matches!(apply(base, 0x10000, &site, 5, &[], entry, end), Err(s) if s.at == 0x100));
            // Outside the image: refused.
            assert!(matches!(apply(base, 0x110, &site, 5, &[], entry, end), Ok(Patched::Failed(_))));
            // A join whose end is not the store: refused before anything is read.
            assert!(matches!(apply(base, 0x10000, &site, 4, &[], entry, end), Ok(Patched::Failed(_))));
            drop(graph);
            VirtualFree(image.cast(), 0, MEM_RELEASE);
        }
    }
}
