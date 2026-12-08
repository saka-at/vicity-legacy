//! Overrides of shared Windows APIs whose console meaning differs.
//!
//! Only the differences live here; everything else passes through to the
//! host (see `HostPolicy`).
#![allow(non_snake_case)]
// Title code calls these through its import table, passing pointers the real
// API would trust.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::{CStr, c_char, c_void};

use windows_sys::Win32::System::SystemInformation::GROUP_AFFINITY;

use crate::{HleModule, HostPolicy, hle_export, registry, runtime};

/// `GetModuleHandleW(NULL)` must return the title's image, not our exe;
/// title images and our console modules are found by name.
pub extern "system" fn GetModuleHandleW(name: *const u16) -> *mut c_void {
    if name.is_null() {
        return runtime::main_image().unwrap_or(0) as *mut c_void;
    }
    find_module(&wide(name), false).unwrap_or_else(|| host::get_module_handle_w(name))
}

/// See [`GetModuleHandleW`].
pub extern "system" fn GetModuleHandleA(name: *const u8) -> *mut c_void {
    if name.is_null() {
        return runtime::main_image().unwrap_or(0) as *mut c_void;
    }
    find_module(&narrow(name), false).unwrap_or_else(|| host::get_module_handle_a(name))
}

/// A NUL-terminated string from the title.
fn narrow(text: *const u8) -> String {
    // SAFETY: the title passes a NUL-terminated string.
    unsafe { CStr::from_ptr(text.cast()) }
        .to_string_lossy()
        .into_owned()
}

/// See [`narrow`].
fn wide(text: *const u16) -> String {
    // SAFETY: the title passes a NUL-terminated string.
    unsafe {
        let len = (0..).take_while(|&i| *text.add(i) != 0).count();
        String::from_utf16_lossy(std::slice::from_raw_parts(text, len))
    }
}

/// A title image's path is its original file, not our cache copy;
/// `NULL` means the title's exe.
pub extern "system" fn GetModuleFileNameW(module: *mut c_void, out: *mut u16, size: u32) -> u32 {
    let Some(path) = title_path(module) else {
        return host::get_module_file_name_w(module, out, size);
    };
    let wide: Vec<u16> = path.encode_utf16().collect();
    copy_truncated(&wide, title_buffer(out, size))
}

/// See [`GetModuleFileNameW`].
pub extern "system" fn GetModuleFileNameA(module: *mut c_void, out: *mut u8, size: u32) -> u32 {
    let Some(path) = title_path(module) else {
        return host::get_module_file_name_a(module, out, size);
    };
    copy_truncated(path.as_bytes(), title_buffer(out, size))
}

/// The title's buffer of `size` elements; none for a null pointer (a slice
/// may not start at null, even an empty one, so `(NULL, 0)` would be
/// undefined behaviour).
fn title_buffer<'a, T>(out: *mut T, size: u32) -> &'a mut [T] {
    if out.is_null() {
        return &mut [];
    }
    // SAFETY: the title passes a buffer of `size` elements.
    unsafe { std::slice::from_raw_parts_mut(out, size as usize) }
}

fn title_path(module: *mut c_void) -> Option<String> {
    let base = if module.is_null() {
        runtime::main_image()?
    } else {
        module as usize
    };
    Some(runtime::image_path(base)?.to_string_lossy().into_owned())
}

/// `GetModuleFileName`'s contract: copy with a NUL; if it does not fit,
/// truncate to the buffer, report `ERROR_INSUFFICIENT_BUFFER` and return
/// the buffer size.
fn copy_truncated<T: Copy + Default>(text: &[T], out: &mut [T]) -> u32 {
    let Some(room) = out.len().checked_sub(1) else {
        host::set_last_error(ERROR_INSUFFICIENT_BUFFER);
        return 0;
    };
    let n = text.len().min(room);
    out[..n].copy_from_slice(&text[..n]);
    out[n] = T::default();
    if n < text.len() {
        host::set_last_error(ERROR_INSUFFICIENT_BUFFER);
        return out.len() as u32;
    }
    n as u32
}

const ERROR_INSUFFICIENT_BUFFER: u32 = 122;

/// Console-only DLLs we implement load as a pseudo handle (titles load
/// `xgameruntime.dll` this way), the title's DLLs as the images we map
/// (on first use if nothing imports them); anything else loads on the host.
pub extern "system" fn LoadLibraryExA(
    name: *const u8,
    file: *mut c_void,
    flags: u32,
) -> *mut c_void {
    if !name.is_null()
        && let Some(handle) = find_module(&narrow(name), runs_code(flags))
    {
        return handle;
    }
    host::load_library_ex_a(name, file, flags)
}

/// See [`LoadLibraryExA`].
pub extern "system" fn LoadLibraryExW(
    name: *const u16,
    file: *mut c_void,
    flags: u32,
) -> *mut c_void {
    if !name.is_null()
        && let Some(handle) = find_module(&wide(name), runs_code(flags))
    {
        return handle;
    }
    host::load_library_ex_w(name, file, flags)
}

/// False for loads as data or resources (`DONT_RESOLVE_DLL_REFERENCES`,
/// `LOAD_LIBRARY_AS_DATAFILE(_EXCLUSIVE)`, `AS_IMAGE_RESOURCE`): those run
/// no code, so a title DLL we have not mapped can go to the host.
fn runs_code(flags: u32) -> bool {
    flags & (0x1 | 0x2 | 0x20 | 0x40) == 0
}

pub extern "system" fn LoadLibraryA(name: *const u8) -> *mut c_void {
    LoadLibraryExA(name, std::ptr::null_mut(), 0)
}

pub extern "system" fn LoadLibraryW(name: *const u16) -> *mut c_void {
    LoadLibraryExW(name, std::ptr::null_mut(), 0)
}

