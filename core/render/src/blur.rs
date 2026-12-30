//! Gaussian blur, approximated by three iterated box blurs (the W3C
//! feGaussianBlur approach), each box ending in a part of a pixel
//! ([`box_of`]) so the blur spreads by the sigma asked for, whatever it
//! is. Sliding-window passes make it O(pixels) per pass regardless of
//! sigma — fast enough for interactive CPU use. Operates on premultiplied
//! linear pixels, which is the correct space to blur in.

use crate::{ClipRect, Surface};
use chitrakar_color::LinearRgba;

/// Blur a region of the surface in place with Gaussian standard deviation
/// `sigma` (document pixels). Samples are clamped at the region edges.
/// What a box pass finds when its window runs off the end of a line.
///
/// A blur *filter* reads what is under it over the region being
/// repainted, and past that region the picture goes on — so the edge is
/// repeated, which is also what keeps a page redrawn a region at a time
/// from showing a seam at every boundary. A live effect's field is the
/// other case: it is built over the layer's own box grown by how far the
/// effect reaches, and past that box there is genuinely nothing. Reading
/// nothing there matters where the *surface* cut that box short — a
/// layer near the page's edge — because repeating the edge then invents
/// silhouette that was never there and casts a heavier shadow for it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Beyond {
    /// The last value on the line, over and over.
    Edge,
    /// Nothing at all.
    Nothing,
}

/// The box each of the three passes averages over for a Gaussian of
/// `sigma`: whole pixels each way, and how much of the next one past
/// them, from nothing to just short of all of it.
///
/// Three such boxes spread by exactly `sigma`. Boxes of whole pixels
/// only, held to one at the least, spread by 1.41, 2.45, 3.46… and
/// nothing between: half the steps of a blur's slider did nothing, and a
/// blur of one, seen at a quarter of its size, was drawn as a blur of
/// nearly six — a photograph's fine detail gone from the view, and from
/// a small export, that the full-size export kept.
pub fn box_of(sigma: f32) -> (i32, f32) {
    // (NaN too.)
    if sigma.is_nan() || sigma <= 0.01 {
        return (0, 0.0);
    }
    // Each box has a third of the variance; one of `2r + 1` whole pixels
    // has `r(r + 1) / 3`, so `r` is the most with `r(r + 1) <= sigma²`.
    let v = (sigma as f64) * (sigma as f64);
    let r = (((1.0 + 4.0 * v).sqrt() - 1.0) / 2.0).floor();
    let part = (2.0 * r + 1.0) * (v - r * (r + 1.0)) / (2.0 * (3.0 * (r + 1.0) * (r + 1.0) - v));
    // Past any page, where the passes hold it to the line (`as` stops at
    // the most there is, and a pixel past that is still to be added).
    (
        r.min((i32::MAX / 8) as f64) as i32,
        (part as f32).clamp(0.0, 0.999),
    )
}

/// How far one pass over such a box reads from a pixel.
fn box_reach((radius, part): (i32, f32)) -> i32 {
    radius + (part > 0.0) as i32
}

pub fn gaussian_blur(surface: &mut Surface, clip: ClipRect, sigma: f32, beyond: Beyond) {
    let width = surface.width;
    gaussian_blur_lanes(&mut surface.pixels, width, clip, sigma, beyond);
}

/// [`gaussian_blur`] over a plane of coverage laid out as a surface of
/// `width` is: the same passes, a quarter of the arithmetic. What a
/// shadow is cast from is a coverage — the silhouette — and its colour is
/// one tint over all of it, so it is the coverage that is blurred and the
/// tint that is laid where the shadow lands.
pub fn gaussian_blur_cover(
    cover: &mut [f32],
    width: u32,
    clip: ClipRect,
    sigma: f32,
    beyond: Beyond,
) {
    gaussian_blur_lanes(cover, width, clip, sigma, beyond);
}

fn gaussian_blur_lanes<T: Lane>(
    pixels: &mut [T],
    width: u32,
    clip: ClipRect,
    sigma: f32,
    beyond: Beyond,
) {
    if sigma <= 0.01 || clip.is_empty() {
        return;
    }
    let radius = box_of(sigma);
    for _ in 0..3 {
        axis_pass(pixels, width, clip, radius, true, beyond);
        down_pass(pixels, width, clip, radius, beyond);
    }
}

