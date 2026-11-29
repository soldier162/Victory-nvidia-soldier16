//! The tables of the title's leaves, one for each bottom level of ours
//! (`crate::rt`): for every triangle the card's ray tracing cores can hit in
//! ours, by DXR's geometry and primitive index, the node of the title's own
//! structure that holds it. A walk the card's trace told of a hit reads its
//! entry and hands the title's walk that leaf, instead of finding it again
//! box by box from the root.
//!
//! # The table
//!
//! A table is dwords at a [`STRUCTURE_ALIGN`]-byte step of one buffer of
//! [`LEAF_TABLE_BYTES`] ([`Layout`]):
//!
//! - dword 0: `g`, the bottom level's geometries;
//! - dwords 1 to `g + 1`: the prefix, `prefix[i]` the triangles of the
//!   geometries before geometry `i` (`prefix[g]` all of them);
//! - then one dword a triangle: the entry of geometry `G`, primitive `P` at
//!   dword `2 + g + prefix[G] + P`, the title's kind-0 node pointer of the
//!   triangle node that holds it, exactly as the title's box nodes store it
//!   ([`leaf_entry`]), or [`NO_LEAF`].
//!
//! A pair's second triangle has the same entry as its first: the title's walk
//! tests `pointer | 1` itself after triangle 0 of a pair
//! (`victory_shader::bvh`'s triangle nodes), so a pointer that names
//! triangle 1 would pass over the title's own pair logic. Whoever reads an
//! entry checks it against the node it names (geometry in dword 12, the
//! primitive in dword 13, or in dword 14 with the pair bit): a table's
//! memory holds another table's entries until its pass has run, and a page
//! of the title's that had no copy when the pass ran leaves its entries at
//! [`NO_LEAF`].
//!
//! Which table a hit's bottom level has is in our instance record: its
//! contribution (the low 24 bits of dword 13, which an inline trace gives
//! back and nothing else of ours reads) is the table's byte offset over
//! [`STRUCTURE_ALIGN`] ([`contribution`]), or [`NO_LEAVES`]. The walks are
//! bound to the buffer as view [`LEAVES_VIEW`] of their heap's run of the
//! slots' views (`crate::rt`'s `views_base`).
//!
//! # The pass
//!
//! After each builder call our bottom levels are built in (and after a
//! compaction or clone of the title's), one pass is recorded into the same
//! title list, after the title's own work: one dispatch fills every table of
//! the call ([`Fill`]: `g`, the prefix, [`NO_LEAF`] for every entry), then,
//! after a barrier, one dispatch for each pair of title-memory copies the
//! call's structures lie in (the copy that holds a structure's header, the
//! copy that holds a page of its leaves) reads the header's element count
//! (dword 3) and the elements' offset (dword 13), and the geometry and
//! primitive indices of each leaf (dwords 12-14), and writes its entries.
//!
//! Where the bytes are: the title's structures lie in title memory by
//! address (`crate::memory`), page by page in the arenas or in title
//! buffers' copies, on the card, where the title's builder wrote them; they
//! are read there by the pass, through the directory the shaders use, and
//! never move. Nothing is refreshed: the title's CPU never writes them. The
//! tables are made and read on the card alone. What the CPU writes is the
//! pass's job list, some 32 bytes a 64 KiB page of a structure and 4 a
//! geometry, once, into this frame's region of the instance ring (an upload
//! heap, write-combined, written in order and never read).

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use super::{Alloc, Entry, GeometryDesc, STRUCTURE_ALIGN, Signature, Suballocator, TOP_SLOTS, index_bytes, index_format};

/// Bytes of the one buffer every table lies in: 16 Mi entries, the most one
/// table may hold ([`ENTRIES_MOST`]), and room for some 300 bottom levels of
/// 50,000 triangles. Made with the structures' pools; not pool memory, which
/// is the structures' state alone.
pub(crate) const LEAF_TABLE_BYTES: u64 = 64 << 20;
/// Geometries a bottom level may have for a table: past this it has none.
pub(crate) const GEOMETRIES_MOST: u32 = 4096;
/// Triangles a table holds at most.
pub(crate) const ENTRIES_MOST: u64 = 1 << 24;
/// An instance record's contribution for a bottom level with no table.
pub(crate) const NO_LEAVES: u32 = 0x00FF_FFFF;
/// A table's entry for a triangle no leaf of the title's was found for.
pub(crate) const NO_LEAF: u32 = u32::MAX;
/// The view of the tables' buffer in a heap's run of the slots' views,
/// after the [`TOP_SLOTS`] views of the top-level slots.
pub(crate) const LEAVES_VIEW: u32 = TOP_SLOTS as u32;
// The guided walks read the tables as the translator knows them: the same
// view, buffer and step (`victory_shader::emit::RT_LEAF_VIEW`), and an entry
// of none their box tests' none.
const _: () = assert!(
    LEAVES_VIEW == victory_shader::emit::RT_LEAF_VIEW
        && LEAF_TABLE_BYTES == victory_shader::emit::LEAF_TABLE_BYTES as u64
        && STRUCTURE_ALIGN == victory_shader::emit::RT_LEAF_STEP as u64
        && NO_LEAF == victory_shader::bvh::NONE
        && NO_LEAVES as u64 * STRUCTURE_ALIGN >= LEAF_TABLE_BYTES
);
/// Dwords of one item of the pass's job list ([`Planned`]).
pub(crate) const ITEM_WORDS: usize = 8;
/// Table dwords one fill item writes.
pub(crate) const FILL_CHUNK: u64 = 4096;
/// Pages of one structure the pass reads at most (256 MiB): a length past
/// it is a misread one.
pub(crate) const PAGES_MOST: usize = 4096;
/// Bytes of a node of the title's.
const NODE: u64 = 64;
/// A triangle node's dword 12: the node holds a pair of triangles
/// (`victory_shader::bvh`).
pub(crate) const PAIR: u32 = 0x80;
/// A geometry's flag that asks its any-hit code once a hit (Direct3D's
/// `D3D12_RAYTRACING_GEOMETRY_FLAG_NO_DUPLICATE_ANYHIT_INVOCATION`).
pub(crate) const ANY_HIT_ONCE: u32 = 2;

// ---------------------------------------------------------------------------
// Pure pieces
// ---------------------------------------------------------------------------

/// Where a table's parts are ([`layout`]): `g` geometries, their prefix
/// (`g + 1` dwords: the triangles before each, then all of them), and the
/// table's dwords in all, `2 + g + prefix[g]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Layout {
    pub g: u32,
    pub prefix: Vec<u32>,
    pub words: u64,
}

impl Layout {
    /// The table's bytes.
    pub(crate) fn bytes(&self) -> u64 {
        self.words * 4
    }

    /// Triangles it holds entries for.
    #[cfg(test)]
    pub(crate) fn entries(&self) -> u64 {
        u64::from(self.prefix.last().copied().unwrap_or(0))
    }
}

/// The triangles DXR numbers in a geometry of `kind`, with DXR's index
/// `format` ([`index_format`]'s answer; None for one DXR does not take):
/// its indices over three when it has them, else its vertices over three.
/// None for anything but triangles.
fn triangles(kind: u32, format: Option<u32>, index_count: u32, vertex_count: u32) -> Option<u32> {
    if kind != 0 {
        return None;
    }
    let indexed = index_bytes(format?).is_some();
    Some(if indexed { index_count / 3 } else { vertex_count / 3 })
}

/// The layout of a table of geometries with these triangles each (None for
/// one that is not triangles): None for no geometry, one that is not
/// triangles, more than [`GEOMETRIES_MOST`], or more than [`ENTRIES_MOST`]
/// triangles in all.
fn layout_of(counts: impl IntoIterator<Item = Option<u32>>) -> Option<Layout> {
    let mut prefix = vec![0u32];
    for count in counts {
        // (One past the most: the rest is not looked at.)
        if prefix.len() > GEOMETRIES_MOST as usize {
            return None;
        }
        let total = u64::from(*prefix.last()?) + u64::from(count?);
        if total > ENTRIES_MOST {
            return None;
        }
        prefix.push(total as u32);
    }
    let g = u32::try_from(prefix.len() - 1).ok().filter(|&g| g != 0)?;
    let words = 2 + u64::from(g) + u64::from(*prefix.last()?);
    Some(Layout { g, prefix, words })
}

