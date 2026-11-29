//! Slots, resolve and places: the contract between a program of ours and the
//! title's program it stands in for.
//!
//! An entry of the registry declares the views and constants its code needs
//! as [`Slot`]s. A slot names what the view is (kind, shape, formats, size,
//! access) and where the title's program finds it (an exact place of its
//! root parameters, or the one entry that fits).
//!
//! Two steps, on two threads:
//!
//! * **Resolve** ([`Outcome::of`]), once per container, from what the
//!   translator already knows of the title's program ([`Facts`]: the used
//!   entries of its native metadata, the user-data dwords and root views its
//!   translation reads, whether it stores). Every slot is matched against
//!   those, and the entry is refused for this container, with a reason, when
//!   a slot has no entry, two entries, or asks for more than the title's
//!   program does (a view ours writes that it cannot write, a constant dword
//!   it does not read). That is "same inputs, same outputs" as a test per
//!   container. It runs on the thread that first binds the program, once
//!   (a `OnceLock` on the shader), and touches no device object: a few
//!   comparisons over a short list.
//! * **Places** ([`places`]), per dispatch, on the thread that records the
//!   host list. Each resolved slot's view is looked at as the title bound it
//!   (kind, dimension, format, size), and the heap index of the view or the
//!   value of the constant goes into the 16 dwords of the places block. A
//!   check that fails refuses this dispatch only ([`Miss`]); nothing scans
//!   for "the first entry that fits", a variant that binds elsewhere needs
//!   another [`At::Place`] in its entry or is not replaced.
//!
//! Where the bytes are: the views are the title's own host copies, on the
//! card, in the state `bind()` put them in for the title's program. Nothing
//! here reads or writes them. The 64 bytes of places per dispatch are the
//! only data that moves, into the command list, by the caller.
//!
//! What the HLSL of an entry sees is `PLACE(k)` (a heap index, for
//! `ResourceDescriptorHeap[]`) for the k-th view slot and `WORD(k)` for the
//! k-th constant dword, in the order the entry declares them. The block is
//! dense on our side (heap indices at dwords 0..12, constants after them) and
//! the header reads it as `cbuffer Places : register(b0, space2) { uint4
//! place4[3]; uint4 word4; };` with `#define PLACE(k) place4[(k) >> 2][(k) &
//! 3]` and `#define WORD(k) word4[(k) & 3]`: HLSL gives each element of a
//! scalar array a register of its own (16 bytes, root constants included), so
//! a `uint place[12]` would read dword 4*k; the `uint4` form reads dword k. A constant
//! buffer the title binds as a root view takes no place: ours reads it at the
//! title's own register.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

use victory_shader::emit::UserData;
use victory_shader::{ResourceType, RootType, UsedResource};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;

use super::COUNT;
use crate::pipeline::Translated;

/// Heap indices a places block holds (`uint4 place4[3]` in the header of our HLSL, read through `PLACE(k)`).
pub(crate) const PLACES: usize = 12;
/// Constant dwords a places block holds (`uint4 word4`, read through `WORD(k)`).
pub(crate) const WORDS: usize = 4;
/// Dwords of the places block: the root constants of the twin's parameter.
pub(crate) const DWORDS: usize = PLACES + WORDS;
// the header's registers: whole `uint4`s for the heap indices, one for the constants
const _: () = assert!(PLACES % 4 == 0 && WORDS == 4 && DWORDS == 16);

/// The dword of the places block that holds heap index `k` (`PLACE(k)` of the header: `place4[k >> 2][k & 3]`).
pub(crate) const fn place_dword(k: usize) -> usize {
    k
}

/// The dword of the places block that holds constant `k` (`WORD(k)` of the header: `word4[k & 3]`, after the heap indices).
pub(crate) const fn word_dword(k: usize) -> usize {
    PLACES + k
}
/// Slots an entry may declare, root constant buffers included, which take no place.
pub(crate) const SLOTS: usize = 32;

/// What a slot is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Kind {
    /// A shader resource view in a descriptor table.
    Srv,
    /// An unordered access view in a descriptor table.
    Uav,
    /// A constant buffer: a view in a table, or a root view of the title's.
    Cbv,
    /// Dwords of the title's root constants, passed through to `word[]`.
    Constant,
}

/// The shape of what a slot's view looks at.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Shape {
    Tex2D,
    Tex3D,
    Cube,
    /// A buffer read as raw words.
    Raw,
    /// A buffer read as records of this many bytes (the used entry's stride).
    Structured(u32),
    /// This many dwords: of root constants for [`Kind::Constant`], of constant buffer for [`Kind::Cbv`].
    Words(u32),
}

/// How big the image or buffer of a slot is. Extents are width, height and depth (array size for a 2D view); a buffer's are its resource's bytes, 1 and 1 (the resource, not the view's range).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Size {
    Any,
    /// Covered by the groups of this dispatch: on each axis, more than one group's less of threads and no more than all of them. Textures only.
    Groups,
    /// Half of what the groups cover, each axis rounded up (a covered `n` is half-sized `(n + 1) / 2`). Textures only.
    Half,
    /// The same extents as the slot at this index of the entry.
    SameAs(usize),
    Exactly(u64, u32, u32),
}

/// What our code does with the view.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Access {
    Read,
    Write,
    ReadWrite,
}

impl Access {
    pub(crate) fn writes(self) -> bool {
        matches!(self, Access::Write | Access::ReadWrite)
    }
}

/// How long what is written lives. Read by the check mode ([`super::check`]) to decide how a written view is compared; resolve and places do not look at it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Keeps {
    /// Used up within the frame.
    Frame,
    /// Read again in a later frame (history).
    Feedback,
    /// The title's own CPU may read it.
    Cpu,
    /// A buffer of records (`Shape::Structured`) whose order comes from atomics and may differ between runs of the title's own program: used within the frame, and compared as a set of records.
    Set,
}

/// Where the title's program finds the slot.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum At {
    /// An exact place: root parameter `root`, and for a table the dword of the entry within it (`UsedResource::table_offset_dwords`); for a constant the dword of the root constants; for a root constant buffer the root parameter only. A place given wins over [`At::Only`]'s count of what fits.
    Place { root: u8, dword: u32 },
    /// The one entry of the program's used list that fits the slot's kind and stride. Two fit or none: the container is refused.
    Only,
}

/// One input or output of a program of ours.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Slot {
    /// For logs.
    pub(crate) name: &'static str,
    pub(crate) kind: Kind,
    pub(crate) shape: Shape,
    /// The formats the view may have, as the host's view has it; empty for any (buffers).
    pub(crate) formats: &'static [DXGI_FORMAT],
    pub(crate) size: Size,
    pub(crate) access: Access,
    #[allow(dead_code)] // read by the check mode of a later step
    pub(crate) keeps: Keeps,
    pub(crate) at: At,
}

/// Why a container's variant of a program is refused for good (counted per entry, logged once per container).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Why {
    /// The program can store through raw addresses: what it writes is not known.
    AddressStores,
    /// More slots than the places block holds.
    TooMany,
    /// The entry's own declaration does not hold together (a kind and shape that do not go, a size that needs another, a constant with no place).
    BadSlot,
    /// No entry of the program's used list fits the slot.
    Missing,
    /// Two or more entries fit, and the slot gave no place.
    Ambiguous,
    /// The place the slot names is not one the title's program reads.
    NotRead,
    /// Ours writes a view the title's program cannot write.
    WritesMore,
    /// A constant dword ours reads is not one the title's program reads.
    ConstantNotRead,
}

impl Why {
    const ALL: [Why; 8] = [
        Why::AddressStores,
        Why::TooMany,
        Why::BadSlot,
        Why::Missing,
        Why::Ambiguous,
        Why::NotRead,
        Why::WritesMore,
        Why::ConstantNotRead,
    ];

    pub(crate) fn text(self) -> &'static str {
        match self {
            Why::AddressStores => "the program stores through addresses",
            Why::TooMany => "too many slots",
            Why::BadSlot => "a slot that does not hold together",
            Why::Missing => "a slot with no entry",
            Why::Ambiguous => "a slot with two entries",
            Why::NotRead => "a place the program does not read",
            Why::WritesMore => "a write the program does not make",
            Why::ConstantNotRead => "a constant the program does not read",
        }
    }
}

/// A refusal: the reason and the slot it is about ("" for one about the whole program).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Refusal {
    pub(crate) why: Why,
    pub(crate) slot: &'static str,
}

