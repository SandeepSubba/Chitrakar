//! Select and Mask: a cut-out's edge worked on in a window of its own.
//!
//! What is picked out, or the mask a layer has, is taken up with the
//! photograph it is of (`matte_begin`), brushed at and worked out by the
//! window's sliders (`chitrakar_render::refine::Edge`), and handed back as a
//! selection, a mask or a layer (`matte_finish`). Until then nothing in the
//! document is touched, but for the try the "On layers" view shows
//! (`matte_try`), which is a preview as any other.
//!
//! What is shown while the sliders move is worked out for the part of the
//! photograph in the window alone, at the size it is seen: whole, one of
//! twenty-four million pixels takes seconds a turn.

use super::{EngineError, Session};
use chitrakar_doc::{Command, Mask, MaskKind, NodeId, NodeKind, Transform};
use chitrakar_render::refine::Edge;
use chitrakar_render::ClipRect;
use std::sync::Arc;

/// The window's sliders, as the page sends them.
#[derive(Debug, Clone, Copy, Default, serde::Deserialize)]
#[serde(default)]
pub struct MatteEdge {
    pub radius: f32,
    pub smart: bool,
    pub smooth: f32,
    pub feather: f32,
    pub contrast: f32,
    pub shift: f32,
    pub invert: bool,
    pub clean: f32,
}

impl From<MatteEdge> for Edge {
    fn from(e: MatteEdge) -> Self {
        Edge {
            radius: e.radius,
            smart: e.smart,
            smooth: e.smooth,
            feather: e.feather,
            contrast: e.contrast,
            shift: e.shift,
            invert: e.invert,
            clean: e.clean,
        }
        .sane()
    }
}

/// What a window over a photograph is told as it opens.
#[derive(Debug, Clone, serde::Serialize)]
pub struct MatteInfo {
    /// The layer the edge is of, where there is one to give it back to.
    pub layer: Option<u64>,
    pub name: String,
    /// Whether the photograph itself is worked from, and not the page: a
    /// layer of its own can be made of it, and its colours cleaned.
    pub picture: bool,
    /// Whether it began as what is picked out, and not as a mask.
    pub selection: bool,
    pub locked: bool,
    /// A radius for hair, by the photograph's size.
    pub hair: f32,
}

/// What a stroke of the window's brushes does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatteBrush {
    /// The edge is somewhere in here: look for it.
    Edge,
    /// It is not: as it was.
    EdgeBack,
    /// This is kept.
    Keep,
    /// This is not.
    Drop,
}

impl MatteBrush {
    pub fn named(name: &str) -> Option<Self> {
        Some(match name {
            "edge" => Self::Edge,
            "edge-back" => Self::EdgeBack,
            "keep" => Self::Keep,
            "drop" => Self::Drop,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone)]
struct Stroke {
    brush: MatteBrush,
    /// In the photograph's pixels.
    points: Vec<[f32; 2]>,
    radius: f32,
}

impl Stroke {
    fn bounds(&self) -> [f32; 4] {
        let far = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
        let b = self.points.iter().fold(far, |b, p| {
            [
                b[0].min(p[0]),
                b[1].min(p[1]),
                b[2].max(p[0]),
                b[3].max(p[1]),
            ]
        });
        let r = self.radius + 1.0;
        [b[0] - r, b[1] - r, b[2] + r, b[3] + r]
    }
}

/// A piece of the photograph at one of its sizes: each cell `1 << level`
/// pixels along a side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Piece {
    level: usize,
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
}

impl Piece {
    fn size(&self) -> (usize, usize) {
        (self.x1 - self.x0, self.y1 - self.y0)
    }
    fn at(&self) -> f32 {
        (1usize << self.level) as f32
    }
}

/// A piece as it is read: its colours, what is kept of it, where the edge
/// brush went, and where a hand said what is kept and is not to be argued
/// with.
struct Read {
    rgba: Vec<u8>,
    keep: Vec<f32>,
    open: Option<Vec<f32>>,
    fixed: Option<Vec<f32>>,
}

/// What the photograph said of a piece last, and of which.
struct Looked {
    piece: Piece,
    radius: f32,
    smart: bool,
    strokes: u64,
    told: Vec<f32>,
}

/// The window's own table.
pub(crate) struct Matting {
    /// The layer whose photograph this is, or whose mask; `None` with only a
    /// selection over a page of several things.
    layer: Option<NodeId>,
    /// The photograph worked from, by name, where it is the layer's own and
    /// not a picture of the page.
    picture: Option<String>,
    sizes: Vec<(usize, usize)>,
    rgba: Vec<Arc<Vec<u8>>>,
    keep: Vec<Vec<u8>>,
    to_page: Transform,
    strokes: Vec<Stroke>,
    undone: Vec<Stroke>,
    /// Goes up with every change to the strokes.
    turn: u64,
    looked: Option<Looked>,
}

/// A view of the page: how many of its own pixels one of the page's takes,
/// where the page's corner is in it, and its size.
#[derive(Debug, Clone, Copy)]
pub struct MatteView {
    pub zoom: f32,
    pub origin: [f32; 2],
    pub size: [u32; 2],
}

/// How much is worked out at a time while the sliders move.
const PIECE_MOST: usize = 5_000_000;

fn bad<T>(why: &str) -> Result<T, EngineError> {
    Err(EngineError::BadCommand(why.into()))
}

impl Matting {
    /// The photograph and what is kept of it at half the size of the level
    /// before, made when first asked for.
    fn reach_level(&mut self, level: usize) {
        while self.rgba.len() <= level {
            let last = self.rgba.len() - 1;
            let (w, h) = self.sizes[last];
            let (nw, nh) = (w.div_ceil(2), h.div_ceil(2));
            let (from, kept) = (&self.rgba[last], &self.keep[last]);
            let mut rgba = Vec::with_capacity(nw * nh * 4);
            let mut keep = Vec::with_capacity(nw * nh);
            for y in 0..nh {
                let (a, b) = (y * 2, (y * 2 + 1).min(h - 1));
                for x in 0..nw {
                    let (l, r) = (x * 2, (x * 2 + 1).min(w - 1));
                    let four = [a * w + l, a * w + r, b * w + l, b * w + r];
                    for k in 0..4 {
                        let sum: u32 = four.iter().map(|i| u32::from(from[i * 4 + k])).sum();
                        rgba.push(((sum + 2) / 4) as u8);
                    }
                    let sum: u32 = four.iter().map(|i| u32::from(kept[*i])).sum();
                    keep.push(((sum + 2) / 4) as u8);
                }
            }
            self.sizes.push((nw, nh));
            self.rgba.push(Arc::new(rgba));
            self.keep.push(keep);
        }
    }

