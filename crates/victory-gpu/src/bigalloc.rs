//! Big blocks of the process's allocator straight from the system's virtual
//! memory, outside the process heap's lock (`VICTORY_BIG_DIRECT`, on; `0`: all
//! through the heap, as before).
//!
//! The heap makes a block of a megabyte or more with a call for virtual
//! memory of its own, and makes it under its one lock: every other
//! allocation of every thread waits meanwhile. While an area streams in the
//! DirectStorage workers' buffers and the translating threads' maps of a
//! list's table entries grow by such blocks, and the translating threads
//! waited for the heap's lock 4-5 % of their wall time, 11 % of the time they
//! held a list (profile of play-20261127-160853, 22:10:16-21: RtlAllocateHeap
//! and RtlFreeHeap in RtlEnterCriticalSection, NtAllocateVirtualMemory under
//! it). A block of [`BIG`] bytes or more is now asked of the system by the
//! thread itself, without that lock; the system gives it zeroed.
//!
//! Whether a block is one of these follows from its layout alone (size and
//! alignment), which its release and its reallocation are given again; the
//! switch is read once, at the first allocation, without allocating.

use std::alloc::{GlobalAlloc, Layout, System};

/// Blocks of this many bytes and more are asked of the system directly
/// (unless `VICTORY_BIG_KB` says less, [`Decision`]).
pub(crate) const BIG: usize = 1 << 20;
/// The system's granularity: alignments up to it are met. Also the least
/// threshold `VICTORY_BIG_KB` sets.
const GRANULE: usize = 64 << 10;

/// What the allocator does, decided once ([`decision`]) and never changed
/// after: whether blocks are asked directly (`VICTORY_BIG_DIRECT`, on) and
/// kept for reuse (`VICTORY_BIG_KEEP`, on), the size from which they are
/// asked directly (`threshold`: `VICTORY_BIG_KB=<n>`, n KiB from 64 to 1024;
/// [`BIG`] unless set) and the most bytes kept in each of the two groups
/// (`kept_most`: `VICTORY_BIGALLOC_KEEP_MB`, [`KEPT_BYTES`] unless set).
///
/// A block's release is told whether it is a direct one by its size alone,
/// so the threshold must be the same for its making and its release: all of
/// it is published as one value by the first thread to decide, and every
/// thread routes by that value only, also one that decided otherwise
/// meanwhile (a variable changed while two threads read it).
///
/// Blocks of 64 KiB to 1 MiB come from the process heap otherwise, and they
/// are the heap's churn: 3,840 alive (781 MB) and some 355,000 made in 420 s
/// of the downtown flight, most by the lists' table maps, window refreshes
/// and the heap pass (`flight-memory-fable-1206.md`, A3). Asked directly
/// they leave the heap, and those let go are kept by size class
/// ([`keep`]) so that the next of their class costs no call of the system.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Decision {
    direct: bool,
    keep: bool,
    threshold: usize,
    kept_most: usize,
}

impl Decision {
    /// One word: bit 0 decided, bit 1 direct, bit 2 kept; bits 8 to 23 the
    /// threshold in KiB; bits 32 to 63 the most kept in MiB.
    fn pack(self) -> u64 {
        1 | u64::from(self.direct) << 1
            | u64::from(self.keep) << 2
            | ((self.threshold >> 10) as u64 & 0xffff) << 8
            | ((self.kept_most >> 20).min(u32::MAX as usize) as u64) << 32
    }

    fn unpack(word: u64) -> Decision {
        Decision {
            direct: word & 2 != 0,
            keep: word & 4 != 0,
            threshold: (((word >> 8) & 0xffff) as usize) << 10,
            kept_most: ((word >> 32) as usize) << 20,
        }
    }

    /// Whether a block of `layout` is asked of the system directly by this
    /// decision: of the threshold or more, aligned to at most 64 KiB.
    fn routes(self, layout: &Layout) -> bool {
        self.direct && layout.size() >= self.threshold && layout.align() <= GRANULE
    }
}

