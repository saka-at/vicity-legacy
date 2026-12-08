//! What grows in our process's memory (`VICTORY_MEM_CENSUS=1`; off by
//! default, nothing done without it). `D:\victory-runs\research\jaxe-deep-fable-1206.md`,
//! item 2 step A plus a line by holder (package C, "memory census for the
//! flight").
//!
//! Every 10 s one line (`victory_gpu::wccensus`, "memory census
//! (VICTORY_MEM_CENSUS) ..."): each part in MB now, and in brackets how much
//! it moved since the first line. The parts:
//!
//! - the working set, its private and its shareable part (the title's page
//!   pool and its other sections, mapped files, programs), and the shared
//!   commit (the sections' committed pages), as Windows counts them;
//! - **the title's write-combined heap** (`crate::heapcensus::wc_heap`, the
//!   2,199 MB reservation): its pages in the working set, from one page in
//!   64 asked of `QueryWorkingSetEx` (a different one of the 64 each line),
//!   against its committed bytes (`VirtualQuery` over the reservation); and
//!   what the title's allocator of it has handed out (its object at
//!   +0x71C2808, +88; read only where the object's +48 says the heap's size
//!   and the title's code is the build the offset is of,
//!   `crate::heapcensus::build_known`);
//! - what we hold, by our own counts (bytes held, not asked of Windows):
//!   host copies of title memory and of them the windows outside buffers;
//!   snapshot buffers kept; staging buffers of textures, and the blocks they
//!   may lie in; the host lists' scratch and other upload buffers; shader
//!   containers and translations; the pipeline library's file; the title's
//!   textures' host copies (the card's memory: not in the working set);
//! - the title's texture level pool as its own counter says
//!   (`victory_hle`'s streaming probe, [`title_texture_pool`]): inside the
//!   title's memory above, not apart from it;
//! - the card's memory in use, its own and the PC's (DXGI);
//! - **other**: the working set less the write-combined heap's pages in it,
//!   the shareable part, and what we hold in the PC's memory by our counts
//!   (host copies of title memory, snapshots, staging, lists' upload memory,
//!   shader containers, translations, the library's file): the title's other
//!   heaps, our other allocations, the driver's.
//!
//! The census's own time is in the line; the sampling asks Windows about
//! some 8,800 pages of the heap.
//!
//! A second line ("memory census, more (VICTORY_MEM_CENSUS) ...") splits
//! "other": the title's other heaps in the working set (its reservations,
//! [`title_memory_heap`], one page in 128 asked about), the command
//! allocators (at least 1 MB each), the rest. It counts the windows outside
//! buffers by what holds them (the table alone, which the idle sweep lets
//! go; a list, flight, pass or thread; a descriptor slot or a view cache,
//! which no sweep breaks) and by how long ago each was asked for, with the
//! windows let go since the start and those made again; and the blocks of
//! textures (the card's memory) by what they hold, with what
//! `VICTORY_TEXTURE_SPARE_MB` let go and made again. The windows are counted
//! a second time by when an ask last copied bytes into them from title
//! memory (the asks themselves include our own heap pass's looks at every
//! slot, which say nothing of use by the title), and the blocks of staging
//! buffers by what they hold, with what `VICTORY_STAGING_DRAIN` did.
//!
//! With `VICTORY_MEM_CENSUS=2` a third line ("memory census, rest ...")
//! splits our own allocations by size and the big ones by where they were
//! made (`crate::allocount`), and every 60 s a map of the host's addresses
//! (`crate::memmap`) splits "the rest" further.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

const MIB: u64 = 1 << 20;

/// Whether the census is asked for, read once.
pub(crate) fn on() -> bool {
    level() > 0
}

/// The census's level (`VICTORY_MEM_CENSUS`): 0 off; 1 its lines; 2 also
/// "the rest" split ([`rest_line`], `crate::allocount`, `crate::memmap`).
pub(crate) fn level() -> u8 {
    static LEVEL: OnceLock<u8> = OnceLock::new();
    *LEVEL.get_or_init(|| {
        let level = level_of(std::env::var("VICTORY_MEM_CENSUS").ok().as_deref());
        if level > 0 {
            tracing::info!(
                "memory census (VICTORY_MEM_CENSUS={level}): every 10 s a line of what holds the working set, MB now and since the \
                 first line{}",
                if level >= 2 {
                    ", and one of our own allocations (counted at the allocator) by size and by where they were made; every 60 s a \
                     map of the host's addresses"
                } else {
                    ""
                }
            );
        }
        level
    })
}

/// [`level`] for a value of the switch: unset or `0` off; `2` and more 2
/// (as the allocator reads it, `crate::allocount`); anything else 1.
fn level_of(value: Option<&str>) -> u8 {
    match value.map(str::trim) {
        None | Some("0") => 0,
        Some(v) => match v.parse::<u64>() {
            Ok(n) if n >= 2 => 2,
            _ => 1,
        },
    }
}

