//! Final ranges of streamed chunks (`VICTORY_STREAM_FINALS=audit` or `1`; off
//! by default, and then no title function is detoured and each place below
//! that looks costs one relaxed load of a byte).
//!
//! **What the title says.** Every streamed resource is placed by its store's
//! place function on the streaming thread, and each place function ends with
//! `xmem_pager_writeback_ranges_if_unaliased_q(map)`: the walk of the map's
//! physical chunks. No place function writes a chunk after it, and no code of
//! the title's was found that writes one later (jaxe v2026.12.06.1's reading,
//! `crates/jaxe-gpu/src/streamed.rs`). A chunk goes back to the pager through
//! `xmem_stream_free_single_chunk_q(address, size, is_physical)`, or, for a
//! chunk under 0x801 bytes (the tiny slab) and for a map with a page count,
//! through `xmem_resource_map_release_q(manager, map)`; the stream devices
//! free a whole map through `xmem_pager_free_resource_map(cmds, map)`, which
//! they reach through their tables (none of the two above sees those). So a
//! placed chunk's
//! bytes are final from its placement to its release: byte-exact, not the
//! 64 KiB grain of our write watch, under which a write beside geometry in the
//! same block makes the whole block go again (`crate::geomcard`'s later sends,
//! ~9.5 MB a frame in Chapter 3).
//!
//! Three vertex-copy fills (`gbuf_vertex_copy_fill_q` and its two siblings)
//! are the title's real rewrites of vertex bytes: a fill ends what is final
//! under its buffer, and the audit counts what is sent again within
//! [`FILL_FRAMES`] frames of a fill apart.
//!
//! The seven functions are detoured by `victory_loader::stream_events`, every
//! one's bytes compared at load first; with any one different nothing is
//! patched and this stays off. The chunks are kept at the address the card is
//! given: a map names a chunk in the pager's CPU window (window A), and the
//! title moves such an address to its GPU window (window B) before it binds
//! it; the windows are read from the title's globals at each call.
//!
//! **What is done with it.** A host copy's refresh (`crate::shadow`, its one
//! call in `update_free`) asks [`refresh`] first:
//!
//! - `audit`: the whole pages of final ranges in the refresh are cut out as
//!   runs ([`plan`]: never a page in part, so the old path keeps its notes of
//!   whole pages and is asked no more often than before), and each part runs
//!   the old path as before (the write watch asked, what it says written
//!   taken); what the old path takes again in a run the copy held already is
//!   counted, with the time of those runs (what `1` saves), and
//!   such a range's title bytes are checked against the sums taken at its
//!   placement (blake3 by 64 KiB block; once a frame per range, at most
//!   [`CHECK_BUDGET`] bytes a frame, and again whole at its release). What
//!   the old path takes in the CPU's chunks (maps' virtual chunks, which the
//!   title writes as it likes) and beside vertex fills is counted apart.
//! - `1`: the whole pages of a final range the copy holds at its generation
//!   are passed over: neither asked about nor copied. What it does not hold
//!   is copied once.
//!   The rest of the refresh runs as before. Only parts whose every page the
//!   runtime's table shows (`crate::soft`) are passed over: each change of
//!   such a page is noted there, whoever made it (the title's own write
//!   through its pool's view among them, which no hook of the pager's sees:
//!   the audit of copyB-census-1 found 8 of 25,500 ranges changed after
//!   placement), and [`seen`] ends what is final in those pages. Other
//!   parts go the old way, asked about as before.
//! - `check`: as `1`, and every part passed over is compared with the
//!   title's bytes; one that differs and is still final 2 ms later is
//!   counted, said, ended and taken (zero is the bar for `1`).
//! - `whole`: as `1`, but a refresh is passed over only if all of it lies
//!   in such parts; any other refresh meeting final ranges runs the old path
//!   once over all of it (`1`'s cutting asked more than it saved, `whole`'s
//!   doc). What it passes over is a subset of what `1` passes over, so
//!   `check`'s verdict holds for it.
//!
//! Writes of ours into title memory (`crate::watch`: our direct writes, the
//! title's buffer copies we carry out, DirectStorage landings, remaps and
//! frees, shader writes put back) end what is final under them before or as
//! they are noted ([`wrote`]): the parts outside stay final.
//!
//! The line, every 5 s: `stream finals (VICTORY_STREAM_FINALS=...), per
//! frame:`.

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, RwLock};

/// A part of a final range under this many bytes inside a refresh is left to
/// the old path (an ask of its own would cost more than it saves).
const SMALL: usize = 4 << 10;
/// The old path's page (`crate::shadow`'s): final ranges are cut from a
/// refresh at whole pages only.
const PAGE: usize = 64 << 10;
/// The grain of the audit's sums.
const BLOCK: usize = 64 << 10;
/// Bytes the audit's checks may read a frame (sums at placement apart).
const CHECK_BUDGET: u64 = 64 << 20;
/// A vertex fill's bytes are counted as rewritten this many frames after it.
const FILL_FRAMES: u64 = 120;
/// Between two lines.
const EVERY: std::time::Duration = std::time::Duration::from_secs(5);

/// The switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Off,
    /// Counted and checked; the old path runs everywhere.
    Audit,
    /// Final ranges a copy holds are passed over.
    Serve,
    /// As `Serve`, and each part passed over is compared with the title's
    /// bytes: what differs is counted, said and taken (the checking mode).
    Check,
    /// As `Serve`, but a refresh is passed over only whole, else the old
    /// path runs over all of it once (`whole`).
    Whole,
}

/// `VICTORY_STREAM_FINALS`'s value; `None`: not a value it takes.
pub fn parse_mode(value: Option<&str>) -> Option<Mode> {
    Some(match value.map(str::trim) {
        None | Some("" | "0" | "off") => Mode::Off,
        Some("audit") => Mode::Audit,
        Some("1" | "on") => Mode::Serve,
        Some("check") => Mode::Check,
        Some("whole") => Mode::Whole,
        Some(_) => return None,
    })
}

/// The switch, read once.
pub fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let value = std::env::var("VICTORY_STREAM_FINALS").ok();
        parse_mode(value.as_deref()).unwrap_or_else(|| {
            tracing::warn!("VICTORY_STREAM_FINALS={}: neither 0, audit, 1, check nor whole; off", value.unwrap_or_default());
            Mode::Off
        })
    })
}

/// Whether the detours are asked for.
pub fn asked() -> bool {
    mode() != Mode::Off
}

/// 0 until the detours are in place, then 1 (`audit`), 2 (`1`) or 3
/// (`check`). Everything but [`refresh`]'s checks treats 3 as 2.
static ARMED: AtomicU8 = AtomicU8::new(0);
const AUDIT: u8 = 1;
const SERVE: u8 = 2;
const CHECK: u8 = 3;
const WHOLE: u8 = 4;

#[inline]
fn armed() -> u8 {
    ARMED.load(Relaxed)
}

// ---------------------------------------------------------------------------
// The books: final ranges, and what each copy holds of them.

/// A final range, or what is left of one: title addresses `[start, end)`
/// (where the card is given them).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Piece {
    pub(crate) start: usize,
    pub(crate) end: usize,
    /// No other range had it; the parts of a range cut by a write of ours
    /// keep it (their bytes did not change).
    pub(crate) generation: u64,
    /// The chunk's address as the title's map names it (window A).
    pub(crate) origin: usize,
}

/// What a change of the books ended.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Ended {
    /// Ranges (or what was left of them) it touched.
    pub(crate) pieces: u64,
    /// Bytes no longer final.
    pub(crate) bytes: u64,
    /// Generations with nothing final left.
    pub(crate) gone: Vec<u64>,
    /// Generations that lost bytes but keep some.
    pub(crate) cut: Vec<u64>,
}

/// The final ranges, by start; they never overlap.
#[derive(Default)]
pub(crate) struct Book {
    ranges: BTreeMap<usize, Piece>,
    /// Pieces alive by generation.
    alive: HashMap<u64, u32>,
    bytes: u64,
}

impl Book {
    /// The ranges sharing a byte with `[from, to)`, in address order.
    pub(crate) fn overlapping(&self, from: usize, to: usize) -> Vec<Piece> {
        if from >= to {
            return Vec::new();
        }
        // Ranges do not overlap, so their ends rise with their starts.
        let mut v: Vec<Piece> = self.ranges.range(..to).rev().take_while(|(_, p)| p.end > from).map(|(_, p)| *p).collect();
        v.reverse();
        v
    }

    /// Ranges and bytes final now.
    pub(crate) fn now(&self) -> (usize, u64) {
        (self.ranges.len(), self.bytes)
    }

    fn remove(&mut self, start: usize, ended: &mut Ended) -> Option<Piece> {
        let p = self.ranges.remove(&start)?;
        self.bytes -= (p.end - p.start) as u64;
        ended.pieces += 1;
        ended.bytes += (p.end - p.start) as u64;
        if let Some(n) = self.alive.get_mut(&p.generation) {
            *n -= 1;
            if *n == 0 {
                self.alive.remove(&p.generation);
                ended.gone.push(p.generation);
            }
        }
        Some(p)
    }

    fn insert(&mut self, p: Piece) {
        self.bytes += (p.end - p.start) as u64;
        *self.alive.entry(p.generation).or_insert(0) += 1;
        self.ranges.insert(p.start, p);
    }

    /// `p` is final from now on, in place of every range it meets: those end
    /// whole (a placement over them says what was there went back unseen).
    pub(crate) fn make(&mut self, p: Piece) -> Ended {
        let mut ended = Ended::default();
        if p.start >= p.end {
            return ended;
        }
        for old in self.overlapping(p.start, p.end) {
            self.remove(old.start, &mut ended);
        }
        self.insert(p);
        ended
    }

    /// `[from, to)` is final no more; what ranges hold outside it stays
    /// final, with their generations (a release of part of a chunk, a write
    /// of ours into part of one).
    pub(crate) fn cut(&mut self, from: usize, to: usize) -> Ended {
        let mut ended = Ended::default();
        if from >= to {
            return ended;
        }
        for old in self.overlapping(from, to) {
            // (Counted whole, then what stays is put back.)
            let mut whole = Ended::default();
            self.remove(old.start, &mut whole);
            let mut left = 0u64;
            for (a, b) in [(old.start, from), (to, old.end)] {
                if a < b && a >= old.start && b <= old.end {
                    self.insert(Piece { start: a, end: b, ..old });
                    left += (b - a) as u64;
                }
            }
            ended.pieces += 1;
            ended.bytes += whole.bytes - left;
            if left == 0 {
                ended.gone.extend(whole.gone);
            } else if !ended.cut.contains(&old.generation) {
                ended.cut.push(old.generation);
            }
        }
        // A generation cut here and ended whole by a later piece of the same
        // cut is gone, not cut.
        ended.cut.retain(|g| self.alive.contains_key(g));
        ended
    }