/// What resolve knows of the title's program, borrowed from its translation. Built from a [`Translated`] ([`Facts::of`]); tests build it by hand.
#[derive(Clone, Copy, Default)]
pub(crate) struct Facts<'a> {
    /// The descriptor ranges its native program reads, by root parameter.
    pub(crate) used: &'a [UsedResource],
    /// The user-data dwords its translation reads (root constants among them).
    pub(crate) user_data: &'a [UserData],
    /// The root parameters it reads as constant buffers.
    pub(crate) root_cbvs: &'a [u8],
    /// It can store to buffer memory.
    pub(crate) stores: bool,
    /// It can store to a texture.
    pub(crate) writes: bool,
    /// It can store through raw addresses.
    pub(crate) stores_by_address: bool,
}

impl<'a> Facts<'a> {
    pub(crate) fn of(t: &'a Translated) -> Self {
        Facts {
            used: &t.used,
            user_data: &t.host.user_data,
            root_cbvs: &t.host.root_cbvs,
            stores: t.stores,
            writes: t.writes,
            stores_by_address: t.stores_by_address,
        }
    }
}

/// Where a resolved slot's value comes from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Source {
    /// A view in a descriptor table of the title's: root parameter, dword of the entry.
    Table { root: u8, dword: u32 },
    /// A root constant buffer: bound at the title's register already, no place.
    RootCbv { root: u8 },
    /// `count` consecutive dwords of the root constants from `dword`.
    Constants { root: u8, dword: u32, count: u32 },
}

/// A slot matched against the program.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Bound {
    /// Index in the entry's slot list.
    pub(crate) slot: usize,
    /// First index in `place[]` or `word[]` it takes (unused for a root constant buffer).
    pub(crate) index: u8,
    pub(crate) from: Source,
}

/// The slots of an entry matched against one container's program.
#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub(crate) struct Resolved {
    pub(crate) bound: Vec<Bound>,
}

fn table_kind(kind: Kind) -> Option<ResourceType> {
    match kind {
        Kind::Srv => Some(ResourceType::Srv),
        Kind::Uav => Some(ResourceType::Uav),
        Kind::Cbv => Some(ResourceType::Cbv),
        Kind::Constant => None,
    }
}

/// The distinct table entries `facts` reads that fit `slot`'s kind and, for a structured buffer, its stride: (root parameter, dword). The title's program may read one range more than once.
fn table_fits(facts: &Facts, slot: &Slot) -> Vec<(u8, u32)> {
    let Some(kind) = table_kind(slot.kind) else {
        return Vec::new();
    };
    let mut fits: Vec<(u8, u32)> = facts
        .used
        .iter()
        .filter(|u| u.kind == kind && u.root == RootType::Table)
        .filter(|u| match slot.shape {
            Shape::Structured(stride) => u.stride == stride,
            _ => true,
        })
        .map(|u| (u.slot, u.table_offset_dwords))
        .collect();
    fits.sort_unstable();
    fits.dedup();
    fits
}

/// Whether the entry's declaration of slot `i` holds together on its own, before any program is looked at.
fn declared_well(slots: &[Slot], i: usize) -> bool {
    let slot = &slots[i];
    let shape_ok = match slot.kind {
        Kind::Srv | Kind::Uav => matches!(
            slot.shape,
            Shape::Tex2D | Shape::Tex3D | Shape::Cube | Shape::Raw | Shape::Structured(_)
        ),
        Kind::Cbv | Kind::Constant => matches!(slot.shape, Shape::Words(n) if n > 0),
    };
    let access_ok = slot.kind == Kind::Uav || slot.access == Access::Read;
    // a constant is a value of the title's root constants: it has a place or it has nothing
    let at_ok = slot.kind != Kind::Constant || matches!(slot.at, At::Place { .. });
    let texture = matches!(slot.shape, Shape::Tex2D | Shape::Tex3D);
    let size_ok = match slot.size {
        Size::Groups | Size::Half => texture,
        // only a view the dispatch looks at has an extent to share: a table's texture or buffer, not a constant or a constant buffer
        Size::SameAs(other) => {
            other != i
                && slots.get(other).is_some_and(|o| {
                    matches!(o.kind, Kind::Srv | Kind::Uav) && !matches!(o.shape, Shape::Words(_))
                })
        }
        Size::Any | Size::Exactly(..) => true,
    };
    shape_ok && access_ok && at_ok && size_ok
}

/// Matches `slots` against the program `facts` describes. Pure: no device, no title memory. Called once per container, from [`Outcome::of`].
///
/// The checks, in order: the program does not store by address; the slots fit the places block; each slot holds together; each view slot has exactly one entry or its given place, of the right kind (and stride), that the program reads; a slot that writes is a view the program can write (a texture when it stores to textures, a buffer when it stores to buffers); each constant dword is one the program reads.
pub(crate) fn resolve(slots: &[Slot], facts: &Facts) -> Result<Resolved, Refusal> {
    let whole = |why| Refusal { why, slot: "" };
    if facts.stores_by_address {
        return Err(whole(Why::AddressStores));
    }
    if slots.len() > SLOTS {
        return Err(whole(Why::TooMany));
    }
    let mut bound = Vec::with_capacity(slots.len());
    // next free index in place[] and word[]
    let (mut place, mut word) = (0usize, 0usize);
    for (i, slot) in slots.iter().enumerate() {
        let refuse = |why| Refusal {
            why,
            slot: slot.name,
        };
        if !declared_well(slots, i) {
            return Err(refuse(Why::BadSlot));
        }
        // ours writes what the title's program can write: anything at all for a
        // buffer, a texture for a texture (the translator keeps no per-view
        // record of stores, so this is the finest it can be said)
        if slot.access.writes() {
            let texture = matches!(slot.shape, Shape::Tex2D | Shape::Tex3D | Shape::Cube);
            if !(if texture { facts.writes } else { facts.stores }) {
                return Err(refuse(Why::WritesMore));
            }
        }
        // a constant buffer the title binds as a root view: bound at its own register already
        if let (Kind::Cbv, At::Place { root, .. }) = (slot.kind, slot.at)
            && facts.root_cbvs.contains(&root)
        {
            bound.push(Bound {
                slot: i,
                index: 0,
                from: Source::RootCbv { root },
            });
            continue;
        }
        match (slot.kind, slot.shape, slot.at) {
            (Kind::Constant, Shape::Words(count), At::Place { root, dword }) => {
                let read = |k: u32| {
                    facts.user_data.iter().any(|u| {
                        u.root == RootType::Constants
                            && u.slot == root
                            && dword.checked_add(k) == Some(u.dword)
                    })
                };
                if !(0..count).all(read) {
                    return Err(refuse(Why::ConstantNotRead));
                }
                if word + count as usize > WORDS {
                    return Err(whole(Why::TooMany));
                }
                bound.push(Bound {
                    slot: i,
                    index: word as u8,
                    from: Source::Constants { root, dword, count },
                });
                word += count as usize;
            }
            _ => {
                let fits = table_fits(facts, slot);
                let (root, dword) = match slot.at {
                    At::Place { root, dword } => {
                        if !fits.contains(&(root, dword)) {
                            return Err(refuse(Why::NotRead));
                        }
                        (root, dword)
                    }
                    // a root constant buffer the program reads counts as an entry too, so that
                    // "the only constant buffer" is not a table's while a root one exists
                    At::Only => {
                        let roots: &[u8] = if slot.kind == Kind::Cbv {
                            facts.root_cbvs
                        } else {
                            &[]
                        };
                        match (fits.as_slice(), roots) {
                            ([], []) => return Err(refuse(Why::Missing)),
                            ([only], []) => *only,
                            ([], [root]) => {
                                bound.push(Bound {
                                    slot: i,
                                    index: 0,
                                    from: Source::RootCbv { root: *root },
                                });
                                continue;
                            }
                            _ => return Err(refuse(Why::Ambiguous)),
                        }
                    }
                };
                if place >= PLACES {
                    return Err(whole(Why::TooMany));
                }
                bound.push(Bound {
                    slot: i,
                    index: place as u8,
                    from: Source::Table { root, dword },
                });
                place += 1;
            }
        }
    }
    Ok(Resolved { bound })
}

