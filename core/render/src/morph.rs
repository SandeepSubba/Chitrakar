//! One outline turned into another by degrees: what a blend between two
//! shapes is made of.
//!
//! Two outlines say nothing about which point of one is which point of
//! the other — a square has four corners and a circle none — so both are
//! walked at equal steps of their own length, and at the corners of either,
//! and matched: wound the same way round, and the second
//! turned to start where it lines up best with the first, judged about
//! each one's own middle so that where the two shapes stand on the page
//! does not decide how they twist. Between them, a shape is each pair of
//! points the same share of the way from one to the other.

type P = [f32; 2];

/// How many equal steps each outline is walked in, its corners beside them.
/// A shape between two is fitted with curves afterwards, so this is how
/// finely it follows the two, not how many anchors it ends up with.
pub const MORPH_POINTS: usize = 128;

/// How sharply an outline turns at a point for it to be one of the points
/// it is walked at, as the cosine of the turn: about twenty-five degrees.
const CORNER_TURN: f32 = 0.9;

/// The most corners of each outline kept as points of their own.
const CORNERS_MOST: usize = 256;

/// The two outlines point for point: at equal steps of their own length,
/// and at the corners of either, which fall between any steps and were cut
/// off by them.
pub fn matched(a: &[P], b: &[P]) -> Option<(Vec<P>, Vec<P>)> {
    if a.len() < 3 || b.len() < 3 {
        return None;
    }
    let n = MORPH_POINTS;
    let a = Walk::of(a.to_vec())?;
    let mut b = Walk::of(b.to_vec())?;
    if (area2(&a.points) > 0.0) != (area2(&b.points) > 0.0) {
        b.points.reverse();
        b = Walk::of(b.points)?;
    }
    let share = |k: usize| k as f64 / n as f64;
    let steps = |w: &Walk, from: f64| -> Vec<P> { (0..n).map(|k| w.at(from + share(k))).collect() };
    let (pa, pb) = (steps(&a, 0.0), steps(&b, 0.0));
    let (ca, cb) = (middle(&pa), middle(&pb));
    let cost = |from: f64| -> f32 {
        pa.iter()
            .zip(steps(&b, from))
            .map(|(p, q)| {
                let dx = (p[0] - ca[0]) - (q[0] - cb[0]);
                let dy = (p[1] - ca[1]) - (q[1] - cb[1]);
                dx * dx + dy * dy
            })
            .sum()
    };
    // Where the second starts: at any step, or with a corner of its own on
    // one of the first's.
    let (corners_a, corners_b) = (a.corners(), b.corners());
    let mut starts: Vec<f64> = (0..n).map(share).collect();
    if corners_a.len() * corners_b.len() <= 1024 {
        for x in &corners_a {
            starts.extend(corners_b.iter().map(|y| (y - x).rem_euclid(1.0)));
        }
    }
    let costs = starts.iter().map(|s| (*s, cost(*s)));
    // (A corner on a corner before a step as good, to rounding.)
    let from = costs
        .reduce(|best, now| {
            if now.1 <= best.1 * 1.000_1 + 1e-6 {
                now
            } else {
                best
            }
        })
        .map_or(0.0, |(s, _)| s);
    // Every step that is not all but on a corner, and the corners.
    let mut at: Vec<f64> = corners_a
        .iter()
        .copied()
        .chain(corners_b.iter().map(|y| (y - from).rem_euclid(1.0)))
        .collect();
    let near = |x: f64, y: f64| {
        let d = (x - y).abs();
        d.min(1.0 - d)
    };
    at.sort_by(f64::total_cmp);
    at.dedup_by(|x, y| near(*x, *y) < 1e-6);
    if at.len() > 1 && near(at[0], at[at.len() - 1]) < 1e-6 {
        at.pop();
    }
    let kept = at.clone();
    at.extend((0..n).map(share).filter(|s| {
        let i = kept.partition_point(|k| k < s);
        let beside = |i: usize| kept.get(i % kept.len().max(1)).copied();
        [beside(i), beside(i + kept.len().saturating_sub(1))]
            .into_iter()
            .flatten()
            .all(|k| near(k, *s) > 0.25 / n as f64)
    }));
    at.sort_by(f64::total_cmp);
    Some((
        at.iter().map(|s| a.at(*s)).collect(),
        at.iter().map(|s| b.at(from + s)).collect(),
    ))
}

/// A closed outline and how far round it each of its points is.
struct Walk {
    points: Vec<P>,
    /// The length from the first point to each, and all the way round.
    along: Vec<f64>,
}

impl Walk {
    fn of(mut points: Vec<P>) -> Option<Walk> {
        let apart = |p: P, q: P| f64::from(q[0] - p[0]).hypot(f64::from(q[1] - p[1]));
        points.dedup_by(|p, q| apart(*p, *q) <= 1e-6);
        while points.len() > 1 && apart(points[0], points[points.len() - 1]) <= 1e-6 {
            points.pop();
        }
        let mut along = vec![0.0];
        let mut sum = 0.0;
        for i in 0..points.len() {
            sum += apart(points[i], points[(i + 1) % points.len()]);
            along.push(sum);
        }
        (sum.is_finite() && sum > 1e-6 && points.len() > 1).then_some(Walk { points, along })
    }

    fn total(&self) -> f64 {
        self.along[self.points.len()]
    }

