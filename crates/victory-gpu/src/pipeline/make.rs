//! Host pipelines are made by workers, not by the title thread that first
//! records a draw with them. Translating a shader and the host driver's
//! compile take from milliseconds to seconds each (structurisation of the
//! biggest compute programs ~0.4 s, some driver compiles 3.4 s), and
//! the title's first world frame wants over 1,200 new pipelines: made
//! on its recording threads, that frame took more than 30 s and the
//! title's GPU watchdog ended the run (decision 0007, "Pipelines made off
//! the title's threads").
//!
//! A first use queues the pipeline and waits for it within a budget per
//! frame, so the cheap ones (menus, one-off passes such as a colour-grading
//! bake) are there at once as before; past the budget a draw or dispatch
//! whose pipeline is not ready is dropped, as an untranslated one is.
//!
//! The default budget is half a second per title frame. A pass the title
//! runs only once and whose pipeline takes longer is lost. Passes over the
//! screen (no vertex input, no depth) have workers and a longer budget of
//! their own ([`screen_budget`]): the title fills its lighting tables with
//! such draws once, at the world's first frame, and behind a world's worth of
//! pipelines they were dropped; that run had no lamps and no diffuse light to
//! its end (run textures-d2, the first after a new translation; Belobug
//! 18e57db8 found the same).
//!
//! What a drop loses differs by pipeline ([`Class`]): an ordinary draw is
//! drawn again next frame, a dispatch's results and a one-time table stay
//! lost or stale. Drops and waits are counted by class always ([`TALLY`], a
//! line every 10 s while they change, and at exit). With
//! `VICTORY_PIPELINE_LASTING_WAIT=1` the dispatches and lasting draws wait
//! for their pipeline past the budget ([`wait_lasting`]); with
//! `VICTORY_PIPELINE_HOLD=1` the title waits where it has built its render
//! phases until the queue is empty ([`hold_until_made`]). Both after GIMZZY
//! larp 2.0.0 (GPL-3.0-or-later; study `gimzzy-pipelines-fable-1206.md`, 6,
//! items 1 and 2), written anew here.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::Shader;
use super::host::{GraphicsState, HostPipeline};

/// What a host pipeline is made from, and the host pipeline once made.
pub(crate) struct Pending {
    shaders: Vec<Arc<Shader>>,
    pub(crate) graphics: Option<Box<GraphicsState>>,
    queue_state: AtomicU8,
    /// Taken by a worker from [`Queue::slow`].
    was_slow: AtomicBool,
    made: OnceLock<Option<HostPipeline>>,
    /// What identifies it across runs (shader containers and state), and
    /// whether a draw or dispatch has requested it yet.
    key: String,
    used: AtomicBool,
    /// A pass over the screen ([`GraphicsState::screen_pass`]).
    screen: bool,
    /// Its [`Class`] once looked at (`u8::MAX`: not yet).
    class: AtomicU8,
    /// Queued before the other requested ones ([`Queue::ahead`]): a lasting
    /// wait is under way for it.
    ahead: AtomicBool,
    /// Milliseconds the lasting waits for it took in all; past
    /// [`LASTING_BOUND`] it is not waited for that way again.
    lasting_ms: AtomicU64,
}

// SAFETY: D3D12 objects are free-threaded; the graphics state (whose input
// elements point into its own names) is only read after creation.
unsafe impl Send for Pending {}
// SAFETY: as above.
unsafe impl Sync for Pending {}

impl Pending {
    pub(crate) fn new(shaders: Vec<Arc<Shader>>, graphics: Option<Box<GraphicsState>>) -> Pending {
        let mut key = blake3::Hasher::new();
        for s in &shaders {
            key.update(s.stage.as_bytes());
            key.update(s.hash.as_bytes());
        }
        key.update(graphics.as_ref().map(|g| g.describe()).unwrap_or_default().as_bytes());
        Pending {
            screen: graphics.as_ref().is_some_and(|g| g.screen_pass()),
            shaders,
            graphics,
            queue_state: AtomicU8::new(NOT_QUEUED),
            was_slow: AtomicBool::new(false),
            made: OnceLock::new(),
            key: key.finalize().to_hex()[..32].to_owned(),
            used: AtomicBool::new(false),
            class: AtomicU8::new(u8::MAX),
            ahead: AtomicBool::new(false),
            lasting_ms: AtomicU64::new(0),
        }
    }

    pub(super) fn key(&self) -> &str {
        &self.key
    }

    /// What dropping a draw or dispatch with it loses ([`class_of`]), looked
    /// at on its first use that finds it not made.
    fn class(&self) -> Class {
        if let Some(class) = Class::ALL.get(usize::from(self.class.load(Ordering::Relaxed))) {
            return *class;
        }
        let shaders: Vec<(&str, &str, &[u8])> =
            self.shaders.iter().map(|s| (s.stage, s.hash.as_str(), s.container.as_slice())).collect();
        let class = class_of(&shaders, self.screen);
        self.class.store(class as u8, Ordering::Relaxed);
        class
    }

    fn make(&self) {
        // Not through `OnceLock::get_or_init`: a worker the driver's compiler
        // crashed under stays inside the call for good (see [`guard_start`]),
        // and anyone else asking would wait for it forever.
        if self.made.get().is_none() {
            let made = if is_bad_key(&self.key) {
                SKIPPED_BAD.fetch_add(1, Ordering::Relaxed);
                tracing::warn!(key = self.key, shaders = ?self.shaders, "not made: the driver's compiler crashed on it before");
                None
            } else {
                let _building = crate::timeline::span("pipeline: build a host pipeline");
                let began = Instant::now();
                let made = HostPipeline::new(&self.shaders, self.graphics.as_deref());
                super::library::note_time(&self.key, began.elapsed().as_millis() as u64);
                made
            };
            let _ = self.made.set(made);
        }
        let (lock, done) = &DONE;
        let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
        done.notify_all();
    }
}

/// Pipelines not made for being on the list of those the driver's compiler
/// crashes on.
static SKIPPED_BAD: AtomicU64 = AtomicU64::new(0);

/// The keys of the pipelines the driver's compiler crashed or hung on
/// (`warm-bad.txt` beside the pipeline library). Recorded entries use
/// `<key> fp=<fingerprint> ...` so older binaries still see the key in
/// column one while driver or translator changes retry them automatically;
/// bare `<key> ...` lines remain compatible and `#` begins a comment.
/// Loaded on first use; `VICTORY_WARM_BAD=0` leaves the file unread.
static BAD_KEYS: Mutex<Option<std::collections::HashSet<String>>> = Mutex::new(None);

fn bad_keys<R>(f: impl FnOnce(&mut std::collections::HashSet<String>) -> R) -> R {
    let mut keys = BAD_KEYS.lock().unwrap_or_else(|e| e.into_inner());
    let keys = keys.get_or_insert_with(|| {
        if super::known::bad_list_disabled() {
            return Default::default();
        }
        let listed = super::library::folder()
            .and_then(|d| std::fs::read_to_string(d.join(super::known::WARM_BAD_FILE)).ok())
            .unwrap_or_default();
        if listed.is_empty() {
            return Default::default();
        }
        super::known::parse_bad_keys(&listed, &super::known::fingerprint())
    });
    f(keys)
}

fn is_bad_key(key: &str) -> bool {
    bad_keys(|keys| keys.contains(key))
}

