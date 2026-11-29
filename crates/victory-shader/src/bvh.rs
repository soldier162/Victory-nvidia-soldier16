//! The console GPU's ray-tracing node test, `image_bvh_intersect_ray` and
//! `image_bvh64_intersect_ray`, on the CPU: the node formats, and what the
//! instruction returns for one ray and one node. The emitter lowers the
//! instruction to the same arithmetic in the same order
//! (`emit/intersect.rs`), so its code can be compared against this dword
//! for dword.
//!
//! The instruction tests one ray against one 64-byte node of a bounding
//! volume hierarchy and returns four dwords. Traversal (the stack, instance
//! transforms, culling, the hit distance `numerator / denominator`) is the
//! program's own code.
//!
//! # Node pointers
//!
//! A node pointer's low three bits are the node's kind, the rest its byte
//! offset in 8-byte units: the node is at `(pointer >> 3) << 6` past the
//! base address of the descriptor (40 bits in dword 0 and the low byte of
//! dword 1, in 256-byte units). The 32-bit form takes a 32-bit pointer;
//! the 64-bit form a 64-bit one, with which a program uses one descriptor
//! with base 0 for every structure and adds `address >> 3` itself.
//!
//! | kind | node |
//! |---|---|
//! | 0-3 | triangle 0-3 of a triangle node |
//! | 4 | box node, 16-bit floats (64 bytes) |
//! | 5 | box node, 32-bit floats (128 bytes) |
//! | 6 | instance: not read by the instruction |
//! | 7 | procedural primitive: not read by the instruction |
//!
//! # Box nodes
//!
//! Four child pointers at bytes 0-15 (`0xffff_ffff`: none), then four
//! boxes, each minimum x y z, maximum x y z: 16-bit floats from byte 16
//! (12 bytes a box), or 32-bit floats from byte 16 (24 bytes a box; bytes
//! 112-127 are not read). The result is the pointers of the children whose
//! box the ray enters before its extent, nearest entry first when the
//! descriptor enables box sorting (bit 63), and `0xffff_ffff` for the rest.
//!
//! # Triangle nodes
//!
//! Five vertices of three 32-bit floats at bytes 0-59 and a dword at byte
//! 60 with one byte per triangle: bits 1:0 name the triangle's vertex that
//! barycentric I weighs, bits 3:2 the one J weighs (the builder stores an
//! input triangle's second vertex at the former, its third at the latter
//! and its first at the remaining one, so I and J are the weights of the
//! input triangle's second and third vertices). Triangle `k` of the node
//! uses the node's vertices [`TRIANGLE_VERTICES`]`[k]`. A program that
//! keeps fewer triangles in a node uses the bytes of the unused vertices
//! for its own data.
//!
//! The title's trees keep one triangle or a pair in a node: its trace
//! programs name kinds 0 and 1 only, whose vertices are 0-3, and read
//! vertex 4's bytes 48-59 as their own. As read from listings of those
//! programs (not yet checked against a dump of a structure):
//!
//! - dword 12: the geometry index in bits 31:8 and flags in the low byte,
//!   bit 0 opaque and bit 7 a pair; after triangle 0 of a pair the walk
//!   tests `pointer | 1`, the node's triangle 1 (the flags' meanings a
//!   guess from how the walks use them);
//! - dwords 13 and 14: the primitive index of triangle 0 and of triangle 1;
//! - dword 15: each triangle's byte of the vertices the barycentrics weigh,
//!   as above.
//!
//! After a hit the shading reads the vertex positions from the node
//! itself, at the bytes those selections name.
//!
//! With the descriptor's triangle return mode set (bit 120) the result is
//! the hit distance's numerator, its denominator, and the numerators of I
//! and J over the same denominator, as floats. The denominator is positive
//! for a triangle whose vertices run clockwise seen from the ray's origin
//! in a left-handed coordinate system. A miss returns +infinity, 1.0, 0, 0.
//! The ray's extent is not tested for triangles.
//!
//! # Where this comes from
//!
//! The node formats, the descriptor bits and the tests are those of the
//! public software emulation of this instruction in the open-source Vulkan
//! driver for this GPU family (box test and sorting network as there; the
//! triangle test is the watertight one it uses, Woop, Benthin and Wald,
//! JCGT 2013), and agree with what the title's own structure
//! builder writes and its trace programs read. Not known from either: how
//! the console rounds, which of two boxes entered at the same distance it
//! returns first, and what it returns for a ray exactly through an edge
//! (here: a hit in both triangles of the edge) or for kinds 6 and 7 (here:
//! all ones, `[u32::MAX; 4]`, as the hardware returns).

/// The result dword for a box the ray misses, or a child that is not there.
pub const NONE: u32 = 0xffff_ffff;

/// The node's vertices that make triangle 0-3, by the triangle's own
/// vertex numbers 0-2.
pub const TRIANGLE_VERTICES: [[u32; 3]; 4] = [[0, 1, 2], [1, 3, 2], [2, 3, 4], [2, 4, 0]];

/// Descriptor dword 1: boxes are returned nearest first.
pub const BOX_SORT: u32 = 1 << 31;
/// Descriptor dword 3: triangles return the numerators of I and J (clear:
/// a triangle id and a hit status, which nothing here produces).
pub const RETURN_BARYCENTRICS: u32 = 1 << 24;
/// Descriptor dword 3, bits 31:28: the descriptor's type, a ray-tracing
/// structure.
pub const DESCRIPTOR_TYPE: u32 = 8;

/// The ray as the instruction takes it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ray {
    pub extent: f32,
    pub origin: [f32; 3],
    pub direction: [f32; 3],
    /// What the program computed as `1 / direction`.
    pub inverse: [f32; 3],
}

impl Ray {
    /// A ray with the inverse direction a program computes by division.
    pub fn new(origin: [f32; 3], direction: [f32; 3], extent: f32) -> Self {
        Self {
            extent,
            origin,
            direction,
            inverse: direction.map(|d| 1.0 / d),
        }
    }
}

/// The kind of the node a pointer names.
pub fn kind(pointer: u64) -> u32 {
    (pointer & 7) as u32
}

/// The byte address of the node `pointer` names, for a descriptor whose
/// first two dwords are `word0` and `word1`.
pub fn node_address(word0: u32, word1: u32, pointer: u64) -> u64 {
    let base = (u64::from(word1 & 0xff) << 32 | u64::from(word0)) << 8;
    base.wrapping_add((pointer >> 3) << 6)
}

/// What the instruction returns for the node at `words` (its first 28
/// dwords; a 64-byte node's dwords 16-27 are not read) named by a pointer
/// of this `kind`, with box sorting as `sort` says and the triangle return
/// mode set.
pub fn intersect(words: &[u32; 28], kind: u32, ray: &Ray, sort: bool) -> [u32; 4] {
    match kind & 7 {
        4 => boxes(&children(words), &boxes16(words), ray, sort),
        5 => boxes(&children(words), &boxes32(words), ray, sort),
        k @ 0..=3 => triangle(&triangle_vertices(words, k), ray).map(f32::to_bits),
        // An instance or a procedural node: the hardware answers -1 in all
        // four dwords (AMD GPURT IntersectCommon.hlsl: "User defined node.
        // HW returns -1"); the traversal handles the node itself.
        _ => [u32::MAX; 4],
    }
}

/// A box node's four child pointers.
pub fn children(words: &[u32; 28]) -> [u32; 4] {
    [words[0], words[1], words[2], words[3]]
}

/// The four boxes of a 16-bit box node: minimum x y z, maximum x y z.
pub fn boxes16(words: &[u32; 28]) -> [[f32; 6]; 4] {
    std::array::from_fn(|b| {
        std::array::from_fn(|k| {
            let half = 6 * b + k;
            half_to_f32((words[4 + half / 2] >> (16 * (half % 2))) as u16)
        })
    })
}

/// The four boxes of a 32-bit box node.
pub fn boxes32(words: &[u32; 28]) -> [[f32; 6]; 4] {
    std::array::from_fn(|b| std::array::from_fn(|k| f32::from_bits(words[4 + 6 * b + k])))
}

/// [`TRIANGLE_VERTICES`] of triangle `k` in four bits each, vertex 0 lowest
/// (as the public descriptions of the format give it: 0x210, 0x231, 0x432,
/// 0x042).
pub fn vertex_map(k: u32) -> u32 {
    let v = TRIANGLE_VERTICES[(k & 3) as usize];
    v[0] | v[1] << 4 | v[2] << 8
}

/// The vertices of triangle `k` (0-3) of a triangle node, the first being
/// the one neither barycentric weighs, then I's, then J's.
pub fn triangle_vertices(words: &[u32; 28], k: u32) -> [[f32; 3]; 3] {
    let id = words[15] >> (8 * k);
    let (i, j) = (id & 3, id >> 2 & 3);
    // An id naming one vertex twice, or a vertex 3, is malformed; it reads
    // what this arithmetic lands on (a vertex of the node), as the emitted
    // code does.
    let first = 3u32.wrapping_sub(i).wrapping_sub(j) & 3;
    [first, i, j].map(|n| {
        let vertex = (vertex_map(k) >> (4 * n) & 0xf) as usize;
        std::array::from_fn(|c| f32::from_bits(words[3 * vertex + c]))
    })
}

/// The box test: child pointers of the boxes the ray enters, `NONE` for
/// the others; sorted by entry distance when `sort`, in child order
/// otherwise.
pub fn boxes(children: &[u32; 4], boxes: &[[f32; 6]; 4], ray: &Ray, sort: bool) -> [u32; 4] {
    boxes_from(children, boxes, ray, sort, 0.0)
}

/// How much nearer than the card's own hit distance a walk that asked the
/// card's ray tracing cores begins: this fraction of the distance
/// ([`hw_start`]). The card's distance was at most 1.8e-7 of it past the
/// console's nearest hit (`emit/rayquery_tests.rs`); the box tests' own
/// rounding is a few ulps, and an instance's ray worked out again in its
/// own space by the title moves the distance by about as much.
pub const HW_START_SLACK: f32 = 1.0 / 4096.0;
/// [`hw_start`]'s distance besides [`HW_START_SLACK`]: near the ray's
/// origin a fraction of the distance is no slack at all.
pub const HW_START_NEAR: f32 = 1.0 / 1024.0;

/// Where the title's own walk may begin once the card has said its nearest
/// hit is at `t` along the same ray: `t - t * HW_START_SLACK -
/// HW_START_NEAR`, never below 0. Every hit of the title's at `t` or past
/// it is past this, so the boxes it lies in still meet the ray from here
/// on ([`boxes_from`]). (A multiply by a power of two, two subtractions
/// and DXIL's FMax, in this order: `emit/intersect.rs` writes the same.)
pub fn hw_start(t: f32) -> f32 {
    let less = t - t * HW_START_SLACK;
    (less - HW_START_NEAR).max(0.0)
}

/// [`boxes`] with the ray beginning at `from` (0 or more) instead of its
/// origin: a box is entered when the ray is still in it at `from` or past
/// it, before its extent. Nothing else changes: the entry distances, so
/// the order of the children kept, are the ones [`boxes`] sorts by (a
/// child left out moves to the end, as a missed one does). With `from` 0
/// it is [`boxes`] exactly.
pub fn boxes_from(children: &[u32; 4], boxes: &[[f32; 6]; 4], ray: &Ray, sort: bool, from: f32) -> [u32; 4] {
    // An infinite inverse (a direction component of 0) would turn an
    // origin exactly on a box's face into a NaN. (Maximum then minimum, as
    // the emitted code: a NaN becomes the lower bound, where `clamp` would
    // keep it.)
    #[allow(clippy::manual_clamp)]
    let inverse = ray.inverse.map(|x| x.max(-f32::MAX).min(f32::MAX));
    let mut ids = [NONE; 4];
    let mut distances = [f32::INFINITY; 4];
    for (n, b) in boxes.iter().enumerate() {
        let (mut near, mut far) = ([0f32; 3], [0f32; 3]);
        for a in 0..3 {
            let low = (b[a] - ray.origin[a]) * inverse[a];
            let high = (b[3 + a] - ray.origin[a]) * inverse[a];
            near[a] = low.min(high);
            far[a] = low.max(high);
        }
        let enter = near[0].max(near[1]).max(near[2]);
        let leave = far[0].min(far[1]).min(far[2]);
        // A box whose minimum x is NaN is switched off. A child that is not
        // there may have inverted infinite bounds, which every ray enters at
        // minus infinity: it would be first of the sorted children and end
        // the walk before them (DexNom/VIctory bc3cd4b0).
        if children[n] != NONE && !b[0].is_nan() && leave >= enter.max(from) && enter < ray.extent {
            ids[n] = children[n];
            distances[n] = enter;
        }
    }
    if sort {
        for (a, b) in [(0, 1), (2, 3), (0, 2), (1, 3), (1, 2)] {
            if distances[b] < distances[a] {
                distances.swap(a, b);
                ids.swap(a, b);
            }
        }
    }
    ids
}

