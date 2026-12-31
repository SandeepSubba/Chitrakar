//! Reading a Photoshop file (PSD, and the large-document PSB) as layers.
//!
//! Written here rather than taken from a crate: the one there is reads
//! 8 bits only, mistakes CMYK for RGB, and has places it can panic — and a
//! panic in the engine, which runs as WASM, takes the whole editor with
//! it. Every read here is bounds-checked and answers with an error.
//!
//! What comes across: every pixel layer, at its place, with its name
//! (the Unicode one where there is one), its opacity (times its fill),
//! whether it shows, its blend mode, whether it is clipped to the layer
//! under it, and its layer mask — as a mask, still editable, not burnt
//! into the pixels. Groups come across as groups, and adjustment layers
//! and layers' effects as the editor's own (`psd_looks`). Text, smart
//! objects and shapes come across as the pixels Photoshop drew of them,
//! which is what the file keeps for a reader that is not Photoshop. What
//! cannot come across — an effect or a blend mode this editor has no
//! equal of, an adjustment that is only close — is said (`lost`), and Photoshop's own picture
//! of the whole file comes in beside the layers, hidden, so that nothing
//! is silently different.
//!
//! Depths 1, 8, 16 and 32 bits; RGB, grey, CMYK, Lab, indexed, bitmap,
//! duotone (as its grey) and multichannel (its first channels);
//! uncompressed, run-length, and ZIP with and without prediction; an
//! embedded colour profile honoured as a photograph's is.

use crate::psd_looks;
use crate::CodecError;
use chitrakar_doc::{Adjustment, BlendMode, Effect};

/// Whether the bytes are a Photoshop file.
pub fn is_psd(b: &[u8]) -> bool {
    b.len() >= 6 && &b[..4] == b"8BPS" && matches!(b[4..6], [0, 1] | [0, 2])
}

/// A Photoshop file, read.
#[derive(Debug)]
pub struct PsdFile {
    pub width: u32,
    pub height: u32,
    /// Bottom first, as the editor stacks them.
    pub items: Vec<PsdItem>,
    /// Photoshop's picture of the whole file, 8-bit sRGB, when it keeps
    /// one (it almost always does).
    pub composite: Option<Vec<u8>>,
    /// What could not come across, in words, one entry each.
    pub lost: Vec<String>,
}

#[derive(Debug)]
pub enum PsdItem {
    Pixels(PsdPixels),
    Group {
        name: String,
        visible: bool,
        opacity: f32,
        blend: BlendMode,
        /// A group mask, which cuts everything the group holds.
        mask: Option<PsdMask>,
        /// Clipped to the layer under it, as a layer can be.
        clipped: bool,
        /// Photoshop's Pass Through: what is in it blends with what is
        /// under it. Settled once the whole tree is read (`settle_passes`).
        passes: bool,
        effects: Vec<Effect>,
        /// Bottom first.
        children: Vec<PsdItem>,
    },
}

#[derive(Debug)]
pub struct PsdPixels {
    pub name: String,
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
    /// 8-bit sRGB, straight alpha.
    pub rgba: Vec<u8>,
    pub opacity: f32,
    pub visible: bool,
    pub blend: BlendMode,
    pub clipped: bool,
    pub mask: Option<PsdMask>,
    pub effects: Vec<Effect>,
    /// An adjustment layer, which has no pixels and is this instead.
    pub adjustment: Option<Adjustment>,
}

impl PsdFile {
    /// Whether any layer in it goes on past the file's own canvas, where
    /// Photoshop shows nothing of it.
    pub fn runs_over(&self) -> bool {
        fn over(items: &[PsdItem], w: i64, h: i64) -> bool {
            items.iter().any(|item| match item {
                PsdItem::Pixels(p) => {
                    let (x, y) = (i64::from(p.left), i64::from(p.top));
                    x < 0 || y < 0 || x + i64::from(p.width) > w || y + i64::from(p.height) > h
                }
                PsdItem::Group { children, .. } => over(children, w, h),
            })
        }
        over(&self.items, i64::from(self.width), i64::from(self.height))
    }
}

/// A layer mask, as the editor's raster masks read one: grey whose
/// luminance in linear light is the coverage, over a rectangle of the
/// document, nothing outside it.
#[derive(Debug, Clone)]
pub struct PsdMask {
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    /// Photoshop's Feather, in pixels.
    pub feather: f32,
    /// Turned inside out: whole outside its rectangle.
    pub invert: bool,
}

fn bad(what: impl std::fmt::Display) -> CodecError {
    CodecError::Format(format!("Photoshop file: {what}"))
}

/// A cursor that answers running off the end with an error.
struct R<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> R<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], CodecError> {
        let end = self
            .p
            .checked_add(n)
            .filter(|&e| e <= self.b.len())
            .ok_or_else(|| bad("ends early"))?;
        let s = &self.b[self.p..end];
        self.p = end;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8, CodecError> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, CodecError> {
        let s = self.take(2)?;
        Ok(u16::from_be_bytes([s[0], s[1]]))
    }
    fn i16(&mut self) -> Result<i16, CodecError> {
        Ok(self.u16()? as i16)
    }
    fn u32(&mut self) -> Result<u32, CodecError> {
        let s = self.take(4)?;
        Ok(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
    }
    fn i32(&mut self) -> Result<i32, CodecError> {
        Ok(self.u32()? as i32)
    }
    fn u64(&mut self) -> Result<u64, CodecError> {
        let s = self.take(8)?;
        Ok(u64::from_be_bytes(s.try_into().unwrap_or([0; 8])))
    }
    /// A length that is 8 bytes in a PSB and 4 in a PSD.
    fn len(&mut self, big: bool) -> Result<usize, CodecError> {
        let n = if big { self.u64()? } else { self.u32()? as u64 };
        usize::try_from(n).map_err(|_| bad("a length past what can be held"))
    }
    fn sub(&mut self, n: usize) -> Result<R<'a>, CodecError> {
        Ok(R {
            b: self.take(n)?,
            p: 0,
        })
    }
    fn left(&self) -> usize {
        self.b.len() - self.p
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    Bitmap,
    Grey,
    Indexed,
    Rgb,
    Cmyk,
    Multichannel,
    Duotone,
    Lab,
}

struct Header {
    big: bool,
    channels: usize,
    width: u32,
    height: u32,
    depth: u16,
    mode: Mode,
}

/// Read a Photoshop file into its layers.
pub fn read_psd(bytes: &[u8]) -> Result<PsdFile, CodecError> {
    if !is_psd(bytes) {
        return Err(bad("not a Photoshop file"));
    }
    let mut r = R { b: bytes, p: 4 };
    let big = r.u16()? == 2;
    r.take(6)?;
    let channels = r.u16()? as usize;
    let height = r.u32()?;
    let width = r.u32()?;
    let depth = r.u16()?;
    let mode = match r.u16()? {
        0 => Mode::Bitmap,
        1 => Mode::Grey,
        2 => Mode::Indexed,
        3 => Mode::Rgb,
        4 => Mode::Cmyk,
        7 => Mode::Multichannel,
        8 => Mode::Duotone,
        9 => Mode::Lab,
        m => return Err(bad(format!("colour mode {m} is not read"))),
    };
    if !matches!(depth, 1 | 8 | 16 | 32) {
        return Err(bad(format!("{depth} bits a channel are not read")));
    }
    // Photoshop keeps from one to 56 channels. A header saying 65535, on
    // a page thirty thousand tall, asked for room for two billion row
    // lengths before a byte of them was read, and stopped the engine.
    if !(1..=56).contains(&channels) {
        return Err(bad(format!(
            "it says it has {channels} channels, where a Photoshop file has from 1 to 56"
        )));
    }
    // The page a PSD opens as is a page like any other, held to what a
    // page may be. A header said 20000 square and the reading set it
    // aside, which stopped the engine for good.
    if width == 0 || height == 0 {
        return Err(bad(format!(
            "its page is {width} × {height}, which has nothing on it"
        )));
    }
    if (width as u64 * height as u64) > chitrakar_doc::MAX_CANVAS_PIXELS {
        return Err(bad(format!(
            "its page is {width} × {height}, more than the {} megapixels a page can be",
            chitrakar_doc::MAX_CANVAS_PIXELS / 1_000_000
        )));
    }
    let h = Header {
        big,
        channels,
        width,
        height,
        depth,
        mode,
    };

    let n = r.u32()? as usize;
    let palette = r.take(n)?.to_vec();
    // Image resources: the colour profile (1039) is the one read.
    let n = r.u32()? as usize;
    let mut res = r.sub(n)?;
    let mut icc: Option<Vec<u8>> = None;
    let mut see_through: Option<usize> = None;
    let mut merged = true;
    let mut light: Option<f32> = None;
    while res.left() >= 12 {
        // Photoshop's own, or ImageReady's and others' written beside them:
        // stopped at the first of those, a file lost its colour profile.
        if !matches!(
            res.take(4)?,
            b"8BIM" | b"MeSa" | b"AgHg" | b"PHUT" | b"DCSR"
        ) {
            break;
        }
        let id = res.u16()?;
        let name_len = res.u8()? as usize;
        res.take(name_len + (name_len + 1) % 2)?;
        let size = res.u32()? as usize;
        let data = res.take(size)?;
        if size % 2 == 1 {
            res.take(1).ok();
        }
        if id == 1039 {
            icc = Some(data.to_vec());
        }
        // The angle the whole file is lit from, which its layers' shadows
        // and bevels say they take.
        if id == 1037 && data.len() >= 4 {
            let angle = i32::from_be_bytes([data[0], data[1], data[2], data[3]]);
            light = Some(angle.clamp(-360, 360) as f32);
        }
        // An indexed file's see-through entry: its pixels came in the
        // palette's colour, an opaque green where nothing was.
        if id == 1047 && data.len() >= 2 {
            see_through = Some(u16::from_be_bytes([data[0], data[1]]) as usize);
        }
        // Whether the picture of the whole at its end is one: saved without
        // "Maximize Compatibility" it is a blank, and was brought in as what
        // Photoshop drew.
        if id == 1057 && data.get(4) == Some(&0) {
            merged = false;
        }
    }
    let mut colour = Colour::new(&h, &palette, icc.as_deref());
    colour.see_through = see_through.filter(|_| h.mode == Mode::Indexed);

    let n = r.len(big)?;
    let mut lm = r.sub(n)?;
    let mut lost: Vec<String> = Vec::new();
    let mut items = Vec::new();
    // Whether Photoshop's picture of the whole file is transparent: said
    // by a layer count below nought. A flat file's channels past the
    // colour are saved selections, and taken as transparency they cut
    // the picture away outside the selection.
    let mut merged_alpha = false;
    let says_alpha = |r: &R| r.left() >= 2 && i16::from_be_bytes([r.b[r.p], r.b[r.p + 1]]) < 0;
    if lm.left() > 0 {
        let n = lm.len(big)?;
        let mut info = lm.sub(n)?;
        if info.left() > 0 {
            merged_alpha |= says_alpha(&info);
            items = read_layers(&mut info, &h, &colour, light, &mut lost)?;
        }
        // 16- and 32-bit files keep their layers in a block at the end of
        // the section — and may keep a placeholder list where an 8-bit
        // file keeps its own — so a block found there is the file's.
        let n = lm.u32().unwrap_or(0) as usize;
        lm.take(n).ok();
        while lm.left() >= 12 {
            let sig = lm.take(4)?;
            if sig != b"8BIM" && sig != b"8B64" {
                break;
            }
            let key: [u8; 4] = lm.take(4)?.try_into().unwrap_or([0; 4]);
            let wide = big && wide_key(&key);
            let n = if wide {
                lm.len(true)?
            } else {
                lm.u32()? as usize
            };
            let mut block = lm.sub(n)?;
            while lm.left() > 0 && lm.p % 4 != 0 && lm.b[lm.p] == 0 {
                lm.p += 1;
            }
            if matches!(&key, b"Lr16" | b"Lr32" | b"Layr") {
                merged_alpha |= says_alpha(&block);
                let mut said = Vec::new();
                items = read_layers(&mut block, &h, &colour, light, &mut said)?;
                lost = said;
            }
        }
    }

    // Photoshop's own picture of the whole file.
    let composite = read_merged(&mut r, &h, &colour, merged_alpha).ok();
    if items.is_empty() {
        if let Some(px) = &composite {
            items.push(PsdItem::Pixels(PsdPixels {
                name: "Background".into(),
                left: 0,
                top: 0,
                width,
                height,
                rgba: px.clone(),
                opacity: 1.0,
                visible: true,
                blend: BlendMode::Normal,
                clipped: false,
                mask: None,
                effects: Vec::new(),
                adjustment: None,
            }));
        } else {
            return Err(bad("holds no picture that could be read"));
        }
    }
    Ok(PsdFile {
        width,
        height,
        items,
        composite: composite.filter(|_| merged),
        lost,
    })
}

/// A layer record's place in the stack: a group opening or closing, or
/// a layer of pixels.
#[derive(Clone)]
enum Section {
    Pixels,
    Opens,
    Closes,
}

#[derive(Clone)]
struct Record {
    name: String,
    top: i32,
    left: i32,
    bottom: i32,
    right: i32,
    channels: Vec<(i16, usize)>,
    blend: Option<BlendMode>,
    blend_key: [u8; 4],
    opacity: f32,
    /// Its Fill, which is folded into `opacity` here, and its opacity
    /// without it.
    fill: f32,
    whole: f32,
    /// Whether Photoshop blends what is clipped to it as one group in
    /// its mode (`clbl`, on unless the file says otherwise).
    clips_as_group: bool,
    clipped: bool,
    visible: bool,
    section: Section,
    mask: Option<(i32, i32, i32, i32, u8, bool)>,
    /// The second box, for channel -3, when the layer has a vector mask too.
    real_mask: Option<(i32, i32, i32, i32, u8, bool)>,
    /// A mask whose box was too large to hold, and so was let go of.
    mask_lost: Option<&'static str>,
    /// Whether its "Blend If" ranges hide any of it (not carried).
    blend_if: bool,
    /// Whether it is kept out of some of the page's channels.
    held_channels: bool,
    /// An adjustment layer: what Photoshop calls it, and what it is here,
    /// where it is anything.
    adjustment: Option<(&'static str, Option<psd_looks::Read>)>,
    /// Whether it wears effects, and those there are here for.
    effects: bool,
    worn: Option<psd_looks::Effects>,
    /// Its words are text, which come in as the pixels they were drawn in.
    text: bool,
    /// Whether it is a fill, or a shape, which is one cut to a path: its
    /// pixels are what it draws, path and border and all.
    fills: bool,
    /// A shape or a fill: kept as a drawing, its pixels possibly not at all.
    drawn: bool,
    /// The pixel mask's Density (1 is all of it) and Feather (pixels).
    density: f32,
    feather: f32,
    /// A vector mask, drawn into the pixel mask on the way in.
    vector: Option<VectorMask>,
    /// A group that is an artboard (said: it comes in as a plain group).
    artboard: bool,
}

/// The tagged blocks whose length a PSB says in eight bytes rather than
/// four: Adobe's list, and those other readers have met in files (a
/// shape's links and paths, a smart object's, an artboard's).
fn wide_key(key: &[u8; 4]) -> bool {
    matches!(
        key,
        b"Lr16"
            | b"Lr32"
            | b"Layr"
            | b"LMsk"
            | b"Mt16"
            | b"Mt32"
            | b"Mtrn"
            | b"Alph"
            | b"FMsk"
            | b"lnk2"
            | b"lnk3"
            | b"lnkE"
            | b"FEid"
            | b"FXid"
            | b"FELS"
            | b"PxSD"
            | b"cinf"
            | b"pths"
            | b"extd"
            | b"extn"
            | b"artd"
    )
}

/// A vector mask: its subpaths, each with how it combines with those
/// before it and a run of knots (the control point coming in, the
/// anchor, the control point going out, as x and y in fractions of the
/// page); whether it is inverted; its own Density and Feather.
#[derive(Clone)]
struct VectorMask {
    paths: Vec<(i16, Vec<[f64; 6]>)>,
    invert: bool,
    density: f32,
    feather: f32,
}

impl VectorMask {
    /// Read from a `vmsk` or `vsms` block; `None` when it is switched off
    /// or says nothing.
    fn read(d: &mut R) -> Option<VectorMask> {
        if d.u32().ok()? != 3 {
            return None;
        }
        let flags = d.u32().ok()?;
        if flags & 4 != 0 {
            return None;
        }
        let mut paths: Vec<(i16, Vec<[f64; 6]>)> = Vec::new();
        // The initial fill record: whether the mask starts out showing
        // everything, which with no path is Reveal All and without it
        // Hide All.
        let mut reveal = false;
        let fixed =
            |b: &[u8]| i32::from_be_bytes([b[0], b[1], b[2], b[3]]) as f64 / (1 << 24) as f64;
        while d.left() >= 26 {
            let rec = d.take(26).ok()?;
            match u16::from_be_bytes([rec[0], rec[1]]) {
                // A subpath's length record carries, after its count, how
                // it combines with those before it (CS6 on; -1 before).
                0 | 3 => paths.push((i16::from_be_bytes([rec[4], rec[5]]), Vec::new())),
                1 | 2 | 4 | 5 => {
                    let p = &rec[2..];
                    // Each point is y, then x.
                    let knot = [
                        fixed(&p[4..8]),
                        fixed(&p[0..4]),
                        fixed(&p[12..16]),
                        fixed(&p[8..12]),
                        fixed(&p[20..24]),
                        fixed(&p[16..20]),
                    ];
                    if let Some((_, path)) = paths.last_mut() {
                        path.push(knot);
                    }
                }
                8 => reveal = u16::from_be_bytes([rec[2], rec[3]]) != 0,
                _ => {}
            }
        }
        paths.retain(|(_, p)| p.len() >= 2);
        // No path: Reveal All is no mask at all, and Hide All a mask of
        // nothing (no paths, filled from nothing) — read as no mask, it
        // showed the whole layer.
        if paths.is_empty() && reveal {
            return None;
        }
        Some(VectorMask {
            paths,
            invert: flags & 1 != 0,
            density: 1.0,
            feather: 0.0,
        })
    }

