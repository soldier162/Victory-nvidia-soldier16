//! The title's walks of its ray tracing structures, found in a program before it is lowered:
//! the loops around its `image_bvh*_intersect_ray` node tests ([`crate::bvh`]), and which of
//! the two shapes the console driver's inline RayQuery compiles to each one is.
//!
//! - **Lane** (one walk per lane): one loop with one `image_bvh64_intersect_ray` over title
//!   memory that sorts boxes and returns barycentrics, a stack in LDS popped with one
//!   `ds_wrxchg_rtn_b32` and pushed with `ds_write_b32`. The top level and the bottom levels
//!   are walked by the same node test; an instance node sends the lane on into a bottom level.
//! - **Wave** (the top level walked by the whole wave): a loop with one 32-bit node test of the
//!   top level and a stack the wave shares in LDS (pushed with `ds_write2_b32`, popped with
//!   `ds_read2_b32`), holding one loop of its own with one 32-bit node test of a bottom level
//!   and a stack per lane popped with one `ds_wrxchg_rtn_b32`.
//!
//! The loops are those of the program as one lane runs it ([`Structured::exits`]), the control
//! flow the lowering emits, with dominators of their own: [`crate::ir::idoms`] follows the
//! wave's blocks and their predecessors. A walk is a *nest*: the innermost loop of its node
//! test, or, while the loop around it holds a node test of its own (the wave shape's top
//! level), that loop. Each nest says where a lane enters it from outside (its *resets*): the
//! blocks at whose end the lowering starts a new walk.
//!
//! Anything else is refused with a reason, and the program's walks stay emulated.

// fixed-seed tables (structure::Fx): same names as std's, no random order
use crate::structure::Map as HashMap;

use crate::bvh;
use crate::gfx10::{Fields, Operand};
use crate::ir::{Program, Reg, Value};
use crate::resource::{BvhNodes, Site};
use crate::structure::{LaneExit, Structured};

/// Refused: a block leaves to an address held in registers, so the loops cannot be known.
pub(crate) const INDIRECT: &str = "an indirect branch in a program that walks";
/// Refused: an edge back into a loop that does not come through its header.
pub(crate) const IRREDUCIBLE: &str = "a loop entered past its header in a program that walks";
/// Refused: a node test or a branch names a block or an instruction the program does not hold.
pub(crate) const NOT_HELD: &str = "a node test or branch the program does not hold";
/// Refused: a node test that no loop goes around.
pub(crate) const OUTSIDE: &str = "a node test outside a loop";
/// Refused: one loop holds two node tests of its own.
pub(crate) const TWO: &str = "two node tests in one loop";
/// Refused: a walk loop that is not the lane shape or the wave shape.
pub(crate) const NEITHER: &str = "a walk of neither known shape";
/// Refused: a node test whose nodes are in a buffer of the host ([`BvhNodes::Resource`]).
pub(crate) const RESOURCE: &str = "a structure that is a resource of the host";
/// Refused: a walk loop whose header only its own loop leads to (the program's first block):
/// there is no block to start a new walk at.
pub(crate) const NO_ENTRY: &str = "a walk loop with no entry from outside";

/// Every reason [`walks`] refuses with (`RayTracing::WHY` lists them for the shader cache).
#[cfg(test)]
pub(crate) const REFUSALS: [&str; 8] = [
    INDIRECT,
    IRREDUCIBLE,
    NOT_HELD,
    OUTSIDE,
    TWO,
    NEITHER,
    RESOURCE,
    NO_ENTRY,
];

/// Which of the two shapes a walk is, with its node tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Shape {
    /// One walk per lane: `site` tests top-level and bottom-level nodes alike.
    Lane { site: Site },
    /// The top level walked by the whole wave (`top`, held by the nest's loop itself) and each
    /// lane's bottom levels (`bottom`, in the one loop inside it).
    Wave { top: Site, bottom: Site },
}

/// The instances a walk enters, as its own code tests them (the title's instance mask test:
/// an instance is entered when its node's mask byte and the walk's mask share a bit). Worked
/// out once with the walks, by [`mask_of`], and used only when the host asks for it
/// (`VICTORY_RT_HW_MASK`, `RAY_QUERY_MASKED`) to hand the trace the same mask.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WalkMask {
    /// Not known: every instance.
    All,
    /// A literal's high byte.
    Literal(u32),
    /// The low byte of a scalar's value, defined before the walk.
    Scalar(Value),
}

