//! Smoothing that stops at edges: a bilateral filter, one axis at a time.
//!
//! Each pixel becomes a weighted average of the pixels beside it — along
//! its row in the first pass, down its column of what that left in the
//! second. A neighbour weighs by how near it is, a Gaussian of half the
//! radius, times how alike it looks: one when its shown colour is the
//! pixel's own, falling straight to nothing once any channel is
//! `threshold` apart. Likeness is judged in the display encoding, which
//! is where a person sees two colours as near or far — a threshold in
//! linear light would call every pair of shadows alike and every pair of
//! highlights different.
//!
//! The second renderer runs the same two passes with the same weights,
//! so this is the reference it is held to.

use crate::HiLo;
use chitrakar_color::{linear_to_srgb, LinearRgba};

/// What a pixel shows: its straight colour in the display encoding,
/// held to 0..1, and its alpha. Nothing for a pixel with nothing in it.
fn shown(px: LinearRgba) -> [f32; 4] {
    if px.a <= 0.0 {
        return [0.0; 4];
    }
    let s = |c: f32| linear_to_srgb((c / px.a).clamp(0.0, 1.0));
    [s(px.r), s(px.g), s(px.b), px.a]
}

/// The weight of a neighbour `k` pixels off, by distance alone.
pub fn nearness(k: i32, radius: usize) -> f32 {
    let sigma = (radius as f32 / 2.0).hi(0.5);
    (-((k * k) as f32) / (2.0 * sigma * sigma)).exp()
}

/// The weight of a neighbour by likeness alone: one for the same shown
/// colour, nothing at `threshold` apart or more.
pub fn likeness(a: [f32; 4], b: [f32; 4], threshold: f32) -> f32 {
    let d = (0..4).map(|i| (a[i] - b[i]).abs()).fold(0.0f32, HiLo::hi);
    (1.0 - d / threshold).hi(0.0)
}

/// A row's planes: what is averaged (red, green, blue, alpha) and what is
/// compared (`shown`), each its own list, so that the compiler works several
/// pixels at once.
type Planes = [Vec<f32>; 8];

fn planes(row: impl Iterator<Item = LinearRgba>, into: &mut Planes) {
    into.iter_mut().for_each(Vec::clear);
    for p in row {
        let s = shown(p);
        for (plane, v) in into
            .iter_mut()
            .zip([p.r, p.g, p.b, p.a, s[0], s[1], s[2], s[3]])
        {
            plane.push(v);
        }
    }
}

/// `near` of each of `theirs` from `at` on, by how alike it looks to the pixel
/// of `ours`, added to that pixel's sums: a whole row of one distance at a
/// time, which is each pixel's own neighbours in the order they always were.
fn add(
    ours: [&[f32]; 4],
    theirs: &Planes,
    at: usize,
    near: f32,
    threshold: f32,
    sums: &mut Planes,
) {
    let w = ours[0].len();
    let [o0, o1, o2, o3] = ours.map(|p| &p[..w]);
    let [r, g, b, a, t0, t1, t2, t3] = std::array::from_fn(|i| &theirs[i][at..at + w]);
    let [sr, sg, sb, sa, st, ..] = sums;
    let (sr, sg, sb) = (&mut sr[..w], &mut sg[..w], &mut sb[..w]);
    let (sa, st) = (&mut sa[..w], &mut st[..w]);
    for i in 0..w {
        let d = 0.0f32
            .hi((o0[i] - t0[i]).abs())
            .hi((o1[i] - t1[i]).abs())
            .hi((o2[i] - t2[i]).abs())
            .hi((o3[i] - t3[i]).abs());
        let weight = near * (1.0 - d / threshold).hi(0.0);
        sr[i] += weight * r[i];
        sg[i] += weight * g[i];
        sb[i] += weight * b[i];
        sa[i] += weight * a[i];
        st[i] += weight;
    }
}