    /// How much of each pixel of a box the mask shows. The subpaths are
    /// read as shapes: one that says how it combines begins a shape, and
    /// each after it saying -1 is part of that shape (the hole in a ring,
    /// the inside of a letter), filled with it even-odd. Each shape is
    /// combined with those before it as it says — added, taken away,
    /// overlapped, or either but not both — from nothing, except that a
    /// first shape taking away or overlapping starts from everything (a
    /// lone Subtract shows all but the shape). A file from before shapes
    /// said how (every one -1) fills them all even-odd, as Photoshop's
    /// classic paths are. Then inverted and its density laid on, as the
    /// file says. Each -1 read as a shape of its own, a ring came in a
    /// filled square; a first Subtract hid the whole layer.
    fn coverage(&self, page: (f64, f64), x0: i32, y0: i32, w: usize, h: usize) -> Vec<f32> {
        let mut out = if self.paths.iter().all(|(op, _)| *op < 0) {
            let all: Vec<&[[f64; 6]]> = self.paths.iter().map(|(_, p)| p.as_slice()).collect();
            if all.is_empty() {
                vec![0f32; w * h]
            } else {
                fill_knots(&all, page, x0, y0, w, h)
            }
        } else {
            let mut shapes: Vec<(i16, Vec<&[[f64; 6]]>)> = Vec::new();
            for (op, path) in &self.paths {
                match shapes.last_mut() {
                    Some((_, parts)) if *op == -1 => parts.push(path.as_slice()),
                    _ => shapes.push((*op, vec![path.as_slice()])),
                }
            }
            let mut acc = vec![0f32; w * h];
            for (k, (op, parts)) in shapes.iter().enumerate() {
                if k == 0 && matches!(op, 2 | 3) {
                    acc.iter_mut().for_each(|a| *a = 1.0);
                }
                let c = fill_knots(parts, page, x0, y0, w, h);
                for (a, c) in acc.iter_mut().zip(c) {
                    *a = match op {
                        2 => *a * (1.0 - c),
                        3 => *a * c,
                        0 => *a + c - 2.0 * *a * c,
                        _ => *a + c - *a * c,
                    };
                }
            }
            acc
        };
        for v in &mut out {
            *v = v.clamp(0.0, 1.0);
            if self.invert {
                *v = 1.0 - *v;
            }
            if self.density < 1.0 {
                *v = 1.0 - self.density * (1.0 - *v);
            }
        }
        out
    }
}

/// Subpaths' knots filled even-odd over a box: exact across, four rows
/// down, the edges reaching each row kept in a table so that a mask of
/// twenty thousand knots asks each row about its own few edges rather
/// than all of them (it took a minute and a half).
fn fill_knots(
    paths: &[&[[f64; 6]]],
    page: (f64, f64),
    x0: i32,
    y0: i32,
    w: usize,
    h: usize,
) -> Vec<f32> {
    let mut edges: Vec<[f64; 4]> = Vec::new();
    for path in paths {
        let mut pts: Vec<[f64; 2]> = Vec::new();
        for i in 0..path.len() {
            let (a, b) = (path[i], path[(i + 1) % path.len()]);
            let p = |k: &[f64; 6], j: usize| [k[j] * page.0, k[j + 1] * page.1];
            let (p0, p1, p2, p3) = (p(&a, 2), p(&a, 4), p(&b, 0), p(&b, 2));
            // As many steps as the curve is pixels long, up to sixteen:
            // a straight side is one.
            let d =
                |a: [f64; 2], b: [f64; 2]| ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt();
            let straight = d(p0, p1) + d(p2, p3) < 1e-9;
            let steps = if straight {
                1
            } else {
                ((d(p0, p1) + d(p1, p2) + d(p2, p3)) / 2.0).clamp(1.0, 16.0) as usize
            };
            for s in 0..steps {
                let t = s as f64 / steps as f64;
                let u = 1.0 - t;
                let c = |j: usize| {
                    u * u * u * p0[j]
                        + 3.0 * u * u * t * p1[j]
                        + 3.0 * u * t * t * p2[j]
                        + t * t * t * p3[j]
                };
                pts.push([c(0), c(1)]);
            }
        }
        for i in 0..pts.len() {
            let (a, b) = (pts[i], pts[(i + 1) % pts.len()]);
            if a[1] != b[1] && a.iter().chain(&b).all(|v| v.is_finite()) {
                edges.push([a[0], a[1], b[0], b[1]]);
            }
        }
    }
    edges.sort_by(|a, b| a[1].min(a[3]).total_cmp(&b[1].min(b[3])));
    let mut out = vec![0f32; w * h];
    let mut xs: Vec<f64> = Vec::new();
    let (mut waiting, mut live) = (0usize, Vec::<usize>::new());
    for row in 0..h {
        let bottom = (y0 as f64) + row as f64 + 1.0;
        while waiting < edges.len() && edges[waiting][1].min(edges[waiting][3]) < bottom {
            live.push(waiting);
            waiting += 1;
        }
        let top = bottom - 1.0;
        live.retain(|&i| edges[i][1].max(edges[i][3]) > top);
        if live.is_empty() {
            continue;
        }
        for sub in 0..4 {
            let y = top + (sub as f64 + 0.5) / 4.0;
            xs.clear();
            for &i in &live {
                let e = &edges[i];
                let (ya, yb) = (e[1].min(e[3]), e[1].max(e[3]));
                if y >= ya && y < yb {
                    xs.push(e[0] + (y - e[1]) / (e[3] - e[1]) * (e[2] - e[0]));
                }
            }
            xs.sort_unstable_by(f64::total_cmp);
            for span in xs.chunks_exact(2) {
                let a = (span[0] - x0 as f64).clamp(0.0, w as f64);
                let b = (span[1] - x0 as f64).clamp(0.0, w as f64);
                if b <= a {
                    continue;
                }
                let line = &mut out[row * w..(row + 1) * w];
                let (ia, ib) = (a.floor() as usize, b.floor() as usize);
                if ia == ib {
                    line[ia.min(w - 1)] += ((b - a) / 4.0) as f32;
                    continue;
                }
                line[ia] += ((ia as f64 + 1.0 - a) / 4.0) as f32;
                for v in &mut line[ia + 1..ib] {
                    *v += 0.25;
                }
                if ib < w {
                    line[ib] += ((b - ib as f64) / 4.0) as f32;
                }
            }
        }
    }
    for v in &mut out {
        *v = v.clamp(0.0, 1.0);
    }
    out
}

/// The most pixels a file's layers may come to, all of them together.
/// Each is held at four bytes a pixel once read, so this is about 1.6
/// gigabytes: what a page can spare beside the surfaces it draws on.
const LAYERS_READ: u64 = 400_000_000;

/// Where a layer's pixel mask is built, before any feather's margin:
/// the layer's box and the mask's own together, and for a group's mask
/// whose default shows, the page as well (a group's record has no box of
/// its own, and Photoshop trims a mask to where it was painted, so the
/// group was hidden everywhere outside its brushed box). `None` where
/// none is built: no mask, one switched off, one without pixels, or an
/// untouched "reveal all" — an empty box showing everywhere, which is
/// no mask at all, and which built from the page's corner to the layer
/// was a page-sized mask for every small layer of a poster.
fn mask_box_of(
    rec: &Record,
    mask: Option<(i32, i32, i32, i32, u8, bool)>,
    page: (i32, i32, i32, i32),
    has_pixels: bool,
) -> Option<(i32, i32, i32, i32)> {
    let (t, l, b, rr, default, off) = mask?;
    if off {
        return None;
    }
    let empty = b <= t || rr <= l;
    if empty && default == 255 {
        return None;
    }
    // An untouched "hide all" has no pixels to read (its channel is
    // empty) and is built all the same, all of it its default: skipped
    // for having none, its layer showed in full.
    if !(has_pixels || (empty && default == 0)) {
        return None;
    }
    // An adjustment layer has no box of its own either, and works on all
    // of the page its mask lets it.
    let group = !matches!(rec.section, Section::Pixels) || rec.adjustment.is_some();
    let (mut x0, mut y0, mut x1, mut y1) = if empty {
        // The layer's own box, and a pixel where it has none (a group's
        // record), so a "hide all" has something to be.
        if rec.right > rec.left && rec.bottom > rec.top {
            (rec.left, rec.top, rec.right, rec.bottom)
        } else {
            (rec.left, rec.top, rec.left + 1, rec.top + 1)
        }
    } else {
        (
            rec.left.min(l),
            rec.top.min(t),
            rec.right.max(rr),
            rec.bottom.max(b),
        )
    };
    if group && (default > 0 || rec.density < 1.0) {
        x0 = x0.min(page.0);
        y0 = y0.min(page.1);
        x1 = x1.max(page.2);
        y1 = y1.max(page.3);
    }
    Some((x0, y0, x1, y1))
}

/// The pixel mask the reader builds for `rec` and where (`mask_box_of`),
/// from which of its channels the file has.
/// A layer's name as it is written without its Unicode one, which files
/// from before Photoshop 5 and many programs' have alone: as UTF-8, which
/// some write there, or else in the letters of an old Mac.
fn plain_name(raw: &[u8]) -> String {
    const MAC: &str = "ÄÅÇÉÑÖÜáàâäãåçéèêëíìîïñóòôöõúùûü†°¢£§•¶ß®©™´¨≠ÆØ∞±≤≥¥µ∂∑∏π∫ªºΩæø¿¡¬√ƒ≈∆«»…\u{a0}ÀÃÕŒœ–—“”‘’÷◊ÿŸ⁄€‹›ﬁﬂ‡·‚„‰ÂÊÁËÈÍÎÏÌÓÔ\u{f8ff}ÒÚÛÙıˆ˜¯˘˙˚¸˝˛ˇ";
    match std::str::from_utf8(raw) {
        Ok(s) => s.to_string(),
        Err(_) => raw
            .iter()
            .map(|&b| match b {
                0..=127 => b as char,
                _ => MAC.chars().nth(b as usize - 128).unwrap_or('?'),
            })
            .collect(),
    }
}

/// The one colour a layer's planes are wherever anything of them shows, by
/// channel, or `None` where they are of more than one.
fn one_colour(planes: &[(i16, Vec<f32>)]) -> Option<Vec<(i16, f32)>> {
    let alpha = planes.iter().find(|(id, _)| *id == -1).map(|(_, p)| p);
    let shows = |i: usize| alpha.is_none_or(|a| a.get(i).is_some_and(|v| *v > 0.5));
    planes
        .iter()
        .filter(|(id, _)| *id >= 0)
        .map(|(id, plane)| {
            let mut seen = (0..plane.len()).filter(|&i| shows(i)).map(|i| plane[i]);
            let first = seen.next()?;
            seen.all(|v| (v - first).abs() < 1.5 / 255.0)
                .then_some((*id, first))
        })
        .collect()
}

fn mask_box(
    rec: &Record,
    page: (i32, i32, i32, i32),
    has_real: bool,
    has_mask: bool,
) -> Option<(i32, i32, i32, i32)> {
    match (rec.real_mask, has_real) {
        (Some(m), true) => mask_box_of(rec, Some(m), page, true),
        _ => mask_box_of(rec, rec.mask, page, has_mask),
    }
}

fn read_layers(
    r: &mut R,
    h: &Header,
    colour: &Colour,
    light: Option<f32>,
    lost: &mut Vec<String>,
) -> Result<Vec<PsdItem>, CodecError> {
    let count = r.i16()?.unsigned_abs() as usize;
    let mut records = Vec::with_capacity(count);
    for _ in 0..count {
        records.push(read_record(r, h.big, light)?);
    }
    // What the layers will come to, asked before any is decoded: a
    // three-megabyte file of a hundred compressed 3000-pixel layers
    // took four gigabytes and a minute to open, and its first frame
    // stopped the engine. The page the editor draws them on needs room
    // of its own, so the layers are held to a part of what there is.
    let side = |a: i32, b: i32| (b as i64 - a as i64).max(0) as u64;
    let pixels_in: u64 = records
        .iter()
        .map(|rec| side(rec.left, rec.right) * side(rec.top, rec.bottom))
        .sum();
    let with_masks: u64 = records
        .iter()
        .map(|rec| {
            let own = side(rec.left, rec.right) * side(rec.top, rec.bottom);
            // Each mask as the reader below will build it (`mask_box`):
            // the one pixel mask it reads, over the layer's box and its
            // own together, the page for a group's that shows outside
            // its box, and none for one that is off, has no pixels, or
            // is an untouched "reveal all". Counted as the page for any
            // that showed, ordinary posters of small layers with
            // untouched masks were refused.
            let page = (0, 0, h.width as i32, h.height as i32);
            let has = |id: i16| rec.channels.iter().any(|c| c.0 == id);
            let area = |(x0, y0, x1, y1): (i32, i32, i32, i32)| side(x0, x1) * side(y0, y1);
            // Grown by the feather's margin where the default shows, as
            // the reader grows it: left out, sixty masks feathered by a
            // thousand pixels stopped the engine.
            let vfeather = rec.vector.as_ref().map_or(0.0, |v| v.feather);
            let margin = (2.0 * rec.feather.max(vfeather)).ceil().min(4000.0) as i32;
            let shows = |m: Option<(i32, i32, i32, i32, u8, bool)>| m.is_some_and(|m| m.4 > 0);
            let pixel = mask_box(rec, page, has(-3), has(-2)).map(|(x0, y0, x1, y1)| {
                let default_shows = if rec.real_mask.is_some() && has(-3) {
                    shows(rec.real_mask)
                } else {
                    shows(rec.mask)
                };
                if default_shows {
                    (x0 - margin, y0 - margin, x1 + margin, y1 + margin)
                } else {
                    (x0, y0, x1, y1)
                }
            });
            let vector = (pixel.is_none() && rec.vector.is_some()).then_some({
                let (x0, y0, x1, y1) =
                    if matches!(rec.section, Section::Pixels) && rec.adjustment.is_none() {
                        (rec.left, rec.top, rec.right, rec.bottom)
                    } else {
                        page
                    };
                (x0 - margin, y0 - margin, x1 + margin, y1 + margin)
            });
            let built = pixel.or(vector).map_or(0, area);
            // A group's mask is the only thing built for it; a layer's
            // is built beside its picture and held with it, twice the
            // cost (measured: forty group masks on an A3 page opened,
            // three page-sized layers with page-sized masks did not).
            let weight = if own == 0 { 1 } else { 2 };
            own + weight * built.min(area(page).max(1) * 4)
        })
        .sum();
    if pixels_in > LAYERS_READ || with_masks > 2 * LAYERS_READ {
        return Err(bad(format!(
            "its layers{} come to {} megapixels, more than the editor can hold at once ({}); merge some in Photoshop, or open a flattened copy",
            if pixels_in > LAYERS_READ { "" } else { " and their masks" },
            pixels_in.max(with_masks / 2) / 1_000_000,
            LAYERS_READ / 1_000_000
        )));
    }
    // The channels' pixels follow every record, in the records' order.
    let mut pixels: Vec<Option<PsdPixels>> = Vec::with_capacity(count);
    let mut group_masks: Vec<Option<PsdMask>> = Vec::with_capacity(count);
    // How much may be laid out past what the layers came with, for shapes
    // seen through a density: each is the size of the page, and thirty small
    // ones on a photograph's were three gigabytes.
    let mut eased_left: u64 = 40_000_000;
    for rec in &records {
        let (w, hh) = (
            (rec.right as i64 - rec.left as i64).max(0) as usize,
            (rec.bottom as i64 - rec.top as i64).max(0) as usize,
        );
        if let Some(why) = rec.mask_lost {
            lost.push(format!("the mask of \"{}\" ({why})", rec.name));
        }
        if rec.blend_if {
            lost.push(format!("the Blend If ranges of \"{}\"", rec.name));
        }
        if rec.held_channels {
            lost.push(format!(
                "the channels \"{}\" is kept out of (it is drawn into them all)",
                rec.name
            ));
        }
        // What reading it takes, beside what is kept: every channel, and its
        // mask, at four bytes a pixel, and the pictures made of the two. Room
        // for it is asked for first, since with layers the size of a poster
        // it is three times what they come to, and running out of it stopped
        // the engine.
        let pixels_of = |id: i16| match id {
            -2 => rec.mask.map_or(0, |m| side(m.1, m.3) * side(m.0, m.2)),
            -3 => rec.real_mask.map_or(0, |m| side(m.1, m.3) * side(m.0, m.2)),
            _ => side(rec.left, rec.right) * side(rec.top, rec.bottom),
        };
        let own = pixels_of(0);
        let page_box = (0, 0, h.width as i32, h.height as i32);
        let has = |id: i16| rec.channels.iter().any(|c| c.0 == id);
        let masked = mask_box(rec, page_box, has(-3), has(-2))
            .map_or(0, |(x0, y0, x1, y1)| side(x0, x1) * side(y0, y1));
        // Asked for in the pieces it is had in: in one, or in gigabytes, a
        // file was refused whose every plane there was room for. The cover
        // is let go of once the mask's picture is made of it, before the
        // layer's own is.
        let mut pieces: Vec<usize> = rec
            .channels
            .iter()
            .map(|c| pixels_of(c.0) as usize * 4)
            .collect();
        pieces.push(masked as usize * 4);
        pieces.push(masked.max(own) as usize * 4);
        const ASKED_PAST: usize = 200_000_000;
        if pieces.iter().sum::<usize>() > ASKED_PAST && !chitrakar_render::can_have_each(&pieces) {
            return Err(bad(
                "there is not enough memory left to read its layers; close what is open, merge some of them in Photoshop, or open a flattened copy",
            ));
        }
        let mut planes: Vec<(i16, Vec<f32>)> = Vec::new();
        for &(id, len) in &rec.channels {
            let mut ch = r.sub(len)?;
            let boxed = match id {
                -2 => rec.mask,
                -3 => rec.real_mask,
                _ => None,
            };
            let (cw, chh) = match (id, boxed) {
                (-2 | -3, Some((t, l, b, rr, _, _))) => (
                    (rr as i64 - l as i64).max(0) as usize,
                    (b as i64 - t as i64).max(0) as usize,
                ),
                (-2 | -3, None) => (0, 0),
                _ => (w, hh),
            };
            if cw == 0 || chh == 0 || ch.left() < 2 {
                continue;
            }
            let compression = ch.u16()?;
            // One channel that will not read costs that channel, not the
            // file: the rest of the layers are still worth having.
            match decode_plane(&mut ch, compression, cw, chh, h.depth, h.big) {
                Ok(plane) => planes.push((id, coverage_plane(id < 0, h.depth, plane))),
                Err(e) => lost.push(format!("a channel of \"{}\" ({e})", rec.name)),
            }
        }
        // A shape whose path has a Feather or a Density of its own: its
        // pixels are the path drawn sharp and whole, and Photoshop softens
        // that as it shows it. Of one colour, it is that colour all over
        // (as far as it can show) and cut to the path as any other layer
        // is; of more, it stays as it is and is said to be.
        let (mut w, mut hh) = (w, hh);
        let laid;
        let mut rec = rec;
        let eased = rec
            .vector
            .as_ref()
            .filter(|v| rec.fills && (v.density < 1.0 || v.feather > 0.01) && w * hh > 0);
        if let Some(v) = eased {
            let reach = (3.0 * v.feather).ceil().min(4000.0) as i32;
            let (l, t, rr, b) = if v.density < 1.0 {
                (0, 0, h.width as i32, h.height as i32)
            } else {
                (
                    rec.left - reach,
                    rec.top - reach,
                    rec.right + reach,
                    rec.bottom + reach,
                )
            };
            let (nw, nh) = ((rr - l).max(0) as usize, (b - t).max(0) as usize);
            // What the path fills has to be all there is of it: a frame with
            // no fill came in as a slab.
            let sharp = VectorMask {
                density: 1.0,
                ..v.clone()
            };
            let one = one_colour(&planes)
                .filter(|_| eased_left >= area(t, l, b, rr))
                .filter(|_| {
                    let page = (h.width as f64, h.height as f64);
                    let path = sharp.coverage(page, rec.left, rec.top, w, hh);
                    let alpha = planes.iter().find(|(id, _)| *id == -1).map(|(_, p)| p);
                    let off = (0..path.len())
                        .filter(|&i| {
                            let a = alpha.map_or(1.0, |a| a.get(i).copied().unwrap_or(0.0));
                            (a - path[i]).abs() > 0.5
                        })
                        .count();
                    off * 50 <= path.len()
                })
                .filter(|_| area(t, l, b, rr) <= chitrakar_doc::MAX_CANVAS_PIXELS)
                .filter(|c| chitrakar_render::can_have_each(&vec![nw * nh * 4; c.len() + 3]));
            match one {
                Some(colour) => {
                    eased_left -= area(t, l, b, rr);
                    planes.retain(|(id, _)| *id < -1);
                    for (id, v) in colour {
                        planes.push((id, vec![v; nw * nh]));
                    }
                    (w, hh) = (nw, nh);
                    laid = Record {
                        left: l,
                        top: t,
                        right: rr,
                        bottom: b,
                        fills: false,
                        ..rec.clone()
                    };
                    rec = &laid;
                }
                None => lost.push(format!(
                    "the feather or density of the path of \"{}\" (it comes in sharp and whole)",
                    rec.name
                )),
            }
        }
        let get = |id: i16| {
            planes
                .iter()
                .find(|(i, _)| *i == id)
                .map(|(_, p)| p.as_slice())
        };
        // The layer's pixel mask: the "real" one when the layer has a
        // vector mask too, else the only one.
        let (mask_box, mask_id) = match (rec.real_mask, get(-3).is_some()) {
            (Some(m), true) => (Some(m), -3),
            _ => (rec.mask, -2),
        };
        let page = (0, 0, h.width as i32, h.height as i32);
        let built_box = mask_box_of(rec, mask_box, page, get(mask_id).is_some());
        // A mask switched off draws nothing in Photoshop either, but it is
        // kept there to be switched on: said, where it went without a word.
        if matches!(mask_box, Some((_, _, _, _, _, true))) && get(mask_id).is_some() {
            lost.push(format!(
                "the switched-off mask of \"{}\" (the layer comes in as it shows, without it)",
                rec.name
            ));
        }
        // How far the mask is softened over: its own feather and the
        // vector mask's, which are laid on the two together here.
        let vfeather = rec.vector.as_ref().map_or(0.0, |v| v.feather);
        let feathered = rec.feather.max(vfeather);
        // Two masks softened each by its own are softened here, before they
        // are laid on one another; the one mask they make is then sharp.
        let each_its_own =
            built_box.is_some() && rec.vector.is_some() && !rec.fills && rec.feather != vfeather;
        let soften = |plane: &mut [f32], w: usize, h: usize, sigma: f32| {
            if each_its_own && sigma > 0.01 && w > 0 && h > 0 {
                chitrakar_render::blur::gaussian_blur_cover(
                    plane,
                    w as u32,
                    chitrakar_render::ClipRect {
                        x0: 0,
                        y0: 0,
                        x1: w as u32,
                        y1: h as u32,
                    },
                    sigma,
                    chitrakar_render::blur::Beyond::Edge,
                );
            }
        };
        // Softened, a mask reads its edge from past it: grown by twice
        // the feather, so that what shows past its box is the mask's
        // default and not the nothing beyond the raster, which faded the
        // layer's own edges.
        let margin = (if each_its_own { 3.0 } else { 2.0 } * feathered)
            .ceil()
            .min(4000.0) as i32;
        // The pixel mask as coverage over its box: the union of the layer
        // and the mask's own, the mask's default where it says nothing.
        let mut cover = match (mask_box, built_box) {
            (Some((t, l, b, rr, default, _)), Some((mut x0, mut y0, mut x1, mut y1))) => {
                if default > 0 || rec.density < 1.0 || each_its_own {
                    (x0, y0, x1, y1) = (x0 - margin, y0 - margin, x1 + margin, y1 + margin);
                }
                // Past the page a mask goes on as it is at the page's edge,
                // which is what Photoshop softens it with there: taken for
                // its default, a mask painted out to the edge let the layer
                // glow along it.
                let on_page = |v: i32, most: u32| {
                    if margin > 0 {
                        v.clamp(0, most as i32 - 1)
                    } else {
                        v
                    }
                };
                let (mw, mh) = ((x1 - x0) as usize, (y1 - y0) as usize);
                let plane = get(mask_id).unwrap_or(&[]);
                let (pw, _) = ((rr - l) as usize, (b - t) as usize);
                let mut out = vec![0f32; mw * mh];
                for y in 0..mh {
                    for x in 0..mw {
                        let (dx, dy) = (
                            on_page(x0 + x as i32, h.width) - l,
                            on_page(y0 + y as i32, h.height) - t,
                        );
                        out[y * mw + x] = if dx >= 0 && dy >= 0 && dx < rr - l && dy < b - t {
                            plane
                                .get(dy as usize * pw + dx as usize)
                                .copied()
                                .unwrap_or(0.0)
                        } else {
                            default as f32 / 255.0
                        };
                    }
                }
                // Density: how much of what the mask hides it hides.
                if rec.density < 1.0 {
                    for v in &mut out {
                        *v = 1.0 - rec.density * (1.0 - v.clamp(0.0, 1.0));
                    }
                }
                soften(&mut out, mw, mh, rec.feather);
                Some((x0, y0, mw, mh, out))
            }
            _ => None,
        };
        // A vector mask cuts the layer as well: drawn over the pixel
        // mask's box, or the layer's own (a group's, the page), and
        // multiplied in.
        // (Not a shape's or a fill's, whose pixels are what its path draws,
        // border and all: cut to the path again, the half of a border
        // outside it was gone, and every soft edge was twice as thin.)
        let drawn_already = rec.fills && matches!(rec.section, Section::Pixels);
        if let (Some(v), false) = (
            &rec.vector,
            matches!(rec.section, Section::Closes) || drawn_already,
        ) {
            let (x0, y0, mw, mh, mut out) = cover.take().unwrap_or_else(|| {
                let (x0, y0, x1, y1) =
                    if matches!(rec.section, Section::Pixels) && rec.adjustment.is_none() {
                        (rec.left, rec.top, rec.right, rec.bottom)
                    } else {
                        (0, 0, h.width as i32, h.height as i32)
                    };
                let (x0, y0, x1, y1) = (x0 - margin, y0 - margin, x1 + margin, y1 + margin);
                let (mw, mh) = ((x1 - x0).max(0) as usize, (y1 - y0).max(0) as usize);
                (x0, y0, mw, mh, vec![1.0; mw * mh])
            });
            if mw > 0 && mh > 0 {
                let mut cut = v.coverage((h.width as f64, h.height as f64), x0, y0, mw, mh);
                soften(&mut cut, mw, mh, vfeather);
                for (o, c) in out.iter_mut().zip(cut) {
                    *o *= c;
                }
                cover = Some((x0, y0, mw, mh, out));
            }
        }
        let mask = cover.map(|(x0, y0, mw, mh, out)| {
            // Coverage is read as linear luminance, so the grey is stored
            // encoded: v of coverage, v again. (Set aside whole first: grown
            // as it is filled, it is twice over in memory at the last.)
            let mut rgba = Vec::with_capacity(out.len() * 4);
            for v in &out {
                let g = chitrakar_color::linear_to_srgb8(v.clamp(0.0, 1.0));
                rgba.extend_from_slice(&[g, g, g, 255]);
            }
            drop(out);
            PsdMask {
                left: x0,
                top: y0,
                width: mw as u32,
                height: mh as u32,
                rgba,
                feather: if each_its_own { 0.0 } else { feathered },
                invert: false,
            }
        });
        // A group's record carries a mask the same way a layer's does,
        // and nothing else of its own.
        if !matches!(rec.section, Section::Pixels) {
            group_masks.push(mask);
            pixels.push(None);
            continue;
        }
        // A layer with nothing in it still is one: what is clipped to it
        // shows nowhere, and its mask and name are its own. Left out, the
        // layer clipped to it clipped to the one below and covered the
        // page — our own export writes an empty layer for one drawing
        // nothing on the page. One clear pixel stands in for it. (A shape
        // kept as a drawing is said as one, below.)
        // An adjustment layer is one with none, and what is clipped to one
        // there is nothing here for goes on to the layer under it.
        if rec.adjustment.is_some() || w == 0 || hh == 0 {
            group_masks.push(None);
            let adjustment = rec.adjustment.as_ref().map(|(_, read)| read.as_ref());
            let comes = match &adjustment {
                Some(read) => read.is_some(),
                None => !rec.drawn,
            };
            pixels.push(comes.then(|| PsdPixels {
                name: rec.name.clone(),
                left: rec.left,
                top: rec.top,
                width: 1,
                height: 1,
                rgba: vec![0; 4],
                effects: Vec::new(),
                adjustment: adjustment.flatten().map(|read| read.adjustment.clone()),
                opacity: rec.opacity,
                visible: rec.visible,
                blend: rec.blend.unwrap_or_default(),
                clipped: rec.clipped,
                mask,
            }));
            continue;
        }
        group_masks.push(None);
        let mut rgba = colour.layer_rgba(&get, w * hh);
        let (mut left, mut top, mut w, mut hh) = (rec.left, rec.top, w, hh);
        // A fill has no edge of its own, but its pixels are kept no further
        // than its mask was painted: softened past there, the mask's fade
        // was cut off half way along the fill's box.
        let grown = area(top, left, rec.bottom, rec.right) as usize
            + 2 * margin as usize * (w + hh + 2 * margin as usize);
        if rec.fills
            && rec.vector.is_none()
            && mask.is_some()
            && margin > 0
            && grown as u64 <= chitrakar_doc::MAX_CANVAS_PIXELS
        {
            let m = margin as usize;
            let (gw, gh) = (w + 2 * m, hh + 2 * m);
            let mut out = Vec::with_capacity(gw * gh * 4);
            for y in 0..gh {
                let row = y.saturating_sub(m).min(hh - 1) * w;
                for x in 0..gw {
                    let i = (row + x.saturating_sub(m).min(w - 1)) * 4;
                    out.extend_from_slice(&rgba[i..i + 4]);
                }
            }
            (rgba, left, top, w, hh) = (out, left - margin, top - margin, gw, gh);
        }
        pixels.push(Some(PsdPixels {
            name: rec.name.clone(),
            left,
            top,
            width: w as u32,
            height: hh as u32,
            rgba,
            opacity: rec.opacity,
            visible: rec.visible,
            blend: rec.blend.unwrap_or_default(),
            clipped: rec.clipped,
            mask,
            effects: rec
                .worn
                .as_ref()
                .map(|w| w.effects.clone())
                .unwrap_or_default(),
            adjustment: None,
        }));
    }

    // Records run bottom to top: a group's closing record comes first
    // (Photoshop's "bounding section divider"), then what is in it, then
    // the record that names it.
    let mut stack: Vec<Vec<PsdItem>> = vec![Vec::new()];
    // The adjustment layers that are only close to what they were, which
    // are said together: a graded photograph has a dozen.
    let mut nearly: Vec<String> = Vec::new();
    // Whether the record above each is clipped to it: a base, which is a
    // layer of pixels not clipped itself. A layer clipped in a chain is
    // not one (what is above it is clipped to the base under it), nor a
    // group's closing record.
    let bases: Vec<bool> = (0..records.len())
        .map(|i| {
            !records[i].clipped
                && matches!(records[i].section, Section::Pixels)
                && records.get(i + 1).is_some_and(|r| r.clipped)
        })
        .collect();
    for (((rec, px), group_mask), base) in
        records.into_iter().zip(pixels).zip(group_masks).zip(bases)
    {
        // What Photoshop does with a clipping group that this does not:
        // said, rather than drawn differently without a word.
        if base && rec.fill < 1.0 {
            lost.push(format!(
                "the Fill of \"{}\", taken as its opacity: what is clipped to it is faded with it",
                rec.name
            ));
        }
        if base
            && rec.clips_as_group
            && !matches!(&rec.blend_key, b"norm" | b"pass")
            && matches!(rec.section, Section::Pixels)
        {
            lost.push(format!(
                "how what is clipped to \"{}\" blends: Photoshop blends it as one in that layer's mode, and here each keeps its own",
                rec.name
            ));
        }
        match &rec.adjustment {
            None => {}
            Some((what, None)) => {
                lost.push(format!("the adjustment layer \"{}\" ({what})", rec.name));
            }
            Some((what, Some(read))) => {
                if let Some(without) = read.without {
                    lost.push(format!(
                        "{without} of the adjustment layer \"{}\" ({what})",
                        rec.name
                    ));
                }
                // (In Lab they work on its own channels, which are not here.)
                if read.close || h.mode == Mode::Lab {
                    nearly.push(rec.name.clone());
                }
            }
        }
        match &rec.worn {
            // (Closing a group says nothing of its own.)
            _ if !rec.effects || matches!(rec.section, Section::Closes) => {}
            None => lost.push(format!("the effects on \"{}\"", rec.name)),
            Some(worn) => {
                if !worn.lost.is_empty() {
                    lost.push(format!(
                        "some of the effects on \"{}\" ({})",
                        rec.name,
                        worn.lost.join(", ")
                    ));
                }
                if rec.fill < 1.0
                    && !worn.effects.is_empty()
                    && !base
                    && px.as_ref().is_none_or(|p| !takes_fill(p))
                {
                    lost.push(format!(
                        "the Fill of \"{}\", taken as its opacity: its effects are faded with it",
                        rec.name
                    ));
                }
            }
        }
        if rec.text {
            lost.push(format!(
                "the text \"{}\", which comes in as a picture of its words",
                rec.name
            ));
        }
        if rec.drawn && px.is_none() && matches!(rec.section, Section::Pixels) {
            lost.push(format!(
                "the shape \"{}\", which the file keeps as a drawing and not as pixels",
                rec.name
            ));
        }
        if rec.blend.is_none() && !matches!(&rec.blend_key, b"pass") {
            lost.push(format!(
                "the blend mode of \"{}\" ({})",
                rec.name,
                String::from_utf8_lossy(&rec.blend_key).trim()
            ));
        }
        if rec.artboard && matches!(rec.section, Section::Opens) {
            lost.push(format!(
                "the artboard \"{}\", which comes in as a plain group: its edges do not clip what is in it, and its background is not drawn",
                rec.name
            ));
        }
        match rec.section {
            Section::Closes => {
                // Nested past what a document holds, said before the
                // groups are built: the building goes as deep as they
                // do, and a thousand ran the engine out of stack.
                if stack.len() >= chitrakar_doc::MAX_DEPTH {
                    return Err(bad(format!(
                        "layers cannot be nested more than {} deep",
                        chitrakar_doc::MAX_DEPTH
                    )));
                }
                stack.push(Vec::new())
            }
            Section::Opens => {
                let children = if stack.len() > 1 {
                    stack.pop().unwrap_or_default()
                } else {
                    Vec::new()
                };
                let group = PsdItem::Group {
                    name: rec.name,
                    visible: rec.visible,
                    opacity: rec.opacity,
                    blend: rec.blend.unwrap_or_default(),
                    mask: group_mask,
                    clipped: rec.clipped,
                    passes: matches!(&rec.blend_key, b"pass"),
                    effects: rec.worn.map(|w| w.effects).unwrap_or_default(),
                    children,
                };
                if let Some(top) = stack.last_mut() {
                    top.push(group);
                }
            }
            Section::Pixels => {
                if let (Some(p), Some(top)) = (px, stack.last_mut()) {
                    top.push(if rec.fill < 1.0 && !base && takes_fill(&p) {
                        filled_by(p, rec.fill, rec.whole)
                    } else {
                        PsdItem::Pixels(p)
                    });
                }
            }
        }
    }
    if !nearly.is_empty() {
        const SAID: usize = 5;
        let more = nearly.len().saturating_sub(SAID);
        nearly.truncate(SAID);
        let names: Vec<String> = nearly.iter().map(|n| format!("\"{n}\"")).collect();
        lost.push(format!(
            "what these adjustment layers do, which is the editor's own now and only close: {}{}",
            names.join(", "),
            if more > 0 {
                format!(" and {more} more")
            } else {
                String::new()
            }
        ));
    }
    // A group opened and never named folds into what holds it.
    while stack.len() > 1 {
        let inner = stack.pop().unwrap_or_default();
        if let Some(top) = stack.last_mut() {
            top.extend(inner);
        }
    }
    let mut items = stack.pop().unwrap_or_default();
    clipped_to_nothing(&mut items, lost);
    settle_passes(&mut items, lost);
    Ok(items)
}

/// The bottom layers of a group (or of the file) clipped to the layer
/// under them have none: Photoshop shows nothing of them. The page draws
/// the bottom one of a run whole, whatever it says, so they come in
/// hidden — shown, a layer the file had nowhere covered the page.
fn clipped_to_nothing(items: &mut [PsdItem], lost: &mut Vec<String>) {
    let mut leading = true;
    for item in items.iter_mut() {
        let (clipped, visible) = match item {
            PsdItem::Pixels(p) => (p.clipped, &mut p.visible),
            PsdItem::Group {
                clipped,
                visible,
                children,
                ..
            } => {
                clipped_to_nothing(children, lost);
                (*clipped, visible)
            }
        };
        leading &= clipped;
        if leading && *visible {
            *visible = false;
            let note = "layers clipped with nothing under them, which Photoshop shows nothing of, come in hidden";
            if !lost.iter().any(|l| l == note) {
                lost.push(note.to_string());
            }
        }
    }
}

/// Pass Through, every Photoshop group's own mode, blends what is in the
/// group with what is under it; a group here is drawn on its own, so a
/// Multiply inside one multiplied nothing. Where the group itself changes
/// nothing — whole, showing, unmasked, clipped to nothing, nothing
/// clipped to it, and its bottom layer not clipped (which in a group
/// clips to nothing, and beside the layers under it would clip to them)
/// — its layers come in without it, which is exactly the same; otherwise
/// the difference is said. Worked over the finished tree, since whether
/// something is clipped to a group is said by the record above it.
fn settle_passes(items: &mut Vec<PsdItem>, lost: &mut Vec<String>) {
    let mut i = 0;
    while i < items.len() {
        let above_clips = matches!(
            items.get(i + 1),
            Some(
                PsdItem::Pixels(PsdPixels { clipped: true, .. })
                    | PsdItem::Group { clipped: true, .. }
            )
        );
        let PsdItem::Group {
            name,
            visible,
            opacity,
            mask,
            clipped,
            passes,
            children,
            effects,
            ..
        } = &mut items[i]
        else {
            i += 1;
            continue;
        };
        settle_passes(children, lost);
        let blended = children.iter().any(|c| match c {
            PsdItem::Pixels(p) => p.blend != BlendMode::Normal || p.adjustment.is_some(),
            PsdItem::Group { blend, .. } => *blend != BlendMode::Normal,
        });
        if !(*passes && blended) {
            i += 1;
            continue;
        }
        let bottom_clipped = matches!(
            children.first(),
            Some(
                PsdItem::Pixels(PsdPixels { clipped: true, .. })
                    | PsdItem::Group { clipped: true, .. }
            )
        );
        // A folder of adjustments alone, faded, masked or put away: each has
        // the folder's opacity, its mask and whether it shows. Kept as a
        // group, which is drawn by itself, they changed nothing at all.
        let alone = effects.is_empty() && !*clipped && !above_clips && !bottom_clipped;
        let adjusts = |c: &PsdItem| {
            matches!(c, PsdItem::Pixels(p) if p.adjustment.is_some()
                && (mask.is_none() || p.mask.is_none()))
        };
        let handed_on = alone && children.iter().all(adjusts);
        let put_away = alone && !*visible && *opacity >= 1.0 && mask.is_none();
        if handed_on || put_away {
            for c in children.iter_mut() {
                match c {
                    PsdItem::Pixels(p) => {
                        p.visible &= *visible;
                        p.opacity *= *opacity;
                        if p.mask.is_none() {
                            p.mask = mask.clone();
                        }
                    }
                    PsdItem::Group { visible: shows, .. } => *shows &= *visible,
                }
            }
            *visible = true;
            *opacity = 1.0;
            *mask = None;
        }
        if *visible
            && *opacity >= 1.0
            && mask.is_none()
            && effects.is_empty()
            && !*clipped
            && !above_clips
            && !bottom_clipped
        {
            lost.push(format!(
                "the group \"{name}\", which lets its layers blend with what is under it: they come in on their own"
            ));
            let inner = std::mem::take(children);
            let n = inner.len();
            items.splice(i..=i, inner);
            i += n;
        } else {
            let adjusting = children
                .iter()
                .any(|c| matches!(c, PsdItem::Pixels(p) if p.adjustment.is_some()));
            lost.push(format!(
                "how the group \"{name}\" lets its layers blend with what is under it: here they blend inside it{}",
                if adjusting {
                    ", and its adjustments change only what is in it"
                } else {
                    ""
                }
            ));
            i += 1;
        }
    }
}

/// Whether a layer's Fill can be kept apart from its effects: one with
/// nothing cutting it that has a colour laid over it whole, which hides what
/// Fill thins, or effects outside its edge.
fn takes_fill(p: &PsdPixels) -> bool {
    p.mask.is_none()
        && p.effects.iter().any(|e| match e {
            Effect::ColorOverlay { opacity, .. } => *opacity > 0.99,
            Effect::DropShadow { .. } | Effect::Outline { .. } => true,
            _ => false,
        })
}

/// A layer whose Fill is less than whole, which thins its pixels and none of
/// its effects: words drawn as an outline alone are a stroke round a Fill of
/// nought. Under a colour laid over it whole, the Fill shows nowhere. With
/// effects outside its edge, those are drawn round the layer with its own
/// shape cut out of them, and what the Fill leaves of the layer over that.
fn filled_by(mut p: PsdPixels, fill: f32, whole: f32) -> PsdItem {
    let covered = |e: &Effect| matches!(e, Effect::ColorOverlay { opacity, .. } if *opacity > 0.99);
    if p.effects.iter().any(covered) {
        p.opacity = whole;
        return PsdItem::Pixels(p);
    }
    let hole = PsdMask {
        left: p.left,
        top: p.top,
        width: p.width,
        height: p.height,
        rgba: p
            .rgba
            .chunks_exact(4)
            .flat_map(|px| {
                let g = chitrakar_color::linear_to_srgb8(px[3] as f32 / 255.0);
                [g, g, g, 255]
            })
            .collect(),
        feather: 0.0,
        invert: true,
    };
    let (name, visible, blend, clipped) = (p.name.clone(), p.visible, p.blend, p.clipped);
    let group = |name: String, visible, opacity, blend, clipped, mask, children| PsdItem::Group {
        name,
        visible,
        opacity,
        blend,
        mask,
        clipped,
        passes: false,
        effects: Vec::new(),
        children,
    };
    let left = (fill > 0.0).then(|| PsdPixels {
        name: name.clone(),
        rgba: p.rgba.clone(),
        effects: Vec::new(),
        opacity: fill,
        visible: true,
        blend: BlendMode::Normal,
        clipped: false,
        mask: None,
        adjustment: None,
        ..p
    });
    p.opacity = 1.0;
    p.visible = true;
    p.blend = BlendMode::Normal;
    p.clipped = false;
    let shape = vec![PsdItem::Pixels(p)];
    match left {
        None => group(name, visible, whole, blend, clipped, Some(hole), shape),
        Some(left) => {
            let round = group(
                format!("{name} effects"),
                true,
                1.0,
                BlendMode::Normal,
                false,
                Some(hole),
                shape,
            );
            group(
                name,
                visible,
                whole,
                blend,
                clipped,
                None,
                vec![round, PsdItem::Pixels(left)],
            )
        }
    }
}

fn read_record(r: &mut R, big: bool, light: Option<f32>) -> Result<Record, CodecError> {
    let top = r.i32()?;
    let left = r.i32()?;
    // One inside out is a layer with nothing in it, which is how Photoshop
    // itself writes some (0, 0, -1, 0 for an empty gradient fill): refused,
    // one such layer cost the whole file.
    let bottom = r.i32()?.max(top);
    let right = r.i32()?.max(left);
    if area(top, left, bottom, right) > chitrakar_doc::MAX_CANVAS_PIXELS {
        return Err(bad("a layer larger than a page can be"));
    }
    let n = r.u16()? as usize;
    let mut channels = Vec::with_capacity(n);
    for _ in 0..n {
        let id = r.i16()?;
        let len = r.len(big)?;
        channels.push((id, len));
    }
    if r.take(4)? != b"8BIM" {
        return Err(bad("a layer record without its signature"));
    }
    let blend_key: [u8; 4] = r.take(4)?.try_into().unwrap_or([0; 4]);
    let opacity = r.u8()? as f32 / 255.0;
    let clipped = r.u8()? != 0;
    let flags = r.u8()?;
    r.u8()?;
    let n = r.u32()? as usize;
    let mut extra = r.sub(n)?;
    // The layer mask.
    let n = extra.u32()? as usize;
    let mut m = extra.sub(n)?;
    let mut real_mask = None;
    // The pixel mask's Density and Feather, then the vector mask's.
    let mut params = [1.0f32, 0.0, 1.0, 0.0];
    let mut rendered = false;
    let mask = if n >= 18 {
        let (t, l, b, rr) = (m.i32()?, m.i32()?, m.i32()?, m.i32()?);
        let default = m.u8()?;
        let mflags = m.u8()?;
        rendered = mflags & 8 != 0;
        // A layer with a vector mask as well keeps a second box: the
        // "real" user mask, whose pixels are channel -3. Its parameters
        // (densities and feathers) come before it by the format's own
        // words, and after it as Photoshop writes it (psd-tools and GIMP
        // read it so): one order is tried, and where it reads a box no
        // layer could have, the other.
        let read_params = |m: &mut R, into: &mut [f32; 4]| {
            if mflags & 0x10 == 0 {
                return;
            }
            let Ok(which) = m.u8() else {
                return;
            };
            for (k, (bit, size)) in [(1u8, 1usize), (2, 8), (4, 1), (8, 8)]
                .into_iter()
                .enumerate()
            {
                if which & bit == 0 {
                    continue;
                }
                let Ok(v) = m.take(size) else {
                    return;
                };
                into[k] = if size == 1 {
                    v[0] as f32 / 255.0
                } else {
                    let f = f64::from_be_bytes(v.try_into().unwrap_or([0; 8]));
                    if f.is_finite() {
                        f.clamp(0.0, 1000.0) as f32
                    } else {
                        0.0
                    }
                };
            }
        };
        let read_real = |m: &mut R| -> Option<(i32, i32, i32, i32, u8, bool)> {
            if m.left() < 18 {
                return None;
            }
            let rflags = m.u8().ok()?;
            let rdefault = m.u8().ok()?;
            let (rt, rl, rb, rr2) = (m.i32().ok()?, m.i32().ok()?, m.i32().ok()?, m.i32().ok()?);
            Some((rt, rl, rb, rr2, rdefault, rflags & 2 != 0))
        };
        let sane = |r: &Option<(i32, i32, i32, i32, u8, bool)>| match r {
            Some((t, l, b, rr, _, _)) => {
                b >= t && rr >= l && area(*t, *l, *b, *rr) <= chitrakar_doc::MAX_CANVAS_PIXELS
            }
            None => true,
        };
        let start = m.p;
        // (Photoshop's own order first, where the layer has the second
        // mask's channel at all: read the other way about, the parameters
        // came out of the box and the box out of the parameters.)
        let boxed_first =
            mflags & 0x10 != 0 && m.left() >= 18 && channels.iter().any(|(id, _)| *id == -3);
        if boxed_first {
            real_mask = read_real(&mut m);
            read_params(&mut m, &mut params);
        } else {
            read_params(&mut m, &mut params);
            real_mask = read_real(&mut m);
        }
        if mflags & 0x10 != 0 && !sane(&real_mask) {
            m.p = start;
            let mut other = [1.0f32, 0.0, 1.0, 0.0];
            let real = if boxed_first {
                read_params(&mut m, &mut other);
                read_real(&mut m)
            } else {
                let real = read_real(&mut m);
                read_params(&mut m, &mut other);
                real
            };
            if sane(&real) {
                real_mask = real;
                params = other;
            }
        }
        Some((t, l, b, rr, default, mflags & 2 != 0))
    } else {
        None
    };
    let [density, feather, vdensity, vfeather] = params;
    // A mask's box is drawn over the union of itself and the layer's: a
    // box a billion pixels out made that union the size of a country,
    // and set it aside. One that cannot be held is let go of, and said.
    let holdable = |m: &Option<(i32, i32, i32, i32, u8, bool)>| match m {
        Some((t, l, b, rr, _, _)) => {
            *b >= *t
                && *rr >= *l
                && area(top.min(*t), left.min(*l), bottom.max(*b), right.max(*rr))
                    <= chitrakar_doc::MAX_CANVAS_PIXELS
        }
        None => true,
    };
    // Said as what it is: a box inside out was "too large to hold".
    let inside_out = |m: &Option<(i32, i32, i32, i32, u8, bool)>| matches!(m, Some((t, l, b, rr, _, _)) if *b < *t || *rr < *l);
    let mask_lost = if inside_out(&mask) || inside_out(&real_mask) {
        Some("its box is inside out")
    } else if !holdable(&mask) || !holdable(&real_mask) {
        Some("too large to hold")
    } else {
        None
    };
    let mask = mask.filter(|_| mask_lost.is_none());
    let real_mask = real_mask.filter(|_| mask_lost.is_none());
    // Blending ranges ("Blend If"): not carried, but said where they do
    // something — a range other than all of it hides part of the layer
    // in Photoshop, and it came in whole without a word. Each range is
    // black low, black high, white low, white high: 0, 0, 255, 255 is all.
    let n = extra.u32()? as usize;
    let ranges = extra.take(n)?;
    let blend_if = ranges.chunks_exact(4).any(|c| c != [0, 0, 255, 255]);
    let n = extra.u8()? as usize;
    let mut name = plain_name(extra.take(n)?);
    let pad = (4 - (n + 1) % 4) % 4;
    extra.take(pad.min(extra.left())).ok();
    let mut section = Section::Pixels;
    let mut fill = 1.0f32;
    let mut adjustment: Option<(&'static str, Option<psd_looks::Read>)> = None;
    let mut effects = false;
    let mut worn: Option<psd_looks::Effects> = None;
    let mut text = false;
    let mut drawn = false;
    let mut fills = false;
    let mut vector = None;
    let mut artboard = false;
    let mut group_blend: Option<[u8; 4]> = None;
    let mut clips_as_group = true;
    let mut held_channels = false;
    while extra.left() >= 12 {
        let sig = extra.take(4)?;
        if sig != b"8BIM" && sig != b"8B64" {
            break;
        }
        let key: [u8; 4] = extra.take(4)?.try_into().unwrap_or([0; 4]);
        // In a PSB some blocks say their length in eight bytes, in a
        // layer's record as much as after the layers: read in four, a
        // group's name and its kind after such a block were lost, and
        // the group came in a picture of one pixel.
        let n = if big && wide_key(&key) {
            extra.len(true)?
        } else {
            extra.u32()? as usize
        };
        let mut d = extra.sub(n.min(extra.left()))?;
        if n % 2 == 1 && extra.left() > 0 {
            extra.p += 1;
        }
        match &key {
            b"luni" => {
                let chars = d.u32().unwrap_or(0) as usize;
                if let Ok(raw) = d.take(chars * 2) {
                    let units: Vec<u16> = raw
                        .chunks_exact(2)
                        .map(|c| u16::from_be_bytes([c[0], c[1]]))
                        .collect();
                    let s = String::from_utf16_lossy(&units);
                    let s = s.trim_end_matches('\0').to_string();
                    if !s.is_empty() {
                        name = s;
                    }
                }
            }
            b"lsct" | b"lsdk" => {
                section = match d.u32().unwrap_or(0) {
                    1 | 2 => Section::Opens,
                    3 => Section::Closes,
                    _ => Section::Pixels,
                };
                if d.left() >= 8 && d.take(4).ok() == Some(b"8BIM") {
                    group_blend = d.take(4).ok().and_then(|k| k.try_into().ok());
                }
            }
            b"iOpa" => fill = d.u8().unwrap_or(255) as f32 / 255.0,
            b"clbl" => clips_as_group = d.u8().unwrap_or(1) != 0,
            // (`lmfx` says those of a layer that wears several of a kind,
            // and `lfx2` beside it the first of each.)
            b"lfx2" | b"lmfx" | b"lfxs" => {
                effects = true;
                if worn.is_none() || &key == b"lmfx" {
                    worn = psd_looks::effects(d.b, light).or(worn);
                }
            }
            b"lrFX" => effects = true,
            b"TySh" | b"tySh" => text = true,
            // Which channels it is not drawn into, where there are any.
            b"brst" => held_channels = n > 0,
            b"vmsk" | b"vsms" => {
                drawn = true;
                if vector.is_none() {
                    vector = VectorMask::read(&mut d);
                }
            }
            b"SoCo" | b"GdFl" | b"PtFl" | b"vscg" => {
                drawn = true;
                fills = true;
            }
            b"vogk" => drawn = true,
            b"artb" | b"artd" | b"abdd" => artboard = true,
            // (`CgEd` says again, and in full, what `brit` says as it was
            // said before CS3; alone, it is nothing Photoshop writes.)
            b"brit" if adjustment.is_some() => {}
            _ => {
                if let Some(what) = psd_looks::named(&key) {
                    let read = psd_looks::adjustment(&key, d.b);
                    let had = adjustment.take().and_then(|(_, read)| read);
                    adjustment = Some((what, read.or(had)));
                }
            }
        }
    }
    let key = group_blend.unwrap_or(blend_key);
    let blend = blend_of(&key);
    // The vector mask drawn out as pixels, which Photoshop writes beside it
    // where it is softened or thinned: it is the one mask, and as a mask of
    // its own it hid all that a thinned one lets through.
    let mask = mask.filter(|_| !(rendered && vector.is_some()));
    Ok(Record {
        name,
        top,
        left,
        bottom,
        right,
        channels,
        blend,
        blend_key: key,
        opacity: opacity * fill,
        fill,
        whole: opacity,
        clips_as_group,
        clipped,
        visible: flags & 2 == 0,
        section,
        mask,
        real_mask,
        mask_lost,
        blend_if,
        held_channels,
        adjustment,
        effects,
        worn,
        text,
        drawn,
        fills,
        density,
        feather,
        vector: vector.map(|mut v| {
            v.density = vdensity;
            v.feather = vfeather;
            v
        }),
        artboard,
    })
}

/// How many pixels a box holds, in 64 bits so no edge can wrap.
fn area(top: i32, left: i32, bottom: i32, right: i32) -> u64 {
    ((right as i64 - left as i64).max(0) as u64) * ((bottom as i64 - top as i64).max(0) as u64)
}

/// Photoshop's blend mode, where the editor has its equal.
pub(crate) fn blend_of(key: &[u8; 4]) -> Option<BlendMode> {
    Some(match key {
        b"norm" | b"pass" => BlendMode::Normal,
        b"mul " => BlendMode::Multiply,
        b"scrn" => BlendMode::Screen,
        b"over" => BlendMode::Overlay,
        b"dark" => BlendMode::Darken,
        b"lite" => BlendMode::Lighten,
        b"div " => BlendMode::ColorDodge,
        b"idiv" => BlendMode::ColorBurn,
        b"hLit" => BlendMode::HardLight,
        b"sLit" => BlendMode::SoftLight,
        b"diff" => BlendMode::Difference,
        b"smud" => BlendMode::Exclusion,
        b"hue " => BlendMode::Hue,
        b"sat " => BlendMode::Saturation,
        b"colr" => BlendMode::Color,
        b"lum " => BlendMode::Luminosity,
        b"lbrn" => BlendMode::LinearBurn,
        b"lddg" => BlendMode::LinearDodge,
        b"vLit" => BlendMode::VividLight,
        b"lLit" => BlendMode::LinearLight,
        b"pLit" => BlendMode::PinLight,
        b"fsub" => BlendMode::Subtract,
        b"fdiv" => BlendMode::Divide,
        b"hMix" => BlendMode::HardMix,
        b"dkCl" => BlendMode::DarkerColor,
        b"lgCl" => BlendMode::LighterColor,
        _ => return None,
    })
}

/// A plane read as `samples` reads it, given back as coverage where it
/// is one — transparency, a mask — rather than colour: a 32-bit file's
/// samples are light and `samples` puts them on the screen's curve,
/// which a coverage is not on, and half transparent came in at 188 of
/// 255, a mask of a half at three quarters.
fn coverage_plane(coverage: bool, depth: u16, plane: Vec<f32>) -> Vec<f32> {
    if !coverage || depth != 32 {
        return plane;
    }
    plane
        .into_iter()
        .map(|v| chitrakar_color::srgb_to_linear(v).clamp(0.0, 1.0))
        .collect()
}

/// One channel's samples, 0..=1, decompressed.
fn decode_plane(
    r: &mut R,
    compression: u16,
    w: usize,
    h: usize,
    depth: u16,
    big: bool,
) -> Result<Vec<f32>, CodecError> {
    let row = (w * depth as usize).div_ceil(8);
    let raw: Vec<u8> = match compression {
        0 => r.take(row * h)?.to_vec(),
        1 => {
            let mut counts = Vec::with_capacity(h);
            for _ in 0..h {
                counts.push(if big {
                    r.u32()? as usize
                } else {
                    r.u16()? as usize
                });
            }
            let mut out = Vec::with_capacity(row * h);
            for n in counts {
                unpackbits(r.take(n)?, row, &mut out)?;
            }
            out
        }
        2 | 3 => {
            use std::io::Read;
            let mut out = Vec::with_capacity(row * h);
            flate2::read::ZlibDecoder::new(r.take(r.left())?)
                .take((row * h) as u64)
                .read_to_end(&mut out)
                .map_err(|e| bad(format!("ZIP: {e}")))?;
            if out.len() < row * h {
                return Err(bad("ZIP data shorter than its channel"));
            }
            if compression == 3 {
                unpredict(&mut out, row, h, depth);
            }
            out
        }
        c => return Err(bad(format!("compression {c} is not read"))),
    };
    samples(&raw, w, h, depth)
}

/// Run-length (PackBits) bytes of one row onto `out`.
fn unpackbits(mut src: &[u8], row: usize, out: &mut Vec<u8>) -> Result<(), CodecError> {
    let start = out.len();
    while out.len() - start < row && !src.is_empty() {
        let n = src[0] as i8;
        src = &src[1..];
        if n >= 0 {
            let k = n as usize + 1;
            let lit = src.get(..k).ok_or_else(|| bad("a run past its row"))?;
            out.extend_from_slice(lit);
            src = &src[k..];
        } else if n != -128 {
            let v = *src.first().ok_or_else(|| bad("a run past its row"))?;
            out.extend(std::iter::repeat_n(v, (1 - n as isize) as usize));
            src = &src[1..];
        }
    }
    out.resize(start + row, 0);
    Ok(())
}

/// ZIP with prediction: each row held as differences along it.
fn unpredict(data: &mut [u8], row: usize, h: usize, depth: u16) {
    for y in 0..h {
        let r = &mut data[y * row..(y + 1) * row];
        match depth {
            16 => {
                let mut prev = 0u16;
                for c in r.chunks_exact_mut(2) {
                    let v = u16::from_be_bytes([c[0], c[1]]).wrapping_add(prev);
                    c.copy_from_slice(&v.to_be_bytes());
                    prev = v;
                }
            }
            32 => {
                for i in 1..r.len() {
                    r[i] = r[i].wrapping_add(r[i - 1]);
                }
                // The bytes of each float were laid out as four planes.
                let w = r.len() / 4;
                let planes = r.to_vec();
                for x in 0..w {
                    for b in 0..4 {
                        r[x * 4 + b] = planes[b * w + x];
                    }
                }
            }
            _ => {
                for i in 1..r.len() {
                    r[i] = r[i].wrapping_add(r[i - 1]);
                }
            }
        }
    }
}

fn samples(raw: &[u8], w: usize, h: usize, depth: u16) -> Result<Vec<f32>, CodecError> {
    let row = (w * depth as usize).div_ceil(8);
    if raw.len() < row * h {
        return Err(bad("a channel shorter than its picture"));
    }
    let mut out = Vec::with_capacity(w * h);
    for y in 0..h {
        let r = &raw[y * row..(y + 1) * row];
        for x in 0..w {
            out.push(match depth {
                1 => {
                    // A set bit is black.
                    if r[x / 8] & (0x80 >> (x % 8)) != 0 {
                        0.0
                    } else {
                        1.0
                    }
                }
                8 => r[x] as f32 / 255.0,
                16 => u16::from_be_bytes([r[x * 2], r[x * 2 + 1]]) as f32 / 65535.0,
                _ => {
                    // 32 bits a channel is light, linear: encoded here so
                    // every depth hands on the same kind of value.
                    let v =
                        f32::from_be_bytes([r[x * 4], r[x * 4 + 1], r[x * 4 + 2], r[x * 4 + 3]]);
                    chitrakar_color::linear_to_srgb(if v.is_finite() {
                        v.clamp(0.0, 1.0)
                    } else {
                        0.0
                    })
                }
            });
        }
    }
    Ok(out)
}

/// Photoshop's picture of the whole file: every channel's plane, one
/// after another, under one compression.
fn read_merged(r: &mut R, h: &Header, colour: &Colour, alpha: bool) -> Result<Vec<u8>, CodecError> {
    let compression = r.u16()?;
    let (w, hh) = (h.width as usize, h.height as usize);
    let n = h.channels.min(5);
    let mut planes: Vec<Vec<f32>> = Vec::with_capacity(n);
    if compression == 1 {
        // The run lengths of every row of every channel come first.
        let mut counts = Vec::with_capacity(h.channels * hh);
        for _ in 0..h.channels * hh {
            counts.push(if h.big {
                r.u32()? as usize
            } else {
                r.u16()? as usize
            });
        }
        let row = (w * h.depth as usize).div_ceil(8);
        for c in 0..n {
            let mut raw = Vec::with_capacity(row * hh);
            for y in 0..hh {
                unpackbits(r.take(counts[c * hh + y])?, row, &mut raw)?;
            }
            planes.push(samples(&raw, w, hh, h.depth)?);
        }
    } else if compression == 0 {
        for _ in 0..n {
            let row = (w * h.depth as usize).div_ceil(8);
            let raw = r.take(row * hh)?;
            planes.push(samples(raw, w, hh, h.depth)?);
        }
    } else {
        // ZIP: all channels in one stream.
        let row = (w * h.depth as usize).div_ceil(8);
        use std::io::Read;
        let mut all = Vec::new();
        flate2::read::ZlibDecoder::new(r.take(r.left())?)
            .take((row * hh * h.channels) as u64)
            .read_to_end(&mut all)
            .map_err(|e| bad(format!("ZIP: {e}")))?;
        for c in 0..n {
            let mut one = all
                .get(c * row * hh..(c + 1) * row * hh)
                .ok_or_else(|| bad("ZIP data shorter than the picture"))?
                .to_vec();
            if compression == 3 {
                unpredict(&mut one, row, hh, h.depth);
            }
            planes.push(samples(&one, w, hh, h.depth)?);
        }
    }
    let alpha_index = match h.mode {
        _ if !alpha => usize::MAX,
        Mode::Rgb | Mode::Lab => 3,
        Mode::Cmyk => 4,
        Mode::Grey | Mode::Duotone => 1,
        _ => usize::MAX,
    };
    if let Some(alpha) = planes.get_mut(alpha_index) {
        *alpha = coverage_plane(true, h.depth, std::mem::take(alpha));
    }
    // Photoshop keeps the merged picture of a see-through document over
    // white; the white is taken back out where it shows, or soft edges
    // came in pale (for RGB and grey, whose white is all of each channel).
    // Only where the file has that channel: one saying its merged
    // picture is see-through with no channel to say where stopped the
    // engine here.
    if let (Some(coverage), true) = (
        planes.get(alpha_index).cloned(),
        h.depth <= 16 && matches!(h.mode, Mode::Rgb | Mode::Grey),
    ) {
        for (c, plane) in planes.iter_mut().enumerate() {
            if c == alpha_index {
                continue;
            }
            for (v, &a) in plane.iter_mut().zip(&coverage) {
                if a > 0.0 && a < 1.0 {
                    *v = ((*v - (1.0 - a)) / a).clamp(0.0, 1.0);
                }
            }
        }
    }
    let get = |id: i16| -> Option<&[f32]> {
        let i = if id == -1 { alpha_index } else { id as usize };
        planes.get(i).map(|p| p.as_slice())
    };
    Ok(colour.layer_rgba(&get, w * hh))
}

/// How the file's channels make a colour.
struct Colour {
    mode: Mode,
    palette: Vec<u8>,
    /// The palette entry that is no colour at all (resource 1047).
    see_through: Option<usize>,
    icc_rgb: Option<Vec<u8>>,
    /// Whether the samples are light (a 32-bit file's): then only the
    /// profile's primaries are taken, not its curve.
    light: bool,
    cmyk: Option<chitrakar_color::cms::CmykCms>,
}

impl Colour {
    fn new(h: &Header, palette: &[u8], icc: Option<&[u8]>) -> Colour {
        Colour {
            mode: h.mode,
            palette: palette.to_vec(),
            see_through: None,
            // A grey file's own grey profile too: its tones, read as sRGB's,
            // came in wrong (`normalize_rgba8_to_srgb` takes either); and
            // an indexed file's, whose palette is in the profile's colours.
            // A 32-bit file's samples are light, taken onto the screen's
            // curve as they are read, whatever its profile's own curve
            // says, as Photoshop reads them: a linear profile's curve put
            // over them as well brightened them twice, so only its
            // primaries are taken — dropped too, a ProPhoto file came in
            // as though it were sRGB.
            icc_rgb: icc
                .filter(|_| matches!(h.mode, Mode::Rgb | Mode::Grey | Mode::Indexed))
                .map(<[u8]>::to_vec),
            light: h.depth == 32,
            cmyk: icc
                .filter(|_| h.mode == Mode::Cmyk)
                .and_then(|p| chitrakar_color::cms::CmykCms::new(p).ok()),
        }
    }

    /// Channels 0.. and -1 (transparency) to 8-bit sRGB, straight alpha.
    fn layer_rgba<'p>(&self, get: &dyn Fn(i16) -> Option<&'p [f32]>, n: usize) -> Vec<u8> {
        let at = |id: i16, i: usize, or: f32| get(id).and_then(|p| p.get(i)).copied().unwrap_or(or);
        let b8 = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        let mut out = vec![0u8; n * 4];
        for i in 0..n {
            let a = at(-1, i, 1.0);
            let px = match self.mode {
                Mode::Rgb => [b8(at(0, i, 0.0)), b8(at(1, i, 0.0)), b8(at(2, i, 0.0))],
                Mode::Grey | Mode::Duotone | Mode::Bitmap => {
                    let g = b8(at(0, i, 0.0));
                    [g, g, g]
                }
                Mode::Multichannel => {
                    let g = b8(at(0, i, 0.0));
                    match (get(1), get(2)) {
                        (Some(_), Some(_)) => [g, b8(at(1, i, 0.0)), b8(at(2, i, 0.0))],
                        _ => [g, g, g],
                    }
                }
                Mode::Indexed => {
                    // The value is the index, read back from 0..=1.
                    let k = (at(0, i, 0.0) * 255.0).round() as usize;
                    let p = |c: usize| self.palette.get(c * 256 + k).copied().unwrap_or(0);
                    [p(0), p(1), p(2)]
                }
                Mode::Cmyk => {
                    // Photoshop keeps CMYK inverted: 1 is no ink.
                    let ink = |c: i16| 1.0 - at(c, i, 1.0);
                    let (c, m, y, k) = (ink(0), ink(1), ink(2), ink(3));
                    match &self.cmyk {
                        Some(t) => {
                            let w = t.to_working(c, m, y, k, 1.0);
                            [
                                chitrakar_color::linear_to_srgb8(w.r),
                                chitrakar_color::linear_to_srgb8(w.g),
                                chitrakar_color::linear_to_srgb8(w.b),
                            ]
                        }
                        None => [
                            b8((1.0 - c) * (1.0 - k)),
                            b8((1.0 - m) * (1.0 - k)),
                            b8((1.0 - y) * (1.0 - k)),
                        ],
                    }
                }
                Mode::Lab => lab_to_srgb8(at(0, i, 0.0), at(1, i, 0.5), at(2, i, 0.5)),
            };
            let a = match self.see_through {
                Some(t) if (at(0, i, 0.0) * 255.0).round() as usize == t => 0.0,
                _ => a,
            };
            out[i * 4..i * 4 + 4].copy_from_slice(&[px[0], px[1], px[2], b8(a)]);
        }
        if let Some(icc) = &self.icc_rgb {
            if self.light {
                chitrakar_color::cms::normalize_light_rgba8_to_srgb(icc, &mut out);
            } else {
                chitrakar_color::cms::normalize_rgba8_to_srgb(icc, &mut out);
            }
        }
        out
    }
}

/// Lab as Photoshop stores it (L 0..=1 for 0..=100, a and b 0..=1 for
/// -128..=127) to sRGB, under D50 adapted to D65.
pub(crate) fn lab_to_srgb8(l: f32, a: f32, b: f32) -> [u8; 3] {
    let (l, a, b) = (l * 100.0, a * 255.0 - 128.0, b * 255.0 - 128.0);
    let fy = (l + 16.0) / 116.0;
    let (fx, fz) = (fy + a / 500.0, fy - b / 200.0);
    let f = |t: f32| {
        if t > 6.0 / 29.0 {
            t * t * t
        } else {
            3.0 * (6.0f32 / 29.0).powi(2) * (t - 4.0 / 29.0)
        }
    };
    // D50 white.
    let (x, y, z) = (0.9642 * f(fx), f(fy), 0.8249 * f(fz));
    // Bradford D50 → D65, then XYZ → linear sRGB, as one matrix.
    let r = 3.134_136 * x - 1.617_386 * y - 0.490_662 * z;
    let g = -0.978_795 * x + 1.916_254 * y + 0.033_443 * z;
    let bl = 0.071_955 * x - 0.228_977 * y + 1.405_386 * z;
    [r, g, bl].map(|v| chitrakar_color::linear_to_srgb8(v.clamp(0.0, 1.0)))
}

impl PsdFile {
    /// The commands that put the file's layers into a document under
    /// `parent` at `index`, numbered on from `first` — and Photoshop's
    /// own picture of the whole, hidden on top, when anything could not
    /// come across.
    pub fn into_commands(
        self,
        doc: &mut chitrakar_doc::Document,
        parent: chitrakar_doc::NodeId,
        index: usize,
        first: chitrakar_doc::NodeId,
    ) -> Vec<chitrakar_doc::Command> {
        use chitrakar_doc::{Command, Mask, MaskKind, Node, NodeId, RasterRef, Transform};
        let mut next = first.0;
        let mut cmds = Vec::new();
        /// A Photoshop mask as one of ours: its grey, where it sits.
        fn raster_mask(doc: &mut chitrakar_doc::Document, m: PsdMask) -> Mask {
            Mask {
                kind: MaskKind::Raster {
                    resource_id: doc.add_resource(m.width, m.height, m.rgba),
                    width: m.width,
                    height: m.height,
                    transform: Transform::translation(m.left as f32, m.top as f32),
                },
                invert: m.invert,
                feather: m.feather,
            }
        }
        fn add(
            item: PsdItem,
            parent: NodeId,
            index: usize,
            doc: &mut chitrakar_doc::Document,
            next: &mut u64,
            cmds: &mut Vec<Command>,
        ) {
            match item {
                PsdItem::Group {
                    name,
                    visible,
                    opacity,
                    blend,
                    mask,
                    clipped,
                    children,
                    effects,
                    ..
                } => {
                    let mut node = Node::group(&name);
                    node.effects = effects;
                    node.visible = visible;
                    node.opacity = opacity;
                    node.blend = blend;
                    node.clipped = clipped;
                    node.mask = mask.map(|m| raster_mask(doc, m));
                    let id = NodeId(*next);
                    *next += 1;
                    cmds.push(Command::AddNode {
                        parent,
                        index,
                        node: Box::new(node),
                    });
                    for (i, child) in children.into_iter().enumerate() {
                        add(child, id, i, doc, next, cmds);
                    }
                }
                PsdItem::Pixels(p) => {
                    let mut node = if let Some(adjustment) = p.adjustment {
                        Node::adjustment(&p.name, adjustment)
                    } else {
                        let resource_id = doc.add_resource(p.width, p.height, p.rgba);
                        let mut node = Node::raster(
                            &p.name,
                            RasterRef {
                                resource_id,
                                width: p.width,
                                height: p.height,
                                corners: None,
                                develop: None,
                            },
                        );
                        node.transform = Transform::translation(p.left as f32, p.top as f32);
                        node
                    };
                    node.effects = p.effects;
                    node.opacity = p.opacity;
                    node.visible = p.visible;
                    node.blend = p.blend;
                    node.clipped = p.clipped;
                    node.mask = p.mask.map(|m| raster_mask(doc, m));
                    *next += 1;
                    cmds.push(Command::AddNode {
                        parent,
                        index,
                        node: Box::new(node),
                    });
                }
            }
        }
        let count = self.items.len();
        for (i, item) in self.items.into_iter().enumerate() {
            add(item, parent, index + i, doc, &mut next, &mut cmds);
        }
        if !self.lost.is_empty() {
            if let Some(px) = self.composite {
                let resource_id = doc.add_resource(self.width, self.height, px);
                let mut node = Node::raster(
                    "As Photoshop drew it",
                    RasterRef {
                        resource_id,
                        width: self.width,
                        height: self.height,
                        corners: None,
                        develop: None,
                    },
                );
                node.visible = false;
                cmds.push(Command::AddNode {
                    parent,
                    index: index + count,
                    node: Box::new(node),
                });
            }
        }
        cmds
    }
}

/// Photoshop files written by hand, for tests here and in the engine:
/// 8-bit RGB, uncompressed or run-length. Not a writer anybody exports
/// with — the editor saves its own format.
#[doc(hidden)]
pub mod sample {

