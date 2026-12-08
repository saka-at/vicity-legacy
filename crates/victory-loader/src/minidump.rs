//! Our own minidumps, with every thread's stack, beside the crash log.
//!
//! The title's crash handler writes a dump of its own, but only when it
//! crashes, and its hang watchdog (+0x2215a60) crashes on purpose only after
//! 30 s without its heartbeat, by then often with the interesting thread
//! moved on. So:
//! - an unhandled exception writes a `crash` dump ([`write`] from the
//!   unhandled-exception report, ahead of the title's own filter);
//! - [`watch_for_hangs`] writes a `hang` dump once the frames stop for
//!   `VICTORY_HANG_DUMP` seconds (20 by default, 0 off), before the title's
//!   watchdog fires, and again on a later stall (at most [`MAX_HANG_DUMPS`]).
//!
//! `VICTORY_DUMP`: `0`/`off` writes none; `full` the whole committed memory
//! (gigabytes: the title's heaps, to walk its tables afterwards); anything
//! else the default: threads, stacks, handles, the images' data sections
//! (the title's globals) and the memory the stacks point at.
//!
//! A dump is written by a helper process, our own executable started with
//! the [`HELPER_COMMAND`] sub-command ([`helper_main`]): `MiniDumpWriteDump`
//! of the own process suspends the other threads and then waits for ever
//! when one of them holds a lock it needs (the process heap's, the
//! loader's), which left a crashed game frozen with its window up.
//!
//! The helper is started ahead, with the switches ([`Standby`]), and waits
//! for an event. The crashing thread writes the request into a block of
//! ours the helper reads, sets the event and waits for the helper to end, at
//! most `VICTORY_MINIDUMP_WAIT_MS` (20 s; 300 s for `full` dumps), then ends
//! it: system calls only, no heap, no loader (starting a process takes the
//! process heap's lock, so a helper is not started after the fault unless
//! the standby one is gone or busy). The hang watch starts the next standby
//! helper after its dump. `VICTORY_MINIDUMP_INPROC=1` writes the dump from
//! inside the process as before (also used when no helper can be started);
//! a watchdog thread started with the switches then ends the process if
//! that dump has not returned in time.

use std::ffi::{OsStr, OsString, c_void};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, GetLastError, HANDLE, WAIT_OBJECT_0,
    WAIT_TIMEOUT,
};
use windows_sys::Win32::System::Diagnostics::Debug::{
    EXCEPTION_POINTERS, IncludeModuleCallback, IncludeThreadCallback,
    MINIDUMP_CALLBACK_INFORMATION, MINIDUMP_CALLBACK_INPUT, MINIDUMP_CALLBACK_OUTPUT,
    MINIDUMP_EXCEPTION_INFORMATION, MINIDUMP_TYPE, MiniDumpWithDataSegs, MiniDumpWithFullMemory,
    MiniDumpWithFullMemoryInfo, MiniDumpWithHandleData, MiniDumpWithIndirectlyReferencedMemory,
    MiniDumpWithProcessThreadData, MiniDumpWithThreadInfo, MiniDumpWithUnloadedModules,
    MiniDumpWriteDump, ModuleCallback, ReadProcessMemory, ThreadCallback, ThreadExCallback,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CreateEventW, CreateProcessW, GetCurrentProcess, GetCurrentProcessId,
    GetCurrentThreadId, GetExitCodeProcess, INFINITE, OpenProcess, PROCESS_DUP_HANDLE,
    PROCESS_INFORMATION, PROCESS_QUERY_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_VM_READ,
    STARTUPINFOW, SetEvent, TerminateProcess, WaitForMultipleObjects, WaitForSingleObject,
};

/// Hang dumps written per process at most.
pub(crate) const MAX_HANG_DUMPS: u32 = 3;

/// The sub-command of our executable that writes a dump of another process
/// ([`helper_main`]; internal, not shown in the help).
pub const HELPER_COMMAND: &str = "minidump-helper";

/// How dumps are written, made ready by [`write_dumps_to`]; none are
/// written until it is set.
static SETUP: OnceLock<Setup> = OnceLock::new();

struct Setup {
    /// The folder dumps go to (the helper creates it).
    dir: PathBuf,
    /// What starts the helper; `None` when our executable's path is unknown.
    helper: Option<Helper>,
    /// `VICTORY_MINIDUMP_INPROC=1`: dumps from inside the process.
    in_process: bool,
    /// How long a dump may take, either way.
    wait_ms: u32,
    /// What ends the process when an in-process dump does not return.
    watchdog: Option<&'static Watchdog>,
}

/// Writes our dumps into `dir` (created when the first is written). Reads
/// the switches and prepares everything the crash path needs, so that it
/// neither reads the environment nor allocates.
pub fn write_dumps_to(dir: PathBuf) {
    let kind = kind();
    if SETUP.get().is_some() {
        return;
    }
    let wait_ms = wait_ms(std::env::var("VICTORY_MINIDUMP_WAIT_MS").ok().as_deref(), kind);
    let in_process = std::env::var_os("VICTORY_MINIDUMP_INPROC").is_some_and(|v| v == "1");
    let helper = match std::env::current_exe() {
        Ok(exe) => Some(Helper::new(&exe, &[HELPER_COMMAND], &dir, wait_ms)),
        Err(e) => {
            tracing::warn!(error = %e, "own executable unknown: dumps are written in-process");
            None
        }
    };
    let watchdog = if kind == Kind::Off { None } else { Watchdog::start() };
    if SETUP.set(Setup { dir, helper, in_process, wait_ms, watchdog }).is_ok() {
        start_standby();
    }
}

/// The helper waiting for the next dump ([`Standby`]); null while none is.
static STANDBY: std::sync::atomic::AtomicPtr<Standby> =
    std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

/// Starts a standby helper when none waits (dumps on, not in-process).
fn start_standby() {
    let Some(setup) = SETUP.get() else { return };
    let (false, Some(helper)) = (setup.in_process || kind() == Kind::Off, &setup.helper) else {
        return;
    };
    if !STANDBY.load(Ordering::Acquire).is_null() {
        return;
    }
    match Standby::start(helper) {
        Ok(standby) => {
            let standby = std::ptr::from_ref(standby).cast_mut();
            if STANDBY.compare_exchange(std::ptr::null_mut(), standby, Ordering::AcqRel, Ordering::Acquire).is_err() {
                // SAFETY: ours, not shared: another standby got in first.
                unsafe { (*standby).end() };
            }
        }
        Err(e) => tracing::warn!(error = %e, "the standby dump helper was not started"),
    }
}

/// What a dump holds (`VICTORY_DUMP`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Off,
    Normal,
    Full,
}

pub(crate) fn kind_from(value: Option<&str>) -> Kind {
    match value.map(str::trim) {
        Some("0" | "off") => Kind::Off,
        Some("full") => Kind::Full,
        _ => Kind::Normal,
    }
}

fn kind() -> Kind {
    static KIND: OnceLock<Kind> = OnceLock::new();
    *KIND.get_or_init(|| kind_from(std::env::var("VICTORY_DUMP").ok().as_deref()))
}

/// The kind's name on the helper's command line.
fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Full => "full",
        _ => "normal",
    }
}

pub(crate) fn dump_type(kind: Kind) -> MINIDUMP_TYPE {
    let normal = MiniDumpWithDataSegs
        | MiniDumpWithHandleData
        | MiniDumpWithIndirectlyReferencedMemory
        | MiniDumpWithProcessThreadData
        | MiniDumpWithThreadInfo
        | MiniDumpWithUnloadedModules
        | MiniDumpWithFullMemoryInfo;
    match kind {
        Kind::Full => normal | MiniDumpWithFullMemory,
        _ => normal,
    }
}

