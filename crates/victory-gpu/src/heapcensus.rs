//! Where the bytes of our title memory copies come from (`VICTORY_HEAP_CENSUS=1`;
//! off by default, nothing counted and one load a copy without it).
//! `D:\victory-runs\research\jaxe-deep-fable-1206.md`, item 3D step 1
//! (package B, "heap census").
//!
//! The round 29 census (`VICTORY_CARD_CLASS=census`) found 27 MB a frame of
//! the title memory copies (refreshes, windows, the steps' copies, fills and
//! placed copies) in "no record": memory no buffer the title made covers.
//! The question here: is that the title's write-combined heap (memtype 2,
//! 2,199 MB on a Series X, the one `XMemVirtualAlloc` call with kind
//! 0x20003000, flags 0x283 and protection 0x2404, `victory_hle`'s `xmem`), or
//! the graphics heap's regions the title keeps by its globals (frame heaps 0
//! to 5, the graphics pool, the transient pool: the regions a heap feed
//! would carry), or elsewhere?
//!
//! Counted at the same places as `crate::cardclass`'s "title memory copies"
//! (`crate::shadow` `update`, `crate::host` `run_deferred`), with the same
//! bytes, so the two lines add up alike. Each copy's bytes are shared out by
//! length over the parts of its range: in the heap or not, and of each part
//! the bytes in a buffer's record (`crate::cardclass`, which keeps records
//! only when `VICTORY_CARD_CLASS` is set: without it every byte is "no
//! record", and the line says so). The no-record bytes are shared out again
//! over the title's regions, and kept by owner: the window or buffer copy
//! refreshed (its start and length), or for the steps' copies the MiB of
//! title memory they read.
//!
//! The regions are read from the title's globals (offsets from larp/jaxe's
//! table for this build, `crates/jaxe-game/src/hooks.rs`, `FrameHeapGlobals`
//! and `TransientPages`) once a line, through the kernel (a read that fails
//! says so, it does not fault), and only where the title's code at two of
//! that table's entries has the bytes the table names.
//!
//! The line, every 5 s (`victory_gpu::heapcensus`): "heap census
//! (VICTORY_HEAP_CENSUS) ...".

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, RwLock};

/// Whether the census is asked for, read once.
#[inline]
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on("VICTORY_HEAP_CENSUS");
        if on {
            tracing::info!(
                "heap census (VICTORY_HEAP_CENSUS=1): the title memory copies are counted by where they read, in the title's \
                 write-combined heap or not, with a buffer's record or not (records need VICTORY_CARD_CLASS=census), and by the \
                 title's heap regions; a line every 5 s"
            );
        }
        on
    })
}

// The title's write-combined heap.

/// Its reservation, zeros until the title makes it.
static WC_HEAP: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];

/// The title reserved its write-combined heap at `[at, at + len)`
/// (`victory_hle`'s `XMemVirtualAlloc`, the call with kind 0x20003000, flags
/// 0x283 and protection 0x2404). Only the first is kept.
pub fn title_memory_wc_heap(at: usize, len: usize) {
    if at == 0 || len == 0 {
        return;
    }
    if WC_HEAP[0].compare_exchange(0, at, Relaxed, Relaxed).is_ok() {
        WC_HEAP[1].store(at + len, Relaxed);
        if on() || crate::wccensus::on() {
            tracing::info!("heap census: the title's write-combined heap is {at:#x}+{len:#x} ({} MB)", len >> 20);
        }
    } else {
        tracing::info!("heap census: another reservation like the write-combined heap's, {at:#x}+{len:#x}, not counted as it");
    }
}

/// The write-combined heap's reservation (start, end), once it is made.
pub(crate) fn wc_heap() -> Option<(usize, usize)> {
    let at = WC_HEAP[0].load(Relaxed);
    (at != 0).then(|| (at, WC_HEAP[1].load(Relaxed)))
}

// The title's image, and whether its code is the build the offsets are of.

static TITLE_BASE: AtomicUsize = AtomicUsize::new(0);

/// The title's main image is mapped at `base`.
pub(crate) fn title_image(base: usize) {
    TITLE_BASE.store(base, Relaxed);
}

/// The title's image base, once known.
pub(crate) fn title_base() -> Option<usize> {
    let base = TITLE_BASE.load(Relaxed);
    (base != 0).then_some(base)
}