    /// How wide the edge brush was at its widest, in the photograph's pixels.
    fn brush(&self) -> f32 {
        self.strokes
            .iter()
            .filter(|s| s.brush == MatteBrush::Edge)
            .fold(0.0, |most, s| most.max(s.radius * 2.0))
    }

    fn read(&self, piece: Piece, strokes: bool) -> Read {
        let (w, h) = piece.size();
        let wide = self.sizes[piece.level].0;
        let (from, kept) = (&self.rgba[piece.level], &self.keep[piece.level]);
        let mut rgba = Vec::with_capacity(w * h * 4);
        let mut keep = Vec::with_capacity(w * h);
        for y in piece.y0..piece.y1 {
            let row = y * wide;
            rgba.extend_from_slice(&from[(row + piece.x0) * 4..(row + piece.x1) * 4]);
            let row = &kept[row + piece.x0..row + piece.x1];
            keep.extend(row.iter().map(|v| f32::from(*v) / 255.0));
        }
        let mut read = Read {
            rgba,
            keep,
            open: None,
            fixed: None,
        };
        if !strokes {
            return read;
        }
        for stroke in &self.strokes {
            let covered = covered(stroke, piece);
            let Some((x0, y0, x1, cover)) = covered else {
                continue;
            };
            let edge = matches!(stroke.brush, MatteBrush::Edge | MatteBrush::EdgeBack);
            let adds = matches!(stroke.brush, MatteBrush::Edge | MatteBrush::Keep);
            if edge && read.open.is_none() {
                read.open = Some(vec![0.0; w * h]);
            }
            if !edge && read.fixed.is_none() {
                read.fixed = Some(vec![0.0; w * h]);
            }
            for (i, c) in cover.iter().enumerate() {
                if *c <= 0.0 {
                    continue;
                }
                let at = (y0 + i / (x1 - x0)) * w + x0 + i % (x1 - x0);
                let more = |v: &mut f32| *v = v.max(*c);
                let less = |v: &mut f32| *v = v.min(1.0 - c);
                // The last one over a place has it.
                let (ours, theirs) = if edge {
                    (&mut read.open, &mut read.fixed)
                } else {
                    (&mut read.fixed, &mut read.open)
                };
                if let Some(theirs) = theirs {
                    less(&mut theirs[at]);
                }
                if let Some(ours) = ours {
                    if edge && !adds {
                        less(&mut ours[at]);
                    } else {
                        more(&mut ours[at]);
                    }
                }
                if !edge {
                    if adds {
                        more(&mut read.keep[at]);
                    } else {
                        less(&mut read.keep[at]);
                    }
                }
            }
        }
        read
    }

    /// How much of each cell of a piece is kept, and the piece as it was read.
    fn worked(&mut self, piece: Piece, edge: &Edge) -> (Vec<f32>, Read) {
        let size = piece.size();
        let read = self.read(piece, true);
        let same = |l: &Looked| {
            l.piece == piece
                && l.radius == edge.radius
                && l.smart == edge.smart
                && l.strokes == self.turn
        };
        let told = match self.looked.take().filter(same) {
            Some(l) => l.told,
            None => {
                let mut told = edge.looked(
                    &read.rgba,
                    &read.keep,
                    read.open.as_deref(),
                    self.brush(),
                    size,
                    piece.at(),
                );
                if let Some(fixed) = &read.fixed {
                    for ((v, own), by) in told.iter_mut().zip(&read.keep).zip(fixed) {
                        *v += (own - *v) * by;
                    }
                }
                told
            }
        };
        let out = edge.finished(told.clone(), size, piece.at());
        self.looked = Some(Looked {
            piece,
            radius: edge.radius,
            smart: edge.smart,
            strokes: self.turn,
            told,
        });
        (out, read)
    }

    /// The piece of the photograph a view shows, `round` of the view more on
    /// every side and as far again as an edge reaches, at the size it is seen.
    fn in_view(&mut self, view: MatteView, edge: &Edge, round: f32) -> Option<(Piece, Transform)> {
        let on_view = Transform {
            a: view.zoom,
            b: 0.0,
            c: 0.0,
            d: view.zoom,
            e: view.origin[0],
            f: view.origin[1],
        };
        let back = chitrakar_render::invert(on_view.compose(self.to_page))?;
        let (w, h) = (view.size[0] as f32, view.size[1] as f32);
        let (mx, my) = (w * round, h * round);
        let corners = [(-mx, -my), (w + mx, -my), (-mx, h + my), (w + mx, h + my)];
        let mut b = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
        for (x, y) in corners {
            let p = [
                back.a * x + back.c * y + back.e,
                back.b * x + back.d * y + back.f,
            ];
            b = [
                b[0].min(p[0]),
                b[1].min(p[1]),
                b[2].max(p[0]),
                b[3].max(p[1]),
            ];
        }
        let (pw, ph) = self.sizes[0];
        if b[2] <= 0.0 || b[3] <= 0.0 || b[0] >= pw as f32 || b[1] >= ph as f32 {
            return None;
        }
        let room = edge.room() + self.brush();
        // A little each way more, and to whole sixty-fours, so that a small
        // move of the view is worked out already.
        let span = |lo: f32, hi: f32, n: usize| {
            let lo = ((lo - room).max(0.0) as usize) / 64 * 64;
            let hi = (((hi + room).max(1.0) as usize).div_ceil(64) * 64).min(n);
            (lo.min(hi.saturating_sub(1)), hi)
        };
        let ((x0, x1), (y0, y1)) = (span(b[0], b[2], pw), span(b[1], b[3], ph));
        let seen = (back.a * back.d - back.b * back.c).abs().sqrt().max(1e-6);
        let mut level = (seen.log2().floor().max(0.0)) as usize;
        while ((x1 - x0) >> level) * ((y1 - y0) >> level) > PIECE_MOST {
            level += 1;
        }
        // No smaller than there is anything to see of it.
        let level = level
            .min(6)
            .min(pw.min(ph).ilog2().saturating_sub(3) as usize);
        self.reach_level(level);
        let (lw, lh) = self.sizes[level];
        let piece = Piece {
            level,
            x0: x0 >> level,
            y0: y0 >> level,
            x1: x1.div_ceil(1 << level).min(lw),
            y1: y1.div_ceil(1 << level).min(lh),
        };
        Some((piece, back))
    }

