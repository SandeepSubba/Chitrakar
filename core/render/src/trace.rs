//! A picture said again as flat shapes: its colours brought down to a
//! few, each colour's pixels traced and their outlines fitted with
//! curves. What a logo scanned from paper, a drawing photographed on a
//! desk or a screenshot of an icon becomes when it is wanted as vectors.
//!
//! The colours are found by median cut over what the picture shows —
//! the display encoding, where two colours a person calls alike are
//! near — and settled by a few rounds of moving each to the middle of
//! the pixels it was given. A pixel with nothing on its own after that
//! (one whose neighbours all went another way) is given to them, so
//! sensor noise does not come out as a confetti of specks.
//!
//! The shapes are stacked rather than fitted edge to edge. Each colour,
//! the most common at the bottom, covers its own pixels *and every
//! pixel of the colours above it*, which are then laid over it. Two
//! shapes meeting along an edge would each antialias their half of it
//! and leave a hairline of whatever is behind between them; stacked,
//! the one below runs on under the one above and there is no seam to
//! see.
//!
//! An outline traced from pixels is a staircase, and a staircase turns
//! a right angle at every step — which the curve fitter rightly keeps
//! as a corner. So the outline handed to it runs through the middle of
//! the first and the last pixel step of every straight run: a slope of
//! steps becomes the slope it stands for, and a real corner is cut by
//! half a pixel, which the fit then rounds.

/// The fewest colours a picture is traced in, and the most.
pub const TRACE_FEWEST: usize = 2;
pub const TRACE_MOST: usize = 32;

/// The longest side a picture is traced at. Past this the picture is
/// averaged down first: a trace is a drawing of a picture, not a copy of
/// it, and a photograph's twelve million pixels would be twelve million
/// reasons for an outline to wiggle.
pub const TRACE_SIDE: u32 = 1024;

/// One colour's shapes, in the picture's own pixels.
#[derive(Debug, Clone, PartialEq)]
pub struct Traced {
    /// The colour, as the picture shows it: eight-bit sRGB.
    pub color: [u8; 3],
    pub shapes: Vec<TracedShape>,
}

/// One island of a colour: an outline in curves, and the holes in it.
#[derive(Debug, Clone, PartialEq)]
pub struct TracedShape {
    pub anchors: Vec<[f32; 2]>,
    /// As a path keeps them: `[in_x, in_y, out_x, out_y]` from each
    /// anchor. Empty for a shape whose outline came out straight.
    pub handles: Vec<[f32; 4]>,
    /// Straight-sided, as a path's subpaths are.
    pub holes: Vec<Vec<[f32; 2]>>,
}

/// Trace a picture of `w` by `h` straight eight-bit RGBA pixels in
/// `colors` colours, every outline within `tolerance` pixels of the
/// pixels it was traced from. Bottom colour first. A pixel under half
/// covered is not traced at all.
pub fn trace_picture(rgba8: &[u8], w: u32, h: u32, colors: usize, tolerance: f32) -> Vec<Traced> {
    if w == 0 || h == 0 || rgba8.len() < (w as usize) * (h as usize) * 4 {
        return Vec::new();
    }
    let tolerance = if tolerance.is_finite() {
        tolerance.clamp(0.1, 20.0)
    } else {
        1.0
    };
    let colors = colors.clamp(TRACE_FEWEST, TRACE_MOST);
    let (pixels, gw, gh, factor) = averaged_down(rgba8, w, h);
    let shown: Vec<Option<[f32; 3]>> = pixels
        .chunks_exact(4)
        .map(|p| (p[3] >= 128).then(|| [p[0] as f32, p[1] as f32, p[2] as f32]))
        .collect();
    let palette = palette_of(&shown, colors);
    if palette.is_empty() {
        return Vec::new();
    }
    let mut label: Vec<Option<usize>> = shown
        .iter()
        .map(|c| c.map(|c| nearest(&palette, c)))
        .collect();
    settle_blends(&mut label, &shown, &palette, gw as usize);
    despeckle(&mut label, gw as usize, gh as usize);
    // Bottom to top by how much of the picture each colour has.
    let mut count = vec![0usize; palette.len()];
    for l in label.iter().flatten() {
        count[*l] += 1;
    }
    let mut order: Vec<usize> = (0..palette.len()).filter(|&k| count[k] > 0).collect();
    order.sort_by(|a, b| count[*b].cmp(&count[*a]).then(a.cmp(b)));
    let mut rank = vec![usize::MAX; palette.len()];
    for (i, k) in order.iter().enumerate() {
        rank[*k] = i;
    }
    // A speck smaller than this is left to the colour under it: anything
    // the outline's own allowance could swallow, and never less than a
    // few pixels, which is what grain leaves after the vote.
    let least = (2.0 * tolerance).powi(2).max(3.0);
    let mut out = Vec::with_capacity(order.len());
    for (i, &k) in order.iter().enumerate() {
        let inside: Vec<bool> = label
            .iter()
            .map(|l| l.is_some_and(|l| rank[l] >= i))
            .collect();
        let rings = crate::trace_pixels(&inside, gw, gh);
        let shapes = islands(&rings, least, tolerance, factor as f32);
        if shapes.is_empty() {
            continue;
        }
        let c = palette[k];
        out.push(Traced {
            color: [
                c[0].round().clamp(0.0, 255.0) as u8,
                c[1].round().clamp(0.0, 255.0) as u8,
                c[2].round().clamp(0.0, 255.0) as u8,
            ],
            shapes,
        });
    }
    out
}

