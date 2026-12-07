//! The console's audio decoder (`xapu.dll`): Opus packets in, float PCM out.
//!
//! A title connects once for one kind of processing, gets a block of memory
//! for its packets and output, and then queues per-stream commands
//! (activate, process, reset, deactivate) and dequeues one result per
//! command. We decode each command when it is queued, so its result is ready
//! at once; the order of results is the order of commands.
//!
//! With `VICTORY_APU_DECODE_THREAD=1` (off by default) a thread of ours per
//! connection decodes instead, in the order the commands were queued, and
//! the title's calls see what they saw before: the same return codes and
//! counts at the call, the event set at the call that queues a signalling
//! command, the same results in the same order, the same samples. Only
//! when a result is wanted (`XApuDequeueResult`) before the thread has made
//! it does the title wait there for it. What changes is when the output
//! bytes are written: after the call that queues the command, before its
//! result is dequeued, where they were written inside that call. (Another
//! port, staticman256 41702044, measured the decode at the call as 26 % of
//! the busiest title thread's samples driving through a busy scene; it also
//! lets the title poll `PENDING_RESULTS` as on the console, which changes
//! what the title sees, so that part is not taken.)
//!
//! `VICTORY_APU_FAST` (read once): `0`, the path as it was; unset or `1`
//! (the default since r32i), the same decoder with less work around it and fewer decodes ([`Fast`]:
//! no buffer made, zeroed and freed per packet; decoders of streams let go
//! kept and reset for the next activation; and the samples of a packet
//! taken from a [`Cache`] where a decoder in the same state decoded the
//! same packet before, as when the title starts a sound again); `audit`,
//! the fast path for the title and the old one beside it on every packet,
//! the samples compared ([`Audit`]). A line every five seconds counts
//! packets, decode time and the cache either way ([`Tally`]).
//! `VICTORY_APU_CACHE_MB` (64; 0: none) and `VICTORY_APU_BEHIND` (32) size
//! the cache and how far a decoder may fall behind.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::alloc::Layout;
use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use opus_pure::OpusDecoder;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentThread, GetThreadPriority, SetEvent, SetThreadPriority,
};

use super::xasync::E_INVALIDARG;
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleModule, hle_export};

const E_NOTIMPL: HRESULT = 0x8000_4001_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;
const QUEUE_FULL: HRESULT = 0x8AC8_1000_u32 as i32;
/// No result yet, which titles poll for.
pub(crate) const PENDING_RESULTS: HRESULT = 0x8AC8_1001_u32 as i32;
const INVALID_COMMAND: HRESULT = 0x8AC8_1002_u32 as i32;
const INVALID_STREAM: HRESULT = 0x8AC8_1003_u32 as i32;
const ALREADY_ACTIVE: HRESULT = 0x8AC8_1005_u32 as i32;
const BAD_PACKET: HRESULT = 0x8AC8_1008_u32 as i32;

/// Processing kinds; only plain decoding is implemented.
const DECODE_OPUS: u32 = 1;

const ACTIVATE: u32 = 1;
const DEACTIVATE: u32 = 2;
const PROCESS: u32 = 3;
const NOTIFY: u32 = 4;
const RESET: u32 = 5;

/// Command option: signal the connection's event when the result is ready.
const SIGNAL: u32 = 1;
/// Connect options.
const DEINTERLEAVED_OUTPUT: u32 = 4;
const RESULT_EVENT: u32 = 8;

/// The longest Opus packet duration at 48 kHz (120 ms).
const MAX_FRAMES: usize = 5760;

#[repr(C)]
pub struct ConnectInput {
    process: u32,
    streams: u32,
    commands_per_stream: u32,
    memory: u32,
    frames_per_output: u32,
    options: u32,
}

#[repr(C)]
pub struct ConnectOutput {
    memory: *mut c_void,
    result_event: HANDLE,
}

/// What every command starts with, and what its result echoes.
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct CommandId {
    kind: u32,
    stream: u32,
    sequence: u32,
    options: u32,
    context: u64,
}

#[repr(C, packed)]
struct Activate {
    id: CommandId,
    channels: u32,
    init_length: u32,
    init: *const c_void,
    start_pitch: f32,
    processing_length: u32,
    processing: *mut c_void,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct Process {
    id: CommandId,
    pitch_ramp: f32,
    target_pitch: f32,
    first_frame: u32,
    frame_count: u32,
    input_length: u32,
    input: *const u8,
    output_length: u32,
    output: *mut u8,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct ApuResult {
    id: CommandId,
    state: u32,
    state_data: u64,
    usec: u64,
    error: HRESULT,
    frames: u32,
    output_length: u32,
    output: *mut u8,
    pitch: f32,
    input_length: u32,
    input: *const u8,
}

// SAFETY: the raw pointers are title addresses carried through, never
// dereferenced after the result is made.
unsafe impl Send for ApuResult {}

pub struct Connection {
    memory: *mut u8,
    layout: Layout,
    event: HANDLE,
    options: u32,
    per_stream: u32,
    shared: Arc<Shared>,
    /// The decoding thread ([`decode_thread`]); `None`: decoded at the call.
    worker: Option<JoinHandle<()>>,
}

/// What the title's calls and the decoding thread share.
struct Shared {
    state: Mutex<State>,
    /// Told when a command is queued for the thread, or the connection goes.
    queued: Condvar,
    /// Told when the thread has made a result.
    made: Condvar,
}

struct State {
    /// The decoders, when decoded at the call (the thread keeps its own).
    streams: Decoders,
    /// Results not yet dequeued (made or not), per stream.
    queued: Vec<u32>,
    /// Results made, oldest first.
    results: VecDeque<ApuResult>,
    /// Commands queued for the thread and not yet run, oldest first. Every
    /// result made comes before all of these, so the oldest result not
    /// dequeued is the front of `results` whenever that is not empty.
    waiting: VecDeque<Command>,
    /// The thread runs one (taken out of `waiting`, not in `results` yet).
    running: bool,
    /// The connection goes: the thread stops once `waiting` is empty.
    closing: bool,
    commands: u32,
    dequeued: u32,
}

impl State {
    /// Results the title has not dequeued that are not made yet.
    fn unmade(&self) -> usize {
        self.waiting.len() + usize::from(self.running)
    }
}

/// A command as the title queued it, read out of its memory at the call.
enum Command {
    Activate(CommandId, u32),
    Deactivate(CommandId),
    Reset(CommandId),
    Notify(CommandId),
    /// With the packet copied at the call when the thread decodes it later
    /// (the title may write the next packet there once the call returned,
    /// as it could when we decoded inside the call); `None`: read at the
    /// command's own pointer.
    Process(Process, Option<Box<[u8]>>),
}

// SAFETY: the raw pointers are title addresses (the output buffer) that the
// title keeps for the command until its result is dequeued, as on the
// console; the dequeue waits for the result.
unsafe impl Send for Command {}

fn lock(s: &Shared) -> std::sync::MutexGuard<'_, State> {
    s.state.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether a thread of ours decodes (`VICTORY_APU_DECODE_THREAD=1`; off by
/// default: decoded inside `XApuEnqueueCommand`, as before).
fn decode_thread() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_APU_DECODE_THREAD").is_some_and(|v| v == "1"))
}

/// How packets are decoded (`VICTORY_APU_FAST`, read once).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Fast {
    /// As before: a buffer made, zeroed to 120 ms and freed per packet, a
    /// decoder made per activation and freed per deactivation.
    Off,
    /// The same decoder; the buffer kept per connection and only the part
    /// the last packet wrote zeroed again, decoders let go kept (a few per
    /// channel count) and reset to new for the next activation, samples
    /// decoded before from the same state taken from the [`Cache`].
    On,
    /// [`Fast::On`] for the title, and [`Fast::Off`] beside it on decoders
    /// of its own, on every command; the samples compared ([`Audit`]).
    Audit,
}

fn parse_fast(value: Option<&str>) -> Fast {
    match value.map(str::trim) {
        Some("0") => Fast::Off,
        None | Some("" | "1") => Fast::On,
        Some("audit") => Fast::Audit,
        Some(other) => {
            tracing::warn!(value = other, "VICTORY_APU_FAST: expected 0, 1 or audit; on");
            Fast::On
        }
    }
}

fn fast() -> Fast {
    static MODE: OnceLock<Fast> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = parse_fast(std::env::var("VICTORY_APU_FAST").ok().as_deref());
        tracing::info!(?mode, "audio decoder: VICTORY_APU_FAST");
        mode
    })
}

/// Decoders let go that are kept per channel count ([`Fast::On`]): about
/// 140 KB each in stereo.
const SPARE: usize = 16;

/// A connection's decoders (or its decoding thread's) and what the fast
/// path keeps between packets.
struct Decoders {
    fast: Fast,
    streams: Vec<Option<OpusDecoder>>,
    /// [`Fast::Audit`]: the old path's decoders, beside `streams`.
    shadow: Vec<Option<OpusDecoder>>,
    /// Decoders let go, by channel count less one ([`Fast::On`]).
    spare: [Vec<OpusDecoder>; 2],
    /// Room for a packet's samples ([`Fast::On`]); zero past `dirty`.
    pcm: Vec<f32>,
    dirty: usize,
    tally: Tally,
    audit: Audit,
    /// [`Fast::Audit`]: all compared on this connection (not reset by a line).
    compared: Audit,
    /// [`Fast::Audit`]: per stream, a digest of what its decoder was given
    /// since it was made new (for counting packets decoded twice).
    history: Vec<u64>,
    /// Digest before a packet and the packet -> the stream that decoded it.
    seen: HashMap<u64, u32>,
    /// Samples by decoder state ([`Cache`]); per stream, where its decoder
    /// stands in it (`None`: not known, as after a packet that failed), and
    /// the packets its decoder has not decoded yet.
    cache: Cache,
    at: Vec<Option<Ref>>,
    behind: Vec<Vec<Arc<[u8]>>>,
}

impl Decoders {
    fn new(streams: usize, fast: Fast) -> Self {
        let audit = fast == Fast::Audit;
        Decoders {
            fast,
            streams: (0..streams).map(|_| None).collect(),
            shadow: if audit { (0..streams).map(|_| None).collect() } else { Vec::new() },
            spare: [Vec::new(), Vec::new()],
            pcm: Vec::new(),
            dirty: 0,
            tally: Tally::default(),
            audit: Audit::default(),
            compared: Audit::default(),
            history: if audit { vec![0; streams] } else { Vec::new() },
            seen: HashMap::new(),
            cache: Cache::new(if fast == Fast::Off { 0 } else { cache_bytes() }),
            at: vec![None; streams],
            behind: (0..streams).map(|_| Vec::new()).collect(),
        }
    }

    fn none() -> Self {
        Self::new(0, Fast::Off)
    }
}

