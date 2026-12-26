//! Boolean operations on filled shapes.
//!
//! Both operands are reduced to rings of straight segments — curves are
//! flattened first, so a boolean result is an approximation of curved input
//! the way it is in every editor that offers one — and then combined by
//! classifying edges rather than by walking a winding number:
//!
//! 1. every edge is split at each crossing with the other shape,
//! 2. each fragment is asked whether its midpoint lies inside the other
//!    shape, which is a plain even-odd test,
//! 3. the operation says which answers to keep, and
//! 4. the kept fragments are chained back into closed rings.
//!
//! It is the least clever of the standard methods and the easiest to be
//! sure of, which is what matters when the result becomes a document the
//! user then edits. Where it cannot be sure — a chain that will not close,
//! usually because the two outlines share an edge exactly — it says so
//! rather than returning something plausible.

/// Which combination to take. Named as the buttons are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoolOp {
    /// Everything either shape covers.
    Union,
    /// Only what both cover.
    Intersect,
    /// The first shape with the second taken out of it.
    Subtract,
    /// Everything exactly one of them covers.
    Exclude,
}

impl BoolOp {
    pub fn from_name(name: &str) -> Option<BoolOp> {
        match name {
            "union" => Some(BoolOp::Union),
            "intersect" => Some(BoolOp::Intersect),
            "subtract" => Some(BoolOp::Subtract),
            "exclude" => Some(BoolOp::Exclude),
            _ => None,
        }
    }
}

type Point = [f32; 2];
type Ring = Vec<Point>;

/// How close two coordinates must be to count as the same point when
/// fragments are chained back together. Coordinates are document pixels,
/// so this is far below anything visible and far above the error of the
/// intersection arithmetic.
const WELD: f32 = 1e-3;

/// How far `chain` reaches, past a weld, for the edge going back down the
/// other side of a sliver's tip (see there).
const TIP: f32 = 0.5;

/// Even-odd containment against a set of rings.
fn covers(rings: &[Ring], p: Point) -> bool {
    let mut inside = false;
    for ring in rings {
        if ring.len() < 3 {
            continue;
        }
        for i in 0..ring.len() {
            let a = ring[i];
            let b = ring[(i + 1) % ring.len()];
            if (a[1] > p[1]) != (b[1] > p[1]) {
                let t = (p[1] - a[1]) / (b[1] - a[1]);
                if p[0] < a[0] + t * (b[0] - a[0]) {
                    inside = !inside;
                }
            }
        }
    }
    inside
}

/// Where two segments cross, as the parameter along each. Parallel or
/// touching-at-an-endpoint pairs report nothing: an endpoint crossing is
/// already a vertex, and splitting there would only make a zero-length
/// fragment. How near an end is a share of the edge up to a length, and
/// past that a distance under the nudge [`combine_or_nudge`] gives: a
/// share of an edge across a page for print was wider than the nudge, and
/// two boxes that long sharing their sides were never told apart.
fn crossing(a0: Point, a1: Point, b0: Point, b1: Point) -> Option<(f32, f32)> {
    let (rx, ry) = (a1[0] - a0[0], a1[1] - a0[1]);
    let (sx, sy) = (b1[0] - b0[0], b1[1] - b0[1]);
    let denom = rx * sy - ry * sx;
    if denom.abs() < 1e-12 {
        return None;
    }
    let (qpx, qpy) = (b0[0] - a0[0], b0[1] - a0[1]);
    let t = (qpx * sy - qpy * sx) / denom;
    let u = (qpx * ry - qpy * rx) / denom;
    let (at, au) = (end_share(rx, ry), end_share(sx, sy));
    if (at..=1.0 - at).contains(&t) && (au..=1.0 - au).contains(&u) {
        Some((t, u))
    } else {
        None
    }
}

/// The share of an edge this long that is its end (see [`crossing`]).
fn end_share(dx: f32, dy: f32) -> f32 {
    (5e-4 / dx.hypot(dy).max(1e-6)).min(1e-6)
}

/// One ring's edges, each split at every crossing with `other`.
fn split_ring(ring: &Ring, other: &[Ring]) -> Vec<(Point, Point)> {
    let mut out = Vec::new();
    for i in 0..ring.len() {
        let (a0, a1) = (ring[i], ring[(i + 1) % ring.len()]);
        let mut cuts: Vec<f32> = Vec::new();
        for o in other {
            for j in 0..o.len() {
                let (b0, b1) = (o[j], o[(j + 1) % o.len()]);
                if let Some((t, _)) = crossing(a0, a1, b0, b1) {
                    cuts.push(t);
                }
            }
        }
        cuts.push(0.0);
        cuts.push(1.0);
        cuts.sort_by(|x, y| x.partial_cmp(y).unwrap_or(std::cmp::Ordering::Equal));
        let at = |t: f32| [a0[0] + (a1[0] - a0[0]) * t, a0[1] + (a1[1] - a0[1]) * t];
        let least = end_share(a1[0] - a0[0], a1[1] - a0[1]);
        for w in cuts.windows(2) {
            if w[1] - w[0] < least {
                continue;
            }
            out.push((at(w[0]), at(w[1])));
        }
    }
    out
}

/// Whether an edge of `a` runs along an edge of `b` for some way, the two
/// nowhere further apart there than a weld.
fn share_an_edge(a: &[Ring], b: &[Ring]) -> bool {
    const APART: f64 = 2e-3;
    const ALONG: f64 = 0.01;
    let edges = |rings: &[Ring]| -> Vec<(Point, Point)> {
        rings
            .iter()
            .flat_map(|r| (0..r.len()).map(move |i| (r[i], r[(i + 1) % r.len()])))
            .filter(|(p, q)| p != q)
            .collect()
    };
    // Only what lies where the other does.
    let (mut lo, mut hi) = ([f32::MAX; 2], [f32::MIN; 2]);
    for p in b.iter().flatten() {
        for k in 0..2 {
            lo[k] = lo[k].min(p[k] - 0.01);
            hi[k] = hi[k].max(p[k] + 0.01);
        }
    }
    let mut ours = edges(a);
    ours.retain(|(p, q)| (0..2).all(|k| p[k].min(q[k]) <= hi[k] && p[k].max(q[k]) >= lo[k]));
    let least = |e: &(Point, Point)| e.0[0].min(e.1[0]);
    let most = |e: &(Point, Point)| e.0[0].max(e.1[0]);
    ours.sort_by(|p, q| least(p).total_cmp(&least(q)));
    // The longest of them across, so that where to start looking is known.
    let widest = ours.iter().map(|e| most(e) - least(e)).fold(0.0, f32::max);
    edges(b).iter().any(|e| {
        let (x0, x1) = (least(e) - 0.01, most(e) + 0.01);
        let from = ours.partition_point(|o| least(o) < x0 - widest);
        ours[from..].iter().take_while(|o| least(o) <= x1).any(|o| {
            let d = |p: Point, q: Point| {
                (
                    f64::from(q[0]) - f64::from(p[0]),
                    f64::from(q[1]) - f64::from(p[1]),
                )
            };
            let r = d(o.0, o.1);
            let len = r.0.hypot(r.1);
            // Each end of the other, as along this one and off it.
            let on = |p: Point| {
                let v = d(o.0, p);
                ((v.0 * r.0 + v.1 * r.1) / len, (v.1 * r.0 - v.0 * r.1) / len)
            };
            let (p, q) = (on(e.0), on(e.1));
            let (p, q) = if p.0 <= q.0 { (p, q) } else { (q, p) };
            let (lo, hi) = (p.0.max(0.0), q.0.min(len));
            if hi - lo < ALONG {
                return false;
            }
            let off = |t: f64| p.1 + (q.1 - p.1) * (t - p.0) / (q.0 - p.0);
            off(lo).abs() <= APART && off(hi).abs() <= APART
        })
    })
}

/// Chain directed fragments into closed rings, following each fragment to
/// whichever unused one starts where it ended. `None` when a chain runs out
/// of continuations before closing, which means the fragment set was not a
/// set of closed loops and no honest ring can be built from it.
fn chain(fragments: Vec<(Point, Point)>) -> Option<Vec<Ring>> {
    // Ends meet when they are within a weld of each other — a distance,
    // looked up through a grid of that size and the cells round it. Keyed
    // by the cell alone, two ends a ten-thousandth apart either side of
    // a cell's edge were strangers: the one crossing worked out from
    // each of the two edges that make it landed at 0.5175 and at
    // 0.51750004, which round to different cells, and an outline that
    // crossed itself there could not be closed.
    let key = |p: Point| ((p[0] / WELD).round() as i64, (p[1] / WELD).round() as i64);
    let near = |a: Point, b: Point| (a[0] - b[0]).abs() <= WELD && (a[1] - b[1]).abs() <= WELD;
    let mut starts: std::collections::HashMap<(i64, i64), Vec<usize>> =
        std::collections::HashMap::new();
    for (i, f) in fragments.iter().enumerate() {
        starts.entry(key(f.0)).or_default().push(i);
    }
    let mut used = vec![false; fragments.len()];
    let following = |end: Point, used: &[bool]| -> Option<usize> {
        let (kx, ky) = key(end);
        let mut best: Option<(f32, usize)> = None;
        for dy in -1..=1 {
            for dx in -1..=1 {
                for &i in starts.get(&(kx + dx, ky + dy)).into_iter().flatten() {
                    let s = fragments[i].0;
                    if used[i] || !near(s, end) {
                        continue;
                    }
                    let d = (s[0] - end[0]).powi(2) + (s[1] - end[1]).powi(2);
                    if best.is_none_or(|(b, _)| d < b) {
                        best = Some((d, i));
                    }
                }
            }
        }
        best.map(|(_, i)| i)
    };
    let mut rings = Vec::new();
    for seed in 0..fragments.len() {
        if used[seed] {
            continue;
        }
        let mut ring: Ring = vec![fragments[seed].0];
        let mut at = seed;
        used[at] = true;
        loop {
            let end = fragments[at].1;
            if near(end, ring[0]) {
                break;
            }
            ring.push(end);
            // Where no start is within a weld, the outline has run into
            // the tip of a sliver — a line out and a curve back along very
            // nearly the same way, thinner near its point than the offset
            // `nonzero_as_even_odd` reads either side of an edge at, so the
            // last few edges up to the point could not be told inside from
            // out and were dropped. The edge going back the other side
            // starts a little way down. Taken as the next one only where it
            // is the nearest start of all and within half a unit — a tip,
            // not a gap in the outline — and only when nothing else would
            // close it.
            let next = match following(end, &used) {
                Some(next) => next,
                None => {
                    let (d, i) = fragments
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| !used[*i])
                        .map(|(i, f)| ((f.0[0] - end[0]).hypot(f.0[1] - end[1]), i))
                        .fold((f32::MAX, usize::MAX), |b, c| if c.0 < b.0 { c } else { b });
                    if i == usize::MAX || d > TIP {
                        return None;
                    }
                    i
                }
            };
            used[next] = true;
            at = next;
            // A ring longer than the whole fragment set is a cycle that is
            // eating its own tail; give up rather than spin.
            if ring.len() > fragments.len() + 1 {
                return None;
            }
        }
        if ring.len() >= 3 {
            rings.push(ring);
        }
    }
    (!rings.is_empty()).then_some(rings)
}

/// Combine two sets of rings, asking again with the second nudged where
/// the first answer is that they cannot be. `Some` of no rings is an
/// answer with nothing in it — two that do not meet, or only touch,
/// intersected; all of the first taken away — and `None` is only an
/// answer that cannot be traced. Both used to be `None`, and every
/// caller read it as the second.
///
/// [`combine`] declines outlines whose edges overlap exactly rather than
/// guessing what was meant, which is the honest answer to an ambiguous
/// question. It is also the answer to a question people ask constantly
/// and do not think is ambiguous: two rectangles snapped edge to edge
/// and united. Snapping is *for* landing edges exactly on each other, so
/// the editor spends its time arranging the one case the arithmetic
/// refuses.
///
/// So on that answer, and only that one, ask again with the second set
/// moved a five-hundredth of a pixel. Shapes here are sampled on a grid
/// four to the pixel, so that is a hundred-and-twenty-eighth of the
/// distance between samples: it can move one sample in sixteen, on the
/// pixels an edge actually crosses. What it cannot do is turn a union
/// into an error message.
///
/// The nudge leaves a mark of its own where the answer runs along the
/// edge the two shared: a ring a five-hundredth of a pixel thick, which
/// is the nudge and not the shapes. Those are dropped, and an answer that
/// was nothing *but* them is nothing — `Some` of no rings. A box snapped
/// to a selection's edge and covering the whole of it, taken away, used
/// to leave a selection of one such sliver: invisible, and every brush
/// confined to it painted nowhere.
pub fn combine_or_nudge(a: &[Ring], b: &[Ring], op: BoolOp) -> Option<Vec<Ring>> {
    combine_or_nudge_traced(a, b, op, false)
}

