//! Hardware ray tracing (`VICTORY_HW_RT=1`): a BLAS request's inputs at the
//! title's call against what its preparation reads.
//!
//! The title's build call copies only the geometries' descriptions and
//! transforms ([`super::build_batched2`], [`super::rehydrate_batched2`]);
//! the vertex and index bytes are read when the request is prepared
//! ([`super::HwRtManager::execute_blas_batch`]), up to 73 frames later in a
//! streaming burst (64 builds and 4 ms a frame). By then the title may have
//! given those pages to something else: the geometry is given inactive (not
//! readable, bad format), a hole until the title asks for that structure
//! again, or, where the other bytes pass the checks, built from them
//! (`research/inactive-geometries-fable-1206.md`). Each part has its switch,
//! off by default, read once:
//!
//! - `VICTORY_HW_RT_MARKS=1` (E1): two 64-byte marks a geometry at the call
//!   (the start of its vertex bytes, of its index bytes), and at its
//!   preparation which of three a geometry given inactive is: its bytes
//!   gone or changed since the call, not readable already at the call, or
//!   unchanged since (bad from the start); and of those built, how many
//!   were built from bytes changed since the call.
//! - `VICTORY_HW_RT_HOLES=1` (C2, on with the marks too): the structures
//!   holding a geometry given inactive, and of them those the newest TLAS
//!   build names: the objects missing from the picture now.
//! - `VICTORY_HW_RT_COPY_INPUTS=1` (F2): a request deferred at its call has
//!   the inputs the CPU reads copied then (a quant24 vertex buffer with its
//!   header, a meshlet index buffer's headers, triangles and vertex
//!   indices); its preparation reads the copy. At most
//!   `VICTORY_HW_RT_COPY_MB` (256) held; past it a request reads late as
//!   before. Freed when the request is built or dropped.
//! - `VICTORY_HW_RT_DROP_CHANGED=1` (F1, takes the marks): a request that
//!   waited is not built from inputs whose marks changed since the call:
//!   the geometry is given inactive (a hole, not another object's
//!   triangles). Not for inputs read from a copy.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16_UINT;

use super::{
    Inactive, InputMark, MARK_BYTES, MOST_TITLE_READ, OwnedGeometry, TITLE_MESHLET_IFMT, TITLE_QUANT24_VFMT, aabb_span,
    format_bytes, mark_hash, pc_index_format, pc_vertex_format, read_live, read_meshlet_ib,
};

// ---------------------------------------------------------------------------
// Switches
// ---------------------------------------------------------------------------

/// `VICTORY_HW_RT_MARKS=1`: marks at the title's call, inactive geometries
/// and builds counted by them (E1).
pub(super) fn marks_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_HW_RT_MARKS"))
}

/// `VICTORY_HW_RT_DROP_CHANGED=1`: inputs changed since the call of a
/// request that waited are not built from (F1).
pub(super) fn drop_changed_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_HW_RT_DROP_CHANGED"))
}

/// Whether the marks are taken at the title's call ([`Asked::now`]).
pub(super) fn take_marks() -> bool {
    marks_on() || drop_changed_on()
}

/// `VICTORY_HW_RT_HOLES=1` (or the marks): structures with a hole (C2).
pub(super) fn holes_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_HW_RT_HOLES") || marks_on())
}

/// `VICTORY_HW_RT_COPY_INPUTS=1`: the inputs of a deferred request copied
/// at its call (F2).
pub(super) fn copy_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_HW_RT_COPY_INPUTS"))
}

/// The most bytes of copies held at once without `VICTORY_HW_RT_COPY_MB`.
const COPY_MB: u64 = 256;

/// `VICTORY_HW_RT_COPY_MB=<n>` (unset: [`COPY_MB`]): the most bytes of
/// copies held at once; past it a request reads late as before.
fn copy_limit() -> u64 {
    static N: OnceLock<u64> = OnceLock::new();
    *N.get_or_init(|| copy_limit_of(std::env::var("VICTORY_HW_RT_COPY_MB").ok().as_deref()))
}

/// [`copy_limit`]'s value. Pure, for testing.
fn copy_limit_of(value: Option<&str>) -> u64 {
    value.and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(COPY_MB).saturating_mul(1 << 20)
}

/// Says once what the switches come to, when any is on.
pub(super) fn note_switches() {
    if !(take_marks() || holes_on() || copy_on()) {
        return;
    }
    tracing::info!(
        marks = marks_on(),
        holes = holes_on(),
        copy_inputs = copy_on(),
        copy_mb = copy_limit() >> 20,
        drop_changed = drop_changed_on(),
        "hardware RT inputs at the title's call: VICTORY_HW_RT_MARKS, _HOLES, _COPY_INPUTS (_COPY_MB), _DROP_CHANGED"
    );
}

// ---------------------------------------------------------------------------
// E1: the marks at the call
// ---------------------------------------------------------------------------