/// The same blur over a plain grid of numbers — a mask's coverage rather
/// than a picture's pixels.
///
/// How far [`blur_plane`] reads from a pixel: three box passes, each
/// reaching its own radius.
///
/// A caller working a plane out to be softened has to hold this much
/// margin around what it will read back, or the softening runs out of
/// neighbours at the plane's own edge and clamps. Taking the margin from
/// `sigma` instead is what went wrong: at sigma 0.04 that gives two and
/// the blur reaches three.
pub fn plane_reach(sigma: f32) -> u32 {
    (3 * box_reach(box_of(sigma)).max(0)) as u32
}

/// Written against the same box the picture blur uses, so a feathered
/// edge and a blur filter of the same sigma soften by the same amount.
/// Edges clamp, which for a coverage means the value at the edge carries
/// on outwards rather than fading into nothing that was never worked out.
pub fn blur_plane(cover: &mut [f32], width: u32, height: u32, sigma: f32) {
    let (w, h) = (width as usize, height as usize);
    if sigma <= 0.01 || w == 0 || h == 0 || cover.len() < w * h {
        return;
    }
    let mut line = vec![0.0f32; w.max(h)];
    // A box wider than the line it runs along is a fade over the whole
    // of it, and there is nothing further to say past that: the window
    // is primed by walking it once, so a radius of a few million — a
    // softness typed at a page that cannot hold it, or read out of a
    // file — is not a wrong answer but a wait nobody comes back from.
    let (radius, part) = held_to(box_of(sigma), w.max(h) as i32);
    let radius = radius as usize;
    for _ in 0..3 {
        for horizontal in [true, false] {
            let (lanes, len) = if horizontal { (h, w) } else { (w, h) };
            if len == 0 {
                continue;
            }
            let norm = 1.0 / ((2 * radius + 1) as f32 + 2.0 * part);
            if !horizontal {
                plane_down(cover, w, h, radius, part, norm);
                continue;
            }
            for lane in 0..lanes {
                for (i, slot) in line[..len].iter_mut().enumerate() {
                    *slot = cover[if horizontal {
                        lane * w + i
                    } else {
                        i * w + lane
                    }];
                }
                let read = |i: isize| line[i.clamp(0, len as isize - 1) as usize];
                let r = radius as isize;
                let mut sum: f32 = (-r..=r).map(read).sum();
                for i in 0..len {
                    let at = if horizontal {
                        lane * w + i
                    } else {
                        i * w + lane
                    };
                    let i = i as isize;
                    cover[at] = (sum + (read(i - r - 1) + read(i + r + 1)) * part) * norm;
                    sum += read(i + r + 1) - read(i - r);
                }
            }
        }
    }
}

/// A box no wider than the line it runs along: past that it is a fade
/// over the whole of it, with no part of a pixel left to say.
fn held_to((radius, part): (i32, f32), len: i32) -> (i32, f32) {
    if radius >= len {
        (len, 0.0)
    } else {
        (radius, part)
    }
}

/// [`blur_plane`]'s pass down the columns, worked a row at a time, as
/// [`box_blur_down`] works a picture's: every column's running sum moves
/// down together, the same additions in the same order as walking each
/// column to its end, with the rows the window still reads kept as they
/// were in a ring and the first row on its own.
fn plane_down(cover: &mut [f32], w: usize, h: usize, radius: usize, part: f32, norm: f32) {
    let r = radius as isize;
    let len = h as isize;
    let first: Vec<f32> = cover[..w].to_vec();
    let ring_len = radius + 2;
    let mut ring = vec![0.0f32; ring_len * w];
    // Row `j`, clamped to the plane, as it was before this pass, once the
    // rows up to `done` have been written.
    let row = |cover: &[f32], ring: &[f32], j: isize, done: isize, x: usize| -> f32 {
        let j = j.clamp(0, len - 1);
        if j > done {
            cover[j as usize * w + x]
        } else if j == 0 {
            first[x]
        } else {
            ring[(j as usize % ring_len) * w + x]
        }
    };
    let mut sum: Vec<f32> = (0..w)
        .map(|x| (-r..=r).map(|j| row(cover, &ring, j, -1, x)).sum())
        .collect();
    for i in 0..len {
        let at = (i as usize % ring_len) * w;
        let start = i as usize * w;
        ring[at..at + w].copy_from_slice(&cover[start..start + w]);
        for (x, s) in sum.iter_mut().enumerate() {
            let enter = row(cover, &ring, i + r + 1, i, x);
            let before = row(cover, &ring, i - r - 1, i, x);
            cover[start + x] = (*s + (before + enter) * part) * norm;
            *s += enter - row(cover, &ring, i - r, i, x);
        }
    }
}