/// `n` (at most 8) bytes at `address` of our own process, if they can be
/// read: through the kernel, which fails where there is nothing to read.
pub(crate) fn peek(address: usize, n: usize) -> Option<u64> {
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    if n > 8 || address == 0 {
        return None;
    }
    let mut value = [0u8; 8];
    // SAFETY: the kernel copies at most eight bytes into `value`, and fails
    // where there is nothing to read.
    let ok = unsafe { ReadProcessMemory(GetCurrentProcess(), address as *const _, value.as_mut_ptr().cast(), n, std::ptr::null_mut()) };
    (ok != 0).then(|| u64::from_le_bytes(value))
}

/// Whether the title's bytes at `offset` are `bytes`.
fn code_is(base: usize, offset: usize, bytes: &[u8]) -> bool {
    bytes.chunks(8).enumerate().all(|(i, chunk)| {
        let mut want = [0u8; 8];
        want[..chunk.len()].copy_from_slice(chunk);
        peek(base + offset + i * 8, chunk.len()) == Some(u64::from_le_bytes(want))
    })
}

/// Whether the title's code is the build the offsets here are of: the
/// first bytes of `frameheap_flip` (+0x26784B0, `movzx eax, byte [rip+..]`)
/// and of `xmem_extheap_alloc_vfn` (+0x221A620), as larp/jaxe's table names
/// them. Asked once.
pub(crate) fn build_known() -> bool {
    static KNOWN: OnceLock<bool> = OnceLock::new();
    let Some(base) = title_base() else {
        return false;
    };
    *KNOWN.get_or_init(|| {
        code_is(base, 0x267_84b0, &[0x0f, 0xb6, 0x05, 0x4d, 0x5e, 0x13, 0x05])
            && code_is(base, 0x221_a620, &[0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x28])
    })
}

// The title's heap regions, from its globals.

/// The regions' names; the last is "none of them".
const REGION_NAMES: [&str; REGIONS] = [
    "frame heap 0",
    "frame heap 1",
    "frame heap 2",
    "frame heap 3",
    "frame heap 4",
    "frame heap 5",
    "graphics pool",
    "transient pool",
    "elsewhere",
];
const REGIONS: usize = 9;
const ELSEWHERE: usize = REGIONS - 1;

/// The globals (image offsets): per frame heap three buffers of eight bytes
/// 0x18 apart, its size and its count of buffers (u32 each); the graphics
/// pool's address and size (u64); the transient pool's address and size
/// (u64).
const FRAME_HEAP_BUFFERS: usize = 0x77a_e1d0;
const FRAME_HEAP_STRIDE: usize = 0x18;
const FRAME_HEAP_SLOTS: usize = 3;
const FRAME_HEAP_SIZES: usize = 0x77a_e260;
const FRAME_HEAP_COUNTS: usize = 0x77a_e280;
const GPUPOOL: usize = 0x77a_e390;
const GPUPOOL_SIZE: usize = 0x77a_e398;
const TRANSIENT: usize = 0x75d_f1b8;
const TRANSIENT_SIZE: usize = 0x75d_f1d0;

/// The regions now: (start, end, which); [`read_regions`] fills them.
static REGION_LIST: RwLock<Vec<(usize, usize, u8)>> = RwLock::new(Vec::new());

/// A region as the globals give it, if it looks like one: an address below
/// 1 TiB (the title's), a size above 0 and below 4 GiB.
fn region(at: u64, len: u64) -> Option<(usize, usize)> {
    (at != 0 && at < 1 << 40 && len > 0 && len < 1 << 32).then(|| (at as usize, (at + len) as usize))
}

/// Reads the regions from the title's globals; `Err` says why there are none.
fn read_regions() -> Result<Vec<(usize, usize, u8)>, &'static str> {
    let Some(base) = title_base() else {
        return Err("the title's image is not known");
    };
    if !build_known() {
        return Err("the title's code is not the build the offsets are of");
    }
    let g = |offset: usize, n: usize| peek(base + offset, n);
    let mut out = Vec::new();
    for heap in 0..6 {
        let (Some(size), Some(count)) = (g(FRAME_HEAP_SIZES + heap * 4, 4), g(FRAME_HEAP_COUNTS + heap * 4, 4)) else {
            continue;
        };
        for slot in 0..(count as usize).min(FRAME_HEAP_SLOTS) {
            if let Some((a, b)) = g(FRAME_HEAP_BUFFERS + heap * FRAME_HEAP_STRIDE + slot * 8, 8).and_then(|at| region(at, size)) {
                out.push((a, b, heap as u8));
            }
        }
    }
    if let Some((a, b)) = g(GPUPOOL, 8).zip(g(GPUPOOL_SIZE, 8)).and_then(|(at, n)| region(at, n)) {
        out.push((a, b, 6));
    }
    if let Some((a, b)) = g(TRANSIENT, 8).zip(g(TRANSIENT_SIZE, 8)).and_then(|(at, n)| region(at, n)) {
        out.push((a, b, 7));
    }
    if out.is_empty() {
        return Err("the globals hold no region yet");
    }
    Ok(out)
}