/// What the start of a geometry's inputs held at the title's call: its
/// vertex bytes (a quant24 buffer from its header) and its index bytes (a
/// box geometry: its boxes, and no second); `None`: no such input.
pub(crate) type GeomMarks = [Option<InputMark>; 2];

/// A request's marks at the title's call ([`take_marks`]).
pub(crate) struct Asked {
    /// The frame of the call.
    frame: u64,
    /// Per geometry, in the title's order.
    marks: Box<[GeomMarks]>,
}

impl Asked {
    /// The marks of `geometries` now (the title's call): two reads of at
    /// most [`MARK_BYTES`] a geometry.
    pub(super) fn now(geometries: &[OwnedGeometry]) -> Arc<Asked> {
        Arc::new(Asked { frame: crate::frame::current(), marks: geometries.iter().map(marks_of).collect() })
    }

    /// Each geometry's inputs now against the call ([`GeomSince`]); those
    /// `copy` took are read from it.
    pub(super) fn since_now(&self, copy: Option<&InputCopy>) -> Vec<GeomSince> {
        let waited = crate::frame::current().saturating_sub(self.frame);
        self.marks
            .iter()
            .enumerate()
            .map(|(i, m)| GeomSince {
                class: class_of(m, |m| mark_hash(m.ranges)),
                copied: copy.is_some_and(|c| c.took(i)),
                waited,
            })
            .collect()
    }
}

/// Where a geometry's vertex bytes start and how many there are (a quant24
/// buffer from its 32-byte header).
fn vertex_span(vertex_buffer: u64, vertex_format: u32, vertex_count: u32, vertex_stride: u64) -> (u64, u64) {
    let last = u64::from(vertex_count.max(1) - 1);
    if vertex_format == TITLE_QUANT24_VFMT {
        let stride = (vertex_stride & 0x7FFF).max(8);
        (vertex_buffer.saturating_sub(0x20), 0x20 + last.saturating_mul(stride) + 8)
    } else {
        let size = format_bytes(pc_vertex_format(vertex_format));
        let stride = match vertex_stride & 0x7FFF {
            0 => size,
            s => s,
        };
        (vertex_buffer, last.saturating_mul(stride).saturating_add(size))
    }
}

/// The least bytes a geometry's index buffer has (a meshlet buffer: its
/// header, one meshlet, a packed triangle per three indices).
fn index_least(index_format: u32, index_count: u32) -> u64 {
    if index_format == TITLE_MESHLET_IFMT {
        12 + 16 + 4 * u64::from(index_count / 3)
    } else {
        let size = if pc_index_format(index_format) == DXGI_FORMAT_R16_UINT { 2 } else { 4 };
        u64::from(index_count) * size
    }
}

/// The marks of `g`'s inputs now: their first [`MARK_BYTES`] (fewer where
/// the input is shorter: nothing of a neighbour's).
fn marks_of(g: &OwnedGeometry) -> GeomMarks {
    let mark = |at: u64, len: u64| InputMark::of_range(at, len.clamp(1, MARK_BYTES));
    match *g {
        OwnedGeometry::Triangles {
            vertex_buffer,
            vertex_format,
            vertex_count,
            vertex_stride,
            index_buffer,
            index_format,
            index_count,
            ..
        } => {
            let vb = (vertex_buffer != 0).then(|| {
                let (at, len) = vertex_span(vertex_buffer, vertex_format, vertex_count, vertex_stride);
                mark(at, len)
            });
            let ib = (index_buffer != 0).then(|| mark(index_buffer & !3, index_least(index_format, index_count)));
            [vb, ib]
        }
        OwnedGeometry::Aabbs { start_address, count, stride, .. } => {
            [(start_address != 0).then(|| mark(start_address, aabb_span(count, stride).unwrap_or(0))), None]
        }
    }
}

/// What a geometry's inputs did between the title's call and now, by their
/// marks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Since {
    /// A mark readable at the call does not hold now: the bytes were taken
    /// away, or written over, since the call.
    Changed = 0,
    /// A mark was not readable already at the call.
    NotAtCall = 1,
    /// Every mark holds: the bytes are as at the call.
    Unchanged = 2,
}

impl Since {
    fn text(self) -> &'static str {
        match self {
            Since::Changed => "gone or changed since the call",
            Since::NotAtCall => "not readable already at the call",
            Since::Unchanged => "unchanged since the call (bad from the start)",
        }
    }
}

/// [`Since`] of a geometry's `marks` at the call, with `now` the hash of a
/// mark's ranges now (`None`: not there).
pub(super) fn class_of(marks: &GeomMarks, now: impl Fn(&InputMark) -> Option<u64>) -> Since {
    if marks.iter().flatten().any(|m| m.hash.is_none()) {
        return Since::NotAtCall;
    }
    if marks.iter().flatten().any(|m| now(m) != m.hash) { Since::Changed } else { Since::Unchanged }
}

/// A geometry's inputs at its preparation against the title's call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct GeomSince {
    pub(super) class: Since,
    /// Its inputs are read from the request's copy ([`InputCopy`]).
    pub(super) copied: bool,
    /// Frames since the call.
    pub(super) waited: u64,
}