    /// A Photoshop file written by hand: 8-bit RGB, uncompressed, the
    /// layers given bottom first as (name, rect, rgba, blend, extra
    /// blocks), and a composite. Enough of the format to be read back.
    pub struct Layer {
        pub name: &'static str,
        pub rect: [i32; 4], // top, left, bottom, right
        pub rgba: Vec<u8>,
        pub blend: [u8; 4],
        pub opacity: u8,
        pub hidden: bool,
        pub clipped: bool,
        pub section: Option<u32>,
        pub mask: Option<([i32; 4], u8, Vec<u8>)>,
        pub rle: bool,
        /// The mask's parameters (Density, Feather), as written after
        /// its flags: the byte saying which, then the values.
        pub mask_params: Vec<u8>,
        /// Further flags of the mask's (8: drawn from the vector mask).
        pub mask_flags: u8,
        /// The "real" user mask, kept beside a vector mask's: channel -3.
        pub real: Option<([i32; 4], u8, Vec<u8>)>,
        /// Further tagged blocks, written after the name.
        pub blocks: Vec<([u8; 4], Vec<u8>)>,
    }

    pub fn layer(name: &'static str, rect: [i32; 4], rgba: Vec<u8>) -> Layer {
        Layer {
            name,
            rect,
            rgba,
            blend: *b"norm",
            opacity: 255,
            hidden: false,
            clipped: false,
            section: None,
            mask: None,
            rle: false,
            mask_params: Vec::new(),
            mask_flags: 0,
            real: None,
            blocks: Vec::new(),
        }
    }