/// One walk: its loop, where lanes start it, and its shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Nest {
    /// The loop's header.
    pub header: usize,
    /// The blocks of the loop, the header and the loops inside it included, in order.
    pub blocks: Vec<usize>,
    /// The header's predecessors outside the loop, in order: at the end of each a lane starts
    /// a new walk.
    pub resets: Vec<usize>,
    pub shape: Shape,
    /// The instances the walk enters ([`mask_of`]); [`WalkMask::All`] for a wave walk.
    pub mask: WalkMask,
}

/// The walks of a program.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Walks {
    /// Each node test's walk, as an index into [`Walks::nests`]. A node test in a block no
    /// lane reaches is in none: it is never lowered.
    pub nest_of: HashMap<Site, usize>,
    /// By header, in block order.
    pub nests: Vec<Nest>,
}

impl Walks {
    /// How many walks are of the lane shape and how many of the wave shape.
    #[cfg(test)]
    pub(crate) fn counts(&self) -> (usize, usize) {
        let lanes = self
            .nests
            .iter()
            .filter(|n| matches!(n.shape, Shape::Lane { .. }))
            .count();
        (lanes, self.nests.len() - lanes)
    }
}

/// The walks of `p`, as one lane runs it (`st`), around its node tests (`sites`, as
/// [`crate::resource::Resources::bvh`] lists them). Refused with a reason ([`REFUSALS`])
/// unless every node test a lane can reach is in a walk of a known shape.
pub(crate) fn walks(
    p: &Program,
    st: &Structured,
    sites: &[(Site, BvhNodes)],
) -> Result<Walks, &'static str> {
    if sites.is_empty() {
        return Ok(Walks::default());
    }
    // (the lowering's own view of the blocks: one exit per block)
    if st.exits.len() != p.blocks.len() {
        return Err(NOT_HELD);
    }
    // Every node test must be one the program holds, and one over title memory.
    for &((b, i), nodes) in sites {
        if p.blocks.get(b).is_none_or(|blk| i >= blk.insts.len()) {
            return Err(NOT_HELD);
        }
        if nodes == BvhNodes::Resource {
            return Err(RESOURCE);
        }
    }
    let succ = successors(&st.exits)?;
    let loops = loops(&succ)?;
    // The node tests a lane reaches, each with its innermost loop.
    let mut inner: Vec<(Site, BvhNodes, usize)> = Vec::with_capacity(sites.len());
    for &(site, nodes) in sites {
        if !loops.reached[site.0] {
            continue;
        }
        let Some(l) = loops.innermost[site.0] else {
            return Err(OUTSIDE);
        };
        inner.push((site, nodes, l));
    }
    // How many node tests each loop holds itself (not in a loop inside it).
    let mut direct = vec![0usize; loops.headers.len()];
    for &(_, _, l) in &inner {
        direct[l] += 1;
    }
    // The nest rule: while the loop around a node test's loop holds a node test of its own,
    // the walk is that outer loop's.
    let nest_loop = |mut l: usize| {
        while let Some(up) = loops.parent[l]
            && direct[up] > 0
        {
            l = up;
        }
        l
    };
    // Node tests by their nest's loop, in the order the loops were found (by header).
    let mut by_loop: Vec<Vec<(Site, BvhNodes, usize)>> = vec![Vec::new(); loops.headers.len()];
    for &(site, nodes, l) in &inner {
        by_loop[nest_loop(l)].push((site, nodes, l));
    }
    let mut out = Walks::default();
    let mut order: Vec<usize> = (0..loops.headers.len())
        .filter(|&l| !by_loop[l].is_empty())
        .collect();
    order.sort_by_key(|&l| loops.headers[l]);
    for l in order {
        let here = &by_loop[l];
        // A walk holds only its own node tests: no other walk's inside it.
        let held = inner.iter().filter(|t| loops.body[l][t.0.0]).count();
        if held != here.len() {
            return Err(NEITHER);
        }
        if direct[l] >= 2 {
            return Err(TWO);
        }
        // Where lanes come into the walk from outside it.
        let header = loops.headers[l];
        let resets = entries(&succ, &loops, l);
        if resets.is_empty() {
            return Err(NO_ENTRY);
        }
        let blocks: Vec<usize> = (0..succ.len()).filter(|&b| loops.body[l][b]).collect();
        let shape = shape(p, &loops, l, here)?;
        let n = out.nests.len();
        for &(site, _, _) in here {
            out.nest_of.insert(site, n);
        }
        let mask = if matches!(shape, Shape::Lane { .. }) {
            mask_of(p, &blocks)
        } else {
            WalkMask::All
        };
        out.nests.push(Nest {
            header,
            blocks,
            resets,
            shape,
            mask,
        });
    }
    Ok(out)
}