    /// Whether `p` is in the books as it is.
    pub(crate) fn holds(&self, p: &Piece) -> bool {
        self.ranges.get(&p.start) == Some(p)
    }
}

/// `[a, b)` without `parts` (in order, apart).
pub(crate) fn missing(parts: &[(usize, usize)], a: usize, b: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut at = a;
    for &(x, y) in parts {
        if y <= at {
            continue;
        }
        if x >= b {
            break;
        }
        if x > at {
            out.push((at, x));
        }
        at = at.max(y);
        if at >= b {
            break;
        }
    }
    if at < b {
        out.push((at, b));
    }
    out
}

/// What each host copy holds of final ranges: by generation, by copy
/// (`crate::shadow::Shadow::id`), the parts taken at that generation, in order
/// and apart.
#[derive(Default)]
pub(crate) struct Held {
    by: HashMap<u64, HashMap<u64, Vec<(usize, usize)>>>,
}

impl Held {
    /// A generation is made: copies may hold it from now on.
    pub(crate) fn born(&mut self, generation: u64) {
        self.by.entry(generation).or_default();
    }

    /// Nothing of a generation is final any more.
    pub(crate) fn forget(&mut self, generation: u64) {
        self.by.remove(&generation);
    }

    /// The parts of `[a, b)` copy `copy` does not hold at `generation`.
    pub(crate) fn missing(&self, generation: u64, copy: u64, a: usize, b: usize) -> Vec<(usize, usize)> {
        match self.by.get(&generation).and_then(|c| c.get(&copy)) {
            Some(parts) => missing(parts, a, b),
            None => vec![(a, b)],
        }
    }

    /// Copy `copy` holds `[a, b)` at `generation` now (nothing if the
    /// generation is gone meanwhile: what was copied is not its bytes).
    pub(crate) fn mark(&mut self, generation: u64, copy: u64, a: usize, b: usize) {
        let Some(copies) = self.by.get_mut(&generation) else {
            return;
        };
        if a >= b {
            return;
        }
        let parts = copies.entry(copy).or_default();
        let at = parts.partition_point(|p| p.0 < a);
        parts.insert(at, (a, b));
        let mut joined: Vec<(usize, usize)> = Vec::with_capacity(parts.len());
        for &(x, y) in parts.iter() {
            match joined.last_mut() {
                Some(last) if x <= last.1 => last.1 = last.1.max(y),
                _ => joined.push((x, y)),
            }
        }
        *parts = joined;
    }

    /// Generations with a record (for the tests and the line).
    pub(crate) fn generations(&self) -> usize {
        self.by.len()
    }
}

/// Old-path parts that touch become one.
fn push_plain(plain: &mut Vec<(usize, usize)>, a: usize, b: usize) {
    if a >= b {
        return;
    }
    match plain.last_mut() {
        Some(last) if last.1 == a => last.1 = b,
        _ => plain.push((a, b)),
    }
}

/// `[s, e)` (inside a refresh of `[from, to)`) cut inward to whole pages of
/// `grid` bytes, but for an end at `from` or `to` (the refresh's own edges,
/// where the old path holds a page in part as it is); `None` if less than
/// `small` is left. So a cut of ours never leaves the old path a page in part
/// it would not have had: its notes of pages taken stay whole (finals1 cut at
/// the ranges' bytes, and the parts of pages at every cut were taken again
/// at each refresh: 10 MB a frame more, and as many more asks).
pub(crate) fn inward(s: usize, e: usize, from: usize, to: usize, grid: usize, small: usize) -> Option<(usize, usize)> {
    let a = if s <= from { from } else { s.next_multiple_of(grid) };
    let b = if e >= to { to } else { e / grid * grid };
    (a < b && b - a >= small).then_some((a, b))
}

/// Whole pages of a refresh inside final ranges, and the parts of the ranges
/// that make them up.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Run {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) parts: Vec<(Piece, usize, usize)>,
}

/// How a refresh of `[from, to)` is cut by the final ranges `met` (in
/// address order, apart): ranges that touch are one; of each, the whole
/// pages ([`inward`]) are a run; everything else goes to the old path, in
/// parts that touch made one.
pub(crate) fn plan(met: &[Piece], from: usize, to: usize, grid: usize, small: usize) -> (Vec<(usize, usize)>, Vec<Run>) {
    let mut groups: Vec<(usize, usize, Vec<Piece>)> = Vec::new();
    for p in met {
        let (a, b) = (p.start.max(from), p.end.min(to));
        if a >= b {
            continue;
        }
        match groups.last_mut() {
            Some(g) if g.1 == a => {
                g.1 = b;
                g.2.push(*p);
            }
            _ => groups.push((a, b, vec![*p])),
        }
    }
    let mut plain: Vec<(usize, usize)> = Vec::new();
    let mut runs = Vec::new();
    let mut at = from;
    for (s, e, pieces) in groups {
        let Some((a, b)) = inward(s, e, from, to, grid, small) else {
            continue;
        };
        push_plain(&mut plain, at, a);
        let parts = pieces
            .iter()
            .filter_map(|p| {
                let (x, y) = (p.start.max(a), p.end.min(b));
                (x < y).then_some((*p, x, y))
            })
            .collect();
        runs.push(Run { start: a, end: b, parts });
        at = b;
    }
    push_plain(&mut plain, at, to);
    (plain, runs)
}

/// `[from, to)` cut by `ranges` (in order, apart, each with its kind): each
/// part, and the kind of the range it lies in.
fn split(from: usize, to: usize, ranges: &[(usize, usize, u8)]) -> Vec<(usize, usize, Option<u8>)> {
    let mut out = Vec::new();
    let mut at = from;
    for &(x, y, kind) in ranges {
        let (a, b) = (x.max(at), y.min(to));
        if a >= b {
            continue;
        }
        if at < a {
            out.push((at, a, None));
        }
        out.push((a, b, Some(kind)));
        at = b;
    }
    if at < to {
        out.push((at, to, None));
    }
    out
}

static BOOK: RwLock<Option<Book>> = RwLock::new(None);
static HELD: Mutex<Option<Held>> = Mutex::new(None);
static GENERATION: AtomicU64 = AtomicU64::new(1);
/// The lowest start and highest end any final range had (never narrowed):
/// most refreshes lie outside, and are answered without a lock.
static SPAN: [AtomicUsize; 2] = [AtomicUsize::new(usize::MAX), AtomicUsize::new(0)];

fn with_book<T>(f: impl FnOnce(&Book) -> T) -> T {
    let book = BOOK.read().unwrap_or_else(|e| e.into_inner());
    match book.as_ref() {
        Some(b) => f(b),
        None => f(&Book::default()),
    }
}

/// The final range holding byte `at` (where the card is given it), if any:
/// the pager's chunk an ask lies in (`crate::chunkwin`). No lock outside the
/// span final ranges ever had, and no vector made.
#[allow(dead_code, reason = "for `crate::chunkwin`, which is not in this tree")]
pub(crate) fn chunk_at(at: usize) -> Option<Piece> {
    if armed() == 0 || !touches(at, at.saturating_add(1)) {
        return None;
    }
    with_book(|b| b.ranges.range(..=at).next_back().map(|(_, p)| *p).filter(|p| p.end > at))
}

/// The final ranges sharing a byte with `[from, to)`, in address order
/// (`crate::chunkwin`: asks past a chunk's end, and its census of all).
#[allow(dead_code, reason = "for `crate::chunkwin`, which is not in this tree")]
pub(crate) fn chunks_in(from: usize, to: usize) -> Vec<Piece> {
    if armed() == 0 || !touches(from, to) {
        return Vec::new();
    }
    with_book(|b| b.overlapping(from, to))
}

/// The CPU's chunk (a map's virtual chunk, at its window-B address) holding
/// byte `at`, if any (`crate::chunkwin`'s census). Kept with the audit only:
/// `None` always with `1`.
#[allow(dead_code, reason = "for `crate::chunkwin`, which is not in this tree")]
pub(crate) fn cpu_chunk_at(at: usize) -> Option<Piece> {
    if armed() != AUDIT || !touches(at, at.saturating_add(1)) {
        return None;
    }
    let cpu = CPU.read().unwrap_or_else(|e| e.into_inner());
    cpu.as_ref()?.ranges.range(..=at).next_back().map(|(_, p)| *p).filter(|p| p.end > at)
}

/// Whether releases are kept for [`ended_lately`] (`crate::chunkwin`'s
/// census sets it; nothing is kept without).
pub(crate) static KEEP_ENDED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// How long a release is kept (ms).
const ENDED_KEPT_MS: u64 = 60_000;
/// Final ranges the pager took back lately (with [`KEEP_ENDED`]): by start,
/// (end, when in ms, generation); and when they were last pruned.
static ENDED: Mutex<(BTreeMap<usize, (usize, u64, u64)>, u64)> = Mutex::new((BTreeMap::new(), 0));

/// `met`'s parts inside `[from, to)` were released now.
fn keep_ended(met: &[Piece], from: usize, to: usize) {
    let now = crate::host::now_ms();
    let mut ended = ENDED.lock().unwrap_or_else(|e| e.into_inner());
    let (map, pruned) = &mut *ended;
    for p in met {
        let (a, b) = (p.start.max(from), p.end.min(to));
        if a < b {
            map.insert(a, (b, now, p.generation));
        }
    }
    if now >= *pruned + 1000 {
        *pruned = now;
        map.retain(|_, v| now < v.1 + ENDED_KEPT_MS);
    }
}

/// The newest released range holding byte `at` that the pager took back
/// under a minute ago (with [`KEEP_ENDED`]), and how long ago in ms
/// (`crate::chunkwin`'s census: views left over released chunks).
#[allow(dead_code, reason = "for `crate::chunkwin`, which is not in this tree")]
pub(crate) fn ended_lately(at: usize) -> Option<(Piece, u64)> {
    if armed() == 0 || !KEEP_ENDED.load(Relaxed) {
        return None;
    }
    let now = crate::host::now_ms();
    let ended = ENDED.lock().unwrap_or_else(|e| e.into_inner());
    ended
        .0
        .range(..=at)
        .rev()
        .take(64)
        .filter(|(_, v)| v.0 > at && now < v.1 + ENDED_KEPT_MS)
        .max_by_key(|(_, v)| v.1)
        .map(|(&start, &(end, when, generation))| (Piece { start, end, generation, origin: 0 }, now.saturating_sub(when)))
}