/// The picture averaged down by a whole factor until its longer side is
/// at most [`TRACE_SIDE`], and the factor. Colour is averaged by what
/// covers it, so a half-covered edge pixel does not pull its neighbour
/// towards black.
fn averaged_down(rgba8: &[u8], w: u32, h: u32) -> (Vec<u8>, u32, u32, u32) {
    let factor = w.max(h).div_ceil(TRACE_SIDE).max(1);
    if factor == 1 {
        return (rgba8[..(w * h * 4) as usize].to_vec(), w, h, 1);
    }
    let (gw, gh) = (w.div_ceil(factor), h.div_ceil(factor));
    let mut out = Vec::with_capacity((gw * gh * 4) as usize);
    for gy in 0..gh {
        for gx in 0..gw {
            let (mut sum, mut cover, mut n) = ([0f32; 3], 0f32, 0f32);
            for y in gy * factor..((gy + 1) * factor).min(h) {
                for x in gx * factor..((gx + 1) * factor).min(w) {
                    let i = ((y * w + x) * 4) as usize;
                    let a = rgba8[i + 3] as f32;
                    for c in 0..3 {
                        sum[c] += rgba8[i + c] as f32 * a;
                    }
                    cover += a;
                    n += 1.0;
                }
            }
            for s in sum {
                out.push(if cover > 0.0 {
                    (s / cover).round() as u8
                } else {
                    0
                });
            }
            out.push((cover / n.max(1.0)).round() as u8);
        }
    }
    (out, gw, gh, factor)
}

/// Up to `colors` colours that stand for the picture.
///
/// Counted first, at five bits a channel, so a picture is a few
/// thousand colours however many pixels it has. The first colour is the
/// commonest; each one after it is the colour with the most pixels
/// standing far from every colour already chosen — how many there are
/// times how far, squared, which is k-means++ made deterministic. A
/// colour a few stray pixels have never outweighs one a shape is made
/// of, however different it is. Then each colour moves to the middle of
/// the pixels nearest it, a few times over.
///
/// Median cut was the first way this was done, and it is the wrong way
/// for a drawing: it splits by how many pixels lie either side, and when
/// one colour is most of the picture every split lands inside that
/// colour — a red disc and a blue frame on white came back as white and
/// one purple.
fn palette_of(shown: &[Option<[f32; 3]>], colors: usize) -> Vec<[f32; 3]> {
    let mut bins: std::collections::BTreeMap<u32, ([f32; 3], f32)> = Default::default();
    for c in shown.iter().flatten() {
        let key = ((c[0] as u32 >> 3) << 10) | ((c[1] as u32 >> 3) << 5) | (c[2] as u32 >> 3);
        let bin = bins.entry(key).or_insert(([0.0; 3], 0.0));
        for (sum, v) in bin.0.iter_mut().zip(c) {
            *sum += v;
        }
        bin.1 += 1.0;
    }
    let found: Vec<([f32; 3], f32)> = bins
        .values()
        .map(|(s, n)| ([s[0] / n, s[1] / n, s[2] / n], *n))
        .collect();
    let Some(first) = found.iter().max_by(|a, b| a.1.total_cmp(&b.1)) else {
        return Vec::new();
    };
    let apart = |a: &[f32; 3], b: &[f32; 3]| {
        (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)
    };
    let mut palette = vec![first.0];
    let mut far: Vec<f32> = found.iter().map(|(c, _)| apart(c, &first.0)).collect();
    while palette.len() < colors {
        let Some((at, score)) = found
            .iter()
            .enumerate()
            .map(|(i, (_, n))| (i, n * far[i]))
            .max_by(|a, b| a.1.total_cmp(&b.1).then(b.0.cmp(&a.0)))
        else {
            break;
        };
        if score <= 0.0 {
            break;
        }
        let chosen = found[at].0;
        palette.push(chosen);
        for (i, (c, _)) in found.iter().enumerate() {
            far[i] = far[i].min(apart(c, &chosen));
        }
    }
    for _ in 0..6 {
        let mut sums = vec![([0f32; 3], 0f32); palette.len()];
        for (c, n) in &found {
            let k = nearest(&palette, *c);
            for (sum, v) in sums[k].0.iter_mut().zip(c) {
                *sum += v * n;
            }
            sums[k].1 += n;
        }
        for (k, (s, n)) in sums.iter().enumerate() {
            if *n > 0.0 {
                palette[k] = [s[0] / n, s[1] / n, s[2] / n];
            }
        }
    }
    palette
}

fn nearest(palette: &[[f32; 3]], c: [f32; 3]) -> usize {
    let d = |p: &[f32; 3]| (p[0] - c[0]).powi(2) + (p[1] - c[1]).powi(2) + (p[2] - c[2]).powi(2);
    (0..palette.len())
        .min_by(|a, b| d(&palette[*a]).total_cmp(&d(&palette[*b])).then(a.cmp(b)))
        .unwrap_or(0)
}

/// A pixel that at most one of its four side neighbours shares a colour
/// with — a speck on its own, or a bump of one pixel on an edge — takes
/// the colour most of its eight neighbours have. A line one pixel wide
/// has a neighbour along it on each side and stays. Once, over the
/// labels as they were, so the answer does not depend on which way the
/// picture is walked.
fn despeckle(label: &mut [Option<usize>], w: usize, h: usize) {
    let before = label.to_vec();
    let at = |x: i32, y: i32| -> Option<usize> {
        if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 {
            None
        } else {
            before[y as usize * w + x as usize]
        }
    };
    for y in 0..h as i32 {
        for x in 0..w as i32 {
            let Some(me) = at(x, y) else {
                continue;
            };
            let sides = [(1, 0), (-1, 0), (0, 1), (0, -1)]
                .iter()
                .filter(|(dx, dy)| at(x + dx, y + dy) == Some(me))
                .count();
            if sides > 1 {
                continue;
            }
            let mut votes: Vec<(usize, u32)> = Vec::new();
            for dy in -1..=1 {
                for dx in -1..=1 {
                    if dx == 0 && dy == 0 {
                        continue;
                    }
                    let Some(n) = at(x + dx, y + dy) else {
                        continue;
                    };
                    match votes.iter_mut().find(|(k, _)| *k == n) {
                        Some(v) => v.1 += 1,
                        None => votes.push((n, 1)),
                    }
                }
            }
            if let Some((k, _)) = votes
                .iter()
                .max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(&a.0)))
            {
                label[(y as usize) * w + x as usize] = Some(*k);
            }
        }
    }
}

