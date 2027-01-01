//! Developing a camera's raw file with settings: the part of making a
//! photograph that can only be done before it is pixels.
//!
//! [`RawPhoto`] is the sensor's picture kept as the file gave it — the
//! black taken off, white at the top of sixteen bits, one value a
//! photosite — so it can be developed again, as often as asked, with
//! [`RawDevelop`]'s settings. What belongs here rather than in an
//! adjustment layer is what needs the sensor's own values:
//!
//! - **White balance** is a gain on each of the sensor's colours before
//!   the camera's matrix, which is where a light's colour is a single
//!   multiplication; done afterwards, on pixels already in sRGB, it is
//!   an approximation that tints the highlights. Asked for as a light's
//!   temperature in kelvin and a tint, as every raw developer asks: the
//!   colour of a light at that temperature (on the Planckian locus, by
//!   Kim's approximation) is carried into the camera's colours through its
//!   matrix, and the gains are what make that colour neutral.
//! - **Exposure and highlights** work on the values past white: the auto
//!   exposure puts the brightest hundredth of the picture at white, so
//!   there is a hundredth more above it that an 8-bit picture has
//!   already clipped, and highlights pulled down bring it back.
//! - The rest — contrast, shadows, whites, blacks, vibrance, saturation —
//!   are here so a photograph can leave the developer looking as meant,
//!   and are worked on brightness alone (a pixel's colour scaled, not
//!   each channel bent), so a curve does not shift a hue.
//!
//! The preview is the same arithmetic over a smaller picture: blocks of
//! photosites averaged a colour at a time ([`RawPreview`]), which skips the
//! demosaic and makes a slider's drag a matter of milliseconds. Both go
//! through [`Look::finish`], so the preview is the develop, smaller.

use crate::fringe::Fringes;
use crate::opcodes::{Frame, GainMap, Op};
use crate::raw::{camera_to_srgb, orient, Mosaic, Sample};
use crate::{CodecError, SourceImage};
use chitrakar_doc::RawDevelop;
use rayon::prelude::*;
use std::borrow::Cow;

/// The tile a colour filter's pattern is read into: twelve each way is a
/// whole number of every pattern there is (2×2 Bayer, 6×6 X-Trans, and
/// the odd 2×4 and 3×3).
const TILE: usize = 12;

/// Where white is in a photograph's kept values: half their range, so
/// that what is put back above it — a clipped highlight rebuilt, a gain
/// map's lift — has room. A sensor gives fourteen bits at most, so the
/// sixteen kept lose nothing.
const WHITE: f32 = 32767.0;

/// A demosaic's estimate, held off below nothing only: what is above
/// white is the highlight's own (`rebuild_highlights`), and the look
/// takes it to white.
#[inline]
fn bound(v: f32) -> f32 {
    v.max(0.0)
}

/// The sensor's picture, kept to be developed.
#[derive(Clone)]
pub struct RawPhoto {
    /// The size after the camera's crop, before its orientation.
    width: usize,
    height: usize,
    /// 1 for a mosaic, 3 for a raw already RGB.
    cpp: usize,
    /// Each sample, black off and white at [`WHITE`], cropped.
    data: Vec<u16>,
    /// The filter's colour at each site of a `TILE`-square tile, from the
    /// crop's corner: 0 red, 1 green, 2 blue (3, a second green, as 1).
    tile: [u8; TILE * TILE],
    /// Whether the pattern repeats every two sites both ways (Bayer).
    bayer: bool,
    /// For a pattern that is not Bayer (X-Trans): at each place in the
    /// tile and for each colour, the neighbours a site there averages for
    /// it — the 3×3's sites of that colour, or the 5×5's where the 3×3 has
    /// none. Worked out once rather than searched for at every site.
    taps: Vec<Vec<(i8, i8)>>,
    /// X-Trans's own demosaic, worked out once for the tile: at each
    /// place that is not green, for each of the four directions through
    /// it (across, down, and the two diagonals), how many sites away the
    /// nearest green is on either side (nought where it is more than
    /// three); and at each place, for red and for blue, the 5×5's sites
    /// of that colour. Empty for Bayer.
    xt_green: Vec<[(u8, u8); 4]>,
    xt_near: Vec<Vec<(i8, i8)>>,
    /// The camera's white balance, green as one.
    as_shot: [f32; 3],
    /// XYZ to the camera's colours; sRGB's own when it has none.
    xyz_to_cam: [[f32; 3]; 3],
    to_srgb: [[f32; 3]; 3],
    orientation: u8,
    /// The gain that puts the brightest hundredth at white, under the
    /// camera's own balance — fixed for the photograph, so a change of
    /// white balance is not also a change of exposure.
    auto_gain: f32,
    /// The photograph's middle: the median brightness under its own
    /// balance at `auto_gain`, which the base curve turns about.
    middle: f32,
    /// The lens corrections the camera wrote into the file, if any.
    pub(crate) lens: Option<Lens>,
    /// What a DNG's opcode list 3 says to do to the developed picture,
    /// and where the photograph sits in the area it was written for.
    pub(crate) dng: Option<(Frame, Vec<Op>)>,
    /// How it was taken, where the file said: what a lens profile is
    /// looked up by.
    pub(crate) shot: Option<crate::lensfun::Shot>,
    /// The lens's colour fringes as the photograph shows them, measured
    /// the first time a development asks (`RawDevelop::fringe`) and kept:
    /// the sensor's values do not change.
    fringes: std::sync::OnceLock<Option<Fringes>>,
}

/// A lens's corrections as the camera wrote them for one photograph (a
/// Fuji's RAF; `core/rawin` reads them): at each radius from the middle,
/// a fraction of the half-diagonal, the distortion in per cent, red's and
/// blue's scale against green as fractions, and the light that reaches
/// there in per cent of the middle's. Applied the way darktable applies
/// them: the light made even where the sensor caught it, then each point
/// of the picture taken from `1 + distortion/100` times as far out as it
/// lands (red and blue a little more or less), zoomed in just enough
/// that no corner is left with nothing in it.
#[derive(Debug, Clone, PartialEq)]
pub struct Lens {
    pub radii: Vec<f32>,
    pub distortion: Vec<f32>,
    pub red: Vec<f32>,
    pub blue: Vec<f32>,
    pub light: Vec<f32>,
}

/// How finely the lens's curves are tabled, over the square of the radius
/// (so that a pixel needs no square root to look one up).
const LENS_STEPS: usize = 1024;

impl Lens {
    /// Each list as long as the radii, the radii rising, every value
    /// finite: what is worth applying.
    fn usable(&self) -> bool {
        let n = self.radii.len();
        n >= 2
            && [&self.distortion, &self.red, &self.blue, &self.light]
                .iter()
                .all(|v| v.len() == n)
            && self.radii.windows(2).all(|w| w[0] < w[1])
            && [
                &self.radii,
                &self.distortion,
                &self.red,
                &self.blue,
                &self.light,
            ]
            .iter()
            .all(|v| v.iter().all(|x| x.is_finite()))
    }

    /// `base`'s distortion and light, if there is one, with red and blue
    /// scaled as `f` measured (whatever `base` said of them): tabled
    /// every twentieth of the half-diagonal, a little past the corner.
    fn with_fringes(base: Option<&Lens>, f: Fringes) -> Lens {
        let radii: Vec<f32> = (0..=26).map(|i| i as f32 * 0.05).collect();
        let of = |pick: fn(&Lens) -> &Vec<f32>, nought: f32, r: f32| {
            base.map_or(nought, |b| b.at(pick(b), nought, r))
        };
        Lens {
            distortion: radii
                .iter()
                .map(|&r| of(|l| &l.distortion, 0.0, r))
                .collect(),
            light: radii.iter().map(|&r| of(|l| &l.light, 100.0, r)).collect(),
            red: radii.iter().map(|&r| Fringes::at(f.red, r)).collect(),
            blue: radii.iter().map(|&r| Fringes::at(f.blue, r)).collect(),
            radii,
        }
    }

    /// Whether the light is made even anywhere (a lens measured for its
    /// fringes alone darkens nothing).
    fn shades(&self) -> bool {
        self.light.iter().any(|&v| (v - 100.0).abs() > 1e-4)
    }

    /// One of the curves at radius `r`, straight between the radii, held
    /// at the ends — from `at_nought` at the middle where the first
    /// radius is past it.
    fn at(&self, values: &[f32], at_nought: f32, r: f32) -> f32 {
        let (xs, ys) = (&self.radii, values);
        if r <= xs[0] {
            return if xs[0] > 0.0 {
                at_nought + (ys[0] - at_nought) * (r / xs[0]).max(0.0)
            } else {
                ys[0]
            };
        }
        let i = xs.partition_point(|&x| x <= r);
        if i >= xs.len() {
            return ys[ys.len() - 1];
        }
        let t = (r - xs[i - 1]) / (xs[i] - xs[i - 1]);
        ys[i - 1] + (ys[i] - ys[i - 1]) * t
    }

    /// What brightens a site whose radius squared is `rr`, tabled over
    /// `rr` from nought to one (the corner) and a little past.
    fn light_table(&self) -> Vec<f32> {
        (0..=LENS_STEPS)
            .map(|i| {
                let r = (i as f32 / LENS_STEPS as f32 * 1.25).sqrt();
                100.0 / self.at(&self.light, 100.0, r).max(10.0)
            })
            .collect()
    }

    /// The warp: for each channel, how many times as far out as a point
    /// lands its source is, tabled over the landing radius squared; and
    /// the zoom that keeps a picture `w` by `h` full to its edges. `None`
    /// where the curve folds back on itself, which no lens does.
    fn warp(&self, w: f32, h: f32) -> Option<Warp> {
        // From where a point comes from (a radius in the source) to where
        // it lands: `rin / m`, `m = 1 + distortion / 100`.
        const FINE: usize = 512;
        let mut lands = Vec::with_capacity(FINE + 1);
        for k in 0..=FINE {
            let rin = k as f32 / FINE as f32 * 1.2;
            let m = 1.0 + self.at(&self.distortion, 0.0, rin) / 100.0;
            if m <= 0.0 {
                return None;
            }
            let scale = [
                m * (1.0 + self.at(&self.red, 0.0, rin)),
                m,
                m * (1.0 + self.at(&self.blue, 0.0, rin)),
            ];
            lands.push((rin / m, scale));
        }
        if lands.windows(2).any(|w| w[1].0 <= w[0].0) {
            return None;
        }
        let most = lands[FINE].0 * lands[FINE].0;
        // Read back over where points land, by the radius squared.
        let mut table = Vec::with_capacity(LENS_STEPS + 1);
        let mut k = 0;
        for i in 0..=LENS_STEPS {
            let rr = i as f32 / LENS_STEPS as f32 * most;
            let r = rr.sqrt();
            while k + 1 < FINE && lands[k + 1].0 < r {
                k += 1;
            }
            let (a, b) = (lands[k], lands[(k + 1).min(FINE)]);
            let t = if b.0 > a.0 {
                ((r - a.0) / (b.0 - a.0)).clamp(0.0, 1.0)
            } else {
                0.0
            };
            table.push([0, 1, 2].map(|c| a.1[c] + (b.1[c] - a.1[c]) * t));
        }
        let half_diagonal = (w * w + h * h).sqrt() * 0.5;
        let per_rr = LENS_STEPS as f32 / most;
        let mut warp = Warp {
            table,
            step_of_rr: per_rr / (half_diagonal * half_diagonal),
            zoom: 1.0,
            inv_zoom: 1.0,
        };
        // The least zoom that keeps every edge's source inside the
        // picture, found by halving.
        let fits = |warp: &Warp| {
            let (hw, hh) = (w * 0.5, h * 0.5);
            (0..=64).all(|i| {
                let f = i as f32 / 64.0;
                [
                    (-hw + f * w, -hh),
                    (-hw + f * w, hh),
                    (-hw, -hh + f * h),
                    (hw, -hh + f * h),
                ]
                .iter()
                .all(|&(x, y)| {
                    (0..3).all(|c| {
                        let (sx, sy) = warp.source(x, y, c);
                        sx.abs() <= hw + 0.5 && sy.abs() <= hh + 0.5
                    })
                })
            })
        };
        if !fits(&warp) {
            let (mut lo, mut hi) = (1.0f32, 2.0f32);
            warp.set_zoom(hi);
            if !fits(&warp) {
                return None;
            }
            for _ in 0..30 {
                warp.set_zoom(0.5 * (lo + hi));
                if fits(&warp) {
                    hi = warp.zoom;
                } else {
                    lo = warp.zoom;
                }
            }
            warp.set_zoom(hi);
        }
        Some(warp)
    }
}

/// A plane `w` by `h` softened 1-2-1 across and then down, its edges
/// repeated.
fn soften(v: &[f32], w: usize, h: usize) -> Vec<f32> {
    let mut across = vec![0f32; w * h];
    for (row, out) in v.chunks_exact(w).zip(across.chunks_exact_mut(w)) {
        for x in 0..w {
            let (l, r) = (row[x.saturating_sub(1)], row[(x + 1).min(w - 1)]);
            out[x] = 0.25 * (l + r) + 0.5 * row[x];
        }
    }
    let mut out = vec![0f32; w * h];
    for y in 0..h {
        let (up, down) = (y.saturating_sub(1), (y + 1).min(h - 1));
        for x in 0..w {
            out[y * w + x] =
                0.25 * (across[up * w + x] + across[down * w + x]) + 0.5 * across[y * w + x];
        }
    }
    out
}

/// Brighten the sites of a region (rows `y0..y1`, columns `x0..x1`, as
/// `region` lays them out) of a photograph `w` by `h` by the lens's light
/// table, each by how far it is from the middle.
fn brighten(
    light: &[f32],
    sites: &mut [[f32; 3]],
    (w, h): (usize, usize),
    (y0, y1, x0, x1): (usize, usize, usize, usize),
) {
    let (hw, hh) = (w as f32 * 0.5, h as f32 * 0.5);
    let per_rr = LENS_STEPS as f32 / 1.25 / (hw * hw + hh * hh);
    let width = x1 - x0;
    for (row, y) in sites.chunks_mut(width.max(1)).zip(y0..y1) {
        let dy = y as f32 + 0.5 - hh;
        for (px, x) in row.iter_mut().zip(x0..x1) {
            let dx = x as f32 + 0.5 - hw;
            let f = ((dx * dx + dy * dy) * per_rr).min(LENS_STEPS as f32);
            let i = (f as i32).clamp(0, LENS_STEPS as i32 - 1) as usize;
            let gain = light[i] + (light[i + 1] - light[i]) * (f - i as f32);
            for v in px.iter_mut() {
                *v *= gain;
            }
        }
    }
}

/// [`Lens::warp`] made ready: for a point of the corrected picture, where
/// in the photograph each channel of it comes from.
struct Warp {
    /// Per channel, how many times as far out the source is, over the
    /// landing radius squared (in half-diagonals), `LENS_STEPS` steps to
    /// the table's end.
    table: Vec<[f32; 3]>,
    /// From a radius squared in pixels to a step of the table: worked
    /// out once, since a division a pixel was a quarter of the warp.
    step_of_rr: f32,
    zoom: f32,
    inv_zoom: f32,
}

impl Warp {
    fn set_zoom(&mut self, zoom: f32) {
        self.zoom = zoom;
        self.inv_zoom = 1.0 / zoom;
    }

    /// The source of channel `c` at (`x`, `y`) from the middle, in pixels
    /// from the middle.
    #[inline]
    fn source(&self, x: f32, y: f32, c: usize) -> (f32, f32) {
        let s = self.scales(x, y)[c];
        (x * self.inv_zoom * s, y * self.inv_zoom * s)
    }

    #[inline]
    fn scales(&self, x: f32, y: f32) -> [f32; 3] {
        let (qx, qy) = (x * self.inv_zoom, y * self.inv_zoom);
        let f = ((qx * qx + qy * qy) * self.step_of_rr).min(LENS_STEPS as f32);
        let i = (f as i32).clamp(0, LENS_STEPS as i32 - 1) as usize;
        let t = f - i as f32;
        let (a, b) = (self.table[i], self.table[i + 1]);
        [0, 1, 2].map(|c| a[c] + (b[c] - a[c]) * t)
    }
}

/// Where each channel of a point of a corrected picture comes from in
/// the photograph: offsets from its middle, in pixels, for the point's
/// own offset from the middle.
trait Geometry {
    fn sources(&self, x: f32, y: f32) -> [[f32; 2]; 3];
}

impl Geometry for Warp {
    #[inline]
    fn sources(&self, x: f32, y: f32) -> [[f32; 2]; 3] {
        let k = self.scales(x, y);
        let (qx, qy) = (x * self.inv_zoom, y * self.inv_zoom);
        [0, 1, 2].map(|c| [qx * k[c], qy * k[c]])
    }
}

/// A DNG's WarpRectilinear (opcode 1) laid on a photograph: its centre as
/// an offset from the photograph's middle, and the radius of one, both
/// in the photograph's pixels; one plane's polynomial, or three.
struct DngWarp {
    planes: Vec<[f32; 6]>,
    centre: [f32; 2],
    reach: f32,
    /// Fringes measured from the photograph, laid on over a warp that
    /// moves every colour alike, with one over the drawn picture's
    /// half-diagonal: such a warp straightens and leaves the fringes.
    fringes: Option<(Fringes, f32)>,
}

impl DngWarp {
    /// The warp in `ops`, for a photograph `w` by `h` at `frame` of the
    /// area it was written for, drawn at `scale` of its size.
    fn of(ops: &[Op], frame: &Frame, w: usize, h: usize, scale: f32) -> Option<DngWarp> {
        ops.iter().find_map(|op| match op {
            Op::Warp { planes, centre } => {
                let (aw, ah) = (frame.width as f32, frame.height as f32);
                let middle = [
                    frame.left as f32 + w as f32 * 0.5,
                    frame.top as f32 + h as f32 * 0.5,
                ];
                Some(DngWarp {
                    planes: planes.clone(),
                    centre: [
                        (centre[0] * aw - middle[0]) * scale,
                        (centre[1] * ah - middle[1]) * scale,
                    ],
                    reach: crate::opcodes::reach(*centre, aw, ah) * scale,
                    fringes: None,
                })
            }
            _ => None,
        })
    }
}

impl Geometry for DngWarp {
    #[inline]
    fn sources(&self, x: f32, y: f32) -> [[f32; 2]; 3] {
        let (dx, dy) = (
            (x - self.centre[0]) / self.reach,
            (y - self.centre[1]) / self.reach,
        );
        let rr = dx * dx + dy * dy;
        let mut out = [0, 1, 2].map(|c| {
            let [k0, k1, k2, k3, t0, t1] = self.planes[c.min(self.planes.len() - 1)];
            let ratio = k0 + rr * (k1 + rr * (k2 + rr * k3));
            let sx = dx * ratio + t0 * 2.0 * dx * dy + t1 * (rr + 2.0 * dx * dx);
            let sy = dy * ratio + t1 * 2.0 * dx * dy + t0 * (rr + 2.0 * dy * dy);
            [
                self.centre[0] + sx * self.reach,
                self.centre[1] + sy * self.reach,
            ]
        });
        // Red and blue each from as much further out on the sensor as the
        // lens spread them, as a lens's own fringes are laid on.
        if let Some((f, per_half_diagonal)) = &self.fringes {
            let rho = (x * x + y * y).sqrt() * per_half_diagonal;
            for (c, k) in [(0, f.red), (2, f.blue)] {
                let m = 1.0 + Fringes::at(k, rho);
                out[c] = [out[c][0] * m, out[c][1] * m];
            }
        }
        out
    }
}

/// Either lens's straightening.
enum Straighten {
    Radial(Warp),
    Dng(DngWarp),
}

impl Geometry for Straighten {
    #[inline]
    fn sources(&self, x: f32, y: f32) -> [[f32; 2]; 3] {
        match self {
            Straighten::Radial(w) => w.sources(x, y),
            Straighten::Dng(w) => w.sources(x, y),
        }
    }
}

/// Turn a picture upright by its EXIF orientation (as `orient` does) and,
/// where there is a lens to straighten, take each point from where the
/// lens put it, red, green and blue each from its own place, between
/// pixels by their four neighbours.
fn orient_through(
    px: Vec<u8>,
    w: usize,
    h: usize,
    o: u8,
    geometry: Option<&Straighten>,
) -> (usize, usize, Vec<u8>) {
    let Some(geometry) = geometry.filter(|_| w >= 2 && h >= 2) else {
        return orient(px, w, h, o);
    };
    let (hw, hh) = (w as f32 * 0.5, h as f32 * 0.5);
    // Source positions in 256ths of a pixel, kept short of the far edges
    // by a 256th so that the four neighbours are always there.
    let (most_x, most_y) = (((w - 1) * 256 - 1) as i32, ((h - 1) * 256 - 1) as i32);
    let (hw256, hh256) = ((hw - 0.5) * 256.0, (hh - 0.5) * 256.0);
    let (right, down) = (4, w * 4);
    // Straightened in the photograph's own rows, so that what each point
    // reads is near what the last one read, a row to a thread; then
    // turned as `orient` turns a picture.
    let mut straight = vec![0u8; w * h * 4];
    straight
        .par_chunks_mut(w * 4)
        .enumerate()
        .for_each(|(y, row)| {
            let qy = y as f32 + 0.5 - hh;
            for (x, out) in row.chunks_exact_mut(4).enumerate() {
                let qx = x as f32 + 0.5 - hw;
                let from = geometry.sources(qx, qy);
                let mut pixel = [0u8, 0, 0, 255];
                for (c, (o, f)) in pixel.iter_mut().zip(from).enumerate() {
                    // Pixel centres are at the halves. Into whole numbers
                    // first and held there: a float held and then made
                    // unsigned costs a saturating conversion each, and the
                    // two did most of a warp's time — the same answer, as
                    // both round toward nothing above nought.
                    let fx = ((f[0] * 256.0 + hw256) as i32).clamp(0, most_x) as usize;
                    let fy = ((f[1] * 256.0 + hh256) as i32).clamp(0, most_y) as usize;
                    let (tx, ty) = ((fx & 255) as u32, (fy & 255) as u32);
                    let at = ((fy >> 8) * w + (fx >> 8)) * 4 + c;
                    // The pixel, the one right of it, and the two below:
                    // one slice reaching all four, so one check.
                    let p = &px[at..at + down + right + 1];
                    let t = p[0] as u32 * (256 - tx) + p[right] as u32 * tx;
                    let b = p[down] as u32 * (256 - tx) + p[down + right] as u32 * tx;
                    *o = ((t * (256 - ty) + b * ty + 32768) >> 16) as u8;
                }
                out.copy_from_slice(&pixel);
            }
        });
    drop(px);
    orient(straight, w, h, o)
}

/// Lift a DNG's vignette and its gain maps off the sites of a region
/// (as `region` lays them out), whose (x, y) is at
/// `((x + 0.5) * scale - 0.5, ...)` of the photograph — one for the
/// photograph itself, a block's size for its preview.
fn dng_shade(
    ops: &[Op],
    frame: &Frame,
    sites: &mut [[f32; 3]],
    (y0, y1, x0, x1): (usize, usize, usize, usize),
    scale: (f32, f32),
) {
    let (aw, ah) = (frame.width as f32, frame.height as f32);
    let vignettes: Vec<([f32; 5], [f32; 2], f32)> = ops
        .iter()
        .filter_map(|op| match op {
            Op::Vignette { k, centre } => Some((
                *k,
                [centre[0] * aw, centre[1] * ah],
                1.0 / crate::opcodes::reach(*centre, aw, ah),
            )),
            _ => None,
        })
        .collect();
    let maps: Vec<&GainMap> = ops
        .iter()
        .filter_map(|op| match op {
            Op::Gain(g) => Some(g),
            _ => None,
        })
        .collect();
    if vignettes.is_empty() && maps.is_empty() {
        return;
    }
    let width = (x1 - x0).max(1);
    for (row, y) in sites.chunks_mut(width).zip(y0..y1) {
        let fy = (y as f32 + 0.5) * scale.1 - 0.5 + frame.top as f32;
        for (px, x) in row.iter_mut().zip(x0..x1) {
            let fx = (x as f32 + 0.5) * scale.0 - 0.5 + frame.left as f32;
            for (k, c, per) in &vignettes {
                let (dx, dy) = ((fx + 0.5 - c[0]) * per, (fy + 0.5 - c[1]) * per);
                let r2 = dx * dx + dy * dy;
                let g = 1.0 + r2 * (k[0] + r2 * (k[1] + r2 * (k[2] + r2 * (k[3] + r2 * k[4]))));
                for v in px.iter_mut() {
                    *v *= g;
                }
            }
            let (row_i, col_i) = (fy.round().max(0.0) as usize, fx.round().max(0.0) as usize);
            for map in &maps {
                if row_i < map.top || row_i >= map.bottom || col_i < map.left || col_i >= map.right
                {
                    continue;
                }
                for (c, v) in px.iter_mut().enumerate() {
                    if c >= map.plane && c < map.plane + map.planes {
                        *v *= map.gain(row_i, col_i, frame, c - map.plane);
                    }
                }
            }
        }
    }
}

/// A DNG's opcode list 2 on a photograph's sensor values: each gain map
/// multiplying the sites it is for (a phone's lens shading, a map for
/// each colour of the filter), and each table or polynomial put over them
/// (how a lossy DNG's eight bits are read), positions taken in the active
/// area.
pub(crate) fn mosaic_gains(photo: &mut RawPhoto, ops: &[Op], frame: &Frame) {
    let (w, h, cpp) = (photo.width, photo.height, photo.cpp);
    for op in ops {
        if let Op::Tones(map) = op {
            // What each value a sample can have becomes, worked out once.
            let lut: Vec<u16> = (0..=u16::MAX)
                .map(|v| (map.tones.at(v as f32 / WHITE) * WHITE + 0.5) as u16)
                .collect();
            for y in 0..h {
                for x in 0..w {
                    if !map.covers(y + frame.top, x + frame.left) {
                        continue;
                    }
                    for plane in map.plane..(map.plane + map.planes).min(cpp) {
                        let v = &mut photo.data[(y * w + x) * cpp + plane];
                        *v = lut[*v as usize];
                    }
                }
            }
            continue;
        }
        let Op::Gain(map) = op else { continue };
        for plane in map.plane..(map.plane + map.planes).min(cpp) {
            let p = plane - map.plane;
            // The first row (column) of the photograph the map is for:
            // inside its rectangle and on its pitch.
            let first = |start: usize, offset: usize, pitch: usize| {
                let from = start.max(offset);
                from + (pitch - (from - start) % pitch) % pitch - offset
            };
            let (r0, c0) = (
                first(map.top, frame.top, map.row_pitch),
                first(map.left, frame.left, map.col_pitch),
            );
            let mut y = r0;
            while y < h && y + frame.top < map.bottom {
                let mut x = c0;
                while x < w && x + frame.left < map.right {
                    let g = map.gain(y + frame.top, x + frame.left, frame, p);
                    let at = (y * w + x) * cpp + plane;
                    photo.data[at] = (photo.data[at] as f32 * g + 0.5).min(65535.0) as u16;
                    x += map.col_pitch;
                }
                y += map.row_pitch;
            }
        }
    }
}

/// XYZ to linear sRGB's primaries, which stand in as the camera's matrix
/// for a camera nobody measured.
const XYZ_TO_SRGB: [[f32; 3]; 3] = [
    [3.240_454, -1.537_139, -0.498_531_4],
    [-0.969_266, 1.876_010_8, 0.041_556],
    [0.055_643_4, -0.204_025_9, 1.057_225_2],
];

/// For each place in a tile and each colour, the offsets of the sites of
/// that colour in the 3×3 round it, or in the 5×5 where the 3×3 has none,
/// in the order `demosaic_at` visits them (row by row).
fn taps_of(tile: &[u8; TILE * TILE]) -> Vec<Vec<(i8, i8)>> {
    let colour = |y: isize, x: isize| {
        tile[(y.rem_euclid(TILE as isize) as usize) * TILE + x.rem_euclid(TILE as isize) as usize]
            as usize
    };
    let mut out = Vec::with_capacity(TILE * TILE * 3);
    for y in 0..TILE as isize {
        for x in 0..TILE as isize {
            for c in 0..3 {
                let mut taps = Vec::new();
                for reach in [1isize, 2] {
                    for dy in -reach..=reach {
                        for dx in -reach..=reach {
                            if colour(y + dy, x + dx) == c {
                                taps.push((dy as i8, dx as i8));
                            }
                        }
                    }
                    if !taps.is_empty() {
                        break;
                    }
                }
                out.push(taps);
            }
        }
    }
    out
}

/// The directions X-Trans's green is looked for along: across, down,
/// and the two diagonals.
const DIRECTIONS: [(isize, isize); 4] = [(0, 1), (1, 0), (1, 1), (1, -1)];

/// For each place in a tile, for each of [`DIRECTIONS`], the steps to the
/// nearest green ahead and behind, within three; (0, 0) where there is
/// none on one side or the place is green itself.
fn greens_of(tile: &[u8; TILE * TILE]) -> Vec<[(u8, u8); 4]> {
    let colour = |y: isize, x: isize| {
        tile[(y.rem_euclid(TILE as isize) as usize) * TILE + x.rem_euclid(TILE as isize) as usize]
    };
    let mut out = Vec::with_capacity(TILE * TILE);
    for y in 0..TILE as isize {
        for x in 0..TILE as isize {
            out.push(DIRECTIONS.map(|(dy, dx)| {
                if colour(y, x) == 1 {
                    return (0, 0);
                }
                let first = |sign: isize| {
                    (1..=3)
                        .find(|k| colour(y + sign * dy * k, x + sign * dx * k) == 1)
                        .unwrap_or(0) as u8
                };
                match (first(1), first(-1)) {
                    (0, _) | (_, 0) => (0, 0),
                    found => found,
                }
            }));
        }
    }
    out
}

/// For each place in a tile and each colour, the 5×5's sites of that
/// colour, the place itself left out.
fn near_of(tile: &[u8; TILE * TILE]) -> Vec<Vec<(i8, i8)>> {
    let colour = |y: isize, x: isize| {
        tile[(y.rem_euclid(TILE as isize) as usize) * TILE + x.rem_euclid(TILE as isize) as usize]
            as usize
    };
    let mut out = Vec::with_capacity(TILE * TILE * 3);
    for y in 0..TILE as isize {
        for x in 0..TILE as isize {
            for c in 0..3 {
                let mut near = Vec::new();
                for dy in -2isize..=2 {
                    for dx in -2isize..=2 {
                        if (dy, dx) != (0, 0) && colour(y + dy, x + dx) == c {
                            near.push((dy as i8, dx as i8));
                        }
                    }
                }
                out.push(near);
            }
        }
    }
    out
}

