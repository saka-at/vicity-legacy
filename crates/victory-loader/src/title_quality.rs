//! The title's quality levels the console build fixes (`VICTORY_TITLE_QUALITY`,
//! off without it): values of its settings that `settings.xml` cannot hold,
//! put in place at load.
//!
//! What the title does (game_scarlett_master.exe 1.0.2.1, image offsets;
//! docs/title-patch-candidates.md, second pass, C):
//!
//! - Its settings are one object, `rage__fwSystemSettingsCollection`: graphics
//!   at +0x10, advancedGraphics at +0x90, video at +0x1d8. The live one is
//!   +0xc98 of the settings manager (`[+0xaad3ce0]` +8), and every reader asks
//!   for it through `GetCurrentSettings`, a thunk at +0x504c1b0 (`jmp
//!   +0x504c1c0`) called from 79 functions.
//! - Most of its graphics quality levels are enums (`directionalShadowQuality`,
//!   `localShadowQuality`, `volumetricsQuality`, ...; names recovered from
//!   their joaat hashes). The build has no names for enum values, so its
//!   parser leaves them out of `settings.xml`: unlike `lodScale` or
//!   `waterReflectionResX`, editing the file cannot change them.
//! - When the settings are set (+0x1d70c40), the new values are copied into
//!   the live object and +0x22434a0 applies it: it copies members into the
//!   renderer's globals or calls their setters. Targets that depend on them
//!   are (re)made from `GetCurrentSettings()`: the sun's shadow cascades
//!   (+0xcc38a0, size from +0x1ce8bb0: `directionalShadowQuality` 0 -> 1536,
//!   1 -> 1280, 2 -> 2048, 3 -> 4096 a cascade, four cascades side by side),
//!   the local lights' shadow atlases (+0xcc1a70, tile size from +0x5ed7bd0:
//!   `localShadowQuality` 0 -> 384, 1 and 2 -> 512, 3 -> 1024; if the atlas
//!   cannot be made the title lowers the level and tries again).
//!
//! The patch: the thunk's jump goes to code of ours that calls the getter
//! and stores the levels asked for into the object it returns, and the
//! apply function's first instructions (`push rsi ; push rdi ; push rbp ;
//! push rbx ; sub rsp, 38h`) become a jump to code of ours that stores them
//! into the object being applied (`rcx`), runs those instructions and jumps
//! back. So whatever reads the settings, before or after an apply, sees the
//! same levels. The enum members ([`KNOBS`], 32-bit stores) are never
//! written back to `settings.xml`, so nothing of them outlives the run.
//!
//! Besides them a few detail members that `settings.xml` holds ([`FIELDS`]:
//! `lodScale`, `grassLod`, `smallCullThreshold` floats, `vehicleHDCount`,
//! `waterReflectionResX/Y` ints, `asyncComputeEnabled` a bool), each with a
//! sane range; values outside it are refused. Their offsets and types are
//! the title's parser metadata's (advancedGraphics at +0x90, its member
//! table at +0x6c38590, the records named by their joaat hashes; the
//! enums of [`KNOBS`] come out at their known places in the same walk), and
//! the apply function reads `lodScale` and `smallCullThreshold` as floats at
//! +0xd4 and +0x10c (`vmovss xmm0, [rsi+..]`). These ones the title would
//! write into `settings.xml` if it saved its settings during the run (its
//! menu): the value asked would then outlive the run.
//!
//! Before each store the stubs compare the member with the value asked; a
//! member that holds another value (the title's own, from its constructor or
//! `settings.xml`) is kept in a slot of ours first, and a thread says
//! "the title's old -> ours new" for every slot that changes.
//!
//! Both sites' bytes, and the getter's first bytes, are compared before
//! anything is written; another build of the title is left alone and said so.

/// A level that can be set: its name in the title's settings, its offset in
/// the settings object, and the highest value it takes.
pub struct Knob {
    pub name: &'static str,
    pub offset: usize,
    pub max: u32,
}

/// The enum members of the settings object (graphics, then advancedGraphics),
/// at their offsets from the object (game_scarlett_master.exe 1.0.2.1).
pub const KNOBS: &[Knob] = &[
    Knob { name: "ambientLightingQuality", offset: 0x44, max: 7 },
    Knob { name: "directionalShadowQuality", offset: 0x50, max: 3 },
    Knob { name: "globalIlluminationQuality", offset: 0x58, max: 7 },
    Knob { name: "hairQuality", offset: 0x60, max: 7 },
    Knob { name: "lightingQuality", offset: 0x64, max: 7 },
    Knob { name: "localShadowQuality", offset: 0x68, max: 3 },
    Knob { name: "mirrorQuality", offset: 0x6c, max: 7 },
    Knob { name: "particleQuality", offset: 0x70, max: 7 },
    Knob { name: "reflectionQuality", offset: 0x74, max: 7 },
    Knob { name: "tessellation", offset: 0x80, max: 7 },
    Knob { name: "textureQuality", offset: 0x84, max: 7 },
    Knob { name: "volumetricsQuality", offset: 0x88, max: 7 },
    Knob { name: "waterQuality", offset: 0x8c, max: 7 },
    Knob { name: "decalQuality", offset: 0xb0, max: 7 },
    Knob { name: "particleLightingQuality", offset: 0x128, max: 7 },
    Knob { name: "scatteringVolumeQuality", offset: 0x148, max: 7 },
    Knob { name: "terrainQuality", offset: 0x16c, max: 7 },
    Knob { name: "terrainShadowQuality", offset: 0x170, max: 7 },
    Knob { name: "treeQuality", offset: 0x178, max: 7 },
    Knob { name: "imposterQuality", offset: 0x180, max: 7 },
    Knob { name: "volumetricsLightingQuality", offset: 0x190, max: 7 },
    Knob { name: "waterLightingQuality", offset: 0x19c, max: 7 },
    Knob { name: "waterReflectionQuality", offset: 0x1ac, max: 7 },
    Knob { name: "waterRefractionQuality", offset: 0x1b0, max: 7 },
    Knob { name: "waterSimulationQuality", offset: 0x1b4, max: 7 },
    Knob { name: "waterTessellationQuality", offset: 0x1bc, max: 7 },
];