/// The table's layout for a bottom level of the title's `geometries`
/// ([`layout_of`]): triangles only, counted as DXR numbers them, indexed
/// or not.
pub(crate) fn layout(geometries: &[GeometryDesc]) -> Option<Layout> {
    layout_of(geometries.iter().map(|g| triangles(g.kind, index_format(g.index_format), g.index_count, g.vertex_count)))
}

/// The same layout from what ours was built of (its [`Signature`], which
/// keeps the title's index format), for one moved or cloned with the
/// title's copy, whose descriptions are gone.
pub(crate) fn layout_signed(signature: &Signature) -> Option<Layout> {
    layout_of(signature.shapes.iter().map(|s| triangles(s.kind, index_format(s.index_format), s.index_count, s.vertex_count)))
}

/// Whether some geometry of these `flags` asks its any-hit code once a hit
/// ([`ANY_HIT_ONCE`]): its bottom level gets no table. A walk guided to a
/// leaf of it that the title's candidate block lets go would go on as the
/// bounded walk from the root and test that triangle again, which such a
/// geometry forbids (without the flag Direct3D allows a second candidate,
/// so the title's code takes one as on any DXR walk). With no table its
/// instances carry [`NO_LEAVES`], and the walks only bound them.
fn asks_once(flags: impl IntoIterator<Item = u32>) -> bool {
    flags.into_iter().any(|f| f & ANY_HIT_ONCE != 0)
}

/// [`asks_once`] of the title's `geometries`.
pub(crate) fn once(geometries: &[GeometryDesc]) -> bool {
    asks_once(geometries.iter().map(|g| g.flags))
}

/// [`asks_once`] of what ours was built of (its [`Signature`]).
pub(crate) fn once_signed(signature: &Signature) -> bool {
    asks_once(signature.shapes.iter().map(|s| s.flags))
}

/// The entry of the `j`th element of a structure whose elements begin
/// `elements` bytes from its header: the kind-0 pointer of that node, as
/// the title's box nodes store it (its byte offset from the header in
/// 64-byte units, three bits up). The pass works it out on the card (its
/// `entry`); this is the reference it is checked against.
#[cfg(test)]
pub(crate) fn leaf_entry(elements: u32, j: u32) -> u32 {
    (((u64::from(elements) + NODE * u64::from(j)) >> 6) << 3) as u32
}

/// The contribution our instance record of a bottom level carries: its
/// table's byte offset in the tables' buffer over [`STRUCTURE_ALIGN`], or
/// [`NO_LEAVES`] for none (and for an offset that is not a step or does
/// not fit 24 bits).
pub(crate) fn contribution(table: Option<u64>) -> u32 {
    table
        .filter(|at| at.is_multiple_of(STRUCTURE_ALIGN))
        .map(|at| at / STRUCTURE_ALIGN)
        .filter(|&step| step < u64::from(NO_LEAVES))
        .map_or(NO_LEAVES, |step| step as u32)
}

/// An instance record's dword 13 with our `contribution` in its low 24
/// bits: its flags, the high 8, stay the title's.
pub(crate) fn with_contribution(contribution_flags: u32, contribution: u32) -> u32 {
    (contribution_flags & !NO_LEAVES) | (contribution & NO_LEAVES)
}

/// What becomes of a table when ours is built ([`reuse`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Reuse {
    /// The table ours keeps, None for a new one (when `fill`) or none.
    pub keep: Option<Alloc>,
    /// The table let go.
    pub free: Option<Alloc>,
    /// The pass fills it (a new one, or `keep` again).
    pub fill: bool,
}

/// What becomes of `held`, the table of ours that stood at the title's
/// address, when our build there reuses its memory (None when it does not,
/// or there was none: what is let go with ours goes with its table), for a
/// build that is an `update` and wants a table of `bytes` (None: it can have
/// none). A refit keeps the leaves where they were, so an update keeps its
/// table as it is; any other build has its table filled again, in the old
/// table's memory while that holds it, else in new memory.
pub(crate) fn reuse(held: Option<Alloc>, update: bool, bytes: Option<u64>) -> Reuse {
    match (held, bytes) {
        // No table wanted: the old one goes.
        (held, None) => Reuse { keep: None, free: held, fill: false },
        (Some(table), Some(bytes)) if table.size >= bytes => Reuse { keep: Some(table), free: None, fill: !update },
        // Too small for it: let go, and a new one made.
        (Some(table), Some(_)) => Reuse { keep: None, free: Some(table), fill: true },
        (None, Some(_)) => Reuse { keep: None, free: None, fill: true },
    }
}

/// Lets go of ours in `entry`: its structure's memory to `structure`, and
/// its table, if it has one, to `table`. (Every way ours is dropped goes
/// through here: evicted, written over, refused, aliased away.)
pub(crate) fn freed(entry: Entry, mut structure: impl FnMut(Alloc), mut table: impl FnMut(Alloc)) {
    structure(entry.alloc);
    if let Some(leaves) = entry.leaves {
        table(leaves);
    }
}

/// One table to be filled by the pass, for the title's bottom level at
/// `dest`, `title_len` bytes long, laid out as `layout`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Fill {
    pub table: Alloc,
    pub dest: u64,
    pub title_len: u64,
    pub layout: Layout,
}

/// The pass's job list for some [`Fill`]s, in the order it is written:
///
/// - `fills`, one item a [`FILL_CHUNK`] of a table's words: its first dword,
///   its words, `g`, where its prefix is (a dword of the job list), the first
///   word the item writes;
/// - `prefixes`, every table's, from dword `fills.len() * ITEM_WORDS` of
///   the list;
/// - `scatters`, one item a page of a structure, with the two copies it is
///   read from (the header's, the page's), in order of those two: the
///   table's first dword, its words, the header's byte in its copy, the
///   page's first node's byte in its copy, that node's offset from the
///   header, the nodes of the structure in the page.
///
/// `unread` counts the tables whose header was in no copy (filled, but no
/// leaf of theirs is read).
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Planned<C> {
    pub fills: Vec<[u32; ITEM_WORDS]>,
    pub prefixes: Vec<u32>,
    pub scatters: Vec<(C, C, [u32; ITEM_WORDS])>,
    pub unread: u64,
}

impl<C> Planned<C> {
    /// Bytes of the job list.
    pub(crate) fn bytes(&self) -> u64 {
        ((self.fills.len() + self.scatters.len()) * ITEM_WORDS + self.prefixes.len()) as u64 * 4
    }

    /// The dword the scatter items begin at.
    pub(crate) fn scatter_at(&self) -> usize {
        self.fills.len() * ITEM_WORDS + self.prefixes.len()
    }
}

/// Plans the pass for `fills`, with `pages` saying where title memory by
/// address holds each 64 KiB page of a range (from the page its start lies
/// in: the copy and the page's byte offset in it, or None) and `key` naming
/// a copy. A structure whose header is in no page that is held is `unread`;
/// a page that is not held is passed over; a byte past 32 bits in its copy
/// is not read either. Items name tables by dword, which the tables'
/// buffer keeps under 32 bits.
pub(crate) fn planned<C: Clone>(
    fills: &[&Fill],
    page_bytes: u64,
    mut pages: impl FnMut(u64, u64) -> Vec<Option<(C, u64)>>,
    key: impl Fn(&C) -> u64,
) -> Planned<C> {
    let mut planned = Planned { fills: Vec::new(), prefixes: Vec::new(), scatters: Vec::new(), unread: 0 };
    if page_bytes == 0 || !page_bytes.is_multiple_of(NODE) {
        return planned;
    }
    // Where the prefixes begin: after every fill item.
    let chunks: u64 = fills.iter().map(|f| f.layout.words.div_ceil(FILL_CHUNK)).sum();
    let prefix_base = chunks as usize * ITEM_WORDS;
    for fill in fills {
        let (Ok(table), Ok(words)) = (u32::try_from(fill.table.offset / 4), u32::try_from(fill.layout.words)) else {
            continue;
        };
        // The table's fill items, a chunk of words each.
        let prefix_at = (prefix_base + planned.prefixes.len()) as u32;
        let mut first = 0u64;
        while first < u64::from(words) {
            planned.fills.push([table, words, fill.layout.g, prefix_at, first as u32, 0, 0, 0]);
            first += FILL_CHUNK;
        }
        planned.prefixes.extend_from_slice(&fill.layout.prefix);
        // Its pages, from the one its header is in.
        let Some(end) = fill.dest.checked_add(fill.title_len).filter(|_| fill.title_len != 0) else {
            planned.unread += 1;
            continue;
        };
        let held = pages(fill.dest, fill.title_len);
        let page0 = fill.dest / page_bytes * page_bytes;
        // (The header whole in its page: the pass reads up to its dword 13.)
        let head = held.first().cloned().flatten().filter(|_| fill.dest - page0 + NODE <= page_bytes).and_then(|(copy, at)| {
            let byte = at.checked_add(fill.dest - page0)?;
            Some((copy, u32::try_from(byte).ok()?))
        });
        let Some((head_copy, head_byte)) = head else {
            planned.unread += 1;
            continue;
        };
        for (n, page) in held.into_iter().enumerate().take(PAGES_MOST) {
            let Some((copy, at)) = page else { continue };
            let start = page0 + n as u64 * page_bytes;
            // The structure's nodes in this page.
            let from = start.max(fill.dest);
            let to = (start + page_bytes).min(end);
            if to <= from {
                continue;
            }
            let nodes = (to - from) / NODE;
            let (Some(byte), Ok(rel)) = (at.checked_add(from - start).and_then(|b| u32::try_from(b).ok()), u32::try_from(from - fill.dest))
            else {
                continue;
            };
            planned.scatters.push((head_copy.clone(), copy, [table, words, head_byte, byte, rel, nodes as u32, 0, 0]));
        }
    }
    // One dispatch a pair of copies: their items side by side.
    planned.scatters.sort_by_key(|(h, p, _)| (key(h), key(p)));
    planned
}