/// The way from one colour to another through their blends.
struct Way {
    from: [f32; 3],
    to: [f32; 3],
    light: bool,
}

impl Way {
    fn shown(from: [f32; 3], to: [f32; 3]) -> Self {
        Way {
            from,
            to,
            light: false,
        }
    }

    fn light(from: [f32; 3], to: [f32; 3]) -> Self {
        let lit = |c: [f32; 3]| c.map(|v| chitrakar_color::srgb_to_linear(v / 255.0));
        Way {
            from: lit(from),
            to: lit(to),
            light: true,
        }
    }

    /// The colour `t` of the way along, as shown.
    fn at(&self, t: f32) -> [f32; 3] {
        let c: [f32; 3] = std::array::from_fn(|i| self.from[i] + (self.to[i] - self.from[i]) * t);
        if self.light {
            c.map(|v| chitrakar_color::linear_to_srgb(v.clamp(0.0, 1.0)) * 255.0)
        } else {
            c
        }
    }

    /// How far along it `c` is nearest, and how far off it there.
    fn nearest(&self, c: [f32; 3]) -> (f32, f32) {
        let far = |t: f32| apart(self.at(t), c);
        let (mut best, mut step) = (0.5f32, 0.25f32);
        // (Not halved from the middle alone: the light's way is bent.)
        for k in 0..=8 {
            let t = k as f32 / 8.0;
            if far(t) < far(best) {
                best = t;
            }
        }
        while step > 1e-3 {
            for t in [best - step, best + step] {
                let t = t.clamp(0.0, 1.0);
                if far(t) < far(best) {
                    best = t;
                }
            }
            step *= 0.5;
        }
        (best, far(best))
    }

    /// How far the colour of a corner of an edge covered by `t` is from the
    /// edge's own: a part of a part, short of the part.
    fn cornered(&self, t: f32) -> f32 {
        let edge = self.at(t);
        apart(self.at(t * t), edge).min(apart(self.at(1.0 - (1.0 - t) * (1.0 - t)), edge))
    }
}

fn apart(a: [f32; 3], b: [f32; 3]) -> f32 {
    (0..3).map(|j| (a[j] - b[j]).powi(2)).sum::<f32>().sqrt()
}

