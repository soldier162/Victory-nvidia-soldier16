//! The lane walk the card drives (`VICTORY_RT_HW=native`, [`super::RAY_QUERY_NATIVE`]
//! and the two modes beside it).
//!
//! The title's lane walk is one loop around one node test. A box test returns
//! up to four child pointers; the title takes the first, pushes the others, and
//! takes a triangle before a box. A pointer of kind 6 (an instance) is answered
//! all ones by the node test and the title enters the instance itself: its mask
//! test, its transform, the bottom level's root. So the walk can be steered by
//! the answers of its box tests alone, and that is what is done here: the first
//! box test of a walk traces the top level's DXR structure once with
//! `FORCE_NON_OPAQUE` (the card commits nothing by itself, every triangle its
//! ray crosses is a candidate at a `Proceed`), and from then on each box test
//! hands the title the instance and the leaf of the next candidate, in the order
//! the title's own loop asks for them. The title's own mask test, transform,
//! culling, opacity rule, candidate block and commit run on what it is handed
//! and decide. When its extent shortened (it committed), the card is told
//! (`CommitNonOpaqueTriangleHit`) and `Proceed` runs again. No lane of such a
//! walk tests a box of the title's tree.
//!
//! The states a lane keeps ([`bvh::NAT_START`] to [`bvh::NAT_AFTER`]) and the
//! answer of each box and triangle test are written out in [`bvh::native_box`]
//! and [`bvh::native_triangle`], the reference this lowering follows value for
//! value (the tests run both). A walk the card cannot drive (no row, a slot the
//! seal does not call whole, a ray the card cannot be given, a candidate that
//! does not resolve to a leaf of the title's) becomes the title's own walk
//! from the origin ([`bvh::NAT_OWN`]), as every lane walk is with the switch
//! off.
//!
//! Where the bytes are: the node tests read the title's nodes through its host
//! copies of title memory ([`Lower::memory`]) as the other walks do, and the
//! slot table's rows, the seal and the leaf tables on the card (the table in an
//! upload buffer the host keeps mapped, the seal and the tables in one buffer
//! of the card's). Nothing here writes memory but the lane's own variables, the
//! counts, and the query. The code runs in the shader, on the card, one lane to
//! a walk, the title's thread having already recorded and submitted it.

use super::guide::{HitOf, Resolved};
use super::{
    Bin, HardwareCheck, HardwareGuide, HardwareMade, HardwareNative, Lower, NodeAt, Query,
    QueryVector, Ray, RayDesc, Shape, Term, UNASSISTED, V, flags, pred, rt_count,
};
use crate::bvh;
use crate::emit::shader::{RT_SEAL_AT, candidate, ray_flags};
use crate::resource::Site;

#[cfg(test)]
thread_local! {
    /// A test's choice for [`seal_at`], for its thread only: the byte of the
    /// leaves' view the seal begins at (the tests have no 64 MiB view).
    pub(in crate::emit) static TEST_SEAL_AT: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}

/// The byte of the leaf tables' buffer the seal's slot words begin at
/// ([`RT_SEAL_AT`]), or a test's choice ([`TEST_SEAL_AT`]).
pub(in crate::emit) fn seal_at() -> u32 {
    #[cfg(test)]
    if let Some(at) = TEST_SEAL_AT.get() {
        return at;
    }
    RT_SEAL_AT
}