/// Looks up our implementations behind a pseudo handle; real modules go to
/// the host.
pub extern "system" fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void {
    // `NULL` is the process's exe, which for the title is its own image.
    let module = if module.is_null() {
        runtime::main_image().unwrap_or(0) as *mut c_void
    } else {
        module
    };
    let Some(m) = registry().iter().find(|m| handle(m) == module) else {
        return host_override(module, name).unwrap_or_else(|| host::get_proc_address(module, name));
    };
    // Values below 0x10000 are ordinals; we export by name only.
    if (name as usize) < 0x1_0000 {
        tracing::warn!(
            module = m.name,
            ordinal = name as usize,
            "GetProcAddress by ordinal"
        );
        return std::ptr::null_mut();
    }
    // SAFETY: not an ordinal, so the title passes a NUL-terminated name.
    let name = unsafe { CStr::from_ptr(name.cast()) }.to_string_lossy();
    match m.exports.iter().find(|e| e.name == name) {
        Some(e) => e.address as *mut c_void,
        None => {
            tracing::warn!(module = m.name, %name, "GetProcAddress: not implemented");
            std::ptr::null_mut()
        }
    }
}

/// What a host module's `name` (or ordinal) is bound to at import binding
/// when we override it: a title that looks a function up by name must not
/// get past our overrides (the network guard, path rewriting).
fn host_override(module: *mut c_void, name: *const u8) -> Option<*mut c_void> {
    if module.is_null() || runtime::image_path(module as usize).is_some() {
        return None;
    }
    let symbol = if (name as usize) < 0x1_0000 {
        format!("#{}", name as usize)
    } else {
        narrow(name)
    };
    let mut path = [0u16; 260];
    let len = host::get_module_file_name_w(module, path.as_mut_ptr(), path.len() as u32) as usize;
    let path = String::from_utf16_lossy(&path[..len.min(path.len())]);
    let file = path.rsplit('\\').next()?;
    crate::registry::lookup(file, &symbol).map(|address| address as *mut c_void)
}

/// Our pseudo modules and the title's images stay loaded: `LoadLibrary`
/// took no reference on them, so the host's count must not drop.
pub extern "system" fn FreeLibrary(module: *mut c_void) -> i32 {
    if registry().iter().any(|m| handle(m) == module)
        || runtime::image_path(module as usize).is_some()
    {
        return 1;
    }
    host::free_library(module)
}

/// Title images hear of thread starts and ends from us, not from the
/// Windows loader (`victory_loader::disable_thread_calls`).
pub extern "system" fn DisableThreadLibraryCalls(module: *mut c_void) -> i32 {
    host::disable_thread_library_calls(module)
}

/// Title debug output goes to our log (no debugger needs to be attached).
pub extern "system" fn OutputDebugStringA(text: *const u8) {
    if !text.is_null() {
        let text = narrow(text);
        host::note_title_output(text.trim());
        tracing::info!(target: "title", "{}", text.trim_end());
    }
}

/// See [`OutputDebugStringA`].
pub extern "system" fn OutputDebugStringW(text: *const u16) {
    if !text.is_null() {
        let text = wide(text);
        host::note_title_output(text.trim());
        tracing::info!(target: "title", "{}", text.trim_end());
    }
}

/// The CRT's `exit`, through which the title's entry point returns: logs
/// the code and the caller, then exits on the host.
pub extern "C" fn exit(code: i32) -> ! {
    tracing::warn!(code, from = %host::callers(), "title exits");
    host::exit(code)
}

/// The CRT's `abort` (also reached from `terminate`): logged like [`exit`].
pub extern "C" fn abort() -> ! {
    tracing::error!(from = %host::callers(), "title aborts");
    host::abort()
}

/// The CRT's `terminate` and the STL's invalid-argument exit: logged, then
/// the host's `abort`.
pub extern "C" fn terminate() -> ! {
    tracing::error!(from = %host::callers(), "title calls terminate");
    host::abort()
}

/// See [`terminate`].
pub extern "C" fn _invalid_parameter_noinfo_noreturn() -> ! {
    tracing::error!(from = %host::callers(), "title passed an invalid parameter");
    host::abort()
}

/// The title's unhandled-exception filter. Ours stands in front of it and
/// reports the crash first; the title still gets its own back.
static TITLE_FILTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub extern "system" fn SetUnhandledExceptionFilter(filter: usize) -> usize {
    host::set_unhandled_exception_filter(report_unhandled);
    TITLE_FILTER.swap(filter, std::sync::atomic::Ordering::AcqRel)
}

extern "system" fn report_unhandled(info: *const c_void) -> i32 {
    host::report_unhandled(info);
    match TITLE_FILTER.load(std::sync::atomic::Ordering::Acquire) {
        0 => 0, // EXCEPTION_CONTINUE_SEARCH
        filter => {
            type Filter = extern "system" fn(*const c_void) -> i32;
            // SAFETY: the title registered this filter.
            let filter: Filter = unsafe { std::mem::transmute(filter) };
            filter(info)
        }
    }
}

/// See [`exit`]; only the current process is logged.
pub extern "system" fn TerminateProcess(process: *mut c_void, code: u32) -> i32 {
    if process as isize == -1 {
        tracing::warn!(code, from = %host::callers(), "title terminates the process");
    }
    host::terminate_process(process, code)
}

/// The pseudo handle of one of our modules: its address, never a real image.
fn handle(m: &HleModule) -> *mut c_void {
    m as *const HleModule as *mut c_void
}

/// The title's images and our console modules by name; `None` leaves the
/// name to the host, which only DLLs `HostPolicy` passes through get (as at
/// import binding); others fail. With `load`, a title DLL not mapped yet is
/// mapped now.
fn find_module(path: &str, load: bool) -> Option<*mut c_void> {
    let file = path.rsplit(['\\', '/']).next().unwrap_or(path);
    // As the Windows loader does, a name without extension means a DLL.
    let file = if file.contains('.') {
        file.to_owned()
    } else {
        format!("{file}.dll")
    };
    // Loads go through the title DLL loader first: it waits for a DLL that
    // another thread is still initialising, as the Windows loader lock does.
    if load {
        match runtime::load_title_dll(&file) {
            Ok(Some(base)) => return Some(base as *mut c_void),
            Ok(None) => {}
            // Not the host: it would load the unpatched DLL from the title's folder.
            Err(error) => {
                tracing::error!(dll = file, %error, "mapping a title DLL failed");
                host::set_last_error(ERROR_MOD_NOT_FOUND);
                return Some(std::ptr::null_mut());
            }
        }
    }
    if let Some(base) = runtime::image_named(&file) {
        return Some(base as *mut c_void);
    }
    // DLLs the host has too are real host modules, whatever `--strict` says.
    let host_dll = HostPolicy::default().allows(&file);
    if !host_dll && let Some(m) = registry().iter().find(|m| m.serves(&file)) {
        if load {
            tracing::info!(dll = file, "loaded as a pseudo module");
        }
        return Some(handle(m));
    }
    if host_dll {
        return None;
    }
    // Any other host DLL (wininet, urlmon, ...) is beyond what we guard, and
    // the console does not have it.
    refuse(&file);
    host::set_last_error(ERROR_MOD_NOT_FOUND);
    Some(std::ptr::null_mut())
}