    fn packbits(row: &[u8]) -> Vec<u8> {
        // Literal runs of up to 128 — valid PackBits, if not the shortest.
        let mut out = Vec::new();
        for chunk in row.chunks(128) {
            out.push((chunk.len() - 1) as u8);
            out.extend_from_slice(chunk);
        }
        out
    }

    pub fn write(width: u32, height: u32, layers: &[Layer], composite: &[u8]) -> Vec<u8> {
        let mut f = Vec::new();
        f.extend_from_slice(b"8BPS");
        f.extend_from_slice(&1u16.to_be_bytes());
        f.extend_from_slice(&[0; 6]);
        f.extend_from_slice(&4u16.to_be_bytes());
        f.extend_from_slice(&height.to_be_bytes());
        f.extend_from_slice(&width.to_be_bytes());
        f.extend_from_slice(&8u16.to_be_bytes());
        f.extend_from_slice(&3u16.to_be_bytes());
        f.extend_from_slice(&0u32.to_be_bytes()); // colour mode data
        f.extend_from_slice(&0u32.to_be_bytes()); // resources
        let mut info = Vec::new();
        info.extend_from_slice(&(layers.len() as i16).to_be_bytes());
        let mut data = Vec::new();
        for l in layers {
            let [t, le, b, r] = l.rect;
            let (w, h) = ((r - le) as usize, (b - t) as usize);
            for v in [t, le, b, r] {
                info.extend_from_slice(&v.to_be_bytes());
            }
            let mut chans: Vec<(i16, Vec<u8>)> = (0..4)
                .map(|c| {
                    let id = if c == 3 { -1 } else { c as i16 };
                    let plane: Vec<u8> = (0..w * h).map(|i| l.rgba[i * 4 + c]).collect();
                    (id, plane)
                })
                .collect();
            if let Some((mr, _, mp)) = &l.mask {
                let _ = mr;
                chans.push((-2, mp.clone()));
            }
            if let Some((_, _, mp)) = &l.real {
                chans.push((-3, mp.clone()));
            }
            info.extend_from_slice(&(chans.len() as u16).to_be_bytes());
            let mut chan_data = Vec::new();
            for (id, plane) in &chans {
                let (cw, ch) = if *id < -1 {
                    let of = if *id == -2 { &l.mask } else { &l.real };
                    let [mt, ml, mb, mrr] = of.as_ref().unwrap().0;
                    ((mrr - ml) as usize, (mb - mt) as usize)
                } else {
                    (w, h)
                };
                let mut d = Vec::new();
                if l.rle && cw > 0 {
                    d.extend_from_slice(&1u16.to_be_bytes());
                    let rows: Vec<Vec<u8>> = plane.chunks(cw).map(packbits).collect();
                    for row in &rows {
                        d.extend_from_slice(&(row.len() as u16).to_be_bytes());
                    }
                    for row in rows {
                        d.extend(row);
                    }
                } else {
                    d.extend_from_slice(&0u16.to_be_bytes());
                    d.extend_from_slice(&plane[..cw * ch]);
                }
                info.extend_from_slice(&id.to_be_bytes());
                info.extend_from_slice(&(d.len() as u32).to_be_bytes());
                chan_data.extend(d);
            }
            info.extend_from_slice(b"8BIM");
            info.extend_from_slice(&l.blend);
            info.push(l.opacity);
            info.push(l.clipped as u8);
            info.push(if l.hidden { 2 } else { 0 });
            info.push(0);
            let mut extra = Vec::new();
            match &l.mask {
                Some((mr, default, _)) => {
                    let params = &l.mask_params;
                    let real = if l.real.is_some() { 18 } else { 0 };
                    extra.extend_from_slice(&(20 + real + params.len() as u32).to_be_bytes());
                    for v in mr {
                        extra.extend_from_slice(&v.to_be_bytes());
                    }
                    extra.push(*default);
                    extra.push(l.mask_flags | if params.is_empty() { 0 } else { 0x10 });
                    // As Photoshop writes it: the box, then the parameters.
                    if let Some((mr, default, _)) = &l.real {
                        extra.push(0);
                        extra.push(*default);
                        for v in mr {
                            extra.extend_from_slice(&v.to_be_bytes());
                        }
                    }
                    extra.extend_from_slice(params);
                    extra.extend_from_slice(&[0, 0]);
                }
                None => extra.extend_from_slice(&0u32.to_be_bytes()),
            }
            extra.extend_from_slice(&0u32.to_be_bytes()); // blending ranges
            let name = l.name.as_bytes();
            extra.push(name.len() as u8);
            extra.extend_from_slice(name);
            extra.extend(std::iter::repeat_n(0u8, (4 - (name.len() + 1) % 4) % 4));
            if let Some(kind) = l.section {
                extra.extend_from_slice(b"8BIMlsct");
                extra.extend_from_slice(&4u32.to_be_bytes());
                extra.extend_from_slice(&kind.to_be_bytes());
            }
            for (key, block) in &l.blocks {
                extra.extend_from_slice(b"8BIM");
                extra.extend_from_slice(key);
                extra.extend_from_slice(&(block.len() as u32).to_be_bytes());
                extra.extend_from_slice(block);
                if block.len() % 2 == 1 {
                    extra.push(0);
                }
            }
            info.extend_from_slice(&(extra.len() as u32).to_be_bytes());
            info.extend(extra);
            data.extend(chan_data);
        }
        info.extend(data);
        if info.len() % 2 == 1 {
            info.push(0);
        }
        let mut lm = Vec::new();
        lm.extend_from_slice(&(info.len() as u32).to_be_bytes());
        lm.extend(info);
        lm.extend_from_slice(&0u32.to_be_bytes()); // global mask
        f.extend_from_slice(&(lm.len() as u32).to_be_bytes());
        f.extend(lm);
        f.extend_from_slice(&0u16.to_be_bytes());
        for c in 0..4 {
            f.extend((0..(width * height) as usize).map(|i| composite[i * 4 + c]));
        }
        f
    }
}

#[cfg(test)]
mod tests {
    use super::sample::{layer, write};
    use super::*;

