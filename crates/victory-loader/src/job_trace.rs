//! The title's jobs counted by pool and function (`VICTORY_JOB_TRACE=1`, off by default;
//! nothing is patched without it). A diagnostic: where the job workers' time goes, and which
//! job functions read the worker's own index or its pool's.
//!
//! What the title does (game_scarlett_master.exe 1.0.2.1, image offsets, names ours; see
//! [`crate::join_report`] for the pools):
//!
//! - The job worker (+0x221c1f0) runs a job at +0x221c292: `movzx r13d, byte [rbx+0bh]` (the
//!   job's pool), `mov rcx, rbx`, `call [rbx]` (the job's function, the record as its argument;
//!   `al` says whether it finished). Nothing jumps into those ten bytes.
//! - At its start a worker stores its index in its pool (0 up in every pool) at TLS +0x530 and
//!   its pool's index at +0x534; other threads keep the template's -1 and 4. Two getters read
//!   them, `+0x502fd60` and `+0x51f71b0` (`mov rax, gs:[58h] ; mov rax, [rax] ; mov eax,
//!   [rax+530h/534h] ; ret`), and nothing else does. The index selects per-worker state: the
//!   scope slots read (+0x502fd30), set (+0x2531e0) and cleared (+0x5104c50), and the 8-entry
//!   mode array set (+0xc48bd0, +0x3509850) and read (+0x52e3b40). The pool's index is compared
//!   with 1 (+0x614560, +0x1be37f0, +0x26777b0, +0x52a8270) and picks a per-pool context
//!   (+0x51f7160).
//!
//! The trace: those ten bytes become a jump to code that does the first two instructions and
//! calls [`ran`] with the job, which calls the job's function (timed, or every n-th timed with
//! `VICTORY_JOB_TRACE=n`) and counts it per thread by function. Both getters' first
//! instruction (nine bytes) becomes a jump to code that keeps the volatile registers, tells
//! [`noted`] its return address, does the instruction and goes back: a job that asks for the
//! worker's index or pool on its worker thread gets the asking place's bit. All five places
//! are compared byte for byte first; another build is left alone and said so in one line.
//!
//! A line per pool every 30 s (`job trace (30 s)`: every function that ran, with its jobs, ms
//! and bits) and the 25 costliest per pool at exit.
//!
//! The timeline (`VICTORY_JOIN_TIMELINE=<n>[,<s>]`, 1-200 joins from `s` seconds on, off by default; it places the trace and
//! the join report too): every job run is kept with its start and end, and every push of a
//! job into a pool's queues (`+0x4da41a0(queues, job)`, which all pushes go through: the
//! title's submit +0x50f6bb0, the worker's dependents and requeue, the batch submit) with the
//! job pushed, its pool byte and the job the pushing thread ran then (or had just finished,
//! in the worker loop after a job), in a ring per thread. For the first `n` world joins (the
//! main thread's, return +0x67b779) longer than 12 ms, the records from 30 ms before the
//! join's entry to 2 ms after its end are written to `join-timeline.txt` beside the log
//! (`VICTORY_LOG_FILE`); then the recording stops.

use std::cell::Cell;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::Acquire, Ordering::Relaxed, Ordering::Release, fence};

use crate::join_report::{Site, rel, ticks};
pub use crate::title_quality::Patched;

/// The worker's run of a job, from the dependents' copy to the test of what it returned;
/// [`CALL_PATCH`] bytes in are the ten replaced.
pub const JOB_CALL: Site = Site {
    at: 0x221_c26d,
    what: "the job worker's call of a job",
    bytes: &[
        0x44, 0x0f, 0xb6, 0x63, 0x0a, 0x4d, 0x85, 0xe4, 0x74, 0x17, 0x31, 0xc0, 0x48, 0x8b, 0x4c, 0xc3, //
        0x10, 0x48, 0x89, 0x4c, 0xc4, 0x30, 0x0f, 0x18, 0x01, 0x48, 0xff, 0xc0, 0x49, 0x39, 0xc4, 0x75, //
        0xeb, 0x0f, 0xb6, 0x6b, 0x0d, 0x44, 0x0f, 0xb6, 0x6b, 0x0b, 0x48, 0x89, 0xd9, 0xff, 0x13, 0x45, //
        0x89, 0xee, 0x41, 0xc1, 0xe6, 0x06, 0x4d, 0x01, 0xfe, 0x84, 0xc0, 0x0f, 0x84, 0x88, 0x00, 0x00, //
        0x00,
    ],
};
/// Where in [`JOB_CALL`] the replaced bytes start.
pub const CALL_PATCH: usize = 0x25;
/// `movzx r13d, byte [rbx+0bh] ; mov rcx, rbx ; call [rbx]`.
pub const CALL_BYTES: [u8; 10] = [0x44, 0x0f, 0xb6, 0x6b, 0x0b, 0x48, 0x89, 0xd9, 0xff, 0x13];

/// The getter of the worker's index in its pool (TLS +0x530).
pub const INDEX_GET: Site = Site {
    at: 0x502_fd60,
    what: "the worker index getter",
    bytes: &[0x65, 0x48, 0x8b, 0x04, 0x25, 0x58, 0x00, 0x00, 0x00, 0x48, 0x8b, 0x00, 0x8b, 0x80, 0x30, 0x05, 0x00, 0x00, 0xc3],
};
/// The getter of the worker's pool index (TLS +0x534).
pub const POOL_GET: Site = Site {
    at: 0x51f_71b0,
    what: "the worker pool getter",
    bytes: &[0x65, 0x48, 0x8b, 0x04, 0x25, 0x58, 0x00, 0x00, 0x00, 0x48, 0x8b, 0x00, 0x8b, 0x80, 0x34, 0x05, 0x00, 0x00, 0xc3],
};
/// The getters' first instruction, `mov rax, gs:[58h]`, done again by the stubs.
pub const GET_HEAD: usize = 9;

/// The places that ask for the index (return addresses), in bit order, then those that ask
/// for the pool; any other asker of either gets [`OTHER_INDEX`] / [`OTHER_POOL`].
pub const ASKERS: [(usize, &str); 11] = [
    (0x502_fd3d, "scope read"),
    (0x25_31ef, "scope set"),
    (0x510_4c5d, "scope cleared"),
    (0xc4_8bd9, "mode 3 set"),
    (0x350_985c, "mode set"),
    (0x52e_3b49, "mode read"),
    (0x61_4578, "pool is 1"),
    (0x1be_380f, "pool is 1"),
    (0x267_77c8, "pool is 1"),
    (0x51f_7190, "pool context"),
    (0x52a_828a, "pool is 1"),
];
pub const OTHER_INDEX: u32 = 1 << 14;
pub const OTHER_POOL: u32 = 1 << 15;
/// The bits of the per-worker state (scope and mode): the index askers.
pub const WORKER_STATE: u32 = 0x3f | OTHER_INDEX;

/// The bit of an asker at `ret` (image offset) of the index (`pool` false) or the pool.
pub fn asker_bit(ret: usize, pool: bool) -> u32 {
    let (from, to) = if pool { (6, ASKERS.len()) } else { (0, 6) };
    (from..to).find(|&k| ASKERS[k].0 == ret).map_or(if pool { OTHER_POOL } else { OTHER_INDEX }, |k| 1 << k)
}

