//! Code patches that make the title draw less (`VICTORY_TITLE_PATCH=name=value,...`, each off
//! unless named): places in its code where a setting is read or a constant stored, changed at
//! load. Unlike `title_quality` (members of the settings object), these change code, so nothing
//! of them reaches `settings.xml` and the title cannot apply them away.
//!
//! | Name | Takes | What changes (game_scarlett_master.exe 1.0.2.1, image offsets) |
//! |---|---|---|
//! | `cascades` | 1 to 3 | the sun's active shadow cascade count (`mov dword [+0x84dce38], 4` at +0x5705b63, its only store) |
//! | `shadowDistance` | low, min | the extended and the 4-cascade shadow distances read as 0 (+0x5ad09fd, +0x5ad0a66) |
//! | `shadowSize` | 512, 768, 1024, 1280, 1536, 2048 | a sun cascade's size in pixels (`GetShadowMapResolution`, +0x1ce8bb0; the title's tiers 1536, 1280, 2048, 4096) |
//! | `grassShadows` | 0, off | the apply hands 0 to the grass shadow setter (+0x22436f4; `shadowGrassShadows`, settings +0x154) |
//! | `shadowExtras` | 0, off | alpha-tinted and particle shadows off (settings +0x150 and +0x159 read as 0 at +0x5ad0a73) |
//! | `worldDistance` | 0.05 to 1 | the squared world LOD0/1/2 distances times the value squared (+0x4fd06cb, 65 bytes) |
//! | `foliageTier` | 0, low | the foliage distance tier 0 (the apply's call at +0x224370a; settings +0x180, `imposterQuality`) |
//! | `treeTessellation` | 0, off | tree tessellation off (+0x22436e9; settings +0x17c) |
//! | `lowTessellation` | 1, on | `tessellation` and `deepsurfaceQuality` handed 0 (+0x2243738) |
//! | `vehicleLodBias` | -2 to 4 | the vehicle LOD bias stored as asked instead of the setting's (+0x2243720, global +0x8fe0850; the title's own 0; higher picks lower vehicle models sooner) |
//! | `streamHold` | on (3), 1 to 6 | streamed tiles nobody touches are let go after 2^k times their time limit instead of once it passes (the expiry test +0x4e467d0 of the sweep over the request maps +0x7129070 and +0x7129080; 500 ms becomes 4 s at 3); a saturated age still lets go |
//!
//! Most places are in the settings apply (+0x22434a0, whose prologue `title_quality` may also
//! patch; these lie well behind it): a member of the settings is loaded into the register its
//! setter is handed, and the load becomes a constant. The others are code that reads the live
//! settings later, or stores a constant. Every place of a switch is compared byte for byte
//! before anything of that switch is written; a switch with a place that differs is left
//! alone and said so (a WARN naming the place). The globals were checked against the code
//! that uses them: +0x84dce38 and +0x8fe0850 have one store each in the image, the two above.
//!
//! The places and the replacement code are bogdy beta.22's (`render_tiers.rs` and
//! `detail.rs`, after VIctory-xmem `95966c7` and `df5e808`, GPL-3.0-or-later), checked here
//! again against the executable and written again in this crate's style.

/// A place in the title's code: its image offset, what it is, and the bytes the title has
/// there. The replacement goes at its start and is never longer.
#[derive(Debug)]
pub struct Site {
    pub at: usize,
    pub what: &'static str,
    pub bytes: &'static [u8],
}

/// +0x1ce8bb0, `GetShadowMapResolution`'s start: `push rsi ; push rdi ; push rbx ;
/// sub rsp, 20h ; mov esi, 400h ; cmp edx, 3 ; ja +0dh ; mov eax, edx ; lea r10, [tiers] ;
/// mov esi, [r10+rax*4] ; mov rdi, [rsp+60h]`.
pub const SHADOW_SIZE: Site = Site {
    at: 0x1ce_8bb0,
    what: "sun shadow cascade size",
    bytes: &[
        0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20, 0xbe, 0x00, 0x04, 0x00, 0x00, 0x83, 0xfa, 0x03, 0x77, 0x0d, 0x89, 0xd0, 0x4c, 0x8d, 0x15,
        0x2e, 0x64, 0x6f, 0x04, 0x41, 0x8b, 0x34, 0x82, 0x48, 0x8b, 0x7c, 0x24, 0x60,
    ],
};