/// What a detail member takes, and its sane range.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Range {
    /// A 32-bit integer, from..=to.
    Int(u32, u32),
    /// A 32-bit float, from..=to.
    Float(f32, f32),
    /// A one-byte bool.
    Bool,
}

/// A detail member that `settings.xml` holds: its name in the title's
/// settings, its offset in the settings object, and what it takes.
pub struct Field {
    pub name: &'static str,
    pub offset: usize,
    pub range: Range,
}

/// The detail members offered (advancedGraphics, at their offsets from the
/// object; game_scarlett_master.exe 1.0.2.1, parser metadata: see the
/// module's text). The console's own values (`settings.xml`): true, 1.0,
/// 1.0, 1.0, 2, 512, 256.
///
/// `shadowGrassShadows` and `vehicleLodBias` are two more the apply reads
/// (`mov ecx, [rsi+154h]` at +0x22436f4 for the grass shadow setter, which
/// keeps `min(value, 1)`; `vmovss xmm0, [rsi+184h]` at +0x2243720 for the
/// vehicle LOD bias's setter, `vmovss [+0x8fe0850], xmm0`); the title's own
/// are 1 and 0. Higher bias picks lower vehicle models sooner. (Their places
/// after bogdy beta.22's `detail.rs` and `render_tiers.rs`, from VIctory-xmem,
/// GPL-3.0-or-later.)
pub const FIELDS: &[Field] = &[
    Field { name: "asyncComputeEnabled", offset: 0xa0, range: Range::Bool },
    Field { name: "grassLod", offset: 0xc8, range: Range::Float(0.25, 1.5) },
    Field { name: "lodScale", offset: 0xd4, range: Range::Float(0.5, 1.5) },
    Field { name: "smallCullThreshold", offset: 0x10c, range: Range::Float(0.0, 4.0) },
    Field { name: "shadowGrassShadows", offset: 0x154, range: Range::Int(0, 1) },
    Field { name: "vehicleLodBias", offset: 0x184, range: Range::Float(0.0, 4.0) },
    Field { name: "vehicleHDCount", offset: 0x18c, range: Range::Int(0, 8) },
    Field { name: "waterReflectionResX", offset: 0x1a0, range: Range::Int(128, 2048) },
    Field { name: "waterReflectionResY", offset: 0x1a4, range: Range::Int(64, 1024) },
];

/// The renderer's globals the apply makes of the detail members, for the
/// log's proof line (`victory_hle::title_settings`): a name, the image
/// offset and how it is shown. Their writers in the image (rip-relative
/// stores, all of them): the scale +0xa15e200 by the apply (+0x2243615),
/// the title's LOD start-up (+0x1df5050, 1.0 into four floats) and a reset
/// (+0x5c7c858, 0 into eight); the distance in metres +0x6b520b0 only by
/// +0x5edec06, which the apply calls (`clamp(scale, 0, 1) * 950 + 50`; the
/// tunables load at +0x578952b stores to +0x6b520ac beside it, not to it);
/// the small-object cull +0x684984c only by the apply (+0x224365c); the
/// vehicle LOD bias +0x8fe0850 only by its setter; the sun's cascade count
/// +0x84dce38 only by `mov dword [..], 4` at +0x5705b63.
pub const GLOBALS: &[(&str, usize, Kind)] = &[
    ("scale", 0xa15_e200, Kind::Float),
    ("distanceMetres", 0x6b5_20b0, Kind::Float),
    ("smallCull", 0x684_984c, Kind::Float),
    ("vehicleLodBias", 0x8fe_0850, Kind::Float),
    ("sunCascades", 0x84d_ce38, Kind::Int),
];

/// The scale's and the distance's globals (see [`GLOBALS`]).
pub const SCALE_GLOBAL: usize = 0xa15_e200;
pub const DISTANCE_GLOBAL: usize = 0x6b5_20b0;

/// The distance in metres the title makes of a `lodScale`.
pub fn metres(scale: f32) -> f32 {
    scale.clamp(0.0, 1.0) * 950.0 + 50.0
}