    /// The whole photograph's, at its own size: one part of 255 a pixel, and
    /// its colours where they are to be cleaned.
    fn whole(&mut self, edge: &Edge) -> (Vec<u8>, Option<Vec<u8>>) {
        let (w, h) = self.sizes[0];
        let keep = &self.keep[0];
        let (mut l, mut t, mut r, mut b) = (w, h, 0usize, 0usize);
        for y in 0..h {
            let row = &keep[y * w..][..w];
            let above = (y > 0).then(|| &keep[(y - 1) * w..][..w]);
            for x in 0..w {
                let c = row[x];
                let turns = (1..255).contains(&c)
                    || (x > 0 && c != row[x - 1])
                    || above.is_some_and(|up| c != up[x]);
                if turns {
                    (l, t, r, b) = (l.min(x), t.min(y), r.max(x + 1), b.max(y + 1));
                }
            }
        }
        for s in &self.strokes {
            let [x0, y0, x1, y1] = s.bounds();
            if x1 <= 0.0 || y1 <= 0.0 || x0 >= w as f32 || y0 >= h as f32 {
                continue;
            }
            (l, t) = (l.min(x0.max(0.0) as usize), t.min(y0.max(0.0) as usize));
            (r, b) = (r.max((x1 as usize).min(w)), b.max((y1 as usize).min(h)));
        }
        let mut out: Vec<u8> = if edge.invert {
            keep.iter().map(|v| 255 - v).collect()
        } else {
            keep.clone()
        };
        if r <= l || b <= t {
            return (out, None);
        }
        // (As far round as the view reads, or the edge brush has less to go
        // by than it had in the picture shown.)
        let room = (edge.room() + self.brush()).ceil() as usize;
        let piece = Piece {
            level: 0,
            x0: l.saturating_sub(room),
            y0: t.saturating_sub(room),
            x1: (r + room).min(w),
            y1: (b + room).min(h),
        };
        self.looked = None;
        let (told, read) = self.worked(piece, edge);
        self.looked = None;
        let (pw, _) = piece.size();
        for (row, y) in told.chunks_exact(pw).zip(piece.y0..) {
            for (v, o) in row.iter().zip(&mut out[y * w + piece.x0..]) {
                *o = (v.clamp(0.0, 1.0) * 255.0).round() as u8;
            }
        }
        let cleaned = (edge.clean > 0.0 && self.picture.is_some()).then(|| {
            let part = edge.colours(&read.rgba, &told, self.brush(), piece.size(), 1.0);
            let mut rgba = self.rgba[0].to_vec();
            for (row, y) in part.chunks_exact(pw * 4).zip(piece.y0..) {
                rgba[(y * w + piece.x0) * 4..][..pw * 4].copy_from_slice(row);
            }
            rgba
        });
        (out, cleaned)
    }