/// `VICTORY_MINIDUMP_WAIT_MS`: how long a dump may take, in milliseconds;
/// by default 20 s, or 300 s for a `full` dump (gigabytes to write).
pub(crate) fn wait_ms(value: Option<&str>, kind: Kind) -> u32 {
    let default = if kind == Kind::Full { 300_000 } else { 20_000 };
    value
        .and_then(|v| v.trim().parse::<u32>().ok())
        .filter(|&ms| ms > 0 && ms != INFINITE)
        .unwrap_or(default)
}

/// `victory-<unix time>-<pid>-<reason>.dmp`.
pub(crate) fn file_name(reason: &str, unix: u64, pid: u32) -> String {
    format!("victory-{unix}-{pid}-{reason}.dmp")
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Why no dump was written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    /// `VICTORY_DUMP=0`.
    Off,
    /// [`write_dumps_to`] was not called.
    NoFolder,
    /// The helper did not start (the system's error code).
    NotStarted(u32),
    /// The helper took longer than this many milliseconds and was ended.
    TimedOut(u32),
    /// The standby helper had ended (another is started instead).
    StandbyGone,
    /// The helper ended with this code ([`helper_main`]).
    Helper(u32),
    /// The in-process dump failed.
    InProcess,
    /// Another in-process dump is being written.
    Busy,
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Off => write!(f, "dumps are off (VICTORY_DUMP=0)"),
            Self::NoFolder => write!(f, "no dump folder set"),
            Self::NotStarted(e) => write!(f, "the dump helper could not be started (error {e})"),
            Self::TimedOut(ms) => write!(
                f,
                "the dump helper took longer than {} s and was ended (VICTORY_MINIDUMP_WAIT_MS)",
                ms / 1000
            ),
            Self::Helper(code) => write!(f, "the dump helper failed: {}", helper_failure(*code)),
            Self::StandbyGone => write!(f, "the standby dump helper had ended"),
            Self::InProcess => write!(f, "the in-process dump failed"),
            Self::Busy => write!(f, "another dump was being written"),
        }
    }
}

/// A dump written.
#[derive(Debug)]
pub(crate) struct Dumped {
    pub(crate) path: PathBuf,
    /// Written in-process because the helper could not be started (its
    /// system error code).
    pub(crate) helper_not_started: Option<u32>,
}

/// Writes a dump of this process into the folder set by [`write_dumps_to`],
/// by the helper process (see the module's notes), and returns its path.
///
/// # Safety
/// `exception` is null, or the pointers of an exception being dispatched on
/// this thread (they stay valid while the helper reads them).
pub(crate) unsafe fn write(
    reason: &str,
    exception: *const EXCEPTION_POINTERS,
) -> Result<Dumped, Failure> {
    let kind = kind();
    if kind == Kind::Off {
        return Err(Failure::Off);
    }
    let setup = SETUP.get().ok_or(Failure::NoFolder)?;
    let mut not_started = None;
    if let (false, Some(helper)) = (setup.in_process, &setup.helper) {
        // The standby helper (taken: no other dump uses it), else one
        // started now.
        let standby = STANDBY.swap(std::ptr::null_mut(), Ordering::AcqRel);
        // SAFETY: a leaked standby, now only ours.
        let standby = unsafe { standby.as_ref() };
        // SAFETY: forwarded from the caller.
        let dumped = match standby.map(|s| unsafe { s.dump(reason, kind, exception) }) {
            Some(Err(Failure::StandbyGone)) | None => {
                // SAFETY: forwarded from the caller.
                unsafe { dump_by_helper(helper, reason, kind, exception) }
            }
            Some(dumped) => dumped,
        };
        match dumped {
            Ok(unix) => {
                // SAFETY: a plain query.
                let pid = unsafe { GetCurrentProcessId() };
                let path = setup.dir.join(file_name(reason, unix, pid));
                return Ok(Dumped { path, helper_not_started: None });
            }
            Err(Failure::NotStarted(e)) => not_started = Some(e),
            Err(failure) => return Err(failure),
        }
    }
    // The process ends with the exception's code if the dump hangs.
    let code = if exception.is_null() {
        1
    } else {
        // SAFETY: forwarded from the caller.
        unsafe { (*(*exception).ExceptionRecord).ExceptionCode as u32 }
    };
    // SAFETY: forwarded from the caller.
    let path = unsafe {
        write_in_process(&setup.dir, reason, kind, exception, setup.watchdog, setup.wait_ms, code)
    }?;
    Ok(Dumped { path, helper_not_started: not_started })
}

// --- The helper's side -------------------------------------------------

/// Exit codes of [`helper_main`] besides 0 (written).
const HELPER_BAD_ARGUMENTS: u32 = 2;
const HELPER_NO_PROCESS: u32 = 3;
const HELPER_NO_FILE: u32 = 4;
const HELPER_DUMP_FAILED: u32 = 5;
/// A standby helper whose process ended without asking.
const HELPER_PARENT_GONE: u32 = 6;

fn helper_failure(code: u32) -> &'static str {
    match code {
        HELPER_BAD_ARGUMENTS => "arguments not understood",
        HELPER_NO_PROCESS => "the process could not be opened",
        HELPER_NO_FILE => "the file could not be created",
        HELPER_DUMP_FAILED => "MiniDumpWriteDump failed",
        HELPER_PARENT_GONE => "the process it waited for ended",
        _ => "it ended unexpectedly",
    }
}

/// What the helper is asked to write.
#[derive(Debug, PartialEq, Eq)]
struct Request {
    pid: u32,
    tid: u32,
    /// The address of the `EXCEPTION_POINTERS` in the process dumped; 0 none.
    exception: usize,
    kind: Kind,
    path: PathBuf,
}

fn hex(arg: &OsString) -> Option<usize> {
    usize::from_str_radix(arg.to_str()?.strip_prefix("0x")?, 16).ok()
}

impl Request {
    /// `<pid> <thread id> <0x exception pointers> normal|full <path>`.
    fn parse(args: &[OsString]) -> Option<Self> {
        let [pid, tid, exception, kind, path] = args else { return None };
        Some(Self {
            pid: pid.to_str()?.parse().ok()?,
            tid: tid.to_str()?.parse().ok()?,
            exception: hex(exception)?,
            kind: kind_named(kind.to_str()?)?,
            path: PathBuf::from(path),
        })
    }
}

fn kind_named(name: &str) -> Option<Kind> {
    match name {
        "normal" => Some(Kind::Normal),
        "full" => Some(Kind::Full),
        _ => None,
    }
}

/// What a standby helper waits with: `standby <pid> <0x event handle in
/// that process> <0x address of its Block> <folder>`.
#[derive(Debug, PartialEq, Eq)]
struct Wait {
    pid: u32,
    event: usize,
    block: usize,
    dir: PathBuf,
}

impl Wait {
    fn parse(args: &[OsString]) -> Option<Self> {
        let [standby, pid, event, block, dir] = args else { return None };
        (standby == "standby").then_some(())?;
        Some(Self {
            pid: pid.to_str()?.parse().ok()?,
            event: hex(event)?,
            block: hex(block)?,
            dir: PathBuf::from(dir),
        })
    }
}

/// The helper: writes a dump of the process the arguments name (`<pid>
/// <thread id> <0x address of its EXCEPTION_POINTERS, or 0x0> normal|full
/// <path>`, the arguments after [`HELPER_COMMAND`]), or waits for a
/// process to ask for one (`standby <pid> <0x event> <0x block> <folder>`,
/// [`Standby`]); returns the exit code, 0 when written.
pub fn helper_main(args: &[OsString]) -> i32 {
    if let Some(wait) = Wait::parse(args) {
        // SAFETY: the values name an event and a block in that process.
        return unsafe { stand_by(&wait) } as i32;
    }
    let Some(request) = Request::parse(args) else {
        eprintln!(
            "{HELPER_COMMAND}: expected <pid> <thread id> <0x exception pointers> normal|full <path>, \
             or standby <pid> <0x event> <0x block> <folder>"
        );
        return HELPER_BAD_ARGUMENTS as i32;
    };
    // SAFETY: the request names another process; its pointers are read
    // from there (`ClientPointers`).
    unsafe { write_for(&request) as i32 }
}

