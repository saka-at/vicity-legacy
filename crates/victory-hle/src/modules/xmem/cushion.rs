//! A cushion of address space below 4 GiB (`VICTORY_LOW4G_CUSHION_MB=<n>`,
//! default 0: none). AMD's driver maps its shader cache files (gigabytes
//! once the cache has grown) wherever there is room, below 4 GiB too; the
//! title's 32-bit heap (one reservation of 185 MB in Grand Theft Auto VI)
//! must lie there, and the title stops when it gets none. The cushion is
//! reserved at start, before the device is made, as high below 4 GiB as it
//! goes, and given back right before the title's first request for 32-bit
//! memory, which then finds it free. Either way the free space below 4 GiB
//! is told at start and at that request.
//!
//! The idea is larp's open pull requests 713 (LightzzN0C0DE) and 736
//! (DriifterSelf); this is written anew from their description.

use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use windows_sys::Win32::System::Memory::{
    MEM_ADDRESS_REQUIREMENTS, MEM_EXTENDED_PARAMETER, MEM_FREE, MEM_RELEASE, MEM_RESERVE,
    MEMORY_BASIC_INFORMATION, MemExtendedParameterAddressRequirements, PAGE_NOACCESS,
    VirtualAlloc2, VirtualFree, VirtualQuery,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use super::MIB;

const FOUR_GIB: usize = 1 << 32;
/// The host's top-down placement (not in windows-sys' memory module).
const MEM_TOP_DOWN: u32 = 0x10_0000;
/// The smallest cushion tried when the asked size has no stretch of its own.
const LEAST: usize = 16 * MIB;

/// The cushion while held: base and bytes.
static CUSHION: Mutex<Option<(usize, usize)>> = Mutex::new(None);
static HELD: AtomicBool = AtomicBool::new(false);

/// `VICTORY_LOW4G_CUSHION_MB`: MiB to hold below 4 GiB until the title's
/// first 32-bit request; 0 (the default) holds none.
fn cushion_mb() -> usize {
    std::env::var("VICTORY_LOW4G_CUSHION_MB").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0)
}

/// Free address space below 4 GiB now: in all, and the largest stretch.
pub(super) fn free_below_4g() -> (usize, usize) {
    let (mut total, mut largest) = (0, 0);
    let mut at = 0x1_0000usize;
    while at < FOUR_GIB {
        // SAFETY: a plain-data struct, all zeros.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a query of our own address space into a local.
        let n = unsafe { VirtualQuery(at as *const c_void, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) };
        if n == 0 {
            break;
        }
        let end = (info.BaseAddress as usize).saturating_add(info.RegionSize).min(FOUR_GIB);
        if end <= at {
            break;
        }
        if info.State == MEM_FREE {
            total += end - at;
            largest = largest.max(end - at);
        }
        at = end;
    }
    (total, largest)
}

/// Reserves `bytes` (or, if no stretch is that large, half as much and so on
/// down to 16 MiB) as high below 4 GiB as it goes: base and bytes.
pub(super) fn reserve_below_4g(mut bytes: usize) -> Option<(usize, usize)> {
    bytes = bytes.max(1).next_multiple_of(0x1_0000);
    loop {
        let mut requirements = MEM_ADDRESS_REQUIREMENTS {
            LowestStartingAddress: std::ptr::null_mut(),
            HighestEndingAddress: (FOUR_GIB - 1) as *mut c_void,
            Alignment: 0,
        };
        let mut parameter = MEM_EXTENDED_PARAMETER::default();
        parameter.Anonymous1._bitfield = MemExtendedParameterAddressRequirements as u64;
        parameter.Anonymous2.Pointer = (&raw mut requirements).cast();
        // SAFETY: a reservation of our own; the parameter points at
        // `requirements`, which outlives the call.
        let at = unsafe {
            VirtualAlloc2(GetCurrentProcess(), std::ptr::null(), bytes, MEM_RESERVE | MEM_TOP_DOWN, PAGE_NOACCESS, &mut parameter, 1)
        };
        if !at.is_null() {
            return Some((at as usize, bytes));
        }
        if bytes <= LEAST {
            return None;
        }
        bytes = (bytes / 2).next_multiple_of(0x1_0000).max(LEAST);
    }
}