/// A view as the title bound it, for the checks of a dispatch.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Seen {
    /// Its index in the host's view heap: what `ResourceDescriptorHeap[]` takes.
    pub(crate) index: u32,
    /// Whether the view is a shader resource, an unordered access view or a constant buffer.
    pub(crate) kind: Kind,
    /// D3D12's view dimension: 1 buffer, 4 2D, 8 3D, 9 cube; 0 for a constant buffer.
    pub(crate) dimension: u32,
    /// The format of the host's view at that index (the resource's when the title's view names none, after the host's own adjustments: [`crate::descriptor::host::view_format`]); 0 for a texture view the host refuses, which no slot's `formats` holds.
    pub(crate) format: u32,
    /// Width, height and depth or array size of what the view covers (its first level on, [`texture_extent`]); None where that is not known.
    pub(crate) extent: Option<[u64; 3]>,
}

/// What a dispatch asks of the title's state: the view at a table place, a root constant. Implemented by the draw state; tests implement it over a list.
pub(crate) trait Titles {
    /// The view at dword `dword` of the descriptor table the title set at root parameter `root`.
    fn view(&self, root: u8, dword: u32) -> Option<Seen>;
    /// Dword `dword` of the root constants the title set at root parameter `root`.
    fn constant(&self, root: u8, dword: u32) -> Option<u32>;
    /// What the unordered view at that place looks at, for the shadow of check mode ([`super::check`]); None where it cannot be said (the default: that view is not checked).
    fn target(&self, _root: u8, _dword: u32) -> Option<super::check::Target> {
        None
    }
    /// Whether typed loads from an unordered view of `format` (a `DXGI_FORMAT`) are defined on the device, which the passes of check mode make from every written image ([`super::check`]). The default is that they are: the host's answer is in `pipeline::refused::typed_load`.
    fn typed_load(&self, _format: u32) -> bool {
        true
    }
}

/// The threads of a dispatch: groups, and threads in a group.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Grid {
    pub(crate) groups: [u32; 3],
    pub(crate) threads: [u32; 3],
}

/// Why a dispatch of a resolved program is left to the title's.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Miss {
    /// The container's variant was refused at resolve.
    Unresolved,
    /// No view at the place, or a view of memory the host has no view of.
    NoView,
    /// Another kind of view (a shader view where an unordered one is wanted).
    Kind,
    /// Another shape (a buffer where a 2D image is wanted).
    Shape,
    /// Another format.
    Format,
    /// Another size.
    Size,
    /// A root constant the title did not set.
    Constant,
    /// The twin is not made yet (its code or its pipeline state is still on the worker).
    TwinNotReady,
    /// The twin was not made and will not be this run.
    TwinRefused,
    /// The entry's group is not in place (another member's switch is off, or the group is held out).
    Group,
    /// The entry's own group counts cannot be made from this dispatch's (an indirect dispatch, or counts its conversion refuses).
    Groups,
    /// Indirect executions are joined (`VICTORY_INDIRECT_MERGE=1`): a joined or held execution is recorded under the state of an earlier call, so ours is not put in place of an indirect dispatch then.
    Merged,
}

impl Miss {
    const ALL: [Miss; 12] = [
        Miss::Unresolved,
        Miss::NoView,
        Miss::Kind,
        Miss::Shape,
        Miss::Format,
        Miss::Size,
        Miss::Constant,
        Miss::TwinNotReady,
        Miss::TwinRefused,
        Miss::Group,
        Miss::Groups,
        Miss::Merged,
    ];

    /// Whether this miss is about the contract (a view, a size, a variant, a count), which holds the entry's group out for a while, and not about the twin or the group itself, which say nothing of the contract.
    pub(crate) fn contract(self) -> bool {
        !matches!(
            self,
            Miss::TwinNotReady | Miss::TwinRefused | Miss::Group | Miss::Merged
        )
    }

    pub(crate) fn text(self) -> &'static str {
        match self {
            Miss::Unresolved => "variant not resolved",
            Miss::NoView => "slot not found",
            Miss::Kind => "another kind of view",
            Miss::Shape => "another shape",
            Miss::Format => "another format",
            Miss::Size => "another size",
            Miss::Constant => "constant not set",
            Miss::TwinNotReady => "twin not ready",
            Miss::TwinRefused => "twin not made",
            Miss::Group => "group not in place",
            Miss::Groups => "groups not convertible",
            Miss::Merged => "indirect executions joined",
        }
    }
}

/// The index in the host's view heap of the descriptor at `dword` of a table that starts `start` bytes into the heap, if it is one entry of the heap (32 bytes each) and within its `count` entries. Both inputs come from the title.
pub(crate) fn heap_index(start: u32, dword: u32, count: u32) -> Option<u32> {
    let bytes = u64::from(start) + u64::from(dword) * 4;
    if bytes % 32 != 0 {
        return None;
    }
    u32::try_from(bytes / 32).ok().filter(|&i| i < count)
}

/// The view dimension a shape needs.
fn dimension_of(shape: Shape) -> u32 {
    match shape {
        Shape::Tex2D => 4,
        Shape::Tex3D => 8,
        Shape::Cube => 9,
        Shape::Raw | Shape::Structured(_) => 1,
        // a constant buffer's view has no dimension
        Shape::Words(_) => 0,
    }
}

/// Axes of an image's extent that count for a shape.
fn axes_of(shape: Shape) -> usize {
    match shape {
        Shape::Tex3D => 3,
        Shape::Tex2D | Shape::Cube => 2,
        _ => 1,
    }
}

/// Whether an `extent` on one axis is covered by `groups` groups of `threads`: more than all but one of them, and no more than all.
fn covered(extent: u64, groups: u32, threads: u32) -> bool {
    let (g, t) = (u64::from(groups), u64::from(threads));
    g > 0 && t > 0 && extent > (g - 1) * t && extent <= g * t
}

/// Whether `extent` is half of an extent that `groups` groups of `threads` cover: the covered one is `2 * extent` or `2 * extent - 1` (half of an odd size rounds up).
fn half_covered(extent: u64, groups: u32, threads: u32) -> bool {
    extent > 0
        && (covered(extent.saturating_mul(2), groups, threads)
            || covered(extent.saturating_mul(2) - 1, groups, threads))
}

/// Whether the view `seen` has the size slot `slot` asks. `others` are the views of the entry's slots by index.
fn size_fits(slot: &Slot, seen: &Seen, grid: &Grid, others: &[Option<Seen>]) -> bool {
    let axes = axes_of(slot.shape);
    match slot.size {
        Size::Any => true,
        Size::Groups => seen
            .extent
            .is_some_and(|e| (0..axes).all(|a| covered(e[a], grid.groups[a], grid.threads[a]))),
        Size::Half => seen.extent.is_some_and(|e| {
            (0..axes).all(|a| half_covered(e[a], grid.groups[a], grid.threads[a]))
        }),
        Size::SameAs(other) => match (
            seen.extent,
            others.get(other).copied().flatten().and_then(|s| s.extent),
        ) {
            (Some(a), Some(b)) => a[..axes.max(1)] == b[..axes.max(1)],
            _ => false,
        },
        Size::Exactly(w, h, d) => seen.extent == Some([w, u64::from(h), u64::from(d)]),
    }
}

/// A buffer view as the dispatch looks at it: dimension 1, the format word of the title's view (0 for none), and the resource's `len` bytes (the resource, not the view's range). Pure; the draw state calls it for a title buffer, which has no host texture to ask.
pub(crate) fn buffer_seen(index: u32, kind: Kind, format_word: u32, len: u64) -> Seen {
    Seen {
        index,
        kind,
        dimension: 1,
        format: crate::resource::pc_format(format_word),
        extent: Some([len, 1, 1]),
    }
}

/// The dimension of the view a texture has when the title gave no description: its resource's own, the way D3D12 makes a default view (2D, 2D array, multisampled, multisampled array, or 3D for a volume).
pub(crate) fn default_dimension(volume: bool, array_size: u32, samples: u32) -> u32 {
    match (volume, samples > 1, array_size > 1) {
        (true, _, _) => 8,
        (false, false, false) => 4,
        (false, false, true) => 5,
        (false, true, false) => 6,
        (false, true, true) => 7,
    }
}