/// A standby helper: waits until the process sets the event (or ends),
/// reads the request from its block and writes the dump.
///
/// # Safety
/// `wait.event` and `wait.block` are an event handle and the address of a
/// [`Block`] in the process `wait.pid`.
unsafe fn stand_by(wait: &Wait) -> u32 {
    // SAFETY: plain calls; the handles are closed below.
    unsafe {
        let parent = OpenProcess(
            PROCESS_QUERY_INFORMATION | PROCESS_VM_READ | PROCESS_DUP_HANDLE | PROCESS_SYNCHRONIZE,
            0,
            wait.pid,
        );
        if parent.is_null() {
            return HELPER_NO_PROCESS;
        }
        let parent = Owned(parent);
        let mut event = std::ptr::null_mut();
        let own = GetCurrentProcess();
        if DuplicateHandle(parent.0, wait.event as HANDLE, own, &mut event, 0, 0, DUPLICATE_SAME_ACCESS) == 0 {
            return HELPER_NO_PROCESS;
        }
        let event = Owned(event);
        if WaitForMultipleObjects(2, [event.0, parent.0].as_ptr(), 0, INFINITE) != WAIT_OBJECT_0 {
            return HELPER_PARENT_GONE;
        }
        let mut block = Block::default();
        let read = ReadProcessMemory(
            parent.0,
            wait.block as *const c_void,
            (&raw mut block).cast(),
            size_of::<Block>(),
            std::ptr::null_mut(),
        );
        let reason = block.reason.get(..block.reason_len as usize).and_then(|r| std::str::from_utf8(r).ok());
        let (true, Some(reason), Some(kind)) = (read != 0, reason, block.kind()) else {
            return HELPER_BAD_ARGUMENTS;
        };
        let request = Request {
            pid: wait.pid,
            tid: block.tid,
            exception: block.exception as usize,
            kind,
            path: wait.dir.join(file_name(reason, block.unix, wait.pid)),
        };
        write_for(&request)
    }
}

/// # Safety
/// `request.exception` is 0 or the address of an `EXCEPTION_POINTERS` in
/// the process `request.pid`, valid while this runs.
unsafe fn write_for(request: &Request) -> u32 {
    use std::os::windows::io::AsRawHandle;
    if let Some(dir) = request.path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // SAFETY: plain call; the handle is closed below.
    let process = unsafe {
        OpenProcess(
            PROCESS_QUERY_INFORMATION | PROCESS_VM_READ | PROCESS_DUP_HANDLE,
            0,
            request.pid,
        )
    };
    if process.is_null() {
        return HELPER_NO_PROCESS;
    }
    // Written under another name until complete: a helper ended for taking
    // too long leaves a `.part`, never a cut `.dmp`.
    let mut part = request.path.clone().into_os_string();
    part.push(".part");
    let part = PathBuf::from(part);
    let Ok(file) = std::fs::File::create(&part) else {
        // SAFETY: opened above.
        unsafe { CloseHandle(process) };
        return HELPER_NO_FILE;
    };
    let info = MINIDUMP_EXCEPTION_INFORMATION {
        ThreadId: request.tid,
        ExceptionPointers: request.exception as *mut EXCEPTION_POINTERS,
        ClientPointers: 1,
    };
    let info_ptr = if request.exception == 0 { std::ptr::null() } else { &raw const info };
    // SAFETY: an open process and file; `info` lives across the call and
    // its pointer is read in the other process (`ClientPointers`).
    let ok = unsafe {
        MiniDumpWriteDump(
            process,
            request.pid,
            file.as_raw_handle(),
            dump_type(request.kind),
            info_ptr,
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    drop(file);
    // SAFETY: opened above.
    unsafe { CloseHandle(process) };
    if ok == 0 || std::fs::rename(&part, &request.path).is_err() {
        let _ = std::fs::remove_file(&part);
        return HELPER_DUMP_FAILED;
    }
    0
}

// --- The crashing process's side -----------------------------------------

/// What starts the helper, prepared at start-up: the crash path only adds
/// numbers and the file's name to a copy of `line`.
pub(crate) struct Helper {
    /// The executable, nul-terminated (`CreateProcessW`'s application name).
    exe: Vec<u16>,
    /// `"<exe>" <args> ` (the args end with [`HELPER_COMMAND`]).
    line: Vec<u16>,
    /// The dump folder with a trailing `\`.
    dir: Vec<u16>,
    wait_ms: u32,
}

fn wide(text: &OsStr) -> impl Iterator<Item = u16> + '_ {
    text.encode_wide()
}

impl Helper {
    /// The helper is `exe` started with `args` and then the request.
    pub(crate) fn new(exe: &Path, args: &[&str], dir: &Path, wait_ms: u32) -> Self {
        let mut line: Vec<u16> = Vec::new();
        line.push(u16::from(b'"'));
        line.extend(wide(exe.as_os_str()));
        line.push(u16::from(b'"'));
        for arg in args {
            line.push(u16::from(b' '));
            line.extend(arg.encode_utf16());
        }
        line.push(u16::from(b' '));
        let mut dir: Vec<u16> = wide(dir.as_os_str()).collect();
        if dir.last().is_none_or(|&c| c != u16::from(b'\\') && c != u16::from(b'/')) {
            dir.push(u16::from(b'\\'));
        }
        Self { exe: wide(exe.as_os_str()).chain([0]).collect(), line, dir, wait_ms }
    }
}

/// Room for a command line in the crash path, claimed without the heap.
const LINE_UNITS: usize = 4096;

struct LineSlot {
    busy: AtomicBool,
    units: std::cell::UnsafeCell<[u16; LINE_UNITS]>,
}

// SAFETY: `units` is only touched by the thread that set `busy`.
unsafe impl Sync for LineSlot {}

/// Two: a crash while the hang watch writes its dump.
static LINES: [LineSlot; 2] = [const {
    LineSlot { busy: AtomicBool::new(false), units: std::cell::UnsafeCell::new([0; LINE_UNITS]) }
}; 2];

/// A command line being built: a static slot, else (all taken, or too
/// short) the heap.
enum Line {
    Slot(&'static LineSlot, usize, bool),
    Heap(Vec<u16>),
}

impl Line {
    fn claim(needed: usize) -> Self {
        if needed <= LINE_UNITS {
            for slot in &LINES {
                if slot.busy.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_ok() {
                    return Self::Slot(slot, 0, false);
                }
            }
        }
        Self::Heap(Vec::with_capacity(needed))
    }

    fn push(&mut self, unit: u16) {
        match self {
            Self::Slot(slot, len, overflow) => {
                if *len == LINE_UNITS {
                    *overflow = true;
                    return;
                }
                // SAFETY: this thread claimed the slot.
                unsafe { (*slot.units.get())[*len] = unit };
                *len += 1;
            }
            Self::Heap(units) => units.push(unit),
        }
    }

    fn extend(&mut self, units: impl IntoIterator<Item = u16>) {
        for unit in units {
            self.push(unit);
        }
    }

    fn ascii(&mut self, text: &str) {
        self.extend(text.bytes().map(u16::from));
    }

    fn decimal(&mut self, mut n: u64) {
        let mut digits = [0u16; 20];
        let mut at = digits.len();
        loop {
            at -= 1;
            digits[at] = u16::from(b'0') + (n % 10) as u16;
            n /= 10;
            if n == 0 {
                break;
            }
        }
        self.extend(digits[at..].iter().copied());
    }

    fn hex(&mut self, n: u64) {
        self.ascii("0x");
        let mut digits = [0u16; 16];
        let mut at = digits.len();
        let mut n = n;
        loop {
            at -= 1;
            digits[at] = u16::from(b"0123456789abcdef"[(n & 15) as usize]);
            n >>= 4;
            if n == 0 {
                break;
            }
        }
        self.extend(digits[at..].iter().copied());
    }

    /// The units, or `None` if they did not fit.
    fn units(&mut self) -> Option<&mut [u16]> {
        match self {
            Self::Slot(_, _, true) => None,
            // SAFETY: this thread claimed the slot.
            Self::Slot(slot, len, false) => {
                // SAFETY: as above.
                let units = unsafe { &mut *slot.units.get() };
                Some(&mut units[..*len])
            }
            Self::Heap(units) => Some(units),
        }
    }
}

impl Drop for Line {
    fn drop(&mut self) {
        if let Self::Slot(slot, ..) = self {
            slot.busy.store(false, Ordering::Release);
        }
    }
}

/// Closes a handle when dropped.
struct Owned(HANDLE);

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: a handle this module opened.
        unsafe { CloseHandle(self.0) };
    }
}