/// The shape of the walk of loop `l`, which holds the node tests `here` (each with its
/// innermost loop) and no others.
fn shape(
    p: &Program,
    loops: &Loops,
    l: usize,
    here: &[(Site, BvhNodes, usize)],
) -> Result<Shape, &'static str> {
    let name = |(b, i): Site| p.blocks[b].insts[i].name();
    // The instructions named `what` in the blocks `inside` says are in.
    let count = |what: &str, inside: &dyn Fn(usize) -> bool| -> usize {
        p.blocks
            .iter()
            .enumerate()
            .filter(|&(b, _)| loops.reached[b] && inside(b))
            .map(|(_, blk)| blk.insts.iter().filter(|x| x.name() == what).count())
            .sum()
    };
    match *here {
        // Lane: the 64-bit node test, boxes sorted and barycentrics returned (as the driver's
        // RayQuery asks), one pop and some pushes of the lane's stack.
        [(site, BvhNodes::Memory { word1, word3 }, _)] => {
            let body = |b: usize| loops.body[l][b];
            let ok = name(site) == "image_bvh64_intersect_ray"
                && word1 & bvh::BOX_SORT != 0
                && word3 & bvh::RETURN_BARYCENTRICS != 0
                && count("ds_wrxchg_rtn_b32", &body) == 1
                && count("ds_write_b32", &body) >= 1;
            if ok {
                Ok(Shape::Lane { site })
            } else {
                Err(NEITHER)
            }
        }
        // Wave: the top level's node test in the loop itself, the bottom level's in the one
        // loop inside it that holds one.
        [a, b] => {
            let (top, bottom) = if a.2 == l { (a, b) } else { (b, a) };
            if top.2 != l || bottom.2 == l {
                return Err(NEITHER);
            }
            // The loop inside `l` that holds the bottom level's node test.
            let mut inside = bottom.2;
            while let Some(up) = loops.parent[inside]
                && up != l
            {
                inside = up;
            }
            if loops.parent[inside] != Some(l) {
                return Err(NEITHER);
            }
            let outer = |b: usize| loops.body[l][b] && !loops.body[inside][b];
            let lane = |b: usize| loops.body[inside][b];
            let ok = name(top.0) == "image_bvh_intersect_ray"
                && name(bottom.0) == "image_bvh_intersect_ray"
                && count("ds_write2_b32", &outer) >= 1
                && count("ds_read2_b32", &outer) >= 1
                && count("ds_wrxchg_rtn_b32", &lane) == 1;
            if ok {
                Ok(Shape::Wave {
                    top: top.0,
                    bottom: bottom.0,
                })
            } else {
                Err(NEITHER)
            }
        }
        _ => Err(NEITHER),
    }
}