/// The colours that are only where two others blend, given back to those
/// two: the soft edge a program draws round every shape, a pixel wide, had
/// a colour of its own where there were colours to spare, traced as slivers
/// round the shape and as teeth along its edge. One is told by having next
/// to no pixel with its own on all four sides, being between the two in
/// colour, and lying between them on the picture. A fine line of a colour
/// is kept: it has one other on both its sides, or, a border, is all of one
/// even colour, as no slanted edge's blend is — and is two pixels wide, or not
/// quite between the two: a straight edge that falls between two pixels is a
/// line of one colour as well, exactly so far from the one to the other, and
/// kept for a border it rounded a rectangle into a blob. What tells a border
/// one pixel wide from that is a corner: there a border is its own colour
/// still, where the edge is covered by a part of a part.
fn settle_blends(
    label: &mut [Option<usize>],
    shown: &[Option<[f32; 3]>],
    palette: &[[f32; 3]],
    w: usize,
) {
    let h = label.len() / w.max(1);
    let n = palette.len();
    let (mut all, mut within) = (vec![0usize; n], vec![0usize; n]);
    let at = |label: &[Option<usize>], x: i64, y: i64| {
        (x >= 0 && y >= 0 && x < w as i64 && y < h as i64)
            .then(|| label[y as usize * w + x as usize])
            .flatten()
    };
    for y in 0..h as i64 {
        for x in 0..w as i64 {
            let Some(k) = at(label, x, y) else { continue };
            all[k] += 1;
            let sides = [(1, 0), (-1, 0), (0, 1), (0, -1)];
            within[k] += usize::from(
                sides
                    .iter()
                    .all(|(a, b)| at(label, x + a, y + b) == Some(k)),
            );
        }
    }
    let solid: Vec<bool> = (0..n).map(|k| within[k] * 10 > all[k]).collect();
    // How far each is off the straight way between the two it is between.
    let mut astray = vec![f32::MAX; n];
    // How far a soft edge's corner would be from the edge itself, for those
    // two: a part of a part, short of the part.
    let mut corner = vec![0.0f32; n];
    // Which two solid colours each other one is between, where it is.
    let between: Vec<Vec<(usize, usize)>> = (0..n)
        .map(|k| {
            if solid[k] || within[k] * 20 > all[k] {
                return Vec::new();
            }
            let mut pairs = Vec::new();
            for a in (0..n).filter(|&a| solid[a]) {
                for b in (a + 1..n).filter(|&b| solid[b]) {
                    // As numbers shown, which most programs do, or as light,
                    // which this editor does: read as the first alone, every
                    // edge of its own pictures was a border's colour.
                    for way in [
                        Way::shown(palette[a], palette[b]),
                        Way::light(palette[a], palette[b]),
                    ] {
                        let (t, off) = way.nearest(palette[k]);
                        if !(0.05..0.95).contains(&t) || off >= 24.0 {
                            continue;
                        }
                        if !pairs.contains(&(a, b)) {
                            pairs.push((a, b));
                        }
                        if off < astray[k] {
                            astray[k] = off;
                            corner[k] = way.cornered(t);
                        }
                    }
                }
            }
            pairs
        })
        .collect();
    let before = label.to_vec();
    // The pixels of each lying between its two, and to which each goes.
    let mut going: Vec<Vec<(usize, usize)>> = vec![Vec::new(); n];
    for (i, k) in before.iter().enumerate() {
        let Some(k) = k.filter(|k| !between[*k].is_empty()) else {
            continue;
        };
        let (x, y) = ((i % w) as i64, (i / w) as i64);
        let mut near = vec![false; n];
        for dy in -2..=2 {
            for dx in -2..=2 {
                if let Some(l) = at(&before, x + dx, y + dy) {
                    near[l] = true;
                }
            }
        }
        if let (Some((a, b)), Some(c)) = (
            between[k].iter().find(|(a, b)| near[*a] && near[*b]),
            shown[i],
        ) {
            going[k].push((i, [*a, *b][nearest(&[palette[*a], palette[*b]], c)]));
        }
    }
    // Of each colour, the pixels that are it exactly and go on so.
    let (mut even, mut wide) = (vec![0usize; n], vec![0usize; n]);
    // And its corners: those that are its colour still, and those that are not.
    let (mut kept, mut lost) = (vec![0usize; n], vec![0usize; n]);
    for (i, k) in before.iter().enumerate() {
        let (Some(k), Some(c)) = (k.filter(|k| !going[*k].is_empty()), shown[i]) else {
            continue;
        };
        let off = |a: [f32; 3], b: [f32; 3]| (0..3).all(|j| (a[j] - b[j]).abs() <= 10.0);
        let (x, y) = ((i % w) as i64, (i / w) as i64);
        let alike = (-1..=1)
            .flat_map(|dy| (-1..=1).map(move |dx| (dx, dy)))
            .filter(|d| *d != (0, 0))
            .filter(|(dx, dy)| {
                at(&before, x + dx, y + dy) == Some(k)
                    && shown[(y + dy) as usize * w + (x + dx) as usize].is_some_and(|o| off(o, c))
            })
            .count();
        even[k] += usize::from(off(c, palette[k]) && alike >= 2);
        // (Turning there: a run of two of its own on from it along and down,
        // each of the line's one colour. A corner too close to the line to
        // tell apart says nothing.)
        let line = |dx: i64, dy: i64| {
            let one = |s: i64| {
                (at(&before, x + dx * s, y + dy * s) == Some(k))
                    .then(|| shown[(y + dy * s) as usize * w + (x + dx * s) as usize])
                    .flatten()
            };
            one(1).zip(one(2)).map(|(a, _)| a)
        };
        // (Nor does a crossing: two soft-edged tiles that touch at a corner
        // cover a quarter of its pixel each, the half their edges are.)
        let crossing = [(1, 0), (-1, 0), (0, 1), (0, -1)]
            .iter()
            .all(|(dx, dy)| at(&before, x + dx, y + dy) == Some(k));
        if corner[k] > 9.0 && !crossing {
            let along = line(1, 0).or_else(|| line(-1, 0));
            let down = line(0, 1).or_else(|| line(0, -1));
            if let (Some(p), Some(q)) = (along, down) {
                if apart(p, c).max(apart(q, c)) < corner[k] / 3.0 {
                    kept[k] += 1;
                } else {
                    lost[k] += 1;
                }
            }
        }
        // In a square of four of its own.
        wide[k] += usize::from([(1, 1), (1, -1), (-1, 1), (-1, -1)].iter().any(|(dx, dy)| {
            [(*dx, 0), (0, *dy), (*dx, *dy)]
                .iter()
                .all(|(a, b)| at(&before, x + a, y + b) == Some(k))
        }));
    }
    for (k, pixels) in going.iter().enumerate() {
        if even[k] * 10 >= all[k] * 6
            && (wide[k] * 10 >= all[k] * 6 || astray[k] > 3.0 || kept[k] > lost[k])
        {
            continue;
        }
        // Most of them, or it is a colour that is elsewhere as well.
        if pixels.len() * 10 >= all[k] * 7 {
            pixels.iter().for_each(|(i, to)| label[*i] = Some(*to));
        }
    }
}

/// Twice the signed area of a ring: positive for the way `trace_pixels`
/// winds an outline, negative for a hole.
fn area2(ring: &[[f32; 2]]) -> f32 {
    let n = ring.len();
    (0..n)
        .map(|i| {
            let (a, b) = (ring[i], ring[(i + 1) % n]);
            a[0] * b[1] - b[0] * a[1]
        })
        .sum()
}

fn contains(ring: &[[f32; 2]], p: [f32; 2]) -> bool {
    let mut inside = false;
    let n = ring.len();
    for i in 0..n {
        let (a, b) = (ring[i], ring[(i + n - 1) % n]);
        if (a[1] > p[1]) != (b[1] > p[1])
            && p[0] < (b[0] - a[0]) * (p[1] - a[1]) / (b[1] - a[1]) + a[0]
        {
            inside = !inside;
        }
    }
    inside
}

