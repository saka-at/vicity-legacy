//! Our own allocations counted, by size and, for blocks of 64 KiB and more,
//! by where they were made (`VICTORY_MEM_CENSUS=2`; off by default: one
//! relaxed load and a branch per allocation without it).
//! `D:\victory-runs\research\flight-memory-fable-1206.md`, 3.3 part 3
//! (package P3, "the rest").
//!
//! "The rest" of the memory census (5.6-6.1 GB on the downtown flight) is
//! the working set less everything the census names: our own allocations
//! among it, the graphics runtime's and the driver's. Diagnostics builds
//! count our blocks in four classes (`crate::copystat`'s `Counting`); this
//! counts them in release builds, in finer classes (64 of 64 bytes up to 4
//! KiB, then 4-64 KiB, 64 KiB-1 MiB, 1-16 MiB, 16 MiB and more), batched per
//! thread as `copystat`'s `OWN_BATCH` is (a thread that ends leaves up to 63
//! calls of its own uncounted).
//!
//! A block of [`TAGGED`] bytes or more (some 5,300 alive, three quarters of
//! our bytes, `ram-process-heap.md`) is noted in a fixed table by its
//! address with the place it was made: the return addresses on its making
//! thread's stack (`RtlCaptureStackBackTrace`, a few microseconds, outside
//! any lock). The census names each place by the first of its functions
//! that is not the allocator's or a generic container's (`dbghelp`, the
//! program's symbols, when the line is written; `VICTORY_MEM_CENSUS_NAMES=0`:
//! module and offset only) and sums the blocks alive by name. Rust gives the
//! size back with each release, so a release under [`TAGGED`] looks nothing
//! up. A reallocation keeps the place its block was made at.
//!
//! Counted at the process's allocator (`crate::bigalloc`'s `Direct`, builds
//! without the diagnostics feature); the switch is read once, at the first
//! allocation, without allocating.

// (Diagnostics builds count with their own allocator: nothing calls the
// counting half there.)
#![cfg_attr(feature = "diagnostics", allow(dead_code))]

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

/// Blocks of this many bytes and more are noted by where they were made.
pub(crate) const TAGGED: usize = 64 << 10;

/// Classes: 64 of 64 bytes each up to 4 KiB, then the [`BANDS`].
const SMALL_STEP: usize = 64;
const SMALL_CLASSES: usize = 64;
pub(crate) const CLASSES: usize = SMALL_CLASSES + 4;
pub(crate) const BANDS: [&str; 4] = ["4-64 KiB", "64 KiB-1 MiB", "1-16 MiB", "16 MiB and more"];

/// The class a block of `size` bytes counts in.
fn class_of(size: usize) -> usize {
    match size {
        0..=4096 => size.saturating_sub(1) / SMALL_STEP,
        4097..0x1_0000 => SMALL_CLASSES,
        0x1_0000..0x10_0000 => SMALL_CLASSES + 1,
        0x10_0000..0x100_0000 => SMALL_CLASSES + 2,
        _ => SMALL_CLASSES + 3,
    }
}

/// The largest size of a class under 4 KiB.
pub(crate) fn class_top(class: usize) -> usize {
    (class + 1) * SMALL_STEP
}

// The switch.

/// 0: not decided yet; 1: off; 2: counting.
static STATE: AtomicU8 = AtomicU8::new(0);

/// Whether blocks are counted (`VICTORY_MEM_CENSUS=2` or more).
#[inline(always)]
pub(crate) fn counting() -> bool {
    match STATE.load(Relaxed) {
        2 => true,
        1 => false,
        _ => decide(),
    }
}

/// Reads the switch without allocating (at the first allocation).
#[cold]
fn decide() -> bool {
    let on = crate::bigalloc::env_number("VICTORY_MEM_CENSUS").is_some_and(|n| n >= 2);
    STATE.store(if on { 2 } else { 1 }, Relaxed);
    on
}

// Counts by class.