fn bad(what: impl std::fmt::Display) -> CodecError {
    CodecError::Format(format!("camera raw: {what}"))
}

/// The sites of rows `ry0..ry1`, columns `rx0..rx1`, each as its index in
/// planes `stride` wide whose first is at `base`, its place in the tile,
/// and its colour.
fn each_site(
    tile: &[u8; TILE * TILE],
    base: usize,
    stride: usize,
    (ry0, ry1, rx0, rx1): (usize, usize, usize, usize),
) -> impl Iterator<Item = (usize, usize, usize)> + '_ {
    (ry0..ry1).flat_map(move |y| {
        let tile_row = (y % TILE) * TILE;
        let row = base + (y - ry0) * stride;
        // The column in the tile stepped along rather than worked out
        // by a remainder at every site, which is a division each.
        (0..rx1.saturating_sub(rx0)).scan(rx0 % TILE, move |col, k| {
            let p = tile_row + *col;
            *col = if *col + 1 == TILE { 0 } else { *col + 1 };
            Some((row + k, p, tile[p] as usize))
        })
    })
}

/// X-Trans's working space for a region (`RawPhoto::region`): each
/// site's balanced value, the first green, red and blue at the greens,
/// and the second green, each over the region and the sites round it.
#[derive(Default)]
struct Planes {
    site: Vec<f32>,
    green: Vec<f32>,
    red: Vec<f32>,
    blue: Vec<f32>,
    second: Vec<f32>,
}

impl RawPhoto {
    /// Keep a mosaic to develop.
    pub fn from_mosaic<T: Sample>(m: &Mosaic<T>) -> Result<RawPhoto, CodecError> {
        let [top, right, bottom, left] = m.crops;
        if m.cpp != 1 && m.cpp != 3 {
            return Err(bad(format!("{} samples a photosite are not read", m.cpp)));
        }
        if m.width <= left + right || m.height <= top + bottom {
            return Err(bad("cropped to nothing"));
        }
        if m.data.len() < m.width * m.height * m.cpp {
            return Err(bad("fewer samples than the sensor is big"));
        }
        let (w, h) = (m.width - left - right, m.height - top - bottom);
        let mut tile = [1u8; TILE * TILE];
        if m.cpp == 1 {
            for r in 0..TILE {
                for c in 0..TILE {
                    let k = (m.color_at)(r + top, c + left).min(3);
                    tile[r * TILE + c] = if k == 3 { 1 } else { k as u8 };
                }
            }
        }
        let bayer = (0..TILE)
            .all(|r| (0..TILE).all(|c| tile[r * TILE + c] == tile[(r % 2) * TILE + c % 2]));
        // Black off and white at 65535, a colour's levels each. The
        // filter's colours are read once for a square the pattern repeats
        // within (the packed form's 48) rather than asked of `color_at` at
        // every one of forty million sites; a raw already RGB takes each
        // sample's colour from its place in the site.
        // Rounded by adding a half and cutting, which for what is never
        // negative is `round` without its library call — the call kept the
        // loop from being vectorised, and was most of its time.
        let scale = [0, 1, 2, 3].map(|k| WHITE / (m.white[k] - m.black[k]).max(1.0));
        let level =
            |v: f32, k: usize| (((v - m.black[k]) * scale[k]).clamp(0.0, 65535.0) + 0.5) as u16;
        const SQUARE: usize = 48;
        let mut data = Vec::with_capacity(w * h * m.cpp);
        if m.cpp == 3 {
            for y in top..top + h {
                let row = &m.data[(y * m.width + left) * 3..(y * m.width + left + w) * 3];
                data.extend(row.iter().enumerate().map(|(i, v)| level(v.value(), i % 3)));
            }
        } else {
            let mut kinds = [0u8; SQUARE * SQUARE];
            for (i, k) in kinds.iter_mut().enumerate() {
                *k = (m.color_at)(top + i / SQUARE, left + i % SQUARE).min(3) as u8;
            }
            for (r, y) in (top..top + h).enumerate() {
                let along = &kinds[(r % SQUARE) * SQUARE..][..SQUARE];
                let row = &m.data[y * m.width + left..y * m.width + left + w];
                for part in row.chunks(SQUARE) {
                    data.extend(
                        part.iter()
                            .zip(along)
                            .map(|(v, k)| level(v.value(), *k as usize)),
                    );
                }
            }
        }
        let ok = |v: f32| v.is_finite() && v > 0.0;
        let g = if ok(m.wb[1]) { m.wb[1] } else { 1.0 };
        let one = |c: usize| if ok(m.wb[c]) { m.wb[c] / g } else { 1.0 };
        let measured = m.xyz_to_cam[..3].iter().flatten().any(|v| *v != 0.0);
        let xyz_to_cam = if measured {
            [m.xyz_to_cam[0], m.xyz_to_cam[1], m.xyz_to_cam[2]]
        } else {
            XYZ_TO_SRGB
        };
        let mut photo = RawPhoto {
            width: w,
            height: h,
            cpp: m.cpp,
            data,
            tile,
            bayer,
            taps: if bayer || m.cpp == 3 {
                Vec::new()
            } else {
                taps_of(&tile)
            },
            xt_green: if bayer || m.cpp == 3 {
                Vec::new()
            } else {
                greens_of(&tile)
            },
            xt_near: if bayer || m.cpp == 3 {
                Vec::new()
            } else {
                near_of(&tile)
            },
            as_shot: [one(0), 1.0, one(2)],
            xyz_to_cam,
            to_srgb: camera_to_srgb(&m.xyz_to_cam),
            orientation: m.orientation,
            auto_gain: 1.0,
            middle: MIDDLE,
            lens: None,
            dng: None,
            shot: None,
            fringes: std::sync::OnceLock::new(),
        };
        photo.rebuild_highlights();
        (photo.auto_gain, photo.middle) = photo.measure();
        Ok(photo)
    }