/// Logs a DLL name the title is refused, once.
fn refuse(file: &str) {
    static REFUSED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    let file = file.to_ascii_lowercase();
    let mut refused = REFUSED.lock().unwrap_or_else(|e| e.into_inner());
    if !refused.contains(&file) {
        tracing::warn!(dll = file, "a host DLL outside the host policy: refused");
        refused.push(file);
    }
}

const ERROR_MOD_NOT_FOUND: u32 = 126;

/// The title's argument list: the program, then what was given after `--`.
/// The host's own would be ours (`victory run <exe> ...`), and the title
/// looks at fixed places in it (`-skipToIIS` only as the first argument).
struct TitleArgv {
    count: std::cell::UnsafeCell<i32>,
    list: std::cell::UnsafeCell<*mut *mut c_char>,
}

// SAFETY: never written here after it was made; the title's C runtime start
// reads it once, on one thread.
unsafe impl Send for TitleArgv {}
// SAFETY: as above.
unsafe impl Sync for TitleArgv {}

/// Kept for the whole run: the title holds on to the pointers.
fn title_argv(program: &str, args: &[String]) -> TitleArgv {
    let list: Vec<*mut c_char> = std::iter::once(program)
        .chain(args.iter().map(String::as_str))
        .filter_map(|a| std::ffi::CString::new(a).ok())
        .map(std::ffi::CString::into_raw)
        .collect();
    let count = list.len() as i32;
    // `argv[argc]` is null.
    let list: Box<[*mut c_char]> = list.into_iter().chain(Some(std::ptr::null_mut())).collect();
    TitleArgv {
        count: count.into(),
        list: Box::leak(list).as_mut_ptr().into(),
    }
}

fn argv() -> &'static TitleArgv {
    static ARGV: std::sync::OnceLock<TitleArgv> = std::sync::OnceLock::new();
    ARGV.get_or_init(|| {
        // The program's name stays what the host says (as it was before).
        let program = std::env::args_os().next().unwrap_or_default();
        let args = runtime::title_args();
        tracing::info!(?args, "the title's arguments");
        title_argv(&program.to_string_lossy(), args)
    })
}

/// See [`TitleArgv`].
pub extern "C" fn __p___argc() -> *mut i32 {
    argv().count.get()
}

/// See [`TitleArgv`].
pub extern "C" fn __p___argv() -> *mut *mut *mut c_char {
    argv().list.get()
}

/// The title's thread priorities, but for the lowest two, which become
/// "below normal". Six of the title's threads run at "idle", the streaming
/// pager's among them; on the console they have what the rest of the title
/// leaves of its cores. A PC's processors are also wanted by other programs
/// and by our own workers (sixteen when pipelines are made): with every
/// one of them busy such a thread ran once in four seconds or so, when the
/// host's scheduler took pity, and the loading that waits for it with it
/// (run stream-3: loads seen to be done 1.1 s late on average, 4.8 s at
/// worst). `VICTORY_TITLE_PRIORITIES` ([`TitlePriorities`]): `0` as the title
/// sets them; `normal` and `highest` the lowest two at those instead; `cap`
/// as unset, and its "highest" and "time critical" threads held at normal;
/// `jobs` as `cap`, but "time critical" stays.
#[cfg(test)]
fn title_priority(asked: i32) -> i32 {
    title_priority_by(TitlePriorities::Below, asked)
}

/// What is done with the priorities the title asks for its threads
/// (`VICTORY_TITLE_PRIORITIES`, read once).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TitlePriorities {
    /// As the title sets them (`0`).
    AsSet,
    /// Its idle and lowest threads at below normal (unset, or `below`).
    Below,
    /// Its idle and lowest threads at normal (`normal`).
    Normal,
    /// Its idle and lowest threads at highest (`highest`): the streaming
    /// pager and the others it keeps idle win every processor.
    Highest,
    /// As `below`, and its threads at "highest" and "time critical" held at
    /// normal (`cap`). Its job workers run at "highest" and poll for work
    /// when they have none, above our list translators at normal: on a
    /// processor that is busy throughout, a worker that polls takes the
    /// processor from a translator that has a list.
    ///
    /// Held in the club (7 December, proc-cap-1): thirteen job workers
    /// (entry title+0x221c1f0) at highest and one at time critical; at time
    /// critical its submitting thread (+0x2481e90), the watchdog
    /// (+0x2215a60), the three audio threads (+0x5b94c00, +0x5c60800,
    /// +0x43adc30) and five threads made elsewhere (set from +0x22411db and
    /// +0x577fa91); one thread of its second image at highest. Club, 2 runs
    /// against 4: 32.1 fps against 30.3, frames over 50 ms 0.3 % against
    /// 4.7 %, 13.7 processors busy against 13.0 at the same 426 processor-ms a
    /// frame; Chapter 3, one run each: 34.8 against 32.5. The opening, two
    /// pairs: 23.7 against 29.6 and 38.3 against 35.3, its copies 48 to 139 MB
    /// a frame from run to run: not known. Not listened to: the audio threads
    /// run at normal with it.
    Cap,
    /// As `cap`, but the threads it asks "time critical" for keep it
    /// (`jobs`): only its "highest" threads, the job workers among them, are
    /// held at normal. Its submitting thread, its watchdog and its three
    /// audio threads ask "time critical"; with `cap` they ran at normal.
    Jobs,
}

