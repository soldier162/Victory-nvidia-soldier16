//! The reference the passes are held to: the rules of the image on plain
//! vectors of dwords, one operation for each thing the card does.
//!
//! Declared `#[cfg(test)]`: nothing but the tests uses it. Four vectors stand
//! for the four places a dword can be: title memory (`title`), the copy shaders
//! read and write on the card (`live`), "title memory as the card last learned
//! it" (`seen`) and "`live` as it was when we last looked for shader writes"
//! (`gathered`). A pair is `[byte offset in the copy, value]`, as the gather
//! writes it and the landing reads it. Offsets and lengths of the operations
//! are in dwords.
//!
//! The rules, per dword x:
//!
//! - apply: `seen[x] = w`
//! - merge whole: `live = seen = gathered = staged`
//! - merge by dword: `if staged != seen { was = seen; seen = staged;
//!   if gathered == was { live = staged; gathered = staged } }`
//! - gather: `if live != gathered { emit (x, live); gathered = live }`
//! - land: `title[x] = w`
//!
//! [`Ops`] is what a sequence of the tests is written against, so the same
//! sequence runs on the model alone (here) and on the passes on a device
//! (`passes.rs`), which compares them after every step.

/// The four places of a copy, in dwords.
pub(super) struct Model {
    pub title: Vec<u32>,
    pub live: Vec<u32>,
    pub seen: Vec<u32>,
    pub gathered: Vec<u32>,
}

impl Model {
    /// A capture: title memory `[at, at + n)` as it is now.
    pub(super) fn stage(&self, at: usize, n: usize) -> Vec<u32> {
        self.title[at..at + n].to_vec()
    }

    /// A run with no shader write in the air over it: all three become what
    /// the capture read.
    pub(super) fn merge_whole(&mut self, at: usize, stage: &[u32]) {
        for (i, &s) in stage.iter().enumerate() {
            self.live[at + i] = s;
            self.seen[at + i] = s;
            self.gathered[at + i] = s;
        }
    }

    /// A run under a declared shader write not done with: only what something
    /// other than a landing stored since the last capture goes up.
    pub(super) fn merge_words(&mut self, at: usize, stage: &[u32]) {
        for (i, &s) in stage.iter().enumerate() {
            let x = at + i;
            if s != self.seen[x] {
                let was = self.seen[x];
                self.seen[x] = s;
                if self.gathered[x] == was {
                    self.live[x] = s;
                    self.gathered[x] = s;
                }
            }
        }
    }

    /// The dwords of `[at, at + n)` that shaders changed, as pairs, at most
    /// `capacity` of them: a pair that finds no room is not kept and its
    /// `gathered` is not updated. The count counts every one that differed.
    pub(super) fn gather(&mut self, at: usize, n: usize, capacity: usize) -> (Vec<[u32; 2]>, u32) {
        let mut pairs = Vec::new();
        let mut count = 0u32;
        for x in at..at + n {
            if self.live[x] != self.gathered[x] {
                count += 1;
                if pairs.len() < capacity {
                    pairs.push([(x * 4) as u32, self.live[x]]);
                    self.gathered[x] = self.live[x];
                }
            }
        }
        (pairs, count)
    }

    /// The landing: the pairs are written into title memory.
    pub(super) fn land(&mut self, pairs: &[[u32; 2]]) {
        for &[at, value] in pairs {
            self.title[(at / 4) as usize] = value;
        }
    }

    /// The apply: the pairs of a landed stream are stored into `seen`.
    pub(super) fn apply(&mut self, pairs: &[[u32; 2]]) {
        for &[at, value] in pairs {
            self.seen[(at / 4) as usize] = value;
        }
    }
}

/// What a sequence does, in the order the layer does it. `merge_*` capture
/// title memory at the call (the capture reads title memory entirely before or
/// entirely after each landing: the gate) and merge what they read.
pub(super) trait Ops {
    fn model(&self) -> &Model;
    /// The title's CPU stores `v` at dword `x` (in title memory only).
    fn title_write(&mut self, x: usize, v: u32);
    /// A shader stores `v` at dword `x` of `live`.
    fn shader_write(&mut self, x: usize, v: u32);
    fn merge_whole(&mut self, at: usize, n: usize);
    fn merge_words(&mut self, at: usize, n: usize);
    /// Which pairs come back is the card's to choose when there is no room for
    /// all; what is returned is what was stored.
    fn gather(&mut self, at: usize, n: usize, capacity: usize) -> (Vec<[u32; 2]>, u32);
    fn land(&mut self, pairs: &[[u32; 2]]);
    fn apply(&mut self, pairs: &[[u32; 2]]);
    /// The twins of a copy are made from `live`.
    fn make_twins(&mut self);
}