/// What a lane's walk was told by the card's ray tracing cores, kept with
/// the walk (`emit/guide.rs`): nothing that changes the title's own walk.
/// Every walk starts with it, a trace the card was not given or that hit
/// something leaves it, and the box tests run as [`boxes_from`] does.
pub const GUIDE_NONE: u32 = 0;
/// What a lane's walk was told by the card's ray tracing cores: its trace
/// of the whole top level, from the ray's origin to the extent, hit
/// nothing. The walk then has no hit to find, and each of its box tests
/// enters no child ([`boxes_guided`]): the title's own code sees a ray that
/// misses every box, and its walk ends where it is.
pub const GUIDE_MISS: u32 = 1;

/// [`boxes_from`] for a walk that was told `guide` by the card: a walk told
/// [`GUIDE_MISS`] enters no child (no node word read), any other is the box
/// test as it was. What `emit/guide.rs` writes.
pub fn boxes_guided(guide: u32, children: &[u32; 4], boxes: &[[f32; 6]; 4], ray: &Ray, sort: bool, from: f32) -> [u32; 4] {
    if guide == GUIDE_MISS {
        return [NONE; 4];
    }
    boxes_from(children, boxes, ray, sort, from)
}

/// Where a guided walk's bottom level is boxed in ([`GuideBox::Capped`]) and
/// where the title's hit must be for the walk to end at its root
/// ([`guide_box`]), once the card has said its nearest hit is at `t`:
/// `t + t * HW_START_SLACK + HW_START_NEAR`, the same slack [`hw_start`]
/// takes off, put on (a multiply by a power of two and two additions, in
/// this order: `emit/guide.rs` writes the same). Every hit of the title's
/// the card's lies at is at this or nearer.
pub fn hw_end(t: f32) -> f32 {
    let more = t + t * HW_START_SLACK;
    more + HW_START_NEAR
}

/// The pointer a box node of the title's top level holds for its instance
/// `index` (kind 6): the instances are 128-byte nodes from `elements` bytes
/// past the top level's header (its dword 13), and a pointer names a node
/// by its 64-byte step from the header, the kind in its low three bits.
/// None where the node lies past what a 32-bit pointer names.
pub fn instance_child(elements: u32, index: u32) -> Option<u32> {
    let at = index.checked_mul(INSTANCE_BYTES)?.checked_add(elements)?;
    Some(((at >> 6) << 3) | 6)
}

/// Bytes of one of the title's instance nodes ([`instance_child`]).
pub const INSTANCE_BYTES: u32 = 128;
/// The bits of an instance node's dword 14 that are its bottom level's root
/// pointer ([`GUIDE_ROOT`]); all of them set is no root.
pub const INSTANCE_ROOT_BITS: u32 = 0x3FFF_FFFF;
/// A triangle node's dword 12: the node holds a pair, its triangle 1's
/// primitive index in dword 14 (the module's doc).
pub const TRIANGLE_PAIR: u32 = 0x80;

/// What a lane's guided walk was told ([`GUIDE_NONE`], [`GUIDE_MISS`]): the
/// card's trace hit a triangle in an instance of the title's it was checked
/// against (`emit/guide.rs`), and the walk is at its top level's root, where
/// its first box test hands the title that instance ([`GuideBox::Guided`]).
pub const GUIDE_ROOT: u32 = 2;
/// A guided walk handed its instance: the title enters it (its own mask
/// and transform) and comes to the bottom level's root.
pub const GUIDE_INSTANCE: u32 = 3;
/// A guided walk inside the bottom level the card's hit is in: handed the
/// title's leaf there, or walking it boxed in to the card's hit.
pub const GUIDE_INSIDE: u32 = 4;
/// A guided walk back at its top level's root with the title's own hit at
/// the card's: nothing is left to find, and it enters no box again.
pub const GUIDE_DONE: u32 = 5;

/// What a box test of a guided walk does ([`guide_box`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GuideBox {
    /// The title's box test from where the walk begins ([`boxes_from`]).
    Test,
    /// No child (the card's trace hit nothing: [`GUIDE_MISS`]).
    Miss,
    /// At the top level's root: the instance the card's hit is in, then
    /// the root itself again (so the title comes back to it), no node read.
    Guided,
    /// At the bottom level's root: the title's leaf the card's hit is in,
    /// no node read; the title runs its own triangle test on it.
    Leaf,
    /// The title's box test from where the walk begins, to the card's hit
    /// at most ([`hw_end`]): a bottom level with no leaf to hand over.
    Capped,
    /// No child: the walk has its hit.
    Done,
}

/// The box test a guided walk in `state` does, and the state it leaves the
/// walk in: at the top level's root (`at_root`), the bottom level's root
/// (`at_bottom`), or elsewhere; `has_leaf` whether the card's hit has a leaf
/// of the title's to hand over, `extent` the ray's extent the title tests
/// boxes to, `kept` the extent it had when the walk was guided (the trace's
/// TMax), `end` [`hw_end`] of the card's hit; `counting` in a check mode,
/// whose walks go on past their end to be counted.
///
/// ```text
/// NONE                                   Test, NONE
/// MISS                                   Miss, MISS
/// ROOT at the root                       Guided, INSTANCE
/// INSTANCE at the bottom level's root    Leaf (or Capped without one), INSIDE
/// INSTANCE or INSIDE at the root         the title's hit at the card's (extent below kept, at end
///                                        or nearer, [`arrived`]): Done (Test counting), DONE
///                                        else (declined: mask, cull, alpha): Test, NONE
/// INSIDE elsewhere                       Capped, INSIDE
/// DONE                                   Done (Test counting), DONE
/// anything else                          Test, NONE
/// ```
///
/// A walk that falls back to `Test, NONE` is the bounded walk from there on,
/// which is right because the card's trace is of a superset of what the
/// title's walk may hit (every instance, every triangle opaque). Ordered
/// compares: a NaN extent or end is never at the card's hit.
///
/// The title's hit is known by its extent alone: a commit always makes the
/// extent shorter than it was, so a walk back at its root with the extent
/// it was guided with committed nothing, however near the card's hit lies
/// to the ray's end (a ray shorter than the slack, a hit within it of the
/// end): it goes on bounded, to find what the title does take.
#[allow(clippy::too_many_arguments)]
pub fn guide_box(state: u32, at_root: bool, at_bottom: bool, has_leaf: bool, extent: f32, kept: f32, end: f32, counting: bool) -> (GuideBox, u32) {
    // (back at the root: the title's own hit where the card's is, or none)
    let back = |extent: f32| {
        if arrived(extent, kept, end) {
            (if counting { GuideBox::Test } else { GuideBox::Done }, GUIDE_DONE)
        } else {
            (GuideBox::Test, GUIDE_NONE)
        }
    };
    match state {
        GUIDE_MISS => (GuideBox::Miss, GUIDE_MISS),
        GUIDE_ROOT if at_root => (GuideBox::Guided, GUIDE_INSTANCE),
        GUIDE_INSTANCE if at_bottom => (if has_leaf { GuideBox::Leaf } else { GuideBox::Capped }, GUIDE_INSIDE),
        GUIDE_INSTANCE | GUIDE_INSIDE if at_root => back(extent),
        GUIDE_INSIDE => (GuideBox::Capped, GUIDE_INSIDE),
        GUIDE_DONE => (if counting { GuideBox::Test } else { GuideBox::Done }, GUIDE_DONE),
        _ => (GuideBox::Test, GUIDE_NONE),
    }
}

/// Whether a guided walk back at its root has the title's own hit at the
/// card's ([`guide_box`]): its `extent` below the one it was guided with
/// (`kept`: the title committed something since) and at `end` ([`hw_end`]
/// of the card's hit) or nearer. Ordered compares: a NaN is never there.
pub fn arrived(extent: f32, kept: f32, end: f32) -> bool {
    extent < kept && extent <= end
}

/// The extent a [`GuideBox::Capped`] box test tests to: `end` where it is
/// nearer than `extent` (ordered: a NaN extent stays, as the title's own
/// test would have it).
pub fn capped_extent(extent: f32, end: f32) -> f32 {
    if end < extent { end } else { extent }
}

/// The dword of a table of the title's leaves (`victory-gpu`'s
/// `rt_leaves.rs`) that holds the entry of `geometry`, `primitive`: the
/// table has `g` geometries, and its prefix says `first` triangles come
/// before the geometry and `next` before the one after it. None where the
/// table has no such entry, or the numbers read are not a table's (a table
/// holds fewer than 2^24 of each).
pub fn leaf_word(g: u32, first: u32, next: u32, geometry: u32, primitive: u32) -> Option<u32> {
    const MOST: u32 = 1 << 24;
    if g >= MOST || next >= MOST || geometry >= g || first > next || primitive >= next - first {
        return None;
    }
    Some(2 + g + first + primitive)
}

/// What a box test of a guided walk counts in check guided (`emit/guide.rs`,
/// `emit/shader.rs` `rt_count`), for the same state, places, leaf, extents
/// and end as [`guide_box`]: each one a step [`guide_box`] takes, so over
/// the title's walks they say how each guided walk went.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GuideCounted {
    /// A walk handed its instance is at the bottom level's root
    /// (`ENTERED`): the title entered the instance the card hit.
    pub entered: bool,
    /// And is handed the hit's leaf there (`LEAF_GIVEN`).
    pub leaf_given: bool,
    /// Back at the root with the title's own hit at the card's
    /// (`REVISIT_DONE`): [`GUIDE_DONE`] from here.
    pub done: bool,
    /// The instance given up with no box test inside it
    /// (`DECLINED_INSTANCE`): back at the root, or some node other than the
    /// bottom level's root tested first.
    pub declined_instance: bool,
    /// Back at the root from inside the instance with no hit at the card's
    /// (`DECLINED_TRIANGLE`): the title's code let the triangle go.
    pub declined_triangle: bool,
}

/// [`GuideCounted`] of a guided walk's box test (the arguments are
/// [`guide_box`]'s, its ordered compare too: a NaN is never at the card's
/// hit). A guided walk that is none of done and the two declines either
/// ended without coming back to its root (a program that takes the first
/// hit it commits) or is still inside the instance.
pub fn guide_counted(state: u32, at_root: bool, at_bottom: bool, has_leaf: bool, extent: f32, kept: f32, end: f32) -> GuideCounted {
    let instance = state == GUIDE_INSTANCE;
    let inside = state == GUIDE_INSIDE;
    // (the bottom level's root first: the instance entered)
    let entered = instance && at_bottom;
    // (back at the root: from the instance untested, or from inside it)
    let back = at_root && (instance && !at_bottom || inside);
    let done = back && arrived(extent, kept, end);
    GuideCounted {
        entered,
        leaf_given: entered && has_leaf,
        done,
        declined_instance: instance && !at_bottom && !done,
        declined_triangle: inside && at_root && !done,
    }
}

/// Whether a node test of a lane walk in `state` is one of its guided part
/// (check guided's `VISITS`): from its root, guided ([`GUIDE_ROOT`]), until
/// it is done or has gone back to the bounded walk.
pub fn guide_visit(state: u32) -> bool {
    matches!(state, GUIDE_ROOT | GUIDE_INSTANCE | GUIDE_INSIDE)
}

/// Node tests a guided walk's guided part ([`guide_visit`]) may take before
/// check guided counts it long (`LONG`): handed its instance and leaf, it
/// tests the root, the bottom level's root, the leaf's one or two triangles
/// and the root again, and a bottom level boxed in to the card's hit only
/// the nodes whose boxes reach that near. A walk past this many is going
/// round (the root it was handed back to it, or the title's restart).
pub const LONG_WALK: u32 = 64;