impl TitlePriorities {
    fn from_switch(value: Option<&str>) -> Self {
        match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            Some("0") => Self::AsSet,
            Some("normal") => Self::Normal,
            Some("highest") => Self::Highest,
            Some("cap") => Self::Cap,
            Some("jobs") => Self::Jobs,
            _ => Self::Below,
        }
    }

    fn says(self) -> &'static str {
        match self {
            Self::AsSet => "as the title sets them (VICTORY_TITLE_PRIORITIES=0)",
            Self::Below => "idle and lowest at below normal, the rest as the title sets them",
            Self::Normal => "idle and lowest at normal, the rest as the title sets them (VICTORY_TITLE_PRIORITIES=normal)",
            Self::Highest => "idle and lowest at highest, the rest as the title sets them (VICTORY_TITLE_PRIORITIES=highest)",
            Self::Cap => "idle and lowest at below normal, highest and time critical at normal (VICTORY_TITLE_PRIORITIES=cap)",
            Self::Jobs => {
                "idle and lowest at below normal, highest at normal, time critical as the title sets it (VICTORY_TITLE_PRIORITIES=jobs)"
            }
        }
    }
}

/// The priority given for the one the title asked for, in `mode`.
fn title_priority_by(mode: TitlePriorities, asked: i32) -> i32 {
    const IDLE: i32 = -15;
    const LOWEST: i32 = -2;
    const BELOW_NORMAL: i32 = -1;
    const NORMAL: i32 = 0;
    const HIGHEST: i32 = 2;
    const TIME_CRITICAL: i32 = 15;
    match (mode, asked) {
        (TitlePriorities::AsSet, other) => other,
        (TitlePriorities::Below | TitlePriorities::Cap | TitlePriorities::Jobs, IDLE..=LOWEST) => BELOW_NORMAL,
        (TitlePriorities::Normal, IDLE..=LOWEST) => NORMAL,
        (TitlePriorities::Highest, IDLE..=LOWEST) => HIGHEST,
        // Highest (2) and time critical (15); "above normal" stays.
        (TitlePriorities::Cap, HIGHEST..) => NORMAL,
        // Highest only; time critical (15) stays.
        (TitlePriorities::Jobs, HIGHEST..TIME_CRITICAL) => NORMAL,
        (_, other) => other,
    }
}

/// [`title_priority_by`]. A thread whose priority was held lower than
/// asked is said once (with each value asked), with the entry the title
/// started it at ([`CreateThread`]) and the place in the title that asked;
/// 20 s into play one line counts the title's threads by what they asked
/// and got ([`priorities_line`]).
pub extern "system" fn SetThreadPriority(thread: *mut c_void, priority: i32) -> i32 {
    static MODE: std::sync::OnceLock<TitlePriorities> = std::sync::OnceLock::new();
    let mode = *MODE.get_or_init(|| {
        let mode = TitlePriorities::from_switch(std::env::var("VICTORY_TITLE_PRIORITIES").ok().as_deref());
        tracing::info!("the title's thread priorities: {}", mode.says());
        let _ = std::thread::Builder::new().name("victory-priorities-line".into()).spawn(move || priorities_line(mode));
        mode
    });
    let given = title_priority_by(mode, priority);
    if given < priority {
        held_lower(thread, priority, given);
    }
    // SAFETY: a plain query with the title's handle.
    let id = unsafe { windows_sys::Win32::System::Threading::GetThreadId(thread) };
    {
        let mut set = PRIORITIES_SET.lock().unwrap_or_else(|e| e.into_inner());
        // (Ids are used again: the newest holds.)
        if let Some(t) = set.iter_mut().find(|t| t.0 == id) {
            *t = (id, priority, given);
        } else if set.len() < 4096 {
            set.push((id, priority, given));
        }
    }
    // SAFETY: the title passes a thread handle.
    unsafe { windows_sys::Win32::System::Threading::SetThreadPriority(thread, given) }
}

/// The title's threads by id, with the priority each last asked for and the
/// one it got ([`SetThreadPriority`]).
static PRIORITIES_SET: std::sync::Mutex<Vec<(u32, i32, i32)>> = std::sync::Mutex::new(Vec::new());

/// Once, 20 s after the play clock starts (or 180 s after the title first
/// set a priority, if the clock never starts: no scripted input): how many
/// of the title's threads asked for each priority, and what they got.
fn priorities_line(mode: TitlePriorities) {
    let began = std::time::Instant::now();
    let mut played: Option<std::time::Instant> = None;
    loop {
        std::thread::sleep(std::time::Duration::from_millis(500));
        if played.is_none() && crate::modules::gameinput::play_clock_started() {
            played = Some(std::time::Instant::now());
        }
        let due = played.map_or(began.elapsed().as_secs() >= 180, |p| p.elapsed().as_secs() >= 20);
        if due {
            break;
        }
    }
    let counts = priority_counts(&PRIORITIES_SET.lock().unwrap_or_else(|e| e.into_inner()));
    let text: Vec<String> = counts.iter().map(|&((asked, given), n)| format!("asked {asked} got {given}: {n}")).collect();
    tracing::info!(
        mode = ?mode,
        when = if played.is_some() { "20 s into play" } else { "180 s after the first priority (no play clock)" },
        "the title's thread priorities by what they asked and got: {}",
        text.join("; ")
    );
}

/// Threads counted by (asked, got), in order.
fn priority_counts(set: &[(u32, i32, i32)]) -> Vec<((i32, i32), usize)> {
    let mut counts = std::collections::BTreeMap::new();
    for &(_, asked, given) in set {
        *counts.entry((asked, given)).or_insert(0usize) += 1;
    }
    counts.into_iter().collect()
}