/// Copy of a region's pixels, for filters that need the pre-blur original.
pub fn snapshot(surface: &Surface, clip: ClipRect) -> Vec<LinearRgba> {
    let (w, h) = (clip.x1 - clip.x0, clip.y1 - clip.y0);
    let mut out = Vec::with_capacity((w * h) as usize);
    for y in clip.y0..clip.y1 {
        let row = (y * surface.width) as usize;
        out.extend_from_slice(&surface.pixels[row + clip.x0 as usize..row + clip.x1 as usize]);
    }
    out
}

/// What a box pass sums: a picture's pixel, four channels, or one
/// channel of coverage. The same additions in the same order either way,
/// so a plane of coverage blurred is, to the bit, the alpha a picture of
/// that coverage blurs to (`a_plane_blurs_to_the_alpha_of_its_picture`).
pub(crate) trait Lane: Copy {
    const ZERO: Self;
    fn add(self, other: Self) -> Self;
    fn sub(self, other: Self) -> Self;
    fn scale(self, s: f32) -> Self;
}

impl Lane for LinearRgba {
    const ZERO: Self = LinearRgba::TRANSPARENT;
    #[inline]
    fn add(self, b: Self) -> Self {
        LinearRgba {
            r: self.r + b.r,
            g: self.g + b.g,
            b: self.b + b.b,
            a: self.a + b.a,
        }
    }
    #[inline]
    fn sub(self, b: Self) -> Self {
        LinearRgba {
            r: self.r - b.r,
            g: self.g - b.g,
            b: self.b - b.b,
            a: self.a - b.a,
        }
    }
    #[inline]
    fn scale(self, s: f32) -> Self {
        LinearRgba {
            r: self.r * s,
            g: self.g * s,
            b: self.b * s,
            a: self.a * s,
        }
    }
}

impl Lane for f32 {
    const ZERO: Self = 0.0;
    #[inline]
    fn add(self, b: Self) -> Self {
        self + b
    }
    #[inline]
    fn sub(self, b: Self) -> Self {
        self - b
    }
    #[inline]
    fn scale(self, s: f32) -> Self {
        self * s
    }
}

/// One box-blur pass along an axis with a sliding-window running sum.
#[cfg(test)]
fn box_blur_axis(
    surface: &mut Surface,
    clip: ClipRect,
    radius: (i32, f32),
    horizontal: bool,
    beyond: Beyond,
) {
    axis_pass(
        &mut surface.pixels,
        surface.width,
        clip,
        radius,
        horizontal,
        beyond,
    );
}

