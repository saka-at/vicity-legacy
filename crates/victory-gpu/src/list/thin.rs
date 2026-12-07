//! List calls that only write down their arguments (`VICTORY_THIN=1`); what
//! they mean is worked out by threads of ours, beside the title's.
//!
//! Why: the title makes 45,000 to 60,000 list calls a frame. Each was
//! translated inside the call, 3.5 us of it, 160 to 190 ms of processor time a
//! frame on the title's five recording threads; its own code between the calls
//! is a tenth of that. Nothing else of the title's frame could go on
//! meanwhile: recording took 55 of 65 ms, and behind it the card stood idle
//! for half the frame (timeline waits-3). On the console such a call writes a
//! few words into the list's memory and the card reads them when the list
//! runs. So it is here now: a call appends its arguments (and copies of what
//! they point at) to a stream of words; threads of ours run the stream, call
//! by call and in order, through the list methods there were before, on a list
//! of ours ([`Recording::back`]) that the title never sees. They begin while
//! the title still records (every [`CHUNK`] words are handed over), several
//! lists at a time. A submission goes into the line of submissions
//! (`crate::queue::behind`) as it was made, by the recordings' names; the
//! thread that serves the line goes on with it when they are translated.
//!
//! What may be looked at later than before, and why that is all right: all
//! that the card of the console looks at when the list runs (descriptor heaps,
//! constants, upload memory, indirect arguments): it must stay as it is until
//! the list has run, and no fence behind the list is set before. What D3D12
//! reads at the call is copied at the call: the arrays and structures passed,
//! and the render target and depth views, whose slots may be written again
//! right after. Objects named (pipelines, resources) must live until the list
//! has run; a recording the title resets or releases without submitting it is
//! not run any further.

use super::*;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use crate::descriptor::RtvRecord;
use crate::draw::{IndexView, VertexView};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT;

/// Words after which a stream is handed to the translating threads.
const CHUNK: usize = 1024;

/// Whether list calls are only written down (`VICTORY_THIN=1`; needs the line
/// of submissions, which it turns on).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        wanted() && crate::host::host().is_some() && crate::queue::line_on() && {
            start();
            true
        }
    })
}

/// Whether it is asked for.
pub(crate) fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_THIN").is_some_and(|v| v == "1"))
}

/// What a title list keeps: the recording being written and the words of it
/// not handed over yet.
#[derive(Default)]
pub(super) struct Front {
    recording: Option<Arc<Recording>>,
    words: Vec<u64>,
    closed: bool,
    submitted: bool,
}

impl Drop for Front {
    fn drop(&mut self) {
        self.leave();
    }
}

impl Front {
    /// Lets go of the recording there is: one never submitted is not run any
    /// further.
    fn leave(&mut self) {
        if let Some(recording) = self.recording.take()
            && !self.submitted
        {
            recording.abandoned.store(true, Release);
        }
        // Hardware ray tracing: work of ours never handed over is dropped.
        #[cfg(windows)]
        if crate::hwrt::requested() {
            drop_external(&self.words);
        }
        self.words.clear();
    }

    /// Begins a recording, with `pipeline` bound.
    pub(super) fn begin(&mut self, kind: u32, pipeline: This) {
        self.leave();
        self.recording = Some(Arc::new(Recording::new(kind)));
        self.closed = false;
        self.submitted = false;
        self.put(RESET, &[pipeline as u64]);
    }

    #[inline]
    fn put(&mut self, op: u64, args: &[u64]) {
        if self.closed || self.recording.is_none() {
            return;
        }
        self.words.push(op | (args.len() as u64) << 16);
        self.words.extend_from_slice(args);
        if self.words.len() >= CHUNK {
            self.hand_over();
        }
    }

    /// [`Self::put`] of some words and then the bytes of some things.
    fn put_with(&mut self, op: u64, args: &[u64], blobs: &[&[u8]]) {
        if self.closed || self.recording.is_none() {
            return;
        }
        let at = self.words.len();
        self.words.push(0);
        self.words.extend_from_slice(args);
        for blob in blobs {
            let from = self.words.len();
            self.words.resize(from + blob.len().div_ceil(8), 0);
            // SAFETY: the words just made hold the bytes; plain data.
            unsafe {
                std::ptr::copy_nonoverlapping(blob.as_ptr(), self.words.as_mut_ptr().add(from).cast(), blob.len())
            };
        }
        let len = (self.words.len() - at - 1) as u64;
        self.words[at] = op | len << 16;
        if self.words.len() >= CHUNK {
            self.hand_over();
        }
    }

    fn hand_over(&mut self) {
        let Some(recording) = &self.recording else { return };
        if self.words.is_empty() {
            return;
        }
        let fresh = held(&WORDS).pop().unwrap_or_else(|| Vec::with_capacity(CHUNK + 256));
        let words = std::mem::replace(&mut self.words, fresh);
        CHUNKS.fetch_add(1, Relaxed);
        if late_look() {
            recording.handed.fetch_add(1, Relaxed);
        }
        let schedule = {
            let mut inner = held(&recording.inner);
            inner.chunks.push_back(words);
            recording.waiting.store(inner.chunks.len() as u64, Relaxed);
            !std::mem::replace(&mut inner.scheduled, true)
        };
        if schedule {
            recording.queued_at.store(micros_now(), Relaxed);
            {
                let mut ready = held(&READY);
                if oldest_on() {
                    put_by_serial(&mut ready, recording.clone(), |r| r.serial);
                } else {
                    ready.push_back(recording.clone());
                }
            }
            WORK.notify_one();
        }
    }

    fn close(&mut self) {
        if self.closed {
            return;
        }
        self.put(CLOSE, &[]);
        self.closed = true;
        self.hand_over();
    }
}

/// Streams' memory to use again.
static WORDS: Mutex<Vec<Vec<u64>>> = Mutex::new(Vec::new());
/// Recordings with words to translate.
static READY: Mutex<VecDeque<Arc<Recording>>> = Mutex::new(VecDeque::new());
/// Recordings the title submitted that wait to be translated, in the order
/// it submitted them: taken before any in [`READY`] (`VICTORY_THIN_URGENT`,
/// on; `0`: in the order their words came, as before). The submitting thread
/// stands at the first of them; a list still being recorded can wait. (Kept
/// under [`READY`]'s lock.)
static URGENT: Mutex<VecDeque<Arc<Recording>>> = Mutex::new(VecDeque::new());

fn urgent_on() -> bool {
    crate::toggled!("VICTORY_THIN_URGENT")
}

/// How many recordings wait in [`URGENT`] (kept under its lock, read without
/// it): whether a thread on a list not submitted yet has something more
/// pressing to do ([`yield_on`]).
static URGENT_LEN: AtomicU64 = AtomicU64::new(0);

/// The title submitted `recording`: if it waits among [`READY`], it is
/// translated before them.
fn hurry(recording: &Arc<Recording>) {
    if !urgent_on() {
        return;
    }
    let mut ready = held(&READY);
    if let Some(at) = ready.iter().position(|r| Arc::ptr_eq(r, recording))
        && let Some(r) = ready.remove(at)
    {
        let mut urgent = held(&URGENT);
        urgent.push_back(r);
        URGENT_LEN.store(urgent.len() as u64, Relaxed);
        HURRIED.fetch_add(1, Relaxed);
    }
}

/// Whether the lists the submitting thread stands at are looked into
/// (`VICTORY_LATE_LOOK=1`; off: nothing of it is noted). For each list it
/// stood at: how long, how far it was when the title submitted it, how long
/// it then waited for a thread and was translated, the locks waited for in
/// that time, and what the translating threads did when it began to stand;
/// one line a second ([`late_line`]). Read once.
fn late_look() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_LATE_LOOK"))
}

/// Whether a thread translating a list the title has not submitted yet
/// leaves it between two chunks when a submitted one waits for a thread
/// (`VICTORY_THIN_YIELD=1`; off: as before, a thread stays with a list for as
/// long as it has words). The submitting thread needs the submitted lists in
/// the order they were submitted, and a list not submitted yet only after all
/// of those; yet in the club 85 % of the time submitted lists were late was
/// spent waiting for a thread (run ab128 club q4: 561 of 669 ms a frame,
/// summed over the lists), and a thread that took a list still being recorded
/// stayed with it for as long as it had words. A list's chunks are still
/// translated in order, one thread
/// at a time: the list goes back to the front of [`READY`], still scheduled,
/// and the next chunk may go to another thread, as it could before. Read once.
fn yield_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_THIN_YIELD"))
}

/// Whether the recordings not submitted yet are taken by the translating
/// threads in the order they were begun (`VICTORY_THIN_OLDEST=1`; off: as
/// before, in the order they came to have words to translate). A recording
/// that ran out of words while the title still writes it went to the back of
/// [`READY`] each time its next chunk came, behind every list begun after it;
/// yet the title submits its lists about in the order it begins them, and the
/// submitting thread needs them in the order they are submitted. A long list,
/// written over much of the frame, was so translated last of all and stood
/// in the line's way. Each list's chunks are translated in order, one thread
/// at a time, as before; only which list a free thread takes changes. Read
/// once.
fn oldest_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_THIN_OLDEST"))
}

/// The serial of the next recording begun ([`Recording::serial`]).
static SERIALS: AtomicU64 = AtomicU64::new(1);

/// [`oldest_on`]: `item` goes into `line` before the first of a higher serial
/// (after those of its own and lower), so that the line stays in the order of
/// serials when it was.
fn put_by_serial<T>(line: &mut VecDeque<T>, item: T, serial: impl Fn(&T) -> u64) {
    let mine = serial(&item);
    // (From the back: a new list's chunk most often goes last.)
    let at = line.iter().rposition(|t| serial(t) <= mine).map_or(0, |at| at + 1);
    line.insert(at, item);
}

/// Whether a free translating thread takes, among the submitted lists
/// waiting for a thread (and if none, among the others), the one with the
/// most words waiting, when that is [`LONG_CHUNKS`] chunks or more
/// (`VICTORY_THIN_LONG=1`; off: as before, the first of them). The list the
/// submitting thread stood at longest in the club was a direct list of some
/// 2,200 calls handed over whole at its submission, which then waited 13-15
/// ms for a thread behind short lists and took 23-29 ms to translate, one
/// thread at a time (run lateA-ctl-1); the short ones ahead of it are done
/// by the other threads meanwhile. A long list started first ends first.
/// Only which list a free thread takes changes: each list's chunks are
/// translated in order, one thread at a time, and the lists are still sent
/// in the order they were submitted. Read once.
fn long_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_THIN_LONG"))
}

/// [`long_on`]: chunks waiting from which a list counts as long.
const LONG_CHUNKS: u64 = 4;

/// [`long_on`]: takes from `line` the first of those with the most chunks
/// waiting (`waiting`) if that is [`LONG_CHUNKS`] or more, else its first.
fn take_longest<T>(line: &mut VecDeque<T>, waiting: impl Fn(&T) -> u64) -> Option<T> {
    let mut best: Option<(usize, u64)> = None;
    for (at, t) in line.iter().enumerate() {
        let w = waiting(t);
        if w >= LONG_CHUNKS && best.is_none_or(|(_, most)| w > most) {
            best = Some((at, w));
        }
    }
    match best {
        Some((at, _)) => line.remove(at),
        None => line.pop_front(),
    }
}

/// Whether the list the submitting thread stands at goes first among those
/// waiting for a thread, with the other lists of its submission not
/// translated yet behind it (`VICTORY_THIN_NEED=1`; off: as before, in the
/// order they were submitted, whatever queue they belong to). Read once.
fn need_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_THIN_NEED"))
}

/// Whether the thread translating the list the submitting thread stands at
/// runs at "highest" until it leaves that list (`VICTORY_THIN_BOOST=1`; off:
/// as before, all translators alike). The processors are shared with the
/// title's threads (some of them above normal) and our other pools: the one
/// list the frame waits for was translated in pieces between them, and a
/// thread holding a lock it needs could be off the processor (waits for a
/// descriptor slot's lock of up to 6.7 ms, run ab128 club q4). Read once.
fn boost_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_THIN_BOOST"))
}

/// Per translating thread (by [`lane`]): what it is on (0 nothing, 1 a list
/// not submitted yet, 2 a submitted one), for [`stood_begin`].
static WORKER_ON: [std::sync::atomic::AtomicU8; 33] = [const { std::sync::atomic::AtomicU8::new(0) }; 33];
/// Per translating thread: a handle of it that can set its priority (0:
/// none), the priority it had when it began, and whether it was raised
/// ([`boost_on`]).
static WORKER_HANDLE: [std::sync::atomic::AtomicUsize; 33] = [const { std::sync::atomic::AtomicUsize::new(0) }; 33];
static WORKER_BASE: [std::sync::atomic::AtomicI32; 33] = [const { std::sync::atomic::AtomicI32::new(0) }; 33];
static WORKER_BOOSTED: [AtomicBool; 33] = [const { AtomicBool::new(false) }; 33];
/// How many threads translate lists.
static THREADS: AtomicU64 = AtomicU64::new(0);

