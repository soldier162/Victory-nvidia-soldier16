//! The title's own geometry formats, decoded on the card before our bottom
//! levels are built from them (`crate::rt`): DXR builds only from indices and
//! positions it knows, and two of the formats the title's builder calls name
//! are not Direct3D's at all.
//!
//! # What the title's builder library reads
//!
//! Worked out from the triangle loaders of the title's builder library (its
//! build and its update loader read the same way), and checked against the
//! headers a run of the missing trace said (`rt_missing.rs`):
//!
//! - **Index format 53 is always a cluster stream**, never Direct3D's 16-bit
//!   typeless indices. At the geometry's index address ([`Stream`]):
//!   - dword 0: the groups `G` in bits 0-16 (bit 31 was set in every one
//!     seen; the loader reads nothing above bit 16);
//!   - dword 1: the triangles `T` (the description's index count over three);
//!   - dword 2: the entries `E` of the entry table. The loader never reads
//!     it: it is what the runs showed (the vertex count, or a few more where
//!     groups share vertices), and what bounds the table here;
//!   - from byte 12, 16 bytes a group: the group's first entry is the low 16
//!     bits of its dword 1, with bit 14 of its dword 0 as bit 16
//!     ([`group_base`]); the loader reads nothing else of a group;
//!   - from byte `12 + 16 G`, a dword a triangle: three 7-bit entries of its
//!     group in bits 0-6, 7-13 and 14-20, the group in bits 21-31
//!     ([`locals`]);
//!   - from byte `12 + 16 G + 4 T`, the entry table, a 16-bit vertex index an
//!     entry: a triangle's vertex is entry `base + local`.
//! - **Bit 15 of the vertex stride is a winding flip**, not stride
//!   ([`STRIDE_FLIP`]): every format is read at `stride & 0x7FFF`
//!   ([`STRIDE_BITS`]), and a cluster stream's triangle with the bit set has
//!   its first and third vertex swapped. Plain indices ignore it.
//! - **Vertex format 16 is always a quantized position**, not two floats:
//!   32 bytes before vertex 0 hold the base (three floats), how the axes are
//!   ordered (a dword), and from byte 16 the scale (three floats)
//!   ([`Quantized`]); each vertex is two dwords `d0`, `d1`: x the top 24
//!   bits of `d0`, y the low 16 bits of `d1` above the low 8 of `d0`, z the
//!   top 16 of `d1`. A coordinate is `q * scale + base`, a product rounded
//!   and then a sum rounded: the build loader's multiply and add are two
//!   operations the compiler was not allowed to fuse (the update loader's
//!   may be fused; ours are built from the build loader's rule), so ours
//!   are the same two roundings ([`dequantized`], the shader's `precise`).
//!   Order 0 gives (z, y, x), 1 gives (y, z, x), anything else (x, y, z).
//!
//! # The pass
//!
//! Every indexed geometry of ours is built from 32-bit indices the pass
//! wrote ([`Part::Clusters`] for a stream, [`Part::Plain`] for 16- or
//! 32-bit indices), and every quantized one from three floats a vertex the
//! pass wrote ([`Part::Positions`]): one thread an element, each item a
//! chunk of [`CHUNK`] elements a group of 256 threads takes. The pass
//! checks every read against the stream's own counts before it makes it,
//! and every index it writes against the geometry's vertex count: an index
//! past the vertices, a triangle naming a group the stream has not, or an
//! entry past the table is written as a triangle of vertex 0 alone, and the
//! bottom level's verdict cell is told ([`BAD_INDEX`], [`BAD_STREAM`]). So
//! no build of ours reads a vertex past the geometry's own (the plain
//! indices go through the pass for the same reason: DXR reads
//! `vertices + index * stride` for whatever index it is handed, and an
//! index past the vertex count reads past the copy), and no read of the
//! pass leaves the ranges planned on the CPU, whose host copies the
//! submission brings up to date.
//!
//! The pass's verdict is only read [`super::HOLD`] frames on, and a top
//! level may name the bottom level, and be traced, before then: a triangle
//! written as vertex 0 alone is a hole the title's structure has not, where
//! a walk of ours could end at a miss the title's would not. So every
//! triangle is checked on the CPU first, at the builder's call, the same
//! way ([`stream_checked`], [`plain_checked`]), and a geometry with any
//! that would be written so is refused ([`Refused::Stream`]): its top
//! levels get the veto. The pass's own check is what is left for bytes that
//! change between the call and the submission (the card's copy is taken
//! then). A bottom level whose cell says anything is let go when its
//! verdict is read (the mirror's `slots_now`), with every structure its
//! build went into and every later build at its address, its cause noted
//! as [`Refused::Stream`]; and that address is marked ([`Marks`]): each
//! build there from then on is held back from the top levels until its own
//! verdict has been read, until one comes back clean.
//!
//! Where the bytes are: the title's streams, indices and quantized
//! positions are read on the card where the host copies of title memory
//! hold them (refreshed with the list, as every geometry DXR reads is), and
//! what the pass writes goes into this frame's region of the decode ring,
//! card memory DXR reads in the same list and nothing else ever reads. The
//! CPU reads every index of a geometry once, from the title's own memory
//! where it lies (a stream's header, groups, triangles and entry table, or
//! the plain indices; through the fault-safe reader, at the builder's call,
//! into one buffer of [`CHECK_READ`] bytes and the table), checks them and
//! keeps nothing of them; it moves no byte anywhere (the card reads its own
//! copy). It writes the pass's job list, 48 bytes an item, into this
//! frame's region of the instance ring. Run F's 312 cluster geometries and
//! 47 plain ones a frame would be some 5 MB a frame written and read on the
//! card, and some 2 MB a frame read by the CPU (a third of it: 4 bytes a
//! triangle and 2 an entry where the pass writes 12 a triangle); the stats
//! line says the bytes and the time.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use super::{COUNT_MOST, Refused};

// ---------------------------------------------------------------------------
// The title's formats
// ---------------------------------------------------------------------------

/// The bits of a geometry's vertex stride that are its stride, in every
/// format: what the title's loaders step by.
pub const STRIDE_BITS: u64 = 0x7FFF;
/// The bit of a geometry's vertex stride that flips a cluster stream's
/// winding (its triangles' first and third vertex swapped).
pub(crate) const STRIDE_FLIP: u64 = 0x8000;
/// The index format (Direct3D's 16-bit typeless number) the title names for
/// its cluster streams.
pub(crate) const CLUSTER_FORMAT: u32 = 53;
/// The vertex format (Direct3D's two-float number) the title names for its
/// quantized positions.
pub(crate) const QUANTIZED_FORMAT: u32 = 16;
/// Bytes of the quantized positions' header, just before vertex 0.
pub const QUANTIZED_HEADER: u64 = 32;
/// Bytes of one quantized position.
pub(crate) const QUANTIZED_BYTES: u64 = 8;
/// Bytes of a cluster stream's header, before its groups.
const STREAM_HEAD: u64 = 12;
/// Bytes of one group of a cluster stream.
const GROUP_BYTES: u64 = 16;
/// Groups a stream may have: a triangle names its group in 11 bits.
pub(crate) const GROUPS_MOST: u32 = 2048;
/// Entries a triangle can reach past its group's first: 7 bits each.
const LOCAL_ENTRIES: u64 = 128;
/// The loader's offsets into a stream are 31-bit: a stream must end below.
const STREAM_MOST: u64 = 1 << 31;

/// DXR's formats of what the pass writes: 32-bit unsigned indices
/// (`DXGI_FORMAT_R32_UINT`) and three floats a vertex
/// (`DXGI_FORMAT_R32G32B32_FLOAT`), 12 bytes apart.
pub(crate) const DECODED_INDEX_FORMAT: u32 = 42;
pub(crate) const DECODED_VERTEX_FORMAT: u32 = 6;
pub(crate) const DECODED_STRIDE: u64 = 12;

/// What a cluster stream's header says ([`stream_header`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Stream {
    pub groups: u32,
    pub triangles: u32,
    pub entries: u32,
}

impl Stream {
    /// Where the triangles' dwords begin, from the stream's start.
    pub(crate) fn triangles_at(&self) -> u64 {
        STREAM_HEAD + GROUP_BYTES * u64::from(self.groups)
    }

    /// Where the entry table begins, from the stream's start.
    pub(crate) fn entries_at(&self) -> u64 {
        self.triangles_at() + 4 * u64::from(self.triangles)
    }

    /// Bytes of the whole stream.
    pub(crate) fn bytes(&self) -> u64 {
        self.entries_at() + 2 * u64::from(self.entries)
    }
}

/// The first entry of a group whose first two dwords are `d0` and `d1`: the
/// low 16 bits of `d1`, with bit 14 of `d0` as bit 16.
pub(crate) fn group_base(d0: u32, d1: u32) -> u32 {
    (d1 & 0xFFFF) | ((d0 << 2) & 0x1_0000)
}

/// A triangle's dword taken apart: its three entries of its group (before
/// any flip), and the group.
pub(crate) fn locals(word: u32) -> ([u32; 3], u32) {
    ([word & 0x7F, (word >> 7) & 0x7F, (word >> 14) & 0x7F], word >> 21)
}