/// The model alone.
pub(super) struct ModelOps(pub Model);

impl ModelOps {
    pub(super) fn new(dwords: usize) -> Self {
        ModelOps(Model {
            title: vec![0; dwords],
            live: vec![0; dwords],
            seen: vec![0; dwords],
            gathered: vec![0; dwords],
        })
    }
}

impl Ops for ModelOps {
    fn model(&self) -> &Model {
        &self.0
    }
    fn title_write(&mut self, x: usize, v: u32) {
        self.0.title[x] = v;
    }
    fn shader_write(&mut self, x: usize, v: u32) {
        self.0.live[x] = v;
    }
    fn merge_whole(&mut self, at: usize, n: usize) {
        let stage = self.0.stage(at, n);
        self.0.merge_whole(at, &stage);
    }
    fn merge_words(&mut self, at: usize, n: usize) {
        let stage = self.0.stage(at, n);
        self.0.merge_words(at, &stage);
    }
    fn gather(&mut self, at: usize, n: usize, capacity: usize) -> (Vec<[u32; 2]>, u32) {
        self.0.gather(at, n, capacity)
    }
    fn land(&mut self, pairs: &[[u32; 2]]) {
        self.0.land(pairs);
    }
    fn apply(&mut self, pairs: &[[u32; 2]]) {
        self.0.apply(pairs);
    }
    fn make_twins(&mut self) {
        self.0.seen = self.0.live.clone();
        self.0.gathered = self.0.live.clone();
    }
}

fn dword(o: &dyn Ops, x: usize) -> [u32; 4] {
    let m = o.model();
    [m.title[x], m.live[x], m.seen[x], m.gathered[x]]
}

/// Sequence 1: a run with no shader write over it: all three are the title's.
fn whole_merge_makes_all_three_the_title(o: &mut dyn Ops) {
    let x = 100;
    for i in 0..8 {
        o.title_write(x + i, 0x1000 + i as u32);
    }
    o.shader_write(x + 2, 77);
    o.merge_whole(x, 8);
    for i in 0..8 {
        let v = 0x1000 + i as u32;
        assert_eq!(dword(o, x + i), [v, v, v, v], "dword {i}");
    }
}

/// Sequence 2: two flights write one dword: 5 (gathered), then 7 (gathered). The first
/// lands; its value must not undo the newer shader write.
fn a_landed_value_does_not_undo_a_newer_shader_write(o: &mut dyn Ops) {
    let x = 100;
    o.shader_write(x, 5);
    let (p1, _) = o.gather(x, 1, 8);
    o.shader_write(x, 7);
    let (p2, _) = o.gather(x, 1, 8);
    o.land(&p1);
    // The next prelude: the apply, then the merge from a capture that read 5.
    o.apply(&p1);
    o.merge_words(x, 1);
    assert_eq!(dword(o, x), [5, 7, 5, 7], "live keeps the newer value");
    o.land(&p2);
    o.apply(&p2);
    o.merge_words(x, 1);
    assert_eq!(dword(o, x), [7, 7, 7, 7]);
}

/// Sequence 3: the title resets a dword a shader wrote and that landed. Two
/// orders, picked by I5: a run is merged whole when no declared write over it
/// is pending at the plan, and a write is pending until `copy_back_done`,
/// after the landing is written. A plan made before the landing was written
/// applies its stream and then merges by dword (this function); a plan made
/// after it is done applies and then merges whole
/// ([`a_reset_by_the_title_is_not_landed_over_whole`]). Both end at the reset.
fn a_reset_by_the_title_is_not_landed_over(o: &mut dyn Ops) {
    let x = 100;
    o.shader_write(x, 5);
    let (p1, _) = o.gather(x, 1, 8);
    o.land(&p1);
    o.title_write(x, 0);
    o.apply(&p1);
    o.merge_words(x, 1);
    assert_eq!(dword(o, x), [0, 0, 0, 0], "the title's 0 reaches the card");
    let (p2, count) = o.gather(x, 1, 8);
    assert!(p2.is_empty() && count == 0, "nothing goes back up");
}

/// Sequence 3, the second order: planned after the landing is done with, the
/// run is merged whole.
fn a_reset_by_the_title_is_not_landed_over_whole(o: &mut dyn Ops) {
    let x = 100;
    o.shader_write(x, 5);
    let (p1, _) = o.gather(x, 1, 8);
    o.land(&p1);
    o.title_write(x, 0);
    o.apply(&p1);
    o.merge_whole(x, 1);
    assert_eq!(dword(o, x), [0, 0, 0, 0], "the title's 0 reaches the card");
    let (p2, count) = o.gather(x, 1, 8);
    assert!(p2.is_empty() && count == 0, "nothing goes back up");
}