/// Live bytes and blocks of each class, all threads' batches flushed into
/// it (wrapping: a block made by one thread and released by another leaves
/// one batch below zero, the sum is right).
static LIVE: [[AtomicU64; 2]; CLASSES] = [const { [const { AtomicU64::new(0) }; 2] }; CLASSES];

/// A thread's counts not yet in [`LIVE`]. Made at compile time, with no
/// `Drop`: the allocator's use of it never allocates.
struct Batch {
    ops: Cell<u32>,
    bytes: [Cell<u64>; CLASSES],
    blocks: [Cell<u64>; CLASSES],
}

impl Batch {
    const fn new() -> Batch {
        Batch { ops: Cell::new(0), bytes: [const { Cell::new(0) }; CLASSES], blocks: [const { Cell::new(0) }; CLASSES] }
    }

    fn flush(&self) {
        for c in 0..CLASSES {
            let bytes = self.bytes[c].replace(0);
            if bytes != 0 {
                LIVE[c][0].fetch_add(bytes, Relaxed);
            }
            let blocks = self.blocks[c].replace(0);
            if blocks != 0 {
                LIVE[c][1].fetch_add(blocks, Relaxed);
            }
        }
        self.ops.set(0);
    }
}

thread_local!(static BATCH: Batch = const { Batch::new() });

/// Calls a thread counts before it adds them to [`LIVE`].
const FLUSH: u32 = 64;

/// Counts a block of `size` bytes made or released, in its thread's batch.
fn count(size: usize, made: bool) {
    let c = class_of(size);
    let bytes = if made { size as u64 } else { (size as u64).wrapping_neg() };
    let blocks = if made { 1 } else { u64::MAX };
    if size >= TAGGED {
        // (Rare, and counted at once.)
        LIVE[c][0].fetch_add(bytes, Relaxed);
        LIVE[c][1].fetch_add(blocks, Relaxed);
        return;
    }
    let batched = BATCH.try_with(|b| {
        b.bytes[c].set(b.bytes[c].get().wrapping_add(bytes));
        b.blocks[c].set(b.blocks[c].get().wrapping_add(blocks));
        let ops = b.ops.get() + 1;
        if ops >= FLUSH {
            b.flush();
        } else {
            b.ops.set(ops);
        }
    });
    if batched.is_err() {
        LIVE[c][0].fetch_add(bytes, Relaxed);
        LIVE[c][1].fetch_add(blocks, Relaxed);
    }
}

/// Live bytes and blocks by class now.
pub(crate) fn live() -> [[u64; 2]; CLASSES] {
    std::array::from_fn(|c| [LIVE[c][0].load(Relaxed), LIVE[c][1].load(Relaxed)])
}

// Big blocks by where they were made.

/// Return addresses kept of a place.
const FRAMES: usize = 12;
/// Places for blocks (a power of two) and for places they were made at.
const SLOT_BITS: u32 = 15;
const SLOTS: usize = 1 << SLOT_BITS;
const SITES: usize = 2048;

/// A place blocks were made at: the hash of its return addresses (0: a
/// free place), them, and its blocks' bytes and count alive, and blocks made
/// there since the start.
#[derive(Clone, Copy)]
struct Site {
    hash: u64,
    frames: [usize; FRAMES],
    live: u64,
    blocks: u64,
    made: u64,
}

const NO_SITE: Site = Site { hash: 0, frames: [0; FRAMES], live: 0, blocks: 0, made: 0 };

/// The big blocks alive by address (linear probing, emptied by shifting
/// back, so a look never walks over holes), and the places. Place 0 stands
/// for every place past the table's room.
struct Table {
    at: [usize; SLOTS],
    size: [usize; SLOTS],
    site: [u16; SLOTS],
    used: usize,
    sites: [Site; SITES],
    sites_used: usize,
    /// Blocks not noted for want of room (counted by class only).
    unplaced: u64,
}

impl Table {
    const fn new() -> Table {
        let mut sites = [NO_SITE; SITES];
        sites[0].hash = u64::MAX;
        Table { at: [0; SLOTS], size: [0; SLOTS], site: [0; SLOTS], used: 0, sites, sites_used: 1, unplaced: 0 }
    }