// The counting.

/// What a copy is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    /// A refresh of a buffer's copy.
    Buffer = 0,
    /// A refresh of a window of memory outside buffers.
    Window = 1,
    /// A step's copy of title memory into title memory.
    Copy = 2,
    /// A step's fill.
    Fill = 3,
    /// A step's copy at its place.
    Placed = 4,
}
const SOURCES: usize = 5;
const SOURCE_NAMES: [&str; SOURCES] = ["refreshes of buffers", "refreshes of windows", "copies", "fills", "placed copies"];

/// In the heap, outside it.
const IN: usize = 0;
const OUT: usize = 1;
/// With a record, with none.
const RECORD: usize = 0;
const NONE: usize = 1;

/// Since the last line: bytes by heap and record; no-record bytes by
/// source and heap; no-record bytes by region and heap; calls counted and
/// nanoseconds in them.
static BYTES: [[AtomicU64; 2]; 2] = [const { [const { AtomicU64::new(0) }; 2] }; 2];
static BY_SOURCE: [[AtomicU64; 2]; SOURCES] = [const { [const { AtomicU64::new(0) }; 2] }; SOURCES];
static BY_REGION: [[AtomicU64; 2]; REGIONS] = [const { [const { AtomicU64::new(0) }; 2] }; REGIONS];
static CALLS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// No-record bytes by owner since the last line: (source, owner start,
/// owner length) to bytes in the heap and outside it.
type Owners = HashMap<(u8, u64, u64), [u64; 2]>;
static OWNERS: Mutex<Option<Owners>> = Mutex::new(None);
/// Owners kept at most (more are added to the counts above only).
const OWNERS_MOST: usize = 8192;

/// `bytes` of `whole` in a part of `part` bytes, by length.
fn scale(bytes: u64, part: usize, whole: usize) -> u64 {
    if whole == 0 {
        return 0;
    }
    (u128::from(bytes) * part.min(whole) as u128 / whole as u128) as u64
}

/// The parts of `[from, to)` by the heap `[a, b)`: (start, end, in the heap),
/// the empty ones left out, in order.
fn parts(from: usize, to: usize, heap: Option<(usize, usize)>) -> Vec<(usize, usize, bool)> {
    let mut out = Vec::with_capacity(3);
    match heap {
        Some((a, b)) if a < to && from < b => {
            if from < a {
                out.push((from, a, false));
            }
            out.push((from.max(a), to.min(b), true));
            if b < to {
                out.push((b, to, false));
            }
        }
        _ if from < to => out.push((from, to, false)),
        _ => {}
    }
    out
}

/// What [`classify`] makes of a copy: bytes by heap and record, and per
/// part of no-record bytes (start, end, in the heap, its bytes).
#[derive(Debug, Default, PartialEq, Eq)]
struct Classed {
    bytes: [[u64; 2]; 2],
    unrecorded: Vec<(usize, usize, bool, u64)>,
}

/// `bytes` copied of `[from, to)`, shared out by length over its parts in
/// the heap and outside, and of each part over the bytes `recorded(start,
/// end)` says lie in a buffer's record. The last part takes what rounding
/// left over, so the four counts add up to `bytes`.
fn classify(from: usize, to: usize, bytes: u64, heap: Option<(usize, usize)>, recorded: impl Fn(usize, usize) -> u64) -> Classed {
    let mut out = Classed::default();
    let all = parts(from, to, heap);
    let whole = to.saturating_sub(from);
    let mut left = bytes;
    for (i, &(a, b, inside)) in all.iter().enumerate() {
        let n = if i + 1 == all.len() { left } else { scale(bytes, b - a, whole).min(left) };
        left -= n;
        let rec = scale(n, (recorded(a, b) as usize).min(b - a), b - a);
        let side = if inside { IN } else { OUT };
        out.bytes[side][RECORD] += rec;
        out.bytes[side][NONE] += n - rec;
        if n > rec {
            out.unrecorded.push((a, b, inside, n - rec));
        }
    }
    out
}