/// The decision from the switches' values: `VICTORY_BIG_DIRECT=0`,
/// `VICTORY_BIG_KEEP=0`, `VICTORY_BIG_KB`, `VICTORY_BIGALLOC_KEEP_MB`.
fn decide(direct_off: bool, keep_off: bool, big_kb: Option<usize>, keep_mb: Option<usize>) -> Decision {
    Decision {
        direct: !direct_off,
        keep: !direct_off && !keep_off,
        threshold: threshold_for(big_kb),
        kept_most: keep_mb.map_or(KEPT_BYTES, |mb| mb.min(u32::MAX as usize) << 20),
    }
}

/// The published decision ([`Decision::pack`]; 0 until decided).
static DECISION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Publishes `mine` in `cell` unless a decision is there already; the one
/// that holds, either way.
fn publish(cell: &std::sync::atomic::AtomicU64, mine: u64) -> u64 {
    use std::sync::atomic::Ordering::{AcqRel, Acquire};
    match cell.compare_exchange(0, mine, AcqRel, Acquire) {
        Ok(_) => mine,
        Err(won) => won,
    }
}

/// The decision, made at the first allocation that asks, without
/// allocating.
fn decision() -> Decision {
    let word = DECISION.load(std::sync::atomic::Ordering::Acquire);
    if word & 1 != 0 {
        return Decision::unpack(word);
    }
    let mine = decide(
        switched_off("VICTORY_BIG_DIRECT"),
        switched_off("VICTORY_BIG_KEEP"),
        env_number("VICTORY_BIG_KB"),
        env_number("VICTORY_BIGALLOC_KEEP_MB"),
    );
    Decision::unpack(publish(&DECISION, mine.pack()))
}

/// The threshold for `VICTORY_BIG_KB`: 64 to 1024 KiB, [`BIG`] for anything
/// else.
fn threshold_for(kb: Option<usize>) -> usize {
    match kb {
        Some(kb @ 64..=1024) => kb << 10,
        _ => BIG,
    }
}

/// The size from which blocks are asked of the system directly.
pub(crate) fn threshold() -> usize {
    decision().threshold
}

/// Whether big blocks let go are kept for the next of their size class
/// (`VICTORY_BIG_KEEP`, on; `0`: given back at once).
///
/// Asked and given back each time, they were calls for virtual memory, each
/// waiting for the process's address-space lock, which the page copier's
/// mappings and unmappings wait for too: 8.7 s of `VirtualAlloc` and
/// `VirtualFree` over 60 s of the threads' time in the freezes of
/// play-20261127-184149 (lists' maps of table entries made and let go with
/// their lists, DirectStorage's destination buffers, the sweep's lists),
/// while the copier went at 0.3-0.7 ms a page. Blocks are made at the size
/// of their class (four classes for each power of two: at most a quarter
/// more), and up to [`KEPT_BYTES`] of them kept, none over [`KEPT_LARGEST`].
fn keeping() -> bool {
    decision().keep
}

/// `name=0` in the environment, read without allocating.
#[cfg(windows)]
fn switched_off(name: &str) -> bool {
    use windows_sys::Win32::System::Environment::GetEnvironmentVariableW;
    // (Terminated: one zero more than the name's units.)
    let mut wide = [0u16; 64];
    for (to, from) in wide.iter_mut().take(63).zip(name.encode_utf16()) {
        *to = from;
    }
    let mut value = [0u16; 8];
    // SAFETY: a terminated name and a buffer of the size given.
    let n = unsafe { GetEnvironmentVariableW(wide.as_ptr(), value.as_mut_ptr(), value.len() as u32) };
    n == 1 && value[0] == u16::from(b'0')
}

#[cfg(not(windows))]
fn switched_off(_: &str) -> bool {
    true
}