/// +0x5705b63: `mov dword [+0x84dce38], 4`, the active sun shadow cascade count.
pub const CASCADES: Site = Site { at: 0x570_5b63, what: "sun shadow cascade count", bytes: &[0xc7, 0x05, 0xcb, 0x72, 0xdd, 0x02, 0x04, 0x00, 0x00, 0x00] };

/// +0x5ad09fd: `vmovss xmm0, [rsi+1c4h]`, the extended shadow distance.
pub const SHADOW_DISTANCE_EXTENDED: Site = Site { at: 0x5ad_09fd, what: "extended shadow distance", bytes: &[0xc5, 0xfa, 0x10, 0x86, 0xc4, 0x01, 0x00, 0x00] };

/// +0x5ad0a66: `vmovss xmm0, [rsi+0bch]`, the 4-cascade shadow distance.
pub const SHADOW_DISTANCE_CASCADES: Site = Site { at: 0x5ad_0a66, what: "4-cascade shadow distance", bytes: &[0xc5, 0xfa, 0x10, 0x86, 0xbc, 0x00, 0x00, 0x00] };

/// +0x22436f4: `mov ecx, [rsi+154h]` (`shadowGrassShadows`) ; `call +0x58cb810` (which keeps
/// `min(ecx, 1)`).
pub const GRASS_SHADOWS: Site = Site { at: 0x224_36f4, what: "grass shadows", bytes: &[0x8b, 0x8e, 0x54, 0x01, 0x00, 0x00, 0xe8, 0x11, 0x81, 0x68, 0x03] };

/// +0x5ad0a73: `mov cl, [rsi+150h]` ; `call` ; `mov [..], al` ; `xor r9d, r9d` ;
/// `mov al, [rsi+159h]` ; `mov [..], al` (alpha-tinted and particle shadows).
pub const SHADOW_EXTRAS: Site = Site {
    at: 0x5ad_0a73,
    what: "alpha-tinted and particle shadows",
    bytes: &[
        0x8a, 0x8e, 0x50, 0x01, 0x00, 0x00, 0xe8, 0xf2, 0x4e, 0x53, 0xfa, 0x88, 0x05, 0xa1, 0xc3, 0xa0, 0x02, 0x45, 0x31, 0xc9, 0x8a, 0x86,
        0x59, 0x01, 0x00, 0x00, 0x88, 0x05, 0xa1, 0xc3, 0xa0, 0x02,
    ],
};

/// +0x22436e9: `mov cl, [rsi+17ch]` (`treeTessellationEnabled`) ; `call`.
pub const TREE_TESSELLATION: Site = Site { at: 0x224_36e9, what: "tree tessellation", bytes: &[0x8a, 0x8e, 0x7c, 0x01, 0x00, 0x00, 0xe8, 0x8c, 0x82, 0xc7, 0x03] };

/// +0x224370a: `mov ecx, [rsi+180h]` (the foliage distance tier) ; `call`.
pub const FOLIAGE_TIER: Site = Site { at: 0x224_370a, what: "foliage distance tier", bytes: &[0x8b, 0x8e, 0x80, 0x01, 0x00, 0x00, 0xe8, 0xbb, 0x41, 0xc7, 0x03] };

/// +0x2243738: `mov ecx, [rsi+80h]` (`tessellation`) ; `mov edx, [rsi+0b8h]`
/// (`deepsurfaceQuality`) ; `call`.
pub const LOW_TESSELLATION: Site = Site {
    at: 0x224_3738,
    what: "tessellation and deep surface quality",
    bytes: &[0x8b, 0x8e, 0x80, 0x00, 0x00, 0x00, 0x8b, 0x96, 0xb8, 0x00, 0x00, 0x00, 0xe8, 0xb7, 0x42, 0x3c, 0x00],
};

/// +0x2243720: `vmovss xmm0, [rsi+184h]` (`vehicleLodBias`) ; `call +0x5eef340`
/// (`vmovss [+0x8fe0850], xmm0 ; ret`).
pub const VEHICLE_LOD_BIAS: Site = Site { at: 0x224_3720, what: "vehicle LOD bias", bytes: &[0xc5, 0xfa, 0x10, 0x86, 0x84, 0x01, 0x00, 0x00, 0xe8, 0x13, 0xbc, 0xca, 0x03] };

/// The vehicle LOD bias's global, the one its setter writes.
pub const VEHICLE_LOD_BIAS_GLOBAL: usize = 0x8fe_0850;

/// The three world LOD distances (f32), filled at run time.
const WORLD_LOD_TABLE: usize = 0x745_3e24;