    fn home(at: usize) -> usize {
        ((at as u64 >> 4).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> (64 - SLOT_BITS)) as usize
    }

    /// The place of these return addresses, a new one if there is room
    /// (0 if not).
    fn site_of(&mut self, hash: u64, frames: &[usize; FRAMES]) -> u16 {
        let mut i = (hash as usize) % (SITES - 1) + 1;
        for _ in 1..SITES {
            let s = &mut self.sites[i];
            if s.hash == 0 {
                if self.sites_used >= SITES * 3 / 4 {
                    return 0;
                }
                *s = Site { hash, frames: *frames, ..NO_SITE };
                self.sites_used += 1;
                return i as u16;
            }
            if s.hash == hash && s.frames == *frames {
                return i as u16;
            }
            i = if i + 1 == SITES { 1 } else { i + 1 };
        }
        0
    }

    /// Notes a block; whether there was room.
    fn place(&mut self, at: usize, size: usize, site: u16) -> bool {
        if at == 0 || self.used >= SLOTS * 3 / 4 {
            self.unplaced += 1;
            return false;
        }
        let mut i = Self::home(at);
        while self.at[i] != 0 {
            i = (i + 1) & (SLOTS - 1);
        }
        (self.at[i], self.size[i], self.site[i]) = (at, size, site);
        self.used += 1;
        let s = &mut self.sites[usize::from(site)];
        s.live += size as u64;
        s.blocks += 1;
        s.made += 1;
        true
    }

    fn find(&self, at: usize) -> Option<usize> {
        let mut i = Self::home(at);
        loop {
            match self.at[i] {
                0 => return None,
                a if a == at => return Some(i),
                _ => i = (i + 1) & (SLOTS - 1),
            }
        }
    }

    /// Takes a block out: its size and place, if it was noted.
    fn take(&mut self, at: usize) -> Option<(usize, u16)> {
        let i = self.find(at)?;
        let out = (self.size[i], self.site[i]);
        // Those after it whose home is not between the hole and them move
        // back into the hole.
        let mut hole = i;
        let mut j = i;
        loop {
            j = (j + 1) & (SLOTS - 1);
            if self.at[j] == 0 {
                break;
            }
            let home = Self::home(self.at[j]);
            let stays = if hole <= j { hole < home && home <= j } else { hole < home || home <= j };
            if !stays {
                (self.at[hole], self.size[hole], self.site[hole]) = (self.at[j], self.size[j], self.site[j]);
                hole = j;
            }
        }
        self.at[hole] = 0;
        self.used -= 1;
        let s = &mut self.sites[usize::from(out.1)];
        s.live = s.live.saturating_sub(out.0 as u64);
        s.blocks = s.blocks.saturating_sub(1);
        Some(out)
    }

    /// Whether a block begins at `at`.
    fn has(&self, at: usize) -> bool {
        at != 0 && self.find(at).is_some()
    }
}

static TABLE: Mutex<Table> = Mutex::new(Table::new());

fn table() -> std::sync::MutexGuard<'static, Table> {
    TABLE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The return addresses above the allocator's call and their hash (never
/// 0). Not inlined, so what it skips is known: itself and [`big_made`].
#[inline(never)]
fn stack() -> (u64, [usize; FRAMES]) {
    use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
    let mut frames = [std::ptr::null_mut(); FRAMES];
    // SAFETY: room for as many addresses as asked for; no hash asked.
    let n = unsafe { RtlCaptureStackBackTrace(2, FRAMES as u32, frames.as_mut_ptr(), std::ptr::null_mut()) } as usize;
    let mut out = [0usize; FRAMES];
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for (o, f) in out.iter_mut().zip(&frames[..n.min(FRAMES)]) {
        *o = *f as usize;
        hash = (hash ^ *o as u64).wrapping_mul(0x100_0000_01b3);
    }
    (hash | 1, out)
}