/// Starts `exe` with the command line `command` (nul-terminated, written
/// to by the call as it may), inheriting no handles, without a window.
///
/// # Safety
/// `exe` is nul-terminated.
unsafe fn spawn(exe: &[u16], command: &mut [u16]) -> Result<Owned, Failure> {
    // SAFETY: zeroed is a valid STARTUPINFOW and PROCESS_INFORMATION.
    let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
    startup.cb = size_of::<STARTUPINFOW>() as u32;
    // SAFETY: as above.
    let mut started: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: nul-terminated strings; `command` is writable.
    let ok = unsafe {
        CreateProcessW(
            exe.as_ptr(),
            command.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            CREATE_NO_WINDOW,
            std::ptr::null(),
            std::ptr::null(),
            &startup,
            &mut started,
        )
    };
    if ok == 0 {
        // SAFETY: a plain query.
        return Err(Failure::NotStarted(unsafe { GetLastError() }));
    }
    drop(Owned(started.hThread));
    Ok(Owned(started.hProcess))
}

/// Waits at most `wait_ms` for the helper `process` to end: `Ok` when it
/// wrote the dump; ended (`TerminateProcess`) when it takes longer. System
/// calls only: no heap, no lock of this process.
fn finish(process: &Owned, wait_ms: u32) -> Result<(), Failure> {
    // SAFETY: a process handle of ours.
    let waited = unsafe { WaitForSingleObject(process.0, wait_ms) };
    if waited == WAIT_OBJECT_0 {
        let mut code = u32::MAX;
        // SAFETY: as above.
        unsafe { GetExitCodeProcess(process.0, &mut code) };
        return if code == 0 { Ok(()) } else { Err(Failure::Helper(code)) };
    }
    // Taking too long (or the wait failed): end it. What it wrote stays a
    // `.part` file.
    // SAFETY: as above.
    unsafe {
        TerminateProcess(process.0, 1);
        WaitForSingleObject(process.0, 2000);
    }
    Err(Failure::TimedOut(wait_ms))
}

/// Starts `helper` for a dump of this process and waits for it at most its
/// time limit, ending it after that. Returns the Unix time in the file's
/// name ([`file_name`] with `reason` and our process id). Does not allocate
/// when the paths fit [`LINE_UNITS`] and a slot is free, but starting a
/// process takes the process heap's lock: the crash path asks the
/// [`Standby`] helper first.
///
/// # Safety
/// See [`write`].
pub(crate) unsafe fn dump_by_helper(
    helper: &Helper,
    reason: &str,
    kind: Kind,
    exception: *const EXCEPTION_POINTERS,
) -> Result<u64, Failure> {
    let unix = unix_now();
    // SAFETY: plain queries.
    let (pid, tid) = unsafe { (GetCurrentProcessId(), GetCurrentThreadId()) };
    // `<line><pid> <tid> 0x<exception> <kind> "<dir><name>"\0`.
    let name_units = 8 + 20 + 1 + 10 + 1 + reason.len() + 4;
    let needed = helper.line.len() + helper.dir.len() + name_units + 64;
    let mut line = Line::claim(needed);
    line.extend(helper.line.iter().copied());
    line.decimal(u64::from(pid));
    line.ascii(" ");
    line.decimal(u64::from(tid));
    line.ascii(" ");
    line.hex(exception as u64);
    line.ascii(" ");
    line.ascii(kind_name(kind));
    line.ascii(" \"");
    line.extend(helper.dir.iter().copied());
    line.ascii("victory-");
    line.decimal(unix);
    line.ascii("-");
    line.decimal(u64::from(pid));
    line.ascii("-");
    line.ascii(reason);
    line.ascii(".dmp\"");
    line.push(0);
    let Some(command) = line.units() else {
        return Err(Failure::NotStarted(0));
    };
    // SAFETY: `exe` is nul-terminated.
    let process = unsafe { spawn(&helper.exe, command) }?;
    finish(&process, helper.wait_ms).map(|()| unix)
}

/// The request a [`Standby`] helper reads from our memory once its event is
/// set.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct Block {
    tid: u32,
    /// 1 normal, 2 full.
    kind: u32,
    /// The address of the `EXCEPTION_POINTERS`; 0 none.
    exception: u64,
    unix: u64,
    reason_len: u32,
    reason: [u8; 32],
}

impl Block {
    fn kind(&self) -> Option<Kind> {
        match self.kind {
            1 => Some(Kind::Normal),
            2 => Some(Kind::Full),
            _ => None,
        }
    }
}

/// A helper started ahead (`standby`), waiting for its event: the crash
/// path writes the request into `block`, sets the event and waits for the
/// helper to end, with nothing but system calls. Used once; leaked.
pub(crate) struct Standby {
    process: Owned,
    event: Owned,
    block: std::cell::UnsafeCell<Block>,
    wait_ms: u32,
}

// SAFETY: `block` is written only by the one thread that took the standby
// (from `STANDBY`, or the test that made it).
unsafe impl Sync for Standby {}
// SAFETY: as above; the handles are process-wide.
unsafe impl Send for Standby {}

impl Standby {
    /// Starts `helper` as a standby helper.
    pub(crate) fn start(helper: &Helper) -> Result<&'static Self, String> {
        // SAFETY: a plain call; an auto-reset event, not inheritable.
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if event.is_null() {
            return Err(format!("no event ({})", std::io::Error::last_os_error()));
        }
        let event = Owned(event);
        // The block's address must not move: leaked first, then filled in.
        let standby: &'static mut Self = Box::leak(Box::new(Self {
            process: Owned(std::ptr::null_mut()),
            event,
            block: std::cell::UnsafeCell::new(Block::default()),
            wait_ms: helper.wait_ms,
        }));
        // SAFETY: a plain query.
        let pid = unsafe { GetCurrentProcessId() };
        let mut dir = helper.dir.clone();
        // No `\` before the closing quote (it would escape it).
        if dir.len() > 3 && dir.last() == Some(&u16::from(b'\\')) {
            dir.pop();
        }
        let mut command = helper.line.clone();
        let text = format!(
            "standby {pid} {:#x} {:#x} \"",
            standby.event.0 as usize,
            standby.block.get() as usize
        );
        command.extend(text.encode_utf16());
        command.extend(dir);
        command.extend("\"".encode_utf16().chain([0]));
        // SAFETY: `exe` is nul-terminated.
        match unsafe { spawn(&helper.exe, &mut command) } {
            Ok(process) => {
                standby.process = process;
                Ok(standby)
            }
                Err(e) => Err(e.to_string()),
        }
    }

    /// Has the helper write a dump of this process (see [`dump_by_helper`]);
    /// [`Failure::StandbyGone`] when it has ended already. System calls
    /// only, no heap.
    ///
    /// # Safety
    /// See [`write`]; the caller alone uses this standby.
    pub(crate) unsafe fn dump(
        &self,
        reason: &str,
        kind: Kind,
        exception: *const EXCEPTION_POINTERS,
    ) -> Result<u64, Failure> {
        // SAFETY: our process handle.
        if unsafe { WaitForSingleObject(self.process.0, 0) } != WAIT_TIMEOUT {
            return Err(Failure::StandbyGone);
        }
        let unix = unix_now();
        let mut reason_bytes = [0u8; 32];
        let len = reason.len().min(reason_bytes.len());
        reason_bytes[..len].copy_from_slice(&reason.as_bytes()[..len]);
        // SAFETY: the caller alone uses this standby; the helper reads the
        // block only after the event.
        unsafe {
            *self.block.get() = Block {
                // SAFETY: a plain query.
                tid: GetCurrentThreadId(),
                kind: if kind == Kind::Full { 2 } else { 1 },
                exception: exception as u64,
                unix,
                reason_len: len as u32,
                reason: reason_bytes,
            };
            SetEvent(self.event.0);
        }
        finish(&self.process, self.wait_ms).map(|()| unix)
    }

    /// Ends the helper unused.
    fn end(&self) {
        // SAFETY: our process handle.
        unsafe { TerminateProcess(self.process.0, 0) };
    }
}

