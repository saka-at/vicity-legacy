//! The title waits for our pipelines where it has built its render phases
//! (`VICTORY_PIPELINE_HOLD=1`, off by default), and its hang watchdog's
//! heartbeat is found for our long waits to feed (with that switch or
//! `VICTORY_PIPELINE_LASTING_WAIT=1`). After GIMZZY larp 2.0.0
//! (GPL-3.0-or-later: `larp-game\src\hooks.rs`, `render_phases_create`;
//! `larp-loader\src\hooks.rs`, the heartbeat), written anew; every byte
//! below read from our image (study `gimzzy-pipelines-fable-1206.md`, 6,
//! item 2).
//!
//! What the title does (game_scarlett_master.exe 1.0.2.1, image offsets):
//! - `frame_render_phases_create()` +0x1d87ef0 builds every render phase in
//!   the session start after the start press; their constructors create the
//!   title's second batch of pipelines, and it ends waiting for its own
//!   pipeline jobs, which under us end at once (a creation queues nothing
//!   that a draw has not asked for, `victory_gpu::pipeline`). Its body runs
//!   only while the qword at +0xa02cf00 is 0 (`cmp qword [rip+..], 0 ; je`
//!   right after the prologue); else it returns at once.
//!   The patch: its first five bytes (`push r15 ; push r14 ; push rsi`)
//!   become a jump to ours, which calls the title's through a trampoline
//!   and then, if the body ran, the callback (`hold_until_made`).
//! - The hang watchdog +0x2215a60 reads a qword at +0x71b6338 once a second
//!   (`mov r15, [rip+..]` at +0x2215bf3, `mov rax, [rip+..]` at +0x2215c5d,
//!   30 looks: `mov ebp/ebx, 1eh`) and ends the title when it stayed the
//!   same; +0x22159f0 stores the time there (`mov [rip+..], rax` at
//!   +0x2215a06). A value changed from outside counts as the title going on.
//!
//! Every byte compared first; with any one different (another build)
//! nothing is patched, and the offset is said.

use crate::range_alloc::Patched;
use crate::resolution::Site;
use crate::title_buffers::Function;

/// `frame_render_phases_create`: `push r15 ; push r14 ; push rsi` (moved: 5
/// bytes, nothing relative) `| push rdi ; push rbx ; sub rsp, 40h ; cmp
/// qword [rip+82a4ffdh], 0 ; je +0ch`.
pub const PHASES_CREATE: Function = Function {
    name: "frame_render_phases_create",
    at: 0x1d8_7ef0,
    head: &[
        0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x40, 0x48, 0x83, 0x3d, 0xfd, 0x4f, 0x2a, 0x08, 0x00, 0x74,
        0x0c,
    ],
    moved: 5,
};

/// The qword whose 0 lets the body of `frame_render_phases_create` run (by
/// the `cmp` in [`PHASES_CREATE`]'s head).
pub const PHASES_GUARD: usize = 0xa02_cf00;

/// The watchdog's heartbeat.
pub const HEARTBEAT: usize = 0x71b_6338;

/// What is compared before the heartbeat is fed: its one store and the
/// watchdog's two reads.
pub const HEARTBEAT_SITES: [Site; 3] = [
    // mov rax, [rsi] ; mov [rip+4fa092bh], rax
    Site { at: 0x221_5a03, what: "the heartbeat's store", bytes: &[0x48, 0x8b, 0x06, 0x48, 0x89, 0x05, 0x2b, 0x09, 0xfa, 0x04] },
    // mov r15, [rip+4fa073eh] ; mov r14, rsi ; mov ebp, 1eh
    Site {
        at: 0x221_5bf3,
        what: "the watchdog's first read",
        bytes: &[0x4c, 0x8b, 0x3d, 0x3e, 0x07, 0xfa, 0x04, 0x49, 0x89, 0xf6, 0xbd, 0x1e, 0x00, 0x00, 0x00],
    },
    // mov rax, [rip+4fa06d4h] ; mov ebx, 1eh ; cmp r15, rax
    Site {
        at: 0x221_5c5d,
        what: "the watchdog's read",
        bytes: &[0x48, 0x8b, 0x05, 0xd4, 0x06, 0xfa, 0x04, 0xbb, 0x1e, 0x00, 0x00, 0x00, 0x49, 0x39, 0xc7],
    },
];