/// `VICTORY_KEEP_PRIORITY_BOOST=1` (off by default): whether the title's
/// `SetProcessPriorityBoost(process, TRUE)` is answered done instead of
/// passed on.
fn keep_priority_boost(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

/// What [`SetProcessPriorityBoost`] answers itself: done, for a call that
/// would turn the boost off while it is kept; `None`: passed on.
fn priority_boost_answer(keep: bool, disable: i32) -> Option<i32> {
    (keep && disable != 0).then_some(1)
}

/// The title turns Windows' priority boost off for its process (1.0.2.1:
/// `SetProcessPriorityBoost(GetCurrentProcess(), TRUE)` once at start, from
/// title+0x21b5cf7): no thread of the process, ours included, is boosted
/// when it wakes from a wait. Passed on to Windows as before; with
/// `VICTORY_KEEP_PRIORITY_BOOST=1` a call that turns it off is answered done
/// and Windows' boost stays. The first calls are said either way.
pub extern "system" fn SetProcessPriorityBoost(process: *mut c_void, disable: i32) -> i32 {
    static KEEP: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let keep = *KEEP.get_or_init(|| keep_priority_boost(std::env::var("VICTORY_KEEP_PRIORITY_BOOST").ok().as_deref()));
    let answer = priority_boost_answer(keep, disable);
    if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 4 {
        let caller = return_address_at(2);
        tracing::info!(
            ?process,
            disable,
            caller = %victory_loader::locate(caller),
            "the title's SetProcessPriorityBoost: {}",
            match answer {
                Some(_) => "answered done, not passed on: Windows' priority boost on wake stays on for every thread (VICTORY_KEEP_PRIORITY_BOOST=1)",
                None => "passed on to Windows",
            }
        );
    }
    match answer {
        Some(done) => done,
        // SAFETY: the title's own process handle and flag.
        None => unsafe { windows_sys::Win32::System::Threading::SetProcessPriorityBoost(process, disable) },
    }
}

/// The return address `skip` frames up from this function's caller's own
/// (2: the one that called the caller).
#[inline(never)]
fn return_address_at(skip: u32) -> usize {
    use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
    let mut frames = [std::ptr::null_mut(); 1];
    // SAFETY: fills at most one return address.
    let n = unsafe { RtlCaptureStackBackTrace(skip, 1, frames.as_mut_ptr(), std::ptr::null_mut()) };
    if n == 1 { frames[0] as usize } else { 0 }
}

/// Says a title thread held at `given` for `asked`, once for each thread and
/// value ([`SetThreadPriority`]).
#[cold]
#[inline(never)]
fn held_lower(thread: *mut c_void, asked: i32, given: i32) {
    static SAID: std::sync::Mutex<Vec<(u32, i32)>> = std::sync::Mutex::new(Vec::new());
    // SAFETY: a plain query with the title's handle.
    let id = unsafe { windows_sys::Win32::System::Threading::GetThreadId(thread) };
    {
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if said.len() >= 256 || said.contains(&(id, asked)) {
            return;
        }
        said.push((id, asked));
    }
    let entry = TITLE_ENTRIES.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|e| e.0 == id).map(|e| (e.1, e.2));
    let caller = return_address_of_caller();
    tracing::info!(
        thread = id,
        asked,
        given,
        entry = %entry.map_or("not seen made".to_string(), |(rva, arg)| format!("title+{rva:#x} (argument {arg:#x})")),
        caller = %victory_loader::locate(caller),
        "a title thread's priority held lower than asked"
    );
}

/// The return address in the title's code that called [`SetThreadPriority`]
/// (past this function's, [`held_lower`]'s and its own), for the line.
#[inline(never)]
fn return_address_of_caller() -> usize {
    use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
    let mut frames = [std::ptr::null_mut(); 1];
    // SAFETY: fills at most one return address.
    let n = unsafe { RtlCaptureStackBackTrace(3, 1, frames.as_mut_ptr(), std::ptr::null_mut()) };
    if n == 1 { frames[0] as usize } else { 0 }
}

/// The title's threads made through its thread trampoline: id, the entry
/// behind it (offset in the title) and its argument; for the lines of
/// [`held_lower`] only.
static TITLE_ENTRIES: std::sync::Mutex<Vec<(u32, usize, usize)>> = std::sync::Mutex::new(Vec::new());

/// The start every thread of the title's thread maker gets; its parameter
/// is a block of {entry, argument, handle} (offset in the title image of
/// retail 1.0.2.1).
const TITLE_TRAMPOLINE: usize = 0x2215ea0;

/// The host's `CreateThread`, as asked; a thread the title starts at its
/// trampoline has the entry behind it noted (read from the block it passes,
/// before the thread can run), for [`held_lower`]'s lines. Nothing else
/// changes.
pub extern "system" fn CreateThread(
    security: *const windows_sys::Win32::Security::SECURITY_ATTRIBUTES,
    stack: usize,
    start: windows_sys::Win32::System::Threading::LPTHREAD_START_ROUTINE,
    parameter: *const c_void,
    flags: windows_sys::Win32::System::Threading::THREAD_CREATION_FLAGS,
    id_out: *mut u32,
) -> windows_sys::Win32::Foundation::HANDLE {
    let start_at = start.map_or(0, |f| f as usize);
    let entry = match runtime::main_image() {
        Some(base) if start_at == base + TITLE_TRAMPOLINE && !parameter.is_null() => {
            // SAFETY: the block the trampoline reads first thing, alive
            // until the thread has started.
            let (entry, argument) = unsafe {
                let words = parameter.cast::<usize>();
                (words.read_unaligned(), words.add(1).read_unaligned())
            };
            Some((entry.wrapping_sub(base), argument))
        }
        _ => None,
    };
    let mut id = 0u32;
    // SAFETY: the title's own arguments, passed on; our id beside its.
    let handle = unsafe { windows_sys::Win32::System::Threading::CreateThread(security, stack, start, parameter, flags, &mut id) };
    if !id_out.is_null() {
        // SAFETY: the title's place for the id.
        unsafe { id_out.write(id) };
    }
    if !handle.is_null()
        && let Some((rva, argument)) = entry
    {
        let mut entries = TITLE_ENTRIES.lock().unwrap_or_else(|e| e.into_inner());
        // (Ids are used again: the newest holds.)
        entries.retain(|e| e.0 != id);
        if entries.len() < 4096 {
            entries.push((id, rva, argument));
        }
    }
    handle
}