/// `VICTORY_JOB_TRACE`: `1` (or `on`) times every job, `n` (2-4096) every n-th; else off.
pub fn every_from(v: Option<&str>) -> Option<u32> {
    let v = v?.trim();
    if v.eq_ignore_ascii_case("on") {
        return Some(1);
    }
    v.parse::<u32>().ok().filter(|n| (1..=4096).contains(n))
}

/// `VICTORY_JOIN_TIMELINE=<n>[,<s>]`: the long world joins to keep, 1-200, and the seconds
/// after the start before the first is kept (0-3600, 0 if not given); else off.
pub fn timeline_from(v: Option<&str>) -> Option<(u32, u32)> {
    let (n, after) = match v?.split_once(',') {
        Some((n, s)) => (n, s.trim().parse::<u32>().ok().filter(|s| *s <= 3600)?),
        None => (v?, 0),
    };
    let n = n.trim().parse::<u32>().ok().filter(|n| (1..=200).contains(n))?;
    Some((n, after))
}

/// The push of a job into a pool's queues (`rcx` the queues, `rdx` the job): its level byte
/// +0xc picks the queue. Two instructions replayed (eleven bytes), nothing jumps into them.
pub const PUSH: Site = Site {
    at: 0x4da_41a0,
    what: "the job queue push",
    bytes: &[0x0f, 0xb6, 0x42, 0x0c, 0x48, 0x69, 0xc0, 0x08, 0x60, 0x00, 0x00, 0x48, 0x01, 0xc1, 0xe9, 0x0d, 0x00, 0x00, 0x00],
};
/// The push's first two instructions, done again by the stub.
pub const PUSH_HEAD: usize = 11;

const ENTRIES: usize = 1024;
/// Timeline records kept per thread (about 250 ms of a pool 0 worker's jobs and pushes).
const RING: usize = 16384;
const RUN: u64 = 1;
const PUSHED: u64 = 2;

/// A timeline record, written by its thread only: `seq` is 0 while it is written, then the
/// record's number.
#[derive(Default)]
struct Rec {
    seq: AtomicU64,
    kind: AtomicU64,
    t0: AtomicU64,
    t1: AtomicU64,
    job: AtomicU64,
    x: AtomicU64,
}

/// A job function's counts on one thread (written by that thread only).
#[derive(Default)]
struct Entry {
    function: AtomicUsize,
    jobs: AtomicU64,
    timed: AtomicU64,
    ticks: AtomicU64,
    users: AtomicU32,
}

/// One worker thread's counts.
struct Table {
    pool: u32,
    worker: i32,
    thread: u32,
    entries: Box<[Entry]>,
    /// The timeline's records (empty without `VICTORY_JOIN_TIMELINE`) and the last one's
    /// number.
    ring: Box<[Rec]>,
    head: AtomicU64,
    /// Functions past the table's room.
    spill: Entry,
    /// The getters' calls seen on this thread inside a job.
    notes: AtomicU64,
}

fn bump(c: &AtomicU64, v: u64) {
    c.store(c.load(Relaxed).wrapping_add(v), Relaxed);
}

impl Table {
    fn new(pool: u32, worker: i32, thread: u32, ring: usize) -> Table {
        Table {
            pool,
            worker,
            thread,
            entries: (0..ENTRIES).map(|_| Entry::default()).collect(),
            ring: (0..ring).map(|_| Rec::default()).collect(),
            head: AtomicU64::new(0),
            spill: Entry::default(),
            notes: AtomicU64::new(0),
        }
    }

    /// A timeline record (this thread's own table only).
    fn put(&self, kind: u64, t0: u64, t1: u64, job: u64, x: u64) {
        if self.ring.is_empty() {
            return;
        }
        let n = self.head.load(Relaxed) + 1;
        self.head.store(n, Relaxed);
        let r = &self.ring[n as usize % self.ring.len()];
        r.seq.store(0, Relaxed);
        fence(Release);
        r.kind.store(kind, Relaxed);
        r.t0.store(t0, Relaxed);
        r.t1.store(t1, Relaxed);
        r.job.store(job, Relaxed);
        r.x.store(x, Relaxed);
        r.seq.store(n, Release);
    }

    /// The records whose time falls in `lo..=hi` (a run's span meets it), read while the
    /// thread writes on: (kind, t0, t1, job, x).
    fn records(&self, lo: u64, hi: u64) -> Vec<[u64; 5]> {
        let mut out = Vec::new();
        for r in self.ring.iter() {
            let s1 = r.seq.load(Acquire);
            if s1 == 0 {
                continue;
            }
            let v = [r.kind.load(Relaxed), r.t0.load(Relaxed), r.t1.load(Relaxed), r.job.load(Relaxed), r.x.load(Relaxed)];
            fence(Acquire);
            if r.seq.load(Relaxed) != s1 {
                continue;
            }
            let (from, to) = if v[0] & 0xff == RUN { (v[1], v[2]) } else { (v[1], v[1]) };
            if to >= lo && from <= hi {
                out.push(v);
            }
        }
        out.sort_by_key(|v| v[1]);
        out
    }

    /// The entry of `function` (made if new; the spill when the table is full).
    fn entry(&self, function: usize) -> &Entry {
        let start = ((function >> 4).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 54) % ENTRIES;
        for k in 0..ENTRIES {
            let e = &self.entries[(start + k) % ENTRIES];
            let f = e.function.load(Relaxed);
            if f == function {
                return e;
            }
            if f == 0 {
                e.function.store(function, Release);
                return e;
            }
        }
        &self.spill
    }
}

static TABLES: Mutex<Vec<&'static Table>> = Mutex::new(Vec::new());
static BASE: AtomicUsize = AtomicUsize::new(0);
static SIZE: AtomicUsize = AtomicUsize::new(0);
static EVERY: AtomicU32 = AtomicU32::new(0);
static FRAMES: OnceLock<fn() -> u64> = OnceLock::new();
static FREQ: AtomicU64 = AtomicU64::new(1);
/// A query of the counter's cost, in ticks a thousand (measured at install).
static QUERY_COST: AtomicU64 = AtomicU64::new(0);
/// The timeline records (asked and not yet done).
static TIMELINE: AtomicBool = AtomicBool::new(false);
/// Long world joins still to keep.
static LEFT: AtomicU32 = AtomicU32::new(0);
/// No join is kept before this (ticks).
static FROM: AtomicU64 = AtomicU64::new(0);
/// Long world joins to write: (entry, end) ticks.
static ASKED: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());

thread_local! {
    static MINE: Cell<*const Table> = const { Cell::new(std::ptr::null()) };
    static NOW: Cell<*const Entry> = const { Cell::new(std::ptr::null()) };
    static COUNT: Cell<u32> = const { Cell::new(0) };
    /// The job this thread runs (0 outside one) and the last it finished.
    static CUR: Cell<usize> = const { Cell::new(0) };
    static LAST: Cell<usize> = const { Cell::new(0) };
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

/// This worker's table, made at its first job (its index and pool asked of the title's
/// getters, outside any job).
fn table() -> &'static Table {
    let t = MINE.with(Cell::get);
    if !t.is_null() {
        // SAFETY: leaked below, never freed.
        return unsafe { &*t };
    }
    let base = BASE.load(Relaxed);
    let (pool, worker) = if base == 0 {
        (u32::MAX, -1)
    } else {
        // SAFETY: the title's two getters (compared at install), plain reads of its TLS on
        // this thread.
        unsafe {
            let pool: extern "system" fn() -> u32 = std::mem::transmute(base + POOL_GET.at);
            let worker: extern "system" fn() -> i32 = std::mem::transmute(base + INDEX_GET.at);
            (pool(), worker())
        }
    };
    let thread = thread_id();
    let t: &'static Table = Box::leak(Box::new(Table::new(pool, worker, thread, if TIMELINE.load(Relaxed) { RING } else { 0 })));
    if base != 0 {
        tracing::info!("job trace: thread {thread} is pool {pool}'s worker {worker} (pool 4, worker -1: not a job worker)");
    }
    TABLES.lock().unwrap_or_else(|e| e.into_inner()).push(t);
    MINE.with(|m| m.set(t));
    t
}