    /// The lens corrections to develop with: the file's (or a lens
    /// profile's), unless the settings leave them off or they are not
    /// worth applying; and where the settings ask for the fringes to be
    /// taken out, the fringes measured from the photograph in place of
    /// any the file gives, with the file's other corrections. Measured
    /// beside a Fuji's own figures on an X-T5's photographs, the measure
    /// left the crisper edges where they differed, so it is the one the
    /// box asks for.
    fn lens_for(&self, s: &RawDevelop) -> Option<Cow<'_, Lens>> {
        let file = self.lens.as_ref().filter(|l| !s.uncorrected && l.usable());
        if s.fringe && !self.dng_warps(s) {
            if let Some(f) = self.fringes() {
                let lens = Lens::with_fringes(file, f);
                if lens.warp(self.width as f32, self.height as f32).is_some() {
                    return Some(Cow::Owned(lens));
                }
            }
        }
        file.map(Cow::Borrowed)
    }

    /// Whether the DNG's warp is to be laid on, which is a lens's
    /// straightening of its own and may take the fringes out with it.
    fn dng_warps(&self, s: &RawDevelop) -> bool {
        self.dng_for(s)
            .is_some_and(|(_, ops)| ops.iter().any(|op| matches!(op, Op::Warp { .. })))
    }

    /// The fringes the photograph shows (measured once); `None` where it
    /// has too few edges to say, or they are too small to be worth
    /// moving the colours for.
    pub fn fringes(&self) -> Option<Fringes> {
        *self.fringes.get_or_init(|| {
            let planes = self.fringe_planes()?;
            let f = crate::fringe::measure(&planes)?;
            (f.most(planes.half_diagonal) >= 0.15).then_some(f)
        })
    }

    /// The sensor read for [`crate::fringe::measure`]: each colour from
    /// its own sites alone (so none is guessed from another, as a
    /// demosaic does), weighted by nearness, at points every two sites
    /// for Bayer and a raw already RGB and every three for X-Trans — all
    /// three colours at the same points.
    fn fringe_planes(&self) -> Option<crate::fringe::Planes> {
        let step = if self.cpp == 3 || self.bayer { 2 } else { 3 };
        let (w, h) = (self.width, self.height);
        let (pw, ph) = (w / step, h / step);
        if pw < 8 || ph < 8 {
            return None;
        }
        // Weights over the sites within `reach` of a point, which falls
        // at a block's middle (between sites for an even step).
        let reach = step as isize + 1;
        let sigma = 0.6 * step as f32;
        let centre = step as f32 * 0.5;
        let weights: Vec<(isize, isize, f32)> = (-reach..step as isize + reach)
            .flat_map(|dy| (-reach..step as isize + reach).map(move |dx| (dy, dx)))
            .filter_map(|(dy, dx)| {
                let (ex, ey) = (dx as f32 + 0.5 - centre, dy as f32 + 0.5 - centre);
                let d2 = ex * ex + ey * ey;
                let r = reach as f32 + 0.5 * step as f32;
                (d2 <= r * r).then(|| (dy, dx, (-d2 / (2.0 * sigma * sigma)).exp()))
            })
            .collect();
        let middle = [centre - w as f32 * 0.5, centre - h as f32 * 0.5];
        let origin = [middle; 3];
        let rows: Vec<([Vec<f32>; 3], Vec<bool>)> = (0..ph)
            .into_par_iter()
            .map(|by| {
                let mut colours = [vec![0f32; pw], vec![0f32; pw], vec![0f32; pw]];
                let mut clipped = vec![false; pw];
                for bx in 0..pw {
                    let (mut sum, mut n) = ([0f32; 3], [0f32; 3]);
                    let (y0, x0) = ((by * step) as isize, (bx * step) as isize);
                    for &(dy, dx, wt) in &weights {
                        let (y, x) = (y0 + dy, x0 + dx);
                        if y < 0 || x < 0 || y >= h as isize || x >= w as isize {
                            continue;
                        }
                        let (y, x) = (y as usize, x as usize);
                        for k in 0..self.cpp {
                            let c = if self.cpp == 3 { k } else { self.color(y, x) };
                            let v = self.sample(y, x, k);
                            clipped[bx] |= v >= 0.97;
                            sum[c] += v * wt;
                            n[c] += wt;
                        }
                    }
                    for c in 0..3 {
                        colours[c][bx] = if n[c] > 0.0 {
                            (sum[c] / n[c]).max(0.0).sqrt()
                        } else {
                            0.0
                        };
                    }
                }
                (colours, clipped)
            })
            .collect();
        let mut colours = [
            Vec::with_capacity(pw * ph),
            Vec::with_capacity(pw * ph),
            Vec::with_capacity(pw * ph),
        ];
        let mut clipped = Vec::with_capacity(pw * ph);
        for (row, bad) in rows {
            for (all, part) in colours.iter_mut().zip(row) {
                all.extend(part);
            }
            clipped.extend(bad);
        }
        // Softened a little (1-2-1 each way), which steadies the slopes
        // the measure reads and lets it see a shift of a block or more.
        for plane in &mut colours {
            *plane = soften(plane, pw, ph);
        }
        // A clipped block's neighbours are let go of with it.
        let mut bad = clipped.clone();
        for by in 0..ph {
            for bx in 0..pw {
                if clipped[by * pw + bx] {
                    for yy in by.saturating_sub(1)..(by + 2).min(ph) {
                        for xx in bx.saturating_sub(1)..(bx + 2).min(pw) {
                            bad[yy * pw + xx] = true;
                        }
                    }
                }
            }
        }
        Some(crate::fringe::Planes {
            width: pw,
            height: ph,
            block: step as f32,
            colours,
            bad,
            origin,
            half_diagonal: ((w * w + h * h) as f32).sqrt() * 0.5,
        })
    }

    /// What the DNG says to do to the developed picture, unless the
    /// settings leave the lens's corrections off.
    fn dng_for(&self, s: &RawDevelop) -> Option<&(Frame, Vec<Op>)> {
        self.dng.as_ref().filter(|_| !s.uncorrected)
    }

    /// Whether the file carries lens corrections this photograph can use:
    /// a Fuji's, or a DNG's vignette, gain map or warp.
    pub fn has_lens(&self) -> bool {
        self.lens.as_ref().is_some_and(Lens::usable) || self.dng.is_some()
    }

    /// How the photograph was taken, if the file said.
    pub fn shot(&self) -> Option<&crate::lensfun::Shot> {
        self.shot.as_ref()
    }

    /// Corrections for a lens the file does not carry itself (from a lens
    /// profile), applied as the file's own would be.
    pub fn give_lens(&mut self, lens: Lens) {
        self.lens = Some(lens);
    }

    /// The straightening to develop with, for the photograph drawn at
    /// `w` by `h` (its own size, or its preview's).
    fn straighten(&self, s: &RawDevelop, w: usize, h: usize) -> Option<Straighten> {
        if let Some(lens) = self.lens_for(s) {
            return lens.warp(w as f32, h as f32).map(Straighten::Radial);
        }
        let (frame, ops) = self.dng_for(s)?;
        let scale = w as f32 / self.width as f32;
        let mut warp = DngWarp::of(ops, frame, self.width, self.height, scale)?;
        // A warp that moves every colour alike (a phone's, one plane)
        // straightens and leaves the fringes: asked to, they are measured
        // and laid on with it. Passed over, the box did nothing on such a
        // file but where the file's corrections were turned off too.
        let alike = warp.planes.windows(2).all(|p| p[0] == p[1]);
        if s.fringe && alike {
            if let Some(f) = self.fringes() {
                let half_diagonal = ((w * w + h * h) as f32).sqrt() * 0.5;
                warp.fringes = Some((f, 1.0 / half_diagonal.max(1.0)));
            }
        }
        Some(Straighten::Dng(warp))
    }

    /// The exposure worked out again, once the sensor's values have
    /// changed (a DNG's gain maps).
    pub(crate) fn remeasure(&mut self) {
        (self.auto_gain, self.middle) = self.measure();
    }

    /// Clipped highlights rebuilt from the colours that did not clip, as
    /// darktable's "inpaint opposed" does: a site the sensor clipped keeps
    /// at least what it reached, and is raised to what the other colours
    /// round it say it would have been — their mean, in cube roots, moved
    /// by how far this colour stood from the others where it did not clip
    /// beside a clipped site (once for the photograph, a colour each).
    /// Where every colour round a site clipped there is nothing to go by,
    /// and all of them are put at the brightest clipped colour's level:
    /// white, not the balance's own magenta that a darkened sky would
    /// otherwise show.
    fn rebuild_highlights(&mut self) {
        let clipped = (WHITE * 0.995) as u16;
        if !self.data.iter().any(|&v| v >= clipped) {
            return;
        }
        let (w, h, cpp) = (self.width, self.height, self.cpp);
        let gains = self.as_shot;
        // The sites at (y, x): colour and index, one for a mosaic, three
        // for a raw already RGB.
        let sites =
            |y: usize, x: usize| -> std::iter::Take<std::array::IntoIter<(usize, usize), 3>> {
                let p = y * w + x;
                let all = if cpp == 1 {
                    [(self.color(y, x), p), (0, 0), (0, 0)]
                } else {
                    [(0, p * 3), (1, p * 3 + 1), (2, p * 3 + 2)]
                };
                all.into_iter().take(cpp)
            };
        let balanced = |i: usize, c: usize| self.data[i] as f32 / WHITE * gains[c];
        // The mean of the other colours round (y, x), in cube roots: each
        // colour's mean, then theirs. With `unclipped`, only what did not
        // clip is asked.
        let opposed = |y: usize, x: usize, c: usize, unclipped: bool| -> Option<f32> {
            let (mut sum, mut n) = ([0f32; 3], [0u32; 3]);
            for yy in y.saturating_sub(2)..(y + 3).min(h) {
                for xx in x.saturating_sub(2)..(x + 3).min(w) {
                    for (k, i) in sites(yy, xx) {
                        if k != c && !(unclipped && self.data[i] >= clipped) {
                            sum[k] += balanced(i, k);
                            n[k] += 1;
                        }
                    }
                }
            }
            let means: Vec<f32> = (0..3)
                .filter(|&k| n[k] > 0)
                .map(|k| (sum[k] / n[k] as f32).cbrt())
                .collect();
            (!means.is_empty()).then(|| means.iter().sum::<f32>() / means.len() as f32)
        };
        // The clipped sites, and which pixels hold one.
        let mut todo = Vec::new();
        let mut hit = vec![0u32; w * h];
        for (i, _) in self.data.iter().enumerate().filter(|(_, v)| **v >= clipped) {
            let (p, c) = (
                i / cpp,
                if cpp == 1 {
                    self.color(i / w, i % w)
                } else {
                    i % 3
                },
            );
            todo.push((p / w, p % w, c, i));
            hit[p] = 1;
        }
        // How far each colour stands from the others, measured near what
        // clipped (within four sites) where nothing round the site did:
        // measured at the very edge, the colours a site was compared with
        // reached into the highlight, whose unclipped red in a white sky
        // said green and blue stood far below it, and the sky came back
        // magenta.
        let near = boxed(&hit, w, h, 4);
        let round = boxed(&hit, w, h, 2);
        let (mut off, mut count) = ([0f32; 3], [0u32; 3]);
        for p in (0..w * h).filter(|&p| near[p] > 0 && round[p] == 0) {
            let (y, x) = (p / w, p % w);
            for (c, i) in sites(y, x) {
                if let Some(o) = opposed(y, x, c, true) {
                    off[c] += balanced(i, c).cbrt() - o;
                    count[c] += 1;
                }
            }
        }
        let off = [0, 1, 2].map(|c| {
            if count[c] > 0 {
                off[c] / count[c] as f32
            } else {
                0.0
            }
        });
        let top = gains[0].max(gains[1]).max(gains[2]);
        // Whether every colour round (y, x) clipped.
        let blown = |y: usize, x: usize, c: usize| {
            let mut other = [false; 3];
            let mut unclipped = [false; 3];
            for yy in y.saturating_sub(1)..(y + 2).min(h) {
                for xx in x.saturating_sub(1)..(x + 2).min(w) {
                    for (k, i) in sites(yy, xx) {
                        if k != c {
                            other[k] = true;
                            unclipped[k] |= self.data[i] < clipped;
                        }
                    }
                }
            }
            !(0..3).any(|k| other[k] && unclipped[k])
        };
        let rebuilt: Vec<(usize, u16)> = todo
            .iter()
            .filter_map(|&(y, x, c, i)| {
                let now = balanced(i, c);
                let guess = if blown(y, x, c) {
                    top
                } else {
                    (opposed(y, x, c, false)? + off[c]).max(0.0).powi(3)
                };
                (guess > now).then(|| (i, (guess / gains[c] * WHITE).min(65535.0) as u16))
            })
            .collect();
        for (i, v) in rebuilt {
            self.data[i] = v;
        }
    }

    /// The developed size, after the camera's orientation.
    pub fn size(&self) -> (u32, u32) {
        if self.orientation >= 5 && self.orientation <= 8 {
            (self.height as u32, self.width as u32)
        } else {
            (self.width as u32, self.height as u32)
        }
    }

    #[inline]
    fn color(&self, y: usize, x: usize) -> usize {
        self.tile[(y % TILE) * TILE + x % TILE] as usize
    }

    /// A sample, as a fraction of white.
    #[inline]
    fn sample(&self, y: usize, x: usize, s: usize) -> f32 {
        self.data[(y * self.width + x) * self.cpp + s] as f32 * (1.0 / WHITE)
    }

    /// dcraw's exposure: the brightest hundredth at white, judged from
    /// every fourth site each way under the camera's own balance. Never
    /// darker than the sensor recorded, nor more than four stops brighter.
    ///
    /// And, under that gain, the photograph's middle: its median
    /// brightness, which the base curve turns about (18% where there is
    /// nothing to take one from).
    fn measure(&self) -> (f32, f32) {
        let wb = self.as_shot;
        let n = (self.width / 4 + 1) * (self.height / 4 + 1);
        let (mut brightest, mut brightness) = (Vec::with_capacity(n), Vec::with_capacity(n));
        for y in (0..self.height).step_by(4) {
            for x in (0..self.width).step_by(4) {
                let c = mul3(&self.to_srgb, self.demosaic_at(y, x, &wb));
                brightest.push(c[0].max(c[1]).max(c[2]));
                brightness.push(luma(c));
            }
        }
        if brightest.is_empty() {
            return (1.0, MIDDLE);
        }
        let at = (((brightest.len() as f32) * 0.99) as usize).min(brightest.len() - 1);
        let (_, p99, _) = brightest.select_nth_unstable_by(at, f32::total_cmp);
        let gain = if *p99 > 1e-4 {
            (1.0 / *p99).clamp(1.0, 16.0)
        } else {
            1.0
        };
        let half = brightness.len() / 2;
        let (_, median, _) = brightness.select_nth_unstable_by(half, f32::total_cmp);
        let middle = *median * gain;
        (
            gain,
            if middle > 1e-4 {
                middle.min(1.0)
            } else {
                MIDDLE
            },
        )
    }

    /// The three colours at a site, balanced: its own, and each missing
    /// one the average of that colour's sites in the 3×3 round it — or,
    /// where there are none (X-Trans), the 5×5. Not held at white: what is
    /// above it is either light the sensor caught under a colour's gain or
    /// a clipped highlight rebuilt (`rebuild_highlights`), and the look
    /// takes it to white by losing its colour.
    fn demosaic_at(&self, y: usize, x: usize, wb: &[f32; 3]) -> [f32; 3] {
        let site = |y: usize, x: usize, c: usize| {
            self.sample(y, x, if self.cpp == 3 { c } else { 0 }) * wb[c]
        };
        if self.cpp == 3 {
            return [site(y, x, 0), site(y, x, 1), site(y, x, 2)];
        }
        if self.bayer {
            return self.malvar_at(y, x, wb);
        }
        let own = self.color(y, x);
        let mut out = [0f32; 3];
        // Two sites in from every edge the whole 5×5 is there, and the
        // neighbours are the tile's list, summed in the same order.
        if y >= 2 && x >= 2 && y + 2 < self.height && x + 2 < self.width {
            let at = ((y % TILE) * TILE + x % TILE) * 3;
            for (c, slot) in out.iter_mut().enumerate() {
                if c == own {
                    *slot = site(y, x, c);
                    continue;
                }
                let taps = &self.taps[at + c];
                if !taps.is_empty() {
                    let sum: f32 = taps
                        .iter()
                        .map(|&(dy, dx)| {
                            site(
                                (y as isize + dy as isize) as usize,
                                (x as isize + dx as isize) as usize,
                                c,
                            )
                        })
                        .fold(0.0, |a, b| a + b);
                    *slot = sum / taps.len() as f32;
                }
            }
            return out;
        }
        self.searched(y, x, wb)
    }

    /// The colours a site of a pattern other than Bayer lacks, found by
    /// looking round it: the 3×3's sites of each, or the 5×5's. What
    /// `demosaic_at` does at the edges, and what its tile's lists stand
    /// for everywhere else.
    fn searched(&self, y: usize, x: usize, wb: &[f32; 3]) -> [f32; 3] {
        let site = |y: usize, x: usize, c: usize| self.sample(y, x, 0) * wb[c];
        let own = self.color(y, x);
        let mut out = [0f32; 3];
        for (c, slot) in out.iter_mut().enumerate() {
            if c == own {
                *slot = site(y, x, c);
                continue;
            }
            for reach in [1isize, 2] {
                let (mut sum, mut n) = (0f32, 0u32);
                for dy in -reach..=reach {
                    let yy = y as isize + dy;
                    if yy < 0 || yy >= self.height as isize {
                        continue;
                    }
                    for dx in -reach..=reach {
                        let xx = x as isize + dx;
                        if xx < 0 || xx >= self.width as isize {
                            continue;
                        }
                        let (yy, xx) = (yy as usize, xx as usize);
                        if self.color(yy, xx) == c {
                            sum += site(yy, xx, c);
                            n += 1;
                        }
                    }
                }
                if n > 0 {
                    *slot = sum / n as f32;
                    break;
                }
            }
        }
        out
    }

    /// The three colours over a rectangle of sites (rows `y0..y1`,
    /// columns `x0..x1`), row by row: each site as [`demosaic_at`] has it,
    /// except X-Trans away from the edges, which has a demosaic of its
    /// own ([`x_trans_region`]).
    ///
    /// Written into `out` (emptied first); `planes` is X-Trans's working
    /// space, kept from one call to the next so a photograph developed in
    /// bands asks for it once rather than once a band.
    fn region(
        &self,
        (y0, y1, x0, x1): (usize, usize, usize, usize),
        wb: &[f32; 3],
        planes: &mut Planes,
        out: &mut Vec<[f32; 3]>,
    ) {
        out.clear();
        if self.xt_green.is_empty() {
            for y in y0..y1 {
                for x in x0..x1 {
                    out.push(self.demosaic_at(y, x, wb));
                }
            }
            return;
        }
        self.x_trans_region((y0, y1, x0, x1), wb, planes, out)
    }

    /// X-Trans, green first and the rest by how they differ from it.
    ///
    /// Green is most of the sensor (twenty sites in thirty-six) and holds
    /// most of the detail, so it is made whole first: at a red or blue
    /// site, from the nearest greens either side along each of four
    /// directions, each line weighted by how little green changes along
    /// it — so an edge is followed rather than averaged across. Then red
    /// and blue: not their neighbours' average, which blurs them and
    /// fringes edges with colour, but green here plus how far red (or
    /// blue) stood from green at the 5×5's sites of it, those most like
    /// this site in green counting most — a colour's difference from
    /// green changes slowly where green changes fast. Then green once more
    /// at red and blue, now from the site's own colour and how far green
    /// stood from that colour along the same lines, half and half with
    /// the first green (the site's own colour brings detail, and its
    /// noise), and red and blue again from it.
    ///
    /// Judged against photographs whose every colour was measured
    /// (`demosaic_against_truth`): 0.4 to 2.5 dB closer than the plain
    /// average it replaced, and closer than Bayer's own demosaic here on
    /// six pictures of seven. Ten sites in from the edges; the plain
    /// average there.
    fn x_trans_region(
        &self,
        (y0, y1, x0, x1): (usize, usize, usize, usize),
        wb: &[f32; 3],
        planes: &mut Planes,
        out: &mut Vec<[f32; 3]>,
    ) {
        const REACH: usize = 10;
        let (w, h) = (self.width, self.height);
        // Every plane is laid out over the region and the ten sites round
        // it, as far as the sensor goes; each pass fills what the next
        // reads, and nothing it reads is past the sensor.
        let (fy0, fy1) = (y0.saturating_sub(REACH), (y1 + REACH).min(h));
        let (fx0, fx1) = (x0.saturating_sub(REACH), (x1 + REACH).min(w));
        let fw = fx1 - fx0;
        let at = |y: usize, x: usize| (y - fy0) * fw + x - fx0;
        // The rows and columns a pass fills: the region grown by what the
        // passes after it read, kept `m` sites in from the sensor's edges.
        let span = |m: usize| {
            let grow = REACH - m;
            (
                y0.saturating_sub(grow).max(m),
                (y1 + grow).min(h.saturating_sub(m)),
                x0.saturating_sub(grow).max(m),
                (x1 + grow)
                    .min(w.saturating_sub(m))
                    .max(x0.saturating_sub(grow).max(m)),
            )
        };
        let Planes {
            site,
            green,
            red,
            blue,
            second,
        } = planes;
        let size = (fy1 - fy0) * fw;
        for plane in [&mut *site, &mut *green, &mut *red, &mut *blue, &mut *second] {
            plane.clear();
            plane.resize(size, 0.0);
        }
        for y in fy0..fy1 {
            let row = &mut site[at(y, fx0)..][..fw];
            let tile_row = &self.tile[(y % TILE) * TILE..][..TILE];
            let samples = &self.data[y * w + fx0..y * w + fx1];
            let mut t = fx0 % TILE;
            for (v, &raw) in row.iter_mut().zip(samples) {
                *v = raw as f32 * (1.0 / WHITE) * wb[tile_row[t] as usize];
                t = if t + 1 == TILE { 0 } else { t + 1 };
            }
        }
        // For each place in the tile, the lines through it to the greens
        // either side — as offsets in the planes, with the weights that
        // put a line's value at the site — and red's and blue's sites in
        // the 5×5; all in two flat lists, each place a range of them.
        struct Line {
            ahead: isize,
            behind: isize,
            to_ahead: f32,
            to_behind: f32,
            per_step: f32,
        }
        let mut lines = Vec::new();
        let mut lines_at = [(0u16, 0u16); TILE * TILE];
        for (p, ways) in self.xt_green.iter().enumerate() {
            let first = lines.len();
            for (&(a, b), (dy, dx)) in ways.iter().zip(DIRECTIONS) {
                if a == 0 {
                    continue;
                }
                let (a, b) = (a as isize, b as isize);
                let step = dy * fw as isize + dx;
                lines.push(Line {
                    ahead: a * step,
                    behind: -b * step,
                    to_ahead: b as f32 / (a + b) as f32,
                    to_behind: a as f32 / (a + b) as f32,
                    per_step: 1.0 / (a + b) as f32,
                });
            }
            lines_at[p] = (first as u16, lines.len() as u16);
        }
        let mut near = Vec::new();
        let mut near_at = [(0u16, 0u16); TILE * TILE * 2];
        for p in 0..TILE * TILE {
            for (which, c) in [0, 2].into_iter().enumerate() {
                let first = near.len();
                near.extend(
                    self.xt_near[p * 3 + c]
                        .iter()
                        .map(|&(dy, dx)| dy as isize * fw as isize + dx as isize),
                );
                near_at[p * 2 + which] = (first as u16, near.len() as u16);
            }
        }
        // The weight of a line whose green changes by `d` a step along it.
        let by_change = |d: f32| 1.0 / (1e-4 + d * d);
        // Each site of the rows and columns given: its index in the
        // planes, its place in the tile and its colour.
        let tile = &self.tile;
        let each = |(ry0, ry1, rx0, rx1): (usize, usize, usize, usize)| {
            let base = if ry0 < ry1 && rx0 < rx1 {
                at(ry0, rx0)
            } else {
                0
            };
            each_site(tile, base, fw, (ry0, ry1, rx0, rx1))
        };
        // Green, first: along the lines through each red and blue site.
        green.copy_from_slice(site);
        each(span(3)).for_each(|(i, p, own)| {
            if own == 1 {
                return;
            }
            let (from, to) = lines_at[p];
            let (mut sum, mut weights) = (0f32, 0f32);
            for l in &lines[from as usize..to as usize] {
                let p = site[(i as isize + l.ahead) as usize];
                let q = site[(i as isize + l.behind) as usize];
                let weight = by_change((p - q) * l.per_step);
                sum += (p * l.to_ahead + q * l.to_behind) * weight;
                weights += weight;
            }
            green[i] = sum / weights;
        });
        // Red or blue at a site, from a green plane: green there plus the
        // colour's difference from green at its sites in the 5×5.
        let colour = |green: &[f32], i: usize, p: usize, which: usize| {
            let g = green[i];
            let (from, to) = near_at[p * 2 + which];
            let (mut sum, mut weights) = (0f32, 0f32);
            for &o in &near[from as usize..to as usize] {
                let n = (i as isize + o) as usize;
                let weight = 1.0 / (0.01 + (green[n] - g).abs());
                sum += (site[n] - green[n]) * weight;
                weights += weight;
            }
            bound(g + sum / weights)
        };
        // Red and blue at the greens the second green reads.
        each(span(5)).for_each(|(i, p, own)| {
            if own == 1 {
                red[i] = colour(green, i, p, 0);
                blue[i] = colour(green, i, p, 1);
            }
        });
        // Green again at red and blue, half and half with the first.
        second.copy_from_slice(green);
        each(span(8)).for_each(|(i, p, own)| {
            if own == 1 {
                return;
            }
            let theirs: &[f32] = if own == 0 { red } else { blue };
            let (from, to) = lines_at[p];
            let (mut sum, mut weights) = (0f32, 0f32);
            for l in &lines[from as usize..to as usize] {
                let (a, b) = (
                    (i as isize + l.ahead) as usize,
                    (i as isize + l.behind) as usize,
                );
                let weight = by_change((site[a] - site[b]) * l.per_step);
                sum += ((site[a] - theirs[a]) * l.to_ahead + (site[b] - theirs[b]) * l.to_behind)
                    * weight;
                weights += weight;
            }
            let again = bound(site[i] + sum / weights);
            second[i] = 0.5 * (green[i] + again);
        });
        // The region: the full road ten sites in from the edges, the
        // plain average nearer them.
        let (iy0, iy1, ix0, ix1) = span(REACH);
        for y in y0..y1 {
            if y < iy0 || y >= iy1 {
                out.extend((x0..x1).map(|x| self.searched(y, x, wb)));
                continue;
            }
            out.extend((x0..ix0.max(x0)).map(|x| self.searched(y, x, wb)));
            let (from, to) = (ix0.max(x0), ix1.min(x1).max(ix0.max(x0)));
            each((y, y + 1, from, to)).for_each(|(i, p, own)| {
                let mut px = [0f32; 3];
                px[1] = second[i];
                px[0] = if own == 0 {
                    site[i]
                } else {
                    colour(second, i, p, 0)
                };
                px[2] = if own == 2 {
                    site[i]
                } else {
                    colour(second, i, p, 1)
                };
                out.push(px);
            });
            out.extend((to..x1).map(|x| self.searched(y, x, wb)));
        }
    }

    /// The three colours at a site of a Bayer sensor, by Malvar, He and
    /// Cutler's demosaic (2004): each missing colour is its neighbours'
    /// average corrected by how the site's own colour changes across
    /// them — the green channel's detail lent to red and blue, which is
    /// where a plain average loses it. Five by five, fixed weights, so it
    /// costs little more than the average and is as sharp as methods
    /// several times dearer. At the edges the sensor is mirrored two
    /// sites over, which keeps each site's colour.
    fn malvar_at(&self, y: usize, x: usize, wb: &[f32; 3]) -> [f32; 3] {
        let (h, w) = (self.height as isize, self.width as isize);
        let fold = |v: isize, n: isize| {
            let v = if v < 0 { -v } else { v };
            if v >= n {
                (2 * (n - 1) - v).max(0)
            } else {
                v
            }
        };
        // A Bayer pattern repeats every two sites, so a site's colour is
        // its row's and column's evenness — not the tile's two divisions,
        // asked thirteen times a site. Two sites in from every edge the
        // neighbours need no folding either.
        let colour = |yy: usize, xx: usize| self.tile[(yy & 1) * TILE + (xx & 1)] as usize;
        // The balance of each of the pattern's four places, read once a
        // site rather than through the tile and the balance at each of
        // the thirteen neighbours.
        let balance = [
            wb[self.tile[0] as usize],
            wb[self.tile[1] as usize],
            wb[self.tile[TILE] as usize],
            wb[self.tile[TILE + 1] as usize],
        ];
        let inside = y >= 2 && x >= 2 && y + 2 < self.height && x + 2 < self.width;
        let at = |dy: isize, dx: isize| -> f32 {
            let (yy, xx) = if inside {
                ((y as isize + dy) as usize, (x as isize + dx) as usize)
            } else {
                (
                    fold(y as isize + dy, h) as usize,
                    fold(x as isize + dx, w) as usize,
                )
            };
            self.data[yy * self.width + xx] as f32
                * (1.0 / WHITE)
                * balance[(yy & 1) * 2 + (xx & 1)]
        };
        // Each of the thirteen sites read once, and summed in the same
        // order as the weights below were first written.
        let c0 = at(0, 0);
        let (n, s, wst, e) = (at(-1, 0), at(1, 0), at(0, -1), at(0, 1));
        let (nn, ss, ww, ee) = (at(-2, 0), at(2, 0), at(0, -2), at(0, 2));
        let cross2 = nn + ss + ww + ee;
        let diag1 = at(-1, -1) + at(-1, 1) + at(1, -1) + at(1, 1);
        let own = colour(y, x);
        let clamp = bound;
        if own == 1 {
            // A green site: red and blue lie either side of it, one pair
            // along its row and the other along its column.
            let row = wst + e;
            let col = n + s;
            let row2 = ww + ee;
            let col2 = nn + ss;
            let along_row = clamp((5.0 * c0 + 4.0 * row - diag1 - row2 + 0.5 * col2) / 8.0);
            let along_col = clamp((5.0 * c0 + 4.0 * col - diag1 - col2 + 0.5 * row2) / 8.0);
            let row_colour = colour(y, fold(x as isize + 1, w) as usize);
            return if row_colour == 0 {
                [along_row, c0, along_col]
            } else {
                [along_col, c0, along_row]
            };
        }
        // A red or a blue site: green from the cross, the other colour
        // from the diagonals.
        let cross1 = n + s + wst + e;
        let g = clamp((4.0 * c0 + 2.0 * cross1 - cross2) / 8.0);
        let other = clamp((6.0 * c0 + 2.0 * diag1 - 1.5 * cross2) / 8.0);
        if own == 0 {
            [c0, g, other]
        } else {
            [other, g, c0]
        }
    }

    /// Develop the whole photograph.
    pub fn develop(&self, s: &RawDevelop) -> SourceImage {
        let look = Look::new(self, s);
        let (w, h) = (self.width, self.height);
        let mut upright = vec![0u8; w * h * 4];
        // In bands, so X-Trans's working planes are a band's, not the
        // photograph's; and the bands on as many threads as there are
        // (one after another where there is one, as in a page that is not
        // cross-origin isolated). Each band is the same whichever thread
        // develops it, so the picture is too.
        const BAND: usize = 128;
        let lens = self.lens_for(s);
        let light = lens
            .as_deref()
            .filter(|l| l.shades())
            .map(Lens::light_table);
        let dng = self.dng_for(s);
        let presence = self.presence_for(s);
        upright
            .par_chunks_mut((BAND * w * 4).max(1))
            .enumerate()
            .for_each_init(
                || (Planes::default(), Vec::new()),
                |(planes, band), (i, rows)| {
                    let y0 = i * BAND;
                    let y1 = (y0 + BAND).min(h);
                    self.region((y0, y1, 0, w), &look.wb, planes, band);
                    if let Some(light) = &light {
                        brighten(light, band, (w, h), (y0, y1, 0, w));
                    }
                    if let Some((frame, ops)) = dng {
                        dng_shade(ops, frame, band, (y0, y1, 0, w), (1.0, 1.0));
                    }
                    for (k, (px, out)) in band.iter().zip(rows.chunks_exact_mut(4)).enumerate() {
                        let mut c = look.finish_linear(*px);
                        if let Some(p) = &presence {
                            let (x, y) = (k % w, y0 + k / w);
                            c = to_white(p.apply(
                                c,
                                (x as f32 + 0.5) / w as f32,
                                (y as f32 + 0.5) / h as f32,
                            ));
                        }
                        let c = look.encode(c);
                        out.copy_from_slice(&[c[0], c[1], c[2], 255]);
                    }
                },
            );
        let upright = detail(
            &upright,
            w,
            h,
            s.sharpen,
            s.noise,
            s.colour_noise(),
            s.masking,
        )
        .unwrap_or(upright);
        let geometry = self.straighten(s, w, h);
        let (width, height, rgba8) =
            orient_through(upright, w, h, self.orientation, geometry.as_ref());
        // After the lens's straightening: what it moves back into line
        // is not a fringe to take the colour out of.
        let rgba8 =
            defringe(&rgba8, width, height, s.defringe[0], s.defringe[1], 2).unwrap_or(rgba8);
        SourceImage {
            width: width as u32,
            height: height as u32,
            rgba8,
            inks: None,
        }
    }

    /// A square of the photograph at its own size — one sensor site a
    /// pixel — developed in full, Detail and all: what sharpening and
    /// noise reduction are judged on, since a preview made smaller shows
    /// neither. Centred at (`fx`, `fy`), fractions of the developed
    /// picture across and down, and held inside it.
    pub fn develop_square(&self, s: &RawDevelop, fx: f32, fy: f32, size: u32) -> SourceImage {
        let look = Look::new(self, s);
        let (uw, uh) = self.size();
        let size = (size as usize).min(self.width).min(self.height).max(1);
        let f = |v: f32| {
            if v.is_finite() {
                v.clamp(0.0, 1.0)
            } else {
                0.5
            }
        };
        let (ux, uy) = (
            ((f(fx) * uw as f32) as usize).min(uw as usize - 1),
            ((f(fy) * uh as f32) as usize).min(uh as usize - 1),
        );
        let (cx, cy) = unturn(ux, uy, self.width, self.height, self.orientation);
        // Where the lens put that point on the sensor, green's place the
        // middle of the three: read where it was asked for, a square near
        // the corner of a straightened photograph showed another part of
        // it, a hundred pixels off and more.
        let geometry = self
            .straighten(s, self.width, self.height)
            .filter(|_| self.width >= 2 && self.height >= 2);
        let half = (self.width as f32 * 0.5, self.height as f32 * 0.5);
        let asked = (cx as f32 + 0.5 - half.0, cy as f32 + 0.5 - half.1);
        let (cx, cy) = match &geometry {
            Some(g) => {
                let f = g.sources(asked.0, asked.1)[1];
                let on = |v: f32, most: usize| v.floor().clamp(0.0, (most - 1) as f32) as usize;
                (
                    on(f[0] + half.0, self.width),
                    on(f[1] + half.1, self.height),
                )
            }
            None => (cx, cy),
        };
        // The square on the sensor, and round it what Detail reads.
        let x0 = cx.saturating_sub(size / 2).min(self.width - size);
        let y0 = cy.saturating_sub(size / 2).min(self.height - size);
        let round = 3 + noise_reach(s.noise, s.colour_noise());
        let (mx0, my0) = (x0.saturating_sub(round) & !1, y0.saturating_sub(round) & !1);
        let (mx1, my1) = (
            (x0 + size + round).min(self.width),
            (y0 + size + round).min(self.height),
        );
        let (mw, mh) = (mx1 - mx0, my1 - my0);
        let mut px = vec![0u8; mw * mh * 4];
        let lens = self.lens_for(s);
        // The square is not bent by the lens's distortion, which at one
        // site a pixel is a shift of where it is taken from, not of what
        // it shows; but its fringes are taken out — they are what a
        // square at its own size shows — by moving red and blue as far
        // against green as the straightening has them moved at the
        // square's middle, whichever lens's it is.
        let shifts = geometry
            .as_ref()
            .map(|g| {
                let middle = [
                    (x0 + size / 2) as f32 + 0.5 - half.0,
                    (y0 + size / 2) as f32 + 0.5 - half.1,
                ];
                // The point of the picture the square's middle is, which is
                // not the one asked for where the square was held inside.
                let g0 = g.sources(asked.0, asked.1)[1];
                let of = g.sources(asked.0 + middle[0] - g0[0], asked.1 + middle[1] - g0[1]);
                [of[0], of[2]].map(|c| {
                    [
                        (c[0] - of[1][0]).clamp(-16.0, 16.0),
                        (c[1] - of[1][1]).clamp(-16.0, 16.0),
                    ]
                })
            })
            .filter(|sh| sh.iter().flatten().any(|v| v.abs() > 1e-3));
        // Room round the region for the colours to be read from.
        let extra = shifts.map_or(0, |sh| {
            sh.iter().flatten().fold(0f32, |m, v| m.max(v.abs())).ceil() as usize + 1
        });
        let (ex0, ey0) = (mx0.saturating_sub(extra), my0.saturating_sub(extra));
        let (ex1, ey1) = (
            (mx1 + extra).min(self.width),
            (my1 + extra).min(self.height),
        );
        let mut wide = Vec::new();
        self.region(
            (ey0, ey1, ex0, ex1),
            &look.wb,
            &mut Planes::default(),
            &mut wide,
        );
        let ew = ex1 - ex0;
        let mut sites = Vec::with_capacity(mw * mh);
        for y in my0..my1 {
            for x in mx0..mx1 {
                let mut site = wide[(y - ey0) * ew + x - ex0];
                if let Some(sh) = &shifts {
                    for (c, d) in [(0, sh[0]), (2, sh[1])] {
                        let at = |v: f32, lo: usize, hi: usize| v.clamp(lo as f32, (hi - 1) as f32);
                        let fx = at(x as f32 + d[0], ex0, ex1) - ex0 as f32;
                        let fy = at(y as f32 + d[1], ey0, ey1) - ey0 as f32;
                        let (ix, iy) = (fx as usize, fy as usize);
                        let (jx, jy) = ((ix + 1).min(ew - 1), (iy + 1).min(ey1 - ey0 - 1));
                        let (tx, ty) = (fx - ix as f32, fy - iy as f32);
                        let v = |yy: usize, xx: usize| wide[yy * ew + xx][c];
                        let top = v(iy, ix) + (v(iy, jx) - v(iy, ix)) * tx;
                        let bottom = v(jy, ix) + (v(jy, jx) - v(jy, ix)) * tx;
                        site[c] = top + (bottom - top) * ty;
                    }
                }
                sites.push(site);
            }
        }
        // The light made even, as in the develop.
        if let Some(lens) = lens.as_deref().filter(|l| l.shades()) {
            brighten(
                &lens.light_table(),
                &mut sites,
                (self.width, self.height),
                (my0, my1, mx0, mx1),
            );
        }
        if let Some((frame, ops)) = self.dng_for(s) {
            dng_shade(ops, frame, &mut sites, (my0, my1, mx0, mx1), (1.0, 1.0));
        }
        let presence = self.presence_for(s);
        for (k, (site, out)) in sites.iter().zip(px.chunks_exact_mut(4)).enumerate() {
            let mut c = look.finish_linear(*site);
            if let Some(p) = &presence {
                let (x, y) = (mx0 + k % mw, my0 + k / mw);
                c = to_white(p.apply(
                    c,
                    (x as f32 + 0.5) / self.width as f32,
                    (y as f32 + 0.5) / self.height as f32,
                ));
            }
            let c = look.encode(c);
            out.copy_from_slice(&[c[0], c[1], c[2], 255]);
        }
        let px = detail(&px, mw, mh, s.sharpen, s.noise, s.colour_noise(), s.masking).unwrap_or(px);
        let px = defringe(&px, mw, mh, s.defringe[0], s.defringe[1], 2).unwrap_or(px);
        let mut square = Vec::with_capacity(size * size * 4);
        for y in (y0 - my0)..(y0 - my0 + size) {
            let from = (y * mw + (x0 - mx0)) * 4;
            square.extend_from_slice(&px[from..from + size * 4]);
        }
        let (width, height, rgba8) = orient(square, size, size, self.orientation);
        SourceImage {
            width: width as u32,
            height: height as u32,
            rgba8,
            inks: None,
        }
    }

    /// Clarity and Dehaze for these settings, worked out on a copy of
    /// the photograph about 1024 pixels across; `None` when both are
    /// nought.
    fn presence_for(&self, s: &RawDevelop) -> Option<crate::presence::Presence> {
        if s.clarity == 0.0 && s.dehaze == 0.0 {
            return None;
        }
        let small = self.preview(1024);
        let linear = small.linear(self, s);
        crate::presence::Presence::new(&linear, small.width, small.height, s.clarity, s.dehaze)
    }

    /// A smaller picture to develop as a slider moves: blocks of sites
    /// averaged a colour at a time, the longer side about `longest`.
    pub fn preview(&self, longest: u32) -> RawPreview {
        let period = if self.cpp == 3 || self.bayer { 2 } else { 6 };
        let want = self
            .width
            .max(self.height)
            .div_ceil(longest.max(16) as usize)
            .max(1);
        let block = want.div_ceil(period) * period;
        let (pw, ph) = ((self.width / block).max(1), (self.height / block).max(1));
        let mut cam = Vec::with_capacity(pw * ph);
        for by in 0..ph {
            for bx in 0..pw {
                let (mut sum, mut n) = ([0f32; 3], [0u32; 3]);
                for y in by * block..((by + 1) * block).min(self.height) {
                    for x in bx * block..((bx + 1) * block).min(self.width) {
                        if self.cpp == 3 {
                            for c in 0..3 {
                                sum[c] += self.sample(y, x, c);
                                n[c] += 1;
                            }
                        } else {
                            let c = self.color(y, x);
                            sum[c] += self.sample(y, x, 0);
                            n[c] += 1;
                        }
                    }
                }
                // A sensor with no colour filter (a monochrome camera's)
                // reads every site as one colour: its light is grey, as
                // the whole development takes it. Kept to that colour, the
                // window showed a red picture that was placed grey.
                if n[0] > 0 && n[1] == 0 && n[2] == 0 {
                    let v = sum[0] / n[0] as f32;
                    cam.push([v, v, v]);
                    continue;
                }
                cam.push([0, 1, 2].map(|c| if n[c] > 0 { sum[c] / n[c] as f32 } else { 0.0 }));
            }
        }
        RawPreview {
            width: pw,
            height: ph,
            cam,
        }
    }

    /// The gains on red, green and blue that make a light of `kelvin`
    /// and `tint` neutral, green as one.
    pub fn gains_for(&self, kelvin: f32, tint: f32) -> [f32; 3] {
        let neutral = self.neutral_of(kelvin);
        let k = 2f32.powf(tint.clamp(-150.0, 150.0) / 300.0);
        [
            neutral[1] / neutral[0] * k,
            1.0,
            neutral[1] / neutral[2] * k,
        ]
    }

    /// What the camera records of a light of `kelvin`, in its own colours.
    fn neutral_of(&self, kelvin: f32) -> [f32; 3] {
        let (x, y) = planckian_xy(kelvin);
        let xyz = [x / y, 1.0, (1.0 - x - y) / y];
        mul3(&self.xyz_to_cam, xyz).map(|v| v.max(1e-6))
    }

    /// The temperature and tint that give these gains, near enough: the
    /// one a light's temperature cannot say (red against blue) found along
    /// the locus, what is left over (both against green) said as tint.
    pub fn white_of(&self, gains: [f32; 3]) -> [f32; 2] {
        let off = |k: f32| {
            let g = self.gains_for(k, 0.0);
            let (er, eb) = ((gains[0] / g[0]).ln(), (gains[2] / g[2]).ln());
            ((er - eb) * 0.5, (er + eb) * 0.5)
        };
        // A coarse sweep in reciprocal temperature, then halving round
        // the best, since the error is not monotone for every camera.
        let (lo, hi) = (1.0 / 25_000.0f32, 1.0 / 2_000.0f32);
        let mut best = (f32::MAX, 6500.0);
        for i in 0..=96 {
            let k = 1.0 / (lo + (hi - lo) * i as f32 / 96.0);
            let e = off(k).0.abs();
            if e < best.0 {
                best = (e, k);
            }
        }
        let mut step = (hi - lo) / 96.0;
        let mut m = 1.0 / best.1;
        for _ in 0..24 {
            step *= 0.5;
            for cand in [m - step, m + step] {
                if (lo..=hi).contains(&cand) && off(1.0 / cand).0.abs() < off(1.0 / m).0.abs() {
                    m = cand;
                }
            }
        }
        let kelvin = 1.0 / m;
        let tint = off(kelvin).1 / std::f32::consts::LN_2 * 300.0;
        [kelvin.round(), tint.clamp(-150.0, 150.0)]
    }

    /// The camera's own white balance, as a temperature and tint.
    pub fn as_shot_white(&self) -> [f32; 2] {
        self.white_of(self.as_shot)
    }

    /// A preview's colours with what a DNG says its lens did to them given
    /// back (`dng_shade`), as a development with `shown` has them: a map
    /// of its own for each colour moves the light's colour with the place,
    /// and a grey read before it was no grey after.
    fn given_back<'p>(
        &self,
        preview: &'p RawPreview,
        shown: Option<&RawDevelop>,
    ) -> std::borrow::Cow<'p, [[f32; 3]]> {
        let plain = RawDevelop::default();
        let Some((frame, ops)) = self.dng_for(shown.unwrap_or(&plain)) else {
            return (&preview.cam[..]).into();
        };
        let (w, h) = (preview.width, preview.height);
        let mut cam = preview.cam.clone();
        let scale = (self.width as f32 / w as f32, self.height as f32 / h as f32);
        dng_shade(ops, frame, &mut cam, (0, h, 0, w), scale);
        cam.into()
    }

    /// The white balance that makes the colour at (`x`, `y`) of a preview
    /// grey: what is there, three by three, taken as the light's colour.
    ///
    /// The point is where it is on the preview as `shown` developed it:
    /// through the lens's straightening, if that moved it, back to where
    /// its colour came from. Read where it was clicked, a grey card near a
    /// corner of a wide lens's photograph read the wall beside it, and
    /// turned blue.
    pub fn white_at(
        &self,
        preview: &RawPreview,
        shown: Option<&RawDevelop>,
        x: u32,
        y: u32,
    ) -> Option<[f32; 2]> {
        let (x, y) = preview.unturn(x as usize, y as usize, self.orientation)?;
        let (w, h) = (preview.width, preview.height);
        let geometry = shown.and_then(|s| self.straighten(s, w, h));
        let (x, y) = match geometry.filter(|_| w >= 2 && h >= 2) {
            Some(g) => {
                // As `orient_through` reads it: from the middle, in the
                // preview's own rows; green's place, the middle of the three.
                let (hw, hh) = (w as f32 * 0.5, h as f32 * 0.5);
                let f = g.sources(x as f32 + 0.5 - hw, y as f32 + 0.5 - hh)[1];
                (
                    (f[0] + hw - 0.5).round().clamp(0.0, (w - 1) as f32) as usize,
                    (f[1] + hh - 0.5).round().clamp(0.0, (h - 1) as f32) as usize,
                )
            }
            None => (x, y),
        };
        let cam = self.given_back(preview, shown);
        let mut sum = [0f32; 3];
        for yy in y.saturating_sub(1)..(y + 2).min(preview.height) {
            for xx in x.saturating_sub(1)..(x + 2).min(preview.width) {
                let c = cam[yy * preview.width + xx];
                for i in 0..3 {
                    sum[i] += c[i];
                }
            }
        }
        if sum.iter().any(|v| *v <= 1e-6) {
            return None;
        }
        Some(self.white_of([sum[1] / sum[0], 1.0, sum[1] / sum[2]]))
    }

    /// The light's colour worked out from the picture, as Lightroom's
    /// Auto white balance: kelvin and tint, `None` where too little of
    /// it can be read.
    ///
    /// By grey pixels (Yang, Gao and Li, 2015): light multiplies every
    /// colour, so in the logarithms of red, green and blue a grey surface
    /// changes by the same amount in all three from one place to the next
    /// whatever the light — a coloured one does not. The pixels whose
    /// three logarithms change most alike (each one's step to its four
    /// neighbours, against the mean of the three) are the picture's
    /// greys; the hundredth of them that are greyest, their colours each
    /// made the same brightness and summed, are the light. Clipped and
    /// near-black pixels say nothing and are left out, and so are flat
    /// ones, which change too little to be read.
    pub fn auto_white(&self, preview: &RawPreview, shown: Option<&RawDevelop>) -> Option<[f32; 2]> {
        let (w, h) = (preview.width, preview.height);
        if w < 8 || h < 8 {
            return None;
        }
        let usable = |c: &[f32; 3]| c.iter().all(|&v| v > 0.003 && v < 0.95);
        let cam = self.given_back(preview, shown);
        let logs: Vec<[f32; 3]> = cam.iter().map(|c| c.map(|v| v.max(1e-6).ln())).collect();
        let mut found: Vec<(f32, usize)> = Vec::new();
        for y in 1..h - 1 {
            for x in 1..w - 1 {
                let i = y * w + x;
                let near = [i - 1, i + 1, i - w, i + w];
                if !usable(&preview.cam[i]) || near.iter().any(|&j| !usable(&preview.cam[j])) {
                    continue;
                }
                let step = [0, 1, 2].map(|c| {
                    (4.0 * logs[i][c] - near.iter().map(|&j| logs[j][c]).sum::<f32>()).abs()
                });
                let mean = (step[0] + step[1] + step[2]) / 3.0;
                // Too flat to read, or an edge too hard to be anything
                // but a boundary between things.
                if !(0.03..=3.0).contains(&mean) {
                    continue;
                }
                let spread =
                    (step.iter().map(|v| (v - mean) * (v - mean)).sum::<f32>() / 3.0).sqrt();
                found.push((spread / mean, i));
            }
        }
        if found.len() < 200 {
            return None;
        }
        let keep = (found.len() / 100).max(50);
        found.select_nth_unstable_by(keep, |a, b| a.0.total_cmp(&b.0));
        let mut light = [0f32; 3];
        for &(_, i) in &found[..keep] {
            let c = cam[i];
            let sum = c[0] + c[1] + c[2];
            for k in 0..3 {
                light[k] += c[k] / sum;
            }
        }
        if light.iter().any(|v| *v <= 0.0) {
            return None;
        }
        Some(self.white_of([light[1] / light[0], 1.0, light[1] / light[2]]))
    }
}

/// Where a fringe's colours are, on the hue circle in degrees, and how
/// far either side of that they still count: purple — the blue-violet
/// to magenta a lens leaves along a bright edge, out of focus in blue —
/// and green, its partner on the near side of focus.
const PURPLE_FRINGE: (f32, f32) = (285.0, 50.0);
const GREEN_FRINGE: (f32, f32) = (115.0, 40.0);

/// Defringe, as Lightroom's: the colour taken out of what is purple (or
/// green) where it sits on a strong edge, so the purple a lens draws
/// along a branch against the sky goes grey while a purple flower's
/// middle keeps its colour. `purple` and `green` run nought to 100.
///
/// An edge is a steep step in brightness within `reach` pixels (the
/// brightest less the darkest there, counting fully from sixty levels
/// and not at all below fifteen); a pixel's part in a fringe is how near
/// its hue is to the fringe's, eased to nothing at the range's ends; and
/// the colour goes by the slider times both, towards a grey as bright
/// as the pixel was, so the edge keeps its shape. `None` when both are
/// nought.
pub fn defringe(
    rgba: &[u8],
    w: usize,
    h: usize,
    purple: f32,
    green: f32,
    reach: usize,
) -> Option<Vec<u8>> {
    let amount = |v: f32| {
        if v.is_finite() {
            v.clamp(0.0, 100.0) / 100.0
        } else {
            0.0
        }
    };
    let (purple, green) = (amount(purple), amount(green));
    if (purple == 0.0 && green == 0.0) || w == 0 || h == 0 || rgba.len() < w * h * 4 {
        return None;
    }
    let luma = |p: &[u8]| 0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32;
    let y: Vec<f32> = rgba[..w * h * 4].chunks_exact(4).map(luma).collect();
    // The brightest less the darkest within `reach`, across then down.
    let span = |pick: fn(f32, f32) -> f32| {
        let mut across = vec![0f32; w * h];
        across
            .par_chunks_mut(w)
            .zip(y.par_chunks(w))
            .for_each(|(out, row)| {
                for x in 0..w {
                    let (a, b) = (x.saturating_sub(reach), (x + reach + 1).min(w));
                    out[x] = row[a..b].iter().copied().reduce(pick).unwrap_or(row[x]);
                }
            });
        let mut out = vec![0f32; w * h];
        out.par_chunks_mut(w).enumerate().for_each(|(yy, o)| {
            let (a, b) = (yy.saturating_sub(reach), (yy + reach + 1).min(h));
            for x in 0..w {
                o[x] = (a..b)
                    .map(|r| across[r * w + x])
                    .reduce(pick)
                    .unwrap_or(0.0);
            }
        });
        out
    };
    let (high, low) = (span(f32::max), span(f32::min));
    let near = |hue: f32, (centre, half): (f32, f32)| {
        let d = ((hue - centre + 540.0) % 360.0 - 180.0).abs();
        // Whole over the middle half of the range, eased out over the rest.
        let t = ((half - d) / (half * 0.5)).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    };
    let mut out = rgba[..w * h * 4].to_vec();
    out.par_chunks_mut(4).enumerate().for_each(|(i, p)| {
        let edge = ((high[i] - low[i] - 15.0) / 45.0).clamp(0.0, 1.0);
        if edge == 0.0 {
            return;
        }
        let [r, g, b] = [p[0] as f32, p[1] as f32, p[2] as f32];
        let (most, least) = (r.max(g).max(b), r.min(g).min(b));
        let chroma = most - least;
        if chroma < 1.0 {
            return;
        }
        let hue = if most == r {
            60.0 * ((g - b) / chroma).rem_euclid(6.0)
        } else if most == g {
            60.0 * ((b - r) / chroma + 2.0)
        } else {
            60.0 * ((r - g) / chroma + 4.0)
        };
        let k = edge * (purple * near(hue, PURPLE_FRINGE) + green * near(hue, GREEN_FRINGE));
        if k <= 0.0 {
            return;
        }
        let grey = y[i];
        for c in p.iter_mut().take(3) {
            let v = *c as f32;
            *c = (v + (grey - v) * k.min(1.0)).round().clamp(0.0, 255.0) as u8;
        }
    });
    Some(out)
}