// --- In-process, the fallback ------------------------------------------

/// Ends the process when an in-process dump has not returned in time.
///
/// A thread started with the switches that waits on two events: `armed`,
/// then `done` for the time limit, and calls `TerminateProcess` on the
/// process when that runs out. Waits and `TerminateProcess` are system
/// calls that take no lock of the process (not the heap's, not the
/// loader's), and the thread exists before the dump, so nothing it does
/// waits for what the dump or the suspended threads hold. It is left out of
/// the dump's thread list (the dump's callback), which also keeps
/// `MiniDumpWriteDump` from suspending it.
pub(crate) struct Watchdog {
    armed: usize,
    done: usize,
    limit_ms: AtomicU32,
    code: AtomicU32,
    tid: AtomicU32,
}

impl Watchdog {
    /// Starts the watchdog thread; `None` if it could not be.
    pub(crate) fn start() -> Option<&'static Self> {
        // SAFETY: plain calls; auto-reset events, never closed.
        let (armed, done) = unsafe {
            (
                CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()),
                CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()),
            )
        };
        if armed.is_null() || done.is_null() {
            return None;
        }
        let dog: &'static Self = Box::leak(Box::new(Self {
            armed: armed as usize,
            done: done as usize,
            limit_ms: AtomicU32::new(0),
            code: AtomicU32::new(1),
            tid: AtomicU32::new(0),
        }));
        let (ready, started) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("victory-dump-watchdog".into())
            .spawn(move || {
                // SAFETY: a plain query.
                dog.tid.store(unsafe { GetCurrentThreadId() }, Ordering::Release);
                let _ = ready.send(());
                dog.run()
            })
            .ok()?;
        started.recv().ok()?;
        Some(dog)
    }

    fn run(&self) -> ! {
        loop {
            // SAFETY: our events; the process handle is the pseudo handle.
            unsafe {
                WaitForSingleObject(self.armed as HANDLE, INFINITE);
                let limit = self.limit_ms.load(Ordering::Acquire);
                if WaitForSingleObject(self.done as HANDLE, limit) == WAIT_TIMEOUT {
                    TerminateProcess(GetCurrentProcess(), self.code.load(Ordering::Acquire));
                }
            }
        }
    }

    fn arm(&self, limit_ms: u32, code: u32) {
        self.limit_ms.store(limit_ms, Ordering::Release);
        self.code.store(code, Ordering::Release);
        // SAFETY: our event.
        unsafe { SetEvent(self.armed as HANDLE) };
    }

    fn disarm(&self) {
        // SAFETY: our event.
        unsafe { SetEvent(self.done as HANDLE) };
    }

    fn thread_id(&self) -> u32 {
        self.tid.load(Ordering::Acquire)
    }
}

/// One in-process dump at a time (dbghelp is single-threaded).
static IN_PROCESS: AtomicBool = AtomicBool::new(false);

/// [`write_to`] guarded by `watchdog` (the process ends with `code` after
/// `limit_ms` when the dump has not returned).
///
/// # Safety
/// See [`write`].
pub(crate) unsafe fn write_in_process(
    dir: &Path,
    reason: &str,
    kind: Kind,
    exception: *const EXCEPTION_POINTERS,
    watchdog: Option<&'static Watchdog>,
    limit_ms: u32,
    code: u32,
) -> Result<PathBuf, Failure> {
    if IN_PROCESS.swap(true, Ordering::Acquire) {
        return Err(Failure::Busy);
    }
    let file = prepare_file(dir, reason);
    let written = file.and_then(|(path, file)| {
        // SAFETY: forwarded from the caller.
        let ok = unsafe { dump_self_into(&file, kind, exception, watchdog, limit_ms, code) };
        drop(file);
        if ok {
            Some(path)
        } else {
            let _ = std::fs::remove_file(&path);
            None
        }
    });
    IN_PROCESS.store(false, Ordering::Release);
    written.ok_or(Failure::InProcess)
}

/// Creates the folder and the dump's file.
fn prepare_file(dir: &Path, reason: &str) -> Option<(PathBuf, std::fs::File)> {
    std::fs::create_dir_all(dir).ok()?;
    // SAFETY: a plain query.
    let pid = unsafe { GetCurrentProcessId() };
    let path = dir.join(file_name(reason, unix_now(), pid));
    let file = std::fs::File::create(&path).ok()?;
    Some((path, file))
}

/// `MiniDumpWriteDump` of this process into `file`, with `watchdog` armed
/// around it and left out of it. Allocates nothing itself.
///
/// # Safety
/// See [`write`].
unsafe fn dump_self_into(
    file: &std::fs::File,
    kind: Kind,
    exception: *const EXCEPTION_POINTERS,
    watchdog: Option<&'static Watchdog>,
    limit_ms: u32,
    code: u32,
) -> bool {
    use std::os::windows::io::AsRawHandle;
    // SAFETY: plain queries.
    let (pid, tid) = unsafe { (GetCurrentProcessId(), GetCurrentThreadId()) };
    let info = MINIDUMP_EXCEPTION_INFORMATION {
        ThreadId: tid,
        ExceptionPointers: exception.cast_mut(),
        ClientPointers: 0,
    };
    let info_ptr = if exception.is_null() { std::ptr::null() } else { &raw const info };
    let callback = MINIDUMP_CALLBACK_INFORMATION {
        CallbackRoutine: Some(leave_out_thread),
        CallbackParam: watchdog.map_or(0, Watchdog::thread_id) as usize as *mut c_void,
    };
    if let Some(dog) = watchdog {
        dog.arm(limit_ms, code);
    }
    // SAFETY: our own process and an open file; `info` and `callback` live
    // across the call.
    let ok = unsafe {
        MiniDumpWriteDump(
            GetCurrentProcess(),
            pid,
            file.as_raw_handle(),
            dump_type(kind),
            info_ptr,
            std::ptr::null(),
            &raw const callback,
        )
    };
    if let Some(dog) = watchdog {
        dog.disarm();
    }
    ok != 0
}

/// The in-process dump's callback: every thread and module but the thread
/// whose id is `param` (the watchdog's); for the other callbacks what
/// dbghelp's documented example answers. Allocates nothing.
unsafe extern "system" fn leave_out_thread(
    param: *mut c_void,
    input: *const MINIDUMP_CALLBACK_INPUT,
    _output: *mut MINIDUMP_CALLBACK_OUTPUT,
) -> windows_sys::core::BOOL {
    // SAFETY: dbghelp passes its input; the struct is packed, so read it
    // unaligned.
    let input = unsafe { input.read_unaligned() };
    let kind = input.CallbackType as i32;
    if kind == IncludeThreadCallback {
        // SAFETY: the union's member for this callback.
        let thread = unsafe { input.Anonymous.IncludeThread.ThreadId };
        return (param as usize == 0 || thread != param as usize as u32).into();
    }
    [IncludeModuleCallback, ModuleCallback, ThreadCallback, ThreadExCallback].contains(&kind).into()
}