/// One pass along rows (or columns): every pixel the weighted average of
/// the `radius` each side of it, reads past the edge held at the edge.
fn pass(
    src: &[LinearRgba],
    w: usize,
    h: usize,
    radius: usize,
    threshold: f32,
    vertical: bool,
) -> Vec<LinearRgba> {
    let near: Vec<f32> = (0..=radius as i32).map(|k| nearness(k, radius)).collect();
    let n = 2 * radius + 1;
    let mut out = Vec::with_capacity(src.len());
    let mut sums: Planes = std::array::from_fn(|_| vec![0.0; w]);
    let mut row: Planes = Default::default();
    // Down the columns, the rows within reach of this one, each made once.
    let mut kept: Vec<(usize, Planes)> = if vertical {
        (0..n).map(|_| (usize::MAX, Planes::default())).collect()
    } else {
        Vec::new()
    };
    let line = |y: usize| src[y * w..(y + 1) * w].iter().copied();
    for y in 0..h {
        sums.iter_mut().for_each(|s| s.fill(0.0));
        if vertical {
            let within = |k: usize| (y + k).saturating_sub(radius).min(h - 1);
            for k in 0..n {
                let j = within(k);
                if kept[j % n].0 != j {
                    planes(line(j), &mut kept[j % n].1);
                    kept[j % n].0 = j;
                }
            }
            let ours: [&[f32]; 4] = std::array::from_fn(|i| &kept[y % n].1[4 + i][..]);
            for k in 0..n {
                let by = near[k.abs_diff(radius)];
                add(ours, &kept[within(k) % n].1, 0, by, threshold, &mut sums);
            }
        } else {
            let (first, last) = (src[y * w], src[y * w + w - 1]);
            let past = |p| std::iter::repeat_n(p, radius);
            planes(past(first).chain(line(y)).chain(past(last)), &mut row);
            let ours: [&[f32]; 4] = std::array::from_fn(|i| &row[4 + i][radius..radius + w]);
            for k in 0..n {
                add(
                    ours,
                    &row,
                    k,
                    near[k.abs_diff(radius)],
                    threshold,
                    &mut sums,
                );
            }
        }
        out.extend((0..w).map(|x| {
            // The pixel itself always counts, fully, so there is always
            // something to divide by.
            let t = sums[4][x].hi(1e-6);
            LinearRgba {
                r: sums[0][x] / t,
                g: sums[1][x] / t,
                b: sums[2][x] / t,
                a: sums[3][x] / t,
            }
        }));
    }
    out
}

/// The filter over a `w` by `h` picture: along the rows, then down the
/// columns. A radius of nothing, or a threshold of nothing, is the
/// picture as it was.
pub fn surface_blur(
    original: &[LinearRgba],
    w: usize,
    h: usize,
    radius: usize,
    threshold: f32,
) -> Vec<LinearRgba> {
    if radius == 0 || threshold <= 0.0 || w == 0 || h == 0 {
        return original.to_vec();
    }
    let across = pass(original, w, h, radius, threshold, false);
    pass(&across, w, h, radius, threshold, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pass as it is written down: each pixel by itself. What the rows
    /// worked out together are held to, bit for bit.
    fn pass_plainly(
        src: &[LinearRgba],
        w: usize,
        h: usize,
        radius: usize,
        threshold: f32,
        vertical: bool,
    ) -> Vec<LinearRgba> {
        let looks: Vec<[f32; 4]> = src.iter().map(|p| shown(*p)).collect();
        let near: Vec<f32> = (0..=radius as i32).map(|k| nearness(k, radius)).collect();
        let r = radius as i32;
        let mut out = Vec::with_capacity(src.len());
        for y in 0..h {
            for x in 0..w {
                let i = y * w + x;
                let c = looks[i];
                let (mut sum, mut total) = (LinearRgba::TRANSPARENT, 0.0f32);
                for k in -r..=r {
                    let j = if vertical {
                        (y as i32 + k).clamp(0, h as i32 - 1) as usize * w + x
                    } else {
                        y * w + (x as i32 + k).clamp(0, w as i32 - 1) as usize
                    };
                    let weight = near[k.unsigned_abs() as usize] * likeness(c, looks[j], threshold);
                    let p = src[j];
                    sum.r += weight * p.r;
                    sum.g += weight * p.g;
                    sum.b += weight * p.b;
                    sum.a += weight * p.a;
                    total += weight;
                }
                // The pixel itself always counts, fully, so there is always
                // something to divide by.
                let t = total.hi(1e-6);
                out.push(LinearRgba {
                    r: sum.r / t,
                    g: sum.g / t,
                    b: sum.b / t,
                    a: sum.a / t,
                });
            }
        }
        out
    }

    #[test]
    fn rows_at_once_are_the_pixels_one_by_one() {
        let mut seed = 7u32;
        let mut next = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1 << 24) as f32
        };
        for (w, h) in [(1, 1), (7, 3), (3, 9), (40, 23)] {
            let px: Vec<LinearRgba> = (0..w * h)
                .map(|_| {
                    let a = if next() < 0.2 { 0.0 } else { next() };
                    LinearRgba {
                        r: next() * a,
                        g: next() * a,
                        b: next() * a * 1.5,
                        a,
                    }
                })
                .collect();
            for radius in [1, 2, 5, 30] {
                for vertical in [false, true] {
                    let bits = |v: Vec<LinearRgba>| -> Vec<[u32; 4]> {
                        v.iter()
                            .map(|p| [p.r, p.g, p.b, p.a].map(f32::to_bits))
                            .collect()
                    };
                    assert!(
                        bits(pass(&px, w, h, radius, 0.3, vertical))
                            == bits(pass_plainly(&px, w, h, radius, 0.3, vertical)),
                        "{w}x{h} by {radius}, down the columns: {vertical}"
                    );
                }
            }
        }
    }
}
