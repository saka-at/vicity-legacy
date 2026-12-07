//! The memory census's map of our own address space (`VICTORY_MEM_CENSUS=2`;
//! nothing without it). `D:\victory-runs\research\flight-memory-fable-1206.md`,
//! 3.3 parts 1 and 2 (package P3, "the rest").
//!
//! Every 60 s, on the census's thread of its own, the host's addresses (from 1 TiB up:
//! the title's own memory lies below and the census samples it apart) are
//! walked with `VirtualQuery`, and one page in each 64 KiB of what is
//! committed is asked about (`QueryWorkingSetEx`), as the diagnostics
//! builds' memory map does (`crate::copystat`'s `log_memory_map`, which also
//! walks the title's memory: a query of its 6.2 GB page pool held other
//! threads' memory calls for 89 ms). The kinds: the process heaps'
//! segments, allocations of 4 MiB (windows of title memory and others),
//! write-combined ones (buffers the card reads), our own allocator's direct
//! blocks (`crate::bigalloc`'s, 1 MiB and more or from `VICTORY_BIG_KB`, alive
//! or kept, by their addresses in `crate::allocount`'s table), others'
//! private allocations of 1 MB and more (the graphics runtime's, the
//! driver's, thread stacks) grouped by size, private allocations under 1 MB,
//! files, programs.
//!
//! Beside it, once a minute: `HeapSummary` of every heap but the default
//! one ([`heaps_line`]: only those with the low-fragmentation front end, so
//! with a lock of their own, unless `VICTORY_MEM_CENSUS_HEAPS=all`; `0`:
//! none; a heap that once took over 5 ms is not asked again), and the
//! buffers shared with the card by the size of the allocation each lies in
//! ([`shared_line`]). The default heap is asked once, late in the run
//! ([`default_heap_line`]): its summary took over 5 ms.
//!
//! The line ("memory census, map (VICTORY_MEM_CENSUS=2) ...") splits the
//! private bytes in the working set at host addresses, less what the
//! census's lines already name, into parts that add up to the census's
//! "the rest" as the map sees it, beside the census's own.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

const MIB: u64 = 1 << 20;
/// The title's memory lies below this.
const HOST: usize = 1 << 40;
/// One page asked about stands for this much.
const STEP: usize = 64 << 10;

const KINDS: [&str; 8] = [
    "process heap segments",
    "allocations of 4 MiB (windows of title memory, others)",
    "write-combined (buffers the card reads)",
    "our allocator's direct blocks (alive and kept)",
    "others' private allocations of 1 MB and more (the graphics runtime's, the driver's, thread stacks)",
    "private allocations under 1 MB",
    "files and other mappings",
    "programs and libraries",
];
const HEAP: usize = 0;
const FOUR: usize = 1;
const WRITE_COMBINED: usize = 2;
const OURS: usize = 3;
const OTHERS: usize = 4;
const SMALL: usize = 5;
const FILES: usize = 6;
const PROGRAMS: usize = 7;

/// What the census's last line said, for the map's line: "the rest",
/// what we hold in the PC's memory by our counts, the command allocators'
/// bytes (`crate::wccensus`).
pub(crate) static CENSUS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// The kind of a region of `whole` bytes in all (its allocation's), of
/// `type_` and `protect`, its allocation at `base`.
fn kind_of(base: usize, whole: usize, type_: u32, protect: u32, heaps: &HashSet<usize>, ours: &HashSet<usize>) -> usize {
    use windows_sys::Win32::System::Memory::{MEM_IMAGE, MEM_MAPPED, PAGE_WRITECOMBINE};
    if type_ == MEM_IMAGE {
        PROGRAMS
    } else if type_ == MEM_MAPPED {
        FILES
    } else if heaps.contains(&base) || whole == 0xfd_0000 {
        HEAP
    } else if ours.contains(&base) {
        OURS
    } else if whole == 4 << 20 {
        FOUR
    } else if protect & PAGE_WRITECOMBINE != 0 {
        WRITE_COMBINED
    } else if whole >= 1 << 20 {
        OTHERS
    } else {
        SMALL
    }
}

