//! The title's streaming pager and its vertex-copy fills reach code of ours
//! (`VICTORY_STREAM_FINALS=audit` or `1`, off by default; then nothing here is
//! patched): which streamed chunks are placed and released, byte-exact
//! (`victory_gpu::finals` keeps the books).
//!
//! The functions (game_scarlett_master.exe 1.0.2.1, image offsets; names and
//! meanings after jaxe v2026.12.06.1's table, whose detours sit at the same
//! places in the same build; every byte below read from our image):
//!
//! - `xmem_pager_writeback_ranges_if_unaliased_q(map)` +0x50f75c0: the walk of
//!   a placed map's physical chunks that ends every place function. It begins
//!   `mov rax, [window A] ; cmp rax, [window B] ; je ; ret` (nothing to do
//!   with two windows), then reads the map: counts at +0 and +1, 24-byte
//!   chunks `{source, destination, size}` from +16.
//! - `xmem_stream_free_single_chunk_q(address, size, is_physical)` +0x4f8eb60:
//!   a chunk goes back to the pager (the flag in r8b).
//! - `xmem_resource_map_release_q(manager, map)` +0x4f8ea40: a map goes; its
//!   page count at +2 (word).
//! - `gbuf_vertex_copy_fill_q` +0x9b1cc0, `gbuf_vertex_copy_fill_from_editor_q`
//!   +0xf833e0, `gbuf_vertex_copy_fill_b_q` +0x3361680: `fn(owner, ..)`, four
//!   integer arguments at most (none read from the stack in their bodies),
//!   each writes the vertices of a new vertex copy.
//! - `xmem_pager_free_resource_map(cmds, map)` +0x4f8ed40: a whole map goes
//!   back, under the pager's lock (the map in rdx). The stream devices reach
//!   it through their tables (a thunk at +0x28c7050, and one at +0x4f8ec10
//!   that `xmem_resource_map_release_q` calls too), not through the release
//!   functions above.
//! - The pager's windows: A +0x9e1dac0, its size +0x9e1dac8, B +0x9e1dad0,
//!   as `gbuf_create_resource`'s move from window A to window B at +0x6dd27
//!   reads them (compared: `x - A + B` if `A <= x < A + size`).
//!
//! The patch, per function, as `crate::title_buffers`'s: its first whole
//! instructions go into a trampoline of ours, followed by a jump back behind
//! them; its first five bytes become a jump to a gate near it that jumps to a
//! function of ours, which calls the trampoline as the title's own. The
//! placement's first instruction loads window A relative to where it is, so
//! its trampoline loads it from its absolute address instead (`mov rax,
//! [moffs64]`, the same register, flags untouched). Every function's bytes,
//! and the window move's, are compared first; with any one different
//! (another build) none is patched, and that is said in one line.

use crate::resolution::Site;
use crate::title_buffers::Refused;

/// A title function detoured.
#[derive(Debug, Clone, Copy)]
pub struct Event {
    pub name: &'static str,
    /// Its offset in the image.
    pub at: usize,
    /// Its first bytes as compared: what is moved, and more.
    pub head: &'static [u8],
    /// How many of them are moved into the trampoline (whole instructions,
    /// five bytes or more).
    pub moved: usize,
    /// The moved bytes are `mov rax, [rip + d32]` loading this image offset:
    /// the trampoline loads it from its absolute address.
    pub loads: Option<usize>,
}

/// Where the title keeps window A, its size and window B.
pub const WINDOWS: [usize; 3] = [0x9e1_dac0, 0x9e1_dac8, 0x9e1_dad0];