fn with_book_mut<T>(f: impl FnOnce(&mut Book) -> T) -> T {
    let mut book = BOOK.write().unwrap_or_else(|e| e.into_inner());
    f(book.get_or_insert_with(Book::default))
}

/// Audit only: the CPU's chunks (maps' virtual chunks), from their map's
/// placement to their release, at their window-B address: the title writes
/// them as it likes (they are not final), and the audit counts what the old
/// path takes in them.
static CPU: RwLock<Option<Book>> = RwLock::new(None);

fn cpu_overlapping(from: usize, to: usize) -> Vec<Piece> {
    CPU.read().unwrap_or_else(|e| e.into_inner()).as_ref().map_or_else(Vec::new, |book| book.overlapping(from, to))
}

/// `[from, to)` (window B) is no CPU chunk any more.
fn cpu_end(from: usize, to: usize) {
    if armed() != AUDIT || !touches(from, to) {
        return;
    }
    if let Some(book) = CPU.write().unwrap_or_else(|e| e.into_inner()).as_mut() {
        book.cut(from, to);
    }
}

fn with_held<T>(f: impl FnOnce(&mut Held) -> T) -> T {
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    f(held.get_or_insert_with(Held::default))
}

#[inline]
fn touches(from: usize, to: usize) -> bool {
    from < to && from < SPAN[1].load(Relaxed) && to > SPAN[0].load(Relaxed)
}

/// What ended, counted under `why`; the copies' records and sums of
/// generations gone go.
fn count_ended(e: Ended, why: usize) {
    if e.pieces == 0 {
        return;
    }
    add(why, e.pieces);
    add(why + 1, e.bytes);
    if !e.gone.is_empty() {
        with_held(|h| e.gone.iter().for_each(|&g| h.forget(g)));
        if armed() == AUDIT {
            let mut sums = SUMS.lock().unwrap_or_else(|e| e.into_inner());
            e.gone.iter().for_each(|g| {
                sums.remove(g);
            });
        }
    }
}

// ---------------------------------------------------------------------------
// The audit's sums.

/// A generation's sums, taken at its placement: by 64 KiB block from `base`;
/// 0 where unknown (unreadable then, or written by us since).
struct Sums {
    base: usize,
    end: usize,
    blocks: Vec<u64>,
    /// The frame it was placed in.
    made: u64,
    /// The frame (plus one) it was last checked in.
    checked: u64,
    /// Its change was said.
    said: bool,
}

static SUMS: std::sync::LazyLock<Mutex<HashMap<u64, Sums>>> = std::sync::LazyLock::new(Default::default);

/// The sum of title memory `[a, b)`; 0 if it cannot be read.
fn sum(a: usize, b: usize) -> u64 {
    thread_local! {
        static SCRATCH: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    SCRATCH.with_borrow_mut(|s| {
        s.clear();
        s.resize(b - a, 0);
        // (Read as a refresh reads: a guarded page this touches is the
        // echo's, `crate::landreads`.)
        let _mark = crate::landreads::mark(crate::landreads::Who::Refresh);
        if !crate::host::read_into(a as *const u8, s) {
            return 0;
        }
        let hash = blake3::hash(&s[..]);
        let mut first = [0u8; 8];
        first.copy_from_slice(&hash.as_bytes()[..8]);
        u64::from_le_bytes(first).max(1)
    })
}

/// The 64 KiB blocks of `[base, end)` that meet `[a, b)`, as indices.
fn blocks_of(base: usize, end: usize, a: usize, b: usize) -> std::ops::Range<usize> {
    let (a, b) = (a.max(base), b.min(end));
    if a >= b {
        return 0..0;
    }
    (a - base) / BLOCK..(b - base).div_ceil(BLOCK)
}

/// Bytes the checks read in the frame [`BUDGET_FRAME`] names.
static BUDGET_USED: AtomicU64 = AtomicU64::new(0);
static BUDGET_FRAME: AtomicU64 = AtomicU64::new(0);

/// Whether `bytes` more may be read for checks this frame.
fn budget(bytes: u64) -> bool {
    let frame = crate::frame::current() + 1;
    if BUDGET_FRAME.swap(frame, Relaxed) != frame {
        BUDGET_USED.store(0, Relaxed);
    }
    BUDGET_USED.fetch_add(bytes, Relaxed) + bytes <= CHECK_BUDGET
}

/// The first changed ranges, for the line.
static FIRST_CHANGED: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

/// Audit: are the title's bytes of `p` within `[a, b)` what they were at its
/// placement? `once`: at most once a frame per generation. Counted; a change
/// is said (once per generation).
fn check(p: &Piece, a: usize, b: usize, once: bool) {
    let frame = crate::frame::current() + 1;
    let (base, end, made, want) = {
        let mut sums = SUMS.lock().unwrap_or_else(|e| e.into_inner());
        let Some(s) = sums.get_mut(&p.generation) else {
            return;
        };
        if once && s.checked == frame {
            return;
        }
        s.checked = frame;
        let range = blocks_of(s.base, s.end, a.max(p.start), b.min(p.end));
        let want: Vec<(usize, u64)> = range.map(|i| (i, s.blocks[i])).filter(|w| w.1 != 0).collect();
        (s.base, s.end, s.made, want)
    };
    if want.is_empty() {
        return;
    }
    let bytes: usize = want.iter().map(|&(i, _)| (base + (i + 1) * BLOCK).min(end) - (base + i * BLOCK)).sum();
    if !budget(bytes as u64) {
        add(C_UNCHECKED, 1);
        return;
    }
    add(C_CHECKS, 1);
    add(C_CHECK_BYTES, bytes as u64);
    let differing: Vec<usize> = want
        .iter()
        .filter(|&&(i, was)| {
            let now = sum(base + i * BLOCK, (base + (i + 1) * BLOCK).min(end));
            now != 0 && now != was
        })
        .map(|&(i, _)| i)
        .collect();
    if differing.is_empty() {
        add(C_SAME, 1);
        return;
    }
    // A range that ended or was cut while its bytes were read (a write of
    // ours, a release): what was read says nothing of it.
    if !with_book(|book| book.holds(p)) {
        return;
    }
    let mut sums = SUMS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(s) = sums.get_mut(&p.generation) else {
        return;
    };
    // (Blocks a write of ours made unknown meanwhile.)
    if !differing.iter().any(|&i| s.blocks[i] != 0) {
        return;
    }
    add(C_CHANGED, 1);
    if s.said {
        return;
    }
    s.said = true;
    drop(sums);
    let n = EVER_CHANGED.fetch_add(1, Relaxed) + 1;
    {
        let mut first = FIRST_CHANGED.lock().unwrap_or_else(|e| e.into_inner());
        if first.len() < 4 {
            first.push((p.start, p.end - p.start));
        }
    }
    if n <= 16 || n.is_power_of_two() {
        let at = base + differing[0] * BLOCK;
        tracing::warn!(
            address = format_args!("{:#x}", p.start),
            size = p.end - p.start,
            title_address = format_args!("{:#x}", p.origin),
            generation = p.generation,
            first_block_changed = format_args!("{at:#x}"),
            blocks_changed = differing.len(),
            frames_since_placement = crate::frame::current().saturating_sub(made),
            ranges_so_far = n,
            "stream finals: a final range's title bytes changed after its placement (VICTORY_STREAM_FINALS=audit; said once \
             per range)"
        );
    }
}

// ---------------------------------------------------------------------------
// The counts.

static COUNTS: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];
const C_PLACEMENTS: usize = 0;
const C_MADE: usize = 1;
const C_MADE_BYTES: usize = 2;
const C_RELEASES: usize = 3;
const C_MAP_RELEASES: usize = 4;
const C_FILLS: usize = 5;
/// Pairs (pieces, bytes) by why they ended.
const E_REPLACED: usize = 6;
const E_RELEASED: usize = 8;
const E_OURS: usize = 10;
const E_FILLED: usize = 12;
/// Refreshes that met final ranges; the bytes of final ranges they met.
const C_REFRESHES: usize = 14;
const C_MET_BYTES: usize = 15;
/// Audit: what the old path took again inside final ranges the copy held
/// (bytes, parts, ns of those parts all, taken or not), what it took the
/// first time, and what it took within [`FILL_FRAMES`] of a vertex fill.
const A_AGAIN_BYTES: usize = 16;
const A_AGAIN_PARTS: usize = 17;
const A_HELD_NS: usize = 18;
const A_FIRST_BYTES: usize = 19;
const A_FILLED_BYTES: usize = 20;
/// Serve: parts passed over and their bytes; copied once, bytes and ns.
const S_PASSED: usize = 21;
const S_PASSED_BYTES: usize = 22;
const S_ONCE_BYTES: usize = 23;
const S_ONCE_NS: usize = 24;
/// Final ranges a refresh met left to the old path whole (no whole page of
/// their own in it).
const C_SMALL: usize = 25;
/// Audit checks: done, bytes read, found the same, found changed, skipped
/// for the budget.
const C_CHECKS: usize = 26;
const C_CHECK_BYTES: usize = 27;
const C_SAME: usize = 28;
const C_CHANGED: usize = 29;
const C_UNCHECKED: usize = 30;
/// Audit: bytes summed at placements.
const C_SUM_BYTES: usize = 31;
/// Maps freed through the stream devices (`xmem_pager_free_resource_map`).
const C_FREE_MAPS: usize = 32;
/// Runs of whole pages of final ranges in refreshes; the bytes of final
/// ranges met that lay outside them.
const C_RUNS: usize = 33;
const C_SMALL_BYTES: usize = 34;
/// Audit: what the old path took inside the CPU's chunks; their bytes made.
const A_CPU_BYTES: usize = 35;
const C_CPU_MADE_BYTES: usize = 36;
/// Pair (pieces, bytes): ended by the runtime's table's notes of a change
/// ([`seen`]: the title's own writes through another view, remaps, writes
/// told).
const E_SEEN: usize = 37;
/// Serve: parts left to the old path, held or not, as a page of theirs is not
/// shown by the runtime's table now or bytes are coming into one; their
/// bytes.
const S_NOT_TABLE: usize = 39;
const S_NOT_TABLE_BYTES: usize = 40;
/// Check: parts passed over and compared, their bytes, ns; found differing
/// and still final after a wait (and taken), their bytes; differing at
/// first but ended or the same after the wait.
const K_CHECKED: usize = 41;
const K_CHECKED_BYTES: usize = 42;
const K_NS: usize = 43;
const K_MISMATCH: usize = 44;
const K_MISMATCH_BYTES: usize = 45;
const K_RACED: usize = 46;
/// Whole: refreshes passed over whole; refreshes the old path ran whole.
const W_PASSED: usize = 47;
const W_OLD: usize = 48;
const N: usize = 49;