    fn solid(w: usize, h: usize, px: [u8; 4]) -> Vec<u8> {
        px.repeat(w * h)
    }

    /// What Photoshop does with a clipping group and this does not is
    /// said: a base's Fill below 100%, taken as its opacity, and a base
    /// with a mode of its own whose clipped layers Photoshop blends as one
    /// in it. A file that says to blend them alone (`clbl` off) is drawn
    /// here as Photoshop draws it, and says nothing.
    #[test]
    fn a_clipping_groups_fill_and_blending_are_said() {
        let file = |fill: Option<u8>, clbl: Option<u8>| {
            let mut base = layer("Base", [0, 0, 4, 4], solid(4, 4, [255, 0, 0, 255]));
            base.blend = *b"mul ";
            if let Some(f) = fill {
                base.blocks.push((*b"iOpa", vec![f, 0, 0, 0]));
            }
            if let Some(c) = clbl {
                base.blocks.push((*b"clbl", vec![c, 0, 0, 0]));
            }
            let mut top = layer("Top", [0, 0, 4, 4], solid(4, 4, [0, 0, 255, 255]));
            top.clipped = true;
            read_psd(&write(4, 4, &[base, top], &solid(4, 4, [0, 0, 0, 255])))
                .unwrap()
                .lost
        };
        let both = file(Some(0), None);
        assert!(
            both.iter().any(|n| n.contains("Fill of \"Base\"")),
            "{both:?}"
        );
        assert!(
            both.iter().any(|n| n.contains("blends it as one")),
            "{both:?}"
        );
        // A layer clipped in a chain is no base: nothing is said of it.
        let mut base = layer("Base", [0, 0, 4, 4], solid(4, 4, [255, 0, 0, 255]));
        base.blend = *b"norm";
        let mut mid = layer("Mid", [0, 0, 4, 4], solid(4, 4, [0, 255, 0, 255]));
        mid.clipped = true;
        mid.blend = *b"mul ";
        mid.blocks.push((*b"iOpa", vec![128, 0, 0, 0]));
        mid.blocks.push((*b"clbl", vec![1, 0, 0, 0]));
        let mut top = layer("Top", [0, 0, 4, 4], solid(4, 4, [0, 0, 255, 255]));
        top.clipped = true;
        let chain = read_psd(&write(
            4,
            4,
            &[base, mid, top],
            &solid(4, 4, [0, 0, 0, 255]),
        ))
        .unwrap()
        .lost;
        assert!(!chain.iter().any(|n| n.contains("\"Mid\"")), "{chain:?}");
        let alone = file(None, Some(0));
        assert!(alone.is_empty(), "{alone:?}");
    }