/// Width, height and depth of what a texture view covers, from the host copy's `host` extent (its level 0, array size in the third) whose level 0 is the title's level `base`. `words` is the title's view description (None: the resource's own, whole); `dimension` its view dimension, `unordered` which kind of description it is: a shader view keeps its first level in word 4, an unordered one in word 2. The first level is shifted out of each axis (at least 1) and the host copy must hold it. None where the extent cannot be said: a first level the host copy does not hold, a view of part of an array or volume, a view dimension that is not 2D, 2D array, 3D or cube.
pub(crate) fn texture_extent(
    dimension: u32,
    unordered: bool,
    words: Option<&[u32; 10]>,
    base: u32,
    host: [u64; 3],
) -> Option<[u64; 3]> {
    // the word of the view's first level, and for 3D and array views the words of its slice range
    let (first, slices) = match words {
        None => (0, None),
        Some(w) => match (dimension, unordered) {
            (4 | 8 | 9, false) => (w[4], None),
            (5, false) => (w[4], Some((w[6], w[7]))),
            (4, true) => (w[2], None),
            (5 | 8, true) => (w[2], Some((w[3], w[4]))),
            _ => return None,
        },
    };
    // the host copy holds the title's levels from `base` on
    let level = first.checked_sub(base)?;
    let shifted = |n: u64| n.checked_shr(level).unwrap_or(0).max(1);
    let (w, h) = (shifted(host[0]), shifted(host[1]));
    match dimension {
        4 => Some([w, h, 1]),
        9 => Some([w, h, 6]),
        8 => {
            let depth = shifted(host[2]);
            match slices {
                None => Some([w, h, depth]),
                // the whole volume only: from slice 0, all of it (-1) or its depth
                Some((0, n)) if n == u32::MAX || u64::from(n) == depth => Some([w, h, depth]),
                Some(_) => None,
            }
        }
        5 => match slices {
            // the whole array only; a default view of an array shows all of it
            None => Some([w, h, host[2]]),
            Some((0, n)) if n == u32::MAX || u64::from(n) == host[2] => Some([w, h, host[2]]),
            Some(_) => None,
        },
        _ => None,
    }
}

/// The places block of a dispatch of a program of `slots` resolved as `resolved`, or why this dispatch is left to the title's. Every view is looked at as `titles` has it bound; the block holds heap indices in `[0, PLACES)` and constants in `[PLACES, DWORDS)`. No allocation and no lock of its own (what `titles` takes is its own business); any thread that records a dispatch.
pub(crate) fn places(
    slots: &[Slot],
    resolved: &Resolved,
    grid: &Grid,
    titles: &impl Titles,
) -> Result<[u32; DWORDS], Miss> {
    let mut block = [0u32; DWORDS];
    // the views by slot, first all of them, so that a size may refer to another slot
    let mut seen: [Option<Seen>; SLOTS] = [None; SLOTS];
    for b in &resolved.bound {
        let (Some(slot), Some(at)) = (slots.get(b.slot), seen.get_mut(b.slot)) else {
            return Err(Miss::Unresolved);
        };
        match b.from {
            Source::Table { root, dword } => {
                let view = titles.view(root, dword).ok_or(Miss::NoView)?;
                // a constant buffer's view is no dimension; the kinds must agree
                if view.kind != slot.kind {
                    return Err(Miss::Kind);
                }
                if view.dimension != dimension_of(slot.shape) {
                    return Err(Miss::Shape);
                }
                // a texture view the host refuses has no format
                if !matches!(view.dimension, 0 | 1) && view.format == 0 {
                    return Err(Miss::Format);
                }
                if !slot.formats.is_empty()
                    && !slot.formats.iter().any(|f| f.0 as u32 == view.format)
                {
                    return Err(Miss::Format);
                }
                *at = Some(view);
            }
            Source::RootCbv { .. } | Source::Constants { .. } => {}
        }
    }
    for b in &resolved.bound {
        let slot = &slots[b.slot];
        match b.from {
            Source::Table { .. } => {
                let Some(view) = seen[b.slot] else {
                    return Err(Miss::NoView);
                };
                // a constant buffer's size, in bytes, must hold the dwords asked
                let size_ok = match (slot.kind, slot.shape) {
                    (Kind::Cbv, Shape::Words(n)) => {
                        view.extent.is_some_and(|e| e[0] >= u64::from(n) * 4)
                    }
                    _ => size_fits(slot, &view, grid, &seen),
                };
                if !size_ok {
                    return Err(Miss::Size);
                }
                // a view's place is one of the block's heap indices, not a constant's
                if usize::from(b.index) >= PLACES {
                    return Err(Miss::Unresolved);
                }
                block[place_dword(usize::from(b.index))] = view.index;
            }
            Source::RootCbv { .. } => {}
            Source::Constants { root, dword, count } => {
                // the constants' words are the block's last WORDS dwords
                if usize::from(b.index) + count as usize > WORDS {
                    return Err(Miss::Unresolved);
                }
                for k in 0..count {
                    let value = dword
                        .checked_add(k)
                        .and_then(|d| titles.constant(root, d))
                        .ok_or(Miss::Constant)?;
                    block[word_dword(usize::from(b.index) + k as usize)] = value;
                }
            }
        }
    }
    Ok(block)
}

/// The slots of an entry resolved for one container, and whether the container's views were listed (`VICTORY_OURS_TABLES`). Kept on the shader, made once.
pub(crate) struct Outcome {
    pub(crate) resolved: Result<Resolved, Refusal>,
    listed: AtomicBool,
}

impl Outcome {
    /// Resolves entry `index`'s slots against `facts` (the program of the container `hash`), counts the result for the entry's line, and logs a refusal once. Called once per container (a `OnceLock` on the shader), on the thread that first binds it.
    pub(crate) fn of(index: u8, facts: &Facts, hash: &str) -> Outcome {
        let Some(entry) = super::entry(index) else {
            return Outcome {
                resolved: Err(Refusal {
                    why: Why::BadSlot,
                    slot: "",
                }),
                listed: AtomicBool::new(false),
            };
        };
        let resolved = resolve(entry.slots, facts);
        match &resolved {
            Ok(_) => note_resolved(index),
            Err(refusal) => {
                note_refused(index, refusal.why);
                tracing::info!(
                    "our program {} (container {hash}): not replaced, {}{}",
                    entry.name(),
                    refusal.why.text(),
                    if refusal.slot.is_empty() {
                        String::new()
                    } else {
                        format!(" ({})", refusal.slot)
                    }
                );
            }
        }
        Outcome {
            resolved,
            listed: AtomicBool::new(false),
        }
    }

    /// True the first time it is asked, for the once-per-container listing of the tables.
    pub(crate) fn first_listing(&self) -> bool {
        !self.listed.swap(true, Relaxed)
    }
}

/// Containers resolved, by entry.
static RESOLVED: [AtomicU64; COUNT] = [const { AtomicU64::new(0) }; COUNT];
/// Containers refused, by entry and reason.
static REFUSED: [[AtomicU64; Why::ALL.len()]; COUNT] =
    [const { [const { AtomicU64::new(0) }; Why::ALL.len()] }; COUNT];
/// Dispatches left to the title's, by entry and reason.
static MISSED: [[AtomicU64; Miss::ALL.len()]; COUNT] =
    [const { [const { AtomicU64::new(0) }; Miss::ALL.len()] }; COUNT];

fn note_resolved(index: u8) {
    if let Some(n) = RESOLVED.get(usize::from(index)) {
        n.fetch_add(1, Relaxed);
    }
}

fn note_refused(index: u8, why: Why) {
    if let Some(n) = REFUSED
        .get(usize::from(index))
        .and_then(|r| r.get(why as usize))
    {
        n.fetch_add(1, Relaxed);
    }
}

/// A dispatch of entry `index` was left to the title's, for `why` (counted for the line).
pub(crate) fn note_miss(index: u8, why: Miss) {
    if let Some(n) = MISSED
        .get(usize::from(index))
        .and_then(|r| r.get(why as usize))
    {
        n.fetch_add(1, Relaxed);
    }
}