/// What the pass writes into the table of `fill` from the title's bottom
/// level whose bytes from its header on are `structure`, as the card does
/// it (the fill, then the scatter of every node in the structure): the
/// reference the shader is written after, and what the tests check.
#[cfg(test)]
pub(crate) fn pass_reference(layout: &Layout, structure: &[u8]) -> Vec<u32> {
    let word = |at: usize| structure.get(at..at + 4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    // The fill.
    let mut table = vec![NO_LEAF; layout.words as usize];
    table[0] = layout.g;
    table[1..=layout.g as usize + 1].copy_from_slice(&layout.prefix);
    // The scatter: every node from the header on.
    let (count, elements) = (word(12), word(52));
    let base = 2 + layout.g as usize;
    for rel in (0..structure.len() as u64 / NODE * NODE).step_by(NODE as usize) {
        let rel = rel as u32;
        if rel < elements || !(rel - elements).is_multiple_of(NODE as u32) || (rel - elements) / NODE as u32 >= count {
            continue;
        }
        let j = (rel - elements) / NODE as u32;
        let at = rel as usize + 48;
        let (kinds, p0, p1) = (word(at), word(at + 4), word(at + 8));
        let geometry = kinds >> 8;
        if geometry >= layout.g {
            continue;
        }
        let (first, stop) = (layout.prefix[geometry as usize], layout.prefix[geometry as usize + 1]);
        let mut put = |p: u32| {
            if p < stop - first {
                table[base + (first + p) as usize] = leaf_entry(elements, j);
            }
        };
        put(p0);
        if kinds & PAIR != 0 {
            put(p1);
        }
    }
    table
}

// ---------------------------------------------------------------------------
// Counts
// ---------------------------------------------------------------------------

/// Tables since the last line: filled by a pass, filled with no leaf read
/// (the header in no copy), not had for room (no table memory, or no room
/// for the job list), bottom levels that can have none (not triangles,
/// or too many of them), and those given none for a geometry that asks its
/// any-hit code once ([`asks_once`]).
static COUNTED: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
pub(crate) const BUILT: usize = 0;
pub(crate) const UNREAD: usize = 1;
pub(crate) const NO_ROOM: usize = 2;
pub(crate) const NOT_TRIANGLES: usize = 3;
pub(crate) const ONCE: usize = 4;

/// `n` more of count `what`.
pub(crate) fn count(what: usize, n: u64) {
    if n != 0
        && let Some(sum) = COUNTED.get(what)
    {
        sum.fetch_add(n, Relaxed);
    }
}

/// The tables' part of the hardware's clause over `frames`, a frame each,
/// and the counts back to zero.
pub(crate) fn said(frames: f64) -> String {
    let frames = frames.max(1.0);
    let [built, unread, room, not, once] = std::array::from_fn(|n| COUNTED[n].swap(0, Relaxed) as f64 / frames);
    format!("leaves a frame: built {built:.1}, unread {unread:.1}, no room {room:.1}, not triangles {not:.1}, any-hit once {once:.1}")
}

/// The length of the tables' buffer made with `extra` bytes after the
/// tables: [`LEAF_TABLE_BYTES`] and `extra`. The allocator's pool stays the
/// first [`LEAF_TABLE_BYTES`] alone, so every table's offset, and the
/// 256-byte step an instance's contribution names it by, are as they were
/// with no extra. None when the sum does not fit 64 bits.
#[cfg_attr(not(windows), allow(dead_code))]
fn buffer_bytes(extra: u64) -> Option<u64> {
    LEAF_TABLE_BYTES.checked_add(extra)
}

/// The card address of the first byte after the tables, in a buffer at
/// `va` made with `extra` bytes after them; None when there are none, or
/// when the address does not fit 64 bits.
#[cfg_attr(not(windows), allow(dead_code))]
fn extra_at(va: u64, extra: u64) -> Option<u64> {
    if extra == 0 { None } else { va.checked_add(LEAF_TABLE_BYTES) }
}

/// The tables' allocator for a buffer at card address `va`: one pool of
/// [`LEAF_TABLE_BYTES`] and no more, whatever the buffer's length, so no
/// table is ever handed out at or past the seal. The one place the pool is
/// made: the device side and the tests both take it from here. None when
/// the allocator refuses the pool.
#[cfg_attr(not(windows), allow(dead_code))]
fn pool(va: u64) -> Option<Suballocator> {
    let mut alloc = Suballocator::default();
    alloc.add_pool(va, LEAF_TABLE_BYTES)?;
    Some(alloc)
}

// ---------------------------------------------------------------------------
// The device side
// ---------------------------------------------------------------------------

#[cfg(windows)]
pub(crate) use card::*;

/// The tables' buffer and its suballocator, the pass's pipeline, and the
/// recording of the pass into the title's lists.
///
/// Threads: [`make`] runs on the structures' worker, with the pools; tables
/// are taken and let go on the title's recording threads, under a lock of
/// their own (taken inside the mirror's lock or none); the pass is recorded
/// where the list's calls are translated.
#[cfg(windows)]
mod card {
    use std::ffi::c_void;
    use std::sync::{Arc, Mutex, OnceLock};

    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    use windows::Win32::Graphics::Direct3D::ID3DBlob;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::core::s;

    use super::super::card::{committed, job_space, uav_barrier};
    use super::super::{Alloc, Suballocator};
    use super::{BUILT, FILL_CHUNK, Fill, GEOMETRIES_MOST, ITEM_WORDS, LEAF_TABLE_BYTES, NO_LEAF, NO_ROOM, PAIR, Planned, UNREAD, count, planned};
    use crate::host::HostList;
    use crate::host::call_stamps::{CALL_STAMP_HW_BOTTOM, stamp_done, stamp_here_keyed};
    use crate::shadow::Shadow;

    /// The pass's source: [`BODY`] after the constants it shares with the
    /// job list's planning and the tables' readers.
    pub(crate) fn source() -> String {
        format!(
            "static const uint ITEM_BYTES = {}u;\nstatic const uint CHUNK = {}u;\nstatic const uint NO_LEAF = {:#x}u;\n\
             static const uint GEOMETRIES_MOST = {}u;\n// A triangle node's dword 12: a pair.\nstatic const uint PAIR = {:#x}u;\n{BODY}",
            ITEM_WORDS * 4,
            FILL_CHUNK,
            NO_LEAF,
            GEOMETRIES_MOST,
            PAIR,
        )
    }

    /// The pass ([`super`]'s module comment): a fill item a group, or a
    /// page of a structure a group, its 256 threads four nodes each.
    const BODY: &str = r#"
#define RS "RootConstants(num32BitConstants=3, b0), SRV(t0), UAV(u0), UAV(u1), UAV(u2)"
cbuffer Step : register(b0) {
    // 0: fill the tables; 1: scatter the leaves of one pair of copies.
    uint mode;
    // The items of this dispatch: group x takes item first + x, below end.
    uint first;
    uint end;
};
// The job list, in this frame's region of the instance ring.
ByteAddressBuffer jobs : register(t0);
// Every table.
RWByteAddressBuffer tables : register(u0);
// The copy of title memory that holds the structures' headers, and the one
// that holds the page of leaves (only read: unordered access, as the
// title's own walks read these copies).
RWByteAddressBuffer heads : register(u1);
RWByteAddressBuffer leaves : register(u2);
[RootSignature(RS)]
[numthreads(256, 1, 1)]
void main(uint3 group : SV_GroupID, uint gi : SV_GroupIndex) {
    uint item = first + group.x;
    if (item >= end) {
        return;
    }
    uint4 a = jobs.Load4(item * ITEM_BYTES);
    uint4 b = jobs.Load4(item * ITEM_BYTES + 16);
    if (mode == 0) {
        // A chunk of one table: its first dword, its words, g, where its
        // prefix is in the job list, the first word written.
        uint stop = min(b.x + CHUNK, a.y);
        for (uint w = b.x + gi; w < stop; w += 256) {
            uint v = NO_LEAF;
            if (w == 0) {
                v = a.z;
            } else if (w <= a.z + 1) {
                v = jobs.Load((a.w + w - 1) * 4);
            }
            tables.Store((a.x + w) * 4, v);
        }
        return;
    }
    // A page of one structure: the table's first dword and words, the
    // header's byte in `heads`, the page's first node's byte in `leaves`,
    // that node's offset from the header, the structure's nodes in the page.
    uint table = a.x;
    uint words = a.y;
    // The header's element count (dword 3) and where they begin (dword 13).
    uint count = heads.Load(a.z + 12);
    uint elements = heads.Load(a.z + 52);
    // The table as the fill left it (a barrier between).
    uint g = tables.Load(table * 4);
    if (g == 0 || g > GEOMETRIES_MOST || g + 2 > words || (elements & 63) != 0) {
        return;
    }
    uint base = table + 2 + g;
    for (uint k = gi; k < b.y; k += 256) {
        uint rel = b.x + k * 64;
        // Only the elements: not the header, the boxes or the parent table.
        if (rel < elements || ((rel - elements) >> 6) >= count) {
            continue;
        }
        uint j = (rel - elements) >> 6;
        // Dword 12 the geometry (bits 31:8) and the pair bit, 13 and 14 the
        // primitives.
        uint3 w = leaves.Load3(a.w + k * 64 + 48);
        uint geometry = w.x >> 8;
        if (geometry >= g) {
            continue;
        }
        uint from = tables.Load((table + 1 + geometry) * 4);
        uint to = tables.Load((table + 2 + geometry) * 4);
        if (to < from || base + to > table + words) {
            continue;
        }
        // The node's kind-0 pointer, as the title's box nodes store it.
        uint entry = ((elements + j * 64) >> 6) << 3;
        if (w.y < to - from) {
            tables.Store((base + from + w.y) * 4, entry);
        }
        if ((w.x & PAIR) != 0 && w.z < to - from) {
            tables.Store((base + from + w.z) * 4, entry);
        }
    }
}
"#;

    /// The tables' buffer, what of it is handed out, and the pass.
    struct Tables {
        buffer: ID3D12Resource,
        va: u64,
        /// The buffer's length: [`LEAF_TABLE_BYTES`] and what was asked for
        /// after the tables. Only the first [`LEAF_TABLE_BYTES`] are the
        /// allocator's; the walks' view covers all of it.
        bytes: u64,
        alloc: Mutex<Suballocator>,
        root: ID3D12RootSignature,
        pso: ID3D12PipelineState,
    }

    static TABLES: OnceLock<Tables> = OnceLock::new();

    /// The pass compiled from [`source`] (its root signature inside it):
    /// the root signature and the pipeline.
    pub(crate) fn compiled(device: &ID3D12Device) -> Result<(ID3D12RootSignature, ID3D12PipelineState), String> {
        let source = source();
        let mut code: Option<ID3DBlob> = None;
        let mut errors: Option<ID3DBlob> = None;
        // SAFETY: the source and names live through the call; out pointers ours.
        let made = unsafe {
            D3DCompile(source.as_ptr().cast(), source.len(), s!("leaves"), None, None, s!("main"), s!("cs_5_1"), 0, 0, &mut code, Some(&mut errors))
        };
        if let Err(e) = made {
            let said = errors.map_or_else(String::new, |errors| {
                // SAFETY: the blob's own bytes.
                let text = unsafe { std::slice::from_raw_parts(errors.GetBufferPointer().cast::<u8>(), errors.GetBufferSize()) };
                String::from_utf8_lossy(text).into_owned()
            });
            return Err(format!("the pass over the title's leaves does not compile ({e}): {said}"));
        }
        let code = code.ok_or("the pass over the title's leaves compiled to nothing")?;
        // SAFETY: the blob's own bytes, alive for the calls; the root
        // signature is inside the shader.
        unsafe {
            let bytes = std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize());
            let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes).map_err(|e| format!("the leaves' root signature is not made ({e})"))?;
            let pso: ID3D12PipelineState = device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() },
                    ..Default::default()
                })
                .map_err(|e| format!("the leaves' pipeline is not made ({e})"))?;
            Ok((root, pso))
        }
    }

    /// The tables' buffer ([`LEAF_TABLE_BYTES`] and `extra` on the card, in the common
    /// state, written by the pass as unordered access and read by the walks
    /// through a raw unordered access view, as the copies of title memory
    /// are: the one state the buffer is promoted to in a submission serves
    /// both, and the pass's closing barrier orders the reads) and the pass,
    /// made once on the structures' worker. Without them no bottom level has
    /// a table, and every instance carries [`super::NO_LEAVES`].
    ///
    /// The `extra` bytes lie after the tables, in the same buffer, so the
    /// walks' one view reaches them (the ray-tracing seal lives there, see
    /// [`seal_memory`]). They are not the allocator's: the pool stays
    /// [`LEAF_TABLE_BYTES`] and no table is ever handed out at or past it.
    /// The bytes start as the card gives new memory; whoever uses them
    /// writes them before reading.
    pub(crate) fn make_with(device: &ID3D12Device, extra: u64) -> Result<(), String> {
        let bytes = super::buffer_bytes(extra).ok_or("the tables of leaves' extra memory is too long")?;
        let (root, pso) = compiled(device)?;
        let buffer = committed(device, D3D12_HEAP_TYPE_DEFAULT, bytes, D3D12_RESOURCE_STATE_COMMON, true)
            .and_then(|b| crate::host::mapped(device).map(|()| b))
            .map_err(|e| format!("no memory for the tables of leaves ({e})"))?;
        crate::host::name(&buffer, || "ray tracing tables of leaves".into());
        // SAFETY: a live buffer.
        let va = unsafe { buffer.GetGPUVirtualAddress() };
        let alloc = super::pool(va).ok_or("the tables of leaves' memory does not read")?;
        TABLES
            .set(Tables { buffer, va, bytes, alloc: Mutex::new(alloc), root, pso })
            .map_err(|_| "the tables of leaves are made twice".to_string())
    }

    /// The tables' buffer with nothing after the tables: `make_with(device, 0)`.
    pub(crate) fn make(device: &ID3D12Device) -> Result<(), String> {
        make_with(device, 0)
    }

    /// The tables' buffer and the card address of its first byte after the
    /// tables, where the seal lives; None without the buffer or when it was
    /// made with no extra. The buffer is the one the walks' view covers, so
    /// the passes that write the seal bind it as they bind the tables.
    pub(crate) fn seal_memory() -> Option<(ID3D12Resource, u64)> {
        let t = TABLES.get()?;
        let at = super::extra_at(t.va, t.bytes.checked_sub(LEAF_TABLE_BYTES)?)?;
        Some((t.buffer.clone(), at))
    }

    /// A table of `bytes` taken in this frame; None without the buffer, or
    /// when it has no room (counted).
    pub(crate) fn table_memory(bytes: u64) -> Option<Alloc> {
        let got = TABLES.get().and_then(|t| t.alloc.lock().unwrap_or_else(|e| e.into_inner()).alloc(bytes, crate::frame::current()).ok());
        if got.is_none() {
            count(NO_ROOM, 1);
        }
        got
    }

    /// Lets go of a table [`table_memory`] gave: free again `HOLD` frames
    /// from now, when no list still to run reads it through a top level
    /// that names it.
    pub(crate) fn table_free(table: Alloc) {
        if let Some(t) = TABLES.get() {
            t.alloc.lock().unwrap_or_else(|e| e.into_inner()).free(table, crate::frame::current());
        }
    }

    /// Makes slot `index` of `heap` the walks' view of the tables (a raw
    /// unordered access view of the whole buffer, whose reads past it return
    /// zeros: a shader resource view would want the buffer in a read state
    /// the pass's writes promoted it out of), or a view of nothing without
    /// them.
    pub(crate) fn view(heap: &crate::descriptor::host::HostHeap, index: u32) {
        match TABLES.get() {
            Some(t) => heap.raw_uav_at(index, &t.buffer, 0, t.bytes),
            None => heap.null_raw_uav_at(index),
        }
    }

    /// Records the pass for `fills` at this place of `host` (after the
    /// builds of the same call, or a copy of the title's): the job list
    /// planned and written into this frame's region of the instance ring,
    /// the fill, a barrier, a dispatch a pair of copies, a barrier. Whether
    /// anything was recorded (then the title's root signature and pipeline
    /// are set again). Pages are looked up now, where the list's calls are
    /// translated, after the title's builder dispatches before it gave them
    /// their place.
    pub(crate) fn record(host: &HostList, fills: &[&Fill]) -> bool {
        if fills.is_empty() {
            return false;
        }
        let Some(t) = TABLES.get() else { return false };
        let planned: Planned<Arc<Shadow>> =
            planned(fills, crate::memory::PAGE, |at, len| crate::memory::card_pages(at, len, super::PAGES_MOST), |c: &Arc<Shadow>| c.id());
        let Some(space) = job_space(planned.bytes()) else {
            count(NO_ROOM, fills.len() as u64);
            unfilled(fills.iter().map(|f| (f.dest, f.table)));
            return false;
        };
        // SAFETY: `planned.bytes()` mapped bytes of this frame's region from
        // `space.data`, handed out for this list alone.
        unsafe { written(&planned, space.data) };
        host.keep(&t.buffer);
        host.keep(&space.buffer);
        // (Each copy a dispatch reads lives until the list is reset: kept
        // once a pair, their items being side by side.)
        let mut last = None;
        for (head, page, _) in &planned.scatters {
            if last != Some((head.id(), page.id())) {
                host.keep(&head.buffer);
                host.keep(&page.buffer);
                last = Some((head.id(), page.id()));
            }
        }
        let stamp = if crate::host::call_stamps::on() { stamp_here_keyed(host, CALL_STAMP_HW_BOTTOM, 0) } else { None };
        // SAFETY: a list being recorded; our root signature and pipeline,
        // the tables' buffer, the job list and every copy it names kept
        // above.
        unsafe {
            dispatched(&host.list, (&t.root, &t.pso), t.va, space.va, &planned, |c| c.id(), |c| c.buffer.GetGPUVirtualAddress());
        }
        if let Some(stamp) = stamp {
            stamp_done(host, stamp);
        }
        count(UNREAD, planned.unread);
        count(BUILT, fills.len() as u64 - planned.unread);
        true
    }

    /// Writes the job list `planned` from `data` on, in order (it is
    /// write-combined memory: written once, never read).
    ///
    /// # Safety
    ///
    /// `data` holds `planned.bytes()` writable bytes, 4-aligned.
    pub(crate) unsafe fn written<C>(planned: &Planned<C>, data: *mut u32) {
        let mut at = data;
        let mut put = |words: &[u32]| {
            // SAFETY: inside the `planned.bytes()` the caller gives, in order.
            unsafe {
                std::ptr::copy_nonoverlapping(words.as_ptr(), at, words.len());
                at = at.add(words.len());
            }
        };
        for item in &planned.fills {
            put(item);
        }
        put(&planned.prefixes);
        for (_, _, item) in &planned.scatters {
            put(item);
        }
    }

    /// Records the pass into `list` with the job list `planned` written at
    /// card address `jobs` and the tables at `tables`: a barrier (the
    /// title's builds before it, and ours, are done), the fill, a barrier,
    /// one dispatch a pair of copies (`key` names a copy, `va` gives its
    /// buffer's card address; and one a run of [`GROUPS`] items), a barrier
    /// (the walks after it read what it wrote). Sets `pass` as the list's
    /// compute root signature and pipeline.
    ///
    /// # Safety
    ///
    /// `list` is being recorded; `tables`, `jobs` and every copy's address
    /// name memory that lives until the list has run, the tables' buffer
    /// and the copies able to take unordered access.
    pub(crate) unsafe fn dispatched<C>(
        list: &ID3D12GraphicsCommandList,
        (root, pso): (&ID3D12RootSignature, &ID3D12PipelineState),
        tables: u64,
        jobs: u64,
        planned: &Planned<C>,
        key: impl Fn(&C) -> u64,
        va: impl Fn(&C) -> u64,
    ) {
        let scatter_va = jobs + planned.scatter_at() as u64 * 4;
        // SAFETY: as the caller says.
        unsafe {
            list.ResourceBarrier(&[uav_barrier()]);
            list.SetComputeRootSignature(root);
            list.SetPipelineState(pso);
            list.SetComputeRootUnorderedAccessView(2, tables);
            // The fill: the copies' views are not read, bound to the tables.
            list.SetComputeRootShaderResourceView(1, jobs);
            list.SetComputeRootUnorderedAccessView(3, tables);
            list.SetComputeRootUnorderedAccessView(4, tables);
            for first in (0..planned.fills.len()).step_by(GROUPS) {
                let end = (first + GROUPS).min(planned.fills.len());
                list.SetComputeRoot32BitConstants(0, 3, [0u32, first as u32, end as u32].as_ptr().cast(), 0);
                list.Dispatch((end - first) as u32, 1, 1);
            }
            list.ResourceBarrier(&[uav_barrier()]);
            // The scatter: a dispatch a pair of copies (the planning put
            // their items side by side).
            list.SetComputeRootShaderResourceView(1, scatter_va);
            let mut first = 0;
            while first < planned.scatters.len() {
                let (head, page, _) = &planned.scatters[first];
                let (h, p) = (key(head), key(page));
                let mut end = first + 1;
                while end < planned.scatters.len() && end - first < GROUPS && key(&planned.scatters[end].0) == h && key(&planned.scatters[end].1) == p {
                    end += 1;
                }
                list.SetComputeRootUnorderedAccessView(3, va(head));
                list.SetComputeRootUnorderedAccessView(4, va(page));
                list.SetComputeRoot32BitConstants(0, 3, [1u32, first as u32, end as u32].as_ptr().cast(), 0);
                list.Dispatch((end - first) as u32, 1, 1);
                first = end;
            }
            list.ResourceBarrier(&[uav_barrier()]);
        }
    }

    /// Groups one dispatch takes at most (Direct3D's most in x).
    const GROUPS: usize = 65_535;

    /// Records the pass for `fills` alone at this place of title list
    /// `list` (after the title's copy of a structure, which ours followed):
    /// now, or where its calls are translated. False when the list records
    /// nowhere (nothing recorded, the tables counted as not had for room).
    pub(crate) fn leaves_hw(list: *const c_void, fills: Vec<Fill>) -> bool {
        if list.is_null() || fills.is_empty() {
            return false;
        }
        let n = fills.len() as u64;
        // (What the pass fills, kept for the branch that records nowhere:
        // the fills themselves go into the list's work.)
        let taken: Vec<(u64, Alloc)> = fills.iter().map(|f| (f.dest, f.table)).collect();
        let recorded = crate::list::external(
            list.cast(),
            Box::new(move |host| {
                let fills: Vec<&Fill> = fills.iter().collect();
                record(host, &fills)
            }),
        );
        if !recorded {
            count(NO_ROOM, n);
            unfilled(taken);
        }
        recorded
    }

    /// The tables of `fills` (the title's address of ours, the table) whose
    /// pass was not recorded taken from ours again and let go: each is
    /// memory nobody filled (zeros, or an older
    /// table's words), and an update of ours keeps its table as it is
    /// (`reuse`), so a bottom level the title refits every frame would keep
    /// it unfilled for the run. Without it the next build of ours there
    /// makes and fills one anew. A table ours no longer holds (let go or
    /// replaced meanwhile) is left as it is.
    pub(crate) fn unfilled(fills: impl IntoIterator<Item = (u64, Alloc)>) {
        let mut fills = fills.into_iter().peekable();
        if fills.peek().is_none() {
            return;
        }
        let mut m = super::super::mirror();
        for (dest, table) in fills {
            // (Only while ours at the title's address still names this table.)
            let Some(entry) = m.map.get_mut(dest) else { continue };
            if entry.leaves == Some(table) {
                entry.leaves = None;
                table_free(table);
            }
        }
    }

    /// (The items' size, as the shader reads them.)
    const _: () = assert!(ITEM_WORDS * 4 == 32);
}