    /// A name with no Unicode one beside it is in an old Mac's letters,
    /// unless it reads as UTF-8; and what a layer is kept out of is said.
    #[test]
    fn a_plain_name_is_read_as_a_mac_wrote_it() {
        assert_eq!(plain_name(b"\x83cran\x8e"), "Écrané");
        assert_eq!(plain_name("Écrané".as_bytes()), "Écrané");
        assert_eq!(plain_name(b"Back"), "Back");
        let mut held = layer("Held", [0, 0, 4, 4], solid(4, 4, [255, 0, 0, 255]));
        held.blocks.push((*b"brst", vec![0, 0]));
        let lost = read_psd(&write(4, 4, &[held], &solid(4, 4, [0, 0, 0, 255])))
            .unwrap()
            .lost;
        assert!(
            lost.iter().any(|n| n.contains("channels \"Held\"")),
            "{lost:?}"
        );
    }

    #[test]
    fn layers_come_in_with_their_places_names_and_looks() {
        let mut top = layer("Top", [2, 3, 6, 7], solid(4, 4, [255, 0, 0, 255]));
        top.blend = *b"mul ";
        top.opacity = 128;
        top.clipped = true;
        let mut hid = layer("Hidden", [0, 0, 1, 1], solid(1, 1, [0, 0, 255, 255]));
        hid.hidden = true;
        let bytes = write(
            10,
            8,
            &[
                layer("Back", [0, 0, 8, 10], solid(10, 8, [10, 20, 30, 255])),
                top,
                hid,
            ],
            &solid(10, 8, [1, 2, 3, 255]),
        );
        assert!(is_psd(&bytes));
        let f = read_psd(&bytes).unwrap();
        assert_eq!((f.width, f.height), (10, 8));
        assert_eq!(f.items.len(), 3);
        let PsdItem::Pixels(back) = &f.items[0] else {
            panic!()
        };
        assert_eq!(
            (back.name.as_str(), back.width, back.height),
            ("Back", 10, 8)
        );
        assert_eq!(&back.rgba[..4], &[10, 20, 30, 255]);
        let PsdItem::Pixels(t) = &f.items[1] else {
            panic!()
        };
        assert_eq!((t.left, t.top, t.width, t.height), (3, 2, 4, 4));
        assert_eq!(t.blend, BlendMode::Multiply);
        assert!((t.opacity - 128.0 / 255.0).abs() < 1e-6 && t.clipped && t.visible);
        let PsdItem::Pixels(hd) = &f.items[2] else {
            panic!()
        };
        assert!(!hd.visible);
        assert!(f.lost.is_empty(), "{:?}", f.lost);
        assert_eq!(&f.composite.unwrap()[..4], &[1, 2, 3, 255]);
    }

    /// A vector mask block holding one closed path through the corners
    /// given, in pixels of a page `w` by `h`.
    fn vector_mask(w: f64, h: f64, corners: &[(f64, f64)], invert: bool) -> Vec<u8> {
        let fixed = |v: f64| ((v * (1 << 24) as f64) as i32).to_be_bytes();
        let mut b = Vec::new();
        b.extend_from_slice(&3u32.to_be_bytes());
        b.extend_from_slice(&(invert as u32).to_be_bytes());
        let mut rec = |sel: u16, body: &[u8]| {
            b.extend_from_slice(&sel.to_be_bytes());
            b.extend_from_slice(body);
            b.extend(std::iter::repeat_n(0u8, 24 - body.len()));
        };
        rec(6, &[]);
        rec(0, &(corners.len() as u16).to_be_bytes());
        for &(x, y) in corners {
            let mut k = Vec::new();
            for _ in 0..3 {
                k.extend_from_slice(&fixed(y / h));
                k.extend_from_slice(&fixed(x / w));
            }
            rec(2, &k);
        }
        b
    }

    #[test]
    fn a_vector_mask_cuts_the_layer_it_is_on() {
        // A red layer over all of a 10 by 8 page, its vector mask the
        // rectangle from (2, 2) to (6, 5).
        let mut red = layer("Cut", [0, 0, 8, 10], solid(10, 8, [255, 0, 0, 255]));
        let corners = [(2.0, 2.0), (6.0, 2.0), (6.0, 5.0), (2.0, 5.0)];
        red.blocks
            .push((*b"vmsk", vector_mask(10.0, 8.0, &corners, false)));
        let f = read_psd(&write(10, 8, &[red], &solid(10, 8, [0, 0, 0, 255]))).unwrap();
        let PsdItem::Pixels(p) = &f.items[0] else {
            panic!()
        };
        let m = p.mask.as_ref().expect("the vector mask, as a mask");
        let at =
            |x: i32, y: i32| m.rgba[(((y - m.top) * m.width as i32 + (x - m.left)) * 4) as usize];
        assert_eq!((at(3, 3), at(5, 4)), (255, 255), "inside shows");
        assert_eq!((at(0, 0), at(7, 3), at(3, 6)), (0, 0, 0), "outside hides");
        assert!(f.lost.is_empty(), "{:?}", f.lost);
        // Inverted, the other way about.
        let mut red = layer("Cut", [0, 0, 8, 10], solid(10, 8, [255, 0, 0, 255]));
        red.blocks
            .push((*b"vmsk", vector_mask(10.0, 8.0, &corners, true)));
        let f = read_psd(&write(10, 8, &[red], &solid(10, 8, [0, 0, 0, 255]))).unwrap();
        let PsdItem::Pixels(p) = &f.items[0] else {
            panic!()
        };
        let m = p.mask.as_ref().unwrap();
        assert_eq!((m.rgba[0], m.rgba[((3 * 10 + 3) * 4) as usize]), (255, 0));
    }

    /// A vector mask of rectangles, each combining with those before it
    /// as `op` says (1 adds, 2 takes away, 3 overlaps, 0 either).
    fn vector_mask_of(w: f64, h: f64, rects: &[([f64; 4], i16)]) -> Vec<u8> {
        let fixed = |v: f64| ((v * (1 << 24) as f64) as i32).to_be_bytes();
        let mut b = Vec::new();
        b.extend_from_slice(&3u32.to_be_bytes());
        b.extend_from_slice(&0u32.to_be_bytes());
        let mut rec = |sel: u16, body: &[u8]| {
            b.extend_from_slice(&sel.to_be_bytes());
            b.extend_from_slice(body);
            b.extend(std::iter::repeat_n(0u8, 24 - body.len()));
        };
        rec(6, &[]);
        for &([x0, y0, x1, y1], op) in rects {
            let mut head = 4u16.to_be_bytes().to_vec();
            head.extend_from_slice(&op.to_be_bytes());
            rec(0, &head);
            for (x, y) in [(x0, y0), (x1, y0), (x1, y1), (x0, y1)] {
                let mut k = Vec::new();
                for _ in 0..3 {
                    k.extend_from_slice(&fixed(y / h));
                    k.extend_from_slice(&fixed(x / w));
                }
                rec(2, &k);
            }
        }
        b
    }

    #[test]
    fn a_vector_masks_shapes_combine_as_they_say() {
        // Two bars crossing in a plus at (5, 4) of a 10 by 8 page.
        let tall = [4.0, 1.0, 6.0, 7.0];
        let wide = [1.0, 3.0, 9.0, 5.0];
        let at = |ops: [i16; 2], x: i32, y: i32| {
            let mut red = layer("Cut", [0, 0, 8, 10], solid(10, 8, [255, 0, 0, 255]));
            red.blocks.push((
                *b"vmsk",
                vector_mask_of(10.0, 8.0, &[(tall, ops[0]), (wide, ops[1])]),
            ));
            let f = read_psd(&write(10, 8, &[red], &solid(10, 8, [0, 0, 0, 255]))).unwrap();
            let PsdItem::Pixels(p) = &f.items[0] else {
                panic!()
            };
            let m = p.mask.as_ref().unwrap();
            m.rgba[(((y - m.top) * m.width as i32 + (x - m.left)) * 4) as usize]
        };
        // Added: the middle and both arms show; even-odd left a hole.
        assert_eq!(
            (at([1, 1], 5, 4), at([1, 1], 2, 4), at([1, 1], 5, 2)),
            (255, 255, 255)
        );
        // Overlapped: the middle alone.
        assert_eq!((at([1, 3], 5, 4), at([1, 3], 2, 4)), (255, 0));
        // Taken away: the tall bar with the middle gone.
        assert_eq!(
            (at([1, 2], 5, 4), at([1, 2], 5, 2), at([1, 2], 2, 4)),
            (0, 255, 0)
        );

        // A ring: the square inside says -1, part of the shape before it,
        // so it is the ring's hole.
        let one = |rects: &[([f64; 4], i16)], fill: Option<u16>, x: i32, y: i32| {
            let mut red = layer("Cut", [0, 0, 8, 10], solid(10, 8, [255, 0, 0, 255]));
            let mut v = vector_mask_of(10.0, 8.0, rects);
            if let Some(fill) = fill {
                // The initial fill record, after the fill rule's.
                let mut r = 8u16.to_be_bytes().to_vec();
                r.extend_from_slice(&fill.to_be_bytes());
                r.extend(std::iter::repeat_n(0u8, 22));
                v.splice(34..34, r);
            }
            red.blocks.push((*b"vmsk", v));
            let f = read_psd(&write(10, 8, &[red], &solid(10, 8, [0, 0, 0, 255]))).unwrap();
            let PsdItem::Pixels(p) = &f.items[0] else {
                panic!()
            };
            p.mask.as_ref().map_or(255, |m| {
                m.rgba[(((y - m.top) * m.width as i32 + (x - m.left)) * 4) as usize]
            })
        };
        let ring = [([1.0, 1.0, 9.0, 7.0], 1), ([3.0, 3.0, 7.0, 5.0], -1)];
        assert_eq!(
            (one(&ring, None, 2, 2), one(&ring, None, 5, 4)),
            (255, 0),
            "a ring has its hole"
        );
        // A lone shape taken away shows all but the shape; one overlapped,
        // the shape.
        let alone = |op: i16, x: i32, y: i32| one(&[([3.0, 3.0, 7.0, 5.0], op)], None, x, y);
        assert_eq!((alone(2, 1, 1), alone(2, 5, 4)), (255, 0), "subtract first");
        assert_eq!(
            (alone(3, 1, 1), alone(3, 5, 4)),
            (0, 255),
            "intersect first"
        );
        // No path: Hide All hides, Reveal All shows.
        assert_eq!(one(&[], Some(0), 5, 4), 0, "hide all");
        assert_eq!(one(&[], Some(1), 5, 4), 255, "reveal all");
    }

