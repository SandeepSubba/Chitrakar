//! SVG export: vector layers export as live SVG elements (the point of a
//! vector editor), rasters embed as data-URI images, text as `<text>`.
//!
//! Faithful subset, honestly scoped: groups carry opacity and blend
//! (`mix-blend-mode`); adjustment and filter layers have no SVG equivalent
//! that matches our compositing and are skipped with a comment; a mask
//! travels as a picture of what it lets through, since SVG has no mask
//! shaped like ours — the artwork under it stays live.

use chitrakar_color::AuthoredColor;
use chitrakar_doc::{
    BlendMode, DocError, Document, Gradient, NodeId, NodeKind, Transform, VectorShape,
};
use std::fmt::Write;

/// Serialize the document's renderable tree as an SVG string.
pub fn export_svg(doc: &Document) -> Result<String, DocError> {
    let grouped = doc.runs_as_groups();
    let doc = grouped.as_ref().unwrap_or(doc);
    LAYER_IDS.with(|ids| ids.borrow_mut().clear());
    DEF_IDS.with(|ids| ids.borrow_mut().clear());
    WITHIN.with(|w| w.borrow_mut().clear());
    let mut out = String::new();
    // Text is set at our own advances, its underlines and strikes drawn
    // as rects at our positions and its lines pinned where they start; a
    // browser asked for nothing rounds every advance to a whole pixel
    // (Chromium on Linux), and a heading's strike began seven pixels
    // short of its words. Asked for geometric precision it sets them as
    // we do.
    let _ = write!(
        out,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}" text-rendering="geometricPrecision">"#,
        w = doc.meta.width,
        h = doc.meta.height
    );
    out.push('\n');
    // Gradients are referenced by url(#id), so the body is written first and
    // the defs it asked for are spliced in ahead of it.
    let mut body = String::new();
    let mut defs = String::new();
    write_children(
        doc,
        doc.root(),
        &mut body,
        1,
        &mut defs,
        Transform::default(),
        "",
    )?;
    if !defs.is_empty() {
        let _ = write!(out, "  <defs>\n{defs}  </defs>\n");
    }
    out.push_str(&body);
    // Last, where a style still applies to all of the page and the faces'
    // long lines are out of the way of anybody reading the markup.
    let faces = carried_faces(doc);
    if !faces.is_empty() {
        let _ = writeln!(out, "  <style>{}</style>", escape_xml(&faces));
    }
    out.push_str("</svg>\n");
    Ok(out)
}