/// `name=N` in the environment, a decimal number, read without allocating.
#[cfg(windows)]
pub(crate) fn env_number(name: &str) -> Option<usize> {
    use windows_sys::Win32::System::Environment::GetEnvironmentVariableW;
    let mut wide = [0u16; 64];
    for (to, from) in wide.iter_mut().take(63).zip(name.encode_utf16()) {
        *to = from;
    }
    let mut value = [0u16; 16];
    // SAFETY: a terminated name and a buffer of the size given.
    let n = unsafe { GetEnvironmentVariableW(wide.as_ptr(), value.as_mut_ptr(), value.len() as u32) } as usize;
    if n == 0 || n >= value.len() {
        return None;
    }
    let mut number = 0usize;
    let mut digits = 0;
    for &unit in &value[..n] {
        match unit {
            0x30..=0x39 => {
                number = number.checked_mul(10)?.checked_add(usize::from(unit - 0x30))?;
                digits += 1;
            }
            0x20 => {}
            _ => return None,
        }
    }
    (digits > 0).then_some(number)
}

#[cfg(not(windows))]
pub(crate) fn env_number(_: &str) -> Option<usize> {
    None
}

/// The size a block of `size` bytes (at least 64 KiB, the threshold) is
/// made at: rounded up to a quarter of its power of two.
fn class(size: usize) -> usize {
    let top = usize::BITS - 1 - size.leading_zeros();
    let step = (1usize << top) / 4;
    size.div_ceil(step) * step
}

/// Bytes of kept blocks at most in each group (`VICTORY_BIGALLOC_KEEP_MB`,
/// 256 unless set; decided with the other switches, [`Decision`]), and the
/// largest block kept.
const KEPT_BYTES: usize = 256 << 20;
const KEPT_LARGEST: usize = 64 << 20;
/// Places for kept blocks of [`BIG`] bytes and more, all classes together
/// (as before the kept lists by class).
const KEPT_PLACES: usize = 128;
/// Places for kept blocks of one class.
const CLASS_PLACES: usize = 128;
/// Classes kept: four for each power of two from 64 KiB to 32 MiB, and 64
/// MiB ([`KEPT_LARGEST`]).
const KEPT_CLASSES: usize = 41;

/// The kept list of a class size (made by [`class`]) from 64 KiB to
/// [`KEPT_LARGEST`]; `None` for any other size.
fn kept_class(size: usize) -> Option<usize> {
    if !(GRANULE..=KEPT_LARGEST).contains(&size) {
        return None;
    }
    let top = (usize::BITS - 1 - size.leading_zeros()) as usize;
    let step = (1usize << top) / 4;
    let quarter = (size - (1 << top)) / step;
    size.is_multiple_of(step).then_some((top - 16) * 4 + quarter)
}

/// Kept blocks by class (a list of addresses each), their bytes (under
/// [`BIG`], and of [`BIG`] and more) and the blocks of [`BIG`] and more,
/// under a lock of its own that never allocates.
///
/// The most kept (`VICTORY_BIGALLOC_KEEP_MB`, [`Decision`]) holds for the blocks of
/// [`BIG`] and more as before (with at most [`KEPT_PLACES`] of them), and
/// once more, apart, for the blocks under [`BIG`] that `VICTORY_BIG_KB`
/// makes direct: so the many small ones never push the few large ones out,
/// nor these them. Within each, a block let go is kept if its class has a
/// place left ([`CLASS_PLACES`]) and the bytes stay under the limit, first
/// come first kept; past that it goes back to the system at once.
struct Kept {
    lists: [[usize; CLASS_PLACES]; KEPT_CLASSES],
    lens: [usize; KEPT_CLASSES],
    bytes: [usize; 2],
    big_blocks: usize,
}

static KEPT: std::sync::Mutex<Kept> =
    std::sync::Mutex::new(Kept { lists: [[0; CLASS_PLACES]; KEPT_CLASSES], lens: [0; KEPT_CLASSES], bytes: [0; 2], big_blocks: 0 });

