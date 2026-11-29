//! What a walk's trace tells it, and the box test that heeds it: a walk the
//! card's ray tracing cores said misses ends where it is, and a lane walk
//! whose trace hit a triangle is guided to the title's own instance and leaf.
//!
//! In [`super::RAY_QUERY_ON`] and [`super::RAY_QUERY_CHECK_GUIDED`] each
//! lane keeps, beside its slot and where its boxes begin
//! ([`super::HardwareMade`]), what its last trace in this walk told it
//! (`walk_guide`):
//!
//! ```text
//! walk's reset, ray not given to the card:   bvh::GUIDE_NONE
//! trace committed nothing:                   bvh::GUIDE_MISS
//! trace hit a triangle (wave walks: a bound), the veto:  bvh::GUIDE_NONE
//! lane walk's trace hit a triangle, checked: bvh::GUIDE_ROOT (the guided walk, below)
//! box test, told GUIDE_MISS:                 four bvh::NONE, no node word read
//! box test, told GUIDE_NONE:                 the title's box test from `from`
//! triangle test:                             the title's, untouched
//! ```
//!
//! Why a miss may end the walk: the trace ([`Lower::hw_world`]) is of the
//! whole top level the walk's root is in, from the ray's origin to the
//! extent the title tests boxes to, through every instance (mask 0xFF),
//! with every triangle committed as found (FORCE_OPAQUE) and no face
//! culled, on the rows and under the freshness rules the bound already
//! trusts. Inside a mesh the card hits wherever the console's test does
//! (`rayquery_tests.rs`), so a ray the card says hits nothing has no hit for
//! the title's walk to find, and a box test that enters no child gives the
//! title's own code a ray that misses every box: nothing is pushed, and the
//! walk ends at its root. The extent only shortens within a walk, so the
//! miss holds for the rest of it; the walk's resets let it go.
//!
//! The one known exception is a ray exactly on a mesh's outer border, which
//! the console's test counts as a hit and DXR's does not (DXR gives a point
//! on an edge to one triangle only). [`super::RAY_QUERY_CHECK`] counts the
//! title's hits in walks whose trace missed (`ON_MISS`): those are what
//! this end loses, and must stay a small part of the hits it counts.
//!
//! In the wave shape each lane tests the wave's node with its own ray: a
//! lane told of a miss answers four `NONE`, exactly what the title's code
//! sees for a ray that misses the node's boxes, and the wave walks on for
//! the other lanes. The bottom level's box test heeds the guide as the top
//! level's does: a ray that hits nothing in the world hits nothing in an
//! instance.
//!
//! # The guided lane walk
//!
//! A lane walk's trace that hit a triangle is checked against the title's
//! own structure ([`Lower::hw_guide`]): DXR's instance index is the title's
//! record index (the host's instance records are the title's, in order),
//! so the hit's instance node is the top level's `CommittedInstanceIndex`th,
//! and it must say so itself (its dword 28); the walk must be at the top
//! level's root; and the instance's contribution names the host's table of
//! the bottom level's leaves (`shader.rs` `RT_LEAF_VIEW`), whose entry for
//! the hit's geometry and primitive names a triangle node that holds them.
//! Where all of it holds, the walk's box tests go by [`bvh::guide_box`]:
//!
//! ```text
//! root (ROOT):                       [instance, root, NONE, NONE], no node read: the title
//!                                    enters the instance itself (mask, transform) and pushes
//!                                    the root, to come back to it
//! bottom level's root (INSTANCE):    [leaf, NONE, NONE, NONE]: the title runs its own
//!                                    triangle test, pair test, any-hit code and commit;
//!                                    without a leaf its box test, capped at the hit's end
//! inside the bottom level (INSIDE):  its box test, capped at the hit's end
//! root again (INSTANCE, INSIDE):     the title's hit at the card's (bvh::arrived: an extent
//!                                    below the one the walk was guided with, at bvh::hw_end
//!                                    or nearer): four NONE, the walk over (DONE); else the
//!                                    bounded walk (NONE)
//! ```
//!
//! A walk is guided only where its instance has a table: a bottom level of
//! a geometry that asks its any-hit code once a hit (Direct3D's
//! NO_DUPLICATE_ANYHIT_INVOCATION) has none (`rt_leaves.rs`), since a
//! decline would have the bounded walk test its triangle a second time.
//! Without that flag Direct3D lets a candidate be handed to the program more
//! than once, so the title's candidate block takes a second test as it
//! must on any DXR walk.
//!
//! A hit the title's own code declines (an instance its mask or culling
//! skips, a triangle its any-hit code lets through, a ray on the border
//! between two triangles) shows at the root as an extent past the hit's
//! end, and the rest is the bounded walk from the root, which is right:
//! the card's trace is of a superset of what the title's walk can hit, so
//! no hit of the title's is nearer than `from`. A program that takes the
//! first hit it finds ends at its own commit. A trace whose hit does not
//! check out leaves the guide at `GUIDE_NONE`, the bound. Wave walks are
//! not guided: their top level is walked by the whole wave.
//!
//! # Check guided
//!
//! In [`super::RAY_QUERY_CHECK_GUIDED`] a lane walk is guided as on, but a
//! walk that is done does not end: its box tests go on as the title's own
//! (`bvh::guide_box` counting), from the root again, its extent the title's
//! hit, so the rest of the title's whole walk runs behind the guided one and
//! anything it finds is what ending would have lost. The walks count, into
//! `shader.rs` `rt_count` from `GUIDED` on, once a wave as check mode does:
//!
//! ```text
//! the first trace (hw_guide):  GUIDED where its hit checks out; INSTANCE_BAD where it hit and
//!                              does not (the host's instances not the title's in order);
//!                              LEAF_REFUSED where guided with no leaf to hand over
//! a box test (bvh::guide_counted):  ENTERED, LEAF_GIVEN, REVISIT_DONE, DECLINED_INSTANCE,
//!                              DECLINED_TRIANGLE: the steps the guided walk took
//! every node test (hw_visit):  VISITS in the guided part (bvh::guide_visit), LONG past
//!                              bvh::LONG_WALK; LATE_COMMIT where a done walk's extent is below
//!                              the one it was done with (once a walk; must be 0)
//! a triangle test (hw_guided_triangle):  LATE_CANDIDATE, a title hit short of the extent once
//!                              done; at the triangle the card hit, in the leaf handed over,
//!                              LEAF_TESTED and of those T_OFF, UV_OFF, FACING_OFF
//!                              (bvh::hit_t_off, bvh::uv_off, bvh::facing_off); a second
//!                              test of it after a decline (the bounded walk from the root)
//!                              counts in LEAF_TESTED too, so LEAF_TESTED past LEAF_GIVEN is
//!                              the title's candidate block run twice for one triangle
//! ```
//!
//! For a program that commits its nearest hit, a guided walk equal to the
//! title's whole walk shows as LATE_COMMIT and LATE_CANDIDATE 0, and done
//! with the declines adding up to the walks guided. The card's attributes
//! are kept at the guided trace (the query may trace again before the leaf
//! is tested), and the leaf's triangle is known by its node's address and
//! kind, which is what the title's 64-bit node test is given.