/// Since the last line ([`late_line`]), each time the submitting thread
/// began to stand at a list: the times, the list waiting for a thread, being
/// translated, neither; the lists waiting for a thread before it; the
/// translating threads with nothing to do, on lists not submitted, on
/// submitted ones; lists moved to the front ([`need_on`]); threads raised
/// ([`boost_on`]); lists left between chunks ([`yield_on`]); and the
/// microseconds it then stood, by what the list was doing when it began
/// (waiting for a thread, being translated, neither): the samples above
/// counted once a stand, these weighed by how long it lasted.
static LOOKS: [AtomicU64; 14] = [const { AtomicU64::new(0) }; 14];
const LOOK_TIMES: usize = 0;
const LOOK_QUEUED: usize = 1;
const LOOK_RUNNING: usize = 2;
const LOOK_NEITHER: usize = 3;
const LOOK_AHEAD: usize = 4;
const LOOK_IDLE: usize = 5;
const LOOK_UNSUBMITTED: usize = 6;
const LOOK_SUBMITTED: usize = 7;
const LOOK_MOVED: usize = 8;
const LOOK_BOOSTED: usize = 9;
const LOOK_YIELDED: usize = 10;
/// [`LOOK_QUEUED`]..=[`LOOK_NEITHER`] weighed by the stand's microseconds:
/// at `LOOK_US - LOOK_QUEUED + state`.
const LOOK_US: usize = 11;

/// Since the last line, of the lists the submitting thread stood at, once
/// each when it is seen translated ([`critical_done`]); the indices below.
static CRIT: [AtomicU64; CRIT_LEN] = [const { AtomicU64::new(0) }; CRIT_LEN];
/// Lists.
const C_LISTS: usize = 0;
/// Microseconds the submitting thread stood at them.
const C_STOOD: usize = 1;
/// From their submission to their end of translation.
const C_LATE: usize = 2;
/// Of that, waiting for a thread, and translating (of which waiting for
/// locks).
const C_QUEUED: usize = 3;
const C_BUSY: usize = 4;
const C_LOCKS: usize = 5;
/// Calls in all, and translated after their submission.
const C_CALLS: usize = 6;
const C_CALLS_AFTER: usize = 7;
/// Times a thread took them after their submission.
const C_PICKS: usize = 8;
/// How many had a thread on them when they were submitted.
const C_RAN: usize = 9;
/// From their submission to the first time the submitting thread stood at
/// them, and from then to their end.
const C_AGE: usize = 10;
const C_EXPOSED: usize = 11;
/// Before their submission: microseconds they waited for a thread.
const C_QUEUED_BEFORE: usize = 12;
/// Chunks of their words not translated when they were submitted, and in all.
const C_PENDING: usize = 13;
const C_CHUNKS: usize = 14;
/// Microseconds stood at them by why they were late (one of the three, by
/// what took most of their time after their submission): waiting for a
/// thread; translating with a quarter or more of it waiting for locks;
/// translating.
const C_WHY_QUEUED: usize = 15;
const C_WHY_LOCKS: usize = 16;
const C_WHY_BUSY: usize = 17;
/// The most stood at one.
const C_MOST: usize = 18;
const CRIT_LEN: usize = 19;
/// The one stood at longest since the last line ([`CRIT`]).
static CRIT_WORST: Mutex<Option<Critical>> = Mutex::new(None);

/// What is known of a list the submitting thread stood at, when it is seen
/// translated ([`critical_done`]); microseconds.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
struct Critical {
    stood: u64,
    late: u64,
    queued: u64,
    busy: u64,
    waited: u64,
    calls: u64,
    calls_after: u64,
    picks: u64,
    ran: bool,
    age: u64,
    exposed: u64,
    queued_before: u64,
    pending: u64,
    chunks: u64,
    kind: u32,
    worker: usize,
}

impl Critical {
    /// Why it was late, by what took most of its time after its submission:
    /// [`C_WHY_QUEUED`], [`C_WHY_LOCKS`] or [`C_WHY_BUSY`].
    fn why(&self) -> usize {
        if self.queued >= self.busy {
            C_WHY_QUEUED
        } else if self.waited * 4 >= self.busy {
            C_WHY_LOCKS
        } else {
            C_WHY_BUSY
        }
    }
}

std::thread_local! {
    /// On the submitting thread: the list it stands at now ([`stood_begin`])
    /// and what it was doing then (`LOOK_QUEUED`..=`LOOK_NEITHER`).
    static BLOCKER: std::cell::RefCell<Option<(Arc<Recording>, usize)>> = const { std::cell::RefCell::new(None) };
    /// The lists it stood at that were not seen translated yet (a few).
    static STOOD_AT: std::cell::RefCell<Vec<Arc<Recording>>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Whether the submitting thread tells [`stood_begin`] and [`stood_end`].
pub(crate) fn stood_told() -> bool {
    late_look() || need_on() || boost_on()
}

/// The submitting thread begins to stand at the submission of `recordings`,
/// none of them free to go: the first not translated is what it waits for.
/// Notes what that list and the translators are doing ([`late_look`]), puts
/// it first among those waiting for a thread ([`need_on`]), or raises the
/// thread translating it ([`boost_on`]).
pub(crate) fn stood_begin(recordings: &[Arc<Recording>]) {
    if !(late_look() || need_on() || boost_on()) {
        return;
    }
    if late_look() {
        critical_sweep();
    }
    let Some(r) = recordings.iter().find(|r| !r.done()) else {
        return;
    };
    let worker = r.on.load(Relaxed);
    if late_look() {
        LOOKS[LOOK_TIMES].fetch_add(1, Relaxed);
        if r.stood_at.load(Relaxed) == 0 {
            r.stood_at.store(micros_now(), Relaxed);
            STOOD_AT.with(|s| {
                let mut s = s.borrow_mut();
                // (Bounded: one never seen translated is let go of.)
                if s.len() >= 64 {
                    s.remove(0);
                }
                s.push(r.clone());
            });
        }
        let threads = (THREADS.load(Relaxed) as usize).min(32);
        for on in &WORKER_ON[1..=threads] {
            LOOKS[match on.load(Relaxed) {
                1 => LOOK_UNSUBMITTED,
                2 => LOOK_SUBMITTED,
                _ => LOOK_IDLE,
            }]
            .fetch_add(1, Relaxed);
        }
    }
    let mut state = LOOK_NEITHER;
    {
        let mut ready = held(&READY);
        let mut urgent = held(&URGENT);
        if let Some(at) = urgent.iter().position(|q| Arc::ptr_eq(q, r)) {
            state = LOOK_QUEUED;
            LOOKS[LOOK_AHEAD].fetch_add(at as u64, Relaxed);
        } else if ready.iter().any(|q| Arc::ptr_eq(q, r)) {
            state = LOOK_QUEUED;
            LOOKS[LOOK_AHEAD].fetch_add(urgent.len() as u64, Relaxed);
        } else if worker != 0 {
            state = LOOK_RUNNING;
        }
        if need_on() {
            // The submission's lists not translated, in their order, at
            // the front; one being translated stays with its thread.
            let wanted: Vec<&Arc<Recording>> = recordings.iter().filter(|q| !q.done()).collect();
            let moved = put_first(&mut urgent, &mut ready, &wanted, Arc::ptr_eq);
            URGENT_LEN.store(urgent.len() as u64, Relaxed);
            if moved {
                LOOKS[LOOK_MOVED].fetch_add(1, Relaxed);
            }
        }
    }
    if late_look() {
        LOOKS[state].fetch_add(1, Relaxed);
    }
    if boost_on() && state == LOOK_RUNNING {
        boost(worker);
    }
    if late_look() {
        BLOCKER.with(|b| *b.borrow_mut() = Some((r.clone(), state)));
    }
}

/// [`need_on`]: of `wanted`, those waiting in `urgent` or `ready` go to the
/// front of `urgent`, in the order of `wanted` (one found in neither is being
/// translated, or done: left as it is); the rest keep their order. Whether
/// anything moved (not when they stood first in `urgent` in that order).
fn put_first<T>(urgent: &mut VecDeque<T>, ready: &mut VecDeque<T>, wanted: &[&T], same: impl Fn(&T, &T) -> bool) -> bool {
    let mut moved = false;
    let mut taken = Vec::new();
    for &q in wanted {
        if let Some(at) = urgent.iter().position(|u| same(u, q)) {
            // (Each taken from the front: they were first, in this order.)
            moved |= at != 0;
            taken.extend(urgent.remove(at));
        } else if let Some(at) = ready.iter().position(|u| same(u, q)) {
            moved = true;
            taken.extend(ready.remove(at));
        }
    }
    for q in taken.into_iter().rev() {
        urgent.push_front(q);
    }
    moved
}

/// The submitting thread stood `us` microseconds since [`stood_begin`].
pub(crate) fn stood_end(us: u64) {
    if !late_look() {
        return;
    }
    if let Some((r, state)) = BLOCKER.with(|b| b.borrow_mut().take()) {
        r.stood.fetch_add(us, Relaxed);
        LOOKS[LOOK_US - LOOK_QUEUED + state].fetch_add(us, Relaxed);
    }
    critical_sweep();
}

/// Of the lists the submitting thread stood at, those translated now are
/// noted ([`critical_done`]) and let go of.
fn critical_sweep() {
    STOOD_AT.with(|s| {
        s.borrow_mut().retain(|r| {
            if r.done() {
                critical_done(r);
                false
            } else {
                true
            }
        })
    });
}

/// `r`, which the submitting thread stood at, is translated: what is known of
/// it goes into [`CRIT`] (once).
fn critical_done(r: &Recording) {
    let submitted = r.submitted_at.load(Relaxed);
    let first = r.stood_at.load(Relaxed);
    let end = r.finished_at.load(Relaxed);
    if submitted == 0 || first == 0 || end == 0 {
        return;
    }
    let busy = r.busy.load(Relaxed);
    let calls = r.calls.load(Relaxed);
    let c = Critical {
        stood: r.stood.load(Relaxed),
        late: end.saturating_sub(submitted),
        queued: r.queued_after.load(Relaxed),
        busy: busy.saturating_sub(r.at_submit[0].load(Relaxed)),
        waited: r.waited.load(Relaxed).saturating_sub(r.at_submit[1].load(Relaxed)),
        calls,
        calls_after: calls.saturating_sub(r.at_submit[2].load(Relaxed)),
        picks: r.picks_after.load(Relaxed),
        ran: r.ran_at_submit.load(Relaxed),
        age: first.saturating_sub(submitted),
        exposed: end.saturating_sub(first),
        queued_before: r.queued_before.load(Relaxed),
        pending: r.pending_at_submit.load(Relaxed),
        chunks: r.ran_chunks.load(Relaxed),
        kind: r.kind,
        worker: r.last_on.load(Relaxed),
    };
    critical_add(&c);
}

/// [`critical_done`]'s sums.
fn critical_add(c: &Critical) {
    let sums = [
        (C_LISTS, 1),
        (C_STOOD, c.stood),
        (C_LATE, c.late),
        (C_QUEUED, c.queued),
        (C_BUSY, c.busy),
        (C_LOCKS, c.waited),
        (C_CALLS, c.calls),
        (C_CALLS_AFTER, c.calls_after),
        (C_PICKS, c.picks),
        (C_RAN, u64::from(c.ran)),
        (C_AGE, c.age),
        (C_EXPOSED, c.exposed),
        (C_QUEUED_BEFORE, c.queued_before),
        (C_PENDING, c.pending),
        (C_CHUNKS, c.chunks),
        (c.why(), c.stood),
    ];
    for (i, v) in sums {
        CRIT[i].fetch_add(v, Relaxed);
    }
    CRIT[C_MOST].fetch_max(c.stood, Relaxed);
    let mut worst = held(&CRIT_WORST);
    if (*worst).is_none_or(|w| w.stood < c.stood) {
        *worst = Some(*c);
    }
}

/// Translating thread `worker` runs at "highest" until it leaves its list
/// ([`unboost`]).
fn boost(worker: usize) {
    use windows_sys::Win32::System::Threading::{GetThreadPriority, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
    if worker == 0 || worker > 32 {
        return;
    }
    let handle = WORKER_HANDLE[worker].load(Relaxed);
    if handle == 0 || WORKER_BOOSTED[worker].load(Relaxed) {
        return;
    }
    // (What it runs at now, to go back to: read before it is marked raised,
    // so that [`unboost`] never puts back a priority older than this.)
    // SAFETY: a handle of ours to one of our threads, kept open.
    WORKER_BASE[worker].store(unsafe { GetThreadPriority(handle as _) }, Relaxed);
    if WORKER_BOOSTED[worker].swap(true, AcqRel) {
        return;
    }
    // SAFETY: as above. (Should the thread leave its list just before, it
    // runs raised until it leaves the next one.)
    unsafe { SetThreadPriority(handle as _, THREAD_PRIORITY_HIGHEST) };
    if late_look() {
        LOOKS[LOOK_BOOSTED].fetch_add(1, Relaxed);
    }
}

/// On a translating thread that left its list: back at the priority it had
/// if [`boost`] raised it.
fn unboost() {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};
    let worker = lane();
    if worker == 0 || worker > 32 || !WORKER_BOOSTED[worker].swap(false, AcqRel) {
        return;
    }
    // SAFETY: this thread's own priority.
    unsafe { SetThreadPriority(GetCurrentThread(), WORKER_BASE[worker].load(Relaxed)) };
}

/// For the frame-rate line ([`late_look`]).
fn late_line(frames: f64, pool: f64) {
    let l: Vec<f64> = LOOKS.iter().map(|s| s.swap(0, Relaxed) as f64).collect();
    let c: Vec<f64> = CRIT.iter().map(|s| s.swap(0, Relaxed) as f64).collect();
    let worst = held(&CRIT_WORST).take().unwrap_or_default();
    let looks = l[LOOK_TIMES].max(1.0);
    let lists = c[C_LISTS].max(1.0);
    let ms = |us: f64| us / 1000.0;
    tracing::info!(
        "the lists the line stood at (VICTORY_LATE_LOOK), per frame: {:.1} lists, stood at them {:.2} ms ({:.1} times it began \
         to stand), of that with the list waiting for a thread {:.2} ms, being translated {:.2} ms, neither {:.2} ms; by why \
         each was late (what took most of its time after its submission): waiting for a thread {:.2} ms, translating with a \
         quarter or more waiting for locks {:.2} ms, translating {:.2} ms; when it began to stand: {:.1} submitted lists before \
         it waiting for a thread, the translating threads with nothing to do {:.2}, on lists not submitted {:.2}, on submitted \
         ones {:.2}; of each list stood at, on average: from its submission to translated {:.2} ms, of it waiting for a thread \
         {:.2} ms and translating {:.2} ms ({:.2} ms of that waiting for locks; {:.2} us a call against {:.2} of all lists), \
         {:.0} calls of which {:.0} after its submission, taken by a thread {:.2} times after it, a thread on it when submitted \
         {:.0} %, {:.1} of {:.1} chunks not translated when submitted, before that {:.2} ms waiting for a thread; the line came \
         to it {:.2} ms after its submission and stood {:.2} ms until it was translated; the most stood at one {:.2} ms; moved \
         to the front (VICTORY_THIN_NEED) {:.1}, threads raised (VICTORY_THIN_BOOST) {:.1}, lists not submitted left between \
         chunks (VICTORY_THIN_YIELD) {:.1}; the one stood at longest: {:.2} ms, {:.2} ms from its submission to translated, \
         {:.2} waiting for a thread, {:.2} translating ({:.2} for locks), {} calls, {} of them after its submission, taken {} times \
         after it, a thread on it when submitted: {}, {} of {} chunks not translated then, {:.2} ms waiting for a thread \
         before, the line came {:.2} ms after its submission, a {} list, last on thread {}",
        c[C_LISTS] / frames,
        ms(c[C_STOOD]) / frames,
        l[LOOK_TIMES] / frames,
        ms(l[LOOK_US]) / frames,
        ms(l[LOOK_US + 1]) / frames,
        ms(l[LOOK_US + 2]) / frames,
        ms(c[C_WHY_QUEUED]) / frames,
        ms(c[C_WHY_LOCKS]) / frames,
        ms(c[C_WHY_BUSY]) / frames,
        l[LOOK_AHEAD] / looks,
        l[LOOK_IDLE] / looks,
        l[LOOK_UNSUBMITTED] / looks,
        l[LOOK_SUBMITTED] / looks,
        ms(c[C_LATE]) / lists,
        ms(c[C_QUEUED]) / lists,
        ms(c[C_BUSY]) / lists,
        ms(c[C_LOCKS]) / lists,
        c[C_BUSY] / c[C_CALLS_AFTER].max(1.0),
        pool,
        c[C_CALLS] / lists,
        c[C_CALLS_AFTER] / lists,
        c[C_PICKS] / lists,
        100.0 * c[C_RAN] / lists,
        c[C_PENDING] / lists,
        c[C_CHUNKS] / lists,
        ms(c[C_QUEUED_BEFORE]) / lists,
        ms(c[C_AGE]) / lists,
        ms(c[C_EXPOSED]) / lists,
        ms(c[C_MOST]),
        l[LOOK_MOVED] / frames,
        l[LOOK_BOOSTED] / frames,
        l[LOOK_YIELDED] / frames,
        ms(worst.stood as f64),
        ms(worst.late as f64),
        ms(worst.queued as f64),
        ms(worst.busy as f64),
        ms(worst.waited as f64),
        worst.calls,
        worst.calls_after,
        worst.picks,
        if worst.ran { "yes" } else { "no" },
        worst.pending,
        worst.chunks,
        ms(worst.queued_before as f64),
        ms(worst.age as f64),
        match worst.kind {
            0 => "direct",
            2 => "compute",
            3 => "copy",
            _ => "other",
        },
        worst.worker
    );
}

/// Recordings moved ahead since the last line ([`hurry`]).
static HURRIED: AtomicU64 = AtomicU64::new(0);

std::thread_local! {
    /// This thread translates lists (one of [`start`]'s).
    static TRANSLATOR: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Its number from 1 among them ([`lane`]); 0 on every other thread.
    static LANE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// This thread's number among those that translate lists, from 1; 0 for any
/// other thread.
#[inline]
pub(crate) fn lane() -> usize {
    LANE.get()
}

/// What a translating thread spends its time on besides translating, for the
/// line ([`timed`]): making a texture's host copy, making a buffer's (or a
/// window's), taking staging for an upload, waiting for new memory to be
/// mapped (inside the others), waiting for the buffer maps' locks; and the
/// locks it waited for ([`locked`]): a shard of a heap's queue of textures
/// picked by index, a slot's (`Made`), the map of placed textures, the
/// runtime's changes of mapping (a texture copied back); and read-back
/// buffers made by the driver (it waits for the card's paging there).
#[derive(Clone, Copy)]
pub(crate) enum Cost {
    Texture,
    Buffer,
    Staging,
    Mapped,
    Lock,
    TextureQueue,
    Slot,
    Placed,
    Mapping,
    ReadBack,
    Windows,
}

/// Per [`Cost`]: since the last line, times and microseconds, and the
/// longest.
static COSTS: [[AtomicU64; 3]; 11] = [const { [const { AtomicU64::new(0) }; 3] }; 11];

/// `m` locked, the wait timed as `cost` on a translating thread when it is
/// taken by another ([`timed`]; nothing is timed when it is free).
#[inline]
pub(crate) fn locked<T>(m: &Mutex<T>, cost: Cost) -> std::sync::MutexGuard<'_, T> {
    match m.try_lock() {
        Ok(guard) => guard,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            let _wait = timed(cost);
            held(m)
        }
    }
}