/// Notes a big block made (`site`: the place of the block it was before a
/// reallocation; otherwise the stack says).
#[inline(never)]
fn big_made(at: usize, size: usize, site: Option<u16>) {
    let frames = match site {
        Some(_) => None,
        None => Some(stack()),
    };
    let mut t = table();
    let site = match (site, frames) {
        (Some(site), _) => site,
        (None, Some((hash, frames))) => t.site_of(hash, &frames),
        (None, None) => 0,
    };
    t.place(at, size, site);
}

/// Takes a big block out; its place, if it was noted.
fn big_gone(at: usize) -> Option<u16> {
    table().take(at).map(|(_, site)| site)
}

/// Of the blocks alive, those asked of the system directly
/// (`crate::bigalloc`, not in the process heap): bytes and blocks.
static DIRECT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Counts a direct block made or let go in [`DIRECT`].
fn count_direct(size: usize, made: bool) {
    let (bytes, blocks) = if made { (size as u64, 1) } else { ((size as u64).wrapping_neg(), u64::MAX) };
    DIRECT[0].fetch_add(bytes, Relaxed);
    DIRECT[1].fetch_add(blocks, Relaxed);
}

/// Bytes and blocks alive that were asked of the system directly; the rest
/// of [`live`] lies in the process heap.
pub(crate) fn direct_live() -> [u64; 2] {
    [DIRECT[0].load(Relaxed), DIRECT[1].load(Relaxed)]
}

/// A block of `size` bytes was made at `at` (`direct`: asked of the system
/// directly).
#[inline]
pub(crate) fn made(at: *mut u8, size: usize, direct: bool) {
    count(size, true);
    if size >= TAGGED {
        if direct {
            count_direct(size, true);
        }
        big_made(at as usize, size, None);
    }
}

/// The block of `size` bytes at `at` is let go (before it goes).
#[inline]
pub(crate) fn gone(at: *mut u8, size: usize, direct: bool) {
    count(size, false);
    if size >= TAGGED {
        if direct {
            count_direct(size, false);
        }
        big_gone(at as usize);
    }
}

/// The block of `size` bytes at `at` is about to be reallocated: counted
/// gone; its place, for [`moved`].
#[inline]
pub(crate) fn moving(at: *mut u8, size: usize, direct: bool) -> Option<u16> {
    count(size, false);
    if size < TAGGED {
        return None;
    }
    if direct {
        count_direct(size, false);
    }
    big_gone(at as usize)
}

/// The block reallocated is now `size` bytes at `at` (or as it was, if the
/// reallocation failed), made where `site` says.
#[inline]
pub(crate) fn moved(at: *mut u8, size: usize, site: Option<u16>, direct: bool) {
    count(size, true);
    if size >= TAGGED {
        if direct {
            count_direct(size, true);
        }
        big_made(at as usize, size, site);
    }
}

/// Of `bases`, which begin a big block of ours, under one look at the
/// table (the memory census's map, `crate::memmap`).
pub(crate) fn ours(bases: &[usize]) -> Vec<bool> {
    let mut out = Vec::with_capacity(bases.len());
    let t = table();
    for &at in bases {
        out.push(t.has(at));
    }
    out
}

// The places named.

/// A place as the line has it: its return addresses, bytes and blocks
/// alive, blocks made since the start.
struct SiteNow {
    frames: [usize; FRAMES],
    live: u64,
    blocks: u64,
    made: u64,
}

/// The places now, and the table's blocks noted, places used and blocks
/// not noted.
fn sites_now() -> (Vec<SiteNow>, usize, usize, u64) {
    // (Made before the lock: its making is counted here too.)
    let mut out = Vec::with_capacity(SITES);
    let t = table();
    for s in t.sites.iter().filter(|s| s.hash != 0 && s.made > 0) {
        out.push(SiteNow { frames: s.frames, live: s.live, blocks: s.blocks, made: s.made });
    }
    (out, t.used, t.sites_used, t.unplaced)
}

/// The system's symbol library, loaded at the first line that names places.
struct Symbols {
    from_address: unsafe extern "system" fn(*mut std::ffi::c_void, u64, *mut u64, *mut u8) -> i32,
    process: usize,
}