/// The little-endian dword at byte `at` of `bytes` (0 past the end).
fn dword(bytes: &[u8], at: usize) -> u32 {
    bytes.get(at..at + 4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// The header of the cluster stream at title address `at` of a geometry of
/// `index_count` indices, read through `read` (the fault-safe reader on the
/// card side) and checked: the groups 1 to [`GROUPS_MOST`], three indices a
/// triangle as the description counts them, an entry table of at least one
/// entry that every group's first entry lies in and that no triangle could
/// reach past by more than its 7 bits (a longer one is a misread header),
/// and a stream the loader's 31-bit offsets reach the end of. Reads 12
/// bytes, then 16 a group. [`Refused::Align`] for a stream not on a dword
/// (the loader reads dwords), [`Refused::Stream`] for one that does not
/// read or does not check.
pub(crate) fn stream_header(at: u64, index_count: u32, mut read: impl FnMut(u64, &mut [u8]) -> bool) -> Result<Stream, Refused> {
    stream_groups(at, index_count, &mut read).map(|(stream, _)| stream)
}

/// [`stream_header`], with the groups' bytes it read and checked (16 a
/// group, in group order) given back as well, for [`stream_checked`].
fn stream_groups(at: u64, index_count: u32, read: &mut impl FnMut(u64, &mut [u8]) -> bool) -> Result<(Stream, Vec<u8>), Refused> {
    if at == 0 || !at.is_multiple_of(4) {
        return Err(Refused::Align);
    }
    // The header's three dwords.
    let mut head = [0u8; STREAM_HEAD as usize];
    if !read(at, &mut head) {
        return Err(Refused::Stream);
    }
    let (h0, h1, h2) = (dword(&head, 0), dword(&head, 4), dword(&head, 8));
    let stream = Stream { groups: h0 & 0x1_FFFF, triangles: h1, entries: h2 };
    // (Counts first: nothing more is read of a header that does not check.)
    let groups_ok = (1..=GROUPS_MOST).contains(&stream.groups);
    let triangles_ok = stream.triangles != 0 && u64::from(stream.triangles) * 3 == u64::from(index_count);
    let entries_ok = stream.entries != 0 && stream.entries <= COUNT_MOST;
    if !(groups_ok && triangles_ok && entries_ok) {
        return Err(Refused::Stream);
    }
    // The stream's end, inside the address space and the loader's reach.
    if stream.bytes() >= STREAM_MOST || at.checked_add(stream.bytes()).is_none() {
        return Err(Refused::Stream);
    }
    // The groups, 16 bytes each (at most 32 KiB, read once).
    let mut groups = vec![0u8; (GROUP_BYTES * u64::from(stream.groups)) as usize];
    if !read(at + STREAM_HEAD, &mut groups) {
        return Err(Refused::Stream);
    }
    let mut largest = 0u32;
    for g in groups.chunks_exact(GROUP_BYTES as usize) {
        let base = group_base(dword(g, 0), dword(g, 4));
        // (Every group's first entry is one of the table's.)
        if base >= stream.entries {
            return Err(Refused::Stream);
        }
        largest = largest.max(base);
    }
    // A table longer than any triangle can reach is not this stream's.
    if u64::from(stream.entries) > u64::from(largest) + LOCAL_ENTRIES {
        return Err(Refused::Stream);
    }
    Ok((stream, groups))
}

/// Bytes the CPU's checks read of a stream's triangles, or of plain
/// indices, at a time ([`stream_checked`], [`plain_checked`]): one buffer
/// this long, whatever the geometry's length.
const CHECK_READ: usize = 64 << 10;

/// One of the CPU's checks under way: when it began and the bytes it has
/// asked `read` for, both counted for the stats line when it ends, whether
/// it passed or not ([`CHECKED`], [`CHECK_NANOS`]).
struct Checking {
    from: std::time::Instant,
    bytes: u64,
}

impl Checking {
    fn now() -> Checking {
        Checking { from: std::time::Instant::now(), bytes: 0 }
    }
}

impl Drop for Checking {
    fn drop(&mut self) {
        count(CHECKED, self.bytes);
        count(CHECK_NANOS, u64::try_from(self.from.elapsed().as_nanos()).unwrap_or(u64::MAX));
    }
}

/// The cluster stream at title address `at` of a geometry of `index_count`
/// indices over `vertex_count` vertices, read whole through `read` and
/// checked triangle by triangle as the pass checks it ([`cluster_triangle`],
/// with the stride's `flip`): its header ([`stream_header`]) when every
/// triangle names a group the stream has, entries inside its table and
/// vertices below the count; [`Refused::Stream`] for one triangle that
/// does not, or for any of it that does not read ([`Refused::Align`] for a
/// stream off a dword).
///
/// This is what keeps a bottom level of ours from ever being built with a
/// hole the title's has not. The pass writes a bad triangle as vertex 0
/// alone, and its verdict is only read [`super::HOLD`] frames on: a top level
/// may name that bottom level, and be traced, all that time, with a hole
/// where the title's walk would hit. So a stream with any such triangle is
/// refused here, at the builder's call, and its top levels get the veto.
/// The pass's own check stays for bytes that change between the call and
/// the list's submission (which is when the card's copy is taken).
///
/// Reads the header and groups (as [`stream_header`] does), the entry table
/// whole (no more than 2^17 + 128 entries, 256 KiB: the header's check
/// keeps it to its groups' reach), then the triangles [`CHECK_READ`] bytes
/// at a time.
pub(crate) fn stream_checked(
    at: u64,
    index_count: u32,
    vertex_count: u32,
    flip: bool,
    mut read: impl FnMut(u64, &mut [u8]) -> bool,
) -> Result<Stream, Refused> {
    let mut checking = Checking::now();
    let (stream, groups) = stream_groups(at, index_count, &mut read)?;
    checking.bytes += STREAM_HEAD + groups.len() as u64;
    // The entry table, whole (`stream_groups` checked its end is inside the
    // address space and the loader's reach).
    let mut table = vec![0u8; 2 * stream.entries as usize];
    checking.bytes += table.len() as u64;
    if !read(at + stream.entries_at(), &mut table) {
        return Err(Refused::Stream);
    }
    // The triangles, a buffer's worth at a time.
    let per_read = CHECK_READ / 4;
    let mut words = vec![0u8; 4 * per_read.min(stream.triangles as usize)];
    let mut first = 0u32;
    while first < stream.triangles {
        let n = ((stream.triangles - first) as usize).min(per_read);
        let chunk = &mut words[..4 * n];
        checking.bytes += chunk.len() as u64;
        if !read(at + stream.triangles_at() + 4 * u64::from(first), chunk) {
            return Err(Refused::Stream);
        }
        // Each triangle decoded by the reference itself, its reads served
        // from what was read (offsets from the stream's start: the groups,
        // this chunk of the triangles, the table; None anywhere else).
        let chunk: &[u8] = chunk;
        let chunk_at = stream.triangles_at() + 4 * u64::from(first);
        let entries_at = stream.entries_at();
        let served = |off: u64, len: usize| -> Option<u32> {
            let (bytes, from) = if off >= entries_at {
                (&table[..], off - entries_at)
            } else if off >= chunk_at {
                (chunk, off - chunk_at)
            } else {
                (&groups[..], off.checked_sub(STREAM_HEAD)?)
            };
            let from = usize::try_from(from).ok()?;
            let b = bytes.get(from..from.checked_add(len)?)?;
            Some(if len == 2 { u32::from(u16::from_le_bytes([b[0], b[1]])) } else { u32::from_le_bytes([b[0], b[1], b[2], b[3]]) })
        };
        for t in first..first + n as u32 {
            // (Any triangle the pass would write as vertex 0 alone, or one
            // whose reads were not served: the stream is not built.)
            let decoded = cluster_triangle(&stream, t, flip, vertex_count, served);
            if !decoded.is_some_and(|d| d.indices.is_ok()) {
                return Err(Refused::Stream);
            }
        }
        first += n as u32;
    }
    Ok(stream)
}

/// The plain indices at title address `at`, `bytes` (2 or 4) each, of
/// `triangles` triangles over `vertex_count` vertices, read through `read`
/// [`CHECK_READ`] bytes at a time and checked as the pass checks them:
/// Ok when every index is below the vertex count, [`Refused::Stream`] for
/// one that is not or for any that do not read. What DXR is handed past the
/// vertex count the pass writes as vertex 0, which would leave a hole the
/// title's structure has not until the verdict is read ([`stream_checked`]
/// says why that is not waited for).
pub(crate) fn plain_checked(at: u64, bytes: u32, triangles: u32, vertex_count: u32, mut read: impl FnMut(u64, &mut [u8]) -> bool) -> Result<(), Refused> {
    let size = match bytes {
        2 | 4 => bytes as usize,
        _ => return Err(Refused::IndexFormat),
    };
    let mut checking = Checking::now();
    let count = 3 * u64::from(triangles);
    let per_read = (CHECK_READ / size) as u64;
    let mut buffer = vec![0u8; size * per_read.min(count) as usize];
    let mut first = 0u64;
    while first < count {
        let n = (count - first).min(per_read) as usize;
        let chunk = &mut buffer[..size * n];
        let Some(from) = (size as u64).checked_mul(first).and_then(|off| at.checked_add(off)) else {
            return Err(Refused::Stream);
        };
        checking.bytes += chunk.len() as u64;
        if !read(from, chunk) {
            return Err(Refused::Stream);
        }
        // (Little-endian, as the copy the pass reads holds them.)
        let past = chunk.chunks_exact(size).any(|b| {
            let index = if size == 2 { u32::from(u16::from_le_bytes([b[0], b[1]])) } else { u32::from_le_bytes([b[0], b[1], b[2], b[3]]) };
            index >= vertex_count
        });
        if past {
            return Err(Refused::Stream);
        }
        first += n as u64;
    }
    Ok(())
}

/// Bytes of the cluster stream at title address `at` of a geometry of
/// `index_count` indices, its header read through `read` and checked as
/// [`stream_header`] checks it: what the decode pass reads of it. None for
/// one that does not read or check. (For the interposer's counts of where
/// a geometry's ranges lie.)
pub fn stream_len(at: u64, index_count: u32, read: impl FnMut(u64, &mut [u8]) -> bool) -> Option<u64> {
    stream_header(at, index_count, read).ok().map(|s| s.bytes())
}

/// The header of a geometry's quantized positions: 32 bytes before its
/// vertex 0.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Quantized {
    pub base: [f32; 3],
    pub order: u32,
    pub scale: [f32; 3],
}

impl Quantized {
    /// The header read off its 32 bytes (the last four are not read).
    pub(crate) fn of(head: &[u8; QUANTIZED_HEADER as usize]) -> Quantized {
        let f = |at: usize| f32::from_bits(dword(head, at));
        Quantized { base: [f(0), f(4), f(8)], order: dword(head, 12), scale: [f(16), f(20), f(24)] }
    }
}

/// The position of a quantized vertex whose two dwords are `d0` and `d1`,
/// as the title's build loader makes it: each coordinate's 24 or 16 bits as
/// a float (exact: no more than 24 bits), times the scale rounded, plus the
/// base rounded (two operations, never fused: Rust does not contract them),
/// then the axes in the header's order.
pub(crate) fn dequantized(q: &Quantized, d0: u32, d1: u32) -> [f32; 3] {
    let coded = [(d0 >> 8) as f32, (((d1 & 0xFFFF) << 8) | (d0 & 0xFF)) as f32, (d1 >> 16) as f32];
    let p: [f32; 3] = std::array::from_fn(|n| {
        // (The product rounded on its own, then the sum.)
        let scaled = coded[n] * q.scale[n];
        scaled + q.base[n]
    });
    match q.order {
        0 => [p[2], p[1], p[0]],
        1 => [p[1], p[2], p[0]],
        _ => p,
    }
}

/// What a cluster stream's triangle decodes to, or why the pass would write
/// it as vertex 0 alone ([`BAD_STREAM`], [`BAD_INDEX`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Decoded {
    /// The triangle's dword.
    pub word: u32,
    /// Its group, and its three entries of the group as written (before a flip).
    pub group: u32,
    pub locals: [u32; 3],
    /// Its vertex indices (the flip done), or the bits of what was wrong.
    pub indices: Result<[u32; 3], u32>,
}

/// Triangle `t` of the cluster stream `s` whose bytes, from its start, `read`
/// gives (byte offset and length, None past what it holds), with the
/// stride's flip, over `vertex_count` vertices: as the pass decodes it, read
/// by read. The reference the shader is written after; the missing trace
/// decodes the first triangle of a stream with it. None when `read` could
/// not give a dword the pass would have read.
pub(crate) fn cluster_triangle(s: &Stream, t: u32, flip: bool, vertex_count: u32, mut read: impl FnMut(u64, usize) -> Option<u32>) -> Option<Decoded> {
    let word = read(s.triangles_at() + 4 * u64::from(t), 4)?;
    let (locals, group) = locals(word);
    let mut decoded = Decoded { word, group, locals, indices: Err(BAD_STREAM) };
    // (A group the stream has not: nothing more is read.)
    if group >= s.groups {
        return Some(decoded);
    }
    let at = STREAM_HEAD + GROUP_BYTES * u64::from(group);
    let base = group_base(read(at, 4)?, read(at + 4, 4)?);
    let entries = locals.map(|l| base + l);
    // (An entry past the table: nothing of it is read.)
    if entries.iter().any(|&e| e >= s.entries) {
        return Some(decoded);
    }
    let mut indices = [0u32; 3];
    for (index, entry) in indices.iter_mut().zip(entries) {
        *index = read(s.entries_at() + 2 * u64::from(entry), 2)?;
    }
    if flip {
        indices.swap(0, 2);
    }
    decoded.indices = if indices.iter().any(|&i| i >= vertex_count) { Err(BAD_INDEX) } else { Ok(indices) };
    Some(decoded)
}