/// [`combine_or_nudge`], told whether `a` is itself an answer traced here
/// — the running result of combining several, which never crosses itself
/// — so it is not asked again whether it does. Asked of the whole growing
/// result at every step, uniting a line of 360 letters took over a minute.
pub fn combine_or_nudge_traced(
    a: &[Ring],
    b: &[Ring],
    op: BoolOp,
    a_traced: bool,
) -> Option<Vec<Ring>> {
    // A shape and an exact copy of it — Ctrl+J and the copy typed back
    // into place — is the case every edge overlaps, and nudged, a curve
    // meets its copy at a grazing angle all the way round, which the
    // arithmetic refused about one time in thirty. The answer needs no
    // arithmetic: the shape itself, or nothing.
    let same = a.len() == b.len()
        && a.iter().zip(b).all(|(r, q)| {
            r.len() == q.len()
                && r.iter()
                    .zip(q)
                    .all(|(p, q)| (p[0] - q[0]).abs() <= 1e-3 && (p[1] - q[1]).abs() <= 1e-3)
        });
    if same {
        return Some(match op {
            // The shape itself, traced if it was not: handed back as drawn,
            // a star crossing itself went on as an answer that crossed
            // nothing, and the next shape was refused.
            BoolOp::Union | BoolOp::Intersect if !a_traced => {
                uncrossed(a).unwrap_or_else(|| a.to_vec())
            }
            BoolOp::Union | BoolOp::Intersect => a.to_vec(),
            _ => Vec::new(),
        });
    }
    // Outlines kept whole of an exclusion can run along one another — two
    // boxes level with each other — and an edge drawn twice in the one
    // shape is told apart by no nudge of the other: it is said first as
    // what it covers.
    let apart = |rings: &[Ring]| -> Option<Vec<Ring>> {
        (1..rings.len())
            .any(|i| share_an_edge(&rings[..i], &rings[i..=i]))
            .then(|| told_apart(rings))
            .filter(|out| out.as_slice() != rings)
    };
    if op != BoolOp::Exclude {
        let (one, other) = (if a_traced { None } else { apart(a) }, apart(b));
        if one.is_some() || other.is_some() {
            let traced = a_traced || one.is_some();
            let (a, b) = (one.as_deref().unwrap_or(a), other.as_deref().unwrap_or(b));
            return combine_nudged(a, b, op, traced);
        }
    }
    combine_nudged(a, b, op, a_traced)
}

/// [`combine_or_nudge_traced`] of outlines as they are, which
/// [`told_apart`] asks: asked for their own shared edges as well, it would
/// be asking itself.
fn combine_nudged(a: &[Ring], b: &[Ring], op: BoolOp, a_traced: bool) -> Option<Vec<Ring>> {
    // Far from the origin a coordinate is no finer than a weld, and the
    // one crossing worked out from each of its two edges came out two
    // points: a star past 8,192 could not be combined with anything. So
    // the work is done about the shapes' own middle.
    let most = |rings: &[Ring]| {
        rings
            .iter()
            .flatten()
            .flatten()
            .fold(0.0f32, |m, v| m.max(v.abs()))
    };
    if most(a).max(most(b)) > 4096.0 {
        let (mut lo, mut hi) = ([f32::MAX; 2], [f32::MIN; 2]);
        for p in a.iter().chain(b).flatten() {
            for k in 0..2 {
                lo[k] = lo[k].min(p[k]);
                hi[k] = hi[k].max(p[k]);
            }
        }
        // A whole number, which is taken off exactly.
        let mid = [0, 1].map(|k| (lo[k] / 2.0 + hi[k] / 2.0).round());
        let by = |rings: &[Ring], way: f32| -> Vec<Ring> {
            rings
                .iter()
                .map(|r| {
                    r.iter()
                        .map(|p| [p[0] + mid[0] * way, p[1] + mid[1] * way])
                        .collect()
                })
                .collect()
        };
        if mid.iter().all(|m| m.is_finite()) && mid.iter().any(|m| m.abs() > 1024.0) {
            return combine_nudged(&by(a, -1.0), &by(b, -1.0), op, a_traced)
                .map(|rings| by(&rings, 1.0));
        }
    }
    let given = combine_traced(a, b, op, a_traced);
    // Only an answer that is the two combined, wherever it is looked at: a
    // frame and a rectangle from its hole's corner to its own lost shared
    // edges, and what was left closed up as one outline of the whole frame.
    // (An exclusion's is the outlines kept whole.)
    let clear = (reach_of(a).max(reach_of(b)) / 400.0).clamp(4.0 / 512.0, 0.75);
    let right = |rings: &[Ring]| op == BoolOp::Exclude || agrees_clear(a, b, rings, op, clear);
    let given = given.filter(|g| right(g));
    // An answer with the two sharing an edge can have been traced down
    // both sides of it, a seam or the frame of a corner taken away: that
    // is asked nudged as well, and the fewest outlines are the answer.
    if given.is_some() && (op == BoolOp::Exclude || !share_an_edge(a, b)) {
        return given;
    }
    const NUDGE: f32 = 1.0 / 512.0;
    let moved_by = |dx: f32, dy: f32| -> Vec<Ring> {
        b.iter()
            .map(|ring| ring.iter().map(|p| [p[0] + dx, p[1] + dy]).collect())
            .collect()
    };
    // Each way round, not one: a region whose own edges came from a box
    // nudged one way lines up exactly with the next box nudged the same
    // way, and every combine after the first failed the same.
    // And the answer of fewest outlines among them, not the first: a
    // shape right of or below the one it shared an edge with was pulled
    // away by the first nudge, the union "succeeded" across a gap a
    // five-hundredth of a pixel wide, and its border was drawn down the
    // seam. The slanted ways too, not only the diagonals: at 45° each
    // diagonal runs along one pair of shared edges, and every nudge left
    // them overlapping, so shapes turned so were refused.
    // Put back where the two were given, so an answer worked out with
    // one of them nudged lands on their own coordinates: left a
    // five-hundredth off, the next tile snapped to the old edge met the
    // answer across that gap, and a row of three, a grid or a frame of
    // bars came out as rings with outlines drawn down every seam. A point
    // goes to a corner the two were given, or onto a level or upright
    // edge of theirs, and only those: snapped across and down to any
    // coordinate near, a slanted edge's points were moved off it, and
    // tiles turned a few degrees, nearly but not quite meeting the next,
    // were refused.
    let snap = Snap::new(a.iter().chain(b.iter()), 2.0 * NUDGE);
    // All of an answer or none of it: where a point lies by a slanted edge
    // and is not one of its corners, there is nowhere exact to put it,
    // and an answer put back around it had edges a hair off the next
    // shape's, which no nudge could part (tiles turned 30°, refused).
    let put_back = |rings: Vec<Ring>| -> Vec<Ring> {
        let mut snapped: Vec<Ring> = Vec::with_capacity(rings.len());
        for ring in &rings {
            let mut out: Ring = Vec::with_capacity(ring.len());
            for &p in ring {
                let Some(q) = snap.at(p) else {
                    return rings;
                };
                if out.last() != Some(&q) {
                    out.push(q);
                }
            }
            while out.len() > 1 && out.first() == out.last() {
                out.pop();
            }
            if out.len() >= 3 {
                snapped.push(out);
            }
        }
        unslit(snapped)
    };
    let mut found = given;
    if found.as_ref().is_some_and(|f| f.len() == 1) {
        return found;
    }
    for (dx, dy) in [
        (1.0, 1.0),
        (-1.0, -1.0),
        (1.0, -1.0),
        (-1.0, 1.0),
        (1.0, 0.37),
        (-1.0, -0.37),
        (0.37, -1.0),
        (-0.37, 1.0),
        // Straight across and straight down: at 45° every way above runs
        // nearly along one pair of edges, moving it less than the weld
        // apart, and four tiles turned so were refused.
        (1.0, 0.0),
        (0.0, 1.0),
        (-1.0, 0.0),
        (0.0, -1.0),
    ] {
        if let Some(rings) = combine_traced(a, &moved_by(dx * NUDGE, dy * NUDGE), op, a_traced) {
            let rings = without_slivers(put_back(rings), 2.0 * NUDGE);
            // Something before nothing, then the fewest.
            let rank = |r: &Vec<Ring>| (r.is_empty(), r.len());
            let fewer = found.as_ref().is_none_or(|f| rank(&rings) < rank(f));
            if fewer && right(&rings) {
                let one = rings.len() == 1;
                found = Some(rings);
                if one {
                    break;
                }
            }
        }
    }
    let Some(rings) = found else {
        // Two that only touched, as given or moved apart: an intersection
        // of nothing, or all of the first taken away. Said as what it is.
        // Anything else is not traced here: a caller with pixels to hand
        // (a selection) combines them instead.
        let nothing = leaves_nothing(a, b, op) || leaves_nothing(a, &moved_by(NUDGE, NUDGE), op);
        return nothing.then(Vec::new);
    };
    // Thinner on average than two nudges. (An outline that crosses itself
    // can have two sides that cancel, and is no sliver: a shape of three
    // united went with them.)
    let slim = without_slivers(rings.clone(), 2.0 * NUDGE);
    Some(if right(&slim) { slim } else { rings })
}

/// Where an answer worked out with a shape nudged is put back: the
/// corners the shapes were given, and their level and upright edges.
struct Snap {
    reach: f32,
    corners: Vec<Point>,
    /// Upright edges, `(x, y0, y1)`, by x.
    upright: Vec<(f32, f32, f32)>,
    /// Level edges, `(y, x0, x1)`, by y.
    level: Vec<(f32, f32, f32)>,
    /// Every other edge, by the least x it reaches.
    slanted: Vec<(Point, Point)>,
}