/// Whether the driver's compiler crashes are caught
/// (`VICTORY_COMPILER_GUARD=0`: not).
fn guard_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_COMPILER_GUARD").is_none_or(|v| v != "0"))
}

/// Worker threads that can be told apart by the guard, over the run.
const MAX_SLOTS: usize = 128;
/// Per worker slot: its compile crashed (set in the handler), where.
static CRASHED: [AtomicBool; MAX_SLOTS] = [const { AtomicBool::new(false) }; MAX_SLOTS];
static FAULT_ADDR: [AtomicU64; MAX_SLOTS] = [const { AtomicU64::new(0) }; MAX_SLOTS];
static FAULT_RIP: [AtomicU64; MAX_SLOTS] = [const { AtomicU64::new(0) }; MAX_SLOTS];
static NEXT_SLOT: AtomicUsize = AtomicUsize::new(0);
/// The event the handler signals (a Win32 handle).
static CRASH_EVENT: AtomicUsize = AtomicUsize::new(0);
/// What each slot's worker is making, and whether it takes passes over the
/// screen alone. Never locked by the handler.
static ACTIVE_JOBS: Mutex<Vec<Option<(Arc<Pending>, bool)>>> = Mutex::new(Vec::new());

thread_local! {
    /// This worker's slot (`usize::MAX`: none).
    static WORKER_SLOT: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) };
    /// Whether this thread is inside the compile of a pipeline.
    static COMPILING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A worker's compile of `p`: noted for the guard while it lasts.
struct Compile {
    slot: usize,
}

impl Compile {
    fn begin(slot: usize, p: &Arc<Pending>, screens_only: bool) -> Compile {
        if slot < MAX_SLOTS && guard_on() {
            let mut jobs = ACTIVE_JOBS.lock().unwrap_or_else(|e| e.into_inner());
            if jobs.len() < MAX_SLOTS {
                jobs.resize(MAX_SLOTS, None);
            }
            jobs[slot] = Some((p.clone(), screens_only));
            COMPILING.set(true);
        }
        Compile { slot }
    }
}

impl Drop for Compile {
    fn drop(&mut self) {
        if COMPILING.replace(false) && self.slot < MAX_SLOTS {
            let mut jobs = ACTIVE_JOBS.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(job) = jobs.get_mut(self.slot) {
                *job = None;
            }
        }
    }
}

/// Installs the handler for the driver's compiler crashing (AMD's does on an
/// RX 9070 XT, and not on the same pipelines in every run: an access of the
/// first pages in `amdxc64.dll`) and the thread that deals with what it
/// left. The handler does the least there is: it notes where, signals, and
/// leaves the worker asleep for good. No allocation, no lock, no file: the
/// crash may have been under any of them. The watcher puts the pipeline on
/// the list of those left out (`warm-bad.txt`), says it is not made, gives
/// the worker's place in the counts back and starts another worker.
fn guard_start() {
    use windows_sys::Win32::System::Diagnostics::Debug::AddVectoredExceptionHandler;
    use windows_sys::Win32::System::Threading::CreateEventW;
    static ONCE: std::sync::Once = std::sync::Once::new();
    if !guard_on() {
        return;
    }
    ONCE.call_once(|| {
        // SAFETY: an unnamed auto-reset event, no security attributes.
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if event.is_null() {
            tracing::warn!("no event for the driver's compiler crashes: they are not caught");
            return;
        }
        CRASH_EVENT.store(event as usize, Ordering::Release);
        let spawned = std::thread::Builder::new().name("victory-pipeline-watch".into()).spawn(watch);
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "no thread for the driver's compiler crashes: they are not caught");
            return;
        }
        // SAFETY: a handler that lives as long as the process.
        unsafe {
            AddVectoredExceptionHandler(1, Some(compiler_crashed));
        }
        tracing::info!("the driver's compiler crashing on a worker is caught (VICTORY_COMPILER_GUARD=0: not)");
    });
}

/// The handler: a worker inside a compile read or wrote one of the first
/// pages. See [`guard_start`].
unsafe extern "system" fn compiler_crashed(
    info: *mut windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_POINTERS,
) -> i32 {
    use windows_sys::Win32::System::Threading::{SetEvent, Sleep};
    const ACCESS_VIOLATION: i32 = 0xc000_0005_u32 as i32;
    const CONTINUE_SEARCH: i32 = 0;
    // SAFETY: the system passes a live record.
    let record = unsafe { &*(*info).ExceptionRecord };
    if record.ExceptionCode != ACCESS_VIOLATION || record.NumberParameters < 2 || record.ExceptionInformation[1] >= 0x10000 {
        return CONTINUE_SEARCH;
    }
    if !COMPILING.try_with(|c| c.get()).unwrap_or(false) {
        return CONTINUE_SEARCH;
    }
    let slot = WORKER_SLOT.try_with(|s| s.get()).unwrap_or(usize::MAX);
    if slot >= MAX_SLOTS {
        return CONTINUE_SEARCH;
    }
    let _ = COMPILING.try_with(|c| c.set(false));
    FAULT_ADDR[slot].store(record.ExceptionInformation[1] as u64, Ordering::Relaxed);
    #[cfg(target_arch = "x86_64")]
    // SAFETY: the system passes a live context.
    FAULT_RIP[slot].store(unsafe { (*(*info).ContextRecord).Rip }, Ordering::Relaxed);
    CRASHED[slot].store(true, Ordering::Release);
    let event = CRASH_EVENT.load(Ordering::Acquire);
    if event != 0 {
        // SAFETY: the event lives as long as the process.
        unsafe { SetEvent(event as windows_sys::Win32::Foundation::HANDLE) };
    }
    loop {
        // SAFETY: a plain sleep.
        unsafe { Sleep(u32::MAX - 1) };
    }
}

/// The thread that deals with the workers the compiler crashed under.
fn watch() {
    use windows_sys::Win32::System::Threading::{INFINITE, WaitForSingleObject};
    loop {
        let event = CRASH_EVENT.load(Ordering::Acquire);
        // SAFETY: the event lives as long as the process.
        unsafe { WaitForSingleObject(event as windows_sys::Win32::Foundation::HANDLE, INFINITE) };
        for slot in 0..MAX_SLOTS {
            if CRASHED[slot].swap(false, Ordering::AcqRel) {
                lost(slot);
            }
        }
    }
}

/// The worker at `slot` is gone with the pipeline it was making.
fn lost(slot: usize) {
    let job = {
        let mut jobs = ACTIVE_JOBS.lock().unwrap_or_else(|e| e.into_inner());
        jobs.get_mut(slot).and_then(Option::take)
    };
    let Some((p, screens_only)) = job else {
        return;
    };
    tracing::error!(
        key = p.key,
        shaders = ?p.shaders,
        rip = format_args!("{:#x}", FAULT_RIP[slot].load(Ordering::Relaxed)),
        address = format_args!("{:#x}", FAULT_ADDR[slot].load(Ordering::Relaxed)),
        "the driver's compiler crashed making a pipeline: it is left out, the worker is replaced"
    );
    let known = bad_keys(|keys| !keys.insert(p.key.clone()));
    if !known && let Some(dir) = super::library::folder() {
        use std::io::Write;
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join(super::known::WARM_BAD_FILE));
        if let Ok(mut f) = file {
            let fingerprint = super::known::fingerprint();
            let reason = format!("ended the compiler in a run: {:?}", p.shaders);
            let _ = writeln!(f, "{}", super::known::format_bad_entry(&p.key, &fingerprint, &reason));
        }
    }
    let _ = p.made.set(None);
    if p.was_slow.swap(false, Ordering::Relaxed) {
        let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        queue.slow_now = queue.slow_now.saturating_sub(1);
        AVAILABLE.notify_all();
    }
    {
        let (lock, done) = &DONE;
        let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
        done.notify_all();
    }
    FINISHED.fetch_add(1, Ordering::Release);
    if WAITING.fetch_sub(1, Ordering::Relaxed) == 1 {
        drained();
    }
    if !spawn_worker(screens_only) {
        tracing::warn!("no worker to take the place of the one the compiler crashed under");
    }
}