/// Since the start: big blocks taken from the kept ones, made, kept, given
/// back.
pub(crate) static KEPT_COUNTS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];
/// The same of the blocks under [`BIG`] (`VICTORY_BIG_KB`), counted apart
/// (and in [`KEPT_COUNTS`] too); made and given back are counted also when
/// nothing is kept: each is one call to the system.
pub(crate) static MEDIUM_COUNTS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

fn kept() -> std::sync::MutexGuard<'static, Kept> {
    KEPT.lock().unwrap_or_else(|e| e.into_inner())
}

/// For the memory line: the blocks kept now and their bytes, the most kept
/// (in each group, [`Decision`]), and whether blocks are asked directly and
/// kept at all.
pub(crate) fn kept_now() -> (usize, usize, usize, bool, bool) {
    let (blocks, bytes) = {
        let kept = kept();
        (kept.lens.iter().sum(), kept.bytes[0] + kept.bytes[1])
    };
    let d = decision();
    (blocks, bytes, d.kept_most, d.direct, d.keep)
}

/// The kept bytes under [`BIG`] and of [`BIG`] and more.
pub(crate) fn kept_split() -> [usize; 2] {
    kept().bytes
}

/// The kept blocks' addresses, for the memory census's map
/// (`crate::memmap`).
pub(crate) fn kept_blocks() -> Vec<usize> {
    // (Made before the lock: a block made directly takes it.)
    let mut out = Vec::with_capacity(KEPT_CLASSES * CLASS_PLACES);
    let kept = kept();
    for (list, &len) in kept.lists.iter().zip(&kept.lens) {
        out.extend_from_slice(&list[..len]);
    }
    out
}

/// A kept block of exactly `size` bytes (a class size), if there is one.
fn take_kept(size: usize) -> Option<*mut u8> {
    let c = kept_class(size)?;
    let mut kept = kept();
    if kept.lens[c] == 0 {
        return None;
    }
    kept.lens[c] -= 1;
    let at = kept.lists[c][kept.lens[c]];
    kept.bytes[usize::from(size >= BIG)] -= size;
    if size >= BIG {
        kept.big_blocks -= 1;
    }
    Some(at as *mut u8)
}

/// Keeps the block at `at` of `size` bytes (a class size) if there is room
/// ([`Kept`]); whether it did.
fn keep(at: *mut u8, size: usize) -> bool {
    let Some(c) = kept_class(size) else {
        return false;
    };
    let big = size >= BIG;
    let most = decision().kept_most;
    let mut kept = kept();
    if kept.bytes[usize::from(big)] + size > most
        || (big && kept.big_blocks >= KEPT_PLACES)
        || kept.lens[c] >= CLASS_PLACES
    {
        return false;
    }
    let len = kept.lens[c];
    kept.lists[c][len] = at as usize;
    kept.lens[c] += 1;
    kept.bytes[usize::from(big)] += size;
    if big {
        kept.big_blocks += 1;
    }
    true
}