#[cfg(test)]
mod tests {
    use super::super::{HOLD, Suballocator};
    use super::*;

    /// A triangle geometry: `indices` of 16-bit typeless indices (0 for
    /// none), `vertices` vertices of three floats.
    fn geometry(indices: u32, vertices: u32) -> GeometryDesc {
        GeometryDesc {
            kind: 0,
            flags: 1,
            transform: 0,
            index_format: if indices != 0 { 53 } else { 0 },
            vertex_format: 6,
            index_count: indices,
            vertex_count: vertices,
            indices: if indices != 0 { 0x2_0000_1000 } else { 0 },
            vertices: 0x2_0010_0000,
            vertex_stride: 12,
        }
    }

    fn table_at(offset: u64, size: u64) -> Alloc {
        Alloc { pool: 0, offset, size, va: 0x9_0000_0000 + offset }
    }

    /// Triangles counted as DXR numbers them, indexed or not; the prefix
    /// runs over them; boxes, no geometry, too many geometries or too many
    /// triangles have no table.
    #[test]
    fn a_tables_layout_is_its_geometries_prefix_and_triangles() {
        let got = layout(&[geometry(300, 120), geometry(0, 99), geometry(6, 4)]).unwrap();
        assert_eq!(got, Layout { g: 3, prefix: vec![0, 100, 133, 135], words: 2 + 3 + 135 });
        assert_eq!((got.bytes(), got.entries()), (4 * 140, 135));
        // One geometry, not indexed.
        assert_eq!(layout(&[geometry(0, 3)]), Some(Layout { g: 1, prefix: vec![0, 1], words: 4 }));
        // A 32-bit index format counts its indices too; one DXR refuses has none.
        assert_eq!(layout(&[GeometryDesc { index_format: 42, ..geometry(9, 30) }]).map(|l| l.entries()), Some(3));
        assert_eq!(layout(&[GeometryDesc { index_format: 99, ..geometry(9, 30) }]), None);
        // Boxes, nothing, too many geometries.
        assert_eq!(layout(&[geometry(3, 3), GeometryDesc { kind: 1, ..geometry(3, 3) }]), None);
        assert_eq!(layout(&[]), None);
        assert!(layout(&vec![geometry(3, 3); GEOMETRIES_MOST as usize]).is_some());
        assert_eq!(layout(&vec![geometry(3, 3); GEOMETRIES_MOST as usize + 1]), None);
        // Up to 2^24 triangles, and no more.
        let most = ENTRIES_MOST as u32 * 3;
        assert_eq!(layout(&[geometry(most, 3)]).map(|l| l.entries()), Some(ENTRIES_MOST));
        assert_eq!(layout(&[geometry(most, 3), geometry(3, 3)]), None);
        // The same from what ours was built of.
        let geometries = [geometry(300, 120), geometry(0, 99)];
        assert_eq!(layout_signed(&Signature::of(&geometries)), layout(&geometries));
        assert_eq!(layout_signed(&Signature::default()), None);
    }