// The title's texture level pool, from `victory_hle`'s streaming probe.

static TITLE_TEXTURE_POOL: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The title's texture level pool holds `used` bytes of levels, of at most
/// `limit` (`victory_hle`'s streaming probe, 20 looks a second).
pub fn title_texture_pool(used: u64, limit: u64) {
    TITLE_TEXTURE_POOL[0].store(used, Relaxed);
    TITLE_TEXTURE_POOL[1].store(limit, Relaxed);
}

// The title's heaps (its own reservations), from `victory_hle`'s `xmem`.

/// The title's reservations of its own memory (not the page pool's views),
/// kept with the census on only, at most [`HEAPS_MOST`]. A range freed and
/// reserved again stands twice: [`merged`] joins them.
static TITLE_HEAPS: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());
const HEAPS_MOST: usize = 4096;

/// The title reserved `[at, at + len)` of its own memory
/// (`XMemVirtualAlloc`, not a placeholder for the page pool's views).
pub fn title_memory_heap(at: usize, len: usize) {
    if !on() || at == 0 || len == 0 {
        return;
    }
    let mut heaps = TITLE_HEAPS.lock().unwrap_or_else(|e| e.into_inner());
    if heaps.len() < HEAPS_MOST {
        heaps.push((at, at + len));
    }
}

/// `ranges` (start, end) in order, those that overlap or touch joined, with
/// `[cut.0, cut.1)` taken out of them.
fn merged(mut ranges: Vec<(usize, usize)>, cut: Option<(usize, usize)>) -> Vec<(usize, usize)> {
    ranges.retain(|r| r.0 < r.1);
    ranges.sort_unstable();
    let mut joined: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (a, b) in ranges {
        match joined.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => joined.push((a, b)),
        }
    }
    let Some((x, y)) = cut else {
        return joined;
    };
    let mut out = Vec::with_capacity(joined.len() + 1);
    for (a, b) in joined {
        if b <= x || y <= a {
            out.push((a, b));
            continue;
        }
        if a < x {
            out.push((a, x));
        }
        if y < b {
            out.push((y, b));
        }
    }
    out
}

// Windows outside buffers, by what holds them and how long ago they were
// asked for.

/// What holds a window ([`crate::shadow::window_holders`]).
const HOLDERS: usize = 3;
const HOLDER_NAMES: [&str; HOLDERS] = [
    "the table alone (the idle sweep lets these go)",
    "a list, flight, pass or thread",
    "a descriptor slot or a view cache (no sweep lets these go)",
];
const HOLDER_SHORT: [&str; HOLDERS] = ["the table alone", "a list, flight, pass or thread", "a descriptor slot or a view cache"];
/// Since last asked for: under 2 s, 2 to 10 s, 10 to 60 s, over 60 s.
const AGES: usize = 4;

/// The age bucket of a window last asked for at the moment `used`, at the
/// moment `now` ([`crate::host::moment`]: the frame in the high 32 bits,
/// tenths of a second in the low).
fn age_bucket(now: u64, used: u64) -> usize {
    let tenths = (now & 0xffff_ffff).saturating_sub(used & 0xffff_ffff);
    match tenths {
        0..20 => 0,
        20..100 => 1,
        100..600 => 2,
        _ => 3,
    }
}

/// Windows by holder and age: count and bytes each.
type ByAge<const N: usize> = [[[u64; 2]; N]; HOLDERS];

/// The windows (holder, last asked for, bytes, bytes ever copied, last
/// refreshed with bytes copied or 0) by holder and age since last asked
/// for, and by holder and age since last refreshed with bytes copied (the
/// last of them: never); and the bytes ever copied in all.
fn windows_by(windows: &[(u8, u64, u64, u64, u64)], now: u64) -> (ByAge<AGES>, ByAge<{ AGES + 1 }>, u64) {
    let mut by = [[[0u64; 2]; AGES]; HOLDERS];
    let mut by_refresh = [[[0u64; 2]; AGES + 1]; HOLDERS];
    let mut copied = 0;
    for &(holder, used, len, ever, refreshed) in windows {
        let holder = usize::from(holder).min(HOLDERS - 1);
        let cell = &mut by[holder][age_bucket(now, used)];
        cell[0] += 1;
        cell[1] += len;
        let cell = &mut by_refresh[holder][if refreshed == 0 { AGES } else { age_bucket(now, refreshed) }];
        cell[0] += 1;
        cell[1] += len;
        copied += ever;
    }
    (by, by_refresh, copied)
}

// The parts' first values, for the deltas.