    fn mask_of(&self, id: String, w: u32, h: u32, transform: Transform) -> Mask {
        Mask {
            kind: MaskKind::Raster {
                resource_id: id,
                width: w,
                height: h,
                transform,
            },
            invert: false,
            feather: 0.0,
        }
    }
}

/// How much of each cell of a piece a stroke goes over: the box of cells it
/// touches (left, top, right) and them, row by row.
fn covered(stroke: &Stroke, piece: Piece) -> Option<(usize, usize, usize, Vec<f32>)> {
    let at = piece.at();
    let (w, h) = piece.size();
    let [bx0, by0, bx1, by1] = stroke.bounds();
    let on = |v: f32, from: usize, n: usize| (v / at - from as f32).clamp(0.0, n as f32);
    let (x0, x1) = (
        on(bx0, piece.x0, w).floor() as usize,
        on(bx1, piece.x0, w).ceil() as usize,
    );
    let (y0, y1) = (
        on(by0, piece.y0, h).floor() as usize,
        on(by1, piece.y0, h).ceil() as usize,
    );
    if x0 >= x1 || y0 >= y1 {
        return None;
    }
    let r = stroke.radius / at;
    // The edge brush lets go of the edge over its last fifth; the others are
    // as sharp as a drawn shape.
    let soft = match stroke.brush {
        MatteBrush::Edge | MatteBrush::EdgeBack => (r * 0.2).max(1.0),
        _ => 1.0,
    };
    let wide = x1 - x0;
    let mut cover = vec![0f32; wide * (y1 - y0)];
    let here = |p: &[f32; 2]| [p[0] / at - piece.x0 as f32, p[1] / at - piece.y0 as f32];
    let points: Vec<[f32; 2]> = stroke.points.iter().map(here).collect();
    let legs = points.len().max(2) - 1;
    for i in 0..legs {
        let (p, q) = (points[i], *points.get(i + 1).unwrap_or(&points[i]));
        let (dx, dy) = (q[0] - p[0], q[1] - p[1]);
        let long = dx * dx + dy * dy;
        let low = |a: f32, b: f32, lo: usize, hi: usize| {
            ((a.min(b) - r - 1.0).max(lo as f32) as usize).min(hi)
        };
        let high = |a: f32, b: f32, lo: usize, hi: usize| {
            ((a.max(b) + r + 2.0).max(lo as f32) as usize).min(hi)
        };
        for y in low(p[1], q[1], y0, y1)..high(p[1], q[1], y0, y1) {
            for x in low(p[0], q[0], x0, x1)..high(p[0], q[0], x0, x1) {
                let (cx, cy) = (x as f32 + 0.5 - p[0], y as f32 + 0.5 - p[1]);
                let t = if long > 0.0 {
                    ((cx * dx + cy * dy) / long).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let d = (cx - t * dx).hypot(cy - t * dy);
                let c = ((r + 0.5 - d) / soft).clamp(0.0, 1.0);
                let own = &mut cover[(y - y0) * wide + x - x0];
                *own = own.max(c);
            }
        }
    }
    Some((x0, y0, x1, cover))
}

impl Session {
    /// Take up what is picked out of the page, or the mask `id` has where
    /// nothing is, to work on its edge. `id` is the layer in hand, if one is.
    pub fn matte_begin(&mut self, id: Option<NodeId>) -> Result<MatteInfo, EngineError> {
        self.matte_end();
        let picked = self.doc.selection().cloned();
        let id = match id {
            Some(id) => Some(id),
            None if picked.is_some() => self.lone_photograph_under()?,
            None => None,
        };
        let worn = match id {
            Some(id) => self.doc.node(id)?.mask.clone(),
            None => None,
        };
        if picked.is_none() && worn.is_none() {
            return bad("select something first, or pick a layer that has a mask: there is no edge to work on yet");
        }
        // The photograph itself, where there is one whole and lying flat;
        // else the page as it is drawn.
        let own = id.and_then(|id| {
            let node = self.doc.node(id).ok()?;
            let NodeKind::Raster(picture) = &node.kind else {
                return None;
            };
            if picture.projective().is_some() {
                return None;
            }
            let space = chitrakar_render::own_space(&self.doc, id).ok()?;
            chitrakar_render::invert(space)?;
            let drawn = self.doc.drawn(&picture.resource_id)?;
            ((drawn.width, drawn.height) == (picture.width, picture.height)
                && !drawn.rgba8.is_empty())
            .then(|| {
                (
                    picture.resource_id.clone(),
                    drawn.rgba8.clone(),
                    (drawn.width, drawn.height),
                    space,
                )
            })
        });
        let (picture, rgba, (w, h), to_page) = match own {
            Some((name, rgba, size, space)) => (Some(name), rgba, size, space),
            None => {
                let page = self.render_scaled(1.0, None)?;
                let size = (page.width, page.height);
                let mut rgba = Vec::with_capacity(page.pixels.len() * 4);
                for p in &page.pixels {
                    // On the white the page is shown on.
                    let over = |v: f32| chitrakar_color::linear_to_srgb8(v + 1.0 - p.a.min(1.0));
                    rgba.extend([over(p.r), over(p.g), over(p.b), 255]);
                }
                (None, Arc::new(rgba), size, Transform::default())
            }
        };
        if w < 3 || h < 3 {
            return bad("that picture is too small to have an edge worked on");
        }
        let Some(from_page) = chitrakar_render::invert(to_page) else {
            return bad("that layer is squashed flat");
        };
        let clip = ClipRect {
            x0: 0,
            y0: 0,
            x1: w,
            y1: h,
        };
        let plane = |mask: &Mask, space: Transform| -> Vec<u8> {
            chitrakar_render::mask_plane_over(&self.doc, mask, space, clip, (w, h))
                .iter()
                .map(|c| (c.clamp(0.0, 1.0) * 255.0).round() as u8)
                .collect()
        };
        let mut keep = picked
            .as_ref()
            .map(|region| plane(&self.past_the_page(region), from_page));
        if let (Some(mask), Some(id)) = (&worn, id) {
            let parent = chitrakar_render::ancestor_space(&self.doc, id);
            let held = plane(mask, from_page.compose(parent));
            keep = Some(match keep {
                Some(mut keep) => {
                    keep.iter_mut()
                        .zip(&held)
                        .for_each(|(a, b)| *a = (*a).min(*b));
                    keep
                }
                None => held,
            });
        }
        let keep = keep.unwrap_or_default();
        if !keep.iter().any(|v| *v > 2) {
            return bad(if picked.is_some() && picture.is_some() {
                "what is selected is nowhere over that picture"
            } else {
                "there is nothing of it on the page to work on"
            });
        }
        let info = MatteInfo {
            layer: id.map(|id| id.0),
            name: match id {
                Some(id) => self.doc.node(id)?.name.clone(),
                None => String::new(),
            },
            picture: picture.is_some(),
            selection: picked.is_some(),
            locked: id.is_some_and(|id| self.unlocked(id).is_err()),
            hair: (w.max(h) as f32 / 50.0).round().clamp(4.0, 120.0),
        };
        self.matting = Some(Box::new(Matting {
            layer: id,
            picture,
            sizes: vec![(w as usize, h as usize)],
            rgba: vec![rgba],
            keep: vec![keep],
            to_page,
            strokes: Vec::new(),
            undone: Vec::new(),
            turn: 0,
            looked: None,
        }));
        Ok(info)
    }

    /// The one photograph on show that what is picked lies over, where there
    /// is one and no more.
    fn lone_photograph_under(&self) -> Result<Option<NodeId>, EngineError> {
        let mut found = None;
        for (id, node) in self.doc.nodes() {
            let id = *id;
            if !matches!(node.kind, NodeKind::Raster(_)) || !node.visible {
                continue;
            }
            if self.region_meets(id)? {
                if found.is_some() {
                    return Ok(None);
                }
                found = Some(id);
            }
        }
        Ok(found)
    }

    /// A stroke of one of the window's brushes begun at a point of the page,
    /// `radius` of the page's pixels wide from its middle.
    pub fn matte_press(&mut self, brush: MatteBrush, at: [f32; 2], radius: f32) {
        let Some(m) = self.matting.as_mut() else {
            return;
        };
        let Some(back) = chitrakar_render::invert(m.to_page) else {
            return;
        };
        let by = (back.a * back.d - back.b * back.c).abs().sqrt();
        m.undone.clear();
        m.strokes.push(Stroke {
            brush,
            points: vec![on(back, at)],
            radius: (radius * by).clamp(0.5, 5000.0),
        });
        m.turn += 1;
    }

    /// The stroke carried on to `at`.
    pub fn matte_drag(&mut self, at: [f32; 2]) {
        let Some(m) = self.matting.as_mut() else {
            return;
        };
        let back = chitrakar_render::invert(m.to_page);
        if let (Some(back), Some(stroke)) = (back, m.strokes.last_mut()) {
            stroke.points.push(on(back, at));
            m.turn += 1;
        }
    }

    /// The last stroke taken back; whether there was one.
    pub fn matte_undo(&mut self) -> bool {
        let Some(m) = self.matting.as_mut() else {
            return false;
        };
        let Some(stroke) = m.strokes.pop() else {
            return false;
        };
        m.undone.push(stroke);
        m.turn += 1;
        true
    }

    /// The last one taken back laid down again.
    pub fn matte_redo(&mut self) -> bool {
        let Some(m) = self.matting.as_mut() else {
            return false;
        };
        let Some(stroke) = m.undone.pop() else {
            return false;
        };
        m.strokes.push(stroke);
        m.turn += 1;
        true
    }

    /// How many strokes there are to take back, and to lay down again.
    pub fn matte_strokes(&self) -> [usize; 2] {
        self.matting
            .as_ref()
            .map_or([0, 0], |m| [m.strokes.len(), m.undone.len()])
    }

    /// The window's picture: the cut-out as `show` has it (on "black", on
    /// "white", "overlay", "onion" or as the mask, "mask"), `full` how much
    /// of what is not kept is covered (0 to 1). `first` is as it was before
    /// the window; `band` shows only where the edge is looked for. Straight
    /// RGBA, clear off the page.
    pub fn matte_view(
        &mut self,
        edge: MatteEdge,
        show: &str,
        full: f32,
        (first, band): (bool, bool),
        view: MatteView,
    ) -> Result<Vec<u8>, EngineError> {
        let (pw, ph) = (self.doc.meta.width as f32, self.doc.meta.height as f32);
        let Some(m) = self.matting.as_mut() else {
            return bad("there is no cut-out being worked on");
        };
        let edge: Edge = edge.into();
        let (w, h) = (view.size[0] as usize, view.size[1] as usize);
        let full = full.clamp(0.0, 1.0);
        let light = chitrakar_render::refine::lights();
        let shown = shown_table();
        let to_shown = |v: f32| shown[(v.clamp(0.0, 1.0) * 4095.0) as usize];
        let mut out = vec![0u8; w * h * 4];
        let seen = m.in_view(view, &edge, 0.0);
        let worked = seen.map(|(piece, back)| {
            if first {
                let read = m.read(piece, false);
                return (piece, back, read.keep, read.rgba, None);
            }
            let (told, read) = m.worked(piece, &edge);
            if band {
                let size = piece.size();
                let reach = edge.radius / piece.at();
                let open = read.open.as_deref();
                let band = chitrakar_render::refine::looked_at(&read.keep, open, size, reach);
                return (piece, back, band, read.rgba, None);
            }
            let clean = (edge.clean > 0.0 && show != "mask")
                .then(|| edge.colours(&read.rgba, &told, m.brush(), piece.size(), piece.at()));
            (piece, back, told, read.rgba, clean)
        });
        let under = |x: usize, y: usize| -> [f32; 3] {
            match show {
                "white" => [1.0; 3],
                "overlay" => [0.72, 0.01, 0.01],
                "onion" if (x / 10 + y / 10).is_multiple_of(2) => [1.0; 3],
                "onion" => [0.6; 3],
                _ => [0.0; 3],
            }
        };
        for y in 0..h {
            let py = (y as f32 + 0.5 - view.origin[1]) / view.zoom;
            if py < 0.0 || py >= ph {
                continue;
            }
            for x in 0..w {
                let px = (x as f32 + 0.5 - view.origin[0]) / view.zoom;
                if px < 0.0 || px >= pw {
                    continue;
                }
                let o = &mut out[(y * w + x) * 4..][..4];
                let bare = under(x, y);
                // Off the photograph nothing is kept.
                let (mut keep, mut own) = (if edge.invert && !first { 1.0 } else { 0.0 }, None);
                if let Some((piece, back, kept, rgba, clean)) = &worked {
                    let p = on(*back, [x as f32 + 0.5, y as f32 + 0.5]);
                    let (lw, lh) = m.sizes[0];
                    if p[0] >= 0.0 && p[1] >= 0.0 && p[0] < lw as f32 && p[1] < lh as f32 {
                        let (gw, gh) = piece.size();
                        let u =
                            (p[0] / piece.at() - piece.x0 as f32 - 0.5).clamp(0.0, gw as f32 - 1.0);
                        let v =
                            (p[1] / piece.at() - piece.y0 as f32 - 0.5).clamp(0.0, gh as f32 - 1.0);
                        let (u0, v0) = (u as usize, v as usize);
                        let (u1, v1) = ((u0 + 1).min(gw - 1), (v0 + 1).min(gh - 1));
                        let (fu, fv) = (u - u0 as f32, v - v0 as f32);
                        let four = [
                            (v0 * gw + u0, (1.0 - fu) * (1.0 - fv)),
                            (v0 * gw + u1, fu * (1.0 - fv)),
                            (v1 * gw + u0, (1.0 - fu) * fv),
                            (v1 * gw + u1, fu * fv),
                        ];
                        keep = four.iter().map(|(i, by)| kept[*i] * by).sum::<f32>();
                        if show != "mask" {
                            let of = |rgba: &[u8]| {
                                [0, 1, 2].map(|k| {
                                    four.iter()
                                        .map(|(i, by)| light[rgba[i * 4 + k] as usize] * by)
                                        .sum::<f32>()
                                })
                            };
                            let was = of(rgba);
                            own = Some((clean.as_ref().map_or(was, |c| of(c)), was));
                            // What the photograph itself has clear stays so.
                            let solid = |(i, by): &(usize, f32)| f32::from(rgba[i * 4 + 3]) * by;
                            keep *= four.iter().map(solid).sum::<f32>() / 255.0;
                        }
                    }
                }
                if show == "mask" {
                    let g = (keep.clamp(0.0, 1.0) * 255.0).round() as u8;
                    o.copy_from_slice(&[g, g, g, 255]);
                    continue;
                }
                let keep = keep.clamp(0.0, 1.0);
                let Some((own, was)) = own else {
                    // The page beside the photograph: covered, and no more.
                    let c = bare.map(to_shown);
                    o.copy_from_slice(&[c[0], c[1], c[2], (full * 255.0) as u8]);
                    continue;
                };
                for k in 0..3 {
                    // What is left out is as the photograph has it, under
                    // what covers it.
                    let left = was[k] + (bare[k] - was[k]) * full;
                    o[k] = to_shown(left + (own[k] - left) * keep);
                }
                o[3] = 255;
            }
        }
        Ok(out)
    }

    /// The cut-out tried on its layer, among the others: the part of it in
    /// view, at the size it is seen. A preview: let go of as one is.
    pub fn matte_try(&mut self, edge: MatteEdge, view: MatteView) -> Result<(), EngineError> {
        self.cancel_preview()?;
        self.let_go_of_tries();
        let edge: Edge = edge.into();
        let Some(mut m) = self.matting.take() else {
            return bad("there is no cut-out being worked on");
        };
        let tried = self.matte_tried(&mut m, &edge, view);
        self.matting = Some(m);
        match tried? {
            Some(cmd) => self.preview_held(cmd),
            None => Ok(()),
        }
    }

    fn matte_tried(
        &mut self,
        m: &mut Matting,
        edge: &Edge,
        view: MatteView,
    ) -> Result<Option<Command>, EngineError> {
        let Some(id) = m.layer else {
            return Ok(None);
        };
        let Some((piece, _)) = m.in_view(view, edge, 0.25) else {
            return Ok(None);
        };
        let (told, read) = m.worked(piece, edge);
        let (w, h) = piece.size();
        let lies = Transform {
            a: piece.at(),
            b: 0.0,
            c: 0.0,
            d: piece.at(),
            e: piece.x0 as f32 * piece.at(),
            f: piece.y0 as f32 * piece.at(),
        };
        let name = self.doc.add_resource(w as u32, h as u32, as_mask(&told));
        self.tried.push(name.clone());
        let parent = chitrakar_render::ancestor_space(&self.doc, id);
        let Some(inside) = chitrakar_render::invert(parent) else {
            return bad("that layer's group is squashed flat");
        };
        let place = inside.compose(m.to_page).compose(lies);
        let mut cmds = vec![Command::SetMask {
            id,
            mask: Some(Box::new(m.mask_of(name, w as u32, h as u32, place))),
        }];
        let node = self.doc.node(id)?;
        if let (true, Some(_), NodeKind::Raster(picture)) =
            (edge.clean > 0.0, &m.picture, &node.kind)
        {
            let (mut picture, own) = (picture.clone(), node.transform);
            let rgba = edge.colours(&read.rgba, &told, m.brush(), piece.size(), piece.at());
            picture.resource_id = self.doc.add_resource(w as u32, h as u32, rgba);
            self.tried.push(picture.resource_id.clone());
            (picture.width, picture.height) = (w as u32, h as u32);
            picture.develop = None;
            cmds.push(Command::SetKind {
                id,
                kind: Box::new(NodeKind::Raster(picture)),
            });
            cmds.push(Command::SetTransform {
                id,
                transform: own.compose(lies),
            });
        }
        Ok(Some(Command::Batch(cmds)))
    }

    /// What the window made, handed back: as the "selection", as the layer's
    /// "mask", or as a "layer" of its own with that mask, over the one it is
    /// of, which is hidden. One step. The layer it is on, where there is one.
    pub fn matte_finish(
        &mut self,
        edge: MatteEdge,
        to: &str,
    ) -> Result<Option<NodeId>, EngineError> {
        self.cancel_preview()?;
        self.let_go_of_tries();
        let mut edge: Edge = edge.into();
        let Some(mut m) = self.matting.take() else {
            return bad("there is no cut-out being worked on");
        };
        if to == "selection" || m.picture.is_none() {
            edge.clean = 0.0;
        }
        let done = self.matte_handed(&mut m, &edge, to);
        // Refused, the window stands as it was.
        if done.is_err() {
            self.matting = Some(m);
        }
        done
    }

    fn matte_handed(
        &mut self,
        m: &mut Matting,
        edge: &Edge,
        to: &str,
    ) -> Result<Option<NodeId>, EngineError> {
        let layer = match (to, m.layer) {
            ("selection", _) => None,
            ("mask" | "layer", None) => return bad("there is no layer picked to give a mask to"),
            ("mask", Some(id)) => {
                self.unlocked(id)?;
                Some(id)
            }
            ("layer", Some(id)) if m.picture.is_some() => Some(id),
            _ => return bad("only a photograph can be made a layer of its own here"),
        };
        if let (Some(id), Some(was)) = (m.layer, &m.picture) {
            let same =
                matches!(&self.doc.node(id)?.kind, NodeKind::Raster(p) if p.resource_id == *was);
            if !same {
                return bad("the photograph changed meanwhile: close the window and open it again");
            }
        }
        let (keep, cleaned) = m.whole(edge);
        if !keep.iter().any(|v| *v > 2) {
            return bad("nothing is left of it with these settings");
        }
        let (w, h) = (m.sizes[0].0 as u32, m.sizes[0].1 as u32);
        // A mask goes on a little past the photograph as it is at its edge:
        // ending with it, it cut the softness off a turned picture's own
        // border, which came out in steps.
        let past = match layer {
            Some(_) => (w.max(h) / 128).clamp(2, 64),
            None => 0,
        };
        let (gw, gh) = (w + past * 2, h + past * 2);
        let mut grey = Vec::with_capacity((gw * gh * 4) as usize);
        for y in 0..gh {
            let row = (y.saturating_sub(past).min(h - 1) * w) as usize;
            for x in 0..gw {
                let v = keep[row + x.saturating_sub(past).min(w - 1) as usize];
                grey.extend([255, 255, 255, v]);
            }
        }
        drop(keep);
        let name = self.doc.add_resource(gw, gh, grey);
        let Some(id) = layer else {
            let region = m.mask_of(name, w, h, m.to_page);
            self.apply_labeled(
                Command::SetSelection {
                    selection: Some(Box::new(region)),
                },
                Some("Select and mask".into()),
            )?;
            return Ok(m.layer);
        };
        let parent = chitrakar_render::ancestor_space(&self.doc, id);
        let Some(inside) = chitrakar_render::invert(parent) else {
            return bad("that layer's group is squashed flat");
        };
        let to_page = m
            .to_page
            .compose(Transform::translation(-(past as f32), -(past as f32)));
        let mask = m.mask_of(name, gw, gh, inside.compose(to_page));
        let on = if to == "layer" {
            let copies = self.duplicate_nodes(&[id], false)?;
            match copies.first() {
                Some(copy) => *copy,
                None => return bad("that layer cannot be copied"),
            }
        } else {
            id
        };
        let mut cmds = vec![Command::SetMask {
            id: on,
            mask: Some(Box::new(mask)),
        }];
        if let Some(rgba) = cleaned {
            if let NodeKind::Raster(picture) = &self.doc.node(on)?.kind {
                let mut picture = picture.clone();
                picture.resource_id = self.doc.add_resource(w, h, rgba);
                cmds.push(Command::SetKind {
                    id: on,
                    kind: Box::new(NodeKind::Raster(picture)),
                });
            }
        }
        if to == "layer" {
            // What is healed over the photograph has been copied with it.
            for id in self.with_retouching(&[id]) {
                cmds.push(Command::SetVisible { id, visible: false });
            }
        }
        if self.doc.selection().is_some() {
            cmds.push(Command::SetSelection { selection: None });
        }
        let label = "Select and mask";
        self.apply_labeled(Command::Batch(cmds), Some(label.into()))?;
        if to == "layer" {
            self.merge_last();
            self.name_last(label);
        }
        Ok(Some(on))
    }

    /// The window closed: what it held, and what it tried, let go of.
    pub fn matte_end(&mut self) {
        if self.matting.take().is_some() {
            let _ = self.cancel_preview();
            self.let_go_of_tries();
        }
    }
}

fn on(t: Transform, p: [f32; 2]) -> [f32; 2] {
    [t.a * p[0] + t.c * p[1] + t.e, t.b * p[0] + t.d * p[1] + t.f]
}

/// Coverage as a picture a mask reads: white, and as solid as it is kept.
fn as_mask(keep: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(keep.len() * 4);
    for v in keep {
        out.extend([255, 255, 255, (v.clamp(0.0, 1.0) * 255.0).round() as u8]);
    }
    out
}

/// Light to what a screen is sent, by 4096ths.
fn shown_table() -> Vec<u8> {
    (0..4096)
        .map(|v| chitrakar_color::linear_to_srgb8(v as f32 / 4095.0))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chitrakar_doc::Node;

    /// A head with strands standing out of it, brown on blue, 300 by 240.
    fn hairy() -> (u32, u32, Vec<u8>) {
        let (w, h) = (300u32, 240u32);
        let mut rgba = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let head = (x as f32 - 150.0).hypot(y as f32 - 150.0) < 60.0;
                let strand = x % 12 < 3 && (50..150).contains(&y) && (100..200).contains(&x);
                let grain = ((x * 7919 + y * 104_729) % 7) as u8;
                let c = if head || strand {
                    [90u8, 58, 34]
                } else {
                    [150, 190, 215]
                };
                rgba.extend([c[0] + grain, c[1] + grain, c[2] + grain, 255]);
            }
        }
        (w, h, rgba)
    }