/// Counts of the decode, per connection, added into [`TALLY`] every 64
/// packets; a line every five seconds.
#[derive(Default, Clone)]
struct Tally {
    packets: u64,
    /// Time in the decode and the copy out, of the path the title gets.
    decode_ns: u64,
    /// Per coding mode (SILK, hybrid, CELT): packets, time.
    modes: [(u64, u64); 3],
    /// Opus frames of 2.5, 5, 10, 20, 40, 60 ms.
    durations: [u64; 6],
    /// Packets of more than one Opus frame.
    multi: u64,
    stereo_packets: u64,
    /// Packets decoded on a mono stream.
    mono_streams: u64,
    bytes: u64,
    /// Bandwidths: narrow, medium, wide, super-wide, full.
    bandwidths: [u64; 5],
    /// Frames (per channel) decoded and given to the title.
    decoded: u64,
    kept: u64,
    /// Packets that gave the title nothing (all frames before `first_frame`
    /// or none asked for), and that skipped some frames.
    none_kept: u64,
    skipped_head: u64,
    failed: u64,
    activates: u64,
    deactivates: u64,
    resets: u64,
    /// Time of the commands that are not packets (decoders made and let go).
    other_ns: u64,
    /// Activations served by a kept decoder.
    reused: u64,
    /// Streams active at most (on one connection).
    active: u64,
    active_most: u64,
    /// [`Fast::Audit`]: packets decoded on a decoder in a state that some
    /// stream's decoder was in before with the same packet (the same
    /// samples twice), and of those, on another stream at the same point.
    twice: u64,
    twins: u64,
    /// [`Cache`]: packets taken from it, nodes made and let go, packets
    /// decoded late by a decoder catching up (after a packet not in it, or
    /// when too many were behind), and never (the stream let go or reset).
    hits: u64,
    inserted: u64,
    evicted: u64,
    replayed: u64,
    catch_ups: u64,
    catch_ups_full: u64,
    dropped: u64,
    behind_failed: u64,
    /// Packets decoded at once by the largest catch-up.
    catch_up_most: u64,
    cache_nodes: u64,
    cache_bytes: u64,
}

impl Tally {
    fn add(&mut self, o: &Tally) {
        self.packets += o.packets;
        self.decode_ns += o.decode_ns;
        for (a, b) in self.modes.iter_mut().zip(&o.modes) {
            a.0 += b.0;
            a.1 += b.1;
        }
        for (a, b) in self.durations.iter_mut().zip(&o.durations) {
            *a += b;
        }
        for (a, b) in self.bandwidths.iter_mut().zip(&o.bandwidths) {
            *a += b;
        }
        self.multi += o.multi;
        self.stereo_packets += o.stereo_packets;
        self.mono_streams += o.mono_streams;
        self.bytes += o.bytes;
        self.decoded += o.decoded;
        self.kept += o.kept;
        self.none_kept += o.none_kept;
        self.skipped_head += o.skipped_head;
        self.failed += o.failed;
        self.activates += o.activates;
        self.deactivates += o.deactivates;
        self.resets += o.resets;
        self.other_ns += o.other_ns;
        self.reused += o.reused;
        self.active_most = self.active_most.max(o.active_most);
        self.twice += o.twice;
        self.twins += o.twins;
        self.hits += o.hits;
        self.inserted += o.inserted;
        self.evicted += o.evicted;
        self.replayed += o.replayed;
        self.catch_ups += o.catch_ups;
        self.catch_ups_full += o.catch_ups_full;
        self.dropped += o.dropped;
        self.behind_failed += o.behind_failed;
        self.catch_up_most = self.catch_up_most.max(o.catch_up_most);
        self.cache_nodes = self.cache_nodes.max(o.cache_nodes);
        self.cache_bytes = self.cache_bytes.max(o.cache_bytes);
    }

    /// One packet decoded in `took` (`decoded` frames, `kept` given).
    fn packet(&mut self, packet: &[u8], channels: usize, decoded: usize, kept: usize, first: u32, took: Duration) {
        let ns = took.as_nanos() as u64;
        self.packets += 1;
        self.decode_ns += ns;
        self.bytes += packet.len() as u64;
        if channels == 1 {
            self.mono_streams += 1;
        }
        self.decoded += decoded as u64;
        self.kept += kept as u64;
        if kept == 0 {
            self.none_kept += 1;
        } else if first > 0 {
            self.skipped_head += 1;
        }
        if let Some(&toc) = packet.first() {
            let config = toc >> 3;
            let (mode, duration, bandwidth) = match config {
                // SILK: 10, 20, 40, 60 ms; narrow, medium, wide.
                0..=11 => (0, 2 + (config & 3) as usize, (config >> 2) as usize),
                // Hybrid: 10, 20 ms; super-wide, full.
                12..=15 => (1, 2 + (config & 1) as usize, 3 + ((config >> 1) & 1) as usize),
                // CELT: 2.5, 5, 10, 20 ms; narrow, wide, super-wide, full.
                _ => (2, (config & 3) as usize, [0, 2, 3, 4][((config - 16) >> 2) as usize]),
            };
            self.modes[mode].0 += 1;
            self.modes[mode].1 += ns;
            self.durations[duration] += 1;
            self.bandwidths[bandwidth] += 1;
            if toc & 4 != 0 {
                self.stereo_packets += 1;
            }
            if toc & 3 != 0 {
                self.multi += 1;
            }
        }
    }

    fn line(&self, seconds: f64, fast: Fast) {
        let per = |n: u64| n as f64 / seconds;
        let pct = |n: u64, of: u64| 100.0 * n as f64 / of.max(1) as f64;
        let us = |ns: u64, n: u64| ns as f64 / 1000.0 / n.max(1) as f64;
        let [silk, hybrid, celt] = self.modes;
        let d = self.durations;
        let b = self.bandwidths;
        tracing::info!(
            "audio decode: {:.0} packets a second, {:.0} us decoding a second ({:.1} us a packet), fast {fast:?}; \
             CELT {:.0}% {:.1} us, SILK {:.0}% {:.1} us, hybrid {:.0}% {:.1} us; \
             frames of 2.5/5/10/20/40/60 ms {}/{}/{}/{}/{}/{}, {} packets of several; stereo packets {:.0}%, \
             mono streams {:.0}%, {:.0} bytes a packet; bandwidth NB/MB/WB/SWB/FB {}/{}/{}/{}/{}; \
             {:.1} frames decoded a packet, {:.0}% kept, {} packets kept nothing, {} skipped a head, {} failed; \
             activations {:.1} a second ({} on kept decoders), deactivations {:.1}, resets {:.1}, {:.0} us a second in them; \
             streams active at most {}; decoded twice {} ({} on twin streams); \
             cache: {:.0} packets a second taken ({:.0}%), {:.0} decoded late ({} catch-ups, the largest {}, {} single at the limit), {:.0} never decoded, \
             {:.0} nodes made a second, {:.0} let go, {} nodes {:.1} MB, {} catch-ups failed",
            per(self.packets),
            per(self.decode_ns) / 1000.0,
            us(self.decode_ns, self.packets),
            pct(celt.0, self.packets),
            us(celt.1, celt.0),
            pct(silk.0, self.packets),
            us(silk.1, silk.0),
            pct(hybrid.0, self.packets),
            us(hybrid.1, hybrid.0),
            d[0],
            d[1],
            d[2],
            d[3],
            d[4],
            d[5],
            self.multi,
            pct(self.stereo_packets, self.packets),
            pct(self.mono_streams, self.packets),
            self.bytes as f64 / self.packets.max(1) as f64,
            b[0],
            b[1],
            b[2],
            b[3],
            b[4],
            self.decoded as f64 / self.packets.max(1) as f64,
            pct(self.kept, self.decoded),
            self.none_kept,
            self.skipped_head,
            self.failed,
            per(self.activates),
            self.reused,
            per(self.deactivates),
            per(self.resets),
            per(self.other_ns) / 1000.0,
            self.active_most,
            self.twice,
            self.twins,
            per(self.hits),
            pct(self.hits, self.packets),
            per(self.replayed),
            self.catch_ups,
            self.catch_up_most,
            self.catch_ups_full,
            per(self.dropped),
            per(self.inserted),
            per(self.evicted),
            self.cache_nodes,
            self.cache_bytes as f64 / f64::from(1u32 << 20),
            self.behind_failed,
        );
    }
}

/// [`Fast::Audit`]: the fast path's samples against the old path's.
#[derive(Default, Clone, Copy)]
struct Audit {
    packets: u64,
    /// Packets whose samples, frame count or outcome differ.
    differ: u64,
    /// Of those, packets where one path failed or gave another frame count.
    shape: u64,
    samples: u64,
    largest: f32,
    /// Sum of squares of the old path's samples, and of the differences.
    signal: f64,
    noise: f64,
}

impl Audit {
    fn add(&mut self, o: &Audit) {
        self.packets += o.packets;
        self.differ += o.differ;
        self.shape += o.shape;
        self.samples += o.samples;
        self.largest = self.largest.max(o.largest);
        self.signal += o.signal;
        self.noise += o.noise;
    }

    /// One packet: what each path decoded (frames, or `None` where it
    /// failed) and their samples (`new` and `old`, the decoded frames).
    fn compare(&mut self, new: Option<usize>, old: Option<usize>, new_pcm: &[f32], old_pcm: &[f32]) {
        self.packets += 1;
        if new != old || new_pcm.len() != old_pcm.len() {
            self.differ += 1;
            self.shape += 1;
            return;
        }
        let mut differ = 0u64;
        for (&a, &b) in new_pcm.iter().zip(old_pcm) {
            self.signal += f64::from(b) * f64::from(b);
            if a.to_bits() != b.to_bits() {
                differ += 1;
                let d = (a - b).abs();
                // (A NaN on either side counts as the largest difference.)
                self.largest = if d.is_nan() { f32::INFINITY } else { self.largest.max(d) };
                self.noise += f64::from(d) * f64::from(d);
            }
        }
        if differ > 0 {
            self.differ += 1;
            self.samples += differ;
        }
    }

    /// Signal to difference in dB; infinite when the samples are the same.
    fn snr_db(&self) -> f64 {
        if self.noise == 0.0 {
            f64::INFINITY
        } else {
            10.0 * (self.signal / self.noise).log10()
        }
    }
}

/// The tallies of all connections since the last line.
struct Tallies {
    tally: Tally,
    /// Since the start, not reset by a line.
    audit: Audit,
    fast: Fast,
    last: Option<Instant>,
}

static TALLY: Mutex<Tallies> = Mutex::new(Tallies {
    tally: Tally {
        packets: 0,
        decode_ns: 0,
        modes: [(0, 0); 3],
        durations: [0; 6],
        multi: 0,
        stereo_packets: 0,
        mono_streams: 0,
        bytes: 0,
        bandwidths: [0; 5],
        decoded: 0,
        kept: 0,
        none_kept: 0,
        skipped_head: 0,
        failed: 0,
        activates: 0,
        deactivates: 0,
        resets: 0,
        other_ns: 0,
        reused: 0,
        active: 0,
        active_most: 0,
        twice: 0,
        twins: 0,
        hits: 0,
        inserted: 0,
        evicted: 0,
        replayed: 0,
        catch_ups: 0,
        catch_ups_full: 0,
        dropped: 0,
        behind_failed: 0,
        catch_up_most: 0,
        cache_nodes: 0,
        cache_bytes: 0,
    },
    audit: Audit { packets: 0, differ: 0, shape: 0, samples: 0, largest: 0.0, signal: 0.0, noise: 0.0 },
    fast: Fast::Off,
    last: None,
});