/// The first value of each part, by name, in the order first seen.
#[derive(Default)]
struct Firsts(Vec<(&'static str, u64)>);

impl Firsts {
    /// `now` of the part `name`, and how far it moved since its first value
    /// (which `now` is, the first time).
    fn note(&mut self, name: &'static str, now: u64) -> i64 {
        let first = match self.0.iter().find(|(n, _)| *n == name) {
            Some(&(_, first)) => first,
            None => {
                self.0.push((name, now));
                now
            }
        };
        now as i64 - first as i64
    }
}

/// "name N (+D)" in MB.
fn part(firsts: &mut Firsts, name: &'static str, bytes: u64) -> String {
    let delta = firsts.note(name, bytes);
    format!("{name} {} ({:+})", bytes / MIB, delta / MIB as i64)
}

// What Windows says.

/// The process's working set, its private part, the shared commit and the
/// private commit, in bytes; and the PC's physical memory available.
fn process() -> Option<[u64; 5]> {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX2};
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS_EX2 { cb: size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32, ..Default::default() };
    // SAFETY: our own process and a sized structure the call knows by its
    // size (it starts as `PROCESS_MEMORY_COUNTERS`).
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut c).cast::<PROCESS_MEMORY_COUNTERS>(), c.cb) } != 0;
    if !ok {
        return None;
    }
    // SAFETY: plain data the call fills in.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: a sized structure.
    let available = if unsafe { GlobalMemoryStatusEx(&mut m) } != 0 { m.ullAvailPhys } else { 0 };
    Some([c.WorkingSetSize as u64, c.PrivateWorkingSetSize as u64, c.SharedCommitUsage, c.PrivateUsage as u64, available])
}

/// The bytes of `[from, to)` committed, from `VirtualQuery` (a region per
/// stretch of one state: few in a heap committed whole).
fn committed(from: usize, to: usize) -> u64 {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, VirtualQuery};
    let mut at = from;
    let mut bytes = 0u64;
    while at < to {
        // SAFETY: plain data filled in by the query.
        let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        if unsafe { VirtualQuery(at as *const _, &mut m, size_of_val(&m)) } == 0 {
            break;
        }
        let end = (m.BaseAddress as usize).saturating_add(m.RegionSize).min(to);
        if end <= at {
            break;
        }
        if m.State == MEM_COMMIT {
            bytes += (end - at) as u64;
        }
        at = end;
    }
    bytes
}

/// Pages of 4 KiB: one in [`STEP`] of the write-combined heap is asked
/// about, one in [`HEAPS_STEP`] of the title's other heaps.
const PAGE: usize = 4096;
const STEP: usize = 64;
const HEAPS_STEP: usize = 128;

/// The pages asked about in `[from, to)`: one in `step`, the `turn`-th of
/// each group.
fn sampled(from: usize, to: usize, turn: usize, step: usize) -> impl Iterator<Item = usize> {
    let first = from.next_multiple_of(PAGE) + (turn % step) * PAGE;
    (first..to).step_by(step * PAGE)
}

/// Of the pages asked about, how many are in the working set, and how many
/// were asked about (`QueryWorkingSetEx`, 4,096 at a time).
fn resident(pages: impl Iterator<Item = usize>) -> (u64, u64) {
    use windows_sys::Win32::System::ProcessStatus::K32QueryWorkingSetEx;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut asked: Vec<[usize; 2]> = Vec::with_capacity(4096);
    let (mut there, mut all) = (0u64, 0u64);
    let mut ask = |asked: &mut Vec<[usize; 2]>| {
        // SAFETY: our own process; `asked` holds that many entries of two
        // words each, as the call fills them in.
        let ok = unsafe { K32QueryWorkingSetEx(GetCurrentProcess(), asked.as_mut_ptr().cast(), (asked.len() * 16) as u32) } != 0;
        if ok {
            all += asked.len() as u64;
            // Bit 0 of the answer: the page is in the working set.
            there += asked.iter().filter(|a| a[1] & 1 != 0).count() as u64;
        }
        asked.clear();
    };
    for page in pages {
        asked.push([page, 0]);
        if asked.len() == 4096 {
            ask(&mut asked);
        }
    }
    if !asked.is_empty() {
        ask(&mut asked);
    }
    (there, all)
}

/// The bytes of `len` a sample of `there` in `all` pages stands for.
fn estimate(there: u64, all: u64, len: u64) -> u64 {
    if all == 0 {
        return 0;
    }
    (u128::from(len) * u128::from(there) / u128::from(all)) as u64
}

/// The title's write-combined heap allocator object (image offset) and its
/// fields: the heap's size, the bytes handed out.
const ALLOCATOR: usize = 0x71c_2808;
const ALLOCATOR_SIZE: usize = 48;
const ALLOCATOR_OUT: usize = 88;

