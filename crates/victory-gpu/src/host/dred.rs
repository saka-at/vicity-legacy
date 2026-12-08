//! Device-removed data in every build (`VICTORY_DRED=1`; off by default).
//!
//! Before this the runtime's breadcrumbs and page-fault record were asked
//! for only by diagnostics builds (`VICTORY_D3D12_DRED`): a release build
//! that lost its device read the device-removed data of a device that had
//! never been told to keep any, and said "no breadcrumbs (0x887A0004)"
//! (`DXGI_ERROR_UNSUPPORTED`), the card-owns-all losses of 6 to 8
//! December among them. With the switch the settings are forced on before
//! the device is made (auto-breadcrumbs and page faults), our host lists,
//! queues and resources get debug names, and a loss says, for every list
//! the card had not finished: its name and its queue's, how far it got,
//! the last [`TAIL`] operations up to the first one not completed, and the
//! pipelines it binds; then the faulting address with the allocations
//! there and those freed lately. No marker texts (those stay with the
//! diagnostics build's `VICTORY_D3D12_DRED=1`).

use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::{
    D3D12_AUTO_BREADCRUMB_OP, D3D12_RESOURCE_DIMENSION_BUFFER, ID3D12Resource,
};

/// Operations said before (and with) the first one a list had not
/// completed.
pub(crate) const TAIL: usize = 16;

/// `VICTORY_DRED=1`.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_DRED").is_some_and(|v| v == "1"))
}

/// A breadcrumb operation's short name (`D3D12_AUTO_BREADCRUMB_OP`).
pub(crate) fn op_name(op: D3D12_AUTO_BREADCRUMB_OP) -> std::borrow::Cow<'static, str> {
    let name = match op.0 {
        0 => "marker",
        1 => "begin event",
        2 => "end event",
        3 => "draw",
        4 => "draw indexed",
        5 => "indirect",
        6 => "dispatch",
        7 => "copy buffer",
        8 => "copy texture",
        9 => "copy resource",
        10 => "copy tiles",
        11 => "resolve",
        12 => "clear target",
        13 => "clear uav",
        14 => "clear depth",
        15 => "barrier",
        16 => "bundle",
        17 => "present",
        18 => "resolve query",
        19 => "begin submission",
        20 => "end submission",
        23 => "atomic copy",
        24 => "atomic copy 64",
        25 => "resolve region",
        26 => "write immediate",
        31 => "build AS",
        32 => "AS postbuild info",
        33 => "copy AS",
        34 => "dispatch rays",
        35 => "init metacommand",
        36 => "metacommand",
        39 => "set pipeline 1",
        42 => "dispatch mesh",
        45 => "enhanced barrier",
        46 => "list begins",
        48 => "set program",
        n => return format!("op {n}").into(),
    };
    name.into()
}

/// An allocation's kind in the page-fault record
/// (`D3D12_DRED_ALLOCATION_TYPE`).
pub(crate) fn allocation_type(kind: i32) -> std::borrow::Cow<'static, str> {
    let name = match kind {
        19 => "queue",
        20 => "allocator",
        21 => "pipeline",
        22 => "list",
        23 => "fence",
        24 => "descriptor heap",
        25 => "heap",
        27 => "query heap",
        28 => "command signature",
        29 => "pipeline library",
        34 => "resource",
        39 => "state object",
        n => return format!("type {n}").into(),
    };
    name.into()
}

/// Where the address `va` lies against a live resource of the page-fault
/// record: its offset in a buffer, or how far outside it; textures have
/// no address to say it by.
pub(crate) fn place_in(resource: &ID3D12Resource, va: u64) -> String {
    // SAFETY: plain queries on a live resource.
    let (start, desc) = unsafe { (resource.GetGPUVirtualAddress(), resource.GetDesc()) };
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER || start == 0 {
        return format!(", texture {}x{} format {}", desc.Width, desc.Height, desc.Format.0);
    }
    let end = start + desc.Width;
    if va < start {
        format!(", buffer {start:#x}+{:#x}, fault {:#x} below it", desc.Width, start - va)
    } else if va < end {
        format!(", buffer {start:#x}+{:#x}, fault at +{:#x}", desc.Width, va - start)
    } else {
        format!(", buffer {start:#x}+{:#x}, fault {:#x} past its end", desc.Width, va - end)
    }
}

/// The lists' progress (`done/count index` each, in the runtime's order)
/// counted: finished, not started, stopped midway.
pub(crate) fn progress(lists: &[String]) -> String {
    let (mut finished, mut waiting, mut midway) = (0, 0, 0);
    for p in lists {
        let mut parts = p.split(|c| c == '/' || c == ' ');
        let done: u64 = parts.next().and_then(|d| d.parse().ok()).unwrap_or(0);
        let count: u64 = parts.next().and_then(|c| c.parse().ok()).unwrap_or(0);
        if done >= count {
            finished += 1;
        } else if done == 0 {
            waiting += 1;
        } else {
            midway += 1;
        }
    }
    format!("; breadcrumbs of {} lists: {finished} finished, {midway} stopped midway, {waiting} not started", lists.len())
}

/// The last [`TAIL`] operations of `history` up to and with the first one
/// not completed (index `done`; `pLastBreadcrumbValue` counts completed
/// ones), oldest first, that one marked, with how many came before them
/// and how many after.
pub(crate) fn tail(history: &[D3D12_AUTO_BREADCRUMB_OP], done: usize) -> String {
    if history.is_empty() {
        return String::new();
    }
    let stop = done.min(history.len() - 1);
    let from = (stop + 1).saturating_sub(TAIL);
    let ops: Vec<String> = (from..=stop)
        .map(|i| {
            let mark = if i == done { " <- not completed" } else { "" };
            format!("[{i}] {}{mark}", op_name(history[i]))
        })
        .collect();
    format!(
        "; the last {} ops{}: {}{}",
        ops.len(),
        if from > 0 { format!(" (after {from} more)") } else { String::new() },
        ops.join(", "),
        match history.len() - 1 - stop {
            0 => String::new(),
            n => format!("; {n} more after"),
        }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tail_ends_at_the_first_op_not_completed() {
        let op = D3D12_AUTO_BREADCRUMB_OP;
        let history: Vec<_> = (0..40).map(|i| op(if i % 2 == 0 { 15 } else { 6 })).collect();
        let text = tail(&history, 20);
        assert!(text.starts_with("; the last 16 ops (after 5 more): [5] dispatch, [6] barrier"), "{text}");
        assert!(text.contains("[20] barrier <- not completed; 19 more after"), "{text}");
        let text = tail(&history[..3], 1);
        assert_eq!(text, "; the last 2 ops: [0] barrier, [1] dispatch <- not completed; 1 more after");
        assert_eq!(op_name(op(99)), "op 99");
        assert_eq!(op_name(op(31)), "build AS");
        let lists = ["4/4 None", "0/4 None", "108/239 Some(5)", "0/2 Some(6)"].map(String::from);
        assert_eq!(progress(&lists), "; breadcrumbs of 4 lists: 1 finished, 1 stopped midway, 2 not started");
    }
}