/// Why a pipeline has no host pipeline (diagnostics): its shaders that do
/// not translate, else "refused" or "being made"; `None` if it has one.
#[cfg(feature = "diagnostics")]
pub(crate) fn missing(p: &Pending) -> Option<String> {
    match p.made.get() {
        Some(Some(_)) => None,
        None => Some("being made".into()),
        Some(None) => {
            let failed: Vec<String> = p
                .shaders
                .iter()
                .filter(|s| matches!(s.translated.get(), Some(None)))
                .map(|s| format!("{} {}", s.stage, s.hash))
                .collect();
            Some(if failed.is_empty() {
                format!("refused {:?}", p.shaders)
            } else {
                failed.join(" + ")
            })
        }
    }
}

/// The hashes of the shaders `p` is made of.
pub(crate) fn hashes(p: &Pending) -> String {
    let hashes: Vec<&str> = p.shaders.iter().map(|s| s.hash.as_str()).collect();
    hashes.join("+")
}

/// Signalled whenever a worker has made a pipeline.
static DONE: (Mutex<()>, Condvar) = (Mutex::new(()), Condvar::new());

/// Waiting allowed per title frame, over all threads
/// (`VICTORY_PIPELINE_WAIT_MS`, 500; the overlay's menu changes it).
fn wait_budget() -> Duration {
    Duration::from_millis(crate::live::PIPELINE_WAIT_MS.get().max(0.0) as u64)
}

/// As [`wait_budget`], for passes over the screen (`VICTORY_SCREEN_WAIT_MS`,
/// 10 s; 0: like the others). Below the title's 30 s watchdog.
fn screen_budget() -> Duration {
    static BUDGET: OnceLock<Duration> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        let millis = std::env::var("VICTORY_SCREEN_WAIT_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(10_000);
        Duration::from_millis(millis)
    })
}

/// Whether passes over the screen go before the others.
fn screens_first() -> bool {
    !screen_budget().is_zero()
}

/// Pipelines queued and not made yet.
static DISCOVERED: AtomicU64 = AtomicU64::new(0);
static WAITING: AtomicU64 = AtomicU64::new(0);

/// Pipelines queued and not made yet (for the frame line).
pub(crate) fn waiting() -> u64 {
    WAITING.load(Ordering::Relaxed)
}

/// The host pipeline if it is made (or is made within the frame's budget,
/// or for a lasting class within [`LASTING_BOUND`]); queues it on first use.
pub(crate) fn ready(p: &Arc<Pending>) -> Option<&HostPipeline> {
    // A still-pending pipeline was requested by the title too. Prewarm it
    // on the next launch, even if this run never got to use it.
    if !p.used.load(Ordering::Relaxed) && !p.used.swap(true, Ordering::Relaxed) {
        super::library::note_used(&p.key);
    }
    if p.made.get().is_none() {
        let class = p.class();
        let lasting = waits_lasting(class, lasting_wait(), p.lasting_ms.load(Ordering::Relaxed));
        if lasting {
            p.ahead.store(true, Ordering::Relaxed);
        }
        start(p, REQUESTED);
        let began = Instant::now();
        if lasting {
            wait_lasting(p, crate::frame::current());
        } else {
            wait(p, crate::frame::current());
        }
        TALLY.add(class, began.elapsed(), p.made.get().is_none());
    }
    p.made.get()?.as_ref()
}

/// What dropping a draw or dispatch loses, by its pipeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Class {
    /// An ordinary draw: drawn again next frame.
    Draw = 0,
    /// A dispatch: later passes and frames read what it writes.
    Compute = 1,
    /// A draw whose target outlives the frame: a pass over the screen, one
    /// of the title's one-time tables and bakes, or a pixel pass of its
    /// culling chain.
    Lasting = 2,
}

impl Class {
    const ALL: [Class; 3] = [Class::Draw, Class::Compute, Class::Lasting];

    fn name(self) -> &'static str {
        match self {
            Class::Draw => "draw",
            Class::Compute => "compute",
            Class::Lasting => "lasting",
        }
    }
}

/// The class of a pipeline of `shaders` (stage, hash as logged, container),
/// a pass over the screen or not. A pipeline of one compute shader is
/// [`Class::Compute`]; lasting are the passes over the screen (the title
/// fills its lighting tables with them once), the pixel shaders of
/// `crate::draw::BAKE_PIXEL_SHADERS` and `ONE_TIME_PIXEL_SHADERS` (dropped
/// once, their targets stay zero for the run: black skin, dark interiors)
/// and a pixel pass of the culling chain ([`in_cull_chain`]).
fn class_of(shaders: &[(&str, &str, &[u8])], screen: bool) -> Class {
    if let [(stage, ..)] = shaders
        && *stage == "compute"
    {
        return Class::Compute;
    }
    let once = |hash: &str| {
        crate::draw::BAKE_PIXEL_SHADERS.contains(&hash) || crate::draw::ONE_TIME_PIXEL_SHADERS.contains(&hash)
    };
    let lasting = shaders
        .iter()
        .any(|&(stage, hash, container)| once(hash) || (stage == "pixel" && in_cull_chain(&super::program_name(container))));
    if screen || lasting { Class::Lasting } else { Class::Draw }
}

/// Whether the program named `name` ([`super::program_name`]: no group, no
/// hash) is a link of the title's culling on the card: the depth pyramid,
/// the resets of the culling's counts, the culls. One of them dropped leaves
/// the indirect draws with another frame's counts and objects flicker.
/// (The names are those of GIMZZY larp 2.0.0's `cullfirst.rs`, after DILIH;
/// GPL-3.0-or-later.)
fn in_cull_chain(name: &str) -> bool {
    const PARTS: [&str; 10] = [
        "DepthPyramid",
        "DownsampleMinDepth",
        "HiZ",
        "Hiz",
        "BatchCull",
        "CullMeshlets",
        "CulledMeshlet",
        "BatchCSCull",
        "BatchNoCull",
        "CullMaskPass",
    ];
    name == "CS_Visibility" || PARTS.iter().any(|part| name.contains(part))
}

/// `VICTORY_PIPELINE_LASTING_WAIT=1` (`on`, `true`; off by default): the
/// dispatches and lasting draws ([`Class`]) wait for their pipeline past the
/// frame's budget ([`wait_lasting`]), the launcher's FAST budget of 50 ms
/// included; ordinary draws keep the budget.
pub(crate) fn lasting_wait() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = switch_asked(std::env::var("VICTORY_PIPELINE_LASTING_WAIT").ok().as_deref());
        if on {
            tracing::info!(
                bound_s = LASTING_BOUND.as_secs(),
                "pipelines: dispatches, one-time tables, the culling chain and passes over the screen wait for their pipeline \
                 past the frame's budget (VICTORY_PIPELINE_LASTING_WAIT)"
            );
        }
        on
    })
}