/// The title names the console's processors a thread runs on: noted, and the
/// thread runs on any of the PC's (`victory_gpu`, `VICTORY_TITLE_FREE`).
pub extern "system" fn SetThreadGroupAffinity(
    thread: *mut c_void,
    affinity: *const GROUP_AFFINITY,
    previous: *mut GROUP_AFFINITY,
) -> i32 {
    if affinity.is_null() {
        return 0;
    }
    // SAFETY: the title passes a whole record.
    let named = unsafe { affinity.read_unaligned() };
    let Some(before) = victory_gpu::title_names_processors(thread, named) else {
        return 0;
    };
    if !previous.is_null() {
        // SAFETY: the title's record to fill in.
        unsafe { previous.write_unaligned(before) };
    }
    1
}

/// What the title named, if it did ([`SetThreadGroupAffinity`]); else the
/// system's answer.
pub extern "system" fn GetThreadGroupAffinity(thread: *mut c_void, affinity: *mut GROUP_AFFINITY) -> i32 {
    match victory_gpu::title_named_processors(thread) {
        Some(named) if !affinity.is_null() => {
            // SAFETY: the title's record to fill in.
            unsafe { affinity.write_unaligned(named) };
            1
        }
        // SAFETY: the title's thread and record.
        _ => unsafe { windows_sys::Win32::System::Threading::GetThreadGroupAffinity(thread, affinity) },
    }
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "kernel",
        dlls: &[
            "kernel32.dll",
            "kernelbase.dll",
            "api-ms-win-core-libraryloader-*",
            "api-ms-win-core-processthreads-*",
            "api-ms-win-core-processtopology-*",
            "api-ms-win-core-debug-*",
            "api-ms-win-core-errorhandling-*",
            "api-ms-win-crt-runtime-*",
        ],
        exports: vec![
            hle_export!(__p___argc),
            hle_export!(__p___argv),
            hle_export!(GetModuleHandleW),
            hle_export!(GetModuleHandleA),
            hle_export!(GetModuleFileNameW),
            hle_export!(GetModuleFileNameA),
            hle_export!(LoadLibraryExA),
            hle_export!(LoadLibraryExW),
            hle_export!(LoadLibraryA),
            hle_export!(LoadLibraryW),
            hle_export!(GetProcAddress),
            hle_export!(FreeLibrary),
            hle_export!(DisableThreadLibraryCalls),
            hle_export!(OutputDebugStringA),
            hle_export!(OutputDebugStringW),
            hle_export!(exit),
            hle_export!(abort),
            hle_export!(terminate),
            hle_export!(_invalid_parameter_noinfo_noreturn),
            hle_export!(TerminateProcess),
            hle_export!(SetUnhandledExceptionFilter),
            hle_export!(SetThreadPriority),
            hle_export!(SetProcessPriorityBoost),
            hle_export!(CreateThread),
            hle_export!(SetThreadGroupAffinity),
            hle_export!(GetThreadGroupAffinity),
        ],
    }
}

/// The return addresses above the caller, as `module+rva`, for logs.
#[cfg(feature = "diagnostics")]
pub(crate) fn callers() -> String {
    host::callers()
}

#[cfg(windows)]
mod host {
    use std::ffi::c_void;

    use windows_sys::Win32::Foundation::{FreeLibrary, SetLastError};
    use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
    use windows_sys::Win32::System::LibraryLoader::{
        DisableThreadLibraryCalls, GetModuleFileNameA, GetModuleFileNameW, GetModuleHandleA,
        GetModuleHandleW, GetProcAddress, LoadLibraryExA, LoadLibraryExW,
    };
    use windows_sys::Win32::System::Threading::TerminateProcess;

    unsafe extern "C" {
        #[link_name = "exit"]
        fn crt_exit(code: i32) -> !;
        #[link_name = "abort"]
        fn crt_abort() -> !;
    }

    // SAFETY (every function): forwarding the title's own arguments to the
    // host API of the same name.

    pub(super) fn get_module_handle_w(name: *const u16) -> *mut c_void {
        // SAFETY: see above.
        unsafe { GetModuleHandleW(name) }
    }

    pub(super) fn get_module_handle_a(name: *const u8) -> *mut c_void {
        // SAFETY: see above.
        unsafe { GetModuleHandleA(name) }
    }

    pub(super) fn get_module_file_name_w(module: *mut c_void, out: *mut u16, size: u32) -> u32 {
        // SAFETY: see above.
        unsafe { GetModuleFileNameW(module, out, size) }
    }

    pub(super) fn get_module_file_name_a(module: *mut c_void, out: *mut u8, size: u32) -> u32 {
        // SAFETY: see above.
        unsafe { GetModuleFileNameA(module, out, size) }
    }

    pub(super) fn set_last_error(code: u32) {
        // SAFETY: see above.
        unsafe { SetLastError(code) }
    }

    pub(super) fn load_library_ex_a(name: *const u8, file: *mut c_void, flags: u32) -> *mut c_void {
        // SAFETY: see above.
        unsafe { LoadLibraryExA(name, file, flags) }
    }

    pub(super) fn load_library_ex_w(
        name: *const u16,
        file: *mut c_void,
        flags: u32,
    ) -> *mut c_void {
        // SAFETY: see above.
        unsafe { LoadLibraryExW(name, file, flags) }
    }

    pub(super) fn get_proc_address(module: *mut c_void, name: *const u8) -> *mut c_void {
        // SAFETY: see above.
        unsafe { GetProcAddress(module, name) }.map_or(std::ptr::null_mut(), |f| f as *mut c_void)
    }

    pub(super) fn free_library(module: *mut c_void) -> i32 {
        // SAFETY: see above.
        unsafe { FreeLibrary(module) }
    }

    pub(super) fn disable_thread_library_calls(module: *mut c_void) -> i32 {
        match victory_loader::disable_thread_calls(module as usize) {
            Some(done) => i32::from(done),
            // SAFETY: see above.
            None => unsafe { DisableThreadLibraryCalls(module) },
        }
    }

    pub(super) fn exit(code: i32) -> ! {
        // SAFETY: see above.
        unsafe { crt_exit(code) }
    }

    pub(super) fn abort() -> ! {
        // SAFETY: see above.
        unsafe { crt_abort() }
    }

    pub(super) fn terminate_process(process: *mut c_void, code: u32) -> i32 {
        // SAFETY: see above.
        unsafe { TerminateProcess(process, code) }
    }