/// game_scarlett_master.exe 1.0.2.1 (bytes read from the image; jaxe's
/// table says the same of the first seven or eight of each).
pub const EVENTS: [Event; 7] = [
    // mov rax, [rip+4d264f9h] (window A) | cmp rax, [rip+4d26502h] (window B) ; je +1 ; ret ;
    // cmp byte [rcx+1], 0 ; je -7 ; movzx eax, byte [rcx] ; lea rdx, [rcx+10h] ; lea r9, [rax+rax*2] ;
    // mov r8, [rdx+r9*8+8] ; mov r9, [rdx+r9*8+10h]
    Event {
        name: "xmem_pager_writeback_ranges_if_unaliased_q",
        at: 0x50f_75c0,
        head: &[
            0x48, 0x8b, 0x05, 0xf9, 0x64, 0xd2, 0x04, 0x48, 0x3b, 0x05, 0x02, 0x65, 0xd2, 0x04, 0x74, 0x01, 0xc3, 0x80, 0x79, 0x01, 0x00,
            0x74, 0xf9, 0x0f, 0xb6, 0x01, 0x48, 0x8d, 0x51, 0x10, 0x4c, 0x8d, 0x0c, 0x40, 0x4e, 0x8b, 0x44, 0xca, 0x08, 0x4e, 0x8b, 0x4c,
            0xca, 0x10,
        ],
        moved: 7,
        loads: Some(WINDOWS[0]),
    },
    // sub rsp, 98h | mov r9d, r8d ; lea rax, [rsp+28h] ; xor r9b, 1
    Event {
        name: "xmem_stream_free_single_chunk_q",
        at: 0x4f8_eb60,
        head: &[0x48, 0x81, 0xec, 0x98, 0x00, 0x00, 0x00, 0x45, 0x89, 0xc1, 0x48, 0x8d, 0x44, 0x24, 0x28, 0x41, 0x80, 0xf1, 0x01],
        moved: 7,
        loads: None,
    },
    // push r15 ; push r14 ; push rsi | push rdi ; push rbx ; sub rsp, 20h ; mov rdi, rcx ; mov rcx, rdx ;
    // mov rsi, rdx ; call ; cmp word [rsi+2], 0 ; jnz ; movzx edx, byte [rsi] ; movzx ecx, byte [rsi+1]
    Event {
        name: "xmem_resource_map_release_q",
        at: 0x4f8_ea40,
        head: &[
            0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20, 0x48, 0x89, 0xcf, 0x48, 0x89, 0xd1, 0x48, 0x89, 0xd6, 0xe8,
            0x77, 0x91, 0x16, 0xfb, 0x66, 0x83, 0x7e, 0x02, 0x00, 0x0f, 0x85, 0xdf, 0x00, 0x00, 0x00, 0x0f, 0xb6, 0x16, 0x0f, 0xb6, 0x4e,
            0x01,
        ],
        moved: 5,
        loads: None,
    },
    // push r15 ; push r14 ; push r13 | push r12 ; push rsi ; push rdi ; push rbp ; push rbx ; sub rsp, 138h
    Event {
        name: "gbuf_vertex_copy_fill_q",
        at: 0x9b_1cc0,
        head: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xec, 0x38, 0x01, 0x00, 0x00],
        moved: 6,
        loads: None,
    },
    // The same, sub rsp, 368h.
    Event {
        name: "gbuf_vertex_copy_fill_from_editor_q",
        at: 0xf8_33e0,
        head: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xec, 0x68, 0x03, 0x00, 0x00],
        moved: 6,
        loads: None,
    },
    // The same, sub rsp, 188h.
    Event {
        name: "gbuf_vertex_copy_fill_b_q",
        at: 0x336_1680,
        head: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xec, 0x88, 0x01, 0x00, 0x00],
        moved: 6,
        loads: None,
    },
    // push r15 ; push r14 ; push r13 | push r12 ; push rsi ; push rdi ; push rbp ; push rbx ; sub rsp, 28h ; mov rbp, rcx ;
    // lea rcx, [rip+2230d7eh] (the pager's lock) ; mov rsi, rdx ; call ; movzx r12d, byte [rsi] ; movzx ebx, word [rsi+2]
    Event {
        name: "xmem_pager_free_resource_map",
        at: 0x4f8_ed40,
        head: &[
            0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x28, 0x48, 0x89, 0xcd, 0x48, 0x8d,
            0x0d, 0x7e, 0x0d, 0x23, 0x02, 0x48, 0x89, 0xd6, 0xe8, 0xde, 0x5d, 0x07, 0xfb, 0x44, 0x0f, 0xb6, 0x26, 0x0f, 0xb7, 0x5e, 0x02,
        ],
        moved: 6,
        loads: None,
    },
];