/// An opt-in switch's value: `1`, `on` or `true` turn it on.
fn switch_asked(value: Option<&str>) -> bool {
    matches!(value.map(str::trim), Some("1" | "on" | "true"))
}

/// Whether a first use of a pipeline of `class` waits the lasting way: the
/// switch on, not an ordinary draw, and not waited for that long already.
fn waits_lasting(class: Class, switch: bool, waited_ms: u64) -> bool {
    switch && class != Class::Draw && u128::from(waited_ms) < LASTING_BOUND.as_millis()
}

/// The most the lasting waits for one pipeline take in all: one that has
/// not come by then (a compile that never ends) has its work dropped and
/// waits the ordinary way from then on. Below the title's 30 s watchdog
/// when one wait takes it all and the watchdog is not fed.
const LASTING_BOUND: Duration = Duration::from_secs(25);

/// Without the title's watchdog fed ([`feed_watchdog_at`]): the most the
/// lasting waits of one frame take together.
const LASTING_FRAME_UNFED: Duration = Duration::from_secs(20);

/// Lasting waits under way (the watchdog is fed meanwhile, [`keeper`]).
static IN_LASTING: AtomicU64 = AtomicU64::new(0);

/// Waits for `p`, of a lasting class, until it is made or the rest of
/// [`LASTING_BOUND`] has passed (and, with the title's watchdog not fed,
/// the frame's [`LASTING_FRAME_UNFED`]). The frame's budget is not used.
fn wait_lasting(p: &Pending, frame: u64) {
    keeper();
    let fed = HEARTBEAT.load(Ordering::Relaxed) != 0;
    let rest = LASTING_BOUND.saturating_sub(Duration::from_millis(p.lasting_ms.load(Ordering::Relaxed)));
    // The frame's part when the watchdog is not fed: taken whole, what was
    // not used given back.
    static SPENT: Mutex<(u64, Duration)> = Mutex::new((u64::MAX, Duration::ZERO));
    let limit = if fed {
        rest
    } else {
        let mut spent = SPENT.lock().unwrap_or_else(|e| e.into_inner());
        if spent.0 != frame {
            *spent = (frame, Duration::ZERO);
        }
        let take = rest.min(LASTING_FRAME_UNFED.saturating_sub(spent.1));
        spent.1 += take;
        take
    };
    let waiting = crate::timeline::span("pipeline: a lasting first use waits for its host pipeline");
    IN_LASTING.fetch_add(1, Ordering::Relaxed);
    let started = Instant::now();
    let (lock, done) = &DONE;
    let mut held = lock.lock().unwrap_or_else(|e| e.into_inner());
    while p.made.get().is_none() {
        let left = limit.saturating_sub(started.elapsed());
        if left.is_zero() {
            break;
        }
        held = done.wait_timeout(held, left.min(Duration::from_secs(1))).unwrap_or_else(|e| e.into_inner()).0;
    }
    drop(held);
    IN_LASTING.fetch_sub(1, Ordering::Relaxed);
    waiting.end();
    let waited = started.elapsed().min(limit);
    if !fed {
        let mut spent = SPENT.lock().unwrap_or_else(|e| e.into_inner());
        if spent.0 == frame {
            spent.1 = spent.1.saturating_sub(limit - waited);
        }
    }
    let total = p.lasting_ms.fetch_add(waited.as_millis() as u64, Ordering::Relaxed) + waited.as_millis() as u64;
    let made = p.made.get().is_some();
    if !made && u128::from(total) >= LASTING_BOUND.as_millis() {
        tracing::warn!(
            s = total / 1000,
            being_made = WAITING.load(Ordering::Relaxed),
            shaders = ?p.shaders,
            "pipelines: a lasting wait gave up, its work is dropped and its pipeline waited for as an ordinary draw's from \
             now on (VICTORY_PIPELINE_LASTING_WAIT)"
        );
    } else if waited >= Duration::from_secs(2) {
        tracing::info!(
            ms = waited.as_millis() as u64,
            made,
            fed,
            shaders = ?p.shaders,
            "pipelines: a lasting first use waited for its pipeline (VICTORY_PIPELINE_LASTING_WAIT)"
        );
    }
}

/// Per [`Class`]: first uses that found the pipeline not made (each waited,
/// if only for nothing), those of them dropped (still not made after it),
/// and the microseconds waited. Counted with or without the switches; only
/// a use of a pipeline not made yet comes here.
struct Tally([[AtomicU64; 3]; 3]);

impl Tally {
    const fn new() -> Tally {
        Tally([const { [const { AtomicU64::new(0) }; 3] }; 3])
    }

    fn add(&self, class: Class, waited: Duration, dropped: bool) {
        let counts = &self.0[class as usize];
        counts[0].fetch_add(1, Ordering::Relaxed);
        if dropped {
            counts[1].fetch_add(1, Ordering::Relaxed);
        }
        counts[2].fetch_add(waited.as_micros() as u64, Ordering::Relaxed);
    }

    fn get(&self) -> [[u64; 3]; 3] {
        self.0.each_ref().map(|counts| counts.each_ref().map(|n| n.load(Ordering::Relaxed)))
    }
}

static TALLY: Tally = Tally::new();

/// The counts as the log says them: `draw waits=W drops=D wait_ms=M |
/// compute ... | lasting ...`.
fn tally_text(counts: &[[u64; 3]; 3]) -> String {
    let classes: Vec<String> = Class::ALL
        .iter()
        .map(|&class| {
            let [waits, drops, us] = counts[class as usize];
            format!("{} waits={waits} drops={drops} wait_ms={}", class.name(), us / 1000)
        })
        .collect();
    classes.join(" | ")
}

/// The whole line: `pipeline drops <when>: <counts> | lasting_wait=on|off hold=on|off`.
fn tally_line(when: &str, counts: &[[u64; 3]; 3]) -> String {
    let on = |on: bool| if on { "on" } else { "off" };
    format!(
        "pipeline drops {when}: {} | lasting_wait={} hold={}",
        tally_text(counts),
        on(lasting_wait()),
        on(hold_on())
    )
}

/// The counts since the start, said once at the run's end.
pub(crate) fn tally_at_exit() {
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| tracing::info!("{}", tally_line("at exit", &TALLY.get())));
}

/// The title's watchdog heartbeat (an 8-byte value in its data), 0 while
/// not known: the watchdog ends the title when it stays the same for 30 s.
static HEARTBEAT: AtomicUsize = AtomicUsize::new(0);

/// The heartbeat of the title's watchdog is at `at` (its code compared by
/// `victory_loader::pipeline_hold::heartbeat`): fed while a lasting wait or
/// the hold is under way.
pub(crate) fn feed_watchdog_at(at: usize) {
    HEARTBEAT.store(at, Ordering::Relaxed);
    keeper();
    tracing::info!(
        "pipelines: the title's watchdog is fed while a lasting wait or the hold is under way \
         (VICTORY_PIPELINE_LASTING_WAIT, VICTORY_PIPELINE_HOLD)"
    );
}

/// Half seconds a lasting wait or the hold was under way: progress for our
/// own hang watch, which would take a held title for a hung one.
static WAIT_TICKS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn wait_ticks() -> u64 {
    WAIT_TICKS.load(Ordering::Relaxed)
}

