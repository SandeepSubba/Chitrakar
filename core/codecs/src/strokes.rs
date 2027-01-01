//! A brush stroke's shape as outlines, for an exporter that can fill a
//! path: exactly what the renderer covers, so a stroke leaves a file as
//! the curve it is rather than as a picture of it at one resolution.
//!
//! The renderer covers, for each segment between two points, every point
//! whose distance to the segment is within the radius there — the radius
//! running straight from one end's to the other's along the segment, and
//! held at an end's past it — and a whole dab at either end of the stroke
//! that is wider than the point next to it (`stroke_caps`). That is a band whose sides run straight from
//! one end's radius to the other's, with a half disc on each end, and
//! nothing else: a closed shape that a path says exactly. A stroke is the
//! union of its segments' shapes, which is one path of them all, wound
//! the same way, under the nonzero rule.
//!
//! Only a hard stroke has an edge a path can say — a soft one fades over
//! its radius — and only paint has one: an eraser takes paint off, and a
//! stroke laid inside a region is cut by it. A layer holding any of those
//! is left to go as pixels.

use chitrakar_doc::{PaintStroke, Stroke, StrokeAlign, VectorShape};

/// One piece of an outline, from wherever the one before it ended.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Piece {
    Line([f32; 2]),
    Cubic([f32; 2], [f32; 2], [f32; 2]),
}

/// A closed outline: where it starts, and the pieces back round to there.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Outline {
    pub start: [f32; 2],
    pub pieces: Vec<Piece>,
}

/// Whether every stroke of a layer has an edge a path can say exactly.
pub(crate) fn sayable(strokes: &[PaintStroke]) -> bool {
    !strokes.is_empty()
        && strokes
            .iter()
            .all(|s| s.softness <= 0.0 && s.laid() >= 1.0 && !s.erase && s.clip.is_none())
}

/// A quarter turn of a circle as a cubic, the handles this far along
/// each tangent for a radius of one. Off the true circle by less than
/// three ten-thousandths of the radius at its worst.
const QUARTER: f32 = 0.552_284_8;

/// The outlines one stroke covers, one per segment (or a single disc for
/// a stroke of one point), all wound the same way round.
pub(crate) fn outlines(stroke: &PaintStroke) -> Vec<Outline> {
    let n = stroke.points.len();
    let mut out = Vec::new();
    // One point is a single dab, which is the segment from it to itself.
    for i in 0..n.saturating_sub(1).max(1) {
        if n == 0 {
            break;
        }
        let j = (i + 1).min(n - 1);
        let (a, b) = (stroke.points[i], stroke.points[j]);
        let (ra, rb) = (stroke.radius(i).max(0.0), stroke.radius(j).max(0.0));
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let len = (dx * dx + dy * dy).sqrt();
        if len <= 1e-6 {
            // No length: a disc of the first end's radius, as the renderer
            // measures every point from `a` with `a`'s radius.
            if ra > 0.0 {
                out.push(disc(a, ra));
            }
            continue;
        }
        if ra <= 0.0 && rb <= 0.0 {
            continue;
        }
        let u = [dx / len, dy / len];
        let nrm = [-u[1], u[0]];
        let at = |c: [f32; 2], r: f32, s: [f32; 2]| [c[0] + s[0] * r, c[1] + s[1] * r];
        let neg = |v: [f32; 2]| [-v[0], -v[1]];
        // Down one side, round the far end, back up the other side, and
        // round the near end: each end's half disc on the side away from
        // the segment, its diameter the band's end.
        let mut pieces = vec![Piece::Line(at(b, rb, nrm))];
        pieces.extend(half_turn(b, rb, nrm, u));
        pieces.push(Piece::Line(at(a, ra, neg(nrm))));
        pieces.extend(half_turn(a, ra, neg(nrm), neg(u)));
        out.push(Outline {
            start: at(a, ra, nrm),
            pieces,
        });
    }
    // The wide end of a stroke pressed down hard is round all the way, as on
    // the page: by its segment alone it was cut straight across.
    for (c, r) in chitrakar_render::stroke_caps(stroke) {
        if r > 0.0 {
            out.push(disc(c, r));
        }
    }
    out
}