/// The bytes the allocator has handed out, where its object says the
/// heap's size `len`.
fn handed_out(len: u64) -> Option<u64> {
    let base = crate::heapcensus::title_base()?;
    if !crate::heapcensus::build_known() {
        return None;
    }
    let object = base + ALLOCATOR;
    let size = crate::heapcensus::peek(object + ALLOCATOR_SIZE, 8)?;
    (size == len).then(|| crate::heapcensus::peek(object + ALLOCATOR_OUT, 8)).flatten()
}

/// The parts subtracted from the working set for "other": the heap's pages
/// in it, the shareable part, and what we hold in the PC's memory.
fn other(working: u64, heap_resident: u64, shareable: u64, ours: &[u64]) -> u64 {
    ours.iter().fold(working.saturating_sub(heap_resident).saturating_sub(shareable), |left, &o| left.saturating_sub(o))
}

/// The line, once in about 10 s (the meter's thread, each second).
pub(crate) fn log() {
    if !on() {
        return;
    }
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(10)) {
            return;
        }
        *last = Some(std::time::Instant::now());
    }
    static TURN: AtomicU64 = AtomicU64::new(0);
    let began = std::time::Instant::now();
    let Some([working, private_ws, shared_commit, private_commit, available]) = process() else {
        return;
    };
    let shareable = working.saturating_sub(private_ws);
    // The heap.
    let heap = crate::heapcensus::wc_heap().map(|(from, to)| {
        let turn = TURN.fetch_add(1, Relaxed) as usize;
        let (there, all) = resident(sampled(from, to, turn, STEP));
        let len = (to - from) as u64;
        (len, committed(from, to), estimate(there, all, len), all, handed_out(len))
    });
    let heap_ms = began.elapsed().as_secs_f64() * 1000.0;
    // Ours.
    let copies = crate::shadow::memory();
    let staged = crate::texture::memory();
    let blocks = crate::pool::memory();
    let alive: Vec<u64> = crate::host::ALIVE.iter().map(|a| a.load(Relaxed)).collect();
    let kept = crate::pipeline::kept();
    let host_textures = crate::resource::HOST_TEXTURES[1].load(Relaxed);
    let card = crate::host::host().and_then(|h| h.video_memory()).unwrap_or_default();
    let [pool_used, pool_limit] = [0, 1].map(|i| TITLE_TEXTURE_POOL[i].load(Relaxed));
    // (Staging buffers may lie in the staging blocks: counted once, the
    // larger.)
    let staging = staged[1].max(blocks[1] * MIB);
    let lists = alive[2] + alive[7];
    let shaders = kept[1] + kept[3];
    let ours = [copies[1], copies[5], staging, lists, shaders, kept[4]];
    let heap_resident = heap.map_or(0, |h| h.2);
    let rest = other(working, heap_resident, shareable, &ours);
    let mut firsts = FIRSTS.lock().unwrap_or_else(|e| e.into_inner());
    let f = firsts.get_or_insert_with(Firsts::default);
    let heap_text = match heap {
        Some((len, committed, there, all, out)) => format!(
            "{}, {}, {}, allocator {} (size {} MB; {all} pages sampled, 1 in {STEP})",
            part(f, "write-combined heap in the working set", there),
            part(f, "committed", committed),
            part(f, "not in the working set", committed.saturating_sub(there)),
            match out {
                Some(out) => part(f, "handed out", out),
                None => "handed out not read (another build, or its object does not say the heap's size)".to_string(),
            },
            len / MIB,
        ),
        None => "write-combined heap NOT SEEN (no call of XMemVirtualAlloc with its arguments)".to_string(),
    };
    tracing::info!(
        target: "victory_gpu::wccensus",
        "memory census (VICTORY_MEM_CENSUS), MB now (since the first line): {}, {}, {}, {}, {}; the PC has {} MB available. \
         {heap_text}. Held by our counts: {}, of them {}; {}; {}, {}, {}; {}, {}; {}, {}; {} (the card's memory). The title's \
         texture level pool by its counter: {} of {} MB (inside the title's memory). The card: {}, {}. {} (the working set less \
         the heap's pages in it, the shareable part and what we hold in the PC's memory: the title's other heaps, our other \
         allocations, the driver's). The census took {:.1} ms ({heap_ms:.1} ms the heap)",
        part(f, "working set", working),
        part(f, "private", private_ws),
        part(f, "shareable (page pool, sections, files, programs)", shareable),
        part(f, "shared commit", shared_commit),
        part(f, "private commit", private_commit),
        available / MIB,
        part(f, "host copies of title memory", copies[1]),
        part(f, "windows outside buffers", copies[3]),
        part(f, "snapshot buffers kept", copies[5]),
        part(f, "staging of textures", staged[1]),
        part(f, "staging blocks", blocks[1] * MIB),
        part(f, "texture blocks", blocks[0] * MIB),
        part(f, "list scratch", alive[2]),
        part(f, "list other uploads", alive[7]),
        part(f, "shader containers and translations", shaders),
        part(f, "pipeline library file", kept[4]),
        part(f, "host textures", host_textures),
        pool_used / MIB,
        pool_limit / MIB,
        part(f, "own memory in use", card[1]),
        part(f, "PC memory in use", card[3]),
        part(f, "other", rest),
        began.elapsed().as_secs_f64() * 1000.0,
    );
    let (left, command) = more_line(f, rest, TURN.load(Relaxed) as usize);
    if level() >= 2 {
        // (For the map's line.)
        crate::memmap::CENSUS[0].store(left, Relaxed);
        crate::memmap::CENSUS[1].store(ours.iter().sum(), Relaxed);
        crate::memmap::CENSUS[2].store(command, Relaxed);
        start_rest();
    }
}

