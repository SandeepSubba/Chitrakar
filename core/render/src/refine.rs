//! The edge of a cut-out worked out again from the photograph.
//!
//! A mask made by a wand, a subject pick or a hand ends in a line, and hair,
//! fur and leaves do not: the line cuts them off or takes in what is between
//! them. Within a reach of the edge what is kept is worked out afresh, by how
//! like each pixel is to what is kept beside it and to what is not (He, Sun
//! and Tang's guided filter, the photograph's three channels guiding), and the
//! light of the old background that shines through a strand is taken out of
//! its colour, so that it does not come along to the new one.

use chitrakar_color::{linear_to_srgb, srgb_to_linear};

/// A plane's box means, `r` to each side, the edges taken as they are.
fn boxed(src: &[f32], w: usize, h: usize, r: usize) -> Vec<f32> {
    let mut tmp = vec![0f32; w * h];
    for (row, out) in src.chunks_exact(w).zip(tmp.chunks_exact_mut(w)) {
        let mut sum: f64 = row[..r.min(w)].iter().map(|v| f64::from(*v)).sum();
        let mut n = r.min(w);
        for (x, o) in out.iter_mut().enumerate() {
            if x + r < w {
                sum += f64::from(row[x + r]);
                n += 1;
            }
            if x > r {
                sum -= f64::from(row[x - r - 1]);
                n -= 1;
            }
            *o = (sum / n as f64) as f32;
        }
    }
    let mut out = vec![0f32; w * h];
    let mut sums = vec![0f64; w];
    let mut n = r.min(h);
    for row in tmp.chunks_exact(w).take(n) {
        sums.iter_mut()
            .zip(row)
            .for_each(|(s, v)| *s += f64::from(*v));
    }
    for y in 0..h {
        if y + r < h {
            let row = &tmp[(y + r) * w..][..w];
            sums.iter_mut()
                .zip(row)
                .for_each(|(s, v)| *s += f64::from(*v));
            n += 1;
        }
        if y > r {
            let row = &tmp[(y - r - 1) * w..][..w];
            sums.iter_mut()
                .zip(row)
                .for_each(|(s, v)| *s -= f64::from(*v));
            n -= 1;
        }
        for (o, s) in out[y * w..][..w].iter_mut().zip(&sums) {
            *o = (*s / n as f64) as f32;
        }
    }
    out
}

/// A plane at one `s`th of its size, each cell the mean of what it is over.
fn lessened(at: impl Fn(usize, usize) -> f32, w: usize, h: usize, s: usize) -> Vec<f32> {
    let (sw, sh) = (w.div_ceil(s), h.div_ceil(s));
    let mut out = Vec::with_capacity(sw * sh);
    for y in 0..sh {
        for x in 0..sw {
            let (mut sum, mut n) = (0f32, 0f32);
            for v in y * s..((y + 1) * s).min(h) {
                for u in x * s..((x + 1) * s).min(w) {
                    sum += at(u, v);
                    n += 1.0;
                }
            }
            out.push(sum / n);
        }
    }
    out
}

/// A small plane read between its cells at a pixel of the whole.
struct Between {
    at: [usize; 4],
    by: [f32; 4],
}

impl Between {
    fn new(x: usize, y: usize, s: usize, sw: usize, sh: usize) -> Self {
        let of = |v: usize, n: usize| {
            let p = ((v as f32 + 0.5) / s as f32 - 0.5).max(0.0);
            let i = (p as usize).min(n - 1);
            (i, (i + 1).min(n - 1), (p - i as f32).clamp(0.0, 1.0))
        };
        let ((x0, x1, fx), (y0, y1, fy)) = (of(x, sw), of(y, sh));
        Self {
            at: [y0 * sw + x0, y0 * sw + x1, y1 * sw + x0, y1 * sw + x1],
            by: [
                (1.0 - fx) * (1.0 - fy),
                fx * (1.0 - fy),
                (1.0 - fx) * fy,
                fx * fy,
            ],
        }
    }

    fn read(&self, plane: &[f32]) -> f32 {
        (0..4).map(|i| plane[self.at[i]] * self.by[i]).sum()
    }
}