/// The parts of "the rest" as the map sees it, in bytes (signed: our
/// counts may lie partly elsewhere): our blocks in the process heap, its
/// other bytes, our big blocks, others' big allocations, 4 MiB and
/// write-combined ones past what our counts name. They add up to the
/// private bytes in the working set less `named` (our counts and the
/// command allocators).
fn rest_parts(present: &[u64; 8], ours_small: u64, named: u64) -> [i64; 5] {
    let p = |k: usize| present[k] as i64;
    [
        ours_small as i64,
        p(HEAP) + p(SMALL) - ours_small as i64,
        p(OURS),
        p(OTHERS),
        p(FOUR) + p(WRITE_COMBINED) - named as i64,
    ]
}

/// The process's heaps.
fn process_heaps() -> Vec<usize> {
    use windows_sys::Win32::System::Memory::GetProcessHeaps;
    let mut handles = vec![std::ptr::null_mut(); 1024];
    // SAFETY: room for as many handles as said.
    let n = unsafe { GetProcessHeaps(handles.len() as u32, handles.as_mut_ptr()) } as usize;
    handles.truncate(n.min(1024));
    handles.into_iter().map(|h| h as usize).collect()
}

/// Which heaps `HeapSummary` is asked of (`VICTORY_MEM_CENSUS_HEAPS`): 0
/// none; 1 (unless set) every other heap that has the low-fragmentation
/// front end, once a minute, and the default heap once ([`default_heap_line`]);
/// 2 (`all`) every other heap whatever it is, and the default heap once.
fn heaps_asked() -> u8 {
    match std::env::var("VICTORY_MEM_CENSUS_HEAPS").as_deref().map(str::trim) {
        Ok("0") => 0,
        Ok("all") => 2,
        _ => 1,
    }
}

/// Heaps whose summary once took over [`SLOW_US`]: not asked again.
static SLOW: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());
const SLOW_US: u64 = 5_000;

/// `HeapSummary` of `heap`: committed, allocated, reserved; the
/// microseconds it took. It walks the heap under the heap's lock.
fn summary(heap: usize) -> Option<([u64; 3], u64)> {
    use windows_sys::Win32::System::Memory::{HEAP_SUMMARY, HeapSummary};
    let mut s = HEAP_SUMMARY { cb: size_of::<HEAP_SUMMARY>() as u32, cbAllocated: 0, cbCommitted: 0, cbReserved: 0, cbMaxReserve: 0 };
    let began = std::time::Instant::now();
    // SAFETY: one of the process's heaps and a sized structure.
    let ok = unsafe { HeapSummary(heap as *mut _, 0, &mut s) } != 0;
    let us = began.elapsed().as_micros() as u64;
    ok.then_some(([s.cbCommitted as u64, s.cbAllocated as u64, s.cbReserved as u64], us))
}

/// Whether a heap has the low-fragmentation front end, which a heap made
/// without its own lock (`HEAP_NO_SERIALIZE`) never has: a summary of such
/// a heap could race its owner, so only heaps with it are asked unless
/// `VICTORY_MEM_CENSUS_HEAPS=all`.
fn locked(heap: usize) -> bool {
    use windows_sys::Win32::System::Memory::{HeapCompatibilityInformation, HeapQueryInformation};
    let mut kind = 0u32;
    // SAFETY: one of the process's heaps and a value of the size given.
    let ok = unsafe { HeapQueryInformation(heap as *mut _, HeapCompatibilityInformation, (&raw mut kind).cast(), 4, std::ptr::null_mut()) } != 0;
    ok && kind == 2
}