/// The heartbeat's address in the image of `size` bytes at `base` if the
/// title's code around it is as expected; else why not.
///
/// # Safety
/// The image stays mapped.
#[cfg(windows)]
pub unsafe fn heartbeat(base: usize, size: usize) -> Result<usize, String> {
    use crate::constant_ring::matches;
    for site in &HEARTBEAT_SITES {
        // SAFETY: as the caller says.
        match unsafe { matches(base, size, site.at, site.bytes) } {
            Err(why) => return Err(format!("{}: {why}", site.what)),
            Ok(false) => return Err(format!("{} at title+{:#x} is not as expected (another build?)", site.what, site.at)),
            Ok(true) => {}
        }
    }
    if HEARTBEAT + 8 > size {
        return Err("the heartbeat outside the image".into());
    }
    Ok(base + HEARTBEAT)
}

/// The trampoline to the title's function, the guard's address and the
/// callback; set before the detour is written.
#[cfg(windows)]
static TITLE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
#[cfg(windows)]
static GUARD: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
#[cfg(windows)]
static AFTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// In place of `frame_render_phases_create()`: the title's, then, if its
/// body ran (the guard was 0), the callback. The four argument registers
/// are passed on, in case.
#[cfg(windows)]
extern "system" fn phases_created(a: usize, b: usize, c: usize, d: usize) -> usize {
    use std::sync::atomic::Ordering::Acquire;
    // SAFETY: all three set (the title's function, verified by its bytes;
    // an aligned qword of its data; a callback of ours) before the detour
    // that leads here was written.
    unsafe {
        let title: extern "system" fn(usize, usize, usize, usize) -> usize = std::mem::transmute(TITLE.load(Acquire));
        let built = std::ptr::read_volatile(GUARD.load(Acquire) as *const u64) == 0;
        let result = title(a, b, c, d);
        if built {
            let after: extern "system" fn() = std::mem::transmute(AFTER.load(Acquire));
            after();
        }
        result
    }
}

/// Detours `function` in the image of `size` bytes at `base` (its head
/// compared first) to call `callback` after it when the qword at `guard`
/// (an offset) was 0.
///
/// # Safety
/// The image stays mapped and no thread runs its code yet; `callback` is an
/// `extern "system" fn()` that lives as long as the image and does not
/// unwind.
#[cfg(windows)]
pub unsafe fn apply_with(base: usize, size: usize, function: &Function, guard: usize, callback: usize) -> Patched {
    use std::sync::atomic::Ordering::Release;
    if guard.checked_add(8).is_none_or(|end| end > size) || !guard.is_multiple_of(8) {
        return Patched::Failed("the guard outside the image".into());
    }
    GUARD.store(base + guard, Release);
    AFTER.store(callback, Release);
    let ours: extern "system" fn(usize, usize, usize, usize) -> usize = phases_created;
    // SAFETY: as the caller says (the head is compared there); ours is a
    // function of that signature that lives as long as the process. The
    // trampoline is stored before any title thread runs.
    let trampolines =
        unsafe { crate::title_buffers::apply(base, size, std::slice::from_ref(function), &[(function.name, ours as usize)]) };
    match trampolines {
        Ok(t) => {
            TITLE.store(t[0], Release);
            Patched::Done
        }
        Err(crate::title_buffers::Refused::Differs(_)) => Patched::Differs(function.at),
        Err(why) => Patched::Failed(format!("{why:?}")),
    }
}