impl Decoders {
    /// Every 64 packets: this connection's counts into [`TALLY`], and the
    /// lines when five seconds have gone since the last.
    fn flush(&mut self, force: bool) {
        if !force && self.tally.packets < 64 {
            return;
        }
        self.tally.cache_nodes = (self.cache.nodes.len() - self.cache.free.len()) as u64;
        self.tally.cache_bytes = self.cache.bytes as u64;
        let mut all = TALLY.lock().unwrap_or_else(|e| e.into_inner());
        all.tally.add(&self.tally);
        all.audit.add(&self.audit);
        all.fast = self.fast;
        let active = self.tally.active;
        self.tally = Tally { active, active_most: active, ..Tally::default() };
        self.audit = Audit::default();
        let now = Instant::now();
        let last = *all.last.get_or_insert(now);
        let seconds = now.duration_since(last).as_secs_f64();
        if seconds < 5.0 {
            return;
        }
        all.last = Some(now);
        all.tally.line(seconds, all.fast);
        if all.fast == Fast::Audit {
            let a = all.audit;
            tracing::info!(
                "audio decode audit: {} packets compared, {} differ ({} in frame count or outcome, {} samples), largest difference {:e}, signal to difference {:.1} dB",
                a.packets,
                a.differ,
                a.shape,
                a.samples,
                a.largest,
                a.snr_db(),
            );
        }
        all.tally = Tally::default();
    }
}

impl Drop for Decoders {
    fn drop(&mut self) {
        if self.tally.packets > 0 || self.audit.packets > 0 {
            self.flush(true);
        }
    }
}

/// The decoding threads' counts since the last line ([`Meter::line`]).
struct Meter {
    commands: AtomicU64,
    decode_ns: AtomicU64,
    /// The title's waits for a result in `XApuDequeueResult`: all, longest.
    wait_ns: AtomicU64,
    wait_most_ns: AtomicU64,
    /// Results not made yet behind a command just queued, at most.
    depth_most: AtomicU64,
    /// When the last line was written (ms since the first look).
    last_ms: AtomicU64,
}

static METER: Meter = Meter {
    commands: AtomicU64::new(0),
    decode_ns: AtomicU64::new(0),
    wait_ns: AtomicU64::new(0),
    wait_most_ns: AtomicU64::new(0),
    depth_most: AtomicU64::new(0),
    last_ms: AtomicU64::new(0),
};

impl Meter {
    fn waited(&self, took: Duration) {
        let ns = took.as_nanos() as u64;
        self.wait_ns.fetch_add(ns, Relaxed);
        self.wait_most_ns.fetch_max(ns, Relaxed);
    }

    fn depth(&self, unmade: usize) {
        self.depth_most.fetch_max(unmade as u64, Relaxed);
    }

    /// One command run on the thread in `took`; every five seconds a line.
    fn ran(&self, took: Duration) {
        self.commands.fetch_add(1, Relaxed);
        self.decode_ns.fetch_add(took.as_nanos() as u64, Relaxed);
        static EPOCH: OnceLock<Instant> = OnceLock::new();
        let now = EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64;
        let last = self.last_ms.load(Relaxed);
        if now.saturating_sub(last) < 5000 || self.last_ms.compare_exchange(last, now, Relaxed, Relaxed).is_err() {
            return;
        }
        let seconds = now.saturating_sub(last).max(1) as f64 / 1000.0;
        let commands = self.commands.swap(0, Relaxed);
        let decode = self.decode_ns.swap(0, Relaxed) as f64 / 1e6;
        let wait = self.wait_ns.swap(0, Relaxed) as f64 / 1e6;
        let most = self.wait_most_ns.swap(0, Relaxed) as f64 / 1e6;
        let depth = self.depth_most.swap(0, Relaxed);
        tracing::info!(
            "audio decode thread: {:.0} commands a second, {:.2} ms decoding a second, the title waited {:.2} ms a second for results (longest {most:.2} ms), queue depth most {depth}",
            commands as f64 / seconds,
            decode / seconds,
            wait / seconds,
        );
    }
}

pub extern "system" fn XApuConnect(
    input: *const ConnectInput,
    output: *mut ConnectOutput,
    handle: *mut *mut Connection,
) -> HRESULT {
    connect(input, output, handle, decode_thread(), fast())
}

/// [`XApuConnect`]; `threaded`: a thread of ours decodes ([`decode_thread`]);
/// `fast`: how ([`Fast`]).
fn connect(
    input: *const ConnectInput,
    output: *mut ConnectOutput,
    handle: *mut *mut Connection,
    threaded: bool,
    fast: Fast,
) -> HRESULT {
    if input.is_null() || output.is_null() || handle.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null.
    let input = unsafe { &*input };
    if !(1..=500).contains(&input.streams)
        || !(1..=16).contains(&input.commands_per_stream)
        || input.memory == 0
    {
        return E_INVALIDARG;
    }
    if input.process != DECODE_OPUS {
        // shortcut: rate conversion (decode-convert, PCM convert) is not
        // implemented; add a resampler if a title connects for it.
        tracing::warn!(
            process = input.process,
            "audio decoder: processing kind not implemented"
        );
        return E_NOTIMPL;
    }
    if input.frames_per_output != 0 {
        return E_INVALIDARG;
    }
    let Ok(layout) = Layout::from_size_align(input.memory as usize, 16) else {
        return E_INVALIDARG;
    };
    // SAFETY: non-zero size.
    let memory = unsafe { std::alloc::alloc_zeroed(layout) };
    if memory.is_null() {
        return E_OUTOFMEMORY;
    }
    let event = if input.options & RESULT_EVENT != 0 {
        // SAFETY: plain auto-reset event, no name.
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if event.is_null() {
            // SAFETY: allocated above with `layout`.
            unsafe { std::alloc::dealloc(memory, layout) };
            return E_OUTOFMEMORY;
        }
        event
    } else {
        std::ptr::null_mut()
    };
    let streams = input.streams as usize;
    tracing::info!(
        streams,
        memory = input.memory,
        options = input.options,
        "audio decoder connected"
    );
    let shared = Arc::new(Shared {
        state: Mutex::new(State {
            streams: if threaded { Decoders::none() } else { Decoders::new(streams, fast) },
            queued: vec![0; streams],
            results: VecDeque::new(),
            waiting: VecDeque::new(),
            running: false,
            closing: false,
            commands: 0,
            dequeued: 0,
        }),
        queued: Condvar::new(),
        made: Condvar::new(),
    });
    // The thread runs at the priority of the thread that connects (the
    // title's sound thread, or one beside it): the title waits for it when
    // it wants a result it has not made yet. If it cannot be made, decoded
    // at the call as before.
    let worker = if threaded {
        // SAFETY: plain queries of the calling thread.
        let priority = unsafe { GetThreadPriority(GetCurrentThread()) };
        let (for_worker, options) = (Arc::clone(&shared), input.options);
        let made = std::thread::Builder::new()
            .name("victory audio decode".into())
            .spawn(move || {
                // (THREAD_PRIORITY_ERROR_RETURN: left as it is.)
                if priority != 0x7FFF_FFFF {
                    // SAFETY: this thread.
                    unsafe { SetThreadPriority(GetCurrentThread(), priority) };
                }
                serve(&for_worker, streams, options, fast);
            });
        match made {
            Ok(worker) => Some(worker),
            Err(e) => {
                tracing::warn!(error = %e, "audio decoder: no decoding thread, decoded at the call");
                lock(&shared).streams = Decoders::new(streams, fast);
                None
            }
        }
    } else {
        None
    };
    let connection = Box::new(Connection {
        memory,
        layout,
        event,
        options: input.options,
        per_stream: input.commands_per_stream,
        shared,
        worker,
    });
    // SAFETY: checked non-null.
    unsafe {
        output.write(ConnectOutput {
            memory: memory.cast(),
            result_event: event,
        });
        handle.write(Box::into_raw(connection));
    }
    S_OK
}

pub extern "system" fn XApuDisconnect(handle: *mut Connection) -> HRESULT {
    if handle.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: made by `XApuConnect`; disconnected once.
    let mut connection = unsafe { Box::from_raw(handle) };
    // The thread runs what was queued (its output written, as it was at the
    // call before) and stops, before the memory and the event go.
    if let Some(worker) = connection.worker.take() {
        lock(&connection.shared).closing = true;
        connection.shared.queued.notify_all();
        let _ = worker.join();
    }
    if !connection.event.is_null() {
        // SAFETY: our event.
        unsafe { CloseHandle(connection.event) };
    }
    // SAFETY: allocated in `XApuConnect` with this layout.
    unsafe { std::alloc::dealloc(connection.memory, connection.layout) };
    S_OK
}

pub extern "system" fn XApuEnqueueCommand(
    handle: *mut Connection,
    command: *const CommandId,
    total: *mut u32,
) -> HRESULT {
    if handle.is_null() || command.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: a connection from `XApuConnect`; every command starts with an id.
    let (connection, id) = unsafe { (&*handle, command.read_unaligned()) };
    let threaded = connection.worker.is_some();
    let mut state = lock(&connection.shared);
    let stream = id.stream as usize;
    if stream >= state.queued.len() {
        return INVALID_STREAM;
    }
    if state.queued[stream] >= connection.per_stream {
        return QUEUE_FULL;
    }
    let queued = match id.kind {
        // SAFETY: an activate command is this struct.
        ACTIVATE => Command::Activate(id, unsafe { command.cast::<Activate>().read_unaligned() }.channels),
        DEACTIVATE => Command::Deactivate(id),
        RESET => Command::Reset(id),
        NOTIFY => Command::Notify(id),
        PROCESS => {
            // SAFETY: a process command is this struct.
            let process = unsafe { command.cast::<Process>().read_unaligned() };
            let copy = if threaded { title_packet(&process).map(Box::from) } else { None };
            Command::Process(process, copy)
        }
        _ => return INVALID_COMMAND,
    };
    if threaded {
        state.waiting.push_back(queued);
        METER.depth(state.unmade());
    } else {
        let state = &mut *state;
        let result = run(&mut state.streams, &mut Vec::new(), connection.options, queued);
        state.streams.flush(false);
        state.results.push_back(result);
    }
    state.queued[stream] += 1;
    state.commands = state.commands.wrapping_add(1);
    if !total.is_null() {
        // SAFETY: optional out parameter.
        unsafe { total.write(state.commands) };
    }
    drop(state);
    if threaded {
        connection.shared.queued.notify_one();
    }
    // (At the call either way, as when the result was made inside it: a
    // title waiting on the event then dequeues, which waits for the result.)
    if id.options & SIGNAL != 0 && !connection.event.is_null() {
        // SAFETY: our event.
        unsafe { SetEvent(connection.event) };
    }
    S_OK
}

/// The decoding thread of a connection: runs the commands queued, in order,
/// on the decoders of its `streams`, until the connection goes and nothing
/// is left to run.
fn serve(shared: &Shared, streams: usize, options: u32, fast: Fast) {
    let mut decoders = Decoders::new(streams, fast);
    let mut pcm = Vec::new();
    let mut state = lock(shared);
    loop {
        let Some(command) = state.waiting.pop_front() else {
            if state.closing {
                return;
            }
            state = shared.queued.wait(state).unwrap_or_else(|e| e.into_inner());
            continue;
        };
        state.running = true;
        drop(state);
        let began = Instant::now();
        let result = run(&mut decoders, &mut pcm, options, command);
        METER.ran(began.elapsed());
        decoders.flush(false);
        state = lock(shared);
        state.running = false;
        state.results.push_back(result);
        shared.made.notify_all();
    }
}