/// [`box_blur_axis`] over any grid of lanes: a picture's pixels, or a
/// plane of coverage (`gaussian_blur_cover`).
fn axis_pass<T: Lane>(
    pixels: &mut [T],
    width: u32,
    clip: ClipRect,
    radius: (i32, f32),
    horizontal: bool,
    beyond: Beyond,
) {
    let (lanes, len) = if horizontal {
        (clip.y1 - clip.y0, (clip.x1 - clip.x0) as i32)
    } else {
        (clip.x1 - clip.x0, (clip.y1 - clip.y0) as i32)
    };
    if len == 0 {
        return;
    }
    // As in `blur_plane`: a box wider than the line is a fade over the
    // whole of it, and priming a window of a few million costs a wait
    // nobody comes back from.
    let (radius, part) = held_to(radius, len);
    let norm = 1.0 / ((2 * radius + 1) as f32 + 2.0 * part);
    let mut line: Vec<T> = vec![T::ZERO; len as usize];

    let index = |lane: u32, i: i32| -> usize {
        let (x, y) = if horizontal {
            (clip.x0 + i as u32, clip.y0 + lane)
        } else {
            (clip.x0 + lane, clip.y0 + i as u32)
        };
        (y * width + x) as usize
    };

    for lane in 0..lanes {
        if horizontal {
            // A row is in one piece: copied as one.
            let row = ((clip.y0 + lane) * width + clip.x0) as usize;
            line.copy_from_slice(&pixels[row..row + len as usize]);
        } else {
            for (i, slot) in line.iter_mut().enumerate() {
                *slot = pixels[index(lane, i as i32)];
            }
        }
        let at = |i: i32| {
            if beyond == Beyond::Nothing && (i < 0 || i >= len) {
                return T::ZERO;
            }
            line[i.clamp(0, len - 1) as usize]
        };
        // Prime the window centered on i = 0.
        let mut sum = T::ZERO;
        for i in -radius..=radius {
            sum = sum.add(at(i));
        }
        // Only the first `radius` and the last `radius + 1` can read past
        // the line's ends; between them every read is inside it and needs
        // no asking. The same additions in the same order, in three runs
        // (`a_blur_in_three_runs_is_the_same_blur`).
        let head = radius.min(len);
        let tail = (len - radius - 1).max(head);
        let step = |i: i32, sum: &mut T, inside: bool| {
            *sum = if inside {
                sum.add(line[(i + radius + 1) as usize])
            } else {
                sum.add(at(i + radius + 1))
            };
            *sum = if inside {
                sum.sub(line[(i - radius) as usize])
            } else {
                sum.sub(at(i - radius))
            };
        };
        if horizontal {
            let row = ((clip.y0 + lane) * width + clip.x0) as usize;
            let out = &mut pixels[row..row + len as usize];
            // The three runs as three loops rather than one asking at
            // every pixel which run it is in, and the middle one walking
            // the line's two ends of the window as slices: the same
            // additions in the same order.
            // With a part of a pixel at each end of the window, that much
            // of the two past it added to what the running sum holds.
            let whole = |i: i32, sum: T| {
                if part > 0.0 {
                    sum.add(at(i - radius - 1).add(at(i + radius + 1)).scale(part))
                } else {
                    sum
                }
            };
            for i in 0..head {
                out[i as usize] = whole(i, sum).scale(norm);
                step(i, &mut sum, false);
            }
            if tail > head && part > 0.0 {
                let (h, t, r) = (head as usize, tail as usize, radius as usize);
                // The first of them has its far end before the line.
                out[h] = whole(head, sum).scale(norm);
                step(head, &mut sum, true);
                for (((o, enter), leave), before) in out[h + 1..t]
                    .iter_mut()
                    .zip(&line[h + r + 2..t + r + 1])
                    .zip(&line[h + 1 - r..t - r])
                    .zip(&line[h - r..t - r - 1])
                {
                    *o = sum.add(before.add(*enter).scale(part)).scale(norm);
                    sum = sum.add(*enter);
                    sum = sum.sub(*leave);
                }
            } else if tail > head {
                let (h, t, r) = (head as usize, tail as usize, radius as usize);
                for ((o, enter), leave) in out[h..t]
                    .iter_mut()
                    .zip(&line[h + r + 1..t + r + 1])
                    .zip(&line[h - r..t - r])
                {
                    *o = sum.scale(norm);
                    sum = sum.add(*enter);
                    sum = sum.sub(*leave);
                }
            }
            for i in tail..len {
                out[i as usize] = whole(i, sum).scale(norm);
                step(i, &mut sum, false);
            }
        } else {
            for i in 0..len {
                let whole = if part > 0.0 {
                    sum.add(at(i - radius - 1).add(at(i + radius + 1)).scale(part))
                } else {
                    sum
                };
                pixels[index(lane, i)] = whole.scale(norm);
                step(i, &mut sum, i >= head && i < tail);
            }
        }
    }
}

/// [`box_blur_axis`] down the columns, worked a row at a time.
///
/// Walking one column to its end and then the next reads a pixel a whole
/// row away at every step, and a row of a phone's view is eighteen
/// kilobytes: the pass down the columns was most of what a blur cost.
/// Here every column keeps its own running sum and all of them move down
/// together, so each row is read in order, once. Each column's sum is
/// built with the same additions in the same order as the column-at-a-
/// time pass, so the answer is the same to the bit
/// (`down_the_columns_a_row_at_a_time_is_the_same_blur`).
///
/// A row is overwritten with its answer before the window has finished
/// with it, so the rows the window still reads are kept as they were: a
/// ring of the last `radius + 2` — the window reaches `radius` back from
/// the row just written, and a part of the one before that — and the
/// first row on its own, for a window that repeats the top edge.
#[cfg(test)]
fn box_blur_down(surface: &mut Surface, clip: ClipRect, radius: (i32, f32), beyond: Beyond) {
    down_pass(&mut surface.pixels, surface.width, clip, radius, beyond);
}