/// At start, before the device is made: tells the free space below 4 GiB
/// and reserves the cushion if one is asked for. Once.
pub fn at_start() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let mb = cushion_mb();
        let (free, largest) = free_below_4g();
        if mb == 0 {
            tracing::info!(
                "xmem: below 4 GiB at start: {} MiB free, largest stretch {} MiB; no cushion (VICTORY_LOW4G_CUSHION_MB=0)",
                free / MIB,
                largest / MIB
            );
            return;
        }
        match reserve_below_4g(mb * MIB) {
            Some((at, bytes)) => {
                *CUSHION.lock().unwrap_or_else(|e| e.into_inner()) = Some((at, bytes));
                HELD.store(true, Ordering::Release);
                tracing::info!(
                    "xmem: below 4 GiB at start: {} MiB free, largest stretch {} MiB; cushion of {} MiB (asked {mb}) reserved at {at:#x} \
                     until the title's first 32-bit request (VICTORY_LOW4G_CUSHION_MB)",
                    free / MIB,
                    largest / MIB,
                    bytes / MIB
                );
            }
            None => tracing::warn!(
                "xmem: below 4 GiB at start: {} MiB free, largest stretch {} MiB; no cushion of {mb} MiB or less could be reserved",
                free / MIB,
                largest / MIB
            ),
        }
    });
}

/// Before a request for `size` bytes below 4 GiB: the cushion, if held, is
/// given back so the request can have it; the free space is told (the
/// first 8 times). Whether it was told ([`after_low_request`]).
pub(super) fn before_low_request(size: usize) -> bool {
    static SAID: AtomicU64 = AtomicU64::new(0);
    let cushion = if HELD.swap(false, Ordering::AcqRel) {
        CUSHION.lock().unwrap_or_else(|e| e.into_inner()).take()
    } else {
        None
    };
    let told = SAID.fetch_add(1, Ordering::Relaxed) < 8 || cushion.is_some();
    if told {
        let (free, largest) = free_below_4g();
        tracing::info!(
            "xmem: below 4 GiB before a 32-bit request of {} MiB: {} MiB free, largest stretch {} MiB{}",
            size / MIB,
            free / MIB,
            largest / MIB,
            if cushion.is_some() { ", not counting the cushion" } else { "" }
        );
    }
    if let Some((at, bytes)) = cushion {
        // SAFETY: our own reservation, released whole.
        let released = unsafe { VirtualFree(at as *mut c_void, 0, MEM_RELEASE) } != 0;
        let (free, largest) = free_below_4g();
        tracing::info!(
            released,
            "xmem: the cushion of {} MiB at {at:#x} given back for the request; now {} MiB free below 4 GiB, largest stretch {} MiB",
            bytes / MIB,
            free / MIB,
            largest / MIB
        );
    }
    told
}

/// After a told request ([`before_low_request`]): where it landed.
pub(super) fn after_low_request(size: usize, at: usize) {
    if at == 0 {
        tracing::warn!("xmem: the 32-bit request of {} MiB got no memory below 4 GiB", size / MIB);
    } else {
        tracing::info!("xmem: the 32-bit request of {} MiB placed at {at:#x}", size / MIB);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reservation below 4 GiB lies there, top-down, and the free space
    /// walk sees it go and come back.
    #[test]
    fn a_cushion_below_4g_is_reserved_and_given_back() {
        let (free, largest) = free_below_4g();
        assert!(free >= largest && largest > 64 * MIB, "{free} {largest}");
        let (at, bytes) = reserve_below_4g(64 * MIB).unwrap();
        assert_eq!(bytes, 64 * MIB);
        assert!(at + bytes <= FOUR_GIB, "{at:#x}");
        let (during, _) = free_below_4g();
        // Other test threads may take or give back address space meanwhile.
        assert!(during + 32 * MIB <= free, "{during} {free}");
        // SAFETY: the reservation above.
        assert!(unsafe { VirtualFree(at as *mut c_void, 0, MEM_RELEASE) } != 0);
        let (after, _) = free_below_4g();
        assert!(after + 32 * MIB > free, "{after} {free}");
    }

    /// Asked for more than the space below 4 GiB, it takes less.
    #[test]
    fn a_cushion_too_big_shrinks() {
        let (at, bytes) = reserve_below_4g(8 << 30).unwrap();
        assert!((LEAST..FOUR_GIB).contains(&bytes) && at + bytes <= FOUR_GIB, "{at:#x} {bytes:#x}");
        // SAFETY: the reservation above.
        assert!(unsafe { VirtualFree(at as *mut c_void, 0, MEM_RELEASE) } != 0);
    }
}