/// How much of each pixel of `rgba` is kept, worked out again within about
/// `reach` pixels of where `keep` (its part of one, a pixel each) gives way.
pub fn refined(rgba: &[u8], keep: &[f32], w: usize, h: usize, reach: f32) -> Vec<f32> {
    let mut out = keep.to_vec();
    if w < 3 || h < 3 || keep.len() < w * h || rgba.len() < w * h * 4 {
        return out;
    }
    let reach = reach.clamp(1.0, 250.0);
    let s = ((reach / 5.0) as usize).clamp(1, 16);
    let r = ((reach / s as f32).round() as usize).max(1);
    let (sw, sh) = (w.div_ceil(s), h.div_ceil(s));
    let colour = |k: usize| lessened(|x, y| f32::from(rgba[(y * w + x) * 4 + k]) / 255.0, w, h, s);
    let i = [colour(0), colour(1), colour(2)];
    let p = lessened(|x, y| keep[y * w + x], w, h, s);
    let mean = |a: &[f32]| boxed(a, sw, sh, r);
    let product = |a: &[f32], b: &[f32]| -> Vec<f32> {
        let of: Vec<f32> = a.iter().zip(b).map(|(a, b)| a * b).collect();
        mean(&of)
    };
    let mi = [mean(&i[0]), mean(&i[1]), mean(&i[2])];
    let pairs = [(0, 0), (0, 1), (0, 2), (1, 1), (1, 2), (2, 2)];
    let ii = pairs.map(|(a, b)| product(&i[a], &i[b]));
    let n = sw * sh;
    const EASE: f32 = 4e-5;
    // For each window the plane of colours that best tells what is kept in it.
    let planes = |p: &[f32]| {
        let mp = mean(p);
        let ip = [product(&i[0], p), product(&i[1], p), product(&i[2], p)];
        let mut a = [vec![0f32; n], vec![0f32; n], vec![0f32; n]];
        let mut b = vec![0f32; n];
        for c in 0..n {
            let m = [mi[0][c], mi[1][c], mi[2][c]];
            let v = |k: usize| ii[k][c] - m[pairs[k].0] * m[pairs[k].1];
            let (xx, xy, xz) = (v(0) + EASE, v(1), v(2));
            let (yy, yz, zz) = (v(3) + EASE, v(4), v(5) + EASE);
            let cov = [0, 1, 2].map(|k| ip[k][c] - m[k] * mp[c]);
            let (c0, c1, c2) = (yy * zz - yz * yz, xz * yz - xy * zz, xy * yz - xz * yy);
            let det = xx * c0 + xy * c1 + xz * c2;
            let by = if det.abs() > 1e-20 {
                [
                    c0 * cov[0] + c1 * cov[1] + c2 * cov[2],
                    c1 * cov[0] + (xx * zz - xz * xz) * cov[1] + (xy * xz - xx * yz) * cov[2],
                    c2 * cov[0] + (xy * xz - xx * yz) * cov[1] + (xx * yy - xy * xy) * cov[2],
                ]
                .map(|v| v / det)
            } else {
                [0.0; 3]
            };
            for k in 0..3 {
                a[k][c] = by[k];
            }
            b[c] = mp[c] - (0..3).map(|k| by[k] * m[k]).sum::<f32>();
        }
        (a.map(|a| mean(&a)), mean(&b), mp)
    };
    let sureness = |told: f32| ((told - 0.08) / 0.8).clamp(0.0, 1.0);
    // Twice over: the strands past the edge are said by the mask to be no
    // part of the figure though they are of its colour, which makes the whole
    // of it doubted; with what the first look finds they are of it.
    let (a, b, near) = planes(&p);
    let found: Vec<f32> = (0..n)
        .map(|c| {
            let edge = (near[c].min(1.0 - near[c]) / 0.02).clamp(0.0, 1.0);
            let told = sureness(b[c] + (0..3).map(|k| a[k][c] * i[k][c]).sum::<f32>());
            p[c] + (told - p[c]) * edge
        })
        .collect();
    let (a, b, _) = planes(&found);
    let mp = near;
    for y in 0..h {
        for x in 0..w {
            let from = Between::new(x, y, s, sw, sh);
            // Where all that is round it is kept, or none, so it stays.
            let near = from.read(&mp);
            let edge = (near.min(1.0 - near) / 0.02).clamp(0.0, 1.0);
            if edge <= 0.0 {
                continue;
            }
            let px = &rgba[(y * w + x) * 4..][..3];
            let told: f32 = from.read(&b)
                + (0..3)
                    .map(|k| from.read(&a[k]) * f32::from(px[k]) / 255.0)
                    .sum::<f32>();
            let told = sureness(told);
            let own = &mut out[y * w + x];
            *own += (told - *own) * edge;
        }
    }
    out
}

