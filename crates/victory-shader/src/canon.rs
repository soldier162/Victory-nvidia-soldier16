//! What the translator reads of a container, as one key: two containers with
//! the same key give the same translation, so a precompile translates one of
//! them and keeps its result under both names.
//!
//! A console container holds, besides the native programs `native_programs`
//! reads, the bitcode, debug names, tables and the container's own digest,
//! and nothing of those reaches the translation of a vertex or pixel
//! program: shaders that differ only there are twins. The key covers exactly
//! what the translation of such a program reads:
//!
//! - which parts hold programs (`DXIL`, `ACCC`, a program from pieces), the
//!   one it takes the programs from being the first of them in that order;
//! - the native blobs of that part, as they lie (`native::program_inputs`);
//! - the signatures `ISG1`, `OSG1` and `PSG1`, and `PSV0`, each by presence
//!   and bytes.
//!
//! Left out on purpose, so [`key`] gives `None` for them:
//!
//! - compute and mesh programs. Their translation also reads the container's
//!   digest (programs the translator names by it), its name as the layer's
//!   log gives it (the settings that list programs, the pair form's key) and
//!   its text (the folded form's switches), none of which a key over parts
//!   can stand for;
//! - containers that do not parse, hold no program of a stage the translator
//!   takes, or whose programs do not read: the translator reports those, one
//!   by one, as it always did.

use crate::dxbc::{Container, FourCC};
use crate::native::{HwStage, native_programs, program_inputs};

/// The stages the translator takes a program from: the first program of its
/// part with one of them is translated (`emit::translate`).
fn taken(stage: HwStage) -> bool {
    matches!(stage, HwStage::Vs | HwStage::Ps | HwStage::Cs | HwStage::Ms)
}

/// The key of `container`, or `None` when it has none ([the module](self)).
///
/// A BLAKE3 over length-prefixed fields under a name of this layout, so that
/// no two lists of fields give the same bytes. Reads the container once and
/// inflates its native blob once, as the translator will do again for the one
/// of a group that is translated.
pub fn key(container: &[u8]) -> Option<[u8; 32]> {
    let c = Container::parse(container).ok()?;
    let part = c.native_part()?;
    // The program the translator would take: the first of a stage it takes.
    // A vertex or pixel program only (see the module's text).
    let program = native_programs(part.data)
        .ok()?
        .into_iter()
        .find(|p| taken(p.stage))?;
    if !matches!(program.stage, HwStage::Vs | HwStage::Ps) {
        return None;
    }
    let inputs = program_inputs(part.data).ok()?;
    let mut hash = blake3::Hasher::new();
    hash.update(b"victory canonical shader input 1");
    // Which parts there are decides which one the programs come from, and
    // whether the driver route's test of `ACCC` beside `DXIL` can pass.
    for fourcc in [FourCC::DXIL, FourCC::ACCC, FourCC::PIECES] {
        hash.update(&[u8::from(c.part(fourcc).is_some())]);
    }
    // The part the programs come from: its blobs, or the whole part for the
    // layouts that are read whole.
    hash.update(&(inputs.len() as u64).to_le_bytes());
    for (kind, bytes) in inputs {
        hash.update(&kind.to_le_bytes());
        hash.update(&(bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    }
    // The first part of each name is the one the translator reads.
    for fourcc in [FourCC::ISG1, FourCC::OSG1, FourCC::PSG1, FourCC::PSV0] {
        match c.part(fourcc) {
            Some(part) => {
                hash.update(&[1]);
                hash.update(&(part.data.len() as u64).to_le_bytes());
                hash.update(part.data);
            }
            None => {
                hash.update(&[0]);
            }
        }
    }
    Some(*hash.finalize().as_bytes())
}