impl Symbols {
    fn load() -> Option<Symbols> {
        use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExA};
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        type Initialize = unsafe extern "system" fn(*mut std::ffi::c_void, *const u16, i32) -> i32;
        type Options = unsafe extern "system" fn(u32) -> u32;
        // SAFETY: the system's own library and functions, by their names and
        // signatures (as `crate::timeline`'s report does).
        unsafe {
            let module = LoadLibraryExA(c"dbghelp.dll".as_ptr().cast(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
            if module.is_null() {
                return None;
            }
            let options: Options = std::mem::transmute(GetProcAddress(module, c"SymSetOptions".as_ptr().cast())?);
            let initialize: Initialize = std::mem::transmute(GetProcAddress(module, c"SymInitializeW".as_ptr().cast())?);
            let from_address = std::mem::transmute::<
                unsafe extern "system" fn() -> isize,
                unsafe extern "system" fn(*mut std::ffi::c_void, u64, *mut u64, *mut u8) -> i32,
            >(GetProcAddress(module, c"SymFromAddr".as_ptr().cast())?);
            let process = GetCurrentProcess();
            // Undecorated names, loaded when asked for, no dialogs.
            options(0x2 | 0x4 | 0x200);
            // Our symbols lie beside the program (or where its build put
            // them, which the program names).
            let beside = std::env::current_exe().ok().and_then(|p| Some(p.parent()?.to_path_buf())).unwrap_or_default();
            let beside: Vec<u16> = std::os::windows::ffi::OsStrExt::encode_wide(beside.as_os_str()).chain([0]).collect();
            initialize(process, beside.as_ptr(), 1);
            Some(Symbols { from_address, process: process as usize })
        }
    }

    fn name(&self, address: usize) -> Option<String> {
        // `SYMBOL_INFO`: 88 bytes with the name's first character at 84.
        const NAME: usize = 84;
        const ROOM: usize = 512;
        let mut info = [0u64; (NAME + ROOM) / 8 + 1];
        let at = info.as_mut_ptr().cast::<u8>();
        let mut off = 0u64;
        // SAFETY: a buffer of the structure's size and the name's, its size
        // fields set as asked.
        unsafe {
            at.cast::<u32>().write(88);
            at.add(80).cast::<u32>().write(ROOM as u32);
            if (self.from_address)(self.process as *mut _, address as u64 - 1, &mut off, at) == 0 {
                return None;
            }
            let name = std::ffi::CStr::from_ptr(at.add(NAME).cast());
            Some(name.to_string_lossy().into_owned())
        }
    }
}

/// The module `address` lies in and where in it, as "file+0x...".
fn module_place(address: usize) -> String {
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW, GetModuleHandleExW,
    };
    let mut module = std::ptr::null_mut();
    let mut path = [0u16; 260];
    // SAFETY: an address, no name; plain queries.
    unsafe {
        let flags = GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
        if GetModuleHandleExW(flags, address as *const u16, &mut module) == 0 {
            return format!("{address:#x}");
        }
        let len = GetModuleFileNameW(module, path.as_mut_ptr(), path.len() as u32) as usize;
        let path = String::from_utf16_lossy(&path[..len]);
        let file = path.rsplit('\\').next().unwrap_or("?").to_string();
        format!("{file}+{:#x}", address - module as usize)
    }
}

/// Whether a function is the allocator's or a generic container's, which
/// say nothing of whose a block is.
fn machinery(name: &str) -> bool {
    const PREFIXES: [&str; 17] = [
        "alloc::",
        "<alloc::",
        "core::",
        "<core::",
        "std::",
        "<std::",
        "hashbrown::",
        "<hashbrown::",
        "smallvec::",
        "<smallvec::",
        "__rust",
        "__rdl",
        "__rg",
        "victory_gpu::allocount",
        "victory_gpu::bigalloc",
        "<victory_gpu::bigalloc",
        "RtlCaptureStackBackTrace",
    ];
    PREFIXES.iter().any(|p| name.starts_with(p))
}