/// The faces the page's text is set in, carried inside it as
/// `@font-face` rules under the names the text asks for: a face loaded
/// into the editor is on no other machine, and the one it comes with
/// is on few — set in another, a line ran to a different width and
/// right-aligned text no longer lined up. Only the glyphs used travel,
/// where the face can be cut down. A bold or an italic the face does
/// not have is left for the reader to make, as the editor makes it.
fn carried_faces(doc: &Document) -> String {
    type Key = (String, bool, bool, String);
    // Its file, the glyphs asked of it, and, as long as all of them are set
    // letter by letter, how.
    type Asked = (
        &'static [u8],
        std::collections::BTreeSet<u16>,
        Option<chitrakar_render::text::PlainSetting>,
    );
    let mut faces: std::collections::BTreeMap<Key, Asked> = std::collections::BTreeMap::new();
    // Not a hidden layer's (nor one inside a hidden group), which the
    // file does not draw: its face went in all the same, cut to the very
    // letters of the hidden words. One a live copy draws is drawn.
    let copied: std::collections::HashSet<chitrakar_doc::NodeId> = doc
        .nodes()
        .filter_map(|(_, n)| match n.kind {
            NodeKind::Instance { of, .. } => Some(of),
            _ => None,
        })
        .collect();
    let drawn = |mut id: chitrakar_doc::NodeId| {
        let mut shown = true;
        for _ in 0..chitrakar_doc::MAX_DEPTH + 2 {
            if copied.contains(&id) {
                return true;
            }
            if doc.node(id).is_ok_and(|n| !n.visible) {
                shown = false;
            }
            match doc.parent_of(id) {
                Some(up) if up != id => id = up,
                _ => break,
            }
        }
        shown
    };
    // Where a bold or an italic cut lacks letters that join those beside
    // them — Arabic, in a face whose italic is Latin — a reader has them from
    // no other face as they are set, and they were boxes: the cut is not
    // given at all there, and the reader leans or thickens the family's own
    // face, which has them.
    let mut whole: std::collections::HashMap<(String, bool, bool), (String, &'static [u8])> =
        Default::default();
    for (id, node) in doc.nodes() {
        let NodeKind::Text(spec) = &node.kind else {
            continue;
        };
        if !(drawn(*id) && (spec.bold || spec.italic || !spec.runs.is_empty())) {
            continue;
        }
        for run in chitrakar_render::text::placed(spec).runs {
            let joins = |c: char| !chitrakar_render::text::stands_alone(c);
            if run.made && run.glyphs.iter().any(|g| g.text.chars().any(joins)) {
                let own = (run.face.name.clone(), run.face.bytes);
                whole.insert((run.family.clone(), run.bold, run.italic), own);
            }
        }
    }
    for (id, node) in doc.nodes() {
        let NodeKind::Text(spec) = &node.kind else {
            continue;
        };
        if !drawn(*id) {
            continue;
        }
        // What a reader may ask of a face is asked of the block's whole
        // text, so once a face is enough: asked once a run, 1,600 styled
        // runs on 40,000 letters shaped them all 1,600 times (23 s).
        let mut asked: std::collections::HashSet<(usize, String)> = Default::default();
        // (And the hyphen, where a word of it is broken by one.)
        let hyphen = spec.width > 0.0 && (!spec.hyphens.is_empty() || spec.text.contains('\u{AD}'));
        let words = format!("{}{}", spec.text, if hyphen { "-" } else { "" });
        let by_stretch = chitrakar_render::text::glyphs_by_stretch(spec);
        for run in chitrakar_render::text::placed(spec).runs {
            let style = (run.family.clone(), run.bold, run.italic);
            if let Some((name, bytes)) = whole.get(&style).filter(|_| !run.made) {
                if asked.insert((bytes.as_ptr() as usize, name.clone())) {
                    let entry = faces
                        .entry((run.family.clone(), false, false, name.clone()))
                        .or_insert_with(|| (bytes, Default::default(), None));
                    entry.2 = None;
                    let all = chitrakar_render::text::glyphs_a_reader_may_ask(bytes, &words);
                    entry.1.extend(all);
                }
                continue;
            }
            let key = (
                run.family.clone(),
                run.bold && run.thicken == 0.0,
                run.italic && run.lean == 0.0,
                run.face.name.clone(),
            );
            let entry = faces
                .entry(key)
                .or_insert_with(|| (run.face.bytes, Default::default(), Some(Default::default())));
            entry.1.extend(run.glyphs.iter().map(|g| g.id));
            // And what a browser may ask of the face that this did not set.
            if asked.insert((run.face.bytes.as_ptr() as usize, run.face.name.clone())) {
                entry
                    .1
                    .extend(chitrakar_render::text::glyphs_a_reader_may_ask(
                        run.face.bytes,
                        &words,
                    ));
                // As long as all of it is set letter by letter, a small face
                // will do; what is not here at all is another face's.
                let plainly = entry.2.as_mut().is_some_and(|plain| {
                    chitrakar_render::text::set_plainly(run.face.bytes, &words, plain)
                });
                if !plainly {
                    entry.2 = None;
                }
                if let Some(more) = by_stretch.get(&run.face.name) {
                    entry.1.extend(more);
                }
            }
        }
    }
    let mut css = String::new();
    for ((family, bold, italic, _), (bytes, glyphs, plain)) in faces {
        // Of a collection, its first face — the one drawn — and no more:
        // a whole .ttc made a file of 22 MB a browser would not load.
        // A few letters set plainly go with only what sets them.
        let cut = plain
            .and_then(|plain| crate::subset::small_face(bytes, &plain))
            .or_else(|| crate::subset::subset_ttf_for_web(bytes, &glyphs))
            .or_else(|| crate::subset::as_it_stands(bytes));
        let bytes = cut.as_deref().unwrap_or(bytes);
        let kind = if bytes.starts_with(b"OTTO") {
            "otf"
        } else {
            "ttf"
        };
        let _ = write!(
            css,
            r#"@font-face{{font-family:"{}";{}{}src:url(data:font/{kind};base64,{}) format("{}")}}"#,
            // A line break or a tab in the name is a space, as a reader
            // reads it in the text's own attribute: kept, it ended the
            // CSS string, and every face after it was lost.
            family
                .replace(|c: char| c.is_control(), " ")
                .replace('\\', "\\\\")
                .replace('"', "\\\""),
            if bold { "font-weight:bold;" } else { "" },
            if italic { "font-style:italic;" } else { "" },
            base64(bytes),
            if kind == "otf" {
                "opentype"
            } else {
                "truetype"
            },
        );
    }
    css
}

fn write_children(
    doc: &Document,
    group: NodeId,
    out: &mut String,
    depth: usize,
    defs: &mut String,
    // How the space the children sit in reaches the page, *here*: a copy
    // writes its original's layers again at the copy's own place, so the
    // tree above a layer does not say where this writing of it lands.
    space: Transform,
    // The cut each layer here wears in place of the frame holding them
    // (`passes_through`), or nothing.
    cut: &str,
) -> Result<(), DocError> {
    // Where this group's own markup starts, so that a filter layer can
    // wrap everything written before it: an adjustment or a filter
    // changes what is *under* it, which in SVG is a `filter` on a group
    // holding the siblings it follows. A second one wraps the first's
    // group along with what came after it, which falls out of splicing
    // at the same mark each time.
    let start = out.len();
    let pad = "  ".repeat(depth);
    for &child in doc.children_of(group)? {
        if let Some(sigma) = softening(doc, child) {
            let name = fresh_def_id(&format!("soft{}", child.0));
            // Where the filter is allowed to write. SVG's default is a
            // box a tenth larger than what is being filtered, which cuts
            // a blur off well inside its own spread; and the region is
            // in the *current* user space, which inside a group is that
            // group's own. So it is worked out from what is being
            // softened — the siblings this layer follows, in the space
            // they are placed in — grown by how far the blur reaches.
            // This renderer's three boxes spread by the sigma asked for
            // (`blur::box_of`), so that is what a reader is told.
            let spread = sigma;
            let reach = 3.0 * spread + 1.0;
            let (x, y, w, h) = softened_box(doc, group, child, reach).unwrap_or((
                0.0,
                0.0,
                doc.meta.width as f32,
                doc.meta.height as f32,
            ));
            let _ = writeln!(
                defs,
                r#"<filter id="{name}" filterUnits="userSpaceOnUse" x="{x}" y="{y}" width="{w}" height="{h}"><feGaussianBlur stdDeviation="{spread}"/></filter>"#
            );
            out.insert_str(start, &format!("{pad}<g filter=\"url(#{name})\">\n"));
            let _ = writeln!(out, "{pad}</g>");
            continue;
        }
        write_node(doc, child, out, depth, defs, true, cut, space)?;
    }
    Ok(())
}

/// The box the siblings before `filter` occupy in the space they are
/// placed in, grown by `reach`. `None` when one of them reaches
/// everywhere — an adjustment among them — or when there is nothing
/// there to soften.
fn softened_box(
    doc: &Document,
    group: NodeId,
    filter: NodeId,
    reach: f32,
) -> Option<(f32, f32, f32, f32)> {
    let children = doc.children_of(group).ok()?;
    let mut box_: Option<[f32; 4]> = None;
    for &id in children.iter().take_while(|&&id| id != filter) {
        let chitrakar_render::Bounds::Rect(x0, y0, x1, y1) =
            chitrakar_render::bounds_in_parent_space(doc, id).ok()?
        else {
            return None;
        };
        box_ = Some(match box_ {
            Some(b) => [b[0].min(x0), b[1].min(y0), b[2].max(x1), b[3].max(y1)],
            None => [x0, y0, x1, y1],
        });
    }
    let b = box_?;
    Some((
        b[0] - reach,
        b[1] - reach,
        (b[2] - b[0]) + 2.0 * reach,
        (b[3] - b[1]) + 2.0 * reach,
    ))
}

/// How wide an outline is before its corners are rounded past what its boxes
/// make of them, in the page's pixels; and how far round the circle a box's
/// two sides are drawn apart to do it, in degrees.
const OUTLINE_ROUNDED: f32 = 3.0;
pub(crate) const OUTLINE_CORNERS: f32 = 3.75;

/// The blur this layer softens what is under it by, when SVG can say it
/// exactly — otherwise `None`, and the layer is omitted with a comment.
///
/// One thing it cannot say even then, and it is worth being plain about:
/// the reference renderer blurs the page and repeats the page's own edge
/// pixel beyond it, where SVG reads transparent black past the region it
/// is given. So softened artwork that runs to the page's own edge fades
/// there in a reader and does not here, in a band as wide as the blur
/// reaches. Everywhere else — which is to say wherever the blurred
/// content is clear of the page's border — the two are the same
/// gaussian on the same premultiplied values in the same linear light,
/// and a reader that is not us says so.
///
/// A blur is the one filter here that SVG states in its own terms:
/// `feGaussianBlur` is the same two-dimensional gaussian, taken on
/// premultiplied values in linear light, which is where this engine
/// takes it too. What SVG cannot say is a *part* of one, so a filter
/// that is faded, masked, held to the layer below or wearing an effect
/// of its own goes back to being a comment: the reference renderer
/// mixes the blurred page against the unblurred one by that weight, and
/// there is no filter primitive that means "half of this".
fn softening(doc: &Document, id: NodeId) -> Option<f32> {
    let node = doc.node(id).ok()?;
    let NodeKind::Filter(chitrakar_doc::Filter::GaussianBlur { sigma }) = &node.kind else {
        return None;
    };
    let plain = node.visible
        && node.opacity >= 1.0
        && node.mask.is_none()
        && !node.clipped
        && node.effects.is_empty()
        && node.blend == chitrakar_doc::BlendMode::Normal;
    (plain && *sigma > 0.0).then_some(*sigma)
}

/// One layer's markup, at `depth` levels of indentation. Pulled out of
/// the walk so a copy of a layer can ask for the layer's own markup
/// again, inside the copy's place.
#[allow(clippy::too_many_arguments)]
fn write_node(
    doc: &Document,
    child: NodeId,
    out: &mut String,
    depth: usize,
    defs: &mut String,
    // Whether the layer is held to the one below it here. Not when it is
    // written as part of a copy: being held is between neighbours, and a
    // copy draws the layer's own picture where the copy stands, with
    // nothing of the original's neighbours under it (`render_child`). A
    // copy of a held layer carried the original's hold to its own place
    // and was cut to whatever lay under the original.
    held: bool,
    // The cut of a frame that lets its layers' blends through to the page
    // (`passes_through`), worn by this layer instead of by the frame, or
    // nothing.
    cut: &str,
    // How the space the layer sits in reaches the page (`write_children`).
    space: Transform,
) -> Result<(), DocError> {
    {
        let node = doc.node(child)?;
        if !node.visible || node.opacity <= 0.0 {
            return Ok(());
        }
        // A copy of a clone layer travels as a picture of what the clone
        // lays (`clone_pixels`), which is laid plainly; the engine brings
        // it down by the blend of what it copies, where the copy stands
        // (`copies_a_blend`), so the picture is brought down by that blend
        // too. It had been brought down Normal, the clone's own blend lost.
        let copied;
        let node =
            if node.blend == BlendMode::Normal && chitrakar_render::copies_a_clone(doc, child) {
                let mut n = node.clone();
                n.blend = copied_blend(doc, child);
                copied = n;
                &copied
            } else {
                node
            };
        let pad = "  ".repeat(depth);
        // A layer confined to the one below it is the same idea one level
        // out: SVG has no clipping to another layer's alpha, so what that
        // layer lets through travels as a mask of its own, on a wrapper
        // outside the layer's own.
        let (confined, most) = if held {
            clip_attrs(doc, child, 1.0, defs)
        } else {
            (String::new(), 1.0)
        };
        // A layer's effects travel as a filter on a wrapper outside all
        // of its own: outside its transform, since an offset is written in
        // the space the layer sits in; outside its mask and what it is
        // held to, since a shadow grows from what shows of the layer. Its
        // own mask does not cut the shadow; what it is held to does,
        // again, on a wrapper outside the filter (`held_again`): a
        // clipping group shows nothing outside its base, shadow included,
        // and the engine cuts both before and after. The wrapper takes the layer's
        // blend with it — a filter isolates what is inside it, so a blend
        // left on the layer would meet nothing — which brings the effects
        // down by the blend too, as the engine does.
        //
        // Held and out of focus, the blur is a filter of its own inside
        // what holds it: the engine blurs the whole layer and then cuts it.
        // And held to one that is let through more here and less there, a
        // shadow inside it goes in between, cast from the layer as whole as
        // it is wherever any of it shows (`edged`), which is how the engine
        // measures it: a filter has one number for how whole a layer is, and
        // where less showed than that its middle was part hole, and shaded.
        let inner_blur = !confined.is_empty();
        let inside = inner_blur
            && held_by(doc, child).is_some_and(|b| chitrakar_render::cover_varies(doc, b))
            && node
                .effects
                .iter()
                .any(|e| matches!(e, chitrakar_doc::Effect::InnerShadow { .. }));
        let blurred = if inner_blur {
            effect_filter(doc, child, defs, Wearing::Blur)
        } else {
            None
        };
        let shaded = if inside {
            effect_filter(doc, child, defs, Wearing::Inside)
        } else {
            None
        };
        let edged = if shaded.is_some() {
            edge_attrs(doc, child, defs)
        } else {
            String::new()
        };
        // And what holds it is made as whole as it is anywhere (`most`): the
        // wrapper round the effects takes the layer a second time, and one
        // half shown took it down to a quarter.
        let effects = effect_filter(
            doc,
            child,
            defs,
            if inner_blur {
                Wearing::Held(most, inside)
            } else {
                Wearing::All
            },
        );
        // A mask is authored in the space the layer sits in, so it goes
        // on a wrapper that carries no transform of its own: SVG reads a
        // userSpaceOnUse mask in the space in force where it is
        // referenced, and the layer's own transform belongs inside that.
        let masked = mask_attrs(doc, child, defs);
        // The outermost wrapper takes the layer's blend: a filter and a
        // mask each isolate what is inside them, so a blend left on the
        // layer would meet nothing — a masked Overlay layer came out of a
        // reader as no blend at all. On the wrapper it brings down what
        // the layer makes, masked and with its effects, which is what the
        // engine brings down.
        let wrapped = !cut.is_empty()
            || effects.is_some()
            || !masked.is_empty()
            || !confined.is_empty()
            || blurred.is_some();
        // A copy of a blended layer, faded: its `<g>` is isolated by the
        // fade alone, so it takes the blend it copies on itself.
        let faded_copy = !wrapped
            && node.opacity < 1.0
            && node.blend == BlendMode::Normal
            && chitrakar_render::copies_a_blend(doc, child);
        let common = if wrapped {
            let mut plain = node.clone();
            plain.blend = BlendMode::Normal;
            common_attrs(&plain)
        } else if faded_copy {
            let mut blended = node.clone();
            blended.blend = copied_blend(doc, child);
            common_attrs(&blended)
        } else {
            common_attrs(node)
        };
        let common = format!("{}{common}", layer_id(child, &node.name));
        // A copy of a blended layer, wearing no blend of its own but
        // wrapped — held, masked, or with effects: the engine draws the
        // copied layer where the copy stands and mixes it back, so its
        // blend meets the page (`draw_layer`, the held copy of a blend;
        // `render_child`, the copy arm). The copied layer's markup
        // carries that blend inside the wrapper, which isolates it, so a
        // reader spent it; the wrapper takes the copied blend now, as it
        // takes the layer's own. Unwrapped, the copy's `<use>` is not
        // isolated and the blend inside meets the page already.
        // Not one with effects of its own: that is drawn apart for them to
        // grow from, its blend meeting nothing, and laid down plainly.
        let brought_down = if node.blend == BlendMode::Normal
            && wrapped
            && node.effects.is_empty()
            && chitrakar_render::copies_a_blend(doc, child)
        {
            copied_blend(doc, child)
        } else {
            node.blend
        };
        let mut blend = match brought_down {
            BlendMode::Normal => String::new(),
            other => format!(r#" style="mix-blend-mode:{}""#, css_blend(other)),
        };
        // A frame's cut, outermost of all: the frame cuts everything it
        // holds, a layer's shadow included.
        if !cut.is_empty() {
            let blend = std::mem::take(&mut blend);
            let _ = writeln!(out, "{pad}<g{cut}{blend}>");
        }
        // Held, with effects: what the effects lay is cut by the base as
        // well as what the layer lays — the same mask twice, once inside
        // the filter so the shadow grows from what shows and once outside
        // it so the shadow shows only where the base does.
        // Only where an effect reaches out past the layer: an inner
        // shadow and a bevel stay inside what shows, which is cut already.
        // As whole as what holds it is anywhere, so what the wrapper takes
        // of the layer again is nothing where that is even; the effects
        // under the layer are fainter by the rest (`Wearing::Held`).
        let held_again = effects.is_some()
            && !confined.is_empty()
            && node.effects.iter().any(|e| {
                matches!(
                    e,
                    chitrakar_doc::Effect::DropShadow { .. }
                        | chitrakar_doc::Effect::Outline { .. }
                )
            });
        if held_again {
            let around = if (1e-3..1.0 - 1e-4).contains(&most) {
                clip_attrs(doc, child, 1.0 / most, defs).0
            } else {
                confined.clone()
            };
            let blend = std::mem::take(&mut blend);
            let _ = writeln!(out, "{pad}<g{around}{blend}>");
        }
        if let Some(filter) = &effects {
            let blend = std::mem::take(&mut blend);
            let _ = writeln!(out, r#"{pad}<g filter="url(#{filter})"{blend}>"#);
        }
        if !confined.is_empty() {
            let blend = std::mem::take(&mut blend);
            let _ = writeln!(out, "{pad}<g{confined}{blend}>");
        }
        if let Some(filter) = &shaded {
            let blend = std::mem::take(&mut blend);
            let _ = writeln!(out, r#"{pad}<g filter="url(#{filter})"{blend}>"#);
            let _ = writeln!(out, "{pad}<g{edged}>");
        }
        if let Some(filter) = &blurred {
            let blend = std::mem::take(&mut blend);
            let _ = writeln!(out, r#"{pad}<g filter="url(#{filter})"{blend}>"#);
        }
        if !masked.is_empty() {
            let blend = std::mem::take(&mut blend);
            let _ = writeln!(out, "{pad}<g{masked}{blend}>");
        }
        // A group, a frame or a copy whose layers read what is under
        // them is isolated by the engine, and says so (`isolated`).
        let common = match &node.kind {
            NodeKind::Group | NodeKind::Artboard { .. }
                if chitrakar_render::reads_backdrop(doc, child).unwrap_or(false)
                    && !passes_through(doc, child, held, space) =>
            {
                isolated(common)
            }
            // A copy is isolated where the engine isolates it: when layers
            // of its own stand in for the original's and read what is
            // under them. A copy drawing the original entire draws it
            // straight in, the original's own blend and all.
            NodeKind::Instance { of, .. } => {
                let stand_ins = if chitrakar_render::takes_stand_ins(doc, *of) {
                    chitrakar_render::copy_children(doc, child)?
                } else {
                    Vec::new()
                };
                if !stand_ins.is_empty()
                    && chitrakar_render::any_reads_backdrop(doc, &stand_ins).unwrap_or(false)
                {
                    isolated(common)
                } else {
                    common
                }
            }
            _ => common,
        };
        match &node.kind {
            NodeKind::Group => {
                let _ = writeln!(out, "{pad}<g{common}>");
                write_children(
                    doc,
                    child,
                    out,
                    depth + 1,
                    defs,
                    space.compose(node.transform),
                    "",
                )?;
                let _ = writeln!(out, "{pad}</g>");
            }
            // A copy of a clone layer lifts where the copy stands, and the
            // original's markup again would carry what the original lifted
            // to the copy's place — a picture of the wrong part of the
            // page. So it travels as the clone does, as an image of what
            // it lays where it stands (`clone_pixels`); where that cannot
            // be drawn aside it is left out, as it always was.
            NodeKind::Instance { .. } if chitrakar_render::copies_a_clone(doc, child) => {
                match clone_picture(doc, child) {
                    Ok(Some((laid, at))) => {
                        let (w, h) = (laid.width, laid.height);
                        if let Ok(png) = crate::encode_png(w, h, &laid.rgba8) {
                            let _ = writeln!(out, "{pad}<g{common}>");
                            let _ = writeln!(
                                out,
                                r#"{pad}  <image width="{w}" height="{h}"{} href="data:image/png;base64,{}"/>"#,
                                placement(at),
                                base64(&png)
                            );
                            let _ = writeln!(out, "{pad}</g>");
                        }
                    }
                    _ => {
                        let _ = writeln!(
                            out,
                            "{pad}<!-- copy of a clone layer '{}' has no SVG equivalent; omitted -->",
                            in_comment(&node.name)
                        );
                    }
                }
            }
            NodeKind::Instance { of, .. } => {
                // Where the copy has layers of its own standing in for
                // some of the original's, what travels is what the copy
                // actually draws rather than the original again. Those
                // layers are written in the original group's own child
                // space — the space the original's transform is undone
                // back to below — so they go straight inside the copy's
                // own transform with nothing between.
                let stand_ins = if chitrakar_render::takes_stand_ins(doc, *of) {
                    chitrakar_render::copy_children(doc, child)?
                } else {
                    Vec::new()
                };
                if !stand_ins.is_empty() {
                    let _ = writeln!(out, "{pad}<g{common}>");
                    // Drawn as a group's children are, a layer held to the
                    // one under it held as part of the run — to the one
                    // under it in the copy's list (`stand_in_clip_pixels`),
                    // which `clip_attrs` is told about here.
                    STANDING.with(|s| s.borrow_mut().push(child));
                    WITHIN.with(|w| w.borrow_mut().push(child));
                    let mut written = Ok(());
                    for part in stand_ins {
                        written = write_node(
                            doc,
                            part,
                            out,
                            depth + 1,
                            defs,
                            true,
                            "",
                            space.compose(node.transform),
                        );
                        if written.is_err() {
                            break;
                        }
                    }
                    STANDING.with(|s| s.borrow_mut().pop());
                    WITHIN.with(|w| w.borrow_mut().pop());
                    written?;
                    let _ = writeln!(out, "{pad}</g>");
                } else {
                    // Otherwise a copy is the original's markup again,
                    // inside the copy's own transform, with the
                    // original's own placement undone: SVG has <use>,
                    // but it would carry that placement with it.
                    let back = doc
                        .node(*of)
                        .ok()
                        .and_then(|m| chitrakar_render::invert(m.transform));
                    if let Some(back) = back {
                        // Adding zero turns the negative zeros an inverse
                        // produces back into plain ones: the same number,
                        // but "-0" in the markup reads as a mistake.
                        let z = |v: f32| v + 0.0;
                        let undo = format!(
                            r#" transform="matrix({} {} {} {} {} {})""#,
                            z(back.a),
                            z(back.b),
                            z(back.c),
                            z(back.d),
                            z(back.e),
                            z(back.f)
                        );
                        let _ = writeln!(out, "{pad}<g{common}>");
                        let _ = writeln!(out, "{pad}  <g{undo}>");
                        // A clone inside lifts where the copy puts it, so
                        // while the original's markup is written again
                        // here, its pictures are asked of the copy stood
                        // up as layers of its own (`clone_picture`).
                        let standing = chitrakar_render::copies_a_clone_within(doc, child)
                            && STOOD.with(|stood| {
                                let mut stood = stood.borrow_mut();
                                let made = match stood.last() {
                                    Some((there, map)) => {
                                        match map.iter().find(|(from, _)| *from == child) {
                                            Some((_, here)) => {
                                                chitrakar_render::stood_up(there, *here)
                                            }
                                            None => chitrakar_render::stood_up(doc, child),
                                        }
                                    }
                                    None => chitrakar_render::stood_up(doc, child),
                                };
                                match made {
                                    Some(made) => {
                                        stood.push(made);
                                        true
                                    }
                                    None => false,
                                }
                            });
                        WITHIN.with(|w| w.borrow_mut().push(child));
                        let written = write_node(
                            doc,
                            *of,
                            out,
                            depth + 2,
                            defs,
                            false,
                            "",
                            space.compose(node.transform).compose(back),
                        );
                        WITHIN.with(|w| w.borrow_mut().pop());
                        if standing {
                            STOOD.with(|stood| stood.borrow_mut().pop());
                        }
                        written?;
                        let _ = writeln!(out, "{pad}  </g>");
                        let _ = writeln!(out, "{pad}</g>");
                    }
                }
            }
            NodeKind::Artboard {
                width,
                height,
                background,
                ..
            } => {
                // A frame is a group cut to a rectangle, which SVG says
                // with a clipPath in the frame's own space — so it goes
                // on the same element that carries the frame's transform.
                // Named for this writing of the frame: a copy writes it
                // again at another place, where it may round differently.
                let name = fresh_def_id(&format!("frame{}", child.0));
                // Cut where the engine cuts it. An upright frame's edge is
                // a page edge and is rounded to whole pixels of the page
                // rather than antialiased; written as its exact box, the
                // last row of a frame at a fraction of a pixel came out
                // half covered in a reader and whole here. So the box is
                // rounded on the page and taken back into the frame's
                // own space; a turned frame's edge is worked out per
                // pixel here too, and keeps its exact box.
                let (bx, by, bw, bh) =
                    chitrakar_render::frame_cut(space.compose(node.transform), *width, *height);
                let _ = writeln!(
                    defs,
                    r#"<clipPath id="{name}"><rect x="{bx}" y="{by}" width="{bw}" height="{bh}"/></clipPath>"#
                );
                // A frame the engine draws where it stands lets the blends
                // of what it holds through to the page; cut as a group, it
                // would be isolated in every reader. So the cut goes on
                // each layer in it instead (`passes_through`).
                let through = passes_through(doc, child, held, space);
                let cut = format!(r#" clip-path="url(#{name})""#);
                if through {
                    let _ = writeln!(out, "{pad}<g{common}>");
                } else {
                    let _ = writeln!(out, r#"{pad}<g{common}{cut}>"#);
                }
                if let Some(color) = background {
                    let ground = paint_attrs(doc, Some(color), None, None, child, defs, false, 1.0);
                    // Over the box the frame is cut to, which is what the
                    // engine fills: the ground's own box, where that was
                    // rounded outward, left a half-covered row at the edge.
                    // And a turned frame's ground reaches a little past
                    // its cut, so the cut alone is its edge. Upright, the
                    // two lie on whole pixels and neither is antialiased;
                    // turned, both are, and a reader took the edge's
                    // coverage twice — the ground's own and the cut's —
                    // so a pixel half covered came out a quarter covered,
                    // along every edge of every turned frame with a ground
                    // (page 1591 of the shifted blends).
                    let to_page = space.compose(node.transform);
                    let turned = to_page.b.abs() >= 1e-6 || to_page.c.abs() >= 1e-6;
                    let past = if turned {
                        2.0 / to_page.max_scale().max(1e-6)
                    } else {
                        0.0
                    };
                    let _ = writeln!(
                        out,
                        r#"{pad}  <rect x="{}" y="{}" width="{}" height="{}"{ground}/>"#,
                        bx - past,
                        by - past,
                        bw + 2.0 * past,
                        bh + 2.0 * past
                    );
                }
                write_children(
                    doc,
                    child,
                    out,
                    depth + 1,
                    defs,
                    space.compose(node.transform),
                    if through { &cut } else { "" },
                )?;
                let _ = writeln!(out, "{pad}</g>");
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
                // A line painted with a gradient goes as what it covers, of the
                // shape as a path, as one whose width varies does.
                let ramped = stroke
                    .as_ref()
                    .and_then(|s| crate::strokes::ramped(shape, s));
                let sided = ramped.as_ref().and_then(|r| {
                    stroke.as_ref().map(|s| chitrakar_doc::Stroke {
                        align: Some(r.side),
                        dash: Vec::new(),
                        ..s.clone()
                    })
                });
                let stroke = if sided.is_some() { &sided } else { stroke };
                let shape = ramped.as_ref().map_or(shape, |r| &r.path);
                // The fade goes on each paint (`paint_attrs`), not on the
                // element or its group.
                let common = {
                    let mut plain = node.clone();
                    plain.opacity = 1.0;
                    if effects.is_some() {
                        plain.blend = BlendMode::Normal;
                    }
                    format!("{}{}", layer_id(child, &node.name), common_attrs(&plain))
                };
                let fade = node.opacity;
                // A rect's plain border across its edge is drawn as a
                // distance from it, round at every outer corner whatever its corners
                // say (the panel hides them): written with the join it
                // carries, a mitred or bevelled one came out square or
                // cut in the file and round on the page. Its dashes are
                // lines, and turn as they are told.
                let round_rect = match (shape, stroke.as_ref()) {
                    (VectorShape::Rect { .. }, Some(s))
                        if !s.dash.iter().any(|d| *d > 0.0)
                            && chitrakar_doc::stroke_align(shape, s)
                                == chitrakar_doc::StrokeAlign::Centre =>
                    {
                        Some(chitrakar_doc::Stroke {
                            join: chitrakar_doc::StrokeJoin::Round,
                            ..s.clone()
                        })
                    }
                    (_, s) => s.cloned(),
                };
                let stroke = &round_rect;
                // A stroke whose width varies along it has no SVG stroke:
                // it goes as the region it covers, filled (`strokes`).
                let tapered = match &ramped {
                    Some(r) => Some(r.outlines.clone()),
                    None => stroke
                        .as_ref()
                        .and_then(|s| crate::strokes::tapered_outlines(shape, s)),
                };
                // A rect's or an ellipse's stroke is a band lying inside
                // its edge, where SVG's own stroke straddles it — an
                // eight-wide border would come out four in and four out,
                // and the shape four wider all round than the engine
                // drew it. So the two are written as two elements: the
                // shape with its fill, and the same shape drawn half a
                // width smaller carrying the stroke, whose centred band
                // then lands exactly where the inner one was.
                // SVG straddles an outline with a stroke and has no way
                // to say otherwise, so a band lying to one side is drawn
                // as a stroke on a shape moved half a width that way —
                // which lands the band exactly where the engine puts it.
                // How far to move it, towards the middle of the shape:
                let offset =
                    stroke
                        .as_ref()
                        .and_then(|s| match chitrakar_doc::stroke_align(shape, s) {
                            chitrakar_doc::StrokeAlign::Inside => Some(s.width / 2.0),
                            chitrakar_doc::StrokeAlign::Outside => Some(-s.width / 2.0),
                            chitrakar_doc::StrokeAlign::Centre => None,
                        });
                let inner = stroke.as_ref().filter(|_| offset.is_some());
                // One outside a solid fill goes under it, reaching in.
                let under = inner.filter(|s| {
                    chitrakar_doc::stroke_lies_under(
                        shape,
                        s,
                        fill.as_ref(),
                        gradient.as_ref(),
                        fade,
                    )
                });
                let wide = under.map(|s| chitrakar_doc::Stroke {
                    width: s.width * 2.0,
                    // A rect's band turns its corners round.
                    join: match shape {
                        VectorShape::Rect { .. } => chitrakar_doc::StrokeJoin::Round,
                        _ => s.join,
                    },
                    ..s.clone()
                });
                let wide_line = wide
                    .as_ref()
                    .filter(|_| tapered.is_none())
                    .map(|s| paint_attrs(doc, None, Some(s), None, child, defs, true, fade));
                let offset = offset.unwrap_or(0.0);
                // A band lying inside a closed outline has no ends to
                // say anything about — until it is dashed, when every
                // dash has two, which the engine caps as the stroke says
                // (`stroke_pieces`) and a reader squares off unless told.
                let dashed = stroke
                    .as_ref()
                    .is_some_and(|s| s.dash.iter().any(|d| *d > 0.0));
                // A see-through line with something at its ends goes down
                // as its own element, faded once with its heads (below):
                // the shape's own paint says nothing of the stroke, or it
                // would leave the heads it would have drawn in the file.
                let together = inner.is_none()
                    && tapered.is_none()
                    && matches!(
                        shape,
                        VectorShape::Path { closed: false, points, .. } if points.len() >= 2
                    )
                    && stroke.as_ref().is_some_and(|s| {
                        (s.start_marker != chitrakar_doc::Marker::None
                            || s.end_marker != chitrakar_doc::Marker::None)
                            && fade * s.color.alpha() < 1.0
                    });
                let paint = paint_attrs(
                    doc,
                    fill.as_ref(),
                    if inner.is_some() || tapered.is_some() || together {
                        None
                    } else {
                        stroke.as_ref()
                    },
                    gradient.as_ref(),
                    child,
                    defs,
                    inner.is_none(),
                    fade,
                );
                match shape {
                    VectorShape::Rect {
                        width,
                        height,
                        radius,
                    } => {
                        // SVG rounds corners with rx, clamped the same way
                        // the renderer clamps its own radius.
                        let clamp = |r: f32, w: f32, h: f32| {
                            r.max(0.0).min((w / 2.0).min(h / 2.0).max(0.0))
                        };
                        let round = |r: f32| {
                            if r > 0.0 {
                                format!(r#" rx="{r}""#)
                            } else {
                                String::new()
                            }
                        };
                        let r = clamp(*radius, *width, *height);
                        match inner {
                            None => {
                                // A line across a rounded edge, reaching
                                // from both sides to the middle.
                                let across = stroke
                                    .as_ref()
                                    .filter(|s| s.width >= width.min(*height) && !dashed);
                                if let (Some(line), true, true) =
                                    (across, r > 0.0, tapered.is_none())
                                {
                                    let paint = paint_attrs(
                                        doc,
                                        fill.as_ref(),
                                        None,
                                        gradient.as_ref(),
                                        child,
                                        defs,
                                        false,
                                        fade,
                                    );
                                    let shape = format!(
                                        r#"rect width="{width}" height="{height}"{}"#,
                                        round(r)
                                    );
                                    covered(
                                        doc,
                                        &pad,
                                        &shape,
                                        &common,
                                        &paint,
                                        line,
                                        width.min(*height),
                                        child,
                                        defs,
                                        fade,
                                        out,
                                    );
                                } else {
                                    let _ = writeln!(
                                        out,
                                        r#"{pad}<rect width="{width}" height="{height}"{}{common}{paint}/>"#,
                                        round(r)
                                    );
                                }
                            }
                            Some(band) => {
                                let (iw, ih) = (width - offset * 2.0, height - offset * 2.0);
                                let covers = !dashed
                                    && offset > 0.0
                                    && r > 0.0
                                    && band.width * 2.0 >= width.min(*height);
                                let line = paint_attrs(
                                    doc,
                                    None,
                                    Some(band),
                                    None,
                                    child,
                                    defs,
                                    dashed,
                                    fade,
                                );
                                let _ = writeln!(out, "{pad}<g{common}>");
                                if let Some(line) = &wide_line {
                                    let _ = writeln!(
                                        out,
                                        r#"{pad}  <rect width="{width}" height="{height}"{}{line}/>"#,
                                        round(r)
                                    );
                                }
                                let _ = writeln!(
                                    out,
                                    r#"{pad}  <rect width="{width}" height="{height}"{}{paint}/>"#,
                                    round(r)
                                );
                                if wide_line.is_some() {
                                } else if iw > 0.0 && ih > 0.0 && !covers {
                                    // A corner rounded no wider than half
                                    // the band: the band moved in has a
                                    // square corner, whose outer edge
                                    // stood past the shape's round one.
                                    // Cut to the shape, as the engine's
                                    // band lies inside it.
                                    let cut = if offset > 0.0 && r > 0.0 && r <= offset {
                                        let name = fresh_def_id(&format!("inside{}", child.0));
                                        let _ = writeln!(
                                            defs,
                                            r#"<clipPath id="{name}"><rect width="{width}" height="{height}" rx="{r}"/></clipPath>"#
                                        );
                                        format!(r#" clip-path="url(#{name})""#)
                                    } else {
                                        String::new()
                                    };
                                    let _ = writeln!(
                                        out,
                                        r#"{pad}  <rect x="{offset}" y="{offset}" width="{iw}" height="{ih}"{}{line}{cut}/>"#,
                                        round(clamp(r - offset, iw, ih))
                                    );
                                } else if offset > 0.0 {
                                    // A band inside as wide as the shorter
                                    // side covers the whole shape, as the
                                    // engine draws it: the shape in the
                                    // band's colour. (Written as its own
                                    // edge stroked twice as wide and cut to
                                    // it, a round corner's inner side turned
                                    // inside out in Chromium, and the fill
                                    // showed through the middle.)
                                    let whole = paint_attrs(
                                        doc,
                                        Some(&band.color),
                                        None,
                                        None,
                                        child,
                                        defs,
                                        false,
                                        fade,
                                    );
                                    let _ = writeln!(
                                        out,
                                        r#"{pad}  <rect width="{width}" height="{height}"{}{whole}/>"#,
                                        round(r)
                                    );
                                }
                                let _ = writeln!(out, "{pad}</g>");
                            }
                        }
                    }
                    VectorShape::Ellipse { rx, ry } => match inner {
                        None => {
                            let across = stroke
                                .as_ref()
                                .filter(|s| s.width >= 2.0 * rx.min(*ry) && !dashed);
                            if let (Some(line), true) = (across, tapered.is_none()) {
                                let paint = paint_attrs(
                                    doc,
                                    fill.as_ref(),
                                    None,
                                    gradient.as_ref(),
                                    child,
                                    defs,
                                    false,
                                    fade,
                                );
                                let shape =
                                    format!(r#"ellipse cx="{rx}" cy="{ry}" rx="{rx}" ry="{ry}""#);
                                covered(
                                    doc,
                                    &pad,
                                    &shape,
                                    &common,
                                    &paint,
                                    line,
                                    2.0 * rx.min(*ry),
                                    child,
                                    defs,
                                    fade,
                                    out,
                                );
                            } else {
                                let _ = writeln!(
                                    out,
                                    r#"{pad}<ellipse cx="{rx}" cy="{ry}" rx="{rx}" ry="{ry}"{common}{paint}/>"#
                                );
                            }
                        }
                        Some(band) => {
                            let (ix, iy) = (rx - offset, ry - offset);
                            let line =
                                paint_attrs(doc, None, Some(band), None, child, defs, dashed, fade);
                            let _ = writeln!(out, "{pad}<g{common}>");
                            // Its band's outer edge is a larger ellipse, as
                            // the engine draws it, which a line about the
                            // edge of a long thin one is not.
                            if wide_line.is_some() {
                                let whole = paint_attrs(
                                    doc,
                                    Some(&band.color),
                                    None,
                                    None,
                                    child,
                                    defs,
                                    false,
                                    fade,
                                );
                                let (ox, oy) = (rx + band.width, ry + band.width);
                                let _ = writeln!(
                                    out,
                                    r#"{pad}  <ellipse cx="{rx}" cy="{ry}" rx="{ox}" ry="{oy}"{whole}/>"#
                                );
                            }
                            let _ = writeln!(
                                out,
                                r#"{pad}  <ellipse cx="{rx}" cy="{ry}" rx="{rx}" ry="{ry}"{paint}/>"#
                            );
                            // (Covered once the band is as wide as the
                            // shorter radius, before there is nothing left
                            // to move it in to; dashed, only then.)
                            let covers = !dashed && offset > 0.0 && band.width >= rx.min(*ry);
                            if wide_line.is_some() {
                            } else if ix > 0.0 && iy > 0.0 && !covers {
                                let _ = writeln!(
                                    out,
                                    r#"{pad}  <ellipse cx="{rx}" cy="{ry}" rx="{ix}" ry="{iy}"{line}/>"#
                                );
                            } else if offset > 0.0 {
                                // As a rect's: a band inside as wide as
                                // the shorter radius covers it all.
                                let whole = paint_attrs(
                                    doc,
                                    Some(&band.color),
                                    None,
                                    None,
                                    child,
                                    defs,
                                    false,
                                    fade,
                                );
                                let _ = writeln!(
                                    out,
                                    r#"{pad}  <ellipse cx="{rx}" cy="{ry}" rx="{rx}" ry="{ry}"{whole}/>"#
                                );
                            }
                            let _ = writeln!(out, "{pad}</g>");
                        }
                    },
                    VectorShape::Polygon { .. } => unreachable!("written as its path above"),
                    VectorShape::Path {
                        points,
                        closed,
                        smooth,
                        handles,
                        subpaths,
                    } => {
                        // With handles the path exports as real cubic
                        // segments, so a curve stays a curve downstream
                        // instead of arriving as a flattened polyline.
                        let curved = handles.len() == points.len()
                            && handles.iter().any(|h| h.iter().any(|v| v.abs() > 1e-6));
                        // And so does a smooth one, whose curve is a
                        // Catmull-Rom spline through its anchors — exactly
                        // a cubic per segment (`smooth_handles`). It went
                        // out as the straight lines between the anchors,
                        // with a note saying it was meant to be smooth
                        // that no reader reads: every smooth path in an
                        // SVG was a polygon.
                        let inferred;
                        let (curved, handles) = if !curved && *smooth && points.len() >= 3 {
                            inferred = chitrakar_render::smooth_handles(points, *closed);
                            (true, &inferred)
                        } else {
                            (curved, handles)
                        };
                        let mut d = String::new();
                        if curved && points.len() >= 2 {
                            let _ = write!(d, "M{},{}", points[0][0], points[0][1]);
                            let segments = if *closed {
                                points.len()
                            } else {
                                points.len() - 1
                            };
                            for i in 0..segments {
                                let j = (i + 1) % points.len();
                                let (a, b) = (points[i], points[j]);
                                let _ = write!(
                                    d,
                                    " C{},{} {},{} {},{}",
                                    a[0] + handles[i][2],
                                    a[1] + handles[i][3],
                                    b[0] + handles[j][0],
                                    b[1] + handles[j][1],
                                    b[0],
                                    b[1]
                                );
                            }
                        } else {
                            for (i, p) in points.iter().enumerate() {
                                let _ = write!(
                                    d,
                                    "{}{},{}",
                                    if i == 0 { "M" } else { " L" },
                                    p[0],
                                    p[1]
                                );
                            }
                        }
                        if *closed {
                            d.push_str(" Z");
                        }
                        // Extra rings become extra subpaths in the same d,
                        // which is what fill-rule="evenodd" needs to see to
                        // cut a hole rather than paint over it.
                        for ring in subpaths {
                            if ring.curved() {
                                let (points, handles) = (&ring.points, &ring.handles);
                                let _ = write!(d, " M{},{}", points[0][0], points[0][1]);
                                for i in 0..points.len() {
                                    let j = (i + 1) % points.len();
                                    let (a, b) = (points[i], points[j]);
                                    let _ = write!(
                                        d,
                                        " C{},{} {},{} {},{}",
                                        a[0] + handles[i][2],
                                        a[1] + handles[i][3],
                                        b[0] + handles[j][0],
                                        b[1] + handles[j][1],
                                        b[0],
                                        b[1]
                                    );
                                }
                                d.push_str(" Z");
                                continue;
                            }
                            for (i, p) in ring.points.iter().enumerate() {
                                let _ = write!(
                                    d,
                                    "{}{},{}",
                                    if i == 0 { " M" } else { " L" },
                                    p[0],
                                    p[1]
                                );
                            }
                            d.push_str(" Z");
                        }
                        // Even-odd for every path, as the engine fills one
                        // and as the PDF writes one (`f*`). It was said only
                        // where there were extra rings, so a path that
                        // crossed itself went out with its overlap filled
                        // where the page has a hole.
                        let rule = r#" fill-rule="evenodd""#;
                        let smooth_note = if *smooth {
                            " data-chitrakar-smooth=\"true\""
                        } else {
                            ""
                        };
                        // Room round the outline for the band outside it
                        // to be cut from: every anchor and handle, and
                        // past them as far as a mitred corner of the
                        // doubled stroke could reach.
                        let around = {
                            let reach = stroke.as_ref().map_or(0.0, |s| {
                                let w =
                                    s.width * 2.0 * s.widths.iter().fold(1.0f32, |m, f| m.max(*f));
                                w * s.miter_limit() + 1.0
                            });
                            let mut b = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
                            let mut take = |x: f32, y: f32| {
                                b = [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)];
                            };
                            for (i, p) in points.iter().enumerate() {
                                take(p[0], p[1]);
                                if let Some(h) = handles.get(i) {
                                    take(p[0] + h[0], p[1] + h[1]);
                                    take(p[0] + h[2], p[1] + h[3]);
                                }
                            }
                            for ring in subpaths {
                                for (i, p) in ring.points.iter().enumerate() {
                                    take(p[0], p[1]);
                                    if let Some(h) = ring.handles.get(i) {
                                        take(p[0] + h[0], p[1] + h[1]);
                                        take(p[0] + h[2], p[1] + h[3]);
                                    }
                                }
                            }
                            [b[0] - reach, b[1] - reach, b[2] + reach, b[3] + reach]
                        };
                        match (&tapered, stroke) {
                            (Some(outlines), Some(s)) => {
                                let _ = writeln!(out, "{pad}<g{common}>");
                                let shape_itself =
                                    format!(r#"{pad}  <path d="{d}"{paint}{rule}{smooth_note}/>"#);
                                if under.is_none() {
                                    let _ = writeln!(out, "{shape_itself}");
                                }
                                let ink = ramped.as_ref().zip(s.ramp()).and_then(|(r, g)| {
                                    let name = fresh_def_id(&format!("chitrakar-line-{}", child.0));
                                    write_gradient_over(doc, g, &name, defs, child, r.over)
                                        .then(|| format!("url(#{name})"))
                                });
                                let a = match ink {
                                    Some(_) => fade,
                                    None => fade * s.color.alpha(),
                                };
                                let ink = ink.unwrap_or_else(|| color_hex(doc, &s.color));
                                let mut fill = format!(r#" fill="{ink}""#);
                                if a < 1.0 {
                                    let _ = write!(fill, r#" fill-opacity="{a}""#);
                                }
                                // A varying band to one side is the doubled
                                // band's outline, cut by the path the same way.
                                let cut = if inner.is_some() && under.is_none() {
                                    side_cut(&d, offset, around, child, defs)
                                } else {
                                    String::new()
                                };
                                let _ = writeln!(
                                    out,
                                    r#"{pad}  <path d="{}"{fill}{cut}/>"#,
                                    outlines_d(outlines)
                                );
                                if under.is_some() {
                                    let _ = writeln!(out, "{shape_itself}");
                                }
                                let _ = writeln!(out, "{pad}</g>");
                            }
                            (None, Some(_)) if wide_line.is_some() => {
                                let line = wide_line.as_deref().unwrap_or_default();
                                let _ = writeln!(out, "{pad}<g{common}>");
                                let _ = writeln!(out, r#"{pad}  <path d="{d}"{line}/>"#);
                                let _ = writeln!(
                                    out,
                                    r#"{pad}  <path d="{d}"{paint}{rule}{smooth_note}/>"#
                                );
                                let _ = writeln!(out, "{pad}</g>");
                            }
                            // A band to one side of a closed path: the stroke
                            // twice as wide, cut by the path — clipped to it
                            // for a band inside, masked out of it for one
                            // outside — as the engine draws it.
                            (None, Some(s)) if inner.is_some() => {
                                let cut = side_cut(&d, offset, around, child, defs);
                                let doubled = chitrakar_doc::Stroke {
                                    width: s.width * 2.0,
                                    ..s.clone()
                                };
                                let line = paint_attrs(
                                    doc,
                                    None,
                                    Some(&doubled),
                                    None,
                                    child,
                                    defs,
                                    true,
                                    fade,
                                );
                                let _ = writeln!(out, "{pad}<g{common}>");
                                let _ = writeln!(
                                    out,
                                    r#"{pad}  <path d="{d}"{paint}{rule}{smooth_note}/>"#
                                );
                                let _ = writeln!(out, r#"{pad}  <path d="{d}"{line}{cut}/>"#);
                                let _ = writeln!(out, "{pad}</g>");
                            }
                            // A see-through line with something at its
                            // ends: the line and its heads are one paint on
                            // the page, laid on once. Each faded on its own,
                            // the head was darker where the line ran under
                            // it — so the two go down solid in a group of
                            // their own, which takes the fade, and what the
                            // path fills goes down under them as before.
                            (None, Some(s)) if together => {
                                let a = (fade * s.color.alpha()).clamp(0.0, 1.0);
                                let solid = chitrakar_doc::Stroke {
                                    color: s.color.with_alpha(1.0),
                                    ..s.clone()
                                };
                                let line = paint_attrs(
                                    doc,
                                    None,
                                    Some(&solid),
                                    None,
                                    child,
                                    defs,
                                    true,
                                    1.0,
                                );
                                let _ = writeln!(out, "{pad}<g{common}>");
                                if fill.is_some() || gradient.is_some() {
                                    let _ = writeln!(
                                        out,
                                        r#"{pad}  <path d="{d}"{paint}{rule}{smooth_note}/>"#
                                    );
                                }
                                let _ = writeln!(
                                    out,
                                    r#"{pad}  <path d="{d}" opacity="{a}"{line}{smooth_note}/>"#
                                );
                                let _ = writeln!(out, "{pad}</g>");
                            }
                            _ => {
                                let _ = writeln!(
                                    out,
                                    r#"{pad}<path d="{d}"{common}{paint}{rule}{smooth_note}/>"#
                                );
                            }
                        }
                    }
                }
            }
            // A picture with its corners moved is no rectangle an affine
            // transform can carry, which is all SVG has: it travels as
            // the pixels it covers, drawn through its corners, placed
            // where they sit — as a soft brush layer does below.
            NodeKind::Raster(raster) if raster.projective().is_some() => {
                if let Ok(Some(warped)) = chitrakar_render::warped_pixels(doc, child) {
                    let (w, h) = (warped.width, warped.height);
                    let [x, y] = warped.origin;
                    if let Ok(png) = crate::encode_png(w, h, &warped.rgba8) {
                        let _ = writeln!(out, "{pad}<g{common}>");
                        let _ = writeln!(
                            out,
                            r#"{pad}  <image width="{w}" height="{h}" transform="translate({x} {y})" href="data:image/png;base64,{}"/>"#,
                            base64(&png)
                        );
                        let _ = writeln!(out, "{pad}</g>");
                    }
                }
            }
            NodeKind::Raster(raster) => {
                if let (Some(own), Some(res)) = (
                    doc.resource(&raster.resource_id),
                    doc.drawn(&raster.resource_id),
                ) {
                    if !res.rgba8.is_empty() {
                        if let Ok(png) = crate::encode_png(res.width, res.height, &res.rgba8) {
                            let _ = writeln!(
                                out,
                                r#"{pad}<image width="{}" height="{}"{common} href="data:image/png;base64,{}"/>"#,
                                own.width,
                                own.height,
                                base64(&png)
                            );
                        }
                    }
                }
            }
            // A brush layer of hard strokes travels as what each stroke
            // covers, a path in its colour, in the order they were laid —
            // exactly the renderer's shape (`strokes`), so it stays sharp
            // however far a reader zooms. It went as a picture at the
            // page's resolution, which a browser drawing the SVG larger
            // blurred. The layer's own fade, blend and mask are on the
            // group, over the strokes together, as the renderer takes them.
            NodeKind::Paint { strokes } if crate::strokes::sayable(strokes) => {
                let _ = writeln!(out, "{pad}<g{common}>");
                for stroke in strokes {
                    let d = outlines_d(&crate::strokes::outlines(stroke));
                    if d.is_empty() {
                        continue;
                    }
                    let a = stroke.color.alpha();
                    let opacity = if a < 1.0 {
                        format!(r#" fill-opacity="{a}""#)
                    } else {
                        String::new()
                    };
                    let _ = writeln!(
                        out,
                        r#"{pad}  <path d="{}" fill="{}"{opacity}/>"#,
                        d.trim_end(),
                        color_hex(doc, &stroke.color)
                    );
                }
                let _ = writeln!(out, "{pad}</g>");
            }
            // A soft stroke fades over its radius and an eraser takes paint
            // off, which SVG has no brush to say, so a layer holding either
            // travels as the pixels it paints, placed where they sit.
            NodeKind::Paint { .. } => {
                if let Ok(Some(painted)) = chitrakar_render::paint_pixels(doc, child) {
                    let (w, h) = (painted.width, painted.height);
                    let [x, y] = painted.origin;
                    if let Ok(png) = crate::encode_png(w, h, &painted.rgba8) {
                        let _ = writeln!(out, "{pad}<g{common}>");
                        let _ = writeln!(
                            out,
                            r#"{pad}  <image width="{w}" height="{h}" transform="translate({x} {y})" href="data:image/png;base64,{}"/>"#,
                            base64(&png)
                        );
                        let _ = writeln!(out, "{pad}</g>");
                    }
                }
            }
            NodeKind::Text(spec) => {
                // SVG text is baseline-anchored and single-line; our node
                // origin is the block's top and its text can hold newlines
                // and wrap. The renderer says where every line lands, so
                // each becomes a tspan on its own baseline starting at the
                // x the raster starts it at, and the font-size is the em
                // the face is really scaled to.
                let block = chitrakar_render::text::set(spec);
                let track = spec.letter_spacing * spec.size;
                let spacing = if track.abs() > 1e-4 {
                    format!(r#" letter-spacing="{track:.3}""#)
                } else {
                    String::new()
                };
                let style = if spec.italic {
                    r#" font-style="italic""#
                } else {
                    ""
                };
                let weight = if spec.bold {
                    r#" font-weight="bold""#
                } else {
                    ""
                };
                // Underline and strike-through go as the engine's own bands
                // (`text::placed`), drawn after the text in its colours,
                // as the PDF draws them. Said as `text-decoration`, each
                // reader chose its own thickness and height from the
                // font's metrics: resvg's lines had half the weight of the
                // page's and sat a pixel higher.
                let bands = chitrakar_render::text::placed(spec).decorations;
                let decoration = "";
                // Every line is set from where it starts, however the block
                // is aligned: the engine has already worked out where that
                // is (`SetLine::x`, a list's indent and all). Left to
                // `text-anchor`, a reader measures the line itself, and
                // readers do not agree on what a line's width is — a
                // browser counts letter-spacing after the last letter too,
                // so every right-set line with spacing sat a space to the
                // left of the page's and every centred one half a space. A
                // justified line starts at the left edge; what carries it
                // to the right one is the gap after each space, said as
                // `word-spacing` on its pieces.
                // Along a guide, the guide is defined beside the text in
                // one group that carries the text's placement. SVG reads
                // a guide in the text's own space, and at least one
                // reader reads it where it is defined — which was the top
                // of the file, so a turned or moved block on a curve came
                // back from its own SVG at the page's corner. Defined
                // where the text is, the two readings are the same.
                let guide = chitrakar_render::text::guide_points(spec);
                // Defined where the text is, so asked of what is written
                // so far as well as of the defs.
                let guide_name = fresh_def_id(&format!("guide{}", child.0));
                // Round a closed one the words go on past where it begins,
                // and a reader draws none past the end of its path or
                // before its start: so it is written as many times over as
                // they go round, and begun within the first.
                let mut starts = spec.along_offset;
                let mut rounds = 1;
                if let Some((points, true)) = &guide {
                    let n = points.len();
                    let around: f32 = (0..n)
                        .map(|i| {
                            let (a, b) = (points[i], points[(i + 1) % n]);
                            (a[0] - b[0]).hypot(a[1] - b[1])
                        })
                        .sum();
                    if around > 1e-3 && starts.is_finite() {
                        starts = starts.rem_euclid(around);
                        let em = spec.runs.iter().map(|r| r.size.unwrap_or(0.0));
                        let em =
                            em.fold(block.em, f32::max) + spec.letter_spacing.max(0.0) * block.em;
                        let long = spec.text.chars().count() as f32 * em;
                        if starts + long > around {
                            rounds = 2 + ((long / around) as usize).min(6);
                        }
                    }
                }
                let common = match &guide {
                    Some((points, closed)) => {
                        let mut d = String::new();
                        let rounds = if *closed { rounds } else { 1 };
                        let points: Vec<[f32; 2]> = (0..rounds)
                            .flat_map(|_| points.iter().copied())
                            .chain(points.first().copied().filter(|_| rounds > 1))
                            .collect();
                        for (i, p) in points.iter().enumerate() {
                            let _ = write!(
                                d,
                                "{}{:.2},{:.2}",
                                if i == 0 { "M" } else { " L" },
                                p[0],
                                p[1]
                            );
                        }
                        if *closed && rounds == 1 {
                            d.push_str(" Z");
                        }
                        let _ = writeln!(out, "{pad}<g{common}>");
                        let _ = writeln!(
                            out,
                            r#"{pad}<defs><path id="{guide_name}" d="{d}"/></defs>"#
                        );
                        String::new()
                    }
                    None if !bands.is_empty() => {
                        let _ = writeln!(out, "{pad}<g{common}>");
                        String::new()
                    }
                    None => common.clone(),
                };
                let _ = write!(
                    out,
                    r#"{pad}<text font-family="{}, sans-serif" font-size="{:.2}"{spacing}{style}{weight}{decoration}{common} fill="{}"{} xml:space="preserve">"#,
                    // A family's name is a file's, and can hold "&" or a
                    // quote: written as it is, the SVG was no XML at all.
                    escape_xml(&css_family(if spec.font.is_empty() {
                        "DejaVu Sans"
                    } else {
                        spec.font.as_str()
                    })),
                    block.em,
                    color_hex(doc, &spec.fill),
                    // Its see-through, as a shape's is: written as the
                    // colour alone, see-through text was drawn solid.
                    see_through(&spec.fill),
                );
                // Nothing at all between the tags inside: the block
                // preserves its space (an indent typed into a line is
                // meant), and under `xml:space="preserve"` a newline
                // between two tspans is a space in the text. It was
                // there, one after every line, and a line set to the
                // right or the middle ended a space's width short of
                // where the page ends it — invisible only at the left.
                // Along a guide the text is one run on a textPath: the
                // guide goes into the defs as the renderer flattens it,
                // with the offset as startOffset.
                if guide.is_some() {
                    // Cut where the runs start and stop, as a line is:
                    // a run along a guide is coloured, sized and set in
                    // its own cut as it is anywhere else. The text was
                    // once written whole, and every run on a curve came
                    // out in the block's own colour.
                    let along = spec.text.replace('\n', " ");
                    let mut pieces = String::new();
                    if spec.runs.is_empty() {
                        pieces.push_str(&escape_xml(&along));
                    } else {
                        for (s, e, run) in spec.pieces() {
                            let (s, e) = (s.min(along.len()), e.min(along.len()));
                            if s >= e {
                                continue;
                            }
                            let _ = write!(
                                pieces,
                                "<tspan{}>{}</tspan>",
                                run_attrs(doc, spec, run),
                                escape_xml(&along[s..e])
                            );
                        }
                    }
                    let _ = write!(
                        out,
                        r##"<textPath href="#{guide_name}" startOffset="{:.2}">{pieces}</textPath>"##,
                        starts,
                    );
                    let _ = writeln!(out, "</text>");
                    write_bands(doc, &bands, &pad, out);
                    let _ = writeln!(out, "{pad}</g>");
                } else {
                    for set in &block.lines {
                        let y = set.top + set.ascent;
                        let x = set.x;
                        // A list item's marker, on its first baseline,
                        // in the look of where its paragraph begins.
                        if let Some(mark) = &set.marker {
                            let _ = write!(
                                out,
                                r#"<tspan x="{:.2}" y="{y:.2}"{}>{}</tspan>"#,
                                mark.x,
                                run_look(doc, spec, mark.run),
                                escape_xml(&mark.text)
                            );
                        }
                        // A line no style run touches is one tspan, as it
                        // always was. One a run crosses is cut where the
                        // run starts and stops, each piece carrying only
                        // what its run changes — SVG inherits the rest
                        // from the text element around them, and the x is
                        // given once so the pieces run on from each other.
                        let cuts = line_pieces(spec, set);
                        let gap_on = set.gap > 0.0;
                        let gap = if gap_on {
                            format!(r#" word-spacing="{:.4}""#, set.gap)
                        } else {
                            String::new()
                        };
                        // A line whose paragraph reads right to left is
                        // said to: a reader orders its mixed stretches
                        // by the direction it is told, and left to read
                        // it left to right put the Hebrew of "שלום abc"
                        // on the left. Read that way, the line starts at
                        // its right end, so that is where it is placed.
                        // A line whose paragraph reads right to left is
                        // said to, by an embedding round the whole line
                        // (U+202B … U+202C): a reader orders the line's
                        // mixed stretches by it, and told nothing, put the
                        // Hebrew of "שלום abc" on its left. Marks in the
                        // text rather than `direction`, which resvg reads
                        // nothing from; and the line placed by its middle,
                        // since readers disagree about which end a line
                        // read right to left starts from, and the middle
                        // is the same to all of them.
                        if set.rtl {
                            let spaces = chitrakar_render::text::spread_spaces(&set.text) as f32;
                            // A reader spaces out after the line's last
                            // letter too, which the page does not: its
                            // middle is half a tracking further on.
                            let middle = x + (set.width + set.gap * spaces + track) / 2.0;
                            let _ = write!(
                                out,
                                r#"<tspan x="{middle:.2}" y="{y:.2}" text-anchor="middle">"#
                            );
                        }
                        // Cut again where the line changes to or from a
                        // script with rules of its own, and said to start
                        // there: a reader shapes what follows on by the
                        // first script in it, and the Hindi after an
                        // English word came out broken apart. And at a tab
                        // in a line spread wide, which takes no share of
                        // the spread on the page and is a space in SVG.
                        let mut cuts_at: Vec<(&str, Option<usize>, Option<f32>, bool)> = Vec::new();
                        let mut from = 0;
                        for (piece, run) in &cuts {
                            let (mut open, mut starts) = (0, None);
                            for (i, c) in piece.char_indices() {
                                let start = set
                                    .turns
                                    .iter()
                                    .find(|(b, _)| *b == from + i && *b > 0)
                                    .map(|(_, x)| *x);
                                let tab = c == '\t' && gap_on;
                                let after_tab = i > 0
                                    && gap_on
                                    && piece.as_bytes()[i - 1] == b'\t'
                                    && c != '\t';
                                if i > open
                                    && (start.is_some()
                                        || after_tab
                                        || (tab && piece.as_bytes()[i - 1] != b'\t'))
                                {
                                    cuts_at.push((
                                        &piece[open..i],
                                        *run,
                                        starts.take(),
                                        gap_on && piece[open..i].starts_with('\t'),
                                    ));
                                    open = i;
                                }
                                if i == open {
                                    starts = start.or(starts);
                                }
                            }
                            cuts_at.push((
                                &piece[open..],
                                *run,
                                starts,
                                gap_on && piece[open..].starts_with('\t'),
                            ));
                            from += piece.len();
                        }
                        let last = cuts_at.len().saturating_sub(1);
                        for (n, (piece, run, starts, tab)) in cuts_at.iter().enumerate() {
                            let at = if n == 0 && !set.rtl {
                                format!(r#" x="{x:.2}" y="{y:.2}""#)
                            } else if let Some(x) = starts.filter(|_| !set.rtl) {
                                format!(r#" x="{x:.2}" y="{y:.2}""#)
                            } else {
                                String::new()
                            };
                            let gap = if *tab {
                                r#" word-spacing="0""#
                            } else {
                                gap.as_str()
                            };
                            let (open, close) = match (set.rtl, n == 0, n == last) {
                                (true, a, b) => (
                                    if a { "\u{202B}" } else { "" },
                                    if b { "\u{202C}" } else { "" },
                                ),
                                _ => ("", ""),
                            };
                            // A hyphen the line ends with and the text has
                            // not (a soft one in it is not drawn here).
                            let (piece, hyphen) = if set.hyphen && n == last {
                                (piece.trim_end_matches('\u{AD}'), "-")
                            } else {
                                (*piece, "")
                            };
                            let _ = write!(
                                out,
                                "<tspan{at}{gap}{}>{open}{}{hyphen}{close}</tspan>",
                                run_attrs(doc, spec, *run),
                                escape_xml(&tabs_apart(piece, set))
                            );
                        }
                        if set.rtl {
                            let _ = write!(out, "</tspan>");
                        }
                    }
                    let _ = writeln!(out, "</text>");
                    if !bands.is_empty() {
                        write_bands(doc, &bands, &pad, out);
                        let _ = writeln!(out, "{pad}</g>");
                    }
                }
            }
            // A clone layer has no picture of its own either — it paints
            // with what is under it — but what it *lays* is one, and SVG
            // can carry that: an image of the strokes filled with what
            // they lift, placed the way a brush layer's is. It used to be
            // left out, so an SVG of a retouched page had none of the
            // retouching in it.
            NodeKind::Clone { .. } if matches!(clone_picture(doc, child), Ok(Some(_))) => {
                if let Ok(Some((laid, at))) = clone_picture(doc, child) {
                    let (w, h) = (laid.width, laid.height);
                    if let Ok(png) = crate::encode_png(w, h, &laid.rgba8) {
                        let _ = writeln!(out, "{pad}<g{common}>");
                        let _ = writeln!(
                            out,
                            r#"{pad}  <image width="{w}" height="{h}"{} href="data:image/png;base64,{}"/>"#,
                            placement(at),
                            base64(&png)
                        );
                        let _ = writeln!(out, "{pad}</g>");
                    }
                }
            }
            // These are changes to what is under them rather than
            // pictures of their own, and SVG has no equivalent that
            // composites the way ours does — and a clone whose
            // surroundings cannot be drawn aside is left out with them.
            NodeKind::Adjustment(_) | NodeKind::Filter(_) | NodeKind::Clone { .. } => {
                let _ = writeln!(
                    out,
                    "{pad}<!-- {} layer '{}' has no SVG equivalent; omitted -->",
                    match node.kind {
                        NodeKind::Adjustment(_) => "adjustment",
                        NodeKind::Filter(_) => "filter",
                        _ => "clone",
                    },
                    // Not escaped alone: two dashes in a name ended the
                    // comment, and the whole file was not well-formed.
                    in_comment(&node.name)
                );
            }
        }
        if !masked.is_empty() {
            let _ = writeln!(out, "{pad}</g>");
        }
        if blurred.is_some() {
            let _ = writeln!(out, "{pad}</g>");
        }
        if shaded.is_some() {
            let _ = writeln!(out, "{pad}</g>");
            let _ = writeln!(out, "{pad}</g>");
        }
        if !confined.is_empty() {
            let _ = writeln!(out, "{pad}</g>");
        }
        if effects.is_some() {
            let _ = writeln!(out, "{pad}</g>");
        }
        if held_again {
            let _ = writeln!(out, "{pad}</g>");
        }
        if !cut.is_empty() {
            let _ = writeln!(out, "{pad}</g>");
        }
    }
    Ok(())
}

/// Which of a layer's effects a filter is for.
#[derive(Clone, Copy)]
enum Wearing {
    All,
    /// Its blur, inside what holds the layer.
    Blur,
    /// The shadows inside it and the colours laid over it before them,
    /// between the two.
    Inside,
    /// The rest, round what holds it, which lets this much through at most —
    /// and whether the shadows inside it are among them, or said already.
    Held(f32, bool),
}

/// A layer's effects as an SVG filter, written into the defs; its id, or
/// `None` for a layer with none that draw.
///
/// Each is built the way the engine builds it (`draw_effect`), from the
/// layer's silhouette in one flat colour: a drop shadow is the alpha
/// blurred and moved, under the layer; an outline is the alpha taken at
/// half of what the layer's opacity makes it and grown, under the layer;
/// an inner shadow is the hole around the layer blurred and moved and
/// kept inside it, over the layer. Only the outline is not exact: the
/// engine grows by a true distance, which is round, and SVG grows by a
/// box, so round a turned or curved edge a reader's outline reaches
/// further at the corners.
///
/// Before this every effect was left out, so every exported shadow and
/// outline simply was not there — found by having a reader that is not
/// us draw the pages nobody wrote and comparing only what they cover.
fn effect_filter(
    doc: &Document,
    id: NodeId,
    defs: &mut String,
    wearing: Wearing,
) -> Option<String> {
    let node = doc.node(id).ok()?;
    // What goes under the layer, as faint as what it is held to leaves it.
    let under_at = match wearing {
        Wearing::Held(most, _) => most,
        _ => 1.0,
    };
    // What the engine draws effects for: a layer with a silhouette. An
    // adjustment, a filter and a copy of one have none.
    if node.effects.is_empty()
        || matches!(node.kind, NodeKind::Adjustment(_) | NodeKind::Filter(_))
        || chitrakar_render::rewrites_what_is_under_it(doc, id)
    {
        return None;
    }
    // The most that what it is clipped to lets through of it.
    // (Inside what holds it, it is not held yet.)
    let base = held_by(doc, id).filter(|_| !matches!(wearing, Wearing::Blur | Wearing::Inside));
    let held = base.map_or(1.0, |base| chitrakar_render::held_at_most(doc, base));
    // Of one that fades across it the least, for where an outline begins: a
    // filter has one number for the whole of a layer.
    let least = base
        .and_then(|base| chitrakar_render::cover_fades(doc, base))
        .unwrap_or(held);
    let reach = chitrakar_doc::Effect::reach_of(&node.effects);
    // A frame's silhouette is the box it is cut to, which on an upright
    // frame is its box rounded to whole pixels of the page (`frame_cut`,
    // and the clipPath written from it) — not its exact box, which the
    // region was cut from: a frame ending a fraction past a pixel's edge
    // fills that pixel on the page, and its filter stopped short of it,
    // so a reader left a frame's last column out wherever it wore an
    // effect.
    let silhouette = match &node.kind {
        NodeKind::Artboard { width, height, .. } => {
            let to_page = chitrakar_render::ancestor_space(doc, id).compose(node.transform);
            let (bx, by, bw, bh) = chitrakar_render::frame_cut(to_page, *width, *height);
            chitrakar_render::transformed_local_bounds(node.transform, (bx, by, bx + bw, by + bh))
        }
        _ => chitrakar_render::bounds_in_parent_space(doc, id).ok()?,
    };
    let (x, y, w, h) = match silhouette {
        chitrakar_render::Bounds::Rect(x0, y0, x1, y1) => (
            x0 - reach,
            y0 - reach,
            (x1 - x0) + 2.0 * reach,
            (y1 - y0) + 2.0 * reach,
        ),
        chitrakar_render::Bounds::None => return None,
        chitrakar_render::Bounds::Everything => {
            let big = 4.0 * (doc.meta.width.max(doc.meta.height) as f32 + reach);
            (-big, -big, 2.0 * big, 2.0 * big)
        }
    };
    // A blur is taken on the page, in device pixels, and written back in
    // the units of the space the layer sits in.
    let scale = chitrakar_render::ancestor_space(doc, id)
        .max_scale()
        .max(1e-6);
    let spread = |blur: f32| {
        let sigma = blur.abs() * scale;
        if sigma <= 0.01 {
            return 0.0;
        }
        sigma / scale
    };
    let tint = |color: &AuthoredColor, opacity: f32| {
        format!(
            r#"flood-color="{}" flood-opacity="{}""#,
            color_hex(doc, color),
            (color.alpha() * opacity).clamp(0.0, 1.0)
        )
    };
    let blurred = |into: &mut String, from: &str, blur: f32, to: &str| {
        let s = spread(blur);
        if s > 0.0 {
            let _ = write!(
                into,
                r#"<feGaussianBlur in="{from}" stdDeviation="{s}" result="{to}"/>"#
            );
        } else {
            let _ = write!(
                into,
                r#"<feOffset in="{from}" dx="0" dy="0" result="{to}"/>"#
            );
        }
    };
    // A shadow's spread, gained on the coverage once it has been moved
    // to its offset — where the engine's stamp takes it. A reader holds a
    // transfer's answer at one, which is the engine's hold at full. The
    // name of what the flood is to be cut to comes back.
    //
    // At full is as covered as the layer is where it is whole (`full`),
    // its opacity being in its cover: gained to one there and faded after.
    let gained = |into: &mut String, name: &str, (hard, blur): (f32, f32), full: f32| {
        let gain = chitrakar_doc::spread_gain(hard, blur);
        if gain > 1.0 && full < 1.0 {
            let full = full.max(1e-3);
            let _ = write!(
                into,
                r#"<feComponentTransfer in="{name}o" result="{name}w"><feFuncA type="linear" slope="{}" intercept="0"/></feComponentTransfer><feComponentTransfer in="{name}w" result="{name}g"><feFuncA type="linear" slope="{full}" intercept="0"/></feComponentTransfer>"#,
                gain / full
            );
            format!("{name}g")
        } else if gain > 1.0 {
            let _ = write!(
                into,
                r#"<feComponentTransfer in="{name}o" result="{name}g"><feFuncA type="linear" slope="{gain}" intercept="0"/></feComponentTransfer>"#
            );
            format!("{name}g")
        } else {
            format!("{name}o")
        }
    };
    // A shade inside a layer that has more to come from its cover, an outline
    // or a shadow round it, is laid on what is there and adds none to it: the
    // outline along a fade began where the shade had made it whole. (Read
    // back by `shaded_within`.)
    let within = matches!(wearing, Wearing::Inside)
        && node.effects.iter().any(|e| {
            matches!(
                e,
                chitrakar_doc::Effect::DropShadow { .. } | chitrakar_doc::Effect::Outline { .. }
            )
        });
    let mut body = String::new();
    let (mut under, mut over) = (Vec::new(), Vec::new());
    // What goes down between them: the layer, or the layer in its colour
    // overlays, each taken over the one before.
    let mut source = String::from("SourceGraphic");
    for (k, effect) in node.effects.iter().enumerate() {
        let name = format!("fx{k}");
        match effect {
            // Taken before everything else, wherever it is written
            // (`blurred_first` below).
            chitrakar_doc::Effect::Blur { .. } => continue,
            // Not this one's to say.
            chitrakar_doc::Effect::ColorOverlay { .. }
            | chitrakar_doc::Effect::InnerShadow { .. } => {
                if matches!(wearing, Wearing::Blur | Wearing::Held(_, true)) {
                    continue;
                }
            }
            _ if matches!(wearing, Wearing::Blur | Wearing::Inside) => continue,
            _ => {}
        }
        match effect {
            chitrakar_doc::Effect::Blur { .. } => {}
            // Every pixel of the layer `w` of the way to the colour at its
            // own cover: the colour cut to the layer, weighed `w` against
            // the layer at `1 - w` — premultiplied and in linear light,
            // which is how a reader composites and how the engine
            // recolours (`wear_overlay`).
            chitrakar_doc::Effect::ColorOverlay { color, opacity } => {
                let w = (color.alpha() * opacity).clamp(0.0, 1.0);
                if w.is_nan() || w <= 0.0 {
                    continue;
                }
                let _ = write!(
                    body,
                    r#"<feFlood flood-color="{}" flood-opacity="1"/><feComposite in2="SourceAlpha" operator="in" result="{name}f"/><feComposite in="{name}f" in2="{source}" operator="arithmetic" k1="0" k2="{w}" k3="{}" k4="0" result="{name}"/>"#,
                    color_hex(doc, color),
                    1.0 - w
                );
                source = name;
            }
            chitrakar_doc::Effect::DropShadow {
                dx,
                dy,
                blur,
                color,
                opacity,
                spread: hard,
            } => {
                if *opacity <= 0.0 {
                    continue;
                }
                blurred(&mut body, "SourceAlpha", *blur, &format!("{name}b"));
                let _ = write!(
                    body,
                    r#"<feOffset in="{name}b" dx="{dx}" dy="{dy}" result="{name}o"/>"#
                );
                let shape = gained(&mut body, &name, (*hard, *blur), node.opacity);
                let _ = write!(
                    body,
                    r#"<feFlood {}/><feComposite in2="{shape}" operator="in" result="{name}"/>"#,
                    tint(color, *opacity * under_at)
                );
                under.push(name);
            }
            chitrakar_doc::Effect::Outline {
                width,
                color,
                opacity,
            } => {
                if *opacity <= 0.0 || *width <= 0.0 {
                    continue;
                }
                // Inside is where the layer is at least half as covered
                // as its opacity lets it be — a step there, steep enough
                // to be one at eight bits.
                // (Clipped to a faded layer, that is part of it, and is
                // said with it: no fade of the layer's own.)
                let fullest = chitrakar_render::fullest_cover(doc, id) * least;
                let edge = chitrakar_render::outline_edge(node.opacity, fullest);
                // How steep says how much of the edge is what the layer
                // holds, not its opacity: read back, the two were taken
                // for the one, and a group at a half holding shapes at a
                // half came in at a quarter, its shapes at twice over.
                let steep = if fullest < 1.0 {
                    1000.0 + fullest
                } else {
                    1000.0
                };
                let _ = write!(
                    body,
                    r#"<feComponentTransfer in="SourceAlpha" result="{name}i"><feFuncA type="linear" slope="{steep}" intercept="{}"/></feComponentTransfer>"#,
                    0.5 - steep * edge,
                );
                // Grown by a circle, as the renderer grows it, where
                // SVG's one dilation grows by a square: corners as far
                // again as the band is wide, and diagonals thick. Four
                // boxes at their angles round the circle, taken
                // together, reach within two in a hundred of it along
                // any edge. Round a corner they are stairs, a quarter of
                // the band to a step, under a pixel in a thin one. In one
                // wider on the page, six, whose corners stand as far
                // outside the circle as the notches between them fall
                // inside, and a blur half as wide as a step, made an edge
                // again halfway up, is the circle.
                let round = *width * scale >= OUTLINE_ROUNDED;
                let off = if round { OUTLINE_CORNERS } else { 0.0 };
                let mut grown = Vec::new();
                let boxes = if round { 6 } else { 4 };
                for k in 0..boxes {
                    let angle = 90.0 / boxes as f32 * (k as f32 + 0.5);
                    let _ = write!(
                        body,
                        r#"<feMorphology in="{name}i" operator="dilate" radius="{} {}" result="{name}g{k}"/>"#,
                        width * (angle - off).to_radians().cos(),
                        width * (angle + off).to_radians().sin()
                    );
                    grown.push(format!(r#"<feMergeNode in="{name}g{k}"/>"#));
                }
                let _ = write!(
                    body,
                    r#"<feMerge result="{name}g">{}</feMerge>"#,
                    grown.concat(),
                );
                let edge = if round {
                    let soft = width * 0.11;
                    // As steep as an edge two thirds of a pixel wide.
                    let gain =
                        (1.5 * soft * scale * std::f32::consts::TAU.sqrt()).clamp(1.0, 900.0);
                    let _ = write!(
                        body,
                        r#"<feGaussianBlur in="{name}g" stdDeviation="{soft}" result="{name}s"/><feComponentTransfer in="{name}s" result="{name}r"><feFuncA type="linear" slope="{gain}" intercept="{}"/></feComponentTransfer>"#,
                        0.5 - 0.5 * gain
                    );
                    format!("{name}r")
                } else {
                    format!("{name}g")
                };
                let _ = write!(
                    body,
                    r#"<feFlood {}/><feComposite in2="{edge}" operator="in" result="{name}"/>"#,
                    tint(color, *opacity * under_at)
                );
                // Round a faded layer it fades with it, and is not under it
                // (`outline_faded`): as much as the layer at its whole
                // would have left of it, by its opacity less its cover.
                let whole = node.opacity * least;
                if node.opacity < 1.0 {
                    let _ = write!(
                        body,
                        r#"<feComponentTransfer in="SourceAlpha" result="{name}k"><feFuncA type="linear" slope="-1" intercept="{whole}"/></feComponentTransfer><feComposite in="{name}" in2="{name}k" operator="in" result="{name}z"/>"#
                    );
                    under.push(format!("{name}z"));
                    continue;
                }
                under.push(name);
            }
            chitrakar_doc::Effect::InnerShadow {
                dx,
                dy,
                blur,
                color,
                opacity,
                spread: hard,
            } => {
                if *opacity <= 0.0 {
                    continue;
                }
                // The hole round it where it is whole, its opacity being in
                // its cover.
                // (And of that, how much is what it is clipped to lets
                // through, in a ten thousandth on the end, for reading
                // back: it is no fade of the layer's own.)
                let whole = node.opacity * held;
                let _ = if whole < 1.0 {
                    let past = if held < 1.0 { held * 1e-4 } else { 0.0 };
                    write!(
                        body,
                        r#"<feComponentTransfer in="SourceAlpha" result="{name}h"><feFuncA type="linear" slope="{}" intercept="{}"/></feComponentTransfer>"#,
                        -1.0 / whole.max(1e-3),
                        1.0 + past
                    )
                } else {
                    write!(
                        body,
                        r#"<feComponentTransfer in="SourceAlpha" result="{name}h"><feFuncA type="table" tableValues="1 0"/></feComponentTransfer>"#
                    )
                };
                blurred(&mut body, &format!("{name}h"), *blur, &format!("{name}b"));
                let _ = write!(
                    body,
                    r#"<feOffset in="{name}b" dx="{dx}" dy="{dy}" result="{name}o"/>"#
                );
                let shape = gained(&mut body, &name, (*hard, *blur), 1.0);
                let _ = write!(
                    body,
                    r#"<feFlood {}/><feComposite in2="{shape}" operator="in" result="{name}s"/>"#,
                    tint(color, *opacity)
                );
                if !within {
                    let _ = write!(
                        body,
                        r#"<feComposite in="{name}s" in2="SourceAlpha" operator="in" result="{name}"/>"#
                    );
                }
                over.push(name);
            }
            chitrakar_doc::Effect::Bevel { .. } => {
                // The lighting reads its heights a device pixel at a time
                // and says nothing about the space the filter is in, so
                // the light and the heights are written as the page has
                // them, as the engine lights them.
                let page = chitrakar_render::ancestor_space(doc, id);
                let chitrakar_doc::Effect::Bevel {
                    size,
                    depth,
                    lx,
                    ly,
                    altitude,
                    highlight,
                    shadow,
                    opacity,
                } = effect.carried_through(page)
                else {
                    continue;
                };
                let Some(light) = chitrakar_doc::bevel_light(size, depth, [lx, ly], altitude, 1.0)
                else {
                    continue;
                };
                if opacity <= 0.0 {
                    continue;
                }
                let [lx, ly, lz] = light.toward;
                let azimuth = ly.atan2(lx).to_degrees();
                let elevation = lz.clamp(-1.0, 1.0).asin().to_degrees();
                let flat = lz.clamp(1e-4, 1.0 - 1e-4);
                // The heights over the layer's own opacity, as the engine
                // takes them — which SourceAlpha already is, the opacity
                // being the element's and applied after its filter.
                blurred(
                    &mut body,
                    "SourceAlpha",
                    light.sigma / scale,
                    &format!("{name}b"),
                );
                let _ = write!(
                    body,
                    r#"<feDiffuseLighting in="{name}b" surfaceScale="{}" diffuseConstant="1" lighting-color="white" result="{name}l"><feDistantLight azimuth="{azimuth}" elevation="{elevation}"/></feDiffuseLighting>"#,
                    light.surface_scale
                );
                // How much more the slope is lit than the top, and how much
                // less: the lit value is in every channel, and a matrix
                // turns it into the coverage of each, held to one. A
                // reader rounds the lit value to eight bits, so the top
                // itself can come out half a step lit or shaded; that half
                // step is taken off both, or a flat top wears a faint
                // highlight a curve near black makes plain.
                let step = 0.5 / 255.0;
                for (part, color, row) in [
                    (
                        "u",
                        &highlight,
                        format!(
                            "{} 0 0 0 {}",
                            1.0 / (1.0 - flat),
                            -(flat + step) / (1.0 - flat)
                        ),
                    ),
                    (
                        "d",
                        &shadow,
                        format!("{} 0 0 0 {}", -1.0 / flat, (flat - step) / flat),
                    ),
                ] {
                    let _ = write!(
                        body,
                        r#"<feColorMatrix in="{name}l" type="matrix" values="0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 {row}" result="{name}{part}a"/><feFlood {}/><feComposite in2="{name}{part}a" operator="in" result="{name}{part}s"/><feComposite in="{name}{part}s" in2="SourceAlpha" operator="in" result="{name}{part}"/>"#,
                        tint(color, opacity)
                    );
                    over.push(format!("{name}{part}"));
                }
            }
        }
    }
    if within {
        for name in std::mem::take(&mut over) {
            let _ = write!(
                body,
                r#"<feComposite in="{name}s" in2="{source}" operator="atop" result="{name}"/>"#
            );
            source = name;
        }
    }
    // Out of focus before anything is made of it, as the engine does
    // (`wear_blur`): the layer blurred, every blurs' sigma as one, and its
    // alpha beside it, and everything above that read the layer reads
    // these instead.
    let soft = spread(chitrakar_doc::Effect::blur_of(&node.effects));
    if soft > 0.0 && matches!(wearing, Wearing::All | Wearing::Blur) {
        let swap = |s: &str| {
            s.replace(r#""SourceGraphic""#, r#""fxsoft""#)
                .replace(r#""SourceAlpha""#, r#""fxsofta""#)
        };
        body = format!(
            r#"<feGaussianBlur in="SourceGraphic" stdDeviation="{soft}" result="fxsoft"/><feColorMatrix in="fxsoft" type="matrix" values="0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 1 0" result="fxsofta"/>{}"#,
            swap(&body)
        );
        if source == "SourceGraphic" {
            source = String::from("fxsoft");
        }
    }
    if under.is_empty() && over.is_empty() && source == "SourceGraphic" {
        return None;
    }
    let mut merge = String::from("<feMerge>");
    for n in under
        .iter()
        .map(String::as_str)
        .chain([source.as_str()])
        .chain(over.iter().map(String::as_str))
    {
        let _ = write!(merge, r#"<feMergeNode in="{n}"/>"#);
    }
    merge.push_str("</feMerge>");
    let filter = fresh_def_id(&format!("effects{}", id.0));
    let _ = writeln!(
        defs,
        r#"<filter id="{filter}" filterUnits="userSpaceOnUse" x="{x}" y="{y}" width="{w}" height="{h}">{body}{merge}</filter>"#
    );
    Some(filter)
}

/// A `mask="url(#…)"` attribute, with the mask itself written into the
/// defs as a picture of what it lets through: white with the coverage in
/// its alpha, which reads the same whether the mask is taken by its
/// luminance or by its alpha. Empty when the layer has no mask.
fn mask_attrs(doc: &Document, id: NodeId, defs: &mut String) -> String {
    let own = doc.node(id).ok().and_then(|n| n.mask.as_ref());
    if let Some((shape, at, invert)) = own.and_then(crate::pdf::hard_edged) {
        return cut_by(&format!("mask{}", id.0), shape, at, invert, defs);
    }
    let Ok(Some(m)) = chitrakar_render::mask_pixels(doc, id) else {
        return String::new();
    };
    let Ok(png) = crate::encode_png(m.width, m.height, &m.rgba8) else {
        return String::new();
    };
    let (w, h) = (m.width, m.height);
    let [x, y] = m.origin;
    let name = fresh_def_id(&format!("mask{}", id.0));
    let _ = writeln!(
        defs,
        r#"<mask id="{name}" maskUnits="userSpaceOnUse" x="{x}" y="{y}" width="{w}" height="{h}"><image x="{x}" y="{y}" width="{w}" height="{h}" href="data:image/png;base64,{}"/></mask>"#,
        base64(&png)
    );
    format!(r#" mask="url(#{name})""#)
}

/// A `clip-path="url(#…)"` attribute, with a shape written into the defs as
/// what is let through, or all but it. A region with a hard edge is a clip to
/// every reader, sharp however large it is seen; written as a picture of its
/// coverage, a logo's clipped edge was a stair of its page's pixels.
fn cut_by(
    base: &str,
    shape: &VectorShape,
    at: Transform,
    invert: bool,
    defs: &mut String,
) -> String {
    let name = fresh_def_id(base);
    // The commands a PDF is written in, in SVG's letters.
    let mut d = String::new();
    if invert {
        d.push_str("M-1000000,-1000000 H1000000 V1000000 H-1000000 Z ");
    }
    for line in crate::pdf::path_ops(shape).lines() {
        let (at, op) = line.rsplit_once(' ').unwrap_or(("", line));
        match op {
            "m" => d.push('M'),
            "l" => d.push('L'),
            "c" => d.push('C'),
            "re" => {
                let v: Vec<&str> = at.split(' ').collect();
                let _ = write!(d, "M{} {} h{} v{} h-{} Z ", v[0], v[1], v[2], v[3], v[2]);
                continue;
            }
            _ => {
                d.push_str("Z ");
                continue;
            }
        }
        d.push_str(at);
        d.push(' ');
    }
    let _ = writeln!(
        defs,
        r#"<clipPath id="{name}"><path d="{}" clip-rule="evenodd"{}/></clipPath>"#,
        d.trim_end(),
        placement(at)
    );
    format!(r#" clip-path="url(#{name})""#)
}

/// An id for something written into the defs, not yet given in this
/// file: a layer an original and its live copy both write is written
/// twice, and an id is one to a file. Counted for each layer and use, not
/// looked for in what is written: sixteen hundred copies of a shape with a
/// shadow searched the file for every id before theirs, a minute's work.
fn fresh_def_id(base: &str) -> String {
    let k = DEF_IDS.with(|ids| {
        let mut ids = ids.borrow_mut();
        let next = ids.entry(base.to_string()).or_insert(0usize);
        *next += 1;
        *next - 1
    });
    match k {
        0 => base.to_string(),
        k => format!("{base}_{k}"),
    }
}

/// The copy being written that `id` stands in for a layer of: among a
/// copy's stand-ins a layer is held to the one under it in the copy's list,
/// not among its own siblings.
fn standing_in(doc: &Document, id: NodeId) -> Option<NodeId> {
    STANDING
        .with(|s| s.borrow().last().copied())
        .filter(|copy| {
            chitrakar_render::copy_children(doc, *copy).is_ok_and(|parts| parts.contains(&id))
        })
}

/// What a layer is clipped to, where it is being written.
fn held_by(doc: &Document, id: NodeId) -> Option<NodeId> {
    let base = match standing_in(doc, id) {
        Some(copy) => chitrakar_render::stand_in_base(doc, copy, id),
        None => chitrakar_render::clip_base(doc, id),
    };
    base.ok().flatten()
}

/// The same for a clipped layer, whose mask is the picture the layer
/// below it makes, let through `gain` times over; and the most of it any
/// pixel is let through as it stands. Empty when the layer is not clipped
/// to anything.
fn clip_attrs(doc: &Document, id: NodeId, gain: f32, defs: &mut String) -> (String, f32) {
    // Held to a plain shape, it is cut by the shape.
    if let Some(base) = held_by(doc, id).filter(|_| standing_in(doc, id).is_none()) {
        if let Some((shape, at)) = plain_shape(doc, base) {
            return (
                cut_by(&format!("clip{}", id.0), shape, at, false, defs),
                1.0,
            );
        }
    }
    let Ok(Some(mut m)) = clip_seen(doc, id) else {
        return (String::new(), 1.0);
    };
    let most = m
        .rgba8
        .iter()
        .skip(3)
        .step_by(4)
        .max()
        .map_or(1.0, |a| *a as f32 / 255.0);
    if gain > 1.0 {
        for a in m.rgba8.iter_mut().skip(3).step_by(4) {
            *a = (*a as f32 * gain).round().min(255.0) as u8;
        }
    }
    (mask_of(id, &m, defs), most)
}

/// The same, whole wherever any of it is let through: where the layer has an
/// edge at all, for what is cast from its edges.
fn edge_attrs(doc: &Document, id: NodeId, defs: &mut String) -> String {
    let Ok(Some(mut m)) = clip_seen(doc, id) else {
        return String::new();
    };
    for a in m.rgba8.iter_mut().skip(3).step_by(4) {
        *a = if *a > 0 { 255 } else { 0 };
    }
    mask_of(id, &m, defs)
}

/// The shape a layer is and nothing besides, whole wherever it is: filled,
/// with no stroke, fade, mask or effect; and where it stands.
fn plain_shape(doc: &Document, id: NodeId) -> Option<(&VectorShape, Transform)> {
    let node = doc.node(id).ok()?;
    let NodeKind::Vector {
        shape,
        fill,
        stroke: None,
        gradient,
    } = &node.kind
    else {
        return None;
    };
    let solid = match gradient {
        Some(g) => g.stops().iter().all(|s| s.color.alpha() >= 1.0),
        None => fill.as_ref().is_some_and(|c| c.alpha() >= 1.0),
    };
    let plain = node.visible && node.opacity >= 1.0 && node.mask.is_none() && !node.clipped;
    (solid && plain && node.effects.is_empty()).then_some((shape, node.transform))
}

fn clip_seen(
    doc: &Document,
    id: NodeId,
) -> Result<Option<chitrakar_render::PaintedPixels>, chitrakar_doc::DocError> {
    match standing_in(doc, id) {
        Some(copy) => chitrakar_render::stand_in_clip_pixels(doc, copy, id),
        None => chitrakar_render::clip_pixels(doc, id),
    }
}

fn mask_of(id: NodeId, m: &chitrakar_render::PaintedPixels, defs: &mut String) -> String {
    let Ok(png) = crate::encode_png(m.width, m.height, &m.rgba8) else {
        return String::new();
    };
    let (w, h) = (m.width, m.height);
    let [x, y] = m.origin;
    // Named for this writing of it: a layer of an original that a copy
    // stands in for some of is written again there, held to another.
    let name = fresh_def_id(&format!("clip{}", id.0));
    let _ = writeln!(
        defs,
        r#"<mask id="{name}" maskUnits="userSpaceOnUse" x="{x}" y="{y}" width="{w}" height="{h}"><image x="{x}" y="{y}" width="{w}" height="{h}" href="data:image/png;base64,{}"/></mask>"#,
        base64(&png)
    );
    format!(r#" mask="url(#{name})""#)
}

/// What cuts a closed path's doubled stroke down to the band lying on one
/// side of it: a clip to the path for a band inside (`offset > 0`), and
/// for one outside a clip to a box round it with the path cut out of it —
/// even-odd, so what the box leaves is exactly what the path does not
/// cover. A clip rather than a mask, because a clip is a region to every
/// reader (ours brings it back as one, where a mask is pictures). Writes
/// the definition and gives the attribute that uses it.
fn side_cut(d: &str, offset: f32, around: [f32; 4], child: NodeId, defs: &mut String) -> String {
    let name = fresh_def_id(&format!("band{}", child.0));
    let region = if offset > 0.0 {
        d.to_string()
    } else {
        let [x0, y0, x1, y1] = around;
        format!("M{x0},{y0} L{x1},{y0} L{x1},{y1} L{x0},{y1} Z {d}")
    };
    let _ = writeln!(
        defs,
        r#"<clipPath id="{name}"><path d="{region}" clip-rule="evenodd"/></clipPath>"#
    );
    format!(r#" clip-path="url(#{name})""#)
}

/// Underline and strike-through bands, in the text's own space, each in
/// its stretch's colour.
fn write_bands(doc: &Document, bands: &[([f32; 4], AuthoredColor)], pad: &str, out: &mut String) {
    for ([x0, y0, x1, y1], fill) in bands {
        let a = fill.alpha();
        let opacity = if a < 1.0 {
            format!(r#" fill-opacity="{a}""#)
        } else {
            String::new()
        };
        let _ = writeln!(
            out,
            r#"{pad}<rect x="{x0}" y="{y0}" width="{}" height="{}" fill="{}"{opacity}/>"#,
            x1 - x0,
            y1 - y0,
            color_hex(doc, fill)
        );
    }
}

/// The CSS name for a blend mode: the spec's, hyphenated where it has
/// two words.
/// One of Photoshop's own is the nearest the spec has, which the export
/// window says.
fn css_blend(mode: BlendMode) -> &'static str {
    match mode.in_the_spec() {
        BlendMode::Normal => "normal",
        BlendMode::Multiply => "multiply",
        BlendMode::Screen => "screen",
        BlendMode::Overlay => "overlay",
        BlendMode::Darken => "darken",
        BlendMode::Lighten => "lighten",
        BlendMode::ColorDodge => "color-dodge",
        BlendMode::ColorBurn => "color-burn",
        BlendMode::HardLight => "hard-light",
        BlendMode::SoftLight => "soft-light",
        BlendMode::Difference => "difference",
        BlendMode::Exclusion => "exclusion",
        BlendMode::Hue => "hue",
        BlendMode::Saturation => "saturation",
        BlendMode::Color => "color",
        BlendMode::Luminosity => "luminosity",
        _ => "normal",
    }
}

/// Outlines as one path's data, each closed: filled under the nonzero
/// rule, they are the region they were made to cover (`strokes`).
fn outlines_d(outlines: &[crate::strokes::Outline]) -> String {
    let mut d = String::new();
    for o in outlines {
        let _ = write!(d, "M{:.3},{:.3}", o.start[0], o.start[1]);
        for p in &o.pieces {
            let _ = match p {
                crate::strokes::Piece::Line(e) => write!(d, " L{:.3},{:.3}", e[0], e[1]),
                crate::strokes::Piece::Cubic(c1, c2, e) => write!(
                    d,
                    " C{:.3},{:.3} {:.3},{:.3} {:.3},{:.3}",
                    c1[0], c1[1], c2[0], c2[1], e[0], e[1]
                ),
            };
        }
        d.push_str(" Z ");
    }
    d.trim_end().to_string()
}

/// Whether a frame is drawn by the engine where it stands, letting what
/// it holds blend with the page under it — plain and upright, as
/// `render_child` has it — while holding a blended layer that needs the
/// page. Such a frame goes to SVG with its cut on each layer it holds
/// rather than on itself, since a clipped group is isolated in every
/// reader and the blends would meet only what the frame holds.
///
/// Not a frame holding what works on the page (an adjustment, a filter,
/// a clone), which SVG has other troubles with, nor one holding another
/// such frame: its cut would be read in that frame's space, not this
/// one's. Both go as they always have.
fn passes_through(doc: &Document, id: NodeId, held: bool, space: Transform) -> bool {
    let Ok(node) = doc.node(id) else {
        return false;
    };
    if !matches!(node.kind, NodeKind::Artboard { .. }) {
        return false;
    }
    let t = space.compose(node.transform);
    let plain = node.opacity >= 1.0
        && node.blend == BlendMode::Normal
        && node.mask.is_none()
        && node.effects.is_empty()
        && !(held && node.clipped)
        && t.b.abs() < 1e-6
        && t.c.abs() < 1e-6;
    let blends = chitrakar_render::reads_backdrop(doc, id).unwrap_or(false)
        && !chitrakar_render::works_on_what_is_under(doc, id).unwrap_or(true);
    let nested = doc.children_of(id).is_ok_and(|kids| {
        kids.iter().any(|&k| {
            matches!(doc.node(k).map(|n| &n.kind), Ok(NodeKind::Artboard { .. }))
                && chitrakar_render::reads_backdrop(doc, k).unwrap_or(false)
        })
    });
    plain && blends && !nested
}

/// The blend a copy is brought down by when it has none of its own: the
/// first one along the copies to what they copy.
fn copied_blend(doc: &Document, id: NodeId) -> BlendMode {
    let mut at = id;
    for _ in 0..chitrakar_doc::MAX_DEPTH {
        let Ok(node) = doc.node(at) else {
            break;
        };
        if node.blend != BlendMode::Normal {
            return node.blend;
        }
        match &node.kind {
            NodeKind::Instance { of, .. } => at = *of,
            _ => break,
        }
    }
    BlendMode::Normal
}

/// A group's attributes with `isolation:isolate` in them, for a group
/// whose layers read what is under them (`reads_backdrop`): the engine
/// draws such a group on a surface of its own, so a blend inside it
/// meets only what is inside it. A plain `<g>` is not isolated in SVG,
/// so a Darken layer in a group darkened the whole page in a reader.
fn isolated(common: String) -> String {
    match common.find(r#" style=""#) {
        Some(at) => {
            let mut s = common;
            s.insert_str(at + r#" style=""#.len(), "isolation:isolate;");
            s
        }
        None => format!(r#"{common} style="isolation:isolate""#),
    }
}

fn common_attrs(node: &chitrakar_doc::Node) -> String {
    let mut s = String::new();
    let t = node.transform;
    if t != Transform::default() {
        let _ = write!(
            s,
            r#" transform="matrix({} {} {} {} {} {})""#,
            t.a, t.b, t.c, t.d, t.e, t.f
        );
    }
    if node.opacity < 1.0 {
        let _ = write!(s, r#" opacity="{}""#, node.opacity);
    }
    match node.blend {
        BlendMode::Normal => {}
        // The spec's own names, which are what CSS calls them too, so a
        // blend travels as itself.
        other => {
            let _ = write!(s, r#" style="mix-blend-mode:{}""#, css_blend(other));
        }
    }
    s
}

/// A round shape whose line, lying across its edge, reaches from every side
/// to the middle: the shape's own paint, and over it the shape again filled
/// and stroked in the line's colour, the two faded as one. Its line alone is
/// what Chromium strokes by a second outline moved in by half the line,
/// which past the middle turns inside out: the fill showed there. So does
/// the line past the far side, when it is wider than twice the shape, which
/// leaves a ring: thinner lines are laid under it until the last meets the
/// shape.
#[allow(clippy::too_many_arguments)]
fn covered(
    doc: &Document,
    pad: &str,
    shape: &str,
    common: &str,
    paint: &str,
    line: &chitrakar_doc::Stroke,
    // The shape's shorter side.
    least: f32,
    id: NodeId,
    defs: &mut String,
    fade: f32,
    out: &mut String,
) {
    let mut solid = line.clone();
    solid.color = line.color.with_alpha(1.0);
    let over = paint_attrs(
        doc,
        Some(&solid.color),
        Some(&solid),
        None,
        id,
        defs,
        true,
        1.0,
    );
    let seen = line.color.alpha() * fade;
    let through = if seen < 1.0 {
        format!(r#" opacity="{seen}""#)
    } else {
        String::new()
    };
    let _ = writeln!(out, "{pad}<g{common}>");
    let _ = writeln!(out, "{pad}  <{shape}{paint}/>");
    // (Past the ring's edge by a little: laid just to it, the two smoothed
    // edges left a pale thread between them.)
    let mut thinner = line.width - 2.0 * least;
    if thinner > 0.0 {
        thinner = (thinner + (0.2 * least).max(3.0)).min(line.width);
    }
    if thinner <= 0.0 {
        let _ = writeln!(out, "{pad}  <{shape}{over}{through}/>");
    } else {
        // Each reaches in past the one before; a shape next to nothing
        // under a huge line needs no more than these.
        let step = (1.9 * least).max(thinner / 24.0);
        let _ = writeln!(out, "{pad}  <g{over}{through}>");
        let _ = writeln!(out, "{pad}    <{shape}/>");
        while thinner > 0.0 {
            let _ = writeln!(out, r#"{pad}    <{shape} stroke-width="{thinner}"/>"#);
            thinner -= step;
        }
        let _ = writeln!(out, "{pad}  </g>");
    }
    let _ = writeln!(out, "{pad}</g>");
}

#[allow(clippy::too_many_arguments)]
fn paint_attrs(
    doc: &Document,
    fill: Option<&AuthoredColor>,
    stroke: Option<&chitrakar_doc::Stroke>,
    gradient: Option<&Gradient>,
    id: NodeId,
    defs: &mut String,
    // Whether the stroke has ends and corners of its own to say
    // something about: true for a path's line, false for the band lying
    // inside a rect's or an ellipse's closed outline — unless the band is
    // dashed, when each dash has ends of its own.
    ends: bool,
    // The layer's own opacity, taken by each paint as it goes down — the
    // engine fades a shape's fill and its stroke each as it paints, so
    // where the stroke lies over the fill the fade is taken twice. SVG's
    // `opacity` on the element took it once over the two together.
    fade: f32,
) -> String {
    let mut s = String::new();
    let alpha = |s: &mut String, which: &str, a: f32| {
        if a < 1.0 {
            let _ = write!(s, r#" {which}-opacity="{a}""#);
        }
    };
    // A gradient paints in place of the flat fill, and exports live: our
    // stops are already in objectBoundingBox units, which is SVG's default.
    if let Some(g) = gradient {
        if !g.stops().is_empty() {
            let name = fresh_def_id(&format!("chitrakar-grad-{}", id.0));
            write_gradient_def(doc, g, &name, defs, id);
            let _ = write!(s, r##" fill="url(#{name})""##);
            alpha(&mut s, "fill", fade);
            if let Some(stroke) = stroke {
                let _ = write!(
                    s,
                    r#" stroke="{}" stroke-width="{}"{}"#,
                    color_hex(doc, &stroke.color),
                    stroke.width,
                    stroke_attrs(doc, stroke, ends, id, defs, fade)
                );
                alpha(&mut s, "stroke", fade * stroke.color.alpha());
            }
            return s;
        }
    }
    match fill {
        Some(c) => {
            let _ = write!(s, r#" fill="{}""#, color_hex(doc, c));
            alpha(&mut s, "fill", fade * c.alpha());
        }
        None => s.push_str(r#" fill="none""#),
    }
    if let Some(stroke) = stroke {
        let _ = write!(
            s,
            r#" stroke="{}" stroke-width="{}"{}"#,
            color_hex(doc, &stroke.color),
            stroke.width,
            stroke_attrs(doc, stroke, ends, id, defs, fade)
        );
        // A stroke's own alpha: dropped from its colour like a fill's and
        // never written anywhere else, so a translucent stroke went into
        // every SVG solid.
        alpha(&mut s, "stroke", fade * stroke.color.alpha());
    }
    s
}

thread_local! {
    /// The copies whose stand-ins are being written, innermost last.
    static STANDING: std::cell::RefCell<Vec<NodeId>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// A copy stood up as layers of its own (`chitrakar_render::stood_up`),
/// with which of its layers stands for which of the document's.
type Stood = (Document, Vec<(NodeId, NodeId)>);

thread_local! {
    /// The copies being written, innermost last, each stood up.
    static STOOD: std::cell::RefCell<Vec<Stood>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// What a clone layer, or a copy of one, lays where it is being written:
/// where the document puts it, or — written inside a copy of something
/// holding it — where that copy does, over what is under the copy.
#[allow(clippy::type_complexity)]
fn clone_picture(
    doc: &Document,
    id: NodeId,
) -> Result<Option<(chitrakar_render::PaintedPixels, Transform)>, chitrakar_doc::DocError> {
    let stood = STOOD.with(|stood| {
        stood.borrow().last().and_then(|(there, map)| {
            map.iter()
                .find(|(from, _)| *from == id)
                .map(|(_, here)| chitrakar_render::clone_pixels_placed(there, *here))
        })
    });
    match stood {
        Some(found) => found,
        None => chitrakar_render::clone_pixels_placed(doc, id),
    }
}

/// Where a picture goes, as the attribute that places it: a plain move
/// as the `translate` every picture here has always been written with,
/// and anything else as the whole matrix.
fn placement(at: Transform) -> String {
    let plain = (at.a - 1.0).abs() < 1e-6
        && (at.d - 1.0).abs() < 1e-6
        && at.b.abs() < 1e-6
        && at.c.abs() < 1e-6;
    let z = |v: f32| v + 0.0;
    if plain {
        format!(r#" transform="translate({} {})""#, z(at.e), z(at.f))
    } else {
        format!(
            r#" transform="matrix({} {} {} {} {} {})""#,
            z(at.a),
            z(at.b),
            z(at.c),
            z(at.d),
            z(at.e),
            z(at.f)
        )
    }
}

/// What a stroke says about itself beyond its colour and width: the dash
/// pattern (the same list of lengths on and off the document keeps), and
/// how it ends and turns.
///
/// SVG takes butt ends and mitred corners as read and so writes nothing
/// for them; the rest are said out loud. The miter limit is four in both,
/// so that too goes without saying.
fn stroke_attrs(
    doc: &Document,
    stroke: &chitrakar_doc::Stroke,
    ends: bool,
    id: NodeId,
    defs: &mut String,
    // The layer's own fade, which a marker takes as the line does: a
    // marker does not take the line's `stroke-opacity`, and a translucent
    // line's arrowheads came out solid.
    fade: f32,
) -> String {
    let mut s = String::new();
    if !stroke.dash.is_empty() && stroke.dash.iter().any(|d| *d > 0.0) {
        let lengths: Vec<String> = stroke.dash.iter().map(|d| d.to_string()).collect();
        let _ = write!(s, r#" stroke-dasharray="{}""#, lengths.join(" "));
        if stroke.dash_offset != 0.0 && stroke.dash_offset.is_finite() {
            let _ = write!(s, r#" stroke-dashoffset="{}""#, stroke.dash_offset);
        }
    }
    if !ends {
        return s;
    }
    match stroke.cap {
        chitrakar_doc::StrokeCap::Butt => {}
        chitrakar_doc::StrokeCap::Round => s.push_str(r#" stroke-linecap="round""#),
        chitrakar_doc::StrokeCap::Square => s.push_str(r#" stroke-linecap="square""#),
    }
    match stroke.join {
        // Miter is SVG's own default, so the join itself needs no
        // attribute — but the *limit* does. SVG's default
        // `stroke-miterlimit` is 4, and so is `MITER_LIMIT`, which is
        // why writing nothing has drawn the right picture so far. That
        // is a coincidence holding two numbers together across a file
        // format, and nothing was watching it: change the constant and
        // every mitred corner in every exported SVG quietly disagrees
        // with the engine, with no audit able to say so — the export
        // comparisons read layer interiors, and a join is all edge.
        // The PDF exporter has always written its own limit out (`M`).
        // This one says it too, so the two agree because they both say
        // the same number rather than because neither had to.
        chitrakar_doc::StrokeJoin::Miter => {
            let _ = write!(s, r#" stroke-miterlimit="{}""#, stroke.miter_limit());
        }
        chitrakar_doc::StrokeJoin::Round => s.push_str(r#" stroke-linejoin="round""#),
        chitrakar_doc::StrokeJoin::Bevel => s.push_str(r#" stroke-linejoin="bevel""#),
    }
    // What sits at either end travels as a real marker, so a reader can
    // still take it off or restyle it — a picture of an arrowhead would
    // be a picture. It is written in units of the stroke's width, which
    // is what sizes one from the line here too.
    // Only a line with ends has anything at them: the engine puts nothing
    // on a closed ring (`marker_pieces`), and SVG would, at the ring's
    // first point — an arrowhead on a closed shape that the page does not
    // have.
    let open = matches!(
        doc.node(id).map(|n| &n.kind),
        Ok(NodeKind::Vector {
            shape: VectorShape::Path { closed: false, points, .. },
            ..
        }) if points.len() >= 2
    );
    for (marker, at_start) in [(stroke.start_marker, true), (stroke.end_marker, false)] {
        if !open {
            break;
        }
        let Some(shape) = marker_path(marker, at_start) else {
            continue;
        };
        let name = fresh_def_id(&format!(
            "chitrakar-{}-{}",
            if at_start { "start" } else { "end" },
            id.0
        ));
        let (l, r) = (chitrakar_doc::MARKER_LENGTH, chitrakar_doc::MARKER_REACH);
        // Visible past its box: a marker's box is cut at the line's end,
        // and a bar or a dot sits half beyond it — half a bar and half a
        // dot were all a reader drew of them, since SVG clips a marker to
        // its box unless told not to.
        let _ = write!(
            defs,
            concat!(
                r#"    <marker id="{name}" markerUnits="strokeWidth" markerWidth="{w}""#,
                r#" markerHeight="{h}" refX="{rx}" refY="{ry}" orient="auto" overflow="visible">"#,
                "\n      <path d=\"{shape}\" fill=\"{fill}\"{alpha}/>\n    </marker>\n"
            ),
            name = name,
            w = l,
            h = r * 2.0,
            // The tip is the point the marker is placed by: at the
            // line's own end for a head, at the middle for a bar or a
            // dot, which is why each shape names its own.
            rx = if at_start { 0.0 } else { l },
            ry = r,
            shape = shape,
            fill = color_hex(doc, &stroke.color),
            alpha = {
                let a = (fade * stroke.color.alpha()).clamp(0.0, 1.0);
                if a < 1.0 {
                    format!(r#" fill-opacity="{a}""#)
                } else {
                    String::new()
                }
            },
        );
        let _ = write!(
            s,
            r##" marker-{}="url(#{name})""##,
            if at_start { "start" } else { "end" }
        );
    }
    s
}

/// One marker's outline in a box `MARKER_LENGTH` long and twice
/// `MARKER_REACH` tall, in units of the stroke's width.
///
/// SVG turns a marker to the direction the line travels, which points
/// away from the line at its last point and into it at its first — so
/// the two ends are drawn as mirror images rather than being placed
/// differently.
fn marker_path(marker: chitrakar_doc::Marker, at_start: bool) -> Option<String> {
    let (l, r) = (chitrakar_doc::MARKER_LENGTH, chitrakar_doc::MARKER_REACH);
    // Where the tip is, and where the body is measured to.
    let (tip, base) = if at_start { (0.0, l) } else { (l, 0.0) };
    Some(match marker {
        chitrakar_doc::Marker::None => return None,
        chitrakar_doc::Marker::Arrow => format!("M{tip},{r} L{base},0 L{base},{h} z", h = r * 2.0),
        // Half a width either side of the point it is placed on.
        chitrakar_doc::Marker::Bar => {
            let (a, b) = (tip - 0.5, tip + 0.5);
            format!("M{a},0 L{b},0 L{b},{h} L{a},{h} z", h = r * 2.0)
        }
        // A disc, as four quarter arcs about the point.
        chitrakar_doc::Marker::Dot => format!(
            "M{x},{y} m-{r},0 a{r},{r} 0 1,0 {d},0 a{r},{r} 0 1,0 -{d},0 z",
            x = tip,
            y = r,
            d = r * 2.0
        ),
    })
}

/// A gradient over a box of the shape's own space rather than over what it
/// fills: whether there was one to write.
fn write_gradient_over(
    doc: &Document,
    g: &Gradient,
    name: &str,
    defs: &mut String,
    id: NodeId,
    [x0, y0, x1, y1]: [f32; 4],
) -> bool {
    if matches!(g, Gradient::Conic { .. }) {
        return false;
    }
    let mut def = String::new();
    write_gradient_def(doc, g, name, &mut def, id);
    let onto = format!("matrix({} 0 0 {} {x0} {y0})", x1 - x0, y1 - y0);
    let attr = r#" gradientTransform=""#;
    let def = match def.contains(attr) {
        true => def.replacen(
            attr,
            &format!(r#" gradientUnits="userSpaceOnUse"{attr}{onto} "#),
            1,
        ),
        false => def.replacen(
            '>',
            &format!(r#" gradientUnits="userSpaceOnUse"{attr}{onto}">"#),
            1,
        ),
    };
    defs.push_str(&def);
    true
}

fn write_gradient_def(doc: &Document, g: &Gradient, name: &str, defs: &mut String, id: NodeId) {
    // SVG has no conic gradient. In the box's own units a conic one is
    // the same picture stretched to any box, so the shape keeps its
    // outline and is filled by a pattern of that one picture, laid over
    // its bounding box — drawn at the size the shape is on the page, so
    // its edges are as sharp as the page's. At one size for every shape,
    // 512, a pie 1500 across had stairs three pixels long at each slice's
    // edge, and at 3000 a seam ten pixels wide.
    if let Gradient::Conic { .. } = g {
        let (w, h) = match (
            chitrakar_render::local_bounds_of(doc, id),
            chitrakar_render::world_transform(doc, id),
        ) {
            (Ok(Some([x0, y0, x1, y1])), Ok(t)) => {
                let k = t.max_scale();
                ((x1 - x0).abs() * k, (y1 - y0).abs() * k)
            }
            _ => (512.0, 512.0),
        };
        // No side past four thousand, and no more than sixteen million
        // pixels in all, which a file carries as a picture.
        let side = |v: f32| (v.ceil() as u32).clamp(16, 4096);
        let (mut w, mut h) = (side(w), side(h));
        while (w as u64) * (h as u64) > 16_000_000 {
            (w, h) = ((w / 2).max(16), (h / 2).max(16));
        }
        let rgba = chitrakar_render::gradient_rgba8(doc, g, w, h);
        if let Ok(png) = crate::encode_png(w, h, &rgba) {
            let _ = writeln!(
                defs,
                r#"    <pattern id="{name}" patternContentUnits="objectBoundingBox" width="1" height="1"><image width="1" height="1" preserveAspectRatio="none" href="data:image/png;base64,{}"/></pattern>"#,
                base64(&png)
            );
        }
        return;
    }
    let (open, close) = match g {
        Gradient::Conic { .. } => unreachable!("written as a pattern above"),
        Gradient::Linear { from, to, .. } => (
            format!(
                r#"    <linearGradient id="{name}" x1="{}" y1="{}" x2="{}" y2="{}">"#,
                from[0], from[1], to[0], to[1]
            ),
            "    </linearGradient>",
        ),
        // Rings through axes of their own are circles about the origin
        // of a space the gradient's transform carries into the box:
        // `q = center + A⁻¹ g`.
        Gradient::Radial {
            center,
            radius,
            axes: Some(axes),
            ..
        } if chitrakar_doc::invert_axes(*axes).is_some() => {
            let inv = chitrakar_doc::invert_axes(*axes).unwrap_or([1.0, 0.0, 0.0, 1.0]);
            (
                format!(
                    r#"    <radialGradient id="{name}" cx="0" cy="0" r="{radius}" gradientTransform="matrix({} {} {} {} {} {})">"#,
                    inv[0], inv[2], inv[1], inv[3], center[0], center[1]
                ),
                "    </radialGradient>",
            )
        }
        Gradient::Radial { center, radius, .. } => (
            format!(
                r#"    <radialGradient id="{name}" cx="{}" cy="{}" r="{radius}">"#,
                center[0], center[1]
            ),
            "    </radialGradient>",
        ),
    };
    // Where the rings start from, when not the centre: in the gradient's
    // own units, which with axes of its own are about the origin and
    // otherwise about the centre — and held inside the outer ring as the
    // renderer holds it, which a reader drawing SVG 2's cone past the
    // ring would otherwise not.
    let open = match g {
        Gradient::Radial {
            center,
            radius,
            axes,
            focus: focus @ Some(_),
            ..
        } => {
            let f = chitrakar_doc::focal_offset(*center, *radius, *axes, *focus);
            let at = match axes {
                Some(a) if chitrakar_doc::invert_axes(*a).is_some() => [0.0, 0.0],
                _ => *center,
            };
            let (fx, fy) = (at[0] + f[0] * radius, at[1] + f[1] * radius);
            match open.strip_suffix('>') {
                Some(head) => format!(r#"{head} fx="{fx}" fy="{fy}">"#),
                None => open,
            }
        }
        _ => open,
    };
    // What it does past its ends, when that is not to carry the end
    // colour on, which is SVG's default as it is ours.
    let open = match g.spread() {
        chitrakar_doc::Spread::Pad => open,
        spread => {
            let word = if spread == chitrakar_doc::Spread::Reflect {
                "reflect"
            } else {
                "repeat"
            };
            match open.strip_suffix('>') {
                Some(head) => format!(r#"{head} spreadMethod="{word}">"#),
                None => open,
            }
        }
    };
    let _ = writeln!(defs, "{open}");
    let mut stops = g.stops().to_vec();
    stops.sort_by(|a, b| {
        a.offset
            .partial_cmp(&b.offset)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    // A line of no length is its first colour throughout, as the page
    // paints it; SVG paints such a line its last, and the export of a
    // ramp dragged out and back to where it began came out another
    // colour.
    if let Gradient::Linear { from, to, .. } = g {
        if (to[0] - from[0]).powi(2) + (to[1] - from[1]).powi(2) < 1e-12 {
            stops.truncate(1);
        }
    }
    for stop in stops {
        let a = stop.color.alpha();
        let _ = writeln!(
            defs,
            r#"      <stop offset="{}" stop-color="{}" stop-opacity="{a}"/>"#,
            stop.offset,
            color_hex(doc, &stop.color)
        );
    }
    let _ = writeln!(defs, "{close}");
}

/// A colour's see-through, as a `fill-opacity` to write beside it, or
/// nothing for a colour that is solid.
fn see_through(color: &AuthoredColor) -> String {
    let a = color.alpha();
    if a < 1.0 {
        format!(r#" fill-opacity="{a}""#)
    } else {
        String::new()
    }
}

/// Resolve an authored color to an sRGB hex, using the document's press
/// profile for CMYK when one is loaded (matching on-canvas rendering).
fn color_hex(doc: &Document, color: &AuthoredColor) -> String {
    // An SVG has no palette of ours to point at, so a colour standing for
    // a swatch exports as what that swatch means.
    let color = color.flat();
    let px = match (color, doc.cmyk_cms()) {
        (AuthoredColor::Cmyk { c, m, y, k, .. }, Some(cms)) => cms.to_working(*c, *m, *y, *k, 1.0),
        _ => {
            // Drop alpha here; it exports separately as fill-opacity.
            let opaque = match *color {
                AuthoredColor::Srgb { r, g, b, .. } => AuthoredColor::Srgb { r, g, b, a: 1.0 },
                AuthoredColor::Cmyk { c, m, y, k, .. } => {
                    AuthoredColor::Cmyk { c, m, y, k, a: 1.0 }
                }
                // `flat` returns one of the two above.
                AuthoredColor::Named { .. } => unreachable!(),
            };
            chitrakar_color::to_working(&opaque)
        }
    };
    let [r, g, b, _] = px.to_srgb8();
    format!("#{r:02x}{g:02x}{b:02x}")
}

/// One set line cut where its style runs start and stop: each piece of
/// the line with the run that governs it.
fn line_pieces<'a>(
    spec: &chitrakar_doc::TextSpec,
    line: &'a chitrakar_render::text::SetLine,
) -> Vec<(&'a str, Option<usize>)> {
    if spec.runs.is_empty() {
        return vec![(line.text.as_str(), None)];
    }
    let (at, len) = (line.at, line.text.len());
    spec.pieces()
        .into_iter()
        .filter_map(|(s, e, run)| {
            let (s, e) = (s.max(at), e.min(at + len));
            (s < e).then(|| (&line.text[s - at..e - at], run))
        })
        .collect()
}

/// What a tspan has to say for its run: only what the run changes, since
/// SVG inherits the rest from the text element the tspans sit in.
fn run_attrs(doc: &Document, spec: &chitrakar_doc::TextSpec, run: Option<usize>) -> String {
    let mut out = run_look(doc, spec, run);
    // Raised or lowered: SVG's own shift, a length up from the baseline,
    // which is the way round the run's is.
    if let Some(run) = run.and_then(|i| spec.runs.get(i)) {
        let rise = run.shift() * spec.styling_under(Some(run)).size;
        if rise.abs() > 1e-4 {
            let _ = write!(out, r#" baseline-shift="{rise:.2}""#);
        }
    }
    out
}

/// What a run changes about how its text looks — its colour, weight,
/// lean, face and size — without where it sits: a list item's marker
/// takes the look of where its paragraph begins and stays on the line.
fn run_look(doc: &Document, spec: &chitrakar_doc::TextSpec, run: Option<usize>) -> String {
    let Some(run) = run.and_then(|i| spec.runs.get(i)) else {
        return String::new();
    };
    let mut out = String::new();
    if let Some(fill) = &run.fill {
        // A solid run in see-through text says so: `fill-opacity` is
        // inherited, and a red word in a block of blue at 0.3 came out
        // pink.
        let own = match see_through(fill) {
            s if s.is_empty() && spec.fill.alpha() < 1.0 => r#" fill-opacity="1""#.to_string(),
            s => s,
        };
        let _ = write!(out, r#" fill="{}"{own}"#, color_hex(doc, fill));
    }
    if let Some(bold) = run.bold {
        let _ = write!(
            out,
            r#" font-weight="{}""#,
            if bold { "bold" } else { "normal" }
        );
    }
    if let Some(italic) = run.italic {
        let _ = write!(
            out,
            r#" font-style="{}""#,
            if italic { "italic" } else { "normal" }
        );
    }
    if let Some(font) = &run.font {
        let _ = write!(
            out,
            r#" font-family="{}, sans-serif""#,
            escape_xml(&css_family(if font.is_empty() {
                "DejaVu Sans"
            } else {
                font.as_str()
            }))
        );
    }
    // A size of its own, said as the em its face is scaled to, which is
    // what `font-size` means — and what the block's own is written as.
    // A run in another face is scaled to another em at the same size
    // (each face's em is its own share of the line), so it says its own
    // too: inheriting the block's, a run in a taller face, or a bold
    // twin with other metrics, came out the wrong size.
    let styling = spec.styling_under(Some(run));
    let em = chitrakar_render::text::em_of(&styling);
    let block = chitrakar_render::text::em_of(&spec.styling_under(None));
    let sized = run.size.is_some() || (em - block).abs() > 0.005;
    if sized {
        let _ = write!(out, r#" font-size="{em:.2}""#);
    }
    if sized || run.letter_spacing.is_some() {
        // Tracking is quoted in ems of the size, and the block's is
        // written as a length at the block's size: a run at its own size
        // tracks at its own, which a reader can only be told again.
        let track = styling.letter_spacing * styling.size;
        if track.abs() > 1e-4 || spec.letter_spacing.abs() > 1e-4 {
            let _ = write!(out, r#" letter-spacing="{track:.3}""#);
        }
    }
    // Underline and strike-through are not said here: they are drawn as
    // the engine's own bands beside the text (see the text arm).
    out
}

thread_local! {
    /// The layer names written as ids in the file being written, so each
    /// is given once (`layer_id`).
    static LAYER_IDS: std::cell::RefCell<LayerIds> = std::cell::RefCell::new(LayerIds::default());
    /// How many of each id in the defs have been given (`fresh_def_id`).
    static DEF_IDS: std::cell::RefCell<std::collections::HashMap<String, usize>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
    /// The live copies whose original is being written again, innermost
    /// last: a layer written there is another element than the same
    /// layer written where it stands, and takes an id of its own.
    static WITHIN: std::cell::RefCell<Vec<NodeId>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The ids given so far, and to which layer: a layer's attributes are
/// put together in more than one place, and it is one id however often.
#[derive(Default)]
struct LayerIds {
    taken: std::collections::HashSet<String>,
    given: std::collections::HashMap<(Vec<NodeId>, NodeId), String>,
    /// For each base, the number to try next: tried from 2 each time, ten
    /// thousand layers called "Path" took seconds to name.
    next: std::collections::HashMap<String, usize>,
}

impl LayerIds {
    fn clear(&mut self) {
        self.taken.clear();
        self.given.clear();
        self.next.clear();
    }
}

/// A layer's name as the `id` of its element, which is where every
/// drawing program — this one's reader too — looks for a layer's name: a
/// file sent out and brought back keeps its layers' names, as Figma's and
/// Illustrator's do. An id is one to a file, so a name met again is given
/// `_2`, `_3`; and one that could be taken for an id this writer makes
/// for its own references (`soft4`, `mask12`, `chitrakar-grad-3`) is
/// given `_` so a gradient's `url(#…)` cannot find a layer instead.
fn layer_id(layer: NodeId, name: &str) -> String {
    let name = name.trim();
    if name.is_empty() {
        return String::new();
    }
    // Digits, or digits and a writing's own `_k` (`effects4_1`, which
    // `fresh_def_id` gives a second writing of the same layer).
    let numbered = |rest: &str| {
        let mut parts = rest.splitn(2, '_');
        let n = parts.next().unwrap_or("");
        let k = parts.next();
        !n.is_empty()
            && n.chars().all(|c| c.is_ascii_digit())
            && k.is_none_or(|k| !k.is_empty() && k.chars().all(|c| c.is_ascii_digit()))
    };
    let ours = name.starts_with("chitrakar-")
        || [
            "soft", "guide", "fx", "mask", "pattern", "marker", "clip", "band", "effects", "frame",
            // A line kept inside its shape: a layer named "inside2" took
            // that clip's id, and the border went from the file.
            "inside",
        ]
        .iter()
        .any(|p| name.strip_prefix(p).is_some_and(numbered));
    let base = if ours {
        format!("{name}_")
    } else {
        name.to_string()
    };
    // By every copy it is drawn in, not the innermost alone, which a copy of
    // what holds that copy draws again.
    let key = (WITHIN.with(|w| w.borrow().clone()), layer);
    let id = LAYER_IDS.with(|ids| {
        let mut ids = ids.borrow_mut();
        if let Some(id) = ids.given.get(&key) {
            return id.clone();
        }
        let mut id = base.clone();
        let mut n = ids.next.get(&base).copied().unwrap_or(2);
        while ids.taken.contains(&id) {
            id = format!("{base}_{n}");
            n += 1;
        }
        ids.next.insert(base.clone(), n);
        ids.taken.insert(id.clone());
        ids.given.insert(key, id.clone());
        id
    });
    format!(r#" id="{}""#, escape_xml(&id))
}

/// Text as XML can hold it, in content and in a quoted attribute alike.
///
/// The control characters XML 1.0 has no place for are not kept: a
/// vertical tab — what Word puts for a line broken with Shift+Enter in
/// what it copies as plain text — made the whole file one no reader
/// would open. It and a form feed stand as the line break they are; the
/// rest go.
/// A piece of a line with its tabs kept from reordering what is beside
/// them. The page orders a line afresh at each, as a tab says; to a reader
/// of an SVG a tab is a space, and "Room שלום⇥50 euro" had its number and
/// its Hebrew change places. A mark either side, of the way the paragraph
/// reads, ends each stretch there. Only in a line with letters read right
/// to left: nothing else is reordered.
fn tabs_apart<'a>(
    piece: &'a str,
    set: &chitrakar_render::text::SetLine,
) -> std::borrow::Cow<'a, str> {
    if !piece.contains('\t') || !set.text.chars().any(chitrakar_render::text::reads_leftward) {
        return piece.into();
    }
    let mark = if set.rtl { "\u{200F}" } else { "\u{200E}" };
    piece.replace('\t', &format!("{mark}\t{mark}")).into()
}

/// A family's name as CSS reads one in a list: as it is when it is
/// words, and quoted when it holds anything a bare name may not — "Tom
/// & Jerry" unquoted is no name, and the text fell back to sans-serif.
fn css_family(name: &str) -> String {
    // Bare only as words CSS takes as names, each of them: in plain ASCII
    // (an accented name left bare, "Café-Bold", was not read back by the
    // SVG reader), and each word beginning as a name does — "Univers 55
    // Roman" and "My --font" left bare came back in the bundled face.
    // Quoted, every name is a name.
    let word = |w: &str| {
        let mut c = w.chars();
        let first = c.next();
        let second = c.next();
        w.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            && match first {
                Some(f) if f.is_ascii_alphabetic() || f == '_' => true,
                Some('-') => second.is_some_and(|s| s.is_ascii_alphabetic() || s == '_'),
                _ => false,
            }
    };
    // Nor a name CSS keeps for a kind of face: a face named "Serif" left
    // bare is the reader's own serif.
    let generic = [
        "serif",
        "sans-serif",
        "monospace",
        "cursive",
        "fantasy",
        "system-ui",
        "math",
        "emoji",
        "fangsong",
        "ui-serif",
        "ui-sans-serif",
        "ui-monospace",
        "ui-rounded",
        "inherit",
        "initial",
        "unset",
        "revert",
        "default",
    ]
    .contains(&name.to_ascii_lowercase().as_str());
    if !name.is_empty() && !generic && name.split(' ').all(word) {
        name.to_string()
    } else {
        format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

fn escape_xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\u{b}' | '\u{c}' => out.push('\n'),
            '\t' | '\n' | '\r' => out.push(c),
            c if (c as u32) < 0x20 || c == '\u{7f}' || c == '\u{fffe}' || c == '\u{ffff}' => {}
            c => out.push(c),
        }
    }
    out
}

/// Text inside a comment, where two dashes would end it early.
fn in_comment(s: &str) -> String {
    // Until none are left: a run of three became "- --" in one pass.
    let mut s = escape_xml(s);
    while s.contains("--") {
        s = s.replace("--", "- -");
    }
    s
}

#[cfg(test)]
pub(crate) fn base64_for_tests(bytes: &[u8]) -> String {
    base64(bytes)
}

fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = u32::from_be_bytes([0, b[0], b[1], b[2]]);
        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use chitrakar_color::ColorMode;
    use chitrakar_doc::{Command, Node};

    const RED: AuthoredColor = AuthoredColor::Srgb {
        r: 1.0,
        g: 0.0,
        b: 0.0,
        a: 1.0,
    };

    /// A face's name goes bare only when every word of it is a name to
    /// CSS: "Univers 55 Roman" bare came back in the bundled face.
    #[test]
    fn a_family_is_quoted_unless_each_word_is_a_name() {
        assert_eq!(css_family("Liberation Serif"), "Liberation Serif");
        assert_eq!(css_family("Open-Sans_2"), "Open-Sans_2");
        assert_eq!(css_family("Univers 55 Roman"), "\"Univers 55 Roman\"");
        assert_eq!(
            css_family("LiberationSerif-Regular 2"),
            "\"LiberationSerif-Regular 2\""
        );
        assert_eq!(css_family("My --font"), "\"My --font\"");
        assert_eq!(css_family("A  B"), "\"A  B\"");
        assert_eq!(css_family("Café"), "\"Café\"");
        assert_eq!(
            css_family("Serif"),
            "\"Serif\"",
            "not the reader's own serif"
        );
    }

    /// A layer named like an id the writer gives its own definitions is
    /// given another: one named "inside2" took the clip of a line kept
    /// inside its shape, and the border went from the file.
    #[test]
    fn a_layer_named_like_an_inside_clip_does_not_take_its_id() {
        let mut doc = Document::new(100, 100, ColorMode::Rgb);
        let root = doc.root();
        let mut ring = Node::vector(
            "ring",
            VectorShape::Rect {
                width: 60.0,
                height: 60.0,
                radius: 4.0,
            },
        );
        if let NodeKind::Vector { stroke, .. } = &mut ring.kind {
            *stroke = Some(chitrakar_doc::Stroke {
                color: RED,
                width: 10.0,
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
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(ring),
        })
        .unwrap();
        let id = doc.children_of(root).unwrap()[0];
        doc.apply(Command::AddNode {
            parent: root,
            index: 1,
            node: Box::new(Node::group(&format!("inside{}", id.0))),
        })
        .unwrap();
        let svg = export_svg(&doc).unwrap();
        let wanted = format!("id=\"inside{}\"", id.0);
        assert!(svg.matches(&wanted).count() <= 1, "{svg}");
    }

    /// A rect's plain border across its edge is round at its outer
    /// corners on the page whatever its corners say, and in the file: a
    /// mitred one was written square. Inside the edge it stays mitred,
    /// as the page draws it.
    #[test]
    fn a_rects_border_across_its_edge_is_round_cornered_in_the_file() {
        let svg_of = |align: chitrakar_doc::StrokeAlign| {
            let mut doc = Document::new(100, 100, ColorMode::Rgb);
            let root = doc.root();
            let mut rect = Node::vector(
                "box",
                VectorShape::Rect {
                    width: 60.0,
                    height: 60.0,
                    radius: 0.0,
                },
            );
            if let NodeKind::Vector { stroke, .. } = &mut rect.kind {
                *stroke = Some(chitrakar_doc::Stroke {
                    color: RED,
                    width: 30.0,
                    widths: Vec::new(),
                    dash: Vec::new(),
                    dash_offset: 0.0,
                    cap: Default::default(),
                    join: chitrakar_doc::StrokeJoin::Miter,
                    start_marker: Default::default(),
                    end_marker: Default::default(),
                    miter: None,
                    gradient: None,
                    align: Some(align),
                });
            }
            doc.apply(Command::AddNode {
                parent: root,
                index: 0,
                node: Box::new(rect),
            })
            .unwrap();
            export_svg(&doc).unwrap()
        };
        assert!(svg_of(chitrakar_doc::StrokeAlign::Centre).contains(r#"stroke-linejoin="round""#));
        assert!(!svg_of(chitrakar_doc::StrokeAlign::Inside).contains(r#"stroke-linejoin="round""#));
    }

    /// Text holding what XML has no room for — a vertical tab is how
    /// Word copies a line broken with Shift+Enter — still makes a file
    /// that reads, and a name with two dashes in it a comment that does.
    #[test]
    fn what_xml_cannot_hold_is_not_written_into_it() {
        let mut doc = Document::new(100, 60, ColorMode::Rgb);
        let root = doc.root();
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(Node::text(
                "a \"quote\" -- and \u{1}",
                chitrakar_doc::TextSpec::new("one\u{b}two \u{1}\"x\" & <y>", 12.0, RED),
            )),
        })
        .unwrap();
        let svg = export_svg(&doc).unwrap();
        roxmltree::Document::parse(&svg).expect("the file is XML");
        assert!(!svg.contains('\u{b}') && !svg.contains('\u{1}'));
    }

    /// The faces text is set in travel inside the file, cut to the
    /// glyphs used, under the name the text asks for — so the page reads
    /// the same on a machine that has never seen them.
    #[test]
    fn the_faces_text_is_set_in_go_with_it() {
        let mut doc = Document::new(100, 60, ColorMode::Rgb);
        let root = doc.root();
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(Node::text(
                "t",
                chitrakar_doc::TextSpec::new("Hello", 12.0, RED),
            )),
        })
        .unwrap();
        let svg = export_svg(&doc).unwrap();
        roxmltree::Document::parse(&svg).expect("the file is XML");
        let at = svg.find("@font-face").expect("a face is carried");
        assert!(svg[at..].contains(r#"font-family:&quot;DejaVu Sans&quot;"#));
        let data = svg[at..].split("base64,").nth(1).unwrap();
        let data = &data[..data.find(')').unwrap()];
        assert!(
            data.len() < 200_000,
            "cut down to what is used: {} characters",
            data.len()
        );
        let plain = export_svg(&Document::new(100, 60, ColorMode::Rgb)).unwrap();
        assert!(!plain.contains("@font-face"), "and none without text");
    }

    /// See-through text is see-through in the file, as a shape is: it was
    /// written as its colour alone, and a reader drew it solid.
    #[test]
    fn see_through_text_is_see_through_in_the_file() {
        let mut doc = Document::new(100, 60, ColorMode::Rgb);
        let root = doc.root();
        let faint = AuthoredColor::Srgb {
            r: 0.8,
            g: 0.1,
            b: 0.1,
            a: 0.4,
        };
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(Node::text(
                "t",
                chitrakar_doc::TextSpec::new("Hello", 12.0, faint),
            )),
        })
        .unwrap();
        let svg = export_svg(&doc).unwrap();
        let text = &svg[svg.find("<text").expect("a text element")..];
        let head = &text[..text.find('>').unwrap()];
        assert!(head.contains(r#"fill-opacity="0.4""#), "{head}");
    }

    /// A solid word in see-through text is solid in the file: the
    /// block's `fill-opacity` is inherited by its runs, and one that said
    /// nothing came out at the block's see-through.
    #[test]
    fn a_solid_run_in_see_through_text_stays_solid() {
        let mut doc = Document::new(100, 60, ColorMode::Rgb);
        let root = doc.root();
        let faint = AuthoredColor::Srgb {
            r: 0.1,
            g: 0.1,
            b: 0.8,
            a: 0.3,
        };
        let mut spec = chitrakar_doc::TextSpec::new("faint SOLID", 12.0, faint);
        spec.runs = vec![chitrakar_doc::StyleRun {
            start: 6,
            end: 11,
            fill: Some(RED),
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
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(Node::text("t", spec)),
        })
        .unwrap();
        let svg = export_svg(&doc).unwrap();
        let red = svg.find(r##"fill="#ff0000""##).expect("the red run");
        let tag = &svg[red..red + svg[red..].find('>').unwrap()];
        assert!(tag.contains(r#"fill-opacity="1""#), "{tag}");
    }

    /// A face whose name holds a quote or a backslash comes back in itself
    /// from our own SVG: the rule's name was read unescaped while the
    /// text's attribute was read as written, and the two did not meet.
    #[test]
    fn a_faces_name_with_quotes_comes_back_in_itself() {
        const SERIF: &[u8] = include_bytes!("../../../app/public/fonts/DejaVuSerif.ttf");
        let first = |font: &str| {
            let mut doc = Document::new(300, 80, ColorMode::Rgb);
            let root = doc.root();
            let mut spec = chitrakar_doc::TextSpec::new("Hi", 40.0, RED);
            spec.font = font.into();
            doc.apply(Command::AddNode {
                parent: root,
                index: 0,
                node: Box::new(Node::text("t", spec)),
            })
            .unwrap();
            let svg = export_svg(&doc).unwrap();
            let got = crate::svg_import::import_svg(svg.as_bytes()).unwrap();
            format!("{:?}", got.shapes.first().map(|n| &n.kind))
        };
        chitrakar_render::text::register_font("Serif Plain Quote", SERIF.to_vec()).unwrap();
        let plain = first("Serif Plain Quote");
        for name in [r#"Say "Hi""#, r"Back\slash"] {
            chitrakar_render::text::register_font(name, SERIF.to_vec()).unwrap();
            assert_eq!(first(name), plain, "{name} came back in another face");
        }
    }

    /// A face whose name holds a line break is named with a space in its
    /// rule, as a reader reads the name where the text asks for it: kept,
    /// the break ended the rule's string, and every face after it was lost.
    #[test]
    fn a_line_break_in_a_faces_name_keeps_the_rules_whole() {
        const SERIF: &[u8] = include_bytes!("../../../app/public/fonts/DejaVuSerif.ttf");
        chitrakar_render::text::register_font("Brand\nNew", SERIF.to_vec()).unwrap();
        let mut doc = Document::new(100, 60, ColorMode::Rgb);
        let root = doc.root();
        let mut spec = chitrakar_doc::TextSpec::new("Hello", 12.0, RED);
        spec.font = "Brand\nNew".into();
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(Node::text("t", spec)),
        })
        .unwrap();
        let svg = export_svg(&doc).unwrap();
        let at = svg.find("@font-face").expect("a face is carried");
        let rule = &svg[at..at + svg[at..].find('}').unwrap()];
        assert!(!rule.contains('\n'), "{rule:.60}");
        assert!(rule.contains("Brand New"), "{rule:.60}");
    }

    /// An italic with no Arabic is not handed over for Arabic words, which
    /// no reader has from another face as they are joined: the family's own
    /// face is, for it to lean. For a sign on its own the italic stays.
    #[test]
    fn a_cut_without_letters_that_join_is_not_carried() {
        const OBLIQUE: &[u8] =
            include_bytes!("../../../app/public/fonts/DejaVuSansMono-Oblique.ttf");
        const FACE: &[u8] = include_bytes!("../../render/assets/DejaVuSans.ttf");
        chitrakar_render::text::register_font("Joins", FACE.to_vec()).unwrap();
        chitrakar_render::text::register_font("Joins Italic", OBLIQUE.to_vec()).unwrap();
        let rules = |words: &str| {
            let mut doc = Document::new(300, 60, ColorMode::Rgb);
            let root = doc.root();
            let mut spec = chitrakar_doc::TextSpec::new(words, 24.0, RED);
            spec.font = "Joins".into();
            spec.italic = true;
            doc.apply(Command::AddNode {
                parent: root,
                index: 0,
                node: Box::new(Node::text("t", spec)),
            })
            .unwrap();
            let svg = export_svg(&doc).unwrap();
            let rules = svg.matches("@font-face").count();
            (rules, svg.contains("font-style:italic;src"))
        };
        assert_eq!(rules("ok go"), (1, true));
        assert_eq!(rules("ok \u{633}\u{644}\u{627}\u{645} go"), (1, false));
        // (A sign its cut lacks, which stands alone.)
        assert_eq!(rules("ok \u{2654} go"), (2, true));
    }

    /// A run in a face of other proportions says its own em: the same
    /// size is another em in another face, and inheriting the block's,
    /// a run in a taller face came out the wrong size in a reader.
    #[test]
    fn a_run_in_another_face_says_its_own_em() {
        // The bundled face with lines twice as tall: at the same size, its
        // letters are set at half the em.
        let mut b = include_bytes!("../../render/assets/DejaVuSans.ttf").to_vec();
        let be16 = |b: &[u8], at: usize| u16::from_be_bytes([b[at], b[at + 1]]) as usize;
        let be32 = |b: &[u8], at: usize| {
            u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]) as usize
        };
        let table = |b: &[u8], tag: &[u8]| {
            (0..be16(b, 4))
                .map(|i| 12 + i * 16)
                .find(|at| &b[*at..*at + 4] == tag)
                .map(|at| be32(b, at + 8))
                .unwrap()
        };
        let (hhea, os2) = (table(&b, b"hhea"), table(&b, b"OS/2"));
        for at in [hhea + 4, os2 + 68, os2 + 74] {
            let v = i16::from_be_bytes([b[at], b[at + 1]]) as i32 * 3;
            b[at..at + 2].copy_from_slice(&(v.min(i16::MAX as i32) as i16).to_be_bytes());
        }
        chitrakar_render::text::register_font("Svg Run Tall", b).unwrap();
        let mut spec = chitrakar_doc::TextSpec::new("short TALL", 20.0, RED);
        spec.runs = vec![chitrakar_doc::StyleRun {
            start: 6,
            end: 10,
            fill: None,
            bold: None,
            italic: None,
            underline: None,
            strike: None,
            font: Some("Svg Run Tall".into()),
            size: None,
            baseline: None,
            list: None,
            letter_spacing: None,
            align: None,
        }];
        let block = chitrakar_render::text::em_of(&spec.styling_under(None));
        let run = chitrakar_render::text::em_of(&spec.styling_under(Some(&spec.runs[0])));
        assert!(
            (block - run).abs() > 1.0,
            "the faces differ: {block} and {run}"
        );
        let mut doc = Document::new(200, 60, ColorMode::Rgb);
        let root = doc.root();
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(Node::text("t", spec)),
        })
        .unwrap();
        let svg = export_svg(&doc).unwrap();
        assert!(
            svg.contains(&format!(r#"font-size="{run:.2}""#)),
            "the run says its em, {run:.2}: {svg}"
        );
    }

    /// A picture with its corners moved goes out as the pixels it covers
    /// through them, the size of its quad and placed where the quad is:
    /// an SVG `<image>` has only an affine transform, which would have
    /// put it back in its rectangle.
    #[test]
    fn a_picture_in_perspective_goes_as_what_it_covers() {
        let mut doc = Document::new(60, 40, ColorMode::Rgb);
        let rid = doc.add_resource(20, 20, [255u8, 0, 0, 255].repeat(400));
        let root = doc.root();
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(Node::raster(
                "sign",
                chitrakar_doc::RasterRef {
                    resource_id: rid,
                    width: 20,
                    height: 20,
                    corners: Some([[0.0, 0.0], [40.0, 0.0], [30.0, 20.0], [10.0, 20.0]]),
                    develop: None,
                },
            )),
        })
        .unwrap();
        let svg = export_svg(&doc).unwrap();
        assert!(
            svg.contains(r#"<image width="40" height="20" transform="translate(0 0)""#),
            "{svg}"
        );
        assert!(!svg.contains(r#"width="20" height="20""#), "{svg}");
    }

    fn filled(doc: &mut Document, name: &str, w: f32, h: f32) -> NodeId {
        let root = doc.root();
        let index = doc.children_of(root).unwrap().len();
        let mut rect = Node::vector(
            name,
            VectorShape::Rect {
                width: w,
                height: h,
                radius: 0.0,
            },
        );
        if let NodeKind::Vector { fill, .. } = &mut rect.kind {
            *fill = Some(RED);
        }
        doc.apply(Command::AddNode {
            parent: root,
            index,
            node: Box::new(rect),
        })
        .unwrap();
        doc.children_of(root).unwrap()[index]
    }

    /// A bevel goes to SVG as the light it is: the silhouette blurred into
    /// heights, `feDiffuseLighting` under a distant light, and the lit
    /// value split into the highlight and the shadow by a matrix each. A
    /// reader draws what the engine draws, inside the shape, to within
    /// the eight bits a reader's lighting reads its heights at — lit from
    /// any side, and on a layer in a space scaled by two and turned.
    #[test]
    fn a_bevel_goes_to_svg_as_light() {
        let white = AuthoredColor::Srgb {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a: 1.0,
        };
        let black = AuthoredColor::Srgb {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        };
        // The fourth in a group turned a quarter and scaled by one and a
        // half, which turns the light and widens the bevel with it.
        let turned = Transform {
            a: 0.0,
            b: 1.5,
            c: -1.5,
            d: 0.0,
            e: 100.0,
            f: 5.0,
        };
        for (angle, altitude, size, depth, space) in [
            (120.0f32, 30.0, 6.0, 1.0, None),
            (-30.0, 50.0, 10.0, 2.0, None),
            (200.0, 20.0, 3.0, 0.5, None),
            (60.0, 35.0, 4.0, 1.0, Some(turned)),
        ] {
            let mut doc = Document::new(120, 100, ColorMode::Rgb);
            let (w, h) = if space.is_some() {
                (40.0, 36.0)
            } else {
                (70.0, 60.0)
            };
            let id = filled(&mut doc, "r", w, h);
            if let Some(space) = space {
                let root = doc.root();
                let group = doc.peek_next_id();
                doc.apply(Command::AddNode {
                    parent: root,
                    index: 1,
                    node: Box::new(Node::group("turned")),
                })
                .unwrap();
                doc.apply(Command::MoveNode {
                    id,
                    parent: group,
                    index: 0,
                })
                .unwrap();
                doc.apply(Command::SetTransform {
                    id: group,
                    transform: space,
                })
                .unwrap();
            } else {
                doc.apply(Command::SetTransform {
                    id,
                    transform: Transform::translation(25.0, 20.0),
                })
                .unwrap();
            }
            doc.apply(Command::SetEffects {
                id,
                effects: vec![chitrakar_doc::Effect::Bevel {
                    size,
                    depth,
                    lx: angle.to_radians().cos(),
                    ly: -angle.to_radians().sin(),
                    altitude,
                    highlight: white.clone(),
                    shadow: black.clone(),
                    opacity: 0.8,
                }],
            })
            .unwrap();
            let svg = export_svg(&doc).unwrap();
            assert!(svg.contains("<feDiffuseLighting"), "{svg}");
            let tree = usvg::Tree::from_data(svg.as_bytes(), &usvg::Options::default()).unwrap();
            let mut drawn = resvg::tiny_skia::Pixmap::new(120, 100).unwrap();
            resvg::render(
                &tree,
                resvg::tiny_skia::Transform::identity(),
                &mut drawn.as_mut(),
            );
            let ours = chitrakar_render::render(&doc).unwrap();
            // Inside the shape, past the edge the two rasterizers each
            // antialias their own way. And in light, not in eight-bit
            // sRGB: where the highlight gives way to the shadow both are
            // a fraction of a percent, which the curve near black turns
            // into twenty steps for a reader's rounding of the lit value
            // alone. The worst pixel is where that line falls a pixel
            // apart; the mean is what a light from the wrong side, or
            // heights at the wrong scale, would move.
            let (mut worst, mut at, mut total, mut count) = (0f32, (0, 0), 0f32, 0usize);
            for y in 2..98u32 {
                for x in 2..118u32 {
                    let inside =
                        (y - 2..=y + 2).all(|y| (x - 2..=x + 2).all(|x| ours.get(x, y).a > 0.999));
                    if !inside {
                        continue;
                    }
                    let want = ours.get(x, y);
                    let i = ((y * 120 + x) * 4) as usize;
                    let got = &drawn.data()[i..i + 3];
                    let off = [want.r, want.g, want.b]
                        .iter()
                        .zip(got)
                        .map(|(w, g)| {
                            (chitrakar_color::srgb_to_linear(*g as f32 / 255.0) - w).abs()
                        })
                        .fold(0.0, f32::max);
                    if off > worst {
                        (worst, at) = (off, (x, y));
                    }
                    total += off;
                    count += 1;
                }
            }
            let mean = total / count.max(1) as f32;
            eprintln!("WORST {angle} {worst} {at:?} mean {mean} of {count}");
            assert!(count > 1000, "the shape is there to compare");
            assert!(
                worst < 0.12 && mean < 0.01,
                "lit from {angle}: worst {worst} at {at:?}, mean {mean}"
            );
        }
    }

    /// The engine draws a rect's or an ellipse's stroke as a band lying
    /// inside its edge; SVG's own stroke straddles it. So the two are
    /// written apart — the shape with its fill, and the same shape half a
    /// width smaller carrying the stroke — which puts the band back where
    /// the engine had it instead of four units wider all round.
    #[test]
    fn an_inner_stroke_is_written_where_the_engine_draws_it() {
        let mut doc = Document::new(80, 80, ColorMode::Rgb);
        let id = filled(&mut doc, "r", 40.0, 40.0);
        let kind = |stroke: Option<chitrakar_doc::Stroke>| chitrakar_doc::NodeKind::Vector {
            shape: VectorShape::Rect {
                width: 40.0,
                height: 40.0,
                radius: 0.0,
            },
            fill: Some(RED),
            stroke,
            gradient: None,
        };
        // With no stroke it stays one element, as it always was.
        doc.apply(Command::SetKind {
            id,
            kind: Box::new(kind(None)),
        })
        .unwrap();
        let plain = export_svg(&doc).unwrap();
        assert!(
            plain.contains(r#"<rect width="40" height="40""#) && !plain.contains("stroke="),
            "{plain}"
        );

        doc.apply(Command::SetKind {
            id,
            kind: Box::new(kind(Some(chitrakar_doc::Stroke {
                color: RED,
                width: 8.0,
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
            }))),
        })
        .unwrap();
        let svg = export_svg(&doc).unwrap();
        assert!(
            svg.contains(r##"<rect width="40" height="40" fill="#ff0000"/>"##),
            "the fill still covers the whole shape: {svg}"
        );
        assert!(
            svg.contains(r#"<rect x="4" y="4" width="32" height="32""#)
                && svg.contains(r#"stroke-width="8""#),
            "and the band's own middle is half a width in: {svg}"
        );
    }

    /// A border inside as wide as the shape's shorter side covers the
    /// whole shape, as the engine draws it: it is written, not dropped.
    #[test]
    fn an_inside_border_as_wide_as_the_shape_is_written() {
        let mut doc = Document::new(200, 80, ColorMode::Rgb);
        let id = filled(&mut doc, "bar", 40.0, 40.0);
        let kind = |shape: VectorShape| chitrakar_doc::NodeKind::Vector {
            shape,
            fill: None,
            stroke: Some(chitrakar_doc::Stroke {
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
            }),
            gradient: None,
        };
        for shape in [
            VectorShape::Rect {
                width: 100.0,
                height: 20.0,
                radius: 0.0,
            },
            VectorShape::Ellipse { rx: 50.0, ry: 10.0 },
        ] {
            doc.apply(Command::SetKind {
                id,
                kind: Box::new(kind(shape)),
            })
            .unwrap();
            let svg = export_svg(&doc).unwrap();
            assert!(svg.contains(r##"fill="#ff0000"/>"##), "{svg}");
        }
    }

    /// A dash pattern travels as the same lengths SVG names, and a solid
    /// stroke says nothing about dashes at all.
    #[test]
    fn a_dashed_stroke_travels_as_its_pattern() {
        let mut doc = Document::new(80, 80, ColorMode::Rgb);
        let id = filled(&mut doc, "line", 40.0, 40.0);
        let stroked_from = |dash: Vec<f32>, dash_offset: f32| chitrakar_doc::NodeKind::Vector {
            shape: VectorShape::Rect {
                width: 40.0,
                height: 40.0,
                radius: 0.0,
            },
            fill: None,
            stroke: Some(chitrakar_doc::Stroke {
                color: RED,
                width: 2.0,
                widths: Vec::new(),
                dash,
                dash_offset,
                cap: Default::default(),
                join: Default::default(),
                start_marker: Default::default(),
                end_marker: Default::default(),
                miter: None,
                gradient: None,
                align: None,
            }),
            gradient: None,
        };
        let stroked = |dash: Vec<f32>| stroked_from(dash, 0.0);
        doc.apply(Command::SetKind {
            id,
            kind: Box::new(stroked(Vec::new())),
        })
        .unwrap();
        assert!(
            !export_svg(&doc).unwrap().contains("dasharray"),
            "a solid stroke says nothing about dashes"
        );
        doc.apply(Command::SetKind {
            id,
            kind: Box::new(stroked(vec![6.0, 3.0])),
        })
        .unwrap();
        assert!(
            export_svg(&doc)
                .unwrap()
                .contains(r#"stroke-dasharray="6 3""#),
            "and a dashed one carries its pattern"
        );
        assert!(
            !export_svg(&doc).unwrap().contains("dashoffset"),
            "starting at its beginning, it says nothing of where"
        );
        doc.apply(Command::SetKind {
            id,
            kind: Box::new(stroked_from(vec![6.0, 3.0], 2.5)),
        })
        .unwrap();
        assert!(
            export_svg(&doc)
                .unwrap()
                .contains(r#"stroke-dashoffset="2.5""#),
            "and where it starts in it, when that is somewhere else"
        );
    }

    /// An outline outside a solid shape of its own colour is one with it in
    /// a reader: written up to one another, each blended its edge away, and
    /// a pale line ran all the way round between them.
    #[test]
    fn an_outline_outside_leaves_no_seam() {
        let handles = vec![[-12.0, 0.0, 12.0, 0.0]; 3];
        let points = vec![[30.0, 0.0], [60.0, 52.0], [0.0, 52.0]];
        for (shape, widths) in [
            (VectorShape::Ellipse { rx: 25.3, ry: 25.3 }, vec![]),
            (
                VectorShape::Rect {
                    width: 50.4,
                    height: 40.6,
                    radius: 9.0,
                },
                vec![],
            ),
            (
                VectorShape::Path {
                    points: points.clone(),
                    closed: true,
                    smooth: false,
                    handles: handles.clone(),
                    subpaths: vec![],
                },
                vec![],
            ),
            (
                VectorShape::Path {
                    points,
                    closed: true,
                    smooth: false,
                    handles,
                    subpaths: vec![],
                },
                vec![1.0, 0.5, 1.0],
            ),
        ] {
            let mut doc = Document::new(120, 100, ColorMode::Rgb);
            let id = filled(&mut doc, "solid", 20.0, 18.0);
            doc.apply(Command::SetKind {
                id,
                kind: Box::new(chitrakar_doc::NodeKind::Vector {
                    shape: shape.clone(),
                    fill: Some(RED),
                    stroke: Some(chitrakar_doc::Stroke {
                        color: RED,
                        width: 10.0,
                        widths,
                        dash: vec![],
                        dash_offset: 0.0,
                        cap: Default::default(),
                        join: Default::default(),
                        start_marker: Default::default(),
                        end_marker: Default::default(),
                        miter: None,
                        gradient: None,
                        align: Some(chitrakar_doc::StrokeAlign::Outside),
                    }),
                    gradient: None,
                }),
            })
            .unwrap();
            doc.apply(Command::SetTransform {
                id,
                transform: Transform::translation(25.3, 22.7),
            })
            .unwrap();
            let theirs = resvg_alpha(&doc);
            let ours = chitrakar_render::render(&doc).unwrap();
            let (mut on, mut seam) = (0, 0);
            for (i, p) in ours.pixels.iter().enumerate() {
                // Two pixels and more inside the outline's outer edge.
                let deep = (-2i64..=2).all(|dy| {
                    (-2i64..=2).all(|dx| {
                        let at = i as i64 + dy * 120 + dx;
                        ours.pixels.get(at as usize).is_some_and(|q| q.a >= 1.0)
                    })
                });
                if p.a >= 1.0 && deep {
                    on += 1;
                    seam += usize::from(theirs[i] < 0.98);
                }
            }
            assert!(on > 1500 && seam == 0, "{shape:?}: {seam} pale of {on}");
        }
    }

    /// A dashed rounded rect's dashes land where a reader lands them,
    /// whichever side of the edge the band lies. A dash pattern starts
    /// where its ring starts, and SVG's rect starts at the top edge's left
    /// end, where the first corner's arc comes out; the engine's rounded
    /// ring started a quarter arc before that, where the arc goes in, so
    /// every dash on every rounded rect in an exported file was that far
    /// out of step with the reader's — a dash where the reader has a gap
    /// along the top edge and round from there (page 825 of the audit
    /// below). The engine's ring starts where the reader's does now.
    #[test]
    fn a_dashed_rounded_rect_dashes_where_a_reader_does() {
        for align in [
            None,
            Some(chitrakar_doc::StrokeAlign::Inside),
            Some(chitrakar_doc::StrokeAlign::Centre),
            Some(chitrakar_doc::StrokeAlign::Outside),
        ] {
            let mut doc = Document::new(64, 48, ColorMode::Rgb);
            let id = filled(&mut doc, "ring", 20.0, 18.0);
            doc.apply(Command::SetKind {
                id,
                kind: Box::new(chitrakar_doc::NodeKind::Vector {
                    shape: VectorShape::Rect {
                        width: 20.0,
                        height: 18.0,
                        radius: 5.0,
                    },
                    fill: None,
                    stroke: Some(chitrakar_doc::Stroke {
                        color: RED,
                        width: 3.0,
                        widths: Vec::new(),
                        dash: vec![3.8, 4.0],
                        dash_offset: 2.3,
                        cap: chitrakar_doc::StrokeCap::Round,
                        join: chitrakar_doc::StrokeJoin::Round,
                        start_marker: Default::default(),
                        end_marker: Default::default(),
                        miter: None,
                        gradient: None,
                        align,
                    }),
                    gradient: None,
                }),
            })
            .unwrap();
            doc.apply(Command::SetTransform {
                id,
                transform: Transform::translation(18.3, 13.2),
            })
            .unwrap();
            let theirs = resvg_alpha(&doc);
            let ours = chitrakar_render::render(&doc).unwrap();
            let off = ours
                .pixels
                .iter()
                .zip(&theirs)
                .filter(|(p, t)| (p.a - *t).abs() > 0.5)
                .count();
            let on = ours.pixels.iter().filter(|p| p.a > 0.5).count();
            assert!(on > 40, "{align:?}: enough of the band is on ({on})");
            // Twenty-odd dash ends are all edge, and a round cap's
            // half-covered pixels fall either side of half in two
            // rasterizers: a handful is an edge, forty-four was the top
            // edge and the caps.
            assert!(
                off <= 6,
                "{align:?}: {off} pixels a reader covers otherwise — the dashes are out \
                 of step with the reader's, which starts its rect at the top edge"
            );
        }
    }

    /// How a line ends and turns travels too — and only when there is
    /// something to say: SVG already takes flat ends and mitred corners
    /// as read, and a rect's or an ellipse's band has no ends at all.
    /// What a line carries at its ends is drawn by a reader as the engine
    /// draws it: an arrow, a bar across the line its own width thick, and
    /// a dot, each on a line thick enough that a marker is many pixels
    /// and not an edge. Nothing drew a marker and looked at it, so a bar
    /// written a fifth of its width passed every test there was — and a
    /// reader drew half of every bar and every dot, the half on the
    /// line's side of its end, since SVG clips a marker to its box and
    /// the box stopped at the end (`overflow="visible"` now).
    #[test]
    fn a_lines_end_markers_are_what_a_reader_draws() {
        for marker in [
            chitrakar_doc::Marker::Arrow,
            chitrakar_doc::Marker::Bar,
            chitrakar_doc::Marker::Dot,
        ] {
            let mut doc = Document::new(60, 40, ColorMode::Rgb);
            let id = filled(&mut doc, "line", 30.0, 30.0);
            doc.apply(Command::SetKind {
                id,
                kind: Box::new(chitrakar_doc::NodeKind::Vector {
                    shape: VectorShape::Path {
                        points: vec![[0.0, 0.0], [30.0, 0.0]],
                        closed: false,
                        smooth: false,
                        handles: Vec::new(),
                        subpaths: Vec::new(),
                    },
                    fill: None,
                    stroke: Some(chitrakar_doc::Stroke {
                        color: RED,
                        width: 4.0,
                        widths: Vec::new(),
                        dash: Vec::new(),
                        dash_offset: 0.0,
                        cap: Default::default(),
                        join: Default::default(),
                        start_marker: marker,
                        end_marker: marker,
                        miter: None,
                        gradient: None,
                        align: None,
                    }),
                    gradient: None,
                }),
            })
            .unwrap();
            doc.apply(Command::SetTransform {
                id,
                transform: chitrakar_doc::Transform::translation(15.0, 20.0),
            })
            .unwrap();
            let ours = chitrakar_render::render(&doc).unwrap();
            let theirs = resvg_pixels(&doc);
            let mut apart = 0;
            for (i, p) in ours.pixels.iter().enumerate() {
                if (p.a - theirs[i * 4 + 3] as f32 / 255.0).abs() > 0.5 {
                    apart += 1;
                }
            }
            let covered = ours.pixels.iter().filter(|p| p.a > 0.5).count();
            assert!(covered > 150, "{marker:?}: there is a line ({covered})");
            assert!(
                apart <= 2,
                "{marker:?}: {apart} pixels a reader covers otherwise"
            );
        }
    }

    /// A rounded rectangle whose corners are tighter than half its inside
    /// border: the band, moved in half its width, is cut to the shape, or
    /// its square corners stood past the round ones.
    #[test]
    fn an_inside_border_round_a_tight_corner_stays_inside() {
        let mut doc = Document::new(80, 80, ColorMode::Rgb);
        let id = filled(&mut doc, "card", 60.0, 40.0);
        let card = |radius: f32| chitrakar_doc::NodeKind::Vector {
            shape: VectorShape::Rect {
                width: 60.0,
                height: 40.0,
                radius,
            },
            fill: Some(RED),
            stroke: Some(chitrakar_doc::Stroke {
                color: RED,
                width: 6.0,
                widths: Vec::new(),
                dash: Vec::new(),
                dash_offset: 0.0,
                cap: chitrakar_doc::StrokeCap::Butt,
                join: chitrakar_doc::StrokeJoin::Miter,
                start_marker: Default::default(),
                end_marker: Default::default(),
                miter: None,
                gradient: None,
                align: None,
            }),
            gradient: None,
        };
        doc.apply(Command::SetKind {
            id,
            kind: Box::new(card(2.0)),
        })
        .unwrap();
        let svg = export_svg(&doc).unwrap();
        assert!(svg.contains(r#"clip-path="url(#inside"#), "{svg}");
        // Exactly half the band: its moved-in corner is square too.
        doc.apply(Command::SetKind {
            id,
            kind: Box::new(card(3.0)),
        })
        .unwrap();
        let svg = export_svg(&doc).unwrap();
        assert!(
            svg.contains(r#"clip-path="url(#inside"#),
            "at half the band: {svg}"
        );
        doc.apply(Command::SetKind {
            id,
            kind: Box::new(card(10.0)),
        })
        .unwrap();
        let svg = export_svg(&doc).unwrap();
        assert!(
            !svg.contains("#inside"),
            "a wide corner needs no cut: {svg}"
        );
    }

    #[test]
    fn how_a_line_ends_and_turns_travels() {
        let mut doc = Document::new(80, 80, ColorMode::Rgb);
        let id = filled(&mut doc, "line", 40.0, 40.0);
        let line = |cap, join| chitrakar_doc::NodeKind::Vector {
            shape: VectorShape::Path {
                points: vec![[0.0, 0.0], [40.0, 0.0], [40.0, 40.0]],
                closed: false,
                smooth: false,
                handles: Vec::new(),
                subpaths: Vec::new(),
            },
            fill: None,
            stroke: Some(chitrakar_doc::Stroke {
                color: RED,
                width: 4.0,
                widths: Vec::new(),
                dash: Vec::new(),
                dash_offset: 0.0,
                cap,
                join,
                start_marker: Default::default(),
                end_marker: Default::default(),
                miter: None,
                gradient: None,
                align: None,
            }),
            gradient: None,
        };
        let exported = |doc: &mut Document, cap, join| {
            doc.apply(Command::SetKind {
                id,
                kind: Box::new(line(cap, join)),
            })
            .unwrap();
            export_svg(doc).unwrap()
        };

        let svg = exported(
            &mut doc,
            chitrakar_doc::StrokeCap::Butt,
            chitrakar_doc::StrokeJoin::Miter,
        );
        assert!(
            !svg.contains("linecap") && !svg.contains("linejoin"),
            "what SVG assumes goes without saying: {svg}"
        );
        // The limit is the exception, and it is said out loud because a
        // silent agreement between two numbers is not an agreement. SVG
        // defaults `stroke-miterlimit` to 4 and so does the engine, so
        // for as long as both stay 4 the export is right either way —
        // which is exactly why nothing would notice one of them moving.
        // No picture comparison can stand in for this: the export
        // witnesses read layer interiors, and a corner is all edge.
        assert!(
            svg.contains(&format!(
                r#"stroke-miterlimit="{}""#,
                chitrakar_doc::MITER_LIMIT
            )),
            "a mitred join carries the engine's own limit: {svg}"
        );

        let svg = exported(
            &mut doc,
            chitrakar_doc::StrokeCap::Round,
            chitrakar_doc::StrokeJoin::Round,
        );
        assert!(
            svg.contains(r#"stroke-linecap="round""#) && svg.contains(r#"stroke-linejoin="round""#),
            "the rest is said out loud: {svg}"
        );

        let svg = exported(
            &mut doc,
            chitrakar_doc::StrokeCap::Square,
            chitrakar_doc::StrokeJoin::Bevel,
        );
        assert!(
            svg.contains(r#"stroke-linecap="square""#)
                && svg.contains(r#"stroke-linejoin="bevel""#),
            "and so is this: {svg}"
        );

        // A rect's stroke is a band lying inside a closed outline: it has
        // no ends, and its corners are the rect's own.
        doc.apply(Command::SetKind {
            id,
            kind: Box::new(chitrakar_doc::NodeKind::Vector {
                shape: VectorShape::Rect {
                    width: 40.0,
                    height: 40.0,
                    radius: 0.0,
                },
                fill: None,
                stroke: Some(chitrakar_doc::Stroke {
                    color: RED,
                    width: 4.0,
                    widths: Vec::new(),
                    dash: Vec::new(),
                    dash_offset: 0.0,
                    cap: chitrakar_doc::StrokeCap::Round,
                    join: chitrakar_doc::StrokeJoin::Round,
                    start_marker: Default::default(),
                    end_marker: Default::default(),
                    miter: None,
                    gradient: None,
                    align: None,
                }),
                gradient: None,
            }),
        })
        .unwrap();
        let svg = export_svg(&doc).unwrap();
        assert!(
            !svg.contains("linecap") && !svg.contains("linejoin"),
            "a band inside an outline says nothing about either: {svg}"
        );
    }

    /// A blend travels under the name the spec gives it, which is what
    /// CSS calls it too — so what a browser shows is what the engine drew.
    #[test]
    fn blends_travel_under_their_own_names() {
        let mut doc = Document::new(60, 60, ColorMode::Rgb);
        let id = filled(&mut doc, "over", 20.0, 20.0);
        for (mode, css) in [
            (BlendMode::Overlay, "overlay"),
            (BlendMode::ColorDodge, "color-dodge"),
            (BlendMode::SoftLight, "soft-light"),
            (BlendMode::Luminosity, "luminosity"),
        ] {
            doc.apply(Command::SetBlendMode { id, blend: mode })
                .unwrap();
            let svg = export_svg(&doc).unwrap();
            assert!(
                svg.contains(&format!("mix-blend-mode:{css}")),
                "{mode:?} travels as {css}: {svg}"
            );
        }
        doc.apply(Command::SetBlendMode {
            id,
            blend: BlendMode::Normal,
        })
        .unwrap();
        assert!(
            !export_svg(&doc).unwrap().contains("mix-blend-mode"),
            "and the plain one says nothing"
        );
    }

    /// A copy travels as the original's markup again, inside the copy's
    /// own place, with the original's own placement undone.
    #[test]
    fn a_copy_travels_as_the_original_drawn_again() {
        let mut doc = Document::new(200, 200, ColorMode::Rgb);
        let master = filled(&mut doc, "master", 40.0, 30.0);
        doc.apply(Command::SetTransform {
            id: master,
            transform: Transform::translation(10.0, 10.0),
        })
        .unwrap();
        let root = doc.root();
        doc.apply(Command::AddNode {
            parent: root,
            index: 1,
            node: Box::new(Node::instance("copy", master)),
        })
        .unwrap();
        let copy = doc.children_of(root).unwrap()[1];
        doc.apply(Command::SetTransform {
            id: copy,
            transform: Transform::translation(100.0, 60.0),
        })
        .unwrap();
        let svg = export_svg(&doc).unwrap();
        // Two rects of the same size: the original and the copy of it.
        assert_eq!(
            svg.matches(r#"<rect width="40" height="30""#).count(),
            2,
            "the copy is the original drawn again: {svg}"
        );
        assert!(
            svg.contains("matrix(1 0 0 1 -10 -10)"),
            "with the original's own placement undone: {svg}"
        );
    }

    /// A brush stroke pressed down where it lands has its whole round end in
    /// the file, and a copy inside a copied group is given ids of its own.
    #[test]
    fn a_wide_end_is_round_and_a_copy_of_a_copy_has_its_own_ids() {
        let mut doc = Document::new(200, 100, ColorMode::Rgb);
        let root = doc.root();
        let mut node = Node::paint("paint");
        node.kind = NodeKind::Paint {
            strokes: vec![chitrakar_doc::PaintStroke {
                points: vec![[60.0, 50.0], [80.0, 50.0], [150.0, 50.0]],
                radii: vec![36.0, 6.0, 4.0],
                color: RED,
                softness: 0.0,
                opacity: 1.0,
                erase: false,
                source: [0.0, 0.0],
                heal: false,
                clip: None,
            }],
        };
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(node),
        })
        .unwrap();
        let ours = chitrakar_render::render(&doc).unwrap();
        let theirs = resvg_pixels(&doc);
        for (x, y) in [(72, 74), (72, 26), (80, 70), (60, 20), (84, 66)] {
            let red = ours.get(x, y).to_srgb8()[0];
            let there = theirs[((y * 200 + x) * 4) as usize];
            assert!(red.abs_diff(there) < 30, "({x}, {y}): {red} and {there}");
        }

        let mut doc = Document::new(400, 200, ColorMode::Rgb);
        let root = doc.root();
        let icon = filled(&mut doc, "Icon", 20.0, 20.0);
        let mut add = |parent, index, node: Node| {
            doc.apply(Command::AddNode {
                parent,
                index,
                node: Box::new(node),
            })
            .unwrap();
            doc.children_of(parent).unwrap()[index]
        };
        let card = add(root, 1, Node::group("Card"));
        add(card, 0, Node::instance("Icon in it", icon));
        add(root, 2, Node::instance("Card again", card));
        let svg = export_svg(&doc).unwrap();
        let mut ids: Vec<&str> = svg
            .split(" id=\"")
            .skip(1)
            .map(|s| s.split('"').next().unwrap())
            .collect();
        let all = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), all, "{svg}");
    }

    /// A turned clone layer lifts in an SVG what it lifts on the page.
    ///
    /// The picture of what a clone lays was made in the layer's own space,
    /// and each stroke lifts a fixed distance away rounded to a pixel — of
    /// that space, a grid the page does not share once the layer is turned
    /// or scaled — so over anything with detail it lifted the neighbours
    /// the page does not, and a reader resampled the picture on top of
    /// that. A turned clone's picture is made on the page's grid now and
    /// placed with the layer's placement undone (`clone_pixels_placed`).
    /// Over stripes a pixel and a half wide, every pixel the clone lays is
    /// compared, edges and all, colour for colour.
    #[test]
    fn a_turned_clone_lifts_in_svg_what_it_lifts_on_the_page() {
        let mut doc = Document::new(48, 36, ColorMode::Rgb);
        let root = doc.root();
        let put = |doc: &mut Document, mut node: Node, at: Transform| {
            node.transform = at;
            let index = doc.children_of(root).unwrap().len();
            doc.apply(Command::AddNode {
                parent: root,
                index,
                node: Box::new(node),
            })
            .unwrap();
            doc.children_of(root).unwrap()[index]
        };
        let ink = |r: f32, g: f32, b: f32| chitrakar_color::AuthoredColor::Srgb { r, g, b, a: 1.0 };
        for k in 0..32 {
            let mut stripe = Node::vector(
                "stripe",
                VectorShape::Rect {
                    width: 1.5,
                    height: 36.0,
                    radius: 0.0,
                },
            );
            if let NodeKind::Vector { fill, .. } = &mut stripe.kind {
                *fill = Some(if k % 2 == 0 {
                    ink(0.9, 0.2, 0.1)
                } else {
                    ink(0.1, 0.3, 0.9)
                });
            }
            put(
                &mut doc,
                stripe,
                Transform::translation(k as f32 * 1.5, 0.0),
            );
        }
        let mut clone = Node::clone_layer("lift");
        if let NodeKind::Clone { strokes } = &mut clone.kind {
            strokes.push(chitrakar_doc::PaintStroke {
                points: vec![[6.0, 6.0], [16.0, 9.0]],
                radii: vec![4.0],
                color: RED,
                softness: 0.0,
                opacity: 1.0,
                erase: false,
                source: [3.3, 5.1],
                heal: false,
                clip: None,
            });
        }
        let (c, sn) = (0.4f32.cos(), 0.4f32.sin());
        put(
            &mut doc,
            clone,
            Transform::translation(14.3, 6.2).compose(Transform {
                a: 1.25 * c,
                b: 1.25 * sn,
                c: -1.25 * sn,
                d: 1.25 * c,
                e: 0.0,
                f: 0.0,
            }),
        );
        let theirs = resvg_pixels(&doc);
        let ours = chitrakar_render::render(&doc).unwrap();
        let mut bare = doc.clone();
        let lift = *doc.children_of(root).unwrap().last().unwrap();
        bare.apply(Command::SetVisible {
            id: lift,
            visible: false,
        })
        .unwrap();
        let under = chitrakar_render::render(&bare).unwrap();
        let w = doc.meta.width as usize;
        let (h, laid_at) = (doc.meta.height as usize, |x: usize, y: usize| {
            let (o, u) = (
                ours.get(x as u32, y as u32).to_srgb8(),
                under.get(x as u32, y as u32).to_srgb8(),
            );
            (0..3).any(|q| o[q] != u[q])
        });
        // Only where the stroke lays a pixel whole — every neighbour laid
        // too. Where its edge half covers a pixel the reader composites in
        // the encoding a screen shows and the engine in linear light, which
        // between a red and a blue is a colour apart and nothing to do with
        // what was lifted.
        let (mut laid, mut off) = (0, 0);
        for y in 1..h - 1 {
            for x in 1..w - 1 {
                if !(-1..=1).all(|j: i32| {
                    (-1..=1).all(|i: i32| laid_at((x as i32 + i) as usize, (y as i32 + j) as usize))
                }) {
                    continue;
                }
                laid += 1;
                let o = ours.get(x as u32, y as u32).to_srgb8();
                let k = (y * w + x) * 4;
                if (0..3).any(|q| o[q].abs_diff(theirs[k + q]) > 40) {
                    off += 1;
                }
            }
        }
        assert!(laid > 60, "the clone lays something whole ({laid})");
        assert!(
            off <= 2,
            "{off} of the {laid} pixels the clone lays whole come out of an SVG another colour"
        );
    }

    /// A turned frame's ground meets its edge as the page draws it.
    ///
    /// The ground was written exactly on the box the frame is cut to, so a
    /// reader antialiased that edge twice, once for the ground and once for
    /// the cut: a pixel half covered came out a quarter covered, along
    /// every edge of a turned frame with a ground (page 1591 of the shifted
    /// blends). The ground reaches past the cut now, and the cut alone is
    /// the edge.
    #[test]
    fn a_turned_frames_ground_meets_its_edge_as_the_page_draws_it() {
        let mut doc = Document::new(60, 50, ColorMode::Rgb);
        let root = doc.root();
        let mut board = Node::artboard(
            "frame",
            30.0,
            22.0,
            Some(chitrakar_color::AuthoredColor::Srgb {
                r: 0.95,
                g: 0.9,
                b: 0.1,
                a: 1.0,
            }),
        );
        let (c, sn) = (0.3f32.cos(), 0.3f32.sin());
        board.transform = Transform::translation(16.0, 8.0).compose(Transform {
            a: c,
            b: sn,
            c: -sn,
            d: c,
            e: 0.0,
            f: 0.0,
        });
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(board),
        })
        .unwrap();
        let theirs = resvg_alpha(&doc);
        let ours = chitrakar_render::render(&doc).unwrap();
        let (mut edge, mut worst) = (0, 0.0f32);
        for (p, t) in ours.pixels.iter().zip(&theirs) {
            if p.a > 0.02 && p.a < 0.98 {
                edge += 1;
                worst = worst.max((p.a - t).abs());
            }
        }
        assert!(edge > 60, "the frame has an edge to look at ({edge})");
        assert!(
            worst < 0.15,
            "a reader covers the frame's edge {worst:.3} otherwise — its ground's edge and its cut both antialiased"
        );
    }

    /// A copy of a frame holding a clone lifts where the copy stands.
    ///
    /// A copy is the original's markup written again in the copy's place,
    /// and that markup held the original's picture of what its clone
    /// lifted — a patch of the wrong part of the page wherever the copy is
    /// over something else (page 1591 of the shifted blends). Inside a
    /// copy, a clone's picture is asked of the copy stood up as layers of
    /// its own (`stood_up`).
    #[test]
    fn a_copy_of_a_frame_holding_a_clone_lifts_where_the_copy_stands() {
        let mut doc = Document::new(80, 40, ColorMode::Rgb);
        let root = doc.root();
        let ink = |r: f32, g: f32, b: f32| chitrakar_color::AuthoredColor::Srgb { r, g, b, a: 1.0 };
        // Bands ten wide: red, green, blue, yellow, and again.
        let bands = [
            ink(0.9, 0.1, 0.1),
            ink(0.1, 0.8, 0.2),
            ink(0.1, 0.2, 0.9),
            ink(0.95, 0.9, 0.1),
        ];
        for k in 0..8 {
            let mut band = Node::vector(
                "band",
                VectorShape::Rect {
                    width: 10.0,
                    height: 40.0,
                    radius: 0.0,
                },
            );
            if let NodeKind::Vector { fill, .. } = &mut band.kind {
                *fill = Some(bands[k % 4].clone());
            }
            band.transform = Transform::translation(k as f32 * 10.0, 0.0);
            let index = doc.children_of(root).unwrap().len();
            doc.apply(Command::AddNode {
                parent: root,
                index,
                node: Box::new(band),
            })
            .unwrap();
        }
        // A frame with no ground, holding a clone that lifts from ten to
        // its right: laid at 22 it lifts the yellow at 32.
        let mut board = Node::artboard("frame", 24.0, 24.0, None);
        board.transform = Transform::translation(8.0, 8.0);
        let index = doc.children_of(root).unwrap().len();
        doc.apply(Command::AddNode {
            parent: root,
            index,
            node: Box::new(board),
        })
        .unwrap();
        let frame = doc.children_of(root).unwrap()[index];
        let mut clone = Node::clone_layer("lift");
        if let NodeKind::Clone { strokes } = &mut clone.kind {
            strokes.push(chitrakar_doc::PaintStroke {
                points: vec![[11.0, 12.0], [17.0, 12.0]],
                radii: vec![3.0],
                color: RED,
                softness: 0.0,
                opacity: 1.0,
                erase: false,
                source: [10.0, 0.0],
                heal: false,
                clip: None,
            });
        }
        doc.apply(Command::AddNode {
            parent: frame,
            index: 0,
            node: Box::new(clone),
        })
        .unwrap();
        // And a copy of it thirty-five along: laid at 57, on green, it
        // lifts the blue at 67.
        let mut copy = Node::instance("copy", frame);
        copy.transform = Transform::translation(43.0, 8.0);
        let index = doc.children_of(root).unwrap().len();
        doc.apply(Command::AddNode {
            parent: root,
            index,
            node: Box::new(copy),
        })
        .unwrap();
        let ours = chitrakar_render::render(&doc).unwrap();
        let theirs = resvg_pixels(&doc);
        let at = |x: usize, y: usize| {
            let o = ours.get(x as u32, y as u32).to_srgb8();
            let k = (y * 80 + x) * 4;
            (o, [theirs[k], theirs[k + 1], theirs[k + 2]])
        };
        let (o, t) = at(22, 20);
        assert!(
            o[0] > 200 && o[1] > 200 && o[2] < 80,
            "the original lifts yellow ({o:?})"
        );
        assert!(
            (0..3).all(|q| o[q].abs_diff(t[q]) <= 20),
            "in an SVG too ({t:?})"
        );
        let (o, t) = at(57, 20);
        assert!(
            o[2] > 200 && o[0] < 80,
            "on the page the copy lifts blue ({o:?})"
        );
        assert!(
            (0..3).all(|q| o[q].abs_diff(t[q]) <= 20),
            "and in an SVG it lifts what the page does, not the original's yellow nor the green it lies on: {o:?} against {t:?}"
        );
    }

    /// A copy standing in for a layer of what it copies holds the layers
    /// above it to it in an SVG too: each held stand-in is cut by the one
    /// under it in the copy's list (`stand_in_clip_pixels`), where it was
    /// written whole.
    #[test]
    fn a_copys_stand_ins_hold_the_layers_above_them_in_svg() {
        let mut doc = Document::new(80, 30, ColorMode::Rgb);
        let root = doc.root();
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(Node::group("pair")),
        })
        .unwrap();
        let group = doc.children_of(root).unwrap()[0];
        let rect = |name: &str, w: f32, h: f32, at: (f32, f32), held: bool| {
            let mut n = Node::vector(
                name,
                VectorShape::Rect {
                    width: w,
                    height: h,
                    radius: 0.0,
                },
            );
            if let NodeKind::Vector { fill, .. } = &mut n.kind {
                *fill = Some(RED);
            }
            n.transform = Transform::translation(at.0, at.1);
            n.clipped = held;
            Box::new(n)
        };
        doc.apply(Command::AddNode {
            parent: group,
            index: 0,
            node: rect("base", 10.0, 10.0, (5.0, 10.0), false),
        })
        .unwrap();
        let base = doc.children_of(group).unwrap()[0];
        doc.apply(Command::AddNode {
            parent: group,
            index: 1,
            node: rect("held", 30.0, 30.0, (0.0, 0.0), true),
        })
        .unwrap();
        let mut copy = Node::instance("copy", group);
        copy.kind = NodeKind::Instance {
            of: group,
            replaces: vec![base],
        };
        copy.transform = Transform::translation(40.0, 0.0);
        doc.apply(Command::AddNode {
            parent: root,
            index: 1,
            node: Box::new(copy),
        })
        .unwrap();
        let copy = doc.children_of(root).unwrap()[1];
        doc.apply(Command::AddNode {
            parent: copy,
            index: 0,
            node: rect("own base", 10.0, 10.0, (15.0, 10.0), false),
        })
        .unwrap();
        let theirs = resvg_alpha(&doc);
        let ours = chitrakar_render::render(&doc).unwrap();
        let off = ours
            .pixels
            .iter()
            .zip(&theirs)
            .filter(|(p, t)| (p.a - *t).abs() > 0.5)
            .count();
        assert!(
            ours.get(45, 14).a < 0.01,
            "the page holds the copy's held layer"
        );
        assert!(off == 0, "{off} pixels a reader covers otherwise");
    }

    /// A frame wearing an effect is filtered over the whole of its cut.
    /// An upright frame is cut to whole pixels of the page, and its
    /// filter's region was its exact box, so a frame ending a fraction
    /// past a pixel's edge — which fills that pixel on the page — had its
    /// last column left out by a reader wherever it wore an effect (page
    /// 1049 of the audit below, a frame with a colour overlay on it).
    #[test]
    fn a_frame_wearing_an_effect_is_filtered_over_its_whole_cut() {
        let mut doc = Document::new(48, 36, ColorMode::Rgb);
        let root = doc.root();
        let mut board = Node::artboard("frame", 17.8, 12.6, Some(RED));
        board.transform = Transform::translation(12.87, 2.41);
        board.effects = vec![chitrakar_doc::Effect::ColorOverlay {
            color: chitrakar_color::AuthoredColor::Srgb {
                r: 0.2,
                g: 0.5,
                b: 0.3,
                a: 1.0,
            },
            opacity: 0.6,
        }];
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(board),
        })
        .unwrap();
        let theirs = resvg_alpha(&doc);
        let ours = chitrakar_render::render(&doc).unwrap();
        let w = doc.meta.width as usize;
        // The frame's last column on the page: 12.87 + 17.8 rounds to 31,
        // so column 30 is the frame's, whole.
        assert!(
            ours.get(30, 5).a > 0.99,
            "the engine fills the frame's last column"
        );
        assert!(ours.get(31, 5).a < 0.01, "and nothing past it");
        let off: Vec<(usize, usize)> = ours
            .pixels
            .iter()
            .zip(&theirs)
            .enumerate()
            .filter(|(_, (p, t))| (p.a - *t).abs() > 0.5)
            .map(|(i, _)| (i % w, i / w))
            .collect();
        assert!(
            off.is_empty(),
            "a reader covers {} pixels otherwise, the first at {:?} — the filter's \
             region stops short of the frame's cut",
            off.len(),
            off[0]
        );
    }

    /// A frame travels as a group cut to a rectangle, with its ground
    /// inside the cut.
    #[test]
    fn a_frame_travels_as_a_clipped_group() {
        let mut doc = Document::new(200, 200, ColorMode::Rgb);
        let root = doc.root();
        let mut board = Node::artboard("Artboard 1", 60.0, 40.0, Some(RED));
        board.transform = Transform::translation(20.0, 30.0);
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(board),
        })
        .unwrap();
        let svg = export_svg(&doc).unwrap();
        assert!(
            svg.contains(r#"<clipPath id="frame"#),
            "the frame's rectangle is in the defs: {svg}"
        );
        assert!(
            svg.contains(r#"clip-path="url(#frame"#),
            "and the group is cut by it"
        );
        // Over the box the frame is cut to, which at whole pixels is its
        // own box.
        assert!(
            svg.contains(r#"<rect x="0" y="0" width="60" height="40""#),
            "with its ground painted inside: {svg}"
        );
    }

    /// SVG has no clipping to another layer's alpha, so a clipped layer
    /// travels as a mask made of the layer it is clipped to; or, where that is
    /// a plain shape, cut by its outline.
    #[test]
    fn a_clipped_layer_travels_as_a_mask_of_the_layer_below() {
        let mut doc = Document::new(200, 200, ColorMode::Rgb);
        filled(&mut doc, "under", 80.0, 60.0);
        let over = filled(&mut doc, "over", 200.0, 200.0);
        assert!(
            !export_svg(&doc).unwrap().contains("<mask"),
            "nothing clipped, no mask element"
        );

        doc.apply(Command::SetClipped {
            id: over,
            clipped: true,
        })
        .unwrap();
        let svg = export_svg(&doc).unwrap();
        assert!(
            svg.contains(r#"<clipPath id="clip"#)
                && svg.contains(r#"clip-path="url(#clip"#)
                && !svg.contains("<image"),
            "cut by the shape below: {svg}"
        );
        let under = doc.children_of(doc.root()).unwrap()[0];
        let mut kind = doc.node(under).unwrap().kind.clone();
        if let NodeKind::Vector { fill, .. } = &mut kind {
            *fill = Some(RED.with_alpha(0.5));
        }
        doc.apply(Command::SetKind {
            id: under,
            kind: Box::new(kind),
        })
        .unwrap();
        let svg = export_svg(&doc).unwrap();
        assert!(
            svg.contains(r#"<mask id="clip"#) && svg.contains(r#"mask="url(#clip"#),
            "the layer below travels as a mask the upper one references"
        );
        // It is the lower layer's box that is masked out, not the page.
        let at = svg.find(r#"<mask id="clip"#).unwrap();
        let head = &svg[at..at + 140];
        assert!(
            head.contains(r#"width="80""#) && head.contains(r#"height="60""#),
            "over the box of what it is clipped to: {head}"
        );
    }

    /// A mask travels as a picture of what it lets through, on a wrapper
    /// that carries no transform: SVG reads a userSpaceOnUse mask in the
    /// space in force where it is referenced, and the layer's own
    /// transform belongs inside that.
    #[test]
    fn a_mask_travels_as_what_it_lets_through() {
        let mut doc = Document::new(200, 200, ColorMode::Rgb);
        let root = doc.root();
        let mut rect = Node::vector(
            "photo",
            VectorShape::Rect {
                width: 80.0,
                height: 60.0,
                radius: 0.0,
            },
        );
        if let NodeKind::Vector { fill, .. } = &mut rect.kind {
            *fill = Some(RED);
        }
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(rect),
        })
        .unwrap();
        let id = doc.children_of(root).unwrap()[0];
        doc.apply(Command::SetTransform {
            id,
            transform: Transform::translation(40.0, 40.0),
        })
        .unwrap();

        // With no mask there is nothing extra to say.
        let plain = export_svg(&doc).unwrap();
        assert!(!plain.contains("<mask"), "no mask, no mask element");

        doc.apply(Command::SetMask {
            id,
            mask: Some(Box::new(chitrakar_doc::Mask {
                kind: chitrakar_doc::MaskKind::Painted {
                    strokes: vec![chitrakar_doc::PaintStroke {
                        points: vec![[80.0, 70.0]],
                        radii: vec![10.0],
                        color: RED,
                        softness: 0.0,
                        opacity: 1.0,
                        erase: true,
                        source: [0.0, 0.0],
                        heal: false,
                        clip: None,
                    }],
                },
                invert: false,
                feather: 0.0,
            })),
        })
        .unwrap();
        let svg = export_svg(&doc).unwrap();
        assert!(svg.contains(r#"<mask id="mask"#), "the mask is in the defs");
        assert!(
            svg.contains(r#"maskUnits="userSpaceOnUse""#),
            "measured in the space the layer sits in"
        );
        assert!(
            svg.contains(r#"mask="url(#mask"#),
            "and the layer references it"
        );
        // The wrapper carrying the mask has no transform of its own; the
        // rect inside it keeps the one it had.
        let at = svg.find(r#"mask="url(#mask"#).unwrap();
        let line_start = svg[..at].rfind('<').unwrap();
        assert!(
            !svg[line_start..at].contains("transform="),
            "the wrapper carries no transform: {}",
            &svg[line_start..at]
        );
        assert!(svg.contains("<rect"), "and the artwork is still live");
    }

    #[test]
    fn svg_exports_shapes_rasters_and_text() {
        let mut doc = Document::new(320, 200, ColorMode::Rgb);
        let root = doc.root();

        let mut rect = Node::vector(
            "r",
            VectorShape::Rect {
                width: 40.0,
                height: 30.0,
                radius: 0.0,
            },
        );
        if let NodeKind::Vector { fill, .. } = &mut rect.kind {
            *fill = Some(RED);
        }
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(rect),
        })
        .unwrap();
        let id = doc.children_of(root).unwrap()[0];
        doc.apply(Command::SetTransform {
            id,
            transform: Transform::translation(10.0, 20.0),
        })
        .unwrap();

        let res = doc.add_resource(1, 1, vec![0, 255, 0, 255]);
        doc.apply(Command::AddNode {
            parent: root,
            index: 1,
            node: Box::new(Node::raster(
                "img",
                chitrakar_doc::RasterRef {
                    resource_id: res,
                    width: 1,
                    height: 1,
                    corners: None,
                    develop: None,
                },
            )),
        })
        .unwrap();

        doc.apply(Command::AddNode {
            parent: root,
            index: 2,
            node: Box::new(Node::text(
                "t",
                chitrakar_doc::TextSpec::new("a < b", 24.0, RED),
            )),
        })
        .unwrap();

        let svg = export_svg(&doc).unwrap();
        assert!(svg.starts_with("<svg "), "root element");
        // Text set at our advances, not a browser's whole pixels.
        assert!(
            svg.lines()
                .next()
                .unwrap()
                .contains(r#"text-rendering="geometricPrecision""#),
            "the root asks for exact text"
        );
        assert!(svg.contains(r#"viewBox="0 0 320 200""#));
        assert!(svg.contains(
            r##"<rect width="40" height="30" id="r" transform="matrix(1 0 0 1 10 20)" fill="#ff0000""##
        ));
        assert!(
            !svg.contains(" rx="),
            "a square-cornered rect carries no rx"
        );
        assert!(
            svg.contains(r#"href="data:image/png;base64,"#),
            "raster embedded"
        );
        assert!(svg.contains("a &lt; b"), "text XML-escaped");
        // The size is the ascent-to-descent height; the font-size written
        // is the em that scales the face to it, a little smaller.
        let em: f32 = svg
            .split(r#"font-size=""#)
            .nth(1)
            .and_then(|s| s.split('"').next()?.parse().ok())
            .unwrap();
        assert!(em > 19.0 && em < 24.0, "em {em} for a 24px block");

        // A rounded rectangle carries its radius as SVG's own rx.
        doc.apply(Command::AddNode {
            parent: root,
            index: 3,
            node: Box::new(Node::vector(
                "round",
                chitrakar_doc::VectorShape::Rect {
                    width: 40.0,
                    height: 30.0,
                    // Deliberately past half the shorter side, to check the
                    // export clamps it the way the renderer does.
                    radius: 40.0,
                },
            )),
        })
        .unwrap();
        assert!(export_svg(&doc).unwrap().contains(r#" rx="15""#));

        // A second block, with newlines and tracking: each line is its own
        // tspan a line-height down, and the tracking rides on the <text>.
        doc.apply(Command::AddNode {
            parent: root,
            index: 3,
            node: Box::new(Node::text("t2", {
                let mut spec = chitrakar_doc::TextSpec::new("one\ntwo", 20.0, RED);
                spec.line_height = 1.5;
                spec.letter_spacing = 0.1;
                spec
            })),
        })
        .unwrap();
        let svg = export_svg(&doc).unwrap();
        assert!(
            svg.contains(r#"letter-spacing="2.000""#),
            "tracking in ems -> px"
        );
        assert!(svg.contains(">one</tspan>") && svg.contains(">two</tspan>"));
        // Read tspan by tspan: nothing is between them, not even a
        // newline, since one would be a space in the text.
        let baselines: Vec<f32> = svg
            .split("<tspan")
            .skip(1)
            .filter(|l| l.contains(">one<") || l.contains(">two<"))
            .filter_map(|l| {
                let at = l.find(r#"y=""#)? + 3;
                l[at..].split('"').next()?.parse().ok()
            })
            .collect();
        assert_eq!(
            baselines.len(),
            2,
            "two lines, two baselines: {baselines:?}"
        );
        let step = chitrakar_render::text::set(&{
            let mut spec = chitrakar_doc::TextSpec::new("one\ntwo", 20.0, RED);
            spec.line_height = 1.5;
            spec
        })
        .step;
        assert!(
            (baselines[1] - baselines[0] - step).abs() < 0.05,
            "the second line sits the renderer's line step down: {baselines:?} vs {step}"
        );

        // Alignment is the x each line starts at, where the raster starts
        // it, and never left to a reader's `text-anchor` — a browser
        // counts letter-spacing after the last letter, so an anchored
        // line with spacing sat short of the page's. A wrap width folds
        // the words into more tspans.
        let centred = {
            let mut spec = chitrakar_doc::TextSpec::new("the quick brown fox", 20.0, RED);
            spec.align = chitrakar_doc::TextAlign::Center;
            spec.width = 90.0;
            spec.letter_spacing = 0.1;
            spec
        };
        doc.apply(Command::AddNode {
            parent: root,
            index: 3,
            node: Box::new(Node::text("t3", centred.clone())),
        })
        .unwrap();
        let svg = export_svg(&doc).unwrap();
        assert!(!svg.contains("text-anchor"), "{svg}");
        let set = chitrakar_render::text::set(&centred);
        assert!(set.lines.len() > 1, "the width wraps it");
        for line in &set.lines {
            let x = set.inset + (set.inner - line.width) / 2.0;
            assert!(
                svg.contains(&format!(r#"<tspan x="{x:.2}""#)),
                "{:?} starts at {x:.2}: {svg}",
                line.text
            );
        }
        let struck = {
            let mut spec = chitrakar_doc::TextSpec::new("x", 20.0, RED);
            spec.underline = true;
            spec.strike = true;
            spec
        };
        doc.apply(Command::AddNode {
            parent: root,
            index: 3,
            node: Box::new(Node::text("t4", struck)),
        })
        .unwrap();
        // Decorations go as the engine's own bands — two of them, beside
        // the text in the group carrying its placement — not as
        // `text-decoration`, whose thickness and height a reader chooses.
        let svg = export_svg(&doc).unwrap();
        assert!(
            !svg.contains("text-decoration"),
            "no reader is left to draw its own lines: {svg}"
        );
        let group = svg
            .split("<g")
            .find(|g| g.contains(">x</tspan>"))
            .and_then(|g| g.split("</g>").next())
            .unwrap_or_default();
        assert_eq!(
            group.matches("<rect ").count(),
            2,
            "an underline and a strike-through, drawn: {group}"
        );
        // Text along a guide is a textPath over a path in the defs.
        let along = {
            let mut spec = chitrakar_doc::TextSpec::new("round", 20.0, RED);
            spec.along = Some(chitrakar_doc::VectorShape::Ellipse { rx: 40.0, ry: 40.0 });
            spec.along_offset = 12.0;
            spec
        };
        doc.apply(Command::AddNode {
            parent: root,
            index: 3,
            node: Box::new(Node::text("t5", along)),
        })
        .unwrap();
        let svg = export_svg(&doc).unwrap();
        assert!(
            svg.contains(r#"<path id="guide"#) && svg.contains(r#" Z"/>"#),
            "the guide is in the defs"
        );
        assert!(
            svg.contains(r##"<textPath href="#guide"##)
                && svg.contains(r#" startOffset="12.00">round</textPath>"#),
            "{svg}"
        );
        for line in &set.lines {
            assert!(
                svg.contains(&format!(">{}</tspan>", line.text)),
                "wrapped at the width, as typed: {svg}"
            );
        }
    }

    /// Words round a ring that go on past where it begins are all there in a
    /// reader, wherever they start.
    #[test]
    fn words_past_the_start_of_a_ring_are_all_in_the_svg() {
        for offset in [380.0f32, -120.0, 0.0, 900.0] {
            let mut doc = Document::new(240, 240, ColorMode::Rgb);
            let mut spec = chitrakar_doc::TextSpec::new("SUMMER FAIR 2026", 28.0, RED);
            spec.along = Some(chitrakar_doc::VectorShape::Ellipse { rx: 80.0, ry: 80.0 });
            spec.along_offset = offset;
            let mut node = Node::text("ring", spec);
            node.transform = Transform::translation(40.0, 40.0);
            let root = doc.root();
            doc.apply(Command::AddNode {
                parent: root,
                index: 0,
                node: Box::new(node),
            })
            .unwrap();
            let ours: f32 = chitrakar_render::render(&doc)
                .unwrap()
                .pixels
                .iter()
                .map(|p| p.a)
                .sum();
            let theirs: f32 = resvg_alpha(&doc).iter().sum();
            assert!(
                ours > 500.0 && (theirs / ours - 1.0).abs() < 0.12,
                "from {offset}: {theirs} of {ours}"
            );
        }
    }

    #[test]
    fn bezier_paths_export_as_cubic_curves() {
        // A curve must leave as a curve: C segments, not a polyline of the
        // flattened samples, or every round trip loses the geometry.
        let mut doc = Document::new(100, 100, ColorMode::Rgb);
        let root = doc.root();
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(Node::vector(
                "curve",
                chitrakar_doc::VectorShape::Path {
                    points: vec![[0.0, 0.0], [40.0, 0.0]],
                    closed: false,
                    smooth: false,
                    handles: vec![[0.0, 0.0, 10.0, -20.0], [-10.0, -20.0, 0.0, 0.0]],
                    subpaths: Vec::new(),
                },
            )),
        })
        .unwrap();

        let svg = export_svg(&doc).unwrap();
        assert!(
            svg.contains("C10,-20 30,-20 40,0"),
            "cubic segment written from the handles:\n{svg}"
        );
        assert!(!svg.contains(" L"), "not flattened to a polyline:\n{svg}");
    }

    #[test]
    fn a_colour_reached_for_by_name_exports_as_what_it_means() {
        // An SVG has no palette of ours to point at, so a named colour
        // has to leave as the colour it stands for. Which is also what
        // makes the reference safe to have: nothing downstream needs to
        // learn about it.
        let mut doc = Document::new(20, 20, ColorMode::Rgb);
        let root = doc.root();
        let green = chitrakar_color::AuthoredColor::Srgb {
            r: 0.0,
            g: 0.6,
            b: 0.2,
            a: 1.0,
        };
        doc.apply(Command::SetSwatches {
            swatches: vec![chitrakar_doc::Swatch {
                name: "brand".into(),
                color: green.clone(),
            }],
        })
        .unwrap();
        let mut node = Node::vector(
            "shape",
            chitrakar_doc::VectorShape::Rect {
                width: 10.0,
                height: 10.0,
                radius: 0.0,
            },
        );
        if let NodeKind::Vector { fill, .. } = &mut node.kind {
            // Carrying a stale meaning on purpose: the palette decides.
            *fill = Some(
                chitrakar_color::AuthoredColor::Srgb {
                    r: 1.0,
                    g: 0.0,
                    b: 1.0,
                    a: 1.0,
                }
                .standing_for("brand"),
            );
        }
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(node),
        })
        .unwrap();
        let named = export_svg(&doc).unwrap();

        // The same page with the colour written out rather than named.
        let mut plain = Document::new(20, 20, ColorMode::Rgb);
        let root = plain.root();
        let mut node = Node::vector(
            "shape",
            chitrakar_doc::VectorShape::Rect {
                width: 10.0,
                height: 10.0,
                radius: 0.0,
            },
        );
        if let NodeKind::Vector { fill, .. } = &mut node.kind {
            *fill = Some(green.clone());
        }
        plain
            .apply(Command::AddNode {
                parent: root,
                index: 0,
                node: Box::new(node),
            })
            .unwrap();
        assert_eq!(
            named,
            export_svg(&plain).unwrap(),
            "the two pages export to the same SVG"
        );
        assert!(
            named.contains("#00993"),
            "and to the palette's green: {named}"
        );
    }

    #[test]
    fn gradients_export_as_live_svg_gradients() {
        // Our stops are already in objectBoundingBox units, SVG's default,
        // so a gradient exports as a real <linearGradient> the shape
        // references — not baked into a flat colour or an image.
        let mut doc = Document::new(100, 100, ColorMode::Rgb);
        let root = doc.root();
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(Node::vector(
                "g",
                chitrakar_doc::VectorShape::Rect {
                    width: 50.0,
                    height: 50.0,
                    radius: 0.0,
                },
            )),
        })
        .unwrap();
        let id = doc.children_of(root).unwrap()[0];
        doc.apply(Command::SetKind {
            id,
            kind: Box::new(NodeKind::Vector {
                shape: chitrakar_doc::VectorShape::Rect {
                    width: 50.0,
                    height: 50.0,
                    radius: 0.0,
                },
                fill: None,
                stroke: None,
                gradient: Some(chitrakar_doc::Gradient::Linear {
                    from: [0.0, 0.0],
                    to: [1.0, 1.0],
                    stops: vec![
                        chitrakar_doc::GradientStop {
                            offset: 0.0,
                            color: RED,
                        },
                        chitrakar_doc::GradientStop {
                            offset: 1.0,
                            color: AuthoredColor::Srgb {
                                r: 0.0,
                                g: 0.0,
                                b: 1.0,
                                a: 1.0,
                            },
                        },
                    ],
                    spread: Default::default(),
                }),
            }),
        })
        .unwrap();

        let svg = export_svg(&doc).unwrap();
        let name = format!("chitrakar-grad-{}", id.0);
        assert!(svg.contains("<defs>"), "defs block written:\n{svg}");
        assert!(
            svg.contains(&format!(r#"<linearGradient id="{name}""#)),
            "gradient defined:\n{svg}"
        );
        assert!(
            svg.contains(&format!(r##"fill="url(#{name})""##)),
            "shape references it:\n{svg}"
        );
        assert!(
            svg.contains(r##"stop-color="#ff0000""##) && svg.contains(r##"stop-color="#0000ff""##),
            "both stops carried:\n{svg}"
        );
        assert!(
            svg.find("<defs>") < svg.find("<rect"),
            "defs must precede the shape that references them:\n{svg}"
        );
    }

    /// Bold travels as SVG's own word for it, so a reader that has the
    /// family's bold cut sets the block in it and one that does not
    /// thickens the upright — which is what the engine does either way.
    #[test]
    fn bold_travels_as_a_font_weight() {
        let mut doc = Document::new(80, 40, ColorMode::Rgb);
        let root = doc.root();
        let mut node = Node::text("t", chitrakar_doc::TextSpec::new("Hi", 16.0, RED));
        let chitrakar_doc::NodeKind::Text(spec) = &mut node.kind else {
            unreachable!()
        };
        spec.bold = true;
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(node),
        })
        .unwrap();
        let svg = export_svg(&doc).unwrap();
        assert!(svg.contains(r#"font-weight="bold""#), "{svg}");

        let id = doc.children_of(root).unwrap()[0];
        let mut plain = chitrakar_doc::TextSpec::new("Hi", 16.0, RED);
        plain.bold = false;
        doc.apply(Command::SetKind {
            id,
            kind: Box::new(chitrakar_doc::NodeKind::Text(plain)),
        })
        .unwrap();
        assert!(
            !export_svg(&doc).unwrap().contains("font-weight"),
            "and a block that is not bold says nothing about weight"
        );
    }

    /// A block with style runs is cut into tspans where the runs start
    /// and stop, each saying only what its run changes; the text element
    /// around them carries the rest, which is what SVG inheritance is
    /// for. A block with no runs is still one tspan a line.
    #[test]
    fn style_runs_travel_as_tspans_saying_only_what_they_change() {
        let mut doc = Document::new(200, 60, ColorMode::Rgb);
        let root = doc.root();
        let mut node = Node::text("t", chitrakar_doc::TextSpec::new("one two", 16.0, RED));
        let chitrakar_doc::NodeKind::Text(spec) = &mut node.kind else {
            unreachable!()
        };
        let mut run = chitrakar_doc::StyleRun::over(4, 7);
        run.bold = Some(true);
        run.fill = Some(AuthoredColor::Srgb {
            r: 0.0,
            g: 0.0,
            b: 1.0,
            a: 1.0,
        });
        spec.runs = vec![run];
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(node),
        })
        .unwrap();
        let svg = export_svg(&doc).unwrap();

        // Two pieces, the first carrying the position and nothing else.
        assert!(
            svg.contains(r#"<tspan x="0.00" y="#) && svg.contains(">one </tspan>"),
            "the block's own stretch: {svg}"
        );
        assert!(
            svg.contains(r##"<tspan fill="#0000ff" font-weight="bold">two</tspan>"##),
            "and the run's, saying only what it changes: {svg}"
        );
        // Not repeated on the text element, which is the block's own.
        let head = &svg[..svg.find("<tspan").unwrap()];
        assert!(
            head.contains(r##"fill="#ff0000""##) && !head.contains("font-weight"),
            "the block is still the block: {head}"
        );
    }

    #[test]
    fn svg_notes_omitted_layers_and_paths_roundtrip_geometry() {
        let mut doc = Document::new(100, 100, ColorMode::Rgb);
        let root = doc.root();
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(Node::adjustment(
                "exp",
                chitrakar_doc::Adjustment::Exposure { stops: 1.0 },
            )),
        })
        .unwrap();
        let mut path = Node::vector(
            "p",
            VectorShape::Path {
                points: vec![[0.0, 0.0], [10.0, 0.0], [5.0, 8.0]],
                closed: true,
                smooth: false,
                handles: Vec::new(),
                subpaths: Vec::new(),
            },
        );
        if let NodeKind::Vector { fill, .. } = &mut path.kind {
            *fill = Some(RED);
        }
        doc.apply(Command::AddNode {
            parent: root,
            index: 1,
            node: Box::new(path),
        })
        .unwrap();

        let svg = export_svg(&doc).unwrap();
        assert!(svg.contains("adjustment layer 'exp' has no SVG equivalent"));
        // Dashes in its name stay out of the comment's end: "--" inside a
        // comment made the whole file ill-formed.
        let mut dashed = doc.clone();
        let exp = dashed.children_of(root).unwrap()[0];
        dashed
            .apply(Command::SetName {
                id: exp,
                name: "Curves -- warm ---".into(),
            })
            .unwrap();
        let svg = export_svg(&dashed).unwrap();
        let comment = svg
            .lines()
            .find(|l| l.contains("has no SVG equivalent"))
            .unwrap();
        let inside = &comment[comment.find("<!--").unwrap() + 4..comment.rfind("-->").unwrap()];
        assert!(!inside.contains("--"), "{comment}");
        // A blur is the one of them that does have an equivalent, and it
        // is written rather than omitted, as the sigma it is: this
        // renderer's three box passes spread by exactly that.
        let mut soft = doc.clone();
        soft.apply(Command::AddNode {
            parent: root,
            index: 2,
            node: Box::new(Node::filter(
                "soften",
                chitrakar_doc::Filter::GaussianBlur { sigma: 2.0 },
            )),
        })
        .unwrap();
        let blurred = export_svg(&soft).unwrap();
        assert!(
            !blurred.contains("filter layer 'soften' has no SVG equivalent"),
            "a blur is not omitted: {blurred}"
        );
        assert!(
            blurred.contains(r#"<feGaussianBlur stdDeviation="2"/>"#),
            "the spread it actually has: {blurred}"
        );
        assert!(
            blurred.contains(r#"<g filter="url(#soft"#),
            "applied to a group holding what it softens: {blurred}"
        );
        // And a blur that is *part* of one is still a comment: there is
        // no filter primitive meaning half of this.
        let mut half = soft.clone();
        let id = half.children_of(root).unwrap()[2];
        half.apply(Command::SetOpacity { id, opacity: 0.5 })
            .unwrap();
        assert!(
            export_svg(&half)
                .unwrap()
                .contains("filter layer 'soften' has no SVG equivalent"),
            "half a blur has no SVG equivalent"
        );
        assert!(
            svg.contains(r#"d="M0,0 L10,0 L5,8 Z""#),
            "path geometry: {svg}"
        );
    }

    const BLUE: AuthoredColor = AuthoredColor::Srgb {
        r: 0.0,
        g: 0.0,
        b: 1.0,
        a: 1.0,
    };

    fn place(doc: &mut Document, node: Node, at: [f32; 2]) -> NodeId {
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
            transform: Transform {
                e: at[0],
                f: at[1],
                ..Default::default()
            },
        })
        .unwrap();
        id
    }

    fn painted(name: &str, shape: VectorShape, fill: AuthoredColor) -> Node {
        let mut n = Node::vector(name, shape);
        if let NodeKind::Vector { fill: f, .. } = &mut n.kind {
            *f = Some(fill);
        }
        n
    }

    /// A small page with a copy that is not its original: a badge of two
    /// marks, used twice, with the second mark swapped on the copy.
    fn a_badge_and_a_copy_that_differs() -> Document {
        let mut doc = Document::new(60, 40, ColorMode::Rgb);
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
            painted(
                name,
                VectorShape::Rect {
                    width: w,
                    height: 8.0,
                    radius,
                },
                fill,
            )
        };
        let badge = place(&mut doc, Node::group("a badge"), [6.0, 4.0]);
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
                transform: Transform {
                    e: *at,
                    ..Default::default()
                },
            })
            .unwrap();
        }
        let copy = place(
            &mut doc,
            Node::instance("a copy that differs", badge),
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
            transform: Transform {
                e: 12.0,
                ..Default::default()
            },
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
        doc
    }

    /// A clone layer travels as what it lays.
    ///
    /// It paints with what is under it, so it has no picture of its own,
    /// and it used to be left out with a comment — an SVG of a retouched
    /// page had none of the retouching in it. What it lays is a picture,
    /// though, and SVG can carry that the way it carries a brush layer's
    /// paint: an image in the layer's own space, inside its transform and
    /// its opacity. The layer is placed away from the page's corner here,
    /// so the image has to land through its transform, and a reader that
    /// is not us draws the lifted patch where the page has it. Not faded:
    /// an SVG reader mixes opacity in sRGB where the engine mixes it in
    /// linear light, which is a difference of every faded layer rather
    /// than of this one.
    #[test]
    fn a_clone_layer_travels_as_what_it_lays() {
        let mut doc = Document::new(60, 40, ColorMode::Rgb);
        let srgb = |r, g, b| AuthoredColor::Srgb { r, g, b, a: 1.0 };
        let rect = |w, h| VectorShape::Rect {
            width: w,
            height: h,
            radius: 0.0,
        };
        place(
            &mut doc,
            painted("ground", rect(60.0, 40.0), srgb(0.9, 0.9, 0.85)),
            [0.0, 0.0],
        );
        place(
            &mut doc,
            painted("patch", rect(14.0, 30.0), srgb(0.85, 0.1, 0.1)),
            [4.0, 5.0],
        );
        let clone = place(&mut doc, Node::clone_layer("retouch"), [3.0, 2.0]);
        doc.apply(Command::AddStroke {
            id: clone,
            index: 0,
            on_mask: false,
            stroke: Box::new(chitrakar_doc::PaintStroke {
                points: vec![[39.0, 18.0]],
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
        let svg = export_svg(&doc).unwrap();
        assert!(!svg.contains("clone layer"), "it is not left out");
        let tree = usvg::Tree::from_data(svg.as_bytes(), &usvg::Options::default()).unwrap();
        let mut drawn = resvg::tiny_skia::Pixmap::new(60, 40).unwrap();
        resvg::render(
            &tree,
            resvg::tiny_skia::Transform::identity(),
            &mut drawn.as_mut(),
        );
        let ours = chitrakar_render::render(&doc).unwrap();
        let at = |x: usize, y: usize| &drawn.data()[(y * 60 + x) * 4..(y * 60 + x) * 4 + 3];
        let lifted = ours.get(42, 20).to_srgb8();
        assert!(
            lifted[0] > 180 && lifted[1] < 60,
            "the page has it ({lifted:?})"
        );
        for (x, y) in [(42usize, 20usize), (39, 17), (45, 23), (10, 20), (55, 5)] {
            let want = ours.get(x as u32, y as u32).to_srgb8();
            let got = at(x, y);
            assert!(
                (0..3).all(|c| (got[c] as i32 - want[c] as i32).abs() <= 4),
                "at {x},{y} the file has {got:?} where the page has {want:?}"
            );
        }
    }

    /// A line that turns to a script with rules of its own says where, and
    /// a tab in a line spread wide takes no share of the spread.
    #[test]
    fn a_line_is_cut_where_its_script_turns_and_at_its_tabs() {
        let written = |text: &str, width: f32, align| {
            let mut doc = Document::new(400, 200, ColorMode::Rgb);
            let mut n = Node::text("t", chitrakar_doc::TextSpec::new(text, 20.0, RED));
            if let NodeKind::Text(spec) = &mut n.kind {
                spec.width = width;
                spec.align = align;
            }
            place(&mut doc, n, [10.0, 10.0]);
            export_svg(&doc).unwrap()
        };
        use chitrakar_doc::TextAlign;
        let starts = |svg: &str| svg.matches("<tspan x=").count();
        let lao = written("one \u{0EA5}\u{0EB2}\u{0EA7} two", 0.0, TextAlign::Left);
        assert_eq!(starts(&lao), 3, "{lao}");
        let greek = written("one \u{03B1}\u{03B2} two", 0.0, TextAlign::Left);
        assert_eq!(starts(&greek), 1, "{greek}");
        let spread = written(
            "the quick\tbrown fox jumps over the lazy dog",
            200.0,
            TextAlign::Justify,
        );
        assert_eq!(spread.matches(r#"<tspan word-spacing="0">"#).count(), 1);
        let loose = written("the quick\tbrown fox jumps", 0.0, TextAlign::Left);
        assert!(!loose.contains("word-spacing"));
    }

    /// A faded copy of a blended layer blends as it does on the page: its
    /// fade gave it a group of its own, where the blend it copies met
    /// nothing.
    #[test]
    fn a_faded_copy_of_a_blended_layer_blends() {
        let mut doc = Document::new(80, 40, ColorMode::Rgb);
        let srgb = |r, g, b| AuthoredColor::Srgb { r, g, b, a: 1.0 };
        let rect = |w, h| VectorShape::Rect {
            width: w,
            height: h,
            radius: 0.0,
        };
        place(
            &mut doc,
            painted("ground", rect(80.0, 40.0), srgb(0.0, 0.0, 1.0)),
            [0.0, 0.0],
        );
        let mut of = painted("of", rect(20.0, 20.0), srgb(1.0, 1.0, 0.0));
        of.blend = BlendMode::Multiply;
        let of = place(&mut doc, of, [5.0, 5.0]);
        let mut copy = painted("copy", rect(1.0, 1.0), srgb(0.0, 0.0, 0.0));
        copy.kind = NodeKind::Instance {
            of,
            replaces: Vec::new(),
        };
        copy.opacity = 0.9;
        place(&mut doc, copy, [45.0, 5.0]);
        let drawn = resvg_pixels(&doc);
        let at = |x: usize| &drawn[(15 * 80 + x) * 4..][..3];
        assert!(at(15).iter().all(|c| *c < 4), "the layer: {:?}", at(15));
        // Yellow on blue is black, and nothing of the yellow is seen.
        assert!(at(55)[0] < 4 && at(55)[1] < 4, "the copy: {:?}", at(55));
    }

    /// A see-through line's arrowhead is as light where the line runs
    /// under it as off it, as on the page, which lays the two down as one
    /// paint: each faded on its own in the file, a reader drew a dark
    /// stripe through every head.
    #[test]
    fn a_see_through_lines_head_is_one_paint_with_it() {
        for (alpha, opacity) in [(0.5, 1.0), (1.0, 0.5), (0.7, 0.7)] {
            let mut doc = Document::new(200, 100, ColorMode::Rgb);
            let root = doc.root();
            let mut n = Node::vector(
                "line",
                VectorShape::Path {
                    points: vec![[20.0, 50.0], [180.0, 50.0]],
                    closed: false,
                    smooth: false,
                    handles: Vec::new(),
                    subpaths: Vec::new(),
                },
            );
            n.opacity = opacity;
            if let NodeKind::Vector { fill, stroke, .. } = &mut n.kind {
                *fill = None;
                *stroke = Some(chitrakar_doc::Stroke {
                    color: AuthoredColor::Srgb {
                        r: 0.0,
                        g: 0.0,
                        b: 1.0,
                        a: alpha,
                    },
                    width: 6.0,
                    widths: Vec::new(),
                    cap: chitrakar_doc::StrokeCap::Butt,
                    join: chitrakar_doc::StrokeJoin::Miter,
                    dash: Vec::new(),
                    dash_offset: 0.0,
                    align: None,
                    start_marker: chitrakar_doc::Marker::Dot,
                    end_marker: chitrakar_doc::Marker::Arrow,
                    miter: None,
                    gradient: None,
                });
            }
            doc.apply(Command::AddNode {
                parent: root,
                index: 0,
                node: Box::new(n),
            })
            .unwrap();
            let svg = export_svg(&doc).unwrap();
            let tree = usvg::Tree::from_data(svg.as_bytes(), &usvg::Options::default()).unwrap();
            let mut drawn = resvg::tiny_skia::Pixmap::new(200, 100).unwrap();
            resvg::render(
                &tree,
                resvg::tiny_skia::Transform::identity(),
                &mut drawn.as_mut(),
            );
            let page = chitrakar_render::render(&doc).unwrap();
            for (x, y) in [(100u32, 50u32), (170, 50), (170, 46), (20, 50), (20, 45)] {
                let want = (page.get(x, y).a * 255.0).round() as i32;
                let got = drawn.pixel(x, y).unwrap().alpha() as i32;
                assert!(
                    (got - want).abs() <= 4,
                    "at {x},{y} the file lets {got} through where the page lets {want} \
                     (alpha {alpha}, opacity {opacity})\n{svg}"
                );
            }
        }
    }

    /// A copy with a layer of its own in place of one of the original's
    /// exports what it *draws*, not the original again.
    ///
    /// Every copy this file had ever exported drew its original entire,
    /// so the branch that writes one could take the original's markup
    /// and be right every time. A copy that differs is the other half of
    /// what a copy is for — a badge used twice with a different mark on
    /// the second — and it came out as two identical badges, which is a
    /// wrong picture that reads as perfectly good SVG.
    #[test]
    fn a_copy_that_differs_exports_what_it_draws() {
        let doc = a_badge_and_a_copy_that_differs();
        let svg = export_svg(&doc).unwrap();
        let tree = usvg::Tree::from_data(svg.as_bytes(), &usvg::Options::default()).unwrap();
        let mut drawn = resvg::tiny_skia::Pixmap::new(60, 40).unwrap();
        drawn.fill(resvg::tiny_skia::Color::WHITE);
        resvg::render(
            &tree,
            resvg::tiny_skia::Transform::identity(),
            &mut drawn.as_mut(),
        );
        let ours = chitrakar_render::render(&doc).unwrap();
        let at = |x: usize, y: usize| &drawn.data()[(y * 60 + x) * 4..(y * 60 + x) * 4 + 3];

        // Inside every shape the two draw the same colour. Edges are
        // left out, since the two rasterizers antialias their own way.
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

        // And said in the plain way as well, since what went wrong here
        // was a whole layer and not a level of colour: the copy follows
        // the original for the mark it did not stand in for, draws its
        // own for the one it did, and its own is narrower than what it
        // replaced, so what the original's mark covers out there is
        // paper.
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
        assert_eq!(
            at(26, 24),
            &[255, 255, 255],
            "which is narrower than the mark it replaced"
        );
    }

    /// A page holding one of everything SVG is meant to carry live: a
    /// plain rect, a rounded one inside a half-opaque group, an ellipse
    /// wearing an inner stroke, a curved compound path with a hole, a
    /// gradient, a placed raster and a line of text.
    fn everything() -> Document {
        let mut doc = Document::new(120, 80, ColorMode::Rgb);
        // The page has a palette, and the plain rect reaches for it rather
        // than carrying a colour: an SVG has no palette to point at, so
        // what the reader draws is the proof that the name was resolved on
        // the way out. It is given a different colour to carry on purpose
        // — the palette is where the name is defined, and the rect's spot
        // check below is red.
        doc.apply(Command::SetSwatches {
            swatches: vec![chitrakar_doc::Swatch {
                name: "brand".into(),
                color: RED,
            }],
        })
        .unwrap();
        place(
            &mut doc,
            painted(
                "rect",
                VectorShape::Rect {
                    width: 40.0,
                    height: 30.0,
                    radius: 0.0,
                },
                BLUE.standing_for("brand"),
            ),
            [10.0, 10.0],
        );

        let mut ring = painted("ring", VectorShape::Ellipse { rx: 15.0, ry: 10.0 }, BLUE);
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
        place(&mut doc, ring, [60.0, 10.0]);

        place(
            &mut doc,
            painted(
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
                BLUE,
            ),
            [8.0, 45.0],
        );

        let group = place(&mut doc, Node::group("g"), [50.0, 45.0]);
        doc.apply(Command::SetOpacity {
            id: group,
            opacity: 0.5,
        })
        .unwrap();
        doc.apply(Command::AddNode {
            parent: group,
            index: 0,
            node: Box::new(painted(
                "round",
                VectorShape::Rect {
                    width: 20.0,
                    height: 20.0,
                    radius: 6.0,
                },
                RED,
            )),
        })
        .unwrap();

        let mut ramp = painted(
            "ramp",
            VectorShape::Rect {
                width: 24.0,
                height: 20.0,
                radius: 0.0,
            },
            RED,
        );
        if let NodeKind::Vector { gradient, .. } = &mut ramp.kind {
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
        place(&mut doc, ramp, [80.0, 45.0]);

        let res = doc.add_resource(2, 1, vec![0, 255, 0, 255, 0, 0, 0, 0]);
        let img = place(
            &mut doc,
            Node::raster(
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
                e: 4.0,
                f: 4.0,
                ..Default::default()
            },
        })
        .unwrap();

        // A line with ends and a corner of its own: squared off past its
        // last point and cut across where it turns, so export has to say
        // both — SVG takes flat ends and mitred corners as read, and a
        // reader drawing those instead would show up here.
        let mut elbow = painted(
            "elbow",
            VectorShape::Path {
                points: vec![[0.0, 0.0], [14.0, 0.0], [14.0, 20.0]],
                closed: false,
                smooth: false,
                handles: Vec::new(),
                subpaths: Vec::new(),
            },
            BLUE,
        );
        if let NodeKind::Vector { fill, stroke, .. } = &mut elbow.kind {
            *fill = None;
            *stroke = Some(chitrakar_doc::Stroke {
                color: BLUE,
                width: 6.0,
                widths: Vec::new(),
                dash: Vec::new(),
                dash_offset: 0.0,
                cap: chitrakar_doc::StrokeCap::Square,
                join: chitrakar_doc::StrokeJoin::Bevel,
                // A head at one end and nothing at the other, which is
                // what most arrows are.
                start_marker: chitrakar_doc::Marker::None,
                end_marker: chitrakar_doc::Marker::Arrow,
                miter: None,
                gradient: None,
                align: None,
            });
        }
        place(&mut doc, elbow, [98.0, 6.0]);

        // A broken line. Where it is on and where it is off is a thing
        // the reader draws, and a pattern exported with the wrong
        // lengths — or with the two the wrong way round — writes an SVG
        // that reads perfectly well and draws a different line. The gaps
        // are wide enough to land whole pixels in, so the witness can see
        // them rather than infer them.
        let mut broken = painted(
            "broken",
            VectorShape::Path {
                points: vec![[0.0, 0.0], [30.0, 0.0]],
                closed: false,
                smooth: false,
                handles: Vec::new(),
                subpaths: Vec::new(),
            },
            BLUE,
        );
        if let NodeKind::Vector { fill, stroke, .. } = &mut broken.kind {
            *fill = None;
            *stroke = Some(chitrakar_doc::Stroke {
                color: BLUE,
                width: 4.0,
                widths: Vec::new(),
                dash: vec![6.0, 4.0],
                dash_offset: 0.0,
                cap: chitrakar_doc::StrokeCap::Butt,
                join: Default::default(),
                start_marker: chitrakar_doc::Marker::None,
                end_marker: chitrakar_doc::Marker::None,
                miter: None,
                gradient: None,
                align: None,
            });
        }
        place(&mut doc, broken, [78.0, 38.0]);

        // A layer *held to* the one under it. SVG has no clipping to
        // another layer's alpha, so this travels as a mask made out of
        // the layer below — and whether that mask lands where the engine
        // puts the clip is a question about the picture, which reading
        // the markup back cannot answer. Hung off the base's corner so
        // the clip has something to cut.
        place(
            &mut doc,
            painted(
                "a base",
                VectorShape::Rect {
                    width: 20.0,
                    height: 18.0,
                    radius: 0.0,
                },
                chitrakar_color::AuthoredColor::Srgb {
                    r: 0.1,
                    g: 0.6,
                    b: 0.3,
                    a: 1.0,
                },
            ),
            [96.0, 56.0],
        );
        let held = place(
            &mut doc,
            painted(
                "held to it",
                VectorShape::Rect {
                    width: 20.0,
                    height: 18.0,
                    radius: 0.0,
                },
                chitrakar_color::AuthoredColor::Srgb {
                    r: 0.95,
                    g: 0.55,
                    b: 0.0,
                    a: 1.0,
                },
            ),
            [104.0, 50.0],
        );
        doc.apply(Command::SetClipped {
            id: held,
            clipped: true,
        })
        .unwrap();

        // A blur, inside a group so that what it softens is the group's
        // own two shapes and not the whole page. This is the one filter
        // SVG states in its own terms, and until now the exporter wrote
        // a comment for it like all the others — so a page exported with
        // a blur on it came out sharp, which is a wrong picture in a
        // file that reads perfectly well. Here the reader that is not us
        // is what says the two agree.
        {
            let root = doc.root();
            let at = doc.children_of(root).unwrap().len();
            doc.apply(Command::AddNode {
                parent: root,
                index: at,
                node: Box::new(chitrakar_doc::Node::group("softened")),
            })
            .unwrap();
            let group = doc.children_of(root).unwrap()[at];
            doc.apply(Command::SetTransform {
                id: group,
                transform: chitrakar_doc::Transform::translation(44.0, 16.0),
            })
            .unwrap();
            for (i, (w, h, x, y, c)) in [
                (12.0f32, 8.0f32, 0.0f32, 0.0f32, [0.9f32, 0.35, 0.1]),
                (10.0, 6.0, 4.0, 3.0, [0.15, 0.4, 0.85]),
            ]
            .into_iter()
            .enumerate()
            {
                doc.apply(Command::AddNode {
                    parent: group,
                    index: i,
                    node: Box::new(painted(
                        "patch",
                        VectorShape::Rect {
                            width: w,
                            height: h,
                            radius: 0.0,
                        },
                        chitrakar_color::AuthoredColor::Srgb {
                            r: c[0],
                            g: c[1],
                            b: c[2],
                            a: 1.0,
                        },
                    )),
                })
                .unwrap();
                let id = doc.children_of(group).unwrap()[i];
                doc.apply(Command::SetTransform {
                    id,
                    transform: chitrakar_doc::Transform::translation(x, y),
                })
                .unwrap();
            }
            doc.apply(Command::AddNode {
                parent: group,
                index: 2,
                node: Box::new(chitrakar_doc::Node::filter(
                    "soften",
                    chitrakar_doc::Filter::GaussianBlur { sigma: 2.0 },
                )),
            })
            .unwrap();
        }

        // A blended layer, which this page had never carried — and so
        // the sharpest instrument here, a reader that is not us drawing
        // the whole page, had never once checked that a blend mode
        // survives the export. Sixteen of them were pinned by reading
        // the markup back and by nothing else.
        //
        // Non-separable on purpose: Luminosity is a function of the
        // whole colour rather than of a channel and its opposite number,
        // which is different code here, a different name in the file and
        // a different path in whatever draws it. Laid well inside the
        // blue rect so that what it blends against is a flat colour and
        // no edge of either is in the reading.
        //
        // The engine takes a blend in the encoding a device shows — the
        // same place CSS and SVG take it — so the two have no excuse to
        // differ here beyond the antialiasing they already disagree
        // about at every edge.
        let lit = place(
            &mut doc,
            painted(
                "lit",
                VectorShape::Rect {
                    width: 22.0,
                    height: 8.0,
                    radius: 0.0,
                },
                chitrakar_color::AuthoredColor::Srgb {
                    r: 0.85,
                    g: 0.8,
                    b: 0.2,
                    a: 1.0,
                },
            ),
            [14.0, 30.0],
        );
        doc.apply(Command::SetBlendMode {
            id: lit,
            blend: chitrakar_doc::BlendMode::Luminosity,
        })
        .unwrap();

        let mut lettering = chitrakar_doc::TextSpec::new("Hi", 16.0, BLUE);
        // The second letter is set apart: another colour, so the page
        // exercises a block that is not all one ink.
        let mut run = chitrakar_doc::StyleRun::over(1, 2);
        run.fill = Some(RED);
        lettering.runs = vec![run];
        place(&mut doc, Node::text("t", lettering), [46.0, 66.0]);
        doc
    }

    /// The last word on export fidelity: an SVG consumer that is not us
    /// draws the page, and it has to come out the page the engine drew.
    /// This is the test that would have caught a stroke written where the
    /// engine does not put it, so it is worth more than any amount of
    /// reading the markup back.
    #[test]
    fn resvg_draws_the_same_page_the_engine_does() {
        let doc = everything();
        let svg = export_svg(&doc).unwrap();

        let mut opt = usvg::Options::default();
        opt.fontdb_mut()
            .load_font_data(include_bytes!("../../render/assets/DejaVuSans.ttf").to_vec());
        opt.font_family = "DejaVu Sans".to_string();
        let tree = usvg::Tree::from_data(svg.as_bytes(), &opt).unwrap();
        assert_eq!((tree.size().width(), tree.size().height()), (120.0, 80.0));

        // Onto paper, so what is compared is what a reader would see.
        let mut drawn = resvg::tiny_skia::Pixmap::new(120, 80).unwrap();
        drawn.fill(resvg::tiny_skia::Color::WHITE);
        resvg::render(
            &tree,
            resvg::tiny_skia::Transform::identity(),
            &mut drawn.as_mut(),
        );

        let ours = chitrakar_render::render(&doc).unwrap();
        let mut total = 0u64;
        let mut worst = (0u32, 0usize);
        let mut bad = 0usize;
        for (i, px) in ours.pixels.iter().enumerate() {
            let over = |v: f32| chitrakar_color::linear_to_srgb((v + 1.0 - px.a).clamp(0.0, 1.0));
            let want = [over(px.r), over(px.g), over(px.b)].map(|v| (v * 255.0).round() as i32);
            let got = &drawn.data()[i * 4..i * 4 + 3];
            let mut here = 0u32;
            for (c, w) in want.iter().enumerate() {
                here += (got[c] as i32 - w).unsigned_abs();
            }
            total += here as u64;
            if here > worst.0 {
                worst = (here, i);
            }
            if here > 120 {
                bad += 1;
            }
        }
        let mean = total as f64 / (ours.pixels.len() * 3) as f64;
        // The coarse net. Every diagonal edge on the page costs a little
        // of this, since the two rasterizers antialias one their own
        // way — so the number goes up as the page gains elements, and a
        // day when it has to be loosened to let an innocent addition
        // through is not a regression. It is not what catches a shape in
        // the wrong place: the interiors below are, and they sharpen as
        // the page grows rather than blunting.
        // The blurred patch on its own terms, and read before the page
        // mean below because it is the specific instrument and that one
        // is the coarse net: a blur that does not travel at all pushes
        // the page mean from 3.75 to 4.56, which is a hair over a
        // ceiling rather than an answer, where here it is 7.27 against
        // 15.76 — measured both ways round. So the loosening below cannot
        // quietly become a licence for the rest of the page: the
        // group at (44, 16) and the ground around it, held to six levels
        // where the page is held to four and a half.
        let mut soft = (0u64, 0u64);
        for y in 7..=34usize {
            for x in 35..=67usize {
                let i = y * 120 + x;
                let px = ours.pixels[i];
                let over =
                    |v: f32| chitrakar_color::linear_to_srgb((v + 1.0 - px.a).clamp(0.0, 1.0));
                let want = [over(px.r), over(px.g), over(px.b)].map(|v| (v * 255.0).round() as i32);
                let got = &drawn.data()[i * 4..i * 4 + 3];
                for (c, w) in want.iter().enumerate() {
                    soft.0 += (got[c] as i32 - w).unsigned_abs() as u64;
                    soft.1 += 1;
                }
            }
        }
        let softly = soft.0 as f64 / soft.1 as f64;
        assert!(
            softly < 9.0,
            "the softened patch is {softly:.2} channel levels from the engine's own"
        );
        // 3.5 until this page gained a blur, and the rise to 4.05 is
        // one region's and is understood to the last level. Both ends
        // approximate a gaussian by three box passes and neither does it
        // the same way — the spec runs two boxes of `d` and one of
        // `d + 1` where `d` is even, this renderer halves `d` and runs
        // three of `2r + 1` — and a reader may do a true gaussian
        // instead, which is a different *shape* at the same spread. So
        // the blurred patch lands about seven levels out on average, where
        // the rest of the page is inside one. That is the price of a
        // blur travelling at all, and it is a price worth paying: the
        // alternative, and what this exporter did until now, was to omit
        // the layer and write the page out sharp.
        assert!(
            mean < 4.5,
            "mean channel difference {mean:.2}; worst pixel {},{} off by {}",
            worst.1 % 120,
            worst.1 / 120,
            worst.0
        );

        // What is left over is edges: the glyph outlines each rasterizer
        // antialiases its own way, and the pixels where a half-opaque
        // layer meets paper, which the engine mixes in linear light and
        // every SVG consumer mixes in the encoding a device shows. A
        // shape drawn in the wrong place would put hundreds of pixels
        // here, not dozens, which is what this number is guarding.
        assert!(bad < 200, "{bad} pixels differ badly; worst {}", worst.0);

        // Spot checks, where a mean would hide a shape in the wrong place:
        // inside the rect, the ellipse's band and its middle, the hole in
        // the compound path, the half-opaque group, the image's two pixels.
        let at = |x: usize, y: usize| &drawn.data()[(y * 120 + x) * 4..(y * 120 + x) * 4 + 3];
        // Every layer's own interior, rather than a page-wide mean and a
        // handful of spots picked by hand.
        //
        // A mean is a poor instrument for this and gets worse: the
        // antialiasing on every diagonal edge costs it a little, so it
        // rises as the page gains elements and the threshold has to be
        // loosened to let innocent additions through — an audit that
        // catches less the more it is given to look at. What is *not*
        // allowed to differ is the inside of a shape, where neither
        // rasterizer has an edge to disagree about and neither has a
        // half-opaque layer to composite in a space of its own. So each
        // layer is drawn alone, its opaque interior found, and only the
        // points where the page shows that layer's own colour unmixed
        // are compared — which leaves out exactly the two things that
        // are allowed to differ, and grows rather than thins as the page
        // does.
        let ids: Vec<chitrakar_doc::NodeId> = doc
            .nodes()
            .map(|(id, _)| *id)
            .filter(|id| *id != doc.root())
            .collect();
        // One exception, and it is about the reader rather than the
        // export: a raster enlarged is resampled, and the two do not use
        // the same kernel — the engine takes one bilinear sample and
        // clamps at the last texel, where a reader may reach further and
        // pick up a neighbour. That reaches *past* the picture, since a
        // transparent texel enlarged lets a little of an opaque one
        // bleed into what is under it, so what has to be left out is
        // every point a raster covers rather than every point it paints.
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
                    let worst = (0..3)
                        .map(|c| (got[c] as i32 - want[c]).unsigned_abs())
                        .max()
                        .unwrap();
                    // Four levels of slack for the rounding either side
                    // of eight bits, and for the mask a clipped layer
                    // travels as, which the reader resamples.
                    if worst > 4 {
                        off.push((x, y, worst));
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
            "inside a shape the two draw the same colour: {} points off, first {:?}",
            off.len(),
            &off[..off.len().min(4)]
        );
        // And it looked at something: a filter that quietly stopped
        // finding interiors would pass this without reading a pixel.
        assert!(
            layers >= 6 && points >= 400,
            "the interiors of {layers} layers, {points} points, were compared"
        );

        assert_eq!(at(30, 25), &[255, 0, 0], "rect");
        // Inside the blended layer, where the mean would hide it. The
        // rect under it is red and the layer over it is a pale yellow,
        // and Luminosity keeps the red's hue and saturation at the
        // yellow's brightness — a pink, and one worth writing down
        // rather than deriving, because a reader that did not implement
        // the blend would put the yellow here and a reader that took it
        // in linear light would put a different pink.
        assert_eq!(at(25, 34), &[255, 164, 164], "the blend a reader draws");
        assert!(
            at(75, 8)[0] > 200 && at(75, 8)[2] < 60,
            "the ellipse's band lies outside its edge {:?}",
            at(75, 8)
        );
        assert!(
            at(75, 20)[2] > 200 && at(75, 20)[0] < 60,
            "and its middle the fill {:?}",
            at(75, 20)
        );
        assert_eq!(at(23, 60), &[255, 255, 255], "the hole shows paper");
        // The layer held to the one under it: orange where the two
        // overlap, the base's green where only the base is, and paper
        // where the held layer reaches past what holds it. The last of
        // those is the one that matters — a mask written over the wrong
        // box would leave the overhang showing, and a mean over a page
        // this busy would not say so.
        assert!(
            at(110, 62)[0] > 200 && at(110, 62)[2] < 60,
            "the held layer shows where the base does {:?}",
            at(110, 62)
        );
        assert!(
            at(100, 62)[1] > 120 && at(100, 62)[0] < 100,
            "and the base alone where it does not {:?}",
            at(100, 62)
        );
        assert_eq!(
            at(110, 52),
            &[255, 255, 255],
            "and nothing of it past the base's edge"
        );
        assert!(
            at(60, 55)[0] > 200 && at(60, 55)[1] > 100,
            "the group is half opaque over paper {:?}",
            at(60, 55)
        );
        assert!(
            at(6, 6)[1] > 200 && at(6, 6)[0] < 60,
            "image pixel {:?}",
            at(6, 6)
        );
        assert!(
            at(18, 6)[0] > 200 && at(18, 6)[2] > 200,
            "and its clear half shows paper, not the pixel beside it {:?}",
            at(18, 6)
        );
        assert!(
            at(112, 28)[2] > 200 && at(112, 28)[0] < 60,
            "the line is squared off past its last point {:?}",
            at(112, 28)
        );
        assert_eq!(at(112, 31), &[255, 255, 255], "and stops there");
        // The broken line, read along its whole length: six on and four
        // off from x=78, over and over. A pattern exported with the two
        // lengths the wrong way round, in the wrong units, or starting at
        // the wrong phase draws a line that is on where this one is off,
        // and every one of those writes an SVG that reads perfectly well.
        // Pixels straddling a boundary are skipped rather than guessed at.
        let phase = |edge: f32| (edge - 78.0).rem_euclid(10.0) < 6.0;
        let mut on_seen = 0;
        let mut off_seen = 0;
        for x in 78..108usize {
            let (left, right) = (phase(x as f32), phase(x as f32 + 1.0));
            if left != right {
                continue;
            }
            let px = at(x, 38);
            let inked = px[2] > 200 && px[0] < 60;
            assert_eq!(
                inked,
                left,
                "the broken line is {} at {x} ({px:?})",
                if left { "on" } else { "off" }
            );
            if left {
                on_seen += 1;
            } else {
                off_seen += 1;
            }
        }
        assert!(
            on_seen >= 9 && off_seen >= 6,
            "the line was actually read along ({on_seen} on, {off_seen} off)"
        );
        assert_eq!(
            at(114, 3),
            &[255, 255, 255],
            "its corner is cut across, not carried out to a point"
        );
        // The head at the line's far end: inside it, and outside it but
        // within the box it lies in, which is what says a head that had
        // travelled the wrong size or the wrong way round would fail.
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

        // Text is the one thing a mean would forgive being a line off:
        // the glyphs are small and their edges differ anyway. So the ink
        // in the corner the word sits in is boxed in both pictures, and
        // the boxes have to be the same to within a pixel — which is
        // what says the baseline travelled.
        let box_of = |ink: &dyn Fn(usize, usize) -> bool| {
            let (mut lo, mut hi) = ([usize::MAX; 2], [0usize; 2]);
            for y in 66..80 {
                for x in 40..120 {
                    if ink(x, y) {
                        lo = [lo[0].min(x), lo[1].min(y)];
                        hi = [hi[0].max(x), hi[1].max(y)];
                    }
                }
            }
            (lo, hi)
        };
        // The letter set apart by a style run is red on both sides: a
        // mean over a two-letter word would forgive one of them being
        // the wrong colour, and that is the thing being checked.
        let reddest = |ink: &dyn Fn(usize, usize) -> [i32; 3]| {
            (66..80)
                .flat_map(|y| (40..120).map(move |x| (x, y)))
                .filter(|&(x, y)| {
                    let p = ink(x, y);
                    p[0] > 128 && p[2] < 128
                })
                .count()
        };
        let theirs_red = reddest(&|x, y| {
            let p = at(x, y);
            [p[0] as i32, p[1] as i32, p[2] as i32]
        });
        let ours_red = reddest(&|x, y| {
            let px = ours.pixels[y * 120 + x];
            let over = |v: f32| chitrakar_color::linear_to_srgb((v + 1.0 - px.a).clamp(0.0, 1.0));
            [over(px.r), over(px.g), over(px.b)].map(|v| (v * 255.0).round() as i32)
        });
        // How many pixels count is a matter of how each rasterizer
        // antialiases a small letter, so what is held is that both drew
        // the letter red at all — the block's blue would give neither.
        assert!(
            ours_red >= 4 && theirs_red >= 4,
            "the run's letter is red in both: {ours_red} here, {theirs_red} there"
        );

        let theirs = box_of(&|x, y| at(x, y)[0] < 200);
        assert!(
            theirs.1[0] > theirs.0[0],
            "there is a word to box: {theirs:?}"
        );
        let ours_ink = box_of(&|x, y| {
            let px = ours.pixels[y * 120 + x];
            let over = |v: f32| chitrakar_color::linear_to_srgb((v + 1.0 - px.a).clamp(0.0, 1.0));
            over(px.r) * 255.0 < 200.0
        });
        for k in 0..2 {
            assert!(
                theirs.0[k].abs_diff(ours_ink.0[k]) <= 1
                    && theirs.1[k].abs_diff(ours_ink.1[k]) <= 1,
                "the word sits in {ours_ink:?} here and {theirs:?} there"
            );
        }
    }

    /// SVG has no angular gradient, so a shape filled with one keeps its
    /// outline and is filled by a pattern holding one picture of the
    /// gradient over its box — which, in the box's own units, is the same
    /// picture stretched to any box. A reader paints the inside as the
    /// engine does, a turn's worth round, the outline stays a shape and
    /// nothing is painted past it.
    #[test]
    fn an_angular_gradient_goes_as_a_picture_inside_its_shape() {
        let mut doc = Document::new(80, 60, chitrakar_color::ColorMode::Rgb);
        let mut node =
            chitrakar_doc::Node::vector("dial", VectorShape::Ellipse { rx: 30.0, ry: 20.0 });
        let stop = |offset: f32, r: f32, g: f32, b: f32| chitrakar_doc::GradientStop {
            offset,
            color: AuthoredColor::Srgb { r, g, b, a: 1.0 },
        };
        if let NodeKind::Vector { gradient, .. } = &mut node.kind {
            *gradient = Some(chitrakar_doc::Gradient::Conic {
                center: [0.5, 0.5],
                angle: 0.0,
                stops: vec![stop(0.0, 0.9, 0.1, 0.1), stop(1.0, 0.1, 0.2, 0.9)],
            });
        }
        node.transform = chitrakar_doc::Transform::translation(10.0, 10.0);
        let root = doc.root();
        doc.apply(chitrakar_doc::Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(node),
        })
        .unwrap();
        let svg = export_svg(&doc).unwrap();
        assert!(
            svg.contains("<pattern") && svg.contains("<ellipse"),
            "{svg}"
        );
        // Drawn at the shape's own size, 60 by 40, not one size for all.
        let data = svg
            .split("base64,")
            .nth(1)
            .unwrap()
            .split('"')
            .next()
            .unwrap();
        let png = crate::decode(&crate::svg_import::unbase64_for_tests(data).unwrap()).unwrap();
        assert_eq!((png.width, png.height), (60, 40));
        let theirs = resvg_pixels(&doc);
        let ours = chitrakar_render::render(&doc).unwrap();
        let w = 80usize;
        // Just past the seam (right of the centre, a little below), half
        // way round (left), and just before the seam (a little above).
        for (x, y) in [(60usize, 42usize), (20, 40), (60, 37), (40, 52), (40, 18)] {
            let o = ours.get(x as u32, y as u32).to_srgb8();
            let t = &theirs[(y * w + x) * 4..(y * w + x) * 4 + 4];
            for c in 0..4 {
                assert!(
                    o[c].abs_diff(t[c]) <= 8,
                    "at ({x}, {y}) the engine {o:?}, a reader {t:?}"
                );
            }
        }
        assert_eq!(theirs[(5 * w + 5) * 4 + 3], 0, "nothing past the shape");
    }

    /// A justified block leaves with each line started at the left edge
    /// and the gap after each of its spaces said as `word-spacing`, and
    /// a reader sets it where the engine does: the right edge of every
    /// spread line inked in the same column.
    #[test]
    fn a_justified_block_leaves_as_the_engine_sets_it() {
        let mut doc = Document::new(200, 120, ColorMode::Rgb);
        let root = doc.root();
        let mut spec = chitrakar_doc::TextSpec::new(
            "The quick brown fox jumps over the lazy dog\nend",
            18.0,
            RED,
        );
        spec.align = chitrakar_doc::TextAlign::Justify;
        spec.width = 150.0;
        let mut node = Node::text("t", spec.clone());
        node.transform = chitrakar_doc::Transform::translation(20.0, 10.0);
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(node),
        })
        .unwrap();
        let svg = export_svg(&doc).unwrap();
        let set = chitrakar_render::text::set(&spec);
        let spread = set.lines.iter().filter(|l| l.gap > 0.0).count();
        assert!(spread >= 2, "lines to spread: {spread}");
        assert_eq!(
            svg.matches("word-spacing=").count(),
            spread,
            "one word-spacing a spread line: {svg}"
        );
        let theirs = resvg_alpha(&doc);
        let ours = chitrakar_render::render(&doc).unwrap();
        let w = doc.meta.width as usize;
        for (k, line) in set.lines.iter().enumerate() {
            let y0 = (10.0 + k as f32 * set.step).ceil() as usize;
            let y1 = (10.0 + (k + 1) as f32 * set.step).floor() as usize;
            let rightmost = |a: &dyn Fn(usize) -> f32| {
                (0..w)
                    .rev()
                    .find(|&x| (y0..y1).any(|y| a(y * w + x) > 0.5))
                    .unwrap_or(0)
            };
            let (e, r) = (rightmost(&|i| ours.pixels[i].a), rightmost(&|i| theirs[i]));
            assert!(
                e.abs_diff(r) <= 1,
                "line {k} ({:?}) ends at {e} on the page and {r} in a reader",
                line.text
            );
        }
    }

    /// A run raised or lowered leaves as `baseline-shift`, and a reader
    /// inks it where the engine does: the top of a superscript and the
    /// bottom of a subscript in the same rows, give or take one.
    #[test]
    fn a_raised_run_leaves_as_the_engine_sets_it() {
        for shift in [0.4f32, -0.3] {
            let mut doc = Document::new(160, 90, ColorMode::Rgb);
            let root = doc.root();
            let mut spec = chitrakar_doc::TextSpec::new("x2", 30.0, RED);
            let mut run = chitrakar_doc::StyleRun::over(1, 2);
            run.size = Some(20.0);
            run.baseline = Some(shift);
            spec.runs = vec![run];
            let mut node = Node::text("t", spec);
            node.transform = chitrakar_doc::Transform::translation(20.0, 15.0);
            doc.apply(Command::AddNode {
                parent: root,
                index: 0,
                node: Box::new(node),
            })
            .unwrap();
            let svg = export_svg(&doc).unwrap();
            assert!(svg.contains("baseline-shift="), "{svg}");
            let theirs = resvg_alpha(&doc);
            let ours = chitrakar_render::render(&doc).unwrap();
            let w = doc.meta.width as usize;
            // The "2" is right of the middle of the block; its rows.
            let rows = |a: &dyn Fn(usize) -> f32| -> (usize, usize) {
                let inked: Vec<usize> = (0..90)
                    .filter(|&y| (40..100).any(|x| a(y * w + x) > 0.5))
                    .collect();
                (inked[0], *inked.last().unwrap())
            };
            let (e, r) = (rows(&|i| ours.pixels[i].a), rows(&|i| theirs[i]));
            assert!(
                e.0.abs_diff(r.0) <= 1 && e.1.abs_diff(r.1) <= 1,
                "shifted {shift}: the engine inks rows {e:?}, a reader {r:?}"
            );
        }
        // A list item whose text is all raised keeps its bullet on the
        // line: the marker takes the look of where its paragraph begins
        // and not its shift (seed 36 drew it raised in every reader).
        let mut doc = Document::new(160, 90, ColorMode::Rgb);
        let root = doc.root();
        let mut spec = chitrakar_doc::TextSpec::new("Ab", 30.0, RED);
        spec.list = chitrakar_doc::TextList::Bullet;
        let mut run = chitrakar_doc::StyleRun::over(0, 2);
        run.baseline = Some(0.33);
        spec.runs = vec![run];
        let mut node = Node::text("t", spec);
        node.transform = chitrakar_doc::Transform::translation(20.0, 15.0);
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(node),
        })
        .unwrap();
        let svg = export_svg(&doc).unwrap();
        assert_eq!(
            svg.matches("baseline-shift=").count(),
            1,
            "the text's, not the marker's: {svg}"
        );
        let theirs = resvg_alpha(&doc);
        let ours = chitrakar_render::render(&doc).unwrap();
        let w = doc.meta.width as usize;
        // The bullet is the ink in the first columns of the block.
        let rows = |a: &dyn Fn(usize) -> f32| -> Vec<usize> {
            (0..90)
                .filter(|&y| (20..34).any(|x| a(y * w + x) > 0.5))
                .collect()
        };
        let (e, r) = (rows(&|i| ours.pixels[i].a), rows(&|i| theirs[i]));
        assert!(
            e[0].abs_diff(r[0]) <= 1 && e.last().unwrap().abs_diff(*r.last().unwrap()) <= 1,
            "the bullet: the engine inks rows {e:?}, a reader {r:?}"
        );
    }

    /// A list leaves with each marker on its item's first baseline, where
    /// the engine sets it, and every line of the items in the engine's
    /// column: a reader inks the marker and the text where the page does,
    /// numbers ending together.
    #[test]
    fn a_list_leaves_as_the_engine_sets_it() {
        for list in [
            chitrakar_doc::TextList::Bullet,
            chitrakar_doc::TextList::Numbered,
        ] {
            let mut doc = Document::new(200, 300, ColorMode::Rgb);
            let root = doc.root();
            let text: Vec<String> = (1..=11).map(|n| format!("item {n}")).collect();
            let mut spec = chitrakar_doc::TextSpec::new(text.join("\n"), 18.0, RED);
            spec.list = list;
            let mut node = Node::text("t", spec.clone());
            node.transform = chitrakar_doc::Transform::translation(10.0, 5.0);
            doc.apply(Command::AddNode {
                parent: root,
                index: 0,
                node: Box::new(node),
            })
            .unwrap();
            let svg = export_svg(&doc).unwrap();
            let set = chitrakar_render::text::set(&spec);
            for line in &set.lines {
                let mark = line.marker.as_ref().unwrap();
                assert!(
                    svg.contains(&format!(">{}</tspan>", escape_xml(&mark.text))),
                    "{} is written: {svg}",
                    mark.text
                );
            }
            let theirs = resvg_alpha(&doc);
            let ours = chitrakar_render::render(&doc).unwrap();
            let w = doc.meta.width as usize;
            for (k, line) in set.lines.iter().enumerate() {
                let y0 = (5.0 + line.top).ceil() as usize;
                let y1 = (5.0 + line.top + set.step).floor() as usize;
                let edge = |a: &dyn Fn(usize) -> f32, from: usize, to: usize, left: bool| {
                    let xs: Vec<usize> = (from..to).collect();
                    let mut it: Box<dyn Iterator<Item = &usize>> = if left {
                        Box::new(xs.iter())
                    } else {
                        Box::new(xs.iter().rev())
                    };
                    it.find(|&&x| (y0..y1).any(|y| a(y * w + x) > 0.5))
                        .copied()
                        .unwrap_or(0)
                };
                // The marker's ink: from the block's edge to where the
                // text starts; the text's: from there on.
                let split = (10.0 + line.x - 1.0) as usize;
                for (from, to) in [(0, split), (split, w)] {
                    for left in [true, false] {
                        let e = edge(&|i| ours.pixels[i].a, from, to, left);
                        let r = edge(&|i| theirs[i], from, to, left);
                        assert!(
                            e.abs_diff(r) <= 1,
                            "{list:?} line {k}: the engine inks to {e}, a reader to {r} ({from}..{to}, from the {})",
                            if left { "left" } else { "right" }
                        );
                    }
                }
            }
        }
    }

    /// The space after a paragraph leaves as where the next line's
    /// baseline is, and a reader starts the second paragraph's ink in
    /// the row the engine does.
    #[test]
    fn paragraph_spacing_leaves_as_the_engine_sets_it() {
        let mut doc = Document::new(120, 120, ColorMode::Rgb);
        let root = doc.root();
        let mut spec = chitrakar_doc::TextSpec::new("Top\nLow", 20.0, RED);
        spec.paragraph_spacing = 1.2;
        let mut node = Node::text("t", spec.clone());
        node.transform = chitrakar_doc::Transform::translation(10.0, 5.0);
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(node),
        })
        .unwrap();
        let theirs = resvg_alpha(&doc);
        let ours = chitrakar_render::render(&doc).unwrap();
        let w = doc.meta.width as usize;
        let set = chitrakar_render::text::set(&spec);
        // The first inked row below the first line's band.
        let below = (5.0 + set.lines[0].top + set.step).ceil() as usize;
        let first = |a: &dyn Fn(usize) -> f32| {
            (below..doc.meta.height as usize)
                .find(|&y| (0..w).any(|x| a(y * w + x) > 0.5))
                .unwrap_or(0)
        };
        let (e, r) = (first(&|i| ours.pixels[i].a), first(&|i| theirs[i]));
        assert!(
            e > below + 20 && e.abs_diff(r) <= 1,
            "the second paragraph starts at row {e} on the page and {r} in a reader"
        );
    }

    /// A run set at its own size leaves with that size on its piece, and
    /// a reader draws the line the engine does: the big letters as tall,
    /// the small ones on the same baseline, the line ending in the same
    /// column.
    #[test]
    fn a_run_at_its_own_size_leaves_as_the_engine_sets_it() {
        let mut doc = Document::new(200, 80, ColorMode::Rgb);
        let root = doc.root();
        let mut spec = chitrakar_doc::TextSpec::new("Big word", 18.0, RED);
        let mut run = chitrakar_doc::StyleRun::over(0, 3);
        run.size = Some(40.0);
        spec.runs = vec![run];
        let mut node = Node::text("t", spec.clone());
        node.transform = chitrakar_doc::Transform::translation(8.0, 6.0);
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(node),
        })
        .unwrap();
        let svg = export_svg(&doc).unwrap();
        assert!(
            svg.contains(r#"font-size=""#) && svg.matches("font-size=").count() >= 2,
            "{svg}"
        );
        let theirs = resvg_alpha(&doc);
        let ours = chitrakar_render::render(&doc).unwrap();
        let (w, h) = (doc.meta.width as usize, doc.meta.height as usize);
        let inked = |a: &dyn Fn(usize) -> f32, x: usize, y: usize| a(y * w + x) > 0.5;
        let edges = |a: &dyn Fn(usize) -> f32| {
            let top = (0..h)
                .find(|&y| (0..w).any(|x| inked(a, x, y)))
                .unwrap_or(0);
            let bottom = (0..h)
                .rev()
                .find(|&y| (0..w).any(|x| inked(a, x, y)))
                .unwrap_or(0);
            let right = (0..w)
                .rev()
                .find(|&x| (0..h).any(|y| inked(a, x, y)))
                .unwrap_or(0);
            (top, bottom, right)
        };
        let (e, r) = (edges(&|i| ours.pixels[i].a), edges(&|i| theirs[i]));
        assert!(
            e.0.abs_diff(r.0) <= 1 && e.1.abs_diff(r.1) <= 1 && e.2.abs_diff(r.2) <= 1,
            "top, foot and right edge: the engine {e:?}, a reader {r:?}"
        );
    }

    /// A font named after its file can hold "&" and quotes: the SVG is
    /// still XML, and the name still names the face carried with it.
    #[test]
    fn a_font_name_with_markup_in_it_leaves_the_svg_whole() {
        let mut doc = Document::new(200, 60, ColorMode::Rgb);
        let root = doc.root();
        let mut spec = chitrakar_doc::TextSpec::new(
            "Hi",
            20.0,
            chitrakar_color::AuthoredColor::Srgb {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 1.0,
            },
        );
        spec.font = r#"Tom & "Jerry" <1>"#.to_string();
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(chitrakar_doc::Node::text("Words", spec)),
        })
        .unwrap();
        let svg = export_svg(&doc).unwrap();
        roxmltree::Document::parse(&svg).unwrap_or_else(|e| panic!("{e}\n{svg}"));
        assert!(svg.contains("Tom &amp;"), "{svg}");
    }

    /// An outline and an inner shadow on a layer clipped to a faded one are
    /// read from as much of it as that lets through, as the page reads them:
    /// taken by the layer's own opacity, there was no outline at all.
    #[test]
    fn effects_on_a_layer_held_to_a_faded_one_go_out_as_the_page_has_them() {
        let ink = |r: f32| chitrakar_color::AuthoredColor::Srgb {
            r,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        };
        let rect = |w: f32, h: f32| VectorShape::Rect {
            width: w,
            height: h,
            radius: 0.0,
        };
        for effect in [
            chitrakar_doc::Effect::Outline {
                width: 6.0,
                color: ink(0.0),
                opacity: 1.0,
            },
            chitrakar_doc::Effect::InnerShadow {
                dx: 4.0,
                dy: 4.0,
                blur: 2.0,
                spread: 0.0,
                color: ink(0.0),
                opacity: 1.0,
            },
        ] {
            let mut doc = Document::new(140, 110, ColorMode::Rgb);
            let root = doc.root();
            for (i, (shape, opacity)) in [(rect(140.0, 110.0), 0.4), (rect(40.0, 40.0), 1.0)]
                .into_iter()
                .enumerate()
            {
                let mut n = Node::vector("n", shape);
                if let NodeKind::Vector { fill, .. } = &mut n.kind {
                    *fill = Some(ink(1.0));
                }
                n.opacity = opacity;
                if i == 1 {
                    n.clipped = true;
                    n.transform = Transform::translation(40.0, 30.0);
                    n.effects = vec![effect.clone()];
                }
                doc.apply(Command::AddNode {
                    parent: root,
                    index: i,
                    node: Box::new(n),
                })
                .unwrap();
            }
            let page = chitrakar_render::render(&doc).unwrap();
            let read = resvg_pixels(&doc);
            // By what each covers. (Not where the outline lies under the
            // see-through card, which the page cuts to the base apart.)
            for (x, y) in [(37usize, 50usize), (41, 50), (60, 50), (20, 50)] {
                if x > 39 && matches!(effect, chitrakar_doc::Effect::Outline { .. }) {
                    continue;
                }
                let a = page.get(x as u32, y as u32).a;
                let b = read[(y * 140 + x) * 4 + 3] as f32 / 255.0;
                // (A shade laid over what is see-through adds to its cover in
                // a filter, which it does not on the page.)
                let near = if x == 41 { 0.11 } else { 0.06 };
                assert!(
                    (a - b).abs() < near,
                    "{effect:?} at {x},{y}: {a} against {b}"
                );
            }
            if matches!(effect, chitrakar_doc::Effect::Outline { .. }) {
                // (With its base, as faded as that and no more.)
                let a = read[(50 * 140 + 37) * 4 + 3] as f32 / 255.0;
                assert!((a - 0.4).abs() < 0.02, "outlined over its base: {a}");
            }
        }
    }

    /// A glow inside a layer held to one that fades at its end stays at the
    /// edges the layer has: it lay all through the fade.
    #[test]
    fn a_glow_inside_what_is_held_to_a_fading_layer_stays_at_its_edges() {
        let ink = |r: f32, b: f32| chitrakar_color::AuthoredColor::Srgb {
            r,
            g: 0.0,
            b,
            a: 1.0,
        };
        for from in [150.0, 100.0, 0.0] {
            let mut doc = Document::new(220, 120, ColorMode::Rgb);
            let root = doc.root();
            for i in 0..2 {
                let mut n = Node::vector(
                    "n",
                    VectorShape::Rect {
                        width: if i == 0 { 200.0 } else { 220.0 },
                        height: if i == 0 { 100.0 } else { 120.0 },
                        radius: 0.0,
                    },
                );
                if let NodeKind::Vector { fill, .. } = &mut n.kind {
                    *fill = Some(ink(0.0, 1.0));
                }
                if i == 0 {
                    n.transform = Transform::translation(10.0, 10.0);
                    n.mask = Some(chitrakar_doc::Mask {
                        kind: chitrakar_doc::MaskKind::Gradient {
                            radial: false,
                            from: [10.0 + from, 0.0],
                            to: [210.0, 0.0],
                        },
                        invert: false,
                        feather: 0.0,
                    });
                } else {
                    n.clipped = true;
                    n.effects = vec![chitrakar_doc::Effect::InnerShadow {
                        dx: 0.0,
                        dy: 0.0,
                        blur: 6.0,
                        spread: 0.0,
                        color: ink(1.0, 0.0),
                        opacity: 1.0,
                    }];
                }
                doc.apply(Command::AddNode {
                    parent: root,
                    index: i,
                    node: Box::new(n),
                })
                .unwrap();
            }
            let page = chitrakar_render::render(&doc).unwrap();
            let read = resvg_pixels(&doc);
            // (Along the fade's own edge it is fainter on the page.)
            for (x, y) in [(60usize, 12usize), (60, 60), (180, 60), (190, 60)] {
                let on = page.get(x as u32, y as u32);
                let share = on.r / (on.r + on.b).max(1e-3);
                let at = (y * 220 + x) * 4;
                let linear = |v: u8| chitrakar_color::srgb_to_linear(v as f32 / 255.0);
                let (r, b) = (linear(read[at]), linear(read[at + 2]));
                let theirs = r / (r + b).max(1e-3);
                assert!(
                    (share - theirs).abs() < 0.08,
                    "fading from {from}, at {x},{y}: {share} against {theirs}"
                );
            }
        }
    }

    /// A tab ends the stretch before it, as on the page: said by a mark
    /// either side where a line has letters read right to left, and by
    /// nothing where it has none.
    #[test]
    fn a_tab_beside_hebrew_keeps_the_order() {
        let ink = chitrakar_color::AuthoredColor::Srgb {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        };
        let out = |text: &str| {
            let mut doc = Document::new(400, 100, ColorMode::Rgb);
            let root = doc.root();
            doc.apply(Command::AddNode {
                parent: root,
                index: 0,
                node: Box::new(Node::text(
                    "t",
                    chitrakar_doc::TextSpec::new(text, 32.0, ink.clone()),
                )),
            })
            .unwrap();
            export_svg(&doc).unwrap()
        };
        assert!(out("Room שלום\t50 euro").contains("שלום\u{200E}\t\u{200E}50"));
        // (What is after it starts its column, said where; the tab stays, for
        // whoever copies the words.)
        let plain = out("Room\t50 euro");
        assert!(plain.contains("Room\t</tspan>"), "{plain}");
        assert!(plain.contains(">50 euro<") && !plain.contains('\u{200E}'));
    }

    /// A line whose paragraph starts in Hebrew is ordered right to left
    /// by a reader of its SVG as on the page: told nothing, a reader laid
    /// "שלום abc 2026" out left to right, the Hebrew on the left.
    #[test]
    fn a_right_to_left_line_reads_the_same_in_its_svg() {
        for text in ["שלום abc 2026", "abc שלום def"] {
            let mut doc = Document::new(420, 70, ColorMode::Rgb);
            let root = doc.root();
            let mut node = chitrakar_doc::Node::text(
                "Words",
                chitrakar_doc::TextSpec::new(
                    text,
                    40.0,
                    chitrakar_color::AuthoredColor::Srgb {
                        r: 0.0,
                        g: 0.0,
                        b: 0.0,
                        a: 1.0,
                    },
                ),
            );
            node.transform = chitrakar_doc::Transform::translation(10.0, 10.0);
            doc.apply(Command::AddNode {
                parent: root,
                index: 0,
                node: Box::new(node),
            })
            .unwrap();
            let ours = chitrakar_render::render(&doc).unwrap();
            let theirs = resvg_alpha(&doc);
            // Ink by column, in bands of twenty: where along the line the
            // letters stand.
            let w = doc.meta.width as usize;
            let bands = |alpha: &dyn Fn(usize, usize) -> f32| -> Vec<f32> {
                (0..w / 20)
                    .map(|b| {
                        (b * 20..b * 20 + 20)
                            .flat_map(|x| (0..70).map(move |y| (x, y)))
                            .map(|(x, y)| alpha(x, y))
                            .sum()
                    })
                    .collect()
            };
            let a = bands(&|x, y| ours.get(x as u32, y as u32).a);
            let b = bands(&|x, y| theirs[y * w + x]);
            let off: f32 = a.iter().zip(&b).map(|(p, q)| (p - q).abs()).sum();
            let all: f32 = a.iter().sum();
            assert!(
                off < all * 0.15,
                "{text}: {off} of {all} stands elsewhere\n{a:?}\n{b:?}"
            );
        }
    }

    /// What a reader that is not us covers, pixel by pixel, when it
    /// draws the page's SVG onto nothing.
    fn resvg_alpha(doc: &Document) -> Vec<f32> {
        resvg_pixels(doc)
            .chunks(4)
            .map(|p| p[3] as f32 / 255.0)
            .collect()
    }

    /// A line painted with a gradient is in the file what it is on the page,
    /// drawn by a reader that is not ours.
    #[test]
    fn a_lines_gradient_is_the_pages_in_an_svg() {
        let doc = chitrakar_doc::fixture::ramped_lines();
        let theirs = resvg_pixels(&doc);
        let ours = chitrakar_render::render(&doc).unwrap();
        for shape in 0..6usize {
            for line in 0..6usize {
                let (mut sum, mut far) = (0i32, 0);
                for y in shape * 80..shape * 80 + 80 {
                    for x in line * 80..line * 80 + 80 {
                        let k = y * 480 + x;
                        let p = ours.pixels[k];
                        let a = p.a.clamp(0.0, 1.0);
                        let own = [p.r, p.g, p.b].map(|v| {
                            let v = (v / a.max(1e-6)).clamp(0.0, 1.0);
                            (chitrakar_color::linear_to_srgb(v) * a * 255.0).round() as i32
                        });
                        let off = (0..3)
                            .map(|q| (own[q] - i32::from(theirs[k * 4 + q])).abs())
                            .max()
                            .unwrap();
                        sum += off;
                        far += usize::from(off > 48);
                    }
                }
                let mean = sum as f32 / 6400.0;
                // (An edge is mixed in light on the page, and as shown there.)
                assert!(
                    mean < 2.5 && far < 60,
                    "shape {shape}, line {line}: {mean} on the whole, {far} far off"
                );
            }
        }
    }

    /// The same page as a reader draws it: premultiplied eight-bit RGBA.
    fn resvg_pixels(doc: &Document) -> Vec<u8> {
        let svg = export_svg(doc).unwrap();
        let mut opt = usvg::Options::default();
        opt.fontdb_mut()
            .load_font_data(include_bytes!("../../render/assets/DejaVuSans.ttf").to_vec());
        opt.font_family = "DejaVu Sans".to_string();
        let tree = usvg::Tree::from_data(svg.as_bytes(), &opt).unwrap();
        let mut drawn = resvg::tiny_skia::Pixmap::new(doc.meta.width, doc.meta.height).unwrap();
        resvg::render(
            &tree,
            resvg::tiny_skia::Transform::identity(),
            &mut drawn.as_mut(),
        );
        drawn.data().to_vec()
    }

    /// A page nobody wrote, with what an SVG says only approximately left
    /// out of both sides, so what is compared is what it can say exactly:
    ///
    /// - text on a closed guide, which SVG cannot wrap past the guide's
    ///   start, and a synthesized italic or bold, which a reader does not
    ///   synthesize (DejaVu has neither of its own);
    /// - an outline, which SVG grows by a box and the engine by a true
    ///   distance, so a reader's is square at a turned corner;
    /// - a filter layer that does not travel — everything but a plain
    ///   blur is written as a comment;
    /// - and the ground, so that what a page covers is not everywhere.
    fn sayable(seed: u64) -> Document {
        let mut doc = chitrakar_doc::fixture::page(seed);
        let page = doc.clone();
        let hidden: Vec<NodeId> = page
            .nodes()
            .filter(|(id, n)| {
                let closed_guide = matches!(
                    &n.kind,
                    NodeKind::Text(t) if matches!(
                        t.along,
                        Some(VectorShape::Ellipse { .. })
                            | Some(VectorShape::Rect { .. })
                            | Some(VectorShape::Path { closed: true, .. })
                    )
                );
                n.name == "ground"
                    || closed_guide
                    || (matches!(n.kind, NodeKind::Filter(_)) && softening(&page, **id).is_none())
            })
            .map(|(id, _)| *id)
            .collect();
        for id in hidden {
            doc.apply(Command::SetVisible { id, visible: false })
                .unwrap();
        }
        for (id, n) in page.nodes() {
            if let NodeKind::Text(t) = &n.kind {
                let mut t = t.clone();
                t.italic = false;
                t.bold = false;
                for r in &mut t.runs {
                    r.italic = None;
                    r.bold = None;
                }
                doc.apply(Command::SetKind {
                    id: *id,
                    kind: Box::new(NodeKind::Text(t)),
                })
                .unwrap();
            }
            let outline =
                |e: &chitrakar_doc::Effect| matches!(e, chitrakar_doc::Effect::Outline { .. });
            // And a blur is at least the 1.41 pixels one always was here
            // before a blur spread by its sigma: resvg moves a shadow by
            // whole pixels, and blurs by less than two with a recursive
            // filter that is rough under one, and a sharp shadow showed
            // both. (A browser draws those as the page does.)
            let scale = chitrakar_render::ancestor_space(&page, *id)
                .max_scale()
                .max(1e-6);
            let least = std::f32::consts::SQRT_2 / scale;
            let effects: Vec<_> = n
                .effects
                .iter()
                .filter(|e| !outline(e))
                .cloned()
                .map(|mut e| {
                    if let chitrakar_doc::Effect::DropShadow { blur, .. }
                    | chitrakar_doc::Effect::InnerShadow { blur, .. }
                    | chitrakar_doc::Effect::Blur { sigma: blur } = &mut e
                    {
                        *blur = blur.max(least);
                    }
                    e
                })
                .collect();
            if effects != n.effects {
                doc.apply(Command::SetEffects { id: *id, effects }).unwrap();
            }
        }
        doc
    }

    /// A reader draws the pages nobody wrote covering what the engine
    /// covers.
    ///
    /// Coverage, not colour: the engine composites in linear light and
    /// every SVG consumer in the encoding a device shows, which moves
    /// every half-opaque colour (see PLAN §0) — but how much of a pixel is
    /// covered is `as + ab(1 - as)` in either, so it is a question with
    /// one answer. The witness above asks it of one page somebody wrote;
    /// this asks it of eight hundred nobody did, and the first time it
    /// was asked half of them disagreed. Among what that found:
    /// every effect was left out of every SVG; every smooth path went out
    /// as a polygon; a path that crossed itself was filled where the page
    /// has a hole; an arrowhead was put on a closed shape; a layer held to
    /// an empty group, to a copy of one, to a hidden layer or to a clone
    /// layer was confined wrongly or not at all; a copy of a held layer
    /// carried the original's hold to its own place; a group holding an
    /// adjustment lost its mask; an upright frame was cut at its exact
    /// box where the page rounds it to whole pixels; every exported
    /// picture off the page's pixel grid was smeared by a reader
    /// resampling it; and a copy of a clone layer was left out. With text
    /// let in, a newline between two runs was a space to a reader, text on
    /// a guide slid back by its anchor, underlines were left to the
    /// reader's font tables — and the engine smeared every block placed
    /// off its own pixel grid.
    ///
    /// What is allowed is a few pixels a page, where two rasterizers
    /// antialias an edge their own ways or a reader resamples a turned
    /// picture. Ten: page 578 holds twelve-pixel type turned thirteen
    /// degrees, which the engine draws as its raster resampled and a
    /// reader as outlines, and set to the left nine pixels along the
    /// foot of its letters come out at 0.55 in the reader against 0.05
    /// at most on the page — an edge half a pixel apart, not a layer in
    /// the wrong place. The same block set to the right has four.
    /// One page nobody wrote, shown: its layers, its SVG, and where a
    /// reader covers it otherwise, as a map (`#` both, `E` the engine
    /// alone, `R` the reader alone). For looking at a seed the audit
    /// below names; it is ignored so it runs only when asked for:
    /// `CHITRAKAR_SEED=825 cargo test -p chitrakar-codecs show_a_page_nobody_wrote -- --ignored --nocapture`.
    #[test]
    #[ignore = "a viewer for one seed, run by hand with CHITRAKAR_SEED set"]
    fn show_a_page_nobody_wrote() {
        let seed: u64 = std::env::var("CHITRAKAR_SEED")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let doc = sayable(seed);
        for (id, n) in doc.nodes() {
            eprintln!(
                "{:?} {:?} visible={} opacity={} blend={:?} effects={} mask={} clipped={} parent={:?}\n    {:?}\n    {:?}",
                id,
                n.name,
                n.visible,
                n.opacity,
                n.blend,
                n.effects.len(),
                n.mask.is_some(),
                n.clipped,
                doc.parent_of(*id),
                n.transform,
                n.kind
            );
        }
        eprintln!("{}", export_svg(&doc).unwrap());
        let theirs = resvg_alpha(&doc);
        let ours = chitrakar_render::render(&doc).unwrap();
        let w = doc.meta.width as usize;
        for y in 0..doc.meta.height as usize {
            let line: String = (0..w)
                .map(|x| {
                    let (p, t) = (ours.pixels[y * w + x].a, theirs[y * w + x]);
                    match (p > 0.5, t > 0.5) {
                        (true, true) => '#',
                        (true, false) => 'E',
                        (false, true) => 'R',
                        _ => '.',
                    }
                })
                .collect();
            eprintln!("{line}");
        }
    }

    #[test]
    fn a_reader_covers_what_the_engine_covers_on_pages_nobody_wrote() {
        const SEEDS: u64 = 800;
        let (mut touched, mut compared) = (0usize, 0usize);
        for seed in 0..SEEDS {
            let doc = sayable(seed);
            let theirs = resvg_alpha(&doc);
            let ours = chitrakar_render::render(&doc).unwrap();
            let (mut bad, mut worst, mut at) = (0usize, 0.0f32, 0usize);
            for (i, (p, t)) in ours.pixels.iter().zip(&theirs).enumerate() {
                let d = (p.a - t).abs();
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
                bad <= 10,
                "seed {seed}: {bad} pixels are covered differently by more than half, \
                 the worst by {worst:.3} at ({}, {}) — a layer drawn in the wrong \
                 place or not at all, not an edge",
                at % w,
                at / w
            );
            touched += (bad > 0) as usize;
            compared += 1;
        }
        assert_eq!(compared, SEEDS as usize);
        // Ten pages have a pixel or five like that when this was written.
        assert!(
            touched <= 20,
            "{touched} pages differ by more than half somewhere"
        );
    }

    /// A layer held to a clone layer travels confined to what the clone
    /// lays. The mask it travels with is the base drawn aside, and a clone
    /// drawn aside onto nothing lifts nothing: it has to be drawn with
    /// what is under it (`clone_alone`), as its own export is. The pages
    /// nobody wrote seldom ask this — with their ground taken away a clone
    /// on one has little to lift — so it is asked here.
    #[test]
    fn a_layer_held_to_a_clone_layer_travels_where_the_clone_laid() {
        let mut doc = Document::new(40, 30, ColorMode::Rgb);
        place(
            &mut doc,
            painted(
                "source",
                VectorShape::Rect {
                    width: 10.0,
                    height: 30.0,
                    radius: 0.0,
                },
                RED,
            ),
            [0.0, 0.0],
        );
        let mut clone = Node::clone_layer("lift");
        if let NodeKind::Clone { strokes } = &mut clone.kind {
            strokes.push(chitrakar_doc::PaintStroke {
                points: vec![[20.0, 10.0], [30.0, 10.0]],
                radii: vec![3.0],
                color: RED,
                softness: 0.0,
                opacity: 1.0,
                erase: false,
                source: [-20.0, 0.0],
                heal: false,
                clip: None,
            });
        }
        place(&mut doc, clone, [0.0, 0.0]);
        let held = place(
            &mut doc,
            painted(
                "held",
                VectorShape::Rect {
                    width: 40.0,
                    height: 30.0,
                    radius: 0.0,
                },
                BLUE,
            ),
            [0.0, 0.0],
        );
        doc.apply(Command::SetClipped {
            id: held,
            clipped: true,
        })
        .unwrap();
        let theirs = resvg_alpha(&doc);
        let ours = chitrakar_render::render(&doc).unwrap();
        for (x, y) in [(25usize, 10usize), (25, 22)] {
            let (o, t) = (ours.get(x as u32, y as u32).a, theirs[y * 40 + x]);
            assert!(
                (o - t).abs() < 0.05,
                "at ({x}, {y}) the page covers {o} and a reader {t}"
            );
        }
        // And it is the held layer that shows there, over what the clone
        // laid: coverage alone cannot say so, since the clone covers that
        // pixel either way.
        let px = &resvg_pixels(&doc)[(10 * 40 + 25) * 4..(10 * 40 + 25) * 4 + 4];
        assert!(
            px[2] > 200 && px[0] < 50,
            "where the clone laid, the held layer shows over it ({px:?})"
        );
    }

    /// Taking any layer away leaves a page that draws and exports.
    ///
    /// A copy is left pointing at nothing when what it copies goes, and is
    /// then drawn as nothing — except that one question asked of it
    /// (`reads_backdrop`) went looking with `?`, so a layer taken out of a
    /// symbol whose copy had a stand-in for it, the stand-in being itself
    /// a copy, left a page that would not draw at all. Found by the audit
    /// above taking pages apart to find what disagreed.
    #[test]
    fn taking_any_layer_away_leaves_a_page_that_draws_and_exports() {
        for seed in 0..400u64 {
            let page = chitrakar_doc::fixture::page(seed);
            let ids: Vec<NodeId> = page
                .nodes()
                .map(|(id, _)| *id)
                .filter(|id| page.parent_of(*id).is_some())
                .collect();
            for id in ids {
                let mut doc = page.clone();
                if doc.apply(Command::RemoveNode { id }).is_err() {
                    continue;
                }
                assert!(
                    chitrakar_render::render(&doc).is_ok(),
                    "seed {seed}: without {id:?} the page does not draw"
                );
                assert!(
                    export_svg(&doc).is_ok(),
                    "seed {seed}: without {id:?} the page does not export"
                );
                // The PDF too, where a copy is left pointing at nothing —
                // the case that stops an exporter — since a PDF of every
                // page takes too long to make for every layer of it.
                let dangling = doc.nodes().any(|(_, n)| match &n.kind {
                    NodeKind::Instance { of, .. } => doc.node(*of).is_err(),
                    _ => false,
                });
                assert!(
                    !dangling || crate::export_pdf_document(&doc).is_ok(),
                    "seed {seed}: without {id:?} the page does not export to PDF"
                );
            }
        }
    }

    /// A brush layer of hard strokes leaves as the curves they cover, and
    /// a reader drawing the SVG larger draws them as sharp as the page
    /// does at that size. It went as a picture at the page's resolution,
    /// which a browser zoomed in on smeared into a blur. A soft stroke,
    /// which fades over its radius, still goes as pixels.
    #[test]
    fn a_hard_brush_stays_sharp_however_large_it_is_drawn() {
        let brush = |softness: f32| {
            let mut doc = Document::new(40, 30, ColorMode::Rgb);
            let root = doc.root();
            let stroke = |points: &[[f32; 2]], radii: &[f32], color: AuthoredColor| {
                chitrakar_doc::PaintStroke {
                    points: points.to_vec(),
                    radii: radii.to_vec(),
                    color,
                    softness,
                    opacity: 1.0,
                    erase: false,
                    source: [0.0, 0.0],
                    heal: false,
                    clip: None,
                }
            };
            let mut node = Node::paint("ink");
            node.kind = NodeKind::Paint {
                strokes: vec![
                    // Pressed harder toward its end, and bent twice.
                    stroke(
                        &[[4.0, 6.0], [20.0, 9.0], [26.0, 22.0], [35.0, 24.0]],
                        &[1.5, 2.5, 4.0, 1.0],
                        RED,
                    ),
                    // A translucent dab over it.
                    stroke(
                        &[[22.0, 14.0]],
                        &[5.0],
                        AuthoredColor::Srgb {
                            r: 0.0,
                            g: 0.0,
                            b: 1.0,
                            a: 0.5,
                        },
                    ),
                ],
            };
            node.transform = chitrakar_doc::Transform {
                a: 0.9,
                b: 0.2,
                c: -0.2,
                d: 0.9,
                e: 3.3,
                f: 1.7,
            };
            doc.apply(Command::AddNode {
                parent: root,
                index: 0,
                node: Box::new(node),
            })
            .unwrap();
            doc
        };
        let soft = export_svg(&brush(0.5)).unwrap();
        assert!(
            soft.contains("<image"),
            "a soft brush goes as pixels: {soft}"
        );

        let doc = brush(0.0);
        let svg = export_svg(&doc).unwrap();
        assert!(
            !svg.contains("<image") && svg.contains(" C") && svg.contains(r#"fill-opacity="0.5""#),
            "{svg}"
        );
        let k = 4u32;
        let tree = usvg::Tree::from_data(svg.as_bytes(), &usvg::Options::default()).unwrap();
        let mut drawn = resvg::tiny_skia::Pixmap::new(40 * k, 30 * k).unwrap();
        resvg::render(
            &tree,
            resvg::tiny_skia::Transform::from_scale(k as f32, k as f32),
            &mut drawn.as_mut(),
        );
        let mut ours = chitrakar_render::Surface::new(40 * k, 30 * k);
        let clip = ours.full_clip();
        chitrakar_render::render_region_at(
            &doc,
            &mut ours,
            clip,
            chitrakar_doc::Transform {
                a: k as f32,
                d: k as f32,
                ..Default::default()
            },
        )
        .unwrap();
        let theirs: Vec<f32> = drawn
            .data()
            .chunks(4)
            .map(|p| p[3] as f32 / 255.0)
            .collect();
        let (mut bad, mut ink) = (0usize, (0.0f32, 0.0f32));
        for (p, t) in ours.pixels.iter().zip(&theirs) {
            bad += ((p.a - t).abs() > 0.5) as usize;
            ink = (ink.0 + p.a, ink.1 + t);
        }
        assert_eq!(
            bad, 0,
            "drawn four times larger, the two agree pixel for pixel"
        );
        assert!(
            (ink.0 / ink.1 - 1.0).abs() < 0.005,
            "and on the ink: {:.1} against {:.1}",
            ink.0,
            ink.1
        );
    }

    /// A path stroked with a width that varies along it, translucent, over
    /// its fill, on a layer faded to six tenths: what a reader draws of it.
    fn tapered_page() -> Document {
        let mut doc = Document::new(48, 36, ColorMode::Rgb);
        let root = doc.root();
        let mut node = Node::vector(
            "leaf",
            VectorShape::Path {
                points: vec![[4.0, 18.0], [20.0, 4.0], [42.0, 14.0], [30.0, 32.0]],
                closed: true,
                smooth: false,
                handles: Vec::new(),
                subpaths: Vec::new(),
            },
        );
        if let NodeKind::Vector { fill, stroke, .. } = &mut node.kind {
            *fill = Some(AuthoredColor::Srgb {
                r: 0.1,
                g: 0.3,
                b: 0.9,
                a: 1.0,
            });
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
        node.opacity = 0.6;
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(node),
        })
        .unwrap();
        doc
    }

    /// The largest difference, pixel by pixel, between what resvg and the
    /// engine cover, each drawn four times larger and averaged back down.
    fn worst_cover_at_four(doc: &Document) -> (f32, usize, usize) {
        let (w, h, k) = (doc.meta.width, doc.meta.height, 4u32);
        let svg = export_svg(doc).unwrap();
        let tree = usvg::Tree::from_data(svg.as_bytes(), &usvg::Options::default()).unwrap();
        let mut drawn = resvg::tiny_skia::Pixmap::new(w * k, h * k).unwrap();
        resvg::render(
            &tree,
            resvg::tiny_skia::Transform::from_scale(k as f32, k as f32),
            &mut drawn.as_mut(),
        );
        let mut ours = chitrakar_render::Surface::new(w * k, h * k);
        let clip = ours.full_clip();
        chitrakar_render::render_region_at(
            doc,
            &mut ours,
            clip,
            chitrakar_doc::Transform {
                a: k as f32,
                d: k as f32,
                ..Default::default()
            },
        )
        .unwrap();
        let mut worst = (0.0f32, 0, 0);
        for y in 0..h {
            for x in 0..w {
                let (mut a, mut b) = (0.0f32, 0.0f32);
                for j in 0..k {
                    for i in 0..k {
                        let (px, py) = (x * k + i, y * k + j);
                        a += ours.get(px, py).a;
                        b += drawn.data()[((py * w * k + px) * 4 + 3) as usize] as f32 / 255.0;
                    }
                }
                let d = ((a - b) / (k * k) as f32).abs();
                if d > worst.0 {
                    worst = (d, x as usize, y as usize);
                }
            }
        }
        worst
    }

    /// A stroke whose width varies along it leaves as the region it
    /// covers, filled — SVG has no such stroke, and the one written was
    /// as wide as its widest point all the way along. A translucent stroke
    /// keeps its alpha (dropped from its colour like a fill's and written
    /// nowhere, it went into every SVG solid), and the layer's fade is
    /// taken by each paint as the engine takes it, rather than once over
    /// fill and stroke together by `opacity`. Drawn four times larger,
    /// resvg covers what the engine covers to two hundredths.
    #[test]
    fn a_tapered_translucent_stroke_leaves_as_the_engine_draws_it() {
        let doc = tapered_page();
        let svg = export_svg(&doc).unwrap();
        assert!(
            !svg.contains("<image") && !svg.contains(" opacity="),
            "{svg}"
        );
        // The stroke's own alpha times the layer's fade, on the outline.
        assert!(
            svg.contains(r##"fill="#e6331a" fill-opacity="0.4"##),
            "{svg}"
        );
        let (worst, x, y) = worst_cover_at_four(&doc);
        assert!(
            worst < 0.02,
            "resvg and the page part by {worst:.3} at ({x}, {y})"
        );
    }

    /// What a reader colours a page is what the engine colours it, once
    /// what is translucent is taken out of the question: where two
    /// readers mix translucent paint over each other they mix in
    /// different light, and a coverage audit is all that can be asked of
    /// that. With every layer opaque, plain and unblended, a colour that
    /// differs where the engine's picture is flat is a layer drawn in the
    /// wrong place, in the wrong order or out of the wrong paint.
    ///
    /// It found a clone in a frame: the frame is drawn in place, so its
    /// clone lifts the page under it, and the picture the SVG lays for
    /// the clone lifted the frame's own ground, in a different colour
    /// altogether. Two pixels a page are allowed for a picture of a few
    /// pixels at a fractional place, which each reader resamples its own
    /// way.
    #[test]
    fn a_reader_colours_an_opaque_page_as_the_engine_does() {
        for seed in 0..800u64 {
            let doc = chitrakar_doc::fixture::opaque_page(seed);
            let theirs = resvg_pixels(&doc);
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
                    let k = ((y * w + x) * 4) as usize;
                    let t = [theirs[k], theirs[k + 1], theirs[k + 2], theirs[k + 3]];
                    if (0..4).any(|q| c[q].abs_diff(t[q]) > 20) {
                        off.push((x, y, c, t));
                    }
                }
            }
            assert!(
                off.len() <= 2,
                "page {seed}: {} flat pixels a reader colours otherwise, the first at \
                 ({}, {}) — the engine {:?}, the reader {:?}",
                off.len(),
                off[0].0,
                off[0].1,
                off[0].2,
                off[0].3
            );
        }
    }

    /// The same opaque pages with their blends put back: a reader brings
    /// each blended layer down on what the engine brings it down on. Two
    /// things it found. A group whose layers blend is drawn by the engine
    /// on a surface of its own, so the blend meets only what is in the
    /// group — but a plain `<g>` is not isolated in SVG, so a Darken layer
    /// in a group darkened the whole page in a reader; such a group says
    /// `isolation:isolate` now. And a layer's mask, or what it is held
    /// to, goes on a wrapper that isolates the layer, so a blend left on
    /// the layer met nothing; the outermost wrapper takes it now, as the
    /// effects wrapper always did.
    ///
    /// Then, with clone layers on the pages too, two more. A clone layer
    /// travels as a picture of what it lays, drawn aside over room past
    /// the page (`clone_alone`), and its strokes were laid over all of
    /// that room: a stroke reaching past the page's edge left paint out
    /// there, and a later stroke lifting from past the edge lifted it — a
    /// patch the page never showed, where the page lifts nothing. They
    /// are laid only where the page is now. And a copy of a clone layer
    /// went down Normal, where the engine brings it down by the clone's
    /// own blend (`copied_blend`).
    ///
    /// And with blends inside frames, a third: the engine draws a plain
    /// frame where it stands, so a Multiply layer in it multiplies the
    /// page, but a frame travelled as a clipped group, which every reader
    /// isolates. Such a frame wears no cut of its own now; each layer in
    /// it wears the frame's, with the layer's blend on that wrapper
    /// (`passes_through`).
    #[test]
    fn a_reader_blends_an_opaque_page_as_the_engine_does() {
        let mut blended = 0;
        for seed in 0..800u64 {
            let doc = crate::blended_page(seed, true, false);
            blended += doc
                .nodes()
                .filter(|(_, n)| n.visible && n.blend != BlendMode::Normal)
                .count();
            let theirs = resvg_pixels(&doc);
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
                    let k = ((y * w + x) * 4) as usize;
                    let t = [theirs[k], theirs[k + 1], theirs[k + 2], theirs[k + 3]];
                    if (0..4).any(|q| c[q].abs_diff(t[q]) > 20) {
                        off.push((x, y, c, t));
                    }
                }
            }
            assert!(
                off.len() <= 2,
                "page {seed}: {} flat pixels a reader blends otherwise, the first at \
                 ({}, {}) — the engine {:?}, the reader {:?}",
                off.len(),
                off[0].0,
                off[0].1,
                off[0].2,
                off[0].3
            );
        }
        assert!(blended > 400, "asked of enough blends ({blended})");
    }

    /// A blended layer seen through a mask comes down blended in a reader.
    #[test]
    fn a_masked_layer_keeps_its_blend_in_svg() {
        let mut doc = Document::new(40, 30, ColorMode::Rgb);
        let ground = filled(&mut doc, "ground", 40.0, 30.0);
        let top = filled(&mut doc, "top", 30.0, 20.0);
        doc.apply(Command::SetTransform {
            id: top,
            transform: Transform::translation(5.0, 5.0),
        })
        .unwrap();
        let _ = ground;
        doc.apply(Command::SetBlendMode {
            id: top,
            blend: BlendMode::Difference,
        })
        .unwrap();
        doc.apply(Command::SetMask {
            id: top,
            mask: Some(Box::new(chitrakar_doc::Mask {
                kind: chitrakar_doc::MaskKind::Vector {
                    shape: VectorShape::Rect {
                        width: 20.0,
                        height: 30.0,
                        radius: 0.0,
                    },
                    transform: Transform::default(),
                },
                invert: false,
                feather: 0.0,
            })),
        })
        .unwrap();
        let theirs = resvg_pixels(&doc);
        let ours = chitrakar_render::render(&doc).unwrap();
        let o = ours.get(12, 15).to_srgb8();
        let t = &theirs[(15 * 40 + 12) * 4..(15 * 40 + 12) * 4 + 4];
        assert!(
            (0..3).all(|k| o[k].abs_diff(t[k]) <= 3),
            "the engine {o:?}, the reader {t:?}"
        );
    }

    /// A copy of a blended layer, held to the layer under it or seen
    /// through a mask, comes down blended in a reader, as the engine
    /// brings it down: the copied blend goes on the wrapper that isolates
    /// the copy, where a blend inside would meet nothing. Found by the
    /// engine learning to keep the blend a held copy copies, and page
    /// 744 of the blended pages coming apart from its reader.
    #[test]
    fn a_held_or_masked_copy_of_a_blend_keeps_its_blend_in_svg() {
        for held in [true, false] {
            let mut doc = Document::new(40, 30, ColorMode::Rgb);
            let _ground = filled(&mut doc, "ground", 40.0, 30.0);
            let base = filled(&mut doc, "base", 20.0, 30.0);
            let top = filled(&mut doc, "top", 12.0, 10.0);
            doc.apply(Command::SetTransform {
                id: top,
                transform: Transform::translation(26.0, 2.0),
            })
            .unwrap();
            doc.apply(Command::SetBlendMode {
                id: top,
                blend: BlendMode::Difference,
            })
            .unwrap();
            // The base is directly under the copy, so the copy is held
            // to it; the copy lands at 4..16 across, 12..22 down.
            doc.apply(Command::MoveNode {
                id: base,
                parent: doc.root(),
                index: 2,
            })
            .unwrap();
            let root = doc.root();
            doc.apply(Command::AddNode {
                parent: root,
                index: 3,
                node: Box::new(chitrakar_doc::Node::instance("a copy", top)),
            })
            .unwrap();
            let copy = doc.children_of(root).unwrap()[3];
            doc.apply(Command::SetTransform {
                id: copy,
                transform: Transform::translation(4.0, 12.0),
            })
            .unwrap();
            if held {
                doc.apply(Command::SetClipped {
                    id: copy,
                    clipped: true,
                })
                .unwrap();
            } else {
                doc.apply(Command::SetMask {
                    id: copy,
                    mask: Some(Box::new(chitrakar_doc::Mask {
                        kind: chitrakar_doc::MaskKind::Vector {
                            shape: VectorShape::Rect {
                                width: 400.0,
                                height: 300.0,
                                radius: 0.0,
                            },
                            transform: Transform::translation(-200.0, -150.0),
                        },
                        invert: false,
                        feather: 0.0,
                    })),
                })
                .unwrap();
            }
            let theirs = resvg_pixels(&doc);
            let ours = chitrakar_render::render(&doc).unwrap();
            let o = ours.get(10, 17).to_srgb8();
            let t = &theirs[(17 * 40 + 10) * 4..(17 * 40 + 10) * 4 + 4];
            assert!(
                (0..3).all(|k| o[k].abs_diff(t[k]) <= 3),
                "held {held}: the engine {o:?}, the reader {t:?}"
            );
            // And it is the blend, not the layer's own colour.
            let mut unblended = doc.clone();
            unblended
                .apply(Command::SetBlendMode {
                    id: top,
                    blend: BlendMode::Normal,
                })
                .unwrap();
            let plain = chitrakar_render::render(&unblended)
                .unwrap()
                .get(10, 17)
                .to_srgb8();
            assert!(
                (0..3).any(|k| o[k].abs_diff(plain[k]) > 20),
                "held {held}: a difference over the base is not the layer's colour ({o:?} \
                 against {plain:?})"
            );
        }
    }

    /// A radial gradient whose rings go through axes of their own leaves
    /// as a gradient transform, and a reader draws the same rings.
    #[test]
    fn a_radial_with_axes_of_its_own_keeps_its_rings_in_svg() {
        let stop = |offset: f32, r: f32, g: f32, b: f32| chitrakar_doc::GradientStop {
            offset,
            color: AuthoredColor::Srgb { r, g, b, a: 1.0 },
        };
        let mut doc = Document::new(64, 40, ColorMode::Rgb);
        let id = filled(&mut doc, "slab", 50.0, 30.0);
        doc.apply(Command::SetKind {
            id,
            kind: Box::new(NodeKind::Vector {
                shape: VectorShape::Rect {
                    width: 50.0,
                    height: 30.0,
                    radius: 0.0,
                },
                fill: None,
                stroke: None,
                gradient: Some(chitrakar_doc::Gradient::Radial {
                    focus: None,
                    center: [0.45, 0.55],
                    radius: 0.5,
                    stops: vec![
                        stop(0.0, 0.1, 0.2, 1.0),
                        stop(0.6, 1.0, 0.3, 0.1),
                        stop(1.0, 0.2, 0.9, 0.3),
                    ],
                    spread: Default::default(),
                    axes: Some([1.3, 0.6, -0.5, 1.1]),
                }),
            }),
        })
        .unwrap();
        doc.apply(Command::SetTransform {
            id,
            transform: Transform::translation(7.0, 5.0),
        })
        .unwrap();
        assert!(export_svg(&doc).unwrap().contains("gradientTransform"));
        let theirs = resvg_pixels(&doc);
        let page = chitrakar_render::render(&doc).unwrap();
        for y in (8..33).step_by(3) {
            for x in (10..55).step_by(3) {
                let ours = page.get(x, y).to_srgb8();
                let k = ((y * 64 + x) * 4) as usize;
                let off = (0..3)
                    .map(|c| ours[c].abs_diff(theirs[k + c]))
                    .max()
                    .unwrap();
                assert!(
                    off <= 6,
                    "({x}, {y}): the page is {ours:?} and the reader {:?}",
                    &theirs[k..k + 4]
                );
            }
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

    /// Gradients reaching past their ends leave with their spread, and a
    /// reader reflects and repeats them where the engine does.
    #[test]
    fn a_gradients_spread_leaves_as_its_spread_method() {
        let (doc, ramp) = spread_page();
        let svg = export_svg(&doc).unwrap();
        assert!(
            svg.contains(r#"spreadMethod="reflect""#) && svg.contains(r#"spreadMethod="repeat""#)
        );
        let theirs = resvg_pixels(&doc);
        let page = chitrakar_render::render(&doc).unwrap();
        let mut asked = 0;
        for y in (16..104).step_by(5) {
            for x in (12..290).step_by(5) {
                if page.get(x, y).a < 0.999 {
                    continue;
                }
                let ours = along_ramp(&ramp, &page.get(x, y).to_srgb8());
                // Away from where a repeat starts again, which is a seam
                // the two can put a pixel apart.
                if !(0.06..=0.94).contains(&ours) {
                    continue;
                }
                let k = ((y * 300 + x) * 4) as usize;
                let reader = along_ramp(&ramp, &theirs[k..k + 3]);
                assert!(
                    (ours - reader).abs() <= 0.04,
                    "({x}, {y}): the page is {ours:.3} along the ramp and the reader {reader:.3}"
                );
                asked += 1;
            }
        }
        assert!(asked > 300, "asked of enough of it ({asked})");
    }

    /// The ramp a page of one set of stops is drawn in: its first layer's.
    fn ramp_of(doc: &Document) -> Vec<(f32, chitrakar_color::LinearRgba)> {
        let first = doc.children_of(doc.root()).unwrap()[0];
        let Ok(NodeKind::Vector {
            gradient: Some(g), ..
        }) = doc.node(first).map(|n| &n.kind)
        else {
            panic!("a gradient first");
        };
        g.stops()
            .iter()
            .map(|s| (s.offset, chitrakar_render::resolve_color(doc, &s.color)))
            .collect()
    }

    /// A round shape's border as thick as the shape reaches its middle in
    /// the file as on the page: written as a colour over the whole, since a
    /// reader strokes a tight curve by an outline that turns inside out.
    #[test]
    fn a_border_as_thick_as_its_shape_covers_it() {
        use chitrakar_doc::{Command, Document, Node, NodeKind, Transform, VectorShape};
        for shape in [
            VectorShape::Ellipse { rx: 20.0, ry: 14.0 },
            VectorShape::Rect {
                width: 40.0,
                height: 28.0,
                radius: 9.0,
            },
        ] {
            for (align, width) in [
                (None, 30.0f32),
                (None, 90.0),
                (Some("Inside"), 15.0),
                (Some("Inside"), 40.0),
            ] {
                let mut doc = Document::new(160, 150, chitrakar_color::ColorMode::Rgb);
                let mut node = Node::vector("r", shape.clone());
                let NodeKind::Vector { fill, stroke, .. } = &mut node.kind else {
                    unreachable!()
                };
                *fill = Some(AuthoredColor::Srgb {
                    r: 0.0,
                    g: 0.8,
                    b: 0.0,
                    a: 1.0,
                });
                *stroke = Some(
                    serde_json::from_value(serde_json::json!({
                        "color": { "Srgb": { "r": 0.8, "g": 0.0, "b": 0.0, "a": 1.0 } },
                        "width": width,
                        "align": align,
                    }))
                    .unwrap(),
                );
                node.transform = Transform::translation(60.0, 60.0);
                doc.apply(Command::AddNode {
                    parent: doc.root(),
                    index: 0,
                    node: Box::new(node),
                })
                .unwrap();
                let svg = export_svg(&doc).unwrap();
                assert!(
                    !svg.contains("clip-path="),
                    "nothing for a reader to turn over: {svg}"
                );
                let (ours, theirs) = (chitrakar_render::render(&doc).unwrap(), resvg_pixels(&doc));
                let off = (0..160 * 150)
                    .filter(|&i| {
                        let (o, t) = (ours.pixels[i].to_srgb8(), &theirs[i * 4..i * 4 + 4]);
                        (0..4).any(|k| (o[k] as i32 * o[3] as i32 / 255 - t[k] as i32).abs() > 90)
                    })
                    .count();
                assert!(off <= 12, "{align:?} {width}: {off} pixels otherwise");
            }
        }
    }

    /// Rings that start off their centre leave with their focus, and a
    /// reader draws each ring where the engine does — with axes of their
    /// own, reflected, and from a focus set past the outer ring, which
    /// both hold inside it.
    #[test]
    fn a_radials_focus_leaves_as_fx_and_fy() {
        let doc = chitrakar_doc::fixture::focal_page();
        let ramp = ramp_of(&doc);
        let svg = export_svg(&doc).unwrap();
        assert_eq!(svg.matches(" fx=").count(), 3, "{svg}");
        let theirs = resvg_pixels(&doc);
        let page = chitrakar_render::render(&doc).unwrap();
        let mut asked = 0;
        for y in (14..106).step_by(3) {
            for x in (10..290).step_by(3) {
                if page.get(x, y).a < 0.999 {
                    continue;
                }
                let ours = along_ramp(&ramp, &page.get(x, y).to_srgb8());
                // Away from where a repeat starts again, a seam the two
                // can put a pixel apart.
                if !(0.06..=0.94).contains(&ours) {
                    continue;
                }
                let k = ((y * 300 + x) * 4) as usize;
                let reader = along_ramp(&ramp, &theirs[k..k + 3]);
                assert!(
                    (ours - reader).abs() <= 0.04,
                    "({x}, {y}): the page is {ours:.3} along the ramp and the reader {reader:.3}"
                );
                asked += 1;
            }
        }
        assert!(asked > 1000, "asked of enough of it ({asked})");
    }
}