#[cfg(test)]
thread_local! {
    /// The masks [`Lower::nat_mask`] chose in a test's lowering, in order: the
    /// constant, or `None` for one computed from a scalar's value.
    pub(in crate::emit) static TEST_MASKS: std::cell::RefCell<Vec<Option<u32>>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// What a node test of a lane walk the card drives works with.
#[derive(Clone, Copy)]
pub(super) struct Native {
    /// What a lane keeps of the walk.
    pub(super) n: HardwareNative,
    /// What it shares with the guided walk (the leaves' view, the roots, the
    /// instance, the leaf and the extent).
    pub(super) kept: HardwareGuide,
    /// What every walk asking the hardware shares (the query of the guide, the
    /// table, the views, the slot).
    pub(super) made: HardwareMade,
    /// `native-card`: the handed leaf's answer is the card's.
    pub(super) card: bool,
    /// `check-native`: the counts.
    pub(super) check: Option<HardwareCheck>,
}

impl<'a> Lower<'a> {
    /// What the node test `site` of a walk works with when it is of a lane
    /// walk the card drives: the host's mode is native, the walk is of the lane
    /// shape and the program keeps the state a driven walk needs. None for
    /// every other node test (the lowering is then what it was).
    pub(super) fn nat_site(&self, site: Site) -> Option<Native> {
        let hw = self.hw.as_ref()?;
        if !hw.native {
            return None;
        }
        let made = hw.made?;
        let (n, kept) = (made.native?, made.guided?);
        let nest = *hw.walks.nest_of.get(&site)?;
        if !matches!(hw.walks.nests.get(nest)?.shape, Shape::Lane { .. }) {
            return None;
        }
        Some(Native {
            n,
            kept,
            made,
            card: hw.card,
            check: made.check,
        })
    }

    /// The instance mask of the driven walk's trace (an `i32`, its low byte
    /// counts), in the current block: the walk's own mask where the host asked
    /// for it ([`super::RAY_QUERY_MASKED`]) and one was recognised
    /// ([`Lower::nat_walk_mask`]), else every instance. `check-native` always
    /// traces with every instance: it counts what the recognised mask would
    /// have hidden instead (`MASK_WRONG`), so the title's own mask test is
    /// what decides while the mask is being proved.
    pub(super) fn nat_mask(&mut self, site: Site) -> V {
        if self.hw_check().is_some() {
            #[cfg(test)]
            TEST_MASKS.with_borrow_mut(|m| m.push(Some(0xFF)));
            return self.s.m.i32(0xFF);
        }
        self.nat_walk_mask(site)
    }

    /// The mask the nest of `site` is recognised to use
    /// ([`crate::emit::walks::WalkMask`]), as an `i32` whose low byte counts,
    /// in the current block: a literal's byte, a scalar's low byte (a value
    /// the lowering cannot give is every instance), or 0xFF when the host did
    /// not ask for the mask or none was recognised.
    fn nat_walk_mask(&mut self, site: Site) -> V {
        use crate::emit::walks::WalkMask;
        let mask = self
            .hw
            .as_ref()
            .filter(|hw| hw.masked)
            .and_then(|hw| {
                hw.walks
                    .nest_of
                    .get(&site)
                    .and_then(|&n| hw.walks.nests.get(n))
            })
            .map_or(WalkMask::All, |nest| nest.mask);
        // (the constants chosen are what the tests read back)
        #[cfg(test)]
        match mask {
            WalkMask::All => TEST_MASKS.with_borrow_mut(|m| m.push(Some(0xFF))),
            WalkMask::Literal(x) => TEST_MASKS.with_borrow_mut(|m| m.push(Some(x & 0xFF))),
            WalkMask::Scalar(_) => {}
        }
        match mask {
            WalkMask::All => self.s.m.i32(0xFF),
            WalkMask::Literal(m) => self.s.m.i32(m & 0xFF),
            WalkMask::Scalar(v) => match self.i32_of(v) {
                Ok(x) => {
                    #[cfg(test)]
                    TEST_MASKS.with_borrow_mut(|m| m.push(None));
                    let (c, low) = (self.cur, self.s.m.i32(0xFF));
                    self.s.m.bin(c, Bin::And, x, low)
                }
                Err(_) => self.s.m.i32(0xFF),
            },
        }
    }

    /// `x == value`, in `block`.
    fn nat_is(&mut self, block: usize, x: V, value: u32) -> V {
        let k = self.s.m.i32(value);
        self.s.m.cmp(block, pred::EQ, x, k)
    }

    /// `a & b` of two booleans, in `block`.
    fn nat_and(&mut self, block: usize, a: V, b: V) -> V {
        self.s.m.bin(block, Bin::And, a, b)
    }

    /// `a | b` of two booleans, in `block`.
    fn nat_or(&mut self, block: usize, a: V, b: V) -> V {
        self.s.m.bin(block, Bin::Or, a, b)
    }

    /// `!a` of a boolean, in `block`.
    fn nat_not(&mut self, block: usize, a: V) -> V {
        let on = self.s.m.bool(true);
        self.s.m.bin(block, Bin::Xor, a, on)
    }

    /// Whether the node (`node`, low and high dwords) is the one kept in the
    /// variables `vars`, in `block`.
    fn nat_place(&mut self, block: usize, node: [V; 2], vars: [V; 2]) -> V {
        let (lo, hi) = (self.s.m.load(block, vars[0]), self.s.m.load(block, vars[1]));
        let same_lo = self.s.m.cmp(block, pred::EQ, node[0], lo);
        let same_hi = self.s.m.cmp(block, pred::EQ, node[1], hi);
        self.nat_and(block, same_lo, same_hi)
    }

    /// The seal's word of slot `k` says whole with the row's start
    /// (`start`, low and high dwords): 1, then the start the slot was sealed
    /// with. Read in the current block from the leaf tables' buffer (`leaves`,
    /// the view of [`super::HardwareGuide::leaves`]) at [`seal_at`] + 16 a slot;
    /// a lane with no row (`mirrored` false) reads slot 0's word and is not
    /// believed. A read past the buffer is zeros, which is not whole. The seal
    /// is on the card and read by the lane only; four dwords of the row and
    /// three of the seal a walk.
    pub(super) fn nat_sealed(&mut self, leaves: V, k: V, mirrored: V, start: [V; 2]) -> V {
        let c = self.cur;
        let zero = self.s.m.i32(0);
        let slot = self.s.m.select(c, mirrored, k, zero);
        let (shift, at) = (self.s.m.i32(4), self.s.m.i32(seal_at()));
        let byte = self.s.m.bin(c, Bin::Shl, slot, shift);
        let byte = self.s.m.bin(c, Bin::Add, byte, at);
        let words = self.bvh_node_words(
            NodeAt::Buffer {
                handle: leaves,
                byte,
            },
            None,
            0,
            3,
        );
        let c = self.cur;
        let one = self.s.m.i32(1);
        let flag = self.s.m.cmp(c, pred::EQ, words[0], one);
        let low = self.s.m.cmp(c, pred::EQ, words[1], start[0]);
        let high = self.s.m.cmp(c, pred::EQ, words[2], start[1]);
        let whole = self.nat_and(c, mirrored, flag);
        let whole = self.nat_and(c, whole, low);
        self.nat_and(c, whole, high)
    }

    /// The box test of a lane walk the card drives ([`bvh::native_box`] is the
    /// reference): four result dwords, from the current block, leaving
    /// `self.cur` at the block it ends in. `site` names the node test (the
    /// instance mask of the trace), `at` the node in title memory, `node` its
    /// address (low and high dwords), `kind` its pointer's low three bits.
    ///
    /// ```text
    /// start    the walk's first test: the rows, the seal, the ray; trace once, then step
    /// driven   state known: where the node is against the roots
    /// quiet    no step of the card's: hand over the instance or the leaf, or leave the walk
    /// ask      the title took or declined what it was handed: commit if its extent shortened
    /// step     the card's next candidate (`nat_advance`): hand over its instance or leaf
    /// decided  the walk's own box test, or the answers above
    /// ```
    ///
    /// With `check-native` ([`Native::check`]) every point the reference names
    /// is counted (`shader.rs` `rt_count`), and the walk goes on after its end
    /// as the title's own ([`bvh::NAT_AFTER`]).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn nat_boxes(
        &mut self,
        w: Native,
        site: Site,
        at: NodeAt,
        node: [V; 2],
        kind: V,
        ray: &Ray,
        sort: bool,
    ) -> [V; 4] {
        let checking = w.check.is_some();
        let (start, driven, quiet, ask, commit) = (
            self.s.m.new_block(),
            self.s.m.new_block(),
            self.s.m.new_block(),
            self.s.m.new_block(),
            self.s.m.new_block(),
        );
        let (step, decided, told, walked, join) = (
            self.s.m.new_block(),
            self.s.m.new_block(),
            self.s.m.new_block(),
            self.s.m.new_block(),
            self.s.m.new_block(),
        );
        let none = self.s.m.i32(bvh::NONE);

        // The entry block: whether this is the walk's first node test.
        let c = self.cur;
        let state = self.s.m.load(c, w.n.state);
        let starting = self.nat_is(c, state, bvh::NAT_START);
        if let Some(check) = w.check {
            // (the tests past the first, in the states the driven walk keeps)
            let mut rounds = self.nat_is(c, state, bvh::NAT_TOP);
            for s in [bvh::NAT_ENTER, bvh::NAT_LEAF, bvh::NAT_DONE] {
                let is = self.nat_is(c, state, s);
                rounds = self.nat_or(c, rounds, is);
            }
            self.hw_count(check, &[(rt_count::ROUNDS, rounds)]);
        }
        let entry = self.cur;
        self.s
            .m
            .terminate(entry, Term::CondBr(starting, start, driven));

        // The first test of the walk: the rows hold the node, the seal says
        // the slot whole, and the card can be given the ray; then one trace
        // and the first step.
        self.cur = start;
        self.s.flags |= flags::INT64;
        let tested = self.join64(node[0], node[1]);
        let (k, header) = self.hw_rows(w.made.table, tested, true);
        let zero = self.s.m.i32(0);
        let mirrored = self.s.m.cmp(self.cur, pred::SGE, k, zero);
        let whole = self.nat_sealed(w.kept.leaves, k, mirrored, header);
        let fine = self.hw_finite(self.cur, ray);
        let c = self.cur;
        let go = self.nat_and(c, mirrored, whole);
        let go = self.nat_and(c, go, fine);
        if let Some(check) = w.check {
            let unsealed = self.nat_not(c, whole);
            let not_whole = self.nat_and(c, mirrored, unsealed);
            let unassisted = self.nat_not(c, go);
            self.hw_count(
                check,
                &[
                    (rt_count::NOT_WHOLE, not_whole),
                    (rt_count::UNASSISTED, unassisted),
                ],
            );
        }
        let (trace, lost) = (self.s.m.new_block(), self.s.m.new_block());
        let before = self.cur;
        self.s.m.terminate(before, Term::CondBr(go, trace, lost));
        // Not driven: the walk is the title's alone.
        let (own, unassisted) = (self.s.m.i32(bvh::NAT_OWN), self.s.m.i32(UNASSISTED));
        self.s.m.store(lost, w.n.state, own);
        self.s.m.store(lost, w.made.slot, unassisted);
        self.s.m.terminate(lost, Term::Br(decided));
        // The trace: every triangle is a candidate (the query's own flag), no
        // flags of its own, from 0 to the extent the title tests boxes to.
        self.s.m.store(trace, w.made.slot, k);
        self.s.m.store(trace, w.kept.root[0], node[0]);
        self.s.m.store(trace, w.kept.root[1], node[1]);
        self.s.m.store(trace, w.n.head[0], header[0]);
        self.s.m.store(trace, w.n.head[1], header[1]);
        let index = self.s.m.bin(trace, Bin::Add, w.made.views, k);
        let structure = self.s.structure_handle(trace, index, true);
        self.cur = trace;
        let mask = self.nat_mask(site);
        let (no_flags, at_origin) = (self.s.m.i32(ray_flags::NONE), self.s.m.f32(0));
        let desc = RayDesc {
            origin: ray.origin,
            t_min: at_origin,
            direction: ray.direction,
            t_max: ray.extent,
        };
        self.s
            .trace_ray_inline(trace, w.n.query, structure, no_flags, mask, &desc);
        if let Some(check) = w.check {
            let traced = self.s.m.bool(true);
            self.hw_count(check, &[(rt_count::NATIVE, traced)]);
        }
        let trace_end = self.cur;
        self.s.m.terminate(trace_end, Term::Br(step));

        // The walk is on: where the node is against the roots the lane kept,
        // and which state it is in.
        self.cur = driven;
        let at_root = self.nat_place(driven, node, w.kept.root);
        let at_bottom = self.nat_place(driven, node, w.kept.bottom);
        let not_root = self.nat_not(driven, at_root);
        let at_bottom = self.nat_and(driven, at_bottom, not_root);
        let topped = self.nat_is(driven, state, bvh::NAT_TOP);
        let entered = self.nat_is(driven, state, bvh::NAT_ENTER);
        let leafed = self.nat_is(driven, state, bvh::NAT_LEAF);
        let done = self.nat_is(driven, state, bvh::NAT_DONE);
        let owned = self.nat_is(driven, state, bvh::NAT_OWN);
        let after = self.nat_is(driven, state, bvh::NAT_AFTER);
        // (the title would not enter the instance it was handed, or it is
        // back at a root with a candidate's hit in or declined)
        let declined = self.nat_and(driven, entered, at_root);
        let roots = self.nat_or(driven, at_root, at_bottom);
        let back = self.nat_and(driven, leafed, roots);
        let asking = self.nat_or(driven, declined, back);
        self.s.m.terminate(driven, Term::CondBr(asking, ask, quiet));

        // No step of the card's: hand over the instance or the leaf already
        // resolved, or leave the walk.
        self.cur = quiet;
        let give_instance = self.nat_and(quiet, topped, at_root);
        let give_leaf = self.nat_and(quiet, entered, at_bottom);
        let own_walk = self.nat_or(quiet, owned, after);
        let resume = if checking {
            self.nat_and(quiet, done, at_root)
        } else {
            self.s.m.bool(false)
        };
        let handing = self.nat_or(quiet, give_instance, give_leaf);
        let known = self.nat_or(quiet, handing, done);
        let known = self.nat_or(quiet, known, own_walk);
        let strayed = self.nat_not(quiet, known);
        let q_own = self.nat_or(quiet, own_walk, strayed);
        let q_own = self.nat_or(quiet, q_own, resume);
        // (the next state: later rows win, as `hw_guided_boxes`' loop does)
        let mut next = state;
        for (holds, then) in [
            (give_instance, bvh::NAT_ENTER),
            (give_leaf, bvh::NAT_LEAF),
            (resume, bvh::NAT_AFTER),
            (strayed, bvh::NAT_OWN),
        ] {
            let then = self.s.m.i32(then);
            next = self.s.m.select(quiet, holds, then, next);
        }
        self.s.m.store(quiet, w.n.state, next);
        let (waiting, inside) = (
            self.s.m.load(quiet, w.n.index),
            self.s.m.load(quiet, w.n.cur),
        );
        let inside = self.s.m.select(quiet, give_leaf, waiting, inside);
        self.s.m.store(quiet, w.n.cur, inside);
        let was = self.s.m.load(quiet, w.kept.extent);
        let extent = self.s.m.select(quiet, give_leaf, ray.extent, was);
        self.s.m.store(quiet, w.kept.extent, extent);
        let (instance, leaf) = (
            self.s.m.load(quiet, w.kept.instance),
            self.s.m.load(quiet, w.kept.leaf),
        );
        let (root_pointer, bottom_pointer) = (
            self.s.m.load(quiet, w.kept.root_pointer),
            self.s.m.load(quiet, w.n.bottom_ptr),
        );
        let q_first = self.s.m.select(quiet, give_leaf, leaf, none);
        let q_first = self.s.m.select(quiet, give_instance, instance, q_first);
        let q_second = self.s.m.select(quiet, give_leaf, bottom_pointer, none);
        let q_second = self
            .s
            .m
            .select(quiet, give_instance, root_pointer, q_second);
        if let Some(check) = w.check {
            // The counts this walk makes. Only a walk that keeps the hidden variable (the
            // mask asked for) counts MASK_WRONG: plain check-native emits no extra wave
            // reduction, so its bytes stay as they were.
            let mut counts = vec![
                (rt_count::ENTERED, give_leaf),
                (rt_count::LEAF_GIVEN, give_leaf),
                (rt_count::NAT_OWN, strayed),
            ];
            if let Some(hidden) = w.n.hidden {
                // (the title entered an instance the recognised mask would have
                // hidden from the trace: the mask is wrong, and stays off)
                let was = self.s.m.load(quiet, hidden);
                let set = self.nat_is(quiet, was, 1);
                let wrong = self.nat_and(quiet, give_leaf, set);
                counts.push((rt_count::MASK_WRONG, wrong));
            }
            self.hw_count(check, &counts);
        }
        let quiet_end = self.cur;
        self.s.m.terminate(quiet_end, Term::Br(decided));

        // A candidate is waiting: the title took what it was handed (its
        // extent shortened at the candidate's end or nearer: tell the card),
        // or declined the instance (remember it).
        self.cur = ask;
        let t = self.s.query(ask, w.n.query, Query::CandidateTriangleRayT);
        let end = self.hw_end(t);
        let kept_extent = self.s.m.load(ask, w.kept.extent);
        let shorter = self.s.m.cmp(ask, pred::OLT, ray.extent, kept_extent);
        let near = self.s.m.cmp(ask, pred::OLE, ray.extent, end);
        let arrived = self.nat_and(ask, shorter, near);
        let arrived = self.nat_and(ask, back, arrived);
        let (waiting, skipped) = (self.s.m.load(ask, w.n.index), self.s.m.load(ask, w.n.skip));
        let skipped = self.s.m.select(ask, declined, waiting, skipped);
        self.s.m.store(ask, w.n.skip, skipped);
        if let Some(check) = w.check {
            self.hw_count(
                check,
                &[
                    (rt_count::COMMITS, arrived),
                    (rt_count::DECLINED_INSTANCE, declined),
                ],
            );
        }
        let ask_end = self.cur;
        self.s
            .m
            .terminate(ask_end, Term::CondBr(arrived, commit, step));
        self.s.commit_triangle(commit, w.n.query);
        self.s.m.terminate(commit, Term::Br(step));

        // The card's next candidate: three ways in (the trace, the ask with
        // or without a commit); what the test was is what decides the answer.
        let i1 = self.s.t.i1;
        let p_root = self.s.m.phi(step, i1);
        let p_back = self.s.m.phi(step, i1);
        let (yes, no) = (self.s.m.bool(true), self.s.m.bool(false));
        self.s.m.set_phi(
            p_root,
            vec![(yes, trace_end), (at_root, ask_end), (at_root, commit)],
        );
        self.s.m.set_phi(
            p_back,
            vec![(no, trace_end), (back, ask_end), (back, commit)],
        );
        self.cur = step;
        let (outcome, candidate_index) = self.nat_advance(w, site);
        let s = self.cur;
        let found = self.nat_is(s, outcome, 1);
        let nothing = self.nat_is(s, outcome, 0);
        let anomaly = self.nat_is(s, outcome, 2);
        // (a candidate of the instance the title is inside, met at a root of
        // it: its next leaf)
        let inside = self.s.m.load(s, w.n.cur);
        let same_instance = self.s.m.cmp(s, pred::EQ, candidate_index, inside);
        let not_top = self.nat_not(s, p_root);
        let same = self.nat_and(s, found, p_back);
        let same = self.nat_and(s, same, not_top);
        let give_leaf = self.nat_and(s, same, same_instance);
        let not_same = self.nat_not(s, give_leaf);
        let give_instance = self.nat_and(s, found, not_same);
        let give_instance = self.nat_and(s, give_instance, p_root);
        let resume = if checking {
            self.nat_and(s, nothing, p_root)
        } else {
            self.s.m.bool(false)
        };
        let stray = self.nat_and(s, anomaly, p_root);
        let a_own = self.nat_or(s, stray, resume);
        // (a candidate of another instance met at the bottom level's root
        // leaves the state at TOP: the title goes back to the top level)
        let mut next = self.s.m.i32(bvh::NAT_TOP);
        for (holds, then) in [
            (give_instance, bvh::NAT_ENTER),
            (give_leaf, bvh::NAT_LEAF),
            (nothing, bvh::NAT_DONE),
            (resume, bvh::NAT_AFTER),
            (anomaly, bvh::NAT_OWN),
        ] {
            let then = self.s.m.i32(then);
            next = self.s.m.select(s, holds, then, next);
        }
        self.s.m.store(s, w.n.state, next);
        let was = self.s.m.load(s, w.kept.extent);
        let extent = self.s.m.select(s, give_leaf, ray.extent, was);
        self.s.m.store(s, w.kept.extent, extent);
        let (instance, leaf) = (
            self.s.m.load(s, w.kept.instance),
            self.s.m.load(s, w.kept.leaf),
        );
        let (root_pointer, bottom_pointer) = (
            self.s.m.load(s, w.kept.root_pointer),
            self.s.m.load(s, w.n.bottom_ptr),
        );
        let a_first = self.s.m.select(s, give_leaf, leaf, none);
        let a_first = self.s.m.select(s, give_instance, instance, a_first);
        let a_second = self.s.m.select(s, give_leaf, bottom_pointer, none);
        let a_second = self.s.m.select(s, give_instance, root_pointer, a_second);
        if let Some(check) = w.check {
            self.hw_count(
                check,
                &[
                    (rt_count::LEAF_GIVEN, give_leaf),
                    (rt_count::NAT_OWN, anomaly),
                ],
            );
        }
        let step_end = self.cur;
        self.s.m.terminate(step_end, Term::Br(decided));

        // The three ways meet: what the test answers, and whether the title's
        // own box test answers it instead.
        let (i32t, i1t) = (self.s.t.i32, self.s.t.i1);
        let first = self.s.m.phi(decided, i32t);
        self.s.m.set_phi(
            first,
            vec![(none, lost), (q_first, quiet_end), (a_first, step_end)],
        );
        let second = self.s.m.phi(decided, i32t);
        self.s.m.set_phi(
            second,
            vec![(none, lost), (q_second, quiet_end), (a_second, step_end)],
        );
        let own = self.s.m.phi(decided, i1t);
        let yes = self.s.m.bool(true);
        self.s.m.set_phi(
            own,
            vec![(yes, lost), (q_own, quiet_end), (a_own, step_end)],
        );
        self.s.m.terminate(decided, Term::CondBr(own, walked, told));
        self.s.m.terminate(told, Term::Br(join));
        // The title's own box test from the origin, once.
        self.cur = walked;
        let ids = self.bvh_boxes(at, kind, ray, sort, None);
        let walked_end = self.cur;
        self.s.m.terminate(walked_end, Term::Br(join));
        self.cur = join;
        let answers = [first, second, none, none];
        let mut out = [none; 4];
        for (k, id) in out.iter_mut().enumerate() {
            let phi = self.s.m.phi(join, i32t);
            self.s
                .m
                .set_phi(phi, vec![(answers[k], told), (ids[k], walked_end)]);
            *id = phi;
        }
        out
    }

    /// The card's next candidate for a driven walk, from the current block:
    /// `Proceed` in a loop that passes over the candidates of the instance the
    /// title declined and resolves the first other one to the title's instance,
    /// top level's root, bottom level's root and leaf ([`Lower::hw_resolve`]
    /// on the candidate's accessors), keeping them in the lane's variables.
    /// Returns, in the block it ends in (`self.cur`), the outcome (0: no
    /// candidate, 1: a candidate resolved to a leaf, 2: an anomaly, a
    /// procedural candidate or one that does not resolve) and the candidate's
    /// instance index (-1 for the first and the last). `Proceed`'s result is
    /// only ever a branch condition (`Shader::proceed`).
    pub(super) fn nat_advance(&mut self, w: Native, site: Site) -> (V, V) {
        let q = w.n.query;
        let (step, cand, tri, resolve, out) = (
            self.s.m.new_block(),
            self.s.m.new_block(),
            self.s.m.new_block(),
            self.s.m.new_block(),
            self.s.m.new_block(),
        );
        let from = self.cur;
        self.s.m.terminate(from, Term::Br(step));
        // The card's next candidate: none ends the loop (no candidate).
        let more = self.s.proceed(step, q);
        self.s.m.terminate(step, Term::CondBr(more, cand, out));
        // A procedural candidate is an anomaly: a box must never read as a
        // miss, and with the seal no whole slot holds one.
        let kind = self.s.query(cand, q, Query::CandidateType);
        let procedural = self.s.m.i32(candidate::PROCEDURAL_PRIMITIVE);
        let boxed = self.s.m.cmp(cand, pred::EQ, kind, procedural);
        self.s.m.terminate(cand, Term::CondBr(boxed, out, tri));
        // An instance the title declined: the next candidate.
        let index = self.s.query(tri, q, Query::CandidateInstanceIndex);
        let declined = self.s.m.load(tri, w.n.skip);
        let passed = self.s.m.cmp(tri, pred::EQ, index, declined);
        self.s.m.terminate(tri, Term::CondBr(passed, step, resolve));
        // The candidate against the title's own structure.
        self.cur = resolve;
        let at = [
            self.s.m.load(resolve, w.n.head[0]),
            self.s.m.load(resolve, w.n.head[1]),
            self.s.m.load(resolve, w.kept.root[0]),
            self.s.m.load(resolve, w.kept.root[1]),
        ];
        let Resolved {
            valid,
            instance,
            instance_at,
            root_pointer,
            bottom,
            bottom_pointer,
            leaf,
            triangle,
            ..
        } = self.hw_resolve(w.kept, q, at, None, HitOf::Candidate, true);
        // `check-native` with the mask asked for: whether the recognised mask
        // would have hidden this instance from the trace, from the mask byte
        // of its node (dword 12, bits 31:24) read through title memory as the
        // resolve's own loads are, every lane in the block running. Zero
        // where the node's page has no copy (the resolve is not valid then).
        let hidden = match w.n.hidden {
            Some(hidden) => {
                let (node, there) = self.hw_node(instance_at[0], instance_at[1]);
                let word = self.bvh_node_words(node, None, 48, 1)[0];
                let c = self.cur;
                let (k24, zero) = (self.s.m.i32(24), self.s.m.i32(0));
                let byte = self.s.m.bin(c, Bin::LShr, word, k24);
                let mask = self.nat_walk_mask(site);
                let shared = self.s.m.bin(c, Bin::And, byte, mask);
                let none = self.s.m.cmp(c, pred::EQ, shared, zero);
                Some((hidden, self.nat_and(c, there, none)))
            }
            None => None,
        };
        let e = self.cur;
        if let Some((var, hid)) = hidden {
            let (one, zero) = (self.s.m.i32(1), self.s.m.i32(0));
            let hid = self.s.m.select(e, hid, one, zero);
            self.s.m.store(e, var, hid);
        }
        let none = self.s.m.i32(bvh::NONE);
        let has_leaf = self.s.m.cmp(e, pred::NE, leaf, none);
        let ok = self.nat_and(e, valid, has_leaf);
        self.s.m.store(e, w.kept.instance, instance);
        self.s.m.store(e, w.kept.root_pointer, root_pointer);
        self.s.m.store(e, w.kept.bottom[0], bottom[0]);
        self.s.m.store(e, w.kept.bottom[1], bottom[1]);
        self.s.m.store(e, w.n.bottom_ptr, bottom_pointer);
        self.s.m.store(e, w.kept.leaf, leaf);
        // (asked for, so always there)
        if let Some(triangle) = triangle {
            self.s.m.store(e, w.n.tri[0], triangle[0]);
            self.s.m.store(e, w.n.tri[1], triangle[1]);
        }
        self.s.m.store(e, w.n.index, index);
        let (one, two) = (self.s.m.i32(1), self.s.m.i32(2));
        let got = self.s.m.select(e, ok, one, two);
        self.s.m.terminate(e, Term::Br(out));
        // The loop's ways out: no candidate, an anomaly, a candidate.
        let (zero, minus) = (self.s.m.i32(0), self.s.m.i32(u32::MAX));
        let i32t = self.s.t.i32;
        let outcome = self.s.m.phi(out, i32t);
        self.s
            .m
            .set_phi(outcome, vec![(zero, step), (two, cand), (got, e)]);
        let candidate_index = self.s.m.phi(out, i32t);
        self.s.m.set_phi(
            candidate_index,
            vec![(minus, step), (minus, cand), (index, e)],
        );
        self.cur = out;
        (outcome, candidate_index)
    }

    /// The triangle test of a lane walk the card drives ([`bvh::native_triangle`]
    /// is the reference): four result dwords, from the current block, leaving
    /// `self.cur` at the block it ends in. `at`, `node`, `kind` as for
    /// [`Lower::nat_boxes`]. The title's own test where the walk is its own and
    /// at the leaf the card presented (`native-card`: the card's answer from its
    /// distance, barycentrics and face, which are the title's bits: the
    /// title's denominator is positive for what DXR calls front facing in an
    /// instance without the counter-clockwise flag, and dividing by plus or
    /// minus 1.0 is exact); a miss for every other test of a driven walk.
    pub(super) fn nat_triangle(
        &mut self,
        w: Native,
        at: NodeAt,
        node: [V; 2],
        kind: V,
        ray: &Ray,
    ) -> [V; 4] {
        let c = self.cur;
        let state = self.s.m.load(c, w.n.state);
        let start = self.nat_is(c, state, bvh::NAT_START);
        let owned = self.nat_is(c, state, bvh::NAT_OWN);
        let after = self.nat_is(c, state, bvh::NAT_AFTER);
        let own = self.nat_or(c, start, owned);
        let own = self.nat_or(c, own, after);
        // (the leaf's node as the lane keeps it: the address with the half
        // or'ed into its low dword)
        let named = self.s.m.bin(c, Bin::Or, node[0], kind);
        let (want_lo, want_hi) = (self.s.m.load(c, w.n.tri[0]), self.s.m.load(c, w.n.tri[1]));
        let same_lo = self.s.m.cmp(c, pred::EQ, named, want_lo);
        let same_hi = self.s.m.cmp(c, pred::EQ, node[1], want_hi);
        let leafed = self.nat_is(c, state, bvh::NAT_LEAF);
        let handed = self.nat_and(c, same_lo, same_hi);
        let handed = self.nat_and(c, leafed, handed);
        if let Some(check) = w.check {
            let mut rounds = self.nat_is(c, state, bvh::NAT_TOP);
            for s in [bvh::NAT_ENTER, bvh::NAT_LEAF, bvh::NAT_DONE] {
                let is = self.nat_is(c, state, s);
                rounds = self.nat_or(c, rounds, is);
            }
            self.hw_count(check, &[(rt_count::ROUNDS, rounds)]);
        }
        let real = if w.card {
            own
        } else {
            self.nat_or(self.cur, own, handed)
        };
        let (test, other, join) = (
            self.s.m.new_block(),
            self.s.m.new_block(),
            self.s.m.new_block(),
        );
        let head = self.cur;
        self.s.m.terminate(head, Term::CondBr(real, test, other));
        // The title's own test.
        self.cur = test;
        let own_test = self.bvh_triangle(at, kind, ray);
        // Check native: a hit of the title's short of the extent once the
        // driven walk is over (an upper bound of what it lost: the title's
        // walk meets the triangles it was handed again).
        if let Some(check) = w.check {
            let c = self.cur;
            let miss = self.s.m.i32(bvh::MISS[0].to_bits());
            let hit = self.s.m.cmp(c, pred::NE, own_test[0], miss);
            let (num, den) = (self.as_float(own_test[0]), self.as_float(own_test[1]));
            let t = self.s.m.bin(c, Bin::SDiv, num, den);
            let fzero = self.s.m.f32(0);
            let ahead = self.s.m.cmp(c, pred::OGE, t, fzero);
            let short = self.s.m.cmp(c, pred::OLT, t, ray.extent);
            let candidate = self.nat_and(c, hit, ahead);
            let candidate = self.nat_and(c, candidate, short);
            let lost = self.nat_and(c, after, candidate);
            self.hw_count(check, &[(rt_count::NATIVE_LOST, lost)]);
        }
        let test_end = self.cur;
        self.s.m.terminate(test_end, Term::Br(join));
        // Any other test of a driven walk: a miss, but at the leaf the card
        // presented in `native-card`, which answers from the card.
        let miss = bvh::MISS.map(|f| self.s.m.i32(f.to_bits()));
        let i32t = self.s.t.i32;
        let mut results = Vec::with_capacity(4);
        let mut ways: Vec<(Vec<V>, usize)> = vec![(own_test.to_vec(), test_end)];
        if w.card {
            let (carded, missed) = (self.s.m.new_block(), self.s.m.new_block());
            self.s
                .m
                .terminate(other, Term::CondBr(handed, carded, missed));
            self.s.m.terminate(missed, Term::Br(join));
            ways.push((miss.to_vec(), missed));
            // The card's distance, barycentrics and face of the candidate
            // presented: (s*t, s, s*u, s*v) with s plus or minus 1.0.
            self.cur = carded;
            let q = w.n.query;
            let t = self.s.query(carded, q, Query::CandidateTriangleRayT);
            let u = self
                .s
                .query_vector(carded, q, QueryVector::CandidateTriangleBarycentrics, 0);
            let v = self
                .s
                .query_vector(carded, q, QueryVector::CandidateTriangleBarycentrics, 1);
            let front = self.s.query(carded, q, Query::CandidateTriangleFrontFace);
            let (plus, minus) = (
                self.s.m.f32(1.0f32.to_bits()),
                self.s.m.f32((-1.0f32).to_bits()),
            );
            let s = self.s.m.select(carded, front, plus, minus);
            let st = self.s.m.bin(carded, Bin::Mul, s, t);
            let su = self.s.m.bin(carded, Bin::Mul, s, u);
            let sv = self.s.m.bin(carded, Bin::Mul, s, v);
            let answer = [st, s, su, sv].map(|f| self.as_int(f));
            self.s.m.terminate(carded, Term::Br(join));
            ways.push((answer.to_vec(), carded));
        } else {
            self.s.m.terminate(other, Term::Br(join));
            ways.push((miss.to_vec(), other));
        }
        self.cur = join;
        for k in 0..4 {
            let phi = self.s.m.phi(join, i32t);
            self.s.m.set_phi(
                phi,
                ways.iter().map(|(words, from)| (words[k], *from)).collect(),
            );
            results.push(phi);
        }
        [results[0], results[1], results[2], results[3]]
    }
}