impl GeomSince {
    /// `VICTORY_HW_RT_DROP_CHANGED=1`: not built from what it reads now.
    pub(super) fn dropped(self) -> bool {
        drop_changed_on() && self.drops()
    }

    /// A request that waited, inputs read late (no copy), changed since.
    fn drops(self) -> bool {
        self.class == Since::Changed && !self.copied && self.waited > 0
    }

    /// Built: counted by its inputs since the call ([`BUILT`]).
    pub(super) fn note_built(self) {
        let i = match self.class {
            Since::Changed if self.copied => 1,
            Since::Changed => 0,
            Since::NotAtCall => 2,
            Since::Unchanged => return,
        };
        BUILT[i].fetch_add(1, Ordering::Relaxed);
    }
}

/// Since the start: geometries given inactive (not for zero counts) by
/// their marks, [`Since`] 0 to 2; 3 the frames those of 0 waited, summed;
/// 4 the most of them; 5 with no marks (a rebuild after eviction, built
/// from the title's last request).
static INACTIVE_SINCE: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// Since the start, geometries built: 0 from inputs changed since the call,
/// read late (possible wrong triangles); 1 changed since the call, read
/// from the copy; 2 not readable at the call, built later.
static BUILT: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// `VICTORY_HW_RT_DROP_CHANGED=1`, since the start: geometries given
/// inactive for inputs changed since the call.
static DROPPED: AtomicU64 = AtomicU64::new(0);

/// A geometry given inactive for `why`, with its inputs since the call
/// `at_call` (`None`: no marks): counted ([`INACTIVE_SINCE`]).
pub(super) fn note_inactive(at_call: Option<GeomSince>, why: Inactive) {
    if !marks_on() || why == Inactive::ZeroCounts {
        return;
    }
    let Some(s) = at_call else {
        INACTIVE_SINCE[5].fetch_add(1, Ordering::Relaxed);
        return;
    };
    INACTIVE_SINCE[s.class as usize].fetch_add(1, Ordering::Relaxed);
    if s.class == Since::Changed {
        INACTIVE_SINCE[3].fetch_add(s.waited, Ordering::Relaxed);
        INACTIVE_SINCE[4].fetch_max(s.waited, Ordering::Relaxed);
    }
}

/// For the warning of a geometry given inactive: its inputs since the call.
pub(super) fn since_text(at_call: Option<GeomSince>, why: Inactive) -> String {
    match at_call {
        Some(s) if why != Inactive::ZeroCounts => format!(
            " [at the title's call: {}{}, {} frames waited]",
            s.class.text(),
            if s.copied { ", read from the copy taken then" } else { "" },
            s.waited
        ),
        _ => String::new(),
    }
}

/// [`GeomSince::dropped`]: counted, the first 8 logged with `what`.
pub(super) fn note_dropped(s: GeomSince, what: impl FnOnce() -> String) {
    if DROPPED.fetch_add(1, Ordering::Relaxed) < 8 {
        tracing::warn!(
            "hwrt: geometry given inactive (inputs changed since the title's call, {} frames waited; \
             VICTORY_HW_RT_DROP_CHANGED=1): {}",
            s.waited,
            what()
        );
    }
}

// ---------------------------------------------------------------------------
// C2: structures with a hole
// ---------------------------------------------------------------------------

/// A structure holding a geometry given inactive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Hole {
    /// Geometries given inactive at its last preparation.
    geoms: u32,
    /// The newest frame of a TLAS that named it (the card's marks).
    named: Option<u64>,
}

/// The structures holding a geometry given inactive, by destination
/// ([`super::BlasLru`]'s; [`holes_on`]): set at each preparation, gone
/// when a later one of the same has none (recovered) or the title frees
/// its memory; a copy (a compaction) has its source's. Named "now" when a
/// TLAS of the newest frame whose marks came back (or the one before:
/// several TLASes a frame come back one by one) named it.
#[derive(Default)]
pub(super) struct Holes {
    map: HashMap<u64, Hole>,
    /// The newest frame of a TLAS whose marks came back.
    newest: u64,
    /// The most named now, so far.
    most: usize,
    /// Since the start: structures that had a hole, later prepared whole;
    /// freed by the title with a hole; given a hole (or copied with one).
    recovered: u64,
    freed: u64,
    made: u64,
}

/// What [`Holes::counts`] says.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct HoleCounts {
    /// Structures with a hole now, and their geometries given inactive.
    pub(super) structures: usize,
    pub(super) geoms: u64,
    /// Of them named by the newest TLAS build; the most so far.
    pub(super) named: usize,
    pub(super) most: usize,
    pub(super) recovered: u64,
    pub(super) freed: u64,
    pub(super) made: u64,
}

impl Holes {
    pub(super) fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// `dest` was prepared with `inactive` geometries given inactive.
    pub(super) fn prepared(&mut self, dest: u64, inactive: u32) {
        if inactive > 0 {
            let named = self.map.get(&dest).and_then(|h| h.named);
            if self.map.insert(dest, Hole { geoms: inactive, named }).is_none() {
                self.made += 1;
            }
        } else if self.map.remove(&dest).is_some() {
            self.recovered += 1;
        }
    }

