//! The lane walk the card drives (`native.rs`, `VICTORY_RT_HW=native`): the program the
//! lowering makes in the three native modes, and on the card, in the manner of
//! `hw_walks_tests.rs` (programs assembled from instruction dwords, lowered with the host's walks
//! in a mode, validated by `dxil.dll` when it is there).
//!
//! What is pinned: a lane walk lowered native keeps the driven walk's state, reads the card's
//! candidates and never a committed hit; `native-card` alone reads the candidate's face, check
//! native alone counts; a wave walk keeps the miss end and the bound as the guided modes' do; the
//! older modes declare nothing of it. On the card: a lane through a square the title's tree holds
//! is handed its instance and leaf in the rounds the title's own loop would ask in, and answered
//! for the leaf's two halves as the reference's walk is; a slot the seal does not call whole is
//! the title's own walk, answer for answer.

use super::hw_walks_tests::{
    CARD_BASE, CARD_RECORD, THREADS, asks, card_shader, declares, guided_walk_program,
    lane_program, lowered, lowered_reading, validate, wave_program,
};
use super::shader::{Query, SLOT_RT_COUNTS};
use super::walks_tests::{
    Asm, LANE, S6_IS_58, SHIFT_S6_TO_S5, and_literal, and_scalar, lane_walk_masked,
};
use super::{
    RAY_QUERY_BOUND, RAY_QUERY_CHECK, RAY_QUERY_CHECK_GUIDED, RAY_QUERY_CHECK_NATIVE,
    RAY_QUERY_MASKED, RAY_QUERY_NATIVE, RAY_QUERY_NATIVE_CARD, RAY_QUERY_ON, RayTracing,
};

/// The names of the driven walk's variables, as the module declares them.
const STATE: [&str; 8] = [
    "walk_nat_state",
    "walk_nat_cur",
    "walk_nat_skip",
    "walk_nat_index",
    "walk_nat_bottom",
    "walk_nat_head_lo",
    "walk_nat_head_hi",
    "walk_nat_tri_lo",
];

/// A lane walk in the three native modes keeps the driven walk's state, reads each candidate's
/// type, instance and distance, reads no committed hit, and says it runs whole (guided); the face
/// of a candidate only in `native-card`, and the counts' buffer only in `check-native`.
#[test]
fn a_lane_walk_in_the_native_modes_is_driven_by_the_candidates() {
    let lane = lane_program(LANE);
    for mode in [
        RAY_QUERY_NATIVE,
        RAY_QUERY_NATIVE_CARD,
        RAY_QUERY_CHECK_NATIVE,
    ] {
        let (l, read) = lowered_reading(&lane, mode);
        assert_eq!(
            l.ray_tracing,
            RayTracing::Hardware { walks: 1, whole: 1 },
            "mode {mode}"
        );
        asks(&l, "a driven lane walk");
        for name in STATE {
            assert!(declares(&l.dxil, name), "mode {mode}: {name}");
        }
        for q in [
            Query::CandidateType,
            Query::CandidateInstanceIndex,
            Query::CandidateTriangleRayT,
        ] {
            assert!(read.contains(&q), "mode {mode}: reads {q:?}, {read:?}");
        }
        assert!(
            !read.contains(&Query::CommittedRayT),
            "mode {mode}: reads no committed hit, {read:?}"
        );
        assert_eq!(
            read.contains(&Query::CandidateTriangleFrontFace),
            mode == RAY_QUERY_NATIVE_CARD,
            "mode {mode}: the face is the card's answer only in native-card"
        );
        assert_eq!(
            l.root_uavs.contains(&SLOT_RT_COUNTS),
            mode == RAY_QUERY_CHECK_NATIVE,
            "mode {mode}: only check native counts"
        );
        // (the guide's own counts are not made: the walk is not guided)
        assert!(
            !declares(&l.dxil, "walk_visits"),
            "mode {mode}: no check guided state"
        );
        validate(&l.dxil, "a driven lane walk");
    }
    // The three are three programs.
    let bytes: Vec<Vec<u8>> = [
        RAY_QUERY_NATIVE,
        RAY_QUERY_NATIVE_CARD,
        RAY_QUERY_CHECK_NATIVE,
    ]
    .iter()
    .map(|&m| lowered(&lane, m, false).dxil)
    .collect();
    assert!(bytes[0] != bytes[1] && bytes[0] != bytes[2] && bytes[1] != bytes[2]);
}