    pub(super) fn set_unhandled_exception_filter(filter: extern "system" fn(*const c_void) -> i32) {
        // SAFETY: our filter takes the exception pointers as an opaque pointer.
        unsafe {
            windows_sys::Win32::System::Diagnostics::Debug::SetUnhandledExceptionFilter(
                std::mem::transmute::<
                    extern "system" fn(*const c_void) -> i32,
                    windows_sys::Win32::System::Diagnostics::Debug::LPTOP_LEVEL_EXCEPTION_FILTER,
                >(filter),
            )
        };
    }

    pub(super) fn report_unhandled(info: *const c_void) {
        // SAFETY: the system's exception pointers, passed to the filter.
        unsafe { victory_loader::report_unhandled(info.cast()) };
    }

    pub(super) fn note_title_output(line: &str) {
        victory_loader::note_title_output(line);
    }

    /// Our caller's callers, as `module+rva`.
    pub(super) fn callers() -> String {
        let mut frames = [std::ptr::null_mut(); 12];
        // SAFETY: fills at most `frames.len()` return addresses.
        let n = unsafe {
            RtlCaptureStackBackTrace(
                2,
                frames.len() as u32,
                frames.as_mut_ptr(),
                std::ptr::null_mut(),
            )
        };
        let names: Vec<_> = frames[..usize::from(n)]
            .iter()
            .map(|&f| victory_loader::locate(f as usize))
            .collect();
        names.join(" < ")
    }
}

#[cfg(not(windows))]
mod host {
    use std::ffi::c_void;

    pub(super) fn get_module_handle_w(_: *const u16) -> *mut c_void {
        std::ptr::null_mut()
    }

    pub(super) fn get_module_handle_a(_: *const u8) -> *mut c_void {
        std::ptr::null_mut()
    }

    pub(super) fn load_library_ex_a(_: *const u8, _: *mut c_void, _: u32) -> *mut c_void {
        std::ptr::null_mut()
    }

    pub(super) fn get_module_file_name_w(_: *mut c_void, _: *mut u16, _: u32) -> u32 {
        0
    }

    pub(super) fn get_module_file_name_a(_: *mut c_void, _: *mut u8, _: u32) -> u32 {
        0
    }

    pub(super) fn set_last_error(_: u32) {}

    pub(super) fn load_library_ex_w(_: *const u16, _: *mut c_void, _: u32) -> *mut c_void {
        std::ptr::null_mut()
    }

    pub(super) fn get_proc_address(_: *mut c_void, _: *const u8) -> *mut c_void {
        std::ptr::null_mut()
    }

    pub(super) fn free_library(_: *mut c_void) -> i32 {
        0
    }

    pub(super) fn disable_thread_library_calls(_: *mut c_void) -> i32 {
        0
    }

    pub(super) fn exit(code: i32) -> ! {
        std::process::exit(code)
    }

    pub(super) fn abort() -> ! {
        std::process::abort()
    }

    pub(super) fn terminate_process(_: *mut c_void, code: u32) -> i32 {
        std::process::exit(code as i32)
    }

    pub(super) fn set_unhandled_exception_filter(_: extern "system" fn(*const c_void) -> i32) {}

    pub(super) fn report_unhandled(_: *const c_void) {}

    pub(super) fn note_title_output(_: &str) {}