/// Check: parts found differing since the start.
static EVER_MISMATCHED: AtomicU64 = AtomicU64::new(0);

static EVER_CHANGED: AtomicU64 = AtomicU64::new(0);
static EVER_PLACED: AtomicU64 = AtomicU64::new(0);

#[inline]
fn add(what: usize, n: u64) {
    if n != 0 {
        COUNTS[what].fetch_add(n, Relaxed);
    }
}

// ---------------------------------------------------------------------------
// What the title says (the detours' bodies).

/// The pager's windows as the title's globals hold them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Windows {
    /// Window A's base (the CPU's).
    pub(crate) cpu: usize,
    /// Each window's bytes.
    pub(crate) size: usize,
    /// Window B's base (the card's).
    pub(crate) gpu: usize,
}

impl Windows {
    /// The address the card is given for title address `at`: moved from
    /// window A to window B, as the title does; else itself.
    pub(crate) fn bound(&self, at: usize) -> usize {
        if self.size != 0 && at >= self.cpu && at - self.cpu < self.size { at - self.cpu + self.gpu } else { at }
    }
}

/// Where the title keeps window A, its size and window B (absolute).
static WINDOW_AT: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];

fn windows() -> Windows {
    let read = |i: usize| {
        let at = WINDOW_AT[i].load(Relaxed);
        // SAFETY: a global of the title's image, eight bytes, compared at load
        // (`victory_loader::stream_events`); 0 before it is known.
        if at == 0 { 0 } else { unsafe { (at as *const usize).read_volatile() } }
    };
    Windows { cpu: read(0), size: read(1), gpu: read(2) }
}

/// A placed map's physical chunks were said final: each is, with a new
/// generation, in place of what it meets. Its virtual chunks (the CPU's) end
/// what is final under them first (memory handed out again, its release not
/// seen), and go into the audit's book of them.
fn placed(physical: &[(usize, usize)], virtuals: &[(usize, usize)]) {
    add(C_PLACEMENTS, 1);
    let w = windows();
    for &(title, size) in virtuals {
        let start = w.bound(title);
        if title != 0 && size != 0 {
            end(start, start.saturating_add(size), E_REPLACED, false);
        }
    }
    for &(title, size) in physical {
        if title == 0 || size == 0 {
            continue;
        }
        let start = w.bound(title);
        let Some(end) = start.checked_add(size) else {
            continue;
        };
        make(start, end, title);
    }
    if armed() != AUDIT {
        return;
    }
    let mut cpu = CPU.write().unwrap_or_else(|e| e.into_inner());
    let book = cpu.get_or_insert_with(Book::default);
    // (CPU chunks under the physical ones were handed out again.)
    for &(title, size) in physical {
        let start = w.bound(title);
        book.cut(start, start.saturating_add(size));
    }
    for &(title, size) in virtuals {
        let start = w.bound(title);
        let Some(end) = start.checked_add(size).filter(|_| title != 0 && size != 0) else {
            continue;
        };
        book.make(Piece { start, end, generation: 0, origin: title });
        add(C_CPU_MADE_BYTES, size as u64);
        SPAN[0].fetch_min(start, Relaxed);
        SPAN[1].fetch_max(end, Relaxed);
    }
}

/// A chunk at title address `address` goes back to the pager: final no
/// more (physical) or no CPU chunk any more (virtual).
fn gone(address: usize, size: usize, physical: bool) {
    if address == 0 {
        return;
    }
    let start = windows().bound(address);
    let to = start.saturating_add(size.max(1));
    if physical {
        end(start, to, E_RELEASED, true);
    } else {
        cpu_end(start, to);
    }
}

/// `[start, end)` final from now on with a new generation.
fn make(start: usize, end: usize, origin: usize) {
    let generation = GENERATION.fetch_add(1, Relaxed);
    // The audit's sums, before the range is in the books.
    if armed() == AUDIT {
        let blocks: Vec<u64> = (start..end).step_by(BLOCK).map(|a| sum(a, (a + BLOCK).min(end))).collect();
        add(C_SUM_BYTES, (end - start) as u64);
        SUMS.lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(generation, Sums { base: start, end, blocks, made: crate::frame::current(), checked: 0, said: false });
    }
    with_held(|h| h.born(generation));
    let e = with_book_mut(|book| book.make(Piece { start, end, generation, origin }));
    SPAN[0].fetch_min(start, Relaxed);
    SPAN[1].fetch_max(end, Relaxed);
    add(C_MADE, 1);
    add(C_MADE_BYTES, (end - start) as u64);
    EVER_PLACED.fetch_add(1, Relaxed);
    count_ended(e, E_REPLACED);
}

/// `[from, to)` stops being final, counted under `why`; with `check`
/// (a release, audit) its bytes are checked first, as they still are.
fn end(from: usize, to: usize, why: usize, check_first: bool) {
    if !touches(from, to) {
        return;
    }
    let met = with_book(|book| book.overlapping(from, to));
    if met.is_empty() {
        return;
    }
    if check_first && armed() == AUDIT {
        for p in &met {
            check(p, from, to, false);
        }
    }
    if why == E_RELEASED && KEEP_ENDED.load(Relaxed) {
        keep_ended(&met, from, to);
    }
    let e = with_book_mut(|book| book.cut(from, to));
    // Blocks of generations that stay final in part: what was written there
    // is not what was summed.
    if armed() == AUDIT && !e.cut.is_empty() {
        let mut sums = SUMS.lock().unwrap_or_else(|e| e.into_inner());
        for g in &e.cut {
            if let Some(s) = sums.get_mut(g) {
                for i in blocks_of(s.base, s.end, from, to) {
                    s.blocks[i] = 0;
                }
            }
        }
    }
    count_ended(e, why);
}

/// Title memory `[at, at + len)` is about to be (or was just) written by code
/// of ours, or remapped or freed (`crate::watch`): nothing there is final any
/// more, at the address and at its window-B address.
#[inline]
pub(crate) fn wrote(at: usize, len: usize) {
    if armed() == 0 || len == 0 {
        return;
    }
    wrote_cold(at, len);
}

#[cold]
fn wrote_cold(at: usize, len: usize) {
    ended_at(at, len, E_OURS);
}

/// [`wrote`] and [`seen`]: `[at, at + len)` and its window-B address end,
/// counted under `why`.
fn ended_at(at: usize, len: usize, why: usize) {
    let to = at.saturating_add(len);
    end(at, to, why, false);
    cpu_end(at, to);
    let w = windows();
    let bound = w.bound(at);
    if bound != at {
        // (What lies in window A of it.)
        let n = len.min(w.cpu + w.size - at);
        end(bound, bound.saturating_add(n), why, false);
        cpu_end(bound, bound.saturating_add(n));
    }
}

/// The runtime's table noted a change of its `pages` (64 KiB page numbers,
/// in order; `crate::soft`'s one way in, whatever the change: the title's
/// write through another view of the page, opened or found open, a remap, a
/// write told). What `1` passes over is only ever table pages ([`refresh`]),
/// and every change of one reaches this before anything ordered after it
/// reads the page, so nothing final there outlives a change the old path
/// would have seen by the stamps. Whole pages: the old path takes them whole
/// too.
#[inline]
pub(crate) fn seen(pages: &[usize]) {
    if armed() == 0 || pages.is_empty() {
        return;
    }
    seen_cold(pages);
}

#[cold]
fn seen_cold(pages: &[usize]) {
    for (at, len) in page_runs(pages) {
        ended_at(at, len, E_SEEN);
    }
}

/// `whole` ([`refresh`]): the refresh `[from, to)` of copy `copy`, planned
/// as `parts` (the old path's, outside whole pages of final ranges) and
/// `runs`. Passed over whole if it is all in runs ([`all_passable`]);
/// else the old path once over all of it, as without final ranges (`1`
/// cut it into parts and asked each: copyB-oa-fix-1..3, the lane's
/// refreshes 477 -> 795 a frame, the kernel asked 702 -> 905 times, the
/// lane 2 ms longer), and the runs held from then on: what it took is
/// what is there, and a change after it ends the range ([`seen`]).
fn whole(copy: u64, from: usize, to: usize, parts: &[(usize, usize)], runs: &[Run], plain: &mut impl FnMut(usize, usize) -> usize) -> usize {
    let held: Vec<Vec<bool>> = with_held(|h| {
        runs.iter().map(|r| r.parts.iter().map(|&(p, a, b)| h.missing(p.generation, copy, a, b).is_empty()).collect()).collect()
    });
    let table: Vec<Vec<bool>> =
        runs.iter().map(|r| r.parts.iter().map(|&(_, a, b)| crate::soft::all(a, b) && !crate::soft::coming(a, b)).collect()).collect();
    if all_passable(parts, &held, &table) {
        add(W_PASSED, 1);
        for r in runs {
            for &(_, a, b) in &r.parts {
                add(S_PASSED, 1);
                add(S_PASSED_BYTES, (b - a) as u64);
            }
        }
        return 0;
    }
    add(W_OLD, 1);
    let n = plain(from, to);
    // Held only where a page is the table's: elsewhere a write would be
    // seen at an asking alone.
    with_held(|h| {
        for (r, table) in runs.iter().zip(&table) {
            for (&(p, a, b), &t) in r.parts.iter().zip(table) {
                if t {
                    h.mark(p.generation, copy, a, b);
                }
            }
        }
    });
    n
}

/// `whole`'s rule: a refresh is passed over only if nothing of it lies
/// outside whole pages of final ranges (`parts` empty), and every part of
/// them is held by the copy and the runtime's table's (`held`, `table`: by
/// run, by part).
fn all_passable(parts: &[(usize, usize)], held: &[Vec<bool>], table: &[Vec<bool>]) -> bool {
    parts.iter().all(|&(a, b)| b <= a) && held.iter().flatten().all(|&h| h) && table.iter().flatten().all(|&t| t) && !held.is_empty()
}