    /// A bottom level with a geometry that asks its any-hit code once a hit
    /// is one the walks may not guide: told by the title's descriptions and
    /// by what ours was built of alike; opaque alone, or nothing, is not.
    #[test]
    fn a_geometry_that_asks_its_any_hit_code_once_gets_no_table() {
        let geometries = [geometry(300, 120), geometry(0, 99)];
        assert!(!once(&geometries) && !once_signed(&Signature::of(&geometries)));
        let asks = [geometry(300, 120), GeometryDesc { flags: ANY_HIT_ONCE | 1, ..geometry(0, 99) }];
        assert!(once(&asks) && once_signed(&Signature::of(&asks)));
        assert!(once(&[GeometryDesc { flags: ANY_HIT_ONCE, ..geometry(3, 3) }]));
        assert!(!once(&[]) && !once_signed(&Signature::default()));
    }

    /// An entry is the element's node pointer of kind 0 as a box node
    /// stores it: the offset from the header in 64-byte units, three bits
    /// up, with no half bit for a pair's second triangle.
    #[test]
    fn a_leafs_entry_is_its_kind_0_pointer() {
        assert_eq!(leaf_entry(0, 0), 0);
        assert_eq!(leaf_entry(0x400, 0), 0x80);
        assert_eq!(leaf_entry(0x400, 3), (0x400 + 192) / 64 * 8);
        assert_eq!(leaf_entry(0x400, 3) & 7, 0);
        assert_eq!(leaf_entry(64, 1), 16);
        // (A pointer of 32 bits: offsets up to 32 GiB of 64-byte nodes.)
        assert_eq!(leaf_entry(!63, 0), (u32::MAX >> 6) << 3);
    }