use super::{Bin, Cast, GuideCheck, HardwareCheck, HardwareGuide, Lower, NodeAt, Query, QueryVector, Ray, Shape, Term, V, flags, pred, rt_count};
use crate::bvh;
use crate::emit::shader::{LEAF_TABLE_BYTES, RT_LEAF_STEP};
use crate::resource::Site;

/// Which hit of the query a resolve reads ([`Lower::hw_resolve`]).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum HitOf {
    /// The committed hit (`Committed*`): a guided walk's trace.
    Committed,
    /// The candidate at hand (`Candidate*`): a driven walk's step.
    Candidate,
}

/// What the title's own structure says of a hit of the card's
/// ([`Lower::hw_resolve`]); every value is of the block the resolve ends in.
#[derive(Clone, Copy)]
pub(super) struct Resolved {
    /// The instance node is the hit's and the walk's root is the top level's.
    pub(super) checked: V,
    /// `checked`, and `first` where one was given.
    pub(super) valid: V,
    /// The hit's distance.
    pub(super) t: V,
    /// The instance's pointer as the title's box nodes hold it (kind 6).
    pub(super) instance: V,
    /// The instance's node address in title memory, low and high dwords
    /// (where its mask word is, `native.rs` `nat_advance`).
    pub(super) instance_at: [V; 2],
    /// The top level's root pointer.
    pub(super) root_pointer: V,
    /// The bottom level's root: its address, low and high dwords.
    pub(super) bottom: [V; 2],
    /// The bottom level's root pointer as the title's box nodes hold it.
    pub(super) bottom_pointer: V,
    /// The leaf's pointer, or `bvh::NONE`.
    pub(super) leaf: V,
    /// The leaf's node address, the half or'ed into the low dword; where asked for.
    pub(super) triangle: Option<[V; 2]>,
}

impl<'a> Lower<'a> {
    /// Whether the node test `site` is of a lane walk the card guides
    /// ([`super::HardwareWalks::guide`]): its walk is of the lane shape and
    /// the program keeps what a guided walk needs.
    pub(super) fn hw_guides(&self, site: Site) -> bool {
        let Some(hw) = self.hw.as_ref() else {
            return false;
        };
        if !hw.made.is_some_and(|m| m.guided.is_some()) {
            return false;
        }
        let Some(&nest) = hw.walks.nest_of.get(&site) else {
            return false;
        };
        hw.walks.nests.get(nest).is_some_and(|n| matches!(n.shape, Shape::Lane { .. }))
    }

    /// The box test of a node test ([`Lower::bvh_boxes`]) heeding what the
    /// walk's trace told the lane ([`bvh::boxes_guided`]): where a walk
    /// ends on the card's miss and the node test is one of such a walk
    /// (`start` given), a lane told [`bvh::GUIDE_MISS`] enters no child and
    /// reads no node word; the others, and every node test elsewhere, run
    /// the box test as it was. A lane walk the card guides (`guided`) goes
    /// by the guided walk's table instead ([`Lower::hw_guided_boxes`]).
    /// Starts in the current block and leaves `self.cur` at the block it
    /// ends in.
    pub(super) fn hw_boxes(&mut self, at: NodeAt, kind: V, ray: &Ray, sort: bool, start: Option<V>, guided: bool) -> [V; 4] {
        // (no walk asking the hardware here, or one that does not end on a
        // miss: the box test alone, the same instructions as before)
        let made = self.hw.as_ref().and_then(|h| h.made);
        let guide = made.and_then(|m| m.guide);
        let (Some(guide), Some(_)) = (guide, start) else {
            return self.bvh_boxes(at, kind, ray, sort, start);
        };
        // A lane walk the card guides: its node is in title memory, as
        // every walk's that asks the hardware is.
        if let (true, Some(kept), NodeAt::Memory { low, high, .. }) = (guided, made.and_then(|m| m.guided), at) {
            let counting = self.hw.as_ref().is_some_and(|h| h.check);
            return self.hw_guided_boxes(kept, guide, at, [low, high], kind, ray, sort, start, counting);
        }
        // What the lane's last trace in this walk told it.
        let c = self.cur;
        let told = self.s.m.load(c, guide);
        let miss = self.s.m.i32(bvh::GUIDE_MISS);
        let missed = self.s.m.cmp(c, pred::EQ, told, miss);
        let (ended, walked, join) = (self.s.m.new_block(), self.s.m.new_block(), self.s.m.new_block());
        self.s.m.terminate(c, Term::CondBr(missed, ended, walked));
        // Told of a miss: no child entered, nothing read.
        self.s.m.terminate(ended, Term::Br(join));
        // Told nothing: the title's box test from where the walk begins.
        self.cur = walked;
        let ids = self.bvh_boxes(at, kind, ray, sort, start);
        let walked_end = self.cur;
        self.s.m.terminate(walked_end, Term::Br(join));
        // The two ways meet: four ids a lane.
        self.cur = join;
        let (i32t, none) = (self.s.t.i32, self.s.m.i32(bvh::NONE));
        let mut out = [none; 4];
        for (k, id) in out.iter_mut().enumerate() {
            let phi = self.s.m.phi(join, i32t);
            self.s.m.set_phi(phi, vec![(none, ended), (ids[k], walked_end)]);
            *id = phi;
        }
        out
    }