/// Half a turn round `c` at radius `r`, from `c + r·from` through
/// `c + r·via` to `c − r·from`, as two quarter-turn cubics. `via` is a
/// quarter turn from `from` the same way round for every caller, which is
/// what keeps every outline wound alike.
fn half_turn(c: [f32; 2], r: f32, from: [f32; 2], via: [f32; 2]) -> Vec<Piece> {
    if r <= 0.0 {
        // A band that ends in a point: its two sides meet there.
        return vec![Piece::Line(c)];
    }
    let p = |v: [f32; 2]| [c[0] + v[0] * r, c[1] + v[1] * r];
    let to = [-from[0], -from[1]];
    let quarter = |s: [f32; 2], e: [f32; 2]| {
        // From `s` to `e`, a quarter turn apart: each handle runs along the
        // tangent, which at `s` points toward `e` and at `e` back to `s`.
        Piece::Cubic(
            p([s[0] + e[0] * QUARTER, s[1] + e[1] * QUARTER]),
            p([e[0] + s[0] * QUARTER, e[1] + s[1] * QUARTER]),
            p(e),
        )
    };
    vec![quarter(from, via), quarter(via, to)]
}

/// A whole circle, wound the way the bands are.
fn disc(c: [f32; 2], r: f32) -> Outline {
    let (up, ahead) = ([0.0, 1.0], [1.0, 0.0]);
    let mut pieces = half_turn(c, r, up, ahead);
    pieces.extend(half_turn(c, r, [0.0, -1.0], [-1.0, 0.0]));
    Outline {
        start: [c[0], c[1] + r],
        pieces,
    }
}

/// The region a shape's stroke covers, as outlines — for a stroke whose
/// width varies along it, which neither SVG nor PDF has a stroke for.
/// The engine states that region as convex pieces whose union it is
/// (`stroke_pieces`): a band between two points whose sides run straight
/// from one half-width to the other — exactly the quadrilateral through
/// its four rim points — a disc at a round end or join, and a polygon at
/// a square end or a carried corner. Each is one outline here, all wound
/// the way a disc is, so that filled together under the nonzero rule they
/// are that union and nothing else.
pub(crate) fn piece_outlines(pieces: &[chitrakar_render::StrokePiece]) -> Vec<Outline> {
    use chitrakar_render::StrokePiece;
    let mut out = Vec::new();
    // Polygons are wound to agree with the discs: a disc's sign, read once.
    let sign = signed_area(&disc([0.0, 0.0], 1.0)).signum();
    let polygon = |mut pts: Vec<[f32; 2]>| -> Option<Outline> {
        let area: f32 = (0..pts.len())
            .map(|i| {
                let (p, q) = (pts[i], pts[(i + 1) % pts.len()]);
                p[0] * q[1] - p[1] * q[0]
            })
            .sum();
        if area.abs() < 1e-9 {
            return None;
        }
        if area.signum() != sign {
            pts.reverse();
        }
        Some(Outline {
            start: pts[0],
            pieces: pts[1..].iter().map(|p| Piece::Line(*p)).collect(),
        })
    };
    for piece in pieces {
        match *piece {
            StrokePiece::Band { a, b, ha, hb } => {
                let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
                let len = (dx * dx + dy * dy).sqrt();
                if len <= 1e-6 || (ha <= 0.0 && hb <= 0.0) {
                    continue;
                }
                let n = [-dy / len, dx / len];
                let (ha, hb) = (ha.max(0.0), hb.max(0.0));
                out.extend(polygon(vec![
                    [a[0] + n[0] * ha, a[1] + n[1] * ha],
                    [b[0] + n[0] * hb, b[1] + n[1] * hb],
                    [b[0] - n[0] * hb, b[1] - n[1] * hb],
                    [a[0] - n[0] * ha, a[1] - n[1] * ha],
                ]));
            }
            StrokePiece::Disc { at, r } => {
                if r > 0.0 {
                    out.push(disc(at, r));
                }
            }
            StrokePiece::Corner(pts, n) => out.extend(polygon(pts[..n].to_vec())),
        }
    }
    out
}