/// The packet of a process command in the title's memory; `None` where the
/// command names none (its result then says `E_INVALIDARG`, [`process`]).
fn title_packet<'a>(command: &Process) -> Option<&'a [u8]> {
    let (input, input_length, output) = (command.input, command.input_length, command.output);
    if input.is_null() || output.is_null() || input_length == 0 {
        return None;
    }
    // SAFETY: the title's packet in its connection memory.
    Some(unsafe { std::slice::from_raw_parts(input, input_length as usize) })
}

/// Runs one command on `decoders`; its result. `pcm`: the old path's room
/// for a packet ([`Fast::Off`]), a new one per call at the call.
fn run(decoders: &mut Decoders, pcm: &mut Vec<f32>, options: u32, command: Command) -> ApuResult {
    let id = match &command {
        Command::Activate(id, _) | Command::Deactivate(id) | Command::Reset(id) | Command::Notify(id) => *id,
        Command::Process(p, _) => p.id,
    };
    let stream = id.stream as usize;
    let mut result = ApuResult {
        id,
        state: 0,
        state_data: 0,
        usec: 0,
        error: S_OK,
        frames: 0,
        output_length: 0,
        output: std::ptr::null_mut(),
        pitch: 1.0,
        input_length: 0,
        input: std::ptr::null(),
    };
    let fast = decoders.fast;
    let Decoders { streams, shadow, spare, pcm: room, dirty, tally, audit, compared, history, seen, cache, at, behind, .. } = decoders;
    let decoder = &mut streams[stream];
    let began = Instant::now();
    match command {
        Command::Activate(_, channels) => {
            tracing::debug!(stream, channels, "Opus stream activated");
            result.error = if decoder.is_some() {
                ALREADY_ACTIVE
            } else if !(1..=2).contains(&channels) {
                E_INVALIDARG
            } else {
                // A decoder let go, reset to what a new one is.
                let kept = match fast {
                    Fast::Off => None,
                    Fast::On | Fast::Audit => spare[channels as usize - 1].pop(),
                };
                let kept = kept.and_then(|mut d| d.reset_state().ok().map(|()| d));
                if kept.is_some() {
                    tally.reused += 1;
                }
                match kept.map_or_else(|| OpusDecoder::new(48_000, channels as usize), Ok) {
                    Ok(d) => {
                        at[stream] = (fast != Fast::Off).then(|| Ref::root(d.channels()));
                        tally.dropped += behind[stream].len() as u64;
                        behind[stream].clear();
                        *decoder = Some(d);
                        tally.active += 1;
                        tally.active_most = tally.active_most.max(tally.active);
                        S_OK
                    }
                    Err(_) => E_INVALIDARG,
                }
            };
            tally.activates += 1;
            if fast == Fast::Audit && result.error == S_OK {
                shadow[stream] = OpusDecoder::new(48_000, channels as usize).ok();
                history[stream] = new_history(channels);
            }
        }
        Command::Deactivate(_) => {
            match (fast, decoder.take()) {
                (Fast::On | Fast::Audit, Some(d)) => {
                    let spare = &mut spare[d.channels() - 1];
                    if spare.len() < SPARE {
                        spare.push(d);
                    }
                    tally.active = tally.active.saturating_sub(1);
                }
                (_, Some(_)) => tally.active = tally.active.saturating_sub(1),
                (_, None) => {}
            }
            tally.deactivates += 1;
            tally.dropped += behind[stream].len() as u64;
            behind[stream].clear();
            at[stream] = None;
            if fast == Fast::Audit {
                shadow[stream] = None;
            }
        }
        Command::Reset(_) => {
            if let Some(d) = decoder.as_mut() {
                let _ = d.reset_state();
                tally.dropped += behind[stream].len() as u64;
                behind[stream].clear();
                at[stream] = (fast != Fast::Off).then(|| Ref::root(d.channels()));
            }
            tally.resets += 1;
            if fast == Fast::Audit {
                if let Some(d) = &mut shadow[stream] {
                    let _ = d.reset_state();
                }
                if let Some(d) = decoder.as_ref() {
                    history[stream] = new_history(d.channels() as u32);
                }
            }
        }
        Command::Notify(_) => {}
        Command::Process(command, copy) => match decoder {
            Some(d) => {
                let packet = match &copy {
                    Some(copy) => Some(&copy[..]),
                    None => title_packet(&command),
                };
                let decoded = match fast {
                    Fast::Off => process(d, pcm, options, &command, packet, &mut result),
                    Fast::On | Fast::Audit => {
                        let (at, behind) = (&mut at[stream], &mut behind[stream]);
                        process_cached(d, cache, at, behind, room, dirty, tally, options, &command, packet, &mut result, fast == Fast::Audit)
                    }
                };
                if let Some(packet) = packet {
                    tally.packet(
                        packet,
                        d.channels(),
                        decoded.unwrap_or(0),
                        result.frames as usize,
                        command.first_frame,
                        began.elapsed(),
                    );
                    if decoded.is_none() {
                        tally.failed += 1;
                    }
                    if fast == Fast::Audit {
                        let channels = d.channels();
                        // The old path on its own decoder, never written out.
                        let mut old_pcm = Vec::new();
                        let old = shadow[stream]
                            .as_mut()
                            .and_then(|old| decode_old(old, &mut old_pcm, packet).ok());
                        let new_pcm = decoded.map_or(&[][..], |n| &room[..n * channels]);
                        let old_pcm = old.map_or(&[][..], |n| &old_pcm[..n * channels]);
                        let mut one = Audit::default();
                        one.compare(decoded, old, new_pcm, old_pcm);
                        audit.add(&one);
                        compared.add(&one);
                        decoded_twice(tally, history, seen, stream, packet);
                    }
                }
                return result;
            }
            None => result.error = INVALID_STREAM,
        },
    }
    tally.other_ns += began.elapsed().as_nanos() as u64;
    result
}

/// A stream's digest when its decoder is new ([`Decoders::history`]).
fn new_history(channels: u32) -> u64 {
    0x9E37_79B9_7F4A_7C15 ^ u64::from(channels)
}

/// [`Fast::Audit`]: counts `packet` on `stream` as decoded twice if a
/// decoder in the same state decoded it before (since the last thousands of
/// packets), and moves the stream's digest on.
fn decoded_twice(tally: &mut Tally, history: &mut [u64], seen: &mut HashMap<u64, u32>, stream: usize, packet: &[u8]) {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    history[stream].hash(&mut h);
    packet.hash(&mut h);
    let key = h.finish();
    let after = key.rotate_left(17) ^ 0x5851_F42D_4C95_7F2D;
    if let Some(&other) = seen.get(&key) {
        tally.twice += 1;
        if other as usize != stream && history.get(other as usize) == Some(&after) {
            tally.twins += 1;
        }
    }
    if seen.len() >= 1 << 16 {
        seen.clear();
    }
    seen.insert(key, stream as u32);
    history[stream] = after;
}

/// The packet of a process command in the title's memory, decoded the way
/// it always was: into `pcm` made 120 ms long and zeroed (the decoder is
/// not relied on to write every sample it is given room for). Frames
/// decoded.
fn decode_old(decoder: &mut OpusDecoder, pcm: &mut Vec<f32>, packet: &[u8]) -> Result<usize, opus_pure::Error> {
    let channels = decoder.channels();
    pcm.clear();
    pcm.resize(MAX_FRAMES * channels, 0.0);
    decoder.decode(packet, MAX_FRAMES, &mut pcm[..])
}

/// Decodes one packet (`packet`, the command's own or a copy of it) into the
/// command's output buffer, keeping the frames from `first_frame` on, at most
/// `frame_count` of them. `pcm`: room for the decoder's output, kept by the
/// caller between packets. Frames decoded, `None` where it failed.
fn process(
    decoder: &mut OpusDecoder,
    pcm: &mut Vec<f32>,
    options: u32,
    command: &Process,
    packet: Option<&[u8]>,
    result: &mut ApuResult,
) -> Option<usize> {
    let channels = decoder.channels();
    let (input, input_length) = (command.input, command.input_length);
    let output = command.output;
    result.input = input;
    result.input_length = input_length;
    result.output = output;
    let Some(packet) = packet else {
        result.error = E_INVALIDARG;
        return None;
    };
    let decoded = match decode_old(decoder, pcm, packet) {
        Ok(n) => n,
        Err(_) => {
            result.error = BAD_PACKET;
            return None;
        }
    };
    write_out(&pcm[..], decoded, channels, options, command, result, false);
    Some(decoded)
}

/// The decoded samples of packets, by the decoder state they were decoded
/// from ([`Fast::On`]).
///
/// An Opus decoder's output is a function of its state and the packet, and
/// its state a function of its channel count and the packets it was given
/// since it was made or reset (a decoder let go and reset is a new one:
/// `reset_state`). The title starts the same sounds again and again (about
/// 300 activations a second in the club, a third of the packets decoded
/// from a state and with a packet that some stream decoded before), so the
/// states are kept as a tree: a root per channel count, a node per packet
/// decoded after its parent's state, holding its samples. A stream whose
/// next packet is a child of the node it stands at takes the child's
/// samples and does not decode; its decoder falls behind, holding the
/// packets it has not decoded ([`Decoders::behind`]), and catches up (decodes
/// them, the samples thrown away) when a packet is not in the tree; past
/// [`behind_most`] packets behind it decodes the oldest at each packet; a
/// stream let go or reset while behind never decodes them. Nodes are told apart by slot and generation,
/// never by a digest alone: a child is found by a digest and then compared
/// whole (parent and packet bytes), so a sample is never taken from another
/// state. Nodes are let go by a clock when the tree is over its budget
/// ([`cache_bytes`]); a child of a node let go stays valid (its parent's
/// reference is never reused).
struct Cache {
    nodes: Vec<Node>,
    /// Digest of (parent, packet) -> slot.
    index: HashMap<u64, u32>,
    free: Vec<u32>,
    hand: usize,
    bytes: usize,
    budget: usize,
    /// Packets taken from it, since it was made.
    taken: u64,
}

/// A state in the tree: a node's slot and generation, or a root (slot
/// `u32::MAX`, the channel count as generation).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Ref {
    slot: u32,
    generation: u32,
}

impl Ref {
    fn root(channels: usize) -> Ref {
        Ref { slot: u32::MAX, generation: channels as u32 }
    }
}

struct Node {
    generation: u32,
    live: bool,
    used: bool,
    parent: Ref,
    key: u64,
    packet: Arc<[u8]>,
    /// The decoded frames, interleaved.
    pcm: Box<[f32]>,
    frames: u32,
}

/// What a node costs beside its samples and packet.
const NODE_BYTES: usize = 96;

/// `VICTORY_APU_CACHE_MB` (64; 0: no cache), read once.
fn cache_bytes() -> usize {
    static BYTES: OnceLock<usize> = OnceLock::new();
    *BYTES.get_or_init(|| {
        std::env::var("VICTORY_APU_CACHE_MB").ok().and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(64) << 20
    })
}