/// Of `bytes` in `[from, to)`, the share in each region of `regions`
/// (start, end, which), by length; what none holds is [`ELSEWHERE`]'s.
fn by_region(from: usize, to: usize, bytes: u64, regions: &[(usize, usize, u8)]) -> [u64; REGIONS] {
    let mut out = [0u64; REGIONS];
    let whole = to.saturating_sub(from);
    let mut left = bytes;
    for &(a, b, which) in regions {
        let over = b.min(to).saturating_sub(a.max(from));
        if over == 0 {
            continue;
        }
        let n = scale(bytes, over, whole).min(left);
        out[usize::from(which).min(ELSEWHERE)] += n;
        left -= n;
    }
    out[ELSEWHERE] += left;
    out
}

/// A refresh copied `copied` bytes of `[from, to)` into the copy of the
/// title buffer or window `owner` (start, length).
#[inline]
pub(crate) fn refreshed(window: bool, from: usize, to: usize, copied: usize, owner: (u64, u64)) {
    if on() && copied > 0 && from < to {
        count(if window { Source::Window } else { Source::Buffer }, from, to, copied as u64, owner);
    }
}

/// A step read `len` bytes of title memory at `src`.
#[inline]
pub(crate) fn step(source: Source, src: usize, len: usize) {
    if on() && len > 0 {
        count(source, src, src + len, len as u64, ((src as u64) & !0xf_ffff, 0));
    }
}

fn count(source: Source, from: usize, to: usize, bytes: u64, owner: (u64, u64)) {
    let began = std::time::Instant::now();
    let records = crate::cardclass::counting();
    let c = classify(from, to, bytes, wc_heap(), |a, b| {
        if records {
            let s = crate::cardclass::split(a as u64, (b - a) as u64);
            ((b - a) as u64).saturating_sub(s[crate::cardclass::NONE])
        } else {
            0
        }
    });
    for side in [IN, OUT] {
        for rec in [RECORD, NONE] {
            if c.bytes[side][rec] > 0 {
                BYTES[side][rec].fetch_add(c.bytes[side][rec], Relaxed);
            }
        }
    }
    if !c.unrecorded.is_empty() {
        let regions = REGION_LIST.read().unwrap_or_else(|e| e.into_inner());
        let mut per_side = [0u64; 2];
        for &(a, b, inside, n) in &c.unrecorded {
            let side = if inside { IN } else { OUT };
            per_side[side] += n;
            for (r, &v) in by_region(a, b, n, &regions).iter().enumerate() {
                if v > 0 {
                    BY_REGION[r][side].fetch_add(v, Relaxed);
                }
            }
        }
        drop(regions);
        for side in [IN, OUT] {
            if per_side[side] > 0 {
                BY_SOURCE[source as usize][side].fetch_add(per_side[side], Relaxed);
            }
        }
        let mut owners = OWNERS.lock().unwrap_or_else(|e| e.into_inner());
        let owners = owners.get_or_insert_with(HashMap::new);
        let key = (source as u8, owner.0, owner.1);
        if owners.len() < OWNERS_MOST || owners.contains_key(&key) {
            let e = owners.entry(key).or_default();
            e[IN] += per_side[IN];
            e[OUT] += per_side[OUT];
        }
    }
    CALLS[0].fetch_add(1, Relaxed);
    CALLS[1].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
}

// The line.

fn mb(v: f64) -> String {
    format!("{:.2}", v / (1u64 << 20) as f64)
}

/// The share `part` is of `whole`, in percent (0 with no whole).
fn percent(part: u64, whole: u64) -> f64 {
    if whole == 0 { 0.0 } else { part as f64 * 100.0 / whole as f64 }
}