/// What a path's stroke covers when its width varies along it, which is
/// the one stroke an SVG or PDF stroke cannot say: `None` for any other.
/// A rect's or an ellipse's stroke takes no widths (the engine has no
/// anchors on them to vary at), and a path's is stroked down its middle,
/// so a varying one is exactly its pieces.
pub(crate) fn tapered_outlines(
    shape: &chitrakar_doc::VectorShape,
    stroke: &chitrakar_doc::Stroke,
) -> Option<Vec<Outline>> {
    if !matches!(shape, chitrakar_doc::VectorShape::Path { .. })
        || stroke.widths.is_empty()
        || stroke.width <= 0.0
    {
        return None;
    }
    Some(piece_outlines(&chitrakar_render::stroke_pieces(
        shape, stroke,
    )))
}

/// A line painted with a gradient, as the region it covers: no format's own
/// stroke is relied on for one, whose ramp each reader runs over a box of its
/// own idea of. With the shape as a path to cut it by, and which side of the
/// path is kept.
pub(crate) struct Ramped {
    pub path: VectorShape,
    pub outlines: Vec<Outline>,
    pub side: StrokeAlign,
    /// What the ramp runs over.
    pub over: [f32; 4],
}

pub(crate) fn ramped(shape: &VectorShape, stroke: &Stroke) -> Option<Ramped> {
    stroke.ramp()?;
    if !(stroke.width > 0.0 && stroke.width.is_finite()) {
        return None;
    }
    let (x0, y0, x1, y1) = chitrakar_render::stroke_gradient_box(shape, stroke);
    let over = [x0, y0, x1, y1];
    let round = round_path(shape);
    let dashed = stroke.dash.iter().any(|d| *d > 0.0);
    if round.is_some() && dashed {
        // The dashes of a rectangle's band and an ellipse's are where they lie.
        return Some(Ramped {
            outlines: piece_outlines(&chitrakar_render::stroke_pieces(shape, stroke)),
            path: round?,
            side: StrokeAlign::Centre,
            over,
        });
    }
    let side = chitrakar_doc::stroke_align(shape, stroke);
    // An ellipse's band lies between two ellipses, as the engine draws it,
    // and not along lines beside the one.
    if let VectorShape::Ellipse { rx, ry } = *shape {
        let w = stroke.width;
        // (One outside reaches in under what it is cut by.)
        let (out, inward, side) = match side {
            StrokeAlign::Inside => (0.0, w, StrokeAlign::Centre),
            StrokeAlign::Centre => (0.5 * w, 0.5 * w, StrokeAlign::Centre),
            StrokeAlign::Outside => (w, 0.5 * w, StrokeAlign::Outside),
        };
        let mut outlines = vec![ellipse([rx, ry], [rx + out, ry + out], false)];
        if rx > inward && ry > inward {
            outlines.push(ellipse([rx, ry], [rx - inward, ry - inward], true));
        }
        return Some(Ramped {
            path: round?,
            outlines,
            side,
            over,
        });
    }
    let mut line = stroke.clone();
    line.align = Some(side);
    if round.is_some() {
        line.join = chitrakar_doc::StrokeJoin::Round;
        line.widths = Vec::new();
    }
    let path = round.unwrap_or_else(|| shape.clone());
    Some(Ramped {
        outlines: piece_outlines(&chitrakar_render::stroke_pieces(&path, &line)),
        path,
        side,
        over,
    })
}

/// An ellipse about `c`, wound the way the discs are or the other, which
/// takes it out of one round it.
fn ellipse(c: [f32; 2], [rx, ry]: [f32; 2], other_way: bool) -> Outline {
    let turn = if other_way { -1.0 } else { 1.0 };
    let map = |p: [f32; 2]| [c[0] + p[0] * rx * turn, c[1] + p[1] * ry];
    let unit = disc([0.0, 0.0], 1.0);
    Outline {
        start: map(unit.start),
        pieces: unit
            .pieces
            .iter()
            .map(|p| match *p {
                Piece::Line(e) => Piece::Line(map(e)),
                Piece::Cubic(a, b, e) => Piece::Cubic(map(a), map(b), map(e)),
            })
            .collect(),
    }
}