// ---------------------------------------------------------------------------
// The pass's job list
// ---------------------------------------------------------------------------

/// Dwords of one item of the pass's job list ([`Part::items`]).
pub(crate) const ITEM_WORDS: usize = 12;
/// Elements (triangles or vertices) one item takes at most: four a thread.
pub(crate) const CHUNK: u32 = 1024;
/// The item's modes: a cluster stream's indices, plain indices, quantized
/// positions.
pub(crate) const MODE_CLUSTERS: u32 = 0;
pub(crate) const MODE_PLAIN: u32 = 1;
pub(crate) const MODE_POSITIONS: u32 = 2;
/// A verdict cell's bits: an index past the vertex count was written as 0;
/// a triangle named a group the stream has not, or an entry past its table.
pub(crate) const BAD_INDEX: u32 = 1;
pub(crate) const BAD_STREAM: u32 = 2;

/// One part of a geometry the pass writes for DXR.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Part {
    /// A cluster stream's triangles as 32-bit indices, with the stride's flip.
    Clusters { stream: Stream, flip: bool, vertex_count: u32 },
    /// Plain 16- or 32-bit indices (`bytes` each) widened to 32 bits.
    Plain { bytes: u32, triangles: u32, vertex_count: u32 },
    /// Quantized positions as three floats each, read `stride` bytes apart
    /// from after their header.
    Positions { vertices: u32, stride: u32 },
}

impl Part {
    /// The elements it writes: triangles, or vertices.
    pub(crate) fn count(&self) -> u32 {
        match *self {
            Part::Clusters { stream, .. } => stream.triangles,
            Part::Plain { triangles, .. } => triangles,
            Part::Positions { vertices, .. } => vertices,
        }
    }

    /// Bytes it writes: three dwords an element.
    pub(crate) fn out_bytes(&self) -> u64 {
        12 * u64::from(self.count())
    }

    /// The title memory it reads, read from title address `at` (the
    /// stream's start, the first index, or the positions' header), as
    /// (address, bytes), every dword the pass loads inside it: a 16-bit
    /// index is read with the dword it lies in, so plain 16-bit indices'
    /// range begins and ends on a dword. None for a range past the end of
    /// the address space.
    pub(crate) fn read_range(&self, at: u64) -> Option<(u64, u64)> {
        let (start, end) = match *self {
            Part::Clusters { stream, .. } => (at, at.checked_add(stream.bytes())?),
            Part::Plain { bytes, triangles, .. } => (at, at.checked_add(u64::from(bytes) * 3 * u64::from(triangles))?),
            Part::Positions { vertices, stride } => {
                let last = u64::from(vertices.saturating_sub(1)) * u64::from(stride);
                (at, at.checked_add(QUANTIZED_HEADER + last + QUANTIZED_BYTES)?)
            }
        };
        let start = start & !3;
        let end = end.checked_next_multiple_of(4)?;
        Some((start, end - start))
    }

    /// Its items, a [`CHUNK`] of elements each: reading from byte `src` of
    /// the copy that holds its range (the stream's start, the first index,
    /// or the header), writing from byte `dst` of the decode ring's buffer,
    /// telling verdict cell `cell` of what was wrong. Laid out as the shader
    /// reads them:
    ///
    /// - dword 0: the mode, the flip in bit 8, a plain index's bytes from bit 16;
    /// - dwords 1-3: `src`, `dst`, `cell`;
    /// - dwords 4-7: the first element and the one past the last, the
    ///   vertex count (what an index is checked against), and the groups
    ///   (or the positions' stride);
    /// - dwords 8-9: a stream's entries and triangles; the rest zero.
    pub(crate) fn items(&self, src: u32, dst: u32, cell: u32) -> Vec<[u32; ITEM_WORDS]> {
        let (head, vertices, groups, entries, triangles) = match *self {
            Part::Clusters { stream, flip, vertex_count } => {
                (MODE_CLUSTERS | u32::from(flip) << 8, vertex_count, stream.groups, stream.entries, stream.triangles)
            }
            Part::Plain { bytes, vertex_count, .. } => (MODE_PLAIN | bytes << 16, vertex_count, 0, 0, 0),
            Part::Positions { vertices, stride } => (MODE_POSITIONS, vertices, stride, 0, 0),
        };
        let count = self.count();
        (0..count.div_ceil(CHUNK))
            .map(|n| {
                let first = n * CHUNK;
                let end = (first + CHUNK).min(count);
                [head, src, dst, cell, first, end, vertices, groups, entries, triangles, 0, 0]
            })
            .collect()
    }
}

/// What the pass does with `items` (every item reading `title`, the bytes
/// of the copy from its start), writing `decoded` (the ring's buffer from
/// its start) and adding to `verdicts` (a dword a cell), as the card does
/// it, read by read: the reference the shader is written after, and what
/// the test on the card checks it against. A read past `title` reads 0
/// (the card's would be a fault, which the planning rules out).
#[cfg(test)]
pub(crate) fn pass_reference(items: &[[u32; ITEM_WORDS]], title: &[u8], decoded: &mut [u8], verdicts: &mut [u32]) {
    // A dword of the copy, and a 16-bit value as the shader reads it (the
    // dword it lies in, then its half).
    let load = |at: u32| dword(title, (at & !3) as usize);
    let half = |at: u32| {
        let w = load(at);
        if at & 2 != 0 { w >> 16 } else { w & 0xFFFF }
    };
    let mut store = |at: u32, v: [u32; 3]| {
        for (n, w) in v.into_iter().enumerate() {
            let at = at as usize + 4 * n;
            decoded[at..at + 4].copy_from_slice(&w.to_le_bytes());
        }
    };
    for item in items {
        let (mode, flip, bytes) = (item[0] & 0xFF, (item[0] >> 8) & 1 != 0, item[0] >> 16);
        let (src, dst, cell) = (item[1], item[2], item[3] as usize);
        let (first, end, vertices, groups) = (item[4], item[5], item[6], item[7]);
        let (entries, triangles) = (item[8], item[9]);
        if mode == MODE_POSITIONS {
            let mut head = [0u8; QUANTIZED_HEADER as usize];
            for (n, b) in head.iter_mut().enumerate() {
                *b = title.get(src as usize + n).copied().unwrap_or(0);
            }
            let q = Quantized::of(&head);
            for v in first..end {
                let at = src + QUANTIZED_HEADER as u32 + v * groups;
                store(dst + 12 * v, dequantized(&q, load(at), load(at + 4)).map(f32::to_bits));
            }
            continue;
        }
        for t in first..end {
            let mut bad = 0;
            let mut i = [0u32; 3];
            if mode == MODE_CLUSTERS {
                let s = Stream { groups, triangles, entries };
                let read = |at: u64, len: usize| Some(if len == 2 { half(src + at as u32) } else { load(src + at as u32) });
                match cluster_triangle(&s, t, flip, u32::MAX, read).map(|d| d.indices) {
                    Some(Ok(got)) => i = got,
                    _ => bad = BAD_STREAM,
                }
            } else if bytes == 4 {
                i = std::array::from_fn(|n| load(src + 12 * t + 4 * n as u32));
            } else {
                i = std::array::from_fn(|n| half(src + 6 * t + 2 * n as u32));
            }
            if bad == 0 && i.iter().any(|&x| x >= vertices) {
                bad = BAD_INDEX;
            }
            if bad != 0 {
                i = [0; 3];
                verdicts[cell] |= bad;
            }
            store(dst + 12 * t, i);
        }
    }
}

// ---------------------------------------------------------------------------
// Counts
// ---------------------------------------------------------------------------

/// Since the last line: geometry parts the pass was recorded for (cluster
/// streams, plain indices, quantized positions) and the bytes it wrote,
/// bottom levels let go for what their verdict said, parts not decoded
/// for room (no ring room, no verdict cell, no room for the job list), and
/// bottom levels held back until their verdict is read, at an address the
/// pass found wrong before ([`Marks`]); and the bytes of indices the CPU
/// read to check them at the builder's call, with the time that took
/// ([`stream_checked`], [`plain_checked`], on the title's threads); and the
/// geometries whose check an update kept instead ([`KEPT`]) and the updates
/// whose size answer it kept ([`KEPT_SIZES`]), `VICTORY_RT_UNCHANGED_UPDATES`.
static COUNTED: [AtomicU64; 11] = [const { AtomicU64::new(0) }; 11];
pub(crate) const CLUSTERS: usize = 0;
pub(crate) const PLAIN: usize = 1;
pub(crate) const POSITIONS: usize = 2;
pub(crate) const BYTES: usize = 3;
pub(crate) const FLAGGED: usize = 4;
pub(crate) const NO_ROOM: usize = 5;
pub(crate) const HELD: usize = 6;
pub(crate) const CHECKED: usize = 7;
pub(crate) const CHECK_NANOS: usize = 8;
pub(crate) const KEPT: usize = 9;
pub(crate) const KEPT_SIZES: usize = 10;

/// `n` more of count `what`.
pub(crate) fn count(what: usize, n: u64) {
    if n != 0
        && let Some(sum) = COUNTED.get(what)
    {
        sum.fetch_add(n, Relaxed);
    }
}

/// The pass's part of the hardware's clause over `frames`, a frame each,
/// and the counts back to zero.
pub(crate) fn said(frames: f64) -> String {
    let frames = frames.max(1.0);
    let [clusters, plain, positions, bytes, flagged, room, held, checked, nanos, kept, kept_sizes] = std::array::from_fn(|n| COUNTED[n].swap(0, Relaxed) as f64 / frames);
    format!(
        "decoded a frame: streams {clusters:.1}, plain indices {plain:.1}, positions {positions:.1} ({:.2} MiB), checked on the CPU {:.2} MiB in {:.2} ms, \
         let go by the card's verdict {flagged:.1}, held for it {held:.1}, no room {room:.1}, kept checks {kept:.1}, kept size answers {kept_sizes:.1}",
        bytes / f64::from(1u32 << 20),
        checked / f64::from(1u32 << 20),
        nanos / 1e6,
    )
}

// ---------------------------------------------------------------------------
// The title's addresses the pass found wrong
// ---------------------------------------------------------------------------

/// Marks kept at most: a mark is gone again at the first clean verdict of a
/// later build there, so only addresses the title stopped building at stay;
/// past this many the one marked longest ago is forgotten.
pub(crate) const MARKS_MOST: usize = 4096;

/// The title's addresses whose bottom level of ours the pass found wrong
/// (a verdict cell that said anything), each with the frame of the build
/// it found so, until a verdict of a later build there comes back clean.
///
/// What a mark does: every build of ours at that address that the pass
/// decodes is held back from the top levels until its own verdict has been
/// read ([`Cell::held`], [`super::HOLD`] frames and one on), so a stream that
/// goes wrong on the card at every build (bytes that change after the
/// builder's call, which the CPU's check at the call cannot see) is never
/// walked with the holes the pass leaves: its top levels get the veto. One
/// held back whose verdict says something is let go before it is ever
/// named; one whose verdict is clean takes the mark away.
#[derive(Default, Debug)]
pub(crate) struct Marks {
    at: Option<std::collections::HashMap<u64, u64>>,
}