/// The parts' first values (all lines).
static FIRSTS: Mutex<Option<Firsts>> = Mutex::new(None);

/// With `VICTORY_MEM_CENSUS=2`, a thread of the census's own (so that
/// naming places, which loads the program's symbols the first time, and the
/// map hold up nothing else): [`rest_line`] every 10 s; the map, the heaps
/// but the default one and the shared buffers by allocation
/// (`crate::memmap`) every 60 s, the first of each at once; the default
/// heap once, late in the run (`crate::memmap::default_heap_at`).
fn start_rest() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new().name("memory census".into()).spawn(|| {
            let mut last = None;
            let mut default_heap_asked = false;
            for turn in 0u64..=u64::MAX {
                rest_line(&mut last);
                if turn % 6 == 0 {
                    crate::memmap::run();
                    crate::memmap::heaps_line();
                    crate::memmap::shared_line();
                }
                let seconds = crate::memmap::process_seconds();
                if !default_heap_asked && seconds >= crate::memmap::default_heap_at() {
                    default_heap_asked = true;
                    crate::memmap::default_heap_line(seconds);
                }
                std::thread::sleep(std::time::Duration::from_secs(10));
            }
        });
    });
}

/// Calls to the system a second for our allocator's direct blocks under 1
/// MiB (`VICTORY_BIG_KB`), from its counts now and at the last line:
/// blocks taken from the kept ones, made (one `VirtualAlloc` each), kept,
/// given back (one `VirtualFree` each).
fn medium_rates(now: [u64; 4], last: Option<(std::time::Instant, [u64; 4])>, at: std::time::Instant) -> [f64; 4] {
    let Some((then, before)) = last else { return [0.0; 4] };
    let seconds = at.duration_since(then).as_secs_f64().max(0.001);
    std::array::from_fn(|i| now[i].saturating_sub(before[i]) as f64 / seconds)
}