/// The colours of what is kept, without the old background's in them: `keep`
/// says how much of each pixel is the figure. Pixels wholly the one or the
/// other stay as they are.
pub fn cleaned(rgba: &[u8], keep: &[f32], w: usize, h: usize, reach: f32) -> Vec<u8> {
    let mut out = rgba.to_vec();
    if w < 3 || h < 3 || keep.len() < w * h || rgba.len() < w * h * 4 {
        return out;
    }
    let s = ((reach / 4.0) as usize).clamp(1, 16);
    let (sw, sh) = (w.div_ceil(s), h.div_ceil(s));
    let light: Vec<f32> = (0..256).map(|v| srgb_to_linear(v as f32 / 255.0)).collect();
    // What is surely the figure and what is surely not, each spread out into
    // where it is neither.
    let sure = |of: &dyn Fn(f32) -> f32| -> [Vec<f32>; 4] {
        let weight = |x: usize, y: usize| of(keep[y * w + x]);
        let plane = |k: usize| {
            lessened(
                |x, y| light[rgba[(y * w + x) * 4 + k] as usize] * weight(x, y),
                w,
                h,
                s,
            )
        };
        spread_out(
            [plane(0), plane(1), plane(2), lessened(weight, w, h, s)],
            sw,
            sh,
        )
    };
    let figure = sure(&|a| ((a - 0.9) / 0.1).clamp(0.0, 1.0));
    let ground = sure(&|a| ((0.1 - a) / 0.1).clamp(0.0, 1.0));
    for y in 0..h {
        for x in 0..w {
            let at = y * w + x;
            let a = keep[at];
            if !(0.004..0.996).contains(&a) {
                continue;
            }
            let from = Between::new(x, y, s, sw, sh);
            let read =
                |of: &[Vec<f32>; 4], k: usize| from.read(&of[k]) / from.read(&of[3]).max(1e-6);
            for k in 0..3 {
                let own = light[rgba[at * 4 + k] as usize];
                let (f, b) = (read(&figure, k), read(&ground, k));
                // The pixel less the ground's part in it, as far as there is
                // enough of the figure in it to tell by.
                // It takes the colour towards the figure's and never past it:
                // dark hair holds less light than a doubt of a tenth takes out
                // of it, and went black, or red on green.
                let told = (own - (1.0 - a) * b) / a.max(0.15);
                let told = told.clamp(own.min(f), own.max(f));
                let sure = (a / 0.6).min(1.0);
                let v = f + (told - f) * sure;
                out[at * 4 + k] = (linear_to_srgb(v) * 255.0).round() as u8;
            }
        }
    }
    out
}