    /// The box test of a lane walk the card guides, by [`bvh::guide_box`]:
    /// the lane's state (`guide`), where its node (`node`, low and high
    /// dwords of the address) is against the top level's root and the
    /// bottom level's, whether its hit has a leaf, and the ray's extent
    /// against [`bvh::hw_end`] of the hit. The tests that read no node
    /// (a miss, guided, the leaf, done) answer at once; the others are the
    /// title's box test from where the walk begins, capped at the hit's
    /// end for [`bvh::GuideBox::Capped`] ([`bvh::capped_extent`]). The state
    /// the table gives is stored. `counting`: a check mode, whose walks go
    /// on past their end. Starts in the current block and leaves
    /// `self.cur` at the block it ends in.
    #[allow(clippy::too_many_arguments)]
    fn hw_guided_boxes(
        &mut self,
        kept: HardwareGuide,
        guide: V,
        at: NodeAt,
        node: [V; 2],
        kind: V,
        ray: &Ray,
        sort: bool,
        start: Option<V>,
        counting: bool,
    ) -> [V; 4] {
        let c = self.cur;
        let state = self.s.m.load(c, guide);
        // (the guided walk's logic, on booleans of this block)
        let on = self.s.m.bool(true);
        let not = |l: &mut Self, x: V| l.s.m.bin(c, Bin::Xor, x, on);
        let and = |l: &mut Self, a: V, b: V| l.s.m.bin(c, Bin::And, a, b);
        let or = |l: &mut Self, a: V, b: V| l.s.m.bin(c, Bin::Or, a, b);
        // Where the node is: at the top level's root, at the bottom
        // level's, or elsewhere (as addresses, both dwords).
        let place = |l: &mut Self, vars: [V; 2]| {
            let (lo, hi) = (l.s.m.load(c, vars[0]), l.s.m.load(c, vars[1]));
            let same_lo = l.s.m.cmp(c, pred::EQ, node[0], lo);
            let same_hi = l.s.m.cmp(c, pred::EQ, node[1], hi);
            l.s.m.bin(c, Bin::And, same_lo, same_hi)
        };
        let at_root = place(self, kept.root);
        let at_bottom = place(self, kept.bottom);
        // The leaf to hand over, if the hit has one.
        let none = self.s.m.i32(bvh::NONE);
        let leaf = self.s.m.load(c, kept.leaf);
        let has_leaf = self.s.m.cmp(c, pred::NE, leaf, none);
        // The hit's end, and the title's own hit at it or nearer: an extent
        // below the one the walk was guided with (a commit always shortens
        // it) and at the end or nearer (bvh::arrived; ordered: a NaN is not).
        let t = self.s.m.load(c, kept.t);
        let end = self.hw_end(t);
        let near = self.s.m.cmp(c, pred::OLE, ray.extent, end);
        let guided_with = self.s.m.load(c, kept.extent);
        let shorter = self.s.m.cmp(c, pred::OLT, ray.extent, guided_with);
        let near = and(self, near, shorter);
        // The state, one test a value.
        let is = |l: &mut Self, v: u32| {
            let x = l.s.m.i32(v);
            l.s.m.cmp(c, pred::EQ, state, x)
        };
        let missed = is(self, bvh::GUIDE_MISS);
        let rooted = is(self, bvh::GUIDE_ROOT);
        let entered = is(self, bvh::GUIDE_INSTANCE);
        let inside = is(self, bvh::GUIDE_INSIDE);
        let done = is(self, bvh::GUIDE_DONE);
        // ROOT at the root: guided, the instance handed over.
        let guided = and(self, rooted, at_root);
        // INSTANCE at the bottom level's root: the leaf, or capped without one.
        let entering = and(self, entered, at_bottom);
        let leafed = and(self, entering, has_leaf);
        let no_leaf = not(self, has_leaf);
        let entering_capped = and(self, entering, no_leaf);
        // INSTANCE away from the bottom level's root, or INSIDE: at the root,
        // the walk is back.
        let away = not(self, at_bottom);
        let entered_away = and(self, entered, away);
        let back = or(self, entered_away, inside);
        let back = and(self, back, at_root);
        // INSIDE anywhere but the root: capped.
        let off_root = not(self, at_root);
        let inside_on = and(self, inside, off_root);
        let capped = or(self, entering_capped, inside_on);
        // Back with the title's hit at the card's, or done before: finished.
        let arrived = and(self, back, near);
        let finished = or(self, arrived, done);
        // The tests that read no node: a miss, guided, the leaf, and
        // (outside the check modes) finished.
        let told = or(self, missed, guided);
        let mut told = or(self, told, leafed);
        if !counting {
            told = or(self, told, finished);
        }
        // The state the walk goes on in (NONE for the rest: the bounded
        // walk from here on).
        let staying = or(self, entering, inside_on);
        let mut next = self.s.m.i32(bvh::GUIDE_NONE);
        for (holds, then) in [
            (finished, bvh::GUIDE_DONE),
            (staying, bvh::GUIDE_INSIDE),
            (guided, bvh::GUIDE_INSTANCE),
            (missed, bvh::GUIDE_MISS),
        ] {
            let then = self.s.m.i32(then);
            next = self.s.m.select(c, holds, then, next);
        }
        self.s.m.store(c, guide, next);
        // What a test that reads no node answers: the instance, then the
        // root itself again (the title pushes it and comes back to it); the
        // leaf; or nothing.
        let instance = self.s.m.load(c, kept.instance);
        let root_pointer = self.s.m.load(c, kept.root_pointer);
        let first = self.s.m.select(c, leafed, leaf, none);
        let first = self.s.m.select(c, guided, instance, first);
        let second = self.s.m.select(c, guided, root_pointer, none);
        let answers = [first, second, none, none];
        // Check guided: the step this test took (bvh::guide_counted), and
        // the extent a walk was done with, for a nearer commit after it.
        let c = match (kept.check, self.hw_check()) {
            (Some(gc), Some(check)) if counting => {
                let given_up = not(self, arrived);
                let declined_instance = and(self, entered_away, given_up);
                let inside_back = and(self, inside, at_root);
                let declined_triangle = and(self, inside_back, given_up);
                let was = self.s.m.load(c, gc.done_extent);
                let done_with = self.s.m.select(c, arrived, ray.extent, was);
                self.s.m.store(c, gc.done_extent, done_with);
                self.hw_count(
                    check,
                    &[
                        (rt_count::ENTERED, entering),
                        (rt_count::LEAF_GIVEN, leafed),
                        (rt_count::REVISIT_DONE, arrived),
                        (rt_count::DECLINED_INSTANCE, declined_instance),
                        (rt_count::DECLINED_TRIANGLE, declined_triangle),
                    ],
                );
                self.cur
            }
            _ => c,
        };
        let (ended, walked, join) = (self.s.m.new_block(), self.s.m.new_block(), self.s.m.new_block());
        self.s.m.terminate(c, Term::CondBr(told, ended, walked));
        // Told: no node read.
        self.s.m.terminate(ended, Term::Br(join));
        // The title's box test from where the walk begins; capped, to the
        // hit's end where it is nearer than the extent (a NaN extent stays).
        self.cur = walked;
        let nearer = self.s.m.cmp(walked, pred::OLT, end, ray.extent);
        let cap = self.s.m.bin(walked, Bin::And, capped, nearer);
        let extent = self.s.m.select(walked, cap, end, ray.extent);
        let boxed = Ray {
            extent,
            origin: ray.origin,
            direction: ray.direction,
            inverse: ray.inverse,
        };
        let ids = self.bvh_boxes(at, kind, &boxed, sort, start);
        let walked_end = self.cur;
        self.s.m.terminate(walked_end, Term::Br(join));
        // The two ways meet: four ids a lane.
        self.cur = join;
        let i32t = self.s.t.i32;
        let mut out = [none; 4];
        for (k, id) in out.iter_mut().enumerate() {
            let phi = self.s.m.phi(join, i32t);
            self.s.m.set_phi(phi, vec![(answers[k], ended), (ids[k], walked_end)]);
            *id = phi;
        }
        out
    }