/// `pages` (page numbers, in order) as runs of addresses and lengths.
fn page_runs(pages: &[usize]) -> Vec<(usize, usize)> {
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for &page in pages {
        match runs.last_mut() {
            Some((at, len)) if *at + *len == page * PAGE => *len += PAGE,
            _ => runs.push((page * PAGE, PAGE)),
        }
    }
    runs
}

/// The checking mode's verdict on a part passed over: its bytes against the
/// title's at first, whether it was still final after a wait, and the bytes
/// once more then.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    /// As the copy holds them.
    Same,
    /// Differing at first, but the range ended meanwhile (a change noted
    /// once its bytes were there: the old path would have read the same at
    /// that moment) or the bytes were the same after all.
    Raced,
    /// Differing, still final after the wait: what `1` would have missed.
    Mismatch,
}

fn verdict(same_first: bool, still_final: bool, same_again: bool) -> Verdict {
    if same_first {
        Verdict::Same
    } else if still_final && !same_again {
        Verdict::Mismatch
    } else {
        Verdict::Raced
    }
}

/// Whether `[a, b)` still lies in one final range of `generation`.
fn still_final(generation: u64, a: usize, b: usize) -> bool {
    with_book(|book| book.overlapping(a, b).iter().any(|q| q.generation == generation && q.start <= a && q.end >= b))
}

/// How long the check waits before it calls a part differing: a change the
/// runtime notes once its bytes are there (DirectStorage, a write told) is
/// seen by the old path no sooner.
const CHECK_WAIT: std::time::Duration = std::time::Duration::from_millis(2);

/// The checking mode, for part `[a, b)` of `generation` passed over: the
/// copy's bytes against the title's ([`verdict`]). A mismatch is counted,
/// said (the first 16, then at powers of two) and mended: the range ends
/// there and the old path takes the part. Returns what that copied.
fn check_passed(
    generation: u64,
    a: usize,
    b: usize,
    same: &mut impl FnMut(usize, usize) -> bool,
    plain: &mut impl FnMut(usize, usize) -> usize,
) -> usize {
    let began = std::time::Instant::now();
    add(K_CHECKED, 1);
    add(K_CHECKED_BYTES, (b - a) as u64);
    let first = same(a, b);
    let v = if first {
        Verdict::Same
    } else {
        std::thread::sleep(CHECK_WAIT);
        let still = still_final(generation, a, b);
        verdict(false, still, !still || same(a, b))
    };
    add(K_NS, began.elapsed().as_nanos() as u64);
    match v {
        Verdict::Same => 0,
        Verdict::Raced => {
            add(K_RACED, 1);
            0
        }
        Verdict::Mismatch => {
            add(K_MISMATCH, 1);
            add(K_MISMATCH_BYTES, (b - a) as u64);
            let n = EVER_MISMATCHED.fetch_add(1, Relaxed) + 1;
            if n <= 16 || n.is_power_of_two() {
                tracing::warn!(
                    address = format_args!("{a:#x}"),
                    bytes = b - a,
                    generation,
                    in_table = crate::soft::all(a, b),
                    so_far = n,
                    "stream finals: a part passed over differs from the title's bytes and is still final \
                     (VICTORY_STREAM_FINALS=check; ended and taken by the old path)"
                );
            }
            ended_at(a, b - a, E_SEEN);
            plain(a, b)
        }
    }
}

/// Vertex copies' buffers filled lately (audit): start, (end, frame).
static FILLED: Mutex<BTreeMap<usize, (usize, u64)>> = Mutex::new(BTreeMap::new());

/// The title filled a vertex copy's buffer of `len` bytes at `memory`: what
/// was final there is not; for the audit, its bytes are rewritten ones.
fn filled(memory: usize, len: usize) {
    if memory == 0 || len == 0 || len > 1 << 30 {
        return;
    }
    add(C_FILLS, 1);
    let w = windows();
    let start = w.bound(memory);
    end(memory, memory + len, E_FILLED, false);
    if start != memory {
        end(start, start + len, E_FILLED, false);
    }
    if armed() == AUDIT {
        let frame = crate::frame::current();
        let mut f = FILLED.lock().unwrap_or_else(|e| e.into_inner());
        let over: Vec<usize> = f.range(..start + len).rev().take_while(|(_, v)| v.0 > start).map(|(&k, _)| k).collect();
        over.iter().for_each(|k| {
            f.remove(k);
        });
        f.insert(start, (start + len, frame));
        SPAN[0].fetch_min(start, Relaxed);
        SPAN[1].fetch_max(start + len, Relaxed);
    }
}

/// The vertex fills of the last [`FILL_FRAMES`] frames that meet `[from, to)`.
fn filled_in(from: usize, to: usize) -> Vec<(usize, usize)> {
    let since = crate::frame::current().saturating_sub(FILL_FRAMES);
    let f = FILLED.lock().unwrap_or_else(|e| e.into_inner());
    let mut v: Vec<(usize, usize)> =
        f.range(..to).rev().take_while(|(_, v)| v.0 > from).filter(|(_, v)| v.1 >= since).map(|(&k, v)| (k, v.0)).collect();
    v.reverse();
    v
}

thread_local! {
    /// A refresh of ours is under way on this thread: the old path's parts it
    /// hands on are not cut again.
    static INSIDE: Cell<bool> = const { Cell::new(false) };
}

struct Inside;

impl Drop for Inside {
    fn drop(&mut self) {
        INSIDE.set(false);
    }
}

/// Kinds of the audit's marks in a refresh.
const IN_FILL: u8 = 1;
const IN_CPU: u8 = 2;

/// Audit: the whole pages of `[from, to)` ([`inward`]) in the CPU's chunks
/// and in vertex fills of the last [`FILL_FRAMES`] frames, in order and
/// apart (a fill before a CPU chunk where both are), with their kind.
fn marks(from: usize, to: usize) -> Vec<(usize, usize, u8)> {
    let mut all: Vec<(usize, usize, u8)> = filled_in(from, to)
        .into_iter()
        .map(|(a, b)| (a, b, IN_FILL))
        .chain(cpu_overlapping(from, to).into_iter().map(|p| (p.start, p.end, IN_CPU)))
        .filter_map(|(a, b, kind)| inward(a.max(from), b.min(to), from, to, PAGE, SMALL).map(|(a, b)| (a, b, kind)))
        .collect();
    all.sort_by_key(|m| (m.0, m.2));
    let mut out: Vec<(usize, usize, u8)> = Vec::with_capacity(all.len());
    for (a, b, kind) in all {
        let a = out.last().map_or(a, |last| a.max(last.1));
        if a < b {
            out.push((a, b, kind));
        }
    }
    out
}

/// A host copy's refresh of `[from, to)` (inside the copy), at the head of
/// `crate::shadow::Shadow::update_free`: `copy` the copy's number, `plain`
/// the old path for a part, `take` a plain copy of a part from title memory;
/// each returns the bytes it copied. `same` (the checking mode only): whether
/// the title's bytes of a part are what the copy holds. Returns what was
/// copied in all, or
/// `None` (nothing done) when no final range is met (nor, with the audit, a
/// CPU chunk or a vertex fill).
///
/// Final ranges are cut from the refresh at whole pages ([`plan`]), so the
/// old path is asked as often as before, or less, and keeps its notes of
/// whole pages; what each copy holds is looked up and noted under one lock
/// a refresh.
pub(crate) fn refresh(
    copy: u64,
    from: usize,
    to: usize,
    mut plain: impl FnMut(usize, usize) -> usize,
    mut take: impl FnMut(usize, usize) -> usize,
    mut same: impl FnMut(usize, usize) -> bool,
) -> Option<usize> {
    let armed = armed();
    if armed == 0 || !touches(from, to) || INSIDE.get() {
        return None;
    }
    let met = with_book(|book| book.overlapping(from, to));
    let marks = if armed == AUDIT { marks(from, to) } else { Vec::new() };
    if met.is_empty() && marks.is_empty() {
        return None;
    }
    INSIDE.set(true);
    let _inside = Inside;
    let (parts, runs) = plan(&met, from, to, PAGE, SMALL);
    let met_bytes: usize = met.iter().map(|p| p.end.min(to).saturating_sub(p.start.max(from))).sum();
    let run_bytes: usize = runs.iter().map(|r| r.end - r.start).sum();
    add(C_SMALL, (met.len() - runs.iter().map(|r| r.parts.len()).sum::<usize>()) as u64);
    add(C_SMALL_BYTES, met_bytes.saturating_sub(run_bytes) as u64);
    if !runs.is_empty() {
        add(C_REFRESHES, 1);
        add(C_RUNS, runs.len() as u64);
        add(C_MET_BYTES, run_bytes as u64);
    }
    if armed == WHOLE {
        return Some(whole(copy, from, to, &parts, &runs, &mut plain));
    }
    let mut copied = 0;
    // The old path, as before; with the audit, what it takes in CPU chunks
    // and beside vertex fills counted apart.
    for (a, b) in parts {
        if marks.is_empty() {
            copied += plain(a, b);
            continue;
        }
        for (x, y, kind) in split(a, b, &marks) {
            let n = plain(x, y);
            copied += n;
            match kind {
                Some(IN_FILL) => add(A_FILLED_BYTES, n as u64),
                Some(IN_CPU) => add(A_CPU_BYTES, n as u64),
                _ => {}
            }
        }
    }
    if runs.is_empty() {
        return Some(copied);
    }
    let wanted: Vec<Vec<Vec<(usize, usize)>>> = with_held(|h| {
        runs.iter().map(|r| r.parts.iter().map(|&(p, a, b)| h.missing(p.generation, copy, a, b)).collect()).collect()
    });
    if armed == AUDIT {
        // Each run as one part of the old path's; held if the copy held all
        // of it.
        let mut again: Vec<(Piece, usize, usize)> = Vec::new();
        for (r, want) in runs.iter().zip(&wanted) {
            let held = want.iter().all(Vec::is_empty);
            let began = std::time::Instant::now();
            let n = plain(r.start, r.end);
            let ns = began.elapsed().as_nanos() as u64;
            copied += n;
            if held {
                add(A_HELD_NS, ns);
                if n > 0 {
                    add(A_AGAIN_BYTES, n as u64);
                    add(A_AGAIN_PARTS, 1);
                    again.extend(&r.parts);
                }
            } else {
                add(A_FIRST_BYTES, n as u64);
            }
        }
        with_held(|h| runs.iter().flat_map(|r| &r.parts).for_each(|&(p, a, b)| h.mark(p.generation, copy, a, b)));
        for (p, a, b) in again {
            check(&p, a, b, true);
        }
        return Some(copied);
    }
    let mut taken: Vec<(u64, usize, usize)> = Vec::new();
    for (r, want) in runs.iter().zip(&wanted) {
        for (&(p, a, b), want) in r.parts.iter().zip(want) {
            // Served (passed over, or taken once) only where each page is the
            // runtime's table's now and no bytes are coming into one: every
            // change of such a page is noted ([`seen`] ends the range). Other
            // view memory is guarded, and a block left open
            // (`VICTORY_GUARD_REST`, a write before the range began) sees
            // later writes only at an asking: the old path asks. (So nothing
            // here touches memory `crate::cardall` may own: it owns only
            // memory it can guard, never a table page, which maps nothing.)
            if !crate::soft::all(a, b) || crate::soft::coming(a, b) {
                add(S_NOT_TABLE, 1);
                add(S_NOT_TABLE_BYTES, (b - a) as u64);
                copied += plain(a, b);
                continue;
            }
            if want.is_empty() {
                add(S_PASSED, 1);
                add(S_PASSED_BYTES, (b - a) as u64);
                if armed == CHECK {
                    copied += check_passed(p.generation, a, b, &mut same, &mut plain);
                }
                continue;
            }
            let began = std::time::Instant::now();
            for &(x, y) in want {
                copied += take(x, y);
                add(S_ONCE_BYTES, (y - x) as u64);
                taken.push((p.generation, x, y));
            }
            add(S_ONCE_NS, began.elapsed().as_nanos() as u64);
            add(S_PASSED_BYTES, (b - a - want.iter().map(|w| w.1 - w.0).sum::<usize>()) as u64);
        }
    }
    if !taken.is_empty() {
        with_held(|h| taken.iter().for_each(|&(g, x, y)| h.mark(g, copy, x, y)));
    }
    Some(copied)
}