/// Asks the system for a block of `size` bytes, or takes a kept one.
fn make(size: usize, zeroed: bool) -> *mut u8 {
    use std::sync::atomic::Ordering::Relaxed;
    if !keeping() {
        if class(size) < BIG {
            MEDIUM_COUNTS[1].fetch_add(1, Relaxed);
        }
        let at = system_alloc(size);
        if at.is_null() {
            MAKE_FAILED[0].fetch_add(1, Relaxed);
            MAKE_FAILED[2].fetch_add(1, Relaxed);
        }
        return at;
    }
    let size = class(size);
    let medium = size < BIG;
    if let Some(at) = take_kept(size) {
        KEPT_COUNTS[0].fetch_add(1, Relaxed);
        if medium {
            MEDIUM_COUNTS[0].fetch_add(1, Relaxed);
        }
        if zeroed {
            // SAFETY: a block of ours of `size` bytes, nobody else's now.
            unsafe { std::ptr::write_bytes(at, 0, size) };
        }
        return at;
    }
    KEPT_COUNTS[1].fetch_add(1, Relaxed);
    if medium {
        MEDIUM_COUNTS[1].fetch_add(1, Relaxed);
    }
    let at = system_alloc(size);
    if !at.is_null() {
        return at;
    }
    // The system said no (commit or address space short): kept blocks of
    // other classes hold some of both. A bounded batch goes back, outside
    // the lock, and the system is asked once more; never the process heap,
    // whose blocks the release would not tell apart.
    MAKE_FAILED[0].fetch_add(1, Relaxed);
    let (batch, n) = detach_kept(size.saturating_mul(2));
    for &at in &batch[..n] {
        system_free(at as *mut u8);
    }
    MAKE_FAILED[1].fetch_add(n as u64, Relaxed);
    let at = system_alloc(size);
    if at.is_null() {
        MAKE_FAILED[2].fetch_add(1, Relaxed);
    }
    at
}

/// Kept blocks let go at most at once when the system says no ([`make`]).
const DETACHED_MOST: usize = 32;

/// Takes kept blocks out of their lists, the largest classes first, until
/// `enough` bytes or [`DETACHED_MOST`] blocks: their addresses (the first
/// of them) for the caller to give back outside the lock.
fn detach_kept(enough: usize) -> ([usize; DETACHED_MOST], usize) {
    let mut batch = [0usize; DETACHED_MOST];
    let (mut n, mut bytes) = (0, 0usize);
    let mut kept = kept();
    for c in (0..KEPT_CLASSES).rev() {
        let size = class_size(c);
        while kept.lens[c] > 0 && n < DETACHED_MOST && bytes < enough {
            kept.lens[c] -= 1;
            batch[n] = kept.lists[c][kept.lens[c]];
            n += 1;
            bytes += size;
            kept.bytes[usize::from(size >= BIG)] -= size;
            if size >= BIG {
                kept.big_blocks -= 1;
            }
        }
    }
    (batch, n)
}

/// The class size of kept list `c` ([`kept_class`]'s inverse).
fn class_size(c: usize) -> usize {
    let top = 16 + c / 4;
    (1usize << top) + (c % 4) * ((1usize << top) / 4)
}

/// Since the start: blocks the system would not make at the first ask, kept
/// blocks given back for them, and those it would not make the second time
/// either (the allocation failed).
pub(crate) static MAKE_FAILED: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// Lets go of a block [`make`] made for `size` bytes.
fn let_go(at: *mut u8, size: usize) {
    use std::sync::atomic::Ordering::Relaxed;
    let medium = class(size) < BIG;
    if keeping() && keep(at, class(size)) {
        KEPT_COUNTS[2].fetch_add(1, Relaxed);
        if medium {
            MEDIUM_COUNTS[2].fetch_add(1, Relaxed);
        }
        return;
    }
    KEPT_COUNTS[3].fetch_add(1, Relaxed);
    if medium {
        MEDIUM_COUNTS[3].fetch_add(1, Relaxed);
    }
    system_free(at);
}

/// Whether a block of `layout` is asked of the system directly, by the one
/// published [`Decision`]: of its threshold or more (never under 64 KiB, so
/// smaller blocks look at nothing).
fn direct(layout: &Layout) -> bool {
    layout.size() >= GRANULE && decision().routes(layout)
}

/// [`GlobalAlloc::alloc`] (`zeroed`: `alloc_zeroed`).
///
/// # Safety
/// As for [`GlobalAlloc::alloc`].
pub(crate) unsafe fn alloc(layout: Layout, zeroed: bool) -> *mut u8 {
    if direct(&layout) {
        return make(layout.size(), zeroed);
    }
    // SAFETY: the caller's contract, passed on.
    unsafe { if zeroed { System.alloc_zeroed(layout) } else { System.alloc(layout) } }
}

