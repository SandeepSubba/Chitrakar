//! PDF export for print handoff.
//!
//! One page sized from the document's pixel dimensions and dpi. Two
//! flavors, chosen by whether the document has a press profile:
//!
//! - **CMYK**: ink is written as ink — authored CMYK fills go into the
//!   file as the values they were typed, sRGB colours and pixels are
//!   separated through the profile — in an ICCBased (N=4) color space
//!   carrying that same profile, which is also the page's output intent,
//!   so a RIP reproduces what soft proofing showed.
//! - **RGB**: sRGB in DeviceRGB.
//!
//! [`export_pdf_document`] draws the document live where PDF has the
//! vocabulary: rectangles (rounded too), ellipses and paths as paths with
//! solid fills and strokes, groups as nested transforms, placed images as
//! image XObjects with their alpha as a soft mask, opacity and blend as
//! graphics states, text as text — each face embedded once as a CID font
//! addressed by glyph id, every glyph placed where the shaper put it (so
//! kerning and ligatures survive) with a ToUnicode map so the words can
//! be found and copied. Gradients are shadings of the engine's own ramp,
//! and a stroke whose width varies is the outline of what it covers;
//! a fade, a blend or a mask on a whole layer is a transparency group and
//! a soft mask; a layer held to the one under it is held by that layer's
//! alpha; effects are a picture beside a layer that stays live. What PDF
//! cannot say — a soft brush or an eraser, a clone — is rendered by the
//! engine alone on the page and placed as an image, trimmed to its ink;
//! an adjustment or filter layer, which changes everything under it,
//! flattens everything under it into one. [`export_pdf`] is the whole
//! composite as one image, which is what the vector writer falls back to.
//!
//! Image data is Flate-compressed (lossless — this is print output, so DCT
//! is not an option). The writer is deliberately small and explicit rather
//! than a PDF library: hand-rolling it keeps the dependency surface honest.

use chitrakar_color::{AuthoredColor, LinearRgba};
use chitrakar_doc::{
    BlendMode, Command, DocError, Document, NodeId, NodeKind, Transform, VectorShape,
};
use flate2::{write::ZlibEncoder, Compression};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Write;

#[derive(Debug, thiserror::Error)]
pub enum PdfError {
    #[error("color conversion failed: {0}")]
    Color(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("document error: {0}")]
    Doc(#[from] DocError),
    #[error("render failed: {0}")]
    Render(String),
}

/// Flatten a premultiplied linear composite to non-linear sRGB over white
/// paper. PDF images here have no alpha; unprinted areas are the page.
fn flatten_to_srgb(pixels: &[LinearRgba]) -> Vec<f32> {
    let mut out = Vec::with_capacity(pixels.len() * 3);
    for px in pixels {
        let over_white = |v: f32| (v + (1.0 - px.a)).clamp(0.0, 1.0);
        out.push(chitrakar_color::linear_to_srgb(over_white(px.r)));
        out.push(chitrakar_color::linear_to_srgb(over_white(px.g)));
        out.push(chitrakar_color::linear_to_srgb(over_white(px.b)));
    }
    out
}

/// The most pixels a picture is drawn at for print: at sixteen bytes a
/// pixel while it is drawn, under a gigabyte.
const PRINT_PIXELS_MOST: f32 = 48_000_000.0;

fn deflate(data: &[u8]) -> Result<Vec<u8>, PdfError> {
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
    enc.write_all(data)?;
    Ok(enc.finish()?)
}

/// Write a one-page PDF containing the composite.
///
/// `dpi` sets the physical page size (pixels / dpi * 72pt). When `cmyk_icc`
/// is given, the page is separated into that profile's ink and the profile
/// travels with the file.
pub fn export_pdf(
    pixels: &[LinearRgba],
    width: u32,
    height: u32,
    dpi: f32,
    cmyk_icc: Option<&[u8]>,
) -> Result<Vec<u8>, PdfError> {
    let srgb = flatten_to_srgb(pixels);

    // Sample data and the color space that describes it.
    let (samples, components) = match cmyk_icc {
        Some(icc) => {
            let sep = chitrakar_color::cms::RgbToCmyk::new(icc).map_err(PdfError::Color)?;
            (sep.separate(&srgb).map_err(PdfError::Color)?, 4)
        }
        None => (
            srgb.iter()
                .map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8)
                .collect(),
            3,
        ),
    };
    let image_stream = deflate(&samples)?;
    let icc_stream = cmyk_icc.map(deflate).transpose()?;

    let pt = 72.0 / dpi.max(1.0);
    let (page_w, page_h) = (width as f32 * pt, height as f32 * pt);

    // Objects are appended in order, each recording its byte offset for the
    // cross-reference table.
    let mut out: Vec<u8> = Vec::with_capacity(image_stream.len() + 4096);
    let mut offsets: Vec<usize> = Vec::new();
    out.extend_from_slice(b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n");

    let obj = |out: &mut Vec<u8>, offsets: &mut Vec<usize>, body: &[u8]| {
        offsets.push(out.len());
        let n = offsets.len();
        out.extend_from_slice(format!("{n} 0 obj\n").as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    };

    // 1 catalog, 2 pages, 3 page, 4 contents, 5 image, [6 icc]
    obj(&mut out, &mut offsets, b"<< /Type /Catalog /Pages 2 0 R >>");
    obj(
        &mut out,
        &mut offsets,
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
    );
    obj(
        &mut out,
        &mut offsets,
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {page_w:.3} {page_h:.3}] \
             /Resources << /XObject << /Im0 5 0 R >> >> /Contents 4 0 R >>"
        )
        .as_bytes(),
    );

    // Content stream: scale the unit image to fill the page.
    let content = format!("q\n{page_w:.3} 0 0 {page_h:.3} 0 0 cm\n/Im0 Do\nQ\n");
    obj(
        &mut out,
        &mut offsets,
        format!(
            "<< /Length {} >>\nstream\n{content}endstream",
            content.len()
        )
        .as_bytes(),
    );

    // ICCBased must be an array holding an *indirect* reference to the
    // profile stream — a stream cannot live inline inside an array.
    let color_space = if icc_stream.is_some() {
        "6 0 R".to_string()
    } else {
        "/DeviceRGB".to_string()
    };
    let mut image_obj = format!(
        "<< /Type /XObject /Subtype /Image /Width {width} /Height {height} \
         /ColorSpace {color_space} /BitsPerComponent 8 /Filter /FlateDecode /Length {} >>\nstream\n",
        image_stream.len()
    )
    .into_bytes();
    image_obj.extend_from_slice(&image_stream);
    image_obj.extend_from_slice(b"\nendstream");
    obj(&mut out, &mut offsets, &image_obj);

    if let Some(icc) = icc_stream {
        // 6: the color space array, referring to 7: the profile stream.
        obj(&mut out, &mut offsets, b"[/ICCBased 7 0 R]");
        let mut icc_obj = format!(
            "<< /N {components} /Filter /FlateDecode /Length {} >>\nstream\n",
            icc.len()
        )
        .into_bytes();
        icc_obj.extend_from_slice(&icc);
        icc_obj.extend_from_slice(b"\nendstream");
        obj(&mut out, &mut offsets, &icc_obj);
    }

    // Cross-reference table and trailer.
    let xref_at = out.len();
    let count = offsets.len() + 1;
    out.extend_from_slice(format!("xref\n0 {count}\n0000000000 65535 f \n").as_bytes());
    for off in &offsets {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!("trailer\n<< /Size {count} /Root 1 0 R >>\nstartxref\n{xref_at}\n%%EOF\n")
            .as_bytes(),
    );
    Ok(out)
}

/// The bezier handle length that draws a quarter circle closest.
const KAPPA: f32 = 0.552_284_8;

/// Draw a document as one PDF page: live vectors where PDF can carry
/// them, the engine's pixels where it cannot (see the module docs).
/// What a page is given for the press beyond its own edge: how far the
/// artwork carries on past the trim, in the document's own pixels, so a
/// background printed to the edge leaves no white sliver when the sheet
/// is cut a hair off; and whether the corners are marked where to cut.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PrintMarks {
    pub bleed: f32,
    pub crop_marks: bool,
    /// How good a JPEG a photograph is written as, of a hundred; nought
    /// writes it exactly, which is six or eight times as large.
    pub jpeg: u8,
}

/// Whether pixels are a photograph's, which a JPEG is made for: few of them
/// the same as the one beside them. A drawing or a screenshot, whose are
/// nearly all, shows what a JPEG does to an edge and is smaller without.
fn like_a_photograph(width: usize, height: usize, rgba8: &[u8]) -> bool {
    if width < 64 || height < 64 {
        return false;
    }
    let (mut pairs, mut same) = (0usize, 0usize);
    for y in (0..height).step_by((height / 64).max(1)) {
        let row = &rgba8[y * width * 4..(y + 1) * width * 4];
        for two in row.windows(8).step_by(4) {
            if two[3] == 0 || two[7] == 0 {
                continue;
            }
            pairs += 1;
            same += usize::from(two[..3] == two[4..7]);
        }
    }
    pairs > 0 && same * 2 < pairs
}

/// The box `t` carries `b` into.
fn carried(t: Transform, b: [f32; 4]) -> [f32; 4] {
    let c = [[b[0], b[1]], [b[2], b[1]], [b[2], b[3]], [b[0], b[3]]]
        .map(|[x, y]| [t.a * x + t.c * y + t.e, t.b * x + t.d * y + t.f]);
    let of = |k: usize, f: fn(f32, f32) -> f32| c.iter().map(|p| p[k]).reduce(f).unwrap_or(0.0);
    [
        of(0, f32::min),
        of(1, f32::min),
        of(0, f32::max),
        of(1, f32::max),
    ]
}

impl PrintMarks {
    /// The bleed as it is used: nothing below nothing, and nothing for
    /// what is not a number.
    fn bleed(&self) -> f32 {
        if self.bleed.is_finite() {
            self.bleed.max(0.0)
        } else {
            0.0
        }
    }
}

/// How far a crop mark starts from the trim, past the bleed, and how long
/// it is, in points: the 3 pt off and 12 pt long a press expects.
const MARK_OFF: f32 = 3.0;
const MARK_LENGTH: f32 = 12.0;
/// The room round a page that carries marks, past the bleed.
const SLUG: f32 = MARK_OFF + MARK_LENGTH + 3.0;

pub fn export_pdf_document(doc: &Document) -> Result<Vec<u8>, PdfError> {
    export_pdf_document_marked(doc, PrintMarks::default())
}

/// The document as a page for the press: carried `marks.bleed` past its
/// edge, the trim and the bleed said in the page's boxes, and crop marks
/// at its corners when asked for.
pub fn export_pdf_document_marked(doc: &Document, marks: PrintMarks) -> Result<Vec<u8>, PdfError> {
    let grouped = doc.runs_as_groups();
    let doc = grouped.as_ref().unwrap_or(doc);
    let icc = doc.cmyk_profile_bytes();
    let mut page = Page {
        doc: bled_frames(doc, marks.bleed())?,
        separate: icc
            .map(chitrakar_color::cms::RgbToCmyk::new)
            .transpose()
            .map_err(PdfError::Color)?,
        objects: Vec::new(),
        pages: Vec::new(),
        xobjects: Vec::new(),
        pictures: std::collections::HashMap::new(),
        forms: Vec::new(),
        plain: None,
        lighting: None,
        meets: None,
        apart: 0,
        within: Vec::new(),
        press: Press::of(icc)?,
        ground: None,
        looks_left: looks_for(doc),
        shadings: Vec::new(),
        gstates: Vec::new(),
        content: String::new(),
        icc_objects: None,
        fonts: Vec::new(),
        view: Transform::default(),
        size: [doc.meta.width as f32, doc.meta.height as f32],
        marks,
    };
    // 1 catalog and 2 pages: reserved, written last, once every page
    // they list has a number. The pages themselves are pushed at the
    // end, after everything they refer to.
    for _ in 0..2 {
        page.objects.push(Vec::new());
    }
    if let Some(icc) = icc {
        let profile = page.push(&stream_object(
            "<< /N 4 /Filter /FlateDecode",
            &deflate(icc)?,
        ));
        let space = page.push(format!("[/ICCBased {profile} 0 R]").as_bytes());
        page.icc_objects = Some((profile, space));
    }
    page.draw_page()?;
    let body = std::mem::take(&mut page.content);
    page.pages.push((body, page.view, page.size));
    page.finish()
}

/// The document with each frame that reaches the page's edge carried past
/// it by the bleed on that side, for the whole page printed: a frame cuts
/// what is in it to its box, and a frame laid over the whole page — a
/// card's ground — bled white, where the same file printed frame by frame
/// bled its colour. Only an upright frame at the top of the page, without
/// a mask (whose own space says where the frame shows); grown about its
/// corner and moved back, with its layers moved on by as much, so
/// everything stays where it was.
fn bled_frames(doc: &Document, bleed: f32) -> Result<Document, PdfError> {
    let mut out = doc.clone();
    if bleed <= 0.0 {
        return Ok(out);
    }
    let (pw, ph) = (doc.meta.width as f32, doc.meta.height as f32);
    let root = doc.root();
    for id in doc.children_of(root)?.to_vec() {
        let node = doc.node(id)?;
        let NodeKind::Artboard { width, height, .. } = node.kind else {
            continue;
        };
        let t = node.transform;
        // A frame a live copy follows is left at its size: the copy,
        // drawn elsewhere on the page, would draw the grown one.
        let copied = doc
            .nodes()
            .any(|(_, n)| matches!(n.kind, NodeKind::Instance { of, .. } if of == id));
        if !node.visible
            || copied
            || node.mask.is_some()
            || t.b.abs() > 1e-6
            || t.c.abs() > 1e-6
            || t.a <= 0.0
            || t.d <= 0.0
        {
            continue;
        }
        let (x0, y0) = (t.e, t.f);
        let (x1, y1) = (t.e + width * t.a, t.f + height * t.d);
        // How far each side goes on, in the frame's own units: from where
        // it stands to the bleed's edge, for a side on the page's edge or
        // past it but short of the bleed's. Only one on the edge used to
        // grow: a frame pulled a little past the trim, as designers do to
        // be sure of it, left a white band in the bleed.
        let reach = |edge: f32, page: f32, outward: f32| -> f32 {
            // How far past the page's edge the side already stands.
            let past = (edge - page) * outward;
            if past > -0.5 && past < bleed {
                bleed - past.max(0.0)
            } else {
                0.0
            }
        };
        let left = reach(x0, 0.0, -1.0) / t.a;
        let top = reach(y0, 0.0, -1.0) / t.d;
        let right = reach(x1, pw, 1.0) / t.a;
        let bottom = reach(y1, ph, 1.0) / t.d;
        if left + top + right + bottom == 0.0 {
            continue;
        }
        grow_frame(&mut out, id, [left, top, right, bottom])?;
    }
    Ok(out)
}

/// A frame grown by `[left, top, right, bottom]` of its own units about
/// its own corner and moved back by as much, with everything it holds
/// moved on by the same, so all of it stays where it was on the page —
/// a frame's box is its trim, and grown it bleeds. Both bleeds go
/// through here: the whole page's (`bled_frames`) and each frame's page
/// (`export_pdf_frames_marked`).
fn grow_frame(
    doc: &mut Document,
    id: NodeId,
    [left, top, right, bottom]: [f32; 4],
) -> Result<(), PdfError> {
    let node = doc.node(id)?;
    let t = node.transform;
    let mut grown = node.kind.clone();
    if let NodeKind::Artboard { width, height, .. } = &mut grown {
        *width += left + right;
        *height += top + bottom;
    }
    doc.apply(Command::SetKind {
        id,
        kind: Box::new(grown),
    })?;
    doc.apply(Command::SetTransform {
        id,
        transform: t.compose(Transform::translation(-left, -top)),
    })?;
    let shift = Transform::translation(left, top);
    for kid in doc.children_of(id)?.to_vec() {
        let transform = shift.compose(doc.node(kid)?.transform);
        doc.apply(Command::SetTransform { id: kid, transform })?;
        // A mask is written in the frame's space, not the layer's, so it
        // is taken along by hand: left where it was, a graduated mask
        // faded a bleed's width off where the page has it, and on a
        // frame's own page a panel's photograph was cut a bleed short.
        if let Some(mask) = doc.node(kid)?.mask.clone() {
            doc.apply(Command::SetMask {
                id: kid,
                mask: Some(Box::new(mask.carried_through(shift))),
            })?;
        }
    }
    Ok(())
}

/// A frame that is a page by itself, taken off what is in it, which is then on
/// the page as it would be with no frame: a frame with an adjustment in it goes
/// down as one picture, and a leaflet's words, which were text while it had one
/// page, were a photograph of them once it had two. The page cuts what is on
/// it as the frame did. Only an upright one of its own size at the top, with
/// nothing of its own but a solid ground or none.
fn lay_bare(doc: &mut Document, frame: NodeId) -> Result<(), PdfError> {
    let node = doc.node(frame)?.clone();
    let NodeKind::Artboard {
        width,
        height,
        background,
        ..
    } = &node.kind
    else {
        return Ok(());
    };
    let t = node.transform;
    let root = doc.root();
    let plain = doc.parent_of(frame) == Some(root)
        && node.opacity >= 1.0
        && node.blend == BlendMode::Normal
        && node.mask.is_none()
        && node.effects.is_empty()
        && !node.clipped
        && (t.a - 1.0).abs() < 1e-6
        && (t.d - 1.0).abs() < 1e-6
        && t.b.abs() < 1e-6
        && t.c.abs() < 1e-6
        && background.as_ref().is_none_or(|c| c.alpha() >= 1.0)
        // (A copy of it is drawn from it.)
        && !doc
            .nodes()
            .any(|(_, n)| matches!(n.kind, NodeKind::Instance { of, .. } if of == frame));
    if !plain {
        return Ok(());
    }
    let kids = doc.children_of(frame)?.to_vec();
    let mut at = doc
        .children_of(root)?
        .iter()
        .position(|c| *c == frame)
        .unwrap_or(0);
    let shape = chitrakar_doc::VectorShape::Rect {
        width: *width,
        height: *height,
        radius: 0.0,
    };
    if let Some(ground) = background {
        let mut under = chitrakar_doc::Node::vector("Ground", shape);
        if let NodeKind::Vector { fill, .. } = &mut under.kind {
            *fill = Some(ground.clone());
        }
        under.transform = t;
        doc.apply(Command::AddNode {
            parent: root,
            index: at,
            node: Box::new(under),
        })?;
        at += 1;
    }
    for (i, kid) in kids.iter().enumerate() {
        let was = doc.node(*kid)?.clone();
        doc.apply(Command::MoveNode {
            id: *kid,
            parent: root,
            index: at + i,
        })?;
        doc.apply(Command::SetTransform {
            id: *kid,
            transform: t.compose(was.transform),
        })?;
        if let Some(mask) = was.mask {
            doc.apply(Command::SetMask {
                id: *kid,
                mask: Some(Box::new(mask.carried_through(t))),
            })?;
        }
        // (The lowest has nothing under it to be held to.)
        if i == 0 && was.clipped {
            doc.apply(Command::SetClipped {
                id: *kid,
                clipped: false,
            })?;
        }
    }
    doc.apply(Command::RemoveNode { id: frame })?;
    Ok(())
}

/// `frames` in the order they stand on the page: along each row, and the rows
/// down. By which was made after which, a page added in the middle of a
/// brochure was its last sheet, and only moving rows of the layers list put it
/// back. Two are in a row where they are level for half of the shorter one.
fn in_reading_order(doc: &Document, frames: &mut Vec<NodeId>) {
    let mut left: Vec<(NodeId, [f32; 4])> = frames
        .iter()
        .map(|id| {
            let at = match chitrakar_render::node_visual_bounds(doc, *id) {
                Ok(chitrakar_render::Bounds::Rect(x0, y0, x1, y1)) => [x0, y0, x1, y1],
                _ => [0.0; 4],
            };
            (*id, at)
        })
        .collect();
    // (Stable: of two in the one place, the one under first, as before.)
    left.sort_by(|a, b| a.1[1].total_cmp(&b.1[1]));
    let mut out = Vec::with_capacity(left.len());
    while let Some((_, first)) = left.first().copied() {
        let level = |b: &[f32; 4]| {
            let shared = b[3].min(first[3]) - b[1].max(first[1]);
            shared >= 0.5 * (b[3] - b[1]).min(first[3] - first[1])
        };
        let (mut row, rest): (Vec<_>, Vec<_>) = left.into_iter().partition(|(_, b)| level(b));
        row.sort_by(|a, b| a.1[0].total_cmp(&b.1[0]));
        out.extend(row.into_iter().map(|(id, _)| id));
        left = rest;
    }
    *frames = out;
}

/// The frames of a document that show, as pages: in the order they stand.
pub fn frames_of(doc: &Document) -> Vec<NodeId> {
    // Every frame that shows, wherever it is: in a group, or inside
    // another frame, as Each frame as a picture finds them. Only those at
    // the top were pages, so frames kept in a group came out as the whole
    // canvas on one page, and a frame in a frame never had one.
    fn gather(doc: &Document, at: NodeId, depth: usize, out: &mut Vec<NodeId>) {
        let Ok(kids) = doc.children_of(at) else {
            return;
        };
        for &id in kids {
            let Ok(node) = doc.node(id) else { continue };
            if !node.visible || depth > chitrakar_doc::MAX_DEPTH {
                continue;
            }
            if chitrakar_render::frame_size(doc, id).is_some() {
                out.push(id);
            }
            if matches!(node.kind, NodeKind::Group | NodeKind::Artboard { .. }) {
                gather(doc, id, depth + 1, out);
            }
        }
    }
    let mut frames: Vec<NodeId> = Vec::new();
    gather(doc, doc.root(), 0, &mut frames);
    in_reading_order(doc, &mut frames);
    frames
}

/// The document's frames as the pages of one file, in the order they stand
/// on the page — a brochure laid out as artboards comes out a brochure.
///
/// Each page shows one frame and is that frame's own size; what lies
/// outside it is off the page rather than drawn, which is what a frame
/// means. A document with no frames has one page, as before.
pub fn export_pdf_frames(doc: &Document) -> Result<Vec<u8>, PdfError> {
    export_pdf_frames_marked(doc, PrintMarks::default())
}

/// The frames as pages for the press, each carried past its edge and
/// marked as `export_pdf_document_marked` marks the document.
pub fn export_pdf_frames_marked(doc: &Document, marks: PrintMarks) -> Result<Vec<u8>, PdfError> {
    let grouped = doc.runs_as_groups();
    let doc = grouped.as_ref().unwrap_or(doc);
    let root = doc.root();
    let frames = frames_of(doc);
    if frames.is_empty() {
        return export_pdf_document_marked(doc, marks);
    }
    let icc = doc.cmyk_profile_bytes();
    let mut page = Page {
        doc: doc.clone(),
        separate: icc
            .map(chitrakar_color::cms::RgbToCmyk::new)
            .transpose()
            .map_err(PdfError::Color)?,
        objects: Vec::new(),
        pages: Vec::new(),
        xobjects: Vec::new(),
        pictures: std::collections::HashMap::new(),
        forms: Vec::new(),
        plain: None,
        lighting: None,
        meets: None,
        apart: 0,
        within: Vec::new(),
        press: Press::of(icc)?,
        ground: None,
        looks_left: looks_for(doc),
        shadings: Vec::new(),
        gstates: Vec::new(),
        content: String::new(),
        icc_objects: None,
        fonts: Vec::new(),
        view: Transform::default(),
        size: [doc.meta.width as f32, doc.meta.height as f32],
        marks,
    };
    for _ in 0..2 {
        page.objects.push(Vec::new());
    }
    if let Some(icc) = icc {
        let profile = page.push(&stream_object(
            "<< /N 4 /Filter /FlateDecode",
            &deflate(icc)?,
        ));
        let space = page.push(format!("[/ICCBased {profile} 0 R]").as_bytes());
        page.icc_objects = Some((profile, space));
    }
    for frame in frames {
        // One frame at a time, with the rest of the page hidden: the
        // drawing is the drawing it always was, and the page's own box
        // is what says which part of it is this page.
        // Put aside into a hidden group rather than hidden themselves, as
        // `place_rendered` does: a live copy of a frame draws the frame
        // only while that is visible, and its page came out blank.
        // At every level down to it, beside the way to it: a frame in a
        // group or in another frame shows with what holds it, and nothing
        // else.
        let mut alone = doc.clone();
        // One in another frame or a group is a page of what it holds, as its
        // picture is (`artboard_pixels`), not of what its holder lets show:
        // standing half out of it, half its page was white.
        if doc.parent_of(frame).is_some_and(|up| up != root) {
            let space = chitrakar_render::ancestor_space(doc, frame);
            let node = doc.node(frame)?;
            let last = alone.children_of(root)?.len();
            for cmd in [
                Command::SetClipped {
                    id: frame,
                    clipped: false,
                },
                Command::MoveNode {
                    id: frame,
                    parent: root,
                    index: last,
                },
                Command::SetTransform {
                    id: frame,
                    transform: space.compose(node.transform),
                },
                Command::SetMask {
                    id: frame,
                    mask: (node.mask.as_ref()).map(|m| Box::new(m.carried_through(space))),
                },
            ] {
                alone.apply(cmd)?;
            }
        }
        let mut chain = vec![frame];
        while let Some(up) = alone.parent_of(*chain.last().unwrap_or(&frame)) {
            chain.push(up);
            if up == root {
                break;
            }
        }
        for pair in chain.windows(2) {
            let (keep, parent) = (pair[0], pair[1]);
            let aside: Vec<NodeId> = alone
                .children_of(parent)?
                .iter()
                .copied()
                .filter(|&id| id != keep)
                .collect();
            if aside.is_empty() {
                continue;
            }
            let holder = alone.peek_next_id();
            alone.apply(Command::AddNode {
                parent,
                index: 0,
                node: Box::new(chitrakar_doc::Node::group("aside")),
            })?;
            alone.apply(Command::SetVisible {
                id: holder,
                visible: false,
            })?;
            for (k, id) in aside.into_iter().enumerate() {
                alone.apply(Command::MoveNode {
                    id,
                    parent: holder,
                    index: k,
                })?;
            }
        }
        // The frame's own box, not what it can touch: a frame cuts what
        // goes into it to its box, so that box is the page — upright, at
        // the size it shows on the page, as exporting the frame as a
        // picture gives it (`artboard_pixels`). A turned frame's page was
        // the upright box *around* it, the frame standing at its angle in
        // the middle of it with corners of nothing round it.
        let node = doc.node(frame)?;
        // A live copy of a frame is a page too, the frame it copies drawn
        // in its place (`frame_size`).
        let Some((width, height)) = chitrakar_render::frame_size(doc, frame) else {
            continue;
        };
        let world = chitrakar_render::ancestor_space(doc, frame).compose(node.transform);
        let (sx, sy) = (
            (world.a * world.a + world.b * world.b).sqrt(),
            (world.c * world.c + world.d * world.d).sqrt(),
        );
        let Some(back) = chitrakar_render::invert(world) else {
            continue;
        };
        let view = Transform {
            a: sx,
            d: sy,
            ..Default::default()
        }
        .compose(back);
        let size = [width * sx, height * sy];
        if !(size[0] > 0.0 && size[1] > 0.0 && size[0].is_finite() && size[1].is_finite()) {
            continue;
        }
        // The frame's page is the frame's contents, as exporting the
        // frame as a picture gives them (`artboard_pixels`): a frame held
        // to the layer under it, alone with that layer hidden, showed
        // nothing at all, and its page was blank.
        // And what holds it, set aside from the layer under each: a group
        // held to the layer below it, with that layer now in the hidden
        // group beside it, was held to nothing and its frame's page blank.
        for &id in chain.iter().filter(|&&id| id != root) {
            if alone.node(id).is_ok_and(|n| n.clipped) {
                alone.apply(Command::SetClipped { id, clipped: false })?;
            }
        }
        // For the press the frame reaches out by the bleed, for this page
        // only: a frame cuts what is in it to its box and its box is the
        // trim, so otherwise its page bled nothing but white. Grown about
        // its own corner and moved back by as much, with its layers moved
        // on by the same, everything stays where it was on the page. A
        // frame with a mask keeps its box: the mask is in the frame's own
        // space and says where the frame shows, bleed or none.
        // A live copy keeps its box: growing it would mean growing the
        // frame it copies, which is another page of its own.
        let bleed = marks.bleed();
        if bleed > 0.0 && node.mask.is_none() && matches!(node.kind, NodeKind::Artboard { .. }) {
            let (bx, by) = (bleed / sx, bleed / sy);
            grow_frame(&mut alone, frame, [bx, by, bx, by])?;
        }
        lay_bare(&mut alone, frame)?;
        page.doc = alone;
        page.view = view;
        page.size = size;
        page.content.clear();
        page.draw_page()?;
        let body = std::mem::take(&mut page.content);
        page.pages.push((body, view, size));
    }
    page.finish()
}

/// A stretch's glyphs shown one by one, each on its own matrix: the
/// shaper's position, turned the way its baseline runs, y turned back up
/// for the glyph, and the lean a synthesized italic would draw with.
///
/// A cluster whose glyphs do not copy out as its text — a Devanagari
/// syllable, a letter with its vowel marks, an accent drawn apart — is
/// marked with the text it stands for (`/ActualText`): the ToUnicode map
/// gives each glyph one text, the cluster's went to its first glyph, and
/// its marks and matras had none, so a reader made characters up for
/// them and "नमस्ते" copied out as junk.
/// A cluster's text as a reader is given it: a right-to-left cluster of
/// more than one character in the order it is drawn. A reader turns a
/// right-to-left run back into reading order a character at a time, so a
/// lam-alef written "لا" came back "ال" — "no" copied out as "the" — and
/// a pointed Hebrew letter with its vowel first.
fn as_drawn(text: &str) -> String {
    let rtl = text.chars().any(|c| {
        matches!(c as u32, 0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF | 0x10800..=0x10FFF | 0x1E800..=0x1EFFF)
    });
    if rtl && text.chars().nth(1).is_some() {
        text.chars().rev().collect()
    } else {
        text.to_string()
    }
}

/// A glyph's width as the file says it, in thousandths of the em: a whole
/// number, which is all PDFium reads of one. Said to a ten-thousandth, it
/// dropped the rest, and a line's letters crept left by the sum of them —
/// a pixel by the end of a long one. What is rounded off is made up in the
/// line's own array (`show_glyphs`).
fn declared_width(advance: f32) -> f32 {
    advance.round()
}

fn show_glyphs(
    content: &mut String,
    run: &chitrakar_render::text::PlacedRun,
    mapped: &dyn Fn(u16) -> String,
) {
    let mut open = false;
    // The glyphs being shown together: along one baseline, each placed by
    // what the file says the last one's width is and how far off that the
    // next one is. Shown one at a time, each on a matrix of its own, lines
    // of a fixed-width face with their letters one over another were read
    // by PDFium as columns, and copied out a letter a line.
    let mut line = String::new();
    // Where that line began, where the file's widths put the pen, and how
    // many it holds.
    let mut at: Option<(&chitrakar_render::text::PlacedGlyph, f32, usize)> = None;
    fn put(content: &mut String, line: &mut String, count: usize) {
        if count == 1 {
            let _ = writeln!(content, "{line} Tj");
        } else if count > 1 {
            // The matrix, and then the glyphs as one array.
            let split = line.find('<').unwrap_or(0);
            let (matrix, glyphs) = line.split_at(split);
            let _ = writeln!(content, "{matrix}[{glyphs}] TJ");
        }
        line.clear();
    }
    let declared = |id: u16| {
        let w = if (id as usize) < run.face.glyph_count {
            declared_width(run.face.advance(id))
        } else {
            1000.0
        };
        w * run.em / 1000.0
    };
    for (k, g) in run.glyphs.iter().enumerate() {
        if !g.text.is_empty() {
            let starts_marked = {
                let rest = run.glyphs[k + 1..].iter().take_while(|n| n.text.is_empty());
                let copied: String = std::iter::once(g)
                    .chain(rest)
                    .map(|n| mapped(n.id))
                    .collect();
                copied != as_drawn(&g.text)
            };
            if open || starts_marked {
                put(content, &mut line, at.map_or(0, |a| a.2));
                at = None;
            }
            if open {
                content.push_str("EMC\n");
                open = false;
            }
            // The cluster: this glyph and the ones after it that share
            // its text. Marked when what its glyphs copy out as is not
            // its text.
            let rest = run.glyphs[k + 1..].iter().take_while(|n| n.text.is_empty());
            let copied: String = std::iter::once(g)
                .chain(rest)
                .map(|n| mapped(n.id))
                .collect();
            // A cluster that copies out as anything but its text is marked
            // with its text in the order it is drawn (`as_drawn`), which
            // poppler (pdftotext, Evince, Okular) turns back a character at
            // a time with the rest of the right-to-left line. Given in
            // reading order for PDFium's sake, poppler put a Hebrew
            // letter's points and Arabic's harakat before their letters —
            // 13 pointed words of 18 copied right before, 3 after. PDFium
            // reverses it the other way: a limit, written down.
            let text = as_drawn(&g.text);
            if copied != text {
                let utf16: String = text.encode_utf16().map(|u| format!("{u:04X}")).collect();
                let _ = writeln!(content, "/Span << /ActualText <FEFF{utf16}> >> BDC");
                open = true;
            }
        }
        // (A quarter turn's cosine is a few hundred-millionths, not nought.)
        let whole = |v: f32| if v.abs() < 1e-6 { 0.0 } else { v };
        let (sin, cos) = g.angle.sin_cos();
        let (sin, cos) = (whole(sin), whole(cos));
        let lean = run.lean;
        if let Some((first, pen, count)) = at {
            let (dx, dy) = (g.x - first.x, g.y - first.y);
            let along = dx * cos + dy * sin;
            let off = (dy * cos - dx * sin).abs();
            let back = pen - along;
            if g.angle == first.angle
                && off < run.em * 1e-4
                && run.em > 0.0
                && back.abs() < run.em * 4.0
                && count < 512
            {
                let by = num(back * 1000.0 / run.em);
                if by != "0" {
                    let _ = write!(line, " {by} ");
                }
                let _ = write!(line, "<{:04X}>", g.id);
                at = Some((first, along + declared(g.id), count + 1));
                continue;
            }
        }
        put(content, &mut line, at.map_or(0, |a| a.2));
        at = Some((g, declared(g.id), 1));
        let _ = write!(
            line,
            "{} {} {} {} {} {} Tm <{:04X}>",
            num(cos),
            num(sin),
            num(lean * cos + sin),
            num(lean * sin - cos),
            num(g.x),
            num(g.y),
            g.id
        );
    }
    put(content, &mut line, at.map_or(0, |a| a.2));
    if open {
        content.push_str("EMC\n");
    }
}

/// One page under construction: the objects so far (index + 1 is the
/// object number), the resources the content stream names, and the
/// content itself, in document pixels — the page's own transform maps
/// those to points and turns y downwards.
struct Page {
    /// Where the page being drawn looks: document pixels carried into the
    /// page's own, whose corner is the page's corner. The identity for a
    /// page of the whole document; for a frame's page, the frame's own
    /// placement undone and its size on the page put back, so the frame
    /// stands upright at its corner.
    view: Transform,
    /// That page's size, in its own pixels. What goes as pixels is
    /// rendered over it through `view`, since it is what the page shows —
    /// rendered over the document's own rectangle instead, a frame
    /// reaching past the document's edge lost everything past it that was
    /// not a live vector, and its page was white there.
    size: [f32; 2],
    /// The document this page draws. Owned, because exporting the
    /// frames as pages draws a differently-hidden copy of it per page
    /// while keeping one pool of objects for the file.
    doc: Document,
    /// The press separation, when the document has a profile: the file
    /// is then written in ink.
    separate: Option<chitrakar_color::cms::RgbToCmyk>,
    objects: Vec<Vec<u8>>,
    /// The pages written so far: each a finished content stream, the view
    /// it was drawn through and its size (`view`, `size`). One page for
    /// the whole document, or one per frame.
    pages: Vec<(String, Transform, [f32; 2])>,
    xobjects: Vec<(String, usize)>,
    /// Pictures written, by their size and a hash of their pixels: one
    /// photograph placed sixty times was written sixty times, a gigabyte
    /// of PDF for thirty, and the engine ran out of memory writing it.
    pictures: std::collections::HashMap<(u32, u32, u64), String>,
    /// Transparency groups: the object number reserved for each and what
    /// it draws. Written at the end, once the resources every content
    /// stream shares are known.
    /// A soft mask's group is the third: grey, read for its luminosity.
    forms: Vec<(usize, String, bool)>,
    /// A layer being drawn as what a hold reads (`as_group`): its alpha as
    /// the engine takes it, before its own effects, which go down beside
    /// it on the page but are no part of what holds.
    plain: Option<NodeId>,
    /// A blended layer being drawn plainly, lit, into the group its blend
    /// is laid down by (`draw_node_held`): what goes under it is already
    /// down outside.
    lighting: Option<NodeId>,
    /// What the layer being drawn is laid over, for its fade to be written as
    /// what it comes to there (`Meets`).
    meets: Option<std::rc::Rc<Meets>>,
    /// How many groups of their own what is drawn is inside, where what is
    /// under it is not the page.
    apart: usize,
    /// The groups of their own it is inside that come down on the page as
    /// they are, outermost first, and how much of each shows (`Below`).
    within: Vec<(NodeId, f32)>,
    /// The press's profile, for what a see-through ink comes to in it.
    press: Option<std::rc::Rc<Press>>,
    /// What is under a layer not looked under, once it is asked (`unseen`).
    ground: Option<Below>,
    /// How many more layers are looked at for it.
    looks_left: usize,
    /// Gradients, as shadings the content paints with `sh`.
    shadings: Vec<(String, usize)>,
    gstates: Vec<(String, usize)>,
    content: String,
    /// (profile stream, colour space array) object numbers, in ink.
    icc_objects: Option<(usize, usize)>,
    /// Faces the page sets type in, each written once at the end: the
    /// file to embed, the resource name the content uses, and the text
    /// each glyph used so far stands for, for the ToUnicode map.
    fonts: Vec<FontUse>,
    /// The bleed and crop marks every page is given.
    marks: PrintMarks,
}

struct FontUse {
    face: chitrakar_render::text::FaceFile,
    resource: String,
    unicode: BTreeMap<u16, String>,
    /// The character each glyph stands for on its own, from the face's
    /// character map (`FaceFile::glyph_chars`).
    chars: std::collections::HashMap<u16, char>,
}

/// Whether what a layer draws depends on what is already under it in a
/// way PDF cannot say: an adjustment or a filter changes it, a clone
/// layer lifts from it, and a copy of any of the three does the same
/// where the copy stands. A *group* holding one is not among them — the
/// engine isolates such a group, so what is inside it works only on
/// what is inside it, and the group drawn on its own is already right.
fn works_on_what_is_under(doc: &Document, id: NodeId) -> bool {
    matches!(
        doc.node(id).map(|n| &n.kind),
        Ok(NodeKind::Adjustment(_) | NodeKind::Filter(_) | NodeKind::Clone { .. })
    ) || chitrakar_render::rewrites_what_is_under_it(doc, id)
        || chitrakar_render::copies_a_clone(doc, id)
        // Or it meets it by a blend PDF has no name for.
        || doc.node(id).is_ok_and(|n| {
            let blend = landing_blend(doc, id, n);
            blend != blend.in_the_spec()
        })
}

/// Whether the engine draws a layer where it stands for what it holds or
/// copies: an upright frame with a blended layer in it, a copy of one, or
/// a copy of a blended layer that wears effects. On a surface of its own
/// the blend has no page to meet. Held to a layer, or a copy with effects
/// of its own, it is drawn on one all the same.
fn lays_in_place(doc: &Document, id: NodeId) -> bool {
    if doc.node(id).is_ok_and(|n| {
        n.clipped || (matches!(n.kind, NodeKind::Instance { .. }) && !n.effects.is_empty())
    }) {
        return false;
    }
    let space = chitrakar_render::ancestor_space(doc, id);
    if chitrakar_render::frame_in_place(doc, id, space).unwrap_or(false)
        || chitrakar_render::copies_a_frame_in_place(doc, id, space)
    {
        return true;
    }
    let Ok(NodeKind::Instance { of, .. }) = doc.node(id).map(|n| &n.kind) else {
        return false;
    };
    doc.node(*of)
        .is_ok_and(|o| o.blend != BlendMode::Normal && !o.effects.is_empty())
        && chitrakar_render::copy_children(doc, id).is_ok_and(|parts| parts.is_empty())
}

/// Whether a layer that has to go as pixels cannot go as pixels of its
/// own, laid down by one blend: one drawn where it stands
/// (`lays_in_place`), or one blended with several effects on a side, or
/// with one and the layer itself, each of which meets the page by the
/// blend in turn. (Two that multiply the page in turn multiply it by the
/// two multiplied, and so with the others of that kind: those can go.)
/// What is under it goes into the picture with it.
fn reads_what_is_under(doc: &Document, id: NodeId) -> bool {
    lays_in_place(doc, id)
        || doc.node(id).is_ok_and(|n| {
            n.blend != BlendMode::Normal
                && [false, true]
                    .iter()
                    .any(|&over| n.effects.iter().filter(|e| e.over() == over).count() > 1)
                || !matches!(
                    n.blend,
                    BlendMode::Normal
                        | BlendMode::Multiply
                        | BlendMode::Screen
                        | BlendMode::Darken
                        | BlendMode::Lighten
                ) && n.effects.iter().any(|e| {
                    !e.over()
                        && e.draws()
                        && !matches!(
                            e,
                            chitrakar_doc::Effect::ColorOverlay { .. }
                                | chitrakar_doc::Effect::Blur { .. }
                        )
                })
        })
}

/// How many pixels out from what is painted an image's colour is carried
/// into what is not (`bleed`): further than any reader's filter reaches
/// over a picture oversampled four times for print.
const BLEED: usize = 8;

/// An image's pixels with the colour of what is painted carried out into
/// the pixels that are not, or `None` when every pixel is painted.
///
/// A PDF image keeps its colour and its alpha apart — the alpha is a soft
/// mask, another image — and a reader that smooths a picture as it
/// scales it smooths the two apart, without weighing one by the other.
/// So the colour a fully transparent pixel happens to hold is mixed into
/// its painted neighbours': written as black, as straight pixels with no
/// alpha are, every edge of every picture came out dark. A layer laid at
/// a fractional place, its edge half a page pixel in, was a quarter
/// darker along it in ghostscript, where the engine's page had the
/// layer's own colour — found by comparing colour on pages nobody wrote
/// with nothing translucent on them. Carried out from the edge, the
/// colour under the transparent pixels is the colour beside them, and
/// mixing it in changes nothing.
///
/// Out from what is painted one ring at a time, each pixel taking the
/// average of its painted neighbours, which costs what the edge is long
/// rather than what the page is large.
fn bleed(width: usize, height: usize, rgba8: &[u8]) -> Option<Vec<u8>> {
    let n = width * height;
    if rgba8.len() < n * 4 || rgba8.chunks(4).all(|p| p[3] == 255) {
        return None;
    }
    let mut out = rgba8.to_vec();
    let mut done: Vec<bool> = rgba8.chunks(4).map(|p| p[3] > 0).collect();
    let around = |i: usize| {
        let (x, y) = ((i % width) as isize, (i / width) as isize);
        (-1isize..=1)
            .flat_map(move |dy| (-1isize..=1).map(move |dx| (x + dx, y + dy)))
            .filter(move |&(nx, ny)| {
                (nx, ny) != (x, y)
                    && nx >= 0
                    && ny >= 0
                    && (nx as usize) < width
                    && (ny as usize) < height
            })
            .map(move |(nx, ny)| ny as usize * width + nx as usize)
    };
    let mut ring: Vec<usize> = (0..n)
        .filter(|&i| !done[i] && around(i).any(|k| done[k]))
        .collect();
    for _ in 0..BLEED {
        if ring.is_empty() {
            break;
        }
        let colours: Vec<[u8; 3]> = ring
            .iter()
            .map(|&i| {
                let (mut sum, mut count) = ([0u32; 3], 0u32);
                for k in around(i).filter(|&k| done[k]) {
                    for c in 0..3 {
                        sum[c] += out[k * 4 + c] as u32;
                    }
                    count += 1;
                }
                sum.map(|v| ((v + count / 2) / count.max(1)) as u8)
            })
            .collect();
        for (&i, c) in ring.iter().zip(&colours) {
            out[i * 4..i * 4 + 3].copy_from_slice(c);
            done[i] = true;
        }
        let mut next: Vec<usize> = ring
            .iter()
            .flat_map(|&i| around(i))
            .filter(|&k| !done[k])
            .collect();
        next.sort_unstable();
        next.dedup();
        ring = next;
    }
    Some(out)
}

fn stream_object(dict_head: &str, data: &[u8]) -> Vec<u8> {
    let mut body = format!("{dict_head} /Length {} >>\nstream\n", data.len()).into_bytes();
    body.extend_from_slice(data);
    body.extend_from_slice(b"\nendstream");
    body
}

/// A see-through layer's own colours and those under it, point by point.
///
/// The page mixes the two in light, and a reader of the file as they are
/// shown: black at half over white is 188 on the page and was 127 in the file,
/// and every shadow in it was as much too dark. So a fade is written as the
/// one that comes to the page's colour over what is really there.
#[derive(Default)]
struct Meets {
    pairs: Vec<Pair>,
    /// How solid the layer is of itself, on the whole: what its mask lets
    /// through of a half-clear layer is a share of that half.
    solid: f32,
    /// Where the file is in ink, which a reader mixes as ink.
    press: Option<std::rc::Rc<Press>>,
    /// The layer's own ink, where it is of one and that is said.
    ink: Option<[f32; 4]>,
}

/// A colour of a layer's, what is under it there, and over how many of the
/// points looked at.
struct Pair {
    own: [f32; 3],
    below: Below,
    points: f32,
    /// What the file shows there, from none of the layer to all of it.
    file: Vec<[f32; 3]>,
}

/// The press's profile both ways.
struct Press {
    to: chitrakar_color::cms::RgbToCmyk,
    from: chitrakar_color::cms::CmykCms,
}

impl Press {
    fn of(icc: Option<&[u8]>) -> Result<Option<std::rc::Rc<Self>>, PdfError> {
        let Some(icc) = icc else { return Ok(None) };
        Ok(Some(std::rc::Rc::new(Self {
            to: chitrakar_color::cms::RgbToCmyk::new(icc).map_err(PdfError::Color)?,
            from: chitrakar_color::cms::CmykCms::new(icc).map_err(PdfError::Color)?,
        })))
    }

    fn ink(&self, shown: [f32; 3]) -> [f32; 4] {
        let ink = self.to.separate(&shown).unwrap_or_default();
        std::array::from_fn(|k| ink.get(k).map_or(0.0, |v| f32::from(*v) / 255.0))
    }

    fn printed(&self, [c, m, y, k]: [f32; 4]) -> [f32; 3] {
        let p = self.from.to_working(c, m, y, k, 1.0);
        [p.r, p.g, p.b].map(chitrakar_color::linear_to_srgb)
    }
}

/// What is under a point of a layer.
#[derive(Clone, Copy)]
struct Below {
    /// Its own colour, and how much of it there is: the rest is paper, which
    /// shows through as the screen shows it, mixed as the colours are.
    colour: [f32; 3],
    solid: f32,
    /// How much of what is laid there reaches it: less than all of it where
    /// a layer in a faded group lies on nothing of the group's, and so on
    /// the page through the group's own fade, which is written once.
    through: f32,
    /// Seen past a group that holds nothing here: a blend in the group meets
    /// none of it.
    past: bool,
}

impl Below {
    const PAPER: Self = Self {
        colour: [1.0; 3],
        solid: 0.0,
        through: 1.0,
        past: false,
    };

    /// A colour with nothing of the paper through it.
    fn solid(colour: [f32; 3]) -> Self {
        Self {
            colour,
            solid: 1.0,
            through: 1.0,
            past: false,
        }
    }

    /// What a whole colour comes to here by its blend: what a fade of it is
    /// then a fade to, as it is to the colour itself with none.
    fn blended(&self, own: [f32; 3], blend: BlendMode) -> [f32; 3] {
        if blend == BlendMode::Normal || self.past {
            return own;
        }
        let met = chitrakar_render::blended(own, self.colour, blend);
        [0, 1, 2].map(|k| own[k] + (met[k] - own[k]) * self.solid)
    }

    /// With `a` of an effect's own colour laid over it first.
    fn under(&self, own: [f32; 3], a: f32) -> Self {
        let light = chitrakar_color::srgb_to_linear;
        let solid = a + self.solid * (1.0 - a);
        if a <= 0.0 || solid <= 0.0 {
            return *self;
        }
        let colour = [0, 1, 2].map(|k| {
            let rest = light(self.colour[k]) * self.solid * (1.0 - a);
            chitrakar_color::linear_to_srgb((light(own[k]) * a + rest) / solid)
        });
        Self {
            colour,
            solid,
            ..*self
        }
    }

    /// What the page shows with `a` of `own` laid there.
    fn with(&self, own: [f32; 3], a: f32) -> [f32; 3] {
        let light = chitrakar_color::srgb_to_linear;
        let rest = self.solid * (1.0 - a);
        let all = a + rest;
        if all <= 1e-6 {
            return [1.0; 3];
        }
        [0, 1, 2].map(|k| {
            let lit = (light(own[k]) * a + light(self.colour[k]) * rest) / all;
            chitrakar_color::linear_to_srgb(lit) * all + (1.0 - all)
        })
    }
}

impl Meets {
    fn of(
        points: impl IntoIterator<Item = ([f32; 3], Below)>,
        solid: f32,
        press: Option<std::rc::Rc<Press>>,
        ink: Option<[f32; 4]>,
    ) -> Self {
        // (The same colour over the same is looked at once: most layers are
        // of a few.)
        let mut met: Vec<([u8; 8], Pair)> = Vec::new();
        for (own, below) in points {
            let [a, b, c] = own;
            let [d, e, f] = below.colour;
            let key = [a, b, c, d, e, f, below.solid, below.through].map(|v| (v * 63.0) as u8);
            match met.iter_mut().find(|(k, _)| *k == key) {
                Some((_, pair)) => pair.points += 1.0,
                None => met.push((
                    key,
                    Pair {
                        own,
                        below,
                        points: 1.0,
                        file: Vec::new(),
                    },
                )),
            }
        }
        for (_, pair) in &mut met {
            let (own, below) = (pair.own, pair.below);
            pair.file = match &press {
                None if below.through < 1.0 => {
                    vec![below.with(own, 0.0), below.with(own, below.through)]
                }
                None => vec![below.with(own, 0.0), own],
                Some(press) => {
                    let most = match below.through {
                        t if t < 1.0 => {
                            let whole = Below {
                                through: 1.0,
                                ..below
                            };
                            Self::of([(own, whole)], 1.0, Some(press.clone()), ink).share(t)
                        }
                        _ => 1.0,
                    };
                    let from = press.ink(below.with(own, 0.0));
                    let to = ink.unwrap_or_else(|| press.ink(own));
                    (0..=12)
                        .map(|i| {
                            let s = i as f32 / 12.0 * most;
                            press.printed([0, 1, 2, 3].map(|k| from[k] + (to[k] - from[k]) * s))
                        })
                        .collect()
                }
            };
        }
        Self {
            pairs: met.into_iter().map(|(_, pair)| pair).collect(),
            solid,
            press,
            ink,
        }
    }

    /// The share of a layer to write where the page lets `a` of it through.
    fn share(&self, a: f32) -> f32 {
        if !(a > 0.0 && a < 1.0) {
            return a;
        }
        // (On paper alone, a share is what the page's is.)
        if self.press.is_none() && self.pairs.iter().all(|p| p.below.solid <= 0.0) {
            return a;
        }
        // What each point is to come to: as the press would print it, where
        // it is for one.
        let to: Vec<[f32; 3]> = self
            .pairs
            .iter()
            .map(|p| {
                let shown = p.below.with(p.own, a * p.below.through);
                match &self.press {
                    Some(press) => press.printed(press.ink(shown)),
                    None => shown,
                }
            })
            .collect();
        let alike = |p: &Pair| {
            let (from, whole) = (p.file[0], p.file[p.file.len() - 1]);
            (0..3).all(|k| (whole[k] - from[k]).abs() < 0.01)
        };
        if self.pairs.iter().all(alike) {
            return a;
        }
        // The one that leaves the least the furthest off: where a colour lies
        // over its opposite, red wants one share and blue another, and the
        // least on the whole leaned to one of them and changed the hue.
        let off = |s: f32| -> f32 {
            let worst = |(p, to): (&Pair, &[f32; 3])| {
                let at = s * (p.file.len() - 1) as f32;
                let i = (at as usize).min(p.file.len() - 2);
                let (from, next, part) = (p.file[i], p.file[i + 1], at - i as f32);
                let most = (0..3)
                    .map(|k| (from[k] + (next[k] - from[k]) * part - to[k]).abs())
                    .fold(0.0, f32::max);
                most * most * p.points
            };
            self.pairs.iter().zip(&to).map(worst).sum()
        };
        let (mut low, mut high) = (0.0f32, 1.0f32);
        for _ in 0..24 {
            let (p, q) = (low + (high - low) / 3.0, high - (high - low) / 3.0);
            if off(p) < off(q) {
                high = q;
            } else {
                low = p;
            }
        }
        0.5 * (low + high)
    }

    /// The same for what is drawn into a group that lands with `fade`.
    fn faded(&self, fade: f32) -> Self {
        let points = self.pairs.iter().flat_map(|p| {
            let through = p.below.through * fade;
            let point = (p.own, Below { through, ..p.below });
            std::iter::repeat_n(point, p.points as usize)
        });
        Self::of(points, self.solid, self.press.clone(), self.ink)
    }
}

/// How many layers a document's PDF looks under: each look draws a little of
/// it, from a copy with what is over the layer put away.
fn looks_for(doc: &Document) -> usize {
    (200_000 / doc.nodes().count().max(1)).clamp(20, 300)
}

impl Page {
    /// The document with nothing of `id` in it, nor of what lies over it.
    fn beneath(&self, id: NodeId) -> Result<Document, PdfError> {
        let mut out = self.doc.clone();
        let mut at = id;
        while let Some(up) = self.doc.parent_of(at) {
            let kids = self.doc.children_of(up)?;
            let from = kids.iter().position(|k| *k == at).unwrap_or(0) + usize::from(at != id);
            for kid in &kids[from..] {
                out.apply(Command::SetVisible {
                    id: *kid,
                    visible: false,
                })?;
            }
            at = up;
        }
        Ok(out)
    }

    /// `doc` drawn small over a box of the page, on white paper, as it shows.
    fn glance(
        doc: &Document,
        [x0, y0, x1, y1]: [f32; 4],
        [w, h]: [u32; 2],
        showing: chitrakar_render::Showing,
    ) -> Result<Vec<([f32; 3], f32)>, PdfError> {
        let mut surface = chitrakar_render::Surface::new(w, h);
        let clip = chitrakar_render::ClipRect {
            x0: 0,
            y0: 0,
            x1: w,
            y1: h,
        };
        let (sx, sy) = (w as f32 / (x1 - x0), h as f32 / (y1 - y0));
        let at = Transform {
            a: sx,
            d: sy,
            e: -x0 * sx,
            f: -y0 * sy,
            ..Default::default()
        };
        chitrakar_render::render_showing_at(doc, &mut surface, clip, at, showing)?;
        let shown = |v: f32| chitrakar_color::linear_to_srgb(v.clamp(0.0, 1.0));
        Ok(surface
            .pixels
            .iter()
            .map(|p| ([shown(p.r), shown(p.g), shown(p.b)], p.a))
            .collect())
    }

    /// The part of the page a layer and its effects show on.
    fn seen_box(&self, id: NodeId) -> Option<[f32; 4]> {
        let Ok(chitrakar_render::Bounds::Rect(x0, y0, x1, y1)) =
            chitrakar_render::node_visual_bounds(&self.doc, id)
        else {
            return None;
        };
        let (w, h) = (self.doc.meta.width as f32, self.doc.meta.height as f32);
        let b = [x0.max(0.0), y0.max(0.0), x1.min(w), y1.min(h)];
        (b[2] - b[0] > 0.01 && b[3] - b[1] > 0.01).then_some(b)
    }

    /// What is under a layer over a box of the page.
    fn under(&self, id: NodeId, at: [f32; 4], grid: [u32; 2]) -> Result<Vec<Below>, PdfError> {
        let doc = self.beneath(id)?;
        let seen = Self::glance(&doc, at, grid, chitrakar_render::Showing::Everything)?;
        Ok(seen
            .into_iter()
            .map(|(c, solid)| match solid > 0.004 {
                true => Below {
                    colour: Self::whole(c, solid),
                    solid,
                    through: 1.0,
                    past: false,
                },
                false => Below::PAPER,
            })
            .collect())
    }

    /// What is taken to be under a layer where no looks are left: paper, or
    /// white where the most of the page is covered.
    fn unseen(&mut self) -> Result<Below, PdfError> {
        if let Some(below) = self.ground {
            return Ok(below);
        }
        let (w, h) = (self.doc.meta.width as f32, self.doc.meta.height as f32);
        let everything = chitrakar_render::Showing::Everything;
        let seen = Self::glance(&self.doc, [0.0, 0.0, w, h], [16, 16], everything)?;
        let solid = seen.iter().map(|(_, a)| a).sum::<f32>() / seen.len() as f32;
        let below = match solid > 0.5 {
            true => Below::solid([1.0; 3]),
            false => Below::PAPER,
        };
        self.ground = Some(below);
        Ok(below)
    }

    /// [`Self::under`], for a layer that may be in a group of its own: over
    /// what the group holds under it, that alone, since the group is made
    /// apart and laid down whole; over nothing of it, the page through it.
    fn below(&self, id: NodeId, at: [f32; 4], grid: [u32; 2]) -> Result<Vec<Below>, PdfError> {
        let page = self.under(id, at, grid)?.into_iter();
        let Some((group, _)) = self.within.last().copied() else {
            return Ok(page.collect());
        };
        let mut bare = self.beneath(id)?;
        Self::strip(&mut bare, group)?;
        let held = Self::glance(&bare, at, grid, chitrakar_render::Showing::Alone(group))?;
        let through = self.within.iter().map(|(_, fade)| fade).product();
        Ok(page
            .zip(held)
            .map(|(page, (c, a))| match a > 0.5 {
                true => Below::solid(Self::whole(c, a)),
                false => Below {
                    through,
                    past: true,
                    ..page
                },
            })
            .collect())
    }

    /// A glance's colour where it lets some through, as it is of itself.
    fn whole(c: [f32; 3], a: f32) -> [f32; 3] {
        let light = chitrakar_color::srgb_to_linear;
        c.map(|v| chitrakar_color::linear_to_srgb((light(v) / a).min(1.0)))
    }

    /// A layer with nothing of what is done to it as it lands.
    fn strip(doc: &mut Document, id: NodeId) -> Result<(), PdfError> {
        for cmd in [
            Command::SetOpacity { id, opacity: 1.0 },
            Command::SetMask { id, mask: None },
            Command::SetEffects {
                id,
                effects: Vec::new(),
            },
            Command::SetClipped { id, clipped: false },
        ] {
            doc.apply(cmd)?;
        }
        Ok(())
    }

    /// Whether a layer laid down now meets the page, and if so whether there
    /// are looks left to see what of it.
    fn looks(&mut self) -> Option<bool> {
        if self.apart > 0 {
            return None;
        }
        let left = self.looks_left > 0;
        self.looks_left -= usize::from(left);
        Some(left)
    }

    /// What a layer meets, where it lets something through.
    fn meets_of(&mut self, id: NodeId) -> Result<Option<std::rc::Rc<Meets>>, PdfError> {
        let node = self.doc.node(id)?;
        let seen_through = node.opacity < 1.0
            || node.mask.is_some()
            || match &node.kind {
                NodeKind::Vector {
                    fill,
                    stroke,
                    gradient,
                    ..
                } => {
                    let clear = |c: &AuthoredColor| c.alpha() < 1.0;
                    fill.as_ref().is_some_and(clear)
                        || stroke.as_ref().is_some_and(|s| s.alphas().0 < 1.0)
                        || gradient
                            .as_ref()
                            .is_some_and(|g| g.stops().iter().any(|s| clear(&s.color)))
                }
                NodeKind::Text(t) => {
                    t.fill.alpha() < 1.0
                        || t.runs
                            .iter()
                            .any(|r| r.fill.as_ref().is_some_and(|c| c.alpha() < 1.0))
                }
                NodeKind::Paint { strokes } => strokes
                    .iter()
                    .any(|s| s.opacity < 1.0 || s.color.alpha() < 1.0),
                NodeKind::Artboard {
                    background: Some(c),
                    ..
                } => c.alpha() < 1.0,
                _ => false,
            };
        // A frame's own is its ground: what stands on it meets it by itself.
        let ground = match &node.kind {
            NodeKind::Artboard {
                background: Some(c),
                ..
            } if node.opacity >= 1.0 && node.mask.is_none() => {
                let c = chitrakar_color::to_working(&c.with_alpha(1.0));
                Some([c.r, c.g, c.b].map(chitrakar_color::linear_to_srgb))
            }
            _ => None,
        };
        let ink = |c: &AuthoredColor| match c.flat() {
            AuthoredColor::Cmyk { c, m, y, k, .. } => Some([*c, *m, *y, *k]),
            _ => None,
        };
        let ink = match &node.kind {
            NodeKind::Vector {
                fill: Some(c),
                stroke: None,
                gradient: None,
                ..
            } => ink(c),
            NodeKind::Text(t) if t.runs.is_empty() => ink(&t.fill),
            _ => None,
        };
        let blend = landing_blend(&self.doc, id, node);
        let Some(at) = self.seen_box(id).filter(|_| seen_through) else {
            return Ok(None);
        };
        match self.looks() {
            None => return Ok(None),
            Some(false) => {
                let under = self.unseen()?;
                let dark = [(under.blended([0.0; 3], blend), under)];
                let meets = Meets::of(dark, 1.0, self.press.clone(), None);
                return Ok(Some(std::rc::Rc::new(meets)));
            }
            Some(true) => {}
        }
        const GRID: [u32; 2] = [20, 20];
        let mut bare = self.doc.clone();
        Self::strip(&mut bare, id)?;
        let own = Self::glance(&bare, at, GRID, chitrakar_render::Showing::Alone(id))?;
        let mut under = self.below(id, at, GRID)?;
        if self.plain != Some(id) {
            self.with_effects(id, at, GRID, &mut under)?;
        }
        let pairs = own
            .iter()
            .zip(under)
            .filter(|((_, a), _)| *a > 0.02)
            .map(|((c, a), under)| {
                let own = ground.unwrap_or(Self::whole(*c, *a));
                (under.blended(own, blend), under)
            })
            .collect::<Vec<_>>();
        let seen = own.iter().filter(|(_, a)| *a > 0.02).map(|(_, a)| a);
        let solid = seen.sum::<f32>() / pairs.len().max(1) as f32;
        Ok((!pairs.is_empty())
            .then(|| std::rc::Rc::new(Meets::of(pairs, solid, self.press.clone(), ink))))
    }

    /// What is under a layer with its own outline, shadow or glow laid on it,
    /// which is what shows through it: a half-clear blue in a red outline was
    /// faded as over the page, and came out brown.
    fn with_effects(
        &self,
        id: NodeId,
        [x0, y0, x1, y1]: [f32; 4],
        [w, h]: [u32; 2],
        under: &mut [Below],
    ) -> Result<(), PdfError> {
        let space = chitrakar_render::ancestor_space(&self.doc, id);
        let (Some(back), Some((px, scale))) = (
            chitrakar_render::invert(space),
            chitrakar_render::effect_pixels_held(&self.doc, id, false, 1.0)?,
        ) else {
            return Ok(());
        };
        for (i, under) in under.iter_mut().enumerate() {
            let (i, w) = (i as u32, w as f32);
            let x = x0 + ((i % w as u32) as f32 + 0.5) * (x1 - x0) / w;
            let y = y0 + ((i / w as u32) as f32 + 0.5) * (y1 - y0) / h as f32;
            let (x, y) = (
                back.a * x + back.c * y + back.e,
                back.b * x + back.d * y + back.f,
            );
            let (x, y) = ((x - px.origin[0]) * scale, (y - px.origin[1]) * scale);
            if x < 0.0 || y < 0.0 || x >= px.width as f32 || y >= px.height as f32 {
                continue;
            }
            let at = (y as usize * px.width as usize + x as usize) * 4;
            let [r, g, b, a] = [0, 1, 2, 3].map(|k| f32::from(px.rgba8[at + k]) / 255.0);
            *under = under.under([r, g, b], a);
        }
        Ok(())
    }

    /// See-through pixels as they are to be written, landing by `blend` over
    /// what `under` says is beneath each.
    fn pixels_met(
        &self,
        rgba8: &mut [u8],
        w: usize,
        blend: BlendMode,
        under: impl Fn(usize, usize) -> Below,
    ) {
        // (The same few colours over the same few others, over and over; in
        // ink more alike are taken for the same, each being a trip through
        // the profile and back.)
        let (keep, half) = match self.press {
            Some(_) => (0xf0, 8),
            None => (0xf8, 4),
        };
        type Told = (Meets, [Option<u8>; 256]);
        let mut told: std::collections::HashMap<([u8; 3], [u8; 5]), Told> = Default::default();
        for (i, p) in rgba8.chunks_exact_mut(4).enumerate() {
            if p[3] == 0 || p[3] == 255 {
                continue;
            }
            let below = under(i % w, i / w);
            let coarse = [p[0] & keep, p[1] & keep, p[2] & keep];
            let [r, g, b] = below.colour;
            let steps = f32::from(256 / (u16::from(!keep) + 1) - 1);
            let key = (
                coarse,
                [r, g, b, below.solid, below.through].map(|v| (v * steps).round() as u8),
            );
            let (meets, shares) = told.entry(key).or_insert_with(|| {
                // (Black and white as they are, and the rest in the middle of
                // what is taken for them.)
                let own = coarse.map(|v| match v {
                    0 => 0.0,
                    v if v == keep => 1.0,
                    v => f32::from(v + half) / 255.0,
                });
                (
                    Meets::of(
                        [(below.blended(own, blend), below)],
                        1.0,
                        self.press.clone(),
                        None,
                    ),
                    [None; 256],
                )
            });
            let a = p[3];
            p[3] = *shares[a as usize]
                .get_or_insert_with(|| (meets.share(f32::from(a) / 255.0) * 255.0).round() as u8);
        }
    }

    fn push(&mut self, body: &[u8]) -> usize {
        self.objects.push(body.to_vec());
        self.objects.len()
    }

    fn draw_page(&mut self) -> Result<(), PdfError> {
        let root = self.doc.root();
        let children = self.doc.children_of(root)?.to_vec();
        // Layers that go as pixels, waiting to be rendered together: a run
        // of them composites the same whether drawn one by one or as one
        // picture, so long as each lands with the default blend.
        let mut pending: Vec<NodeId> = Vec::new();
        let mut next = 0;
        // Each layer that works on what is under it makes everything under
        // it one picture, and the pictures before it are let go — so only
        // the last of them is ever on the page. Rendered at every one in
        // turn, a page holding thirty adjustments and filters was rendered
        // thirty times at print resolution to keep one, and took ten
        // seconds to write for an eighty-pixel page. So the last is found
        // first, the page under it drawn once, and the rest goes on from
        // there.
        if let Some(end) = self.last_flattened(&children)? {
            self.place_rendered(&children[..end], BlendMode::Normal)?;
            next = end;
        }
        while next < children.len() {
            let i = next;
            let child = children[i];
            // A layer and the ones held to it go down together, whatever
            // they are: what is held is cut by the layer under it, which a
            // picture of one without the other cannot do. A plain run
            // joins the pictures waiting; one with a blend in it, or with
            // something in it that works on what is under it, is the page
            // so far as one picture. Split, a layer held to a filter went
            // into a picture of its own with the filter hidden, where the
            // hold let nothing through, and was in no PDF.
            let mut end = i + 1;
            while end < children.len() && self.doc.node(children[end])?.clipped {
                end += 1;
            }
            next = end;
            if end > i + 1 {
                let run = &children[i..end];
                // Held live, where every layer of the run can be.
                if self.siblings_live(run)? {
                    self.flush(&mut pending)?;
                    self.draw_siblings(run)?;
                    continue;
                }
                if self.healed(&children, i, end)? {
                    self.flush(&mut pending)?;
                    self.draw_node(child)?;
                    for &clone in &run[1..] {
                        if self.doc.node(clone)?.visible {
                            self.place_healing(&children, i, end, clone)?;
                        }
                    }
                    continue;
                }
                let mut whole = false;
                for &c in run {
                    let n = self.doc.node(c)?;
                    whole |= n.blend != BlendMode::Normal || works_on_what_is_under(&self.doc, c);
                }
                if whole {
                    pending.clear();
                    self.content.clear();
                    let shown = children[..end].to_vec();
                    self.place_rendered(&shown, BlendMode::Normal)?;
                } else {
                    pending.extend_from_slice(run);
                }
                continue;
            }
            let node = self.doc.node(child)?.clone();
            if !node.visible || node.opacity <= 0.0 {
                continue;
            }
            match &node.kind {
                // And a clone layer, which lifts from it, and a copy of any
                // of the three. Placed as pixels on its own, a clone had
                // nothing under it to lift and laid nothing, and every PDF
                // of a retouched page came out without the retouching.
                _ if self.patchable(&children, i)? => {
                    self.flush(&mut pending)?;
                    self.place_patch(&children[..=i], child)?;
                }
                _ if works_on_what_is_under(&self.doc, child)
                    || (reads_what_is_under(&self.doc, child) && !self.is_live(child)?) =>
                {
                    // Everything under it changes, so everything under it
                    // — what was drawn so far — becomes one picture.
                    pending.clear();
                    self.content.clear();
                    let shown = children[..=i].to_vec();
                    self.place_rendered(&shown, BlendMode::Normal)?;
                }
                _ if self.is_live(child)? => {
                    self.flush(&mut pending)?;
                    self.draw_node(child)?;
                }
                _ if landing_blend(&self.doc, child, &node) == BlendMode::Normal => {
                    pending.push(child)
                }
                // A blend reads what is under it, so the layer is rendered
                // by itself and lands with that blend.
                _ => {
                    self.flush(&mut pending)?;
                    self.place_rendered(&[child], landing_blend(&self.doc, child, &node))?;
                }
            }
        }
        self.flush(&mut pending)?;
        Ok(())
    }

    /// Where the last of the top-level layers that make everything under
    /// them one picture ends — the same question `draw_page` asks of each
    /// in turn, asked of all of them first: a run held together with a
    /// blend in it or something that works on what is under it, when it
    /// cannot be drawn live, or a shown layer that works on what is under
    /// it. `None` for a page with none.
    fn last_flattened(&self, children: &[NodeId]) -> Result<Option<usize>, PdfError> {
        let mut last = None;
        let mut next = 0;
        while next < children.len() {
            let i = next;
            let mut end = i + 1;
            while end < children.len() && self.doc.node(children[end])?.clipped {
                end += 1;
            }
            next = end;
            if end > i + 1 {
                let run = &children[i..end];
                if self.siblings_live(run)? || self.healed(children, i, end)? {
                    continue;
                }
                let mut whole = false;
                for &c in run {
                    let n = self.doc.node(c)?;
                    whole |= n.blend != BlendMode::Normal || works_on_what_is_under(&self.doc, c);
                }
                if whole {
                    last = Some(end);
                }
                continue;
            }
            let node = self.doc.node(children[i])?;
            if node.visible
                && node.opacity > 0.0
                && (works_on_what_is_under(&self.doc, children[i])
                    || (reads_what_is_under(&self.doc, children[i])
                        && !self.is_live(children[i])?))
                && !self.patchable(children, i)?
            {
                last = Some(i + 1);
            }
        }
        Ok(last)
    }

    /// The box on the page, in whole pixels of it, that a layer and its
    /// effects lie in: where a picture of the page as the layer leaves it
    /// is all that has to go down for it.
    fn patch_box(&self, id: NodeId) -> Option<[f32; 4]> {
        let Ok(chitrakar_render::Bounds::Rect(x0, y0, x1, y1)) =
            chitrakar_render::node_bounds(&self.doc, id)
        else {
            return None;
        };
        let v = self.view;
        let corners = [[x0, y0], [x1, y0], [x1, y1], [x0, y1]]
            .map(|[x, y]| [v.a * x + v.c * y + v.e, v.b * x + v.d * y + v.f]);
        let bleed = self.marks.bleed();
        let of = |k: usize, f: fn(f32, f32) -> f32| corners.iter().map(|p| p[k]).reduce(f);
        let on = [
            of(0, f32::min)?.floor().max(-bleed.ceil()),
            of(1, f32::min)?.floor().max(-bleed.ceil()),
            of(0, f32::max)?.ceil().min(self.size[0] + bleed.ceil()),
            of(1, f32::max)?.ceil().min(self.size[1] + bleed.ceil()),
        ];
        (on[2] > on[0] && on[3] > on[1]).then_some(on)
    }

    /// Whether the layer at `children[i]` that has to take what is under it
    /// into a picture need take only the part it lies over, the rest left
    /// as it was drawn: a badge in the corner made a picture of every word
    /// on the page. Only where what is under it is solid or nothing at
    /// every point, since what is drawn there already stays under the
    /// picture and would show through it twice; and where it is small
    /// enough to be worth it.
    fn patchable(&self, children: &[NodeId], i: usize) -> Result<bool, PdfError> {
        let id = children[i];
        let node = self.doc.node(id)?;
        if !node.visible
            || node.opacity <= 0.0
            || works_on_what_is_under(&self.doc, id)
            || !reads_what_is_under(&self.doc, id)
            || self.is_live(id)?
        {
            return Ok(false);
        }
        self.covers_what_is_under(children, i, i + 1, id)
    }

    /// Whether the run `children[i..end]` is a photograph with nothing over
    /// it but healing and cloning small enough that the photograph can go
    /// down as it is, in the inks it came with and at its own size, and only
    /// what was healed as pictures on it. One spot healed made a picture of
    /// the whole photograph, separated again.
    fn healed(&self, children: &[NodeId], i: usize, end: usize) -> Result<bool, PdfError> {
        let base = self.doc.node(children[i])?;
        if !matches!(base.kind, NodeKind::Raster(_))
            || !base.visible
            // (Half clear, what was healed would be laid on it whole.)
            || base.opacity < 1.0
            || base.blend != BlendMode::Normal
            || !self.is_live(children[i])?
        {
            return Ok(false);
        }
        for &id in &children[i + 1..end] {
            let node = self.doc.node(id)?;
            if !matches!(node.kind, NodeKind::Clone { .. }) {
                return Ok(false);
            }
            if node.visible && !self.covers_what_is_under(children, i + 1, end, id)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// What a layer of healing changes of the photograph `children[i]`, as a
    /// picture of those pixels and no others.
    fn place_healing(
        &mut self,
        children: &[NodeId],
        i: usize,
        end: usize,
        id: NodeId,
    ) -> Result<(), PdfError> {
        let Some(on) = self.patch_box(id) else {
            return Ok(());
        };
        let (before, ..) = self.pixels_within(&children[..=i], on)?;
        let (mut rgba, w, h, over) = self.pixels_within(&children[..end], on)?;
        for (p, was) in rgba
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(before.as_chunks::<4>().0)
        {
            if p == was {
                p[3] = 0;
            }
        }
        self.lay_patch(rgba, w, h, over, on)
    }

    /// Whether the picture of the part of the page `id` lies over, as
    /// `children[..end]` make it, can go down over `children[..drawn]` drawn
    /// as they are: [`Self::patchable`]'s conditions.
    fn covers_what_is_under(
        &self,
        children: &[NodeId],
        drawn: usize,
        end: usize,
        id: NodeId,
    ) -> Result<bool, PdfError> {
        let Some([x0, y0, x1, y1]) = self.patch_box(id) else {
            return Ok(false);
        };
        if (x1 - x0) * (y1 - y0) > 0.4 * self.size[0] * self.size[1] {
            return Ok(false);
        }
        // Where what it reads is more than a picture of the page holds, the
        // page is that picture.
        let read = self.read_round(&self.alone(&children[..end])?, [x0, y0, x1, y1]);
        let over = self.print_over();
        if (read[2] - read[0]) * (read[3] - read[1]) * over * over > PRINT_PIXELS_MOST {
            return Ok(false);
        }
        let (under, ..) = self.pixels_within(&children[..drawn], [x0, y0, x1, y1])?;
        let alphas = |rgba: &[u8]| rgba.iter().skip(3).step_by(4).copied().collect::<Vec<u8>>();
        let under = alphas(&under);
        if under.iter().any(|a| *a != 0 && *a != 255) {
            return Ok(false);
        }
        // And only where the picture covers what was drawn there: over a page
        // of no ground, a bar blurred by a filter in a frame was a halo round
        // the same bar, sharp.
        if under.iter().all(|a| *a == under[0]) {
            return Ok(true);
        }
        let (over, ..) = self.pixels_within(&children[..end], [x0, y0, x1, y1])?;
        Ok(under
            .iter()
            .zip(alphas(&over))
            .all(|(u, o)| *u == 0 || o == 255))
    }

    /// The page as `shown` of the top-level layers make it, over the part
    /// of it `id` lies on, laid down as a picture.
    fn place_patch(&mut self, shown: &[NodeId], id: NodeId) -> Result<(), PdfError> {
        let Some(on) = self.patch_box(id) else {
            return Ok(());
        };
        let (rgba, w, h, over) = self.pixels_within(shown, on)?;
        self.lay_patch(rgba, w, h, over, on)
    }

    fn lay_patch(
        &mut self,
        rgba: Vec<u8>,
        w: u32,
        h: u32,
        over: f32,
        on: [f32; 4],
    ) -> Result<(), PdfError> {
        if rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 0) {
            return Ok(());
        }
        let name = self.image(w, h, &rgba)?;
        let back = self.page_back();
        let _ = writeln!(
            self.content,
            "q\n{back}{} 0 0 {} {} {} cm\n/{name} Do\nQ",
            num(w as f32 / over),
            num(-(h as f32) / over),
            num(on[0]),
            num(on[1] + h as f32 / over)
        );
        Ok(())
    }

    /// The box that has to be drawn for the box `on` of the page to come
    /// out as it does on the whole of it, both in the page's own pixels:
    /// what the clones and filters read for it, past this box rather than
    /// the page's — a retouched photograph came back as it was before under
    /// the badge laid on it — and round that what an effect or a softened
    /// edge does. No further than the page for what is read, since past it
    /// there is nothing; a file saying an extreme number asked for more than
    /// there is memory for.
    fn read_round(&self, doc: &Document, on: [f32; 4]) -> [f32; 4] {
        let near = ((chitrakar_render::effects_reach(doc) * 2.0
            + chitrakar_render::softening_reach(doc))
            * self.view.max_scale())
        .ceil()
        .clamp(0.0, 512.0);
        let grown = |b: [f32; 4]| [b[0] - near, b[1] - near, b[2] + near, b[3] + near];
        let Some(back) = chitrakar_render::invert(self.view) else {
            return grown(on);
        };
        let read = carried(
            self.view,
            chitrakar_render::read_for(doc, carried(back, on)),
        );
        // (The document's page, which a frame's own is a part of.)
        let (w, h) = (doc.meta.width as f32, doc.meta.height as f32);
        let whole = carried(self.view, [0.0, 0.0, w, h]);
        let page = [
            on[0].min(whole[0]),
            on[1].min(whole[1]),
            on[2].max(whole[2]),
            on[3].max(whole[3]),
        ];
        grown([
            read[0].clamp(page[0], on[0]),
            read[1].clamp(page[1], on[1]),
            read[2].clamp(on[2], page[2]),
            read[3].clamp(on[3], page[3]),
        ])
    }

    /// The pixels `shown` of the top-level layers make over a box of the
    /// page, at the fineness of the other pictures drawn for print, with
    /// their size and how many of them there are to a page pixel.
    fn pixels_within(
        &self,
        shown: &[NodeId],
        [x0, y0, x1, y1]: [f32; 4],
    ) -> Result<(Vec<u8>, u32, u32, f32), PdfError> {
        let alone = self.alone(shown)?;
        let over = self.print_over();
        let read = self.read_round(&alone, [x0, y0, x1, y1]);
        let (w, h) = (
            ((x1 - x0) * over).round().max(1.0) as u32,
            ((y1 - y0) * over).round().max(1.0) as u32,
        );
        let room = |far: f32| (far.max(0.0) * over).ceil() as u32 + 1;
        let (left, top) = (room(x0 - read[0]), room(y0 - read[1]));
        let (sw, sh) = (w + left + room(read[2] - x1), h + top + room(read[3] - y1));
        let mut surface = chitrakar_render::Surface::new(sw, sh);
        // Where the picture ends, for a filter that repeats its edge.
        let [px0, py0, px1, py1] = carried(
            self.view,
            [0.0, 0.0, alone.meta.width as f32, alone.meta.height as f32],
        );
        let on = |v: f32, from: f32, lead: u32, most: u32| {
            (((v - from) * over + lead as f32).round().max(0.0) as u32).min(most)
        };
        // And the bleed on a side the artwork runs into it, as the whole
        // page has it (`place_rendered`): ended at the trim, a filter in a
        // frame there left the frame's bleed as it was without it.
        let bleed = self.marks.bleed();
        let bled = self.runs_past(&alone).map(|p| if p { bleed } else { 0.0 });
        surface.page = Some(chitrakar_render::ClipRect {
            x0: on(px0.min(-bled[0]), x0, left, sw),
            y0: on(py0.min(-bled[1]), y0, top, sh),
            x1: on(px1.max(self.size[0] + bled[2]), x0, left, sw),
            y1: on(py1.max(self.size[1] + bled[3]), y0, top, sh),
        });
        chitrakar_render::render_past_the_page_at(
            &alone,
            &mut surface,
            chitrakar_render::ClipRect {
                x0: 0,
                y0: 0,
                x1: sw,
                y1: sh,
            },
            Transform {
                a: over,
                d: over,
                e: left as f32 - x0 * over,
                f: top as f32 - y0 * over,
                ..Default::default()
            }
            .compose(self.view),
        )?;
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for y in top..top + h {
            for x in left..left + w {
                rgba.extend_from_slice(&surface.pixels[(y * sw + x) as usize].to_srgb8());
            }
        }
        Ok((rgba, w, h, over))
    }

    fn flush(&mut self, pending: &mut Vec<NodeId>) -> Result<(), PdfError> {
        if !pending.is_empty() {
            self.place_rendered(pending, BlendMode::Normal)?;
            pending.clear();
        }
        Ok(())
    }

    /// Whether PDF can draw the node as it is: solid paint on plain
    /// geometry, no mask or effect, a group that needs no isolating (full
    /// opacity, and every visible child live in turn), a placed image.
    fn is_live(&self, id: NodeId) -> Result<bool, PdfError> {
        let node = self.doc.node(id)?;
        // Drawn where it stands and then mixed back by its fade or its mask
        // (`lays_in_place`): in PDF a group that is not isolated, which
        // Chrome's reader isolates all the same.
        if node.blend == BlendMode::Normal
            && (node.mask.is_some() || node.opacity < 1.0)
            && lays_in_place(&self.doc, id)
        {
            return Ok(false);
        }
        // A mask is a soft mask on a transparency group (`soft_mask`).
        // Effects go as a picture beside the layer, which stays live
        // (`effect_image`) — so long as each side's effects are one
        // picture the page would make the same: with a blend, two effects
        // on one side meet the page each in turn and would blend with each
        // other as one picture.
        if node.blend != BlendMode::Normal {
            for over in [false, true] {
                if node.effects.iter().filter(|e| e.over() == over).count() > 1 {
                    return Ok(false);
                }
            }
        }
        // A colour overlay is the layer's own pixels recoloured, which no
        // picture beside a live layer can be — laid over it, a soft edge
        // keeps a ring of the colour it had. So the layer goes as the
        // pixels the engine draws.
        // A blur is the same: the layer's own pixels out of focus.
        if node.effects.iter().any(|e| {
            matches!(
                e,
                chitrakar_doc::Effect::ColorOverlay { .. } | chitrakar_doc::Effect::Blur { .. }
            )
        }) {
            return Ok(false);
        }
        // A layer held to the one below it is drawn under a soft mask of
        // that one (`draw_siblings`); whether a run can be is asked of the
        // run, by whoever holds it (`siblings_live`).
        Ok(match &node.kind {
            // A frame is a group with a rectangle clipped round it, and
            // PDF clips to a rectangle natively, so it stays live on the
            // same terms a group does.
            // Less than full opacity, or a blend, applies to the group's
            // composite, which is a transparency group (`draw_node`).
            NodeKind::Group | NodeKind::Artboard { .. } => {
                self.siblings_live(self.doc.children_of(id)?)?
            }
            // A gradient is a shading (`gradient_fill`) and a stroke whose
            // width varies is the outline it covers (`strokes`). A conic
            // one has no shading in PDF to be, so its layer goes as the
            // pixels the engine draws.
            NodeKind::Vector {
                gradient: Some(chitrakar_doc::Gradient::Conic { .. }),
                ..
            } => false,
            NodeKind::Vector {
                stroke: Some(s), ..
            } if matches!(s.ramp(), Some(chitrakar_doc::Gradient::Conic { .. })) => false,
            NodeKind::Vector { .. } => true,
            // A picture with its corners moved is no rectangle a PDF image
            // can be placed as, so it is drawn as the rest of what is not
            // live is.
            NodeKind::Raster(r) => r.projective().is_none(),
            NodeKind::Text(_) => true,
            // A copy is drawn by drawing the original again, so it is as
            // live as the original is — or, where it stands in for some
            // of the original's layers, as live as what it actually
            // draws, which is not the same list.
            NodeKind::Instance { of, .. } => {
                let stand_ins = if chitrakar_render::takes_stand_ins(&self.doc, *of) {
                    chitrakar_render::copy_children(&self.doc, id)?
                } else {
                    Vec::new()
                };
                // Faded or blended, a copy is composited as one picture,
                // as a group is — a transparency group (`draw_node`). Drawn
                // live without one, nothing applied its opacity at all: a
                // copy faded to a third was solid in every PDF.
                if self.doc.node(*of).is_err() {
                    // A copy of a layer that has since gone draws
                    // nothing, which PDF says as well as anything.
                    true
                } else if stand_ins.is_empty() {
                    self.is_live(*of)?
                } else {
                    self.siblings_live(&stand_ins)?
                }
            }
            // A brush layer of hard strokes is what each stroke covers
            // (`strokes`), filled in its colour. The renderer lays the
            // strokes first and fades and blends the finished layer, so
            // several strokes faded or blended are a transparency group
            // (`draw_node`); two strokes each faded where they overlap
            // would be faded twice there.
            NodeKind::Paint { strokes } => crate::strokes::sayable(strokes),
            // A soft stroke, an eraser, a clone's lifting: no live form in
            // PDF, so the layer goes over as the pixels it paints.
            NodeKind::Clone { .. } | NodeKind::Adjustment(_) | NodeKind::Filter(_) => false,
        })
    }

    /// The document with only `shown` of the top-level layers on the page.
    fn alone(&self, shown: &[NodeId]) -> Result<Document, PdfError> {
        // Everything else is put aside into a hidden group rather than
        // hidden itself: a copy draws what it copies only while that is
        // visible, and a copy drawn as a picture of its own — one wearing
        // a blend — found its original hidden here and drew nothing. Put
        // aside, the original is still visible and still not on the page.
        // The group stands where the page does, so nothing moved into it
        // moves.
        let mut alone = self.doc.clone();
        let root = alone.root();
        let aside: Vec<NodeId> = alone
            .children_of(root)?
            .iter()
            .copied()
            .filter(|id| !shown.contains(id))
            .collect();
        if !aside.is_empty() {
            let holder = alone.peek_next_id();
            alone.apply(Command::AddNode {
                parent: root,
                index: 0,
                node: Box::new(chitrakar_doc::Node::group("aside")),
            })?;
            alone.apply(Command::SetVisible {
                id: holder,
                visible: false,
            })?;
            for (k, id) in aside.into_iter().enumerate() {
                alone.apply(Command::MoveNode {
                    id,
                    parent: holder,
                    index: k,
                })?;
            }
        }
        Ok(alone)
    }

    /// On which sides of the trim — left, top, right, bottom — something
    /// the page draws runs past it, whatever its shadows reach.
    fn runs_past(&self, doc: &Document) -> [bool; 4] {
        let mut past = [false; 4];
        let mut todo = vec![doc.root()];
        while let Some(id) = todo.pop() {
            let Ok(node) = doc.node(id) else { continue };
            if !node.visible {
                continue;
            }
            match node.kind {
                NodeKind::Group | NodeKind::Artboard { .. } => {
                    todo.extend(doc.children_of(id).unwrap_or(&[]));
                }
                NodeKind::Adjustment(_) | NodeKind::Filter(_) => {}
                _ => {
                    let Ok(chitrakar_render::Bounds::Rect(x0, y0, x1, y1)) =
                        chitrakar_render::node_visual_bounds(doc, id)
                    else {
                        continue;
                    };
                    let [x0, y0, x1, y1] = carried(self.view, [x0, y0, x1, y1]);
                    past[0] |= x0 < -0.5;
                    past[1] |= y0 < -0.5;
                    past[2] |= x1 > self.size[0] + 0.5;
                    past[3] |= y1 > self.size[1] + 0.5;
                }
            }
        }
        past
    }

    /// The page's view undone, for what is placed in the page's own pixels.
    fn page_back(&self) -> String {
        match chitrakar_render::invert(self.view) {
            Some(b) if b != Transform::default() => format!(
                "{} {} {} {} {} {} cm\n",
                num(b.a),
                num(b.b),
                num(b.c),
                num(b.d),
                num(b.e),
                num(b.f)
            ),
            _ => String::new(),
        }
    }

    /// How many samples to a page pixel a picture drawn for print has.
    fn print_over(&self) -> f32 {
        // Pixels for print: a screen-resolution document would put
        // screen-resolution text on the page, so the render is oversampled
        // towards 300 dpi (up to four times).
        // And held to a budget of pixels: a 12-megapixel photograph at
        // 72 dpi with an adjustment over it was drawn four times over,
        // three gigabytes at sixteen bytes a pixel, and stopped the
        // engine. Past the budget the page is drawn as fine as it holds,
        // and a page larger than the budget itself coarser than its own
        // pixels rather than not at all.
        let area = (self.size[0].max(1.0) * self.size[1].max(1.0)).max(1.0);
        (300.0 / self.doc.meta.dpi.max(1.0))
            .clamp(1.0, 4.0)
            .min((PRINT_PIXELS_MOST / area).sqrt())
    }

    /// [`Self::print_over`], held to what there is memory for: drawing
    /// `shown` stacks a surface for each group and effect down its deepest
    /// branch, each the size of the picture with its room past the edge,
    /// `size_at` a scale. A poster of two photographs with a soft shadow
    /// asked for more than the browser gives and stopped the engine; drawn
    /// a little coarser it is there.
    fn over_within(
        &self,
        alone: &Document,
        shown: &[NodeId],
        size_at: impl Fn(f32) -> (usize, usize),
    ) -> Result<f32, PdfError> {
        let deep = shown
            .iter()
            .map(|id| chitrakar_render::surfaces_down(alone, *id, 1))
            .max()
            .unwrap_or(0);
        let mut over = self.print_over();
        loop {
            let (w, h) = size_at(over);
            // The one drawn on, those stacked on it, and one more for what
            // an effect works in and the picture is made from.
            let bytes = w
                .saturating_mul(h)
                .saturating_mul(16)
                .saturating_mul(2 + deep);
            // (Under a few megapixels there is no asking.)
            if w.saturating_mul(h) <= 4_000_000 || chitrakar_render::can_have(bytes) {
                return Ok(over);
            }
            if over < 0.1 {
                return Err(PdfError::Render(
                    "there is not enough memory left to draw the page".into(),
                ));
            }
            // A step down through whole samples to a pixel, which line up
            // with the page's own, and past one by eighths.
            over = if over > 1.0 {
                (over.ceil() - 1.0).max(1.0)
            } else {
                over * 0.875
            };
        }
    }

    /// Render the page with only `shown` of the top-level layers visible
    /// and place what comes out as an image, trimmed to its ink, landing
    /// with `blend`. Opacity is already in the pixels; a blend is not, as
    /// there was nothing under them to blend with.
    fn place_rendered(&mut self, shown: &[NodeId], blend: BlendMode) -> Result<(), PdfError> {
        let alone = self.alone(shown)?;
        // Over what the page shows, from its corner: the samples line up
        // with the page's own pixels, which for a frame start where the
        // frame does.
        // Out past the trim by the bleed, so what runs off the page is in
        // the picture as far as the press is to print it.
        let bleed = self.marks.bleed();
        let [pw, ph] = [self.size[0] + 2.0 * bleed, self.size[1] + 2.0 * bleed];
        let sides = |over: f32| {
            (
                (pw * over).ceil().max(1.0) as usize,
                (ph * over).ceil().max(1.0) as usize,
            )
        };
        // And with room past that for what an effect reads there, cut off
        // below as an export of the page cuts it: a group's blurred
        // silhouette, or its shadow's, stopped at the surface's own edge,
        // and the shadow of a shape hanging off the page was not on it.
        let reads = chitrakar_render::effects_reach(&alone) * 2.0
            + chitrakar_render::softening_reach(&alone);
        let room_at = |over: f32| {
            let (w, h) = sides(over);
            if reads > 0.0 {
                ((reads * over).ceil() as u32)
                    .saturating_add(2)
                    .min(1024)
                    .min(chitrakar_render::room_within(
                        w as u32,
                        h as u32,
                        (2 * w as u64 * h as u64).max(4_000_000),
                    )) as usize
            } else {
                0
            }
        };
        let full_at = |over: f32| {
            let ((w, h), room) = (sides(over), room_at(over));
            (w + 2 * room, h + 2 * room)
        };
        let over = self.over_within(&alone, shown, full_at)?;
        let ((w, h), room) = (sides(over), room_at(over));
        let (full_w, full_h) = full_at(over);
        let mut surface = chitrakar_render::Surface::new(full_w as u32, full_h as u32);
        // Past the page's edge, since the surface is already what the page
        // shows: for the whole document that is the document, and for a
        // frame it is the frame, wherever it stands.
        let view = Transform {
            a: over,
            d: over,
            e: bleed * over + room as f32,
            f: bleed * over + room as f32,
            ..Default::default()
        }
        .compose(self.view);
        let whole = chitrakar_render::ClipRect {
            x0: 0,
            y0: 0,
            x1: full_w as u32,
            y1: full_h as u32,
        };
        // The page, and the bleed, is where the picture ends for a filter:
        // the room round it was blurred in, and a photograph under a blur
        // came out with white edges once anything on the page had a shadow.
        // The bleed only on a side the artwork runs into it: a photograph
        // that ends at the trim ends there.
        // (Its last pixels only where it covers them whole.)
        let past = self.runs_past(&alone);
        let near = |past: bool| if past { 0.0 } else { (bleed * over).ceil() };
        let far = |past: bool, all: usize, size: f32| {
            if past {
                all as f32
            } else {
                ((bleed + size) * over + 1e-3).floor()
            }
        };
        let at = |v: f32| (room as f32 + v) as u32;
        surface.page = (room > 0 || bleed > 0.0).then_some(chitrakar_render::ClipRect {
            x0: at(near(past[0])),
            y0: at(near(past[1])),
            x1: at(far(past[2], w, self.size[0])),
            y1: at(far(past[3], h, self.size[1])),
        });
        let mut draw =
            || chitrakar_render::render_past_the_page_at(&alone, &mut surface, whole, view);
        if room > 0 {
            chitrakar_render::with_its_own_room(draw)?;
        } else {
            draw()?;
        }
        if room > 0 {
            let mut kept = chitrakar_render::Surface::new(w as u32, h as u32);
            for (y, row) in kept.pixels.chunks_mut(w).enumerate() {
                let from = (y + room) * full_w + room;
                row.copy_from_slice(&surface.pixels[from..from + w]);
            }
            surface = kept;
        }
        // The ink's bounding box; nothing to place when there is none.
        let inked = |x: usize, y: usize| surface.pixels[y * w + x].a > 0.0;
        let Some(y0) = (0..h).find(|&y| (0..w).any(|x| inked(x, y))) else {
            return Ok(());
        };
        let y1 = (0..h).rev().find(|&y| (0..w).any(|x| inked(x, y))).unwrap() + 1;
        let x0 = (0..w).find(|&x| (y0..y1).any(|y| inked(x, y))).unwrap();
        let x1 = (0..w)
            .rev()
            .find(|&x| (y0..y1).any(|y| inked(x, y)))
            .unwrap()
            + 1;
        // Out to whole pixels of the page. Cropped at the ink, a picture
        // oversampled four times started at a quarter of a pixel, and a
        // reader bringing it down to the page averaged samples from two
        // page pixels into one — every edge in it softened by a reader,
        // an upright frame's crisp one included.
        let step = over.round().max(1.0) as usize;
        let snapped = (over - step as f32).abs() < 1e-6;
        let (x0, y0, x1, y1) = if snapped {
            (
                x0 / step * step,
                y0 / step * step,
                x1.div_ceil(step) * step,
                y1.div_ceil(step) * step,
            )
        } else {
            (x0, y0, x1, y1)
        };
        let (x1, y1) = (x1.min(w), y1.min(h));
        let (cw, ch) = (x1 - x0, y1 - y0);
        let mut rgba = Vec::with_capacity(cw * ch * 4);
        for y in y0..y1 {
            for x in x0..x1 {
                rgba.extend_from_slice(&surface.pixels[y * w + x].to_srgb8());
            }
        }
        if let Some(first) = shown.first().filter(|_| {
            rgba.chunks_exact(4).any(|p| p[3] > 0 && p[3] < 255)
                && self.view.b == 0.0
                && self.view.c == 0.0
        }) {
            if let Some(look) = self.looks() {
                // Each part of it over that part of what is under it.
                const CELLS: usize = 96;
                let back = chitrakar_render::invert(self.view).unwrap_or_default();
                let on = |x: usize, y: usize| {
                    let (x, y) = (x as f32 / over - bleed, y as f32 / over - bleed);
                    [back.a * x + back.e, back.d * y + back.f]
                };
                let ([l, t], [r, b]) = (on(x0, y0), on(x1, y1));
                let under = match look {
                    true => self.below(*first, [l, t, r, b], [CELLS as u32; 2])?,
                    false => vec![self.unseen()?; CELLS * CELLS],
                };
                self.pixels_met(&mut rgba, cw, blend, |x, y| {
                    under[(y * CELLS / ch).min(CELLS - 1) * CELLS + (x * CELLS / cw).min(CELLS - 1)]
                });
            }
        }
        let name = self.image(cw as u32, ch as u32, &rgba)?;
        let gs = self
            .gstate(1.0, 1.0, blend)
            .map(|gs| format!("/{gs} gs\n"))
            .unwrap_or_default();
        // Placed in the page's own pixels, however many samples it
        // holds — which, the content being written in the document's, is
        // through the page's view undone.
        let back = self.page_back();
        let _ = writeln!(
            self.content,
            "q\n{back}{gs}{} 0 0 {} {} {} cm\n/{name} Do\nQ",
            num(cw as f32 / over),
            num(-(ch as f32) / over),
            num(x0 as f32 / over - bleed),
            num(y1 as f32 / over - bleed)
        );
        Ok(())
    }

    /// An image XObject from straight sRGB pixels with alpha; the alpha
    /// becomes a soft mask when any of it is short of opaque. Returns the
    /// resource name the content stream draws it by.
    fn image(&mut self, width: u32, height: u32, rgba8: &[u8]) -> Result<String, PdfError> {
        self.image_of(width, height, rgba8, None)
    }

    /// The same, in the inks the picture `of` came with where they can be
    /// used ([`Self::own_inks`]). Written once however often it is used: a
    /// card eight up wrote its photograph eight times.
    fn image_of(
        &mut self,
        width: u32,
        height: u32,
        rgba8: &[u8],
        of: Option<(&str, &chitrakar_doc::Resource)>,
    ) -> Result<String, PdfError> {
        // (Two pictures may look alike and be separated otherwise.)
        let of = of.filter(|(id, _)| self.doc.resource(id).is_some_and(|r| r.inks.is_some()));
        let key = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            rgba8.hash(&mut h);
            of.map(|(id, _)| id).hash(&mut h);
            (width, height, h.finish())
        };
        if let Some(name) = self.pictures.get(&key) {
            return Ok(name.clone());
        }
        let inks = of.and_then(|(id, drawn)| self.own_inks(id, drawn));
        let name = self.image_in(width, height, rgba8, inks)?;
        self.pictures.insert(key, name.clone());
        Ok(name)
    }

    /// The inks a picture came with, where this file is for the press they
    /// were separated for and they are the whole of what is drawn: made RGB
    /// and separated again, black type in it came out in four inks.
    fn own_inks(&self, id: &str, drawn: &chitrakar_doc::Resource) -> Option<Vec<u8>> {
        let icc = self.doc.cmyk_profile_bytes()?;
        let kept = self.doc.resource(id)?;
        let size = (kept.width, kept.height);
        let whole =
            size == (drawn.width, drawn.height) && drawn.rgba8.chunks_exact(4).all(|p| p[3] == 255);
        let original = self.doc.original(kept.inks.as_ref()?)?;
        crate::inks::kept_for(&original.bytes, id, size, icc).filter(|_| whole)
    }

    /// The picture in the inks given, or in those its colours come to.
    fn image_in(
        &mut self,
        width: u32,
        height: u32,
        rgba8: &[u8],
        inks: Option<Vec<u8>>,
    ) -> Result<String, PdfError> {
        let n = (width * height) as usize;
        let bled = bleed(width as usize, height as usize, rgba8);
        let rgba8 = bled.as_deref().unwrap_or(rgba8);
        let (samples, space) = match &self.separate {
            Some(_) if inks.is_some() => {
                let space = self.icc_objects.expect("profile objects").1;
                (inks.unwrap_or_default(), format!("{space} 0 R"))
            }
            Some(sep) => {
                let srgb: Vec<f32> = rgba8
                    .chunks(4)
                    .flat_map(|p| [p[0], p[1], p[2]].map(|v| v as f32 / 255.0))
                    .collect();
                let space = self.icc_objects.expect("profile objects").1;
                (
                    sep.separate(&srgb).map_err(PdfError::Color)?,
                    format!("{space} 0 R"),
                )
            }
            None => (
                rgba8.chunks(4).flat_map(|p| [p[0], p[1], p[2]]).collect(),
                "/DeviceRGB".to_string(),
            ),
        };
        let alpha: Vec<u8> = rgba8.chunks(4).map(|p| p[3]).collect();
        // Smoothed where it is enlarged, as the page draws it
        // (`/Interpolate`): left to the reader, a picture placed at ten
        // times came out of a PDF in blocks ten pixels across.
        let smask = if alpha.iter().any(|&a| a < 255) {
            let mask = self.push(&stream_object(
                &format!(
                    "<< /Type /XObject /Subtype /Image /Width {width} /Height {height} \
                     /ColorSpace /DeviceGray /BitsPerComponent 8 /Interpolate true /Filter /FlateDecode"
                ),
                &deflate(&alpha)?,
            ));
            format!(" /SMask {mask} 0 R")
        } else {
            String::new()
        };
        debug_assert_eq!(alpha.len(), n);
        // A photograph as a JPEG, unless it is wanted exactly: eight of them
        // on an A2 page came to 281 MB. (Never one in a press's inks, which
        // is written for being right.)
        let jpeg = self.marks.jpeg > 0
            && self.separate.is_none()
            && width <= 65_535
            && height <= 65_535
            && like_a_photograph(width as usize, height as usize, rgba8);
        let lossy = jpeg
            .then(|| {
                let mut out = std::io::Cursor::new(Vec::new());
                let quality = self.marks.jpeg.min(100);
                image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality)
                    .encode(&samples, width, height, image::ExtendedColorType::Rgb8)
                    .ok()?;
                Some(out.into_inner())
            })
            .flatten();
        let (filter, bytes) = match lossy {
            Some(bytes) => ("DCTDecode", bytes),
            None => ("FlateDecode", deflate(&samples)?),
        };
        let obj = self.push(&stream_object(
            &format!(
                "<< /Type /XObject /Subtype /Image /Width {width} /Height {height} \
                 /ColorSpace {space} /BitsPerComponent 8 /Interpolate true /Filter /{filter}{smask}"
            ),
            &bytes,
        ));
        let name = format!("Im{}", self.xobjects.len() + 1);
        self.xobjects.push((name.clone(), obj));
        Ok(name)
    }

    /// A graphics state carrying the opacity and blend a node paints with,
    /// or nothing when both are the defaults.
    fn gstate(&mut self, fill_alpha: f32, stroke_alpha: f32, blend: BlendMode) -> Option<String> {
        self.gstate_masked(fill_alpha, stroke_alpha, blend, None)
    }

    /// [`Self::gstate`], written even when it is the plain one: for what is
    /// painted inside a shape's own state, which a state of nothing leaves
    /// in force — a solid border or arrowhead on a see-through fill came out
    /// at the fill's see-through.
    fn gstate_always(&mut self, fill_alpha: f32, stroke_alpha: f32, blend: BlendMode) -> String {
        if let Some(gs) = self.gstate(fill_alpha, stroke_alpha, blend) {
            return gs;
        }
        if let Some((name, _)) = self.gstates.iter().find(|(n, _)| n.ends_with("plain")) {
            return name.clone();
        }
        let obj = self.push(b"<< /Type /ExtGState /ca 1 /CA 1 /BM /Normal >>");
        let name = format!("GS{}plain", self.gstates.len() + 1);
        self.gstates.push((name.clone(), obj));
        name
    }

    /// The same, and a soft mask: a group and how it is read — its grey
    /// (`Luminosity`, a mask's picture) or its alpha (`Alpha`, the layer a
    /// held one is held to) — saying how much of what is painted under
    /// this state shows.
    fn gstate_masked(
        &mut self,
        fill_alpha: f32,
        stroke_alpha: f32,
        blend: BlendMode,
        mask: Option<(usize, &str)>,
    ) -> Option<String> {
        let (fill_alpha, stroke_alpha) = match &self.meets {
            Some(meets) => (meets.share(fill_alpha), meets.share(stroke_alpha)),
            None => (fill_alpha, stroke_alpha),
        };
        if fill_alpha >= 1.0 && stroke_alpha >= 1.0 && blend == BlendMode::Normal && mask.is_none()
        {
            return None;
        }
        let soft = match mask {
            Some((g, read)) => format!(" /SMask << /Type /Mask /S /{read} /G {g} 0 R >>"),
            None => String::new(),
        };
        let mode = match blend.in_the_spec() {
            BlendMode::Normal => "Normal",
            BlendMode::Multiply => "Multiply",
            BlendMode::Screen => "Screen",
            // PDF names them exactly as the spec does, in CamelCase.
            BlendMode::Overlay => "Overlay",
            BlendMode::Darken => "Darken",
            BlendMode::Lighten => "Lighten",
            BlendMode::ColorDodge => "ColorDodge",
            BlendMode::ColorBurn => "ColorBurn",
            BlendMode::HardLight => "HardLight",
            BlendMode::SoftLight => "SoftLight",
            BlendMode::Difference => "Difference",
            BlendMode::Exclusion => "Exclusion",
            BlendMode::Hue => "Hue",
            BlendMode::Saturation => "Saturation",
            BlendMode::Color => "Color",
            BlendMode::Luminosity => "Luminosity",
            _ => "Normal",
        };
        let obj = self.push(
            format!(
                "<< /Type /ExtGState /ca {} /CA {} /BM /{mode}{soft} >>",
                num(fill_alpha),
                num(stroke_alpha)
            )
            .as_bytes(),
        );
        let name = format!("GS{}", self.gstates.len() + 1);
        self.gstates.push((name.clone(), obj));
        Some(name)
    }

    /// A stretch set in a bold no face could supply, thickened the way
    /// the page thickens it: the outline swept `thicken` along its own
    /// baseline, which widens the stems and leaves the height alone.
    ///
    /// PDF's own way to thicken text is to stroke it as well as fill it
    /// (`2 Tr`), and that is not this: a pen is round, so the outline grows
    /// as much up and down as sideways, and ghostscript put a fifth more
    /// ink on than the page did at any resolution. Squashing the pen flat
    /// does not survive a reader either, which strokes text under the
    /// text matrix and so undoes whatever squashed it. So the ink is drawn
    /// as what the page draws — the outline swept along the baseline,
    /// which is exactly the outline where the sweep starts and the band
    /// each of its edges sweeps (whatever the sweep reaches that the
    /// outline does not, it reached by crossing an edge) — as one path,
    /// all wound the same way and filled once. One paint puts
    /// a faded or blended bold down once, where fill and stroke overlapped
    /// and put it down twice. The text itself is set over it invisibly,
    /// so it can still be found and copied.
    fn heavy_run(
        &mut self,
        run: &chitrakar_render::text::PlacedRun,
        font: &str,
    ) -> Result<(), PdfError> {
        use chitrakar_render::text::GlyphCurve;
        let _ = writeln!(self.content, "BT\n/{font} {} Tf\n3 Tr", num(run.em));
        let mut shown = std::mem::take(&mut self.content);
        show_glyphs(&mut shown, run, &|g| self.glyph_text(font, g));
        self.content = shown;
        self.content.push_str("ET\n");

        let k = run.em / run.face.units_per_em;
        let mut path = String::new();
        for g in &run.glyphs {
            let curves = run.face.outline(g.id);
            if curves.is_empty() {
                continue;
            }
            let (sin, cos) = g.angle.sin_cos();
            // Font units, y up, to the page: scaled, leaned, turned back
            // up, turned the way the baseline runs.
            let place = |p: [f32; 2]| {
                let (x, y) = (k * (p[0] + run.lean * p[1]), -k * p[1]);
                [g.x + x * cos - y * sin, g.y + x * sin + y * cos]
            };
            let at = |p: [f32; 2]| format!("{} {}", num(p[0]), num(p[1]));
            // The outline where the sweep starts.
            let mut last: Option<[f32; 2]> = None;
            for c in &curves {
                let (from, to) = match *c {
                    GlyphCurve::Line(a, b) => (a, b),
                    GlyphCurve::Quad(a, _, b) => (a, b),
                    GlyphCurve::Cubic(a, _, _, b) => (a, b),
                };
                if last != Some(from) {
                    if last.is_some() {
                        path.push_str("h\n");
                    }
                    let _ = writeln!(path, "{} m", at(place(from)));
                }
                let _ = match *c {
                    GlyphCurve::Line(_, b) => writeln!(path, "{} l", at(place(b))),
                    // A quadratic is the cubic with its handles two
                    // thirds of the way to the control point.
                    GlyphCurve::Quad(a, q, b) => {
                        let third = |e: [f32; 2]| {
                            [
                                e[0] + (q[0] - e[0]) * 2.0 / 3.0,
                                e[1] + (q[1] - e[1]) * 2.0 / 3.0,
                            ]
                        };
                        writeln!(
                            path,
                            "{} {} {} c",
                            at(place(third(a))),
                            at(place(third(b))),
                            at(place(b))
                        )
                    }
                    GlyphCurve::Cubic(_, p, q, b) => {
                        writeln!(path, "{} {} {} c", at(place(p)), at(place(q)), at(place(b)))
                    }
                };
                last = Some(to);
            }
            path.push_str("h\n");
            // The band each edge sweeps: between the edge and the edge
            // moved along, closed across its ends — exactly the swept
            // region wherever the edge runs one way across the sweep, so
            // a curve is cut where it turns back. Each band is wound the
            // way the outline is, so that under the nonzero rule nothing
            // cancels. Where the outline winds is read off its control
            // polygon, which outer contours dominate.
            let pieces: Vec<[[f32; 2]; 4]> = curves
                .iter()
                .flat_map(|c| {
                    let cubic = match *c {
                        GlyphCurve::Line(a, b) => {
                            let (a, b) = (place(a), place(b));
                            return vec![[a, a, b, b]];
                        }
                        GlyphCurve::Quad(a, q, b) => {
                            let third = |e: [f32; 2]| {
                                [
                                    e[0] + (q[0] - e[0]) * 2.0 / 3.0,
                                    e[1] + (q[1] - e[1]) * 2.0 / 3.0,
                                ]
                            };
                            [place(a), place(third(a)), place(third(b)), place(b)]
                        }
                        GlyphCurve::Cubic(a, p, q, b) => [place(a), place(p), place(q), place(b)],
                    };
                    one_way_across(cubic, [-sin, cos])
                })
                .collect();
            let cross = |a: [f32; 2], b: [f32; 2]| a[0] * b[1] - a[1] * b[0];
            let winding: f32 = pieces
                .iter()
                .map(|c| cross(c[0], c[1]) + cross(c[1], c[2]) + cross(c[2], c[3]))
                .sum();
            let d = [run.thicken * cos, run.thicken * sin];
            let plus = |p: [f32; 2]| [p[0] + d[0], p[1] + d[1]];
            for c in &pieces {
                let turn = cross([c[3][0] - c[0][0], c[3][1] - c[0][1]], d);
                if turn.abs() < 1e-6 {
                    continue;
                }
                let c = if (turn > 0.0) == (winding > 0.0) {
                    *c
                } else {
                    [c[3], c[2], c[1], c[0]]
                };
                let _ = writeln!(
                    path,
                    "{} m {} {} {} c {} l {} {} {} c h",
                    at(c[0]),
                    at(c[1]),
                    at(c[2]),
                    at(c[3]),
                    at(plus(c[3])),
                    at(plus(c[2])),
                    at(plus(c[1])),
                    at(plus(c[0]))
                );
            }
        }
        if !path.is_empty() {
            let _ = write!(self.content, "{}\n{path}f\n", self.type_op(&run.fill)?);
        }
        Ok(())
    }

    /// The operator for type: black is the black ink alone, whichever way it
    /// was said, since four inks one over another show a fringe of whichever
    /// plate is a hair off.
    fn type_op(&self, color: &AuthoredColor) -> Result<String, PdfError> {
        match color.flat() {
            AuthoredColor::Srgb { r, g, b, a }
                if self.separate.is_some() && [*r, *g, *b].iter().all(|v| *v <= 0.0) =>
            {
                let k = AuthoredColor::Cmyk {
                    c: 0.0,
                    m: 0.0,
                    y: 0.0,
                    k: 1.0,
                    a: *a,
                };
                self.color_op(&k, false)
            }
            color => self.color_op(color, false),
        }
    }

    /// The operator setting a colour, for filling (`stroke` false) or
    /// stroking: ink when the document is in ink, sRGB otherwise. Alpha
    /// is not here; it goes into the graphics state.
    fn color_op(&self, color: &AuthoredColor, stroke: bool) -> Result<String, PdfError> {
        // A PDF carries no palette of ours, so a colour standing for a
        // swatch prints as what that swatch means.
        let color = color.flat();
        let (space_op, set_op, rgb_op) = if stroke {
            ("CS", "SC", "RG")
        } else {
            ("cs", "sc", "rg")
        };
        match (&self.separate, color) {
            // `flat` returns one of the two below.
            (_, AuthoredColor::Named { .. }) => unreachable!(),
            (Some(_), AuthoredColor::Cmyk { c, m, y, k, .. }) => Ok(format!(
                "/CS0 {space_op} {} {} {} {} {set_op}",
                num(c.clamp(0.0, 1.0)),
                num(m.clamp(0.0, 1.0)),
                num(y.clamp(0.0, 1.0)),
                num(k.clamp(0.0, 1.0))
            )),
            (Some(sep), AuthoredColor::Srgb { r, g, b, .. }) => {
                let ink = sep.separate(&[*r, *g, *b]).map_err(PdfError::Color)?;
                Ok(format!(
                    "/CS0 {space_op} {} {} {} {} {set_op}",
                    num(ink[0] as f32 / 255.0),
                    num(ink[1] as f32 / 255.0),
                    num(ink[2] as f32 / 255.0),
                    num(ink[3] as f32 / 255.0)
                ))
            }
            (None, color) => {
                let opaque = match *color {
                    AuthoredColor::Srgb { r, g, b, .. } => AuthoredColor::Srgb { r, g, b, a: 1.0 },
                    AuthoredColor::Cmyk { c, m, y, k, .. } => {
                        AuthoredColor::Cmyk { c, m, y, k, a: 1.0 }
                    }
                    // `flat` returns one of the two above.
                    AuthoredColor::Named { .. } => unreachable!(),
                };
                // Through the naive formula, as the renderer shows it
                // without a profile.
                let [r, g, b, _] = chitrakar_color::to_working(&opaque).to_srgb8();
                Ok(format!(
                    "{} {} {} {rgb_op}",
                    num(r as f32 / 255.0),
                    num(g as f32 / 255.0),
                    num(b as f32 / 255.0)
                ))
            }
        }
    }

    /// Draw a live node inside the current transform.
    fn draw_node(&mut self, id: NodeId) -> Result<(), PdfError> {
        self.draw_node_held(id, None)
    }

    /// Draw a layer, and — when `hold` is the layer under it drawn as a
    /// group of its own — only where that layer is: a soft mask read by
    /// its alpha, which is the engine's hold (`Cover`). The mask is set in
    /// the space the two layers share, before this one's own placement;
    /// the layer goes down as one isolated group under it, so a fill and
    /// a stroke over it are held once.
    fn draw_node_held(&mut self, id: NodeId, hold: Option<usize>) -> Result<(), PdfError> {
        let node = self.doc.node(id)?.clone();
        // Effects the engine draws under the layer go down first, as a
        // picture — PDF has no blur — and the layer stays live over them.
        if self.lighting != Some(id) {
            self.effect_image(id, false, node.blend)?;
        }
        // A blended layer wearing an inner shadow or a bevel is lit before
        // it is blended, as on the page (`lit_apart`): the layer and those
        // drawn plainly in a group of their own, and the group blended.
        // Each blended by itself, a Multiply layer's highlight and a
        // Screen layer's shade came to nothing.
        if node.blend != BlendMode::Normal
            && self.plain != Some(id)
            && self.lighting != Some(id)
            && node.effects.iter().any(|e| e.over() && e.draws())
        {
            let outer = std::mem::take(&mut self.content);
            let was = self.lighting.replace(id);
            self.doc.apply(Command::SetBlendMode {
                id,
                blend: BlendMode::Normal,
            })?;
            let drawn = self.draw_node_held(id, hold);
            self.doc.apply(Command::SetBlendMode {
                id,
                blend: node.blend,
            })?;
            self.lighting = was;
            let inner = std::mem::replace(&mut self.content, outer);
            drawn?;
            let obj = self.push(&[]);
            let name = format!("Fm{}", self.forms.len());
            self.xobjects.push((name.clone(), obj));
            self.forms.push((obj, inner, false));
            self.content.push_str("q\n");
            if let Some(gs) = self.gstate(1.0, 1.0, node.blend) {
                let _ = writeln!(self.content, "/{gs} gs");
            }
            let _ = writeln!(self.content, "/{name} Do\nQ");
            return Ok(());
        }
        self.content.push_str("q\n");
        if let Some(g) = hold {
            if let Some(gs) = self.gstate_masked(1.0, 1.0, BlendMode::Normal, Some((g, "Alpha"))) {
                let _ = writeln!(self.content, "/{gs} gs");
            }
        }
        let t = node.transform;
        if t != Transform::default() {
            let _ = writeln!(
                self.content,
                "{} {} {} {} {} {} cm",
                num(t.a),
                num(t.b),
                num(t.c),
                num(t.d),
                num(t.e),
                num(t.f)
            );
        }
        // A layer the engine composites as one picture — a group, a frame,
        // a copy, a brush layer's several strokes — and then fades or
        // blends, is a transparency group here: drawn into a form of its
        // own, isolated as the engine isolates it, and that form laid down
        // once with the fade and the blend. Its parts drawn one by one
        // would each take the fade, twice where two overlap, and each
        // blend against the others; so such a layer went as pixels.
        //
        // And any layer with a mask, which the engine takes once over the
        // layer's own surface: a shape's fill and its stroke masked each
        // as it painted would be masked twice where they overlap. The mask
        // goes on the group as it lands, as a soft mask (`soft_mask`).
        // Text too: the engine draws a block's letters as one and fades
        // it once, and its letters faded one by one came out darker
        // wherever two met — an underline over a descender, tight
        // tracking, a stacked accent.
        let composite = matches!(
            &node.kind,
            NodeKind::Group
                | NodeKind::Artboard { .. }
                | NodeKind::Instance { .. }
                | NodeKind::Paint { .. }
                | NodeKind::Text(_)
        );
        let many = match &node.kind {
            NodeKind::Paint { strokes } => strokes.len() > 1,
            _ => composite,
        };
        // And a shape that paints twice — a fill and a stroke over it —
        // with a blend, which the engine takes once over the two
        // (`a_shapes_mask_and_blend_are_taken_once`). Each paint blended
        // here was the stroke blended with the fill where they overlap.
        let paints_twice = matches!(
            &node.kind,
            NodeKind::Vector { fill, gradient, stroke: Some(_), .. }
                if fill.is_some() || gradient.is_some()
        );
        // And a group holding a layer that blends, which the engine draws
        // on a surface of its own so the blend meets only what the group
        // holds (`reads_backdrop`); drawn straight onto the page here, a
        // Saturation layer in a group took its colour from the page. A
        // copy on the engine's terms: where layers of its own stand in
        // and read the page — one drawing the original entire draws it
        // straight in, and the original isolates itself.
        let holds_a_blend = match &node.kind {
            NodeKind::Group => chitrakar_render::reads_backdrop(&self.doc, id)?,
            // A turned frame as a group; an upright one the engine draws
            // where it stands, and its blends reach the page.
            NodeKind::Artboard { .. } => {
                chitrakar_render::reads_backdrop(&self.doc, id)? && !lays_in_place(&self.doc, id)
            }
            NodeKind::Instance { of, .. } => {
                let stand_ins = if chitrakar_render::takes_stand_ins(&self.doc, *of) {
                    chitrakar_render::copy_children(&self.doc, id)?
                } else {
                    Vec::new()
                };
                // And one with an effect of its own, which grows from the
                // copy drawn apart, of a blended layer, or of a frame that
                // is not: over the copy's own shadow, a Multiply was black.
                (!stand_ins.is_empty()
                    && chitrakar_render::any_reads_backdrop(&self.doc, &stand_ins)?)
                    || (!node.effects.is_empty()
                        && (chitrakar_render::copies_a_blend(&self.doc, id)
                            || chitrakar_render::copies_a_frame_in_place(
                                &self.doc,
                                id,
                                chitrakar_render::ancestor_space(&self.doc, id),
                            )))
            }
            _ => false,
        };
        // Type in a see-through colour is drawn as one by the engine, and
        // faded once over the whole of it: letter by letter, every overlap
        // and every underline across a descender came out darker. A group
        // of its own, faded by the colour as by the layer.
        // Only where every stretch and line shares the block's see-through:
        // a run of its own (solid red in faded text, or faded in solid)
        // keeps its own, laid on as it paints.
        let text_fade = match &node.kind {
            NodeKind::Text(spec) => {
                let typeset = chitrakar_render::text::placed(spec);
                let a = spec.fill.alpha();
                let shared = typeset
                    .runs
                    .iter()
                    .map(|r| r.fill.alpha())
                    .chain(typeset.decorations.iter().map(|(_, f)| f.alpha()))
                    .all(|b| (b - a).abs() < 1e-6);
                if shared {
                    a
                } else {
                    1.0
                }
            }
            _ => 1.0,
        };
        let isolate = node.mask.is_some()
            || hold.is_some()
            || text_fade < 1.0
            || holds_a_blend
            || (paints_twice && node.blend != BlendMode::Normal)
            || (many && (node.opacity < 1.0 || node.blend != BlendMode::Normal));
        let outer = isolate.then(|| std::mem::take(&mut self.content));
        // Inside a group of its own it goes down on what the group holds, and
        // where that is nothing on what the group comes down on: left as it
        // was there, a half-clear shape in a masked group was fifty levels
        // too dark. (A copy's own are drawn where the copied one is, which is
        // not where they come down.)
        let meets = self.meets_of(id)?;
        let whole = composite && isolate;
        let copy = matches!(node.kind, NodeKind::Instance { .. });
        let lands = landing_blend(&self.doc, id, &node) == BlendMode::Normal && !copy;
        self.meets = match &meets {
            Some(m) if whole && lands => Some(std::rc::Rc::new(m.faded(node.opacity * text_fade))),
            // (A shape that lands by a blend is faded as it paints, and the
            // group it is painted into lands whole.)
            m if !isolate || lands || (!whole && !copy) => m.clone(),
            _ => None,
        };
        match isolate {
            true if lands => self
                .within
                .push((id, if whole { node.opacity } else { 1.0 })),
            true => self.apart += 1,
            false => {}
        }
        // Inside the group, what it draws goes down plainly and the blend
        // is the group's, taken as it lands. So is the fade of a layer the
        // engine fades once, over the whole of it; a shape, a picture or
        // type is faded as it paints, there as here, and keeps its fade.
        let (opacity, blend) = match (isolate, composite) {
            (false, _) => (node.opacity, node.blend),
            (true, true) => (1.0, BlendMode::Normal),
            (true, false) => (node.opacity, BlendMode::Normal),
        };
        match &node.kind {
            // Hard strokes, each a filled path of what it covers, in the
            // order they were laid (see `is_live`).
            NodeKind::Paint { strokes } => {
                for stroke in strokes {
                    let outlines = crate::strokes::outlines(stroke);
                    if outlines.is_empty() {
                        continue;
                    }
                    // A state of its own: a translucent stroke's alpha is
                    // graphics state, and would otherwise outlive it onto
                    // an opaque one after it.
                    self.content.push_str("q\n");
                    if let Some(gs) = self.gstate(opacity * stroke.color.alpha(), 1.0, blend) {
                        let _ = writeln!(self.content, "/{gs} gs");
                    }
                    let path = outline_ops(&outlines);
                    // Nonzero: the outlines of one stroke overlap where its
                    // segments meet, and a stroke lays its paint once.
                    let _ = write!(
                        self.content,
                        "{}\n{path}f\nQ\n",
                        self.color_op(&stroke.color, false)?
                    );
                }
            }
            // `is_live` already sent these down the pixel path.
            NodeKind::Clone { .. } => {}
            NodeKind::Group => {
                // The group's own fade and blend, if it has either, are
                // the transparency group it is drawn into: nothing to set
                // here, just the children in order.
                let kids = self.doc.children_of(id)?.to_vec();
                self.draw_siblings(&kids)?;
            }
            // A block to leave rather than a function to return from:
            // every way out has to reach the `Q` below, which closes the
            // copy's own `q` and takes its placement off again. Returned
            // from, a copy with layers of its own standing in left its
            // placement on everything drawn after it in the PDF.
            NodeKind::Instance { of, .. } => 'copy: {
                // Where the copy stands in for some of the original's
                // layers with layers of its own, what goes over is what
                // the copy draws. Those layers are written in the
                // original group's own child space — which is the space
                // undoing the original's placement arrives at — so they
                // are drawn here with nothing between.
                let stand_ins = if chitrakar_render::takes_stand_ins(&self.doc, *of) {
                    chitrakar_render::copy_children(&self.doc, id)?
                } else {
                    Vec::new()
                };
                if !stand_ins.is_empty() {
                    self.draw_siblings(&stand_ins)?;
                    break 'copy;
                }
                // The original's own placement is undone first: a copy
                // puts the picture where the copy is. A copy of a layer
                // that has since gone draws nothing, as on the page —
                // asked with `?`, the whole export failed.
                let Ok(master) = self.doc.node(*of) else {
                    break 'copy;
                };
                // Nor does a copy of one that is hidden or faded to
                // nothing: a copy draws what the original draws, and that
                // is nothing. Drawn anyway, a copy of a hidden layer was
                // in every PDF and on no page.
                if !master.visible || master.opacity <= 0.0 {
                    break 'copy;
                }
                if let Some(back) = chitrakar_render::invert(master.transform) {
                    let _ = writeln!(
                        self.content,
                        "{} {} {} {} {} {} cm",
                        num(back.a),
                        num(back.b),
                        num(back.c),
                        num(back.d),
                        num(back.e),
                        num(back.f)
                    );
                    self.draw_node(*of)?;
                }
            }
            NodeKind::Artboard {
                width,
                height,
                background,
                ..
            } => {
                // The ground first, then the frame's rectangle as the
                // clip everything inside is drawn against. Both are
                // already inside this node's own q/Q, so the clip lifts
                // with it.
                let rect = format!("0 0 {} {} re\n", num(*width), num(*height));
                if let Some(color) = background {
                    // As see-through as its colour is, and in a state of its
                    // own, so what stands on it is not.
                    let clear = self.gstate(color.alpha(), 1.0, BlendMode::Normal);
                    let _ = writeln!(self.content, "q");
                    if let Some(gs) = clear {
                        let _ = writeln!(self.content, "/{gs} gs");
                    }
                    let _ = writeln!(self.content, "{}", self.color_op(color, false)?);
                    let _ = writeln!(self.content, "{rect}f\nQ");
                }
                let _ = writeln!(self.content, "{rect}W n");
                let kids = self.doc.children_of(id)?.to_vec();
                self.draw_siblings(&kids)?;
            }
            NodeKind::Vector {
                shape,
                fill,
                stroke,
                gradient,
            } => {
                // A polygon is written as the path through its corners.
                let as_path = shape.as_path();
                let shape = as_path.as_ref().unwrap_or(shape);
                // An outline outside a solid fill goes under it, reaching in,
                // as the SVG's does.
                let under = stroke.as_ref().filter(|s| {
                    s.width > 0.0
                        && blend == BlendMode::Normal
                        && chitrakar_doc::stroke_lies_under(
                            shape,
                            s,
                            fill.as_ref(),
                            gradient.as_ref(),
                            opacity,
                        )
                });
                // A line painted with a gradient is the region it covers, with
                // the shading through it.
                let ramped = stroke
                    .as_ref()
                    .and_then(|s| crate::strokes::ramped(shape, s));
                match (under, &ramped) {
                    (Some(s), Some(r)) => self.ramp_stroke(s, r, false, opacity, blend)?,
                    (Some(s), None) => self.outside_under(shape, s, opacity, blend)?,
                    _ => {}
                }
                let over = stroke.as_ref().filter(|_| under.is_none());
                let over = over.zip(ramped.as_ref());
                let stroke = if under.is_some() || ramped.is_some() {
                    &None
                } else {
                    stroke
                };
                // A gradient paints in place of the flat fill, as on the
                // page: a shading, clipped to the shape.
                if let Some(g) = gradient {
                    let rule = if matches!(shape, VectorShape::Path { .. }) {
                        "W*"
                    } else {
                        "W"
                    };
                    let cut = format!("{}{rule} n\n", path_ops(shape));
                    let (x0, y0, x1, y1) = chitrakar_render::gradient_box(shape);
                    self.gradient_fill(g, &cut, [x0, y0, x1, y1], opacity, blend)?;
                }
                let fill = if gradient.is_some() { &None } else { fill };
                let alpha = |c: Option<&AuthoredColor>| c.map_or(1.0, |c| c.alpha());
                let gs = self.gstate(
                    opacity * alpha(fill.as_ref()),
                    opacity * alpha(stroke.as_ref().map(|s| &s.color)),
                    blend,
                );
                if let Some(gs) = gs {
                    let _ = writeln!(self.content, "/{gs} gs");
                }
                let path = path_ops(shape);
                if let Some(fill) = fill {
                    let _ = writeln!(self.content, "{}", self.color_op(fill, false)?);
                    let rule = if matches!(shape, VectorShape::Path { .. }) {
                        "f*"
                    } else {
                        "f"
                    };
                    let _ = writeln!(self.content, "{path}{rule}");
                }
                if let Some((s, r)) = over {
                    self.ramp_stroke(s, r, true, opacity, blend)?;
                }
                // A stroke whose width varies along it is the region it
                // covers, filled in its colour under a state of its own —
                // its alpha is the stroke's, where the state above holds
                // the fill's — and with whatever it carries at its ends,
                // which are among its pieces.
                let tapered = stroke
                    .as_ref()
                    .and_then(|s| crate::strokes::tapered_outlines(shape, s));
                if let (Some(outlines), Some(s)) = (&tapered, stroke) {
                    self.content.push_str("q\n");
                    // A varying band to one side is the doubled band's
                    // outline, clipped as the even stroke's is below.
                    match chitrakar_doc::stroke_align(shape, s) {
                        chitrakar_doc::StrokeAlign::Centre => {}
                        chitrakar_doc::StrokeAlign::Inside => {
                            let _ = writeln!(self.content, "{path}W* n");
                        }
                        chitrakar_doc::StrokeAlign::Outside => {
                            let _ = writeln!(
                                self.content,
                                "-1000000 -1000000 2000000 2000000 re\n{path}W* n"
                            );
                        }
                    }
                    let a = opacity * s.color.alpha();
                    let gs = self.gstate_always(a, a, blend);
                    let _ = writeln!(self.content, "/{gs} gs");
                    let _ = write!(
                        self.content,
                        "{}\n{}f\nQ\n",
                        self.color_op(&s.color, false)?,
                        outline_ops(outlines)
                    );
                }
                let stroke = if tapered.is_some() { &None } else { stroke };
                if let Some(stroke) = stroke {
                    if stroke.width > 0.0 {
                        let _ = writeln!(self.content, "{}", self.color_op(&stroke.color, true)?);
                        // PDF's own dash: the same lengths on and off,
                        // starting as far into them as the stroke says —
                        // which is what PDF calls the dash's phase.
                        let dash = dashes(&stroke.dash);
                        let phase = if dash.is_empty() || !stroke.dash_offset.is_finite() {
                            0.0
                        } else {
                            stroke.dash_offset
                        };
                        let dashing = format!(
                            "[{}] {} d",
                            if dash.is_empty() {
                                String::new()
                            } else {
                                dash.join(" ")
                            },
                            num(phase)
                        );
                        let _ = writeln!(self.content, "{dashing}");
                        match shape {
                            // A band to one side of the edge is a
                            // straddling band on a shape moved half a
                            // width that way — which is how SVG is given
                            // it too. Clipping to one side would do it as
                            // well, but a clip's own edge is antialiased
                            // against an edge the fill already
                            // antialiased, and the two do not add up: a
                            // seam all the way round.
                            VectorShape::Rect { .. } | VectorShape::Ellipse { .. } => {
                                let align = chitrakar_doc::stroke_align(shape, stroke);
                                let off = match align {
                                    chitrakar_doc::StrokeAlign::Inside => stroke.width / 2.0,
                                    chitrakar_doc::StrokeAlign::Centre => 0.0,
                                    chitrakar_doc::StrokeAlign::Outside => -stroke.width / 2.0,
                                };
                                // Dashes end the way the renderer ends
                                // them — a dotted line is round ends on
                                // dashes of nothing, which PDF's own
                                // butt ends leave as nothing at all —
                                // and the band turns a corner rounded,
                                // as the renderer reads it off its
                                // distance from the edge, except inside,
                                // where its outer corner is the rect's.
                                let cap = match stroke.cap {
                                    chitrakar_doc::StrokeCap::Butt => 0,
                                    chitrakar_doc::StrokeCap::Round => 1,
                                    chitrakar_doc::StrokeCap::Square => 2,
                                };
                                // Dashed, the dashes turn the corners as
                                // the line is told to (the renderer draws
                                // them as lines); the PDF kept its own
                                // join and Corners changed only the page.
                                let dashed = stroke.dash.iter().any(|d| *d > 0.0);
                                let join = match (dashed, stroke.join, align) {
                                    (true, chitrakar_doc::StrokeJoin::Miter, _) => 0,
                                    (true, chitrakar_doc::StrokeJoin::Round, _) => 1,
                                    (true, chitrakar_doc::StrokeJoin::Bevel, _) => 2,
                                    (false, _, chitrakar_doc::StrokeAlign::Inside) => 0,
                                    (false, _, _) => 1,
                                };
                                let _ = writeln!(self.content, "{cap} J {join} j");
                                let w = num(stroke.width);
                                if off == 0.0 {
                                    let _ = writeln!(self.content, "{w} w\n{path}S");
                                } else if let Some(moved) = chitrakar_render::inset(shape, off) {
                                    // A corner rounded no wider than half
                                    // the band is square once it is moved
                                    // in, and its outer edge stood past
                                    // the shape's round one: cut to the
                                    // shape, as the SVG's is.
                                    let tight = off > 0.0
                                        && matches!(shape, VectorShape::Rect { radius, .. }
                                            if *radius > 0.0 && *radius <= off);
                                    let cut = if tight {
                                        format!("{path}W n\n")
                                    } else {
                                        String::new()
                                    };
                                    let _ = writeln!(
                                        self.content,
                                        "q\n{cut}1 0 0 1 {} {} cm\n{}{w} w S\nQ",
                                        num(off),
                                        num(off),
                                        path_ops(&moved)
                                    );
                                } else if off > 0.0 {
                                    // A band inside as thick as the shape
                                    // leaves no shape to move: it covers
                                    // all of it, as the engine draws it —
                                    // the edge stroked twice as wide, cut
                                    // to the shape. Left out, the PDF
                                    // showed the fill alone.
                                    let _ = writeln!(
                                        self.content,
                                        "q\n{path}W n\n[] 0 d\n{} w\n{path}S\nQ",
                                        num(stroke.width * 2.0)
                                    );
                                }
                            }
                            // A centred line, ending and turning the way
                            // the renderer draws it. PDF numbers the same
                            // three of each: butt, round, square for a
                            // cap; miter, round, bevel for a join.
                            VectorShape::Path { .. } | VectorShape::Polygon { .. } => {
                                let cap = match stroke.cap {
                                    chitrakar_doc::StrokeCap::Butt => 0,
                                    chitrakar_doc::StrokeCap::Round => 1,
                                    chitrakar_doc::StrokeCap::Square => 2,
                                };
                                let join = match stroke.join {
                                    chitrakar_doc::StrokeJoin::Miter => 0,
                                    chitrakar_doc::StrokeJoin::Round => 1,
                                    chitrakar_doc::StrokeJoin::Bevel => 2,
                                };
                                let mut heads_left = true;
                                // A band to one side of a closed path: the
                                // line twice as wide, clipped to the path
                                // for one inside and to all but the path
                                // for one outside, as the renderer draws
                                // it. (A clip's edge meets the fill's at
                                // the outline, which the one-sided moves a
                                // rect and an ellipse get cannot do here.)
                                let pieces = marker_outlines(shape, stroke);
                                let a = opacity * stroke.color.alpha();
                                match chitrakar_doc::stroke_align(shape, stroke) {
                                    // A see-through line with something at
                                    // its ends: the line and its heads are
                                    // one paint on the page, laid on once.
                                    // Each faded on its own, a head was
                                    // darker where the line ran under it —
                                    // so the two go down solid in a group,
                                    // which the fade comes down on.
                                    chitrakar_doc::StrokeAlign::Centre
                                        if !pieces.is_empty() && a < 1.0 =>
                                    {
                                        // Said again inside: a reader may
                                        // start a group's content with the
                                        // state's defaults rather than what
                                        // the page had set, and poppler drew
                                        // a dashed line there solid.
                                        let mut inner = format!(
                                            "{}\n{dashing}\n{cap} J {join} j {} M {} w\n{path}S\n",
                                            self.color_op(&stroke.color, true)?,
                                            num(stroke.miter_limit()),
                                            num(stroke.width)
                                        );
                                        let ink = self.color_op(&stroke.color, false)?;
                                        for piece in &pieces {
                                            let _ = writeln!(inner, "{ink}\n{piece}f");
                                        }
                                        let obj = self.push(&[]);
                                        let name = format!("Fm{}", self.forms.len());
                                        self.xobjects.push((name.clone(), obj));
                                        self.forms.push((obj, inner, false));
                                        let _ = writeln!(self.content, "q");
                                        if let Some(gs) = self.gstate(a, a, blend) {
                                            let _ = writeln!(self.content, "/{gs} gs");
                                        }
                                        let _ = writeln!(self.content, "/{name} Do\nQ");
                                        heads_left = false;
                                    }
                                    chitrakar_doc::StrokeAlign::Centre => {
                                        let _ = writeln!(
                                            self.content,
                                            "{cap} J {join} j {} M {} w\n{path}S",
                                            num(stroke.miter_limit()),
                                            num(stroke.width)
                                        );
                                    }
                                    side => {
                                        let around = if side == chitrakar_doc::StrokeAlign::Outside
                                        {
                                            "-1000000 -1000000 2000000 2000000 re\n"
                                        } else {
                                            ""
                                        };
                                        let _ = writeln!(
                                            self.content,
                                            "q\n{around}{path}W* n\n{cap} J {join} j {} M {} w\n{path}S\nQ",
                                            num(stroke.miter_limit()),
                                            num(stroke.width * 2.0)
                                        );
                                    }
                                }
                                // PDF has no markers, so what a line
                                // carries at its ends is drawn: filled
                                // outlines in the line's own colour,
                                // which keeps them vector rather than a
                                // picture of themselves.
                                // Filled at the line's own see-through,
                                // not the fill's: under the shape's state a
                                // translucent line's heads came out solid.
                                if heads_left && !pieces.is_empty() {
                                    let gs = self.gstate_always(a, a, blend);
                                    let _ = writeln!(self.content, "q");
                                    let _ = writeln!(self.content, "/{gs} gs");
                                    for piece in pieces {
                                        let _ = writeln!(
                                            self.content,
                                            "{}\n{piece}f",
                                            self.color_op(&stroke.color, false)?
                                        );
                                    }
                                    let _ = writeln!(self.content, "Q");
                                }
                            }
                        }
                    }
                }
            }
            NodeKind::Raster(raster) => {
                if let (Some(own), Some(res)) = (
                    self.doc.resource(&raster.resource_id).cloned(),
                    self.doc.drawn(&raster.resource_id).cloned(),
                ) {
                    if !res.rgba8.is_empty() {
                        if let Some(gs) = self.gstate(opacity, opacity, blend) {
                            let _ = writeln!(self.content, "/{gs} gs");
                        }
                        let of = Some((raster.resource_id.as_str(), &res));
                        let name = self.image_of(res.width, res.height, &res.rgba8, of)?;
                        // The unit square's top row is the image's first
                        // row: with y downwards here, that is a flip.
                        let _ = writeln!(
                            self.content,
                            "{} 0 0 {} 0 {} cm\n/{name} Do",
                            own.width,
                            -(own.height as i64),
                            own.height
                        );
                    }
                }
            }
            NodeKind::Text(spec) => {
                // Each stretch at its own see-through, unless the group
                // already fades them all alike (`text_fade`).
                let faded_by_group = text_fade < 1.0;
                let alpha_of = |c: &AuthoredColor| if faded_by_group { 1.0 } else { c.alpha() };
                let typeset = chitrakar_render::text::placed(spec);
                // One state for the block where its stretches agree, as
                // before; one for each where they do not, written even
                // when plain, or a solid run after a faded one stayed
                // faded.
                let first = typeset
                    .runs
                    .first()
                    .map_or(spec.fill.alpha(), |r| r.fill.alpha());
                let mixed = !faded_by_group
                    && typeset
                        .runs
                        .iter()
                        .map(|r| r.fill.alpha())
                        .chain(typeset.decorations.iter().map(|(_, f)| f.alpha()))
                        .any(|a| (a - first).abs() > 1e-6);
                if !mixed {
                    if let Some(gs) = self.gstate(
                        opacity * if faded_by_group { 1.0 } else { first },
                        1.0,
                        blend,
                    ) {
                        let _ = writeln!(self.content, "/{gs} gs");
                    }
                }
                // One text object per stretch set in one way: a face, a
                // colour and a weight are chosen once and the glyphs
                // shown, rather than switched per letter.
                for run in &typeset.runs {
                    if mixed {
                        let gs = self.gstate_always(opacity * alpha_of(&run.fill), 1.0, blend);
                        let _ = writeln!(self.content, "/{gs} gs");
                    }
                    let font = self.font_resource(run.face.clone(), &run.glyphs);
                    if run.thicken > 0.0 {
                        self.heavy_run(run, &font)?;
                        continue;
                    }
                    // Said every time: the mode is graphics state, not the
                    // text object's, and outlives `ET` — so a stretch set
                    // after a bold one was stroked too, and the regular
                    // letters of a word came out as heavy as the rest.
                    let _ = writeln!(
                        self.content,
                        "BT\n/{font} {} Tf\n{}\n0 Tr",
                        num(run.em),
                        self.type_op(&run.fill)?
                    );
                    // Each glyph on its own matrix: the shaper's position,
                    // turned the way its baseline runs, y turned back up for
                    // the glyph, and the lean a synthesized italic would
                    // draw with.
                    let mut shown = std::mem::take(&mut self.content);
                    show_glyphs(&mut shown, run, &|g| self.glyph_text(&font, g));
                    self.content = shown;
                    self.content.push_str("ET\n");
                }
                // Underline and strike-through: bands in the colour of
                // whichever stretch each belongs to.
                for ([x0, y0, x1, y1], fill) in &typeset.decorations {
                    if mixed {
                        let gs = self.gstate_always(opacity * alpha_of(fill), 1.0, blend);
                        let _ = writeln!(self.content, "/{gs} gs");
                    }
                    let _ = writeln!(
                        self.content,
                        "{}\n{} {} {} {} re f",
                        self.type_op(fill)?,
                        num(*x0),
                        num(*y0),
                        num(x1 - x0),
                        num(y1 - y0)
                    );
                }
            }
            NodeKind::Adjustment(_) | NodeKind::Filter(_) => {
                unreachable!("not live: see is_live")
            }
        }
        match isolate {
            true if lands => {
                self.within.pop();
            }
            true => self.apart -= 1,
            false => {}
        }
        self.meets = meets;
        if let Some(outer) = outer {
            let inner = std::mem::replace(&mut self.content, outer);
            // The number now, the stream at the end (`finish`).
            let obj = self.push(&[]);
            let name = format!("Fm{}", self.forms.len());
            self.xobjects.push((name.clone(), obj));
            self.forms.push((obj, inner, false));
            let alpha = if composite {
                node.opacity * text_fade
            } else {
                1.0
            };
            // A shape's hard edge is a clip, sharp at any size, set in the
            // space round the layer and taken back out of what follows.
            let cut = node.mask.as_ref().and_then(hard_edged).and_then(|m| {
                let at = chitrakar_render::invert(node.transform)?.compose(m.1);
                Some((m.0, at, m.2, chitrakar_render::invert(at)?))
            });
            if let Some((shape, at, inverted, back)) = &cut {
                let _ = writeln!(self.content, "{}", cm(*at));
                if *inverted {
                    self.content
                        .push_str("-1000000 -1000000 2000000 2000000 re\n");
                }
                let _ = writeln!(self.content, "{}W* n\n{}", path_ops(shape), cm(*back));
            }
            let mask = match node.mask {
                Some(_) if cut.is_none() => {
                    // (Its fade, where that is written inside.)
                    let fade = if composite { alpha } else { node.opacity };
                    Some(self.soft_mask(id, node.transform, fade)?)
                }
                _ => None,
            };
            let mask = mask.map(|g| (g, "Luminosity"));
            // Held and masked both, the layer wants two soft masks and a
            // state has one. So its own mask goes on a group of its own,
            // and that group is what the hold — already set, in the space
            // the two layers share — and the fade and blend come down on:
            // the layer masked first and then held, as the engine cuts it.
            let (name, mask) = match (hold, mask) {
                (Some(_), Some(own)) => {
                    let gs = self
                        .gstate_masked(1.0, 1.0, BlendMode::Normal, Some(own))
                        .expect("a soft mask is a state");
                    let obj = self.push(&[]);
                    let outer = format!("Fm{}", self.forms.len());
                    self.xobjects.push((outer.clone(), obj));
                    self.forms
                        .push((obj, format!("/{gs} gs\n/{name} Do\n"), false));
                    (outer, None)
                }
                (_, mask) => (name, mask),
            };
            // By the blend it copies, for a copy with none of its own: the
            // group is isolated, so the original's blend inside it meets
            // nothing, and the engine brings a held or masked copy of a
            // blended layer down by that blend where it stands (the held
            // copy of a blend in `draw_layer`). Landing Normal, a copy of
            // a Color brush held to the brush came out its own colours
            // (page 341 of the shifted blends).
            let land = landing_blend(&self.doc, id, &node);
            if let Some(gs) = self.gstate_masked(alpha, alpha, land, mask) {
                let _ = writeln!(self.content, "/{gs} gs");
            }
            let _ = writeln!(self.content, "/{name} Do");
        }
        self.meets = None;
        self.content.push_str("Q\n");
        // And the ones it draws over the layer, an inner shadow's shading.
        self.effect_image(id, true, node.blend)?;
        Ok(())
    }

    /// An outline outside its shape, drawn as one across the edge and twice
    /// as wide for the fill to be laid over (`stroke_lies_under`).
    fn outside_under(
        &mut self,
        shape: &VectorShape,
        s: &chitrakar_doc::Stroke,
        opacity: f32,
        blend: BlendMode,
    ) -> Result<(), PdfError> {
        let a = opacity * s.color.alpha();
        let gs = self.gstate_always(a, a, blend);
        let _ = writeln!(self.content, "q\n/{gs} gs");
        if let Some(outlines) = crate::strokes::tapered_outlines(shape, s) {
            let ink = self.color_op(&s.color, false)?;
            let _ = write!(self.content, "{ink}\n{}f\nQ\n", outline_ops(&outlines));
            return Ok(());
        }
        // An ellipse's band ends in a larger ellipse, as the engine draws it.
        if let VectorShape::Ellipse { rx, ry } = shape {
            let ink = self.color_op(&s.color, false)?;
            let outer = VectorShape::Ellipse {
                rx: rx + s.width,
                ry: ry + s.width,
            };
            let off = num(-s.width);
            let _ = write!(
                self.content,
                "{ink}\n1 0 0 1 {off} {off} cm\n{}f\nQ\n",
                path_ops(&outer)
            );
            return Ok(());
        }
        let ink = self.color_op(&s.color, true)?;
        let dash = dashes(&s.dash);
        let phase = if dash.is_empty() || !s.dash_offset.is_finite() {
            0.0
        } else {
            s.dash_offset
        };
        let cap = match s.cap {
            chitrakar_doc::StrokeCap::Butt => 0,
            chitrakar_doc::StrokeCap::Round => 1,
            chitrakar_doc::StrokeCap::Square => 2,
        };
        // A rect's band turns its corners round, whatever it says.
        let join = match (shape, s.join) {
            (VectorShape::Rect { .. }, _) | (_, chitrakar_doc::StrokeJoin::Round) => 1,
            (_, chitrakar_doc::StrokeJoin::Miter) => 0,
            (_, chitrakar_doc::StrokeJoin::Bevel) => 2,
        };
        let _ = writeln!(
            self.content,
            "{ink}\n[{}] {} d\n{cap} J {join} j {} M {} w\n{}S\nQ",
            dash.join(" "),
            num(phase),
            num(s.miter_limit()),
            num(s.width * 2.0),
            path_ops(shape)
        );
        Ok(())
    }

    /// A line painted with a gradient: what it covers as the clip, on its own
    /// side of the shape where it is `kept` to one, and the shading through it.
    fn ramp_stroke(
        &mut self,
        s: &chitrakar_doc::Stroke,
        r: &crate::strokes::Ramped,
        kept: bool,
        opacity: f32,
        blend: BlendMode,
    ) -> Result<(), PdfError> {
        let Some(g) = s.ramp() else { return Ok(()) };
        let path = path_ops(&r.path);
        let side = match r.side {
            _ if !kept => String::new(),
            chitrakar_doc::StrokeAlign::Centre => String::new(),
            chitrakar_doc::StrokeAlign::Inside => format!("{path}W* n\n"),
            chitrakar_doc::StrokeAlign::Outside => {
                format!("-1000000 -1000000 2000000 2000000 re\n{path}W* n\n")
            }
        };
        let cut = format!("{side}{}W n\n", outline_ops(&r.outlines));
        self.gradient_fill(g, &cut, r.over, opacity, blend)
    }

    /// A shape filled with a gradient: a shading, in the unit box the
    /// gradient's geometry is written against, mapped onto the shape's box
    /// and clipped to the shape. Its colours are the engine's own ramp
    /// read off at 256 points (`ramp_color`, which the GPU backend bakes
    /// the same way), so the way the engine mixes between two stops is
    /// what the file mixes, not an approximation of it; where the ramp's
    /// alpha varies, that goes as a soft mask of the same ramp's alpha.
    fn gradient_fill(
        &mut self,
        g: &chitrakar_doc::Gradient,
        cut: &str,
        [x0, y0, x1, y1]: [f32; 4],
        opacity: f32,
        blend: BlendMode,
    ) -> Result<(), PdfError> {
        const SAMPLES: usize = 256;
        // How many periods a repeating or reflected ramp is carried to,
        // each way, before the shading's own padding takes over: at 64, a
        // page striped every twelve pixels went flat past 868.
        const REPEATS_MOST: f32 = 4096.0;
        // The most samples one shading's ramp holds, every period together.
        const RAMP_SAMPLES_MOST: usize = 262_144;
        // The most pieces one is said in, before it is one long ramp.
        // MuPDF takes no more than 256 in one function, and draws nothing.
        const PIECES_MOST: usize = 240;
        let mut stops: Vec<(f32, chitrakar_color::LinearRgba)> = g
            .stops()
            .iter()
            .map(|s| {
                (
                    s.offset,
                    // As the renderer reads a stop: a clear one keeps its
                    // colour, so red fading to clear red is red throughout.
                    chitrakar_render::resolve_stop(&self.doc, &s.color, 1.0),
                )
            })
            .collect();
        if stops.is_empty() {
            return Ok(());
        }
        // A conic gradient's layer never reaches here: it goes as pixels
        // (`is_live`).
        if matches!(g, chitrakar_doc::Gradient::Conic { .. }) {
            return Ok(());
        }
        stops.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        // How far the shading has to reach. A pad is the ramp once and
        // PDF's own extension past its ends; a reflect or a repeat has no
        // extension in PDF, so the shading is stretched over every whole
        // period of the ramp the shape reaches — read at the corners of
        // its box, where a line's position and a ring's are greatest — and
        // what it holds is the ramp with the spread already applied.
        let spread = g.spread();
        let corners = [[0.0f32, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]];
        let reach: Vec<f32> = match g {
            chitrakar_doc::Gradient::Linear { from, to, .. } => {
                let d = [to[0] - from[0], to[1] - from[1]];
                let dd = (d[0] * d[0] + d[1] * d[1]).max(1e-12);
                corners
                    .iter()
                    .map(|q| ((q[0] - from[0]) * d[0] + (q[1] - from[1]) * d[1]) / dd)
                    .collect()
            }
            chitrakar_doc::Gradient::Conic { .. } => unreachable!("returned above"),
            chitrakar_doc::Gradient::Radial {
                center,
                radius,
                axes,
                focus,
                ..
            } => {
                let a = axes.unwrap_or([1.0, 0.0, 0.0, 1.0]);
                let r = radius.max(1e-6);
                let f = chitrakar_doc::focal_offset(*center, r, *axes, *focus);
                corners
                    .iter()
                    .map(|q| {
                        let (du, dv) = (q[0] - center[0], q[1] - center[1]);
                        let (x, y) = (a[0] * du + a[1] * dv, a[2] * du + a[3] * dv);
                        chitrakar_doc::focal_ramp([x / r, y / r], f)
                    })
                    .collect()
            }
        };
        let (t0, t1) = if spread == chitrakar_doc::Spread::Pad {
            (0.0f32, 1.0f32)
        } else {
            let lo = reach
                .iter()
                .copied()
                .fold(0.0f32, f32::min)
                .floor()
                .max(-REPEATS_MOST);
            let hi = reach
                .iter()
                .copied()
                .fold(1.0f32, f32::max)
                .ceil()
                .min(REPEATS_MOST);
            // A ring is measured out from its centre, from nought.
            let lo = if matches!(g, chitrakar_doc::Gradient::Radial { .. }) {
                0.0
            } else {
                lo
            };
            (lo, hi)
        };
        // Each period sampled as finely as the ramp's own, down to eight
        // where there are thousands of them, the whole held to what a
        // shading should carry.
        let periods = (t1 - t0).round().max(1.0) as usize;
        // Said a piece at a time, from stop to stop and period to period,
        // each reading its part of one period's samples: a reader that
        // draws a shading by looking for where its colour bends looks at a
        // few places in each piece, and handed the whole as one it found
        // the same colour at all of them and drew the stripes flat.
        let pieces: Vec<(f32, f32, f32)> = {
            let mut cuts = vec![0.0f32];
            for (at, _) in &stops {
                if *at > cuts[cuts.len() - 1] + 1e-4 && *at < 1.0 - 1e-4 {
                    cuts.push(*at);
                }
            }
            cuts.push(1.0);
            if periods * (cuts.len() - 1) > PIECES_MOST {
                cuts = vec![0.0, 1.0];
            }
            if periods > PIECES_MOST {
                Vec::new()
            } else {
                (0..periods)
                    .flat_map(|k| {
                        let back = spread == chitrakar_doc::Spread::Reflect
                            && (t0 as i64 + k as i64).rem_euclid(2) == 1;
                        let n = cuts.len() - 1;
                        let cuts = &cuts;
                        (0..n).map(move |i| {
                            let (a, b) = if back {
                                (cuts[n - i], cuts[n - i - 1])
                            } else {
                                (cuts[i], cuts[i + 1])
                            };
                            let end = if back { 1.0 - b } else { b };
                            ((k as f32 + end) / periods as f32, a, b)
                        })
                    })
                    .collect()
            }
        };
        let samples = if pieces.is_empty() {
            periods * SAMPLES.min((RAMP_SAMPLES_MOST / periods).max(8))
        } else {
            SAMPLES
        };
        let ramp: Vec<[u8; 4]> = (0..samples)
            .map(|i| {
                let u = i as f32 / (samples - 1) as f32;
                let t = if pieces.is_empty() {
                    spread.place(t0 + (t1 - t0) * u)
                } else if spread != chitrakar_doc::Spread::Pad {
                    // Just inside the period's ends: a stop laid under
                    // another there shows nowhere on the page, and was a
                    // hairline of its colour at every fold.
                    u.clamp(1e-4, 1.0 - 1e-4)
                } else {
                    u
                };
                chitrakar_render::ramp_color(&stops, t).to_srgb8()
            })
            .collect();
        // The line's ends and the ring's reach, carried to `t0` and `t1`.
        let along = |from: [f32; 2], to: [f32; 2], t: f32| {
            [
                from[0] + (to[0] - from[0]) * t,
                from[1] + (to[1] - from[1]) * t,
            ]
        };
        // Where the gradient's own geometry says it, in the unit box; the
        // engine's reading of a line or a ring of no size is the colour at
        // one end, everywhere, which a shading of one colour says.
        let (kind, coords, flat) = match g {
            chitrakar_doc::Gradient::Conic { .. } => unreachable!("returned above"),
            chitrakar_doc::Gradient::Linear { from, to, .. } => {
                let degenerate = (to[0] - from[0]).hypot(to[1] - from[1]) < 1e-6;
                let (a, b) = (along(*from, *to, t0), along(*from, *to, t1));
                (
                    2,
                    format!("{} {} {} {}", num(a[0]), num(a[1]), num(b[0]), num(b[1])),
                    degenerate.then_some(0),
                )
            }
            // A ring starts as a point at the focus and its middle moves
            // toward the centre as it grows, reaching it at the outer
            // ring: so the shading's first circle is the focus, of no
            // size, and its last is `t1` rings out, its middle as far
            // past the centre as that carries it. Rings through axes of
            // their own are circles about the origin of a space carried
            // into the box by `q = center + A⁻¹ g` (`frame`, below), so
            // there the shading is drawn about the origin.
            chitrakar_doc::Gradient::Radial {
                center,
                radius,
                axes,
                focus,
                ..
            } => {
                let r = radius.max(1e-6);
                let f = chitrakar_doc::focal_offset(*center, r, *axes, *focus);
                let at = match axes {
                    Some(a) if chitrakar_doc::invert_axes(*a).is_some() => [0.0, 0.0],
                    _ => *center,
                };
                let start = [at[0] + f[0] * r, at[1] + f[1] * r];
                let end = [at[0] + f[0] * r * (1.0 - t1), at[1] + f[1] * r * (1.0 - t1)];
                (
                    3,
                    format!(
                        "{} {} 0 {} {} {}",
                        num(start[0]),
                        num(start[1]),
                        num(end[0]),
                        num(end[1]),
                        num(r * t1)
                    ),
                    (*radius < 1e-6).then_some(usize::MAX),
                )
            }
        };
        let frame = match g {
            chitrakar_doc::Gradient::Radial {
                center,
                axes: Some(axes),
                ..
            } => chitrakar_doc::invert_axes(*axes).map(|inv| {
                format!(
                    "\n{} {} {} {} {} {} cm",
                    num(inv[0]),
                    num(inv[2]),
                    num(inv[1]),
                    num(inv[3]),
                    num(center[0]),
                    num(center[1])
                )
            }),
            _ => None,
        }
        .unwrap_or_default();
        // Of no size, one end throughout: the first colour for a line, the
        // last for a ring, whatever the spread.
        let ramp: Vec<[u8; 4]> = match flat {
            Some(0) => vec![chitrakar_render::ramp_color(&stops, 0.0).to_srgb8(); samples],
            Some(_) => vec![chitrakar_render::ramp_color(&stops, 1.0).to_srgb8(); samples],
            None => ramp,
        };
        // And laid along a line of some length: a shading whose two ends
        // are one point is painted by nothing in most readers — ghostscript
        // and pdfium left the shape out, and so did reading the PDF back —
        // and with one colour throughout, which line it is says nothing.
        let (kind, coords) = if flat.is_some() {
            (2, "0 0 1 0".to_string())
        } else {
            (kind, coords)
        };
        let sampled =
            |this: &mut Self, channels: usize, data: Vec<u8>| -> Result<usize, PdfError> {
                let range = vec!["0 1"; channels].join(" ");
                let one = this.push(&stream_object(
                    &format!(
                        "<< /FunctionType 0 /Domain [0 1] /Range [{range}] /Size [{samples}] \
                     /BitsPerSample 8 /Filter /FlateDecode"
                    ),
                    &deflate(&data)?,
                ));
                if pieces.len() < 2 {
                    return Ok(one);
                }
                let each = format!("{one} 0 R ").repeat(pieces.len());
                let bounds: Vec<String> = pieces[..pieces.len() - 1]
                    .iter()
                    .map(|(end, ..)| format!("{end:.7}"))
                    .collect();
                let encode: Vec<String> = pieces
                    .iter()
                    .map(|(_, a, b)| format!("{a:.5} {b:.5}"))
                    .collect();
                Ok(this.push(
                    format!(
                        "<< /FunctionType 3 /Domain [0 1] /Range [{range}] /Functions [{}] \
                         /Bounds [{}] /Encode [{}] >>",
                        each.trim_end(),
                        bounds.join(" "),
                        encode.join(" ")
                    )
                    .as_bytes(),
                ))
            };
        let (space, channels, colours) = match &self.separate {
            Some(sep) => {
                let srgb: Vec<f32> = ramp
                    .iter()
                    .flat_map(|p| [p[0], p[1], p[2]].map(|v| v as f32 / 255.0))
                    .collect();
                let ink = sep.separate(&srgb).map_err(PdfError::Color)?;
                let space = self.icc_objects.expect("profile objects").1;
                (format!("{space} 0 R"), 4, ink)
            }
            None => (
                "/DeviceRGB".to_string(),
                3,
                ramp.iter().flat_map(|p| [p[0], p[1], p[2]]).collect(),
            ),
        };
        let function = sampled(self, channels, colours)?;
        let shading = self.push(
            format!(
                "<< /ShadingType {kind} /ColorSpace {space} /Coords [{coords}] \
                 /Function {function} 0 R /Extend [true true] >>"
            )
            .as_bytes(),
        );
        let name = format!("Sh{}", self.shadings.len() + 1);
        self.shadings.push((name.clone(), shading));
        let into_box = format!(
            "{} 0 0 {} {} {} cm{frame}",
            num(x1 - x0),
            num(y1 - y0),
            num(x0),
            num(y0)
        );
        // The ramp's alpha, when it is not one throughout.
        let mask = if ramp.iter().any(|p| p[3] < 255) {
            let alphas = sampled(self, 1, ramp.iter().map(|p| p[3]).collect())?;
            let grey = self.push(
                format!(
                    "<< /ShadingType {kind} /ColorSpace /DeviceGray /Coords [{coords}] \
                     /Function {alphas} 0 R /Extend [true true] >>"
                )
                .as_bytes(),
            );
            let grey_name = format!("Sh{}", self.shadings.len() + 1);
            self.shadings.push((grey_name.clone(), grey));
            let form = self.push(&[]);
            self.forms
                .push((form, format!("{into_box}\n/{grey_name} sh\n"), true));
            Some((form, "Luminosity"))
        } else {
            None
        };
        let _ = write!(self.content, "q\n{cut}");
        if let Some(gs) = self.gstate_masked(opacity, opacity, blend, mask) {
            let _ = writeln!(self.content, "/{gs} gs");
        }
        let _ = writeln!(self.content, "{into_box}\n/{name} sh\nQ");
        Ok(())
    }

    /// A layer's effects that go under it (or over it) as a picture in the
    /// space the layer sits in, laid down with the layer's blend as the
    /// engine lays each effect down (`effect_pixels`). As fine as the
    /// other pictures drawn for print.
    /// How many times finer than the document's own pixels a picture is
    /// drawn for print: towards 300 dpi, up to four times, in whole steps,
    /// and no finer than the budget of pixels holds over the page.
    fn print_scale(&self) -> f32 {
        let page = (self.doc.meta.width.max(1) as f32) * (self.doc.meta.height.max(1) as f32);
        (300.0 / self.doc.meta.dpi.max(1.0))
            .clamp(1.0, 4.0)
            .min((PRINT_PIXELS_MOST / page).sqrt())
            .floor()
            .max(1.0)
    }

    /// How large a unit of the space `id` sits in is on the page.
    fn parent_scale(&self, id: NodeId) -> f32 {
        let s = chitrakar_render::ancestor_space(&self.doc, id).max_scale();
        if s.is_finite() && s > 0.0 {
            s
        } else {
            1.0
        }
    }

    fn effect_image(&mut self, id: NodeId, over: bool, blend: BlendMode) -> Result<(), PdfError> {
        if self.plain == Some(id) {
            return Ok(());
        }
        // Print's pixels to a page pixel, said per unit of the space the
        // layer sits in: per unit of a group shrunk to a quarter, it was
        // sixteen a page pixel, and the engine stopped.
        let scale = self.print_scale() * self.parent_scale(id);
        // At as fine a scale as the engine can hold the picture at, which
        // it says, and which places it.
        let Some((mut px, scale)) =
            chitrakar_render::effect_pixels_held(&self.doc, id, over, scale)?
        else {
            return Ok(());
        };
        // A shadow meets what is under the layer; what is laid over it, the
        // layer.
        if let Some(at) = self.seen_box(id) {
            if let Some(look) = self.looks() {
                const CELLS: usize = 96;
                let grid = [CELLS as u32; 2];
                let met: Vec<Below> = if !look {
                    vec![self.unseen()?; CELLS * CELLS]
                } else if over {
                    // As it is before its effects are laid on it: looked at
                    // with them, an inner glow met itself, and came out some
                    // forty levels off the page's.
                    let mut bare = self.doc.clone();
                    Self::strip(&mut bare, id)?;
                    let alone = chitrakar_render::Showing::Alone(id);
                    Self::glance(&bare, at, grid, alone)?
                        .into_iter()
                        .map(|(c, a)| match a > 0.1 {
                            true => Below::solid(Self::whole(c, a)),
                            false => Below::solid(c),
                        })
                        .collect()
                } else {
                    self.below(id, at, grid)?
                };
                // Each part of it over that part of what is under it: a shadow
                // half on a card and half off it wants a share for each.
                let space = chitrakar_render::ancestor_space(&self.doc, id);
                let [x0, y0, x1, y1] = at;
                let cell = |v: f32, from: f32, to: f32| {
                    ((v - from) / (to - from) * CELLS as f32).clamp(0.0, CELLS as f32 - 1.0)
                        as usize
                };
                let origin = px.origin;
                self.pixels_met(&mut px.rgba8, px.width as usize, blend, |x, y| {
                    let (x, y) = (
                        origin[0] + (x as f32 + 0.5) / scale,
                        origin[1] + (y as f32 + 0.5) / scale,
                    );
                    let (x, y) = (
                        space.a * x + space.c * y + space.e,
                        space.b * x + space.d * y + space.f,
                    );
                    met[cell(y, y0, y1) * CELLS + cell(x, x0, x1)]
                });
            }
        }
        let name = self.image(px.width, px.height, &px.rgba8)?;
        self.content.push_str("q\n");
        if let Some(gs) = self.gstate(1.0, 1.0, blend) {
            let _ = writeln!(self.content, "/{gs} gs");
        }
        let (w, h) = (px.width as f32 / scale, px.height as f32 / scale);
        let _ = writeln!(
            self.content,
            "{} 0 0 {} {} {} cm\n/{name} Do\nQ",
            num(w),
            num(-h),
            num(px.origin[0]),
            num(px.origin[1] + h)
        );
        Ok(())
    }

    /// Layers side by side, bottom first, each held to the one under it
    /// that it is held to: a run's first layer is drawn as it is, and each
    /// held above it only where that one is (`draw_node_held`). A layer
    /// held to one that draws nothing — hidden, or faded to nothing —
    /// draws nothing, as on the page.
    fn draw_siblings(&mut self, kids: &[NodeId]) -> Result<(), PdfError> {
        let mut base: Option<NodeId> = None;
        let mut held_to: Option<usize> = None;
        for (k, &c) in kids.iter().enumerate() {
            let node = self.doc.node(c)?.clone();
            let held = k > 0 && node.clipped;
            if !held {
                base = Some(c);
                held_to = None;
            }
            if !node.visible || node.opacity <= 0.0 {
                continue;
            }
            if !held {
                self.draw_node(c)?;
                continue;
            }
            let Some(under) = base else { continue };
            let u = self.doc.node(under)?;
            if !u.visible || u.opacity <= 0.0 {
                continue;
            }
            let g = match held_to {
                Some(g) => g,
                None => {
                    let g = self.as_group(under)?;
                    held_to = Some(g);
                    g
                }
            };
            self.draw_node_held(c, Some(g))?;
        }
        Ok(())
    }

    /// A layer drawn into a transparency group of its own, not placed on
    /// the page: what a layer held to it is held by.
    fn as_group(&mut self, id: NodeId) -> Result<usize, PdfError> {
        let outer = std::mem::take(&mut self.content);
        let was = self.plain.replace(id);
        self.apart += 1;
        let drawn = self.draw_node(id);
        self.apart -= 1;
        self.plain = was;
        let inner = std::mem::replace(&mut self.content, outer);
        drawn?;
        let obj = self.push(&[]);
        self.forms.push((obj, inner, false));
        Ok(obj)
    }

    /// Whether a run of layers side by side can all be drawn live, holds
    /// and all: every one that shows is live, and none works on what is
    /// under it.
    fn siblings_live(&self, kids: &[NodeId]) -> Result<bool, PdfError> {
        for (k, &c) in kids.iter().enumerate() {
            let n = self.doc.node(c)?;
            if !n.visible || n.opacity <= 0.0 {
                continue;
            }
            // A hold cuts what is held before its effects are grown, from
            // the cut silhouette, which a picture of them drawn beside the
            // layer is not. (What a layer is held *by* is its alpha before
            // its own effects, which `as_group` draws.)
            if k > 0 && n.clipped && !n.effects.is_empty() {
                return Ok(false);
            }
            if works_on_what_is_under(&self.doc, c) || !self.is_live(c)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// A layer's mask as a soft mask: a luminosity group drawing what the
    /// mask lets through as grey — the engine's own reading of it
    /// (`mask_pixels`, the picture the SVG carries too), one pixel to a
    /// unit of the space the layer sits in. `t` is the layer's own
    /// transform, which is in force where the mask is set, and which the
    /// group undoes, since a mask is authored in the space around the
    /// layer rather than in the layer's. Outside the picture it is black,
    /// and lets nothing through; a mask the engine can make no picture of
    /// is black everywhere, which is what it shows.
    fn soft_mask(&mut self, id: NodeId, t: Transform, fade: f32) -> Result<usize, PdfError> {
        let mut content = String::new();
        // As fine as the pictures placed for print (`place_rendered`).
        let over = self.print_scale() * self.parent_scale(id);
        if let (Some(m), Some(back)) = (
            chitrakar_render::mask_pixels_at(&self.doc, id, over)?,
            chitrakar_render::invert(t),
        ) {
            let mut grey: Vec<u8> = m.rgba8.chunks(4).map(|p| p[3]).collect();
            // What it lets through as it comes to what is under it, the
            // layer's own fade being written beside it.
            if let Some(meets) = &self.meets {
                let fade = fade * meets.solid;
                let whole = meets.share(fade).max(1e-3);
                let as_met: Vec<u8> = (0..=255u8)
                    .map(|v| {
                        let v = meets.share(f32::from(v) / 255.0 * fade) / whole;
                        (v.min(1.0) * 255.0).round() as u8
                    })
                    .collect();
                grey.iter_mut().for_each(|v| *v = as_met[*v as usize]);
            }
            let img = self.push(&stream_object(
                &format!(
                    "<< /Type /XObject /Subtype /Image /Width {} /Height {} \
                     /ColorSpace /DeviceGray /BitsPerComponent 8 /Interpolate true /Filter /FlateDecode",
                    m.width, m.height
                ),
                &deflate(&grey)?,
            ));
            let name = format!("Mk{}", self.xobjects.len() + 1);
            self.xobjects.push((name.clone(), img));
            let [x, y] = m.origin;
            let _ = write!(
                content,
                "{} {} {} {} {} {} cm\n{} 0 0 {} {} {} cm\n/{name} Do\n",
                num(back.a),
                num(back.b),
                num(back.c),
                num(back.d),
                num(back.e),
                num(back.f),
                num(m.width as f32 / over),
                num(-(m.height as f32) / over),
                num(x),
                num(y + m.height as f32 / over)
            );
        }
        let obj = self.push(&[]);
        self.forms.push((obj, content, true));
        Ok(obj)
    }

    /// The resource name of the font a face is embedded as, noting the
    /// text its glyphs stand for. A face is written once however many
    /// blocks set type in it.
    fn font_resource(
        &mut self,
        face: chitrakar_render::text::FaceFile,
        glyphs: &[chitrakar_render::text::PlacedGlyph],
    ) -> String {
        let at = match self.fonts.iter().position(|f| f.face.name == face.name) {
            Some(at) => at,
            None => {
                let chars = face.glyph_chars();
                self.fonts.push(FontUse {
                    resource: format!("F{}", self.fonts.len() + 1),
                    face,
                    unicode: BTreeMap::new(),
                    chars,
                });
                self.fonts.len() - 1
            }
        };
        for g in glyphs {
            // Every glyph used is noted, so the subset keeps it; only
            // those standing for text get a ToUnicode entry.
            self.fonts[at]
                .unicode
                .entry(g.id)
                .and_modify(|t| {
                    if t.is_empty() {
                        *t = g.text.clone();
                    }
                })
                .or_insert_with(|| g.text.clone());
        }
        self.fonts[at].resource.clone()
    }

    /// What the ToUnicode map gives each glyph of a face: the character
    /// the face's own map reaches it by, and for a glyph it does not
    /// reach (a ligature, a conjunct) the text it was first drawn for.
    /// Taken from its first cluster, an "e" drawn under an accent stood
    /// for "é" everywhere, and "naive" copied out as "naivé".
    fn glyph_text(&self, font: &str, glyph: u16) -> String {
        let Some(f) = self.fonts.iter().find(|f| f.resource == font) else {
            return String::new();
        };
        // The face's box for what it lacks stands for no one letter: it
        // took the first it stood in for, and "写真" copied out as "写写".
        // Each cluster drawn with it is marked with its own text instead.
        if glyph == 0 {
            return String::new();
        }
        let drawn = f.unicode.get(&glyph).filter(|t| !t.is_empty());
        match f.chars.get(&glyph) {
            // "office" copied out as "oﬃce" by the ligature's own form.
            Some(&c) if chitrakar_render::text::is_presentation_form(c) => {
                drawn.map(|t| as_drawn(t)).unwrap_or_else(|| c.to_string())
            }
            Some(c) => c.to_string(),
            None => drawn.cloned().unwrap_or_default(),
        }
    }

    /// Write a face out: the file itself, its descriptor, the CID font
    /// addressed by glyph id, the ToUnicode map, and the Type0 font the
    /// content names. Returns the Type0 object.
    fn write_font(&mut self, at: usize) -> Result<usize, PdfError> {
        let (name, bytes, ascent, descent, count, unicode) = {
            let f = &self.fonts[at];
            let per_mille = 1000.0 / f.face.units_per_em;
            (
                f.face
                    .name
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric())
                    .collect::<String>(),
                f.face.bytes,
                f.face.ascent * per_mille,
                f.face.descent * per_mille,
                f.face.glyph_count,
                f.unicode.clone(),
            )
        };
        let name = if name.is_empty() {
            "Face".to_string()
        } else {
            name
        };
        // Only the glyphs used travel, when the file is one that can be
        // cut down; ids stay put, so the identity map still holds.
        let used: std::collections::BTreeSet<u16> = unicode.keys().copied().collect();
        // Of a collection, the face drawn from it (its first) and no more.
        let subset =
            crate::subset::subset_ttf(bytes, &used).or_else(|| crate::subset::first_face(bytes));
        let bytes = subset.as_deref().unwrap_or(bytes);
        // An OpenType face whose outlines are CFF (an .otf) goes in as
        // what it is: put where a TrueType face goes, readers said the
        // font did not match its file, and some refuse it.
        let cff = bytes.starts_with(b"OTTO");
        let file = self.push(&stream_object(
            &if cff {
                "<< /Subtype /OpenType /Filter /FlateDecode".to_string()
            } else {
                format!("<< /Length1 {} /Filter /FlateDecode", bytes.len())
            },
            &deflate(bytes)?,
        ));
        let (file_key, cid_kind, gid_map) = if cff {
            ("FontFile3", "CIDFontType0", "")
        } else {
            ("FontFile2", "CIDFontType2", " /CIDToGIDMap /Identity")
        };
        let descriptor = self.push(
            format!(
                "<< /Type /FontDescriptor /FontName /{name} /Flags 4 \
                 /FontBBox [-1000 {} 2000 {}] /ItalicAngle 0 /Ascent {} /Descent {} \
                 /CapHeight {} /StemV 80 /{file_key} {file} 0 R >>",
                num(descent),
                num(ascent),
                num(ascent),
                num(descent),
                num(ascent * 0.7)
            )
            .as_bytes(),
        );
        // The used glyphs' advances, so a reader lays the text out as set
        // even where it reflows it.
        let mut widths = String::new();
        for &g in unicode.keys() {
            if (g as usize) < count {
                let w = declared_width(self.fonts[at].face.advance(g));
                let _ = write!(widths, "{g} [{}] ", num(w));
            }
        }
        let cid = self.push(
            format!(
                "<< /Type /Font /Subtype /{cid_kind} /BaseFont /{name} \
                 /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> \
                 /FontDescriptor {descriptor} 0 R /DW 1000 /W [{}]{gid_map} >>",
                widths.trim_end()
            )
            .as_bytes(),
        );
        let mut cmap = String::from(
            "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n\
             /CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n\
             /CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n\
             1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n",
        );
        let resource = self.fonts[at].resource.clone();
        let mapped: Vec<(u16, String)> = unicode
            .keys()
            .map(|g| (*g, self.glyph_text(&resource, *g)))
            .filter(|(_, t)| !t.is_empty())
            .collect();
        for chunk in mapped.chunks(100) {
            let _ = writeln!(cmap, "{} beginbfchar", chunk.len());
            for (gid, text) in chunk {
                let utf16: String = text.encode_utf16().map(|u| format!("{u:04X}")).collect();
                let _ = writeln!(cmap, "<{gid:04X}> <{utf16}>");
            }
            cmap.push_str("endbfchar\n");
        }
        cmap.push_str("endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n");
        let to_unicode = self.push(&stream_object("<<", cmap.as_bytes()));
        Ok(self.push(
            format!(
                "<< /Type /Font /Subtype /Type0 /BaseFont /{name} /Encoding /Identity-H \
                 /DescendantFonts [{cid} 0 R] /ToUnicode {to_unicode} 0 R >>"
            )
            .as_bytes(),
        ))
    }

    /// Fill in the reserved objects and write the file out.
    fn finish(mut self) -> Result<Vec<u8>, PdfError> {
        let mut font_objects = Vec::new();
        for at in 0..self.fonts.len() {
            font_objects.push((self.fonts[at].resource.clone(), self.write_font(at)?));
        }
        let pt = 72.0 / self.doc.meta.dpi.max(1.0);

        let mut resources = String::new();
        if !self.xobjects.is_empty() {
            resources.push_str(" /XObject <<");
            for (name, obj) in &self.xobjects {
                let _ = write!(resources, " /{name} {obj} 0 R");
            }
            resources.push_str(" >>");
        }
        if !self.shadings.is_empty() {
            resources.push_str(" /Shading <<");
            for (name, obj) in &self.shadings {
                let _ = write!(resources, " /{name} {obj} 0 R");
            }
            resources.push_str(" >>");
        }
        if !self.gstates.is_empty() {
            resources.push_str(" /ExtGState <<");
            for (name, obj) in &self.gstates {
                let _ = write!(resources, " /{name} {obj} 0 R");
            }
            resources.push_str(" >>");
        }
        if let Some((_, space)) = self.icc_objects {
            let _ = write!(resources, " /ColorSpace << /CS0 {space} 0 R >>");
        }
        if !font_objects.is_empty() {
            resources.push_str(" /Font <<");
            for (name, obj) in &font_objects {
                let _ = write!(resources, " /{name} {obj} 0 R");
            }
            resources.push_str(" >>");
        }
        // Said once and pointed at: written out in every group, a page of
        // three thousand masked layers was gigabytes of nothing but the
        // names of them all, and stopped the engine.
        let resources = self.push(format!("<<{resources} >>").as_bytes());
        // Each transparency group: what it draws, in the space it is laid
        // down in, sharing the page's resources. Isolated — what is inside
        // meets only what is inside, then the whole meets the page — and
        // blended in the page's own colour: ink in ink. Its box is the
        // largest a reader should need, since what a group draws is cut
        // by the page in any case; it only has to hold everything.
        let space = if self.separate.is_some() {
            "/DeviceCMYK"
        } else {
            "/DeviceRGB"
        };
        for (obj, inner, luminosity) in std::mem::take(&mut self.forms) {
            let group = if luminosity {
                "/S /Transparency /CS /DeviceGray".to_string()
            } else {
                format!("/S /Transparency /I true /CS {space}")
            };
            self.objects[obj - 1] = stream_object(
                &format!(
                    "<< /Type /XObject /Subtype /Form /BBox [-100000 -100000 100000 100000] \
                     /Group << {group} >> /Resources {resources} 0 R /Filter /FlateDecode"
                ),
                &deflate(inner.as_bytes())?,
            );
        }
        // Each page: its content in points with y downwards from its own
        // top-left corner, and a box the size of what it shows. A page
        // showing the whole document sits at the document's origin; one
        // showing a frame is the same content seen through the frame's
        // view, so the frame stands upright with its corner at the page's.
        // In ink, the page itself blends in ink: what a transparency group
        // brings down meets the page in the press profile, as it does in
        // the engine's proof. Left to the reader, ghostscript blended in
        // its screen's RGB, taking the ink there by a route of its own.
        let blends = match (&self.separate, self.icc_objects) {
            (Some(_), Some((_, icc))) => format!(" /Group << /S /Transparency /CS {icc} 0 R >>"),
            (Some(_), None) => " /Group << /S /Transparency /CS /DeviceCMYK >>".to_string(),
            (None, _) => String::new(),
        };
        let mut kids = String::new();
        let pages = std::mem::take(&mut self.pages);
        // Past the trim: the bleed, and room for the marks past that.
        let bleed = self.marks.bleed() * pt;
        let margin = bleed + if self.marks.crop_marks { SLUG } else { 0.0 };
        let registration = if self.separate.is_some() {
            "1 1 1 1 K"
        } else {
            "0 G"
        };
        for (body, view, size) in &pages {
            let (trim_w, trim_h) = (size[0] * pt, size[1] * pt);
            let (page_w, page_h) = (trim_w + 2.0 * margin, trim_h + 2.0 * margin);
            let to_points = Transform {
                a: pt,
                d: -pt,
                e: margin,
                f: page_h - margin,
                ..Default::default()
            }
            .compose(*view);
            // A crop mark at each corner, two short lines on the lines of
            // the trim, starting past the bleed so none of them prints on
            // the sheet that is kept — in registration, every ink, so it
            // shows on every plate.
            let mut marks = String::new();
            if self.marks.crop_marks {
                let _ = writeln!(marks, "q\n0.25 w\n{registration}");
                let (x0, y0, x1, y1) = (margin, margin, margin + trim_w, margin + trim_h);
                let (off, far) = (bleed + MARK_OFF, bleed + MARK_OFF + MARK_LENGTH);
                for (x, sx) in [(x0, -1.0), (x1, 1.0)] {
                    for (y, sy) in [(y0, -1.0), (y1, 1.0)] {
                        let _ = writeln!(
                            marks,
                            "{} {} m {} {} l S\n{} {} m {} {} l S",
                            num(x + sx * off),
                            num(y),
                            num(x + sx * far),
                            num(y),
                            num(x),
                            num(y + sy * off),
                            num(x),
                            num(y + sy * far)
                        );
                    }
                }
                marks.push_str("Q\n");
            }
            // Cut to the bleed: what runs further than the press is to
            // print would show in the slug, among the marks.
            let cut = if margin > 0.0 {
                format!(
                    "{} {} {} {} re W n\n",
                    num(margin - bleed),
                    num(margin - bleed),
                    num(trim_w + 2.0 * bleed),
                    num(trim_h + 2.0 * bleed)
                )
            } else {
                String::new()
            };
            let content = format!(
                "q\n{cut}{} {} {} {} {} {} cm\n{body}Q\n{marks}",
                num(to_points.a),
                num(to_points.b),
                num(to_points.c),
                num(to_points.d),
                num(to_points.e),
                num(to_points.f)
            );
            // Where the sheet is cut, and how far the artwork runs past
            // it, said for whatever lays the page out for the press. A
            // page with neither is its own trim, as it always was.
            let boxes = if margin > 0.0 {
                format!(
                    " /TrimBox [{:.3} {:.3} {:.3} {:.3}] /BleedBox [{:.3} {:.3} {:.3} {:.3}]",
                    margin,
                    margin,
                    margin + trim_w,
                    margin + trim_h,
                    margin - bleed,
                    margin - bleed,
                    margin + trim_w + bleed,
                    margin + trim_h + bleed
                )
            } else {
                String::new()
            };
            // Compressed: the content is text, and a bold no face supplies
            // is drawn as its outlines, which fill a page's worth of it.
            let stream = self.push(&stream_object(
                "<< /Filter /FlateDecode",
                &deflate(content.as_bytes())?,
            ));
            let page = self.push(
                format!(
                    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {page_w:.3} {page_h:.3}]{boxes} \
                     /Resources {resources} 0 R{blends} /Contents {stream} 0 R >>"
                )
                .as_bytes(),
            );
            let _ = write!(kids, "{}{page} 0 R", if kids.is_empty() { "" } else { " " });
        }
        self.objects[1] =
            format!("<< /Type /Pages /Kids [{kids}] /Count {} >>", pages.len()).into_bytes();
        // In ink, the profile is the page's output intent as well as its
        // colour space, which is what tells a RIP the ink is meant for it.
        let intent = match self.icc_objects {
            Some((profile, _)) => format!(
                " /OutputIntents [<< /Type /OutputIntent /S /GTS_PDFX \
                 /OutputConditionIdentifier (Custom) /Info (Document press profile) \
                 /DestOutputProfile {profile} 0 R >>]"
            ),
            None => String::new(),
        };
        self.objects[0] = format!("<< /Type /Catalog /Pages 2 0 R{intent} >>").into_bytes();

        let mut out: Vec<u8> = Vec::new();
        out.extend_from_slice(b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n");
        let mut offsets = Vec::with_capacity(self.objects.len());
        for (i, body) in self.objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            out.extend_from_slice(body);
            out.extend_from_slice(b"\nendobj\n");
        }
        let xref_at = out.len();
        let count = offsets.len() + 1;
        out.extend_from_slice(format!("xref\n0 {count}\n0000000000 65535 f \n").as_bytes());
        for off in &offsets {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!("trailer\n<< /Size {count} /Root 1 0 R >>\nstartxref\n{xref_at}\n%%EOF\n")
                .as_bytes(),
        );
        Ok(out)
    }
}

/// A number as PDF wants it: no exponent, no more digits than the page
/// can show.
/// The outlines of what a line carries at its ends, as path operators in
/// the shape's own space, ready to be filled.
///
/// The engine states these as pieces of the stroke's own region, so this
/// asks it rather than working them out again: a head drawn on a page a
/// hair from where the engine draws it is exactly the kind of drift a
/// second copy of the arithmetic invites.
fn marker_outlines(shape: &VectorShape, stroke: &chitrakar_doc::Stroke) -> Vec<String> {
    if stroke.start_marker == chitrakar_doc::Marker::None
        && stroke.end_marker == chitrakar_doc::Marker::None
    {
        return Vec::new();
    }
    let bare = chitrakar_doc::Stroke {
        start_marker: chitrakar_doc::Marker::None,
        end_marker: chitrakar_doc::Marker::None,
        miter: None,
        gradient: None,
        ..stroke.clone()
    };
    // Whatever the markers add to the line's own region is the markers.
    let plain = chitrakar_render::stroke_pieces(shape, &bare).len();
    chitrakar_render::stroke_pieces(shape, stroke)
        .into_iter()
        .skip(plain)
        .filter_map(|piece| match piece {
            chitrakar_render::StrokePiece::Corner(pts, n) => {
                let mut out = format!("{} {} m\n", num(pts[0][0]), num(pts[0][1]));
                for p in &pts[1..n] {
                    let _ = writeln!(out, "{} {} l", num(p[0]), num(p[1]));
                }
                out.push_str("h\n");
                Some(out)
            }
            // A disc as four bezier quarters, the same way an ellipse is
            // written out on a page.
            chitrakar_render::StrokePiece::Disc { at, r } => {
                let k = r * 0.5522847;
                let (x, y) = (at[0], at[1]);
                let mut out = format!("{} {} m\n", num(x + r), num(y));
                for [c1x, c1y, c2x, c2y, ex, ey] in [
                    [x + r, y + k, x + k, y + r, x, y + r],
                    [x - k, y + r, x - r, y + k, x - r, y],
                    [x - r, y - k, x - k, y - r, x, y - r],
                    [x + k, y - r, x + r, y - k, x + r, y],
                ] {
                    let _ = writeln!(
                        out,
                        "{} {} {} {} {} {} c",
                        num(c1x),
                        num(c1y),
                        num(c2x),
                        num(c2y),
                        num(ex),
                        num(ey)
                    );
                }
                out.push_str("h\n");
                Some(out)
            }
            chitrakar_render::StrokePiece::Band { .. } => None,
        })
        .collect()
}

/// A cubic cut where it turns back across `n`: the pieces each run one
/// way along `n` from start to end, with no turning point strictly
/// inside.
fn one_way_across(c: [[f32; 2]; 4], n: [f32; 2]) -> Vec<[[f32; 2]; 4]> {
    let along: Vec<f32> = c.iter().map(|p| p[0] * n[0] + p[1] * n[1]).collect();
    // Where the derivative along `n` is zero: a quadratic in t.
    let (e0, e1, e2) = (
        along[1] - along[0],
        along[2] - along[1],
        along[3] - along[2],
    );
    let (qa, qb, qc) = (e0 - 2.0 * e1 + e2, 2.0 * (e1 - e0), e0);
    let mut ts: Vec<f32> = if qa.abs() < 1e-9 {
        if qb.abs() < 1e-9 {
            vec![]
        } else {
            vec![-qc / qb]
        }
    } else {
        let disc = qb * qb - 4.0 * qa * qc;
        if disc < 0.0 {
            vec![]
        } else {
            let r = disc.sqrt();
            vec![(-qb - r) / (2.0 * qa), (-qb + r) / (2.0 * qa)]
        }
    };
    ts.retain(|t| *t > 1e-4 && *t < 1.0 - 1e-4);
    ts.sort_by(f32::total_cmp);
    let mut out = Vec::new();
    let (mut rest, mut from) = (c, 0.0f32);
    for t in ts {
        // De Casteljau at the turning point, measured along what is left.
        let local = (t - from) / (1.0 - from);
        let lerp =
            |a: [f32; 2], b: [f32; 2]| [a[0] + (b[0] - a[0]) * local, a[1] + (b[1] - a[1]) * local];
        let [p0, p1, p2, p3] = rest;
        let (a, b, cc) = (lerp(p0, p1), lerp(p1, p2), lerp(p2, p3));
        let (ab, bc) = (lerp(a, b), lerp(b, cc));
        let mid = lerp(ab, bc);
        out.push([p0, a, ab, mid]);
        rest = [mid, bc, cc, p3];
        from = t;
    }
    out.push(rest);
    out
}

fn num(v: f32) -> String {
    if v == 0.0 {
        return "0".to_string(); // and not "-0"
    }
    // Four places, and more under one so a small number keeps its
    // figures: a layer scaled by 0.001477 and turned ten degrees was
    // written 0.0015 0.0003, and came out of the PDF 4% larger and
    // turned eleven.
    let places = if v.abs() >= 1.0 {
        4
    } else {
        (4 + (-v.abs().log10()).ceil() as usize).min(12)
    };
    let s = format!("{v:.places$}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() || s == "-" {
        "0".to_string()
    } else {
        s.to_string()
    }
}

/// The path-construction operators for a shape, ending in a newline, in
/// the shape's own coordinates.
/// Outlines as path operators, each closed: filled under the nonzero
/// rule, they are the region they were made to cover (`strokes`).
/// A dash pattern in numbers a PDF holds: one of an odd count said twice
/// over, which is the same dashes, as poppler takes a start past the first
/// round of an odd one for a gap.
fn dashes(dash: &[f32]) -> Vec<String> {
    let twice = if dash.len() % 2 == 1 { 2 } else { 1 };
    let said: Vec<String> = dash.iter().map(|d| num(*d)).collect();
    (0..twice).flat_map(|_| said.clone()).collect()
}

/// What puts a transform in force.
fn cm(t: Transform) -> String {
    let [a, b, c, d] = [t.a, t.b, t.c, t.d].map(num);
    format!("{a} {b} {c} {d} {} {} cm", num(t.e), num(t.f))
}

/// A mask that is a shape with a hard edge, where it stands and whether it is
/// all but the shape: a clip, and no picture.
pub(crate) fn hard_edged(mask: &chitrakar_doc::Mask) -> Option<(&VectorShape, Transform, bool)> {
    match &mask.kind {
        chitrakar_doc::MaskKind::Vector { shape, transform }
            if mask.feather <= 0.0 && chitrakar_render::invert(*transform).is_some() =>
        {
            // (Of no curve or corner, it lets nothing through.)
            let some = path_ops(shape).lines().count() > 1 || path_ops(shape).contains("re");
            some.then_some((shape, *transform, mask.invert))
        }
        _ => None,
    }
}

fn outline_ops(outlines: &[crate::strokes::Outline]) -> String {
    let mut path = String::new();
    for o in outlines {
        let _ = writeln!(path, "{} {} m", num(o.start[0]), num(o.start[1]));
        for p in &o.pieces {
            let _ = match p {
                crate::strokes::Piece::Line(e) => writeln!(path, "{} {} l", num(e[0]), num(e[1])),
                crate::strokes::Piece::Cubic(c1, c2, e) => writeln!(
                    path,
                    "{} {} {} {} {} {} c",
                    num(c1[0]),
                    num(c1[1]),
                    num(c2[0]),
                    num(c2[1]),
                    num(e[0]),
                    num(e[1])
                ),
            };
        }
        path.push_str("h\n");
    }
    path
}

pub(crate) fn path_ops(shape: &VectorShape) -> String {
    if let Some(path) = shape.as_path() {
        return path_ops(&path);
    }
    let mut d = String::new();
    let p = |d: &mut String, op: &str, pts: &[[f32; 2]]| {
        for q in pts {
            let _ = write!(d, "{} {} ", num(q[0]), num(q[1]));
        }
        let _ = writeln!(d, "{op}");
    };
    match shape {
        VectorShape::Rect {
            width,
            height,
            radius,
        } => {
            let r = radius
                .max(0.0)
                .min((width / 2.0).min(height / 2.0).max(0.0));
            if r <= 0.0 {
                let _ = writeln!(d, "0 0 {} {} re", num(*width), num(*height));
            } else {
                let (w, h, k) = (*width, *height, KAPPA * r);
                p(&mut d, "m", &[[r, 0.0]]);
                p(&mut d, "l", &[[w - r, 0.0]]);
                p(&mut d, "c", &[[w - r + k, 0.0], [w, r - k], [w, r]]);
                p(&mut d, "l", &[[w, h - r]]);
                p(&mut d, "c", &[[w, h - r + k], [w - r + k, h], [w - r, h]]);
                p(&mut d, "l", &[[r, h]]);
                p(&mut d, "c", &[[r - k, h], [0.0, h - r + k], [0.0, h - r]]);
                p(&mut d, "l", &[[0.0, r]]);
                p(&mut d, "c", &[[0.0, r - k], [r - k, 0.0], [r, 0.0]]);
                d.push_str("h\n");
            }
        }
        VectorShape::Ellipse { rx, ry } => {
            let (cx, cy, kx, ky) = (*rx, *ry, KAPPA * rx, KAPPA * ry);
            p(&mut d, "m", &[[cx + rx, cy]]);
            p(
                &mut d,
                "c",
                &[[cx + rx, cy + ky], [cx + kx, cy + ry], [cx, cy + ry]],
            );
            p(
                &mut d,
                "c",
                &[[cx - kx, cy + ry], [cx - rx, cy + ky], [cx - rx, cy]],
            );
            p(
                &mut d,
                "c",
                &[[cx - rx, cy - ky], [cx - kx, cy - ry], [cx, cy - ry]],
            );
            p(
                &mut d,
                "c",
                &[[cx + kx, cy - ry], [cx + rx, cy - ky], [cx + rx, cy]],
            );
            d.push_str("h\n");
        }
        VectorShape::Polygon { .. } => unreachable!("written as its path above"),
        VectorShape::Path {
            points,
            closed,
            smooth,
            handles,
            subpaths,
        } => {
            let n = points.len();
            if n == 0 {
                return d;
            }
            let curved =
                handles.len() == n && handles.iter().any(|h| h.iter().any(|v| v.abs() > 1e-6));
            let segments = if *closed { n } else { n.saturating_sub(1) };
            p(&mut d, "m", &[points[0]]);
            if curved && n >= 2 {
                for i in 0..segments {
                    let j = (i + 1) % n;
                    let (a, b) = (points[i], points[j]);
                    p(
                        &mut d,
                        "c",
                        &[
                            [a[0] + handles[i][2], a[1] + handles[i][3]],
                            [b[0] + handles[j][0], b[1] + handles[j][1]],
                            b,
                        ],
                    );
                }
            } else if *smooth && n >= 3 {
                // The renderer's Catmull-Rom spline, as the cubic beziers
                // it is exactly equal to: each handle a sixth of the chord
                // between the anchor's neighbours.
                let get = |i: isize| -> [f32; 2] {
                    if *closed {
                        points[i.rem_euclid(n as isize) as usize]
                    } else {
                        points[i.clamp(0, n as isize - 1) as usize]
                    }
                };
                for i in 0..segments as isize {
                    let (p0, p1, p2, p3) = (get(i - 1), get(i), get(i + 1), get(i + 2));
                    p(
                        &mut d,
                        "c",
                        &[
                            [p1[0] + (p2[0] - p0[0]) / 6.0, p1[1] + (p2[1] - p0[1]) / 6.0],
                            [p2[0] - (p3[0] - p1[0]) / 6.0, p2[1] - (p3[1] - p1[1]) / 6.0],
                            p2,
                        ],
                    );
                }
            } else {
                for q in &points[1..] {
                    p(&mut d, "l", &[*q]);
                }
            }
            if *closed {
                d.push_str("h\n");
            }
            for ring in subpaths {
                let (points, handles, n) = (&ring.points, &ring.handles, ring.points.len());
                if n == 0 {
                    continue;
                }
                p(&mut d, "m", &[points[0]]);
                if ring.curved() {
                    for i in 0..n {
                        let j = (i + 1) % n;
                        let (a, b) = (points[i], points[j]);
                        let bend = [
                            [a[0] + handles[i][2], a[1] + handles[i][3]],
                            [b[0] + handles[j][0], b[1] + handles[j][1]],
                            b,
                        ];
                        p(&mut d, "c", &bend);
                    }
                } else {
                    for q in &points[1..] {
                        p(&mut d, "l", &[*q]);
                    }
                }
                d.push_str("h\n");
            }
        }
    }
    d
}

/// The blend a layer drawn as pixels lands with: its own, or — for a
/// copy with none of its own — the blend of what it copies, which the
/// engine brings the copy down by where it stands (`copies_a_blend`).
/// Rendered by itself, the copy's picture has nothing under it for that
/// blend to meet, so it is the landing that has to carry it: a copy of
/// a blended picture in perspective, which goes as pixels, came down
/// Normal.
fn landing_blend(doc: &Document, id: NodeId, node: &chitrakar_doc::Node) -> BlendMode {
    // (One with effects of its own is drawn apart for them, and laid plainly.)
    if node.blend == BlendMode::Normal
        && node.effects.is_empty()
        && chitrakar_render::copies_a_blend(doc, id)
    {
        if let NodeKind::Instance { of, .. } = &node.kind {
            if let Ok(original) = doc.node(*of) {
                return original.blend;
            }
        }
    }
    node.blend
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::read::ZlibDecoder;
    use std::io::Read;

    /// A faded layer with a blend, and a half-clear one in an outline of its
    /// own, come to the page's colour where a reader mixes them as shown:
    /// half a Multiply black over white is 188, and was 127.
    #[test]
    fn a_fade_of_a_blend_and_over_an_outline_is_the_pages() {
        let rgb = |r, g, b, a| AuthoredColor::Srgb { r, g, b, a };
        let shape = |color| {
            let rect = VectorShape::Rect {
                width: 60.0,
                height: 60.0,
                radius: 0.0,
            };
            let mut node = chitrakar_doc::Node::vector("s", rect);
            if let NodeKind::Vector { fill, .. } = &mut node.kind {
                *fill = Some(color);
            }
            node
        };
        let shares = |ground: AuthoredColor, top: chitrakar_doc::Node| {
            let mut doc = Document::new(60, 60, chitrakar_color::ColorMode::Rgb);
            for (index, node) in [shape(ground), top].into_iter().enumerate() {
                let parent = doc.root();
                doc.apply(Command::AddNode {
                    parent,
                    index,
                    node: Box::new(node),
                })
                .unwrap();
            }
            let pdf = export_pdf_document(&doc).unwrap();
            let text = String::from_utf8_lossy(&pdf).to_string();
            text.split("/ca ")
                .skip(1)
                .filter_map(|s| s.split(' ').next()?.parse::<f32>().ok())
                .filter(|a| *a < 1.0)
                .collect::<Vec<_>>()
        };
        let white = rgb(1.0, 1.0, 1.0, 1.0);
        for (own, blend, under, opacity) in [
            (
                rgb(0.0, 0.0, 0.0, 1.0),
                BlendMode::Multiply,
                white.clone(),
                0.5,
            ),
            (
                rgb(0.0, 0.0, 0.0, 1.0),
                BlendMode::Multiply,
                rgb(0.5, 0.5, 0.5, 1.0),
                0.5,
            ),
            (
                rgb(1.0, 1.0, 1.0, 1.0),
                BlendMode::Screen,
                rgb(0.3, 0.3, 0.3, 1.0),
                0.4,
            ),
        ] {
            let mut top = shape(own.clone());
            (top.blend, top.opacity) = (blend, opacity);
            let said = shares(under.clone(), top);
            let [s] = said[..] else { panic!("{said:?}") };
            let shown = |c: &AuthoredColor| {
                let c = chitrakar_color::to_working(c);
                [c.r, c.g, c.b].map(chitrakar_color::linear_to_srgb)
            };
            let (own, under) = (shown(&own), shown(&under));
            let whole = chitrakar_render::blended(own, under, blend);
            let page = Below::solid(under).with(whole, opacity);
            let file = under[0] + (whole[0] - under[0]) * s;
            assert!(
                (file - page[0]).abs() < 0.01,
                "{blend:?}: {file} for {page:?}"
            );
        }
        let mut top = shape(rgb(0.1, 0.3, 0.8, 0.4));
        top.effects = vec![chitrakar_doc::Effect::Outline {
            width: 6.0,
            color: rgb(1.0, 0.0, 0.0, 1.0),
            opacity: 1.0,
        }];
        let said = shares(white, top);
        // (Over its red: the share that leaves red and blue the least off.
        // Over the white under it, it was a third.)
        assert!(said.iter().any(|s| (s - 0.43).abs() < 0.02), "{said:?}");
    }

    /// A half-clear black in a file in ink prints as dark as the page's: a
    /// reader mixes the inks, and by the share for a screen's colours a
    /// shadow was thirty levels too dark.
    #[test]
    fn a_share_of_ink_prints_as_dark_as_the_page() {
        let Some(icc) = std::env::var_os("CHITRAKAR_TEST_CMYK_ICC") else {
            return;
        };
        let press = Press::of(Some(&std::fs::read(icc).unwrap()))
            .unwrap()
            .unwrap();
        for ink in [None, Some([0.0, 0.0, 0.0, 1.0])] {
            for below in [Below::PAPER, Below::solid([1.0; 3])] {
                let own = [0.0; 3];
                let meets = Meets::of([(own, below)], 1.0, Some(press.clone()), ink);
                let whole = ink.unwrap_or_else(|| press.ink(own));
                let paper = press.ink([1.0; 3]);
                for a in [0.15, 0.3, 0.5, 0.6, 0.8] {
                    let s = meets.share(a);
                    let mixed = [0, 1, 2, 3].map(|k| paper[k] + (whole[k] - paper[k]) * s);
                    let (file, page) = (press.printed(mixed), below.with(own, a));
                    let page = press.printed(press.ink(page));
                    for k in 0..3 {
                        let off = (file[k] - page[k]).abs() * 255.0;
                        assert!(off < 8.0, "{file:?} for {page:?} at {a}, {ink:?}");
                    }
                }
            }
        }
    }

    /// A blend in an upright frame reaches the page, however the frame is
    /// faded or masked, and one in a turned frame does not — in every
    /// reader: the first goes as a picture of the page under it where a
    /// fade or a mask would have to mix it back, the second in a group.
    #[test]
    fn a_blend_in_a_frame_meets_what_the_page_has_it_meet() {
        let made = |turned: bool, fade: f32| {
            let mut doc = Document::new(120, 80, chitrakar_color::ColorMode::Rgb);
            let rect = |w: f32, h: f32| VectorShape::Rect {
                width: w,
                height: h,
                radius: 0.0,
            };
            add(
                &mut doc,
                shape("ground", rect(120.0, 80.0), Some(RED)),
                [0.0, 0.0],
            );
            let mut frame = shape("frame", rect(1.0, 1.0), None);
            frame.kind = NodeKind::Artboard {
                width: 80.0,
                height: 55.0,
                background: None,
                export_scale: 1.0,
            };
            frame.opacity = fade;
            add(&mut doc, frame, [20.0, 12.0]);
            let root = doc.root();
            let frame = doc.children_of(root).unwrap()[1];
            if turned {
                let (s, c) = 0.02f32.sin_cos();
                doc.apply(Command::SetTransform {
                    id: frame,
                    transform: Transform {
                        a: c,
                        b: s,
                        c: -s,
                        d: c,
                        e: 20.0,
                        f: 12.0,
                    },
                })
                .unwrap();
            }
            let mut dark = shape("dark", rect(40.0, 30.0), Some(RED));
            dark.blend = BlendMode::Multiply;
            doc.apply(Command::AddNode {
                parent: frame,
                index: 0,
                node: Box::new(dark),
            })
            .unwrap();
            let pdf = export_pdf_document(&doc).unwrap();
            let text = String::from_utf8_lossy(&pdf).to_string();
            (
                text.contains("/BM /Multiply"),
                text.contains("/S /Transparency /I true"),
                text.contains("/Subtype /Image"),
            )
        };
        assert_eq!(made(false, 1.0), (true, false, false), "straight on");
        assert_eq!(made(false, 0.9), (false, false, true), "faded: a picture");
        assert_eq!(made(true, 1.0), (true, true, false), "turned: apart");
    }

    /// A border inside as thick as the shape covers it all, as the
    /// engine draws it: the edge stroked twice as wide, cut to itself.
    #[test]
    fn an_inside_border_as_wide_as_the_shape_is_drawn() {
        let mut doc = Document::new(200, 80, chitrakar_color::ColorMode::Rgb);
        let mut bar = shape(
            "bar",
            VectorShape::Rect {
                width: 100.0,
                height: 20.0,
                radius: 0.0,
            },
            None,
        );
        if let NodeKind::Vector { stroke, .. } = &mut bar.kind {
            *stroke = Some(chitrakar_doc::Stroke {
                color: RED,
                width: 30.0,
                widths: Vec::new(),
                dash: Vec::new(),
                dash_offset: 0.0,
                cap: Default::default(),
                join: Default::default(),
                start_marker: Default::default(),
                end_marker: Default::default(),
                miter: None,
                gradient: None,
                align: Some(chitrakar_doc::StrokeAlign::Inside),
            });
        }
        add(&mut doc, bar, [10.0, 10.0]);
        let pdf = export_pdf_document(&doc).unwrap();
        let content = page_content(&pdf, 0);
        assert!(content.contains("W n\n[] 0 d\n60 w\n"), "{content}");
    }

    #[test]
    fn a_small_number_keeps_its_figures() {
        assert_eq!(num(0.001_477), "0.001477");
        assert_eq!(num(0.000_26), "0.00026");
        assert_eq!(num(0.012_34), "0.01234");
        assert_eq!(num(0.5), "0.5");
        assert_eq!(num(-1.25), "-1.25");
        assert_eq!(num(12.345_678), "12.3457");
        assert_eq!(num(-0.0), "0");
    }

    /// A copy of a blended layer that goes as pixels lands by the blend
    /// it copies, as the engine brings it down where it stands. Drawn by
    /// itself the copy's picture has nothing under it for that blend to
    /// meet, so it came down Normal — a copy of a picture in perspective,
    /// which goes as pixels, was its original's colours in the PDF and
    /// their difference with the page on the engine's.
    #[test]
    fn a_copy_of_a_blended_picture_in_pixels_lands_by_its_blend() {
        let mut doc = Document::new(60, 30, chitrakar_color::ColorMode::Rgb);
        let root = doc.root();
        let mut ground = chitrakar_doc::Node::vector(
            "ground",
            chitrakar_doc::VectorShape::Rect {
                width: 60.0,
                height: 30.0,
                radius: 0.0,
            },
        );
        if let NodeKind::Vector { fill, .. } = &mut ground.kind {
            *fill = Some(AuthoredColor::Srgb {
                r: 0.2,
                g: 0.6,
                b: 0.9,
                a: 1.0,
            });
        }
        doc.apply(chitrakar_doc::Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(ground),
        })
        .unwrap();
        let rid = doc.add_resource(2, 2, [200u8, 120, 40, 255].repeat(4));
        let mut picture = chitrakar_doc::Node::raster(
            "sign",
            chitrakar_doc::RasterRef {
                resource_id: rid,
                width: 2,
                height: 2,
                corners: Some([[0.0, 0.0], [24.0, 2.0], [22.0, 24.0], [2.0, 22.0]]),
                develop: None,
            },
        );
        picture.blend = BlendMode::Exclusion;
        doc.apply(chitrakar_doc::Command::AddNode {
            parent: root,
            index: 1,
            node: Box::new(picture),
        })
        .unwrap();
        let original = doc.children_of(root).unwrap()[1];
        let mut copy = chitrakar_doc::Node::instance("copy", original);
        copy.transform = chitrakar_doc::Transform::translation(32.0, 2.0);
        doc.apply(chitrakar_doc::Command::AddNode {
            parent: root,
            index: 2,
            node: Box::new(copy),
        })
        .unwrap();
        assert_eq!(
            landing_blend(
                &doc,
                doc.children_of(root).unwrap()[2],
                doc.node(doc.children_of(root).unwrap()[2]).unwrap()
            ),
            BlendMode::Exclusion
        );
        let Some(theirs) = ghostscript_rgba(&doc) else {
            return;
        };
        let ours = chitrakar_render::render(&doc).unwrap();
        for (x, y) in [(10, 10), (44, 12)] {
            let (a, b) = (ours.get(x, y).to_srgb8(), theirs[(y * 60 + x) as usize]);
            assert!(
                (0..3).all(|k| a[k].abs_diff(b[k]) <= 3),
                "at ({x}, {y}) the engine {a:?}, ghostscript {b:?}"
            );
        }
    }

    /// A picture with its corners moved is no rectangle a PDF image can
    /// be placed as, so it goes as the page draws it — rendered, not
    /// placed as its own twenty pixels square.
    #[test]
    fn a_picture_in_perspective_is_drawn_as_the_page_draws_it() {
        let mut doc = Document::new(60, 40, chitrakar_color::ColorMode::Rgb);
        let rid = doc.add_resource(20, 20, [255u8, 0, 0, 255].repeat(400));
        let root = doc.root();
        let mut raster = chitrakar_doc::RasterRef {
            resource_id: rid,
            width: 20,
            height: 20,
            corners: None,
            develop: None,
        };
        doc.apply(chitrakar_doc::Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(chitrakar_doc::Node::raster("sign", raster.clone())),
        })
        .unwrap();
        let plain = String::from_utf8_lossy(&export_pdf_document(&doc).unwrap()).to_string();
        assert!(plain.contains("/Width 20 /Height 20"), "placed as itself");
        let id = doc.children_of(root).unwrap()[0];
        raster.corners = Some([[0.0, 0.0], [40.0, 0.0], [30.0, 20.0], [10.0, 20.0]]);
        doc.apply(chitrakar_doc::Command::SetKind {
            id,
            kind: Box::new(NodeKind::Raster(raster)),
        })
        .unwrap();
        let warped = String::from_utf8_lossy(&export_pdf_document(&doc).unwrap()).to_string();
        assert!(
            !warped.contains("/Width 20 /Height 20"),
            "not placed as its rectangle"
        );
        assert_eq!(
            content_of(&export_pdf_document(&doc).unwrap())
                .matches(" Do")
                .count(),
            1
        );
    }

    fn red_and_clear() -> Vec<LinearRgba> {
        vec![
            LinearRgba {
                r: 1.0,
                g: 0.0,
                b: 0.0,
                a: 1.0,
            },
            LinearRgba::TRANSPARENT,
        ]
    }

    /// Payload of the nth `stream ... endstream` in the file (0-based).
    /// Matches "\nstream\n" rather than "stream\n": the latter also occurs
    /// inside "endstream\n", which would land on the wrong boundary.
    fn nth_stream(pdf: &[u8], n: usize) -> Vec<u8> {
        let mut cursor = 0usize;
        for _ in 0..n {
            let rel = pdf[cursor..]
                .windows(8)
                .position(|w| w == b"\nstream\n")
                .expect("enough streams");
            cursor += rel + 8;
        }
        let rel = pdf[cursor..]
            .windows(8)
            .position(|w| w == b"\nstream\n")
            .expect("stream marker");
        let start = cursor + rel + 8;
        let end = pdf[start..]
            .windows(9)
            .position(|w| w == b"endstream")
            .expect("endstream marker");
        // Streams are written with a trailing newline before endstream.
        pdf[start..start + end - 1].to_vec()
    }

    #[test]
    fn rgb_pdf_has_valid_structure_and_lossless_pixels() {
        let pdf = export_pdf(&red_and_clear(), 2, 1, 72.0, None).unwrap();

        assert!(pdf.starts_with(b"%PDF-1.7"), "header");
        assert!(pdf.ends_with(b"%%EOF\n"), "trailer");
        let text = String::from_utf8_lossy(&pdf);
        assert!(text.contains("/Type /Catalog"));
        assert!(
            text.contains("/MediaBox [0 0 2.000 1.000]"),
            "72dpi -> 1pt/px"
        );
        assert!(text.contains("/ColorSpace /DeviceRGB"));
        assert!(text.contains("/Filter /FlateDecode"));

        // The xref offsets must actually point at their objects, or readers
        // reject the file.
        let xref_at: usize = text
            .rsplit("startxref\n")
            .next()
            .unwrap()
            .lines()
            .next()
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert_eq!(&pdf[xref_at..xref_at + 4], b"xref");
        for (i, line) in text[xref_at..]
            .lines()
            .skip(2) // "xref", "0 N"
            .take_while(|l| l.ends_with(" n "))
            .enumerate()
        {
            let off: usize = line.split_whitespace().next().unwrap().parse().unwrap();
            let expect = format!("{} 0 obj", i + 1);
            assert_eq!(
                &pdf[off..off + expect.len()],
                expect.as_bytes(),
                "xref entry {i} points at its object"
            );
        }

        // Image samples round-trip losslessly: red, then white paper.
        let mut raw = Vec::new();
        ZlibDecoder::new(&nth_stream(&pdf, 1)[..])
            .read_to_end(&mut raw)
            .unwrap();
        assert_eq!(raw.len(), 6, "two RGB pixels");
        assert_eq!(&raw[0..3], &[255, 0, 0], "opaque red survives");
        assert_eq!(
            &raw[3..6],
            &[255, 255, 255],
            "transparent flattens to paper"
        );
    }

    /// Every xref entry points at its object, or readers reject the file.
    fn assert_xref_is_sound(pdf: &[u8]) {
        let text = String::from_utf8_lossy(pdf);
        let xref_at: usize = text
            .rsplit("startxref\n")
            .next()
            .unwrap()
            .lines()
            .next()
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert_eq!(&pdf[xref_at..xref_at + 4], b"xref");
        // Sliced as bytes: the lossy text runs long where image streams
        // held bytes that are not UTF-8.
        let table = String::from_utf8_lossy(&pdf[xref_at..]);
        let mut seen = 0;
        for (i, line) in table
            .lines()
            .skip(3) // "xref", "0 N", the free head
            .take_while(|l| l.ends_with(" n "))
            .enumerate()
        {
            let off: usize = line.split_whitespace().next().unwrap().parse().unwrap();
            let expect = format!("{} 0 obj", i + 1);
            assert_eq!(
                &pdf[off..off + expect.len()],
                expect.as_bytes(),
                "xref entry {i} points at its object"
            );
            seen += 1;
        }
        assert!(seen > 0);
    }

    /// The page's content stream, inflated when it is compressed (it is
    /// not; the vector writer keeps it readable).
    fn content_of(pdf: &[u8]) -> String {
        page_content(pdf, 0)
    }

    /// The content stream of page `nth`, found by following the page's
    /// own `/Contents` reference rather than by guessing an object
    /// number — the pages are written last, so their numbers depend on
    /// how much the file holds.
    fn page_content(pdf: &[u8], nth: usize) -> String {
        // Bytes throughout: a compressed stream is not text, and read as
        // text its offsets are not the file's.
        let find = |from: usize, what: &str| {
            pdf[from..]
                .windows(what.len())
                .position(|w| w == what.as_bytes())
                .map(|at| at + from)
        };
        let mut refs = Vec::new();
        let mut from = 0;
        while let Some(at) = find(from, "/Contents ") {
            let rest = &pdf[at + "/Contents ".len()..];
            let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
            refs.push(
                std::str::from_utf8(&rest[..digits])
                    .unwrap()
                    .parse::<usize>()
                    .unwrap(),
            );
            from = at + 1;
        }
        let obj = find(0, &format!("\n{} 0 obj", refs[nth])).expect("content object");
        let start = find(obj, "stream\n").unwrap() + 7;
        let flate = String::from_utf8_lossy(&pdf[obj..start]).contains("/FlateDecode");
        let end = find(start, "\nendstream").unwrap();
        let data = &pdf[start..end];
        if flate {
            let mut out = String::new();
            ZlibDecoder::new(data).read_to_string(&mut out).unwrap();
            out
        } else {
            String::from_utf8_lossy(data).into_owned()
        }
    }

    /// Every stream in the file, inflated where it is deflated.
    fn all_streams(pdf: &[u8]) -> Vec<String> {
        let mut out = Vec::new();
        let mut from = 0;
        let find = |from: usize, what: &[u8]| {
            pdf[from..]
                .windows(what.len())
                .position(|w| w == what)
                .map(|at| at + from)
        };
        while let Some(at) = find(from, b"stream\n") {
            let start = at + 7;
            let Some(end) = find(start, b"\nendstream") else {
                break;
            };
            let data = &pdf[start..end];
            let mut held = Vec::new();
            if ZlibDecoder::new(data).read_to_end(&mut held).is_err() {
                held = data.to_vec();
            }
            out.push(String::from_utf8_lossy(&held).into_owned());
            // Past the word that ends it, which has "stream" in it too.
            from = end + "\nendstream".len();
        }
        out
    }

    /// A see-through dashed line with an arrowhead, drawn with its head
    /// in a group of its own, says its dash inside the group: a reader
    /// that starts a group from the defaults drew it solid.
    #[test]
    fn a_see_through_dashed_lines_group_says_its_dash() {
        let mut doc = Document::new(200, 100, chitrakar_color::ColorMode::Rgb);
        let mut n = chitrakar_doc::Node::vector(
            "line",
            VectorShape::Path {
                points: vec![[20.0, 50.0], [180.0, 50.0]],
                closed: false,
                smooth: false,
                handles: Vec::new(),
                subpaths: Vec::new(),
            },
        );
        if let NodeKind::Vector { fill, stroke, .. } = &mut n.kind {
            *fill = None;
            *stroke = Some(chitrakar_doc::Stroke {
                color: AuthoredColor::Srgb {
                    r: 0.0,
                    g: 0.0,
                    b: 1.0,
                    a: 0.5,
                },
                width: 6.0,
                widths: Vec::new(),
                cap: chitrakar_doc::StrokeCap::Butt,
                join: chitrakar_doc::StrokeJoin::Miter,
                dash: vec![20.0, 20.0],
                dash_offset: 0.0,
                align: None,
                start_marker: chitrakar_doc::Marker::None,
                end_marker: chitrakar_doc::Marker::Arrow,
                miter: None,
                gradient: None,
            });
        }
        add(&mut doc, n, [0.0, 0.0]);
        let pdf = export_pdf_document(&doc).unwrap();
        let group = all_streams(&pdf)
            .into_iter()
            .find(|s| s.contains("S\n") && s.contains("\nf"))
            .expect("the line and its head in a stream of their own");
        assert!(group.contains("[20 20] 0 d"), "{group}");
    }

    const RED: AuthoredColor = AuthoredColor::Srgb {
        r: 1.0,
        g: 0.0,
        b: 0.0,
        a: 1.0,
    };
    const BLUE: AuthoredColor = AuthoredColor::Srgb {
        r: 0.0,
        g: 0.0,
        b: 1.0,
        a: 1.0,
    };

    fn shape(name: &str, shape: VectorShape, fill: Option<AuthoredColor>) -> chitrakar_doc::Node {
        let mut node = chitrakar_doc::Node::vector(name, shape);
        if let NodeKind::Vector { fill: f, .. } = &mut node.kind {
            *f = fill;
        }
        node
    }

    /// A solid line's heads on a see-through fill are drawn solid: under
    /// the shape's state, set for the fill, they came out at its half.
    #[test]
    fn a_solid_lines_heads_on_a_see_through_fill_are_solid() {
        let mut doc = Document::new(60, 40, chitrakar_color::ColorMode::Rgb);
        let mut line = shape(
            "arrow",
            VectorShape::Path {
                points: vec![[5.0, 20.0], [30.0, 5.0], [50.0, 20.0]],
                closed: false,
                smooth: false,
                handles: Vec::new(),
                subpaths: Vec::new(),
            },
            Some(AuthoredColor::Srgb {
                r: 1.0,
                g: 0.0,
                b: 0.0,
                a: 0.5,
            }),
        );
        if let NodeKind::Vector { stroke, .. } = &mut line.kind {
            *stroke = Some(chitrakar_doc::Stroke {
                color: BLUE,
                width: 4.0,
                widths: Vec::new(),
                dash: Vec::new(),
                dash_offset: 0.0,
                cap: chitrakar_doc::StrokeCap::Butt,
                join: chitrakar_doc::StrokeJoin::Miter,
                start_marker: chitrakar_doc::Marker::None,
                end_marker: chitrakar_doc::Marker::Arrow,
                miter: None,
                gradient: None,
                align: None,
            });
        }
        add(&mut doc, line, [0.0, 0.0]);
        let pdf = export_pdf_document_marked(&doc, PrintMarks::default()).unwrap();
        let content = page_content(&pdf, 0);
        let heads = content
            .rfind("plain gs")
            .expect("the heads under a state of their own");
        let fill = content.find("f*").expect("the fill");
        assert!(heads > fill, "{content}");
    }

    /// A soft dab inking a 10px box: a layer PDF has to take as pixels,
    /// since a stroke that fades over its radius has no form there — what
    /// still does, now gradients and tapered strokes go live. Radius 4.5,
    /// so that its edge, which reaches half a device pixel past it, stays
    /// inside the box.
    fn shaded(name: &str) -> chitrakar_doc::Node {
        let mut node = chitrakar_doc::Node::paint(name);
        node.kind = NodeKind::Paint {
            strokes: vec![chitrakar_doc::PaintStroke {
                points: vec![[5.0, 5.0]],
                radii: vec![4.5],
                color: RED,
                softness: 0.5,
                opacity: 1.0,
                erase: false,
                source: [0.0, 0.0],
                heal: false,
                clip: None,
            }],
        };
        node
    }

    fn add(doc: &mut Document, node: chitrakar_doc::Node, at: [f32; 2]) -> NodeId {
        let root = doc.root();
        let index = doc.children_of(root).unwrap().len();
        doc.apply(Command::AddNode {
            parent: root,
            index,
            node: Box::new(node),
        })
        .unwrap();
        let id = doc.children_of(root).unwrap()[index];
        doc.apply(Command::SetTransform {
            id,
            transform: Transform::translation(at[0], at[1]),
        })
        .unwrap();
        id
    }

    /// A copy with a layer of its own in place of one of the original's
    /// goes over as what it *draws*, not as the original again.
    ///
    /// Every copy this exporter had ever written drew its original
    /// entire, so the branch that writes one could put the original down
    /// again and be right every time. A badge used twice with a
    /// different mark on the second came out as two identical badges —
    /// a wrong picture in a file that reads perfectly well.
    #[test]
    fn a_copy_that_differs_goes_over_as_what_it_draws() {
        let leaf = AuthoredColor::Srgb {
            r: 0.25,
            g: 0.55,
            b: 0.35,
            a: 1.0,
        };
        let pink = AuthoredColor::Srgb {
            r: 0.85,
            g: 0.3,
            b: 0.55,
            a: 1.0,
        };
        let chip = |name: &str, w: f32, radius: f32, fill| {
            shape(
                name,
                VectorShape::Rect {
                    width: w,
                    height: 8.0,
                    radius,
                },
                Some(fill),
            )
        };
        let mut doc = Document::new(60, 40, chitrakar_color::ColorMode::Rgb);
        let badge = add(&mut doc, chitrakar_doc::Node::group("a badge"), [6.0, 4.0]);
        for (i, (name, at)) in [("a dot", 0.0), ("a ring", 12.0)].iter().enumerate() {
            doc.apply(Command::AddNode {
                parent: badge,
                index: i,
                node: Box::new(chip(name, 10.0, 0.0, leaf.clone())),
            })
            .unwrap();
            let id = doc.children_of(badge).unwrap()[i];
            doc.apply(Command::SetTransform {
                id,
                transform: Transform::translation(*at, 0.0),
            })
            .unwrap();
        }
        let copy = add(
            &mut doc,
            chitrakar_doc::Node::instance("a copy that differs", badge),
            [6.0, 20.0],
        );
        doc.apply(Command::AddNode {
            parent: copy,
            index: 0,
            node: Box::new(chip("a ring of its own", 7.0, 2.0, pink)),
        })
        .unwrap();
        let own = doc.children_of(copy).unwrap()[0];
        doc.apply(Command::SetTransform {
            id: own,
            transform: Transform::translation(12.0, 0.0),
        })
        .unwrap();
        doc.apply(Command::SetKind {
            id: copy,
            kind: Box::new(NodeKind::Instance {
                of: badge,
                replaces: vec![doc.children_of(badge).unwrap()[1]],
            }),
        })
        .unwrap();

        let pdf = export_pdf_document(&doc).unwrap();
        let Some(drawn) = rasterized(&pdf, (60, 40)) else {
            eprintln!("skipped: no ghostscript");
            return;
        };
        let ours = chitrakar_render::render(&doc).unwrap();
        let at = |x: usize, y: usize| &drawn.rgba8[(y * 60 + x) * 4..(y * 60 + x) * 4 + 3];

        // Inside every shape the two draw the same colour; edges are
        // left out, where two rasterizers antialias their own way.
        let (mut points, mut off) = (0usize, Vec::new());
        for y in 1..39u32 {
            for x in 1..59u32 {
                let p = ours.get(x, y);
                let inside = p.a > 0.999
                    && (-1..=1i32).all(|dy| {
                        (-1..=1i32).all(|dx| {
                            let q = ours.get((x as i32 + dx) as u32, (y as i32 + dy) as u32);
                            q.a > 0.999
                                && (q.r - p.r).abs() < 1e-4
                                && (q.g - p.g).abs() < 1e-4
                                && (q.b - p.b).abs() < 1e-4
                        })
                    });
                if !inside {
                    continue;
                }
                points += 1;
                let want = [p.r, p.g, p.b]
                    .map(|v| (chitrakar_color::linear_to_srgb(v) * 255.0).round() as i32);
                let got = at(x as usize, y as usize);
                let worst = (0..3)
                    .map(|c| (got[c] as i32 - want[c]).unsigned_abs())
                    .max()
                    .unwrap();
                if worst > 4 {
                    off.push((x, y, worst));
                }
            }
        }
        assert!(
            off.is_empty(),
            "{} points differ, first {:?}",
            off.len(),
            &off[..off.len().min(4)]
        );
        assert!(points > 120, "{points} interior points were compared");

        // Said plainly as well, since what went wrong was a whole layer
        // rather than a level of colour.
        let green = |p: &[u8]| p[1] > p[0] + 30 && p[1] > p[2] + 20;
        assert!(
            green(at(11, 8)),
            "the original's first mark {:?}",
            at(11, 8)
        );
        assert!(green(at(23, 8)), "and its second {:?}", at(23, 8));
        assert!(
            green(at(11, 24)),
            "the copy follows for the first {:?}",
            at(11, 24)
        );
        assert!(
            at(21, 24)[0] > 200 && at(21, 24)[1] < 120,
            "and draws its own for the second {:?}",
            at(21, 24)
        );
        assert!(
            at(26, 24).iter().all(|&c| c > 245),
            "which is narrower than the mark it replaced {:?}",
            at(26, 24)
        );
    }

    /// A page of everything: a red rect, an ellipse with an inner stroke,
    /// a curved compound path with a hole, a group moving a rounded rect,
    /// a placed image with clear pixels, a text block, a hidden layer.
    fn everything() -> Document {
        let mut doc = Document::new(120, 80, chitrakar_color::ColorMode::Rgb);
        add(
            &mut doc,
            shape(
                "rect",
                VectorShape::Rect {
                    width: 40.0,
                    height: 30.0,
                    radius: 0.0,
                },
                Some(RED),
            ),
            [10.0, 10.0],
        );
        let mut ring = shape(
            "ring",
            VectorShape::Ellipse { rx: 15.0, ry: 10.0 },
            Some(BLUE),
        );
        if let NodeKind::Vector { stroke, .. } = &mut ring.kind {
            *stroke = Some(chitrakar_doc::Stroke {
                color: RED,
                width: 4.0,
                widths: Vec::new(),
                dash: Vec::new(),
                dash_offset: 0.0,
                cap: Default::default(),
                join: Default::default(),
                start_marker: Default::default(),
                end_marker: Default::default(),
                miter: None,
                gradient: None,
                // A band lying outside the edge, which SVG and a page
                // can only say by moving the shape or by clipping — so
                // it is worth a witness watching them say it.
                align: Some(chitrakar_doc::StrokeAlign::Outside),
            });
        }
        add(&mut doc, ring, [60.0, 10.0]);
        add(
            &mut doc,
            shape(
                "curve",
                VectorShape::Path {
                    points: vec![[0.0, 0.0], [30.0, 0.0], [30.0, 30.0], [0.0, 30.0]],
                    closed: true,
                    smooth: false,
                    handles: vec![
                        [0.0, 0.0, 10.0, -8.0],
                        [-10.0, -8.0, 0.0, 0.0],
                        [0.0; 4],
                        [0.0; 4],
                    ],
                    subpaths: vec![
                        vec![[10.0, 10.0], [20.0, 10.0], [20.0, 20.0], [10.0, 20.0]].into()
                    ],
                },
                Some(BLUE),
            ),
            [10.0, 45.0],
        );
        let group = add(&mut doc, chitrakar_doc::Node::group("g"), [50.0, 45.0]);
        doc.apply(Command::AddNode {
            parent: group,
            index: 0,
            node: Box::new(shape(
                "round",
                VectorShape::Rect {
                    width: 20.0,
                    height: 20.0,
                    radius: 6.0,
                },
                Some(RED),
            )),
        })
        .unwrap();
        // A line with ends and a corner of its own, so the page has to
        // say how it ends and turns rather than taking PDF's own flat
        // ends and mitred corners.
        let mut elbow = shape(
            "elbow",
            VectorShape::Path {
                points: vec![[0.0, 0.0], [14.0, 0.0], [14.0, 20.0]],
                closed: false,
                smooth: false,
                handles: Vec::new(),
                subpaths: Vec::new(),
            },
            None,
        );
        if let NodeKind::Vector { stroke, .. } = &mut elbow.kind {
            *stroke = Some(chitrakar_doc::Stroke {
                color: BLUE,
                width: 6.0,
                widths: Vec::new(),
                dash: Vec::new(),
                dash_offset: 0.0,
                cap: chitrakar_doc::StrokeCap::Square,
                join: chitrakar_doc::StrokeJoin::Bevel,
                start_marker: chitrakar_doc::Marker::None,
                end_marker: chitrakar_doc::Marker::Arrow,
                miter: None,
                gradient: None,
                align: None,
            });
        }
        add(&mut doc, elbow, [98.0, 6.0]);
        let res = doc.add_resource(2, 1, vec![0, 255, 0, 255, 0, 0, 0, 0]);
        let img = add(
            &mut doc,
            chitrakar_doc::Node::raster(
                "img",
                chitrakar_doc::RasterRef {
                    resource_id: res,
                    width: 2,
                    height: 1,
                    corners: None,
                    develop: None,
                },
            ),
            [0.0, 0.0],
        );
        doc.apply(Command::SetTransform {
            id: img,
            transform: Transform {
                a: 10.0,
                d: 10.0,
                e: 80.0,
                f: 50.0,
                ..Default::default()
            },
        })
        .unwrap();
        add(
            &mut doc,
            chitrakar_doc::Node::text("t", chitrakar_doc::TextSpec::new("Hi", 16.0, BLUE)),
            [80.0, 62.0],
        );
        let hidden = add(
            &mut doc,
            shape(
                "hidden",
                VectorShape::Rect {
                    width: 120.0,
                    height: 80.0,
                    radius: 0.0,
                },
                Some(BLUE),
            ),
            [0.0, 0.0],
        );
        doc.apply(Command::SetVisible {
            id: hidden,
            visible: false,
        })
        .unwrap();
        doc
    }

    #[test]
    fn the_vector_pdf_draws_what_pdf_can_and_places_pixels_for_the_rest() {
        let doc = everything();
        let pdf = export_pdf_document(&doc).unwrap();
        assert!(pdf.starts_with(b"%PDF-1.7") && pdf.ends_with(b"%%EOF\n"));
        assert_xref_is_sound(&pdf);
        let text = String::from_utf8_lossy(&pdf);
        assert!(text.contains("/MediaBox [0 0 120.000 80.000]"));
        let content = content_of(&pdf);

        // The page maps document pixels to points with y downwards.
        assert!(content.starts_with("q\n1 0 0 -1 0 80 cm\n"), "{content}");
        // The rect: a translation, a red fill, a `re`.
        assert!(
            content.contains("1 0 0 1 10 10 cm\n1 0 0 rg\n0 0 40 30 re\nf\n"),
            "{content}"
        );
        // The ellipse: four beziers filled, over its band — which lies
        // outside the edge, so it is a larger ellipse with the fill laid
        // on it.
        assert!(content.contains("15 20 c\n") && content.contains("0 0 1 rg\n"));
        let band = content.find("1 0 0 1 -4 -4 cm\n").expect("the band");
        assert!(
            band < content.find("0 0 1 rg\n").unwrap() && !content.contains("4 w S\nQ"),
            "{content}"
        );
        // The compound path: cubic segments, a second ring, even-odd.
        assert!(content.contains("10 -8 20 -8 30 0 c\n"), "{content}");
        assert!(content.contains("10 10 m\n20 10 l\n") && content.contains("h\nf*\n"));
        // The group nests its transform; the rounded rect is beziers.
        assert!(
            content.contains("1 0 0 1 50 45 cm\nq\n1 0 0 rg\n6 0 m\n14 0 l\n"),
            "{content}"
        );
        // The image: flipped into its unit square, with a soft mask for
        // the clear pixel.
        assert!(content.contains("2 0 0 -1 0 1 cm\n/Im1 Do"), "{content}");
        assert!(text.contains("/SMask"));
        assert!(text.contains("/Width 2 /Height 1"));
        // The text: live, in the embedded face, as one line.
        assert!(content.contains("BT\n/F1 "), "{content}");
        assert_eq!(letters_shown(&content), 2, "two glyphs of 'Hi': {content}");
        assert!(
            content.contains("1 0 0 -1 0 "),
            "upright, from the block's own origin: {content}"
        );
        assert!(text.contains("/FontFile2") && text.contains("/Identity-H"));
        assert!(text.contains("/CIDToGIDMap /Identity") && text.contains("/ToUnicode"));
        assert!(text.contains("/Font << /F1 "));
        // Nothing of the hidden layer.
        assert!(!content.contains("0 0 120 80 re"));
        assert!(!text.contains(
            "/ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode /Length 0"
        ));
    }

    /// What a reader copies out of a page of text is the text. A cluster
    /// whose glyphs do not copy out as it — a letter with its points, an
    /// accent drawn apart from its letter — is marked with what it stands
    /// for; each glyph's ToUnicode entry is the character the face maps
    /// to it, not the first cluster it was drawn in, which made every
    /// later "e" an "é"; and the face's box for a missing letter stands
    /// for none.
    #[test]
    fn text_copies_out_as_it_was_typed() {
        let mut doc = Document::new(400, 80, chitrakar_color::ColorMode::Rgb);
        add(
            &mut doc,
            chitrakar_doc::Node::text(
                "t",
                chitrakar_doc::TextSpec::new(
                    "\u{5e9}\u{5b8}\u{5c1}\u{5dc}\u{5d5}\u{5b9}\u{5dd} e\u{301}e \u{5199} \u{644}\u{627}",
                    20.0,
                    BLUE,
                ),
            ),
            [10.0, 10.0],
        );
        let pdf = export_pdf_document(&doc).unwrap();
        let text = String::from_utf8_lossy(&pdf);
        let content = content_of(&pdf);
        let marked = |s: &str| -> String {
            let utf16: String = s.encode_utf16().map(|u| format!("{u:04X}")).collect();
            format!("/ActualText <FEFF{utf16}>")
        };
        // Right to left, in the order it is drawn, which poppler turns
        // back a character at a time: given in reading order, the points
        // came out before their letter there.
        assert!(
            content.contains(&marked("\u{5c1}\u{5b8}\u{5e9}")),
            "the pointed shin: {content}"
        );
        assert!(
            content.contains(&marked("\u{5199}")),
            "the missing letter: {content}"
        );
        assert_eq!(
            content.matches("BDC").count(),
            content.matches("EMC").count()
        );
        let map = &text[text.find("beginbfchar").unwrap()..text.find("endcmap").unwrap()];
        assert!(map.contains("> <0065>\n"), "a plain e: {map}");
        // The lam-alef, drawn as one glyph, stands for alef then lam: a
        // reader turning the run round gives "لا" back, where it gave
        // "ال", "no" copied out as "the".
        assert!(map.contains("<06270644>"), "the lam-alef: {map}");
        assert!(!map.contains("<00650301>"), "an e is never an é: {map}");
        assert!(
            !map.contains("<0000> "),
            "the box stands for nothing: {map}"
        );
    }

    /// A line's corners turn in Ghostscript as they turn on the page: a
    /// chevron eight wide, mitred, keeps its point — the tip reaches
    /// nine pixels past the corner, where a round join would stop at
    /// four — and rounded, it does not. Every other Ghostscript test is
    /// of coverage over a page, where a corner is a few edge pixels, so
    /// a mitre written as a round join passed all of them.
    #[test]
    fn a_lines_corner_turns_in_ghostscript_as_on_the_page() {
        for (join, pointed) in [
            (chitrakar_doc::StrokeJoin::Miter, true),
            (chitrakar_doc::StrokeJoin::Round, false),
        ] {
            let mut doc = Document::new(60, 60, chitrakar_color::ColorMode::Rgb);
            let root = doc.root();
            let mut line = chitrakar_doc::Node::vector(
                "chevron",
                VectorShape::Path {
                    points: vec![[10.0, 50.0], [30.0, 10.0], [50.0, 50.0]],
                    closed: false,
                    smooth: false,
                    handles: Vec::new(),
                    subpaths: Vec::new(),
                },
            );
            if let chitrakar_doc::NodeKind::Vector { stroke, .. } = &mut line.kind {
                *stroke = Some(chitrakar_doc::Stroke {
                    color: RED,
                    width: 8.0,
                    widths: Vec::new(),
                    dash: Vec::new(),
                    dash_offset: 0.0,
                    cap: Default::default(),
                    join,
                    align: None,
                    start_marker: Default::default(),
                    end_marker: Default::default(),
                    miter: None,
                    gradient: None,
                });
            }
            doc.apply(Command::AddNode {
                parent: root,
                index: 0,
                node: Box::new(line),
            })
            .unwrap();
            let Some(theirs) = ghostscript_rgba(&doc) else {
                return;
            };
            let ours = chitrakar_render::render(&doc).unwrap();
            // Three pixels down the bisector from where the mitre's point
            // is, and two above where a round join would end.
            for (x, y) in [(29u32, 3u32), (30, 3)] {
                let painted = theirs[(y * 60 + x) as usize][1] < 128;
                assert_eq!(
                    ours.get(x, y).a > 0.5,
                    pointed,
                    "{join:?}: the page's corner at {x},{y}"
                );
                assert_eq!(
                    painted, pointed,
                    "{join:?}: ghostscript's corner at {x},{y} is the page's"
                );
            }
        }
    }

    /// A page holding many layers that work on what is under them is one
    /// picture under the last of them, rendered once. Each used to make
    /// the page so far a picture of its own and let the one before go, so
    /// a page of ten adjustments was rendered ten times at print
    /// resolution, and the nine pictures let go were still written into
    /// the file, where nothing drew them; the fixture, holding thirty-six,
    /// took ten seconds to write. One picture now, and a rectangle above
    /// the last is still live.
    #[test]
    fn many_adjustments_are_one_picture_rendered_once() {
        let mut doc = everything();
        let root = doc.root();
        for k in 0..10 {
            let count = doc.children_of(root).unwrap().len();
            doc.apply(Command::AddNode {
                parent: root,
                index: count,
                node: Box::new(chitrakar_doc::Node::adjustment(
                    &format!("exp {k}"),
                    chitrakar_doc::Adjustment::Exposure { stops: 0.1 },
                )),
            })
            .unwrap();
        }
        add(
            &mut doc,
            shape(
                "top",
                VectorShape::Rect {
                    width: 5.0,
                    height: 5.0,
                    radius: 0.0,
                },
                Some(RED),
            ),
            [100.0, 70.0],
        );
        let pdf = export_pdf_document(&doc).unwrap();
        let images = String::from_utf8_lossy(&pdf)
            .matches("/Subtype /Image")
            .count();
        // The picture, and the soft mask its alpha goes as.
        assert!(
            images <= 2,
            "one picture of everything under the last adjustment, not {images} images"
        );
        let content = content_of(&pdf);
        assert_eq!(content.matches(" Do").count(), 1, "and it is drawn once");
        assert!(
            content.contains("0 0 5 5 re"),
            "the rect above them is live"
        );
    }

    #[test]
    fn an_adjustment_flattens_what_is_under_it_and_vectors_go_on_above() {
        let mut doc = everything();
        let root = doc.root();
        let count = doc.children_of(root).unwrap().len();
        doc.apply(Command::AddNode {
            parent: root,
            index: count,
            node: Box::new(chitrakar_doc::Node::adjustment(
                "exp",
                chitrakar_doc::Adjustment::Exposure { stops: 1.0 },
            )),
        })
        .unwrap();
        add(
            &mut doc,
            shape(
                "top",
                VectorShape::Rect {
                    width: 5.0,
                    height: 5.0,
                    radius: 0.0,
                },
                Some(RED),
            ),
            [100.0, 70.0],
        );
        let content = content_of(&export_pdf_document(&doc).unwrap());
        assert!(
            !content.contains("0 0 40 30 re"),
            "the rect under the adjustment is in the picture now"
        );
        assert!(content.contains("0 0 5 5 re"), "the rect above it is live");
        let picture = content.find(" Do").unwrap();
        assert!(
            picture < content.find("0 0 5 5 re").unwrap(),
            "and drawn after the picture"
        );
        // The picture is trimmed to the ink: the page's top-left corner is
        // bare, so it starts at the rect's corner.
        assert!(
            content.contains(" 10 75 cm\n"),
            "trimmed to the ink, from x=10 down to y=75 ({content})"
        );
    }

    /// A faded text layer is faded once, as a group, as the engine fades
    /// it: faded letter by letter, it was darker wherever two met — an
    /// underline over a descender, tight tracking, a stacked accent.
    #[test]
    fn faded_text_is_faded_once() {
        let mut doc = Document::new(200, 80, chitrakar_color::ColorMode::Rgb);
        let mut spec = chitrakar_doc::TextSpec::new(
            "jumpy",
            32.0,
            AuthoredColor::Srgb {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 1.0,
            },
        );
        spec.underline = true;
        add(&mut doc, chitrakar_doc::Node::text("t", spec), [10.0, 10.0]);
        let root = doc.root();
        let text = doc.children_of(root).unwrap()[0];
        let plain = String::from_utf8_lossy(&export_pdf_document(&doc).unwrap()).to_string();
        doc.apply(Command::SetOpacity {
            id: text,
            opacity: 0.5,
        })
        .unwrap();
        let faded = String::from_utf8_lossy(&export_pdf_document(&doc).unwrap()).to_string();
        let groups = |pdf: &str| pdf.matches("/S /Transparency").count();
        assert!(
            groups(&faded) > groups(&plain),
            "the faded text goes into a group of its own"
        );
        // And text in a see-through colour, faded once by the group: each
        // letter at the colour's alpha was darker where letters met.
        let mut doc = Document::new(200, 80, chitrakar_color::ColorMode::Rgb);
        let mut spec = chitrakar_doc::TextSpec::new(
            "jumpy",
            32.0,
            AuthoredColor::Srgb {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.5,
            },
        );
        spec.underline = true;
        add(&mut doc, chitrakar_doc::Node::text("t", spec), [10.0, 10.0]);
        let see_through = String::from_utf8_lossy(&export_pdf_document(&doc).unwrap()).to_string();
        assert!(
            groups(&see_through) > groups(&plain),
            "text in a see-through colour goes into a group of its own"
        );
        assert!(
            see_through.contains("/ca 0.5 "),
            "faded by the group at the colour's alpha"
        );
        // And so does a frame's ground, which went out solid; what stands
        // on it stays as it is.
        let mut framed = Document::new(200, 100, chitrakar_color::ColorMode::Rgb);
        let mut frame = chitrakar_doc::Node::group("f");
        frame.kind = NodeKind::Artboard {
            width: 80.0,
            height: 60.0,
            background: Some(AuthoredColor::Srgb {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: 0.4,
            }),
            export_scale: 1.0,
        };
        add(&mut framed, frame, [10.0, 10.0]);
        let ground = String::from_utf8_lossy(&export_pdf_document(&framed).unwrap()).to_string();
        // (White over white paper: any share of it is the page's.)
        assert!(ground.contains("/ca 0.4"), "the ground is see-through");
        // A run of its own keeps its own see-through: faded in solid text,
        // and solid in faded text.
        let with_run = |block: f32, run: f32| {
            let mut doc = Document::new(200, 80, chitrakar_color::ColorMode::Rgb);
            let mut spec = chitrakar_doc::TextSpec::new(
                "plain RUN",
                32.0,
                AuthoredColor::Srgb {
                    r: 0.0,
                    g: 0.0,
                    b: 1.0,
                    a: block,
                },
            );
            spec.runs = vec![chitrakar_doc::StyleRun {
                start: 6,
                end: 9,
                fill: Some(AuthoredColor::Srgb {
                    r: 1.0,
                    g: 0.0,
                    b: 0.0,
                    a: run,
                }),
                bold: None,
                italic: None,
                underline: None,
                strike: None,
                font: None,
                size: None,
                baseline: None,
                list: None,
                letter_spacing: None,
                align: None,
            }];
            add(&mut doc, chitrakar_doc::Node::text("t", spec), [10.0, 10.0]);
            String::from_utf8_lossy(&export_pdf_document(&doc).unwrap()).to_string()
        };
        assert!(
            with_run(1.0, 0.4).contains("/ca 0.4 "),
            "a faded run in solid text"
        );
        let solid_run = with_run(0.3, 1.0);
        assert!(
            solid_run.contains("/ca 1 /CA 1") && solid_run.contains("/ca 0.3 "),
            "a solid run in faded text is solid"
        );
    }

    #[test]
    fn a_layer_that_needs_pixels_goes_as_pixels_and_the_rest_stays_live() {
        let mut doc = everything();
        // Opacity on a plain shape is a graphics state, not a raster.
        let root = doc.root();
        let rect = doc.children_of(root).unwrap()[0];
        doc.apply(Command::SetOpacity {
            id: rect,
            opacity: 0.5,
        })
        .unwrap();
        let content = content_of(&export_pdf_document(&doc).unwrap());
        assert!(
            content.contains("/GS1 gs\n1 0 0 rg\n0 0 40 30 re"),
            "{content}"
        );
        assert!(String::from_utf8_lossy(&export_pdf_document(&doc).unwrap()).contains("/CA 0.5 "));
        // A soft brush stroke: pixels.
        add(&mut doc, shaded("shaded"), [100.0, 0.0]);
        let content = content_of(&export_pdf_document(&doc).unwrap());
        // At 72 dpi it is rendered four times over for print: a 10px box
        // is a 40-sample image placed 10 wide.
        let pdf_text = String::from_utf8_lossy(&export_pdf_document(&doc).unwrap()).to_string();
        assert!(
            pdf_text.contains("/Width 40 /Height 40"),
            "oversampled for print"
        );
        assert!(
            content.contains("10 0 0 -10 100 10 cm"),
            "placed in document pixels: {content}"
        );
        assert_eq!(
            content.matches(" Do").count(),
            2,
            "the image, then the soft dab as a picture: {content}"
        );
    }

    #[test]
    fn pixels_keep_their_blend_and_a_run_of_them_is_one_picture() {
        let mut doc = everything();
        // Three soft dabs in a row: one picture rather than three
        // renders of the page.
        for (i, at) in [[100.0, 0.0], [100.0, 20.0], [100.0, 40.0]]
            .iter()
            .enumerate()
        {
            add(&mut doc, shaded(&format!("g{i}")), *at);
        }
        let pdf = export_pdf_document(&doc).unwrap();
        let content = content_of(&pdf);
        assert_eq!(
            content.matches(" Do").count(),
            2,
            "the placed image, then one picture of three dabs: {content}"
        );
        // A multiplied soft dab reads what is under it, so it is its own
        // picture and lands with the blend.
        let root = doc.root();
        let last = *doc.children_of(root).unwrap().last().unwrap();
        doc.apply(Command::SetBlendMode {
            id: last,
            blend: BlendMode::Multiply,
        })
        .unwrap();
        let pdf = export_pdf_document(&doc).unwrap();
        let content = content_of(&pdf);
        assert_eq!(content.matches(" Do").count(), 3, "{content}");
        assert!(
            content.contains("gs\n") && String::from_utf8_lossy(&pdf).contains("/BM /Multiply"),
            "{content}"
        );
        let multiplied = content.rfind(" Do").unwrap();
        let gs = content[..multiplied].rfind("/GS").unwrap();
        assert!(
            content[gs..multiplied].contains(" gs\n"),
            "the blend is set right before it"
        );
        // A multiplied group composites as one, so it goes as pixels too.
        let group = doc.children_of(root).unwrap()[3];
        doc.apply(Command::SetBlendMode {
            id: group,
            blend: BlendMode::Multiply,
        })
        .unwrap();
        let content = content_of(&export_pdf_document(&doc).unwrap());
        assert!(
            !content.contains("6 0 m\n14 0 l"),
            "the rounded rect is no longer a path"
        );
    }

    /// Frames become the pages of one file: each page its frame's own
    /// size, showing that frame and nothing else, in the order the
    /// frames sit on the document.
    /// Pages go in the order they stand — along a row, the rows down — whatever
    /// order they were made in, a page a little out of line in its row still.
    #[test]
    fn frames_are_pages_in_the_order_they_stand() {
        let mut doc = Document::new(1000, 1000, chitrakar_color::ColorMode::Rgb);
        let mut put = |x: f32, y: f32, h: f32| {
            add(
                &mut doc,
                chitrakar_doc::Node::artboard("p", 100.0, h, None),
                [x, y],
            )
        };
        let four = put(10.0, 300.0, 140.0);
        let one = put(10.0, 20.0, 140.0);
        let three = put(300.0, 0.0, 140.0);
        let five = put(150.0, 320.0, 60.0);
        let two = put(150.0, 40.0, 140.0);
        assert_eq!(frames_of(&doc), [one, two, three, four, five]);
    }

    #[test]
    fn frames_become_the_pages_of_one_file() {
        let mut doc = Document::new(300, 200, chitrakar_color::ColorMode::Rgb);
        // Two frames of different sizes, each with a mark of its own, and
        // a loose shape outside both that belongs to no page.
        for (i, (x, w, h, color)) in [(10.0, 80.0, 60.0, RED), (140.0, 120.0, 40.0, BLUE)]
            .into_iter()
            .enumerate()
        {
            let frame = add(
                &mut doc,
                chitrakar_doc::Node::artboard(&format!("sheet {i}"), w, h, None),
                [x, 20.0],
            );
            doc.apply(Command::AddNode {
                parent: frame,
                index: 0,
                node: Box::new(shape(
                    "mark",
                    VectorShape::Rect {
                        width: 20.0,
                        height: 20.0,
                        radius: 0.0,
                    },
                    Some(color),
                )),
            })
            .unwrap();
        }
        add(
            &mut doc,
            shape(
                "loose",
                VectorShape::Rect {
                    width: 10.0,
                    height: 10.0,
                    radius: 0.0,
                },
                Some(RED),
            ),
            [280.0, 180.0],
        );

        let pdf = export_pdf_frames(&doc).unwrap();
        assert_xref_is_sound(&pdf);
        let text = String::from_utf8_lossy(&pdf);
        assert!(text.contains("/Count 2"), "two frames, two pages");
        // Each page is its own frame's size, in points at 72 dpi.
        assert!(
            text.contains("/MediaBox [0 0 80.000 60.000]")
                && text.contains("/MediaBox [0 0 120.000 40.000]"),
            "each page is its frame's own size: {text}"
        );
        // And each is the frame moved to its own corner: the second
        // frame sits 140 across the document and 20 down, so its page
        // starts 140 back and 60 down from the document's top.
        assert!(
            page_content(&pdf, 1).starts_with("q\n1 0 0 -1 -140 60 cm\n"),
            "{}",
            page_content(&pdf, 1)
        );
        // Kept in a group, the frames are pages all the same, and so is a
        // frame inside a frame: grouped, they were the whole canvas on one
        // page, and the inner one never had a page.
        let mut grouped = doc.clone();
        let root = grouped.root();
        let sheets: Vec<NodeId> = grouped.children_of(root).unwrap()[..2].to_vec();
        let holder = add(
            &mut grouped,
            chitrakar_doc::Node::group("cards"),
            [0.0, 0.0],
        );
        for (k, id) in sheets.iter().enumerate() {
            grouped
                .apply(Command::MoveNode {
                    id: *id,
                    parent: holder,
                    index: k,
                })
                .unwrap();
        }
        let text = String::from_utf8_lossy(&export_pdf_frames(&grouped).unwrap()).into_owned();
        assert!(
            text.contains("/Count 2"),
            "two frames in a group, two pages"
        );
        grouped
            .apply(Command::AddNode {
                parent: sheets[1],
                index: 1,
                node: Box::new(chitrakar_doc::Node::artboard("inner", 30.0, 20.0, None)),
            })
            .unwrap();
        let text = String::from_utf8_lossy(&export_pdf_frames(&grouped).unwrap()).into_owned();
        assert!(
            text.contains("/Count 3") && text.contains("/MediaBox [0 0 30.000 20.000]"),
            "and a frame in a frame is a page of its own"
        );
        // A document with no frames is the one page it always was.
        let plain = Document::new(40, 30, chitrakar_color::ColorMode::Rgb);
        let one = export_pdf_frames(&plain).unwrap();
        assert!(String::from_utf8_lossy(&one).contains("/Count 1"));
    }

    /// The frames of a file, drawn: each page is its frame and what is on
    /// it, and nothing of the document around it. Self-skips without `gs`.
    #[test]
    fn ghostscript_draws_each_frame_as_its_own_page() {
        if std::process::Command::new("gs")
            .arg("--version")
            .output()
            .is_err()
        {
            eprintln!("skipped: no ghostscript");
            return;
        }
        let mut doc = Document::new(300, 200, chitrakar_color::ColorMode::Rgb);
        for (i, (x, color)) in [(10.0, RED), (140.0, BLUE)].into_iter().enumerate() {
            let frame = add(
                &mut doc,
                chitrakar_doc::Node::artboard(
                    &format!("sheet {i}"),
                    100.0,
                    80.0,
                    Some(chitrakar_color::AuthoredColor::Srgb {
                        r: 1.0,
                        g: 1.0,
                        b: 1.0,
                        a: 1.0,
                    }),
                ),
                [x, 20.0],
            );
            doc.apply(Command::AddNode {
                parent: frame,
                index: 0,
                node: Box::new(shape(
                    "mark",
                    VectorShape::Rect {
                        width: 40.0,
                        height: 40.0,
                        radius: 0.0,
                    },
                    Some(color),
                )),
            })
            .unwrap();
        }
        let pdf = export_pdf_frames(&doc).unwrap();
        let dir = std::env::temp_dir().join(format!("chitrakar-frames-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pdf_path = dir.join("book.pdf");
        std::fs::write(&pdf_path, &pdf).unwrap();
        let status = std::process::Command::new("gs")
            .args([
                "-q",
                "-dNOPAUSE",
                "-dBATCH",
                "-dSAFER",
                "-sDEVICE=png16m",
                "-r72",
            ])
            .arg(format!("-sOutputFile={}", dir.join("page%d.png").display()))
            .arg(&pdf_path)
            .status()
            .unwrap();
        assert!(status.success(), "ghostscript accepted the file");
        for (n, want) in [(1, [255u8, 0, 0]), (2, [0, 0, 255])] {
            let drawn =
                crate::decode(&std::fs::read(dir.join(format!("page{n}.png"))).unwrap()).unwrap();
            assert_eq!(
                (drawn.width, drawn.height),
                (100, 80),
                "page {n} is the frame's own size"
            );
            let at = |x: usize, y: usize| &drawn.rgba8[(y * 100 + x) * 4..(y * 100 + x) * 4 + 3];
            assert_eq!(at(20, 20), &want, "page {n} carries its own mark");
            assert_eq!(
                at(80, 60),
                &[255, 255, 255],
                "and the frame's ground where it has none"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A page for the press: carried past its trim by the bleed — live
    /// vectors and what goes as pixels alike — cut at the bleed, marked at
    /// its corners in the slug beyond, and its trim and bleed said in its
    /// boxes. Without marks it is the bleed and no slug; asked for
    /// nothing, the page it always was.
    #[test]
    fn a_page_for_the_press_bleeds_and_is_marked_where_to_cut() {
        if std::process::Command::new("gs")
            .arg("--version")
            .output()
            .is_err()
        {
            eprintln!("skipped: no ghostscript");
            return;
        }
        let mut doc = Document::new(100, 60, chitrakar_color::ColorMode::Rgb);
        doc.meta.dpi = 72.0;
        // A ground that runs twenty past every edge, and a blur over the
        // lot so the page goes as pixels too.
        add(
            &mut doc,
            shape(
                "ground",
                VectorShape::Rect {
                    width: 140.0,
                    height: 100.0,
                    radius: 0.0,
                },
                Some(RED),
            ),
            [-20.0, -20.0],
        );
        // A soft dab across the right edge, which goes as pixels.
        let mut dab = shaded("dab");
        if let NodeKind::Paint { strokes } = &mut dab.kind {
            strokes[0].points = vec![[100.0, 30.0]];
            strokes[0].radii = vec![16.0];
            strokes[0].color = BLUE;
        }
        add(&mut doc, dab, [0.0, 0.0]);
        let drawn = |marks: PrintMarks, name: &str| {
            let pdf = export_pdf_document_marked(&doc, marks).unwrap();
            let dir =
                std::env::temp_dir().join(format!("chitrakar-press-{}-{name}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("p.pdf"), &pdf).unwrap();
            let ok = std::process::Command::new("gs")
                .args([
                    "-q",
                    "-dNOPAUSE",
                    "-dBATCH",
                    "-dSAFER",
                    "-sDEVICE=png16m",
                    "-r72",
                ])
                .arg(format!("-sOutputFile={}", dir.join("p.png").display()))
                .arg(dir.join("p.pdf"))
                .status()
                .unwrap()
                .success();
            assert!(ok, "ghostscript reads it");
            let png = crate::decode(&std::fs::read(dir.join("p.png")).unwrap()).unwrap();
            let _ = std::fs::remove_dir_all(&dir);
            (String::from_utf8_lossy(&pdf).into_owned(), png)
        };
        let px = |png: &crate::SourceImage, x: u32, y: u32| {
            let i = ((y * png.width + x) * 4) as usize;
            [png.rgba8[i], png.rgba8[i + 1], png.rgba8[i + 2]]
        };
        let (text, plain) = drawn(PrintMarks::default(), "plain");
        assert_eq!(
            (plain.width, plain.height),
            (100, 60),
            "asked for nothing, the page it was"
        );
        assert!(!text.contains("/TrimBox"));
        // A bleed of nine and marks: the slug is eighteen beyond that.
        let (text, marked) = drawn(
            PrintMarks {
                bleed: 9.0,
                crop_marks: true,
                ..PrintMarks::default()
            },
            "marked",
        );
        let margin = 9 + 18;
        assert_eq!(
            (marked.width, marked.height),
            (100 + 2 * margin, 60 + 2 * margin),
            "the sheet is the trim, the bleed and the slug"
        );
        assert!(
            text.contains("/TrimBox [27.000 27.000 127.000 87.000]")
                && text.contains("/BleedBox [18.000 18.000 136.000 96.000]"),
            "where to cut and how far it runs past it"
        );
        let m = margin;
        assert_eq!(
            px(&marked, m - 4, m + 30),
            [255, 0, 0],
            "the ground runs into the bleed"
        );
        assert_eq!(px(&marked, m + 50, m - 4), [255, 0, 0], "on every side");
        let past = px(&marked, m + 100 + 3, m + 30);
        assert!(
            past[2] > 200 && past[0] < 100,
            "and what goes as pixels runs into it too: {past:?}"
        );
        assert_eq!(
            px(&marked, m - 12, m + 30),
            [255, 255, 255],
            "and is cut where the bleed ends"
        );
        // The top-left corner's two marks, on the lines of the trim, past
        // the bleed, and nothing on the trim's corner itself.
        let dark = |p: [u8; 3]| p.iter().all(|c| *c < 128);
        assert!(
            dark(px(&marked, m - 9 - 3 - 6, m)),
            "a mark along the top edge's line"
        );
        assert!(
            dark(px(&marked, m, m - 9 - 3 - 6)),
            "and one along the left edge's"
        );
        assert!(
            !dark(px(&marked, m - 9 - 1, m - 9 - 1)),
            "not across the bleed's corner"
        );
        // A bleed and no marks: no slug.
        let (_, bled) = drawn(
            PrintMarks {
                bleed: 9.0,
                crop_marks: false,
                ..PrintMarks::default()
            },
            "bled",
        );
        assert_eq!((bled.width, bled.height), (118, 78));
        assert_eq!(px(&bled, 4, 30), [255, 0, 0]);
    }

    /// A frame's page bleeds what is in the frame: the frame reaches out
    /// by the bleed for its page, its layers staying where they were, so
    /// the ground under its artwork, its own colour, and what goes as
    /// pixels all run on past the trim — and only what is in that frame.
    /// A frame over the whole page reaches out by the bleed for the whole
    /// page printed, on the sides it meets the page's edge, and its layers
    /// stay where they were on the page; a frame inside the page is left.
    /// A frame pulled a little past the page's edge grows to the bleed's
    /// edge as one on it does; one already past the bleed is left as it
    /// is. Only one exactly on the edge grew, and a frame ten pixels past
    /// it left a white band in the bleed.
    #[test]
    fn a_frame_past_the_pages_edge_bleeds_to_the_bleeds_edge() {
        let mut doc = Document::new(300, 200, chitrakar_color::ColorMode::Rgb);
        let past = add(
            &mut doc,
            chitrakar_doc::Node::artboard("past", 320.0, 220.0, None),
            [-10.0, -10.0],
        );
        let far = add(
            &mut doc,
            chitrakar_doc::Node::artboard("far", 340.0, 240.0, None),
            [-20.0, -20.0],
        );
        let bled = bled_frames(&doc, 15.0).unwrap();
        let reach = |id| {
            let n = bled.node(id).unwrap();
            let NodeKind::Artboard { width, height, .. } = n.kind else {
                panic!()
            };
            [
                n.transform.e,
                n.transform.f,
                n.transform.e + width,
                n.transform.f + height,
            ]
        };
        let [x0, y0, x1, y1] = reach(past);
        assert!(
            (x0 + 15.0).abs() < 1e-3 && (y0 + 15.0).abs() < 1e-3,
            "to the bleed's edge: {x0}, {y0}"
        );
        assert!(
            (x1 - 315.0).abs() < 1e-3 && (y1 - 215.0).abs() < 1e-3,
            "{x1}, {y1}"
        );
        assert_eq!(reach(far), [-20.0, -20.0, 320.0, 220.0], "already past it");
    }

    #[test]
    fn a_frame_at_the_pages_edge_bleeds_with_the_page() {
        let mut doc = Document::new(300, 200, chitrakar_color::ColorMode::Rgb);
        let full = add(
            &mut doc,
            chitrakar_doc::Node::artboard("card", 300.0, 200.0, None),
            [0.0, 0.0],
        );
        let corner = VectorShape::Rect {
            width: 10.0,
            height: 10.0,
            radius: 0.0,
        };
        doc.apply(Command::AddNode {
            parent: full,
            index: 0,
            node: Box::new(shape("corner", corner, Some(BLUE))),
        })
        .unwrap();
        let inner = add(
            &mut doc,
            chitrakar_doc::Node::artboard("inside", 50.0, 40.0, None),
            [100.0, 80.0],
        );
        let bled = bled_frames(&doc, 9.0).unwrap();
        let NodeKind::Artboard { width, height, .. } = bled.node(full).unwrap().kind else {
            panic!()
        };
        assert_eq!((width, height), (318.0, 218.0));
        let t = bled.node(full).unwrap().transform;
        assert_eq!((t.e, t.f), (-9.0, -9.0));
        let kid = bled.children_of(full).unwrap()[0];
        let k = bled.node(kid).unwrap().transform;
        assert_eq!(
            (k.e + t.e, k.f + t.f),
            (0.0, 0.0),
            "the layer stays where it was"
        );
        assert_eq!(
            bled.node(inner).unwrap(),
            doc.node(inner).unwrap(),
            "a frame inside the page is left"
        );
        // A layer's mask is in the frame's space, and is taken along.
        let masked = shape(
            "faded",
            VectorShape::Rect {
                width: 100.0,
                height: 100.0,
                radius: 0.0,
            },
            Some(BLUE),
        );
        doc.apply(Command::AddNode {
            parent: full,
            index: 1,
            node: Box::new(masked),
        })
        .unwrap();
        let faded = doc.children_of(full).unwrap()[1];
        doc.apply(Command::SetMask {
            id: faded,
            mask: Some(Box::new(chitrakar_doc::Mask {
                kind: chitrakar_doc::MaskKind::Gradient {
                    radial: false,
                    from: [10.0, 10.0],
                    to: [60.0, 10.0],
                },
                invert: false,
                feather: 0.0,
            })),
        })
        .unwrap();
        let bled = bled_frames(&doc, 9.0).unwrap();
        let Some(chitrakar_doc::MaskKind::Gradient { from, to, .. }) = bled
            .node(faded)
            .unwrap()
            .mask
            .as_ref()
            .map(|m| m.kind.clone())
        else {
            panic!("the mask is kept")
        };
        assert_eq!((from, to), ([19.0, 19.0], [69.0, 19.0]));
        // A frame a live copy follows is left alone.
        let mut copied = doc.clone();
        let root = copied.root();
        copied
            .apply(Command::AddNode {
                parent: root,
                index: 2,
                node: Box::new(chitrakar_doc::Node::instance("copy", full)),
            })
            .unwrap();
        let bled = bled_frames(&copied, 9.0).unwrap();
        assert_eq!(bled.node(full).unwrap(), copied.node(full).unwrap());
    }

    /// A frame grown for its bleed leaves its page as it was inside the
    /// trim, a layer's mask and all. On a frame's own page the layers
    /// were moved on and their masks were not, and a panel's photograph
    /// was cut a bleed's width short on the right and at the foot.
    #[test]
    fn a_frame_grown_for_its_bleed_keeps_its_masks_where_they_were() {
        let mut doc = Document::new(200, 160, chitrakar_color::ColorMode::Rgb);
        let frame = add(
            &mut doc,
            chitrakar_doc::Node::artboard("panel", 100.0, 80.0, None),
            [40.0, 30.0],
        );
        doc.apply(Command::AddNode {
            parent: frame,
            index: 0,
            node: Box::new(shape(
                "photo",
                VectorShape::Rect {
                    width: 140.0,
                    height: 120.0,
                    radius: 0.0,
                },
                Some(RED),
            )),
        })
        .unwrap();
        let photo = doc.children_of(frame).unwrap()[0];
        doc.apply(Command::SetTransform {
            id: photo,
            transform: Transform::translation(-20.0, -20.0),
        })
        .unwrap();
        // Shown only over its left part, by a mask in the frame's space.
        doc.apply(Command::SetMask {
            id: photo,
            mask: Some(Box::new(chitrakar_doc::Mask {
                kind: chitrakar_doc::MaskKind::Gradient {
                    radial: false,
                    from: [50.0, 0.0],
                    to: [51.0, 0.0],
                },
                invert: false,
                feather: 0.0,
            })),
        })
        .unwrap();
        let before = chitrakar_render::render(&doc).unwrap();
        let mut grown = doc.clone();
        grow_frame(&mut grown, frame, [9.0, 9.0, 9.0, 9.0]).unwrap();
        let after = chitrakar_render::render(&grown).unwrap();
        for y in 30..110 {
            for x in 40..140 {
                let (a, b) = (before.get(x, y), after.get(x, y));
                assert!(
                    (a.r - b.r).abs() < 1e-3 && (a.a - b.a).abs() < 1e-3,
                    "inside the trim at {x},{y}: {a:?} became {b:?}"
                );
            }
        }
        // And it does show, where the mask has it.
        assert!(after.get(60, 60).a > 0.99 && after.get(120, 60).a < 0.01);
    }

    #[test]
    fn a_frames_page_bleeds_what_is_in_the_frame() {
        if std::process::Command::new("gs")
            .arg("--version")
            .output()
            .is_err()
        {
            eprintln!("skipped: no ghostscript");
            return;
        }
        let colour = |r: f32, g: f32, b: f32| AuthoredColor::Srgb { r, g, b, a: 1.0 };
        let mut doc = Document::new(300, 200, chitrakar_color::ColorMode::Rgb);
        doc.meta.dpi = 72.0;
        let into = |doc: &mut Document, frame: NodeId, node: chitrakar_doc::Node, at: [f32; 2]| {
            let index = doc.children_of(frame).unwrap().len();
            doc.apply(Command::AddNode {
                parent: frame,
                index,
                node: Box::new(node),
            })
            .unwrap();
            let id = doc.children_of(frame).unwrap()[index];
            doc.apply(Command::SetTransform {
                id,
                transform: Transform::translation(at[0], at[1]),
            })
            .unwrap();
        };
        // The first frame: a red ground running twenty past it, a blue
        // corner mark to say nothing moved, and a soft dab over its right
        // edge, which goes as pixels.
        let first = add(
            &mut doc,
            chitrakar_doc::Node::artboard("one", 100.0, 80.0, Some(colour(1.0, 1.0, 1.0))),
            [10.0, 20.0],
        );
        let ground = VectorShape::Rect {
            width: 140.0,
            height: 120.0,
            radius: 0.0,
        };
        into(
            &mut doc,
            first,
            shape("ground", ground, Some(RED)),
            [-20.0, -20.0],
        );
        let corner = VectorShape::Rect {
            width: 10.0,
            height: 10.0,
            radius: 0.0,
        };
        into(
            &mut doc,
            first,
            shape("corner", corner, Some(BLUE)),
            [0.0, 0.0],
        );
        let mut dab = shaded("dab");
        if let NodeKind::Paint { strokes } = &mut dab.kind {
            strokes[0].points = vec![[100.0, 40.0]];
            strokes[0].radii = vec![16.0];
            strokes[0].color = colour(0.0, 1.0, 0.0);
        }
        into(&mut doc, first, dab, [0.0, 0.0]);
        // The second: its own colour and nothing in it, beside a black
        // block on the page that is not in it.
        add(
            &mut doc,
            chitrakar_doc::Node::artboard("two", 100.0, 80.0, Some(colour(1.0, 1.0, 0.0))),
            [160.0, 20.0],
        );
        let block = VectorShape::Rect {
            width: 10.0,
            height: 80.0,
            radius: 0.0,
        };
        add(
            &mut doc,
            shape("block", block, Some(colour(0.0, 0.0, 0.0))),
            [148.0, 20.0],
        );

        let pdf = export_pdf_frames_marked(
            &doc,
            PrintMarks {
                bleed: 9.0,
                crop_marks: false,
                ..PrintMarks::default()
            },
        )
        .unwrap();
        let dir =
            std::env::temp_dir().join(format!("chitrakar-frame-bleed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("book.pdf"), &pdf).unwrap();
        let ok = std::process::Command::new("gs")
            .args([
                "-q",
                "-dNOPAUSE",
                "-dBATCH",
                "-dSAFER",
                "-sDEVICE=png16m",
                "-r72",
            ])
            .arg(format!("-sOutputFile={}", dir.join("page%d.png").display()))
            .arg(dir.join("book.pdf"))
            .status()
            .unwrap()
            .success();
        assert!(ok, "ghostscript reads it");
        let page = |n: u32| {
            crate::decode(&std::fs::read(dir.join(format!("page{n}.png"))).unwrap()).unwrap()
        };
        let (one, two) = (page(1), page(2));
        let _ = std::fs::remove_dir_all(&dir);
        let px = |png: &crate::SourceImage, x: u32, y: u32| {
            let i = ((y * png.width + x) * 4) as usize;
            [png.rgba8[i], png.rgba8[i + 1], png.rgba8[i + 2]]
        };
        assert_eq!((one.width, one.height), (118, 98), "the trim and the bleed");
        assert_eq!(
            px(&one, 9 + 3, 9 + 3),
            [0, 0, 255],
            "the corner where it was"
        );
        assert_eq!(
            px(&one, 9 + 14, 9 + 3),
            [255, 0, 0],
            "and the ground beside it"
        );
        assert_eq!(
            px(&one, 4, 40),
            [255, 0, 0],
            "the ground runs into the bleed"
        );
        assert_eq!(px(&one, 50, 4), [255, 0, 0], "on every side");
        let past = px(&one, 9 + 100 + 4, 9 + 40);
        assert!(
            past[1] > 200 && past[0] < 100,
            "and the pixels run on past the trim too: {past:?}"
        );
        assert_eq!((two.width, two.height), (118, 98));
        assert_eq!(
            px(&two, 50, 4),
            [255, 255, 0],
            "a frame's own colour bleeds"
        );
        assert_eq!(
            px(&two, 4, 40),
            [255, 255, 0],
            "and the block beside it on the page, not in it, does not"
        );
    }

    /// A clone layer goes into a PDF as what it lays.
    ///
    /// It paints with what is under it, so it has no picture of its own —
    /// and it was being placed as if it had: it joined the run of layers
    /// that go over as pixels and was rendered with only that run shown,
    /// which left it nothing under it to lift and so nothing to lay. The
    /// retouching went missing from every PDF of a retouched page while
    /// the file read perfectly well. It now goes the way an adjustment
    /// and a filter do, flattening what is under it into the picture it
    /// is part of, and a reader that is not us draws the lifted patch
    /// where it was laid.
    #[test]
    fn a_clone_layer_goes_over_as_what_it_lays() {
        let srgb = |r, g, b| AuthoredColor::Srgb { r, g, b, a: 1.0 };
        let mut doc = Document::new(60, 40, chitrakar_color::ColorMode::Rgb);
        add(
            &mut doc,
            shape(
                "ground",
                VectorShape::Rect {
                    width: 60.0,
                    height: 40.0,
                    radius: 0.0,
                },
                Some(srgb(0.9, 0.9, 0.85)),
            ),
            [0.0, 0.0],
        );
        add(
            &mut doc,
            shape(
                "patch",
                VectorShape::Rect {
                    width: 14.0,
                    height: 30.0,
                    radius: 0.0,
                },
                Some(srgb(0.85, 0.1, 0.1)),
            ),
            [4.0, 5.0],
        );
        let clone = add(
            &mut doc,
            chitrakar_doc::Node::clone_layer("retouch"),
            [0.0, 0.0],
        );
        doc.apply(Command::AddStroke {
            id: clone,
            index: 0,
            on_mask: false,
            stroke: Box::new(chitrakar_doc::PaintStroke {
                points: vec![[42.0, 20.0]],
                radii: vec![7.0],
                color: srgb(0.0, 0.0, 0.0),
                softness: 0.0,
                opacity: 1.0,
                erase: false,
                source: [-31.0, 0.0],
                heal: false,
                clip: None,
            }),
        })
        .unwrap();
        let ours = chitrakar_render::render(&doc).unwrap();
        let red = ours.get(42, 20).to_srgb8();
        assert!(red[0] > 200 && red[1] < 60, "the page has it ({red:?})");

        let pdf = export_pdf_document(&doc).unwrap();
        let Some(drawn) = rasterized(&pdf, (60, 40)) else {
            eprintln!("skipped: no ghostscript");
            return;
        };
        let at = |x: usize, y: usize| &drawn.rgba8[(y * 60 + x) * 4..(y * 60 + x) * 4 + 3];
        for (x, y) in [(42usize, 20usize), (40, 18), (44, 23)] {
            let want = ours.get(x as u32, y as u32).to_srgb8();
            let got = at(x, y);
            assert!(
                (0..3).all(|c| (got[c] as i32 - want[c] as i32).abs() <= 4),
                "the file has it too at {x},{y}: {got:?} against {want:?}"
            );
        }
        // And the patch it lifted from is still there, untouched.
        let got = at(10, 20);
        assert!(got[0] > 200 && got[1] < 60, "and what it lifted ({got:?})");

        // And a copy of it, somewhere else on the page: a copy of a
        // clone lifts where the copy stands, so it is the same case again
        // and went missing the same way — it is not a clone layer by kind,
        // so a rule reading the kind alone would miss it.
        let copy = add(
            &mut doc,
            chitrakar_doc::Node::instance("again", clone),
            [0.0, 0.0],
        );
        doc.apply(Command::SetTransform {
            id: copy,
            transform: Transform::translation(0.0, 12.0),
        })
        .unwrap();
        let ours = chitrakar_render::render(&doc).unwrap();
        let again = ours.get(42, 32).to_srgb8();
        assert!(
            again[0] > 200 && again[1] < 60,
            "the page has the copy ({again:?})"
        );
        let pdf = export_pdf_document(&doc).unwrap();
        let drawn = rasterized(&pdf, (60, 40)).unwrap();
        let at = |x: usize, y: usize| &drawn.rgba8[(y * 60 + x) * 4..(y * 60 + x) * 4 + 3];
        for (what, x, y) in [
            ("the clone", 42usize, 20usize),
            ("its copy", 42, 32),
            ("the patch under both", 10, 20),
        ] {
            let want = ours.get(x as u32, y as u32).to_srgb8();
            let got = at(x, y);
            assert!(
                (0..3).all(|c| (got[c] as i32 - want[c] as i32).abs() <= 4),
                "{what}: the file has {got:?} where the page has {want:?}"
            );
        }
    }

    /// A blended layer's bevel is lit onto it before the blend, as on the
    /// page: the layer and the bevel go in a group of their own, drawn
    /// plainly, and the group is what is blended. Each blended by itself,
    /// a Multiply layer's highlight came to nothing.
    #[test]
    fn a_blended_layers_bevel_is_lit_before_the_blend() {
        let rgb = |r: f32, g: f32, b: f32| AuthoredColor::Srgb { r, g, b, a: 1.0 };
        let mut doc = Document::new(60, 40, chitrakar_color::ColorMode::Rgb);
        let square = |w: f32, h: f32| VectorShape::Rect {
            width: w,
            height: h,
            radius: 0.0,
        };
        add(
            &mut doc,
            shape("grey", square(60.0, 40.0), Some(rgb(0.5, 0.5, 0.5))),
            [0.0, 0.0],
        );
        let id = add(
            &mut doc,
            shape("orange", square(30.0, 20.0), Some(rgb(1.0, 0.5, 0.1))),
            [15.0, 10.0],
        );
        doc.apply(Command::SetBlendMode {
            id,
            blend: BlendMode::Multiply,
        })
        .unwrap();
        doc.apply(Command::SetEffects {
            id,
            effects: vec![chitrakar_doc::Effect::Bevel {
                size: 4.0,
                depth: 1.0,
                lx: -1.0,
                ly: -1.0,
                altitude: 30.0,
                highlight: rgb(1.0, 1.0, 1.0),
                shadow: rgb(0.0, 0.0, 0.0),
                opacity: 1.0,
            }],
        })
        .unwrap();
        let pdf = export_pdf_document(&doc).unwrap();
        if let Ok(to) = std::env::var("CHITRAKAR_WRITE_LIT_PDF") {
            std::fs::write(to, &pdf).unwrap();
        }
        let text = String::from_utf8_lossy(&pdf);
        // Multiply is said once, for the group, and the group is isolated.
        assert_eq!(text.matches("/BM /Multiply").count(), 1, "one Multiply");
        assert!(text.contains("/Group << /S /Transparency /I true"));
        let Some(drawn) = rasterized(&pdf, (60, 40)) else {
            eprintln!("skipped: no ghostscript");
            return;
        };
        // Lit edges lighter than the flat top, the shaded one darker, as
        // on the page; how much differs where a reader mixes a half-seen
        // shade in the file's colours rather than in light.
        let sum = |x: usize, y: usize| -> i32 {
            drawn.rgba8[(y * 60 + x) * 4..(y * 60 + x) * 4 + 3]
                .iter()
                .map(|&c| c as i32)
                .sum()
        };
        let flat = sum(30, 20);
        for (x, y) in [(16usize, 25usize), (30, 11)] {
            assert!(
                sum(x, y) > flat + 30,
                "lit at {x},{y}: {} against {flat}",
                sum(x, y)
            );
        }
        assert!(
            sum(44, 25) < flat - 30,
            "shaded: {} against {flat}",
            sum(44, 25)
        );
    }

    /// Hand a PDF to Ghostscript and get back what it drew, or nothing
    /// when the machine has no Ghostscript to hand it to.
    fn rasterized(pdf: &[u8], size: (u32, u32)) -> Option<crate::SourceImage> {
        if std::process::Command::new("gs")
            .arg("--version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| !s.success())
            .unwrap_or(true)
        {
            return None;
        }
        let dir = std::env::temp_dir().join(format!(
            "chitrakar-ink-{}-{:p}",
            std::process::id(),
            pdf.as_ptr()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (src, out) = (dir.join("page.pdf"), dir.join("page.png"));
        std::fs::write(&src, pdf).unwrap();
        // A pixel to the point, which is what the MediaBox is written in.
        let ran = std::process::Command::new("gs")
            .args([
                "-q",
                "-dNOPAUSE",
                "-dBATCH",
                "-dSAFER",
                "-sDEVICE=png16m",
                "-r72",
                "-dGraphicsAlphaBits=4",
                "-dTextAlphaBits=4",
            ])
            .arg(format!("-sOutputFile={}", out.display()))
            .arg(&src)
            .status()
            .unwrap();
        assert!(ran.success(), "ghostscript accepted the file");
        let drawn = crate::decode(&std::fs::read(&out).unwrap()).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!((drawn.width, drawn.height), size);
        Some(drawn)
    }

    /// The text in a PDF lands where the engine sets it.
    ///
    /// A PDF's text is live — an embedded face, a glyph at a time, each
    /// with a matrix of its own — and everything asserted about it so far
    /// is either the string reading back out or the right operators being
    /// present. Neither says where a glyph *landed*. The interiors
    /// reading cannot help: a glyph's stem is a pixel or two across, so
    /// it is all edge and nothing inside, and a page-wide mean would not
    /// notice a line of type moved two pixels along.
    ///
    /// So this asks the one question that survives two rasterizers
    /// hinting and antialiasing their own way: where the ink *is*. The
    /// page is drawn twice on each side, once with the text and once with
    /// it hidden; what the text put down is the difference; and the two
    /// are held to the same centre of mass — over the line, and over each
    /// half of it, so that a glyph moved inside the line is caught too —
    /// and to the same extent.
    #[test]
    fn the_pdf_sets_text_where_the_engine_sets_it() {
        let (w, h) = (200u32, 48u32);
        let page = |showing: bool| {
            let mut doc = Document::new(w, h, chitrakar_color::ColorMode::Rgb);
            // A band for the line to sit on, so what is measured is ink
            // landing on something rather than ink against bare paper.
            add(
                &mut doc,
                shape(
                    "band",
                    VectorShape::Rect {
                        width: 200.0,
                        height: 22.0,
                        radius: 0.0,
                    },
                    Some(AuthoredColor::Srgb {
                        r: 0.9,
                        g: 0.88,
                        b: 0.8,
                        a: 1.0,
                    }),
                ),
                [0.0, 14.0],
            );
            // Long enough to have kerning pairs, ascenders and
            // descenders in it, which is what puts a glyph somewhere a
            // sloppy matrix would not.
            let words = add(
                &mut doc,
                chitrakar_doc::Node::text(
                    "line",
                    chitrakar_doc::TextSpec::new("Hamburgefonstiv", 18.0, BLUE),
                ),
                [11.0, 15.0],
            );
            if !showing {
                doc.apply(Command::SetVisible {
                    id: words,
                    visible: false,
                })
                .unwrap();
            }
            doc
        };
        // What the line put down: how far each pixel moved when the text
        // was added, on each side.
        let ink = |a: &[u8], b: &[u8]| -> Vec<f64> {
            (0..(w * h) as usize)
                .map(|i| {
                    (0..3)
                        .map(|c| (a[i * 4 + c] as i32 - b[i * 4 + c] as i32).unsigned_abs())
                        .max()
                        .unwrap() as f64
                })
                .collect()
        };
        // Ink, its centre of mass and its extent over a stretch of
        // columns. Under eight levels is the tail of an antialiased edge,
        // and is left to it.
        let read = |v: &[f64], from: u32, to: u32| {
            let (mut mass, mut mx, mut my) = (0.0f64, 0.0f64, 0.0f64);
            let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0u32, 0u32);
            for y in 0..h {
                for x in from..to {
                    let d = v[(y * w + x) as usize];
                    if d < 8.0 {
                        continue;
                    }
                    mass += d;
                    mx += d * x as f64;
                    my += d * y as f64;
                    x0 = x0.min(x);
                    y0 = y0.min(y);
                    x1 = x1.max(x);
                    y1 = y1.max(y);
                }
            }
            (mass, mx / mass, my / mass, x0, y0, x1, y1)
        };
        // Quarters of the line, found from where the ink actually is
        // rather than from the page: a glyph moved inside the line is
        // averaged away by the whole of it, and the more stretches this
        // is read over the less room there is for one to hide in.
        let bands = |x0: u32, x1: u32| -> Vec<(u32, u32, String)> {
            let span = x1 - x0;
            (0..4)
                .map(|i| {
                    (
                        x0 + i * span / 4,
                        x0 + (i + 1) * span / 4,
                        format!("quarter {}", i + 1),
                    )
                })
                .chain([(x0, x1, "the line".to_string())])
                .collect()
        };

        let Some(with) = rasterized(&export_pdf_document(&page(true)).unwrap(), (w, h)) else {
            eprintln!("skipped: no ghostscript");
            return;
        };
        let without = rasterized(&export_pdf_document(&page(false)).unwrap(), (w, h)).unwrap();
        let theirs = ink(&with.rgba8, &without.rgba8);
        let mine = ink(
            &chitrakar_render::render(&page(true)).unwrap().to_srgb8(),
            &chitrakar_render::render(&page(false)).unwrap().to_srgb8(),
        );
        let all = read(&mine, 0, w);
        {
            for (from, to, what) in bands(all.3, all.5 + 1) {
                let (a, b) = (read(&theirs, from, to), read(&mine, from, to));
                let where_ = what;
                assert!(
                    a.0 > 4000.0 && b.0 > 4000.0,
                    "{where_}: there is ink to weigh ({} against {})",
                    a.0,
                    b.0
                );
                // The coarse half. A pixel of slack in the middle and one
                // in the extent: a rasterizer that darkens stems moves
                // the weight about inside a glyph without moving the
                // glyph, and reaches a row further out at the faint end
                // of an edge.
                assert!(
                    (a.1 - b.1).abs() < 1.0 && (a.2 - b.2).abs() < 1.0,
                    "{where_}: the ink has about the same centre ({:.2},{:.2}) \
                     against ({:.2},{:.2})",
                    a.1,
                    a.2,
                    b.1,
                    b.2
                );
                assert!(
                    a.3.abs_diff(b.3) <= 1
                        && a.4.abs_diff(b.4) <= 1
                        && a.5.abs_diff(b.5) <= 1
                        && a.6.abs_diff(b.6) <= 1,
                    "{where_}: and about the same extent {:?} against {:?}",
                    (a.3, a.4, a.5, a.6),
                    (b.3, b.4, b.5, b.6)
                );
                // A face set at the wrong size lays down a different
                // quantity of ink even where it starts in the right
                // place.
                assert!(
                    (a.0 - b.0).abs() < 0.3 * b.0,
                    "{where_}: and about as much of it ({} against {})",
                    a.0,
                    b.0
                );
            }
        }
    }

    /// Ghostscript, when it is installed, rasterizes the file; the page it
    /// draws is the page the engine draws. Self-skips without `gs`.
    #[test]
    fn ghostscript_draws_the_same_page_the_engine_does() {
        if std::process::Command::new("gs")
            .arg("--version")
            .output()
            .is_err()
        {
            eprintln!("skipped: no ghostscript");
            return;
        }
        let doc = everything();
        let pdf = export_pdf_document(&doc).unwrap();
        let dir = std::env::temp_dir().join(format!("chitrakar-pdf-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (pdf_path, png_path) = (dir.join("page.pdf"), dir.join("page.png"));
        std::fs::write(&pdf_path, &pdf).unwrap();
        let status = std::process::Command::new("gs")
            .args([
                "-q",
                "-dNOPAUSE",
                "-dBATCH",
                "-dSAFER",
                "-sDEVICE=png16m",
                "-r72",
                "-dGraphicsAlphaBits=4",
                "-dTextAlphaBits=4",
            ])
            .arg(format!("-sOutputFile={}", png_path.display()))
            .arg(&pdf_path)
            .status()
            .unwrap();
        assert!(status.success(), "ghostscript accepted the file");
        let drawn = crate::decode(&std::fs::read(&png_path).unwrap()).unwrap();
        assert_eq!((drawn.width, drawn.height), (120, 80));

        let ours = chitrakar_render::render(&doc).unwrap();
        let mut total = 0u64;
        for (i, px) in ours.pixels.iter().enumerate() {
            // Over white paper, as the page is.
            let over = |v: f32| chitrakar_color::linear_to_srgb((v + 1.0 - px.a).clamp(0.0, 1.0));
            let expect = [over(px.r), over(px.g), over(px.b)].map(|v| (v * 255.0).round() as i32);
            for (c, want) in expect.iter().enumerate() {
                total += (drawn.rgba8[i * 4 + c] as i32 - want).unsigned_abs() as u64;
            }
        }
        let mean = total as f64 / (ours.pixels.len() * 3) as f64;
        assert!(
            mean < 3.0,
            "mean channel difference {mean:.2} against the engine"
        );
        let at = |x: usize, y: usize| &drawn.rgba8[(y * 120 + x) * 4..(y * 120 + x) * 4 + 3];

        // Every layer's own interior, which is the sharp reading. The
        // mean above is coarse and gets coarser: every edge the two
        // rasterize their own way costs it a little, so it rises as the
        // page gains elements and the threshold has to be loosened to let
        // innocent additions through. What is *not* allowed to differ is
        // the inside of a shape, where neither has an edge to disagree
        // about and neither has a half-opaque layer to composite in a
        // space of its own — so each layer is drawn alone, its opaque
        // interior found, and only the points where the page shows that
        // layer's own colour unmixed are compared. The two readings are
        // complementary: the mean covers what is occluded and what is
        // half-opaque, which this leaves out, and this holds the rest to
        // four levels out of 255 however busy the page gets.
        let ids: Vec<chitrakar_doc::NodeId> = doc
            .nodes()
            .map(|(id, _)| *id)
            .filter(|id| *id != doc.root())
            .collect();
        // One exception, and it is about the reader rather than the
        // export: a raster enlarged is resampled, and no two readers use
        // the same kernel. It reaches past the picture, since a
        // transparent texel enlarged lets a little of an opaque
        // neighbour bleed into what is under it, so what is left out is
        // every point a raster *covers* rather than every point it
        // paints.
        let mut rastered = vec![false; 120 * 80];
        for &id in &ids {
            if !matches!(
                doc.node(id).unwrap().kind,
                chitrakar_doc::NodeKind::Raster(_)
            ) {
                continue;
            }
            if let Ok(chitrakar_render::Bounds::Rect(x0, y0, x1, y1)) =
                chitrakar_render::bounds_in_parent_space(&doc, id)
            {
                for y in (y0.floor().max(0.0) as usize)..=(y1.ceil().min(79.0) as usize) {
                    for x in (x0.floor().max(0.0) as usize)..=(x1.ceil().min(119.0) as usize) {
                        rastered[y * 120 + x] = true;
                    }
                }
            }
        }
        let (mut layers, mut points, mut off) = (0usize, 0usize, Vec::new());
        for id in ids {
            let mut alone = chitrakar_render::Surface::new(120, 80);
            chitrakar_render::render_showing_at(
                &doc,
                &mut alone,
                chitrakar_render::ClipRect {
                    x0: 0,
                    y0: 0,
                    x1: 120,
                    y1: 80,
                },
                chitrakar_doc::Transform::default(),
                chitrakar_render::Showing::Alone(id),
            )
            .unwrap();
            let mut here = 0usize;
            for y in 1..79u32 {
                for x in 1..119u32 {
                    let p = alone.get(x, y);
                    // Opaque, and the same as all eight of its
                    // neighbours: an inside rather than an edge.
                    let inside = p.a > 0.999
                        && (-1..=1i32).all(|dy| {
                            (-1..=1i32).all(|dx| {
                                let q = alone.get((x as i32 + dx) as u32, (y as i32 + dy) as u32);
                                q.a > 0.999
                                    && (q.r - p.r).abs() < 1e-4
                                    && (q.g - p.g).abs() < 1e-4
                                    && (q.b - p.b).abs() < 1e-4
                            })
                        });
                    if !inside || rastered[(y * 120 + x) as usize] {
                        continue;
                    }
                    // And the page shows that layer's own colour there,
                    // so nothing above it and nothing half-opaque under
                    // it has been mixed in.
                    let s = ours.get(x, y);
                    if s.a < 0.999
                        || (s.r - p.r).abs() > 1e-4
                        || (s.g - p.g).abs() > 1e-4
                        || (s.b - p.b).abs() > 1e-4
                    {
                        continue;
                    }
                    here += 1;
                    let want = [s.r, s.g, s.b]
                        .map(|v| (chitrakar_color::linear_to_srgb(v) * 255.0).round() as i32);
                    let got = at(x as usize, y as usize);
                    let bad = (0..3)
                        .map(|c| (got[c] as i32 - want[c]).unsigned_abs())
                        .max()
                        .unwrap();
                    if bad > 4 {
                        off.push((doc.node(id).unwrap().name.clone(), x, y, bad));
                    }
                }
            }
            if here > 0 {
                layers += 1;
                points += here;
            }
        }
        assert!(
            off.is_empty(),
            "inside a shape the reader draws the engine's colour: {} points off, first {:?}",
            off.len(),
            &off[..off.len().min(4)]
        );
        // And it looked at something: a filter that quietly stopped
        // finding interiors would pass this without reading a pixel.
        assert!(
            layers >= 5 && points >= 300,
            "the interiors of {layers} layers, {points} points, were compared"
        );

        // Spot checks, which reach where the interiors do not — a shape's
        // outermost pixel, and the paper beside it: inside the rect, the
        // ellipse's band and its middle, the hole in the compound path,
        // the image's two pixels.
        assert_eq!(at(30, 25), &[255, 0, 0], "rect");
        assert!(
            at(75, 8)[0] > 200 && at(75, 8)[2] < 60,
            "ellipse band lies outside its edge {:?}",
            at(75, 8)
        );
        assert!(
            at(75, 20)[2] > 200 && at(75, 20)[0] < 60,
            "ellipse middle is the fill {:?}",
            at(75, 20)
        );
        assert_eq!(at(25, 60), &[255, 255, 255], "the hole shows paper");
        assert!(
            at(85, 55)[1] > 200 && at(85, 55)[0] < 60,
            "image pixel {:?}",
            at(85, 55)
        );
        // (A reader asked to smooth a picture carries a little of the pixel
        // beside it in, its edge being as see-through there as it is solid.)
        assert!(
            at(95, 55).iter().all(|v| *v > 240),
            "its clear pixel shows paper {:?}",
            at(95, 55)
        );
        assert!(
            at(112, 28)[2] > 200 && at(112, 28)[0] < 60,
            "the line is squared off past its last point {:?}",
            at(112, 28)
        );
        assert_eq!(at(112, 31), &[255, 255, 255], "and stops there");
        assert_eq!(
            at(114, 3),
            &[255, 255, 255],
            "its corner is cut across, not carried out to a point"
        );
        assert!(
            at(108, 12)[2] > 200 && at(108, 12)[0] < 60,
            "the head is drawn where the line points {:?}",
            at(108, 12)
        );
        assert_eq!(
            at(104, 20),
            &[255, 255, 255],
            "and narrows to its tip rather than filling its box"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A reader can find the words: Ghostscript's text extractor reads
    /// How many glyphs a page's content shows: those of each line's array
    /// (`[<0041> -12 <0042>] TJ`) and those shown alone (`<0041> Tj`).
    fn letters_shown(content: &str) -> usize {
        content
            .lines()
            .filter(|l| l.ends_with(" TJ") || l.ends_with(" Tj"))
            .map(|l| l.matches('<').count())
            .sum()
    }

    /// A line is shown as one array, each letter where it was set to
    /// within what a reader rounds: the pen the file's widths leave,
    /// moved by what the array says.
    #[test]
    fn a_line_is_shown_as_one_array() {
        let mut doc = Document::new(300, 80, chitrakar_color::ColorMode::Rgb);
        let mut spec = chitrakar_doc::TextSpec::new("AVATAR to\nyou", 20.0, BLUE);
        spec.letter_spacing = 0.4;
        add(&mut doc, chitrakar_doc::Node::text("t", spec), [4.0, 4.0]);
        let content = content_of(&export_pdf_document(&doc).unwrap());
        assert_eq!(content.matches("] TJ").count(), 2, "one a line: {content}");
        assert_eq!(letters_shown(&content), 12, "{content}");
    }

    /// A block with style runs reaches the page as one text object per
    /// stretch, each choosing its own colour and face — still text, not
    /// a picture of it, so a reader can still select and search it.
    #[test]
    fn style_runs_reach_the_page_as_stretches_of_their_own() {
        let mut doc = Document::new(200, 60, chitrakar_color::ColorMode::Rgb);
        let mut spec = chitrakar_doc::TextSpec::new("one two", 20.0, BLUE);
        let mut run = chitrakar_doc::StyleRun::over(4, 7);
        run.fill = Some(RED);
        spec.runs = vec![run];
        add(&mut doc, chitrakar_doc::Node::text("t", spec), [4.0, 4.0]);
        let content = content_of(&export_pdf_document(&doc).unwrap());
        assert_eq!(
            content.matches("BT\n").count(),
            2,
            "one text object a stretch: {content}"
        );
        assert!(
            content.contains("0 0 1 rg") && content.contains("1 0 0 rg"),
            "each in its own colour: {content}"
        );
        // Seven letters shown across the two, none twice.
        assert_eq!(letters_shown(&content), 7, "{content}");
    }

    /// A bold no face can supply is drawn on the page the way the raster
    /// draws it: the glyphs filled and then stroked in the same colour,
    /// which is a page's own way of putting weight on an upright. A face
    /// that carries its own bold is just set in it.
    /// Every state a page saves it restores, in order.
    ///
    /// A layer's placement, clip and colours are set inside a `q`/`Q`
    /// pair so they end with the layer. A copy with layers of its own
    /// standing in left its pair by an early return past the `Q`, and its
    /// placement stayed on everything drawn after it — a file every
    /// reader would draw wrongly and none would complain about. The pages
    /// nobody wrote put their copies last, where a leak has nothing to
    /// land on, so this reads the stream itself.
    #[test]
    fn every_state_a_page_saves_it_restores() {
        for seed in 0..120u64 {
            let mut doc = chitrakar_doc::fixture::page(seed);
            // Something after everything, for a leak to land on.
            let root = doc.root();
            let at = doc.children_of(root).unwrap().len();
            add_at(&mut doc, at);
            let content = content_of(&export_pdf_document(&doc).unwrap());
            let mut depth = 0i32;
            for line in content.lines() {
                match line.trim() {
                    "q" => depth += 1,
                    "Q" => {
                        depth -= 1;
                        assert!(depth >= 0, "seed {seed}: a Q with no q");
                    }
                    _ => {}
                }
            }
            assert_eq!(
                depth, 0,
                "seed {seed}: {depth} states saved and never restored"
            );
        }
    }

    fn add_at(doc: &mut Document, at: usize) {
        let root = doc.root();
        let mut last = chitrakar_doc::Node::vector(
            "last",
            VectorShape::Rect {
                width: 4.0,
                height: 4.0,
                radius: 0.0,
            },
        );
        if let NodeKind::Vector { fill, .. } = &mut last.kind {
            *fill = Some(BLUE);
        }
        doc.apply(Command::AddNode {
            parent: root,
            index: at,
            node: Box::new(last),
        })
        .unwrap();
    }

    /// A regular stretch after a bold one is drawn. The text render mode
    /// is graphics state, not the text object's, and outlives `ET`, so a
    /// stretch that did not say its own mode was drawn in the one before
    /// it: when a bold was stroked, a word whose last letters were set
    /// regular came out heavy to the end, and with a bold's text set
    /// invisibly over its ink they would not come out at all.
    #[test]
    fn a_regular_stretch_after_a_bold_one_is_drawn() {
        let mut doc = Document::new(120, 40, chitrakar_color::ColorMode::Rgb);
        let mut spec = chitrakar_doc::TextSpec::new("Heavy", 20.0, BLUE);
        spec.bold = true;
        let mut run = chitrakar_doc::StyleRun::over(3, 5);
        run.bold = Some(false);
        spec.runs = vec![run];
        add(&mut doc, chitrakar_doc::Node::text("t", spec), [4.0, 4.0]);
        let content = content_of(&export_pdf_document(&doc).unwrap());
        let heavy = content
            .find("3 Tr")
            .expect("the bold stretch's text is invisible");
        assert!(
            content[heavy..].contains("0 Tr"),
            "and the regular one after it says it is not: {content}"
        );
    }

    /// A bold no face supplies goes as its ink drawn — outlines, not a
    /// picture of them — with the text set invisibly over it, and nothing
    /// stroked (see `heavy_run`).
    #[test]
    fn a_synthesized_bold_is_drawn_rather_than_faked_with_pixels() {
        let mut doc = Document::new(120, 40, chitrakar_color::ColorMode::Rgb);
        let mut spec = chitrakar_doc::TextSpec::new("Heavy", 20.0, BLUE);
        spec.bold = true;
        add(&mut doc, chitrakar_doc::Node::text("t", spec), [4.0, 4.0]);
        let content = content_of(&export_pdf_document(&doc).unwrap());
        assert!(
            content.contains("3 Tr") && content.contains(" c\n") && content.contains("h\nf\n"),
            "the text invisible and the outlines filled: {content}"
        );
        assert!(!content.contains("2 Tr"), "and nothing stroked: {content}");
        assert!(!content.contains("/Im"), "and no picture: {content}");
        // Still text, not a picture of text: the glyphs are shown.
        assert!(
            content.contains(" Tm [<") && letters_shown(&content) > 0,
            "{content}"
        );

        let mut doc = Document::new(120, 40, chitrakar_color::ColorMode::Rgb);
        chitrakar_render::text::register_font(
            "Press Test Bold",
            include_bytes!("../../../app/public/fonts/DejaVuSans-Bold.ttf").to_vec(),
        )
        .unwrap();
        chitrakar_render::text::register_font(
            "Press Test",
            include_bytes!("../../../app/public/fonts/DejaVuSansMono.ttf").to_vec(),
        )
        .unwrap();
        let mut spec = chitrakar_doc::TextSpec::new("Heavy", 20.0, BLUE);
        spec.font = "Press Test".into();
        spec.bold = true;
        add(&mut doc, chitrakar_doc::Node::text("t", spec), [4.0, 4.0]);
        let content = content_of(&export_pdf_document(&doc).unwrap());
        assert!(
            !content.contains("3 Tr"),
            "a real bold cut is set as itself: {content}"
        );
    }

    /// Ghostscript draws a bold no face supplies with the ink the page
    /// puts on it, faded once, and reads its words back.
    ///
    /// Stroked with PDF's round pen, the outline grew up and down as
    /// much as sideways, and ghostscript laid a fifth more ink than the
    /// page — at four times the page's resolution and at sixteen, so the
    /// pen and not the reader. And a faded one was darker at every edge,
    /// where the fill and the stroke over it were each faded and laid
    /// down twice.
    #[test]
    fn a_synthesized_bold_puts_on_the_ink_the_page_does() {
        let page = |opacity: f32| {
            let mut doc = Document::new(64, 36, chitrakar_color::ColorMode::Rgb);
            let mut spec = chitrakar_doc::TextSpec::new("Wave hi", 18.0, BLUE);
            spec.bold = true;
            let mut node = chitrakar_doc::Node::text("t", spec);
            node.opacity = opacity;
            add(&mut doc, node, [1.0, 9.0]);
            doc
        };
        let docs = [page(1.0), page(0.5)];
        let Some(theirs) = ghostscript_alpha(&docs) else {
            eprintln!("skipped: no ghostscript");
            return;
        };
        let (ours, gs): (f32, f32) = (engine_alpha(&docs[0]).iter().sum(), theirs[0].iter().sum());
        assert!(
            (gs / ours - 1.0).abs() < 0.08,
            "ghostscript lays {gs:.1} pixels of ink where the page lays {ours:.1}"
        );
        let most = theirs[1].iter().cloned().fold(0.0f32, f32::max);
        assert!(
            most < 0.55,
            "faded to half, nothing is covered more than half: {most:.3}"
        );

        let dir = std::env::temp_dir().join(format!("chitrakar-pdfbold-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("bold.pdf");
        std::fs::write(&path, export_pdf_document(&docs[0]).unwrap()).unwrap();
        let out = std::process::Command::new("gs")
            .args([
                "-q",
                "-dNOPAUSE",
                "-dBATCH",
                "-dSAFER",
                "-sDEVICE=txtwrite",
                "-o",
                "-",
            ])
            .arg(&path)
            .output()
            .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let read = String::from_utf8_lossy(&out.stdout);
        assert!(read.contains("Wave hi"), "the words come back: {read:?}");
    }

    /// A list's markers go into a PDF as the text they are, each on its
    /// item's line before the item: read back, the numbers come with the
    /// words. Self-skips without `gs`.
    #[test]
    fn a_lists_numbers_are_in_the_pdfs_text() {
        if std::process::Command::new("gs")
            .arg("--version")
            .output()
            .is_err()
        {
            eprintln!("skipped: no ghostscript");
            return;
        }
        let mut doc = Document::new(200, 100, chitrakar_color::ColorMode::Rgb);
        let mut spec = chitrakar_doc::TextSpec::new("Apples\nPears\nPlums", 18.0, BLUE);
        spec.list = chitrakar_doc::TextList::Numbered;
        add(&mut doc, chitrakar_doc::Node::text("t", spec), [5.0, 5.0]);
        let pdf = export_pdf_document(&doc).unwrap();
        let dir = std::env::temp_dir().join(format!("chitrakar-pdflist-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pdf_path = dir.join("list.pdf");
        std::fs::write(&pdf_path, &pdf).unwrap();
        let out = std::process::Command::new("gs")
            .args([
                "-q",
                "-dNOPAUSE",
                "-dBATCH",
                "-dSAFER",
                "-sDEVICE=txtwrite",
                "-o",
                "-",
            ])
            .arg(&pdf_path)
            .output()
            .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(out.status.success(), "ghostscript read the file");
        let read = String::from_utf8_lossy(&out.stdout);
        let lines: Vec<String> = read
            .lines()
            .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|l| !l.is_empty())
            .collect();
        assert_eq!(lines, vec!["1. Apples", "2. Pears", "3. Plums"], "{read:?}");
    }

    /// them back through the ToUnicode map. Self-skips without `gs`.
    #[test]
    fn the_text_in_the_pdf_can_be_read_back() {
        if std::process::Command::new("gs")
            .arg("--version")
            .output()
            .is_err()
        {
            eprintln!("skipped: no ghostscript");
            return;
        }
        let mut doc = Document::new(200, 60, chitrakar_color::ColorMode::Rgb);
        let mut spec = chitrakar_doc::TextSpec::new("Office fi AV", 20.0, BLUE);
        spec.italic = true; // a synthesized lean: still text
        add(&mut doc, chitrakar_doc::Node::text("t", spec), [5.0, 5.0]);
        let pdf = export_pdf_document(&doc).unwrap();
        let dir = std::env::temp_dir().join(format!("chitrakar-pdftext-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pdf_path = dir.join("text.pdf");
        std::fs::write(&pdf_path, &pdf).unwrap();
        let out = std::process::Command::new("gs")
            .args([
                "-q",
                "-dNOPAUSE",
                "-dBATCH",
                "-dSAFER",
                "-sDEVICE=txtwrite",
                "-o",
                "-",
            ])
            .arg(&pdf_path)
            .output()
            .unwrap();
        assert!(out.status.success(), "ghostscript read the file");
        let read = String::from_utf8_lossy(&out.stdout);
        assert!(
            read.contains("fi AV") && read.contains("ce"),
            "the words come back through ToUnicode: {read:?}"
        );
        // The "ffi" ligature is one glyph standing for three letters, and
        // the map says so (Ghostscript's extractor prints a three-letter
        // entry oddly, so this is checked in the file rather than through
        // it).
        let typeset = chitrakar_render::text::placed(&{
            let mut spec = chitrakar_doc::TextSpec::new("Office fi AV", 20.0, BLUE);
            spec.italic = true;
            spec
        });
        let ligature = typeset.runs[0]
            .glyphs
            .iter()
            .find(|g| g.text == "ffi")
            .expect("the face ligates ffi");
        let text = String::from_utf8_lossy(&pdf);
        assert!(
            text.contains(&format!("<{:04X}> <006600660069>", ligature.id)),
            "the ligature maps back to its three letters"
        );
        assert!(
            content_of(&pdf).contains("1 0 0.2 -1 "),
            "the lean is in the text matrix"
        );
        // Along a guide running down the page every glyph is a quarter
        // turn: the text matrix turns with it.
        let mut spec = chitrakar_doc::TextSpec::new("Down", 20.0, BLUE);
        spec.along = Some(chitrakar_doc::VectorShape::Path {
            points: vec![[20.0, 0.0], [20.0, 200.0]],
            closed: false,
            smooth: false,
            handles: Vec::new(),
            subpaths: Vec::new(),
        });
        let mut along = Document::new(60, 200, chitrakar_color::ColorMode::Rgb);
        add(&mut along, chitrakar_doc::Node::text("d", spec), [0.0, 0.0]);
        let content = content_of(&export_pdf_document(&along).unwrap());
        assert!(
            content.contains("0 1 1 0 20 "),
            "a quarter turn, up-axis to the guide's left: {content}"
        );
        // An underline is a band after the glyphs, in the text's colour.
        let mut spec = chitrakar_doc::TextSpec::new("Under", 20.0, BLUE);
        spec.underline = true;
        let mut lined = Document::new(200, 60, chitrakar_color::ColorMode::Rgb);
        add(&mut lined, chitrakar_doc::Node::text("u", spec), [5.0, 5.0]);
        let content = content_of(&export_pdf_document(&lined).unwrap());
        let (et, band) = (
            content.find("ET\n").unwrap(),
            content.rfind(" re f\n").unwrap(),
        );
        assert!(band > et, "the band follows the glyphs: {content}");
        assert!(
            pdf.len() < 60_000,
            "the face travels as a subset: {} bytes for the whole file",
            pdf.len()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Ink in, ink out: needs a real CMYK press profile.
    #[test]
    fn the_vector_pdf_writes_authored_ink_as_ink() {
        let Ok(path) = std::env::var("CHITRAKAR_TEST_CMYK_ICC") else {
            eprintln!("skipped: set CHITRAKAR_TEST_CMYK_ICC to run");
            return;
        };
        let icc = std::fs::read(path).unwrap();
        let mut doc = Document::new(40, 40, chitrakar_color::ColorMode::Cmyk);
        doc.set_cmyk_profile(icc.clone()).unwrap();
        add(
            &mut doc,
            shape(
                "ink",
                VectorShape::Rect {
                    width: 20.0,
                    height: 20.0,
                    radius: 0.0,
                },
                Some(AuthoredColor::Cmyk {
                    c: 0.0,
                    m: 1.0,
                    y: 0.5,
                    k: 0.1,
                    a: 1.0,
                }),
            ),
            [0.0, 0.0],
        );
        add(
            &mut doc,
            shape(
                "rgb",
                VectorShape::Rect {
                    width: 20.0,
                    height: 20.0,
                    radius: 0.0,
                },
                Some(RED),
            ),
            [20.0, 20.0],
        );
        let pdf = export_pdf_document(&doc).unwrap();
        assert_xref_is_sound(&pdf);
        let text = String::from_utf8_lossy(&pdf);
        let content = content_of(&pdf);
        assert!(
            content.contains("/CS0 cs 0 1 0.5 0.1 sc"),
            "authored ink goes in as typed: {content}"
        );
        // The sRGB red separates to magenta and yellow through the profile.
        let sep = content
            .lines()
            .filter(|l| l.starts_with("/CS0 cs"))
            .nth(1)
            .unwrap();
        let ink: Vec<f32> = sep
            .split_whitespace()
            .skip(2)
            .take(4)
            .map(|v| v.parse().unwrap())
            .collect();
        assert!(
            ink[1] > 0.4 && ink[2] > 0.4 && ink[0] < 0.35,
            "red as ink: {ink:?}"
        );
        // One profile, referred to by number from both the output intent
        // and the colour space — read rather than named, since which
        // number it takes is the writer's business and moves as objects
        // are added.
        let after = |key: &str| -> String {
            text.split(key)
                .nth(1)
                .and_then(|s| s.split_whitespace().next())
                .unwrap_or_else(|| panic!("no {key} in the PDF"))
                .to_string()
        };
        assert!(text.contains("/OutputIntents"));
        let profile = after("/DestOutputProfile ");
        assert!(
            text.contains(&format!("[/ICCBased {profile} 0 R]")) && text.contains("/N 4"),
            "the colour space is the intent's own profile, four inks deep"
        );
        let space = after("/ColorSpace << /CS0 ");
        assert_ne!(space, profile, "the colour space is an object of its own");
        assert!(
            text.contains(&format!("\n{space} 0 obj")),
            "and the page's colour space is written out"
        );
    }

    #[test]
    fn cmyk_pdf_embeds_the_profile_and_separates_ink() {
        let Ok(path) = std::env::var("CHITRAKAR_TEST_CMYK_ICC") else {
            eprintln!("skipped: set CHITRAKAR_TEST_CMYK_ICC to run");
            return;
        };
        let icc = std::fs::read(path).unwrap();
        let pdf = export_pdf(&red_and_clear(), 2, 1, 300.0, Some(&icc)).unwrap();
        let text = String::from_utf8_lossy(&pdf);

        assert!(text.contains("[/ICCBased 7 0 R]"), "colorspace is indirect");
        assert!(text.contains("/N 4"), "four ink components");
        assert!(
            text.contains("/MediaBox [0 0 0.480 0.240]"),
            "300dpi page size"
        );

        // Ink data: red separates to magenta+yellow, paper stays near bare.
        let mut ink = Vec::new();
        ZlibDecoder::new(&nth_stream(&pdf, 1)[..])
            .read_to_end(&mut ink)
            .unwrap();
        assert_eq!(ink.len(), 8, "two CMYK pixels");
        assert!(
            ink[1] > 100 && ink[2] > 100 && ink[0] < 90,
            "red ink {:?}",
            &ink[0..4]
        );
        assert!(ink[4..8].iter().all(|v| *v < 40), "paper {:?}", &ink[4..8]);

        // The profile itself travels with the file.
        let mut embedded = Vec::new();
        ZlibDecoder::new(&nth_stream(&pdf, 2)[..])
            .read_to_end(&mut embedded)
            .unwrap();
        assert_eq!(embedded, icc, "profile embedded verbatim");
    }

    /// What ghostscript covers, pixel by pixel, drawing each document's
    /// PDF onto nothing: one run of ghostscript for all of them, since
    /// starting it is most of what it costs. `None` without ghostscript.
    ///
    /// Drawn at four times the page's resolution and averaged down, as
    /// the engine's side is. At the page's own resolution ghostscript sets
    /// type a quarter lighter than it does at four times or sixteen —
    /// its own rasterizer at small sizes, which is the reader and not
    /// what is being asked about — and that, with an underline thinned
    /// by the engine, was all that had kept text out of this audit.
    ///
    /// Images are interpolated. A picture the exporter places is rendered
    /// at up to four times the page's resolution for print, and without
    /// interpolation ghostscript brings it down by taking one sample in
    /// sixteen, which aliases every edge in it; that is the reader too.
    fn ghostscript_alpha(docs: &[Document]) -> Option<Vec<Vec<f32>>> {
        std::process::Command::new("gs")
            .arg("--version")
            .output()
            .ok()?;
        static CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let call = CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("chitrakar-pdf-cover-{}-{call}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut paths = Vec::new();
        for (i, d) in docs.iter().enumerate() {
            let p = dir.join(format!("p{i:04}.pdf"));
            std::fs::write(&p, export_pdf_document(d).unwrap()).unwrap();
            paths.push(p);
        }
        let status = std::process::Command::new("gs")
            .args([
                "-q",
                "-dNOPAUSE",
                "-dBATCH",
                "-dSAFER",
                "-sDEVICE=pngalpha",
                "-r288",
                "-dGraphicsAlphaBits=4",
                "-dTextAlphaBits=4",
                "-dDOINTERPOLATE",
            ])
            .arg(format!("-sOutputFile={}", dir.join("o%04d.png").display()))
            .args(&paths)
            .status()
            .unwrap();
        assert!(status.success(), "ghostscript accepted the files");
        let out = (1..=docs.len())
            .map(|k| {
                let png = std::fs::read(dir.join(format!("o{k:04}.png"))).unwrap();
                let img = crate::decode(&png).unwrap();
                let (w, h) = (img.width / 4, img.height / 4);
                let mut out = Vec::with_capacity((w * h) as usize);
                for y in 0..h {
                    for x in 0..w {
                        let mut a = 0u32;
                        for j in 0..4 {
                            for i in 0..4 {
                                a += img.rgba8
                                    [(((y * 4 + j) * img.width + x * 4 + i) * 4 + 3) as usize]
                                    as u32;
                            }
                        }
                        out.push(a as f32 / (255.0 * 16.0));
                    }
                }
                out
            })
            .collect();
        let _ = std::fs::remove_dir_all(&dir);
        Some(out)
    }

    /// The colours ghostscript draws a document's PDF in, a pixel to a
    /// pixel of the page. `None` without ghostscript.
    fn ghostscript_rgba(doc: &Document) -> Option<Vec<[u8; 4]>> {
        std::process::Command::new("gs")
            .arg("--version")
            .output()
            .ok()?;
        // One directory a call: tests run side by side, and two sharing
        // one read each other's pictures.
        static CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let call = CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("chitrakar-pdf-rgba-{}-{call}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (src, png) = (dir.join("p.pdf"), dir.join("p.png"));
        std::fs::write(&src, export_pdf_document(doc).unwrap()).unwrap();
        let ok = std::process::Command::new("gs")
            .args([
                "-q",
                "-dNOPAUSE",
                "-dBATCH",
                "-dSAFER",
                "-sDEVICE=png16m",
                "-r72",
            ])
            .args([
                "-dGraphicsAlphaBits=4",
                "-dTextAlphaBits=4",
                "-dDOINTERPOLATE",
            ])
            .arg(format!("-sOutputFile={}", png.display()))
            .arg(&src)
            .status()
            .unwrap()
            .success();
        assert!(ok, "ghostscript accepted the file");
        let img = crate::decode(&std::fs::read(&png).unwrap()).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        Some(
            img.rgba8
                .chunks(4)
                .map(|p| [p[0], p[1], p[2], p[3]])
                .collect(),
        )
    }

    /// What the engine covers, rendered at the four times the exporter
    /// renders the pictures it places for print, and brought down to the
    /// page by averaging. At that resolution a frame's edge is rounded to
    /// a quarter of a pixel rather than a whole one, and that is the
    /// picture the PDF carries.
    fn engine_alpha(doc: &Document) -> Vec<f32> {
        let k = 4u32;
        let (w, h) = (doc.meta.width, doc.meta.height);
        let mut big = chitrakar_render::Surface::new(w * k, h * k);
        let clip = big.full_clip();
        chitrakar_render::render_region_at(
            doc,
            &mut big,
            clip,
            Transform {
                a: k as f32,
                d: k as f32,
                ..Default::default()
            },
        )
        .unwrap();
        let mut out = Vec::with_capacity((w * h) as usize);
        for y in 0..h {
            for x in 0..w {
                let mut a = 0.0;
                for j in 0..k {
                    for i in 0..k {
                        a += big.get(x * k + i, y * k + j).a;
                    }
                }
                out.push(a / (k * k) as f32);
            }
        }
        out
    }

    /// Ghostscript draws the pages nobody wrote covering what the engine
    /// covers — the PDF's half of the question the SVG exporter's
    /// `a_reader_covers_what_the_engine_covers_on_pages_nobody_wrote`
    /// asks, and for the same reason in coverage rather than colour.
    ///
    /// Text is in, bold, italic and on a guide: every one of the three
    /// hundred pages agrees once ghostscript is read at four times,
    /// the underline is as thick at every zoom, and a bold no face
    /// supplies is drawn as the page draws it (`heavy_run`) rather than
    /// stroked with a round pen. The ground is left out, so that what a
    /// page covers is not everywhere.
    ///
    /// Two thirds of the pages disagreed the first time. Among what that
    /// found: a copy of a hidden layer drawn anyway; a copy pointing at a
    /// removed layer stopping the export, and — once it did not — leaving
    /// its placement on everything after it, as a copy with stand-ins of
    /// its own always had (an early return past the `Q`); a layer held to
    /// a filter put in a picture of its own with the filter hidden, where
    /// the hold let nothing through; a copy with a blend drawn as a
    /// picture in which its original had been hidden; a copy faded to a
    /// third drawn solid; an upright frame cut at its exact box; and
    /// every placed picture starting at a quarter of a pixel.
    #[test]
    fn ghostscript_covers_what_the_engine_covers_on_pages_nobody_wrote() {
        const SEEDS: u64 = 300;
        let docs: Vec<Document> = (0..SEEDS)
            .map(|seed| {
                let mut doc = chitrakar_doc::fixture::page(seed);
                let page = doc.clone();
                for (id, n) in page.nodes() {
                    if n.name == "ground" {
                        doc.apply(Command::SetVisible {
                            id: *id,
                            visible: false,
                        })
                        .unwrap();
                    }
                }
                doc
            })
            .collect();
        let Some(theirs) = ghostscript_alpha(&docs) else {
            eprintln!("skipped: no ghostscript");
            return;
        };
        let mut touched = 0usize;
        for (seed, (doc, t)) in docs.iter().zip(&theirs).enumerate() {
            let ours = engine_alpha(doc);
            assert_eq!(ours.len(), t.len(), "seed {seed}: the page is its own size");
            let (mut bad, mut worst, mut at) = (0usize, 0.0f32, 0usize);
            for (i, (o, g)) in ours.iter().zip(t).enumerate() {
                let d = (o - g).abs();
                if d > 0.5 {
                    bad += 1;
                }
                if d > worst {
                    worst = d;
                    at = i;
                }
            }
            let w = doc.meta.width as usize;
            assert!(
                bad <= 6,
                "seed {seed}: {bad} pixels are covered differently by more than half, \
                 the worst by {worst:.3} at ({}, {})",
                at % w,
                at / w
            );
            touched += (bad > 0) as usize;
        }
        // None do when this was written.
        assert!(
            touched <= 3,
            "{touched} pages differ by more than half somewhere"
        );
    }

    /// A faded group goes live, as one transparency group: what is inside
    /// meets only what is inside, and the whole is faded once as it lands,
    /// so where two of its layers overlap it is no darker than where one
    /// is. A copy of it goes the same way. Both went as pictures, since
    /// drawn one by one each layer took the fade, twice where two met —
    /// which the pages nobody wrote cannot see, a quarter's difference
    /// being under the half they are held to.
    #[test]
    fn a_faded_group_goes_live_as_one_transparency_group() {
        let mut doc = Document::new(64, 24, chitrakar_color::ColorMode::Rgb);
        let group = add(&mut doc, chitrakar_doc::Node::group("pair"), [2.0, 4.0]);
        for (i, x) in [0.0f32, 6.0].into_iter().enumerate() {
            doc.apply(Command::AddNode {
                parent: group,
                index: i,
                node: Box::new(shape(
                    "square",
                    VectorShape::Rect {
                        width: 12.0,
                        height: 12.0,
                        radius: 0.0,
                    },
                    Some(BLUE),
                )),
            })
            .unwrap();
            let id = doc.children_of(group).unwrap()[i];
            doc.apply(Command::SetTransform {
                id,
                transform: Transform::translation(x, 0.0),
            })
            .unwrap();
        }
        doc.apply(Command::SetOpacity {
            id: group,
            opacity: 0.5,
        })
        .unwrap();
        let copy = add(
            &mut doc,
            chitrakar_doc::Node::instance("again", group),
            [34.0, 4.0],
        );
        doc.apply(Command::SetBlendMode {
            id: copy,
            blend: BlendMode::Multiply,
        })
        .unwrap();
        let pdf = export_pdf_document(&doc).unwrap();
        let content = content_of(&pdf);
        // Two groups on the page — the copy's holding the original's again,
        // which is what it draws — and no pictures.
        assert!(
            content.matches("/Fm").count() == 2 && !content.contains("/Im"),
            "{content}"
        );
        assert!(String::from_utf8_lossy(&pdf).contains("/Group << /S /Transparency /I true"));

        let ours = engine_alpha(&doc);
        let at = |a: &[f32], x: usize, y: usize| a[y * 64 + x];
        assert!(
            (at(&ours, 10, 10) - at(&ours, 4, 10)).abs() < 1e-3,
            "the engine's overlap is its single part"
        );
        let Some(theirs) = ghostscript_alpha(std::slice::from_ref(&doc)) else {
            eprintln!("skipped: no ghostscript");
            return;
        };
        for (x, y) in [(4, 10), (10, 10), (16, 10), (36, 10), (42, 10), (48, 10)] {
            let (o, g) = (at(&ours, x, y), at(&theirs[0], x, y));
            assert!(
                (o - g).abs() < 0.02,
                "({x}, {y}): ghostscript covers {g:.3} where the page covers {o:.3}"
            );
        }
    }

    /// A curve that turns back across the sweep is cut where it turns, so
    /// that each band a bold's edges sweep runs one way: a band between an
    /// arch and the arch moved sideways folds over itself at the top, and
    /// half of it winds against the rest.
    #[test]
    fn a_curve_is_cut_where_it_turns_back() {
        let arch = [[0.0, 0.0], [1.0, 2.0], [2.0, 2.0], [3.0, 0.0]];
        let pieces = one_way_across(arch, [0.0, 1.0]);
        assert_eq!(pieces.len(), 2, "{pieces:?}");
        assert_eq!(pieces[0][0], arch[0]);
        assert_eq!(pieces[1][3], arch[3]);
        assert_eq!(pieces[0][3], pieces[1][0], "the pieces meet");
        let top = pieces[0][3];
        assert!(
            (top[0] - 1.5).abs() < 1e-5 && (top[1] - 1.5).abs() < 1e-5,
            "{top:?}"
        );
        for p in &pieces {
            let ys: Vec<f32> = p.iter().map(|q| q[1]).collect();
            let up = ys.windows(2).all(|w| w[1] >= w[0] - 1e-6);
            let down = ys.windows(2).all(|w| w[1] <= w[0] + 1e-6);
            assert!(up || down, "each piece runs one way: {ys:?}");
        }
        // Across the other way, the arch already runs one way.
        assert_eq!(one_way_across(arch, [1.0, 0.0]).len(), 1);
        // An S turns twice.
        let s = [[0.0, 0.0], [3.0, 3.0], [-3.0, 3.0], [0.0, 0.0]];
        assert_eq!(one_way_across(s, [1.0, 0.0]).len(), 3);
    }

    /// A brush layer of hard strokes goes as the curves they cover, live
    /// on the page rather than a picture of it — faded or blended with
    /// more than one stroke, as a transparency group, since a fade taken
    /// on each fill would be taken twice where two strokes meet. Each
    /// stroke keeps its own alpha to itself: an opaque stroke after a
    /// translucent one is opaque.
    #[test]
    fn a_hard_brush_goes_live_as_the_curves_it_covers() {
        let dab = |at: [f32; 2], alpha: f32| chitrakar_doc::PaintStroke {
            points: vec![at, [at[0] + 6.0, at[1] + 2.0]],
            radii: vec![3.0],
            color: AuthoredColor::Srgb {
                r: 0.0,
                g: 0.0,
                b: 1.0,
                a: alpha,
            },
            softness: 0.0,
            opacity: 1.0,
            erase: false,
            source: [0.0, 0.0],
            heal: false,
            clip: None,
        };
        let page = |strokes: Vec<chitrakar_doc::PaintStroke>, opacity: f32| {
            let mut doc = Document::new(40, 20, chitrakar_color::ColorMode::Rgb);
            let mut node = chitrakar_doc::Node::paint("ink");
            node.kind = NodeKind::Paint { strokes };
            node.opacity = opacity;
            add(&mut doc, node, [0.0, 0.0]);
            doc
        };
        let live = page(vec![dab([6.0, 8.0], 0.5), dab([24.0, 8.0], 1.0)], 1.0);
        let content = content_of(&export_pdf_document(&live).unwrap());
        assert!(
            content.contains(" c\n") && content.contains("f\nQ") && !content.contains("/Im"),
            "{content}"
        );
        let faded = page(vec![dab([6.0, 8.0], 1.0), dab([9.0, 8.0], 1.0)], 0.5);
        let content = content_of(&export_pdf_document(&faded).unwrap());
        assert!(
            content.contains("/Fm0 Do") && !content.contains("/Im"),
            "faded, two strokes go as the one group they make: {content}"
        );
        let one = page(vec![dab([6.0, 8.0], 1.0)], 0.5);
        assert!(!content_of(&export_pdf_document(&one).unwrap()).contains("/Im"));

        let Some(theirs) = ghostscript_alpha(std::slice::from_ref(&live)) else {
            eprintln!("skipped: no ghostscript");
            return;
        };
        let at = |x: usize, y: usize| theirs[0][y * 40 + x];
        assert!(
            (at(9, 9) - 0.5).abs() < 0.05,
            "the translucent stroke: {}",
            at(9, 9)
        );
        assert!(at(27, 9) > 0.98, "the opaque one after it: {}", at(27, 9));
    }

    /// What the groups of a page draw with is said once: twice the masked
    /// layers are about twice the file, not four times it.
    #[test]
    fn masked_layers_do_not_each_name_all_the_rest() {
        let size = |n: usize| {
            let mut doc = Document::new(400, 400, chitrakar_color::ColorMode::Rgb);
            for i in 0..n {
                let square = VectorShape::Rect {
                    width: 12.0,
                    height: 12.0,
                    radius: 0.0,
                };
                let mut node = shape("square", square, Some(BLUE));
                let (x, y) = ((i % 20) as f32 * 20.0, (i / 20) as f32 * 20.0);
                node.mask = Some(chitrakar_doc::Mask {
                    kind: chitrakar_doc::MaskKind::Vector {
                        shape: VectorShape::Ellipse { rx: 6.0, ry: 6.0 },
                        transform: Transform::translation(x, y),
                    },
                    invert: false,
                    feather: 2.0,
                });
                add(&mut doc, node, [x, y]);
            }
            export_pdf_document(&doc).unwrap().len()
        };
        let (one, two) = (size(100), size(200));
        assert!(two < one * 5 / 2, "{one} and {two}");
    }

    /// A masked layer goes live, the mask a soft mask on it as one
    /// transparency group: a faded shape whose stroke overlaps its fill is
    /// faded as it paints and then masked once, as the engine does it, and
    /// masked type is still type. Both went as pictures. The pages nobody
    /// wrote could not tell a mask taken twice from one taken once — at a
    /// feathered edge that is a tenth of a pixel's coverage — so this
    /// reads ghostscript against the engine to three hundredths, across
    /// the feather.
    #[test]
    fn a_masked_layer_goes_live_under_a_soft_mask() {
        let mut doc = Document::new(64, 40, chitrakar_color::ColorMode::Rgb);
        let mut boxed = shape(
            "boxed",
            VectorShape::Rect {
                width: 30.0,
                height: 20.0,
                radius: 0.0,
            },
            Some(BLUE),
        );
        if let NodeKind::Vector { stroke, .. } = &mut boxed.kind {
            *stroke = Some(chitrakar_doc::Stroke {
                color: RED,
                width: 6.0,
                widths: Vec::new(),
                dash: Vec::new(),
                dash_offset: 0.0,
                cap: Default::default(),
                join: Default::default(),
                start_marker: Default::default(),
                end_marker: Default::default(),
                miter: None,
                gradient: None,
                align: None,
            });
        }
        boxed.opacity = 0.6;
        // An oval over the left of it, feathered, written in the space the
        // layer sits in — the page's.
        boxed.mask = Some(chitrakar_doc::Mask {
            kind: chitrakar_doc::MaskKind::Vector {
                shape: VectorShape::Ellipse { rx: 14.0, ry: 11.0 },
                transform: Transform::translation(10.0, 9.0),
            },
            invert: false,
            feather: 3.0,
        });
        add(&mut doc, boxed, [10.0, 10.0]);
        let mut word =
            chitrakar_doc::Node::text("word", chitrakar_doc::TextSpec::new("Ab", 12.0, BLUE));
        word.mask = Some(chitrakar_doc::Mask {
            kind: chitrakar_doc::MaskKind::Vector {
                shape: VectorShape::Rect {
                    width: 8.0,
                    height: 20.0,
                    radius: 0.0,
                },
                transform: Transform::translation(46.0, 0.0),
            },
            invert: false,
            feather: 0.0,
        });
        add(&mut doc, word, [44.0, 2.0]);

        let pdf = export_pdf_document(&doc).unwrap();
        let content = content_of(&pdf);
        assert!(
            content.matches("/Fm").count() == 2 && !content.contains("/Im"),
            "{content}"
        );
        assert!(String::from_utf8_lossy(&pdf).contains("/S /Luminosity"));
        assert!(
            letters_shown(&pdfish_text(&pdf)) > 0,
            "the masked word is still type"
        );

        let ours = engine_alpha(&doc);
        let Some(theirs) = ghostscript_alpha(std::slice::from_ref(&doc)) else {
            eprintln!("skipped: no ghostscript");
            return;
        };
        // Along the middle of the box, from the stroke over the fill into
        // the feather and out of it; and down its left side.
        let points: Vec<(usize, usize)> = (8..36)
            .map(|x| (x, 20))
            .chain((8..32).map(|y| (12, y)))
            .collect();
        for (x, y) in points {
            let (o, g) = (ours[y * 64 + x], theirs[0][y * 64 + x]);
            assert!(
                (o - g).abs() < 0.03,
                "({x}, {y}): ghostscript covers {g:.3} where the page covers {o:.3}"
            );
        }
    }

    /// A layer held to the one under it goes live, held by a soft mask
    /// read off the alpha of that layer drawn again as a group: exactly
    /// the engine's hold, so what is held shows as much as the layer under
    /// it does — faded, masked, a group — and a fill and a stroke over it
    /// are held once. A run of held layers went into every PDF as one
    /// picture.
    #[test]
    fn a_held_layer_goes_live_under_the_alpha_of_the_one_under_it() {
        let mut doc = Document::new(64, 40, chitrakar_color::ColorMode::Rgb);
        let mut oval = shape(
            "oval",
            VectorShape::Ellipse { rx: 16.0, ry: 12.0 },
            Some(RED),
        );
        oval.opacity = 0.6;
        oval.mask = Some(chitrakar_doc::Mask {
            kind: chitrakar_doc::MaskKind::Vector {
                shape: VectorShape::Rect {
                    width: 20.0,
                    height: 40.0,
                    radius: 0.0,
                },
                transform: Transform::translation(4.0, 0.0),
            },
            invert: false,
            feather: 2.0,
        });
        add(&mut doc, oval, [8.0, 6.0]);
        let mut band = shape(
            "band",
            VectorShape::Rect {
                width: 30.0,
                height: 10.0,
                radius: 0.0,
            },
            Some(BLUE),
        );
        if let NodeKind::Vector { stroke, .. } = &mut band.kind {
            *stroke = Some(chitrakar_doc::Stroke {
                color: RED,
                width: 4.0,
                widths: Vec::new(),
                dash: Vec::new(),
                dash_offset: 0.0,
                cap: Default::default(),
                join: Default::default(),
                start_marker: Default::default(),
                end_marker: Default::default(),
                miter: None,
                gradient: None,
                align: None,
            });
        }
        band.clipped = true;
        add(&mut doc, band, [6.0, 13.0]);
        let mut word =
            chitrakar_doc::Node::text("word", chitrakar_doc::TextSpec::new("Ab", 14.0, BLUE));
        word.clipped = true;
        add(&mut doc, word, [14.0, 2.0]);
        // A faded group, and a square held to it.
        let pair = add(&mut doc, chitrakar_doc::Node::group("pair"), [42.0, 6.0]);
        for (i, y) in [0.0f32, 12.0].into_iter().enumerate() {
            doc.apply(Command::AddNode {
                parent: pair,
                index: i,
                node: Box::new(shape(
                    "square",
                    VectorShape::Rect {
                        width: 16.0,
                        height: 14.0,
                        radius: 0.0,
                    },
                    Some(RED),
                )),
            })
            .unwrap();
            let id = doc.children_of(pair).unwrap()[i];
            doc.apply(Command::SetTransform {
                id,
                transform: Transform::translation(0.0, y),
            })
            .unwrap();
        }
        doc.apply(Command::SetOpacity {
            id: pair,
            opacity: 0.5,
        })
        .unwrap();
        let mut over = shape(
            "over",
            VectorShape::Rect {
                width: 12.0,
                height: 30.0,
                radius: 0.0,
            },
            Some(BLUE),
        );
        over.clipped = true;
        add(&mut doc, over, [46.0, 2.0]);

        let pdf = export_pdf_document(&doc).unwrap();
        let content = content_of(&pdf);
        assert!(
            !content.contains("/Im"),
            "nothing went as pixels: {content}"
        );
        assert!(String::from_utf8_lossy(&pdf).contains("/S /Alpha"));
        assert!(
            letters_shown(&pdfish_text(&pdf)) > 0,
            "the held word is still type"
        );

        let ours = engine_alpha(&doc);
        let Some(theirs) = ghostscript_alpha(std::slice::from_ref(&doc)) else {
            eprintln!("skipped: no ghostscript");
            return;
        };
        // Across the band and the oval, through the stroke over the fill
        // and the mask's feather; and across the group and what it holds.
        for (x, y) in (2..62).map(|x| (x, 18)).chain((2..62).map(|x| (x, 26))) {
            let (o, g) = (ours[y * 64 + x], theirs[0][y * 64 + x]);
            assert!(
                (o - g).abs() < 0.03,
                "({x}, {y}): ghostscript covers {g:.3} where the page covers {o:.3}"
            );
        }
    }

    /// A held layer wearing a mask of its own goes live too: its mask on a
    /// group of its own, and the hold on the group around that — two soft
    /// masks, which one graphics state cannot carry, nested so that the
    /// layer is masked and then held, as the engine cuts it. It went as
    /// pixels.
    #[test]
    fn a_held_layer_with_a_mask_of_its_own_goes_live() {
        let mut doc = Document::new(48, 32, chitrakar_color::ColorMode::Rgb);
        add(
            &mut doc,
            shape(
                "disc",
                VectorShape::Ellipse { rx: 14.0, ry: 12.0 },
                Some(RED),
            ),
            [6.0, 4.0],
        );
        let mut bar = shape(
            "bar",
            VectorShape::Rect {
                width: 40.0,
                height: 12.0,
                radius: 0.0,
            },
            Some(BLUE),
        );
        bar.clipped = true;
        bar.opacity = 0.7;
        bar.blend = BlendMode::Multiply;
        // Down its right half, feathered.
        bar.mask = Some(chitrakar_doc::Mask {
            kind: chitrakar_doc::MaskKind::Vector {
                shape: VectorShape::Rect {
                    width: 30.0,
                    height: 32.0,
                    radius: 0.0,
                },
                transform: Transform::translation(18.0, 0.0),
            },
            invert: false,
            feather: 2.0,
        });
        add(&mut doc, bar, [2.0, 10.0]);
        let pdf = export_pdf_document(&doc).unwrap();
        let content = content_of(&pdf);
        assert!(
            !content.contains("/Im"),
            "nothing went as pixels: {content}"
        );
        let file = String::from_utf8_lossy(&pdf);
        assert!(file.contains("/S /Alpha") && file.contains("/S /Luminosity"));

        let ours = engine_alpha(&doc);
        let Some(theirs) = ghostscript_alpha(std::slice::from_ref(&doc)) else {
            eprintln!("skipped: no ghostscript");
            return;
        };
        // Along the bar, across the disc's edge it is held by and the feather
        // of its own mask; and down through it, inside the disc.
        for (x, y) in (2..46).map(|x| (x, 15)).chain((8..26).map(|y| (22, y))) {
            let (o, g) = (ours[y * 48 + x], theirs[0][y * 48 + x]);
            assert!(
                (o - g).abs() < 0.03,
                "({x}, {y}): ghostscript covers {g:.3} where the page covers {o:.3}"
            );
        }
    }

    /// A layer wearing effects stays live, the effects beside it as a
    /// picture — PDF has no blur — laid down where the engine lays them:
    /// a shadow under the layer, an inner shadow over it, each with the
    /// layer's blend. Text with a shadow is still text. Such a layer went
    /// as a picture of the whole of itself.
    /// A shadowed card in a group shrunk to a quarter, and one grown past
    /// the page: their shadows are drawn at print's pixels on the page,
    /// over what the page shows. Sized by the group's own units at print's
    /// scale, the first asked for sixteen pixels a page pixel and stopped
    /// the engine; the second asked for a picture past what is made, and
    /// its shadow was left out.
    #[test]
    fn effects_in_shrunk_groups_and_past_the_page_are_drawn_at_print_size() {
        let mut doc = Document::new(1500, 1000, chitrakar_color::ColorMode::Rgb);
        let shadow = chitrakar_doc::Effect::DropShadow {
            dx: 20.0,
            dy: 20.0,
            blur: 8.0,
            color: RED,
            opacity: 0.8,
            spread: 0.0,
        };
        let group = add(&mut doc, chitrakar_doc::Node::group("shrunk"), [0.0, 0.0]);
        doc.apply(Command::SetTransform {
            id: group,
            transform: Transform {
                a: 0.25,
                d: 0.25,
                ..Transform::default()
            },
        })
        .unwrap();
        let mut card = shape(
            "card",
            VectorShape::Rect {
                width: 3000.0,
                height: 2000.0,
                radius: 0.0,
            },
            Some(BLUE),
        );
        card.effects = vec![shadow.clone()];
        doc.apply(Command::AddNode {
            parent: group,
            index: 0,
            node: Box::new(card),
        })
        .unwrap();
        let mut wide = shape(
            "wide",
            VectorShape::Rect {
                width: 20000.0,
                height: 100.0,
                radius: 0.0,
            },
            Some(BLUE),
        );
        wide.effects = vec![shadow];
        add(&mut doc, wide, [-9000.0, 800.0]);
        // And one cast in from further off the page than half of it: a
        // card 700 above the page whose shadow falls 800 down, onto it.
        let mut far = shape(
            "far",
            VectorShape::Rect {
                width: 200.0,
                height: 100.0,
                radius: 0.0,
            },
            Some(BLUE),
        );
        far.effects = vec![chitrakar_doc::Effect::DropShadow {
            dx: 0.0,
            dy: 800.0,
            blur: 4.0,
            color: RED,
            opacity: 0.8,
            spread: 0.0,
        }];
        add(&mut doc, far, [600.0, -700.0]);
        let pdf = export_pdf_document(&doc).unwrap();
        let drawn = content_of(&pdf);
        assert_eq!(
            drawn.matches("/Im").count(),
            3,
            "all three shadows: {drawn}"
        );
        let text = String::from_utf8_lossy(&pdf);
        let widest = text
            .match_indices("/Width ")
            .filter_map(|(i, _)| {
                text[i + 7..]
                    .split(|c: char| !c.is_ascii_digit())
                    .next()?
                    .parse::<u32>()
                    .ok()
            })
            .max()
            .unwrap_or(0);
        assert!(widest <= 16384, "a picture {widest} wide");
    }

    #[test]
    fn a_shadow_from_off_the_page_is_in_a_blurred_groups_picture() {
        // A shape hanging off the left edge, its shadow cast forty across
        // onto the page, in a group out of focus: the picture reaches as
        // far as the shadow does.
        let mut doc = Document::new(200, 150, chitrakar_color::ColorMode::Rgb);
        let group = add(&mut doc, chitrakar_doc::Node::group("g"), [0.0, 0.0]);
        doc.apply(Command::SetEffects {
            id: group,
            effects: vec![chitrakar_doc::Effect::Blur { sigma: 0.5 }],
        })
        .unwrap();
        let mut tile = shape(
            "tile",
            VectorShape::Rect {
                width: 60.0,
                height: 80.0,
                radius: 0.0,
            },
            Some(BLUE),
        );
        tile.transform = Transform::translation(-50.0, 30.0);
        tile.effects = vec![chitrakar_doc::Effect::DropShadow {
            dx: 40.0,
            dy: 24.0,
            blur: 0.0,
            color: RED,
            opacity: 1.0,
            spread: 0.0,
        }];
        doc.apply(Command::AddNode {
            parent: group,
            index: 0,
            node: Box::new(tile),
        })
        .unwrap();
        let content = content_of(&export_pdf_document(&doc).unwrap());
        let across: f32 = content
            .lines()
            .filter(|l| l.ends_with(" cm") && l.contains(" 0 0 "))
            .filter_map(|l| l.split(' ').next()?.parse().ok())
            .fold(0.0, f32::max);
        assert!(across > 49.0, "{across}: {content}");
    }

    /// A blended layer that goes as a picture goes with what is under it
    /// where a shadow of its own is: each meets the page in turn, and laid
    /// down as one they met it once.
    #[test]
    fn a_blended_layers_one_shadow_meets_the_page_on_its_own() {
        let mut doc = Document::new(64, 40, chitrakar_color::ColorMode::Rgb);
        let tile = add(
            &mut doc,
            shape(
                "tile",
                VectorShape::Rect {
                    width: 20.0,
                    height: 16.0,
                    radius: 0.0,
                },
                Some(BLUE),
            ),
            [8.0, 4.0],
        );
        let shadow = chitrakar_doc::Effect::DropShadow {
            dx: 2.0,
            dy: 3.0,
            blur: 2.0,
            color: RED,
            opacity: 0.8,
            spread: 0.0,
        };
        let quiet = chitrakar_doc::Effect::DropShadow {
            dx: 2.0,
            dy: 3.0,
            blur: 2.0,
            color: RED,
            opacity: 0.0,
            spread: 0.0,
        };
        for (blend, effect, reads) in [
            (BlendMode::Normal, &shadow, false),
            (BlendMode::Multiply, &shadow, false),
            (BlendMode::Difference, &shadow, true),
            (BlendMode::Overlay, &shadow, true),
            (BlendMode::Overlay, &quiet, false),
        ] {
            doc.apply(Command::SetBlendMode { id: tile, blend })
                .unwrap();
            doc.apply(Command::SetEffects {
                id: tile,
                effects: vec![effect.clone()],
            })
            .unwrap();
            assert_eq!(reads_what_is_under(&doc, tile), reads, "{blend:?}");
        }
    }

    #[test]
    fn a_layer_with_effects_stays_live_beside_a_picture_of_them() {
        let mut doc = Document::new(64, 40, chitrakar_color::ColorMode::Rgb);
        let shadow = chitrakar_doc::Effect::DropShadow {
            dx: 2.0,
            dy: 3.0,
            blur: 2.0,
            color: RED,
            opacity: 0.8,
            spread: 0.0,
        };
        let mut word =
            chitrakar_doc::Node::text("word", chitrakar_doc::TextSpec::new("Ab", 16.0, BLUE));
        word.effects = vec![shadow];
        let word = add(&mut doc, word, [4.0, 2.0]);
        let mut tile = shape(
            "tile",
            VectorShape::Rect {
                width: 20.0,
                height: 16.0,
                radius: 0.0,
            },
            Some(BLUE),
        );
        tile.blend = BlendMode::Multiply;
        tile.effects = vec![chitrakar_doc::Effect::InnerShadow {
            dx: 2.0,
            dy: 2.0,
            blur: 2.0,
            color: AuthoredColor::Srgb {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 1.0,
            },
            opacity: 0.9,
            spread: 0.0,
        }];
        add(&mut doc, tile, [38.0, 4.0]);
        add(
            &mut doc,
            chitrakar_doc::Node::instance("again", word),
            [4.0, 22.0],
        );

        let pdf = export_pdf_document(&doc).unwrap();
        let drawn = pdfish_text(&pdf);
        assert_eq!(letters_shown(&drawn), 4, "both words are type: {drawn}");
        // Two pictures on the page — the shadow and the copy's shadow —
        // and the inner shadow inside the group the Multiply tile is lit
        // in before its blend (`lit_apart`), and nothing else.
        assert_eq!(content_of(&pdf).matches("/Im").count(), 2);
        assert_eq!(
            drawn.matches("/Im").count() - content_of(&pdf).matches("/Im").count(),
            1,
            "the inner shadow in the tile's group: {drawn}"
        );

        // What the effects add, read against what the same page adds
        // without them: ghostscript sets type a fifth lighter at a stem's
        // edge than the page does whatever is around it, which is the
        // reader's antialiasing and not this.
        let mut bare = doc.clone();
        for (id, _) in doc.nodes() {
            bare.apply(Command::SetEffects {
                id: *id,
                effects: Vec::new(),
            })
            .unwrap();
        }
        let Some(theirs) = ghostscript_alpha(&[doc.clone(), bare.clone()]) else {
            eprintln!("skipped: no ghostscript");
            return;
        };
        let (ours, plain) = (engine_alpha(&doc), engine_alpha(&bare));
        let mut worst = (0.0f32, 0, 0);
        for y in 0..40 {
            for x in 0..64 {
                let i = y * 64 + x;
                let d = ((ours[i] - plain[i]) - (theirs[0][i] - theirs[1][i])).abs();
                if d > worst.0 {
                    worst = (d, x, y);
                }
            }
        }
        // A tenth: where a shadow shows through a letter's antialiased
        // edge, it shows as much as the edge lets it, and ghostscript's
        // edge is a fifth lighter. A shadow missing or misplaced is most of
        // a pixel.
        assert!(
            worst.0 < 0.1,
            "what the effects add parts the page and ghostscript by {:.3} at ({}, {})",
            worst.0,
            worst.1,
            worst.2
        );
        // An inner shadow covers nothing the tile did not, so coverage
        // cannot see it: its colour can. Inside the tile's top-left corner
        // it darkens the tile, on the page and in the file alike, and in
        // the tile's middle it does not. As much in the one as the other: a
        // reader mixes in the encoding shown, and is given the share that
        // comes to the page's colour over the tile — not over the tile with
        // the shade on it, which left an inner glow forty levels off.
        let (Some(with), Some(without)) = (ghostscript_rgba(&doc), ghostscript_rgba(&bare)) else {
            return;
        };
        let (page, page_bare) = (
            chitrakar_render::render(&doc).unwrap(),
            chitrakar_render::render(&bare).unwrap(),
        );
        for (x, y, shaded) in [(39usize, 5usize, true), (48, 13, false)] {
            let i = y * 64 + x;
            let ours = page.get(x as u32, y as u32).to_srgb8();
            let plain = page_bare.get(x as u32, y as u32).to_srgb8();
            let by = |a: [u8; 4], b: [u8; 4]| (0..3).map(|k| a[k].abs_diff(b[k])).max().unwrap();
            assert_eq!(
                by(ours, plain) > 30,
                shaded,
                "({x}, {y}): {ours:?} {plain:?}"
            );
            assert!(
                by(without[i], plain) < 3,
                "({x}, {y}): {plain:?} {:?}",
                without[i]
            );
            assert!(by(with[i], ours) < 12, "({x}, {y}): {ours:?} {:?}", with[i]);
        }
    }

    /// What a layer is held by is the layer under it as it is drawn, but
    /// not its shadow: the engine reads that layer's alpha before its
    /// effects (`Cover`). Its shadow still goes down on the page; a layer
    /// held to it does not show over the shadow.
    #[test]
    fn a_hold_reads_the_layer_under_it_without_its_shadow() {
        let mut doc = Document::new(48, 32, chitrakar_color::ColorMode::Rgb);
        let mut base = shape(
            "base",
            VectorShape::Rect {
                width: 16.0,
                height: 12.0,
                radius: 0.0,
            },
            Some(RED),
        );
        base.effects = vec![chitrakar_doc::Effect::DropShadow {
            dx: 10.0,
            dy: 8.0,
            blur: 1.0,
            color: RED,
            opacity: 1.0,
            spread: 0.0,
        }];
        add(&mut doc, base, [4.0, 4.0]);
        let mut wide = shape(
            "wide",
            VectorShape::Rect {
                width: 44.0,
                height: 28.0,
                radius: 0.0,
            },
            Some(BLUE),
        );
        wide.clipped = true;
        add(&mut doc, wide, [2.0, 2.0]);
        let pdf = export_pdf_document(&doc).unwrap();
        assert!(
            String::from_utf8_lossy(&pdf).contains("/S /Alpha"),
            "held live"
        );
        let Some(theirs) = ghostscript_rgba(&doc) else {
            eprintln!("skipped: no ghostscript");
            return;
        };
        let page = chitrakar_render::render(&doc).unwrap();
        // Inside the base, what is held shows: blue. In the shadow, past
        // the base, only the shadow does: red.
        for (x, y) in [(10usize, 9usize), (27, 21)] {
            let ours = page.get(x as u32, y as u32).to_srgb8();
            let file = theirs[y * 48 + x];
            assert_eq!(
                ours[2] > ours[0],
                file[2] > file[0],
                "({x}, {y}): the page is {ours:?} and the file {file:?}"
            );
        }
    }

    /// A gradient goes live, as a shading of the engine's own ramp: the
    /// colours ghostscript draws inside a linear gradient are the page's,
    /// and a radial one whose stop is translucent covers what the page
    /// covers, its alpha a soft mask of the same ramp. Both went as
    /// pictures.
    /// A radial gradient whose rings go through axes of their own — an
    /// ellipse at an angle, as a file's radial comes in — is a shading of
    /// the same rings, set in the space the axes undo.
    ///
    /// Held by where along the ramp each pixel is rather than by its
    /// colour: ghostscript draws a radial shading as rings within a
    /// smoothness of its own, up to a device pixel further out than the
    /// rings themselves — with axes or without, this exporter's or any —
    /// which on a steep ramp is a dozen levels of colour and no error of
    /// the file's.
    #[test]
    fn a_radial_with_axes_of_its_own_keeps_its_rings_in_a_pdf() {
        let stop = |offset: f32, r: f32, g: f32, b: f32| chitrakar_doc::GradientStop {
            offset,
            color: AuthoredColor::Srgb { r, g, b, a: 1.0 },
        };
        let stops = vec![
            stop(0.0, 0.1, 0.2, 1.0),
            stop(0.6, 1.0, 0.3, 0.1),
            stop(1.0, 0.2, 0.9, 0.3),
        ];
        for axes in [
            None,
            Some([1.0, 0.0, 0.0, 1.0]),
            Some([2.0, 0.0, 0.0, 2.0]),
            Some([0.8, 0.6, -0.6, 0.8]),
            Some([1.3, 0.6, -0.5, 1.1]),
        ] {
            let mut doc = Document::new(256, 160, chitrakar_color::ColorMode::Rgb);
            let mut slab = shape(
                "slab",
                VectorShape::Rect {
                    width: 200.0,
                    height: 120.0,
                    radius: 0.0,
                },
                None,
            );
            if let NodeKind::Vector { gradient, .. } = &mut slab.kind {
                *gradient = Some(chitrakar_doc::Gradient::Radial {
                    focus: None,
                    center: [0.45, 0.55],
                    radius: 0.5,
                    stops: stops.clone(),
                    spread: Default::default(),
                    axes,
                });
            }
            add(&mut doc, slab, [28.0, 20.0]);
            assert!(
                content_of(&export_pdf_document(&doc).unwrap()).contains(" sh"),
                "drawn live, as a shading"
            );
            let Some(colours) = ghostscript_rgba(&doc) else {
                eprintln!("skipped: no ghostscript");
                return;
            };
            let ramp: Vec<(f32, chitrakar_color::LinearRgba)> = stops
                .iter()
                .map(|s| (s.offset, chitrakar_render::resolve_color(&doc, &s.color)))
                .collect();
            // Where along the ramp a colour is: the nearest of a thousand.
            let along = |c: &[u8]| {
                (0..=1000)
                    .map(|i| i as f32 / 1000.0)
                    .min_by_key(|t| {
                        let r = chitrakar_render::ramp_color(&ramp, *t).to_srgb8();
                        (0..3).map(|k| r[k].abs_diff(c[k]) as u32).sum::<u32>()
                    })
                    .unwrap()
            };
            let page = chitrakar_render::render(&doc).unwrap();
            for y in (32..132).step_by(9) {
                for x in (40..220).step_by(9) {
                    let ours = along(&page.get(x, y).to_srgb8());
                    let file = along(&colours[(y * 256 + x) as usize]);
                    assert!(
                        (ours - file).abs() <= 0.05,
                        "{axes:?} ({x}, {y}): the page is {ours:.3} along the ramp and the file {file:.3}"
                    );
                }
            }
        }
    }

    /// A stop with no alpha left keeps its colour in the file as on the
    /// page: red fading to a clear red is red all the way along, not a
    /// band of black — the shading's samples are read straight out of the
    /// file, so this runs without ghostscript.
    #[test]
    fn a_clear_stop_fades_its_own_colour_in_a_pdf() {
        let stop = |offset: f32, a: f32| chitrakar_doc::GradientStop {
            offset,
            color: AuthoredColor::Srgb {
                r: 1.0,
                g: 0.0,
                b: 0.0,
                a,
            },
        };
        let mut doc = Document::new(64, 40, chitrakar_color::ColorMode::Rgb);
        let mut band = shape(
            "band",
            VectorShape::Rect {
                width: 40.0,
                height: 16.0,
                radius: 0.0,
            },
            Some(RED),
        );
        if let NodeKind::Vector { gradient, .. } = &mut band.kind {
            *gradient = Some(chitrakar_doc::Gradient::Linear {
                from: [0.0, 0.5],
                to: [1.0, 0.5],
                stops: vec![stop(0.0, 1.0), stop(1.0, 0.0)],
                spread: Default::default(),
            });
        }
        add(&mut doc, band, [2.0, 2.0]);
        let pdf = export_pdf_document(&doc).unwrap();
        let find = |from: usize, what: &[u8]| {
            pdf[from..]
                .windows(what.len())
                .position(|w| w == what)
                .map(|at| at + from)
        };
        let mut colours = None;
        let mut from = 0;
        while let Some(at) = find(from, b"/FunctionType 0") {
            let start = find(at, b"stream\n").unwrap() + 7;
            let end = find(start, b"\nendstream").unwrap();
            let mut data = Vec::new();
            ZlibDecoder::new(&pdf[start..end])
                .read_to_end(&mut data)
                .unwrap();
            if data.len() == 256 * 3 {
                colours = Some(data);
                break;
            }
            from = end;
        }
        let colours = colours.expect("the ramp's colours");
        for (i, px) in colours.chunks(3).enumerate().take(255) {
            assert!(
                px[0] >= 250 && px[1] <= 4 && px[2] <= 4,
                "sample {i} of the ramp is {px:?}, not red"
            );
        }
    }

    /// A ramp said over and over is said a period at a time, there and
    /// back for a reflected one, and one of several stops a stop at a time:
    /// a reader looking at a few places of the whole drew it flat.
    #[test]
    fn a_repeated_ramp_is_said_a_piece_at_a_time() {
        let stop = |offset: f32, r: f32| chitrakar_doc::GradientStop {
            offset,
            color: AuthoredColor::Srgb {
                r,
                g: 0.0,
                b: 0.0,
                a: 1.0,
            },
        };
        let written = |spread, to: f32, stops: Vec<chitrakar_doc::GradientStop>| {
            let mut doc = Document::new(64, 40, chitrakar_color::ColorMode::Rgb);
            let mut band = shape(
                "band",
                VectorShape::Rect {
                    width: 40.0,
                    height: 16.0,
                    radius: 0.0,
                },
                Some(RED),
            );
            if let NodeKind::Vector { gradient, .. } = &mut band.kind {
                *gradient = Some(chitrakar_doc::Gradient::Linear {
                    from: [0.25, 0.5],
                    to: [to, 0.5],
                    stops,
                    spread,
                });
            }
            add(&mut doc, band, [2.0, 2.0]);
            String::from_utf8_lossy(&export_pdf_document(&doc).unwrap()).into_owned()
        };
        use chitrakar_doc::Spread;
        let two = || vec![stop(0.0, 0.0), stop(1.0, 1.0)];
        let mirrored = written(Spread::Reflect, 0.5, two());
        assert!(
            mirrored.contains("/Bounds [0.2500000 0.5000000 0.7500000]"),
            "four periods"
        );
        assert!(
            mirrored.contains(
                "/Encode [1.00000 0.00000 0.00000 1.00000 1.00000 0.00000 0.00000 1.00000]"
            ),
            "the first of them, left of the line, the wrong way round"
        );
        let again = written(Spread::Repeat, 0.5, two());
        assert!(again
            .contains("/Encode [0.00000 1.00000 0.00000 1.00000 0.00000 1.00000 0.00000 1.00000]"));
        let three = written(
            Spread::Pad,
            0.5,
            vec![stop(0.0, 0.0), stop(0.6, 1.0), stop(1.0, 0.0)],
        );
        assert!(three.contains("/Bounds [0.6000000]"));
        // No more of them than MuPDF takes in one function: past 256 it
        // drew nothing at all. A stop at a time where that fits, a period
        // at a time where only that does, and one long ramp past it.
        for (to, pieces) in [(0.26, 100), (0.255, 200), (0.252, 1)] {
            let many = written(Spread::Repeat, to, two());
            let said = many.split("/Encode [").nth(1).map_or(1, |e| {
                e.split(']').next().unwrap().split_whitespace().count() / 2
            });
            assert!(
                said <= 240 && said.abs_diff(pieces) <= 2,
                "{to}: {said} pieces for {pieces}"
            );
        }
        assert!(!written(Spread::Pad, 0.5, two()).contains("/FunctionType 3"));
    }

    /// A small blended badge that has to take the page under it into a
    /// picture takes no more than it lies on: the words elsewhere stay
    /// words.
    #[test]
    fn a_badge_leaves_the_rest_of_the_page_as_it_was() {
        let written = |badge: bool, ground: bool| {
            let mut doc = Document::new(300, 200, chitrakar_color::ColorMode::Rgb);
            let rect = |w: f32, h: f32| VectorShape::Rect {
                width: w,
                height: h,
                radius: 0.0,
            };
            if ground {
                add(
                    &mut doc,
                    shape("ground", rect(300.0, 200.0), Some(RED)),
                    [0.0, 0.0],
                );
            }
            add(
                &mut doc,
                shape("live", rect(80.0, 40.0), Some(RED)),
                [10.0, 10.0],
            );
            if badge {
                let mut b = shape("badge", rect(30.0, 20.0), Some(RED));
                b.blend = BlendMode::Multiply;
                let drop = |dx: f32| chitrakar_doc::Effect::DropShadow {
                    dx,
                    dy: 3.0,
                    blur: 0.0,
                    color: RED,
                    opacity: 1.0,
                    spread: 0.0,
                };
                b.effects = vec![drop(3.0), drop(-3.0)];
                add(&mut doc, b, [250.0, 160.0]);
            }
            export_pdf_document(&doc).unwrap()
        };
        for ground in [false, true] {
            let content = content_of(&written(true, ground));
            let bare = content_of(&written(false, ground));
            assert_eq!(content.matches(" Do").count(), 1, "one picture");
            assert_eq!(bare.matches(" Do").count(), 0);
            // All that was drawn without the badge is drawn with it.
            let fills = |c: &str| c.lines().filter(|l| l.trim_end().ends_with('f')).count();
            assert_eq!(fills(&content), fills(&bare), "{content}");
        }
    }

    /// The page under a blended badge is taken as a picture with what a
    /// clone brings there from far off: taken with room for no more than
    /// the badge's own shadow, the picture had the page as it was before
    /// it was retouched.
    #[test]
    fn a_badge_over_a_clone_keeps_what_was_cloned() {
        let rect = |w: f32, h: f32| VectorShape::Rect {
            width: w,
            height: h,
            radius: 0.0,
        };
        // A colour whose three bytes can be looked for: "AzB".
        let mark = AuthoredColor::Srgb {
            r: 65.0 / 255.0,
            g: 122.0 / 255.0,
            b: 66.0 / 255.0,
            a: 1.0,
        };
        let mut doc = Document::new(500, 100, chitrakar_color::ColorMode::Rgb);
        add(
            &mut doc,
            shape("ground", rect(500.0, 100.0), Some(RED)),
            [0.0, 0.0],
        );
        add(
            &mut doc,
            shape("far", rect(80.0, 80.0), Some(mark)),
            [10.0, 10.0],
        );
        let clone = add(
            &mut doc,
            chitrakar_doc::Node::clone_layer("retouch"),
            [0.0, 0.0],
        );
        doc.apply(Command::AddStroke {
            id: clone,
            index: 0,
            on_mask: false,
            stroke: Box::new(chitrakar_doc::PaintStroke {
                points: vec![[440.0, 50.0]],
                radii: vec![30.0],
                color: RED,
                softness: 0.0,
                opacity: 1.0,
                erase: false,
                source: [-390.0, 0.0],
                heal: false,
                clip: None,
            }),
        })
        .unwrap();
        let mut badge = shape("badge", rect(30.0, 20.0), Some(RED));
        badge.blend = BlendMode::Multiply;
        let drop = |dx: f32| chitrakar_doc::Effect::DropShadow {
            dx,
            dy: 3.0,
            blur: 0.0,
            color: RED,
            opacity: 1.0,
            spread: 0.0,
        };
        badge.effects = vec![drop(3.0), drop(-3.0)];
        add(&mut doc, badge, [425.0, 40.0]);
        let marked = all_streams(&export_pdf_document(&doc).unwrap())
            .iter()
            .filter(|s| s.contains("AzBAzBAzB"))
            .count();
        assert_eq!(marked, 2, "the page's picture and the badge's");
    }

    /// A copy, with a shadow of its own, of a blended layer is drawn apart
    /// for the shadow, so its blend meets nothing: over that shadow it was
    /// black.
    #[test]
    fn a_copy_of_a_blend_with_a_shadow_of_its_own_is_a_group() {
        let mut doc = Document::new(120, 80, chitrakar_color::ColorMode::Rgb);
        let rect = VectorShape::Rect {
            width: 30.0,
            height: 20.0,
            radius: 0.0,
        };
        let mut of = shape("of", rect, Some(RED));
        of.blend = BlendMode::Multiply;
        let of = add(&mut doc, of, [10.0, 10.0]);
        let mut copy = shape(
            "copy",
            VectorShape::Rect {
                width: 1.0,
                height: 1.0,
                radius: 0.0,
            },
            None,
        );
        copy.kind = NodeKind::Instance {
            of,
            replaces: Default::default(),
        };
        copy.effects = vec![chitrakar_doc::Effect::DropShadow {
            dx: 4.0,
            dy: 4.0,
            blur: 0.0,
            color: RED,
            opacity: 1.0,
            spread: 0.0,
        }];
        let plain = {
            let mut bare = copy.clone();
            bare.effects.clear();
            let mut doc = doc.clone();
            add(&mut doc, bare, [60.0, 40.0]);
            String::from_utf8_lossy(&export_pdf_document(&doc).unwrap()).into_owned()
        };
        add(&mut doc, copy, [60.0, 40.0]);
        let pdf = String::from_utf8_lossy(&export_pdf_document(&doc).unwrap()).into_owned();
        assert!(!plain.contains("/S /Transparency"), "meets the page");
        assert!(pdf.contains("/S /Transparency"), "a group of its own");
        // And in an SVG its wrapper takes no blend.
        let svg = crate::svg::export_svg(&doc).unwrap();
        let wrapper = svg
            .lines()
            .find(|l| l.contains("filter=\"url("))
            .expect("the shadow's group");
        assert!(!wrapper.contains("mix-blend-mode"), "{wrapper}");
    }

    /// An inside border at least twice as wide as the corners are round is
    /// cut to the shape: moved in, its square corners stood past them.
    #[test]
    fn an_inside_border_round_a_tight_corner_is_cut_to_it() {
        let written = |radius: f32| {
            let mut doc = Document::new(120, 90, chitrakar_color::ColorMode::Rgb);
            let mut card = shape(
                "card",
                VectorShape::Rect {
                    width: 100.0,
                    height: 70.0,
                    radius,
                },
                Some(RED),
            );
            if let NodeKind::Vector { stroke, .. } = &mut card.kind {
                *stroke = serde_json::from_str(
                    r#"{"color":{"Srgb":{"r":0.0,"g":0.0,"b":1.0,"a":1.0}},"width":16.0,"align":"Inside"}"#,
                )
                .unwrap();
            }
            add(&mut doc, card, [10.0, 10.0]);
            content_of(&export_pdf_document(&doc).unwrap())
        };
        assert!(written(8.0).contains("W n\n1 0 0 1 8 8 cm"));
        assert!(!written(9.0).contains("W n\n1 0 0 1 8 8 cm"));
        assert!(!written(0.0).contains("W n\n1 0 0 1 8 8 cm"));
    }

    #[test]
    fn a_gradient_goes_live_as_a_shading_of_the_engines_ramp() {
        let stop = |offset: f32, r: f32, g: f32, b: f32, a: f32| chitrakar_doc::GradientStop {
            offset,
            color: AuthoredColor::Srgb { r, g, b, a },
        };
        let mut doc = Document::new(64, 40, chitrakar_color::ColorMode::Rgb);
        let mut band = shape(
            "band",
            VectorShape::Rect {
                width: 40.0,
                height: 16.0,
                radius: 0.0,
            },
            Some(RED),
        );
        if let NodeKind::Vector { gradient, .. } = &mut band.kind {
            *gradient = Some(chitrakar_doc::Gradient::Linear {
                from: [0.1, 0.2],
                to: [0.9, 0.7],
                stops: vec![
                    stop(0.0, 1.0, 0.1, 0.1, 1.0),
                    stop(0.5, 0.1, 0.8, 0.2, 1.0),
                    stop(1.0, 0.1, 0.2, 1.0, 1.0),
                ],
                spread: Default::default(),
            });
        }
        add(&mut doc, band, [2.0, 2.0]);
        let mut glow = shape("glow", VectorShape::Ellipse { rx: 10.0, ry: 8.0 }, None);
        if let NodeKind::Vector { gradient, .. } = &mut glow.kind {
            *gradient = Some(chitrakar_doc::Gradient::Radial {
                focus: None,
                center: [0.4, 0.45],
                radius: 0.6,
                stops: vec![stop(0.0, 0.1, 0.2, 1.0, 1.0), stop(1.0, 1.0, 0.9, 0.1, 0.2)],
                spread: Default::default(),
                axes: None,
            });
        }
        add(&mut doc, glow, [42.0, 20.0]);

        let pdf = export_pdf_document(&doc).unwrap();
        let content = content_of(&pdf);
        assert!(
            content.matches(" sh").count() == 2 && !content.contains("/Im"),
            "{content}"
        );
        let Some(colours) = ghostscript_rgba(&doc) else {
            eprintln!("skipped: no ghostscript");
            return;
        };
        let page = chitrakar_render::render(&doc).unwrap();
        for y in (5..16).step_by(2) {
            for x in (5..40).step_by(3) {
                let ours = page.get(x, y).to_srgb8();
                let file = colours[(y * 64 + x) as usize];
                let off = (0..3)
                    .map(|c| (ours[c] as i32 - file[c] as i32).abs())
                    .max()
                    .unwrap();
                assert!(
                    off <= 4,
                    "({x}, {y}): the page is {ours:?} and the file {file:?}"
                );
            }
        }
        let (ours, theirs) = (
            engine_alpha(&doc),
            ghostscript_alpha(std::slice::from_ref(&doc)).unwrap(),
        );
        // Inside the ellipse, where the ramp's alpha is all there is to the
        // coverage; its edge is the shape's antialiasing, not the ramp's.
        for y in 20..37usize {
            for x in 42..63usize {
                let (dx, dy) = (
                    (x as f32 + 0.5 - 52.0) / 10.0,
                    (y as f32 + 0.5 - 28.0) / 8.0,
                );
                if dx * dx + dy * dy > 0.7 {
                    continue;
                }
                let i = y * 64 + x;
                assert!(
                    (ours[i] - theirs[0][i]).abs() < 0.03,
                    "({x}, {y}): ghostscript covers {:.3} where the page covers {:.3}",
                    theirs[0][i],
                    ours[i]
                );
            }
        }
    }

    /// In ink, a gradient is a shading in the press profile's own space:
    /// its ramp separated stop by stop as every other colour in the file
    /// is, and drawn where the page draws it. Self-skips without a CMYK
    /// profile or ghostscript.
    #[test]
    fn a_gradient_in_ink_is_a_shading_in_the_press_profile() {
        let Ok(path) = std::env::var("CHITRAKAR_TEST_CMYK_ICC") else {
            eprintln!("skipped: set CHITRAKAR_TEST_CMYK_ICC to run");
            return;
        };
        let mut doc = Document::new(48, 24, chitrakar_color::ColorMode::Rgb);
        doc.set_cmyk_profile(std::fs::read(path).unwrap()).unwrap();
        let mut band = shape(
            "band",
            VectorShape::Rect {
                width: 40.0,
                height: 16.0,
                radius: 0.0,
            },
            Some(RED),
        );
        if let NodeKind::Vector { gradient, .. } = &mut band.kind {
            *gradient = Some(chitrakar_doc::Gradient::Linear {
                from: [0.0, 0.0],
                to: [1.0, 0.0],
                stops: vec![
                    chitrakar_doc::GradientStop {
                        offset: 0.0,
                        color: RED,
                    },
                    chitrakar_doc::GradientStop {
                        offset: 1.0,
                        color: BLUE,
                    },
                ],
                spread: Default::default(),
            });
        }
        add(&mut doc, band, [4.0, 4.0]);
        let pdf = export_pdf_document(&doc).unwrap();
        let file = String::from_utf8_lossy(&pdf);
        assert!(
            file.contains("/ShadingType 2 /ColorSpace 4 0 R")
                && file.contains("/Range [0 1 0 1 0 1 0 1]"),
            "a four-ink shading in the profile's space"
        );
        let Some(theirs) = ghostscript_alpha(std::slice::from_ref(&doc)) else {
            eprintln!("skipped: no ghostscript");
            return;
        };
        let ours = engine_alpha(&doc);
        for (x, y) in [(6usize, 12usize), (24, 12), (42, 12), (24, 2), (24, 22)] {
            let i = y * 48 + x;
            assert!((ours[i] - theirs[0][i]).abs() < 0.03, "({x}, {y})");
        }
    }

    /// A shape with a blend meets the page once, fill and stroke together,
    /// as the engine takes it: a multiplied red stroke over a blue fill on
    /// grey is red times grey where it lies over the fill, not red times
    /// what the blue had already made of the grey — which is nothing.
    #[test]
    fn a_blended_shape_meets_the_page_once_in_a_pdf() {
        let mut doc = Document::new(40, 30, chitrakar_color::ColorMode::Rgb);
        add(
            &mut doc,
            shape(
                "grey",
                VectorShape::Rect {
                    width: 40.0,
                    height: 30.0,
                    radius: 0.0,
                },
                Some(AuthoredColor::Srgb {
                    r: 0.5,
                    g: 0.5,
                    b: 0.5,
                    a: 1.0,
                }),
            ),
            [0.0, 0.0],
        );
        let mut tile = shape(
            "tile",
            VectorShape::Rect {
                width: 24.0,
                height: 16.0,
                radius: 0.0,
            },
            Some(BLUE),
        );
        tile.blend = BlendMode::Multiply;
        if let NodeKind::Vector { stroke, .. } = &mut tile.kind {
            *stroke = Some(chitrakar_doc::Stroke {
                color: RED,
                width: 6.0,
                widths: Vec::new(),
                dash: Vec::new(),
                dash_offset: 0.0,
                cap: Default::default(),
                join: Default::default(),
                start_marker: Default::default(),
                end_marker: Default::default(),
                miter: None,
                gradient: None,
                align: None,
            });
        }
        add(&mut doc, tile, [8.0, 7.0]);
        let Some(file) = ghostscript_rgba(&doc) else {
            eprintln!("skipped: no ghostscript");
            return;
        };
        let page = chitrakar_render::render(&doc).unwrap();
        // On the stroke, inside the tile's edge, where it lies over the fill.
        let (ours, theirs) = (page.get(9, 15).to_srgb8(), file[15 * 40 + 9]);
        assert!(
            ours[0] > 100 && (ours[0] as i32 - theirs[0] as i32).abs() <= 4,
            "the page is {ours:?} and the file {theirs:?}"
        );
    }

    /// A stroke whose width varies along it goes live as the region it
    /// covers, filled in its colour under its own alpha — PDF has no such
    /// stroke, and it went as pixels — over its fill, on a faded layer,
    /// each paint faded as the engine fades it. Ghostscript covers what
    /// the page covers.
    /// Where a dash pattern starts along a line is the phase PDF gives a
    /// dash, and nought says nothing more than PDF's own default.
    #[test]
    fn a_dash_offset_is_the_phase_of_a_dash() {
        let dashed = |offset: f32| {
            let mut doc = Document::new(60, 20, chitrakar_color::ColorMode::Rgb);
            let mut line = shape(
                "line",
                VectorShape::Path {
                    points: vec![[0.0, 0.0], [50.0, 0.0]],
                    closed: false,
                    smooth: false,
                    handles: Vec::new(),
                    subpaths: Vec::new(),
                },
                None,
            );
            if let NodeKind::Vector { stroke, .. } = &mut line.kind {
                *stroke = Some(chitrakar_doc::Stroke {
                    color: RED,
                    width: 3.0,
                    widths: Vec::new(),
                    dash: vec![6.0, 3.0],
                    dash_offset: offset,
                    cap: chitrakar_doc::StrokeCap::Butt,
                    join: Default::default(),
                    start_marker: Default::default(),
                    end_marker: Default::default(),
                    miter: None,
                    gradient: None,
                    align: None,
                });
            }
            add(&mut doc, line, [5.0, 10.0]);
            page_content(&export_pdf_document(&doc).unwrap(), 0)
        };
        assert!(dashed(0.0).contains("[6 3] 0 d"), "{}", dashed(0.0));
        assert!(dashed(2.5).contains("[6 3] 2.5 d"), "{}", dashed(2.5));
    }

    #[test]
    fn a_tapered_stroke_goes_live_as_the_outline_it_covers() {
        let mut doc = Document::new(48, 36, chitrakar_color::ColorMode::Rgb);
        let mut leaf = shape(
            "leaf",
            VectorShape::Path {
                points: vec![[4.0, 18.0], [20.0, 4.0], [42.0, 14.0], [30.0, 32.0]],
                closed: true,
                smooth: false,
                handles: Vec::new(),
                subpaths: Vec::new(),
            },
            Some(BLUE),
        );
        if let NodeKind::Vector { stroke, .. } = &mut leaf.kind {
            *stroke = Some(chitrakar_doc::Stroke {
                color: AuthoredColor::Srgb {
                    r: 0.9,
                    g: 0.2,
                    b: 0.1,
                    a: 0.7,
                },
                width: 6.0,
                widths: vec![1.0, 0.2, 0.8, 0.4],
                dash: Vec::new(),
                dash_offset: 0.0,
                cap: chitrakar_doc::StrokeCap::Round,
                join: chitrakar_doc::StrokeJoin::Round,
                start_marker: Default::default(),
                end_marker: Default::default(),
                miter: None,
                gradient: None,
                align: None,
            });
        }
        leaf.opacity = 0.6;
        add(&mut doc, leaf, [0.0, 0.0]);
        let content = content_of(&export_pdf_document(&doc).unwrap());
        assert!(
            !content.contains("/Im") && !content.contains(" S\n"),
            "{content}"
        );
        let Some(theirs) = ghostscript_alpha(std::slice::from_ref(&doc)) else {
            eprintln!("skipped: no ghostscript");
            return;
        };
        let ours = engine_alpha(&doc);
        let mut worst = (0.0f32, 0, 0);
        for (i, (o, g)) in ours.iter().zip(&theirs[0]).enumerate() {
            let d = (o - g).abs();
            if d > worst.0 {
                worst = (d, i % 48, i / 48);
            }
        }
        assert!(
            worst.0 < 0.03,
            "ghostscript and the page part by {:.3} at ({}, {})",
            worst.0,
            worst.1,
            worst.2
        );
    }

    /// A page filled to its edges and blurred is solid to them: the room a
    /// shadow is worked out over, and the bleed past artwork that ends at
    /// the trim, are not the picture's to be blurred in. Artwork that runs
    /// into the bleed is blurred there too.
    #[test]
    fn a_blur_over_the_page_ends_at_its_edge() {
        let ink = |r: f32| AuthoredColor::Srgb {
            r,
            g: 0.5,
            b: 0.2,
            a: 1.0,
        };
        let rect = |name: &str, w: f32, h: f32, r: f32| {
            let mut n = chitrakar_doc::Node::vector(
                name,
                VectorShape::Rect {
                    width: w,
                    height: h,
                    radius: 0.0,
                },
            );
            if let NodeKind::Vector { fill, .. } = &mut n.kind {
                *fill = Some(ink(r));
            }
            n
        };
        for (bleed, runs) in [(0.0, false), (3.0, false), (3.0, true)] {
            let mut doc = Document::new(90, 60, chitrakar_color::ColorMode::Rgb);
            let root = doc.root();
            let mut photo = if runs {
                rect("photo", 200.0, 200.0, 0.1)
            } else {
                rect("photo", 90.0, 60.0, 0.1)
            };
            if runs {
                photo.transform = Transform::translation(-50.0, -50.0);
            }
            let mut badge = rect("badge", 20.0, 10.0, 0.9);
            badge.transform = Transform::translation(30.0, 20.0);
            badge.effects = vec![chitrakar_doc::Effect::DropShadow {
                dx: 2.0,
                dy: 2.0,
                blur: 3.0,
                color: ink(0.0),
                opacity: 0.8,
                spread: 0.0,
            }];
            let blur = chitrakar_doc::Node::filter(
                "b",
                chitrakar_doc::Filter::GaussianBlur { sigma: 4.0 },
            );
            for (index, node) in [photo, blur, badge].into_iter().enumerate() {
                doc.apply(Command::AddNode {
                    parent: root,
                    index,
                    node: Box::new(node),
                })
                .unwrap();
            }
            let marks = PrintMarks {
                bleed,
                ..PrintMarks::default()
            };
            let pdf = export_pdf_document_marked(&doc, marks).unwrap();
            // The first soft mask is the blurred picture's, if it has one.
            let at = |what: &[u8], from: usize| {
                pdf[from..]
                    .windows(what.len())
                    .position(|w| w == what)
                    .map(|p| p + from)
            };
            let Some(image) = at(b"/DeviceGray", 0) else {
                continue;
            };
            let start = at(b"stream\n", image).unwrap() + 7;
            let head = String::from_utf8_lossy(&pdf[image.saturating_sub(120)..start]).to_string();
            let side = |name: &str| -> usize {
                let v = &head[head.rfind(name).unwrap() + name.len()..];
                v.trim_start()
                    .split(|c: char| !c.is_ascii_digit())
                    .next()
                    .unwrap()
                    .parse()
                    .unwrap()
            };
            let (w, h) = (side("/Width"), side("/Height"));
            // The badge's shadow, where the picture under it has none.
            if (w as f32) < h as f32 * 1.35 {
                continue;
            }
            let mut alpha = Vec::new();
            ZlibDecoder::new(&pdf[start..])
                .read_to_end(&mut alpha)
                .unwrap();
            let least = alpha[(h / 2) * w + 8..(h / 2) * w + w - 8]
                .iter()
                .min()
                .unwrap();
            assert!(
                *least >= 250,
                "bleed {bleed}, runs past {runs}: as little as {least} across {w} by {h}"
            );
        }
    }

    /// Every content stream in a PDF, inflated and joined: a form's
    /// drawing is in its own stream rather than the page's.
    fn pdfish_text(pdf: &[u8]) -> String {
        // Bytes throughout: read as text, a compressed stream's offsets
        // are not the file's.
        let find = |from: usize, what: &[u8]| {
            pdf[from..]
                .windows(what.len())
                .position(|w| w == what)
                .map(|at| at + from)
        };
        let mut out = String::new();
        let mut from = 0;
        while let Some(at) = find(from, b"stream\n") {
            let start = at + 7;
            if at >= 3 && &pdf[at - 3..at] == b"end" {
                from = start;
                continue;
            }
            let Some(end) = find(start, b"\nendstream") else {
                break;
            };
            let mut inflated = String::new();
            if ZlibDecoder::new(&pdf[start..end])
                .read_to_string(&mut inflated)
                .is_ok()
            {
                out.push_str(&inflated);
            }
            from = end;
        }
        out
    }

    /// What ghostscript colours a page is what the engine colours it,
    /// on pages with nothing translucent on them (`opaque_page`), where a
    /// colour that differs is something drawn wrong rather than mixed in
    /// another light.
    ///
    /// It found the pictures a PDF holds dark along every edge: an
    /// image's colour and its soft mask are smoothed apart, and the
    /// transparent pixels' colour was black (`bleed`). Two pixels a page
    /// are allowed for marks thinner than a pixel, which ghostscript
    /// paints every pixel of and the engine covers in part.
    /// A copy of a blended layer, held to the layer under it, lands by the
    /// blend it copies. The hold puts it in a group of its own, isolated,
    /// where the original's blend meets nothing; the group landed by the
    /// copy's own blend, which is Normal, so a copy of a Multiply layer
    /// held to that layer came out of ghostscript its own colours where
    /// the engine multiplies (page 341 of the shifted blends, in Color).
    #[test]
    fn a_held_copy_of_a_blended_layer_lands_by_its_blend() {
        let mut doc = Document::new(40, 30, chitrakar_color::ColorMode::Rgb);
        let root = doc.root();
        let rect = |name: &str, w: f32, h: f32, at: (f32, f32), colour: [f32; 3]| {
            let mut n = chitrakar_doc::Node::vector(
                name,
                chitrakar_doc::VectorShape::Rect {
                    width: w,
                    height: h,
                    radius: 0.0,
                },
            );
            if let NodeKind::Vector { fill, .. } = &mut n.kind {
                *fill = Some(AuthoredColor::Srgb {
                    r: colour[0],
                    g: colour[1],
                    b: colour[2],
                    a: 1.0,
                });
            }
            n.transform = Transform::translation(at.0, at.1);
            n
        };
        let put = |doc: &mut Document, node: chitrakar_doc::Node| {
            let index = doc.children_of(root).unwrap().len();
            doc.apply(chitrakar_doc::Command::AddNode {
                parent: root,
                index,
                node: Box::new(node),
            })
            .unwrap();
            doc.children_of(root).unwrap()[index]
        };
        put(
            &mut doc,
            rect("ground", 40.0, 30.0, (0.0, 0.0), [0.9, 0.8, 0.3]),
        );
        let mut over = rect("over", 20.0, 16.0, (5.0, 5.0), [0.3, 0.6, 0.9]);
        over.blend = BlendMode::Multiply;
        let over = put(&mut doc, over);
        let mut copy = chitrakar_doc::Node::instance("copy", over);
        copy.transform = Transform::translation(8.0, 6.0);
        copy.clipped = true;
        put(&mut doc, copy);
        let Some(theirs) = ghostscript_rgba(&doc) else {
            eprintln!("skipped: no ghostscript");
            return;
        };
        let ours = chitrakar_render::render(&doc).unwrap();
        // Where the copy is held over the layer: multiplied twice.
        let (x, y) = (20u32, 15u32);
        let (o, t) = (ours.get(x, y).to_srgb8(), theirs[(y * 40 + x) as usize]);
        assert!(
            (0..3).all(|q| o[q].abs_diff(t[q]) <= 6),
            "the engine {o:?}, ghostscript {t:?}"
        );
    }

    #[test]
    fn ghostscript_colours_an_opaque_page_as_the_engine_does() {
        for seed in 0..300u64 {
            let doc = chitrakar_doc::fixture::opaque_page(seed);
            let Some(theirs) = ghostscript_rgba(&doc) else {
                return;
            };
            let ours = chitrakar_render::render(&doc).unwrap();
            let (w, h) = (doc.meta.width as i32, doc.meta.height as i32);
            let px = |x: i32, y: i32| ours.get(x as u32, y as u32).to_srgb8();
            let mut off = Vec::new();
            for y in 1..h - 1 {
                for x in 1..w - 1 {
                    let c = px(x, y);
                    // Opaque, and flat round about: an edge is the
                    // coverage audit's to judge.
                    let flat = c[3] == 255
                        && (-1..=1).all(|j| {
                            (-1..=1).all(|i| {
                                let n = px(x + i, y + j);
                                (0..4).all(|k| n[k].abs_diff(c[k]) <= 3)
                            })
                        });
                    if !flat {
                        continue;
                    }
                    // And flat in ghostscript's picture too. Small type
                    // set turned along a curve lands a pixel apart in the
                    // two rasterizers — the glyphs placed the same, their
                    // edges not — so a pixel beside a letter in one is on
                    // its edge in the other. A colour put in the wrong
                    // place is still caught: inside it both are flat.
                    let t0 = theirs[(y * w + x) as usize];
                    let theirs_flat = (-1..=1).all(|j| {
                        (-1..=1).all(|i| {
                            let n = theirs[((y + j) * w + x + i) as usize];
                            (0..3).all(|k| n[k].abs_diff(t0[k]) <= 3)
                        })
                    });
                    if !theirs_flat {
                        continue;
                    }
                    // Ghostscript draws on white, opaque everywhere.
                    let t = theirs[(y * w + x) as usize];
                    if (0..3).any(|q| c[q].abs_diff(t[q]) > 20) {
                        off.push((x, y, c, t));
                    }
                }
            }
            assert!(
                off.len() <= 2,
                "page {seed}: {} flat pixels ghostscript colours otherwise, the first at \
                 ({}, {}) — the engine {:?}, ghostscript {:?}",
                off.len(),
                off[0].0,
                off[0].1,
                off[0].2,
                off[0].3
            );
        }
    }

    /// The same opaque pages with their blends put back
    /// (`crate::blended_page`), all sixteen modes and inside frames too:
    /// ghostscript brings each blended layer down on what the engine
    /// brings it down on. It found a group holding a blended layer drawn
    /// straight onto the page, where the engine isolates such a group —
    /// a Saturation layer in a group took its colour from the page — and
    /// such a group is a transparency group of its own now. A frame is a
    /// clip here rather than a group, so a blend inside a plain frame
    /// reaches the page as it does on the engine's page; and ghostscript
    /// works the four non-separable modes as the W3C does, as the engine
    /// does, which resvg does not.
    #[test]
    fn ghostscript_blends_an_opaque_page_as_the_engine_does() {
        let mut blended = 0;
        for seed in 0..300u64 {
            let doc = crate::blended_page(seed, false, false);
            blended += doc
                .nodes()
                .filter(|(_, n)| n.visible && n.blend != chitrakar_doc::BlendMode::Normal)
                .count();
            let Some(theirs) = ghostscript_rgba(&doc) else {
                return;
            };
            let ours = chitrakar_render::render(&doc).unwrap();
            let (w, h) = (doc.meta.width as i32, doc.meta.height as i32);
            let px = |x: i32, y: i32| ours.get(x as u32, y as u32).to_srgb8();
            let mut off = Vec::new();
            for y in 1..h - 1 {
                for x in 1..w - 1 {
                    let c = px(x, y);
                    let flat = c[3] == 255
                        && (-1..=1).all(|j| {
                            (-1..=1).all(|i| {
                                let n = px(x + i, y + j);
                                (0..4).all(|k| n[k].abs_diff(c[k]) <= 3)
                            })
                        });
                    if !flat {
                        continue;
                    }
                    // And flat in ghostscript's picture too. Small type
                    // set turned along a curve lands a pixel apart in the
                    // two rasterizers — the glyphs placed the same, their
                    // edges not — so a pixel beside a letter in one is on
                    // its edge in the other. A colour put in the wrong
                    // place is still caught: inside it both are flat.
                    let t0 = theirs[(y * w + x) as usize];
                    let theirs_flat = (-1..=1).all(|j| {
                        (-1..=1).all(|i| {
                            let n = theirs[((y + j) * w + x + i) as usize];
                            (0..3).all(|k| n[k].abs_diff(t0[k]) <= 3)
                        })
                    });
                    if !theirs_flat {
                        continue;
                    }
                    let t = theirs[(y * w + x) as usize];
                    if (0..3).any(|q| c[q].abs_diff(t[q]) > 20) {
                        off.push((x, y, c, t));
                    }
                }
            }
            assert!(
                off.len() <= 2,
                "page {seed}: {} flat pixels ghostscript blends otherwise, the first at \
                 ({}, {}) — the engine {:?}, ghostscript {:?}",
                off.len(),
                off[0].0,
                off[0].1,
                off[0].2,
                off[0].3
            );
        }
        assert!(blended > 150, "asked of enough blends ({blended})");
    }

    /// What is not painted in a picture takes the colour beside it, and
    /// what is painted keeps its own.
    #[test]
    fn a_pictures_colour_is_carried_past_its_edge() {
        // A 4×1 strip: red, half-covered blue, then two transparent.
        let px = [255, 0, 0, 255, 0, 0, 255, 128, 0, 0, 0, 0, 0, 0, 0, 0];
        let out = bleed(4, 1, &px).unwrap();
        assert_eq!(&out[..8], &px[..8], "painted pixels are left alone");
        assert_eq!(
            &out[8..12],
            &[0, 0, 255, 0],
            "the next takes the blue beside it"
        );
        assert_eq!(&out[12..], &[0, 0, 255, 0], "and the one after, from that");
        assert!(
            bleed(1, 1, &[1, 2, 3, 255]).is_none(),
            "nothing to do when all is painted"
        );
    }

    /// Every frame's page in a PDF of the frames shows what exporting the
    /// frame as a picture shows (`artboard_pixels`), in colour, on pages
    /// with nothing translucent on them.
    ///
    /// Fourteen of seventy-six frames came out wrong, every one of them
    /// mostly white. A frame held to the layer under it was put on its
    /// page with every other layer hidden, that one included, and showed
    /// nothing; and what went as pixels was rendered over the document's
    /// own rectangle rather than the frame's, so a frame reaching past the
    /// document's edge was cut off there on its own page.
    #[test]
    fn each_frames_page_is_the_frame_as_its_own_picture() {
        if std::process::Command::new("gs")
            .arg("--version")
            .output()
            .is_err()
        {
            return;
        }
        let mut frames = 0;
        for seed in 0..300u64 {
            let doc = chitrakar_doc::fixture::opaque_page(seed);
            // (In the order they stand in, which is the file's.)
            let boards = frames_of(&doc);
            if boards.is_empty() {
                continue;
            }
            let dir = std::env::temp_dir()
                .join(format!("chitrakar-frames-{}-{seed}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("f.pdf"), export_pdf_frames(&doc).unwrap()).unwrap();
            let ok = std::process::Command::new("gs")
                .args([
                    "-q",
                    "-dNOPAUSE",
                    "-dBATCH",
                    "-dSAFER",
                    "-sDEVICE=png16m",
                    "-r72",
                ])
                .args([
                    "-dGraphicsAlphaBits=4",
                    "-dTextAlphaBits=4",
                    "-dDOINTERPOLATE",
                ])
                .arg(format!("-sOutputFile={}", dir.join("p%d.png").display()))
                .arg(dir.join("f.pdf"))
                .status()
                .unwrap()
                .success();
            assert!(ok, "ghostscript accepted the file");
            for (k, &id) in boards.iter().enumerate() {
                // Turned or scaled as well: the page is the frame upright
                // at its size on the page, which is the picture's grid.
                frames += 1;
                let ours = chitrakar_render::artboard_pixels(&doc, id, 1.0)
                    .unwrap()
                    .unwrap();
                let theirs =
                    crate::decode(&std::fs::read(dir.join(format!("p{}.png", k + 1))).unwrap())
                        .unwrap();
                let (w, h) = (
                    ours.width.min(theirs.width) as i32,
                    ours.height.min(theirs.height) as i32,
                );
                let px = |x: i32, y: i32| ours.get(x as u32, y as u32).to_srgb8();
                let mut off = Vec::new();
                for y in 1..h - 1 {
                    for x in 1..w - 1 {
                        let c = px(x, y);
                        let flat = c[3] == 255
                            && (-1..=1).all(|j| {
                                (-1..=1).all(|i| {
                                    let q = px(x + i, y + j);
                                    (0..4).all(|k| q[k].abs_diff(c[k]) <= 3)
                                })
                            });
                        if !flat {
                            continue;
                        }
                        let o = ((y as u32 * theirs.width + x as u32) * 4) as usize;
                        let t = &theirs.rgba8[o..o + 3];
                        if (0..3).any(|q| c[q].abs_diff(t[q]) > 20) {
                            off.push((x, y, c, [t[0], t[1], t[2]]));
                        }
                    }
                }
                assert!(
                    off.len() <= 2,
                    "page {seed}, frame {id:?}: {} flat pixels its page colours otherwise, \
                     the first at ({}, {}) — the picture {:?}, the page {:?}",
                    off.len(),
                    off[0].0,
                    off[0].1,
                    off[0].2,
                    off[0].3
                );
            }
            let _ = std::fs::remove_dir_all(&dir);
        }
        assert!(frames > 100, "enough frames were asked about ({frames})");
    }

    /// A press PDF read back is what the engine's soft proof shows, on
    /// pages with nothing translucent on them: ghostscript's reading of
    /// the ink, against the engine's page carried to the press and back
    /// through the same profile. Ghostscript is asked not to compensate
    /// for black, which the proof does not do either — with it, every
    /// shadow on every page reads deeper, the press's black taken as the
    /// screen's.
    ///
    /// It found the page blending in the reader's own space: with no
    /// transparency group of its own, a page in ink had what a group
    /// brought down — a held layer, a faded group, a blended shape —
    /// mixed in ghostscript's RGB, the ink taken there by a route of the
    /// reader's choosing, and those layers came out deeper in their
    /// shadows than the rest of the same page. Five pixels a page are
    /// allowed for a hairline of a self-crossing path, which ghostscript
    /// paints heavier than the engine. Self-skips without a CMYK profile
    /// (`CHITRAKAR_TEST_CMYK_ICC`) or without `gs`.
    #[test]
    fn ghostscript_reads_ink_as_the_proof_shows_it() {
        let Ok(path) = std::env::var("CHITRAKAR_TEST_CMYK_ICC") else {
            eprintln!("skipped: set CHITRAKAR_TEST_CMYK_ICC to run");
            return;
        };
        if std::process::Command::new("gs")
            .arg("--version")
            .output()
            .is_err()
        {
            return;
        }
        let icc = std::fs::read(path).unwrap();
        let proof = chitrakar_color::cms::ProofCms::new(&icc).unwrap();
        for seed in 0..120u64 {
            let mut doc = chitrakar_doc::fixture::opaque_page(seed);
            doc.set_cmyk_profile(icc.clone()).unwrap();
            let dir =
                std::env::temp_dir().join(format!("chitrakar-ink-{}-{seed}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("p.pdf"), export_pdf_document(&doc).unwrap()).unwrap();
            let ok = std::process::Command::new("gs")
                .args([
                    "-q",
                    "-dNOPAUSE",
                    "-dBATCH",
                    "-dSAFER",
                    "-sDEVICE=png16m",
                    "-r72",
                ])
                .args([
                    "-dGraphicsAlphaBits=4",
                    "-dTextAlphaBits=4",
                    "-dDOINTERPOLATE",
                    "-dBlackPtComp=0",
                ])
                .arg(format!("-sOutputFile={}", dir.join("p.png").display()))
                .arg(dir.join("p.pdf"))
                .status()
                .unwrap()
                .success();
            assert!(ok, "ghostscript accepted the file");
            let theirs = crate::decode(&std::fs::read(dir.join("p.png")).unwrap()).unwrap();
            let _ = std::fs::remove_dir_all(&dir);
            let page = chitrakar_render::render(&doc).unwrap();
            let mut ours: Vec<u8> = page.pixels.iter().flat_map(|p| p.to_srgb8()).collect();
            proof.proof_rgba8(&mut ours, false);
            let (w, h) = (doc.meta.width as i32, doc.meta.height as i32);
            let px = |x: i32, y: i32| {
                let k = ((y * w + x) * 4) as usize;
                [ours[k], ours[k + 1], ours[k + 2], ours[k + 3]]
            };
            let mut off = Vec::new();
            for y in 1..h - 1 {
                for x in 1..w - 1 {
                    let c = px(x, y);
                    let flat = c[3] == 255
                        && (-1..=1).all(|j| {
                            (-1..=1).all(|i| {
                                let q = px(x + i, y + j);
                                (0..4).all(|k| q[k].abs_diff(c[k]) <= 3)
                            })
                        });
                    if !flat {
                        continue;
                    }
                    let k = ((y * w + x) * 4) as usize;
                    let t = &theirs.rgba8[k..k + 3];
                    if (0..3).any(|q| c[q].abs_diff(t[q]) > 20) {
                        off.push((x, y, c, [t[0], t[1], t[2]]));
                    }
                }
            }
            assert!(
                off.len() <= 5,
                "page {seed}: {} flat pixels ghostscript reads otherwise, the first at \
                 ({}, {}) — the proof {:?}, ghostscript {:?}",
                off.len(),
                off[0].0,
                off[0].1,
                off[0].2,
                off[0].3
            );
        }
    }

    /// A page of gradients reaching past their ends — a line reflected, a
    /// line repeated and rings with axes of their own repeated — drawn
    /// large, and its ramp.
    fn spread_page() -> (Document, Vec<(f32, chitrakar_color::LinearRgba)>) {
        use chitrakar_doc::Spread::*;
        let stop = |offset: f32, r: f32, g: f32, b: f32| chitrakar_doc::GradientStop {
            offset,
            color: AuthoredColor::Srgb { r, g, b, a: 1.0 },
        };
        let stops = vec![
            stop(0.0, 0.1, 0.2, 1.0),
            stop(0.5, 1.0, 0.3, 0.1),
            stop(1.0, 0.95, 0.95, 0.9),
        ];
        let mut doc = Document::new(300, 120, chitrakar_color::ColorMode::Rgb);
        for (i, g) in [
            chitrakar_doc::Gradient::Linear {
                from: [0.1, 0.2],
                to: [0.35, 0.4],
                stops: stops.clone(),
                spread: Reflect,
            },
            chitrakar_doc::Gradient::Linear {
                from: [0.1, 0.2],
                to: [0.35, 0.4],
                stops: stops.clone(),
                spread: Repeat,
            },
            chitrakar_doc::Gradient::Radial {
                focus: None,
                center: [0.5, 0.5],
                radius: 0.2,
                stops: stops.clone(),
                axes: Some([1.2, 0.3, -0.2, 0.9]),
                spread: Repeat,
            },
        ]
        .into_iter()
        .enumerate()
        {
            let root = doc.root();
            let mut node = chitrakar_doc::Node::vector(
                "g",
                VectorShape::Rect {
                    width: 84.0,
                    height: 96.0,
                    radius: 0.0,
                },
            );
            if let NodeKind::Vector { fill, gradient, .. } = &mut node.kind {
                *fill = None;
                *gradient = Some(g);
            }
            let at = doc.children_of(root).unwrap().len();
            doc.apply(Command::AddNode {
                parent: root,
                index: at,
                node: Box::new(node),
            })
            .unwrap();
            let id = doc.children_of(root).unwrap()[at];
            doc.apply(Command::SetTransform {
                id,
                transform: Transform::translation(8.0 + 100.0 * i as f32, 12.0),
            })
            .unwrap();
        }
        let ramp = stops
            .iter()
            .map(|s| (s.offset, chitrakar_render::resolve_color(&doc, &s.color)))
            .collect();
        (doc, ramp)
    }

    /// Where along a ramp a colour is: the nearest of a thousand.
    fn along_ramp(ramp: &[(f32, chitrakar_color::LinearRgba)], c: &[u8]) -> f32 {
        (0..=1000)
            .map(|i| i as f32 / 1000.0)
            .min_by_key(|t| {
                let r = chitrakar_render::ramp_color(ramp, *t).to_srgb8();
                (0..3).map(|k| r[k].abs_diff(c[k]) as u32).sum::<u32>()
            })
            .unwrap()
    }

    /// A gradient repeated two hundred times across its shape is carried
    /// across all of it: held to 64 periods, a page striped every twelve
    /// pixels went flat past the 64th stripe.
    #[test]
    fn a_gradient_repeated_hundreds_of_times_reaches_across_its_shape() {
        let mut doc = Document::new(1200, 100, chitrakar_color::ColorMode::Rgb);
        let stop = |offset: f32, r: f32| chitrakar_doc::GradientStop {
            offset,
            color: AuthoredColor::Srgb {
                r,
                g: 0.2,
                b: 0.9,
                a: 1.0,
            },
        };
        let mut node = chitrakar_doc::Node::vector(
            "stripes",
            VectorShape::Rect {
                width: 1200.0,
                height: 100.0,
                radius: 0.0,
            },
        );
        if let NodeKind::Vector { fill, gradient, .. } = &mut node.kind {
            *fill = None;
            *gradient = Some(chitrakar_doc::Gradient::Linear {
                from: [0.0, 0.0],
                to: [0.005, 0.0],
                stops: vec![stop(0.0, 0.0), stop(1.0, 1.0)],
                spread: chitrakar_doc::Spread::Repeat,
            });
        }
        add(&mut doc, node, [0.0, 0.0]);
        let pdf = export_pdf_document(&doc).unwrap();
        let text = String::from_utf8_lossy(&pdf);
        let at = text.find("/Coords [").expect("a shading");
        let coords: Vec<f32> = text[at + 9..]
            .split(']')
            .next()
            .unwrap()
            .split_whitespace()
            .filter_map(|n| n.parse().ok())
            .collect();
        assert!(
            coords[2] - coords[0] >= 0.99,
            "the shading reaches across: {coords:?}"
        );
    }

    /// Gradients reaching past their ends are shadings stretched over the
    /// periods the shape reaches, holding the ramp with the spread
    /// already in it, since PDF's own extension only pads.
    #[test]
    fn a_gradients_spread_is_stretched_over_its_periods_in_a_pdf() {
        let (doc, ramp) = spread_page();
        let Some(colours) = ghostscript_rgba(&doc) else {
            eprintln!("skipped: no ghostscript");
            return;
        };
        let page = chitrakar_render::render(&doc).unwrap();
        let mut asked = 0;
        for y in (16..104).step_by(5) {
            for x in (12..290).step_by(5) {
                if page.get(x, y).a < 0.999 {
                    continue;
                }
                let ours = along_ramp(&ramp, &page.get(x, y).to_srgb8());
                if !(0.06..=0.94).contains(&ours) {
                    continue;
                }
                let file = along_ramp(&ramp, &colours[(y * 300 + x) as usize]);
                assert!(
                    (ours - file).abs() <= 0.05,
                    "({x}, {y}): the page is {ours:.3} along the ramp and the file {file:.3}"
                );
                asked += 1;
            }
        }
        assert!(asked > 300, "asked of enough of it ({asked})");
    }

    /// Rings that start off their centre are shadings whose first circle
    /// is the focus, of no size — with axes of their own, reflected, and
    /// from a focus set past the outer ring and held inside it — and
    /// ghostscript draws each ring where the engine does.
    #[test]
    fn a_radials_focus_is_where_its_shading_starts() {
        let doc = chitrakar_doc::fixture::focal_page();
        let first = doc.children_of(doc.root()).unwrap()[0];
        let Ok(NodeKind::Vector {
            gradient: Some(g), ..
        }) = doc.node(first).map(|n| &n.kind)
        else {
            panic!("a gradient first");
        };
        let ramp: Vec<_> = g
            .stops()
            .iter()
            .map(|s| (s.offset, chitrakar_render::resolve_color(&doc, &s.color)))
            .collect();
        let Some(colours) = ghostscript_rgba(&doc) else {
            eprintln!("skipped: no ghostscript");
            return;
        };
        let page = chitrakar_render::render(&doc).unwrap();
        let mut asked = 0;
        for y in (14..106).step_by(3) {
            for x in (10..290).step_by(3) {
                if page.get(x, y).a < 0.999 {
                    continue;
                }
                let ours = along_ramp(&ramp, &page.get(x, y).to_srgb8());
                if !(0.06..=0.94).contains(&ours) {
                    continue;
                }
                // Nor where the ramp runs most of its length in a pixel —
                // beside a focus held at the ring's edge — since there a
                // reader's rounding of where a pixel is decides it.
                let steep =
                    [(x - 1, y), (x + 1, y), (x, y - 1), (x, y + 1)]
                        .iter()
                        .any(|&(a, b)| {
                            (along_ramp(&ramp, &page.get(a, b).to_srgb8()) - ours).abs() > 0.15
                        });
                if steep {
                    continue;
                }
                let file = along_ramp(&ramp, &colours[(y * 300 + x) as usize]);
                assert!(
                    (ours - file).abs() <= 0.05,
                    "({x}, {y}): the page is {ours:.3} along the ramp and the file {file:.3}"
                );
                asked += 1;
            }
        }
        assert!(asked > 1000, "asked of enough of it ({asked})");
    }

    /// A photograph goes in as a JPEG where it may, and a flat picture and
    /// one asked for exactly do not.
    #[test]
    fn a_photograph_is_written_as_a_jpeg() {
        let page = |flat: bool| {
            let mut doc = Document::new(200, 200, chitrakar_color::ColorMode::Rgb);
            let mut px = Vec::new();
            for y in 0..200u32 {
                for x in 0..200u32 {
                    let v = if flat { 90 } else { x * 7 + y * 3 + x * y / 9 };
                    px.extend([(v % 251) as u8, (x + y / 2) as u8, (y + x / 3) as u8, 255]);
                    if flat {
                        let at = px.len() - 4;
                        px[at..].copy_from_slice(&[90, 40, 20, 255]);
                    }
                }
            }
            let id = doc.add_resource(200, 200, px);
            let raster = chitrakar_doc::RasterRef {
                resource_id: id,
                width: 200,
                height: 200,
                corners: None,
                develop: None,
            };
            doc.apply(Command::AddNode {
                parent: doc.root(),
                index: 0,
                node: Box::new(chitrakar_doc::Node::raster("photo", raster)),
            })
            .unwrap();
            doc
        };
        let has = |pdf: &[u8]| pdf.windows(9).any(|w| w == b"DCTDecode");
        let write = |doc: &Document, jpeg: u8| {
            let marks = PrintMarks {
                jpeg,
                ..PrintMarks::default()
            };
            export_pdf_document_marked(doc, marks).unwrap()
        };
        let photo = page(false);
        let (lossy, exact) = (write(&photo, 92), write(&photo, 0));
        assert!(has(&lossy) && !has(&exact));
        assert!(lossy.len() < exact.len());
        assert!(!has(&write(&page(true), 92)), "a flat one is kept exact");
    }
}