/// At most `most` characters of `name`.
fn shortened(name: &str, most: usize) -> String {
    match name.char_indices().nth(most) {
        Some((at, _)) => format!("{}...", &name[..at]),
        None => name.to_string(),
    }
}

/// A place's name from its frames' names (`None`: not known): the first
/// that is not [`machinery`], and the one that called it; frames not known
/// by name count as named by their module and offset.
fn site_label(names: &[Option<String>]) -> String {
    let mut kept = names.iter().filter_map(|n| n.as_deref()).filter(|n| !machinery(n));
    match (kept.next(), kept.next()) {
        (Some(a), Some(b)) => format!("{} < {}", shortened(a, 90), shortened(b, 60)),
        (Some(a), None) => shortened(a, 90),
        _ => "(only the allocator's frames)".to_string(),
    }
}

/// Whether places are named with the program's symbols
/// (`VICTORY_MEM_CENSUS_NAMES`, on; `0`: module and offset only).
fn naming() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_MEM_CENSUS_NAMES").is_none_or(|v| v != "0"))
}

/// What the line says of the big blocks: the places' names with their
/// bytes and blocks alive and blocks made, most bytes first, at most `top`;
/// the table's counts; what naming took the first time (ms, private commit
/// in bytes), once.
pub(crate) struct Places {
    pub(crate) named: Vec<(String, u64, u64, u64)>,
    pub(crate) places: usize,
    pub(crate) noted: usize,
    pub(crate) sites: usize,
    pub(crate) unplaced: u64,
    pub(crate) first_naming: Option<(f64, i64)>,
}

/// Names of addresses seen, kept for the next lines (the census's thread
/// only).
static NAMES: Mutex<Option<HashMap<usize, Option<String>>>> = Mutex::new(None);
/// The symbol library, asked for under [`NAMES`]' lock only (it is not
/// made for calls from several threads at once).
static SYMBOLS: OnceLock<Option<Symbols>> = OnceLock::new();