/// Sharpening and noise reduction on a developed picture: what a raw
/// developer's Detail panel does, after the tone and colour. Worked in a
/// luma and two colour-difference channels, since a raw file's noise is
/// mostly colour blotches that can be smoothed hard without the picture
/// going soft, and sharpening wants the brightness alone — sharpen the
/// colour too and every edge gets a coloured halo.
///
/// - Noise reduction comes in two, as Lightroom's Luminance and Color
///   (0 to 100 each), since the two kinds want different amounts. Colour
///   noise is blotches several pixels across, and the eye reads colour at
///   a fraction of the resolution it reads brightness, so the colour is
///   blurred — a box blur run twice (a tent), wider as the slider goes
///   up, costing the same however wide — except across an edge: where a
///   pixel's brightness, or its colour, stands well apart from the same
///   blur of what is round it, it is beside an edge and keeps its own
///   colour by as much, so a red flower does not bleed into the leaf
///   beside it. Brightness
///   noise is grain, and blurring it would blur the picture, so it is an
///   edge-aware average of the three by three round each pixel:
///   neighbours count by how alike in brightness they are, so an edge
///   stays where it is and grain is averaged away.
/// - Sharpening (0 to 150) is an unsharp mask of radius one on the
///   brightness, after the smoothing.
/// - Masking (0 to 100) keeps the sharpening to edges, as Lightroom's
///   does: a pixel is sharpened by how steep the brightness is across it
///   (the step from the pixel before to the one after, each way) against
///   a threshold that rises with the slider — up to forty levels at a
///   hundred — so the grain of a smooth sky or skin, a few levels from
///   pixel to pixel, is left as it is while an edge is sharpened in full.
///   Sharpening a whole picture at radius one makes its noise as crisp
///   as its edges; that is what masking is for.
///
/// Done in bands of rows, each read with the rows either side its filters
/// reach, so a 24-megapixel photograph costs a band's worth of working
/// space rather than three more copies of itself.
pub fn detail(
    rgba: &[u8],
    w: usize,
    h: usize,
    sharpen: f32,
    noise: f32,
    colour: f32,
    masking: f32,
) -> Option<Vec<u8>> {
    // The steepness, in levels, below which nothing is sharpened, and
    // above twice of which everything is.
    let edge_at = if masking.is_finite() {
        masking.clamp(0.0, 100.0) / 100.0 * MASKING_LEVELS
    } else {
        0.0
    };
    let sharpen = if sharpen.is_finite() {
        sharpen.clamp(0.0, 150.0) / 100.0
    } else {
        0.0
    };
    let amount = |v: f32| {
        if v.is_finite() {
            v.clamp(0.0, 100.0) / 100.0
        } else {
            0.0
        }
    };
    let (noise, colour) = (amount(noise), amount(colour));
    if (sharpen == 0.0 && noise == 0.0 && colour == 0.0)
        || w == 0
        || h == 0
        || rgba.len() < w * h * 4
    {
        return None;
    }
    // (An even number of rows, for the coarser grain is taken at half the size,
    // two by two from the picture's corner.)
    let reach = noise_reach(noise, colour) + 2;
    const BAND: usize = 256;
    let mut out = rgba[..w * h * 4].to_vec();
    // Each band reads the picture as it came and writes only its own
    // rows, so the bands go on as many threads as there are.
    out.par_chunks_mut(BAND * w * 4)
        .enumerate()
        .for_each(|(i, rows_out)| {
            let top = i * BAND;
            let bottom = (top + BAND).min(h);
            let (r0, r1) = (top.saturating_sub(reach), (bottom + reach).min(h));
            let rows = r1 - r0;
            let n = rows * w;
            let (mut y, mut cb, mut cr) = (vec![0f32; n], vec![0f32; n], vec![0f32; n]);
            for i in 0..n {
                let p = &rgba[(r0 * w + i) * 4..(r0 * w + i) * 4 + 3];
                let (r, g, b) = (p[0] as f32, p[1] as f32, p[2] as f32);
                let l = 0.299 * r + 0.587 * g + 0.114 * b;
                y[i] = l;
                cb[i] = b - l;
                cr[i] = r - l;
            }
            if noise > 0.0 || colour > 0.0 {
                [y, cb, cr] = quieten([y, cb, cr], w, rows, noise, colour);
            }
            for py in top..bottom {
                let ly = py - r0;
                let (up, down) = (ly.saturating_sub(1), (ly + 1).min(rows - 1));
                for px in 0..w {
                    let c = ly * w + px;
                    let mut l = y[c];
                    if sharpen > 0.0 {
                        let (left, right) = (px.saturating_sub(1), (px + 1).min(w - 1));
                        let mut blur = 0f32;
                        for (yy, ky) in [(up, 0.25f32), (ly, 0.5), (down, 0.25)] {
                            let row = &y[yy * w..yy * w + w];
                            blur += ky * (0.25 * row[left] + 0.5 * row[px] + 0.25 * row[right]);
                        }
                        let mut amount = sharpen * 2.0;
                        if edge_at > 0.0 {
                            let row = &y[ly * w..ly * w + w];
                            let steep = (row[right] - row[left]).abs()
                                + (y[down * w + px] - y[up * w + px]).abs();
                            let t = ((steep - edge_at * 0.5) / (edge_at * 0.5)).clamp(0.0, 1.0);
                            amount *= t * t * (3.0 - 2.0 * t);
                        }
                        l += (l - blur) * amount;
                    }
                    let (b, r) = (cb[c] + l, cr[c] + l);
                    let g = (l - 0.299 * r - 0.114 * b) / 0.587;
                    let at = ((py - top) * w + px) * 4;
                    let o = &mut rows_out[at..at + 3];
                    o[0] = r.round().clamp(0.0, 255.0) as u8;
                    o[1] = g.round().clamp(0.0, 255.0) as u8;
                    o[2] = b.round().clamp(0.0, 255.0) as u8;
                }
            }
        });
    Some(out)
}

/// How steep, in levels, an edge has to be to be sharpened in full with
/// masking at a hundred: twice the threshold below which it is not
/// sharpened at all.
pub const MASKING_LEVELS: f32 = 40.0;

/// How far from a pixel noise reduction reads.
fn noise_reach(noise: f32, colour: f32) -> usize {
    // The steps up to the coarsest, three of that for its strength, and a
    // pixel of half the size to lay it back by; even, as `detail` asks.
    if colour > 0.0 {
        15 + 24 + 3
    } else if noise > 0.0 {
        7 + 12 + 3
    } else {
        0
    }
}

/// Noise taken off a band's brightness and its two colour differences: each
/// told apart into finer and coarser grain, and at each size what stands no
/// higher than noise of the strength asked for would is taken off, by how
/// strong the picture is round there. A flat wall is all grain and is left
/// flat; an edge or cloth stands well above it and is kept. A pixel's colour
/// is kept too where its brightness says there is something there, so a red
/// jumper ends where it ends.
fn quieten(planes: [Vec<f32>; 3], w: usize, h: usize, noise: f32, colour: f32) -> [Vec<f32>; 3] {
    let coloured = colour > 0.0;
    let used = if coloured { 3 } else { 1 };
    // The finest as it is; the rest at half the size, where there is a quarter
    // as much of it, and what that took off laid back.
    let mut top = Size::new(planes, w, h, 1, 0, noise, colour);
    let (hw, hh) = (w.div_ceil(2), h.div_ceil(2));
    let mut tmp = vec![0f32; w * h];
    let was: [Vec<f32>; 3] = std::array::from_fn(|c| match c < used {
        true => halved(&top.low[c], w, h),
        false => Vec::new(),
    });
    let mut below: Vec<Size> = Vec::new();
    let mut from = was.clone();
    let sizes: &[usize] = if coloured { &[1, 2, 4] } else { &[1, 2] };
    for (i, step) in sizes.iter().enumerate() {
        let size = Size::new(from, hw, hh, *step, i + 1, noise, colour);
        from = std::array::from_fn(|c| size.low[c].clone());
        below.push(size);
    }
    let first = |keep: &[f32], tmp: &mut Vec<f32>| {
        let mut out = vec![0f32; w * h];
        doubled(keep, &mut out, tmp, w, h);
        out
    };
    top.look_on(
        &first(&below[0].bright, &mut tmp),
        &match coloured {
            true => first(&below[0].colour, &mut tmp),
            false => Vec::new(),
        },
    );
    for i in 1..below.len() {
        let (a, b) = below.split_at_mut(i);
        a[i - 1].look_on(&b[0].bright, &b[0].colour);
    }
    // Put together again, the coarsest first.
    let mut whole = from;
    for size in below.iter().rev() {
        size.lay_on(&mut whole);
    }
    let mut out = std::mem::take(&mut top.low);
    for c in 0..used {
        for (v, was) in whole[c].iter_mut().zip(&was[c]) {
            *v -= was;
        }
        let taken = first(&whole[c], &mut tmp);
        out[c].iter_mut().zip(&taken).for_each(|(v, t)| *v += t);
    }
    top.lay_on(&mut out);
    if !coloured {
        [out[1], out[2]] = [
            std::mem::take(&mut top.apart[1]),
            std::mem::take(&mut top.apart[2]),
        ];
    }
    out
}

/// One size of grain in a band's brightness and colour.
struct Size {
    /// What is this size, and what is coarser.
    apart: [Vec<f32>; 3],
    low: [Vec<f32>; 3],
    /// How much of the brightness and of the colour here is the picture's.
    bright: Vec<f32>,
    colour: Vec<f32>,
    /// And of the colour, by its brightness.
    beside: Vec<f32>,
}

impl Size {
    fn new(
        mut planes: [Vec<f32>; 3],
        w: usize,
        h: usize,
        step: usize,
        level: usize,
        noise: f32,
        colour: f32,
    ) -> Size {
        // Noise's own strength, in levels, at the slider's end; and how much of
        // it is left at each size, the sites' colours being worked out of their
        // neighbours', which makes a photograph's grain coarser than sand.
        const BRIGHT: f32 = 12.0;
        const COLOURED: f32 = 24.0;
        const LEFT: [f32; 4] = [0.75, 0.55, 0.36, 0.21];
        let of = |slider: f32, full: f32| {
            let t = slider * full * LEFT[level];
            1.2 * t * t + 1e-6
        };
        let n = w * h;
        let coloured = colour > 0.0;
        let mut tmp = vec![0f32; n];
        let mut low = [Vec::new(), Vec::new(), Vec::new()];
        for c in 0..if coloured { 3 } else { 1 } {
            low[c] = vec![0f32; n];
            spread(&planes[c], &mut low[c], &mut tmp, w, h, step);
            for (v, l) in planes[c].iter_mut().zip(&low[c]) {
                *v -= l;
            }
        }
        let mut square: Vec<f32> = planes[0].iter().map(|d| d * d).collect();
        let mut own = vec![0f32; n];
        strength(&mut square, &mut own, &mut tmp, w, h, step);
        let (mut told, mut beside) = (Vec::new(), Vec::new());
        if coloured {
            for ((s, b), r) in square.iter_mut().zip(&planes[1]).zip(&planes[2]) {
                *s = b * b + r * r;
            }
            told = vec![0f32; n];
            strength(&mut square, &mut told, &mut tmp, w, h, step);
            let t = 2.0 * of(colour, COLOURED);
            told.iter_mut()
                .for_each(|v| *v = (1.0 - t / (*v + 1e-6)).max(0.0));
            let t = 2.0 * of(colour, BRIGHT);
            beside = own
                .iter()
                .map(|v| (1.0 - t / (v + 1e-6)).max(0.0))
                .map(|k| k * k)
                .collect();
        }
        let t = of(noise, BRIGHT);
        own.iter_mut()
            .for_each(|v| *v = (1.0 - t / (*v + 1e-6)).max(0.0));
        Size {
            apart: planes,
            low,
            bright: own,
            colour: told,
            beside,
        }
    }

    /// What the next size says is kept here too: an edge is an edge at every
    /// size, and at the finest no higher than noise is.
    fn look_on(&mut self, bright: &[f32], colour: &[f32]) {
        for (k, next) in self.bright.iter_mut().zip(bright) {
            *k = k.max(*next);
        }
        for (k, next) in self.colour.iter_mut().zip(colour) {
            *k = k.max(*next);
        }
    }

    /// What is kept of this size, on what is coarser.
    fn lay_on(&self, on: &mut [Vec<f32>; 3]) {
        for ((v, d), k) in on[0].iter_mut().zip(&self.apart[0]).zip(&self.bright) {
            *v += d * k;
        }
        if self.colour.is_empty() {
            return;
        }
        for (on, apart) in on.iter_mut().zip(&self.apart).skip(1) {
            let kept = self.colour.iter().zip(&self.beside);
            for ((v, d), (k, b)) in on.iter_mut().zip(apart).zip(kept) {
                *v += d * k.max(*b);
            }
        }
    }
}

/// A plane at half its size, two by two.
fn halved(from: &[f32], w: usize, h: usize) -> Vec<f32> {
    let (hw, hh) = (w.div_ceil(2), h.div_ceil(2));
    let mut out = Vec::with_capacity(hw * hh);
    for y in 0..hh {
        let a = &from[2 * y * w..][..w];
        let b = &from[(2 * y + 1).min(h - 1) * w..][..w];
        for (a, b) in a.chunks(2).zip(b.chunks(2)) {
            out.push(0.25 * (a[0] + a[a.len() - 1] + b[0] + b[b.len() - 1]));
        }
    }
    out
}

/// And back to its size, eased between.
fn doubled(from: &[f32], to: &mut [f32], tmp: &mut Vec<f32>, w: usize, h: usize) {
    let (hw, hh) = (w.div_ceil(2), h.div_ceil(2));
    tmp.clear();
    tmp.resize(hw, 0.0);
    for (y, out) in to.chunks_exact_mut(w).enumerate() {
        let near = y / 2;
        let far = match y % 2 {
            0 => near.saturating_sub(1),
            _ => (near + 1).min(hh - 1),
        };
        let (a, b) = (&from[near * hw..][..hw], &from[far * hw..][..hw]);
        for ((t, a), b) in tmp.iter_mut().zip(a).zip(b) {
            *t = 0.75 * a + 0.25 * b;
        }
        for (x, pair) in out.chunks_mut(2).enumerate() {
            let own = 0.75 * tmp[x];
            pair[0] = own + 0.25 * tmp[x.saturating_sub(1)];
            if let Some(v) = pair.get_mut(1) {
                *v = own + 0.25 * tmp[(x + 1).min(hw - 1)];
            }
        }
    }
}

/// How strong what is `square` its own size is round each pixel.
fn strength(
    square: &mut Vec<f32>,
    out: &mut Vec<f32>,
    tmp: &mut [f32],
    w: usize,
    h: usize,
    step: usize,
) {
    spread(square, out, tmp, w, h, step);
    std::mem::swap(square, out);
    spread(square, out, tmp, w, h, 2 * step);
}

/// A quarter, a half and a quarter of the pixels `step` apart each way, the
/// edges held.
fn spread(from: &[f32], to: &mut [f32], tmp: &mut [f32], w: usize, h: usize, step: usize) {
    for (y, out) in tmp.chunks_exact_mut(w).enumerate() {
        let row = |y: usize| &from[y * w..y * w + w];
        let (a, b, c) = (
            row(y.saturating_sub(step)),
            row(y),
            row((y + step).min(h - 1)),
        );
        for (((o, a), b), c) in out.iter_mut().zip(a).zip(b).zip(c) {
            *o = 0.25 * (a + c) + 0.5 * b;
        }
    }
    for (row, out) in tmp.chunks_exact(w).zip(to.chunks_exact_mut(w)) {
        let at = |x: usize| {
            0.25 * (row[x.saturating_sub(step)] + row[(x + step).min(w - 1)]) + 0.5 * row[x]
        };
        if w <= 2 * step {
            for (x, o) in out.iter_mut().enumerate() {
                *o = at(x);
            }
            continue;
        }
        for x in (0..step).chain(w - step..w) {
            out[x] = at(x);
        }
        let inner = out[step..w - step].iter_mut();
        for (((o, a), b), c) in inner.zip(row).zip(&row[step..]).zip(&row[2 * step..]) {
            *o = 0.25 * (a + c) + 0.5 * b;
        }
    }
}

/// Settings worked out from the picture, as a raw developer's Auto: the
/// exposure that puts its log-average brightness at middle grey (within
/// two stops), highlights pulled down by how far past white that leaves
/// its brightest hundredth, and shadows lifted by how much of it is left
/// near black. White balance and colour are kept as they are, since they
/// say what the photograph is of rather than how it was exposed.
pub fn auto_tone(photo: &RawPhoto, preview: &RawPreview, s: &RawDevelop) -> RawDevelop {
    let look = Look::new(
        photo,
        &RawDevelop {
            white: s.white,
            ..Default::default()
        },
    );
    let mut ys: Vec<f32> = preview
        .cam
        .iter()
        .map(|c| {
            let c = mul3(&look.to_srgb, [0, 1, 2].map(|k| c[k] * look.wb[k]));
            luma(c.map(|v| (v * look.gain).max(0.0)))
        })
        .collect();
    if ys.is_empty() {
        return s.clone();
    }
    let key = (ys.iter().map(|y| (y + 1e-4).ln()).sum::<f32>() / ys.len() as f32).exp();
    let ev = (0.18 / key).log2().clamp(-2.0, 2.0);
    let k = 2f32.powf(ev);
    let at = |ys: &mut Vec<f32>, q: f32| {
        let i = ((ys.len() as f32 * q) as usize).min(ys.len() - 1);
        *ys.select_nth_unstable_by(i, f32::total_cmp).1
    };
    let top = at(&mut ys, 0.99) * k;
    let highlights = if top > 1.0 {
        -(top.log2() * 60.0).clamp(0.0, 100.0)
    } else {
        0.0
    };
    let dark = ys.iter().filter(|y| **y * k < 0.02).count() as f32 / ys.len() as f32;
    let shadows = (dark * 150.0).clamp(0.0, 60.0);
    RawDevelop {
        exposure: (ev * 20.0).round() / 20.0,
        highlights: highlights.round(),
        shadows: shadows.round(),
        contrast: 0.0,
        whites: 0.0,
        blacks: 0.0,
        ..s.clone()
    }
}

/// A photograph's blocks, averaged a colour at a time, before balance.
pub struct RawPreview {
    width: usize,
    height: usize,
    cam: Vec<[f32; 3]>,
}

impl RawPreview {
    /// Develop the preview as `photo` would be developed with `s`.
    pub fn develop(&self, photo: &RawPhoto, s: &RawDevelop) -> SourceImage {
        let look = Look::new(photo, s);
        let (pw, ph) = (self.width, self.height);
        let mut linear = self.linear_with(photo, s, &look);
        // Presence worked out on the preview itself: its reach is a
        // fraction of the picture, so it is the same at any size.
        if let Some(p) = crate::presence::Presence::new(&linear, pw, ph, s.clarity, s.dehaze) {
            for (k, c) in linear.iter_mut().enumerate() {
                let (u, v) = (
                    ((k % pw) as f32 + 0.5) / pw as f32,
                    ((k / pw) as f32 + 0.5) / ph as f32,
                );
                *c = to_white(p.apply(*c, u, v));
            }
        }
        let mut upright = vec![0u8; pw * ph * 4];
        for (i, c) in linear.iter().enumerate() {
            let c = look.encode(*c);
            upright[i * 4..i * 4 + 4].copy_from_slice(&[c[0], c[1], c[2], 255]);
        }
        let geometry = photo.straighten(s, pw, ph);
        let (width, height, rgba8) =
            orient_through(upright, pw, ph, photo.orientation, geometry.as_ref());
        // A preview pixel is a block of the photograph's, so a reach of
        // one here spans three blocks — about 24 pixels where the whole
        // development reaches five — and greyed far more of the picture
        // than the photograph gets (ten levels over a magenta-lit frame).
        // Laid on at about the share of a block the band along an edge
        // covers, three eighths at the usual eight, the two agree within a level
        // or two as every other setting does.
        let block = (photo.width as f32 / pw.max(1) as f32).max(1.0);
        let share = (3.0 / block).min(1.0);
        let rgba8 = defringe(
            &rgba8,
            width,
            height,
            s.defringe[0] * share,
            s.defringe[1] * share,
            1,
        )
        .unwrap_or(rgba8);
        SourceImage {
            width: width as u32,
            height: height as u32,
            rgba8,
            inks: None,
        }
    }

    /// The preview finished in linear light, before Presence and before
    /// it is turned upright.
    fn linear(&self, photo: &RawPhoto, s: &RawDevelop) -> Vec<[f32; 3]> {
        self.linear_with(photo, s, &Look::new(photo, s))
    }

    fn linear_with(&self, photo: &RawPhoto, s: &RawDevelop, look: &Look) -> Vec<[f32; 3]> {
        let (pw, ph) = (self.width, self.height);
        let mut sites: Vec<[f32; 3]> = self
            .cam
            .iter()
            .map(|c| [0, 1, 2].map(|k| c[k] * look.wb[k]))
            .collect();
        // The lens's corrections as the develop makes them, at the
        // preview's size: they are in fractions of the picture.
        if let Some(lens) = photo.lens_for(s).filter(|l| l.shades()) {
            brighten(&lens.light_table(), &mut sites, (pw, ph), (0, ph, 0, pw));
        }
        if let Some((frame, ops)) = photo.dng_for(s) {
            let scale = (
                photo.width as f32 / pw as f32,
                photo.height as f32 / ph as f32,
            );
            dng_shade(ops, frame, &mut sites, (0, ph, 0, pw), scale);
        }
        sites.iter().map(|c| look.finish_linear(*c)).collect()
    }

    /// Where a point of the upright preview was before the camera's turn.
    fn unturn(&self, x: usize, y: usize, o: u8) -> Option<(usize, usize)> {
        let (w, h) = (self.width, self.height);
        let (ow, oh) = if (5..=8).contains(&o) { (h, w) } else { (w, h) };
        if x >= ow || y >= oh {
            return None;
        }
        Some(unturn(x, y, w, h, o))
    }
}

/// Where a point of a picture turned upright by `orient` was before the
/// turn, in a `w` by `h` picture as it was: `orient`'s placing undone.
fn unturn(x: usize, y: usize, w: usize, h: usize, o: u8) -> (usize, usize) {
    match o {
        2 => (w - 1 - x, y),
        3 => (w - 1 - x, h - 1 - y),
        4 => (x, h - 1 - y),
        5 => (y, x),
        6 => (y, h - 1 - x),
        7 => (w - 1 - y, h - 1 - x),
        8 => (w - 1 - y, x),
        _ => (x, y),
    }
}

/// The settings, made ready to apply a pixel at a time.
struct Look {
    wb: [f32; 3],
    to_srgb: [[f32; 3]; 3],
    gain: f32,
    contrast: f32,
    highlights: f32,
    shadows: f32,
    whites: f32,
    blacks: f32,
    vibrance: f32,
    saturation: f32,
    /// The brightness curve tabled against the square root of brightness
    /// (fine in the shadows, where the eye is), up to four times white;
    /// empty when the curve is the identity.
    curve: Vec<f32>,
    /// The base curve's middle, where it is laid under the rest.
    base: Option<f32>,
    /// The tone curve drawn in the window, tabled on the picture's own
    /// scale (`chitrakar_render::curve_lut`, as a Curves layer has it);
    /// empty when there is none.
    tone_lut: Vec<f32>,
    /// The channel curves, each tabled from linear light to linear light
    /// against the square root of the value, so a pixel reads three
    /// tables rather than taking six powers; empty where there is none.
    channel_luts: [Vec<f32>; 3],
    /// The colour mixer, each setting -1 to 1; `None` when all are nought.
    mixer: Option<[[f32; 3]; 8]>,
    /// Colour grading, made ready; `None` when it asks for nothing.
    grading: Option<Grade>,
    encode: chitrakar_color::Srgb8,
}

/// Steps in the tabled curve, and how far past white it reaches.
const CURVE_STEPS: usize = 2048;
const CURVE_REACH: f32 = 2.0; // the square root of four

impl Look {
    fn new(photo: &RawPhoto, s: &RawDevelop) -> Look {
        let unit = |v: f32| {
            if v.is_finite() {
                v.clamp(-100.0, 100.0) / 100.0
            } else {
                0.0
            }
        };
        let wb = match s.white {
            Some([k, t]) if k.is_finite() && t.is_finite() => {
                photo.gains_for(k.clamp(2000.0, 25_000.0), t)
            }
            _ => photo.as_shot,
        };
        let ev = if s.exposure.is_finite() {
            s.exposure.clamp(-5.0, 5.0)
        } else {
            0.0
        };
        let mut look = Look {
            wb,
            to_srgb: photo.to_srgb,
            gain: photo.auto_gain * 2f32.powf(ev),
            contrast: unit(s.contrast),
            highlights: unit(s.highlights),
            shadows: unit(s.shadows),
            whites: unit(s.whites),
            blacks: unit(s.blacks),
            vibrance: unit(s.vibrance),
            saturation: unit(s.saturation),
            curve: Vec::new(),
            base: s.curve.then_some(photo.middle),
            tone_lut: drawn_curve(&s.tone_curve),
            channel_luts: [&s.red_curve, &s.green_curve, &s.blue_curve].map(|points| {
                let lut = drawn_curve(points);
                if lut.is_empty() {
                    return lut;
                }
                (0..=CHANNEL_STEPS)
                    .map(|i| {
                        let linear = (i as f32 / CHANNEL_STEPS as f32).powi(2);
                        read_lut(&lut, linear.powf(1.0 / 2.2)).powf(2.2)
                    })
                    .collect()
            }),
            mixer: {
                let m = s.mixer.map(|band| band.map(unit));
                m.iter().flatten().any(|v| *v != 0.0).then_some(m)
            },
            grading: (!s.grading.untouched()).then(|| Grade::new(&s.grading)),
            encode: chitrakar_color::Srgb8::new(),
        };
        if !look.tones_untouched() {
            look.curve = (0..=CURVE_STEPS)
                .map(|i| {
                    let r = i as f32 / CURVE_STEPS as f32 * CURVE_REACH;
                    look.tone(r * r)
                })
                .collect();
        }
        look
    }

    /// The curve at `y`: from the table, or worked out past its end.
    #[inline]
    fn curve_at(&self, y: f32) -> f32 {
        let at = y.sqrt() * (CURVE_STEPS as f32 / CURVE_REACH);
        if at >= CURVE_STEPS as f32 {
            return self.tone(y);
        }
        // Through a signed whole number: `at` is in the table here, and a
        // float made unsigned costs a saturating conversion a channel.
        let i = (at as i32).max(0) as usize;
        let t = at - i as f32;
        self.curve[i] + (self.curve[i + 1] - self.curve[i]) * t
    }

    fn tones_untouched(&self) -> bool {
        self.base.is_none()
            && self.tone_lut.is_empty()
            && [
                self.contrast,
                self.highlights,
                self.shadows,
                self.whites,
                self.blacks,
            ]
            .iter()
            .all(|v| *v == 0.0)
    }

    /// A linear colour, nought to one, as the eight bits written.
    fn encode(&self, c: [f32; 3]) -> [u8; 3] {
        c.map(|v| self.encode.channel(v.clamp(0.0, 1.0)))
    }

    /// Balanced camera colours finished in linear light, nought to one,
    /// before they are eight bits: where Presence (`presence.rs`) is laid on.
    fn finish_linear(&self, cam: [f32; 3]) -> [f32; 3] {
        let mut c = mul3(&self.to_srgb, cam).map(|v| (v * self.gain).max(0.0));
        let y = luma(c);
        if y <= 0.0 {
            return [0.0; 3];
        }
        if !self.curve.is_empty() {
            let y2 = self.curve_at(y);
            c = c.map(|v| v * (y2 / y));
        }
        let y = luma(c);
        if self.saturation != 0.0 || self.vibrance != 0.0 {
            let (hi, lo) = (c[0].max(c[1]).max(c[2]), c[0].min(c[1]).min(c[2]));
            // How colourful a pixel is, judged as the eye sees it (the
            // square root stands in for the 2.2 power): in linear light a
            // muted colour reads as half saturated already, and Vibrance,
            // which is for the muted ones, barely moved anything.
            let colourful = if hi <= 0.0 {
                0.0
            } else if self.base.is_some() {
                (hi.sqrt() - lo.max(0.0).sqrt()) / hi.sqrt()
            } else {
                (hi - lo) / hi
            };
            let k = ((1.0 + self.saturation) * (1.0 + self.vibrance * (1.0 - colourful))).max(0.0);
            c = c.map(|v| (y + (v - y) * k).max(0.0));
        }
        if let Some(mixer) = &self.mixer {
            c = mix(c, mixer);
        }
        if let Some(grade) = &self.grading {
            c = grade.apply(c);
        }
        for (v, lut) in c.iter_mut().zip(&self.channel_luts) {
            if lut.is_empty() {
                continue;
            }
            // Past white (before it is taken to white below) the curve's
            // top carries on as it was.
            *v = if *v >= 1.0 {
                *v - 1.0 + lut[CHANNEL_STEPS]
            } else {
                let at = v.max(0.0).sqrt() * CHANNEL_STEPS as f32;
                let i = (at as i32).clamp(0, CHANNEL_STEPS as i32 - 1) as usize;
                lut[i] + (lut[i + 1] - lut[i]) * (at - i as f32)
            };
        }
        to_white(c)
    }