/// A wave walk in a native mode keeps the miss end and the bound: no driven state, the committed
/// hit read as the guided modes read it, and the seal read before its trace (a `FORCE_OPAQUE`
/// query still).
#[test]
fn a_wave_walk_in_a_native_mode_keeps_the_bound_and_the_miss_end() {
    let wave = wave_program();
    for mode in [
        RAY_QUERY_NATIVE,
        RAY_QUERY_NATIVE_CARD,
        RAY_QUERY_CHECK_NATIVE,
    ] {
        let (l, read) = lowered_reading(&wave, mode);
        assert_eq!(
            l.ray_tracing,
            RayTracing::Hardware { walks: 1, whole: 0 },
            "mode {mode}"
        );
        asks(&l, "a wave walk");
        assert!(
            !declares(&l.dxil, "walk_nat_state"),
            "mode {mode}: no driven state"
        );
        assert!(
            declares(&l.dxil, "walk_guide"),
            "mode {mode}: it ends on the card's miss"
        );
        let (_, on) = lowered_reading(&wave, RAY_QUERY_ON);
        assert!(
            read.contains(&Query::CommittedRayT) && on.contains(&Query::CommittedRayT),
            "mode {mode}: reads CommittedRayT as on does"
        );
        assert!(
            !read.contains(&Query::CandidateInstanceIndex),
            "mode {mode}: no candidate of a driven walk"
        );
        validate(&l.dxil, "a wave walk in a native mode");
    }
    // (the seal read is the one addition: the program is not mode 1's)
    assert_ne!(
        lowered(&wave, RAY_QUERY_NATIVE, false).dxil,
        lowered(&wave, RAY_QUERY_ON, false).dxil
    );
}

/// The older modes keep nothing of the driven walk and read no candidate but the veto's type.
#[test]
fn the_older_modes_declare_no_driven_walk() {
    for (what, program) in [("lane", lane_program(LANE)), ("wave", wave_program())] {
        for mode in [
            RAY_QUERY_ON,
            RAY_QUERY_CHECK,
            RAY_QUERY_BOUND,
            RAY_QUERY_CHECK_GUIDED,
        ] {
            let (l, read) = lowered_reading(&program, mode);
            for name in STATE {
                assert!(!declares(&l.dxil, name), "{what}, mode {mode}: no {name}");
            }
            for q in &read {
                let candidate = matches!(
                    q,
                    Query::CandidateType
                        | Query::CandidateInstanceIndex
                        | Query::CandidateTriangleRayT
                        | Query::CandidateTriangleFrontFace
                        | Query::CandidateGeometryIndex
                        | Query::CandidatePrimitiveIndex
                        | Query::CandidateInstanceContribution
                );
                assert!(
                    !candidate || *q == Query::CandidateType,
                    "{what}, mode {mode}: reads {q:?}"
                );
            }
        }
    }
}