// ---------------------------------------------------------------------------
// The walk the card drives (`emit/native.rs`, `VICTORY_RT_HW=native`)
// ---------------------------------------------------------------------------

/// A driven lane walk's state ([`native_box`]): the walk was reset and has
/// tested no node.
pub const NAT_START: u32 = 0;
/// A candidate is waiting; the title is on its way back to the top level's
/// root.
pub const NAT_TOP: u32 = 1;
/// The candidate's instance was handed over at the top level's root.
pub const NAT_ENTER: u32 = 2;
/// The candidate's leaf was handed over at the bottom level's root.
pub const NAT_LEAF: u32 = 3;
/// The card has no more candidates.
pub const NAT_DONE: u32 = 4;
/// The title's own walk, untouched, from the origin.
pub const NAT_OWN: u32 = 5;
/// Check native only: the driven walk is done and the title's own walk runs
/// on to be counted.
pub const NAT_AFTER: u32 = 6;

/// What the card's step gave a box test that took one ([`native_box`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NatNext {
    /// `Proceed` found no candidate.
    None,
    /// A candidate of the instance the title is inside.
    Same,
    /// A candidate of another instance (a candidate of the instance the
    /// title declined is passed over by the step itself, never given).
    Other,
    /// A procedural candidate, or one that does not resolve to a leaf of the
    /// title's: the walk cannot go on driven.
    Anomaly,
}

/// What a box test of a driven lane walk answers ([`native_box`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NatBox {
    /// The title's own box test, from the origin.
    Own,
    /// Four [`NONE`]: no child.
    Nothing,
    /// The candidate's instance and the top level's root pointer, then two
    /// [`NONE`].
    Instance,
    /// The candidate's leaf and the bottom level's root pointer, then two
    /// [`NONE`].
    Leaf,
}

/// A driven walk's box test: what it answers, the state it leaves the lane
/// in and what it asks of the card ([`native_box`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct NatStep {
    /// The four result dwords.
    pub answer: NatBox,
    /// The lane's state after the test.
    pub state: u32,
    /// The test takes a step of the card's (`next` is read only then).
    pub steps: bool,
    /// The candidate at hand is committed before the step.
    pub commit: bool,
    /// The candidate's instance is passed over from here on.
    pub skip: bool,
}

/// The box test of a lane walk the card drives, as a table: the lane's
/// `state`, where its node is against the top level's root (`at_root`) and
/// the bottom level's (`at_bottom`; a node that is both counts as the top
/// level's), in `START` whether the first test traced (`traced`), `arrived`
/// the [`arrived`] of the extents at a root of the instance the title is in,
/// the card's step (`next`, read only where the test steps), and `checking`
/// (check native: the walk goes on as the title's own once the card has no
/// more candidates, [`NAT_AFTER`]).
///
/// ```text
/// START   not traced                    Own, OWN
///         traced, step at the root      candidate: Instance, ENTER (skip: no)
///                                       none: Nothing, DONE (checking: Own, AFTER)
///                                       anomaly: Own, OWN
/// TOP     at the root                   Instance, ENTER
/// ENTER   at the bottom level's root    Leaf, LEAF
///         at the root                   the title would not enter: skip, step as START's
/// LEAF    at either root                (arrived: commit) step; at the bottom level's root
///                                       Same: Leaf, LEAF; Other: Nothing, TOP;
///                                       none: Nothing, DONE; anomaly: Nothing, OWN;
///                                       at the root as START's
/// DONE    at the root, checking         Own, AFTER
///         else                          Nothing, DONE
/// OWN, AFTER                            Own, same state
/// anything else (a node not sent to)    Own, OWN
/// ```
///
/// The walk never infers a miss from anything but `Proceed` returning false
/// ([`NAT_DONE`] is reached only so).
pub fn native_box(state: u32, at_root: bool, at_bottom: bool, traced: bool, arrived: bool, next: NatNext, checking: bool) -> NatStep {
    // (a node that is both roots is the top level's)
    let at_bottom = at_bottom && !at_root;
    let quiet = |answer: NatBox, state: u32| NatStep { answer, state, steps: false, commit: false, skip: false };
    // After a step of the card's: `root` the test is at the top level's root
    // (the trace's own at START), `back` it is at a root of the instance the
    // title is inside, so a candidate of it is its next leaf.
    let stepped = |next: NatNext, root: bool, back: bool, commit: bool, skip: bool| {
        let (answer, state) = match next {
            NatNext::Same if back && !root => (NatBox::Leaf, NAT_LEAF),
            NatNext::Same | NatNext::Other if root => (NatBox::Instance, NAT_ENTER),
            NatNext::Same | NatNext::Other => (NatBox::Nothing, NAT_TOP),
            NatNext::None if root && checking => (NatBox::Own, NAT_AFTER),
            NatNext::None => (NatBox::Nothing, NAT_DONE),
            NatNext::Anomaly if root => (NatBox::Own, NAT_OWN),
            NatNext::Anomaly => (NatBox::Nothing, NAT_OWN),
        };
        NatStep { answer, state, steps: true, commit, skip }
    };
    match state {
        NAT_START if !traced => quiet(NatBox::Own, NAT_OWN),
        // (the first test is at the top level's root by construction: the
        // trace is of the row that holds it)
        NAT_START => stepped(next, true, false, false, false),
        NAT_TOP if at_root => quiet(NatBox::Instance, NAT_ENTER),
        NAT_ENTER if at_bottom => quiet(NatBox::Leaf, NAT_LEAF),
        NAT_ENTER if at_root => stepped(next, true, false, false, true),
        NAT_LEAF if at_root || at_bottom => stepped(next, at_root, true, arrived, false),
        NAT_DONE if at_root && checking => quiet(NatBox::Own, NAT_AFTER),
        NAT_DONE => quiet(NatBox::Nothing, NAT_DONE),
        NAT_OWN | NAT_AFTER => quiet(NatBox::Own, state),
        _ => quiet(NatBox::Own, NAT_OWN),
    }
}

/// What a triangle test of a driven lane walk answers ([`native_triangle`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NatTriangle {
    /// The title's own test.
    Own,
    /// The answer made from the card's distance, barycentrics and face
    /// (`native-card`): `(s*t, s, s*u, s*v)`, `s` +1.0 for a front face, else
    /// -1.0.
    Card,
    /// [`MISS`].
    Miss,
}

/// The triangle test of a lane walk the card drives: `handed` is the test of
/// the leaf's node, the half the card presented, in [`NAT_LEAF`]; `card`
/// the mode that answers it from the card. The other half of a pair is a
/// miss: the title tests a pair's second triangle itself after the first,
/// and the card presents each triangle on its own.
pub fn native_triangle(state: u32, handed: bool, card: bool) -> NatTriangle {
    match state {
        NAT_START | NAT_OWN | NAT_AFTER => NatTriangle::Own,
        NAT_LEAF if handed => {
            if card { NatTriangle::Card } else { NatTriangle::Own }
        }
        _ => NatTriangle::Miss,
    }
}

/// How far the title's barycentrics of the triangle the card hit may be
/// from the card's and still be the same ([`uv_off`]): far coarser than
/// either side's rounding, far finer than a vertex order that differs,
/// which is the question it answers (the vertices dword 15 has I and J
/// weigh).
pub const UV_SLACK: f32 = 1.0 / 1024.0;

/// Whether the title's distance `t` to the triangle the card hit at `card`
/// is off: further from it than the slack the guided walk gives the card's
/// hit either way ([`hw_start`], [`hw_end`]), `card * HW_START_SLACK +
/// HW_START_NEAR`. A NaN is off, and so is the title's miss (+infinity).
/// (A multiply, an add, a subtraction and an absolute value, in this
/// order: `emit/guide.rs` writes the same.)
#[allow(clippy::neg_cmp_op_on_partial_ord)]
pub fn hit_t_off(t: f32, card: f32) -> bool {
    let slack = card * HW_START_SLACK + HW_START_NEAR;
    // (unordered: a NaN on either side is off)
    !((t - card).abs() <= slack)
}

/// Whether the title's barycentrics `i`, `j` (its numerators over its
/// denominator) are off from the card's `u`, `v`
/// (`CommittedTriangleBarycentrics`, which weigh the input triangle's
/// second and third vertices, as the title's I and J do by the module's
/// doc): either one further than [`UV_SLACK`], a NaN included.
#[allow(clippy::neg_cmp_op_on_partial_ord)]
pub fn uv_off(i: f32, j: f32, u: f32, v: f32) -> bool {
    !((i - u).abs() <= UV_SLACK) || !((j - v).abs() <= UV_SLACK)
}

/// Whether the title's face of the triangle the card hit and the card's
/// disagree: the title's denominator `den` is positive for a triangle
/// clockwise from the ray's origin in a left-handed system (the module's
/// doc), which is what DXR calls front facing (`front`,
/// `CommittedTriangleFrontFace`) for an instance without
/// `TRIANGLE_FRONT_COUNTERCLOCKWISE`. No RayQuery call reads an instance's
/// flags, and the title's records seen never set that one (`victory-gpu`'s
/// `InstanceRecord`: 0x08 and 0x09); an instance that did would count off
/// on every hit of its.
pub fn facing_off(den: f32, front: bool) -> bool {
    (den > 0.0) != front
}

/// What a triangle the ray misses returns.
pub const MISS: [f32; 4] = [f32::INFINITY, 1.0, 0.0, 0.0];

/// The triangle test: the hit distance's numerator, the denominator, and
/// the numerators of the weights of vertices 1 and 2; [`MISS`] otherwise.
/// Watertight: the vertices are sheared so the ray runs along its largest
/// axis, and the signs of the three edge functions decide, so a ray
/// between two triangles that share an edge cannot miss both. Any NaN
/// misses, and so does a triangle seen edge-on.
pub fn triangle(p: &[[f32; 3]; 3], ray: &Ray) -> [f32; 4] {
    let d = ray.direction;
    let size = d.map(f32::abs);
    // The largest axis, and the other two in an order that keeps the
    // triangle's winding.
    let kz = if size[0] >= size[1] {
        if size[0] >= size[2] { 0 } else { 2 }
    } else if size[1] >= size[2] {
        1
    } else {
        2
    };
    let (mut kx, mut ky) = ((kz + 1) % 3, (kz + 2) % 3);
    if d[kz] < 0.0 {
        std::mem::swap(&mut kx, &mut ky);
    }
    let sz = ray.inverse[kz];
    let (sx, sy) = (d[kx] * sz, d[ky] * sz);
    let sheared = |v: &[f32; 3]| {
        let r = [
            v[0] - ray.origin[0],
            v[1] - ray.origin[1],
            v[2] - ray.origin[2],
        ];
        (r[kx] - sx * r[kz], r[ky] - sy * r[kz], sz * r[kz])
    };
    let (ax, ay, az) = sheared(&p[0]);
    let (bx, by, bz) = sheared(&p[1]);
    let (cx, cy, cz) = sheared(&p[2]);
    let u = cx * by - cy * bx;
    let v = ax * cy - ay * cx;
    let w = bx * ay - by * ax;
    let behind = u < 0.0 || v < 0.0 || w < 0.0;
    let before = u > 0.0 || v > 0.0 || w > 0.0;
    let det = u + (v + w);
    let t = (u * az + v * bz) + w * cz;
    let ahead = det > 0.0 && t >= 0.0 || det < 0.0 && t <= 0.0;
    if !(behind && before) && ahead {
        [t, det, v, w]
    } else {
        MISS
    }
}