/// [`box_blur_down`] over any grid of lanes.
fn down_pass<T: Lane>(
    pixels: &mut [T],
    width: u32,
    clip: ClipRect,
    radius: (i32, f32),
    beyond: Beyond,
) {
    let (cols, len) = ((clip.x1 - clip.x0) as usize, (clip.y1 - clip.y0) as i32);
    if len == 0 || cols == 0 {
        return;
    }
    let (radius, part) = held_to(radius, len);
    let norm = 1.0 / ((2 * radius + 1) as f32 + 2.0 * part);
    let width = width as usize;
    let row_at = |j: i32| (clip.y0 as usize + j as usize) * width + clip.x0 as usize;
    let first: Vec<T> = pixels[row_at(0)..row_at(0) + cols].to_vec();
    let ring_len = (radius + 2) as usize;
    let mut ring: Vec<T> = vec![T::ZERO; ring_len * cols];
    let mut sum = vec![T::ZERO; cols];
    // The rows a part of which is in each window: the two just past it.
    let mut ends = vec![T::ZERO; if part > 0.0 { cols } else { 0 }];
    let add_row = |sum: &mut [T], pixels: &[T], ring: &[T], j: i32, done: i32, sign: f32| {
        if beyond == Beyond::Nothing && (j < 0 || j >= len) {
            // Nothing: adding or taking away transparent leaves the sum
            // as it was, bit for bit.
            for s in sum.iter_mut() {
                *s = if sign > 0.0 {
                    s.add(T::ZERO)
                } else {
                    s.sub(T::ZERO)
                };
            }
            return;
        }
        // Row `j` as it was before this pass, with the rows up to `done`
        // already written: still on the surface if it is past them, in
        // the ring if it is one of the last few — the window never
        // reaches further back — or the first row, which a window
        // repeating the top edge reads to the end.
        let j = j.clamp(0, len - 1);
        let row: &[T] = if j > done {
            &pixels[row_at(j)..row_at(j) + cols]
        } else if j == 0 {
            &first
        } else {
            let at = (j as usize % ring_len) * cols;
            &ring[at..at + cols]
        };
        for (s, p) in sum.iter_mut().zip(row) {
            *s = if sign > 0.0 { s.add(*p) } else { s.sub(*p) };
        }
    };
    // Prime every column's window centred on the first row.
    for j in -radius..=radius {
        add_row(&mut sum, pixels, &ring, j, -1, 1.0);
    }
    for i in 0..len {
        // Keep the row as it was before its answer goes over it.
        let at = (i as usize % ring_len) * cols;
        let start = row_at(i);
        ring[at..at + cols].copy_from_slice(&pixels[start..start + cols]);
        if part > 0.0 {
            ends.fill(T::ZERO);
            add_row(&mut ends, pixels, &ring, i - radius - 1, i, 1.0);
            add_row(&mut ends, pixels, &ring, i + radius + 1, i, 1.0);
            for ((out, s), e) in pixels[start..start + cols].iter_mut().zip(&sum).zip(&ends) {
                *out = s.add(e.scale(part)).scale(norm);
            }
        } else {
            for (out, s) in pixels[start..start + cols].iter_mut().zip(&sum) {
                *out = s.scale(norm);
            }
        }
        add_row(&mut sum, pixels, &ring, i + radius + 1, i, 1.0);
        add_row(&mut sum, pixels, &ring, i - radius, i, -1.0);
    }
}