    pub(super) fn callers() -> String {
        String::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_priority_boost_is_kept_only_when_asked() {
        assert!(!keep_priority_boost(None));
        assert!(!keep_priority_boost(Some("0")));
        assert!(!keep_priority_boost(Some("yes")));
        assert!(keep_priority_boost(Some(" 1 ")));
        assert_eq!(priority_boost_answer(true, 1), Some(1), "kept: answered done");
        assert_eq!(priority_boost_answer(false, 1), None, "passed on");
        assert_eq!(priority_boost_answer(true, 0), None, "turning it on is passed on");
    }

    /// The title's idle and lowest threads run below normal; the others as
    /// it sets them.
    #[test]
    fn no_title_thread_waits_for_idle_processors() {
        let given: Vec<i32> = [-15, -2, -1, 0, 1, 2, 15].into_iter().map(title_priority).collect();
        assert_eq!(given, [-1, -1, -1, 0, 1, 2, 15]);
        let by = |mode| [-15, -2, -1, 0, 1, 2, 15].map(|asked| title_priority_by(mode, asked));
        assert_eq!(by(TitlePriorities::AsSet), [-15, -2, -1, 0, 1, 2, 15]);
        assert_eq!(by(TitlePriorities::Normal), [0, 0, -1, 0, 1, 2, 15]);
        assert_eq!(by(TitlePriorities::Highest), [2, 2, -1, 0, 1, 2, 15]);
        assert_eq!(by(TitlePriorities::Cap), [-1, -1, -1, 0, 1, 0, 0]);
        assert_eq!(by(TitlePriorities::Jobs), [-1, -1, -1, 0, 1, 0, 15]);
        assert_eq!(by(TitlePriorities::Below), [-1, -1, -1, 0, 1, 2, 15]);
        assert_eq!(
            priority_counts(&[(1, 2, 0), (2, 15, 15), (3, 2, 0), (4, -15, -1)]),
            [((-15, -1), 1), ((2, 0), 2), ((15, 15), 1)]
        );
        for (value, mode) in [
            (None, TitlePriorities::Below),
            (Some("below"), TitlePriorities::Below),
            (Some("0"), TitlePriorities::AsSet),
            (Some(" Cap "), TitlePriorities::Cap),
            (Some("normal"), TitlePriorities::Normal),
            (Some("highest"), TitlePriorities::Highest),
            (Some("jobs"), TitlePriorities::Jobs),
            (Some("1"), TitlePriorities::Below),
        ] {
            assert_eq!(TitlePriorities::from_switch(value), mode, "{value:?}");
        }
        use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadPriority};
        std::thread::spawn(|| {
            // SAFETY: plain calls on this thread.
            let thread = unsafe { GetCurrentThread() };
            assert_eq!(SetThreadPriority(thread, -15), 1);
            // SAFETY: as above.
            assert_eq!(unsafe { GetThreadPriority(thread) }, -1);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn title_images_report_their_original_path() {
        let base = 0x7000_0000_0000;
        runtime::set_image_path(base, std::path::Path::new(r"C:\title\game.exe"));
        let module = base as *mut c_void;
        let mut buf = [0xFFFFu16; 32];
        let n = GetModuleFileNameW(module, buf.as_mut_ptr(), buf.len() as u32);
        assert_eq!(
            String::from_utf16_lossy(&buf[..n as usize]),
            r"C:\title\game.exe"
        );
        assert_eq!(buf[n as usize], 0);

        // Too small: truncated, NUL-terminated, the buffer size returned.
        let mut small = [0u8; 4];
        assert_eq!(GetModuleFileNameA(module, small.as_mut_ptr(), 4), 4);
        assert_eq!(&small, &[b'C', b':', b'\\', 0]);
    }

    /// The title's arguments come right after the program, and the list ends
    /// in a null pointer; without any there is only the program.
    #[test]
    fn the_title_gets_its_own_arguments() {
        let read = |made: &TitleArgv| {
            // SAFETY: made above, kept for the whole run.
            unsafe {
                let (count, list) = (*made.count.get() as usize, *made.list.get());
                assert!((*list.add(count)).is_null());
                (0..count)
                    .map(|i| CStr::from_ptr(*list.add(i)).to_str().unwrap().to_owned())
                    .collect::<Vec<_>>()
            }
        };
        let some = title_argv("victory.exe", &["-skipToIIS".into(), "-x=1".into()]);
        assert_eq!(read(&some), ["victory.exe", "-skipToIIS", "-x=1"]);
        assert_eq!(read(&title_argv("victory.exe", &[])), ["victory.exe"]);
        // What the title is given: the same list every time.
        assert_eq!(__p___argc(), __p___argc());
        // SAFETY: as above.
        unsafe { assert_eq!((*__p___argc(), (**__p___argv()).is_null()), (1, false)) };
    }

    fn w(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }

    #[cfg(windows)]
    #[test]
    fn host_lookups_by_name_get_our_overrides() {
        let kernel32 = GetModuleHandleW(w("kernel32.dll").as_ptr());
        assert!(!kernel32.is_null());
        let ours = crate::registry::lookup("kernel32.dll", "CreateFileW").unwrap();
        assert_eq!(
            GetProcAddress(kernel32, c"CreateFileW".as_ptr().cast()) as usize,
            ours
        );
        // A plain name stays the host's.
        let host = host::get_proc_address(kernel32, c"GetTickCount".as_ptr().cast());
        assert!(!host.is_null());
        assert_eq!(
            GetProcAddress(kernel32, c"GetTickCount".as_ptr().cast()),
            host
        );
        // Host DLLs outside the host policy do not exist for the title.
        assert!(LoadLibraryW(w("wininet.dll").as_ptr()).is_null());
        assert!(LoadLibraryA(c"C:\\Windows\\System32\\urlmon".as_ptr().cast()).is_null());
        assert!(GetModuleHandleW(w("WININET.DLL").as_ptr()).is_null());
        assert_eq!(
            // SAFETY: reads this thread's last error.
            unsafe { windows_sys::Win32::Foundation::GetLastError() },
            ERROR_MOD_NOT_FOUND
        );
        assert!(!LoadLibraryW(w("kernel32").as_ptr()).is_null());
        // By ordinal too (ws2_32 #4 is `connect`).
        let ws2 = LoadLibraryW(w("ws2_32.dll").as_ptr());
        assert_eq!(
            GetProcAddress(ws2, 4 as *const u8) as usize,
            crate::registry::lookup("ws2_32.dll", "connect").unwrap()
        );
    }

    #[test]
    fn title_dlls_and_pseudo_modules_are_found_by_name() {
        let base = 0x7100_0000_0000usize;
        runtime::set_image_path(base, std::path::Path::new(r"C:\title\Mapped.dll"));
        runtime::set_title_dll_loader(Box::new(|file| match file {
            "late.dll" => Ok(Some(0x7200_0000_0000)),
            "broken.dll" => Err("bad image".into()),
            _ => Ok(None),
        }));
        let mapped = base as *mut c_void;
        assert_eq!(GetModuleHandleW(w("MAPPED").as_ptr()), mapped);
        assert_eq!(GetModuleHandleA(c"sub\\mapped.dll".as_ptr().cast()), mapped);
        assert_eq!(LoadLibraryW(w("mapped.dll").as_ptr()), mapped);
        assert_eq!(FreeLibrary(mapped), 1, "title images stay loaded");

        // Not mapped yet: `LoadLibrary` maps it, `GetModuleHandle` does not.
        assert!(GetModuleHandleW(w("late.dll").as_ptr()).is_null());
        assert_eq!(
            LoadLibraryA(c"late".as_ptr().cast()) as usize,
            0x7200_0000_0000
        );
        assert!(LoadLibraryA(c"broken.dll".as_ptr().cast()).is_null());
        // As data it runs no code, so the host loads it (and finds nothing).
        let data = LoadLibraryExW(w("late.dll").as_ptr(), std::ptr::null_mut(), 0x2);
        assert_ne!(data as usize, 0x7200_0000_0000);

        let runtime = LoadLibraryA(c"xgameruntime.dll".as_ptr().cast());
        assert!(!runtime.is_null());
        assert_eq!(GetModuleHandleW(w("XGameRuntime.dll").as_ptr()), runtime);
    }

    /// No buffer: nothing written, the error says it was too small.
    #[test]
    fn a_title_image_name_into_no_buffer() {
        let base = 0x7300_0000_0000;
        runtime::set_image_path(base, std::path::Path::new(r"C:\title\game.exe"));
        let module = base as *mut c_void;
        assert_eq!(GetModuleFileNameW(module, std::ptr::null_mut(), 0), 0);
        assert_eq!(GetModuleFileNameA(module, std::ptr::null_mut(), 0), 0);
        #[cfg(windows)]
        {
            // SAFETY: reads this thread's last error.
            let last = unsafe { windows_sys::Win32::Foundation::GetLastError() };
            assert_eq!(last, ERROR_INSUFFICIENT_BUFFER);
        }
    }
}