/// [`GlobalAlloc::dealloc`].
///
/// # Safety
/// As for [`GlobalAlloc::dealloc`].
pub(crate) unsafe fn dealloc(at: *mut u8, layout: Layout) {
    if direct(&layout) {
        let_go(at, layout.size());
        return;
    }
    // SAFETY: the caller's contract, passed on.
    unsafe { System.dealloc(at, layout) }
}

/// [`GlobalAlloc::realloc`].
///
/// # Safety
/// As for [`GlobalAlloc::realloc`].
pub(crate) unsafe fn realloc(at: *mut u8, layout: Layout, size: usize) -> *mut u8 {
    let Ok(new) = Layout::from_size_align(size, layout.align()) else {
        return std::ptr::null_mut();
    };
    if !direct(&layout) && !direct(&new) {
        // SAFETY: the caller's contract, passed on.
        return unsafe { System.realloc(at, layout, size) };
    }
    // Made at its class's size: one of the same class fits as it is.
    if keeping() && direct(&layout) && direct(&new) && class(layout.size()) == class(size) {
        return at;
    }
    // SAFETY: a valid layout of a non-zero size (`realloc`'s contract).
    let moved = unsafe { alloc(new, false) };
    if !moved.is_null() {
        // SAFETY: both blocks hold at least the bytes copied; distinct blocks.
        unsafe {
            std::ptr::copy_nonoverlapping(at, moved, layout.size().min(size));
            dealloc(at, layout);
        }
    }
    moved
}

#[cfg(windows)]
fn system_alloc(size: usize) -> *mut u8 {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
    // SAFETY: a fresh reservation and commit of our own.
    unsafe { VirtualAlloc(std::ptr::null(), size, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE).cast() }
}

#[cfg(windows)]
fn system_free(at: *mut u8) {
    use windows_sys::Win32::System::Memory::{MEM_RELEASE, VirtualFree};
    // SAFETY: a block `system_alloc` made, released whole.
    unsafe { VirtualFree(at.cast(), 0, MEM_RELEASE) };
}

#[cfg(not(windows))]
fn system_alloc(_: usize) -> *mut u8 {
    std::ptr::null_mut()
}

#[cfg(not(windows))]
fn system_free(_: *mut u8) {}

/// The process's allocator in builds without the counting one
/// (`crate::copystat`, diagnostics builds): the system's, with the big
/// blocks asked for directly. With `VICTORY_MEM_CENSUS=2` every block is
/// counted beside it (`crate::allocount`; without it one load and a branch
/// a call).
#[cfg(not(feature = "diagnostics"))]
struct Direct;

// SAFETY: blocks go to the system's allocator or to its virtual memory, and
// each comes back to the one it came from (decided by its layout); the
// counts beside them never allocate.
#[cfg(not(feature = "diagnostics"))]
unsafe impl GlobalAlloc for Direct {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's contract, passed on.
        let at = unsafe { alloc(layout, false) };
        if crate::allocount::counting() && !at.is_null() {
            crate::allocount::made(at, layout.size(), direct(&layout));
        }
        at
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's contract, passed on.
        let at = unsafe { alloc(layout, true) };
        if crate::allocount::counting() && !at.is_null() {
            crate::allocount::made(at, layout.size(), direct(&layout));
        }
        at
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        // (Counted before it goes: a block made at the same place by another
        // thread meanwhile is another block.)
        if crate::allocount::counting() {
            crate::allocount::gone(at, layout.size(), direct(&layout));
        }
        // SAFETY: the caller's contract, passed on.
        unsafe { dealloc(at, layout) }
    }

    unsafe fn realloc(&self, at: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        if !crate::allocount::counting() {
            // SAFETY: the caller's contract, passed on.
            return unsafe { realloc(at, layout, size) };
        }
        let site = crate::allocount::moving(at, layout.size(), direct(&layout));
        // SAFETY: the caller's contract, passed on.
        let moved = unsafe { realloc(at, layout, size) };
        // (A failed reallocation leaves the block as it was.)
        if moved.is_null() {
            crate::allocount::moved(at, layout.size(), site, direct(&layout));
        } else {
            let new = Layout::from_size_align(size, layout.align()).is_ok_and(|new| direct(&new));
            crate::allocount::moved(moved, size, site, new);
        }
        moved
    }
}