/// FNV-1a over 64 bits: a program's bytes, pinned in a test as one number.
fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// With no native mode asked for, nothing of the driven walk is in the program: the lane and wave
/// test programs lowered in on and check guided (the two modes `hw_walks_tests.rs` pins no bytes
/// of; the bound's and check mode's are pinned there) are, byte for byte, what the same lowering
/// made before the native modes were written (length and FNV-1a taken from the tree at the commit
/// before them, with the extractions of the rows, the finite test and the resolve in place). A
/// change to the lowering of everything, not of the walks, moves these numbers too: pin them
/// again from a build where the walks are untouched.
#[test]
fn the_older_modes_lower_to_the_bytes_they_always_did() {
    for (what, program, mode, pinned) in [
        (
            "lane",
            lane_program(LANE),
            RAY_QUERY_ON,
            (9704, 0x09c7_fa9f_d58a_d963),
        ),
        (
            "lane",
            lane_program(LANE),
            RAY_QUERY_CHECK_GUIDED,
            (12776, 0xdb44_ea51_ab82_3a73),
        ),
        (
            "wave",
            wave_program(),
            RAY_QUERY_ON,
            (13048, 0x0adb_d26e_4e8c_9f97),
        ),
        (
            "wave",
            wave_program(),
            RAY_QUERY_CHECK_GUIDED,
            (14360, 0x2006_fc2f_d44d_58ad),
        ),
    ] {
        let l = lowered(&program, mode, false);
        assert_eq!((l.dxil.len(), fnv(&l.dxil)), pinned, "{what}, mode {mode}");
    }
}

/// The mask flag changes nothing in a walk with no recognised mask test: the trace takes every
/// instance and the program is the plain native one, byte for byte.
#[test]
fn the_mask_flag_leaves_the_driven_program_as_it_was() {
    let lane = lane_program(LANE);
    let plain = lowered(&lane, RAY_QUERY_NATIVE, false);
    let masked = lowered(&lane, RAY_QUERY_NATIVE | RAY_QUERY_MASKED, false);
    assert_eq!(plain.dxil, masked.dxil);
    assert_eq!(
        masked.ray_tracing,
        RayTracing::Hardware { walks: 1, whole: 1 }
    );
    // (a mode that is not native, the flag or'ed in, is refused before it gets here)
    assert_eq!(
        super::lower::ray_query_mode(RAY_QUERY_ON | RAY_QUERY_MASKED),
        0
    );
}

/// The native program of a lane walk with the mask tests `tests` (and `pre` before its loop).
fn masked_lane(pre: &[u32], tests: &[&[u32]]) -> crate::native::NativeProgram {
    let mut a = Asm::default();
    lane_walk_masked(&mut a, pre, tests);
    super::hw_walks_tests::native(a.code())
}

/// The masks the trace took in a lowering of `program` in `mode`, then those the hidden count
/// tested against (`TEST_MASKS`: a constant, or `None` for one made from a scalar), with the
/// lowering.
fn lowered_masks(
    program: &crate::native::NativeProgram,
    mode: u32,
) -> (super::lower::Lowered, Vec<Option<u32>>) {
    super::lower::intersect::TEST_MASKS.with_borrow_mut(Vec::clear);
    let l = lowered(program, mode, false);
    let masks = super::lower::intersect::TEST_MASKS.with_borrow_mut(std::mem::take);
    (l, masks)
}