    /// The contribution names the table by its 256-byte step, NO_LEAVES for
    /// none or one that does not fit, and the record's flags stay.
    #[test]
    fn the_contribution_names_the_table_and_keeps_the_flags() {
        assert_eq!(contribution(Some(0)), 0);
        assert_eq!(contribution(Some(0x1_0000)), 0x100);
        assert_eq!(contribution(Some(LEAF_TABLE_BYTES - STRUCTURE_ALIGN)), (LEAF_TABLE_BYTES / STRUCTURE_ALIGN - 1) as u32);
        assert_eq!(contribution(None), NO_LEAVES);
        assert_eq!(contribution(Some(0x101)), NO_LEAVES);
        assert_eq!(contribution(Some(u64::from(NO_LEAVES) * STRUCTURE_ALIGN)), NO_LEAVES);
        assert_eq!(with_contribution(0x0900_0002, 0x100), 0x0900_0100);
        assert_eq!(with_contribution(0x0800_0000, NO_LEAVES), 0x08FF_FFFF);
        assert_eq!(with_contribution(0xFFFF_FFFF, 0), 0xFF00_0000);
        // Every table's step fits.
        assert!(LEAF_TABLE_BYTES / STRUCTURE_ALIGN < u64::from(NO_LEAVES));
    }

    /// With no extra the buffer is the tables alone, as before; with extra it
    /// is longer by exactly that, and a sum that overflows has no buffer.
    #[test]
    fn the_buffer_is_the_tables_and_the_extra() {
        assert_eq!(buffer_bytes(0), Some(LEAF_TABLE_BYTES));
        assert_eq!(buffer_bytes(1 << 20), Some(LEAF_TABLE_BYTES + (1 << 20)));
        assert_eq!(buffer_bytes(u64::MAX), None);
        assert_eq!(buffer_bytes(u64::MAX - LEAF_TABLE_BYTES), Some(u64::MAX));
    }

    /// The seal starts at the buffer's address plus [`LEAF_TABLE_BYTES`], and
    /// there is none when the buffer was made with no extra.
    #[test]
    fn the_seal_starts_after_the_tables() {
        assert_eq!(extra_at(0x9_0000_0000, 1 << 20), Some(0x9_0000_0000 + LEAF_TABLE_BYTES));
        assert_eq!(extra_at(0x9_0000_0000, 0), None);
        assert_eq!(extra_at(u64::MAX, 1), None);
        // Whole steps of the walks' address unit, so the seal's address is as aligned as the tables'.
        assert_eq!(LEAF_TABLE_BYTES % STRUCTURE_ALIGN, 0);
    }

    /// The allocator's pool is the tables' length however long the buffer
    /// is: filled, the next table has no room, and no table lies at or past
    /// [`LEAF_TABLE_BYTES`].
    #[test]
    fn the_pool_is_the_tables_alone() {
        let va = 0x9_0000_0000u64;
        // (the pool `make_with` gives the allocator, whatever `extra` is)
        let mut tables = pool(va).unwrap();
        let chunk = 1u64 << 20;
        let mut taken = 0;
        while let Ok(table) = tables.alloc(chunk, 10) {
            assert!(table.offset + table.size <= LEAF_TABLE_BYTES);
            assert!(table.va + table.size <= va + LEAF_TABLE_BYTES);
            taken += table.size;
        }
        assert_eq!(taken, LEAF_TABLE_BYTES);
        assert!(tables.alloc(STRUCTURE_ALIGN, 10).is_err());
    }