    /// `dest` is a copy of `src`: its holes, or none.
    pub(super) fn copied(&mut self, dest: u64, src: u64) {
        if self.map.is_empty() {
            return;
        }
        match self.map.get(&src).copied() {
            Some(h) => {
                if self.map.insert(dest, Hole { geoms: h.geoms, named: None }).is_none() {
                    self.made += 1;
                }
            }
            None => {
                self.map.remove(&dest);
            }
        }
    }

    /// The title freed the memory of those `gone` names.
    pub(super) fn forget(&mut self, gone: impl Fn(u64) -> bool) {
        if self.map.is_empty() {
            return;
        }
        let before = self.map.len();
        self.map.retain(|&k, _| !gone(k));
        self.freed += (before - self.map.len()) as u64;
    }

    /// A TLAS of `frame` named `key` (its marks came back).
    pub(super) fn named(&mut self, key: u64, frame: u64) {
        if let Some(h) = self.map.get_mut(&key) {
            h.named = Some(h.named.map_or(frame, |n| n.max(frame)));
        }
    }

    /// The marks of a TLAS of `frame` came back.
    pub(super) fn back(&mut self, frame: u64) {
        self.newest = self.newest.max(frame);
        if !self.map.is_empty() {
            let named = self.named_now();
            self.most = self.most.max(named);
        }
    }

    /// Those named by a TLAS of the newest frame back, or the one before.
    fn named_now(&self) -> usize {
        self.map.values().filter(|h| h.named.is_some_and(|n| n.saturating_add(1) >= self.newest)).count()
    }

    pub(super) fn counts(&mut self) -> HoleCounts {
        let named = self.named_now();
        self.most = self.most.max(named);
        HoleCounts {
            structures: self.map.len(),
            geoms: self.map.values().map(|h| u64::from(h.geoms)).sum(),
            named,
            most: self.most,
            recovered: self.recovered,
            freed: self.freed,
            made: self.made,
        }
    }
}

// ---------------------------------------------------------------------------
// F2: the inputs copied at the call
// ---------------------------------------------------------------------------

/// The inputs of one request the CPU reads (a quant24 vertex buffer with
/// its header; a meshlet index buffer's headers and triangles, and its
/// vertex indices as far as a triangle reaches), as they were when it was
/// deferred. Its bytes are counted held until it goes.
pub(crate) struct InputCopy {
    ranges: Vec<(u64, Box<[u8]>)>,
    bytes: u64,
    /// Per geometry: whether all it reads is here.
    took: Box<[bool]>,
    held: &'static AtomicU64,
}

impl InputCopy {
    /// Whether all geometry `i` reads is here.
    fn took(&self, i: usize) -> bool {
        self.took.get(i).copied().unwrap_or(false)
    }

    /// The `len` bytes of title memory at `addr` as copied, if one range
    /// holds them all.
    fn get(&self, addr: u64, len: u64) -> Option<Vec<u8>> {
        if len == 0 {
            return None;
        }
        let end = addr.checked_add(len)?;
        self.ranges
            .iter()
            .find(|(at, b)| *at <= addr && end <= at + b.len() as u64)
            .map(|(at, b)| b[(addr - at) as usize..(end - at) as usize].to_vec())
    }
}