/// Sequence 4: two landings pending and a capture before either.
fn two_pending_landings_and_a_capture_before_either(o: &mut dyn Ops) {
    let x = 100;
    o.title_write(x, 3);
    o.merge_whole(x, 1);
    o.shader_write(x, 5);
    let (p1, _) = o.gather(x, 1, 8);
    o.shader_write(x, 7);
    let (p2, _) = o.gather(x, 1, 8);
    // The capture reads v0 (3): equal to seen, nothing moves.
    o.merge_words(x, 1);
    assert_eq!(dword(o, x), [3, 7, 3, 7]);
    o.land(&p1);
    o.land(&p2);
    o.apply(&p1);
    o.apply(&p2);
    assert_eq!(dword(o, x), [7, 7, 7, 7]);
    o.merge_words(x, 1);
    assert_eq!(dword(o, x), [7, 7, 7, 7]);
}

/// Sequence 5: a counter the title sets to zero and a shader raises, every frame.
fn a_counter_set_to_zero_again_goes_up_every_frame(o: &mut dyn Ops) {
    let x = 200;
    let mut landed: Vec<[u32; 2]> = Vec::new();
    for round in 0..3 {
        o.title_write(x, 0);
        o.apply(&landed);
        o.merge_words(x, 1);
        let v = o.model().live[x];
        o.shader_write(x, v + 1);
        let (pairs, count) = o.gather(x, 1, 8);
        assert_eq!(
            (pairs.clone(), count),
            (vec![[(x * 4) as u32, 1]], 1),
            "round {round}"
        );
        o.land(&pairs);
        assert_eq!(o.model().title[x], 1, "round {round}");
        landed = pairs;
    }
}

/// Sequence 6: the title writes a dword that has a landing pending: the shader's value
/// stands on the card and the landing puts the same value into title memory.
fn a_title_write_under_a_pending_landing_ends_equal_on_both_sides(o: &mut dyn Ops) {
    let x = 300;
    o.shader_write(x, 5);
    let (p, _) = o.gather(x, 1, 8);
    o.title_write(x, 9);
    o.merge_words(x, 1);
    assert_eq!(dword(o, x), [9, 5, 9, 5], "the shader's value stands");
    o.land(&p);
    o.apply(&p);
    o.merge_words(x, 1);
    assert_eq!(dword(o, x), [5, 5, 5, 5]);
}

/// Sequence 7: a copy that gives more pairs than its stretch holds is finished by a
/// second gather, which the relay sends itself before it tells the title.
fn a_stream_that_overflows_is_finished_by_a_second_gather(o: &mut dyn Ops) {
    let x = 400;
    for i in 0..5 {
        o.shader_write(x + i, 10 + i as u32);
    }
    let (p1, count1) = o.gather(x, 5, 2);
    assert_eq!((p1.len(), count1), (2, 5));
    o.land(&p1);
    let (p2, count2) = o.gather(x, 5, 3);
    assert_eq!((p2.len(), count2), (3, 3));
    o.land(&p2);
    let m = o.model();
    assert_eq!(
        &m.gathered[x..x + 5],
        &m.live[x..x + 5],
        "gathered is live at the end"
    );
    assert_eq!(
        &m.title[x..x + 5],
        &m.live[x..x + 5],
        "title is live at the end"
    );
    o.apply(&p1);
    o.apply(&p2);
    o.merge_words(x, 5);
    let m = o.model();
    assert_eq!(&m.live[x..x + 5], &[10, 11, 12, 13, 14]);
    assert_eq!(&m.seen[x..x + 5], &m.title[x..x + 5]);
}

/// Sequence 8: a dword beside a pending one goes up when the title writes it.
fn a_neighbour_dword_goes_up_beside_a_pending_one(o: &mut dyn Ops) {
    let x = 500;
    o.shader_write(x, 5);
    let (p, _) = o.gather(x, 1, 8);
    o.title_write(x + 1, 8);
    o.merge_words(x, 2);
    assert_eq!(dword(o, x), [0, 5, 0, 5]);
    assert_eq!(dword(o, x + 1), [8, 8, 8, 8]);
    o.land(&p);
    o.apply(&p);
    o.merge_words(x, 2);
    assert_eq!(dword(o, x), [5, 5, 5, 5]);
    assert_eq!(dword(o, x + 1), [8, 8, 8, 8]);
}