/// A heap's numbers for the lines: committed, allocated, and committed less
/// allocated (its free space and the blocks' own headers).
fn heap_numbers(s: [u64; 3]) -> [u64; 3] {
    [s[0], s[1], s[0].saturating_sub(s[1])]
}

/// The process's default heap.
fn default_heap() -> usize {
    use windows_sys::Win32::System::Memory::GetProcessHeap;
    // SAFETY: a plain query.
    unsafe { GetProcessHeap() as usize }
}

/// Once a minute (the census's thread): one short line of every heap but
/// the default one.
pub(crate) fn heaps_line() {
    let asked = heaps_asked();
    if asked == 0 {
        return;
    }
    let began = std::time::Instant::now();
    let default = default_heap();
    let heaps = process_heaps();
    let slow: Vec<usize> = SLOW.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let (mut unlocked, mut skipped_slow, mut longest) = (0usize, 0usize, 0u64);
    let mut asked_heaps: Vec<[u64; 3]> = Vec::new();
    for &heap in heaps.iter().filter(|&&h| h != default) {
        if slow.contains(&heap) {
            skipped_slow += 1;
            continue;
        }
        if asked < 2 && !locked(heap) {
            unlocked += 1;
            continue;
        }
        let Some((s, us)) = summary(heap) else { continue };
        longest = longest.max(us);
        if us > SLOW_US {
            SLOW.lock().unwrap_or_else(|e| e.into_inner()).push(heap);
        }
        asked_heaps.push(heap_numbers(s));
    }
    asked_heaps.sort_unstable_by(|a, b| b[0].cmp(&a[0]));
    let sum = asked_heaps.iter().fold([0u64; 3], |a, s| [a[0] + s[0], a[1] + s[1], a[2] + s[2]]);
    let each: Vec<String> = asked_heaps.iter().take(12).map(|s| format!("{}/{}/{}", s[0] / MIB, s[1] / MIB, s[2] / MIB)).collect();
    tracing::info!(
        target: "victory_gpu::wccensus",
        "memory census, heaps (VICTORY_MEM_CENSUS=2): {} heaps but the default one asked, MB committed/allocated/free: {} \
         (largest first); in all {}/{}/{}; not asked: {unlocked} without the low-fragmentation front end (VICTORY_MEM_CENSUS_HEAPS=all \
         asks them), {skipped_slow} slow once; took {:.1} ms (longest {:.1} ms)",
        asked_heaps.len(),
        each.join(", "),
        sum[0] / MIB,
        sum[1] / MIB,
        sum[2] / MIB,
        began.elapsed().as_secs_f64() * 1000.0,
        longest as f64 / 1000.0,
    );
}

/// Seconds after the process began at which the default heap is asked
/// about, once (`VICTORY_MEM_CENSUS_DEFAULT_HEAP_S`, 380: near the end of the
/// 420 s flights; its summary walks some 4 GB under the heap's lock, which
/// every allocation of ours and the driver's waits for meanwhile, so it is
/// asked only once). Runs end by being stopped, so "at the end" is a time.
pub(crate) fn default_heap_at() -> u64 {
    static AT: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *AT.get_or_init(|| std::env::var("VICTORY_MEM_CENSUS_DEFAULT_HEAP_S").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(380))
}