// ---------------------------------------------------------------------------
// The detours (`victory_loader::stream_events` places them; the names are
// its).

/// The loader's names, in the order of [`ORIGINALS`].
const HOOKS: [&str; 7] = [
    "xmem_pager_writeback_ranges_if_unaliased_q",
    "xmem_stream_free_single_chunk_q",
    "xmem_resource_map_release_q",
    "gbuf_vertex_copy_fill_q",
    "gbuf_vertex_copy_fill_from_editor_q",
    "gbuf_vertex_copy_fill_b_q",
    "xmem_pager_free_resource_map",
];
const PLACE: usize = 0;
const RELEASE: usize = 1;
const RELEASE_MAP: usize = 2;
const FILLS: usize = 3;
const FREE_MAP: usize = 6;

/// The trampolines: the title's functions as they were.
static ORIGINALS: [AtomicUsize; 7] = [const { AtomicUsize::new(0) }; 7];

type Title = unsafe extern "system" fn(usize, usize, usize, usize) -> usize;

/// The title's own function `i`.
///
/// # Safety
/// Its trampoline is set ([`hooked`] before any detour runs).
#[inline]
unsafe fn title(i: usize) -> Title {
    // SAFETY: set to a trampoline of that signature before the title runs.
    unsafe { std::mem::transmute::<usize, Title>(ORIGINALS[i].load(Relaxed)) }
}

/// A value of `T` at `at` (title memory, any alignment).
///
/// # Safety
/// `at` is readable for `T`.
unsafe fn get<T: Copy>(at: usize) -> T {
    // SAFETY: the caller's.
    unsafe { (at as *const T).read_unaligned() }
}

/// A resource map's chunks: counts of virtual and physical chunks in its
/// first two bytes, 24-byte chunks `{source, destination, size}` from +16, the
/// physical ones after the virtual ones; (destination, size) of each, the
/// physical ones (`physical`) or the virtual ones (the CPU's).
///
/// # Safety
/// `map` is a map the title passed to one of its functions, alive for the
/// call.
unsafe fn chunks(map: usize, physical: bool) -> Vec<(usize, usize)> {
    // SAFETY: by the contract, the header and the chunks it counts.
    unsafe {
        let (virtuals, physicals) = (usize::from(get::<u8>(map)), usize::from(get::<u8>(map + 1)));
        let which = if physical { virtuals..virtuals + physicals } else { 0..virtuals };
        which.map(|i| (get::<u64>(map + 16 + 24 * i + 8) as usize, get::<u64>(map + 16 + 24 * i + 16) as usize)).collect()
    }
}

/// `xmem_pager_writeback_ranges_if_unaliased_q(map)`: the title's (it writes
/// the chunks' cache lines back when the windows are one), then the map's
/// physical chunks are final.
extern "system" fn place(map: usize, b: usize, c: usize, d: usize) -> usize {
    // SAFETY: the title's function, with its own arguments.
    let result = unsafe { title(PLACE)(map, b, c, d) };
    if map != 0 && armed() != 0 {
        // SAFETY: the map the title passed, alive for the call.
        let (physical, virtuals) = unsafe { (chunks(map, true), chunks(map, false)) };
        placed(&physical, &virtuals);
    }
    result
}

/// `xmem_stream_free_single_chunk_q(address, size, is_physical)`: a physical
/// chunk (the flag a byte) stops being final, then goes back.
extern "system" fn release(address: usize, size: usize, physical: usize, d: usize) -> usize {
    if address != 0 && armed() != 0 {
        add(C_RELEASES, u64::from(physical & 0xff != 0));
        gone(address, size, physical & 0xff != 0);
    }
    // SAFETY: the title's function, with its own arguments.
    unsafe { title(RELEASE)(address, size, physical, d) }
}

/// `xmem_resource_map_release_q(manager, map)`: the map's chunks that go back
/// other than through `xmem_stream_free_single_chunk_q` (under 0x801 bytes;
/// all of a map with a page count at +2) stop being final, then the map goes.
extern "system" fn release_map(manager: usize, map: usize, c: usize, d: usize) -> usize {
    if map != 0 && armed() != 0 {
        add(C_MAP_RELEASES, 1);
        // SAFETY: the map the title passed, alive for the call.
        let whole = unsafe { get::<u16>(map + 2) != 0 };
        for physical in [true, false] {
            // SAFETY: as above.
            for (address, size) in unsafe { chunks(map, physical) } {
                if whole || size < 0x801 {
                    gone(address, size, physical);
                }
            }
        }
    }
    // SAFETY: the title's function, with its own arguments.
    unsafe { title(RELEASE_MAP)(manager, map, c, d) }
}

/// `xmem_pager_free_resource_map(cmds, map)`, which the stream devices reach
/// through their tables (not through the two above): all the map's chunks go
/// back, so none is final any more; then the title's.
extern "system" fn free_map(cmds: usize, map: usize, c: usize, d: usize) -> usize {
    if map != 0 && armed() != 0 {
        add(C_FREE_MAPS, 1);
        for physical in [true, false] {
            // SAFETY: the map the title passed, alive for the call.
            for (address, size) in unsafe { chunks(map, physical) } {
                gone(address, size, physical);
            }
        }
    }
    // SAFETY: the title's function, with its own arguments.
    unsafe { title(FREE_MAP)(cmds, map, c, d) }
}

/// One of the three vertex-copy fills `fn(owner, ..)`: the title's, then the
/// vertex buffer of the copy the owner shows now (+32 the copy, its +32 the
/// buffer object; the buffer's +0x18 memory, +8 count, +0xC stride) was
/// rewritten.
fn fill<const I: usize>(owner: usize, b: usize, c: usize, d: usize) -> usize {
    // SAFETY: the title's function, with its own arguments (at most four,
    // all integers).
    let result = unsafe { title(FILLS + I)(owner, b, c, d) };
    if owner != 0 && armed() != 0 {
        // SAFETY: the owner the title passed, alive for the call, and the
        // copy and buffer it holds (null where none was made).
        let (memory, len) = unsafe {
            let copy = get::<usize>(owner + 32);
            let buffer = if copy == 0 { 0 } else { get::<usize>(copy + 32) };
            if buffer == 0 {
                (0, 0)
            } else {
                let count = get::<u32>(buffer + 8) as usize;
                let stride = usize::from(get::<u16>(buffer + 0xc) & 0xfff);
                (get::<u64>(buffer + 0x18) as usize, count * stride)
            }
        };
        filled(memory, len);
    }
    result
}

extern "system" fn fill_0(a: usize, b: usize, c: usize, d: usize) -> usize {
    fill::<0>(a, b, c, d)
}

extern "system" fn fill_1(a: usize, b: usize, c: usize, d: usize) -> usize {
    fill::<1>(a, b, c, d)
}

extern "system" fn fill_2(a: usize, b: usize, c: usize, d: usize) -> usize {
    fill::<2>(a, b, c, d)
}

/// The functions of ours, by the loader's names.
pub fn ours() -> [(&'static str, usize); 7] {
    let f: [Title; 7] = [place, release, release_map, fill_0, fill_1, fill_2, free_map];
    std::array::from_fn(|i| (HOOKS[i], f[i] as usize))
}

/// The detours are in place: `trampolines` by name, `windows` where the
/// title keeps window A, its size and window B. Every one is needed; else
/// nothing is final.
pub fn hooked(trampolines: &[(&str, usize)], windows: [usize; 3]) -> Result<(), String> {
    let armed = match mode() {
        Mode::Off => return Err("not asked".into()),
        Mode::Audit => AUDIT,
        Mode::Serve => SERVE,
        Mode::Check => CHECK,
        Mode::Whole => WHOLE,
    };
    if windows.contains(&0) {
        return Err("the pager's windows unknown".into());
    }
    for (i, name) in HOOKS.iter().enumerate() {
        let Some(&(_, t)) = trampolines.iter().find(|(n, _)| n == name).filter(|(_, t)| *t != 0) else {
            return Err(format!("no trampoline for {name}"));
        };
        ORIGINALS[i].store(t, Relaxed);
    }
    for (slot, at) in WINDOW_AT.iter().zip(windows) {
        slot.store(at, Relaxed);
    }
    ARMED.store(armed, Relaxed);
    tracing::info!(
        "stream finals (VICTORY_STREAM_FINALS={}): streamed chunks are final from their placement to their release, byte-exact; {}",
        mode_name(armed),
        if armed == AUDIT {
            "refreshes run the old path everywhere, the whole pages of final ranges as parts of their own: what it takes again \
             there is counted and timed, and the title's bytes there checked against sums taken at placement (64 KiB blocks); \
             what it takes in the CPU's chunks (maps' virtual chunks) and beside vertex fills is counted; nothing else changes"
        } else if armed == CHECK {
            "the whole pages of a final range a host copy holds at its generation, each shown by the runtime's table, are \
             neither asked about nor copied again, and each such part is compared with the title's bytes (what differs and \
             is still final 2 ms later is counted, said and taken); what it does not hold is copied once; a change the \
             table notes ends what is final in its pages"
        } else if armed == WHOLE {
            "a refresh that lies all in whole pages of final ranges a host copy holds at their generation, each shown by \
             the runtime's table, is neither asked about nor copied; any other refresh that meets final ranges runs the old \
             path once over all of it, and its final runs on table pages are held from then on; a change the table notes \
             ends what is final in its pages"
        } else {
            "the whole pages of a final range a host copy holds at its generation, each shown by the runtime's table, are \
             neither asked about nor copied again; what it does not hold is copied once; a change the table notes ends what \
             is final in its pages"
        }
    );
    lines();
    Ok(())
}

/// The switch's value for `armed`.
fn mode_name(armed: u8) -> &'static str {
    match armed {
        AUDIT => "audit",
        CHECK => "check",
        WHOLE => "whole",
        _ => "1",
    }
}