    fn with_hair(at: Transform) -> (Session, NodeId) {
        let mut s = Session::new(400, 320, chitrakar_color::ColorMode::Rgb);
        let (w, h, rgba) = hairy();
        let name = s.doc.add_resource(w, h, rgba);
        let mut node = Node::raster(
            "Head",
            chitrakar_doc::RasterRef {
                resource_id: name,
                width: w,
                height: h,
                corners: None,
                develop: None,
            },
        );
        node.transform = at;
        let id = s.doc.peek_next_id();
        s.apply(Command::AddNode {
            parent: s.doc.root(),
            index: 0,
            node: Box::new(node),
        })
        .unwrap();
        (s, id)
    }

    fn pick_head(s: &mut Session, at: Transform) {
        let round = chitrakar_doc::VectorShape::Ellipse { rx: 60.0, ry: 60.0 };
        let place = at.compose(Transform::translation(90.0, 90.0));
        s.pick_region(round, place, "replace").unwrap();
    }

    const NEAR: MatteView = MatteView {
        zoom: 1.0,
        origin: [0.0, 0.0],
        size: [400, 320],
    };

    /// From a selection to each of the three ways out, on a photograph moved
    /// and scaled: the strands come with it, the ground between does not, and
    /// each is one step.
    #[test]
    fn a_selection_is_worked_on_and_handed_back_each_way() {
        let at = Transform {
            a: 1.25,
            d: 1.25,
            e: 10.0,
            f: 6.0,
            ..Transform::default()
        };
        let edge = MatteEdge {
            radius: 45.0,
            clean: 1.0,
            ..MatteEdge::default()
        };
        let strand = on(at, [145.5, 80.0]);
        let gap = on(at, [150.5, 80.0]);
        for to in ["selection", "mask", "layer"] {
            let (mut s, id) = with_hair(at);
            pick_head(&mut s, at);
            let steps = s.undo.len();
            let info = s.matte_begin(None).unwrap();
            assert_eq!((info.layer, info.picture), (Some(id.0), true));
            s.matte_try(edge, NEAR).unwrap();
            let on = s.matte_finish(edge, to).unwrap().unwrap();
            assert_eq!(s.undo.len(), steps + 1, "{to}: one step");
            assert!(s.matting.is_none());
            if to == "selection" {
                assert!(s.selection_covers(strand[0], strand[1]));
                assert!(!s.selection_covers(gap[0], gap[1]));
            } else {
                assert!(s.doc.selection().is_none());
                assert_eq!(on == id, to == "mask");
                assert_eq!(s.doc.node(id).unwrap().visible, to == "mask");
                let page = s.render_scaled(1.0, None).unwrap();
                let a = |p: [f32; 2]| page.pixels[p[1] as usize * 400 + p[0] as usize].a;
                assert!(a(strand) > 0.6, "{to}: {} on a strand", a(strand));
                assert!(a(gap) < 0.2, "{to}: {} beside it", a(gap));
            }
            s.undo().unwrap();
            assert!(s.doc.node(id).unwrap().mask.is_none() && s.doc.selection().is_some());
            assert!(s.doc.node(id).unwrap().visible);
        }
    }