/// The worker's call of a job (from the stub at +0x221c292): the job's function run as the
/// title runs it, counted.
pub extern "system" fn ran(job: usize) -> u8 {
    // SAFETY: the title's job record, whose first field is its function (`call [rbx]`).
    let function = unsafe { (job as *const usize).read() };
    // SAFETY: the record's pool byte (+0xb, read by the worker just before).
    let pool = unsafe { ((job + 0x0b) as *const u8).read() };
    let t = table();
    let e: &Entry = t.entry(function);
    let before = NOW.with(|n| n.replace(e));
    let outer = CUR.with(|c| c.replace(job));
    let n = COUNT.with(|c| {
        let n = c.get();
        c.set(n.wrapping_add(1));
        n
    });
    let every = EVERY.load(Relaxed).max(1);
    let timed = n.is_multiple_of(every);
    let timeline = TIMELINE.load(Relaxed);
    let t0 = if timed || timeline { ticks() } else { 0 };
    // SAFETY: what the title's `call [rbx]` calls, with the record as its argument.
    let finished = unsafe { std::mem::transmute::<usize, extern "system" fn(usize) -> u8>(function)(job) };
    let t1 = if timed || timeline { ticks() } else { 0 };
    if timed {
        bump(&e.ticks, t1.wrapping_sub(t0));
        bump(&e.timed, 1);
    }
    if timeline {
        t.put(RUN | u64::from(pool) << 8 | u64::from(finished != 0) << 16, t0, t1, job as u64, function as u64);
    }
    bump(&e.jobs, 1);
    NOW.with(|n| n.set(before));
    CUR.with(|c| c.set(outer));
    LAST.with(|l| l.set(job));
    finished
}

fn note(ret: usize, pool: bool) {
    let e = NOW.with(Cell::get);
    if e.is_null() {
        return;
    }
    // SAFETY: the entry of the job this thread runs (leaked tables).
    let e = unsafe { &*e };
    let bit = asker_bit(ret.wrapping_sub(BASE.load(Relaxed)), pool);
    let u = e.users.load(Relaxed);
    if u & bit == 0 {
        e.users.store(u | bit, Relaxed);
    }
    if let Some(t) = MINE.with(|m| (!m.get().is_null()).then_some(m.get())) {
        // SAFETY: as above.
        bump(unsafe { &(*t).notes }, 1);
    }
}

/// The push's stub (`rcx` the queues, `rdx` the job): kept in the timeline with the job this
/// thread runs (inside it) or last finished.
pub extern "system" fn pushed(_queues: usize, job: usize) {
    if !TIMELINE.load(Relaxed) || job == 0 {
        return;
    }
    // SAFETY: the job record the title pushes (it reads its level byte +0xc next).
    let pool = unsafe { ((job + 0x0b) as *const u8).read() };
    let cur = CUR.with(Cell::get);
    let (parent, inside) = if cur != 0 { (cur, 1u64) } else { (LAST.with(Cell::get), 0) };
    table().put(PUSHED | u64::from(pool) << 8 | inside << 16, ticks(), 0, job as u64, parent as u64);
}

/// From the join report: a world join of the main thread from `start` to `end` (ticks) was
/// longer than 12 ms; kept if the timeline wants more.
pub fn long_join(start: u64, end: u64) {
    if !TIMELINE.load(Relaxed) || start < FROM.load(Relaxed) || LEFT.fetch_update(Relaxed, Relaxed, |n| n.checked_sub(1)).is_err() {
        return;
    }
    ASKED.lock().unwrap_or_else(|e| e.into_inner()).push((start, end));
}

/// The index getter's stub: asked from `ret`.
pub extern "system" fn noted_index(ret: usize) {
    note(ret, false);
}

/// The pool getter's stub: asked from `ret`.
pub extern "system" fn noted_pool(ret: usize) {
    note(ret, true);
}

/// The job call's stub at `stub`: the replaced `movzx r13d, byte [rbx+0bh] ; mov rcx, rbx`,
/// `mov rax, ran ; call rax` (the stack is as at the title's call), `jmp` back behind the ten
/// bytes.
fn call_stub(stub: usize, back: usize, ran: usize) -> Option<Vec<u8>> {
    let mut code = CALL_BYTES[..8].to_vec();
    code.extend([0x48, 0xb8]);
    code.extend((ran as u64).to_le_bytes());
    code.extend([0xff, 0xd0, 0xe9]);
    let end = stub + code.len() + 4;
    code.extend(rel(end, back)?);
    Some(code)
}

/// A getter's stub at `stub`: `push rcx, rdx, r8-r11 ; sub rsp, 88h`, xmm0-5 kept, `mov rcx,
/// [rsp+0b8h]` (the return address), `mov rax, noted ; call rax`, all put back, the getter's
/// first instruction `head` as it is in memory, `jmp` to `getter + head.len()`. (At a
/// function's entry the stack is 8 off 16; six pushes and 88h make the call's aligned.) A head
/// the loader's TLS pass rewrote (`call thunk ; nop4`, see `crate::tls`) is done as a `call` of
/// the same thunk from here.
fn get_stub(stub: usize, getter: usize, head: &[u8], noted: usize) -> Option<Vec<u8>> {
    entry_stub(stub, getter, head, noted, true)
}

/// The stub of [`get_stub`]; `ret` false leaves `rcx` and `rdx` as the function got them (its
/// arguments) for the callback instead of the return address.
fn entry_stub(stub: usize, getter: usize, head: &[u8], noted: usize, ret: bool) -> Option<Vec<u8>> {
    let mut code = vec![0x51, 0x52, 0x41, 0x50, 0x41, 0x51, 0x41, 0x52, 0x41, 0x53, 0x48, 0x81, 0xec, 0x88, 0x00, 0x00, 0x00];
    for x in 0..6u8 {
        code.extend([0x0f, 0x11, 0x44 | (x << 3), 0x24, 0x20 + 0x10 * x]);
    }
    if ret {
        code.extend([0x48, 0x8b, 0x8c, 0x24, 0xb8, 0x00, 0x00, 0x00]);
    }
    code.extend([0x48, 0xb8]);
    code.extend((noted as u64).to_le_bytes());
    code.extend([0xff, 0xd0]);
    for x in 0..6u8 {
        code.extend([0x0f, 0x10, 0x44 | (x << 3), 0x24, 0x20 + 0x10 * x]);
    }
    code.extend([0x48, 0x81, 0xc4, 0x88, 0x00, 0x00, 0x00, 0x41, 0x5b, 0x41, 0x5a, 0x41, 0x59, 0x41, 0x58, 0x5a, 0x59]);
    if head.len() >= GET_HEAD && head[0] == 0xe8 && head[5..GET_HEAD] == [0x0f, 0x1f, 0x40, 0x00] {
        let thunk = (getter as i64 + 5 + i64::from(i32::from_le_bytes(head[1..5].try_into().ok()?))) as usize;
        code.push(0xe8);
        let end = stub + code.len() + 4;
        code.extend(rel(end, thunk)?);
    } else {
        code.extend(head);
    }
    code.push(0xe9);
    let end = stub + code.len() + 4;
    code.extend(rel(end, getter + head.len())?);
    Some(code)
}

