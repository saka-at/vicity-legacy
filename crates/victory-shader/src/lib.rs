//! Xbox Series shaders to host shaders.
//!
//! An Xbox Series shader is a standard DXBC container ([`dxbc`]). Its `DXIL`
//! part ([`dxil`]) may carry Xbox additions around the LLVM bitcode: an
//! `XDAT` table before it indexing blobs after it, among them `xbop`
//! (compiler options) and the zlib-compressed GFX10 code. The bitcode may use
//! console-only intrinsics, so the GFX10 code is translated in general.

pub mod bvh;
pub mod dxbc;
pub mod dxil;
pub mod emit;
pub mod gfx10;
pub mod io;
pub mod ir;
pub mod native;
pub mod resource;
pub mod spill;
pub mod structure;

/// The version of what the translator makes, part of the key of every
/// cached translation (`victory-gpu`'s `shader_cache`): **bump it with any
/// change that changes the translation of a shader** (its DXIL or what the
/// host binds for it). Changes that do not (speed, diagnostics, tests,
/// shaders that did not translate before) leave it, and every shader
/// translated before is kept across the rebuild. `victory shaders`
/// translates again what an earlier build of the translator cached and says
/// how many came out different: if any did, the bump was due.
///
/// 12: the node test misses a present child's inverted box
/// ([`bvh::inverted_miss`], `VICTORY_BVH_INVERTED_MISS`).
///
/// 13: a compute loop that runs the node test stops at 256 iterations
/// ([`emit::bvh_loop_limit`], `VICTORY_BVH_LOOP_LIMIT`), not 4,096.
///
/// 14: VOP3 CMPX defines EXEC at the program wave size (PR #13 alone).
///
/// 16: v_pipeflush and v_clrexcp consume one word. GFX10 v_nop retains extension decoding.
///
/// 17: #13 and #14 together (VOP3 CMPX writes EXEC; v_pipeflush and
/// v_clrexcp take one word). Neither 14 nor 16 named this translator, and
/// 15 and 16 were taken by earlier releases (v0.2.0 to v0.5.0), so the
/// combination gets a value no earlier build used.
pub const TRANSLATOR_VERSION: u32 = 17;

pub use dxbc::{Container, FourCC, Part};
pub use dxil::{DxilProgram, ShaderKind, XboxExtras};
pub use native::{
    DescriptorLoad, HwStage, NativeProgram, ProgramNotes, ResourceType, RootParam, RootType, UsedResource,
    native_programs, program_notes,
};

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ShaderError {
    #[error("not a DXBC container")]
    NotDxbc,
    #[error("malformed shader: {0}")]
    Malformed(&'static str),
    #[error("GFX10 code at {offset:#x}: {reason}")]
    Isa { offset: usize, reason: &'static str },
    /// Valid code the translator cannot handle yet: an opcode name or a construct.
    #[error("GFX10 code at {offset:#x}: {what} is not supported")]
    Unsupported { offset: usize, what: &'static str },
}