    /// Cancelled, nothing is as it was not, whatever was tried.
    #[test]
    fn a_window_closed_leaves_the_document_alone() {
        let at = Transform::default();
        let (mut s, id) = with_hair(at);
        pick_head(&mut s, at);
        let was = serde_json::to_string(&s.doc).unwrap();
        let steps = s.undo.len();
        s.matte_begin(Some(id)).unwrap();
        s.matte_press(MatteBrush::Edge, [150.0, 70.0], 20.0);
        s.matte_drag([190.0, 70.0]);
        for clean in [0.0, 1.0] {
            let edge = MatteEdge {
                radius: 10.0,
                clean,
                ..MatteEdge::default()
            };
            s.matte_try(edge, NEAR).unwrap();
        }
        s.matte_end();
        assert_eq!(serde_json::to_string(&s.doc).unwrap(), was);
        assert_eq!(s.undo.len(), steps);
    }

    /// The brushes: kept where one says so, let go where the other does, hair
    /// found under the edge brush, and each stroke taken back and laid again.
    #[test]
    fn strokes_keep_drop_and_find_and_are_undone() {
        let at = Transform::default();
        let (mut s, id) = with_hair(at);
        pick_head(&mut s, at);
        s.matte_begin(Some(id)).unwrap();
        let edge = MatteEdge::default();
        let see = |s: &mut Session, x: usize, y: usize| {
            let out = s
                .matte_view(edge, "mask", 1.0, (false, false), NEAR)
                .unwrap();
            out[(y * 400 + x) * 4]
        };
        assert_eq!((see(&mut s, 150, 150), see(&mut s, 145, 70)), (255, 0));
        s.matte_press(MatteBrush::Keep, [30.0, 200.0], 10.0);
        s.matte_drag([60.0, 200.0]);
        assert_eq!((see(&mut s, 45, 200), see(&mut s, 45, 215)), (255, 0));
        s.matte_press(MatteBrush::Drop, [45.0, 200.0], 5.0);
        assert_eq!((see(&mut s, 45, 200), see(&mut s, 33, 200)), (0, 255));
        s.matte_press(MatteBrush::Edge, [110.0, 75.0], 28.0);
        s.matte_drag([190.0, 75.0]);
        let (hair, gap) = (see(&mut s, 145, 70), see(&mut s, 150, 70));
        assert!(hair > 200 && gap < 30, "{hair} {gap}");
        assert!(s.matte_undo());
        assert_eq!(see(&mut s, 145, 70), 0);
        assert!(s.matte_redo() && !s.matte_redo());
        assert_eq!(see(&mut s, 145, 70), hair);
        assert_eq!(s.matte_strokes(), [3, 0]);
        // As it was before the window.
        let first = s
            .matte_view(edge, "mask", 1.0, (true, false), NEAR)
            .unwrap();
        assert_eq!(first[(200 * 400 + 45) * 4], 0);
    }