/// A rectangle or an ellipse as the path round it.
fn round_path(shape: &VectorShape) -> Option<VectorShape> {
    let (points, handles) = match *shape {
        VectorShape::Rect {
            width: w,
            height: h,
            radius,
        } => {
            let r = radius.min(w / 2.0).min(h / 2.0).max(0.0);
            if r <= 0.0 {
                (vec![[0.0, 0.0], [w, 0.0], [w, h], [0.0, h]], Vec::new())
            } else {
                let k = r * QUARTER;
                (
                    vec![
                        [r, 0.0],
                        [w - r, 0.0],
                        [w, r],
                        [w, h - r],
                        [w - r, h],
                        [r, h],
                        [0.0, h - r],
                        [0.0, r],
                    ],
                    vec![
                        [-k, 0.0, 0.0, 0.0],
                        [0.0, 0.0, k, 0.0],
                        [0.0, -k, 0.0, 0.0],
                        [0.0, 0.0, 0.0, k],
                        [k, 0.0, 0.0, 0.0],
                        [0.0, 0.0, -k, 0.0],
                        [0.0, k, 0.0, 0.0],
                        [0.0, 0.0, 0.0, -k],
                    ],
                )
            }
        }
        VectorShape::Ellipse { rx, ry } => {
            let (kx, ky) = (rx * QUARTER, ry * QUARTER);
            (
                vec![[rx, 0.0], [2.0 * rx, ry], [rx, 2.0 * ry], [0.0, ry]],
                vec![
                    [-kx, 0.0, kx, 0.0],
                    [0.0, -ky, 0.0, ky],
                    [kx, 0.0, -kx, 0.0],
                    [0.0, ky, 0.0, -ky],
                ],
            )
        }
        _ => return None,
    };
    Some(VectorShape::Path {
        points,
        handles,
        closed: true,
        smooth: false,
        subpaths: Vec::new(),
    })
}