    /// A bottom layer clipped to the layer under it has none, and
    /// Photoshop shows nothing of it: it comes in hidden, and says so.
    #[test]
    fn a_layer_clipped_to_nothing_comes_in_hidden() {
        let mut low = layer("Low", [0, 0, 8, 10], solid(10, 8, [255, 0, 0, 255]));
        low.clipped = true;
        let high = layer("High", [0, 0, 4, 4], solid(4, 4, [0, 0, 255, 255]));
        let f = read_psd(&write(10, 8, &[low, high], &solid(10, 8, [0, 0, 0, 255]))).unwrap();
        let shown: Vec<bool> = f
            .items
            .iter()
            .map(|i| match i {
                PsdItem::Pixels(p) => p.visible,
                PsdItem::Group { visible, .. } => *visible,
            })
            .collect();
        assert_eq!(shown, [false, true]);
        assert!(f.lost.iter().any(|l| l.contains("clipped with nothing")));
    }

    /// In a PSB a layer's record can hold a block whose length is eight
    /// bytes (a shape's `cinf`); read in four, what came after it — the
    /// group's kind and its name — was lost.
    #[test]
    fn a_psbs_wide_block_in_a_layer_record_is_stepped_over() {
        let mut b = Vec::new();
        for v in [0i32, 0, 0, 0] {
            b.extend_from_slice(&v.to_be_bytes());
        }
        b.extend_from_slice(&0u16.to_be_bytes()); // no channels
        b.extend_from_slice(b"8BIMnorm");
        b.extend_from_slice(&[255, 0, 0, 0]);
        let mut extra = Vec::new();
        extra.extend_from_slice(&0u32.to_be_bytes()); // no mask
        extra.extend_from_slice(&0u32.to_be_bytes()); // no ranges
        extra.extend_from_slice(&[1, b'g', 0, 0]);
        extra.extend_from_slice(b"8BIMcinf");
        extra.extend_from_slice(&8u64.to_be_bytes());
        extra.extend_from_slice(&[7; 8]);
        extra.extend_from_slice(b"8BIMlsct");
        extra.extend_from_slice(&4u32.to_be_bytes());
        extra.extend_from_slice(&1u32.to_be_bytes());
        extra.extend_from_slice(b"8BIMluni");
        extra.extend_from_slice(&12u32.to_be_bytes());
        extra.extend_from_slice(&2u32.to_be_bytes());
        for c in "Gr".encode_utf16() {
            extra.extend_from_slice(&c.to_be_bytes());
        }
        extra.extend_from_slice(&[0; 4]);
        b.extend_from_slice(&(extra.len() as u32).to_be_bytes());
        b.extend(extra);
        let rec = read_record(&mut R { b: &b, p: 0 }, true, None).unwrap();
        assert!(matches!(rec.section, Section::Opens), "a group");
        assert_eq!(rec.name, "Gr");
    }

    #[test]
    fn a_vector_masks_density_comes_in() {
        // Half density: outside the shape the layer shows at half.
        let mut red = layer("Soft", [0, 0, 8, 10], solid(10, 8, [255, 0, 0, 255]));
        red.blocks.push((
            *b"vmsk",
            vector_mask_of(10.0, 8.0, &[([2.0, 2.0, 6.0, 6.0], 1)]),
        ));
        red.mask = Some(([0, 0, 0, 0], 255, vec![]));
        red.mask_params = vec![4, 128];
        let f = read_psd(&write(10, 8, &[red], &solid(10, 8, [0, 0, 0, 255]))).unwrap();
        let PsdItem::Pixels(p) = &f.items[0] else {
            panic!()
        };
        let m = p.mask.as_ref().unwrap();
        let at =
            |x: i32, y: i32| m.rgba[(((y - m.top) * m.width as i32 + (x - m.left)) * 4) as usize];
        assert_eq!(at(3, 3), 255);
        assert_eq!(
            at(0, 0),
            chitrakar_color::linear_to_srgb8(1.0 - 128.0 / 255.0)
        );
    }

    /// A layer whose box is inside out, which is how Photoshop writes some
    /// with nothing in them, is one with nothing in it: the file opens.
    #[test]
    fn a_layer_with_its_box_inside_out_is_an_empty_one() {
        let mut bytes = write(
            4,
            4,
            &[
                layer("Red", [0, 0, 4, 4], solid(4, 4, [255, 0, 0, 255])),
                layer("Odd", [0, 0, 0, 0], vec![]),
            ],
            &solid(4, 4, [255, 0, 0, 255]),
        );
        // The second record's box: after the first one's name and end.
        let name = bytes.windows(4).position(|w| w == b"\x03Red").unwrap();
        let at = name + 4;
        assert_eq!(bytes[at..at + 16], [0; 16]);
        bytes[at + 8..at + 12].copy_from_slice(&(-1i32).to_be_bytes());
        let f = read_psd(&bytes).unwrap();
        assert!(f
            .items
            .iter()
            .any(|i| matches!(i, PsdItem::Pixels(p) if p.name == "Red")));
    }

    /// The one layer of a file, a red one over all of a page 40 by 30.
    fn of_one(change: impl FnOnce(&mut super::sample::Layer)) -> PsdPixels {
        let mut l = layer("One", [0, 0, 30, 40], solid(40, 30, [255, 0, 0, 255]));
        change(&mut l);
        let f = read_psd(&write(40, 30, &[l], &solid(40, 30, [0, 0, 0, 255]))).unwrap();
        assert!(f.lost.is_empty(), "{:?}", f.lost);
        let Some(PsdItem::Pixels(p)) = f.items.into_iter().next() else {
            panic!()
        };
        p
    }

    /// How much of the layer a mask shows at a pixel of the page.
    fn shows(m: &PsdMask, x: i32, y: i32) -> f32 {
        let at = (y - m.top) * m.width as i32 + (x - m.left);
        chitrakar_color::srgb_to_linear(m.rgba[at as usize * 4] as f32 / 255.0)
    }

    /// A shape's pixels are what its path draws, border and all: the path
    /// is not laid on them again, which took the outer half of the border.
    #[test]
    fn a_shapes_path_does_not_cut_its_own_pixels() {
        for fill in [*b"SoCo", *b"vscg"] {
            let p = of_one(|l| {
                l.blocks.push((fill, vec![0; 8]));
                l.blocks.push((
                    *b"vmsk",
                    vector_mask_of(40.0, 30.0, &[([5.0, 5.0, 20.0, 20.0], 1)]),
                ));
            });
            assert!(p.mask.is_none(), "cut by the path it was drawn from");
        }
    }

    /// But a path with a Density or a Feather of its own softens the shape,
    /// whose pixels are drawn sharp and whole: the shape is its one colour
    /// all over, cut to the path so. Of more than one it is said to be left.
    #[test]
    fn a_shapes_path_softens_it() {
        let shape = |params: Vec<u8>, many: bool| {
            let mut pixels = solid(20, 10, [200, 30, 30, 255]);
            if many {
                pixels[0] = 10;
            }
            let mut l = layer("Shape 1", [10, 10, 20, 30], pixels);
            l.blocks.push((*b"SoCo", vec![0; 8]));
            l.blocks.push((
                *b"vmsk",
                vector_mask_of(40.0, 30.0, &[([10.0, 10.0, 30.0, 20.0], 1)]),
            ));
            // (As pixels too, which are the same path's.)
            l.mask = Some(([0, 0, 0, 0], 255, vec![]));
            l.mask_params = params;
            read_psd(&write(40, 30, &[l], &solid(40, 30, [0, 0, 0, 255]))).unwrap()
        };
        let pixels = |f: &PsdFile| match &f.items[0] {
            PsdItem::Pixels(p) => (p.left, p.width, p.rgba[..4].to_vec()),
            _ => panic!(),
        };
        let mask = |f: &PsdFile, x: i32, y: i32| match &f.items[0] {
            PsdItem::Pixels(p) => shows(p.mask.as_ref().unwrap(), x, y),
            _ => panic!(),
        };
        // Half density: half of it shows all over the page.
        let thin = shape(vec![4, 128], false);
        assert_eq!(pixels(&thin), (0, 40, vec![200, 30, 30, 255]));
        assert!((mask(&thin, 1, 1) - 0.5).abs() < 0.01);
        assert!((mask(&thin, 20, 15) - 1.0).abs() < 0.01);
        assert!(thin.lost.is_empty());
        // Feathered: it is there past its own edge for the fade to show in.
        let mut params = vec![8];
        params.extend_from_slice(&4.0f64.to_be_bytes());
        let soft = shape(params.clone(), false);
        let PsdItem::Pixels(p) = &soft.items[0] else {
            panic!()
        };
        assert!(p.left <= -2 && p.mask.as_ref().unwrap().feather == 4.0);
        assert!(p.rgba.chunks_exact(4).all(|c| c == [200, 30, 30, 255]));
        let many = shape(params, true);
        assert!(many.lost[0].contains("feather"), "{:?}", many.lost);
        // A line round nothing, of one colour, is not that colour all over.
        let mut l = layer("Frame", [10, 10, 20, 30], {
            let mut px = solid(20, 10, [200, 30, 30, 255]);
            for y in 1..9 {
                for x in 1..19 {
                    px[(y * 20 + x) * 4 + 3] = 0;
                }
            }
            px
        });
        l.blocks.push((*b"SoCo", vec![0; 8]));
        let path = vector_mask_of(40.0, 30.0, &[([10.0, 10.0, 30.0, 20.0], 1)]);
        l.blocks.push((*b"vmsk", path));
        l.mask = Some(([0, 0, 0, 0], 255, vec![]));
        l.mask_params = vec![4, 128];
        let f = read_psd(&write(40, 30, &[l], &solid(40, 30, [0, 0, 0, 255]))).unwrap();
        assert_eq!(pixels(&f).1, 20, "it is as it was drawn");
        assert_eq!(f.lost.len(), 1);
    }

    /// Photoshop writes a softened or thinned vector mask out as pixels
    /// too: that is the same mask, and not one more to lay on it.
    #[test]
    fn a_vector_mask_drawn_out_as_pixels_is_the_one_mask() {
        let p = of_one(|l| {
            l.blocks.push((
                *b"vmsk",
                vector_mask_of(40.0, 30.0, &[([10.0, 5.0, 30.0, 25.0], 1)]),
            ));
            // Its pixels: nothing outside the shape.
            l.mask = Some(([5, 10, 25, 30], 0, vec![255; 400]));
            l.mask_flags = 8;
            l.mask_params = vec![4, 128];
        });
        let m = p.mask.as_ref().unwrap();
        assert!((shows(m, 20, 15) - 1.0).abs() < 0.01);
        assert!((shows(m, 2, 2) - 0.5).abs() < 0.01, "{}", shows(m, 2, 2));
    }

    /// A mask painted out to the page's edge goes on past it as it is
    /// there: softened against its default instead, the layer showed along
    /// the edge. And one thinned has its room round it whatever its default.
    #[test]
    fn a_softened_mask_goes_on_past_the_pages_edge() {
        let mut params = vec![1 | 2, 255];
        params.extend_from_slice(&3.0f64.to_be_bytes());
        let p = of_one(|l| {
            l.mask = Some(([0, 0, 30, 40], 255, vec![0; 1200]));
            l.mask_params = params.clone();
        });
        let m = p.mask.as_ref().unwrap();
        assert!((m.left, m.top) == (-6, -6), "{:?}", (m.left, m.top));
        assert_eq!((shows(m, -6, -6), shows(m, 45, 35)), (0.0, 0.0));
        params[1] = 102;
        let p = of_one(|l| {
            l.mask = Some(([10, 10, 20, 20], 0, vec![0; 100]));
            l.mask_params = params;
        });
        let m = p.mask.as_ref().unwrap();
        assert!((m.left, m.top) == (-6, -6), "{:?}", (m.left, m.top));
        assert!((shows(m, -6, -6) - 0.6).abs() < 0.01);
    }

    /// A layer cut by a pixel mask and a path, each with a feather of its
    /// own, has each softened by its own; and the box of the pixel mask is
    /// read where Photoshop writes it, before the densities and feathers.
    #[test]
    fn a_pixel_and_a_vector_mask_are_softened_each_by_its_own() {
        let p = of_one(|l| {
            l.blocks.push((
                *b"vmsk",
                vector_mask_of(40.0, 30.0, &[([0.0, 0.0, 40.0, 15.0], 1)]),
            ));
            l.mask = Some(([0, 0, 30, 40], 0, vec![255; 1200]));
            l.mask_flags = 8;
            // The painted one: the left half.
            let left = (0..1200).map(|i| if i % 40 < 20 { 255 } else { 0 });
            l.real = Some(([0, 0, 30, 40], 0, left.collect()));
            // The painted one's feather, 4; the path's, none.
            let mut params = vec![2 | 8];
            params.extend_from_slice(&4.0f64.to_be_bytes());
            params.extend_from_slice(&0.0f64.to_be_bytes());
            l.mask_params = params;
        });
        let m = p.mask.as_ref().unwrap();
        assert_eq!(m.feather, 0.0, "softened already");
        // Across the painted one's edge it fades, by the bell of its feather.
        for (x, want) in [(20, 0.45), (24, 0.13), (15, 0.87), (3, 1.0)] {
            let got = shows(m, x, 5);
            assert!((got - want).abs() < 0.02, "{x}: {got}, not {want}");
        }
        // And across the path's it is sharp.
        assert!(shows(m, 3, 14) > 0.98 && shows(m, 3, 15) < 0.02);
    }

    #[test]
    fn groups_nested_past_reason_are_refused_in_words() {
        let mut layers = Vec::new();
        for _ in 0..1000 {
            let mut close = layer("</Layer group>", [0, 0, 0, 0], vec![]);
            close.section = Some(3);
            layers.push(close);
        }
        for _ in 0..1000 {
            let mut open = layer("G", [0, 0, 0, 0], vec![]);
            open.section = Some(1);
            layers.push(open);
        }
        let Err(e) = read_psd(&write(2, 2, &layers, &solid(2, 2, [0, 0, 0, 255]))) else {
            panic!("refused")
        };
        assert!(e.to_string().contains("nested"), "{e}");
    }

    #[test]
    fn a_masks_density_and_feather_come_in() {
        // A mask hiding all of the layer, at half density and feathered
        // by 4 pixels: half of the layer shows, its edge softened.
        let mut l = layer("Soft", [0, 0, 4, 4], solid(4, 4, [255, 0, 0, 255]));
        l.mask = Some(([0, 0, 4, 4], 0, vec![0; 16]));
        let mut params = vec![1 | 2, 128];
        params.extend_from_slice(&4.0f64.to_be_bytes());
        l.mask_params = params;
        let f = read_psd(&write(4, 4, &[l], &solid(4, 4, [0, 0, 0, 255]))).unwrap();
        let PsdItem::Pixels(p) = &f.items[0] else {
            panic!()
        };
        let m = p.mask.as_ref().unwrap();
        let half = chitrakar_color::linear_to_srgb8(1.0 - 128.0 / 255.0);
        assert_eq!(m.rgba[0], half);
        assert_eq!(m.feather, 4.0);
    }

    #[test]
    fn an_artboard_is_said_to_come_in_as_a_group() {
        let mut close = layer("</Layer group>", [0, 0, 0, 0], vec![]);
        close.section = Some(3);
        let mut open = layer("Phone", [0, 0, 0, 0], vec![]);
        open.section = Some(1);
        open.blocks.push((*b"artb", vec![0; 4]));
        let bytes = write(
            4,
            4,
            &[
                close,
                layer("In", [0, 0, 2, 2], solid(2, 2, [9, 9, 9, 255])),
                open,
            ],
            &solid(4, 4, [0, 0, 0, 255]),
        );
        let f = read_psd(&bytes).unwrap();
        assert!(matches!(f.items[0], PsdItem::Group { .. }));
        assert!(
            f.lost.iter().any(|l| l.contains("artboard \"Phone\"")),
            "{:?}",
            f.lost
        );
    }

    #[test]
    fn groups_come_in_as_groups() {
        // Bottom first: the group's closing divider, what is in it, the
        // record naming it, then a layer above the group.
        let mut close = layer("</Layer group>", [0, 0, 0, 0], vec![]);
        close.section = Some(3);
        let mut open = layer("Badge", [0, 0, 0, 0], vec![]);
        open.section = Some(1);
        open.opacity = 200;
        let bytes = write(
            4,
            4,
            &[
                close,
                layer("Inside 1", [0, 0, 2, 2], solid(2, 2, [255, 255, 255, 255])),
                layer("Inside 2", [2, 2, 4, 4], solid(2, 2, [0, 0, 0, 255])),
                open,
                layer("Above", [0, 0, 1, 1], solid(1, 1, [9, 9, 9, 255])),
            ],
            &solid(4, 4, [0, 0, 0, 255]),
        );
        let f = read_psd(&bytes).unwrap();
        assert_eq!(f.items.len(), 2, "the group, then the layer above it");
        let PsdItem::Group {
            name,
            children,
            opacity,
            ..
        } = &f.items[0]
        else {
            panic!("{:?}", f.items[0])
        };
        assert_eq!(name, "Badge");
        assert!((opacity - 200.0 / 255.0).abs() < 1e-6);
        let names: Vec<&str> = children
            .iter()
            .map(|c| match c {
                PsdItem::Pixels(p) => p.name.as_str(),
                PsdItem::Group { name, .. } => name.as_str(),
            })
            .collect();
        assert_eq!(names, ["Inside 1", "Inside 2"]);
    }