/// Places the three hooks in the image of `size` bytes at `base`: the job call in `call`
/// (`CALL_BYTES` at `call.at + patch`) calls `ran(job)`; each getter ([`GET_HEAD`] bytes replayed)
/// calls its `noted(return address)` first. All three places are compared first.
///
/// # Safety
/// The image stays mapped and no thread runs its code yet; the callbacks are `extern "system"`
/// functions of those signatures that live as long as the image and do not unwind.
#[cfg(windows)]
pub unsafe fn apply<'a>(base: usize, size: usize, call: &'a Site, patch: usize, getters: [&'a Site; 2], ran: usize, noted: [usize; 2]) -> Result<Patched, &'a Site> {
    use crate::constant_ring::write_code;
    let head = GET_HEAD;
    if call.bytes.get(patch..patch + CALL_BYTES.len()) != Some(&CALL_BYTES[..]) || getters.iter().any(|g| g.bytes.len() < head) {
        return Ok(Patched::Failed("the places' bytes are not the call and two getters"));
    }
    for site in std::iter::once(call).chain(getters) {
        if site.at.checked_add(site.bytes.len()).is_none_or(|end| end > size) {
            return Ok(Patched::Failed("outside the image"));
        }
        // SAFETY: inside the mapped image (checked above).
        let live = unsafe { std::slice::from_raw_parts((base + site.at) as *const u8, site.bytes.len()) };
        // The getters' TLS loads may be the loader's rewrite of them.
        if !crate::tls::same_code(live, site.bytes) {
            return Err(site);
        }
    }
    let at = base + call.at + patch;
    let Some(stubs) = crate::console_insn::near(at) else {
        return Ok(Patched::Failed("no room for code near the title's"));
    };
    let mut place = stubs;
    let mut writes: Vec<(usize, Vec<u8>, usize, Vec<u8>)> = Vec::new();
    let Some(code) = call_stub(place, at + CALL_BYTES.len(), ran) else {
        return Ok(Patched::Failed("out of reach"));
    };
    let mut jump = vec![0xe9];
    let Some(r) = rel(at + 5, place) else {
        return Ok(Patched::Failed("out of reach"));
    };
    jump.extend(r);
    jump.extend([0x90; 5]);
    let next = place + code.len().next_multiple_of(16);
    writes.push((place, code, at, jump));
    place = next;
    for (g, noted) in getters.iter().zip(noted) {
        let function = base + g.at;
        // SAFETY: compared above.
        let live = unsafe { std::slice::from_raw_parts(function as *const u8, head) };
        let (Some(code), Some(r)) = (get_stub(place, function, live, noted), rel(function + 5, place)) else {
            return Ok(Patched::Failed("out of reach"));
        };
        let mut jump = vec![0xe9];
        jump.extend(r);
        jump.extend(std::iter::repeat_n(0x90, head - 5));
        let next = place + code.len().next_multiple_of(16);
        writes.push((place, code, function, jump));
        place = next;
    }
    // SAFETY: our own fresh code memory, which nothing runs yet; then the title's whole
    // instructions (compared above).
    unsafe {
        for (stub, code, _, _) in &writes {
            std::ptr::copy_nonoverlapping(code.as_ptr(), *stub as *mut u8, code.len());
        }
        for (_, _, at, jump) in &writes {
            if let Err(why) = write_code(*at, jump) {
                return Ok(Patched::Failed(why));
            }
        }
    }
    Ok(Patched::Done)
}

/// Places the push hook: the push `site` ([`PUSH_HEAD`] bytes replayed) calls
/// `pushed(queues, job)` first. Compared first.
///
/// # Safety
/// As [`apply`].
#[cfg(windows)]
pub unsafe fn apply_push(base: usize, size: usize, site: &Site, pushed: usize) -> Result<Patched, &Site> {
    use crate::constant_ring::write_code;
    if site.bytes.len() < PUSH_HEAD {
        return Ok(Patched::Failed("the push's bytes are short"));
    }
    if site.at.checked_add(site.bytes.len()).is_none_or(|end| end > size) {
        return Ok(Patched::Failed("outside the image"));
    }
    let function = base + site.at;
    // SAFETY: inside the mapped image (checked above).
    let live = unsafe { std::slice::from_raw_parts(function as *const u8, site.bytes.len()) };
    if live != site.bytes {
        return Err(site);
    }
    let Some(place) = crate::console_insn::near(function) else {
        return Ok(Patched::Failed("no room for code near the title's"));
    };
    let (Some(code), Some(r)) = (entry_stub(place, function, &live[..PUSH_HEAD], pushed, false), rel(function + 5, place)) else {
        return Ok(Patched::Failed("out of reach"));
    };
    let mut jump = vec![0xe9];
    jump.extend(r);
    jump.extend(std::iter::repeat_n(0x90, PUSH_HEAD - 5));
    // SAFETY: our own fresh code memory, then the title's two whole instructions (compared).
    unsafe {
        std::ptr::copy_nonoverlapping(code.as_ptr(), place as *mut u8, code.len());
        if let Err(why) = write_code(function, &jump) {
            return Ok(Patched::Failed(why));
        }
    }
    Ok(Patched::Done)
}

/// The timeline file: beside `VICTORY_LOG_FILE`, else in the current directory.
fn timeline_path() -> std::path::PathBuf {
    let dir = std::env::var_os("VICTORY_LOG_FILE").map(std::path::PathBuf::from).and_then(|p| p.parent().map(std::path::Path::to_path_buf)).unwrap_or_default();
    dir.join("join-timeline.txt")
}

/// One asked join's records, as lines: the join from `start` to `end`, records from 30 ms
/// before to 2 ms after.
fn timeline_text(k: usize, start: u64, end: u64) -> String {
    use std::fmt::Write as _;
    let freq = FREQ.load(Relaxed).max(1);
    let us = |t: u64| (t as i64 - start as i64) as f64 * 1e6 / freq as f64;
    let (lo, hi) = (start.saturating_sub(freq * 30 / 1000), end + freq * 2 / 1000);
    let mut out = String::new();
    let _ = writeln!(out, "join {k} {:.1} {freq} {start}", us(end));
    let tables = TABLES.lock().unwrap_or_else(|e| e.into_inner()).clone();
    for t in tables {
        let _ = writeln!(out, "thread {} pool {} worker {}", t.thread, t.pool as i32, t.worker);
        for v in t.records(lo, hi) {
            let pool = (v[0] >> 8) as u8;
            let flag = (v[0] >> 16) & 1;
            if v[0] & 0xff == RUN {
                let _ = writeln!(out, "run {} {pool} {} {:#x} {:.1} {:.1} {flag}", t.thread, name(v[4] as usize), v[3], us(v[1]), us(v[2]));
            } else {
                let _ = writeln!(out, "push {} {pool} {flag} {:#x} {:#x} {:.1}", t.thread, v[3], v[4], us(v[1]));
            }
        }
    }
    out.push_str("end
");
    out
}

/// Writes the asked joins once their records are in (25 ms after their end); the recording
/// stops after the last.
fn timeline_writer(asked: u32) {
    let path = timeline_path();
    let mut written = 0u32;
    let freq = FREQ.load(Relaxed).max(1);
    loop {
        std::thread::sleep(std::time::Duration::from_millis(5));
        let now = ticks();
        let ready: Vec<(u64, u64)> = {
            let mut a = ASKED.lock().unwrap_or_else(|e| e.into_inner());
            let (r, keep): (Vec<_>, Vec<_>) = a.iter().partition(|&&(_, end)| now > end + freq * 25 / 1000);
            *a = keep;
            r
        };
        for (start, end) in ready {
            let t0 = ticks();
            let text = timeline_text(written as usize, start, end);
            let r = std::fs::OpenOptions::new().create(true).append(true).open(&path).and_then(|mut f| std::io::Write::write_all(&mut f, text.as_bytes()));
            written += 1;
            tracing::info!(
                "join timeline: join {} of {asked} ({:.1} ms) written to {} ({} lines, {:.1} ms to take){}",
                written,
                end.saturating_sub(start) as f64 * 1000.0 / freq as f64,
                path.display(),
                text.lines().count(),
                ticks().saturating_sub(t0) as f64 * 1000.0 / freq as f64,
                r.err().map(|e| format!("; not written: {e}")).unwrap_or_default()
            );
        }
        if written >= asked {
            TIMELINE.store(false, Relaxed);
            tracing::info!("join timeline: {asked} joins written; the recording stops");
            return;
        }
    }
}

/// Totals by (pool, function): jobs, timed jobs, ticks, bits.
type Totals = std::collections::HashMap<(u32, usize), (u64, u64, u64, u32)>;

fn take() -> (Totals, std::collections::BTreeMap<u32, Vec<i32>>, u64) {
    let tables = TABLES.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut all = Totals::new();
    let mut workers = std::collections::BTreeMap::<u32, Vec<i32>>::new();
    let mut notes = 0;
    for t in tables {
        workers.entry(t.pool).or_default().push(t.worker);
        notes += t.notes.load(Relaxed);
        for e in t.entries.iter().chain(std::iter::once(&t.spill)) {
            let f = e.function.load(Acquire);
            let jobs = e.jobs.load(Relaxed);
            if jobs == 0 {
                continue;
            }
            let s = all.entry((t.pool, f)).or_default();
            s.0 += jobs;
            s.1 += e.timed.load(Relaxed);
            s.2 += e.ticks.load(Relaxed);
            s.3 |= e.users.load(Relaxed);
        }
    }
    (all, workers, notes)
}

fn name(f: usize) -> String {
    let (base, size) = (BASE.load(Relaxed), SIZE.load(Relaxed));
    if f >= base && f < base + size { format!("+{:#x}", f - base) } else { format!("{f:#x}") }
}

/// One line per pool: `d` since the line before, over `frames` frames and `wall` ticks;
/// `top` functions (all if 0).
fn lines(d: &Totals, workers: &std::collections::BTreeMap<u32, Vec<i32>>, frames: u64, wall: u64, notes: u64, when: &str, top: usize) {
    let freq = FREQ.load(Relaxed) as f64;
    let f = frames.max(1) as f64;
    let every = EVERY.load(Relaxed).max(1);
    let jobs_all: u64 = d.values().map(|s| s.0).sum();
    let cost = QUERY_COST.load(Relaxed) as f64 / 1000.0 * 2.0 / f64::from(every) * jobs_all as f64 / freq * 1000.0 / f;
    for (&pool, ws) in workers {
        let mut fs: Vec<(usize, u64, f64, u32)> = d
            .iter()
            .filter(|((p, _), _)| *p == pool)
            .map(|(&(_, func), &(jobs, timed, t, bits))| (func, jobs, if timed == 0 { 0.0 } else { t as f64 * jobs as f64 / timed as f64 * 1000.0 / freq }, bits))
            .collect();
        if fs.is_empty() {
            continue;
        }
        fs.sort_by(|a, b| b.2.total_cmp(&a.2));
        let jobs: u64 = fs.iter().map(|s| s.1).sum();
        let ms: f64 = fs.iter().map(|s| s.2).sum();
        let busy = if wall == 0 { 0.0 } else { 100.0 * ms / (wall as f64 * 1000.0 / freq) / ws.len().max(1) as f64 };
        let free: f64 = fs.iter().filter(|s| s.3 & WORKER_STATE == 0).map(|s| s.2).sum();
        let mut ws = ws.clone();
        ws.sort_unstable();
        let shown = if top == 0 { fs.len() } else { top.min(fs.len()) };
        tracing::info!(
            "job trace{when}: {frames} frames; pool {pool} (workers {ws:?}): {:.1} jobs and {:.2} ms of jobs a frame, the workers busy {busy:.1} %, {:.2} ms a frame in functions that asked for no per-worker state; the trace {cost:.3} ms a frame, {notes} asks seen; by function (jobs, ms, bits): {}",
            jobs as f64 / f,
            ms / f,
            free / f,
            fs[..shown].iter().map(|s| format!("{} {} {:.1} {:#x}", name(s.0), s.1, s.2, s.3)).collect::<Vec<_>>().join(", ")
        );
    }
}

static START: AtomicU64 = AtomicU64::new(0);

/// The 25 costliest functions per pool since the start (at exit; nothing when not placed).
pub fn at_exit() {
    static SAID: std::sync::Once = std::sync::Once::new();
    if BASE.load(Relaxed) == 0 {
        return;
    }
    SAID.call_once(|| {
        let (all, workers, notes) = take();
        let frames = FRAMES.get().map_or(0, |f| f());
        lines(&all, &workers, frames, ticks().wrapping_sub(START.load(Relaxed)), notes, " since the start (at exit)", 25);
    });
}

/// Reads the switch and places the hooks if asked, saying what was done in one line; a line
/// per pool every 30 s after.
///
/// # Safety
/// As [`apply`].
#[cfg(windows)]
pub unsafe fn apply_asked(base: usize, size: usize, frames: fn() -> u64) -> bool {
    let timeline = timeline_from(std::env::var("VICTORY_JOIN_TIMELINE").ok().as_deref());
    let Some(every) = every_from(std::env::var("VICTORY_JOB_TRACE").ok().as_deref()).or(timeline.map(|_| 16)) else {
        return false;
    };
    let r: extern "system" fn(usize) -> u8 = ran;
    let ni: extern "system" fn(usize) = noted_index;
    let np: extern "system" fn(usize) = noted_pool;
    EVERY.store(every, Relaxed);
    // SAFETY: as the caller says.
    match unsafe { apply(base, size, &JOB_CALL, CALL_PATCH, [&INDEX_GET, &POOL_GET], r as usize, [ni as usize, np as usize]) } {
        Ok(Patched::Done) => {}
        Err(site) => {
            tracing::warn!(at = format_args!("{:#x}", site.at), "job trace (VICTORY_JOB_TRACE): not placed, the title's bytes at title+at ({}) are not the ones expected (another build?); the jobs are left alone", site.what);
            return false;
        }
        Ok(Patched::Differs) => return false,
        Ok(Patched::Failed(why)) => {
            tracing::warn!(why, "job trace (VICTORY_JOB_TRACE): not placed; the jobs are left alone");
            return false;
        }
    }
    let mut f = 0i64;
    // SAFETY: a plain query.
    unsafe { windows_sys::Win32::System::Performance::QueryPerformanceFrequency(&mut f) };
    FREQ.store((f as u64).max(1000), Relaxed);
    let t0 = ticks();
    for _ in 0..1000 {
        std::hint::black_box(ticks());
    }
    QUERY_COST.store(ticks().wrapping_sub(t0), Relaxed);
    BASE.store(base, Relaxed);
    SIZE.store(size, Relaxed);
    START.store(ticks(), Relaxed);
    let _ = FRAMES.set(frames);
    tracing::info!(
        "job trace (VICTORY_JOB_TRACE={every}): placed: the job worker's call title+{:#x} runs each job through ours (every {every}. timed), and the worker index and pool getters title+{:#x} and title+{:#x} say who asks inside a job (their places and the call compared); a line per pool every 30 s and the costliest at exit",
        JOB_CALL.at + CALL_PATCH,
        INDEX_GET.at,
        POOL_GET.at
    );
    if let Some((n, after)) = timeline {
        let p: extern "system" fn(usize, usize) = pushed;
        // SAFETY: as the caller says.
        match unsafe { apply_push(base, size, &PUSH, p as usize) } {
            Ok(Patched::Done) => {
                LEFT.store(n, Relaxed);
                FROM.store(ticks() + u64::from(after) * FREQ.load(Relaxed), Relaxed);
                TIMELINE.store(true, Relaxed);
                tracing::info!(
                    "join timeline (VICTORY_JOIN_TIMELINE={n},{after}): placed: every job's start and end and every push into a pool (title+{:#x}, compared) kept per thread ({RING} records each); the first {n} world joins over 12 ms from {after} s on written to {}",
                    PUSH.at,
                    timeline_path().display()
                );
                let _ = std::thread::Builder::new().name("victory-join-timeline".into()).spawn(move || timeline_writer(n));
            }
            Err(site) => tracing::warn!(at = format_args!("{:#x}", site.at), "join timeline (VICTORY_JOIN_TIMELINE): not placed, the title's bytes at title+at ({}) are not the ones expected; the trace goes on without it", site.what),
            Ok(Patched::Differs) => {}
            Ok(Patched::Failed(why)) => tracing::warn!(why, "join timeline (VICTORY_JOIN_TIMELINE): not placed; the trace goes on without it"),
        }
    }
    let _ = std::thread::Builder::new().name("victory-job-trace".into()).spawn(|| {
        let (mut before, _, mut notes_before) = take();
        let mut frames_before = FRAMES.get().map_or(0, |f| f());
        let mut t_before = ticks();
        loop {
            std::thread::sleep(std::time::Duration::from_secs(30));
            let (now, workers, notes) = take();
            let frames_now = FRAMES.get().map_or(0, |f| f());
            let t_now = ticks();
            let mut d = Totals::new();
            for (k, s) in &now {
                let b = before.get(k).copied().unwrap_or_default();
                if s.0 > b.0 {
                    d.insert(*k, (s.0 - b.0, s.1 - b.1, s.2.wrapping_sub(b.2), s.3));
                }
            }
            lines(&d, &workers, frames_now.wrapping_sub(frames_before), t_now.wrapping_sub(t_before), notes - notes_before, " (30 s)", 0);
            before = now;
            notes_before = notes;
            frames_before = frames_now;
            t_before = t_now;
        }
    });
    true
}

/// The pool signal `+0x4da4200(pool, pending)` (`Job_PoolSignalPending`), called with the
/// pool's pending weight after a push: `push rsi ; push rdi ; sub rsp, 28h ; mov esi, edx ;
/// mov rdi, rcx ; add esi, 0fh ; shr esi, 4 ; mov edx, esi ; call` the wake +0x4da4240, which
/// wakes idle workers until `ceil(pending / 16)` are busy.
pub const SIGNAL: Site = Site {
    at: 0x4da_4200,
    what: "the job pool signal",
    bytes: &[0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x89, 0xd6, 0x48, 0x89, 0xcf, 0x83, 0xc6, 0x0f, 0xc1, 0xee, 0x04, 0x89, 0xf2, 0xe8],
};
/// Where in [`SIGNAL`] the `add esi, 0fh ; shr esi, 4` is.
pub const SIGNAL_UNIT_AT: usize = 0x0b;

/// `VICTORY_JOB_WAKE_UNIT`: the pending weight per worker the signal asks for, 1, 2, 4 or 8;
/// else (16 is the title's own) none.
pub fn wake_unit_from(v: Option<&str>) -> Option<u32> {
    v?.trim().parse::<u32>().ok().filter(|u| [1, 2, 4, 8].contains(u))
}

/// `add esi, unit - 1 ; shr esi, log2(unit)`: one worker per `unit` of pending weight.
pub fn wake_unit_code(unit: u32) -> [u8; 6] {
    [0x83, 0xc6, (unit - 1) as u8, 0xc1, 0xee, unit.trailing_zeros() as u8]
}

/// Reads `VICTORY_JOB_WAKE_UNIT` and, if set, makes the title's pool signal ask for one
/// worker per that much pending weight instead of per 16 (its bytes compared first). A line
/// says what was done.
///
/// # Safety
/// The image of `size` bytes at `base` stays mapped and none of its code runs yet.
#[cfg(windows)]
pub unsafe fn apply_wake_unit(base: usize, size: usize) -> bool {
    let Some(unit) = wake_unit_from(std::env::var("VICTORY_JOB_WAKE_UNIT").ok().as_deref()) else {
        return false;
    };
    let site = &SIGNAL;
    if site.at + site.bytes.len() > size {
        return false;
    }
    // SAFETY: inside the mapped image (checked above).
    let live = unsafe { std::slice::from_raw_parts((base + site.at) as *const u8, site.bytes.len()) };
    if live != site.bytes {
        tracing::warn!(at = format_args!("{:#x}", site.at), "job wake unit (VICTORY_JOB_WAKE_UNIT): not placed, the title's bytes at title+at ({}) are not the ones expected; the title's wake is left as it is", site.what);
        return false;
    }
    // SAFETY: two whole instructions of the title's code (compared), nothing runs it yet.
    if let Err(why) = unsafe { crate::constant_ring::write_code(base + site.at + SIGNAL_UNIT_AT, &wake_unit_code(unit)) } {
        tracing::warn!(why, "job wake unit (VICTORY_JOB_WAKE_UNIT): not placed");
        return false;
    }
    tracing::info!(
        "job wake unit (VICTORY_JOB_WAKE_UNIT={unit}): the title's pool signal (title+{:#x}, compared) asks for one worker per {unit} of pending weight instead of per 16, so idle workers are woken while jobs wait",
        site.at + SIGNAL_UNIT_AT
    );
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn job_trace_switch_is_read() {
        assert_eq!(every_from(None), None);
        assert_eq!(every_from(Some("1")), Some(1));
        assert_eq!(every_from(Some(" on ")), Some(1));
        assert_eq!(every_from(Some("16")), Some(16));
        assert_eq!(every_from(Some("0")), None);
        assert_eq!(every_from(Some("yes")), None);
        assert_eq!(every_from(Some("5000")), None);
    }

    #[test]
    fn job_places_are_the_ones_the_layout_names() {
        assert_eq!(&JOB_CALL.bytes[CALL_PATCH..CALL_PATCH + 10], &CALL_BYTES);
        // After the call: `mov r14d, r13d` (the job's pool), then `test al, al`.
        assert_eq!(&JOB_CALL.bytes[CALL_PATCH + 10..CALL_PATCH + 13], &[0x45, 0x89, 0xee]);
        assert_eq!(&JOB_CALL.bytes[0x39..0x3b], &[0x84, 0xc0]);
        // The dependents' copy loop jumps back to +0x0c and skips to +0x21, outside the ten.
        assert_eq!(0x21 + i64::from(JOB_CALL.bytes[0x20] as i8), 0x0c);
        assert_eq!(0x0a + i64::from(JOB_CALL.bytes[0x09]), 0x21);
        const { assert!(0x21 < CALL_PATCH) };
        for (g, off) in [(&INDEX_GET, 0x530u32), (&POOL_GET, 0x534)] {
            assert_eq!(&g.bytes[..GET_HEAD], &[0x65, 0x48, 0x8b, 0x04, 0x25, 0x58, 0x00, 0x00, 0x00]);
            assert_eq!(u32::from_le_bytes(g.bytes[14..18].try_into().unwrap()), off);
        }
        assert_eq!(asker_bit(0x502_fd3d, false), 1);
        assert_eq!(asker_bit(0x52e_3b49, false), 1 << 5);
        assert_eq!(asker_bit(0x51f_7190, true), 1 << 9);
        assert_eq!(asker_bit(0x51f_7190, false), OTHER_INDEX, "a pool asker on the index getter is another");
        assert_eq!(asker_bit(0x1234, true), OTHER_POOL);
        assert_eq!(WORKER_STATE & (1 << 9), 0, "the pool's context is not per-worker state");
    }

    #[test]
    fn job_tables_keep_functions_apart() {
        let t = Table::new(0, 3, 1, 0);
        let a = t.entry(0x1000) as *const Entry;
        let b = t.entry(0x2000) as *const Entry;
        assert_ne!(a, b);
        assert_eq!(t.entry(0x1000) as *const Entry, a);
        for k in 1..=ENTRIES {
            t.entry(0x10_0000 + k * 16);
        }
        assert!(std::ptr::eq(t.entry(0x9999_0000), &t.spill), "full: the spill");
    }

    #[test]
    fn job_stubs_call_then_go_on() {
        let code = call_stub(0x1000, 0x500a, 0x1122_3344_5566_7788).unwrap();
        assert_eq!(&code[..8], &CALL_BYTES[..8]);
        assert_eq!(u64::from_le_bytes(code[10..18].try_into().unwrap()), 0x1122_3344_5566_7788);
        assert_eq!(0x1000 + code.len() as i64 + i64::from(i32::from_le_bytes(code[code.len() - 4..].try_into().unwrap())), 0x500a);
        let head = [0x65, 0x48, 0x8b, 0x04, 0x25, 0x58, 0x00, 0x00, 0x00];
        let code = get_stub(0x2000, 0x6000, &head, 0x1122_3344_5566_7788).unwrap();
        assert_eq!(&code[47..55], &[0x48, 0x8b, 0x8c, 0x24, 0xb8, 0x00, 0x00, 0x00], "the return address: six pushes and 88h above");
        assert_eq!(&code[code.len() - 14..code.len() - 5], &head);
        assert_eq!(0x2000 + code.len() as i64 + i64::from(i32::from_le_bytes(code[code.len() - 4..].try_into().unwrap())), 0x6009);
        // The head as the TLS pass leaves it, `call thunk ; nop4` (the thunk at 0x9000): called
        // from the stub, then back behind the nine bytes.
        let mut redirected = vec![0xe8];
        redirected.extend((0x9000i32 - (0x6000 + 5)).to_le_bytes());
        redirected.extend([0x0f, 0x1f, 0x40, 0x00]);
        let code = get_stub(0x2000, 0x6000, &redirected, 0x1122_3344_5566_7788).unwrap();
        let call = code.len() - 10;
        assert_eq!(code[call], 0xe8);
        assert_eq!(0x2000 + call as i64 + 5 + i64::from(i32::from_le_bytes(code[call + 1..call + 5].try_into().unwrap())), 0x9000);
        assert_eq!(0x2000 + code.len() as i64 + i64::from(i32::from_le_bytes(code[code.len() - 4..].try_into().unwrap())), 0x6009);
    }

    #[test]
    fn wake_unit_switch_and_code() {
        assert_eq!(wake_unit_from(None), None);
        assert_eq!(wake_unit_from(Some("4")), Some(4));
        assert_eq!(wake_unit_from(Some("16")), None, "the title's own");
        assert_eq!(wake_unit_from(Some("3")), None);
        assert_eq!(&SIGNAL.bytes[SIGNAL_UNIT_AT..SIGNAL_UNIT_AT + 6], &wake_unit_code(16), "the title's add 0fh, shr 4");
        assert_eq!(wake_unit_code(1), [0x83, 0xc6, 0x00, 0xc1, 0xee, 0x00]);
        assert_eq!(wake_unit_code(4), [0x83, 0xc6, 0x03, 0xc1, 0xee, 0x02]);
        // `mov edx, esi ; call` the wake behind it.
        assert_eq!(&SIGNAL.bytes[SIGNAL_UNIT_AT + 6..], &[0x89, 0xf2, 0xe8]);
    }

    #[test]
    fn timeline_switch_and_push_place() {
        assert_eq!(timeline_from(None), None);
        assert_eq!(timeline_from(Some("20")), Some((20, 0)));
        assert_eq!(timeline_from(Some(" 20 , 90 ")), Some((20, 90)));
        assert_eq!(timeline_from(Some("20,soon")), None);
        assert_eq!(timeline_from(Some("20,4000")), None);
        assert_eq!(timeline_from(Some("0")), None);
        assert_eq!(timeline_from(Some("500")), None);
        assert_eq!(timeline_from(Some("on")), None);
        // `movzx eax, byte [rdx+0ch] ; imul rax, rax, 6008h` replayed, then `add rcx, rax ;
        // jmp` (the queue of the job's level).
        assert_eq!(&PUSH.bytes[PUSH_HEAD..PUSH_HEAD + 4], &[0x48, 0x01, 0xc1, 0xe9]);
        // The stub without the return address: `rcx`, `rdx` as the push got them.
        let code = entry_stub(0x2000, 0x6000, &PUSH.bytes[..PUSH_HEAD], 0x1122_3344_5566_7788, false).unwrap();
        assert_eq!(&code[47..49], &[0x48, 0xb8]);
        assert_eq!(&code[code.len() - 16..code.len() - 5], &PUSH.bytes[..PUSH_HEAD]);
        assert_eq!(0x2000 + code.len() as i64 + i64::from(i32::from_le_bytes(code[code.len() - 4..].try_into().unwrap())), 0x6000 + PUSH_HEAD as i64);
    }

    #[test]
    fn timeline_rings_keep_the_newest_in_the_window() {
        let t = Table::new(0, 1, 7, 4);
        t.put(RUN, 10, 20, 0xa, 0xf);
        t.put(PUSHED, 15, 0, 0xb, 0xa);
        t.put(RUN, 30, 40, 0xc, 0xf);
        t.put(RUN, 50, 60, 0xd, 0xf);
        t.put(RUN, 70, 80, 0xe, 0xf);
        let jobs = |lo, hi| t.records(lo, hi).iter().map(|v| v[3]).collect::<Vec<_>>();
        assert_eq!(jobs(0, 100), vec![0xb, 0xc, 0xd, 0xe], "four kept: the first written over");
        assert_eq!(jobs(35, 55), vec![0xc, 0xd], "a run that spans the window's start is in it");
        assert_eq!(jobs(15, 15), vec![0xb]);
        assert!(Table::new(0, 1, 7, 0).records(0, 100).is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn the_patched_push_is_noted_then_pushes() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree};
        // A fake push: the head, `add rcx, rax ; mov rax, rcx ; ret` (the queue it would use).
        let mut push = PUSH.bytes[..PUSH_HEAD].to_vec();
        push.extend([0x48, 0x01, 0xc1, 0x48, 0x89, 0xc8, 0xc3]);
        let push: &'static [u8] = push.leak();
        TIMELINE.store(true, Relaxed);
        // SAFETY: fresh memory of our own, written and run inside it.
        unsafe {
            let image = VirtualAlloc(std::ptr::null(), 0x10000, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) as *mut u8;
            assert!(!image.is_null());
            let base = image as usize;
            std::ptr::copy_nonoverlapping(push.as_ptr(), image.add(0x500), push.len());
            let site = Site { at: 0x500, what: "test push", bytes: push };
            let p: extern "system" fn(usize, usize) = pushed;
            assert!(matches!(apply_push(base, 0x10000, &site, p as usize), Ok(Patched::Done)));
            assert_eq!(*image.add(0x500), 0xe9);
            let mut job = [0u8; 16];
            job[0x0b] = 1;
            job[0x0c] = 2;
            let f: extern "system" fn(usize, usize) -> usize = std::mem::transmute(image.add(0x500));
            assert_eq!(f(0x10_0000, job.as_ptr() as usize), 0x10_0000 + 2 * 0x6008);
            let got = table().records(0, u64::MAX);
            assert!(got.iter().any(|v| v[0] == PUSHED | 1 << 8 && v[3] == job.as_ptr() as u64), "{got:x?}");
            assert!(matches!(apply_push(base, 0x10000, &site, p as usize), Err(s) if s.at == 0x500), "placed once");
            VirtualFree(image.cast(), 0, MEM_RELEASE);
        }
    }

    #[cfg(windows)]
    #[test]
    fn the_patched_worker_runs_jobs_through_ours() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree};
        // A fake worker step: `push rbx ; push r13 ; sub rsp, 28h ; mov rbx, rcx`, the ten
        // bytes, `movzx eax, al ; shl r13d, 8 ; or eax, r13d ; add rsp, 28h ; pop r13 ; pop
        // rbx ; ret`: the job's result and its pool byte.
        let mut worker = vec![0x53, 0x41, 0x55, 0x48, 0x83, 0xec, 0x28, 0x48, 0x89, 0xcb];
        worker.extend(CALL_BYTES);
        worker.extend([0x0f, 0xb6, 0xc0, 0x41, 0xc1, 0xe5, 0x08, 0x44, 0x09, 0xe8, 0x48, 0x83, 0xc4, 0x28, 0x41, 0x5d, 0x5b, 0xc3]);
        let worker: &'static [u8] = worker.leak();
        // A fake getter whose head is `mov rax, 7 ; nop ; nop` (no TLS of the title here) and
        // a job that calls it: `sub rsp, 28h ; mov rax, getter ; call rax ; add rsp, 28h ;
        // mov al, 1 ; ret`.
        let getter: &'static [u8] = &[0x48, 0xc7, 0xc0, 0x07, 0x00, 0x00, 0x00, 0x90, 0x90, 0xc3];
        let other: &'static [u8] = &[0x48, 0xc7, 0xc0, 0x09, 0x00, 0x00, 0x00, 0x90, 0x90, 0xc3];
        // SAFETY: fresh memory of our own, written and run inside it.
        unsafe {
            let image = VirtualAlloc(std::ptr::null(), 0x10000, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) as *mut u8;
            assert!(!image.is_null());
            let base = image as usize;
            std::ptr::copy_nonoverlapping(worker.as_ptr(), image.add(0x100), worker.len());
            std::ptr::copy_nonoverlapping(getter.as_ptr(), image.add(0x300), getter.len());
            std::ptr::copy_nonoverlapping(other.as_ptr(), image.add(0x340), other.len());
            let mut job_code = vec![0x48, 0x83, 0xec, 0x28, 0x48, 0xb8];
            job_code.extend(((base + 0x300) as u64).to_le_bytes());
            job_code.extend([0xff, 0xd0, 0x48, 0x83, 0xc4, 0x28, 0xb0, 0x01, 0xc3]);
            std::ptr::copy_nonoverlapping(job_code.as_ptr(), image.add(0x400), job_code.len());
            let call = Site { at: 0x100, what: "test worker", bytes: worker };
            let get_index = Site { at: 0x300, what: "test index getter", bytes: getter };
            let get_pool = Site { at: 0x340, what: "test pool getter", bytes: other };
            let r: extern "system" fn(usize) -> u8 = ran;
            let ni: extern "system" fn(usize) = noted_index;
            let np: extern "system" fn(usize) = noted_pool;
            assert!(matches!(apply(base, 0x10000, &call, 10, [&get_index, &get_pool], r as usize, [ni as usize, np as usize]), Ok(Patched::Done)));
            assert_eq!(*image.add(0x10a), 0xe9);
            assert_eq!(*image.add(0x300), 0xe9);
            // The table of this thread: made outside a job (BASE is 0 here, so no getter).
            let t = table();
            // A job record: its function, then bytes up to the pool byte +0x0b (2).
            let mut job = [0u8; 16];
            job[..8].copy_from_slice(&((base + 0x400) as u64).to_le_bytes());
            job[0x0b] = 2;
            let step: extern "system" fn(usize) -> u32 = std::mem::transmute(image.add(0x100));
            assert_eq!(step(job.as_ptr() as usize), 0x201, "the job finished (al 1), r13d its pool 2");
            assert_eq!(step(job.as_ptr() as usize), 0x201);
            let e = t.entry(base + 0x400);
            assert_eq!(e.jobs.load(Relaxed), 2);
            assert_eq!(e.timed.load(Relaxed), 2);
            assert_eq!(e.users.load(Relaxed), OTHER_INDEX, "the job asked the index getter from a place not named");
            // The getter outside a job: still 7, nothing noted.
            let g: extern "system" fn() -> u64 = std::mem::transmute(image.add(0x300));
            assert_eq!(g(), 7);
            let p: extern "system" fn() -> u64 = std::mem::transmute(image.add(0x340));
            assert_eq!(p(), 9);
            assert_eq!(t.notes.load(Relaxed), 2, "two asks inside the two jobs, none outside");
            // Placed once: the call's bytes are a jump now.
            assert!(matches!(apply(base, 0x10000, &call, 10, [&get_index, &get_pool], r as usize, [ni as usize, np as usize]), Err(s) if s.at == 0x100));
            VirtualFree(image.cast(), 0, MEM_RELEASE);
        }
    }
}
