//! SVG import: usvg parses the file, resolves styles, references and
//! transforms, and turns text into outlines with the bundled face; every
//! path that comes out becomes a shape layer in document space, with its
//! fill (solid or gradient), its stroke and the opacity of the groups
//! above it. Groups are flattened: the layers come in painter's order.

use chitrakar_color::AuthoredColor;
use chitrakar_doc::{Gradient, GradientStop, Node, NodeKind, Stroke, VectorShape};
use usvg::tiny_skia_path::PathSegment;

const FACE: &[u8] = include_bytes!("../../render/assets/DejaVuSans.ttf");

/// What an SVG file holds for the document: its page size, its shapes as
/// nodes, bottom first, and the pictures embedded in it.
pub struct ImportedSvg {
    pub width: f32,
    pub height: f32,
    /// Whether the file gave its size in a length of the world — mm,
    /// cm, in, pt or pc — rather than in pixels. The reader counts those
    /// at 96 to the inch, CSS's own pixels; placed on a page of another
    /// resolution, such a drawing is scaled to keep the size it says.
    pub sized_in_print: bool,
    pub shapes: Vec<Node>,
    /// Rasters the file carries, each saying how many shapes go below it
    /// so painter's order survives being split in two. They are kept
    /// apart from the shapes because a raster layer is a *reference* to
    /// pooled pixels and this crate has no document to pool them in —
    /// the caller adds the resource and gets the id back.
    pub images: Vec<ImportedImage>,
    /// The pixels of the soft masks groups wear (`ImportedMask`), which
    /// want pooling just as pictures do; a group's raster mask names one
    /// by its `key` until it is (`into_commands`).
    pub masks: Vec<ImportedMask>,
    /// The groups the file's layers stay in, where flattening them away
    /// would change the picture (`ImportedGroup`).
    pub groups: Vec<ImportedGroup>,
    /// Which of `groups` each of `shapes` is in, if any.
    pub shape_groups: Vec<Option<usize>>,
    /// What the file holds that does not come in, in words.
    pub notes: Vec<String>,
}

/// A group a file's layers come in inside rather than flattened: one
/// seen through a mask with grey in it, or faded or blended with more
/// than one layer under it. A fade does not distribute over the layers under it
/// the way a clip does — two overlapping layers each faded to half are
/// three quarters where they overlap, one group faded to half is half —
/// so the mask and the fade go on the group, over what its layers make
/// together, as a reader puts them.
pub struct ImportedGroup {
    pub name: String,
    pub mask: Option<chitrakar_doc::Mask>,
    /// How faded the group is, over what its layers make together.
    pub opacity: f32,
    /// How what its layers make together comes down on what is under it.
    pub blend: chitrakar_doc::BlendMode,
    /// The effects drawn from what its layers make together.
    pub effects: Vec<chitrakar_doc::Effect>,
    /// The group it is inside, if any.
    pub within: Option<usize>,
}

/// A greyscale mask a file's layers are seen through — a `<mask>` with
/// real grey in it, drawn — as the coverage it lets through in alpha
/// over white, which is what a raster mask reads as that coverage.
pub struct ImportedMask {
    /// What a layer's `MaskKind::Raster::resource_id` says until the
    /// pixels are pooled.
    pub key: String,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl ImportedSvg {
    /// The commands that put the file's layers into `doc` under `parent`
    /// from `index` on, bottom first and in their groups, with every
    /// picture and every soft mask's pixels pooled in `doc` and referred
    /// to by the id it gave them. `first` is the id the first layer added
    /// will be given — `doc.peek_next_id()` unless commands ahead of these
    /// in the same batch add layers of their own.
    pub fn into_commands(
        self,
        doc: &mut chitrakar_doc::Document,
        parent: chitrakar_doc::NodeId,
        index: usize,
        first: chitrakar_doc::NodeId,
    ) -> Vec<chitrakar_doc::Command> {
        Gathered {
            shapes: self.shapes,
            within: self.shape_groups,
            pics: self.images,
            masks: self.masks,
            groups: self.groups,
        }
        .into_commands(doc, parent, index, first)
    }
}

/// What a walk of a file gathers: the shapes in painter's order and the
/// group each is in, the pictures with their places among them, the
/// groups, and the pixels of the soft masks they wear.
#[derive(Default)]
struct Gathered {
    shapes: Vec<Node>,
    within: Vec<Option<usize>>,
    pics: Vec<ImportedImage>,
    masks: Vec<ImportedMask>,
    groups: Vec<ImportedGroup>,
}

impl Gathered {
    fn into_commands(
        self,
        doc: &mut chitrakar_doc::Document,
        parent: chitrakar_doc::NodeId,
        index: usize,
        first: chitrakar_doc::NodeId,
    ) -> Vec<chitrakar_doc::Command> {
        let ids: std::collections::HashMap<String, String> = self
            .masks
            .into_iter()
            .map(|m| (m.key, doc.add_resource(m.width, m.height, m.rgba)))
            .collect();
        let pooled = |mask: &mut Option<chitrakar_doc::Mask>| {
            if let Some(chitrakar_doc::Mask {
                kind: chitrakar_doc::MaskKind::Raster { resource_id, .. },
                ..
            }) = mask
            {
                if let Some(id) = ids.get(resource_id.as_str()) {
                    *resource_id = id.clone();
                }
            }
        };
        // Every layer in painter's order with the group it is in.
        let mut pictures: Vec<(usize, Option<usize>, Node)> = self
            .pics
            .into_iter()
            .map(|pic| {
                let resource_id = doc.add_resource(pic.width, pic.height, pic.rgba);
                let mut node = Node::raster(
                    &pic.name,
                    chitrakar_doc::RasterRef {
                        resource_id,
                        width: pic.width,
                        height: pic.height,
                        corners: None,
                        develop: None,
                    },
                );
                node.transform = pic.transform;
                node.opacity = pic.opacity;
                node.blend = pic.blend;
                node.effects = pic.effects;
                node.mask = pic.clip;
                (pic.below, pic.within, node)
            })
            .collect();
        pictures.reverse();
        let mut order: Vec<(Option<usize>, Node)> = Vec::new();
        for (i, (shape, within)) in self.shapes.into_iter().zip(self.within).enumerate() {
            while pictures.last().is_some_and(|(below, _, _)| *below <= i) {
                order.extend(pictures.pop().map(|(_, w, pic)| (w, pic)));
            }
            order.push((within, shape));
        }
        while let Some((_, w, pic)) = pictures.pop() {
            order.push((w, pic));
        }
        // Each layer goes into its group, the groups made as they are
        // first needed, inside the groups they are in.
        let mut next = first.0;
        let mut cmds = Vec::new();
        let mut top = index;
        // The groups open now, outermost first: which, its id, how many
        // layers it holds so far.
        let mut open: Vec<(usize, chitrakar_doc::NodeId, usize)> = Vec::new();
        let mut add = |cmds: &mut Vec<chitrakar_doc::Command>,
                       open: &mut Vec<(usize, chitrakar_doc::NodeId, usize)>,
                       mut node: Node| {
            pooled(&mut node.mask);
            // A mask a drawing scaled past reason carries past what a
            // layer can hold is let go of, as a file's is on opening:
            // kept, the whole drawing was refused.
            if node.mask.as_ref().is_some_and(|m| !m.within_reason()) {
                node.mask = None;
            }
            let (under, at) = match open.last_mut() {
                Some((_, id, n)) => {
                    *n += 1;
                    (*id, *n - 1)
                }
                None => {
                    top += 1;
                    (parent, top - 1)
                }
            };
            cmds.push(chitrakar_doc::Command::AddNode {
                parent: under,
                index: at,
                node: Box::new(node),
            });
            next += 1;
            chitrakar_doc::NodeId(next - 1)
        };
        for (within, node) in order {
            let mut chain = Vec::new();
            let mut at = within;
            while let Some(g) = at {
                chain.push(g);
                at = self.groups[g].within;
            }
            chain.reverse();
            let kept = open
                .iter()
                .zip(&chain)
                .take_while(|((g, _, _), c)| g == *c)
                .count();
            open.truncate(kept);
            for &g in &chain[kept..] {
                let mut group = Node::group(&self.groups[g].name);
                group.mask = self.groups[g].mask.clone();
                group.opacity = self.groups[g].opacity;
                group.blend = self.groups[g].blend;
                group.effects = self.groups[g].effects.clone();
                let id = add(&mut cmds, &mut open, group);
                open.push((g, id, 0));
            }
            add(&mut cmds, &mut open, node);
        }
        cmds
    }
}

/// A picture the file had inside it, decoded, with where it goes.
pub struct ImportedImage {
    pub name: String,
    pub rgba: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// Document space: the picture's own pixels carried to where the
    /// file puts them, its scale included.
    pub transform: chitrakar_doc::Transform,
    pub opacity: f32,
    /// How many of `shapes` are below it, which is its place in
    /// painter's order.
    pub below: usize,
    /// Which of the file's groups it is in, if any (`ImportedGroup`).
    pub within: Option<usize>,
    /// How it comes down on what is under it.
    pub blend: chitrakar_doc::BlendMode,
    /// The effects drawn from it.
    pub effects: Vec<chitrakar_doc::Effect>,
    /// What it is seen through, where the file put it inside a clip.
    pub clip: Option<chitrakar_doc::Mask>,
}

/// How deep an SVG's elements may nest.
const MAX_NESTING: usize = 128;

/// Whether an SVG's elements nest more than `most` deep, read off its
/// tags without parsing it: comments, CDATA, declarations and
/// processing instructions are passed over, and a tag that closes itself
/// does not nest. Quoted attribute values are skipped whole, so a `>`
/// inside one does not end the tag.
fn nested_deeper_than(data: &[u8], most: usize) -> bool {
    let find = |from: usize, what: &[u8]| {
        data[from.min(data.len())..]
            .windows(what.len())
            .position(|w| w == what)
            .map(|at| from + at + what.len())
    };
    let (mut i, mut depth) = (0usize, 0usize);
    while i < data.len() {
        if data[i] != b'<' {
            i += 1;
            continue;
        }
        let rest = &data[i..];
        if rest.starts_with(b"<!--") {
            i = find(i + 4, b"-->").unwrap_or(data.len());
        } else if rest.starts_with(b"<![CDATA[") {
            i = find(i + 9, b"]]>").unwrap_or(data.len());
        } else if rest.starts_with(b"<?") {
            i = find(i + 2, b"?>").unwrap_or(data.len());
        } else if rest.starts_with(b"<!") {
            i = find(i + 2, b">").unwrap_or(data.len());
        } else if rest.starts_with(b"</") {
            depth = depth.saturating_sub(1);
            i = find(i + 2, b">").unwrap_or(data.len());
        } else {
            // An opening tag: to its end, past quoted values.
            let mut j = i + 1;
            let mut quote = None;
            while j < data.len() {
                let c = data[j];
                match quote {
                    Some(q) if c == q => quote = None,
                    Some(_) => {}
                    None if c == b'"' || c == b'\'' => quote = Some(c),
                    None if c == b'>' => break,
                    None => {}
                }
                j += 1;
            }
            if j > i + 1 && data.get(j - 1) != Some(&b'/') {
                depth += 1;
                if depth > most {
                    return true;
                }
            }
            i = j + 1;
        }
    }
    false
}

/// [`import_svg`], with its words as text layers wherever a text layer comes
/// out as the reader drew them.
///
/// And its layers and groups by the names it has for them.
pub fn import_svg_with_words(data: &[u8]) -> Result<ImportedSvg, String> {
    WORDS.with(|w| w.set(true));
    WORDS_LEFT.with(|n| n.set(0));
    let got = import_svg(data);
    WORDS.with(|w| w.set(false));
    let mut got = got?;
    let names = names_given(data);
    let named = got
        .groups
        .iter_mut()
        .map(|g| &mut g.name)
        .chain(got.shapes.iter_mut().map(|n| &mut n.name))
        .chain(got.images.iter_mut().map(|i| &mut i.name));
    for name in named {
        if let Some(given) = names.get(name.as_str()) {
            *name = given.clone();
        } else if name.contains("_x") {
            *name = unescaped_id(name);
        }
    }
    Ok(got)
}

/// The names a person gave the parts of a drawing, by the id each is written
/// under: Inkscape's `inkscape:label`, Illustrator's `data-name`, Affinity's
/// `serif:id`, and a `<title>` of its own.
fn names_given(data: &[u8]) -> std::collections::HashMap<String, String> {
    let inflated;
    let data = if data.starts_with(&[0x1f, 0x8b]) {
        inflated = inflate_capped(data).unwrap_or_default();
        &inflated[..]
    } else {
        data
    };
    let Ok(text) = std::str::from_utf8(data) else {
        return Default::default();
    };
    let opt = usvg::roxmltree::ParsingOptions {
        allow_dtd: true,
        ..Default::default()
    };
    let Ok(tree) = usvg::roxmltree::Document::parse_with_options(text, opt) else {
        return Default::default();
    };
    tree.descendants()
        .filter_map(|n| {
            let id = n.attribute("id")?;
            let own = |space: &str, name: &str| {
                n.attributes()
                    .find(|a| a.name() == name && a.namespace().is_some_and(|s| s.contains(space)))
                    .map(|a| a.value())
            };
            let given = own("inkscape", "label")
                .or_else(|| n.attribute("data-name"))
                .or_else(|| own("serif", "id"))
                .or_else(|| {
                    n.children()
                        .find(|c| c.has_tag_name((n.tag_name().namespace().unwrap_or(""), "title")))
                        .and_then(|t| t.text())
                })?;
            let given: String = given.split_whitespace().collect::<Vec<_>>().join(" ");
            let given: String = given.chars().take(80).collect();
            (!given.is_empty()).then(|| (id.to_string(), given))
        })
        .collect()
}

/// An id as Illustrator writes a name in one: `Price_x0020_list`.
fn unescaped_id(id: &str) -> String {
    let mut out = String::new();
    let mut rest = id;
    while let Some(at) = rest.find("_x") {
        let code = rest
            .get(at + 2..at + 6)
            .filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit()));
        let ends = rest.as_bytes().get(at + 6) == Some(&b'_');
        let read = code
            .filter(|_| ends)
            .and_then(|h| u32::from_str_radix(h, 16).ok())
            .and_then(char::from_u32)
            .filter(|c| !c.is_control());
        match read {
            Some(c) => {
                out.push_str(&rest[..at]);
                out.push(c);
                rest = &rest[at + 7..];
            }
            None => {
                out.push_str(&rest[..at + 2]);
                rest = &rest[at + 2..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Bring an SVG in as shape layers.
///
/// Every text as the outlines it is set in; [`import_svg_with_words`] is
/// what a drawing is placed by.
pub fn import_svg(data: &[u8]) -> Result<ImportedSvg, String> {
    // A compressed file is opened here rather than by the reader, so that
    // what it says is asked about like any other file's, and so that a
    // few kilobytes cannot unpack into more memory than there is.
    let inflated;
    let data = if data.starts_with(&[0x1f, 0x8b]) {
        inflated = inflate_capped(data)?;
        &inflated[..]
    } else {
        data
    };
    // Read by recursion, here and in the reader underneath: a few
    // thousand nested groups ran the engine's stack out, which stopped it
    // for good and blanked the editor. No drawing nests this deep.
    if nested_deeper_than(data, MAX_NESTING) {
        return Err(format!(
            "the SVG nests its elements more than {MAX_NESTING} deep, more than the editor reads"
        ));
    }
    if let Some(why) = past_reason(data) {
        return Err(why);
    }
    let mut notes = left_out(data);
    // Its CSS as a browser reads it.
    let read;
    let (put, unread) = crate::svg_css::as_read(data);
    if unread {
        notes.push(
            "colours mixed from others in CSS (color-mix(), a colour \"from\" another) or in a printer's space are not read: what wears one has the colour it would have without"
                .into(),
        );
    }
    let data = match put {
        Some(q) => {
            read = q;
            &read[..]
        }
        None => data,
    };
    // The words in a diagram's labels, which it keeps as a page's markup.
    let labelled;
    let data = match crate::svg_labels::labels_read(data) {
        Some(q) => {
            labelled = q;
            &labelled[..]
        }
        None => data,
    };
    // A colour the reader does not know by name came in black; said by
    // its number instead.
    let renamed;
    let data = if contains_ignoring_case(data, b"rebeccapurple") {
        renamed = replace_ignoring_case(data, b"rebeccapurple", b"#663399");
        &renamed[..]
    } else {
        data
    };
    // Keywords in another case than the reader's: CSS takes them in any,
    // and a browser saving a style set from script writes `currentcolor`,
    // which came in black; `NONE` filled black, `ROUND` capped butt.
    let cased;
    let data = match keywords_cased(data) {
        Some(c) => {
            cased = c;
            &cased[..]
        }
        None => data,
    };
    // draw.io puts a line for readers that cannot show its labels, behind
    // a <switch> no browser takes; the reader here takes it, and every
    // diagram came in saying "Text is not SVG - cannot display" along its
    // foot. Its labels come in by their own fallback text.
    let quieted;
    let data = match without_drawio_warning(data) {
        Some(q) => {
            quieted = q;
            &quieted[..]
        }
        None => data,
    };
    // A filter that is not in the file is no filter, as browsers read it;
    // the reader here leaves out whatever wears one.
    let unfiltered;
    let data = match filters_as_held(data) {
        Some(q) => {
            unfiltered = q;
            &unfiltered[..]
        }
        None => data,
    };
    let uncircled;
    let data = match circles_cut(data)? {
        Some(q) => {
            uncircled = q;
            &uncircled[..]
        }
        None => data,
    };
    let handed;
    let data = match handed_down(data) {
        Some(q) => {
            handed = q;
            &handed[..]
        }
        None => data,
    };
    let spaced;
    let data = match spaces_before_spans(data) {
        Some(q) => {
            spaced = q;
            &spaced[..]
        }
        None => data,
    };
    let placed;
    let data = match shapes_as_styled(data) {
        Some(q) => {
            placed = q;
            &placed[..]
        }
        None => data,
    };
    let measured;
    let data = match sizes_as_meant(data) {
        Some(q) => {
            measured = q;
            &measured[..]
        }
        None => data,
    };
    let mut opt = usvg::Options::default();
    // A picture the file holds that is stored on its side (a camera's
    // JPEG with Orientation 5 to 8) is handed to the reader upright:
    // it sizes the picture by its stored grid, and placed upright in a
    // box worked out for the grid turned, a 17×33 picture in a 17×33
    // box was drawn 8.8×17, and stretched one spilled far past its box.
    opt.image_href_resolver.resolve_data = Box::new(|mime, data, opts| {
        // A drawing the file carries as a picture is read as one more
        // SVG, and asked what the file itself is asked: wrapped as a
        // picture, groups a thousand deep crashed the tab and a slow
        // style rule held the engine forty seconds, past every check.
        let picture = if data.starts_with(&[0xff, 0xd8]) {
            Some(usvg::ImageKind::JPEG as fn(_) -> _)
        } else if data.starts_with(b"\x89PNG") {
            Some(usvg::ImageKind::PNG as fn(_) -> _)
        } else if data.starts_with(b"GIF8") {
            Some(usvg::ImageKind::GIF as fn(_) -> _)
        } else if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP") {
            Some(usvg::ImageKind::WEBP as fn(_) -> _)
        } else {
            None
        };
        // A picture of no stated kind is taken by these first bytes and
        // nothing else: left to the reader, which sniffs by its own rules,
        // a drawing whose bytes looked like a picture here and not there
        // was read as a drawing past the check below, and a thousand
        // groups deep it crashed the tab.
        if mime == "text/plain" {
            if let Some(kind) = picture {
                if let Some(upright) = upright_if_turned(&data) {
                    return Some(usvg::ImageKind::PNG(std::sync::Arc::new(upright)));
                }
                return Some(kind(data));
            }
        }
        if mime == "image/svg+xml" || mime == "text/plain" {
            // And not drawings in drawings past a few deep: each is read
            // inside the one that carries it, on the same stack.
            let why = if CARRIED_DEPTH.with(|d| d.get()) >= 4 {
                Some("it carries drawings inside drawings more than four deep".to_string())
            } else {
                nested_svg_trouble(&data)
            };
            if let Some(why) = why {
                FILTER_NOTES.with(|n| {
                    n.borrow_mut().push(format!(
                        "a drawing it carries as a picture is left out: {why}"
                    ))
                });
                return None;
            }
            let data = match crate::svg_css::as_read(&data).0 {
                Some(put_right) => std::sync::Arc::new(put_right),
                None => data,
            };
            // Its lost filters taken off, as the file's own are.
            let data = match filters_as_held(&data) {
                Some(put_right) => std::sync::Arc::new(put_right),
                None => data,
            };
            let data = match spaces_before_spans(&data) {
                Some(put_right) => std::sync::Arc::new(put_right),
                None => data,
            };
            let data = match sizes_as_meant(&data) {
                Some(put_right) => std::sync::Arc::new(put_right),
                None => data,
            };
            CARRIED_DEPTH.with(|d| d.set(d.get() + 1));
            // Read as the drawing it was checked as, whatever the
            // reader's own sniff would make of it.
            let kind =
                (usvg::ImageHrefResolver::default_data_resolver())("image/svg+xml", data, opts);
            CARRIED_DEPTH.with(|d| d.set(d.get() - 1));
            return kind;
        }
        if mime.starts_with("image/") {
            if let Some(upright) = upright_if_turned(&data) {
                return Some(usvg::ImageKind::PNG(std::sync::Arc::new(upright)));
            }
        }
        let kind = (usvg::ImageHrefResolver::default_data_resolver())(mime, data, opts);
        // One the reader does not know the kind of (a BMP, an AVIF) is
        // counted as one the engine cannot read: it was left out unsaid.
        if kind.is_none() {
            OTHER_PICTURES.with(|n| n.set(n.get() + 1));
        }
        kind
    });
    // A picture the file links to beside it, rather than carrying, is
    // nowhere the editor can reach — a page has no folder beside the
    // file — and natively it would be read from wherever the process
    // happened to be. Left out the same everywhere, and said: it was
    // left out without a word, and a file of nothing else was "nothing
    // to draw".
    // (Said where they are counted, with what else is left out.)
    opt.image_href_resolver.resolve_string = Box::new(|_, _| None);
    let mut bundled: std::collections::HashSet<usvg::fontdb::ID>;
    {
        let fonts = opt.fontdb_mut();
        fonts.load_font_data(FACE.to_vec());
        bundled = fonts.faces().map(|f| f.id).collect();
        // And the faces the file carries in its style sheet, which the
        // reader passes over (it reads no `@font-face`): this editor's own
        // SVGs carry their bold face that way, and bold text came back in
        // the regular weight.
        // Each name the text asks for as it writes it, since the reader
        // looks for it letter for letter and a page is not told apart by
        // its capitals: a face carried as "Inter" and asked for as "inter"
        // was not found, and the text came in in the bundled face.
        let written = families_written(data);
        // One with a space before one without: of a family carried in parts
        // the first is what its text is shaped in, and a mark on a letter
        // (`letters_apart`) goes by that one's space. A Cyrillic part with
        // none first, and the Latin words went.
        let mut faces = carried_faces(data);
        faces.sort_by_key(|f| chitrakar_render::text::glyphs_of(&f.bytes, 0, &[' ']).is_empty());
        let carried_names: Vec<String> = faces.iter().filter_map(|f| f.family.clone()).collect();
        for CarriedFace {
            family,
            weight,
            style,
            bytes: face,
        } in faces
        {
            // Not a face whose glyphs open out past drawing: one carried
            // in a style sheet took the engine's memory to over a gigabyte
            // and the file came in as nothing.
            if chitrakar_render::text::composites_past_reason(&face).is_some() {
                continue;
            }
            // Nor one whose substitutions open a letter out into
            // thousands of glyphs: the reader shapes with its own shaper,
            // where the editor's guard never runs.
            if chitrakar_render::text::substitutes_past_reason(&face).is_some() {
                continue;
            }
            // Nor one with a letter of no outline and bytes left over that
            // cannot be put right: the reader's own reader of outlines
            // stops the engine on it.
            let Some(face) = crate::subset::without_hollow_glyphs(face) else {
                continue;
            };
            let before: std::collections::HashSet<_> = fonts.faces().map(|f| f.id).collect();
            fonts.load_font_data(face);
            // Known by the name, the weight and the lean its rule gives it,
            // and not its own: by its own alone, text in
            // "Caladea-BoldItalic" came back in the bundled face, with no
            // word; and of a face given for the bold and again for the
            // regular, each cut to its own letters, the first was used for
            // both, and the letters it did not hold were gone.
            let Some(family) = family else { continue };
            let added: Vec<usvg::fontdb::FaceInfo> = fonts
                .faces()
                .filter(|f| !before.contains(&f.id))
                .cloned()
                .collect();
            // And by the name as written, escapes and all, which is how the
            // reader takes it from the text's own attribute: a face named
            // `Say "Hi"` was known only unescaped, and its text came back
            // in the bundled face.
            let escaped = family.replace('\\', "\\\\").replace('"', "\\\"");
            let mut names = vec![family.clone()];
            if escaped != family {
                names.push(escaped.clone());
            }
            for name in &written {
                let is = |n: &str| name.to_lowercase() == n.to_lowercase();
                if (is(&family) || is(&escaped)) && !names.contains(name) {
                    names.push(name.clone());
                }
            }
            for mut info in added {
                fonts.remove_face(info.id);
                info.families = names
                    .iter()
                    .map(|n| (n.clone(), usvg::fontdb::Language::English_UnitedStates))
                    .collect();
                info.weight = usvg::fontdb::Weight(weight);
                info.style = style;
                fonts.push_face_info(info);
            }
        }
        // And those the editor has, which text here can be set in as any
        // other is: the bundled bold and serif, the ones a person has added.
        // Only what the file asks for by name, or by its family's.
        for (name, face) in chitrakar_render::text::registered() {
            let (family, _, _) = chitrakar_render::text::cut_of(&name);
            let wanted = |n: &str| written.iter().any(|w| w.eq_ignore_ascii_case(n));
            let own = chitrakar_render::text::family_of(face);
            let known_as = [Some(name.as_str()), Some(family), own.as_deref()];
            let known_as: Vec<&str> = known_as.into_iter().flatten().collect();
            // (One the file carries of that name is what it was made with.)
            let carries = |n: &&str| carried_names.iter().any(|c| c.eq_ignore_ascii_case(n));
            if !known_as.iter().any(|n| wanted(n)) || known_as.iter().any(carries) {
                continue;
            }
            let before: std::collections::HashSet<_> = fonts.faces().map(|f| f.id).collect();
            let Some(face) = crate::subset::without_hollow_glyphs(face.to_vec()) else {
                continue;
            };
            fonts.load_font_data(face);
            let added: Vec<usvg::fontdb::FaceInfo> = fonts
                .faces()
                .filter(|f| !before.contains(&f.id))
                .cloned()
                .collect();
            for mut info in added {
                fonts.remove_face(info.id);
                for n in &written {
                    if known_as.iter().any(|o| n.eq_ignore_ascii_case(o))
                        && !info.families.iter().any(|(f, _)| f == n)
                    {
                        info.families
                            .push((n.clone(), usvg::fontdb::Language::English_UnitedStates));
                    }
                }
                fonts.push_face_info(info);
            }
        }
        // And one with letters of the file's that the bundled one lacks —
        // Chinese, Japanese, Arabic — whatever its name: a drawing's labels
        // ask for "sans-serif", and came in as boxes with a face that has
        // them added and at hand.
        let mut without: Vec<char> = written_letters(data)
            .into_iter()
            .filter(|c| *c as u32 > 0x24f && !chitrakar_render::text::face_has_char(FACE, 0, *c))
            .collect();
        if !without.is_empty() {
            for (_, face) in chitrakar_render::text::registered() {
                let has: std::collections::HashSet<u32> =
                    chitrakar_render::text::glyphs_of(face, 0, &without)
                        .into_iter()
                        .map(|p| p.0)
                        .collect();
                if has.is_empty() {
                    continue;
                }
                let Some(face) = crate::subset::without_hollow_glyphs(face.to_vec()) else {
                    continue;
                };
                without.retain(|c| !has.contains(&(*c as u32)));
                let before: std::collections::HashSet<_> = fonts.faces().map(|f| f.id).collect();
                fonts.load_font_data(face);
                bundled.extend(
                    fonts
                        .faces()
                        .map(|f| f.id)
                        .filter(|id| !before.contains(id)),
                );
                if without.is_empty() {
                    break;
                }
            }
        }
        // Text in a face the file cannot supply is set in the bundled one
        // — whatever it asks for. Only text naming no face was: a family
        // named (Arial, "sans-serif") fell back to the generic serif,
        // which named a face nobody had, and the text was dropped (a file
        // of nothing but text was refused as holding nothing to draw).
        fonts.set_serif_family("DejaVu Sans");
        fonts.set_sans_serif_family("DejaVu Sans");
        fonts.set_cursive_family("DejaVu Sans");
        fonts.set_fantasy_family("DejaVu Sans");
        fonts.set_monospace_family("DejaVu Sans");
    }
    // Where a letter a span's face lacks is taken from: the next face its
    // own list of families gives, and the bundled one after them all — each
    // cut down to the letters of the file that none before it has.
    //
    // Cut down, because the reader shapes a face over the whole line and
    // lays down only what was missing — but for one that has every letter
    // of the line, which it sets in place of all: a tick put a line of
    // Liberation Serif in DejaVu Sans, and a word of Hebrew in another
    // face the line round it. And a face is given whether or not it has the
    // letter asked for, while there is one: the reader stops at the first
    // letter with no answer, and one ideograph no face had took every tick
    // and Greek letter after it.
    let written = written_letters(data);
    type Faces = Vec<usvg::fontdb::ID>;
    let lists: std::sync::Arc<
        std::sync::Mutex<std::collections::HashMap<usvg::fontdb::ID, Faces>>,
    > = Default::default();
    let select = usvg::FontResolver::default_font_selector();
    opt.font_resolver.select_font = {
        let lists = lists.clone();
        let bundled = bundled.clone();
        Box::new(move |font, db| {
            let first = select(font, db)?;
            // The faces of a family a browser would look in: those nearest
            // the weight and the lean asked for, of which there are several
            // where one is carried in parts — Latin in one, Cyrillic in the
            // next, as a web font's are.
            let mut then: Faces = Vec::new();
            for family in font.families() {
                let usvg::FontFamily::Named(name) = family else {
                    continue;
                };
                let leans = font.style() != usvg::FontStyle::Normal;
                let off = |f: &usvg::fontdb::FaceInfo| {
                    (
                        (f.style != usvg::fontdb::Style::Normal) != leans,
                        f.weight.0.abs_diff(font.weight()),
                    )
                };
                let of: Vec<&usvg::fontdb::FaceInfo> = db
                    .faces()
                    .filter(|f| f.families.iter().any(|(n, _)| n == name))
                    .collect();
                // (The first family's as the reader chose of them.)
                let near = match of.iter().find(|f| f.id == first) {
                    Some(f) => Some(off(f)),
                    None => of.iter().map(|f| off(f)).min(),
                };
                for f in of {
                    if Some(off(f)) == near && f.id != first && !then.contains(&f.id) {
                        then.push(f.id);
                    }
                }
            }
            then.extend(bundled.iter().copied());
            let mut lists = lists.lock().unwrap_or_else(|p| p.into_inner());
            let list = lists.entry(first).or_default();
            for f in then {
                if f != first && !list.contains(&f) {
                    list.push(f);
                }
            }
            Some(first)
        })
    };
    let fallback = usvg::FontResolver::default_fallback_selector();
    // Only a face some text asks for by name: any face the file carries
    // was enough, and a letter of a span whose face lacked it came out as
    // a box where a face carried for nothing had it.
    let asked: std::collections::HashSet<String> = families_written(data)
        .iter()
        .map(|n| n.to_lowercase())
        .collect();
    // What was cut of the second of each of these for text in the first:
    // the face made, or nothing where it has nothing to add.
    type Cuts =
        std::collections::HashMap<(usvg::fontdb::ID, usvg::fontdb::ID), Option<usvg::fontdb::ID>>;
    let cuts: std::sync::Mutex<(Cuts, usize)> = Default::default();
    let ours = bundled.clone();
    let asked_for = asked.clone();
    let mut letters = written.clone();
    letters.push(' ');
    opt.font_resolver.select_fallback = Box::new(move |c, used, db| {
        let first = *used.first()?;
        let list = lists
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&first)
            .cloned()
            .unwrap_or_default();
        let mut cuts = cuts.lock().unwrap_or_else(|p| p.into_inner());
        let (cuts, held) = &mut *cuts;
        for (k, &face) in list.iter().enumerate() {
            let made = match cuts.get(&(first, face)) {
                Some(made) => *made,
                None => {
                    let glyphs = |id: usvg::fontdb::ID, of: &[char]| {
                        db.with_face_data(id, |data, index| {
                            chitrakar_render::text::glyphs_of(data, index, of)
                        })
                        .unwrap_or_default()
                    };
                    let mut lacking = written.clone();
                    for before in std::iter::once(&first).chain(&list[..k]) {
                        let has: std::collections::HashSet<u32> =
                            glyphs(*before, &lacking).into_iter().map(|p| p.0).collect();
                        lacking.retain(|c| !has.contains(&(*c as u32)));
                    }
                    let mut pairs = glyphs(face, &lacking);
                    // Its space with them, which is what a mark on a letter
                    // (`letters_apart`) is drawn as where a face has one, and
                    // is taken out where it has none: the two lines did not
                    // match, and the letter was a box.
                    // (Any glyph will do for a face with none: a space is the
                    // first's to set, and this one's is never laid down.)
                    if let Some(&(_, any)) = pairs.first() {
                        if !glyphs(first, &[' ']).is_empty() {
                            let own = glyphs(face, &[' ']).first().map(|p| p.1);
                            pairs.push((' ' as u32, own.unwrap_or(any)));
                        }
                    }
                    // Not past what the faces of one file are read up to.
                    let cut = db
                        .with_face_data(face, |data, index| {
                            (index == 0 && *held + data.len() <= CARRIED_MOST)
                                .then(|| crate::subset::answering_only(data, pairs))
                                .flatten()
                        })
                        .flatten();
                    let made = cut.and_then(|cut| {
                        *held += cut.len();
                        let db = std::sync::Arc::make_mut(db);
                        let source = usvg::fontdb::Source::Binary(std::sync::Arc::new(cut));
                        let id = db.load_font_source(source).first().copied()?;
                        // By a name nothing asks for: by its own it was one
                        // more face of the family, and the next text in it
                        // was set in what this one lacked.
                        let mut info = db.face(id)?.clone();
                        db.remove_face(id);
                        for (name, _) in &mut info.families {
                            *name = format!("{name} \u{1}{}", cuts.len());
                        }
                        Some(db.push_face_info(info))
                    });
                    cuts.insert((first, face), made);
                    made
                }
            };
            if let Some(made) = made.filter(|id| !used.contains(id)) {
                return Some(made);
            }
        }
        // None of the span's own: a letter another span's face has is that
        // span's to set. (Not one the cuts above were made of.)
        let elsewhere = db
            .faces()
            .filter(|f| !bundled.contains(&f.id) && !used.contains(&f.id))
            .filter(|f| {
                f.families
                    .iter()
                    .any(|(n, _)| asked.contains(&n.to_lowercase()))
            })
            .any(|f| {
                db.with_face_data(f.id, |data, index| {
                    chitrakar_render::text::face_has_char(data, index, c)
                })
                .unwrap_or(false)
            });
        if elsewhere {
            return None;
        }
        fallback(c, used, db)
    });
    opt.font_family = "DejaVu Sans".to_string();
    // A browser's size for text that says none, and for an `em`: the
    // reader's own 12 set every such label a quarter too small.
    opt.font_size = 16.0;
    REFUSED_PICTURES.with(|n| n.set(0));
    OTHER_PICTURES.with(|n| n.set(0));
    DRAWN_USED.with(|d| d.set(0.0));
    COARSER.with(|c| c.set(false));
    FILTER_NOTES.with(|n| n.borrow_mut().clear());
    FILTERS_LEFT.with(|n| n.set(0));
    // (A mark goes by a face's own space, and a face carried without one has
    // it counted here and not in the next face: a letter taken from that one
    // came out as a box.)
    // And a letter some face lacks is taken only where the next face's line
    // is as long: with "ffi" joined in the one and in three in the other, a
    // tick beside an "office" was a box. So the letters are kept apart there
    // too.
    type Weighed = std::collections::HashMap<(u16, bool), Carried>;
    let mut weighed: std::collections::HashMap<String, Weighed> = Default::default();
    for f in opt.fontdb.faces().filter(|f| !ours.contains(&f.id)) {
        let named = |n: &String| asked_for.contains(&n.to_lowercase());
        if !f.families.iter().any(|(n, _)| named(n)) {
            continue;
        }
        let has: std::collections::HashSet<u32> = opt
            .fontdb
            .with_face_data(f.id, |data, index| {
                chitrakar_render::text::glyphs_of(data, index, &letters)
            })
            .unwrap_or_default()
            .into_iter()
            .map(|(c, _)| c)
            .collect();
        let lacks = letters.iter().filter(|c| !has.contains(&(**c as u32)));
        let icons = opt
            .fontdb
            .with_face_data(f.id, chitrakar_render::text::joins_words)
            .unwrap_or(false);
        let leans = f.style != usvg::fontdb::Style::Normal;
        for (n, _) in &f.families {
            let of = weighed.entry(n.to_lowercase()).or_default();
            let of = of.entry((f.weight.0, leans)).or_insert_with(|| Carried {
                spaceless: true,
                ..Default::default()
            });
            of.spaceless &= !has.contains(&(' ' as u32));
            of.lacked.extend(lacks.clone());
            of.icons |= icons;
        }
    }
    let carried: std::collections::HashMap<String, Carried> = weighed
        .into_iter()
        .map(|(name, of)| {
            let all = of.into_values().reduce(|a, b| {
                let icons = a.icons || b.icons;
                Carried {
                    spaceless: a.spaceless || b.spaceless,
                    lacked: if icons {
                        a.lacked.intersection(&b.lacked).copied().collect()
                    } else {
                        a.lacked.union(&b.lacked).copied().collect()
                    },
                    icons,
                }
            });
            (name, all.unwrap_or_default())
        })
        .collect();
    let parted;
    let data = match letters_apart(data, &carried) {
        Some(q) => {
            parted = q;
            &parted[..]
        }
        None => data,
    };
    let tree = usvg::Tree::from_data(data, &opt).map_err(|e| e.to_string())?;
    let mut got = Gathered::default();
    MASK_REGIONS.with(|r| r.borrow_mut().clear());
    walk(tree.root(), 1.0, None, Place::default(), None, &mut got);
    MASK_REGIONS.with(|r| r.borrow_mut().clear());
    // Said, where none of the names a text asks for is here: words came in
    // plain and wider than they were, with nothing to say why.
    let mut lacking = Vec::new();
    families_lacked(tree.root(), &tree, &mut lacking);
    if !lacking.is_empty() {
        lacking.sort();
        let named: Vec<String> = lacking.iter().take(3).map(|n| format!("“{n}”")).collect();
        notes.push(format!(
            "its words ask for {}, which {} not among the fonts here, and are set in DejaVu Sans: add the font first and place the file again to have them as they were",
            named.join(" and "),
            if lacking.len() == 1 { "is" } else { "are" },
        ));
    }
    match WORDS_LEFT.with(|n| n.replace(0)) {
        0 => {}
        1 => notes.push(
            "one of its texts is set in a way a text layer cannot be (each letter placed, on a path, outlined, or in a face only the file has), and comes in as shapes"
                .into(),
        ),
        n => notes.push(format!(
            "{n} of its texts are set in ways a text layer cannot be (each letter placed, on a path, outlined, or in a face only the file has), and come in as shapes"
        )),
    }
    let boxes = letters_as_boxes(tree.root());
    if !boxes.is_empty() {
        notes.push(format!(
            "its words hold letters no font here has ({}), which come in as boxes: add a font that has them (Text › Add font…) and place the file again",
            boxes.iter().take(6).map(|c| c.to_string()).collect::<Vec<_>>().join(" "),
        ));
    }
    match REFUSED_PICTURES.with(|n| n.replace(0)) {
        0 => {}
        // Or past the memory left for them: sound pictures dropped for
        // want of room were called damaged.
        1 => notes.push(
            "a picture in it could not be read (damaged, past 155 megapixels, or more than there is memory left for) and is left out"
                .into(),
        ),
        n => notes.push(format!(
            "{n} pictures in it could not be read (damaged, past 155 megapixels, or more than there is memory left for) and are left out"
        )),
    }
    if COARSER.with(|c| c.replace(false)) {
        notes.push(
            "it has more soft masks and patterns than are drawn in full in reason, so the later ones are drawn coarser"
                .into(),
        );
    }
    match OTHER_PICTURES.with(|n| n.replace(0)) {
        0 => {}
        1 => notes.push(
            "a picture in it is of a kind the editor does not read inside an SVG (it reads PNG and JPEG there) and is left out"
                .into(),
        ),
        n => notes.push(format!(
            "{n} pictures in it are of a kind the editor does not read inside an SVG (it reads PNG and JPEG there) and are left out"
        )),
    }
    {
        let mut said = FILTER_NOTES.with(|n| std::mem::take(&mut *n.borrow_mut()));
        said.dedup();
        notes.extend(said);
    }
    match FILTERS_LEFT.with(|n| n.replace(0)) {
        0 => {}
        1 => notes.push(
            "a filter effect in it is left out: only shadows, inner shadows, outlines, blurs and bevels come in"
                .into(),
        ),
        n => notes.push(format!(
            "{n} filter effects in it are left out: only shadows, inner shadows, outlines, blurs and bevels come in"
        )),
    }
    Ok(ImportedSvg {
        width: tree.size().width(),
        height: tree.size().height(),
        sized_in_print: sized_in_print(data),
        shapes: got.shapes,
        shape_groups: got.within,
        images: got.pics,
        masks: got.masks,
        groups: got.groups,
        notes,
    })
}

/// Why a drawing carried inside an SVG as a picture is past reading, as
/// the file itself would be: nested too deep, or past `past_reason`.
fn nested_svg_trouble(data: &[u8]) -> Option<String> {
    let inflated;
    let data = if data.starts_with(&[0x1f, 0x8b]) {
        match inflate_capped(data) {
            Ok(d) => {
                inflated = d;
                &inflated[..]
            }
            Err(why) => return Some(why),
        }
    } else {
        data
    };
    if nested_deeper_than(data, MAX_NESTING) {
        return Some(format!(
            "it nests its elements more than {MAX_NESTING} deep, more than the editor reads"
        ));
    }
    // (Handed to the reader as it is, with nothing cut out of it.)
    match circles_cut(data) {
        Ok(None) => past_reason(data),
        _ => Some("something in it is drawn with itself, round in a circle".into()),
    }
}

/// Whether the root element's width or height is a length of the
/// world (`50mm`, `2in`, `144pt`), read as the reader reads the root.
fn sized_in_print(data: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(data) else {
        return false;
    };
    let Ok(tree) = roxmltree::Document::parse_with_options(
        text,
        roxmltree::ParsingOptions {
            allow_dtd: true,
            ..Default::default()
        },
    ) else {
        return false;
    };
    let root = tree.root_element();
    ["width", "height"].iter().any(|name| {
        root.attribute(*name).is_some_and(|v| {
            // The unit is the letters after the number, all of them: "vmin"
            // ends in "in" and is no inch.
            let v = v.trim().to_ascii_lowercase();
            let unit = v.trim_start_matches(|c: char| {
                c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e')
            });
            ["mm", "cm", "in", "pt", "pc"].contains(&unit)
        })
    })
}

/// An element of the file, asked whether a stylesheet's rule is about it.
pub(crate) struct Styled<'a, 'b>(pub(crate) usvg::roxmltree::Node<'a, 'b>);

impl simplecss::Element for Styled<'_, '_> {
    fn parent_element(&self) -> Option<Self> {
        self.0.parent_element().map(Styled)
    }
    fn prev_sibling_element(&self) -> Option<Self> {
        self.0.prev_sibling_element().map(Styled)
    }
    fn has_local_name(&self, name: &str) -> bool {
        self.0.tag_name().name() == name
    }
    fn attribute_matches(&self, name: &str, operator: simplecss::AttributeOperator<'_>) -> bool {
        self.0.attribute(name).is_some_and(|v| operator.matches(v))
    }
    fn pseudo_class_matches(&self, class: simplecss::PseudoClass<'_>) -> bool {
        matches!(class, simplecss::PseudoClass::FirstChild)
            && self.0.prev_sibling_element().is_none()
    }
}

/// What of a shape's size and place a stylesheet can say, which SVG 2 has
/// it do and the charts drawn on web pages are full of, written on the
/// shapes themselves, where the reader looks: the shape was left out
/// without a word. `None` where no style says any.
fn shapes_as_styled(data: &[u8]) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(data).ok()?;
    // (Entities move what is where, and are not in such files.)
    if text.contains("<!ENTITY")
        || !["<style", ":style", "style="]
            .iter()
            .any(|s| text.contains(s))
    {
        return None;
    }
    let options = usvg::roxmltree::ParsingOptions {
        allow_dtd: true,
        ..Default::default()
    };
    let doc = usvg::roxmltree::Document::parse_with_options(text, options).ok()?;
    let said = |name: &str| -> &'static [&'static str] {
        match name {
            "rect" => &["x", "y", "width", "height", "rx", "ry"],
            "image" => &["x", "y", "width", "height"],
            "circle" => &["cx", "cy", "r"],
            "ellipse" => &["cx", "cy", "rx", "ry"],
            "path" => &["d"],
            _ => &[],
        }
    };
    let mut edits: Vec<(std::ops::Range<usize>, String)> = Vec::new();
    // Not a sheet for paper alone, or in a language of its own, which a
    // browser reads nothing from: those are taken out, as the reader takes
    // every one (a sheet hiding things in print hid them on the page).
    let elsewhere = |n: &usvg::roxmltree::Node<'_, '_>| {
        let kind = n.attribute("type").unwrap_or("").trim();
        let media = n.attribute("media").unwrap_or("").trim();
        !(kind.is_empty() || kind.eq_ignore_ascii_case("text/css"))
            || !media.is_empty()
                && media.to_ascii_lowercase().split(',').all(|part| {
                    let part = part.trim().trim_start_matches("only ").trim_start();
                    let first = |s: &str| {
                        let end = s.find(|c: char| !c.is_ascii_alphabetic());
                        s[..end.unwrap_or(s.len())].to_string()
                    };
                    match part.strip_prefix("not ") {
                        Some(rest) => ["all", "screen"].contains(&rest.trim()),
                        None => [
                            "print",
                            "speech",
                            "aural",
                            "braille",
                            "embossed",
                            "tty",
                            "handheld",
                            "tv",
                            "projection",
                        ]
                        .contains(&first(part).as_str()),
                    }
                })
    };
    let mut sheets: Vec<String> = Vec::new();
    let svg = |n: &usvg::roxmltree::Node<'_, '_>| {
        n.tag_name()
            .namespace()
            .is_none_or(|ns| ns == "http://www.w3.org/2000/svg")
    };
    for n in doc.descendants().filter(|n| n.has_tag_name("style")) {
        if !svg(&n) {
            continue;
        }
        if elsewhere(&n) {
            edits.push((n.range(), String::new()));
        } else {
            sheets.push(n.text().unwrap_or("").to_string());
        }
    }
    let mut rules = simplecss::StyleSheet::new();
    for sheet in &sheets {
        rules.parse_more(sheet);
    }
    let geometry = |d: &simplecss::Declaration<'_>| {
        [
            "x", "y", "width", "height", "rx", "ry", "cx", "cy", "r", "d",
        ]
        .contains(&d.name)
    };
    rules.rules.retain(|r| r.declarations.iter().any(geometry));
    let value = |name: &str, v: &str| -> Option<String> {
        let v = v.trim();
        if name == "d" {
            let inside = v.strip_prefix("path(")?.strip_suffix(')')?.trim();
            let quote = inside.chars().next().filter(|c| *c == '"' || *c == '\'')?;
            let d = inside.strip_prefix(quote)?.strip_suffix(quote)?;
            return (!d.contains(['"', '<', '&'])).then(|| d.to_string());
        }
        // (No size is less than nothing: said so, it is not said.)
        if v.starts_with('-') && !matches!(name, "x" | "y" | "cx" | "cy") {
            return None;
        }
        // A number as a stylesheet writes one: no point at its end, and with
        // or without a power of ten (`1em` has none).
        let digits = |s: &str| s.bytes().take_while(u8::is_ascii_digit).count();
        let sign = |s: &str| usize::from(s.starts_with(['-', '+']));
        let mut end = sign(v);
        let whole = digits(&v[end..]);
        end += whole;
        if v[end..].starts_with('.') {
            let part = digits(&v[end + 1..]);
            if part == 0 {
                return None;
            }
            end += 1 + part;
        } else if whole == 0 {
            return None;
        }
        if v[end..].starts_with(['e', 'E']) {
            let at = end + 1 + sign(&v[end + 1..]);
            let power = digits(&v[at..]);
            if power > 0 {
                end = at + power;
            }
        }
        let number = v[..end].parse::<f32>().ok().filter(|n| n.is_finite())?;
        let unit = v[end..].to_ascii_lowercase();
        [
            "", "px", "%", "em", "rem", "ex", "mm", "cm", "in", "pt", "pc",
        ]
        .contains(&unit.as_str())
        .then(|| format!("{number}{unit}"))
    };
    for node in doc.descendants().filter(|n| n.is_element()) {
        let takes = said(node.tag_name().name());
        if takes.is_empty() {
            continue;
        }
        let mut given: std::collections::BTreeMap<&str, (bool, String)> = Default::default();
        let inline = node.attribute("style").unwrap_or("");
        let mut give = |d: &simplecss::Declaration<'_>| {
            let Some(name) = takes.iter().find(|t| **t == d.name) else {
                return;
            };
            let kept = given.get(name).is_some_and(|(important, _)| *important);
            if let Some(v) = value(d.name, d.value).filter(|_| d.important || !kept) {
                given.insert(name, (d.important, v));
            }
        };
        for rule in &rules.rules {
            if rule.selector.matches(&Styled(node)) {
                rule.declarations.iter().for_each(&mut give);
            }
        }
        for d in simplecss::DeclarationTokenizer::from(inline) {
            give(&d);
        }
        for (name, (_, v)) in given {
            // (An `x` of another program's own is not the shape's.)
            let own = |a: &usvg::roxmltree::Attribute<'_, '_>| {
                a.name() == name && a.namespace().is_none()
            };
            match node.attributes().find(own) {
                Some(a) => edits.push((a.range(), format!("{name}=\"{v}\""))),
                None => {
                    let start = node.range().start + 1;
                    let tag =
                        text[start..].find(|c: char| c.is_whitespace() || c == '>' || c == '/')?;
                    let at = start + tag;
                    edits.push((at..at, format!(" {name}=\"{v}\"")));
                }
            }
        }
    }
    if edits.is_empty() {
        return None;
    }
    edits.sort_by_key(|(r, _)| r.start);
    let mut out = String::with_capacity(text.len() + 64);
    let mut from = 0;
    for (range, said) in &edits {
        out.push_str(text.get(from..range.start)?);
        out.push_str(said);
        from = range.end;
    }
    out.push_str(&text[from..]);
    Some(out.into_bytes())
}

/// What a file asks for that does not come in, said rather than dropped:
/// a picture it only links to (another file on the machine it was made
/// on), and a line kept the same width however it is scaled.
fn left_out(data: &[u8]) -> Vec<String> {
    let mut notes = Vec::new();
    let Ok(text) = std::str::from_utf8(data) else {
        return notes;
    };
    let options = usvg::roxmltree::ParsingOptions {
        allow_dtd: true,
        ..Default::default()
    };
    let Ok(doc) = usvg::roxmltree::Document::parse_with_options(text, options) else {
        return notes;
    };
    let linked = doc
        .descendants()
        .filter(|n| n.has_tag_name("image"))
        .filter(|n| {
            let href = n
                .attribute(("http://www.w3.org/1999/xlink", "href"))
                .or_else(|| n.attribute("href"))
                .unwrap_or("");
            !href.trim_start().starts_with("data:") && !href.trim().is_empty()
        })
        .count();
    if linked > 0 {
        notes.push(format!(
            "{linked} {} the file links to rather than holds {} not come in: only a picture inside the file can",
            if linked == 1 { "picture" } else { "pictures" },
            if linked == 1 { "does" } else { "do" },
        ));
    }
    if text.contains("non-scaling-stroke") {
        notes.push(
            "a line kept the same width however it is scaled (non-scaling-stroke) comes in scaled with its shape"
                .into(),
        );
    }
    // Read where colours are written — the colour attributes, a style
    // attribute, a stylesheet — not the whole file: text, a comment, a
    // title or a script that said "color(" or "lab(" raised the note over
    // colours that came in right.
    let mut said = String::new();
    for n in doc.descendants() {
        if n.has_tag_name("style") {
            said.push_str(n.text().unwrap_or(""));
            said.push('\n');
        }
        for a in n.attributes() {
            if matches!(
                a.name(),
                "fill"
                    | "stroke"
                    | "stop-color"
                    | "flood-color"
                    | "lighting-color"
                    | "color"
                    | "style"
            ) {
                said.push_str(a.value());
                said.push('\n');
            }
        }
    }
    let clips = ["polygon(", "circle(", "ellipse(", "inset(", "path("];
    let clipped_by_shape = |css: &str| {
        css.split("clip-path").skip(1).any(|rest| {
            let value = rest.trim_start_matches([' ', ':']);
            clips.iter().any(|f| value.starts_with(f))
        })
    };
    let by_attribute = doc
        .descendants()
        .filter_map(|n| n.attribute("clip-path"))
        .any(|v| clips.iter().any(|f| v.trim_start().starts_with(f)));
    if by_attribute || clipped_by_shape(&said) {
        notes.push(
            "what is cut to a shape written in CSS (clip-path: circle(), polygon()…) comes in whole"
                .into(),
        );
    }
    notes
}

fn contains_ignoring_case(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle))
}

/// Whether the word at `hay[at..end]` stands as a colour: the value of a
/// `fill`, `stroke` or `…color` attribute or style property, and a whole
/// word. Replaced everywhere, a class called "rebeccapurple" lost its
/// rule and the word written as text came in as "#663399".
fn stands_as_colour(hay: &[u8], at: usize, end: usize) -> bool {
    let name_char = |c: u8| c.is_ascii_alphanumeric() || c == b'-' || c == b'_';
    if hay.get(end).is_some_and(|&c| name_char(c)) {
        return false;
    }
    let mut i = at;
    let skip_space = |i: &mut usize| {
        while *i > 0 && hay[*i - 1].is_ascii_whitespace() {
            *i -= 1;
        }
    };
    skip_space(&mut i);
    if i > 0 && (hay[i - 1] == b'"' || hay[i - 1] == b'\'') {
        i -= 1;
        skip_space(&mut i);
    }
    // The colour a paint falls back on after a `url(...)` that is not
    // there, or cannot be drawn: `fill="url(#g) rebeccapurple"`. Left as
    // the word, usvg dropped the whole fill and the shape came in black.
    if i > 0 && hay[i - 1] == b')' {
        let open = hay[..i].iter().rposition(|&c| c == b'(').unwrap_or(0);
        let mut j = open;
        while j > 0 && name_char(hay[j - 1]) {
            j -= 1;
        }
        if hay[j..open].eq_ignore_ascii_case(b"url") {
            i = j;
            skip_space(&mut i);
            // The value's own opening quote, now in front of the url.
            if i > 0 && (hay[i - 1] == b'"' || hay[i - 1] == b'\'') {
                i -= 1;
                skip_space(&mut i);
            }
        } else {
            return false;
        }
    }
    if i == 0 || !(hay[i - 1] == b'=' || hay[i - 1] == b':') {
        return false;
    }
    i -= 1;
    skip_space(&mut i);
    let stop = i;
    while i > 0 && name_char(hay[i - 1]) {
        i -= 1;
    }
    let name = hay[i..stop].to_ascii_lowercase();
    name == b"fill" || name == b"stroke" || name.ends_with(b"color")
}

fn replace_ignoring_case(hay: &[u8], needle: &[u8], with: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(hay.len());
    let mut i = 0;
    while i < hay.len() {
        if hay.len() - i >= needle.len()
            && hay[i..i + needle.len()].eq_ignore_ascii_case(needle)
            && stands_as_colour(hay, i, i + needle.len())
        {
            out.extend_from_slice(with);
            i += needle.len();
        } else {
            out.push(hay[i]);
            i += 1;
        }
    }
    out
}

/// The most an SVG file is unpacked to: far past any drawing, and short
/// of what a few kilobytes made to unpack for ever would ask for.
const INFLATED_MOST: u64 = 256 << 20;

fn inflate_capped(data: &[u8]) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(data)
        .take(INFLATED_MOST + 1)
        .read_to_end(&mut out)
        .map_err(|e| format!("the compressed file could not be opened: {e}"))?;
    if out.len() as u64 > INFLATED_MOST {
        return Err("the compressed file unpacks to more than any drawing holds".into());
    }
    Ok(out)
}

/// Past this, a number in an SVG is not a coordinate anybody drew: a
/// billion pixels is a drawing a few kilometres across at a screen's
/// resolution. And it is where the reader stops being able to cope — a
/// curve with a point out near 10²⁰ hung its text layout for good — so it
/// is asked about here, before the reader is handed the file.
const SVG_NUMBER_MOST: f64 = 1e9;

/// The most path data an SVG may hold, in bytes.
const SVG_OUTLINES_MOST: usize = 96_000_000;

/// The most points one path of an SVG may be drawn through, its curves
/// laid out as the renderer lays them. A file of a million curves in many
/// paths comes in; one path of them, crossing itself, is taken apart whole
/// and stopped the engine.
const SVG_PATH_POINTS_MOST: f64 = 20e6;

/// About how many points a path's data is drawn through: a point a
/// straight line, sixteen a curve, four curves at most an arc.
fn drawn_points(d: &str) -> f64 {
    let (mut points, mut each) = (0.0, 0.5);
    let (mut digits, mut dotted, mut last) = (false, false, b' ');
    for &c in d.as_bytes() {
        match c {
            b'0'..=b'9' | b'.' => {
                let another = c == b'.' && dotted;
                if !digits || another {
                    points += each;
                    dotted = false;
                }
                digits = true;
                dotted |= c == b'.';
            }
            b'e' | b'E' => {}
            b'-' | b'+' if matches!(last, b'e' | b'E') => {}
            _ => {
                (digits, dotted) = (false, false);
                each = match c.to_ascii_uppercase() {
                    b'M' | b'L' => 0.5,
                    b'H' | b'V' => 1.0,
                    b'C' => 16.0 / 6.0,
                    b'S' | b'Q' => 4.0,
                    b'T' => 8.0,
                    b'A' => 64.0 / 7.0,
                    _ => each,
                };
            }
        }
        last = c;
    }
    points
}

/// How lopsided a picture's box may be before the reader cannot place it:
/// one about a billion times wider than tall stopped it outright.
const IMAGE_SHAPE_MOST: f64 = 1e6;

/// Why a file is refused before the reader sees it, if it is.
///
/// A file can say anything, and the reader believes it: a number past
/// anything a drawing holds hung it, and a picture shaped like a thread
/// panicked it — and in the browser there is no catching a panic, the
/// engine stops. What it cannot be handed is asked about here instead:
/// the numbers in every attribute and style sheet, leaving out what is
/// not a number at all — an id, a class, a link, a colour written in
/// hex, a picture's own data, and the attributes other programs keep
/// for themselves.
/// Each data address in `text` written as `url(data:…)` — quoted or not
/// — as where it stands (`url(` to its `)`), its head (`font/ttf;base64`)
/// and its payload. Only a real one: a head of a type and parameters, a
/// payload of base64 or percent-escapes and nothing else. Anything looser
/// let `/* url( */ … /* ) */` hide a number past any drawing from the
/// check, the comment's own `)` taken as the address's end.
fn data_urls(text: &str) -> Vec<(std::ops::Range<usize>, &str, &str)> {
    // CSS spells its functions in any case — `URL(` is `url(` — and the
    // same goes for the address's `data:`. Looked for in a lower-cased
    // copy, which has every byte where the text has it.
    let lower = text.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(found) = lower[from..].find("url(") {
        let at = from + found;
        from = at + 4;
        let rest = &text[at + 4..];
        let Some(close) = rest.find(')') else {
            break;
        };
        let inner = rest[..close].trim();
        let inner = inner
            .strip_prefix('"')
            .and_then(|i| i.strip_suffix('"'))
            .or_else(|| inner.strip_prefix('\'').and_then(|i| i.strip_suffix('\'')))
            .unwrap_or(inner);
        let Some(address) = inner
            .get(..5)
            .filter(|head| head.eq_ignore_ascii_case("data:"))
            .map(|_| &inner[5..])
        else {
            continue;
        };
        let Some(comma) = address.find(',') else {
            continue;
        };
        let (head, payload) = (&address[..comma], &address[comma + 1..]);
        let head_ok = head
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/;=+-._".contains(c));
        let payload_ok = payload
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "+/=%-_".contains(c) || c.is_ascii_whitespace());
        if head_ok && payload_ok {
            out.push((at..at + 4 + close + 1, head, payload));
            from = at + 4 + close + 1;
        }
    }
    out
}

/// A style sheet with each data address in it left out: a font or a
/// picture carried that way is base64, whose `/40E9` read as a number
/// past anything a drawing holds — and this editor's own SVGs carry
/// their fonts that way, so one in three with bold words in it was
/// refused when opened again.
/// `text` with what each `url(…)` names left out — `url()` in its
/// place — since an address or an id is a name, whatever digits are in
/// it.
fn names_out(text: &str) -> String {
    // Lowered once, and searched from where the last address ended: lowered
    // afresh for each, a filter of sixty thousand addresses took seconds.
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while let Some(found) = lower[at..].find("url(") {
        let open = at + found + 4;
        out.push_str(&text[at..open]);
        let inside = &text[open..];
        let trimmed = inside.trim_start();
        let quote = trimmed.chars().next().filter(|c| *c == '"' || *c == '\'');
        let from = inside.len() - trimmed.len();
        let close = match quote {
            Some(q) => trimmed[1..]
                .find(q)
                .and_then(|e| trimmed[1 + e..].find(')').map(|c| from + 1 + e + c)),
            None => inside.find(')'),
        };
        // Only an address: a "url(" in a comment and a ")" in another
        // hold rules between them, which are read as ever.
        let address = close.is_some_and(|c| {
            quote.is_some() || !inside[..c].contains(|ch: char| "{};*".contains(ch))
        });
        at = match close {
            Some(c) if address => open + c,
            _ => open,
        };
    }
    out.push_str(&text[at..]);
    out
}

fn without_urls(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut kept = 0;
    for (span, _, _) in data_urls(text) {
        out.push_str(&text[kept..span.start]);
        out.push_str("url()");
        kept = span.end;
    }
    out.push_str(&text[kept..]);
    out
}

/// The most of the faces one file carries that are read, and that are cut
/// from them for the letters others lack.
const CARRIED_MOST: usize = 32 << 20;

/// The font files a drawing carries in data addresses — `@font-face`
/// sources in its style sheets, quoted or not — that are TrueType or
/// OpenType with a table directory that fits in the file, which is what
/// the reader's font list can take; a collection, a WOFF or anything else
/// is passed over. A collection claiming four billion fonts in twelve
/// bytes was handed to the font list, which asked for room for them all
/// and stopped the engine. Held to a total, as everything a file asks
/// for is.
fn carried_faces(data: &[u8]) -> Vec<CarriedFace> {
    let Ok(text) = std::str::from_utf8(data) else {
        return Vec::new();
    };
    let lower = text.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut total = 0usize;
    for (range, head, payload) in data_urls(text) {
        if !head.ends_with(";base64") || !(head.contains("font") || head.contains("opentype")) {
            continue;
        }
        let Some(bytes) = unbase64(payload) else {
            continue;
        };
        let single = matches!(
            bytes.get(..4),
            Some([0, 1, 0, 0]) | Some(b"OTTO") | Some(b"true")
        );
        let tables = bytes
            .get(4..6)
            .map(|n| u16::from_be_bytes([n[0], n[1]]) as usize);
        let fits = tables.is_some_and(|n| n > 0 && 12 + 16 * n <= bytes.len());
        if single && fits && total + bytes.len() <= CARRIED_MOST {
            total += bytes.len();
            let (weight, style) = face_look(&lower, &range);
            out.push(CarriedFace {
                family: face_family(text, &lower, range),
                weight,
                style,
                bytes,
            });
        }
    }
    out
}

/// A face an SVG carries, and what its rule says of it.
struct CarriedFace {
    family: Option<String>,
    weight: u16,
    style: usvg::fontdb::Style,
    bytes: Vec<u8>,
}

/// The weight and the lean the `@font-face` rule round `at` gives its
/// face, a regular upright one where it says neither, as a style sheet
/// reads it. Of a range of weights, the regular where it holds that.
fn face_look(lower: &str, at: &std::ops::Range<usize>) -> (u16, usvg::fontdb::Style) {
    let start = lower[..at.start].rfind("@font-face").unwrap_or(at.start);
    let end = at.end + lower[at.end..].find('}').unwrap_or(lower.len() - at.end);
    let said = unquoted(&entities_read(&format!(
        "{};{}",
        &lower[start..at.start],
        &lower[at.end..end]
    )));
    let value = |property: &str| -> Option<String> {
        said.split([';', '{']).find_map(|d| {
            let (name, value) = d.split_once(':')?;
            (name.trim() == property).then(|| value.trim().to_string())
        })
    };
    let weights: Vec<u16> = value("font-weight")
        .unwrap_or_default()
        .split_whitespace()
        .filter_map(|w| match w {
            "normal" => Some(400),
            "bold" => Some(700),
            n => n.parse::<f32>().ok().map(|n| n.clamp(1.0, 1000.0) as u16),
        })
        .collect();
    let weight = match (weights.iter().min(), weights.iter().max()) {
        (Some(a), Some(b)) => 400u16.clamp(*a, *b),
        _ => 400,
    };
    let style = match value("font-style").as_deref() {
        Some(s) if s.starts_with("italic") => usvg::fontdb::Style::Italic,
        Some(s) if s.starts_with("oblique") => usvg::fontdb::Style::Oblique,
        _ => usvg::fontdb::Style::Normal,
    };
    (weight, style)
}

/// The family the `@font-face` rule round `at` names its face — the name
/// the file's text asks for it by, which need not be the family written
/// inside the face (this editor writes a face by the name it was loaded
/// under, "Caladea-BoldItalic" for a face of the family "Caladea").
fn face_family(text: &str, lower: &str, at: std::ops::Range<usize>) -> Option<String> {
    let start = lower[..at.start].rfind("@font-face")?;
    // A brace inside a quoted name is the name's, not the rule's end.
    if unquoted(&entities_read(&lower[start..at.start])).contains('}') {
        return None;
    }
    let end = at.end + lower[at.end..].find('}').unwrap_or(lower.len() - at.end);
    let block = &lower[start..end];
    let named = block.find("font-family")? + start + "font-family".len();
    let rest = text[named..end].trim_start().strip_prefix(':')?;
    // In a <style> the quotes may be written as entities — our own SVG
    // writes &quot; — and taken as they stood they were part of the name,
    // which no text asked for: the face came back as the bundled one.
    // (An entity's own ';' ends the value it is in, so read past those
    // first.)
    let decoded = entities_read(rest);
    let value = decoded.trim_start();
    // A quoted name is read as a style sheet reads it: to its closing
    // quote, its escapes taken, as it stands — split at the first ';' or
    // '}' and trimmed, "Font;2", "Font}2" and " Lead" came back as no
    // face the text asked for, and it was set in the bundled one.
    if let Some(quote) = value.chars().next().filter(|c| *c == '"' || *c == '\'') {
        let mut name = String::new();
        let mut chars = value[1..].chars();
        while let Some(c) = chars.next() {
            match c {
                '\\' => name.push(chars.next()?),
                c if c == quote => return (!name.is_empty()).then_some(name),
                c => name.push(c),
            }
        }
        return None;
    }
    let value = value.split([';', '}']).next()?.trim();
    (!value.is_empty()).then(|| value.to_string())
}

/// Every letter written anywhere in a file, its names and its style sheet
/// with its words: more than are drawn, and never fewer.
fn written_letters(data: &[u8]) -> Vec<char> {
    std::str::from_utf8(data)
        .map(|t| {
            let set: std::collections::BTreeSet<char> = entities_read(t).chars().collect();
            set.into_iter().filter(|c| !c.is_control()).collect()
        })
        .unwrap_or_default()
}

/// The families asked for by a drawing's words that are set in the bundled
/// face for want of any of them, by the first name each list gives. Judged
/// of each list by itself: a drawing in two faces, one of them here, said
/// nothing of the other.
fn families_lacked(group: &usvg::Group, tree: &usvg::Tree, out: &mut Vec<String>) {
    for node in group.children() {
        match node {
            usvg::Node::Group(g) => families_lacked(g, tree, out),
            usvg::Node::Text(t) => {
                for span in t.chunks().iter().flat_map(|c| c.spans()) {
                    let mut named = span.font().families().iter().filter_map(|f| match f {
                        usvg::FontFamily::Named(n) => Some(n),
                        _ => None,
                    });
                    let here = |n: &String| {
                        tree.fontdb()
                            .faces()
                            .any(|f| f.families.iter().any(|(o, _)| o.eq_ignore_ascii_case(n)))
                    };
                    let first = named.clone().next();
                    if let Some(first) = first.filter(|_| !named.any(here)) {
                        if !out.contains(first) {
                            out.push(first.clone());
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

/// The letters of a drawing's words that no face at hand has, each once: the
/// reader lays down the box a face keeps for what it lacks.
fn letters_as_boxes(group: &usvg::Group) -> std::collections::BTreeSet<char> {
    let mut lacked = std::collections::BTreeSet::new();
    for node in group.children() {
        match node {
            usvg::Node::Group(g) => lacked.extend(letters_as_boxes(g)),
            usvg::Node::Text(t) => {
                for span in t.layouted().iter().filter(|s| s.visible) {
                    for g in span.positioned_glyphs.iter().filter(|g| g.id.0 == 0) {
                        let drawn =
                            |c: &char| !c.is_whitespace() && !c.is_control() && c.is_alphanumeric();
                        lacked.extend(g.text.chars().filter(drawn));
                    }
                }
            }
            _ => {}
        }
    }
    lacked
}

/// The families the file's text asks for by name, in its `font-family`
/// attributes and style properties — not those its `@font-face` rules
/// name, which name every face carried — as they are written, with each
/// quoted name unescaped as well.
fn families_written(data: &[u8]) -> std::collections::HashSet<String> {
    let mut out = std::collections::HashSet::new();
    let Ok(text) = std::str::from_utf8(data) else {
        return out;
    };
    // (Letter for letter as long as the text it is looked for in.)
    let lower = text.to_ascii_lowercase();
    let mut from = 0;
    while let Some(found) = lower[from..].find("font-family") {
        let at = from + found;
        from = at + "font-family".len();
        // Inside an @font-face rule: a face carried, not text asking.
        if let Some(rule) = lower[..at].rfind("@font-face") {
            if !unquoted(&entities_read(&lower[rule..at])).contains('}') {
                continue;
            }
        }
        let rest = text[from..].trim_start();
        let Some(rest) = rest.strip_prefix('=').or_else(|| rest.strip_prefix(':')) else {
            continue;
        };
        let rest = rest.trim_start();
        // An attribute's value, to its closing quote; a property's, to ';'
        // or the end of the attribute it sits in.
        let value = match rest.chars().next() {
            Some(q @ ('"' | '\'')) => rest[1..].split(q).next().unwrap_or(""),
            _ => rest.split([';', '"', '\'', '}', '>']).next().unwrap_or(""),
        };
        asked_in(&entities_read(value), &mut out);
    }
    // And the `font` shorthand, whose families follow its size: a span
    // styled `font: 40px 'Hebrew Y'` asked for nothing by the reading
    // above, and its line fell back whole again.
    let mut from = 0;
    while let Some(found) = lower[from..].find("font") {
        let at = from + found;
        from = at + 4;
        let rest = text[from..].trim_start();
        let Some(rest) = rest.strip_prefix(':') else {
            continue;
        };
        // To the end of the property, or of the attribute it is written in
        // (a quote written raw there is the attribute's own: one inside
        // the value would be written as an entity).
        let value = entities_read(rest.split([';', '}', '>', '"']).next().unwrap_or(""));
        let value = value.trim();
        // The families: what follows the first word that is a size.
        let mut words = value.split_whitespace();
        let mut families = None;
        let mut taken = 0;
        for w in words.by_ref() {
            taken += 1;
            if w.starts_with(|c: char| c.is_ascii_digit() || c == '.') {
                families = Some(());
                break;
            }
        }
        if families.is_some() {
            let list = value
                .split_whitespace()
                .skip(taken)
                .collect::<Vec<_>>()
                .join(" ");
            asked_in(&list, &mut out);
        }
    }
    out
}

/// The names in a family list, quoted or bare, into `out`: each as it is
/// written and unescaped.
fn asked_in(list: &str, out: &mut std::collections::HashSet<String>) {
    for name in list.split(',') {
        let name = name.trim();
        let bare = name
            .strip_prefix('"')
            .and_then(|n| n.strip_suffix('"'))
            .or_else(|| name.strip_prefix('\'').and_then(|n| n.strip_suffix('\'')))
            .unwrap_or(name);
        out.insert(bare.to_string());
        out.insert(bare.replace("\\\"", "\"").replace("\\\\", "\\"));
    }
}

/// The entities a style sheet in an SVG may be written with, read.
fn entities_read(css: &str) -> String {
    css.replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&#39;", "'")
        .replace("&#34;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// `css` with what is inside its quoted strings taken out, for looking for
/// what ends a rule or a value.
fn unquoted(css: &str) -> String {
    let mut out = String::new();
    let mut quote: Option<char> = None;
    let mut chars = css.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(_), '\\') => {
                chars.next();
            }
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, c) => out.push(c),
        }
    }
    out
}

/// Base64 read back, ignoring the white space a long line is broken
/// with; `None` for anything else that is not base64.
#[cfg(test)]
pub(crate) fn unbase64_for_tests(text: &str) -> Option<Vec<u8>> {
    unbase64(text)
}

fn unbase64(text: &str) -> Option<Vec<u8>> {
    let value = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        } as u32)
    };
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in text.bytes() {
        if c.is_ascii_whitespace() {
            continue;
        }
        if c == b'=' {
            break;
        }
        acc = (acc << 6) | value(c)?;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// The widest blur brought in, in the page's pixels (`blur`).
const SVG_BLUR_MOST: f32 = 250.0;

/// The most letters of SVG text brought in (`past_reason`).
const SVG_LETTERS_MOST: usize = 10_000;

/// How many letters an element draws, `use`s followed (a bounded way,
/// and each target counted once however often it is reached for, so a
/// chain that loops or a bomb of uses costs nothing): text, less what is
/// kept to be referred to (`defs`, `symbol`, unless `referred`) or not
/// shown.
struct Letters<'a, 'i> {
    ids: std::collections::HashMap<&'a str, usvg::roxmltree::Node<'a, 'i>>,
    known: std::collections::HashMap<&'a str, usize>,
    /// Whether a chain of references ran past the depth followed: what is
    /// past it is not counted, so the file is not taken on trust either.
    deep: bool,
}

impl<'a, 'i> Letters<'a, 'i> {
    fn of(doc: &'a usvg::roxmltree::Document<'i>) -> Self {
        let ids = doc
            .descendants()
            .filter_map(|n| n.attribute("id").map(|id| (id, n)))
            .collect();
        Letters {
            ids,
            known: Default::default(),
            deep: false,
        }
    }

    /// How many letters what `id` names draws, once (each counted the
    /// first time it is reached, and nothing while it is being counted, so
    /// one that reaches back to itself draws nothing more).
    fn target(&mut self, id: &str, depth: u32) -> usize {
        let Some((&key, &target)) = self.ids.get_key_value(id) else {
            return 0;
        };
        if let Some(&n) = self.known.get(key) {
            return n;
        }
        self.known.insert(key, 0);
        let n = self.drawn(target, depth + 1, true);
        self.known.insert(key, n);
        n
    }

    /// What the document's style sheets reach with `url(#…)`, wherever
    /// the sheets are — in `defs` as often as not.
    ///
    /// A rule is counted for the elements its selectors could match —
    /// their last part's element name, classes and id, read loosely, so
    /// what is counted is never fewer than what is drawn — and for every
    /// shape inside them where the property is one that is passed down.
    /// Taken at its word only where it is written on an element, a clip
    /// path of nine thousand letters used by three hundred shapes from a
    /// style sheet held the page for a minute and a half; counted as
    /// reaching every shape in the file, an eleven-letter clip used once
    /// beside twelve hundred rectangles was refused.
    fn sheets(&mut self, doc: &'a usvg::roxmltree::Document<'i>) -> usize {
        use std::collections::{HashMap, HashSet};
        let sheets: Vec<String> = doc
            .descendants()
            .filter(|n| n.has_tag_name("style"))
            .map(|n| without_comments(&n.children().filter_map(|c| c.text()).collect::<String>()))
            .filter(|sheet| sheet.contains("url("))
            .collect();
        if sheets.is_empty() {
            return 0;
        }
        // The elements filed by what a selector's last part names, so a
        // rule asks only those that could answer: every rule asking every
        // element made a file of four thousand rules and forty thousand
        // shapes take a minute.
        let elements: Vec<usvg::roxmltree::Node<'a, 'i>> =
            doc.descendants().filter(|n| n.is_element()).collect();
        let mut by_class: HashMap<&str, Vec<usize>> = HashMap::new();
        let mut by_id: HashMap<&str, Vec<usize>> = HashMap::new();
        let mut by_name: HashMap<&str, Vec<usize>> = HashMap::new();
        for (k, n) in elements.iter().enumerate() {
            for c in n.attribute("class").unwrap_or("").split_whitespace() {
                by_class.entry(c).or_default().push(k);
            }
            if let Some(id) = n.attribute("id") {
                by_id.entry(id).or_default().push(k);
            }
            by_name.entry(n.tag_name().name()).or_default().push(k);
        }
        let all: Vec<usize> = (0..elements.len()).collect();
        let mut sum = 0usize;
        for sheet in &sheets {
            for rule in sheet.split('}') {
                let mut halves = rule.rsplitn(2, '{');
                let (Some(declarations), Some(before)) = (halves.next(), halves.next()) else {
                    continue;
                };
                let found = references_in(declarations);
                if found.is_empty() {
                    continue;
                }
                let selectors = before.rsplit('{').next().unwrap_or("");
                let mut reached: HashSet<usize> = HashSet::new();
                for selector in selectors.split(',') {
                    let (name, wanted) = last_part(selector);
                    let candidates = wanted
                        .iter()
                        .find(|(kind, _)| *kind == '#')
                        .map(|(_, w)| by_id.get(w.as_str()))
                        .or_else(|| {
                            wanted
                                .iter()
                                .find(|(kind, _)| *kind == '.')
                                .map(|(_, w)| by_class.get(w.as_str()))
                        })
                        .or_else(|| {
                            (!name.is_empty() && name != "*").then(|| by_name.get(name.as_str()))
                        })
                        .unwrap_or(Some(&all));
                    for &k in candidates.into_iter().flatten() {
                        if may_match(selector, elements[k]) {
                            reached.insert(k);
                        }
                    }
                }
                if reached.is_empty() {
                    continue;
                }
                let reached_ids: HashSet<usvg::roxmltree::NodeId> =
                    reached.iter().map(|&k| elements[k].id()).collect();
                for (property, id) in found {
                    // What is passed down reaches the shapes inside an
                    // element once, however many of the groups round them
                    // the rule also matches: counted at each, six groups
                    // deep was six times the letters.
                    let passed_down = matches!(
                        property,
                        "fill" | "stroke" | "marker" | "marker-mid" | "marker-start" | "marker-end"
                    );
                    let times = reached
                        .iter()
                        .map(|&k| elements[k])
                        .filter(|n| {
                            !passed_down
                                || !n.ancestors().skip(1).any(|a| reached_ids.contains(&a.id()))
                        })
                        .map(|n| times_drawn(property, n))
                        .fold(0usize, |a, b| a.saturating_add(b));
                    if times > 0 {
                        sum = sum.saturating_add(self.target(id, 0).saturating_mul(times));
                    }
                }
            }
        }
        sum
    }

    fn drawn(&mut self, node: usvg::roxmltree::Node<'a, 'i>, depth: u32, referred: bool) -> usize {
        if depth > 128 {
            self.deep = true;
            return 0;
        }
        if !node.is_element() || node.attribute("display") == Some("none") {
            return 0;
        }
        let name = node.tag_name().name();
        // Kept to be referred to — in `defs` or a `symbol`, or a clip
        // path, a mask, a pattern, a marker, a filter — drawn only where
        // something refers to it, and counted there, once for each time
        // it is: a clip path of nine thousand letters on three hundred
        // shapes is two million and seven hundred thousand letters drawn.
        if !referred
            && matches!(
                name,
                "defs" | "symbol" | "clipPath" | "mask" | "pattern" | "marker" | "filter"
            )
        {
            return 0;
        }
        let href = node
            .attribute(("http://www.w3.org/1999/xlink", "href"))
            .or_else(|| node.attribute("href"))
            .and_then(|h| h.strip_prefix('#'));
        // A `use`, a filter's `feImage` or a `tref` draws what it names.
        if matches!(name, "use" | "feImage" | "tref") {
            return href.map_or(0, |id| self.target(id, depth));
        }
        let mut sum = 0usize;
        // A pattern, a filter, a mask or a clip path naming another takes
        // what that one holds as its own.
        if referred && matches!(name, "pattern" | "filter" | "mask" | "clipPath") {
            if let Some(id) = href {
                sum = sum.saturating_add(self.target(id, depth));
            }
        }
        // A style sheet is counted on its own (`sheets`), wherever it is.
        if name == "style" {
            return sum;
        }
        // And whatever it reaches with `url(#…)` — a clip path, a mask, a
        // fill's pattern, a filter, a marker — once for each time it is
        // drawn: a marker in the middle is drawn at every point, and one
        // set on a group is set on every shape inside it, as a fill is.
        for attr in node.attributes() {
            let uncommented;
            let pairs: Vec<(&str, &str)> = if attr.name() == "style" {
                uncommented = without_comments(attr.value());
                references_in(&uncommented)
            } else {
                references_in(attr.value())
                    .into_iter()
                    .map(|(_, id)| (attr.name(), id))
                    .collect()
            };
            for (property, id) in pairs {
                let times = times_drawn(property, node);
                sum = sum.saturating_add(self.target(id, depth).saturating_mul(times.max(1)));
            }
        }
        for child in node.children() {
            if child.is_text() {
                if node.ancestors().any(|a| a.has_tag_name("text")) {
                    let n = child
                        .text()
                        .unwrap_or("")
                        .chars()
                        .filter(|c| !c.is_whitespace())
                        .count();
                    sum = sum.saturating_add(n);
                }
            } else {
                sum = sum.saturating_add(self.drawn(child, depth, false));
            }
        }
        sum
    }
}

/// Each `url(#id)` in a value or a style sheet, with the property it is
/// given to where that is said (`marker-mid: url(#m)`), and "" where not.
fn references_in(text: &str) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(at) = text[from..].find("url(") {
        let start = from + at;
        from = start + 4;
        // (In quotes or out of them, and with room round it.)
        let Some(id) = text[from..]
            .split(')')
            .next()
            .unwrap_or("")
            .trim_matches(|c: char| matches!(c, '\'' | '"') || c.is_whitespace())
            .strip_prefix('#')
        else {
            continue;
        };
        // The property is the name before the nearest colon behind it,
        // within its own declaration.
        let before = &text[..start];
        let decl = before.rsplit([';', '{']).next().unwrap_or("");
        let property = decl.split(':').next().unwrap_or("").trim();
        out.push((property, id));
    }
    out
}

/// How many times what `property` on `node` names is drawn: a marker in
/// the middle at every point of every outline it reaches, one at an end
/// once an outline, a fill or a stroke once for every shape it is passed
/// down to, and anything else once.
fn times_drawn(property: &str, node: usvg::roxmltree::Node) -> usize {
    match property {
        "marker" | "marker-mid" => points_under(node),
        "marker-start" | "marker-end" | "fill" | "stroke" => shapes_under(node).max(1),
        _ => 1,
    }
}

/// The file with every filter it names and does not hold taken off what
/// wears it, and every other named as the reader takes it (`url(#f)`: it
/// passes over a name in quotes); `None` where there is nothing to say
/// otherwise. By the file as it is parsed, so an id spelt with an entity is
/// the id it is and words that look like a filter are words.
fn filters_as_held(data: &[u8]) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(data).ok()?;
    if !text.contains("filter") || !text.contains("url(") {
        return None;
    }
    let options = usvg::roxmltree::ParsingOptions {
        allow_dtd: true,
        ..Default::default()
    };
    let doc = usvg::roxmltree::Document::parse_with_options(text, options).ok()?;
    let held: std::collections::HashSet<&str> = doc
        .descendants()
        .filter(|n| n.has_tag_name("filter") || n.tag_name().name() == "filter")
        .filter_map(|n| n.attribute("id"))
        .collect();
    let escaped = |v: &str| {
        v.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('"', "&quot;")
            .replace('\'', "&apos;")
    };
    let mut changes: Vec<(std::ops::Range<usize>, String)> = Vec::new();
    for node in doc.descendants() {
        for a in node.attributes() {
            let said = match a.name() {
                "filter" => filter_as_held(a.value(), &held),
                "style" => filters_in_css(a.value(), &held),
                _ => None,
            };
            if let Some(said) = said {
                changes.push((a.range_value(), escaped(&said)));
            }
        }
        // A style sheet as it is written, line endings, CDATA's marks and
        // entities and all: looked for as it reads, a sheet saved on Windows
        // was not found in the file, and nothing in it was put right.
        if node.tag_name().name() == "style" {
            let at = node.range();
            if let Some(said) = text
                .get(at.clone())
                .and_then(|css| filters_in_css(css, &held))
            {
                changes.push((at, said));
            }
        }
    }
    if changes.is_empty() {
        return None;
    }
    changes.sort_by_key(|(at, _)| at.start);
    let mut out = String::with_capacity(text.len());
    let mut kept = 0;
    for (at, said) in changes {
        if at.start < kept {
            continue;
        }
        out.push_str(&text[kept..at.start]);
        out.push_str(&said);
        kept = at.end;
    }
    out.push_str(&text[kept..]);
    Some(out.into_bytes())
}

/// One thing leading to another as it is drawn (`circles_cut`).
#[derive(Clone, Copy, PartialEq)]
enum Leads<'a> {
    /// Holds it.
    Child,
    /// Names it, in an attribute of this name.
    Names(&'a str),
    /// Is painted with it by something round it (`fill`, `stroke`, a marker).
    Handed(&'a str),
    /// Is given it by a style sheet, as this property.
    Sheet(&'a str),
}

/// The file with whatever is drawn with itself cut loose: a clip path that
/// names a second that names the first, a pattern filled by what it lies in,
/// a gradient taking after one that takes after it. The reader looks for the
/// short circles and follows the long ones round until its stack is out,
/// which stops the engine for good and the page with it. `Ok(None)` where
/// there is no circle, and an error where there are too many to cut.
fn circles_cut(data: &[u8]) -> Result<Option<Vec<u8>>, String> {
    let Ok(text) = std::str::from_utf8(data) else {
        return Ok(None);
    };
    if !text.contains("url(") && !text.contains("href") {
        return Ok(None);
    }
    let options = usvg::roxmltree::ParsingOptions {
        allow_dtd: true,
        ..Default::default()
    };
    let Ok(doc) = usvg::roxmltree::Document::parse_with_options(text, options) else {
        return Ok(None);
    };
    const HANDED: [&str; 6] = [
        "fill",
        "stroke",
        "marker",
        "marker-start",
        "marker-mid",
        "marker-end",
    ];
    // Drawn only where something names it.
    let kept = |n: &usvg::roxmltree::Node| {
        matches!(
            n.tag_name().name(),
            "clipPath"
                | "mask"
                | "pattern"
                | "marker"
                | "filter"
                | "symbol"
                | "linearGradient"
                | "radialGradient"
                | "defs"
        )
    };
    let nodes: Vec<_> = doc.descendants().filter(|n| n.is_element()).collect();
    let place: std::collections::HashMap<_, usize> =
        nodes.iter().enumerate().map(|(k, n)| (n.id(), k)).collect();
    let mut ids: std::collections::HashMap<&str, usize> = Default::default();
    for (k, n) in nodes.iter().enumerate() {
        if let Some(id) = n.attribute("id") {
            ids.entry(id).or_insert(k);
        }
    }
    // What each names, as (property, its attribute, the id's element).
    let said = |n: &usvg::roxmltree::Node<'_, '_>| -> Vec<(String, String, usize)> {
        let mut out = Vec::new();
        for a in n.attributes() {
            if a.name() == "href" {
                let follows = kept(n)
                    || matches!(
                        n.tag_name().name(),
                        "use" | "feImage" | "tref" | "textPath" | "image"
                    );
                let to = a.value().trim().strip_prefix('#');
                if let Some(&to) = to.filter(|_| follows).and_then(|id| ids.get(id)) {
                    out.push(("href".into(), "href".into(), to));
                }
                continue;
            }
            if !a.value().contains("url(") {
                continue;
            }
            let css = without_comments(a.value());
            for (property, id) in references_in(&css) {
                if let Some(&to) = ids.get(id) {
                    let property = if a.name() == "style" {
                        property
                    } else {
                        a.name()
                    };
                    out.push((property.to_string(), a.name().to_string(), to));
                }
            }
        }
        out
    };
    let mut leads: Vec<Vec<(usize, Leads)>> = vec![Vec::new(); nodes.len()];
    // What a sheet gives, to what is in something named and to what holds
    // such a thing: no circle goes through anything else.
    let mut given: std::collections::HashMap<usize, Vec<(&'static str, Option<usize>)>> =
        Default::default();
    const GIVEN: [&str; 9] = [
        "fill",
        "stroke",
        "marker",
        "marker-start",
        "marker-mid",
        "marker-end",
        "mask",
        "clip-path",
        "filter",
    ];
    let sheets: Vec<String> = nodes
        .iter()
        .filter(|n| n.tag_name().name() == "style")
        .map(|n| without_comments(&n.children().filter_map(|c| c.text()).collect::<String>()))
        .filter(|sheet| sheet.contains("url("))
        .collect();
    if !sheets.is_empty() {
        let mut near: std::collections::BTreeSet<usize> = Default::default();
        for n in nodes.iter().filter(|n| kept(n) && !n.has_tag_name("defs")) {
            near.extend(
                n.descendants()
                    .chain(n.ancestors())
                    .filter_map(|d| place.get(&d.id())),
            );
        }
        // Filed by what a selector's last part names, as `Letters::sheets`
        // files them and for its reason.
        let mut filed: std::collections::HashMap<(char, &str), Vec<usize>> = Default::default();
        for &k in &near {
            filed.entry((' ', "")).or_default().push(k);
            filed
                .entry((' ', nodes[k].tag_name().name()))
                .or_default()
                .push(k);
            for c in nodes[k].attribute("class").unwrap_or("").split_whitespace() {
                filed.entry(('.', c)).or_default().push(k);
            }
            if let Some(id) = nodes[k].attribute("id") {
                filed.entry(('#', id)).or_default().push(k);
            }
        }
        for rule in sheets.iter().flat_map(|s| s.split('}')) {
            let mut halves = rule.rsplitn(2, '{');
            let (Some(declarations), Some(before)) = (halves.next(), halves.next()) else {
                continue;
            };
            let found = references_in(declarations);
            if found.is_empty() {
                continue;
            }
            for selector in before.rsplit('{').next().unwrap_or("").split(',') {
                let (name, wanted) = last_part(selector);
                let by = match wanted.iter().max_by_key(|(kind, _)| *kind == '#') {
                    Some((kind, word)) => (*kind, word.as_str()),
                    None if name == "*" => (' ', ""),
                    None => (' ', name.as_str()),
                };
                for &k in filed
                    .get(&by)
                    .into_iter()
                    .flatten()
                    .filter(|k| may_match(selector, nodes[**k]))
                {
                    if found.iter().any(|(_, id)| ids.contains_key(id)) {
                        given.entry(k).or_default();
                    }
                }
            }
        }
        // Read loosely so far, by a selector's last part: those that may be
        // are asked again as the reader asks, by whole selectors and by
        // which rule outranks which. By the last part alone, a chart whose
        // bars were hatched by `.bars rect` was refused for the rectangle
        // the hatch is made of.
        let mut rules = simplecss::StyleSheet::new();
        for sheet in nodes.iter().filter(|n| n.tag_name().name() == "style") {
            for part in sheet.children().filter_map(|c| c.text()) {
                rules.parse_more(part);
            }
        }
        let known = |name: &str| GIVEN.iter().copied().find(|p| *p == name);
        rules
            .rules
            .retain(|r| r.declarations.iter().any(|d| known(d.name).is_some()));
        for (&k, mine) in given.iter_mut() {
            let mut said: std::collections::BTreeMap<&'static str, (bool, bool, Option<usize>)> =
                Default::default();
            let mut give = |d: &simplecss::Declaration<'_>, sheet: bool| {
                let Some(name) = known(d.name) else { return };
                if d.important || said.get(name).is_none_or(|(kept, ..)| !*kept) {
                    let to = references_in(d.value)
                        .first()
                        .and_then(|(_, id)| ids.get(id))
                        .copied();
                    said.insert(name, (d.important, sheet, to));
                }
            };
            for rule in &rules.rules {
                if rule.selector.matches(&Styled(nodes[k])) {
                    rule.declarations.iter().for_each(|d| give(d, true));
                }
            }
            let inline = nodes[k].attribute("style").unwrap_or("");
            for d in simplecss::DeclarationTokenizer::from(inline) {
                give(&d, false);
            }
            // (What its own style says is read with its attributes.)
            mine.extend(
                said.into_iter()
                    .filter(|(_, (_, sheet, _))| *sheet)
                    .map(|(name, (_, _, to))| (name, to)),
            );
        }
    }
    // What each is painted with by what is round it, handed down the file.
    let mut handed: Vec<[Option<usize>; 6]> = vec![[None; 6]; nodes.len()];
    let names: Vec<Vec<(String, String, usize)>> = nodes.iter().map(&said).collect();
    for (k, n) in nodes.iter().enumerate() {
        let up = n.parent().and_then(|p| place.get(&p.id())).copied();
        let mut mine = up.map_or([None; 6], |u| handed[u]);
        for (which, property) in HANDED.iter().enumerate() {
            let here = names[k].iter().find(|(p, _, _)| p == property);
            let sheet = given
                .get(&k)
                .and_then(|g| g.iter().find(|(p, _)| p == property));
            let own = n.attribute(*property).is_some()
                || n.attribute("style").is_some_and(|css| {
                    css.split(';')
                        .any(|d| d.split(':').next().is_some_and(|p| p.trim() == *property))
                });
            if let Some((_, to)) = sheet {
                mine[which] = *to;
            } else if let Some((_, _, to)) = here {
                mine[which] = Some(*to);
            } else if own {
                mine[which] = None;
            } else if let Some(to) = mine[which].filter(|_| is_shape(*n)) {
                leads[k].push((to, Leads::Handed(property)));
            }
        }
        handed[k] = mine;
        if let Some(u) = up.filter(|_| !kept(n)) {
            leads[u].push((k, Leads::Child));
        }
    }
    for (k, n) in nodes.iter().enumerate() {
        for (_, attribute, to) in &names[k] {
            let a = n.attributes().find(|a| a.name() == attribute);
            leads[k].push((*to, Leads::Names(a.map_or("", |a| a.name()))));
        }
        for (property, to) in given.get(&k).into_iter().flatten() {
            if let Some(to) = to {
                leads[k].push((*to, Leads::Sheet(property)));
            }
        }
    }
    // Round from each in turn, by hand: one leading back to something on the
    // way to it closes a circle, and the last thing named on that way is
    // what is taken off.
    let mut cut: Vec<(usize, usize, Leads)> = Vec::new();
    let mut done = vec![0u8; nodes.len()];
    for start in 0..nodes.len() {
        if done[start] != 0 {
            continue;
        }
        let mut way: Vec<(usize, usize)> = vec![(start, 0)];
        done[start] = 1;
        while let Some(&(at, next)) = way.last() {
            let Some(&(to, how)) = leads[at].get(next) else {
                done[at] = 2;
                way.pop();
                continue;
            };
            way.last_mut().unwrap().1 += 1;
            if cut.contains(&(at, to, how)) || done[to] == 2 {
                continue;
            }
            if done[to] == 0 {
                done[to] = 1;
                way.push((to, 0));
                continue;
            }
            // (`to` is on the way: from there on is the circle.)
            let from = way.iter().position(|(n, _)| *n == to).unwrap_or(0);
            let named = (from..way.len())
                .rev()
                .find(|&i| leads[way[i].0][way[i].1 - 1].1 != Leads::Child);
            let Some(i) = named else { continue };
            let (whose, taken) = (way[i].0, leads[way[i].0][way[i].1 - 1]);
            if cut.len() >= 1000 {
                return Err(
                    "something in this SVG is drawn with itself, round in a circle, so it cannot be drawn"
                        .into(),
                );
            }
            cut.push((whose, taken.0, taken.1));
            // What came after it on the way is gone round again, it may be
            // by another road.
            for (n, _) in way.drain(i + 1..) {
                done[n] = 0;
            }
        }
    }
    if cut.is_empty() {
        return Ok(None);
    }
    let escaped = |v: &str| {
        v.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('"', "&quot;")
            .replace('\'', "&apos;")
    };
    let mut changes: Vec<(std::ops::Range<usize>, String)> = Vec::new();
    for (k, n) in nodes.iter().enumerate() {
        let mine: Vec<_> = cut.iter().filter(|c| c.0 == k).collect();
        if mine.is_empty() {
            continue;
        }
        for (_, _, how) in &mine {
            if let Leads::Handed(property) = how {
                let start = n.range().start + 1;
                let end = text[start..]
                    .find(|c: char| c.is_whitespace() || c == '>' || c == '/')
                    .map_or(start, |e| start + e);
                changes.push((end..end, format!(" {property}=\"none\"")));
            }
        }
        // What a sheet gives is outranked on the element itself.
        let mut over = String::new();
        for (_, _, how) in &mine {
            if let Leads::Sheet(property) = how {
                over.push_str(&format!(";{property}:none !important"));
            }
        }
        if !over.is_empty() && n.attribute("style").is_none() {
            let start = n.range().start + 1;
            let end = text[start..]
                .find(|c: char| c.is_whitespace() || c == '>' || c == '/')
                .map_or(start, |e| start + e);
            changes.push((end..end, format!(" style=\"{}\"", &over[1..])));
        }
        for a in n.attributes() {
            let gone: Vec<&str> = mine
                .iter()
                .filter(|c| c.2 == Leads::Names(a.name()))
                .filter_map(|c| nodes[c.1].attribute("id"))
                .collect();
            let over = if a.name() == "style" { &over[..] } else { "" };
            if gone.is_empty() && over.is_empty() {
                continue;
            }
            let without = if a.name() == "href" {
                String::new()
            } else {
                without_named(&without_comments(a.value()), &gone) + over
            };
            changes.push((a.range_value(), escaped(&without)));
        }
    }
    changes.sort_by_key(|(at, _)| at.start);
    let mut out = String::with_capacity(text.len());
    let mut upto = 0;
    for (at, said) in changes {
        if at.start < upto {
            continue;
        }
        out.push_str(&text[upto..at.start]);
        out.push_str(&said);
        upto = at.end;
    }
    out.push_str(&text[upto..]);
    Ok(Some(out.into_bytes()))
}

/// A value, or a list of declarations, with each `url(#id)` naming one of
/// `gone` taken out: what is said beside it instead (`url(#p) red`), or
/// `none`.
fn without_named(css: &str, gone: &[&str]) -> String {
    css.split(';')
        .map(|d| {
            let (said, value) = match d.split_once(':') {
                Some((p, v)) if !p.contains('(') => (format!("{p}:"), v),
                _ => (String::new(), d),
            };
            if !references_in(value).iter().any(|(_, id)| gone.contains(id)) {
                return d.to_string();
            }
            let beside = value.rsplit(')').next().unwrap_or("").trim();
            let instead = if beside.is_empty() { "none" } else { beside };
            format!("{said}{instead}")
        })
        .collect::<Vec<_>>()
        .join(";")
}

/// What a family of faces a file carries has not.
#[derive(Default)]
struct Carried {
    /// No space, in any of the faces of one of its weights.
    spaceless: bool,
    /// The letters of the file that one of its faces has none for — in every
    /// weight of it, of a family of icons, each cut to its own.
    lacked: std::collections::HashSet<char>,
    /// It joins words to pictures (`joins_words`): a mark in one, and the
    /// picture is its name.
    icons: bool,
}

/// The file with what a gradient or a pattern has by the one it refers to
/// said on it, where the reader looks for it on the thing itself: its
/// `gradientTransform` or `patternTransform`, without which Illustrator's
/// second and third gradients stood off the page and filled with their last
/// colour. And without the words that are not shown at the head of a text:
/// the reader took its place from them, and the rest went to the page's
/// corner. `None` where there is neither.
fn handed_down(data: &[u8]) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(data).ok()?;
    let turned = text.contains("gradientTransform") || text.contains("patternTransform");
    if !(turned || text.contains("tspan")) {
        return None;
    }
    // (Illustrator says its namespaces so, which moves nothing. One with an
    // element in it does, and what is where is not known.)
    if text.contains("<!ENTITY") {
        let within = text.split_once('[').and_then(|(_, t)| t.split_once("]>"));
        let plain = within.is_some_and(|(said, _)| {
            !said.contains("&#")
                && !said.contains("&lt;")
                && said.matches('<').count() == said.matches("<!").count()
        });
        if !plain {
            return None;
        }
    }
    let options = usvg::roxmltree::ParsingOptions {
        allow_dtd: true,
        ..Default::default()
    };
    let doc = usvg::roxmltree::Document::parse_with_options(text, options).ok()?;
    let mut edits: Vec<(std::ops::Range<usize>, String)> = Vec::new();
    let transform_of = |n: &usvg::roxmltree::Node| match n.tag_name().name() {
        "linearGradient" | "radialGradient" => Some("gradientTransform"),
        "pattern" => Some("patternTransform"),
        _ => None,
    };
    if turned {
        let mut servers = std::collections::HashMap::new();
        for n in doc.descendants().filter(|n| transform_of(n).is_some()) {
            if let Some(id) = n.attribute("id") {
                servers.entry(id).or_insert(n);
            }
        }
        const XLINK: &str = "http://www.w3.org/1999/xlink";
        let refers = |n: &usvg::roxmltree::Node| {
            let to = n
                .attribute("href")
                .or_else(|| n.attribute((XLINK, "href")))?;
            servers.get(to.trim().strip_prefix('#')?).copied()
        };
        for n in doc.descendants() {
            let Some(name) = transform_of(&n) else {
                continue;
            };
            let mut at = n;
            for _ in 0..16 {
                if at.attribute(name).is_some() {
                    break;
                }
                match refers(&at).filter(|to| transform_of(to) == Some(name)) {
                    Some(to) => at = to,
                    None => break,
                }
            }
            let Some(said) = at.attribute(name).filter(|_| at != n) else {
                continue;
            };
            let start = n.range().start + 1;
            let end = text
                .get(start..)?
                .find(|c: char| c.is_whitespace() || c == '>' || c == '/');
            if let Some(at) = end.map(|e| start + e) {
                let said = said
                    .replace('&', "&amp;")
                    .replace('<', "&lt;")
                    .replace('"', "&quot;");
                edits.push((at..at, format!(" {name}=\"{said}\"")));
            }
        }
    }
    // What a sheet says of it outranks its attribute, and is not looked for.
    let sheets: String = doc
        .descendants()
        .filter(|n| n.has_tag_name("style"))
        .flat_map(|n| n.children())
        .filter_map(|c| c.text())
        .collect::<Vec<_>>()
        .concat()
        .to_ascii_lowercase();
    let said = |n: &usvg::roxmltree::Node, what: &str| -> Option<String> {
        let short = what.split('-').next().unwrap_or(what);
        if sheets.contains(what) || sheets.contains(&format!("{short}:")) {
            return None;
        }
        let css = n.attribute("style").unwrap_or("").to_ascii_lowercase();
        let shorthand = css.split(';').filter_map(|d| d.split_once(':'));
        if short != what && shorthand.into_iter().any(|(k, _)| k.trim() == short) {
            return None;
        }
        let styled = n.attribute("style").and_then(|css| {
            css.split(';')
                .filter_map(|d| d.split_once(':'))
                .filter(|(k, _)| k.trim().eq_ignore_ascii_case(what))
                .map(|(_, v)| v.split('!').next().unwrap_or(v))
                .next_back()
        });
        let value = styled.or_else(|| n.attribute(what))?;
        Some(value.trim().to_ascii_lowercase())
    };
    for t in doc.descendants().filter(|n| n.has_tag_name("text")) {
        // One place for the whole of it, or none: a list is one for each
        // letter, and those of no size have theirs.
        let listed = ["x", "y", "dx", "dy", "rotate"].iter().any(|a| {
            t.attribute(*a)
                .is_some_and(|v| v.trim().contains(|c: char| c.is_whitespace() || c == ','))
        });
        let mut kids = t.children();
        for n in &mut kids {
            if n.is_comment() || n.text().is_some_and(|w| n.is_text() && w.trim().is_empty()) {
                continue;
            }
            if !n.has_tag_name("tspan") {
                break;
            }
            let hidden = said(&n, "display").is_some_and(|d| d == "none");
            let sizeless = !listed
                && said(&n, "font-size").is_some_and(|s| {
                    let number = s.trim_end_matches(|c: char| c.is_ascii_alphabetic() || c == '%');
                    number.trim().parse::<f32>().is_ok_and(|v| v == 0.0)
                })
                && !n.descendants().any(|d| {
                    let placed = ["x", "y", "dx", "dy", "textLength"];
                    placed.iter().any(|a| d.attribute(*a).is_some())
                        || (d != n
                            && (d.has_attribute("font-size")
                                || d.attribute("style").is_some_and(|s| s.contains("font"))))
                });
            if !(hidden || sizeless) {
                break;
            }
            edits.push((n.range(), String::new()));
        }
    }
    if edits.is_empty() {
        return None;
    }
    edits.sort_by_key(|(r, _)| r.start);
    let mut out = String::with_capacity(text.len() + 64);
    let mut from = 0;
    for (range, put) in &edits {
        // (A pattern in a text that is not shown goes with it.)
        if range.start < from {
            continue;
        }
        out.push_str(text.get(from..range.start)?);
        out.push_str(put);
        from = range.end;
    }
    out.push_str(text.get(from..)?);
    Some(out.into_bytes())
}

/// The file with the letters of a word set apart kept apart where a face
/// would join them: `ffi` spaced out is three letters and two gaps, as a
/// browser sets it, and the reader shaped it as one and gave it one gap. A
/// mark that shows nothing goes on each letter, which keeps it from the next
/// and is part of it, with no gap of its own. `None` where no words are set
/// apart.
///
/// Nor for text in a face with no space, for a mark to go by; and for text
/// with a letter its own face lacks, whether set apart or not.
fn letters_apart(
    data: &[u8],
    carried: &std::collections::HashMap<String, Carried>,
) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(data).ok()?;
    let wanting = carried
        .values()
        .any(|c| c.spaceless || c.lacked.iter().any(|c| !c.is_whitespace()));
    if !text.contains("letter-spacing") && !wanting {
        return None;
    }
    let options = usvg::roxmltree::ParsingOptions {
        allow_dtd: true,
        ..Default::default()
    };
    let doc = usvg::roxmltree::Document::parse_with_options(text, options).ok()?;
    // Said in a sheet, it is taken to be of every word no nearer word is of:
    // apart, letters no wider than joined are as good.
    let sheet = doc
        .descendants()
        .filter(|n| n.has_tag_name("style"))
        .flat_map(|n| n.children())
        .filter_map(|c| c.text())
        .any(|css| {
            // (Google's sheet for its icons says it is `normal`.)
            css.split("letter-spacing").skip(1).any(|said| {
                let end = said.find([';', '}']).unwrap_or(said.len());
                let said = said[..end].trim_start_matches([':', ' ', '\t', '\n', '\r']);
                let said = said.split('!').next().unwrap_or("").trim();
                let number = said.trim_end_matches(|c: char| c.is_ascii_alphabetic() || c == '%');
                said != "normal" && number.parse::<f32>() != Ok(0.0)
            })
        });
    let spacing = |n: usvg::roxmltree::Node| -> Option<bool> {
        let styled = n.attribute("style").and_then(|css| {
            css.split(';')
                .filter_map(|d| d.split_once(':'))
                .filter(|(k, _)| k.trim() == "letter-spacing")
                .map(|(_, v)| v.trim())
                .next_back()
        });
        let said = styled.or_else(|| n.attribute("letter-spacing").map(str::trim))?;
        if said == "inherit" {
            return None;
        }
        let number = said.trim_end_matches(|c: char| c.is_ascii_alphabetic() || c == '%');
        Some(number.parse::<f32>().is_ok_and(|v| v != 0.0))
    };
    // The carried face a text is set in: the first its list of families
    // names, said on it, by a sheet or round it.
    let sheets: Vec<String> = doc
        .descendants()
        .filter(|n| n.has_tag_name("style"))
        .map(|n| n.children().filter_map(|c| c.text()).collect())
        .collect();
    let cascade = wanting.then(|| {
        let css: Vec<&str> = sheets.iter().map(String::as_str).collect();
        crate::svg_vars::Cascade::of(&doc, &css, &["font-family", "font"])
    });
    let mut set_in: std::collections::HashMap<usvg::roxmltree::NodeId, Option<&Carried>> =
        Default::default();
    let mut face = |n: usvg::roxmltree::Node| -> Option<&Carried> {
        let cascade = cascade.as_ref()?;
        let n = n.ancestors().find(|a| a.is_element())?;
        *set_in.entry(n.id()).or_insert_with(|| {
            let said = n
                .ancestors()
                .filter(|a| a.is_element())
                .find_map(|a| cascade.family(doc.get_node(a.id())?))?
                .to_lowercase();
            // (A name in another's, "Material Icons" in "Material Icons
            // Outlined", is not that one; and the first of the list may have
            // a size and a weight before it.)
            said.split(',').find_map(|one| {
                let one = one.trim().trim_matches(['"', '\'']).trim();
                carried
                    .iter()
                    .filter(|(name, _)| {
                        one.strip_suffix(name.as_str()).is_some_and(|before| {
                            before.is_empty() || before.ends_with([' ', '"', '\''])
                        })
                    })
                    .max_by_key(|(name, _)| name.len())
                    .map(|(_, of)| of)
            })
        })
    };
    let mut lacking = std::collections::HashMap::new();
    let mut at: Vec<usize> = Vec::new();
    for node in doc.descendants().filter(|n| n.is_text()) {
        let up = || node.ancestors().filter(|a| a.is_element());
        if !up().any(|a| a.tag_name().name() == "text") {
            continue;
        }
        // (A place said letter by letter counts them, and a length to fill
        // is shared among them.)
        let counted = |v: &str| v.split([' ', ',']).filter(|p| !p.is_empty()).count() > 1;
        if up().any(|a| {
            a.has_attribute("textLength")
                || ["x", "y", "dx", "dy", "rotate"]
                    .iter()
                    .any(|k| a.attribute(*k).is_some_and(counted))
        }) || face(node).is_some_and(|f| f.spaceless)
        {
            continue;
        }
        let own = face(node);
        let mut lacks = || {
            let Some(whole) = up().find(|a| a.tag_name().name() == "text") else {
                return false;
            };
            // (Of the whole of it: each part's face is laid over them all.)
            *lacking.entry(whole.id()).or_insert_with(|| {
                whole.descendants().filter(|n| n.is_text()).any(|n| {
                    let said = n.text().unwrap_or("");
                    face(n).is_some_and(|f| said.chars().any(|c| f.lacked.contains(&c)))
                })
            })
        };
        // (An icon's name is one picture, whatever the words beside it lack:
        // apart only where it cannot be made of this face at all.)
        let apart = match own.filter(|f| f.icons) {
            Some(f) => {
                up().find_map(spacing).unwrap_or(false)
                    || node
                        .text()
                        .is_some_and(|t| t.chars().any(|c| f.lacked.contains(&c)))
            }
            None => up().find_map(spacing).unwrap_or(sheet) || (wanting && lacks()),
        };
        if !apart {
            continue;
        }
        let range = node.range();
        let Some(raw) = text.get(range.clone()) else {
            continue;
        };
        if raw.starts_with("<!") {
            continue;
        }
        let mut entity = false;
        let bytes = raw.as_bytes();
        for (i, c) in bytes.iter().enumerate() {
            match c {
                b'&' => entity = true,
                b';' => entity = false,
                // (The last of a part too: the next may go on with the word.)
                c if !entity
                    && c.is_ascii_alphabetic()
                    && bytes.get(i + 1).is_none_or(u8::is_ascii_alphabetic) =>
                {
                    at.push(range.start + i + 1)
                }
                _ => {}
            }
        }
    }
    if at.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(text.len() + at.len() * 3);
    let mut from = 0;
    for i in at {
        out.push_str(&text[from..i]);
        out.push(crate::svg_words::MARK);
        from = i;
    }
    out.push_str(&text[from..]);
    Some(out.into_bytes())
}

/// The file with a space a `<tspan>` begins with said before it, where the
/// text before ends in none: the reader takes the space off a span whatever
/// is before it, and `Hello<tspan> World</tspan>` came in as one word. Not
/// before a span with a place of its own, a new line of a label: the space
/// was no part of the line before, which centred stood half of it aside.
/// `None` where there is none such.
fn spaces_before_spans(data: &[u8]) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(data).ok()?;
    // (A link in it is a span like any other.)
    let linked = text.contains("<text") && text.contains("<a");
    if !linked && !text.contains("tspan") {
        return None;
    }
    let options = usvg::roxmltree::ParsingOptions {
        allow_dtd: true,
        ..Default::default()
    };
    let doc = usvg::roxmltree::Document::parse_with_options(text, options).ok()?;
    let blank = |c: char| matches!(c, ' ' | '\t' | '\n' | '\r');
    let xml = "http://www.w3.org/XML/1998/namespace";
    let not_shown = |a: usvg::roxmltree::Node| {
        a.attribute("display").is_some_and(|v| v.trim() == "none")
            || a.attribute("style").is_some_and(|css| {
                css.split(';')
                    .filter_map(|d| d.split_once(':'))
                    .any(|(k, v)| k.trim() == "display" && v.trim() == "none")
            })
    };
    let mut at: Vec<usize> = Vec::new();
    for block in doc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "text")
    {
        // The words before, how deep they stand, and where they end.
        let mut before: Option<(usize, bool, usize)> = None;
        for node in block.descendants().filter(|n| n.is_text()) {
            let said = node.text().unwrap_or("");
            let within = node.ancestors().take_while(|a| *a != block);
            if said.is_empty()
                || within.clone().any(|a| {
                    a.is_element()
                        && !matches!(a.tag_name().name(), "tspan" | "textPath" | "a" | "tref")
                })
            {
                continue;
            }
            let depth = within.count();
            let kept = node
                .ancestors()
                .find_map(|a| a.attribute((xml, "space")))
                .is_some_and(|v| v == "preserve");
            if let Some((above, ends_blank, end)) = before {
                let placed = node.ancestors().take_while(|a| *a != block).any(|a| {
                    a.range().start >= end && a.attribute("x").is_some_and(|x| !x.trim().is_empty())
                });
                // (Words not shown are read like any others, but a space is
                // not theirs to have seen before them.)
                let hidden = node
                    .ancestors()
                    .take_while(|a| *a != block)
                    .any(|a| a.is_element() && not_shown(a));
                if depth > above
                    && !ends_blank
                    && !kept
                    && !placed
                    && !hidden
                    && said.starts_with(blank)
                {
                    at.push(end);
                }
            }
            before = Some((depth, said.ends_with(blank), node.range().end));
        }
    }
    if at.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(text.len() + at.len());
    let mut kept = 0;
    at.sort_unstable();
    for end in at {
        out.push_str(text.get(kept..end)?);
        out.push(' ');
        kept = end;
    }
    out.push_str(&text[kept..]);
    Some(out.into_bytes())
}

/// The file with sizes said as the reader takes them: a symbol's own width
/// and height given to a use of it that has none (it took the page's, and an
/// icon forty-eight wide filled it); a use's percentages in units (it takes
/// a symbol's of the size it has just worked out, a half of a half); a
/// shape's geometry written in its style, which it passes over; and dashes
/// a shape measures by a length of its own (`pathLength`, as every ring
/// chart does), by the length it is; a percentage in a symbol with a
/// `viewBox`, in that box's units; and a picture's clip said by the parts of
/// its box, of the box it is given and not of what the picture fills.
/// `None` where there is none of it.
fn sizes_as_meant(data: &[u8]) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(data).ok()?;
    let uses = text.contains("<symbol") || text.contains(":symbol");
    let measured = text.contains("pathLength");
    let styled = text.contains("style");
    let clipped = text.contains("clipPathUnits") && text.contains("image");
    if !uses && !measured && !styled && !clipped {
        return None;
    }
    let options = usvg::roxmltree::ParsingOptions {
        allow_dtd: true,
        ..Default::default()
    };
    let doc = usvg::roxmltree::Document::parse_with_options(text, options).ok()?;
    type N<'a, 'b> = usvg::roxmltree::Node<'a, 'b>;
    let number = |v: &str| {
        let v = v.trim();
        let v = v.strip_suffix("px").unwrap_or(v);
        v.trim().parse::<f64>().ok().filter(|n| n.is_finite())
    };
    let styles = |node: N| -> Vec<(String, String)> {
        node.attribute("style")
            .unwrap_or("")
            .split(';')
            .filter_map(|d| d.split_once(':'))
            .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
            .collect()
    };
    let mut changes: Vec<(std::ops::Range<usize>, String)> = Vec::new();
    pictures_clips(text, &doc, &mut changes);
    // An attribute given a value, in its place or after the element's name.
    let mut say = |node: N, name: &str, value: &str| {
        let value = value
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('"', "&quot;")
            .replace('\'', "&apos;");
        if let Some(a) = node.attributes().find(|a| a.name() == name) {
            changes.push((a.range_value(), value));
            return;
        }
        let start = node.range().start;
        let Some(tag) = text.get(start..).filter(|t| t.starts_with('<')) else {
            return;
        };
        let Some(end) = tag.find(|c: char| c.is_whitespace() || c == '/' || c == '>') else {
            return;
        };
        changes.push((start + end..start + end, format!(" {name}=\"{value}\"")));
    };
    let symbols: std::collections::HashMap<&str, N> = doc
        .descendants()
        .filter(|n| n.tag_name().name() == "symbol")
        .filter_map(|n| Some((n.attribute("id")?, n)))
        .collect();
    let root = doc.root_element();
    // The page in its own units, which a percentage is of.
    let page: Option<[f64; 2]> = match root.attribute("viewBox") {
        Some(v) => {
            let v: Vec<f64> = v
                .split([' ', ',', '\n', '\t'])
                .filter_map(|n| n.parse().ok())
                .collect();
            (v.len() == 4).then(|| [v[2], v[3]])
        }
        None => root
            .attribute("width")
            .and_then(number)
            .zip(root.attribute("height").and_then(number))
            .map(|(w, h)| [w, h]),
    };
    // The box a percentage is of: a symbol's own, where it has one, and that
    // of an `svg` in it. (What is in a pattern or a clip is measured from
    // wherever that is used.)
    let held_in = |node: N| -> Option<[f64; 2]> {
        if !uses {
            return None;
        }
        let round = node.ancestors().skip(1).find(|a| {
            matches!(
                a.tag_name().name(),
                "svg" | "symbol" | "pattern" | "marker" | "clipPath" | "mask"
            )
        })?;
        let inside = round.tag_name().name() == "symbol"
            || round.tag_name().name() == "svg"
                && round.ancestors().any(|a| a.tag_name().name() == "symbol");
        if !inside {
            return None;
        }
        let v: Vec<f64> = round
            .attribute("viewBox")?
            .split([' ', ',', '\n', '\t', '\r'])
            .filter(|n| !n.is_empty())
            .map_while(|n| n.parse().ok())
            .collect();
        (v.len() == 4 && v[2] > 0.0 && v[3] > 0.0).then(|| [v[2], v[3]])
    };
    let of_it = |name: &str, value: &str, held: Option<[f64; 2]>| -> Option<String> {
        let [w, h] = held?;
        let part: f64 = value.trim().strip_suffix('%')?.trim().parse().ok()?;
        let whole = match name {
            "x" | "width" | "cx" | "rx" | "x1" | "x2" => w,
            "y" | "height" | "cy" | "ry" | "y1" | "y2" => h,
            _ => ((w * w + h * h) / 2.0).sqrt(),
        };
        Some(format!("{}", part / 100.0 * whole))
    };
    for node in doc.descendants().filter(|n| n.is_element()) {
        let kind = node.tag_name().name();
        if node != root {
            let sizes: &[&str] = match kind {
                "svg" | "rect" | "image" => &["x", "y", "width", "height", "rx", "ry"],
                "circle" | "ellipse" => &["cx", "cy", "r", "rx", "ry"],
                "line" => &["x1", "y1", "x2", "y2"],
                "text" | "tspan" => &["x", "y"],
                _ => &[],
            };
            let held = (!sizes.is_empty()).then(|| held_in(node)).flatten();
            for name in sizes.iter().filter(|_| held.is_some()) {
                let said = match node.attribute(*name) {
                    Some(v) => v,
                    None if kind == "svg" && matches!(*name, "width" | "height") => "100%",
                    None => continue,
                };
                if let Some(put) = of_it(name, said, held) {
                    say(node, name, &put);
                }
            }
        }
        if kind == "use" {
            let href = node
                .attribute(("http://www.w3.org/1999/xlink", "href"))
                .or_else(|| node.attribute("href"))
                .and_then(|h| h.trim().strip_prefix('#'));
            // In a symbol, or a drawing in one, its parts are of that box.
            let held = held_in(node);
            let Some(symbol) = href.and_then(|h| symbols.get(h)) else {
                for name in ["x", "y"] {
                    if let Some(put) = node.attribute(name).and_then(|v| of_it(name, v, held)) {
                        say(node, name, &put);
                    }
                }
                continue;
            };
            if held.is_some() {
                for name in ["x", "y", "width", "height"] {
                    let sized = matches!(name, "width" | "height");
                    let given = node.attribute(name).or_else(|| {
                        let own = symbol.attribute(name).filter(|v| v.trim() != "auto");
                        sized.then(|| own.unwrap_or("100%"))
                    });
                    let Some(value) = given else { continue };
                    match of_it(name, value, held) {
                        Some(put) => say(node, name, &put),
                        None if node.attribute(name).is_none() => say(node, name, value),
                        None => {}
                    }
                }
                continue;
            }
            let on_the_page = node
                .ancestors()
                .skip(1)
                .find(|a| matches!(a.tag_name().name(), "svg" | "symbol"))
                == Some(root);
            for (name, across) in [("x", 0), ("y", 1), ("width", 0), ("height", 1)] {
                let own = node.attribute(name);
                let sized = matches!(name, "width" | "height");
                let value = match own {
                    Some(v) => v,
                    None if sized => match symbol.attribute(name) {
                        Some(v) if v.trim() != "100%" && v.trim() != "auto" => v,
                        _ => continue,
                    },
                    None => continue,
                };
                let part = value
                    .trim()
                    .strip_suffix('%')
                    .and_then(|p| p.trim().parse::<f64>().ok());
                match (part, page) {
                    // (All of it is what it takes with nothing said, and
                    // reads right.)
                    (Some(part), _) if sized && part == 100.0 => {}
                    (Some(part), Some(page)) if on_the_page => {
                        say(node, name, &format!("{}", part / 100.0 * page[across]));
                    }
                    (None, _) if own.is_none() => say(node, name, value),
                    _ => {}
                }
            }
            continue;
        }
        let takes: &[&str] = match kind {
            "rect" => &["x", "y", "width", "height", "rx", "ry"],
            "image" => &["x", "y", "width", "height"],
            "circle" => &["cx", "cy", "r"],
            "ellipse" => &["cx", "cy", "rx", "ry"],
            "path" => &["d"],
            "line" | "polyline" | "polygon" => &[],
            _ => continue,
        };
        let own = styles(node);
        let declared = |name: &str| {
            own.iter()
                .rev()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.trim_end_matches("!important").trim().to_string())
        };
        let mut geometry: std::collections::HashMap<&str, String> = Default::default();
        for &name in takes {
            let Some(value) = declared(name) else {
                continue;
            };
            let value = if name == "d" {
                let inner = value
                    .strip_prefix("path(")
                    .and_then(|v| v.strip_suffix(')'))
                    .map(|v| v.trim().trim_matches(['"', '\'']).to_string());
                match inner {
                    Some(d) => d,
                    None => continue,
                }
            } else if let Some(put) = value
                .ends_with('%')
                .then(|| of_it(name, &value, held_in(node)))
                .flatten()
            {
                put
            } else if number(&value).is_some()
                || value
                    .strip_suffix('%')
                    .is_some_and(|p| p.trim().parse::<f64>().is_ok())
            {
                value
            } else {
                continue;
            };
            say(node, name, &value);
            geometry.insert(name, value);
        }
        let Some(said) = node
            .attribute("pathLength")
            .and_then(number)
            .filter(|l| *l > 0.0)
        else {
            continue;
        };
        let at = |name: &str| {
            geometry
                .get(name)
                .map(String::as_str)
                .or_else(|| node.attribute(name))
        };
        let Some(length) = outline_length(
            kind,
            &|name| at(name).and_then(number),
            at("d"),
            at("points"),
        ) else {
            continue;
        };
        let k = length / said;
        // As it is given: by its style, its attribute, or what it is in.
        let given = |name: &str| {
            node.ancestors().find_map(|a| {
                styles(a)
                    .into_iter()
                    .rev()
                    .find(|(k, _)| k == name)
                    .map(|(_, v)| v)
                    .or_else(|| a.attribute(name).map(str::to_string))
            })
        };
        let scaled = |v: &str| -> Option<String> {
            let parts: Option<Vec<String>> = v
                .split([' ', ',', '\n', '\t'])
                .filter(|p| !p.is_empty())
                .map(|p| number(p).map(|n| format!("{}", n * k)))
                .collect();
            parts.filter(|p| !p.is_empty()).map(|p| p.join(","))
        };
        let Some(dashes) = given("stroke-dasharray").and_then(|v| scaled(&v)) else {
            continue;
        };
        let mut style = node.attribute("style").unwrap_or("").trim().to_string();
        if !style.is_empty() && !style.ends_with(';') {
            style.push(';');
        }
        style.push_str(&format!("stroke-dasharray:{dashes}"));
        if let Some(offset) = given("stroke-dashoffset").and_then(|v| scaled(&v)) {
            style.push_str(&format!(";stroke-dashoffset:{offset}"));
        }
        say(node, "style", &style);
    }
    if changes.is_empty() {
        return None;
    }
    changes.sort_by_key(|(at, _)| at.start);
    let mut out = String::with_capacity(text.len());
    let mut kept = 0;
    for (at, said) in changes {
        if at.start < kept {
            continue;
        }
        out.push_str(text.get(kept..at.start)?);
        out.push_str(&said);
        kept = at.end;
    }
    out.push_str(&text[kept..]);
    Some(out.into_bytes())
}

/// A clip said by the parts of a box (`clipPathUnits="objectBoundingBox"`) on
/// a picture, said again in the picture's own units: the box is what the
/// picture is given to fill, and the reader took what it was drawn over, so
/// one that covers its place was cut off centre and too large.
fn pictures_clips(
    text: &str,
    doc: &usvg::roxmltree::Document,
    changes: &mut Vec<(std::ops::Range<usize>, String)>,
) {
    /// How much may be written for them all.
    const MOST: usize = 4 << 20;
    if !text.contains("objectBoundingBox") {
        return;
    }
    let clips: std::collections::HashMap<&str, usvg::roxmltree::Node> = doc
        .descendants()
        .filter(|n| {
            n.tag_name().name() == "clipPath"
                && n.attribute("clipPathUnits") == Some("objectBoundingBox")
        })
        .filter_map(|n| Some((n.attribute("id")?, n)))
        .collect();
    let mut written = 0;
    for (i, node) in doc.descendants().enumerate() {
        // The picture, or a group of nothing else.
        let picture = match node.tag_name().name() {
            "image" => node,
            "g" | "a" => {
                let mut held = node.children().filter(|c| c.is_element());
                match (held.next(), held.next()) {
                    (Some(p), None)
                        if p.tag_name().name() == "image" && !p.has_attribute("transform") =>
                    {
                        p
                    }
                    _ => continue,
                }
            }
            _ => continue,
        };
        if picture
            .attribute("preserveAspectRatio")
            .is_some_and(|v| v.trim().starts_with("none"))
        {
            continue;
        }
        let style = node.attribute("style").unwrap_or("");
        let in_style = style
            .split(';')
            .filter_map(|d| d.split_once(':'))
            .filter(|(k, _)| k.trim().eq_ignore_ascii_case("clip-path"))
            .map(|(_, v)| v)
            .next_back();
        let named = in_style
            .or_else(|| node.attribute("clip-path"))
            .and_then(|v| v.trim().strip_prefix("url("))
            .and_then(|v| v.split_once(')'))
            .map(|(v, _)| v.trim().trim_matches(['"', '\'']).trim())
            .and_then(|v| v.strip_prefix('#'));
        let Some(clip) = named.and_then(|id| clips.get(id)) else {
            continue;
        };
        let at = |name: &str, none: Option<f64>| match picture.attribute(name) {
            Some(v) => v.trim().trim_end_matches("px").trim().parse().ok(),
            None => none,
        };
        let (Some(x), Some(y), Some(w), Some(h)) = (
            at("x", Some(0.0)),
            at("y", Some(0.0)),
            at("width", None),
            at("height", None),
        ) else {
            continue;
        };
        if !(w > 0.0 && h > 0.0) {
            continue;
        }
        let (Some(first), Some(last)) = (clip.first_child(), clip.last_child()) else {
            continue;
        };
        let Some(inside) = text.get(first.range().start..last.range().end) else {
            continue;
        };
        written += inside.len();
        if written > MOST {
            return;
        }
        let plain = |v: &str| {
            v.replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('"', "&quot;")
        };
        let mut kept = String::new();
        // (Placed by its style, that goes with what is written for it here.)
        let placed = |d: &&str| {
            d.split_once(':')
                .is_some_and(|(k, _)| k.trim().eq_ignore_ascii_case("transform"))
        };
        let clips_style = clip.attribute("style").unwrap_or("");
        let by_style = clips_style.split(';').rfind(placed);
        for a in clip.attributes() {
            if a.name() == "style" {
                let rest: Vec<&str> = clips_style.split(';').filter(|d| !placed(d)).collect();
                kept.push_str(&format!(" style=\"{}\"", plain(&rest.join(";"))));
            } else if a.namespace().is_none()
                && !matches!(a.name(), "id" | "clipPathUnits" | "transform")
            {
                kept.push_str(&format!(" {}=\"{}\"", a.name(), plain(a.value())));
            }
        }
        let own = by_style
            .and_then(|d| d.split_once(':'))
            .map(|(_, v)| v.trim())
            .or(clip.attribute("transform"));
        let own = plain(own.filter(|v| *v != "none").unwrap_or(""));
        let id = format!("chitra-clip-{i}");
        let start = node.range().start;
        let Some(tag) = text.get(start..) else {
            continue;
        };
        let Some(end) = tag.find(|c: char| c.is_whitespace() || c == '/' || c == '>') else {
            continue;
        };
        // (Named with the prefix the clip has, in a file that gives SVG one.)
        let Some(called) = text
            .get(clip.range().start + 1..)
            .and_then(|t| t.split(|c: char| c.is_whitespace() || c == '>').next())
        else {
            continue;
        };
        // (Beside the one it is of: before the picture, it was the first of
        // its group for a style sheet, and the one a `switch` shows.)
        changes.push((
            clip.range().end..clip.range().end,
            format!(
                "<{called} id=\"{id}\" clipPathUnits=\"userSpaceOnUse\"{kept} transform=\"{own} translate({x} {y}) scale({w} {h})\">{inside}</{called}>"
            ),
        ));
        if in_style.is_some() {
            if let Some(a) = node.attributes().find(|a| a.name() == "style") {
                changes.push((
                    a.range_value(),
                    format!(
                        "{};clip-path:url(#{id})",
                        plain(style).trim_end_matches([';', ' '])
                    ),
                ));
            }
        } else if let Some(a) = node.attributes().find(|a| a.name() == "clip-path") {
            changes.push((a.range_value(), format!("url(#{id})")));
        } else {
            changes.push((
                start + end..start + end,
                format!(" clip-path=\"url(#{id})\""),
            ));
        }
    }
}

/// How long the outline of a shape a file writes is, in its own units.
fn outline_length(
    kind: &str,
    size: &dyn Fn(&str) -> Option<f64>,
    d: Option<&str>,
    points: Option<&str>,
) -> Option<f64> {
    use kurbo::Shape;
    const FINE: f64 = 1e-3;
    let length = match kind {
        "circle" => std::f64::consts::TAU * size("r")?,
        "ellipse" => {
            kurbo::Ellipse::new((0.0, 0.0), (size("rx")?, size("ry")?), 0.0).perimeter(FINE)
        }
        "rect" => {
            let (w, h) = (size("width")?, size("height")?);
            let (rx, ry) = (size("rx"), size("ry"));
            let rx = rx.or(ry).unwrap_or(0.0).clamp(0.0, w / 2.0);
            let ry = size("ry").or(size("rx")).unwrap_or(0.0).clamp(0.0, h / 2.0);
            let corners = if rx > 0.0 && ry > 0.0 {
                kurbo::Ellipse::new((0.0, 0.0), (rx, ry), 0.0).perimeter(FINE)
            } else {
                2.0 * (rx + ry) * 2.0
            };
            2.0 * (w - 2.0 * rx) + 2.0 * (h - 2.0 * ry) + corners
        }
        "line" => {
            let of = |n: &str| size(n).unwrap_or(0.0);
            (of("x2") - of("x1")).hypot(of("y2") - of("y1"))
        }
        "polyline" | "polygon" => {
            let n: Vec<f64> = path_numbers(points?).collect();
            let mut at: Vec<[f64; 2]> = n.chunks_exact(2).map(|p| [p[0], p[1]]).collect();
            if kind == "polygon" {
                at.push(*at.first()?);
            }
            at.windows(2)
                .map(|w| (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]))
                .sum()
        }
        "path" => kurbo::BezPath::from_svg(d?).ok()?.perimeter(FINE),
        _ => return None,
    };
    (length.is_finite() && length > 0.0).then_some(length)
}

/// A `filter`'s value with what it names that is not `held` left out, and
/// what is named plainly; `None` where that is what it says already.
fn filter_as_held(value: &str, held: &std::collections::HashSet<&str>) -> Option<String> {
    let mut out = String::new();
    let mut rest = value;
    while let Some(at) = rest.find("url(") {
        out.push_str(&rest[..at]);
        let end = rest[at..].find(')')?;
        let name = rest[at + 4..at + end]
            .trim()
            .trim_matches(['"', '\''])
            .trim();
        match name.strip_prefix('#') {
            // Spelt with an entity, in a sheet read as it is written.
            _ if name.contains('&') => out.push_str(&rest[at..at + end + 1]),
            Some(id) if held.contains(id) => {
                out.push_str("url(#");
                out.push_str(id);
                out.push(')');
            }
            Some(_) => {}
            // Out of the file: left as it stands, for what reads it.
            None => out.push_str(&rest[at..at + end + 1]),
        }
        rest = &rest[at + end + 1..];
    }
    out.push_str(rest);
    if out == value {
        return None;
    }
    // Nothing left of it is no filter.
    Some(if out.replace("!important", "").trim().is_empty() {
        format!("none{}", out.trim())
    } else {
        out
    })
}

/// [`filter_as_held`] for each `filter` said in a style, or a style sheet.
fn filters_in_css(css: &str, held: &std::collections::HashSet<&str>) -> Option<String> {
    let b = css.as_bytes();
    let mut out = String::new();
    let mut kept = 0;
    let mut i = 0;
    // Where a declaration can begin: at the start, and past a `;` or a `{`.
    let mut fresh = true;
    while i < b.len() {
        if b[i..].starts_with(b"/*") {
            i = css[i + 2..].find("*/").map_or(b.len(), |e| i + 2 + e + 2);
            continue;
        }
        if fresh && b[i..].len() > 6 && b[i..i + 6].eq_ignore_ascii_case(b"filter") {
            let after = css[i + 6..].trim_start();
            if after.starts_with(':') {
                let from = css.len() - after.len() + 1;
                let to = css[from..].find([';', '}']).map_or(b.len(), |e| from + e);
                if let Some(said) = filter_as_held(&css[from..to], held) {
                    out.push_str(&css[kept..from]);
                    out.push_str(&said);
                    kept = to;
                }
                i = to;
                continue;
            }
        }
        fresh = match b[i] {
            b';' | b'{' | b'}' => true,
            c if c.is_ascii_whitespace() => fresh,
            _ => false,
        };
        i += 1;
    }
    if kept == 0 {
        return None;
    }
    out.push_str(&css[kept..]);
    Some(out)
}

/// A style sheet with its comments taken out: a comment in a selector
/// ("/*x*/.a") was read as part of an element's name, and the rule was
/// counted as reaching nothing while every shape it named drew the clip.
fn without_comments(sheet: &str) -> String {
    let mut out = String::with_capacity(sheet.len());
    let mut rest = sheet;
    while let Some(at) = rest.find("/*") {
        out.push_str(&rest[..at]);
        out.push(' ');
        rest = rest[at + 2..]
            .find("*/")
            .map_or("", |end| &rest[at + 2 + end + 2..]);
    }
    out.push_str(rest);
    out
}

/// A selector's last part — what the element it picks out is — as its
/// element name and its classes ('.') and ids ('#'), with what it says
/// about state or attributes set aside.
fn last_part(selector: &str) -> (String, Vec<(char, String)>) {
    let last = selector
        .rsplit(|c: char| c.is_whitespace() || matches!(c, '>' | '+' | '~'))
        .find(|p| !p.is_empty())
        .unwrap_or("");
    let last = last.split([':', '[']).next().unwrap_or("");
    let mut name = String::new();
    let mut wanted: Vec<(char, String)> = Vec::new();
    let mut kind = ' ';
    let mut word = String::new();
    for c in last.chars().chain(std::iter::once('.')) {
        if c == '.' || c == '#' {
            if kind == ' ' {
                name = std::mem::take(&mut word);
            } else if !word.is_empty() {
                wanted.push((kind, std::mem::take(&mut word)));
            }
            kind = c;
        } else {
            word.push(c);
        }
    }
    (name, wanted)
}

/// Whether `selector` could match `node`, read loosely: its last part's
/// element name, classes and id, and nothing it says about where the
/// element stands or what state it is in — so it matches at least what
/// a browser would.
fn may_match(selector: &str, node: usvg::roxmltree::Node) -> bool {
    let (name, wanted) = last_part(selector);
    if !name.is_empty() && name != "*" && node.tag_name().name() != name {
        return false;
    }
    let classes = node.attribute("class").unwrap_or("");
    wanted.iter().all(|(kind, word)| match kind {
        '.' => classes.split_whitespace().any(|c| c == word),
        _ => node.attribute("id") == Some(word.as_str()),
    })
}

fn is_shape(node: usvg::roxmltree::Node) -> bool {
    matches!(
        node.tag_name().name(),
        "path"
            | "rect"
            | "circle"
            | "ellipse"
            | "line"
            | "polyline"
            | "polygon"
            | "text"
            | "use"
            | "image"
    )
}

/// The shapes at or under `node`: what a fill set on a group is set on.
fn shapes_under(node: usvg::roxmltree::Node) -> usize {
    node.descendants()
        .filter(|n| n.is_element() && is_shape(*n))
        .count()
}

/// The points of every outline at or under `node`: where a marker set
/// there could stand.
fn points_under(node: usvg::roxmltree::Node) -> usize {
    node.descendants()
        .filter(|n| n.is_element())
        .map(|n| {
            let points = n
                .attribute("points")
                .or_else(|| n.attribute("d"))
                .unwrap_or("");
            numbers_in(points).count() / 2
        })
        .fold(0usize, |a, b| a.saturating_add(b))
        .max(1)
}

/// The most reading a file's style sheets may take, as their length in
/// bytes times their declarations: about ten thousand short rules, read
/// in under a second.
const SVG_STYLE_WORK_MOST: u64 = 4_000_000_000;

/// The most ways a style rule's steps down the page may be tried, times
/// the elements it is tried at (`past_reason`): about a second's reading.
const SVG_SELECTOR_WAYS_MOST: f64 = 2e7;

fn past_reason(data: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(data).ok()?;
    let options = usvg::roxmltree::ParsingOptions {
        allow_dtd: true,
        ..Default::default()
    };
    // What will not parse here will not parse for the reader either,
    // which says so in its own words.
    let doc = usvg::roxmltree::Document::parse_with_options(text, options).ok()?;
    // Style sheets are read in time that grows as their declarations
    // times their length (the CSS reader counts its place from the
    // sheet's start at every declaration): a sheet of 50,000 rules, under
    // a megabyte, held the page for half a minute. Past what reads in
    // about a second, it is said so. A sheet carrying a face as a data
    // address is long with few declarations, and reads at once.
    // Each sheet is read from its own start, so that part of the work is
    // each sheet's length times its own declarations, added up: taken as
    // all their length times all their declarations, fifty sheets of a
    // thousand rules each, read in half a second, were refused. And after
    // each sheet every rule read so far is sorted again, so twenty
    // thousand sheets of one rule each held the page for three seconds:
    // that is counted too, at about what a rule's sorting costs.
    let (mut length, mut declarations, mut rules, mut work) = (0usize, 0usize, 0u64, 0u64);
    for sheet in doc
        .descendants()
        .filter(|n| n.has_tag_name("style"))
        .flat_map(|n| n.children())
        .filter_map(|c| c.text())
    {
        let said = sheet.bytes().filter(|b| matches!(b, b';' | b'}')).count();
        length += sheet.len();
        declarations += said;
        rules += sheet.bytes().filter(|b| *b == b'}').count() as u64;
        work = work
            .saturating_add((sheet.len() as u64).saturating_mul(said as u64))
            .saturating_add(rules.saturating_mul(30));
    }
    if work > SVG_STYLE_WORK_MOST {
        return Some(format!(
            "this file's style sheets are {} KB in {declarations} declarations, past what the editor reads in reason",
            length / 1024
        ));
    }
    // A rule of many steps down through the page (`x g g g …`) is matched
    // by trying every way its steps can fall among an element's
    // ancestors: one of fourteen steps over groups nested thirty-two deep,
    // 377 bytes, held the page for most of a minute. The ways are counted
    // as the reader would try them, for the deepest element, and past
    // what is read in reason the file is said to be.
    // How many elements stand at each depth.
    let mut at_depth: Vec<f64> = Vec::new();
    for n in doc.descendants().filter(|n| n.is_element()) {
        let d = n.ancestors().filter(|a| a.is_element()).count();
        if at_depth.len() <= d {
            at_depth.resize(d + 1, 0.0);
        }
        at_depth[d] += 1.0;
    }
    let choose = |n: usize, k: usize| -> f64 {
        if k > n {
            return 0.0;
        }
        (0..k).fold(1.0, |acc, i| acc * (n - i) as f64 / (k - i) as f64)
    };
    // The ways a rule of `down` steps is tried, over every element.
    let ways = |down: usize| -> f64 {
        at_depth
            .iter()
            .enumerate()
            .map(|(d, count)| count * choose(d, down).max(1.0))
            .sum()
    };
    for sheet in doc
        .descendants()
        .filter(|n| n.has_tag_name("style"))
        .flat_map(|n| n.children())
        .filter_map(|c| c.text())
    {
        // Each selector read as what stands between the last brace or
        // semicolon and the brace that opens its rule — so one inside an
        // at-rule's block is read too — with comments left out and quoted
        // strings read as strings, as the reader reads them: a brace in a
        // comment hid the rule after it, and a semicolon or a "/*" inside
        // a quoted attribute value hid the steps before it, each holding
        // the engine most of a minute.
        let mut plain = String::with_capacity(sheet.len());
        let mut cuts = Vec::new();
        let mut chars = sheet.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '/' if chars.peek() == Some(&'*') => {
                    chars.next();
                    let mut last = ' ';
                    for c in chars.by_ref() {
                        if last == '*' && c == '/' {
                            break;
                        }
                        last = c;
                    }
                    plain.push(' ');
                }
                '"' | '\'' => {
                    // The string stands as one word of its selector.
                    plain.push('s');
                    while let Some(d) = chars.next() {
                        if d == '\\' {
                            chars.next();
                        } else if d == c || d == '\n' {
                            break;
                        }
                    }
                }
                '{' | '}' | ';' => {
                    cuts.push((plain.len(), c));
                    plain.push(c);
                }
                _ => plain.push(c),
            }
        }
        // And as the reader itself reads them: its own parser asked for the
        // rules it will match, each counted by the steps down it takes. A
        // reading of one's own can always be told apart from the reader's —
        // an apostrophe in an unquoted `url(it's)` hid the rule after it
        // from the reading above — so the reader's is asked as well.
        for rule in simplecss::StyleSheet::parse(sheet).rules {
            let down = format!("{:?}", rule.selector).matches("Descendant").count();
            if down > 3 && ways(down) > SVG_SELECTOR_WAYS_MOST {
                return Some(
                    "a style rule in this file reaches down through its nesting more ways than the editor reads in reason"
                        .to_string(),
                );
            }
        }
        let mut selectors_of = Vec::new();
        let mut from = 0;
        for (i, c) in cuts {
            if c == '{' {
                selectors_of.push(&plain[from..i]);
            }
            from = i + 1;
        }
        for selectors in selectors_of {
            for selector in selectors.split(',') {
                let words: Vec<&str> = selector.split_whitespace().collect();
                let joins = words
                    .iter()
                    .filter(|w| matches!(**w, ">" | "+" | "~"))
                    .count();
                let steps = words.len().saturating_sub(joins);
                let down = steps.saturating_sub(1).saturating_sub(joins);
                if down > 3 && ways(down) > SVG_SELECTOR_WAYS_MOST {
                    return Some(
                        "a style rule in this file reaches down through its nesting more ways than the editor reads in reason"
                            .to_string(),
                    );
                }
            }
        }
    }
    // Text comes in as the outlines of its letters, a few thousand
    // numbers each: eight thousand letters took a quarter of a minute and
    // a 28 MB document, and half a million never came in at all. Past
    // what can be brought in in reason, it is said so.
    // Counted as they will be drawn: text kept in `defs` or a `symbol`
    // only where a `use` reaches for it, as many times as it is reached
    // for, and none of what is not shown. Counted as written, a library
    // of unused labels was refused, and one label used sixty times came
    // in and held the page for two minutes.
    let mut counted = Letters::of(&doc);
    let letters = counted
        .drawn(doc.root_element(), 0, false)
        .saturating_add(counted.sheets(&doc));
    if counted.deep {
        return Some(
            "this file refers to what it refers to more than 128 deep, which is past what the editor follows"
                .into(),
        );
    }
    if letters > SVG_LETTERS_MOST {
        return Some(format!(
            "this file sets {letters} letters of text, and text comes in as the outlines of its \
             letters: more than {SVG_LETTERS_MOST} is more than the editor brings in"
        ));
    }
    let not_numbers = [
        "id",
        "class",
        "href",
        "lang",
        "title",
        "font-family",
        "version",
    ];
    // Outlines are the one thing a file holds that the page keeps whole, and
    // several times over while it is read: a quarter of a megabyte that
    // unpacked to a single path of a hundred and forty stopped the engine.
    let drawn = || {
        doc.descendants()
            .filter(|n| n.is_element())
            .flat_map(|n| n.attributes())
            .filter(|a| matches!(a.name(), "d" | "points"))
            .map(|a| a.value())
    };
    let outlines: usize = drawn().map(str::len).sum();
    if outlines > SVG_OUTLINES_MOST {
        return Some(format!(
            "this file holds {} MB of outlines, more than the editor brings in",
            outlines / 1_000_000
        ));
    }
    // (A point takes two characters at the least, and a curve twelve.)
    if drawn().any(|d| d.len() > 2_000_000 && drawn_points(d) > SVG_PATH_POINTS_MOST) {
        return Some(
            "one path of this file is drawn through more points than the editor can take in: \
             split it into several"
                .to_string(),
        );
    }
    for node in doc.descendants().filter(|n| n.is_element()) {
        for a in node.attributes() {
            let name = a.name();
            if a.namespace()
                .is_some_and(|ns| ns != "http://www.w3.org/2000/svg")
                || not_numbers.contains(&name)
                || name.starts_with("aria-")
                || name.starts_with("data-")
                || a.value().trim_start().starts_with("data:")
            {
                continue;
            }
            // Path data and transforms are read as SVG reads them: a
            // letter is a command between numbers, and a sign or a second
            // point starts the next — "100-1e20" is two numbers, which a
            // minifier writes, and "C1e20" one after a command.
            let pathlike = matches!(
                name,
                "d" | "points" | "transform" | "viewBox" | "gradientTransform" | "patternTransform"
            );
            let found = if pathlike {
                path_numbers(a.value()).find(|x| !x.is_finite() || x.abs() > SVG_NUMBER_MOST)
            } else {
                // What is inside `url(…)` is a name, not numbers: an id
                // written as a UUID, "#g-ab12-345678901234", was refused
                // as minus three hundred billion.
                let named = names_out(a.value());
                let past = numbers_in(&named).find(|x| !x.is_finite() || x.abs() > SVG_NUMBER_MOST);
                past
            };
            if let Some(x) = found {
                return Some(format!(
                    "this file says {x:e} in `{name}`, which is past anything a drawing holds"
                ));
            }
        }
        if node.tag_name().name() == "style" {
            let sheet: String = node
                .descendants()
                .filter_map(|n| n.text())
                .map(|t| names_out(&without_urls(t)))
                .collect();
            let past = numbers_in(&sheet).find(|x| !x.is_finite() || x.abs() > SVG_NUMBER_MOST);
            if let Some(x) = past {
                return Some(format!(
                    "this file's style sheet says {x:e}, which is past anything a drawing holds"
                ));
            }
        }
        if node.tag_name().name() == "image" {
            let side = |n: &str| node.attribute(n).and_then(|v| numbers_in(v).next());
            if let (Some(w), Some(h)) = (side("width"), side("height")) {
                let (w, h) = (w.abs(), h.abs());
                if w > 0.0 && h > 0.0 && (w / h).max(h / w) > IMAGE_SHAPE_MOST {
                    return Some(format!(
                        "this file has a picture {w} by {h}, which cannot be placed"
                    ));
                }
            }
        }
    }
    None
}

/// The numbers written in an attribute or a style sheet: a sign, digits,
/// a point and an exponent, standing on their own — not the tail of a
/// name, and not a colour in hex.
/// The numbers in path data, a list of points or a transform, as SVG's
/// grammar reads them: an optional sign, digits with at most one point,
/// an optional exponent; anything else — a command letter, a comma,
/// a bracket — stands between them.
fn path_numbers(text: &str) -> impl Iterator<Item = f64> + '_ {
    let b = text.as_bytes();
    let mut i = 0;
    std::iter::from_fn(move || {
        while i < b.len() {
            let c = b[i];
            if !(c.is_ascii_digit() || c == b'.' || c == b'-' || c == b'+') {
                i += 1;
                continue;
            }
            let s = i;
            if c == b'-' || c == b'+' {
                i += 1;
            }
            let mut digits = 0;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
                digits += 1;
            }
            if i < b.len() && b[i] == b'.' {
                i += 1;
                while i < b.len() && b[i].is_ascii_digit() {
                    i += 1;
                    digits += 1;
                }
            }
            if digits == 0 {
                // A sign or a point on its own.
                i = s + 1;
                continue;
            }
            if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
                let mut j = i + 1;
                if j < b.len() && (b[j] == b'-' || b[j] == b'+') {
                    j += 1;
                }
                if j < b.len() && b[j].is_ascii_digit() {
                    while j < b.len() && b[j].is_ascii_digit() {
                        j += 1;
                    }
                    i = j;
                }
            }
            if let Ok(x) = text[s..i].parse::<f64>() {
                return Some(x);
            }
        }
        None
    })
}

fn numbers_in(text: &str) -> impl Iterator<Item = f64> + '_ {
    let b = text.as_bytes();
    let mut i = 0;
    std::iter::from_fn(move || {
        while i < b.len() {
            let starts = b[i].is_ascii_digit()
                || (b[i] == b'.' && b.get(i + 1).is_some_and(u8::is_ascii_digit))
                || ((b[i] == b'-' || b[i] == b'+')
                    && b.get(i + 1)
                        .is_some_and(|c| c.is_ascii_digit() || *c == b'.'));
            // A sign straight after a digit begins another number, and
            // so does a second point: "1.5.5e20" is 1.5 and .5e20, as SVG
            // reads it, where read whole it was no number and passed.
            let stands = i == 0
                || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'#' || b[i - 1] == b'_')
                || ((b[i] == b'-' || b[i] == b'+' || b[i] == b'.') && b[i - 1].is_ascii_digit());
            if !(starts && stands) {
                // A number run on from a letter (a path's "M10.12", a
                // name's "a1") is passed over whole: stepped through a
                // byte at a time, its decimals were read as a number of
                // their own, and a chart written to fifteen places was
                // refused for saying 10^14.
                if starts {
                    i += 1;
                    while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'.') {
                        i += 1;
                    }
                } else {
                    i += 1;
                }
                continue;
            }
            let s = i;
            if b[i] == b'-' || b[i] == b'+' {
                i += 1;
            }
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            if i < b.len() && b[i] == b'.' {
                i += 1;
                while i < b.len() && b[i].is_ascii_digit() {
                    i += 1;
                }
            }
            if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
                let mut j = i + 1;
                if j < b.len() && (b[j] == b'-' || b[j] == b'+') {
                    j += 1;
                }
                if j < b.len() && b[j].is_ascii_digit() {
                    while j < b.len() && b[j].is_ascii_digit() {
                        j += 1;
                    }
                    i = j;
                }
            }
            // A run of hex digits after this, to the end of the word, is
            // a colour or a name, not a number with something after it.
            // ("99999999999cm" is a number in centimetres: its "c" was
            // taken for the end of a colour.)
            if i < b.len() && b[i].is_ascii_alphanumeric() && !matches!(b[i], b'e' | b'E') {
                let hexish = b[i..].iter().take_while(|c| c.is_ascii_hexdigit()).count();
                let whole = !b
                    .get(i + hexish)
                    .is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_');
                if hexish > 0 && whole && text[s..i].chars().all(|c| c.is_ascii_hexdigit()) {
                    i += hexish;
                    continue;
                }
            }
            if let Ok(x) = text[s..i].parse::<f64>() {
                // In the unit it is written in, as pixels: a spacing of
                // ten billion centimetres is nearer four hundred billion.
                let unit = |u: &[u8]| b[i..].len() >= 2 && b[i..i + 2].eq_ignore_ascii_case(u);
                let per = if unit(b"cm") {
                    96.0 / 2.54
                } else if unit(b"mm") {
                    96.0 / 25.4
                } else if unit(b"in") {
                    96.0
                } else if unit(b"pc") {
                    16.0
                } else if unit(b"pt") {
                    96.0 / 72.0
                } else if unit(b"em") || unit(b"ex") || unit(b"re") || unit(b"ch") {
                    // Sizes of a face, taken at the usual 16 pixels: a
                    // spacing of nine hundred million em passed as nine
                    // hundred million pixels and held the editor minutes.
                    16.0
                } else if unit(b"vw") || unit(b"vh") || unit(b"vm") {
                    // Hundredths of a window, taken as a large one's.
                    20.0
                } else {
                    1.0
                };
                return Some(x * per);
            }
        }
        None
    })
}

/// The region a `mask` lets through, where the mask is only a region.
///
/// An SVG mask is greyscale: coverage is the luminance (or the alpha) of
/// whatever is drawn in it, so a mask painted in grey fades what it
/// covers and a mask with a gradient in it fades it unevenly. That comes
/// in as a raster mask on a group of its own (`soft_mask`, `walk`).
///
/// What is carried as a region instead is the common case: a mask drawn
/// as opaque white shapes, which is a region and nothing more. Used that
/// way a mask is a clip with a different spelling, and it stays one — an
/// outline that can be edited, and no group the file did not need.
///
/// Every condition below is a guard rather than a nicety: fail any of
/// them and the answer is `None`, which is exactly what happened before
/// this existed. A fill that is not white, not opaque, or a gradient; a
/// group or shape that is faded; anything with an effect or a stroke on
/// it — each of those is grey somewhere, and a region would be wrong
/// about it in the direction of showing too much.
fn mask_rings(group: &usvg::Group, truth: Option<usvg::Transform>) -> Option<Vec<Vec<[f32; 2]>>> {
    mask_region(
        group.mask()?,
        truth.unwrap_or_else(|| group.abs_transform()),
    )
}

/// Whether a mask is a region and nothing more: what is drawn in it, and
/// the mask on it as well. (A grey mask on a white one was let go of, and
/// the layer showed whole where it was faded.)
fn is_region(m: &usvg::Mask) -> bool {
    region_only(m.root(), m.kind()) && m.mask().is_none_or(is_region)
}

/// How many turns from letting through to holding back and again a mask is
/// followed through as shapes.
const TURNS_MOST: usize = 64;

/// And how many pieces, of how many points in all, it is cut out in.
const PIECES_MOST: usize = 96;
const POINTS_MOST: usize = 4000;

fn within_reason(group: &usvg::Group, left: &mut (usize, usize)) -> bool {
    group.children().iter().all(|child| match child {
        usvg::Node::Group(g) => within_reason(g, left),
        usvg::Node::Path(p) => {
            let points = p.data().points().len();
            match (left.0.checked_sub(1), left.1.checked_sub(points)) {
                (Some(pieces), Some(points)) => {
                    *left = (pieces, points);
                    true
                }
                _ => false,
            }
        }
        _ => false,
    })
}

/// The region of a mask that holds some of it back again: a white box with
/// a badge in black on it, which is how icons cut one shape out of another.
/// Each piece in the order it is painted, the white added and the black
/// taken away. `None` where anything in it is a shade.
///
/// (It came in as a picture of the mask before, as fine as the page: an
/// icon 24 pixels wide was cut in steps a pixel tall however large it was
/// then drawn.)
fn cut_region(m: &usvg::Mask) -> Option<Vec<Vec<[f32; 2]>>> {
    use chitrakar_render::boolean::{combine_or_nudge, BoolOp};
    if m.kind() != usvg::MaskType::Luminance {
        return None;
    }
    // Asked before any of it is worked out: a halftone's thousands of dots
    // cut out of a page held it for minutes, and as a picture are as well
    // seen.
    let mut left = (PIECES_MOST, POINTS_MOST);
    within_reason(m.root(), &mut left).then_some(())?;
    let mut pieces = Vec::new();
    painted_pieces(m.root(), &mut pieces).then_some(())?;
    let mut acc: Vec<Vec<[f32; 2]>> = Vec::new();
    let mut turns = 0;
    let mut pieces = pieces.into_iter().peekable();
    while let Some((shows, first)) = pieces.next() {
        let mut run = vec![first];
        while let Some((_, more)) = pieces.next_if(|(s, _)| *s == shows) {
            run.push(more);
        }
        turns += 1;
        if turns > TURNS_MOST {
            return None;
        }
        acc = match (acc.is_empty(), shows) {
            (true, true) => joined(run),
            (true, false) => acc,
            (false, true) => {
                let mut all = vec![acc];
                all.append(&mut run);
                joined(all)
            }
            (false, false) => combine_or_nudge(&acc, &joined(run), BoolOp::Subtract)?,
        };
    }
    Some(acc)
}

/// Everything painted in a mask, in order: whether it lets through or
/// holds back, and where it is. `false` where any of it does neither
/// wholly.
fn painted_pieces(group: &usvg::Group, out: &mut Vec<(bool, Vec<Vec<[f32; 2]>>)>) -> bool {
    if group.opacity().get() < 1.0 || !group.filters().is_empty() || group.mask().is_some() {
        return false;
    }
    let outright = |paint: &usvg::Paint, opacity: f32| match paint {
        usvg::Paint::Color(c) if opacity >= 1.0 => match (c.red, c.green, c.blue) {
            (255, 255, 255) => Some(true),
            (0, 0, 0) => Some(false),
            _ => None,
        },
        _ => None,
    };
    for child in group.children() {
        match child {
            usvg::Node::Group(g) => {
                if g.blend_mode() != usvg::BlendMode::Normal {
                    return false;
                }
                let from = out.len();
                if !painted_pieces(g, out) {
                    return false;
                }
                if let Some(clip) = clip_rings(g, None) {
                    for (_, piece) in &mut out[from..] {
                        *piece = narrowed(std::mem::take(piece), clip.clone()).unwrap_or_default();
                    }
                }
            }
            usvg::Node::Path(p) if !p.is_visible() => {}
            usvg::Node::Path(p) => {
                let fill = match p.fill() {
                    None => None,
                    Some(f) => match outright(f.paint(), f.opacity().get()) {
                        Some(shows) => Some((shows, fill_region(p))),
                        None => return false,
                    },
                };
                let line = match p.stroke() {
                    None => None,
                    Some(s) => {
                        let Some(shows) = outright(s.paint(), s.opacity().get()) else {
                            return false;
                        };
                        let Some(rings) = stroke_rings(p, s, p.abs_transform()) else {
                            return false;
                        };
                        Some((shows, rings))
                    }
                };
                let both = match p.paint_order() {
                    usvg::PaintOrder::FillAndStroke => [fill, line],
                    usvg::PaintOrder::StrokeAndFill => [line, fill],
                };
                out.extend(both.into_iter().flatten().filter(|(_, r)| !r.is_empty()));
            }
            usvg::Node::Text(_) | usvg::Node::Image(_) => return false,
        }
    }
    true
}

/// Regions as one that shows wherever any of them does. Pieces that do not
/// reach each other are only put side by side, and those that do are joined
/// by halves: joined one after another into all that came before, a clip of
/// ten thousand halftone dots held the page for minutes.
fn joined(pieces: Vec<Vec<Vec<[f32; 2]>>>) -> Vec<Vec<[f32; 2]>> {
    use chitrakar_render::boolean::{combine_or_nudge, nonzero_as_even_odd_or, BoolOp};
    type Region = Vec<Vec<[f32; 2]>>;
    fn halves(pieces: &[Region]) -> Option<Region> {
        match pieces {
            [] => Some(Vec::new()),
            [one] => Some(one.clone()),
            _ => {
                let (a, b) = pieces.split_at(pieces.len() / 2);
                combine_or_nudge(&halves(a)?, &halves(b)?, BoolOp::Union)
            }
        }
    }
    // Many at once are said as one path filled by winding, each piece's
    // outlines turned one way and the holes in it the other, which is traced
    // in one go: a thousand overlapping dots joined two by two were seconds.
    // (Fewer are joined by halves, which stands shapes that run along one
    // another better.)
    fn wound(piece: &Region) -> Region {
        let inside = |p: [f32; 2], ring: &[[f32; 2]]| {
            let mut odd = false;
            for i in 0..ring.len() {
                let (a, b) = (ring[i], ring[(i + 1) % ring.len()]);
                if (a[1] > p[1]) != (b[1] > p[1])
                    && p[0] < a[0] + (p[1] - a[1]) / (b[1] - a[1]) * (b[0] - a[0])
                {
                    odd = !odd;
                }
            }
            odd
        };
        // Crossing nothing first, so what is within what is a whole answer.
        let piece = chitrakar_render::boolean::told_apart(piece);
        let turned = |(i, ring): (usize, &Vec<[f32; 2]>)| {
            let within = piece
                .iter()
                .enumerate()
                .filter(|(j, other)| *j != i && inside(ring[0], other))
                .count();
            let area: f32 = (0..ring.len())
                .map(|k| {
                    let (p, q) = (ring[k], ring[(k + 1) % ring.len()]);
                    p[0] * q[1] - q[0] * p[1]
                })
                .sum();
            let mut ring = ring.clone();
            if (area > 0.0) != (within % 2 == 0) {
                ring.reverse();
            }
            ring
        };
        piece.iter().enumerate().map(turned).collect()
    }
    fn one_of(pieces: &[Region]) -> Region {
        if pieces.len() <= 256 {
            if let Some(done) = halves(pieces) {
                return done;
            }
        }
        let rings: Region = pieces.iter().flat_map(wound).collect();
        let lost = std::cell::Cell::new(false);
        match nonzero_as_even_odd_or(&rings, &|c| {
            let (lo, hi) = c
                .iter()
                .flatten()
                .flatten()
                .fold((f32::MAX, f32::MIN), |(lo, hi), v| (lo.min(*v), hi.max(*v)));
            // As finely as a thousand pixels across would show it.
            let fine = (1024.0 / (hi - lo).max(1e-6)).max(1.0);
            let drawn = chitrakar_render::nonzero_on_grid_at(c, fine);
            lost.set(lost.get() || drawn.is_none());
            drawn
        }) {
            Some(done) if !lost.get() => done,
            // Nowhere wound twice: side by side they say the same.
            None if !lost.get() => rings,
            _ => halves(pieces).unwrap_or(rings),
        }
    }
    let boxes: Vec<[f32; 4]> = pieces
        .iter()
        .map(|piece| {
            piece
                .iter()
                .flatten()
                .fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |b, p| {
                    [
                        b[0].min(p[0]),
                        b[1].min(p[1]),
                        b[2].max(p[0]),
                        b[3].max(p[1]),
                    ]
                })
        })
        .collect();
    // Which cluster each piece is in, swept across by their left edges.
    let mut owner: Vec<usize> = (0..pieces.len()).collect();
    fn root(owner: &mut [usize], mut i: usize) -> usize {
        while owner[i] != i {
            owner[i] = owner[owner[i]];
            i = owner[i];
        }
        i
    }
    let mut order: Vec<usize> = (0..pieces.len()).collect();
    order.sort_by(|&i, &j| boxes[i][0].total_cmp(&boxes[j][0]));
    for (k, &i) in order.iter().enumerate() {
        for &j in &order[k + 1..] {
            if boxes[j][0] > boxes[i][2] {
                break;
            }
            if boxes[i][1] <= boxes[j][3] && boxes[j][1] <= boxes[i][3] {
                let (a, b) = (root(&mut owner, i), root(&mut owner, j));
                owner[a] = b;
            }
        }
    }
    let mut clusters: std::collections::BTreeMap<usize, Vec<Region>> = Default::default();
    // In the sweep's order, so that the halves are neighbours.
    for i in order {
        clusters
            .entry(root(&mut owner, i))
            .or_default()
            .push(pieces[i].clone());
    }
    clusters.into_values().flat_map(|c| one_of(&c)).collect()
}

type Region = Vec<Vec<[f32; 2]>>;
thread_local! {
    /// What each mask of the file being read is as a region, by where it is
    /// in the tree, and `None` for one that is not.
    static MASK_REGIONS: std::cell::RefCell<std::collections::HashMap<usize, Option<Region>>> =
        Default::default();
}

/// One mask's region placed by `at`, the referring group's placement, and
/// narrowed by the mask on it, if that is a region too.
///
/// The mask on a mask is usvg's `Mask::mask`, which a reader applies in
/// the same space as the first. It used to be looked for on the mask's
/// *contents* instead, where usvg never puts it, so it was never applied.
fn mask_region(m: &usvg::Mask, at: usvg::Transform) -> Option<Vec<Vec<[f32; 2]>>> {
    // Once for all that wear it: worked out for each, a mask of a hundred
    // pieces on two hundred tiles took half a minute.
    let key = std::ptr::from_ref(m) as usize;
    let mut acc = match MASK_REGIONS.with(|r| r.borrow().get(&key).cloned()) {
        Some(known) => known?,
        None => {
            let made = if is_region(m) {
                let mut rings: Vec<Vec<Vec<[f32; 2]>>> = Vec::new();
                collect_clip(m.root(), true, &mut rings);
                Some(joined(rings))
            } else if m.mask().is_none() {
                cut_region(m)
            } else {
                None
            };
            MASK_REGIONS.with(|r| r.borrow_mut().insert(key, made.clone()));
            made?
        }
    };
    // Nothing drawn in it lets nothing through.
    if acc.is_empty() {
        return Some(acc);
    }
    // A mask has a region of its own outside which it lets nothing
    // through, whatever is drawn in it.
    let r = m.rect();
    let bounds = vec![vec![
        [r.left(), r.top()],
        [r.right(), r.top()],
        [r.right(), r.bottom()],
        [r.left(), r.bottom()],
    ]];
    acc = placed(narrowed(acc, bounds)?, at);
    // And a mask on the mask narrows it again.
    if let Some(inner) = m.mask().and_then(|inner| mask_region(inner, at)) {
        acc = narrowed(acc, inner)?;
    }
    Some(acc)
}

/// A clip's or a mask's region carried from the space of the group that
/// refers to it to the document's. usvg leaves what is inside a clip
/// path or a mask in that group's own user space — the one clip path can
/// serve any number of groups, each placed differently — so the region
/// came out where the group would be with no placement at all: a frame
/// exported and brought back in was cut to a rectangle at the page's
/// corner rather than its own.
fn placed(rings: Vec<Vec<[f32; 2]>>, t: usvg::Transform) -> Vec<Vec<[f32; 2]>> {
    rings
        .into_iter()
        .map(|ring| {
            ring.into_iter()
                .map(|[x, y]| {
                    let mut p = usvg::tiny_skia_path::Point::from_xy(x, y);
                    t.map_point(&mut p);
                    [p.x, p.y]
                })
                .collect()
        })
        .collect()
}

/// Whether everything in a mask is fully showing, so its coverage is a
/// yes or a no rather than a shade.
fn region_only(group: &usvg::Group, kind: usvg::MaskType) -> bool {
    if group.opacity().get() < 1.0
        || !group.filters().is_empty()
        || group.mask().is_some_and(|m| !is_region(m))
    {
        return false;
    }
    group.children().iter().all(|child| match child {
        usvg::Node::Group(g) => region_only(g, kind),
        usvg::Node::Path(p) => {
            if !p.is_visible() || p.stroke().is_some() {
                return false;
            }
            let Some(f) = p.fill() else { return false };
            if f.opacity().get() < 1.0 {
                return false;
            }
            match f.paint() {
                // A luminance mask reads how light the paint is, so only
                // white shows everything; an alpha mask does not care
                // what colour it is, only that it is opaque.
                usvg::Paint::Color(c) => {
                    kind == usvg::MaskType::Alpha || (c.red, c.green, c.blue) == (255, 255, 255)
                }
                _ => false,
            }
        }
        // Text and pictures in a mask are shades as far as this is
        // concerned: an outline is antialiased and a photograph is grey
        // nearly everywhere.
        usvg::Node::Text(_) | usvg::Node::Image(_) => false,
    })
}

/// A region narrowed to where another one also is: no rings where the
/// two do not meet — what shows through both is nothing — and left as it
/// was where the meeting cannot be traced, which is the one case it is
/// not known. Always `Some`; an `Option` so a caller can pass it on.
///
/// Two regions that do not meet used to leave the region as it was, so a
/// mask drawn wholly outside its own rectangle — or a clip path cut by a
/// clip it does not meet — let everything through where it lets nothing.
fn narrowed(region: Vec<Vec<[f32; 2]>>, by: Vec<Vec<[f32; 2]>>) -> Option<Vec<Vec<[f32; 2]>>> {
    use chitrakar_render::boolean::{combine_or_nudge, BoolOp};
    if region.is_empty() || by.is_empty() {
        return Some(Vec::new());
    }
    Some(combine_or_nudge(&region, &by, BoolOp::Intersect).unwrap_or(region))
}

/// A clip that is one upright rectangle, as its box: what a frame, an
/// artboard or a chart's axes clip to.
fn rect_of(rings: &[Vec<[f32; 2]>]) -> Option<[f32; 4]> {
    let [ring] = rings else { return None };
    let pts: Vec<[f32; 2]> = {
        let mut v = ring.clone();
        if v.len() > 1 && v.first() == v.last() {
            v.pop();
        }
        v
    };
    if pts.len() != 4 {
        return None;
    }
    let (x0, x1) = pts
        .iter()
        .fold((f32::MAX, f32::MIN), |(a, b), p| (a.min(p[0]), b.max(p[0])));
    let (y0, y1) = pts
        .iter()
        .fold((f32::MAX, f32::MIN), |(a, b), p| (a.min(p[1]), b.max(p[1])));
    let on_edge = |v: f32, a: f32, b: f32| (v - a).abs() < 1e-3 || (v - b).abs() < 1e-3;
    pts.iter()
        .all(|p| on_edge(p[0], x0, x1) && on_edge(p[1], y0, y1))
        .then_some([x0, y0, x1, y1])
}

/// The region a group is seen through, in document space, or `None` for
/// a group with no clip; an empty region shows nothing.
///
/// A clip path is a set of outlines and the content shows where they
/// cover — usvg has already resolved which outlines and put the whole
/// placement into their absolute transforms, so what comes back here is
/// polygons in the same space the shapes are in. `clipPathUnits`,
/// nesting on the clip itself and a clip referring to another clip are
/// all resolved by then as well; a clip *on* the clip path narrows it,
/// which is an intersection like any other.
fn clip_rings(group: &usvg::Group, truth: Option<usvg::Transform>) -> Option<Vec<Vec<[f32; 2]>>> {
    clip_region(
        group.clip_path()?,
        truth.unwrap_or_else(|| clip_placement(group)),
    )
}

/// Where a clipped group truly stands. The group usvg makes for a
/// `<use>` of a `<symbol>` — the symbol's viewport as a clip — carries
/// the `<use>`'s transform but is given its parent's absolute transform,
/// so the viewport was laid unmoved by it: a symbol placed with a
/// translate showed a corner, and Illustrator's instances (placed by a
/// matrix on the `<use>`) showed nothing. Its one child is the `<use>`
/// itself, transform reset and placed right, so that child's absolute
/// transform is the group's. Anywhere else a child of no transform of
/// its own stands where its group does, so this is the same answer.
fn clip_placement(group: &usvg::Group) -> usvg::Transform {
    group
        .children()
        .iter()
        .find_map(|c| match c {
            usvg::Node::Group(g) if g.transform().is_identity() => Some(g.abs_transform()),
            _ => None,
        })
        .unwrap_or_else(|| group.abs_transform())
}

/// One clip path's region placed by `at`, the referring group's
/// placement, and narrowed by the clip path on it.
///
/// The clip on a clip path is usvg's `ClipPath::clip_path`, applied by a
/// reader in the referring group's space — without the first clip path's
/// own `transform`. It used to be looked for on the clip path's
/// *contents*, where usvg never puts it, so a clip path cut by another
/// let through everything the first one did.
fn clip_region(cp: &usvg::ClipPath, at: usvg::Transform) -> Option<Vec<Vec<[f32; 2]>>> {
    let mut rings: Vec<Vec<Vec<[f32; 2]>>> = Vec::new();
    collect_clip(cp.root(), false, &mut rings);
    // A clip path with no outlines in it shows nothing.
    if rings.is_empty() {
        return Some(Vec::new());
    }
    // The outlines of a clip path show where *any* of them covers, which
    // is their union — not the even-odd of one compound shape.
    let mut acc = joined(rings);
    // The clip path's own `transform` goes inside the group's placement.
    acc = placed(acc, at.pre_concat(cp.transform()));
    // And a clip on the clip path narrows what it lets through.
    if let Some(inner) = cp.clip_path().and_then(|inner| clip_region(inner, at)) {
        acc = narrowed(acc, inner)?;
    }
    Some(acc)
}

/// The regions a clip path's or a mask's outlines cover, one to an
/// outline — a path of several rings being one region of all of them,
/// filled by its own rule, a ring inside another cutting it as a reader
/// fills it. Every ring used to be a region of its own and the lot unioned,
/// so a box with a shape cut out of it (the band an outside border is
/// cut from) covered the shape as well.
///
/// A group inside seen through a clip path of its own — or, in a mask
/// (`masks`), through a mask — is cut by it, as a shape in one can be: it
/// was let through whole. What is not shown lets nothing through.
fn collect_clip(group: &usvg::Group, masks: bool, out: &mut Vec<Vec<Vec<[f32; 2]>>>) {
    for child in group.children() {
        match child {
            usvg::Node::Group(g) => {
                let clip = clip_rings(g, None);
                let mask = if masks { mask_rings(g, None) } else { None };
                if clip.is_none() && mask.is_none() {
                    collect_clip(g, masks, out);
                    continue;
                }
                let mut pieces = Vec::new();
                collect_clip(g, masks, &mut pieces);
                let mut region = joined(pieces);
                for by in [clip, mask].into_iter().flatten() {
                    region = narrowed(region, by).unwrap_or_default();
                }
                if !region.is_empty() {
                    out.push(region);
                }
            }
            usvg::Node::Path(p) if !p.is_visible() => {}
            usvg::Node::Path(p) => {
                let rings = fill_region(p);
                if rings.len() > 1 {
                    out.push(rings);
                } else {
                    out.extend(rings.into_iter().map(|ring| vec![ring]));
                }
            }
            // A clip path holds outlines; usvg has already dropped
            // anything else, and text in one arrives as outlines.
            usvg::Node::Text(t) => collect_clip(t.flattened(), masks, out),
            usvg::Node::Image(_) => {}
        }
    }
}

/// What a path's fill covers, as rings read even-odd.
fn fill_region(p: &usvg::Path) -> Vec<Vec<[f32; 2]>> {
    let rings: Vec<Vec<[f32; 2]>> = rings_of(p)
        .into_iter()
        .map(|ring| ring.flattened())
        .filter(|flat| flat.len() >= 3)
        .collect();
    let even_odd = p
        .fill()
        .is_some_and(|f| f.rule() == usvg::FillRule::EvenOdd);
    // Nonzero, the default, is said as the even-odd rings that fill the
    // same: a counter wound against its letter, or a compound path's hole,
    // stays open, and a star drawn in one stroke keeps its middle.
    if even_odd || rings.is_empty() {
        rings
    } else {
        chitrakar_render::boolean::nonzero_as_even_odd(&rings).unwrap_or(rings)
    }
}

/// A region as the mask a layer wears. The rings are already in document
/// space, so the mask carries no transform of its own.
fn mask_of(rings: &[Vec<[f32; 2]>]) -> chitrakar_doc::Mask {
    let mut rings = rings.to_vec();
    let main = rings.remove(0);
    chitrakar_doc::Mask {
        kind: chitrakar_doc::MaskKind::Vector {
            shape: VectorShape::Path {
                handles: vec![[0.0; 4]; main.len()],
                points: main,
                closed: true,
                smooth: false,
                subpaths: rings.into_iter().map(Into::into).collect(),
            },
            transform: chitrakar_doc::Transform::default(),
        },
        invert: false,
        feather: 0.0,
    }
}

/// A filter's effects, said the engine's way, or `None` when any of it is
/// something else. Read off the graph of primitives three ways, which are
/// the three ways a shadow arrives: as `feDropShadow`; as the chain this
/// editor's exporter writes for each of its effects, merged under and
/// over the source (`svg::effect_filter`); and as the chain design tools
/// export — the alpha taken, offset and blurred, given its colour by a
/// colour matrix, and blended in under the source. Anything else, and
/// the filter is passed over as every filter was before: a layer that
/// comes in plainer than the file, never wrong in some other way.
///
/// `at` is where the filtered group stands: offsets and blurs are in its
/// user space, and the engine's are in the page's.
///
/// With them, the fade of the layer they were drawn from, where an
/// outline says what it was. An outline's edge is where its layer is half
/// as covered as its opacity, and the exporter writes that edge into the
/// filter (`svg::effect_filter`) — while a shape's opacity goes to SVG as
/// the fade of each paint, which comes back as the colours' own. Read back
/// from the edge, the fade can be given back to the layer, which is where
/// the engine measures the edge from.
fn effects_of(
    group: &usvg::Group,
    at: usvg::Transform,
) -> Option<(Vec<chitrakar_doc::Effect>, Option<f32>)> {
    use chitrakar_doc::Effect;
    use usvg::filter::{Input, Kind};
    let mut out = Vec::new();
    let mut page = Page {
        at,
        edge: std::cell::Cell::new(None),
        whole: std::cell::Cell::new(None),
        soft: None,
    };
    for filter in group.filters() {
        let prims = filter.primitives();
        let last = prims.last()?;
        // A name means the latest primitive of that name *before* the one
        // that reads it: names can be used again (Figma names a shadow's
        // grown silhouette and the shadow blended in alike), and read as
        // the last of that name in the filter, a shadow with spread read
        // itself and came in as nothing. The reader is found by where the
        // input lives, inside it; an input held elsewhere (a merge's
        // list) is read against the whole filter, as before.
        let named = |input: &Input| -> Option<&usvg::filter::Primitive> {
            match input {
                Input::Reference(name) => {
                    let at = input as *const Input as usize;
                    let size = std::mem::size_of::<usvg::filter::Primitive>();
                    let before = prims
                        .iter()
                        .position(|p| {
                            let start = p as *const usvg::filter::Primitive as usize;
                            (start..start + size).contains(&at)
                        })
                        .unwrap_or(prims.len());
                    prims[..before].iter().rev().find(|p| p.result() == name)
                }
                _ => None,
            }
        };
        // A layer out of focus and nothing else, which is how a design
        // tool says it: one blur of the layer — or, as Figma writes it, of
        // the layer laid over nothing first.
        let over_nothing =
            |input: &Input| {
                *input == Input::SourceGraphic
                    || named(input).is_some_and(|p| match p.kind() {
                        Kind::Blend(b) => b.mode() == usvg::BlendMode::Normal
                            && *b.input1() == Input::SourceGraphic
                            && named(b.input2()).is_some_and(
                                |f| matches!(f.kind(), Kind::Flood(f) if f.opacity().get() <= 0.0),
                            ),
                        _ => false,
                    })
            };
        let blur_alone = match prims {
            [only] => Some(only),
            [.., last] if matches!(last.kind(), Kind::GaussianBlur(g) if *g.input() != Input::SourceGraphic) => {
                Some(last)
            }
            _ => None,
        };
        if let Some(only) = blur_alone {
            if let Kind::GaussianBlur(g) = only.kind() {
                if over_nothing(g.input()) {
                    let sigma = page.blur((g.std_dev_x().get() + g.std_dev_y().get()) / 2.0);
                    if sigma > 0.0 {
                        out.push(Effect::Blur { sigma });
                    }
                    continue;
                }
            }
        }
        // This editor's: the layer blurred first and its alpha taken, and
        // everything after reading those in place of the source
        // (`svg::effect_filter`).
        page.soft = None;
        if let [first, second, ..] = prims {
            if let (Kind::GaussianBlur(g), Kind::ColorMatrix(m)) = (first.kind(), second.kind()) {
                let alpha_of_it = *m.input() == Input::Reference(first.result().to_string())
                    && matches!(m.kind(), usvg::filter::ColorMatrixKind::Matrix(v)
                        if v.iter().enumerate().all(|(i, x)| (x - if i == 18 { 1.0 } else { 0.0 }).abs() < 1e-6));
                if *g.input() == Input::SourceGraphic && alpha_of_it {
                    let sigma = page.blur((g.std_dev_x().get() + g.std_dev_y().get()) / 2.0);
                    if sigma > 0.0 {
                        out.push(Effect::Blur { sigma });
                    }
                    page.soft = Some((first.result().to_string(), second.result().to_string()));
                }
            }
        }
        let page = &page;
        match last.kind() {
            Kind::DropShadow(d) if page.graphic(d.input()) => {
                let (dx, dy) = page.offset(d.dx(), d.dy());
                out.push(Effect::DropShadow {
                    dx,
                    dy,
                    blur: page.blur((d.std_dev_x().get() + d.std_dev_y().get()) / 2.0),
                    color: color_of(d.color(), 1.0),
                    opacity: d.opacity().get(),
                    spread: 0.0,
                });
            }
            // This editor's own: what goes under the source, the source,
            // and what goes over it.
            Kind::Merge(m) => {
                // The source, or the source in its colour overlays.
                let mut inputs: Vec<&Input> = m.inputs().iter().collect();
                let mut within = Vec::new();
                for i in &mut inputs {
                    let (shades, of) = page.shaded_within(i, &named);
                    within.extend(shades);
                    *i = of;
                }
                let at_source = inputs
                    .iter()
                    .position(|i| page.graphic(i) || recoloured(i, &named, page).is_some())?;
                let overlays = recoloured(inputs[at_source], &named, page)?;
                let mut k = 0;
                while k < inputs.len() {
                    if k == at_source {
                        k += 1;
                        continue;
                    }
                    // A bevel is two over the source — its highlight, then
                    // its shadow — lit by the one light.
                    if k > at_source {
                        if let Some(up) = page.lit_half(named(inputs[k])?, &named) {
                            let down = page.lit_half(named(*inputs.get(k + 1)?)?, &named)?;
                            out.push(page.bevel(up, down)?);
                            k += 2;
                            continue;
                        }
                    }
                    let fx =
                        page.tinted(uncut(named(inputs[k])?, &named), &named, k > at_source)?;
                    out.push(fx);
                    k += 1;
                }
                out.extend(within);
                out.extend(overlays);
            }
            // A design tool's: the source blended in over the shadows,
            // and inner shadows blended in over that (`designed`).
            Kind::Blend(_) => out.extend(designed(page, last, &named)?),
            _ => return None,
        }
    }
    // Half covered at full opacity is no fade at all.
    // What a shadow says of it is the opacity itself; an outline's edge is
    // half of it.
    let fade = page
        .whole
        .get()
        .or(page.edge.get().map(|edge| 2.0 * edge))
        .map(|fade| fade.clamp(0.0, 1.0))
        .filter(|fade| *fade > 1e-3 && *fade < 0.999);
    Some((out, fade))
}

/// An outline as it was before it was cut by what is left of its faded
/// layer (`svg::effect_filter`), or the primitive itself.
fn uncut<'a>(
    p: &'a usvg::filter::Primitive,
    named: &dyn Fn(&usvg::filter::Input) -> Option<&'a usvg::filter::Primitive>,
) -> &'a usvg::filter::Primitive {
    use usvg::filter::{CompositeOperator, Kind, TransferFunction};
    let Kind::Composite(c) = p.kind() else {
        return p;
    };
    let turned = named(c.input2()).is_some_and(|k| {
        matches!(k.kind(), Kind::ComponentTransfer(t)
            if matches!(t.func_a(), TransferFunction::Linear { slope, .. } if *slope == -1.0))
    });
    match named(c.input1()) {
        Some(whole) if turned && c.operator() == CompositeOperator::In => whole,
        _ => p,
    }
}

/// Whether what a filter is laid on is seen in what it makes: its picture
/// read anywhere, or its shape where it stands. Sketch draws a shadow as a
/// copy of the shape, in black, under a filter that gives back the shadow
/// alone, and a paper's grain is a rectangle under nothing but noise: with
/// the filter passed over, the black copy came in over the drawing.
fn shows_its_source(filter: &usvg::filter::Filter) -> bool {
    use usvg::filter::{CompositeOperator as Op, Input, Kind, Primitive};
    // Whether an input goes back to what the filter is laid on.
    fn reads(prims: &[Primitive], at: usize, input: &Input, depth: usize) -> bool {
        match input {
            Input::SourceGraphic | Input::SourceAlpha => true,
            // (A light laid over it covers all there is, whatever it is
            // cast on: it says nothing of the shape.)
            Input::Reference(name) => prims[..at]
                .iter()
                .rposition(|p| p.result() == name)
                .filter(|&k| {
                    !matches!(
                        prims[k].kind(),
                        Kind::DiffuseLighting(_) | Kind::SpecularLighting(_)
                    )
                })
                .is_some_and(|k| {
                    depth > 16
                        || inputs(prims[k].kind())
                            .into_iter()
                            .any(|i| reads(prims, k, i, depth + 1))
                }),
        }
    }
    type Seen = std::collections::HashSet<(usize, bool)>;
    fn walk(prims: &[Primitive], at: usize, moved: bool, seen: &mut Seen) -> bool {
        // Softened and then made hard again it is the shape, its corners
        // rounded, and no shadow.
        if let Kind::ColorMatrix(m) = prims[at].kind() {
            let hard = matches!(m.kind(), usvg::filter::ColorMatrixKind::Matrix(v) if v[18] >= 3.0);
            let of_the_shape = |i: &Input| match i {
                Input::Reference(name) => prims[..at].iter().rfind(|p| p.result() == name),
                _ => None,
            };
            if let (true, Some(Kind::GaussianBlur(b))) =
                (hard, of_the_shape(m.input()).map(|p| p.kind()))
            {
                if !moved && *b.input() == Input::SourceAlpha {
                    return true;
                }
            }
        }
        let kind = prims[at].kind();
        // Moved or softened, or taken out of itself moved, its shape is a
        // shadow and not the shape.
        let moved = moved
            || match kind {
                Kind::GaussianBlur(_) => true,
                Kind::DiffuseLighting(_) | Kind::SpecularLighting(_) => true,
                Kind::Offset(o) => o.dx() != 0.0 || o.dy() != 0.0,
                Kind::Composite(k) => match k.operator() {
                    Op::Out | Op::Xor => true,
                    Op::In => reads(prims, at, k.input1(), 0) && reads(prims, at, k.input2(), 0),
                    Op::Arithmetic { k1, k2, k3, .. } => k1.min(k2).min(k3) < 0.0,
                    _ => false,
                },
                _ => false,
            };
        if !seen.insert((at, moved)) {
            return false;
        }
        let read = match kind {
            Kind::Composite(k) if k.operator() == Op::Out => vec![k.input1()],
            _ => inputs(kind),
        };
        read.into_iter().any(|input| match input {
            Input::SourceGraphic => true,
            Input::SourceAlpha => !moved,
            // (The latest of that name before the one that reads it.)
            Input::Reference(name) => prims[..at]
                .iter()
                .rposition(|p| p.result() == name)
                .is_some_and(|k| walk(prims, k, moved, seen)),
        })
    }
    fn inputs(kind: &Kind) -> Vec<&Input> {
        match kind {
            Kind::Blend(k) => vec![k.input1(), k.input2()],
            Kind::Composite(k) => vec![k.input1(), k.input2()],
            Kind::DisplacementMap(k) => vec![k.input1(), k.input2()],
            Kind::ColorMatrix(k) => vec![k.input()],
            Kind::ComponentTransfer(k) => vec![k.input()],
            Kind::ConvolveMatrix(k) => vec![k.input()],
            Kind::DiffuseLighting(k) => vec![k.input()],
            Kind::DropShadow(k) => vec![k.input()],
            Kind::GaussianBlur(k) => vec![k.input()],
            Kind::Morphology(k) => vec![k.input()],
            Kind::Offset(k) => vec![k.input()],
            Kind::SpecularLighting(k) => vec![k.input()],
            Kind::Tile(k) => vec![k.input()],
            Kind::Merge(k) => k.inputs().iter().collect(),
            Kind::Flood(_) | Kind::Image(_) | Kind::Turbulence(_) => Vec::new(),
        }
    }
    let prims = filter.primitives();
    prims.is_empty() || walk(prims, prims.len() - 1, false, &mut Seen::new())
}

/// A design tool's chain of blends (Sketch's, Figma's): the source blended
/// in over its shadows, each shadow blended in over the ones before it
/// down to nothing, and inner shadows blended in over the source in turn,
/// as Figma writes them. In the order they are drawn, bottom first.
fn designed<'a>(
    page: &Page,
    p: &'a usvg::filter::Primitive,
    named: &dyn Fn(&usvg::filter::Input) -> Option<&'a usvg::filter::Primitive>,
) -> Option<Vec<chitrakar_doc::Effect>> {
    use usvg::filter::Kind;
    let Kind::Blend(b) = p.kind() else {
        return None;
    };
    if b.mode() != usvg::BlendMode::Normal {
        return None;
    }
    if page.graphic(b.input1()) {
        let mut shadows = Vec::new();
        let mut at_blend = named(b.input2())?;
        loop {
            match at_blend.kind() {
                Kind::Blend(b) if b.mode() == usvg::BlendMode::Normal => {
                    shadows.push(page.tinted(named(b.input1())?, named, false)?);
                    match named(b.input2()) {
                        Some(below) => at_blend = below,
                        None => break,
                    }
                }
                // Where the chain starts: nothing at all.
                Kind::Flood(f) if f.opacity().get() <= 0.0 => break,
                // Or a shadow on its own, with nothing under it.
                _ => {
                    shadows.push(page.tinted(at_blend, named, false)?);
                    break;
                }
            }
        }
        shadows.reverse();
        return Some(shadows);
    }
    // An inner shadow laid over what is under it — the source with its
    // shadows, or the source alone. Read as nothing, Figma's card with a
    // shadow and an inner shadow lost both without a word.
    let mut below = if page.graphic(b.input2()) {
        Vec::new()
    } else {
        designed(page, named(b.input2())?, named)?
    };
    below.push(page.tinted(named(b.input1())?, named, true)?);
    Some(below)
}

/// The colour overlays between a merge's under and over, read back off
/// the chain this editor's exporter writes for them (`svg::effect_filter`):
/// each a flood cut to the source's alpha, weighed `w` against what came
/// before at `1 - w`, down to the source itself — none, for the source
/// alone. In the order they were taken. `None` when the chain is anything
/// else.
fn recoloured<'a>(
    input: &usvg::filter::Input,
    named: &dyn Fn(&usvg::filter::Input) -> Option<&'a usvg::filter::Primitive>,
    page: &Page,
) -> Option<Vec<chitrakar_doc::Effect>> {
    use usvg::filter::{CompositeOperator, Kind};
    if page.graphic(input) {
        return Some(Vec::new());
    }
    let Kind::Composite(c) = named(input)?.kind() else {
        return None;
    };
    let CompositeOperator::Arithmetic { k1, k2, k3, k4 } = c.operator() else {
        return None;
    };
    // The two weights of one mix, and nothing else in it.
    if k1.abs() > 1e-6
        || k4.abs() > 1e-6
        || (k2 + k3 - 1.0).abs() > 1e-4
        || !(0.0..=1.0).contains(&k2)
    {
        return None;
    }
    let Kind::Composite(cut) = named(c.input1())?.kind() else {
        return None;
    };
    if cut.operator() != CompositeOperator::In || !page.alpha(cut.input2()) {
        return None;
    }
    let Kind::Flood(f) = named(cut.input1())?.kind() else {
        return None;
    };
    let mut before = recoloured(c.input2(), named, page)?;
    before.push(chitrakar_doc::Effect::ColorOverlay {
        color: color_of(f.color(), 1.0),
        opacity: k2 * f.opacity().get(),
    });
    Some(before)
}

/// Half a bevel, read off the filter: which half, its colour and
/// opacity, the lighting it was cut from and what that lit.
struct LitHalf<'a> {
    highlight: bool,
    color: AuthoredColor,
    opacity: f32,
    light: &'a usvg::filter::Primitive,
    heights: Option<&'a usvg::filter::Primitive>,
}

/// A filter's own space carried to the page's.
struct Page {
    at: usvg::Transform,
    /// Where an outline among the effects puts its edge, as a coverage.
    edge: std::cell::Cell<Option<f32>>,
    /// The layer's own opacity, where a shadow among them says it: as far
    /// as its spread is gained, or as its hole is taken from.
    whole: std::cell::Cell<Option<f32>>,
    /// What the layer blurred and its alpha are called, when the filter
    /// blurs it first: what the rest reads in place of the source.
    soft: Option<(String, String)>,
}

impl Page {
    /// Whether a primitive reads the layer: the source, or the source
    /// blurred first.
    fn graphic(&self, input: &usvg::filter::Input) -> bool {
        use usvg::filter::Input;
        match (input, &self.soft) {
            (Input::SourceGraphic, None) => true,
            (Input::Reference(name), Some((soft, _))) => name == soft,
            _ => false,
        }
    }

    /// Whether a primitive reads the layer's alpha, the same way.
    fn alpha(&self, input: &usvg::filter::Input) -> bool {
        use usvg::filter::Input;
        match (input, &self.soft) {
            (Input::SourceAlpha, None) => true,
            (Input::Reference(name), Some((_, soft))) => name == soft,
            _ => false,
        }
    }

    fn offset(&self, dx: f32, dy: f32) -> (f32, f32) {
        let t = self.at;
        (t.sx * dx + t.kx * dy, t.ky * dx + t.sy * dy)
    }

    /// The engine's blur for a reader's standard deviation in the
    /// filter's space: the same one, since the engine's blur spreads by
    /// what it is asked for, and what the exporter writes
    /// (`svg::effect_filter`), so an effect that went out comes back as
    /// itself.
    ///
    /// In the page's units, as an offset is (`offset`): a layer brought
    /// in stands on the page. This was in the filter's own units, so a
    /// shadow from a group scaled by one and a quarter came back blurred
    /// by a radius too few, while its offset came back right.
    fn blur(&self, std_dev: f32) -> f32 {
        let t = self.at;
        let scale = (t.sx.hypot(t.ky)).max(t.kx.hypot(t.sy)).max(1e-6);
        // Held to what the editor draws in reason: a blur two thousand
        // wide on a large page asked an export for a surface three times
        // the page's size each way, and the engine ran out of memory. A
        // blur that wide is a wash either way.
        let s = (std_dev * scale).min(SVG_BLUR_MOST);
        if s.is_nan() || s <= 0.01 {
            return 0.0;
        }
        s
    }

    /// The shades laid on `input` a layer at a time and adding nothing to its
    /// cover, as the exporter writes them inside a layer that has an outline
    /// or a shadow round it (`within`): what they are, the lowest first, and
    /// what they are laid on.
    fn shaded_within<'a>(
        &self,
        input: &'a usvg::filter::Input,
        named: &dyn Fn(&usvg::filter::Input) -> Option<&'a usvg::filter::Primitive>,
    ) -> (Vec<chitrakar_doc::Effect>, &'a usvg::filter::Input) {
        use usvg::filter::{CompositeOperator, Kind};
        let (mut shades, mut at) = (Vec::new(), input);
        while let Some(Kind::Composite(c)) = named(at).map(|p| p.kind()) {
            if c.operator() != CompositeOperator::Atop {
                break;
            }
            let Some(shade) = named(c.input1()).and_then(|p| self.shade(p, named)) else {
                break;
            };
            shades.push(shade);
            at = c.input2();
        }
        shades.reverse();
        (shades, at)
    }

    /// An inner shadow, from its colour cut to what it is cast on.
    fn shade<'a>(
        &self,
        p: &'a usvg::filter::Primitive,
        named: &dyn Fn(&usvg::filter::Input) -> Option<&'a usvg::filter::Primitive>,
    ) -> Option<chitrakar_doc::Effect> {
        let (color, opacity, shape) = self.flooded(p, named)?;
        let Shaped {
            dx,
            dy,
            blur,
            inverted,
            grown,
            spread,
        } = self.shaped(shape, named)?;
        (inverted && grown.is_none()).then_some(chitrakar_doc::Effect::InnerShadow {
            dx,
            dy,
            blur,
            color,
            opacity,
            spread,
        })
    }

    /// One effect from the primitive that makes it, coloured: a flood
    /// cut to a silhouette (this editor's), or a colour matrix laying a
    /// colour over one (a design tool's).
    fn tinted<'a>(
        &self,
        p: &'a usvg::filter::Primitive,
        named: &dyn Fn(&usvg::filter::Input) -> Option<&'a usvg::filter::Primitive>,
        over: bool,
    ) -> Option<chitrakar_doc::Effect> {
        use chitrakar_doc::Effect;
        use usvg::filter::{ColorMatrixKind, CompositeOperator, Kind};
        match p.kind() {
            // Cut to the source again: an inner shadow, which sits over.
            Kind::Composite(c)
                if over && c.operator() == CompositeOperator::In && self.alpha(c.input2()) =>
            {
                self.shade(named(c.input1())?, named)
            }
            Kind::Composite(_) if !over => {
                let (color, opacity, shape) = self.flooded(p, named)?;
                let Shaped {
                    dx,
                    dy,
                    blur,
                    inverted,
                    grown,
                    spread,
                } = self.shaped(shape, named)?;
                if inverted {
                    return None;
                }
                Some(match grown {
                    Some(width) if dx == 0.0 && dy == 0.0 && blur == 0.0 && spread == 0.0 => {
                        Effect::Outline {
                            width,
                            color,
                            opacity,
                        }
                    }
                    Some(_) => return None,
                    None => Effect::DropShadow {
                        dx,
                        dy,
                        blur,
                        color,
                        opacity,
                        spread,
                    },
                })
            }
            // A colour matrix laying one colour over a shadow's alpha —
            // or, over the source, an inner shadow's (Figma's).
            Kind::ColorMatrix(m) => {
                let ColorMatrixKind::Matrix(v) = m.kind() else {
                    return None;
                };
                let only = |row: usize, keep: usize| {
                    (0..4).all(|c| c == keep || v[row * 5 + c].abs() < 1e-6)
                };
                if !(only(0, 9) && only(1, 9) && only(2, 9) && only(3, 3)) {
                    return None;
                }
                let channel = |c: f32| match p.color_interpolation() {
                    usvg::filter::ColorInterpolation::SRGB => c,
                    usvg::filter::ColorInterpolation::LinearRGB => {
                        chitrakar_color::linear_to_srgb(c.clamp(0.0, 1.0))
                    }
                };
                let color = AuthoredColor::Srgb {
                    r: channel(v[4]).clamp(0.0, 1.0),
                    g: channel(v[9]).clamp(0.0, 1.0),
                    b: channel(v[14]).clamp(0.0, 1.0),
                    a: 1.0,
                };
                let opacity = v[18].clamp(0.0, 1.0);
                let Shaped {
                    dx,
                    dy,
                    blur,
                    inverted,
                    grown,
                    spread,
                } = self.shaped(named(m.input())?, named)?;
                if over {
                    return (inverted && grown.is_none()).then_some(Effect::InnerShadow {
                        dx,
                        dy,
                        blur,
                        color,
                        opacity,
                        spread,
                    });
                }
                if inverted {
                    return None;
                }
                // A shadow grown by pixels first (Figma's spread) is not
                // the engine's spread, which gains coverage: the shadow
                // comes in without it, and that is said. Refused as an
                // outline, the shadow went with it, without a word.
                if grown.is_some() {
                    FILTER_NOTES.with(|n| {
                        n.borrow_mut().push(
                            "a shadow's spread is left out (the shadow comes in without it)".into(),
                        )
                    });
                }
                Some(Effect::DropShadow {
                    dx,
                    dy,
                    blur,
                    color,
                    opacity,
                    spread,
                })
            }
            _ => None,
        }
    }

    /// Half a bevel as the exporter writes it (`svg::effect_filter`): a
    /// flood cut to a colour matrix's alpha over `feDiffuseLighting`, kept
    /// to the source. Which half it is is the matrix's to say — rising
    /// with the light is the highlight.
    fn lit_half<'a>(
        &self,
        p: &'a usvg::filter::Primitive,
        named: &dyn Fn(&usvg::filter::Input) -> Option<&'a usvg::filter::Primitive>,
    ) -> Option<LitHalf<'a>> {
        use usvg::filter::{ColorMatrixKind, CompositeOperator, Kind};
        let Kind::Composite(c) = p.kind() else {
            return None;
        };
        if c.operator() != CompositeOperator::In || !self.alpha(c.input2()) {
            return None;
        }
        let (color, opacity, shape) = self.flooded(named(c.input1())?, named)?;
        let Kind::ColorMatrix(m) = shape.kind() else {
            return None;
        };
        let ColorMatrixKind::Matrix(v) = m.kind() else {
            return None;
        };
        if v[..15].iter().any(|x| x.abs() > 1e-6) || v[16..19].iter().any(|x| x.abs() > 1e-6) {
            return None;
        }
        let light = named(m.input())?;
        let Kind::DiffuseLighting(d) = light.kind() else {
            return None;
        };
        Some(LitHalf {
            highlight: v[15] > 0.0,
            color,
            opacity,
            light,
            heights: named(d.input()),
        })
    }

    /// A bevel from its two halves: the light they share, the blur its
    /// heights were read from, and the colours.
    fn bevel(&self, up: LitHalf<'_>, down: LitHalf<'_>) -> Option<chitrakar_doc::Effect> {
        use usvg::filter::{Kind, LightSource};
        if !up.highlight || down.highlight || up.light.result() != down.light.result() {
            return None;
        }
        let Kind::DiffuseLighting(d) = up.light.kind() else {
            return None;
        };
        let LightSource::DistantLight(light) = d.light_source() else {
            return None;
        };
        // The heights: the source's alpha blurred, as the exporter writes
        // it — the blur read back as the engine's, which is half the
        // bevel's size.
        let blurred = up.heights?;
        let Kind::GaussianBlur(g) = blurred.kind() else {
            return None;
        };
        if !self.alpha(g.input()) {
            return None;
        }
        let sigma = self.blur((g.std_dev_x().get() + g.std_dev_y().get()) / 2.0);
        // The exporter writes the light and the heights as the page has
        // them, and the page is where a layer brought in stands (as a
        // shadow's offset is carried there), so they are kept as they
        // were written: the blur at the page's scale.
        if sigma.is_nan() || sigma <= 0.0 {
            return None;
        }
        let depth = d.surface_scale() / sigma;
        // Toward the light across the page, y down: SVG's azimuth is
        // measured the same way round.
        let az = light.azimuth.to_radians();
        // The opacity the two were laid at, and each colour's own share
        // of it.
        let opacity = up.opacity.max(down.opacity);
        if opacity <= 0.0 {
            return None;
        }
        let share = |c: AuthoredColor, o: f32| match c {
            AuthoredColor::Srgb { r, g, b, .. } => AuthoredColor::Srgb {
                r,
                g,
                b,
                a: (o / opacity).clamp(0.0, 1.0),
            },
            other => other,
        };
        Some(chitrakar_doc::Effect::Bevel {
            size: 2.0 * sigma,
            depth,
            lx: az.cos(),
            ly: az.sin(),
            altitude: light.elevation,
            highlight: share(up.color, up.opacity),
            shadow: share(down.color, down.opacity),
            opacity,
        })
    }

    /// A flood cut to a shape — `feFlood` then `feComposite in` with the
    /// shape second — as its colour, its opacity and the shape.
    fn flooded<'a>(
        &self,
        p: &'a usvg::filter::Primitive,
        named: &dyn Fn(&usvg::filter::Input) -> Option<&'a usvg::filter::Primitive>,
    ) -> Option<(AuthoredColor, f32, &'a usvg::filter::Primitive)> {
        use usvg::filter::{CompositeOperator, Kind};
        let Kind::Composite(c) = p.kind() else {
            return None;
        };
        if c.operator() != CompositeOperator::In {
            return None;
        }
        let Kind::Flood(f) = named(c.input1())?.kind() else {
            return None;
        };
        Some((
            color_of(f.color(), 1.0),
            f.opacity().get(),
            named(c.input2())?,
        ))
    }

    /// The silhouette a shadow is made from, walked back to the alpha it
    /// starts at: how far it is moved, how much it is blurred, whether
    /// the alpha was turned inside out (an inner shadow's) and how far it
    /// was grown (an outline's). A step that is not one of those, and the
    /// answer is `None`.
    fn shaped<'a>(
        &self,
        mut p: &'a usvg::filter::Primitive,
        named: &dyn Fn(&usvg::filter::Input) -> Option<&'a usvg::filter::Primitive>,
    ) -> Option<Shaped> {
        use usvg::filter::{ColorMatrixKind, CompositeOperator, Input, Kind, TransferFunction};
        let (mut dx, mut dy, mut blur, mut inverted, mut grown) = (0.0, 0.0, 0.0, false, None);
        let mut spread = 0.0;
        let mut full: Option<f32> = None;
        let mut rounded = false;
        for _ in 0..16 {
            let input = match p.kind() {
                Kind::Offset(o) => {
                    let (x, y) = self.offset(o.dx(), o.dy());
                    dx += x;
                    dy += y;
                    o.input()
                }
                Kind::GaussianBlur(g) => {
                    blur = self.blur((g.std_dev_x().get() + g.std_dev_y().get()) / 2.0);
                    g.input()
                }
                Kind::Morphology(m) if m.operator() == usvg::filter::MorphologyOperator::Dilate => {
                    let t = self.at;
                    let scale = (t.sx.hypot(t.ky)).max(t.kx.hypot(t.sy));
                    grown = Some((m.radius_x().get() + m.radius_y().get()) / 2.0 * scale);
                    m.input()
                }
                // This exporter's outline: the one silhouette grown by
                // boxes at angles round a circle and taken together, a
                // box's corner on the circle — so the circle's radius is
                // how far it was grown. Where its stairs were rounded off
                // after, the corners are not on it, and the widest box
                // says it.
                Kind::Merge(m) => {
                    let mut from = None;
                    let mut radius = 0.0f32;
                    let mut widest = 0.0f32;
                    for input in m.inputs() {
                        let Kind::Morphology(d) = named(input)?.kind() else {
                            return None;
                        };
                        if d.operator() != usvg::filter::MorphologyOperator::Dilate {
                            return None;
                        }
                        match from {
                            None => from = Some(d.input()),
                            Some(f) if f == d.input() => {}
                            Some(_) => return None,
                        }
                        radius = radius.max(d.radius_x().get().hypot(d.radius_y().get()));
                        widest = widest.max(d.radius_x().get());
                    }
                    if rounded {
                        radius = widest / crate::svg::OUTLINE_CORNERS.to_radians().cos();
                        blur = 0.0;
                    }
                    let t = self.at;
                    let scale = (t.sx.hypot(t.ky)).max(t.kx.hypot(t.sy));
                    grown = Some(radius * scale);
                    from?
                }
                // A design tool knocks the shape out of its own shadow,
                // which under an opaque shape is nothing at all.
                Kind::Composite(c) if c.operator() == CompositeOperator::Out => c.input1(),
                // Figma's inner shadow: the shape less the shadow's
                // silhouette (`k2 = -1, k3 = 1`), which is the silhouette
                // turned inside out and kept to the shape.
                Kind::Composite(c)
                    if matches!(c.operator(), CompositeOperator::Arithmetic { k1, k2, k3, k4 }
                        if k1.abs() < 1e-6 && (k2 + 1.0).abs() < 1e-6 && (k3 - 1.0).abs() < 1e-6 && k4.abs() < 1e-6) =>
                {
                    inverted = !inverted;
                    c.input1()
                }
                Kind::ComponentTransfer(c) => {
                    let identity = |f: &TransferFunction| matches!(f, TransferFunction::Identity);
                    if !(identity(c.func_r()) && identity(c.func_g()) && identity(c.func_b())) {
                        return None;
                    }
                    match c.func_a() {
                        TransferFunction::Table(t)
                            if t.len() == 2 && t[0] == 1.0 && t[1] == 0.0 =>
                        {
                            inverted = true;
                            self.whole.set(Some(1.0));
                        }
                        // The same of a layer faded, from where it is whole.
                        TransferFunction::Linear { slope, intercept }
                            if *slope <= -1.0 && (-1e-6..=1.1e-4).contains(&(intercept - 1.0)) =>
                        {
                            inverted = true;
                            // (Less what it was clipped to let through.)
                            let held = Some((intercept - 1.0) * 1e4)
                                .filter(|h| *h > 1e-2)
                                .unwrap_or(1.0);
                            self.whole.set(Some((-1.0 / slope / held).min(1.0)));
                        }
                        // And a spread of one gained as far as that, met
                        // after it, walked back.
                        TransferFunction::Linear { slope, intercept }
                            if *slope > 0.0 && *slope < 1.0 && intercept.abs() < 1e-6 =>
                        {
                            full = Some(*slope);
                        }
                        // The exporter's hard edge for an outline.
                        // (And what rounds one's corners, after a blur.)
                        TransferFunction::Linear { slope, intercept }
                            if (1.0..=900.0).contains(slope)
                                && *intercept < 0.0
                                && (intercept - 0.5 + 0.5 * slope).abs() < 1e-3 * slope
                                && matches!(named(c.input()).map(|p| p.kind()), Some(Kind::GaussianBlur(g))
                                    if matches!(named(g.input()).map(|p| p.kind()), Some(Kind::Merge(_)))) =>
                        {
                            rounded = true;
                        }
                        TransferFunction::Linear { slope, intercept } if *slope >= 100.0 => {
                            // Half way up the step is the edge, and how
                            // steep it is says how much of that is what
                            // the layer holds (`export_svg`): the rest is
                            // its opacity's.
                            let holds = Some(slope - 1000.0)
                                .filter(|h| *h > 1e-3 && *h < 0.9999)
                                .unwrap_or(1.0);
                            self.edge.set(Some((0.5 - intercept) / slope / holds));
                        }
                        // A shadow's spread: its coverage gained, which
                        // the reader holds at full as the engine does.
                        TransferFunction::Linear { slope, intercept }
                            if *slope > 1.0 && intercept.abs() < 1e-6 =>
                        {
                            spread = 1.0 - 1.0 / (slope * full.unwrap_or(1.0));
                            self.whole.set(Some(full.unwrap_or(1.0)));
                        }
                        _ => return None,
                    }
                    c.input()
                }
                // A design tool's hard alpha: the alpha alone, scaled up.
                Kind::ColorMatrix(m) => {
                    let ColorMatrixKind::Matrix(v) = m.kind() else {
                        return None;
                    };
                    let alpha_only = (0..15).all(|i| v[i].abs() < 1e-6)
                        && v[15].abs() < 1e-6
                        && v[16].abs() < 1e-6
                        && v[17].abs() < 1e-6
                        && v[18] > 0.0
                        && v[19].abs() < 1e-6;
                    if !alpha_only {
                        return None;
                    }
                    m.input()
                }
                _ => return None,
            };
            if self.alpha(input) {
                return Some(Shaped {
                    dx,
                    dy,
                    blur,
                    inverted,
                    grown,
                    spread,
                });
            }
            match input {
                Input::SourceAlpha => {
                    return Some(Shaped {
                        dx,
                        dy,
                        blur,
                        inverted,
                        grown,
                        spread,
                    })
                }
                Input::SourceGraphic => return None,
                Input::Reference(_) => p = named(input)?,
            }
        }
        None
    }
}

/// The silhouette a shadow is made from, as [`Page::shaped`] walks it
/// back: how far it is moved, how much it is blurred, whether the alpha
/// was turned inside out (an inner shadow's), how far it was grown (an
/// outline's) and how hard its coverage was gained (a shadow's spread).
struct Shaped {
    dx: f32,
    dy: f32,
    blur: f32,
    inverted: bool,
    grown: Option<f32>,
    spread: f32,
}

/// Whether a filter is one this editor's exporter wrote for a layer's
/// effects (`svg::effect_filter`), which it names so.
fn written_here(id: &str) -> bool {
    id.strip_prefix("effects")
        .is_some_and(|n| n.starts_with(|c: char| c.is_ascii_digit()))
}

/// Whether anything under a group comes down by a blend of its own,
/// which usvg says on a group around it.
fn holds_a_blend(group: &usvg::Group) -> bool {
    group.children().iter().any(|child| match child {
        usvg::Node::Group(g) => g.blend_mode() != usvg::BlendMode::Normal || holds_a_blend(g),
        usvg::Node::Image(i) => carried(i).is_some_and(holds_a_blend),
        _ => false,
    })
}

/// A shape's fade given back to it as its opacity, out of the paint it
/// was folded into on the way to SVG (`Place::fade`).
fn unfade(node: &mut chitrakar_doc::Node, fade: f32) {
    if let chitrakar_doc::NodeKind::Vector {
        fill,
        stroke,
        gradient,
        ..
    } = &mut node.kind
    {
        let lift = |c: &mut AuthoredColor| {
            if let AuthoredColor::Srgb { a, .. } = c {
                *a = (*a / fade).min(1.0);
            }
        };
        if let Some(fill) = fill {
            lift(fill);
        }
        if let Some(stroke) = stroke {
            lift(&mut stroke.color);
        }
        if let Some(gradient) = gradient {
            for stop in gradient.stops_mut() {
                lift(&mut stop.color);
            }
        }
        node.opacity *= fade;
    }
}

/// Whether anything under a group wears a filter of its own. A group's
/// effects are drawn from what is under it as that comes out, its own
/// filters included — a copy outlined round a layer that casts a
/// shadow is outlined round the shadow too — so a group with effects
/// over one is a group, and the two do not land on one layer, where one
/// of them was lost.
fn holds_a_filter(group: &usvg::Group) -> bool {
    group.children().iter().any(|child| match child {
        usvg::Node::Group(g) => !g.filters().is_empty() || holds_a_filter(g),
        usvg::Node::Image(i) => carried(i).is_some_and(holds_a_filter),
        _ => false,
    })
}

/// Whether something under a group wears a filter this editor did not
/// write: a blend round it brings down the two as one (`blend_over_effects`).
fn holds_a_shadow(group: &usvg::Group) -> bool {
    group.children().iter().any(|child| match child {
        usvg::Node::Group(g) => {
            g.filters().iter().any(|f| !written_here(f.id())) || holds_a_shadow(g)
        }
        usvg::Node::Image(i) => carried(i).is_some_and(holds_a_shadow),
        _ => false,
    })
}

/// What a picture that is a drawing holds.
fn carried(img: &usvg::Image) -> Option<&usvg::Group> {
    match img.kind() {
        usvg::ImageKind::SVG(tree) => Some(tree.root()),
        _ => None,
    }
}

/// Whether anything under a group is filled and has a line round it. The
/// line lies half over the fill, and a shape here lays the two down one
/// after the other: a fade over both is not a fade of each, which let the
/// fill show through the line's inner half.
fn holds_a_lined_shape(group: &usvg::Group) -> bool {
    group.children().iter().any(|child| match child {
        usvg::Node::Group(g) => holds_a_lined_shape(g),
        usvg::Node::Path(p) => p.is_visible() && p.fill().is_some() && p.stroke().is_some(),
        usvg::Node::Image(i) => carried(i).is_some_and(holds_a_lined_shape),
        usvg::Node::Text(_) => false,
    })
}

/// The most of a drawing's own groups kept, and the deepest one in another.
const GROUPS_KEPT: usize = 2000;
const GROUPS_DEEP: usize = 24;

fn deep_in(groups: &[ImportedGroup], mut at: Option<usize>) -> usize {
    let mut deep = 0;
    while let Some(g) = at.and_then(|i| groups.get(i)) {
        deep += 1;
        at = g.within;
    }
    deep
}

/// Whether more than one layer would come in from under a group, which
/// is when a fade on it stops being any one layer's.
fn draws_more_than_one(group: &usvg::Group) -> bool {
    fn count(group: &usvg::Group, n: &mut usize) {
        for child in group.children() {
            if *n > 1 {
                return;
            }
            match child {
                usvg::Node::Group(g) => count(g, n),
                // Filled or lined with a pattern beside a plain paint, a
                // path comes in as a picture and a shape.
                usvg::Node::Path(p) if p.is_visible() => {
                    let pattern = |paint: &usvg::Paint| matches!(paint, usvg::Paint::Pattern(_));
                    let split = match (p.fill(), p.stroke()) {
                        (Some(f), Some(s)) => pattern(f.paint()) || pattern(s.paint()),
                        _ => false,
                    };
                    *n += 1 + usize::from(split);
                }
                usvg::Node::Image(i) if i.is_visible() => match carried(i) {
                    Some(root) => count(root, n),
                    None => *n += 1,
                },
                // A block of text comes in as an outline a glyph, so it
                // is more than one layer whatever it says: faded, or
                // casting a shadow, it does so as one.
                usvg::Node::Text(_) => *n += 2,
                _ => {}
            }
        }
    }
    let mut n = 0;
    count(group, &mut n);
    n > 1
}

/// Where what a walk finds goes: into which of the file's groups, if
/// any, and with what blend — a group's own, carried down to the one
/// layer under it when there is only one (`walk`).
#[derive(Clone, Default)]
struct Place {
    within: Option<usize>,
    /// All there is in the group over it.
    alone: bool,
    blend: chitrakar_doc::BlendMode,
    /// A filter's effects, carried down to the one layer under it.
    effects: Vec<chitrakar_doc::Effect>,
    /// The fade the layer those effects belong to had, when an outline
    /// among them says so (`effects_of`): given back to it as its
    /// opacity, out of the paint it was folded into.
    fade: Option<f32>,
    /// Inside a text, whose outlines are in the text's own space and are
    /// placed by the text (`walk`): where that text stands.
    text: Option<usvg::Transform>,
}

/// A blend as the document says it; the two lists are the same sixteen.
fn blend_of(mode: usvg::BlendMode) -> chitrakar_doc::BlendMode {
    use chitrakar_doc::BlendMode as B;
    match mode {
        usvg::BlendMode::Normal => B::Normal,
        usvg::BlendMode::Multiply => B::Multiply,
        usvg::BlendMode::Screen => B::Screen,
        usvg::BlendMode::Overlay => B::Overlay,
        usvg::BlendMode::Darken => B::Darken,
        usvg::BlendMode::Lighten => B::Lighten,
        usvg::BlendMode::ColorDodge => B::ColorDodge,
        usvg::BlendMode::ColorBurn => B::ColorBurn,
        usvg::BlendMode::HardLight => B::HardLight,
        usvg::BlendMode::SoftLight => B::SoftLight,
        usvg::BlendMode::Difference => B::Difference,
        usvg::BlendMode::Exclusion => B::Exclusion,
        usvg::BlendMode::Hue => B::Hue,
        usvg::BlendMode::Saturation => B::Saturation,
        usvg::BlendMode::Color => B::Color,
        usvg::BlendMode::Luminosity => B::Luminosity,
    }
}

/// A transform the way the document says one.
fn as_doc(t: usvg::Transform) -> chitrakar_doc::Transform {
    chitrakar_doc::Transform {
        a: t.sx,
        b: t.ky,
        c: t.kx,
        d: t.sy,
        e: t.tx,
        f: t.ty,
    }
}

/// Whether a region is one upright rectangle with everything the group
/// draws inside it, its filter's reach and all: such a region cuts
/// nothing of it.
fn holds(region: &[Vec<[f32; 2]>], group: &usvg::Group, fix: Option<usvg::Transform>) -> bool {
    let [ring] = region else { return false };
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for p in ring {
        x0 = x0.min(p[0]);
        y0 = y0.min(p[1]);
        x1 = x1.max(p[0]);
        y1 = y1.max(p[1]);
    }
    let at = |v: f32, edge: f32| (v - edge).abs() < 1e-3;
    let upright = ring.len() == 4
        && ring
            .iter()
            .all(|p| (at(p[0], x0) || at(p[0], x1)) && (at(p[1], y0) || at(p[1], y1)));
    let drawn = group.abs_layer_bounding_box();
    let Some(drawn) = fix.map_or(Some(drawn), |f| drawn.transform(f)) else {
        return false;
    };
    upright
        && drawn.left() >= x0
        && drawn.top() >= y0
        && drawn.right() <= x1
        && drawn.bottom() <= y1
}

/// `truth` is where `group` really stands when usvg's own word for it
/// cannot be taken: inside a pattern whose units it has resolved, it
/// wraps the contents in a group of its own and leaves everything under
/// that group placed as if it were not there (a TODO in usvg's
/// `push_pattern_transform`). Each layer under it is put right by the
/// difference between where it stands and where usvg says it does.
///
/// `place` is the group the layers here go into (`ImportedGroup`) and
/// the blend they come down with.
fn walk(
    group: &usvg::Group,
    opacity: f32,
    clip: Option<&Vec<Vec<[f32; 2]>>>,
    place: Place,
    truth: Option<usvg::Transform>,
    got: &mut Gathered,
) {
    let within = place.within;
    // What a layer standing at `said` is out by: the truth over what usvg
    // said, which a path and a text both take from the group they are in.
    let moved = |said: usvg::Transform| Some(truth?.pre_concat(said.invert()?));
    let fix = |said: usvg::Transform| moved(said).map(as_doc);
    // A filter that is a shadow, an outline or an inner shadow comes in as
    // the engine's own effects (`effects_of`); on one layer they are that
    // layer's, and on more — or faded, since a fade takes the shadow with
    // it, or inside another such group — the group's. Any other filter is
    // passed over, as every filter was.
    let (fx, fade) = match (!group.filters().is_empty())
        .then(|| effects_of(group, truth.unwrap_or_else(|| group.abs_transform())))
    {
        Some(Some((fx, fade))) if !fx.is_empty() => (Some(fx), fade),
        // A filter read as nothing to do (a shadow of no opacity) is
        // nothing to say; one not read at all is said.
        Some(None) => {
            FILTERS_LEFT.with(|n| n.set(n.get() + 1));
            // What it is laid on stands only for its shape: as it is, it is
            // no part of the picture.
            if !group.filters().iter().all(|f| shows_its_source(f)) {
                return;
            }
            (None, None)
        }
        _ => (None, None),
    };
    // A fade on a group with one layer under it is that layer's own, and
    // goes into its colours as it always has; on more than one it is the
    // group's (`ImportedGroup`), and what is under it starts unfaded.
    // Nor is it the layer's where a filter stands between the two: folded
    // into the paint it was under the filter, whose outline came in at full
    // strength round a faded shape, and whose shadow showed through it.
    // Nor where the one layer is a filled shape with a line round it, nor
    // where the element has the fade and the filter both.
    let faded = group.opacity().get() < 1.0
        && (fx.is_some()
            || draws_more_than_one(group)
            || holds_a_filter(group)
            || holds_a_lined_shape(group));
    // A blend is the same: on one layer it is that layer's, and on more
    // than one it is how what they make together comes down. (`mix-blend-
    // mode`, which this editor's own exporter writes, came back Normal.)
    let mine = blend_of(group.blend_mode());
    // It is carried down to a lone layer only where nothing under the
    // group blends as well: two blends, one inside the other, are two
    // steps, and one layer can wear only one of them.
    let blended = mine != chitrakar_doc::BlendMode::Normal
        && (draws_more_than_one(group) || holds_a_blend(group) || holds_a_shadow(group));
    // And a group that is isolated — `isolation:isolate`, which this
    // editor's exporter writes on a group whose layers blend, or a fade,
    // a clip or a mask, which isolate in every reader — with a blend
    // inside it keeps the blend inside it: flattened, the blend would
    // reach everything under the group.
    // With one layer in it as much as with several: the blend of one
    // layer alone, flattened, reached through to the backdrop.
    let isolating = group.should_isolate() && holds_a_blend(group);
    let opacity = if faded {
        opacity
    } else {
        opacity * group.opacity().get()
    };
    // What this group is seen through, and everything under it with it. A
    // clip is the one thing about a group that survives the group being
    // flattened away: it multiplies coverage by nought or one, and that
    // distributes over the children exactly — each child shown only
    // inside the region is the same picture as the group shown only
    // inside it. Opacity and blending do not distribute that way, which
    // is why they are still folded into the colours instead.
    // A clip path and a mask are both "show only here", so they meet as
    // one region when the mask *is* a region (`mask_rings`). A mask with
    // grey in it does not distribute — it fades what the layers make
    // together, not each of them — so the group stays a group, wearing it
    // as a raster mask drawn from it with the region it is cut to as well
    // (`soft_mask`), and what is under it starts uncut.
    //
    // Two regions that do not meet show nothing, and what is under them
    // stays out (`narrowed`). The inner region used to be kept instead, so
    // a frame standing wholly outside the frame it sits in — hidden on the
    // page — came back whole. Only what cannot be traced keeps the inner
    // region, as before.
    let masked = mask_rings(group, truth);
    let soft_here = match (group.mask(), &masked) {
        (Some(m), None) => Some(m),
        _ => None,
    };
    let here = match (clip_rings(group, truth), masked) {
        (None, None) => None,
        (Some(only), None) | (None, Some(only)) => Some(only),
        (Some(a), Some(b)) => narrowed(b, a),
    };
    let clip = match (clip, here) {
        (None, None) => None,
        (Some(outer), None) => Some(outer.clone()),
        (None, Some(inner)) => Some(inner),
        // A clip inside a clip shows only what both show.
        (Some(outer), Some(inner)) => narrowed(inner, outer.clone()),
    };
    if clip.as_ref().is_some_and(|c| c.is_empty()) {
        return;
    }
    // A blend on the same element as a shadow brings down the two as one:
    // the shadow lies under the layer and is hidden by it. A layer here
    // lays its shadow by the blend and then itself, so the shadow showed
    // through a multiplied shape. (Not in a file this editor wrote, whose
    // layers blend that way.)
    let blend_over_effects = mine != chitrakar_doc::BlendMode::Normal
        && fx.as_ref().is_some_and(|fx| fx.iter().any(|e| !e.over()))
        && !group.filters().iter().any(|f| written_here(f.id()));
    // One layer wearing effects and seen through a region that cuts them is
    // a group too, for the region to go round (below): handed to the layer
    // as its own mask, the region cut what cast the shadow, and the shadow
    // of the cut shape ran out over the edge of the frame.
    let effected = fx.is_some()
        && (draws_more_than_one(group)
            || !place.effects.is_empty()
            || group.opacity().get() < 1.0
            || holds_a_filter(group)
            || soft_here.is_some()
            || blend_over_effects
            || clip
                .as_ref()
                .is_some_and(|c| !holds(c, group, moved(group.abs_transform()))));
    // A group kept for its effects, with an outline among them saying what
    // fade its layer had.
    // Or one made for a mask between an outline and its layer, which takes
    // the outline with what was carried down for it: without the fade, a
    // masked layer's outline was measured from paint too thin to have one.
    let lifted = if fx.is_some() { fade } else { place.fade };
    let (clip, within, opacity) =
        if soft_here.is_some() || faded || blended || isolating || effected {
            let at = truth.unwrap_or_else(|| group.abs_transform());
            let mut mask = soft_here.and_then(|m| soft_mask(m, at, clip.as_ref(), got));
            // A group kept for its fade alone is still cut to its region, by
            // the region on each layer under it, which distributes.
            let mut clip = if soft_here.is_some() { None } else { clip };
            // But not over what effects grow: a reader cuts a group after
            // its filter, so an outline or a shadow ends at the region the
            // group is seen through, and on each layer the region cut only
            // the shapes the outline grew from, which it then reached past
            // — every outline in a frame went a width past the frame's edge
            // (page 667 of the round trips). So a group kept for effects
            // under a region is cut by a group of its own round it, which
            // takes the blend too: with nothing else in it, bringing that
            // down by the blend is bringing the group down by it. And so
            // with a mask that fades, which a reader lays on after the
            // filter too.
            let cut = if effected {
                clip.take().map(|region| mask_of(&region)).or(mask.take())
            } else {
                None
            };
            // And the element's own fade, and its blend over a shadow of
            // its own: a reader lays both on what the filter made, and on
            // one group with the effects the shadow showed through it.
            let over = effected && (faded || blend_over_effects);
            let (within, carried) = match cut {
                cut if cut.is_some() || over => {
                    got.groups.push(ImportedGroup {
                        name: if cut.is_some() {
                            "Cut".to_string()
                        } else if faded {
                            "Faded".to_string()
                        } else {
                            "Blended".to_string()
                        },
                        mask: cut,
                        opacity: if effected && faded {
                            group.opacity().get()
                        } else {
                            1.0
                        },
                        blend: if mine != chitrakar_doc::BlendMode::Normal {
                            mine
                        } else {
                            place.blend
                        },
                        effects: Vec::new(),
                        within,
                    });
                    (Some(got.groups.len() - 1), true)
                }
                _ => (within, false),
            };
            got.groups.push(ImportedGroup {
                name: if !group.id().is_empty() {
                    group.id().to_string()
                } else if soft_here.is_some() {
                    "Masked".to_string()
                } else if faded {
                    "Faded".to_string()
                } else if blended {
                    "Blended".to_string()
                } else if effected {
                    "Shadowed".to_string()
                } else {
                    "Group".to_string()
                },
                mask,
                // What was folded on the way down comes onto the group too,
                // and the fade its outline says its layer had, which the
                // paint under it was carrying (`effects_of`).
                opacity: if faded && !carried {
                    opacity * group.opacity().get()
                } else {
                    opacity
                } * lifted.unwrap_or(1.0),
                blend: if carried {
                    chitrakar_doc::BlendMode::Normal
                } else if mine != chitrakar_doc::BlendMode::Normal {
                    mine
                } else {
                    place.blend
                },
                effects: fx.clone().unwrap_or_else(|| place.effects.clone()),
                within,
            });
            // What is under it comes in with that fade taken back out of
            // its paint. Exact for text, whose glyphs do not overlap; where
            // a fill and a stroke drawn as a second shape overlap, they
            // were two faded paints and are now one faded group, which is
            // a little lighter where both are — against an outline that
            // was otherwise measured from a fade it could not see.
            (
                clip,
                Some(got.groups.len() - 1),
                1.0 / lifted.unwrap_or(1.0),
            )
        } else {
            (clip, within, opacity)
        };
    // A group the file has a name for, of more than one thing, is a group
    // here: its layers and groups were flattened away, and a drawing of ten
    // layers was three hundred rows called Path. Only where that changes
    // nothing of the picture, and not where it is all there is in the group
    // over it.
    let within = if within == place.within
        && WORDS.with(|w| w.get())
        && !group.id().is_empty()
        && !place.alone
        && place.text.is_none()
        && place.effects.is_empty()
        && place.fade.is_none()
        && fx.is_none()
        && place.blend == chitrakar_doc::BlendMode::Normal
        && mine == chitrakar_doc::BlendMode::Normal
        && got.groups.len() < GROUPS_KEPT
        && deep_in(&got.groups, within) < GROUPS_DEEP
        && draws_more_than_one(group)
        && !holds_a_blend(group)
        && !holds_a_shadow(group)
    {
        got.groups.push(ImportedGroup {
            name: group.id().to_string(),
            mask: None,
            opacity: 1.0,
            blend: chitrakar_doc::BlendMode::Normal,
            effects: Vec::new(),
            within,
        });
        Some(got.groups.len() - 1)
    } else {
        within
    };
    // What is under this group goes in there, with the group's blend when
    // it is not a group of its own.
    let place = Place {
        within,
        blend: if within != place.within {
            chitrakar_doc::BlendMode::Normal
        } else if mine != chitrakar_doc::BlendMode::Normal {
            mine
        } else {
            place.blend
        },
        text: place.text,
        alone: group.children().len() == 1,
        fade: if within != place.within {
            None
        } else if fx.is_some() {
            fade
        } else {
            place.fade
        },
        effects: if within != place.within {
            Vec::new()
        } else {
            fx.unwrap_or_else(|| place.effects.clone())
        },
    };
    let clip = clip.as_ref();
    let worn = clip.map(|c| mask_of(c));
    for child in group.children() {
        match child {
            usvg::Node::Group(g) => walk(
                g,
                opacity,
                clip,
                place.clone(),
                truth.map(|t| t.pre_concat(g.transform())),
                got,
            ),
            usvg::Node::Path(p) => {
                if p.is_visible() {
                    // A pattern fill comes in as a picture under the rest
                    // of the path (`pattern_picture`); a path with nothing
                    // else to it is that picture alone.
                    let stands = place.text.or(truth).unwrap_or_else(|| p.abs_transform());
                    let patterned = match p.fill().map(|f| (f, f.paint())) {
                        Some((f, usvg::Paint::Pattern(pattern))) => {
                            let alpha = f.opacity().get() * opacity;
                            let below = got.shapes.len();
                            if let Some(mut pic) =
                                pattern_picture(p, pattern, stands, alpha, clip, below, None)
                            {
                                pic.within = within;
                                pic.blend = place.blend;
                                pic.effects = place.effects.clone();
                                got.pics.push(pic);
                            }
                            true
                        }
                        _ => false,
                    };
                    // And a stroke painted with one is the same picture
                    // seen through the stroke's outline, above the fill: it
                    // came in as nothing at all.
                    let pattern_stroke = match p.stroke().map(|s| (s, s.paint())) {
                        Some((s, usvg::Paint::Pattern(pattern))) => {
                            let alpha = s.opacity().get() * opacity;
                            let below =
                                got.shapes.len() + usize::from(p.fill().is_some() && !patterned);
                            if let Some(mut pic) = stroke_rings(p, s, stands).and_then(|rings| {
                                pattern_picture(p, pattern, stands, alpha, clip, below, Some(rings))
                            }) {
                                pic.within = within;
                                pic.blend = place.blend;
                                pic.effects = place.effects.clone();
                                got.pics.push(pic);
                            }
                            true
                        }
                        _ => false,
                    };
                    // Nothing left for a shape to carry: the fill and the
                    // stroke are both pictures, or one is and the other
                    // is not there.
                    let fill_left = p.fill().is_some() && !patterned;
                    let stroke_left = p.stroke().is_some() && !pattern_stroke;
                    if (patterned || pattern_stroke) && !fill_left && !stroke_left {
                        continue;
                    }
                    let said = if place.text.is_some() {
                        usvg::Transform::default()
                    } else {
                        p.abs_transform()
                    };
                    let shift = if place.text.is_some() {
                        None
                    } else {
                        moved(said)
                    };
                    let fixed = shift.map(as_doc);
                    // A shape wholly inside a rectangular clip is not cut
                    // by it, and wears nothing: a Figma frame's or a chart's
                    // axes' clip worn by each of two thousand points made
                    // every frame work out two thousand masks over the
                    // whole page, half a minute a zoom.
                    let uncut = place.effects.is_empty()
                        && clip
                            .and_then(|c| rect_of(c))
                            .is_some_and(|[x0, y0, x1, y1]| {
                                // (A text's outlines are where the text is,
                                // whatever they say: asked where they said,
                                // an underline ran on past its clip.)
                                let b = match place.text {
                                    Some(at) => p.stroke_bounding_box().transform(at),
                                    None => {
                                        let b = p.abs_stroke_bounding_box();
                                        shift.map_or(Some(b), |f| b.transform(f))
                                    }
                                };
                                let Some(b) = b else {
                                    return false;
                                };
                                b.left() >= x0
                                    && b.top() >= y0
                                    && b.right() <= x1
                                    && b.bottom() <= y1
                            });
                    let painted = shapes_of(p, said, opacity);
                    let pieces = painted.pieces;
                    // Several layers from one shape cast one shadow, and
                    // come down by one blend, as a group: from the first of
                    // them alone, a shape's shadow missed what its line
                    // added.
                    let as_one = painted.nodes.len() > 1
                        && (!place.effects.is_empty()
                            || place.blend != chitrakar_doc::BlendMode::Normal);
                    let plain = Place {
                        within: Some(got.groups.len()),
                        ..Place::default()
                    };
                    let (within, place, uncut) = if as_one {
                        got.groups.push(ImportedGroup {
                            name: if p.id().is_empty() {
                                "Path".to_string()
                            } else {
                                p.id().to_string()
                            },
                            mask: if uncut { None } else { worn.clone() },
                            opacity: place.fade.unwrap_or(1.0),
                            blend: place.blend,
                            effects: place.effects.clone(),
                            within,
                        });
                        (plain.within, &plain, true)
                    } else {
                        (within, &place, uncut)
                    };
                    for (k, mut node) in painted.nodes.into_iter().enumerate() {
                        let mask = if uncut { None } else { worn.clone() };
                        // The pieces of one stroke go into a group of
                        // their own, which is what is faded, cut, blended
                        // and shadowed.
                        let inside = match pieces {
                            Some((first, fade)) if k >= first => {
                                if k == first {
                                    got.groups.push(ImportedGroup {
                                        name: if p.id().is_empty() {
                                            "Path".to_string()
                                        } else {
                                            p.id().to_string()
                                        },
                                        mask: mask.clone(),
                                        opacity: fade,
                                        blend: place.blend,
                                        effects: place.effects.clone(),
                                        within,
                                    });
                                }
                                Some(got.groups.len() - 1)
                            }
                            _ => None,
                        };
                        if inside.is_none() {
                            node.mask = mask;
                            node.blend = place.blend;
                            if let Some(fade) = place.fade {
                                unfade(&mut node, fade);
                            }
                            node.effects = place.effects.clone();
                        }
                        if let Some(f) = fixed {
                            node.transform = f.compose(node.transform);
                        }
                        got.shapes.push(node);
                        got.within.push(inside.or(within));
                    }
                }
            }
            // Text arrives as the outlines usvg set it in — in the text's
            // own space, not the document's: what usvg flattens a text
            // into carries none of the text's placement or its groups'.
            // Every block came in where it would stand with none at all,
            // so text in a moved or turned group, or moved itself, landed
            // at the page's corner. The placement goes onto each outline
            // as its own transform, which carries its gradient and its
            // stroke with it; a clip is in the space the layer sits in and
            // stays where it is.
            usvg::Node::Text(t) => {
                // Walked with the text's own placement as the truth, so
                // each outline is put where the text stands whatever the
                // reader said it was: the reader's glyphs used to come in
                // the text's own space and its newer ones come placed,
                // while a decoration line can say either — and composing
                // the placement onto every one placed the newer glyphs
                // twice, turned text turned again.
                //
                // Every outline a text is set in is read in the text's own
                // space, whatever the reader says its transform is: the
                // reader's glyphs used to say none and its newer ones say
                // the text's, while its underlines still say none — and
                // read through what each said, the newer glyphs were
                // placed twice, a turned caption turned again.
                let before = got.shapes.len();
                let a = t.abs_transform();
                let stands = moved(a).map_or(a, |f| f.pre_concat(a));
                let inside = Place {
                    text: Some(stands),
                    ..place.clone()
                };
                let was = TEXT_BOX.with(|b| b.replace(t.bounding_box().to_non_zero_rect()));
                let made = (got.groups.len(), got.pics.len());
                let plain = place.fade.is_none();
                walk(t.flattened(), opacity, clip, inside, None, got);
                TEXT_BOX.with(|b| b.set(was));
                // As words that can be edited, where they come out the same.
                if WORDS.with(|w| w.get()) && got.shapes.len() > before {
                    let words = (plain && made == (got.groups.len(), got.pics.len()))
                        .then(|| crate::svg_words::live(t, opacity))
                        .flatten()
                        // (Several would each cast the shadow, or blend.)
                        .filter(|nodes| {
                            nodes.len() == 1
                                || got.shapes[before].effects.is_empty()
                                    && got.shapes[before].blend == chitrakar_doc::BlendMode::Normal
                        });
                    match words {
                        Some(nodes) => {
                            let gone = got.shapes.split_off(before);
                            let stood = got.within[before];
                            got.within.truncate(before);
                            let cut = gone.iter().find_map(|n| n.mask.clone());
                            for mut node in nodes {
                                node.mask = cut.clone();
                                node.blend = gone[0].blend;
                                node.effects = gone[0].effects.clone();
                                if !t.id().is_empty() {
                                    node.name = t.id().to_string();
                                }
                                crate::svg_words::stand(&mut node, as_doc(stands));
                                got.shapes.push(node);
                                got.within.push(stood);
                            }
                            continue;
                        }
                        None => WORDS_LEFT.with(|n| n.set(n.get() + 1)),
                    }
                }
                // Its outlines are named after it, where it has a name:
                // they came in as so many layers called "Path".
                if !t.id().is_empty() {
                    for node in &mut got.shapes[before..] {
                        if node.name == "Path" {
                            node.name = t.id().to_string();
                        }
                    }
                }
                let placed = as_doc(stands);
                for node in &mut got.shapes[before..] {
                    node.transform = placed.compose(node.transform);
                }
            }
            // A picture the file carries, which used to be dropped on the
            // floor: an SVG with a photograph in it came in as the shapes
            // around the photograph and nothing where it was, silently.
            usvg::Node::Image(img) => {
                if !img.is_visible() {
                    continue;
                }
                match img.kind() {
                    // A nested SVG is not a picture at all — it is more
                    // of the same file, and it comes in as shapes.
                    // Its own canvas is placed where the image stands — the
                    // image's x, y, width and height, its view box and its
                    // ancestors' transforms are all on the image — and what
                    // is walked inside is in that canvas. It came in at the
                    // page's corner at its own size, wherever it was put.
                    usvg::ImageKind::SVG(tree) => {
                        //
                        // Walked with where it stands as the truth, so its
                        // clips, masks, patterns and shadows go with its
                        // shapes: the shapes alone were moved, and a logo's
                        // clip stayed at the page's corner.
                        let a = img.abs_transform();
                        let stands = moved(a).map_or(a, |f| f.pre_concat(a));
                        // It ends at its own edge, as a picture does.
                        let (size, drawn) = (tree.size(), tree.root().abs_layer_bounding_box());
                        let spills = drawn.left() < -0.01
                            || drawn.top() < -0.01
                            || drawn.right() > size.width() + 0.01
                            || drawn.bottom() > size.height() + 0.01;
                        let edge = spills
                            .then(|| size.to_non_zero_rect(0.0, 0.0))
                            .map(|r| vec![rect_ring(r, stands)]);
                        let cut = match (edge, clip) {
                            (Some(edge), Some(c)) => narrowed(edge, c.clone()),
                            (Some(edge), None) => Some(edge),
                            (None, c) => c.cloned(),
                        };
                        if cut.as_ref().is_some_and(|c| c.is_empty()) {
                            continue;
                        }
                        // And what blends in it meets nothing outside it.
                        let mut inside = place.clone();
                        if holds_a_blend(tree.root()) {
                            got.groups.push(ImportedGroup {
                                name: if img.id().is_empty() {
                                    "Group".to_string()
                                } else {
                                    img.id().to_string()
                                },
                                mask: None,
                                opacity: place.fade.unwrap_or(1.0),
                                blend: place.blend,
                                effects: place.effects.clone(),
                                within,
                            });
                            inside = Place {
                                within: Some(got.groups.len() - 1),
                                ..Place::default()
                            };
                        }
                        walk(
                            tree.root(),
                            opacity,
                            cut.as_ref(),
                            inside,
                            Some(stands),
                            got,
                        );
                    }
                    kind => {
                        if let Some(mut pic) = picture_of(img, kind, opacity, got.shapes.len()) {
                            // Put right where usvg's own account of where
                            // the group stands is out, as a path in it is:
                            // a pattern's contents in its box's units sit in
                            // a group whose scale they are never told about,
                            // so a picture tiling a shape came in a unit
                            // square at the tile's corner and the shape came
                            // in clear. The correction is the group's — a
                            // path's own transform is its group's, and a
                            // picture's is that and its own placement on its
                            // pixels, which the group's correction leaves be.
                            if let Some(f) = fix(group.abs_transform()) {
                                pic.transform = f.compose(pic.transform);
                            }
                            pic.clip = worn.clone();
                            pic.within = within;
                            pic.blend = place.blend;
                            pic.effects = place.effects.clone();
                            got.pics.push(pic);
                        }
                    }
                }
            }
        }
    }
}

/// The most pixels a soft mask is drawn with before it is drawn coarser.
const SOFT_MOST: f32 = 16_000_000.0;

/// The most pixels every soft mask and pattern of one file are drawn with
/// together. Held to each alone, three hundred masked rectangles in a
/// file of 40 KB asked for gigabytes and stopped the engine; past this,
/// what is left is drawn coarser, and said.
const DRAWN_MOST: f32 = if cfg!(test) {
    4_000_000.0
} else {
    48_000_000.0
};

/// The pixels a mask or pattern of `area` pixels at full size may have,
/// what is left of the file's `DRAWN_MOST` taken into account: never
/// fewer than a small tile's, so each still has a shape.
fn drawn_room(most: f32, area: f32) -> f32 {
    // A small tile's worth each, past the budget, until a quarter as much
    // again has gone that way; then the smallest that keeps a shape. A
    // floor as big for every one let twelve thousand masked rectangles
    // ask for three gigabytes and a minute and a half.
    let used = DRAWN_USED.with(|d| d.get());
    let floor = if used < DRAWN_MOST * 1.25 {
        65_536.0
    } else {
        256.0
    };
    let left = (DRAWN_MOST - used).max(floor);
    if area.min(most) > left {
        COARSER.with(|c| c.set(true));
    }
    most.min(left)
}

/// What a mask or pattern of `pixels` took from the file's budget.
fn drawn_spent(pixels: u32) {
    DRAWN_USED.with(|d| d.set(d.get() + pixels as f32));
}

/// What a soft mask on a group placed at `at` lets through, with
/// `region` cut out of it as well, as a raster mask over the box both
/// reach — in document units, a pixel a unit unless that is more than
/// `SOFT_MOST` — whose pixels go into `got` to be pooled.
///
/// The mask is drawn as a reader draws it: its contents (brought in by
/// `walk`, like any of the file's) in the space of the group wearing it,
/// cut to the mask's own rectangle, and read as luminance times alpha on
/// the colours a device shows, or alpha alone; a mask on the mask
/// multiplies in.
fn soft_mask(
    m: &usvg::Mask,
    at: usvg::Transform,
    region: Option<&Vec<Vec<[f32; 2]>>>,
    got: &mut Gathered,
) -> Option<chitrakar_doc::Mask> {
    // The box every mask's rectangle and the region all reach.
    let mut reach = [f32::MIN, f32::MIN, f32::MAX, f32::MAX];
    let mut meet = |pts: &mut dyn Iterator<Item = [f32; 2]>| {
        let mut b = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
        for p in pts {
            b = [
                b[0].min(p[0]),
                b[1].min(p[1]),
                b[2].max(p[0]),
                b[3].max(p[1]),
            ];
        }
        reach = [
            reach[0].max(b[0]),
            reach[1].max(b[1]),
            reach[2].min(b[2]),
            reach[3].min(b[3]),
        ];
    };
    meet(&mut rect_ring(m.rect(), at).into_iter());
    if let Some(r) = region {
        meet(&mut r.iter().flatten().copied());
    }
    let (x0, y0) = (reach[0].floor(), reach[1].floor());
    let (x1, y1) = (reach[2].ceil(), reach[3].ceil());
    let key = format!("svg-mask:{}", got.masks.len());
    let raster = |w: u32, h: u32, transform: chitrakar_doc::Transform| chitrakar_doc::Mask {
        kind: chitrakar_doc::MaskKind::Raster {
            resource_id: key.clone(),
            width: w,
            height: h,
            transform,
        },
        invert: false,
        feather: 0.0,
    };
    if !(x1 - x0 >= 1.0 && y1 - y0 >= 1.0 && (x1 - x0).is_finite() && (y1 - y0).is_finite()) {
        // Nothing reaches anywhere: a mask that lets nothing through.
        got.masks.push(ImportedMask {
            key: key.clone(),
            width: 1,
            height: 1,
            rgba: vec![255, 255, 255, 0],
        });
        return Some(raster(1, 1, chitrakar_doc::Transform::default()));
    }
    // As many pixels as `SOFT_MOST` at most, and no side longer than a
    // page can be: held to the total alone, a mask a billion wide and a
    // few tall kept the total and asked for a row no machine has.
    let side = chitrakar_doc::MAX_CANVAS_SIDE as f32;
    let k = (drawn_room(SOFT_MOST, (x1 - x0) * (y1 - y0)) / ((x1 - x0) * (y1 - y0)))
        .sqrt()
        .min(side / (x1 - x0))
        .min(side / (y1 - y0))
        .min(1.0);
    let (w, h) = (
        ((x1 - x0) * k).ceil().max(1.0) as u32,
        ((y1 - y0) * k).ceil().max(1.0) as u32,
    );
    drawn_spent(w * h);
    // Document → the mask's pixels.
    let grid = usvg::Transform::from_scale(k, k).pre_translate(-x0, -y0);
    let mut cover = vec![1.0f32; (w * h) as usize];
    mask_cover(m, at, grid, w, h, &mut cover)?;
    if let Some(r) = region {
        let shown = draw_coverage(w, h, |doc| {
            let root = doc.root();
            let main = placed(r.clone(), grid);
            let mut node = Node::vector(
                "region",
                VectorShape::Path {
                    handles: vec![[0.0; 4]; main[0].len()],
                    points: main[0].clone(),
                    closed: true,
                    smooth: false,
                    subpaths: main[1..].iter().cloned().map(Into::into).collect(),
                },
            );
            if let NodeKind::Vector { fill, .. } = &mut node.kind {
                *fill = Some(AuthoredColor::Srgb {
                    r: 1.0,
                    g: 1.0,
                    b: 1.0,
                    a: 1.0,
                });
            }
            vec![chitrakar_doc::Command::AddNode {
                parent: root,
                index: 0,
                node: Box::new(node),
            }]
        })?;
        for (c, px) in cover.iter_mut().zip(&shown.pixels) {
            *c *= px.a.clamp(0.0, 1.0);
        }
    }
    got.masks.push(ImportedMask {
        key: key.clone(),
        width: w,
        height: h,
        rgba: cover
            .iter()
            .flat_map(|c| [255, 255, 255, (c.clamp(0.0, 1.0) * 255.0).round() as u8])
            .collect(),
    });
    Some(raster(
        w,
        h,
        chitrakar_doc::Transform {
            a: 1.0 / k,
            b: 0.0,
            c: 0.0,
            d: 1.0 / k,
            e: x0,
            f: y0,
        },
    ))
}

/// A rectangle in a group's space as the ring it is on the page.
fn rect_ring(r: usvg::NonZeroRect, at: usvg::Transform) -> Vec<[f32; 2]> {
    placed(
        vec![vec![
            [r.left(), r.top()],
            [r.right(), r.top()],
            [r.right(), r.bottom()],
            [r.left(), r.bottom()],
        ]],
        at,
    )
    .remove(0)
}

/// Colours read again through a filter's one table of numbers
/// (`feColorMatrix`), on the values a screen shows or in light.
struct Recolour {
    by: [f32; 20],
    in_light: bool,
}

impl Recolour {
    fn of(&self, px: [f32; 4]) -> [f32; 4] {
        let lit = |v: f32| match self.in_light {
            true if v <= 0.04045 => v / 12.92,
            true => ((v + 0.055) / 1.055).powf(2.4),
            false => v,
        };
        let shown = |v: f32| match self.in_light {
            true if v <= 0.003_130_8 => v * 12.92,
            true => 1.055 * v.powf(1.0 / 2.4) - 0.055,
            false => v,
        };
        let from = [lit(px[0]), lit(px[1]), lit(px[2]), px[3], 1.0];
        let row = |k: usize| {
            (0..5)
                .map(|i| self.by[k * 5 + i] * from[i])
                .sum::<f32>()
                .clamp(0.0, 1.0)
        };
        [shown(row(0)), shown(row(1)), shown(row(2)), row(3)]
    }
}

/// A filter that only recolours what it is laid on: the box it works in,
/// the space that box is said in, and the colours.
type Whitened = (usvg::NonZeroRect, usvg::Transform, Recolour);

/// The filters that only recolour what a mask holds, all of it, the
/// innermost first. Cairo says every see-through group so, and with it every
/// PDF that Inkscape or `pdftocairo` writes out again: as a black sheet half
/// there, turned white by such a filter; and a picture with holes as one
/// whose lightness another has made its cover, under that. Passed over, as
/// filters the editor has no effect for are, the sheet stayed black and hid
/// all it was worn by.
fn whitened(root: &usvg::Group) -> Vec<Whitened> {
    let mut found = Vec::new();
    let mut at = root;
    loop {
        let plain = at.opacity().get() == 1.0 && at.mask().is_none() && at.clip_path().is_none();
        if !at.filters().is_empty() {
            match only_recolours(at) {
                Some(by) if plain => found.push(by),
                _ => break,
            }
        }
        match at.children() {
            [usvg::Node::Group(only)] if plain => at = only,
            _ => break,
        }
    }
    found.reverse();
    found
}

/// The one step of a group's one filter, where that is a table of colours.
fn only_recolours(at: &usvg::Group) -> Option<Whitened> {
    use usvg::filter::{ColorInterpolation, ColorMatrixKind, Input, Kind};
    let [filter] = at.filters() else { return None };
    let [step] = filter.primitives() else {
        return None;
    };
    let Kind::ColorMatrix(m) = step.kind() else {
        return None;
    };
    if *m.input() != Input::SourceGraphic {
        return None;
    }
    let by = match m.kind() {
        ColorMatrixKind::Matrix(v) => v.as_slice().try_into().ok()?,
        ColorMatrixKind::LuminanceToAlpha => {
            let mut by = [0.0; 20];
            by[15..18].copy_from_slice(&[0.2125, 0.7154, 0.0721]);
            by
        }
        _ => return None,
    };
    // The step's own box where it has one, within the filter's.
    let (all, own) = (filter.rect(), step.rect());
    let within = usvg::NonZeroRect::from_ltrb(
        all.left().max(own.left()),
        all.top().max(own.top()),
        all.right().min(own.right()),
        all.bottom().min(own.bottom()),
    )?;
    Some((
        within,
        at.abs_transform(),
        Recolour {
            by,
            in_light: step.color_interpolation() == ColorInterpolation::LinearRGB,
        },
    ))
}

/// One mask's coverage multiplied into `cover`, a `w`×`h` grid that
/// `grid` carries the document onto; and the mask on it, if any.
fn mask_cover(
    m: &usvg::Mask,
    at: usvg::Transform,
    grid: usvg::Transform,
    w: u32,
    h: u32,
    cover: &mut [f32],
) -> Option<()> {
    let seen = grid.pre_concat(at);
    let left = FILTERS_LEFT.with(|n| n.get());
    let drawn = draw_coverage(w, h, |doc| {
        // Its contents, in the space of the group wearing it — usvg's
        // word for where they stand is no better here than in a pattern.
        let mut inside = Gathered::default();
        walk(
            m.root(),
            1.0,
            None,
            Place::default(),
            Some(usvg::Transform::default()),
            &mut inside,
        );
        let root = doc.root();
        let group = doc.peek_next_id();
        let mut g = Node::group("mask");
        g.transform = as_doc(seen);
        // Cut to the mask's own rectangle.
        g.mask = Some(mask_of(&[rect_ring(m.rect(), seen)]));
        let mut cmds = vec![chitrakar_doc::Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(g),
        }];
        let first = chitrakar_doc::NodeId(group.0 + 1);
        cmds.extend(inside.into_commands(doc, group, 0, first));
        cmds
    })?;
    let luminance = m.kind() == usvg::MaskType::Luminance;
    // Each read here, so not among those said to be left out; what else is
    // in there is.
    let recolours: Vec<_> = whitened(m.root())
        .into_iter()
        .map(|(rect, space, by)| (rect, seen.pre_concat(space).invert(), by))
        .collect();
    FILTERS_LEFT.with(|n| n.set(n.get().saturating_sub(recolours.len()).max(left)));
    for (at, (c, px)) in cover.iter_mut().zip(&drawn.pixels).enumerate() {
        let mut px = px.to_srgb8().map(|v| v as f32 / 255.0);
        for (rect, back, by) in &recolours {
            let mut p = usvg::tiny_skia_path::Point::from_xy(
                (at as u32 % w) as f32 + 0.5,
                (at as u32 / w) as f32 + 0.5,
            );
            if let Some(back) = back {
                back.map_point(&mut p);
            }
            // Past the filter's own box there is nothing.
            let inside = back.is_some()
                && p.x >= rect.left()
                && p.y >= rect.top()
                && p.x <= rect.right()
                && p.y <= rect.bottom();
            px = if inside { by.of(px) } else { [0.0; 4] };
        }
        let [r, g, b, a] = px;
        *c *= if luminance {
            (0.2125 * r + 0.7154 * g + 0.0721 * b) * a
        } else {
            a
        };
    }
    match m.mask() {
        Some(inner) => mask_cover(inner, at, grid, w, h, cover),
        None => Some(()),
    }
}

/// A page `w`×`h` with what `build` puts on it, drawn by the engine.
fn draw_coverage(
    w: u32,
    h: u32,
    build: impl FnOnce(&mut chitrakar_doc::Document) -> Vec<chitrakar_doc::Command>,
) -> Option<chitrakar_render::Surface> {
    let mut doc = chitrakar_doc::Document::new(w, h, chitrakar_color::ColorMode::Rgb);
    let cmds = build(&mut doc);
    doc.apply(chitrakar_doc::Command::Batch(cmds)).ok()?;
    chitrakar_render::render(&doc).ok()
}

/// The most pixels a pattern's picture is drawn with before it is drawn
/// coarser instead: a pattern behind a whole poster is still one layer.
const PATTERN_MOST: f32 = 16_000_000.0;

/// A path filled with a pattern, as a picture of the pattern laid across
/// the path's box and seen only through its outline.
///
/// The engine has no pattern fill — a tile repeated under a transform of
/// its own — so a hatched or textured shape used to come in with no fill
/// at all, silently. What a reader does is draw the tile once at the
/// scale it will be seen at and repeat it across the page through the
/// pattern's transform; this does the same with the engine's own
/// renderer for the tile (whose contents are more of the same file, and
/// come in through `walk` like any other), and lays the result across the
/// box at a pixel a document unit. The outline goes on as the picture's
/// mask, so it is still the shape it was: a layer can be moved, and its
/// mask edited, where a fill would have been lost.
fn pattern_picture(
    path: &usvg::Path,
    pattern: &usvg::Pattern,
    // Where the path stands, which is not always where it says it does
    // (`walk`).
    abs: usvg::Transform,
    opacity: f32,
    clip: Option<&Vec<Vec<[f32; 2]>>>,
    below: usize,
    // What the pattern shows through, in the page's space: the path's
    // fill unless said (a stroke's outline, for a pattern stroke).
    through: Option<Vec<Vec<[f32; 2]>>>,
) -> Option<ImportedImage> {
    let mut outline: Vec<Vec<[f32; 2]>> = match through {
        Some(rings) => rings.into_iter().filter(|r| r.len() >= 3).collect(),
        None => as_even_odd(path, rings_in(path, abs), 1.0)
            .iter()
            .map(Ring::flattened)
            .filter(|r| r.len() >= 3)
            .collect(),
    };
    if outline.is_empty() {
        return None;
    }
    if let Some(c) = clip {
        outline = narrowed(outline, c.clone())?;
        if outline.is_empty() {
            return None;
        }
    }
    // The tile, drawn at the scale it is seen at, as a reader draws it.
    let seen = abs.pre_concat(pattern.transform());
    let (sx, sy) = seen.get_scale();
    let rect = pattern.rect();
    let (tw, th) = (
        (rect.width() * sx).round().max(1.0) as u32,
        (rect.height() * sy).round().max(1.0) as u32,
    );
    if (tw as f32) * (th as f32) > PATTERN_MOST {
        return None;
    }
    // Drawn to fill its whole pixels: a tile 22.6 pixels across, drawn
    // at its own scale into 23, left its last column part clear, and
    // every repeat of it showed as a seam. Stretched by that fraction
    // here and shrunk by it again where it is laid, it lands where it
    // was meant to.
    let (sx, sy) = (tw as f32 / rect.width(), th as f32 / rect.height());
    let tile = draw_tile(pattern.root(), tw, th, sx, sy)?;
    // Page → tile pixels: the inverse of where the tile's pixels land.
    let place = seen
        .pre_translate(rect.x(), rect.y())
        .pre_scale(1.0 / sx, 1.0 / sy);
    let back = place.invert()?;
    // The box the outline covers, in document units, whole pixels out.
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for p in outline.iter().flatten() {
        x0 = x0.min(p[0]);
        y0 = y0.min(p[1]);
        x1 = x1.max(p[0]);
        y1 = y1.max(p[1]);
    }
    let (x0, y0) = (x0.floor(), y0.floor());
    let (x1, y1) = (x1.ceil(), y1.ceil());
    let (bw, bh) = (x1 - x0, y1 - y0);
    if !(bw >= 1.0 && bh >= 1.0) {
        return None;
    }
    let k = (drawn_room(PATTERN_MOST, bw * bh) / (bw * bh))
        .sqrt()
        .min(1.0);
    let (w, h) = (
        (bw * k).ceil().max(1.0) as u32,
        (bh * k).ceil().max(1.0) as u32,
    );
    drawn_spent(w * h);
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for j in 0..h {
        for i in 0..w {
            let mut q = usvg::tiny_skia_path::Point::from_xy(
                x0 + (i as f32 + 0.5) / k,
                y0 + (j as f32 + 0.5) / k,
            );
            back.map_point(&mut q);
            rgba.extend_from_slice(&sample_wrapped(&tile, q.x - 0.5, q.y - 0.5).to_srgb8());
        }
    }
    let name = if path.id().is_empty() {
        "Pattern".to_string()
    } else {
        path.id().to_string()
    };
    Some(ImportedImage {
        name,
        rgba,
        width: w,
        height: h,
        transform: chitrakar_doc::Transform {
            a: 1.0 / k,
            b: 0.0,
            c: 0.0,
            d: 1.0 / k,
            e: x0,
            f: y0,
        },
        opacity: opacity.min(1.0),
        below,
        within: None,
        blend: chitrakar_doc::BlendMode::Normal,
        effects: Vec::new(),
        clip: Some(mask_of(&outline)),
    })
}

/// A pattern's tile as the engine draws it: what it holds, brought in as
/// any file's contents are, on a page the tile's size in device pixels.
fn draw_tile(
    root: &usvg::Group,
    w: u32,
    h: u32,
    sx: f32,
    sy: f32,
) -> Option<chitrakar_render::Surface> {
    // The tile's own space is where the pattern's contents stand — and none
    // of them is the text the tile may fill, whose box each took for its own.
    let mut got = Gathered::default();
    let was = TEXT_BOX.with(|b| b.replace(None));
    walk(
        root,
        1.0,
        None,
        Place::default(),
        Some(usvg::Transform::default()),
        &mut got,
    );
    TEXT_BOX.with(|b| b.set(was));
    draw_coverage(w, h, |doc| {
        let root_id = doc.root();
        let group = doc.peek_next_id();
        let mut g = Node::group("tile");
        g.transform = as_doc(usvg::Transform::from_scale(sx, sy));
        let mut cmds = vec![chitrakar_doc::Command::AddNode {
            parent: root_id,
            index: 0,
            node: Box::new(g),
        }];
        let first = chitrakar_doc::NodeId(group.0 + 1);
        cmds.extend(got.into_commands(doc, group, 0, first));
        cmds
    })
}

/// A tile's colour at a point in its pixels, the tile repeating every way
/// and its neighbours mixed in by how near they are.
fn sample_wrapped(tile: &chitrakar_render::Surface, x: f32, y: f32) -> chitrakar_color::LinearRgba {
    let (w, h) = (tile.width as i64, tile.height as i64);
    let (fx, fy) = (x.floor(), y.floor());
    let (tx, ty) = (x - fx, y - fy);
    let at = |i: i64, j: i64| tile.pixels[(j.rem_euclid(h) * w + i.rem_euclid(w)) as usize];
    let (i, j) = (fx as i64, fy as i64);
    let mix = |a: chitrakar_color::LinearRgba, b: chitrakar_color::LinearRgba, t: f32| {
        chitrakar_color::LinearRgba {
            r: a.r + (b.r - a.r) * t,
            g: a.g + (b.g - a.g) * t,
            b: a.b + (b.b - a.b) * t,
            a: a.a + (b.a - a.a) * t,
        }
    };
    mix(
        mix(at(i, j), at(i + 1, j), tx),
        mix(at(i, j + 1), at(i + 1, j + 1), tx),
        ty,
    )
}

/// A picture's bytes as an upright PNG, where it is stored turned on
/// its side — its upright size is not its stored one; `None` otherwise.
fn upright_if_turned(bytes: &[u8]) -> Option<Vec<u8>> {
    let stored = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()?;
    let decoded = crate::decode(bytes).ok()?;
    if (decoded.width, decoded.height) == stored {
        return None;
    }
    crate::encode_png(decoded.width, decoded.height, &decoded.rgba8).ok()
}

/// One embedded picture, decoded and placed.
///
/// usvg hands the bytes over as the file stored them and says what
/// rectangle they are drawn into; the picture's own pixel grid is
/// whatever the bytes turn out to be, so the scale between the two is
/// part of where it goes. GIF and WebP arrive here as bytes this crate
/// has no decoder for — they are passed over rather than guessed at,
/// which is the same answer as before for those two and a picture for
/// the two that matter.
/// The file without draw.io's warning to readers that cannot show its
/// labels: every `<text>` element whose whole content is "Text is not
/// SVG - cannot display", taken out tag and all. A label that only says
/// it among other words is left as it is. Nothing when there is none.
/// The properties whose keyword values the reader knows in one spelling
/// alone, and those spellings.
const CASED_PROPS: [&[u8]; 14] = [
    b"fill",
    b"stroke",
    b"color",
    b"stop-color",
    b"flood-color",
    b"lighting-color",
    b"stroke-linecap",
    b"stroke-linejoin",
    b"fill-rule",
    b"clip-rule",
    b"visibility",
    b"display",
    b"overflow",
    b"pointer-events",
];
const CASED_WORDS: [&[u8]; 17] = [
    b"currentColor",
    b"none",
    b"transparent",
    b"butt",
    b"round",
    b"square",
    b"miter",
    b"miter-clip",
    b"arcs",
    b"bevel",
    b"nonzero",
    b"evenodd",
    b"visible",
    b"hidden",
    b"collapse",
    b"inherit",
    b"inline",
];

/// A value that is one of the keywords in another case, in the reader's
/// spelling, whitespace and `!important` kept as they stand.
fn cased_value(v: &[u8]) -> Option<Vec<u8>> {
    let start = v.iter().position(|b| !b.is_ascii_whitespace())?;
    let end = v
        .iter()
        .position(|b| *b == b'!')
        .unwrap_or(v.len())
        .max(start);
    let word_end = v[..end]
        .iter()
        .rposition(|b| !b.is_ascii_whitespace())
        .map_or(start, |i| i + 1);
    let word = &v[start..word_end];
    let canon = CASED_WORDS.iter().find(|k| k.eq_ignore_ascii_case(word))?;
    if *canon == word {
        return None;
    }
    let mut out = v[..start].to_vec();
    out.extend_from_slice(canon);
    out.extend_from_slice(&v[word_end..]);
    Some(out)
}

fn cased_prop(name: &[u8]) -> bool {
    CASED_PROPS.iter().any(|p| p.eq_ignore_ascii_case(name))
}

/// CSS declarations (a `style` attribute's, or a `<style>` sheet's) with
/// the keyword values of the properties above in the reader's spelling.
fn cased_declarations(css: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(css.len());
    let mut changed = false;
    let mut i = 0;
    while i < css.len() {
        if css[i] != b':' {
            out.push(css[i]);
            i += 1;
            continue;
        }
        // The property is the word just before the colon.
        let mut j = out.len();
        while j > 0 && out[j - 1].is_ascii_whitespace() {
            j -= 1;
        }
        let mut k = j;
        while k > 0 && (out[k - 1].is_ascii_alphanumeric() || out[k - 1] == b'-') {
            k -= 1;
        }
        let prop = out[k..j].to_vec();
        out.push(b':');
        i += 1;
        let end = css[i..]
            .iter()
            .position(|b| matches!(b, b';' | b'}' | b'{'))
            .map_or(css.len(), |e| i + e);
        // A selector's colon (`a:hover {`) runs into a brace: no value.
        let value = &css[i..end];
        match (cased_prop(&prop), css.get(end)) {
            (true, Some(b';' | b'}') | None) => match cased_value(value) {
                Some(v) => {
                    out.extend_from_slice(&v);
                    changed = true;
                }
                None => out.extend_from_slice(value),
            },
            _ => out.extend_from_slice(value),
        }
        i = end;
    }
    changed.then_some(out)
}

/// The file with the keywords above in the reader's spelling, in the
/// attributes of those properties, in `style` attributes and in `<style>`
/// sheets, and nowhere else — never in text. `None` when none needed it.
fn keywords_cased(data: &[u8]) -> Option<Vec<u8>> {
    let lower = |b: &[u8]| b.to_ascii_lowercase();
    let mut out: Vec<u8> = Vec::with_capacity(data.len());
    let mut changed = false;
    let mut i = 0;
    let find = |from: usize, what: &[u8]| {
        data[from..]
            .windows(what.len())
            .position(|w| w == what)
            .map(|p| from + p)
    };
    while i < data.len() {
        if data[i] != b'<' {
            out.push(data[i]);
            i += 1;
            continue;
        }
        // Comments, character data and declarations go through untouched.
        for (open, close) in [
            (&b"<!--"[..], &b"-->"[..]),
            (&b"<![CDATA["[..], &b"]]>"[..]),
            (&b"<?"[..], &b"?>"[..]),
            (&b"<!"[..], &b">"[..]),
        ] {
            if data[i..].starts_with(open) {
                let end = find(i + open.len(), close).map_or(data.len(), |e| e + close.len());
                out.extend_from_slice(&data[i..end]);
                i = end;
                break;
            }
        }
        if i >= data.len() || data[i] != b'<' {
            continue;
        }
        // A tag: its name, then attributes.
        let mut j = i + 1;
        while j < data.len() && !data[j].is_ascii_whitespace() && data[j] != b'>' && data[j] != b'/'
        {
            j += 1;
        }
        let tag = lower(&data[i + 1..j]);
        out.extend_from_slice(&data[i..j]);
        loop {
            while j < data.len() && data[j].is_ascii_whitespace() {
                out.push(data[j]);
                j += 1;
            }
            if j >= data.len() || data[j] == b'>' || data[j] == b'/' {
                break;
            }
            let name_start = j;
            while j < data.len()
                && !matches!(data[j], b'=' | b'>' | b'/')
                && !data[j].is_ascii_whitespace()
            {
                j += 1;
            }
            let name = data[name_start..j].to_vec();
            out.extend_from_slice(&name);
            while j < data.len() && data[j].is_ascii_whitespace() {
                out.push(data[j]);
                j += 1;
            }
            if j >= data.len() || data[j] != b'=' {
                continue;
            }
            out.push(b'=');
            j += 1;
            while j < data.len() && data[j].is_ascii_whitespace() {
                out.push(data[j]);
                j += 1;
            }
            let Some(&quote) = data.get(j).filter(|q| matches!(q, b'"' | b'\'')) else {
                continue;
            };
            let value_end = data[j + 1..]
                .iter()
                .position(|b| *b == quote)
                .map_or(data.len(), |e| j + 1 + e);
            let value = &data[j + 1..value_end];
            let new = if name.eq_ignore_ascii_case(b"style") {
                cased_declarations(value)
            } else if cased_prop(&name) {
                cased_value(value)
            } else {
                None
            };
            out.push(quote);
            match new {
                Some(v) => {
                    out.extend_from_slice(&v);
                    changed = true;
                }
                None => out.extend_from_slice(value),
            }
            if value_end < data.len() {
                out.push(quote);
            }
            j = (value_end + 1).min(data.len());
        }
        // The rest of the tag, and a sheet's rules after `<style>`.
        let close = data[j..]
            .iter()
            .position(|b| *b == b'>')
            .map_or(data.len(), |e| j + e + 1);
        out.extend_from_slice(&data[j..close]);
        i = close;
        // A sheet follows only a `<style>` that is not closed in itself: after
        // `<style/>`, the file's own text up to its end was read as rules.
        let open_tag = close >= 2 && data[close - 2] != b'/';
        if tag == b"style" && open_tag && i < data.len() {
            // `</style`, then whatever spaces XML allows before its `>`:
            // looked for as `</style>` alone, a sheet closed `</style >`
            // ran to the end of the file.
            let end = (i..data.len())
                .find(|&at| {
                    data[at..].len() >= 7
                        && data[at..at + 7].eq_ignore_ascii_case(b"</style")
                        && data[at + 7..]
                            .iter()
                            .find(|b| !b.is_ascii_whitespace())
                            .is_none_or(|b| *b == b'>')
                })
                .unwrap_or(data.len());
            match cased_declarations(&data[i..end]) {
                Some(sheet) => {
                    out.extend_from_slice(&sheet);
                    changed = true;
                }
                None => out.extend_from_slice(&data[i..end]),
            }
            i = end;
        }
    }
    changed.then_some(out)
}

fn without_drawio_warning(data: &[u8]) -> Option<Vec<u8>> {
    const WARNING: &[u8] = b">Text is not SVG - cannot display</text>";
    let find = |hay: &[u8], needle: &[u8], from: usize| {
        hay.get(from..)?
            .windows(needle.len())
            .position(|w| w == needle)
            .map(|i| i + from)
    };
    let mut out = Vec::with_capacity(data.len());
    let (mut copied, mut from, mut any) = (0, 0, false);
    while let Some(at) = find(data, WARNING, from) {
        let end = at + WARNING.len();
        // The element's start: the last "<text" before the warning.
        let start = data[copied..at]
            .windows(5)
            .rposition(|w| w == b"<text")
            .map(|i| i + copied)
            // Only where its opening tag runs straight into the phrase: a
            // label whose <tspan> came first was taken out whole.
            .filter(|&start| !data[start..at].contains(&b'>'));
        if let Some(start) = start {
            out.extend_from_slice(&data[copied..start]);
            copied = end;
            any = true;
        }
        from = end;
    }
    if !any {
        return None;
    }
    out.extend_from_slice(&data[copied..]);
    Some(out)
}

thread_local! {
    /// The pixels this import's soft masks and patterns have taken.
    static DRAWN_USED: std::cell::Cell<f32> = const { std::cell::Cell::new(0.0) };
    /// Whether any of them was drawn coarser to keep within the budget.
    static COARSER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// How many drawings deep the reader is, inside drawings a file
    /// carries as pictures.
    static CARRIED_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Pictures the file carries that could not be read, this import.
    static REFUSED_PICTURES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Whether texts come in as text layers where they can (`svg_words`),
    /// and how many could not, this import.
    static WORDS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static WORDS_LEFT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Pictures of a kind the engine does not read (WebP, GIF), this import.
    static OTHER_PICTURES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// What reading filters had to leave out, this import.
    static FILTER_NOTES: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    /// Filters passed over whole, this import.
    static FILTERS_LEFT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn picture_of(
    img: &usvg::Image,
    kind: &usvg::ImageKind,
    opacity: f32,
    below: usize,
) -> Option<ImportedImage> {
    // A PNG or JPEG goes through the engine's own reader. A WebP or GIF
    // inside an SVG has none: the engine carries a WebP encoder only, a
    // decoder being 190 KB more of WebAssembly for something rare.
    let decoded = match kind {
        usvg::ImageKind::PNG(data) | usvg::ImageKind::JPEG(data) => match crate::decode(data) {
            Ok(d) => d,
            // Counted, to be said: a damaged picture, or one past what
            // the editor holds, was left out without a word, and a file
            // of nothing else was "nothing to draw".
            Err(_) => {
                REFUSED_PICTURES.with(|n| n.set(n.get() + 1));
                return None;
            }
        },
        // A WebP or GIF: said, as a damaged one is.
        usvg::ImageKind::WEBP(_) | usvg::ImageKind::GIF(_) => {
            OTHER_PICTURES.with(|n| n.set(n.get() + 1));
            return None;
        }
        // A drawing inside the drawing: usvg has read it as a tree of its
        // own, which this walk does not go into.
        _ => {
            OTHER_PICTURES.with(|n| n.set(n.get() + 1));
            return None;
        }
    };
    if decoded.width == 0 || decoded.height == 0 {
        return None;
    }
    // Where the file draws it. usvg has already done all of the work
    // that is about the *file* — the x, y, width and height, the
    // viewport, preserveAspectRatio and whatever transforms it sits
    // under — and left the answer as one absolute transform against the
    // picture's own pixel grid, which it reports as the image's size.
    // So there is nothing to scale here: the transform is the placement,
    // and a stretch asked for with preserveAspectRatio="none" arrives in
    // it as two different scales rather than as a size to divide by.
    let placed = img.abs_transform();
    let name = if img.id().is_empty() {
        "Image".to_string()
    } else {
        img.id().to_string()
    };
    Some(ImportedImage {
        name,
        rgba: decoded.rgba8,
        width: decoded.width,
        height: decoded.height,
        transform: chitrakar_doc::Transform {
            a: placed.sx,
            b: placed.ky,
            c: placed.kx,
            d: placed.sy,
            e: placed.tx,
            f: placed.ty,
        },
        opacity: opacity.min(1.0),
        below,
        within: None,
        blend: chitrakar_doc::BlendMode::Normal,
        effects: Vec::new(),
        clip: None,
    })
}

/// One subpath as anchors with bezier handles, and whether it closes.
#[derive(Clone)]
struct Ring {
    points: Vec<[f32; 2]>,
    handles: Vec<[f32; 4]>,
    closed: bool,
}

impl Ring {
    /// As one of a path's outlines after its first, which are closed: one
    /// left open is closed by a straight side.
    fn another(mut self) -> chitrakar_doc::Ring {
        if !self.closed {
            if let Some(h) = self.handles.first_mut() {
                (h[0], h[1]) = (0.0, 0.0);
            }
            if let Some(h) = self.handles.last_mut() {
                (h[2], h[3]) = (0.0, 0.0);
            }
        }
        chitrakar_doc::Ring::new(self.points, self.handles)
    }

    fn curved(&self) -> bool {
        self.handles
            .iter()
            .any(|h| h.iter().any(|v| v.abs() > 1e-6))
    }

    /// The ring as straight segments, curves sampled: what the extra
    /// rings of a compound path are made of.
    fn flattened(&self) -> Vec<[f32; 2]> {
        if !self.curved() {
            return self.points.clone();
        }
        // As finely as the renderer flattens the same curve, which is the
        // curve that is drawn: what is decided about the outline here —
        // whether it winds round anywhere twice — is decided of that. At
        // eight steps a loop the drawn curve makes was not in this one,
        // and a file filling it by winding came in with a hole there
        // (file 502 of the files written elsewhere, over the next four
        // hundred).
        const STEPS: usize = chitrakar_render::FLATTEN_STEPS;
        let n = self.points.len();
        let segments = if self.closed { n } else { n.saturating_sub(1) };
        let mut out = Vec::with_capacity(segments * STEPS + 1);
        for i in 0..segments {
            let j = (i + 1) % n;
            let (a, b) = (self.points[i], self.points[j]);
            let c1 = [a[0] + self.handles[i][2], a[1] + self.handles[i][3]];
            let c2 = [b[0] + self.handles[j][0], b[1] + self.handles[j][1]];
            let steps = chitrakar_render::curve_steps(a, c1, c2, b);
            for s in 0..steps {
                let t = s as f32 / steps as f32;
                let u = 1.0 - t;
                let (w0, w1, w2, w3) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
                out.push([
                    w0 * a[0] + w1 * c1[0] + w2 * c2[0] + w3 * b[0],
                    w0 * a[1] + w1 * c1[1] + w2 * c2[1] + w3 * b[1],
                ]);
            }
        }
        if !self.closed {
            out.push(self.points[n - 1]);
        }
        out
    }
}

/// The path's subpaths in document space, cubic beziers kept as handles
/// and quadratics raised to cubics.
fn rings_of(path: &usvg::Path) -> Vec<Ring> {
    rings_in(path, path.abs_transform())
}

/// Where a stroked path is kept: in the page's own space, its pen scaled
/// with it, while the file's transform only moves, turns and scales it
/// evenly — and otherwise in the path's own space with that transform
/// on the layer, since a pen that is round in the file's space is an
/// ellipse on the page under a skew or an uneven scale, leaning with the
/// line. Brought into page space the pen stayed round and took one width
/// for both ways, so a stroke under either came in too thick along one
/// axis and too thin along the other. `None` for page space.
fn own_space(path: &usvg::Path, t: usvg::Transform) -> Option<usvg::Transform> {
    path.stroke()?;
    let (x, y) = ((t.sx, t.ky), (t.kx, t.sy));
    let (xx, yy) = (x.0 * x.0 + x.1 * x.1, y.0 * y.0 + y.1 * y.1);
    let square = (x.0 * y.0 + x.1 * y.1).abs() <= 1e-4 * (xx * yy).sqrt();
    let even = (xx - yy).abs() <= 1e-4 * xx.max(yy);
    (!(square && even)).then_some(t)
}

/// The path's subpaths through `t`.
fn rings_in(path: &usvg::Path, t: usvg::Transform) -> Vec<Ring> {
    let map = |p: usvg::tiny_skia_path::Point| -> [f32; 2] {
        let mut q = p;
        t.map_point(&mut q);
        [q.x, q.y]
    };
    let mut rings: Vec<Ring> = Vec::new();
    let mut ring: Option<Ring> = None;
    let finish = |ring: &mut Option<Ring>, rings: &mut Vec<Ring>| {
        if let Some(r) = ring.take() {
            if r.points.len() >= 2 {
                rings.push(r);
            }
        }
    };
    for seg in path.data().segments() {
        match seg {
            PathSegment::MoveTo(p) => {
                finish(&mut ring, &mut rings);
                ring = Some(Ring {
                    points: vec![map(p)],
                    handles: vec![[0.0; 4]],
                    closed: false,
                });
            }
            PathSegment::LineTo(p) => {
                if let Some(r) = &mut ring {
                    r.points.push(map(p));
                    r.handles.push([0.0; 4]);
                }
            }
            PathSegment::QuadTo(c, p) => {
                if let Some(r) = &mut ring {
                    let a = *r.points.last().unwrap();
                    let (c, p) = (map(c), map(p));
                    let c1 = [
                        a[0] + 2.0 / 3.0 * (c[0] - a[0]),
                        a[1] + 2.0 / 3.0 * (c[1] - a[1]),
                    ];
                    let c2 = [
                        p[0] + 2.0 / 3.0 * (c[0] - p[0]),
                        p[1] + 2.0 / 3.0 * (c[1] - p[1]),
                    ];
                    let last = r.handles.last_mut().unwrap();
                    last[2] = c1[0] - a[0];
                    last[3] = c1[1] - a[1];
                    r.points.push(p);
                    r.handles.push([c2[0] - p[0], c2[1] - p[1], 0.0, 0.0]);
                }
            }
            PathSegment::CubicTo(c1, c2, p) => {
                if let Some(r) = &mut ring {
                    let a = *r.points.last().unwrap();
                    let (c1, c2, p) = (map(c1), map(c2), map(p));
                    let last = r.handles.last_mut().unwrap();
                    last[2] = c1[0] - a[0];
                    last[3] = c1[1] - a[1];
                    r.points.push(p);
                    r.handles.push([c2[0] - p[0], c2[1] - p[1], 0.0, 0.0]);
                }
            }
            PathSegment::Close => {
                if let Some(r) = &mut ring {
                    // A closing segment back to the start: drop a last
                    // anchor that already sits there, keeping its handle.
                    if r.points.len() > 2 {
                        let (first, last) = (r.points[0], *r.points.last().unwrap());
                        if (first[0] - last[0]).abs() < 1e-4 && (first[1] - last[1]).abs() < 1e-4 {
                            let h = r.handles.pop().unwrap();
                            r.points.pop();
                            r.handles[0][0] = h[0];
                            r.handles[0][1] = h[1];
                        }
                    }
                    r.closed = true;
                }
                finish(&mut ring, &mut rings);
            }
        }
    }
    finish(&mut ring, &mut rings);
    rings
}

pub(crate) fn color_of(c: usvg::Color, alpha: f32) -> AuthoredColor {
    AuthoredColor::Srgb {
        r: c.red as f32 / 255.0,
        g: c.green as f32 / 255.0,
        b: c.blue as f32 / 255.0,
        // A fade handed back to the group a paint sits in is divided out
        // of the paint, which can take it past opaque (`walk`).
        a: alpha.clamp(0.0, 1.0),
    }
}

fn stops_of(stops: &[usvg::Stop], alpha: f32) -> Vec<GradientStop> {
    stops
        .iter()
        .map(|s| GradientStop {
            offset: s.offset().get(),
            color: color_of(s.color(), s.opacity().get() * alpha),
        })
        .collect()
}

/// Whether a gradient is still said in the box of what it fills. The
/// reader carries each onto its shape's box as it reads the file — except
/// inside a mask or a pattern that two or more things wear, which it no
/// longer dares touch: its ramp was then a pixel long in the page's corner,
/// and layers wearing a faded mask between them vanished. The units are not
/// the reader's to show, but it says them when asked what it holds.
fn left_in_box_units(paint: &usvg::Paint) -> bool {
    let said = match paint {
        usvg::Paint::LinearGradient(g) => format!("{g:?}"),
        usvg::Paint::RadialGradient(g) => format!("{g:?}"),
        _ => return false,
    };
    said.contains("units: ObjectBoundingBox")
}

/// A gradient in the shape's own box, 0..1 on each axis: usvg's is in
/// user space, so its ends go through the path's transform and the
/// gradient's own, then into the box the shape covers.
fn gradient_of(
    paint: &usvg::Paint,
    own: Option<usvg::NonZeroRect>,
    abs: usvg::Transform,
    bbox: [f32; 4],
    alpha: f32,
) -> Option<Gradient> {
    let (bw, bh) = ((bbox[2] - bbox[0]).max(1e-6), (bbox[3] - bbox[1]).max(1e-6));
    // Carried onto the box of what it fills, where the reader left it in
    // box units (`left_in_box_units`).
    let placed = |t: usvg::Transform| match own.filter(|_| left_in_box_units(paint)) {
        Some(own) => t.post_concat(usvg::Transform::from_bbox(own)),
        None => t,
    };
    let norm = |t: usvg::Transform, x: f32, y: f32| -> [f32; 2] {
        let t = placed(t);
        let mut p = usvg::tiny_skia_path::Point::from_xy(x, y);
        t.map_point(&mut p);
        abs.map_point(&mut p);
        [(p.x - bbox[0]) / bw, (p.y - bbox[1]) / bh]
    };
    match paint {
        // The engine's line runs across the shape's box, its bands square
        // to it *in the box* — 0..1 each way, however long each way is.
        // A file's bands are square to the line in the gradient's own
        // space, whatever that is mapped to the page by. Both ends taken
        // into the box straight across, a gradient in user space over a
        // box that is not square came in with every band turned, and one
        // under a skew or in box units likewise. So the ramp is carried
        // over rather than the ends: it is `t = (p − p1)·a` on the page,
        // `a = M⁻ᵀ d / |d|²` for the gradient's vector `d` and the matrix
        // `M` taking its space to the page; in the box, `q` with
        // `p = B q + b0`, it is `(q − q1)·B a`; and the line whose ramp
        // that is runs from `q1` along `B a / |B a|²`.
        usvg::Paint::LinearGradient(g) => {
            let from = norm(g.transform(), g.x1(), g.y1());
            let m = abs.pre_concat(placed(g.transform()));
            let det = m.sx * m.sy - m.kx * m.ky;
            let d = [g.x2() - g.x1(), g.y2() - g.y1()];
            let dd = d[0] * d[0] + d[1] * d[1];
            let to = if det.abs() > 1e-12 && dd > 1e-12 {
                // M⁻ᵀ d, then over |d|².
                let a = [
                    (m.sy * d[0] - m.ky * d[1]) / det / dd,
                    (-m.kx * d[0] + m.sx * d[1]) / det / dd,
                ];
                let ba = [bw * a[0], bh * a[1]];
                let n = ba[0] * ba[0] + ba[1] * ba[1];
                if n > 1e-20 {
                    [from[0] + ba[0] / n, from[1] + ba[1] / n]
                } else {
                    norm(g.transform(), g.x2(), g.y2())
                }
            } else {
                norm(g.transform(), g.x2(), g.y2())
            };
            Some(Gradient::Linear {
                from,
                to,
                stops: stops_of(g.stops(), alpha),
                spread: spread_of(g.spread_method()),
            })
        }
        // A file's rings are circles in the gradient's own space, which
        // reaches the page through the matrix `M`: the ramp is
        // `|M⁻¹ (p − pc)| / r`. In the shape's box `p − pc = B (q − qc)`,
        // so the rings there are `|M⁻¹ B (q − qc)| / r` — exactly the
        // engine's radial with those axes and a radius of one. They used
        // to come in as a circle in the box's own units with the file's
        // radius over the box's half-diagonal: half as wide again as the
        // file's on a square, and an ellipse on anything else.
        usvg::Paint::RadialGradient(g) => {
            let center = norm(g.transform(), g.cx(), g.cy());
            let m = abs.pre_concat(placed(g.transform()));
            let det = m.sx * m.sy - m.kx * m.ky;
            let r = g.r().get();
            if det.abs() < 1e-12 || r <= 0.0 {
                return None;
            }
            // M⁻¹ = [sy −kx; −ky sx] / det, then on the right by B, over r.
            let axes = [
                m.sy / det * bw / r,
                -m.kx / det * bh / r,
                -m.ky / det * bw / r,
                m.sx / det * bh / r,
            ];
            // The focus is a point in the gradient's space like the
            // centre, so it comes into the box the way the centre does,
            // and the axes measure from either alike.
            let focus =
                (g.fx() != g.cx() || g.fy() != g.cy()).then(|| norm(g.transform(), g.fx(), g.fy()));
            Some(Gradient::Radial {
                focus,
                center,
                radius: 1.0,
                stops: stops_of(g.stops(), alpha),
                spread: spread_of(g.spread_method()),
                axes: Some(axes),
            })
        }
        _ => None,
    }
}

/// The box a path's paint is said in where it is said in box units: its
/// own, or the whole text's for the outlines a text is set in, however many
/// ways its words are styled.
fn box_of(path: &usvg::Path) -> Option<usvg::NonZeroRect> {
    TEXT_BOX
        .with(|b| b.get())
        .or_else(|| path.bounding_box().to_non_zero_rect())
}

thread_local! {
    /// The box of the text being brought in, while one is.
    static TEXT_BOX: std::cell::Cell<Option<usvg::NonZeroRect>> =
        const { std::cell::Cell::new(None) };
}

/// What a file's gradient does past its ends, said the engine's way.
fn spread_of(m: usvg::SpreadMethod) -> chitrakar_doc::Spread {
    match m {
        usvg::SpreadMethod::Pad => chitrakar_doc::Spread::Pad,
        usvg::SpreadMethod::Reflect => chitrakar_doc::Spread::Reflect,
        usvg::SpreadMethod::Repeat => chitrakar_doc::Spread::Repeat,
    }
}

/// A solid colour for a paint: the colour itself, or a gradient's first
/// stop where only a colour will do.
fn solid_of(paint: &usvg::Paint, alpha: f32) -> Option<AuthoredColor> {
    match paint {
        usvg::Paint::Color(c) => Some(color_of(*c, alpha)),
        usvg::Paint::LinearGradient(g) => g.stops().first().map(|s| color_of(s.color(), alpha)),
        usvg::Paint::RadialGradient(g) => g.stops().first().map(|s| color_of(s.color(), alpha)),
        usvg::Paint::Pattern(_) => None,
    }
}

/// A path SVG fills by winding, said in the only rule this engine has.
///
/// Subpaths here are filled even-odd: a point inside two of them is
/// outside the shape. SVG's default is *nonzero* — inside two is still
/// inside — and the two only part company where subpaths overlap. For a
/// letter with a counter, or any outline drawn with its holes wound the
/// other way, they agree and there is nothing to do; where they disagree
/// the file draws solid and this drew a hole, which is a shape coming in
/// wrong rather than a shade being off.
///
/// It used to convert only one case — rings all wound the same way,
/// overlapping, as their union — and leave the rest alone. Asked of
/// files nobody wrote, the commonest case it left was the simplest: one
/// outline crossing itself, a star or a looping polyline, which came in
/// with a hole wherever it wound round twice. Now the outline is cut
/// where it crosses itself and kept where it is the edge of what the
/// nonzero rule fills (`boolean::nonzero_as_even_odd`), which is every
/// case; a path whose rules already agree is left with its curves.
/// `pixels` is how many page pixels a unit of the rings is, for the grid
/// a fill that cannot be traced exactly is traced off.
fn as_even_odd(path: &usvg::Path, rings: Vec<Ring>, pixels: f32) -> Vec<Ring> {
    let nonzero = path
        .fill()
        .is_some_and(|f| f.rule() == usvg::FillRule::NonZero);
    if !nonzero {
        return rings;
    }
    let flat: Vec<Vec<[f32; 2]>> = rings.iter().map(Ring::flattened).collect();
    // Where that could not be traced — outlines that only touch, as a
    // tapered stroke's bands and discs do — rings all wound one way are
    // still exactly their union, which the shape booleans can say by
    // nudging what only touches apart. Asked of each cluster of rings
    // that reach each other, so one far off wound the other way does not
    // spoil it for the rest.
    //
    // And where neither can — rings that lie along one another, one of
    // them wound against the rest, as a box with a slot beside another
    // box sharing its edge, or the letters of a tightly tracked word made
    // outlines — what the rule fills is traced off a fine grid, as Text
    // to shapes does: left as it stood, the even-odd rule cut a hole
    // where the two overlapped.
    let edge = chitrakar_render::boolean::nonzero_as_even_odd_or(&flat, &|c| {
        union_if_wound_alike(c).or_else(|| chitrakar_render::nonzero_on_grid_at(c, pixels))
    });
    match edge {
        Some(edge) => edge
            .into_iter()
            .map(|points| Ring {
                handles: vec![[0.0; 4]; points.len()],
                points,
                closed: true,
            })
            .collect(),
        // The rules agree — or the edge could not be traced, where the
        // shape as it stands is the honest answer rather than a guess.
        None => rings,
    }
}

/// Rings all wound the same way, overlapping, as their union — which is
/// what the nonzero rule fills for them. `None` for anything else.
fn union_if_wound_alike(flat: &[Vec<[f32; 2]>]) -> Option<Vec<Vec<[f32; 2]>>> {
    if flat.len() < 2 {
        return None;
    }
    let area = |r: &[[f32; 2]]| -> f32 {
        let mut a = 0.0;
        for i in 0..r.len() {
            let (p, q) = (r[i], r[(i + 1) % r.len()]);
            a += p[0] * q[1] - q[0] * p[1];
        }
        a / 2.0
    };
    let signs: Vec<f32> = flat.iter().map(|r| area(r).signum()).collect();
    if signs.windows(2).any(|w| w[0] != w[1]) {
        return None;
    }
    // Rings that do not reach each other already mean the same under
    // either rule, and a union would only flatten their curves.
    let box_of = |r: &[[f32; 2]]| {
        r.iter()
            .fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |b, p| {
                [
                    b[0].min(p[0]),
                    b[1].min(p[1]),
                    b[2].max(p[0]),
                    b[3].max(p[1]),
                ]
            })
    };
    let boxes: Vec<[f32; 4]> = flat.iter().map(|r| box_of(r)).collect();
    let touching = (0..boxes.len()).any(|i| {
        (i + 1..boxes.len()).any(|j| {
            let (a, b) = (boxes[i], boxes[j]);
            a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
        })
    });
    if !touching {
        return None;
    }
    let mut acc: Vec<Vec<[f32; 2]>> = vec![flat[0].clone()];
    for next in &flat[1..] {
        acc = chitrakar_render::boolean::combine_or_nudge(
            &acc,
            std::slice::from_ref(next),
            chitrakar_render::boolean::BoolOp::Union,
        )?;
    }
    Some(acc)
}

/// A path's layers: one, or two where its fill and its stroke need
/// different outlines.
///
/// They do when the fill had to be said for the even-odd rule
/// (`as_even_odd`): the fill's outline is then the edge of the region the
/// file fills, and a stroke laid along *that* goes round the region's
/// edge rather than along the line the file drew — an open path closed
/// up, a crossing turned into a corner. So the fill goes on the region,
/// and the stroke on the file's own path above it, which is the order SVG
/// paints the two in.
fn shapes_of(path: &usvg::Path, abs: usvg::Transform, opacity: f32) -> Painted {
    let space = own_space(path, abs);
    let mut out = shapes_in(
        path,
        space.map_or(abs, |_| usvg::Transform::default()),
        opacity,
    );
    if let Some(t) = space {
        let placed = chitrakar_doc::Transform {
            a: t.sx,
            b: t.ky,
            c: t.kx,
            d: t.sy,
            e: t.tx,
            f: t.ty,
        };
        for node in &mut out.nodes {
            node.transform = placed;
        }
    }
    out
}

/// The layers a path comes in as, its rings through `t` — the page's
/// transform, or none when the layer is to carry it (`own_space`).
fn shapes_in(path: &usvg::Path, t: usvg::Transform, opacity: f32) -> Painted {
    let (mut nodes, pieces) = shapes_painted(path, t, opacity);
    let Some(first) = pieces else {
        painted_stroke(path, t, opacity, &mut nodes);
        return Painted {
            nodes,
            pieces: None,
        };
    };
    // The pieces of one stroke are seen through one fade, the group's,
    // and each is drawn whole: each carrying the stroke's own see-through,
    // a plus's crossing was laid twice and came in darker than its arms.
    let fade = path.stroke().map_or(1.0, |s| s.opacity().get() * opacity);
    for line in &mut nodes[first..] {
        if let NodeKind::Vector {
            stroke: Some(pen), ..
        } = &mut line.kind
        {
            pen.color = pen.color.with_alpha(1.0);
        }
    }
    // A gradient stroke is laid on every piece, each piece seeing its
    // own stretch of the one gradient (a layer's gradient is laid across
    // its own box, so each is given the file's gradient as it falls on
    // that box): on the last piece alone, the others came in flat in its
    // first colour.
    if let Some(s) = path.stroke() {
        if matches!(
            s.paint(),
            usvg::Paint::LinearGradient(_) | usvg::Paint::RadialGradient(_)
        ) {
            for line in &mut nodes[first..] {
                let Some(mut band) = band_of(line) else {
                    continue;
                };
                if let NodeKind::Vector {
                    shape,
                    fill,
                    gradient,
                    ..
                } = &mut band.kind
                {
                    let (x0, y0, x1, y1) = chitrakar_render::gradient_box(shape);
                    *gradient = gradient_of(s.paint(), box_of(path), t, [x0, y0, x1, y1], 1.0);
                    *fill = solid_of(s.paint(), 1.0);
                }
                *line = band;
            }
        }
    }
    Painted {
        nodes,
        pieces: Some((first, fade)),
    }
}

/// What a path comes in as: its layers, and where they are the pieces of
/// one stroke (an icon's two chevrons, a plus), the first of them and the
/// fade the group they go into is seen through.
struct Painted {
    nodes: Vec<Node>,
    pieces: Option<(usize, f32)>,
}

/// A line's stroke as the shape it covers, named after it, where it
/// covers anything: the line itself is not kept.
fn band_of(line: &Node) -> Option<Node> {
    let NodeKind::Vector {
        shape,
        stroke: Some(pen),
        ..
    } = &line.kind
    else {
        return None;
    };
    let mut rings = chitrakar_render::stroke_outline(shape, pen)?;
    rings.retain(|r| r.len() >= 3);
    if rings.is_empty() {
        return None;
    }
    let main = rings.remove(0);
    let outline = VectorShape::Path {
        handles: vec![[0.0; 4]; main.len()],
        points: main,
        closed: true,
        smooth: false,
        subpaths: rings.into_iter().map(Into::into).collect(),
    };
    let mut band = Node::vector(&format!("{} stroke", line.name), outline);
    band.transform = line.transform;
    band.mask = line.mask.clone();
    if let NodeKind::Vector { fill, stroke, .. } = &mut band.kind {
        *fill = None;
        *stroke = None;
    }
    Some(band)
}

/// A stroke painted with a gradient is a thing this engine's strokes
/// cannot be — a stroke is one colour — so it comes in as what it covers:
/// the stroke's outline, a shape of its own above the path, filled with
/// the gradient. It came in as the gradient's first colour, flat.
fn painted_stroke(path: &usvg::Path, t: usvg::Transform, opacity: f32, out: &mut Vec<Node>) {
    let Some(s) = path.stroke() else { return };
    if !matches!(
        s.paint(),
        usvg::Paint::LinearGradient(_) | usvg::Paint::RadialGradient(_)
    ) {
        return;
    }
    let Some(at) = out.iter().rposition(|n| {
        matches!(
            &n.kind,
            NodeKind::Vector {
                stroke: Some(_),
                ..
            }
        )
    }) else {
        return;
    };
    let Some(mut band) = band_of(&out[at]) else {
        return;
    };
    if let NodeKind::Vector { stroke, .. } = &mut out[at].kind {
        *stroke = None;
    }
    let alpha = s.opacity().get() * opacity;
    if let NodeKind::Vector {
        shape,
        fill,
        gradient,
        ..
    } = &mut band.kind
    {
        let (x0, y0, x1, y1) = chitrakar_render::gradient_box(shape);
        *gradient = gradient_of(s.paint(), box_of(path), t, [x0, y0, x1, y1], alpha);
        *fill = solid_of(s.paint(), alpha);
    }
    out.insert(at + 1, band);
}

fn shapes_painted(
    path: &usvg::Path,
    t: usvg::Transform,
    opacity: f32,
) -> (Vec<Node>, Option<usize>) {
    let rings = rings_in(path, t);
    if rings.is_empty() {
        return (Vec::new(), None);
    }
    // A unit of the rings on the page: one where they are in the page's
    // space, more or fewer where the layer keeps the file's own units.
    let size = |m: usvg::Transform| {
        let (sx, sy) = m.get_scale();
        (sx.abs() + sy.abs()) / 2.0
    };
    let pixels = size(path.abs_transform()) / size(t).max(1e-9);
    let edge = as_even_odd(path, rings.clone(), pixels);
    // A stroked path of several pieces, some of them open (an icon's two
    // chevrons, a plus of two strokes): a path here closes every piece
    // after its first, so each one is a line of its own, with its own
    // ends — kept as one, a chevron came in a triangle and a plus's
    // second stroke lost its round caps. What it fills is filled as one.
    if path.stroke().is_some() && rings.len() > 1 && rings.iter().any(|r| !r.closed) {
        let mut out = Vec::new();
        if path.fill().is_some() {
            if let Some(mut fill) = shape_of(path, edge, t, opacity) {
                if let NodeKind::Vector { stroke, .. } = &mut fill.kind {
                    *stroke = None;
                }
                out.push(fill);
            }
        }
        let first = out.len();
        for ring in rings {
            if let Some(mut line) = shape_of(path, vec![ring], t, opacity) {
                if let NodeKind::Vector { fill, gradient, .. } = &mut line.kind {
                    *fill = None;
                    *gradient = None;
                }
                out.push(line);
            }
        }
        let pieces = (out.len() > first).then_some(first);
        return (out, pieces);
    }
    let corrected =
        edge.len() != rings.len() || edge.iter().zip(&rings).any(|(a, b)| a.points != b.points);
    if !corrected || path.stroke().is_none() || path.fill().is_none() {
        return (shape_of(path, edge, t, opacity).into_iter().collect(), None);
    }
    let mut out = Vec::new();
    if let Some(mut fill) = shape_of(path, edge, t, opacity) {
        if let NodeKind::Vector { stroke, .. } = &mut fill.kind {
            *stroke = None;
        }
        out.push(fill);
    }
    if let Some(mut line) = shape_of(path, rings, t, opacity) {
        if let NodeKind::Vector { fill, gradient, .. } = &mut line.kind {
            *fill = None;
            *gradient = None;
        }
        out.push(line);
    }
    (out, None)
}

/// The outline a path's stroke covers, in the page's space.
fn stroke_rings(
    path: &usvg::Path,
    s: &usvg::Stroke,
    abs: usvg::Transform,
) -> Option<Vec<Vec<[f32; 2]>>> {
    // Drawn as large as it is seen and then squashed as it is, pen and all:
    // by a pen of the mean width, a line under an uneven scale or a slant
    // was as wide one way as the other.
    let (sx, sy) = abs.get_scale();
    let k = sx.abs().max(sy.abs());
    if !(k > 0.0 && k.is_finite()) {
        return None;
    }
    let (straight, uneven) = (
        usvg::Transform::from_scale(k, k),
        abs.pre_scale(1.0 / k, 1.0 / k),
    );
    let rings = rings_in(path, straight);
    let black = AuthoredColor::Srgb {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 1.0,
    };
    let pen = pen_of(s, black, k)?;
    // Each line of it on its own: a path's others are read as closed, and
    // an icon's eyes and open smile had the smile filled in.
    let lines: Option<Vec<_>> = rings
        .into_iter()
        .map(|line| {
            let shape = VectorShape::Path {
                points: line.points,
                closed: line.closed,
                smooth: false,
                handles: line.handles,
                subpaths: Vec::new(),
            };
            chitrakar_render::stroke_outline(&shape, &pen)
        })
        .collect();
    let lines = lines.filter(|l| !l.is_empty())?;
    Some(placed(joined(lines), uneven))
}

/// A file's stroke as the engine's: its pen, dashes, ends and corners,
/// in the colour given, the width and dashes scaled by `scale`.
fn pen_of(s: &usvg::Stroke, color: AuthoredColor, scale: f32) -> Option<Stroke> {
    Some(Stroke {
        color,
        width: s.width().get() * scale,
        widths: Vec::new(),
        // A broken line came in solid, which is a plain loss: the
        // engine has had dashes of its own all along and the
        // importer was writing an empty pattern over the file's.
        // They mean the same thing — lengths along the outline,
        // on and off in turn and repeating — and they are in the
        // same units as the width, so they take the same scale.
        //
        // An odd-length pattern needs no special handling: SVG
        // repeats it to make the runs alternate, and a pattern
        // walked round and round does that by itself.
        dash: s
            .dasharray()
            .map(|d| d.iter().map(|v| v * scale).collect())
            .unwrap_or_default(),
        // Where the pattern starts along the line, in the same
        // units. It used to have no field to land in and came in
        // as nought, so every dashed line whose file shifted its
        // pattern came in with its dashes where the gaps were.
        dash_offset: s.dashoffset() * scale,
        // What the file says, not what this engine happens to
        // default to: SVG's own default is a flat end and a
        // mitred corner, and a line imported round when it was
        // drawn flat is a line that came in wrong.
        cap: match s.linecap() {
            usvg::LineCap::Butt => chitrakar_doc::StrokeCap::Butt,
            usvg::LineCap::Round => chitrakar_doc::StrokeCap::Round,
            usvg::LineCap::Square => chitrakar_doc::StrokeCap::Square,
        },
        join: match s.linejoin() {
            usvg::LineJoin::Round => chitrakar_doc::StrokeJoin::Round,
            usvg::LineJoin::Bevel => chitrakar_doc::StrokeJoin::Bevel,
            // A miter that clips is a miter as far as this
            // engine is concerned; it has one limit, not two.
            usvg::LineJoin::Miter | usvg::LineJoin::MiterClip => chitrakar_doc::StrokeJoin::Miter,
        },
        // A file's own markers are shapes of its choosing, drawn
        // from a definition this engine has no room for; they
        // come in as the paths they are, alongside the line.
        start_marker: Default::default(),
        end_marker: Default::default(),
        // A file says how far a point may reach, and Illustrator's say ten:
        // cut at this engine's own four, a star lost its points.
        miter: Some(s.miterlimit().get()).filter(|m| (m - chitrakar_doc::MITER_LIMIT).abs() > 1e-3),
        gradient: None,
        // SVG has no notion of which side of the outline a
        // stroke lies on: it always straddles it. So a file
        // says "centred" by saying nothing.
        align: Some(chitrakar_doc::StrokeAlign::Centre),
    })
}

fn shape_of(
    path: &usvg::Path,
    mut rings: Vec<Ring>,
    t: usvg::Transform,
    opacity: f32,
) -> Option<Node> {
    if rings.is_empty() {
        return None;
    }
    // The first outline is the main one, which is how they are usually
    // drawn; the rest cut holes or add islands, each in its own curves.
    let main = rings.remove(0);
    let subpaths = rings.into_iter().map(Ring::another).collect();
    let name = if path.id().is_empty() {
        "Path"
    } else {
        path.id()
    };
    let shape = VectorShape::Path {
        points: main.points,
        closed: main.closed,
        smooth: false,
        handles: main.handles,
        subpaths,
    };
    // The box a gradient is laid across is the one the engine will lay it
    // across (`gradient_box`): the curve's own extent. Measured from the
    // anchors alone, a curve bulging past them gave the gradient a
    // smaller box here than it was painted over, and its ramp came in
    // shifted along it.
    let (x0, y0, x1, y1) = chitrakar_render::gradient_box(&shape);
    let bbox = [x0, y0, x1, y1];
    let mut node = Node::vector(name, shape);
    if let NodeKind::Vector {
        fill,
        stroke,
        gradient,
        ..
    } = &mut node.kind
    {
        *fill = None;
        if let Some(f) = path.fill() {
            let alpha = f.opacity().get() * opacity;
            *gradient = gradient_of(f.paint(), box_of(path), t, bbox, alpha);
            *fill = solid_of(f.paint(), alpha);
        }
        *stroke = path.stroke().and_then(|s| {
            // In the page's space under an even scale, the pen scales
            // with it; in the path's own, `t` is the identity and the pen
            // is the file's as written.
            let (sx, sy) = t.get_scale();
            let scale = (sx.abs() + sy.abs()) / 2.0;
            pen_of(s, solid_of(s.paint(), s.opacity().get() * opacity)?, scale)
        });
    }
    Some(node)
}

#[cfg(test)]
mod tests {

    /// Keywords in another case are read in the reader's spelling, where
    /// they are values of the properties that take them, and nowhere
    /// else: lower-case `currentcolor`, as browsers save it, came in black.
    /// A file's own say in how far a sharp corner reaches is kept, and goes
    /// back out as it came in.
    #[test]
    fn a_file_s_miter_limit_is_kept() {
        for (limit, kept) in [("10", Some(10.0)), ("4", None), ("1", Some(1.0))] {
            let svg = format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><path d="M20 80 L30 20 L40 80" fill="none" stroke="#000" stroke-width="6" stroke-miterlimit="{limit}"/></svg>"##
            );
            let shapes = import_svg(svg.as_bytes()).unwrap().shapes;
            let chitrakar_doc::NodeKind::Vector { stroke, .. } = &shapes[0].kind else {
                panic!("a line");
            };
            let miter = stroke.as_ref().expect("a line").miter;
            assert_eq!(miter, kept, "a limit of {limit}");
        }
    }

    /// A shape sized and placed by the file's stylesheet, as SVG 2 has it, is
    /// there; by the rule that counts, and over its own attributes.
    #[test]
    fn shapes_sized_in_a_stylesheet_come_in() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="400" height="300"><style>
            circle{r:20px} #big{r:40px} .r{x:20px;y:30px;width:100px;height:80px;rx:12px}
            .p{d:path("M250 20L350 20L300 100Z")}</style>
            <circle id="big" cx="200" cy="80" r="5"/><circle cx="50" cy="200"/>
            <rect class="r" x="0"/><path class="p"/>
            <rect style="width:30px;height:10px" x="300" y="200"/></svg>"##;
        let shapes = import_svg(svg.as_bytes()).unwrap().shapes;
        assert_eq!(shapes.len(), 5, "every shape");
        let data = shapes_as_styled(svg.as_bytes()).unwrap();
        let text = std::str::from_utf8(&data).unwrap();
        assert!(text.contains(r#"cy="80" r="40px""#), "{text}");
        assert!(text.contains(r#"<circle r="20px" cx="50""#), "{text}");
        assert!(
            text.contains(r#"x="20px""#) && !text.contains(r#"x="0""#),
            "{text}"
        );
        assert!(
            shapes_as_styled(b"<svg><style>.a{fill:red}</style><rect class='a'/></svg>").is_none()
        );
        // Nor by a sheet that is not for the screen, or a size below nothing,
        // and beside another program's attribute of the same name.
        for (attributes, sheet, width) in [
            ("", ".a{width:90px}", 90.0),
            (" media='screen, print'", ".a{width:90px}", 90.0),
            (" type='text/css' media='all'", ".a{width:90px}", 90.0),
            (" media='print'", ".a{width:90px;fill:none}", 50.0),
            (" media='only print and (color)'", ".a{width:0}", 50.0),
            (" type='text/less'", ".a{width:90px}", 50.0),
            (" media='not screen'", ".a{width:90px}", 50.0),
            (" media='not print'", ".a{width:90px}", 90.0),
            ("", ".a{width:1.2.3px}", 50.0),
            ("", ".a{width:90.px}", 50.0),
            ("", ".a{width:9e1PX}", 90.0),
            ("", ".a{width:+90.0px}", 90.0),
            ("", ".a{width:-1px}", 50.0),
        ] {
            let svg = format!("<svg xmlns='http://www.w3.org/2000/svg' xmlns:q='http://q' width='200' height='150'><style{attributes}>{sheet}</style><rect q:width='3' class='a' x='10' y='10' width='50' height='40'/></svg>");
            let got = import_svg(svg.as_bytes()).unwrap().shapes;
            assert_eq!(got.len(), 1, "{svg}");
            let NodeKind::Vector { shape, .. } = &got[0].kind else {
                panic!("{svg}");
            };
            let wide = match shape {
                VectorShape::Rect { width, .. } => *width,
                VectorShape::Path { points, .. } => {
                    let across = points.iter().map(|p| p[0]);
                    across.clone().fold(f32::MIN, f32::max) - across.fold(f32::MAX, f32::min)
                }
                _ => panic!("{svg}"),
            };
            assert!((wide - width).abs() < 0.01, "{wide}: {svg}");
        }
    }

    #[test]
    fn keywords_in_any_case_are_read() {
        let read =
            |svg: &str| keywords_cased(svg.as_bytes()).map(|v| String::from_utf8(v).unwrap());
        assert_eq!(
            read(r#"<rect style="fill: currentcolor; stroke: CURRENTCOLOR !important"/>"#)
                .as_deref(),
            Some(r#"<rect style="fill: currentColor; stroke: currentColor !important"/>"#)
        );
        assert_eq!(
            read(r#"<path fill="NONE" stroke-linecap='ROUND' fill-rule="EvenOdd" visibility="HIDDEN"/>"#).as_deref(),
            Some(r#"<path fill="none" stroke-linecap='round' fill-rule="evenodd" visibility="hidden"/>"#)
        );
        assert_eq!(
            read("<style>rect:hover{x:1} .a { display : None; stroke-linejoin:Round }</style><text>NONE</text>").as_deref(),
            Some("<style>rect:hover{x:1} .a { display : none; stroke-linejoin:round }</style><text>NONE</text>")
        );
        for kept in [
            r#"<rect fill="none"/>"#,
            "<text>Round and NONE</text>",
            "<style/><text>Stroke: Round;</text>",
            "<style>.a{x:1}</style >\n<text>Visibility: Hidden</text>",
            r#"<rect class="NONE" id="Round"/>"#,
            "<!-- fill=\"NONE\" -->",
            r#"<rect fill="url(#g) NONE"/>"#,
        ] {
            assert_eq!(read(kept), None, "{kept}");
        }
    }

    #[test]
    fn rebeccapurple_is_read_only_where_it_is_a_colour() {
        let read = |svg: &str| {
            String::from_utf8(replace_ignoring_case(
                svg.as_bytes(),
                b"rebeccapurple",
                b"#663399",
            ))
            .unwrap()
        };
        assert_eq!(
            read(r#"<rect fill="RebeccaPurple"/>"#),
            r##"<rect fill="#663399"/>"##
        );
        // The colour a paint falls back on after a url, in an attribute
        // and in a style.
        assert_eq!(
            read(r#"<rect fill="url(#g) rebeccapurple"/>"#),
            r##"<rect fill="url(#g) #663399"/>"##
        );
        assert_eq!(
            read(r#"<rect style="stroke: url(#g) RebeccaPurple"/>"#),
            r##"<rect style="stroke: url(#g) #663399"/>"##
        );
        assert_eq!(
            read("<rect style='stroke: rebeccapurple;stop-color:rebeccapurple'/>"),
            "<rect style='stroke: #663399;stop-color:#663399'/>"
        );
        for kept in [
            r#"<style>.rebeccapurple{fill:#0f0}</style><rect class="rebeccapurple"/>"#,
            "<style>#rebeccapurple{fill:red}</style>",
            "<text>rebeccapurple</text>",
            r#"<rect fill="rebeccapurplish"/>"#,
        ] {
            assert_eq!(read(kept), kept);
        }
    }

    use super::*;

    /// Letters set apart are not joined: "ffi" is three of them, each its gap
    /// from the next, as a browser sets it.
    #[test]
    fn letters_set_apart_are_not_joined() {
        let right = |spacing: &str, word: &str| {
            let svg = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="600" height="90"><text x="20" y="60" font-size="40" {spacing}>{word}</text></svg>"#
            );
            let doc = brought_in(&svg, 600, 90);
            let px = chitrakar_render::render(&doc).unwrap();
            (0..600)
                .rev()
                .find(|&x| (0..90).any(|y| px.get(x, y).a > 0.5))
                .unwrap() as f32
        };
        for (word, gaps) in [("office fit", 9.0), ("ocean set", 8.0)] {
            let plain = right("", word);
            for spacing in [r#"letter-spacing="10""#, r#"style="letter-spacing:10px""#] {
                let apart = right(spacing, word);
                assert!(
                    (apart - plain - gaps * 10.0).abs() < 3.0,
                    "{word}, {spacing}: {plain} to {apart}"
                );
                // As one layer still, as it is with none.
                let of = |spacing: &str| {
                    let svg = format!(
                        r#"<svg xmlns="http://www.w3.org/2000/svg" width="600" height="90"><text x="20" y="60" font-size="40" {spacing}>{word}</text></svg>"#
                    );
                    import_svg(svg.as_bytes()).unwrap().shapes.len()
                };
                assert_eq!(of(spacing), of(""), "{word}, {spacing}");
            }
        }
    }

    /// A drawing whose CSS says more than the reader knows is drawn as a
    /// browser draws it, and what cannot be is said.
    #[test]
    fn css_is_read_as_a_browser_reads_it() {
        let fills = |inside: &str| -> (Vec<[u8; 3]>, String) {
            let svg = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="90" height="90">{inside}</svg>"#
            );
            let got = import_svg(svg.as_bytes()).unwrap();
            let fills = got
                .shapes
                .iter()
                .filter_map(|n| match &n.kind {
                    NodeKind::Vector {
                        fill: Some(AuthoredColor::Srgb { r, g, b, .. }),
                        ..
                    } => Some([*r, *g, *b].map(|v| (v * 255.0).round() as u8)),
                    _ => None,
                })
                .collect();
            (fills, got.notes.join("; "))
        };
        let shape = r#"width="40" height="40""#;
        for (inside, want) in [
            (
                format!(
                    r#"<rect {shape} style="filter:drop-shadow(0 4px 6px rgba(0,0,0,.4));fill:#33aaff"/>"#
                ),
                [0x33, 0xaa, 0xff],
            ),
            (
                format!(
                    r##"<rect {shape} fill="#dae8fc" style="fill: light-dark(rgb(218, 232, 252), rgb(29, 41, 59));"/>"##
                ),
                [218, 232, 252],
            ),
            (
                format!(
                    r##"<rect {shape} fill="#D14124" style="fill:#D14124;fill:color(rec2020 0.7 0.3 0.2);"/>"##
                ),
                [0xd1, 0x41, 0x24],
            ),
            (
                format!(
                    r#"<style><!-- brand --> .a{{fill:#ffcc33}} <!-- more --> .b{{fill:red}}</style><rect class="a" {shape}/>"#
                ),
                [0xff, 0xcc, 0x33],
            ),
            (
                format!(
                    r#"<style>:root{{--c:#123456}}.a{{fill:var(--c)}}</style><rect class="a" {shape}/>"#
                ),
                [0x12, 0x34, 0x56],
            ),
            (
                format!(r#"<g style="--c:lime"><rect {shape} fill="var(--c, red)"/></g>"#),
                [0, 255, 0],
            ),
            (
                format!(r#"<g fill="red"><rect {shape} fill="bogus"/></g>"#),
                [255, 0, 0],
            ),
            (
                format!(r#"<rect {shape} fill="hsl(120deg 100% 50% / 100%)"/>"#),
                [0, 255, 0],
            ),
        ] {
            let (got, _) = fills(&inside);
            assert_eq!(got, [want], "{inside}");
        }
        // A variable an element says itself, asked for by a sheet.
        let own = r##"<style>.bar{fill:var(--c, blue)}</style><rect class="bar" width="40" height="40" style="--c:#0a0"/><g style="--c:red"><rect class="bar" width="40" height="40"/></g><rect class="bar" width="40" height="40"/>"##;
        assert_eq!(fills(own).0, [[0, 170, 0], [255, 0, 0], [0, 0, 255]]);
        // Or said by its class, over what the page says.
        let class = r##"<style>:root{--c:red} .go{--c:#0a0} .bar{fill:var(--c)}</style><rect class="bar go" width="40" height="40"/><g class="go"><rect class="bar" width="40" height="40"/></g><rect class="bar" width="40" height="40"/>"##;
        assert_eq!(fills(class).0, [[0, 170, 0], [0, 170, 0], [255, 0, 0]]);
        // One said of some elements alone is nothing on the rest; and what a
        // variable says may be in quotes.
        let some = r##"<style>.x{--c:red} .a{fill:var(--c,lime)}</style><rect class="a" width="40" height="40"/><g class="x"><rect class="a" width="40" height="40"/></g>"##;
        assert_eq!(fills(some).0, [[0, 255, 0], [255, 0, 0]]);
        // And a sheet for another screen is none.
        let two = r##"<style>rect{fill:lime}</style><style media="(prefers-color-scheme: dark)">rect{fill:red}</style><rect width="40" height="40"/>"##;
        assert_eq!(fills(two).0, [[0, 255, 0]]);
        // One that asks what is so of this, or what is not known here, is read.
        for media in [
            "(orientation:portrait) or (min-width:1cm)",
            "(never-heard-of:it)",
        ] {
            let body = format!(
                r#"<style media="{media}">rect{{fill:lime}}</style><rect width="40" height="40"/>"#
            );
            assert_eq!(fills(&body).0, [[0, 255, 0]], "{media}");
        }
        // A part of what another says all at once is weighed against it.
        let whole = r##"<style>.k{--m:url(#m)} .a{marker-end:var(--m);fill:none;stroke:red} path.a{marker:none}</style><marker id="m" markerWidth="4" markerHeight="4"><rect width="4" height="4" fill="blue"/></marker><g class="k"><path class="a" d="M0 0L20 20"/></g>"##;
        assert_eq!(fills(whole).0.len(), 0);
        let quoted = r##"<style>:root{--p:red} .g{--p:url("#none") blue} rect{fill:var(--p)}</style><rect class="g" style="stroke:none" width="40" height="40"/>"##;
        assert_eq!(fills(quoted).0, [[0, 0, 255]]);
        // Said by any selector, in a block that is so, of the drawing that
        // places a part of it, or for good; and a sheet of things a quick
        // reading trips over.
        let r = r#"<rect class="a" width="40" height="40"/>"#;
        let icon = format!(
            r##"<symbol id="s" viewBox="0 0 40 40">{r}</symbol><use class="ok" href="#s" width="40" height="40"/>"##
        );
        for (css, body) in [
            (":root:not(.dark){--c:lime} .a{fill:var(--c)}", r),
            (":is(svg,html){--c:lime} .a{fill:var(--c)}", r),
            (":where(:root){--c:lime} .a{fill:var(--c)}", r),
            ("svg|svg{--c:lime} .a{fill:var(--c)}", r),
            ("rect:nth-child(2n){--c:lime} .a{fill:var(--c)}", r),
            ("rect:last-of-type{--c:lime} .a{fill:var(--c)}", r),
            (".ok{--c:lime} .a{fill:var(--c)}", icon.as_str()),
            ("@media all{.a{--c:lime}} .a{fill:var(--c,red)}", r),
            ("@media print{.a{--c:red}} .a{fill:var(--c,lime)}", r),
            (
                ".a{--c:lime} @layer x{rect.a{--c:red}} .a{fill:var(--c)}",
                r,
            ),
            ("rect.a{--c:lime} .a{--c:red} .a{fill:var(--c)}", r),
            (".a{--c:lime ! important} #x,.a{--c:red;fill:var(--c)}", r),
            (":root{--f:\"}\";--c:lime} .a{fill:var(--c)}", r),
            (":root{--c:{a:b};--d:lime} .a{fill:var(--d)}", r),
            (":root{--c:var(--g,lime)} .a{--g:red;fill:var(--c)}", r),
            (".k{--c:red} .a{--c:var(--c);fill:var(--c,lime)}", r),
            (".a{--c:var(--c,red);fill:var(--c,lime)}", r),
            (
                ".a{--c:lime;fill:color-mix(in lch,red,var(--c))} .a{fill:var(--c)}",
                r,
            ),
            ("svg{.a{--c:lime}} .a{fill:var(--c,red)}", r),
            (
                "@media (min-height:20px) and (max-width:10cm){.a{--c:lime}} .a{fill:var(--c,red)}",
                r,
            ),
        ] {
            let body = format!("<style>{css}</style>{body}");
            assert_eq!(fills(&body).0, [[0, 255, 0]], "{css}");
        }
        let (_, notes) = fills(&format!(
            r#"<rect {shape} fill="color-mix(in srgb, red, blue)"/>"#
        ));
        assert!(notes.contains("mixed from others"), "{notes}");
        let (_, quiet) = fills(&format!(
            r#"<rect {shape} fill="oklch(0.7 0.1 30)"/><title>color(s)</title>"#
        ));
        assert!(!quiet.contains("mixed from others"), "{quiet}");
    }

    #[test]
    fn a_faces_family_is_read_through_its_entities() {
        for css in [
            r#"@font-face{font-family:&quot;Caladea-BoldItalic&quot;;src:url(data:font/ttf;base64,AAAA)}"#,
            r#"@font-face{font-family:"Caladea-BoldItalic";src:url(data:font/ttf;base64,AAAA)}"#,
            r#"@font-face{font-family:'Caladea-BoldItalic';src:url(data:font/ttf;base64,AAAA)}"#,
        ] {
            let lower = css.to_ascii_lowercase();
            let at = lower.find("data:").unwrap();
            assert_eq!(
                face_family(css, &lower, at..at + 5).as_deref(),
                Some("Caladea-BoldItalic"),
                "{css}"
            );
        }
        // Read as a style sheet reads a quoted name: to its closing quote,
        // its escapes taken, as it stands.
        for (css, name) in [
            (
                r#"@font-face{font-family:&quot;Font;2&quot;;src:url(data:font/ttf;base64,AAAA)}"#,
                "Font;2",
            ),
            (
                r#"@font-face{font-family:&quot;Font}2&quot;;src:url(data:font/ttf;base64,AAAA)}"#,
                "Font}2",
            ),
            (
                r#"@font-face{font-family:&quot;a&lt;b&quot;;src:url(data:font/ttf;base64,AAAA)}"#,
                "a<b",
            ),
            (
                r#"@font-face{font-family:&quot; Lead&quot;;src:url(data:font/ttf;base64,AAAA)}"#,
                " Lead",
            ),
            (
                r#"@font-face{font-family:&quot;Say \&quot;Hi\&quot;&quot;;src:url(data:font/ttf;base64,AAAA)}"#,
                "Say \"Hi\"",
            ),
        ] {
            let lower = css.to_ascii_lowercase();
            let at = lower.find("data:").unwrap();
            assert_eq!(
                face_family(css, &lower, at..at + 5).as_deref(),
                Some(name),
                "{css}"
            );
        }
    }
    use chitrakar_color::ColorMode;
    use chitrakar_doc::{Command, Document};

    const SAMPLE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="120" height="100">
  <defs>
    <linearGradient id="g" x1="0" y1="0" x2="1" y2="0">
      <stop offset="0" stop-color="#ff0000"/>
      <stop offset="1" stop-color="#0000ff"/>
    </linearGradient>
  </defs>
  <rect id="box" x="10" y="10" width="40" height="30" fill="#ff0000"/>
  <circle cx="80" cy="25" r="15" fill="#0000ff" stroke="#000000" stroke-width="4"/>
  <path d="M0 0 h30 v30 h-30 z M10 10 h10 v10 h-10 z" fill="#00ff00" fill-rule="evenodd" transform="translate(10 50)"/>
  <g opacity="0.5"><rect x="60" y="80" width="20" height="10" fill="#000000"/></g>
  <rect x="60" y="50" width="40" height="20" fill="url(#g)"/>
  <text x="90" y="95" font-size="20">Hi</text>
</svg>"##;

    fn bbox(node: &Node) -> [f32; 4] {
        let NodeKind::Vector {
            shape: VectorShape::Path { points, .. },
            ..
        } = &node.kind
        else {
            panic!("a path")
        };
        points
            .iter()
            .fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |b, p| {
                [
                    b[0].min(p[0]),
                    b[1].min(p[1]),
                    b[2].max(p[0]),
                    b[3].max(p[1]),
                ]
            })
    }

    #[test]
    fn shapes_come_in_as_paths_with_their_paint_in_document_space() {
        let svg = import_svg(SAMPLE.as_bytes()).unwrap();
        assert_eq!((svg.width, svg.height), (120.0, 100.0));
        let shapes = &svg.shapes;
        assert!(
            shapes.len() >= 6,
            "rect, circle, path, faded rect, gradient rect, the text's outline: {}",
            shapes.len()
        );
        // The rect: its four corners, named by its id, red.
        assert_eq!(shapes[0].name, "box");
        assert_eq!(bbox(&shapes[0]), [10.0, 10.0, 50.0, 40.0]);
        let NodeKind::Vector { fill, gradient, .. } = &shapes[0].kind else {
            panic!()
        };
        assert!(
            matches!(fill, Some(AuthoredColor::Srgb { r, g, b, a }) if *r == 1.0 && *g == 0.0 && *b == 0.0 && *a == 1.0)
        );
        assert!(gradient.is_none());
        // The circle keeps its curves and its stroke.
        let NodeKind::Vector {
            shape: VectorShape::Path {
                handles, closed, ..
            },
            stroke,
            ..
        } = &shapes[1].kind
        else {
            panic!()
        };
        assert!(
            *closed && handles.iter().any(|h| h[2].abs() > 1.0),
            "curved"
        );
        assert!((stroke.as_ref().unwrap().width - 4.0).abs() < 1e-3);
        let b = bbox(&shapes[1]);
        assert!(
            (b[0] - 65.0).abs() < 0.5 && (b[2] - 95.0).abs() < 0.5,
            "{b:?}"
        );
        // The compound path: moved by its transform, with its hole.
        let NodeKind::Vector {
            shape: VectorShape::Path { subpaths, .. },
            ..
        } = &shapes[2].kind
        else {
            panic!()
        };
        assert_eq!(subpaths.len(), 1);
        assert_eq!(bbox(&shapes[2]), [10.0, 50.0, 40.0, 80.0]);
        assert_eq!(subpaths[0].points[0], [20.0, 60.0]);
        // The group's opacity rides on its child's colour.
        let NodeKind::Vector { fill, .. } = &shapes[3].kind else {
            panic!()
        };
        assert!(matches!(fill, Some(AuthoredColor::Srgb { a, .. }) if (*a - 0.5).abs() < 1e-3));
        // The gradient: in the shape's own box, left to right, two stops.
        let NodeKind::Vector { gradient, .. } = &shapes[4].kind else {
            panic!()
        };
        let Some(Gradient::Linear {
            from, to, stops, ..
        }) = gradient
        else {
            panic!("a linear gradient")
        };
        assert!(
            (from[0]).abs() < 1e-3 && (to[0] - 1.0).abs() < 1e-3 && stops.len() == 2,
            "{from:?} {to:?}"
        );
        // Text became outlines near where it was set.
        let glyphs = &shapes[5..];
        assert!(glyphs
            .iter()
            .all(|g| bbox(g)[0] > 85.0 && bbox(g)[3] < 100.0));

        // Rendered, the page reads as the file drew it.
        let mut doc = Document::new(120, 100, ColorMode::Rgb);
        let root = doc.root();
        for (i, node) in svg.shapes.iter().enumerate() {
            doc.apply(Command::AddNode {
                parent: root,
                index: i,
                node: Box::new(node.clone()),
            })
            .unwrap();
        }
        let page = chitrakar_render::render(&doc).unwrap();
        let px = |x, y| page.get(x, y).to_srgb8();
        assert_eq!(px(30, 25), [255, 0, 0, 255], "red rect");
        assert!(
            px(80, 25)[2] > 200 && px(80, 25)[0] < 50,
            "blue circle {:?}",
            px(80, 25)
        );
        assert!(
            px(66, 25)[3] == 255 && px(66, 25)[2] < 60,
            "black stroke on the circle's rim {:?}",
            px(66, 25)
        );
        assert!(px(15, 55)[1] > 200, "green path");
        assert_eq!(px(25, 65)[3], 0, "its hole shows through");
        assert!(
            (px(70, 85)[3] as i32 - 128).abs() < 3,
            "half-opaque rect {:?}",
            px(70, 85)
        );
        assert!(
            px(62, 60)[0] > 200 && px(98, 60)[2] > 200,
            "gradient runs red to blue"
        );
        assert!(
            (85..115).any(|x| (80..100).any(|y| px(x, y)[3] > 0)),
            "glyph ink"
        );
    }

    /// A line comes in ending and turning the way the file says, not the
    /// way this engine happens to default to. SVG's own defaults are a
    /// flat end and a mitred corner; ours are round.
    #[test]
    fn a_line_comes_in_ending_the_way_the_file_says() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="60" height="60">
  <path d="M5 5 h30 v30" fill="none" stroke="#000000" stroke-width="6"/>
  <path d="M5 45 h30" fill="none" stroke="#000000" stroke-width="6"
        stroke-linecap="square" stroke-linejoin="bevel"/>
</svg>"##;
        let shapes = import_svg(svg.as_bytes()).unwrap().shapes;
        let ends = |i: usize| {
            let NodeKind::Vector {
                stroke: Some(s), ..
            } = &shapes[i].kind
            else {
                panic!("a stroked path")
            };
            (s.cap, s.join)
        };
        assert_eq!(
            ends(0),
            (
                chitrakar_doc::StrokeCap::Butt,
                chitrakar_doc::StrokeJoin::Miter
            ),
            "what the file leaves unsaid is SVG's own default, not ours"
        );
        assert_eq!(
            ends(1),
            (
                chitrakar_doc::StrokeCap::Square,
                chitrakar_doc::StrokeJoin::Bevel
            ),
        );
    }

    #[test]
    fn what_this_writes_it_reads_back() {
        let mut doc = Document::new(120, 100, ColorMode::Rgb);
        let root = doc.root();
        let imported = import_svg(SAMPLE.as_bytes()).unwrap();
        for (i, node) in imported.shapes[..5].iter().enumerate() {
            doc.apply(Command::AddNode {
                parent: root,
                index: i,
                node: Box::new(node.clone()),
            })
            .unwrap();
        }
        let svg = crate::export_svg(&doc).unwrap();
        let again = import_svg(svg.as_bytes()).unwrap();
        assert_eq!(again.shapes.len(), 5);
        for (a, b) in imported.shapes[..5].iter().zip(&again.shapes) {
            let (ba, bb) = (bbox(a), bbox(b));
            assert!(
                ba.iter().zip(bb.iter()).all(|(p, q)| (p - q).abs() < 0.05),
                "{ba:?} vs {bb:?}"
            );
        }
        assert!(import_svg(b"<not svg").is_err());
    }

    /// A picture inside the file comes in as a picture.
    ///
    /// It used to be dropped where it stood: an SVG with a photograph in
    /// it imported as the shapes around the photograph and nothing where
    /// it was, with nothing said. What makes that easy to miss is that
    /// the import still succeeds and still draws — it is just missing a
    /// layer, and only somebody who knew what the file held would know.
    ///
    /// Two halves are worth asking separately. That the pixels arrive at
    /// all, unmuddled — the four corners of a two-by-two are four known
    /// colours, so a picture flipped, rotated or read in the wrong order
    /// says so plainly where a photograph would not. And that it lands
    /// where the file put it, which is the part the importer computes:
    /// usvg gives the rectangle and the picture's own grid is whatever
    /// the bytes were, so the scale between them is the importer's to
    /// get right.
    /// A camera's JPEG stored on its side, held in an SVG: it comes in
    /// upright and fills the box the file gives it, as a browser draws
    /// it, rather than shrunk to the box worked out for its stored grid.
    #[test]
    fn a_picture_stored_on_its_side_fills_its_box_upright() {
        let (w, h) = (32u32, 16u32);
        let px = [200u8, 40, 40].repeat((w * h) as usize);
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 95)
            .encode(&px, w, h, image::ExtendedColorType::Rgb8)
            .unwrap();
        let mut exif = b"Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0".to_vec();
        exif.extend_from_slice(&[6, 0, 0, 0, 0, 0, 0, 0]);
        let mut file = jpeg[..2].to_vec();
        file.extend_from_slice(&[0xff, 0xe1]);
        file.extend_from_slice(&((exif.len() + 2) as u16).to_be_bytes());
        file.extend_from_slice(&exif);
        file.extend_from_slice(&jpeg[2..]);
        const ABC: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut b64 = String::new();
        for chunk in file.chunks(3) {
            let n = (chunk[0] as u32) << 16
                | (*chunk.get(1).unwrap_or(&0) as u32) << 8
                | *chunk.get(2).unwrap_or(&0) as u32;
            for i in 0..4 {
                if i <= chunk.len() {
                    b64.push(ABC[(n >> (18 - 6 * i) & 63) as usize] as char);
                } else {
                    b64.push('=');
                }
            }
        }
        let svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="100" height="100">
                 <rect width="10" height="10" fill="#00ffff"/>
                 <image x="10" y="10" width="16" height="32" xlink:href="data:image/jpeg;base64,{b64}"/>
               </svg>"##
        );
        let imported = import_svg(svg.as_bytes()).unwrap();
        let pic = &imported.images[0];
        assert_eq!((pic.width, pic.height), (16, 32), "upright");
        let t = pic.transform;
        assert!(
            (t.a - 1.0).abs() < 1e-3 && (t.d - 1.0).abs() < 1e-3 && (t.e - 10.0).abs() < 1e-3,
            "filling its 16×32 box: {t:?}"
        );
    }

    #[test]
    fn a_picture_inside_the_file_comes_in_as_a_picture() {
        // Two by two: red, green over blue, white. Drawn into a box
        // forty across and twenty down at (20,10), so a texel is twenty
        // by ten. The stretch is asked for, and both halves of that
        // matter: a square box makes the two scale factors equal, and so
        // does an oblong one under SVG's default, which letterboxes and
        // keeps the aspect — usvg resolves that into the size it reports,
        // which is why the importer can treat the two as a plain ratio.
        // Either way a test written on them could not tell the axes
        // apart, and would pass with the scale swapped.
        let png = "iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAYAAABytg0kAAAAEklEQVR4nGP4z8DwHwyBNBgAAEnICff5q7YNAAAAAElFTkSuQmCC";
        let svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="100" height="80">
                 <rect x="0" y="0" width="100" height="80" fill="#202020"/>
                 <image x="20" y="10" width="40" height="20" preserveAspectRatio="none" xlink:href="data:image/png;base64,{png}"/>
                 <rect x="0" y="70" width="10" height="10" fill="#00ffff"/>
               </svg>"##
        );
        let imported = import_svg(svg.as_bytes()).unwrap();
        assert_eq!(imported.images.len(), 1, "the picture came in");
        let pic = &imported.images[0];
        assert_eq!((pic.width, pic.height), (2, 2), "its own grid, not the box");
        // Its own pixels, in reading order, undisturbed.
        assert_eq!(&pic.rgba[..4], &[255, 0, 0, 255], "top left is red");
        assert_eq!(&pic.rgba[4..8], &[0, 255, 0, 255], "top right is green");
        assert_eq!(&pic.rgba[8..12], &[0, 0, 255, 255], "bottom left is blue");
        // Carried to where the file drew it: a texel is twenty across
        // and ten down, each axis its own.
        let t = pic.transform;
        assert!(
            (t.a - 20.0).abs() < 1e-3 && (t.d - 10.0).abs() < 1e-3,
            "scaled into its box, each axis its own: {t:?}"
        );
        assert!(
            (t.e - 20.0).abs() < 1e-3 && (t.f - 10.0).abs() < 1e-3,
            "at the corner the file names: {t:?}"
        );
        // And it sits above the ground and below the mark, which is the
        // order the file wrote and the reason `below` is counted at all.
        assert_eq!(pic.below, 1, "one shape under it, one over");
        assert_eq!(imported.shapes.len(), 2);

        // Placed, it draws where it says. Putting the two halves back
        // together is the caller's job — the pixels into the pool, the
        // layer that names them into the tree — so this does it the way
        // the engine does and then asks the page.
        let mut doc = Document::new(100, 80, ColorMode::Rgb);
        let root = doc.root();
        for (i, shape) in imported.shapes.iter().enumerate() {
            doc.apply(Command::AddNode {
                parent: root,
                index: i,
                node: Box::new(shape.clone()),
            })
            .unwrap();
        }
        let resource_id = doc.add_resource(pic.width, pic.height, pic.rgba.clone());
        let mut raster = Node::raster(
            &pic.name,
            chitrakar_doc::RasterRef {
                resource_id,
                width: pic.width,
                height: pic.height,
                corners: None,
                develop: None,
            },
        );
        raster.transform = pic.transform;
        doc.apply(Command::AddNode {
            parent: root,
            index: pic.below,
            node: Box::new(raster),
        })
        .unwrap();
        let page = chitrakar_render::render(&doc).unwrap();
        let at = |x: u32, y: u32| {
            let p = page.get(x, y);
            [
                (p.r.max(0.0).powf(1.0 / 2.2) * 255.0).round() as u8,
                (p.g.max(0.0).powf(1.0 / 2.2) * 255.0).round() as u8,
                (p.b.max(0.0).powf(1.0 / 2.2) * 255.0).round() as u8,
            ]
        };
        // The four quarters of the box, sampled well inside each.
        let (tl, tr, bl, br) = (at(28, 14), at(50, 14), at(28, 25), at(50, 25));
        assert!(tl[0] > 200 && tl[1] < 60, "top left draws red: {tl:?}");
        assert!(tr[1] > 200 && tr[0] < 60, "top right draws green: {tr:?}");
        assert!(bl[2] > 200 && bl[0] < 60, "bottom left draws blue: {bl:?}");
        assert!(
            br[0] > 200 && br[1] > 200 && br[2] > 200,
            "bottom right draws white: {br:?}"
        );
        // And nothing of it outside the box the file gave it.
        let outside = at(10, 25);
        assert!(
            outside[0] < 60 && outside[1] < 60 && outside[2] < 60,
            "the ground beside it is still the ground: {outside:?}"
        );
    }

    /// A broken line comes in broken.
    ///
    /// The importer wrote an empty dash pattern over whatever the file
    /// said, so every dashed rule, every cut line and every selection
    /// border in an imported drawing arrived solid. It reads as a
    /// slightly wrong line rather than as a missing one, which is why it
    /// sat there: nothing is absent from the layer list and nothing
    /// fails.
    ///
    /// Asked of the page rather than the field, because the field only
    /// says the numbers were copied. What says the line is broken is ink
    /// where the pattern is on and paper where it is off, and the two
    /// read at the same place on the same line — so a line that came in
    /// solid fails on the gap and a line that came in missing fails on
    /// the dash.
    #[test]
    fn a_dashed_line_comes_in_dashed() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="60" height="20">
             <path d="M 5 10 H 55" stroke="#000000" stroke-width="6"
                   stroke-dasharray="10 10" fill="none"/>
           </svg>"##;
        let imported = import_svg(svg.as_bytes()).unwrap();
        assert_eq!(imported.shapes.len(), 1);
        let NodeKind::Vector { stroke, .. } = &imported.shapes[0].kind else {
            panic!("a stroked path")
        };
        let dash = &stroke.as_ref().expect("it is stroked").dash;
        assert_eq!(dash.len(), 2, "the pattern came over: {dash:?}");
        assert!(
            (dash[0] - 10.0).abs() < 1e-3 && (dash[1] - 10.0).abs() < 1e-3,
            "in the file's own units: {dash:?}"
        );

        let mut doc = Document::new(60, 20, ColorMode::Rgb);
        let root = doc.root();
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(imported.shapes[0].clone()),
        })
        .unwrap();
        let page = chitrakar_render::render(&doc).unwrap();
        // The line runs from x=5 to x=55 at y=10, ten on and ten off: ink
        // at 5..15, bare at 15..25, ink again at 25..35.
        let ink = |x: u32| page.get(x, 10).a;
        assert!(ink(9) > 0.9, "the first dash is drawn ({})", ink(9));
        assert!(ink(20) < 0.1, "the gap after it is bare ({})", ink(20));
        assert!(ink(30) > 0.9, "and the next dash is drawn ({})", ink(30));

        // And under a transform, which is the half the first case cannot
        // ask: a dash pattern is in the same units as the width and has
        // to take the same scale, but at scale one that is a no-op and a
        // test written on it passes with the scaling taken out. The same
        // line inside a doubling, where the pattern has to double too.
        let scaled = r##"<svg xmlns="http://www.w3.org/2000/svg" width="120" height="40">
             <g transform="scale(2)">
               <path d="M 5 10 H 55" stroke="#000000" stroke-width="6"
                     stroke-dasharray="10 10" fill="none"/>
             </g>
           </svg>"##;
        let imported = import_svg(scaled.as_bytes()).unwrap();
        let NodeKind::Vector { stroke, .. } = &imported.shapes[0].kind else {
            panic!("a stroked path")
        };
        let st = stroke.as_ref().expect("it is stroked");
        assert!(
            (st.width - 12.0).abs() < 1e-3,
            "the width doubled: {}",
            st.width
        );
        assert!(
            (st.dash[0] - 20.0).abs() < 1e-3 && (st.dash[1] - 20.0).abs() < 1e-3,
            "and so did the pattern: {:?}",
            st.dash
        );
        let mut doc = Document::new(120, 40, ColorMode::Rgb);
        let root = doc.root();
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(imported.shapes[0].clone()),
        })
        .unwrap();
        let page = chitrakar_render::render(&doc).unwrap();
        let ink = |x: u32| page.get(x, 20).a;
        assert!(ink(18) > 0.9, "the first dash is drawn ({})", ink(18));
        assert!(ink(40) < 0.1, "the gap is twice as long ({})", ink(40));
        assert!(ink(60) > 0.9, "and the next dash is drawn ({})", ink(60));
    }

    /// A path SVG fills by winding comes in filled the same way.
    ///
    /// Subpaths here are even-odd and SVG's default is nonzero. They part
    /// company exactly where subpaths overlap, and there the file draws
    /// solid while this drew a hole — the shape itself wrong, not a shade
    /// off. Two rectangles in one path, wound the same way and overlapping
    /// in the middle, is the smallest thing that says so.
    ///
    /// Held against resvg rather than against a number picked by hand, so
    /// what it asserts is the file's own meaning rather than this
    /// importer's idea of it.
    #[test]
    fn a_path_filled_by_winding_comes_in_filled_by_winding() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="60" height="40">
             <path d="M 5 5 H 35 V 35 H 5 Z M 20 10 H 50 V 30 H 20 Z"
                   fill="#cc0000"/>
           </svg>"##;
        let imported = import_svg(svg.as_bytes()).unwrap();
        let mut doc = Document::new(60, 40, ColorMode::Rgb);
        let root = doc.root();
        for (i, n) in imported.shapes.iter().enumerate() {
            doc.apply(Command::AddNode {
                parent: root,
                index: i,
                node: Box::new(n.clone()),
            })
            .unwrap();
        }
        let ours = chitrakar_render::render(&doc).unwrap();
        // What resvg makes of the same file, which is the answer.
        let tree = {
            let mut opt = usvg::Options::default();
            opt.fontdb_mut().load_font_data(FACE.to_vec());
            usvg::Tree::from_data(svg.as_bytes(), &opt).unwrap()
        };
        let mut pix = resvg::tiny_skia::Pixmap::new(60, 40).unwrap();
        resvg::render(
            &tree,
            resvg::tiny_skia::Transform::identity(),
            &mut pix.as_mut(),
        );
        let theirs = |x: u32, y: u32| pix.pixel(x, y).unwrap().alpha();

        for (x, y, what) in [
            (10u32, 20u32, "the first rectangle alone"),
            (
                27,
                20,
                "the overlap, which winding fills and even-odd would not",
            ),
            (45, 20, "the second rectangle alone"),
            (50, 5, "the paper outside both"),
        ] {
            let mine = ours.get(x, y).a > 0.5;
            let want = theirs(x, y) > 128;
            assert_eq!(mine, want, "{what} at {x},{y}");
        }

        // The other half, and the reason the winding sign is looked at
        // rather than every nonzero path being unioned: an outline with a
        // counter wound the other way is a hole under *both* rules, and
        // a union would fill it in. This is the ordinary case — every
        // letter with a hole in it — so getting it wrong would be worse
        // than the bug being fixed.
        let holed = r##"<svg xmlns="http://www.w3.org/2000/svg" width="60" height="40">
             <path d="M 5 5 H 55 V 35 H 5 Z M 20 15 V 25 H 40 V 15 Z"
                   fill="#cc0000"/>
           </svg>"##;
        let imported = import_svg(holed.as_bytes()).unwrap();
        let mut doc = Document::new(60, 40, ColorMode::Rgb);
        let root = doc.root();
        for (i, n) in imported.shapes.iter().enumerate() {
            doc.apply(Command::AddNode {
                parent: root,
                index: i,
                node: Box::new(n.clone()),
            })
            .unwrap();
        }
        let ours = chitrakar_render::render(&doc).unwrap();
        let tree = {
            let mut opt = usvg::Options::default();
            opt.fontdb_mut().load_font_data(FACE.to_vec());
            usvg::Tree::from_data(holed.as_bytes(), &opt).unwrap()
        };
        let mut pix = resvg::tiny_skia::Pixmap::new(60, 40).unwrap();
        resvg::render(
            &tree,
            resvg::tiny_skia::Transform::identity(),
            &mut pix.as_mut(),
        );
        let theirs = |x: u32, y: u32| pix.pixel(x, y).unwrap().alpha();
        for (x, y, what) in [
            (10u32, 20u32, "the outline itself"),
            (30, 20, "the counter, which stays a hole"),
            (30, 8, "the outline above it"),
        ] {
            let mine = ours.get(x, y).a > 0.5;
            let want = theirs(x, y) > 128;
            assert_eq!(mine, want, "{what} at {x},{y}");
        }

        // And a third thing, which is what the overlap test is for rather
        // than the picture: the union goes through flattened outlines, so
        // a path that needs no correction must not be put through it and
        // come back a polygon. Two circles in one nonzero path, wound the
        // same way and nowhere near each other — the two rules already
        // agree, and the curves have to survive.
        let apart = r##"<svg xmlns="http://www.w3.org/2000/svg" width="80" height="40">
             <path fill="#cc0000"
                   d="M 5 20 A 10 10 0 1 0 25 20 A 10 10 0 1 0 5 20 Z
                      M 55 20 A 8 8 0 1 0 71 20 A 8 8 0 1 0 55 20 Z"/>
           </svg>"##;
        let imported = import_svg(apart.as_bytes()).unwrap();
        let NodeKind::Vector {
            shape: VectorShape::Path { handles, .. },
            ..
        } = &imported.shapes[0].kind
        else {
            panic!("a path")
        };
        assert!(
            handles.iter().any(|h| h.iter().any(|v| v.abs() > 1.0)),
            "circles nowhere near each other keep their curves"
        );
    }

    /// A faded mask worn by two layers fades both as it fades one: its
    /// gradient, in the box of what it fills, was left a unit long.
    #[test]
    fn a_mask_worn_twice_keeps_its_gradient() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="200">
            <defs>
              <linearGradient id="g"><stop offset="0" stop-color="white"/>
                <stop offset="1" stop-color="black"/></linearGradient>
              <radialGradient id="r"><stop offset="0" stop-color="white"/>
                <stop offset="1" stop-color="black"/></radialGradient>
              <mask id="m" maskUnits="userSpaceOnUse" x="0" y="0" width="200" height="200">
                <rect width="200" height="120" fill="url(#g)"/>
                <rect y="120" width="200" height="80" fill="url(#r)"/></mask></defs>
            <rect width="200" height="40" fill="red" mask="url(#m)"/>
            <rect y="60" width="200" height="40" fill="blue" mask="url(#m)"/>
            <rect y="120" width="200" height="80" fill="lime" mask="url(#m)"/></svg>"##;
        let drawn = chitrakar_render::render(&brought_in(svg, 200, 200)).unwrap();
        for y in [20, 80] {
            let [left, middle, right] = [20, 100, 180].map(|x| drawn.get(x, y).a);
            assert!(
                left > 0.85 && (middle - 0.5).abs() < 0.05 && right < 0.15,
                "row {y}: {left} {middle} {right}"
            );
        }
        let [centre, edge] = [[100, 160], [4, 124]].map(|[x, y]| drawn.get(x, y).a);
        assert!(centre > 0.95 && edge < 0.05, "{centre} {edge}");
    }

    /// And over words styled apart it runs across the whole text, as one
    /// wearer's does, not over each word again.
    #[test]
    fn a_mask_of_words_worn_twice_fades_across_them_all() {
        let shown = |twice: bool| {
            let svg = format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="220" height="60"><defs>
                <linearGradient id="g"><stop offset="0" stop-color="white"/>
                  <stop offset="1" stop-color="black"/></linearGradient>
                <mask id="m" maskUnits="userSpaceOnUse" x="0" y="0" width="220" height="60">
                  <text x="10" y="40" font-size="40" fill="url(#g)">HH<tspan
                    font-weight="bold">HHHH</tspan></text></mask></defs>
                <rect width="220" height="60" fill="red" mask="url(#m)"/>{}</svg>"##,
                if twice {
                    r##"<rect width="1" height="1" fill="red" mask="url(#m)"/>"##
                } else {
                    ""
                }
            );
            chitrakar_render::render(&brought_in(&svg, 220, 60)).unwrap()
        };
        let (once, twice) = (shown(false), shown(true));
        assert!(once.pixels.iter().any(|p| p.a > 0.5));
        for (at, (a, b)) in once.pixels.iter().zip(&twice.pixels).enumerate() {
            assert!((a.a - b.a).abs() < 0.02, "{},{}", at % 220, at / 220);
        }
    }

    /// What a pattern a text is filled with draws is its own, each gradient
    /// in it across its own shape and not the text.
    #[test]
    fn a_pattern_in_a_text_keeps_its_own_gradients() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="80"><defs>
            <linearGradient id="g"><stop offset="0" stop-color="red"/>
              <stop offset="1" stop-color="blue"/></linearGradient>
            <pattern id="p" width="20" height="20" patternUnits="userSpaceOnUse">
              <rect width="20" height="20" fill="url(#g)"/></pattern></defs>
            <text x="0" y="70" font-size="80" font-weight="bold" fill="url(#p)">HHH</text></svg>"##;
        let drawn = chitrakar_render::render(&brought_in(svg, 200, 80)).unwrap();
        let most = |of: fn(&chitrakar_color::LinearRgba) -> f32| {
            drawn
                .pixels
                .iter()
                .filter(|p| p.a > 0.99)
                .map(of)
                .fold(0.0, f32::max)
        };
        let (red, blue) = (most(|p| p.r), most(|p| p.b));
        assert!(red > 0.8 && blue > 0.8, "{red} {blue}");
    }

    /// Cairo's see-through group: a mask of a black sheet, half there, that
    /// a filter turns white. And its other two, the sheet's holes and its
    /// lightness taken for what shows.
    #[test]
    fn a_mask_recoloured_by_its_filter_lets_through_what_it_says() {
        let through = |values: &str, fill: &str| {
            let svg = format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><defs>
                <filter id="f" x="0%" y="0%" width="100%" height="100%">
                  <feColorMatrix color-interpolation-filters="sRGB" values="{values}"/></filter>
                <mask id="m"><g filter="url(#f)">
                  <rect x="-10" y="-10" width="120" height="120" {fill}/></g></mask></defs>
                <g mask="url(#m)"><rect width="60" height="100" fill="red"/>
                  <rect x="60" width="40" height="100" fill="blue"/></g></svg>"##
            );
            let got = import_svg(svg.as_bytes()).unwrap();
            assert!(got.notes.is_empty(), "{:?}", got.notes);
            let drawn = chitrakar_render::render(&brought_in(&svg, 100, 100)).unwrap();
            assert_eq!(drawn.get(20, 50).a, drawn.get(80, 50).a);
            drawn.get(20, 50).a
        };
        let white = "0 0 0 0 1 0 0 0 0 1 0 0 0 0 1 ";
        let quarter = r#"fill="black" fill-opacity="0.25""#;
        for (row, fill, want) in [
            ("0 0 0 1 0", quarter, 0.25),
            ("0 0 0 -1 1", quarter, 0.75),
            ("0.2126 0.7152 0.0722 0 0", r##"fill="#808080""##, 0.5),
        ] {
            let got = through(&format!("{white}{row}"), fill);
            assert!((got - want).abs() < 0.01, "{row}: {got}");
        }
        // One inside another, as Cairo writes a picture with holes: the
        // lightness made the cover first, and that turned white.
        let svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><defs>
            <filter id="w" x="0%" y="0%" width="100%" height="100%">
              <feColorMatrix color-interpolation-filters="sRGB" values="{white}0 0 0 1 0"/></filter>
            <filter id="l" x="0%" y="0%" width="100%" height="100%">
              <feColorMatrix color-interpolation-filters="sRGB"
                values="{white}0.2126 0.7152 0.0722 0 0"/></filter>
            <mask id="m"><g filter="url(#w)"><g filter="url(#l)">
              <rect width="100" height="100" fill="#fff"/>
              <rect width="50" height="100" fill="#404040"/></g></g></mask></defs>
            <rect width="100" height="100" fill="red" mask="url(#m)"/></svg>"##
        );
        let drawn = chitrakar_render::render(&brought_in(&svg, 100, 100)).unwrap();
        let [left, right] = [25, 75].map(|x| drawn.get(x, 50).a);
        assert!((left - 0.25).abs() < 0.01 && right > 0.99, "{left} {right}");
        assert!(import_svg(svg.as_bytes()).unwrap().notes.is_empty());
        // What else is in there is said to be left out.
        let noisy = svg.replace(
            r##"<rect width="50" height="100" fill="#404040"/>"##,
            r##"<rect width="50" height="100" fill="#404040" filter="url(#n)"/>"##,
        );
        let noisy = noisy.replace(
            "<mask id",
            r##"<filter id="n"><feTurbulence baseFrequency=".1"/></filter><mask id"##,
        );
        assert_eq!(import_svg(noisy.as_bytes()).unwrap().notes.len(), 1);
    }

    /// A mask that cuts one shape out of another, white with black on it,
    /// is a region, and stays an outline rather than a picture as fine as
    /// the page.
    #[test]
    fn a_mask_with_a_piece_cut_out_is_carried_as_shapes() {
        let icon = |inside: &str| {
            format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24">
                  <mask id="m" maskUnits="userSpaceOnUse" x="0" y="0" width="24" height="24">{inside}</mask>
                  <g mask="url(#m)"><circle cx="12" cy="12" r="9" fill="#06c"/></g></svg>"##
            )
        };
        let seen = |inside: &str| {
            let doc = brought_in(&icon(inside), 24, 24);
            let raster = format!("{doc:?}").contains("Raster {");
            let frame = chitrakar_render::render(&doc).unwrap().to_srgb8();
            let at = |x: usize, y: usize| frame[(y * 24 + x) * 4 + 3];
            (raster, at(12, 12), at(9, 15), at(15, 9))
        };
        let box_ = r##"<rect width="24" height="24" fill="#fff"/>"##;
        // A slash through it, drawn as a line.
        let slash = r##"<path d="M3 3L21 21" stroke="#000" stroke-width="4"/>"##;
        assert_eq!(seen(&format!("{box_}{slash}")), (false, 0, 255, 255));
        // A dot taken out, and a smaller one put back in it.
        let dot = r##"<circle cx="12" cy="12" r="6"/><circle cx="12" cy="12" r="3" fill="#fff"/>"##;
        assert_eq!(seen(&format!("{box_}{dot}")), (false, 255, 0, 0));
        // Black first holds nothing back, and black alone lets nothing by.
        assert_eq!(seen(&format!("{slash}{box_}")), (false, 255, 255, 255));
        assert_eq!(seen(slash).1, 0);
        // Two lines of one path, neither closed: an eye and a mouth, whose
        // middle is not filled in.
        let two =
            r##"<path d="M6 8h4M7 13q5 7 10 0" fill="none" stroke="#000" stroke-width="2"/>"##;
        let frame = {
            let doc = brought_in(&icon(&format!("{box_}{two}")), 24, 24);
            assert!(!format!("{doc:?}").contains("Raster {"));
            chitrakar_render::render(&doc).unwrap()
        };
        assert!(frame.get(12, 14).a > 0.9, "the mouth is a line");
        assert!(frame.get(12, 16).a < 0.3 && frame.get(8, 7).a < 0.6);
        // A pen squashed with its shape: twenty wide and two tall.
        let squashed = r##"<path d="M12 0V24M0 12H24" transform="translate(12 12) scale(5 .5) translate(-12 -12)" fill="none" stroke="#000" stroke-width="2"/>"##;
        let frame =
            chitrakar_render::render(&brought_in(&icon(&format!("{box_}{squashed}")), 24, 24))
                .unwrap();
        assert!(
            frame.get(8, 7).a < 0.05 && frame.get(5, 8).a > 0.9,
            "ten across"
        );
        // Thousands of holes are a picture, and at once.
        let dots: String = (0..3000)
            .map(|i| format!(r#"<circle cx="{}" cy="{}" r=".2"/>"#, i % 24, i / 125))
            .collect();
        let started = std::time::Instant::now();
        assert!(seen(&format!("{box_}{dots}")).0);
        assert!(started.elapsed().as_secs() < 20);
        // A grey is a shade still.
        let grey = r##"<circle cx="12" cy="12" r="6" fill="#888"/>"##;
        assert!(seen(&format!("{box_}{grey}")).0);
    }

    /// The letters of an icon's name stay joined whatever stands beside it:
    /// another family whose name begins the same, words that lack a letter, a
    /// sheet that says `letter-spacing: normal`.
    #[test]
    fn an_icons_name_stays_joined() {
        let family = |lacked: &str, icons: bool| Carried {
            spaceless: false,
            lacked: lacked.chars().collect(),
            icons,
        };
        let marked = |body: &str| {
            let carried: std::collections::HashMap<String, Carried> = [
                ("mat".to_string(), family("é", false)),
                ("mat out".to_string(), family("q", true)),
                ("body".to_string(), family("é", false)),
            ]
            .into_iter()
            .collect();
            let svg = format!(r#"<svg xmlns="http://www.w3.org/2000/svg">{body}</svg>"#);
            let out = letters_apart(svg.as_bytes(), &carried);
            let out = out.map_or(svg, |o| String::from_utf8(o).unwrap());
            // The words told to be apart, by their first two letters.
            ["star", "cafe"].map(|w| out.contains(&format!("{}\u{180b}", &w[..1])))
        };
        for _ in 0..8 {
            let both =
                r#"<text font-family="'Mat Out'">star</text><text font-family="Mat">é cafe</text>"#;
            assert_eq!(marked(both), [false, true]);
        }
        let beside =
            r#"<text font-family="Body">é cafe <tspan font-family="Mat Out">star</tspan></text>"#;
        assert_eq!(marked(beside), [false, true]);
        for (say, apart) in [
            ("normal", false),
            ("0", false),
            ("0.0em", false),
            ("2px", true),
        ] {
            let sheet = format!(
                r#"<style>.i {{ letter-spacing : {say}; }}</style><text class="i" font-family="Mat Out">star</text><text font-family="Other">cafe</text>"#
            );
            assert_eq!(marked(&sheet), [false, apart], "{say}");
        }
        // Said on the words themselves, or of a letter it lacks, they are
        // words.
        let words = r#"<text font-family="Mat Out" letter-spacing="2">star</text>"#;
        assert!(marked(words)[0]);
        assert!(marked(r#"<text font-family="Mat Out">q star</text>"#)[0]);
    }

    /// A sheet for a kind of screen is read where a screen as most are is of
    /// that kind.
    #[test]
    fn a_sheet_for_another_kind_of_screen_is_left() {
        let read = |media: &str| {
            let svg = format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="600" height="40"><style media="{media}">rect {{ fill: #f00 }}</style><rect width="600" height="40" fill="#00f"/></svg>"##
            );
            let page = chitrakar_render::render(&brought_in(&svg, 600, 40)).unwrap();
            page.get(20, 20).r > 0.5
        };
        for so in [
            "(color-gamut: srgb)",
            "(pointer: fine)",
            "(hover)",
            "(width &gt; 500px)",
            "(300px &lt; width &lt;= 600px)",
            "screen and (min-width: 100px)",
        ] {
            assert!(read(so), "{so}");
        }
        for not in [
            "(color-gamut: p3)",
            "(pointer: coarse)",
            "(hover: none)",
            "(dynamic-range: high)",
            "(monochrome)",
            "(-ms-high-contrast: active)",
            "(width &gt; 700px)",
            "(width &lt; 600px)",
        ] {
            assert!(!read(not), "{not}");
        }
    }

    /// A gradient has its transform by the one it refers to, a style's
    /// transform its units, and a text its place whatever is not shown at
    /// the head of it.
    #[test]
    fn what_is_said_elsewhere_or_in_units_is_read() {
        let at = |inside: &str, x: usize, y: usize| {
            let svg = format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="100" height="60">{inside}</svg>"##
            );
            let frame = chitrakar_render::render(&brought_in(&svg, 100, 60))
                .unwrap()
                .to_srgb8();
            let i = (y * 100 + x) * 4;
            [frame[i], frame[i + 1], frame[i + 2], frame[i + 3]]
        };
        let stops =
            r##"<stop offset=".5" stop-color="#f00"/><stop offset=".5" stop-color="#00f"/>"##;
        for (kind, turn) in [
            ("href", "translate(0 -100)"),
            ("xlink:href", "matrix(1 0 0 1 0 -100)"),
        ] {
            let two = format!(
                r##"<linearGradient id="a" gradientUnits="userSpaceOnUse" x1="0" y1="100" x2="0" y2="160" gradientTransform="{turn}">{stops}</linearGradient>
                  <linearGradient id="b" x1="0" y1="100" x2="0" y2="160" {kind}="#a"/>
                  <linearGradient id="c" {kind}="#b"/>
                  <rect width="100" height="60" fill="url(#c)"/>"##
            );
            assert_eq!(at(&two, 50, 10), [255, 0, 0, 255], "{kind}");
            assert_eq!(at(&two, 50, 50), [0, 0, 255, 255], "{kind}");
        }
        // (A pattern as well: a tile of two halves, moved by one of them.)
        let tiled = r##"<pattern id="p" patternUnits="userSpaceOnUse" width="40" height="40" patternTransform="translate(20 0)"><rect width="20" height="40" fill="#0a0"/></pattern>
            <pattern id="q" href="#p"/><rect width="100" height="60" fill="url(#q)"/>"##;
        assert_eq!(at(tiled, 30, 10), [0, 170, 0, 255]);
        assert_eq!(at(tiled, 10, 10)[3], 0);

        let placed = |t: &str| {
            format!(r##"<rect style="transform:{t}" width="10" height="10" fill="#f00"/>"##)
        };
        for (t, x, y) in [
            ("translate(40px, 20px)", 45, 25),
            ("translate(40px,20px) scale(.5)", 42, 22),
            ("translateX(40px) translatey(20px)", 45, 25),
            ("translate3d(40px, 20px, 0)", 45, 25),
            ("translateZ(0) translate(.5in, 15pt)", 53, 25),
            ("translate(40px, 20px) rotate(90deg)", 35, 25),
            ("translate(40px, 20px) rotate(.25turn)", 35, 25),
            ("matrix(1, 0, 0, 1, 40, 20)", 45, 25),
            ("scale(300%)", 25, 25),
        ] {
            assert_eq!(at(&placed(t), x, y), [255, 0, 0, 255], "{t}");
            assert_eq!(at(&placed(t), 90, 50)[3], 0, "{t}");
        }

        // Said in a file that names its namespaces as Illustrator does.
        let named = format!(
            r##"<!DOCTYPE svg PUBLIC "-//W3C//DTD SVG 1.1//EN" "x" [<!ENTITY ns_svg "http://www.w3.org/2000/svg">]>
              <svg xmlns="&ns_svg;" width="100" height="60"><linearGradient id="a" gradientUnits="userSpaceOnUse" x1="0" y1="100" x2="0" y2="160" gradientTransform="translate(0 -100)">{stops}</linearGradient>
              <linearGradient id="b" href="#a" x1="0" y1="100" x2="0" y2="160"/><rect width="100" height="60" fill="url(#b)"/></svg>"##
        );
        let frame = chitrakar_render::render(&brought_in(&named, 100, 60)).unwrap();
        assert!(frame.get(50, 10).r > 0.9 && frame.get(50, 50).b > 0.9);
        // Turned about its own box, which is not read, it stays in its place.
        let own_box = r##"<rect style="transform-box:fill-box;transform-origin:center;transform:rotate(90deg)" x="60" y="10" width="20" height="20" fill="#f00"/>"##;
        assert_eq!(at(own_box, 70, 20), [255, 0, 0, 255]);
        // Words a sheet shows are shown, whatever their attribute says.
        let shown = r##"<style>.on{display:inline}</style><text x="10" y="50" font-size="40" font-family="DejaVu Sans"><tspan class="on" display="none">████</tspan></text>"##;
        assert_eq!(at(shown, 20, 40)[3], 255);

        let words = |head: &str| {
            format!(
                r##"<text x="50" y="50" font-size="40" font-family="DejaVu Sans">{head}<tspan>████</tspan></text>"##
            )
        };
        for head in [
            r#"<tspan style="display:none">xx</tspan>"#,
            r#"<tspan display="none">xx</tspan>"#,
            r#"<tspan font-size="0">xx</tspan>"#,
        ] {
            assert_eq!(at(&words(head), 60, 40)[3], 255, "{head}");
            assert_eq!(at(&words(head), 20, 40)[3], 0, "{head}");
        }
    }

    /// What a clip path hides stays hidden.
    ///
    /// The importer never read `clip-path`, so a clipped group came in
    /// with everything showing — the loudest of the losses in this file,
    /// since the others made a line or a corner slightly wrong and this
    /// one puts artwork on the page that the file says is not there.
    ///
    /// A clip survives the group being flattened away, which is why it
    /// can be carried at all: it multiplies coverage by nought or one and
    /// that distributes over the children exactly, so each child seen
    /// only inside the region is the same picture as the group seen only
    /// inside it. Opacity and blending do not distribute that way and are
    /// still folded into the colours instead.
    #[test]
    fn what_a_clip_path_hides_stays_hidden() {
        let drawn = |svg: &str, w: u32, h: u32| {
            let ours = chitrakar_render::render(&brought_in(svg, w, h)).unwrap();
            let tree = {
                let mut opt = usvg::Options::default();
                opt.fontdb_mut().load_font_data(FACE.to_vec());
                usvg::Tree::from_data(svg.as_bytes(), &opt).unwrap()
            };
            let mut pix = resvg::tiny_skia::Pixmap::new(w, h).unwrap();
            resvg::render(
                &tree,
                resvg::tiny_skia::Transform::identity(),
                &mut pix.as_mut(),
            );
            (ours, pix)
        };

        // A band twenty wide clipping a rectangle fifty wide: what is
        // outside the band is what used to come in anyway.
        let one = r##"<svg xmlns="http://www.w3.org/2000/svg" width="60" height="40">
             <defs><clipPath id="c"><rect x="5" y="5" width="20" height="30"/></clipPath></defs>
             <g clip-path="url(#c)">
               <rect x="5" y="10" width="50" height="20" fill="#cc0000"/>
             </g>
           </svg>"##;
        // Two clips, one inside the other: only what both let through.
        let nested = r##"<svg xmlns="http://www.w3.org/2000/svg" width="60" height="40">
             <defs>
               <clipPath id="a"><rect x="5" y="5" width="30" height="30"/></clipPath>
               <clipPath id="b"><rect x="20" y="5" width="30" height="30"/></clipPath>
             </defs>
             <g clip-path="url(#a)"><g clip-path="url(#b)">
               <rect x="0" y="10" width="60" height="20" fill="#0044cc"/>
             </g></g>
           </svg>"##;
        // A clip of two outlines shows where *either* covers, which is a
        // union rather than the even-odd of one compound shape.
        let two = r##"<svg xmlns="http://www.w3.org/2000/svg" width="60" height="40">
             <defs><clipPath id="c">
               <rect x="5" y="5" width="15" height="30"/>
               <rect x="35" y="5" width="15" height="30"/>
             </clipPath></defs>
             <g clip-path="url(#c)">
               <rect x="0" y="10" width="60" height="20" fill="#118833"/>
             </g>
           </svg>"##;
        // And two that *overlap*, which is the case that says union
        // rather than even-odd. Where they cross, one compound shape
        // filled even-odd would punch a hole; a clip shows it.
        let crossing = r##"<svg xmlns="http://www.w3.org/2000/svg" width="60" height="40">
             <defs><clipPath id="c">
               <rect x="5" y="5" width="25" height="30"/>
               <rect x="20" y="5" width="30" height="30"/>
             </clipPath></defs>
             <g clip-path="url(#c)">
               <rect x="0" y="10" width="60" height="20" fill="#884499"/>
             </g>
           </svg>"##;

        for (svg, what, spots) in [
            (
                one,
                "one clip",
                vec![(12u32, 20u32, "inside the band"), (40, 20, "outside it")],
            ),
            (
                nested,
                "a clip inside a clip",
                vec![
                    (27, 20, "where both let it through"),
                    (10, 20, "where only the outer does"),
                    (45, 20, "where only the inner does"),
                ],
            ),
            (
                two,
                "a clip of two outlines",
                vec![
                    (12, 20, "inside the first"),
                    (27, 20, "between them, which neither covers"),
                    (42, 20, "inside the second"),
                ],
            ),
            (
                crossing,
                "a clip of two outlines that cross",
                vec![
                    (12, 20, "inside the first alone"),
                    (25, 20, "where they cross, which a union shows"),
                    (45, 20, "inside the second alone"),
                    (55, 20, "beyond both"),
                ],
            ),
        ] {
            let (ours, pix) = drawn(svg, 60, 40);
            for (x, y, where_) in spots {
                let mine = ours.get(x, y).a > 0.5;
                let want = pix.pixel(x, y).unwrap().alpha() > 128;
                assert_eq!(mine, want, "{what}: {where_} at {x},{y}");
            }
        }
    }

    /// A mask that is only a region is carried as one.
    ///
    /// An SVG mask is greyscale — coverage is the luminance of whatever is
    /// drawn in it — and nothing here can hold that without pooling
    /// pixels for a raster mask. But a mask drawn as opaque white shapes
    /// is a region and nothing more, which is how most masks in most
    /// files are used, and leaving it out put artwork on the page the
    /// file says is not there: outside the mask, resvg drew nothing and
    /// this drew solid.
    ///
    /// The second half is the guard, and it is the half worth testing.
    /// Every condition in `region_only` fails towards `None`, which is
    /// what happened before any of this existed — so a mask painted grey
    /// must *not* be read as a region, because a region would show what
    /// the file only half shows. That it still arrives whole is a known
    /// loss, written down; being confidently wrong about it would be a
    /// new one.
    #[test]
    fn a_mask_that_is_only_a_region_is_carried_as_one() {
        let drawn = |svg: &str| chitrakar_render::render(&brought_in(svg, 60, 40)).unwrap();
        let theirs = |svg: &str| {
            let mut opt = usvg::Options::default();
            opt.fontdb_mut().load_font_data(FACE.to_vec());
            let tree = usvg::Tree::from_data(svg.as_bytes(), &opt).unwrap();
            let mut pix = resvg::tiny_skia::Pixmap::new(60, 40).unwrap();
            resvg::render(
                &tree,
                resvg::tiny_skia::Transform::identity(),
                &mut pix.as_mut(),
            );
            pix
        };

        // White and opaque: a region, and it agrees with resvg.
        let hard = r##"<svg xmlns="http://www.w3.org/2000/svg" width="60" height="40">
             <defs><mask id="m">
               <rect x="5" y="5" width="20" height="30" fill="#ffffff"/>
             </mask></defs>
             <g mask="url(#m)">
               <rect x="5" y="10" width="50" height="20" fill="#cc0000"/>
             </g>
           </svg>"##;
        let (ours, pix) = (drawn(hard), theirs(hard));
        for (x, y, what) in [
            (12u32, 20u32, "inside the mask"),
            (30, 20, "outside it, where the file shows nothing"),
            (45, 20, "well outside it"),
        ] {
            assert_eq!(
                ours.get(x, y).a > 0.5,
                pix.pixel(x, y).unwrap().alpha() > 128,
                "{what} at {x},{y}"
            );
        }

        // A mask has a region of its own, and what is drawn outside it
        // does not show however white it is. The content here reaches to
        // x=45 and the region stops at x=20, so the difference between
        // reading the region and not reading it is twenty-five columns of
        // artwork.
        let bounded = r##"<svg xmlns="http://www.w3.org/2000/svg" width="60" height="40">
             <defs><mask id="m" maskUnits="userSpaceOnUse" x="5" y="5" width="15" height="30">
               <rect x="5" y="5" width="40" height="30" fill="#ffffff"/>
             </mask></defs>
             <g mask="url(#m)">
               <rect x="5" y="10" width="50" height="20" fill="#2266cc"/>
             </g>
           </svg>"##;
        let (ours, pix) = (drawn(bounded), theirs(bounded));
        for (x, y, what) in [
            (12u32, 20u32, "inside the mask's own region"),
            (30, 20, "past it, though the mask is painted white there"),
            (45, 20, "well past it"),
        ] {
            assert_eq!(
                ours.get(x, y).a > 0.5,
                pix.pixel(x, y).unwrap().alpha() > 128,
                "{what} at {x},{y}"
            );
        }

        // Painted grey rather than white: a real shade, so it must not be
        // read as a region. resvg fades the content to about half inside
        // it and hides it outside, and so does this now — as a raster
        // mask on a group of its own (`soft_mask`), not as a region.
        let soft = r##"<svg xmlns="http://www.w3.org/2000/svg" width="60" height="40">
             <defs><mask id="m">
               <rect x="5" y="5" width="20" height="30" fill="#808080"/>
             </mask></defs>
             <g mask="url(#m)">
               <rect x="5" y="10" width="50" height="20" fill="#cc0000"/>
             </g>
           </svg>"##;
        let imported = import_svg(soft.as_bytes()).unwrap();
        assert!(
            imported.shapes.iter().all(|n| n.mask.is_none()),
            "a mask painted grey is not a region"
        );
        assert!(
            matches!(
                imported.groups.first().and_then(|g| g.mask.as_ref()),
                Some(chitrakar_doc::Mask {
                    kind: chitrakar_doc::MaskKind::Raster { .. },
                    ..
                })
            ),
            "it is a raster mask on the group"
        );
        let ours = drawn(soft);
        let half = ours.get(15, 20).a;
        assert!(
            ours.get(45, 20).a < 0.01 && (half - 0.5).abs() < 0.05,
            "hidden outside a grey mask and half inside it, got {} and {half}",
            ours.get(45, 20).a
        );
    }

    /// A page nobody wrote, cut down to what an SVG and this importer
    /// both carry: shapes, paths, strokes, gradients, pictures, groups,
    /// frames, copies, text, masks, blends, faded groups and layers held
    /// to the one below, and effects. Left out: the layers that work on
    /// what is under them. Outlines were left out too until a faded
    /// layer's could come back (`effects_of`'s fade); let in, they found
    /// a hairline the engine itself would not outline
    /// (`chitrakar_render`'s `ridge`) and a group's effects over a layer
    /// with its own losing one of the two (`holds_a_filter`). Masks,
    /// blends, fades and holds were left out too until the importer
    /// kept the groups they need (`ImportedGroup`); let back in, they
    /// found two things the *exporter* had wrong (`isolated`, and the
    /// blend a mask's wrapper takes). Text keeps what a reader can set
    /// exactly — not a synthesized italic or bold, which the bundled face
    /// has no cut for and a reader will not fake, nor text round a closed
    /// guide, which the page wraps past the guide's start and SVG cannot.
    fn portable(seed: u64) -> Document {
        let mut doc = chitrakar_doc::fixture::page(seed);
        let page = doc.clone();
        for (id, n) in page.nodes() {
            let id = *id;
            if page.parent_of(id).is_none() {
                continue;
            }
            let closed_guide = matches!(
                &n.kind,
                NodeKind::Text(t) if matches!(
                    t.along,
                    Some(VectorShape::Ellipse { .. })
                        | Some(VectorShape::Rect { .. })
                        | Some(VectorShape::Path { closed: true, .. })
                )
            );
            let gone = n.name == "ground"
                || closed_guide
                || matches!(
                    n.kind,
                    NodeKind::Adjustment(_) | NodeKind::Filter(_) | NodeKind::Clone { .. }
                )
                || chitrakar_render::copies_a_clone(&page, id)
                || chitrakar_render::rewrites_what_is_under_it(&page, id);
            if gone {
                doc.apply(Command::SetVisible { id, visible: false })
                    .unwrap();
            }

            // An angular gradient has no SVG word, so it goes as a picture
            // of itself filling the shape and comes back a picture: a
            // different kind of layer, which is not what these audits ask
            // about. It stays a gradient here, along the line instead.
            if let NodeKind::Vector {
                shape,
                fill,
                stroke,
                gradient: Some(chitrakar_doc::Gradient::Conic { stops, .. }),
            } = &n.kind
            {
                doc.apply(Command::SetKind {
                    id,
                    kind: Box::new(NodeKind::Vector {
                        shape: shape.clone(),
                        fill: fill.clone(),
                        stroke: stroke.clone(),
                        gradient: Some(chitrakar_doc::Gradient::Linear {
                            from: [0.0, 0.0],
                            to: [1.0, 1.0],
                            stops: stops.clone(),
                            spread: Default::default(),
                        }),
                    }),
                })
                .unwrap();
            }
            // A copy of a blended layer comes back as a picture of it
            // carrying the blend itself, so effects the copy wears go
            // down by that blend rather than over it (seed 305: a copy of
            // a Hard Light brush layer, inner-shadowed, and a copy of that
            // copy). Not what these audits ask about either: the copies
            // lose their effects here, all along the chain.
            if let NodeKind::Instance { .. } = &n.kind {
                let mut chain = vec![id];
                let mut blended = false;
                let mut at = id;
                while let Ok(NodeKind::Instance { of, .. }) = page.node(at).map(|n| &n.kind) {
                    at = *of;
                    if chain.contains(&at) {
                        break;
                    }
                    chain.push(at);
                }
                let mut stack = vec![at];
                while let Some(k) = stack.pop() {
                    if let Ok(node) = page.node(k) {
                        blended |= node.blend != chitrakar_doc::BlendMode::Normal;
                    }
                    stack.extend(page.children_of(k).map(|c| c.to_vec()).unwrap_or_default());
                }
                if blended {
                    for k in chain {
                        if page.node(k).is_ok_and(|n| !n.effects.is_empty()) {
                            doc.apply(Command::SetEffects {
                                id: k,
                                effects: Vec::new(),
                            })
                            .unwrap();
                        }
                    }
                }
            }
            if let NodeKind::Text(t) = &n.kind {
                let mut t = t.clone();
                t.italic = false;
                t.bold = false;
                for r in &mut t.runs {
                    r.italic = None;
                    r.bold = None;
                }
                doc.apply(Command::SetKind {
                    id,
                    kind: Box::new(NodeKind::Text(t)),
                })
                .unwrap();
            }
        }
        doc
    }

    /// The page exported, and the export brought back in the way
    /// `Session::place_svg` brings a file in: pictures pooled, and put
    /// back among the shapes where each one was.
    fn round_trip(doc: &Document) -> Document {
        let svg = crate::export_svg(doc).unwrap();
        brought_in(&svg, doc.meta.width, doc.meta.height)
    }

    /// A pattern whose tile is a picture, in the box's own units — what
    /// an exported angular gradient is, and how a texture from another
    /// editor often comes. usvg leaves a box-unit pattern's contents in a
    /// group whose scale they are never told about; paths and text were
    /// put right for it and a picture was not, so it came in a unit square
    /// at the tile's corner and the shape it filled came in clear.
    #[test]
    fn a_picture_tiling_a_shape_in_its_boxs_units_comes_in() {
        let red = crate::encode_png(4, 4, &[255, 0, 0, 255].repeat(16)).unwrap();
        let b64 = crate::svg::base64_for_tests(&red);
        for (what, units, size) in [
            (
                "the box's units",
                r#"patternContentUnits="objectBoundingBox" width="1" height="1""#,
                r#"width="1" height="1""#,
            ),
            (
                "the page's",
                r#"patternUnits="userSpaceOnUse" width="20" height="10""#,
                r#"width="20" height="10""#,
            ),
        ] {
            let svg = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="30"><defs><pattern id="p" {units}><image {size} preserveAspectRatio="none" href="data:image/png;base64,{b64}"/></pattern></defs><rect x="5" y="5" width="20" height="10" fill="url(#p)"/></svg>"#
            );
            let page = chitrakar_render::render(&brought_in(&svg, 40, 30)).unwrap();
            for (x, y) in [(6, 6), (15, 10), (24, 14)] {
                assert_eq!(
                    page.get(x, y).to_srgb8(),
                    [255, 0, 0, 255],
                    "in {what}, ({x}, {y}) is the tile's red"
                );
            }
            assert_eq!(page.get(30, 20).a, 0.0, "and past the shape, nothing");
        }
    }

    /// An SVG file brought in the way `Session::place_svg` brings one in,
    /// onto a page of the given size.
    fn brought_in(svg: &str, width: u32, height: u32) -> Document {
        let imported = import_svg(svg.as_bytes()).unwrap();
        let mut out = Document::new(width, height, chitrakar_color::ColorMode::Rgb);
        let (root, first) = (out.root(), out.peek_next_id());
        let cmds = imported.into_commands(&mut out, root, 0, first);
        out.apply(Command::Batch(cmds)).unwrap();
        out
    }

    /// A picture the file carries that cannot be read is said to be left
    /// out, not dropped without a word.
    #[test]
    fn a_picture_that_cannot_be_read_is_said() {
        let png = crate::encode_png(4, 4, &[200u8; 64]).unwrap();
        let cut = crate::svg::base64_for_tests(&png[..png.len() - 30]);
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20"><rect width="5" height="5"/><image width="10" height="10" href="data:image/png;base64,{cut}"/></svg>"#
        );
        let imported = import_svg(svg.as_bytes()).unwrap();
        assert_eq!(imported.images.len(), 0);
        assert!(
            imported
                .notes
                .iter()
                .any(|n| n.contains("could not be read")),
            "{:?}",
            imported.notes
        );
    }

    /// A GIF the file carries, and a picture it links to beside it, are
    /// said to be left out too: both went without a word.
    #[test]
    fn a_gif_and_a_linked_picture_are_said() {
        // The smallest GIF there is: one pixel.
        let gif = crate::svg::base64_for_tests(&[
            0x47, 0x49, 0x46, 0x38, 0x39, 0x61, 1, 0, 1, 0, 0x80, 0, 0, 0, 0, 0, 255, 255, 255,
            0x21, 0xf9, 4, 1, 0, 0, 0, 0, 0x2c, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, 0x44, 1, 0, 0x3b,
        ]);
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20"><image width="10" height="10" href="data:image/gif;base64,{gif}"/><image width="10" height="10" href="beside.png"/></svg>"#
        );
        let imported = import_svg(svg.as_bytes()).unwrap();
        assert_eq!(imported.images.len(), 0);
        assert!(
            imported.notes.iter().any(|n| n.contains("of a kind")),
            "{:?}",
            imported.notes
        );
        assert!(
            imported.notes.iter().any(|n| n.contains("links to")),
            "{:?}",
            imported.notes
        );
    }

    /// A style sheet of fifty thousand short rules is refused in words
    /// rather than read for half a minute; one carrying a face as a data
    /// address, long with few declarations, is read.
    #[test]
    fn a_huge_style_sheet_is_said_to_be_past_reading() {
        let rules: String = (0..50_000)
            .map(|i| format!(".c{i}{{fill:#123456}}"))
            .collect();
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><style>{rules}</style><rect class="c1" width="5" height="5"/></svg>"#
        );
        let said = past_reason(svg.as_bytes()).expect("refused");
        assert!(said.contains("style sheets"), "{said}");
        let face = "A".repeat(2_000_000);
        let carried = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><style>@font-face{{font-family:"F";src:url(data:font/ttf;base64,{face}) format("truetype")}}</style><rect width="5" height="5"/></svg>"#
        );
        assert!(past_reason(carried.as_bytes()).is_none());

        // The same work spread over many sheets: fifty of a thousand rules
        // read in half a second, and are read; twenty thousand of one rule
        // each are sorted again after every one, and are not.
        let sheets = |count: usize, each: usize| {
            let body: String = (0..count)
                .map(|s| {
                    let rules: String = (0..each)
                        .map(|r| format!(".c{s}_{r}{{fill:#123456}}"))
                        .collect();
                    format!("<style>{rules}</style>")
                })
                .collect();
            format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10">{body}<rect class="c0_1" width="5" height="5"/></svg>"#
            )
        };
        assert!(
            past_reason(sheets(50, 1000).as_bytes()).is_none(),
            "fifty sheets"
        );
        assert!(
            past_reason(sheets(20_000, 1).as_bytes()).is_some(),
            "twenty thousand sheets"
        );
    }

    /// A pattern whose tile is not a whole number of pixels shows no seams:
    /// a tile wholly covered stays wholly covered. Seen at 200/53, a
    /// six-unit tile is 22.6 pixels, and was drawn into 23 with its last
    /// column part clear, a grid of lines at two-thirds alpha.
    #[test]
    fn a_pattern_of_part_pixels_has_no_seams() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="200" viewBox="0 0 53 53"><defs><pattern id="p" patternUnits="userSpaceOnUse" width="6" height="6"><rect width="6" height="6" fill="#1a5fb4"/></pattern></defs><rect width="53" height="53" fill="url(#p)"/></svg>"##;
        let doc = brought_in(svg, 200, 200);
        let px = chitrakar_render::render(&doc).unwrap();
        // Inside the page by a pixel, where the shape's own edge is not.
        let thin = (1..199)
            .flat_map(|y| (1..199).map(move |x| (x, y)))
            .filter(|&(x, y)| px.pixels[(y * 200 + x) as usize].a < 0.99)
            .count();
        assert_eq!(thin, 0, "pixels short of opaque inside the pattern");
    }

    /// A `<use>` of a `<symbol>` is cut by the symbol's viewport where the
    /// `<use>` puts it: moved, scaled or placed by Illustrator's matrix,
    /// the whole circle shows. The viewport was laid without the use's
    /// own transform, so a moved symbol showed a corner and Illustrator's
    /// instances nothing.
    #[test]
    fn a_symbol_used_is_cut_where_it_is_put() {
        let covered = |svg: &str, w: u32, h: u32| {
            let doc = brought_in(svg, w, h);
            let px = chitrakar_render::render(&doc).unwrap();
            px.pixels.iter().filter(|p| p.a > 0.5).count()
        };
        let head = r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="200" height="200">"#;
        let circle = r#"<symbol id="B" viewBox="0 0 40 40"><circle cx="20" cy="20" r="20" fill="red"/></symbol>"#;
        let area = std::f32::consts::PI * 400.0;
        let moved = covered(
            &format!(
                r##"{head}{circle}<use xlink:href="#B" width="40" height="40" transform="translate(25 25)"/></svg>"##
            ),
            200,
            200,
        );
        assert!((moved as f32 - area).abs() < 40.0, "moved: {moved}");
        let scaled = covered(
            &format!(
                r##"{head}{circle}<use xlink:href="#B" width="40" height="40" transform="scale(1.5)"/></svg>"##
            ),
            200,
            200,
        );
        assert!(
            (scaled as f32 - area * 2.25).abs() < 80.0,
            "scaled: {scaled}"
        );
        // Illustrator's own form: the viewBox about the middle, the use
        // offset by half and placed by a matrix.
        let illustrator = covered(
            &format!(
                r##"{head}<symbol id="B" viewBox="-20 -20 40 40"><circle r="20" fill="red"/></symbol><use xlink:href="#B" width="40" height="40" x="-20" y="-20" transform="matrix(1 0 0 1 45 45)" style="overflow:visible;"/></svg>"##
            ),
            200,
            200,
        );
        assert!(
            (illustrator as f32 - area).abs() < 40.0,
            "Illustrator's: {illustrator}"
        );
        // Still cut by the viewport: a circle reaching past it is not
        // shown past it.
        let cut = covered(
            &format!(
                r##"{head}<symbol id="B" viewBox="0 0 40 40"><circle cx="40" cy="40" r="20" fill="red"/></symbol><use xlink:href="#B" width="40" height="40" transform="translate(25 25)"/></svg>"##
            ),
            200,
            200,
        );
        assert!(
            (cut as f32 - area / 4.0).abs() < 30.0,
            "cut to a quarter: {cut}"
        );
    }

    /// One blended layer inside an isolated group blends with nothing but
    /// what the group holds: flattened, it reached the backdrop.
    #[test]
    fn a_lone_blend_in_an_isolated_group_stays_inside() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="40">
             <rect width="40" height="40" fill="#3366cc"/>
             <g style="isolation:isolate">
               <rect x="10" y="10" width="20" height="20" fill="#ffa500" style="mix-blend-mode:multiply"/>
             </g>
           </svg>"##;
        let doc = brought_in(svg, 40, 40);
        let px = chitrakar_render::render(&doc)
            .unwrap()
            .get(20, 20)
            .to_srgb8();
        assert!(
            px[0] > 240 && px[1] > 150 && px[2] < 20,
            "orange, not multiplied: {px:?}"
        );
    }

    /// draw.io's warning to readers that cannot show its labels is left
    /// out; a label of other words that says it among them is kept.
    #[test]
    fn drawios_warning_is_left_out() {
        let svg = br##"<svg><text x="10">Our note: Text is not SVG - cannot display, said draw.io</text><switch><g requiredFeatures="x"/><a xlink:href="y"><text text-anchor="middle" x="50%" y="100%">Text is not SVG - cannot display</text></a></switch></svg>"##;
        let out = String::from_utf8(without_drawio_warning(svg).unwrap()).unwrap();
        assert_eq!(
            out,
            r##"<svg><text x="10">Our note: Text is not SVG - cannot display, said draw.io</text><switch><g requiredFeatures="x"/><a xlink:href="y"></a></switch></svg>"##
        );
        assert!(without_drawio_warning(b"<svg><text>Hello</text></svg>").is_none());
        // A label of its own that ends in the phrase after a tspan is kept.
        let label = br#"<svg><text><tspan font-weight="bold">Note: </tspan>Text is not SVG - cannot display</text></svg>"#;
        assert!(without_drawio_warning(label).is_none());
    }

    /// A shape wholly inside a group's rectangular clip wears no mask; one
    /// crossing its edge still does.
    #[test]
    fn a_shape_inside_its_clip_wears_none() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100">
             <defs><clipPath id="c"><rect x="10" y="10" width="80" height="80"/></clipPath></defs>
             <g clip-path="url(#c)">
               <rect x="20" y="20" width="10" height="10" fill="#cc0000"/>
               <rect x="80" y="20" width="30" height="10" fill="#0000cc"/>
             </g>
           </svg>"##;
        let doc = brought_in(svg, 100, 100);
        let masks: Vec<bool> = doc
            .nodes()
            .filter(|(_, n)| matches!(n.kind, chitrakar_doc::NodeKind::Vector { .. }))
            .map(|(_, n)| n.mask.is_some())
            .collect();
        assert_eq!(masks.iter().filter(|m| **m).count(), 1, "{masks:?}");
        assert_eq!(masks.len(), 2);
    }

    /// A page exported and brought back in covers what it covered.
    ///
    /// The exporter and the importer had each been asked about files
    /// somebody wrote, and never about each other. Asked of four hundred
    /// pages nobody wrote, cut down to what both carry (`portable`), a
    /// third came back wrong, and all of it was placement: a clip path's
    /// region came in where the group it cut would stand with no
    /// placement at all, since usvg leaves a clip's outlines in the space
    /// of the group that refers to it — every frame in a moved group came
    /// back cut to a rectangle at the page's corner; text came in the same
    /// way, usvg's outlines of it carrying none of the text's placement;
    /// and the export itself put a space after every line of text (a
    /// newline between tspans, under `xml:space="preserve"`), wrote its
    /// guide where a reader reads it differently from the page, anchored
    /// text on a guide that the page does not, and left underline and
    /// strike-through to each reader's own idea of them.
    #[test]
    fn a_page_exported_and_brought_back_covers_what_it_covered() {
        let mut touched = 0usize;
        for seed in 0..400u64 {
            let page = portable(seed);
            let before = chitrakar_render::render(&page).unwrap();
            let after = chitrakar_render::render(&round_trip(&page)).unwrap();
            let (mut bad, mut worst, mut at) = (0usize, 0.0f32, 0usize);
            for (i, (p, q)) in before.pixels.iter().zip(&after.pixels).enumerate() {
                let d = (p.a - q.a).abs();
                if d > 0.5 {
                    bad += 1;
                }
                if d > worst {
                    worst = d;
                    at = i;
                }
            }
            let w = page.meta.width as usize;
            assert!(
                bad <= 10,
                "seed {seed}: {bad} pixels are covered differently by more than half, \
                 the worst by {worst:.3} at ({}, {})",
                at % w,
                at / w
            );
            touched += (bad > 0) as usize;
        }
        assert!(
            touched <= 16,
            "{touched} pages came back different somewhere"
        );
    }

    /// A clip or a mask on a group that is placed lands where the group
    /// is, and a clip path's own transform goes inside that.
    #[test]
    fn a_clip_on_a_placed_group_lands_where_the_group_is() {
        let region = |svg: &[u8]| -> Vec<[f32; 2]> {
            let imported = import_svg(svg).unwrap();
            match &imported.shapes[0].mask {
                Some(chitrakar_doc::Mask {
                    kind:
                        chitrakar_doc::MaskKind::Vector {
                            shape: VectorShape::Path { points, .. },
                            ..
                        },
                    ..
                }) => points.clone(),
                other => panic!("a region: {other:?}"),
            }
        };
        let square = |x: f32, y: f32| vec![[x, y], [x + 5.0, y], [x + 5.0, y + 5.0], [x, y + 5.0]];
        assert_eq!(
            region(br#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="40"><defs><clipPath id="c"><rect width="5" height="5"/></clipPath></defs><g transform="translate(10 10)" clip-path="url(#c)"><rect width="20" height="20" fill="red"/></g></svg>"#),
            square(10.0, 10.0),
            "a clip on a moved group"
        );
        assert_eq!(
            region(br#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="40"><defs><clipPath id="c" transform="translate(2 0)"><rect width="5" height="5"/></clipPath></defs><g transform="translate(10 10)" clip-path="url(#c)"><rect width="20" height="20" fill="red"/></g></svg>"#),
            square(12.0, 10.0),
            "with a transform of its own inside the group's"
        );
        assert_eq!(
            region(br#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="40"><defs><mask id="m"><rect width="5" height="5" fill="white"/></mask></defs><g transform="translate(10 10)" mask="url(#m)"><rect width="20" height="20" fill="red"/></g></svg>"#),
            square(10.0, 10.0),
            "and a mask the same"
        );
    }

    /// A stroke painted with a pattern comes in as the pattern seen
    /// through the stroke's outline — it came in as nothing — and the
    /// fill under it stays the shape it was.
    #[test]
    fn a_pattern_stroke_comes_in_as_its_pattern() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="80" height="60" viewBox="0 0 80 60"><defs><pattern id="p" width="4" height="4" patternUnits="userSpaceOnUse"><rect width="4" height="4" fill="#ff0000"/></pattern></defs><rect x="10" y="10" width="60" height="40" fill="#0000ff" stroke="url(#p)" stroke-width="6"/></svg>"##;
        let doc = brought_in(svg, 80, 60);
        let ours = chitrakar_render::render(&doc).unwrap();
        let edge = ours.get(10, 30).to_srgb8();
        assert!(
            edge[0] > 200 && edge[2] < 60,
            "the stroke is the pattern's red: {edge:?}"
        );
        let inside = ours.get(40, 30).to_srgb8();
        assert!(
            inside[2] > 200 && inside[0] < 60,
            "and the fill is still blue: {inside:?}"
        );
        assert!(
            ours.get(3, 30).a < 0.05,
            "and nothing past the pen: {:?}",
            ours.get(3, 30)
        );
    }

    /// A stroke painted with a gradient comes in as its outline filled
    /// with the gradient, red at one side and blue at the other — it came
    /// in as the gradient's first colour, flat. (A line with no height has
    /// no box for a box-relative gradient, which then draws nothing, as
    /// the format says; a rectangle has one.)
    #[test]
    fn a_gradient_stroke_comes_in_as_its_gradient() {
        for units in ["objectBoundingBox", "userSpaceOnUse"] {
            let (x1, x2) = if units == "userSpaceOnUse" {
                ("10", "70")
            } else {
                ("0", "1")
            };
            let svg = format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="80" height="60" viewBox="0 0 80 60"><defs><linearGradient id="g" gradientUnits="{units}" x1="{x1}" y1="0" x2="{x2}" y2="0"><stop offset="0" stop-color="#ff0000"/><stop offset="1" stop-color="#0000ff"/></linearGradient></defs><rect x="10" y="20" width="60" height="20" stroke="url(#g)" stroke-width="6" fill="none"/></svg>"##
            );
            let doc = brought_in(&svg, 80, 60);
            let ours = chitrakar_render::render(&doc).unwrap();
            // The rect's left and right sides, down their middles.
            let (left, right) = (ours.get(10, 30).to_srgb8(), ours.get(69, 30).to_srgb8());
            assert!(
                left[0] > 200 && left[2] < 90,
                "{units}: red at the start {left:?}"
            );
            assert!(
                right[2] > 200 && right[0] < 90,
                "{units}: blue at the end {right:?}"
            );
            assert!(
                ours.get(40, 30).a < 0.05 && ours.get(40, 20).a > 0.95,
                "{units}: as wide as the pen"
            );
        }
    }

    /// An SVG embedded as an image lands where the image stands, at the
    /// image's size: it came in at the page's corner at its own.
    #[test]
    fn an_svg_inside_an_image_lands_where_the_image_stands() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="80" height="60" viewBox="0 0 80 60"><g transform="translate(4 2)"><image x="20" y="10" width="40" height="40" href="data:image/svg+xml;base64,PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHdpZHRoPSIyMCIgaGVpZ2h0PSIyMCI+PHJlY3Qgd2lkdGg9IjIwIiBoZWlnaHQ9IjIwIiBmaWxsPSIjZmYwMDAwIi8+PC9zdmc+"/></g></svg>"##;
        let doc = brought_in(svg, 80, 60);
        let ours = chitrakar_render::render(&doc).unwrap();
        // Its box: 24..64 across, 12..52 down.
        for (x, y) in [(26, 14), (44, 32), (62, 50)] {
            assert!(
                ours.get(x, y).a > 0.95,
                "inside it at ({x}, {y}): {:?}",
                ours.get(x, y)
            );
        }
        for (x, y) in [(5, 5), (22, 32), (66, 32), (44, 56)] {
            assert!(
                ours.get(x, y).a < 0.05,
                "and nothing outside at ({x}, {y}): {:?}",
                ours.get(x, y)
            );
        }
    }

    /// A line in one carried face with a word in another comes back with
    /// each in its own: the reader shaped the line's face over the whole
    /// line, and a fallback covering all of it (the bundled face covers
    /// Hebrew and Latin alike) was set in place of every glyph, the first
    /// face's own included.
    #[test]
    fn each_run_keeps_its_carried_face_on_a_line_of_two() {
        let serif = include_bytes!("../../../app/public/fonts/DejaVuSerif.ttf");
        let sans = include_bytes!("../../../core/render/assets/DejaVuSans.ttf");
        let sheet = format!(
            r#"@font-face{{font-family:"Serif X";src:url(data:font/ttf;base64,{}) format("truetype")}}@font-face{{font-family:"Sans Y";src:url(data:font/ttf;base64,{}) format("truetype")}}"#,
            crate::svg::base64_for_tests(serif),
            crate::svg::base64_for_tests(sans)
        );
        let first = |body: &str| {
            let svg = format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="400" height="80"><style>{sheet}</style><text x="0" y="50" font-family="Serif X" font-size="40">{body}</text></svg>"##
            );
            let got = import_svg(svg.as_bytes()).unwrap();
            match &got.shapes[0].kind {
                chitrakar_doc::NodeKind::Vector {
                    shape: chitrakar_doc::VectorShape::Path { points, .. },
                    ..
                } => points.clone(),
                other => panic!("{other:?}"),
            }
        };
        let alone = first("Wave");
        // Asked for by the shorthand as well as by the property.
        let shorthand = first(r#"Wave <tspan style="font: 40px 'Sans Y'">שלום</tspan>"#);
        assert_eq!(
            alone, shorthand,
            "the W is the serif's W beside a shorthand"
        );
        let beside = first(r#"Wave <tspan font-family="Sans Y">שלום</tspan>"#);
        assert_eq!(alone.len(), beside.len(), "the W is the serif's W");
        assert!(
            alone
                .iter()
                .zip(&beside)
                .all(|(a, b)| (a[0] - b[0]).abs() < 0.01 && (a[1] - b[1]).abs() < 0.01),
            "the W is the serif's W"
        );
    }

    /// A face the file carries that no text asks for is no reason to
    /// leave a letter without a face: a span's Hebrew came out as boxes
    /// because a face carried for nothing had it.
    #[test]
    fn a_face_carried_for_nothing_takes_no_letters_away() {
        let serif = include_bytes!("../../../app/public/fonts/DejaVuSerif.ttf");
        let sans = include_bytes!("../../../core/render/assets/DejaVuSans.ttf");
        let rule = |name: &str, bytes: &[u8]| {
            format!(
                r#"@font-face{{font-family:"{name}";src:url(data:font/ttf;base64,{}) format("truetype")}}"#,
                crate::svg::base64_for_tests(bytes)
            )
        };
        let last = |sheet: String| {
            let svg = format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="400" height="80"><style>{sheet}</style><text x="0" y="50" font-family="Serif X" font-size="40">Wave שלום</text></svg>"##
            );
            let got = import_svg(svg.as_bytes()).unwrap();
            match &got.shapes.last().unwrap().kind {
                chitrakar_doc::NodeKind::Vector {
                    shape: chitrakar_doc::VectorShape::Path { points, .. },
                    ..
                } => points.clone(),
                other => panic!("{other:?}"),
            }
        };
        let alone = last(rule("Serif X", serif));
        let beside = last(format!(
            "{}{}",
            rule("Serif X", serif),
            rule("Unused Y", sans)
        ));
        assert_eq!(
            alone, beside,
            "the Hebrew is set as it was without the unused face"
        );
    }

    /// How far across text set in a carried face runs, in each of these
    /// files: the furthest point of any of its outlines, and how many
    /// outlines there are.
    fn set_in(sheet: &str, text: &str) -> (f32, usize) {
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="900" height="80"><style>{sheet}</style>{text}</svg>"#
        );
        let got = import_svg(svg.as_bytes()).unwrap();
        let mut far = (0.0f32, 0);
        for n in &got.shapes {
            if let chitrakar_doc::NodeKind::Vector {
                shape:
                    chitrakar_doc::VectorShape::Path {
                        points, subpaths, ..
                    },
                ..
            } = &n.kind
            {
                far.1 += 1 + subpaths.len();
                for p in points.iter().chain(subpaths.iter().flat_map(|r| &r.points)) {
                    far.0 = far
                        .0
                        .max(n.transform.a * p[0] + n.transform.c * p[1] + n.transform.e);
                }
            }
        }
        far
    }

    fn rule(name: &str, more: &str, face: &[u8]) -> String {
        format!(
            r#"@font-face{{font-family:"{name}";{more}src:url(data:font/ttf;base64,{}) format("truetype")}}"#,
            crate::svg::base64_for_tests(face)
        )
    }

    /// A face carried once for the regular and again for the bold, each cut
    /// to its own letters, sets each text in its own: the first was used
    /// for both, and the letters it did not hold were gone.
    #[test]
    fn two_cuts_of_a_carried_face_each_set_their_own_text() {
        let serif = include_bytes!("../../../app/public/fonts/DejaVuSerif.ttf");
        let cut = |text: &str| {
            let asked = chitrakar_render::text::glyphs_a_reader_may_ask(serif, text);
            crate::subset::subset_ttf_for_web(serif, &asked).unwrap()
        };
        let sheet =
            rule("Two", "", &cut("Sale")) + &rule("Two", "font-weight:bold;", &cut("Weekend"));
        let words = r#"<text y="50" font-size="40" font-family="Two">Sale</text><text y="50" font-size="40" font-family="Two" font-weight="bold">Weekend</text>"#;
        let whole = rule("Two", "", serif);
        assert_eq!(set_in(&sheet, words), set_in(&whole, words));
    }

    /// One family carried as two faces, each with letters of its own, as a
    /// web font's are, sets each letter in the one that has it: only the
    /// first was used, and the rest came in as nothing.
    #[test]
    fn a_family_carried_in_parts_sets_every_letter() {
        let serif = include_bytes!("../../../app/public/fonts/DejaVuSerif.ttf");
        use chitrakar_render::text::characters_lacking;
        let mono = include_bytes!("../../../app/public/fonts/DejaVuSansMono.ttf");
        // Every letter of the face but one: against a face of that one.
        let one = characters_lacking(FACE, mono, 0)[..1].to_vec();
        let small = crate::subset::answering_only(FACE, one).unwrap();
        let all = characters_lacking(serif, &small, 0);
        let cut = |text: &str| {
            let asked = all
                .iter()
                .filter(|(c, _)| char::from_u32(*c).is_some_and(|c| text.contains(c)));
            crate::subset::answering_only(serif, asked.copied().collect()).unwrap()
        };
        let sheet = rule("Parts", "", &cut("Latin only")) + &rule("Parts", "", &cut("жито"));
        let whole = rule("Parts", "", serif);
        for said in ["Latin only", "жито", "Latin жито"] {
            let words = format!(r#"<text y="50" font-size="40" font-family="Parts">{said}</text>"#);
            assert_eq!(set_in(&sheet, &words), set_in(&whole, &words), "{said}");
        }
    }

    /// What a line's face lacks comes from the next family its text lists,
    /// and then from the bundled face, letter by letter; and a letter that
    /// none of them has takes no other with it.
    #[test]
    fn a_missing_letter_takes_no_other_with_it() {
        use chitrakar_render::text::{characters_lacking, face_has_char};
        let serif = include_bytes!("../../../app/public/fonts/DejaVuSerif.ttf");
        let mono = include_bytes!("../../../app/public/fonts/DejaVuSansMono.ttf");
        let one = characters_lacking(FACE, mono, 0)[..1].to_vec();
        let small = crate::subset::answering_only(FACE, one).unwrap();
        let all = characters_lacking(serif, &small, 0);
        let cut = |text: &str| {
            let asked = all
                .iter()
                .filter(|(c, _)| char::from_u32(*c).is_some_and(|c| text.contains(c)));
            crate::subset::answering_only(serif, asked.copied().collect()).unwrap()
        };
        let sheet = rule("A", "", &cut("Latin ")) + &rule("B", "", &cut("жито"));
        let whole = rule("A", "", serif);
        let line = |family: &str, said: &str| {
            format!(r#"<text y="50" font-size="40" font-family="{family}">{said}</text>"#)
        };
        // The next family's, where it is listed.
        assert_eq!(
            set_in(&sheet, &line("A, B", "Latin жито")),
            set_in(&whole, &line("A", "Latin жито"))
        );
        // Where it is not, the bundled one's, though other text asks for B.
        let beside = r#"<text y="90" font-size="40" font-family="B">ж</text>"#;
        let two = set_in(&sheet, &(line("A", "Latin жито") + beside)).1;
        let alone = set_in(&sheet, &line("A", "Latin")).1 + set_in(&sheet, beside).1;
        assert!(two > alone + 3, "{two} outlines against {alone}");
        // An ideograph ahead of them, which nothing here has.
        assert!(!face_has_char(FACE, 0, '日'));
        assert_eq!(
            set_in(&sheet, &line("A, B", "日Latin жито")).1,
            set_in(&whole, &line("A", "日Latin жито")).1
        );
    }

    /// A letter carried faces lack is set on every line that has it, also
    /// where some text asks for the bundled face by name: the face cut
    /// down for the first line was taken for one the file carries, and
    /// the second line lost its own.
    #[test]
    fn every_line_keeps_the_letter_its_face_lacks() {
        let mono = include_bytes!("../../../app/public/fonts/DejaVuSansMono.ttf");
        let serif = include_bytes!("../../../app/public/fonts/DejaVuSerif.ttf");
        let c = chitrakar_render::text::characters_lacking(FACE, mono, 0)
            .iter()
            .filter_map(|(c, _)| char::from_u32(*c))
            .find(|c| {
                c.is_alphabetic()
                    && chitrakar_render::text::stands_alone(*c)
                    && !chitrakar_render::text::face_has_char(serif, 0, *c)
            })
            .unwrap();
        let sheet = rule("One", "", mono) + &rule("Two", "", serif);
        let line = |y: u32, family: &str| {
            format!(r#"<text y="{y}" font-size="20" font-family="{family}">ii{c}ii</text>"#)
        };
        let alone = |family: &str| set_in(&sheet, &line(20, family)).1;
        let default = r#"<text y="70" font-size="20" font-family="DejaVu Sans">l</text>"#;
        let all = [line(20, "One"), line(40, "One"), line(60, "Two")].concat() + default;
        assert_eq!(
            set_in(&sheet, &all).1,
            alone("One") * 2 + alone("Two") + set_in(&sheet, default).1
        );
        // And with its letters set apart, where it was a box.
        let apart = line(20, "One").replace("<text ", "<text letter-spacing=\"2\" ");
        assert_eq!(set_in(&sheet, &apart).1, alone("One"));
        // And only its own text is set so for a letter it lacks: another
        // face's "ffi" is joined as it is with no such face there.
        let joined = |sheet: &str| {
            let text = r#"<text y="50" font-size="20" font-family="Two">office</text><text y="20" font-size="9" font-family="Cut">Ti</text>"#;
            set_in(sheet, text).0
        };
        let beside_it = format!(
            "{sheet}{}",
            rule("Cut", "", &{
                let asked = chitrakar_render::text::glyphs_a_reader_may_ask(FACE, "Ti ");
                crate::subset::subset_ttf_for_web(FACE, &asked).unwrap()
            })
        );
        assert_eq!(joined(&sheet), joined(&beside_it));
        // Nor is it one beside letters its own face joins, and the next does
        // not have.
        let beside = format!(r#"<text y="50" font-size="20" font-family="Two">office {c}</text>"#);
        let with = set_in(&sheet, &beside).1;
        let of = |said: &str| {
            set_in(
                &sheet,
                &format!(r#"<text y="50" font-size="20" font-family="{said}</text>"#),
            )
            .1
        };
        assert_eq!(
            with,
            of(r#"Two" letter-spacing="0.01">office"#) + of(&format!(r#"DejaVu Sans">{c}"#))
        );
    }

    /// A family's name is the same however it is capitalled, and a letter
    /// its face lacks is the only one set in another.
    #[test]
    fn a_carried_face_is_found_in_any_case_and_kept_for_what_it_has() {
        let mono = include_bytes!("../../../app/public/fonts/DejaVuSansMono.ttf");
        let text = |family: &str, said: &str| {
            format!(r#"<text y="50" font-size="40" font-family="{family}">{said}</text>"#)
        };
        let sheet = rule("Fixed Face", "", mono);
        let (own, _) = set_in(&sheet, &text("Fixed Face", "iiiiiiiiii"));
        let (other, _) = set_in(&sheet, &text("fixed face", "iiiiiiiiii"));
        let (bundled, _) = set_in(&sheet, &text("Nothing", "iiiiiiiiii"));
        assert!(own > bundled * 1.5, "{own} against {bundled}");
        assert_eq!(own, other);
        // A character the monospaced face has no glyph for and the bundled
        // one has.
        let lacks = chitrakar_render::text::characters_lacking(FACE, mono, 0);
        let c = lacks
            .iter()
            .filter_map(|(c, _)| char::from_u32(*c))
            .find(|c| c.is_alphabetic())
            .unwrap();
        let (with, n) = set_in(&sheet, &text("Fixed Face", &format!("{c}iiiiiiiiii")));
        assert!(with > own, "{c}: {with} against {own}");
        assert!(
            n > set_in(&sheet, &text("Fixed Face", " iiiiiiiiii")).1,
            "{c} is drawn"
        );
    }

    /// A carried face with a letter of no contours and bytes left over is
    /// read: it stopped the engine.
    #[test]
    fn a_carried_face_with_a_hollow_letter_is_read() {
        let asked = chitrakar_render::text::glyphs_a_reader_may_ask(FACE, "Ham");
        let mut face = crate::subset::subset_ttf_for_web(FACE, &asked).unwrap();
        // The "a" said to have no contours, its outline left behind.
        let find = |face: &[u8], tag: &[u8; 4]| {
            let n = u16::from_be_bytes([face[4], face[5]]) as usize;
            (0..n)
                .map(|i| &face[12 + i * 16..28 + i * 16])
                .find(|r| &r[..4] == tag)
                .map(|r| u32::from_be_bytes([r[8], r[9], r[10], r[11]]) as usize)
                .unwrap()
        };
        let id = chitrakar_render::text::glyphs_a_reader_may_ask(FACE, "a");
        let id = *id.first().unwrap() as usize;
        let loca = find(&face, b"loca") + id * 4;
        let at = u32::from_be_bytes(face[loca..loca + 4].try_into().unwrap()) as usize;
        let at = find(&face, b"glyf") + at;
        face[at..at + 2].copy_from_slice(&[0, 0]);
        let text = r#"<text y="50" font-size="40" font-family="Hollow">Ham</text>"#;
        let (far, _) = set_in(&rule("Hollow", "", &face), text);
        assert!(far > 80.0, "the m is where it was: {far}");
    }

    #[test]
    fn a_face_rules_weight_and_lean_are_read() {
        use usvg::fontdb::Style;
        let look = |more: &str| {
            let sheet = rule("X;font-weight:900", more, b"").to_lowercase();
            let at = sheet.find("data:").unwrap()..sheet.find(") format").unwrap();
            face_look(&sheet, &at)
        };
        assert_eq!(look(""), (400, Style::Normal));
        assert_eq!(look("font-weight:bold;"), (700, Style::Normal));
        assert_eq!(look("font-weight: 100 900 ;"), (400, Style::Normal));
        assert_eq!(
            look("font-weight:500 900;font-style:oblique 10deg;"),
            (500, Style::Oblique)
        );
        assert_eq!(look("font-style:italic;"), (400, Style::Italic));
    }

    /// A face a drawing carries in its style sheet is the face its text
    /// is set in — bold text came back in the regular weight, since the
    /// reader takes no `@font-face` — and the text's outlines are named
    /// after it rather than each called "Path".
    #[test]
    fn a_carried_face_sets_the_text_and_the_text_names_its_outlines() {
        let bold = include_bytes!("../../../app/public/fonts/DejaVuSans-Bold.ttf");
        let svg = |sheet: &str| {
            format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="400" height="80"><style>{sheet}</style><text id="Title" x="0" y="50" font-family="Quill Sans" font-weight="bold" font-size="40">Hamburgefonstiv</text></svg>"##
            )
        };
        let wide = |sheet: &str| {
            let got = import_svg(svg(sheet).as_bytes()).unwrap();
            assert!(!got.shapes.is_empty(), "the text comes in");
            assert!(
                got.shapes.iter().all(|n| n.name == "Title"),
                "named after the text: {:?}",
                got.shapes
                    .iter()
                    .map(|n| n.name.clone())
                    .collect::<Vec<_>>()
            );
            got.shapes
                .iter()
                .filter_map(|n| match &n.kind {
                    chitrakar_doc::NodeKind::Vector {
                        shape: chitrakar_doc::VectorShape::Path { points, .. },
                        ..
                    } => points
                        .iter()
                        .map(|p| n.transform.a * p[0] + n.transform.c * p[1] + n.transform.e)
                        .reduce(f32::max),
                    _ => None,
                })
                .fold(0.0f32, f32::max)
        };
        let regular = wide("");
        let carried = wide(&format!(
            r#"@font-face{{font-family:"Quill Sans";font-weight:bold;src:url(data:font/ttf;base64,{}) format("truetype")}}"#,
            crate::svg::base64_for_tests(bold)
        ));
        assert!(
            carried > regular * 1.08,
            "set in the bold the file carries: {carried} against {regular} without it"
        );
        // Quoted, as other programs write it, the same.
        let quoted = wide(&format!(
            r#"@font-face{{font-family:"Quill Sans";font-weight:bold;src:url("data:font/ttf;base64,{}") format("truetype")}}"#,
            crate::svg::base64_for_tests(bold)
        ));
        assert!(
            (quoted - carried).abs() < 0.5,
            "quoted: {quoted} against {carried}"
        );
        // A collection claiming four billion fonts in twelve bytes, or a
        // face whose tables do not fit, is passed over, not handed on.
        for bytes in [
            &b"ttcf\x00\x01\x00\x00\xff\xff\xff\xff"[..],
            &b"\x00\x01\x00\x00\xff\xff\x00\x00\x00\x00\x00\x00"[..],
        ] {
            let sheet = format!(
                r#"@font-face{{font-family:X;src:url(data:font/ttf;base64,{})}}"#,
                crate::svg::base64_for_tests(bytes)
            );
            assert!(carried_faces(svg(&sheet).as_bytes()).is_empty());
            assert!(import_svg(svg(&sheet).as_bytes()).is_ok());
        }
        // Base64 as written, broken over lines and padded.
        assert_eq!(unbase64("SGVs\nbG8=").unwrap(), b"Hello");
        assert!(unbase64("not*base64").is_none());
    }

    /// Groups nested past what the reader can recurse through are refused
    /// in words; a deep but reasonable drawing still reads. A thousand
    /// nested groups ran the engine's stack out in a browser.
    /// One path of more points than there is room for is refused, and the
    /// same outline in many paths is not counted against it.
    #[test]
    fn a_path_of_too_many_points_is_refused() {
        assert_eq!(drawn_points("M0 0L1 1 2 2H3v4"), 5.0);
        assert!((drawn_points("M0 0c1.5.5-2-3 1e-3 4") - 17.0).abs() < 0.01);
        let curves = "c1 2 3 4 5 6".repeat(1_300_000);
        let svg = |body: &str| {
            format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="9" height="9">{body}</svg>"#)
        };
        let one = svg(&format!(r#"<path d="M0 0{curves}"/>"#));
        let said = past_reason(one.as_bytes()).unwrap();
        assert!(said.contains("one path"), "{said}");
        let half = &curves[..curves.len() / 2];
        let two = svg(&format!(r#"<path d="M0 0{half}"/><path d="M0 0{half}"/>"#));
        assert_eq!(past_reason(two.as_bytes()), None);
    }

    #[test]
    fn an_svg_nested_past_reading_is_refused() {
        let nest = |n: usize| {
            format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><!-- <g> --><![CDATA[<g>]]>{}<rect width="4" height="4" fill="red" data-x="a>b"/>{}</svg>"#,
                "<g>".repeat(n),
                "</g>".repeat(n)
            )
        };
        let deep = import_svg(nest(1000).as_bytes()).err().unwrap_or_default();
        assert!(deep.contains("nests"), "refused in words: {deep}");
        assert!(
            import_svg(nest(50).as_bytes()).is_ok(),
            "50 deep still reads"
        );
        assert!(
            !nested_deeper_than(nest(127).as_bytes(), MAX_NESTING),
            "the limit is not past it"
        );
        assert!(
            nested_deeper_than(nest(128).as_bytes(), MAX_NESTING),
            "and one more is"
        );
    }

    /// Text naming a face the editor does not have — Arial, a list, a
    /// generic family — is set in the bundled one. It was dropped, and a
    /// file of nothing but text was refused as holding nothing to draw.
    #[test]
    fn text_in_a_face_nobody_has_is_set_in_the_bundled_one() {
        for family in [
            "Arial",
            "Helvetica, Arial, sans-serif",
            "serif",
            "monospace",
            "NoSuchFace",
        ] {
            let svg = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="60"><text x="10" y="40" font-size="30" font-family="{family}">Hello</text></svg>"#
            );
            let got = import_svg(svg.as_bytes());
            assert!(
                got.as_ref().is_ok_and(|g| !g.shapes.is_empty()),
                "{family}: {:?}",
                got.err()
            );
        }
    }

    /// Text past what can be brought in is said so, not set: half a
    /// million letters never came in, and the page went with them.
    #[test]
    fn an_svg_of_too_much_text_is_refused_in_words() {
        let many = "word ".repeat(3000);
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="400" height="300"><text x="0" y="20" font-family="DejaVu Sans">{many}</text></svg>"#
        );
        let err = import_svg(svg.as_bytes()).err().expect("refused");
        assert!(err.contains("12000 letters"), "{err}");
    }

    /// A clip path drawn even-odd cuts its inner ring out: a box with a
    /// square taken out of it lets nothing through the square. Every
    /// ring was its own region, unioned, so the square showed — and an
    /// outside border exported and brought back lay over its own fill.
    #[test]
    fn an_even_odd_clip_cuts_its_inner_ring_out() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="40" viewBox="0 0 40 40"><defs><clipPath id="c"><path d="M0,0 L40,0 L40,40 L0,40 Z M10,10 L30,10 L30,30 L10,30 Z" clip-rule="evenodd"/></clipPath></defs><rect width="40" height="40" fill="#ff0000" clip-path="url(#c)"/></svg>"##;
        let doc = brought_in(svg, 40, 40);
        let ours = chitrakar_render::render(&doc).unwrap();
        assert!(
            ours.get(5, 5).a > 0.95,
            "the box shows: {:?}",
            ours.get(5, 5)
        );
        assert!(
            ours.get(20, 20).a < 0.05,
            "and the hole does not: {:?}",
            ours.get(20, 20)
        );
        // Nonzero, the same two rings wound the same way are the box.
        let nonzero = svg.replace(r#" clip-rule="evenodd""#, "");
        let ours = chitrakar_render::render(&brought_in(&nonzero, 40, 40)).unwrap();
        assert!(
            ours.get(20, 20).a > 0.95,
            "nonzero fills it: {:?}",
            ours.get(20, 20)
        );
        // Nonzero with the inner ring wound the other way — a compound
        // path's hole, a letter's counter — leaves the hole open. Each
        // ring was a region of its own, unioned, and the hole filled.
        let wound = nonzero.replace(
            "M10,10 L30,10 L30,30 L10,30 Z",
            "M10,10 L10,30 L30,30 L30,10 Z",
        );
        let ours = chitrakar_render::render(&brought_in(&wound, 40, 40)).unwrap();
        assert!(
            ours.get(5, 5).a > 0.95,
            "the box shows: {:?}",
            ours.get(5, 5)
        );
        assert!(
            ours.get(20, 20).a < 0.05,
            "and a hole wound against it does not: {:?}",
            ours.get(20, 20)
        );
        // The same box given twice, as another program can write one, is
        // still the box: kept as two rings each, even-odd read nothing.
        let twice = nonzero.replace("M10,10 L30,10 L30,30 L10,30 Z", "M0,0 L40,0 L40,40 L0,40 Z");
        let ours = chitrakar_render::render(&brought_in(&twice, 40, 40)).unwrap();
        assert!(
            ours.get(20, 20).a > 0.95,
            "a box given twice shows: {:?}",
            ours.get(20, 20)
        );
    }

    /// Text in a placed group comes in where the group puts it.
    #[test]
    fn text_in_a_placed_group_comes_in_where_it_stands() {
        let place = |svg: &[u8]| {
            let imported = import_svg(svg).unwrap();
            let n = &imported.shapes[0];
            (n.transform.e, n.transform.f)
        };
        assert_eq!(
            place(br#"<svg xmlns="http://www.w3.org/2000/svg" width="60" height="40"><g transform="translate(20 10)"><text font-family="DejaVu Sans" font-size="10" transform="translate(5 0)" x="0" y="10">Hi</text></g></svg>"#),
            (25.0, 10.0)
        );
    }

    /// Text that says no size is set at a browser's 16 pixels, and an em
    /// is 16: the reader's own 12 set such labels a quarter too small.
    #[test]
    fn text_with_no_size_is_a_browsers_size() {
        let imported = import_svg(
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="60"><text font-family="DejaVu Sans" x="0" y="30">Hi</text></svg>"#,
        )
        .unwrap();
        // Drawn as outlines here: its capitals stand about 0.73 of the
        // size, 11.7 at 16 and 8.8 at 12.
        let (mut top, mut foot) = (f32::MAX, f32::MIN);
        for n in &imported.shapes {
            if let NodeKind::Vector {
                shape: chitrakar_doc::VectorShape::Path { points, .. },
                ..
            } = &n.kind
            {
                for p in points {
                    let y = p[1] + n.transform.f;
                    (top, foot) = (top.min(y), foot.max(y));
                }
            }
        }
        let tall = foot - top;
        assert!((11.0..12.5).contains(&tall), "{tall}");
    }

    /// A page exported and brought back in is the colour it was.
    ///
    /// Both sides are drawn by the engine, so unlike a reader's picture
    /// nothing here is mixed in another light, and every flat pixel is
    /// held to its colour — translucent ones too. Coverage alone could
    /// not see a layer come back over another opaque one, and that is
    /// what it found: a frame standing wholly outside the frame it sits
    /// in, hidden on the page, came back whole on top of its neighbour,
    /// because two clips that do not meet were read as two clips that
    /// could not be combined (`walk`, `boolean::combine_or_nudge`).
    /// How differently a reader and the engine cover a file brought in:
    /// the pixels covered by more than half on one side and not the other.
    fn covered_otherwise(svg: &str, width: u32, height: u32) -> usize {
        let doc = brought_in(svg, width, height);
        let ours = chitrakar_render::render(&doc).unwrap();
        let tree = usvg::Tree::from_data(svg.as_bytes(), &usvg::Options::default()).unwrap();
        let mut drawn = resvg::tiny_skia::Pixmap::new(width, height).unwrap();
        resvg::render(
            &tree,
            resvg::tiny_skia::Transform::identity(),
            &mut drawn.as_mut(),
        );
        ours.pixels
            .iter()
            .zip(drawn.data().chunks(4))
            .filter(|(p, t)| (p.a - t[3] as f32 / 255.0).abs() > 0.5)
            .count()
    }

    /// An outline that winds round a small loop twice is filled there, as
    /// the nonzero rule fills it, however small the loop.
    ///
    /// Whether an outline winds anywhere twice was asked of the outline
    /// flattened eight steps a curve, and the engine draws it at twelve:
    /// a loop the drawn curve makes was not in the one asked about, so the
    /// conversion to the engine's even-odd rule thought there was nothing
    /// to convert, and the loop came in a hole (file 502 of the next four
    /// hundred files written elsewhere). It is asked of the curve as the
    /// engine flattens it now. The tracing's reach past a sliver's tip
    /// (`an_outline_with_a_spike_comes_in_by_winding`) closes this one as
    /// well; with both taken back it comes in four pixels short.
    #[test]
    fn a_small_loop_wound_twice_comes_in_filled() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="48" viewBox="0 0 64 48"><g transform="translate(-4.43 2.69)"><path d="M15.14 9.10 C8.61 30.47 37.25 31.32 34.67 13.38 h-4.99 v0.89 C63.87 5.23 10.05 19.58 34.44 26.98" fill="#ab5650" transform="scale(1.18 0.98)"/></g></svg>"##;
        let off = covered_otherwise(svg, 64, 48);
        assert!(
            off == 0,
            "{off} pixels covered otherwise than a reader covers them"
        );
    }

    /// Past ten thousand letters of text a file is said to be past what
    /// comes in, in plain words; text kept in `defs` and never used is
    /// not counted, since it draws nothing.
    #[test]
    fn a_file_of_too_many_letters_is_said_so_plainly() {
        let many = "x".repeat(10_001);
        let drawn = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><text>{many}</text></svg>"#
        );
        let said = past_reason(drawn.as_bytes()).expect("refused");
        assert!(!said.contains("  "), "{said}");
        let kept = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><defs><text id="t">{many}</text></defs><rect width="5" height="5"/></svg>"#
        );
        assert!(past_reason(kept.as_bytes()).is_none());
        // Used, it is drawn as many times as it is used.
        let few = "x".repeat(300);
        let uses: String = (0..40).map(|_| r##"<use href="#t"/>"##).collect();
        let used = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><defs><text id="t">{few}</text></defs>{uses}</svg>"#
        );
        assert!(past_reason(used.as_bytes()).is_some(), "12000 drawn");
        // Hidden, or in a symbol nobody uses, it is not.
        let hidden = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><text display="none">{many}</text><symbol id="s"><text>{many}</text></symbol><use href="#r"/><rect id="r" width="1" height="1"/></svg>"##
        );
        assert!(past_reason(hidden.as_bytes()).is_none());
        // In a clip path, it is drawn through `url()`, used or not.
        let clipped = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><clipPath id="c"><text>{many}</text></clipPath><defs><mask id="m"><text>{many}</text></mask></defs><rect clip-path="url(#c)" width="5" height="5"/></svg>"##
        );
        assert!(past_reason(clipped.as_bytes()).is_some());
        // Once for each shape it clips: nine thousand letters on two
        // shapes is eighteen thousand drawn. Unused, none.
        let nine = "x".repeat(9_000);
        let twice = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><clipPath id="c"><text>{nine}</text></clipPath><rect clip-path="url(#c)" width="5" height="5"/><rect clip-path="url(#c)" width="5" height="5"/></svg>"##
        );
        assert!(past_reason(twice.as_bytes()).is_some());
        let unused = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><clipPath id="c"><text>{many}</text></clipPath><rect width="5" height="5"/></svg>"##
        );
        assert!(past_reason(unused.as_bytes()).is_none());
        // Reached for from a style sheet, in `defs` as one usually is, or
        // from a style attribute, a group, another pattern or a `tref`:
        // each was counted as nothing, and the page held for a minute.
        let a_thousand = "x".repeat(1_000);
        let shapes: String = (0..12)
            .map(|_| r#"<rect class="r" width="5" height="5"/>"#)
            .collect();
        for (how, svg) in [
            (
                "a style sheet",
                format!(
                    r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><defs><style>.r {{ clip-path: url(#c) }}</style><clipPath id="c"><text>{a_thousand}</text></clipPath></defs>{shapes}</svg>"##
                ),
            ),
            (
                "a style attribute's marker",
                format!(
                    r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><marker id="m"><text>{a_thousand}</text></marker><polyline style="fill:none;marker-mid:url(#m)" points="0,0 1,1 2,0 3,1 4,0 5,1 6,0 7,1 8,0 9,1 10,0 11,1"/></svg>"##
                ),
            ),
            (
                "a group's marker",
                format!(
                    r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><marker id="m"><text>{a_thousand}</text></marker><g marker-mid="url(#m)"><polyline points="0,0 1,1 2,0 3,1 4,0 5,1"/><polyline points="0,0 1,1 2,0 3,1 4,0 5,1 6,0"/></g></svg>"##
                ),
            ),
            (
                "a pattern another names",
                format!(
                    r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><pattern id="p1" width="2" height="2"><text>{many}</text></pattern><pattern id="p2" href="#p1"/><rect fill="url(#p2)" width="5" height="5"/></svg>"##
                ),
            ),
            (
                "a tref",
                format!(
                    r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="10" height="10"><defs><text id="t">{many}</text></defs><text><tref xlink:href="#t"/></text></svg>"##
                ),
            ),
        ] {
            assert!(past_reason(svg.as_bytes()).is_some(), "{how} is counted");
        }
        // And not more than it is: a rule reaches what its selector picks
        // out, and a marker at an end stands once on its outline.
        let rects: String = (0..1200)
            .map(|_| r#"<rect width="1" height="1"/>"#)
            .collect();
        let once = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><style>.held {{ clip-path: url(#c) }}</style><clipPath id="c"><text>ELEVENWORDS</text></clipPath><g class="held"><rect width="5" height="5"/></g>{rects}</svg>"##
        );
        assert!(past_reason(once.as_bytes()).is_none(), "a clip used once");
        let points: String = (0..11_000).map(|i| format!("{i},{} ", i % 2)).collect();
        let ended = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><marker id="m"><text>x</text></marker><polyline marker-end="url(#m)" points="{points}"/></svg>"##
        );
        assert!(
            past_reason(ended.as_bytes()).is_none(),
            "a marker at the end"
        );
        // A chain of patterns past sixteen deep is followed to its end.
        let mut chain =
            format!(r##"<pattern id="p0" width="2" height="2"><text>{many}</text></pattern>"##);
        for k in 1..20 {
            chain.push_str(&format!(r##"<pattern id="p{k}" href="#p{}"/>"##, k - 1));
        }
        let deep = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10">{chain}<rect fill="url(#p19)" width="5" height="5"/></svg>"##
        );
        assert!(
            past_reason(deep.as_bytes()).is_some(),
            "a deep chain is counted"
        );
        // A comment in the selector is no way round the count.
        let hidden = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><style>/*x*/.r {{ clip-path: url(#c) }}</style><clipPath id="c"><text>{a_thousand}</text></clipPath>{shapes}</svg>"##
        );
        assert!(
            past_reason(hidden.as_bytes()).is_some(),
            "a commented selector"
        );
        // A rule matching groups inside groups reaches the shapes once.
        let mut nested = String::new();
        for _ in 0..6 {
            nested.push_str("<g>");
        }
        nested.push_str(&rects[..rects.len() / 2]);
        for _ in 0..6 {
            nested.push_str("</g>");
        }
        let grouped = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><style>g {{ fill: url(#p) }}</style><pattern id="p" width="2" height="2"><text>DRAFT</text></pattern>{nested}</svg>"##
        );
        assert!(
            past_reason(grouped.as_bytes()).is_none(),
            "nested groups count the shapes once"
        );
        // References past 128 deep are refused, not taken on trust.
        let mut chain = r##"<text id="u0">x</text>"##.to_string();
        for k in 1..140 {
            chain.push_str(&format!(r##"<use id="u{k}" href="#u{}"/>"##, k - 1));
        }
        let long = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><defs>{chain}</defs><use href="#u139"/></svg>"##
        );
        assert!(past_reason(long.as_bytes()).is_some(), "a chain past 128");
    }

    /// Two squares wound the same way and sharing a corner fill their
    /// overlap, whatever else the path holds: a third square far off,
    /// wound the other way, made the union of rings wound alike — asked
    /// of the whole path — say no, and the overlap came in a hole.
    #[test]
    fn a_ring_far_off_does_not_spoil_a_union_of_the_others() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="60" viewBox="0 0 500 300"><path fill="#000" fill-rule="nonzero" d="M50 50 L250 50 L250 250 L50 250 Z M50 50 L150 50 L150 150 L50 150 Z M300 180 L420 180 L420 60 L300 60 Z"/></svg>"##;
        let off = covered_otherwise(svg, 100, 60);
        assert!(
            off <= 2,
            "{off} pixels covered otherwise than a reader covers them"
        );
    }

    /// An outline with a spike in it — a line out and a curve back along
    /// very nearly the same way — still comes in by the nonzero rule.
    ///
    /// Near the spike's point the sliver between the two is thinner than
    /// the offset each edge is read inside or out at, so the last edges up
    /// to the point were dropped and the outline could not be closed; the
    /// whole path came in even-odd, with a hole wherever it wound twice
    /// (file 701, 51 pixels). The tracing takes the edge going back down
    /// the sliver's other side now, where nothing nearer closes it.
    #[test]
    fn an_outline_with_a_spike_comes_in_by_winding() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="48" viewBox="0 0 64 48"><path d="M10.19 8.34 h-2.04 v11.90 C44.38 3.81 11.48 44.40 19.07 8.38 A6.82 15.06 75.1 0 0 54.56 31.82 l11.70 12.86 q-6.85 -7.69 11.26 14.72" fill="#fee374" transform="matrix(1.14 0.18 -0.14 0.81 -4.7 -4.5)"/></svg>"##;
        let off = covered_otherwise(svg, 64, 48);
        assert!(
            off <= 2,
            "{off} pixels covered otherwise than a reader covers them"
        );
    }

    /// A group wearing effects, seen through a region, is cut after its
    /// effects, as a reader cuts it.
    ///
    /// A region distributes over a group's layers — each cut by it is the
    /// group cut by it — until the group wears an outline or a shadow: a
    /// reader cuts after the filter, so the outline ends at the region,
    /// and on each layer the region cut only what the outline grew from,
    /// which it then reached past. Every outline in a frame came back a
    /// width past the frame's edge (page 667 of the round trips). Such a
    /// group comes in inside a group of its own carrying the region.
    #[test]
    fn a_group_wearing_effects_in_a_frame_is_cut_after_its_effects() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="60" height="40" viewBox="0 0 60 40"><defs><clipPath id="f"><rect x="10" y="10" width="20" height="20"/></clipPath><filter id="o" filterUnits="userSpaceOnUse" x="0" y="0" width="60" height="40"><feComponentTransfer in="SourceAlpha" result="i"><feFuncA type="linear" slope="1000" intercept="-499.5"/></feComponentTransfer><feMorphology in="i" operator="dilate" radius="3" result="g"/><feFlood flood-color="#0000ff" flood-opacity="1"/><feComposite in2="g" operator="in" result="b"/><feMerge><feMergeNode in="b"/><feMergeNode in="SourceGraphic"/></feMerge></filter></defs><g clip-path="url(#f)"><g filter="url(#o)"><rect x="14" y="14" width="6" height="6" fill="#ff0000"/><rect x="22" y="14" width="6" height="6" fill="#ff0000"/></g></g></svg>"##;
        let doc = brought_in(svg, 60, 40);
        let ours = chitrakar_render::render(&doc).unwrap();
        // Inside the frame, the outline round the right-hand square.
        assert!(
            ours.get(29, 17).b > 0.5,
            "the outline inside the frame: {:?}",
            ours.get(29, 17)
        );
        // Past its edge, nothing: the outline would reach to 31.
        assert!(
            ours.get(30, 17).a < 0.05,
            "and none of it past the frame's edge: {:?}",
            ours.get(30, 17)
        );
    }

    #[test]
    fn a_page_exported_and_brought_back_is_the_colour_it_was() {
        for seed in 0..400u64 {
            let page = portable(seed);
            let before = chitrakar_render::render(&page).unwrap();
            let after = chitrakar_render::render(&round_trip(&page)).unwrap();
            let (w, h) = (page.meta.width as i32, page.meta.height as i32);
            let px = |x: i32, y: i32| before.get(x as u32, y as u32).to_srgb8();
            let mut off = Vec::new();
            for y in 1..h - 1 {
                for x in 1..w - 1 {
                    let c = px(x, y);
                    // Painted, and flat round about: an edge is the
                    // coverage test's to judge.
                    let flat = c[3] > 0
                        && (-1..=1).all(|j| {
                            (-1..=1).all(|i| {
                                let n = px(x + i, y + j);
                                (0..4).all(|k| n[k].abs_diff(c[k]) <= 3)
                            })
                        });
                    if !flat {
                        continue;
                    }
                    let t = after.get(x as u32, y as u32).to_srgb8();
                    // Premultiplied: what a pixel all but empty holds is
                    // rounding, and a shadow's faint tail is all such
                    // pixels.
                    let pm = |c: [u8; 4], q: usize| {
                        if q == 3 {
                            c[3] as i32
                        } else {
                            c[q] as i32 * c[3] as i32 / 255
                        }
                    };
                    if (0..4).any(|q| (pm(c, q) - pm(t, q)).abs() > 20) {
                        off.push((x, y, c, t));
                    }
                }
            }
            assert!(
                off.len() <= 2,
                "seed {seed}: {} flat pixels came back another colour, the first at \
                 ({}, {}) — {:?} before, {:?} after",
                off.len(),
                off[0].0,
                off[0].1,
                off[0].2,
                off[0].3
            );
        }
    }

    /// What is clipped by two regions that do not meet shows nothing, and
    /// does not come in.
    #[test]
    fn what_two_clips_that_do_not_meet_hide_stays_hidden() {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="40"><defs><clipPath id="a"><rect width="10" height="10"/></clipPath><clipPath id="b"><rect x="20" width="10" height="10"/></clipPath></defs><g clip-path="url(#a)"><g clip-path="url(#b)"><rect width="40" height="40" fill="red"/></g></g><rect x="30" y="30" width="5" height="5" fill="blue"/></svg>"#;
        let imported = import_svg(svg).unwrap();
        assert_eq!(imported.shapes.len(), 1, "only the blue square comes in");
        // Every other way a region comes out empty, each held to what a
        // reader draws as well: a red square that shows nowhere.
        for (svg, what) in [
            (
                r#"<defs><clipPath id="c"/></defs><g clip-path="url(#c)"><rect width="40" height="40" fill="red"/></g>"#,
                "a clip path with nothing in it",
            ),
            (
                r#"<defs><clipPath id="i"><rect x="30" width="5" height="5"/></clipPath><clipPath id="c" clip-path="url(#i)"><rect width="10" height="10"/></clipPath></defs><g clip-path="url(#c)"><rect width="40" height="40" fill="red"/></g>"#,
                "a clip path cut by a clip it does not meet",
            ),
            (
                r#"<defs><mask id="m" maskUnits="userSpaceOnUse" x="0" y="0" width="10" height="10"><rect x="20" width="10" height="10" fill="white"/></mask></defs><g mask="url(#m)"><rect width="40" height="40" fill="red"/></g>"#,
                "a mask drawn outside its own rectangle",
            ),
        ] {
            let svg = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="40">{svg}</svg>"#
            );
            let tree = usvg::Tree::from_data(svg.as_bytes(), &usvg::Options::default()).unwrap();
            let mut pix = resvg::tiny_skia::Pixmap::new(40, 40).unwrap();
            resvg::render(
                &tree,
                resvg::tiny_skia::Transform::identity(),
                &mut pix.as_mut(),
            );
            assert!(
                pix.data().chunks(4).all(|p| p[3] == 0),
                "{what}: a reader shows nothing"
            );
            assert!(
                import_svg(svg.as_bytes()).unwrap().shapes.is_empty(),
                "{what}: and nothing comes in"
            );
        }
        // And clips that do meet still show where they meet.
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="40"><defs><clipPath id="a"><rect width="10" height="10"/></clipPath><clipPath id="b"><rect x="5" width="10" height="10"/></clipPath></defs><g clip-path="url(#a)"><g clip-path="url(#b)"><rect width="40" height="40" fill="red"/></g></g></svg>"#;
        let imported = import_svg(svg).unwrap();
        let mut doc = Document::new(40, 40, ColorMode::Rgb);
        let root = doc.root();
        for (i, n) in imported.shapes.into_iter().enumerate() {
            doc.apply(Command::AddNode {
                parent: root,
                index: i,
                node: Box::new(n),
            })
            .unwrap();
        }
        let ours = chitrakar_render::render(&doc).unwrap();
        assert!(ours.get(7, 5).a > 0.99, "where both show");
        assert!(
            ours.get(2, 5).a < 0.01 && ours.get(12, 5).a < 0.01,
            "and nowhere else"
        );
    }

    /// A clip on a clip path, and a mask on a mask, narrow it where a
    /// reader narrows it — in the referring group's space, without the
    /// first one's own transform.
    #[test]
    fn a_clip_on_a_clip_path_narrows_it_as_a_reader_does() {
        for (body, what) in [
            (
                r#"<defs><clipPath id="i"><rect x="12" y="0" width="20" height="40"/></clipPath><clipPath id="c" clip-path="url(#i)" transform="translate(4 0)"><rect width="16" height="30"/></clipPath></defs><g transform="translate(2 3)" clip-path="url(#c)"><rect width="40" height="40" fill="red"/></g>"#,
                "a clip on a moved clip path",
            ),
            (
                r#"<defs><mask id="i" maskUnits="userSpaceOnUse" x="0" y="10" width="40" height="40"><rect width="40" height="40" fill="white"/></mask><mask id="m" mask="url(#i)" maskUnits="userSpaceOnUse" x="0" y="0" width="40" height="40"><rect width="20" height="30" fill="white"/></mask></defs><g transform="translate(3 2)" mask="url(#m)"><rect width="40" height="40" fill="red"/></g>"#,
                "a mask on a mask",
            ),
        ] {
            let svg = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="40">{body}</svg>"#
            );
            let tree = usvg::Tree::from_data(svg.as_bytes(), &usvg::Options::default()).unwrap();
            let mut pix = resvg::tiny_skia::Pixmap::new(40, 40).unwrap();
            resvg::render(
                &tree,
                resvg::tiny_skia::Transform::identity(),
                &mut pix.as_mut(),
            );
            let imported = import_svg(svg.as_bytes()).unwrap();
            let mut doc = Document::new(40, 40, ColorMode::Rgb);
            let root = doc.root();
            for (i, n) in imported.shapes.into_iter().enumerate() {
                doc.apply(Command::AddNode {
                    parent: root,
                    index: i,
                    node: Box::new(n),
                })
                .unwrap();
            }
            let ours = chitrakar_render::render(&doc).unwrap();
            let theirs = pix.data();
            let shown = theirs.chunks(4).filter(|p| p[3] > 127).count();
            assert!(shown > 50, "{what}: a reader shows some of it ({shown})");
            for y in 0..40u32 {
                for x in 0..40u32 {
                    let t = theirs[((y * 40 + x) * 4 + 3) as usize] as f32 / 255.0;
                    let o = ours.get(x, y).a;
                    assert!(
                        (t - o).abs() < 0.5,
                        "{what}: at ({x}, {y}) a reader covers {t:.2} and the import {o:.2}"
                    );
                }
            }
        }
    }

    /// A random number source for the files below, fixed by its seed.
    struct Dice(u64);
    impl Dice {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn f(&mut self, lo: f32, hi: f32) -> f32 {
            lo + (self.next() % 10_000) as f32 / 10_000.0 * (hi - lo)
        }
        fn pick<'a, T>(&mut self, of: &'a [T]) -> &'a T {
            &of[(self.next() % of.len() as u64) as usize]
        }
        fn one_in(&mut self, n: u64) -> bool {
            self.next().is_multiple_of(n)
        }
    }

    /// An SVG file nobody wrote, using what files written elsewhere use
    /// and this exporter never writes: every basic shape, paths with
    /// relative commands, quadratics and arcs, transforms of every kind,
    /// gradients in both unit systems with every spread and a transform
    /// of their own, dashes, joins and caps, clip paths, `use`, and a
    /// nested `svg` with a viewBox. `opaque` keeps every paint and every
    /// layer at full strength, so colour can be compared as well.
    #[derive(Clone, Copy)]
    struct Allow {
        gradients: bool,
        strokes: bool,
        dashes: bool,
        transforms: bool,
        wrappers: bool,
        curves: bool,
        many: bool,
        spread: bool,
        radial: bool,
        grad_transform: bool,
        bbox_units: bool,
        focal: bool,
    }
    const ALL: Allow = Allow {
        gradients: true,
        strokes: true,
        dashes: true,
        transforms: true,
        wrappers: true,
        curves: true,
        many: true,
        spread: true,
        radial: true,
        grad_transform: true,
        bbox_units: true,
        focal: true,
    };

    fn foreign_svg_with(seed: u64, opaque: bool, allow: Allow) -> String {
        let mut d = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let (w, h) = (64.0f32, 48.0f32);
        let colour = |d: &mut Dice| {
            format!(
                "#{:02x}{:02x}{:02x}",
                d.next() % 256,
                d.next() % 256,
                d.next() % 256
            )
        };
        let mut defs = String::new();
        let mut body = String::new();
        let mut ids = 0usize;
        let transform = |d: &mut Dice| -> String {
            if !allow.transforms {
                return String::new();
            }
            match d.next() % 7 {
                0 => format!(
                    " transform=\"translate({:.2} {:.2})\"",
                    d.f(-10.0, 10.0),
                    d.f(-10.0, 10.0)
                ),
                1 => format!(
                    " transform=\"rotate({:.1} {:.1} {:.1})\"",
                    d.f(-90.0, 90.0),
                    d.f(0.0, 64.0),
                    d.f(0.0, 48.0)
                ),
                2 => format!(
                    " transform=\"scale({:.2} {:.2})\"",
                    d.f(0.6, 1.4),
                    d.f(0.6, 1.4)
                ),
                3 => format!(" transform=\"skewX({:.1})\"", d.f(-25.0, 25.0)),
                4 => format!(
                    " transform=\"matrix({:.2} {:.2} {:.2} {:.2} {:.1} {:.1})\"",
                    d.f(0.7, 1.2),
                    d.f(-0.3, 0.3),
                    d.f(-0.3, 0.3),
                    d.f(0.7, 1.2),
                    d.f(-8.0, 8.0),
                    d.f(-8.0, 8.0)
                ),
                _ => String::new(),
            }
        };
        let paint = |d: &mut Dice, defs: &mut String, ids: &mut usize| -> String {
            if !allow.gradients {
                return colour(d);
            }
            match d.next() % 5 {
                0..=2 => colour(d),
                k => {
                    *ids += 1;
                    let id = format!("g{ids}");
                    let units = if d.one_in(2) || !allow.bbox_units {
                        "userSpaceOnUse"
                    } else {
                        "objectBoundingBox"
                    };
                    let spread = *d.pick(&["pad", "reflect", "repeat"]);
                    let spread = if allow.spread { spread } else { "pad" };
                    let gt = if d.one_in(3) && allow.grad_transform {
                        format!(" gradientTransform=\"rotate({:.1})\"", d.f(-45.0, 45.0))
                    } else {
                        String::new()
                    };
                    let (a, b) = if units == "userSpaceOnUse" {
                        (64.0, 48.0)
                    } else {
                        (1.0, 1.0)
                    };
                    let stops: String = (0..2 + d.next() % 2)
                        .map(|n| {
                            format!(
                                "<stop offset=\"{:.2}\" stop-color=\"{}\"/>",
                                n as f32 / 2.0 + d.f(0.0, 0.2),
                                colour(d)
                            )
                        })
                        .collect();
                    if k == 3 || !allow.radial {
                        let _ = std::fmt::Write::write_fmt(defs, format_args!(
                            "<linearGradient id=\"{id}\" gradientUnits=\"{units}\" spreadMethod=\"{spread}\"{gt} x1=\"{:.2}\" y1=\"{:.2}\" x2=\"{:.2}\" y2=\"{:.2}\">{stops}</linearGradient>",
                            d.f(0.0, a * 0.5), d.f(0.0, b * 0.5), d.f(a * 0.3, a * 0.8), d.f(b * 0.3, b * 0.8)));
                    } else {
                        // The focus inside the circle: outside it the
                        // gradient is a cone readers do not agree on.
                        let (cx, cy, r) = (
                            d.f(0.3 * a, 0.7 * a),
                            d.f(0.3 * b, 0.7 * b),
                            d.f(0.15 * a, 0.4 * a),
                        );
                        let k = if allow.focal { 1.0 } else { 0.0 };
                        let (fx, fy) = (cx + d.f(-0.5, 0.5) * r * k, cy + d.f(-0.5, 0.5) * r * k);
                        let _ = std::fmt::Write::write_fmt(defs, format_args!(
                            "<radialGradient id=\"{id}\" gradientUnits=\"{units}\" spreadMethod=\"{spread}\"{gt} cx=\"{cx:.2}\" cy=\"{cy:.2}\" r=\"{r:.2}\" fx=\"{fx:.2}\" fy=\"{fy:.2}\">{stops}</radialGradient>"));
                    }
                    format!("url(#{id})")
                }
            }
        };
        let shape = |d: &mut Dice| -> String {
            match d.next() % if allow.curves { 8 } else { 5 } {
                0 => format!(
                    "<rect x=\"{:.2}\" y=\"{:.2}\" width=\"{:.2}\" height=\"{:.2}\" rx=\"{:.2}\"",
                    d.f(0.0, 40.0),
                    d.f(0.0, 30.0),
                    d.f(6.0, 30.0),
                    d.f(6.0, 24.0),
                    if d.one_in(2) { d.f(0.0, 6.0) } else { 0.0 }
                ),
                1 => format!(
                    "<circle cx=\"{:.2}\" cy=\"{:.2}\" r=\"{:.2}\"",
                    d.f(8.0, 56.0),
                    d.f(8.0, 40.0),
                    d.f(3.0, 14.0)
                ),
                2 => format!(
                    "<ellipse cx=\"{:.2}\" cy=\"{:.2}\" rx=\"{:.2}\" ry=\"{:.2}\"",
                    d.f(8.0, 56.0),
                    d.f(8.0, 40.0),
                    d.f(3.0, 18.0),
                    d.f(3.0, 12.0)
                ),
                3 => format!(
                    "<line x1=\"{:.2}\" y1=\"{:.2}\" x2=\"{:.2}\" y2=\"{:.2}\"",
                    d.f(0.0, 64.0),
                    d.f(0.0, 48.0),
                    d.f(0.0, 64.0),
                    d.f(0.0, 48.0)
                ),
                4 => {
                    let pts: Vec<String> = (0..3 + d.next() % 4)
                        .map(|_| format!("{:.2},{:.2}", d.f(0.0, 64.0), d.f(0.0, 48.0)))
                        .collect();
                    format!(
                        "<{} points=\"{}\"",
                        if d.one_in(2) { "polygon" } else { "polyline" },
                        pts.join(" ")
                    )
                }
                _ => {
                    let mut p = format!("M{:.2} {:.2}", d.f(5.0, 59.0), d.f(5.0, 43.0));
                    for _ in 0..2 + d.next() % 4 {
                        p += &match d.next() % 6 {
                            0 => format!(" l{:.2} {:.2}", d.f(-15.0, 15.0), d.f(-15.0, 15.0)),
                            1 => format!(
                                " C{:.2} {:.2} {:.2} {:.2} {:.2} {:.2}",
                                d.f(0.0, 64.0),
                                d.f(0.0, 48.0),
                                d.f(0.0, 64.0),
                                d.f(0.0, 48.0),
                                d.f(0.0, 64.0),
                                d.f(0.0, 48.0)
                            ),
                            2 => format!(
                                " q{:.2} {:.2} {:.2} {:.2}",
                                d.f(-15.0, 15.0),
                                d.f(-15.0, 15.0),
                                d.f(-15.0, 15.0),
                                d.f(-15.0, 15.0)
                            ),
                            3 => format!(
                                " A{:.2} {:.2} {:.1} {} {} {:.2} {:.2}",
                                d.f(4.0, 20.0),
                                d.f(4.0, 20.0),
                                d.f(0.0, 90.0),
                                d.next() % 2,
                                d.next() % 2,
                                d.f(0.0, 64.0),
                                d.f(0.0, 48.0)
                            ),
                            4 => format!(" h{:.2} v{:.2}", d.f(-15.0, 15.0), d.f(-15.0, 15.0)),
                            _ => format!(
                                " s{:.2} {:.2} {:.2} {:.2}",
                                d.f(-15.0, 15.0),
                                d.f(-15.0, 15.0),
                                d.f(-15.0, 15.0),
                                d.f(-15.0, 15.0)
                            ),
                        };
                    }
                    if d.one_in(2) {
                        p += " Z";
                    }
                    format!("<path d=\"{p}\"")
                }
            }
        };
        for _ in 0..if allow.many { 3 + d.next() % 5 } else { 1 } {
            let mut el = shape(&mut d);
            let f = paint(&mut d, &mut defs, &mut ids);
            let fill = if allow.strokes && d.one_in(5) {
                "none".to_string()
            } else {
                f
            };
            el += &format!(" fill=\"{fill}\"");
            if d.one_in(3) {
                el += " fill-rule=\"evenodd\"";
            }
            if allow.strokes && (fill == "none" || d.one_in(2)) {
                let st = paint(&mut d, &mut defs, &mut ids);
                el += &format!(" stroke=\"{st}\" stroke-width=\"{:.2}\"", d.f(0.8, 5.0));
                el += &format!(
                    " stroke-linecap=\"{}\" stroke-linejoin=\"{}\"",
                    d.pick(&["butt", "round", "square"]),
                    d.pick(&["miter", "round", "bevel"])
                );
                if allow.dashes && d.one_in(4) {
                    el += &format!(
                        " stroke-dasharray=\"{:.1} {:.1}\" stroke-dashoffset=\"{:.1}\"",
                        d.f(1.0, 6.0),
                        d.f(1.0, 6.0),
                        d.f(0.0, 4.0)
                    );
                }
                if !opaque && d.one_in(3) {
                    el += &format!(" stroke-opacity=\"{:.2}\"", d.f(0.3, 0.9));
                }
            }
            if !opaque && d.one_in(3) {
                el += &format!(" fill-opacity=\"{:.2}\"", d.f(0.3, 0.9));
            }
            if !opaque && d.one_in(4) {
                el += &format!(" opacity=\"{:.2}\"", d.f(0.3, 0.9));
            }
            el += &transform(&mut d);
            el += "/>";
            // Some go inside a clip, a group, a use or a nested viewport.
            el = match if allow.wrappers { d.next() % 9 } else { 8 } {
                0 => {
                    ids += 1;
                    let units = if d.one_in(2) { "userSpaceOnUse" } else { "objectBoundingBox" };
                    let clip = if units == "userSpaceOnUse" {
                        format!("<circle cx=\"{:.2}\" cy=\"{:.2}\" r=\"{:.2}\"/>", d.f(10.0, 54.0), d.f(10.0, 38.0), d.f(6.0, 20.0))
                    } else {
                        format!("<rect x=\"{:.2}\" y=\"{:.2}\" width=\"{:.2}\" height=\"{:.2}\"/>", d.f(0.0, 0.4), d.f(0.0, 0.4), d.f(0.4, 0.8), d.f(0.4, 0.8))
                    };
                    defs += &format!("<clipPath id=\"c{ids}\" clipPathUnits=\"{units}\">{clip}</clipPath>");
                    format!("<g clip-path=\"url(#c{ids})\">{el}</g>")
                }
                1 => format!("<g{}>{el}</g>", transform(&mut d)),
                2 => {
                    ids += 1;
                    defs += &el.replacen('<', &format!("<g id=\"u{ids}\"><"), 1);
                    defs += "</g>";
                    format!("<use href=\"#u{ids}\" x=\"{:.2}\" y=\"{:.2}\"/>", d.f(-8.0, 8.0), d.f(-8.0, 8.0))
                }
                3 => format!(
                    "<svg x=\"{:.2}\" y=\"{:.2}\" width=\"{:.2}\" height=\"{:.2}\" viewBox=\"0 0 64 48\" preserveAspectRatio=\"{}\">{el}</svg>",
                    d.f(0.0, 16.0), d.f(0.0, 12.0), d.f(30.0, 60.0), d.f(24.0, 44.0),
                    d.pick(&["xMidYMid meet", "xMinYMin slice", "none", "xMaxYMax meet"])
                ),
                _ => el,
            };
            body += &el;
        }
        format!("<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" width=\"{w}\" height=\"{h}\" viewBox=\"0 0 {w} {h}\"><defs>{defs}</defs>{body}</svg>")
    }

    /// What resvg draws of a file, straight RGBA.
    fn reader_draws(svg: &str, w: u32, h: u32) -> Vec<[u8; 4]> {
        let mut opt = usvg::Options::default();
        opt.fontdb_mut().load_font_data(FACE.to_vec());
        let tree = usvg::Tree::from_data(svg.as_bytes(), &opt).unwrap();
        let mut pix = resvg::tiny_skia::Pixmap::new(w, h).unwrap();
        resvg::render(
            &tree,
            resvg::tiny_skia::Transform::identity(),
            &mut pix.as_mut(),
        );
        pix.pixels()
            .iter()
            .map(|p| {
                let c = p.demultiply();
                [c.red(), c.green(), c.blue(), c.alpha()]
            })
            .collect()
    }

    /// Where a picture first parted from a reader's: the pixel, and the
    /// two colours there.
    type Mismatch = (i32, i32, [u8; 4], [u8; 4]);

    fn foreign_bad(svg: &str, opaque: bool) -> (usize, usize, Option<Mismatch>) {
        let doc = brought_in(svg, 64, 48);
        let ours = chitrakar_render::render(&doc).unwrap();
        let theirs = reader_draws(svg, 64, 48);
        let (mut cov, mut col) = (0, 0);
        let mut first = None;
        for y in 1..47i32 {
            for x in 1..63i32 {
                let o = ours.get(x as u32, y as u32).to_srgb8();
                let t = theirs[(y * 64 + x) as usize];
                if (o[3] as i32 - t[3] as i32).abs() > 127 {
                    cov += 1;
                    first.get_or_insert((x, y, o, t));
                }
                if opaque {
                    let flat = o[3] == 255
                        && (-1..=1).all(|j| {
                            (-1..=1).all(|i| {
                                let q = ours.get((x + i) as u32, (y + j) as u32).to_srgb8();
                                (0..4).all(|k| q[k].abs_diff(o[k]) <= 3)
                            })
                        });
                    if flat && (0..3).any(|k| o[k].abs_diff(t[k]) > 20) {
                        col += 1;
                        first.get_or_insert((x, y, o, t));
                    }
                }
            }
        }
        (cov, col, first)
    }

    /// A file written elsewhere comes in as a reader draws it.
    ///
    /// The round trip only ever hands the importer what this exporter
    /// writes. These files use what files written elsewhere use
    /// (`foreign_svg_with`), and the engine's picture of what came in is
    /// held to resvg's picture of the file, pixel by pixel: coverage
    /// everywhere, and colour where the files are opaque.
    ///
    /// Asked first, a third of single plain shapes came back wrong. An
    /// outline crossing itself — a star, a looping polyline — came in
    /// with a hole wherever it wound round twice, the importer having
    /// converted only rings that overlapped one another
    /// (`boolean::nonzero_as_even_odd` now, for every case); and where it
    /// was stroked as well, its stroke went round the converted edge, so
    /// such a path comes in as its fill and then its stroke along the
    /// file's own line (`shapes_of`). A dashed line's
    /// `stroke-dashoffset` had nowhere to land (`Stroke::dash_offset`).
    /// Dashes along a curve had round, swollen ends, a round join being a
    /// disc at every point a curve is flattened into (`SLIGHT_TURN`). And
    /// an outline crossing itself where the crossing, worked out from
    /// each of its two edges, rounded to two different cells could not
    /// be closed (`chain`).
    ///
    /// And a stroke under a transform that skews or scales unevenly came
    /// in with a round pen of one width, the path brought into the
    /// page's space and its pen with it, where a reader turns and
    /// stretches the pen with the path: 50 of 400 files over ten pixels
    /// out, the worst 125. Such a path is kept in its own space with the
    /// transform on the layer now (`own_space`), and strokes are taken
    /// under every transform as fills are. Gradients have a test of
    /// their own, below.
    #[test]
    fn a_file_written_elsewhere_comes_in_as_a_reader_draws_it() {
        let fills = Allow {
            gradients: false,
            strokes: false,
            dashes: false,
            ..ALL
        };
        let lines = Allow {
            gradients: false,
            ..ALL
        };
        for opaque in [true, false] {
            for seed in 0..400u64 {
                let svg = foreign_svg_with(seed, opaque, fills);
                let (cover, colour, first) = foreign_bad(&svg, opaque);
                assert!(
                    cover + colour <= 2,
                    "filled file {seed} (opaque {opaque}): {cover} pixels covered and {colour} \
                     coloured otherwise, the first {first:?}\n{svg}"
                );
            }
            let mut sizes: Vec<(usize, u64)> = (0..400u64)
                .map(|seed| {
                    let (cover, colour, _) =
                        foreign_bad(&foreign_svg_with(seed, opaque, lines), opaque);
                    (cover + colour, seed)
                })
                .collect();
            sizes.sort();
            let over = sizes.iter().filter(|s| s.0 > 10).count();
            let worst = sizes[sizes.len() - 1];
            assert!(
                over <= 6 && worst.0 <= 50,
                "stroked files (opaque {opaque}): {over} over ten pixels, the worst \
                 {} pixels (file {})",
                worst.0,
                worst.1
            );
        }
    }

    fn grad_bad(svg: &str) -> (usize, Option<Mismatch>) {
        let doc = brought_in(svg, 64, 48);
        let ours = chitrakar_render::render(&doc).unwrap();
        let theirs = reader_draws(svg, 64, 48);
        let (mut n, mut first) = (0, None);
        for y in 1..47i32 {
            for x in 1..63i32 {
                let solid = (-1..=1).all(|j| {
                    (-1..=1).all(|i| {
                        ours.get((x + i) as u32, (y + j) as u32).a > 0.999
                            && theirs[((y + j) * 64 + x + i) as usize][3] == 255
                    })
                });
                if !solid {
                    continue;
                }
                let o = ours.get(x as u32, y as u32).to_srgb8();
                let t = theirs[(y * 64 + x) as usize];
                if (0..3).any(|k| o[k].abs_diff(t[k]) > 20) {
                    n += 1;
                    first.get_or_insert((x, y, o, t));
                }
            }
        }
        (n, first)
    }

    /// A file's gradient comes in painting what a reader paints.
    ///
    /// Colour is compared everywhere the shape is solid rather than only
    /// where the picture is flat — a gradient is nowhere flat, and it was
    /// by being flat-only that every gradient got past the audit above.
    /// One shape a file, so every pixel compared has the gradient under
    /// it; under every transform and wrapper, in both unit systems and
    /// with a gradient transform of its own.
    ///
    /// Asked, every radial gradient was wrong: it came in as a circle in
    /// the box's own units with the file's radius over the box's
    /// half-diagonal, half as wide again as the file's on a square and an
    /// ellipse on anything else — the engine's radial takes axes of its
    /// own now (`Gradient::Radial::axes`) and the file's rings are carried
    /// through them exactly. A linear one in user space over a box that is
    /// not square came in with its bands turned, its ends taken into the
    /// box straight across; its ramp is carried over instead. And a curve
    /// bulging past its anchors had its gradient laid over the anchors'
    /// box rather than the curve's.
    ///
    /// And past its ends, what its `spreadMethod` says — reflect, repeat —
    /// which had no field to land in and came in padded
    /// (`Gradient::spread`). And rings that start from a focus off the
    /// centre, which came in starting from the centre
    /// (`Gradient::Radial::focus`) — a focus inside the outer ring; past
    /// it SVG 2 draws a cone that readers do not agree on, and the
    /// engine holds the focus inside the ring as SVG 1.1 did.
    #[test]
    fn a_gradient_written_elsewhere_comes_in_painting_what_a_reader_paints() {
        let one = Allow {
            strokes: false,
            dashes: false,
            many: false,
            ..ALL
        };
        for seed in 0..400u64 {
            let svg = foreign_svg_with(seed, true, one);
            let (shaded, first) = grad_bad(&svg);
            let (cover, colour, _) = foreign_bad(&svg, true);
            assert!(
                shaded + cover + colour <= 10,
                "file {seed}: {shaded} pixels shaded otherwise, {cover} covered otherwise, \
                 the first {first:?}\n{svg}"
            );
        }
    }

    /// A line under an uneven scale is as thick as a reader draws it —
    /// three times its pen across, where the scale is three — and keeps
    /// the file's pen and transform rather than a round pen of one width
    /// in the page's space; under an even scale it stays in page space.
    #[test]
    fn a_pen_under_an_uneven_scale_stretches_with_its_line() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64">
  <path d="M8 10 H56" stroke="#000000" stroke-width="4" fill="none" transform="scale(1 3)"/>
</svg>"##;
        let imported = import_svg(svg.as_bytes()).unwrap();
        let line = &imported.shapes[0];
        let NodeKind::Vector {
            stroke: Some(stroke),
            ..
        } = &line.kind
        else {
            panic!("a stroked layer");
        };
        assert_eq!(stroke.width, 4.0, "the file's pen");
        assert_eq!(
            (line.transform.a, line.transform.d),
            (1.0, 3.0),
            "the file's scale"
        );
        let page = chitrakar_render::render(&brought_in(svg, 64, 64)).unwrap();
        let theirs = reader_draws(svg, 64, 64);
        let inked = |a: f32| a > 0.5;
        let ours = (0..64).filter(|&y| inked(page.get(32, y).a)).count();
        let reader = (0..64)
            .filter(|&y| theirs[(y * 64 + 32) as usize][3] > 127)
            .count();
        assert_eq!(reader, 12, "a reader draws it twelve across");
        assert_eq!(ours, reader, "and so does the engine");

        let even = svg.replace("scale(1 3)", "scale(2)");
        let imported = import_svg(even.as_bytes()).unwrap();
        let line = &imported.shapes[0];
        assert_eq!(line.transform, chitrakar_doc::Transform::default());
    }

    /// A shape filled with a pattern comes in painted as a reader paints
    /// it — the tile repeated through the pattern's own transform, in
    /// either unit system, through a viewBox, under the shape's transform
    /// and a group's — as a picture seen through the shape's outline.
    /// It used to come in with no fill at all.
    #[test]
    fn a_pattern_fill_comes_in_painted() {
        let head = r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="48">"##;
        let files = [
            // Stripes in user space.
            r##"<pattern id="p" width="12" height="12" patternUnits="userSpaceOnUse">
  <rect width="6" height="12" fill="#c03020"/><rect x="6" width="6" height="12" fill="#2050d0"/>
</pattern>
<rect x="4" y="4" width="50" height="36" fill="url(#p)"/>"##,
            // A checker turned and scaled by the pattern's own transform.
            r##"<pattern id="p" width="16" height="16" patternUnits="userSpaceOnUse" patternTransform="rotate(30) scale(1.2)">
  <rect width="8" height="8" fill="#20a040"/><rect x="8" y="8" width="8" height="8" fill="#20a040"/>
  <rect x="8" width="8" height="8" fill="#f0e0c0"/><rect y="8" width="8" height="8" fill="#f0e0c0"/>
</pattern>
<circle cx="32" cy="24" r="20" fill="url(#p)"/>"##,
            // In the box's units, through a viewBox, with a stroke over it.
            r##"<pattern id="p" width="0.25" height="0.25" viewBox="0 0 10 10">
  <rect width="10" height="10" fill="#ffffff"/><circle cx="5" cy="5" r="3" fill="#303080"/>
</pattern>
<path d="M6 6 L58 10 L50 42 L10 38 Z" fill="url(#p)" stroke="#000000" stroke-width="2"/>"##,
            // Under a group that moves and scales it, and a skew of its own.
            r##"<pattern id="p" width="10" height="10" patternUnits="userSpaceOnUse">
  <rect width="10" height="10" fill="#f0c020"/><rect width="5" height="5" fill="#402010"/>
</pattern>
<g transform="translate(6 2) scale(0.9)"><ellipse cx="30" cy="26" rx="26" ry="18" fill="url(#p)" transform="skewX(10)"/></g>"##,
        ];
        for (n, body) in files.iter().enumerate() {
            let svg = format!("{head}\n{body}\n</svg>");
            let imported = import_svg(svg.as_bytes()).unwrap();
            assert_eq!(
                imported.images.len(),
                1,
                "file {n}: the pattern as a picture"
            );
            assert!(
                imported.images[0].clip.is_some(),
                "file {n}: seen through its outline"
            );
            let (cover, colour, first) = foreign_bad(&svg, true);
            assert!(
                cover + colour <= 8,
                "file {n}: {cover} pixels covered and {colour} coloured otherwise, the first \
                 {first:?}\n{svg}"
            );
        }
    }

    /// A mask with real grey in it fades what it covers as a reader fades
    /// it — a luminance ramp, an alpha mask of half-opaque content, a grey
    /// in the box's units under a moved and scaled group, and a soft mask
    /// meeting a clip and a mask that is a plain region — as a raster mask
    /// on the group they are in. Such a mask used to be passed over, and
    /// what it should have faded came in whole. (Shades that meet inside
    /// one pixel of the mask are mixed in linear light here and in the
    /// device's values by resvg, so the grey and the white in the third
    /// file are kept a little apart.)
    #[test]
    fn a_soft_mask_fades_what_it_covers() {
        let head = r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="48">"##;
        let files = [
            r##"<linearGradient id="g"><stop offset="0" stop-color="#ffffff"/><stop offset="1" stop-color="#000000"/></linearGradient>
<mask id="m"><rect x="0" y="0" width="64" height="48" fill="url(#g)"/></mask>
<g mask="url(#m)"><rect x="4" y="4" width="56" height="40" fill="#d02020"/></g>"##,
            r##"<mask id="m" mask-type="alpha"><circle cx="32" cy="24" r="18" fill="#000000" fill-opacity="0.5"/><circle cx="20" cy="20" r="10" fill="#000000"/></mask>
<g mask="url(#m)"><rect x="4" y="4" width="56" height="40" fill="#2040d0"/><circle cx="44" cy="30" r="10" fill="#20a020"/></g>"##,
            r##"<mask id="m" maskContentUnits="objectBoundingBox"><rect x="0.1" y="0.1" width="0.5" height="0.8" fill="#808080"/><rect x="0.65" y="0.1" width="0.25" height="0.8" fill="#ffffff"/></mask>
<g transform="translate(6 4) scale(0.8 1.1)"><rect x="2" y="2" width="60" height="34" fill="#e0a010" mask="url(#m)"/></g>"##,
            r##"<clipPath id="c"><circle cx="32" cy="24" r="20"/></clipPath>
<radialGradient id="r"><stop offset="0" stop-color="#ffffff"/><stop offset="1" stop-color="#202020"/></radialGradient>
<mask id="soft"><rect width="64" height="48" fill="url(#r)"/></mask>
<mask id="hard"><rect x="10" y="0" width="30" height="48" fill="#ffffff"/></mask>
<g mask="url(#soft)" clip-path="url(#c)"><g mask="url(#hard)"><rect width="64" height="48" fill="#6020a0"/></g><rect x="40" y="10" width="20" height="10" fill="#109090"/></g>"##,
        ];
        for (n, body) in files.iter().enumerate() {
            let svg = format!("{head}\n{body}\n</svg>");
            let (off, asked, first) = faded_bad(&svg);
            assert!(asked > 2000, "file {n}: asked of enough of it ({asked})");
            assert!(
                off <= 2,
                "file {n}: {off} pixels faded otherwise, the first {first:?}\n{svg}"
            );
        }
    }

    /// How many pixels a file comes in faded otherwise than a reader fades
    /// it — premultiplied, so a fade is compared as one — away from the
    /// reader's own edges, where two rasterizers put a partly covered
    /// pixel a shade apart; how many were asked; and the first.
    fn faded_bad(svg: &str) -> (usize, usize, Option<Mismatch>) {
        let ours = chitrakar_render::render(&brought_in(svg, 64, 48)).unwrap();
        let theirs = reader_draws(svg, 64, 48);
        let (mut off, mut asked, mut first) = (0, 0, None);
        for y in 1..47i32 {
            for x in 1..63i32 {
                let o = ours.get(x as u32, y as u32).to_srgb8();
                let t = theirs[(y * 64 + x) as usize];
                let edge = (-1..=1i32).any(|j| {
                    (-1..=1i32).any(|i| {
                        let q = theirs[((y + j) * 64 + x + i) as usize];
                        (0..4).any(|k| (q[k] as i32 - t[k] as i32).abs() > 24)
                    })
                });
                if edge {
                    continue;
                }
                asked += 1;
                let pm = |c: [u8; 4], k: usize| c[k] as i32 * c[3] as i32 / 255;
                let worst = (0..3)
                    .map(|k| (pm(o, k) - pm(t, k)).abs())
                    .chain([(o[3] as i32 - t[3] as i32).abs()])
                    .max()
                    .unwrap();
                if worst > 16 {
                    off += 1;
                    first.get_or_insert((x, y, o, t));
                }
            }
        }
        (off, asked, first)
    }

    /// A group faded with more than one layer under it is faded as one
    /// picture, as a reader fades it — two overlapping layers in a group
    /// at half are half where they overlap, not three quarters — so it
    /// comes in as a group wearing the fade; nested, cut to a clip, and
    /// with a stroke over a fill under it. A fade on a group with one
    /// layer under it stays in that layer, which is exact there. (Nothing
    /// faded here lands on anything opaque: translucent paint over a
    /// colour is mixed in linear light here and in a device's values by
    /// resvg, which is a different question from what is grouped.)
    #[test]
    fn a_faded_group_fades_as_one() {
        let head = r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="48">"##;
        let files = [
            r##"<g opacity="0.5"><rect x="4" y="4" width="36" height="30" fill="#d02020"/><rect x="22" y="14" width="36" height="30" fill="#2040d0"/></g>"##,
            r##"<g opacity="0.7"><rect x="2" y="2" width="10" height="40" fill="#20a040"/>
<g opacity="0.5"><circle cx="30" cy="24" r="15" fill="#e0c020"/><circle cx="44" cy="24" r="14" fill="#8020a0"/></g></g>"##,
            r##"<clipPath id="c"><rect x="8" y="6" width="48" height="36"/></clipPath>
<g opacity="0.6" clip-path="url(#c)"><rect width="64" height="48" fill="#30a0c0"/><path d="M4 40 L32 6 L60 40 Z" fill="#f08020" stroke="#202060" stroke-width="5"/></g>"##,
        ];
        for (n, body) in files.iter().enumerate() {
            let svg = format!("{head}\n{body}\n</svg>");
            assert!(
                !import_svg(svg.as_bytes()).unwrap().groups.is_empty(),
                "file {n}: kept as a group"
            );
            let (off, asked, first) = faded_bad(&svg);
            assert!(asked > 1500, "file {n}: asked of enough of it ({asked})");
            assert!(
                off <= 2,
                "file {n}: {off} pixels faded otherwise, the first {first:?}\n{svg}"
            );
        }
        let one = format!(
            "{head}<g opacity=\"0.5\"><rect x=\"4\" y=\"4\" width=\"30\" height=\"30\" fill=\"#d02020\"/></g></svg>"
        );
        assert!(
            import_svg(one.as_bytes()).unwrap().groups.is_empty(),
            "one layer, no group"
        );
        assert_eq!(faded_bad(&one).0, 0);
    }

    /// A fade or a blend on the element that wears a shadow is over the two
    /// together, and a fade on a shape with a line round it over both; a
    /// shape that comes in as several layers casts one shadow; and a filter
    /// the file does not hold is no filter. Each as a reader draws it.
    #[test]
    fn a_fade_goes_over_what_the_element_makes() {
        let head = r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="48"><filter id="f" x="-50%" y="-50%" width="200%" height="200%"><feDropShadow dx="7" dy="6" stdDeviation="0" flood-color="#208020"/></filter><linearGradient id="g"><stop stop-color="#d02020"/><stop offset="1" stop-color="#2040d0"/></linearGradient>"##;
        for (n, body) in [
            r##"<rect x="8" y="6" width="36" height="30" fill="#d02020" opacity="0.5" filter="url(#f)"/>"##,
            r##"<g opacity="0.5" filter="url(#f)"><rect x="8" y="6" width="36" height="30" fill="#d02020"/></g>"##,
            r##"<rect x="10" y="10" width="40" height="28" fill="#d02020" stroke="#2040d0" stroke-width="10" opacity="0.5"/>"##,
            r##"<rect x="12" y="10" width="34" height="24" fill="none" stroke="url(#g)" stroke-width="8" filter="url(#f)"/>"##,
            r##"<rect x="12" y="10" width="34" height="24" fill="#e0c020" stroke="url(#g)" stroke-width="8" filter="url(#f)"/>"##,
        ]
        .iter()
        .enumerate()
        {
            let svg = format!("{head}{body}</svg>");
            let (off, asked, first) = faded_bad(&svg);
            assert!(asked > 1500, "file {n}: asked of enough of it ({asked})");
            assert!(off <= 2, "file {n}: {off} pixels otherwise, the first {first:?}");
        }
        let lost = r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="48"><rect width="30" height="30" fill="red" filter="url(#n)"/><rect x="32" width="30" height="30" fill="red" style="opacity:1;filter: url('#n')"/></svg>"##;
        assert_eq!(import_svg(lost.as_bytes()).unwrap().shapes.len(), 2);
        assert!(filters_as_held(
            head.replace("<linear", "<g filter=\"url(#f)\"/><linear")
                .as_bytes()
        )
        .is_none());
    }

    /// A space a span begins with is said before it where the words before
    /// end in none, for the reader takes it off the span; and nowhere else.
    #[test]
    fn a_span_that_begins_with_a_space_keeps_it() {
        let said = |body: &str| {
            let svg = format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="48">{body}</svg>"##
            );
            spaces_before_spans(svg.as_bytes()).map(|b| {
                let b = String::from_utf8(b).unwrap();
                b[b.find("48\">").unwrap() + 4..b.rfind("</svg>").unwrap()].to_string()
            })
        };
        assert_eq!(
            said("<text>Hello<tspan> World</tspan></text>").as_deref(),
            Some("<text>Hello <tspan> World</tspan></text>")
        );
        assert_eq!(
            said("<text>one<tspan> two<tspan>\nthree</tspan></tspan> four</text>").as_deref(),
            Some("<text>one <tspan> two <tspan>\nthree</tspan></tspan> four</text>")
        );
        assert_eq!(
            said("<text>a&amp;<tspan> b</tspan><title>x<tspan> y</tspan></title></text>")
                .as_deref(),
            Some("<text>a&amp; <tspan> b</tspan><title>x<tspan> y</tspan></title></text>")
        );
        assert_eq!(
            said("<text>See<a href=\"#x\"> this</a></text>").as_deref(),
            Some("<text>See <a href=\"#x\"> this</a></text>")
        );
        // Moved down alone it is on the same run of words.
        assert_eq!(
            said("<text>one<tspan y=\"9\" x=\"\"> two</tspan></text>").as_deref(),
            Some("<text>one <tspan y=\"9\" x=\"\"> two</tspan></text>")
        );
        for as_it_is in [
            "<text>Hello <tspan> World</tspan></text>",
            "<text><tspan> World</tspan></text>",
            "<text>Hello<tspan>World</tspan> x</text>",
            "<text><tspan>a</tspan><tspan> b</tspan></text>",
            "<text xml:space=\"preserve\">Hello<tspan> World</tspan></text>",
            "<g>tspan</g>",
            // A line of its own, whose space is not the line's before.
            "<text text-anchor=\"middle\">one<tspan x=\"9\" dy=\"4\"> two</tspan></text>",
            "<text>one<tspan x=\"9\"><tspan>\n two</tspan></tspan></text>",
            // Words nobody sees, and what follows them.
            "<text>a<tspan display=\"none\"> b</tspan><tspan> c</tspan></text>",
            "<text>a<tspan style=\"fill:red; display: none\"> b</tspan></text>",
        ] {
            assert_eq!(said(as_it_is), None, "{as_it_is}");
        }
    }

    /// Which filters a file holds is asked of the file as it is parsed: an id
    /// spelt with an entity is that id, words are words, a comment holds
    /// nothing, one lost out of two leaves the other, and a name in quotes
    /// is that name.
    #[test]
    fn a_filter_is_held_or_lost_as_the_file_is_read() {
        let said = |body: &str| {
            let svg = format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="48">{body}</svg>"##
            );
            filters_as_held(svg.as_bytes()).map(|b| String::from_utf8(b).unwrap())
        };
        let shadow = |id: &str| {
            format!(
                r##"<filter id="{id}"><feDropShadow dx="4" dy="4" stdDeviation="0"/></filter>"##
            )
        };
        let worn = r##"<rect width="9" height="9" filter="url(#f1)"/>"##;
        assert_eq!(said(&format!("{}{worn}", shadow("&#102;1"))), None);
        assert_eq!(
            said(&format!(
                "{}<text>css filter: url(#gone) ok</text>",
                shadow("f1")
            )),
            None
        );
        let commented = said(&format!("<!--{}-->{worn}", shadow("f1"))).unwrap();
        assert!(commented.contains(r#"filter="none""#), "{commented}");
        let other = said(&format!(r##"<g id="f1"/>{worn}"##)).unwrap();
        assert!(other.contains(r#"filter="none""#), "{other}");
        let two = said(&format!(
            r##"{}<rect style="fill:red;filter: url(#gone) url(#f1);opacity:1"/><style>/* filter:url(#x) */ .a{{filter:url("#f1")}} .b{{filter:url(#y)}}</style>"##,
            shadow("f1")
        ))
        .unwrap();
        for has in [
            "fill:red;filter:  url(#f1);opacity:1",
            ".a{filter:url(#f1)}",
            ".b{filter:none}",
            "/* filter:url(#x) */",
        ] {
            assert!(two.contains(has), "{has}: {two}");
        }
        // A sheet saved on Windows, in two pieces, with an entity in it.
        let windows = said(&format!(
            "{}{worn}<style>\r\n<![CDATA[.a{{filter:url(#x)}}\r\n]]><![CDATA[.b{{\r\nfilter:url(#y)}}]]></style><style>\r\n.g &gt; .c{{filter:url(#z)}}\r\n</style>",
            shadow("f1")
        ))
        .unwrap();
        assert_eq!(windows.matches("filter:none").count(), 3, "{windows}");
        // And one worn by a name in quotes is a shadow.
        let quoted = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="48">{}<rect width="20" height="20" style='filter:url("#f1")'/></svg>"##,
            shadow("f1")
        );
        assert_eq!(
            import_svg(quoted.as_bytes()).unwrap().shapes[0]
                .effects
                .len(),
            1
        );
    }

    /// Text and its underline are cut by a clip that crosses them, wherever
    /// a group has moved them to.
    #[test]
    fn an_underline_ends_at_its_clip() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="48"><clipPath id="c"><rect width="32" height="48"/></clipPath><g clip-path="url(#c)"><g transform="translate(12 30)"><text font-size="20" font-family="DejaVu Sans" text-decoration="underline">mmmm</text></g></g></svg>"##;
        let page = chitrakar_render::render(&brought_in(svg, 64, 48)).unwrap();
        for y in 0..48 {
            for x in 34..64 {
                assert!(page.get(x, y).a < 0.01, "({x}, {y}) is past the clip");
            }
        }
        assert!(
            (30..36).any(|y| (14..32).all(|x| page.get(x, y).a > 0.3)),
            "and it is drawn"
        );
    }

    /// A shape inside a clip path or a mask can be cut by one of its own,
    /// and a picture that is a drawing brings its clips, masks, patterns and
    /// shadows with it, and ends at its own edge.
    #[test]
    fn what_cuts_a_clip_and_a_carried_drawing_comes_in() {
        let head = r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="48">"##;
        let carried = |inner: &str| {
            let said = format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="40">{inner}</svg>"##
            );
            let said = said
                .replace('#', "%23")
                .replace('"', "'")
                .replace('<', "%3C")
                .replace('>', "%3E");
            format!(
                r##"<image x="18" y="4" width="40" height="40" href="data:image/svg+xml,{said}"/>"##
            )
        };
        let half = r##"<clipPath id="h"><rect width="32" height="48"/></clipPath>"##;
        for (n, body) in [
            format!(r##"{half}<clipPath id="c"><rect x="8" y="8" width="48" height="30" clip-path="url(#h)"/></clipPath><rect width="64" height="48" fill="#d02020" clip-path="url(#c)"/>"##),
            format!(r##"{half}<mask id="c"><rect x="8" y="8" width="48" height="30" fill="#fff" clip-path="url(#h)"/></mask><rect width="64" height="48" fill="#d02020" mask="url(#c)"/>"##),
            carried(r##"<clipPath id="k"><circle cx="20" cy="20" r="14"/></clipPath><rect width="40" height="40" fill="#d02020" clip-path="url(#k)"/>"##),
            carried(r##"<mask id="k"><circle cx="20" cy="20" r="14" fill="#fff"/></mask><rect width="40" height="40" fill="#d02020" mask="url(#k)"/>"##),
            carried(r##"<pattern id="p" width="20" height="20" patternUnits="userSpaceOnUse"><rect width="10" height="20" fill="#d02020"/></pattern><rect width="40" height="40" fill="url(#p)"/>"##),
            carried(r##"<filter id="s" x="-50%" y="-50%" width="200%" height="200%"><feDropShadow dx="8" dy="8" stdDeviation="0" flood-color="#2040d0"/></filter><rect x="4" y="4" width="20" height="20" fill="#d02020" filter="url(#s)"/>"##),
        ]
        .iter()
        .enumerate()
        {
            let (off, asked, first) = faded_bad(&format!("{head}{body}</svg>"));
            assert!(asked > 1500, "file {n}: asked of enough of it ({asked})");
            assert!(off <= 2, "file {n}: {off} pixels otherwise, the first {first:?}");
        }
        // (The reader the tests ask lets a drawing spill out of its picture;
        // a browser does not.)
        let spilt = format!(
            "{head}{}</svg>",
            carried(r##"<rect x="-20" y="-20" width="200" height="40" fill="#d02020"/>"##)
        );
        let page = chitrakar_render::render(&brought_in(&spilt, 64, 48)).unwrap();
        assert!(
            page.get(30, 10).a > 0.99 && page.get(10, 10).a < 0.01 && page.get(61, 10).a < 0.01
        );
    }

    /// A clip of thousands of pieces is joined in the time it takes to look
    /// at them, not a piece at a time into all of the ones before it.
    #[test]
    fn a_halftone_of_a_clip_comes_in_at_once() {
        let dots: String = (0..6000)
            .map(|i| format!(r##"<circle cx="{}" cy="{}" r="0.4"/>"##, i % 80, i / 80))
            .collect();
        let svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="80" height="80"><clipPath id="c">{dots}</clipPath><rect width="80" height="80" clip-path="url(#c)"/></svg>"##
        );
        let from = std::time::Instant::now();
        assert_eq!(import_svg(svg.as_bytes()).unwrap().shapes.len(), 1);
        assert!(from.elapsed().as_secs() < 20, "{:?}", from.elapsed());
        // Nor where they overlap, and covering all between them.
        let over: String = (0..900)
            .map(|i| {
                format!(
                    r##"<circle cx="{}" cy="{}" r="2.2"/>"##,
                    10 + i % 30 * 2,
                    10 + i / 30 * 2
                )
            })
            .collect();
        let svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="80" height="80"><clipPath id="c">{over}</clipPath><rect width="80" height="80" clip-path="url(#c)"/></svg>"##
        );
        let from = std::time::Instant::now();
        let page = chitrakar_render::render(&brought_in(&svg, 80, 80)).unwrap();
        assert!(from.elapsed().as_secs() < 30, "{:?}", from.elapsed());
        for y in 11..67 {
            for x in 11..67 {
                assert!(page.get(x, y).a > 0.99, "a hole at ({x}, {y})");
            }
        }
    }

    /// A blend comes in as the file says it — a layer's own where the
    /// blended element is one layer, a group's where it is more — and
    /// comes down as a reader brings it down, over an opaque page so the
    /// question is the blend and not how translucent paint mixes. It used
    /// to come in Normal, so a page this editor exported with its blends
    /// came back without them.
    #[test]
    fn a_blend_comes_in_as_the_file_says_it() {
        use chitrakar_doc::BlendMode as B;
        let head = r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="48">
<rect width="64" height="48" fill="#3080c0"/><rect x="32" width="32" height="48" fill="#e0b040"/>"##;
        let files = [
            (
                r##"<circle cx="32" cy="24" r="18" fill="#c04060" style="mix-blend-mode:multiply"/>"##,
                B::Multiply,
                false,
            ),
            (
                r##"<g style="mix-blend-mode:screen"><circle cx="24" cy="24" r="16" fill="#40c060"/><circle cx="40" cy="24" r="16" fill="#a03080"/></g>"##,
                B::Screen,
                true,
            ),
            (
                r##"<rect x="6" y="6" width="52" height="16" fill="#80ff40" style="mix-blend-mode:difference"/><rect x="6" y="26" width="52" height="16" fill="#ff2080" style="mix-blend-mode:hue"/>"##,
                B::Difference,
                false,
            ),
            (
                r##"<rect x="6" y="6" width="52" height="36" fill="#60a0ff" style="mix-blend-mode:color-burn"/>"##,
                B::ColorBurn,
                false,
            ),
        ];
        for (n, (body, mode, grouped)) in files.iter().enumerate() {
            let svg = format!("{head}\n{body}\n</svg>");
            let imported = import_svg(svg.as_bytes()).unwrap();
            let said = if *grouped {
                imported.groups.first().map(|g| g.blend)
            } else {
                imported.shapes.get(2).map(|s| s.blend)
            };
            assert_eq!(said, Some(*mode), "file {n}: the blend it says");
            let (off, asked, first) = faded_bad(&svg);
            assert!(asked > 2000, "file {n}: asked of enough of it ({asked})");
            assert!(
                off <= 2,
                "file {n}: {off} pixels blended otherwise, the first {first:?}\n{svg}"
            );
        }
        // And this editor's own export comes back with what it wrote.
        let doc = brought_in(&format!("{head}\n{}\n</svg>", files[2].0), 64, 48);
        let again = import_svg(crate::export_svg(&doc).unwrap().as_bytes()).unwrap();
        let blends: Vec<B> = again.shapes.iter().map(|s| s.blend).collect();
        assert_eq!(blends, vec![B::Normal, B::Normal, B::Difference, B::Hue]);
    }

    /// A shadow written elsewhere comes in as the engine's own and is
    /// drawn where a reader draws it — `feDropShadow` on a shape and on a
    /// group of two (kept a group, so the shadow is of the two together),
    /// and the chain a design tool exports: the alpha taken hard, moved,
    /// blurred, knocked out of the shape, coloured by a colour matrix and
    /// blended in under it. Every filter used to be passed over, so a card
    /// with a shadow came in without one.
    #[test]
    fn a_shadow_written_elsewhere_comes_in_as_a_shadow() {
        use chitrakar_doc::Effect;
        let head = r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="48">"##;
        let files = [
            r##"<filter id="f" x="-50%" y="-50%" width="200%" height="200%"><feDropShadow dx="3" dy="4" stdDeviation="2" flood-color="#203040" flood-opacity="0.7"/></filter>
<rect x="10" y="8" width="34" height="24" fill="#e04030" filter="url(#f)"/>"##,
            r##"<filter id="f" x="0" y="0" width="64" height="48" filterUnits="userSpaceOnUse" color-interpolation-filters="sRGB">
<feFlood flood-opacity="0" result="BackgroundImageFix"/>
<feColorMatrix in="SourceAlpha" type="matrix" values="0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 127 0" result="hardAlpha"/>
<feOffset dx="2" dy="4"/><feGaussianBlur stdDeviation="3"/>
<feComposite in2="hardAlpha" operator="out"/>
<feColorMatrix type="matrix" values="0 0 0 0 0.1 0 0 0 0 0.2 0 0 0 0 0.5 0 0 0 0.45 0"/>
<feBlend mode="normal" in2="BackgroundImageFix" result="effect1_dropShadow"/>
<feBlend mode="normal" in="SourceGraphic" in2="effect1_dropShadow" result="shape"/></filter>
<circle cx="30" cy="22" r="14" fill="#40b060" filter="url(#f)"/>"##,
            r##"<filter id="f" x="-50%" y="-50%" width="200%" height="200%"><feDropShadow dx="-3" dy="3" stdDeviation="1.5" flood-color="#000000" flood-opacity="0.5"/></filter>
<g filter="url(#f)"><rect x="14" y="10" width="26" height="20" fill="#3060e0"/><circle cx="40" cy="28" r="10" fill="#f0c020"/></g>"##,
        ];
        for (n, body) in files.iter().enumerate() {
            let svg = format!("{head}\n{body}\n</svg>");
            let imported = import_svg(svg.as_bytes()).unwrap();
            let shadows = imported
                .shapes
                .iter()
                .flat_map(|s| s.effects.iter())
                .chain(imported.groups.iter().flat_map(|g| g.effects.iter()))
                .filter(|e| matches!(e, Effect::DropShadow { .. }))
                .count();
            assert_eq!(shadows, 1, "file {n}: one shadow, where the file put it");
            let (off, asked, first) = faded_bad(&svg);
            assert!(asked > 1500, "file {n}: asked of enough of it ({asked})");
            assert!(
                off <= 4,
                "file {n}: {off} pixels shadowed otherwise, the first {first:?}\n{svg}"
            );
        }
    }

    /// What a frame or a mask cuts, it cuts after the filter under it: the
    /// shadow of one layer in a clipped group ends at the frame, as the
    /// shadow of several did, and is cast by the whole of the layer.
    #[test]
    fn a_shadow_in_a_frame_ends_at_the_frame() {
        let shape = r##"<rect x="30" y="18" width="24" height="20" fill="#c03030"/>"##;
        for (n, body) in [
            format!(r##"<g clip-path="url(#c)"><g filter="url(#f)">{shape}</g></g>"##),
            format!(r##"<g clip-path="url(#c)" filter="url(#f)">{shape}</g>"##),
            format!(r##"<g mask="url(#m)"><g filter="url(#f)">{shape}</g></g>"##),
        ]
        .iter()
        .enumerate()
        {
            let svg = format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="48"><defs>
<filter id="f" x="0" y="0" width="64" height="48" filterUnits="userSpaceOnUse" color-interpolation-filters="sRGB"><feDropShadow dx="6" dy="6" stdDeviation="0" flood-color="#000"/></filter>
<clipPath id="c"><rect x="8" y="8" width="34" height="24"/></clipPath>
<mask id="m"><rect x="8" y="8" width="34" height="24" fill="#fff"/></mask></defs>{body}</svg>"##
            );
            let (off, _, first) = faded_bad(&svg);
            assert!(
                off <= 4,
                "file {n}: {off} pixels otherwise, the first {first:?}"
            );
        }
        // One the frame does not reach is a layer wearing its shadow.
        let clear = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="48"><defs>
<filter id="f" x="28" y="16" width="34" height="30" filterUnits="userSpaceOnUse"><feDropShadow dx="2" dy="2" stdDeviation="0" flood-color="#000"/></filter>
<clipPath id="c"><rect x="0" y="0" width="64" height="48"/></clipPath></defs><g clip-path="url(#c)"><g filter="url(#f)">{shape}</g></g></svg>"##
        );
        let imported = import_svg(clear.as_bytes()).unwrap();
        assert!(
            imported.groups.is_empty(),
            "{} groups",
            imported.groups.len()
        );
    }

    /// A rule of many steps down over groups nested deep is read by trying
    /// every way its steps fall among an element's ancestors: fourteen
    /// steps over thirty-two groups, 377 bytes, held the page for most of a
    /// minute. Refused in words; eight over twenty reads at once.
    /// Soft masks and patterns are drawn within one budget for the whole
    /// file: held to each alone, three hundred masked rectangles in 40 KB
    /// asked for gigabytes and stopped the engine. Past it, the rest are
    /// drawn coarser, and that is said.
    #[test]
    fn many_soft_masks_are_held_to_one_budget() {
        let mut svg = String::from(
            "<svg xmlns='http://www.w3.org/2000/svg' width='400' height='400'><defs><linearGradient id='g'><stop offset='0' stop-color='white'/><stop offset='1' stop-color='black'/></linearGradient>",
        );
        for i in 0..40 {
            svg.push_str(&format!(
                "<mask id='m{i}' maskUnits='userSpaceOnUse' x='0' y='0' width='400' height='400'><rect width='400' height='400' fill='url(#g)'/></mask>"
            ));
        }
        svg.push_str("</defs>");
        for i in 0..40 {
            svg.push_str(&format!(
                "<rect width='400' height='400' fill='red' mask='url(#m{i})'/>"
            ));
        }
        // And many more, all wearing the last: past the budget each is
        // drawn smaller still, so the whole does not grow with how many.
        for _ in 0..1500 {
            svg.push_str("<rect width='400' height='400' fill='red' mask='url(#m39)'/>");
        }
        svg.push_str("</svg>");
        let got = import_svg(svg.as_bytes()).expect("it comes in");
        let pixels: usize = got.masks.iter().map(|m| m.rgba.len() / 4).sum();
        // 40 of 160,000 pixels each is 6.4 million, past the test's 4; the
        // rest at a small tile's each came to a hundred million.
        assert!(pixels < 6_500_000, "{pixels} mask pixels in all");
        assert!(
            got.notes.iter().any(|n| n.contains("drawn coarser")),
            "{:?}",
            got.notes
        );
    }

    /// A drawing carried inside an SVG as a picture is asked what the
    /// file is asked: wrapped as one, groups a thousand deep crashed the
    /// tab and a slow style rule held the engine forty seconds. Left out
    /// and said; the file around it still comes in.
    /// A stroked path of several open pieces comes in as open lines, each
    /// with its own ends: every piece after the first came in closed, and
    /// an icon's second chevron was a triangle.
    #[test]
    fn a_path_of_open_pieces_comes_in_as_open_lines() {
        let svg = br#"<svg xmlns='http://www.w3.org/2000/svg' width='60' height='60'><path d='M10 10 L30 30 L10 50 M30 10 L50 30 L30 50' fill='none' stroke='black' stroke-width='4' stroke-linecap='round'/></svg>"#;
        let got = import_svg(svg).expect("it comes in");
        let open: Vec<bool> = got
            .shapes
            .iter()
            .filter_map(|n| match &n.kind {
                NodeKind::Vector {
                    shape:
                        VectorShape::Path {
                            closed, subpaths, ..
                        },
                    ..
                } => Some(!closed && subpaths.is_empty()),
                _ => None,
            })
            .collect();
        assert_eq!(open, vec![true, true], "two open lines");
    }

    /// A path written to fifteen places, as chart scripts write one, comes
    /// in: the decimals after a command letter were read as a number of
    /// their own, and the file was refused for saying 10^14.
    #[test]
    fn a_path_written_to_many_places_comes_in() {
        let svg = "<svg xmlns='http://www.w3.org/2000/svg' width='100' height='100'><path d='M10.123456789012345,20.98765432109876L80.55555555555555,20.1M-0.5,-0.25L+1.5,2' stroke='black'/></svg>";
        assert!(import_svg(svg.as_bytes()).is_ok());
        let past = "<svg xmlns='http://www.w3.org/2000/svg' width='100' height='100'><rect width='1e40' height='5'/></svg>";
        assert!(
            import_svg(past.as_bytes()).is_err(),
            "a number past reason is still refused"
        );
        // And however compactly it is written: after a digit, after a
        // command, after a second point, in a transform.
        for (attr, value) in [
            ("d", "M0,50C50,0 100-1e20 100,50"),
            ("d", "M0,0C1e20,0 1,1 2,2"),
            ("d", "M0,0L1.5.5e20,3"),
            ("transform", "translate(5-1e30)"),
            // And outside path data: in a style, a list, in a unit.
            ("style", "transform:scale(1.5.5e20)"),
            ("stroke-width", "1.5.5e20"),
            ("stroke-width", "99999999999cm"),
            ("letter-spacing", "900000000em"),
        ] {
            let path = if attr == "d" {
                format!("<path d='{value}' stroke='black'/>")
            } else {
                format!("<path {attr}='{value}' d='M0,0L5,5' stroke='black'/>")
            };
            let svg = format!(
                "<svg xmlns='http://www.w3.org/2000/svg' width='100' height='100'>{path}</svg>"
            );
            let started = std::time::Instant::now();
            let said = import_svg(svg.as_bytes())
                .err()
                .map(|e| e.to_string())
                .unwrap_or_default();
            assert!(said.contains("past anything"), "{attr}='{value}': {said}");
            assert!(started.elapsed().as_secs_f32() < 2.0);
        }
        assert_eq!(
            path_numbers("M10.5-3.25.5e2L1e1,2").collect::<Vec<_>>(),
            vec![10.5, -3.25, 0.5e2, 10.0, 2.0]
        );
        // What a `url(…)` names is a name: an id written as a UUID is
        // no number, and the file comes in.
        let named = "<svg xmlns='http://www.w3.org/2000/svg' width='100' height='100'><defs><linearGradient id='g-ab12-345678901234'><stop offset='0' stop-color='red'/><stop offset='1' stop-color='blue'/></linearGradient></defs><rect width='50' height='50' fill='url(#g-ab12-345678901234)' style='fill:url(\"#g-ab12-345678901234\")'/></svg>";
        assert!(import_svg(named.as_bytes()).is_ok());
        assert_eq!(
            numbers_in("1.5.5e2 2cm #1e3cm0").collect::<Vec<_>>(),
            vec![1.5, 0.5e2, 2.0 * 96.0 / 2.54]
        );
    }

    /// A nonzero fill of rings lying along one another, one wound
    /// against the rest, fills what the file fills: two boxes sharing a
    /// top edge, the first with a slot cut in it, came in with their
    /// overlap a hole.
    #[test]
    fn rings_along_one_another_fill_as_the_file_does() {
        let svg = "<svg xmlns='http://www.w3.org/2000/svg' width='200' height='140'><path d='M20 20 H120 V120 H20 Z M30 60 V70 H110 V60 Z M80 20 H180 V120 H80 Z' fill='black'/></svg>";
        let page = chitrakar_render::render(&brought_in(svg, 200, 140)).unwrap();
        for (x, y, filled) in [
            (100u32, 40u32, true),
            (100, 65, true),
            (50, 65, false),
            (150, 100, true),
            (25, 25, true),
        ] {
            let a = page.get(x, y).a;
            assert!(
                (a > 0.9) == filled,
                "at {x},{y} the page has {a} where the file is {}",
                if filled { "filled" } else { "clear" }
            );
        }
    }

    /// Traced off the grid where it must be, a fill kept in the file's own
    /// small units is traced to a fraction of a page pixel, not of a unit:
    /// a round hole came in a polygon, with slivers between fill and
    /// stroke.
    #[test]
    fn a_fill_in_small_units_is_traced_finely() {
        let svg = "<svg xmlns='http://www.w3.org/2000/svg' width='1000' height='420' viewBox='0 0 10 7' preserveAspectRatio='none'><path d='M1 1 H6 V6 H1 Z M1.5 3 V3.5 H5.5 V3 Z M4 1 H9 V6 H4 Z M6.5 4.5 A1.5 1.5 0 1 0 9.5 4.5 A1.5 1.5 0 1 0 6.5 4.5 Z' fill='black' stroke='red' stroke-width='0.03'/></svg>";
        let (w, h) = (1000u32, 420u32);
        let page = chitrakar_render::render(&brought_in(svg, w, h)).unwrap();
        let tree = usvg::Tree::from_data(svg.as_bytes(), &usvg::Options::default()).unwrap();
        let mut theirs = resvg::tiny_skia::Pixmap::new(w, h).unwrap();
        resvg::render(
            &tree,
            resvg::tiny_skia::Transform::identity(),
            &mut theirs.as_mut(),
        );
        let mut off = 0;
        for y in 0..h {
            for x in 0..w {
                let ours = (page.get(x, y).a * 255.0) as i32;
                let want = theirs.pixel(x, y).unwrap().alpha() as i32;
                if (ours - want).abs() > 100 {
                    off += 1;
                }
            }
        }
        assert!(off < 600, "{off} pixels differ from the file's own");
    }

    /// A see-through stroke of several pieces is seen through once: each
    /// piece carrying the stroke's own fade, a plus's crossing was laid
    /// twice and came in darker than its arms. And a gradient stroke is
    /// laid on every piece, across the box of them all, as the file
    /// paints it: on the last piece alone, the first came in flat.
    #[test]
    fn a_stroke_of_several_pieces_is_one_paint() {
        let draw = |svg: &str, w: u32, h: u32| {
            let tree = usvg::Tree::from_data(svg.as_bytes(), &usvg::Options::default()).unwrap();
            let mut pix = resvg::tiny_skia::Pixmap::new(w, h).unwrap();
            resvg::render(
                &tree,
                resvg::tiny_skia::Transform::identity(),
                &mut pix.as_mut(),
            );
            pix
        };
        for fade in ["stroke-opacity='0.5'", "opacity='0.5'"] {
            let svg = format!(
                "<svg xmlns='http://www.w3.org/2000/svg' width='100' height='100'><path d='M20 50 L80 50 M50 20 L50 80' fill='none' stroke='blue' stroke-width='10' {fade}/></svg>"
            );
            let page = chitrakar_render::render(&brought_in(&svg, 100, 100)).unwrap();
            let (arm, crossing) = (page.get(30, 50), page.get(50, 50));
            assert!(
                (arm.a - 0.5).abs() < 0.02 && (crossing.a - arm.a).abs() < 0.02,
                "with {fade}, the crossing ({crossing:?}) is as light as an arm ({arm:?})"
            );
        }
        let svg = "<svg xmlns='http://www.w3.org/2000/svg' width='120' height='100'><defs><linearGradient id='g'><stop offset='0' stop-color='red'/><stop offset='1' stop-color='blue'/></linearGradient></defs><path d='M10 30 L60 30 M60 80 L110 80' fill='none' stroke='url(#g)' stroke-width='12'/></svg>";
        let doc = brought_in(svg, 120, 100);
        let flat = doc.nodes().any(|(_, n)| {
            matches!(
                &n.kind,
                NodeKind::Vector {
                    stroke: Some(_),
                    ..
                }
            )
        });
        assert!(!flat, "no piece is left a flat stroke");
        let page = chitrakar_render::render(&doc).unwrap();
        let theirs = draw(svg, 120, 100);
        for (x, y) in [
            (15u32, 30u32),
            (35, 30),
            (55, 30),
            (65, 80),
            (85, 80),
            (105, 80),
        ] {
            let ours = page.get(x, y).to_srgb8();
            let p = theirs.pixel(x, y).unwrap();
            let want = [p.red(), p.green(), p.blue()];
            assert!(
                (0..3).all(|c| (ours[c] as i32 - want[c] as i32).abs() <= 16),
                "at {x},{y} the page has {ours:?} where the file has {want:?}"
            );
        }
    }

    #[test]
    fn a_drawing_carried_as_a_picture_is_checked_as_a_file() {
        let wrap = |inner: &str| {
            format!(
                "<svg xmlns='http://www.w3.org/2000/svg' width='40' height='40'><rect width='10' height='10' fill='red'/><image width='20' height='20' href='data:image/svg+xml;base64,{}'/></svg>",
                crate::svg::base64_for_tests(inner.as_bytes())
            )
        };
        let deep = format!(
            "<svg xmlns='http://www.w3.org/2000/svg' width='20' height='20'>{}<rect width='10' height='10'/>{}</svg>",
            "<g>".repeat(1000),
            "</g>".repeat(1000)
        );
        let slow = format!(
            "<svg xmlns='http://www.w3.org/2000/svg' width='20' height='20'><style>x{}{{fill:red}}</style>{}<rect width='10' height='10'/>{}</svg>",
            " g".repeat(14),
            "<g>".repeat(32),
            "</g>".repeat(32)
        );
        for inner in [deep, slow] {
            let started = std::time::Instant::now();
            let got = import_svg(wrap(&inner).as_bytes()).expect("the file around it comes in");
            assert!(started.elapsed().as_secs_f32() < 2.0, "read at once");
            assert!(!got.shapes.is_empty(), "with its own shapes");
            assert!(
                got.notes.iter().any(|n| n.contains("carries as a picture")),
                "{:?}",
                got.notes
            );
        }
        // A drawing of no stated kind whose bytes look a little like a
        // picture's is checked all the same.
        let deep_groups = format!(
            "{}<rect width='10' height='10'/>{}",
            "<g>".repeat(1000),
            "</g>".repeat(1000)
        );
        let inner = format!(
            "<svg a='WEBP' xmlns='http://www.w3.org/2000/svg' width='20' height='20'>{deep_groups}</svg>"
        );
        let inner = crate::svg::base64_for_tests(inner.as_bytes());
        for kind in ["text/plain;base64", ";base64"] {
            let file = format!(
                "<svg xmlns='http://www.w3.org/2000/svg' width='40' height='40'><rect width='10' height='10' fill='red'/><image width='20' height='20' href='data:{kind},{inner}'/></svg>"
            );
            let got = import_svg(file.as_bytes()).expect("the file around it comes in");
            assert!(
                got.notes.iter().any(|n| n.contains("carries as a picture")),
                "{kind}: {:?}",
                got.notes
            );
        }
        // Drawings in drawings stop a few deep.
        let mut nested = "<svg xmlns='http://www.w3.org/2000/svg' width='10' height='10'><rect width='5' height='5'/></svg>".to_string();
        for _ in 0..10 {
            nested = wrap(&nested);
        }
        let got = import_svg(nested.as_bytes()).expect("comes in");
        assert!(
            got.notes.iter().any(|n| n.contains("more than four deep")),
            "{:?}",
            got.notes
        );
    }

    #[test]
    fn a_style_rule_reaching_down_too_many_ways_is_refused() {
        let nested = |depth: usize, steps: usize| {
            format!(
                "<svg xmlns='http://www.w3.org/2000/svg' width='20' height='20'><style>x{}{{fill:red}}</style>{}<rect width='10' height='10'/>{}</svg>",
                " g".repeat(steps),
                "<g>".repeat(depth),
                "</g>".repeat(depth)
            )
        };
        let said = past_reason(nested(32, 14).as_bytes()).expect("refused");
        assert!(said.contains("style rule"), "{said}");
        // Behind a comment that holds a brace, or inside an at-rule.
        for wrap in ["/*{*/ x", "@media screen { x"] {
            let hidden = nested(32, 14).replacen("<style>x", &format!("<style>{wrap}"), 1);
            assert!(past_reason(hidden.as_bytes()).is_some(), "{wrap}");
        }
        // Nor behind a semicolon or a comment's opening inside a quoted
        // attribute value, which are only a string's letters.
        let steps = " g".repeat(14);
        for sheet in [
            format!("x{steps}[a=\";\"]{{fill:red}}"),
            format!("g[b=\"/*\"]{{}} x{steps}{{fill:red}} g[c=\"*/\"]{{}}"),
        ] {
            let hidden = nested(32, 14).replacen(&format!("x{steps}{{fill:red}}"), &sheet, 1);
            assert!(hidden.contains(&sheet));
            assert!(past_reason(hidden.as_bytes()).is_some(), "{sheet}");
        }
        // Nor behind an apostrophe the reader does not take for a string.
        for before in ["a{fill:url(it's)}", "a{fill:f(')}", "a{fill:~'}"] {
            let hidden = nested(32, 14).replacen("<style>", &format!("<style>{before} "), 1);
            assert!(past_reason(hidden.as_bytes()).is_some(), "{before}");
        }
        // A comment holding a quote leaves what follows as it was.
        let quoted = nested(20, 8).replacen("<style>", "<style>/* it's */ ", 1);
        assert!(past_reason(quoted.as_bytes()).is_none());
        assert!(past_reason(nested(20, 8).as_bytes()).is_none());
        assert!(import_svg(nested(20, 8).as_bytes()).is_ok());
    }

    /// A dashed circle written as a rounded rect, its corners half its
    /// side, comes in with sides of no length; where its dashes come round
    /// to its start a mitre of no direction stood a spike three pixels
    /// into the ring.
    #[test]
    fn a_dashed_pill_has_no_spike_where_its_dashes_meet() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="60" height="60"><rect x="10" y="10" width="40" height="40" rx="20" stroke="#222" stroke-width="4" stroke-dasharray="8 4" fill="none"/></svg>"##;
        let drawn = chitrakar_render::render(&brought_in(svg, 60, 60)).unwrap();
        for y in 13..=15 {
            for x in 26..=35 {
                let a = drawn.get(x, y).to_srgb8()[3];
                assert!(a < 8, "inside the ring at ({x}, {y}): {a}");
            }
        }
    }

    /// Figma's own filters: a layer blur (the layer laid over nothing,
    /// then blurred), an inner shadow (the shape less its moved, blurred
    /// silhouette), the two shadows on one card, and a shadow with spread.
    /// They came in as nothing, without a word, and with an inner shadow
    /// beside it the drop shadow went too.
    #[test]
    fn figmas_blur_inner_shadow_and_spread_come_in() {
        use chitrakar_doc::Effect;
        let kinds = |svg: &str| {
            let imported = import_svg(svg.as_bytes()).unwrap();
            let fx: Vec<&'static str> = imported
                .shapes
                .iter()
                .flat_map(|s| s.effects.iter())
                .chain(imported.groups.iter().flat_map(|g| g.effects.iter()))
                .map(|e| match e {
                    Effect::Blur { .. } => "blur",
                    Effect::DropShadow { .. } => "drop",
                    Effect::InnerShadow { .. } => "inner",
                    _ => "other",
                })
                .collect();
            (fx, imported.notes)
        };
        let blur = r##"<svg width="120" height="80" viewBox="0 0 120 80" fill="none" xmlns="http://www.w3.org/2000/svg">
<g filter="url(#f)"><rect x="25" y="20" width="70" height="40" fill="#C2185B"/></g>
<defs><filter id="f" x="15" y="10" width="90" height="60" filterUnits="userSpaceOnUse" color-interpolation-filters="sRGB">
<feFlood flood-opacity="0" result="BackgroundImageFix"/>
<feBlend mode="normal" in="SourceGraphic" in2="BackgroundImageFix" result="shape"/>
<feGaussianBlur stdDeviation="2.5" result="effect1_foregroundBlur_1_2"/>
</filter></defs>
</svg>"##;
        let inner = r##"<svg width="120" height="80" viewBox="0 0 120 80" fill="none" xmlns="http://www.w3.org/2000/svg">
<g filter="url(#f)"><rect x="20" y="15" width="70" height="45" fill="#E8C547"/></g>
<defs><filter id="f" x="20" y="15" width="70" height="49" filterUnits="userSpaceOnUse" color-interpolation-filters="sRGB">
<feFlood flood-opacity="0" result="BackgroundImageFix"/>
<feBlend mode="normal" in="SourceGraphic" in2="BackgroundImageFix" result="shape"/>
<feColorMatrix in="SourceAlpha" type="matrix" values="0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 127 0" result="hardAlpha"/>
<feOffset dy="6"/>
<feGaussianBlur stdDeviation="3"/>
<feComposite in2="hardAlpha" operator="arithmetic" k2="-1" k3="1"/>
<feColorMatrix type="matrix" values="0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0.5 0"/>
<feBlend mode="normal" in2="shape" result="effect1_innerShadow_1_2"/>
</filter></defs>
</svg>"##;
        let both = r##"<svg width="140" height="100" viewBox="0 0 140 100" fill="none" xmlns="http://www.w3.org/2000/svg">
<g filter="url(#filter0_di_1_2)"><rect x="30" y="20" width="70" height="45" rx="6" fill="#E8C547"/></g>
<defs><filter id="filter0_di_1_2" x="22" y="16" width="86" height="61" filterUnits="userSpaceOnUse" color-interpolation-filters="sRGB">
<feFlood flood-opacity="0" result="BackgroundImageFix"/>
<feColorMatrix in="SourceAlpha" type="matrix" values="0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 127 0" result="hardAlpha"/>
<feOffset dy="4"/>
<feGaussianBlur stdDeviation="4"/>
<feComposite in2="hardAlpha" operator="out"/>
<feColorMatrix type="matrix" values="0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0.25 0"/>
<feBlend mode="normal" in2="BackgroundImageFix" result="effect1_dropShadow_1_2"/>
<feBlend mode="normal" in="SourceGraphic" in2="effect1_dropShadow_1_2" result="shape"/>
<feColorMatrix in="SourceAlpha" type="matrix" values="0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 127 0" result="hardAlpha"/>
<feOffset dy="-3"/>
<feGaussianBlur stdDeviation="2"/>
<feComposite in2="hardAlpha" operator="arithmetic" k2="-1" k3="1"/>
<feColorMatrix type="matrix" values="0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0.4 0"/>
<feBlend mode="normal" in2="shape" result="effect2_innerShadow_1_2"/>
</filter></defs>
</svg>"##;
        let spread = r##"<svg width="140" height="100" viewBox="0 0 140 100" fill="none" xmlns="http://www.w3.org/2000/svg">
<g filter="url(#filter0_d_1_2)"><rect x="30" y="20" width="70" height="45" rx="6" fill="#4A90E2"/></g>
<defs><filter id="filter0_d_1_2" x="18" y="12" width="94" height="69" filterUnits="userSpaceOnUse" color-interpolation-filters="sRGB">
<feFlood flood-opacity="0" result="BackgroundImageFix"/>
<feColorMatrix in="SourceAlpha" type="matrix" values="0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 127 0" result="hardAlpha"/>
<feMorphology radius="4" operator="dilate" in="SourceAlpha" result="effect1_dropShadow_1_2"/>
<feOffset dy="4"/>
<feGaussianBlur stdDeviation="2"/>
<feComposite in2="hardAlpha" operator="out"/>
<feColorMatrix type="matrix" values="0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0.35 0"/>
<feBlend mode="normal" in2="BackgroundImageFix" result="effect1_dropShadow_1_2"/>
<feBlend mode="normal" in="SourceGraphic" in2="effect1_dropShadow_1_2" result="shape"/>
</filter></defs>
</svg>"##;
        assert_eq!(kinds(blur).0, vec!["blur"], "a layer blur");
        assert_eq!(kinds(inner).0, vec!["inner"], "an inner shadow");
        assert_eq!(
            kinds(both).0,
            vec!["drop", "inner"],
            "a shadow and an inner shadow"
        );
        let (fx, notes) = kinds(spread);
        assert_eq!(fx, vec!["drop"], "a shadow with spread");
        assert!(notes.iter().any(|n| n.contains("spread")), "{notes:?}");
        // The inner shadow falls where Figma puts it: moved down, so it
        // lies along the top edge inside the shape. (How dark is the
        // engine's to say — it lays translucent colour in linear light,
        // a reader in the screen's values — so the side is asked, not
        // the shade.)
        let drawn = chitrakar_render::render(&brought_in(inner, 120, 80)).unwrap();
        let red = |x: u32, y: u32| drawn.get(x, y).to_srgb8()[0];
        assert!(
            red(55, 16) + 30 < red(55, 50),
            "darker at the top ({} against {})",
            red(55, 16),
            red(55, 50)
        );
        // And a filter it cannot read at all is said.
        let unread = r##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="40"><filter id="t"><feTurbulence baseFrequency="0.05"/></filter><rect x="5" y="5" width="30" height="30" fill="#36a" filter="url(#t)"/></svg>"##;
        let (_, notes) = kinds(unread);
        assert!(
            notes.iter().any(|n| n.contains("filter effect")),
            "{notes:?}"
        );
    }

    /// What the reader cannot be handed is refused before it is.
    ///
    /// A probe set one number at a time in this editor's own SVGs to an
    /// extreme, placing each and drawing it: twenty of four hundred and
    /// eighty stopped the program. Six were the reader's own — a text
    /// laid along a curve with a point out near 10³⁰ hung its layout, a
    /// picture a billion times wider than tall panicked it — which no
    /// change here can reach, and in the browser a panic cannot be
    /// caught. So the file is asked first (`past_reason`).
    #[test]
    fn a_number_past_any_drawing_is_refused_before_the_reader_sees_it() {
        let png = crate::encode_png(4, 4, &[200u8; 64]).unwrap();
        let b64 = crate::svg::base64_for_tests(&png);
        let curve = |m: &str| {
            format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="48" height="36"><defs><path id="g" d="M0,10 C10,0 20,20 30,{m}"/></defs><text font-size="8"><textPath href="#g">Hello world</textPath></text></svg>"##
            )
        };
        let picture = |w: &str, h: &str| {
            format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="48" height="36"><image width="{w}" height="{h}" href="data:image/png;base64,{b64}"/></svg>"##
            )
        };
        for (what, svg) in [
            ("a curve out at 1e30", curve("1e30")),
            ("and at -1e20", curve("-1e20")),
            (
                "a picture a billion times taller than wide",
                picture("2", "2e9"),
            ),
            ("or wider than tall", picture("2", "1e-9")),
        ] {
            let refused = import_svg(svg.as_bytes());
            assert!(refused.is_err(), "{what} is refused");
        }
        // Compressed is asked about the same, and a file made to unpack
        // for ever is refused rather than unpacked.
        let gz = |bytes: &[u8]| {
            use std::io::Write;
            let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            e.write_all(bytes).unwrap();
            e.finish().unwrap()
        };
        assert!(
            import_svg(&gz(curve("1e30").as_bytes())).is_err(),
            "compressed too"
        );
        let bomb = gz(&vec![b' '; (INFLATED_MOST + 1024) as usize]);
        assert!(bomb.len() < 1 << 20, "a small file ({} bytes)", bomb.len());
        assert!(import_svg(&bomb).is_err(), "that unpacks past any drawing");
        // And what is not a number is not asked about: a colour in hex
        // that reads like an exponent, names, and other programs' own
        // attributes. Nor is a billion itself, or a curve near the edge
        // of what a drawing holds.
        let fine = r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:inkscape="http://www.inkscape.org/namespaces/inkscape" width="48" height="36"><g id="layer1e99" inkscape:label="1e99" class="x2e40"><rect width="20" height="10" fill="#1e3000" data-n="9e99"/><rect x="1e9" width="1" height="1"/></g></svg>"##;
        assert!(
            import_svg(fine.as_bytes()).is_ok(),
            "names and colours open"
        );
        assert!(
            import_svg(curve("1e8").as_bytes()).is_ok(),
            "a curve far out opens"
        );
        assert!(
            import_svg(&gz(fine.as_bytes())).is_ok(),
            "and opens compressed"
        );
        // A font carried in the style sheet, as this editor's own SVGs
        // carry theirs: its base64 is not numbers, though `/40E9` reads
        // as one. A number in the sheet itself still is asked about.
        let sheet = |rule: &str| {
            format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="48" height="36"><style>{rule}</style><rect width="20" height="10"/></svg>"##
            )
        };
        assert!(
            import_svg(
                sheet("@font-face{font-family:F;src:url(data:font/ttf;base64,AAEAAA/40E9+1e300/AA==)}")
                    .as_bytes()
            )
            .is_ok(),
            "a font carried in the sheet opens"
        );
        assert!(
            import_svg(sheet("rect{stroke-width:1e30}").as_bytes()).is_err(),
            "a number past any drawing in the sheet does not"
        );
        assert!(
            import_svg(sheet("/* url( */ rect{stroke-width:1e30} /* ) */").as_bytes()).is_err(),
            "nor one hidden between a comment's url( and another's )"
        );
        assert!(
            import_svg(
                sheet("@font-face{font-family:F;src:URL(DATA:font/ttf;base64,AAEAAA/40E9+1e300/AA==)}")
                    .as_bytes()
            )
            .is_ok(),
            "URL( and DATA: in capitals, as CSS allows"
        );
    }

    /// What the reader survives, this importer has to as well — and
    /// numbers each within reason still multiply past it, as two groups
    /// each stretched a millionfold do. A shadow's blur was found by
    /// counting up from one, a step for every pixel of its width; and a
    /// soft mask was held to a number of pixels but not to a side, so one
    /// a trillion wide and two tall asked for a row no machine has.
    #[test]
    fn a_drawing_scaled_past_reason_comes_in_without_stopping_anything() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="48" height="36">
  <defs>
    <filter id="s"><feDropShadow dx="2" dy="2" stdDeviation="3"/></filter>
    <mask id="m" maskUnits="userSpaceOnUse" x="0" y="0" width="40" height="2"><rect width="40" height="2" fill="#777"/></mask>
  </defs>
  <g transform="scale(1e6 1)"><g transform="scale(1e6 1)">
    <rect width="30" height="20" fill="#c33" filter="url(#s)"/>
    <rect y="22" width="30" height="10" fill="#3c3" mask="url(#m)"/>
  </g></g>
</svg>"##;
        let started = std::time::Instant::now();
        let doc = brought_in(svg, 48, 36);
        let _ = chitrakar_render::render(&doc).unwrap();
        assert!(
            started.elapsed().as_secs() < 30,
            "and in reasonable time ({:?})",
            started.elapsed()
        );
    }

    /// This editor's own effects — a drop shadow, an outline and an inner
    /// shadow — go out as filters and come back as themselves.
    #[test]
    fn an_effect_exported_comes_back_as_itself() {
        use chitrakar_doc::Effect;
        // Soft, and then hardened: a spread goes out as a gain on the
        // shadow's coverage and comes back as the spread it was.
        for hard in [0.0, 0.6] {
            let mut doc = Document::new(64, 48, ColorMode::Rgb);
            let root = doc.root();
            let mut card = Node::vector(
                "card",
                VectorShape::Rect {
                    width: 30.0,
                    height: 20.0,
                    radius: 3.0,
                },
            );
            card.transform = chitrakar_doc::Transform::translation(14.0, 12.0);
            let ink = |r: f32, g: f32, b: f32| AuthoredColor::Srgb { r, g, b, a: 1.0 };
            if let NodeKind::Vector { fill, .. } = &mut card.kind {
                *fill = Some(ink(0.9, 0.5, 0.2));
            }
            card.effects = vec![
                Effect::DropShadow {
                    dx: 3.0,
                    dy: 4.0,
                    blur: 2.5,
                    color: ink(0.1, 0.1, 0.3),
                    opacity: 0.6,
                    spread: hard,
                },
                Effect::Outline {
                    width: 2.0,
                    color: ink(0.2, 0.7, 0.3),
                    opacity: 1.0,
                },
                Effect::InnerShadow {
                    dx: 1.0,
                    dy: 2.0,
                    blur: 1.5,
                    color: ink(0.0, 0.0, 0.0),
                    opacity: 0.5,
                    spread: hard / 2.0,
                },
            ];
            doc.apply(Command::AddNode {
                parent: root,
                index: 0,
                node: Box::new(card),
            })
            .unwrap();
            let svg = crate::export_svg(&doc).unwrap();
            let back = import_svg(svg.as_bytes()).unwrap();
            let fx = &back.shapes[0].effects;
            assert_eq!(fx.len(), 3, "all three came back: {fx:?}");
            let spreads: Vec<f32> = fx
                .iter()
                .filter_map(|e| match e {
                    Effect::DropShadow { spread, .. } | Effect::InnerShadow { spread, .. } => {
                        Some(*spread)
                    }
                    _ => None,
                })
                .collect();
            assert!(
                spreads.len() == 2
                    && (spreads[0] - hard).abs() < 1e-4
                    && (spreads[1] - hard / 2.0).abs() < 1e-4,
                "the spreads came back: {spreads:?}"
            );
            let before = chitrakar_render::render(&doc).unwrap();
            let after = chitrakar_render::render(&brought_in(&svg, 64, 48)).unwrap();
            let worst = before
                .pixels
                .iter()
                .zip(&after.pixels)
                .map(|(p, q)| {
                    (p.r - q.r)
                        .abs()
                        .max((p.g - q.g).abs())
                        .max((p.b - q.b).abs())
                        .max((p.a - q.a).abs())
                })
                .fold(0.0f32, f32::max);
            assert!(
                worst < 0.02,
                "the page came back as it was, worst {worst}; {fx:?}"
            );
        }
    }

    /// A blur goes out as the layer blurred inside its filter, ahead of
    /// what is grown from it, and comes back as itself; a reader draws
    /// it as the engine does. And a blur another tool wrote — one
    /// `feGaussianBlur` on one element, which is how a layer out of focus
    /// is said in SVG — comes in as the layer's blur rather than being
    /// passed over, which left the element sharp.
    #[test]
    fn a_blur_goes_out_and_comes_back_and_a_foreign_one_comes_in() {
        use chitrakar_doc::Effect;
        let ink = |r: f32, g: f32, b: f32| AuthoredColor::Srgb { r, g, b, a: 1.0 };
        let page = |effects: Vec<Effect>| {
            let mut doc = Document::new(64, 48, ColorMode::Rgb);
            let root = doc.root();
            let mut disc = Node::vector("disc", VectorShape::Ellipse { rx: 15.3, ry: 11.6 });
            disc.transform = chitrakar_doc::Transform::translation(14.4, 11.7);
            if let NodeKind::Vector { fill, .. } = &mut disc.kind {
                *fill = Some(ink(0.9, 0.1, 0.2));
            }
            disc.effects = effects;
            for (index, node) in [disc].into_iter().enumerate() {
                doc.apply(Command::AddNode {
                    parent: root,
                    index,
                    node: Box::new(node),
                })
                .unwrap();
            }
            doc
        };
        let engine_draws = |doc: &Document| -> Vec<[u8; 4]> {
            let s = chitrakar_render::render(doc).unwrap();
            s.pixels.iter().map(|p| p.to_srgb8()).collect()
        };
        // Coverage everywhere, and colour where the layer is solid: over
        // a page, a reader lays a soft edge in sRGB and the engine in
        // linear light, which is a difference of compositing and not of
        // blurring (the other reader checks compare coverage for the same
        // reason); and a reader keeps a faint pixel's colour in eight bits
        // premultiplied, and moves a part-covered pixel's colour by its curve.
        let parted = |a: &[[u8; 4]], b: &[[u8; 4]]| {
            a.iter()
                .zip(b)
                .map(|(p, q)| {
                    let cover = p[3].abs_diff(q[3]);
                    if p[3] > 250 && q[3] > 250 {
                        cover.max((0..3).map(|k| p[k].abs_diff(q[k])).max().unwrap())
                    } else {
                        cover
                    }
                })
                .max()
                .unwrap()
        };
        let shadow = Effect::DropShadow {
            dx: 2.0,
            dy: 3.0,
            blur: 3.0,
            color: ink(0.1, 0.1, 0.6),
            opacity: 0.8,
            spread: 0.0,
        };
        // Wide enough that a reader blurs by three boxes as the engine
        // does: under a deviation of two it takes another curve, whose
        // tail is its own.
        for effects in [
            vec![Effect::Blur { sigma: 2.5 }],
            vec![shadow.clone(), Effect::Blur { sigma: 2.5 }],
        ] {
            let doc = page(effects.clone());
            let svg = crate::export_svg(&doc).unwrap();
            let ours = engine_draws(&doc);
            let sharp = engine_draws(&page(vec![]));
            assert!(parted(&ours, &sharp) > 60, "the engine blurs it");
            let theirs = reader_draws(&svg, 64, 48);
            // Where a shadow shows through the blurred layer's soft edge
            // the two are mixed, which a reader does its own way; what
            // they cover is the blur's and the shadow's reach.
            let gap = if effects.len() == 1 {
                parted(&ours, &theirs)
            } else {
                ours.iter()
                    .zip(&theirs)
                    .map(|(p, q)| p[3].abs_diff(q[3]))
                    .max()
                    .unwrap()
            };
            assert!(
                gap <= 4,
                "a reader draws the blur the engine draws: {gap}; {effects:?}"
            );
            let back = brought_in(&svg, 64, 48);
            let id = back.children_of(back.root()).unwrap()[0];
            let fx = &back.node(id).unwrap().effects;
            assert!(
                fx.iter().any(|e| matches!(e, Effect::Blur { .. })) && fx.len() == effects.len(),
                "it came back as itself: {fx:?}"
            );
            let gap = parted(&ours, &engine_draws(&back));
            assert!(gap <= 3, "and the page came back as it was: {gap}");
        }
        // Another tool's. The engine blurs by three boxes of a whole
        // radius, so a deviation between two of them comes in as the
        // nearer; this one a reader also takes as three boxes of seven.
        let foreign = r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="48" viewBox="0 0 64 48"><defs><filter id="soft" x="-1" y="-1" width="3" height="3"><feGaussianBlur stdDeviation="3.5"/></filter></defs><rect x="16" y="12" width="30" height="22" fill="#2050d0" filter="url(#soft)"/></svg>"##;
        let doc = brought_in(foreign, 64, 48);
        let blurred = doc
            .nodes()
            .filter(|(_, n)| n.effects.iter().any(|e| matches!(e, Effect::Blur { .. })))
            .count();
        assert_eq!(blurred, 1, "the rectangle came in out of focus");
        let gap = parted(&engine_draws(&doc), &reader_draws(foreign, 64, 48));
        assert!(gap <= 4, "as the reader draws it: {gap}");
    }

    /// Colour overlays go out as the layer recoloured inside its filter
    /// and come back as themselves, beside a shadow, in the order they
    /// were taken: a reader draws the recoloured layer with no ring of
    /// its old colour at the soft edge, and the page brought back in is
    /// the page that went out.
    #[test]
    fn a_colour_overlay_exported_comes_back_as_itself() {
        use chitrakar_doc::Effect;
        let ink = |r: f32, g: f32, b: f32| AuthoredColor::Srgb { r, g, b, a: 1.0 };
        let page = |effects: Vec<Effect>| {
            let mut doc = Document::new(64, 48, ColorMode::Rgb);
            let root = doc.root();
            let mut ground = Node::vector(
                "ground",
                VectorShape::Rect {
                    width: 64.0,
                    height: 48.0,
                    radius: 0.0,
                },
            );
            if let NodeKind::Vector { fill, .. } = &mut ground.kind {
                *fill = Some(ink(0.0, 0.0, 0.0));
            }
            let mut disc = Node::vector("disc", VectorShape::Ellipse { rx: 19.3, ry: 14.6 });
            disc.transform = chitrakar_doc::Transform::translation(12.4, 9.7);
            if let NodeKind::Vector { fill, .. } = &mut disc.kind {
                *fill = Some(ink(1.0, 0.0, 0.0));
            }
            disc.effects = effects;
            for (index, node) in [ground, disc].into_iter().enumerate() {
                doc.apply(Command::AddNode {
                    parent: root,
                    index,
                    node: Box::new(node),
                })
                .unwrap();
            }
            doc
        };
        // Wholly blue on black: a reader's soft edge is blue at its
        // cover, with no red in it anywhere.
        let svg = crate::export_svg(&page(vec![Effect::ColorOverlay {
            color: ink(0.0, 0.0, 1.0),
            opacity: 1.0,
        }]))
        .unwrap();
        let tree = usvg::Tree::from_data(svg.as_bytes(), &usvg::Options::default()).unwrap();
        let mut drawn = resvg::tiny_skia::Pixmap::new(64, 48).unwrap();
        resvg::render(
            &tree,
            resvg::tiny_skia::Transform::identity(),
            &mut drawn.as_mut(),
        );
        let reddest = drawn.data().chunks(4).map(|p| p[0]).max().unwrap();
        let bluest = drawn.data().chunks(4).map(|p| p[2]).max().unwrap();
        assert!(
            reddest <= 2 && bluest > 250,
            "blue with no red ring: red {reddest}, blue {bluest}"
        );

        let shadow = Effect::DropShadow {
            dx: 2.0,
            dy: 3.0,
            blur: 1.5,
            color: ink(0.3, 0.3, 0.3),
            opacity: 0.8,
            spread: 0.0,
        };
        let doc = page(vec![
            shadow,
            Effect::ColorOverlay {
                color: ink(0.0, 0.0, 1.0),
                opacity: 0.5,
            },
            Effect::ColorOverlay {
                color: ink(0.0, 0.9, 0.1),
                opacity: 0.4,
            },
        ]);
        let svg = crate::export_svg(&doc).unwrap();
        let back = import_svg(svg.as_bytes()).unwrap();
        let fx = &back.shapes[1].effects;
        let overlays: Vec<f32> = fx
            .iter()
            .filter_map(|e| match e {
                Effect::ColorOverlay { opacity, .. } => Some(*opacity),
                _ => None,
            })
            .collect();
        assert!(
            fx.len() == 3
                && matches!(fx[0], Effect::DropShadow { .. })
                && overlays.len() == 2
                && (overlays[0] - 0.5).abs() < 1e-4
                && (overlays[1] - 0.4).abs() < 1e-4,
            "the shadow and both overlays, in turn: {fx:?}"
        );
        let before = chitrakar_render::render(&doc).unwrap();
        let after = chitrakar_render::render(&brought_in(&svg, 64, 48)).unwrap();
        let worst = before
            .pixels
            .iter()
            .zip(&after.pixels)
            .map(|(p, q)| {
                (p.r - q.r)
                    .abs()
                    .max((p.g - q.g).abs())
                    .max((p.b - q.b).abs())
            })
            .fold(0.0f32, f32::max);
        assert!(
            worst < 0.02,
            "the page came back as it was, worst {worst}; {fx:?}"
        );
    }

    /// A bevel goes out as light and comes back as a bevel, beside a
    /// shadow under it: the same light from the same side at the same
    /// height, a size and depth that draw the same, on a card on the page
    /// and on one in a group turned and scaled.
    #[test]
    fn a_bevel_exported_comes_back_as_itself() {
        use chitrakar_doc::Effect;
        let ink = |r: f32, g: f32, b: f32, a: f32| AuthoredColor::Srgb { r, g, b, a };
        let bevel = Effect::Bevel {
            size: 6.0,
            depth: 1.5,
            lx: -0.5,
            ly: -0.866,
            altitude: 35.0,
            highlight: ink(1.0, 1.0, 0.9, 1.0),
            shadow: ink(0.1, 0.0, 0.2, 0.6),
            opacity: 0.8,
        };
        let turned = chitrakar_doc::Transform {
            a: 0.0,
            b: 1.25,
            c: -1.25,
            d: 0.0,
            e: 60.0,
            f: 4.0,
        };
        let page = |space: Option<chitrakar_doc::Transform>, effects: Vec<Effect>| {
            let mut doc = Document::new(80, 64, ColorMode::Rgb);
            let root = doc.root();
            let mut card = Node::vector(
                "card",
                VectorShape::Rect {
                    width: 36.0,
                    height: 28.0,
                    radius: 4.0,
                },
            );
            card.transform = chitrakar_doc::Transform::translation(14.0, 12.0);
            if let NodeKind::Vector { fill, .. } = &mut card.kind {
                *fill = Some(ink(0.25, 0.45, 0.85, 1.0));
            }
            card.effects = effects;
            doc.apply(Command::AddNode {
                parent: root,
                index: 0,
                node: Box::new(card),
            })
            .unwrap();
            if let Some(space) = space {
                let id = doc.children_of(root).unwrap()[0];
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
            }
            doc
        };
        for space in [None, Some(turned)] {
            let doc = page(
                space,
                vec![
                    Effect::DropShadow {
                        dx: 2.0,
                        dy: 3.0,
                        blur: 2.0,
                        color: ink(0.0, 0.0, 0.0, 1.0),
                        opacity: 0.5,
                        spread: 0.0,
                    },
                    bevel.clone(),
                ],
            );
            let svg = crate::export_svg(&doc).unwrap();
            let back = import_svg(svg.as_bytes()).unwrap();
            let fx = &back.shapes[0].effects;
            assert!(
                matches!(fx[..], [Effect::DropShadow { .. }, Effect::Bevel { .. }]),
                "the shadow and the bevel came back: {fx:?}"
            );
            if space.is_none() {
                let Effect::Bevel {
                    size,
                    depth,
                    lx,
                    ly,
                    altitude,
                    opacity,
                    ..
                } = fx[1]
                else {
                    unreachable!()
                };
                // The same way, at a length of one: the length of the
                // direction says nothing.
                assert!(
                    (lx + 0.5).abs() < 0.01
                        && (ly + 0.866).abs() < 0.01
                        && (altitude - 35.0).abs() < 0.01
                        && (opacity - 0.8).abs() < 0.01
                        && (size - 6.0).abs() < 1.0
                        && (size * depth - 9.0).abs() < 0.01,
                    "{:?}",
                    fx[1]
                );
            }
            // Against the same card with nothing on it, whose turned and
            // scaled corners come back a little apart on their own.
            let bare = page(space, Vec::new());
            let edges = worst_apart(
                &bare,
                &brought_in(&crate::export_svg(&bare).unwrap(), 80, 64),
            );
            let worst = worst_apart(&doc, &brought_in(&svg, 80, 64));
            assert!(
                worst < edges.max(0.02) + 0.01,
                "the page came back as it was ({space:?}), worst {worst} (edges {edges}); {fx:?}"
            );
        }
    }

    /// How far apart two pictures of a page are at worst, premultiplied:
    /// a pixel nearly transparent has no colour worth comparing.
    fn worst_apart(a: &Document, b: &Document) -> f32 {
        let (p, q) = (
            chitrakar_render::render(a).unwrap(),
            chitrakar_render::render(b).unwrap(),
        );
        p.pixels
            .iter()
            .zip(&q.pixels)
            .map(|(p, q)| {
                (p.r * p.a - q.r * q.a)
                    .abs()
                    .max((p.g * p.a - q.g * q.a).abs())
                    .max((p.b * p.a - q.b * q.a).abs())
                    .max((p.a - q.a).abs())
            })
            .fold(0.0f32, f32::max)
    }

    fn outlined_card(opacity: f32) -> Document {
        let mut doc = Document::new(64, 48, ColorMode::Rgb);
        let root = doc.root();
        let mut card = Node::vector(
            "card",
            VectorShape::Rect {
                width: 30.0,
                height: 20.0,
                radius: 3.0,
            },
        );
        card.transform = chitrakar_doc::Transform::translation(14.0, 12.0);
        if let NodeKind::Vector { fill, .. } = &mut card.kind {
            *fill = Some(AuthoredColor::Srgb {
                r: 0.9,
                g: 0.5,
                b: 0.2,
                a: 1.0,
            });
        }
        card.opacity = opacity;
        card.effects = vec![chitrakar_doc::Effect::Outline {
            width: 2.0,
            color: AuthoredColor::Srgb {
                r: 0.2,
                g: 0.7,
                b: 0.3,
                a: 1.0,
            },
            opacity: 1.0,
        }];
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(card),
        })
        .unwrap();
        doc
    }

    /// A faded layer's outline comes back. A shape's fade goes to SVG as
    /// the fade of its paint and came back as the colour's own, and the
    /// engine measures an outline's edge from the layer's opacity — half
    /// of it — so the edge came back at half of full cover, which a shape
    /// at a third never reaches. The exporter writes the edge into the
    /// filter; read back from it, the fade is the layer's again.
    #[test]
    fn a_faded_layer_keeps_its_outline_through_svg() {
        for opacity in [0.3f32, 0.6] {
            let doc = outlined_card(opacity);
            let svg = crate::export_svg(&doc).unwrap();
            let back = import_svg(svg.as_bytes()).unwrap();
            let card = &back.shapes[0];
            assert!(
                (card.opacity - opacity).abs() < 1e-3,
                "the fade is the layer's again: {} for {opacity}",
                card.opacity
            );
            let NodeKind::Vector {
                fill: Some(fill), ..
            } = &card.kind
            else {
                panic!("a card with a fill");
            };
            assert!(
                (fill.alpha() - 1.0).abs() < 1e-3,
                "and out of its paint: {fill:?}"
            );
            let worst = worst_apart(&doc, &brought_in(&svg, 64, 48));
            assert!(
                worst < 0.02,
                "at {opacity} it came back as it was, worst {worst}"
            );
        }
        // At full opacity there is no fade to give back.
        let svg = crate::export_svg(&outlined_card(1.0)).unwrap();
        assert_eq!(import_svg(svg.as_bytes()).unwrap().shapes[0].opacity, 1.0);
    }

    /// An outline comes back as wide as it went, thin or wide enough for
    /// its corners to be rounded off in the file (`export_svg`).
    #[test]
    fn an_outline_comes_back_as_wide_as_it_was() {
        for want in [1.0f32, 2.5, 3.0, 12.0, 60.0, 300.0] {
            let mut doc = outlined_card(1.0);
            let id = doc.children_of(doc.root()).unwrap()[0];
            let mut effects = doc.node(id).unwrap().effects.clone();
            let chitrakar_doc::Effect::Outline { width, .. } = &mut effects[0] else {
                panic!("an outline");
            };
            *width = want;
            doc.apply(Command::SetEffects { id, effects }).unwrap();
            let svg = crate::export_svg(&doc).unwrap();
            let back = import_svg(svg.as_bytes()).unwrap();
            let [chitrakar_doc::Effect::Outline { width, .. }] = back.shapes[0].effects[..] else {
                panic!("one outline at {want}: {:?}", back.shapes[0].effects);
            };
            assert!((width - want).abs() < want * 1e-3, "{width} for {want}");
        }
    }

    /// A faded group holding faded shapes comes back as faded as it was:
    /// the edge its outline is written from is the group's opacity and what
    /// it holds, and read as the opacity alone the group came in at a
    /// quarter and what is in it at twice over.
    #[test]
    fn a_faded_groups_outline_over_faded_shapes_comes_back() {
        for (held, within) in [(0.5f32, 0.5f32), (0.5, 0.75), (1.0, 0.4), (0.8, 1.0)] {
            let mut doc = outlined_card(1.0);
            let root = doc.root();
            let card = doc.children_of(root).unwrap()[0];
            let outline = doc.node(card).unwrap().effects.clone();
            let group = doc.peek_next_id();
            let mut held_by = Node::group("held");
            held_by.opacity = held;
            for cmd in [
                Command::SetEffects {
                    id: card,
                    effects: Vec::new(),
                },
                Command::SetOpacity {
                    id: card,
                    opacity: within,
                },
                Command::AddNode {
                    parent: root,
                    index: 1,
                    node: Box::new(held_by),
                },
                Command::MoveNode {
                    id: card,
                    parent: group,
                    index: 0,
                },
                Command::SetEffects {
                    id: group,
                    effects: outline,
                },
            ] {
                doc.apply(cmd).unwrap();
            }
            let back = brought_in(&crate::export_svg(&doc).unwrap(), 64, 48);
            assert!(
                back.nodes().all(|(_, n)| n.opacity <= 1.0),
                "{held} over {within}: no layer more than solid"
            );
            let worst = worst_apart(&doc, &back);
            assert!(worst < 0.02, "{held} over {within}: {worst}");
        }
    }

    /// A group's effects over a layer with effects of its own come back,
    /// both. The layer's filter sits inside the group's in the file, and
    /// the group's effects were carried down to the one layer under it —
    /// which already had its own, and kept those instead.
    #[test]
    fn a_groups_effects_over_a_layers_own_come_back_both() {
        use chitrakar_doc::Effect;
        let mut doc = outlined_card(1.0);
        let root = doc.root();
        let card = doc.children_of(root).unwrap()[0];
        let outline = doc.node(card).unwrap().effects.clone();
        doc.apply(Command::SetEffects {
            id: card,
            effects: vec![Effect::DropShadow {
                dx: 3.0,
                dy: 4.0,
                blur: 1.5,
                color: AuthoredColor::Srgb {
                    r: 0.1,
                    g: 0.1,
                    b: 0.3,
                    a: 1.0,
                },
                opacity: 0.7,
                spread: 0.0,
            }],
        })
        .unwrap();
        let group = doc.peek_next_id();
        doc.apply(Command::AddNode {
            parent: root,
            index: 1,
            node: Box::new(Node::group("held")),
        })
        .unwrap();
        doc.apply(Command::MoveNode {
            id: card,
            parent: group,
            index: 0,
        })
        .unwrap();
        doc.apply(Command::SetEffects {
            id: group,
            effects: outline,
        })
        .unwrap();
        let svg = crate::export_svg(&doc).unwrap();
        let back = import_svg(svg.as_bytes()).unwrap();
        let kinds = |fx: &[Effect]| {
            fx.iter()
                .map(|e| match e {
                    Effect::DropShadow { .. } => "shadow",
                    Effect::Outline { .. } => "outline",
                    Effect::InnerShadow { .. } => "inner",
                    Effect::Bevel { .. } => "bevel",
                    Effect::ColorOverlay { .. } => "overlay",
                    Effect::Blur { .. } => "blur",
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            back.groups
                .iter()
                .map(|g| kinds(&g.effects))
                .collect::<Vec<_>>(),
            vec![vec!["outline"]],
            "the group's outline is the group's"
        );
        assert_eq!(
            kinds(&back.shapes[0].effects),
            vec!["shadow"],
            "the shadow the card's"
        );
        // The page as it was: the geometry to a hundredth or so, judged
        // with the effects off — the card comes back as a path, whose
        // corners are a flattened arc rather than the rounded
        // rectangle's own, and the outline, grown from where the
        // group's silhouette is half covered, stands a pixel over
        // wherever the shadow's blur lands a pixel within a hair of
        // half. With the effects on, that is a few pixels of feather
        // beside the band, and no more.
        let back = brought_in(&svg, 64, 48);
        let bare = |doc: &Document| {
            let mut bare = doc.clone();
            let ids: Vec<_> = bare.nodes().map(|(id, _)| *id).collect();
            for id in ids {
                if !bare.node(id).unwrap().effects.is_empty() {
                    bare.apply(Command::SetEffects {
                        id,
                        effects: Vec::new(),
                    })
                    .unwrap();
                }
            }
            bare
        };
        let worst = worst_apart(&bare(&doc), &bare(&back));
        assert!(
            worst < 0.03,
            "and the page came back as it was, worst {worst}"
        );
        let (p, q) = (
            chitrakar_render::render(&doc).unwrap(),
            chitrakar_render::render(&back).unwrap(),
        );
        let apart = p
            .pixels
            .iter()
            .zip(&q.pixels)
            .filter(|(a, b)| (a.a - b.a).abs() > 0.03)
            .count();
        let worst = worst_apart(&doc, &back);
        assert!(
            apart <= 6 && worst < 0.3,
            "and with its effects on, all but a feather pixel or so ({apart} pixels apart by more than a hundredth, the worst by {worst})"
        );
    }

    /// Every blur comes back as it went out: from a filter in the page's
    /// units and from one in a space scaled by two.
    #[test]
    fn a_blur_exported_comes_back_as_it_went() {
        for scale in [1.0f32, 2.0] {
            let page = Page {
                at: usvg::Transform::from_scale(scale, scale),
                edge: std::cell::Cell::new(None),
                whole: std::cell::Cell::new(None),
                soft: None,
            };
            for k in 2..240 {
                let blur = k as f32 * 0.05;
                let back = page.blur(blur);
                assert!(
                    (back - blur * scale).abs() < 1e-3,
                    "a blur of {blur} at scale {scale} came back {back}"
                );
            }
        }
    }

    /// A filter not read that shows nothing of what it is laid on takes that
    /// with it: a shadow drawn by a black copy of the shape, a sheet of
    /// noise. One that shows it leaves it, and either is said.
    #[test]
    fn what_a_lost_filter_stands_for_is_not_drawn() {
        let layers = |filter: &str| {
            let svg = format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="48"><filter id="f">{filter}</filter><rect width="30" height="30" fill="red"/><rect id="black" width="40" height="40" filter="url(#f)"/></svg>"##
            );
            let doc = brought_in(&svg, 64, 48);
            let said = import_svg(svg.as_bytes()).unwrap().notes.len();
            (doc.children_of(doc.root()).unwrap().len(), said)
        };
        let noise = r#"<feTurbulence baseFrequency=".8"/><feColorMatrix values="0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 .15 0"/>"#;
        let cast = r#"<feOffset dy="2" in="SourceAlpha" result="o"/><feGaussianBlur stdDeviation="2" in="o" result="b"/><feComposite in="b" in2="SourceAlpha" operator="out"/><feColorMatrix values="0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 .5 0"/>"#;
        let lit = r#"<feTurbulence baseFrequency=".1" result="t"/><feDisplacementMap in="SourceGraphic" in2="t" scale="4"/>"#;
        let painted =
            r#"<feFlood flood-color="blue"/><feComposite in2="SourceAlpha" operator="in"/>"#;
        let inner = r#"<feGaussianBlur stdDeviation="4" in="SourceAlpha" result="a"/><feOffset dy="3" in="a" result="b"/><feComposite in="b" in2="SourceAlpha" operator="arithmetic" k2="-1" k3="1" result="c"/><feColorMatrix values="0 0 0 0 1 0 0 0 0 0 0 0 0 0 0 0 0 0 .8 0" in="c"/>"#;
        let relief = r#"<feGaussianBlur in="SourceAlpha" stdDeviation="3" result="b"/><feDiffuseLighting in="b" surfaceScale="3" lighting-color="red"><feDistantLight azimuth="225" elevation="45"/></feDiffuseLighting><feComposite operator="in" in2="SourceAlpha"/>"#;
        let goo = r#"<feGaussianBlur in="SourceAlpha" stdDeviation="3"/><feColorMatrix values="0 0 0 0 .1 0 0 0 0 .4 0 0 0 0 .8 0 0 0 20 -8"/>"#;
        for (filter, left) in [
            (noise, 1),
            (cast, 1),
            (inner, 1),
            (lit, 2),
            (painted, 2),
            (relief, 2),
            (goo, 2),
        ] {
            let (layers, said) = layers(filter);
            assert_eq!(layers, left, "{filter}");
            assert_eq!(said, 1, "{filter}");
        }
    }

    /// Sizes a file says in ways the reader does not take: a symbol's own, a
    /// use's in percent, a shape's in its style, and dashes measured by a
    /// length the shape is said to have.
    #[test]
    fn sizes_are_taken_as_a_file_means_them() {
        let page = |body: &str| {
            format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="100" viewBox="0 0 200 100">{body}</svg>"##
            )
        };
        let boxed = |body: &str| -> [f32; 4] {
            let doc = brought_in(&page(body), 200, 100);
            let all = doc
                .nodes()
                .map(|(id, _)| *id)
                .filter(|id| *id != doc.root());
            let mut out = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
            for id in all {
                if let Ok(chitrakar_render::Bounds::Rect(x0, y0, x1, y1)) =
                    chitrakar_render::node_bounds(&doc, id)
                {
                    out = [
                        out[0].min(x0),
                        out[1].min(y0),
                        out[2].max(x1),
                        out[3].max(y1),
                    ];
                }
            }
            out
        };
        let near = |body: &str, want: [f32; 4]| {
            let got = boxed(body);
            let off = got
                .iter()
                .zip(want)
                .map(|(a, b)| (a - b).abs())
                .fold(0.0, f32::max);
            assert!(off < 1.6, "{body}: {got:?}, want {want:?}");
        };
        let icon = r##"<symbol id="i" viewBox="0 0 10 10" width="20" height="20"><path d="M0 0H10V10H0Z"/></symbol>"##;
        near(
            &format!(r##"{icon}<use href="#i" x="5"/>"##),
            [5.0, 0.0, 25.0, 20.0],
        );
        near(
            &format!(r##"{icon}<use href="#i" x="25%" width="50%" height="50%"/>"##),
            [75.0, 0.0, 125.0, 50.0],
        );
        near(
            r##"<circle style="cx:50px;cy:40px;r:20px" cx="1"/>"##,
            [30.0, 20.0, 70.0, 60.0],
        );
        // A percentage in a symbol is of the symbol's own box, and so is one
        // in a drawing inside it.
        let badge = r##"<symbol id="b" viewBox="0 0 24 24"><rect x="25%" width="50%" height="100%"/></symbol>"##;
        near(
            &format!(r##"{badge}<use href="#b" width="96" height="96"/>"##),
            [24.0, 0.0, 72.0, 96.0],
        );
        let within = r##"<symbol id="b" viewBox="0 0 24 24"><svg x="50%" width="50%" height="50%" viewBox="0 0 4 4"><rect style="width:100%;height:50%"/></svg></symbol>"##;
        near(
            &format!(r##"{within}<use href="#b" width="96" height="96"/>"##),
            [48.0, 0.0, 96.0, 24.0],
        );
        // And one a symbol puts another by.
        let two = r##"<symbol id="b" viewBox="0 0 24 24"><use href="#d" x="50%" y="25%"/><use href="#t" x="25%" y="50%" width="50%" height="25%"/></symbol><defs><rect id="d" width="6" height="6"/></defs><symbol id="t" viewBox="0 0 2 1"><path d="M0 0H2V1H0Z"/></symbol>"##;
        near(
            &format!(r##"{two}<use href="#b" width="96" height="96"/>"##),
            [24.0, 24.0, 72.0, 72.0],
        );
        // A reset's `box-sizing` has nothing to do with where a shape is put.
        let reset = r##"<style>*{box-sizing:border-box}/* transform-box:fill-box */.a{transform:translate(40px,20px)}</style>"##;
        near(
            &format!(r##"{reset}<rect class="a" width="30" height="10"/>"##),
            [40.0, 20.0, 70.0, 30.0],
        );
        near(
            r##"<rect style="transform-box:fill-box;transform:rotate(9deg)" width="1" height="1"/><rect style="transform:translate(40px,20px)" width="30" height="10"/>"##,
            [0.0, 0.0, 70.0, 30.0],
        );
        let ring = sizes_as_meant(
            page(r##"<g stroke-dasharray="25 75"><circle r="50" pathLength="100"/></g><path pathLength="2" d="M0 0H30" style="stroke-dasharray:1;stroke-dashoffset:.5"/>"##)
                .as_bytes(),
        )
        .map(|b| String::from_utf8(b).unwrap())
        .unwrap();
        assert!(ring.contains("stroke-dasharray:78.5398"), "{ring}");
        assert!(
            ring.contains("stroke-dasharray:15;stroke-dashoffset:7.5"),
            "{ring}"
        );
        assert_eq!(
            sizes_as_meant(page(r##"<rect style="fill:red"/>"##).as_bytes()),
            None
        );
    }

    /// A clip said by the parts of a box is of the box a picture is given, not
    /// of all it was drawn over to fill it.
    #[test]
    fn a_pictures_clip_is_of_the_box_it_is_given() {
        let png = crate::encode_png(40, 20, &[200u8, 60, 20, 255].repeat(800)).unwrap();
        let png = crate::svg::base64_for_tests(&png);
        let clip = r##"<clipPath id="c" clipPathUnits="objectBoundingBox"><rect x=".25" width=".5" height="1"/></clipPath>"##;
        let ink = |body: &str| -> Vec<u32> {
            let svg = format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="80" height="80">{clip}{body}</svg>"##
            );
            let doc = brought_in(&svg, 80, 80);
            let page = chitrakar_render::render(&doc).unwrap();
            (0..80).filter(|x| page.get(*x, 40).a > 0.5).collect()
        };
        let image = |fit: &str, clip: &str| {
            format!(
                r##"<image x="20" y="20" width="40" height="40" preserveAspectRatio="{fit}" {clip} href="data:image/png;base64,{png}"/>"##
            )
        };
        let half: Vec<u32> = (30..50).collect();
        for fit in ["xMidYMid slice", "xMidYMid meet"] {
            for how in [r##"clip-path="url(#c)""##, r##"style="clip-path:url(#c)""##] {
                assert_eq!(ink(&image(fit, how)), half, "{fit}, {how}");
            }
            let grouped = format!(r##"<g clip-path="url(#c)">{}</g>"##, image(fit, ""));
            assert_eq!(ink(&grouped), half, "{fit}, in a group");
            // The one of its group a `switch` shows, and the first of it.
            let one = image(fit, r##"clip-path="url(#c)""##);
            assert_eq!(
                ink(&format!("<switch>{one}</switch>")),
                half,
                "{fit}, switched"
            );
            // A clip moved in the picture's own space, by a tenth of the page.
            for moved in [
                r##"transform="translate(8 0)""##,
                r##"style="transform:translate(8px,0)""##,
            ] {
                let placed = format!(
                    r##"<clipPath id="d" clipPathUnits="objectBoundingBox" {moved}><rect x=".25" width=".5" height="1"/></clipPath>{}"##,
                    image(fit, r##"clip-path="url(#d)""##)
                );
                let along: Vec<u32> = (38..58).collect();
                assert_eq!(ink(&placed), along, "{fit}, {moved}");
            }
        }
    }

    /// Drawn with itself, by however long a way round, a file opens with the
    /// circle cut, and does not run the reader's stack out; and one that only
    /// looks like it is left as it is.
    #[test]
    fn a_thing_drawn_with_itself_is_cut_loose() {
        let page = |body: &str| {
            format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" viewBox="0 0 200 200">{body}</svg>"##
            )
        };
        let shape = r##"<rect id="r" width="50" height="50"/>"##;
        let circles = [
            r##"<clipPath id="a" clip-path="url(#b)"><rect width="9" height="9"/></clipPath><clipPath id="b" clip-path="url(#c)"><rect width="9" height="9"/></clipPath><clipPath id="c" clip-path="url(#a)"><rect width="9" height="9"/></clipPath><rect width="20" height="20" clip-path="url(#a)"/>"##,
            r##"<g fill="url(#p)"><pattern id="p" patternUnits="userSpaceOnUse" width="4" height="4"><rect width="2" height="2" fill="green"/><rect x="2" width="2" height="2" stroke="blue"/></pattern><rect width="90" height="90"/></g>"##,
            r##"<linearGradient id="g" xlink:href="#h"/><linearGradient id="h" xlink:href="#g" spreadMethod="reflect"/><linearGradient id="k" xlink:href="#g" x2=".25"><stop offset="0" stop-color="white"/><stop offset="1"/></linearGradient><rect width="90" height="90" fill="url(#k)"/>"##,
            r##"<mask id="a"><rect width="9" height="9" fill="#fff" mask="url(#b)"/></mask><mask id="b"><g style="opacity:1;mask:url(#a)"><rect width="9" height="9" fill="#fff"/></g></mask><rect width="9" height="9" mask="url(#a)"/>"##,
            r##"<filter id="f"><feImage xlink:href="#q"/></filter><filter id="e"><feImage xlink:href="#z"/></filter><rect id="q" width="9" height="9" filter="url(#e)"/><rect id="z" width="9" height="9" filter="url(#f)"/>"##,
            r##"<pattern id="p" width="9" height="9" patternUnits="userSpaceOnUse"><rect width="4" height="4" fill="url(#o) red"/></pattern><pattern id="o" width="9" height="9" patternUnits="userSpaceOnUse"><g stroke="url(#p)"><path d="M0 0H9"/></g></pattern><rect width="90" height="90" fill="url(#p)"/>"##,
            r##"<symbol id="s"><use xlink:href="#t"/></symbol><symbol id="t"><rect width="3" height="3"/><use xlink:href="#s"/></symbol><use xlink:href="#s"/>"##,
        ];
        for body in circles {
            let svg = page(&format!("{body}{shape}"));
            let cut = circles_cut(svg.as_bytes()).unwrap().expect("a circle");
            assert!(circles_cut(&cut).unwrap().is_none(), "once is enough");
            let got = import_svg(svg.as_bytes());
            assert!(got.is_ok(), "{body}: {:?}", got.err());
        }
        let kept = without_named(
            "fill: url(#a) red; stroke:url(#b); clip-path: url('#c')",
            &["a", "c"],
        );
        assert_eq!(kept, "fill:red; stroke:url(#b); clip-path:none");
        // Said by a style sheet, it is outranked where it stands.
        for body in [
            r##"<style>.x, pattern > .y { fill: url(#p) }</style><pattern id="p" width="9" height="9"><rect class="y" width="4" height="4"/></pattern><rect class="x" width="9" height="9"/>"##,
            r##"<style>rect { mask: url(#m) !important }</style><mask id="m"><rect style="fill:#fff" width="4" height="4"/></mask><rect width="9" height="9"/>"##,
        ] {
            let cut = circles_cut(page(body).as_bytes())
                .unwrap()
                .expect("a circle");
            assert!(
                circles_cut(&cut).unwrap().is_none(),
                "{}",
                String::from_utf8_lossy(&cut)
            );
            assert!(import_svg(page(body).as_bytes()).is_ok());
        }
        for body in [
            r##"<g fill="url(#p)"><pattern id="p" width="4" height="4"><rect width="2" height="2" fill="green"/></pattern><rect width="90" height="90"/></g>"##,
            r##"<clipPath id="a" clip-path="url(#b)"><rect width="9" height="9"/></clipPath><clipPath id="b"><rect width="9" height="9"/></clipPath><g clip-path="url(#a)"><g clip-path="url(#b)"><rect width="9" height="9" clip-path="url(#a)"/></g></g>"##,
            // Hatched bars, by a rule that is not about the hatch's own.
            r##"<style>.bars rect{fill:url(#h)} .card > rect, #photo rect{mask:url(#m)}</style><pattern id="h" width="4" height="4"><rect width="2" height="4"/></pattern><mask id="m"><rect width="9" height="9" fill="#fff"/></mask><g class="bars"><rect width="9" height="9"/></g><g class="card"><rect width="9" height="9"/></g>"##,
            r##"<style>rect{fill:url(#h)} pattern rect{fill:red}</style><pattern id="h" width="4" height="4"><rect width="2" height="4"/></pattern><rect width="9" height="9"/>"##,
            r##"<style>rect{fill:url(#h)}</style><pattern id="h" width="4" height="4"><rect width="2" height="4" style="fill:blue"/></pattern><rect width="9" height="9"/>"##,
            r##"<style>rect{fill:url(#g)}</style><linearGradient id="g"><stop/></linearGradient><mask id="m"><rect width="9" height="9"/></mask><rect width="9" height="9" mask="url(#m)"/>"##,
        ] {
            assert!(
                circles_cut(page(body).as_bytes()).unwrap().is_none(),
                "{body}"
            );
        }
    }

    /// Text in a face the editor has is set in it, by its name or its
    /// family's; in one that is nowhere, it is said which.
    #[test]
    fn text_is_set_in_the_faces_there_are() {
        const MONO: &[u8] = include_bytes!("../../../app/public/fonts/DejaVuSansMono.ttf");
        chitrakar_render::text::register_font("Svg Ask Mono", MONO.to_vec()).unwrap();
        let wide = |family: &str| {
            let svg = format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 400 60"><text x="5" y="40" font-size="30" font-family="{family}">iiiiiiii</text></svg>"##
            );
            let got = import_svg(svg.as_bytes()).unwrap();
            let mut doc = Document::new(400, 60, chitrakar_color::ColorMode::Rgb);
            let (root, notes) = (doc.root(), got.notes.clone());
            let first = doc.peek_next_id();
            for cmd in got.into_commands(&mut doc, root, 0, first) {
                doc.apply(cmd).unwrap();
            }
            let b = chitrakar_render::node_bounds(&doc, doc.children_of(root).unwrap()[0]).unwrap();
            let chitrakar_render::Bounds::Rect(x0, _, x1, _) = b else {
                panic!("nothing drawn");
            };
            (x1 - x0, notes)
        };
        let (plain, said) = wide("Nowhere Sans");
        assert!(said.iter().any(|n| n.contains("Nowhere Sans")), "{said:?}");
        let (mono, said) = wide("svg ask mono, monospace");
        assert!(mono > plain * 1.6, "{mono} against {plain}");
        assert!(said.is_empty(), "{said:?}");
        assert!(wide("sans-serif").1.is_empty(), "a kind is no name");
    }

    /// A letter no font at hand has is said: it is drawn as a box.
    #[test]
    fn a_letter_no_font_has_is_said() {
        let notes = |words: &str| {
            let svg = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="40"><text x="4" y="30" font-size="20" font-family="sans-serif">{words}</text></svg>"#
            );
            import_svg(svg.as_bytes()).unwrap().notes.join("; ")
        };
        let said = notes("Tea \u{8336} \u{8336}");
        assert!(said.contains("no font here has (\u{8336})"), "{said}");
        assert_eq!(notes("Tea \u{3b1} \u{416}"), "");
    }
}