impl Snap {
    fn new<'r>(rings: impl Iterator<Item = &'r Ring>, reach: f32) -> Snap {
        let mut corners = Vec::new();
        let (mut upright, mut level, mut slanted) = (Vec::new(), Vec::new(), Vec::new());
        for ring in rings {
            for (i, &p) in ring.iter().enumerate() {
                corners.push(p);
                let q = ring[(i + 1) % ring.len()];
                if p[0] == q[0] && p[1] != q[1] {
                    upright.push((p[0], p[1].min(q[1]), p[1].max(q[1])));
                } else if p[1] == q[1] && p[0] != q[0] {
                    level.push((p[1], p[0].min(q[0]), p[0].max(q[0])));
                } else if p != q {
                    slanted.push(if p[0] <= q[0] { (p, q) } else { (q, p) });
                }
            }
        }
        corners.sort_by(|p, q| p[0].total_cmp(&q[0]));
        upright.sort_by(|p, q| p.0.total_cmp(&q.0));
        level.sort_by(|p, q| p.0.total_cmp(&q.0));
        slanted.sort_by(|p, q| p.0[0].total_cmp(&q.0[0]));
        Snap {
            reach,
            corners,
            upright,
            level,
            slanted,
        }
    }

    /// Whether `p` lies within reach of a slanted edge.
    fn by_slant(&self, p: Point) -> bool {
        let r = self.reach;
        let end = self.slanted.partition_point(|e| e.0[0] <= p[0] + r);
        self.slanted[..end].iter().any(|&(a, b)| {
            if b[0] < p[0] - r || a[1].min(b[1]) > p[1] + r || a[1].max(b[1]) < p[1] - r {
                return false;
            }
            let (dx, dy) = (f64::from(b[0] - a[0]), f64::from(b[1] - a[1]));
            let (px, py) = (f64::from(p[0] - a[0]), f64::from(p[1] - a[1]));
            let len2 = dx * dx + dy * dy;
            let t = ((px * dx + py * dy) / len2).clamp(0.0, 1.0);
            (px - t * dx).hypot(py - t * dy) <= f64::from(r)
        })
    }

    /// Where `p` goes back to: a corner, or onto a level or upright
    /// edge, or where it is. `None` where it has moved and lies by a
    /// slanted edge.
    fn at(&self, p: Point) -> Option<Point> {
        let r = self.reach;
        let from = self.corners.partition_point(|c| c[0] < p[0] - r);
        // A point where it was given stays; one moved by a slanted edge
        // has nowhere exact to go, even to a corner: put back there, the
        // edges either side of it lay along the next shape's slanted
        // edges partway, which the arithmetic cannot see as overlapping,
        // and tiles turned 45° were refused.
        let given = self.corners[from..]
            .iter()
            .take_while(|c| c[0] <= p[0] + r)
            .any(|c| *c == p);
        if given {
            return Some(p);
        }
        if self.by_slant(p) {
            return None;
        }
        let corner = self.corners[from..]
            .iter()
            .take_while(|c| c[0] <= p[0] + r)
            .filter(|c| (c[1] - p[1]).abs() <= r)
            .min_by(|c, d| {
                let e = |c: &&Point| (c[0] - p[0]).abs() + (c[1] - p[1]).abs();
                e(c).total_cmp(&e(d))
            });
        if let Some(c) = corner {
            return Some(*c);
        }
        // Onto an edge along one way, for the coordinate across it.
        let onto = |edges: &[(f32, f32, f32)], at: f32, along: f32| -> f32 {
            let from = edges.partition_point(|e| e.0 < at - r);
            edges[from..]
                .iter()
                .take_while(|e| e.0 <= at + r)
                .filter(|e| along >= e.1 - r && along <= e.2 + r)
                .map(|e| e.0)
                .min_by(|x, y| (x - at).abs().total_cmp(&(y - at).abs()))
                .unwrap_or(at)
        };
        Some([
            onto(&self.upright, p[0], p[1]),
            onto(&self.level, p[1], p[0]),
        ])
    }
}

/// Rings put back on the coordinates they were worked out near, with
/// what that closed up taken out: a hole a nudge had opened to the
/// outside came back as one ring running in along a slit of no width and
/// out the same way, and its outline was drawn across the bar; a bar
/// taken out of a square edge to edge left the two halves one ring, a
/// slit down the side between them. Level and upright edges that run
/// both ways along the same stretch are cancelled, and what is left is
/// traced again — the outline and its hole apart, the halves apart.
/// Rings with no stretch run both ways, and none passing one point
/// twice, are handed back as they are.
fn unslit(rings: Vec<Ring>) -> Vec<Ring> {
    // Every point the rings pass, by the line it lies on, so an edge is
    // cut wherever another edge meets it.
    let mut on_x: std::collections::HashMap<u32, Vec<f32>> = std::collections::HashMap::new();
    let mut on_y: std::collections::HashMap<u32, Vec<f32>> = std::collections::HashMap::new();
    for p in rings.iter().flatten() {
        on_x.entry(p[0].to_bits()).or_default().push(p[1]);
        on_y.entry(p[1].to_bits()).or_default().push(p[0]);
    }
    // How many times each piece of a level or upright line is run, either
    // way: +1 one way, -1 the other.
    // In an order of their own, the same every time: walked in a hash
    // map's order, the pieces were traced differently on every ask, and
    // a union of nine tiles came back right most times and missing most
    // of its tiles the others.
    let mut runs: std::collections::BTreeMap<(bool, u32, u32, u32), i32> =
        std::collections::BTreeMap::new();
    // Whether any stretch was run both ways — a slit — which is the only
    // case anything is traced again.
    let mut both_ways = false;
    let mut others: Vec<(Point, Point)> = Vec::new();
    for ring in &rings {
        for (i, &p) in ring.iter().enumerate() {
            let q = ring[(i + 1) % ring.len()];
            let (upright, line, a, b) = if p[0] == q[0] && p[1] != q[1] {
                (true, p[0], p[1], q[1])
            } else if p[1] == q[1] && p[0] != q[0] {
                (false, p[1], p[0], q[0])
            } else {
                others.push((p, q));
                continue;
            };
            let (lo, hi, way) = if a < b { (a, b, 1) } else { (b, a, -1) };
            let stops = if upright {
                &on_x[&line.to_bits()]
            } else {
                &on_y[&line.to_bits()]
            };
            let mut cuts: Vec<f32> = stops
                .iter()
                .copied()
                .filter(|v| *v > lo && *v < hi)
                .collect();
            cuts.push(lo);
            cuts.push(hi);
            cuts.sort_by(f32::total_cmp);
            cuts.dedup();
            for w in cuts.windows(2) {
                let n = runs
                    .entry((upright, line.to_bits(), w[0].to_bits(), w[1].to_bits()))
                    .or_insert(0);
                if *n != 0 && n.signum() != way {
                    both_ways = true;
                }
                *n += way;
            }
        }
    }
    // And wherever a ring passes one point twice: carried on to the next
    // shape so, a grid of tiles touching at their corners came out with
    // an outline drawn across its middle.
    let pinched = || {
        rings.iter().any(|ring| {
            let mut seen = std::collections::HashSet::with_capacity(ring.len());
            ring.iter()
                .any(|p| !seen.insert((p[0].to_bits(), p[1].to_bits())))
        })
    };
    if !both_ways && !pinched() {
        return rings;
    }
    let mut fragments = others;
    for ((upright, line, lo, hi), n) in runs {
        let (line, lo, hi) = (f32::from_bits(line), f32::from_bits(lo), f32::from_bits(hi));
        let point = |v: f32| if upright { [line, v] } else { [v, line] };
        let (from, to) = (point(lo), point(hi));
        for _ in 0..n.unsigned_abs() {
            fragments.push(if n > 0 { (from, to) } else { (to, from) });
        }
    }
    // Which side the rings hold what they cover on, by their area's sign:
    // the outline the way round its holes are not.
    let area: f64 = rings
        .iter()
        .map(|r| {
            (0..r.len())
                .map(|i| {
                    let (p, q) = (r[i], r[(i + 1) % r.len()]);
                    f64::from(p[0]) * f64::from(q[1]) - f64::from(q[0]) * f64::from(p[1])
                })
                .sum::<f64>()
        })
        .sum();
    traced_by_faces(&fragments, area > 0.0).unwrap_or(rings)
}

/// Directed edges whose ends meet exactly chained into rings, where more
/// than one edge leaves a point taking the one that turns most toward
/// what is covered (`left`: covered on the left of each edge). Two loops
/// that touch at a corner are then traced as touching, never crossing:
/// [`chain`] takes the first edge it finds, and a crossing ring, taken
/// for an answer that crosses nothing, was misread by the next shape.
fn traced_by_faces(edges: &[(Point, Point)], left: bool) -> Option<Vec<Ring>> {
    let key = |p: Point| (p[0].to_bits(), p[1].to_bits());
    let mut leaving: std::collections::HashMap<(u32, u32), Vec<usize>> =
        std::collections::HashMap::new();
    for (i, e) in edges.iter().enumerate() {
        leaving.entry(key(e.0)).or_default().push(i);
    }
    let dir = |e: &(Point, Point)| {
        (
            f64::from(e.1[0]) - f64::from(e.0[0]),
            f64::from(e.1[1]) - f64::from(e.0[1]),
        )
    };
    let mut used = vec![false; edges.len()];
    let mut rings = Vec::new();
    for first in 0..edges.len() {
        if used[first] {
            continue;
        }
        used[first] = true;
        let mut ring: Ring = vec![edges[first].0];
        let mut at = first;
        loop {
            let end = edges[at].1;
            let (ix, iy) = dir(&edges[at]);
            // Every edge leaving here not yet taken, and the first one if
            // the ring has come back to where it began.
            let mut best: Option<(f64, usize)> = None;
            for &j in leaving.get(&key(end)).into_iter().flatten() {
                if used[j] && j != first {
                    continue;
                }
                if j == first && key(end) != key(edges[first].0) {
                    continue;
                }
                let (ox, oy) = dir(&edges[j]);
                let turn = (ix * oy - iy * ox).atan2(ix * ox + iy * oy);
                let score = if left { turn } else { -turn };
                if best.is_none_or(|(b, _)| score > b) {
                    best = Some((score, j));
                }
            }
            let (_, next) = best?;
            if next == first {
                break;
            }
            used[next] = true;
            ring.push(end);
            at = next;
            if ring.len() > edges.len() + 1 {
                return None;
            }
        }
        if ring.len() >= 3 {
            rings.push(ring);
        }
    }
    Some(rings)
}

/// `rings` without what is thinner than `thinnest` all the way along:
/// first each spike — a ring running out along a line and straight back,
/// which encloses nothing — is cut off its ring, then each ring whose
/// area against its perimeter says it is on average thinner than
/// `thinnest` is dropped. Two outlines that meet along an edge, or were
/// flattened from the same curve a little differently, leave both behind
/// when one is taken from the other; neither is anything anybody picked.
/// Worked out in f64 from each ring's first point: in f32 at page
/// coordinates, a sliver a five-hundredth of a pixel thick a few hundred
/// pixels from the origin read as twice as thick as it was.
pub fn without_slivers(rings: Vec<Ring>, thinnest: f32) -> Vec<Ring> {
    let thinnest = f64::from(thinnest);
    // Whether `q` is the tip of a spike between `p` and `r`: the way on
    // turns back on the way there, and the triangle the three make is no
    // more than `near` across its longest side (out and back to the same
    // point is a spike however long). Points merely along a line are
    // left where they are.
    let near = thinnest / 4.0;
    let spike = |p: Point, q: Point, r: Point| -> bool {
        let at = |a: Point, b: Point| {
            (
                f64::from(b[0]) - f64::from(a[0]),
                f64::from(b[1]) - f64::from(a[1]),
            )
        };
        let (u, v, w) = (at(p, q), at(q, r), at(p, r));
        if u.0 * v.0 + u.1 * v.1 > 0.0 {
            return false;
        }
        let longest = u.0.hypot(u.1).max(v.0.hypot(v.1)).max(w.0.hypot(w.1));
        longest <= 1e-9 || (u.0 * w.1 - u.1 * w.0).abs() / longest <= near
    };
    rings
        .into_iter()
        .filter_map(|ring| {
            let mut kept: Ring = Vec::with_capacity(ring.len());
            for &q in &ring {
                while kept.len() >= 2 && spike(kept[kept.len() - 2], kept[kept.len() - 1], q) {
                    kept.pop();
                }
                if kept.last() != Some(&q) {
                    kept.push(q);
                }
            }
            while kept.len() > 1 && kept.first() == kept.last() {
                kept.pop();
            }
            // Round the join: the last points against the first.
            let mut start = 0;
            loop {
                let n = kept.len() - start;
                if n < 3 {
                    return None;
                }
                let last = kept.len() - 1;
                if spike(kept[last - 1], kept[last], kept[start]) {
                    kept.pop();
                } else if spike(kept[last], kept[start], kept[start + 1]) {
                    start += 1;
                } else {
                    break;
                }
            }
            let ring: Ring = kept.split_off(start);
            let o = ring[0];
            let at = |p: Point| {
                (
                    f64::from(p[0]) - f64::from(o[0]),
                    f64::from(p[1]) - f64::from(o[1]),
                )
            };
            let (mut twice, mut around) = (0.0f64, 0.0f64);
            for i in 0..ring.len() {
                let (p, q) = (at(ring[i]), at(ring[(i + 1) % ring.len()]));
                twice += p.0 * q.1 - q.0 * p.1;
                around += (q.0 - p.0).hypot(q.1 - p.1);
            }
            // Area against perimeter is half the thickness of a long thin
            // ring.
            (twice.abs() / 2.0 >= thinnest / 2.0 * around).then_some(ring)
        })
        .collect()
}

/// Whether `result` is `a` and `b` combined by `op`, at points on a grid
/// across them that lie clear of every edge (even-odd). A trace that
/// went wrong — rings judged inside out where one touches another — is
/// caught here, for the caller to answer some other way.
pub fn agrees(a: &[Ring], b: &[Ring], result: &[Ring], op: BoolOp) -> bool {
    agrees_clear(a, b, result, op, 0.75)
}