/// `name=value` for each of [`GLOBALS`] in the image at `base`, from
/// `read(address, bytes)` (`?` where unread).
pub fn show_globals(base: usize, read: impl Fn(usize, usize) -> Option<u64>) -> String {
    GLOBALS
        .iter()
        .map(|&(name, at, kind)| {
            let shown = read(base + at, 4).map(|v| Store { offset: 0, value: v as u32, kind }.show(v as u32));
            format!("{name}={}", shown.unwrap_or_else(|| "?".into()))
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Whether the `lodScale` asked in `spec` (`VICTORY_TITLE_QUALITY`) is in
/// force by the globals at `base`: `None` if none asked or unread; else
/// whether the scale and the distance are both the asked value's, and a
/// word on each.
pub fn lod_scale_in_force(spec: &str, base: usize, read: impl Fn(usize, usize) -> Option<u64>) -> Option<(bool, String)> {
    let stores = parse(spec).ok()?;
    let s = stores.iter().find(|s| s.offset == 0xd4).map(|s| f32::from_bits(s.value))?;
    let scale = f32::from_bits(read(base + SCALE_GLOBAL, 4)? as u32);
    let metres_now = f32::from_bits(read(base + DISTANCE_GLOBAL, 4)? as u32);
    let both = (scale - s).abs() < 1e-4 && (metres_now - metres(s)).abs() < 0.05;
    Some((both, format!("scale {scale} (asked {s}), distance {metres_now} m (asked {} m)", metres(s))))
}

/// How a stored value is held and shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// An enum level ([`KNOBS`]) or an integer: 4 bytes.
    Int,
    /// A float, its bits: 4 bytes.
    Float,
    /// A bool: 1 byte.
    Bool,
}

/// A store: the member's offset in the settings object, its value (a
/// float's bits; a bool 0 or 1) and how it is held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Store {
    pub offset: usize,
    pub value: u32,
    pub kind: Kind,
}

impl Store {
    /// A level of [`KNOBS`].
    pub const fn level(offset: usize, value: u32) -> Self {
        Self { offset, value, kind: Kind::Int }
    }

    /// The member's bytes.
    fn size(&self) -> usize {
        if self.kind == Kind::Bool { 1 } else { 4 }
    }

    /// `bits` as this member's value.
    pub fn show(&self, bits: u32) -> String {
        match self.kind {
            Kind::Int => bits.to_string(),
            Kind::Float => format!("{}", f32::from_bits(bits)),
            Kind::Bool => (bits & 0xff != 0).to_string(),
        }
    }
}

/// A name as asked: case and underscores ignored (`lod_scale` is `lodScale`).
fn same_name(asked: &str, name: &str) -> bool {
    let asked = asked.chars().filter(|c| *c != '_');
    asked.map(|c| c.to_ascii_lowercase()).eq(name.chars().map(|c| c.to_ascii_lowercase()))
}

/// The store `value` of the detail member `field`, or why not.
fn field_store(field: &Field, item: &str, value: &str) -> Result<Store, String> {
    let offset = field.offset;
    match field.range {
        Range::Int(from, to) => {
            let v: u32 = value.parse().map_err(|_| format!("{item}: the value is not a whole number"))?;
            if !(from..=to).contains(&v) {
                return Err(format!("{item}: outside {from}..{to}"));
            }
            Ok(Store { offset, value: v, kind: Kind::Int })
        }
        Range::Float(from, to) => {
            let v: f32 = value.parse().map_err(|_| format!("{item}: the value is not a number"))?;
            if !(from..=to).contains(&v) {
                return Err(format!("{item}: outside {from}..{to}"));
            }
            Ok(Store { offset, value: v.to_bits(), kind: Kind::Float })
        }
        Range::Bool => {
            let v = match value.to_ascii_lowercase().as_str() {
                "1" | "true" | "on" => 1,
                "0" | "false" | "off" => 0,
                _ => return Err(format!("{item}: expected 0 or 1 (true or false)")),
            };
            Ok(Store { offset, value: v, kind: Kind::Bool })
        }
    }
}

/// `name=value,name=value` (names as in [`KNOBS`] and [`FIELDS`], case and
/// underscores ignored): the stores, or why not.
pub fn parse(spec: &str) -> Result<Vec<Store>, String> {
    let mut stores: Vec<Store> = Vec::new();
    for item in spec.split([',', ';']).map(str::trim).filter(|s| !s.is_empty()) {
        let (name, value) = item.split_once('=').ok_or_else(|| format!("{item}: expected name=value"))?;
        let (name, value) = (name.trim(), value.trim());
        let store = if let Some(knob) = KNOBS.iter().find(|k| same_name(name, k.name)) {
            let value: u32 = value.parse().map_err(|_| format!("{item}: the value is not a number"))?;
            if value > knob.max {
                return Err(format!("{item}: at most {}", knob.max));
            }
            Store::level(knob.offset, value)
        } else if let Some(field) = FIELDS.iter().find(|f| same_name(name, f.name)) {
            field_store(field, item, value)?
        } else {
            return Err(format!("{name}: not one of the levels or fields offered"));
        };
        stores.retain(|s| s.offset != store.offset);
        stores.push(store);
    }
    if stores.is_empty() {
        return Err("nothing asked".into());
    }
    Ok(stores)
}

/// The name of the member at `offset`.
pub fn name_of(offset: usize) -> &'static str {
    KNOBS
        .iter()
        .find(|k| k.offset == offset)
        .map(|k| k.name)
        .or_else(|| FIELDS.iter().find(|f| f.offset == offset).map(|f| f.name))
        .unwrap_or("?")
}

/// The live value of `field` in the settings object at `collection`, shown,
/// from `read(address, bytes)`.
pub fn show_field(field: &Field, collection: usize, read: impl Fn(usize, usize) -> Option<u64>) -> Option<String> {
    let (kind, size) = match field.range {
        Range::Int(..) => (Kind::Int, 4),
        Range::Float(..) => (Kind::Float, 4),
        Range::Bool => (Kind::Bool, 1),
    };
    let bits = read(collection + field.offset, size)? as u32;
    Some(Store { offset: field.offset, value: bits, kind }.show(bits))
}

/// `VICTORY_TITLE_QUALITY`: the stores asked for, `None` if unset or
/// malformed (said why).
pub fn asked() -> Option<Vec<Store>> {
    let spec = std::env::var("VICTORY_TITLE_QUALITY").ok()?;
    match parse(&spec) {
        Ok(stores) => Some(stores),
        Err(why) => {
            let names = KNOBS.iter().map(|k| k.name).chain(FIELDS.iter().map(|f| f.name)).collect::<Vec<_>>().join(", ");
            eprintln!("VIctory: VICTORY_TITLE_QUALITY={spec}: {why} (nothing set; offered: {names})");
            tracing::error!(spec, why, "quality: VICTORY_TITLE_QUALITY refused, nothing set");
            None
        }
    }
}

/// Where the pieces are.
pub struct Layout {
    /// The getter's thunk (`jmp rel32` to the getter) and its bytes.
    pub thunk_at: usize,
    pub thunk: &'static [u8],
    /// The getter and its first bytes.
    pub getter_at: usize,
    pub getter_head: &'static [u8],
    /// The apply function and its first bytes; its first [`PROLOGUE`] bytes
    /// are the ones replaced.
    pub apply_at: usize,
    pub apply_head: &'static [u8],
}

/// `push rsi ; push rdi ; push rbp ; push rbx ; sub rsp, 38h`.
pub const PROLOGUE: [u8; 8] = [0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x38];

/// game_scarlett_master.exe 1.0.2.1.
pub const TITLE: Layout = Layout {
    // jmp +0x504c1c0
    thunk_at: 0x504_c1b0,
    thunk: &[0xe9, 0x0b, 0x00, 0x00, 0x00],
    // sub rsp, 28h ; mov rax, [+0xaad3ce0] ; lea rdx, [+0x5073a10] ; mov rcx, [rax+8] ;
    // mov rax, [rcx] ; mov rax, [rax+48h]
    getter_at: 0x504_c1c0,
    getter_head: &[
        0x48, 0x83, 0xec, 0x28, 0x48, 0x8b, 0x05, 0x15, 0x7b, 0xa8, 0x05, 0x48, 0x8d, 0x15, 0x3e, 0x78, 0x02, 0x00, 0x48, 0x8b,
        0x48, 0x08, 0x48, 0x8b, 0x01, 0x48, 0x8b, 0x40, 0x48,
    ],
    // PROLOGUE ; vmovaps [rsp+20h], xmm6 ; mov ebx, edx ; mov rsi, rcx ; test dl, dl
    apply_at: 0x224_34a0,
    apply_head: &[
        0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x38, 0xc5, 0xf8, 0x29, 0x74, 0x24, 0x20, 0x89, 0xd3, 0x48, 0x89, 0xce, 0x84,
        0xd2,
    ],
};