impl Drop for InputCopy {
    fn drop(&mut self) {
        self.held.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

/// What [`take_copy`] comes to.
enum Taken {
    Copy(InputCopy),
    /// Nothing the CPU reads (inputs the card reads from host copies), or
    /// nothing readable now.
    Nothing,
    /// Past the limit: read late, as before.
    OverLimit,
}

/// Whether the CPU reads `g`'s inputs (decoded here).
fn cpu_reads(g: &OwnedGeometry) -> bool {
    matches!(*g, OwnedGeometry::Triangles { vertex_format, index_format, .. }
        if vertex_format == TITLE_QUANT24_VFMT || index_format == TITLE_MESHLET_IFMT)
}

/// The inputs of `geometries` the CPU reads, copied now with the reads
/// their decodes make, while `held` and these stay within `limit` bytes. A
/// geometry with any of it not readable now (or not sane) takes nothing:
/// its preparation reads late, as before.
fn take_copy(geometries: &[OwnedGeometry], limit: u64, held: &'static AtomicU64) -> Taken {
    if !geometries.iter().any(cpu_reads) {
        return Taken::Nothing;
    }
    if held.load(Ordering::Relaxed) >= limit {
        return Taken::OverLimit;
    }
    let mut ranges: Vec<(u64, Box<[u8]>)> = Vec::new();
    let mut took = vec![false; geometries.len()];
    let mut bytes = 0u64;
    for (i, g) in geometries.iter().enumerate() {
        let OwnedGeometry::Triangles {
            vertex_buffer,
            vertex_format,
            vertex_count,
            vertex_stride,
            index_buffer,
            index_format,
            index_count,
            ..
        } = *g
        else {
            continue;
        };
        let mut mine: Vec<(u64, Vec<u8>)> = Vec::new();
        let mut whole = true;
        if vertex_format == TITLE_QUANT24_VFMT && vertex_buffer >= 0x20 && vertex_count > 0 {
            let (at, len) = vertex_span(vertex_buffer, vertex_format, vertex_count, vertex_stride);
            match (len <= MOST_TITLE_READ).then(|| read_live(at, len)).flatten() {
                Some(b) => mine.push((at, b)),
                None => whole = false,
            }
        }
        if whole && index_format == TITLE_MESHLET_IFMT && index_buffer != 0 {
            match read_meshlet_ib(index_buffer, index_count, vertex_count) {
                Ok(m) => {
                    mine.push((m.ib, m.body));
                    mine.push((m.vi_addr, m.vis));
                }
                Err(_) => whole = false,
            }
        }
        if whole && !mine.is_empty() {
            took[i] = true;
            for (at, b) in mine {
                bytes += b.len() as u64;
                ranges.push((at, b.into_boxed_slice()));
            }
        }
    }
    if ranges.is_empty() {
        return Taken::Nothing;
    }
    if held.fetch_add(bytes, Ordering::Relaxed).saturating_add(bytes) > limit {
        held.fetch_sub(bytes, Ordering::Relaxed);
        return Taken::OverLimit;
    }
    Taken::Copy(InputCopy { ranges, bytes, took: took.into_boxed_slice(), held })
}

/// Bytes of copies held now.
static COPY_HELD: AtomicU64 = AtomicU64::new(0);

/// Copies since the start: 0 requests copied, 1 their bytes, 2 the time
/// taken (microseconds), 3 past the limit (read late), 4 nothing to copy,
/// 5 taken but not used (the request taken or replaced meanwhile), 6 reads
/// served from a copy; since the last line: 7 bytes, 8 microseconds, 9 the
/// most microseconds in one frame, 10 the most bytes held.
static COPY: [AtomicU64; 11] = [const { AtomicU64::new(0) }; 11];

/// The frame copies are timed in and its microseconds so far ([`COPY`] 9).
static COPY_FRAME: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// `VICTORY_HW_RT_COPY_INPUTS=1`: the inputs of a request deferred now
/// ([`take_copy`]), counted; `None` past the limit or with nothing to copy.
pub(super) fn copy_now(geometries: &[OwnedGeometry]) -> Option<Arc<InputCopy>> {
    let started = std::time::Instant::now();
    let taken = take_copy(geometries, copy_limit(), &COPY_HELD);
    let us = started.elapsed().as_micros() as u64;
    COPY[2].fetch_add(us, Ordering::Relaxed);
    COPY[8].fetch_add(us, Ordering::Relaxed);
    let frame = crate::frame::current();
    if COPY_FRAME[0].swap(frame, Ordering::Relaxed) != frame {
        COPY_FRAME[1].store(0, Ordering::Relaxed);
    }
    let in_frame = COPY_FRAME[1].fetch_add(us, Ordering::Relaxed) + us;
    COPY[9].fetch_max(in_frame, Ordering::Relaxed);
    match taken {
        Taken::Copy(c) => {
            COPY[0].fetch_add(1, Ordering::Relaxed);
            COPY[1].fetch_add(c.bytes, Ordering::Relaxed);
            COPY[7].fetch_add(c.bytes, Ordering::Relaxed);
            COPY[10].fetch_max(COPY_HELD.load(Ordering::Relaxed), Ordering::Relaxed);
            Some(Arc::new(c))
        }
        Taken::Nothing => {
            COPY[4].fetch_add(1, Ordering::Relaxed);
            None
        }
        Taken::OverLimit => {
            COPY[3].fetch_add(1, Ordering::Relaxed);
            None
        }
    }
}

/// A copy taken for a request no longer waiting where it was.
pub(super) fn copy_unused() {
    COPY[5].fetch_add(1, Ordering::Relaxed);
}

thread_local! {
    /// The copy of the request this thread prepares ([`Reading`]).
    static READING: RefCell<Option<Arc<InputCopy>>> = const { RefCell::new(None) };
}

/// While it lives, [`super::read_title`] on this thread reads what `copy`
/// holds from it ([`from_copy`]).
pub(super) struct Reading(());

impl Reading {
    pub(super) fn new(copy: &Arc<InputCopy>) -> Reading {
        let _ = READING.try_with(|r| *r.borrow_mut() = Some(copy.clone()));
        Reading(())
    }
}

impl Drop for Reading {
    fn drop(&mut self) {
        let _ = READING.try_with(|r| r.borrow_mut().take());
    }
}

/// The `len` bytes at `addr` from the copy this thread reads ([`Reading`]),
/// if it holds them.
pub(super) fn from_copy(addr: u64, len: u64) -> Option<Vec<u8>> {
    let bytes = READING.try_with(|r| r.borrow().as_ref().and_then(|c| c.get(addr, len))).ok().flatten()?;
    COPY[6].fetch_add(1, Ordering::Relaxed);
    Some(bytes)
}

// ---------------------------------------------------------------------------
// The lines
// ---------------------------------------------------------------------------

/// A line each for the switches on, over `frames` frames; `holes` the
/// structures with a hole ([`Holes::counts`]).
pub(super) fn report_lines(frames: f64, holes: impl FnOnce() -> HoleCounts) {
    let frames = frames.max(1.0);
    if take_marks() {
        let i = |k: usize| INACTIVE_SINCE[k].load(Ordering::Relaxed);
        let b = |k: usize| BUILT[k].load(Ordering::Relaxed);
        let waited = if i(0) == 0 { 0.0 } else { i(3) as f64 / i(0) as f64 };
        tracing::info!(
            "hardware RT inputs at the title's call (VICTORY_HW_RT_MARKS=1): geometries given inactive: gone or changed \
             since the call {}, not readable already at the call {}, unchanged since the call (bad from the start) {}, no \
             marks {}; the first waited {waited:.1} frames on average, at most {}; geometries built from inputs changed \
             since the call {} (possible wrong triangles), changed since the call but read from the copy {}, not \
             readable at the call and built later {}; given inactive for inputs changed since the call \
             (VICTORY_HW_RT_DROP_CHANGED={}) {}",
            i(0),
            i(1),
            i(2),
            i(5),
            i(4),
            b(0),
            b(1),
            b(2),
            u8::from(drop_changed_on()),
            DROPPED.load(Ordering::Relaxed),
        );
    }
    if holes_on() {
        let h = holes();
        tracing::info!(
            "hardware RT holes (VICTORY_HW_RT_HOLES=1): structures with a geometry given inactive {} ({} geometries), \
             of them named by the newest TLAS build {} (the most so far {}); since the start: given a hole {}, \
             recovered {}, freed by the title {}",
            h.structures,
            h.geoms,
            h.named,
            h.most,
            h.made,
            h.recovered,
            h.freed,
        );
    }
    if copy_on() {
        let c = |k: usize| COPY[k].load(Ordering::Relaxed);
        let since = |k: usize| COPY[k].swap(0, Ordering::Relaxed);
        let (bytes, us, most_us) = (since(7), since(8), since(9));
        let most_held = COPY[10].swap(COPY_HELD.load(Ordering::Relaxed), Ordering::Relaxed);
        tracing::info!(
            "hardware RT input copies (VICTORY_HW_RT_COPY_INPUTS=1, at most {} MB): per frame {:.3} MB copied in \
             {:.3} ms (the most in one frame {:.2} ms); held now {:.1} MB, the most since the last line {:.1} MB; since \
             the start: requests copied {} ({} MB), past the limit and read late {}, nothing the CPU reads {}, copies \
             not used {}, reads served from a copy {}, {} ms copying",
            copy_limit() >> 20,
            bytes as f64 / frames / (1 << 20) as f64,
            us as f64 / frames / 1000.0,
            most_us as f64 / 1000.0,
            COPY_HELD.load(Ordering::Relaxed) as f64 / (1 << 20) as f64,
            most_held as f64 / (1 << 20) as f64,
            c(0),
            c(1) >> 20,
            c(3),
            c(4),
            c(5),
            c(6),
            c(2) / 1000,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `words` as title memory (host memory read the same way).
    fn at(buf: &[u32]) -> u64 {
        buf.as_ptr() as u64
    }

    fn quant24(vb: u64, vertex_count: u32, ib: u64, index_count: u32) -> OwnedGeometry {
        OwnedGeometry::Triangles {
            flags: 0,
            transform3x4: 0,
            tx: super::super::TitleTx::None,
            index_format: TITLE_MESHLET_IFMT,
            vertex_format: TITLE_QUANT24_VFMT,
            index_count,
            vertex_count,
            index_buffer: ib,
            vertex_buffer: vb,
            vertex_stride: 8,
        }
    }

    /// A quant24 buffer: header (bias 0, swizzle 2, scale 1) and two
    /// vertices; the vertices start at word 8.
    fn vb_words() -> Vec<u32> {
        let one = 1.0f32.to_bits();
        vec![0, 0, 0, 2, one, one, one, 0, 5 << 8, 9 << 16, 6 << 8, 9 << 16]
    }

    /// One meshlet (base 0), two packed triangles `0,1,2` and `1,2,3`,
    /// vertex indices 10 to 13 (as `safe_reads_tests`).
    fn ib_words() -> Vec<u32> {
        let tri = |a: u32, b: u32, c: u32| a | (b << 7) | (c << 14);
        vec![1, 2, 0, 0, 0, 0, 0, tri(0, 1, 2), tri(1, 2, 3), 10 | (11 << 16), 12 | (13 << 16)]
    }

    fn u16s(bytes: &[u8]) -> Vec<u16> {
        bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect()
    }

    #[test]
    fn the_copy_limit_switch_is_mb() {
        assert_eq!(copy_limit_of(None), 256 << 20);
        assert_eq!(copy_limit_of(Some(" 64 ")), 64 << 20);
        assert_eq!(copy_limit_of(Some("0")), 0);
        assert_eq!(copy_limit_of(Some("lots")), 256 << 20);
    }

    /// The marks at the call see the start of the vertex bytes (a quant24
    /// buffer from its header) and of the index bytes, no further than the
    /// input; changed, gone and never there told apart.
    #[test]
    fn marks_at_the_call_are_compared_with_memory_now() {
        let mut vb = vb_words();
        let mut ib = ib_words();
        let g = quant24(at(&vb) + 0x20, 2, at(&ib), 6);
        let m = marks_of(&g);
        let [Some(v), Some(i)] = m else { panic!("two marks") };
        assert_eq!(v.ranges[0], (at(&vb), 0x20 + 8 + 8), "the header and both vertices: shorter than 64 bytes");
        assert_eq!(i.ranges[0], (at(&ib), 12 + 16 + 8), "a meshlet buffer's least: header, a meshlet, two triangles");
        assert!(v.hash.is_some() && i.hash.is_some());
        let live = |m: &InputMark| mark_hash(m.ranges);
        assert_eq!(class_of(&m, live), Since::Unchanged);
        ib[10] = 99;
        assert_eq!(class_of(&m, live), Since::Unchanged, "past the mark: not seen");
        vb[0] = 7;
        assert_eq!(class_of(&m, live), Since::Changed, "the header written over");
        vb[0] = 0;
        assert_eq!(class_of(&m, live), Since::Unchanged);
        ib[1] = 5;
        assert_eq!(class_of(&m, live), Since::Changed, "the index header written over");
        assert_eq!(class_of(&m, |_| None), Since::Changed, "gone since the call");
        // Not there at the call: whatever is there now.
        let never = quant24(0x30 + 0x20, 2, at(&ib), 6);
        let m = marks_of(&never);
        assert_eq!(m[0].unwrap().hash, None);
        assert_eq!(class_of(&m, live), Since::NotAtCall);
        assert_eq!(class_of(&m, |_| Some(1)), Since::NotAtCall, "readable now: still not at the call");
        // No inputs: nothing to change.
        assert_eq!(class_of(&[None, None], |_| None), Since::Unchanged);
        assert_eq!(marks_of(&quant24(0, 0, 0, 0)), [None, None]);
        std::hint::black_box((&vb, &ib));
    }

    #[test]
    fn only_a_request_that_waited_is_dropped_for_inputs_read_late_and_changed() {
        let s = |class, copied, waited| GeomSince { class, copied, waited };
        assert!(s(Since::Changed, false, 3).drops());
        assert!(!s(Since::Changed, true, 3).drops(), "read from the copy: as at the call");
        assert!(!s(Since::Changed, false, 0).drops(), "built in the frame of its call");
        assert!(!s(Since::NotAtCall, false, 3).drops(), "nothing seen at the call to differ from");
        assert!(!s(Since::Unchanged, false, 3).drops());
        assert_eq!(since_text(Some(s(Since::Changed, false, 37)), Inactive::NotReadable),
            " [at the title's call: gone or changed since the call, 37 frames waited]");
        assert_eq!(since_text(Some(s(Since::Unchanged, false, 1)), Inactive::ZeroCounts), "");
        assert_eq!(since_text(None, Inactive::BadFormat), "");
    }

    /// The copy holds what the decodes read; a decode while it is read
    /// gets the bytes of the call, whatever the title wrote since.
    #[test]
    fn a_copy_is_what_the_decodes_read_and_they_read_it() {
        static HELD: AtomicU64 = AtomicU64::new(0);
        let vb = vb_words();
        let mut ib = ib_words();
        let g = quant24(at(&vb) + 0x20, 2, at(&ib), 6);
        let Taken::Copy(copy) = take_copy(std::slice::from_ref(&g), 1 << 20, &HELD) else { panic!("copied") };
        // The vertex buffer with its header (48 bytes), the meshlet headers
        // and triangles (36), the four vertex indices reached (8).
        assert_eq!(copy.bytes, 48 + 36 + 8);
        assert_eq!(HELD.load(Ordering::Relaxed), 92);
        assert!(copy.took(0) && !copy.took(1));
        assert_eq!(copy.get(at(&ib), 12).map(|b| b.len()), Some(12), "the header is in the triangles' range");
        assert_eq!(copy.get(at(&ib), 64), None, "past every range: read live");
        let copy = Arc::new(copy);
        // The title gives the memory to something else.
        ib[9] = 20 | (21 << 16);
        {
            let _r = Reading::new(&copy);
            let mut stage = Vec::new();
            super::super::decode_title_meshlet_ib(at(&ib), 6, 30, false, &mut stage).unwrap();
            assert_eq!(u16s(&stage), vec![10, 11, 12, 11, 12, 13], "the bytes of the call");
        }
        let mut stage = Vec::new();
        super::super::decode_title_meshlet_ib(at(&ib), 6, 30, false, &mut stage).unwrap();
        assert_eq!(u16s(&stage), vec![20, 21, 12, 21, 12, 13], "no copy read: memory now");
        drop(copy);
        assert_eq!(HELD.load(Ordering::Relaxed), 0, "freed with the request");
        std::hint::black_box(&vb);
    }

    #[test]
    fn past_the_limit_a_request_reads_late_and_nothing_is_held() {
        static HELD: AtomicU64 = AtomicU64::new(0);
        let vb = vb_words();
        let ib = ib_words();
        let g = quant24(at(&vb) + 0x20, 2, at(&ib), 6);
        assert!(matches!(take_copy(std::slice::from_ref(&g), 91, &HELD), Taken::OverLimit), "92 bytes past 91");
        assert_eq!(HELD.load(Ordering::Relaxed), 0);
        let Taken::Copy(first) = take_copy(std::slice::from_ref(&g), 100, &HELD) else { panic!() };
        assert!(matches!(take_copy(std::slice::from_ref(&g), 100, &HELD), Taken::OverLimit), "held 92 of 100");
        assert_eq!(HELD.load(Ordering::Relaxed), 92);
        drop(first);
        assert!(matches!(take_copy(std::slice::from_ref(&g), 100, &HELD), Taken::Copy(_)), "room again");
        assert_eq!(HELD.load(Ordering::Relaxed), 0);
        // Inputs the card reads (floats): nothing to copy.
        let mut float = g.clone();
        if let OwnedGeometry::Triangles { vertex_format, index_format, .. } = &mut float {
            *vertex_format = 6;
            *index_format = 57;
        }
        assert!(matches!(take_copy(&[float], 100, &HELD), Taken::Nothing));
        // A geometry not readable now takes nothing; the others are copied.
        let gone = quant24(0x30 + 0x20, 2, at(&ib), 6);
        let Taken::Copy(part) = take_copy(&[gone.clone(), g], 1 << 20, &HELD) else { panic!() };
        assert!(!part.took(0) && part.took(1));
        assert!(matches!(take_copy(&[gone], 1 << 20, &HELD), Taken::Nothing));
        drop(part);
        assert_eq!(HELD.load(Ordering::Relaxed), 0);
        std::hint::black_box((&vb, &ib));
    }

    /// Structures with a hole: named now only while a TLAS of the newest
    /// frame back names them; a copy has its source's; recovered, freed.
    #[test]
    fn holes_are_counted_while_the_newest_tlas_names_them() {
        let mut h = Holes::default();
        h.back(5);
        h.prepared(0xA, 2);
        h.prepared(0xB, 1);
        h.prepared(0xC, 0);
        assert_eq!(h.counts().structures, 2);
        assert_eq!(h.counts().geoms, 3);
        assert_eq!(h.counts().named, 0, "no TLAS named them yet");
        h.named(0xA, 10);
        h.named(0xC, 10);
        h.back(10);
        assert_eq!(h.counts().named, 1);
        h.back(11);
        assert_eq!(h.counts().named, 1, "the frame before still counts (TLASes come back one by one)");
        h.back(12);
        let c = h.counts();
        assert_eq!((c.named, c.most), (0, 1), "no longer named: not missing from the picture");
        // A compaction: the copy has the hole, and the TLAS names the copy.
        h.copied(0xD, 0xA);
        h.named(0xD, 13);
        h.back(13);
        assert_eq!(h.counts().named, 1);
        assert_eq!(h.counts().structures, 3);
        // A copy of a whole structure over one with a hole: no hole there.
        h.copied(0xD, 0xE);
        assert_eq!(h.counts().structures, 2);
        // Prepared whole again: recovered; freed by the title: gone.
        h.prepared(0xA, 0);
        h.forget(|k| k == 0xB);
        let c = h.counts();
        assert_eq!((c.structures, c.recovered, c.freed, c.made), (0, 1, 1, 3));
        // Prepared again with a hole: keeps when it was last named.
        h.prepared(0xF, 1);
        h.named(0xF, 20);
        h.back(20);
        h.prepared(0xF, 2);
        assert_eq!(h.counts().named, 1);
        assert_eq!(h.counts().geoms, 2);
    }

    /// The same through the BLAS bookkeeping: the card's marks of a TLAS
    /// name the structure, the title's freeing forgets it.
    #[test]
    fn the_blas_bookkeeping_feeds_the_holes() {
        let mut lru = super::super::BlasLru::new(10);
        lru.hole(0xA, 1);
        let s = lru.submit(3);
        lru.complete(s, [0xA, 0xB]);
        assert_eq!(lru.holes.counts().named, 1);
        lru.copied(0xC, 0xA, 4);
        let s = lru.submit(10);
        lru.complete(s, [0xC]);
        let c = lru.holes.counts();
        assert_eq!((c.structures, c.named, c.most), (2, 1, 1));
        lru.forget(|k| k == 0xA || k == 0xC);
        assert_eq!(lru.holes.counts().freed, 2);
    }
}