/// The longer side of the box round some rings.
fn reach_of(rings: &[Ring]) -> f32 {
    let (mut lo, mut hi) = ([f32::MAX; 2], [f32::MIN; 2]);
    for p in rings.iter().flatten() {
        for k in 0..2 {
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
    }
    (hi[0] - lo[0]).max(hi[1] - lo[1]).max(0.0)
}

/// [`agrees`] at points `clear` of every edge.
fn agrees_clear(a: &[Ring], b: &[Ring], result: &[Ring], op: BoolOp, clear: f32) -> bool {
    const SAMPLES: usize = 32;
    let points = a.iter().chain(b).flatten();
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for p in points {
        x0 = x0.min(p[0]);
        y0 = y0.min(p[1]);
        x1 = x1.max(p[0]);
        y1 = y1.max(p[1]);
    }
    if !(x0 < x1 && y0 < y1) {
        return true;
    }
    // A grid across them all, and one across each ring's own box: a
    // trace gone wrong round a small ellipse on a large page — the box of
    // an inside-out region being the page — fell between the points of
    // the first alone. Within a budget, for outlines of a great many
    // corners (a wand's), whose every point costs a pass over them all.
    let mut boxes = vec![[x0, y0, x1, y1]];
    let edges: usize = a
        .iter()
        .chain(b)
        .chain(result)
        .map(|r| r.len())
        .sum::<usize>()
        .max(1);
    let budget = (40_000_000 / edges).max(SAMPLES * SAMPLES);
    let mut spent = SAMPLES * SAMPLES;
    const RING: usize = 12;
    for ring in a.iter().chain(b) {
        if spent + RING * RING > budget {
            break;
        }
        let (mut rx0, mut ry0, mut rx1, mut ry1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for p in ring {
            rx0 = rx0.min(p[0]);
            ry0 = ry0.min(p[1]);
            rx1 = rx1.max(p[0]);
            ry1 = ry1.max(p[1]);
        }
        if rx0 < rx1 && ry0 < ry1 {
            boxes.push([rx0, ry0, rx1, ry1]);
            spent += RING * RING;
        }
    }
    boxes.into_iter().enumerate().all(|(k, box_)| {
        let n = if k == 0 { SAMPLES } else { RING };
        let [in_a, in_b, in_r] = [a, b, result].map(|rings| Looked::at(rings, box_, n, clear));
        (0..n * n).all(|at| {
            // Too near an edge to say.
            if in_a.near[at] || in_b.near[at] || in_r.near[at] {
                return true;
            }
            let (in_a, in_b) = (in_a.odd[at], in_b.odd[at]);
            let want = match op {
                BoolOp::Union => in_a || in_b,
                BoolOp::Intersect => in_a && in_b,
                BoolOp::Subtract => in_a && !in_b,
                BoolOp::Exclude => in_a != in_b,
            };
            want == in_r.odd[at]
        })
    })
}

/// Some rings looked at on a grid of `n` by `n` points across a box: which
/// points are inside (even-odd), and which within `clear` of an edge.
///
/// An edge at a time over the points it can have a say in, rather than a
/// point at a time over every edge: a hundred discs united, each step of
/// it looked at so, held the page for half a minute.
struct Looked {
    odd: Vec<bool>,
    near: Vec<bool>,
}

impl Looked {
    fn at(rings: &[Ring], [x0, y0, x1, y1]: [f32; 4], n: usize, clear: f32) -> Looked {
        let xs: Vec<f32> = (0..n)
            .map(|i| x0 + (i as f32 + 0.5) / n as f32 * (x1 - x0))
            .collect();
        let ys: Vec<f32> = (0..n)
            .map(|j| y0 + (j as f32 + 0.5) / n as f32 * (y1 - y0))
            .collect();
        // The points of a row or a column from `lo` to `hi`.
        let among = |all: &[f32], lo: f32, hi: f32| {
            all.partition_point(|v| *v < lo)..all.partition_point(|v| *v <= hi)
        };
        // Turned over from a point to the start of its row: added up along
        // the row once every edge has been by.
        let mut turns = vec![false; n * (n + 1)];
        let mut near = vec![false; n * n];
        for ring in rings {
            for (i, &s) in ring.iter().enumerate() {
                let e = ring[(i + 1) % ring.len()];
                let (dx, dy) = (e[0] - s[0], e[1] - s[1]);
                let (lo, hi) = (s[1].min(e[1]), s[1].max(e[1]));
                for j in among(&ys, lo, hi) {
                    if (s[1] > ys[j]) != (e[1] > ys[j]) {
                        let x = s[0] + (ys[j] - s[1]) / dy * dx;
                        turns[j * (n + 1) + xs.partition_point(|v| *v < x)] ^= true;
                    }
                }
                let len2 = dx * dx + dy * dy;
                let columns = among(&xs, s[0].min(e[0]) - clear, s[0].max(e[0]) + clear);
                if columns.is_empty() {
                    continue;
                }
                for j in among(&ys, lo - clear, hi + clear) {
                    for i in columns.clone() {
                        let p = [xs[i], ys[j]];
                        let t = if len2 > 0.0 {
                            (((p[0] - s[0]) * dx + (p[1] - s[1]) * dy) / len2).clamp(0.0, 1.0)
                        } else {
                            0.0
                        };
                        let (cx, cy) = (s[0] + t * dx - p[0], s[1] + t * dy - p[1]);
                        near[j * n + i] |= cx * cx + cy * cy <= clear * clear;
                    }
                }
            }
        }
        let mut odd = vec![false; n * n];
        for j in 0..n {
            let mut inside = false;
            for i in (0..n).rev() {
                inside ^= turns[j * (n + 1) + i + 1];
                odd[j * n + i] = inside;
            }
        }
        Looked { odd, near }
    }
}

/// Combine two sets of rings. Returns the result as rings, or `None` when
/// the outlines are degenerate enough that no closed result can be traced —
/// shapes that only touch, or share an edge exactly.
pub fn combine(a: &[Ring], b: &[Ring], op: BoolOp) -> Option<Vec<Ring>> {
    combine_traced(a, b, op, false)
}

/// [`combine`], with `a` known not to cross itself when `a_traced`.
fn combine_traced(a: &[Ring], b: &[Ring], op: BoolOp, a_traced: bool) -> Option<Vec<Ring>> {
    if a.is_empty() || b.is_empty() {
        return None;
    }
    if op == BoolOp::Exclude {
        // Exclude is the one operation whose answer is not a selection of
        // edges: it is everything either shape covers minus everything
        // both do, which even-odd already means. So keep both outlines
        // whole, and do none of the work below.
        let mut rings: Vec<Ring> = a.to_vec();
        rings.extend(b.iter().cloned());
        return Some(rings);
    }
    // An outline that crosses itself — a star drawn in five clicks, a
    // bow tie, rings of one path running across each other — has edges
    // that cross with nothing of the other shape there to split them,
    // and the pieces could not be chained: refused as edges that
    // overlapped exactly. Said first as the rings it draws, which cross
    // nothing.
    let said_a = if a_traced { None } else { uncrossed(a) };
    let said_b = uncrossed(b);
    let either = said_a.is_some() || said_b.is_some();
    let first = combine_as_given(
        &said_a.unwrap_or_else(|| a.to_vec()),
        &said_b.unwrap_or_else(|| b.to_vec()),
        op,
    );
    // Said again, the rings can meet at a point where the outline crossed
    // itself, and two pieces leaving one point can be chained the wrong
    // way round; then the outline as it was drawn is asked instead, which
    // answers many shapes that cross themselves on its own.
    if first.is_none() && either {
        return combine_as_given(a, b, op);
    }
    first
}

fn combine_as_given(a: &[Ring], b: &[Ring], op: BoolOp) -> Option<Vec<Ring>> {
    let (a, b) = (oriented(a), oriented(b));
    let fragments = fragments(&a, &b, op);
    if fragments.is_empty() {
        return None;
    }
    chain(fragments)
}

/// A point a hair inside a ring, by the middle of its longest edge: where
/// to ask whether the ring lies in another. Its first point can be one
/// the two share — the crossing both lobes of a bow tie meet at, the
/// corner two holes touch at — and asked there the answer was a toss.
pub fn point_inside(ring: &[Point]) -> Option<Point> {
    let n = ring.len();
    if n < 3 {
        return ring.first().copied();
    }
    let long = |i: usize| {
        let (p, q) = (ring[i], ring[(i + 1) % n]);
        (q[0] - p[0]).hypot(q[1] - p[1])
    };
    let i = (0..n).max_by(|&i, &j| long(i).total_cmp(&long(j)))?;
    let len = long(i);
    if len.is_nan() || len <= 0.0 {
        return ring.first().copied();
    }
    // From the ring's own corner, so the sums keep their digits.
    let o = ring[0];
    let area2: f32 = (0..n)
        .map(|i| {
            let (p, q) = (ring[i], ring[(i + 1) % n]);
            (p[0] - o[0]) * (q[1] - o[1]) - (q[0] - o[0]) * (p[1] - o[1])
        })
        .sum();
    let (p, q) = (ring[i], ring[(i + 1) % n]);
    let m = [(p[0] + q[0]) / 2.0, (p[1] + q[1]) / 2.0];
    // Far enough to be off the edge at these coordinates, and no more.
    let step = (len * 0.01)
        .min(0.01)
        .max(m[0].abs().max(m[1].abs()) * 1e-6)
        * area2.signum();
    Some([
        m[0] - (q[1] - p[1]) / len * step,
        m[1] + (q[0] - p[0]) / len * step,
    ])
}

/// The rings turned so that what they cover is on the same side of
/// every one of them: an outline the way a rectangle's runs, a hole in
/// it the other way, and an island in the hole the first way again —
/// by how many of the others each sits inside.
///
/// The fragments are chained in the direction their rings run, so two
/// shapes wound opposite ways gave pieces that met head to head and
/// never closed: a pen shape drawn anticlockwise could not be combined
/// with a rectangle, and the complaint was that their edges overlapped
/// exactly. Which way a hand went round is no part of what a shape
/// covers.
fn oriented(rings: &[Ring]) -> Vec<Ring> {
    let area2 = |ring: &Ring| {
        let n = ring.len();
        (0..n)
            .map(|i| {
                let (p, q) = (ring[i], ring[(i + 1) % n]);
                p[0] * q[1] - q[0] * p[1]
            })
            .sum::<f32>()
    };
    // Each ring's box, so a ring is asked whether it holds a point only
    // when its box does: asked of every other in full, a plate with a
    // grille of nine hundred holes took most of a minute to combine.
    let boxes: Vec<[f32; 4]> = rings
        .iter()
        .map(|r| {
            r.iter()
                .fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |b, p| {
                    [
                        b[0].min(p[0]),
                        b[1].min(p[1]),
                        b[2].max(p[0]),
                        b[3].max(p[1]),
                    ]
                })
        })
        .collect();
    rings
        .iter()
        .enumerate()
        .map(|(i, ring)| {
            let Some(first) = point_inside(ring) else {
                return ring.clone();
            };
            let depth = rings
                .iter()
                .enumerate()
                .filter(|(j, other)| {
                    let b = boxes[*j];
                    *j != i
                        && first[0] >= b[0]
                        && first[0] <= b[2]
                        && first[1] >= b[1]
                        && first[1] <= b[3]
                        && covers(std::slice::from_ref(*other), first)
                })
                .count();
            let want = depth % 2 == 0;
            let mut ring = ring.clone();
            if (area2(&ring) > 0.0) != want {
                ring.reverse();
            }
            ring
        })
        .collect()
}

/// The pieces of both outlines that bound what `op` answers, before they
/// are chained into rings.
fn fragments(a: &[Ring], b: &[Ring], op: BoolOp) -> Vec<(Point, Point)> {
    // Which side of the other shape each operand contributes, and whether
    // that contribution runs backwards. Reversing is what turns the inside
    // of the subtracted shape into the wall of the hole it leaves.
    let (keep_a_inside, keep_b_inside, flip_b) = match op {
        BoolOp::Union => (false, false, false),
        BoolOp::Intersect => (true, true, false),
        BoolOp::Subtract => (false, true, true),
        // Never asked: `combine` answers it without pieces. Taken as a
        // union here, which has the same pieces and is empty only when
        // both are.
        BoolOp::Exclude => (false, false, false),
    };
    let mut fragments = Vec::new();
    let mid = |f: &(Point, Point)| [(f.0[0] + f.1[0]) / 2.0, (f.0[1] + f.1[1]) / 2.0];
    for f in split_ring_all(a, b) {
        if covers(b, mid(&f)) == keep_a_inside {
            fragments.push(f);
        }
    }
    for f in split_ring_all(b, a) {
        if covers(a, mid(&f)) == keep_b_inside {
            fragments.push(if flip_b { (f.1, f.0) } else { f });
        }
    }
    fragments
}

/// Whether `op` on these outlines comes to nothing at all: an
/// intersection of two that do not meet, a subtraction of something
/// that covers the whole of the first.
///
/// [`combine`] gives `None` for an empty answer as well as for one it
/// cannot trace, and the two mean opposite things — nothing is there, or
/// what is there is not known — which [`combine_or_nudge`] tells apart by
/// asking this.
fn leaves_nothing(a: &[Ring], b: &[Ring], op: BoolOp) -> bool {
    match op {
        BoolOp::Union | BoolOp::Exclude => a.is_empty() && b.is_empty(),
        BoolOp::Intersect => a.is_empty() || b.is_empty() || fragments(a, b, op).is_empty(),
        BoolOp::Subtract => a.is_empty() || (!b.is_empty() && fragments(a, b, op).is_empty()),
    }
}

/// Rings filled by the nonzero rule, said as rings the even-odd rule
/// fills the same — or `None` where the two rules already agree, or
/// where the answer cannot be traced.
///
/// The rules part company only where the outline winds round a point
/// twice or more: a star's middle, a loop of a path crossing itself, an
/// outline inside another wound the same way. Nonzero fills there and
/// even-odd leaves a hole. So the outline is cut wherever it crosses
/// itself, and each piece asked which of its two sides is filled: a
/// piece with the filled region on one side is part of the region's
/// edge, kept and turned so the region is on its left; a piece with it
/// on both is inside the region and goes. What is kept chains into the
/// region's own edge, which says the same thing under either rule. Where
/// no piece has the region on both sides there is nothing a hole could
/// have appeared in, and the rings are left as they are.
pub fn nonzero_as_even_odd(rings: &[Ring]) -> Option<Vec<Ring>> {
    nonzero_as_even_odd_or(rings, &|_| None)
}

/// [`nonzero_as_even_odd`], asking `fallback` of each cluster of rings
/// whose edge could not be traced. Asked of the whole path instead, one
/// ring far off wound the other way spoilt it for every cluster.
pub fn nonzero_as_even_odd_or(
    rings: &[Ring],
    fallback: &dyn Fn(&[Ring]) -> Option<Vec<Ring>>,
) -> Option<Vec<Ring>> {
    // Rings whose boxes do not meet cannot wind round each other's
    // points, so each cluster of rings that do is worked out alone. The
    // work inside one grows as the square of its points: a line of text
    // was one path of every glyph, and two hundred letters took seven
    // seconds where each letter alone takes nothing.
    let boxes: Vec<[f32; 4]> = rings
        .iter()
        .map(|r| {
            r.iter()
                .fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |b, p| {
                    [
                        b[0].min(p[0]),
                        b[1].min(p[1]),
                        b[2].max(p[0]),
                        b[3].max(p[1]),
                    ]
                })
        })
        .collect();
    let mut owner: Vec<usize> = (0..rings.len()).collect();
    fn root(owner: &mut [usize], mut i: usize) -> usize {
        while owner[i] != i {
            owner[i] = owner[owner[i]];
            i = owner[i];
        }
        i
    }
    // Swept across by the boxes' left edges, each box asked only of
    // those that start before it ends: every pair asked was forty
    // thousand squares' worth of seconds.
    let mut order: Vec<usize> = (0..rings.len()).collect();
    order.sort_by(|&i, &j| boxes[i][0].total_cmp(&boxes[j][0]));
    for (k, &i) in order.iter().enumerate() {
        let a = boxes[i];
        for &j in &order[k + 1..] {
            let b = boxes[j];
            if b[0] > a[2] {
                break;
            }
            if a[1] <= b[3] && b[1] <= a[3] {
                let (ri, rj) = (root(&mut owner, i), root(&mut owner, j));
                owner[ri] = rj;
            }
        }
    }
    let mut clusters: std::collections::BTreeMap<usize, Vec<Ring>> = Default::default();
    for (i, ring) in rings.iter().enumerate() {
        clusters
            .entry(root(&mut owner, i))
            .or_default()
            .push(ring.clone());
    }
    let said = |cluster: &[Ring]| match cluster_as_even_odd(cluster) {
        Said::Agree => None,
        Said::As(rings) => Some(rings),
        Said::Untraced => fallback(cluster),
    };
    if clusters.len() == 1 {
        return said(rings);
    }
    let mut changed = false;
    let mut out = Vec::with_capacity(rings.len());
    for cluster in clusters.into_values() {
        match said(&cluster) {
            Some(said) => {
                changed = true;
                out.extend(said);
            }
            None => out.extend(cluster),
        }
    }
    changed.then_some(out)
}