impl Marks {
    /// No address marked (const, for the device side's static).
    pub(crate) const fn new() -> Marks {
        Marks { at: None }
    }

    /// Whether a build at `dest` is held back until its verdict is read.
    pub(crate) fn held(&self, dest: u64) -> bool {
        self.at.as_ref().is_some_and(|at| at.contains_key(&dest))
    }

    /// A verdict of the build at `dest` in `frame`: `bad` marks the address
    /// (as of the latest such build), a clean one of a build later than the
    /// mark's takes the mark away. (A clean verdict of an older build says
    /// nothing of the one marked: verdicts are read region by region, not in
    /// frame order.)
    pub(crate) fn told(&mut self, dest: u64, frame: u64, bad: bool) {
        if dest == 0 {
            return;
        }
        if !bad {
            if let Some(at) = self.at.as_mut()
                && at.get(&dest).is_some_and(|&marked| frame > marked)
            {
                at.remove(&dest);
            }
            return;
        }
        let at = self.at.get_or_insert_with(std::collections::HashMap::new);
        // (Bounded: the oldest mark goes to make room for a new address.)
        if at.len() >= MARKS_MOST
            && !at.contains_key(&dest)
            && let Some(oldest) = at.iter().min_by_key(|&(_, &f)| f).map(|(&a, _)| a)
        {
            at.remove(&oldest);
        }
        let marked = at.entry(dest).or_insert(frame);
        *marked = (*marked).max(frame);
    }

    /// How many addresses are marked.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.at.as_ref().map_or(0, |at| at.len())
    }
}

/// A verdict cell handed out for a bottom level of ours (the device side's
/// `cell`): its index (a dword of the cells' buffer), and whether the build
/// is to be held back from the top levels until its verdict is read
/// ([`Marks`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Cell {
    pub index: u32,
    pub held: bool,
}

/// One run of the pass's items as it is dispatched (the device side's
/// `recorded`): the items `first` up to `end` of the job list counted from
/// card address `jobs` (in the buffer `jobs_buffer` names, any key unique
/// to it), written into the decode ring's buffer at card address `ring`,
/// read from the copy's buffer at card address `copy`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Run {
    pub jobs: u64,
    pub jobs_buffer: usize,
    pub ring: u64,
    pub copy: u64,
    pub first: u32,
    pub end: u32,
}

/// `runs` (in the order they are recorded) with each run that goes on where
/// the one before it ends taken into it: the same job list buffer, its items
/// right after that run's, the same ring and the same copy. One bottom
/// level's runs are by copy, and the job lists of the bottom levels a call
/// places are side by side in the instance ring, so a list's many one-item
/// bottom levels over one title buffer become one dispatch. A merged run
/// stays one the pass can count: its last item's byte offset fits 32 bits.
/// Empty runs are left out.
pub(crate) fn merged(runs: impl IntoIterator<Item = Run>) -> Vec<Run> {
    let item = (ITEM_WORDS * 4) as u64;
    let mut out: Vec<Run> = Vec::new();
    for run in runs {
        // (Nothing to dispatch.)
        if run.first >= run.end {
            continue;
        }
        if let Some(last) = out.last_mut()
            && last.jobs_buffer == run.jobs_buffer
            && last.ring == run.ring
            && last.copy == run.copy
        {
            // Where the run's items start, and where the last run's end, as
            // card addresses (a run that goes back, or past 64 bits, is not
            // one that goes on).
            let starts = run.jobs.checked_add(u64::from(run.first) * item);
            let ends = last.jobs.checked_add(u64::from(last.end) * item);
            let grown = u64::from(last.end) + u64::from(run.end - run.first);
            // (The pass multiplies an item's index by its bytes in 32 bits.)
            if starts.is_some() && starts == ends && grown * item <= u64::from(u32::MAX) {
                last.end = grown as u32;
                continue;
            }
        }
        out.push(run);
    }
    out
}

// ---------------------------------------------------------------------------
// The device side
// ---------------------------------------------------------------------------

#[cfg(windows)]
pub(crate) use card::*;

/// The pass's pipeline, its verdict cells and the recording of the pass
/// into the title's lists. The decode ring itself is the structures'
/// (`crate::rt`'s `card`, made with the scratch ring on the same worker).
///
/// Threads: [`compiled`] runs on the structures' worker; cells are taken on
/// the title's recording threads while a bottom level is placed, under a
/// lock a ring region of their own (taken alone); verdicts are read there
/// too, at the start of each builder call; the pass is recorded where the
/// list's calls are translated.
#[cfg(windows)]
mod card {
    use std::sync::{Arc, Mutex, OnceLock};
    use std::sync::atomic::{Ordering::SeqCst, fence};

    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    use windows::Win32::Graphics::Direct3D::ID3DBlob;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::core::{Interface, s};

    use super::super::{HOLD, RING};
    use super::{BAD_INDEX, BAD_STREAM, Cell, ITEM_WORDS, MODE_CLUSTERS, MODE_PLAIN, MODE_POSITIONS, Marks, NO_ROOM, QUANTIZED_HEADER, Run, count, merged};
    use crate::shadow::Shadow;

    /// The pass's source: [`BODY`] after the constants it shares with the
    /// job list's planning.
    pub(crate) fn source() -> String {
        format!(
            "static const uint ITEM_BYTES = {}u;\nstatic const uint MODE_CLUSTERS = {MODE_CLUSTERS}u;\nstatic const uint MODE_PLAIN = {MODE_PLAIN}u;\n\
             static const uint MODE_POSITIONS = {MODE_POSITIONS}u;\nstatic const uint BAD_INDEX = {BAD_INDEX}u;\nstatic const uint BAD_STREAM = {BAD_STREAM}u;\n\
             static const uint HEADER = {QUANTIZED_HEADER}u;\n{BODY}",
            ITEM_WORDS * 4,
        )
    }

    /// The pass ([`super`]'s module comment): an item a group, its 256
    /// threads an element each in turn. Every read is of the copy the
    /// dispatch is bound to, at an offset the item's own counts keep inside
    /// the range planned for it; every index written is below the item's
    /// vertex count.
    const BODY: &str = r#"
#define RS "RootConstants(num32BitConstants=2, b0), SRV(t0), UAV(u0), SRV(t1), UAV(u1)"
cbuffer Step : register(b0) {
    // The items of this dispatch: group x takes item first + x, below end.
    uint first;
    uint end;
};
// The job list, in this frame's region of the instance ring.
ByteAddressBuffer jobs : register(t0);
// This frame's region of the decode ring, from its buffer's start.
RWByteAddressBuffer decoded : register(u0);
// The copy of title memory the dispatch's items read: only read, so a
// shader resource, the state our builds read the same copies in (a copy
// holds a whole title buffer, vertices built from as they lie among them).
ByteAddressBuffer title : register(t1);
// The verdict cells, a dword a bottom level.
RWByteAddressBuffer verdicts : register(u1);

// The 16-bit value at byte `at` of the copy, read as the title's loader
// reads it: the dword it lies in, then its half.
uint half16(uint at) {
    uint w = title.Load(at & ~3u);
    return (at & 2u) != 0 ? (w >> 16) : (w & 0xFFFFu);
}

[RootSignature(RS)]
[numthreads(256, 1, 1)]
void main(uint3 group : SV_GroupID, uint gi : SV_GroupIndex) {
    uint item = first + group.x;
    if (item >= end) {
        return;
    }
    // The mode and its flags; where it reads, writes and tells; its
    // elements, the vertex count and the groups (or stride); a stream's
    // entries and triangles.
    uint4 a = jobs.Load4(item * ITEM_BYTES);
    uint4 b = jobs.Load4(item * ITEM_BYTES + 16);
    uint4 c = jobs.Load4(item * ITEM_BYTES + 32);
    uint mode = a.x & 0xFFu;
    bool flip = ((a.x >> 8) & 1u) != 0;
    uint bytes = a.x >> 16;
    uint src = a.y;
    uint dst = a.z;
    uint cell = a.w;
    uint vertices = b.z;
    if (mode == MODE_POSITIONS) {
        // The header: the base, the axes' order, the scale.
        uint stride = b.w;
        float3 base = asfloat(title.Load3(src));
        uint order = title.Load(src + 12);
        float3 scale = asfloat(title.Load3(src + 16));
        for (uint v = b.x + gi; v < b.y; v += 256) {
            uint2 d = title.Load2(src + HEADER + v * stride);
            // x the top 24 bits of d0; y the low 16 of d1 over the low 8 of
            // d0; z the top 16 of d1 (each exact as a float).
            float3 q = float3((float)(d.x >> 8), (float)(((d.y & 0xFFFFu) << 8) | (d.x & 0xFFu)), (float)(d.y >> 16));
            // The product rounded, then the sum: never one fused operation,
            // as the title's build loader has them.
            precise float3 scaled = q * scale;
            precise float3 p = scaled + base;
            float3 o = p;
            if (order == 0) {
                o = p.zyx;
            } else if (order == 1) {
                o = p.yzx;
            }
            decoded.Store3(dst + 12 * v, asuint(o));
        }
        return;
    }
    uint groups = b.w;
    uint entries = c.x;
    uint triangles = c.y;
    for (uint t = b.x + gi; t < b.y; t += 256) {
        uint3 i = uint3(0, 0, 0);
        uint bad = 0;
        if (mode == MODE_CLUSTERS) {
            // The triangle's dword: three 7-bit entries, the group above.
            uint tris = src + 12 + 16 * groups;
            uint word = title.Load(tris + 4 * t);
            uint g = word >> 21;
            if (g >= groups) {
                bad = BAD_STREAM;
            } else {
                // Its group's first entry: dword 1's low 16 bits, dword 0's
                // bit 14 as bit 16.
                uint2 head = title.Load2(src + 12 + 16 * g);
                uint base = (head.y & 0xFFFFu) | ((head.x << 2) & 0x10000u);
                uint3 e = base + uint3(word & 0x7Fu, (word >> 7) & 0x7Fu, (word >> 14) & 0x7Fu);
                if (e.x >= entries || e.y >= entries || e.z >= entries) {
                    bad = BAD_STREAM;
                } else {
                    uint at = tris + 4 * triangles;
                    i = uint3(half16(at + 2 * e.x), half16(at + 2 * e.y), half16(at + 2 * e.z));
                    if (flip) {
                        i = i.zyx;
                    }
                }
            }
        } else if (bytes == 4) {
            i = title.Load3(src + 12 * t);
        } else {
            uint at = src + 6 * t;
            i = uint3(half16(at), half16(at + 2), half16(at + 4));
        }
        // No index past the geometry's vertices reaches the build.
        if (bad == 0 && (i.x >= vertices || i.y >= vertices || i.z >= vertices)) {
            bad = BAD_INDEX;
        }
        if (bad != 0) {
            i = uint3(0, 0, 0);
            uint was;
            verdicts.InterlockedOr(cell * 4, bad, was);
        }
        decoded.Store3(dst + 12 * t, i);
    }
}
"#;