    /// The point a share of the way round, from any whole turn.
    fn at(&self, share: f64) -> P {
        let n = self.points.len();
        let want = share.rem_euclid(1.0) * self.total();
        let i = self
            .along
            .partition_point(|l| *l <= want)
            .clamp(1, n)
            .saturating_sub(1);
        let (p, q) = (self.points[i], self.points[(i + 1) % n]);
        let f = ((want - self.along[i]) / (self.along[i + 1] - self.along[i])).clamp(0.0, 1.0);
        // (On a point to rounding is that point.)
        if f < 1e-6 {
            return p;
        }
        if f > 1.0 - 1e-6 {
            return q;
        }
        let f = f as f32;
        [p[0] + (q[0] - p[0]) * f, p[1] + (q[1] - p[1]) * f]
    }

    /// How far round its corners are, as shares: the sharpest of them,
    /// where it has a great many.
    fn corners(&self) -> Vec<f64> {
        let n = self.points.len();
        let mut found: Vec<(f32, f64)> = (0..n)
            .filter_map(|i| {
                let (o, p, q) = (
                    self.points[(i + n - 1) % n],
                    self.points[i],
                    self.points[(i + 1) % n],
                );
                let (u, v) = ([p[0] - o[0], p[1] - o[1]], [q[0] - p[0], q[1] - p[1]]);
                let turn = (u[0] * v[0] + u[1] * v[1]) / (u[0].hypot(u[1]) * v[0].hypot(v[1]));
                (turn < CORNER_TURN).then_some((turn, self.along[i] / self.total()))
            })
            .collect();
        found.sort_by(|x, y| x.0.total_cmp(&y.0));
        found.truncate(CORNERS_MOST);
        found.sort_by(|x, y| x.1.total_cmp(&y.1));
        found.into_iter().map(|(_, at)| at).collect()
    }
}

/// The outline `t` of the way from one matched outline to the other.
pub fn between(a: &[P], b: &[P], t: f32) -> Vec<P> {
    a.iter()
        .zip(b)
        .map(|(p, q)| [p[0] + (q[0] - p[0]) * t, p[1] + (q[1] - p[1]) * t])
        .collect()
}

fn area2(ring: &[P]) -> f32 {
    let n = ring.len();
    (0..n)
        .map(|i| {
            let (a, b) = (ring[i], ring[(i + 1) % n]);
            a[0] * b[1] - b[0] * a[1]
        })
        .sum()
}

fn middle(ring: &[P]) -> P {
    let n = ring.len().max(1) as f32;
    let s = ring
        .iter()
        .fold([0.0, 0.0], |s, p| [s[0] + p[0], s[1] + p[1]]);
    [s[0] / n, s[1] / n]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square(x: f32, y: f32, side: f32) -> Vec<P> {
        vec![[x, y], [x + side, y], [x + side, y + side], [x, y + side]]
    }

    #[test]
    fn halfway_between_two_squares_is_the_square_between_them() {
        // The second square starts at another corner and runs the other
        // way round: matching undoes both.
        let a = square(0.0, 0.0, 10.0);
        let mut b = square(40.0, 20.0, 30.0);
        b.rotate_left(2);
        b.reverse();
        let (pa, pb) = matched(&a, &b).unwrap();
        assert_eq!(pa.len(), pb.len());
        let mid = between(&pa, &pb, 0.5);
        let (lo, hi) = mid
            .iter()
            .fold(([f32::MAX; 2], [f32::MIN; 2]), |(lo, hi), p| {
                (
                    [lo[0].min(p[0]), lo[1].min(p[1])],
                    [hi[0].max(p[0]), hi[1].max(p[1])],
                )
            });
        assert!(
            (lo[0] - 20.0).abs() < 0.01
                && (lo[1] - 10.0).abs() < 0.01
                && (hi[0] - 40.0).abs() < 0.01
                && (hi[1] - 30.0).abs() < 0.01,
            "a square of twenty at (20, 10): {lo:?} {hi:?}"
        );
        // And it is a square, not a twisted bow: every point on its edge.
        for p in &mid {
            let on = (p[0] - 20.0).abs() < 0.01
                || (p[0] - 40.0).abs() < 0.01
                || (p[1] - 10.0).abs() < 0.01
                || (p[1] - 30.0).abs() < 0.01;
            assert!(on, "{p:?} is on the square's edge");
        }
        assert_eq!(between(&pa, &pb, 0.0), pa);
        assert_eq!(between(&pa, &pb, 1.0), pb);
        assert!(matched(&a[..2], &b).is_none(), "a line is no outline");
    }

    /// Between a shape and itself is that shape, every corner of it: they
    /// fell between two steps and were cut off, a star's points seven
    /// pixels flat.
    #[test]
    fn between_a_shape_and_itself_is_that_shape() {
        let oblong = vec![[0.0, 0.0], [700.0, 0.0], [700.0, 120.0], [0.0, 120.0]];
        let star: Vec<P> = (0..10)
            .map(|i| {
                let r = if i % 2 == 0 { 300.0f32 } else { 90.0 };
                let (s, c) = (i as f32 * std::f32::consts::PI / 5.0).sin_cos();
                [r * s, -r * c]
            })
            .collect();
        for shape in [oblong, star] {
            for (turn, back) in [(0, false), (3, false), (1, true)] {
                let mut other: Vec<P> = shape.iter().map(|p| [p[0] + 800.0, p[1]]).collect();
                other.rotate_left(turn);
                if back {
                    other.reverse();
                }
                let (pa, pb) = matched(&shape, &other).unwrap();
                let mid = between(&pa, &pb, 0.5);
                for c in &shape {
                    let near = mid
                        .iter()
                        .map(|p| (p[0] - c[0] - 400.0).hypot(p[1] - c[1]))
                        .fold(f32::MAX, f32::min);
                    assert!(near < 0.01, "{c:?} is {near} off");
                }
            }
        }
    }
}