/// Starts, once, the thread that every half second feeds the title's
/// watchdog while a lasting wait or the hold is under way, and every 10 s
/// says the drop counts if they changed.
fn keeper() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let spawned = std::thread::Builder::new().name("victory-pipeline-keeper".into()).spawn(|| {
            let mut said = [[0u64; 3]; 3];
            let mut ticks = 0u64;
            loop {
                std::thread::sleep(Duration::from_millis(500));
                ticks += 1;
                if IN_LASTING.load(Ordering::Relaxed) != 0 || HOLDING.load(Ordering::Relaxed) {
                    WAIT_TICKS.fetch_add(1, Ordering::Relaxed);
                    let at = HEARTBEAT.load(Ordering::Relaxed);
                    if at != 0 {
                        // SAFETY: the heartbeat of this build of the title,
                        // an aligned 8-byte value in its data (compared by
                        // the loader); the title only stores times there
                        // and its watchdog compares them.
                        unsafe { (*(at as *const AtomicU64)).fetch_add(1, Ordering::Relaxed) };
                    }
                }
                if ticks.is_multiple_of(20) {
                    let now = TALLY.get();
                    if now != said {
                        said = now;
                        tracing::info!("{}", tally_line("(since start)", &now));
                    }
                }
            }
        });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "pipelines: no thread to count drops and feed the title's watchdog");
        }
    });
}

/// Makes `p` on this thread if it is not made yet (waiting for a worker
/// that is making it); whether it has a host pipeline.
pub(crate) fn now(p: &Arc<Pending>) -> bool {
    p.make();
    p.made.get().is_some_and(|made| made.is_some())
}

/// At the title's creation of a pipeline: starts it at once if an earlier
/// run drew with it (during loading, so the world's first frames find it).
pub(crate) fn early(p: &Arc<Pending>) {
    if !p.shaders.is_empty() && super::library::wanted_early(&p.key) {
        super::library::EARLY.fetch_add(1, Ordering::Relaxed);
        start(p, EARLY);
    }
}

/// Whether the frame's budget is one for all threads together: a thread
/// that waits takes what is left of it and gives back what it did not
/// use. Counted only when a wait had ended, the budget was one per thread:
/// each of the title's five recording threads began its first wait of a
/// frame with nothing counted yet and waited the whole half second, 2.5 s
/// of waiting in every frame in which pipelines were being made (runs
/// 34-49: "2504 ms waiting for pipelines" in each such frame).
/// On by default; `VICTORY_PIPELINE_WAIT_SHARED=0` counts as before.
fn shared_budget() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PIPELINE_WAIT_SHARED").is_none_or(|v| v != "0"))
}

/// Waits for `p` while frame `frame` has budget left.
fn wait(p: &Pending, frame: u64) {
    let screen = p.screen && screens_first();
    let budget = if screen { screen_budget() } else { wait_budget() };
    if budget.is_zero() {
        return;
    }
    // The frame the budget belongs to, and what was waited of it (or is
    // taken by a thread waiting now); of the passes over the screen too.
    static SPENT: [Mutex<(u64, Duration)>; 2] = [const { Mutex::new((u64::MAX, Duration::ZERO)) }; 2];
    let spent_of = &SPENT[usize::from(screen)];
    let shared = shared_budget();
    let left = {
        let mut spent = spent_of.lock().unwrap_or_else(|e| e.into_inner());
        if spent.0 != frame {
            *spent = (frame, Duration::ZERO);
        }
        let left = budget.saturating_sub(spent.1);
        if shared {
            spent.1 += left;
        }
        left
    };
    if left.is_zero() {
        return;
    }
    let waiting = crate::timeline::span("pipeline: first use waits for a host pipeline");
    let started = Instant::now();
    let (lock, done) = &DONE;
    let mut held = lock.lock().unwrap_or_else(|e| e.into_inner());
    while p.made.get().is_none() {
        let rest = left.saturating_sub(started.elapsed());
        if rest.is_zero() {
            break;
        }
        held = done.wait_timeout(held, rest).unwrap_or_else(|e| e.into_inner()).0;
    }
    drop(held);
    let waited = started.elapsed().min(left);
    waiting.end();
    if screen && waited > Duration::from_millis(500) {
        tracing::info!(
            ms = waited.as_millis() as u64,
            made = p.made.get().is_some(),
            shaders = ?p.shaders,
            "a pass over the screen was waited for (VICTORY_SCREEN_WAIT_MS=0: dropped past half a second a frame)"
        );
    }
    {
        let mut spent = spent_of.lock().unwrap_or_else(|e| e.into_inner());
        // A frame that began meanwhile has its own budget.
        if spent.0 == frame {
            if shared {
                spent.1 = spent.1.saturating_sub(left - waited);
            } else {
                spent.1 += waited;
            }
        }
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(
        crate::copystat::C::PipelineWaitUs,
        started.elapsed().as_micros() as u64,
    );
}

const NOT_QUEUED: u8 = 0;
const EARLY: u8 = 1;
const REQUESTED: u8 = 2;
const MAKING: u8 = 3;

/// How many workers may make pipelines at once that are known to take long
/// and that no draw has asked for: a quarter of them. On a fresh cache (a
/// change of the translator or the driver) the early list begins with
/// programs that take tens of seconds each: all 16 workers were in them
/// through the whole of the title's loading, 97 pipelines made in 20 s, and
/// the first minute and a half of the world ran at 0.5 to 1.6 s a frame,
/// dropping up to 2,900 draws a frame (run shaders-1).
/// `VICTORY_PIPELINE_SLOW=0`: in the order the title creates them, as before.
fn slow_limit() -> usize {
    static LIMIT: OnceLock<usize> = OnceLock::new();
    *LIMIT.get_or_init(|| {
        if std::env::var_os("VICTORY_PIPELINE_SLOW").is_some_and(|v| v == "0") {
            usize::MAX
        } else {
            (worker_count(None, std::thread::available_parallelism().map_or(2, |n| n.get())) / 4).max(1)
        }
    })
}

struct Queue {
    /// Requested passes over the screen: before all others, and the only ones
    /// [`SCREEN_WORKERS`] take.
    screen: VecDeque<Arc<Pending>>,
    early: VecDeque<Arc<Pending>>,
    /// Those of the early ones known to take long, and how many of them are
    /// being made ([`slow_limit`]).
    slow: VecDeque<Arc<Pending>>,
    slow_now: usize,
    /// Requested ones a lasting wait is under way for ([`Pending::ahead`]):
    /// before the ordinary draws' (a cold run requests thousands of those).
    ahead: VecDeque<Arc<Pending>>,
    requested: VecDeque<Arc<Pending>>,
}

impl Queue {
    const fn new() -> Self {
        Self {
            screen: VecDeque::new(),
            early: VecDeque::new(),
            slow: VecDeque::new(),
            slow_now: 0,
            ahead: VecDeque::new(),
            requested: VecDeque::new(),
        }
    }

    /// Queues an unrequested pipeline or promotes one queued at creation.
    /// Returns whether it is new to the queue, or `None` if nothing changed.
    fn push(&mut self, p: &Arc<Pending>, priority: u8) -> Option<bool> {
        self.push_as(p, priority, slow_limit() != usize::MAX && super::library::slow(&p.key))
    }

    fn push_as(&mut self, p: &Arc<Pending>, priority: u8, slow: bool) -> Option<bool> {
        let prev = p.queue_state.load(Ordering::Relaxed);
        if prev >= priority {
            return None;
        }
        p.queue_state.store(priority, Ordering::Relaxed);
        if priority == REQUESTED && p.screen && screens_first() {
            self.screen.push_back(p.clone());
        } else if priority == REQUESTED && p.ahead.load(Ordering::Relaxed) {
            self.ahead.push_back(p.clone());
        } else if priority == REQUESTED {
            self.requested.push_back(p.clone());
        } else if slow {
            self.slow.push_back(p.clone());
        } else {
            self.early.push_back(p.clone());
        }
        Some(prev == NOT_QUEUED)
    }

    fn pop(&mut self, screens_only: bool, slow_limit: usize) -> Option<Arc<Pending>> {
        // An early entry can have been promoted and claimed already.
        let unclaimed = |list: &mut VecDeque<Arc<Pending>>| {
            std::iter::from_fn(|| list.pop_front()).find(|p| p.queue_state.load(Ordering::Relaxed) == EARLY)
        };
        let mut p = self.screen.pop_front();
        if p.is_none() && !screens_only {
            p = self.ahead.pop_front().or_else(|| self.requested.pop_front()).or_else(|| unclaimed(&mut self.early));
            if p.is_none() && self.slow_now < slow_limit {
                p = unclaimed(&mut self.slow);
                if let Some(p) = &p {
                    p.was_slow.store(true, Ordering::Relaxed);
                    self.slow_now += 1;
                }
            }
        }
        let p = p?;
        p.queue_state.store(MAKING, Ordering::Relaxed);
        Some(p)
    }
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue::new());
static AVAILABLE: Condvar = Condvar::new();

/// Start or promote work for a draw without waiting behind the entire early
/// list. Queue changes and worker claims happen under the same lock.
fn start(p: &Arc<Pending>, priority: u8) {
    if p.queue_state.load(Ordering::Relaxed) >= priority {
        return;
    }
    if !workers() {
        if p.queue_state.swap(MAKING, Ordering::Relaxed) == NOT_QUEUED {
            DISCOVERED.fetch_add(1, Ordering::Release);
            p.make();
            FINISHED.fetch_add(1, Ordering::Release);
        }
        return;
    }
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(new) = queue.push(p, priority) {
        if new {
            DISCOVERED.fetch_add(1, Ordering::Release);
            PEAK.fetch_max(WAITING.fetch_add(1, Ordering::Relaxed) + 1, Ordering::Relaxed);
        }
        // (One woken could be a worker that takes passes over the screen
        // alone: it would leave the pipeline to nobody.)
        AVAILABLE.notify_all();
    }
}

/// Workers that make passes over the screen alone, besides the others.
const SCREEN_WORKERS: usize = 2;

fn next(screens_only: bool) -> Arc<Pending> {
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        // While the title is held nothing else wants the processors: every
        // worker may take the long ones.
        let slow = if HOLDING.load(Ordering::Relaxed) { usize::MAX } else { slow_limit() };
        if let Some(p) = queue.pop(screens_only, slow) {
            return p;
        }
        queue = AVAILABLE.wait(queue).unwrap_or_else(|e| e.into_inner());
    }
}