/// `rel32` from the end of an instruction at `end` to `to`.
fn rel(end: usize, to: usize) -> Option<[u8; 4]> {
    Some(i32::try_from(to as i64 - end as i64).ok()?.to_le_bytes())
}

/// Where the slots of the title's own values are, from the stubs' start (a
/// page of their own, apart from the code), and what an untouched one holds.
const SLOTS_AT: usize = 0x8000;
const NO_VALUE: u32 = u32::MAX;

/// For each store, at `at` onwards: the member into `r11d`; unless it is
/// already the value asked, `r11d` into its slot (`slots` + 4 x its index);
/// then the value into the member. `base` 0 for `rax`, 1 for `rcx`. Only
/// `r11` and the flags change (both free at a function's entry and after a
/// call's return).
fn stores_code(at: usize, base: u8, stores: &[Store], slots: usize) -> Option<Vec<u8>> {
    let mut code = Vec::with_capacity(stores.len() * 34);
    for (i, s) in stores.iter().enumerate() {
        let disp = u32::try_from(s.offset).ok()?.to_le_bytes();
        // mov r11d, dword [base + disp] / movzx r11d, byte [base + disp]
        if s.size() == 4 {
            code.extend([0x44, 0x8b, 0x98 | base]);
        } else {
            code.extend([0x44, 0x0f, 0xb6, 0x98 | base]);
        }
        code.extend(disp);
        // cmp r11d, value ; je over the next instruction (7 bytes)
        code.extend([0x41, 0x81, 0xfb]);
        code.extend(s.value.to_le_bytes());
        code.extend([0x74, 0x07]);
        // mov dword [rip + slot], r11d
        code.extend([0x44, 0x89, 0x1d]);
        code.extend(rel(at + code.len() + 4, slots + 4 * i)?);
        // mov dword [base + disp], value / mov byte [base + disp], value
        if s.size() == 4 {
            code.extend([0xc7, 0x80 | base]);
            code.extend(disp);
            code.extend(s.value.to_le_bytes());
        } else {
            code.extend([0xc6, 0x80 | base]);
            code.extend(disp);
            code.push(s.value as u8);
        }
    }
    Some(code)
}

/// The getter's stub at `stub`: `sub rsp, 28h ; call getter ; add rsp, 28h ;
/// the stores into [rax] ; ret` (rax, the settings, returned as it was).
fn getter_stub(stub: usize, getter: usize, stores: &[Store], slots: usize) -> Option<Vec<u8>> {
    let mut code = vec![0x48, 0x83, 0xec, 0x28, 0xe8];
    code.extend(rel(stub + 9, getter)?);
    code.extend([0x48, 0x83, 0xc4, 0x28]);
    code.extend(stores_code(stub + code.len(), 0, stores, slots)?);
    code.push(0xc3);
    Some(code)
}

/// The apply function's stub at `stub`: the stores into [rcx], the
/// prologue, `jmp` back behind it.
fn apply_stub(stub: usize, apply: usize, stores: &[Store], slots: usize) -> Option<Vec<u8>> {
    let mut code = stores_code(stub, 1, stores, slots)?;
    code.extend(PROLOGUE);
    code.push(0xe9);
    let end = stub + code.len() + 4;
    code.extend(rel(end, apply + PROLOGUE.len())?);
    Some(code)
}

/// What became of the patch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Patched {
    Done,
    /// The bytes are not the ones expected: left alone.
    Differs,
    Failed(&'static str),
}

/// Applies the patch to the image of `size` bytes at `base`.
///
/// # Safety
/// The image stays mapped and no thread runs its code yet.
#[cfg(windows)]
pub unsafe fn apply(base: usize, size: usize, layout: &Layout, stores: &[Store]) -> Patched {
    // SAFETY: as the caller says.
    match unsafe { patch(base, size, layout, stores) } {
        Ok(slots) => {
            SLOTS.store(slots, std::sync::atomic::Ordering::Release);
            Patched::Done
        }
        Err(not) => not,
    }
}

/// Where [`apply`]'s slots of the title's own values are (0: not patched).
static SLOTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The title's own values the stubs kept so far, in the order of the
/// stores (`None`: none other than ours seen), from the slots at `slots`.
///
/// # Safety
/// `slots` is [`patch`]'s, for as many stores.
unsafe fn kept(slots: usize, n: usize) -> Vec<Option<u32>> {
    // SAFETY: as the caller says; the stubs write them from other threads,
    // 4-byte aligned whole stores.
    (0..n).map(|i| unsafe { std::ptr::read_volatile((slots + 4 * i) as *const u32) }).map(|v| (v != NO_VALUE).then_some(v)).collect()
}