/// With the mask asked for, a lane walk with a literal mask test traces with that byte; in plain
/// native and in `check-native` the trace takes every instance (0xFF), and `check-native` alone
/// keeps what the recognised mask would have hidden (`walk_nat_hidden`, counted `MASK_WRONG`)
/// and tests it against the recognised byte. A shifted scalar traces with that scalar's low
/// byte, a different program from the literal's. All validate.
#[test]
fn a_recognised_mask_is_the_traces_only_when_asked_for_and_never_in_check_native() {
    let literal = masked_lane(&[], &[&and_literal(0x3C00_0000, 13)]);
    let masked = RAY_QUERY_NATIVE | RAY_QUERY_MASKED;
    let checking = RAY_QUERY_CHECK_NATIVE | RAY_QUERY_MASKED;
    // (what each way of asking does to the trace's mask and to the variable)
    for (mode, trace, hidden) in [
        (RAY_QUERY_NATIVE, vec![Some(0xFF)], false),
        (RAY_QUERY_NATIVE_CARD, vec![Some(0xFF)], false),
        (RAY_QUERY_CHECK_NATIVE, vec![Some(0xFF)], false),
        (masked, vec![Some(0x3C)], false),
        (
            RAY_QUERY_NATIVE_CARD | RAY_QUERY_MASKED,
            vec![Some(0x3C)],
            false,
        ),
        // (the trace's constant, then the byte the hidden test is made against)
        (checking, vec![Some(0xFF), Some(0x3C)], true),
    ] {
        let (l, got) = lowered_masks(&literal, mode);
        assert_eq!(
            l.ray_tracing,
            RayTracing::Hardware { walks: 1, whole: 1 },
            "mode {mode:#x}"
        );
        assert_eq!(got, trace, "mode {mode:#x}: the masks lowered");
        assert_eq!(
            declares(&l.dxil, "walk_nat_hidden"),
            hidden,
            "mode {mode:#x}: walk_nat_hidden"
        );
        validate(&l.dxil, "a driven walk with a recognised mask");
    }
    // (the mask is in the bytes: other than plain native's, and other than another mask's)
    let plain = lowered(&literal, RAY_QUERY_NATIVE, false);
    let four = lowered(&literal, masked, false);
    assert_ne!(plain.dxil, four.dxil);
    let eight = lowered(
        &masked_lane(&[], &[&and_literal(0x5A00_0000, 13)]),
        masked,
        false,
    );
    assert_ne!(four.dxil, eight.dxil);
    // (asked for or not, a walk with no mask test is the plain program)
    let bare = lane_program(LANE);
    assert_eq!(
        lowered(&bare, masked, false).dxil,
        lowered(&bare, RAY_QUERY_NATIVE, false).dxil
    );
    // A scalar of the walk's own: not a constant of ours.
    let scalar = masked_lane(&[S6_IS_58, SHIFT_S6_TO_S5], &[&and_scalar(5, 13)]);
    let (l, got) = lowered_masks(&scalar, masked);
    assert_eq!(
        got,
        vec![None],
        "a scalar's mask is made from its value, not a constant"
    );
    validate(&l.dxil, "a driven walk with a scalar mask");
    assert_ne!(l.dxil, four.dxil);
}

/// Plain `check-native` (the mask not asked for) declares no `walk_nat_hidden` for a walk with a
/// literal mask test, and its program is the one it was before `MASK_WRONG`: that count is made
/// only when the mask is asked for, so plain check-native has no extra wave reduction. The bare
/// lane walk's program is pinned (length and FNV-1a), as the older modes' are above.
#[test]
fn plain_check_native_makes_no_mask_count() {
    let literal = masked_lane(&[], &[&and_literal(0x3C00_0000, 13)]);
    let plain = lowered(&literal, RAY_QUERY_CHECK_NATIVE, false);
    assert!(!declares(&plain.dxil, "walk_nat_hidden"));
    let bare = lowered(&lane_program(LANE), RAY_QUERY_CHECK_NATIVE, false);
    assert_eq!(
        (bare.dxil.len(), fnv(&bare.dxil)),
        (14564, 0x18a5_5a72_30ce_fb40)
    );
}

/// Rounds of the driven card test's walk: the top level's root, the bottom level's root, the
/// leaf's first half, its second half, the bottom level's root again, the top level's root again.
const ROUNDS: u32 = 6;

/// Where the seal's slot words begin in the test's leaves view: past its one table.
const SEAL_AT: u32 = 256;