/// +0x4fd06cb: `[rax+4i] = table[i]^2 * xmm0` for the world LOD0/1/2 distances, `rax` from
/// `[rdi]` (65 bytes; the function returns right after).
pub const WORLD_DISTANCE: Site = Site {
    at: 0x4fd_06cb,
    what: "world LOD distances",
    bytes: &[
        0xc5, 0xfa, 0x10, 0x0d, 0x51, 0x37, 0x48, 0x02, 0x48, 0x8b, 0x07, 0xc5, 0xf2, 0x59, 0xc9, 0xc5, 0xf2, 0x59, 0xc8, 0xc5, 0xfa, 0x11,
        0x08, 0xc5, 0xfa, 0x10, 0x0d, 0x3e, 0x37, 0x48, 0x02, 0xc5, 0xf2, 0x59, 0xc9, 0xc5, 0xf2, 0x59, 0xc8, 0xc5, 0xfa, 0x11, 0x48, 0x04,
        0xc5, 0xfa, 0x10, 0x0d, 0x2d, 0x37, 0x48, 0x02, 0xc5, 0xf2, 0x59, 0xc9, 0xc5, 0xf2, 0x59, 0xc0, 0xc5, 0xfa, 0x11, 0x40, 0x08,
    ],
};

/// +0x4e467d0, the sweep's expiry test (`cmp cx, dx ; setae al ; ret`, `cx` a request's age in
/// ms, `dx` its limit, both zero-extended by the one caller, +0x4e464df) and the 9 `int3` behind
/// it up to the next function (+0x4e467e0).
pub const STREAM_HOLD: Site = Site {
    at: 0x4e4_67d0,
    what: "streamed tile hold",
    bytes: &[0x66, 0x39, 0xd1, 0x0f, 0x93, 0xc0, 0xc3, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc],
};

/// What goes at [`STREAM_HOLD`] for `k` (16 bytes): `shl edx, k ; cmp cx, -1 ;
/// cmove ecx, edx ; cmp ecx, edx ; setae al ; ret`: the age against the limit times 2^k, and an
/// age stuck at 0xffff (where the title's aging stops) taken as reached.
pub fn stream_hold_code(k: u8) -> Vec<u8> {
    vec![0xc1, 0xe2, k, 0x66, 0x83, 0xf9, 0xff, 0x0f, 0x44, 0xca, 0x39, 0xd1, 0x0f, 0x93, 0xc0, 0xc3]
}

/// Every place, for the tests that keep them apart.
pub const SITES: [&Site; 12] = [
    &SHADOW_SIZE,
    &CASCADES,
    &SHADOW_DISTANCE_EXTENDED,
    &SHADOW_DISTANCE_CASCADES,
    &GRASS_SHADOWS,
    &SHADOW_EXTRAS,
    &TREE_TESSELLATION,
    &FOLIAGE_TIER,
    &LOW_TESSELLATION,
    &VEHICLE_LOD_BIAS,
    &WORLD_DISTANCE,
    &STREAM_HOLD,
];

/// The names the switch takes, as the table above has them.
pub const NAMES: [&str; 11] = [
    "cascades",
    "shadowDistance",
    "shadowSize",
    "grassShadows",
    "shadowExtras",
    "worldDistance",
    "foliageTier",
    "treeTessellation",
    "lowTessellation",
    "vehicleLodBias",
    "streamHold",
];