/// The third line, with `VICTORY_MEM_CENSUS=2`: our own allocations by size
/// and the big ones by where they were made (`crate::allocount`).
fn rest_line(last: &mut Option<(std::time::Instant, [u64; 4])>) {
    let began = std::time::Instant::now();
    let live = crate::allocount::live();
    let small = crate::allocount::CLASSES - crate::allocount::BANDS.len();
    let sum = |classes: &[[u64; 2]]| classes.iter().fold([0u64; 2], |a, c| [a[0].wrapping_add(c[0]), a[1].wrapping_add(c[1])]);
    let under = sum(&live[..small]);
    let all = sum(&live);
    // The classes under 4 KiB with the most bytes.
    let mut top: Vec<(usize, [u64; 2])> = live[..small].iter().copied().enumerate().collect();
    top.sort_unstable_by(|a, b| b.1[0].cmp(&a.1[0]));
    let top: Vec<String> = top
        .iter()
        .take(6)
        .map(|&(c, [bytes, blocks])| format!("to {} B {} MB ({blocks})", crate::allocount::class_top(c), bytes / MIB))
        .collect();
    let bands: Vec<String> = crate::allocount::BANDS
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let [bytes, blocks] = live[small + i];
            format!("{name} {} MB ({blocks})", bytes / MIB)
        })
        .collect();
    let (kept_blocks, kept_bytes, kept_most, _, _) = crate::bigalloc::kept_now();
    let [kept_medium, kept_big] = crate::bigalloc::kept_split();
    let medium = crate::bigalloc::MEDIUM_COUNTS.each_ref().map(|c| c.load(Relaxed));
    let rates = medium_rates(medium, *last, began);
    *last = Some((began, medium));
    let direct = crate::allocount::direct_live();
    let places = crate::allocount::places(20, || process().map_or(0, |p| p[3]));
    let named: Vec<String> = places
        .named
        .iter()
        .map(|(name, live, blocks, made)| format!("{name}: {} MB ({blocks}; made {made})", live / MIB))
        .collect();
    let naming = match places.first_naming {
        Some((ms, bytes)) => format!(
            " Naming the places the first time took {ms:.0} ms and {} MB of private commit (dbghelp and the program's symbols: \
             in the rest from now on).",
            bytes / MIB as i64
        ),
        None => String::new(),
    };
    // (Taken only now: the census's main line waits for it.)
    let mut firsts = FIRSTS.lock().unwrap_or_else(|e| e.into_inner());
    let f = firsts.get_or_insert_with(Firsts::default);
    tracing::info!(
        target: "victory_gpu::wccensus",
        "memory census, rest (VICTORY_MEM_CENSUS=2), our own allocations alive by our allocator's count, MB now (since the first \
         line) (blocks): {} ({}), of them under 4 KiB {} ({}; the classes with most bytes: {}); {}. Blocks our allocator keeps \
         after their release {} MB ({kept_blocks}; under 1 MiB {} MB, 1 MiB and more {} MB) of at most {} MB each. Asked of the \
         system directly (from {} KiB, VICTORY_BIG_KB): {} MB alive ({}). Under 1 MiB a second since the last line: {:.0} taken \
         from the kept ones, {:.0} made, {:.0} kept, {:.0} given back (made {}, given back {} since the start). Direct blocks the system would not make \
         at the first ask {} (kept blocks given back for them {}), at the second either {}. Blocks of 64 \
         KiB and more alive by where they were made, the {} with most bytes of {}, MB (blocks alive; made since the start): {}; {} blocks noted, {} places, {} blocks not \
         noted for want of room. The line took {:.1} ms.{naming}",
        part(f, "our allocations", all[0]),
        all[1],
        part(f, "under 4 KiB", under[0]),
        under[1],
        top.join(", "),
        bands.join(", "),
        kept_bytes / MIB as usize,
        kept_medium / MIB as usize,
        kept_big / MIB as usize,
        kept_most / MIB as usize,
        crate::bigalloc::threshold() >> 10,
        direct[0] / MIB,
        direct[1],
        rates[0],
        rates[1],
        rates[2],
        rates[3],
        medium[1],
        medium[3],
        crate::bigalloc::MAKE_FAILED[0].load(Relaxed),
        crate::bigalloc::MAKE_FAILED[1].load(Relaxed),
        crate::bigalloc::MAKE_FAILED[2].load(Relaxed),
        named.len(),
        places.places,
        named.join("; "),
        places.noted,
        places.sites,
        places.unplaced,
        began.elapsed().as_secs_f64() * 1000.0,
    );
}