/// The most points one cluster of rings is worked out for. Past it the
/// rings are left as they are — read even-odd, which differs only where
/// an outline winds round a point twice — rather than the page hanging
/// on a drawing made to. With the edges filed by height (`Bands`) a
/// path of fifty thousand points is a fraction of a second; asked of
/// every edge, it was a minute, and 4000 was the most there was time for.
const NONZERO_MOST: usize = 200_000;

/// The most edges one cluster's bands may hold between them, counting an
/// edge once for each band it spans, and the most pairs of edges sharing
/// a band they may ask about. A starburst's or a string-art figure's
/// edges each reach across most of the drawing, so they are in most of
/// the bands, and every pair meets: twenty thousand of them froze the
/// page for a minute. Past either the rings are left as they are, as
/// they are past `NONZERO_MOST`.
const NONZERO_FILED_MOST: usize = 4_000_000;
const NONZERO_PAIRS_MOST: u64 = 40_000_000;
/// The most edges the work may look at in all, crossing tests and
/// windings together, counted as it goes: a star of eleven hundred
/// points, just inside the pairs above, has every edge crossing every
/// other, and cutting and asking each of its six hundred thousand pieces
/// took ten seconds. Thirty million was too few: a star of 251 points
/// that a tenth of a second works out came in with a hole. At this, the
/// work given up on costs about half a second natively.
const NONZERO_WORK_MOST: u64 = 150_000_000;

/// A cluster's edges filed by the band of heights each spans, so that
/// where an edge crosses others, and how many times the outline winds
/// round a point, ask only the edges at that height rather than all of
/// them — which made both grow as the square of the points.
struct Bands {
    edges: Vec<(Point, Point)>,
    y0: f32,
    step: f32,
    rows: Vec<Vec<u32>>,
    /// Edges looked at so far (`NONZERO_WORK_MOST`).
    work: std::cell::Cell<u64>,
}

impl Bands {
    /// `None` where the bands would hold, or ask, more than is worth it.
    fn of(rings: &[Ring]) -> Option<Bands> {
        let edges: Vec<(Point, Point)> = rings
            .iter()
            .flat_map(|r| (0..r.len()).map(move |i| (r[i], r[(i + 1) % r.len()])))
            .collect();
        let (y0, y1) = edges.iter().fold((f32::MAX, f32::MIN), |(lo, hi), (a, b)| {
            (lo.min(a[1]).min(b[1]), hi.max(a[1]).max(b[1]))
        });
        let n = ((edges.len() as f32).sqrt() * 2.0).clamp(1.0, 4096.0) as usize;
        let step = ((y1 - y0) / n as f32).max(1e-6);
        let mut bands = Bands {
            edges,
            y0,
            step,
            rows: vec![Vec::new(); n],
            work: std::cell::Cell::new(0),
        };
        let filed: usize = bands
            .edges
            .iter()
            .map(|(a, b)| bands.row(a[1].max(b[1])) - bands.row(a[1].min(b[1])) + 1)
            .sum();
        if filed > NONZERO_FILED_MOST {
            return None;
        }
        for (e, (a, b)) in bands.edges.iter().enumerate() {
            let (r0, r1) = (bands.row(a[1].min(b[1])), bands.row(a[1].max(b[1])));
            for r in r0..=r1 {
                bands.rows[r].push(e as u32);
            }
        }
        let pairs: u64 = bands.rows.iter().map(|r| (r.len() as u64).pow(2)).sum();
        (pairs <= NONZERO_PAIRS_MOST).then_some(bands)
    }

    fn row(&self, y: f32) -> usize {
        let r = ((y - self.y0) / self.step).floor();
        if r.is_finite() && r > 0.0 {
            (r as usize).min(self.rows.len() - 1)
        } else {
            0
        }
    }

    /// Every edge cut wherever another crosses it, in the order the
    /// edges run — what `split_ring_all(rings, rings)` answers.
    /// `None` past `NONZERO_WORK_MOST`.
    fn split(&self) -> Option<Vec<(Point, Point)>> {
        let mut out = Vec::new();
        let mut asked = vec![u32::MAX; self.edges.len()];
        for (e, &(a0, a1)) in self.edges.iter().enumerate() {
            let mut cuts: Vec<f32> = vec![0.0, 1.0];
            let (r0, r1) = (self.row(a0[1].min(a1[1])), self.row(a0[1].max(a1[1])));
            if !self.spend((r0..=r1).map(|r| self.rows[r].len() as u64).sum()) {
                return None;
            }
            for r in r0..=r1 {
                for &o in &self.rows[r] {
                    if asked[o as usize] == e as u32 {
                        continue;
                    }
                    asked[o as usize] = e as u32;
                    let (b0, b1) = self.edges[o as usize];
                    if let Some((t, _)) = crossing(a0, a1, b0, b1) {
                        cuts.push(t);
                    }
                }
            }
            cuts.sort_by(|x, y| x.partial_cmp(y).unwrap_or(std::cmp::Ordering::Equal));
            let at = |t: f32| [a0[0] + (a1[0] - a0[0]) * t, a0[1] + (a1[1] - a0[1]) * t];
            for w in cuts.windows(2) {
                if w[1] - w[0] < 1e-6 {
                    continue;
                }
                out.push((at(w[0]), at(w[1])));
            }
        }
        Some(out)
    }

    /// Count `edges` more looked at; false once past the most.
    fn spend(&self, edges: u64) -> bool {
        let spent = self.work.get() + edges;
        self.work.set(spent);
        spent <= NONZERO_WORK_MOST
    }

    /// How many times the outline winds round `p`, as `winding` counts
    /// it, from the edges at its height alone.
    /// Whether the outline crosses a ray to the right of `p` an odd
    /// number of times: [`covers`], asking only the edges at its height.
    fn parity(&self, p: Point) -> bool {
        let row = &self.rows[self.row(p[1])];
        self.spend(row.len() as u64);
        let mut inside = false;
        for &e in row {
            let (a, b) = self.edges[e as usize];
            if (a[1] > p[1]) != (b[1] > p[1]) {
                let t = (p[1] - a[1]) / (b[1] - a[1]);
                if p[0] < a[0] + t * (b[0] - a[0]) {
                    inside = !inside;
                }
            }
        }
        inside
    }

    fn winding(&self, p: Point) -> i32 {
        let mut w = 0;
        let row = &self.rows[self.row(p[1])];
        self.spend(row.len() as u64);
        for &e in row {
            let (a, b) = self.edges[e as usize];
            let side = (b[0] - a[0]) * (p[1] - a[1]) - (p[0] - a[0]) * (b[1] - a[1]);
            if a[1] <= p[1] && b[1] > p[1] && side > 0.0 {
                w += 1;
            } else if b[1] <= p[1] && a[1] > p[1] && side < 0.0 {
                w -= 1;
            }
        }
        w
    }
}

/// What one cluster of rings comes to under the nonzero rule.
enum Said {
    /// The rules agree: the rings are their own answer.
    Agree,
    /// The rings the even-odd rule fills as the nonzero rule did.
    As(Vec<Ring>),
    /// They may not agree, and the answer could not be traced: past the
    /// work worth doing, or edges lying along one another that would not
    /// chain back into rings.
    Untraced,
}