/// Seconds since this process began.
pub(crate) fn process_seconds() -> u64 {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    let (mut created, mut ended, mut kernel, mut user, mut now) =
        (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    // SAFETY: our own process; room for the answers.
    unsafe {
        if GetProcessTimes(GetCurrentProcess(), &mut created, &mut ended, &mut kernel, &mut user) == 0 {
            return 0;
        }
        GetSystemTimeAsFileTime(&mut now);
    }
    ticks(now).saturating_sub(ticks(created)) / 10_000_000
}

/// Our own blocks in the process heap: those our allocator counts alive,
/// less those it asked of the system directly (`crate::bigalloc`).
fn ours_in_heap() -> u64 {
    let live: u64 = crate::allocount::live().iter().fold(0u64, |a, c| a.wrapping_add(c[0]));
    live.wrapping_sub(crate::allocount::direct_live()[0])
}

/// The share of the default heap's allocated bytes that is not ours: the
/// graphics runtime's and the driver's (and the heap's own headers).
fn others_share(allocated: u64, ours: u64) -> i64 {
    allocated as i64 - ours as i64
}

/// Once ([`default_heap_at`]): the default heap's line.
pub(crate) fn default_heap_line(seconds: u64) {
    if heaps_asked() == 0 {
        return;
    }
    let ours = ours_in_heap();
    let Some((s, us)) = summary(default_heap()) else {
        tracing::info!(target: "victory_gpu::wccensus", "memory census, the default heap: HeapSummary failed");
        return;
    };
    let [committed, allocated, free] = heap_numbers(s);
    tracing::info!(
        target: "victory_gpu::wccensus",
        "memory census, the default heap (VICTORY_MEM_CENSUS=2, once, {seconds} s after the start): committed {} MB, allocated {} MB, free \
         (committed less allocated) {} MB, reserved {} MB; our own blocks in it {} MB (our allocations less those asked of the \
         system directly, VICTORY_BIG_KB threshold {} KiB), so the graphics runtime's and the driver's (allocated less ours) {} \
         MB; HeapSummary took {:.1} ms",
        committed / MIB,
        allocated / MIB,
        free / MIB,
        s[2] / MIB,
        ours / MIB,
        crate::bigalloc::threshold() >> 10,
        others_share(allocated, ours) / MIB as i64,
        us as f64 / 1000.0,
    );
}

/// Once a minute (the census's thread): the buffers shared with the card
/// (`crate::ledger::note_mapped`) by maker and by the size of the
/// allocation each lies in (`VirtualQuery`): whether the 8 MB and 32 MB
/// allocations of the map are our windows and the driver's pool of small
/// shared buffers.
pub(crate) fn shared_line() {
    use windows_sys::Win32::System::Memory::{MEM_FREE, MEMORY_BASIC_INFORMATION, VirtualQuery};
    let began = std::time::Instant::now();
    let buffers = crate::ledger::mapped_now();
    let query = |at: usize| {
        // SAFETY: plain data filled in by the query.
        let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        (unsafe { VirtualQuery(at as *const _, &mut m, size_of_val(&m)) } != 0 && m.State != MEM_FREE).then_some(m)
    };
    // Each allocation's whole size: its regions from its start on.
    let mut sizes: HashMap<usize, usize> = HashMap::new();
    let mut whole = |base: usize| -> usize {
        *sizes.entry(base).or_insert_with(|| {
            let mut at = base;
            while let Some(m) = query(at).filter(|m| m.AllocationBase as usize == base) {
                at = (m.BaseAddress as usize).saturating_add(m.RegionSize);
            }
            at - base
        })
    };
    // (maker, allocation size) -> buffers, their bytes, allocations.
    let mut groups: HashMap<(String, usize), (u64, u64, HashSet<usize>)> = HashMap::new();
    let mut unmapped = 0u64;
    for (at, maker, bytes) in buffers.iter().cloned() {
        let Some(m) = query(at) else {
            unmapped += 1;
            continue;
        };
        let base = m.AllocationBase as usize;
        let g = groups.entry((maker, whole(base))).or_default();
        g.0 += 1;
        g.1 += bytes;
        g.2.insert(base);
    }
    let mut groups: Vec<((String, usize), (u64, u64, HashSet<usize>))> = groups.into_iter().collect();
    groups.sort_unstable_by_key(|g| std::cmp::Reverse(g.1.1));
    let text: Vec<String> = groups
        .iter()
        .take(16)
        .map(|((maker, size), (n, bytes, bases))| {
            format!("{maker}: {n} ({} MB) in {} allocations of {:.2} MB", bytes / MIB, bases.len(), *size as f64 / MIB as f64)
        })
        .collect();
    tracing::info!(
        target: "victory_gpu::wccensus",
        "memory census, shared buffers by the allocation they lie in (VICTORY_MEM_CENSUS=2): {} alive, the {} largest groups of \
         {}, buffers (MB): {}; not mapped any more {unmapped}; took {:.1} ms",
        buffers.len(),
        text.len(),
        groups.len(),
        text.join("; "),
        began.elapsed().as_secs_f64() * 1000.0,
    );
}

/// Asks which of the pages in `asked` are in the working set and adds the
/// bytes each stands for to its kind, and for others' big allocations to
/// their allocation.
fn in_memory(asked: &mut Vec<[usize; 2]>, stands: &mut Vec<(usize, usize, u64)>, present: &mut [u64; 8], by_base: &mut HashMap<usize, u64>) {
    use windows_sys::Win32::System::ProcessStatus::K32QueryWorkingSetEx;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: our own process; `asked` holds that many entries of two
    // words each, as the call fills them in.
    let ok = unsafe { K32QueryWorkingSetEx(GetCurrentProcess(), asked.as_mut_ptr().cast(), (asked.len() * 16) as u32) } != 0;
    if ok {
        for (a, &(kind, base, bytes)) in asked.iter().zip(stands.iter()) {
            // Bit 0 of the answer: the page is in the working set.
            if a[1] & 1 != 0 {
                present[kind] += bytes;
                if kind == OTHERS {
                    *by_base.entry(base).or_default() += bytes;
                }
            }
        }
    }
    asked.clear();
    stands.clear();
}

/// One walk and its line (the census's own thread, `crate::wccensus`).
pub(crate) fn run() {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_FREE, MEMORY_BASIC_INFORMATION, VirtualQuery};
    let began = std::time::Instant::now();
    let heaps = process_heaps();
    // Allocation, start, bytes, committed, type, protection.
    type Region = (usize, usize, usize, bool, u32, u32);
    let mut regions: Vec<Region> = Vec::new();
    let mut at = HOST;
    // (The longest query: one over a region of gigabytes holds other
    // threads' memory calls meanwhile.)
    let mut longest_query = std::time::Duration::ZERO;
    loop {
        // SAFETY: plain data filled in by the query.
        let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let asked = std::time::Instant::now();
        // SAFETY: a valid out pointer of the right size.
        let answered = unsafe { VirtualQuery(at as *const _, &mut m, size_of_val(&m)) } != 0;
        longest_query = longest_query.max(asked.elapsed());
        if !answered {
            break;
        }
        if m.State != MEM_FREE && m.AllocationBase as usize >= HOST {
            regions.push((m.AllocationBase as usize, m.BaseAddress as usize, m.RegionSize, m.State == MEM_COMMIT, m.Type, m.Protect));
        }
        let next = (m.BaseAddress as usize).saturating_add(m.RegionSize);
        if next <= at {
            break;
        }
        at = next;
    }
    let walk_ms = began.elapsed().as_secs_f64() * 1000.0;
    // Each allocation's whole size, reserved parts included.
    let mut whole: HashMap<usize, usize> = HashMap::new();
    for r in &regions {
        *whole.entry(r.0).or_default() += r.2;
    }
    // Ours: blocks our allocator made (alive, by its table) or keeps.
    // (From 64 KiB: `VICTORY_BIG_KB` lowers the threshold that far.)
    let bases: Vec<usize> = whole.iter().filter(|&(_, &size)| size >= 64 << 10).map(|(&base, _)| base).collect();
    let alive = crate::allocount::ours(&bases);
    let kept: HashSet<usize> = crate::bigalloc::kept_blocks().into_iter().collect();
    let ours: HashSet<usize> = bases.iter().zip(alive).filter(|&(b, alive)| alive || kept.contains(b)).map(|(&b, _)| b).collect();
    let heap_set: HashSet<usize> = heaps.iter().copied().collect();
    let kind = |r: &Region| kind_of(r.0, whole.get(&r.0).copied().unwrap_or(0), r.4, r.5, &heap_set, &ours);
    let sampled = std::time::Instant::now();
    let mut committed = [0u64; 8];
    let mut present = [0u64; 8];
    let mut by_base: HashMap<usize, u64> = HashMap::new();
    let mut committed_by_base: HashMap<usize, u64> = HashMap::new();
    let mut asked: Vec<[usize; 2]> = Vec::with_capacity(4096);
    let mut stands: Vec<(usize, usize, u64)> = Vec::with_capacity(4096);
    for r in regions.iter().filter(|r| r.3) {
        let k = kind(r);
        committed[k] += r.2 as u64;
        if k == OTHERS {
            *committed_by_base.entry(r.0).or_default() += r.2 as u64;
        }
        let mut offset = 0;
        while offset < r.2 {
            asked.push([r.1 + offset, 0]);
            stands.push((k, r.0, STEP.min(r.2 - offset) as u64));
            if asked.len() == 4096 {
                in_memory(&mut asked, &mut stands, &mut present, &mut by_base);
            }
            offset += STEP;
        }
    }
    if !asked.is_empty() {
        in_memory(&mut asked, &mut stands, &mut present, &mut by_base);
    }
    let sample_ms = sampled.elapsed().as_secs_f64() * 1000.0;
    // Others' big allocations by their whole size: count, committed, in
    // the working set.
    let mut groups: HashMap<usize, (u64, u64, u64)> = HashMap::new();
    for (base, &bytes) in &committed_by_base {
        let g = groups.entry(whole.get(base).copied().unwrap_or(0)).or_default();
        g.0 += 1;
        g.1 += bytes;
        g.2 += by_base.get(base).copied().unwrap_or(0);
    }
    let mut groups: Vec<(usize, (u64, u64, u64))> = groups.into_iter().collect();
    groups.sort_unstable_by(|a, b| b.1.2.cmp(&a.1.2).then(b.1.1.cmp(&a.1.1)));
    let biggest: Vec<String> = groups
        .iter()
        .take(16)
        .map(|&(size, (n, c, p))| format!("{n} of {:.2} MB: {} MB ({} MB)", size as f64 / MIB as f64, c / MIB, p / MIB))
        .collect();
    // "The rest" as the map sees it.
    let [rest, held, command] = [0, 1, 2].map(|i| CENSUS[i].load(Relaxed));
    let ours_small = ours_in_heap();
    let parts = rest_parts(&present, ours_small, held + command);
    let private: u64 = present[..FILES].iter().sum();
    let kinds: Vec<String> = (0..KINDS.len())
        .filter(|&k| committed[k] > 0)
        .map(|k| format!("{} {} ({})", KINDS[k], committed[k] / MIB, present[k] / MIB))
        .collect();
    let mb = |b: i64| b / MIB as i64;
    tracing::info!(
        target: "victory_gpu::wccensus",
        "memory census, map (VICTORY_MEM_CENSUS=2), host addresses from 1 TiB, committed MB (in the working set, one page in \
         each 64 KiB asked about): {}. Private in the working set {} MB, less what we hold by our counts {} MB and the command \
         allocators {} MB: {} MB, against the rest of the census's last line {} MB. Of it: our allocator's blocks in the \
         process heap (under the threshold, {} KiB) {} MB; the heaps' other bytes and private allocations under 1 MB (free space, the graphics \
         runtime's and the driver's blocks, stacks) {} MB; our direct blocks {} MB; others' private allocations of 1 \
         MB and more {} MB; allocations of 4 MiB and write-combined ones past what our counts name {} MB. Others' allocations \
         of 1 MB and more by size, the {} largest in the working set of {}, committed MB (in the working set): {}. \
         {} regions; the walk took {walk_ms:.0} ms (the longest query {:.2} ms), the sampling {sample_ms:.0} ms, all {:.0} ms",
        kinds.join("; "),
        private / MIB,
        held / MIB,
        command / MIB,
        mb(private as i64 - (held + command) as i64),
        rest / MIB,
        crate::bigalloc::threshold() >> 10,
        mb(parts[0]),
        mb(parts[1]),
        mb(parts[2]),
        mb(parts[3]),
        mb(parts[4]),
        biggest.len(),
        groups.len(),
        biggest.join("; "),
        regions.len(),
        longest_query.as_secs_f64() * 1000.0,
        began.elapsed().as_secs_f64() * 1000.0,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regions_go_by_kind() {
        use windows_sys::Win32::System::Memory::{MEM_IMAGE, MEM_MAPPED, MEM_PRIVATE, PAGE_READWRITE, PAGE_WRITECOMBINE};
        let heaps: HashSet<usize> = [0x100_0000_0000].into();
        let ours: HashSet<usize> = [0x200_0000_0000].into();
        let k = |base, whole, t, p| kind_of(base, whole, t, p, &heaps, &ours);
        assert_eq!(k(0x300_0000_0000, 1 << 20, MEM_IMAGE, PAGE_READWRITE), PROGRAMS);
        assert_eq!(k(0x300_0000_0000, 1 << 30, MEM_MAPPED, PAGE_READWRITE), FILES);
        assert_eq!(k(0x100_0000_0000, 1 << 20, MEM_PRIVATE, PAGE_READWRITE), HEAP);
        assert_eq!(k(0x300_0000_0000, 0xfd_0000, MEM_PRIVATE, PAGE_READWRITE), HEAP);
        assert_eq!(k(0x200_0000_0000, 4 << 20, MEM_PRIVATE, PAGE_READWRITE), OURS, "ours before the 4 MiB windows");
        assert_eq!(k(0x300_0000_0000, 4 << 20, MEM_PRIVATE, PAGE_READWRITE), FOUR);
        assert_eq!(k(0x300_0000_0000, 64 << 20, MEM_PRIVATE, PAGE_READWRITE | PAGE_WRITECOMBINE), WRITE_COMBINED);
        assert_eq!(k(0x300_0000_0000, 8 << 20, MEM_PRIVATE, PAGE_READWRITE), OTHERS);
        assert_eq!(k(0x300_0000_0000, 256 << 10, MEM_PRIVATE, PAGE_READWRITE), SMALL);
    }

    /// A heap's free space is committed less allocated; the others' share
    /// of the default heap is allocated less ours, and may go below nothing.
    #[test]
    fn heap_numbers_split_as_said() {
        assert_eq!(heap_numbers([4204 * MIB, 2400 * MIB, 8000 * MIB]), [4204 * MIB, 2400 * MIB, 1804 * MIB]);
        assert_eq!(heap_numbers([10, 12, 0])[2], 0);
        assert_eq!(others_share(3000, 2478), 522);
        assert_eq!(others_share(2000, 2478), -478);
    }

    /// The census's own process asks its own heaps: the default heap is one
    /// of them, and a summary of it answers.
    #[test]
    fn the_default_heap_is_among_the_heaps() {
        assert!(process_heaps().contains(&default_heap()));
        let (s, _) = summary(default_heap()).expect("a summary");
        assert!(s[0] >= s[1] && s[0] > 0);
        assert!(process_seconds() < 24 * 3600);
    }

    /// The parts add up to the private bytes in the working set less what
    /// the census names already.
    #[test]
    fn the_rest_parts_add_up() {
        let present = [3000, 900, 700, 400, 1200, 300, 5000, 800];
        let parts = rest_parts(&present, 1000, 1500);
        assert_eq!(parts, [1000, 2300, 400, 1200, 100]);
        let private: u64 = present[..FILES].iter().sum();
        assert_eq!(parts.iter().sum::<i64>(), private as i64 - 1500);
    }
}
