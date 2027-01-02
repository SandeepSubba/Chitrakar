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
    told_within(rgba, keep, None, w, h, reach)
}

/// [`refined`], or with `open` (how far each pixel is anybody's guess) worked
/// out where that says and nowhere else, however far the edge is.
fn told_within(
    rgba: &[u8],
    keep: &[f32],
    open: Option<&[f32]>,
    w: usize,
    h: usize,
    reach: f32,
) -> Vec<f32> {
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
    let opened = open.map(|open| lessened(|x, y| open[y * w + x], w, h, s));
    let found: Vec<f32> = (0..n)
        .map(|c| {
            let edge = match &opened {
                Some(open) => open[c],
                None => (near[c].min(1.0 - near[c]) / 0.02).clamp(0.0, 1.0),
            };
            let told = sureness(b[c] + (0..3).map(|k| a[k][c] * i[k][c]).sum::<f32>());
            p[c] + (told - p[c]) * edge
        })
        .collect();
    let (a, b, _) = planes(&found);
    let mp = near;
    for y in 0..h {
        for x in 0..w {
            if open.is_some_and(|open| open[y * w + x] <= 0.0) {
                continue;
            }
            let from = Between::new(x, y, s, sw, sh);
            // Where all that is round it is kept, or none, so it stays.
            let edge = match open {
                Some(open) => open[y * w + x],
                None => {
                    let near = from.read(&mp);
                    (near.min(1.0 - near) / 0.02).clamp(0.0, 1.0)
                }
            };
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

/// How a cut-out's edge is worked out: the sliders of Select and Mask, every
/// distance in the picture's own pixels.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Edge {
    /// How far from the edge the photograph is asked what belongs (0: not).
    pub radius: f32,
    /// Look that far only where there is hair, and close by where the edge
    /// is a clean one.
    pub smart: bool,
    /// Corners and jags rounded off, 0 to 100.
    pub smooth: f32,
    /// How far the edge is softened over.
    pub feather: f32,
    /// The soft part of the edge made steeper, 0 to 100.
    pub contrast: f32,
    /// The edge taken in (to -100) or out (to 100).
    pub shift: f32,
    /// What is kept and what is not, the other way round.
    pub invert: bool,
    /// The old background's colour taken out of the edge, 0 to 1.
    pub clean: f32,
}

/// How far a shift of a hundred moves a sharp edge, in pixels.
const SHIFT_MOST: f32 = 3.0;

impl Edge {
    /// The same numbers, each one it can be.
    pub fn sane(self) -> Self {
        let within = |v: f32, a: f32, b: f32| if v.is_finite() { v.clamp(a, b) } else { 0.0 };
        Self {
            radius: within(self.radius, 0.0, 250.0),
            smooth: within(self.smooth, 0.0, 100.0),
            feather: within(self.feather, 0.0, 250.0),
            contrast: within(self.contrast, 0.0, 100.0),
            shift: within(self.shift, -100.0, 100.0),
            clean: within(self.clean, 0.0, 1.0),
            ..self
        }
    }

    /// How far off a pixel can have a say in another.
    pub fn room(&self) -> f32 {
        let looked = if self.radius > 0.0 {
            self.radius.max(1.0) * 3.0
        } else {
            0.0
        };
        looked + self.smoothing() * 3.0 + self.feather * 3.0 + SHIFT_MOST + 4.0
    }

    fn smoothing(&self) -> f32 {
        self.smooth * 0.1
    }

    /// The first half: what the photograph says. `open` is where the edge
    /// brush went over, `brush` how wide that was; `at` is how many of the
    /// picture's pixels one of these stands for, along a side.
    #[allow(clippy::too_many_arguments)]
    pub fn looked(
        &self,
        rgba: &[u8],
        keep: &[f32],
        open: Option<&[f32]>,
        brush: f32,
        (w, h): (usize, usize),
        at: f32,
    ) -> Vec<f32> {
        if w < 3 || h < 3 || keep.len() < w * h || rgba.len() < w * h * 4 {
            return keep.to_vec();
        }
        let mut hair: Option<Vec<f32>> = None;
        let mut out = if self.radius > 0.0 {
            let wide = refined(rgba, keep, w, h, self.radius / at);
            if self.smart && self.radius / at > 2.0 {
                // Where looking far finds no more than looking close does,
                // the edge is a clean one, and the close look is the truer.
                let narrow = refined(rgba, keep, w, h, (self.radius / 8.0 / at).max(1.5));
                let s = ((self.radius / at / 4.0) as usize).clamp(1, 16);
                let (sw, sh) = (w.div_ceil(s), h.div_ceil(s));
                let apart = lessened(|x, y| (wide[y * w + x] - narrow[y * w + x]).abs(), w, h, s);
                let r = ((self.radius / at / s as f32).round() as usize).max(1);
                let apart = boxed(&apart, sw, sh, r);
                let mut out = narrow;
                let mut by = vec![0f32; w * h];
                for y in 0..h {
                    for x in 0..w {
                        let i = y * w + x;
                        if out[i] != wide[i] {
                            let v = Between::new(x, y, s, sw, sh).read(&apart);
                            let t = ((v - 0.012) / 0.04).clamp(0.0, 1.0);
                            by[i] = t * t * (3.0 - 2.0 * t);
                            out[i] += (wide[i] - out[i]) * by[i];
                        }
                    }
                }
                hair = Some(by);
                out
            } else {
                wide
            }
        } else {
            keep.to_vec()
        };
        // Where hair was found round the edge its colours are asked as well:
        // looked at all together alone, a haze of the ground stayed between.
        let zone = (self.radius > 0.0).then(|| {
            let mut zone = looked_at(keep, open, (w, h), self.radius / at);
            if let Some(hair) = &hair {
                let brushed = |i: usize| open.map_or(0.0, |o| o[i]);
                for (i, (z, t)) in zone.iter_mut().zip(hair).enumerate() {
                    *z = (*z * t).max(brushed(i));
                }
            }
            zone
        });
        let brush = if zone.is_some() {
            brush.max(self.radius)
        } else {
            brush
        };
        let brushed = open;
        let open = zone.as_deref().or(open);
        if let Some(open) = open.filter(|o| o.len() >= w * h && o.iter().any(|v| *v > 0.0)) {
            // Where the brush went nothing said before is believed: each pixel
            // is told by its colour, between what is surely kept nearest it
            // and what surely is not, and that looked at again all together.
            let reach = (brush / 2.0).clamp(6.0, 60.0);
            let s = ((reach / at / 4.0) as usize).clamp(1, 16);
            let light = lights();
            let [figure, ground] = sure_colours(rgba, &out, Some(open), (w, h), s, &light);
            let (sw, sh) = (w.div_ceil(s), h.div_ceil(s));
            let mut guess = out.clone();
            for y in 0..h {
                for x in 0..w {
                    let i = y * w + x;
                    if open[i] <= 0.0 {
                        continue;
                    }
                    let from = Between::new(x, y, s, sw, sh);
                    let near = |p: &[Vec<f32>; 4]| {
                        let by = from.read(&p[3]).max(1e-6);
                        [0, 1, 2].map(|k| from.read(&p[k]) / by)
                    };
                    let (f, b) = (near(&figure), near(&ground));
                    let own = [0, 1, 2].map(|k| light[rgba[i * 4 + k] as usize] - b[k]);
                    let (mut along, mut apart) = (0f32, 0f32);
                    for k in 0..3 {
                        along += own[k] * (f[k] - b[k]);
                        apart += (f[k] - b[k]) * (f[k] - b[k]);
                    }
                    // Two colours hardly apart tell nothing.
                    let sure = apart / (apart + 1e-3);
                    let told = (along / apart.max(1e-9)).clamp(0.0, 1.0);
                    // Short of where the brush went, a colour off the line between
                    // the two is something else again, and a pixel told quite
                    // otherwise by what is round it is not argued with.
                    let asked = brushed.map_or(0.0, |o| o[i]);
                    let off: f32 = (0..3)
                        .map(|k| (own[k] - (f[k] - b[k]) * told).powi(2))
                        .sum();
                    let like = (1.0 - (off / apart.max(1e-9)).sqrt() / 0.3).clamp(0.0, 1.0);
                    let odd = ((told - out[i]).abs() - 0.3).max(0.0) / 0.3;
                    let trust = like * (1.0 - odd).clamp(0.0, 1.0);
                    guess[i] += (told - guess[i]) * sure * open[i] * trust.max(asked);
                }
            }
            let told = told_within(rgba, &guess, Some(open), w, h, (reach / 3.0 / at).max(1.0));
            for (i, v) in out.iter_mut().enumerate() {
                *v += (told[i] - *v) * open[i];
            }
        }
        out
    }

    /// The second half: what the sliders make of it.
    pub fn finished(&self, looked: Vec<f32>, (w, h): (usize, usize), at: f32) -> Vec<f32> {
        let mut out = looked;
        if out.len() < w * h || w == 0 || h == 0 {
            return out;
        }
        let round = self.smoothing() / at;
        if round > 0.0 {
            out = softened(out, w, h, round);
            // As sharp as it was, or nearly.
            let gain = (0.7 * at).min(1.0) * 2.5066 * round;
            if gain > 1.0 {
                out.iter_mut()
                    .for_each(|v| *v = ((*v - 0.5) * gain + 0.5).clamp(0.0, 1.0));
            }
        }
        out = softened(out, w, h, self.feather / at);
        if self.contrast > 0.0 {
            let gain = 1.0 / (1.0 - self.contrast / 100.0 * 0.98);
            out.iter_mut()
                .for_each(|v| *v = ((*v - 0.5) * gain + 0.5).clamp(0.0, 1.0));
        }
        if self.shift != 0.0 {
            let by = self.shift / 100.0;
            out = spread(out, w, h, by.abs() * SHIFT_MOST / at, by > 0.0);
            let power = 4f32.powf(-by);
            out.iter_mut()
                .for_each(|v| *v = v.clamp(0.0, 1.0).powf(power));
        }
        if self.invert {
            out.iter_mut().for_each(|v| *v = 1.0 - *v);
        }
        out
    }

    /// The picture's colours as the cut-out has them (`cleaned`), by `clean`.
    pub fn colours(
        &self,
        rgba: &[u8],
        keep: &[f32],
        brush: f32,
        (w, h): (usize, usize),
        at: f32,
    ) -> Vec<u8> {
        if self.clean <= 0.0 {
            return rgba.to_vec();
        }
        let reach = self.radius.max(self.feather).max(brush / 2.0).max(4.0) / at;
        let mut out = cleaned(rgba, keep, w, h, reach);
        if self.clean < 1.0 {
            for (v, own) in out.iter_mut().zip(rgba) {
                let own = f32::from(*own);
                *v = (own + (f32::from(*v) - own) * self.clean).round() as u8;
            }
        }
        out
    }
}

/// A plane blurred, `sigma` of its cells wide, its edges carried on past it.
fn softened(plane: Vec<f32>, w: usize, h: usize, sigma: f32) -> Vec<f32> {
    if sigma < 0.2 {
        return plane;
    }
    if sigma >= 4.0 {
        // Three boxes stand for the bell.
        let r = ((sigma * sigma * 4.0 + 1.0).sqrt() - 1.0) / 2.0;
        let (less, part) = (r.floor() as usize, r.fract());
        let more = ((part * 3.0).round() as usize).min(3);
        return (0..3).fold(plane, |p, i| boxed(&p, w, h, less + usize::from(i < more)));
    }
    let n = (sigma * 3.0).ceil() as usize;
    let bell: Vec<f32> = (0..=n)
        .map(|i| (-0.5 * (i as f32 / sigma).powi(2)).exp())
        .collect();
    let whole: f32 = bell[0] + 2.0 * bell[1..].iter().sum::<f32>();
    let mut across = vec![0f32; w * h];
    for (row, out) in plane.chunks_exact(w).zip(across.chunks_exact_mut(w)) {
        for (x, o) in out.iter_mut().enumerate() {
            let mut sum = row[x] * bell[0];
            for (i, b) in bell.iter().enumerate().skip(1) {
                sum += (row[x.saturating_sub(i)] + row[(x + i).min(w - 1)]) * b;
            }
            *o = sum / whole;
        }
    }
    let mut out = vec![0f32; w * h];
    for (y, row) in out.chunks_exact_mut(w).enumerate() {
        for (i, b) in bell.iter().enumerate() {
            let b = b / whole;
            let up = &across[y.saturating_sub(i) * w..][..w];
            let down = &across[(y + i).min(h - 1) * w..][..w];
            for ((o, u), d) in row.iter_mut().zip(up).zip(down) {
                *o += if i == 0 { u * b } else { (u + d) * b };
            }
        }
    }
    out
}

/// A plane's most (or least) within `r` cells each way, between whole ones
/// where `r` is.
fn spread(plane: Vec<f32>, w: usize, h: usize, r: f32, most: bool) -> Vec<f32> {
    let of = |plane: &[f32], n: usize| -> Vec<f32> {
        let pick = |a: f32, b: f32| if most { a.max(b) } else { a.min(b) };
        let mut across = plane.to_vec();
        for (row, out) in plane.chunks_exact(w).zip(across.chunks_exact_mut(w)) {
            for (x, o) in out.iter_mut().enumerate() {
                for v in &row[x.saturating_sub(n)..(x + n + 1).min(w)] {
                    *o = pick(*o, *v);
                }
            }
        }
        let mut out = across.clone();
        for (y, row) in out.chunks_exact_mut(w).enumerate() {
            for v in y.saturating_sub(n)..(y + n + 1).min(h) {
                for (o, a) in row.iter_mut().zip(&across[v * w..][..w]) {
                    *o = pick(*o, *a);
                }
            }
        }
        out
    };
    let (n, part) = (r.floor() as usize, r.fract());
    let near = if n > 0 { of(&plane, n) } else { plane };
    if part <= 0.001 {
        return near;
    }
    let far = of(&near, 1);
    near.iter()
        .zip(far)
        .map(|(a, b)| a + (b - a) * part)
        .collect()
}

/// How far each pixel is looked at again for an edge `reach` pixels round, and
/// where the brush went (`open`): what the window shows as the edge.
pub fn looked_at(
    keep: &[f32],
    open: Option<&[f32]>,
    (w, h): (usize, usize),
    reach: f32,
) -> Vec<f32> {
    let mut out = vec![0f32; w * h];
    if reach > 0.0 {
        let s = ((reach / 5.0) as usize).clamp(1, 16);
        let r = ((reach / s as f32).round() as usize).max(1);
        let (sw, sh) = (w.div_ceil(s), h.div_ceil(s));
        let near = boxed(&lessened(|x, y| keep[y * w + x], w, h, s), sw, sh, r);
        for y in 0..h {
            for x in 0..w {
                let v = Between::new(x, y, s, sw, sh).read(&near);
                out[y * w + x] = (v.min(1.0 - v) / 0.02).clamp(0.0, 1.0);
            }
        }
    }
    if let Some(open) = open {
        out.iter_mut().zip(open).for_each(|(v, o)| *v = v.max(*o));
    }
    out
}

/// The light of each of the 256 values a picture's byte has.
pub fn lights() -> Vec<f32> {
    (0..256).map(|v| srgb_to_linear(v as f32 / 255.0)).collect()
}

/// The light of what is surely the figure, and of what surely is not (not
/// where `open` says nothing is sure), each spread out into where it is
/// neither: sums of the three and of their weight, a cell to `s` pixels.
fn sure_colours(
    rgba: &[u8],
    keep: &[f32],
    open: Option<&[f32]>,
    (w, h): (usize, usize),
    s: usize,
    light: &[f32],
) -> [[Vec<f32>; 4]; 2] {
    let (sw, sh) = (w.div_ceil(s), h.div_ceil(s));
    let sure = |of: &dyn Fn(f32) -> f32| -> [Vec<f32>; 4] {
        let weight = |x: usize, y: usize| {
            let i = y * w + x;
            let known = open.map_or(1.0, |o| (1.0 - o[i] * 4.0).max(0.0));
            of(keep[i]) * known
        };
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
    [
        sure(&|a| ((a - 0.9) / 0.1).clamp(0.0, 1.0)),
        sure(&|a| ((0.1 - a) / 0.1).clamp(0.0, 1.0)),
    ]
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
    let light = lights();
    let [figure, ground] = sure_colours(rgba, keep, None, (w, h), s, &light);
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

    /// A disc 60 across in the middle of 200, its edge at 60 from the middle.
    /// The ground between hairs is let go and the hairs are kept, in plain
    /// pictures, grainy ones, and ones whose ground changes across them.
    #[test]
    fn the_ground_between_hairs_goes() {
        let (w, h) = (600usize, 600usize);
        let mut seed = 7u32;
        let mut rnd = move || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 16) as f32 / 65536.0
        };
        for (name, grain, slope, figure, ground) in [
            (
                "plain",
                0.0f32,
                0.0f32,
                [90f32, 58., 34.],
                [156f32, 196., 221.],
            ),
            ("grainy", 14.0, 0.0, [90., 58., 34.], [156., 196., 221.]),
            ("sloped", 10.0, 70.0, [90., 58., 34.], [156., 176., 190.]),
        ] {
            let mut truth = vec![0f32; w * h];
            for i in 0..160 {
                let a = i as f32 / 160.0 * std::f32::consts::TAU;
                let r = 190.0 + ((i * 37) % 25) as f32 * 1.4;
                let (p, q) = (
                    [300.0 + 140.0 * a.cos(), 300.0 + 140.0 * a.sin()],
                    [300.0 + r * (a + 0.08).cos(), 300.0 + r * (a + 0.08).sin()],
                );
                let d = [q[0] - p[0], q[1] - p[1]];
                let l = d[0] * d[0] + d[1] * d[1];
                for y in 0..h {
                    for x in 0..w {
                        let c = [x as f32 + 0.5 - p[0], y as f32 + 0.5 - p[1]];
                        let t = ((c[0] * d[0] + c[1] * d[1]) / l).clamp(0.0, 1.0);
                        let far = (c[0] - t * d[0]).hypot(c[1] - t * d[1]);
                        let v = (1.5 - far).clamp(0.0, 1.0);
                        truth[y * w + x] = truth[y * w + x].max(v);
                    }
                }
            }
            let mut keep = vec![0f32; w * h];
            let mut rgba = Vec::new();
            for y in 0..h {
                for x in 0..w {
                    let (dx, dy) = (x as f32 - 300.0, y as f32 - 300.0);
                    let r = dx.hypot(dy);
                    let i = y * w + x;
                    truth[i] = truth[i].max((150.5 - r).clamp(0.0, 1.0));
                    keep[i] = f32::from(r < 192.0 + 8.0 * (dy.atan2(dx) * 9.0).sin());
                    let g = (rnd() - 0.5) * 2.0 * grain;
                    for k in 0..3 {
                        let back = ground[k] + slope * (x as f32 / 600.0 - 0.5) + g;
                        let own = figure[k] + g * 0.6;
                        let light = |v: f32| (v / 255.0).powf(2.2);
                        let v = light(own) * truth[i] + light(back) * (1.0 - truth[i]);
                        rgba.push((v.powf(1.0 / 2.2) * 255.0).round().clamp(0.0, 255.0) as u8);
                    }
                    rgba.push(255);
                }
            }
            let edge = Edge {
                radius: 60.0,
                smart: true,
                ..Edge::default()
            };
            let out = edge.looked(&rgba, &keep, None, 0.0, (w, h), 1.0);
            let (mut gap, mut n, mut hair, mut m) = (0f32, 0f32, 0f32, 0f32);
            for (i, (v, t)) in out.iter().zip(&truth).enumerate() {
                let r = ((i % w) as f32 - 300.0).hypot((i / w) as f32 - 300.0);
                if !(165.0..240.0).contains(&r) {
                    continue;
                }
                if *t < 0.05 {
                    (gap, n) = (gap + v, n + 1.0);
                } else if *t > 0.9 {
                    (hair, m) = (hair + v, m + 1.0);
                }
            }
            let (gap, hair) = (gap / n, hair / m);
            assert!(gap < 0.03 && hair > 0.97, "{name}: {gap} {hair}");
        }
    }

    /// A figure of several colours, on a ground of two, loses none of them to
    /// a radius meant for hair.
    #[test]
    fn a_figure_of_many_colours_is_kept_whole() {
        let (w, h) = (600usize, 600usize);
        let mut seed = 9u32;
        let mut rnd = move || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 16) as f32 / 65536.0
        };
        let own = [
            [60f32, 40., 30.],
            [214., 170., 145.],
            [235., 235., 238.],
            [150., 30., 40.],
            [120., 130., 90.],
        ];
        for (name, rings) in [("sectors", false), ("rim", true)] {
            let (mut truth, mut keep, mut rgba) = (vec![], vec![], vec![]);
            for y in 0..h {
                for x in 0..w {
                    let (dx, dy) = (x as f32 - 300.0, y as f32 - 300.0);
                    let (r, a) = (dx.hypot(dy), dy.atan2(dx) + 3.2);
                    let t = (190.5 - r).clamp(0.0, 1.0);
                    truth.push(t);
                    keep.push(f32::from(r < 190.0 + 5.0 * (a * 7.0).sin()));
                    let k = if rings {
                        usize::from(r > 165.0) * (1 + (a * 2.0) as usize % 4)
                    } else {
                        (a * 3.0) as usize % 5
                    };
                    let back = if ((a * 1.3) as usize).is_multiple_of(2) {
                        [110f32, 140., 160.]
                    } else {
                        [70., 100., 60.]
                    };
                    let g = (rnd() - 0.5) * 16.0;
                    for c in 0..3 {
                        let light = |v: f32| (v.max(0.0) / 255.0).powf(2.2);
                        let v = light(own[k][c] + g) * t + light(back[c] + g) * (1.0 - t);
                        rgba.push((v.powf(1.0 / 2.2) * 255.0).round().clamp(0.0, 255.0) as u8);
                    }
                    rgba.push(255);
                }
            }
            for (radius, smart, most) in
                [(30.0, false, 0.01), (30.0, true, 0.01), (60.0, true, 0.07)]
            {
                let edge = Edge {
                    radius,
                    smart,
                    ..Edge::default()
                };
                let out = edge.looked(&rgba, &keep, None, 0.0, (w, h), 1.0);
                let (mut lost, mut n, mut stray, mut m) = (0f32, 0f32, 0f32, 0f32);
                for (i, v) in out.iter().enumerate() {
                    let r = ((i % w) as f32 - 300.0).hypot((i / w) as f32 - 300.0);
                    if (120.0..189.0).contains(&r) {
                        (lost, n) = (lost + 1.0 - v, n + 1.0);
                    } else if (192.0..260.0).contains(&r) {
                        (stray, m) = (stray + v, m + 1.0);
                    }
                }
                let (lost, stray) = (lost / n, stray / m);
                assert!(
                    lost < most && stray < 0.01,
                    "{name} {radius} {smart}: {lost} {stray}"
                );
            }
        }
    }

    fn disc() -> (usize, usize, Vec<f32>) {
        let (w, h) = (200usize, 200usize);
        let keep = (0..w * h)
            .map(|i| {
                let d = ((i % w) as f32 - 100.0).hypot((i / w) as f32 - 100.0);
                (60.5 - d).clamp(0.0, 1.0)
            })
            .collect();
        (w, h, keep)
    }

    /// Each slider does what it says to a plain disc, and the preview at half
    /// size agrees with the whole.
    #[test]
    fn the_sliders_move_an_edge_as_they_say() {
        let (w, h, keep) = disc();
        let sum = |p: &[f32]| p.iter().sum::<f32>();
        let soft = |p: &[f32]| p.iter().filter(|v| (0.05..0.95).contains(*v)).count();
        let of = |e: Edge| e.finished(keep.clone(), (w, h), 1.0);
        let was = sum(&keep);
        assert_eq!(of(Edge::default()), keep, "nought changes nothing");
        let feathered = of(Edge {
            feather: 6.0,
            ..Edge::default()
        });
        assert!(
            soft(&feathered) > 5 * soft(&keep),
            "{} {}",
            soft(&feathered),
            soft(&keep)
        );
        let both = of(Edge {
            feather: 6.0,
            contrast: 90.0,
            ..Edge::default()
        });
        assert!(soft(&both) * 4 < soft(&feathered), "contrast steepens it");
        for (shift, grew) in [(100.0, true), (20.0, true), (-20.0, false), (-100.0, false)] {
            let now = sum(&of(Edge {
                shift,
                ..Edge::default()
            }));
            assert_eq!(now > was, grew, "{shift}: {was} to {now}");
        }
        let wide = sum(&of(Edge {
            shift: 100.0,
            ..Edge::default()
        }));
        // Three pixels round a disc of sixty.
        let out = wide - was;
        assert!((900.0..1700.0).contains(&out), "{out}");
        let other = of(Edge {
            invert: true,
            ..Edge::default()
        });
        assert!((sum(&other) + was - (w * h) as f32).abs() < 1.0);
        // A spike a few pixels across is rounded off, and the disc is not.
        let mut spiked = keep.clone();
        for y in 20..45 {
            for x in 98..102 {
                spiked[y * w + x] = 1.0;
            }
        }
        let smoothed = Edge {
            smooth: 60.0,
            ..Edge::default()
        }
        .finished(spiked, (w, h), 1.0);
        assert!(smoothed[25 * w + 100] < 0.05 && smoothed[100 * w + 100] > 0.99);
        assert!(
            (sum(&smoothed) - was).abs() < was * 0.03,
            "{} {was}",
            sum(&smoothed)
        );
        // Half the size, half the distances.
        let e = Edge {
            smooth: 40.0,
            feather: 5.0,
            shift: 50.0,
            ..Edge::default()
        };
        let whole = e.finished(keep.clone(), (w, h), 1.0);
        let small = e.finished(
            lessened(|x, y| keep[y * w + x], w, h, 2),
            (w / 2, h / 2),
            2.0,
        );
        let apart = lessened(|x, y| whole[y * w + x], w, h, 2)
            .iter()
            .zip(&small)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0f32, f32::max);
        assert!(apart < 0.12, "{apart}");
    }

    /// Strands far past the edge, where no radius reaches, are found where the
    /// brush goes over them, and only there; and Smart leaves a clean edge be
    /// while the hairy one is still looked at.
    #[test]
    fn the_edge_brush_finds_hair_and_smart_leaves_a_clean_edge() {
        let (w, h) = (400usize, 300usize);
        let strand =
            |x: usize, y: usize| x % 14 < 3 && (60..160).contains(&y) && (60..340).contains(&x);
        let mut seed = 3u32;
        let mut rgba = Vec::with_capacity(w * h * 4);
        for i in 0..w * h {
            let (x, y) = (i % w, i / w);
            let figure = (150..260).contains(&y);
            let a = if figure || strand(x, y) { 1.0 } else { 0.0f32 };
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let grain = ((seed >> 16) % 9) as f32 - 4.0;
            for (f, g) in [(70.0, 120.0), (45.0, 180.0), (30.0, 210.0)] {
                let v = f * a + g * (1.0 - a) + grain;
                rgba.push(v.clamp(0.0, 255.0) as u8);
            }
            rgba.push(255);
        }
        let keep: Vec<f32> = (0..w * h)
            .map(|i| {
                if (150..260).contains(&(i / w)) {
                    1.0
                } else {
                    0.0
                }
            })
            .collect();
        // The brush over the left half of the hair.
        let open: Vec<f32> = (0..w * h)
            .map(|i| {
                let (x, y) = (i % w, i / w);
                if (50..200).contains(&x) && (50..155).contains(&y) {
                    1.0
                } else {
                    0.0
                }
            })
            .collect();
        let edge = Edge::default();
        let out = edge.looked(&rgba, &keep, Some(&open), 40.0, (w, h), 1.0);
        let at = |p: &[f32], x: usize, y: usize| p[y * w + x];
        assert!(
            at(&out, 99, 80) > 0.8 && at(&out, 106, 80) < 0.1,
            "{} on a strand, {} beside",
            at(&out, 99, 80),
            at(&out, 106, 80)
        );
        assert_eq!(at(&out, 281, 80), 0.0, "no brush, no hair");
        // Smart: the bottom edge is clean, and a speck of it is not doubted.
        let edge = Edge {
            radius: 40.0,
            ..Edge::default()
        };
        let plain = edge.looked(&rgba, &keep, None, 0.0, (w, h), 1.0);
        let smart = Edge {
            smart: true,
            ..edge
        }
        .looked(&rgba, &keep, None, 0.0, (w, h), 1.0);
        let off = |p: &[f32]| -> f32 {
            (225..295)
                .flat_map(|y| (80..320).map(move |x| (x, y)))
                .map(|(x, y)| (at(p, x, y) - at(&keep, x, y)).abs())
                .sum()
        };
        assert!(
            off(&smart) <= off(&plain),
            "{} {}",
            off(&smart),
            off(&plain)
        );
        assert!(at(&smart, 99, 140) > 0.6, "{}", at(&smart, 99, 140));
    }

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