    /// In the block of a lane walk's trace that hit a triangle (`q`, the
    /// query, its hit committed), every lane in it running: the hit checked
    /// against the title's own structure, and what the guided walk needs
    /// kept ([`HardwareGuide`]); the lane's guide set to
    /// [`bvh::GUIDE_ROOT`] where it holds, else [`bvh::GUIDE_NONE`] (the
    /// bound). `at`: the start of the slot's row (the top level's header)
    /// and the node the walk tests, low and high dwords; `first`: this is
    /// the walk's first trace (only that one guides); `extent`: the ray's
    /// extent the trace was made to (its TMax), kept for the walk's return
    /// to its root. Leaves `self.cur` at the block it ends in.
    ///
    /// ```text
    /// header (row start T):  dword 12 the root pointer, dword 13 where the instances begin
    /// instance i (CommittedInstanceIndex):  bvh::instance_child, its node at T + its step;
    ///     its dword 28 (the second half's dword 12) is i; dwords 14-15 its bottom level's
    ///     root pointer and base (256-byte units)
    /// the node tested is T + the root pointer's step: the walk is at its root
    /// leaf: the instance's contribution names a table of view RT_LEAF_VIEW (none: the
    ///     walk is not guided); its entry for (CommittedGeometryIndex,
    ///     CommittedPrimitiveIndex), at the bottom level's base, is one of the bottom
    ///     level's elements (its header's dword 13 where they begin, dword 3 how many, as
    ///     the table's pass takes them) and holds that geometry in dword 12 (bits 31:8)
    ///     and the primitive in dword 13, or in dword 14 with the pair bit
    /// ```
    ///
    /// Each node is read through title memory as the walk reads it; a page
    /// with no copy fails the check, as does any number out of place.
    pub(super) fn hw_guide(&mut self, kept: HardwareGuide, guide: V, q: V, at: [V; 4], first: V, extent: V) {
        let [_, _, node_lo, node_hi] = at;
        let resolved = self.hw_resolve(kept, q, at, Some(first), HitOf::Committed, kept.check.is_some());
        let Resolved { checked, valid, t, instance, root_pointer, bottom, leaf, triangle, .. } = resolved;
        let k = self.cur;
        let (zero, none) = (self.s.m.i32(0), self.s.m.i32(bvh::NONE));
        let leaf_phi = leaf;
        let [bottom_lo, bottom_hi] = bottom;
        self.s.m.store(k, kept.t, t);
        self.s.m.store(k, kept.extent, extent);
        self.s.m.store(k, kept.root[0], node_lo);
        self.s.m.store(k, kept.root[1], node_hi);
        self.s.m.store(k, kept.instance, instance);
        self.s.m.store(k, kept.root_pointer, root_pointer);
        self.s.m.store(k, kept.bottom[0], bottom_lo);
        self.s.m.store(k, kept.bottom[1], bottom_hi);
        self.s.m.store(k, kept.leaf, leaf_phi);
        let (rooted, nothing) = (self.s.m.i32(bvh::GUIDE_ROOT), self.s.m.i32(bvh::GUIDE_NONE));
        let state = self.s.m.select(k, valid, rooted, nothing);
        self.s.m.store(k, guide, state);
        // Check guided: the card's hit kept for the title's test of its
        // triangle, the guided part's node tests from 0, and the first
        // trace counted by how the title's structure took it.
        if let (Some(gc), Some(triangle), Some(check)) = (kept.check, triangle, self.hw_check()) {
            // (only the guided trace names the walk's triangle: a later one
            // of the same walk leaves it, for its second test to be seen)
            for (var, named) in gc.triangle.into_iter().zip(triangle) {
                let was = self.s.m.load(k, var);
                let named = self.s.m.select(k, valid, named, was);
                self.s.m.store(k, var, named);
            }
            for (n, var) in gc.uv.iter().enumerate() {
                let w = self.s.query_vector(k, q, QueryVector::CommittedTriangleBarycentrics, n as u8);
                self.s.m.store(k, *var, w);
            }
            let front = self.s.query(k, q, Query::CommittedTriangleFrontFace);
            let one = self.s.m.i32(1);
            let front = self.s.m.select(k, front, one, zero);
            self.s.m.store(k, gc.front, front);
            let was = self.s.m.load(k, gc.visits);
            let visits = self.s.m.select(k, valid, zero, was);
            self.s.m.store(k, gc.visits, visits);
            let on = self.s.m.bool(true);
            let unchecked = self.s.m.bin(k, Bin::Xor, checked, on);
            let bad = self.s.m.bin(k, Bin::And, first, unchecked);
            let leafless = self.s.m.cmp(k, pred::EQ, leaf_phi, none);
            let refused = self.s.m.bin(k, Bin::And, valid, leafless);
            self.hw_count(check, &[(rt_count::GUIDED, valid), (rt_count::INSTANCE_BAD, bad), (rt_count::LEAF_REFUSED, refused)]);
        }
    }