/// Compared before anything is written: the title's move of an address from
/// window A to window B, which names the three globals.
pub const CHECKS: [Site; 1] = [
    // mov rax, [A] ; cmp rax, rdi ; ja ; mov rdx, [size] ; add rdx, rax ; cmp rdx, rdi ; jbe ;
    // mov rdx, rdi ; sub rdx, rax ; add rdx, [B]
    Site {
        at: 0x6_dd27,
        what: "gbuf_create_resource's move from window A to window B",
        bytes: &[
            0x48, 0x8b, 0x05, 0x92, 0xfd, 0xda, 0x09, 0x48, 0x39, 0xf8, 0x77, 0x27, 0x48, 0x8b, 0x15, 0x8e, 0xfd, 0xda, 0x09, 0x48, 0x01,
            0xc2, 0x48, 0x39, 0xfa, 0x76, 0x18, 0x48, 0x89, 0xfa, 0x48, 0x29, 0xc2, 0x48, 0x03, 0x15, 0x81, 0xfd, 0xda, 0x09,
        ],
    },
];

/// The image offset a 7-byte `REX.W mov/cmp/add reg, [rip + d32]` at image
/// offset `at` with bytes `insn` reads.
fn rip_target(at: usize, insn: &[u8]) -> Option<usize> {
    let d = i32::from_le_bytes(insn.get(3..7)?.try_into().ok()?);
    usize::try_from(at as i64 + 7 + i64::from(d)).ok()
}

/// Whether `e`'s layout holds: whole instructions moved, five bytes or more,
/// and a load it relocates is `mov rax, [rip + d32]` of that global.
fn layout_ok(e: &Event) -> Result<(), String> {
    if e.moved < 5 || e.moved > e.head.len() {
        return Err(format!("{}: the layout moves {} of {} bytes", e.name, e.moved, e.head.len()));
    }
    if let Some(global) = e.loads
        && (e.moved != 7 || e.head[..3] != [0x48, 0x8b, 0x05] || rip_target(e.at, &e.head[..7]) != Some(global))
    {
        return Err(format!("{}: its first instruction is not the load of title+{global:#x}", e.name));
    }
    Ok(())
}

/// A gate: `jmp [rip+0]` and the address (14 bytes).
const GATE: usize = 14;
/// Room each function's code takes in the region, rounded.
const ROOM: usize = 64;

/// `rel32` from the end of an instruction at `end` to `to`.
fn rel(end: usize, to: usize) -> Option<[u8; 4]> {
    Some(i32::try_from(to as i64 - end as i64).ok()?.to_le_bytes())
}

/// The code for `e` placed at `place` (its image at `base`): the gate to
/// `ours`, then the trampoline (the moved bytes, or the load they make from
/// its absolute address; a jump back behind them); and the bytes that go
/// over the function's first `moved`: a jump to the gate, `int3` for the
/// rest. `None`: out of reach.
fn code(e: &Event, base: usize, place: usize, ours: usize) -> Option<(Vec<u8>, Vec<u8>)> {
    let function = base + e.at;
    let mut stub = vec![0xff, 0x25, 0, 0, 0, 0];
    stub.extend((ours as u64).to_le_bytes());
    match e.loads {
        // mov rax, [moffs64]
        Some(global) => {
            stub.extend([0x48, 0xa1]);
            stub.extend(((base + global) as u64).to_le_bytes());
        }
        None => stub.extend(&e.head[..e.moved]),
    }
    stub.push(0xe9);
    let end = place + stub.len() + 4;
    stub.extend(rel(end, function + e.moved)?);
    let mut over = vec![0xe9];
    over.extend(rel(function + 5, place)?);
    over.resize(e.moved, 0xcc);
    Some((stub, over))
}