/// `VICTORY_APU_BEHIND` (32, at least 1): packets a decoder may be behind;
/// all of them are decoded at the call that catches up (32: about 0.7 ms
/// on the title's thread at once).
fn behind_most() -> usize {
    static MOST: OnceLock<usize> = OnceLock::new();
    *MOST.get_or_init(|| {
        std::env::var("VICTORY_APU_BEHIND").ok().and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(32).max(1)
    })
}

fn node_key(parent: Ref, packet: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    parent.slot.hash(&mut h);
    parent.generation.hash(&mut h);
    packet.hash(&mut h);
    h.finish()
}

impl Cache {
    fn new(budget: usize) -> Self {
        Cache { nodes: Vec::new(), index: HashMap::new(), free: Vec::new(), hand: 0, bytes: 0, budget, taken: 0 }
    }

    /// The child of `parent` for `packet`, compared whole.
    fn find(&mut self, parent: Ref, packet: &[u8]) -> Option<u32> {
        if self.nodes.is_empty() {
            return None;
        }
        let slot = *self.index.get(&node_key(parent, packet))?;
        let node = &mut self.nodes[slot as usize];
        if node.live && node.parent == parent && *node.packet == *packet {
            node.used = true;
            self.taken += 1;
            Some(slot)
        } else {
            None
        }
    }

    fn refer(&self, slot: u32) -> Ref {
        Ref { slot, generation: self.nodes[slot as usize].generation }
    }

    /// Keeps `pcm` (`frames` decoded from `parent` with `packet`) as a node;
    /// its reference, or `None` where it is not kept (over the budget, or
    /// the digest taken by another node).
    fn insert(&mut self, parent: Ref, packet: &[u8], pcm: &[f32], frames: usize, tally: &mut Tally) -> Option<Ref> {
        let size = pcm.len() * 4 + packet.len() + NODE_BYTES;
        if size > self.budget {
            return None;
        }
        let key = node_key(parent, packet);
        if self.index.contains_key(&key) {
            return None;
        }
        while self.bytes + size > self.budget {
            if !self.evict_one(tally) {
                return None;
            }
        }
        let slot = match self.free.pop() {
            Some(slot) => slot,
            None => {
                self.nodes.push(Node {
                    generation: 0,
                    live: false,
                    used: false,
                    parent,
                    key,
                    packet: Arc::from(&[][..]),
                    pcm: Box::from(&[][..]),
                    frames: 0,
                });
                (self.nodes.len() - 1) as u32
            }
        };
        let node = &mut self.nodes[slot as usize];
        node.live = true;
        node.used = false;
        node.parent = parent;
        node.key = key;
        node.packet = Arc::from(packet);
        if node.pcm.len() == pcm.len() {
            node.pcm.copy_from_slice(pcm);
        } else {
            node.pcm = Box::from(pcm);
        }
        node.frames = frames as u32;
        self.bytes += size;
        self.index.insert(key, slot);
        tally.inserted += 1;
        Some(Ref { slot, generation: node.generation })
    }

    /// Lets one node go (the clock: one not used since the hand last
    /// passed). False where none is left.
    fn evict_one(&mut self, tally: &mut Tally) -> bool {
        let n = self.nodes.len();
        for _ in 0..2 * n + 1 {
            if n == 0 {
                return false;
            }
            let at = self.hand % n;
            self.hand = at + 1;
            let node = &mut self.nodes[at];
            if !node.live {
                continue;
            }
            if node.used {
                node.used = false;
                continue;
            }
            node.live = false;
            node.generation = node.generation.wrapping_add(1);
            self.bytes -= node.pcm.len() * 4 + node.packet.len() + NODE_BYTES;
            node.packet = Arc::from(&[][..]);
            if self.index.get(&node.key) == Some(&(at as u32)) {
                self.index.remove(&node.key);
            }
            self.free.push(at as u32);
            tally.evicted += 1;
            return true;
        }
        false
    }
}

/// [`process`] the fast way ([`Fast::On`]): the samples from the [`Cache`]
/// where the decoder's state and the packet were decoded before (the
/// decoder falls behind), else decoded (after catching up) into the
/// connection's buffer and kept in the cache. `audit`: the samples the
/// title got are left in `pcm` too, for the comparison. Frames decoded,
/// `None` where it failed.
#[allow(clippy::too_many_arguments)]
fn process_cached(
    decoder: &mut OpusDecoder,
    cache: &mut Cache,
    at: &mut Option<Ref>,
    behind: &mut Vec<Arc<[u8]>>,
    pcm: &mut Vec<f32>,
    dirty: &mut usize,
    tally: &mut Tally,
    options: u32,
    command: &Process,
    packet: Option<&[u8]>,
    result: &mut ApuResult,
    audit: bool,
) -> Option<usize> {
    let channels = decoder.channels();
    result.input = command.input;
    result.input_length = command.input_length;
    result.output = command.output;
    let Some(packet) = packet else {
        result.error = E_INVALIDARG;
        return None;
    };
    if let Some(slot) = at.and_then(|parent| cache.find(parent, packet)) {
        let node = &cache.nodes[slot as usize];
        let frames = node.frames as usize;
        write_out(&node.pcm, frames, channels, options, command, result, true);
        behind.push(Arc::clone(&node.packet));
        *at = Some(cache.refer(slot));
        tally.hits += 1;
        // Never more than `behind_most` behind: past it, the oldest is
        // decoded now (one decode, as without the cache), so a miss never
        // has more than that to catch up at once.
        if behind.len() > behind_most() {
            tally.catch_ups_full += 1;
            tally.replayed += 1;
            let oldest = behind.remove(0);
            if decode_room(decoder, pcm, dirty, &oldest).is_err() {
                tally.behind_failed += 1;
                behind.clear();
                *at = None;
            }
        }
        if audit {
            if pcm.len() < MAX_FRAMES * 2 {
                pcm.resize(MAX_FRAMES * 2, 0.0);
            }
            let node = &cache.nodes[slot as usize];
            let n = frames * channels;
            let written = (*dirty).min(pcm.len());
            pcm[..written].fill(0.0);
            pcm[..n].copy_from_slice(&node.pcm[..n]);
            *dirty = n;
        }
        return Some(frames);
    }
    if !behind.is_empty() {
        tally.catch_ups += 1;
        tally.catch_up_most = tally.catch_up_most.max(behind.len() as u64);
        if !catch_up(decoder, behind, pcm, dirty, tally) {
            tally.behind_failed += 1;
            *at = None;
        }
    }
    let Ok(decoded) = decode_room(decoder, pcm, dirty, packet) else {
        result.error = BAD_PACKET;
        // (What a failed decode leaves of the state is not a node.)
        *at = None;
        return None;
    };
    write_out(&pcm[..], decoded, channels, options, command, result, true);
    if let Some(parent) = *at {
        *at = cache.insert(parent, packet, &pcm[..decoded * channels], decoded, tally);
    }
    Some(decoded)
}

/// Decodes `packet` on `decoder` into `pcm` (kept per connection; zero past
/// `dirty` samples, and only those are zeroed again, so the decoder sees
/// what a new zeroed buffer of 120 ms would give it). Frames decoded.
fn decode_room(decoder: &mut OpusDecoder, pcm: &mut Vec<f32>, dirty: &mut usize, packet: &[u8]) -> Result<usize, opus_pure::Error> {
    let channels = decoder.channels();
    if pcm.len() < MAX_FRAMES * 2 {
        pcm.resize(MAX_FRAMES * 2, 0.0);
    }
    let written = (*dirty).min(pcm.len());
    pcm[..written].fill(0.0);
    let decoded = decoder.decode(packet, MAX_FRAMES, &mut pcm[..MAX_FRAMES * channels]);
    // What the decoder may have written: what it says it gave, or (where it
    // failed part way) all of it.
    *dirty = match decoded {
        Ok(n) => n * channels,
        Err(_) => MAX_FRAMES * channels,
    };
    decoded
}

/// A decoder that fell behind decodes the packets it holds, in order, the
/// samples thrown away. False where one failed (it did not when it was
/// decoded first, from the same state; never expected).
fn catch_up(decoder: &mut OpusDecoder, behind: &mut Vec<Arc<[u8]>>, pcm: &mut Vec<f32>, dirty: &mut usize, tally: &mut Tally) -> bool {
    let mut ok = true;
    for packet in behind.drain(..) {
        tally.replayed += 1;
        ok &= decode_room(decoder, pcm, dirty, &packet).is_ok();
    }
    ok
}

/// The kept frames of `decoded` in `pcm` into the command's output, as
/// little-endian floats, interleaved or not; `copy`: interleaved output as
/// one copy (the fast path; the same bytes).
fn write_out(pcm: &[f32], decoded: usize, channels: usize, options: u32, command: &Process, result: &mut ApuResult, copy: bool) {
    let (output, output_length) = (command.output, command.output_length);
    let first = (command.first_frame as usize).min(decoded);
    let frames = (decoded - first)
        .min(command.frame_count as usize)
        .min(output_length as usize / (4 * channels));
    let kept = &pcm[first * channels..(first + frames) * channels];
    let bytes = frames * channels * 4;
    if bytes > 0 {
        // SAFETY: `output` is non-null and holds at least `bytes <= output_length` bytes;
        // writing raw bytes avoids requiring 4-byte alignment on the title's `*mut u8`.
        let out = unsafe { std::slice::from_raw_parts_mut(output, bytes) };
        if options & DEINTERLEAVED_OUTPUT != 0 && channels == 2 {
            let (left, right) = out.split_at_mut(frames * 4);
            let (left, _) = left.as_chunks_mut::<4>();
            let (right, _) = right.as_chunks_mut::<4>();
            for (i, frame) in kept.as_chunks::<2>().0.iter().enumerate() {
                left[i] = frame[0].to_le_bytes();
                right[i] = frame[1].to_le_bytes();
            }
        } else if copy && cfg!(target_endian = "little") {
            // SAFETY: `kept` holds `bytes` bytes; `out` is the title's buffer, not ours.
            unsafe { std::ptr::copy_nonoverlapping(kept.as_ptr().cast::<u8>(), out.as_mut_ptr(), bytes) };
        } else {
            for (dst, &sample) in out.as_chunks_mut::<4>().0.iter_mut().zip(kept) {
                *dst = sample.to_le_bytes();
            }
        }
    }
    result.frames = frames as u32;
    result.output_length = bytes as u32;
}