/// Places the hold (the caller asks: `VICTORY_PIPELINE_HOLD=1`), saying
/// what was done in one line.
///
/// # Safety
/// As [`apply_with`].
#[cfg(windows)]
pub unsafe fn apply(base: usize, size: usize, callback: usize) -> Patched {
    // SAFETY: as the caller says.
    let done = unsafe { apply_with(base, size, &PHASES_CREATE, PHASES_GUARD, callback) };
    match &done {
        Patched::Done => tracing::info!(
            at = format_args!("{:#x}", PHASES_CREATE.at),
            "pipelines: the title waits for the pipeline queue where it has built its render phases \
             (frame_render_phases_create; VICTORY_PIPELINE_HOLD)"
        ),
        Patched::Differs(at) => tracing::warn!(
            "pipelines: no hold, the title's bytes at title+{at:#x} are not the ones expected (another build?) \
             (VICTORY_PIPELINE_HOLD)"
        ),
        Patched::Failed(why) | Patched::Partly(why) => {
            tracing::warn!("pipelines: no hold, {why} (VICTORY_PIPELINE_HOLD)")
        }
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The target of the rip-relative operand whose four bytes start at
    /// `disp` of an instruction at `at` that ends `len` bytes on.
    fn target(at: usize, len: usize, bytes: &[u8], disp: usize) -> usize {
        let d = i32::from_le_bytes(bytes[disp..disp + 4].try_into().unwrap());
        (at as i64 + len as i64 + i64::from(d)) as usize
    }

    /// The moved bytes are whole instructions, and the head's `cmp` reads
    /// the guard.
    #[test]
    fn the_head_moves_whole_instructions_and_names_the_guard() {
        // push r15 (2), push r14 (2), push rsi (1) | push rdi, push rbx,
        // sub rsp, 40h (4), cmp qword [rip+d], 0 (8), je (2).
        assert_eq!(PHASES_CREATE.moved, 2 + 2 + 1);
        assert_eq!(PHASES_CREATE.head.len(), 5 + 1 + 1 + 4 + 8 + 2);
        let cmp = 5 + 1 + 1 + 4;
        assert_eq!(&PHASES_CREATE.head[cmp..cmp + 3], &[0x48, 0x83, 0x3d]);
        assert_eq!(target(PHASES_CREATE.at + cmp, 8, &PHASES_CREATE.head[cmp..], 3), PHASES_GUARD);
        // je over `add rsp, 40h ; pop x5 ; ret` (12 bytes).
        assert_eq!(&PHASES_CREATE.head[cmp + 8..], &[0x74, 0x0c]);
    }

    /// The three compared instructions all name the heartbeat.
    #[test]
    fn the_sites_name_the_heartbeat() {
        let [store, first, read] = &HEARTBEAT_SITES;
        // mov [rip+d], rax after a 3-byte mov: 7 bytes, d at 2.
        assert_eq!(target(store.at + 3, 7, &store.bytes[3..], 3), HEARTBEAT);
        assert_eq!(target(first.at, 7, first.bytes, 3), HEARTBEAT);
        assert_eq!(target(read.at, 7, read.bytes, 3), HEARTBEAT);
        assert_eq!(HEARTBEAT % 8, 0);
    }

    #[cfg(windows)]
    #[test]
    fn the_detour_calls_the_titles_then_ours_when_the_body_ran() {
        use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree};
        static CALLED: AtomicU32 = AtomicU32::new(0);
        extern "system" fn after() {
            CALLED.fetch_add(1, SeqCst);
        }
        // A fake image: at 0x100 a function with the same first five bytes
        // (`push r15 ; push r14 ; push rsi`), then `pop rsi ; pop r14 ; pop
        // r15 ; mov rax, 7 ; ret`; the guard at 0x800.
        let body: &'static [u8] =
            &[0x41, 0x57, 0x41, 0x56, 0x56, 0x5e, 0x41, 0x5e, 0x41, 0x5f, 0x48, 0xc7, 0xc0, 0x07, 0x00, 0x00, 0x00, 0xc3];
        let f = Function { name: "frame_render_phases_create", at: 0x100, head: body, moved: 5 };
        // SAFETY: fresh memory of our own, written and run inside it.
        unsafe {
            let image = VirtualAlloc(std::ptr::null(), 0x10000, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) as *mut u8;
            assert!(!image.is_null());
            let base = image as usize;
            let run: extern "system" fn() -> usize = std::mem::transmute(image.add(0x100));
            // Other bytes at the head: refused, nothing written.
            assert_eq!(apply_with(base, 0x10000, &f, 0x800, after as *const () as usize), Patched::Differs(0x100));
            std::ptr::copy_nonoverlapping(body.as_ptr(), image.add(0x100), body.len());
            assert_eq!(run(), 7);
            // The guard outside the image: refused.
            assert!(matches!(apply_with(base, 0x10000, &f, 0x10000, after as *const () as usize), Patched::Failed(_)));
            assert_eq!(*image.add(0x100), 0x41);
            assert_eq!(apply_with(base, 0x10000, &f, 0x800, after as *const () as usize), Patched::Done);
            assert_eq!(*image.add(0x100), 0xe9, "the function begins with the jump to ours");
            // The guard 0: the body ran, ours after it.
            assert_eq!(run(), 7);
            assert_eq!(CALLED.load(SeqCst), 1);
            // The guard set: the title's returned at once, ours not called.
            image.add(0x800).cast::<u64>().write(1);
            assert_eq!(run(), 7);
            assert_eq!(CALLED.load(SeqCst), 1);
            VirtualFree(image.cast(), 0, MEM_RELEASE);
        }
    }
}