/// Detours every one of `events` in the image of `size` bytes at `base` to
/// the function of ours `ours` names for it (`extern "system" fn(usize,
/// usize, usize, usize) -> usize`, which calls the title's through the
/// trampoline returned for it), `checks` and every head compared first. All
/// or none, but for a failure of Windows midway ([`Refused::Partly`]). The
/// trampolines, by event.
///
/// # Safety
/// The image stays mapped and no thread runs its code yet; each of `ours` is
/// a function of ours of that signature that lives as long as the image.
#[cfg(windows)]
pub unsafe fn apply(base: usize, size: usize, events: &[Event], checks: &[Site], ours: &[(&str, usize)]) -> Result<Vec<usize>, Refused> {
    use crate::constant_ring::{matches, write_code};
    for check in checks {
        // SAFETY: as the caller says.
        match unsafe { matches(base, size, check.at, check.bytes) } {
            Err(why) => return Err(Refused::Failed(format!("{}: {why}", check.what))),
            Ok(false) => return Err(Refused::Differs(check.what)),
            Ok(true) => {}
        }
    }
    for e in events {
        layout_ok(e).map_err(Refused::Failed)?;
        if e.loads.is_some_and(|global| global + 8 > size) {
            return Err(Refused::Failed(format!("{}: the global it loads lies outside the image", e.name)));
        }
        if !ours.iter().any(|(name, _)| *name == e.name) {
            return Err(Refused::Failed(format!("{}: no function of ours for it", e.name)));
        }
        // SAFETY: as the caller says.
        match unsafe { matches(base, size, e.at, e.head) } {
            Err(why) => return Err(Refused::Failed(format!("{}: {why}", e.name))),
            Ok(false) => return Err(Refused::Differs(e.name)),
            Ok(true) => {}
        }
    }
    if events.len() * ROOM > crate::console_insn::STUBS_LEN {
        return Err(Refused::Failed("too many functions for one region".into()));
    }
    let Some(first) = events.first() else {
        return Ok(Vec::new());
    };
    // (The seven lie within 80 MiB of each other: one region near the first
    // reaches all; one out of reach is refused below, nothing written.)
    let Some(region) = crate::console_insn::near(base + first.at) else {
        return Err(Refused::Failed("no room for code near the title's".into()));
    };
    let mut planned = Vec::with_capacity(events.len());
    for (i, e) in events.iter().enumerate() {
        let ours = ours.iter().find(|(name, _)| *name == e.name).map_or(0, |o| o.1);
        let place = region + i * ROOM;
        let Some((stub, over)) = code(e, base, place, ours) else {
            return Err(Refused::Failed(format!("{}: out of reach of the region of ours", e.name)));
        };
        // SAFETY: our own fresh code memory (`ROOM` bytes each), which
        // nothing runs yet.
        unsafe { std::ptr::copy_nonoverlapping(stub.as_ptr(), place as *mut u8, stub.len()) };
        planned.push((e, over, place + GATE));
    }
    let mut done: Vec<&'static str> = Vec::new();
    let mut trampolines = Vec::with_capacity(events.len());
    for (e, over, trampoline) in planned {
        // SAFETY: the function's first whole instructions, compared above.
        if let Err(why) = unsafe { write_code(base + e.at, &over) } {
            let why = format!("{}: {why}", e.name);
            return Err(if done.is_empty() { Refused::Failed(why) } else { Refused::Partly(done, why) });
        }
        done.push(e.name);
        trampolines.push(trampoline);
    }
    Ok(trampolines)
}