#[cfg(test)]
mod tests {
    /// A plane of coverage blurred is, to the bit, the alpha channel of a
    /// picture of that coverage blurred: the same passes, the same
    /// additions in the same order, one channel instead of four. Over a
    /// clip that is not the whole surface, with the edge repeated and
    /// with nothing past it, and at softnesses from a pixel to past the
    /// clip's own size.
    #[test]
    fn a_plane_blurs_to_the_alpha_of_its_picture() {
        let (w, h) = (53u32, 41u32);
        let mut seed = 0x0bad_5eedu32;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (seed >> 8) as f32 / (1 << 24) as f32
        };
        let picture: Vec<LinearRgba> = (0..w * h)
            .map(|_| {
                let a = if next() < 0.4 { 0.0 } else { next() };
                LinearRgba {
                    r: next() * a,
                    g: next() * a,
                    b: next() * a,
                    a,
                }
            })
            .collect();
        for clip in [
            ClipRect {
                x0: 0,
                y0: 0,
                x1: w,
                y1: h,
            },
            ClipRect {
                x0: 6,
                y0: 3,
                x1: 47,
                y1: 30,
            },
        ] {
            for beyond in [Beyond::Edge, Beyond::Nothing] {
                for sigma in [0.6, 2.0, 5.5, 40.0] {
                    let mut s = Surface::new(w, h);
                    s.pixels.copy_from_slice(&picture);
                    let mut plane: Vec<f32> = picture.iter().map(|p| p.a).collect();
                    gaussian_blur(&mut s, clip, sigma, beyond);
                    gaussian_blur_cover(&mut plane, w, clip, sigma, beyond);
                    for (i, (p, c)) in s.pixels.iter().zip(&plane).enumerate() {
                        assert_eq!(
                            p.a.to_bits(),
                            c.to_bits(),
                            "sigma {sigma} over {clip:?}: pixel {i} is {} as a picture, {c} as a plane",
                            p.a
                        );
                    }
                }
            }
        }
    }

    /// A softness wider than what it is being drawn on.
    ///
    /// Typed at a page that cannot hold it, or read out of a file that
    /// can say anything: the box that averages a line is primed by
    /// walking it once, so a radius of a few million is not a wrong
    /// answer but a wait nobody comes back from. A box wider than the
    /// line is a fade over the whole of it, and there is nothing
    /// further to say past that.
    #[test]
    fn a_softness_wider_than_the_page_is_a_fade_over_the_page() {
        let (w, h) = (40u32, 24u32);
        let mut cover = vec![0.0f32; (w * h) as usize];
        for y in 8..16 {
            for x in 12..28 {
                cover[(y * w + x) as usize] = 1.0;
            }
        }
        let started = std::time::Instant::now();
        super::blur_plane(&mut cover, w, h, 1.0e7);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "it came back"
        );
        let (lo, hi) = cover
            .iter()
            .fold((f32::MAX, f32::MIN), |(lo, hi), c| (lo.min(*c), hi.max(*c)));
        assert!(hi <= 1.0 && lo >= 0.0, "still a coverage: {lo}..{hi}");
        assert!(
            hi - lo < 0.2,
            "and spread over the whole of it rather than left in a shape: {lo}..{hi}"
        );
    }

    use super::*;

    /// The pass down the columns, worked a row at a time, is the same
    /// blur as the one that walks each column to its end — the same
    /// additions in the same order for every column — on regions that
    /// start inside the surface, are shorter than the window and taller,
    /// repeating the edge and reading nothing past it.
    #[test]
    fn down_the_columns_a_row_at_a_time_is_the_same_blur() {
        let (w, h) = (37u32, 53u32);
        let mut seed = 0x2545_f491u32;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (seed % 1000) as f32 / 999.0
        };
        let mut original = Surface::new(w, h);
        for p in &mut original.pixels {
            let a = next();
            *p = LinearRgba {
                r: next() * a,
                g: next() * a,
                b: next() * a,
                a,
            };
        }
        let clips = [
            ClipRect {
                x0: 0,
                y0: 0,
                x1: w,
                y1: h,
            },
            ClipRect {
                x0: 3,
                y0: 7,
                x1: 30,
                y1: 41,
            },
            ClipRect {
                x0: 5,
                y0: 10,
                x1: 9,
                y1: 13,
            },
        ];
        for clip in clips {
            for radius in [
                (0, 0.4),
                (1, 0.0),
                (2, 0.7),
                (5, 0.0),
                (17, 0.25),
                (80, 0.5),
            ] {
                for beyond in [Beyond::Edge, Beyond::Nothing] {
                    let mut by_columns = original.clone();
                    box_blur_axis(&mut by_columns, clip, radius, false, beyond);
                    let mut by_rows = original.clone();
                    box_blur_down(&mut by_rows, clip, radius, beyond);
                    for (i, (p, q)) in by_columns.pixels.iter().zip(&by_rows.pixels).enumerate() {
                        assert!(
                            [p.r, p.g, p.b, p.a]
                                .iter()
                                .zip([q.r, q.g, q.b, q.a])
                                .all(|(a, b)| a.to_bits() == b.to_bits()),
                            "radius {radius:?} over {clip:?}: pixel {i} is {q:?} a row at a time \
                             and {p:?} a column at a time"
                        );
                    }
                }
            }
        }
    }

    /// A pass along the rows with its middle unchecked is the pass that
    /// checks every read: the same picture to the bit, for windows wider
    /// and narrower than the line, repeating the edge and reading nothing.
    #[test]
    fn a_blur_in_three_runs_is_the_same_blur() {
        let (w, h) = (41u32, 9u32);
        let mut seed = 0x51ed_270bu32;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (seed % 1000) as f32 / 999.0
        };
        let mut original = Surface::new(w, h);
        for p in &mut original.pixels {
            let a = next();
            *p = LinearRgba {
                r: next() * a,
                g: next() * a,
                b: next() * a,
                a,
            };
        }
        let reference =
            |surface: &mut Surface, clip: ClipRect, radius: (i32, f32), beyond: Beyond| {
                let len = (clip.x1 - clip.x0) as i32;
                let (radius, part) = held_to(radius, len);
                let norm = 1.0 / ((2 * radius + 1) as f32 + 2.0 * part);
                for y in clip.y0..clip.y1 {
                    let line: Vec<LinearRgba> = (clip.x0..clip.x1)
                        .map(|x| surface.pixels[(y * w + x) as usize])
                        .collect();
                    let at = |i: i32| {
                        if beyond == Beyond::Nothing && (i < 0 || i >= len) {
                            return LinearRgba::TRANSPARENT;
                        }
                        line[i.clamp(0, len - 1) as usize]
                    };
                    let mut sum = LinearRgba::TRANSPARENT;
                    for i in -radius..=radius {
                        sum = sum.add(at(i));
                    }
                    for i in 0..len {
                        let whole = if part > 0.0 {
                            sum.add(at(i - radius - 1).add(at(i + radius + 1)).scale(part))
                        } else {
                            sum
                        };
                        surface.pixels[(y * w + clip.x0 + i as u32) as usize] = whole.scale(norm);
                        sum = sum.add(at(i + radius + 1));
                        sum = sum.sub(at(i - radius));
                    }
                }
            };
        for clip in [
            ClipRect {
                x0: 0,
                y0: 0,
                x1: w,
                y1: h,
            },
            ClipRect {
                x0: 4,
                y0: 1,
                x1: 33,
                y1: 8,
            },
            ClipRect {
                x0: 10,
                y0: 2,
                x1: 13,
                y1: 4,
            },
        ] {
            for radius in [(0, 0.6), (1, 0.0), (3, 0.3), (9, 0.0), (20, 0.9), (60, 0.5)] {
                for beyond in [Beyond::Edge, Beyond::Nothing] {
                    let mut ours = original.clone();
                    box_blur_axis(&mut ours, clip, radius, true, beyond);
                    let mut theirs = original.clone();
                    reference(&mut theirs, clip, radius, beyond);
                    for (i, (p, q)) in ours.pixels.iter().zip(&theirs.pixels).enumerate() {
                        assert!(
                            [p.r, p.g, p.b, p.a]
                                .iter()
                                .zip([q.r, q.g, q.b, q.a])
                                .all(|(a, b)| a.to_bits() == b.to_bits()),
                            "radius {radius:?} over {clip:?}: pixel {i}"
                        );
                    }
                }
            }
        }
    }

    /// The same for a plane of coverage: [`blur_plane`]'s pass down the
    /// columns, a row at a time, against walking each column to its end.
    #[test]
    fn a_plane_blurred_a_row_at_a_time_is_the_same_plane() {
        let (w, h) = (29usize, 41usize);
        let mut seed = 0x9e37_79b9u32;
        let original: Vec<f32> = (0..w * h)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                (seed % 1000) as f32 / 999.0
            })
            .collect();
        for (radius, part) in [(0usize, 0.6f32), (1, 0.0), (3, 0.4), (8, 0.0), (40, 0.0)] {
            let norm = 1.0 / ((2 * radius + 1) as f32 + 2.0 * part);
            let mut by_rows = original.clone();
            plane_down(&mut by_rows, w, h, radius, part, norm);
            // A column at a time, as `blur_plane` walked it.
            let mut by_columns = original.clone();
            let r = radius as isize;
            for x in 0..w {
                let line: Vec<f32> = (0..h).map(|y| by_columns[y * w + x]).collect();
                let read = |i: isize| line[i.clamp(0, h as isize - 1) as usize];
                let mut sum: f32 = (-r..=r).map(read).sum();
                for y in 0..h {
                    let y0 = y as isize;
                    by_columns[y * w + x] =
                        (sum + (read(y0 - r - 1) + read(y0 + r + 1)) * part) * norm;
                    sum += read(y0 + r + 1) - read(y0 - r);
                }
            }
            for (i, (p, q)) in by_columns.iter().zip(&by_rows).enumerate() {
                assert_eq!(p.to_bits(), q.to_bits(), "radius {radius}: element {i}");
            }
        }
    }

    /// A blur spreads by the sigma it is asked for, small or large, so a
    /// view at a quarter of the size blurs by a quarter as much; and
    /// every step of the slider is a step.
    #[test]
    fn a_blur_spreads_by_its_sigma() {
        for sigma in [0.2f32, 0.25, 0.5, 1.0, 1.5, 2.0, 2.5, 3.3, 7.0, 12.0] {
            let (w, h) = (161usize, 161usize);
            let mut plane = vec![0.0f32; w * h];
            plane[80 * w + 80] = 1.0;
            blur_plane(&mut plane, w as u32, h as u32, sigma);
            let (mut sum, mut across) = (0.0f64, 0.0f64);
            for (i, c) in plane.iter().enumerate() {
                let dx = (i % w) as f64 - 80.0;
                // Past what it reaches there is only rounding, which this
                // far out would be weighed by its distance squared.
                if dx.abs() > plane_reach(sigma) as f64 {
                    continue;
                }
                sum += *c as f64;
                across += *c as f64 * dx * dx;
            }
            let spread = (across / sum).sqrt();
            assert!(
                (sum - 1.0).abs() < 1e-3,
                "sigma {sigma} keeps the light: {sum}"
            );
            assert!(
                (spread - sigma as f64).abs() < 0.02 * sigma as f64 + 1e-3,
                "sigma {sigma} spreads by {spread}"
            );
        }
    }

    fn full(surface: &Surface) -> ClipRect {
        ClipRect {
            x0: 0,
            y0: 0,
            x1: surface.width,
            y1: surface.height,
        }
    }

    #[test]
    fn blur_spreads_energy_and_roughly_conserves_it() {
        let mut s = Surface::new(31, 31);
        s.pixels[(15 * 31 + 15) as usize] = LinearRgba {
            r: 1.0,
            g: 0.5,
            b: 0.0,
            a: 1.0,
        };
        let clip = full(&s);
        gaussian_blur(&mut s, clip, 2.0, Beyond::Edge);

        assert!(s.get(15, 15).r < 1.0, "peak flattened");
        assert!(s.get(17, 15).r > 0.0, "energy spread to neighbors");
        let total: f32 = s.pixels.iter().map(|p| p.r).sum();
        assert!(
            (total - 1.0).abs() < 0.02,
            "energy roughly conserved, got {total}"
        );
    }

    #[test]
    fn zero_sigma_is_identity() {
        let mut s = Surface::new(4, 4);
        s.pixels[5] = LinearRgba {
            r: 0.3,
            g: 0.6,
            b: 0.9,
            a: 1.0,
        };
        let before = s.pixels.clone();
        let clip = full(&s);
        gaussian_blur(&mut s, clip, 0.0, Beyond::Edge);
        assert_eq!(s.pixels, before);
    }

    #[test]
    fn uniform_region_is_unchanged_by_blur() {
        let mut s = Surface::new(9, 9);
        let px = LinearRgba {
            r: 0.25,
            g: 0.5,
            b: 0.75,
            a: 1.0,
        };
        s.pixels.fill(px);
        let clip = full(&s);
        gaussian_blur(&mut s, clip, 3.0, Beyond::Edge);
        for p in &s.pixels {
            assert!((p.r - px.r).abs() < 1e-5 && (p.a - px.a).abs() < 1e-5);
        }
    }

    /// A blur is as wide as the sigma asked for.
    ///
    /// Everything else here says a blur *blurs*: the peak flattens,
    /// neighbours light up, the total is conserved, nothing happens at
    /// zero and a flat field is untouched. Every one of those holds for a
    /// blur at sixty per cent of the width it was asked for — and that
    /// mutation passes the whole workspace once the GPU crate is left
    /// out, which is to say the width of a blur was pinned by a test that
    /// self-skips.
    ///
    /// What pins a width is the second moment. Blur a single lit pixel
    /// and the result is a distribution; its variance is the square of
    /// the blur's effective standard deviation, and no amount of
    /// flattening or spreading gets that right by accident.
    ///
    /// The number to hold it to is sigma squared. It was 0.88 of it, what
    /// three boxes of the W3C's whole-pixel width deliver, and at small
    /// sigmas twice it; each box ends in a part of a pixel now (`box_of`),
    /// and `a_blur_spreads_by_its_sigma` holds the small ones.
    #[test]
    fn a_blur_is_as_wide_as_the_sigma_it_was_given() {
        for sigma in [5.0f32, 6.0, 8.0, 10.0, 12.0] {
            let n = 241u32;
            let mid = n / 2;
            let mut s = Surface::new(n, n);
            s.pixels[(mid * n + mid) as usize] = LinearRgba {
                r: 1.0,
                g: 0.0,
                b: 0.0,
                a: 1.0,
            };
            let clip = full(&s);
            gaussian_blur(&mut s, clip, sigma, Beyond::Edge);
            let (mut mass, mut second) = (0.0f64, 0.0f64);
            for y in 0..n {
                for x in 0..n {
                    let w = s.get(x, y).r as f64;
                    let dx = x as f64 - mid as f64;
                    mass += w;
                    second += w * dx * dx;
                }
            }
            assert!(
                (mass - 1.0).abs() < 1e-3,
                "the light is all still there at sigma {sigma} ({mass})"
            );
            let variance = second / mass;
            let want = (sigma * sigma) as f64;
            assert!(
                (variance - want).abs() < want * 0.01,
                "at sigma {sigma} the blur's variance is {variance:.2}, \
                 against the {want:.2} the three-box construction delivers"
            );
        }
    }
}