    /// OK hands back what was shown, the edge brush's hair with it where the
    /// stroke stands beside the piece; and hair is looked for over a fiftieth
    /// of the photograph at first.
    #[test]
    fn what_was_shown_is_what_is_handed_back() {
        let at = Transform::default();
        let (mut s, id) = with_hair(at);
        pick_head(&mut s, at);
        let info = s.matte_begin(Some(id)).unwrap();
        assert_eq!(info.hair, 6.0);
        s.matte_press(MatteBrush::Edge, [110.0, 75.0], 28.0);
        s.matte_drag([190.0, 75.0]);
        let edge = MatteEdge::default();
        let shown = s
            .matte_view(edge, "mask", 1.0, (false, false), NEAR)
            .unwrap();
        s.matte_finish(edge, "mask").unwrap();
        let page = s.render_scaled(1.0, None).unwrap();
        for y in 0..240usize {
            for x in 0..300usize {
                let (had, has) = (
                    shown[(y * 400 + x) * 4] as f32,
                    page.pixels[y * 400 + x].a * 255.0,
                );
                assert!(
                    (had - has).abs() < 3.0,
                    "{had} shown, {has} given at {x},{y}"
                );
            }
        }
    }

    /// A turned photograph's own border is as soft under the mask it is given
    /// as it was without one.
    #[test]
    fn a_mask_given_leaves_a_turned_border_soft() {
        let (sin, cos) = 0.1f32.sin_cos();
        let at = Transform {
            a: cos,
            b: sin,
            c: -sin,
            d: cos,
            e: 60.0,
            f: 20.0,
        };
        let (mut s, id) = with_hair(at);
        let bare = s.render_scaled(1.0, None).unwrap();
        let all = chitrakar_doc::VectorShape::Rect {
            width: 400.0,
            height: 320.0,
            radius: 0.0,
        };
        s.pick_region(all, Transform::default(), "replace").unwrap();
        s.matte_begin(Some(id)).unwrap();
        s.matte_finish(MatteEdge::default(), "mask").unwrap();
        let worn = s.render_scaled(1.0, None).unwrap();
        for (i, (a, b)) in bare.pixels.iter().zip(&worn.pixels).enumerate() {
            assert!(
                (a.a - b.a).abs() < 0.02,
                "{} without, {} with, at {},{}",
                a.a,
                b.a,
                i % 400,
                i / 400
            );
        }
    }

    /// A page of several things and no photograph picked is worked from as it
    /// is drawn, and a mask already worn is taken up where nothing is picked.
    #[test]
    fn a_page_and_a_mask_are_taken_up_too() {
        let at = Transform::default();
        let (mut s, id) = with_hair(at);
        s.duplicate_node(id).unwrap();
        assert!(s.matte_begin(None).is_err(), "nothing picked");
        pick_head(&mut s, at);
        let info = s.matte_begin(None).unwrap();
        assert!(!info.picture && info.layer.is_none());
        assert!(s.matte_finish(MatteEdge::default(), "mask").is_err());
        s.matte_finish(MatteEdge::default(), "selection").unwrap();
        s.mask_from_selection(id, false).unwrap();
        s.apply(Command::SetSelection { selection: None }).unwrap();
        let info = s.matte_begin(Some(id)).unwrap();
        assert!(info.picture && !info.selection);
        let edge = MatteEdge {
            invert: true,
            ..MatteEdge::default()
        };
        s.matte_finish(edge, "mask").unwrap();
        s.pick_layer_mask(id, "replace").unwrap();
        assert!(s.selection_covers(20.0, 20.0) && !s.selection_covers(150.0, 150.0));
    }
}