/// The instance mask of a lane walk whose loop is `blocks`, as the walk's own code tests it:
/// every `v_and_b32` of the loop with one source a register whose value is written inside the
/// loop (the instance node's mask word, read there) and the other either
///
/// - a literal that is a byte in the top eight bits (not 0, not the sign bit alone, which is
///   a sign test): [`WalkMask::Literal`] of that byte, or
/// - a scalar written by an `s_lshl_b32` by 24 of a scalar written outside the loop or read
///   on entry: [`WalkMask::Scalar`] of that source, whose low byte is the mask.
///
/// One such instruction (or several that agree) names the mask; none, or two that differ,
/// is [`WalkMask::All`]. Reads the IR only; the shader is not changed by this.
fn mask_of(p: &Program, blocks: &[usize]) -> WalkMask {
    // The values the loop writes: its instructions' results and its phis.
    let mut inside: crate::structure::Set<Value> = crate::structure::Set::default();
    for blk in blocks.iter().filter_map(|&b| p.blocks.get(b)) {
        inside.extend(blk.phis.iter().map(|phi| phi.value));
        inside.extend(blk.insts.iter().flat_map(|i| i.writes.iter().map(|w| w.1)));
    }
    // The scalar `v` holds as the title builds a mask: `x << 24` of a value written outside
    // the loop, which is `x`.
    let shifted = |v: Value| -> Option<Value> {
        p.blocks
            .iter()
            .flat_map(|blk| blk.insts.iter())
            .find_map(|i| {
                if i.name() != "s_lshl_b32"
                    || !i
                        .writes
                        .iter()
                        .any(|w| matches!(w.0, Reg::S(_)) && w.1 == v)
                {
                    return None;
                }
                let Fields::Sop { src, .. } = &i.fields else {
                    return None;
                };
                let [Operand::Scalar { code, .. }, by] = src[..] else {
                    return None;
                };
                let by = match by {
                    Operand::Const(c) => crate::resource::inline(c),
                    Operand::Literal(x) => Some(x),
                    _ => None,
                };
                let x = i.read(Reg::S(code))?;
                (by == Some(24) && !inside.contains(&x)).then_some(x)
            })
    };
    let mut found: Option<WalkMask> = None;
    for blk in blocks.iter().filter_map(|&b| p.blocks.get(b)) {
        for i in blk.insts.iter().filter(|i| i.name() == "v_and_b32") {
            let Fields::Valu(v) = &i.fields else { continue };
            // (an SDWA select, a DPP move or an abs/neg modifier changes what the operands
            // are: `Lower::src` would apply them, so such an and is not a plain mask test)
            if v.sdwa.is_some() || v.dpp.is_some() || v.abs != 0 || v.neg != 0 {
                continue;
            }
            let [a, b] = v.src[..] else { continue };
            // (either order: one source the register read in the loop, one the mask)
            for (reg, other) in [(a, b), (b, a)] {
                let Operand::Vector { reg: r, .. } = reg else {
                    continue;
                };
                if !i.read(Reg::V(r)).is_some_and(|x| inside.contains(&x)) {
                    continue;
                }
                let this = match other {
                    Operand::Literal(m) if m & 0x00FF_FFFF == 0 && m != 0 && m != 0x8000_0000 => {
                        Some(WalkMask::Literal(m >> 24))
                    }
                    Operand::Scalar { code, .. } => {
                        i.read(Reg::S(code)).and_then(shifted).map(WalkMask::Scalar)
                    }
                    _ => None,
                };
                let Some(this) = this else { continue };
                match found {
                    None => found = Some(this),
                    Some(was) if was == this => {}
                    Some(_) => return WalkMask::All,
                }
                break;
            }
        }
    }
    found.unwrap_or(WalkMask::All)
}

/// The blocks outside loop `l` of `loops` (of `succ`) that lead to its header, in order: where
/// lanes come into the loop. None for a loop headed by the entry, which only its own blocks
/// lead back to.
pub(crate) fn entries(succ: &[Vec<usize>], loops: &Loops, l: usize) -> Vec<usize> {
    let Some(&header) = loops.headers.get(l) else {
        return Vec::new();
    };
    (0..succ.len())
        .filter(|&q| loops.reached[q] && !loops.body[l][q] && succ[q].contains(&header))
        .collect()
}

/// Each block's successors as one lane runs it: a jump's target, a branch's two ways (both,
/// whatever the condition: the lowering emits both edges), none at the end.
pub(crate) fn successors(exits: &[LaneExit]) -> Result<Vec<Vec<usize>>, &'static str> {
    let n = exits.len();
    let mut succ = Vec::with_capacity(n);
    for e in exits {
        let to = match *e {
            LaneExit::Jump(t) => vec![t],
            LaneExit::Branch {
                taken, not_taken, ..
            } => vec![taken, not_taken],
            LaneExit::End => Vec::new(),
            LaneExit::Indirect => return Err(INDIRECT),
        };
        if to.iter().any(|&t| t >= n) {
            return Err(NOT_HELD);
        }
        succ.push(to);
    }
    Ok(succ)
}

/// The blocks reached from block 0, in reverse postorder of `succ`.
pub(crate) fn reverse_postorder(succ: &[Vec<usize>]) -> Vec<usize> {
    if succ.is_empty() {
        return Vec::new();
    }
    let mut seen = vec![false; succ.len()];
    let mut post = Vec::with_capacity(succ.len());
    // (block, how many of its successors were looked at)
    let mut stack = vec![(0usize, 0usize)];
    seen[0] = true;
    while let Some(top) = stack.last_mut() {
        let (b, i) = *top;
        top.1 += 1;
        match succ[b].get(i) {
            Some(&s) if !seen[s] => {
                seen[s] = true;
                stack.push((s, 0));
            }
            Some(_) => {}
            None => {
                post.push(b);
                stack.pop();
            }
        }
    }
    post.reverse();
    post
}