/// Sequence 9: pins the case that is given up (frame-build section 6): a title write of
/// the value `seen` already holds, over a shader write nobody declared, is not
/// seen, and the shader's value stays on the card.
fn a_same_value_rewrite_over_an_undeclared_write_is_not_seen(o: &mut dyn Ops) {
    let x = 600;
    o.title_write(x, 4);
    o.merge_whole(x, 1);
    o.shader_write(x, 5);
    o.title_write(x, 4);
    o.merge_words(x, 1);
    assert_eq!(
        dword(o, x),
        [4, 5, 4, 4],
        "the title's rewrite did not reach the card"
    );
}

/// Sequence 10: the twins of a copy are made from `live` in the take that makes the
/// copy's first declared write, after the whole runs: a run merged by dword
/// then does what a whole merge would.
fn twins_made_from_live_merge_by_dword_as_a_whole_merge_would(o: &mut dyn Ops) {
    let x = 700;
    for i in 0..4 {
        o.title_write(x + i, 20 + i as u32);
    }
    // Live holds shader values: three that differ from the title's and one that
    // is the same.
    for (i, v) in [50, 51, 22, 53].into_iter().enumerate() {
        o.shader_write(x + i, v);
    }
    o.make_twins();
    o.merge_words(x, 4);
    for i in 0..4 {
        let v = 20 + i as u32;
        assert_eq!(dword(o, x + i), [v, v, v, v], "dword {i}");
    }
}

/// The sequences by their number in the work package, for the tests of the
/// passes to run on a device too.
pub(super) fn scenarios() -> Vec<(u8, &'static str, fn(&mut dyn Ops))> {
    vec![
        (
            1,
            "whole_merge_makes_all_three_the_title",
            whole_merge_makes_all_three_the_title,
        ),
        (
            2,
            "a_landed_value_does_not_undo_a_newer_shader_write",
            a_landed_value_does_not_undo_a_newer_shader_write,
        ),
        (
            3,
            "a_reset_by_the_title_is_not_landed_over",
            a_reset_by_the_title_is_not_landed_over,
        ),
        (
            11,
            "a_reset_by_the_title_is_not_landed_over_whole",
            a_reset_by_the_title_is_not_landed_over_whole,
        ),
        (
            4,
            "two_pending_landings_and_a_capture_before_either",
            two_pending_landings_and_a_capture_before_either,
        ),
        (
            5,
            "a_counter_set_to_zero_again_goes_up_every_frame",
            a_counter_set_to_zero_again_goes_up_every_frame,
        ),
        (
            6,
            "a_title_write_under_a_pending_landing_ends_equal_on_both_sides",
            a_title_write_under_a_pending_landing_ends_equal_on_both_sides,
        ),
        (
            7,
            "a_stream_that_overflows_is_finished_by_a_second_gather",
            a_stream_that_overflows_is_finished_by_a_second_gather,
        ),
        (
            8,
            "a_neighbour_dword_goes_up_beside_a_pending_one",
            a_neighbour_dword_goes_up_beside_a_pending_one,
        ),
        (
            9,
            "a_same_value_rewrite_over_an_undeclared_write_is_not_seen",
            a_same_value_rewrite_over_an_undeclared_write_is_not_seen,
        ),
        (
            10,
            "twins_made_from_live_merge_by_dword_as_a_whole_merge_would",
            twins_made_from_live_merge_by_dword_as_a_whole_merge_would,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(number: u8) {
        let (_, _, scenario) = scenarios()
            .into_iter()
            .find(|(n, ..)| *n == number)
            .expect("a sequence by that number");
        scenario(&mut ModelOps::new(2048));
    }

    #[test]
    fn whole_merge_makes_all_three_the_title() {
        run(1);
    }
    #[test]
    fn a_landed_value_does_not_undo_a_newer_shader_write() {
        run(2);
    }
    #[test]
    fn a_reset_by_the_title_is_not_landed_over() {
        run(3);
    }
    #[test]
    fn a_reset_by_the_title_is_not_landed_over_whole() {
        run(11);
    }
    #[test]
    fn two_pending_landings_and_a_capture_before_either() {
        run(4);
    }
    #[test]
    fn a_counter_set_to_zero_again_goes_up_every_frame() {
        run(5);
    }
    #[test]
    fn a_title_write_under_a_pending_landing_ends_equal_on_both_sides() {
        run(6);
    }
    #[test]
    fn a_stream_that_overflows_is_finished_by_a_second_gather() {
        run(7);
    }
    #[test]
    fn a_neighbour_dword_goes_up_beside_a_pending_one() {
        run(8);
    }
    #[test]
    fn a_same_value_rewrite_over_an_undeclared_write_is_not_seen() {
        run(9);
    }
    #[test]
    fn twins_made_from_live_merge_by_dword_as_a_whole_merge_would() {
        run(10);
    }
}