/// How many workers make pipelines: `asked` (`VICTORY_PIPELINE_WORKERS`, 1 to
/// 64), else two thirds of the logical processors, 2 to 16. They run below the
/// title's own threads, and a cold cache queues hundreds at once.
fn worker_count(asked: Option<usize>, processors: usize) -> usize {
    match asked {
        Some(n) => n.clamp(1, 64),
        None => (processors * 2 / 3).clamp(2, 16),
    }
}

/// Starts the workers ([`worker_count`]) on first use.
fn workers() -> bool {
    static RUNNING: OnceLock<bool> = OnceLock::new();
    *RUNNING.get_or_init(|| {
        let mut running = false;
        let workers = worker_count(
            std::env::var("VICTORY_PIPELINE_WORKERS")
                .ok()
                .and_then(|v| v.trim().parse().ok()),
            std::thread::available_parallelism().map_or(2, |n| n.get()),
        );
        tracing::info!(workers, "pipeline workers");
        let screens = if screens_first() { SCREEN_WORKERS } else { 0 };
        guard_start();
        keeper();
        for i in 0..workers + screens {
            if spawn_worker(i >= workers) {
                running = true;
            }
        }
        running
    })
}

/// Starts one worker: one for passes over the screen alone, or one of the
/// others.
fn spawn_worker(screens_only: bool) -> bool {
    let slot = NEXT_SLOT.fetch_add(1, Ordering::Relaxed);
    let spawned = std::thread::Builder::new()
        .name(format!("victory-pipelines-{slot}"))
        .spawn(move || {
            WORKER_SLOT.set(slot);
            // Below the title's own threads (loading, recording),
            // and the streaming one, which is below normal itself
            // (`VICTORY_PIPELINE_LOWEST=0`: level with it, as before).
            let lowest = !screens_only && std::env::var_os("VICTORY_PIPELINE_LOWEST").is_none_or(|v| v != "0");
            // SAFETY: a plain call on our own thread.
            unsafe {
                use windows::Win32::System::Threading::*;
                let priority = if lowest { THREAD_PRIORITY_LOWEST } else { THREAD_PRIORITY_BELOW_NORMAL };
                let _ = SetThreadPriority(GetCurrentThread(), priority);
            }
            loop {
                let p = next(screens_only);
                {
                    // (If the compiler crashes in here this thread never
                    // returns: `lost` does what follows for it.)
                    let _compile = Compile::begin(slot, &p, screens_only);
                    p.make();
                }
                if p.was_slow.load(Ordering::Relaxed) {
                    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                    queue.slow_now -= 1;
                    AVAILABLE.notify_all();
                }
                FINISHED.fetch_add(1, Ordering::Release);
                if WAITING.fetch_sub(1, Ordering::Relaxed) == 1 {
                    drained();
                } else {
                    super::library::save(false);
                }
            }
        });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "no pipeline worker");
        false
    } else {
        true
    }
}

/// The most pipelines waiting at once since the workers last ran out.
static PEAK: AtomicU64 = AtomicU64::new(0);

/// The workers ran out of work: logged after a batch of 10 or more, and
/// the cache saved (at most every 20 s).
fn drained() {
    use super::library::{EARLY, LOADED, MADE};
    if PEAK.swap(0, Ordering::Relaxed) >= 10 {
        tracing::info!(
            made = MADE.load(Ordering::Relaxed),
            loaded = LOADED.load(Ordering::Relaxed),
            started_early = EARLY.load(Ordering::Relaxed),
            "host pipelines all made"
        );
        tracing::info!("{}", super::library::paths_line());
    }
    super::library::save(false);
}

/// Pipelines the workers took off the queue, made or not (the hold's
/// progress).
static FINISHED: AtomicU64 = AtomicU64::new(0);

pub(super) fn progress() -> (u64, u64) {
    (FINISHED.load(Ordering::Acquire), DISCOVERED.load(Ordering::Acquire))
}

/// `VICTORY_PIPELINE_HOLD=1` (`on`, `true`; off by default): the title is
/// held where it has built its render phases until the queue is empty
/// ([`hold_until_made`]).
pub(crate) fn hold_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| switch_asked(std::env::var("VICTORY_PIPELINE_HOLD").ok().as_deref()))
}

/// Whether the title stands in [`hold_until_made`].
static HOLDING: AtomicBool = AtomicBool::new(false);

/// The hold gives up with this many or fewer left and none finished for
/// [`STUCK_AFTER`] (a compile that never ends; GIMZZY larp's guard), and
/// whatever is left with none finished for [`NOTHING_AFTER`] (every worker
/// stuck).
const STUCK_LEFT: u64 = 16;
const STUCK_AFTER: Duration = Duration::from_secs(90);
const NOTHING_AFTER: Duration = Duration::from_secs(300);