/// The line, once in about 5 s (`frames`: the frame-rate line's, each
/// second).
pub(crate) fn log(frames: f64) {
    if !on() {
        return;
    }
    static SUM: Mutex<(f64, Option<std::time::Instant>)> = Mutex::new((0.0, None));
    let frames = {
        let mut sum = SUM.lock().unwrap_or_else(|e| e.into_inner());
        sum.0 += frames;
        let began = *sum.1.get_or_insert_with(std::time::Instant::now);
        if began.elapsed() < std::time::Duration::from_secs(5) {
            return;
        }
        let frames = sum.0.max(1.0);
        *sum = (0.0, Some(std::time::Instant::now()));
        frames
    };
    // The regions for the next lines (the globals may be set late).
    let regions = match read_regions() {
        Ok(list) => {
            let n = list.len();
            *REGION_LIST.write().unwrap_or_else(|e| e.into_inner()) = list;
            format!("{n} read from the title's globals")
        }
        Err(why) => format!("NOT read ({why})"),
    };
    let b: [[u64; 2]; 2] = std::array::from_fn(|s| std::array::from_fn(|r| BYTES[s][r].swap(0, Relaxed)));
    let sources: [[u64; 2]; SOURCES] = std::array::from_fn(|s| std::array::from_fn(|i| BY_SOURCE[s][i].swap(0, Relaxed)));
    let by_regions: [[u64; 2]; REGIONS] = std::array::from_fn(|r| std::array::from_fn(|i| BY_REGION[r][i].swap(0, Relaxed)));
    let calls = [CALLS[0].swap(0, Relaxed), CALLS[1].swap(0, Relaxed)];
    let owners = OWNERS.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
    let per = |v: u64| mb(v as f64 / frames);
    let all: u64 = b.iter().flatten().sum();
    let none = b[IN][NONE] + b[OUT][NONE];
    let heap = match wc_heap() {
        Some((a, e)) => format!("{a:#x}+{} MB", (e - a) >> 20),
        None => "NOT SEEN (no call of XMemVirtualAlloc with its arguments)".to_string(),
    };
    let records = if crate::cardclass::counting() {
        "kept (VICTORY_CARD_CLASS is set)"
    } else {
        "NOT KEPT: set VICTORY_CARD_CLASS=census, without it every byte counts as no record"
    };
    let source_text: Vec<String> =
        (0..SOURCES).map(|s| format!("{} {} / {}", SOURCE_NAMES[s], per(sources[s][IN]), per(sources[s][OUT]))).collect();
    let region_text: Vec<String> = (0..REGIONS)
        .filter(|&r| by_regions[r][IN] + by_regions[r][OUT] > 0 || r == ELSEWHERE)
        .map(|r| format!("{} {} / {}", REGION_NAMES[r], per(by_regions[r][IN]), per(by_regions[r][OUT])))
        .collect();
    let in_regions: u64 = by_regions[..ELSEWHERE].iter().flatten().sum();
    let mut top: Vec<(&(u8, u64, u64), &[u64; 2])> = owners.iter().collect();
    top.sort_unstable_by_key(|(_, v)| std::cmp::Reverse(v[IN] + v[OUT]));
    let top_text: Vec<String> = top
        .iter()
        .take(8)
        .map(|&(&(source, start, len), v)| {
            let what = SOURCE_NAMES.get(usize::from(source)).copied().unwrap_or("?");
            let owner = if len == 0 {
                format!("the MiB at {start:#x}")
            } else {
                format!("{start:#x}+{len:#x} ({} KiB)", len >> 10)
            };
            format!("{what} of {owner}: {} in the heap, {} outside", per(v[IN]), per(v[OUT]))
        })
        .collect();
    tracing::info!(
        target: "victory_gpu::heapcensus",
        "heap census (VICTORY_HEAP_CENSUS), title memory copies per frame in MB ({frames:.0} frames): all {}; IN THE WRITE-COMBINED \
         HEAP ({heap}): with a record {}, NO RECORD {}; outside it: with a record {}, no record {}; of the no-record bytes {:.1}% \
         lie in the write-combined heap and {:.1}% in the title's heap regions below. Records: {records}. No record by source, in \
         the heap / outside: {}. No record by the title's heap regions ({regions}), in the write-combined heap / outside: {}. The \
         owners with the most no-record bytes ({} owners): {}. The census: {:.0} copies a frame counted, {:.3} ms a frame",
        per(all),
        per(b[IN][RECORD]),
        per(b[IN][NONE]),
        per(b[OUT][RECORD]),
        per(b[OUT][NONE]),
        percent(b[IN][NONE], none),
        percent(in_regions, none),
        source_text.join(", "),
        region_text.join(", "),
        owners.len(),
        if top_text.is_empty() { "none".to_string() } else { top_text.join("; ") },
        calls[0] as f64 / frames,
        calls[1] as f64 / 1e6 / frames,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAP: Option<(usize, usize)> = Some((0x1000_0000, 0x2000_0000));

    /// A range is cut where the heap begins and ends.
    #[test]
    fn a_range_is_cut_at_the_heap_s_ends() {
        assert_eq!(parts(0x100, 0x200, None), vec![(0x100, 0x200, false)]);
        assert!(parts(0x100, 0x100, HEAP).is_empty());
        assert_eq!(parts(0x1000_1000, 0x1000_2000, HEAP), vec![(0x1000_1000, 0x1000_2000, true)]);
        assert_eq!(parts(0x100, 0x200, HEAP), vec![(0x100, 0x200, false)]);
        assert_eq!(
            parts(0x0fff_f000, 0x2000_1000, HEAP),
            vec![(0x0fff_f000, 0x1000_0000, false), (0x1000_0000, 0x2000_0000, true), (0x2000_0000, 0x2000_1000, false)]
        );
        assert_eq!(parts(0x1fff_f000, 0x2000_1000, HEAP), vec![(0x1fff_f000, 0x2000_0000, true), (0x2000_0000, 0x2000_1000, false)]);
    }

    /// Bytes inside the heap with no record count as such; outside, by the
    /// records' share; the four counts add up to the bytes copied.
    #[test]
    fn copies_are_classed_by_heap_and_record() {
        // All in the heap, no record.
        let c = classify(0x1000_0000, 0x1000_4000, 0x4000, HEAP, |_, _| 0);
        assert_eq!(c.bytes, [[0, 0x4000], [0, 0]]);
        assert_eq!(c.unrecorded, vec![(0x1000_0000, 0x1000_4000, true, 0x4000)]);
        // Outside the heap, half recorded; only a quarter of the range copied.
        let c = classify(0x100_0000, 0x100_4000, 0x1000, HEAP, |a, b| ((b - a) / 2) as u64);
        assert_eq!(c.bytes, [[0, 0], [0x800, 0x800]]);
        // Across the heap's start: half outside (recorded), half inside (not).
        let c = classify(0x0fff_e000, 0x1000_2000, 0x4000, HEAP, |a, _| if a < 0x1000_0000 { 0x2000 } else { 0 });
        assert_eq!(c.bytes, [[0, 0x2000], [0x2000, 0]]);
        assert_eq!(c.unrecorded, vec![(0x1000_0000, 0x1000_2000, true, 0x2000)]);
        // No heap known: all outside.
        let c = classify(0x1000_0000, 0x1000_4000, 0x4000, None, |_, _| 0);
        assert_eq!(c.bytes, [[0, 0], [0, 0x4000]]);
        // Rounding: three parts, odd bytes; the sum is kept.
        let c = classify(0x0fff_ffff, 0x2000_0002, 7, HEAP, |_, _| 0);
        assert_eq!(c.bytes.iter().flatten().sum::<u64>(), 7);
    }

    /// No-record bytes go to the regions they lie in, by length; the rest is
    /// "elsewhere".
    #[test]
    fn no_record_bytes_are_shared_over_the_regions() {
        let regions = [(0x1000, 0x2000, 1u8), (0x3000, 0x4000, 7u8)];
        let r = by_region(0x1800, 0x3800, 0x2000, &regions);
        assert_eq!(r[1], 0x800);
        assert_eq!(r[7], 0x800);
        assert_eq!(r[ELSEWHERE], 0x1000);
        assert_eq!(r.iter().sum::<u64>(), 0x2000);
        let r = by_region(0x5000, 0x6000, 10, &regions);
        assert_eq!(r[ELSEWHERE], 10);
    }

    /// A region from the globals must look like one.
    #[test]
    fn regions_must_look_like_ones() {
        assert_eq!(region(0x1_0000, 0x1000), Some((0x1_0000, 0x1_1000)));
        assert_eq!(region(0, 0x1000), None);
        assert_eq!(region(0x1_0000, 0), None);
        assert_eq!(region(1 << 41, 0x1000), None);
        assert_eq!(region(0x1_0000, 1 << 33), None);
    }

    #[test]
    fn shares_are_by_length() {
        assert_eq!(scale(100, 1, 4), 25);
        assert_eq!(scale(100, 8, 4), 100);
        assert_eq!(scale(100, 1, 0), 0);
        assert_eq!(percent(1, 4), 25.0);
        assert_eq!(percent(1, 0), 0.0);
    }
}