    /// What the title's own structure says of a hit of the card's, in the
    /// current block, every lane in it running: the checks and loads of
    /// [`Lower::hw_guide`], for the committed hit of a guided walk's trace
    /// ([`HitOf::Committed`]) or the candidate a driven walk's step stopped
    /// at ([`HitOf::Candidate`], `native.rs`). `at`: the start of the slot's
    /// row (the top level's header) and the node the walk tests, low and
    /// high dwords; `first`: where given, the hit counts only as the walk's
    /// first trace; `names`: the leaf's node address is made as well. Reads
    /// the title's nodes through title memory (a page with no copy fails the
    /// check) and the table of leaves on the card; runs on the thread of the
    /// shader's lane. Leaves `self.cur` at the block it ends in.
    pub(super) fn hw_resolve(&mut self, kept: HardwareGuide, q: V, at: [V; 4], first: Option<V>, hit: HitOf, names: bool) -> Resolved {
        let [row_lo, row_hi, node_lo, node_hi] = at;
        let i64t = self.s.m.int(64);
        self.s.flags |= flags::INT64;
        let c = self.cur;
        let (index_q, t_q, contribution_q, geometry_q, primitive_q) = match hit {
            HitOf::Committed => (
                Query::CommittedInstanceIndex,
                Query::CommittedRayT,
                Query::CommittedInstanceContribution,
                Query::CommittedGeometryIndex,
                Query::CommittedPrimitiveIndex,
            ),
            HitOf::Candidate => (
                Query::CandidateInstanceIndex,
                Query::CandidateTriangleRayT,
                Query::CandidateInstanceContribution,
                Query::CandidateGeometryIndex,
                Query::CandidatePrimitiveIndex,
            ),
        };
        let index = self.s.query(c, q, index_q);
        let t = self.s.query(c, q, t_q);
        let contribution = self.s.query(c, q, contribution_q);
        let geometry = self.s.query(c, q, geometry_q);
        let primitive = self.s.query(c, q, primitive_q);
        // The top level's header: its root pointer and where its instances
        // begin.
        let (header, header_there) = self.hw_node(row_lo, row_hi);
        let words = self.bvh_node_words(header, None, 48, 2);
        let (root_pointer, elements) = (words[0], words[1]);
        // The instance's pointer (bvh::instance_child, in 64 bits: none
        // past 32), and its node, the one that pointer names.
        let c = self.cur;
        let wide = |l: &mut Self, x: V| l.s.m.cast(c, Cast::ZExt, x, i64t);
        let k64 = |l: &mut Self, v: i64| l.s.m.int_const(i64t, v);
        let top = self.join64(row_lo, row_hi);
        let (offset, seven) = (wide(self, elements), k64(self, 7));
        let past = wide(self, index);
        let past = self.s.m.bin(c, Bin::Shl, past, seven);
        let step = self.s.m.bin(c, Bin::Add, offset, past);
        let (step_lo, step_hi) = self.split64(step);
        let zero = self.s.m.i32(0);
        let fits = self.s.m.cmp(c, pred::EQ, step_hi, zero);
        let (k3, k6, node_bits) = (self.s.m.i32(3), self.s.m.i32(6), self.s.m.i32(!63));
        let instance = self.s.m.bin(c, Bin::LShr, step_lo, k6);
        let instance = self.s.m.bin(c, Bin::Shl, instance, k3);
        let instance = self.s.m.bin(c, Bin::Or, instance, k6);
        let named = self.s.m.bin(c, Bin::And, step_lo, node_bits);
        let named = wide(self, named);
        let instance_at = self.s.m.bin(c, Bin::Add, top, named);
        let (instance_lo, instance_hi) = self.split64(instance_at);
        let (instance_node, instance_there) = self.hw_node(instance_lo, instance_hi);
        let words = self.bvh_node_words(instance_node, None, 56, 2);
        let (bottom_pointer, bottom_base) = (words[0], words[1]);
        let second = self.bvh_second_half(instance_node);
        let second_there = match second {
            NodeAt::Memory { mapped, .. } => mapped,
            NodeAt::Buffer { .. } => self.s.m.bool(false),
        };
        let numbered = self.bvh_node_words(second, None, 48, 1)[0];
        // The node tested is the top level's root.
        let c = self.cur;
        let wide = |l: &mut Self, x: V| l.s.m.cast(c, Cast::ZExt, x, i64t);
        let k64 = |l: &mut Self, v: i64| l.s.m.int_const(i64t, v);
        // (a pointer's node: its step of 64 bytes, in 64 bits)
        let node_of = |l: &mut Self, pointer: V| {
            let p = wide(l, pointer);
            let (s3, s6) = (k64(l, 3), k64(l, 6));
            let p = l.s.m.bin(c, Bin::LShr, p, s3);
            l.s.m.bin(c, Bin::Shl, p, s6)
        };
        let root_step = node_of(self, root_pointer);
        let root = self.s.m.bin(c, Bin::Add, top, root_step);
        let tested = self.join64(node_lo, node_hi);
        let at_root = self.s.m.cmp(c, pred::EQ, root, tested);
        // The instance's bottom level: its base, and its root's address.
        let base = wide(self, bottom_base);
        let s8 = k64(self, 8);
        let base = self.s.m.bin(c, Bin::Shl, base, s8);
        let bits = self.s.m.i32(bvh::INSTANCE_ROOT_BITS);
        let bottom_root = self.s.m.bin(c, Bin::And, bottom_pointer, bits);
        let bottom_step = node_of(self, bottom_root);
        let bottom = self.s.m.bin(c, Bin::Add, base, bottom_step);
        let (bottom_lo, bottom_hi) = self.split64(bottom);
        // The hit holds where every page was there, the instance node is
        // the hit's and the walk is at the root.
        let same = self.s.m.cmp(c, pred::EQ, numbered, index);
        let mut valid = self.s.m.bin(c, Bin::And, header_there, instance_there);
        for holds in [second_there, fits, same, at_root] {
            valid = self.s.m.bin(c, Bin::And, valid, holds);
        }
        // (what the title's structure says of the hit, whichever trace of
        // the walk this is: check guided counts a first one that fails it)
        let checked = valid;
        if let Some(first) = first {
            valid = self.s.m.bin(c, Bin::And, valid, first);
        }
        // The leaf: the instance's table (its 256-byte step, none past the
        // tables' buffer), its geometries and the geometry's place in the
        // prefix (reads past the buffer are zeros).
        let (low24, k8) = (self.s.m.i32(0x00FF_FFFF), self.s.m.i32(RT_LEAF_STEP.trailing_zeros()));
        let table = self.s.m.bin(c, Bin::And, contribution, low24);
        let tables = self.s.m.i32(LEAF_TABLE_BYTES / RT_LEAF_STEP);
        let has_table = self.s.m.cmp(c, pred::IULT, table, tables);
        // (an instance with no table is not guided: the host gives none to a
        // bottom level whose geometry asks its any-hit code once a hit, which
        // a decline's bounded walk would test a second time; the bound alone)
        valid = self.s.m.bin(c, Bin::And, valid, has_table);
        let byte = self.s.m.bin(c, Bin::Shl, table, k8);
        let leaves = NodeAt::Buffer { handle: kept.leaves, byte };
        let g = self.bvh_node_words(leaves, None, 0, 1)[0];
        let k2 = self.s.m.i32(2);
        let geometry_byte = self.s.m.bin(c, Bin::Shl, geometry, k2);
        let prefix = self.bvh_node_words(leaves, Some(geometry_byte), 4, 2);
        let (before, after) = (prefix[0], prefix[1]);
        // bvh::leaf_word: inside the table, and every number one a table
        // holds.
        let most = self.s.m.i32(1 << 24);
        let count = self.s.m.bin(c, Bin::Sub, after, before);
        let mut entry_held = has_table;
        for holds in [
            self.s.m.cmp(c, pred::IULT, g, most),
            self.s.m.cmp(c, pred::IULT, after, most),
            self.s.m.cmp(c, pred::IULT, geometry, g),
            self.s.m.cmp(c, pred::IULE, before, after),
            self.s.m.cmp(c, pred::IULT, primitive, count),
            valid,
        ] {
            entry_held = self.s.m.bin(c, Bin::And, entry_held, holds);
        }
        let word = self.s.m.bin(c, Bin::Add, k2, g);
        let word = self.s.m.bin(c, Bin::Add, word, before);
        let word = self.s.m.bin(c, Bin::Add, word, primitive);
        let word_byte = self.s.m.bin(c, Bin::Shl, word, k2);
        let none = self.s.m.i32(bvh::NONE);
        let (read, kept_block) = (self.s.m.new_block(), self.s.m.new_block());
        self.s.m.terminate(c, Term::CondBr(entry_held, read, kept_block));
        let before_read = c;
        // The entry, and the title's node it names checked against the hit
        // (the bottom level's header read for an entry of none, which fails).
        self.cur = read;
        let entry = self.bvh_node_words(leaves, Some(word_byte), 0, 1)[0];
        let r = self.cur;
        let has = self.s.m.cmp(r, pred::NE, entry, none);
        let pointer = self.s.m.select(r, has, entry, zero);
        let p = self.s.m.cast(r, Cast::ZExt, pointer, i64t);
        let (s3, s6) = (self.s.m.int_const(i64t, 3), self.s.m.int_const(i64t, 6));
        let p = self.s.m.bin(r, Bin::LShr, p, s3);
        let p = self.s.m.bin(r, Bin::Shl, p, s6);
        let leaf_at = self.s.m.bin(r, Bin::Add, base, p);
        let (leaf_lo, leaf_hi) = self.split64(leaf_at);
        // The bottom level's header: how many elements it has (dword 3) and
        // where they begin (dword 13). A table's memory holds another's
        // entries until its pass has run, so the entry must name one of the
        // elements, the pass's own test, and not the header or a box node.
        let (base_lo, base_hi) = self.split64(base);
        let (bottom_header, bottom_there) = self.hw_node(base_lo, base_hi);
        let held = self.bvh_node_words(bottom_header, None, 12, 1)[0];
        let first_element = self.bvh_node_words(bottom_header, None, 52, 1)[0];
        let r = self.cur;
        let elements = self.s.m.cast(r, Cast::ZExt, first_element, i64t);
        let held = self.s.m.cast(r, Cast::ZExt, held, i64t);
        let after_start = self.s.m.cmp(r, pred::IULE, elements, p);
        let rel = self.s.m.bin(r, Bin::Sub, p, elements);
        let (k63, s6) = (self.s.m.int_const(i64t, 63), self.s.m.int_const(i64t, 6));
        let odd = self.s.m.bin(r, Bin::And, rel, k63);
        let zero64 = self.s.m.int_const(i64t, 0);
        let on_node = self.s.m.cmp(r, pred::EQ, odd, zero64);
        let j = self.s.m.bin(r, Bin::LShr, rel, s6);
        let in_count = self.s.m.cmp(r, pred::IULT, j, held);
        let mut element = self.s.m.bin(r, Bin::And, bottom_there, after_start);
        for holds in [on_node, in_count] {
            element = self.s.m.bin(r, Bin::And, element, holds);
        }
        let (leaf_node, leaf_there) = self.hw_node(leaf_lo, leaf_hi);
        let ids = self.bvh_node_words(leaf_node, None, 48, 3);
        let r = self.cur;
        let k8 = self.s.m.i32(8);
        let its_geometry = self.s.m.bin(r, Bin::LShr, ids[0], k8);
        let geometry_same = self.s.m.cmp(r, pred::EQ, its_geometry, geometry);
        let first_same = self.s.m.cmp(r, pred::EQ, ids[1], primitive);
        let pair_bit = self.s.m.i32(bvh::TRIANGLE_PAIR);
        let pair = self.s.m.bin(r, Bin::And, ids[0], pair_bit);
        let pair = self.s.m.cmp(r, pred::NE, pair, zero);
        let second_same = self.s.m.cmp(r, pred::EQ, ids[2], primitive);
        let second_same = self.s.m.bin(r, Bin::And, pair, second_same);
        let primitive_same = self.s.m.bin(r, Bin::Or, first_same, second_same);
        let mut found = self.s.m.bin(r, Bin::And, has, leaf_there);
        for holds in [element, geometry_same, primitive_same] {
            found = self.s.m.bin(r, Bin::And, found, holds);
        }
        let leaf = self.s.m.select(r, found, entry, none);
        // Check guided: the triangle the card hit as the title's walk will
        // name it, the leaf's node and the kind of the half that holds the
        // primitive (a node is on 64 bytes: its low bits are free).
        let triangle = names.then(|| {
            let one = self.s.m.i32(1);
            let half = self.s.m.select(r, first_same, zero, one);
            let named = self.s.m.bin(r, Bin::Or, leaf_lo, half);
            (self.s.m.select(r, found, named, none), leaf_hi)
        });
        self.s.m.terminate(r, Term::Br(kept_block));
        // What the walk keeps of it: the values of the block the check ends in.
        let k = kept_block;
        self.cur = k;
        let leaf_phi = self.s.m.phi(k, self.s.t.i32);
        self.s.m.set_phi(leaf_phi, vec![(none, before_read), (leaf, r)]);
        let triangle = triangle.map(|(named, high)| {
            let (lo, hi) = (self.s.m.phi(k, self.s.t.i32), self.s.m.phi(k, self.s.t.i32));
            self.s.m.set_phi(lo, vec![(none, before_read), (named, r)]);
            self.s.m.set_phi(hi, vec![(zero, before_read), (high, r)]);
            [lo, hi]
        });
        Resolved {
            checked,
            valid,
            t,
            instance,
            instance_at: [instance_lo, instance_hi],
            root_pointer,
            bottom: [bottom_lo, bottom_hi],
            bottom_pointer: bottom_root,
            leaf: leaf_phi,
            triangle,
        }
    }