/// The second line: "other" split further, the windows by what holds them
/// and how long ago they were asked for, the blocks of textures and what
/// `VICTORY_TEXTURE_SPARE_MB` did, the blocks of staging buffers and what
/// `VICTORY_STAGING_DRAIN` did. Returns "the rest" and the command
/// allocators' bytes.
fn more_line(f: &mut Firsts, rest: u64, turn: usize) -> (u64, u64) {
    let began = std::time::Instant::now();
    // The title's other heaps (the write-combined heap taken out).
    let ranges = merged(TITLE_HEAPS.lock().unwrap_or_else(|e| e.into_inner()).clone(), crate::heapcensus::wc_heap());
    let (mut heaps_there, mut heaps_committed, mut heaps_reserved) = (0u64, 0u64, 0u64);
    for &(from, to) in &ranges {
        let (there, all) = resident(sampled(from, to, turn, HEAPS_STEP));
        heaps_there += estimate(there, all, (to - from) as u64);
        heaps_committed += committed(from, to);
        heaps_reserved += (to - from) as u64;
    }
    let heaps_ms = began.elapsed().as_secs_f64() * 1000.0;
    // Command allocators: at least 1 MB each (`crate::copystat`'s
    // `COMMAND_CHUNK`).
    let allocators = crate::host::list_allocators()
        + crate::host::OWN_PRELUDES.load(Relaxed)
        + crate::host::preludes::counts()[2];
    let command = allocators * MIB;
    let left = rest.saturating_sub(heaps_there).saturating_sub(command);
    // Windows.
    let (by, by_refresh, copied) = windows_by(&crate::shadow::window_holders(), crate::host::moment());
    let window_bytes: u64 = by.iter().flatten().map(|c| c[1]).sum();
    let cells = |row: &[[u64; 2]]| row.iter().map(|c| format!("{} ({})", c[1] / MIB, c[0])).collect::<Vec<String>>().join(" / ");
    let holders: Vec<String> = (0..HOLDERS).map(|h| format!("{} {}", HOLDER_NAMES[h], cells(&by[h]))).collect();
    let refreshed: Vec<String> = (0..HOLDERS).map(|h| format!("{} {}", HOLDER_SHORT[h], cells(&by_refresh[h]))).collect();
    // Blocks of staging buffers (the PC's memory) and the drain.
    let (drain, s) = crate::pool::staging_usage();
    let made: [u64; 3] = std::array::from_fn(|i| crate::pool::STAGING_MADE[i].load(Relaxed));
    let drained: [u64; 3] = std::array::from_fn(|i| crate::pool::STAGING_DRAIN[i].load(Relaxed));
    let drain_text = if drain {
        format!(
            "VICTORY_STAGING_DRAIN=1: takes that passed over a block under a quarter full {}, such blocks drained to empty {}, \
             takes one took for want of another {}",
            drained[0], drained[1], drained[2]
        )
    } else {
        "VICTORY_STAGING_DRAIN unset".to_string()
    };
    let gone = crate::shadow::windows_let_go();
    // Blocks of textures.
    let u = crate::pool::usage();
    let cap = crate::pool::spare_cap();
    let capped: [u64; 5] = std::array::from_fn(|i| crate::pool::SPARE_CAPPED[i].load(Relaxed));
    let cap_text = match cap {
        Some(cap) => format!(
            "VICTORY_TEXTURE_SPARE_MB={}: blocks let go while on {} ({} MB), blocks made while on {} in {:.1} ms (longest {:.1} ms)",
            cap / MIB,
            capped[0],
            capped[1] / MIB,
            capped[2],
            capped[3] as f64 / 1000.0,
            capped[4] as f64 / 1000.0
        ),
        None => "VICTORY_TEXTURE_SPARE_MB unset".to_string(),
    };
    tracing::info!(
        target: "victory_gpu::wccensus",
        "memory census, more (VICTORY_MEM_CENSUS), MB now (since the first line): other split: {} of {} reserved ({} sampled \
         1 in {HEAPS_STEP}, {heaps_ms:.1} ms), {} ({allocators} allocators, at least 1 MB each), {} (our own allocations, the \
         driver's, the title's sections are not here). Windows outside buffers, {} MB in all, by what holds them, MB (windows) \
         last asked for under 2 s / 2-10 s / 10-60 s / over 60 s ago: {}; by the last ask that copied bytes into them from \
         title memory (our heap pass's looks at every slot copy nothing new), under 2 s / 2-10 s / 10-60 s / over 60 s ago / \
         never: {}; of their bytes ever copied from title memory {} MB; let go since the start {} ({} MB), by the idle rule {}, \
         asked for again {} in {:.1} ms (longest {:.1} ms). Blocks of textures (the card's own memory, \
         D3D12_HEAP_TYPE_DEFAULT, not the PC's): {}, of them live textures {} MB, resting {} MB, holes {} MB, {}; blocks let go \
         since the start {}; {cap_text}. Blocks of staging buffers (the PC's memory): {} in {} blocks, live pieces {} MB, \
         resting {} MB, holes {} MB; blocks made since the start {} in {:.1} ms (longest {:.1} ms), let go {}; {drain_text}",
        part(f, "the title's other heaps in the working set", heaps_there),
        part(f, "their commit", heaps_committed),
        heaps_reserved / MIB,
        part(f, "command allocators", command),
        part(f, "the rest", left),
        window_bytes / MIB,
        holders.join("; "),
        refreshed.join("; "),
        copied / MIB,
        gone[0],
        gone[1] / MIB,
        gone[2],
        gone[3],
        gone[4] as f64 / 1000.0,
        gone[5] as f64 / 1000.0,
        part(f, "texture blocks", u.bytes()),
        u.live / MIB,
        u.resting / MIB,
        u.holes / MIB,
        part(f, "empty blocks", u.empty_bytes()),
        u.released,
        part(f, "their bytes", s.bytes()),
        s.blocks,
        s.live / MIB,
        s.resting / MIB,
        s.holes / MIB,
        made[0],
        made[1] as f64 / 1000.0,
        made[2] as f64 / 1000.0,
        s.released,
    );
    (left, command)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Calls a second are the counts' growth over the seconds between lines;
    /// nothing on the first line.
    #[test]
    fn medium_rates_are_per_second_since_the_last_line() {
        let then = std::time::Instant::now();
        let at = then + std::time::Duration::from_secs(10);
        assert_eq!(medium_rates([5, 6, 7, 8], None, at), [0.0; 4]);
        assert_eq!(medium_rates([100, 400, 300, 120], Some((then, [0, 100, 0, 20])), at), [10.0, 30.0, 30.0, 10.0]);
    }

    /// A part's delta is from its first value, which the first note keeps.
    #[test]
    fn deltas_are_from_the_first_line() {
        let mut f = Firsts::default();
        assert_eq!(f.note("a", 10), 0);
        assert_eq!(f.note("b", 5), 0);
        assert_eq!(f.note("a", 25), 15);
        assert_eq!(f.note("a", 4), -6);
        assert_eq!(f.note("b", 5), 0);
        assert_eq!(part(&mut f, "c", 3 * MIB), "c 3 (+0)");
        assert_eq!(part(&mut f, "c", MIB), "c 1 (-2)");
        assert_eq!(part(&mut f, "c", 7 * MIB), "c 7 (+4)");
    }

    /// One page in 64 is asked about, a different one each turn, inside the
    /// range.
    #[test]
    fn one_page_in_sixty_four_is_asked_about() {
        let pages: Vec<usize> = sampled(0x10_0000, 0x10_0000 + 256 * PAGE, 0, STEP).collect();
        assert_eq!(pages, vec![0x10_0000, 0x10_0000 + 64 * PAGE, 0x10_0000 + 128 * PAGE, 0x10_0000 + 192 * PAGE]);
        let pages: Vec<usize> = sampled(0x10_0000, 0x10_0000 + 256 * PAGE, 65, STEP).collect();
        assert_eq!(pages[0], 0x10_0000 + PAGE);
        assert_eq!(pages.len(), 4);
        assert!(sampled(0x10_0000, 0x10_0000 + PAGE, 3, STEP).next().is_none());
        assert_eq!(sampled(0x10_0000, 0x10_0000 + 256 * PAGE, 0, HEAPS_STEP).count(), 2);
    }

    #[test]
    fn a_sample_stands_for_its_share() {
        assert_eq!(estimate(1, 4, 2_199 * MIB), 2_199 * MIB / 4);
        assert_eq!(estimate(0, 0, 100), 0);
        assert_eq!(estimate(8, 8, 100), 100);
    }

    /// The title's reservations are joined, and the write-combined heap cut
    /// out of them (sampled apart).
    #[test]
    fn title_heaps_are_joined_and_the_heap_cut_out() {
        assert_eq!(merged(vec![(30, 40), (10, 20), (15, 25), (0, 0)], None), vec![(10, 25), (30, 40)]);
        assert_eq!(merged(vec![(10, 20), (20, 30)], None), vec![(10, 30)]);
        assert_eq!(merged(vec![(10, 50)], Some((20, 30))), vec![(10, 20), (30, 50)]);
        assert_eq!(merged(vec![(20, 30), (40, 50)], Some((20, 30))), vec![(40, 50)]);
        assert_eq!(merged(vec![(10, 25)], Some((20, 30))), vec![(10, 20)]);
    }

    /// Windows go by holder and by tenths of a second since last asked for.
    #[test]
    fn windows_are_counted_by_holder_and_age() {
        let now = (500u64 << 32) | 1_000;
        assert_eq!(age_bucket(now, (499 << 32) | 990), 0);
        assert_eq!(age_bucket(now, 980), 1);
        assert_eq!(age_bucket(now, 900), 2);
        assert_eq!(age_bucket(now, 400), 3);
        assert_eq!(age_bucket(now, 2_000), 0, "a moment after now counts as now");
        let windows = [(0u8, 995u64, 4 << 20, 1 << 20, 995u64), (2, 100, 4 << 20, 0, 0), (2, 120, 1 << 20, 4096, 950), (9, 300, 1, 0, 0)];
        let (by, by_refresh, copied) = windows_by(&windows, now);
        assert_eq!(by[0][0], [1, 4 << 20]);
        assert_eq!(by[2][3], [3, (5 << 20) + 1], "an unknown holder counts with the last");
        assert_eq!(copied, (1 << 20) + 4096);
        // By the last refresh with bytes copied: never is the last bucket.
        assert_eq!(by_refresh[0][0], [1, 4 << 20]);
        assert_eq!(by_refresh[2][1], [1, 1 << 20]);
        assert_eq!(by_refresh[2][AGES], [2, (4 << 20) + 1]);
    }

    #[test]
    fn the_level_is_one_or_two() {
        assert_eq!(level_of(None), 0);
        assert_eq!(level_of(Some("0")), 0);
        assert_eq!(level_of(Some("1")), 1);
        assert_eq!(level_of(Some("")), 1, "set is on, as for every switch");
        assert_eq!(level_of(Some("yes")), 1);
        assert_eq!(level_of(Some("2")), 2);
        assert_eq!(level_of(Some(" 3 ")), 2);
    }

    #[test]
    fn other_is_what_the_named_parts_leave() {
        assert_eq!(other(20_000, 1_000, 6_000, &[2_000, 500]), 10_500);
        assert_eq!(other(1_000, 2_000, 6_000, &[2_000]), 0);
    }
}