    /// On the software adapter: the buffer made with extra is that much
    /// longer than the tables, `seal_memory` names its address after them,
    /// and the real pool, filled, hands out tables only inside the tables
    /// and then none. Returns early only without the software adapter or
    /// the host's mapping on it; a failure to make the buffer fails the
    /// test. (The buffer is one static of the process, so this is the one
    /// test that makes it.)
    #[cfg(windows)]
    #[test]
    fn the_made_buffer_holds_the_seal_after_the_tables() {
        // Holds the adapter's turn for the whole test: the pass compiles.
        let Some(gpu) = crate::indirect::tests::WarpHarness::new() else { return };
        let extra = 1u64 << 20;
        make_with(&gpu.device, extra).expect("the tables' buffer on the software adapter");
        let (buffer, at) = seal_memory().expect("made with extra");
        // SAFETY: a live buffer.
        let (va, width) = unsafe { (buffer.GetGPUVirtualAddress(), buffer.GetDesc().Width) };
        assert_eq!(width, LEAF_TABLE_BYTES + extra);
        assert_eq!(at, va + LEAF_TABLE_BYTES);
        // Fill the made pool: every table lies before the seal, and then there is no room.
        let chunk = 1u64 << 20;
        let mut tables = Vec::new();
        while let Some(table) = table_memory(chunk) {
            assert!(table.va >= va && table.va + table.size <= at);
            tables.push(table);
        }
        assert_eq!(tables.len() as u64, LEAF_TABLE_BYTES / chunk);
        for table in tables {
            table_free(table);
        }
    }

    /// A table moves with ours when its memory is reused: kept as it is by
    /// an update, filled again by a build while it holds the layout, let go
    /// (and a new one filled) when it does not, let go when none is wanted.
    #[test]
    fn a_table_is_kept_refilled_or_let_go_with_ours() {
        let held = table_at(0x1000, 0x400);
        assert_eq!(reuse(Some(held), true, Some(0x400)), Reuse { keep: Some(held), free: None, fill: false });
        assert_eq!(reuse(Some(held), false, Some(0x300)), Reuse { keep: Some(held), free: None, fill: true });
        assert_eq!(reuse(Some(held), false, Some(0x500)), Reuse { keep: None, free: Some(held), fill: true });
        assert_eq!(reuse(Some(held), true, Some(0x500)), Reuse { keep: None, free: Some(held), fill: true });
        assert_eq!(reuse(Some(held), false, None), Reuse { keep: None, free: Some(held), fill: false });
        assert_eq!(reuse(None, false, Some(0x10)), Reuse { keep: None, free: None, fill: true });
        assert_eq!(reuse(None, true, None), Reuse { keep: None, free: None, fill: false });
    }

    /// Ours let go gives back its structure's memory and its table, each to
    /// its own suballocator, held there until HOLD frames later; a table
    /// moved into the new entry is not given back.
    #[test]
    fn a_table_is_let_go_with_ours_and_not_when_moved() {
        let mut structures = Suballocator::default();
        let mut tables = Suballocator::default();
        structures.add_pool(0x1_0000_0000, 1 << 20).unwrap();
        tables.add_pool(0x9_0000_0000, 1 << 20).unwrap();
        let memory = structures.alloc(0x1000, 10).unwrap();
        let table = tables.alloc(0x300, 10).unwrap();
        let mut entry = Entry::new(0x100, memory, Signature::of(&[geometry(3, 3)]), 0, 10, false);
        entry.leaves = Some(table);
        // Reused by the next build: the table moves into the new entry.
        let moved = reuse(entry.leaves, false, layout(&[geometry(3, 3)]).map(|l| l.bytes()));
        assert_eq!((moved.keep, moved.free), (Some(table), None));
        let mut again = Entry::new(0x100, memory, Signature::of(&[geometry(3, 3)]), 0, 11, false);
        again.leaves = moved.keep;
        assert_eq!(tables.held_bytes(), 0);
        // Let go: both back, held.
        freed(again, |a| assert!(structures.free(a, 12)), |a| assert!(tables.free(a, 12)));
        assert_eq!(structures.held_bytes(), 0x1000);
        assert_eq!(tables.held_bytes(), 0x300);
        // Not before the hold: the table's memory is not given again.
        assert_ne!(tables.alloc(0x300, 12 + HOLD - 1).map(|a| a.offset), Ok(table.offset));
        // Ours without a table gives back its structure alone.
        let bare = Entry::new(0x100, structures.alloc(0x100, 20).unwrap(), Signature::default(), 0, 20, false);
        let mut tables_freed = 0;
        freed(bare, |_| {}, |_| tables_freed += 1);
        assert_eq!(tables_freed, 0);
    }

    /// A structure of the title's, as the header says it: 64 bytes of
    /// header, two box nodes, then `leaves` elements of (geometry and
    /// flags, primitive 0, primitive 1) in dwords 12-14. Synthetic.
    fn structure(leaves: &[(u32, u32, u32)], count: u32) -> Vec<u8> {
        let elements = 64 * 3;
        let mut bytes = vec![0u8; elements as usize + 64 * leaves.len()];
        let mut put = |at: usize, w: u32| bytes[at..at + 4].copy_from_slice(&w.to_le_bytes());
        put(12, count);
        put(52, elements);
        // (Box nodes whose dwords 12-14 look like a leaf's: never read as one.)
        put(64 + 48, 0x100);
        for (j, &(kinds, p0, p1)) in leaves.iter().enumerate() {
            let at = elements as usize + 64 * j + 48;
            put(at, kinds);
            put(at + 4, p0);
            put(at + 8, p1);
        }
        bytes
    }

    /// The pass's reference: every triangle a leaf names gets that leaf's
    /// kind-0 pointer, both of a pair the same, nothing for a geometry or
    /// primitive past the layout, nothing past the header's count, and the
    /// rest NO_LEAF.
    #[test]
    fn the_pass_writes_each_leaf_where_its_triangles_are() {
        let l = layout(&[geometry(0, 9), geometry(0, 6)]).unwrap();
        let leaves = [
            (0x000, 2, 0),
            // A pair: primitives 0 and 1 of geometry 1.
            (0x100 | PAIR | 1, 0, 1),
            (0x000, 0, 7),
            // Past the geometries, and past geometry 0's primitives.
            (0x200, 0, 0),
            (0x000, 3, 0),
            // Past the header's count.
            (0x000, 1, 0),
        ];
        let table = pass_reference(&l, &structure(&leaves, 5));
        assert_eq!(&table[..4], &[2, 0, 3, 5]);
        let elements = 64 * 3;
        let entries = &table[4..];
        assert_eq!(entries, &[leaf_entry(elements, 2), NO_LEAF, leaf_entry(elements, 0), leaf_entry(elements, 1), leaf_entry(elements, 1)]);
        assert_eq!(table.len() as u64, l.words);
    }

    /// The job list: chunks of each table's words, every prefix after them,
    /// a scatter item a page held, side by side for the same two copies; a
    /// header in no copy is unread, a page in none passed over.
    #[test]
    fn the_job_list_has_a_chunk_a_table_part_and_an_item_a_page() {
        const PAGE: u64 = 1 << 16;
        let small = Fill { table: table_at(0x100, 0x40), dest: 0x5_0000_FF00, title_len: 0x200, layout: layout(&[geometry(0, 6)]).unwrap() };
        let big_layout = layout(&[geometry(0, 3 * 5000)]).unwrap();
        let big = Fill { table: table_at(0x1_0000, big_layout.bytes()), dest: 0x6_0000_0000, title_len: 2 * PAGE + 64, layout: big_layout };
        let lost = Fill { dest: 0x7_0000_0000, ..small.clone() };
        // Copies by number; the second page of `big` is in none.
        let pages = |at: u64, len: u64| -> Vec<Option<(u32, u64)>> {
            let first = at / PAGE;
            let last = (at + len - 1) / PAGE;
            (first..=last)
                .map(|p| match p {
                    p if p == 0x5_0000_FF00 / PAGE => Some((7, 0x3_0000)),
                    p if p == 0x5_0000_FF00 / PAGE + 1 => Some((3, 0x1_0000)),
                    p if p == 0x6_0000_0000 / PAGE => Some((3, 0)),
                    p if p == 0x6_0000_0000 / PAGE + 2 => Some((7, 0x2_0000)),
                    _ => None,
                })
                .collect()
        };
        let got = planned(&[&small, &big, &lost], PAGE, pages, |&c| u64::from(c));
        // Chunks: one, two (5,006 words), one.
        assert_eq!(got.fills.len(), 4);
        assert_eq!(got.fills[0], [0x40, 5, 1, 32, 0, 0, 0, 0]);
        assert_eq!(got.fills[1], [0x4000, 5003, 1, 34, 0, 0, 0, 0]);
        assert_eq!(got.fills[2], [0x4000, 5003, 1, 34, FILL_CHUNK as u32, 0, 0, 0]);
        assert_eq!(got.prefixes, vec![0, 2, 0, 5000, 0, 2]);
        assert_eq!(got.unread, 1);
        // `small` across two pages (its header in copy 7), `big` in its
        // first and third.
        let items: Vec<(u32, u32, [u32; ITEM_WORDS])> = got.scatters.clone();
        assert_eq!(
            items,
            vec![
                (3, 3, [0x4000, 5003, 0, 0, 0, 1024, 0, 0]),
                (3, 7, [0x4000, 5003, 0, 0x2_0000, 2 * PAGE as u32, 1, 0, 0]),
                (7, 3, [0x40, 5, 0x3_FF00, 0x1_0000, 0x100, 4, 0, 0]),
                (7, 7, [0x40, 5, 0x3_FF00, 0x3_FF00, 0, 4, 0, 0]),
            ]
        );
        assert_eq!(got.scatter_at(), 4 * ITEM_WORDS + 6);
        assert_eq!(got.bytes(), ((4 + 4) * ITEM_WORDS as u64 + 6) * 4);
        // No pages at all: everything unread, the tables still filled.
        let none = planned(&[&small], PAGE, |_, _| Vec::<Option<(u32, u64)>>::new(), |&c| u64::from(c));
        assert_eq!((none.fills.len(), none.scatters.len(), none.unread), (1, 0, 1));
    }