    /// The pass compiled from [`source`] (its root signature inside it):
    /// the root signature and the pipeline.
    pub(crate) fn compiled(device: &ID3D12Device) -> Result<(ID3D12RootSignature, ID3D12PipelineState), String> {
        let source = source();
        let mut code: Option<ID3DBlob> = None;
        let mut errors: Option<ID3DBlob> = None;
        // SAFETY: the source and names live through the call; out pointers ours.
        let made = unsafe {
            D3DCompile(source.as_ptr().cast(), source.len(), s!("decode"), None, None, s!("main"), s!("cs_5_1"), 0, 0, &mut code, Some(&mut errors))
        };
        if let Err(e) = made {
            let said = errors.map_or_else(String::new, |errors| {
                // SAFETY: the blob's own bytes.
                let text = unsafe { std::slice::from_raw_parts(errors.GetBufferPointer().cast::<u8>(), errors.GetBufferSize()) };
                String::from_utf8_lossy(text).into_owned()
            });
            return Err(format!("the pass that decodes the title's geometry does not compile ({e}): {said}"));
        }
        let code = code.ok_or("the pass that decodes the title's geometry compiled to nothing")?;
        // SAFETY: the blob's own bytes, alive for the calls; the root
        // signature is inside the shader.
        unsafe {
            let bytes = std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize());
            let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes).map_err(|e| format!("the decode pass's root signature is not made ({e})"))?;
            let pso: ID3D12PipelineState = device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() },
                    ..Default::default()
                })
                .map_err(|e| format!("the decode pass's pipeline is not made ({e})"))?;
            Ok((root, pso))
        }
    }

    // -- the verdict cells -------------------------------------------------

    /// Cells a region has: a bottom level decoded a cell, in a frame (run F
    /// built some 360 geometries a frame; a world's first frames unpack
    /// statics in bursts of hundreds of bottom levels).
    pub(crate) const CELLS: usize = 4096;
    /// Bytes of all the cells: a region a frame of the ring.
    const VERDICT_BYTES: u64 = (RING * CELLS * 4) as u64;

    /// The cells the pass tells, in the card's own memory the CPU maps where
    /// the system offers it, else in PC memory the card writes (as the
    /// top levels' verdicts are). Held for the run, so no list need keep
    /// it; zeroed once, before anything is bound to it, and each cell again
    /// once its verdict was taken.
    struct VerdictMemory {
        _buffer: ID3D12Resource,
        /// The mapping, as an address (read and written with volatile
        /// accesses only).
        data: usize,
        va: u64,
    }

    static VERDICTS: OnceLock<Option<VerdictMemory>> = OnceLock::new();

    /// [`VERDICTS`], made on the first bottom level decoded (on its title
    /// thread). None when it cannot be made: kept, and nothing is decoded
    /// then (every geometry that needs it is refused for room).
    fn verdict_memory() -> Option<&'static VerdictMemory> {
        if let Some(made) = VERDICTS.get() {
            return made.as_ref();
        }
        // (No host yet is asked again by the next build; only a failed
        // creation is kept.)
        let host = crate::host::host()?;
        VERDICTS
            .get_or_init(|| {
                let made = host.mapped_card_buffer(VERDICT_BYTES, true).or_else(|| host.shared_buffer_now(VERDICT_BYTES));
                let Some((buffer, data)) = made.filter(|(_, data)| !data.is_null()) else {
                    tracing::warn!("host ray tracing: no memory for the decode pass's verdicts; geometry that needs decoding is refused for room");
                    return None;
                };
                crate::host::name(&buffer, || "ray tracing decode verdicts".into());
                // SAFETY: `VERDICT_BYTES` mapped bytes of ours, written before
                // anything is bound to the buffer.
                unsafe { data.write_bytes(0, VERDICT_BYTES as usize) };
                // SAFETY: a live buffer.
                let va = unsafe { buffer.GetGPUVirtualAddress() };
                if va == 0 {
                    tracing::warn!("host ray tracing: the decode pass's verdicts have no card address; geometry that needs decoding is refused for room");
                    return None;
                }
                Some(VerdictMemory { _buffer: buffer, data: data as usize, va })
            })
            .as_ref()
    }

    /// The card address of the verdict cells, once they are made.
    pub(crate) fn verdicts_va() -> Option<u64> {
        VERDICTS.get().and_then(|m| m.as_ref()).map(|m| m.va)
    }

    /// A bottom level of ours the pass told of, by its verdict: the title's
    /// address and the frame its build was recorded in (what the build's
    /// structure carries as its `Entry::decoded`, wherever it goes), and
    /// the bits.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) struct Flagged {
        pub dest: u64,
        pub frame: u64,
        pub bits: u32,
    }

    /// What a region of cells holds: the frame its cells were handed out in,
    /// and each cell's bottom level by the title's address and the frame
    /// its build was in (the builder call's own, which a thread a frame
    /// behind may have read before the frame moved on).
    static REGIONS: [Mutex<(u64, Vec<(u64, u64)>)>; RING] = [const { Mutex::new((0, Vec::new())) }; RING];

    /// Verdicts read that said something, waiting for the mirror to let go
    /// of their bottom levels ([`flagged`]).
    static TOLD: Mutex<Vec<Flagged>> = Mutex::new(Vec::new());

    /// The addresses the pass found wrong ([`Marks`]): told by every verdict
    /// read, asked by every cell handed out. (Taken with a region's lock
    /// held, never the other way round.)
    static MARKS: Mutex<Marks> = Mutex::new(Marks::new());

    /// Reads and zeroes the cells of region `region` (of `memory`), whose
    /// lists have run, noting each that said something in [`TOLD`], and
    /// telling [`MARKS`] of every one (a clean verdict takes a mark away).
    fn drain(region: usize, cells: &mut (u64, Vec<(u64, u64)>), memory: &VerdictMemory) {
        if cells.1.is_empty() {
            return;
        }
        let words = memory.data as *mut u32;
        let mut told = Vec::new();
        {
            let mut marks = MARKS.lock().unwrap_or_else(|e| e.into_inner());
            for (n, &(dest, frame)) in cells.1.iter().enumerate() {
                let at = region * CELLS + n;
                // SAFETY: cell n of this region, inside the mapping (n < CELLS),
                // which the card writes whole dwords of.
                let bits = unsafe { words.add(at).read_volatile() };
                marks.told(dest, frame, bits != 0);
                if bits != 0 {
                    told.push(Flagged { dest, frame, bits });
                    // SAFETY: as above.
                    unsafe { words.add(at).write_volatile(0) };
                }
            }
        }
        // (Drained to the card before the cells are handed out again.)
        fence(SeqCst);
        cells.1.clear();
        if !told.is_empty() {
            TOLD.lock().unwrap_or_else(|e| e.into_inner()).extend(told);
        }
    }

    /// Whether the pass found a build at the title's `dest` wrong and no
    /// later clean verdict has taken the mark away: the next build there
    /// gets a verdict cell that is held ([`Cell::held`]). Read ahead of
    /// planning, by what keeps a check of the indices rather than read them
    /// again: an address under suspicion is always checked.
    pub(crate) fn marked(dest: u64) -> bool {
        MARKS.lock().unwrap_or_else(|e| e.into_inner()).held(dest)
    }

    /// A verdict cell for the bottom level of ours at the title's `dest`
    /// whose build is in `frame` (the builder call's, read once for the
    /// whole build, so the cell's frame is the one its structure is noted
    /// with): its index and whether the build is held back ([`Cell`]), None
    /// past the region's cells or without the memory (counted as no room).
    /// A region used again in a new frame first has its cells' verdicts
    /// read: its lists have run by now, [`HOLD`] frames on.
    pub(crate) fn cell(dest: u64, frame: u64) -> Option<Cell> {
        let Some(memory) = verdict_memory() else {
            count(NO_ROOM, 1);
            return None;
        };
        let region = (frame % HOLD) as usize;
        let mut cells = REGIONS[region].lock().unwrap_or_else(|e| e.into_inner());
        // (A thread a frame behind adds to the region's frame: only a later
        // frame takes what the cells of the one before it say.)
        if frame > cells.0 {
            drain(region, &mut cells, memory);
            cells.0 = frame;
        }
        if cells.1.len() >= CELLS {
            count(NO_ROOM, 1);
            return None;
        }
        cells.1.push((dest, frame));
        let index = (region * CELLS + cells.1.len() - 1) as u32;
        // (After the drain above, so a clean verdict read just now counts.)
        let held = MARKS.lock().unwrap_or_else(|e| e.into_inner()).held(dest);
        Some(Cell { index, held })
    }

    /// Every verdict that said something since the last ask: those of the
    /// regions whose frame is [`HOLD`] or more behind (their lists have run)
    /// read now, with those read when a region was used again.
    pub(crate) fn flagged() -> Vec<Flagged> {
        if let Some(memory) = VERDICTS.get().and_then(|m| m.as_ref()) {
            let now = crate::frame::current();
            for (region, cells) in REGIONS.iter().enumerate() {
                let mut cells = cells.lock().unwrap_or_else(|e| e.into_inner());
                if cells.0.saturating_add(HOLD) <= now {
                    drain(region, &mut cells, memory);
                }
            }
        }
        std::mem::take(&mut *TOLD.lock().unwrap_or_else(|e| e.into_inner()))
    }

    // -- one bottom level's pass -------------------------------------------

    /// The pass of one bottom level, recorded before its build: its job
    /// list (card address, and the instance ring's buffer it lies in), the
    /// decode ring's buffer it writes (and its card address), and its runs
    /// of items, each over one copy of title memory (the copy, its buffer's
    /// card address, the first item and the one past the last).
    pub(crate) struct Job {
        pub jobs: u64,
        pub jobs_buffer: ID3D12Resource,
        pub ring: ID3D12Resource,
        pub ring_va: u64,
        pub runs: Vec<(Arc<Shadow>, u64, u32, u32)>,
        /// Its parts by kind ([`super::CLUSTERS`], [`super::PLAIN`],
        /// [`super::POSITIONS`]) and the bytes they write, counted when
        /// the pass is recorded.
        pub parts: [u64; 4],
    }

    /// Records the passes of `jobs` at this place of `list` (after the
    /// barrier that orders our builds after the title's work, before the
    /// builds): our root signature, pipeline and the verdict cells at
    /// `verdicts` set once for them all, then their runs of items ([`Run`])
    /// with those that go on from the one before taken into it
    /// ([`merged`]), a dispatch a run. Counts the parts recorded.
    ///
    /// # Safety
    ///
    /// `list` is being recorded; every buffer each job names lives until the
    /// list has run (the caller keeps them), the copies able to be read as a
    /// shader resource, the rings able to take unordered access.
    pub(crate) unsafe fn recorded(list: &ID3D12GraphicsCommandList, pass: (&ID3D12RootSignature, &ID3D12PipelineState), verdicts: u64, jobs: &[&Job]) {
        // Every job's runs, in the jobs' order and each job's own.
        let runs = merged(jobs.iter().flat_map(|job| {
            // (The instance ring's buffer, by its interface pointer: the key
            // that says two job lists lie in the same buffer.)
            let jobs_buffer = job.jobs_buffer.as_raw() as usize;
            job.runs.iter().map(move |(_, copy, first, end)| Run {
                jobs: job.jobs,
                jobs_buffer,
                ring: job.ring_va,
                copy: *copy,
                first: *first,
                end: *end,
            })
        }));
        // SAFETY: as the caller says.
        unsafe { dispatched(list, pass, verdicts, &runs) };
        for job in jobs {
            for (what, &n) in job.parts.iter().enumerate() {
                count(what, n);
            }
        }
    }

    /// Records the pass over `runs` into `list` ([`Run`]; at most
    /// [`GROUPS`] items a dispatch): `pass` set as the list's compute root
    /// signature and pipeline and the cells at `verdicts` bound once, then
    /// each run's job list, ring and copy bound only where they differ from
    /// the run's before it. No barrier: the caller's orders the pass after
    /// the title's work and the builds after it.
    ///
    /// # Safety
    ///
    /// `list` is being recorded; every address names memory that lives until
    /// the list has run: the job lists and copies readable as a shader
    /// resource, the rings and the cells able to take unordered access.
    pub(crate) unsafe fn dispatched(list: &ID3D12GraphicsCommandList, (root, pso): (&ID3D12RootSignature, &ID3D12PipelineState), verdicts: u64, runs: &[Run]) {
        if runs.is_empty() {
            return;
        }
        // SAFETY: as the caller says.
        unsafe {
            list.SetComputeRootSignature(root);
            list.SetPipelineState(pso);
            list.SetComputeRootUnorderedAccessView(4, verdicts);
            // What is bound now (nothing yet): the job list, the ring, the copy.
            let mut bound: Option<(u64, u64, u64)> = None;
            for run in runs.iter().filter(|r| r.first < r.end) {
                let (jobs, ring, copy) = bound.map_or((None, None, None), |(j, r, c)| (Some(j), Some(r), Some(c)));
                if jobs != Some(run.jobs) {
                    list.SetComputeRootShaderResourceView(1, run.jobs);
                }
                if ring != Some(run.ring) {
                    list.SetComputeRootUnorderedAccessView(2, run.ring);
                }
                if copy != Some(run.copy) {
                    list.SetComputeRootShaderResourceView(3, run.copy);
                }
                bound = Some((run.jobs, run.ring, run.copy));
                // The run's items, at most GROUPS a dispatch.
                let mut from = run.first;
                while from < run.end {
                    let to = run.end.min(from.saturating_add(GROUPS));
                    list.SetComputeRoot32BitConstants(0, 2, [from, to].as_ptr().cast(), 0);
                    list.Dispatch(to - from, 1, 1);
                    from = to;
                }
            }
        }
    }

    /// Groups one dispatch takes at most (Direct3D's most in x).
    const GROUPS: u32 = 65_535;

    /// (The items' size, as the shader reads them.)
    const _: () = assert!(ITEM_WORDS * 4 == 48);

    #[cfg(test)]
    mod tests {
        use super::*;

        /// `marked` reads the marks the verdicts told: a bad verdict marks
        /// the address (what makes a kept check give way to the full one),
        /// a later clean one takes it away. (An address of this test's own:
        /// the marks are shared with the pass.)
        #[test]
        fn a_marked_address_is_asked_for_by_marked() {
            let dest = 0x7E57_0000_0000_1000u64;
            assert!(!marked(dest));
            MARKS.lock().unwrap_or_else(|e| e.into_inner()).told(dest, 40, true);
            assert!(marked(dest));
            MARKS.lock().unwrap_or_else(|e| e.into_inner()).told(dest, 41, false);
            assert!(!marked(dest));
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A cluster stream built by our own encoder: `groups` the first entry
    /// of each group (put as the title's do, bit 16 in dword 0's bit 14),
    /// `triangles` each as (group, three entries of it), `entries` the
    /// table's vertex indices. Its header's dword 0 has bit 31 set, as every
    /// one seen had.
    pub(crate) fn stream(groups: &[u32], triangles: &[(u32, [u32; 3])], entries: &[u16]) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut put = |w: u32| bytes.extend_from_slice(&w.to_le_bytes());
        put(0x8000_0000 | groups.len() as u32);
        put(triangles.len() as u32);
        put(entries.len() as u32);
        for &base in groups {
            // (Dword 0 carries the base's bit 16 at bit 14, among bits the
            // loader does not read; dwords 2 and 3 are not read either.)
            put(0x00AB_0000 | ((base >> 16) & 1) << 14 | 0x0123);
            put(0x0077_0000 | (base & 0xFFFF));
            put(0x007F_F7FF);
            put(0x0000_0802);
        }
        for &(group, [a, b, c]) in triangles {
            put(group << 21 | c << 14 | b << 7 | a);
        }
        for &e in entries {
            bytes.extend_from_slice(&e.to_le_bytes());
        }
        bytes
    }

    /// A reader of `bytes` laid at title address `at` (false past them).
    pub(crate) fn memory(at: u64, bytes: &[u8]) -> impl FnMut(u64, &mut [u8]) -> bool + '_ {
        move |from, into| {
            let Some(off) = from.checked_sub(at).map(|o| o as usize) else { return false };
            match bytes.get(off..off + into.len()) {
                Some(src) => {
                    into.copy_from_slice(src);
                    true
                }
                None => false,
            }
        }
    }

    /// Triangle `t` of `bytes` (a whole stream) as the reference decodes it.
    fn triangle(bytes: &[u8], s: &Stream, t: u32, flip: bool, vertices: u32) -> Decoded {
        let read = |at: u64, len: usize| {
            let at = at as usize;
            let b = bytes.get(at..at + len)?;
            Some(if len == 2 { u32::from(u16::from_le_bytes([b[0], b[1]])) } else { u32::from_le_bytes([b[0], b[1], b[2], b[3]]) })
        };
        cluster_triangle(s, t, flip, vertices, read).unwrap()
    }

    /// The stride's bits as the loaders read them: 15 of stride, the flip
    /// above, nothing from bit 16 on.
    #[test]
    fn a_stride_is_its_low_15_bits_and_the_flip() {
        assert_eq!((0x8008 & STRIDE_BITS, 0x8008 & STRIDE_FLIP != 0), (8, true));
        assert_eq!((0x0003_000C & STRIDE_BITS, 0x0003_000C & STRIDE_FLIP != 0), (12, false));
        assert_eq!(STRIDE_BITS | STRIDE_FLIP, 0xFFFF);
    }

    /// Two groups, the second's first entry past 16 bits: each triangle's
    /// entries are its group's from that first one, the flip swaps the first
    /// and third vertex, and local entries reach 127.
    #[test]
    fn a_streams_triangles_are_their_groups_entries() {
        // 65,541 entries: the second group begins at 65,536 + 5, so its
        // first entry has bit 16 (dword 0's bit 14).
        let base = 0x1_0005u32;
        let entries: Vec<u16> = (0..base + 128).map(|e| (e % 7000) as u16 + 3).collect();
        let tris = [(0, [0, 1, 2]), (0, [2, 127, 0]), (1, [4, 2, 1]), (1, [127, 0, 64])];
        let bytes = stream(&[0, base], &tris, &entries);
        let s = stream_header(0x4000, 12, memory(0x4000, &bytes)).unwrap();
        assert_eq!(s, Stream { groups: 2, triangles: 4, entries: base + 128 });
        assert_eq!(s.bytes(), bytes.len() as u64);
        // Each triangle as it was put, its vertices the entries' indices.
        let index = |e: u32| u32::from(entries[e as usize]);
        for (t, &(group, l)) in tris.iter().enumerate() {
            let first = if group == 0 { 0 } else { base };
            let want = l.map(|l| index(first + l));
            let got = triangle(&bytes, &s, t as u32, false, 1 << 20);
            assert_eq!((got.group, got.locals, got.indices), (group, l, Ok(want)), "triangle {t}");
            // Flipped: the first and third swapped.
            let flipped = triangle(&bytes, &s, t as u32, true, 1 << 20);
            assert_eq!(flipped.indices, Ok([want[2], want[1], want[0]]), "triangle {t} flipped");
        }
        // A group's base from its two dwords.
        assert_eq!(group_base(1 << 14, 5), 0x1_0005);
        assert_eq!(group_base(0xFFFF_BFFF, 0xFFFF_0009), 9);
        assert_eq!(locals(0x8080), ([0, 1, 2], 0));
        assert_eq!(locals(2 << 21 | 127 << 14 | 3), ([3, 0, 127], 2));
    }

    /// What the pass writes as vertex 0 alone, and says: a group the stream
    /// has not, an entry past the table (the stream's), an index past the
    /// vertices (the index's).
    #[test]
    fn a_triangle_past_the_stream_or_the_vertices_is_said() {
        let entries: Vec<u16> = (0..10).collect();
        let bytes = stream(&[0], &[(0, [0, 1, 9]), (3, [0, 1, 2]), (0, [8, 9, 10])], &entries);
        let s = Stream { groups: 1, triangles: 3, entries: 10 };
        assert_eq!(triangle(&bytes, &s, 0, false, 10).indices, Ok([0, 1, 9]));
        assert_eq!(triangle(&bytes, &s, 0, false, 9).indices, Err(BAD_INDEX));
        assert_eq!(triangle(&bytes, &s, 1, false, 10).indices, Err(BAD_STREAM));
        assert_eq!(triangle(&bytes, &s, 2, false, 10).indices, Err(BAD_STREAM));
    }

    /// The header is checked before anything past it is trusted: the
    /// groups, the triangles against the index count, the entries against
    /// the groups, the end; an unreadable or misplaced one is refused.
    #[test]
    fn a_streams_header_is_checked() {
        let entries: Vec<u16> = (0..104).collect();
        let tris: Vec<(u32, [u32; 3])> = (0..90).map(|t| (0, [t % 100, (t + 1) % 100, (t + 2) % 100])).collect();
        let good = stream(&[0], &tris, &entries);
        assert_eq!(stream_header(0x100, 270, memory(0x100, &good)), Ok(Stream { groups: 1, triangles: 90, entries: 104 }));
        // Not on a dword, or nowhere.
        assert_eq!(stream_header(0x102, 270, memory(0x102, &good)), Err(Refused::Align));
        assert_eq!(stream_header(0, 270, memory(0, &good)), Err(Refused::Align));
        assert_eq!(stream_header(0x100, 270, |_, _| false), Err(Refused::Stream));
        // The triangles are not the description's.
        assert_eq!(stream_header(0x100, 273, memory(0x100, &good)), Err(Refused::Stream));
        let edit = |at: usize, w: u32| {
            let mut b = good.clone();
            b[at..at + 4].copy_from_slice(&w.to_le_bytes());
            b
        };
        // No group, too many, no entries, a table no triangle could reach
        // the end of, a group whose first entry is past the table.
        for bad in [edit(0, 0x8000_0000), edit(0, 0x8000_0801), edit(8, 0), edit(8, 129), edit(16, 0x0077_0068)] {
            assert_eq!(stream_header(0x100, 270, memory(0x100, &bad)), Err(Refused::Stream));
        }
        // (The table's last reachable entry is still taken.)
        let longest = edit(8, 128);
        let longest = [longest, vec![0u8; 48]].concat();
        assert!(stream_header(0x100, 270, memory(0x100, &longest)).is_ok());
        // Groups that are not there to read.
        assert_eq!(stream_header(0x100, 270, memory(0x100, &good[..20])), Err(Refused::Stream));
    }

    /// The CPU's check of a whole stream, at the builder's call: every
    /// triangle as the pass decodes it, over more triangles than one read
    /// takes (so the later reads are served too), with or without the flip;
    /// one triangle the pass would write as vertex 0 alone, or any of it
    /// that does not read, refuses the stream. No read is longer than
    /// `CHECK_READ` but the entry table's.
    #[test]
    fn a_whole_stream_is_checked_on_the_cpu() {
        let entries: Vec<u16> = (0..120).collect();
        let count = 40_000u32;
        let tris: Vec<(u32, [u32; 3])> = (0..count).map(|t| (0, [t % 118, t % 118 + 1, t % 118 + 2])).collect();
        let good = stream(&[0], &tris, &entries);
        let want = Stream { groups: 1, triangles: count, entries: 120 };
        let mut longest = 0;
        let reads = |from: u64, into: &mut [u8]| {
            if from != 0x100 + want.entries_at() {
                longest = longest.max(into.len());
            }
            memory(0x100, &good)(from, into)
        };
        assert_eq!(stream_checked(0x100, 3 * count, 120, false, reads), Ok(want));
        assert!(longest <= CHECK_READ, "{longest}");
        assert_eq!(stream_checked(0x100, 3 * count, 120, true, memory(0x100, &good)), Ok(want));
        // One bad triangle in the third read's triangles: an entry past the
        // table, a group the stream has not, a vertex past the count.
        for (at, tri) in [(39_000, (0, [0, 1, 125])), (39_001, (1, [0, 1, 2]))] {
            let mut bad = tris.clone();
            bad[at] = tri;
            assert_eq!(stream_checked(0x100, 3 * count, 120, false, memory(0x100, &stream(&[0], &bad, &entries))), Err(Refused::Stream));
        }
        assert_eq!(stream_checked(0x100, 3 * count, 119, false, memory(0x100, &good)), Err(Refused::Stream));
        // Triangles of the last read, or the table, not there to read.
        let last_read = 0x100 + want.triangles_at() + 2 * CHECK_READ as u64..0x100 + want.entries_at();
        let no_last = |from: u64, into: &mut [u8]| !last_read.contains(&from) && memory(0x100, &good)(from, into);
        assert_eq!(stream_checked(0x100, 3 * count, 120, false, no_last), Err(Refused::Stream));
        assert_eq!(stream_checked(0x100, 3 * count, 120, false, memory(0x100, &good[..good.len() - 2])), Err(Refused::Stream));
        // (The header's own checks come first, as `stream_header`'s.)
        assert_eq!(stream_checked(0x102, 3 * count, 120, false, memory(0x102, &good)), Err(Refused::Align));
        assert_eq!(stream_checked(0x100, 3 * count + 3, 120, false, memory(0x100, &good)), Err(Refused::Stream));
    }

    /// Plain indices checked on the CPU against the vertex count, 16 or 32
    /// bits each, over more than one read; one past it, or any that do not
    /// read, refuse them.
    #[test]
    fn plain_indices_are_checked_on_the_cpu() {
        let triangles = 50_000u32;
        let values: Vec<u32> = (0..3 * triangles).map(|i| i % 1000).collect();
        let halves: Vec<u8> = values.iter().flat_map(|&v| (v as u16).to_le_bytes()).collect();
        let words: Vec<u8> = values.iter().flat_map(|&v| v.to_le_bytes()).collect();
        let mut longest = 0;
        let reads = |from: u64, into: &mut [u8]| {
            longest = longest.max(into.len());
            memory(0x2000, &halves)(from, into)
        };
        assert_eq!(plain_checked(0x2000, 2, triangles, 1000, reads), Ok(()));
        assert!(longest <= CHECK_READ, "{longest}");
        assert_eq!(plain_checked(0x2000, 4, triangles, 1000, memory(0x2000, &words)), Ok(()));
        // Every index read: one past the count, the last of all.
        assert_eq!(plain_checked(0x2000, 2, triangles, 999, memory(0x2000, &halves)), Err(Refused::Stream));
        let mut last = words.clone();
        let end = last.len();
        last[end - 4..].copy_from_slice(&1000u32.to_le_bytes());
        assert_eq!(plain_checked(0x2000, 4, triangles, 1000, memory(0x2000, &last)), Err(Refused::Stream));
        // Not there to read, and no such index size.
        assert_eq!(plain_checked(0x2000, 2, triangles, 1000, memory(0x2000, &halves[..halves.len() - 2])), Err(Refused::Stream));
        assert_eq!(plain_checked(0x2000, 3, triangles, 1000, memory(0x2000, &halves)), Err(Refused::IndexFormat));
    }

    /// An address the pass found wrong is held from its next build on, until
    /// a later build's verdict comes back clean; an older build's clean
    /// verdict says nothing of it. Marks are bounded, the oldest forgotten.
    #[test]
    fn a_wrong_address_is_held_until_a_later_clean_verdict() {
        let mut marks = Marks::new();
        assert!(!marks.held(0x1000));
        marks.told(0x1000, 10, true);
        assert!(marks.held(0x1000));
        // (Verdicts are read region by region: an older one may come after.)
        marks.told(0x1000, 9, false);
        marks.told(0x1000, 10, false);
        assert!(marks.held(0x1000));
        // Wrong again later: marked as of then.
        marks.told(0x1000, 12, true);
        marks.told(0x1000, 11, false);
        assert!(marks.held(0x1000));
        marks.told(0x1000, 13, false);
        assert!(!marks.held(0x1000));
        // No address, and clean verdicts of addresses never marked.
        marks.told(0, 5, true);
        marks.told(0x2000, 5, false);
        assert_eq!(marks.len(), 0);
        // Bounded: past the most, the one marked longest ago goes.
        for n in 0..MARKS_MOST as u64 {
            marks.told(0x10_0000 + n * 0x100, 100 + n, true);
        }
        assert_eq!(marks.len(), MARKS_MOST);
        marks.told(0x1000, 1_000_000, true);
        assert_eq!(marks.len(), MARKS_MOST);
        assert!(!marks.held(0x10_0000) && marks.held(0x10_0100) && marks.held(0x1000));
    }

    /// Quantized positions: each coordinate's bits, times the scale and plus
    /// the base as two roundings, in each of the header's orders.
    #[test]
    fn quantized_positions_are_scaled_moved_and_ordered() {
        let mut head = [0u8; 32];
        for (n, f) in [10.0f32, -20.0, 0.5].into_iter().enumerate() {
            head[4 * n..4 * n + 4].copy_from_slice(&f.to_le_bytes());
        }
        for (n, f) in [0.25f32, 1.0 / 1024.0, 3.0].into_iter().enumerate() {
            head[16 + 4 * n..20 + 4 * n].copy_from_slice(&f.to_le_bytes());
        }
        // x = 0x123456, y = 0xABCD << 8 | 0x78, z = 0x0102.
        let (d0, d1) = (0x1234_5678u32, 0x0102_ABCDu32);
        let mut q = |order: u32| {
            head[12..16].copy_from_slice(&order.to_le_bytes());
            Quantized::of(&head)
        };
        let (x, y, z) = (0x12_3456 as f32 * 0.25 + 10.0, 0xAB_CD78 as f32 * (1.0 / 1024.0) - 20.0, 0x0102 as f32 * 3.0 + 0.5);
        assert_eq!(dequantized(&q(2), d0, d1), [x, y, z]);
        assert_eq!(dequantized(&q(7), d0, d1), [x, y, z]);
        assert_eq!(dequantized(&q(0), d0, d1), [z, y, x]);
        assert_eq!(dequantized(&q(1), d0, d1), [y, z, x]);
        // Two roundings, not one: a product whose sum a fused operation
        // would round otherwise.
        let mut odd = q(2);
        odd.scale = [1.0 + f32::EPSILON, 1.0, 1.0];
        odd.base = [-(0x10_0001 as f32), 0.0, 0.0];
        let fused = (0x10_0001 as f32).mul_add(1.0 + f32::EPSILON, -(0x10_0001 as f32));
        let ours = dequantized(&odd, 0x10_0001 << 8, 0)[0];
        assert_eq!(ours, (0x10_0001 as f32 * (1.0 + f32::EPSILON)) + -(0x10_0001 as f32));
        assert_ne!(ours.to_bits(), fused.to_bits());
    }

    /// A part's range holds every dword the pass reads, and its items take
    /// it a chunk at a time.
    #[test]
    fn a_parts_range_and_items_are_what_the_pass_reads() {
        let s = Stream { groups: 2, triangles: 2500, entries: 1000 };
        let clusters = Part::Clusters { stream: s, flip: true, vertex_count: 900 };
        assert_eq!(clusters.read_range(0x1000), Some((0x1000, 12 + 32 + 10_000 + 2000)));
        // 16-bit indices from a half dword: the dwords around them.
        let plain = Part::Plain { bytes: 2, triangles: 3, vertex_count: 9 };
        assert_eq!(plain.read_range(0x1002), Some((0x1000, 20)));
        assert_eq!(Part::Plain { bytes: 4, triangles: 3, vertex_count: 9 }.read_range(0x1000), Some((0x1000, 36)));
        let positions = Part::Positions { vertices: 104, stride: 8 };
        assert_eq!(positions.read_range(0x2000), Some((0x2000, 32 + 103 * 8 + 8)));
        assert_eq!(Part::Plain { bytes: 4, triangles: 3, vertex_count: 9 }.read_range(u64::MAX - 8), None);
        // Items: a chunk each, the last short; the words as the shader reads them.
        let items = clusters.items(0x40, 0x800, 7);
        assert_eq!(items.len(), 3);
        assert_eq!(items[0], [MODE_CLUSTERS | 1 << 8, 0x40, 0x800, 7, 0, CHUNK, 900, 2, 1000, 2500, 0, 0]);
        assert_eq!((items[2][4], items[2][5]), (2 * CHUNK, 2500));
        assert_eq!(plain.items(2, 0, 1)[0][..8], [MODE_PLAIN | 2 << 16, 2, 0, 1, 0, 3, 9, 0]);
        assert_eq!(positions.items(0, 16, 0)[0][..8], [MODE_POSITIONS, 0, 16, 0, 0, 104, 104, 8]);
        assert_eq!((clusters.out_bytes(), positions.out_bytes()), (30_000, 1248));
    }

    /// The reference pass writes what the reference triangle and position
    /// decode say, vertex 0 alone where they say what was wrong, and tells
    /// the item's cell.
    #[test]
    fn the_reference_pass_writes_each_part() {
        let entries: Vec<u16> = (0..6).map(|e| 5 - e).collect();
        let bytes = stream(&[0], &[(0, [0, 1, 2]), (0, [3, 4, 5]), (1, [0, 0, 0])], &entries);
        let s = Stream { groups: 1, triangles: 3, entries: 6 };
        let part = Part::Clusters { stream: s, flip: false, vertex_count: 5 };
        let mut decoded = vec![0xEEu8; 64];
        let mut verdicts = vec![0u32; 2];
        pass_reference(&part.items(0, 0, 1), &bytes, &mut decoded, &mut verdicts);
        let words: Vec<u32> = decoded.chunks_exact(4).map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]])).collect();
        // The first is (5, 4, 3), past the 5 vertices; the second (2, 1, 0);
        // the third names group 1: the first and third are vertex 0 alone.
        assert_eq!(words[..9], [0, 0, 0, 2, 1, 0, 0, 0, 0]);
        assert_eq!(verdicts, [0, BAD_INDEX | BAD_STREAM]);
        assert!(decoded[36..].iter().all(|&b| b == 0xEE));
    }

    /// A small generator of numbers for the tests' geometry (the same each
    /// run).
    struct Numbers(u64);

    impl Numbers {
        fn next(&mut self) -> u32 {
            // (xorshift64*)
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32) as u32
        }

        fn below(&mut self, n: u32) -> u32 {
            self.next() % n
        }
    }

    /// Runs that go on from the one before them are merged: the same job
    /// list buffer, the items right after its, the same ring and copy; any
    /// of those different, a gap, or a run that goes back is a run of its
    /// own, and empty runs are left out.
    #[test]
    fn runs_that_go_on_are_one_dispatch() {
        let item = (ITEM_WORDS * 4) as u64;
        let run = |jobs: u64, first: u32, end: u32| Run { jobs, jobs_buffer: 7, ring: 0x10_0000, copy: 0x20_0000, first, end };
        // Bottom levels of one item each, side by side, then one of two
        // items whose second is over another copy.
        let a = run(0x1000, 0, 1);
        let b = run(0x1000 + item, 0, 1);
        let c = run(0x1000 + 2 * item, 0, 1);
        let d = Run { copy: 0x30_0000, ..run(0x1000 + 2 * item, 1, 2) };
        assert_eq!(merged([a, b, c, d]), [run(0x1000, 0, 3), d]);
        // A run counted from the same list's start, items further in.
        assert_eq!(merged([run(0x1000, 0, 2), run(0x1000, 2, 5)]), [run(0x1000, 0, 5)]);
        // A gap, a run that goes back, another ring, another buffer.
        let gap = run(0x1000 + 2 * item, 0, 1);
        assert_eq!(merged([a, gap]), [a, gap]);
        assert_eq!(merged([b, a]), [b, a]);
        let ring = Run { ring: 0x40_0000, ..b };
        assert_eq!(merged([a, ring]), [a, ring]);
        let other = Run { jobs_buffer: 8, ..b };
        assert_eq!(merged([a, other]), [a, other]);
        // Empty runs left out, wherever they are.
        assert_eq!(merged([run(0x1000, 0, 0), a, run(0x1000 + item, 3, 1), b]), [run(0x1000, 0, 2)]);
        // A run that would take the pass's item offsets past 32 bits is not merged.
        let most = (u64::from(u32::MAX) / item) as u32;
        let big = run(0x1000, 0, most);
        let next = run(0x1000 + u64::from(most) * item, 0, 1);
        assert_eq!(merged([big, next]), [big, next]);
        assert!(merged([]).is_empty());
    }

    /// On the card, the pass writes what its reference does: a cluster
    /// stream of two groups (the second's first entry past 16 bits), its
    /// winding flipped, with triangles past its groups, its table and its
    /// vertices; plain 16-bit indices from half a dword in and 32-bit ones,
    /// some past the vertices; quantized positions in each of the three
    /// orders. Each over more than one chunk, all from one copy, what the
    /// pass writes garbage first, read back with the cells and compared word
    /// for word. Passes over a PC without a Direct3D 12 card.
    #[cfg(windows)]
    #[test]
    fn the_pass_on_the_card_writes_what_its_reference_does() {
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
        use windows::core::Interface;

        let mut n = Numbers(0x1234_5678_9ABC_DEF1);
        const TITLE: usize = 256 << 10;
        const DECODED: usize = 128 << 10;
        const CELLS: usize = 16;
        let mut title = vec![0u8; TITLE];
        let mut parts: Vec<(Part, u32)> = Vec::new();

        // The stream at 0x100: 2500 triangles over 900 vertices. Group 1's
        // table ends 100 entries past its first, so its locals of 100 up are
        // past the table; group 5 is none of the stream's; some entries name
        // a vertex past the 900.
        let base = 0x1_0005u32;
        let entries: Vec<u16> = (0..base + 100).map(|_| n.below(940) as u16).collect();
        let tris: Vec<(u32, [u32; 3])> = (0..2500)
            .map(|t| {
                let group = if t % 97 == 0 { 5 } else { t % 2 };
                (group, [n.below(128), n.below(128), n.below(128)])
            })
            .collect();
        let bytes = stream(&[0, base], &tris, &entries);
        title[0x100..0x100 + bytes.len()].copy_from_slice(&bytes);
        let s = stream_header(0x100, 7500, memory(0x100, &bytes)).unwrap();
        parts.push((Part::Clusters { stream: s, flip: true, vertex_count: 900 }, 0x100));
        let mut at = (0x100 + bytes.len()).next_multiple_of(16);

        // 16-bit indices half a dword in, 32-bit ones on a dword: some past
        // the 1000 vertices.
        at += 2;
        for _ in 0..3 * 1300 {
            let i = n.below(1010) as u16;
            title[at..at + 2].copy_from_slice(&i.to_le_bytes());
            at += 2;
        }
        parts.push((Part::Plain { bytes: 2, triangles: 1300, vertex_count: 1000 }, (at - 2 * 3 * 1300) as u32));
        at = at.next_multiple_of(16);
        let first32 = at;
        for _ in 0..3 * 1100 {
            let i = n.below(1010);
            title[at..at + 4].copy_from_slice(&i.to_le_bytes());
            at += 4;
        }
        parts.push((Part::Plain { bytes: 4, triangles: 1100, vertex_count: 1000 }, first32 as u32));

        // Quantized positions, 1500 at a stride of 12 (the dword past the
        // two not read), in each order.
        for order in [0u32, 1, 7] {
            at = at.next_multiple_of(16);
            let header = at;
            let floats = [0.5f32, -1024.25, 77.0, f32::from_bits(order), 1.0 / 4096.0, 0.75, 3.0e-3, 0.0];
            for (k, f) in floats.into_iter().enumerate() {
                let w = if k == 3 { order } else { f.to_bits() };
                title[at + 4 * k..at + 4 * k + 4].copy_from_slice(&w.to_le_bytes());
            }
            at += 32;
            for _ in 0..1500 {
                let (d0, d1, junk) = (n.next(), n.next(), n.next());
                for (k, w) in [d0, d1, junk].into_iter().enumerate() {
                    title[at + 4 * k..at + 4 * k + 4].copy_from_slice(&w.to_le_bytes());
                }
                at += 12;
            }
            parts.push((Part::Positions { vertices: 1500, stride: 12 }, header as u32));
        }
        assert!(at <= TITLE);

        // The items, each part from a 16-byte step of what the pass writes,
        // each with a cell of its own.
        let mut items = Vec::new();
        let mut dst = 0u64;
        for (cell, (part, src)) in parts.iter().enumerate() {
            items.extend(part.items(*src, dst as u32, cell as u32));
            dst += part.out_bytes().next_multiple_of(16);
        }
        assert!(dst as usize <= DECODED);
        assert!(items.len() > parts.len(), "more than one chunk a part");

        // What the reference writes, over the same garbage.
        let garbage = vec![0xC3u8; DECODED];
        let mut want = garbage.clone();
        let mut want_cells = vec![0u32; CELLS];
        pass_reference(&items, &title, &mut want, &mut want_cells);
        // (Each kind of wrong was there to be found.)
        assert_eq!(want_cells[0], BAD_INDEX | BAD_STREAM);
        assert_eq!((want_cells[1], want_cells[2], want_cells[3]), (BAD_INDEX, BAD_INDEX, 0));

        let mut got = vec![0u8; DECODED];
        let mut got_cells = vec![0u32; CELLS];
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
            // Uploads: the copy, the garbage, the zeroed cells, the job list.
            let jobs_at = TITLE + DECODED + 4 * CELLS;
            let upload = buffer(D3D12_HEAP_TYPE_UPLOAD, jobs_at + items.len() * ITEM_WORDS * 4, D3D12_RESOURCE_STATE_GENERIC_READ, false);
            let up = mapped(&upload);
            std::ptr::copy_nonoverlapping(title.as_ptr(), up, TITLE);
            std::ptr::copy_nonoverlapping(garbage.as_ptr(), up.add(TITLE), DECODED);
            up.add(TITLE + DECODED).write_bytes(0, 4 * CELLS);
            for (k, item) in items.iter().enumerate() {
                std::ptr::copy_nonoverlapping(item.as_ptr(), up.add(jobs_at).cast::<u32>().add(k * ITEM_WORDS), ITEM_WORDS);
            }
            let sizes = [TITLE, DECODED, 4 * CELLS];
            let cards = sizes.map(|bytes| buffer(D3D12_HEAP_TYPE_DEFAULT, bytes, D3D12_RESOURCE_STATE_COPY_DEST, true));
            let back = buffer(D3D12_HEAP_TYPE_READBACK, DECODED + 4 * CELLS, D3D12_RESOURCE_STATE_COPY_DEST, false);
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
            let mut from = 0u64;
            for (n, (card, bytes)) in cards.iter().zip(sizes).enumerate() {
                list.CopyBufferRegion(card, 0, &upload, from, bytes as u64);
                // The copy is read as a shader resource (as the builds read
                // it); what the pass writes and the cells take unordered access.
                let to = if n == 0 { D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE } else { D3D12_RESOURCE_STATE_UNORDERED_ACCESS };
                list.ResourceBarrier(&[state(card, D3D12_RESOURCE_STATE_COPY_DEST, to)]);
                from += bytes as u64;
            }
            let [copy, ring, cells] = cards.each_ref().map(|c| c.GetGPUVirtualAddress());
            let jobs = upload.GetGPUVirtualAddress() + jobs_at as u64;
            // The items as two runs that go on from each other, merged into
            // one as the recording merges bottom levels' runs.
            let half = (items.len() / 2) as u32;
            let runs = merged([
                Run { jobs, jobs_buffer: 1, ring, copy, first: 0, end: half },
                Run { jobs: jobs + u64::from(half) * (ITEM_WORDS * 4) as u64, jobs_buffer: 1, ring, copy, first: 0, end: items.len() as u32 - half },
            ]);
            assert_eq!(runs, [Run { jobs, jobs_buffer: 1, ring, copy, first: 0, end: items.len() as u32 }]);
            dispatched(&list, (&root, &pso), cells, &runs);
            for card in &cards[1..] {
                list.ResourceBarrier(&[state(card, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            }
            list.CopyBufferRegion(&back, 0, &cards[1], 0, DECODED as u64);
            list.CopyBufferRegion(&back, DECODED as u64, &cards[2], 0, 4 * CELLS as u64);
            list.Close().unwrap();
            queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().unwrap())]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            queue.Signal(&fence, 1).unwrap();
            // (No event: returns once the card has done it.)
            fence.SetEventOnCompletion(1, HANDLE::default()).unwrap();
            let read = mapped(&back);
            std::ptr::copy_nonoverlapping(read, got.as_mut_ptr(), DECODED);
            std::ptr::copy_nonoverlapping(read.add(DECODED).cast::<u32>(), got_cells.as_mut_ptr(), CELLS);
        }
        // Word for word the reference's (the first that is not said by its
        // place), and the cells.
        let words = |b: &[u8]| -> Vec<u32> { b.chunks_exact(4).map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]])).collect() };
        let (got_words, want_words) = (words(&got), words(&want));
        let first = got_words.iter().zip(&want_words).position(|(g, w)| g != w);
        assert_eq!(first, None, "first word unlike the reference's: {:?}", first.map(|k| (k, got_words[k], want_words[k])));
        assert_eq!(got_cells, want_cells);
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
            D3DCompile(source.as_ptr().cast(), source.len(), s!("decode"), None, None, s!("main"), s!("cs_5_1"), 0, 0, &mut code, Some(&mut errors))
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