/// Each block's immediate dominator over `succ` (Cooper, Harvey and Kennedy's iteration):
/// block 0's is itself, an unreached block's `usize::MAX`. `order` is [`reverse_postorder`].
pub(crate) fn dominators(succ: &[Vec<usize>], order: &[usize]) -> Vec<usize> {
    let n = succ.len();
    let mut idom = vec![usize::MAX; n];
    let Some(&entry) = order.first() else {
        return idom;
    };
    // Each block's place in the order, and its predecessors among the reached blocks.
    let mut index = vec![usize::MAX; n];
    for (k, &b) in order.iter().enumerate() {
        index[b] = k;
    }
    let mut preds: Vec<Vec<usize>> = vec![Vec::new(); n];
    for &b in order {
        for &s in &succ[b] {
            preds[s].push(b);
        }
    }
    idom[entry] = entry;
    // Up the tree from two blocks to where they meet.
    let meet = |idom: &[usize], mut a: usize, mut b: usize| {
        while a != b {
            while index[a] > index[b] {
                a = idom[a];
            }
            while index[b] > index[a] {
                b = idom[b];
            }
        }
        a
    };
    let mut changed = true;
    while changed {
        changed = false;
        for &b in &order[1..] {
            let mut new = usize::MAX;
            for &q in preds[b].iter().filter(|&&q| idom[q] != usize::MAX) {
                new = if new == usize::MAX {
                    q
                } else {
                    meet(&idom, q, new)
                };
            }
            if new != usize::MAX && idom[b] != new {
                idom[b] = new;
                changed = true;
            }
        }
    }
    idom
}

/// The natural loops of a control flow graph, one per header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Loops {
    /// Each loop's header.
    pub headers: Vec<usize>,
    /// Each loop's blocks (by block): the header, and every block that reaches one of its
    /// back edges without passing the header.
    pub body: Vec<Vec<bool>>,
    /// The innermost loop around each loop.
    pub parent: Vec<Option<usize>>,
    /// The innermost loop around each block.
    pub innermost: Vec<Option<usize>>,
    /// Whether block 0 leads to each block.
    pub reached: Vec<bool>,
}

/// The natural loops of `succ` (block 0 the entry): each edge to a block that dominates its
/// source closes the loop of that header. Refused ([`IRREDUCIBLE`]) when an edge goes back
/// to a block that does not dominate it.
pub(crate) fn loops(succ: &[Vec<usize>]) -> Result<Loops, &'static str> {
    let n = succ.len();
    let order = reverse_postorder(succ);
    let idom = dominators(succ, &order);
    let mut index = vec![usize::MAX; n];
    for (k, &b) in order.iter().enumerate() {
        index[b] = k;
    }
    let reached: Vec<bool> = index.iter().map(|&k| k != usize::MAX).collect();
    // Whether `a` dominates `b` (both reached).
    let dominates = |a: usize, mut b: usize| loop {
        if a == b {
            return true;
        }
        let up = idom[b];
        if up == b || up == usize::MAX {
            return false;
        }
        b = up;
    };
    let mut preds: Vec<Vec<usize>> = vec![Vec::new(); n];
    // The back edges' sources, by header.
    let mut latches: Vec<Vec<usize>> = vec![Vec::new(); n];
    for &b in &order {
        for &s in &succ[b] {
            preds[s].push(b);
            if index[s] <= index[b] {
                if !dominates(s, b) {
                    return Err(IRREDUCIBLE);
                }
                latches[s].push(b);
            }
        }
    }
    // Each header's loop: back from its latches to the header.
    let mut headers = Vec::new();
    let mut body = Vec::new();
    for &h in &order {
        if latches[h].is_empty() {
            continue;
        }
        let mut inside = vec![false; n];
        inside[h] = true;
        let mut work = latches[h].clone();
        while let Some(b) = work.pop() {
            if inside[b] {
                continue;
            }
            inside[b] = true;
            work.extend(preds[b].iter().copied());
        }
        headers.push(h);
        body.push(inside);
    }
    let size: Vec<usize> = body
        .iter()
        .map(|inside| inside.iter().filter(|&&x| x).count())
        .collect();
    // The smallest loop holding something is the innermost one around it (natural loops of
    // a reducible graph nest or keep apart).
    let smallest = |holds: &dyn Fn(usize) -> bool| -> Option<usize> {
        (0..headers.len())
            .filter(|&k| holds(k))
            .min_by_key(|&k| size[k])
    };
    let parent: Vec<Option<usize>> = (0..headers.len())
        .map(|l| smallest(&|k| k != l && body[k][headers[l]]))
        .collect();
    let innermost: Vec<Option<usize>> = (0..n).map(|b| smallest(&|k| body[k][b])).collect();
    Ok(Loops {
        headers,
        body,
        parent,
        innermost,
        reached,
    })
}