/// Times the scope it lives in, on a translating thread only (and, with
/// `VICTORY_SUBMIT_STAGES`, is a stage of its own there, [`STAGES`]).
pub(crate) struct Timed(Option<(Cost, std::time::Instant, crate::stages::Open)>);

/// Per [`Cost`]: its stage (`VICTORY_SUBMIT_STAGES`), inside "translating
/// list calls"; the locks' waits named apart from the work.
const STAGES: [&str; 11] = [
    "translating: a texture's host copy made",
    "translating: a buffer (or a window) made",
    "translating: staging taken for an upload",
    "translating: waiting for new memory to be mapped",
    "lock: the title buffers' maps (shadow BUFFERS), held by another thread",
    "lock: a heap's texture queue, held by another thread",
    "lock: a descriptor slot (Made), held by another thread",
    "lock: the placed textures, held by another thread",
    "lock: the runtime's changes of mapping, held by another thread",
    "translating: a read-back buffer made by the driver",
    "lock: the windows' map, held by another thread",
];

impl Drop for Timed {
    fn drop(&mut self) {
        if let Some((cost, since, _)) = &self.0 {
            let (cost, since) = (*cost, *since);
            let us = since.elapsed().as_micros() as u64;
            let c = &COSTS[cost as usize];
            c[0].fetch_add(1, Relaxed);
            c[1].fetch_add(us, Relaxed);
            c[2].fetch_max(us, Relaxed);
            if matches!(cost, Cost::Lock | Cost::TextureQueue | Cost::Slot | Cost::Placed | Cost::Mapping | Cost::Windows) {
                WAITED.set(WAITED.get() + us);
            }
        }
    }
}