/// Whether the hold gives up with `left` queued and none finished for
/// `quiet`.
fn stuck(left: u64, quiet: Duration) -> bool {
    (left <= STUCK_LEFT && quiet >= STUCK_AFTER) || quiet >= NOTHING_AFTER
}

/// Returns when no pipeline is queued or being made (or the queue is
/// [`stuck`]). Called on the title's thread right after its
/// `frame_render_phases_create` built the render phases (the loader's
/// detour, `victory_loader::pipeline_hold`): their constructors create the
/// title's second batch of pipelines, and there it waits for its own
/// pipeline jobs, which under us are over at once. Only what our queue holds
/// is waited for: the pipelines started early (`early-pipelines.txt`) and
/// those draws asked for. Says the count left every 5 s; the title's
/// watchdog is fed meanwhile ([`keeper`]).
pub(crate) fn hold_until_made() {
    if !hold_on() {
        return;
    }
    static CALLS: AtomicU64 = AtomicU64::new(0);
    let call = CALLS.fetch_add(1, Ordering::Relaxed) + 1;
    keeper();
    let began = Instant::now();
    let queued = WAITING.load(Ordering::Relaxed);
    let finished_before = FINISHED.load(Ordering::Relaxed);
    HOLDING.store(true, Ordering::Relaxed);
    {
        // The workers asleep for the limit on long ones look again.
        let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        AVAILABLE.notify_all();
    }
    let mut last = (finished_before, Instant::now());
    let mut told = Instant::now();
    let mut gave_up = false;
    loop {
        let left = WAITING.load(Ordering::Relaxed);
        if left == 0 {
            break;
        }
        let finished = FINISHED.load(Ordering::Relaxed);
        if finished != last.0 {
            last = (finished, Instant::now());
        } else if stuck(left, last.1.elapsed()) {
            tracing::warn!(
                left,
                quiet_s = last.1.elapsed().as_secs(),
                "pipelines: stuck, none finished for a while; the title goes on without them (VICTORY_PIPELINE_HOLD)"
            );
            gave_up = true;
            break;
        }
        if told.elapsed() >= Duration::from_secs(5) {
            told = Instant::now();
            tracing::info!(
                "pipelines: {left} left (the title held at its render phases for {} s, {} made since; VICTORY_PIPELINE_HOLD)",
                began.elapsed().as_secs(),
                finished - finished_before
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    HOLDING.store(false, Ordering::Relaxed);
    tracing::info!(
        call,
        queued_at_start = queued,
        made = FINISHED.load(Ordering::Relaxed) - finished_before,
        ms = began.elapsed().as_millis() as u64,
        gave_up,
        fed = HEARTBEAT.load(Ordering::Relaxed) != 0,
        "pipelines: the title's render phases are built; it was held until the queue was empty (VICTORY_PIPELINE_HOLD)"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_count_follows_the_processors_and_the_switch() {
        assert_eq!(worker_count(None, 1), 2);
        assert_eq!(worker_count(None, 24), 16);
        assert_eq!(worker_count(None, 64), 16);
        assert_eq!(worker_count(Some(0), 24), 1);
        assert_eq!(worker_count(Some(20), 24), 20);
    }

    /// A first use queues the pipeline and, within the budget, gets the
    /// worker's answer (here: no host pipeline for no shaders).
    #[test]
    fn first_use_is_made_by_a_worker() {
        let p = Arc::new(Pending::new(Vec::new(), None));
        assert!(ready(&p).is_none());
        assert_ne!(p.queue_state.load(Ordering::Relaxed), NOT_QUEUED);
        let started = Instant::now();
        while p.made.get().is_none() && started.elapsed() < Duration::from_secs(10) {
            std::thread::yield_now();
        }
        assert!(matches!(p.made.get(), Some(None)));
    }

    /// A pipeline the compiler crashed on is not made again: no compile.
    #[test]
    fn a_pipeline_on_the_bad_list_is_not_compiled() {
        let mut p = Pending::new(Vec::new(), None);
        p.key = "bad-pipeline-test".to_owned();
        bad_keys(|keys| keys.insert(p.key.clone()));
        let before = SKIPPED_BAD.load(Ordering::Relaxed);
        p.make();
        assert!(matches!(p.made.get(), Some(None)));
        assert!(SKIPPED_BAD.load(Ordering::Relaxed) > before);
    }

    #[test]
    fn pending_pipeline_is_recorded_for_the_next_launch() {
        let mut p = Pending::new(Vec::new(), None);
        p.key = "pending-pipeline-test".to_owned();
        // Simulate a worker that has taken the job but cannot finish it yet.
        p.queue_state.store(MAKING, Ordering::Relaxed);
        let p = Arc::new(p);

        assert!(!super::super::library::wanted_early(&p.key));
        assert!(ready(&p).is_none());
        assert!(p.made.get().is_none());
        assert!(super::super::library::wanted_early(&p.key));
    }

    #[test]
    fn draws_promote_early_pipelines_without_claiming_them_twice() {
        let earlier = Arc::new(Pending::new(Vec::new(), None));
        let promoted = Arc::new(Pending::new(Vec::new(), None));
        let requested = Arc::new(Pending::new(Vec::new(), None));
        let mut queue = Queue::new();

        assert_eq!(queue.push(&earlier, EARLY), Some(true));
        assert_eq!(queue.push(&promoted, EARLY), Some(true));
        assert_eq!(queue.push(&requested, REQUESTED), Some(true));
        assert_eq!(queue.push(&promoted, REQUESTED), Some(false));
        assert_eq!(queue.push(&promoted, REQUESTED), None);

        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &requested));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &promoted));
        assert_eq!(queue.push(&promoted, REQUESTED), None);
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &earlier));
        assert!(queue.pop(false, 1).is_none());
    }

    #[test]
    fn pipelines_known_to_take_long_leave_workers_for_the_others() {
        let new = || Arc::new(Pending::new(Vec::new(), None));
        let (long, longer, asked, quick) = (new(), new(), new(), new());
        let mut queue = Queue::new();
        for p in [&long, &longer, &asked] {
            assert_eq!(queue.push_as(p, EARLY, true), Some(true));
        }
        assert_eq!(queue.push_as(&quick, EARLY, false), Some(true));
        // The quick one first, then one long one at a time; one a draw asks
        // for waits for nobody.
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &quick));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &long));
        assert!(queue.pop(false, 1).is_none());
        assert_eq!(queue.push_as(&asked, REQUESTED, true), Some(false));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &asked));
        assert!(!asked.was_slow.load(Ordering::Relaxed));
        assert!(queue.pop(false, 1).is_none());
        queue.slow_now -= 1;
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &longer));
        assert!(queue.pop(false, 1).is_none());
    }

    /// Which pipelines are lasting: dispatches, passes over the screen, the
    /// one-time tables and bakes by hash, the culling chain's pixel passes by
    /// name; every other draw is ordinary.
    #[test]
    fn the_class_follows_the_stages_hashes_and_names() {
        let named = b"\0x:PS_DownsampleMinDepth_0123abcd_Wrapped\0".as_slice();
        let plain = b"\0x:PS_Hair_0123abcd_Wrapped\0".as_slice();
        assert_eq!(class_of(&[("compute", "0000000000000000", plain)], false), Class::Compute);
        assert_eq!(class_of(&[("compute", "0000000000000000", named)], false), Class::Compute);
        assert_eq!(class_of(&[("vertex", "1", plain), ("pixel", "2", plain)], false), Class::Draw);
        assert_eq!(class_of(&[("vertex", "1", plain), ("pixel", "2", plain)], true), Class::Lasting);
        assert_eq!(class_of(&[("vertex", "1", plain), ("pixel", "2", named)], false), Class::Lasting);
        // A name of the chain counts in a pixel shader only.
        assert_eq!(class_of(&[("vertex", "1", named), ("pixel", "2", plain)], false), Class::Draw);
        assert_eq!(class_of(&[("mesh", "1", named), ("pixel", "2", plain)], false), Class::Draw);
        // The bakes and the one-time tables, by hash.
        for hash in crate::draw::BAKE_PIXEL_SHADERS.iter().chain(&crate::draw::ONE_TIME_PIXEL_SHADERS) {
            assert_eq!(class_of(&[("vertex", "1", plain), ("pixel", hash, plain)], false), Class::Lasting, "{hash}");
        }
        assert_eq!(crate::draw::ONE_TIME_PIXEL_SHADERS.len(), 8);
        // No pipeline at all (a shader that did not come) is an ordinary one.
        assert_eq!(class_of(&[], false), Class::Draw);
        // A pipeline looks once, and keeps it.
        let compute = Arc::new(Pending::new(vec![super::super::shader("compute", b"x:CS_Thing_0123abcd_Wrapped")], None));
        assert_eq!(compute.class(), Class::Compute);
        assert_eq!(compute.class.load(Ordering::Relaxed), Class::Compute as u8);
        let mut screen = Pending::new(Vec::new(), None);
        screen.screen = true;
        assert_eq!(screen.class(), Class::Lasting);
    }

    #[test]
    fn the_culling_chain_is_known_by_name() {
        for name in [
            "CS_InitDepthPyramid3x3",
            "CS_DepthPyramid4",
            "PS_DownsampleMinDepth",
            "CS_InitBatchCullDispatchArgs",
            "CS_InitTotalCulledMeshlets",
            "CS_AllocBatchCSCullOutput",
            "CS_BatchCullMeshlets_Prev",
            "CS_Tree_BatchCull",
            "CS_Visibility",
            "CS_CullMaskPass",
            "PS_HiZ",
        ] {
            assert!(in_cull_chain(name), "{name}");
        }
        for name in ["CS_LodBlend", "PS_Visibility2", "CS_Tonemap", "unnamed"] {
            assert!(!in_cull_chain(name), "{name}");
        }
        assert_eq!(super::super::program_name(b"\0g:CS_Tree_BatchCull_0123abcd_Wrapped\0"), "CS_Tree_BatchCull");
    }

    /// Only with the switch, only the lasting classes, and only until a
    /// pipeline has had its 25 s.
    #[test]
    fn lasting_waits_need_the_switch_and_end() {
        assert!(!waits_lasting(Class::Compute, false, 0));
        assert!(!waits_lasting(Class::Draw, true, 0));
        assert!(waits_lasting(Class::Compute, true, 0));
        assert!(waits_lasting(Class::Lasting, true, 24_999));
        assert!(!waits_lasting(Class::Lasting, true, 25_000));
        assert!(switch_asked(Some("1")) && switch_asked(Some(" on ")) && switch_asked(Some("true")));
        assert!(!switch_asked(None) && !switch_asked(Some("0")) && !switch_asked(Some("off")) && !switch_asked(Some("")));
    }

    /// A lasting wait ends when a worker has made the pipeline, not at a
    /// budget, and is not counted as a drop.
    #[test]
    fn a_lasting_wait_ends_when_the_pipeline_is_made() {
        let p = Arc::new(Pending::new(Vec::new(), None));
        let maker = p.clone();
        let worker = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            let _ = maker.made.set(None);
            let (lock, done) = &DONE;
            let _held = lock.lock().unwrap();
            done.notify_all();
        });
        let started = Instant::now();
        wait_lasting(&p, u64::MAX - 7);
        assert!(p.made.get().is_some());
        assert!(started.elapsed() >= Duration::from_millis(250));
        assert!(started.elapsed() < Duration::from_secs(15));
        assert!(p.lasting_ms.load(Ordering::Relaxed) < 15_000);
        worker.join().unwrap();
    }

    /// The hold gives up with 16 or fewer left and none finished for 90 s,
    /// or with any number left and none finished for 300 s.
    #[test]
    fn the_hold_gives_up_only_when_stuck() {
        assert!(!stuck(16, Duration::from_secs(89)));
        assert!(stuck(16, Duration::from_secs(90)));
        assert!(stuck(1, Duration::from_secs(120)));
        assert!(!stuck(17, Duration::from_secs(90)));
        assert!(!stuck(5000, Duration::from_secs(299)));
        assert!(stuck(5000, Duration::from_secs(300)));
        assert!(!stuck(0, Duration::from_secs(10)));
    }

    /// Waits, drops and time by class, and the text the log greps for.
    #[test]
    fn drops_and_waits_are_counted_by_class() {
        let tally = Tally::new();
        tally.add(Class::Draw, Duration::from_millis(50), true);
        tally.add(Class::Draw, Duration::from_millis(20), false);
        tally.add(Class::Compute, Duration::from_micros(2500), false);
        tally.add(Class::Lasting, Duration::from_secs(3), true);
        let counts = tally.get();
        assert_eq!(counts, [[2, 1, 70_000], [1, 0, 2_500], [1, 1, 3_000_000]]);
        assert_eq!(
            tally_text(&counts),
            "draw waits=2 drops=1 wait_ms=70 | compute waits=1 drops=0 wait_ms=2 | lasting waits=1 drops=1 wait_ms=3000"
        );
        assert!(tally_line("at exit", &counts).starts_with("pipeline drops at exit: draw waits=2 drops=1 wait_ms=70 | "));
        assert!(tally_line("at exit", &counts).contains(" | lasting_wait="));
    }

    /// A requested pipeline a lasting wait is under way for goes before the
    /// other requested ones (after the passes over the screen).
    #[test]
    fn lasting_ones_go_before_the_other_requested() {
        let new = |ahead: bool| {
            let p = Pending::new(Vec::new(), None);
            p.ahead.store(ahead, Ordering::Relaxed);
            Arc::new(p)
        };
        let (draw, lasting) = (new(false), new(true));
        let mut queue = Queue::new();
        assert_eq!(queue.push_as(&draw, REQUESTED, false), Some(true));
        assert_eq!(queue.push_as(&lasting, REQUESTED, false), Some(true));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &lasting));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &draw));
        assert!(queue.pop(false, 1).is_none());
    }

    /// Passes over the screen go before all others, and workers of their own
    /// take nothing else.
    #[test]
    fn passes_over_the_screen_go_first() {
        let of = |screen| {
            let mut p = Pending::new(Vec::new(), None);
            p.screen = screen;
            Arc::new(p)
        };
        let (world, screen) = (of(false), of(true));
        let mut queue = Queue::new();
        assert_eq!(queue.push(&world, REQUESTED), Some(true));
        assert_eq!(queue.push(&screen, REQUESTED), Some(true));
        assert!(Arc::ptr_eq(&queue.pop(true, 1).unwrap(), &screen));
        assert!(queue.pop(true, 1).is_none());
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &world));
    }
}
