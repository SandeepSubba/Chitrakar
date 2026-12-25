//! A dense outline said again in few anchors: straight where it runs
//! straight, curves with handles where it bends, corners kept as corners.
//!
//! Outlines made here by tracing, combining or offsetting arrive as
//! hundreds of short straight steps, which draw well and edit badly —
//! nobody can reshape a curve held by two hundred anchors. This finds the
//! corners first (a turn sharper than [`CORNER_TURN`] at one point), then
//! fits each stretch between two corners with as few cubic Béziers as
//! stay within a distance of it: Schneider's method, from *Graphics Gems*
//! — a least-squares fit for the two handle lengths along tangents taken
//! from the ends, the points' parameters refined by Newton's method, and
//! a split at the worst point when that is not close enough. A stretch
//! that lies along its own chord is a straight segment, with no handles,
//! so a polygon comes back a polygon.

type P = [f32; 2];

/// How sharply an outline must turn at a single point to be a corner, as
/// the cosine of the turn: anything sharper than about fifty degrees.
const CORNER_TURN: f32 = 0.64;

/// The anchors and handles (`[in_x, in_y, out_x, out_y]` from each
/// anchor, as a path holds them) that follow `points` to within
/// `tolerance`. A closed outline's last point is not repeated.
pub fn fit_curves(points: &[P], closed: bool, tolerance: f32) -> (Vec<P>, Vec<[f32; 4]>) {
    fit_looking(points, &[], closed, tolerance, 0.0)
}

/// [`fit_curves`] with the way the outline goes at a point read off how it
/// lies as far as `look` either side, for points that are near an outline
/// and not on it: the steps of a picture's pixels go four ways and their
/// slopes a few more, and by its neighbours alone each point of a circle
/// went one of those, no curve through it fitted, and it was cut again and
/// again until its pieces were straight.
///
/// `sides` are the straight sides known to be among them, whose ends are
/// points of the outline: each is laid straight, and a bend beside one sets
/// off along it.
pub fn fit_looking(
    points: &[P],
    sides: &[[P; 2]],
    closed: bool,
    tolerance: f32,
    look: f32,
) -> (Vec<P>, Vec<[f32; 4]>) {
    let tolerance = if tolerance.is_finite() {
        tolerance.max(0.01)
    } else {
        0.5
    };
    // Steps of no length say nothing about direction.
    let mut pts: Vec<P> = Vec::with_capacity(points.len());
    for &p in points {
        if pts.last().is_none_or(|q| dist(*q, p) > 1e-4) {
            pts.push(p);
        }
    }
    if closed && pts.len() > 1 && dist(pts[0], *pts.last().unwrap()) <= 1e-4 {
        pts.pop();
    }
    if pts.len() < 3 {
        return (pts.clone(), Vec::new());
    }
    // A long straight step is said again as short ones along it, marked
    // as not the outline's own. The fit measures how far it strays at
    // the points it is given, and given only the corners of an octagon
    // it laid a circle through all eight and called that within a
    // twentieth of a pixel, bulging four pixels off every side.
    let (pts, own) = along_the_sides(&pts, closed, tolerance);
    let n = pts.len();
    // Where the outline turns sharply, it is cut: each stretch between
    // two cuts is fitted on its own and meets the next at a corner.
    let turn_at = |i: usize| -> bool {
        let (a, b, c) = (pts[(i + n - 1) % n], pts[i], pts[(i + 1) % n]);
        let (u, v) = (unit(sub(b, a)), unit(sub(c, b)));
        dot(u, v) < CORNER_TURN
    };
    let mut cuts: Vec<usize> = if closed {
        (0..n).filter(|&i| turn_at(i)).collect()
    } else {
        std::iter::once(0)
            .chain((1..n - 1).filter(|&i| turn_at(i)))
            .chain(std::iter::once(n - 1))
            .collect()
    };
    // The way it goes at each end of a straight side, which it is cut at.
    let mut along: std::collections::HashMap<usize, P> = Default::default();
    if !sides.is_empty() {
        let places: std::collections::HashMap<[u32; 2], usize> = pts
            .iter()
            .enumerate()
            .map(|(i, p)| (p.map(f32::to_bits), i))
            .collect();
        for [a, b] in sides {
            let (Some(i), Some(j)) = (
                places.get(&a.map(f32::to_bits)),
                places.get(&b.map(f32::to_bits)),
            ) else {
                continue;
            };
            for k in [*i, *j] {
                along.insert(k, unit(sub(*b, *a)));
                cuts.push(k);
            }
        }
        cuts.sort_unstable();
        cuts.dedup();
    }
    let pts = if look > 0.0 {
        evened(&pts, &cuts, closed, 0.85 * tolerance.clamp(0.7, 1.0))
    } else {
        pts
    };
    let mut segments: Vec<[P; 4]> = Vec::new();
    if closed && cuts.is_empty() {
        // Round and round with no corner: one stretch from a point back
        // to itself, its ends' tangent the same one.
        let mut ring = pts.clone();
        ring.push(pts[0]);
        let mut ring_own = own.clone();
        ring_own.push(own[0]);
        let ahead = pts[reached(&pts, 0, look, 1).min(n / 3).max(1)];
        let behind = {
            let back: Vec<P> = std::iter::once(pts[0])
                .chain(pts.iter().rev().copied())
                .collect();
            back[reached(&back, 0, look, 1).min(n / 3).max(1)]
        };
        let t = unit(sub(ahead, behind));
        fit_stretch(
            &ring,
            &ring_own,
            t,
            [-t[0], -t[1]],
            (tolerance, look),
            &mut segments,
        );
    } else {
        if closed {
            cuts.push(cuts[0] + n);
        }
        for w in cuts.windows(2) {
            let stretch: Vec<P> = (w[0]..=w[1]).map(|i| pts[i % n]).collect();
            let stretch_own: Vec<bool> = (w[0]..=w[1]).map(|i| own[i % n]).collect();
            let m = stretch.len();
            let near = if look > 0.0 { (m / 3).max(1) } else { 1 };
            let start = unit(sub(
                stretch[reached(&stretch, 0, look, 1).min(near)],
                stretch[0],
            ));
            let end = unit(sub(
                stretch[reached(&stretch, m - 1, look, -1).max(m - 1 - near.min(m - 1))],
                stretch[m - 1],
            ));
            // Out of a straight side, or into one, along it: where it is a
            // bend that meets it there and not a corner.
            let meets = |i: usize, way: P, sign: f32| match along.get(&(i % n)) {
                Some(d) if dot(way, *d) * sign > 0.7 => scale(*d, sign),
                _ => way,
            };
            let (start, end) = (meets(w[0], start, 1.0), meets(w[1], end, -1.0));
            let at = (tolerance, look);
            fit_stretch(&stretch, &stretch_own, start, end, at, &mut segments);
        }
    }
    // A drop, all of it one curve from its tip back to its tip, is said in
    // two: a path of one anchor is no outline, and draws nothing.
    if let (true, [only]) = (closed, segments.as_slice()) {
        let (first, second) = halved(*only);
        segments = vec![first, second];
    }
    // Each segment's start is an anchor; its handles are the offsets of
    // its two control points from the anchors either side.
    let count = segments.len();
    let mut anchors: Vec<P> = segments.iter().map(|s| s[0]).collect();
    let mut handles = vec![[0.0f32; 4]; count];
    for (i, s) in segments.iter().enumerate() {
        handles[i][2] = s[1][0] - s[0][0];
        handles[i][3] = s[1][1] - s[0][1];
        let j = i + 1;
        if j < count {
            handles[j][0] = s[2][0] - s[3][0];
            handles[j][1] = s[2][1] - s[3][1];
        } else if closed {
            handles[0][0] = s[2][0] - s[3][0];
            handles[0][1] = s[2][1] - s[3][1];
        }
    }
    if !closed {
        let last = segments[count - 1];
        anchors.push(last[3]);
        handles.push([last[2][0] - last[3][0], last[2][1] - last[3][1], 0.0, 0.0]);
    }
    // A polygon needs no handles at all.
    if handles.iter().all(|h| h.iter().all(|v| v.abs() <= 1e-6)) {
        handles.clear();
    }
    (anchors, handles)
}