/// [`apply`]: the slots of the title's own values, or what became of it.
///
/// # Safety
/// As [`apply`]'s.
#[cfg(windows)]
unsafe fn patch(base: usize, size: usize, layout: &Layout, stores: &[Store]) -> Result<usize, Patched> {
    use crate::constant_ring::{matches, write_code};
    if layout.thunk.len() != 5 || layout.thunk[0] != 0xe9 || !layout.apply_head.starts_with(&PROLOGUE) {
        return Err(Patched::Failed("the layout's sites are not a jump and the prologue"));
    }
    if SLOTS_AT + 4 * stores.len() > crate::console_insn::STUBS_LEN {
        return Err(Patched::Failed("too many stores"));
    }
    let jumps_to = (layout.thunk_at + 5) as i64 + i64::from(i32::from_le_bytes(layout.thunk[1..5].try_into().unwrap_or_default()));
    if jumps_to != layout.getter_at as i64 {
        return Err(Patched::Failed("the layout's thunk does not jump to its getter"));
    }
    // SAFETY: as the caller says.
    let same = unsafe {
        [
            matches(base, size, layout.thunk_at, layout.thunk),
            matches(base, size, layout.getter_at, layout.getter_head),
            matches(base, size, layout.apply_at, layout.apply_head),
        ]
    };
    for s in same {
        match s {
            Err(why) => return Err(Patched::Failed(why)),
            Ok(false) => return Err(Patched::Differs),
            Ok(true) => {}
        }
    }
    let thunk = base + layout.thunk_at;
    let apply = base + layout.apply_at;
    let Some(stubs) = crate::console_insn::near(thunk) else {
        return Err(Patched::Failed("no room for code near the title's"));
    };
    let slots = stubs + SLOTS_AT;
    let Some(getter_code) = getter_stub(stubs, base + layout.getter_at, stores, slots) else {
        return Err(Patched::Failed("out of reach"));
    };
    let apply_stub_at = stubs + getter_code.len().next_multiple_of(16);
    let Some(apply_code) = apply_stub(apply_stub_at, apply, stores, slots) else {
        return Err(Patched::Failed("out of reach"));
    };
    if apply_stub_at + apply_code.len() > slots {
        return Err(Patched::Failed("too many stores"));
    }
    let (Some(to_getter), Some(to_apply)) = (rel(thunk + 5, stubs), rel(apply + 5, apply_stub_at)) else {
        return Err(Patched::Failed("out of reach"));
    };
    let mut thunk_code = vec![0xe9];
    thunk_code.extend(to_getter);
    let mut apply_jump = vec![0xe9];
    apply_jump.extend(to_apply);
    apply_jump.extend([0x0f, 0x1f, 0x00]); // a 3-byte nop: the 8 bytes of the prologue
    // SAFETY: our own fresh code memory, which nothing runs yet (the slots
    // inside it); then the thunk's one instruction and the prologue's whole
    // instructions (compared above).
    unsafe {
        for i in 0..stores.len() {
            ((slots + 4 * i) as *mut u32).write(NO_VALUE);
        }
        std::ptr::copy_nonoverlapping(getter_code.as_ptr(), stubs as *mut u8, getter_code.len());
        std::ptr::copy_nonoverlapping(apply_code.as_ptr(), apply_stub_at as *mut u8, apply_code.len());
        if let Err(why) = write_code(apply, &apply_jump) {
            return Err(Patched::Failed(why));
        }
        if let Err(why) = write_code(thunk, &thunk_code) {
            return Err(Patched::Failed(why));
        }
    }
    Ok(slots)
}

/// The lines for the slots that changed since `last` (the title's own value
/// of each store, as the stubs kept it), `last` brought up to date.
fn changes(stores: &[Store], now: &[Option<u32>], last: &mut [Option<u32>]) -> Vec<String> {
    let mut said = Vec::new();
    for ((s, &now), last) in stores.iter().zip(now).zip(last.iter_mut()) {
        if let Some(old) = now
            && *last != now
        {
            said.push(format!("{} {} -> {}", name_of(s.offset), s.show(old), s.show(s.value)));
            *last = now;
        }
    }
    said
}

/// A global of the renderer kept at the value asked: its image offset, the
/// value, its name, and the values the title itself may have there (nothing
/// is written over anything else: 0 is the global before the title sets it).
#[derive(Debug, Clone, PartialEq)]
pub struct Held {
    pub at: usize,
    pub value: f32,
    pub what: &'static str,
    pub title_range: (f32, f32),
}

/// The globals kept for `stores`: with `lodScale` asked, the scale and the
/// distance made of it. The apply makes both of the member, but the title's
/// LOD start-up (+0x1df5040) stores 1.0 into the scale again afterwards
/// (bogdy beta.22's finding, `detail.rs`); the distance has no other writer
/// (see [`GLOBALS`]) and is kept all the same, cheaply.
pub fn held_of(stores: &[Store]) -> Vec<Held> {
    let Some(s) = stores.iter().find(|s| s.offset == 0xd4).map(|s| f32::from_bits(s.value)) else {
        return Vec::new();
    };
    vec![
        Held { at: SCALE_GLOBAL, value: s, what: "world LOD scale", title_range: (0.1, 8.0) },
        Held { at: DISTANCE_GLOBAL, value: metres(s), what: "world detail distance (m)", title_range: (1.0, 100_000.0) },
    ]
}

/// What to write over `now` for `held`: nothing when it is the value
/// already, or not a number the title would have there.
fn put_back(now: f32, held: &Held) -> Option<f32> {
    let (from, to) = held.title_range;
    ((from..=to).contains(&now) && (now - held.value).abs() > 1e-4).then_some(held.value)
}

/// How many times a kept global was put back so far (for the proof line).
static PUT_BACK: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// How many times [`held_of`]'s globals were put back so far.
pub fn put_backs() -> u32 {
    PUT_BACK.load(std::sync::atomic::Ordering::Relaxed)
}

/// Says, once a second, each value of the title's own the stubs replaced
/// (old -> new), whenever one is new: after the title's constructor, after
/// it reads `settings.xml`, after its menu. And keeps the globals of
/// [`held_of`] at the values asked (`VICTORY_TITLE_QUALITY_HOLD=0`: not),
/// saying the first times one was put back.
#[cfg(windows)]
fn watch_kept(base: usize, stores: Vec<Store>) {
    let held = if std::env::var_os("VICTORY_TITLE_QUALITY_HOLD").is_some_and(|v| v == "0") { Vec::new() } else { held_of(&stores) };
    let _ = std::thread::Builder::new().name("victory-title-quality".into()).spawn(move || {
        let mut last = vec![None; stores.len()];
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
            let slots = SLOTS.load(std::sync::atomic::Ordering::Acquire);
            if slots == 0 {
                return;
            }
            // SAFETY: the slots of the patch made, for these stores.
            let now = unsafe { kept(slots, stores.len()) };
            for line in changes(&stores, &now, &mut last) {
                println!("quality: the title's {line} (ours)");
                tracing::info!(change = %line, "quality: a value of the title's own replaced by the one asked (VICTORY_TITLE_QUALITY), old -> new");
            }
            for h in &held {
                let place = (base + h.at) as *mut f32;
                // SAFETY: a 4-byte aligned float in the title's data section,
                // mapped for as long as the title runs.
                let was = unsafe { std::ptr::read_volatile(place) };
                let Some(value) = put_back(was, h) else { continue };
                // SAFETY: as above; the title's own stores are whole 4-byte
                // (or wider) stores too.
                unsafe { std::ptr::write_volatile(place, value) };
                let n = PUT_BACK.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                if n <= 16 {
                    tracing::info!(global = format_args!("{:#x}", h.at), was, now = value, n, "quality: the title stored another {}; put back to the one asked (VICTORY_TITLE_QUALITY)", h.what);
                }
            }
        }
    });
}