#[cfg(not(feature = "diagnostics"))]
#[global_allocator]
static HEAP: Direct = Direct;

#[cfg(test)]
mod tests {
    use super::*;

    /// Classes: a quarter of each power of two, never less than asked.
    #[test]
    fn classes_round_up_to_a_quarter_of_their_power_of_two() {
        assert_eq!(class(BIG), BIG);
        assert_eq!(class(BIG + 1), BIG + BIG / 4);
        assert_eq!(class(3 * BIG / 2 + 7), 7 * BIG / 4);
        assert_eq!(class(2 * BIG - 1), 2 * BIG);
        assert_eq!(class(5 * BIG), 5 * BIG);
        for size in [BIG, BIG + 4095, 3 * BIG + 1, 33 * BIG + 5, 1000 * BIG + 3] {
            assert!(class(size) >= size && class(size) <= size + size / 4, "{size}");
        }
    }

    /// `VICTORY_BIG_KB`: 64 to 1024 KiB, else 1 MiB as before; every class
    /// size from 64 KiB to 64 MiB has a kept list of its own, in order.
    #[test]
    fn the_threshold_is_64_kib_to_1_mib_and_each_class_has_a_list() {
        assert_eq!(threshold_for(None), BIG);
        assert_eq!(threshold_for(Some(64)), 64 << 10);
        assert_eq!(threshold_for(Some(256)), 256 << 10);
        assert_eq!(threshold_for(Some(1024)), BIG);
        assert_eq!(threshold_for(Some(63)), BIG);
        assert_eq!(threshold_for(Some(4096)), BIG);
        assert_eq!(threshold_for(Some(0)), BIG);
        let mut sizes: Vec<usize> = (GRANULE..=KEPT_LARGEST).step_by(4096).map(class).collect();
        sizes.dedup();
        let lists: Vec<usize> = sizes.iter().map(|&s| kept_class(s).unwrap()).collect();
        assert_eq!(lists, (0..KEPT_CLASSES).collect::<Vec<_>>());
        assert_eq!(kept_class(GRANULE - 4096), None);
        assert_eq!(kept_class(KEPT_LARGEST + (16 << 20)), None);
        assert_eq!(kept_class(GRANULE + 4096), None, "not a class size");
        assert_eq!(class(80 << 10), 80 << 10);
        assert_eq!(class((64 << 10) + 1), 80 << 10);
    }

    /// The decision packs into one word and back unchanged, for every
    /// threshold and keep limit the switches allow.
    #[test]
    fn the_decision_is_one_word() {
        for direct_off in [false, true] {
            for keep_off in [false, true] {
                for kb in [None, Some(64), Some(80), Some(512), Some(1024), Some(4096)] {
                    for mb in [None, Some(0), Some(64), Some(256), Some(1 << 20)] {
                        let d = decide(direct_off, keep_off, kb, mb);
                        assert_eq!(Decision::unpack(d.pack()), d, "{direct_off} {keep_off} {kb:?} {mb:?}");
                        assert!(d.pack() & 1 != 0, "decided");
                        assert!(!d.keep || d.direct, "nothing kept without direct blocks");
                    }
                }
            }
        }
        assert_eq!(decide(false, false, None, None), Decision { direct: true, keep: true, threshold: BIG, kept_most: KEPT_BYTES });
        assert_eq!(decide(false, false, Some(64), Some(64)).kept_most, 64 << 20);
    }