pub extern "system" fn XApuDequeueResult(handle: *mut Connection, out: *mut ApuResult) -> HRESULT {
    if handle.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: a connection from `XApuConnect`.
    let shared = unsafe { &(*handle).shared };
    let mut state = lock(shared);
    // Not made yet by the decoding thread: the title waits for it here, as
    // it would have waited inside the call that queued it.
    if state.results.is_empty() && state.unmade() > 0 {
        let began = Instant::now();
        while state.results.is_empty() && state.unmade() > 0 {
            state = shared.made.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        METER.waited(began.elapsed());
    }
    let Some(result) = state.results.pop_front() else {
        return PENDING_RESULTS;
    };
    let stream = result.id.stream as usize;
    state.queued[stream] -= 1;
    state.dequeued = state.dequeued.wrapping_add(1);
    // SAFETY: the title passes room for one result.
    unsafe { out.write_unaligned(result) };
    S_OK
}

pub extern "system" fn XApuGetResultCount(handle: *mut Connection, total: *mut u32) -> u32 {
    if handle.is_null() {
        return 0;
    }
    // SAFETY: a connection from `XApuConnect`.
    let state = lock(unsafe { &(*handle).shared });
    if !total.is_null() {
        // SAFETY: optional out parameter.
        unsafe { total.write(state.dequeued) };
    }
    // (Those the thread has not made yet count: each was made inside the
    // call that queued it before, and the dequeue waits for it.)
    (state.results.len() + state.unmade()) as u32
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "apu",
        dlls: &["xapu.dll"],
        exports: vec![
            hle_export!(XApuConnect),
            hle_export!(XApuDisconnect),
            hle_export!(XApuEnqueueCommand),
            hle_export!(XApuDequeueResult),
            hle_export!(XApuGetResultCount),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opus_pure::{Application, OpusEncoder};

    fn id(kind: u32, stream: u32) -> CommandId {
        CommandId {
            kind,
            stream,
            sequence: 7,
            options: 0,
            context: 0x1234,
        }
    }

    /// Both ways: decoded at the call, and by the decoding thread
    /// (`VICTORY_APU_DECODE_THREAD`), which the title must not tell apart.
    #[test]
    fn decodes_opus_as_the_title_drives_it() {
        for fast in [Fast::Off, Fast::On, Fast::Audit] {
            decodes_opus_as_the_title_drives_it_with(false, fast);
            decodes_opus_as_the_title_drives_it_with(true, fast);
        }
    }

    fn decodes_opus_as_the_title_drives_it_with(threaded: bool, fast: Fast) {
        assert_eq!(size_of::<ApuResult>(), 0x50);
        // 256 mono/stereo streams, two commands each, as the title connects.
        let input = ConnectInput {
            process: DECODE_OPUS,
            streams: 256,
            commands_per_stream: 2,
            memory: 0x10_4000,
            frames_per_output: 0,
            options: 1,
        };
        let mut output = ConnectOutput {
            memory: std::ptr::null_mut(),
            result_event: std::ptr::null_mut(),
        };
        let mut handle = std::ptr::null_mut();
        assert_eq!(connect(&input, &mut output, &mut handle, threaded, fast), S_OK);
        let base = output.memory.cast::<u8>();

        let activate = Activate {
            id: id(ACTIVATE, 3),
            channels: 2,
            init_length: 0,
            init: std::ptr::null(),
            start_pitch: 1.0,
            processing_length: 0,
            processing: std::ptr::null_mut(),
        };
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const activate).cast(), std::ptr::null_mut()),
            S_OK
        );

        // A 20 ms stereo packet of a 440 Hz tone.
        let tone: Vec<f32> = (0..960 * 2)
            .map(|i| ((i / 2) as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5)
            .collect();
        let mut encoder = OpusEncoder::new(48_000, 2, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();
        // SAFETY: inside the connection memory.
        unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, n) };
        let process = Process {
            id: id(PROCESS, 3),
            pitch_ramp: 0.0,
            target_pitch: 1.0,
            first_frame: 0,
            frame_count: 960,
            input_length: n as u32,
            input: base,
            output_length: 0xf00 * 2,
            output: base.wrapping_add(0x14000),
        };
        let mut total = 0;
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const process).cast(), &mut total),
            S_OK
        );
        assert_eq!(total, 2);
        // Two results queued for stream 3: its queue is full.
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const process).cast(), &mut total),
            QUEUE_FULL
        );
        assert_eq!(XApuGetResultCount(handle, std::ptr::null_mut()), 2);

        let mut result = std::mem::MaybeUninit::<ApuResult>::zeroed();
        assert_eq!(XApuDequeueResult(handle, result.as_mut_ptr()), S_OK);
        // SAFETY: written above.
        let first = unsafe { result.assume_init() };
        let (kind, error, context) = (first.id.kind, first.error, first.id.context);
        assert_eq!((kind, error, context), (ACTIVATE, S_OK, 0x1234));
        assert_eq!(XApuDequeueResult(handle, result.as_mut_ptr()), S_OK);
        // SAFETY: written above.
        let decoded = unsafe { result.assume_init() };
        let (kind, error, frames, length) = (
            decoded.id.kind,
            decoded.error,
            decoded.frames,
            decoded.output_length,
        );
        assert_eq!((kind, error, frames, length), (PROCESS, S_OK, 960, 960 * 8));
        // SAFETY: the decoder wrote 960 stereo frames there.
        let pcm =
            unsafe { std::slice::from_raw_parts(base.wrapping_add(0x14000).cast::<f32>(), 1920) };
        let energy: f32 = pcm.iter().map(|s| s * s).sum::<f32>() / 1920.0;
        assert!(energy > 0.01, "decoded a tone, energy {energy}");
        assert_eq!(
            XApuDequeueResult(handle, result.as_mut_ptr()),
            PENDING_RESULTS
        );
        let mut dequeued = 0;
        assert_eq!(XApuGetResultCount(handle, &mut dequeued), 0);
        assert_eq!(dequeued, 2);

        // A process on a stream that was never activated fails in its result.
        let mut stray = process;
        stray.id.stream = 4;
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const stray).cast(), &mut total),
            S_OK
        );
        assert_eq!(XApuDequeueResult(handle, result.as_mut_ptr()), S_OK);
        // SAFETY: written above.
        let error = unsafe { result.assume_init() }.error;
        assert_eq!(error, INVALID_STREAM);
        assert_eq!(XApuDisconnect(handle), S_OK);
    }

    #[test]
    fn decodes_into_unaligned_output_interleaved_and_deinterleaved() {
        for fast in [Fast::Off, Fast::On, Fast::Audit] {
            decodes_into_unaligned_output_with(false, fast);
            decodes_into_unaligned_output_with(true, fast);
        }
    }

    fn decodes_into_unaligned_output_with(threaded: bool, fast: Fast) {
        let tone: Vec<f32> = (0..960 * 2)
            .map(|i| {
                let phase = (i / 2) as f32 * std::f32::consts::TAU / 48_000.0;
                if i % 2 == 0 {
                    (phase * 440.0).sin() * 0.5
                } else {
                    (phase * 880.0).sin() * 0.25
                }
            })
            .collect();
        let mut encoder = OpusEncoder::new(48_000, 2, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();

        for (options, deinterleaved) in [(0u32, false), (DEINTERLEAVED_OUTPUT, true)] {
            let input = ConnectInput {
                process: DECODE_OPUS,
                streams: 4,
                commands_per_stream: 4,
                memory: 0x4_0000,
                frames_per_output: 0,
                options,
            };
            let mut output = ConnectOutput {
                memory: std::ptr::null_mut(),
                result_event: std::ptr::null_mut(),
            };
            let mut handle = std::ptr::null_mut();
            assert_eq!(connect(&input, &mut output, &mut handle, threaded, fast), S_OK);
            let base = output.memory.cast::<u8>();

            // Invalid channel counts fail cleanly without activating the stream.
            for bad_channels in [0u32, 3, u32::MAX] {
                let bad = Activate {
                    id: id(ACTIVATE, 0),
                    channels: bad_channels,
                    init_length: 0,
                    init: std::ptr::null(),
                    start_pitch: 1.0,
                    processing_length: 0,
                    processing: std::ptr::null_mut(),
                };
                assert_eq!(
                    XApuEnqueueCommand(handle, (&raw const bad).cast(), std::ptr::null_mut()),
                    S_OK
                );
                let mut res = std::mem::MaybeUninit::<ApuResult>::zeroed();
                assert_eq!(XApuDequeueResult(handle, res.as_mut_ptr()), S_OK);
                // SAFETY: written by `XApuDequeueResult`.
                let err = unsafe { res.assume_init() }.error;
                assert_eq!(err, E_INVALIDARG, "channels={bad_channels}");
            }

            // Activate two identical stereo decoders so aligned and unaligned outputs match bit-for-bit.
            for stream in [0u32, 1] {
                let activate = Activate {
                    id: id(ACTIVATE, stream),
                    channels: 2,
                    init_length: 0,
                    init: std::ptr::null(),
                    start_pitch: 1.0,
                    processing_length: 0,
                    processing: std::ptr::null_mut(),
                };
                assert_eq!(
                    XApuEnqueueCommand(handle, (&raw const activate).cast(), std::ptr::null_mut()),
                    S_OK
                );
                let mut res = std::mem::MaybeUninit::<ApuResult>::zeroed();
                assert_eq!(XApuDequeueResult(handle, res.as_mut_ptr()), S_OK);
                // SAFETY: written by `XApuDequeueResult`.
                let err = unsafe { res.assume_init() }.error;
                assert_eq!(err, S_OK);
            }

            // SAFETY: inside the connection memory.
            unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, n) };
            let aligned_out = base.wrapping_add(0x10000);
            let unaligned_out = base.wrapping_add(0x20001); // 1 mod 4: misaligned for f32

            for (stream, out_ptr, frame_count) in [
                (0u32, aligned_out, 960u32),
                (1u32, unaligned_out, 960u32),
                (1u32, base.wrapping_add(0x30003), 0u32), // zero frames at misaligned ptr
            ] {
                let proc_cmd = Process {
                    id: id(PROCESS, stream),
                    pitch_ramp: 0.0,
                    target_pitch: 1.0,
                    first_frame: 0,
                    frame_count,
                    input_length: n as u32,
                    input: base,
                    output_length: 960 * 8,
                    output: out_ptr,
                };
                assert_eq!(
                    XApuEnqueueCommand(handle, (&raw const proc_cmd).cast(), std::ptr::null_mut()),
                    S_OK
                );
                let mut res = std::mem::MaybeUninit::<ApuResult>::zeroed();
                assert_eq!(XApuDequeueResult(handle, res.as_mut_ptr()), S_OK);
                // SAFETY: written by `XApuDequeueResult`.
                let decoded = unsafe { res.assume_init() };
                let (err, frames, len) = (decoded.error, decoded.frames, decoded.output_length);
                assert_eq!((err, frames, len), (S_OK, frame_count, frame_count * 8));
            }

            // SAFETY: both output regions are inside connection memory and hold 960 * 8 bytes.
            let (aligned_bytes, unaligned_bytes) = unsafe {
                (
                    std::slice::from_raw_parts(aligned_out, 960 * 8),
                    std::slice::from_raw_parts(unaligned_out, 960 * 8),
                )
            };
            assert_eq!(
                unaligned_bytes, aligned_bytes,
                "unaligned output must match aligned output (deinterleaved={deinterleaved})"
            );
            let samples: Vec<f32> = unaligned_bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| f32::from_le_bytes(*c))
                .collect();
            let energy: f32 = samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32;
            assert!(
                energy > 0.01,
                "expected decoded tone (deinterleaved={deinterleaved}), energy={energy}"
            );
            assert_eq!(XApuDisconnect(handle), S_OK);
        }
    }

    /// The decoding thread gives what decoding at the call gives: with
    /// two streams' packets queued before any result is dequeued, the same
    /// results in the same order and the same bytes of output, though the
    /// title writes its packet place again after each call; the counts and
    /// the event are as at the call. A connection that goes with results not
    /// dequeued (the thread still at work) goes cleanly.
    #[test]
    fn the_decoding_thread_gives_what_the_call_gave() {
        let mut encoder = OpusEncoder::new(48_000, 2, Application::Audio).unwrap();
        // Eight 20 ms stereo packets of a rising tone.
        let packets: Vec<Vec<u8>> = (0..8)
            .map(|k| {
                let hz = 220.0 + 110.0 * k as f32;
                let tone: Vec<f32> = (0..960 * 2)
                    .map(|i| ((k * 960 + i / 2) as f32 * hz * std::f32::consts::TAU / 48_000.0).sin() * 0.4)
                    .collect();
                let mut packet = [0u8; 1500];
                let n = encoder.encode(&tone, 960, &mut packet).unwrap();
                packet[..n].to_vec()
            })
            .collect();
        let at_call = queued_then_dequeued(false, &packets, true);
        let threaded = queued_then_dequeued(true, &packets, true);
        assert_eq!(at_call, threaded);
        assert_eq!(at_call.0.len(), 10);
        assert!(at_call.0.iter().filter(|r| r.0 == PROCESS).all(|r| r.2 == S_OK && r.3 == 960));
        assert!(at_call.1.iter().any(|&b| b != 0));
        queued_then_dequeued(true, &packets, false);
    }

    /// Activates streams 1 and 2, queues `packets` on them in turns (each
    /// written into one packet place, which is written again after the
    /// call), checks the count and the event after each call, then (with
    /// `dequeue`) dequeues every result. The results (kind, sequence, error,
    /// frames, bytes) and the output bytes, read before the connection goes.
    #[allow(clippy::type_complexity)]
    fn queued_then_dequeued(threaded: bool, packets: &[Vec<u8>], dequeue: bool) -> (Vec<(u32, u32, i32, u32, u32)>, Vec<u8>) {
        use windows_sys::Win32::System::Threading::WaitForSingleObject;
        let input = ConnectInput {
            process: DECODE_OPUS,
            streams: 4,
            commands_per_stream: 8,
            memory: 0x8_0000,
            frames_per_output: 0,
            options: RESULT_EVENT,
        };
        let mut output = ConnectOutput { memory: std::ptr::null_mut(), result_event: std::ptr::null_mut() };
        let mut handle = std::ptr::null_mut();
        assert_eq!(connect(&input, &mut output, &mut handle, threaded, Fast::Off), S_OK);
        let base = output.memory.cast::<u8>();
        let outputs = base.wrapping_add(0x1_0000);
        let mut queued = 0u32;
        for stream in [1u32, 2] {
            let activate = Activate {
                id: id(ACTIVATE, stream),
                channels: 2,
                init_length: 0,
                init: std::ptr::null(),
                start_pitch: 1.0,
                processing_length: 0,
                processing: std::ptr::null_mut(),
            };
            assert_eq!(XApuEnqueueCommand(handle, (&raw const activate).cast(), std::ptr::null_mut()), S_OK);
            queued += 1;
        }
        for (k, packet) in packets.iter().enumerate() {
            // SAFETY: inside the connection memory.
            unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, packet.len()) };
            let mut command = Process {
                id: id(PROCESS, 1 + k as u32 % 2),
                pitch_ramp: 0.0,
                target_pitch: 1.0,
                first_frame: 0,
                frame_count: 960,
                input_length: packet.len() as u32,
                input: base,
                output_length: 960 * 8,
                output: outputs.wrapping_add(k * 960 * 8),
            };
            command.id.options = SIGNAL;
            command.id.sequence = k as u32;
            let mut total = 0;
            assert_eq!(XApuEnqueueCommand(handle, (&raw const command).cast(), &mut total), S_OK);
            queued += 1;
            assert_eq!(total, queued);
            // The packet place is the title's again once the call returned.
            // SAFETY: inside the connection memory.
            unsafe { std::ptr::write_bytes(base, 0xA5, packet.len()) };
            // The event is set at the call (auto-reset: taken here), the
            // result counted.
            // SAFETY: the connection's event.
            assert_eq!(unsafe { WaitForSingleObject(output.result_event, 0) }, 0);
            assert_eq!(XApuGetResultCount(handle, std::ptr::null_mut()), queued);
        }
        let mut results = Vec::new();
        let mut bytes = Vec::new();
        if dequeue {
            for _ in 0..queued {
                let mut result = std::mem::MaybeUninit::<ApuResult>::zeroed();
                assert_eq!(XApuDequeueResult(handle, result.as_mut_ptr()), S_OK);
                // SAFETY: written above.
                let r = unsafe { result.assume_init() };
                results.push((r.id.kind, r.id.sequence, r.error, r.frames, r.output_length));
            }
            let mut result = std::mem::MaybeUninit::<ApuResult>::zeroed();
            assert_eq!(XApuDequeueResult(handle, result.as_mut_ptr()), PENDING_RESULTS);
            let mut dequeued = 0;
            assert_eq!(XApuGetResultCount(handle, &mut dequeued), 0);
            assert_eq!(dequeued, queued);
            // SAFETY: inside the connection memory, written by the decoder.
            bytes = unsafe { std::slice::from_raw_parts(outputs, packets.len() * 960 * 8) }.to_vec();
        }
        assert_eq!(XApuDisconnect(handle), S_OK);
        (results, bytes)
    }

    #[test]
    fn the_switch_reads_off_on_and_audit() {
        // On unless `0` (the default since r32i).
        assert_eq!(parse_fast(None), Fast::On);
        assert_eq!(parse_fast(Some("0")), Fast::Off);
        assert_eq!(parse_fast(Some(" 0 ")), Fast::Off);
        assert_eq!(parse_fast(Some("")), Fast::On);
        assert_eq!(parse_fast(Some("1")), Fast::On);
        assert_eq!(parse_fast(Some(" audit ")), Fast::Audit);
        assert_eq!(parse_fast(Some("yes")), Fast::On);
    }

    /// The audit's arithmetic: the same samples are no difference; one
    /// sample off by `d` is one packet, one sample, `d` largest, and the
    /// signal to difference of the packet's energy against `d` squared;
    /// another frame count or an outcome that differs is a difference of
    /// shape.
    #[test]
    fn the_audit_counts_what_differs() {
        let old: Vec<f32> = (0..1920).map(|i| ((i as f32) * 0.01).sin() * 0.5).collect();
        let mut a = Audit::default();
        a.compare(Some(960), Some(960), &old, &old);
        assert_eq!((a.packets, a.differ, a.samples, a.largest), (1, 0, 0, 0.0));
        assert_eq!(a.snr_db(), f64::INFINITY);
        let mut new = old.clone();
        new[100] += 1e-3;
        a.compare(Some(960), Some(960), &new, &old);
        assert_eq!((a.packets, a.differ, a.shape, a.samples), (2, 1, 0, 1));
        assert!((a.largest - 1e-3).abs() < 1e-6, "{}", a.largest);
        let energy: f64 = old.iter().map(|&s| f64::from(s) * f64::from(s)).sum::<f64>() * 2.0;
        let expect = 10.0 * (energy / (f64::from(new[100] - old[100]).powi(2))).log10();
        assert!((a.snr_db() - expect).abs() < 1e-6, "{} {expect}", a.snr_db());
        a.compare(Some(960), None, &old, &[]);
        a.compare(Some(480), Some(960), &old[..960], &old);
        assert_eq!((a.packets, a.differ, a.shape), (4, 3, 2));
    }

    /// Packets of the three coding modes, mono and stereo, 10 to 60 ms,
    /// from our own encoder: music (CELT), speech at a low rate (SILK) and
    /// speech at a middle rate (hybrid), with a stretch of silence.
    fn test_streams() -> Vec<(u32, Vec<Vec<u8>>)> {
        use opus_pure::{Bandwidth, Signal};
        let mut seed = 0x1234_5678u32;
        let mut noise = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5
        };
        let mut streams = Vec::new();
        // (channels, application, signal, bitrate, bandwidth, frame sizes)
        let kinds: [(usize, Application, Signal, i32, Option<Bandwidth>, &[usize]); 6] = [
            (2, Application::Audio, Signal::Music, 96_000, None, &[960, 480, 1920]),
            (1, Application::Audio, Signal::Music, 48_000, None, &[960, 240]),
            (1, Application::Voip, Signal::Voice, 12_000, Some(Bandwidth::Wideband), &[960, 2880, 480]),
            (2, Application::Voip, Signal::Voice, 16_000, Some(Bandwidth::Narrowband), &[960, 1920]),
            (1, Application::Voip, Signal::Voice, 28_000, Some(Bandwidth::Fullband), &[960, 480]),
            (2, Application::Voip, Signal::Voice, 40_000, Some(Bandwidth::Superwideband), &[960]),
        ];
        for (k, &(channels, app, signal, rate, bandwidth, sizes)) in kinds.iter().enumerate() {
            let mut encoder = OpusEncoder::new(48_000, channels, app).unwrap();
            encoder.bitrate_bps = rate;
            encoder.signal_type = Some(signal);
            encoder.force_bandwidth = bandwidth;
            let mut packets = Vec::new();
            let mut t = 0usize;
            for p in 0..24 {
                let frames = sizes[p % sizes.len()];
                let silent = (10..13).contains(&p);
                let pcm: Vec<f32> = (0..frames * channels)
                    .map(|i| {
                        let n = (t + i / channels) as f32 / 48_000.0;
                        let hz = 150.0 + 90.0 * k as f32 + 40.0 * (n * 3.0).sin();
                        let voice = (n * hz * std::f32::consts::TAU).sin() * (0.3 + 0.2 * (n * 5.0).sin());
                        let side = if i % channels == 1 { (n * 1234.0).sin() * 0.1 } else { 0.0 };
                        if silent { 0.0 } else { voice + side + noise() * 0.05 }
                    })
                    .collect();
                t += frames;
                let mut packet = [0u8; 1500];
                let n = encoder.encode(&pcm, frames, &mut packet).unwrap();
                packets.push(packet[..n].to_vec());
            }
            streams.push((channels as u32, packets));
        }
        streams
    }

    /// Drives `streams` through one connection: each on its stream, the
    /// packets in turns across the streams, some with a head skipped or a
    /// short count, the first stream reset half-way, the second let go and
    /// activated again (on a kept decoder in the fast path) for a stream of
    /// the other channel count, then the first again. The results (kind,
    /// error, frames, bytes), the output bytes, and the audit's count.
    #[allow(clippy::type_complexity)]
    fn drive(fast: Fast, threaded: bool, options: u32, streams: &[(u32, Vec<Vec<u8>>)]) -> (Vec<(u32, i32, u32, u32)>, Vec<u8>, Audit, u64) {
        let input = ConnectInput {
            process: DECODE_OPUS,
            streams: 8,
            commands_per_stream: 16,
            memory: 0x100_0000,
            frames_per_output: 0,
            options,
        };
        let mut output = ConnectOutput { memory: std::ptr::null_mut(), result_event: std::ptr::null_mut() };
        let mut handle = std::ptr::null_mut();
        assert_eq!(connect(&input, &mut output, &mut handle, threaded, fast), S_OK);
        let base = output.memory.cast::<u8>();
        let mut out_at = 0x1_0000usize;
        let mut results = Vec::new();
        let run = |command: *const CommandId, results: &mut Vec<(u32, i32, u32, u32)>| {
            assert_eq!(XApuEnqueueCommand(handle, command, std::ptr::null_mut()), S_OK);
            let mut result = std::mem::MaybeUninit::<ApuResult>::zeroed();
            assert_eq!(XApuDequeueResult(handle, result.as_mut_ptr()), S_OK);
            // SAFETY: written above.
            let r = unsafe { result.assume_init() };
            results.push((r.id.kind, r.error, r.frames, r.output_length));
        };
        let activate = |stream: u32, channels: u32| Activate {
            id: id(ACTIVATE, stream),
            channels,
            init_length: 0,
            init: std::ptr::null(),
            start_pitch: 1.0,
            processing_length: 0,
            processing: std::ptr::null_mut(),
        };
        // Stream 0 plays its packets twice over (48), the others theirs.
        let twice: Vec<Vec<u8>> = streams[0].1.iter().chain(&streams[0].1).cloned().collect();
        let mut plan: Vec<(u32, u32, &[Vec<u8>])> =
            streams.iter().enumerate().map(|(s, (c, p))| (s as u32, *c, &p[..])).collect();
        plan[0].2 = &twice;
        // Then stream 1 again with the other stream's packets of the other
        // channel count (a decoder let go is taken for it in the fast path);
        // stream 0 the same 48 again from the start (all from the cache in
        // the fast path, its decoder catching up when 32 are behind); and
        // stream 3 the first 6 of them, then another stream's of the same
        // channel count (a packet not in the cache after 6 that were: the
        // decoder catches up and decodes).
        let other = streams.iter().find(|(c, _)| *c != streams[1].0).unwrap();
        let same = streams.iter().skip(1).find(|(c, _)| *c == streams[0].0).unwrap();
        let diverge: Vec<Vec<u8>> = streams[0].1[..6].iter().chain(&same.1).cloned().collect();
        plan.push((1, other.0, &other.1[..]));
        plan.push((0, streams[0].0, &twice));
        plan.push((3, streams[0].0, &diverge));
        for round in [0..streams.len(), streams.len()..plan.len()] {
            for &(stream, channels, _) in &plan[round.clone()] {
                let command = activate(stream, channels);
                run((&raw const command).cast(), &mut results);
            }
            let longest = plan[round.clone()].iter().map(|p| p.2.len()).max().unwrap();
            for k in 0..longest {
                for &(stream, _, packets) in &plan[round.clone()] {
                    let Some(packet) = packets.get(k) else { continue };
                    if stream == 0 && k == 12 {
                        let reset = id(RESET, 0);
                        run((&raw const reset).cast(), &mut results);
                    }
                    // SAFETY: inside the connection memory.
                    unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, packet.len()) };
                    let command = Process {
                        id: id(PROCESS, stream),
                        pitch_ramp: 0.0,
                        target_pitch: 1.0,
                        first_frame: if k % 5 == 1 { 120 } else if k % 11 == 4 { 6000 } else { 0 },
                        frame_count: if k % 7 == 3 { 100 } else { MAX_FRAMES as u32 },
                        input_length: packet.len() as u32,
                        input: base,
                        output_length: (MAX_FRAMES * 8) as u32,
                        output: base.wrapping_add(out_at),
                    };
                    run((&raw const command).cast(), &mut results);
                    out_at += MAX_FRAMES * 8 + 1;
                }
            }
            for &(stream, _, _) in &plan[round.clone()] {
                let command = id(DEACTIVATE, stream);
                run((&raw const command).cast(), &mut results);
            }
        }
        // A packet that does not parse.
        let command = activate(2, 2);
        run((&raw const command).cast(), &mut results);
        // SAFETY: inside the connection memory.
        unsafe { std::ptr::copy_nonoverlapping([0xFFu8, 0xFF, 0xFF].as_ptr(), base, 3) };
        let bad = Process {
            id: id(PROCESS, 2),
            pitch_ramp: 0.0,
            target_pitch: 1.0,
            first_frame: 0,
            frame_count: 960,
            input_length: 3,
            input: base,
            output_length: 960 * 8,
            output: base.wrapping_add(out_at),
        };
        run((&raw const bad).cast(), &mut results);
        // SAFETY: inside the connection memory.
        let bytes = unsafe { std::slice::from_raw_parts(base.wrapping_add(0x1_0000), out_at - 0x1_0000) }.to_vec();
        // SAFETY: a connection from `connect`.
        let (compared, taken) = {
            let state = lock(unsafe { &(*handle).shared });
            (state.streams.compared, state.streams.cache.taken)
        };
        assert_eq!(XApuDisconnect(handle), S_OK);
        (results, bytes, compared, taken)
    }

    /// Old against new on our encoder's packets of every mode: the same
    /// results and the same bytes, interleaved and not, at the call and on
    /// the decoding thread; the audit compares every packet and finds them
    /// the same.
    #[test]
    fn the_fast_path_gives_the_same_samples() {
        let streams = test_streams();
        let configs: std::collections::BTreeSet<u8> =
            streams.iter().flat_map(|(_, p)| p.iter().map(|p| p[0] >> 3)).collect();
        assert!(configs.iter().any(|&c| c < 12), "SILK packets: {configs:?}");
        assert!(configs.iter().any(|&c| (12..16).contains(&c)), "hybrid packets: {configs:?}");
        assert!(configs.iter().any(|&c| c >= 16), "CELT packets: {configs:?}");
        let packets: usize = streams.iter().map(|s| s.1.len()).sum::<usize>() + streams[0].1.len() * 3 + 6 + 24;
        for options in [0, DEINTERLEAVED_OUTPUT] {
            let (old, old_bytes, _, _) = drive(Fast::Off, false, options, &streams);
            assert!(old.iter().filter(|r| r.0 == PROCESS && r.1 == S_OK).count() >= packets - 2);
            assert!(old.iter().any(|r| r.0 == PROCESS && r.1 == BAD_PACKET));
            assert!(old_bytes.iter().any(|&b| b != 0));
            for (fast, threaded) in [(Fast::On, false), (Fast::On, true), (Fast::Audit, false)] {
                let (new, new_bytes, audit, taken) = drive(fast, threaded, options, &streams);
                // The replay of stream 0 (48) and the head of stream 3 (6)
                // at least; not on the decoding thread, whose cache it is.
                if !threaded {
                    assert!(taken >= 54, "{fast:?}: {taken} packets from the cache");
                }
                assert_eq!(new, old, "{fast:?} threaded {threaded} options {options}");
                assert!(new_bytes == old_bytes, "{fast:?} threaded {threaded} options {options}: bytes differ");
                if fast == Fast::Audit {
                    // Every packet that decoded, and the one that did not.
                    assert!(audit.packets as usize >= packets, "{}", audit.packets);
                    assert_eq!((audit.differ, audit.samples, audit.largest), (0, 0, 0.0));
                }
            }
        }
    }

    /// Not a test: the time of a packet per coding mode, old path against
    /// fast (`cargo test --release -p victory-hle --lib apu_speed -- --ignored --nocapture`).
    #[test]
    #[ignore]
    fn apu_speed() {
        let streams = test_streams();
        let mut out = vec![0u8; MAX_FRAMES * 8];
        for (channels, packets) in &streams {
            for fast in [false, true] {
                let mut decoder = OpusDecoder::new(48_000, *channels as usize).unwrap();
                let (mut pcm, mut dirty) = (Vec::new(), 0usize);
                let mut cache = Cache::new(0);
                let (mut at, mut behind, mut tally) = (None, Vec::new(), Tally::default());
                let began = Instant::now();
                let rounds = 400;
                for _ in 0..rounds {
                    decoder.reset_state().unwrap();
                    for packet in packets {
                        let command = Process {
                            id: id(PROCESS, 0),
                            pitch_ramp: 0.0,
                            target_pitch: 1.0,
                            first_frame: 0,
                            frame_count: MAX_FRAMES as u32,
                            input_length: packet.len() as u32,
                            input: packet.as_ptr(),
                            output_length: out.len() as u32,
                            output: out.as_mut_ptr(),
                        };
                        let mut result = std::mem::MaybeUninit::<ApuResult>::zeroed();
                        // SAFETY: plain data.
                        let result = unsafe { result.assume_init_mut() };
                        if fast {
                            process_cached(
                                &mut decoder, &mut cache, &mut at, &mut behind, &mut pcm, &mut dirty, &mut tally, 0, &command,
                                Some(packet), result, false,
                            );
                        } else {
                            process(&mut decoder, &mut Vec::new(), 0, &command, Some(packet), result);
                        }
                    }
                }
                let us = began.elapsed().as_secs_f64() * 1e6 / (rounds * packets.len()) as f64;
                let configs: std::collections::BTreeSet<u8> = packets.iter().map(|p| p[0] >> 3).collect();
                let bytes = packets.iter().map(Vec::len).sum::<usize>() / packets.len();
                println!("channels {channels} configs {configs:?} {bytes} bytes: {} {us:.2} us a packet", if fast { "fast" } else { "old " });
            }
        }
    }

    /// The cache over its budget lets nodes go by the clock (used ones
    /// last); a node let go is not found, its slot comes back with another
    /// generation, and a child of it stays found under the old reference.
    #[test]
    fn the_cache_lets_go_and_never_mixes_states() {
        let mut tally = Tally::default();
        let pcm = vec![0.25f32; 960];
        let size = 960 * 4 + 3 + NODE_BYTES;
        let mut cache = Cache::new(size * 3);
        let root = Ref::root(1);
        let a = cache.insert(root, b"aaa", &pcm, 960, &mut tally).unwrap();
        let b = cache.insert(a, b"bbb", &pcm, 960, &mut tally).unwrap();
        let c = cache.insert(root, b"ccc", &pcm, 960, &mut tally).unwrap();
        // The same packet under another state is another node.
        assert_eq!(cache.find(root, b"bbb"), None);
        assert_eq!(cache.find(a, b"bbb"), Some(b.slot));
        // `a` and `b` used since: `c` goes first.
        assert_eq!(cache.find(root, b"aaa"), Some(a.slot));
        let d = cache.insert(b, b"ddd", &pcm, 960, &mut tally).unwrap();
        assert_eq!(tally.evicted, 1);
        assert_eq!(cache.find(root, b"ccc"), None);
        assert_eq!(d.slot, c.slot);
        assert_ne!(d.generation, c.generation);
        assert!(cache.bytes <= size * 3);
        // `a` goes too (its use was cleared by the hand); `b` stays found
        // under `a`'s reference.
        let e = cache.insert(root, b"eee", &pcm, 960, &mut tally).unwrap();
        assert_eq!(cache.find(root, b"aaa"), None);
        assert_eq!(cache.find(a, b"bbb"), Some(b.slot));
        assert_eq!(cache.find(b, b"ddd"), Some(d.slot));
        assert_eq!(cache.find(root, b"eee"), Some(e.slot));
        // Nothing kept with no budget.
        assert_eq!(Cache::new(0).insert(root, b"aaa", &pcm, 960, &mut tally), None);
    }
}