/// Sums and their weight spread into where there is none, each cell's own
/// kept: taken together by twos up to the whole, and from there down again.
fn spread_out(from: [Vec<f32>; 4], w: usize, h: usize) -> [Vec<f32>; 4] {
    if w == 1 && h == 1 {
        return from;
    }
    let (hw, hh) = (w.div_ceil(2), h.div_ceil(2));
    let less = std::array::from_fn(|k| lessened(|x, y| from[k][y * w + x], w, h, 2));
    let whole = spread_out(less, hw, hh);
    let mut out = from;
    for y in 0..h {
        for x in 0..w {
            let at = y * w + x;
            let own = out[3][at].min(1.0);
            if own >= 1.0 {
                continue;
            }
            let from = Between::new(x, y, 2, hw, hh);
            let weight = from.read(&whole[3]).max(1e-6);
            for (k, plane) in out.iter_mut().enumerate() {
                plane[at] += from.read(&whole[k]) / weight * (1.0 - own);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The body of the hair, inside of the edge, stays whole and its colour:
    /// brown on green, dark on white, fair on blue, all with grain.
    #[test]
    fn the_hair_inside_the_edge_stays_as_it_is() {
        let (w, h) = (300usize, 260usize);
        for (hair, ground) in [
            ([84.0f32, 54.0, 34.0], [60.0f32, 160.0, 70.0]),
            ([45.0, 31.0, 23.0], [245.0, 245.0, 245.0]),
            ([205.0, 170.0, 110.0], [60.0, 90.0, 170.0]),
        ] {
            let deep = |x: usize, y: usize| 80.0 - (x as f32 - 150.0).hypot(y as f32 - 150.0);
            let strand = |x: usize, y: usize| {
                x * 7 % 23 < 4 && (45..150).contains(&y) && (90..210).contains(&x)
            };
            let mut seed = 7u32;
            let mut rgba = Vec::with_capacity(w * h * 4);
            for i in 0..w * h {
                let (x, y) = (i % w, i / w);
                let a =
                    (deep(x, y) + 0.5)
                        .clamp(0.0, 1.0)
                        .max(if strand(x, y) { 1.0 } else { 0.0 });
                // Hair is lighter and darker in streaks, and there is grain.
                let streak = 1.0 + 0.25 * ((x as f32 * 0.9).sin() * (x as f32 * 0.37).cos());
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let grain = ((seed >> 16) % 13) as f32 - 6.0;
                for k in 0..3 {
                    let v = srgb_to_linear((hair[k] * streak / 255.0).min(1.0)) * a
                        + srgb_to_linear(ground[k] / 255.0) * (1.0 - a);
                    rgba.push((linear_to_srgb(v) * 255.0 + grain).clamp(0.0, 255.0) as u8);
                }
                rgba.push(255);
            }
            let cut: Vec<f32> = (0..w * h)
                .map(|i| (deep(i % w, i / w) - 3.0).clamp(0.0, 1.0))
                .collect();
            for reach in [12.0, 30.0, 60.0] {
                let kept = refined(&rgba, &cut, w, h, reach);
                let clean = cleaned(&rgba, &kept, w, h, reach);
                let (mut n, mut doubt, mut moved, mut off) = (0f32, 0f32, 0f32, 0u8);
                for i in (0..w * h).filter(|i| deep(i % w, i / w) > 6.0) {
                    n += 1.0;
                    doubt += 1.0 - kept[i];
                    let by = (0..3)
                        .map(|k| clean[i * 4 + k].abs_diff(rgba[i * 4 + k]))
                        .max()
                        .unwrap();
                    moved += f32::from(by);
                    off = off.max(by);
                }
                let (doubt, moved) = (doubt / n, moved / n);
                eprintln!("{hair:?} {reach}: {doubt} {moved} {off}");
                assert!(
                    doubt < 0.02 && moved < 1.0 && off < 40,
                    "{hair:?} {reach}: {doubt} {moved} {off}"
                );
            }
        }
    }

    /// Strands standing out of a head, on a green ground: a mask that ends at
    /// the head's round takes in none of them; worked out again it has them,
    /// and not the green between, and their colour is their own.
    #[test]
    fn strands_past_the_edge_are_kept_and_not_the_ground_between() {
        let (w, h) = (240usize, 240usize);
        let head = |x: usize, y: usize| {
            ((x as f32 - 120.0).hypot(y as f32 - 150.0) - 60.0).clamp(-0.5, 0.5)
        };
        // How much of a pixel is hair or head.
        let truth = |x: usize, y: usize| {
            let strand = x % 12 < 3 && (70..150).contains(&y) && (70..170).contains(&x);
            (0.5 - head(x, y)).max(if strand { 1.0 } else { 0.0 })
        };
        let (dark, green) = ([60.0f32, 40.0, 30.0], [70.0f32, 170.0, 80.0]);
        let mut rgba = Vec::with_capacity(w * h * 4);
        for i in 0..w * h {
            let a = truth(i % w, i / w);
            for k in 0..3 {
                let v = srgb_to_linear(dark[k] / 255.0) * a
                    + srgb_to_linear(green[k] / 255.0) * (1.0 - a);
                // (Grain, which every photograph has.)
                let grain = ((i * 7919 + k * 104_729) % 7) as f32 - 3.0;
                rgba.push((linear_to_srgb(v) * 255.0 + grain).clamp(0.0, 255.0) as u8);
            }
            rgba.push(255);
        }
        let cut: Vec<f32> = (0..w * h).map(|i| 0.5 - head(i % w, i / w)).collect();
        let kept = refined(&rgba, &cut, w, h, 24.0);
        let at = |x: usize, y: usize| kept[y * w + x];
        // Eight pixels above the head's round, on a strand and between two.
        let (on, between) = (at(121, 83), at(127, 83));
        assert!(
            on > 0.6 && between < 0.1,
            "{on} on a strand, {between} beside"
        );
        // Far from the edge nothing is changed.
        assert_eq!((at(120, 150), at(10, 10)), (1.0, 0.0));
        let clean = cleaned(&rgba, &cut, w, h, 12.0);
        for i in (0..w * h).filter(|i| (0.3..0.95).contains(&cut[*i])) {
            // (On the round itself, where no strand is.)
            if (70..170).contains(&(i % w)) {
                continue;
            }
            let p = &clean[i * 4..][..3];
            assert!(p[1] < 90, "no green left at {}, {}: {p:?}", i % w, i / w);
        }
    }
}