/// A switch asked for: its name, the value for the log, and each place with its new code.
#[derive(Debug)]
pub struct Change {
    pub name: &'static str,
    pub value: String,
    pub places: Vec<(&'static Site, Vec<u8>)>,
}

/// `rel32` from the end of an instruction at `end` to `to`.
fn rel(end: usize, to: usize) -> Option<[u8; 4]> {
    Some(i32::try_from(to as i64 - end as i64).ok()?.to_le_bytes())
}

/// A name as asked: case and underscores ignored (`world_distance` is `worldDistance`).
fn same_name(asked: &str, name: &str) -> bool {
    let asked = asked.chars().filter(|c| *c != '_');
    asked.map(|c| c.to_ascii_lowercase()).eq(name.chars().map(|c| c.to_ascii_lowercase()))
}

/// `value` in lower case is one of `words`.
fn one_of(value: &str, words: &[&str]) -> bool {
    words.contains(&value.to_ascii_lowercase().as_str())
}

/// The site's bytes with its first load (`mov ecx, [rsi+n]`, 6 bytes) made `mov ecx, value ; nop`.
fn ecx_constant(site: &Site, value: u32) -> Vec<u8> {
    let mut c = site.bytes.to_vec();
    c[0] = 0xb9;
    c[1..5].copy_from_slice(&value.to_le_bytes());
    c[5] = 0x90;
    c
}

/// The byte load of 6 bytes at `at` (`mov cl/al, [rsi+n]`) made `mov cl/al, 0` (`opcode` 0xb1
/// for `cl`, 0xb0 for `al`) and 4 `nop`s.
fn byte_zero(code: &mut [u8], at: usize, opcode: u8) {
    code[at..at + 6].copy_from_slice(&[opcode, 0x00, 0x90, 0x90, 0x90, 0x90]);
}

/// What goes at [`SHADOW_SIZE`] for `px` a cascade: below the title's tiers `mov esi, px ;
/// mov edx, 1 ; jmp` over the table read; at one of them `mov edx, tier ; mov eax, edx` and the
/// table read as before.
pub fn shadow_size_code(px: u32) -> Option<Vec<u8>> {
    let mut c = SHADOW_SIZE.bytes.to_vec();
    match px {
        512 | 768 | 1024 => {
            c[7] = 0xbe;
            c[8..12].copy_from_slice(&px.to_le_bytes());
            c[12..19].copy_from_slice(&[0xba, 0x01, 0x00, 0x00, 0x00, 0xeb, 0x0b]);
        }
        1280 | 1536 | 2048 => {
            let tier = match px {
                1536 => 0,
                1280 => 1,
                _ => 2,
            };
            c[12..19].copy_from_slice(&[0xba, tier, 0x00, 0x00, 0x00, 0x89, 0xd0]);
        }
        _ => return None,
    }
    Some(c)
}

/// What goes at [`WORLD_DISTANCE`] for `scale`: `mov eax, scale^2 ; vmovd xmm1, eax ;
/// vmulss xmm0, xmm0, xmm1 ; vshufps xmm0, xmm0, xmm0, 0 ; vmovups xmm1, [table] ;
/// vmulps xmm1, xmm1, xmm1 ; vmulps xmm1, xmm1, xmm0 ; mov rax, [rdi] ; vmovlps [rax], xmm1 ;
/// vextractps [rax+8], xmm1, 2`, the rest `nop`s: the three distances as the title makes them,
/// times the scale squared.
pub fn world_distance_code(scale: f32) -> Option<Vec<u8>> {
    let at = WORLD_DISTANCE.at;
    let mut c = vec![0xb8];
    c.extend((scale * scale).to_bits().to_le_bytes());
    c.extend([0xc5, 0xf9, 0x6e, 0xc8]);
    c.extend([0xc5, 0xfa, 0x59, 0xc1]);
    c.extend([0xc5, 0xf8, 0xc6, 0xc0, 0x00]);
    c.extend([0xc5, 0xf8, 0x10, 0x0d]);
    c.extend(rel(at + c.len() + 4, WORLD_LOD_TABLE)?);
    c.extend([0xc5, 0xf0, 0x59, 0xc9]);
    c.extend([0xc5, 0xf0, 0x59, 0xc8]);
    c.extend([0x48, 0x8b, 0x07]);
    c.extend([0xc5, 0xf8, 0x13, 0x08]);
    c.extend([0xc4, 0xe3, 0x79, 0x17, 0x48, 0x08, 0x02]);
    c.resize(WORLD_DISTANCE.bytes.len(), 0x90);
    Some(c)
}

/// What goes at [`VEHICLE_LOD_BIAS`] (13 bytes): `mov dword [+0x8fe0850], bias` and `nop`s, the
/// setter not called.
pub fn vehicle_lod_bias_code(bias: f32) -> Option<Vec<u8>> {
    let mut c = vec![0xc7, 0x05];
    // The displacement counts from the end of the instruction, past its four bytes of value.
    c.extend(rel(VEHICLE_LOD_BIAS.at + 10, VEHICLE_LOD_BIAS_GLOBAL)?);
    c.extend(bias.to_bits().to_le_bytes());
    c.resize(VEHICLE_LOD_BIAS.bytes.len(), 0x90);
    Some(c)
}

/// A number in `from..=to`, or why not.
fn number(item: &str, value: &str, from: f32, to: f32) -> Result<f32, String> {
    match value.parse::<f32>() {
        Ok(v) if v.is_finite() && (from..=to).contains(&v) => Ok(v),
        _ => Err(format!("{item}: expected a number from {from} to {to}")),
    }
}

/// The change of the switch `name` (one of [`NAMES`]) at `value`, or why not.
fn change(name: &'static str, item: &str, value: &str) -> Result<Change, String> {
    let one = |site: &'static Site, code: Vec<u8>, shown: &str| Change { name, value: shown.to_owned(), places: vec![(site, code)] };
    let words = |words: &[&str]| if one_of(value, words) { Ok(()) } else { Err(format!("{item}: expected {}", words.join(" or "))) };
    Ok(match name {
        "cascades" => {
            let n: u32 = value.parse().ok().filter(|n| (1..=3).contains(n)).ok_or_else(|| format!("{item}: expected 1, 2 or 3 (the title's own is 4)"))?;
            let mut code = CASCADES.bytes.to_vec();
            code[6..10].copy_from_slice(&n.to_le_bytes());
            one(&CASCADES, code, &n.to_string())
        }
        "shadowDistance" => {
            words(&["low", "min"])?;
            // vxorps xmm0, xmm0, xmm0 ; 4 nops
            let zero = vec![0xc5, 0xf8, 0x57, 0xc0, 0x90, 0x90, 0x90, 0x90];
            Change { name, value: "0 (low)".into(), places: vec![(&SHADOW_DISTANCE_EXTENDED, zero.clone()), (&SHADOW_DISTANCE_CASCADES, zero)] }
        }
        "shadowSize" => {
            let px: u32 = value.parse().map_err(|_| format!("{item}: expected 512, 768, 1024, 1280, 1536 or 2048"))?;
            let code = shadow_size_code(px).ok_or_else(|| format!("{item}: expected 512, 768, 1024, 1280, 1536 or 2048"))?;
            one(&SHADOW_SIZE, code, &format!("{px} px"))
        }
        "grassShadows" => {
            words(&["0", "off"])?;
            one(&GRASS_SHADOWS, ecx_constant(&GRASS_SHADOWS, 0), "off")
        }
        "shadowExtras" => {
            words(&["0", "off"])?;
            let mut code = SHADOW_EXTRAS.bytes.to_vec();
            byte_zero(&mut code, 0, 0xb1);
            byte_zero(&mut code, 20, 0xb0);
            one(&SHADOW_EXTRAS, code, "off")
        }
        "worldDistance" => {
            let s = number(item, value, 0.05, 1.0)?;
            let code = world_distance_code(s).ok_or_else(|| format!("{item}: out of reach"))?;
            one(&WORLD_DISTANCE, code, &format!("{s}"))
        }
        "foliageTier" => {
            words(&["0", "low"])?;
            one(&FOLIAGE_TIER, ecx_constant(&FOLIAGE_TIER, 0), "0")
        }
        "treeTessellation" => {
            words(&["0", "off"])?;
            let mut code = TREE_TESSELLATION.bytes.to_vec();
            byte_zero(&mut code, 0, 0xb1);
            one(&TREE_TESSELLATION, code, "off")
        }
        "lowTessellation" => {
            words(&["1", "on"])?;
            let mut code = LOW_TESSELLATION.bytes.to_vec();
            code[0..6].copy_from_slice(&[0xb9, 0x00, 0x00, 0x00, 0x00, 0x90]);
            code[6..12].copy_from_slice(&[0xba, 0x00, 0x00, 0x00, 0x00, 0x90]);
            one(&LOW_TESSELLATION, code, "0, 0")
        }
        "vehicleLodBias" => {
            let b = number(item, value, -2.0, 4.0)?;
            let code = vehicle_lod_bias_code(b).ok_or_else(|| format!("{item}: out of reach"))?;
            one(&VEHICLE_LOD_BIAS, code, &format!("{b}"))
        }
        "streamHold" => {
            let k: u8 = if one_of(value, &["on"]) {
                3
            } else {
                value.parse().ok().filter(|k| (1..=6).contains(k)).ok_or_else(|| format!("{item}: expected on (3) or 1 to 6"))?
            };
            one(&STREAM_HOLD, stream_hold_code(k), &format!("{k} (limits times {})", 1u32 << k))
        }
        _ => return Err(format!("{name}: not one of the patches offered")),
    })
}

/// `name=value,name=value` (names as in [`NAMES`], case and underscores ignored; the last of
/// the same name wins): the changes, or why not. One item not taken refuses the whole switch.
pub fn parse(spec: &str) -> Result<Vec<Change>, String> {
    let mut changes: Vec<Change> = Vec::new();
    for item in spec.split([',', ';']).map(str::trim).filter(|s| !s.is_empty()) {
        let (name, value) = item.split_once('=').ok_or_else(|| format!("{item}: expected name=value"))?;
        let (name, value) = (name.trim(), value.trim());
        let name = NAMES.iter().copied().find(|n| same_name(name, n)).ok_or_else(|| format!("{name}: not one of the patches offered"))?;
        let change = change(name, item, value)?;
        changes.retain(|c| c.name != change.name);
        changes.push(change);
    }
    if changes.is_empty() {
        return Err("nothing asked".into());
    }
    Ok(changes)
}

/// `VICTORY_TITLE_PATCH`: the changes asked for, `None` if unset or malformed (said why).
pub fn asked() -> Option<Vec<Change>> {
    let spec = std::env::var("VICTORY_TITLE_PATCH").ok()?;
    match parse(&spec) {
        Ok(changes) => Some(changes),
        Err(why) => {
            eprintln!("VIctory: VICTORY_TITLE_PATCH={spec}: {why} (nothing changed; offered: {})", NAMES.join(", "));
            tracing::error!(spec, why, "title patch: VICTORY_TITLE_PATCH refused, nothing changed");
            None
        }
    }
}

/// What became of a switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Patched {
    Done,
    /// The title's bytes at this place (image offset) are not the ones expected: the switch
    /// left alone.
    Differs(usize),
    Failed(&'static str),
}

/// Makes `change` in the image of `size` bytes at `base` if every place of it holds the
/// title's expected bytes; otherwise writes nothing.
///
/// # Safety
/// The image stays mapped and no thread runs its code yet.
#[cfg(windows)]
pub unsafe fn patch(base: usize, size: usize, change: &Change) -> Patched {
    use crate::constant_ring::{matches, write_code};
    for (site, code) in &change.places {
        if code.len() > site.bytes.len() {
            return Patched::Failed("the replacement is longer than the place");
        }
        // SAFETY: as the caller says.
        match unsafe { matches(base, size, site.at, site.bytes) } {
            Err(why) => return Patched::Failed(why),
            Ok(false) => return Patched::Differs(site.at),
            Ok(true) => {}
        }
    }
    for (site, code) in &change.places {
        // SAFETY: compared above, code no thread runs yet.
        if let Err(why) = unsafe { write_code(base + site.at, code) } {
            return Patched::Failed(why);
        }
    }
    Patched::Done
}

/// Reads the switch and makes the changes asked for, a line each in the log.
///
/// # Safety
/// The image of `size` bytes at `base` stays mapped and no thread runs its code yet.
#[cfg(windows)]
pub unsafe fn apply_asked(base: usize, size: usize) {
    let Some(changes) = asked() else {
        return;
    };
    for change in &changes {
        let at = change.places.iter().map(|(s, _)| format!("{:#x}", s.at)).collect::<Vec<_>>().join(", ");
        let what = change.places.iter().map(|(s, _)| s.what).collect::<Vec<_>>().join(" and ");
        // SAFETY: as the caller says.
        match unsafe { patch(base, size, change) } {
            Patched::Done => {
                println!("title patch: {}={} ({what})", change.name, change.value);
                tracing::info!(at = %at, value = %change.value, "title patch: {} changed at title+{at}: {what} (VICTORY_TITLE_PATCH)", change.name);
            }
            Patched::Differs(place) => {
                println!("title patch: {} not made (title+{place:#x} is not the expected code; another build?)", change.name);
                tracing::warn!(place = format_args!("{place:#x}"), "title patch: {} left alone: the title's bytes at title+{place:#x} ({what}) are not the ones expected (another build?)", change.name);
            }
            Patched::Failed(why) => tracing::warn!(at = %at, why, "title patch: {} left alone ({what})", change.name),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_patch_names_and_values_are_parsed() {
        let c = parse("cascades=3, shadow_distance=LOW,worldDistance=0.8; vehicleLodBias=0.5").unwrap();
        let names: Vec<_> = c.iter().map(|c| c.name).collect();
        assert_eq!(names, ["cascades", "shadowDistance", "worldDistance", "vehicleLodBias"]);
        assert_eq!(c[0].places[0].1[6..10], 3u32.to_le_bytes());
        assert_eq!(c[1].places.len(), 2, "both shadow distances");
        // The last of the same name wins.
        let c = parse("cascades=3,cascades=2").unwrap();
        assert_eq!((c.len(), c[0].value.as_str()), (1, "2"));
        // Every switch at a value it takes.
        let all = "cascades=1,shadowDistance=min,shadowSize=512,grassShadows=off,shadowExtras=0,worldDistance=0.05,foliageTier=low,treeTessellation=0,lowTessellation=on,vehicleLodBias=-2,streamHold=on";
        assert_eq!(parse(all).unwrap().len(), NAMES.len());
        assert_eq!(parse("worldDistance=1").unwrap().len(), 1, "1, the title's own distance, is taken");
        for px in [512, 768, 1024, 1280, 1536, 2048] {
            assert!(parse(&format!("shadowSize={px}")).is_ok(), "{px}");
        }
    }

    #[test]
    fn title_patch_values_not_taken_are_refused() {
        for bad in [
            "",
            "cascades",
            "cascades=0",
            "cascades=4",
            "cascades=x",
            "shadowDistance=off",
            "shadowSize=4096",
            "shadowSize=600",
            "grassShadows=1",
            "shadowExtras=on",
            "worldDistance=0.04",
            "worldDistance=1.5",
            "worldDistance=nan",
            "foliageTier=1",
            "treeTessellation=1",
            "lowTessellation=0",
            "vehicleLodBias=4.5",
            "vehicleLodBias=inf",
            "streamHold=0",
            "streamHold=7",
            "streamHold=off",
            "shadows=1",
            // One bad item refuses the whole switch.
            "cascades=3,worldDistance=2",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        assert!(parse("noSuch=1").unwrap_err().contains("not one of"));
        assert!(parse("cascades=4").unwrap_err().contains("cascades=4"));
    }

    #[test]
    fn title_patch_codes_fit_their_places() {
        let all = "cascades=1,shadowDistance=low,shadowSize=1024,grassShadows=0,shadowExtras=0,worldDistance=0.5,foliageTier=0,treeTessellation=0,lowTessellation=1,vehicleLodBias=1,streamHold=2";
        let mut seen = Vec::new();
        for c in parse(all).unwrap() {
            for (site, code) in &c.places {
                assert_eq!(code.len(), site.bytes.len(), "{}", site.what);
                assert_ne!(code.as_slice(), site.bytes, "{}", site.what);
                seen.push(site.at);
            }
        }
        seen.sort_unstable();
        seen.dedup();
        assert_eq!(seen.len(), SITES.len(), "each place once");
        // Loads made constants keep the call behind them.
        for site in [&GRASS_SHADOWS, &FOLIAGE_TIER] {
            assert_eq!(site.bytes[..2], [0x8b, 0x8e], "mov ecx, [rsi+disp32]: {}", site.what);
            let c = ecx_constant(site, 0);
            assert_eq!(c[..6], [0xb9, 0, 0, 0, 0, 0x90]);
            assert_eq!(c[6..], site.bytes[6..]);
        }
        assert_eq!(TREE_TESSELLATION.bytes[..2], [0x8a, 0x8e], "mov cl, [rsi+disp32]");
        assert_eq!(SHADOW_EXTRAS.bytes[20..22], [0x8a, 0x86], "mov al, [rsi+disp32]");
    }

    #[test]
    fn title_patch_places_are_apart_from_each_other_and_the_apply_prologue() {
        let prologue = (crate::title_quality::TITLE.apply_at, crate::title_quality::PROLOGUE.len());
        let all: Vec<(usize, usize)> = SITES.iter().map(|s| (s.at, s.bytes.len())).chain([prologue]).collect();
        for (i, a) in all.iter().enumerate() {
            for b in &all[i + 1..] {
                assert!(a.0 + a.1 <= b.0 || b.0 + b.1 <= a.0, "{a:x?} and {b:x?}");
            }
        }
    }

    #[test]
    fn title_patch_stores_reach_the_titles_globals() {
        // The title's own cascade store: mov dword [rip+d], 4 reaches +0x84dce38.
        let d = i32::from_le_bytes(CASCADES.bytes[2..6].try_into().unwrap());
        assert_eq!((CASCADES.at + 10) as i64 + i64::from(d), 0x84d_ce38);
        // The bias stored where its setter stores it.
        let c = vehicle_lod_bias_code(0.5).unwrap();
        assert_eq!(c[..2], [0xc7, 0x05]);
        let d = i32::from_le_bytes(c[2..6].try_into().unwrap());
        assert_eq!((VEHICLE_LOD_BIAS.at + 10) as i64 + i64::from(d), VEHICLE_LOD_BIAS_GLOBAL as i64);
        assert_eq!(f32::from_le_bytes(c[6..10].try_into().unwrap()), 0.5);
        assert!(c[10..].iter().all(|&b| b == 0x90));
        let call = i32::from_le_bytes(VEHICLE_LOD_BIAS.bytes[9..13].try_into().unwrap());
        assert_eq!((VEHICLE_LOD_BIAS.at + 13) as i64 + i64::from(call), 0x5ee_f340, "the setter");
        // The world distances read from the same table the title reads, at +0, +4, +8.
        for (i, end) in [8usize, 31, 52].into_iter().enumerate() {
            let d = i32::from_le_bytes(WORLD_DISTANCE.bytes[end - 4..end].try_into().unwrap());
            assert_eq!((WORLD_DISTANCE.at + end) as i64 + i64::from(d), (WORLD_LOD_TABLE + 4 * i) as i64);
        }
        let c = world_distance_code(0.5).unwrap();
        assert_eq!(f32::from_le_bytes(c[1..5].try_into().unwrap()), 0.25);
        let d = i32::from_le_bytes(c[22..26].try_into().unwrap());
        assert_eq!((WORLD_DISTANCE.at + 26) as i64 + i64::from(d), WORLD_LOD_TABLE as i64);
        assert!(c[48..].iter().all(|&b| b == 0x90));
        // The cascade size: below the tiers the table read is jumped over to mov rdi, [rsp+60h].
        let c = shadow_size_code(768).unwrap();
        assert_eq!(u32::from_le_bytes(c[8..12].try_into().unwrap()), 768);
        assert_eq!(c[12..19], [0xba, 1, 0, 0, 0, 0xeb, 0x0b]);
        assert_eq!(c[19 + 0x0b..], [0x48, 0x8b, 0x7c, 0x24, 0x60]);
        assert_eq!(shadow_size_code(2048).unwrap()[12..19], [0xba, 2, 0, 0, 0, 0x89, 0xd0]);
        // The hold: on is 3, the shift's count in its third byte, the test's tail as the title's.
        let c = parse("streamHold=on").unwrap();
        assert_eq!(c[0].places[0].1, stream_hold_code(3));
        assert_eq!(stream_hold_code(5)[2], 5);
        assert_eq!(stream_hold_code(3)[10..], [0x39, 0xd1, 0x0f, 0x93, 0xc0, 0xc3]);
    }

    #[cfg(windows)]
    #[test]
    fn title_patch_refuses_places_whose_bytes_differ() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree};
        static ONE: Site = Site { at: 0x100, what: "first", bytes: &[1, 2, 3, 4] };
        static TWO: Site = Site { at: 0x200, what: "second", bytes: &[5, 6, 7, 8] };
        let change = |places: Vec<(&'static Site, Vec<u8>)>| Change { name: "test", value: String::new(), places };
        // SAFETY: fresh memory of our own, which nothing runs.
        unsafe {
            let image = VirtualAlloc(std::ptr::null(), 0x1000, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) as *mut u8;
            assert!(!image.is_null());
            let base = image as usize;
            let bytes = |at: usize| std::slice::from_raw_parts(image.add(at), 4).to_vec();
            std::ptr::copy_nonoverlapping(ONE.bytes.as_ptr(), image.add(0x100), 4);
            // The second place holds other bytes: nothing of the switch is written.
            std::ptr::copy_nonoverlapping([5u8, 6, 7, 9].as_ptr(), image.add(0x200), 4);
            let both = change(vec![(&ONE, vec![9, 9]), (&TWO, vec![9, 9])]);
            assert_eq!(patch(base, 0x1000, &both), Patched::Differs(0x200));
            assert_eq!(bytes(0x100), [1, 2, 3, 4]);
            assert_eq!(bytes(0x200), [5, 6, 7, 9]);
            // Both as expected: both written.
            image.add(0x203).write(8);
            assert_eq!(patch(base, 0x1000, &both), Patched::Done);
            assert_eq!((bytes(0x100), bytes(0x200)), (vec![9, 9, 3, 4], vec![9, 9, 7, 8]));
            // Made once: a second time the bytes differ.
            assert_eq!(patch(base, 0x1000, &both), Patched::Differs(0x100));
            // Outside the image, or longer than the place.
            assert!(matches!(patch(base, 0x180, &change(vec![(&TWO, vec![0])])), Patched::Failed(_)));
            assert!(matches!(patch(base, 0x1000, &change(vec![(&ONE, vec![0; 5])])), Patched::Failed(_)));
            VirtualFree(image.cast(), 0, MEM_RELEASE);
        }
    }
}