    /// Check mode's counts, where the program keeps them
    /// ([`super::HardwareMade::check`]).
    pub(super) fn hw_check(&self) -> Option<HardwareCheck> {
        self.hw.as_ref().and_then(|h| h.made).and_then(|m| m.check)
    }

    /// What a guided lane walk's counts keep, the guide and the counts, for
    /// the node test `site` of one in check guided; none elsewhere.
    fn hw_guide_check(&self, site: Site) -> Option<(V, HardwareGuide, GuideCheck, HardwareCheck)> {
        if !self.hw_guides(site) {
            return None;
        }
        let made = self.hw.as_ref()?.made?;
        let kept = made.guided?;
        Some((made.guide?, kept, kept.check?, made.check?))
    }

    /// Check guided, at a node test of a guided lane walk (`site`), under
    /// its lane guard, before the test: counted as one of the walk's guided
    /// part ([`bvh::guide_visit`], `VISITS`, and `LONG` the once it passes
    /// [`bvh::LONG_WALK`]), and for a walk done, its extent against the one
    /// it was done with (`LATE_COMMIT`, once a walk: the extent kept is then
    /// -inf, which no extent is below). Leaves `self.cur` at the block
    /// after; nothing anywhere else.
    pub(super) fn hw_visit(&mut self, site: Site, ray: &Ray) {
        let Some((guide, _, gc, check)) = self.hw_guide_check(site) else {
            return;
        };
        let c = self.cur;
        let state = self.s.m.load(c, guide);
        let is = |l: &mut Self, v: u32| {
            let x = l.s.m.i32(v);
            l.s.m.cmp(c, pred::EQ, state, x)
        };
        // The guided part: root, instance or inside.
        let (rooted, entered, inside) = (is(self, bvh::GUIDE_ROOT), is(self, bvh::GUIDE_INSTANCE), is(self, bvh::GUIDE_INSIDE));
        let guiding = self.s.m.bin(c, Bin::Or, rooted, entered);
        let guiding = self.s.m.bin(c, Bin::Or, guiding, inside);
        let (one, zero) = (self.s.m.i32(1), self.s.m.i32(0));
        let step = self.s.m.select(c, guiding, one, zero);
        let was = self.s.m.load(c, gc.visits);
        let visits = self.s.m.bin(c, Bin::Add, was, step);
        self.s.m.store(c, gc.visits, visits);
        let past = self.s.m.i32(bvh::LONG_WALK + 1);
        let long = self.s.m.cmp(c, pred::EQ, visits, past);
        let long = self.s.m.bin(c, Bin::And, guiding, long);
        // Done: a nearer extent than the one it was done with (ordered: a
        // NaN is not nearer).
        let done = is(self, bvh::GUIDE_DONE);
        let done_with = self.s.m.load(c, gc.done_extent);
        let nearer = self.s.m.cmp(c, pred::OLT, ray.extent, done_with);
        let late = self.s.m.bin(c, Bin::And, done, nearer);
        let gone = self.s.m.f32(f32::NEG_INFINITY.to_bits());
        let kept = self.s.m.select(c, late, gone, done_with);
        self.s.m.store(c, gc.done_extent, kept);
        self.hw_count(check, &[(rt_count::VISITS, guiding), (rt_count::LONG, long), (rt_count::LATE_COMMIT, late)]);
    }