/// [`write_in_process`] into `dir`, of `kind`, without a watchdog.
///
/// # Safety
/// See [`write`].
#[cfg(test)]
pub(crate) unsafe fn write_to(
    dir: &Path,
    reason: &str,
    kind: Kind,
    exception: *const EXCEPTION_POINTERS,
) -> Option<PathBuf> {
    // SAFETY: forwarded from the caller.
    unsafe { write_in_process(dir, reason, kind, exception, None, 0, 1) }.ok()
}

/// When progress has stood still long enough for a hang dump.
pub(crate) struct Stall {
    after: Duration,
    last: u64,
    since: Instant,
    dumped: bool,
    dumps: u32,
}

impl Stall {
    pub(crate) fn new(after: Duration, now: Instant) -> Self {
        Self { after, last: 0, since: now, dumped: false, dumps: 0 }
    }

    /// Takes the progress counter's value at `now`; true once per stall of
    /// `after` (and never before progress began, nor after
    /// [`MAX_HANG_DUMPS`] dumps).
    pub(crate) fn tick(&mut self, progress: u64, now: Instant) -> bool {
        if progress != self.last {
            self.last = progress;
            self.since = now;
            self.dumped = false;
            return false;
        }
        if progress == 0
            || self.dumped
            || self.dumps >= MAX_HANG_DUMPS
            || now.duration_since(self.since) < self.after
        {
            return false;
        }
        self.dumped = true;
        self.dumps += 1;
        true
    }
}

/// `VICTORY_HANG_DUMP`: seconds without progress before a hang dump; 0 off.
pub(crate) fn hang_after(value: Option<&str>) -> Option<Duration> {
    let seconds = value.and_then(|v| v.trim().parse::<f64>().ok()).unwrap_or(20.0);
    (seconds > 0.0).then(|| Duration::try_from_secs_f64(seconds).ok()).flatten()
}

/// What says more of a hang, after its dump ([`report_hangs_with`]).
static HANG_REPORT: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

/// Sets what the hang watch calls after a hang dump and its line (the host
/// renderer's fences and what is in the air, `victory_gpu::hang_report`).
/// It runs on the watch's thread and must not wait for what the stuck
/// threads may hold.
pub fn report_hangs_with(report: fn()) {
    let _ = HANG_REPORT.set(report);
}