    /// On the card, the pass writes what its reference does: a structure
    /// of the title's laid over two small pages in two copies (the header's
    /// and another), both pairs of copies dispatched, the tables' memory
    /// and the copies around the structure garbage first, read back and
    /// compared word for word. Passes over a PC without a Direct3D 12 card.
    #[cfg(windows)]
    #[test]
    fn the_pass_on_the_card_writes_what_its_reference_does() {
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
        use windows::core::Interface;

        // The structure: 64 bytes of header, two box nodes, six elements.
        let l = layout(&[geometry(0, 9), geometry(0, 6)]).unwrap();
        let leaves = [(0x000, 2, 0), (0x100 | PAIR | 1, 0, 1), (0x000, 0, 7), (0x200, 0, 0), (0x000, 3, 0), (0x000, 1, 0)];
        let bytes = structure(&leaves, 5);
        // Pages of 512 bytes; the structure at 0x1100 lies over the page at
        // 0x1000 (in copy 1 at 0x400) and the one at 0x1200 (copy 2, 0x200).
        const PAGE: u64 = 512;
        let (dest, len) = (0x1100u64, bytes.len() as u64);
        let fill = Fill { table: table_at(0x100, l.bytes().next_multiple_of(STRUCTURE_ALIGN)), dest, title_len: len, layout: l.clone() };
        let pages = |at: u64, len: u64| -> Vec<Option<(u32, u64)>> {
            (at / PAGE..=(at + len - 1) / PAGE)
                .map(|p| match p * PAGE {
                    0x1000 => Some((1, 0x400)),
                    0x1200 => Some((2, 0x200)),
                    _ => None,
                })
                .collect()
        };
        let planned = planned(&[&fill], PAGE, pages, |&c| u64::from(c));
        assert_eq!((planned.unread, planned.scatters.len()), (0, 2));
        // What each buffer starts as: garbage, and the structure's bytes
        // where the copies hold them.
        const BYTES: usize = 4096;
        let mut tables = vec![0x5Au8; BYTES];
        let mut one = vec![0xABu8; BYTES];
        let mut two = vec![0xCDu8; BYTES];
        one[0x500..0x600].copy_from_slice(&bytes[..0x100]);
        two[0x200..0x200 + bytes.len() - 0x100].copy_from_slice(&bytes[0x100..]);
        let before = tables.clone();

        // SAFETY: a device, buffers, one list recorded, run and waited for,
        // all of our own; mapped bytes written and read within their sizes.
        unsafe {
            let mut device: Option<ID3D12Device> = None;
            if D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device).is_err() {
                return;
            }
            let device = device.unwrap();
            let (root, pso) = compiled(&device).unwrap();
            let buffer = |kind: D3D12_HEAP_TYPE, bytes: usize, state: D3D12_RESOURCE_STATES, uav: bool| -> ID3D12Resource {
                let desc = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: bytes as u64,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    Flags: if uav { D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS } else { D3D12_RESOURCE_FLAG_NONE },
                    ..Default::default()
                };
                let mut made: Option<ID3D12Resource> = None;
                device
                    .CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut made)
                    .unwrap();
                made.unwrap()
            };
            let mapped = |b: &ID3D12Resource| {
                let mut data = std::ptr::null_mut();
                b.Map(0, None, Some(&mut data)).unwrap();
                data.cast::<u8>()
            };
            // Uploads: the three buffers' first bytes, then the job list.
            let upload = buffer(D3D12_HEAP_TYPE_UPLOAD, 3 * BYTES + planned.bytes() as usize, D3D12_RESOURCE_STATE_GENERIC_READ, false);
            let up = mapped(&upload);
            for (n, start) in [&tables, &one, &two].into_iter().enumerate() {
                std::ptr::copy_nonoverlapping(start.as_ptr(), up.add(n * BYTES), BYTES);
            }
            written(&planned, up.add(3 * BYTES).cast::<u32>());
            let cards = [0, 1, 2].map(|_| buffer(D3D12_HEAP_TYPE_DEFAULT, BYTES, D3D12_RESOURCE_STATE_COPY_DEST, true));
            let back = buffer(D3D12_HEAP_TYPE_READBACK, BYTES, D3D12_RESOURCE_STATE_COPY_DEST, false);
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).unwrap();
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
            let state = |b: &ID3D12Resource, from: D3D12_RESOURCE_STATES, to: D3D12_RESOURCE_STATES| D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        pResource: std::mem::transmute_copy(b),
                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                        StateBefore: from,
                        StateAfter: to,
                    }),
                },
                ..Default::default()
            };
            for (n, card) in cards.iter().enumerate() {
                list.CopyBufferRegion(card, 0, &upload, (n * BYTES) as u64, BYTES as u64);
                list.ResourceBarrier(&[state(card, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
            }
            let [t, a, b] = cards.each_ref().map(|c| c.GetGPUVirtualAddress());
            let jobs = upload.GetGPUVirtualAddress() + 3 * BYTES as u64;
            dispatched(&list, (&root, &pso), t, jobs, &planned, |&c| u64::from(c), |&c| if c == 1 { a } else { b });
            list.ResourceBarrier(&[state(&cards[0], D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            list.CopyBufferRegion(&back, 0, &cards[0], 0, BYTES as u64);
            list.Close().unwrap();
            queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().unwrap())]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            queue.Signal(&fence, 1).unwrap();
            // (No event: returns once the card has done it.)
            fence.SetEventOnCompletion(1, HANDLE::default()).unwrap();
            std::ptr::copy_nonoverlapping(mapped(&back), tables.as_mut_ptr(), BYTES);
        }
        // The table where it was put, word for word the reference's.
        let words: Vec<u32> = tables.chunks_exact(4).map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]])).collect();
        let at = 0x100 / 4;
        assert_eq!(&words[at..at + l.words as usize], &pass_reference(&l, &bytes)[..]);
        // And nothing else of the tables' memory written.
        assert_eq!(&tables[..0x100], &before[..0x100]);
        assert_eq!(&tables[0x100 + l.bytes() as usize..], &before[0x100 + l.bytes() as usize..]);
    }

    /// The pass's source compiles with the compiler the host uses for its
    /// own passes, and its root signature with it.
    #[cfg(windows)]
    #[test]
    fn the_pass_compiles() {
        use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
        use windows::Win32::Graphics::Direct3D::ID3DBlob;
        use windows::core::s;
        let source = source();
        let mut code: Option<ID3DBlob> = None;
        let mut errors: Option<ID3DBlob> = None;
        // SAFETY: the source and names live through the call; out pointers ours.
        let made = unsafe {
            D3DCompile(source.as_ptr().cast(), source.len(), s!("leaves"), None, None, s!("main"), s!("cs_5_1"), 0, 0, &mut code, Some(&mut errors))
        };
        let said = errors.map_or_else(String::new, |e| {
            // SAFETY: the blob's own bytes.
            String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(e.GetBufferPointer().cast::<u8>(), e.GetBufferSize()) }).into_owned()
        });
        assert!(made.is_ok(), "{said}");
        // SAFETY: a blob the compiler gave.
        assert!(code.is_some_and(|c| unsafe { c.GetBufferSize() } > 0));
    }
}