/// A staircase said as the slope it stands for: on each side of every
/// corner, the middle of the pixel step that meets it — so a slope of
/// steps becomes the slope they stand for. A corner between two runs of
/// three pixels or more is a corner of the drawing rather than a step,
/// and is kept exactly where it is.
///
/// And the straight sides among them, each from where it leaves the bend
/// before it to where it meets the one after: a level run many times as
/// long as the runs next to it, where a circle's longest is five times.
#[allow(clippy::type_complexity)]
fn through_the_steps(ring: &[[f32; 2]]) -> (Vec<[f32; 2]>, Vec<[[f32; 2]; 2]>) {
    let n = ring.len();
    let mut sides = Vec::new();
    let mut out = Vec::with_capacity(n * 2);
    let step = |a: [f32; 2], b: [f32; 2]| {
        let len = (b[0] - a[0]).abs() + (b[1] - a[1]).abs();
        (
            len,
            [(b[0] - a[0]) / len.max(1e-6), (b[1] - a[1]) / len.max(1e-6)],
        )
    };
    for i in 0..n {
        let (prev, here, next) = (ring[(i + n - 1) % n], ring[i], ring[(i + 1) % n]);
        let ((lin, din), (lout, dout)) = (step(prev, here), step(here, next));
        if lin >= 3.0 && lout >= 3.0 {
            out.push(here);
        } else {
            out.push([here[0] - din[0] * 0.5, here[1] - din[1] * 0.5]);
            out.push([here[0] + dout[0] * 0.5, here[1] + dout[1] * 0.5]);
        }
        // The run on from here, and those past the steps at its two ends:
        // none past a real corner, which it reaches.
        let part = |k: usize| step(ring[(i + k) % n], ring[(i + k + 1) % n]);
        let run = |k: usize| part(k).0;
        // Past each end, a bend: two steps the same way, and no nick by a
        // corner or bump along the side, which are laid straight over.
        let bends = |near: usize, far: usize| {
            let ((a, p), (b, q)) = (part(near), part(far));
            a >= 3.0 || (b < 3.0 && p[0] * q[0] + p[1] * q[1] > 0.0)
        };
        let bent = n > 8 && bends(1, 3) && bends(n - 1, n - 3);
        let beside = |step: f32, run: f32| if step >= 3.0 { 0.0 } else { run };
        let (before, after) = (beside(lin, run(n - 2)), beside(run(1), run(2)));
        if bent && lout >= 12.0 && lout > 6.0 * before.max(after) && before + after > 0.0 {
            let at = |d: f32| [here[0] + dout[0] * d, here[1] + dout[1] * d];
            let from = at(before.max(if before > 0.0 { 0.5 } else { 0.0 }));
            let to = at(lout - after.max(if after > 0.0 { 0.5 } else { 0.0 }));
            for p in [from, to] {
                if out.last() != Some(&p) {
                    out.push(p);
                }
            }
            sides.push([from, to]);
        }
    }
    (out, sides)
}

/// The rings of one colour's pixels, as islands with their holes, each
/// outline fitted and every point scaled by `scale`. Anything smaller
/// than `least` square pixels is left out: an island of that size is a
/// speck the colour below covers, a hole of it is filled.
fn islands(rings: &[Vec<[f32; 2]>], least: f32, tolerance: f32, scale: f32) -> Vec<TracedShape> {
    let mut outer: Vec<&Vec<[f32; 2]>> = Vec::new();
    let mut holes: Vec<&Vec<[f32; 2]>> = Vec::new();
    for r in rings {
        let a = area2(r) / 2.0;
        if a.abs() < least {
            continue;
        }
        if a > 0.0 {
            outer.push(r);
        } else {
            holes.push(r);
        }
    }
    let mut held: Vec<Vec<&Vec<[f32; 2]>>> = vec![Vec::new(); outer.len()];
    for hole in holes {
        // The smallest outline that holds it: an island inside a hole in
        // an island is its own island, and its holes are its own.
        let p = hole[0];
        let probe = [p[0] + 0.25, p[1] + 0.25];
        if let Some(k) = (0..outer.len())
            .filter(|&k| contains(outer[k], probe) || contains(outer[k], p))
            .min_by(|a, b| area2(outer[*a]).total_cmp(&area2(outer[*b])))
        {
            held[k].push(hole);
        }
    }
    let scaled = |p: [f32; 2]| [p[0] * scale, p[1] * scale];
    outer
        .iter()
        .zip(held)
        .map(|(ring, holes)| {
            let look = LOOK * tolerance.min(1.0);
            let (points, sides) = through_the_steps(ring);
            let (anchors, handles) =
                crate::fit::fit_looking(&points, &sides, true, tolerance, look);
            TracedShape {
                anchors: anchors.into_iter().map(scaled).collect(),
                handles: handles
                    .into_iter()
                    .map(|h| [h[0] * scale, h[1] * scale, h[2] * scale, h[3] * scale])
                    .collect(),
                holes: holes
                    .into_iter()
                    .map(|h| {
                        // A hole has no handles to be curved by, so it is
                        // its curves said in steps too short to see.
                        let (points, sides) = through_the_steps(h);
                        crate::fit::stepped(&crate::fit::fit_looking(
                            &points, &sides, true, tolerance, look,
                        ))
                        .into_iter()
                        .map(scaled)
                        .collect()
                    })
                    .filter(|h: &Vec<[f32; 2]>| h.len() > 2)
                    .collect(),
            }
        })
        // (One drawn there and back along a line is nothing to see.)
        .filter(|s| s.anchors.len() > 2 || !s.handles.is_empty())
        .collect()
}

/// How far either side of a point of a traced outline the way it goes there
/// is read, in pixels: a few of its steps.
const LOOK: f32 = 5.0;

#[cfg(test)]
mod tests {
    use super::*;

