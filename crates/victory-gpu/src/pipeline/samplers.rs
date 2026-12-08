//! Static samplers made in one order in every run (`VICTORY_SAMPLER_ORDER=1`,
//! off by default).
//!
//! Reported for NVIDIA's Windows driver (larp #1858, v1.2.2): the driver
//! gives each distinct static sampler a place in a table of the device's when
//! a root signature with it is made, first come first served, and a compiled
//! pipeline holds its samplers' places. So does what is kept of it, which a
//! later run takes whatever the places are then: the pipeline samples
//! through other samplers, with no error ("first start right, later starts
//! blocky shadows and dark skin"; a compute pipeline read 0.800 for 0.500).
//! Our pipeline workers make root signatures in another order each run, and
//! our library keeps pipelines (`super::library`), so a run would be right or
//! wrong as a whole, with no error: what the dark wall looks like.
//!
//! Whether AMD's driver has such a table is not known here. On the RX 9070 XT
//! our library holds no compiled code, only what names it in the driver's
//! own cache (`super::library`); a driver that puts static samplers into the
//! pipeline's own code or constants has no places to keep. This is a test.
//!
//! Every distinct static sampler our pipelines declare is kept in a list in
//! the pipeline cache's folder ([`LIST`]), in the order first seen, which
//! never changes: new ones are added at the end. At start, right after the
//! device is made and before any pipeline, each listed one is made in a root
//! signature of its own, in the list's order, and those are kept for the run
//! ([`prime`]). A pipeline's name in the library takes its samplers' places
//! in the list ([`places`]); one with a sampler that was not made at start
//! takes a number of this run's own too, so that no later run loads it, and
//! is counted ([`line`]).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;

/// The list's file, in the pipeline cache's folder.
const LIST: &str = "static-samplers.txt";

/// Filter, the three address modes, LOD bias (bits), anisotropy, comparison,
/// border, least and greatest LOD (bits): what makes a static sampler the
/// same as another (its register, space and stages do not).
type Words = [u32; 10];

/// See the file.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SAMPLER_ORDER").is_some_and(|v| v == "1"))
}

/// The list as this run knows it, the first `made` of it made at start, and
/// their root signatures, kept so that the driver keeps the places.
struct Made {
    listed: Vec<Words>,
    made: usize,
    _roots: Vec<ID3D12RootSignature>,
}

// SAFETY: D3D12 objects are free-threaded; these are only held.
unsafe impl Send for Made {}

static MADE: OnceLock<Mutex<Made>> = OnceLock::new();

/// Since the last [`line`]: pipelines with static samplers asked for, those
/// with one that was not made at start; samplers added to the list.
static COUNTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn words(s: &D3D12_STATIC_SAMPLER_DESC) -> Words {
    [
        s.Filter.0 as u32,
        s.AddressU.0 as u32,
        s.AddressV.0 as u32,
        s.AddressW.0 as u32,
        s.MipLODBias.to_bits(),
        s.MaxAnisotropy,
        s.ComparisonFunc.0 as u32,
        s.BorderColor.0 as u32,
        s.MinLOD.to_bits(),
        s.MaxLOD.to_bits(),
    ]
}

/// The list's lines: ten words in hex each; a line that is not is left out.
fn parse(text: &str) -> Vec<Words> {
    let mut out: Vec<Words> = Vec::new();
    for line in text.lines() {
        let parts: Vec<u32> = line.split_whitespace().filter_map(|w| u32::from_str_radix(w, 16).ok()).collect();
        if let Ok(w) = <Words>::try_from(parts.as_slice())
            && line.split_whitespace().count() == 10
            && !out.contains(&w)
        {
            out.push(w);
        }
    }
    out
}

fn line_of(w: &Words) -> String {
    let mut text = w.iter().map(|v| format!("{v:x}")).collect::<Vec<_>>().join(" ");
    text.push('\n');
    text
}

/// Makes the listed samplers in the list's order. Called right after the
/// device is made, before anything else has a static sampler.
pub(crate) fn prime(device: &ID3D12Device) {
    if !on() {
        return;
    }
    let file = super::library::folder().map(|dir| dir.join(LIST));
    let listed = file.as_ref().and_then(|f| std::fs::read_to_string(f).ok()).map_or_else(Vec::new, |t| parse(&t));
    let mut roots = Vec::with_capacity(listed.len());
    for w in &listed {
        match root_with(device, w) {
            Ok(root) => roots.push(root),
            Err(e) => {
                // The places after it would be off: those samplers count as
                // not made at start.
                tracing::warn!(error = %e, sampler = ?w, "static samplers: one was refused, the rest are not made first");
                break;
            }
        }
    }
    tracing::info!(
        "static samplers made first, in a fixed order (VICTORY_SAMPLER_ORDER=1): {} distinct ones of {} listed in {}",
        roots.len(),
        listed.len(),
        file.as_ref().map_or_else(|| "(no pipeline cache folder)".to_owned(), |f| f.display().to_string()),
    );
    let made = roots.len();
    let _ = MADE.set(Mutex::new(Made { listed, made, _roots: roots }));
}