/// Reads the switch and applies the patch if asked, saying what was done.
///
/// # Safety
/// The image of `size` bytes at `base` stays mapped and no thread runs its
/// code yet.
#[cfg(windows)]
pub unsafe fn apply_asked(base: usize, size: usize) {
    let Some(stores) = asked() else {
        return;
    };
    let what = stores.iter().map(|s| format!("{}={}", name_of(s.offset), s.show(s.value))).collect::<Vec<_>>().join(", ");
    // SAFETY: as the caller says.
    let done = unsafe { apply(base, size, &TITLE, &stores) };
    let site = format_args!("{:#x}, {:#x}", TITLE.thunk_at, TITLE.apply_at);
    match done {
        Patched::Done => {
            println!("quality: the title's settings hold {what}");
            tracing::info!(%site, levels = %what, "quality: the title's settings getter and apply at title+site patched to hold the levels asked (VICTORY_TITLE_QUALITY)");
            watch_kept(base, stores);
        }
        Patched::Differs => {
            println!("quality: not patched (another build of the title?)");
            tracing::warn!(%site, "quality: not patched, the title's bytes there are not the ones expected (another build?)");
        }
        Patched::Failed(why) => tracing::warn!(%site, why, "quality: not patched"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_are_parsed() {
        let s = parse("directionalShadowQuality=1, localshadowquality = 0").unwrap();
        assert_eq!(s, vec![Store::level(0x50, 1), Store::level(0x68, 0)]);
        // The last of the same name wins.
        assert_eq!(parse("volumetricsQuality=2;volumetricsQuality=1").unwrap(), vec![Store::level(0x88, 1)]);
        // Underscores and case ignored.
        assert_eq!(parse("directional_shadow_quality=1").unwrap(), vec![Store::level(0x50, 1)]);
        assert!(parse("directionalShadowQuality=4").is_err());
        assert!(parse("shadows=1").is_err());
        assert!(parse("").is_err());
        assert!(parse("taa").is_err());
    }

    #[test]
    fn fields_are_parsed_with_their_types() {
        let s = parse("lodScale=0.85, small_cull_threshold=2, vehicle_hd_count=1, grassLod=0.75").unwrap();
        assert_eq!(
            s,
            vec![
                Store { offset: 0xd4, value: 0.85f32.to_bits(), kind: Kind::Float },
                Store { offset: 0x10c, value: 2.0f32.to_bits(), kind: Kind::Float },
                Store { offset: 0x18c, value: 1, kind: Kind::Int },
                Store { offset: 0xc8, value: 0.75f32.to_bits(), kind: Kind::Float },
            ]
        );
        let s = parse("waterReflectionResX=256,waterReflectionResY=128,asyncComputeEnabled=false").unwrap();
        assert_eq!(
            s,
            vec![
                Store { offset: 0x1a0, value: 256, kind: Kind::Int },
                Store { offset: 0x1a4, value: 128, kind: Kind::Int },
                Store { offset: 0xa0, value: 0, kind: Kind::Bool },
            ]
        );
        assert_eq!(parse("async_compute_enabled=1").unwrap()[0].value, 1);
        assert_eq!(parse("asyncComputeEnabled=ON").unwrap()[0].value, 1);
        // Mixed with levels.
        assert_eq!(parse("volumetricsQuality=0,lodScale=1").unwrap().len(), 2);
        // Shown as their type.
        assert_eq!(s[0].show(s[0].value), "256");
        assert_eq!(s[2].show(1), "true");
        let f = parse("lodScale=0.7").unwrap()[0];
        assert_eq!(f.show(f.value), "0.7");
        assert_eq!(f.show(1.0f32.to_bits()), "1");
    }

    #[test]
    fn fields_outside_their_range_are_refused() {
        for bad in [
            "lodScale=0.4",
            "lodScale=1.6",
            "lodScale=NaN",
            "lodScale=inf",
            "lodScale=x",
            "grassLod=0.1",
            "grassLod=3",
            "smallCullThreshold=-1",
            "smallCullThreshold=5",
            "vehicleHDCount=9",
            "vehicleHDCount=-1",
            "vehicleHDCount=1.5",
            "waterReflectionResX=64",
            "waterReflectionResX=4096",
            "waterReflectionResY=32",
            "waterReflectionResY=2048",
            "asyncComputeEnabled=2",
            "asyncComputeEnabled=maybe",
            // One bad item refuses the whole switch.
            "lodScale=0.85,vehicleHDCount=20",
            "lodScale=0.85,noSuchField=1",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        for good in ["lodScale=0.5", "lodScale=1.5", "smallCullThreshold=0", "vehicleHDCount=0", "waterReflectionResX=2048", "waterReflectionResY=64"] {
            assert!(parse(good).is_ok(), "{good}");
        }
        assert!(parse("lodScale=1.6").unwrap_err().contains("outside 0.5..1.5"));
        assert!(parse("noSuchField=1").unwrap_err().contains("not one of"));
    }

    #[test]
    fn grass_shadows_and_vehicle_bias_are_fields() {
        let s = parse("shadowGrassShadows=0, vehicle_lod_bias=0.5").unwrap();
        assert_eq!(
            s,
            vec![Store { offset: 0x154, value: 0, kind: Kind::Int }, Store { offset: 0x184, value: 0.5f32.to_bits(), kind: Kind::Float }]
        );
        for bad in ["shadowGrassShadows=2", "shadowGrassShadows=off", "vehicleLodBias=-1", "vehicleLodBias=4.5"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        assert_eq!(name_of(0x184), "vehicleLodBias");
    }

    #[test]
    fn the_lod_scale_and_its_distance_are_kept_and_proven() {
        assert_eq!(metres(1.0), 1000.0);
        assert_eq!(metres(0.5), 525.0);
        assert_eq!(metres(1.5), 1000.0);
        let stores = parse("lodScale=0.85,vehicleHDCount=1").unwrap();
        let held = held_of(&stores);
        let kept: Vec<(usize, f32)> = held.iter().map(|h| (h.at, h.value)).collect();
        assert_eq!(kept, [(SCALE_GLOBAL, 0.85), (DISTANCE_GLOBAL, metres(0.85))]);
        assert!(held_of(&parse("vehicleHDCount=1").unwrap()).is_empty());
        // Put back over the title's 1.0, never over 0 (not set up yet) or
        // what is not a scale.
        assert_eq!(put_back(1.0, &held[0]), Some(0.85));
        assert_eq!(put_back(0.85, &held[0]), None);
        for not_a_scale in [0.0, f32::NAN, f32::INFINITY, -1.0, 1e9] {
            assert_eq!(put_back(not_a_scale, &held[0]), None);
        }
        assert_eq!(put_back(1000.0, &held[1]), Some(metres(0.85)));
        // The proof: read from a fake image of the two globals.
        let image = |scale: f32, m: f32| {
            move |at: usize, _n: usize| match at {
                SCALE_GLOBAL => Some(u64::from(scale.to_bits())),
                DISTANCE_GLOBAL => Some(u64::from(m.to_bits())),
                _ => None,
            }
        };
        assert!(lod_scale_in_force("lodScale=0.85", 0, image(0.85, metres(0.85))).unwrap().0);
        let (yes, said) = lod_scale_in_force("lodScale=0.85", 0, image(1.0, metres(0.85))).unwrap();
        assert!(!yes && said.starts_with("scale 1 (asked 0.85)"), "{said}");
        assert!(lod_scale_in_force("vehicleHDCount=1", 0, image(1.0, 1000.0)).is_none());
        assert!(lod_scale_in_force("nonsense", 0, image(1.0, 1000.0)).is_none());
        let line = show_globals(0, image(1.0, 1000.0));
        assert!(line.starts_with("scale=1, distanceMetres=1000, smallCull=?"), "{line}");
    }

    #[test]
    fn knobs_are_distinct_and_inside_the_object() {
        let all = KNOBS.iter().map(|k| (k.name, k.offset, 4)).chain(FIELDS.iter().map(|f| (f.name, f.offset, if f.range == Range::Bool { 1 } else { 4 })));
        let all: Vec<_> = all.collect();
        for (i, &(name, offset, size)) in all.iter().enumerate() {
            // The collection is 0x2a8 bytes; 4-byte members are aligned.
            assert!(offset + size <= 0x2a8 && offset.is_multiple_of(size), "{name}");
            assert!(all[i + 1..].iter().all(|b| b.1 != offset && !same_name(b.0, name)), "{name}");
        }
        for f in FIELDS {
            match f.range {
                Range::Float(from, to) => assert!(from >= 0.0 && from < to, "{}", f.name),
                Range::Int(from, to) => assert!(from < to, "{}", f.name),
                Range::Bool => {}
            }
        }
    }

    #[test]
    fn the_kept_values_are_said_once_each() {
        let stores = parse("lodScale=0.85,vehicleHDCount=1,asyncComputeEnabled=0").unwrap();
        let mut last = vec![None; 3];
        assert!(changes(&stores, &[None, None, None], &mut last).is_empty());
        let said = changes(&stores, &[Some(1.0f32.to_bits()), None, Some(1)], &mut last);
        assert_eq!(said, vec!["lodScale 1 -> 0.85", "asyncComputeEnabled true -> false"]);
        assert!(changes(&stores, &[Some(1.0f32.to_bits()), None, Some(1)], &mut last).is_empty());
        let said = changes(&stores, &[Some(1.0f32.to_bits()), Some(2), Some(1)], &mut last);
        assert_eq!(said, vec!["vehicleHDCount 2 -> 1"]);
    }

    #[test]
    fn the_title_layout_is_consistent() {
        // The getter reads the manager's global (+0xaad3ce0) and compares
        // the virtual function with +0x5073a10.
        let h = TITLE.getter_head;
        let d = i32::from_le_bytes(h[7..11].try_into().unwrap());
        assert_eq!((TITLE.getter_at + 11) as i64 + i64::from(d), 0xaad_3ce0);
        let d = i32::from_le_bytes(h[14..18].try_into().unwrap());
        assert_eq!((TITLE.getter_at + 18) as i64 + i64::from(d), 0x507_3a10);
        assert!(TITLE.apply_head.starts_with(&PROLOGUE));
    }

    #[test]
    fn the_stubs_store_then_go_on() {
        let stores = [Store::level(0x50, 1), Store { offset: 0xa0, value: 0, kind: Kind::Bool }];
        let slots = 0x9000;
        let g = getter_stub(0x1000, 0x2000, &stores, slots).unwrap();
        // 13 of call, 33 a dword store, 31 a byte store, the ret.
        assert_eq!(g.len(), 13 + 33 + 31 + 1);
        assert_eq!(0x1000 + 9 + i64::from(i32::from_le_bytes(g[5..9].try_into().unwrap())), 0x2000);
        // mov r11d, [rax+50h] ; cmp r11d, 1 ; je +7 ; mov [rip+slot0], r11d ; mov dword [rax+50h], 1
        assert_eq!(&g[13..20], &[0x44, 0x8b, 0x98, 0x50, 0, 0, 0]);
        assert_eq!(&g[20..29], &[0x41, 0x81, 0xfb, 1, 0, 0, 0, 0x74, 0x07]);
        assert_eq!(&g[29..32], &[0x44, 0x89, 0x1d]);
        assert_eq!(0x1000 + 36 + i64::from(i32::from_le_bytes(g[32..36].try_into().unwrap())), slots as i64);
        assert_eq!(&g[36..46], &[0xc7, 0x80, 0x50, 0, 0, 0, 1, 0, 0, 0]);
        // movzx r11d, byte [rax+0a0h] ; cmp r11d, 0 ; je +7 ; mov [rip+slot1], r11d ; mov byte [rax+0a0h], 0
        assert_eq!(&g[46..54], &[0x44, 0x0f, 0xb6, 0x98, 0xa0, 0, 0, 0]);
        assert_eq!(&g[54..63], &[0x41, 0x81, 0xfb, 0, 0, 0, 0, 0x74, 0x07]);
        assert_eq!(0x1000 + 70 + i64::from(i32::from_le_bytes(g[66..70].try_into().unwrap())), slots as i64 + 4);
        assert_eq!(&g[70..77], &[0xc6, 0x80, 0xa0, 0, 0, 0, 0]);
        assert_eq!(*g.last().unwrap(), 0xc3);
        let a = apply_stub(0x3000, 0x4000, &stores, slots).unwrap();
        assert_eq!(&a[..7], &[0x44, 0x8b, 0x99, 0x50, 0, 0, 0]);
        assert_eq!(0x3000 + 23 + i64::from(i32::from_le_bytes(a[19..23].try_into().unwrap())), slots as i64);
        assert_eq!(&a[23..33], &[0xc7, 0x81, 0x50, 0, 0, 0, 1, 0, 0, 0]);
        assert_eq!(&a[33..37], &[0x44, 0x0f, 0xb6, 0x99]);
        assert_eq!(&a[57..60], &[0xc6, 0x81, 0xa0]);
        assert_eq!(&a[64..72], &PROLOGUE);
        assert_eq!(a[72], 0xe9);
        let end = 0x3000 + a.len();
        assert_eq!(end, 0x3000 + 77);
        assert_eq!(end as i64 + i64::from(i32::from_le_bytes(a[73..77].try_into().unwrap())), 0x4008);
        assert!(getter_stub(0, 1 << 40, &stores, slots).is_none());
        assert!(getter_stub(0x1000, 0x2000, &stores, 1 << 40).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn the_patched_title_sees_the_levels() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree};
        // A fake image: at 0x100 the thunk, `jmp 0x110`; at 0x110 the getter,
        // `lea rax, [0x800] ; ret`; at 0x200 the apply function, the prologue,
        // then `add rsp, 38h ; pop rbx ; pop rbp ; pop rdi ; pop rsi ;
        // mov eax, [rcx+50h] ; ret`.
        static THUNK: [u8; 5] = [0xe9, 0x0b, 0x00, 0x00, 0x00];
        static GETTER: [u8; 8] = [0x48, 0x8d, 0x05, 0xe9, 0x06, 0x00, 0x00, 0xc3];
        static APPLY: [u8; 20] = [
            0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x38, 0x48, 0x83, 0xc4, 0x38, 0x5b, 0x5d, 0x5f, 0x5e, 0x8b, 0x41, 0x50, 0xc3,
        ];
        let layout = Layout { thunk_at: 0x100, thunk: &THUNK, getter_at: 0x110, getter_head: &GETTER, apply_at: 0x200, apply_head: &APPLY };
        let stores = [
            Store::level(0x50, 1),
            Store::level(0x68, 3),
            Store { offset: 0xd4, value: 0.85f32.to_bits(), kind: Kind::Float },
            Store { offset: 0xa0, value: 0, kind: Kind::Bool },
        ];
        // SAFETY: fresh memory of our own, written and run inside it.
        unsafe {
            let image = VirtualAlloc(std::ptr::null(), 0x10000, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) as *mut u8;
            assert!(!image.is_null());
            std::ptr::copy_nonoverlapping(THUNK.as_ptr(), image.add(0x100), THUNK.len());
            std::ptr::copy_nonoverlapping(GETTER.as_ptr(), image.add(0x110), GETTER.len());
            std::ptr::copy_nonoverlapping(APPLY.as_ptr(), image.add(0x200), APPLY.len());
            let settings = image.add(0x800);
            let get: extern "system" fn() -> *mut u8 = std::mem::transmute(image.add(0x100));
            let apply_fn: extern "system" fn(*mut u8) -> u32 = std::mem::transmute(image.add(0x200));
            assert_eq!(get(), settings);
            assert_eq!(apply_fn(settings), 0);
            // The title's own values: lodScale 1.0, asyncComputeEnabled true
            // and the byte after it (another member) 7.
            settings.add(0xd4).cast::<f32>().write(1.0);
            settings.add(0xa0).write(1);
            settings.add(0xa1).write(7);
            let slots = patch(image as usize, 0x10000, &layout, &stores).unwrap();
            assert_eq!(kept(slots, 4), vec![None; 4]);
            // The getter returns the same object, now holding the levels.
            assert_eq!(get(), settings);
            assert_eq!(settings.add(0x50).cast::<u32>().read(), 1);
            assert_eq!(settings.add(0x68).cast::<u32>().read(), 3);
            assert_eq!(settings.add(0xd4).cast::<f32>().read(), 0.85);
            assert_eq!((settings.add(0xa0).read(), settings.add(0xa1).read()), (0, 7));
            // The title's own values kept (the levels were 0).
            assert_eq!(kept(slots, 4), vec![Some(0), Some(0), Some(1.0f32.to_bits()), Some(1)]);
            // Already ours: nothing kept again.
            settings.add(0x50).cast::<u32>().write(2);
            (slots as *mut u32).write(NO_VALUE);
            (slots as *mut u32).add(2).write(NO_VALUE);
            assert_eq!(get(), settings);
            assert_eq!(kept(slots, 4), vec![Some(2), Some(0), None, Some(1)]);
            // The apply function stores them into the object it is given,
            // and runs on as before.
            let other = image.add(0xa00);
            other.add(0xd4).cast::<f32>().write(1.25);
            assert_eq!(apply_fn(other), 1);
            assert_eq!(other.add(0x68).cast::<u32>().read(), 3);
            assert_eq!(other.add(0xd4).cast::<f32>().read(), 0.85);
            assert_eq!(kept(slots, 4)[2], Some(1.25f32.to_bits()));
            // Bytes no longer the expected ones: left alone.
            assert_eq!(apply(image as usize, 0x10000, &layout, &stores), Patched::Differs);
            VirtualFree(image.cast(), 0, MEM_RELEASE);
        }
    }
}