    /// Check guided, in the triangle test's block of a guided lane walk's
    /// node test (`site`, its node `at` and its pointer's `kind`), once the title's test has
    /// answered (`triangle`, its four result dwords): a hit of the title's
    /// short of the extent in a walk done (`LATE_CANDIDATE`, as check mode
    /// counts its candidates); and where the walk, inside the instance,
    /// tests the triangle the card hit in the leaf it was handed
    /// (`LEAF_TESTED`; again after a decline, in the bounded walk from the
    /// root, where it is the title's second test of it), the title's
    /// distance, barycentrics and face against
    /// the card's ([`bvh::hit_t_off`], [`bvh::uv_off`], [`bvh::facing_off`],
    /// the same float operations in the same order). Leaves `self.cur` at
    /// the block after; nothing anywhere else.
    pub(super) fn hw_guided_triangle(&mut self, site: Site, at: NodeAt, kind: V, triangle: &[V; 4], ray: &Ray) {
        let NodeAt::Memory { low, high, .. } = at else {
            return;
        };
        let Some((guide, kept, gc, check)) = self.hw_guide_check(site) else {
            return;
        };
        let c = self.cur;
        let state = self.s.m.load(c, guide);
        let (inside, done) = (self.s.m.i32(bvh::GUIDE_INSIDE), self.s.m.i32(bvh::GUIDE_DONE));
        let (inside, done) = (self.s.m.cmp(c, pred::EQ, state, inside), self.s.m.cmp(c, pred::EQ, state, done));
        // (inside the instance it was handed, or back on the bounded walk
        // after a decline: the triangle is the walk's only from its guided
        // trace to its reset, so a match there is the same triangle again)
        let bounded = self.s.m.i32(bvh::GUIDE_NONE);
        let bounded = self.s.m.cmp(c, pred::EQ, state, bounded);
        let inside = self.s.m.bin(c, Bin::Or, inside, bounded);
        // The card's triangle: this node, this half.
        let named = self.s.m.bin(c, Bin::Or, low, kind);
        let (want_lo, want_hi) = (self.s.m.load(c, gc.triangle[0]), self.s.m.load(c, gc.triangle[1]));
        let same_lo = self.s.m.cmp(c, pred::EQ, named, want_lo);
        let same_hi = self.s.m.cmp(c, pred::EQ, high, want_hi);
        let same = self.s.m.bin(c, Bin::And, same_lo, same_hi);
        let tested = self.s.m.bin(c, Bin::And, inside, same);
        // The title's answer: its distance and barycentrics over its
        // denominator.
        let [num, den, i, j] = triangle.map(|x| self.as_float(x));
        let t = self.s.m.bin(c, Bin::SDiv, num, den);
        // bvh::hit_t_off against the card's distance.
        let card = self.s.m.load(c, kept.t);
        let slack = self.s.m.f32(bvh::HW_START_SLACK.to_bits());
        let near = self.s.m.f32(bvh::HW_START_NEAR.to_bits());
        let part = self.s.m.bin(c, Bin::Mul, card, slack);
        let part = self.s.m.bin(c, Bin::Add, part, near);
        let apart = self.s.m.bin(c, Bin::Sub, t, card);
        // (dx.op FAbs)
        let apart = self.unary(6, apart);
        let t_off = self.s.m.cmp(c, pred::UGT, apart, part);
        // bvh::uv_off against the card's barycentrics.
        let uv_slack = self.s.m.f32(bvh::UV_SLACK.to_bits());
        let mut uv_off = self.s.m.bool(false);
        for (weight, var) in [(i, gc.uv[0]), (j, gc.uv[1])] {
            let own = self.s.m.bin(c, Bin::SDiv, weight, den);
            let card = self.s.m.load(c, var);
            let apart = self.s.m.bin(c, Bin::Sub, own, card);
            let apart = self.unary(6, apart);
            let off = self.s.m.cmp(c, pred::UGT, apart, uv_slack);
            uv_off = self.s.m.bin(c, Bin::Or, uv_off, off);
        }
        // bvh::facing_off: the title's clockwise against the card's front.
        let fzero = self.s.m.f32(0);
        let clockwise = self.s.m.cmp(c, pred::OGT, den, fzero);
        let front = self.s.m.load(c, gc.front);
        let zero = self.s.m.i32(0);
        let front = self.s.m.cmp(c, pred::NE, front, zero);
        let facing_off = self.s.m.bin(c, Bin::Xor, clockwise, front);
        // A hit of the title's short of the extent (`hw_candidates`'s test:
        // not the miss's numerator, at 0 or more, before the extent).
        let miss = self.s.m.i32(bvh::MISS[0].to_bits());
        let hit = self.s.m.cmp(c, pred::NE, triangle[0], miss);
        let ahead = self.s.m.cmp(c, pred::OGE, t, fzero);
        let short = self.s.m.cmp(c, pred::OLT, t, ray.extent);
        let candidate = self.s.m.bin(c, Bin::And, hit, ahead);
        let candidate = self.s.m.bin(c, Bin::And, candidate, short);
        let late = self.s.m.bin(c, Bin::And, done, candidate);
        let and = |l: &mut Self, x: V| l.s.m.bin(c, Bin::And, tested, x);
        let (t_off, uv_off, facing_off) = (and(self, t_off), and(self, uv_off), and(self, facing_off));
        self.hw_count(
            check,
            &[
                (rt_count::LATE_CANDIDATE, late),
                (rt_count::LEAF_TESTED, tested),
                (rt_count::T_OFF, t_off),
                (rt_count::UV_OFF, uv_off),
                (rt_count::FACING_OFF, facing_off),
            ],
        );
    }

    /// The node of the title's at `low`/`high` and whether its page is
    /// there, read through title memory as the walk's nodes are
    /// ([`Lower::bvh_memory`]), every lane in the block running. Goes on in
    /// another block.
    pub(super) fn hw_node(&mut self, low: V, high: V) -> (NodeAt, V) {
        let (handle, byte, mapped) = self.bvh_memory(low, high, None, false);
        (NodeAt::Memory { handle, byte, low, high, mapped }, mapped)
    }

    /// [`bvh::hw_end`] of `t`, in the current block, the same float
    /// operations in the same order.
    pub(super) fn hw_end(&mut self, t: V) -> V {
        let c = self.cur;
        let slack = self.s.m.f32(bvh::HW_START_SLACK.to_bits());
        let near = self.s.m.f32(bvh::HW_START_NEAR.to_bits());
        let part = self.s.m.bin(c, Bin::Mul, t, slack);
        let more = self.s.m.bin(c, Bin::Add, t, part);
        self.s.m.bin(c, Bin::Add, more, near)
    }
}