    /// The brightness curve, worked in a perceptual scale (a 2.2 power),
    /// where a stop at the bottom and a stop at the top are about as far.
    fn tone(&self, y: f32) -> f32 {
        let y = self.base.map_or(y, |middle| base_curve(y, middle));
        let mut v = y.powf(1.0 / 2.2);
        // Highlights: pulled down, everything above the middle rolls off
        // and what was past white comes back under it; pushed up, the
        // upper tones brighten towards white.
        // At the far end the whole of what lies past white is brought
        // under it: the roll-off's limit is white itself.
        if self.highlights < 0.0 && v > 0.5 {
            let k = -self.highlights * 2.0;
            let x = v - 0.5;
            v = 0.5 + x / (1.0 + k * x);
        } else if self.highlights > 0.0 && (0.5..1.0).contains(&v) {
            let t = (v - 0.5) * 2.0;
            v += self.highlights * 0.15 * (std::f32::consts::PI * t).sin();
        }
        if self.base.is_none() {
            // As a development made before the base curve had them, so
            // that one develops again as it was.
            let white = 1.0 - self.whites * 0.25;
            let black = -self.blacks * 0.1;
            v = (v - black) / (white - black);
            if self.shadows != 0.0 && (0.0..1.0).contains(&v) {
                let w = v * (1.0 - v) * (1.0 - v) * 6.75;
                v += self.shadows * 0.25 * w;
            }
        } else {
            // Whites: the top of the range carried up or down, by the
            // square of how high a tone is — the middle moves a little,
            // the shadows not at all. (It was a stretch of the whole
            // range, so taking the whites down took the photograph down.)
            if self.whites < 0.0 && v > 1.0 {
                // Past white on along the slope it has there: the cube
                // turned back a little over white, and a lamp with the
                // whites taken down was a grey ring round a dark middle.
                let k = -self.whites * 0.3;
                v = 1.0 - k + (1.0 - 3.0 * k) * (v - 1.0);
            } else if self.whites != 0.0 && v > 0.0 {
                v *= 1.0 + self.whites * 0.3 * v.min(1.5) * v.min(1.5);
            }
            // Blacks: where black stops — pulled down, the darkest tones
            // go to black; pushed up, black lifts and the rest follows
            // less the higher it is.
            let black = -self.blacks * 0.08;
            v = ((v - black) / (1.0 - black)).max(0.0);
            // Shadows: the lower tones lifted or sunk, most at about a
            // third. Sunk by a share of what they are rather than by an
            // amount, so they darken and never cross into black — at the
            // end of the slider a deep shadow loses about a stop and a
            // half. (By an amount, -100 put two fifths of a photograph at
            // pure black.)
            if self.shadows > 0.0 && (0.0..1.0).contains(&v) {
                v += self.shadows * 0.22 * 6.75 * v * (1.0 - v) * (1.0 - v);
            } else if self.shadows < 0.0 && (0.0..1.0).contains(&v) {
                v *= 1.0 + self.shadows * 0.55 * (1.0 - v).powi(3);
            }
        }
        // Contrast: an S about middle grey (18%, as a light meter takes
        // it), the ends held; never so steep that the curve turns back.
        if self.contrast != 0.0 && (0.0..=1.0).contains(&v) {
            v += self.contrast * 1.8 * v * (1.0 - v) * (v - MIDDLE_GREY);
        }
        // A shoulder into white, as film has and Lightroom's curve has:
        // above the knee the tones are drawn together and come towards
        // white without reaching it, rather than going on straight until
        // they hit it. Without one, everything past the top of the base
        // curve went to white at once, and a stop of exposure took a
        // fifth of a photograph with it. With it, a stop more clips only
        // what was already nearly white. Smooth at the knee (the slope
        // carries on through it), and only on a development that has
        // the base curve, so one made before develops as it was.
        if self.base.is_some() && v > SHOULDER {
            v = SHOULDER + (1.0 - SHOULDER) * ((v - SHOULDER) / (1.0 - SHOULDER)).tanh();
        }
        // The drawn curve last, on the tones as they will be seen — the
        // ones the window's histogram is drawn from.
        if !self.tone_lut.is_empty() {
            v = if v >= 1.0 {
                v - 1.0 + read_lut(&self.tone_lut, 1.0)
            } else {
                read_lut(&self.tone_lut, v)
            };
        }
        v.max(0.0).powf(2.2)
    }
}

/// 18% grey, a photograph's middle where nothing says otherwise.
const MIDDLE: f32 = 0.18;

/// Where each of the colour mixer's eight bands sits on the hue circle,
/// in degrees: red, orange, yellow, green, aqua, blue, purple, magenta —
/// unevenly, as Lightroom has them, closer together where the eye tells
/// more colours apart (the warm ones a face and a sunset are made of).
const BAND_HUES: [f32; 8] = [0.0, 30.0, 60.0, 120.0, 180.0, 225.0, 270.0, 315.0];

/// A linear colour through the colour mixer (`mixer` is each band's hue,
/// saturation and luminance, -1 to 1). Worked on the square roots of the
/// channels, which stand in for how the eye sees them: a pixel's hue is
/// shared between the two bands either side of it by how near it is to
/// each, so the weights add to one and no colour sits in a seam; and how
/// much of the change it takes is how much colour it has, all of it from
/// about a third of full saturation up, none near grey — a white wall
/// does not darken because the sky's blue was taken down.
fn mix(c: [f32; 3], mixer: &[[f32; 3]; 8]) -> [f32; 3] {
    let p = c.map(|v| v.max(0.0).sqrt());
    let hi = p[0].max(p[1]).max(p[2]);
    let lo = p[0].min(p[1]).min(p[2]);
    if hi <= 0.0 || hi - lo < 1e-6 {
        return c;
    }
    let sat = (hi - lo) / hi;
    let d = hi - lo;
    let mut hue = if hi == p[0] {
        60.0 * ((p[1] - p[2]) / d)
    } else if hi == p[1] {
        60.0 * ((p[2] - p[0]) / d + 2.0)
    } else {
        60.0 * ((p[0] - p[1]) / d + 4.0)
    };
    if hue < 0.0 {
        hue += 360.0;
    }
    // The two bands either side, and the share of each.
    let next = BAND_HUES.iter().position(|b| *b > hue).unwrap_or(8);
    let (a, b) = ((next + 7) % 8, next % 8);
    let (ha, hb) = (BAND_HUES[a], if next == 8 { 360.0 } else { BAND_HUES[b] });
    let t = ((hue - ha) / (hb - ha)).clamp(0.0, 1.0);
    let take = |k: usize| mixer[a][k] * (1.0 - t) + mixer[b][k] * t;
    // Nothing below a twentieth of full colour — a white wall with the
    // light's own tint on it is still a white wall — and all of it from
    // about a third up, eased in between.
    let t = ((sat - 0.05) / 0.3).clamp(0.0, 1.0);
    let reach = t * t * (3.0 - 2.0 * t);
    let (dh, ds, dl) = (take(0) * reach, take(1) * reach, take(2) * reach);
    if dh == 0.0 && ds == 0.0 && dl == 0.0 {
        return c;
    }
    // Hue turned up to thirty degrees either way, its saturation and
    // value kept.
    let mut q = p;
    if dh != 0.0 {
        let hue = (hue + dh * 30.0).rem_euclid(360.0);
        let chroma = hi * sat;
        let x = chroma * (1.0 - ((hue / 60.0) % 2.0 - 1.0).abs());
        let m = hi - chroma;
        let (r, g, b) = match (hue / 60.0) as u32 {
            0 => (chroma, x, 0.0),
            1 => (x, chroma, 0.0),
            2 => (0.0, chroma, x),
            3 => (0.0, x, chroma),
            4 => (x, 0.0, chroma),
            _ => (chroma, 0.0, x),
        };
        q = [r + m, g + m, b + m];
    }
    // Saturation scaled about the colour's own brightness, so a colour
    // taken to grey is a grey as bright as it looked — to grey at the
    // bottom of the slider, twice as colourful at the top.
    let y = 0.2126 * q[0] + 0.7152 * q[1] + 0.0722 * q[2];
    q = q.map(|v| (y + (v - y) * (1.0 + ds)).max(0.0));
    // Luminance: up to about a stop and a half darker, a stop lighter.
    let k = 1.0 + dl * if dl < 0.0 { 0.45 } else { 0.35 };
    q.map(|v| (v * k) * (v * k))
}

/// Colour grading made ready to lay on a pixel: each zone's tint as a
/// colour with no brightness of its own (a hue's colour less its grey),
/// scaled by the zone's saturation, and its luminance as a factor; and
/// where the zones divide.
struct Grade {
    /// Shadows, midtones, highlights, everything: the push towards the
    /// zone's hue, and the brightness factor less one.
    zones: [([f32; 3], f32); 4],
    pivot: f32,
    spread: f32,
}

impl Grade {
    fn new(g: &chitrakar_doc::Grading) -> Grade {
        let finite = |v: f32, d: f32| if v.is_finite() { v } else { d };
        let zone = |z: [f32; 3]| {
            let hue = finite(z[0], 0.0).rem_euclid(360.0);
            let sat = finite(z[1], 0.0).clamp(0.0, 100.0) / 100.0;
            let lum = finite(z[2], 0.0).clamp(-100.0, 100.0) / 100.0;
            // The hue at full colour, on the eye's scale, less its own
            // grey: a push that moves colour and not brightness.
            let h = hue / 60.0;
            let x = 1.0 - (h % 2.0 - 1.0).abs();
            let rgb = match h as u32 {
                0 => [1.0, x, 0.0],
                1 => [x, 1.0, 0.0],
                2 => [0.0, 1.0, x],
                3 => [0.0, x, 1.0],
                4 => [x, 0.0, 1.0],
                _ => [1.0, 0.0, x],
            };
            let y = 0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2];
            // At full saturation a fifth of the way to the hue's colour.
            (rgb.map(|v| (v - y) * sat * 0.2), lum * 0.3)
        };
        let blending = finite(g.blending, 50.0).clamp(0.0, 100.0) / 100.0;
        let balance = finite(g.balance, 0.0).clamp(-100.0, 100.0) / 100.0;
        Grade {
            zones: [
                zone(g.shadows),
                zone(g.midtones),
                zone(g.highlights),
                zone(g.global),
            ],
            pivot: 0.5 - balance * 0.25,
            spread: 0.12 + blending * 0.38,
        }
    }

    /// A linear colour graded: how much of it is shadow, midtone and
    /// highlight is read off its brightness as the eye sees it, the
    /// shadows and highlights trading over a span about the pivot (wider
    /// as the blending is) and the midtones where they meet; each zone
    /// takes its share of its push and its brightness.
    fn apply(&self, c: [f32; 3]) -> [f32; 3] {
        let mut q = c.map(|v| v.max(0.0).sqrt());
        let y = (0.2126 * q[0] + 0.7152 * q[1] + 0.0722 * q[2]).min(1.0);
        let t = ((y - (self.pivot - self.spread)) / (2.0 * self.spread)).clamp(0.0, 1.0);
        let high = t * t * (3.0 - 2.0 * t);
        let shadow = 1.0 - high;
        let middle = 4.0 * shadow * high;
        // Pure black and pure white take no colour: a tint is laid on
        // tones, and none is left at the ends.
        let ends = (4.0 * y * (1.0 - y)).clamp(0.0, 1.0).sqrt();
        let shares = [
            shadow * (1.0 - middle * 0.5),
            middle,
            high * (1.0 - middle * 0.5),
            1.0,
        ];
        let mut factor = 1.0;
        for ((push, lum), share) in self.zones.iter().zip(shares) {
            for k in 0..3 {
                q[k] += push[k] * share * ends;
            }
            factor *= 1.0 + lum * share;
        }
        q.map(|v| (v.max(0.0) * factor).powi(2))
    }
}

/// Steps in a channel curve's table.
const CHANNEL_STEPS: usize = 1024;

/// A curve drawn in the develop window, tabled as a Curves layer tables
/// one; empty when it has fewer than two points or is the diagonal, so a
/// curve put back to straight costs nothing.
fn drawn_curve(points: &[[f32; 2]]) -> Vec<f32> {
    let finite = points.iter().all(|p| p[0].is_finite() && p[1].is_finite());
    // The diagonal from corner to corner: one that starts or ends short of
    // a corner is flat past there, and moves the tones that far.
    let straight = points.iter().all(|p| (p[0] - p[1]).abs() < 1e-4)
        && points.iter().any(|p| p[0] < 1e-4)
        && points.iter().any(|p| p[0] > 1.0 - 1e-4);
    if points.len() < 2 || !finite || straight {
        return Vec::new();
    }
    chitrakar_render::curve_lut(points)
}

/// A curve's table read at `x` in nought to one, between its steps.
fn read_lut(lut: &[f32], x: f32) -> f32 {
    let last = lut.len() - 1;
    let at = x.clamp(0.0, 1.0) * last as f32;
    let i = (at as i32).clamp(0, last as i32 - 1) as usize;
    lut[i] + (lut[i + 1] - lut[i]) * (at - i as f32)
}

/// Where the shoulder into white begins, on the perceptual scale `tone`
/// works in: about a stop and a half above middle grey.
const SHOULDER: f32 = 0.75;

/// The base curve, in stops from a photograph's middle: where a tone that
/// far from the middle in the plain development lands in the camera's own
/// picture. Fitted to 25 photographs' own JPEGs — 17 Fujis, X-Trans I to
/// V, and 8 Canons, 550D to 5D Mark III — by matching each picture's
/// tones to the camera's, quantile by quantile, with the medians laid on
/// each other so exposure drops out, and taking the median over them of
/// the two makers' curves, which differ by a few tenths of a stop: a
/// shadow two stops down goes nearly four, a highlight a stop up goes a
/// stop and a third, and the top rolls into white.
const BASE_CURVE: [(f32, f32); 15] = [
    (-4.25, -6.4),
    (-3.75, -5.9),
    (-3.25, -5.26),
    (-2.75, -4.7),
    (-2.25, -3.91),
    (-1.75, -3.04),
    (-1.25, -2.04),
    (-0.75, -1.135),
    (-0.25, -0.3),
    (0.25, 0.29),
    (0.75, 0.875),
    (1.25, 1.515),
    (1.75, 2.025),
    (2.25, 2.45),
    (2.75, 2.77),
];

/// A brightness `y` through the base curve about `middle`: straight
/// between the fitted points in stops, the middle itself where it was,
/// and past the ends on as the last points go (a stop a stop below, half
/// a stop a stop above).
pub fn base_curve(y: f32, middle: f32) -> f32 {
    if y <= 0.0 || middle <= 0.0 {
        return y.max(0.0);
    }
    let x = (y / middle).log2();
    let pts = &BASE_CURVE;
    let stops = if x <= pts[0].0 {
        pts[0].1 + (x - pts[0].0) * 1.1
    } else if x >= pts[pts.len() - 1].0 {
        pts[pts.len() - 1].1 + (x - pts[pts.len() - 1].0) * 0.5
    } else {
        // The middle is between the points either side of nought; it is
        // held at nought itself so the photograph's middle stays put.
        let i = pts.partition_point(|p| p.0 <= x);
        let (a, b) = if x < 0.0 && i < pts.len() && pts[i].0 > 0.0 {
            (pts[i - 1], (0.0, 0.0))
        } else if x >= 0.0 && i > 0 && pts[i - 1].0 < 0.0 {
            ((0.0, 0.0), pts[i])
        } else {
            (pts[i - 1], pts[i])
        };
        a.1 + (b.1 - a.1) * (x - a.0) / (b.0 - a.0)
    };
    middle * stops.exp2()
}

/// 18% grey on the perceptual scale the curve is worked in.
const MIDDLE_GREY: f32 = 0.459_1;

#[inline]
/// A colour brighter than white taken to white by losing its colour, as
/// film does, rather than by losing a channel, which turns a bright sky
/// cyan and a face yellow.
fn to_white(c: [f32; 3]) -> [f32; 3] {
    let hi = c[0].max(c[1]).max(c[2]);
    if hi <= 1.0 {
        return c;
    }
    let y = luma(c);
    if y >= 1.0 {
        [1.0; 3]
    } else {
        let t = (hi - 1.0) / (hi - y);
        c.map(|v| v + (y - v) * t)
    }
}