/// [`Places`] now; `private` tells the process's private commit (for what
/// the symbols cost).
pub(crate) fn places(top: usize, private: impl Fn() -> u64) -> Places {
    let (sites, noted, sites_used, unplaced) = sites_now();
    let mut names = NAMES.lock().unwrap_or_else(|e| e.into_inner());
    let first = names.is_none();
    let began = std::time::Instant::now();
    let before = private();
    let names = names.get_or_insert_with(HashMap::new);
    let symbols = if naming() { SYMBOLS.get_or_init(Symbols::load).as_ref() } else { None };
    let mut by: HashMap<String, (u64, u64, u64)> = HashMap::new();
    for s in sites.iter().filter(|s| s.live > 0) {
        let frames: Vec<Option<String>> = s
            .frames
            .iter()
            .filter(|&&f| f != 0)
            .map(|&f| {
                names
                    .entry(f)
                    .or_insert_with(|| Some(symbols.and_then(|sy| sy.name(f)).unwrap_or_else(|| module_place(f))))
                    .clone()
            })
            .collect();
        let label = if frames.is_empty() { "(places past the table's room)".to_string() } else { site_label(&frames) };
        let entry = by.entry(label).or_default();
        entry.0 += s.live;
        entry.1 += s.blocks;
        entry.2 += s.made;
    }
    let first_naming = first.then(|| (began.elapsed().as_secs_f64() * 1000.0, private() as i64 - before as i64));
    let places = by.len();
    let mut named: Vec<(String, u64, u64, u64)> = by.into_iter().map(|(n, (l, b, m))| (n, l, b, m)).collect();
    named.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    named.truncate(top);
    Places { named, places, noted, sites: sites_used, unplaced, first_naming }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes_are_sixty_four_bytes_up_to_four_kib_then_bands() {
        assert_eq!(class_of(0), 0);
        assert_eq!(class_of(1), 0);
        assert_eq!(class_of(64), 0);
        assert_eq!(class_of(65), 1);
        assert_eq!(class_of(4096), 63);
        assert_eq!(class_top(63), 4096);
        assert_eq!(class_of(4097), SMALL_CLASSES);
        assert_eq!(class_of(TAGGED - 1), SMALL_CLASSES);
        assert_eq!(class_of(TAGGED), SMALL_CLASSES + 1);
        assert_eq!(class_of(1 << 20), SMALL_CLASSES + 2);
        assert_eq!(class_of(16 << 20), SMALL_CLASSES + 3);
        assert_eq!(class_of(usize::MAX), CLASSES - 1);
    }

    /// Blocks noted and taken out in any order are all found while alive
    /// and gone after, the places' counts follow, and colliding homes keep
    /// working once some are taken out (the shift back).
    #[test]
    fn big_blocks_are_found_until_they_go() {
        // (A table of its own, not on the test's stack.)
        static T: Mutex<Table> = Mutex::new(Table::new());
        let mut t = T.lock().unwrap();
        let frames = [1usize; FRAMES];
        let a = t.site_of(7, &frames);
        assert_ne!(a, 0);
        assert_eq!(t.site_of(7, &frames), a, "the same frames, the same place");
        let mut other = frames;
        other[3] = 9;
        let b = t.site_of(7, &other);
        assert_ne!(b, a, "the same hash, other frames");
        // Addresses that share a home.
        let base = 0x7ff0_0000_0000usize;
        let same: Vec<usize> =
            (0..2_000_000usize).map(|i| base + i * TAGGED).filter(|&at| Table::home(at) == Table::home(base)).take(5).collect();
        assert_eq!(same.len(), 5);
        let mut all: Vec<usize> = (0..3000usize).map(|i| base + (i + 7) * 0x2_0000 + 16).collect();
        all.extend(&same);
        for (n, &at) in all.iter().enumerate() {
            assert!(t.place(at, TAGGED + n, if n % 2 == 0 { a } else { b }));
        }
        assert_eq!(t.used, all.len());
        assert_eq!(t.sites[usize::from(a)].blocks + t.sites[usize::from(b)].blocks, all.len() as u64);
        // Every third goes, and the second of those sharing a home.
        let mut alive = Vec::new();
        for (n, &at) in all.iter().enumerate() {
            if n % 3 == 0 || (same.len() > 1 && at == same[1]) {
                assert_eq!(t.take(at), Some((TAGGED + n, if n % 2 == 0 { a } else { b })));
                assert_eq!(t.take(at), None);
            } else {
                alive.push(at);
            }
        }
        assert!(alive.iter().all(|&at| t.has(at)), "a block alive was lost");
        assert_eq!(t.used, alive.len());
        assert!(!t.has(base + 3), "never noted");
        for &at in &alive {
            assert!(t.take(at).is_some());
        }
        assert_eq!(t.used, 0);
        assert_eq!(t.sites[usize::from(a)].live + t.sites[usize::from(b)].live, 0);
        assert_eq!(t.sites[usize::from(a)].made + t.sites[usize::from(b)].made, all.len() as u64);
    }

    /// A place is named by its first frame that is not the allocator's or a
    /// container's, with its caller.
    #[test]
    fn places_are_named_past_the_allocator() {
        let names = |n: &[&str]| n.iter().map(|s| Some(s.to_string())).collect::<Vec<_>>();
        assert_eq!(
            site_label(&names(&[
                "victory_gpu::bigalloc::alloc",
                "__rustc::__rust_alloc",
                "alloc::raw_vec::RawVecInner<alloc::alloc::Global>::finish_grow",
                "<alloc::vec::Vec<u8> as core::clone::Clone>::clone",
                "victory_gpu::draw::State::heap_buffers",
                "victory_gpu::host::run_deferred",
                "std::thread::spawn"
            ])),
            "victory_gpu::draw::State::heap_buffers < victory_gpu::host::run_deferred"
        );
        assert_eq!(site_label(&names(&["hashbrown::raw::RawTable::reserve_rehash", "victory.exe+0x1234"])), "victory.exe+0x1234");
        assert_eq!(site_label(&names(&["core::ptr::drop"])), "(only the allocator's frames)");
        assert_eq!(shortened("abcdef", 3), "abc...");
        assert_eq!(shortened("abc", 3), "abc");
    }
}