fn cluster_as_even_odd(rings: &[Ring]) -> Said {
    if rings.iter().map(Vec::len).sum::<usize>() > NONZERO_MOST {
        return Said::Untraced;
    }
    const SIDE: f32 = 1e-3;
    let Some(bands) = Bands::of(rings) else {
        return Said::Untraced;
    };
    let Some(pieces) = bands.split() else {
        return Said::Untraced;
    };
    let mut keep = Vec::new();
    let mut inside_twice = false;
    for (a, b) in pieces {
        if bands.work.get() > NONZERO_WORK_MOST {
            return Said::Untraced;
        }
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let len = (dx * dx + dy * dy).sqrt();
        if len <= 0.0 {
            continue;
        }
        let mid = [(a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0];
        let normal = [-dy / len * SIDE, dx / len * SIDE];
        let left = bands.winding([mid[0] + normal[0], mid[1] + normal[1]]) != 0;
        let right = bands.winding([mid[0] - normal[0], mid[1] - normal[1]]) != 0;
        match (left, right) {
            (true, false) => keep.push((a, b)),
            (false, true) => keep.push((b, a)),
            (true, true) => inside_twice = true,
            (false, false) => {}
        }
    }
    // An edge the outline runs twice the same way — a subpath given
    // twice, as a clip path drawn by another program can be — is one
    // edge of the region, not two: kept twice, it chained into the same
    // ring twice, which even-odd reads as nothing at all. The rules part
    // company there too, with nothing inside twice to say so.
    let before = keep.len();
    let mut seen = std::collections::HashSet::new();
    keep.retain(|(a, b)| {
        seen.insert([
            a[0].to_bits(),
            a[1].to_bits(),
            b[0].to_bits(),
            b[1].to_bits(),
        ])
    });
    let doubled = keep.len() < before;
    if !(inside_twice || doubled) || keep.is_empty() {
        return Said::Agree;
    }
    match chain(keep) {
        Some(rings) => Said::As(rings),
        None => Said::Untraced,
    }
}

/// Rings that cross themselves or one another said again as the even-odd
/// region's own edges, which cross nothing: each piece between two
/// crossings kept where the region is on one side of it and not the
/// other, turned to run with the region on its left. `None` where
/// nothing crosses (they are their own answer) or the work is past what
/// is worth doing.
pub fn uncrossed(rings: &[Ring]) -> Option<Vec<Ring>> {
    if rings.iter().map(Vec::len).sum::<usize>() > NONZERO_MOST {
        return None;
    }
    const SIDE: f32 = 1e-3;
    let bands = Bands::of(rings)?;
    let pieces = bands.split()?;
    if pieces.len() <= bands.edges.len() {
        return None;
    }
    let mut keep = Vec::new();
    for (a, b) in pieces {
        if bands.work.get() > NONZERO_WORK_MOST {
            return None;
        }
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let len = (dx * dx + dy * dy).sqrt();
        if len <= 0.0 {
            continue;
        }
        let mid = [(a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0];
        let normal = [-dy / len * SIDE, dx / len * SIDE];
        let left = bands.parity([mid[0] + normal[0], mid[1] + normal[1]]);
        let right = bands.parity([mid[0] - normal[0], mid[1] - normal[1]]);
        match (left, right) {
            (true, false) => keep.push((a, b)),
            (false, true) => keep.push((b, a)),
            _ => {}
        }
    }
    if keep.is_empty() {
        return None;
    }
    // Where a crossing landed on a piece that runs straight on through
    // it, the point is no corner: kept, it was a corner more in every
    // answer built from these rings.
    let rings = chain(keep)?;
    Some(
        rings
            .into_iter()
            .map(|ring| {
                let n = ring.len();
                let straight = |i: usize| {
                    let (p, q, r) = (ring[(i + n - 1) % n], ring[i], ring[(i + 1) % n]);
                    let (u, v) = ([q[0] - p[0], q[1] - p[1]], [r[0] - q[0], r[1] - q[1]]);
                    let cross = u[0] * v[1] - u[1] * v[0];
                    let dot = u[0] * v[0] + u[1] * v[1];
                    dot > 0.0 && cross.abs() <= 1e-5 * u[0].hypot(u[1]) * v[0].hypot(v[1])
                };
                let kept: Ring = (0..n).filter(|&i| !straight(i)).map(|i| ring[i]).collect();
                if kept.len() >= 3 {
                    kept
                } else {
                    ring
                }
            })
            .collect(),
    )
}

/// Rings that cross one another said again as rings that do not, covering
/// what they cover even-odd: [`uncrossed`], and where that cannot trace
/// them — a corner of one lying on another's edge — one ring at a time,
/// nudged as shapes combined are. As they were where neither can.
pub fn told_apart(rings: &[Ring]) -> Vec<Ring> {
    if let Some(out) = uncrossed(rings) {
        return out;
    }
    let edges = rings.iter().map(Vec::len).sum::<usize>();
    let cross = |r: &Ring, q: &Ring| {
        (0..r.len()).any(|i| {
            (0..q.len())
                .any(|j| crossing(r[i], r[(i + 1) % r.len()], q[j], q[(j + 1) % q.len()]).is_some())
        })
    };
    // Running along one another is no crossing, and is as little an answer:
    // two boxes level with each other.
    let meets = |i: usize| {
        rings[..i].iter().any(|r| cross(r, &rings[i])) || share_an_edge(&rings[..i], &rings[i..=i])
    };
    if edges > 2000 || !(1..rings.len()).any(meets) {
        return rings.to_vec();
    }
    let mut out: Vec<Ring> = Vec::new();
    for ring in rings {
        let one = std::slice::from_ref(ring);
        if out.is_empty() {
            out = one.to_vec();
            continue;
        }
        // Either and not both.
        let apart = (|| {
            let either = combine_nudged(&out, one, BoolOp::Union, false)?;
            let both = combine_nudged(&out, one, BoolOp::Intersect, false)?;
            if both.is_empty() {
                return Some(either);
            }
            combine_nudged(&either, &both, BoolOp::Subtract, false)
        })();
        match apart {
            Some(apart) => out = apart,
            None => return rings.to_vec(),
        }
    }
    out
}

fn split_ring_all(rings: &[Ring], other: &[Ring]) -> Vec<(Point, Point)> {
    rings.iter().flat_map(|r| split_ring(r, other)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Looked at an edge at a time, a grid of points reads as it does a
    /// point at a time over every edge.
    #[test]
    fn a_grid_looked_at_by_edges_reads_as_by_points() {
        let mut x = 12345u32;
        let mut next = || {
            x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (x >> 16) as f32 / 65_536.0 * 200.0
        };
        for round in 0..60 {
            let rings: Vec<Ring> = (0..1 + round % 4)
                .map(|_| (0..3 + round % 9).map(|_| [next(), next()]).collect())
                .collect();
            let (box_, n, clear) = ([10.0, -5.0, 190.0, 210.0], 24, 0.1 * round as f32);
            let got = Looked::at(&rings, box_, n, clear);
            for (j, i) in (0..n * n).map(|k| (k / n, k % n)) {
                let p = [
                    box_[0] + (i as f32 + 0.5) / n as f32 * (box_[2] - box_[0]),
                    box_[1] + (j as f32 + 0.5) / n as f32 * (box_[3] - box_[1]),
                ];
                let (mut odd, mut most) = (false, f32::MAX);
                for ring in &rings {
                    for (k, s) in ring.iter().enumerate() {
                        let e = ring[(k + 1) % ring.len()];
                        odd ^= (s[1] > p[1]) != (e[1] > p[1])
                            && p[0] < s[0] + (p[1] - s[1]) / (e[1] - s[1]) * (e[0] - s[0]);
                        let (dx, dy) = (e[0] - s[0], e[1] - s[1]);
                        let t = (((p[0] - s[0]) * dx + (p[1] - s[1]) * dy) / (dx * dx + dy * dy))
                            .clamp(0.0, 1.0);
                        most = most.min((s[0] + t * dx - p[0]).hypot(s[1] + t * dy - p[1]));
                    }
                }
                assert_eq!(got.odd[j * n + i], odd, "{round}: inside at {p:?}");
                if (most - clear).abs() > 1e-3 {
                    assert_eq!(got.near[j * n + i], most < clear, "{round}: near at {p:?}");
                }
            }
        }
    }

    fn square(x: f32, y: f32, s: f32) -> Ring {
        vec![[x, y], [x + s, y], [x + s, y + s], [x, y + s]]
    }

    fn bar(x: f32, y: f32, w: f32, h: f32) -> Ring {
        vec![[x, y], [x + w, y], [x + w, y + h], [x, y + h]]
    }

    fn turned(ring: &Ring, degrees: f32) -> Ring {
        let (s, c) = degrees.to_radians().sin_cos();
        ring.iter()
            .map(|p| [c * p[0] - s * p[1], s * p[0] + c * p[1]])
            .collect()
    }

    /// Two boxes as wide as a page for print, sharing both side edges,
    /// combine as two small ones do.
    /// An answer is only one that is the two combined: a frame and a square
    /// from its hole's corner to its own came out as the whole frame, its
    /// hole filled; and a shape crossing itself was dropped from a union as
    /// a sliver, its two halves cancelling.
    #[test]
    fn an_answer_is_the_two_combined() {
        let frame = vec![square(0.0, 0.0, 100.0), square(20.0, 20.0, 60.0)];
        let cut = vec![square(20.0, 20.0, 80.0)];
        for (op, want) in [
            (BoolOp::Subtract, 3600.0),
            (BoolOp::Intersect, 2800.0),
            (BoolOp::Union, 10_000.0),
        ] {
            let got = combine_or_nudge(&frame, &cut, op).unwrap();
            assert!(agrees(&frame, &cut, &got, op), "{op:?}: {got:?}");
            let covers: f32 = (0..100 * 100)
                .filter(|i| {
                    let p = [(i % 100) as f32 + 0.5, (i / 100) as f32 + 0.5];
                    // Even-odd over every ring.
                    got.iter()
                        .flat_map(|r| (0..r.len()).map(move |i| (r[i], r[(i + 1) % r.len()])))
                        .filter(|(s, e)| {
                            (s[1] > p[1]) != (e[1] > p[1])
                                && p[0] < s[0] + (p[1] - s[1]) / (e[1] - s[1]) * (e[0] - s[0])
                        })
                        .count()
                        % 2
                        == 1
                })
                .count() as f32;
            assert!((covers - want).abs() < 2.0, "{op:?} covers {covers}");
        }
        let crossed = vec![vec![
            [120.0, 100.0],
            [60.0, 180.0],
            [100.0, 160.0],
            [100.0, 180.0],
            [100.0, 80.0],
            [120.0, 80.0],
        ]];
        let got = combine_or_nudge(&frame, &crossed, BoolOp::Union).unwrap();
        assert!(agrees(&frame, &crossed, &got, BoolOp::Union), "{got:?}");
    }

    #[test]
    fn long_shared_edges_combine() {
        for wide in [1_000.0, 2_480.0, 9_000.0] {
            let (page, band) = (bar(0.0, 0.0, wide, wide), bar(0.0, 700.0, wide, 90.0));
            let run =
                |op| combine_or_nudge(std::slice::from_ref(&page), std::slice::from_ref(&band), op);
            let left = run(BoolOp::Subtract).expect("taken away");
            assert_eq!(left.len(), 2, "{wide}: above and below");
            assert_eq!(run(BoolOp::Intersect).map(|r| r.len()), Some(1));
            assert_eq!(run(BoolOp::Union).map(|r| r.len()), Some(1));
        }
    }

    /// An L of two boxes is one outline, and a corner taken out of a box
    /// leaves one, whichever way round and however turned.
    #[test]
    fn an_l_and_a_cut_corner_are_one_outline() {
        let tall = bar(0.0, 0.0, 30.0, 120.0);
        let whole = bar(0.0, 0.0, 300.0, 300.0);
        for degrees in [0.0, 15.0, 45.0, 90.0, 180.0] {
            for y in [0.0, 60.0] {
                for x in [30.0, -150.0] {
                    let wide = bar(x, y, 150.0, 60.0);
                    let got = combine_or_nudge(
                        &[turned(&tall, degrees)],
                        &[turned(&wide, degrees)],
                        BoolOp::Union,
                    )
                    .unwrap();
                    assert_eq!(got.len(), 1, "L at {x},{y} turned {degrees}");
                }
            }
            for (x, y) in [(0.0, 0.0), (200.0, 0.0), (0.0, 200.0), (200.0, 200.0)] {
                let got = combine_or_nudge(
                    &[turned(&whole, degrees)],
                    &[turned(&bar(x, y, 100.0, 100.0), degrees)],
                    BoolOp::Subtract,
                )
                .unwrap();
                assert_eq!(got.len(), 1, "corner {x},{y} turned {degrees}");
            }
        }
    }

    /// A star drawn in five clicks combines a long way out as it does at
    /// the page's corner.
    #[test]
    fn a_star_far_from_the_corner_combines() {
        let star = |x: f32, k: usize| -> Ring {
            (0..5)
                .map(|i| {
                    let t = (i * 2) as f32 * 1.256_637 + k as f32 * 0.07;
                    [
                        x + 150.0 * t.cos() + k as f32 * 0.31,
                        200.0 + 150.0 * t.sin(),
                    ]
                })
                .collect()
        };
        for x in [200.0, 8_300.0, 20_000.0] {
            for k in 0..12 {
                let got = combine_or_nudge(
                    &[star(x, k)],
                    &[bar(x + 20.0, 120.0, 260.0, 90.0)],
                    BoolOp::Union,
                );
                assert!(got.is_some(), "at {x}, turned {k}");
            }
        }
    }

    /// How much the rings actually cover, measured the way the renderer
    /// reads them: even-odd, sampled on a fine grid. A signed or unsigned
    /// shoelace sum would not do — with even-odd rings, one inside another
    /// cancels rather than adds, and that cancelling is the answer.
    fn covered_area(rings: &[Ring]) -> f32 {
        const STEP: f32 = 0.25;
        let mut n = 0;
        let mut y = -5.0;
        while y < 30.0 {
            let mut x = -5.0;
            while x < 30.0 {
                if covers(rings, [x, y]) {
                    n += 1;
                }
                x += STEP;
            }
            y += STEP;
        }
        n as f32 * STEP * STEP
    }

    /// A letter drawn as two bars that overlap and share an edge (an L,
    /// a T) is filled where they overlap. Where the exact answer cannot
    /// be traced the fallback is asked; where the rules plainly agree it
    /// is not.
    #[test]
    fn bars_sharing_an_edge_are_asked_of_the_fallback_not_left_with_a_hole() {
        let rect =
            |x0: f32, y0: f32, x1: f32, y1: f32| vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1]];
        for rings in [
            vec![rect(0.0, 0.0, 4.0, 20.0), rect(0.0, 16.0, 16.0, 20.0)],
            vec![rect(0.0, 0.0, 20.0, 4.0), rect(8.0, 0.0, 12.0, 20.0)],
        ] {
            let asked = std::cell::Cell::new(false);
            let out = nonzero_as_even_odd_or(&rings, &|_| {
                asked.set(true);
                None
            });
            match out {
                Some(out) => {
                    let want = covered_area(&rings) + 16.0;
                    assert!((covered_area(&out) - want).abs() < 1.0, "{out:?}");
                }
                None => assert!(asked.get(), "left with a hole and nobody asked"),
            }
        }
        let asked = std::cell::Cell::new(false);
        let plain = nonzero_as_even_odd_or(&[square(0.0, 0.0, 5.0)], &|_| {
            asked.set(true);
            None
        });
        assert!(plain.is_none() && !asked.get());
    }

    /// A bar taken out of a square from edge to edge leaves two pieces,
    /// not one ring joined down a slit along the side; and the slit a
    /// frame's hole was left joined to the outside by goes too.
    #[test]
    fn a_slit_left_by_putting_an_answer_back_is_taken_out() {
        let rect =
            |x0: f32, y0: f32, x1: f32, y1: f32| vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1]];
        let out = combine_or_nudge(
            &[rect(0.0, 0.0, 24.0, 24.0)],
            &[rect(0.0, 9.0, 24.0, 15.0)],
            BoolOp::Subtract,
        )
        .unwrap();
        assert_eq!(out.len(), 2, "{out:?}");
        let want = 24.0 * 24.0 - 24.0 * 6.0;
        assert!((covered_area(&out) - want).abs() < 2.0, "{out:?}");
        // The ring a frame came back as: in along a slit and out again.
        let keyhole = vec![vec![
            [0.0, 0.0],
            [24.0, 0.0],
            [24.0, 24.0],
            [16.0, 24.0],
            [16.0, 8.0],
            [8.0, 8.0],
            [8.0, 16.0],
            [16.0, 16.0],
            [16.0, 24.0],
            [0.0, 24.0],
        ]];
        let parted = unslit(keyhole.clone());
        assert_eq!(parted.len(), 2, "{parted:?}");
        assert!((covered_area(&parted) - covered_area(&keyhole)).abs() < 1.0);
    }

    /// Which way an outline was drawn round says nothing about what it
    /// covers, so it changes nothing about what a boolean gives: every
    /// operation, with either shape wound either way — and with a hole
    /// wound the same way as its outline, as a file can have it — covers
    /// what it covers wound the usual way.
    #[test]
    fn a_shape_wound_the_other_way_combines_the_same() {
        let a = vec![square(0.0, 0.0, 20.0)];
        let b = square(10.0, 5.0, 14.0);
        let back = |r: &Ring| r.iter().rev().copied().collect::<Ring>();
        for op in [
            BoolOp::Union,
            BoolOp::Intersect,
            BoolOp::Subtract,
            BoolOp::Exclude,
        ] {
            let want = covered_area(&combine(&a, std::slice::from_ref(&b), op).unwrap());
            for (x, y) in [
                (a.clone(), vec![back(&b)]),
                (vec![back(&a[0])], vec![b.clone()]),
                (vec![back(&a[0])], vec![back(&b)]),
            ] {
                let got = combine(&x, &y, op).map(|r| covered_area(&r));
                assert_eq!(got, Some(want), "{op:?}");
            }
        }
        // A ring with a hole wound the same way as itself.
        let holed = vec![square(0.0, 0.0, 20.0), square(5.0, 5.0, 10.0)];
        let cut = combine(&holed, &[square(10.0, -2.0, 15.0)], BoolOp::Intersect).unwrap();
        // Ten by thirteen of the ring, less the five by eight of the hole.
        assert_eq!(covered_area(&cut), 10.0 * 13.0 - 5.0 * 8.0);
    }

    /// A star drawn in five clicks crosses itself, and so does a bow
    /// tie: combined with anything that reaches past a crossing they were
    /// refused as "edges that overlap exactly". Each operation now
    /// answers what even-odd says the shapes cover.
    #[test]
    fn a_shape_that_crosses_itself_combines() {
        let star: Ring = (0..5)
            .map(|k| {
                let t = std::f32::consts::PI * 2.0 * (k as f32 * 2.0) / 5.0;
                [10.0 + 8.0 * t.sin(), 10.0 - 8.0 * t.cos()]
            })
            .collect();
        let bow: Ring = vec![[2.0, 2.0], [18.0, 18.0], [18.0, 2.0], [2.0, 18.0]];
        // Not centred: a square whose corners sit on the bow tie's own
        // diagonals is a question of points meeting exactly, which is
        // another one.
        let middle = vec![vec![[6.0, 8.5], [12.0, 8.5], [12.0, 14.5], [6.0, 14.5]]];
        for shape in [star, bow] {
            let a = vec![shape];
            for op in [BoolOp::Union, BoolOp::Intersect, BoolOp::Subtract] {
                let got = combine_or_nudge(&a, &middle, op)
                    .unwrap_or_else(|| panic!("{op:?} is answered"));
                assert!(agrees(&a, &middle, &got, op), "{op:?}: {got:?}");
                let got = combine_or_nudge(&middle, &a, op)
                    .unwrap_or_else(|| panic!("{op:?} the other way is answered"));
                assert!(
                    agrees(&middle, &a, &got, op),
                    "{op:?} the other way: {got:?}"
                );
            }
        }
    }

    /// Shapes that cross themselves which the outline as drawn already
    /// answered keep being answered when the rings said again do not
    /// chain: found by a check of the change above, which refused them.
    #[test]
    fn a_crossing_shape_answered_as_drawn_is_still_answered() {
        let rect = |x: f32, y: f32, w: f32, h: f32| {
            vec![vec![[x, y], [x + w, y], [x + w, y + h], [x, y + h]]]
        };
        let pen: Ring = vec![
            [209.0, 196.0],
            [226.0, 194.0],
            [204.0, 177.0],
            [63.0, 186.0],
            [72.0, 181.0],
            [177.0, 55.0],
            [63.0, 197.0],
            [155.0, 69.0],
        ];
        let seven: Ring = vec![
            [194.0, 69.0],
            [118.0, 22.0],
            [187.0, 37.0],
            [209.0, 101.0],
            [129.0, 214.0],
            [104.0, 54.0],
            [196.0, 46.0],
        ];
        for (shape, cut) in [
            (vec![pen], rect(128.0, 154.0, 24.0, 88.0)),
            (vec![seven], rect(71.0, 62.0, 82.0, 43.0)),
        ] {
            for op in [BoolOp::Union, BoolOp::Intersect, BoolOp::Subtract] {
                let got = combine_or_nudge(&shape, &cut, op)
                    .unwrap_or_else(|| panic!("{op:?} is answered"));
                assert!(agrees(&shape, &cut, &got, op), "{op:?}");
            }
        }
    }

    /// Two ends a hair apart meet, even where they round to two cells.
    #[test]
    fn ends_within_a_weld_meet_across_a_cells_edge() {
        // Half a weld up rounds one way and a hair under it the other.
        let fragments = vec![
            ([0.0, 0.0], [1.0, 0.0005]),
            ([1.0, 0.000_499], [1.0, 1.0]),
            ([1.0, 1.0], [0.0, 0.0]),
        ];
        let rings = chain(fragments).expect("the three close");
        assert_eq!(rings.len(), 1);
        assert_eq!(rings[0].len(), 3, "{rings:?}");
    }

    /// What the nonzero rule fills, said for the even-odd rule: a star's
    /// middle stays filled, a loop crossing itself stays solid, and an
    /// outline whose rules already agree is left alone.
    #[test]
    fn a_winding_fill_is_said_as_an_even_odd_one() {
        // A pentagram: its middle is wound round twice.
        let star: Ring = (0..5)
            .map(|k| {
                let t = std::f32::consts::PI * 2.0 * (k as f32 * 2.0) / 5.0;
                [10.0 + 8.0 * t.sin(), 10.0 - 8.0 * t.cos()]
            })
            .collect();
        assert!(
            !covers(std::slice::from_ref(&star), [10.0, 10.0]),
            "even-odd leaves the middle out"
        );
        let out = nonzero_as_even_odd(std::slice::from_ref(&star)).expect("a correction");
        assert!(covers(&out, [10.0, 10.0]), "and now it is in");
        assert!(
            covers(&out, [10.0, 3.5]),
            "and a point of the star still is"
        );
        assert!(!covers(&out, [2.0, 18.0]), "and outside is out");
        // The same star drawn densely — each side cut into eight hundred
        // and twenty — is worked out the same: held to 4000 points, it
        // was left with a hole an SVG reader does not draw.
        let dense: Ring = (0..5)
            .flat_map(|k| {
                let (a, b) = (star[k], star[(k + 1) % 5]);
                (0..820).map(move |s| {
                    let t = s as f32 / 820.0;
                    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
                })
            })
            .collect();
        assert_eq!(dense.len(), 4100);
        let out = nonzero_as_even_odd(std::slice::from_ref(&dense)).expect("a correction");
        assert!(covers(&out, [10.0, 10.0]), "a dense star keeps its middle");
        assert!(!covers(&out, [2.0, 18.0]), "and outside is out");
        // A square with a hole wound the other way already agrees.
        let ring = square(0.0, 0.0, 10.0);
        let hole: Ring = square(3.0, 3.0, 4.0).into_iter().rev().collect();
        assert!(
            nonzero_as_even_odd(&[ring.clone(), hole]).is_none(),
            "a hole is a hole"
        );
        // The same square inside, wound the same way, is no hole at all.
        let out = nonzero_as_even_odd(&[ring, square(3.0, 3.0, 4.0)]).expect("a correction");
        assert!(covers(&out, [5.0, 5.0]), "wound twice is inside");
        assert!(
            nonzero_as_even_odd(&[square(0.0, 0.0, 5.0)]).is_none(),
            "nothing to do"
        );
    }

    /// A figure of long edges each reaching across most of it — string
    /// art, twenty thousand chords of a circle — is left as it is rather
    /// than worked out: every edge was filed in nearly every band and
    /// asked of nearly every other, and the page froze for minutes.
    #[test]
    fn a_figure_of_long_edges_is_left_rather_than_frozen_over() {
        let ring: Ring = (0..20_000)
            .map(|i| {
                let t = (i as f32 * 0.4321).rem_euclid(1.0) * std::f32::consts::TAU;
                [100.0 + 90.0 * t.cos(), 100.0 + 90.0 * t.sin()]
            })
            .collect();
        let started = std::time::Instant::now();
        assert!(nonzero_as_even_odd(std::slice::from_ref(&ring)).is_none());
        assert!(
            started.elapsed().as_secs_f32() < 5.0,
            "{:?}",
            started.elapsed()
        );
    }

    /// Taking away a box that shares an edge with a shape and covers all
    /// of it leaves nothing, not the sliver the nudge left along the
    /// shared edge; and a box sharing an edge that covers only part of it
    /// still leaves the rest.
    #[test]
    fn a_shape_and_its_exact_copy_combine() {
        // An ellipse laid over itself: every edge on an edge.
        let ring: Ring = (0..96)
            .map(|i| {
                let t = i as f32 / 96.0 * std::f32::consts::TAU;
                [200.0 + 100.0 * t.cos(), 150.0 + 60.0 * t.sin()]
            })
            .collect();
        let a = vec![ring];
        assert_eq!(combine_or_nudge(&a, &a, BoolOp::Union), Some(a.clone()));
        assert_eq!(combine_or_nudge(&a, &a, BoolOp::Intersect), Some(a.clone()));
        assert_eq!(combine_or_nudge(&a, &a, BoolOp::Subtract), Some(Vec::new()));
        assert_eq!(combine_or_nudge(&a, &a, BoolOp::Exclude), Some(Vec::new()));
    }

    #[test]
    fn a_nudge_leaves_no_sliver_of_its_own() {
        let a = vec![square(10.0, 10.0, 20.0)];
        let over = vec![square(5.0, 10.0, 40.0)];
        assert!(
            combine(&a, &over, BoolOp::Subtract).is_none(),
            "shared edge"
        );
        let left = combine_or_nudge(&a, &over, BoolOp::Subtract).expect("an answer");
        assert!(left.is_empty(), "and it is nothing: {left:?}");
        // Touching along an edge, or apart, they have nothing in common.
        for b in [
            square(30.0, 10.0, 20.0),
            square(-10.0, 10.0, 20.0),
            square(50.0, 50.0, 5.0),
        ] {
            let both = combine_or_nudge(&a, std::slice::from_ref(&b), BoolOp::Intersect);
            assert_eq!(both, Some(Vec::new()), "nothing in common with {b:?}");
        }
        let half = vec![vec![[10.0, 10.0], [20.0, 10.0], [20.0, 30.0], [10.0, 30.0]]];
        let rest = combine_or_nudge(&a, &half, BoolOp::Subtract).expect("an answer");
        assert!(
            (covered_area(&rest) - 200.0).abs() < 5.0,
            "the other half: {}",
            covered_area(&rest)
        );
    }

    /// An operation that comes to nothing says so, and one that comes to
    /// something does not.
    #[test]
    fn leaves_nothing_says_when_an_operation_comes_to_nothing() {
        use BoolOp::*;
        let a = vec![square(0.0, 0.0, 10.0)];
        let apart = vec![square(12.0, 0.0, 5.0)];
        let inside = vec![square(2.0, 2.0, 3.0)];
        let over = vec![square(-1.0, -1.0, 12.0)];
        assert!(
            leaves_nothing(&a, &apart, Intersect),
            "apart, nothing in common"
        );
        assert!(
            !leaves_nothing(&a, &inside, Intersect),
            "one inside the other"
        );
        assert!(!leaves_nothing(&inside, &a, Intersect), "either way round");
        assert!(
            !leaves_nothing(&a, &[square(5.0, 5.0, 10.0)], Intersect),
            "overlapping"
        );
        // A plus: neither has a corner inside the other, and they cross.
        let tall = vec![vec![[4.0, -2.0], [6.0, -2.0], [6.0, 12.0], [4.0, 12.0]]];
        let wide = vec![vec![[-2.0, 4.0], [12.0, 4.0], [12.0, 6.0], [-2.0, 6.0]]];
        assert!(!leaves_nothing(&tall, &wide, Intersect), "crossing");
        assert!(
            leaves_nothing(&a, &over, Subtract),
            "taken away by what covers it"
        );
        assert!(
            !leaves_nothing(&a, &inside, Subtract),
            "a hole is something left"
        );
        assert!(!leaves_nothing(&a, &apart, Subtract), "nothing taken");
        assert!(!leaves_nothing(&a, &apart, Union), "a union of something");
        assert!(
            combine(&a, &apart, Intersect).is_none() && combine(&a, &over, Subtract).is_none(),
            "and each is the None this tells apart from one that cannot be traced"
        );
    }

    #[test]
    fn overlapping_squares_combine_by_area() {
        // Two 10x10 squares overlapping in a 5x5 corner: the arithmetic of
        // the four operations is what the areas have to say.
        let a = vec![square(0.0, 0.0, 10.0)];
        let b = vec![square(5.0, 5.0, 10.0)];
        let got = |op| covered_area(&combine(&a, &b, op).expect("combines"));
        assert!(
            (got(BoolOp::Union) - 175.0).abs() < 0.5,
            "{}",
            got(BoolOp::Union)
        );
        assert!(
            (got(BoolOp::Intersect) - 25.0).abs() < 0.5,
            "{}",
            got(BoolOp::Intersect)
        );
        assert!(
            (got(BoolOp::Subtract) - 75.0).abs() < 0.5,
            "{}",
            got(BoolOp::Subtract)
        );
        assert!(
            (got(BoolOp::Exclude) - 150.0).abs() < 0.5,
            "{}",
            got(BoolOp::Exclude)
        );
    }

    /// Two corners a hundredth of a pixel apart are two corners.
    ///
    /// Fragments are chained back together by rounding each end onto a
    /// grid of [`WELD`] and matching the keys, which is what lets the
    /// intersection arithmetic land one shared corner at two very
    /// slightly different places and still be understood as one. How
    /// coarse that grid is decides which corners count as the same, and
    /// it had nothing watching it at all: a weld five thousand times
    /// looser passed every test in this crate.
    ///
    /// It resisted an obvious test for a good reason, worth stating so
    /// the next person does not repeat it. Welding only matches ends; the
    /// coordinates themselves are kept. So with two convex outlines there
    /// are two crossings, the pairing is unambiguous whatever the
    /// tolerance, and the answer comes out right however coarse the grid
    /// — a sliver three hundredths of a pixel wide survives a weld a
    /// hundred times too coarse. What it takes is an outline that crosses
    /// *itself*, so one small neighbourhood holds several fragment ends
    /// and the chain has a choice about which to join to which.
    ///
    /// This one is such a case, found by running four hundred random
    /// self-crossing pairs through all three operations at two
    /// tolerances and diffing the answers. At a weld ten times looser its
    /// intersection loses a piece — the area drops and a vertex with it —
    /// while the union and the difference keep their area and lose
    /// vertices, which is the chain taking a short cut across a corner it
    /// no longer believes in.
    #[test]
    fn a_self_crossing_outline_keeps_its_corners_apart() {
        // A six-point ring that crosses itself twice, and a quad laid
        // over it. The numbers are what they are: this is a found case,
        // and rounding them moves the crossings apart again.
        let a: Ring = vec![
            [16.147861, 14.831324],
            [9.027339, 17.533096],
            [8.482729, 11.186256],
            [15.499235, 14.831325],
            [8.658344, 18.172215],
            [7.9206634, 10.212734],
        ];
        let b: Ring = vec![
            [17.038256, 13.831324],
            [11.587209, 19.914165],
            [4.8880835, 13.831323],
            [11.587209, 8.517552],
        ];
        let got = combine(
            std::slice::from_ref(&a),
            std::slice::from_ref(&b),
            BoolOp::Intersect,
        )
        .expect("the two do overlap");
        let area = covered_area(&got);
        assert!(
            (area - 7.812).abs() < 0.03,
            "the overlap keeps the piece a coarse weld loses: {area}"
        );
        // And the shape of it, since an area can be right for the wrong
        // reasons: the chain found every corner it should have.
        // The ring's own crossing is a point of the answer now — the two
        // lobes meet there, and the outline that crossed itself is said
        // as two that touch — so it is there twice, and is the tenth.
        let mut corners: Vec<Point> = got.iter().flatten().copied().collect();
        corners.sort_by(|p, q| p[0].total_cmp(&q[0]).then(p[1].total_cmp(&q[1])));
        corners.dedup_by(|p, q| (p[0] - q[0]).abs() < 1e-4 && (p[1] - q[1]).abs() < 1e-4);
        assert_eq!(
            corners.len(),
            10,
            "nine corners, one of which a coarse weld eats, and the crossing"
        );
        // The other two operations lose vertices rather than area, which
        // is the same fault seen from the other side.
        let sub = combine(
            std::slice::from_ref(&a),
            std::slice::from_ref(&b),
            BoolOp::Subtract,
        )
        .expect("and differ");
        assert_eq!(sub.len(), 3, "the difference is three islands");
    }

    #[test]
    fn subtracting_an_enclosed_square_leaves_a_hole() {
        // Nothing crosses, so there is nothing to chain: the answer is both
        // outlines, which even-odd already reads as a shape with a hole.
        let a = vec![square(0.0, 0.0, 20.0)];
        let b = vec![square(5.0, 5.0, 5.0)];
        let out = combine(&a, &b, BoolOp::Subtract).expect("combines");
        assert_eq!(out.len(), 2, "the outline and the hole");
        assert!(
            (covered_area(&out) - 375.0).abs() < 2.0,
            "{}",
            covered_area(&out)
        );
        assert!(covers(&out, [1.0, 1.0]), "inside the shape");
        assert!(!covers(&out, [7.0, 7.0]), "and out again inside the hole");
    }

    #[test]
    fn disjoint_shapes_union_into_two_islands() {
        let a = vec![square(0.0, 0.0, 5.0)];
        let b = vec![square(20.0, 20.0, 5.0)];
        let out = combine(&a, &b, BoolOp::Union).expect("combines");
        assert!(covers(&out, [2.0, 2.0]) && covers(&out, [22.0, 22.0]));
        assert!(!covers(&out, [12.0, 12.0]), "and nothing between them");
        // Intersecting them covers nothing, which is not a shape.
        assert!(combine(&a, &b, BoolOp::Intersect).is_none());
    }

    /// Two outlines crossing, a corner of one on the other's edge, are
    /// told apart all the same.
    #[test]
    fn rings_crossing_at_a_corner_are_told_apart() {
        let a: Ring = vec![[0.0, 0.0], [93.0, 0.0], [93.0, 180.0], [0.0, 180.0]];
        let b: Ring = vec![[106.0, 189.0], [7.0, 180.0], [16.0, 81.0], [115.0, 90.0]];
        let rings = [a, b];
        assert!(uncrossed(&rings).is_none(), "the case this is for");
        let out = told_apart(&rings);
        for (i, r) in out.iter().enumerate() {
            for q in &out[i + 1..] {
                for k in 0..r.len() {
                    for l in 0..q.len() {
                        let (e, f) = ((r[k], r[(k + 1) % r.len()]), (q[l], q[(l + 1) % q.len()]));
                        assert!(crossing(e.0, e.1, f.0, f.1).is_none(), "{e:?} {f:?}");
                    }
                }
            }
        }
        for p in [[10.0, 10.0], [50.0, 130.0], [100.0, 130.0], [120.0, 10.0]] {
            assert_eq!(covers(&rings, p), covers(&out, p), "{p:?}");
        }
    }
}