/// A driven lane walk on the card: the scene of `a_guided_walk_is_handed_its_instance_and_leaf_
/// and_ends_on_the_card` (a top level of the title's holding one instance, a bottom level with a
/// box root and a leaf, the card's structure a square across the rays' way) with a real pair node
/// for the leaf, the seal's slot word in the leaves' view, and the six rounds the title's own loop
/// would ask in. Mode 5 answers the instance, then the leaf, then for the leaf's two halves the
/// reference's own answer for the one the ray crosses and a miss for the other, then nothing twice;
/// a lane beside the square gets nothing at once and then misses; a lane whose records never
/// shorten the extent gets the same answers (a decline costs no walk of ours). With the slot's
/// word 0 every round is the reference's own answer. Mode 6 answers the crossed half from the
/// card, within the guided walk's own slack of the reference. Skipped without a card that traces
/// inline.
#[test]
fn a_driven_walk_is_handed_its_instance_and_leaf_and_answers_the_leaf_s_halves_on_the_card() {
    use super::host::{Dispatch, Geometry, Host, Instance, Root, Stride, View};
    use super::lower::intersect::TEST_SEAL_AT;
    use super::{RT_LEAF_VIEW, RT_ROW_BYTES, RT_SLOTS, USER_RT_VIEWS};
    use crate::bvh::{self, NONE, Ray, tests as nodes};
    use crate::native::RootType;
    let _one = super::valu_tests::ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let Ok(host) = Host::new(false) else {
        eprintln!("no SM 6.6 card; skipped");
        return;
    };
    if !host.inline_ray_tracing() {
        eprintln!("the card has no raytracing tier 1.1; skipped");
        return;
    }
    // Title memory: the rounds' records, then the top level and the bottom level, each on 256 bytes.
    let records = ROUNDS * THREADS * CARD_RECORD;
    let top = CARD_BASE + u64::from(records);
    let bottom = top + 512;
    let mut memory = vec![0u32; (records as usize + 1024) / 4];
    let mut put = |at: u64, words: &[u32]| {
        let w = ((at - CARD_BASE) / 4) as usize;
        memory[w..w + words.len()].copy_from_slice(words);
    };
    // The top level: the header (dword 12 the root pointer, kind 5 at byte 64; dword 13 the
    // instances' offset, 192), the root (its one child the instance), instance 0 naming itself.
    const ROOT_POINTER: u32 = (64 >> 6 << 3) | 5;
    const ELEMENTS: u32 = 192;
    let instance = bvh::instance_child(ELEMENTS, 0).expect("a pointer");
    put(top + 48, &[ROOT_POINTER, ELEMENTS]);
    let scene = [-1.0f32, -1.0, -1.0, 10.0, 6.0, 1.0];
    let root = nodes::box32(
        [instance, NONE, NONE, NONE],
        [scene, [f32::NAN; 6], [f32::NAN; 6], [f32::NAN; 6]],
    );
    put(top + 64, &root);
    put(
        top + u64::from(ELEMENTS) + 56,
        &[ROOT_POINTER, (bottom >> 8) as u32],
    );
    put(top + u64::from(ELEMENTS) + 112, &[0]);
    // The bottom level: its root's one child the leaf (in a box behind the rays: the title's own
    // test of it enters nothing), and the leaf, the square's two triangles A B C and A C D as the
    // title's builder keeps a pair (vertices B A C D; dword 15 naming each triangle's I and J;
    // dword 12 geometry 0 and the pair bit, 13 and 14 the primitives 0 and 1).
    put(bottom + 12, &[1]);
    put(bottom + 52, &[192]);
    let leaf: u32 = 192 >> 6 << 3;
    let leaf_at = bottom + 192;
    let behind = [-20.0f32, -1.0, -1.0, -10.0, 1.0, 1.0];
    let bottom_root = nodes::box32(
        [leaf, NONE, NONE, NONE],
        [behind, [f32::NAN; 6], [f32::NAN; 6], [f32::NAN; 6]],
    );
    put(bottom + 64, &bottom_root);
    let (a, b, c, d) = (
        [5.0f32, -2.0, -2.0],
        [5.0, 2.0, -2.0],
        [5.0, 2.0, 2.0],
        [5.0, -2.0, 2.0],
    );
    let mut pair = nodes::triangles(&[b, a, c, d], 0b1000 | 0b0110 << 8);
    pair[12..15].copy_from_slice(&[bvh::TRIANGLE_PAIR | 1, 0, 1]);
    assert_eq!(
        bvh::triangle_vertices(&pair, 0),
        [a, b, c],
        "triangle 0 as the input's"
    );
    assert_eq!(
        bvh::triangle_vertices(&pair, 1),
        [a, c, d],
        "triangle 1 as the input's"
    );
    put(leaf_at, &pair[..16]);
    // The card's structure: the same two triangles, geometry 0, primitives 0 and 1.
    let square = [a, b, c, a, c, d];
    let instances = [Instance {
        transform: Instance::IDENTITY,
        id: 0,
        mask: 0xFF,
        flags: 0,
        geometry: Geometry::Triangles {
            vertices: &square,
            opaque: true,
        },
    }];
    // How each lane's title code goes on: its hit taken (the extent the hit's distance at the
    // bottom level's root again), declined (the whole ray still), or a ray beside the square;
    // and which half of the pair the ray crosses.
    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Lane {
        Takes,
        Declines,
        Beside,
    }
    let kinds = [
        (Lane::Takes, 0u32),
        (Lane::Takes, 1),
        (Lane::Declines, 0),
        (Lane::Beside, 0),
        (Lane::Takes, 0),
        (Lane::Declines, 1),
        (Lane::Beside, 0),
        (Lane::Takes, 1),
    ];
    let lanes: Vec<(Ray, Lane, u32)> = (0..THREADS)
        .map(|t| {
            let (lane, half) = kinds[(t % 8) as usize];
            let z = (t / 8) as f32 / 4.0 - 0.375;
            let y = match lane {
                Lane::Beside => 5.0,
                _ if half == 0 => z + 0.5,
                _ => z - 0.5,
            };
            (Ray::new([0.0, y, z], [1.0, 0.0, 0.0], 1000.0), lane, half)
        })
        .collect();
    // Each round's records: the node and the ray with the round's extent.
    let pointer = |at: u64, kind: u64| (at >> 3) | kind;
    for (t, (ray, lane, _)) in lanes.iter().enumerate() {
        for r in 0..ROUNDS {
            let node = match r {
                0 | 5 => pointer(top + 64, 5),
                1 | 4 => pointer(bottom + 64, 5),
                2 => pointer(leaf_at, 0),
                _ => pointer(leaf_at, 1),
            };
            // (a lane whose title took its hit has the extent the hit's distance from the
            // bottom level's root on)
            let extent = if r >= 4 && *lane == Lane::Takes {
                5.0
            } else {
                ray.extent
            };
            let at = ((r * THREADS + t as u32) * CARD_RECORD / 4) as usize;
            let w = &mut memory[at..at + 12];
            (w[0], w[1]) = (node as u32, (node >> 32) as u32);
            w[2] = f32::to_bits(extent);
            for k in 0..3 {
                w[3 + k] = ray.origin[k].to_bits();
                w[6 + k] = ray.direction[k].to_bits();
                w[9 + k] = ray.inverse[k].to_bits();
            }
        }
    }
    // The slot table: row 0 holds the top level (its header, root and instance) and may be traced.
    let mut table = vec![0u32; (RT_SLOTS * RT_ROW_BYTES / 4) as usize];
    table[..4].copy_from_slice(&[top as u32, (top >> 32) as u32, 320, 1]);
    // The title's own answers, the reference's.
    let title_root: Vec<[u32; 4]> = lanes
        .iter()
        .map(|(ray, _, _)| bvh::intersect(&root, 5, ray, true))
        .collect();
    assert!(
        title_root
            .iter()
            .all(|r| *r == [instance, NONE, NONE, NONE]),
        "every ray enters the root's box"
    );
    for (ray, _, _) in &lanes {
        assert_eq!(
            bvh::intersect(&bottom_root, 5, ray, true),
            [NONE; 4],
            "the bottom level's box is behind the rays"
        );
    }
    let miss = bvh::MISS.map(f32::to_bits);
    let program = guided_walk_program(ROUNDS);
    for (mode, whole) in [
        (RAY_QUERY_NATIVE, true),
        (RAY_QUERY_NATIVE, false),
        (RAY_QUERY_NATIVE_CARD, true),
        (RAY_QUERY_NATIVE_CARD, false),
        (RAY_QUERY_CHECK_NATIVE, true),
    ] {
        // (check native: the title's own walk runs on once the card has no more candidates, and
        // the walks count into the one root UAV)
        let checking = mode == RAY_QUERY_CHECK_NATIVE;
        TEST_SEAL_AT.set(Some(SEAL_AT));
        let shader = card_shader(&program, mode);
        TEST_SEAL_AT.set(None);
        assert_eq!(shader.root_srvs, vec![super::SLOT_RT_TABLE], "mode {mode}");
        assert_eq!(
            shader.root_uavs == vec![super::SLOT_RT_COUNTS],
            checking,
            "mode {mode}"
        );
        // Heap: title memory, the answers, slot 0's structure (where the slots' views begin), the
        // other slots' views (never traced: their rows are zeros), the leaves' view holding the
        // table of leaves and, at `SEAL_AT`, the seal's slot word: whole, the row's start, a frame.
        const STRUCTURE: u32 = 2;
        let filler = [0u32; 4];
        let mut leaves = vec![0u32; (SEAL_AT / 4) as usize + 4];
        leaves[..5].copy_from_slice(&[1, 0, 2, leaf, leaf]);
        if whole {
            leaves[(SEAL_AT / 4) as usize..].copy_from_slice(&[
                1,
                top as u32,
                (top >> 32) as u32,
                7,
            ]);
        }
        let mut views = vec![
            View::Buffer {
                data: &memory,
                stride: Stride::Raw,
            },
            View::RawUav(4 * THREADS * ROUNDS),
            View::Structure(&instances),
        ];
        views.extend((1..RT_LEAF_VIEW).map(|_| View::Buffer {
            data: &filler,
            stride: Stride::Raw,
        }));
        views.push(View::TypedUav {
            data: &leaves,
            format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_TYPELESS,
            elem_bytes: 4,
        });
        assert_eq!(views.len() as u32, STRUCTURE + RT_LEAF_VIEW + 1);
        let mut constants = vec![0u32; shader.user_data_dwords().max(1) as usize];
        for u in &shader.user_data {
            if u.root == RootType::Other(USER_RT_VIEWS) {
                constants[u.index as usize] = STRUCTURE;
            }
        }
        let (root_signature, pso) = host
            .compute_pipeline(&shader)
            .unwrap_or_else(|e| panic!("mode {mode}: {e}"));
        let out = host
            .dispatch(
                &root_signature,
                &pso,
                &Dispatch {
                    roots: {
                        // (root parameters by slot, then kind: the table's SRV, then the counts' UAV)
                        let mut roots = vec![
                            (0, Root::Constants(constants)),
                            (
                                1,
                                Root::View {
                                    srv: true,
                                    data: table.clone(),
                                },
                            ),
                        ];
                        if checking {
                            roots.push((2, Root::Uav(vec![0; (super::RT_COUNTS * 2) as usize])));
                        }
                        roots
                    },
                    views: &views,
                    samplers: &[],
                    groups: [1, 1, 1],
                },
            )
            .unwrap_or_else(|e| panic!("mode {mode}: dispatch failed: {e}"));
        for (t, (ray, lane, half)) in lanes.iter().enumerate() {
            let own = |kind| bvh::intersect(&pair, kind, ray, true);
            let want: [[u32; 4]; ROUNDS as usize] = if !whole {
                // The seal says no: every round is the title's own box or triangle test.
                [
                    title_root[t],
                    [NONE; 4],
                    own(0),
                    own(1),
                    [NONE; 4],
                    title_root[t],
                ]
            } else if *lane == Lane::Beside && checking {
                // The card's trace found nothing, so the title's own walk is what runs: its own
                // box and triangle tests, from the first.
                [
                    title_root[t],
                    [NONE; 4],
                    own(0),
                    own(1),
                    [NONE; 4],
                    title_root[t],
                ]
            } else if *lane == Lane::Beside {
                // The card's trace found nothing: no child at once, then nothing and misses.
                [[NONE; 4], [NONE; 4], miss, miss, [NONE; 4], [NONE; 4]]
            } else {
                // The instance and the root pointer, the leaf and the bottom level's root pointer,
                // the half the card presented (the title's test of it, or the card's), the other
                // half a miss, then nothing twice: the card has no more candidates.
                let handed = |kind: u32| if kind == *half { own(kind) } else { miss };
                [
                    [instance, ROOT_POINTER, NONE, NONE],
                    [leaf, (bottom_pointer(ROOT_POINTER)), NONE, NONE],
                    handed(0),
                    handed(1),
                    [NONE; 4],
                    // (check native: back at the top level's root with the card done, the
                    // title's own walk goes on)
                    if checking { title_root[t] } else { [NONE; 4] },
                ]
            };
            for (r, want) in want.iter().enumerate() {
                let at = (r * THREADS as usize + t) * 4;
                let got = &out[0][at..at + 4];
                // `native-card` answers the handed half from the card: (s*t, s, s*u, s*v), s plus
                // or minus 1.0 as the face is (the title's denominator is positive for a front
                // face), so its distance and barycentrics over s are the title's, within the
                // guided walk's slack.
                if mode == RAY_QUERY_NATIVE_CARD
                    && whole
                    && (r == 2 || r == 3)
                    && *lane != Lane::Beside
                    && (r - 2) as u32 == *half
                {
                    let [num, den, i, j] = want.map(f32::from_bits);
                    let card = [got[0], got[1], got[2], got[3]].map(f32::from_bits);
                    let face = if den > 0.0 { 1.0f32 } else { -1.0 };
                    assert_eq!(
                        card[1], face,
                        "lane {t}, round {r}: the face as the title's winding says ({den})"
                    );
                    assert!(
                        !bvh::hit_t_off(num / den, card[0] / card[1]),
                        "lane {t}: the distance {} against {}",
                        card[0] / card[1],
                        num / den
                    );
                    assert!(
                        !bvh::uv_off(i / den, j / den, card[2] / card[1], card[3] / card[1]),
                        "lane {t}: the barycentrics"
                    );
                    continue;
                }
                assert_eq!(
                    got, want,
                    "mode {mode}, whole {whole}, lane {t} ({lane:?}, half {half}), round {r}: {ray:?}"
                );
            }
        }
        // Check native's counts, each two dwords, the low first: every lane traced once; the
        // lanes whose title took their hit told the card at the bottom level's root the second
        // time; the crossing lanes entered and were handed their leaf, and tested five times
        // after the first (the bottom level's root, the leaf's two halves, the bottom level's
        // root, the top level's); none left the driven walk, none lost a hit, none was unsealed.
        if checking {
            use super::rt_count;
            let count = |n: u32| {
                u64::from(out[2][2 * n as usize]) | u64::from(out[2][2 * n as usize + 1]) << 32
            };
            let lanes_of = |k: Lane| lanes.iter().filter(|(_, lane, _)| *lane == k).count() as u64;
            let crossing = lanes_of(Lane::Takes) + lanes_of(Lane::Declines);
            let want = [
                (rt_count::NATIVE, u64::from(THREADS)),
                (rt_count::COMMITS, lanes_of(Lane::Takes)),
                (rt_count::NAT_OWN, 0),
                (rt_count::MASK_WRONG, 0),
                (rt_count::ROUNDS, 5 * crossing),
                (rt_count::NOT_WHOLE, 0),
                (rt_count::NATIVE_LOST, 0),
                (rt_count::UNASSISTED, 0),
                (rt_count::ENTERED, crossing),
                (rt_count::LEAF_GIVEN, crossing),
                (rt_count::DECLINED_INSTANCE, 0),
            ];
            let got: Vec<(u32, u64)> = want.iter().map(|&(n, _)| (n, count(n))).collect();
            assert_eq!(got, want.to_vec(), "check native's counts by rt_count");
        }
    }

    /// The bottom level's root pointer as the title pushes it: the instance node's dword 14
    /// (kind 5 at byte 64), masked to the pointer's bits.
    fn bottom_pointer(word: u32) -> u32 {
        word & crate::bvh::INSTANCE_ROOT_BITS
    }
}