std::thread_local! {
    /// Microseconds this translating thread waited for the locks [`Timed`]
    /// times, since it began: what of a list's time went to them
    /// ([`LONGEST`]).
    static WAITED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// [`Timed`] for `cost`.
#[inline]
pub(crate) fn timed(cost: Cost) -> Timed {
    Timed(TRANSLATOR.get().then(|| (cost, std::time::Instant::now(), crate::stages::open(STAGES[cost as usize]))))
}

/// Whether this thread translates lists.
#[inline]
pub(crate) fn translating() -> bool {
    TRANSLATOR.get()
}

/// Tests: this thread is taken for one that translates lists.
#[cfg(test)]
pub(crate) fn translate_here(on: bool) {
    TRANSLATOR.set(on);
}

/// The costs' part of the line, per frame.
fn costs_line(frames: f64) -> String {
    const NAMES: [&str; 11] = [
        "textures made",
        "buffers made",
        "staging",
        "mapped waits (inside those)",
        "title buffers map lock waits (shadow BUFFERS)",
        "texture queue lock waits",
        "slot lock waits",
        "placed textures lock waits",
        "mapping lock waits",
        "read-back buffers made",
        "windows map lock waits (shadow LOOSE)",
    ];
    let mut out = String::new();
    for (name, c) in NAMES.iter().zip(&COSTS) {
        let (n, us, most) = (c[0].swap(0, Relaxed), c[1].swap(0, Relaxed), c[2].swap(0, Relaxed));
        if !out.is_empty() {
            out.push_str(", ");
        }
        out.push_str(&format!(
            "{name} {:.1} in {:.2} ms (longest {:.1} ms)",
            n as f64 / frames,
            us as f64 / 1000.0 / frames,
            most as f64 / 1000.0
        ));
    }
    out
}
static WORK: Condvar = Condvar::new();
/// How long a translating thread waits for work before it lets go of what it
/// holds and waits again.
const IDLE: std::time::Duration = std::time::Duration::from_millis(250);
/// Lists of ours nobody uses, closed.
static BACKS: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// For the lists' places on the memory line: lists of ours parked in
/// [`BACKS`], and how many of them hold a host list.
pub(crate) fn backs_parked() -> (usize, usize) {
    let backs = held(&BACKS);
    // SAFETY: lists of ours nobody uses while they are there (taken out
    // under the lock).
    let hosts = backs.iter().filter(|&&back| unsafe { (*(back as *const List)).host.is_some() }).count();
    (backs.len(), hosts)
}
/// Since the last line of the log: streams handed over; calls translated and
/// the microseconds that took (all threads), recordings translated, and
/// recordings let go of in the middle.
static CHUNKS: AtomicU64 = AtomicU64::new(0);
static STATS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// Since the last line: recordings the title submitted before they were
/// translated, the microseconds they were late in all, the most of one: what
/// the submitting thread can have stood waiting for us (the card's line
/// counts it as the title not having submitted).
static LATE: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// For the overlay: [`STATS`] and [`LATE`] as they stand (the line takes
/// them every second); `None` when the line is not made.
pub(crate) fn peek() -> Option<([u64; 4], [u64; 3])> {
    (wanted() && on()).then(|| (STATS.each_ref().map(|s| s.load(Relaxed)), LATE.each_ref().map(|s| s.load(Relaxed))))
}
/// The clock of [`Recording::submitted_at`].
static EPOCH: std::sync::LazyLock<std::time::Instant> = std::sync::LazyLock::new(std::time::Instant::now);

fn micros_now() -> u64 {
    (EPOCH.elapsed().as_micros() as u64).max(1)
}

fn held<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// One recording of a title list: what was written of it and not translated
/// yet, and the list of ours it goes to.
pub(crate) struct Recording {
    kind: u32,
    /// In the order recordings were begun ([`oldest_on`]).
    serial: u64,
    /// Chunks of its words handed over and not taken by a thread yet (kept
    /// under `inner`'s lock, read without it: [`long_on`]).
    waiting: AtomicU64,
    inner: Mutex<Inner>,
    /// Translated to its end.
    done: AtomicBool,
    moved: Condvar,
    abandoned: AtomicBool,
    /// When the title submitted it ([`micros_now`]; 0: not yet).
    submitted_at: AtomicU64,
    /// When it last went among the recordings waiting for a thread
    /// ([`micros_now`]; 0: never), for [`QUEUED`].
    queued_at: AtomicU64,
    /// Microseconds its translation took so far, calls translated, and when
    /// its first words began to be translated (0: not yet): [`LONGEST`].
    busy: AtomicU64,
    calls: AtomicU64,
    began: AtomicU64,
    /// Of that: draws, dispatches and indirect executions translated, and
    /// microseconds its threads waited for locks meanwhile ([`WAITED`]).
    work: AtomicU64,
    waited: AtomicU64,
    /// Claimed once by an R2 `SubmissionPrep` (prevents background inspection
    /// if the same recording is ever submitted twice without reset).
    prep_claimed: AtomicBool,
    /// The translating thread on it now ([`lane`]; 0: none).
    on: std::sync::atomic::AtomicUsize,
    /// For [`late_look`]: its time translating, its waits for locks and its
    /// calls when the title submitted it; whether a thread was on it then;
    /// after it, the microseconds it waited for a thread and the times one
    /// took it; microseconds the submitting thread stood at it; when it first
    /// did ([`micros_now`]; 0: never).
    at_submit: [AtomicU64; 3],
    ran_at_submit: AtomicBool,
    queued_after: AtomicU64,
    picks_after: AtomicU64,
    stood: AtomicU64,
    stood_at: AtomicU64,
    /// Also for [`late_look`]: microseconds it waited for a thread before it
    /// was submitted; chunks of words handed over and translated; of those
    /// not translated when it was submitted; when it was translated to its
    /// end ([`micros_now`]; 0: not yet), and by which thread ([`lane`]).
    queued_before: AtomicU64,
    handed: AtomicU64,
    ran_chunks: AtomicU64,
    pending_at_submit: AtomicU64,
    finished_at: AtomicU64,
    last_on: std::sync::atomic::AtomicUsize,
}

/// Since the last line, of the recordings translated to their end: the one
/// that took longest to translate (microseconds on its threads, its calls,
/// microseconds from its first words translated to its end), and how many
/// took over [`LONG_LIST_US`]. A recording is translated by one thread at a
/// time, in order: such a list is what the submitting thread waits for
/// while the other threads have nothing to do.
static LONGEST: Mutex<Longest> = Mutex::new(Longest { busy: 0, calls: 0, span: 0, work: 0, waited: 0, kind: 0 });

/// What [`LONGEST`] keeps of a recording: microseconds translating, calls,
/// microseconds from its first words to its end, draws and dispatches,
/// microseconds waited for locks, and the kind of list (0 direct, 2 compute,
/// 3 copy).
#[derive(Clone, Copy, Default)]
struct Longest {
    busy: u64,
    calls: u64,
    span: u64,
    work: u64,
    waited: u64,
    kind: u32,
}
static LONG_LISTS: AtomicU64 = AtomicU64::new(0);
const LONG_LIST_US: u64 = 8_000;
/// Since the last line: submitted recordings that waited for a thread
/// (among [`READY`] or [`URGENT`] after their submission), the microseconds
/// they waited in all, the most of one. Waits here are what more threads
/// would take away; the rest of the lateness is translation itself.
static QUEUED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

#[derive(Default)]
struct Inner {
    chunks: VecDeque<Vec<u64>>,
    /// Streams translated (commands may name places in them until the end).
    kept: Vec<Vec<u64>>,
    /// It is among [`READY`] or being translated.
    scheduled: bool,
    /// The title needs the open back list for a synchronous host API call.
    waiting_for_back: bool,
    /// The list of ours (0: none yet).
    back: usize,
    /// That list was closed by the stream.
    closed: bool,
    /// Callbacks invoked once `closed` becomes true (used by R2 / M4 to detect
    /// the exact instant all recordings of a submission finish translating).
    on_done: Vec<Box<dyn FnOnce() + Send>>,
}

impl Recording {
    fn new(kind: u32) -> Self {
        Recording {
            kind,
            serial: SERIALS.fetch_add(1, Relaxed),
            waiting: AtomicU64::new(0),
            inner: Mutex::default(),
            done: AtomicBool::new(false),
            moved: Condvar::new(),
            abandoned: AtomicBool::new(false),
            submitted_at: AtomicU64::new(0),
            queued_at: AtomicU64::new(0),
            busy: AtomicU64::new(0),
            calls: AtomicU64::new(0),
            began: AtomicU64::new(0),
            work: AtomicU64::new(0),
            waited: AtomicU64::new(0),
            prep_claimed: AtomicBool::new(false),
            on: std::sync::atomic::AtomicUsize::new(0),
            at_submit: [const { AtomicU64::new(0) }; 3],
            ran_at_submit: AtomicBool::new(false),
            queued_after: AtomicU64::new(0),
            picks_after: AtomicU64::new(0),
            stood: AtomicU64::new(0),
            stood_at: AtomicU64::new(0),
            queued_before: AtomicU64::new(0),
            handed: AtomicU64::new(0),
            ran_chunks: AtomicU64::new(0),
            pending_at_submit: AtomicU64::new(0),
            finished_at: AtomicU64::new(0),
            last_on: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// Claims exclusive R2 background-planning ownership of this recording's
    /// backing list (returns `false` if already claimed by an earlier submit).
    pub(crate) fn claim_prep(&self) -> bool {
        !self.prep_claimed.swap(true, AcqRel)
    }

    /// Registers `f` to run once this recording finishes translating (or runs
    /// `f` immediately on the calling thread if it is already translated).
    pub(crate) fn on_done(&self, f: impl FnOnce() + Send + 'static) {
        if self.done.load(Acquire) {
            f();
            return;
        }
        let mut inner = held(&self.inner);
        if self.done.load(Acquire) {
            drop(inner);
            f();
            return;
        }
        inner.on_done.push(Box::new(f));
    }

    /// A thread took it to translate: how long it stood waiting for one
    /// after it was submitted ([`QUEUED`]).
    fn picked(&self) {
        let submitted = self.submitted_at.load(Relaxed);
        if submitted == 0 {
            if late_look() {
                let queued = self.queued_at.load(Relaxed);
                if queued != 0 {
                    self.queued_before.fetch_add(micros_now().saturating_sub(queued), Relaxed);
                }
            }
            return;
        }
        let since = submitted.max(self.queued_at.load(Relaxed));
        let waited = micros_now().saturating_sub(since);
        QUEUED[0].fetch_add(1, Relaxed);
        QUEUED[1].fetch_add(waited, Relaxed);
        QUEUED[2].fetch_max(waited, Relaxed);
        if late_look() {
            self.queued_after.fetch_add(waited, Relaxed);
            self.picks_after.fetch_add(1, Relaxed);
        }
    }

    /// Translated to its end: noted for [`LONGEST`] (and when, for
    /// [`critical_done`]; before [`Recording::done`] is set).
    fn finished(&self) {
        let busy = self.busy.load(Relaxed);
        if busy > LONG_LIST_US {
            LONG_LISTS.fetch_add(1, Relaxed);
        }
        let span = micros_now().saturating_sub(self.began.load(Relaxed));
        let mut longest = held(&LONGEST);
        if busy > longest.busy {
            *longest = Longest {
                busy,
                calls: self.calls.load(Relaxed),
                span,
                work: self.work.load(Relaxed),
                waited: self.waited.load(Relaxed),
                kind: self.kind,
            };
        }
    }

    pub(crate) fn done(&self) -> bool {
        self.done.load(Acquire)
    }

    /// Waits until it is translated.
    pub(crate) fn wait(&self) {
        let mut inner = held(&self.inner);
        while !self.done() {
            inner = self.moved.wait(inner).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// The list of ours it went to (null: it was never begun).
    pub(crate) fn back(&self) -> This {
        held(&self.inner).back as This
    }

    /// [`yield_on`]: this list, not submitted, goes back to the front of
    /// [`READY`] with the words it has left, still scheduled (nothing else
    /// puts it there meanwhile, and no other thread has it), for the thread to
    /// take a submitted one. Not while the title waits for its list of ours
    /// ([`for_external`]), and not with nothing left (it is let go of as
    /// usual). Whether it went back.
    fn leave_for_urgent(self: &Arc<Self>) -> bool {
        {
            let inner = held(&self.inner);
            if inner.chunks.is_empty() || inner.waiting_for_back {
                return false;
            }
        }
        self.queued_at.store(micros_now(), Relaxed);
        {
            let mut ready = held(&READY);
            if oldest_on() {
                put_by_serial(&mut ready, self.clone(), |r| r.serial);
            } else {
                ready.push_front(self.clone());
            }
        }
        // Submitted meanwhile: `hurry` may not have found it among READY.
        if self.submitted_at.load(Relaxed) != 0 {
            hurry(self);
        }
        if late_look() {
            LOOKS[LOOK_YIELDED].fetch_add(1, Relaxed);
        }
        true
    }

    /// Translates what there is; with [`yield_on`], of a list not submitted
    /// yet only up to the end of a chunk while a submitted list waits for a
    /// thread.
    fn run(self: &Arc<Self>) {
        let mut first = true;
        loop {
            if !std::mem::take(&mut first)
                && yield_on()
                && URGENT_LEN.load(Relaxed) > 0
                && self.submitted_at.load(Relaxed) == 0
                && self.leave_for_urgent()
            {
                return;
            }
            let (chunk, back) = {
                let mut inner = held(&self.inner);
                let popped = inner.chunks.pop_front();
                self.waiting.store(inner.chunks.len() as u64, Relaxed);
                let Some(chunk) = popped else {
                    inner.scheduled = false;
                    if inner.waiting_for_back {
                        self.moved.notify_all();
                    }
                    return;
                };
                if inner.back == 0 {
                    inner.back = back_list(self.kind) as usize;
                }
                (chunk, inner.back as This)
            };
            let began = std::time::Instant::now();
            if self.began.load(Relaxed) == 0 {
                self.began.store(micros_now(), Relaxed);
            }
            let waited = WAITED.get();
            // (The bind census, `VICTORY_BIND_CENSUS=1`: the chunk's whole
            // time, every chunk, the denominator of its shares.)
            let census = crate::census::on().then(crate::census::ticks);
            let translating = crate::stages::open("translating list calls");
            let (calls, closed, work) = translate(back, &chunk, || self.abandoned.load(Acquire));
            drop(translating);
            if let Some(began) = census {
                crate::census::chunk_done(began);
            } else if crate::draw::round_c_audit() {
                // (Round bindC's audits count with the census off: the
                // chunk's counts go into the shared ones for the line.)
                crate::census::flush();
            }
            self.work.fetch_add(work, Relaxed);
            self.waited.fetch_add(WAITED.get().saturating_sub(waited), Relaxed);
            let us = began.elapsed().as_micros() as u64;
            STATS[0].fetch_add(calls, Relaxed);
            crate::stages::add(crate::stages::CALLS, calls);
            STATS[1].fetch_add(us, Relaxed);
            self.busy.fetch_add(us, Relaxed);
            self.calls.fetch_add(calls, Relaxed);
            if late_look() {
                self.ran_chunks.fetch_add(1, Relaxed);
                if closed {
                    // (Before `done`, which publishes them to the line.)
                    self.finished_at.store(micros_now(), Relaxed);
                    self.last_on.store(lane(), Relaxed);
                }
            }
            let mut inner = held(&self.inner);
            inner.kept.push(chunk);
            if closed {
                inner.closed = true;
                let kept = std::mem::take(&mut inner.kept);
                let callbacks = std::mem::take(&mut inner.on_done);
                self.done.store(true, Release);
                self.moved.notify_all();
                drop(inner);
                for cb in callbacks {
                    cb();
                }
                give_back(kept);
                STATS[2].fetch_add(1, Relaxed);
                crate::stages::add(crate::stages::TRANSLATED, 1);
                self.finished();
                let at = self.submitted_at.load(Relaxed);
                if at != 0 {
                    let late = micros_now().saturating_sub(at);
                    LATE[0].fetch_add(1, Relaxed);
                    LATE[1].fetch_add(late, Relaxed);
                    LATE[2].fetch_max(late, Relaxed);
                }
                crate::queue::line_moved();
            }
        }
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        let inner = self.inner.get_mut().unwrap_or_else(|e| e.into_inner());
        give_back(inner.chunks.drain(..).chain(std::mem::take(&mut inner.kept)).collect());
        if inner.back != 0 {
            if !inner.closed {
                // Left in the middle.
                STATS[3].fetch_add(1, Relaxed);
                super::close(inner.back as This);
            }
            // (`VICTORY_ALLOCATOR_POOL`) A recording never submitted left its
            // host list closed on a lease (one submitted left the spare,
            // parked): parked here, it holds no allocator while it waits.
            // Its lists were never sent (`sent` 0), so the lease is free
            // at once. A submitted recording is dropped only after its host
            // side was taken (the line holds it until then).
            if crate::host::allocators::on() {
                // SAFETY: a list of ours, closed; nobody else uses it now
                // (it goes among the spare ones just below).
                if let Some(host) = unsafe { (*(inner.back as *const List)).host.as_ref() }
                    && host.leased()
                {
                    host.park();
                }
            }
            held(&BACKS).push(inner.back);
        }
    }
}

fn give_back(streams: Vec<Vec<u64>>) {
    let mut words = held(&WORDS);
    for mut s in streams {
        if words.len() < 1024 && s.capacity() <= 16 * CHUNK {
            s.clear();
            words.push(s);
        }
    }
}

/// A list of ours, closed.
fn back_list(kind: u32) -> This {
    if let Some(back) = held(&BACKS).pop() {
        // SAFETY: a list of ours nobody uses.
        unsafe { (*(back as *mut List)).kind = kind };
        return back as This;
    }
    // (With `VICTORY_ALLOCATOR_POOL` its host list is made closed, holding no
    // allocator until the stream's reset opens it: the close does nothing.)
    let list: This = Box::into_raw(super::boxed(kind, std::ptr::null(), false, false)).cast_const().cast();
    super::close(list);
    list
}

fn start() {
    let threads = std::env::var("VICTORY_THIN_THREADS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(8usize).clamp(1, 32);
    THREADS.store(threads as u64, Relaxed);
    for i in 0..threads {
        let worker = move || {
            crate::cores::translates();
            crate::queue::no_drain_here();
            TRANSLATOR.set(true);
            LANE.set(i + 1);
            if boost_on() && i < 32 {
                use windows_sys::Win32::System::Threading::{
                    GetCurrentThread, GetCurrentThreadId, GetThreadPriority, OpenThread, THREAD_QUERY_LIMITED_INFORMATION,
                    THREAD_SET_INFORMATION,
                };
                // SAFETY: our own thread; the handle stays open for as long
                // as the process runs (the thread does too).
                unsafe {
                    let handle = OpenThread(THREAD_SET_INFORMATION | THREAD_QUERY_LIMITED_INFORMATION, 0, GetCurrentThreadId());
                    WORKER_BASE[i + 1].store(GetThreadPriority(GetCurrentThread()), Relaxed);
                    WORKER_HANDLE[i + 1].store(handle as usize, Relaxed);
                }
            }
            loop {
                let recording = {
                    let mut ready = held(&READY);
                    loop {
                        // Submitted ones first ([`URGENT`], under the same lock).
                        let urgent = {
                            let mut urgent = held(&URGENT);
                            let r = if long_on() { take_longest(&mut urgent, |r| r.waiting.load(Relaxed)) } else { urgent.pop_front() };
                            URGENT_LEN.store(urgent.len() as u64, Relaxed);
                            r
                        };
                        if let Some(r) = urgent {
                            break r;
                        }
                        let next = if long_on() { take_longest(&mut ready, |r| r.waiting.load(Relaxed)) } else { ready.pop_front() };
                        match next {
                            Some(r) => break r,
                            None => {
                                let (r, waited) = WORK.wait_timeout(ready, IDLE).unwrap_or_else(|e| e.into_inner());
                                ready = r;
                                // Nothing to do for a while: the copies this
                                // thread holds (`crate::shadow::let_go_held`)
                                // must not keep windows from going.
                                if waited.timed_out() {
                                    drop(ready);
                                    crate::shadow::let_go_held();
                                    ready = held(&READY);
                                }
                            }
                        }
                    }
                };
                recording.picked();
                let lane = (i + 1).min(32);
                recording.on.store(lane, Relaxed);
                WORKER_ON[lane].store(if recording.submitted_at.load(Relaxed) != 0 { 2 } else { 1 }, Relaxed);
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| recording.run())).is_err() {
                    crate::host::fail(format_args!("a thread that translates lists panicked"));
                }
                // (Left between chunks, `VICTORY_THIN_YIELD`, another thread
                // may have taken it already: then it is that one's.)
                let _ = recording.on.compare_exchange(lane, 0, Relaxed, Relaxed);
                WORKER_ON[lane].store(0, Relaxed);
                unboost();
            }
        };
        if let Err(e) = std::thread::Builder::new().name(format!("victory-list-{i}")).spawn(worker) {
            tracing::warn!(error = %e, "a thread less to translate lists");
        }
    }
    tracing::info!(threads, "list calls are written down and translated by threads of ours (VICTORY_THIN=1)");
    tracing::info!(
        "the lists the submitting thread stands at: looked into (VICTORY_LATE_LOOK) {}; a list not submitted left between \
         chunks for a submitted one (VICTORY_THIN_YIELD) {}; the one stood at put first (VICTORY_THIN_NEED) {}; its thread raised \
         (VICTORY_THIN_BOOST) {}; lists not submitted taken in the order they were begun (VICTORY_THIN_OLDEST) {}; the list with the          most words waiting taken first (VICTORY_THIN_LONG) {}",
        late_look(),
        yield_on(),
        need_on(),
        boost_on(),
        oldest_on(),
        long_on()
    );
}

/// The recordings of submitted lists, in order (one that was not begun is left
/// out).
pub(crate) fn submitted(lists: &[This]) -> Arc<[Arc<Recording>]> {
    lists
        .iter()
        .filter(|l| !l.is_null())
        .filter_map(|&l| {
            // SAFETY: the title passes its lists, which nobody records into now.
            let front = unsafe { &mut (*l.cast_mut().cast::<List>()).thin };
            front.close();
            front.submitted = true;
            let recording = front.recording.clone();
            if let Some(r) = &recording
                && !r.done()
            {
                if late_look() {
                    r.at_submit[0].store(r.busy.load(Relaxed), Relaxed);
                    r.at_submit[1].store(r.waited.load(Relaxed), Relaxed);
                    r.at_submit[2].store(r.calls.load(Relaxed), Relaxed);
                    let on = r.on.load(Relaxed);
                    r.ran_at_submit.store(on != 0, Relaxed);
                    if on != 0 {
                        WORKER_ON[on.min(32)].store(2, Relaxed);
                    }
                    // (Its last words were just handed over, by `close`.)
                    let pending = r.handed.load(Relaxed).saturating_sub(r.ran_chunks.load(Relaxed));
                    r.pending_at_submit.store(pending, Relaxed);
                }
                r.submitted_at.store(micros_now(), Relaxed);
                hurry(r);
            }
            recording
        })
        .collect()
}

/// For the frame-rate line.
pub(crate) fn line(frames: f64) {
    if !wanted() || !on() {
        return;
    }
    let s: Vec<f64> = STATS.iter().map(|s| s.swap(0, Relaxed) as f64 / frames).collect();
    let late = [LATE[0].swap(0, Relaxed), LATE[1].swap(0, Relaxed), LATE[2].swap(0, Relaxed)];
    let queued = [QUEUED[0].swap(0, Relaxed), QUEUED[1].swap(0, Relaxed), QUEUED[2].swap(0, Relaxed)];
    let longest = std::mem::take(&mut *held(&LONGEST));
    tracing::info!(
        "list calls translated by threads of ours per frame (VICTORY_THIN): {:.0} in {:.1} ms (all threads), {:.1} lists, {:.1} pieces; left in the middle {:.2}; \
         submitted before translated: {:.1} lists, {:.1} ms late in all, the latest {:.1} ms, moved ahead (VICTORY_THIN_URGENT) {:.1}; \
         of them waiting for a thread {:.1} ms in all, the longest {:.1} ms; the longest list since the last line {:.1} ms translating ({} calls, {} of them draws and dispatches, {:.1} ms waiting for locks, a {} list; {:.1} ms from its first words translated to its end), \
         {:.2} lists over {} ms a frame; per-draw work found done (VICTORY_DRAW_MEMO): {}; \
         on these threads (all of them, per frame): {}; {}; read backs given a buffer let go of before {} of {} since the start (VICTORY_READ_BACK_POOL), \
         copies of textures back asked for during a change of mapping, not waited for, {} (VICTORY_TEXBACK_NOWAIT); \
         since the start: textures' mapped bytes answered from what the thread kept {} of {} (VICTORY_MAPPED_CACHE), \
         lists' maps of table entries taken from those of lists gone {}, kept {} (VICTORY_MEMO_ROOMS); \
         big blocks taken from those kept {}, made {}, kept {}, given back {} (VICTORY_BIG_KEEP)",
        s[0],
        s[1] / 1000.0,
        s[2],
        CHUNKS.swap(0, Relaxed) as f64 / frames,
        s[3],
        late[0] as f64 / frames,
        late[1] as f64 / 1000.0 / frames,
        late[2] as f64 / 1000.0,
        HURRIED.swap(0, Relaxed) as f64 / frames,
        queued[1] as f64 / 1000.0 / frames,
        queued[2] as f64 / 1000.0,
        longest.busy as f64 / 1000.0,
        longest.calls,
        longest.work,
        longest.waited as f64 / 1000.0,
        match longest.kind {
            0 => "direct",
            2 => "compute",
            3 => "copy",
            _ => "other",
        },
        longest.span as f64 / 1000.0,
        LONG_LISTS.swap(0, Relaxed) as f64 / frames,
        LONG_LIST_US / 1000,
        crate::draw::memo_line(frames),
        costs_line(frames),
        crate::shadow::held_line(frames),
        crate::host::READ_BACK_COUNTS[0].load(Relaxed),
        crate::host::READ_BACK_COUNTS[0].load(Relaxed) + crate::host::READ_BACK_COUNTS[1].load(Relaxed),
        crate::texback::AMID_CHANGE.load(Relaxed),
        crate::texture::MAPPED_CACHE[0].load(Relaxed),
        crate::texture::MAPPED_CACHE[0].load(Relaxed) + crate::texture::MAPPED_CACHE[1].load(Relaxed),
        crate::draw::ROOM_COUNTS[0].load(Relaxed),
        crate::draw::ROOM_COUNTS[1].load(Relaxed),
        crate::bigalloc::KEPT_COUNTS[0].load(Relaxed),
        crate::bigalloc::KEPT_COUNTS[1].load(Relaxed),
        crate::bigalloc::KEPT_COUNTS[2].load(Relaxed),
        crate::bigalloc::KEPT_COUNTS[3].load(Relaxed)
    );
    if late_look() {
        late_line(frames, s[1] / s[0].max(1.0));
    }
    // (After the line above: its memo part takes the tables' counts this
    // one reports too.)
    if crate::census::on() {
        tracing::info!("{}", crate::census::line(frames, crate::draw::census_tables()));
    } else if crate::draw::round26_audit() || crate::draw::round27_audit() || crate::draw::round28_audit() || crate::draw::round_c_audit() {
        // (Round 26's and 27's audits count with the census off.)
        tracing::info!("{}", crate::census::r26_line(frames));
    }
}

#[inline]
fn front<'a>(this: This) -> &'a mut Front {
    // SAFETY: the title passes one of our lists; a list is recorded by one
    // thread at a time.
    unsafe { &mut (*this.cast_mut().cast::<List>()).thin }
}

/// Lets a host API record at the current position of the title's open list.
/// The caller is the sole writer of this list until its API call returns.
/// Only preceding chunks of this recording have to finish translation.
pub(crate) fn for_external(this: This) -> Option<This> {
    if this.is_null() {
        return None;
    }
    if super::host_list(this).is_some() {
        return Some(this);
    }
    let front = front(this);
    if front.closed {
        return None;
    }
    front.hand_over();
    let recording = front.recording.as_ref()?;
    let mut inner = held(&recording.inner);
    if inner.scheduled {
        inner.waiting_for_back = true;
        inner = recording.moved.wait_while(inner, |i| i.scheduled).unwrap_or_else(|e| e.into_inner());
        inner.waiting_for_back = false;
    }
    (inner.back != 0).then_some(inner.back as This)
}

/// An argument as a word.
trait Word: Copy {
    fn word(self) -> u64;
    fn unword(w: u64) -> Self;
}
macro_rules! words {
    ($($t:ty),*) => { $(impl Word for $t {
        #[inline]
        fn word(self) -> u64 { self as u64 }
        #[inline]
        fn unword(w: u64) -> Self { w as $t }
    })* };
}
words!(u8, u32, i32, u64, This);
impl Word for f32 {
    #[inline]
    fn word(self) -> u64 {
        u64::from(self.to_bits())
    }
    #[inline]
    fn unword(w: u64) -> Self {
        f32::from_bits(w as u32)
    }
}

/// The methods whose arguments are all plain values: the one the title calls,
/// and the call made of it later.
macro_rules! plain {
    ($($op:ident $name:ident = $was:path, ($($a:ident: $t:ty),*);)*) => {
        #[allow(clippy::upper_case_acronyms, non_camel_case_types)]
        #[repr(u64)]
        enum Plain { $($op),* , END }
        $(extern "system" fn $name(this: This $(, $a: $t)*) {
            front(this).put(Plain::$op as u64, &[$(Word::word($a)),*]);
        })*
        /// Whether `op` was one of them; done on `list`.
        #[inline]
        fn run_plain(op: u64, list: This, w: &[u64]) -> bool {
            match op {
                $(n if n == Plain::$op as u64 => {
                    let mut words = w.iter();
                    $(let $a: $t = Word::unword(words.next().copied().unwrap_or(0));)*
                    let _ = words;
                    $was(list $(, $a)*);
                })*
                _ => return false,
            }
            true
        }
    };
}

plain! {
    TOPOLOGY topology = state::topology, (v: u32);
    STENCIL_REF stencil_ref = state::stencil_ref, (v: u32);
    DEPTH_BOUNDS depth_bounds = state::depth_bounds, (min: f32, max: f32);
    COMPUTE_TABLE compute_table = state::compute_table, (slot: u32, handle: u64);
    GRAPHICS_TABLE graphics_table = state::graphics_table, (slot: u32, handle: u64);
    COMPUTE_CONSTANT compute_constant = state::compute_constant, (slot: u32, value: u32, offset: u32);
    GRAPHICS_CONSTANT graphics_constant = state::graphics_constant, (slot: u32, value: u32, offset: u32);
    COMPUTE_VIEW compute_view = state::compute_view, (slot: u32, address: u64);
    GRAPHICS_VIEW graphics_view = state::graphics_view, (slot: u32, address: u64);
    SET_PIPELINE set_pipeline = super::set_pipeline, (pipeline: This);
    DRAW draw = state::draw, (vertices: u32, instances: u32, first: u32, first_instance: u32);
    DRAW_INDEXED draw_indexed = state::draw_indexed, (indices: u32, instances: u32, first: u32, base: i32, first_instance: u32);
    DISPATCH dispatch = state::dispatch, (x: u32, y: u32, z: u32);
    DISPATCH_X dispatch_x = super::dispatch_x, (x: u32, y: u32, z: u32, flags: u32);
    DISPATCH_MESH dispatch_mesh = state::dispatch_mesh, (x: u32, y: u32, z: u32);
    DISPATCH_MESH_X dispatch_mesh_x = state::dispatch_mesh_x, (x: u32, flags: u64, indirect: u64, payload: u64);
    COPY_BUFFER copy_buffer_region = super::copy_buffer_region, (dst: This, dst_offset: u64, src: This, src_offset: u64, len: u64);
    COPY_RESOURCE copy_resource = super::copy_resource, (dst: This, src: This);
    COPY_RESOURCE_X copy_resource_x = super::copy_resource_x, (dst: This, src: This, flags: u32);
    COPY_MEMORY copy_memory = super::copy_memory, (dst: u64, src: u64, len: u64, flags: u32);
    RESOLVE resolve = super::resolve, (dst: This, dst_sub: u32, src: This, src_sub: u32, format: u32);
    RESOLVE_QUERIES resolve_queries = super::resolve_queries, (heap: This, kind: u32, first: u32, count: u32, buffer: This, offset: u64);
    EXECUTE_INDIRECT execute_indirect = super::execute_indirect, (signature: This, max: u32, arguments: This, offset: u64, count: This, count_offset: u64);
    WRITE32 write32 = super::write32, (address: u64, value: u32, flush: u32, flags: u32);
    WRITE64 write64 = super::write64, (address: u64, value: u64, flush: u32, flags: u32);
    WAIT_VALUE wait_value = super::wait_value, (address: u64, comparison: u32, reference: u32, mask: u32, flags: u32);
    WAIT_VALUE64 wait_value64 = super::wait_value64, (address: u64, comparison: u32, reference: u64);
    SYNC sync = super::sync, (flags: u32, control: u32, address: u64, size: u64);
}

const fn after(n: u64) -> u64 {
    Plain::END as u64 + n
}
const RESET: u64 = after(0);
const CLOSE: u64 = after(1);
const UPLOAD: u64 = after(2);
const BARRIER: u64 = after(3);
const BARRIER_GROUPS: u64 = after(4);
const VIEWPORTS: u64 = after(5);
const SCISSORS: u64 = after(6);
const BLEND_FACTOR: u64 = after(7);
const HEAPS: u64 = after(8);
const COMPUTE_CONSTANTS: u64 = after(9);
const GRAPHICS_CONSTANTS: u64 = after(10);
const INDEX_BUFFER: u64 = after(11);
const VERTEX_BUFFERS: u64 = after(12);
const TARGETS: u64 = after(13);
const CLEAR_RTV: u64 = after(14);
const CLEAR_DSV: u64 = after(15);
const COPY_TEXTURE: u64 = after(16);
/// Hardware ray tracing (`VICTORY_HW_RT=1`): work of ours at this place of
/// the stream ([`put_external`]).
#[cfg(windows)]
const EXTERNAL: u64 = after(17);

/// Hardware ray tracing: writes down work of ours at this place of a title
/// list's stream (`super::external`); gives it back if the list is not
/// written down here. (From mandy's `put_external`, after trustno1-coder's.)
#[cfg(windows)]
pub(super) fn put_external(this: This, work: super::External) -> Result<(), super::External> {
    if this.is_null() || super::host_list(this).is_some() {
        return Err(work);
    }
    let front = front(this);
    if front.closed || front.recording.is_none() {
        return Err(work);
    }
    front.put(EXTERNAL, &[Box::into_raw(Box::new(work)) as u64]);
    Ok(())
}

/// Hardware ray tracing: drops the work of ours in `words` (a stream's
/// words never translated), which [`put_external`] boxed.
#[cfg(windows)]
fn drop_external(words: &[u64]) {
    let mut i = 0;
    while i < words.len() {
        let (op, len) = (words[i] & 0xffff, (words[i] >> 16) as usize);
        if op == EXTERNAL && len == 1 && i + 1 < words.len() {
            // SAFETY: `put_external` wrote this word as a box it let go of,
            // and the stream is dropped untranslated: nobody takes it back.
            drop(unsafe { Box::from_raw(words[i + 1] as *mut super::External) });
        }
        i += 1 + len;
    }
}

/// The bytes of `count` things at `items` (none if null).
fn bytes_of<'a, T>(items: *const T, count: usize) -> &'a [u8] {
    if items.is_null() || count == 0 {
        return &[];
    }
    // SAFETY: the title passes `count` items.
    unsafe { std::slice::from_raw_parts(items.cast(), count * size_of::<T>()) }
}

/// Where the things are in a stream (null for none).
fn at<T>(w: &[u64], from: usize, count: usize) -> *const T {
    if count == 0 || from >= w.len() { std::ptr::null() } else { w[from..].as_ptr().cast() }
}

/// [`at`] where an empty array is not null.
fn at_or<T>(w: &[u64], from: usize) -> *const T {
    // SAFETY: at most one past the end.
    unsafe { w.as_ptr().add(from.min(w.len())).cast() }
}

/// A view's record as it is now (zeros for no view), so that its slot may be
/// written again: the copy stands for the handle.
fn record(handle: u64) -> [u64; RECORD] {
    let mut words = [0u64; RECORD];
    if handle != 0 {
        // SAFETY: a descriptor slot the title passes (they are larger).
        unsafe {
            std::ptr::copy_nonoverlapping(handle as *const u8, words.as_mut_ptr().cast(), size_of::<RtvRecord>())
        };
    }
    words
}
const RECORD: usize = size_of::<RtvRecord>().div_ceil(8);

extern "system" fn list_close(this: This) -> HRESULT {
    front(this).close();
    S_OK
}
extern "system" fn list_reset(this: This, allocator: This, pipeline: This) -> HRESULT {
    if allocator.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the title passes one of our lists.
    let kind = unsafe { (*this.cast::<List>()).kind };
    front(this).begin(kind, pipeline);
    S_OK
}
extern "system" fn list_reset_x(this: This, allocator: This, pipeline: This, _flags: u32) -> HRESULT {
    list_reset(this, allocator, pipeline)
}
/// As [`super::allocate_upload`]: 32-bit size and alignment.
extern "system" fn allocate_upload(this: This, size: u32, alignment: u32) -> *mut u8 {
    let align = (alignment as usize).max(16);
    let Some(len) = (size as usize).checked_add(align) else {
        return std::ptr::null_mut();
    };
    if this.is_null() || !align.is_power_of_two() {
        return std::ptr::null_mut();
    }
    let front = front(this);
    if front.closed || front.recording.is_none() {
        return std::ptr::null_mut();
    }
    let Some(mut block) = Upload::new(len) else {
        return std::ptr::null_mut();
    };
    let start = block.start();
    // SAFETY: the offset is below `align`, so `size` bytes fit after it.
    let place = unsafe { start.add(start.align_offset(align)) };
    front.put(UPLOAD, &[Box::into_raw(Box::new(block)) as u64]);
    place
}
extern "system" fn barrier(this: This, count: u32, barriers: *const Barrier) -> u32 {
    if !barriers.is_null() {
        front(this).put_with(BARRIER, &[u64::from(count)], &[bytes_of(barriers, count as usize)]);
    }
    0
}
/// `(count, carried)`, and with `VICTORY_PRECISE_BARRIERS=1` the groups and
/// their barriers ([`super::groups::blobs`]); without them the translator
/// drains.
extern "system" fn barrier_groups(this: This, count: u32, groups: *const u8) {
    // SAFETY: the title passes `count` groups, or null.
    let blobs = if super::groups::on() { unsafe { super::groups::blobs(count, groups.cast()) } } else { None };
    match blobs {
        Some(blobs) => front(this).put_with(BARRIER_GROUPS, &[u64::from(count), 1], &blobs),
        None => front(this).put(BARRIER_GROUPS, &[u64::from(count), 0]),
    }
}
extern "system" fn viewports(this: This, count: u32, items: *const D3D12_VIEWPORT) {
    let count = if items.is_null() { 0 } else { count };
    front(this).put_with(VIEWPORTS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
extern "system" fn scissors(this: This, count: u32, items: *const RECT) {
    let count = if items.is_null() { 0 } else { count };
    front(this).put_with(SCISSORS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
extern "system" fn blend_factor(this: This, factor: *const [f32; 4]) {
    let given = !factor.is_null();
    front(this).put_with(BLEND_FACTOR, &[u64::from(given)], &[bytes_of(factor, usize::from(given))]);
}
extern "system" fn heaps(this: This, count: u32, items: *const This) {
    let count = if items.is_null() { 0 } else { count };
    front(this).put_with(HEAPS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
fn constants(this: This, op: u64, slot: u32, count: u32, values: *const u32, offset: u32) {
    let count = if values.is_null() { 0 } else { count };
    front(this).put_with(
        op,
        &[u64::from(slot) | u64::from(offset) << 32, u64::from(count)],
        &[bytes_of(values, count as usize)],
    );
}
extern "system" fn compute_constants(this: This, slot: u32, count: u32, values: *const u32, offset: u32) {
    constants(this, COMPUTE_CONSTANTS, slot, count, values, offset);
}
extern "system" fn graphics_constants(this: This, slot: u32, count: u32, values: *const u32, offset: u32) {
    constants(this, GRAPHICS_CONSTANTS, slot, count, values, offset);
}
extern "system" fn index_buffer(this: This, view: *const IndexView) {
    let given = !view.is_null();
    front(this).put_with(INDEX_BUFFER, &[u64::from(given)], &[bytes_of(view, usize::from(given))]);
}
extern "system" fn vertex_buffers(this: This, start: u32, count: u32, views: *const VertexView) {
    let given = !views.is_null();
    front(this).put_with(
        VERTEX_BUFFERS,
        &[u64::from(start) | u64::from(count) << 32, u64::from(given)],
        &[bytes_of(views, count as usize)],
    );
}
extern "system" fn targets(this: This, count: u32, handles: *const u64, one_range: i32, depth: *const u64) {
    let count = if handles.is_null() { 0 } else { (count as usize).min(8) };
    // SAFETY: the title passes a handle or null.
    let depth = unsafe { depth.as_ref() }.copied().unwrap_or(0);
    let mut records = [0u64; RECORD * 9];
    let mut present = 0u64;
    for i in 0..count {
        // SAFETY: the title passes `count` handles, or the first of a range
        // of views of 128 bytes.
        let handle = unsafe { if one_range != 0 { *handles + 128 * i as u64 } else { *handles.add(i) } };
        present |= u64::from(handle != 0) << i;
        records[i * RECORD..(i + 1) * RECORD].copy_from_slice(&record(handle));
    }
    records[count * RECORD..(count + 1) * RECORD].copy_from_slice(&record(depth));
    let records = &records[..(count + 1) * RECORD];
    front(this).put_with(
        TARGETS,
        &[count as u64, present, u64::from(depth != 0)],
        &[bytes_of(records.as_ptr(), records.len())],
    );
}
extern "system" fn clear_rtv(this: This, handle: u64, color: *const [f32; 4], count: u32, rects: *const Rect) {
    if handle == 0 || color.is_null() {
        return;
    }
    let count = if rects.is_null() { 0 } else { count };
    let view = record(handle);
    front(this).put_with(
        CLEAR_RTV,
        &[u64::from(count)],
        &[bytes_of(view.as_ptr(), RECORD), bytes_of(color, 1), bytes_of(rects, count as usize)],
    );
}
extern "system" fn clear_dsv(
    this: This,
    handle: u64,
    flags: u32,
    depth: f32,
    stencil: u8,
    count: u32,
    rects: *const Rect,
) {
    if handle == 0 {
        return;
    }
    let count = if rects.is_null() { 0 } else { count };
    let view = record(handle);
    front(this).put_with(
        CLEAR_DSV,
        &[u64::from(count), u64::from(flags) | u64::from(stencil) << 32, Word::word(depth)],
        &[bytes_of(view.as_ptr(), RECORD), bytes_of(rects, count as usize)],
    );
}
extern "system" fn copy_texture_region(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
) {
    if dst.is_null() || src.is_null() {
        return;
    }
    let boxed = !source_box.is_null();
    front(this).put_with(
        COPY_TEXTURE,
        &[u64::from(x) | u64::from(y) << 32, u64::from(z) | u64::from(boxed) << 32],
        &[bytes_of(dst, 1), bytes_of(src, 1), bytes_of(source_box, usize::from(boxed))],
    );
}
#[allow(clippy::too_many_arguments)] // the method's own arguments
extern "system" fn copy_texture_region_x(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
    _flags: u32,
) {
    copy_texture_region(this, dst, x, y, z, src, source_box);
}

/// Makes the calls of a stream on `list`: how many, whether the last one
/// closed it, and how many of them drew or dispatched. Once `left` says so only what must not be lost is done.
fn translate(list: This, stream: &[u64], left: impl Fn() -> bool) -> (u64, bool, u64) {
    let (mut i, mut calls, mut closed, mut work) = (0, 0, false, 0);
    let mut skip = left();
    while i < stream.len() {
        let (op, len) = (stream[i] & 0xffff, (stream[i] >> 16) as usize);
        let w = &stream[i + 1..i + 1 + len];
        i += 1 + len;
        calls += 1;
        if calls % 64 == 0 {
            skip = left();
        }
        if op == UPLOAD {
            // SAFETY: made by `allocate_upload`, named once.
            let block = *unsafe { Box::from_raw(w[0] as *mut Upload) };
            // SAFETY: a list of ours.
            let uploads = unsafe { &(*list.cast::<List>()).uploads };
            held(uploads).push(block);
            continue;
        }
        // Hardware ray tracing: a structure operation at its place.
        #[cfg(windows)]
        if op == EXTERNAL {
            // SAFETY: made by `put_external`, named once.
            let work = *unsafe { Box::from_raw(w[0] as *mut super::External) };
            // (Left over once the rest is skipped: dropped unrun.)
            if !skip {
                super::run_external(list, work);
            }
            continue;
        }
        if skip && op != CLOSE && op != RESET {
            continue;
        }
        work += u64::from(WORK_OPS.contains(&op));
        if run_plain(op, list, w) {
            continue;
        }
        let n = w.first().map_or(0, |&n| n as usize);
        match op {
            RESET => {
                // (Only whether there is an allocator is looked at.)
                let allocator: This = std::ptr::NonNull::<u64>::dangling().as_ptr().cast_const().cast();
                super::reset(list, allocator, w[0] as This);
            }
            CLOSE => {
                // (Round 27, `VICTORY_SLOT_DEFER=1`: the slots this list's
                // tables left for later are made before it is closed.)
                if crate::draw::slot_defer() {
                    slot_drain(list, crate::draw::SlotDrain::Close);
                }
                super::close(list);
                closed = true;
            }
            BARRIER => {
                super::barrier(list, n as u32, at_or(w, 1));
            }
            BARRIER_GROUPS => {
                let carried = w.get(1) == Some(&1);
                let groups = if carried { super::groups::rebuild(n as u32, &w[2..]) } else { None };
                let at = groups.as_ref().map_or(std::ptr::null(), |g| g.as_ptr().cast());
                super::barrier_groups(list, n as u32, at);
            }
            VIEWPORTS => state::viewports(list, n as u32, at(w, 1, n)),
            SCISSORS => state::scissors(list, n as u32, at(w, 1, n)),
            BLEND_FACTOR => state::blend_factor(list, at(w, 1, n)),
            HEAPS => state::heaps(list, n as u32, at(w, 1, n)),
            COMPUTE_CONSTANTS => {
                state::compute_constants(list, w[0] as u32, w[1] as u32, at(w, 2, w[1] as usize), (w[0] >> 32) as u32)
            }
            GRAPHICS_CONSTANTS => {
                state::graphics_constants(list, w[0] as u32, w[1] as u32, at(w, 2, w[1] as usize), (w[0] >> 32) as u32)
            }
            INDEX_BUFFER => state::index_buffer(list, at(w, 1, n)),
            VERTEX_BUFFERS => {
                let views = if w[1] != 0 { at_or(w, 2) } else { std::ptr::null() };
                state::vertex_buffers(list, w[0] as u32, (w[0] >> 32) as u32, views);
            }
            TARGETS => {
                let mut handles = [0u64; 8];
                let place = |k: usize| w[3 + k * RECORD..].as_ptr() as u64;
                for (k, h) in handles.iter_mut().enumerate().take(n) {
                    if w[1] >> k & 1 != 0 {
                        *h = place(k);
                    }
                }
                let depth = if w[2] != 0 { place(n) } else { 0 };
                state::targets(list, n as u32, handles.as_ptr(), 0, &depth);
            }
            CLEAR_RTV => {
                super::clear_rtv(
                    list,
                    w[1..].as_ptr() as u64,
                    at_or(w, 1 + RECORD),
                    n as u32,
                    at(w, 1 + RECORD + 2, n),
                );
            }
            CLEAR_DSV => {
                super::clear_dsv(
                    list,
                    w[3..].as_ptr() as u64,
                    w[1] as u32,
                    Word::unword(w[2]),
                    (w[1] >> 32) as u8,
                    n as u32,
                    at(w, 3 + RECORD, n),
                );
            }
            COPY_TEXTURE => {
                let step = size_of::<CopyLocation>().div_ceil(8);
                let boxed = (w[1] >> 32) as usize;
                super::copy_texture_region(
                    list,
                    at_or(w, 2),
                    w[0] as u32,
                    (w[0] >> 32) as u32,
                    w[1] as u32,
                    at_or(w, 2 + step),
                    at(w, 2 + 2 * step, boxed),
                );
            }
            _ => {}
        }
    }
    // Round 27 (`VICTORY_SLOT_DEFER=1`): no slot left for later outlives
    // its chunk: the list's next chunk may go to another thread, whose cache
    // of made views does not hold them, and the list may be submitted.
    if crate::draw::slot_defer() {
        slot_drain(list, crate::draw::SlotDrain::Chunk);
    }
    (calls, closed, work)
}

/// Round 27: the slots list `list`'s tables left for later made now
/// (`crate::draw::State::slot_drain`), on this thread, whose cache of made
/// views holds them.
fn slot_drain(list: This, at: crate::draw::SlotDrain) {
    super::with_state(list, |_, state| state.slot_drain(at));
}

/// The calls that draw or dispatch ([`translate`]'s count of them).
const WORK_OPS: [u64; 7] = [
    Plain::DRAW as u64,
    Plain::DRAW_INDEXED as u64,
    Plain::DISPATCH as u64,
    Plain::DISPATCH_X as u64,
    Plain::DISPATCH_MESH as u64,
    Plain::DISPATCH_MESH_X as u64,
    Plain::EXECUTE_INDIRECT as u64,
];

/// The table of a list whose calls are written down: that of the others with
/// the methods that record replaced (slots as in [`super::METHODS`]).
pub(super) const fn table(newer: bool) -> [*const (); 160] {
    let mut f = super::list_table(newer);
    let mut i = 0;
    while i < MINE.len() {
        let (slot, method) = MINE[i];
        f[if newer { newer_slot(slot) } else { slot }] = method;
        i += 1;
    }
    if newer {
        f[146] = barrier_groups as *const ();
        f[148] = allocate_upload as *const ();
    }
    f
}

const MINE: [(usize, *const ()); 50] = [
    (9, list_close as *const ()),
    (10, list_reset as *const ()),
    (12, draw as *const ()),
    (13, draw_indexed as *const ()),
    (14, dispatch as *const ()),
    (15, copy_buffer_region as *const ()),
    (16, copy_texture_region as *const ()),
    (17, copy_resource as *const ()),
    (19, resolve as *const ()),
    (20, topology as *const ()),
    (21, viewports as *const ()),
    (22, scissors as *const ()),
    (23, blend_factor as *const ()),
    (24, stencil_ref as *const ()),
    (25, set_pipeline as *const ()),
    (26, barrier as *const ()),
    (30, resolve_queries as *const ()),
    (32, heaps as *const ()),
    (35, compute_table as *const ()),
    (36, graphics_table as *const ()),
    (37, compute_constant as *const ()),
    (38, graphics_constant as *const ()),
    (39, compute_constants as *const ()),
    (40, graphics_constants as *const ()),
    (41, compute_view as *const ()),
    (42, graphics_view as *const ()),
    (43, compute_view as *const ()),
    (44, graphics_view as *const ()),
    (45, compute_view as *const ()),
    (46, graphics_view as *const ()),
    (47, index_buffer as *const ()),
    (48, vertex_buffers as *const ()),
    (50, targets as *const ()),
    (51, clear_dsv as *const ()),
    (52, clear_rtv as *const ()),
    (59, execute_indirect as *const ()),
    (60, copy_memory as *const ()),
    (68, depth_bounds as *const ()),
    (69, write32 as *const ()),
    (70, write64 as *const ()),
    (71, wait_value as *const ()),
    (72, wait_value64 as *const ()),
    (78, dispatch_x as *const ()),
    (83, copy_texture_region_x as *const ()),
    (84, copy_resource_x as *const ()),
    (98, dispatch_mesh_x as *const ()),
    (127, dispatch_mesh as *const ()),
    (129, sync as *const ()),
    (130, sync as *const ()),
    (137, list_reset_x as *const ()),
];

#[cfg(test)]
mod tests {
    use super::*;

    /// Every method of the tables that records is written down too: what is
    /// left in both tables alike records nothing.
    #[test]
    fn every_recording_method_is_written_down() {
        const NOTHING: [usize; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 28, 29, 33, 34, 73, 99, 124];
        let mine: Vec<usize> = MINE.iter().map(|m| m.0).collect();
        for (slot, _) in METHODS.iter().chain(MORE_METHODS.iter()) {
            assert!(mine.contains(slot) != NOTHING.contains(slot), "slot {slot}");
        }
        for &slot in &mine {
            assert!(
                METHODS.iter().chain(MORE_METHODS.iter()).any(|m| m.0 == slot),
                "slot {slot} is written down and not there"
            );
        }
    }

    /// Arguments come out of a stream as they went in.
    #[test]
    fn a_stream_gives_back_what_was_written() {
        let mut f = Front::default();
        f.recording = Some(Arc::new(Recording::new(0)));
        f.put(Plain::DRAW_INDEXED as u64, &[3, 1, 0, Word::word(-7i32), 5]);
        let viewport = [1.0f32, 2.0, 3.0, 4.0, 0.0, 1.0];
        f.put_with(VIEWPORTS, &[1], &[bytes_of(viewport.as_ptr(), 6)]);
        f.put_with(COMPUTE_CONSTANTS, &[4 | 2 << 32, 3], &[bytes_of([7u32, 8, 9].as_ptr(), 3)]);
        let s = std::mem::take(&mut f.words);
        assert_eq!((s[0] & 0xffff, s[0] >> 16), (Plain::DRAW_INDEXED as u64, 5));
        assert_eq!(<i32 as Word>::unword(s[4]), -7);
        let w = &s[6..];
        assert_eq!((w[0] & 0xffff, w[0] >> 16, w[1]), (VIEWPORTS, 4, 1));
        // SAFETY: what was written just now.
        assert_eq!(unsafe { *at::<[f32; 6]>(&w[1..], 1, 1) }, viewport);
        let w = &w[5..];
        assert_eq!((w[0] & 0xffff, w[0] >> 16), (COMPUTE_CONSTANTS, 4));
        // SAFETY: as above.
        assert_eq!(unsafe { *at::<[u32; 3]>(&w[1..], 2, 3) }, [7, 8, 9]);
        assert!(at::<u32>(&w[1..], 2, 0).is_null());
    }

    /// Hardware ray tracing: work of ours goes into the stream as one word
    /// among the others, and a stream dropped untranslated drops it (once).
    #[cfg(windows)]
    #[test]
    fn work_of_ours_in_a_stream_untranslated_is_dropped() {
        struct Count(Arc<AtomicU64>);
        impl Drop for Count {
            fn drop(&mut self) {
                self.0.fetch_add(1, Relaxed);
            }
        }
        let dropped = Arc::new(AtomicU64::new(0));
        let mut f = Front::default();
        f.recording = Some(Arc::new(Recording::new(0)));
        for _ in 0..2 {
            let count = Count(dropped.clone());
            let work: super::super::External = Box::new(move |_: &crate::host::HostList| {
                let _keep = &count;
                false
            });
            f.put(Plain::DRAW_INDEXED as u64, &[3, 1, 0, 0, 5]);
            f.put_with(VIEWPORTS, &[1], &[bytes_of([1.0f32; 6].as_ptr(), 6)]);
            f.put(EXTERNAL, &[Box::into_raw(Box::new(work)) as u64]);
        }
        let words = std::mem::take(&mut f.words);
        assert_eq!(words.iter().filter(|w| *w & 0xffff == EXTERNAL && *w >> 16 == 1).count(), 2);
        assert_eq!(dropped.load(Relaxed), 0);
        drop_external(&words);
        assert_eq!(dropped.load(Relaxed), 2);
    }

    /// A view's record is the one at the call, also if its slot is written
    /// again right after.
    #[test]
    fn a_target_is_the_one_at_the_call() {
        let mut slot = [0x5256_5476u64, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        let kept = record(slot.as_ptr() as u64);
        slot[1] = 99;
        assert_eq!(slot[1], 99);
        assert_eq!(kept[1], 2);
        assert_eq!(record(0), [0; RECORD]);
    }

    /// R2 / M4: `Recording::on_done` invokes immediately if already done, or
    /// once translation completes; `claim_prep` succeeds at most once.
    #[test]
    fn recording_on_done_and_claim_prep() {
        let rec = Arc::new(Recording::new(0));
        assert!(rec.claim_prep());
        assert!(!rec.claim_prep(), "second claim on the same recording must fail");

        let fired = Arc::new(AtomicU64::new(0));
        let f1 = fired.clone();
        rec.on_done(move || {
            f1.fetch_add(1, Relaxed);
        });
        assert_eq!(fired.load(Relaxed), 0);

        // Simulate translation completion.
        let callbacks = {
            let mut inner = held(&rec.inner);
            inner.closed = true;
            rec.done.store(true, Release);
            std::mem::take(&mut inner.on_done)
        };
        for cb in callbacks {
            cb();
        }
        assert_eq!(fired.load(Relaxed), 1);

        // Registering after completion fires immediately on the caller thread.
        let f2 = fired.clone();
        rec.on_done(move || {
            f2.fetch_add(10, Relaxed);
        });
        assert_eq!(fired.load(Relaxed), 11);
    }

    /// `VICTORY_THIN_NEED`: the lists stood at go first among those waiting
    /// for a thread, in their submission's order, from either line; what is in
    /// neither (being translated) is left, and the rest keep their order.
    #[test]
    fn the_lists_stood_at_go_first_in_their_order() {
        let same = |a: &u32, b: &u32| a == b;
        let mut urgent: VecDeque<u32> = [1, 2, 3, 4].into();
        let mut ready: VecDeque<u32> = [7, 8].into();
        assert!(put_first(&mut urgent, &mut ready, &[&3, &9, &8], same));
        assert_eq!(urgent, VecDeque::from([3, 8, 1, 2, 4]));
        assert_eq!(ready, VecDeque::from([7]));
        // Already first: nothing moves.
        assert!(!put_first(&mut urgent, &mut ready, &[&3], same));
        assert_eq!(urgent, VecDeque::from([3, 8, 1, 2, 4]));
        // Two behind others, the later one first in the line before.
        assert!(put_first(&mut urgent, &mut ready, &[&2, &4], same));
        assert_eq!(urgent, VecDeque::from([2, 4, 3, 8, 1]));
        // None waiting: nothing moves.
        assert!(!put_first(&mut urgent, &mut ready, &[&5, &6], same));
        assert_eq!(urgent, VecDeque::from([2, 4, 3, 8, 1]));
    }

    /// `VICTORY_THIN_YIELD`: a list not submitted goes back to the front of
    /// the recordings waiting for a thread, still scheduled, with its words;
    /// not with nothing left, nor while the title waits for its list of ours.
    #[test]
    fn a_list_not_submitted_leaves_for_a_submitted_one() {
        let rec = Arc::new(Recording::new(0));
        let other = Arc::new(Recording::new(0));
        held(&READY).push_back(other.clone());
        // Nothing left to translate: it is not put back.
        held(&rec.inner).scheduled = true;
        assert!(!rec.leave_for_urgent());
        // Words left: back at the front, still scheduled, words kept.
        held(&rec.inner).chunks.push_back(vec![0; 4]);
        assert!(rec.leave_for_urgent());
        assert!(Arc::ptr_eq(&held(&READY)[0], &rec));
        assert!(held(&rec.inner).scheduled);
        assert_eq!(held(&rec.inner).chunks.len(), 1);
        held(&READY).retain(|r| !Arc::ptr_eq(r, &rec));
        // The title waits for its list of ours: it is not put back.
        held(&rec.inner).waiting_for_back = true;
        assert!(!rec.leave_for_urgent());
        assert!(!held(&READY).iter().any(|r| Arc::ptr_eq(r, &rec)));
        held(&READY).retain(|r| !Arc::ptr_eq(r, &other));
        // (Its words are given back when it is dropped.)
        held(&rec.inner).chunks.clear();
    }

    /// `VICTORY_THIN_OLDEST`: a recording goes before the first begun after
    /// it, behind those begun before it (and one of its own serial), so the
    /// line stays in the order they were begun.
    #[test]
    fn the_lists_not_submitted_go_in_the_order_they_were_begun() {
        let mut line: VecDeque<u64> = VecDeque::new();
        for s in [5, 3, 9, 4, 4, 1, 12] {
            put_by_serial(&mut line, s, |&s| s);
        }
        assert_eq!(line, VecDeque::from([1, 3, 4, 4, 5, 9, 12]));
        // A line not in order (left so by the switch off before): the new one
        // goes behind the last of a lower serial.
        let mut line: VecDeque<u64> = [7, 2, 8].into();
        put_by_serial(&mut line, 5, |&s| s);
        assert_eq!(line, VecDeque::from([7, 2, 5, 8]));
        put_by_serial(&mut line, 1, |&s| s);
        assert_eq!(line, VecDeque::from([1, 7, 2, 5, 8]));
        // Recordings are numbered in the order they are made.
        let (a, b) = (Recording::new(0), Recording::new(0));
        assert!(a.serial < b.serial);
    }

    /// `VICTORY_THIN_LONG`: the first of those with the most chunks waiting,
    /// if that is a long one; else the first.
    #[test]
    fn a_free_thread_takes_the_longest_list_first() {
        let mut line: VecDeque<(char, u64)> = [('a', 1), ('b', 5), ('c', 9), ('d', 9), ('e', 0)].into();
        let w = |t: &(char, u64)| t.1;
        assert_eq!(take_longest(&mut line, w), Some(('c', 9)));
        assert_eq!(take_longest(&mut line, w), Some(('d', 9)));
        assert_eq!(take_longest(&mut line, w), Some(('b', 5)));
        // None long: in their order.
        assert_eq!(take_longest(&mut line, w), Some(('a', 1)));
        assert_eq!(take_longest(&mut line, w), Some(('e', 0)));
        assert_eq!(take_longest(&mut line, w), None);
        let mut line: VecDeque<(char, u64)> = [('a', 3), ('b', LONG_CHUNKS)].into();
        assert_eq!(take_longest(&mut line, w), Some(('b', LONG_CHUNKS)));
    }

    /// `VICTORY_LATE_LOOK`: why a list stood at was late is what took most
    /// of its time after its submission.
    #[test]
    fn why_a_list_stood_at_was_late() {
        let c = |queued, busy, waited| Critical { queued, busy, waited, ..Critical::default() };
        assert_eq!(c(5_000, 4_000, 3_000).why(), C_WHY_QUEUED);
        assert_eq!(c(4_000, 4_000, 0).why(), C_WHY_QUEUED);
        assert_eq!(c(1_000, 8_000, 2_000).why(), C_WHY_LOCKS);
        assert_eq!(c(1_000, 8_000, 1_999).why(), C_WHY_BUSY);
        assert_eq!(c(0, 0, 0).why(), C_WHY_QUEUED);
    }

    /// `VICTORY_LATE_LOOK`: a list stood at is noted once it is translated,
    /// with its times counted from its submission and from the first stand;
    /// one not submitted, never stood at or not translated is not.
    #[test]
    fn a_list_stood_at_is_noted_when_translated() {
        for s in &CRIT {
            s.store(0, Relaxed);
        }
        held(&CRIT_WORST).take();
        let r = Recording::new(0);
        critical_done(&r);
        assert_eq!(CRIT[C_LISTS].load(Relaxed), 0);
        r.submitted_at.store(1_000, Relaxed);
        r.stood_at.store(3_000, Relaxed);
        critical_done(&r);
        assert_eq!(CRIT[C_LISTS].load(Relaxed), 0, "not translated yet");
        r.finished_at.store(10_000, Relaxed);
        r.stood.store(6_500, Relaxed);
        r.busy.store(9_000, Relaxed);
        r.at_submit[0].store(2_000, Relaxed);
        r.waited.store(2_500, Relaxed);
        r.at_submit[1].store(500, Relaxed);
        r.calls.store(900, Relaxed);
        r.at_submit[2].store(300, Relaxed);
        r.queued_after.store(1_000, Relaxed);
        r.pending_at_submit.store(3, Relaxed);
        r.ran_chunks.store(5, Relaxed);
        critical_done(&r);
        let at = |i: usize| CRIT[i].load(Relaxed);
        assert_eq!(at(C_LISTS), 1);
        assert_eq!(at(C_STOOD), 6_500);
        assert_eq!(at(C_LATE), 9_000);
        assert_eq!(at(C_AGE), 2_000);
        assert_eq!(at(C_EXPOSED), 7_000);
        assert_eq!(at(C_BUSY), 7_000);
        assert_eq!(at(C_LOCKS), 2_000);
        assert_eq!(at(C_CALLS_AFTER), 600);
        assert_eq!(at(C_PENDING), 3);
        assert_eq!(at(C_CHUNKS), 5);
        // 2 of 7 ms waiting for locks: a quarter or more.
        assert_eq!(at(C_WHY_LOCKS), 6_500);
        assert_eq!(at(C_MOST), 6_500);
        assert_eq!((*held(&CRIT_WORST)).map(|w| w.stood), Some(6_500));
        for s in &CRIT {
            s.store(0, Relaxed);
        }
        held(&CRIT_WORST).take();
    }
}