/// What [`apply_said`] gives the books: the trampolines by name, and where
/// the title keeps window A, its size and window B (absolute).
#[derive(Debug, Clone)]
pub struct Hooked {
    pub trampolines: Vec<(&'static str, usize)>,
    pub windows: [usize; 3],
}

/// Reads nothing itself: the switch is `victory_gpu::finals`'s. Places the
/// detours and says what was done (one line); the trampolines, or why not.
///
/// # Safety
/// As [`apply`].
#[cfg(windows)]
pub unsafe fn apply_said(base: usize, size: usize, ours: &[(&'static str, usize)]) -> Result<Hooked, String> {
    // SAFETY: as the caller says.
    match unsafe { apply(base, size, &EVENTS, &CHECKS, ours) } {
        Ok(trampolines) => {
            let names: Vec<String> = EVENTS.iter().map(|e| format!("{} +{:#x}", e.name, e.at)).collect();
            tracing::info!(
                functions = ?names,
                "stream finals: the pager's placements, releases and map frees and the vertex-copy fills are detoured to ours, \
                 each one's bytes and the window move at title+0x6dd27 found as expected (VICTORY_STREAM_FINALS)"
            );
            Ok(Hooked {
                trampolines: EVENTS.iter().map(|e| e.name).zip(trampolines).collect(),
                windows: WINDOWS.map(|w| base + w),
            })
        }
        Err(Refused::Differs(name)) => {
            let at = EVENTS.iter().find(|e| e.name == name).map_or_else(|| CHECKS.iter().find(|c| c.what == name).map_or(0, |c| c.at), |e| e.at);
            let why = format!("{name} at title+{at:#x} is not the bytes expected (another build?): nothing patched");
            tracing::warn!("stream finals: {why} (VICTORY_STREAM_FINALS off for this run)");
            Err(why)
        }
        Err(Refused::Failed(why)) => {
            tracing::warn!("stream finals: not patched, {why} (VICTORY_STREAM_FINALS off for this run)");
            Err(why)
        }
        Err(Refused::Partly(done, why)) => {
            tracing::warn!(
                ?done,
                "stream finals: patched in part, then {why}; the patched functions call the title's as before (VICTORY_STREAM_FINALS \
                 off for this run)"
            );
            Err(why)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The heads move whole instructions only (by the encodings written
    /// beside each), and compare no more than a few bytes past the last.
    #[test]
    fn the_layout_moves_whole_instructions() {
        let lengths: [&[usize]; 7] = [
            &[7, 7, 2, 1, 4, 2, 3, 4, 4, 5, 5],
            &[7, 3, 5, 4],
            &[2, 2, 1, 1, 1, 4, 3, 3, 3, 5, 5, 6, 3, 4],
            &[2, 2, 2, 2, 1, 1, 1, 1, 7],
            &[2, 2, 2, 2, 1, 1, 1, 1, 7],
            &[2, 2, 2, 2, 1, 1, 1, 1, 7],
            &[2, 2, 2, 2, 1, 1, 1, 1, 4, 3, 7, 3, 5, 4, 4],
        ];
        for (e, lengths) in EVENTS.iter().zip(lengths) {
            let mut ends = vec![0];
            for l in lengths {
                ends.push(ends.last().unwrap() + l);
            }
            assert!(ends.contains(&e.moved), "{}: {} bytes moved cut an instruction", e.name, e.moved);
            assert_eq!(*ends.last().unwrap(), e.head.len(), "{}", e.name);
            assert_eq!(layout_ok(e), Ok(()), "{}", e.name);
        }
        let names: std::collections::HashSet<&str> = EVENTS.iter().map(|e| e.name).collect();
        assert_eq!(names.len(), EVENTS.len());
        // The three fills differ only in their frame's size.
        for e in &EVENTS[3..6] {
            assert_eq!(e.head[..15], EVENTS[3].head[..15]);
        }
    }

    /// The placement loads window A and compares it with window B; the
    /// window move reads A, the size and B, in that meaning.
    #[test]
    fn the_globals_are_the_windows() {
        let place = &EVENTS[0];
        assert_eq!(rip_target(place.at, &place.head[..7]), Some(WINDOWS[0]));
        assert_eq!(rip_target(place.at + 7, &place.head[7..14]), Some(WINDOWS[2]));
        let m = &CHECKS[0];
        assert_eq!(rip_target(m.at, &m.bytes[..7]), Some(WINDOWS[0]));
        assert_eq!(rip_target(m.at + 12, &m.bytes[12..19]), Some(WINDOWS[1]));
        assert_eq!(rip_target(m.at + 33, &m.bytes[33..40]), Some(WINDOWS[2]));
        // `x - A + B`: sub rdx, rax ; add rdx, [B].
        assert_eq!(&m.bytes[30..36], &[0x48, 0x29, 0xc2, 0x48, 0x03, 0x15]);
        // A wrong load is refused.
        let wrong = Event { loads: Some(WINDOWS[1]), ..*place };
        assert!(layout_ok(&wrong).is_err());
        let short = Event { moved: 4, ..EVENTS[1] };
        assert!(layout_ok(&short).is_err());
    }

    #[test]
    fn the_code_jumps_to_ours_and_back() {
        let (base, place, ours) = (0x1_4000_0000usize, 0x1_4f00_0000usize, 0x7ff6_1122_3344usize);
        for e in &EVENTS {
            let (stub, over) = code(e, base, place, ours).unwrap();
            assert_eq!(&stub[..6], &[0xff, 0x25, 0, 0, 0, 0]);
            assert_eq!(u64::from_le_bytes(stub[6..14].try_into().unwrap()), ours as u64);
            match e.loads {
                Some(global) => {
                    assert_eq!(&stub[GATE..GATE + 2], &[0x48, 0xa1]);
                    assert_eq!(u64::from_le_bytes(stub[GATE + 2..GATE + 10].try_into().unwrap()), (base + global) as u64);
                }
                None => assert_eq!(&stub[GATE..GATE + e.moved], &e.head[..e.moved]),
            }
            let jump_end = place + stub.len();
            assert_eq!(stub[stub.len() - 5], 0xe9);
            let back = jump_end as i64 + i64::from(i32::from_le_bytes(stub[stub.len() - 4..].try_into().unwrap()));
            assert_eq!(back as usize, base + e.at + e.moved);
            assert!(stub.len() <= ROOM);
            assert_eq!(over.len(), e.moved);
            assert_eq!(over[0], 0xe9);
            let to = (base + e.at + 5) as i64 + i64::from(i32::from_le_bytes(over[1..5].try_into().unwrap()));
            assert_eq!(to as usize, place);
            assert!(over[5..].iter().all(|&b| b == 0xcc));
        }
        // Out of reach: refused.
        assert!(code(&EVENTS[0], base, base + (3usize << 31), ours).is_none());
    }

    /// A function whose first instruction loads a global relative to where it
    /// is, detoured: ours runs, then the title's through the trampoline, which
    /// loads the same global.
    #[cfg(windows)]
    #[test]
    fn a_relative_load_is_moved_whole() {
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree};
        static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
        static SEEN: AtomicUsize = AtomicUsize::new(0);
        extern "system" fn ours(a: usize, b: usize, c: usize, d: usize) -> usize {
            SEEN.store(a, SeqCst);
            // SAFETY: the trampoline, a function of that signature.
            let title: extern "system" fn(usize, usize, usize, usize) -> usize = unsafe { std::mem::transmute(ORIGINAL.load(SeqCst)) };
            title(a, b, c, d) + 1000
        }
        // A fake image: at 0x100 `mov rax, [rip+d]` of the global at 0x800 ;
        // `add rax, rcx` ; `ret`; the global holds 7.
        let d = (0x800i32 - 0x107).to_le_bytes();
        let head: &'static [u8] = Box::leak(vec![0x48, 0x8b, 0x05, d[0], d[1], d[2], d[3]].into_boxed_slice());
        let mut body = head.to_vec();
        body.extend([0x48, 0x01, 0xc8, 0xc3]);
        let events = [Event { name: "load", at: 0x100, head, moved: 7, loads: Some(0x800) }];
        // SAFETY: fresh memory of our own, written and run inside it.
        unsafe {
            let image = VirtualAlloc(std::ptr::null(), 0x10000, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) as *mut u8;
            assert!(!image.is_null());
            std::ptr::copy_nonoverlapping(body.as_ptr(), image.add(0x100), body.len());
            image.add(0x800).cast::<u64>().write(7);
            let run: extern "system" fn(usize, usize, usize, usize) -> usize = std::mem::transmute(image.add(0x100));
            assert_eq!(run(1, 0, 0, 0), 8);
            let mine: extern "system" fn(usize, usize, usize, usize) -> usize = ours;
            // A check that differs: refused, nothing written.
            let checks = [Site { at: 0x900, what: "check", bytes: &[1, 2, 3] }];
            assert_eq!(apply(image as usize, 0x10000, &events, &checks, &[("load", mine as usize)]), Err(Refused::Differs("check")));
            assert_eq!(run(1, 0, 0, 0), 8);
            let trampolines = apply(image as usize, 0x10000, &events, &[], &[("load", mine as usize)]).unwrap();
            ORIGINAL.store(trampolines[0], SeqCst);
            assert_eq!(run(10, 0, 0, 0), 1017, "ours ran, and the title's through the trampoline, its load moved");
            assert_eq!(SEEN.load(SeqCst), 10);
            // The global changes: the trampoline reads it where it is.
            image.add(0x800).cast::<u64>().write(100);
            assert_eq!(run(10, 0, 0, 0), 1110);
            // Patched: its bytes differ now, and nothing more is done.
            assert_eq!(apply(image as usize, 0x10000, &events, &[], &[("load", mine as usize)]), Err(Refused::Differs("load")));
            VirtualFree(image.cast(), 0, MEM_RELEASE);
        }
    }
}