/// What the name of a pipeline in the library takes besides its root
/// signature: the places of its samplers. Empty without samplers and with
/// the switch off. A sampler not made at start is added to the list for the
/// next run, and the name takes a number of this run's own. Call before the
/// root signature is made.
pub(crate) fn places(samplers: &[D3D12_STATIC_SAMPLER_DESC]) -> Vec<u8> {
    let Some(made) = MADE.get().filter(|_| !samplers.is_empty()) else {
        return Vec::new();
    };
    let mut made = made.lock().unwrap_or_else(|e| e.into_inner());
    let mut name = b"sampler places".to_vec();
    let mut all = true;
    for s in samplers {
        let w = words(s);
        let place = made.listed.iter().position(|m| *m == w).unwrap_or_else(|| {
            made.listed.push(w);
            COUNTS[2].fetch_add(1, Ordering::Relaxed);
            // (A list that cannot be written is only not grown.)
            if let Some(dir) = super::library::folder() {
                use std::io::Write;
                let _ = std::fs::create_dir_all(&dir);
                let _ = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(dir.join(LIST))
                    .and_then(|mut f| f.write_all(line_of(&w).as_bytes()));
            }
            made.listed.len() - 1
        });
        name.extend((place as u32).to_le_bytes());
        all &= place < made.made;
    }
    COUNTS[0].fetch_add(1, Ordering::Relaxed);
    if !all {
        COUNTS[1].fetch_add(1, Ordering::Relaxed);
        name.extend(run().to_le_bytes());
    }
    name
}

/// A number of this run's own.
fn run() -> u128 {
    static RUN: OnceLock<u128> = OnceLock::new();
    *RUN.get_or_init(|| std::time::UNIX_EPOCH.elapsed().map_or(0, |t| t.as_nanos()) ^ u128::from(std::process::id()) << 96)
}

/// For the frame-rate line, every 5 s with the switch on: pipelines made or
/// loaded whose static samplers were not all made at start.
pub(crate) fn line() {
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    if MADE.get().is_none() {
        return;
    }
    {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(5)) {
            return;
        }
        *last = Some(std::time::Instant::now());
    }
    let [asked, not_made, added] = COUNTS.each_ref().map(|c| c.swap(0, Ordering::Relaxed));
    tracing::info!(
        "static samplers (VICTORY_SAMPLER_ORDER=1), the last 5 s: {not_made} pipelines made or loaded whose static samplers \
         were not all made at start, of {asked} with static samplers; {added} samplers new to the list, added for the next run"
    );
}

/// A root signature with the one static sampler `w`.
fn root_with(device: &ID3D12Device, w: &Words) -> windows::core::Result<ID3D12RootSignature> {
    let sampler = D3D12_STATIC_SAMPLER_DESC {
        Filter: D3D12_FILTER(w[0] as i32),
        AddressU: D3D12_TEXTURE_ADDRESS_MODE(w[1] as i32),
        AddressV: D3D12_TEXTURE_ADDRESS_MODE(w[2] as i32),
        AddressW: D3D12_TEXTURE_ADDRESS_MODE(w[3] as i32),
        MipLODBias: f32::from_bits(w[4]),
        MaxAnisotropy: w[5],
        ComparisonFunc: D3D12_COMPARISON_FUNC(w[6] as i32),
        BorderColor: D3D12_STATIC_BORDER_COLOR(w[7] as i32),
        MinLOD: f32::from_bits(w[8]),
        MaxLOD: f32::from_bits(w[9]),
        ShaderRegister: 0,
        RegisterSpace: 0,
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    };
    let desc = D3D12_ROOT_SIGNATURE_DESC { NumStaticSamplers: 1, pStaticSamplers: &sampler, ..Default::default() };
    // SAFETY: the description points at `sampler`, which lives through the
    // call; the blob is read before it is released.
    unsafe {
        let mut blob: Option<ID3DBlob> = None;
        D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?;
        let blob = blob.ok_or_else(windows::core::Error::empty)?;
        let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        device.CreateRootSignature(0, bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The list reads back as written, in its order, a line that is not ten
    /// words and a repeated one left out.
    #[test]
    fn the_list_reads_back_in_its_order() {
        let a: Words = [0x15, 3, 3, 3, 0, 1, 1, 0, 0, 0x7f7f_ffff];
        let b: Words = [0x55, 1, 1, 1, 0xbf00_0000, 16, 8, 2, 0, 0x4140_0000];
        let text = [line_of(&b), "1 2 3\n".to_owned(), line_of(&a), line_of(&b), "zz 1 1 1 1 1 1 1 1 1\n".to_owned()].concat();
        assert_eq!(parse(&text), [b, a]);
        let desc = D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER(0x55),
            AddressU: D3D12_TEXTURE_ADDRESS_MODE(1),
            AddressV: D3D12_TEXTURE_ADDRESS_MODE(1),
            AddressW: D3D12_TEXTURE_ADDRESS_MODE(1),
            MipLODBias: -0.5,
            MaxAnisotropy: 16,
            ComparisonFunc: D3D12_COMPARISON_FUNC(8),
            BorderColor: D3D12_STATIC_BORDER_COLOR(2),
            MinLOD: 0.0,
            MaxLOD: 12.0,
            ShaderRegister: 3,
            RegisterSpace: 7,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
        };
        assert_eq!(words(&desc), b);
    }
}