/// An outline's signed area, its curves taken by their control polygon —
/// enough to tell which way it winds.
fn signed_area(o: &Outline) -> f32 {
    let mut pts = vec![o.start];
    for p in &o.pieces {
        match *p {
            Piece::Line(e) => pts.push(e),
            Piece::Cubic(c1, c2, e) => pts.extend([c1, c2, e]),
        }
    }
    (0..pts.len())
        .map(|i| {
            let (p, q) = (pts[i], pts[(i + 1) % pts.len()]);
            p[0] * q[1] - p[1] * q[0]
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hard(points: &[[f32; 2]], radii: &[f32]) -> PaintStroke {
        PaintStroke {
            points: points.to_vec(),
            radii: radii.to_vec(),
            color: chitrakar_color::AuthoredColor::Srgb {
                r: 1.0,
                g: 0.0,
                b: 0.0,
                a: 1.0,
            },
            softness: 0.0,
            opacity: 1.0,
            erase: false,
            source: [0.0, 0.0],
            heal: false,
            clip: None,
        }
    }

    /// The signed area an outline encloses, its curves flattened finely.
    fn area(o: &Outline) -> f32 {
        let mut pts = vec![o.start];
        let mut at = o.start;
        for p in &o.pieces {
            match *p {
                Piece::Line(e) => {
                    pts.push(e);
                    at = e;
                }
                Piece::Cubic(c1, c2, e) => {
                    for k in 1..=64 {
                        let t = k as f32 / 64.0;
                        let s = 1.0 - t;
                        let w = [s * s * s, 3.0 * s * s * t, 3.0 * s * t * t, t * t * t];
                        pts.push([
                            w[0] * at[0] + w[1] * c1[0] + w[2] * c2[0] + w[3] * e[0],
                            w[0] * at[1] + w[1] * c1[1] + w[2] * c2[1] + w[3] * e[1],
                        ]);
                    }
                    at = e;
                }
            }
        }
        (0..pts.len())
            .map(|i| {
                let (p, q) = (pts[i], pts[(i + 1) % pts.len()]);
                p[0] * q[1] - p[1] * q[0]
            })
            .sum::<f32>()
            / 2.0
    }

    #[test]
    fn a_segment_is_a_band_with_a_half_disc_on_each_end() {
        let pi = std::f32::consts::PI;
        // Even: a 10 × 4 band and a whole circle's worth of ends.
        let even = outlines(&hard(&[[0.0, 0.0], [10.0, 0.0]], &[2.0]));
        assert_eq!(even.len(), 1);
        let want = 10.0 * 4.0 + pi * 4.0;
        assert!(
            (area(&even[0]).abs() - want).abs() < 0.01,
            "{}",
            area(&even[0])
        );
        // Tapering, turned: a trapezoid and two half discs.
        let taper = outlines(&hard(&[[1.0, 2.0], [7.0, 10.0]], &[3.0, 1.0]));
        let want = 10.0 * (3.0 + 1.0) + pi * (9.0 + 1.0) / 2.0;
        assert!(
            (area(&taper[0]).abs() - want).abs() < 0.02,
            "{}",
            area(&taper[0])
        );
        // A dab is a disc.
        let dab = outlines(&hard(&[[5.0, 5.0]], &[3.0]));
        assert!((area(&dab[0]).abs() - pi * 9.0).abs() < 0.01);
    }

    #[test]
    fn every_outline_is_wound_the_same_way() {
        // Segments running every which way, a dab, and a band that ends in
        // a point: nonzero unions them only if none winds against the rest.
        let s = hard(
            &[
                [0.0, 0.0],
                [10.0, 0.0],
                [10.0, 10.0],
                [0.0, 3.0],
                [-4.0, -6.0],
            ],
            &[2.0, 3.0, 0.0, 1.0, 2.0],
        );
        let mut all = outlines(&s);
        all.extend(outlines(&hard(&[[3.0, 3.0]], &[2.0])));
        let signs: Vec<bool> = all.iter().map(|o| area(o) > 0.0).collect();
        assert!(signs.iter().all(|s| *s == signs[0]), "{signs:?}");
    }

    #[test]
    fn only_a_hard_stroke_of_paint_is_sayable() {
        let plain = hard(&[[0.0, 0.0], [4.0, 0.0]], &[1.0]);
        assert!(sayable(std::slice::from_ref(&plain)));
        let mut soft = plain.clone();
        soft.softness = 0.3;
        let mut eraser = plain.clone();
        eraser.erase = true;
        for other in [soft, eraser] {
            assert!(!sayable(&[plain.clone(), other]));
        }
        assert!(!sayable(&[]));
    }

    /// A tapered path's square ends and carried corners are polygons the
    /// engine winds either way; as outlines they wind the way the bands
    /// and discs do, or nonzero would cut them out where they overlap.
    #[test]
    fn every_piece_of_a_tapered_stroke_winds_alike() {
        for (cap, join) in [
            (
                chitrakar_doc::StrokeCap::Square,
                chitrakar_doc::StrokeJoin::Miter,
            ),
            (
                chitrakar_doc::StrokeCap::Butt,
                chitrakar_doc::StrokeJoin::Bevel,
            ),
            (
                chitrakar_doc::StrokeCap::Round,
                chitrakar_doc::StrokeJoin::Round,
            ),
        ] {
            let shape = chitrakar_doc::VectorShape::Path {
                points: vec![[0.0, 0.0], [20.0, 2.0], [8.0, 14.0], [26.0, 20.0]],
                closed: false,
                smooth: false,
                handles: Vec::new(),
                subpaths: Vec::new(),
            };
            let stroke = chitrakar_doc::Stroke {
                color: chitrakar_color::AuthoredColor::Srgb {
                    r: 1.0,
                    g: 0.0,
                    b: 0.0,
                    a: 1.0,
                },
                width: 4.0,
                widths: vec![1.0, 0.5, 0.9, 0.3],
                dash: Vec::new(),
                dash_offset: 0.0,
                cap,
                join,
                start_marker: Default::default(),
                end_marker: Default::default(),
                miter: None,
                gradient: None,
                align: None,
            };
            let all = tapered_outlines(&shape, &stroke).unwrap();
            assert!(all.len() > 3, "{cap:?} {join:?}");
            let signs: Vec<bool> = all.iter().map(|o| area(o) > 0.0).collect();
            assert!(
                signs.iter().all(|s| *s == signs[0]),
                "{cap:?} {join:?}: {signs:?}"
            );
        }
    }
}