fn luma(c: [f32; 3]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

#[inline]
fn mul3(m: &[[f32; 3]; 3], c: [f32; 3]) -> [f32; 3] {
    [0, 1, 2].map(|i| m[i][0] * c[0] + m[i][1] * c[1] + m[i][2] * c[2])
}

/// The chromaticity of a black body at `kelvin`: Kim et al.'s cubic
/// approximation of the Planckian locus, good from 1667 K to 25000 K.
fn planckian_xy(kelvin: f32) -> (f32, f32) {
    let t = kelvin.clamp(1667.0, 25_000.0) as f64;
    let (t2, t3) = (t * t, t * t * t);
    let x = if t <= 4000.0 {
        -0.266_123_9e9 / t3 - 0.234_358_9e6 / t2 + 0.877_695_6e3 / t + 0.179_910
    } else {
        -3.025_846_9e9 / t3 + 2.107_037_9e6 / t2 + 0.222_634_7e3 / t + 0.240_390
    };
    let (x2, x3) = (x * x, x * x * x);
    let y = if t <= 2222.0 {
        -1.106_381_4 * x3 - 1.348_110_20 * x2 + 2.185_558_32 * x - 0.202_196_83
    } else if t <= 4000.0 {
        -0.954_947_6 * x3 - 1.374_185_93 * x2 + 2.091_370_15 * x - 0.167_488_67
    } else {
        3.081_758_0 * x3 - 5.873_386_70 * x2 + 3.751_129_97 * x - 0.370_014_83
    };
    (x as f32, y as f32)
}

/// A DNG written by hand, for tests: a Bayer mosaic (RGGB) of 16-bit
/// samples whose camera is linear sRGB — its colour matrix is sRGB's — so
/// what comes out can be checked against what went in.
#[doc(hidden)]
pub mod sample {
    /// `scene` gives each pixel's linear red, green and blue as a fraction
    /// of white; `neutral` is the camera's as-shot neutral (what a grey
    /// read as, green as one), and the sensor records the scene times it.
    fn rggb(y: usize, x: usize) -> usize {
        match (y % 2, x % 2) {
            (0, 0) => 0,
            (1, 1) => 2,
            _ => 1,
        }
    }

    fn mosaic(
        w: u32,
        h: u32,
        white: u16,
        neutral: [f32; 3],
        scene: impl Fn(u32, u32) -> [f32; 3],
    ) -> Vec<u8> {
        let mut pixels = Vec::with_capacity((w * h * 2) as usize);
        for y in 0..h {
            for x in 0..w {
                let c = rggb(y as usize, x as usize);
                let v = (scene(x, y)[c] * neutral[c]).clamp(0.0, 1.0) * white as f32;
                pixels.extend_from_slice(&(v.round() as u16).to_le_bytes());
            }
        }
        pixels
    }

    /// The same photograph as [`dng`], packed as the raw module hands it to
    /// the engine (`crate::raw::unpack`), for tests that develop without
    /// reading a file.
    pub fn packed(
        w: u32,
        h: u32,
        white: u16,
        neutral: [f32; 3],
        scene: impl Fn(u32, u32) -> [f32; 3],
    ) -> Vec<u8> {
        let mut out = b"CKRW".to_vec();
        for v in [1u32, w, h, 1, 1] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        let matrix = [
            3.2405f32, -1.5371, -0.4985, -0.9693, 1.876, 0.0416, 0.0556, -0.204, 1.0572, 0.0, 0.0,
            0.0,
        ];
        let floats = [0.0f32; 4]
            .into_iter()
            .chain([white as f32; 4])
            .chain([
                1.0 / neutral[0],
                1.0 / neutral[1],
                1.0 / neutral[2],
                f32::NAN,
            ])
            .chain(matrix);
        for v in floats {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&[0u8; 16]);
        for row in 0..48 {
            for col in 0..48 {
                out.push(rggb(row, col) as u8);
            }
        }
        out.push(0);
        out.extend_from_slice(&mosaic(w, h, white, neutral, scene));
        out
    }

    pub fn dng(
        w: u32,
        h: u32,
        white: u16,
        neutral: [f32; 3],
        scene: impl Fn(u32, u32) -> [f32; 3],
    ) -> Vec<u8> {
        let pixels = mosaic(w, h, white, neutral, scene);
        // XYZ to linear sRGB, as rationals over 10000.
        let matrix: [i32; 9] = [32405, -15371, -4985, -9693, 18760, 416, 556, -2040, 10572];
        let mut extra: Vec<u8> = Vec::new();
        let mut entries: Vec<(u16, u16, u32, Vec<u8>)> = Vec::new();
        let short = |v: u16| v.to_le_bytes().to_vec();
        let long = |v: u32| v.to_le_bytes().to_vec();
        entries.push((254, 4, 1, long(0)));
        entries.push((256, 4, 1, long(w)));
        entries.push((257, 4, 1, long(h)));
        entries.push((258, 3, 1, short(16)));
        entries.push((259, 3, 1, short(1)));
        entries.push((262, 3, 1, short(32803)));
        entries.push((271, 2, 10, b"Chitrakar\0".to_vec()));
        entries.push((272, 2, 5, b"Test\0".to_vec()));
        entries.push((273, 4, 1, long(0))); // filled below
        entries.push((274, 3, 1, short(1)));
        entries.push((277, 3, 1, short(1)));
        entries.push((278, 4, 1, long(h)));
        entries.push((279, 4, 1, long(w * h * 2)));
        entries.push((33421, 3, 2, [short(2), short(2)].concat()));
        entries.push((33422, 1, 4, vec![0, 1, 1, 2]));
        // How it was taken: f/4 at 35 mm through a lens named for a test,
        // a 250th at ISO 400 two thirds of a stop down, one afternoon.
        let rational = |n: u32, d: u32| [n.to_le_bytes(), d.to_le_bytes()].concat();
        entries.push((33434, 5, 1, rational(1, 250)));
        entries.push((33437, 5, 1, rational(4, 1)));
        entries.push((34855, 3, 1, short(400)));
        entries.push((36867, 2, 20, b"2026:10:31 16:42:07\0".to_vec()));
        entries.push((
            37380,
            10,
            1,
            [(-2i32).to_le_bytes(), 3i32.to_le_bytes()].concat(),
        ));
        entries.push((37386, 5, 1, rational(35, 1)));
        entries.push((42035, 2, 10, b"Chitrakar\0".to_vec()));
        entries.push((42036, 2, 14, b"Test 35mm f/2\0".to_vec()));
        entries.push((50706, 1, 4, vec![1, 4, 0, 0]));
        entries.push((50717, 4, 1, long(white as u32)));
        entries.push((
            50721,
            10,
            9,
            matrix
                .iter()
                .flat_map(|v| [v.to_le_bytes(), 10000i32.to_le_bytes()].concat())
                .collect(),
        ));
        entries.push((
            50728,
            5,
            3,
            neutral
                .iter()
                .flat_map(|v| {
                    [((v * 1e6) as u32).to_le_bytes(), 1_000_000u32.to_le_bytes()].concat()
                })
                .collect(),
        ));
        let ifd_len = 2 + entries.len() * 12 + 4;
        let extra_at = 8 + ifd_len;
        let mut ifd = (entries.len() as u16).to_le_bytes().to_vec();
        for (tag, kind, count, value) in &entries {
            ifd.extend_from_slice(&tag.to_le_bytes());
            ifd.extend_from_slice(&kind.to_le_bytes());
            ifd.extend_from_slice(&count.to_le_bytes());
            if value.len() <= 4 {
                let mut v = value.clone();
                v.resize(4, 0);
                ifd.extend_from_slice(&v);
            } else {
                ifd.extend_from_slice(&((extra_at + extra.len()) as u32).to_le_bytes());
                extra.extend_from_slice(value);
                if extra.len() % 2 == 1 {
                    extra.push(0);
                }
            }
        }
        ifd.extend_from_slice(&0u32.to_le_bytes());
        let pixels_at = (extra_at + extra.len()) as u32;
        // The strip's offset is the ninth entry's value.
        let strip = 2 + 8 * 12 + 8;
        ifd[strip..strip + 4].copy_from_slice(&pixels_at.to_le_bytes());
        let mut out = b"II*\0".to_vec();
        out.extend_from_slice(&8u32.to_le_bytes());
        out.extend_from_slice(&ifd);
        out.extend_from_slice(&extra);
        out.extend_from_slice(&pixels);
        out
    }
}

/// How many of `mask`'s pixels are set in the square of radius `r`
/// round each pixel: two passes of running sums, so the cost does not
/// grow with the square.
fn boxed(mask: &[u32], w: usize, h: usize, r: usize) -> Vec<u32> {
    let mut rows = vec![0u32; w * h];
    for y in 0..h {
        let line = &mask[y * w..(y + 1) * w];
        let mut sum: u32 = line[..(r + 1).min(w)].iter().sum();
        for x in 0..w {
            rows[y * w + x] = sum;
            if x + r + 1 < w {
                sum += line[x + r + 1];
            }
            if x >= r {
                sum -= line[x - r];
            }
        }
    }
    let mut out = vec![0u32; w * h];
    for x in 0..w {
        let mut sum: u32 = (0..(r + 1).min(h)).map(|y| rows[y * w + x]).sum();
        for y in 0..h {
            out[y * w + x] = sum;
            if y + r + 1 < h {
                sum += rows[(y + r + 1) * w + x];
            }
            if y >= r {
                sum -= rows[(y - r) * w + x];
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grey_card(neutral: [f32; 3]) -> RawPhoto {
        // Half the frame a mid grey, half a light grey, through a camera
        // whose light made grey read as `neutral`.
        let dng = sample::packed(32, 16, 4095, neutral, |x, _| {
            if x < 16 {
                [0.18; 3]
            } else {
                [0.6; 3]
            }
        });
        crate::raw::unpack(&dng).unwrap()
    }

    #[test]
    fn the_base_curve_turns_about_the_middle_deepens_shadows_and_rolls_into_white() {
        let m = 0.12;
        assert!((base_curve(m, m) - m).abs() < 1e-6, "the middle stays put");
        let stops = |s: f32| (base_curve(m * s.exp2(), m) / m).log2();
        assert!(stops(-2.0) < -3.4 && stops(-2.0) > -4.0, "{}", stops(-2.0));
        assert!(stops(1.0) > 1.1 && stops(1.0) < 1.4, "{}", stops(1.0));
        assert!(stops(3.0) < 3.0, "{}", stops(3.0));
        // Rising everywhere, smooth enough that no step of a twentieth of
        // a stop jumps.
        let mut last = 0.0;
        for i in 0..400 {
            let x = -10.0 + i as f32 * 0.05;
            let y = base_curve(m * x.exp2(), m);
            assert!(y > last, "falls at {x} stops");
            assert!(i == 0 || (y / last).log2() < 0.2, "jumps at {x}");
            last = y;
        }
        assert_eq!(base_curve(0.0, m), 0.0);
    }

    #[test]
    fn the_base_curve_deepens_the_shadows_and_leaves_the_middle() {
        // A ramp from deep shadow to light, so there is a middle and
        // tones either side of it.
        let packed = sample::packed(120, 20, 4095, [1.0; 3], |x, _| {
            [0.01 + 0.8 * (x as f32 / 119.0).powi(2); 3]
        });
        let photo = crate::raw::unpack(&packed).unwrap();
        let plain = photo.develop(&RawDevelop::default());
        let curved = photo.develop(&RawDevelop {
            curve: true,
            ..Default::default()
        });
        let at = |img: &SourceImage, x: u32| luma(img, x, 10);
        assert!(
            at(&curved, 12) < at(&plain, 12) - 8.0,
            "{} against {}",
            at(&curved, 12),
            at(&plain, 12)
        );
        // Somewhere along the ramp the two are the same: its middle.
        let crosses =
            (1..119).any(|x| (at(&curved, x) - at(&plain, x)).abs() < 3.0 && at(&plain, x) > 40.0);
        assert!(crosses);
        assert!(photo.middle > 0.0 && photo.middle < 1.0);
    }

    #[test]
    fn settings_from_before_the_curve_have_none_and_new_ones_say_so() {
        let old: RawDevelop = serde_json::from_str(r#"{"exposure":0.5}"#).unwrap();
        assert!(!old.curve);
        let json = serde_json::to_string(&RawDevelop {
            curve: true,
            ..Default::default()
        })
        .unwrap();
        assert!(json.contains("\"curve\":true"));
        assert!(serde_json::to_string(&old)
            .unwrap()
            .contains("\"curve\":false"));
    }

    /// A lens of one curve each, straight from the middle to past the
    /// corners.
    fn lens_of(distortion: [f32; 2], light: [f32; 2], red: f32, blue: f32) -> Lens {
        Lens {
            radii: vec![0.0, 1.2],
            distortion: distortion.to_vec(),
            red: vec![0.0, red],
            blue: vec![0.0, blue],
            light: light.to_vec(),
        }
    }

    fn luma(img: &SourceImage, x: u32, y: u32) -> f32 {
        let p = px(img, x, y);
        0.3 * p[0] as f32 + 0.59 * p[1] as f32 + 0.11 * p[2] as f32
    }

    #[test]
    fn a_photograph_developed_on_many_threads_is_the_one_developed_on_one() {
        // X-Trans and Bayer, through a lens, turned, with Detail: every
        // stage that runs a band or a row to a thread. Bands of 128 rows,
        // so a photograph of several.
        let scene = |x: usize, y: usize| {
            let v = ((x * 7 + y * 13) % 97) as f32 / 97.0;
            [0.2 + 0.6 * v, 0.3 + 0.4 * (1.0 - v), 0.5 * v]
        };
        let mut x_trans = x_trans_photo(150, 300, scene);
        x_trans.orientation = 6;
        let mut bayer =
            crate::raw::unpack(&sample::packed(150, 300, 4095, [0.8, 1.0, 0.6], |x, y| {
                scene(x as usize, y as usize)
            }))
            .unwrap();
        bayer.orientation = 3;
        let s = RawDevelop {
            sharpen: 60.0,
            noise: 40.0,
            ..Default::default()
        };
        for mut photo in [x_trans, bayer] {
            photo.lens = Some(lens_of([0.0, -4.0], [100.0, 50.0], 0.001, -0.001));
            let on = |threads: usize| {
                rayon::ThreadPoolBuilder::new()
                    .num_threads(threads)
                    .build()
                    .unwrap()
                    .install(|| photo.develop(&s))
            };
            let (one, many) = (on(1), on(4));
            assert_eq!((one.width, one.height), (many.width, many.height));
            assert!(one.rgba8 == many.rgba8, "the same bytes");
        }
    }

    #[test]
    fn a_lens_s_dark_corners_are_made_even() {
        let lens = lens_of([0.0, 0.0], [100.0, 40.0], 0.0, 0.0);
        let (w, h) = (120u32, 80u32);
        // A grey card through a lens that darkens towards the corners
        // as the lens says it does.
        let r = |x: u32, y: u32| {
            let (dx, dy) = (x as f32 + 0.5 - 60.0, y as f32 + 0.5 - 40.0);
            (dx * dx + dy * dy).sqrt() / (60f32 * 60.0 + 40.0 * 40.0).sqrt()
        };
        let packed = sample::packed(w, h, 4095, [1.0; 3], |x, y| {
            [0.3 * (1.0 - 0.5 * r(x, y)); 3]
        });
        let mut photo = crate::raw::unpack(&packed).unwrap();
        photo.lens = Some(lens);
        assert!(photo.has_lens());
        let s = RawDevelop::default();
        let on = photo.develop(&s);
        let off = photo.develop(&RawDevelop {
            uncorrected: true,
            ..s.clone()
        });
        let (middle, corner) = ((60, 40), (4, 4));
        assert!(luma(&off, corner.0, corner.1) < luma(&off, middle.0, middle.1) - 20.0);
        assert!(
            (luma(&on, corner.0, corner.1) - luma(&on, middle.0, middle.1)).abs() < 4.0,
            "{} against {}",
            luma(&on, corner.0, corner.1),
            luma(&on, middle.0, middle.1)
        );
        // The preview is the develop, smaller, here too.
        let small = photo.preview(60).develop(&photo, &s);
        let (sw, sh) = (small.width, small.height);
        let (pm, pc) = (luma(&small, sw / 2, sh / 2), luma(&small, 1, 1));
        assert!((pm - pc).abs() < 5.0, "{pc} against {pm}");
    }

    /// Where the bright part of a picture is, on average.
    fn centroid(img: &SourceImage) -> (f32, f32) {
        let (mut sx, mut sy, mut n) = (0f32, 0f32, 0f32);
        for y in 0..img.height {
            for x in 0..img.width {
                let v = luma(img, x, y);
                if v > 128.0 {
                    sx += x as f32 + 0.5;
                    sy += y as f32 + 0.5;
                    n += 1.0;
                }
            }
        }
        (sx / n, sy / n)
    }

    #[test]
    fn a_lens_s_barrel_is_put_straight_where_it_says() {
        // Four in a hundred short everywhere: a point lands 1/0.96 as far
        // out as the sensor caught it.
        let (w, h) = (200u32, 150u32);
        let packed = sample::packed(w, h, 4095, [1.0; 3], |x, y| {
            if (146..154).contains(&x) && (30..38).contains(&y) {
                [0.9; 3]
            } else {
                [0.02; 3]
            }
        });
        let mut photo = crate::raw::unpack(&packed).unwrap();
        let s = RawDevelop::default();
        let (bx, by) = centroid(&photo.develop(&s));
        photo.lens = Some(lens_of([-4.0, -4.0], [100.0, 100.0], 0.0, 0.0));
        let (cx, cy) = centroid(&photo.develop(&s));
        let (ex, ey) = (100.0 + (bx - 100.0) / 0.96, 75.0 + (by - 75.0) / 0.96);
        assert!(
            (cx - ex).abs() < 0.3 && (cy - ey).abs() < 0.3,
            "({cx}, {cy}) against ({ex}, {ey})"
        );
        // Turned, it lands in the same place of the turned picture.
        photo.orientation = 6;
        let turned = photo.develop(&s);
        let (tx, ty) = centroid(&turned);
        assert!(
            (tx - (150.0 - ey)).abs() < 0.3 && (ty - ex).abs() < 0.3,
            "({tx}, {ty})"
        );
    }

    /// Picking grey on a photograph its lens straightens reads the colour
    /// from where the point shown came from: read where it was clicked, a
    /// grey card near a corner read the orange wall beside it.
    #[test]
    fn picking_grey_reads_through_the_lens() {
        let (w, h) = (200u32, 150u32);
        let packed = sample::packed(w, h, 4095, [1.0; 3], |x, y| {
            if (22..34).contains(&x) && (14..26).contains(&y) {
                [0.4; 3]
            } else {
                [0.9, 0.45, 0.12]
            }
        });
        let mut photo = crate::raw::unpack(&packed).unwrap();
        photo.lens = Some(lens_of([-15.0, -15.0], [100.0, 100.0], 0.0, 0.0));
        let s = RawDevelop::default();
        let preview = photo.preview(200);
        let shown = preview.develop(&photo, &s);
        // The card where the preview shows it: its greyest pixels' middle.
        let (sw, sh) = (shown.width as usize, shown.height as usize);
        let (mut sx, mut sy, mut n) = (0usize, 0usize, 0usize);
        for y in 0..sh {
            for x in 0..sw {
                let p = &shown.rgba8[(y * sw + x) * 4..(y * sw + x) * 4 + 3];
                let spread = p.iter().max().unwrap() - p.iter().min().unwrap();
                if spread < 12 && p[1] > 40 {
                    sx += x;
                    sy += y;
                    n += 1;
                }
            }
        }
        assert!(n > 20, "the card is shown ({n} pixels)");
        let (cx, cy) = ((sx / n) as u32, (sy / n) as u32);
        let [k, _] = photo.white_at(&preview, Some(&s), cx, cy).unwrap();
        let [shot, _] = photo.as_shot_white();
        assert!(
            (k - shot).abs() < 300.0,
            "picked {k} K where the card, grey as shot, is {shot} K"
        );
    }

    #[test]
    fn a_lens_s_pincushion_is_zoomed_so_no_corner_is_empty() {
        // Points taken from further out than they land: without a zoom
        // the corners would be taken from past the sensor's edge.
        let (w, h) = (120f32, 90f32);
        for (lens, least, most) in [
            (lens_of([0.0, 6.0], [100.0, 100.0], 0.0, 0.0), 1.04, 1.06),
            (lens_of([0.0, 3.0], [100.0, 100.0], 0.02, -0.02), 1.02, 1.05),
            (lens_of([0.0, -6.0], [100.0, 100.0], 0.0, 0.0), 1.0, 1.0),
        ] {
            let warp = lens.warp(w, h).unwrap();
            assert!(
                (least..=most).contains(&warp.zoom),
                "zoom {} for {:?}",
                warp.zoom,
                lens.distortion
            );
            for i in 0..=200 {
                let f = i as f32 / 200.0;
                for (x, y) in [
                    (-w / 2.0 + f * w, -h / 2.0),
                    (-w / 2.0 + f * w, h / 2.0),
                    (-w / 2.0, -h / 2.0 + f * h),
                    (w / 2.0, -h / 2.0 + f * h),
                ] {
                    for c in 0..3 {
                        let (sx, sy) = warp.source(x, y, c);
                        assert!(sx.abs() <= w / 2.0 + 0.5 && sy.abs() <= h / 2.0 + 0.5);
                    }
                }
            }
        }
    }

    #[test]
    fn a_lens_s_colour_fringes_move_red_and_blue_apart_from_green() {
        // Red eight in a hundred further out than green at the corners:
        // a white square near the edge comes out with red's part moved.
        let (w, h) = (200u32, 150u32);
        let packed = sample::packed(w, h, 4095, [1.0; 3], |x, y| {
            if (170..180).contains(&x) && (70..80).contains(&y) {
                [0.9; 3]
            } else {
                [0.02; 3]
            }
        });
        let mut photo = crate::raw::unpack(&packed).unwrap();
        photo.lens = Some(lens_of([0.0, 0.0], [100.0, 100.0], 0.08, 0.0));
        let img = photo.develop(&RawDevelop::default());
        // Red is taken from about 3.7% further out there, so the square
        // in red sits that much further in than in green: it starts and
        // ends a few pixels sooner.
        let span = |c: usize| {
            let lit: Vec<u32> = (100..200).filter(|&x| px(&img, x, 75)[c] > 200).collect();
            (lit[0], lit[lit.len() - 1])
        };
        let (red, green) = (span(0), span(1));
        assert!(
            red.0 + 2 < green.0 && red.1 + 2 < green.1,
            "red {red:?}, green {green:?}"
        );
    }

    #[test]
    fn corrections_left_off_are_the_develop_without_a_lens() {
        let mut photo = grey_card([0.5, 1.0, 0.7]);
        let s = RawDevelop {
            exposure: 0.3,
            ..Default::default()
        };
        let plain = photo.develop(&s);
        photo.lens = Some(lens_of([-3.0, -6.0], [100.0, 60.0], 0.01, -0.01));
        let off = photo.develop(&RawDevelop {
            uncorrected: true,
            ..s.clone()
        });
        assert_eq!(plain.rgba8, off.rgba8);
        assert_ne!(plain.rgba8, photo.develop(&s).rgba8);
    }

    /// A grey card developed, with `ops` as its DNG's opcode list 3 over
    /// the whole of it.
    fn with_list3(photo: &RawPhoto, ops: Vec<Op>) -> RawPhoto {
        let mut p = photo.clone();
        p.dng = Some((
            Frame {
                left: 0,
                top: 0,
                width: p.width,
                height: p.height,
            },
            ops,
        ));
        p
    }

    #[test]
    fn a_dng_s_vignette_lifts_the_corners_by_its_polynomial() {
        let photo =
            crate::raw::unpack(&sample::packed(120, 80, 4095, [1.0; 3], |_, _| [0.2; 3])).unwrap();
        let lifted = with_list3(
            &photo,
            vec![Op::Vignette {
                k: [1.0, 0.0, 0.0, 0.0, 0.0],
                centre: [0.5, 0.5],
            }],
        );
        // Two stops down, so that a flat card is not white already.
        let s = RawDevelop {
            exposure: -2.0,
            ..Default::default()
        };
        let (plain, on) = (photo.develop(&s), lifted.develop(&s));
        assert!(lifted.has_lens() && !photo.has_lens());
        // The middle as it was; a corner twice the light (r = 1 there).
        let (mid, corner) = ((60, 40), (0, 0));
        assert!((luma(&on, mid.0, mid.1) - luma(&plain, mid.0, mid.1)).abs() < 2.0);
        assert!(luma(&on, corner.0, corner.1) > luma(&plain, corner.0, corner.1) + 20.0);
        let off = lifted.develop(&RawDevelop {
            uncorrected: true,
            ..s
        });
        assert_eq!(off.rgba8, plain.rgba8);
    }

    #[test]
    fn a_dng_s_warp_moves_what_it_says_and_nothing_when_it_is_the_identity() {
        let (w, h) = (200u32, 150u32);
        let packed = sample::packed(w, h, 4095, [1.0; 3], |x, y| {
            if (146..154).contains(&x) && (30..38).contains(&y) {
                [0.9; 3]
            } else {
                [0.02; 3]
            }
        });
        let photo = crate::raw::unpack(&packed).unwrap();
        let s = RawDevelop::default();
        let plain = photo.develop(&s);
        let warp = |k0: f32| {
            vec![Op::Warp {
                planes: vec![[k0, 0.0, 0.0, 0.0, 0.0, 0.0]],
                centre: [0.5, 0.5],
            }]
        };
        assert_eq!(with_list3(&photo, warp(1.0)).develop(&s).rgba8, plain.rgba8);
        // Each point taken from 0.96 as far out: it lands 1/0.96 out.
        let (bx, by) = centroid(&plain);
        let (cx, cy) = centroid(&with_list3(&photo, warp(0.96)).develop(&s));
        let (ex, ey) = (100.0 + (bx - 100.0) / 0.96, 75.0 + (by - 75.0) / 0.96);
        assert!(
            (cx - ex).abs() < 0.3 && (cy - ey).abs() < 0.3,
            "({cx}, {cy}) against ({ex}, {ey})"
        );
    }

    #[test]
    fn a_dng_s_gain_maps_on_the_mosaic_are_its_own_colour_s_sites() {
        // Twice the light on the red sites of the right half: as if the
        // camera's red corner were dark and the map put it right.
        let packed = sample::packed(40, 20, 4095, [1.0; 3], |_, _| [0.2; 3]);
        let mut photo = crate::raw::unpack(&packed).unwrap();
        let before = photo.data.clone();
        let frame = Frame {
            left: 0,
            top: 0,
            width: 40,
            height: 20,
        };
        let map = crate::opcodes::parse(&crate::opcodes::tests::list(&[(
            9,
            crate::opcodes::tests::gain_map([0, 20, 20, 40], (0, 1), 2, (1, 1), &[2.0]),
        )]));
        mosaic_gains(&mut photo, &map, &frame);
        for y in 0..20 {
            for x in 0..40 {
                let (was, now) = (before[y * 40 + x], photo.data[y * 40 + x]);
                if x >= 20 && x % 2 == 0 && y % 2 == 0 {
                    assert!(
                        (now as i32 - 2 * was as i32).abs() <= 1,
                        "({x}, {y}) {was} to {now}"
                    );
                } else {
                    assert_eq!(now, was, "({x}, {y})");
                }
            }
        }
    }

    #[test]
    fn a_packed_mosaic_carries_a_dng_s_opcodes() {
        let mut packed = sample::packed(32, 16, 4095, [1.0; 3], |_, _| [0.3; 3]);
        packed[4..8].copy_from_slice(&3u32.to_le_bytes());
        packed.extend_from_slice(&0u32.to_le_bytes());
        for v in [0u32, 0, 32, 16] {
            packed.extend_from_slice(&v.to_le_bytes());
        }
        let two = crate::opcodes::tests::list(&[(
            9,
            crate::opcodes::tests::gain_map([0, 0, 16, 32], (0, 1), 1, (1, 1), &[1.5]),
        )]);
        let three = crate::opcodes::tests::list(&[(
            3,
            crate::opcodes::tests::f64s(&[0.3, 0.0, 0.0, 0.0, 0.0, 0.5, 0.5]),
        )]);
        for list in [&two, &three] {
            packed.extend_from_slice(&(list.len() as u32).to_le_bytes());
            packed.extend_from_slice(list);
        }
        let plain =
            crate::raw::unpack(&sample::packed(32, 16, 4095, [1.0; 3], |_, _| [0.3; 3])).unwrap();
        let photo = crate::raw::unpack(&packed).unwrap();
        assert!(photo.has_lens());
        assert!(photo.data[0] > plain.data[0], "list 2 applied once read");
        assert!(matches!(
            photo.dng.as_ref().unwrap().1[0],
            Op::Vignette { .. }
        ));
        for end in packed.len() - three.len()..packed.len() {
            let _ = crate::raw::unpack(&packed[..end]);
        }
    }

    #[test]
    fn a_packed_mosaic_carries_its_lens() {
        let mut packed = sample::packed(32, 16, 4095, [1.0; 3], |_, _| [0.3; 3]);
        // Version 1, as before: no lens.
        assert!(crate::raw::unpack(&packed).unwrap().lens.is_none());
        packed[4..8].copy_from_slice(&2u32.to_le_bytes());
        let lens = lens_of([-1.0, -2.0], [100.0, 80.0], 0.001, -0.002);
        let mut with = packed.clone();
        with.extend_from_slice(&2u32.to_le_bytes());
        for v in [
            &lens.radii,
            &lens.distortion,
            &lens.red,
            &lens.blue,
            &lens.light,
        ]
        .into_iter()
        .flatten()
        {
            with.extend_from_slice(&v.to_le_bytes());
        }
        assert_eq!(crate::raw::unpack(&with).unwrap().lens, Some(lens));
        // Version 2 with none, and cut short anywhere in the lens.
        let mut none = packed.clone();
        none.extend_from_slice(&0u32.to_le_bytes());
        assert!(crate::raw::unpack(&none).unwrap().lens.is_none());
        for end in packed.len()..with.len() {
            assert!(crate::raw::unpack(&with[..end]).is_err(), "cut at {end}");
        }
    }

    /// X-Trans away from the edges reads its neighbours from the tile's
    /// lists; they are the search's own answer, site for site, crop and
    /// all, so a photograph develops exactly as it did when every site
    /// searched.
    #[test]
    fn x_trans_neighbours_from_the_tile_are_the_ones_searched_for() {
        const XTRANS: [[usize; 6]; 6] = [
            [1, 1, 0, 1, 1, 2],
            [1, 1, 2, 1, 1, 0],
            [2, 0, 1, 0, 2, 1],
            [1, 1, 2, 1, 1, 0],
            [1, 1, 0, 1, 1, 2],
            [0, 2, 1, 2, 0, 1],
        ];
        let (w, h) = (40usize, 30usize);
        let mut seed = 12345u32;
        let data: Vec<u16> = (0..w * h)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 16) as u16
            })
            .collect();
        let color_at = |y: usize, x: usize| XTRANS[y % 6][x % 6];
        // An odd crop, so the tile starts part way into the pattern.
        let photo = RawPhoto::from_mosaic(&Mosaic {
            width: w,
            height: h,
            cpp: 1,
            data: &data,
            color_at: &color_at,
            black: [0.0; 4],
            white: [65535.0; 4],
            wb: [2.0, 1.0, 1.5, f32::NAN],
            xyz_to_cam: [[0.0; 3]; 4],
            crops: [1, 2, 3, 5],
            orientation: 1,
        })
        .unwrap();
        assert!(!photo.bayer);
        let wb = [2.0, 1.0, 1.5];
        for y in 0..photo.height {
            for x in 0..photo.width {
                let (fast, searched) = (photo.demosaic_at(y, x, &wb), photo.searched(y, x, &wb));
                assert_eq!(
                    fast.map(f32::to_bits),
                    searched.map(f32::to_bits),
                    "at {x}, {y}"
                );
            }
        }
    }

    /// An X-Trans photograph of `scene` (linear RGB, 0 to 1, by site),
    /// cropped so the tile starts part way into the pattern.
    fn x_trans_photo(w: usize, h: usize, scene: impl Fn(usize, usize) -> [f32; 3]) -> RawPhoto {
        const XTRANS: [[usize; 6]; 6] = [
            [1, 1, 0, 1, 1, 2],
            [1, 1, 2, 1, 1, 0],
            [2, 0, 1, 0, 2, 1],
            [1, 1, 2, 1, 1, 0],
            [1, 1, 0, 1, 1, 2],
            [0, 2, 1, 2, 0, 1],
        ];
        let color_at = |y: usize, x: usize| XTRANS[y % 6][x % 6];
        let data: Vec<u16> = (0..w * h)
            .map(|i| {
                let (y, x) = (i / w, i % w);
                (scene(y, x)[color_at(y, x)] * 65535.0).round() as u16
            })
            .collect();
        RawPhoto::from_mosaic(&Mosaic {
            width: w,
            height: h,
            cpp: 1,
            data: &data,
            color_at: &color_at,
            black: [0.0; 4],
            white: [65535.0; 4],
            wb: [1.0, 1.0, 1.0, f32::NAN],
            xyz_to_cam: [[0.0; 3]; 4],
            crops: [1, 0, 0, 3],
            orientation: 1,
        })
        .unwrap()
    }

    /// Shapes with hard edges over gradients, and fine stripes: what a
    /// demosaic gets wrong.
    fn busy(y: usize, x: usize) -> [f32; 3] {
        let (fy, fx) = (y as f32, x as f32);
        let mut c = [0.2 + fx / 300.0, 0.3 + fy / 400.0, 0.5 - fx / 600.0];
        if ((fx - 40.0).powi(2) + (fy - 50.0).powi(2)) < 900.0 {
            c = [0.8, 0.15, 0.1];
        }
        if (70.0..110.0).contains(&fx) && (20.0..60.0).contains(&fy) {
            c = [0.1, 0.6, 0.2];
        }
        if fy > 80.0 && (x / 3).is_multiple_of(2) {
            c = c.map(|v| v * 0.3);
        }
        c
    }

    #[test]
    fn x_trans_in_bands_is_x_trans_all_at_once() {
        let photo = x_trans_photo(131, 97, busy);
        let (w, h) = (photo.width, photo.height);
        let wb = [1.3, 1.0, 0.8];
        let (mut planes, mut whole) = (Planes::default(), Vec::new());
        photo.region((0, h, 0, w), &wb, &mut planes, &mut whole);
        // Bands of seven rows, and a square cut from the middle, each
        // with the same planes used again.
        let mut banded = Vec::new();
        let mut band = Vec::new();
        for y0 in (0..h).step_by(7) {
            photo.region((y0, (y0 + 7).min(h), 0, w), &wb, &mut planes, &mut band);
            banded.extend_from_slice(&band);
        }
        let bits = |v: &[[f32; 3]]| v.iter().flatten().map(|f| f.to_bits()).collect::<Vec<_>>();
        assert_eq!(bits(&banded), bits(&whole));
        let (sx0, sx1, sy0, sy1) = (13, 77, 4, 61);
        photo.region((sy0, sy1, sx0, sx1), &wb, &mut planes, &mut band);
        let cut: Vec<[f32; 3]> = (sy0..sy1)
            .flat_map(|y| whole[y * w + sx0..y * w + sx1].to_vec())
            .collect();
        assert_eq!(bits(&band), bits(&cut));
    }

    /// How far a demosaic is from `scene` (in light, over the photograph
    /// less its edges): the root of the mean square, and the mean of how
    /// far red and blue stand from green beyond what they should.
    fn off_from(
        photo: &RawPhoto,
        got: &[[f32; 3]],
        scene: impl Fn(usize, usize) -> [f32; 3],
    ) -> (f32, f32) {
        let (w, h) = (photo.width, photo.height);
        let (mut sq, mut colour, mut n) = (0f64, 0f64, 0f64);
        for y in 12..h - 12 {
            for x in 12..w - 12 {
                // The photograph was cropped by one row and three columns.
                let t = scene(y + 1, x + 3);
                let g = got[y * w + x];
                for c in 0..3 {
                    sq += ((g[c] - t[c]) as f64).powi(2);
                }
                colour += (((g[0] - g[1]) - (t[0] - t[1])).abs()
                    + ((g[2] - g[1]) - (t[2] - t[1])).abs()) as f64;
                n += 1.0;
            }
        }
        ((sq / (n * 3.0)).sqrt() as f32, (colour / n) as f32)
    }

    #[test]
    fn x_trans_is_closer_than_the_average_it_replaced() {
        let photo = x_trans_photo(160, 120, busy);
        let (w, h) = (photo.width, photo.height);
        let mut got = Vec::new();
        photo.region((0, h, 0, w), &[1.0; 3], &mut Planes::default(), &mut got);
        let averaged: Vec<[f32; 3]> = (0..w * h)
            .map(|i| photo.searched(i / w, i % w, &[1.0; 3]))
            .collect();
        let (new, new_colour) = off_from(&photo, &got, busy);
        let (old, old_colour) = off_from(&photo, &averaged, busy);
        assert!(new < old * 0.5, "{new} against {old}");
        assert!(
            new_colour < old_colour * 0.4,
            "{new_colour} against {old_colour}"
        );
    }

    /// A grey scene with hard edges: what the old average fringed with
    /// colour, and what following green should leave nearly grey.
    #[test]
    fn x_trans_keeps_a_grey_edge_grey() {
        let grey = |y: usize, x: usize| {
            let v = if (x + y / 3) % 17 < 8 { 0.8 } else { 0.1 };
            [v; 3]
        };
        let photo = x_trans_photo(120, 90, grey);
        let (w, h) = (photo.width, photo.height);
        let mut got = Vec::new();
        photo.region((0, h, 0, w), &[1.0; 3], &mut Planes::default(), &mut got);
        let averaged: Vec<[f32; 3]> = (0..w * h)
            .map(|i| photo.searched(i / w, i % w, &[1.0; 3]))
            .collect();
        let (_, new_colour) = off_from(&photo, &got, grey);
        let (_, old_colour) = off_from(&photo, &averaged, grey);
        assert!(
            new_colour < old_colour * 0.25,
            "{new_colour} against {old_colour}"
        );
    }

    /// A mosaic of `scene` (balanced light, by site, any brightness)
    /// taken under `gains` and clipped where a sensor clips.
    fn clipped_photo(
        w: usize,
        h: usize,
        gains: [f32; 3],
        scene: impl Fn(usize, usize) -> [f32; 3],
    ) -> RawPhoto {
        let bayer = |y: usize, x: usize| [[0usize, 1], [1, 2]][y % 2][x % 2];
        let data: Vec<u16> = (0..w * h)
            .map(|i| {
                let (y, x) = (i / w, i % w);
                let c = bayer(y, x);
                ((scene(y, x)[c] / gains[c]).clamp(0.0, 1.0) * 65535.0).round() as u16
            })
            .collect();
        RawPhoto::from_mosaic(&Mosaic {
            width: w,
            height: h,
            cpp: 1,
            data: &data,
            color_at: &bayer,
            black: [0.0; 4],
            white: [65535.0; 4],
            wb: [gains[0], gains[1], gains[2], f32::NAN],
            xyz_to_cam: [[0.0; 3]; 4],
            crops: [0; 4],
            orientation: 1,
        })
        .unwrap()
    }

    #[test]
    fn a_highlight_blown_in_every_colour_is_white_and_darkens_to_grey() {
        // A sky past what every colour of the sensor could hold, under a
        // balance whose own colour (2, 1, 1.6) is a strong magenta.
        let photo = clipped_photo(40, 30, [2.0, 1.0, 1.6], |_, x| {
            if x < 20 {
                [0.3; 3]
            } else {
                [9.0; 3]
            }
        });
        let s = RawDevelop {
            exposure: -3.0,
            ..Default::default()
        };
        let img = photo.develop(&s);
        let p = px(&img, 30, 15);
        assert!(
            p[0].abs_diff(p[1]) <= 2 && p[1].abs_diff(p[2]) <= 2,
            "the blown sky darkened is grey, {p:?}"
        );
        let bright = px(&photo.develop(&RawDevelop::default()), 30, 15);
        assert_eq!(bright, [255, 255, 255]);
    }

    /// A white sky past where green and blue clip, red not, over darker
    /// ground: rebuilt grey, as it was, where measured at the very edge
    /// of the sky the colours were judged against its own red and it came
    /// back magenta, darkened or not.
    #[test]
    fn a_white_sky_clipped_in_green_and_blue_comes_back_white() {
        let photo = clipped_photo(60, 40, [2.0, 1.0, 1.54], |y, _| {
            if y < 20 {
                [1.6; 3]
            } else {
                [0.35; 3]
            }
        });
        let mut got = Vec::new();
        photo.region(
            (0, 40, 0, 60),
            &photo.as_shot.clone(),
            &mut Planes::default(),
            &mut got,
        );
        for (y, x) in [(5usize, 30usize), (10, 10), (15, 50)] {
            let p = got[y * 60 + x];
            assert!(
                p[0] / p[1] < 1.15 && p[2] / p[1] < 1.15 && p[1] / p[0] < 1.15,
                "the sky at ({x}, {y}) is {p:?}"
            );
        }
        for exposure in [-1.0, 0.0] {
            let img = photo.develop(&RawDevelop {
                exposure,
                highlights: if exposure < 0.0 { 0.0 } else { -100.0 },
                ..Default::default()
            });
            let p = px(&img, 30, 5);
            assert!(
                p[0].abs_diff(p[1]) <= 12 && p[2].abs_diff(p[1]) <= 12,
                "developed at {exposure}, the sky is {p:?}"
            );
        }
    }

    #[test]
    fn light_past_white_under_a_colour_s_gain_is_kept() {
        // Red at 0.8 of what the sensor holds, under a gain of two: 1.6
        // balanced, which the sensor did not clip and is kept as it is.
        let photo = clipped_photo(20, 20, [2.0, 1.0, 1.6], |_, _| [1.6, 0.5, 0.4]);
        let mut got = Vec::new();
        photo.region(
            (0, 20, 0, 20),
            &photo.as_shot.clone(),
            &mut Planes::default(),
            &mut got,
        );
        let p = got[10 * 20 + 10];
        assert!(
            (p[0] - 1.6).abs() < 0.01 && (p[1] - 0.5).abs() < 0.01,
            "{p:?}"
        );
    }

    #[test]
    fn a_highlight_clipped_in_one_colour_comes_back_nearer_the_light_it_was() {
        // A warm glow rising past where red clips; green and blue never
        // do. Rebuilt, red keeps rising with them, a little short of the
        // truth, where held at white it would stop at one.
        let scene = |_: usize, x: usize| {
            let v = 0.2 + x as f32 * 0.014;
            [v * 3.0, v, v * 0.7]
        };
        let photo = clipped_photo(48, 24, [2.0, 1.0, 1.6], scene);
        let mut got = Vec::new();
        photo.region(
            (0, 24, 0, 48),
            &photo.as_shot.clone(),
            &mut Planes::default(),
            &mut got,
        );
        for x in [38usize, 42, 45] {
            let (p, t) = (got[12 * 48 + x], scene(12, x));
            assert!(t[0] / 2.0 > 1.0, "red clipped at {x}");
            assert!(
                p[0] > 2.0 && (p[0] - t[0]).abs() < (2.0 - t[0]).abs(),
                "at {x}: red {} for {}",
                p[0],
                t[0]
            );
            assert!((p[1] - t[1]).abs() < 0.05, "green as it was at {x}");
        }
    }

    /// How close clipped highlights come back: each truth file (see
    /// `demosaic_against_truth`) taken a stop over under a strong white
    /// balance, clipped where a sensor clips, developed through Bayer's
    /// pattern (X-Trans's with `PAT` set), and held against the truth,
    /// tone-mapped, where clipping touched it; and how far from grey what
    /// clipped in every colour comes out. Run by name, `--ignored
    /// --nocapture`. Before the highlights were rebuilt (everything held
    /// at white after the balance) the five Canon truths came to error
    /// 0.028–0.093 and colour 0.035–0.18; rebuilt, 0.005–0.034 and
    /// 0.011–0.066.
    #[test]
    #[ignore]
    fn highlights_against_truth() {
        let Ok(files) = std::env::var("CHITRAKAR_TEST_TRUTH") else {
            return;
        };
        const XTRANS: [[usize; 6]; 6] = [
            [1, 1, 0, 1, 1, 2],
            [1, 1, 2, 1, 1, 0],
            [2, 0, 1, 0, 2, 1],
            [1, 1, 2, 1, 1, 0],
            [1, 1, 0, 1, 1, 2],
            [0, 2, 1, 2, 0, 1],
        ];
        let xtrans = std::env::var("PAT").is_ok();
        let bayer = move |y: usize, x: usize| {
            if xtrans {
                XTRANS[y % 6][x % 6]
            } else {
                [[0usize, 1], [1, 2]][y % 2][x % 2]
            }
        };
        let gains = [2.0f32, 1.0, 1.6];
        let tone = |v: f32| v / (1.0 + v);
        for file in files.split(',') {
            let bytes = std::fs::read(file).unwrap();
            let w = u32::from_le_bytes(bytes[0..4].try_into().unwrap()) as usize;
            let h = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
            let mut truth: Vec<f32> = bytes[8..]
                .chunks_exact(4)
                .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
                .collect();
            // A stop over what put the brightest thousandth at white.
            let mut hi: Vec<f32> = truth
                .chunks_exact(3)
                .map(|p| p[0].max(p[1]).max(p[2]))
                .collect();
            hi.sort_by(f32::total_cmp);
            let k = 2.0 / hi[hi.len() * 999 / 1000].max(1e-6);
            truth.iter_mut().for_each(|v| *v *= k);
            let data: Vec<u16> = (0..w * h)
                .map(|i| {
                    let c = bayer(i / w, i % w);
                    ((truth[i * 3 + c] / gains[c]).min(1.0) * 65535.0).round() as u16
                })
                .collect();
            let photo = RawPhoto::from_mosaic(&Mosaic {
                width: w,
                height: h,
                cpp: 1,
                data: &data,
                color_at: &bayer,
                black: [0.0; 4],
                white: [65535.0; 4],
                wb: [gains[0], gains[1], gains[2], f32::NAN],
                xyz_to_cam: [[0.0; 3]; 4],
                crops: [0; 4],
                orientation: 1,
            })
            .unwrap();
            let mut got = Vec::new();
            photo.region(
                (0, h, 0, w),
                &photo.as_shot.clone(),
                &mut Planes::default(),
                &mut got,
            );
            let (mut err, mut colour, mut n) = (0f64, 0f64, 0usize);
            // By how many colours clipped: colour off as developed, and
            // two stops down (where a rebuilt colour shows).
            let (mut by, mut dark, mut nby) = ([0f64; 4], [0f64; 4], [0usize; 4]);
            // Where every colour clipped: how far from grey it comes out,
            // as a share of its brightness (what a darkening shows).
            let (mut tint, mut blown) = (0f64, 0usize);
            for i in 0..w * h {
                if (0..3).all(|c| truth[i * 3 + c] / gains[c] > 1.0) {
                    let g = got[i];
                    let m = (g[0] + g[1] + g[2]) / 3.0;
                    tint += (((g[0] - m).abs() + (g[1] - m).abs() + (g[2] - m).abs()) / m.max(1e-6))
                        as f64;
                    blown += 1;
                }
            }
            for y in 4..h - 4 {
                for x in 4..w - 4 {
                    let i = y * w + x;
                    let t = [0, 1, 2].map(|c| truth[i * 3 + c]);
                    if !(0..3).any(|c| t[c] / gains[c] > 1.0) {
                        continue;
                    }
                    let (a, b) = (got[i].map(tone), t.map(tone));
                    err += (0..3).map(|c| ((a[c] - b[c]) as f64).abs()).sum::<f64>() / 3.0;
                    colour += (((a[0] - a[1]) - (b[0] - b[1])).abs()
                        + ((a[2] - a[1]) - (b[2] - b[1])).abs())
                        as f64;
                    n += 1;
                    let off = |a: [f32; 3], b: [f32; 3]| {
                        (((a[0] - a[1]) - (b[0] - b[1])).abs()
                            + ((a[2] - a[1]) - (b[2] - b[1])).abs()) as f64
                    };
                    let k = (0..3).filter(|&c| t[c] / gains[c] > 1.0).count();
                    by[k] += off(a, b);
                    dark[k] += off(got[i].map(|v| tone(v / 4.0)), t.map(|v| tone(v / 4.0)));
                    nby[k] += 1;
                }
            }
            println!(
                "{}: {} clipped px, error {:.4}, colour {:.4}; {} blown, tint {:.3}",
                file.rsplit('/').next().unwrap(),
                n,
                err / n.max(1) as f64,
                colour / n.max(1) as f64,
                blown,
                tint / blown.max(1) as f64
            );
            for k in 1..4 {
                println!(
                    "  {k} clipped: {} px, colour {:.4}, two stops down {:.4}",
                    nby[k],
                    by[k] / nby[k].max(1) as f64,
                    dark[k] / nby[k].max(1) as f64
                );
            }
        }
    }

    /// How much of a photograph's noise Detail takes, and how much of the
    /// photograph: one named in `CHITRAKAR_TEST_PHOTO`, given a sensor's own
    /// noise at several speeds, against the same with none. Run by name:
    /// `cargo test --release -p chitrakar-codecs noise_against_truth
    /// -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn noise_against_truth() {
        let Ok(file) = std::env::var("CHITRAKAR_TEST_PHOTO") else {
            return;
        };
        let img = crate::decode(&std::fs::read(file).unwrap()).unwrap();
        let (w, h) = (1024u32, 1024u32);
        let by = (img.width.min(img.height) / 1024).max(1);
        let light = |x: u32, y: u32| {
            let mut c = [0f32; 3];
            for (dx, dy) in (0..by * by).map(|i| (i % by, i / by)) {
                let at = (((y * by + dy) * img.width + x * by + dx) * 4) as usize;
                for (k, c) in c.iter_mut().enumerate() {
                    *c += chitrakar_color::srgb_to_linear(img.rgba8[at + k] as f32 / 255.0);
                }
            }
            c.map(|v| v / (by * by) as f32 * 0.45)
        };
        let neutral = [0.46f32, 1.0, 0.82];
        let shot = |strength: f32| {
            let dng = sample::packed(w, h, 16383, neutral, |x, y| {
                let mut seed = (y * w + x).wrapping_mul(2_654_435_761) ^ 0x9e37;
                let mut next = || {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    seed as f32 / u32::MAX as f32
                };
                next();
                let mut c = light(x, y);
                for (c, n) in c.iter_mut().zip(neutral) {
                    let normal = (0..6).map(|_| next()).sum::<f32>() - 3.0;
                    let normal = normal * std::f32::consts::SQRT_2;
                    let v = *c * n;
                    let far = (v * strength + (strength * 2.5).powi(2)).sqrt();
                    *c = ((v + normal * far).max(0.0)) / n;
                }
                c
            });
            crate::raw::unpack(&dng).unwrap()
        };
        let settings = |noise: f32, color: f32| RawDevelop {
            curve: true,
            noise,
            color_noise: Some(color),
            ..Default::default()
        };
        let truth = shot(0.0).develop(&settings(0.0, 0.0)).rgba8;
        // Where the photograph is flat, and where there is something on it.
        let luma = |p: &[u8]| 0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32;
        let flat: Vec<Option<bool>> = (0..(w * h) as usize)
            .map(|i| {
                let (x, y) = (i as u32 % w, i as u32 / w);
                if x < 8 || y < 8 || x >= w - 8 || y >= h - 8 {
                    return None;
                }
                let at = |dx: i32, dy: i32| {
                    let i = ((y as i32 + dy) * w as i32 + x as i32 + dx) as usize * 4;
                    luma(&truth[i..i + 3])
                };
                let steep = (at(3, 0) - at(-3, 0)).abs() + (at(0, 3) - at(0, -3)).abs();
                match steep {
                    s if s < 3.0 => Some(true),
                    s if s > 20.0 => Some(false),
                    _ => None,
                }
            })
            .collect();
        for iso in [0.0f32, 1600.0, 3200.0, 6400.0] {
            let photo = shot(iso / 6400.0 * 0.00077);
            for (noise, color) in [
                (0.0, 0.0),
                (0.0, 25.0),
                (25.0, 25.0),
                (50.0, 50.0),
                (100.0, 100.0),
            ] {
                let started = std::time::Instant::now();
                let got = photo.develop(&settings(noise, color)).rgba8;
                let took = started.elapsed().as_millis();
                let mut say = format!("iso {iso} noise {noise} colour {color}, {took} ms:");
                for (what, which) in [("flat", true), ("detail", false)] {
                    let (mut l, mut c, mut n) = (0f64, 0f64, 0f64);
                    for (i, f) in flat.iter().enumerate() {
                        if *f != Some(which) {
                            continue;
                        }
                        let (a, b) = (&got[i * 4..i * 4 + 3], &truth[i * 4..i * 4 + 3]);
                        let (la, lb) = (luma(a), luma(b));
                        l += ((la - lb) as f64).powi(2);
                        for k in [0, 2] {
                            c += ((a[k] as f32 - la - b[k] as f32 + lb) as f64).powi(2) / 2.0;
                        }
                        n += 1.0;
                    }
                    say += &format!(" {what} {:.1} / {:.1}", (l / n).sqrt(), (c / n).sqrt());
                }
                println!("{say}");
            }
        }
    }

    /// How close each demosaic comes to a photograph whose every colour
    /// was measured — files written by `core/rawin`'s `truth` example (a
    /// Bayer raw's 2×2 blocks, one pixel each), named in
    /// `CHITRAKAR_TEST_TRUTH`, comma-separated. Each is sampled through
    /// Bayer's pattern and X-Trans's and developed back; what is printed
    /// is the error in the encoding a page is shown in. Run by name:
    /// `cargo test --release -p chitrakar-codecs demosaic_against_truth
    /// -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn demosaic_against_truth() {
        let Ok(files) = std::env::var("CHITRAKAR_TEST_TRUTH") else {
            return;
        };
        const XTRANS: [[usize; 6]; 6] = [
            [1, 1, 0, 1, 1, 2],
            [1, 1, 2, 1, 1, 0],
            [2, 0, 1, 0, 2, 1],
            [1, 1, 2, 1, 1, 0],
            [1, 1, 0, 1, 1, 2],
            [0, 2, 1, 2, 0, 1],
        ];
        let bayer = |y: usize, x: usize| [[0usize, 1], [1, 2]][y % 2][x % 2];
        let xtrans = |y: usize, x: usize| XTRANS[y % 6][x % 6];
        let encode = |v: f32| chitrakar_color::linear_to_srgb(v.clamp(0.0, 1.0)) * 255.0;
        for file in files.split(',') {
            let bytes = std::fs::read(file).unwrap();
            let w = u32::from_le_bytes(bytes[0..4].try_into().unwrap()) as usize;
            let h = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
            let truth: Vec<f32> = bytes[8..]
                .chunks_exact(4)
                .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
                .collect();
            for (name, color_at) in [
                ("bayer  ", &bayer as &dyn Fn(usize, usize) -> usize),
                ("x-trans", &xtrans),
            ] {
                let data: Vec<u16> = (0..w * h)
                    .map(|i| {
                        let v = truth[i * 3 + color_at(i / w, i % w)];
                        (v * 65535.0).round() as u16
                    })
                    .collect();
                let photo = RawPhoto::from_mosaic(&Mosaic {
                    width: w,
                    height: h,
                    cpp: 1,
                    data: &data,
                    color_at,
                    black: [0.0; 4],
                    white: [65535.0; 4],
                    wb: [1.0, 1.0, 1.0, f32::NAN],
                    xyz_to_cam: [[0.0; 3]; 4],
                    crops: [0; 4],
                    orientation: 1,
                })
                .unwrap();
                let started = std::time::Instant::now();
                let mut got = Vec::new();
                photo.region((0, h, 0, w), &[1.0; 3], &mut Planes::default(), &mut got);
                let took = started.elapsed();
                let (mut sq, mut n) = (0f64, 0f64);
                let mut per = [0f64; 3];
                let mut chroma = Vec::new();
                for y in 4..h - 4 {
                    for x in 4..w - 4 {
                        let i = y * w + x;
                        let t = [0, 1, 2].map(|c| encode(truth[i * 3 + c]));
                        let g = got[i].map(encode);
                        for c in 0..3 {
                            sq += ((g[c] - t[c]) as f64).powi(2);
                            per[c] += ((g[c] - t[c]) as f64).powi(2);
                        }
                        n += 3.0;
                        let off = ((g[0] - g[1]) - (t[0] - t[1])).abs()
                            + ((g[2] - g[1]) - (t[2] - t[1])).abs();
                        chroma.push(off);
                    }
                }
                chroma.sort_by(f32::total_cmp);
                let mean = chroma.iter().sum::<f32>() / chroma.len() as f32;
                let p99 = chroma[chroma.len() * 99 / 100];
                let psnr = 10.0 * (255.0f64.powi(2) / (sq / n)).log10();
                let per = per.map(|e| 10.0 * (255.0f64.powi(2) / (e / (n / 3.0))).log10());
                println!(
                    "{file}: {name} psnr {psnr:.2} dB (r {:.1} g {:.1} b {:.1}), colour off {mean:.2} mean, {p99:.1} at the 99th, {:.0} ns a site",
                    per[0], per[1], per[2],
                    took.as_nanos() as f64 / (w * h) as f64
                );
            }
        }
    }

    fn px(img: &SourceImage, x: u32, y: u32) -> [u8; 3] {
        let i = ((y * img.width + x) * 4) as usize;
        [img.rgba8[i], img.rgba8[i + 1], img.rgba8[i + 2]]
    }

    #[test]
    fn auto_white_finds_the_light_from_the_greys() {
        // Cells of colour and of grey, each with a texture of its own,
        // taken under a warm light (and a camera whose own balance says
        // nothing about it).
        let mut seed = 12345u32;
        let mut next = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 8) as f32 / (1u32 << 24) as f32
        };
        let cells: Vec<[f32; 3]> = (0..400)
            .map(|_| {
                let grey = next() < 0.35;
                let l = 0.1 + 0.5 * next();
                if grey {
                    [l; 3]
                } else {
                    [l * (0.3 + next()), l * (0.3 + next()), l * (0.3 + next())]
                }
            })
            .collect();
        for light in [[1.0f32, 0.8, 0.45], [0.6, 0.8, 1.0], [0.9, 1.0, 0.8]] {
            let scene = |y: usize, x: usize| {
                let c = cells[(y / 24) * 20 + x / 24];
                let t = 1.0 + 0.25 * ((x as f32 * 0.7).sin() * (y as f32 * 0.9).cos());
                [0, 1, 2].map(|k| c[k] * t * light[k])
            };
            let photo = clipped_photo(480, 480, [1.0; 3], scene);
            let preview = photo.preview(480);
            let got = photo.auto_white(&preview, None).expect("a light found");
            let gains = photo.gains_for(got[0], got[1]);
            let want = [light[1] / light[0], 1.0, light[1] / light[2]];
            for k in [0, 2] {
                assert!(
                    (gains[k] / want[k] - 1.0).abs() < 0.04,
                    "under {light:?}: gains {gains:?} for {want:?} ({got:?})"
                );
            }
        }
        // A picture with nothing in it to read says nothing.
        let flat = clipped_photo(64, 64, [1.0; 3], |_, _| [0.3, 0.2, 0.1]);
        assert_eq!(flat.auto_white(&flat.preview(64), None), None);
    }

    #[test]
    fn defringe_greys_a_purple_edge_and_leaves_a_purple_thing_alone() {
        // Pale sky, a dark strut down the middle wearing a purple line
        // along each side, a green line along one, and a purple patch in
        // the sky's corner with no edge near it.
        let (w, h) = (40usize, 30usize);
        let mut img = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let p = match x {
                    18..=21 => [30, 30, 34],
                    17 | 22 => [120, 60, 170],
                    16 => [90, 170, 80],
                    _ if x < 8 && y < 8 => [140, 100, 175],
                    _ => [190, 200, 215],
                };
                img[(y * w + x) * 4..][..4].copy_from_slice(&[p[0], p[1], p[2], 255]);
            }
        }
        let at = |v: &[u8], x: usize, y: usize| {
            let i = (y * w + x) * 4;
            [v[i], v[i + 1], v[i + 2]]
        };
        let colour = |p: [u8; 3]| p.iter().max().unwrap() - p.iter().min().unwrap();
        assert_eq!(defringe(&img, w, h, 0.0, 0.0, 2), None);
        let out = defringe(&img, w, h, 100.0, 0.0, 2).unwrap();
        for x in [17, 22] {
            assert!(
                colour(at(&out, x, 15)) <= 4,
                "the purple at {x} goes grey: {:?}",
                at(&out, x, 15)
            );
        }
        assert_eq!(at(&out, 16, 15), at(&img, 16, 15), "green is not purple");
        assert_eq!(
            at(&out, 3, 3),
            at(&img, 3, 3),
            "a purple thing away from an edge keeps its colour"
        );
        assert_eq!(at(&out, 30, 15), at(&img, 30, 15), "the sky is the sky");
        // Green's own slider takes the green line.
        let both = defringe(&img, w, h, 100.0, 100.0, 2).unwrap();
        assert!(colour(at(&both, 16, 15)) <= 4, "{:?}", at(&both, 16, 15));
        // Brightness stays: the edge keeps its shape.
        let l = |p: [u8; 3]| 0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32;
        assert!((l(at(&out, 17, 15)) - l(at(&img, 17, 15))).abs() < 2.0);
    }

    /// A Bayer photograph of soft-edged grey cells, red drawn `1 +
    /// red` times as big as green about the middle and blue `1 + blue`:
    /// a lens's lateral fringes.
    fn fringed_photo(w: usize, h: usize, red: f32, blue: f32) -> RawPhoto {
        let bayer = |y: usize, x: usize| [[0usize, 1], [1, 2]][y % 2][x % 2];
        let scene = |x: f32, y: f32| {
            let v = (x * 0.19).sin() * (y * 0.23 + 0.4 * (x * 0.031).sin()).sin();
            0.08 + 0.3 * (1.0 + (3.0 * v).tanh())
        };
        let (hw, hh) = (w as f32 * 0.5, h as f32 * 0.5);
        let data: Vec<u16> = (0..w * h)
            .map(|i| {
                let (y, x) = (i / w, i % w);
                let c = bayer(y, x);
                let grow = [1.0 + red, 1.0, 1.0 + blue][c];
                let (dx, dy) = (x as f32 + 0.5 - hw, y as f32 + 0.5 - hh);
                (scene(hw + dx / grow, hh + dy / grow) * 65535.0).round() as u16
            })
            .collect();
        RawPhoto::from_mosaic(&Mosaic {
            width: w,
            height: h,
            cpp: 1,
            data: &data,
            color_at: &bayer,
            black: [0.0; 4],
            white: [65535.0; 4],
            wb: [1.0, 1.0, 1.0, f32::NAN],
            xyz_to_cam: [[0.0; 3]; 4],
            crops: [0; 4],
            orientation: 1,
        })
        .unwrap()
    }

    /// How far red and blue stand from green, on average, over the
    /// picture's outer half (where fringes are).
    fn colour_off_grey(img: &SourceImage) -> f32 {
        let (w, h) = (img.width as f32, img.height as f32);
        let (mut sum, mut n) = (0f32, 0f32);
        for y in 4..img.height - 4 {
            for x in 4..img.width - 4 {
                let (dx, dy) = (x as f32 - w / 2.0, y as f32 - h / 2.0);
                if (dx * dx + dy * dy).sqrt() < 0.5 * (w * w + h * h).sqrt() / 2.0 {
                    continue;
                }
                let p = px(img, x, y);
                sum += (p[0] as f32 - p[1] as f32).abs() + (p[2] as f32 - p[1] as f32).abs();
                n += 1.0;
            }
        }
        sum / n
    }

    #[test]
    fn a_lens_s_fringes_are_measured_from_the_photograph_and_taken_out() {
        let photo = fringed_photo(1024, 680, 0.0015, -0.001);
        let f = photo.fringes().expect("fringes found");
        for (got, want, name) in [(f.red, 0.0015, "red"), (f.blue, -0.001, "blue")] {
            for rho in [0.3f32, 0.6, 0.9] {
                let k = Fringes::at(got, rho);
                assert!(
                    (k - want).abs() < 0.00025,
                    "{name} at {rho}: {k} for {want} ({got:?})"
                );
            }
        }
        let off = photo.develop(&RawDevelop::default());
        let on = photo.develop(&RawDevelop {
            fringe: true,
            ..Default::default()
        });
        let (before, after) = (colour_off_grey(&off), colour_off_grey(&on));
        assert!(
            after < before * 0.5,
            "fringes taken out: {after} off grey from {before}"
        );
        // A file's own figures, here wrong, give way to the measure.
        let mut told = photo.clone();
        told.give_lens(Lens::with_fringes(
            None,
            Fringes {
                red: [-0.002, 0.0],
                blue: [0.002, 0.0],
            },
        ));
        let wrong = colour_off_grey(&told.develop(&RawDevelop::default()));
        let measured = colour_off_grey(&told.develop(&RawDevelop {
            fringe: true,
            ..Default::default()
        }));
        assert!(
            measured < after * 1.1 && measured < wrong * 0.5,
            "the measure in place of the file's: {measured} against {wrong}"
        );
        // The square at its own size, out near a corner, too.
        let sq = |s: &RawDevelop| colour_off_grey(&photo.develop_square(s, 0.9, 0.85, 96));
        let (before, after) = (
            sq(&RawDevelop::default()),
            sq(&RawDevelop {
                fringe: true,
                ..Default::default()
            }),
        );
        assert!(
            after < before * 0.5,
            "the square's fringes taken out: {after} from {before}"
        );
    }

    /// A DNG whose warp moves every colour alike (a phone's, one plane)
    /// still has its fringes taken out when asked, and its warp kept:
    /// the box did nothing on such a file.
    #[test]
    fn fringes_come_out_over_a_warp_that_moves_every_colour_alike() {
        let photo = fringed_photo(512, 340, 0.003, -0.002);
        let warp = |k0: f32| {
            vec![Op::Warp {
                planes: vec![[k0, 0.0, 0.0, 0.0, 0.0, 0.0]],
                centre: [0.5, 0.5],
            }]
        };
        let warped = with_list3(&photo, warp(1.0));
        let on = RawDevelop {
            fringe: true,
            ..Default::default()
        };
        let (before, after) = (
            colour_off_grey(&warped.develop(&RawDevelop::default())),
            colour_off_grey(&warped.develop(&on)),
        );
        assert!(
            after < before * 0.6,
            "fringes taken out: {after} from {before}"
        );
        // And the file's own warp still laid on with them.
        let bent = with_list3(&photo, warp(0.97));
        assert_ne!(bent.develop(&on).rgba8, warped.develop(&on).rgba8);
    }

    /// The square at its own size shows what is under the point asked for
    /// in the straightened picture, and its colours moved as they are
    /// there: read from the same place on the sensor, it was another part
    /// of the photograph.
    #[test]
    fn a_square_shows_the_point_asked_for_through_a_warp() {
        let photo = fringed_photo(1024, 680, 0.003, -0.002);
        let bent = with_list3(
            &photo,
            vec![Op::Warp {
                planes: vec![[1.0, -0.06, 0.0, 0.0, 0.0, 0.0]],
                centre: [0.5, 0.5],
            }],
        );
        for s in [
            RawDevelop::default(),
            RawDevelop {
                fringe: true,
                ..Default::default()
            },
        ] {
            let full = bent.develop(&s);
            for (fx, fy) in [(0.9f32, 0.85f32), (0.12, 0.2), (0.5, 0.5), (0.88, 0.3)] {
                let sq = bent.develop_square(&s, fx, fy, 96);
                let (cx, cy) = ((fx * 1024.0) as u32, (fy * 680.0) as u32);
                let mut off = 0f32;
                for y in 0..9 {
                    for x in 0..9 {
                        let a = px(&full, cx + x - 4, cy + y - 4);
                        let b = px(&sq, 48 + x - 4, 48 + y - 4);
                        off += (0..3)
                            .map(|c| (a[c] as f32 - b[c] as f32).abs())
                            .sum::<f32>();
                    }
                }
                let off = off / (81.0 * 3.0);
                assert!(
                    off < 12.0,
                    "at {fx},{fy}, fringe {}: {off} levels off",
                    s.fringe
                );
            }
        }
    }

    #[test]
    fn an_x_trans_lens_s_fringes_are_measured_too() {
        let (w, h) = (1536usize, 1020usize);
        let (hw, hh) = (w as f32 * 0.5, h as f32 * 0.5);
        let scene = |x: f32, y: f32| {
            let v = (x * 0.19).sin() * (y * 0.23 + 0.4 * (x * 0.031).sin()).sin();
            0.08 + 0.3 * (1.0 + (3.0 * v).tanh())
        };
        let photo = x_trans_photo(w, h, |y, x| {
            let (dx, dy) = (x as f32 + 0.5 - hw, y as f32 + 0.5 - hh);
            [1.0012f32, 1.0, 0.9993].map(|g| scene(hw + dx / g, hh + dy / g))
        });
        let f = photo.fringes().expect("fringes found");
        for (got, want, name) in [(f.red, 0.0012, "red"), (f.blue, -0.0007, "blue")] {
            for rho in [0.3f32, 0.6, 0.9] {
                let k = Fringes::at(got, rho);
                assert!(
                    (k - want).abs() < 0.0002,
                    "{name} at {rho}: {k} for {want} ({got:?})"
                );
            }
        }
    }

    /// Pictures with nothing in them to measure a lens by: grain alone,
    /// a picture clipped all over, black, one too small to tile, and one
    /// whose every edge points at the middle (which no scale can move).
    /// None of them is to be given fringes, nor to stop a development.
    #[test]
    fn the_fringe_measure_finds_nothing_where_there_is_nothing() {
        let mut seed = 99u32;
        let mut grain = move || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 8) as f32 / (1u32 << 24) as f32
        };
        let noise: Vec<[f32; 3]> = (0..512 * 384)
            .map(|_| [grain(), grain(), grain()])
            .collect();
        let photos = [
            (
                "grain",
                clipped_photo(512, 384, [1.0; 3], |y, x| noise[y * 512 + x]),
            ),
            (
                "clipped",
                clipped_photo(512, 384, [1.0; 3], |_, _| [3.0; 3]),
            ),
            ("black", clipped_photo(512, 384, [1.0; 3], |_, _| [0.0; 3])),
            // Cells whose colours are unrelated channel to channel: red's
            // edges are not green's, and read as if they were, they make
            // fringes of nearly three pixels out of none.
            ("colours", {
                let mut seed = 5u32;
                let mut next = move || {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    (seed >> 8) as f32 / (1u32 << 24) as f32
                };
                let cells: Vec<[f32; 3]> = (0..2000)
                    .map(|_| {
                        [
                            0.05 + 0.6 * next(),
                            0.05 + 0.6 * next(),
                            0.05 + 0.6 * next(),
                        ]
                    })
                    .collect();
                clipped_photo(1024, 680, [1.0; 3], move |y, x| {
                    cells[(y / 20) * 52 + x / 20]
                })
            }),
            ("tiny", fringed_photo(40, 30, 0.003, -0.003)),
            ("spokes", {
                // Light and dark wedges round the middle: every edge runs
                // along a line from it, the one way a scale shows nothing.
                let (w, h) = (512usize, 384usize);
                clipped_photo(w, h, [1.0; 3], move |y, x| {
                    let a = (y as f32 - h as f32 / 2.0).atan2(x as f32 - w as f32 / 2.0);
                    [if (a * 12.0).sin() > 0.0 { 0.6 } else { 0.1 }; 3]
                })
            }),
        ];
        for (name, photo) in &photos {
            assert_eq!(photo.fringes(), None, "{name}: nothing to measure");
            let s = RawDevelop {
                fringe: true,
                ..Default::default()
            };
            assert_eq!(
                photo.develop(&s).rgba8,
                photo.develop(&RawDevelop::default()).rgba8,
                "{name}: develops as without"
            );
            let _ = photo.develop_square(&s, 0.95, 0.95, 32);
        }
    }

    #[test]
    fn a_lens_without_fringes_is_left_alone() {
        let photo = fringed_photo(1024, 680, 0.0, 0.0);
        assert_eq!(photo.fringes(), None);
        let s = RawDevelop {
            fringe: true,
            ..Default::default()
        };
        assert_eq!(
            photo.develop(&s).rgba8,
            photo.develop(&RawDevelop::default()).rgba8
        );
        // Nor anything measured from a picture with no edges.
        let flat = fringed_photo(64, 48, 0.002, 0.002);
        assert_eq!(flat.fringes(), None);
    }

    #[test]
    fn a_dng_written_here_is_read_as_the_camera_wrote_it() {
        let photo = grey_card([0.5, 1.0, 0.7]);
        assert_eq!(photo.size(), (32, 16));
        assert_eq!(
            photo.as_shot.map(|v| (v * 100.0).round()),
            [200.0, 100.0, 143.0]
        );
        let img = photo.develop(&RawDevelop::default());
        let [r, g, b] = px(&img, 8, 8);
        assert!(
            r.abs_diff(g) <= 2 && g.abs_diff(b) <= 2,
            "the camera's balance makes grey grey: {r} {g} {b}"
        );
    }

    #[test]
    fn the_preview_is_the_develop_smaller() {
        let photo = grey_card([0.5, 1.0, 0.7]);
        let s = RawDevelop {
            exposure: -1.0,
            contrast: 30.0,
            ..Default::default()
        };
        let full = photo.develop(&s);
        let small = photo.preview(16).develop(&photo, &s);
        assert_eq!((small.width, small.height), (16, 8));
        for (fx, sx) in [(4, 2), (28, 14)] {
            let (a, b) = (px(&full, fx, 8), px(&small, sx, 4));
            assert!(
                a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= 3),
                "{a:?} against {b:?}"
            );
        }
    }

    /// A sensor with no colour filter, a monochrome camera's, reads every
    /// site as one colour; the window's picture is grey, as what is placed
    /// is, not that one colour alone.
    #[test]
    fn a_monochrome_sensor_previews_grey() {
        let mut photo = grey_card([1.0, 1.0, 1.0]);
        photo.tile = [0; TILE * TILE];
        let preview = photo.preview(16);
        assert!(!preview.cam.is_empty());
        for [r, g, b] in &preview.cam {
            assert!(*r > 0.0 && r == g && g == b, "{r} {g} {b}");
        }
    }

    #[test]
    fn as_shot_comes_back_as_its_temperature() {
        // Whatever temperature the gains are made for, reading the gains
        // back gives that temperature.
        let photo = grey_card([0.5, 1.0, 0.7]);
        for k in [2850.0, 4000.0, 5500.0, 7500.0, 12000.0] {
            let [kk, t] = photo.white_of(photo.gains_for(k, 0.0));
            assert!(
                (kk - k).abs() / k < 0.02 && t.abs() < 1.0,
                "{k} came back as {kk} {t}"
            );
        }
        let [_, t] = photo.white_of(photo.gains_for(5000.0, 40.0));
        assert!((t - 40.0).abs() < 1.0, "and the tint: {t}");
    }

    #[test]
    fn a_warmer_temperature_is_a_warmer_picture() {
        let photo = grey_card([0.5, 1.0, 0.7]);
        let [k, t] = photo.as_shot_white();
        let warm = photo.develop(&RawDevelop {
            white: Some([k * 1.5, t]),
            ..Default::default()
        });
        let cool = photo.develop(&RawDevelop {
            white: Some([k / 1.5, t]),
            ..Default::default()
        });
        let (w, c) = (px(&warm, 8, 8), px(&cool, 8, 8));
        assert!(
            w[0] > w[2] + 10 && c[2] > c[0] + 10,
            "warm {w:?}, cool {c:?}"
        );
    }

    /// A grey is read as the picture shows it, through a DNG's own map for
    /// each colour: read before the map, a grey card near the edge of a
    /// drone's photograph turned the picture pink.
    #[test]
    fn picking_grey_reads_past_a_colour_gain_map() {
        let photo = grey_card([0.8, 1.0, 0.6]);
        let mapped = with_list3(
            &photo,
            vec![Op::Gain(GainMap {
                top: 0,
                left: 0,
                bottom: photo.height,
                right: photo.width,
                plane: 0,
                planes: 1,
                row_pitch: 1,
                col_pitch: 1,
                points_v: 1,
                points_h: 1,
                spacing_v: 1.0,
                spacing_h: 1.0,
                origin_v: 0.0,
                origin_h: 0.0,
                map_planes: 1,
                gains: vec![1.6],
            })],
        );
        let preview = mapped.preview(16);
        let on = RawDevelop::default();
        let white = mapped.white_at(&preview, Some(&on), 3, 4).unwrap();
        let [r, g, b] = px(
            &mapped.develop(&RawDevelop {
                white: Some(white),
                ..Default::default()
            }),
            8,
            8,
        );
        assert!(
            r.abs_diff(g) <= 3 && g.abs_diff(b) <= 3,
            "{white:?} gives {r} {g} {b}"
        );
        // Shown without the lens's corrections, it is read without them.
        let off = RawDevelop {
            uncorrected: true,
            ..Default::default()
        };
        let plain = mapped.white_at(&preview, Some(&off), 3, 4);
        assert_eq!(plain, photo.white_at(&preview, None, 3, 4));
        assert_ne!(plain.unwrap(), white);
    }

    #[test]
    fn picking_grey_makes_it_grey() {
        let photo = grey_card([0.8, 1.0, 0.6]);
        // Start from a cast, then pick the mid grey.
        let preview = photo.preview(16);
        let white = photo.white_at(&preview, None, 3, 4).unwrap();
        let img = photo.develop(&RawDevelop {
            white: Some(white),
            ..Default::default()
        });
        let [r, g, b] = px(&img, 8, 8);
        assert!(
            r.abs_diff(g) <= 3 && g.abs_diff(b) <= 3,
            "{white:?} gives {r} {g} {b}"
        );
    }

    #[test]
    fn exposure_is_in_stops() {
        let photo = grey_card([1.0, 1.0, 1.0]);
        let at = |ev: f32| {
            let img = photo.develop(&RawDevelop {
                exposure: ev,
                ..Default::default()
            });
            chitrakar_color::srgb_to_linear(px(&img, 8, 8)[1] as f32 / 255.0)
        };
        let (base, down) = (at(0.0), at(-1.0));
        assert!(
            (base / down - 2.0).abs() < 0.1,
            "a stop down is half the light: {base} {down}"
        );
    }

    #[test]
    fn highlights_pulled_down_bring_back_what_was_past_white() {
        // The light grey is pushed past white by a stop and a half; pulled
        // highlights put it back under, still lighter than the mid grey.
        let photo = grey_card([1.0, 1.0, 1.0]);
        let over = RawDevelop {
            exposure: 1.5,
            ..Default::default()
        };
        let clipped = photo.develop(&over);
        assert_eq!(px(&clipped, 24, 8), [255; 3]);
        let back = photo.develop(&RawDevelop {
            highlights: -100.0,
            ..over
        });
        let (light, mid) = (px(&back, 24, 8)[1], px(&back, 8, 8)[1]);
        assert!(light < 250 && light > mid, "light {light}, mid {mid}");
    }

    #[test]
    fn whites_pulled_down_never_draw_brighter_light_darker() {
        let packed = sample::packed(300, 8, 4095, [1.0; 3], |x, _| [x as f32 / 299.0; 3]);
        let photo = crate::raw::unpack(&packed).unwrap();
        for whites in [-100.0, -75.0, -50.0, 100.0] {
            for exposure in [0.0, 1.0, 3.0] {
                let img = photo.develop(&RawDevelop {
                    curve: true,
                    exposure,
                    whites,
                    ..Default::default()
                });
                for x in 4..295 {
                    let (a, b) = (luma(&img, x, 4), luma(&img, x + 1, 4));
                    assert!(b >= a - 1.01, "{whites} at {exposure}: {a} then {b} at {x}");
                }
            }
        }
    }

    #[test]
    fn a_lossy_dng_s_square_law_is_undone_on_the_sensor_s_values() {
        let packed = sample::packed(8, 8, 4095, [1.0; 3], |_, _| [0.5; 3]);
        let mut photo = crate::raw::unpack(&packed).unwrap();
        let before = photo.data[0] as f32 / WHITE;
        let map = [Op::Tones(crate::opcodes::ToneMap {
            top: 0,
            left: 4,
            bottom: 8,
            right: 8,
            plane: 0,
            planes: 1,
            row_pitch: 1,
            col_pitch: 1,
            tones: crate::opcodes::Tones::Polynomial(vec![0.0, 0.0, 1.0]),
        })];
        let frame = Frame {
            left: 0,
            top: 0,
            width: 8,
            height: 8,
        };
        mosaic_gains(&mut photo, &map, &frame);
        assert!((photo.data[3] as f32 / WHITE - before).abs() < 1e-3);
        assert!((photo.data[4] as f32 / WHITE - before * before).abs() < 1e-3);
    }

    #[test]
    fn the_tone_settings_keep_black_black_and_move_the_way_they_say() {
        let photo = grey_card([1.0, 1.0, 1.0]);
        let mid = |s: RawDevelop| px(&photo.develop(&s), 8, 8)[1];
        let base = mid(RawDevelop::default());
        assert!(
            mid(RawDevelop {
                shadows: 100.0,
                ..Default::default()
            }) > base
        );
        assert!(
            mid(RawDevelop {
                blacks: -100.0,
                ..Default::default()
            }) < base
        );
        assert!(
            mid(RawDevelop {
                whites: 100.0,
                ..Default::default()
            }) > base
        );
        // A shadow and a highlight either side of middle grey.
        let dng = sample::packed(32, 16, 4095, [1.0; 3], |x, _| {
            if x < 16 {
                [0.06; 3]
            } else {
                [0.6; 3]
            }
        });
        let two = crate::raw::unpack(&dng).unwrap();
        let flat = RawDevelop {
            contrast: -100.0,
            ..Default::default()
        };
        let punchy = RawDevelop {
            contrast: 100.0,
            ..Default::default()
        };
        let spread = |s: RawDevelop| {
            let img = two.develop(&s);
            px(&img, 24, 8)[1] as i32 - px(&img, 8, 8)[1] as i32
        };
        assert!(
            spread(punchy) > spread(flat),
            "contrast spreads the two greys apart"
        );
    }

    #[test]
    fn saturation_to_nothing_is_grey() {
        let dng = sample::packed(16, 16, 4095, [1.0; 3], |_, _| [0.4, 0.2, 0.1]);
        let photo = crate::raw::unpack(&dng).unwrap();
        let img = photo.develop(&RawDevelop {
            saturation: -100.0,
            ..Default::default()
        });
        let [r, g, b] = px(&img, 8, 8);
        assert!(r.abs_diff(g) <= 1 && g.abs_diff(b) <= 1, "{r} {g} {b}");
    }

    #[test]
    fn auto_brings_a_dark_picture_up_and_a_bright_one_down() {
        // Most of the frame in deep shadow, a little light: Auto opens it up.
        let dark = sample::packed(32, 32, 4095, [1.0; 3], |x, y| {
            if x < 6 && y < 6 {
                [0.9; 3]
            } else {
                [0.002; 3]
            }
        });
        let photo = crate::raw::unpack(&dark).unwrap();
        let s = auto_tone(&photo, &photo.preview(16), &RawDevelop::default());
        assert!(s.exposure > 0.5 && s.shadows > 0.0, "{s:?}");
        assert!(
            s.highlights < 0.0,
            "and pulls the light it pushed past white back: {s:?}"
        );
        // All bright: brought down.
        let bright = sample::packed(32, 32, 4095, [1.0; 3], |_, _| [0.9; 3]);
        let photo = crate::raw::unpack(&bright).unwrap();
        let s = auto_tone(
            &photo,
            &photo.preview(16),
            &RawDevelop {
                white: Some([5000.0, 3.0]),
                saturation: 20.0,
                ..Default::default()
            },
        );
        assert!(s.exposure < -0.5, "{s:?}");
        assert_eq!(
            (s.white, s.saturation),
            (Some([5000.0, 3.0]), 20.0),
            "colour is kept"
        );
    }

    /// A grey of `level` with noise of `spread` levels, and a hard edge
    /// down the middle of it.
    fn noisy(level: u8, spread: u8) -> Vec<u8> {
        let mut seed = 7u32;
        let mut out = Vec::new();
        for _y in 0..40 {
            for x in 0..40 {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                let jitter = (seed >> 16) as i32 % (spread as i32 * 2 + 1) - spread as i32;
                let base = if x < 20 {
                    level as i32
                } else {
                    level as i32 + 80
                };
                let v = (base + jitter).clamp(0, 255) as u8;
                // Colour noise too: the channels jitter apart.
                out.extend_from_slice(&[v, (base - jitter / 2).clamp(0, 255) as u8, v, 255]);
            }
        }
        out
    }

    fn spread_of(px: &[u8], x0: usize, x1: usize) -> f32 {
        let vals: Vec<f32> = (5..35)
            .flat_map(|y| (x0..x1).map(move |x| (y, x)))
            .map(|(y, x)| px[(y * 40 + x) * 4 + 1] as f32)
            .collect();
        let mean = vals.iter().sum::<f32>() / vals.len() as f32;
        (vals.iter().map(|v| (v - mean) * (v - mean)).sum::<f32>() / vals.len() as f32).sqrt()
    }

    #[test]
    fn noise_reduction_smooths_grain_and_keeps_the_edge() {
        let px = noisy(80, 12);
        let smooth = detail(&px, 40, 40, 0.0, 80.0, 80.0, 0.0).unwrap();
        assert!(
            spread_of(&smooth, 3, 16) < spread_of(&px, 3, 16) * 0.6,
            "grain smoothed"
        );
        // Across the edge it is still an edge: the two sides as far apart.
        let side = |p: &[u8], x: usize| {
            (5..35).map(|y| p[(y * 40 + x) * 4 + 1] as f32).sum::<f32>() / 30.0
        };
        assert!(
            side(&smooth, 22) - side(&smooth, 17) > 70.0,
            "the edge kept"
        );
        assert!(
            detail(&px, 40, 40, 0.0, 0.0, 0.0, 0.0).is_none(),
            "nothing asked, nothing done"
        );
    }

    #[test]
    fn colour_noise_is_smoothed_on_its_own_and_not_across_an_edge() {
        // A flat grey with blotches of colour, as a raw file's shadows
        // have, beside a red and green meeting at an edge.
        let (w, h) = (60usize, 40usize);
        let mut seed = 7u32;
        let mut next = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5
        };
        let mut px = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let p = if x < 30 {
                    let (a, b) = (next() * 40.0, next() * 40.0);
                    [120.0 + a, 120.0 - 0.5 * (a + b), 120.0 + b]
                } else if x < 45 {
                    [200.0, 40.0, 40.0]
                } else {
                    [40.0, 160.0, 40.0]
                };
                px[(y * w + x) * 4..][..4].copy_from_slice(&[
                    p[0].round() as u8,
                    p[1].round() as u8,
                    p[2].round() as u8,
                    255,
                ]);
            }
        }
        // How much the grey's colour wanders, and its brightness.
        let wander = |p: &[u8]| {
            let (mut c, mut l, mut n) = (0f32, Vec::new(), 0f32);
            for y in 8..h - 8 {
                for x in 8..22 {
                    let q = &p[(y * w + x) * 4..];
                    let (r, g, b) = (q[0] as f32, q[1] as f32, q[2] as f32);
                    c += (r - g).abs() + (b - g).abs();
                    l.push(0.299 * r + 0.587 * g + 0.114 * b);
                    n += 1.0;
                }
            }
            let m = l.iter().sum::<f32>() / n;
            (
                c / n,
                (l.iter().map(|v| (v - m) * (v - m)).sum::<f32>() / n).sqrt(),
            )
        };
        let (colour0, _) = wander(&px);
        let coloured = detail(&px, w, h, 0.0, 0.0, 60.0, 0.0).unwrap();
        let (colour1, _) = wander(&coloured);
        assert!(
            colour1 < colour0 * 0.5,
            "Color smooths the blotches: {colour0} to {colour1}"
        );
        let lumed = detail(&px, w, h, 0.0, 60.0, 0.0, 0.0).unwrap();
        let (colour2, _) = wander(&lumed);
        assert!(
            colour2 > colour0 * 0.8,
            "Luminance leaves the colour: {colour0} to {colour2}"
        );
        // At the full slider the red stays red two pixels from the green.
        let full = detail(&px, w, h, 0.0, 0.0, 100.0, 0.0).unwrap();
        for y in [10, 20, 30] {
            let q = &full[(y * w + 43) * 4..];
            assert!(
                q[0] as i32 - q[1] as i32 > 130,
                "the red keeps its colour beside the green: {:?}",
                &q[..3]
            );
        }
    }

    #[test]
    fn sharpening_steepens_an_edge_and_leaves_flat_alone() {
        let mut px = Vec::new();
        for _y in 0..40 {
            for x in 0..40 {
                let v = if x < 20 { 80 } else { 160 };
                px.extend_from_slice(&[v, v, v, 255]);
            }
        }
        let sharp = detail(&px, 40, 40, 100.0, 0.0, 0.0, 0.0).unwrap();
        let at = |x: usize| sharp[(20 * 40 + x) * 4 + 1];
        assert!(
            at(19) < 80 && at(20) > 160,
            "an overshoot either side of the edge: {} {}",
            at(19),
            at(20)
        );
        assert_eq!((at(5), at(35)), (80, 160), "flat ground untouched");
        // Grey stays grey: only the brightness is sharpened.
        let p = &sharp[(20 * 40 + 20) * 4..(20 * 40 + 20) * 4 + 3];
        assert!(
            p[0].abs_diff(p[1]) <= 1 && p[1].abs_diff(p[2]) <= 1,
            "{p:?}"
        );
    }

    /// Masking keeps sharpening to edges: grain on a flat ground — a few
    /// levels from pixel to pixel — is sharpened with none, and an edge
    /// across it is sharpened as it was.
    #[test]
    fn masking_sharpens_the_edge_and_not_the_grain() {
        let (w, h) = (60usize, 40usize);
        let mut px = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                // A ground of 100 with a speck of grain, a step to 200.
                let grain = if (x * 7 + y * 13) % 5 == 0 { 4 } else { 0 };
                let v = if x < 30 { 100 + grain } else { 200 };
                let o = (y * w + x) * 4;
                px[o..o + 4].copy_from_slice(&[v as u8, v as u8, v as u8, 255]);
            }
        }
        let rough = |p: &[u8]| {
            let mut sum = 0i32;
            for y in 2..h - 2 {
                for x in 2..26 {
                    let (a, b) = (p[(y * w + x) * 4] as i32, p[(y * w + x + 1) * 4] as i32);
                    sum += (a - b).abs();
                }
            }
            sum
        };
        let plain = rough(&px);
        let sharp = detail(&px, w, h, 150.0, 0.0, 0.0, 0.0).unwrap();
        let masked = detail(&px, w, h, 150.0, 0.0, 0.0, 60.0).unwrap();
        assert!(
            rough(&sharp) > plain * 2,
            "unmasked, the grain is sharpened"
        );
        assert!(
            rough(&masked) < plain + plain / 4,
            "masked, it is left near as it was ({plain} -> {})",
            rough(&masked)
        );
        // The edge, at the step, is sharpened the same either way.
        let at = |p: &[u8], x: usize| p[(20 * w + x) * 4];
        assert_eq!(at(&masked, 29), at(&sharp, 29));
        assert_eq!(at(&masked, 30), at(&sharp, 30));
        assert!(at(&sharp, 30) > 200, "and the edge is sharpened");
    }

    #[test]
    fn detail_in_bands_is_detail_all_at_once() {
        // Taller than a band: the seams must not show.
        let (w, h) = (24usize, 400usize);
        let mut seed = 3u32;
        let px: Vec<u8> = (0..w * h * 4)
            .map(|i| {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                if i % 4 == 3 {
                    255
                } else {
                    (seed >> 24) as u8
                }
            })
            .collect();
        let whole = detail(&px, w, h, 80.0, 60.0, 60.0, 0.0).unwrap();
        // Rows either side of the first seam, worked out on their own.
        let piece = &px[(200 * w * 4)..(320 * w * 4)];
        let part = detail(piece, w, 120, 80.0, 60.0, 60.0, 0.0).unwrap();
        for y in 42..78 {
            for x in 0..w * 4 {
                assert_eq!(
                    whole[(200 + y) * w * 4 + x],
                    part[y * w * 4 + x],
                    "row {}",
                    200 + y
                );
            }
        }
    }

    #[test]
    fn a_square_at_its_own_size_is_the_develop_there() {
        let photo = grey_card([0.8, 1.0, 0.6]);
        let s = RawDevelop {
            exposure: 0.5,
            ..Default::default()
        };
        let full = photo.develop(&s);
        let sq = photo.develop_square(&s, 0.75, 0.5, 8);
        assert_eq!((sq.width, sq.height), (8, 8));
        // Centred on (24, 8): its top left is (20, 4).
        for (x, y) in [(0, 0), (7, 7), (3, 4)] {
            let a = &full.rgba8[(((4 + y) * 32 + 20 + x) * 4) as usize..][..4];
            let b = &sq.rgba8[((y * 8 + x) * 4) as usize..][..4];
            assert_eq!(a, b, "at {x},{y}");
        }
        // Held inside the picture at the corner.
        let corner = photo.develop_square(&s, 1.0, 1.0, 8);
        assert_eq!((corner.width, corner.height), (8, 8));
    }

    /// Clarity and Dehaze are worked out on a small copy and laid on the
    /// photograph at any size, so the square at its own size is the
    /// development there with them as without, and the preview is the
    /// same picture smaller.
    #[test]
    fn presence_is_the_same_in_the_square_the_develop_and_the_preview() {
        // Grey steps with a fine check on them, and a bright band of
        // "sky" for the air to be read off.
        let dng = sample::packed(96, 64, 4095, [1.0; 3], |x, y| {
            if y < 8 {
                return [0.7, 0.72, 0.75];
            }
            let base = 0.06 + 0.04 * (x / 24) as f32;
            let tex = if (x / 2 + y / 2) % 2 == 0 { 1.2 } else { 0.85 };
            [base * tex, base * tex * 0.9, base * tex * 0.8]
        });
        let photo = crate::raw::unpack(&dng).unwrap();
        let plain = RawDevelop::default();
        let s = RawDevelop {
            clarity: 80.0,
            dehaze: 60.0,
            ..Default::default()
        };
        let (before, full) = (photo.develop(&plain), photo.develop(&s));
        assert_ne!(before.rgba8, full.rgba8, "presence changed nothing");
        let sq = photo.develop_square(&s, 0.5, 0.6, 16);
        // Centred on (48, 38): its top left is (40, 30).
        for (x, y) in [(0, 0), (15, 15), (7, 9)] {
            let a = &full.rgba8[(((30 + y) * 96 + 40 + x) * 4) as usize..][..4];
            let b = &sq.rgba8[((y * 16 + x) * 4) as usize..][..4];
            assert_eq!(a, b, "at {x},{y}");
        }
        // The preview, made two to one, is the development averaged —
        // near enough, since it is worked out on its own blocks.
        let preview = photo.preview(48).develop(&photo, &s);
        let (pw, ph) = (preview.width as usize, preview.height as usize);
        assert_eq!((pw, ph), (48, 32));
        let mean =
            |img: &[u8]| img.chunks(4).map(|p| p[1] as f32).sum::<f32>() / (img.len() / 4) as f32;
        let full_mean = mean(&full.rgba8);
        let preview_mean = mean(&preview.rgba8);
        assert!(
            (full_mean - preview_mean).abs() < 6.0,
            "{full_mean} against {preview_mean}"
        );
        // And the dehazed picture is deeper than the plain one where it
        // is not sky: the veil taken off.
        let lower = |img: &SourceImage| {
            img.rgba8[(16 * 96 * 4)..]
                .chunks(4)
                .map(|p| p[1] as f32)
                .sum::<f32>()
        };
        assert!(lower(&full) < lower(&before));
    }

    /// A ramp from black to well past white across the frame, for the
    /// shoulder and the curves to be read off.
    fn ramp() -> RawPhoto {
        let dng = sample::packed(64, 8, 4095, [1.0; 3], |x, _| [x as f32 / 64.0 * 0.9; 3]);
        crate::raw::unpack(&dng).unwrap()
    }

    #[test]
    fn a_stop_more_does_not_take_the_bright_tones_to_white() {
        let photo = ramp();
        let at = |s: &RawDevelop| {
            let img = photo.develop(s);
            (0..64)
                .map(|x| img.rgba8[(4 * 64 + x) * 4 + 1])
                .collect::<Vec<u8>>()
        };
        let plain = at(&RawDevelop {
            curve: true,
            ..Default::default()
        });
        let up = at(&RawDevelop {
            curve: true,
            exposure: 1.0,
            ..Default::default()
        });
        // A stop up is brighter all along the ramp...
        assert!(
            plain.iter().zip(&up).skip(4).all(|(a, b)| b >= a),
            "{plain:?}\n{up:?}"
        );
        // ...but nothing that was not already bright reaches white: the
        // tones are drawn together under it rather than cut off.
        let white = |r: &[u8]| r.iter().filter(|v| **v >= 254).count();
        for (a, b) in plain.iter().zip(&up) {
            assert!(
                *a >= 220 || *b < 254,
                "{a} went to white at +1\n{plain:?}\n{up:?}"
            );
        }
        // A development without the base curve, made before there was a
        // shoulder, is as it was: it clips.
        let old = at(&RawDevelop {
            exposure: 1.0,
            ..Default::default()
        });
        assert!(white(&old) > white(&up));
    }

    #[test]
    fn the_drawn_curves_move_the_tones_and_the_channels() {
        let photo = ramp();
        let row = |s: &RawDevelop| {
            let img = photo.develop(s);
            img.rgba8[(4 * 64) * 4..(5 * 64) * 4].to_vec()
        };
        let base = RawDevelop {
            curve: true,
            ..Default::default()
        };
        let plain = row(&base);
        // The middle raised: brighter in the middle, the ends held.
        let lifted = row(&RawDevelop {
            tone_curve: vec![[0.0, 0.0], [0.5, 0.7], [1.0, 1.0]],
            ..base.clone()
        });
        let g = |r: &[u8], x: usize| r[x * 4 + 1] as i32;
        let mid = (0..64).find(|x| g(&plain, *x) >= 110).unwrap();
        assert!(
            g(&lifted, mid) > g(&plain, mid) + 20,
            "{} → {}",
            g(&plain, mid),
            g(&lifted, mid)
        );
        assert!((g(&lifted, 0) - g(&plain, 0)).abs() <= 2);
        // A straight curve is no curve at all.
        assert_eq!(
            row(&RawDevelop {
                tone_curve: vec![[0.0, 0.0], [1.0, 1.0]],
                ..base.clone()
            }),
            plain
        );
        // The red channel raised in the middle: warmer there, green and
        // blue untouched.
        let warm = row(&RawDevelop {
            red_curve: vec![[0.0, 0.0], [0.5, 0.65], [1.0, 1.0]],
            ..base.clone()
        });
        assert!(warm[mid * 4] as i32 > plain[mid * 4] as i32 + 15);
        assert!((warm[mid * 4 + 1] as i32 - plain[mid * 4 + 1] as i32).abs() <= 1);
        assert!((warm[mid * 4 + 2] as i32 - plain[mid * 4 + 2] as i32).abs() <= 1);
        // And the preview agrees with the development.
        let pv = photo.preview(32).develop(
            &photo,
            &RawDevelop {
                red_curve: vec![[0.0, 0.0], [0.5, 0.65], [1.0, 1.0]],
                ..base.clone()
            },
        );
        let pv_plain = photo.preview(32).develop(&photo, &base);
        let k = (mid / 2) * 4 + 2 * pv.width as usize * 4;
        assert!(pv.rgba8[k] > pv_plain.rgba8[k] + 10);
    }

    #[test]
    fn the_colour_mixer_moves_one_band_and_leaves_grey_alone() {
        let (red, blue, grey) = ([0.5, 0.04, 0.04], [0.04, 0.08, 0.5], [0.2, 0.2, 0.2]);
        let mut m = [[0.0f32; 3]; 8];
        // Blue's luminance down, as for a deeper sky.
        m[5][2] = -1.0;
        let out = mix(blue, &m);
        assert!(super::luma(out) < super::luma(blue) * 0.6, "{out:?}");
        assert_eq!(mix(red, &m), red, "red is not in the blue band");
        assert_eq!(mix(grey, &m), grey, "grey is in no band");
        // Red's saturation all the way down: a grey, as bright as the red
        // looked rather than as bright as its brightest channel.
        let mut m = [[0.0f32; 3]; 8];
        m[0][1] = -1.0;
        let out = mix(red, &m);
        assert!(
            (out[0] - out[1]).abs() < 1e-4 && (out[1] - out[2]).abs() < 1e-4,
            "{out:?}"
        );
        let seen = |c: [f32; 3]| 0.2126 * c[0].sqrt() + 0.7152 * c[1].sqrt() + 0.0722 * c[2].sqrt();
        assert!(
            (seen(out) - seen(red)).abs() < 0.01,
            "{} against {}",
            seen(out),
            seen(red)
        );
        // Green's hue turned up: towards aqua, so blue rises against red.
        let green = [0.05, 0.5, 0.06];
        let mut m = [[0.0f32; 3]; 8];
        m[3][0] = 1.0;
        let out = mix(green, &m);
        assert!(out[2] > green[2] * 2.0 && out[1] > out[2], "{out:?}");
        // A hue between two bands takes from both: orange-red moves with
        // red's saturation by half or so.
        let between = [0.5, 0.15, 0.04];
        let mut m = [[0.0f32; 3]; 8];
        m[0][1] = -1.0;
        let out = mix(between, &m);
        let chroma = |c: [f32; 3]| c[0].sqrt() - c[2].sqrt();
        assert!(chroma(out) < chroma(between) * 0.8 && chroma(out) > chroma(between) * 0.2);
        // And untouched settings, through the whole development, change
        // nothing.
        let photo = grey_card([0.8, 1.0, 0.6]);
        let base = RawDevelop {
            curve: true,
            ..Default::default()
        };
        let mut mixed = base.clone();
        mixed.mixer[5][2] = -100.0;
        assert_eq!(
            photo.develop(&base).rgba8,
            photo.develop(&mixed).rgba8,
            "a grey card has nothing in the blue band"
        );
    }

    #[test]
    fn colour_grading_tints_each_zone_and_keeps_its_brightness() {
        let teal_orange = chitrakar_doc::Grading {
            shadows: [190.0, 80.0, 0.0],
            highlights: [35.0, 80.0, 0.0],
            ..Default::default()
        };
        let g = Grade::new(&teal_orange);
        let seen = |c: [f32; 3]| 0.2126 * c[0].sqrt() + 0.7152 * c[1].sqrt() + 0.0722 * c[2].sqrt();
        let dark = g.apply([0.03; 3]);
        let light = g.apply([0.6; 3]);
        // Shadows go teal (blue and green over red), highlights orange.
        assert!(dark[2] > dark[0] && dark[1] > dark[0], "{dark:?}");
        assert!(light[0] > light[2] * 1.1, "{light:?}");
        // A tint is not a brightness: each grey comes out as bright as it
        // went in, near enough.
        assert!((seen(dark) - seen([0.03; 3])).abs() < 0.01);
        assert!((seen(light) - seen([0.6; 3])).abs() < 0.01);
        // Pure black and pure white are left as they are.
        assert_eq!(g.apply([0.0; 3]), [0.0; 3]);
        let white = g.apply([1.0; 3]);
        assert!(white.iter().all(|v| (v - 1.0).abs() < 1e-3), "{white:?}");
        // Balance towards the shadows grades more of the range as
        // highlights: a middle grey turns warmer.
        let mid = |balance| {
            let c = Grade::new(&chitrakar_doc::Grading {
                balance,
                ..teal_orange
            })
            .apply([0.18; 3]);
            c[0] - c[2]
        };
        assert!(mid(80.0) > mid(0.0) && mid(0.0) > mid(-80.0));
        // Luminance on the shadows lifts them, not the highlights.
        let lifted = Grade::new(&chitrakar_doc::Grading {
            shadows: [0.0, 0.0, 100.0],
            ..Default::default()
        });
        assert!(seen(lifted.apply([0.03; 3])) > seen([0.03; 3]) * 1.15);
        assert!((seen(lifted.apply([0.8; 3])) - seen([0.8; 3])).abs() < 0.02);
        // Untouched, the development is as it was.
        let photo = grey_card([0.8, 1.0, 0.6]);
        let base = RawDevelop {
            curve: true,
            ..Default::default()
        };
        let mut moved = base.clone();
        moved.grading.balance = 60.0;
        assert_eq!(
            photo.develop(&base).rgba8,
            photo.develop(&moved).rgba8,
            "balance alone grades nothing"
        );
    }

    #[test]
    fn nonsense_settings_are_held_to_what_they_can_be() {
        let photo = grey_card([1.0, 1.0, 1.0]);
        let s = RawDevelop {
            white: Some([f32::NAN, 1e9]),
            exposure: 1e9,
            contrast: f32::INFINITY,
            ..Default::default()
        };
        let img = photo.develop(&s);
        assert_eq!((img.width, img.height), (32, 16));
    }
}