/// Starts a thread that writes a `hang` dump (and says so in the crash log)
/// when `progress` (the frames begun) stops moving for `VICTORY_HANG_DUMP`
/// seconds, then calls what [`report_hangs_with`] set. Does nothing when
/// dumps are off. The dump is the helper's, with the same time limit as a
/// crash's ([`write`]).
pub fn watch_for_hangs(progress: fn() -> u64) {
    let Some(after) = hang_after(std::env::var("VICTORY_HANG_DUMP").ok().as_deref()) else {
        return;
    };
    if kind() == Kind::Off || SETUP.get().is_none() {
        return;
    }
    let spawned = std::thread::Builder::new().name("victory-hang-watch".into()).spawn(move || {
        let mut stall = Stall::new(after, Instant::now());
        loop {
            std::thread::sleep(Duration::from_secs(1));
            let frame = progress();
            if !stall.tick(frame, Instant::now()) {
                continue;
            }
            // SAFETY: no exception: a dump of the threads as they are.
            let dumped = unsafe { write("hang", std::ptr::null()) };
            let text = match dumped {
                Ok(dumped) => format!(
                    "VIctory: no frame begun for {:.0} s (still frame {frame}): every thread's stack in {}{}",
                    after.as_secs_f64(),
                    dumped.path.display(),
                    dumped.helper_not_started.map_or(String::new(), |e| format!(
                        " (written in-process: the dump helper could not be started, error {e})"
                    )),
                ),
                Err(failure) => format!(
                    "VIctory: no frame begun for {:.0} s (still frame {frame}); the dump could not be written: {failure}",
                    after.as_secs_f64()
                ),
            };
            tracing::warn!("{text}");
            crate::crash::log_crash(&text);
            if let Some(report) = HANG_REPORT.get() {
                report();
            }
            // The standby helper went with the dump: the next one.
            start_standby();
        }
    });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "hang watch thread not started");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Diagnostics::Debug::{EXCEPTION_RECORD, RtlCaptureContext};
    use windows_sys::Win32::System::Memory::{GetProcessHeap, HeapLock, HeapUnlock};

    #[test]
    fn the_switch_reads_off_full_and_default() {
        assert_eq!(kind_from(None), Kind::Normal);
        assert_eq!(kind_from(Some("0")), Kind::Off);
        assert_eq!(kind_from(Some(" off ")), Kind::Off);
        assert_eq!(kind_from(Some("full")), Kind::Full);
        assert_eq!(kind_from(Some("1")), Kind::Normal);
        assert_ne!(dump_type(Kind::Full) & MiniDumpWithFullMemory, 0);
        assert_eq!(dump_type(Kind::Normal) & MiniDumpWithFullMemory, 0);
        assert_ne!(dump_type(Kind::Normal) & MiniDumpWithDataSegs, 0);
    }

    #[test]
    fn the_wait_defaults_to_20_s_and_300_s_for_full_dumps() {
        assert_eq!(wait_ms(None, Kind::Normal), 20_000);
        assert_eq!(wait_ms(None, Kind::Full), 300_000);
        assert_eq!(wait_ms(Some(" 5000 "), Kind::Full), 5000);
        assert_eq!(wait_ms(Some("0"), Kind::Normal), 20_000);
        assert_eq!(wait_ms(Some("junk"), Kind::Normal), 20_000);
        assert_eq!(wait_ms(Some("4294967295"), Kind::Normal), 20_000);
    }

    #[test]
    fn the_helper_reads_its_request() {
        let args = |list: &[&str]| list.iter().map(OsString::from).collect::<Vec<_>>();
        assert_eq!(
            Request::parse(&args(&["12", "34", "0x7ff0", "full", r"C:\a b\c.dmp"])),
            Some(Request {
                pid: 12,
                tid: 34,
                exception: 0x7ff0,
                kind: Kind::Full,
                path: PathBuf::from(r"C:\a b\c.dmp"),
            })
        );
        assert_eq!(Request::parse(&args(&["12", "34", "0x0", "normal", "x"])).unwrap().exception, 0);
        assert_eq!(Request::parse(&args(&["12", "34", "7ff0", "normal", "x"])), None);
        assert_eq!(Request::parse(&args(&["12", "34", "0x0", "off", "x"])), None);
        assert_eq!(Request::parse(&args(&["12", "34", "0x0", "normal"])), None);
        assert_eq!(helper_main(&args(&["junk"])), HELPER_BAD_ARGUMENTS as i32);
        assert_eq!(
            Wait::parse(&args(&["standby", "12", "0x1f4", "0x7ff0", r"C: b"])),
            Some(Wait { pid: 12, event: 0x1f4, block: 0x7ff0, dir: PathBuf::from(r"C: b") })
        );
        assert_eq!(Wait::parse(&args(&["12", "34", "0x0", "normal", "x"])), None);
        assert_eq!(Request::parse(&args(&["standby", "12", "0x1f4", "0x7ff0", "x"])), None);
    }

    #[test]
    fn the_command_line_is_built_without_formatting() {
        let mut line = Line::claim(64);
        line.decimal(0);
        line.ascii(" ");
        line.decimal(u64::MAX);
        line.ascii(" ");
        line.hex(0);
        line.ascii(" ");
        line.hex(0x7ff6_1234_abcd);
        let text = String::from_utf16(line.units().unwrap()).unwrap();
        assert_eq!(text, "0 18446744073709551615 0x0 0x7ff61234abcd");
        drop(line);
        // Too long for the slot's room: the heap.
        let mut long = Line::claim(LINE_UNITS + 1);
        long.extend(std::iter::repeat_n(u16::from(b'a'), LINE_UNITS + 1));
        assert_eq!(long.units().unwrap().len(), LINE_UNITS + 1);
    }

    #[test]
    fn a_stall_dumps_once_after_its_time_and_again_after_progress() {
        let t0 = Instant::now();
        let s = |n| t0 + Duration::from_secs(n);
        let mut stall = Stall::new(Duration::from_secs(20), t0);
        // Before the first frame: never.
        assert!(!stall.tick(0, s(30)));
        assert!(!stall.tick(5, s(31)));
        assert!(!stall.tick(5, s(50)));
        assert!(stall.tick(5, s(51)));
        assert!(!stall.tick(5, s(80)), "once per stall");
        // Frames again, then a second stall.
        assert!(!stall.tick(6, s(81)));
        assert!(!stall.tick(6, s(100)));
        assert!(stall.tick(6, s(101)));
        assert!(!stall.tick(7, s(102)));
        assert!(stall.tick(7, s(122)));
        // No more than MAX_HANG_DUMPS.
        assert!(!stall.tick(8, s(123)));
        assert!(!stall.tick(8, s(200)));
    }

    /// Threads the children of these tests park while they are dumped.
    const PARKED: usize = 3;

    /// The code of the exception the helper's child dumps itself with.
    const TEST_CODE: u32 = 0xE056_4454;

    /// The exit code of a child the dump watchdog ended.
    const WATCHDOG_CODE: u32 = 0x0BAD_D0D0;

    /// The arguments the test binary runs one test with.
    fn test_args(test: &str) -> [&str; 3] {
        ["--exact", test, "--nocapture"]
    }

    /// Runs `test` of this binary in a child process with `envs`; kills it
    /// and fails when it has not ended within `limit`. Its output and how
    /// long it took.
    fn run_child(test: &str, envs: &[(&str, &OsStr)], limit: Duration) -> (std::process::ExitStatus, String, Duration) {
        let out_dir = tempfile::tempdir().unwrap();
        let out_path = out_dir.path().join("out.txt");
        let out = std::fs::File::create(&out_path).unwrap();
        let started = Instant::now();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(test_args(test))
            .envs(envs.iter().copied())
            .stdout(out.try_clone().unwrap())
            .stderr(out)
            .spawn()
            .unwrap();
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if started.elapsed() > limit {
                let _ = child.kill();
                let _ = child.wait();
                let text = std::fs::read_to_string(&out_path).unwrap_or_default();
                panic!("{test} still ran after {limit:?}: killed\n{text}");
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let took = started.elapsed();
        (status, std::fs::read_to_string(&out_path).unwrap_or_default(), took)
    }

    /// Parks [`PARKED`] threads until the returned closure is called; with
    /// `heap_lock`, one more that holds the process heap's lock till then.
    fn park(heap_lock: bool) -> impl FnOnce() {
        use std::sync::{Arc, Barrier};
        let threads = PARKED + usize::from(heap_lock);
        let spawned = Arc::new(Barrier::new(threads + 1));
        let ready = Arc::new(Barrier::new(threads + 1));
        let release = Arc::new(Barrier::new(threads + 1));
        let parked: Vec<_> = (0..threads)
            .map(|i| {
                let (spawned, ready, release) = (spawned.clone(), ready.clone(), release.clone());
                std::thread::spawn(move || {
                    // The lock only once every thread is spawned (spawning
                    // allocates).
                    spawned.wait();
                    let heap = heap_lock && i == 0;
                    if heap {
                        // SAFETY: the process heap, unlocked below.
                        assert_ne!(unsafe { HeapLock(GetProcessHeap()) }, 0);
                    }
                    ready.wait();
                    release.wait();
                    if heap {
                        // SAFETY: locked above, on this thread.
                        unsafe { HeapUnlock(GetProcessHeap()) };
                    }
                })
            })
            .collect();
        // Let the harness's main thread settle into its wait for the test.
        std::thread::sleep(Duration::from_millis(100));
        spawned.wait();
        ready.wait();
        move || {
            release.wait();
            for thread in parked {
                thread.join().unwrap();
            }
        }
    }

    /// The streams of the dump in `bytes`: (type, size, offset).
    fn streams(bytes: &[u8]) -> Vec<(u32, u32, u32)> {
        assert_eq!(&bytes[..4], b"MDMP");
        let u32_at = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        let (count, at) = (u32_at(8) as usize, u32_at(12) as usize);
        (0..count).map(|i| (u32_at(at + 12 * i), u32_at(at + 12 * i + 4), u32_at(at + 12 * i + 8))).collect()
    }

    /// The threads in the dump's thread list (stream type 3).
    fn thread_count(bytes: &[u8]) -> usize {
        let streams = streams(bytes);
        let list = streams.iter().find(|s| s.0 == 3).unwrap_or_else(|| panic!("no thread list: {streams:?}"));
        u32::from_le_bytes(bytes[list.2 as usize..list.2 as usize + 4].try_into().unwrap()) as usize
    }

    /// The one dump in `dir`, ending `-<reason>.dmp`, and its bytes.
    fn the_dump(dir: &Path, reason: &str) -> Vec<u8> {
        let dumps: Vec<_> = std::fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().path()).collect();
        assert_eq!(dumps.len(), 1, "{dumps:?}");
        let name = dumps[0].file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.ends_with(&format!("-{reason}.dmp")), "{name}");
        std::fs::read(&dumps[0]).unwrap()
    }

    /// In a child process: writes a dump of itself into
    /// `VICTORY_DUMP_CHILD_DIR` from inside, with [`PARKED`] threads of its
    /// own waiting. A dump of the own process suspends every other thread
    /// and can then wait for a lock one of them holds (the heap's, the
    /// loader's): with the other tests running beside it that hung the test
    /// binary, so here nothing else runs.
    #[test]
    fn dump_child() {
        let Some(dir) = std::env::var_os("VICTORY_DUMP_CHILD_DIR") else {
            return;
        };
        let release = park(false);
        // SAFETY: no exception.
        let path = unsafe { write_to(dir.as_ref(), "test", Kind::Normal, std::ptr::null()) };
        release();
        path.expect("dump written");
    }

    #[test]
    fn a_dump_of_this_process_is_written_with_its_threads() {
        let dir = tempfile::tempdir().unwrap();
        let (status, out, _) = run_child(
            "minidump::tests::dump_child",
            &[("VICTORY_DUMP_CHILD_DIR", dir.path().as_os_str())],
            Duration::from_secs(60),
        );
        assert!(status.success(), "{out}");
        let bytes = the_dump(dir.path(), "test");
        // The dumping thread and the parked ones.
        assert!(thread_count(&bytes) > PARKED, "{} threads", thread_count(&bytes));
    }

    /// In a helper's process (the test binary started by [`Helper`] with
    /// this test's name): writes the dump the arguments after
    /// [`HELPER_COMMAND`] ask for, as `victory minidump-helper` does.
    #[test]
    fn helper_child() {
        let args: Vec<OsString> = std::env::args_os().collect();
        let Some(at) = args.iter().position(|a| a == HELPER_COMMAND) else {
            return;
        };
        std::process::exit(helper_main(&args[at + 1..]));
    }

    /// A helper that never finishes (for the time limit's test).
    #[test]
    fn stalling_helper_child() {
        if std::env::args_os().any(|a| a == HELPER_COMMAND) {
            std::thread::sleep(Duration::from_secs(120));
        }
    }

    /// A [`Helper`] that is this test binary running `test`.
    fn test_helper(test: &str, dir: &Path, wait_ms: u32) -> Helper {
        let mut args = test_args(test).to_vec();
        args.push(HELPER_COMMAND);
        Helper::new(&std::env::current_exe().unwrap(), &args, dir, wait_ms)
    }

    /// In a child process: has the helper ([`helper_child`]) write a dump of
    /// it into `VICTORY_DUMP_HELPER_CHILD_DIR`, for an exception of its own
    /// making, with [`PARKED`] threads waiting: a helper started for it, or
    /// with `VICTORY_DUMP_CHILD_STANDBY` the [`Standby`] one started ahead;
    /// with `VICTORY_DUMP_CHILD_HEAP_LOCK` one more thread holds the process
    /// heap's lock all the while (from before the dump is asked for until
    /// the crash path has returned). Prints the outcome and how long it
    /// took.
    #[test]
    fn helper_dump_child() {
        let Some(dir) = std::env::var_os("VICTORY_DUMP_HELPER_CHILD_DIR") else {
            return;
        };
        let heap_lock = std::env::var_os("VICTORY_DUMP_CHILD_HEAP_LOCK").is_some();
        let helper = test_helper("minidump::tests::helper_child", dir.as_ref(), 20_000);
        let standby = std::env::var_os("VICTORY_DUMP_CHILD_STANDBY")
            .map(|_| Standby::start(&helper).expect("standby helper"));
        let mut context = crate::crash::Aligned16(unsafe { std::mem::zeroed() });
        // SAFETY: an aligned CONTEXT of this thread.
        unsafe { RtlCaptureContext(&mut context.0) };
        // SAFETY: zeroed is a valid EXCEPTION_RECORD.
        let mut record: EXCEPTION_RECORD = unsafe { std::mem::zeroed() };
        record.ExceptionCode = TEST_CODE as i32;
        record.ExceptionAddress = context.0.Rip as *mut c_void;
        let pointers = EXCEPTION_POINTERS { ExceptionRecord: &mut record, ContextRecord: &mut context.0 };
        let release = park(heap_lock);
        // From here until `release`, with the heap locked: nothing that
        // allocates.
        let started = Instant::now();
        // SAFETY: pointers of this thread, alive across the call.
        let outcome = unsafe {
            match standby {
                Some(standby) => standby.dump("test", Kind::Normal, &pointers),
                None => dump_by_helper(&helper, "test", Kind::Normal, &pointers),
            }
        };
        let took = started.elapsed();
        release();
        println!("helper outcome {outcome:?} after {took:?}");
        outcome.expect("dump written by the helper");
    }

    /// (a) The helper writes a dump of a process (a child of this test)
    /// with its threads and the exception the process gives it.
    #[test]
    fn the_helper_dumps_a_parked_child() {
        let dir = tempfile::tempdir().unwrap();
        let (status, out, took) = run_child(
            "minidump::tests::helper_dump_child",
            &[("VICTORY_DUMP_HELPER_CHILD_DIR", dir.path().as_os_str())],
            Duration::from_secs(60),
        );
        eprintln!("helper dump of a parked child: {took:?}\n{out}");
        assert!(status.success(), "{out}");
        let bytes = the_dump(dir.path(), "test");
        assert!(thread_count(&bytes) > PARKED, "{} threads", thread_count(&bytes));
        // The exception stream (type 6): thread id, alignment, then the
        // record, its code first.
        let streams = streams(&bytes);
        let exception = streams.iter().find(|s| s.0 == 6).unwrap_or_else(|| panic!("no exception: {streams:?}"));
        let at = exception.2 as usize + 8;
        assert_eq!(u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()), TEST_CODE);
    }

    /// (b) The case that froze the process: another thread holds the
    /// process heap's lock while the crash path runs. Through the standby
    /// helper the dump is still written, within the time limit. (A helper
    /// started after the fault would not be: `CreateProcessW` waits for
    /// the heap's lock too.)
    #[test]
    fn the_helper_dumps_a_child_whose_other_thread_holds_the_heap_lock() {
        let dir = tempfile::tempdir().unwrap();
        let (status, out, took) = run_child(
            "minidump::tests::helper_dump_child",
            &[
                ("VICTORY_DUMP_HELPER_CHILD_DIR", dir.path().as_os_str()),
                ("VICTORY_DUMP_CHILD_HEAP_LOCK", OsStr::new("1")),
                ("VICTORY_DUMP_CHILD_STANDBY", OsStr::new("1")),
            ],
            Duration::from_secs(60),
        );
        eprintln!("helper dump with the heap locked: {took:?}\n{out}");
        assert!(status.success(), "{out}");
        let bytes = the_dump(dir.path(), "test");
        // The holder of the lock too.
        assert!(thread_count(&bytes) > PARKED + 1, "{} threads", thread_count(&bytes));
    }

    /// (c) A helper that never finishes (standby, or started for the dump)
    /// is ended after the time limit, and the caller returns within it and
    /// 2 s more.
    #[test]
    fn a_helper_that_never_finishes_is_ended_within_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let helper = test_helper("minidump::tests::stalling_helper_child", dir.path(), 2000);
        let standby = Standby::start(&helper).unwrap();
        let (sent, outcome) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for how in ["standby", "started"] {
                let started = Instant::now();
                // SAFETY: no exception; the standby is this test's alone.
                let outcome = unsafe {
                    match how {
                        "standby" => standby.dump("stall", Kind::Normal, std::ptr::null()),
                        _ => dump_by_helper(&helper, "stall", Kind::Normal, std::ptr::null()),
                    }
                };
                let _ = sent.send((how, outcome, started.elapsed()));
            }
        });
        for _ in 0..2 {
            let (how, outcome, took) = outcome
                .recv_timeout(Duration::from_secs(30))
                .expect("the crash path returned within 30 s");
            eprintln!("stalling helper ({how}): {outcome:?} after {took:?}");
            assert_eq!(outcome, Err(Failure::TimedOut(2000)), "{how}");
            assert!(took >= Duration::from_secs(2) && took < Duration::from_secs(4), "{how}: {took:?}");
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    /// In a child process: the in-process fallback with another thread
    /// holding the process heap's lock while `MiniDumpWriteDump` runs, and
    /// the watchdog armed for `VICTORY_DUMP_INPROC_CHILD_MS`: either the
    /// dump returns, or the watchdog ends this process with
    /// [`WATCHDOG_CODE`].
    #[test]
    fn in_process_dump_child() {
        let Some(dir) = std::env::var_os("VICTORY_DUMP_INPROC_CHILD_DIR") else {
            return;
        };
        let limit: u32 = std::env::var("VICTORY_DUMP_INPROC_CHILD_MS").unwrap().parse().unwrap();
        let dog = Watchdog::start().expect("watchdog");
        let (path, file) = prepare_file(dir.as_ref(), "inproc").unwrap();
        let release = park(true);
        // SAFETY: no exception.
        let ok = unsafe { dump_self_into(&file, Kind::Normal, std::ptr::null(), Some(dog), limit, WATCHDOG_CODE) };
        release();
        drop(file);
        println!("in-process dump returned: {ok} ({})", path.display());
    }

    /// The in-process fallback cannot freeze the process: when its dump
    /// does not return (the heap's lock held by a thread it suspended), the
    /// watchdog ends the process after the limit.
    #[test]
    fn an_in_process_dump_ends_within_the_limit_or_the_process_does() {
        let dir = tempfile::tempdir().unwrap();
        let (status, out, took) = run_child(
            "minidump::tests::in_process_dump_child",
            &[
                ("VICTORY_DUMP_INPROC_CHILD_DIR", dir.path().as_os_str()),
                ("VICTORY_DUMP_INPROC_CHILD_MS", OsStr::new("3000")),
            ],
            Duration::from_secs(60),
        );
        eprintln!("in-process dump with the heap locked: {status:?} after {took:?}\n{out}");
        let code = status.code().map(|c| c as u32);
        assert!(code == Some(0) || code == Some(WATCHDOG_CODE), "{status:?}\n{out}");
    }
}