/// A 16-bit float as a 32-bit one (exact).
pub fn half_to_f32(h: u16) -> f32 {
    let sign = u32::from(h >> 15) << 31;
    let (exponent, mantissa) = (u32::from(h >> 10 & 0x1f), u32::from(h & 0x3ff));
    let bits = match exponent {
        0 if mantissa == 0 => sign,
        0 => {
            // Subnormal: normalise.
            let shift = mantissa.leading_zeros() - 21;
            sign | (113 - shift) << 23 | (mantissa << shift & 0x3ff) << 13
        }
        0x1f => sign | 0xff << 23 | mantissa << 13,
        e => sign | (e + 112) << 23 | mantissa << 13,
    };
    f32::from_bits(bits)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// An empty slot's inverted infinite bounds do not come before the
    /// children a ray enters (after DexNom/VIctory bc3cd4b0).
    #[test]
    fn an_empty_slot_is_never_entered() {
        let inside = |x: f32| [x - 1.0, -1.0, -1.0, x + 1.0, 1.0, 1.0];
        let (up, down) = (f32::INFINITY, f32::NEG_INFINITY);
        let bounds = [inside(30.0), [up, up, up, down, down, down], inside(10.0), [up, up, up, down, down, down]];
        let ray = Ray::new([0.0; 3], [1.0, 0.0, 0.0], 100.0);
        assert_eq!(boxes(&[8, NONE, 16, NONE], &bounds, &ray, true), [16, 8, NONE, NONE]);
    }

    /// The smallest 16-bit float not below `x` (`up`) or not above it.
    pub(crate) fn f32_to_half(x: f32, up: bool) -> u16 {
        let mut best: Option<u16> = None;
        for h in 0..=0xffffu16 {
            let f = half_to_f32(h);
            if f.is_nan() || if up { f < x } else { f > x } {
                continue;
            }
            best = match best {
                Some(b) if (half_to_f32(b) - x).abs() <= (f - x).abs() => Some(b),
                _ => Some(h),
            };
        }
        best.expect("a half")
    }

    /// A 32-bit box node.
    pub(crate) fn box32(children: [u32; 4], boxes: [[f32; 6]; 4]) -> [u32; 28] {
        let mut w = [0u32; 28];
        w[..4].copy_from_slice(&children);
        for (b, bx) in boxes.iter().enumerate() {
            for (k, x) in bx.iter().enumerate() {
                w[4 + 6 * b + k] = x.to_bits();
            }
        }
        w
    }

    /// A 16-bit box node holding `boxes` rounded outward.
    pub(crate) fn box16(children: [u32; 4], boxes: [[f32; 6]; 4]) -> [u32; 28] {
        let mut w = [0u32; 28];
        w[..4].copy_from_slice(&children);
        for (b, bx) in boxes.iter().enumerate() {
            for (k, x) in bx.iter().enumerate() {
                let half = 6 * b + k;
                let h = if x.is_nan() {
                    0x7e00
                } else {
                    f32_to_half(*x, k >= 3)
                };
                w[4 + half / 2] |= u32::from(h) << (16 * (half % 2));
            }
        }
        w
    }

    /// A triangle node: up to five vertices, and the dword at byte 60.
    pub(crate) fn triangles(vertices: &[[f32; 3]], id: u32) -> [u32; 28] {
        let mut w = [0u32; 28];
        for (n, v) in vertices.iter().enumerate() {
            for (c, x) in v.iter().enumerate() {
                w[3 * n + c] = x.to_bits();
            }
        }
        w[15] = id;
        w
    }

    const UNIT: [f32; 6] = [-1.0, -1.0, -1.0, 1.0, 1.0, 1.0];

    fn moved(b: [f32; 6], by: [f32; 3]) -> [f32; 6] {
        std::array::from_fn(|k| b[k] + by[k % 3])
    }

    const OFF: [f32; 6] = [f32::NAN; 6];

    #[test]
    fn node_pointers_name_64_byte_nodes_past_the_descriptors_base() {
        // The 64-bit form as the title uses it: base 0, the structure's
        // address folded into the pointer.
        let structure = 0x12_3456_7800u64;
        let pointer = (structure >> 8 << 5) + (0x40 >> 3 | 5);
        assert_eq!(kind(pointer), 5);
        assert_eq!(node_address(0, BOX_SORT, pointer), structure + 0x40);
        // The 32-bit form: the base in the descriptor.
        let word0 = (structure >> 8) as u32;
        let word1 = (structure >> 40) as u32 | BOX_SORT;
        assert_eq!(
            node_address(word0, word1, 0x1000 >> 3 | 4),
            structure + 0x1000
        );
        // A base past 4 GiB of 256-byte units.
        assert_eq!(node_address(0, 0x8000_0001, 8), (1 << 40) + 64);
    }

    #[test]
    fn halves_convert_exactly() {
        assert_eq!(half_to_f32(0x3c00), 1.0);
        assert_eq!(half_to_f32(0xc000), -2.0);
        assert_eq!(half_to_f32(0x7c00), f32::INFINITY);
        assert_eq!(half_to_f32(0x0001), 2f32.powi(-24));
        assert_eq!(half_to_f32(0x03ff), 1023.0 * 2f32.powi(-24));
        assert_eq!(half_to_f32(0x7bff), 65504.0);
        assert!(half_to_f32(0x7e00).is_nan());
        assert_eq!(half_to_f32(0x8000).to_bits(), 0x8000_0000);
        // Outward rounding of the test helper.
        assert!(half_to_f32(f32_to_half(0.1, true)) >= 0.1);
        assert!(half_to_f32(f32_to_half(0.1, false)) <= 0.1);
    }

    #[test]
    fn boxes_are_returned_nearest_first_and_misses_last() {
        let children = [0x105, 0x20c, 0x304, 0x400];
        // Along +x from the origin: boxes at x = 30, 10, (off axis), 20.
        let node = box32(
            children,
            [
                moved(UNIT, [30.0, 0.0, 0.0]),
                moved(UNIT, [10.0, 0.0, 0.0]),
                moved(UNIT, [10.0, 5.0, 0.0]),
                moved(UNIT, [20.0, 0.0, 0.0]),
            ],
        );
        let ray = Ray::new([0.0; 3], [1.0, 0.0, 0.0], 1000.0);
        assert_eq!(intersect(&node, 5, &ray, true), [0x20c, 0x400, 0x105, NONE]);
        // Without sorting: child order, the miss in its place.
        assert_eq!(
            intersect(&node, 5, &ray, false),
            [0x105, 0x20c, NONE, 0x400]
        );
        // The extent cuts the far ones off (entered at 9, 19, 29).
        let short = Ray {
            extent: 19.5,
            ..ray
        };
        assert_eq!(
            intersect(&node, 5, &short, true),
            [0x20c, 0x400, NONE, NONE]
        );
        // An entry exactly at the extent is no hit.
        let exact = Ray {
            extent: 19.0,
            ..ray
        };
        assert_eq!(intersect(&node, 5, &exact, true), [0x20c, NONE, NONE, NONE]);
        // Backwards: nothing.
        let back = Ray::new([0.0; 3], [-1.0, 0.0, 0.0], 1000.0);
        assert_eq!(intersect(&node, 5, &back, true), [NONE; 4]);
    }

    #[test]
    fn a_ray_starting_inside_a_box_enters_it_at_its_origin() {
        let node = box32(
            [8, 16, NONE, NONE],
            [UNIT, moved(UNIT, [3.0, 0.0, 0.0]), OFF, OFF],
        );
        let ray = Ray::new([0.0; 3], [1.0, 0.0, 0.0], 100.0);
        // Box 0 is entered at -1 (behind the origin), box 1 at 2.
        assert_eq!(intersect(&node, 5, &ray, true), [8, 16, NONE, NONE]);
        // Even with a tiny extent the box around the origin is a hit.
        let tiny = Ray {
            extent: 1e-6,
            ..ray
        };
        assert_eq!(intersect(&node, 5, &tiny, true), [8, NONE, NONE, NONE]);
    }

    #[test]
    fn axis_aligned_rays_and_origins_on_a_face_make_no_nan() {
        let node = box32([8, 16, 24, 32], [UNIT, OFF, OFF, OFF]);
        // Direction components of 0: the inverse is infinite.
        let ray = Ray::new([-5.0, -1.0, 0.0], [1.0, 0.0, 0.0], 100.0);
        assert!(ray.inverse[1].is_infinite());
        // The origin lies in the plane of the box's -y face: (-1 - -1) x inf
        // would be a NaN; with the inverse held finite it is 0, and the ray
        // running along the face is inside.
        assert_eq!(intersect(&node, 5, &ray, true), [8, NONE, NONE, NONE]);
        // Along the +y face it is outside: the face's plane is left at 0
        // and the box is entered at 4 (as the public emulation has it).
        let top = Ray::new([-5.0, 1.0, 0.0], [1.0, 0.0, 0.0], 100.0);
        assert_eq!(intersect(&node, 5, &top, true), [NONE; 4]);
        let outside = Ray::new([-5.0, 1.5, 0.0], [1.0, 0.0, 0.0], 100.0);
        assert_eq!(intersect(&node, 5, &outside, true), [NONE; 4]);
        // -0 gives -infinity.
        let minus = Ray::new([-5.0, 0.5, 0.0], [1.0, -0.0, 0.0], 100.0);
        assert_eq!(minus.inverse[1], f32::NEG_INFINITY);
        assert_eq!(intersect(&node, 5, &minus, true), [8, NONE, NONE, NONE]);
    }

    #[test]
    fn a_box_switched_off_and_a_missing_child_return_none() {
        let node = box32(
            [8, NONE, 24, 32],
            [UNIT, UNIT, [f32::NAN, -1.0, -1.0, 1.0, 1.0, 1.0], OFF],
        );
        let ray = Ray::new([-5.0, 0.0, 0.0], [1.0, 0.0, 0.0], 100.0);
        // Child 1 is hit but is not there: its pointer is what "none" is.
        assert_eq!(intersect(&node, 5, &ray, true), [8, NONE, NONE, NONE]);
    }

    #[test]
    fn equal_distances_keep_child_order() {
        let node = box32([8, 16, 24, 32], [UNIT; 4]);
        let ray = Ray::new([-5.0, 0.0, 0.0], [1.0, 0.0, 0.0], 100.0);
        assert_eq!(intersect(&node, 5, &ray, true), [8, 16, 24, 32]);
    }

    #[test]
    fn half_float_boxes_test_like_their_widened_values() {
        let boxes = [
            moved(UNIT, [30.0, 0.1, 0.0]),
            moved(UNIT, [10.0, 0.0, 0.3]),
            moved(UNIT, [10.0, 5.0, 0.0]),
            moved(UNIT, [20.7, 0.0, 0.0]),
        ];
        let children = [0x105, 0x20c, 0x304, 0x400];
        let node = box16(children, boxes);
        let wide = boxes16(&node);
        for (w, b) in wide.iter().zip(&boxes) {
            for k in 0..3 {
                assert!(w[k] <= b[k] && w[3 + k] >= b[3 + k], "rounded outward");
            }
        }
        let ray = Ray::new([0.0; 3], [1.0, 0.0, 0.0], 1000.0);
        assert_eq!(intersect(&node, 4, &ray, true), [0x20c, 0x400, 0x105, NONE]);
        assert_eq!(
            intersect(&node, 4, &ray, true),
            intersect(&box32(children, wide), 5, &ray, true)
        );
    }

    /// The hit a result describes: distance, I, J, front face.
    fn hit(r: [u32; 4]) -> Option<(f32, f32, f32, bool)> {
        let [t, det, i, j] = r.map(f32::from_bits);
        (t != f32::INFINITY).then(|| (t / det, i / det, j / det, det > 0.0))
    }

    /// Clockwise seen from the origin looking down +z in a left-handed
    /// system (x right, y up): the front face.
    const TRIANGLE: [[f32; 3]; 3] = [[0.0, 2.0, 5.0], [2.0, -2.0, 5.0], [-2.0, -2.0, 5.0]];

    #[test]
    fn a_triangle_returns_distance_and_weights_over_one_denominator() {
        let node = triangles(&TRIANGLE, 9);
        let ray = Ray::new([0.0; 3], [0.0, 0.0, 1.0], 100.0);
        let (t, i, j, front) = hit(intersect(&node, 0, &ray, true)).expect("a hit");
        assert_eq!(t, 5.0);
        // (0, 0) = 0.5 v0 + 0.25 v1 + 0.25 v2.
        assert_eq!((i, j), (0.25, 0.25));
        assert!(front);
        // Near vertex 1: I near 1.
        let ray = Ray::new([1.75, -1.75, 0.0], [0.0, 0.0, 1.0], 100.0);
        let (_, i, j, _) = hit(intersect(&node, 0, &ray, true)).expect("a hit");
        assert!(i > 0.85 && j < 0.1, "{i} {j}");
        // From behind: the same weights, the back face.
        let ray = Ray::new([0.0, 0.0, 10.0], [0.0, 0.0, -1.0], 100.0);
        let (t, i, j, front) = hit(intersect(&node, 0, &ray, true)).expect("a hit");
        assert_eq!((t, i, j, front), (5.0, 0.25, 0.25, false));
        // An unnormalised direction: the distance is in its units.
        let ray = Ray::new([0.0; 3], [0.0, 0.0, 4.0], 100.0);
        assert_eq!(hit(intersect(&node, 0, &ray, true)).unwrap().0, 1.25);
    }

    #[test]
    fn a_triangle_is_missed_beside_behind_and_edge_on() {
        let node = triangles(&TRIANGLE, 9);
        let miss = MISS.map(f32::to_bits);
        // Beside it.
        let ray = Ray::new([3.0, 0.0, 0.0], [0.0, 0.0, 1.0], 100.0);
        assert_eq!(intersect(&node, 0, &ray, true), miss);
        // It lies behind the origin.
        let ray = Ray::new([0.0, 0.0, 6.0], [0.0, 0.0, 1.0], 100.0);
        assert_eq!(intersect(&node, 0, &ray, true), miss);
        // In its plane.
        let ray = Ray::new([-5.0, 0.0, 5.0], [1.0, 0.0, 0.0], 100.0);
        assert_eq!(intersect(&node, 0, &ray, true), miss);
        // A triangle with no area.
        let flat = triangles(&[[0.0, 0.0, 5.0], [1.0, 1.0, 5.0], [2.0, 2.0, 5.0]], 9);
        let ray = Ray::new([1.0, 1.0, 0.0], [0.0, 0.0, 1.0], 100.0);
        assert_eq!(intersect(&flat, 0, &ray, true), miss);
        // A vertex that is not a number, a direction of zero.
        let nan = triangles(&[[f32::NAN, 2.0, 5.0], TRIANGLE[1], TRIANGLE[2]], 9);
        let ray = Ray::new([0.0; 3], [0.0, 0.0, 1.0], 100.0);
        assert_eq!(intersect(&nan, 0, &ray, true), miss);
        let still = Ray::new([0.0; 3], [0.0; 3], 100.0);
        assert_eq!(intersect(&node, 0, &still, true), miss);
        // The extent is the program's to test: a far triangle is a hit.
        let short = Ray::new([0.0; 3], [0.0, 0.0, 1.0], 1.0);
        assert!(hit(intersect(&node, 0, &short, true)).is_some());
    }

    #[test]
    fn a_ray_through_a_shared_edge_misses_neither_triangle() {
        // Two triangles of a quad sharing the diagonal, wound alike.
        let quad = [
            [-1.0, -1.0, 4.0],
            [-1.0, 1.0, 4.0],
            [1.0, 1.0, 4.0],
            [1.0, -1.0, 4.0],
        ];
        let first = triangles(&[quad[0], quad[1], quad[2]], 9);
        let second = triangles(&[quad[0], quad[2], quad[3]], 9);
        // A fan of rays crossing the diagonal, some exactly on it.
        for n in -40..=40 {
            let x = n as f32 / 64.0;
            for (ox, oy) in [(x, x), (x, x + 1.0 / 1024.0), (x + 1.0 / 1024.0, x)] {
                for d in [[0.0, 0.0, 1.0], [0.125, -0.0625, 1.0], [0.25, 0.5, 2.0]] {
                    // Aim at (ox, oy, 4).
                    let s = 4.0 / d[2];
                    let ray = Ray::new([ox - d[0] * s, oy - d[1] * s, 0.0], d, 100.0);
                    let a = hit(intersect(&first, 0, &ray, true));
                    let b = hit(intersect(&second, 0, &ray, true));
                    assert!(
                        a.is_some() || b.is_some(),
                        "a hole at {ox} {oy} along {d:?}"
                    );
                    for h in [a, b].into_iter().flatten() {
                        assert!((h.0 - s).abs() < 1e-5 && h.3, "{h:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn the_id_dword_says_which_vertices_the_weights_belong_to() {
        // What the title's builder does with an input triangle (a, b, c)
        // and an id byte: a at the vertex neither field names, b at I's,
        // c at J's.
        let [a, b, c] = TRIANGLE;
        let ray = Ray::new([0.5, -0.25, 0.0], [0.0, 0.0, 1.0], 100.0);
        let plain = intersect(&triangles(&[a, b, c], 9), 0, &ray, true);
        for (i, j) in [(1u32, 2u32), (2, 0), (0, 1), (2, 1), (0, 2), (1, 0)] {
            let mut stored = [[0f32; 3]; 3];
            stored[(3 - i - j) as usize] = a;
            stored[i as usize] = b;
            stored[j as usize] = c;
            let node = triangles(&stored, i | j << 2);
            assert_eq!(intersect(&node, 0, &ray, true), plain, "I {i} J {j}");
        }
        // The higher bits of the byte (opaque and the like) change nothing.
        let node = triangles(&[a, b, c], 9 | 0x80);
        assert_eq!(intersect(&node, 0, &ray, true), plain);
    }

    #[test]
    fn triangles_one_to_three_take_their_vertices_and_their_id_byte() {
        let [a, b, c] = TRIANGLE;
        let far = [50.0, 50.0, 50.0];
        let ray = Ray::new([0.5, -0.25, 0.0], [0.0, 0.0, 1.0], 100.0);
        let plain = intersect(&triangles(&[a, b, c], 9), 0, &ray, true);
        for k in 1..4u32 {
            // Triangle k's vertices 0, 1, 2 are the node's `TRIANGLE_VERTICES[k]`.
            let mut vertices = [far; 5];
            let at = TRIANGLE_VERTICES[k as usize];
            vertices[at[0] as usize] = a;
            vertices[at[1] as usize] = b;
            vertices[at[2] as usize] = c;
            // Triangle 0's byte would be malformed here; only byte k counts.
            let node = triangles(&vertices, 9 << (8 * k));
            assert_eq!(intersect(&node, k, &ray, true), plain, "triangle {k}");
        }
        // A pair as the title's builder stores it: the second triangle's
        // own vertex at node vertex 3, named by I.
        let d = [2.0, 2.0, 5.0];
        // Input triangles (a, b, c) and (a, d, b): they share a and b.
        let node = triangles(&[a, b, c, d], 9 | (1 | 2 << 2) << 8);
        // Triangle 1 = node vertices (1, 3, 2) = (b, d, c) as vertices 0, 1, 2.
        let got = triangle_vertices(&node, 1);
        assert_eq!(got, [b, d, c]);
    }

    #[test]
    fn instances_and_procedural_nodes_return_all_ones() {
        // As the hardware (AMD GPURT IntersectCommon.hlsl: "User defined
        // node. HW returns -1"): the traversal handles such a node itself.
        let node = triangles(&TRIANGLE, 9);
        let ray = Ray::new([0.0; 3], [0.0, 0.0, 1.0], 100.0);
        for k in [6, 7] {
            assert_eq!(intersect(&node, k, &ray, true), [u32::MAX; 4]);
        }
    }

    #[test]
    fn the_largest_axis_and_its_sign_do_not_change_the_answer() {
        // The same triangle and ray turned so the ray's largest axis is each
        // of the three, forwards and backwards. Both turns are rotations,
        // so the facing stays.
        let turn = |v: [f32; 3], axis: usize, flip: bool| {
            let mut r = v;
            for _ in 0..axis {
                r = [r[2], r[0], r[1]];
            }
            if flip {
                // Half a turn about the axis after the largest one's next.
                let largest = (2 + axis) % 3;
                r[largest] = -r[largest];
                r[(largest + 1) % 3] = -r[(largest + 1) % 3];
            }
            r
        };
        let ray = Ray::new([0.25, -0.5, 0.0], [0.0625, 0.125, 1.0], 100.0);
        let base = hit(triangle(&TRIANGLE, &ray).map(f32::to_bits)).expect("a hit");
        for axis in 0..3 {
            for flip in [false, true] {
                let p = TRIANGLE.map(|v| turn(v, axis, flip));
                let r = Ray::new(
                    turn(ray.origin, axis, flip),
                    turn(ray.direction, axis, flip),
                    100.0,
                );
                let h = hit(triangle(&p, &r).map(f32::to_bits)).expect("a hit");
                assert!((h.0 - base.0).abs() < 1e-5, "{axis} {flip}: {h:?} {base:?}");
                assert!((h.1 - base.1).abs() < 1e-5 && (h.2 - base.2).abs() < 1e-5);
                assert_eq!(h.3, base.3, "facing, axis {axis} flip {flip}");
            }
        }
    }

    /// Repeatable numbers for the bound's tests.
    struct Draw(u64);

    impl Draw {
        /// A float in [lo, hi).
        fn float(&mut self, lo: f32, hi: f32) -> f32 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let unit = (self.0 >> 40) as f32 / (1u64 << 24) as f32;
            lo + (hi - lo) * unit
        }
    }

    #[test]
    fn the_hardware_start_is_below_the_distance_and_never_negative() {
        assert_eq!(hw_start(0.0), 0.0);
        assert_eq!(hw_start(HW_START_NEAR / 2.0), 0.0, "near the origin the walk begins at it");
        for t in [0.01f32, 0.5, 1.0, 3.0, 100.0, 12_345.0, 1.0e7] {
            let s = hw_start(t);
            assert!(s >= 0.0 && s < t, "{t}: {s}");
            // (at least the slack's fraction below, less a rounding of t)
            assert!(s <= t - t * HW_START_SLACK + t * f32::EPSILON, "{t}: {s}");
            // the card's distance as much as 1.8e-7 past the console's nearest
            let card = t * (1.0 + 1.8e-7);
            assert!(hw_start(card) < t, "{t}");
        }
    }

    #[test]
    fn a_walk_from_zero_is_the_box_test_itself() {
        let mut d = Draw(7);
        let children = [8, 16, NONE, 32];
        for _ in 0..2000 {
            let bounds: [[f32; 6]; 4] = std::array::from_fn(|_| {
                let lo: [f32; 3] = std::array::from_fn(|_| d.float(-10.0, 10.0));
                std::array::from_fn(|k| if k < 3 { lo[k] } else { lo[k - 3] + d.float(0.0, 5.0) })
            });
            let ray = Ray::new(
                std::array::from_fn(|_| d.float(-12.0, 12.0)),
                std::array::from_fn(|_| d.float(-1.0, 1.0)),
                d.float(0.0, 40.0),
            );
            for sort in [false, true] {
                assert_eq!(boxes_from(&children, &bounds, &ray, sort, 0.0), boxes(&children, &bounds, &ray, sort));
            }
        }
    }

    /// A walk the card said misses enters no child at any box, sorted or
    /// not, from any start; a walk told nothing is the box test from its
    /// start exactly; and the two values are not the same number.
    #[test]
    fn a_walk_told_of_a_miss_enters_no_box_and_one_told_nothing_is_unchanged() {
        assert_ne!(GUIDE_NONE, GUIDE_MISS);
        assert_eq!(GUIDE_NONE, 0, "a walk starts told nothing (the variable's first value)");
        let mut d = Draw(13);
        let children = [8, 16, NONE, 32];
        let mut entered = 0;
        for n in 0..2000 {
            let bounds: [[f32; 6]; 4] = std::array::from_fn(|_| {
                let lo: [f32; 3] = std::array::from_fn(|_| d.float(-10.0, 10.0));
                std::array::from_fn(|k| if k < 3 { lo[k] } else { lo[k - 3] + d.float(0.0, 5.0) })
            });
            // (aimed at one box's middle, so most rays enter one)
            let origin: [f32; 3] = std::array::from_fn(|_| d.float(-12.0, 12.0));
            let aim = bounds[n % 4];
            let direction = std::array::from_fn(|a| (aim[a] + aim[3 + a]) / 2.0 - origin[a]);
            let ray = Ray::new(origin, direction, d.float(1.0, 40.0));
            let from = d.float(0.0, 0.5);
            for sort in [false, true] {
                let walked = boxes_from(&children, &bounds, &ray, sort, from);
                assert_eq!(boxes_guided(GUIDE_NONE, &children, &bounds, &ray, sort, from), walked);
                assert_eq!(boxes_guided(GUIDE_MISS, &children, &bounds, &ray, sort, from), [NONE; 4]);
                entered += usize::from(walked != [NONE; 4]);
            }
        }
        // (the rays must enter boxes, or a miss's answer proves nothing)
        assert!(entered > 500, "{entered}");
    }

    /// The bound's promise: a box holding a point the ray reaches at `t` is
    /// still entered from [`hw_start`] of the card's distance to that point
    /// (as much as 1.8e-7 of it farther), and the children kept come in the
    /// order the box test without a bound gives them.
    #[test]
    fn every_box_the_ray_meets_from_the_hardware_start_is_kept() {
        let mut d = Draw(11);
        let children = [8, 16, 24, 32];
        let mut kept_by_bound = 0;
        let mut left_out = 0;
        for _ in 0..20_000 {
            let bounds: [[f32; 6]; 4] = std::array::from_fn(|_| {
                let lo: [f32; 3] = std::array::from_fn(|_| d.float(-50.0, 50.0));
                std::array::from_fn(|k| if k < 3 { lo[k] } else { lo[k - 3] + d.float(0.01, 20.0) })
            });
            // A point in box `n` and a ray from far off that reaches it at
            // t = 1 / scale.
            let n = (d.float(0.0, 4.0) as usize).min(3);
            let b = bounds[n];
            // (inside, off its faces: the rounding of the ray's own
            // arithmetic must not take the point out of it)
            let point: [f32; 3] = std::array::from_fn(|a| b[a] + (b[3 + a] - b[a]) * d.float(0.05, 0.95));
            let origin: [f32; 3] = std::array::from_fn(|_| d.float(-200.0, 200.0));
            let scale = d.float(0.05, 4.0);
            let direction: [f32; 3] = std::array::from_fn(|a| (point[a] - origin[a]) * scale);
            let t = 1.0 / scale;
            let ray = Ray::new(origin, direction, t * d.float(1.0, 3.0) + 1.0);
            let from = hw_start(t * (1.0 + 1.8e-7));
            for sort in [false, true] {
                let all = boxes(&children, &bounds, &ray, sort);
                let bound = boxes_from(&children, &bounds, &ray, sort, from);
                assert!(all.contains(&children[n]), "the box test keeps the box the point is in");
                assert!(bound.contains(&children[n]), "box {n} of {bounds:?}, ray {ray:?}, from {from}");
                // The children kept are those of the test without a bound,
                // in its order: sorted, the others moved to the end; in
                // child order, each where it was.
                let kept: Vec<u32> = bound.iter().copied().filter(|&c| c != NONE).collect();
                let order: Vec<u32> = all.iter().copied().filter(|c| kept.contains(c)).collect();
                assert_eq!(kept, order, "{bounds:?} {ray:?} {from}");
                if sort {
                    assert!(bound[kept.len()..].iter().all(|&c| c == NONE));
                } else {
                    assert!((0..4).all(|i| bound[i] == all[i] || bound[i] == NONE));
                }
                left_out += all.iter().filter(|&&c| c != NONE).count() - kept.len();
                kept_by_bound += kept.len();
            }
        }
        // (the bound leaves boxes out, or it would be worth nothing)
        assert!(left_out > 500, "left out {left_out}, kept {kept_by_bound}");
    }

    /// The guided walk's end lies past the card's distance as far as its
    /// start lies before it: `hw_start(t) <= t <= hw_end(t)`, the end past
    /// the console's hit the card is up to 1.8e-7 short of, and NaN only
    /// for a NaN.
    #[test]
    fn the_guided_end_is_past_the_distance_as_the_start_is_before_it() {
        assert_eq!(hw_end(0.0), HW_START_NEAR);
        for t in [0.0f32, 1.0e-6, 0.01, 0.5, 1.0, 3.0, 100.0, 12_345.0, 1.0e7, 1.0e30] {
            let (s, e) = (hw_start(t), hw_end(t));
            assert!(s <= t && t < e, "{t}: {s} {e}");
            // (at least the slack's fraction past, less a rounding of t)
            assert!(e >= t + t * HW_START_SLACK - t * f32::EPSILON, "{t}: {e}");
            // the card's distance as much as 1.8e-7 short of the console's
            assert!(hw_end(t * (1.0 - 1.8e-7)) > t, "{t}");
        }
        assert!(hw_end(f32::NAN).is_nan());
    }

    /// An instance's pointer: its 128-byte node's 64-byte step from the
    /// header, kind 6; none past 32 bits.
    #[test]
    fn an_instances_pointer_is_its_nodes_step_of_kind_six() {
        assert_eq!(instance_child(0, 0), Some(6));
        assert_eq!(instance_child(0x1000, 0), Some((0x1000 >> 6 << 3) | 6));
        assert_eq!(instance_child(0x1000, 3), Some(((0x1000 + 3 * 128) >> 6 << 3) | 6));
        // (each instance two steps of 64 bytes on: 16 in pointer units)
        assert_eq!(instance_child(64, 5).map(|p| p - instance_child(64, 4).unwrap()), Some(16));
        assert_eq!(kind(u64::from(instance_child(192, 7).unwrap())), 6);
        // the last that fits, and the first that does not
        assert!(instance_child(u32::MAX - 127, 0).is_some());
        assert_eq!(instance_child(u32::MAX - 127, 1), None);
        assert_eq!(instance_child(0, u32::MAX / 128 + 1), None);
        assert_eq!(instance_child(u32::MAX, u32::MAX), None);
    }

    /// The extents the guided walk's tables are tried at, against the one the walk was guided
    /// with: past the card's end, at it (None: filled in with [`hw_end`] of 10), at the hit,
    /// NaN, and the extent the walk was guided with (nothing committed) inside the slack.
    const EXTENTS: [Option<(f32, f32)>; 5] = [Some((1000.0, 1000.0)), None, Some((10.0, 1000.0)), Some((f32::NAN, 1000.0)), Some((10.0, 10.0))];

    /// What a guided walk's box test counts is the step [`guide_box`] takes: entered where a
    /// walk with its instance goes inside, given the leaf where one is handed, done where it
    /// is done, and declined where a walk with its instance or inside it goes back to the
    /// bounded walk; at most one of them a test, and a guided step that is none stays inside.
    #[test]
    fn a_guided_walks_counts_are_the_steps_of_its_table() {
        let end = hw_end(10.0);
        let states = [GUIDE_NONE, GUIDE_MISS, GUIDE_ROOT, GUIDE_INSTANCE, GUIDE_INSIDE, GUIDE_DONE, 6, u32::MAX];
        for &state in &states {
            for (at_root, at_bottom) in [(false, false), (true, false), (false, true), (true, true)] {
                for has_leaf in [false, true] {
                    for (extent, kept) in EXTENTS.map(|e| e.unwrap_or((end, 1000.0))) {
                        let what = format!("state {state}, root {at_root}, bottom {at_bottom}, leaf {has_leaf}, extent {extent}, kept {kept}");
                        let got = guide_counted(state, at_root, at_bottom, has_leaf, extent, kept, end);
                        let (test, next) = guide_box(state, at_root, at_bottom, has_leaf, extent, kept, end, true);
                        let on = guide_box(state, at_root, at_bottom, has_leaf, extent, kept, end, false).0;
                        let guided = state == GUIDE_INSTANCE || state == GUIDE_INSIDE;
                        assert_eq!(got.entered, state == GUIDE_INSTANCE && next == GUIDE_INSIDE, "{what}");
                        assert_eq!(got.leaf_given, on == GuideBox::Leaf, "{what}");
                        assert_eq!(got.done, guided && next == GUIDE_DONE, "{what}");
                        assert_eq!(got.declined_instance, state == GUIDE_INSTANCE && next == GUIDE_NONE, "{what}");
                        assert_eq!(got.declined_triangle, state == GUIDE_INSIDE && next == GUIDE_NONE, "{what}");
                        // (at most one way a box test goes)
                        let ways = [got.entered, got.done, got.declined_instance, got.declined_triangle];
                        assert!(ways.iter().filter(|&&w| w).count() <= 1, "{what}: {got:?}");
                        // (a guided walk's test that is none of them stays inside, boxed in)
                        if guided && !ways.iter().any(|&w| w) {
                            assert_eq!((test, next), (GuideBox::Capped, GUIDE_INSIDE), "{what}");
                        }
                    }
                }
            }
        }
        // The walk the card's hit is the title's: entered, given the leaf, done.
        let given = GuideCounted { entered: true, leaf_given: true, ..GuideCounted::default() };
        assert_eq!(guide_counted(GUIDE_INSTANCE, false, true, true, 1000.0, 1000.0, end), given);
        assert_eq!(guide_counted(GUIDE_INSIDE, true, false, true, 10.0, 1000.0, end), GuideCounted { done: true, ..GuideCounted::default() });
        // The title takes the root before the instance: given up untested.
        assert!(guide_counted(GUIDE_INSTANCE, true, false, true, 1000.0, 1000.0, end).declined_instance);
        // Its any-hit code lets the triangle go.
        assert!(guide_counted(GUIDE_INSIDE, true, false, true, 1000.0, 1000.0, end).declined_triangle);
        // A ray that ends within the card's slack, its triangle let go: the extent it was
        // guided with is no commit, so a decline, not done.
        assert!(guide_counted(GUIDE_INSIDE, true, false, true, 10.0, 10.0, end).declined_triangle);
        // The guided part: from guided until done or declined.
        for &state in &states {
            assert_eq!(guide_visit(state), matches!(state, GUIDE_ROOT | GUIDE_INSTANCE | GUIDE_INSIDE), "state {state}");
        }
    }

    /// The title's answer at the triangle the card hit against the card's: a distance within
    /// the walk's slack, barycentrics within [`UV_SLACK`] and the same face are not off; a
    /// miss, a NaN, I and J the other way round or the other face are.
    #[test]
    fn the_titles_hit_is_held_against_the_cards() {
        for card in [0.0f32, 1.0, 37.5, 4000.0] {
            let slack = card * HW_START_SLACK + HW_START_NEAR;
            assert!(!hit_t_off(card, card), "{card}");
            assert!(!hit_t_off(card + slack * 0.5, card), "{card}");
            assert!(!hit_t_off(card - slack * 0.5, card), "{card}");
            assert!(hit_t_off(card + slack * 2.0, card), "{card}");
            assert!(hit_t_off(card - slack * 2.0, card), "{card}");
            // (the title's miss, and NaNs either side)
            assert!(hit_t_off(f32::INFINITY, card), "{card}");
            assert!(hit_t_off(f32::NAN, card), "{card}");
            assert!(hit_t_off(card, f32::NAN), "{card}");
        }
        assert!(!uv_off(0.25, 0.5, 0.25, 0.5));
        assert!(!uv_off(0.25 + UV_SLACK / 2.0, 0.5 - UV_SLACK / 2.0, 0.25, 0.5));
        assert!(uv_off(0.25 + UV_SLACK * 2.0, 0.5, 0.25, 0.5));
        assert!(uv_off(0.25, 0.5 - UV_SLACK * 2.0, 0.25, 0.5));
        // (I and J the other way round: what a vertex order that differs looks like)
        assert!(uv_off(0.5, 0.25, 0.25, 0.5));
        assert!(uv_off(f32::NAN, 0.5, 0.25, 0.5));
        assert!(uv_off(0.25, 0.5, 0.25, f32::NAN));
        assert!(!facing_off(2.0, true));
        assert!(!facing_off(-2.0, false));
        assert!(facing_off(2.0, false));
        assert!(facing_off(-2.0, true));
        // (edge-on, and a NaN, are not clockwise: the title's test misses those anyway)
        assert!(facing_off(0.0, true));
        assert!(facing_off(f32::NAN, true));
        // The title's own test, the reference's: a ray along +x meets the triangle
        // (y, z) = (-2, -2), (2, -2), (2, 2) at x = 5, at the card's distance, with a
        // denominator of one sign one way round and of the other the other way.
        let ray = Ray::new([0.0, 0.5, -0.5], [1.0, 0.0, 0.0], 100.0);
        let (a, b, c) = ([5.0f32, -2.0, -2.0], [5.0, 2.0, -2.0], [5.0, 2.0, 2.0]);
        let (one, other) = (triangle(&[a, b, c], &ray), triangle(&[a, c, b], &ray));
        assert!(one[1] != 0.0 && one[1].signum() == -other[1].signum(), "{one:?} {other:?}");
        assert!(!hit_t_off(one[0] / one[1], 5.0) && !hit_t_off(other[0] / other[1], 5.0), "{one:?} {other:?}");
        // (I and J weigh the second and third vertex: with those two swapped, so are I and J)
        let (i, j) = (one[2] / one[1], one[3] / one[1]);
        let (i2, j2) = (other[2] / other[1], other[3] / other[1]);
        assert!(!uv_off(i, j, j2, i2), "{one:?} {other:?}");
    }

    /// Every row of the guided walk's table ([`guide_box`]), counting or
    /// not, at the root, the bottom level's root and elsewhere, with a leaf
    /// and without, the title's hit at the card's, past it and NaN.
    #[test]
    fn a_guided_walks_box_tests_follow_its_table() {
        use GuideBox::*;
        let end = hw_end(10.0);
        let states = [GUIDE_NONE, GUIDE_MISS, GUIDE_ROOT, GUIDE_INSTANCE, GUIDE_INSIDE, GUIDE_DONE, 6, u32::MAX];
        // the states are told apart, and the first two are the miss end's
        assert_eq!((GUIDE_NONE, GUIDE_MISS), (0, 1));
        for (k, a) in states[..6].iter().enumerate() {
            assert!(states[k + 1..6].iter().all(|b| a != b));
        }
        let mut seen = crate::structure::Set::default();
        for &state in &states {
            for (at_root, at_bottom) in [(false, false), (true, false), (false, true), (true, true)] {
                for has_leaf in [false, true] {
                    for (extent, kept) in EXTENTS.map(|e| e.unwrap_or((end, 1000.0))) {
                        for counting in [false, true] {
                            let got = guide_box(state, at_root, at_bottom, has_leaf, extent, kept, end, counting);
                            let near = extent <= end && extent < kept;
                            let finished = if counting { Test } else { Done };
                            let want = match state {
                                GUIDE_MISS => (Miss, GUIDE_MISS),
                                GUIDE_ROOT if at_root => (Guided, GUIDE_INSTANCE),
                                GUIDE_INSTANCE if at_bottom => (if has_leaf { Leaf } else { Capped }, GUIDE_INSIDE),
                                GUIDE_INSTANCE | GUIDE_INSIDE if at_root && near => (finished, GUIDE_DONE),
                                GUIDE_INSTANCE | GUIDE_INSIDE if at_root => (Test, GUIDE_NONE),
                                GUIDE_INSIDE => (Capped, GUIDE_INSIDE),
                                GUIDE_DONE => (finished, GUIDE_DONE),
                                // NONE, ROOT away from the root, INSTANCE elsewhere, garbage
                                _ => (Test, GUIDE_NONE),
                            };
                            assert_eq!(got, want, "state {state}, root {at_root}, bottom {at_bottom}, leaf {has_leaf}, extent {extent}, kept {kept}, counting {counting}");
                            seen.insert(got.0);
                        }
                    }
                }
            }
        }
        assert_eq!(seen.len(), 6, "every box test is reached: {seen:?}");
        // The rows the walk takes when the card's hit is the title's: guided at the root,
        // handed the leaf, done at the root once its hit is in.
        assert_eq!(guide_box(GUIDE_ROOT, true, false, true, 1000.0, 1000.0, end, false), (Guided, GUIDE_INSTANCE));
        assert_eq!(guide_box(GUIDE_INSTANCE, false, true, true, 1000.0, 1000.0, end, false), (Leaf, GUIDE_INSIDE));
        assert_eq!(guide_box(GUIDE_INSIDE, true, false, true, 10.0, 1000.0, end, false), (Done, GUIDE_DONE));
        assert_eq!(guide_box(GUIDE_DONE, false, false, true, 10.0, 1000.0, end, false), (Done, GUIDE_DONE));
        // A decline (the title's hit not where the card's is) falls back to the bounded walk.
        assert_eq!(guide_box(GUIDE_INSIDE, true, false, true, 1000.0, 1000.0, end, false), (Test, GUIDE_NONE));
        // A ray whose own extent lies within the card's slack, back with that extent: nothing
        // was committed, so not done (the bounded walk finds what the title takes).
        assert_eq!(guide_box(GUIDE_INSIDE, true, false, true, 10.0, 10.0, end, false), (Test, GUIDE_NONE));
        assert_eq!(guide_box(GUIDE_INSTANCE, true, false, true, 10.0, 10.0, end, false), (Test, GUIDE_NONE));
        // NaN extents and ends are never at the card's hit.
        assert_eq!(guide_box(GUIDE_INSIDE, true, false, true, f32::NAN, 1000.0, end, false), (Test, GUIDE_NONE));
        assert_eq!(guide_box(GUIDE_INSTANCE, true, false, false, 5.0, 1000.0, f32::NAN, false), (Test, GUIDE_NONE));
        assert!(arrived(5.0, 1000.0, end) && !arrived(5.0, 5.0, end));
        assert!(!arrived(5.0, f32::NAN, end) && !arrived(5.0, 1000.0, f32::NAN) && !arrived(f32::NAN, 1000.0, end));
    }

    /// A capped box test tests to the card's end where it is nearer, and
    /// keeps a NaN extent.
    #[test]
    fn a_capped_box_test_tests_to_the_cards_end() {
        assert_eq!(capped_extent(1000.0, 10.0), 10.0);
        assert_eq!(capped_extent(5.0, 10.0), 5.0);
        assert_eq!(capped_extent(10.0, 10.0), 10.0);
        assert!(capped_extent(f32::NAN, 10.0).is_nan());
        assert_eq!(capped_extent(7.0, f32::NAN), 7.0);
        // (what the walk then answers: the boxes past the end are left out)
        let unit = [-1.0f32, -1.0, -1.0, 1.0, 1.0, 1.0];
        let at = |x: f32| -> [f32; 6] { std::array::from_fn(|k| unit[k] + if k % 3 == 0 { x } else { 0.0 }) };
        let bounds = [at(5.0), at(30.0), at(50.0), at(70.0)];
        let ray = Ray::new([0.0; 3], [1.0, 0.0, 0.0], 1000.0);
        let capped = Ray { extent: capped_extent(ray.extent, hw_end(4.0)), ..ray };
        assert_eq!(boxes(&[8, 16, 24, 32], &bounds, &capped, true), [8, NONE, NONE, NONE]);
        assert_eq!(boxes(&[8, 16, 24, 32], &bounds, &ray, true), [8, 16, 24, 32]);
    }

    /// A table's entry dword: after `g`, the prefix, and the geometries
    /// before; none for a geometry or primitive the table has not, or for
    /// numbers no table holds.
    #[test]
    fn a_leaf_tables_entry_is_found_by_geometry_and_primitive() {
        // two geometries of 3 and 4 triangles: g, the prefix [0, 3, 7], then the entries
        assert_eq!(leaf_word(2, 0, 3, 0, 0), Some(4));
        assert_eq!(leaf_word(2, 0, 3, 0, 2), Some(6));
        assert_eq!(leaf_word(2, 3, 7, 1, 0), Some(7));
        assert_eq!(leaf_word(2, 3, 7, 1, 3), Some(10));
        assert_eq!(leaf_word(2, 3, 7, 1, 4), None, "past the geometry's triangles");
        assert_eq!(leaf_word(2, 7, 7, 2, 0), None, "past the geometries");
        assert_eq!(leaf_word(2, 7, 3, 1, 0), None, "a prefix that runs back");
        assert_eq!(leaf_word(0, 0, 0, 0, 0), None, "no geometries");
        assert_eq!(leaf_word(1 << 24, 0, 1, 0, 0), None);
        assert_eq!(leaf_word(1, 0, 1 << 24, 0, 0), None);
        // the largest table's last entry: its byte still fits a dword
        let last = leaf_word((1 << 24) - 1, 0, (1 << 24) - 1, 0, (1 << 24) - 2).expect("an entry");
        assert!(u64::from(last) * 4 < u64::from(u32::MAX));
    }

    // -----------------------------------------------------------------------
    // The walk the card drives (`native_box`, `native_triangle`)
    // -----------------------------------------------------------------------

    /// Every state, place, `traced`, `arrived`, step result and `checking`
    /// against the table of the walk written out the way the lowering works
    /// it out (`emit/native.rs`: the booleans of its `driven`, `quiet`, `ask`
    /// and `step` blocks), not the way [`native_box`] reads it.
    #[test]
    fn a_driven_walks_box_test_is_the_table_the_lowering_works_out() {
        // The `step` block: a candidate came (or not) at a test whose place is
        // `root` (the top level's root; at the trace it is) and `back` (a root
        // of the instance the title is inside).
        fn stepped(root: bool, back: bool, next: NatNext, checking: bool) -> (NatBox, u32) {
            let found = matches!(next, NatNext::Same | NatNext::Other);
            let (nothing, anomaly) = (next == NatNext::None, next == NatNext::Anomaly);
            let same = found && back && !root && next == NatNext::Same;
            let give_instance = found && !same && root;
            let resume = checking && nothing && root;
            let own = (anomaly && root) || resume;
            let mut state = NAT_TOP;
            for (holds, then) in [(give_instance, NAT_ENTER), (same, NAT_LEAF), (nothing, NAT_DONE), (resume, NAT_AFTER), (anomaly, NAT_OWN)] {
                if holds {
                    state = then;
                }
            }
            let answer = if give_instance {
                NatBox::Instance
            } else if same {
                NatBox::Leaf
            } else if own {
                NatBox::Own
            } else {
                NatBox::Nothing
            };
            (answer, state)
        }
        let nexts = [NatNext::None, NatNext::Same, NatNext::Other, NatNext::Anomaly];
        for state in 0..=8u32 {
            for (at_root, bottom) in [(false, false), (false, true), (true, false), (true, true)] {
                // (a node that is both roots is the top level's)
                let at_bottom = bottom && !at_root;
                for (traced, arrived, checking) in [(false, false, false), (false, false, true), (true, false, false), (true, true, false), (true, false, true), (true, true, true), (false, true, true)] {
                    for next in nexts {
                        let got = native_box(state, at_root, bottom, traced, arrived, next, checking);
                        let what = format!("state {state}, root {at_root}, bottom {bottom}, traced {traced}, arrived {arrived}, {next:?}, checking {checking}");
                        let (topped, entered, leafed) = (state == NAT_TOP, state == NAT_ENTER, state == NAT_LEAF);
                        let (done, owned) = (state == NAT_DONE, state == NAT_OWN || state == NAT_AFTER);
                        let want = if state == NAT_START {
                            if traced {
                                let (answer, state) = stepped(true, false, next, checking);
                                NatStep { answer, state, steps: true, commit: false, skip: false }
                            } else {
                                NatStep { answer: NatBox::Own, state: NAT_OWN, steps: false, commit: false, skip: false }
                            }
                        } else if (entered && at_root) || (leafed && (at_root || at_bottom)) {
                            // the title took or declined what it was handed
                            let (declined, back) = (entered && at_root, leafed);
                            let (answer, state) = stepped(at_root, back, next, checking);
                            NatStep { answer, state, steps: true, commit: back && arrived, skip: declined }
                        } else {
                            let give_instance = topped && at_root;
                            let give_leaf = entered && at_bottom;
                            let strayed = !(give_instance || give_leaf || done || owned);
                            let resume = checking && done && at_root;
                            let mut next_state = state;
                            for (holds, then) in [(give_instance, NAT_ENTER), (give_leaf, NAT_LEAF), (resume, NAT_AFTER), (strayed, NAT_OWN)] {
                                if holds {
                                    next_state = then;
                                }
                            }
                            let answer = if give_instance {
                                NatBox::Instance
                            } else if give_leaf {
                                NatBox::Leaf
                            } else if owned || strayed || resume {
                                NatBox::Own
                            } else {
                                NatBox::Nothing
                            };
                            NatStep { answer, state: next_state, steps: false, commit: false, skip: false }
                        };
                        assert_eq!(got, want, "{what}");
                    }
                }
            }
        }
    }

    /// The rows of the walk's table, as the module's doc gives them.
    #[test]
    fn a_driven_walks_rows_read_as_documented() {
        let step = |answer, state, steps, commit, skip| NatStep { answer, state, steps, commit, skip };
        // START: not traced, or traced and the first candidate
        assert_eq!(native_box(NAT_START, true, false, false, false, NatNext::None, false), step(NatBox::Own, NAT_OWN, false, false, false));
        assert_eq!(native_box(NAT_START, true, false, true, false, NatNext::Other, false), step(NatBox::Instance, NAT_ENTER, true, false, false));
        assert_eq!(native_box(NAT_START, true, false, true, false, NatNext::None, false), step(NatBox::Nothing, NAT_DONE, true, false, false));
        assert_eq!(native_box(NAT_START, true, false, true, false, NatNext::None, true), step(NatBox::Own, NAT_AFTER, true, false, false));
        assert_eq!(native_box(NAT_START, true, false, true, false, NatNext::Anomaly, false), step(NatBox::Own, NAT_OWN, true, false, false));
        // TOP and ENTER: the instance, then the leaf; a declined instance asks the card
        assert_eq!(native_box(NAT_TOP, true, false, true, false, NatNext::None, false), step(NatBox::Instance, NAT_ENTER, false, false, false));
        assert_eq!(native_box(NAT_ENTER, false, true, true, false, NatNext::None, false), step(NatBox::Leaf, NAT_LEAF, false, false, false));
        assert_eq!(native_box(NAT_ENTER, true, false, true, false, NatNext::Other, false), step(NatBox::Instance, NAT_ENTER, true, false, true));
        // LEAF at the bottom level's root: the instance's next leaf, another instance's, none, an anomaly
        assert_eq!(native_box(NAT_LEAF, false, true, true, true, NatNext::Same, false), step(NatBox::Leaf, NAT_LEAF, true, true, false));
        assert_eq!(native_box(NAT_LEAF, false, true, true, false, NatNext::Other, false), step(NatBox::Nothing, NAT_TOP, true, false, false));
        assert_eq!(native_box(NAT_LEAF, false, true, true, false, NatNext::None, false), step(NatBox::Nothing, NAT_DONE, true, false, false));
        assert_eq!(native_box(NAT_LEAF, false, true, true, false, NatNext::Anomaly, false), step(NatBox::Nothing, NAT_OWN, true, false, false));
        // LEAF at the top level's root
        assert_eq!(native_box(NAT_LEAF, true, false, true, true, NatNext::Other, false), step(NatBox::Instance, NAT_ENTER, true, true, false));
        assert_eq!(native_box(NAT_LEAF, true, false, true, false, NatNext::None, true), step(NatBox::Own, NAT_AFTER, true, false, false));
        // DONE, OWN, AFTER and a node the walk was not sent to
        assert_eq!(native_box(NAT_DONE, true, false, true, false, NatNext::None, false), step(NatBox::Nothing, NAT_DONE, false, false, false));
        assert_eq!(native_box(NAT_DONE, true, false, true, false, NatNext::None, true), step(NatBox::Own, NAT_AFTER, false, false, false));
        assert_eq!(native_box(NAT_DONE, false, false, true, false, NatNext::None, true), step(NatBox::Nothing, NAT_DONE, false, false, false));
        assert_eq!(native_box(NAT_OWN, true, false, true, false, NatNext::None, false), step(NatBox::Own, NAT_OWN, false, false, false));
        assert_eq!(native_box(NAT_AFTER, false, true, true, false, NatNext::None, true), step(NatBox::Own, NAT_AFTER, false, false, false));
        assert_eq!(native_box(NAT_TOP, false, false, true, false, NatNext::None, false), step(NatBox::Own, NAT_OWN, false, false, false));
        assert_eq!(native_box(NAT_LEAF, false, false, true, false, NatNext::None, false), step(NatBox::Own, NAT_OWN, false, false, false));
        assert_eq!(native_box(NAT_AFTER + 1, true, false, true, false, NatNext::None, false), step(NatBox::Own, NAT_OWN, false, false, false));
    }

    /// The triangle test: the title's own in the walk's own states, the
    /// handed leaf answered by the title (or the card's in `native-card`),
    /// a miss for everything else.
    #[test]
    fn a_driven_walks_triangle_test_is_the_title_s_where_the_walk_is_its_own() {
        for card in [false, true] {
            for handed in [false, true] {
                for state in 0..=8u32 {
                    let want = match state {
                        NAT_START | NAT_OWN | NAT_AFTER => NatTriangle::Own,
                        NAT_LEAF if handed && card => NatTriangle::Card,
                        NAT_LEAF if handed => NatTriangle::Own,
                        _ => NatTriangle::Miss,
                    };
                    assert_eq!(native_triangle(state, handed, card), want, "state {state}, handed {handed}, card {card}");
                }
            }
        }
    }

    /// A candidate the card presents: the title's index of its instance and
    /// its distance.
    #[derive(Clone, Copy)]
    struct Candidate {
        instance: u32,
        t: f32,
    }

    /// What a scripted walk came to.
    #[derive(Debug, Default, PartialEq)]
    struct Script {
        /// Node tests the title made (a box, an instance, a triangle).
        tests: u32,
        /// The candidates handed over as a leaf, in order.
        handed: Vec<usize>,
        /// The candidates the card was told were committed, in order.
        commits: Vec<usize>,
        /// The walk ended on the title's own box test.
        own: bool,
        /// The lane's state at the end.
        state: u32,
    }

    /// A small model of the title's loop run against [`native_box`] and
    /// [`native_triangle`]: take the first answer of a box test and push the
    /// second, a triangle before a box, enter an instance (`enters`, by index)
    /// unless told to decline it, and on a triangle `accepts` shorten the
    /// extent to its distance; the card presents `candidates` in their order
    /// while they are nearer than its last commit, and `Proceed` after a
    /// commit goes on from where it was.
    fn script(candidates: &[Candidate], enters: &[bool], accepts: &[bool], checking: bool) -> Script {
        #[derive(Clone, Copy, PartialEq, Debug)]
        enum Pointer {
            Instance(u32),
            Top,
            Bottom,
            Leaf(usize),
        }
        let mut out = Script::default();
        // the card: the distance it was traced to and the next candidate
        let (mut tmax, mut cursor) = (1000.0f32, 0usize);
        // the lane: its state, the instance the title is in and declined, the
        // candidate waiting, and the extent it was handed with
        let (mut state, mut cur, mut skip, mut waiting) = (NAT_START, None::<u32>, None::<u32>, None::<usize>);
        let (mut extent, mut kept) = (1000.0f32, 1000.0f32);
        let (mut stack, mut node) = (Vec::<Pointer>::new(), Pointer::Top);
        for _ in 0..200 {
            out.tests += 1;
            // What this test answers: up to two pointers, or the end of the model.
            let answer: Option<[Option<Pointer>; 2]> = match node {
                // answered all ones: the title enters the instance or goes on
                Pointer::Instance(i) => Some([enters[i as usize].then_some(Pointer::Bottom), None]),
                Pointer::Leaf(c) => {
                    assert_eq!(native_triangle(state, true, false), NatTriangle::Own, "the handed leaf is tested by the title");
                    if accepts[c] {
                        extent = candidates[c].t;
                    }
                    Some([None, None])
                }
                Pointer::Top | Pointer::Bottom => {
                    let (at_root, at_bottom) = (node == Pointer::Top, node == Pointer::Bottom);
                    let arrived = state == NAT_LEAF && waiting.is_some_and(|c| arrived(extent, kept, hw_end(candidates[c].t)));
                    // (what the test asks of the card does not depend on its answer)
                    let first = native_box(state, at_root, at_bottom, true, arrived, NatNext::None, checking);
                    if first.skip {
                        skip = waiting.map(|c| candidates[c].instance);
                    }
                    if first.commit {
                        let c = waiting.expect("a candidate waits");
                        tmax = candidates[c].t;
                        out.commits.push(c);
                    }
                    let mut next = NatNext::None;
                    if first.steps {
                        // the card's next candidate, past those of the declined instance
                        waiting = loop {
                            let Some(c) = (cursor < candidates.len()).then_some(cursor) else { break None };
                            cursor += 1;
                            if candidates[c].t < tmax && Some(candidates[c].instance) != skip {
                                break Some(c);
                            }
                        };
                        next = match waiting {
                            None => NatNext::None,
                            Some(c) if Some(candidates[c].instance) == cur => NatNext::Same,
                            Some(_) => NatNext::Other,
                        };
                    }
                    let step = native_box(state, at_root, at_bottom, true, arrived, next, checking);
                    assert_eq!((step.steps, step.commit, step.skip), (first.steps, first.commit, first.skip));
                    state = step.state;
                    match step.answer {
                        NatBox::Own => {
                            out.own = true;
                            None
                        }
                        NatBox::Nothing => Some([None, None]),
                        NatBox::Instance => {
                            let c = waiting.expect("a candidate waits");
                            Some([Some(Pointer::Instance(candidates[c].instance)), Some(Pointer::Top)])
                        }
                        NatBox::Leaf => {
                            let c = waiting.expect("a candidate waits");
                            // (handed once: each candidate comes with its own step)
                            out.handed.push(c);
                            cur = Some(candidates[c].instance);
                            kept = extent;
                            Some([Some(Pointer::Leaf(c)), Some(Pointer::Bottom)])
                        }
                    }
                }
            };
            let Some([first, second]) = answer else { break };
            // The title's loop: the first answer next, the second pushed; none: pop.
            node = match first {
                Some(f) => {
                    stack.extend(second);
                    f
                }
                None => match stack.pop() {
                    Some(p) => p,
                    None => break,
                },
            };
        }
        out.state = state;
        out
    }

    /// The model walk against the table: the node tests a walk costs are
    /// `2c + 3k + 1` for `c` candidates handed in `k` instances, 1 for a
    /// miss; every candidate nearer than the last commit is handed exactly
    /// once; the later candidates of a declined instance are passed over.
    #[test]
    fn a_scripted_walk_is_handed_every_candidate_once_and_costs_two_a_candidate() {
        let at = |instance, t| Candidate { instance, t };
        // A miss: one test, and the card's word for it.
        let miss = script(&[], &[], &[], false);
        assert_eq!((miss.tests, miss.state, miss.own), (1, NAT_DONE, false));
        assert!(miss.handed.is_empty() && miss.commits.is_empty());
        // One candidate in one instance, taken.
        let one = script(&[at(0, 5.0)], &[true], &[true], false);
        assert_eq!(one, Script { tests: 6, handed: vec![0], commits: vec![0], own: false, state: NAT_DONE });
        // Three candidates in two instances, all declined by the title's
        // any-hit code: no commit, so all three are presented, in order.
        let three = [at(0, 5.0), at(0, 3.0), at(1, 4.0)];
        let declined = script(&three, &[true, true], &[false; 3], false);
        assert_eq!(declined, Script { tests: 13, handed: vec![0, 1, 2], commits: vec![], own: false, state: NAT_DONE });
        // The same taken: the second commit (3.0) hides the third (4.0).
        let taken = script(&three, &[true, true], &[true; 3], false);
        assert_eq!(taken, Script { tests: 8, handed: vec![0, 1], commits: vec![0, 1], own: false, state: NAT_DONE });
        // The first instance declined (its mask): its candidates are passed
        // over, the second instance is handed and taken.
        let masked = script(&three, &[false, true], &[true; 3], false);
        assert_eq!(masked, Script { tests: 8, handed: vec![2], commits: vec![2], own: false, state: NAT_DONE });
        // Check native: where the card has no more candidates the title's own
        // walk runs on (a miss: at its first test).
        let counted = script(&[], &[], &[], true);
        assert_eq!((counted.tests, counted.state, counted.own), (1, NAT_AFTER, true));
        let counted = script(&[at(0, 5.0)], &[true], &[true], true);
        assert_eq!((counted.state, counted.own, counted.handed.clone()), (NAT_AFTER, true, vec![0]));
        // For any candidate list a walk costs 2c + 3k + 1 where every one is
        // handed (none committed, every instance entered).
        for (list, instances) in [(vec![at(0, 9.0)], 1), (vec![at(0, 9.0), at(0, 8.0), at(0, 7.0), at(0, 6.0)], 1), (vec![at(0, 9.0), at(1, 8.0), at(2, 7.0)], 3)] {
            let s = script(&list, &[true; 3], &[false; 4], false);
            assert_eq!(s.handed, (0..list.len()).collect::<Vec<_>>(), "every candidate once, in order");
            assert_eq!(s.tests, 2 * list.len() as u32 + 3 * instances + 1, "{} candidates in {instances} instances", list.len());
        }
    }
}