    #[test]
    fn a_group_passing_through_comes_in_as_its_layers() {
        let file = |opacity: u8| {
            let mut close = layer("</Layer group>", [0, 0, 0, 0], vec![]);
            close.section = Some(3);
            let mut open = layer("Shade", [0, 0, 0, 0], vec![]);
            open.section = Some(1);
            open.blend = *b"pass";
            open.opacity = opacity;
            let mut mul = layer("Mul", [0, 0, 2, 2], solid(2, 2, [200, 200, 100, 255]));
            mul.blend = *b"mul ";
            write(
                2,
                2,
                &[
                    layer("Bottom", [0, 0, 2, 2], solid(2, 2, [100, 150, 200, 255])),
                    close,
                    mul,
                    open,
                ],
                &solid(2, 2, [0, 0, 0, 255]),
            )
        };
        // Whole and showing, the group changes nothing of its own: its
        // Multiply comes in beside the bottom layer, and multiplies it.
        let f = read_psd(&file(255)).unwrap();
        let names: Vec<&str> = f
            .items
            .iter()
            .map(|c| match c {
                PsdItem::Pixels(p) => p.name.as_str(),
                PsdItem::Group { name, .. } => name.as_str(),
            })
            .collect();
        assert_eq!(names, ["Bottom", "Mul"]);
        assert!(f.lost.iter().any(|l| l.contains("Shade")), "{:?}", f.lost);
        // Faded, the group has to stay, and how it blends is said.
        let f = read_psd(&file(128)).unwrap();
        assert!(matches!(f.items[1], PsdItem::Group { .. }));
        assert!(
            f.lost.iter().any(|l| l.contains("blend inside it")),
            "{:?}",
            f.lost
        );

        // A layer clipped to the group clips to all of it, so the group
        // stays; so it does when its bottom layer is clipped, which in a
        // group clips to nothing and beside the layers under it would not.
        let with = |clip_above: bool, clip_bottom: bool| {
            let mut close = layer("</Layer group>", [0, 0, 0, 0], vec![]);
            close.section = Some(3);
            let mut open = layer("Shade", [0, 0, 0, 0], vec![]);
            open.section = Some(1);
            open.blend = *b"pass";
            let mut mul = layer("Mul", [0, 0, 2, 2], solid(2, 2, [200, 200, 100, 255]));
            mul.blend = *b"mul ";
            mul.clipped = clip_bottom;
            let mut over = layer("Over", [0, 0, 2, 2], solid(2, 2, [255, 0, 0, 255]));
            over.clipped = clip_above;
            write(
                2,
                2,
                &[
                    layer("Bottom", [0, 0, 2, 2], solid(2, 2, [100, 150, 200, 255])),
                    close,
                    mul,
                    open,
                    over,
                ],
                &solid(2, 2, [0, 0, 0, 255]),
            )
        };
        for (above, bottom) in [(true, false), (false, true)] {
            let f = read_psd(&with(above, bottom)).unwrap();
            assert!(
                matches!(f.items[1], PsdItem::Group { .. }),
                "kept with a clip above {above}, below {bottom}"
            );
        }
        let f = read_psd(&with(false, false)).unwrap();
        assert_eq!(
            f.items.len(),
            3,
            "the bottom, the multiply, the layer over them"
        );
    }

    #[test]
    fn an_empty_layer_is_kept_for_what_is_clipped_to_it() {
        let mut top = layer("Top", [0, 0, 2, 2], solid(2, 2, [0, 255, 0, 255]));
        top.clipped = true;
        let bytes = write(
            2,
            2,
            &[
                layer("Bottom", [0, 0, 2, 2], solid(2, 2, [0, 0, 255, 255])),
                layer("Empty", [0, 0, 0, 0], vec![]),
                top,
            ],
            &solid(2, 2, [0, 0, 255, 255]),
        );
        let f = read_psd(&bytes).unwrap();
        let names: Vec<&str> = f
            .items
            .iter()
            .map(|c| match c {
                PsdItem::Pixels(p) => p.name.as_str(),
                PsdItem::Group { name, .. } => name.as_str(),
            })
            .collect();
        assert_eq!(names, ["Bottom", "Empty", "Top"]);
        let PsdItem::Pixels(e) = &f.items[1] else {
            panic!()
        };
        assert_eq!(
            (e.width, e.height, &e.rgba[..]),
            (1, 1, &[0u8, 0, 0, 0][..])
        );
    }

    #[test]
    fn a_layer_mask_comes_in_as_a_mask_with_its_default_round_it() {
        // A 4×4 layer masked by a 2×2 box at its corner that shows half;
        // outside the box the mask's default (white) shows all.
        let mut l = layer("Masked", [0, 0, 4, 4], solid(4, 4, [0, 255, 0, 255]));
        l.mask = Some(([0, 0, 2, 2], 255, vec![128; 4]));
        let bytes = write(4, 4, &[l], &solid(4, 4, [0, 0, 0, 255]));
        let f = read_psd(&bytes).unwrap();
        let PsdItem::Pixels(p) = &f.items[0] else {
            panic!()
        };
        let m = p.mask.as_ref().expect("a mask");
        assert_eq!((m.left, m.top, m.width, m.height), (0, 0, 4, 4));
        let cov = |x: usize, y: usize| {
            chitrakar_color::srgb_to_linear(m.rgba[(y * 4 + x) * 4] as f32 / 255.0)
        };
        assert!(
            (cov(0, 0) - 128.0 / 255.0).abs() < 0.01,
            "inside the box, half: {}",
            cov(0, 0)
        );
        assert!(
            (cov(3, 3) - 1.0).abs() < 0.01,
            "outside it, the default: {}",
            cov(3, 3)
        );
    }

    /// An untouched "hide all" (an empty box, black round it) hides the
    /// layer: it has no pixels to read and was left out, and the layer
    /// showed in full. An untouched "reveal all" is no mask at all.
    #[test]
    fn an_untouched_hide_all_hides_and_a_reveal_all_is_no_mask() {
        let mut hidden = layer("Hidden", [0, 0, 4, 4], solid(4, 4, [0, 255, 0, 255]));
        hidden.mask = Some(([0, 0, 0, 0], 0, vec![]));
        let mut shown = layer("Shown", [0, 0, 4, 4], solid(4, 4, [0, 255, 0, 255]));
        shown.mask = Some(([0, 0, 0, 0], 255, vec![]));
        let bytes = write(4, 4, &[hidden, shown], &solid(4, 4, [0, 0, 0, 255]));
        let f = read_psd(&bytes).unwrap();
        let PsdItem::Pixels(h) = &f.items[0] else {
            panic!()
        };
        let m = h.mask.as_ref().expect("the hide-all is a mask");
        assert!(m.rgba.chunks(4).all(|p| p[0] == 0), "and hides it all");
        let PsdItem::Pixels(s) = &f.items[1] else {
            panic!()
        };
        assert!(s.mask.is_none(), "an untouched reveal-all is no mask");
    }

    #[test]
    fn run_length_channels_read_as_raw_ones_do() {
        let mut l = layer(
            "RLE",
            [0, 0, 3, 200],
            (0..600)
                .flat_map(|i| [(i % 256) as u8, 7, 9, 255])
                .collect(),
        );
        l.rle = true;
        let bytes = write(200, 3, &[l], &solid(200, 3, [0, 0, 0, 255]));
        let f = read_psd(&bytes).unwrap();
        let PsdItem::Pixels(p) = &f.items[0] else {
            panic!()
        };
        assert_eq!(&p.rgba[..8], &[0, 7, 9, 255, 1, 7, 9, 255]);
        assert_eq!(&p.rgba[599 * 4..], &[(599 % 256) as u8, 7, 9, 255]);
    }

    #[test]
    fn what_cannot_come_across_is_said_and_photoshops_picture_kept() {
        let mut odd = layer("Dissolved", [0, 0, 2, 2], solid(2, 2, [1, 1, 1, 255]));
        odd.blend = *b"diss";
        let bytes = write(2, 2, &[odd], &solid(2, 2, [5, 6, 7, 255]));
        let f = read_psd(&bytes).unwrap();
        assert_eq!(f.lost.len(), 1, "{:?}", f.lost);
        assert!(f.lost[0].contains("Dissolved"));
        let mut doc = chitrakar_doc::Document::new(2, 2, chitrakar_color::ColorMode::Rgb);
        let root = doc.root();
        let first = doc.peek_next_id();
        let cmds = f.into_commands(&mut doc, root, 0, first);
        assert_eq!(
            cmds.len(),
            2,
            "the layer, and Photoshop's picture beside it"
        );
        let chitrakar_doc::Command::AddNode { node, .. } = &cmds[1] else {
            panic!()
        };
        assert!(!node.visible && node.name == "As Photoshop drew it");
    }

    /// Saved without "Maximize Compatibility", the picture of the whole at a
    /// file's end is a blank, and is not brought in as what Photoshop drew.
    #[test]
    fn a_blank_in_place_of_the_whole_is_not_brought_in() {
        let red = layer("red", [0, 0, 4, 4], solid(4, 4, [200, 0, 0, 255]));
        let file = write(4, 4, &[red], &solid(4, 4, [255; 4]));
        assert!(read_psd(&file).unwrap().composite.is_some());
        for real in [0u8, 1] {
            // After the header (26 bytes) and an empty colour table (4), the
            // resources' length and the resources.
            let mut said = file[..30].to_vec();
            said.extend(18u32.to_be_bytes());
            said.extend(b"8BIM");
            said.extend(1057u16.to_be_bytes());
            said.extend([0, 0]);
            said.extend(5u32.to_be_bytes());
            said.extend([0, 0, 0, 1, real, 0]);
            said.extend(&file[34..]);
            let read = read_psd(&said).unwrap();
            assert_eq!(read.items.len(), 1);
            assert_eq!(read.composite.is_some(), real == 1);
        }
    }

    #[test]
    fn a_flat_file_comes_in_as_its_one_picture() {
        let bytes = write(3, 2, &[], &solid(3, 2, [40, 50, 60, 255]));
        let f = read_psd(&bytes).unwrap();
        assert_eq!(f.items.len(), 1);
        let PsdItem::Pixels(p) = &f.items[0] else {
            panic!()
        };
        assert_eq!(
            (p.width, p.height, &p.rgba[..4]),
            (3, 2, &[40u8, 50, 60, 255][..])
        );
    }

    /// A flat file's fourth channel is a saved selection ("Alpha 1"), not
    /// transparency: the picture comes in whole.
    #[test]
    fn a_flat_files_saved_selection_does_not_cut_it() {
        let mut px = solid(2, 1, [40, 50, 60, 255]);
        px[7] = 0;
        let f = read_psd(&write(2, 1, &[], &px)).unwrap();
        let PsdItem::Pixels(p) = &f.items[0] else {
            panic!()
        };
        assert_eq!(p.rgba, [40, 50, 60, 255, 40, 50, 60, 255]);
    }

    #[test]
    fn cmyk_is_read_inverted_as_photoshop_keeps_it() {
        let h = Header {
            big: false,
            channels: 4,
            width: 1,
            height: 1,
            depth: 8,
            mode: Mode::Cmyk,
        };
        let colour = Colour::new(&h, &[], None);
        // Stored: cyan full (0), the rest none (1).
        let planes = [vec![0.0f32], vec![1.0], vec![1.0], vec![1.0]];
        let get = |id: i16| (id >= 0).then(|| planes[id as usize].as_slice());
        assert_eq!(colour.layer_rgba(&get, 1), vec![0, 255, 255, 255]);
    }

    #[test]
    fn lab_white_and_black_are_white_and_black() {
        assert_eq!(
            lab_to_srgb8(1.0, 128.0 / 255.0, 128.0 / 255.0),
            [255, 255, 255]
        );
        assert_eq!(lab_to_srgb8(0.0, 128.0 / 255.0, 128.0 / 255.0), [0, 0, 0]);
    }

    #[test]
    fn sixteen_bit_prediction_is_undone() {
        // Differences 1000, +24, +1: 1000, 1024, 1025.
        let mut row: Vec<u8> = [1000u16, 24, 1]
            .iter()
            .flat_map(|v| v.to_be_bytes())
            .collect();
        unpredict(&mut row, 6, 1, 16);
        let back: Vec<u16> = row
            .chunks(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        assert_eq!(back, [1000, 1024, 1025]);
    }

    /// An adjustment layer comes in as one of the editor's own, over all
    /// of the page though its record has no box, and held to its mask;
    /// one there is nothing here for is said by its name.
    #[test]
    fn adjustment_layers_come_in_as_the_editors_own() {
        let mut inverts = layer("Negative", [0, 0, 0, 0], Vec::new());
        inverts.blocks.push((*b"nvrt", Vec::new()));
        // Hidden over the left two columns, and by its own word (255)
        // shown everywhere the mask was not painted.
        inverts.mask = Some(([0, 0, 4, 2], 255, vec![0; 8]));
        let mut picks = layer("Skin", [0, 0, 0, 0], Vec::new());
        picks.blocks.push((*b"selc", vec![0, 1, 0, 0]));
        let mut tints = layer("Sepia", [0, 0, 0, 0], Vec::new());
        tints.opacity = 128;
        let mut hue = vec![0, 2, 1, 0];
        for v in [40i16, 25, 0, 0, 0, 0] {
            hue.extend(v.to_be_bytes());
        }
        hue.resize(100, 0);
        tints.blocks.push((*b"hue2", hue));
        let bytes = write(
            8,
            4,
            &[
                layer("Ground", [0, 0, 4, 8], solid(8, 4, [200, 100, 50, 255])),
                inverts,
                picks,
                tints,
            ],
            &solid(8, 4, [0, 0, 0, 255]),
        );
        let f = read_psd(&bytes).unwrap();
        let of = |i: usize| match &f.items[i] {
            PsdItem::Pixels(p) => p,
            _ => panic!("a group at {i}"),
        };
        assert_eq!(f.items.len(), 3, "{:?}", f.lost);
        assert_eq!(of(1).adjustment, Some(Adjustment::Invert { amount: 1.0 }));
        let mask = of(1).mask.as_ref().unwrap();
        assert_eq!((mask.width, mask.height), (8, 4), "the mask is the page's");
        assert_eq!((mask.rgba[0], mask.rgba[7 * 4]), (0, 255));
        assert_eq!(
            of(2).adjustment,
            Some(Adjustment::HueSaturation {
                hue_degrees: 40.0,
                saturation: -0.5,
                lightness: 0.0,
                colorize: true
            })
        );
        assert!((of(2).opacity - 0.5).abs() < 0.01);
        assert!(
            f.lost
                .iter()
                .any(|l| l == "the adjustment layer \"Skin\" (Selective Color)"),
            "{:?}",
            f.lost
        );
        assert!(f.lost.iter().any(|l| l.contains("Sepia")), "{:?}", f.lost);
        assert!(
            !f.lost.iter().any(|l| l.contains("Negative")),
            "{:?}",
            f.lost
        );
    }

    /// A folder of adjustments faded or put away: they work on the page all
    /// the same, each by as much.
    #[test]
    fn a_faded_folder_of_adjustments_hands_its_fade_on() {
        let folder = |hidden: bool| {
            let mut end = layer("</Layer group>", [0, 0, 0, 0], Vec::new());
            end.section = Some(3);
            let mut inner = layer("Negative", [0, 0, 0, 0], Vec::new());
            inner.blocks.push((*b"nvrt", Vec::new()));
            let mut top = layer("Grade", [0, 0, 0, 0], Vec::new());
            top.section = Some(1);
            top.blend = *b"pass";
            top.opacity = 153;
            top.hidden = hidden;
            let bytes = write(
                4,
                4,
                &[
                    layer("Ground", [0, 0, 4, 4], solid(4, 4, [200, 100, 50, 255])),
                    end,
                    inner,
                    top,
                ],
                &solid(4, 4, [0, 0, 0, 255]),
            );
            read_psd(&bytes).unwrap()
        };
        for hidden in [false, true] {
            let f = folder(hidden);
            let PsdItem::Pixels(p) = &f.items[1] else {
                panic!("{:?}", f.items)
            };
            assert!(p.adjustment.is_some() && (p.opacity - 0.6).abs() < 0.01);
            assert_eq!(p.visible, !hidden);
        }
    }

    /// Words drawn as a stroke alone, their Fill at nought: the stroke whole,
    /// round a hole the shape of the words.
    #[test]
    fn a_fill_of_nought_leaves_the_effects() {
        let outline = Effect::Outline {
            width: 2.0,
            color: chitrakar_color::AuthoredColor::Srgb {
                r: 1.0,
                g: 0.0,
                b: 0.0,
                a: 1.0,
            },
            opacity: 1.0,
        };
        let px = |effects: Vec<Effect>| PsdPixels {
            name: "Word".into(),
            left: 5,
            top: 5,
            width: 10,
            height: 10,
            rgba: [0u8, 0, 0, 255].repeat(100),
            opacity: 0.0,
            visible: true,
            blend: BlendMode::Normal,
            clipped: false,
            mask: None,
            effects,
            adjustment: None,
        };
        let drawn = |item: PsdItem| {
            let mut doc = chitrakar_doc::Document::new(20, 20, chitrakar_color::ColorMode::Rgb);
            let (root, first) = (doc.root(), doc.peek_next_id());
            let f = PsdFile {
                width: 20,
                height: 20,
                items: vec![item],
                composite: None,
                lost: Vec::new(),
            };
            for c in f.into_commands(&mut doc, root, 0, first) {
                doc.apply(c).unwrap();
            }
            chitrakar_render::render(&doc).unwrap()
        };
        let p = px(vec![outline.clone()]);
        assert!(takes_fill(&p));
        let s = drawn(filled_by(p, 0.0, 0.5));
        assert!(s.get(10, 10).a < 0.01, "clear inside: {:?}", s.get(10, 10));
        let ring = s.get(4, 10);
        assert!((ring.a - 0.5).abs() < 0.03 && ring.r > 0.4, "{ring:?}");
        let s = drawn(filled_by(px(vec![outline]), 0.4, 1.0));
        assert!((s.get(10, 10).a - 0.4).abs() < 0.02 && s.get(10, 10).r < 0.01);
        assert!(s.get(4, 10).r > 0.95);
    }

    #[test]
    fn a_truncated_file_is_refused_not_panicked_over() {
        let bytes = write(
            4,
            4,
            &[layer("L", [0, 0, 4, 4], solid(4, 4, [1, 2, 3, 255]))],
            &solid(4, 4, [0, 0, 0, 255]),
        );
        for cut in [10, 30, 60, 100, bytes.len() / 2, bytes.len() - 3] {
            let _ = read_psd(&bytes[..cut]);
        }
        assert!(read_psd(b"8BPS\0\x01junk").is_err());
    }

    #[test]
    fn a_see_through_merged_picture_without_its_channel_is_not_panicked_over() {
        // A negative layer count says the merged picture has its own
        // see-through channel; a header of three channels has none to
        // give, and reading it stopped the engine.
        let mut bytes = write(
            4,
            4,
            &[layer("L", [0, 0, 4, 4], solid(4, 4, [1, 2, 3, 255]))],
            &solid(4, 4, [0, 0, 0, 255]),
        );
        bytes[12..14].copy_from_slice(&3u16.to_be_bytes());
        let colour = u32::from_be_bytes(bytes[26..30].try_into().unwrap()) as usize;
        let at = 30 + colour;
        let resources = u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
        let count = at + 4 + resources + 8;
        let n = i16::from_be_bytes([bytes[count], bytes[count + 1]]);
        bytes[count..count + 2].copy_from_slice(&(-n.abs()).to_be_bytes());
        let _ = read_psd(&bytes);
    }
}