/// The two halves of a cubic, which lie on it exactly.
fn halved([a, b, c, d]: [P; 4]) -> ([P; 4], [P; 4]) {
    let mid = |p: P, q: P| [(p[0] + q[0]) / 2.0, (p[1] + q[1]) / 2.0];
    let (ab, bc, cd) = (mid(a, b), mid(b, c), mid(c, d));
    let (abc, bcd) = (mid(ab, bc), mid(bc, cd));
    let on = mid(abc, bcd);
    ([a, ab, abc, on], [on, bcd, cd, d])
}

/// A curve an outline was drawn with, and the points it was flattened to,
/// evenly along it.
#[derive(Debug, Clone)]
pub struct Known {
    pub curve: [P; 4],
    pub points: Vec<P>,
}

/// How near a point of an answer is to the outline it was cut from: past
/// the nudge a combine gives, and the weld.
const ON_IT: f32 = 6e-3;

/// A closed outline cut from outlines whose curves are known, said in those
/// curves: what is whole of one is that one, what was cut is the part of it
/// left, and what lies on none is straight, or fitted where it is many
/// short steps. Fitted anew each time, every combine moved the whole shape
/// a little, a quarter of a pixel here and there and more with the next.
/// `None` where it cannot be said so.
pub fn along_known(ring: &[P], known: &[Known], tolerance: f32) -> Option<Fitted> {
    if known.is_empty() || ring.len() < 3 {
        return None;
    }
    let mut pts: Vec<P> = Vec::with_capacity(ring.len());
    for &p in ring {
        if pts.last().is_none_or(|q| dist(*q, p) > ON_IT) {
            pts.push(p);
        }
    }
    while pts.len() > 1 && dist(pts[0], pts[pts.len() - 1]) <= ON_IT {
        pts.pop();
    }
    let n = pts.len();
    if n < 3 {
        return None;
    }
    // Every step of every curve, by the squares of a grid its box is in.
    let steps = || {
        known
            .iter()
            .enumerate()
            .flat_map(|(c, k)| (1..k.points.len()).map(move |i| (c, i - 1)))
    };
    let longest = steps()
        .map(|(c, i)| dist(known[c].points[i], known[c].points[i + 1]))
        .fold(0.5f32, f32::max);
    if !longest.is_finite() {
        return None;
    }
    let cell = |v: f32| (v / longest).floor() as i64;
    let mut at: std::collections::HashMap<(i64, i64), Vec<(usize, usize)>> = Default::default();
    for (c, i) in steps() {
        let (a, b) = (known[c].points[i], known[c].points[i + 1]);
        for y in cell(a[1].min(b[1]) - ON_IT)..=cell(a[1].max(b[1]) + ON_IT) {
            for x in cell(a[0].min(b[0]) - ON_IT)..=cell(a[0].max(b[0]) + ON_IT) {
                at.entry((x, y)).or_default().push((c, i));
            }
        }
    }
    // Which curve each edge of the ring lies along, and from where on it to
    // where: a step of one, or a part of a step.
    type On = (usize, f32, f32);
    let on = |p: P, q: P, before: Option<On>| -> Option<On> {
        let mid = [(p[0] + q[0]) / 2.0, (p[1] + q[1]) / 2.0];
        let mut best: Option<(bool, f32, On)> = None;
        for &(c, i) in at.get(&(cell(mid[0]), cell(mid[1])))? {
            let (a, b) = (known[c].points[i], known[c].points[i + 1]);
            let (ab, len) = (sub(b, a), dist(a, b));
            if len <= 1e-6 {
                continue;
            }
            let along = |v: P| dot(sub(v, a), ab) / (len * len);
            let off = segment_distance(p, a, b).max(segment_distance(q, a, b));
            if off > ON_IT {
                continue;
            }
            let of = (known[c].points.len() - 1) as f32;
            let t = |v: P| (i as f32 + along(v).clamp(0.0, 1.0)) / of;
            let here = (c, t(p), t(q));
            // Going on along the one it was on, before a nearer other.
            let on_from =
                before.is_some_and(|(b, _, to)| b == c && (to - here.1).abs() * of < 0.05);
            if best.is_none_or(|(f, o, _)| (on_from, -off) > (f, -o)) {
                best = Some((on_from, off, here));
            }
        }
        best.map(|(_, _, here)| here)
    };
    let mut edges: Vec<Option<On>> = Vec::with_capacity(n);
    for i in 0..n {
        let before = edges.last().copied().flatten();
        edges.push(on(pts[i], pts[(i + 1) % n], before));
    }
    // One stretch as long as it stays on one curve, going one way.
    let goes_on = |a: Option<On>, b: Option<On>| match (a, b) {
        (None, None) => true,
        (Some((c, f, t)), Some((d, g, u))) => {
            let of = (known[c].points.len() - 1) as f32;
            c == d && (t - g).abs() * of < 0.05 && (t >= f) == (u >= g)
        }
        _ => false,
    };
    let start = (0..n).find(|&i| !goes_on(edges[(i + n - 1) % n], edges[i]))?;
    let mut segments: Vec<[P; 4]> = Vec::new();
    let mut i = 0;
    while i < n {
        let from = (start + i) % n;
        let mut m = 1;
        while i + m < n && goes_on(edges[(start + i + m - 1) % n], edges[(start + i + m) % n]) {
            m += 1;
        }
        let run: Vec<P> = (0..=m).map(|k| pts[(from + k) % n]).collect();
        i += m;
        let (a, b) = (run[0], run[m]);
        let Some((c, t0, _)) = edges[from] else {
            // Straight steps nobody drew a curve through: as they are, or
            // fitted where there are many.
            if m > 8 {
                let (anchors, handles) = fit_curves(&run, false, tolerance);
                let h = |k: usize| handles.get(k).copied().unwrap_or([0.0; 4]);
                for k in 1..anchors.len() {
                    let (p, q) = (anchors[k - 1], anchors[k]);
                    let (hp, hq) = (h(k - 1), h(k));
                    segments.push([p, add(p, [hp[2], hp[3]]), add(q, [hq[0], hq[1]]), q]);
                }
            } else {
                segments.extend(run.windows(2).map(|w| [w[0], w[0], w[1], w[1]]));
            }
            continue;
        };
        let t1 = edges[(from + m - 1) % n].map_or(t0, |e| e.2);
        // Where on the curve itself the two ends are: an arc is walked in
        // even turns, which are not even steps along its curve, and taken
        // for them the part left of one set out a little askew.
        let t0 = nearest_on(&known[c].curve, a, t0);
        let t1 = nearest_on(&known[c].curve, b, t1);
        let bez = part(&known[c].curve, t0, t1);
        let straight = segment_distance(bez[1], bez[0], bez[3])
            .max(segment_distance(bez[2], bez[0], bez[3]))
            <= ON_IT;
        // Between the ring's own points, which its neighbours share.
        let bez = if straight {
            [a, a, b, b]
        } else {
            [
                a,
                add(bez[1], sub(a, bez[0])),
                add(bez[2], sub(b, bez[3])),
                b,
            ]
        };
        // And no further from it than the steps are from the curve, which a
        // big arc's are by the most of a fit's tolerance already.
        let strays = (1..8).any(|k| {
            let p = at_t(&bez, k as f32 / 8.0);
            run.windows(2)
                .map(|w| segment_distance(p, w[0], w[1]))
                .fold(f32::MAX, f32::min)
                > tolerance * 2.0
        });
        if strays {
            return None;
        }
        segments.push(bez);
    }
    // Where shapes ran along one another the nudge that told them apart
    // leaves a step a few hundredths long, and an anchor at each end of it:
    // two anchors nobody could tell apart, one of which the Node tool took.
    const STEP: f32 = 0.06;
    let mut i = 0;
    while segments.len() > 3 && i < segments.len() {
        let n = segments.len();
        let [a, p, q, b] = segments[i];
        // As long as it is, not as far as its ends are apart: a curve that
        // goes out and comes back to where it began is no step, and taken
        // for one a balloon went from its string.
        if dist(a, p) + dist(p, q) + dist(q, b) >= STEP {
            i += 1;
            continue;
        }
        let mid = [(a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0];
        let before = &mut segments[(i + n - 1) % n];
        before[2] = add(before[2], sub(mid, a));
        before[3] = mid;
        let after = &mut segments[(i + 1) % n];
        after[1] = add(after[1], sub(mid, b));
        after[0] = mid;
        segments.remove(i);
    }
    if segments.len() < 2 {
        return None;
    }
    let count = segments.len();
    let anchors: Vec<P> = segments.iter().map(|s| s[0]).collect();
    let mut handles = vec![[0.0f32; 4]; count];
    for (i, s) in segments.iter().enumerate() {
        let out = sub(s[1], s[0]);
        let into = sub(s[2], s[3]);
        let j = (i + 1) % count;
        handles[i][2..].copy_from_slice(&out);
        handles[j][..2].copy_from_slice(&into);
    }
    if handles.iter().all(|h| h.iter().all(|v| v.abs() <= 1e-6)) {
        handles.clear();
    }
    Some((anchors, handles))
}

/// Anchors, and the handles of each.
pub type Fitted = (Vec<P>, Vec<[f32; 4]>);

/// The place on a curve nearest `p`, from a place near it.
fn nearest_on(b: &[P; 4], p: P, from: f32) -> f32 {
    if from <= 0.0 || from >= 1.0 {
        return from;
    }
    let mut t = from;
    for _ in 0..4 {
        let d = first_derivative(b, t);
        let speed = dot(d, d);
        if speed <= 1e-6 {
            return from;
        }
        t -= dot(sub(at_t(b, t), p), d) / speed;
    }
    // Near where it was looked for, or it is another place.
    if (t - from).abs() <= 0.05 {
        t.clamp(0.0, 1.0)
    } else {
        from
    }
}

/// The part of a curve from `t0` to `t1`, either way round.
fn part(b: &[P; 4], t0: f32, t1: f32) -> [P; 4] {
    let d = |t: f32| first_derivative(b, t);
    let k = (t1 - t0) / 3.0;
    let (p, q) = (at_t(b, t0), at_t(b, t1));
    [p, add(p, scale(d(t0), k)), sub(q, scale(d(t1), k)), q]
}

/// Points that are near an outline said nearer it: each where the bend that
/// follows those round it best goes by, over as long a stretch as such a
/// bend stays within most of a pixel of them, as far either way. None past a
/// corner (`cuts`), which stays where it is. Over a few pixels alone, the
/// top of a large circle, level for twenty, was level still.
fn evened(pts: &[P], cuts: &[usize], closed: bool, near: f32) -> Vec<P> {
    let n = pts.len();
    let mut corner = vec![false; n];
    cuts.iter().for_each(|&i| corner[i] = true);
    if !closed {
        corner[0] = true;
        corner[n - 1] = true;
    }
    let mut out = pts.to_vec();
    let mut round: Vec<(f32, P)> = Vec::new();
    for i in (0..n).filter(|&i| !corner[i]) {
        // Those round it, by how far along the outline they are from it.
        round.clear();
        round.push((0.0, pts[i]));
        let (mut a, mut b) = (i, i);
        let (mut back, mut on) = (0.0f32, 0.0f32);
        let mut ends: Vec<(f32, usize)> = Vec::new();
        let mut reach = 3.0;
        for _ in 0..n / 4 {
            if corner[a] || corner[b] {
                break;
            }
            let (p, q) = ((a + n - 1) % n, (b + 1) % n);
            back += dist(pts[a], pts[p]);
            on += dist(pts[b], pts[q]);
            if back.max(on) > reach {
                ends.push((reach, round.len()));
                reach *= 2.0;
                if reach > 30.0 {
                    break;
                }
            }
            (a, b) = (p, q);
            round.push((-back, pts[a]));
            round.push((on, pts[b]));
        }
        ends.push((reach, round.len()));
        // The longest first.
        for (_, many) in ends.iter().rev() {
            let round = &round[..*many];
            if let Some(at) = bend_through(round, near) {
                out[i] = at;
                break;
            }
            if *many <= 5 {
                break;
            }
        }
    }
    out
}

/// Where the parabola nearest to `round`, points by how far along they are,
/// is at nought; nothing where it is further than `near` from one of them.
fn bend_through(round: &[(f32, P)], near: f32) -> Option<P> {
    if round.len() < 5 {
        return None;
    }
    let most = round.iter().fold(1e-3f32, |m, (s, _)| m.max(s.abs()));
    let (mut m, mut x, mut y) = ([0.0f64; 5], [0.0f64; 3], [0.0f64; 3]);
    for (s, p) in round {
        let s = (s / most) as f64;
        let powers = [1.0, s, s * s, s * s * s, s * s * s * s];
        for (m, p) in m.iter_mut().zip(powers) {
            *m += p;
        }
        for k in 0..3 {
            x[k] += powers[k] * p[0] as f64;
            y[k] += powers[k] * p[1] as f64;
        }
    }
    let det3 = |a: [f64; 3], b: [f64; 3], c: [f64; 3]| {
        a[0] * (b[1] * c[2] - b[2] * c[1]) - b[0] * (a[1] * c[2] - a[2] * c[1])
            + c[0] * (a[1] * b[2] - a[2] * b[1])
    };
    let (c0, c1, c2) = ([m[0], m[1], m[2]], [m[1], m[2], m[3]], [m[2], m[3], m[4]]);
    let det = det3(c0, c1, c2);
    if det.abs() < 1e-9 {
        return None;
    }
    let solve = |v: [f64; 3]| {
        [
            det3(v, c1, c2) / det,
            det3(c0, v, c2) / det,
            det3(c0, c1, v) / det,
        ]
    };
    let (x, y) = (solve(x), solve(y));
    let follows = round.iter().all(|(s, p)| {
        let s = (s / most) as f64;
        let at = |c: [f64; 3]| (c[0] + c[1] * s + c[2] * s * s) as f32;
        dist([at(x), at(y)], *p) <= near
    });
    follows.then_some([x[0] as f32, y[0] as f32])
}

/// A closed outline of `fit_looking`'s said in straight steps within a
/// twentieth of a pixel of its curves; a straight piece is one step.
pub fn stepped((anchors, handles): &Fitted) -> Vec<P> {
    let n = anchors.len();
    let mut out = Vec::new();
    for i in 0..n {
        let j = (i + 1) % n;
        let (a, d) = (anchors[i], anchors[j]);
        out.push(a);
        let (Some(h), Some(k)) = (handles.get(i), handles.get(j)) else {
            continue;
        };
        let bez = [a, add(a, [h[2], h[3]]), add(d, [k[0], k[1]]), d];
        // The most its two bends are off a straight run's.
        let bend = |p: P, q: P, r: P| dist(add(p, r), scale(q, 2.0));
        let most = bend(bez[0], bez[1], bez[2]).max(bend(bez[1], bez[2], bez[3]));
        let steps = ((most * 0.75 / 0.05).sqrt().ceil() as usize).clamp(1, 200);
        out.extend((1..steps).map(|s| at_t(&bez, s as f32 / steps as f32)));
    }
    out
}

/// The point `look` away from `from` going one way along `pts`, the next at
/// least, and the end of them at most.
fn reached(pts: &[P], from: usize, look: f32, way: isize) -> usize {
    let mut at = from;
    while let Some(next) = at.checked_add_signed(way).filter(|i| *i < pts.len()) {
        at = next;
        if dist(pts[from], pts[at]) >= look {
            break;
        }
    }
    at
}

/// Fit one stretch, whose end tangents point into it, as few cubics as
/// stay within `tolerance` of every point.
fn fit_stretch(
    pts: &[P],
    own: &[bool],
    t0: P,
    t1: P,
    (tolerance, look): (f32, f32),
    out: &mut Vec<[P; 4]>,
) {
    let (a, b) = (pts[0], pts[pts.len() - 1]);
    // Along its own chord: a straight segment. (Read off a picture, only
    // where the outline sets off along it and comes in along it as well: the
    // top of a circle, a run of twenty pixels all level, lay as straight,
    // and a disc was round but for a flat at each side.)
    let ways = |chord: P| look <= 0.0 || (dot(t0, chord) > 0.99 && -dot(t1, chord) > 0.99);
    if pts.iter().all(|&p| segment_distance(p, a, b) <= tolerance)
        && dist(a, b) > 1e-4
        && ways(unit(sub(b, a)))
    {
        out.push([a, a, b, b]);
        return;
    }
    if pts.len() == 2 {
        let d = dist(a, b) / 3.0;
        out.push([a, add(a, scale(t0, d)), add(b, scale(t1, d)), b]);
        return;
    }
    let mut u = chord_lengths(pts);
    let mut bez = generate(pts, &u, t0, t1);
    let (mut worst, mut at) = max_error(pts, &bez, &u);
    if worst <= tolerance {
        out.push(bez);
        return;
    }
    // Near enough that better parameters may do it.
    if worst <= tolerance * 4.0 {
        for _ in 0..4 {
            u = reparameterize(pts, &u, &bez);
            bez = generate(pts, &u, t0, t1);
            (worst, at) = max_error(pts, &bez, &u);
            if worst <= tolerance {
                out.push(bez);
                return;
            }
        }
    }
    // Split at the worst point, the tangent there the one through its
    // neighbours, and fit each half.
    let mut at = at.clamp(1, pts.len() - 2);
    // At the outline's own point nearest the worst, where there is one:
    // an anchor in the middle of a straight side is one nobody drew.
    if !own[at] {
        let nearest = (1..pts.len() - 1)
            .filter(|&i| own[i])
            .min_by_key(|&i| i.abs_diff(at));
        if let Some(i) = nearest {
            at = i;
        }
    }
    // As far either way, so that a bend does not lean it.
    let (mut before, mut after) = (reached(pts, at, look, -1), reached(pts, at, look, 1));
    let even = dist(pts[at], pts[before]).min(dist(pts[at], pts[after]));
    if look > 0.0 {
        before = reached(pts, at, even, -1);
        after = reached(pts, at, even, 1);
    }
    let centre = unit(sub(pts[before], pts[after]));
    let how = (tolerance, look);
    fit_stretch(&pts[..=at], &own[..=at], t0, centre, how, out);
    fit_stretch(
        &pts[at..],
        &own[at..],
        [-centre[0], -centre[1]],
        t1,
        how,
        out,
    );
}

/// `pts` with a point every so often along each step longer than that,
/// and which of them are the outline's own. The spacing is a pixel, or
/// twice the tolerance where that is coarser; however many there are, a
/// step is given at most a thousand.
fn along_the_sides(pts: &[P], closed: bool, tolerance: f32) -> (Vec<P>, Vec<bool>) {
    let spacing = (tolerance * 2.0).max(1.0);
    let n = pts.len();
    let steps = if closed { n } else { n - 1 };
    let mut out = Vec::with_capacity(n);
    let mut own = Vec::with_capacity(n);
    for i in 0..steps {
        let (a, b) = (pts[i], pts[(i + 1) % n]);
        out.push(a);
        own.push(true);
        let pieces = ((dist(a, b) / spacing).ceil() as usize).clamp(1, 1000);
        for k in 1..pieces {
            let t = k as f32 / pieces as f32;
            out.push(add(a, scale(sub(b, a), t)));
            own.push(false);
        }
    }
    if !closed {
        out.push(pts[n - 1]);
        own.push(true);
    }
    (out, own)
}

/// The cubic from the first point to the last along the two tangents,
/// with the handle lengths that fit the points best at parameters `u`.
fn generate(pts: &[P], u: &[f32], t0: P, t1: P) -> [P; 4] {
    let (first, last) = (pts[0], pts[pts.len() - 1]);
    let (mut c00, mut c01, mut c11, mut x0, mut x1) = (0.0, 0.0, 0.0, 0.0, 0.0);
    for (i, &p) in pts.iter().enumerate() {
        let t = u[i];
        let s = 1.0 - t;
        let (b0, b1, b2, b3) = (s * s * s, 3.0 * s * s * t, 3.0 * s * t * t, t * t * t);
        let a0 = scale(t0, b1);
        let a1 = scale(t1, b2);
        c00 += dot(a0, a0);
        c01 += dot(a0, a1);
        c11 += dot(a1, a1);
        let rest = sub(p, add(scale(first, b0 + b1), scale(last, b2 + b3)));
        x0 += dot(a0, rest);
        x1 += dot(a1, rest);
    }
    let det = c00 * c11 - c01 * c01;
    let chord = dist(first, last);
    let (mut l0, mut l1) = if det.abs() > 1e-9 {
        ((x0 * c11 - x1 * c01) / det, (c00 * x1 - c01 * x0) / det)
    } else {
        (0.0, 0.0)
    };
    // A handle of no length, or pointing backwards, is a fit gone wrong;
    // a third of the chord is the usual answer then.
    let least = chord * 1e-4;
    if l0 < least || l1 < least {
        l0 = chord / 3.0;
        l1 = chord / 3.0;
    }
    [
        first,
        add(first, scale(t0, l0)),
        add(last, scale(t1, l1)),
        last,
    ]
}

/// How far the cubic strays from the points at their parameters, and at
/// which point it strays most.
fn max_error(pts: &[P], bez: &[P; 4], u: &[f32]) -> (f32, usize) {
    let (mut worst, mut at) = (0.0f32, pts.len() / 2);
    for i in 1..pts.len() - 1 {
        let d = dist(at_t(bez, u[i]), pts[i]);
        if d > worst {
            worst = d;
            at = i;
        }
    }
    (worst, at)
}

/// Each point's parameter moved to where the cubic comes nearest it, by
/// one step of Newton's method.
fn reparameterize(pts: &[P], u: &[f32], bez: &[P; 4]) -> Vec<f32> {
    pts.iter()
        .zip(u)
        .map(|(&p, &t)| {
            let q = at_t(bez, t);
            let d1 = first_derivative(bez, t);
            let d2 = second_derivative(bez, t);
            let diff = sub(q, p);
            let num = dot(diff, d1);
            let den = dot(d1, d1) + dot(diff, d2);
            if den.abs() < 1e-9 {
                t
            } else {
                (t - num / den).clamp(0.0, 1.0)
            }
        })
        .collect()
}

fn chord_lengths(pts: &[P]) -> Vec<f32> {
    let mut u = vec![0.0f32; pts.len()];
    for i in 1..pts.len() {
        u[i] = u[i - 1] + dist(pts[i - 1], pts[i]);
    }
    let total = u[pts.len() - 1].max(1e-9);
    u.iter_mut().for_each(|v| *v /= total);
    u
}

fn at_t(b: &[P; 4], t: f32) -> P {
    let s = 1.0 - t;
    let (w0, w1, w2, w3) = (s * s * s, 3.0 * s * s * t, 3.0 * s * t * t, t * t * t);
    [
        w0 * b[0][0] + w1 * b[1][0] + w2 * b[2][0] + w3 * b[3][0],
        w0 * b[0][1] + w1 * b[1][1] + w2 * b[2][1] + w3 * b[3][1],
    ]
}

fn first_derivative(b: &[P; 4], t: f32) -> P {
    let s = 1.0 - t;
    let d = |i: usize| {
        3.0 * s * s * (b[1][i] - b[0][i])
            + 6.0 * s * t * (b[2][i] - b[1][i])
            + 3.0 * t * t * (b[3][i] - b[2][i])
    };
    [d(0), d(1)]
}

fn second_derivative(b: &[P; 4], t: f32) -> P {
    let s = 1.0 - t;
    let d = |i: usize| {
        6.0 * s * (b[2][i] - 2.0 * b[1][i] + b[0][i])
            + 6.0 * t * (b[3][i] - 2.0 * b[2][i] + b[1][i])
    };
    [d(0), d(1)]
}

fn sub(a: P, b: P) -> P {
    [a[0] - b[0], a[1] - b[1]]
}
fn add(a: P, b: P) -> P {
    [a[0] + b[0], a[1] + b[1]]
}
fn scale(a: P, k: f32) -> P {
    [a[0] * k, a[1] * k]
}
fn dot(a: P, b: P) -> f32 {
    a[0] * b[0] + a[1] * b[1]
}
fn dist(a: P, b: P) -> f32 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}
fn unit(a: P) -> P {
    let l = a[0].hypot(a[1]);
    if l <= 1e-12 {
        [1.0, 0.0]
    } else {
        [a[0] / l, a[1] / l]
    }
}
fn segment_distance(p: P, a: P, b: P) -> f32 {
    let ab = sub(b, a);
    let l2 = dot(ab, ab);
    let t = if l2 <= 1e-12 {
        0.0
    } else {
        (dot(sub(p, a), ab) / l2).clamp(0.0, 1.0)
    };
    dist(p, add(a, scale(ab, t)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The fitted outline, drawn out as the renderer draws a path with
    /// handles: each segment in short steps.
    fn drawn(anchors: &[P], handles: &[[f32; 4]], closed: bool) -> Vec<P> {
        let n = anchors.len();
        let segs = if closed { n } else { n - 1 };
        let mut out = Vec::new();
        for i in 0..segs {
            let j = (i + 1) % n;
            let h = |k: usize| handles.get(k).copied().unwrap_or([0.0; 4]);
            let bez = [
                anchors[i],
                [anchors[i][0] + h(i)[2], anchors[i][1] + h(i)[3]],
                [anchors[j][0] + h(j)[0], anchors[j][1] + h(j)[1]],
                anchors[j],
            ];
            for s in 0..=32 {
                out.push(at_t(&bez, s as f32 / 32.0));
            }
        }
        out
    }

    /// The furthest any point is from the polyline `line`.
    fn strays(points: &[P], line: &[P]) -> f32 {
        points
            .iter()
            .map(|&p| {
                line.windows(2)
                    .map(|w| segment_distance(p, w[0], w[1]))
                    .fold(f32::MAX, f32::min)
            })
            .fold(0.0, f32::max)
    }

    #[test]
    fn a_circle_in_four_hundred_steps_is_a_few_curves() {
        let ring: Vec<P> = (0..400)
            .map(|i| {
                let a = i as f32 / 400.0 * std::f32::consts::TAU;
                [50.0 + 40.0 * a.cos(), 50.0 + 40.0 * a.sin()]
            })
            .collect();
        let (anchors, handles) = fit_curves(&ring, true, 0.25);
        assert!(anchors.len() <= 8, "{} anchors", anchors.len());
        assert_eq!(handles.len(), anchors.len());
        let line = drawn(&anchors, &handles, true);
        assert!(
            strays(&ring, &line) < 0.3,
            "it strays {}",
            strays(&ring, &line)
        );
        // And the curve does not stray between the points either: every
        // drawn point is on the circle.
        for p in &line {
            let r = (p[0] - 50.0).hypot(p[1] - 50.0);
            assert!((r - 40.0).abs() < 0.3, "{r}");
        }
    }

    #[test]
    fn an_octagon_stays_within_its_tolerance_along_its_sides() {
        // Eight corners too gentle to count as corners: a fit that only
        // measured itself at them laid a circle through all eight and
        // bulged nearly four pixels off every side.
        let ring: Vec<P> = (0..8)
            .map(|i| {
                let a = i as f32 / 8.0 * std::f32::consts::TAU;
                [60.0 + 50.0 * a.cos(), 60.0 + 50.0 * a.sin()]
            })
            .collect();
        for tolerance in [0.05, 0.25, 1.0] {
            let (anchors, handles) = fit_curves(&ring, true, tolerance);
            let line = drawn(&anchors, &handles, true);
            let mut sides = ring.clone();
            sides.push(ring[0]);
            let off = line
                .iter()
                .map(|&p| {
                    sides
                        .windows(2)
                        .map(|w| segment_distance(p, w[0], w[1]))
                        .fold(f32::MAX, f32::min)
                })
                .fold(0.0, f32::max);
            assert!(
                off <= tolerance * 1.5 + 0.02,
                "{tolerance}: {off} off the sides"
            );
            // And no anchors in the middle of a side nobody drew.
            assert!(anchors.len() <= 8, "{tolerance}: {anchors:?}");
        }
    }

    /// A curve that goes out and comes back to nearly where it began is a
    /// loop of the shape, and not the step a nudge leaves: a balloon came
    /// out of a combine as its string.
    #[test]
    fn a_loop_on_a_narrow_neck_is_kept() {
        for gap in [0.03, 0.05, 0.2] {
            let loop_ = [
                [60.0, 60.0],
                [60.0 - 90.0, -70.0],
                [60.0 + gap + 90.0, -70.0],
                [60.0 + gap, 60.0],
            ];
            let corners = [
                loop_[3],
                [90.0, 100.0],
                [60.0, 120.0],
                [30.0, 100.0],
                loop_[0],
            ];
            let points: Vec<P> = (0..=200).map(|i| at_t(&loop_, i as f32 / 200.0)).collect();
            let known = [Known {
                curve: loop_,
                points: points.clone(),
            }];
            let mut ring = points;
            ring.extend(&corners[1..4]);
            let (anchors, handles) = along_known(&ring, &known, 0.25).expect("said in its curves");
            let top = drawn(&anchors, &handles, true)
                .iter()
                .map(|p| p[1])
                .fold(f32::MAX, f32::min);
            assert!(top < -30.0, "a neck {gap} wide: the loop reaches {top}");
        }
    }

    #[test]
    fn a_square_in_many_steps_is_four_corners_and_no_handles() {
        let mut ring: Vec<P> = Vec::new();
        for (a, b) in [
            ([0.0, 0.0], [50.0, 0.0]),
            ([50.0, 0.0], [50.0, 30.0]),
            ([50.0, 30.0], [0.0, 30.0]),
            ([0.0, 30.0], [0.0, 0.0]),
        ] {
            for s in 0..25 {
                let t = s as f32 / 25.0;
                ring.push([a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]);
            }
        }
        let (anchors, handles) = fit_curves(&ring, true, 0.25);
        assert_eq!(anchors.len(), 4, "{anchors:?}");
        assert!(handles.is_empty(), "a polygon has no handles: {handles:?}");
        for corner in [[0.0, 0.0], [50.0, 0.0], [50.0, 30.0], [0.0, 30.0]] {
            assert!(
                anchors.iter().any(|a| dist(*a, corner) < 1e-3),
                "{corner:?} in {anchors:?}"
            );
        }
    }

    #[test]
    fn a_shape_with_corners_and_curves_keeps_both() {
        // A D: a straight back and a half circle, meeting at two corners.
        let mut ring: Vec<P> = (0..=60)
            .map(|i| [10.0, 90.0 - i as f32 * (80.0 / 60.0)])
            .collect();
        ring.extend((1..200).map(|i| {
            let a = -std::f32::consts::FRAC_PI_2 + i as f32 / 200.0 * std::f32::consts::PI;
            [10.0 + 40.0 * a.cos(), 50.0 + 40.0 * a.sin()]
        }));
        let (anchors, handles) = fit_curves(&ring, true, 0.25);
        // Two corners, and the half circle between them in two curves.
        // Found by splitting at the worst point instead, the corners still
        // come out as anchors, but the curve leaving each starts along the
        // wrong tangent and takes seven anchors to say.
        assert!(anchors.len() <= 4, "{} anchors", anchors.len());
        let line = drawn(&anchors, &handles, true);
        assert!(
            strays(&ring, &line) < 0.3,
            "it strays {}",
            strays(&ring, &line)
        );
        // The two corners are anchors, and sharp: the back is straight.
        for corner in [[10.0, 10.0], [10.0, 90.0]] {
            assert!(
                anchors.iter().any(|a| dist(*a, corner) < 0.01),
                "{corner:?} in {anchors:?}"
            );
        }
    }

    #[test]
    fn an_open_line_keeps_its_ends() {
        let wave: Vec<P> = (0..300)
            .map(|i| {
                let x = i as f32 / 3.0;
                [x, 20.0 + 10.0 * (x / 12.0).sin()]
            })
            .collect();
        let (anchors, handles) = fit_curves(&wave, false, 0.2);
        assert!(anchors.len() < 20, "{} anchors", anchors.len());
        assert_eq!(anchors[0], wave[0]);
        assert_eq!(*anchors.last().unwrap(), wave[299]);
        let line = drawn(&anchors, &handles, false);
        assert!(
            strays(&wave, &line) < 0.25,
            "it strays {}",
            strays(&wave, &line)
        );
    }

    #[test]
    fn random_outlines_are_followed_within_the_tolerance() {
        let mut seed = 99u64;
        let mut rnd = || {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((seed >> 33) as f32) / (1u64 << 31) as f32
        };
        for case in 0..60 {
            // A wobbly ring: a circle with a few random harmonics, some
            // with a corner or two pushed into it.
            let k = 1 + (rnd() * 4.0) as usize;
            let amps: Vec<(f32, f32)> = (0..k).map(|_| (rnd() * 8.0, rnd() * 6.0)).collect();
            let n = 150 + (rnd() * 300.0) as usize;
            let ring: Vec<P> = (0..n)
                .map(|i| {
                    let a = i as f32 / n as f32 * std::f32::consts::TAU;
                    let r = 40.0
                        + amps
                            .iter()
                            .enumerate()
                            .map(|(h, (amp, ph))| amp * ((h as f32 + 2.0) * a + ph).sin())
                            .sum::<f32>();
                    [60.0 + r * a.cos(), 60.0 + r * a.sin()]
                })
                .collect();
            let tol = 0.15 + rnd() * 0.6;
            let (anchors, handles) = fit_curves(&ring, true, tol);
            assert!(
                anchors.len() < n / 3,
                "case {case}: {} anchors of {n}",
                anchors.len()
            );
            let line = drawn(&anchors, &handles, true);
            let s = strays(&ring, &line);
            assert!(s <= tol * 1.2 + 0.02, "case {case}: strays {s} past {tol}");
            // Nor does the curve bulge away from the outline between them.
            let mut closed_ring = ring.clone();
            closed_ring.push(ring[0]);
            let b = strays(&line, &closed_ring);
            assert!(b <= tol * 1.5 + 0.05, "case {case}: bulges {b} past {tol}");
        }
    }
}