/// The part of an entry's line about its contract: containers resolved, refused with the reasons, and dispatches left to the title's with theirs. Empty until something is counted.
pub(crate) fn summary(index: usize) -> String {
    let (Some(resolved), Some(refused), Some(missed)) =
        (RESOLVED.get(index), REFUSED.get(index), MISSED.get(index))
    else {
        return String::new();
    };
    let resolved = resolved.load(Relaxed);
    let reasons = |counts: &[AtomicU64], text: &dyn Fn(usize) -> &'static str| {
        counts
            .iter()
            .enumerate()
            .filter_map(|(i, n)| {
                let n = n.load(Relaxed);
                (n > 0).then(|| format!("{n} {}", text(i)))
            })
            .collect::<Vec<_>>()
    };
    let refused = reasons(refused, &|i| Why::ALL[i].text());
    let missed = reasons(missed, &|i| Miss::ALL[i].text());
    if resolved == 0 && refused.is_empty() && missed.is_empty() {
        return String::new();
    }
    let mut text = format!("{resolved} variants resolved");
    if !refused.is_empty() {
        text += &format!(", refused: {}", refused.join(", "));
    }
    if !missed.is_empty() {
        text += &format!(", dispatches left to the title's: {}", missed.join(", "));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const R16: DXGI_FORMAT = DXGI_FORMAT(54);
    const R32: DXGI_FORMAT = DXGI_FORMAT(41);

    fn used(kind: ResourceType, slot: u8, offset: u32, stride: u32) -> UsedResource {
        UsedResource {
            kind,
            root: RootType::Table,
            table_offset_dwords: offset,
            lower_bound: 0,
            stride,
            dwords: 8,
            user_data: 0,
            slot,
        }
    }

    fn constant(slot: u8, dword: u32) -> UserData {
        UserData {
            index: 0,
            slot,
            root: RootType::Constants,
            dword,
        }
    }

    fn slot(name: &'static str, kind: Kind, shape: Shape, at: At) -> Slot {
        Slot {
            name,
            kind,
            shape,
            formats: &[],
            size: Size::Any,
            access: if kind == Kind::Uav {
                Access::Write
            } else {
                Access::Read
            },
            keeps: Keeps::Frame,
            at,
        }
    }

    fn facts<'a>(used: &'a [UsedResource], user_data: &'a [UserData]) -> Facts<'a> {
        Facts {
            used,
            user_data,
            root_cbvs: &[],
            stores: true,
            writes: true,
            stores_by_address: false,
        }
    }

    #[test]
    fn one_fit_resolves() {
        let u = [
            used(ResourceType::Srv, 0, 8, 0),
            used(ResourceType::Uav, 0, 16, 0),
        ];
        let slots = [
            slot("in", Kind::Srv, Shape::Tex2D, At::Only),
            slot("out", Kind::Uav, Shape::Tex2D, At::Only),
        ];
        let r = resolve(&slots, &facts(&u, &[])).unwrap();
        assert_eq!(
            r.bound,
            [
                Bound {
                    slot: 0,
                    index: 0,
                    from: Source::Table { root: 0, dword: 8 }
                },
                Bound {
                    slot: 1,
                    index: 1,
                    from: Source::Table { root: 0, dword: 16 }
                },
            ]
        );
    }

    #[test]
    fn two_fits_refuse_and_none_refuses() {
        let two = [
            used(ResourceType::Srv, 0, 0, 0),
            used(ResourceType::Srv, 0, 8, 0),
        ];
        let s = [slot("in", Kind::Srv, Shape::Tex2D, At::Only)];
        assert_eq!(
            resolve(&s, &facts(&two, &[])),
            Err(Refusal {
                why: Why::Ambiguous,
                slot: "in"
            })
        );
        // another kind of entry is no fit
        let other = [used(ResourceType::Uav, 0, 0, 0)];
        assert_eq!(
            resolve(&s, &facts(&other, &[])),
            Err(Refusal {
                why: Why::Missing,
                slot: "in"
            })
        );
        assert_eq!(
            resolve(&s, &facts(&[], &[])),
            Err(Refusal {
                why: Why::Missing,
                slot: "in"
            })
        );
        // the same range read twice is one entry
        let twice = [
            used(ResourceType::Srv, 1, 24, 0),
            used(ResourceType::Srv, 1, 24, 0),
        ];
        assert!(resolve(&s, &facts(&twice, &[])).is_ok());
    }

    #[test]
    fn a_stride_tells_structured_buffers_apart() {
        let u = [
            used(ResourceType::Srv, 0, 0, 16),
            used(ResourceType::Srv, 0, 8, 32),
        ];
        let s = [slot("recs", Kind::Srv, Shape::Structured(32), At::Only)];
        let r = resolve(&s, &facts(&u, &[])).unwrap();
        assert_eq!(r.bound[0].from, Source::Table { root: 0, dword: 8 });
        let none = [slot("recs", Kind::Srv, Shape::Structured(64), At::Only)];
        assert_eq!(
            resolve(&none, &facts(&u, &[])).unwrap_err().why,
            Why::Missing
        );
    }

    #[test]
    fn a_place_given_wins_over_only() {
        // two entries fit: Only refuses, a place picks the one it names
        let u = [
            used(ResourceType::Srv, 0, 0, 0),
            used(ResourceType::Srv, 2, 40, 0),
        ];
        let s = [slot(
            "in",
            Kind::Srv,
            Shape::Tex2D,
            At::Place { root: 2, dword: 40 },
        )];
        assert_eq!(
            resolve(&s, &facts(&u, &[])).unwrap().bound[0].from,
            Source::Table { root: 2, dword: 40 }
        );
        // a place the program does not read is refused, though another entry fits
        let off = [slot(
            "in",
            Kind::Srv,
            Shape::Tex2D,
            At::Place { root: 2, dword: 48 },
        )];
        assert_eq!(
            resolve(&off, &facts(&u, &[])),
            Err(Refusal {
                why: Why::NotRead,
                slot: "in"
            })
        );
        // the place of another kind is not read as this one
        let wrong = [slot(
            "out",
            Kind::Uav,
            Shape::Tex2D,
            At::Place { root: 2, dword: 40 },
        )];
        assert_eq!(
            resolve(&wrong, &facts(&u, &[])).unwrap_err().why,
            Why::NotRead
        );
    }

    #[test]
    fn ours_may_not_write_or_read_more_than_the_program() {
        let u = [
            used(ResourceType::Uav, 0, 0, 0),
            used(ResourceType::Uav, 0, 8, 0),
        ];
        let tex = [slot(
            "out",
            Kind::Uav,
            Shape::Tex2D,
            At::Place { root: 0, dword: 0 },
        )];
        let buf = [slot(
            "out",
            Kind::Uav,
            Shape::Raw,
            At::Place { root: 0, dword: 8 },
        )];
        // a program that stores to buffers only: ours may write a buffer, not a texture
        let f = Facts {
            writes: false,
            ..facts(&u, &[])
        };
        assert_eq!(
            resolve(&tex, &f),
            Err(Refusal {
                why: Why::WritesMore,
                slot: "out"
            })
        );
        assert!(resolve(&buf, &f).is_ok());
        // and one that stores to textures only the other way round
        let f = Facts {
            stores: false,
            ..facts(&u, &[])
        };
        assert!(resolve(&tex, &f).is_ok());
        assert_eq!(resolve(&buf, &f).unwrap_err().why, Why::WritesMore);
        // a slot ours only reads asks nothing of the stores
        let read = [Slot {
            access: Access::Read,
            ..tex[0]
        }];
        let f = Facts {
            stores: false,
            writes: false,
            ..facts(&u, &[])
        };
        assert!(resolve(&read, &f).is_ok());
        // a view the program does not read at all
        let missing = [slot(
            "in",
            Kind::Srv,
            Shape::Tex2D,
            At::Place { root: 0, dword: 0 },
        )];
        assert_eq!(
            resolve(&missing, &facts(&u, &[])).unwrap_err().why,
            Why::NotRead
        );
        // constants: every dword ours reads is read by the program
        let c = [slot(
            "c",
            Kind::Constant,
            Shape::Words(2),
            At::Place { root: 3, dword: 4 },
        )];
        let ud = [constant(3, 4)];
        assert_eq!(
            resolve(&c, &facts(&[], &ud)),
            Err(Refusal {
                why: Why::ConstantNotRead,
                slot: "c"
            })
        );
        let ud = [constant(3, 4), constant(3, 5)];
        let r = resolve(&c, &facts(&[], &ud)).unwrap();
        assert_eq!(
            r.bound[0].from,
            Source::Constants {
                root: 3,
                dword: 4,
                count: 2
            }
        );
        // a table's user data is not a constant
        let table = [
            UserData {
                index: 0,
                slot: 3,
                root: RootType::Table,
                dword: 4,
            },
            constant(3, 5),
        ];
        assert_eq!(
            resolve(&c, &facts(&[], &table)).unwrap_err().why,
            Why::ConstantNotRead
        );
        // a program that stores by address has no known write set
        let f = Facts {
            stores_by_address: true,
            ..facts(&u, &[])
        };
        assert_eq!(
            resolve(&buf, &f).unwrap_err(),
            Refusal {
                why: Why::AddressStores,
                slot: ""
            }
        );
    }

    #[test]
    fn declarations_that_do_not_hold_together_are_refused() {
        let u = [used(ResourceType::Srv, 0, 0, 0)];
        let f = facts(&u, &[]);
        let bad = |s: Slot| resolve(&[s], &f).unwrap_err().why;
        let srv = slot("a", Kind::Srv, Shape::Tex2D, At::Only);
        assert_eq!(
            bad(Slot {
                shape: Shape::Words(1),
                ..srv
            }),
            Why::BadSlot
        );
        assert_eq!(
            bad(Slot {
                access: Access::Write,
                ..srv
            }),
            Why::BadSlot
        );
        assert_eq!(
            bad(Slot {
                size: Size::SameAs(0),
                ..srv
            }),
            Why::BadSlot
        );
        assert_eq!(
            bad(Slot {
                size: Size::SameAs(5),
                ..srv
            }),
            Why::BadSlot
        );
        assert_eq!(
            bad(Slot {
                shape: Shape::Raw,
                size: Size::Groups,
                ..srv
            }),
            Why::BadSlot
        );
        assert_eq!(
            bad(slot("c", Kind::Constant, Shape::Words(1), At::Only)),
            Why::BadSlot
        );
        assert_eq!(
            bad(slot(
                "c",
                Kind::Constant,
                Shape::Words(0),
                At::Place { root: 0, dword: 0 }
            )),
            Why::BadSlot
        );
        // a size shared with a constant or a constant buffer has nothing to share
        let same = Slot {
            size: Size::SameAs(1),
            ..srv
        };
        for other in [
            slot(
                "k",
                Kind::Constant,
                Shape::Words(1),
                At::Place { root: 0, dword: 0 },
            ),
            slot(
                "b",
                Kind::Cbv,
                Shape::Words(4),
                At::Place { root: 0, dword: 0 },
            ),
        ] {
            assert_eq!(resolve(&[same, other], &f).unwrap_err().why, Why::BadSlot);
        }
        // an empty list resolves to nothing
        assert_eq!(resolve(&[], &f), Ok(Resolved::default()));
    }

    #[test]
    fn the_places_block_has_room_for_twelve_views_and_four_constants() {
        let u: Vec<_> = (0..13)
            .map(|i| used(ResourceType::Srv, 0, i * 8, 0))
            .collect();
        let many: Vec<Slot> = (0..13)
            .map(|i| {
                slot(
                    "v",
                    Kind::Srv,
                    Shape::Raw,
                    At::Place {
                        root: 0,
                        dword: i * 8,
                    },
                )
            })
            .collect();
        assert!(resolve(&many[..12], &facts(&u, &[])).is_ok());
        assert_eq!(
            resolve(&many, &facts(&u, &[])).unwrap_err().why,
            Why::TooMany
        );
        let ud: Vec<_> = (0..5).map(|d| constant(0, d)).collect();
        let c = |n| {
            [slot(
                "c",
                Kind::Constant,
                Shape::Words(n),
                At::Place { root: 0, dword: 0 },
            )]
        };
        assert!(resolve(&c(4), &facts(&[], &ud)).is_ok());
        assert_eq!(
            resolve(&c(5), &facts(&[], &ud)).unwrap_err().why,
            Why::TooMany
        );
        // more slots than the entry may declare
        let lots: Vec<Slot> = (0..=SLOTS)
            .map(|_| {
                slot(
                    "c",
                    Kind::Cbv,
                    Shape::Words(1),
                    At::Place { root: 1, dword: 0 },
                )
            })
            .collect();
        assert_eq!(
            resolve(&lots, &facts(&[], &[])).unwrap_err().why,
            Why::TooMany
        );
    }

    #[test]
    fn a_root_constant_buffer_takes_no_place() {
        let u = [used(ResourceType::Srv, 0, 0, 0)];
        let f = Facts {
            root_cbvs: &[5],
            ..facts(&u, &[])
        };
        let s = [
            slot(
                "cb",
                Kind::Cbv,
                Shape::Words(4),
                At::Place { root: 5, dword: 0 },
            ),
            slot("in", Kind::Srv, Shape::Tex2D, At::Only),
        ];
        let r = resolve(&s, &f).unwrap();
        assert_eq!(r.bound[0].from, Source::RootCbv { root: 5 });
        // the view after it is the first place
        assert_eq!(r.bound[1].index, 0);
        // as the only constant buffer
        let only = [slot("cb", Kind::Cbv, Shape::Words(4), At::Only)];
        assert_eq!(
            resolve(&only, &f).unwrap().bound[0].from,
            Source::RootCbv { root: 5 }
        );
        // a root one and a table one are two fits
        let both = [used(ResourceType::Cbv, 1, 0, 0)];
        let f = Facts {
            root_cbvs: &[5],
            ..facts(&both, &[])
        };
        assert_eq!(resolve(&only, &f).unwrap_err().why, Why::Ambiguous);
    }

    #[test]
    fn the_heap_index_is_the_byte_offset_over_32() {
        assert_eq!(heap_index(0, 0, 10), Some(0));
        assert_eq!(heap_index(64, 8, 10), Some(3));
        assert_eq!(heap_index(64, 16, 10), Some(4));
        // not on an entry
        assert_eq!(heap_index(16, 0, 10), None);
        assert_eq!(heap_index(0, 4, 10), None);
        // past the heap, and exactly at its end
        assert_eq!(heap_index(0, 8 * 10, 10), None);
        assert_eq!(heap_index(0, 8 * 9, 10), Some(9));
        // garbled values do not wrap
        assert_eq!(heap_index(u32::MAX, u32::MAX, u32::MAX), None);
        assert_eq!(heap_index(0, 0, 0), None);
    }

    /// The title's state as a list of views and constants.
    #[derive(Default)]
    struct Bindings {
        views: HashMap<(u8, u32), Seen>,
        words: HashMap<(u8, u32), u32>,
    }

    impl Titles for Bindings {
        fn view(&self, root: u8, dword: u32) -> Option<Seen> {
            self.views.get(&(root, dword)).copied()
        }
        fn constant(&self, root: u8, dword: u32) -> Option<u32> {
            self.words.get(&(root, dword)).copied()
        }
    }

    fn image(index: u32, kind: Kind, format: DXGI_FORMAT, w: u64, h: u64) -> Seen {
        Seen {
            index,
            kind,
            dimension: 4,
            format: format.0 as u32,
            extent: Some([w, h, 1]),
        }
    }

    const GRID: Grid = Grid {
        groups: [120, 68, 1],
        threads: [8, 8, 1],
    };

    fn two_images() -> ([Slot; 3], Resolved, Bindings) {
        let slots = [
            Slot {
                formats: &[R16, R32],
                size: Size::Groups,
                ..slot("in", Kind::Srv, Shape::Tex2D, At::Only)
            },
            Slot {
                formats: &[R32],
                size: Size::SameAs(0),
                ..slot("out", Kind::Uav, Shape::Tex2D, At::Only)
            },
            slot(
                "scale",
                Kind::Constant,
                Shape::Words(1),
                At::Place { root: 2, dword: 3 },
            ),
        ];
        let resolved = Resolved {
            bound: vec![
                Bound {
                    slot: 0,
                    index: 0,
                    from: Source::Table { root: 0, dword: 0 },
                },
                Bound {
                    slot: 1,
                    index: 1,
                    from: Source::Table { root: 0, dword: 8 },
                },
                Bound {
                    slot: 2,
                    index: 0,
                    from: Source::Constants {
                        root: 2,
                        dword: 3,
                        count: 1,
                    },
                },
            ],
        };
        let mut b = Bindings::default();
        b.views.insert((0, 0), image(7, Kind::Srv, R16, 960, 540));
        b.views.insert((0, 8), image(9, Kind::Uav, R32, 960, 540));
        b.words.insert((2, 3), 0xABCD);
        (slots, resolved, b)
    }

    #[test]
    fn places_gives_heap_indices_and_constants() {
        let (slots, resolved, b) = two_images();
        let block = places(&slots, &resolved, &GRID, &b).unwrap();
        assert_eq!(block[0], 7);
        assert_eq!(block[1], 9);
        assert_eq!(block[PLACES], 0xABCD);
        // nothing else is touched
        assert_eq!(block.iter().filter(|&&w| w != 0).count(), 3);
    }

    #[test]
    fn a_dispatch_whose_views_are_not_the_contracts_is_left_to_the_title() {
        let (slots, resolved, good) = two_images();
        let with = |f: &dyn Fn(&mut Bindings)| {
            let mut b = Bindings {
                views: good.views.clone(),
                words: good.words.clone(),
            };
            f(&mut b);
            places(&slots, &resolved, &GRID, &b)
        };
        assert_eq!(
            with(&|b| {
                b.views.remove(&(0, 0));
            }),
            Err(Miss::NoView)
        );
        assert_eq!(
            with(&|b| {
                b.words.remove(&(2, 3));
            }),
            Err(Miss::Constant)
        );
        // another kind of view
        assert_eq!(
            with(&|b| b.views.get_mut(&(0, 0)).unwrap().kind = Kind::Uav),
            Err(Miss::Kind)
        );
        // a buffer where an image is wanted
        assert_eq!(
            with(&|b| b.views.get_mut(&(0, 0)).unwrap().dimension = 1),
            Err(Miss::Shape)
        );
        // formats: one not listed, and the unlisted typeless
        assert_eq!(
            with(&|b| b.views.get_mut(&(0, 0)).unwrap().format = 28),
            Err(Miss::Format)
        );
        assert_eq!(
            with(&|b| b.views.get_mut(&(0, 0)).unwrap().format = 0),
            Err(Miss::Format)
        );
        // sizes: the groups cover 960 x 544; the image is another
        assert_eq!(
            with(&|b| b.views.get_mut(&(0, 0)).unwrap().extent = Some([1280, 540, 1])),
            Err(Miss::Size)
        );
        // the output must have the input's extents
        assert_eq!(
            with(&|b| b.views.get_mut(&(0, 8)).unwrap().extent = Some([960, 539, 1])),
            Err(Miss::Size)
        );
        // an extent the host does not know cannot be checked, so it is refused
        assert_eq!(
            with(&|b| b.views.get_mut(&(0, 0)).unwrap().extent = None),
            Err(Miss::Size)
        );
        // a resolved list that names a slot the entry does not have
        let bad = Resolved {
            bound: vec![Bound {
                slot: 99,
                index: 0,
                from: Source::Table { root: 0, dword: 0 },
            }],
        };
        assert_eq!(places(&slots, &bad, &GRID, &good), Err(Miss::Unresolved));
        // a place index past the block
        let bad = Resolved {
            bound: vec![Bound {
                slot: 0,
                index: 12,
                from: Source::Table { root: 0, dword: 0 },
            }],
        };
        assert_eq!(places(&slots, &bad, &GRID, &good), Err(Miss::Unresolved));
    }

    #[test]
    fn sizes() {
        // covered: 960 over 120 groups of 8 is exact, 953 is within the last group, 952 is one group short
        assert!(covered(960, 120, 8));
        assert!(covered(953, 120, 8));
        assert!(!covered(952, 120, 8));
        assert!(!covered(961, 120, 8));
        assert!(!covered(1, 0, 8));
        assert!(!covered(1, 1, 0));
        assert!(covered(1, 1, 8));
        // half: 480 is half of 960, 481 half of 961 (not covered by 960), 480 also half of 959
        assert!(half_covered(480, 120, 8));
        assert!(!half_covered(481, 120, 8));
        assert!(
            half_covered(477, 120, 8),
            "954 is covered by the last group"
        );
        assert!(!half_covered(0, 120, 8));
        assert!(!half_covered(u64::MAX, 120, 8), "no overflow");
        // a buffer's exact size
        let s = Slot {
            size: Size::Exactly(256, 1, 1),
            ..slot("b", Kind::Srv, Shape::Raw, At::Only)
        };
        let seen = Seen {
            index: 0,
            kind: Kind::Srv,
            dimension: 1,
            format: 0,
            extent: Some([256, 1, 1]),
        };
        assert!(size_fits(&s, &seen, &GRID, &[]));
        assert!(!size_fits(
            &s,
            &Seen {
                extent: Some([257, 1, 1]),
                ..seen
            },
            &GRID,
            &[]
        ));
        // half of the grid
        let h = Slot {
            size: Size::Half,
            ..slot("h", Kind::Srv, Shape::Tex2D, At::Only)
        };
        let half = image(0, Kind::Srv, R16, 480, 272);
        assert!(size_fits(&h, &half, &GRID, &[]));
        assert!(!size_fits(
            &h,
            &image(0, Kind::Srv, R16, 960, 544),
            &GRID,
            &[]
        ));
        // a constant buffer's size in bytes against the dwords asked
        let slots = [slot(
            "cb",
            Kind::Cbv,
            Shape::Words(4),
            At::Place { root: 1, dword: 0 },
        )];
        let resolved = Resolved {
            bound: vec![Bound {
                slot: 0,
                index: 0,
                from: Source::Table { root: 1, dword: 0 },
            }],
        };
        let mut b = Bindings::default();
        let cbv = |bytes| Seen {
            index: 5,
            kind: Kind::Cbv,
            dimension: 0,
            format: 0,
            extent: Some([bytes, 1, 1]),
        };
        b.views.insert((1, 0), cbv(16));
        assert_eq!(places(&slots, &resolved, &GRID, &b).unwrap()[0], 5);
        b.views.insert((1, 0), cbv(12));
        assert_eq!(places(&slots, &resolved, &GRID, &b), Err(Miss::Size));
    }

    #[test]
    fn the_entry_line_counts_what_resolve_and_the_dispatches_say() {
        // the registry has one entry in tests; its counters are shared by the tests that run beside this one, so only differences are checked
        let before = summary(0);
        note_refused(0, Why::Missing);
        note_miss(0, Miss::Size);
        let after = summary(0);
        assert_ne!(before, after);
        assert!(after.contains("a slot with no entry"));
        assert!(after.contains("another size"));
        // an entry past the registry has no line, and counting it does nothing
        assert_eq!(summary(COUNT), "");
        note_refused(200, Why::Missing);
        note_miss(200, Miss::Size);
    }

    #[test]
    fn an_entry_resolves_for_a_program_once_and_lists_it_once() {
        // the test entry reads one image and writes another, each the only one of its kind
        let u = [
            used(ResourceType::Srv, 0, 0, 0),
            used(ResourceType::Uav, 0, 8, 0),
        ];
        let o = Outcome::of(0, &facts(&u, &[]), "0123456789abcdef");
        assert_eq!(o.resolved.as_ref().unwrap().bound.len(), 2);
        assert!(o.first_listing());
        assert!(!o.first_listing());
        // a program with no such views is refused, with the slot that failed
        let o = Outcome::of(0, &facts(&[], &[]), "0123456789abcdef");
        assert_eq!(
            o.resolved.unwrap_err(),
            Refusal {
                why: Why::Missing,
                slot: "in"
            }
        );
        // an index past the registry resolves to nothing
        assert!(
            Outcome::of(200, &facts(&u, &[]), "0123456789abcdef")
                .resolved
                .is_err()
        );
    }

    #[test]
    fn volumes_cubes_and_images_read_and_written_in_place_are_checked_by_their_dimension() {
        let u = [
            used(ResourceType::Srv, 0, 0, 0),
            used(ResourceType::Srv, 0, 8, 0),
            used(ResourceType::Uav, 0, 16, 0),
        ];
        let slots = [
            Slot {
                keeps: Keeps::Cpu,
                ..slot(
                    "cube",
                    Kind::Srv,
                    Shape::Cube,
                    At::Place { root: 0, dword: 0 },
                )
            },
            Slot {
                size: Size::Exactly(32, 32, 32),
                ..slot(
                    "volume",
                    Kind::Srv,
                    Shape::Tex3D,
                    At::Place { root: 0, dword: 8 },
                )
            },
            Slot {
                access: Access::ReadWrite,
                keeps: Keeps::Feedback,
                size: Size::Groups,
                ..slot(
                    "history",
                    Kind::Uav,
                    Shape::Tex3D,
                    At::Place { root: 0, dword: 16 },
                )
            },
        ];
        let resolved = resolve(&slots, &facts(&u, &[])).unwrap();
        assert_eq!(resolved.bound.len(), 3);
        let seen = |index, kind, dimension, extent| Seen {
            index,
            kind,
            dimension,
            format: R32.0 as u32,
            extent: Some(extent),
        };
        let mut b = Bindings::default();
        b.views.insert((0, 0), seen(1, Kind::Srv, 9, [64, 64, 6]));
        b.views.insert((0, 8), seen(2, Kind::Srv, 8, [32, 32, 32]));
        b.views.insert((0, 16), seen(3, Kind::Uav, 8, [16, 8, 4]));
        let grid = Grid {
            groups: [2, 1, 4],
            threads: [8, 8, 1],
        };
        let block = places(&slots, &resolved, &grid, &b).unwrap();
        assert_eq!(block[..3], [1, 2, 3]);
        // a volume where a cube is wanted, and a volume of another size
        b.views.insert((0, 0), seen(1, Kind::Srv, 8, [64, 64, 6]));
        assert_eq!(places(&slots, &resolved, &grid, &b), Err(Miss::Shape));
        b.views.insert((0, 0), seen(1, Kind::Srv, 9, [64, 64, 6]));
        b.views.insert((0, 8), seen(2, Kind::Srv, 8, [32, 32, 31]));
        assert_eq!(places(&slots, &resolved, &grid, &b), Err(Miss::Size));
        // the third axis of a volume is held to the groups too: 4 groups of 1
        b.views.insert((0, 8), seen(2, Kind::Srv, 8, [32, 32, 32]));
        b.views.insert((0, 16), seen(3, Kind::Uav, 8, [16, 8, 5]));
        assert_eq!(places(&slots, &resolved, &grid, &b), Err(Miss::Size));
    }

    #[test]
    fn the_block_reads_as_uint4_registers_of_the_header() {
        // `place4[k >> 2][k & 3]` is dword 4 * (k >> 2) + (k & 3) = k; `word4[k & 3]` follows the three place registers
        for k in 0..PLACES {
            assert_eq!(place_dword(k), 4 * (k >> 2) + (k & 3));
        }
        for k in 0..WORDS {
            assert_eq!(word_dword(k), PLACES + k);
            assert_eq!(word_dword(k), 4 * 3 + (k & 3));
        }
        // the last constant is the block's last dword
        assert_eq!(word_dword(WORDS - 1), DWORDS - 1);
        // the block places what the functions say
        let (slots, resolved, b) = two_images();
        let block = places(&slots, &resolved, &GRID, &b).unwrap();
        assert_eq!(block[place_dword(0)], 7);
        assert_eq!(block[place_dword(1)], 9);
        assert_eq!(block[word_dword(0)], 0xABCD);
    }

    #[test]
    fn a_title_buffer_is_seen_as_a_buffer_of_its_bytes() {
        let seen = buffer_seen(5, Kind::Uav, 0, 4096);
        assert_eq!(seen.dimension, 1);
        assert_eq!(seen.kind, Kind::Uav);
        assert_eq!(seen.extent, Some([4096, 1, 1]));
        assert_eq!(seen.index, 5);
        // a raw slot takes it
        let slot = Slot {
            size: Size::Exactly(4096, 1, 1),
            ..slot(
                "buf",
                Kind::Uav,
                Shape::Raw,
                At::Place { root: 0, dword: 0 },
            )
        };
        let resolved = Resolved {
            bound: vec![Bound {
                slot: 0,
                index: 0,
                from: Source::Table { root: 0, dword: 0 },
            }],
        };
        let mut b = Bindings::default();
        b.views.insert((0, 0), seen);
        assert_eq!(places(&[slot], &resolved, &GRID, &b).unwrap()[0], 5);
        // the format word goes through the host's table
        assert_eq!(buffer_seen(0, Kind::Srv, 118, 4).format, 45);
    }

    #[test]
    fn a_default_view_has_the_dimension_of_the_resource() {
        assert_eq!(default_dimension(false, 1, 1), 4);
        assert_eq!(default_dimension(false, 6, 1), 5);
        assert_eq!(default_dimension(false, 1, 4), 6);
        assert_eq!(default_dimension(false, 2, 4), 7);
        assert_eq!(default_dimension(true, 1, 1), 8);
    }

    #[test]
    fn a_view_covers_its_first_level_on() {
        let host = [960, 540, 1];
        // a shader view of level 0, 1 and 3: first level in word 4
        let srv = |mip: u32| {
            let mut w = [0u32; 10];
            w[1] = 4;
            w[4] = mip;
            w
        };
        assert_eq!(
            texture_extent(4, false, Some(&srv(0)), 0, host),
            Some([960, 540, 1])
        );
        assert_eq!(
            texture_extent(4, false, Some(&srv(1)), 0, host),
            Some([480, 270, 1])
        );
        assert_eq!(
            texture_extent(4, false, Some(&srv(3)), 0, host),
            Some([120, 67, 1])
        );
        // far past the last level: one texel, never zero
        assert_eq!(
            texture_extent(4, false, Some(&srv(30)), 0, host),
            Some([1, 1, 1])
        );
        assert_eq!(
            texture_extent(4, false, Some(&srv(200)), 0, host),
            Some([1, 1, 1])
        );
        // an unordered view keeps its level in word 2
        let mut uav = [0u32; 10];
        uav[1] = 4;
        uav[2] = 1;
        uav[4] = 7; // word 4 of an unordered 2D view means nothing here
        assert_eq!(
            texture_extent(4, true, Some(&uav), 0, host),
            Some([480, 270, 1])
        );
        // the host copy begins at the title's level 2: the title's level 3 is its level 1, and level 1 is not held
        assert_eq!(
            texture_extent(4, false, Some(&srv(3)), 2, host),
            Some([480, 270, 1])
        );
        assert_eq!(texture_extent(4, false, Some(&srv(1)), 2, host), None);
        // no description is the title's level 0
        assert_eq!(texture_extent(4, false, None, 0, host), Some([960, 540, 1]));
        assert_eq!(texture_extent(4, false, None, 2, host), None);
    }

    #[test]
    fn a_view_of_part_of_a_volume_or_array_has_no_extent() {
        // 3D unordered: mip, first slice, slice count
        let mut vol = [0u32; 10];
        vol[1] = 8;
        vol[4] = u32::MAX;
        assert_eq!(
            texture_extent(8, true, Some(&vol), 0, [64, 64, 64]),
            Some([64, 64, 64])
        );
        vol[2] = 1;
        assert_eq!(
            texture_extent(8, true, Some(&vol), 0, [64, 64, 64]),
            Some([32, 32, 32])
        );
        vol[4] = 16;
        assert_eq!(texture_extent(8, true, Some(&vol), 0, [64, 64, 64]), None);
        vol[3] = 0;
        vol[4] = 32;
        assert_eq!(
            texture_extent(8, true, Some(&vol), 0, [64, 64, 64]),
            Some([32, 32, 32])
        );
        // 2D array shader view: first slice, count
        let mut array = [0u32; 10];
        array[1] = 5;
        array[7] = 4;
        assert_eq!(
            texture_extent(5, false, Some(&array), 0, [8, 8, 4]),
            Some([8, 8, 4])
        );
        array[6] = 1;
        assert_eq!(texture_extent(5, false, Some(&array), 0, [8, 8, 4]), None);
        array[6] = 0;
        array[7] = 2;
        assert_eq!(texture_extent(5, false, Some(&array), 0, [8, 8, 4]), None);
        // a cube is six faces; dimensions that are none of these say nothing
        let mut cube = [0u32; 10];
        cube[1] = 9;
        assert_eq!(
            texture_extent(9, false, Some(&cube), 0, [16, 16, 6]),
            Some([16, 16, 6])
        );
        assert_eq!(texture_extent(6, false, Some(&cube), 0, [16, 16, 1]), None);
        assert_eq!(texture_extent(9, true, Some(&cube), 0, [16, 16, 6]), None);
    }

    #[test]
    fn a_view_the_host_refuses_is_left_to_the_title() {
        let (slots, resolved, good) = two_images();
        let mut b = Bindings {
            views: good.views.clone(),
            words: good.words.clone(),
        };
        // format 0: what a refused texture view is seen as
        b.views
            .insert((0, 0), image(7, Kind::Srv, DXGI_FORMAT(0), 960, 540));
        assert_eq!(places(&slots, &resolved, &GRID, &b), Err(Miss::Format));
    }
}