// ---------------------------------------------------------------------------
// The line.

fn lines() {
    static BEGUN: std::sync::Once = std::sync::Once::new();
    BEGUN.call_once(|| {
        let _ = std::thread::Builder::new().name("victory-finals".into()).spawn(|| {
            let mut frame = crate::frame::current();
            loop {
                std::thread::sleep(EVERY);
                let now = crate::frame::current();
                line(now.saturating_sub(frame).max(1) as f64);
                frame = now;
            }
        });
    });
}

fn mb(bytes: f64) -> f64 {
    bytes / f64::from(1u32 << 20)
}

/// The line over `frames` frames.
fn line(frames: f64) {
    let c: [u64; N] = std::array::from_fn(|i| COUNTS[i].swap(0, Relaxed));
    let per = |i: usize| c[i] as f64 / frames;
    let mbs = |i: usize| mb(c[i] as f64) / frames;
    let (ranges, bytes) = with_book(Book::now);
    let (cpu_ranges, cpu_bytes) = CPU.read().unwrap_or_else(|e| e.into_inner()).as_ref().map_or((0, 0), Book::now);
    let held = with_held(|h| h.generations());
    // (Fills older than counted go.)
    {
        let since = crate::frame::current().saturating_sub(FILL_FRAMES);
        FILLED.lock().unwrap_or_else(|e| e.into_inner()).retain(|_, v| v.1 >= since);
    }
    let w = windows();
    let common = format!(
        "final now {ranges} ranges, {:.1} MB ({} placed since the start; window A {:#x}, B {:#x}, {:#x} bytes); placements {:.1} \
         ({:.1} chunks, {:.2} MB), releases {:.1}, map releases {:.1}, maps freed through the devices {:.1}, vertex fills {:.1}; \
         ended: by a placement over them {:.2} ({:.2} MB), by releases {:.1} ({:.2} MB), by writes of ours {:.2} ({:.3} MB), by \
         vertex fills {:.2}, by the runtime's table's notes of a change {:.2} ({:.3} MB); refreshes meeting final ranges {:.1}, \
         whole pages of final ranges met {:.2} MB in {:.1} runs, final ranges left to the old path (no whole page of their own \
         in the refresh) {:.1}, {:.2} MB",
        mb(bytes as f64),
        EVER_PLACED.load(Relaxed),
        w.cpu,
        w.gpu,
        w.size,
        per(C_PLACEMENTS),
        per(C_MADE),
        mbs(C_MADE_BYTES),
        per(C_RELEASES),
        per(C_MAP_RELEASES),
        per(C_FREE_MAPS),
        per(C_FILLS),
        per(E_REPLACED),
        mbs(E_REPLACED + 1),
        per(E_RELEASED),
        mbs(E_RELEASED + 1),
        per(E_OURS),
        mbs(E_OURS + 1),
        per(E_FILLED),
        per(E_SEEN),
        mbs(E_SEEN + 1),
        per(C_REFRESHES),
        mbs(C_MET_BYTES),
        per(C_RUNS),
        per(C_SMALL),
        mbs(C_SMALL_BYTES),
    );
    if armed() == AUDIT {
        let first: Vec<String> = FIRST_CHANGED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|&(a, n)| format!("{a:#x}+{n:#x}"))
            .collect();
        tracing::info!(
            "stream finals (VICTORY_STREAM_FINALS=audit), per frame: {common}; the old path took again inside final ranges it \
             held already {:.3} MB in {:.1} runs, those runs' time (asks and copies, what =1 saves) {:.3} ms; first takes {:.3} \
             MB; taken within {FILL_FRAMES} frames of a vertex fill {:.3} MB; the CPU's chunks (maps' virtual chunks): {cpu_ranges} \
             now, {:.1} MB ({:.2} MB placed), the old path took in them {:.3} MB; checks {:.1} ({:.2} MB read): same {:.1}, \
             changed {:.2} (final but changed, since the start {} ranges{}{}), over the budget {:.1}; summed at placements {:.2} \
             MB; copies' records of {held} generations",
            mbs(A_AGAIN_BYTES),
            per(A_AGAIN_PARTS),
            c[A_HELD_NS] as f64 / 1e6 / frames,
            mbs(A_FIRST_BYTES),
            mbs(A_FILLED_BYTES),
            mb(cpu_bytes as f64),
            mbs(C_CPU_MADE_BYTES),
            mbs(A_CPU_BYTES),
            per(C_CHECKS),
            mbs(C_CHECK_BYTES),
            per(C_SAME),
            per(C_CHANGED),
            EVER_CHANGED.load(Relaxed),
            if first.is_empty() { "" } else { ", first: " },
            first.join(", "),
            per(C_UNCHECKED),
            mbs(C_SUM_BYTES),
        );
    } else {
        tracing::info!(
            "stream finals (VICTORY_STREAM_FINALS={}), per frame: {common}; passed over (not asked, not copied) {:.3} MB in \
             {:.1} parts; left to the old path (a page not the runtime's table's, or bytes coming into it) {:.3} MB in \
             {:.1} parts; copied once {:.3} MB in {:.3} ms; copies' records of {held} generations; checked (=check) {:.1} \
             parts, {:.3} MB in {:.3} ms: differing and still final {:.2} ({:.3} MB; since the start {}), differing at first \
             only {:.2}; refreshes passed over whole (=whole) {:.1}, run whole by the old path {:.1}",
            mode_name(armed()),
            mbs(S_PASSED_BYTES),
            per(S_PASSED),
            mbs(S_NOT_TABLE_BYTES),
            per(S_NOT_TABLE),
            mbs(S_ONCE_BYTES),
            c[S_ONCE_NS] as f64 / 1e6 / frames,
            per(K_CHECKED),
            mbs(K_CHECKED_BYTES),
            c[K_NS] as f64 / 1e6 / frames,
            per(K_MISMATCH),
            mbs(K_MISMATCH_BYTES),
            EVER_MISMATCHED.load(Relaxed),
            per(K_RACED),
            per(W_PASSED),
            per(W_OLD),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn piece(start: usize, end: usize, generation: u64) -> Piece {
        Piece { start, end, generation, origin: start }
    }

    #[test]
    fn the_switch() {
        assert_eq!(parse_mode(None), Some(Mode::Off));
        assert_eq!(parse_mode(Some("0")), Some(Mode::Off));
        assert_eq!(parse_mode(Some(" audit ")), Some(Mode::Audit));
        assert_eq!(parse_mode(Some("1")), Some(Mode::Serve));
        assert_eq!(parse_mode(Some(" check")), Some(Mode::Check));
        assert_eq!(parse_mode(Some("whole")), Some(Mode::Whole));
        assert_eq!(parse_mode(Some("census")), None);
    }

    #[test]
    fn insert_and_lookup() {
        let mut book = Book::default();
        assert_eq!(book.make(piece(0x1000, 0x3000, 1)), Ended::default());
        assert_eq!(book.make(piece(0x5000, 0x6000, 2)), Ended::default());
        assert_eq!(book.now(), (2, 0x3000));
        assert_eq!(book.overlapping(0, 0x1000), vec![]);
        assert_eq!(book.overlapping(0x2fff, 0x5001), vec![piece(0x1000, 0x3000, 1), piece(0x5000, 0x6000, 2)]);
        assert_eq!(book.overlapping(0x3000, 0x5000), vec![]);
        assert_eq!(book.overlapping(0x5800, 0x5801), vec![piece(0x5000, 0x6000, 2)]);
        assert!(book.holds(&piece(0x1000, 0x3000, 1)));
        assert!(!book.holds(&piece(0x1000, 0x3000, 3)));
    }

    #[test]
    fn a_placement_over_final_ranges_ends_them_whole() {
        let mut book = Book::default();
        book.make(piece(0x1000, 0x3000, 1));
        book.make(piece(0x3000, 0x4000, 2));
        // The tiny slab hands part of both to another resource.
        let e = book.make(piece(0x2800, 0x3400, 3));
        assert_eq!(e.pieces, 2);
        assert_eq!(e.bytes, 0x3000);
        assert_eq!(e.gone, vec![1, 2]);
        assert_eq!(book.overlapping(0, usize::MAX), vec![piece(0x2800, 0x3400, 3)]);
        assert_eq!(book.now(), (1, 0xc00));
    }

    #[test]
    fn a_cut_keeps_what_lies_outside_with_its_generation() {
        let mut book = Book::default();
        book.make(piece(0x1000, 0x5000, 7));
        // A write of ours in the middle: two parts stay final.
        let e = book.cut(0x2000, 0x2100);
        assert_eq!((e.pieces, e.bytes), (1, 0x100));
        assert_eq!(e.gone, Vec::<u64>::new());
        assert_eq!(e.cut, vec![7]);
        assert_eq!(book.overlapping(0, usize::MAX), vec![piece(0x1000, 0x2000, 7), Piece { start: 0x2100, ..piece(0x1000, 0x5000, 7) }]);
        assert_eq!(book.now(), (2, 0x3f00));
        // The release of the rest: the generation is gone.
        let e = book.cut(0x1000, 0x5000);
        assert_eq!((e.pieces, e.bytes), (2, 0x3f00));
        assert_eq!(e.gone, vec![7]);
        assert!(e.cut.is_empty());
        assert_eq!(book.now(), (0, 0));
        // Nothing there: nothing ends.
        assert_eq!(book.cut(0x1000, 0x5000), Ended::default());
    }

    #[test]
    fn a_cut_at_the_ends_and_over_several() {
        let mut book = Book::default();
        book.make(piece(0x1000, 0x2000, 1));
        book.make(piece(0x2000, 0x3000, 2));
        book.make(piece(0x4000, 0x5000, 3));
        let e = book.cut(0x1800, 0x4800);
        assert_eq!((e.pieces, e.bytes), (3, 0x800 + 0x1000 + 0x800));
        assert_eq!(e.gone, vec![2]);
        assert_eq!(e.cut, vec![1, 3]);
        assert_eq!(book.overlapping(0, usize::MAX), vec![piece(0x1000, 0x1800, 1), Piece { start: 0x4800, ..piece(0x4000, 0x5000, 3) }]);
    }

    #[test]
    fn what_is_missing_of_parts() {
        let parts = [(0x10, 0x20), (0x30, 0x40)];
        assert_eq!(missing(&parts, 0x0, 0x50), vec![(0x0, 0x10), (0x20, 0x30), (0x40, 0x50)]);
        assert_eq!(missing(&parts, 0x12, 0x1f), vec![]);
        assert_eq!(missing(&parts, 0x18, 0x38), vec![(0x20, 0x30)]);
        assert_eq!(missing(&[], 0x5, 0x6), vec![(0x5, 0x6)]);
    }

    #[test]
    fn held_parts_merge_and_go_with_their_generation() {
        let mut held = Held::default();
        // Not born: nothing is held, nothing is noted.
        held.mark(9, 1, 0x0, 0x100);
        assert_eq!(held.missing(9, 1, 0x0, 0x100), vec![(0x0, 0x100)]);
        held.born(9);
        held.mark(9, 1, 0x200, 0x300);
        held.mark(9, 1, 0x0, 0x100);
        assert_eq!(held.missing(9, 1, 0x0, 0x300), vec![(0x100, 0x200)]);
        // Touching parts become one.
        held.mark(9, 1, 0x100, 0x200);
        assert_eq!(held.by[&9][&1], vec![(0x0, 0x300)]);
        assert_eq!(held.missing(9, 1, 0x0, 0x300), vec![]);
        // Another copy holds nothing of it.
        assert_eq!(held.missing(9, 2, 0x0, 0x300), vec![(0x0, 0x300)]);
        // A new generation over the same bytes: nothing held.
        held.born(10);
        assert_eq!(held.missing(10, 1, 0x0, 0x300), vec![(0x0, 0x300)]);
        held.forget(9);
        assert_eq!(held.missing(9, 1, 0x0, 0x300), vec![(0x0, 0x300)]);
        assert_eq!(held.generations(), 1);
    }

    #[test]
    fn a_refresh_is_cut_at_whole_pages_of_final_ranges() {
        assert_eq!(inward(0x18000, 0x34000, 0, 0x10_0000, PAGE, SMALL), Some((0x20000, 0x30000)));
        // The refresh's own edges stay where they are.
        assert_eq!(inward(0x8000, 0x38000, 0x8000, 0x38000, PAGE, SMALL), Some((0x8000, 0x38000)));
        assert_eq!(inward(0x41000, 0x4f000, 0, 0x10_0000, PAGE, SMALL), None);
        let met = [piece(0x18000, 0x30000, 1), piece(0x30000, 0x34000, 2), piece(0x40000, 0x48000, 3), piece(0x50000, 0x80000, 4)];
        let (plain, runs) = plan(&met, 0x10000, 0x70000, PAGE, SMALL);
        // The parts of pages at the ranges' ends, and the range with no whole
        // page, go to the old path with what touches them.
        assert_eq!(plain, vec![(0x10000, 0x20000), (0x30000, 0x50000)]);
        assert_eq!(
            runs,
            vec![
                Run { start: 0x20000, end: 0x30000, parts: vec![(met[0], 0x20000, 0x30000)] },
                Run { start: 0x50000, end: 0x70000, parts: vec![(met[3], 0x50000, 0x70000)] },
            ]
        );
        // Ranges that touch are one run, each part with its range.
        let met = [piece(0, 0x28000, 1), piece(0x28000, 0x50000, 2)];
        let (plain, runs) = plan(&met, 0x8000, 0x60000, PAGE, SMALL);
        assert_eq!(plain, vec![(0x50000, 0x60000)]);
        assert_eq!(runs, vec![Run { start: 0x8000, end: 0x50000, parts: vec![(met[0], 0x8000, 0x28000), (met[1], 0x28000, 0x50000)] }]);
        // Inside one range: nothing for the old path; under `small`, all of it.
        let whole = [piece(0, 0x10_0000, 1)];
        assert_eq!(plan(&whole, 0x2000, 0x3000, PAGE, SMALL), (vec![], vec![Run { start: 0x2000, end: 0x3000, parts: vec![(whole[0], 0x2000, 0x3000)] }]));
        assert_eq!(plan(&whole, 0x2000, 0x2800, PAGE, SMALL), (vec![(0x2000, 0x2800)], vec![]));
        // No range: all of it.
        assert_eq!(plan(&[], 5, 9, PAGE, SMALL), (vec![(5, 9)], vec![]));
    }

    #[test]
    fn a_part_split_by_marks() {
        assert_eq!(
            split(0, 100, &[(10, 20, IN_FILL), (90, 200, IN_CPU)]),
            vec![(0, 10, None), (10, 20, Some(IN_FILL)), (20, 90, None), (90, 100, Some(IN_CPU))]
        );
        assert_eq!(split(30, 40, &[(10, 20, IN_FILL)]), vec![(30, 40, None)]);
    }

    #[test]
    fn the_windows_move_window_a_only() {
        let w = Windows { cpu: 0x10_0000, size: 0x1_0000, gpu: 0x80_0000 };
        assert_eq!(w.bound(0x10_0000), 0x80_0000);
        assert_eq!(w.bound(0x10_ffff), 0x80_ffff);
        assert_eq!(w.bound(0x11_0000), 0x11_0000);
        assert_eq!(w.bound(0xf_ffff), 0xf_ffff);
        // Unknown windows: every address is itself.
        assert_eq!(Windows::default().bound(0x10_0000), 0x10_0000);
    }

    #[test]
    fn the_sums_blocks() {
        assert_eq!(blocks_of(0x10000, 0x10000 + 3 * BLOCK, 0x10000, 0x10001), 0..1);
        assert_eq!(blocks_of(0x10000, 0x10000 + 3 * BLOCK, 0x10000 + BLOCK - 1, 0x10000 + BLOCK + 1), 0..2);
        assert_eq!(blocks_of(0x10000, 0x10000 + 3 * BLOCK, 0, usize::MAX), 0..3);
        assert_eq!(blocks_of(0x10000, 0x20000, 0x30000, 0x40000), 0..0);
    }

    #[test]
    fn a_map_lists_its_virtual_chunks_then_its_physical_ones() {
        // Two virtual chunks, one physical: (source, destination, size) each.
        let mut map = [0u8; 16 + 24 * 3];
        map[0] = 2;
        map[1] = 1;
        for (i, (s, d, n)) in [(1u64, 2u64, 3u64), (4, 5, 6), (7, 0x1234_0000, 0x8000)].into_iter().enumerate() {
            let at = 16 + 24 * i;
            map[at..at + 8].copy_from_slice(&s.to_le_bytes());
            map[at + 8..at + 16].copy_from_slice(&d.to_le_bytes());
            map[at + 16..at + 24].copy_from_slice(&n.to_le_bytes());
        }
        // SAFETY: our own bytes, laid out as the title's map.
        assert_eq!(unsafe { chunks(map.as_ptr() as usize, true) }, vec![(0x1234_0000, 0x8000)]);
        // SAFETY: as above.
        assert_eq!(unsafe { chunks(map.as_ptr() as usize, false) }, vec![(2, 3), (5, 6)]);
    }

    #[test]
    fn the_tables_pages_as_runs() {
        assert_eq!(page_runs(&[]), vec![]);
        assert_eq!(page_runs(&[3]), vec![(3 * PAGE, PAGE)]);
        // Neighbours join; a gap begins a run.
        assert_eq!(page_runs(&[3, 4, 5, 9, 10]), vec![(3 * PAGE, 3 * PAGE), (9 * PAGE, 2 * PAGE)]);
    }

    #[test]
    fn a_tables_note_ends_what_is_final_in_its_pages_only() {
        // What `seen` does to the books: the whole pages noted go, the rest
        // of the range stays final with its generation.
        let mut book = Book::default();
        book.make(piece(0x10_0000, 0x10_0000 + 4 * PAGE, 7));
        let mut e = Ended::default();
        for (at, len) in page_runs(&[0x10_0000 / PAGE + 1]) {
            let cut = book.cut(at, at + len);
            e.pieces += cut.pieces;
            e.bytes += cut.bytes;
        }
        assert_eq!(e.bytes, PAGE as u64);
        let left = book.overlapping(0, usize::MAX);
        assert_eq!(left.len(), 2);
        assert!(left.iter().all(|p| p.generation == 7));
        assert_eq!((left[0].start, left[0].end), (0x10_0000, 0x10_0000 + PAGE));
        assert_eq!((left[1].start, left[1].end), (0x10_0000 + 2 * PAGE, 0x10_0000 + 4 * PAGE));
    }

    #[test]
    fn whole_passes_a_refresh_over_only_all_of_it() {
        let yes = vec![vec![true, true]];
        // All in held table runs, nothing outside: passed over.
        assert!(all_passable(&[], &yes, &yes));
        // An empty old-path part counts as nothing outside.
        assert!(all_passable(&[(5, 5)], &yes, &yes));
        // Bytes outside whole pages of final ranges: the old path, whole.
        assert!(!all_passable(&[(0, 4096)], &yes, &yes));
        // A part not held, or not the table's: the old path, whole.
        assert!(!all_passable(&[], &[vec![true, false]], &yes));
        assert!(!all_passable(&[], &yes, &[vec![false, true]]));
        // No run at all is never passed over.
        assert!(!all_passable(&[], &[], &[]));
    }

    #[test]
    fn the_checks_verdict() {
        // The same at first: nothing more asked.
        assert_eq!(verdict(true, true, false), Verdict::Same);
        assert_eq!(verdict(true, false, false), Verdict::Same);
        // Differing, ended meanwhile or the same after the wait: a change
        // noted once its bytes were there, not one missed.
        assert_eq!(verdict(false, false, false), Verdict::Raced);
        assert_eq!(verdict(false, true, true), Verdict::Raced);
        // Differing and still final: missed.
        assert_eq!(verdict(false, true, false), Verdict::Mismatch);
    }
}