    /// White, a red disc of radius 20 at (24, 24), and a blue frame —
    /// a square with a square hole — at the right.
    fn drawing() -> (Vec<u8>, u32, u32) {
        let (w, h) = (80u32, 48u32);
        let mut px = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                let (fx, fy) = (x as f32 + 0.5 - 24.0, y as f32 + 0.5 - 24.0);
                let disc = fx * fx + fy * fy <= 400.0;
                let frame = (52..76).contains(&x)
                    && (10..34).contains(&y)
                    && !((58..70).contains(&x) && (16..28).contains(&y));
                let c = if disc {
                    [220, 30, 40]
                } else if frame {
                    [20, 40, 200]
                } else {
                    [250, 250, 250]
                };
                px.extend_from_slice(&[c[0], c[1], c[2], 255]);
            }
        }
        (px, w, h)
    }

    /// A disc of any size is a few curves, none of them a straight piece,
    /// and round to within a pixel.
    #[test]
    fn a_disc_is_traced_as_a_few_curves() {
        for r in [8.0f32, 15.0, 30.0, 60.0, 112.0] {
            for (smoothing, by) in [
                (0.75, 0.3),
                (1.0, 0.3),
                (2.0, 0.3),
                (1.0, 0.0),
                (1.0, 0.5),
                (2.0, 0.0),
            ] {
                let side = (r * 3.0) as u32 + 8;
                let middle = (side / 2) as f32 + by;
                let mut px = Vec::new();
                for y in 0..side {
                    for x in 0..side {
                        let d = (x as f32 + 0.5 - middle).hypot(y as f32 + 0.5 - middle);
                        let v = if d <= r { 20 } else { 250 };
                        px.extend([v, v, v, 255]);
                    }
                }
                let traced = trace_picture(&px, side, side, 2, smoothing);
                let disc = &traced.iter().find(|t| t.color == [20; 3]).unwrap().shapes[0];
                let n = disc.anchors.len();
                assert!(n <= 10, "a disc of {r} at {smoothing}: {n} anchors");
                let flat = |h: &&[f32; 4]| h[2] == 0.0 && h[3] == 0.0;
                let flats = disc.handles.iter().filter(flat).count();
                assert_eq!(flats, 0, "a disc of {r} at {smoothing} has flats");
                for i in 0..n {
                    let (a, b) = (disc.anchors[i], disc.anchors[(i + 1) % n]);
                    let (h, k) = (disc.handles[i], disc.handles[(i + 1) % n]);
                    for s in 0..=16 {
                        let t = s as f32 / 16.0;
                        let u = 1.0 - t;
                        let at = |d: usize| {
                            u * u * u * a[d]
                                + 3.0 * u * u * t * (a[d] + h[2 + d])
                                + 3.0 * u * t * t * (b[d] + k[d])
                                + t * t * t * b[d]
                        };
                        let off = ((at(0) - middle).hypot(at(1) - middle) - r).abs();
                        assert!(off < 0.6 + smoothing, "a disc of {r}, {off} off its circle");
                    }
                }
            }
        }
    }

    /// Nor has a badge as a program draws one, its edges blended, a flat at
    /// each of its sides, where its pixels run level for twenty.
    #[test]
    fn a_blended_disc_has_no_flats() {
        let mut px = Vec::new();
        for y in 0..280 {
            for x in 0..280 {
                let d = (x as f32 + 0.5 - 140.0).hypot(y as f32 + 0.5 - 140.0);
                let (red, yellow) = ((112.5 - d).clamp(0.0, 1.0), (60.5 - d).clamp(0.0, 1.0));
                let mix = |g: f32, r: f32, y: f32| {
                    let v = g + (r - g) * red;
                    (v + (y - v) * yellow).round() as u8
                };
                px.extend([
                    mix(255.0, 200.0, 250.0),
                    mix(255.0, 40.0, 220.0),
                    mix(255.0, 40.0, 60.0),
                    255,
                ]);
            }
        }
        for colours in [3, 6] {
            for t in trace_picture(&px, 280, 280, colours, 1.0).iter().skip(1) {
                for s in &t.shapes {
                    assert!(s.anchors.len() <= 10, "{colours}: {:?}", s.anchors);
                    assert!(
                        s.handles.iter().all(|h| h[2] != 0.0 || h[3] != 0.0),
                        "{colours}: a flat in {:?}",
                        s.anchors
                    );
                }
            }
        }
    }

    /// A picture of flat colours by a function of its place.
    fn flat(side: u32, at: impl Fn(f32, f32) -> [u8; 3]) -> Vec<u8> {
        let mut px = Vec::new();
        for y in 0..side {
            for x in 0..side {
                let [r, g, b] = at(x as f32 + 0.5, y as f32 + 0.5);
                px.extend([r, g, b, 255]);
            }
        }
        px
    }

    /// A button's straight sides are straight between its round corners.
    #[test]
    fn a_rounded_rectangle_keeps_its_straight_sides() {
        for (r, smoothing) in [(12.0f32, 0.5), (12.0, 1.0), (24.0, 1.0), (24.0, 2.0)] {
            let px = flat(200, |x, y| {
                let q = |v: f32, half: f32| ((v - 100.0).abs() - half + r).max(0.0);
                let inside = q(x, 80.0).hypot(q(y, 50.0)) <= r;
                if inside {
                    [20, 40, 120]
                } else {
                    [250; 3]
                }
            });
            let traced = trace_picture(&px, 200, 200, 2, smoothing);
            let s = &traced.iter().find(|t| t.color[0] == 20).unwrap().shapes[0];
            let n = s.anchors.len();
            assert!(n <= 16, "{n} anchors");
            let mut long = 0;
            for i in 0..n {
                let (a, b) = (s.anchors[i], s.anchors[(i + 1) % n]);
                let (h, k) = (s.handles[i], s.handles[(i + 1) % n]);
                if (a[0] - b[0]).hypot(a[1] - b[1]) > 40.0 {
                    let level = (a[0] - b[0]).abs() < 1e-3 || (a[1] - b[1]).abs() < 1e-3;
                    assert!(level && h[2] == 0.0 && h[3] == 0.0 && k[0] == 0.0 && k[1] == 0.0);
                    long += 1;
                }
            }
            assert_eq!(long, 4, "corners of {r} at {smoothing}: {:?}", s.anchors);
        }
    }

    /// A border two pixels wide, of a colour between those either side of
    /// it, is a border and no blend of the two.
    #[test]
    fn a_thin_border_of_an_in_between_colour_is_kept() {
        for wide in [1.0f32, 2.0] {
            let px = flat(120, |x, y| {
                let d = (x - 60.0).abs().max((y - 60.0).abs());
                if d < 40.0 {
                    [20, 40, 120]
                } else if d < 40.0 + wide {
                    [150, 165, 200]
                } else {
                    [255; 3]
                }
            });
            let traced = trace_picture(&px, 120, 120, 6, 1.0);
            assert!(
                traced.iter().any(|t| t.color == [150, 165, 200]),
                "the border of {wide}: {:?}",
                traced.iter().map(|t| t.color).collect::<Vec<_>>()
            );
        }
    }

    /// A border one pixel wide, of a colour just between the two it parts,
    /// is kept, and the rules inside it.
    #[test]
    fn a_border_a_pixel_wide_between_its_two_colours_is_kept() {
        let row = |x: usize, y: usize| match (x, y) {
            (x, y) if !(20..106).contains(&x) || !(20..61).contains(&y) => 32,
            (x, y) if (x - 20) % 17 == 0 || y == 20 || y == 60 => 153,
            _ => 255u8,
        };
        let card = |x: usize, y: usize| match (x, y) {
            (x, y) if !(20..106).contains(&x) || !(20..61).contains(&y) => 30,
            (x, y) if x == 20 || x == 105 || y == 20 || y == 60 => 128,
            _ => 255u8,
        };
        for at in [&row as &dyn Fn(usize, usize) -> u8, &card] {
            let px = flat(128, |x, y| [at(x as usize, y as usize); 3]);
            let traced = trace_picture(&px, 128, 128, 6, 1.0);
            assert_eq!(traced.len(), 3, "the ground, the border and the fill");
        }
    }

    /// Tiles whose edges fall half way between two pixels are tiles, though
    /// they touch at their corners.
    #[test]
    fn soft_edged_tiles_that_touch_are_tiles() {
        let px = flat(128, |x, y| {
            // How much of a pixel the even squares of 10.5 cover, from 8.
            let part = |p: f32| {
                let at = p.floor() - 8.0;
                let next = ((at / 10.5).floor() + 1.0) * 10.5;
                let first = (next - at).min(1.0);
                (((at / 10.5).floor() as i32).rem_euclid(2), first)
            };
            let ((i, a), (j, b)) = (part(x), part(y));
            let on = |i: i32, j: i32| f32::from(u8::from((i + j) % 2 == 0));
            let c = a * b * on(i, j)
                + (1.0 - a) * b * on(i + 1, j)
                + a * (1.0 - b) * on(i, j + 1)
                + (1.0 - a) * (1.0 - b) * on(i + 1, j + 1);
            let inside = (8.0..92.0).contains(&x.floor()) && (8.0..92.0).contains(&y.floor());
            [if inside {
                (255.0 * (1.0 - c)).round() as u8
            } else {
                255
            }; 3]
        });
        let traced = trace_picture(&px, 128, 128, 6, 1.0);
        assert_eq!(traced.len(), 2, "the ground and the tiles");
        assert_eq!(traced[1].shapes.len(), 32);
        for s in &traced[1].shapes {
            assert_eq!(s.anchors.len(), 4, "{:?}", s.anchors);
        }
    }

    /// A rectangle whose edges fall between two pixels is a rectangle.
    #[test]
    fn a_soft_edged_rectangle_has_four_corners() {
        for (w, h, light) in [
            (50.25f32, 40.0f32, false),
            (50.5, 40.0, false),
            (50.3, 40.7, false),
            (20.4, 12.4, false),
            (50.25, 40.0, true),
            (50.5, 40.0, true),
            (50.3, 40.7, true),
            (20.4, 12.4, true),
        ] {
            let px = flat(128, |x, y| {
                let on = |p: f32, a: f32, b: f32| {
                    let p = p.floor();
                    ((p + 1.0).min(b) - p.max(a)).clamp(0.0, 1.0)
                };
                let c = on(x, 40.0, 40.0 + w) * on(y, 30.0, 30.0 + h);
                [126.0f32, 50.0, 153.0].map(|v| {
                    if light {
                        // As this editor blends, which is by the light.
                        let v = chitrakar_color::srgb_to_linear(v / 255.0);
                        let shown = chitrakar_color::linear_to_srgb(1.0 + (v - 1.0) * c);
                        (shown * 255.0).round() as u8
                    } else {
                        (255.0 + (v - 255.0) * c).round() as u8
                    }
                })
            });
            let traced = trace_picture(&px, 128, 128, 6, 1.0);
            assert_eq!(traced.len(), 2, "{w} by {h}: the ground and it");
            let s = &traced[1].shapes[0];
            assert_eq!(s.anchors.len(), 4, "{w} by {h}: {:?}", s.anchors);
            assert!(s.handles.iter().flatten().all(|v| v.abs() < 1e-3));
        }
    }

    /// A round hole is as round, though it has no handles to be curved by.
    #[test]
    fn a_round_hole_is_traced_round() {
        let mut px = Vec::new();
        for y in 0..240 {
            for x in 0..240 {
                let d = (x as f32 + 0.5 - 120.0).hypot(y as f32 + 0.5 - 120.0);
                let v = if d <= 112.0 { 20 } else { 250 };
                px.extend([v, v, v, 255]);
            }
        }
        // The disc is most of the page, so it is the ground, and what is
        // round it is laid over it with a hole.
        let traced = trace_picture(&px, 240, 240, 2, 1.0);
        let round = &traced.iter().find(|t| t.color == [250; 3]).unwrap().shapes[0];
        let hole = &round.holes[0];
        for (i, a) in hole.iter().enumerate() {
            let b = hole[(i + 1) % hole.len()];
            for t in [0.0, 0.5] {
                let (x, y) = (a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t);
                let off = ((x - 120.0).hypot(y - 120.0) - 112.0).abs();
                assert!(off < 1.0, "{off} off its circle at {x}, {y}");
            }
        }
    }

    #[test]
    fn a_drawing_comes_back_as_its_shapes() {
        let (px, w, h) = drawing();
        let traced = trace_picture(&px, w, h, 3, 1.0);
        let colours: Vec<[u8; 3]> = traced.iter().map(|t| t.color).collect();
        assert_eq!(colours.len(), 3, "three colours: {colours:?}");
        assert_eq!(colours[0], [250, 250, 250], "the ground is at the bottom");
        let red = traced.iter().find(|t| t.color == [220, 30, 40]).unwrap();
        let blue = traced.iter().find(|t| t.color == [20, 40, 200]).unwrap();
        // The disc is a few curves rather than a staircase, and every
        // anchor is on its circle. Red is laid under blue, so it runs on
        // under the frame as well: a second island, the frame's outline.
        assert_eq!(red.shapes.len(), 2, "the disc, and under the frame");
        let disc = red
            .shapes
            .iter()
            .find(|s| s.anchors.iter().all(|p| p[0] < 48.0))
            .unwrap();
        assert!(
            disc.anchors.len() <= 16 && !disc.handles.is_empty(),
            "a circle in a few curves: {} anchors",
            disc.anchors.len()
        );
        for p in &disc.anchors {
            let r = ((p[0] - 24.0).powi(2) + (p[1] - 24.0).powi(2)).sqrt();
            assert!((r - 20.0).abs() < 1.2, "{p:?} is {r} from the centre");
        }
        // The frame, which is not the ground's colour and is drawn over
        // it, keeps its hole — and its corners stay corners.
        assert_eq!(blue.shapes.len(), 1);
        let frame = &blue.shapes[0];
        assert_eq!(frame.holes.len(), 1, "the frame keeps its hole");
        assert!(
            frame.anchors.len() == 4 && frame.holes[0].len() == 4,
            "a square is its four corners, outside and in: {:?} and {:?}",
            frame.anchors,
            frame.holes[0]
        );
        assert!(
            frame.anchors.contains(&[52.0, 10.0]) && frame.holes[0].contains(&[58.0, 16.0]),
            "exactly where they were: {:?} / {:?}",
            frame.anchors,
            frame.holes[0]
        );
        // The ground lies under everything, so it is the whole picture
        // and has no holes where the others sit on it.
        let ground = &traced[0].shapes;
        assert_eq!(ground.len(), 1);
        assert!(
            ground[0].holes.is_empty(),
            "stacked: no hole under the disc"
        );
    }

    #[test]
    fn grain_does_not_come_out_as_specks() {
        let (mut px, w, h) = drawing();
        let mut seed = 0x1234_5678u32;
        for p in px.chunks_exact_mut(4) {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            // One pixel in twelve a stray colour from the drawing.
            if seed.is_multiple_of(12) {
                let c = [[220, 30, 40], [20, 40, 200], [250, 250, 250]][(seed >> 8) as usize % 3];
                p[..3].copy_from_slice(&c);
            }
        }
        let traced = trace_picture(&px, w, h, 3, 1.0);
        let shapes: usize = traced.iter().map(|t| t.shapes.len()).sum();
        assert!(
            shapes <= 4,
            "the drawing's shapes and no confetti: {shapes}"
        );
        // And a stray pixel against an edge is given to what is round it
        // rather than left as a bump: the frame is still a square.
        let blue = traced
            .iter()
            .find(|t| t.color[2] > 150 && t.color[0] < 100)
            .unwrap();
        assert!(
            blue.shapes[0].anchors.len() <= 5,
            "the frame is still four corners: {}",
            blue.shapes[0].anchors.len()
        );
    }

    #[test]
    fn a_big_picture_is_traced_smaller_and_brought_back_to_size() {
        // Twice the side a trace is taken at: averaged down by two, and
        // the shapes given back at the picture's own size.
        let (w, h) = (TRACE_SIDE * 2, 64);
        let mut px = vec![255u8; (w * h * 4) as usize];
        for y in 16..48 {
            for x in 600..1400 {
                let i = ((y * w + x) * 4) as usize;
                px[i..i + 3].copy_from_slice(&[0, 0, 0]);
            }
        }
        let traced = trace_picture(&px, w, h, 2, 1.0);
        let bar = &traced[1].shapes[0];
        let xs: Vec<f32> = bar.anchors.iter().map(|p| p[0]).collect();
        let (lo, hi) = (
            xs.iter().cloned().fold(f32::MAX, f32::min),
            xs.iter().cloned().fold(f32::MIN, f32::max),
        );
        assert!(
            (lo - 600.0).abs() < 3.0 && (hi - 1400.0).abs() < 3.0,
            "the bar spans 600..1400: {lo}..{hi}"
        );
        // Nothing covered, nothing traced.
        assert!(trace_picture(&vec![0u8; 16 * 16 * 4], 16, 16, 4, 1.0).is_empty());
    }
}