    /// The first decision published holds: a later one, made from other
    /// values, gets the first back, and routes by it.
    #[test]
    fn the_first_decision_holds_and_routes_every_block() {
        let cell = std::sync::atomic::AtomicU64::new(0);
        let low = decide(false, false, Some(64), None).pack();
        let high = decide(false, false, None, None).pack();
        assert_eq!(publish(&cell, low), low);
        assert_eq!(publish(&cell, high), low, "the first holds");
        let held = Decision::unpack(publish(&cell, high));
        let medium = Layout::from_size_align(200 << 10, 16).unwrap();
        // Made and released by the same decision: direct both times.
        assert!(held.routes(&medium));
        assert!(!Decision::unpack(high).routes(&medium), "the loser's own value would not route it");
        assert!(!held.routes(&Layout::from_size_align(32 << 10, 16).unwrap()));
        assert!(!held.routes(&Layout::from_size_align(BIG, 2 * GRANULE).unwrap()), "larger alignment: the heap");
        assert!(!decide(true, false, Some(64), None).routes(&medium), "direct blocks off");
        // The process's own decision routes the same block the same way each time.
        let d = decision();
        assert_eq!(direct(&medium), d.routes(&medium));
        assert_eq!(decision(), d);
    }

    /// Kept lists' class sizes run back from their numbers.
    #[test]
    fn class_sizes_run_back_from_their_lists() {
        for c in 0..KEPT_CLASSES {
            assert_eq!(kept_class(class_size(c)), Some(c));
        }
        assert_eq!(class_size(0), 64 << 10);
        assert_eq!(class_size(KEPT_CLASSES - 1), KEPT_LARGEST);
    }

    /// A block let go is kept and made again for one of its class, zeroed
    /// when asked; one grown within its class stays where it is.
    #[test]
    fn kept_blocks_come_back_for_their_class() {
        if !keeping() {
            return;
        }
        // SAFETY: layouts of non-zero sizes; each block released with its own.
        unsafe {
            let layout = Layout::from_size_align(3 * BIG + 100, 16).unwrap();
            let at = alloc(layout, false);
            std::ptr::write_bytes(at, 0x5a, layout.size());
            let grown = realloc(at, layout, 3 * BIG + 200);
            assert_eq!(grown, at, "the same class");
            dealloc(grown, Layout::from_size_align(3 * BIG + 200, 16).unwrap());
            let again = alloc(Layout::from_size_align(3 * BIG + 50, 16).unwrap(), true);
            assert!((0..3 * BIG + 50).step_by(4093).all(|i| *again.add(i) == 0), "zeroed");
            dealloc(again, Layout::from_size_align(3 * BIG + 50, 16).unwrap());
        }
    }

    /// Big blocks come zeroed, keep what was written over reallocations
    /// across the threshold either way, and go back to where they came from.
    #[test]
    fn big_blocks_keep_their_bytes_across_the_threshold() {
        // SAFETY: layouts of non-zero sizes; each block released with its own.
        unsafe {
            let small = Layout::from_size_align(4096, 16).unwrap();
            let at = alloc(small, false);
            assert!(!at.is_null());
            std::ptr::write_bytes(at, 0xab, 4096);
            let grown = realloc(at, small, 3 * BIG);
            assert!(!grown.is_null());
            assert!((0..4096).all(|i| *grown.add(i) == 0xab));
            let big = Layout::from_size_align(3 * BIG, 16).unwrap();
            let shrunk = realloc(grown, big, 1000);
            assert!((0..1000).all(|i| *shrunk.add(i) == 0xab));
            dealloc(shrunk, Layout::from_size_align(1000, 16).unwrap());
            let zeroed = alloc(Layout::from_size_align(BIG, 4096).unwrap(), true);
            assert!((0..BIG).step_by(4093).all(|i| *zeroed.add(i) == 0));
            dealloc(zeroed, Layout::from_size_align(BIG, 4096).unwrap());
        }
    }
}
