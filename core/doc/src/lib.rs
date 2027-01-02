//! The Chitrakar document model.
//!
//! A document is a tree of live, non-destructive nodes (see docs/PLAN.md §2).
//! All mutation goes through [`Command`]s applied via [`Document::apply`],
//! which returns the inverse command — undo/redo falls out of that in
//! [`History`].

#[cfg(any(test, feature = "fixture"))]
pub mod fixture;
pub mod lut;
mod node;

pub use node::{
    bevel_light, bevel_shares, conic_turn, convex, focal_offset, focal_ramp, invert_axes,
    round_corners, spread_gain, stroke_align, stroke_lies_under, Adjustment, BevelLight, BlendMode,
    Developed, Effect, Filter, Gradient, GradientStop, Grading, Guide, Marker, Mask, MaskKind,
    Node, NodeKind, PaintStroke, Pin, Pinning, Projective, RasterRef, RawDevelop, Ring, Rounded,
    Spread, Stroke, StrokeAlign, StrokeCap, StrokeJoin, StyleRun, TextAlign, TextList, TextSpec,
    Transform, VectorShape, BASELINE_MOST, BEVEL_DEPTH_MOST, LUMA, MARKER_LENGTH, MARKER_REACH,
    MITER_LIMIT, SPREAD_MOST,
};

use chitrakar_color::ColorMode;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

/// Write a map with its keys in order.
///
/// A `HashMap` hands out its entries in whatever order its seed gives,
/// and that seed is fresh every run — so a document serialized twice
/// came out with its nodes in a different order each time, and a
/// `.chitra` saved twice was two different files holding the same work.
/// Nothing read it wrongly, but nothing could compare two saves either.
/// The map stays a hash map, which is what the lookups want; only what
/// goes on the page is ordered.
fn in_order<K, V, S>(map: &HashMap<K, V>, out: S) -> Result<S::Ok, S::Error>
where
    K: Ord + std::hash::Hash + serde::Serialize,
    V: serde::Serialize,
    S: serde::Serializer,
{
    let mut pairs: Vec<(&K, &V)> = map.iter().collect();
    pairs.sort_by(|a, b| a.0.cmp(b.0));
    out.collect_map(pairs)
}

std::thread_local! {
    /// While a document is written out for keeping
    /// ([`Document::leaving_out_unused`]), the pictures and kept files
    /// anything in it still points at: the rest are left out.
    static IN_USE: std::cell::RefCell<Option<InUse>> = const { std::cell::RefCell::new(None) };
}

/// What a document's layers, selection and kept regions point at.
#[derive(Debug, Default, Clone)]
pub struct InUse {
    pub pictures: std::collections::BTreeSet<String>,
    pub originals: std::collections::BTreeSet<String>,
}

fn pictures_in_use<V, S>(map: &BTreeMap<String, V>, out: S) -> Result<S::Ok, S::Error>
where
    V: serde::Serialize,
    S: serde::Serializer,
{
    IN_USE.with(|keep| match &*keep.borrow() {
        Some(keep) => out.collect_map(map.iter().filter(|(id, _)| keep.pictures.contains(*id))),
        None => out.collect_map(map),
    })
}

/// Whether none of the originals is one a layer uses — left out then, as
/// none at all is: written as `{}` once its last layer was deleted, the
/// manifest saved again without it, and a save was not its reopening's.
fn no_originals_in_use<V>(map: &BTreeMap<String, V>) -> bool {
    IN_USE.with(|keep| match &*keep.borrow() {
        Some(keep) => !map.keys().any(|id| keep.originals.contains(id)),
        None => map.is_empty(),
    })
}

fn originals_in_use<V, S>(map: &BTreeMap<String, V>, out: S) -> Result<S::Ok, S::Error>
where
    V: serde::Serialize,
    S: serde::Serializer,
{
    IN_USE.with(|keep| match &*keep.borrow() {
        Some(keep) => out.collect_map(map.iter().filter(|(id, _)| keep.originals.contains(*id))),
        None => out.collect_map(map),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct NodeId(pub u64);

/// The highest a layer's number may be, opened or given. The page names
/// layers by number and its numbers are exact only to 2^53; this is a
/// million short of that. One limit for both: at half of 2^53 for files
/// and nothing for new layers, a file opened just under it took two
/// layers and saved one it then refused to open. Here a document that
/// has numbered this many layers is refused another, in words, and every
/// file it can save it can open.
pub const LAST_SAFE_ID: u64 = (1 << 53) - (1 << 20);

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum DocError {
    #[error("unknown node id {0:?}")]
    UnknownNode(NodeId),
    #[error("this document has numbered as many layers as the editor can count; save it, and copy its layers into a new one")]
    OutOfNumbers,
    #[error("node {0:?} is not a group")]
    NotAGroup(NodeId),
    #[error("a layer that holds others and one that does not are not the same kind of layer: {0:?} cannot become the other")]
    KindHoldsChildren(NodeId),
    #[error("node {0:?} is not a paint layer")]
    NotAPaintLayer(NodeId),
    #[error("no stroke {index} on paint layer {id:?}, which has {len}")]
    NoSuchStroke {
        id: NodeId,
        index: usize,
        len: usize,
    },
    #[error("index {index} out of bounds for group {group:?} with {len} children")]
    IndexOutOfBounds {
        group: NodeId,
        index: usize,
        len: usize,
    },
    #[error("cannot remove the root group")]
    CannotRemoveRoot,
    #[error("cannot move {0:?} into its own subtree")]
    MoveIntoOwnSubtree(NodeId),
    #[error(
        "a page cannot be {0} × {1}: it can be up to {side} a side and {mp} megapixels",
        side = MAX_CANVAS_SIDE,
        mp = MAX_CANVAS_PIXELS / 1_000_000
    )]
    BadCanvasSize(u32, u32),
    #[error("that would make a copy of itself")]
    InstanceCycle,
    #[error("the layers are not a tree: one of them is inside itself, or in two places")]
    NotATree(NodeId),
    #[error("layers cannot be nested more than {limit} deep, copies of copies counted as nesting")]
    TooDeep { limit: usize },
    #[error("a layer cannot be placed that far out, or that large")]
    PlacedPastReason,
    #[error("the page itself cannot be moved, turned or scaled; its layers can")]
    PageHasNoPlace,
    #[error("the live copies would draw more layers than the editor can draw at once")]
    TooMuchToDraw,
    #[error("a layer wears at most {} effects", Effect::MOST_ON_A_LAYER)]
    TooManyEffects,
}

/// How large a page may be. The renderer's surface is sixteen bytes a
/// pixel, so the ceiling is what can actually be drawn rather than a
/// round number: a hundred million pixels is already a gigabyte and a
/// half of surface, and past that the wasm heap has nowhere to put it.
/// The per-side limit only keeps a page from being a thread.
pub const MAX_CANVAS_PIXELS: u64 = 100_000_000;
pub const MAX_CANVAS_SIDE: u32 = 30_000;

/// How deep the layers may nest.
///
/// Every walk over the tree that recurses is as deep as the tree is, and a
/// stack is not: the renderer's compositing, the check for a copy of
/// itself, the exporters. Ten thousand groups inside one another overflowed
/// it and took the process with it — which nobody builds by hand, and which
/// a file can say in a few kilobytes, and which the editor itself would
/// reach if something automated the nesting.
///
/// Two hundred and fifty six is far past anything a person nests — Photoshop
/// stops at ten — and it makes every one of those walks provably bounded,
/// which is worth more than a depth nobody will use.
pub const MAX_DEPTH: usize = 256;

/// The most layers drawing a document may take, a live copy counted as
/// everything it copies: far past a page of copies of a detailed
/// drawing, and short of what a few kilobytes of copies of copies made
/// to double at every level would ask for.
pub const MAX_DRAWN: u64 = 200_000;

/// What a file is opened with: five times what an edit inside copies is
/// held to, and a quarter as deep again, so a document the editor let be
/// made opens, while one made to double at every level is still refused.
/// It is a count of draws alone, so that deleting layers cannot take a
/// document that opened past it (held to a thousand draws a layer as
/// well, a file with fewer layers after a delete would not open again);
/// and every add is held short of it. At four million a file of 89
/// layers was let in and its first frame never finished.
pub const OPEN_DRAWN: u64 = 1_000_000;
pub const OPEN_DRAWN_DEPTH: usize = 320;

/// Whether a brush stroke's points and widths are numbers a page can
/// carry: a mask stroke three billion wide was taken, and undoing a resize
/// of the page after it stopped the engine.
/// Whether what a clone layer held to a photograph lays down is lifted off
/// that photograph and nothing round it, so that the two drawn by themselves
/// are what they are on the page.
fn takes_from_it_alone(photo: &Node, clone: &Node, strokes: &[PaintStroke]) -> bool {
    let NodeKind::Raster(r) = &photo.kind else {
        return false;
    };
    let Some(back) = photo.transform.inverted() else {
        return false;
    };
    let t = back.compose(clone.transform);
    let corners = r.corners.unwrap_or([
        [0.0, 0.0],
        [r.width as f32, 0.0],
        [r.width as f32, r.height as f32],
        [0.0, r.height as f32],
    ]);
    let far = |k: usize| {
        let of = corners.map(|c| c[k]);
        let least = of.iter().copied().fold(f32::INFINITY, f32::min);
        (least, of.iter().copied().fold(f32::NEG_INFINITY, f32::max))
    };
    let ((x0, x1), (y0, y1)) = (far(0), far(1));
    strokes.iter().filter(|s| !s.erase).all(|s| {
        s.points.iter().all(|[x, y]| {
            let (x, y) = (x + s.source[0], y + s.source[1]);
            let (x, y) = (t.a * x + t.c * y + t.e, t.b * x + t.d * y + t.f);
            x >= x0 && x <= x1 && y >= y0 && y <= y1
        })
    })
}

fn stroke_within_reason(stroke: &PaintStroke) -> bool {
    let fine = |v: f32| v.is_finite() && v.abs() <= 1e9;
    stroke.points.iter().flatten().all(|&v| fine(v))
        && stroke.radii.iter().all(|&r| fine(r) && r >= 0.0)
        && stroke.source.iter().all(|&v| fine(v))
        && stroke.clip.as_ref().is_none_or(|c| c.within_reason())
}

/// Whether a page of this size is one the engine could draw.
pub fn canvas_fits(width: u32, height: u32) -> bool {
    width > 0
        && height > 0
        && width <= MAX_CANVAS_SIDE
        && height <= MAX_CANVAS_SIDE
        && width as u64 * height as u64 <= MAX_CANVAS_PIXELS
}

/// The page a straighten leaves behind: the largest rectangle of the
/// page's own proportions that still fits inside it once it has been
/// turned. Straightening a photograph is turning it a little and then
/// cropping away the wedges of nothing the turn brings in at the
/// corners, and this is where that crop stops.
///
/// Both sides have to fit: turned by `t`, a rectangle `w` by `h` needs
/// `w·cos t + h·sin t` of room across and `w·sin t + h·cos t` down, so
/// the scale is whichever of the two the page can least afford.
pub fn straightened_size(width: u32, height: u32, degrees: f32) -> (u32, u32) {
    let (w, h) = (width.max(1) as f32, height.max(1) as f32);
    let t = degrees.to_radians().abs();
    let (s, c) = (t.sin().abs(), t.cos().abs());
    let k = (w / (w * c + h * s))
        .min(h / (w * s + h * c))
        .clamp(0.0, 1.0);
    (
        ((w * k).round() as u32).max(1),
        ((h * k).round() as u32).max(1),
    )
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocumentMeta {
    pub width: u32,
    pub height: u32,
    pub dpi: f32,
    pub color_mode: ColorMode,
}

/// Where a command made an edge, so the cycle check knows where to look.
enum Arrived {
    /// The layer itself — moved, or told to copy something else.
    Node(NodeId),
    /// The layer that has just become a child, named by where it landed.
    Child(NodeId, usize),
}

/// The scene graph. Nodes live in a flat arena keyed by [`NodeId`]; groups
/// hold ordered child-id lists (topmost child last, i.e. painter's order).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Document {
    pub meta: DocumentMeta,
    root: NodeId,
    #[serde(serialize_with = "in_order")]
    nodes: HashMap<NodeId, Node>,
    #[serde(serialize_with = "in_order")]
    children: HashMap<NodeId, Vec<NodeId>>,
    next_id: u64,
    /// Immutable, content-addressed pixel sources referenced by RasterRef
    /// nodes. Dimensions serialize with the manifest; the bytes live as
    /// separate files in the .chitra container and are restored on load.
    ///
    /// Ordered rather than hashed: the container writes one file per
    /// resource, in the order this hands them out, and a file written in
    /// a different order every run is a different file every run.
    #[serde(default, serialize_with = "pictures_in_use")]
    resources: BTreeMap<String, Resource>,
    /// CMYK press profile bytes (stored as profiles/cmyk.icc in the
    /// container) and the parsed transform. Authored CMYK values render
    /// through this when set; the naive preview formula otherwise.
    /// An upper bound on how deeply the layers nest, kept so that the
    /// commonest structural command need not walk the whole document to
    /// find out.
    ///
    /// A layer added to a group adds exactly one level below it, so the
    /// tree can grow by at most one per `AddNode` — which means that
    /// while this is comfortably under [`MAX_DEPTH`], the next one
    /// cannot break the limit and the walk that checks it is work
    /// nobody needs. A walk resets it to the truth; a removal leaves it
    /// where it was, which only ever costs an extra walk later.
    ///
    /// `None` is "not known", which is what a document read from a file
    /// is until something asks: a bound that is not an upper bound would
    /// skip a check that matters, so absence has to mean walk.
    #[serde(skip)]
    nesting: Option<usize>,
    /// The layers live copies are of, so that the count of what the
    /// copies draw is only asked of an edit inside one of them. `None` is
    /// "not known" (a document read from a file, a copy removed); one
    /// left over after its copy goes only ever costs a walk nobody
    /// needed. Asked of the whole document on every add, drawing a page's
    /// layers cost the square of them, and with a single copy anywhere
    /// pasting two thousand layers took seconds.
    #[serde(skip)]
    copied: Option<std::collections::HashSet<NodeId>>,
    /// About how many layers drawing the document takes (copies counted
    /// as all they copy): exact when last counted, a layer more for each
    /// one added since, and left high by a removal, which only ever asks
    /// for a count nobody needed. `None` is not known.
    #[serde(skip)]
    drawn: Option<u64>,
    /// Which group each layer is in — the child lists read the other
    /// way, kept so that asking a layer's parent is a lookup rather than
    /// a scan of every group's list. The session asks it twice per
    /// command (the space a layer is drawn in, on the way to its dirty
    /// region), which made every edit cost the whole document.
    ///
    /// Derived, so a file does not carry it: a document read from one
    /// has an empty map and builds it the first time it is asked, and
    /// the five places that change a child list keep it in step after
    /// that. `parents_match_the_child_lists_after_every_command` is what
    /// holds them to it.
    #[serde(skip)]
    parents: HashMap<NodeId, NodeId>,
    /// Whether `parents` has been built (a document made here starts
    /// with it; one read from a file builds it at its first change).
    /// Told by a flag, not by its length against the layers': a file
    /// with a layer nobody holds never matched, and was rebuilt on every
    /// question.
    #[serde(skip)]
    parents_built: bool,
    /// The map for a document read from a file and not yet changed, made
    /// at the first question and kept: built afresh for every question,
    /// a click on a just-opened document of five thousand layers took
    /// five seconds.
    #[serde(skip)]
    parents_read: std::sync::OnceLock<HashMap<NodeId, NodeId>>,
    /// Pictures a file holds that were too large to open beside the rest,
    /// kept as the file wrote them (their PNGs, by id) and not drawn, so a
    /// save writes them back as they came: left out, the next save lost
    /// them for good.
    #[serde(skip)]
    unread: HashMap<String, std::sync::Arc<Vec<u8>>>,
    /// Each of those at a smaller size, where there was room for that, to be
    /// drawn in its place: a page of twenty-four photographs opened with
    /// seven of them missing.
    #[serde(skip)]
    small: HashMap<String, Resource>,
    #[serde(skip)]
    cmyk_profile_bytes: Option<Vec<u8>>,
    #[serde(skip)]
    cmyk_cms: Option<chitrakar_color::CmykCms>,
    /// Straight lines the user placed to lay work out against. Document
    /// state, but not artwork: nothing renders or exports them. Additive.
    #[serde(default)]
    guides: Vec<Guide>,
    /// The colours this document is drawn in, kept by name. Not artwork
    /// either — a palette to pick from, so a page's colours are chosen
    /// once and reached for rather than typed again. Additive.
    #[serde(default)]
    swatches: Vec<Swatch>,
    /// Looks kept by name, to be given to a layer later. Additive, like
    /// the swatches.
    #[serde(default)]
    styles: Vec<KeptStyle>,
    /// The part of the page that is picked out: a region in page
    /// coordinates, not a layer and not artwork.
    ///
    /// It is a [`Mask`] because that is exactly what it is — a coverage
    /// over the page — and because that is what it is *for*. This editor
    /// is non-destructive: a selection here is not a stencil that pixels
    /// are cut through, it is a region to hand to a layer, so "mask this
    /// layer with what I picked out" is the same value moved rather than
    /// a conversion. `invert` gives the inverse selection for nothing,
    /// and a painted selection — a region brushed by hand — is a mask
    /// kind that already exists.
    ///
    /// Additive: a document written before selections had one loads with
    /// nothing picked out, which is what it had.
    #[serde(default)]
    selection: Option<Box<Mask>>,
    /// Regions kept by name, to be picked out again later.
    ///
    /// A region is often the expensive thing on a page — a sky wanded
    /// out between branches, a lasso drawn round somebody's hair — and
    /// until now the only place to put one was the layer it was handed
    /// to. These are the same [`Mask`] the selection is, so keeping one
    /// and picking it up again are a copy each way rather than a
    /// conversion. Additive, like the guides and the swatches.
    #[serde(default)]
    regions: Vec<KeptRegion>,
    /// States of the page kept by name ([`LayerComp`]). Not artwork, and
    /// additive like the regions.
    #[serde(default)]
    comps: Vec<LayerComp>,
    /// Files a picture was made from and can be made from again — a
    /// camera's raw file, kept so it can be developed again with other
    /// settings ([`Developed`]). Content-addressed and immutable, like the
    /// resources; the bytes live beside the manifest in the container.
    /// Additive, and left out of the manifest when there are none.
    #[serde(
        default,
        skip_serializing_if = "no_originals_in_use",
        serialize_with = "originals_in_use"
    )]
    originals: BTreeMap<String, Original>,
}

/// A file kept as it came, for a picture to be made from again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Original {
    /// The file's own name, which says its format and what to call it.
    pub name: String,
    #[serde(skip)]
    pub bytes: std::sync::Arc<[u8]>,
}

/// Which of a document's colours a command can have left disagreeing
/// with its palette — see [`Document::unsettled_by`].
enum Unsettled {
    Nothing,
    Layer(NodeId),
    /// The region picked out of the page and the ones kept by name:
    /// colours nothing draws, but written down all the same.
    Regions,
    Everything,
}

/// Point one colour at what the palette says its name means, and answer
/// whether that changed it. A name the palette does not have is left
/// alone, which is what makes taking an entry out leave the page looking
/// exactly as it did.
fn settle_color(
    palette: &HashMap<String, chitrakar_color::AuthoredColor>,
    color: &mut chitrakar_color::AuthoredColor,
) -> bool {
    let chitrakar_color::AuthoredColor::Named { name, means } = color else {
        return false;
    };
    let Some(says) = palette.get(name.as_str()) else {
        return false;
    };
    // The entry's colour, and where the entry is solid, the use's own
    // see-through: a palette colour given to shapes half see-through made
    // every one of them solid, the moment it settled. An entry that is
    // see-through itself says so for everything that reaches for it.
    let mut now = says.flat().clone();
    if now.alpha() >= 1.0 {
        let keep = means.alpha();
        if let chitrakar_color::AuthoredColor::Srgb { a, .. }
        | chitrakar_color::AuthoredColor::Cmyk { a, .. } = &mut now
        {
            *a = keep;
        }
    }
    if **means == now {
        return false;
    }
    **means = now;
    true
}

/// A region kept by name, ready to be picked out again.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KeptRegion {
    pub name: String,
    pub mask: Mask,
}

/// A state of the page kept by name: which layers were showing, where,
/// and how strongly — Photoshop's layer comps. Three versions of a
/// poster, the same artwork laid out for a phone and for a wall, a
/// before and an after: one file, and each a click away, rather than
/// three files that drift apart.
///
/// It holds where each layer *was*, not the layers themselves, so the
/// artwork is never copied and an edit to a layer's content shows in
/// every comp. A layer added since is left as it is by every comp that
/// does not know it, but for an adjustment or a filter over what it does
/// know, which is hidden; and one taken away is passed over.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LayerComp {
    pub name: String,
    pub layers: Vec<CompLayer>,
}

/// One layer as a comp keeps it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompLayer {
    pub id: NodeId,
    pub visible: bool,
    pub opacity: f32,
    pub transform: Transform,
    /// What it was in when the comp was kept, where it has since gone into
    /// a frame that would cut it off there; `transform` is in that space.
    /// Absent, it is wherever it is now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<NodeId>,
    /// How many layers lay under it in the whole page's stack: where it
    /// goes back in among those the comp knows. Absent from a comp kept before this was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rank: Option<u32>,
    /// What carries the layer's mask, where it is now, to where it lay
    /// about the layer when the comp was kept: a mask is written in the
    /// space its layer is placed in, so it moves as that space goes — a
    /// group dragged and then let go of — while the comp puts back the
    /// layer alone, and showed it with its mask left behind. Absent, it is
    /// where it was — but of a layer with a `home`, whose comp was kept
    /// before this said so, wherever going back carries it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mask: Option<Transform>,
    /// What it was clipped to: showing the comp clips it to that again,
    /// where it has let go of it since (taken out of its `home`, a layer
    /// does). Absent of one that was not clipped, and from a comp kept
    /// before this was said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clipped_to: Option<NodeId>,
    /// It was clipped to nothing: showing the comp lets go of a clip made
    /// since, or one another comp put on. False of a comp kept before this
    /// was said, which leaves the clips it has no word of as they are.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub free: bool,
}

impl CompLayer {
    /// Whether the comp says what the layer was clipped to, if to anything.
    pub fn known_clip(&self) -> bool {
        self.free || self.clipped_to.is_some()
    }

    /// The mask has been carried by `by`, and the comp would have had it
    /// carried by `kept` instead: the two spaces it goes between, as they
    /// are and as the comp has them.
    pub fn mask_went(&mut self, by: Transform, kept: Transform) {
        let Some(back) = by.inverted() else {
            return;
        };
        let now = kept.compose(self.mask.unwrap_or_default()).compose(back);
        let plain = Transform::default();
        let same = [
            (now.a, plain.a),
            (now.b, plain.b),
            (now.c, plain.c),
            (now.d, plain.d),
        ]
        .iter()
        .all(|(p, q)| (p - q).abs() < 1e-5)
            && now.e.abs() < 1e-3
            && now.f.abs() < 1e-3;
        // (Always said of one kept somewhere it no longer is: about the
        // space it is in now, no word is not no change.)
        self.mask = ((!same || self.home.is_some()) && now.within_reason()).then_some(now);
    }
}

/// One colour in the document's palette. Authored like any other colour,
/// so a CMYK document's swatches are ink and resolve through its press
/// profile exactly as a fill does.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Swatch {
    pub name: String,
    pub color: chitrakar_color::AuthoredColor,
}

/// A layer's look, without its shape: what a shape is painted with,
/// what is cast from it, and how it is laid on the page. What copying a
/// style copies, and what a style kept by name keeps.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Look {
    pub fill: Option<chitrakar_color::AuthoredColor>,
    pub stroke: Option<Stroke>,
    pub gradient: Option<Gradient>,
    #[serde(default)]
    pub effects: Vec<Effect>,
    pub opacity: f32,
    pub blend: BlendMode,
    /// How a block of text is set, when the look was taken from one: its
    /// face, size, weight and spacing — what a paragraph style is. Given
    /// to text and passed over by anything else; absent from a look
    /// taken from a shape, so a look that says nothing about type changes
    /// no type. Left out of the file when absent, so a document that has
    /// never kept one writes what it always wrote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<TextLook>,
    /// Whether the effects and border are in the page's terms (`carried`):
    /// every look taken now is. A look kept before there was a choice is
    /// in the terms of the layer it was taken off, and is given as it was
    /// written — read as the page's, a style kept inside a group grown
    /// four times gave shadows a quarter as long.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub page: bool,
    /// Whether its type's size is in the page's terms too, grown and
    /// shrunk with the layer as its border is. A look kept before kept the
    /// size the text was set at, and is given as it was written: grown
    /// again on the way out, a heading's own style halved it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub type_page: bool,
}

impl Look {
    /// Every colour in it, to be read or changed: every kind of effect is
    /// asked, as [`Node::each_color_mut`] asks every kind of layer.
    pub fn each_color_mut(&mut self, f: &mut impl FnMut(&mut chitrakar_color::AuthoredColor)) {
        if let Some(c) = &mut self.fill {
            f(c);
        }
        if let Some(s) = &mut self.stroke {
            s.each_color_mut(f);
        }
        if let Some(g) = &mut self.gradient {
            for stop in g.stops_mut() {
                f(&mut stop.color);
            }
        }
        for effect in &mut self.effects {
            match effect {
                Effect::DropShadow { color, .. }
                | Effect::InnerShadow { color, .. }
                | Effect::Outline { color, .. }
                | Effect::ColorOverlay { color, .. } => f(color),
                Effect::Bevel {
                    highlight, shadow, ..
                } => {
                    f(highlight);
                    f(shadow);
                }
                Effect::Blur { .. } => {}
            }
        }
    }

    /// The look with its border's lengths grown `k` times: a border is
    /// drawn through the layer's own transform, and a look taken off a
    /// shape grown three times by its handles drew three times the border
    /// it said, so the style kept from it gave the next shape a third of
    /// what was seen.
    pub fn bordered_by(mut self, k: f32) -> Look {
        if let (Some(stroke), true) = (&mut self.stroke, k.is_finite() && k > 0.0 && k != 1.0) {
            border_grown(stroke, k);
        }
        // And its type, drawn through the same transform: a heading grown
        // twice gave the block it was kept for half the size it showed.
        if let (Some(text), true) = (
            &mut self.text,
            self.type_page && k.is_finite() && k > 0.0 && k != 1.0,
        ) {
            type_grown(text, k);
        }
        self
    }

    /// The look as it is seen from the space `to` rather than `from` (each
    /// a space's place on the page): its effects, which are written in the
    /// space a layer sits in, carried as a layer's are when it moves
    /// between groups, and its border's lengths grown or shrunk with them.
    /// A look is kept in the page's terms, so one taken inside a group
    /// grown four times gives a layer outside it the shadow it showed.
    pub fn carried(&self, from: Transform, to: Transform) -> Look {
        let Some(back) = to.inverted() else {
            return self.clone();
        };
        let carry = back.compose(from);
        if carry == Transform::default() {
            return self.clone();
        }
        let mut out = self.clone();
        out.effects = self
            .effects
            .iter()
            .map(|e| e.carried_between(carry, from, to))
            .collect();
        // The border by the carry's own scale of areas, side for side:
        // a border has no direction to go through a stretch by, and the
        // larger side's scale there and back again was not one, so a
        // style kept and given again in a group stretched four by one
        // grew the border four times each time.
        let k = (carry.a * carry.d - carry.b * carry.c).abs().sqrt();
        if let Some(stroke) = &mut out.stroke {
            if k.is_finite() && k > 0.0 {
                border_grown(stroke, k);
            }
        }
        if let Some(text) = &mut out.text {
            if self.type_page && k.is_finite() && k > 0.0 {
                type_grown(text, k);
            }
        }
        out
    }
}

/// A look's type grown `k` times, to a thousandth of a point and held to
/// what a size can be. Its spacings are shares of the size, and go with
/// it.
fn type_grown(text: &mut TextLook, k: f32) {
    text.size = ((text.size * k * 1000.0).round() / 1000.0).clamp(0.001, 1e6);
}

/// A border's lengths grown `k` times and held to what a number can say:
/// a style's border of 3e38 kept at the page and given in a group grown
/// twice was infinite, and drew nothing.
fn border_grown(stroke: &mut Stroke, k: f32) {
    let grown = |v: f32| (v * k).clamp(-1e9, 1e9);
    stroke.width = grown(stroke.width);
    for d in &mut stroke.dash {
        *d = grown(*d);
    }
    stroke.dash_offset = grown(stroke.dash_offset);
}

/// How a block of text is set, without its words or where it stands
/// (`Look::text`). What a style or a pasted look carries from one block
/// of text to another: the block's own settings, not the styling of
/// parts of it, which belongs to its words.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextLook {
    pub font: String,
    pub size: f32,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub align: TextAlign,
    pub line_height: f32,
    pub letter_spacing: f32,
    pub paragraph_spacing: f32,
    pub list: TextList,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub hyphens: String,
}

impl TextLook {
    /// How `spec` is set.
    pub fn of(spec: &TextSpec) -> TextLook {
        TextLook {
            font: spec.font.clone(),
            size: spec.size,
            bold: spec.bold,
            italic: spec.italic,
            underline: spec.underline,
            strike: spec.strike,
            align: spec.align,
            line_height: spec.line_height,
            letter_spacing: spec.letter_spacing,
            paragraph_spacing: spec.paragraph_spacing,
            list: spec.list,
            hyphens: spec.hyphens.clone(),
        }
    }

    /// `spec` set this way: its words, its runs, its width and its path
    /// are its own and stay.
    pub fn give(&self, spec: &mut TextSpec) {
        spec.font = self.font.clone();
        // A superscript or a subscript is a share of its block's size, and
        // goes with it, as the Size slider takes it: left at its old size,
        // one pasted onto a block made twice as big was a third of the
        // text, and taken off it came back at the old size.
        if spec.size > 0.0 && self.size > 0.0 && self.size != spec.size {
            let k = self.size / spec.size;
            for run in &mut spec.runs {
                if run.baseline.is_some_and(|b| b != 0.0) {
                    if let Some(size) = &mut run.size {
                        *size = (*size * k * 100.0).round() / 100.0;
                    }
                }
            }
        }
        spec.size = self.size;
        spec.bold = self.bold;
        spec.italic = self.italic;
        spec.underline = self.underline;
        spec.strike = self.strike;
        spec.align = self.align;
        spec.line_height = self.line_height;
        spec.letter_spacing = self.letter_spacing;
        spec.paragraph_spacing = self.paragraph_spacing;
        spec.list = self.list;
        spec.hyphens = self.hyphens.clone();
    }
}

/// A look kept by name in the document — Affinity's styles, Photoshop's
/// layer styles — so a look is chosen once and reached for rather than
/// rebuilt on every layer that wants it. It travels with the file, like
/// the palette, and a colour of it that stands for a palette entry goes on
/// standing for it, so that the entry changed changes the style and all that
/// follow it. (Kept as plain colours, as they were until the audit of round
/// 176, a brand colour changed missed every heading given a style.)
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KeptStyle {
    pub name: String,
    pub look: Look,
    /// Which style this is, apart from its name: kept again in place it
    /// keeps it, and one forgotten and another kept under the same name
    /// is given another. What a layer copied while following the style
    /// is pasted back to follow only if it is still the same style —
    /// an undo bringing a forgotten style back brings it back too. Files
    /// written before this say none, which is one style per name.
    #[serde(default)]
    pub id: u64,
}

/// An immutable source image (8-bit sRGB RGBA). The original bytes a raster
/// object points at — never edited, only referenced.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resource {
    pub width: u32,
    pub height: u32,
    /// Shared, not copied, by a copy of the document: the engine works
    /// some steps out on a scratch copy of it, and with the pictures
    /// copied too, a few dozen large photographs ran it out of memory.
    #[serde(skip)]
    pub rgba8: std::sync::Arc<Vec<u8>>,
    /// How the photograph these pixels are was taken, where the file
    /// they came from said: what a JPEG exported from it carries again
    /// as its EXIF. Written when the picture is added, like its pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture: Option<Capture>,
    /// The inks a CMYK picture came with, among the document's originals:
    /// what a PDF for the same press writes in place of these pixels
    /// separated again. Written when the picture is added. Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inks: Option<String>,
}

/// How a photograph was taken, as a camera's EXIF says it: the camera,
/// the lens, the exposure and when. Kept as EXIF keeps its numbers —
/// ratios of whole numbers — so they go out exactly as they came in.
/// Anything the file did not say is empty or nought. No place: where a
/// photograph was taken is the person's to give away, not the editor's.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Capture {
    pub make: String,
    pub model: String,
    pub lens_make: String,
    pub lens_model: String,
    /// When it was taken, as EXIF writes it: `YYYY:MM:DD HH:MM:SS`.
    pub taken: String,
    /// The shutter, in seconds, as a fraction.
    pub exposure: Option<[u32; 2]>,
    /// The f-number and the focal length (mm), each as a fraction.
    pub aperture: Option<[u32; 2]>,
    pub focal: Option<[u32; 2]>,
    pub iso: u32,
    /// Exposure compensation in stops, as a fraction.
    pub bias: Option<[i32; 2]>,
    /// Who took it, and whose it is, as they had the camera or another
    /// program write it.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub artist: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub copyright: String,
}

impl Capture {
    /// Whether it says anything at all.
    pub fn is_empty(&self) -> bool {
        *self == Capture::default()
    }
}

impl Resource {
    /// A hash of the size and of four thousand bytes spread through the
    /// picture: cheap enough to ask every frame, and enough to tell
    /// whether something kept under a picture's id was made from a
    /// picture like this one. An id is a hash of the whole picture when
    /// the engine makes it, but one read out of a file is the file's word
    /// for it, and is not hashed again on the way in — that would be a
    /// pass over every byte of every photograph opened.
    pub fn fingerprint(&self) -> u64 {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        let mut eat = |b: u8| {
            hash ^= b as u64;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        };
        for b in self
            .width
            .to_le_bytes()
            .into_iter()
            .chain(self.height.to_le_bytes())
        {
            eat(b);
        }
        let step = (self.rgba8.len() / 4096).max(1);
        for &b in self.rgba8.iter().step_by(step) {
            eat(b);
        }
        hash
    }
}

/// A filter with every fraction it holds within ±1e9 and none past
/// single precision, or `None` where it already is: each of its lengths
/// and centres, whatever kind of filter it is, read through its own
/// written form so no kind is missed. Whole numbers (a seed, a count) are
/// left as they are.
fn numbers_held(filter: &Filter) -> Option<Filter> {
    fn walk(v: &mut serde_json::Value) -> bool {
        match v {
            serde_json::Value::Number(n) if !(n.is_u64() || n.is_i64()) => {
                let x = n.as_f64().unwrap_or(0.0);
                let held = if x.is_finite() {
                    x.clamp(-1e9, 1e9)
                } else {
                    0.0
                };
                if held != x {
                    *v = serde_json::json!(held);
                    return true;
                }
                false
            }
            serde_json::Value::Array(a) => a.iter_mut().fold(false, |m, x| walk(x) | m),
            serde_json::Value::Object(o) => o.values_mut().fold(false, |m, x| walk(x) | m),
            _ => false,
        }
    }
    let mut v = serde_json::to_value(filter).ok()?;
    if !walk(&mut v) {
        return None;
    }
    serde_json::from_value(v).ok()
}

impl Document {
    pub fn new(width: u32, height: u32, color_mode: ColorMode) -> Self {
        let root = NodeId(0);
        let mut nodes = HashMap::new();
        nodes.insert(root, Node::group("root"));
        let mut children = HashMap::new();
        children.insert(root, Vec::new());
        Self {
            meta: DocumentMeta {
                width,
                height,
                dpi: 72.0,
                color_mode,
            },
            root,
            nodes,
            children,
            next_id: 1,
            resources: BTreeMap::new(),
            nesting: Some(0),
            copied: Some(std::collections::HashSet::new()),
            drawn: None,
            parents: HashMap::new(),
            parents_built: true,
            parents_read: std::sync::OnceLock::new(),
            unread: HashMap::new(),
            small: HashMap::new(),
            cmyk_profile_bytes: None,
            cmyk_cms: None,
            guides: Vec::new(),
            swatches: Vec::new(),
            styles: Vec::new(),
            regions: Vec::new(),
            comps: Vec::new(),
            selection: None,
            originals: BTreeMap::new(),
        }
    }

    /// Set the document's CMYK press profile. Fails (leaving the previous
    /// profile in place) unless the bytes parse as a CMYK ICC profile.
    pub fn set_cmyk_profile(&mut self, icc: Vec<u8>) -> Result<(), String> {
        let cms = chitrakar_color::CmykCms::new(&icc)?;
        self.cmyk_profile_bytes = Some(icc);
        self.cmyk_cms = Some(cms);
        Ok(())
    }

    pub fn clear_cmyk_profile(&mut self) {
        self.cmyk_profile_bytes = None;
        self.cmyk_cms = None;
    }

    pub fn cmyk_profile_bytes(&self) -> Option<&[u8]> {
        self.cmyk_profile_bytes.as_deref()
    }

    pub fn cmyk_cms(&self) -> Option<&chitrakar_color::CmykCms> {
        self.cmyk_cms.as_ref()
    }

    /// Add pixel bytes to the resource pool, returning their content id.
    /// Identical content shares one entry. Not a [`Command`]: the pool is an
    /// immutable store, only node references to it are document state.
    /// [`Self::add_resource`] with pixels already shared elsewhere (the
    /// clipboard's), kept shared rather than copied.
    pub fn add_resource_shared(
        &mut self,
        width: u32,
        height: u32,
        rgba8: std::sync::Arc<Vec<u8>>,
    ) -> String {
        let id = content_id(width, height, &rgba8);
        let held = self.resources.entry(id.clone()).or_insert(Resource {
            width,
            height,
            rgba8: std::sync::Arc::new(Vec::new()),
            capture: None,
            inks: None,
        });
        if held.rgba8.is_empty() && (held.width, held.height) == (width, height) {
            held.rgba8 = rgba8;
        }
        id
    }

    pub fn add_resource(&mut self, width: u32, height: u32, rgba8: Vec<u8>) -> String {
        let id = content_id(width, height, &rgba8);
        let held = self.resources.entry(id.clone()).or_insert(Resource {
            width,
            height,
            rgba8: std::sync::Arc::new(Vec::new()),
            capture: None,
            inks: None,
        });
        // One a file named and did not hold — or held other pixels under,
        // which are not taken — is filled in by the picture it names when
        // that is placed: kept empty, the picture placed came in blank.
        if held.rgba8.is_empty() && (held.width, held.height) == (width, height) {
            held.rgba8 = std::sync::Arc::new(rgba8);
        }
        id
    }

    /// Say how the photograph a resource is was taken. Part of adding the
    /// picture, not an edit: the store is immutable, and what a camera
    /// said about a photograph is as fixed as its pixels. The first word
    /// on a picture stands; one saying nothing is not kept.
    pub fn set_capture(&mut self, id: &str, capture: Capture) {
        if capture.is_empty() {
            return;
        }
        if let Some(r) = self.resources.get_mut(id) {
            r.capture.get_or_insert(capture);
        }
    }

    /// Keep the inks a picture is made of beside it, as a file of the
    /// document's own. Part of adding the picture, as [`Self::set_capture`].
    pub fn set_inks(&mut self, id: &str, kept: Vec<u8>) {
        if self.resources.contains_key(id) {
            let inks = self.add_original("inks", kept);
            self.name_inks(id, inks);
        }
    }

    /// Say which of the originals a picture's inks are ([`Self::set_inks`]).
    pub fn name_inks(&mut self, id: &str, inks: String) {
        if let Some(r) = self.resources.get_mut(id) {
            r.inks.get_or_insert(inks);
        }
    }

    /// Keep a file as it came, returning its content id. Like
    /// [`Document::add_resource`], not a command: the store is immutable,
    /// and only a layer pointing into it is document state.
    pub fn add_original(&mut self, name: &str, bytes: Vec<u8>) -> String {
        let id = content_id(0, 0, &bytes);
        let kept = self
            .originals
            .entry(id.clone())
            .or_insert_with(|| Original {
                name: name.to_string(),
                bytes: Vec::new().into(),
            });
        // One the file named and had lost, or had damaged, is filled in, as
        // a picture's is: placing the same raw file again is the way to
        // mend it, and it did nothing.
        if kept.bytes.is_empty() {
            kept.bytes = bytes.into();
        }
        id
    }

    pub fn original(&self, id: &str) -> Option<&Original> {
        self.originals.get(id).filter(|o| !o.bytes.is_empty())
    }

    pub fn originals(&self) -> impl Iterator<Item = (&String, &Original)> {
        self.originals.iter()
    }

    /// Re-attach a kept file's bytes to the entry the manifest named,
    /// when they are the bytes it names.
    pub fn restore_original_bytes(&mut self, id: &str, bytes: Vec<u8>) -> bool {
        match self.originals.get_mut(id) {
            Some(o) if content_id(0, 0, &bytes) == id => {
                o.bytes = bytes.into();
                true
            }
            _ => false,
        }
    }

    /// Let a picture go: one nothing on the page, and no step of the
    /// history still standing, names (`Session::hold_history_in_memory`).
    pub fn remove_resource(&mut self, id: &str) -> Option<Resource> {
        let gone = self.resources.remove(id)?;
        if let Some(inks) = &gone.inks {
            self.originals.remove(inks);
        }
        Some(gone)
    }

    pub fn resource(&self, id: &str) -> Option<&Resource> {
        self.resources.get(id)
    }

    /// The pictures and kept files something in the document points at:
    /// a layer (its pixels, its mask, the raw file it was developed
    /// from), the selection or a kept region. The stores keep everything
    /// ever put in them, which undo needs; a file only needs these.
    pub fn in_use(&self) -> InUse {
        let mut used = InUse::default();
        for (_, node) in self.nodes() {
            node.each_resource(&mut |id| {
                used.pictures.insert(id.to_string());
            });
            if let NodeKind::Raster(r) = &node.kind {
                if let Some(developed) = &r.develop {
                    used.originals.insert(developed.original.clone());
                }
            }
        }
        let masks = self
            .selection
            .iter()
            .map(|m| &**m)
            .chain(self.regions.iter().map(|r| &r.mask));
        for mask in masks {
            mask.each_resource(&mut |id| {
                used.pictures.insert(id.to_string());
            });
        }
        for id in &used.pictures {
            if let Some(inks) = self.resources.get(id).and_then(|r| r.inks.as_ref()) {
                used.originals.insert(inks.clone());
            }
        }
        used
    }

    /// Run `f` — a serialization of this document — with the pictures
    /// and kept files nothing points at any more left out of what it
    /// writes. A placed photograph deleted, or a raw developed again,
    /// otherwise stayed in every file saved after it.
    pub fn leaving_out_unused<R>(&self, f: impl FnOnce() -> R) -> R {
        let previous = IN_USE.with(|keep| keep.replace(Some(self.in_use())));
        let out = f();
        IN_USE.with(|keep| *keep.borrow_mut() = previous);
        out
    }

    pub fn resources(&self) -> impl Iterator<Item = (&String, &Resource)> {
        self.resources.iter()
    }

    /// Re-attach pixel bytes to a resource whose metadata came from a
    /// deserialized manifest (bytes are stored outside the manifest).
    /// Keep a picture's PNG as a file wrote it, unread, where it was too
    /// large to open beside the rest (`unread`): it is not drawn, and a
    /// save writes it back.
    pub fn keep_unread(&mut self, id: &str, png: Vec<u8>) {
        if self.resources.contains_key(id) {
            self.unread.insert(id.to_string(), std::sync::Arc::new(png));
        }
    }

    /// A picture kept unread brought from another document (a paste): its
    /// entry made, with no pixels, and its PNG kept as it came. One this
    /// document holds the pixels of already is left as it is.
    pub fn add_unread(&mut self, id: &str, width: u32, height: u32, png: std::sync::Arc<Vec<u8>>) {
        let held = self.resources.entry(id.to_string()).or_insert(Resource {
            width,
            height,
            rgba8: std::sync::Arc::new(Vec::new()),
            capture: None,
            inks: None,
        });
        if held.rgba8.is_empty() {
            self.unread.insert(id.to_string(), png);
        }
    }

    /// A picture's PNG kept unread, if it is one (`keep_unread`) and still
    /// has no pixels of its own.
    pub fn unread(&self, id: &str) -> Option<&std::sync::Arc<Vec<u8>>> {
        self.resources
            .get(id)
            .filter(|r| r.rgba8.is_empty())
            .and(self.unread.get(id))
    }

    /// The same picture at a smaller size, to be drawn where its own pixels
    /// are kept unread.
    pub fn keep_small(&mut self, id: &str, small: Resource) {
        if self.unread(id).is_some() {
            self.small.insert(id.to_string(), small);
        }
    }

    /// The pixels a picture is drawn from: its own, or the smaller ones kept
    /// for one whose own are unread (`keep_small`). A picture of its own size
    /// either way, so what draws it carries these to that.
    pub fn drawn(&self, id: &str) -> Option<&Resource> {
        match self.unread(id) {
            Some(_) => self.small.get(id).or(self.resources.get(id)),
            None => self.resources.get(id),
        }
    }

    /// The document with each run of layers held to one that has a blend or
    /// a fade of its own made the group it is drawn as: that layer plain and
    /// whole inside it with what is held to it, and the blend and the fade
    /// the group's. So an adjustment held to a photograph on Screen works on
    /// that photograph, as it does everywhere else a layer can be held to
    /// another; it worked on the page the two made. `None` where there is
    /// none, which is nearly always.
    ///
    /// Not where the page itself is what a layer of the run works on or
    /// reads (one held to an adjustment, a clone layer taking from outside
    /// the photograph it is held to), nor where a live copy draws one of them
    /// by itself. A photograph with a mask is drawn so as well where it has
    /// been healed: laid through the mask over what was under it already, a
    /// spot was half there in the half-clear part.
    pub fn runs_as_groups(&self) -> Option<Document> {
        let plain = |n: &Node| {
            matches!(
                n.kind,
                NodeKind::Vector { .. }
                    | NodeKind::Raster(_)
                    | NodeKind::Text(_)
                    | NodeKind::Paint { .. }
                    | NodeKind::Group
            )
        };
        let mut runs: Vec<(NodeId, usize, usize)> = Vec::new();
        for (parent, kids) in &self.children {
            let held = |k: usize| {
                kids.get(k)
                    .and_then(|c| self.nodes.get(c))
                    .is_some_and(|n| n.clipped)
            };
            let mut i = 0;
            while i < kids.len() {
                let mut end = i + 1;
                while held(end) {
                    end += 1;
                }
                let base = self.nodes.get(&kids[i]);
                let healed = || {
                    kids[i + 1..end]
                        .iter()
                        .filter_map(|c| self.nodes.get(c))
                        .any(|n| n.visible && matches!(n.kind, NodeKind::Clone { .. }))
                };
                if end > i + 1
                    && base.is_some_and(|b| {
                        b.visible
                            && b.opacity > 0.0
                            && (b.blend != BlendMode::Normal
                                || b.opacity < 1.0
                                || b.mask.is_some() && healed())
                            && plain(b)
                    })
                    && kids[i + 1..end]
                        .iter()
                        .filter_map(|c| self.nodes.get(c))
                        .any(|n| n.visible)
                    && !kids[i + 1..end]
                        .iter()
                        .filter_map(|c| self.nodes.get(c))
                        .any(|n| match &n.kind {
                            NodeKind::Clone { strokes } => {
                                !base.is_some_and(|b| takes_from_it_alone(b, n, strokes))
                            }
                            NodeKind::Instance { .. } => true,
                            _ => false,
                        })
                {
                    runs.push((*parent, i, end));
                }
                i = end;
            }
        }
        if runs.is_empty() {
            return None;
        }
        let mut copies: Vec<(NodeId, NodeId)> = Vec::new();
        for (id, node) in &self.nodes {
            if let NodeKind::Instance { of, replaces } = &node.kind {
                copies.push((*id, *of));
                runs.retain(|(parent, i, end)| {
                    self.children
                        .get(parent)
                        .is_some_and(|kids| !kids[*i..*end].iter().any(|k| replaces.contains(k)))
                });
            }
        }
        if runs.is_empty() {
            return None;
        }
        let mut doc = self.clone();
        // From the last of a list back, so the places before it stand.
        runs.sort_unstable_by_key(|(_, i, _)| std::cmp::Reverse(*i));
        for (parent, i, end) in runs {
            let Some(kids) = doc.children.get_mut(&parent) else {
                continue;
            };
            let run: Vec<NodeId> = kids[i..end].to_vec();
            // An id no layer has, the same each time it is asked.
            let id = NodeId(u64::MAX - run[0].0);
            if doc.nodes.contains_key(&id) {
                continue;
            }
            kids.splice(i..end, [id]);
            let healed = run
                .iter()
                .filter_map(|c| doc.nodes.get(c))
                .any(|n| n.visible && matches!(n.kind, NodeKind::Clone { .. }));
            let Some(base) = doc.nodes.get_mut(&run[0]) else {
                continue;
            };
            let mut group = Node::group(&base.name);
            group.blend = std::mem::replace(&mut base.blend, BlendMode::Normal);
            group.opacity = std::mem::replace(&mut base.opacity, 1.0);
            // (A copy of it alone keeps the mask it is drawn through.)
            if healed && !copies.iter().any(|(_, of)| *of == run[0]) {
                group.mask = base.mask.take();
            }
            base.clipped = false;
            // A copy of it alone is drawn as it was, with them its own.
            for (copy, _) in copies.iter().filter(|(_, of)| *of == run[0]) {
                if let Some(copy) = doc.nodes.get_mut(copy) {
                    copy.opacity *= group.opacity;
                    if copy.blend == BlendMode::Normal {
                        copy.blend = group.blend;
                    }
                }
            }
            doc.nodes.insert(id, group);
            doc.children.insert(id, run);
        }
        // What is worked out from the lists is worked out again.
        doc.parents = HashMap::new();
        doc.parents_built = false;
        doc.parents_read = std::sync::OnceLock::new();
        doc.nesting = None;
        doc.copied = None;
        doc.drawn = None;
        Some(doc)
    }

    /// Whether a picture is drawn from a smaller copy of itself (`drawn`).
    pub fn drawn_small(&self, id: &str) -> bool {
        self.unread(id).is_some() && self.small.contains_key(id)
    }

    pub fn restore_resource_bytes(&mut self, id: &str, rgba8: Vec<u8>) -> bool {
        match self.resources.get_mut(id) {
            // Counted in a width that holds it: the sizes come out of a
            // file's manifest and the bytes out of the file beside it,
            // so this is the one place they are made to agree — and a
            // pair whose pixels do not fit a `u32` would have failed
            // here as arithmetic rather than as a mismatch, which in a
            // release build is worse: the product wraps, and a handful
            // of bytes can be accepted for an enormous picture.
            // And they are the pixels the id names. A picture is found by
            // what it is (`add_resource`), so a file holding other pixels
            // under an id was a picture placed later that came out as the
            // file's: the same photograph placed again showed whatever the
            // file had put there. The id has been worked out the same way
            // since the first file was written.
            Some(r)
                if rgba8.len() as u64 == r.width as u64 * r.height as u64 * 4
                    && content_id(r.width, r.height, &rgba8) == id =>
            {
                r.rgba8 = std::sync::Arc::new(rgba8);
                true
            }
            _ => false,
        }
    }

    /// Whether `maybe_descendant` is inside the subtree rooted at `ancestor`
    /// (a node counts as its own descendant).
    fn is_descendant(&self, ancestor: NodeId, maybe_descendant: NodeId) -> bool {
        let mut stack = vec![ancestor];
        while let Some(n) = stack.pop() {
            if n == maybe_descendant {
                return true;
            }
            if let Some(kids) = self.children.get(&n) {
                stack.extend(kids.iter().copied());
            }
        }
        false
    }

    fn parent_and_index(&self, id: NodeId) -> Option<(NodeId, usize)> {
        let parent = self.parent_of(id)?;
        let index = self.children.get(&parent)?.iter().position(|k| *k == id)?;
        Some((parent, index))
    }

    /// The group containing a node; None for the root (or an unknown id).
    pub fn parent_of(&self, id: NodeId) -> Option<NodeId> {
        if self.parents_stale() {
            // A document read from a file: the map is not in the file,
            // so it is built here, once, from the child lists. Interior
            // mutability rather than `&mut self`, since asking a parent
            // is a read.
            return self
                .parents_read
                .get_or_init(|| self.parents_from_children())
                .get(&id)
                .copied();
        }
        self.parents.get(&id).copied()
    }

    /// Whether the parent map has yet to be built: every layer but the
    /// root has a parent, so a map with fewer entries than that is one
    /// that was never filled in.
    fn parents_stale(&self) -> bool {
        !self.parents_built
    }

    /// The parent map as the child lists say it is.
    fn parents_from_children(&self) -> HashMap<NodeId, NodeId> {
        let mut out = HashMap::with_capacity(self.nodes.len());
        for (p, kids) in &self.children {
            for k in kids {
                out.insert(*k, *p);
            }
        }
        out
    }

    /// Bring the parent map up to date with the child lists, when a
    /// document has come from a file. Called before any change to a
    /// child list, so that what the change keeps in step is the truth.
    fn settle_parents(&mut self) {
        if self.parents_stale() {
            self.parents = self
                .parents_read
                .take()
                .unwrap_or_else(|| self.parents_from_children());
            self.parents_built = true;
        }
    }

    pub fn guides(&self) -> &[Guide] {
        &self.guides
    }

    pub fn swatches(&self) -> &[Swatch] {
        &self.swatches
    }

    /// Every font name in the document that is `from` set as `to`: the
    /// faces text blocks, their runs and the kept styles name. For a file
    /// opened where another face already answers to its font's name — the
    /// file's own face is kept under a name of its own, and the text that
    /// asked for it follows. Not a step: it is done to a document before
    /// it is anybody's to undo.
    pub fn rename_font(&mut self, from: &str, to: &str) {
        for node in self.nodes.values_mut() {
            if let NodeKind::Text(spec) = &mut node.kind {
                if spec.font == from {
                    spec.font = to.to_string();
                }
                for run in &mut spec.runs {
                    if run.font.as_deref() == Some(from) {
                        run.font = Some(to.to_string());
                    }
                }
            }
        }
        for style in &mut self.styles {
            if let Some(text) = &mut style.look.text {
                if text.font == from {
                    text.font = to.to_string();
                }
            }
        }
    }

    /// Every layer effect held to what the editor draws: lengths to
    /// [`Effect::LONGEST`] and offsets to [`Effect::FARTHEST`] either way,
    /// strengths and the like to their own ranges, and a number that is
    /// no number to nothing. For a file opened from outside — damaged, or
    /// written by hand — whose shadow asked for a blur of ten thousand
    /// and froze the page for minutes drawing it. Says how many effects
    /// it had to change. Not a step, as `rename_font` is not.
    pub fn hold_effects_in_range(&mut self) -> usize {
        let mut held = 0;
        for node in self.nodes.values_mut() {
            for effect in &mut node.effects {
                if effect.hold_in_range() {
                    held += 1;
                }
            }
        }
        held
    }

    /// Effects past [`Effect::MOST_ON_A_LAYER`] on any layer or kept style
    /// (a style gave a layer thousands as it was applied) let go of,
    /// the first of them kept; how many. Not a step.
    pub fn hold_effect_counts(&mut self) -> usize {
        let mut gone = 0;
        let looks = self.styles.iter_mut().map(|k| &mut k.look.effects);
        for effects in self.nodes.values_mut().map(|n| &mut n.effects).chain(looks) {
            if effects.len() > Effect::MOST_ON_A_LAYER {
                gone += effects.len() - Effect::MOST_ON_A_LAYER;
                effects.truncate(Effect::MOST_ON_A_LAYER);
            }
        }
        gone
    }

    /// Every layer placed past what a layer can be placed by — a number
    /// that is no number, or past a billion, as a hand-written file or
    /// an older build's Repeat could leave — held to what can be, and
    /// how many were. Left as they were, the next change of the page
    /// carried them to infinity and the file would not open again.
    pub fn hold_places_in_reason(&mut self) -> usize {
        let mut held = 0;
        // The page has no place of its own (`PageHasNoPlace`): one a file
        // gives it is let go of.
        if let Some(root) = self.nodes.get_mut(&self.root) {
            if root.transform != Transform::default() {
                root.transform = Transform::default();
                held += 1;
            }
        }
        for node in self.nodes.values_mut() {
            if node.transform.within_reason() {
                continue;
            }
            let t = &mut node.transform;
            let fallback = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
            for (v, plain) in [&mut t.a, &mut t.b, &mut t.c, &mut t.d, &mut t.e, &mut t.f]
                .into_iter()
                .zip(fallback)
            {
                *v = if v.is_finite() {
                    v.clamp(-1e9, 1e9)
                } else {
                    plain
                };
            }
            held += 1;
        }
        held
    }

    /// Masks past reason let go of, and how many: a layer's, the
    /// selection, a region kept by name. There is no nearer mask any of
    /// them could have meant, and kept, the next change of the page
    /// carried it to infinity too. Counted apart from layers held, so a
    /// note does not call a dropped region a layer held.
    pub fn let_go_masks_past_reason(&mut self) -> usize {
        let mut gone = 0;
        if self.selection.as_ref().is_some_and(|m| !m.within_reason()) {
            self.selection = None;
            gone += 1;
        }
        let before = self.regions.len();
        self.regions.retain(|r| r.mask.within_reason());
        gone += before - self.regions.len();
        for node in self.nodes.values_mut() {
            if node.mask.as_ref().is_some_and(|m| !m.within_reason()) {
                node.mask = None;
                gone += 1;
            }
        }
        gone
    }

    /// The places comps keep, the guides and the lengths filters reach
    /// and centres they turn round, held as [`hold_places_in_reason`]
    /// holds layers' places, and how many were: they go with the page as
    /// the layers do, and one 3e38 there opened, the page scaled twice
    /// carried it to infinity, and the file saved then would not open.
    /// Counted apart from the layers, so a note does not call a guide a
    /// layer.
    ///
    /// [`hold_places_in_reason`]: Self::hold_places_in_reason
    pub fn hold_numbers_in_reason(&mut self) -> usize {
        let mut held = 0;
        let near = |v: &mut f32, plain: f32| -> bool {
            let was = *v;
            *v = if v.is_finite() {
                v.clamp(-1e9, 1e9)
            } else {
                plain
            };
            *v != was
        };
        for comp in &mut self.comps {
            for kept in &mut comp.layers {
                let t = &mut kept.transform;
                let mut moved = false;
                for (v, plain) in [&mut t.a, &mut t.b, &mut t.c, &mut t.d, &mut t.e, &mut t.f]
                    .into_iter()
                    .zip([1.0, 0.0, 0.0, 1.0, 0.0, 0.0])
                {
                    moved |= near(v, plain);
                }
                held += moved as usize;
                if kept.mask.is_some_and(|m| !m.within_reason()) {
                    kept.mask = None;
                    held += 1;
                }
            }
        }
        for guide in &mut self.guides {
            let (Guide::Vertical(v) | Guide::Horizontal(v)) = guide;
            held += near(v, 0.0) as usize;
        }
        // A gradient's ends, centre and reach, which a change of the box it
        // is laid in multiplies: one of 1e20 opened, and the file saved
        // after a Knife or a Combine would not.
        let ramp = |g: &mut Gradient| -> bool {
            let mut moved = false;
            let mut pair = |p: &mut [f32; 2], plain: [f32; 2]| {
                moved |= near(&mut p[0], plain[0]) | near(&mut p[1], plain[1]);
            };
            match g {
                Gradient::Linear { from, to, .. } => {
                    pair(from, [0.0, 0.0]);
                    pair(to, [1.0, 0.0]);
                }
                Gradient::Radial {
                    center,
                    radius,
                    axes,
                    focus,
                    ..
                } => {
                    pair(center, [0.5, 0.5]);
                    if let Some(focus) = focus {
                        pair(focus, [0.5, 0.5]);
                    }
                    moved |= near(radius, 0.5);
                    for (v, plain) in axes.iter_mut().flatten().zip([1.0, 0.0, 0.0, 1.0]) {
                        moved |= near(v, plain);
                    }
                }
                Gradient::Conic { center, angle, .. } => {
                    pair(center, [0.5, 0.5]);
                    moved |= near(angle, 0.0);
                }
            }
            moved
        };
        // A style's border, which is grown by the group a layer given it
        // sits in: one of 3e38 kept in a file went to infinity.
        for kept in &mut self.styles {
            // And its effects, held as a layer's own are on opening: given
            // as they came, an outline of 3e38 went to infinity in a grown
            // group and was wiped to nothing.
            for effect in &mut kept.look.effects {
                held += effect.hold_in_range() as usize;
            }
            if let Some(gradient) = &mut kept.look.gradient {
                held += ramp(gradient) as usize;
            }
            if let Some(stroke) = &mut kept.look.stroke {
                let mut moved = near(&mut stroke.width, 1.0);
                for d in &mut stroke.dash {
                    moved |= near(d, 0.0);
                }
                moved |= near(&mut stroke.dash_offset, 0.0);
                held += moved as usize;
            }
        }
        for node in self.nodes.values_mut() {
            // A shape's size, which its outline is twice: an ellipse of
            // 2e38 opened, and made a path its points were infinite, in a
            // file that would not open again.
            if let NodeKind::Vector {
                shape, gradient, ..
            } = &mut node.kind
            {
                let mut moved = false;
                if let Some(gradient) = gradient {
                    held += ramp(gradient) as usize;
                }
                match shape {
                    VectorShape::Rect { width, height, .. } => {
                        moved |= near(width, 0.0);
                        moved |= near(height, 0.0);
                    }
                    VectorShape::Ellipse { rx, ry } | VectorShape::Polygon { rx, ry, .. } => {
                        moved |= near(rx, 0.0);
                        moved |= near(ry, 0.0);
                    }
                    VectorShape::Path { .. } => {}
                }
                held += moved as usize;
            }
            if let NodeKind::Filter(filter) = &mut node.kind {
                if let Some(within) = numbers_held(filter) {
                    *filter = within;
                    held += 1;
                }
            }
        }
        held
    }

    /// The looks kept by name.
    pub fn styles(&self) -> &[KeptStyle] {
        &self.styles
    }

    /// The regions this document has kept by name.
    pub fn regions(&self) -> &[KeptRegion] {
        &self.regions
    }

    pub fn comps(&self) -> &[LayerComp] {
        &self.comps
    }

    /// The region picked out of the page, if any.
    pub fn selection(&self) -> Option<&Mask> {
        self.selection.as_deref()
    }

    pub fn root(&self) -> NodeId {
        self.root
    }

    pub fn node(&self, id: NodeId) -> Result<&Node, DocError> {
        self.nodes.get(&id).ok_or(DocError::UnknownNode(id))
    }

    pub fn children_of(&self, id: NodeId) -> Result<&[NodeId], DocError> {
        match self.children.get(&id) {
            Some(c) => Ok(c),
            None if self.nodes.contains_key(&id) => Ok(&[]),
            None => Err(DocError::UnknownNode(id)),
        }
    }

    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// Whether any filter layer exists (filters read pixel neighborhoods,
    /// which constrains incremental invalidation — see the engine).
    pub fn has_filter(&self) -> bool {
        self.nodes
            .values()
            .any(|n| matches!(n.kind, NodeKind::Filter(_)))
    }

    /// Iterate all nodes (unordered).
    pub fn nodes(&self) -> impl Iterator<Item = (&NodeId, &Node)> {
        self.nodes.iter()
    }

    /// The strokes of a layer a brush works on — one painted or one
    /// cloned — or of a node's painted mask, to add to or take from.
    fn strokes_mut(
        &mut self,
        id: NodeId,
        on_mask: bool,
    ) -> Result<&mut Vec<PaintStroke>, DocError> {
        let node = self.nodes.get_mut(&id).ok_or(DocError::UnknownNode(id))?;
        if on_mask {
            return match node.mask.as_mut().map(|m| &mut m.kind) {
                Some(MaskKind::Painted { strokes }) => Ok(strokes),
                _ => Err(DocError::NotAPaintLayer(id)),
            };
        }
        match &mut node.kind {
            NodeKind::Paint { strokes } | NodeKind::Clone { strokes } => Ok(strokes),
            _ => Err(DocError::NotAPaintLayer(id)),
        }
    }

    /// Put the whole page through a transform of the page's own space:
    /// what turning it and mirroring it both come down to.
    ///
    /// Top-level layers are placed against the page, so the map goes in
    /// front of what each already does; anything deeper is placed
    /// against its parent and travels with it. Guides travel too — and a
    /// map like these either moves a guide or stands it on its end,
    /// which falls out of where two of the guide's own points land
    /// rather than out of a table of which becomes which.
    /// Every filter layer's kind as it stands, for a page change's way
    /// back to set exactly (`with_filters_back`).
    fn filter_kinds(&self) -> Vec<(NodeId, NodeKind)> {
        self.nodes
            .iter()
            .filter(|(_, n)| matches!(n.kind, NodeKind::Filter(_)))
            .map(|(id, n)| (*id, n.kind.clone()))
            .collect()
    }

    /// A page change's way back, with the filters it carried set back to
    /// exactly what they were: carried there and back by the arithmetic
    /// a share of a page takes, a twirl's centre came back a rounding
    /// off, and undo was not where it started.
    fn with_filters_back(back: Command, filters: Vec<(NodeId, NodeKind)>) -> Command {
        if filters.is_empty() {
            return back;
        }
        let mut cmds = vec![back];
        cmds.extend(filters.into_iter().map(|(id, kind)| Command::SetKind {
            id,
            kind: Box::new(kind),
        }));
        Command::Batch(cmds)
    }

    /// Refused, before anything is changed, when the map would carry a
    /// layer on the page past what a layer can be placed by: a layer
    /// opened from a file at a scale of 1e38 and the page resized by
    /// four came to infinity, which saved as null and would not open.
    fn page_map_fits(&self, m: Transform) -> Result<(), DocError> {
        let carried = |mask: &Mask| mask.carried_through(m).within_reason();
        if self.selection.as_ref().is_some_and(|s| !carried(s))
            || self.regions.iter().any(|r| !carried(&r.mask))
        {
            return Err(DocError::PlacedPastReason);
        }
        let top = self.children.get(&self.root).into_iter().flatten();
        for id in top {
            if let Some(node) = self.nodes.get(id) {
                if !m.compose(node.transform).within_reason() {
                    return Err(DocError::PlacedPastReason);
                }
                // A mask on the page goes with it, and one carried past
                // reason could not be put back by undo afterwards.
                if node
                    .mask
                    .as_ref()
                    .is_some_and(|mask| !mask.carried_through(m).within_reason())
                {
                    return Err(DocError::PlacedPastReason);
                }
            }
        }
        Ok(())
    }

    /// Whether a layer is inside a frame, at any depth.
    pub fn in_a_frame(&self, id: NodeId) -> bool {
        let mut up = self.parent_of(id);
        for _ in 0..MAX_DEPTH {
            let Some(at) = up else { return false };
            match self.nodes.get(&at) {
                Some(n) if matches!(n.kind, NodeKind::Artboard { .. }) => return true,
                Some(_) => up = self.parent_of(at),
                None => return false,
            }
        }
        false
    }

    fn map_page(&mut self, m: Transform, was: (u32, u32)) {
        // The looks kept by name are in the page's terms (`Look::page`),
        // and go with the page as every layer's effects do: left as they
        // were, a style kept before the page was made twice the size gave
        // a new layer half the shadow its followers wore, and given again
        // to a follower shrank its shadow back.
        let linear = Transform {
            e: 0.0,
            f: 0.0,
            ..m
        };
        for kept in &mut self.styles {
            if kept.look.page {
                kept.look = kept.look.carried(linear, Transform::default());
            }
        }
        // A vector rather than a point: how far a thing reaches, not
        // where it is, so the map's shift is no part of it.
        let along = |dx: f32, dy: f32| (m.a * dx + m.c * dy, m.b * dx + m.d * dy);
        let top: Vec<NodeId> = self.children.get(&self.root).cloned().unwrap_or_default();
        // A filter's centre and reach are shares of the page, and one on
        // the page itself reads its lengths in the page's pixels: each is
        // carried as the picture under it is (`Filter::carried_on_page`).
        let (old, new) = (
            (was.0 as f32, was.1 as f32),
            (self.meta.width as f32, self.meta.height as f32),
        );
        // Not one in a frame: its centre and reach are shares of the
        // frame, which goes with the page whole, and its lengths are
        // read through the frame. Rewritten as shares of the page, a
        // twirl inside a frame moved off its middle as the page grew.
        let framed: std::collections::HashSet<NodeId> = self
            .nodes
            .iter()
            .filter(|(_, n)| matches!(n.kind, NodeKind::Filter(_)))
            .map(|(id, _)| *id)
            .filter(|id| self.in_a_frame(*id))
            .collect();
        for (id, node) in self.nodes.iter_mut() {
            if framed.contains(id) {
                continue;
            }
            if let NodeKind::Filter(filter) = &mut node.kind {
                *filter = filter.carried_on_page(m, old, new, top.contains(id));
            }
        }
        for id in top {
            let Some(node) = self.nodes.get_mut(&id) else {
                continue;
            };
            node.transform = m.compose(node.transform);
            // A mask is written in the space its owner is placed in, so
            // it does not travel with the layer's own transform and has
            // to be taken along by hand. Left behind, it goes on hiding
            // the part of the page it used to cover — which, for a page
            // that moved out from under it, is the whole layer.
            if let Some(mask) = &mut node.mask {
                *mask = mask.carried_through(m);
            }
            // An effect's offset is written in that same space. A page
            // turned a quarter round with the light left where it was
            // would light every layer from a new direction.
            for effect in &mut node.effects {
                *effect = effect.carried_through(m);
            }
        }
        // A guide is a line, so it maps as a line: a point on it and the
        // direction it runs in. Which way it comes out is the direction's
        // to say — anything the map turns by less than half a right angle
        // stays on the axis it was on — and where it comes out is where
        // it crosses the middle of the page it now belongs to, which is
        // as near as an axis-aligned line can stay to a slanted one.
        //
        // Asking whether the two ends of a mapped guide share an x was
        // the same question for a quarter turn and a mirror, and the
        // wrong one for anything else: a page straightened by seven
        // degrees turned every vertical guide into a horizontal one, at a
        // position that meant nothing.
        // What is picked out of the page is written in the page's own
        // space, so it travels with the page: a selection left behind by
        // a quarter turn would pick out a different part of the picture
        // than the one it was drawn round.
        if let Some(selection) = &mut self.selection {
            **selection = selection.carried_through(m);
        }
        // And so are the regions kept by name, for the same reason and
        // more so: what is picked out is on screen and would be seen to
        // be wrong, where a kept region is not looked at again until
        // the day it is picked up.
        for kept in &mut self.regions {
            kept.mask = kept.mask.carried_through(m);
        }
        // And where a comp keeps a layer on the page, the page has moved
        // under it as it moved under the layer: applied after a quarter
        // turn, a comp that remembered the old places would turn every
        // layer back and leave the page turned.
        for comp in &mut self.comps {
            for kept in &mut comp.layers {
                let here = self
                    .children
                    .get(&self.root)
                    .is_some_and(|c| c.contains(&kept.id));
                let kept_here = kept.home.map_or(here, |home| home == self.root);
                if kept_here {
                    kept.transform = m.compose(kept.transform);
                }
                if kept.mask.is_some() {
                    let by = |moved: bool| if moved { m } else { Transform::default() };
                    kept.mask_went(by(here), by(kept_here));
                }
            }
        }
        let at = |x: f32, y: f32| (m.a * x + m.c * y + m.e, m.b * x + m.d * y + m.f);
        let (w, h) = (self.meta.width as f32 / 2.0, self.meta.height as f32 / 2.0);
        for guide in &mut self.guides {
            let (p, d) = match *guide {
                Guide::Vertical(v) => (at(v, 0.0), along(0.0, 1.0)),
                Guide::Horizontal(v) => (at(0.0, v), along(1.0, 0.0)),
            };
            *guide = if d.1.abs() >= d.0.abs() {
                // Where it crosses the middle row. A line this nearly
                // upright has a `d.1` to divide by.
                Guide::Vertical(p.0 + d.0 * (h - p.1) / d.1)
            } else {
                Guide::Horizontal(p.1 + d.1 * (w - p.0) / d.0)
            };
        }
    }

    /// Whether a command can put one layer inside another, or make a copy of
    /// one: a batch where any of its own can. (A Photoshop file's layers are
    /// each drawn alone by a batch that only hides and shows, and four
    /// thousand of them walked the whole document eight thousand times.)
    fn can_nest(cmd: &Command) -> bool {
        match cmd {
            Command::AddNode { .. }
            | Command::MoveNode { .. }
            | Command::SetKind { .. }
            | Command::RestoreSubtree { .. } => true,
            Command::Batch(all) => all.iter().any(Self::can_nest),
            _ => false,
        }
    }

    /// Apply a command, returning its inverse (for undo).
    pub fn apply(&mut self, cmd: Command) -> Result<Command, DocError> {
        // An instance draws whatever it is a copy of, so a copy that
        // could reach itself would have nothing to draw. Only the
        // commands that can change what reaches what are worth the walk.
        let structural = Self::can_nest(&cmd);
        let unsettled = Self::unsettled_by(&cmd);
        // Where a *new* edge could have been made, which is the only
        // place a cycle can have appeared. Nothing that has been applied
        // has one — that is the invariant this check keeps — so a cycle
        // after a command runs through an edge that command added, and
        // every such edge is incident to one node: the layer that
        // arrived, moved, or was told to copy something else. Walking
        // from it finds any cycle it is on, and there is no other kind.
        //
        // A batch and a restored subtree fall back to the whole walk:
        // both can make several edges at once, and both are rare enough
        // that narrowing them would be reasoning nobody could check.
        let cmd_was_add = matches!(cmd, Command::AddNode { .. });
        let touched = match &cmd {
            Command::AddNode { parent, index, .. } => Some(Arrived::Child(*parent, *index)),
            Command::MoveNode { id, .. } | Command::SetKind { id, .. } => Some(Arrived::Node(*id)),
            _ => None,
        };
        let was_palette = matches!(cmd, Command::SetSwatches { .. });
        // A copy made, by a layer arriving as one, a layer told to be one,
        // or a subtree put back that may hold some.
        // Not a subtree put back: that is undo and redo, which must always
        // be able to put back what was there — an undo of a delete was
        // refused, and the step and the layer were lost.
        let makes_copy = match &cmd {
            Command::AddNode { node, .. } => matches!(node.kind, NodeKind::Instance { .. }),
            Command::SetKind { kind, .. } => matches!(**kind, NodeKind::Instance { .. }),
            _ => false,
        };
        // And what can deepen the drawing without making a copy: a layer
        // moved (a group made round it) or a group added, in a document
        // that has copies to follow down into it. Wrapped round a chain
        // of copies sixty-five times, a document saved one it could not
        // open.
        let deepens = matches!(&cmd, Command::MoveNode { .. })
            || matches!(&cmd, Command::AddNode { node, .. } if node.kind.holds_children());
        // And what can add to what the copies draw without making one: a
        // layer added or moved into something copied, or a layer's kind
        // changed. Drawn into a group copied ten thousand times, eighty
        // small layers made a document of a million draws that saved and
        // then would not open. Those are held to the count only where
        // they raise it, so a document opened past it can still be
        // worked on everywhere else.
        let grows = matches!(
            &cmd,
            Command::AddNode { .. } | Command::MoveNode { .. } | Command::SetKind { .. }
        );
        // Where the edit lands: only inside something copied does it
        // add more than itself to what is drawn.
        let lands = match &cmd {
            Command::AddNode { parent, .. } | Command::MoveNode { parent, .. } => Some(*parent),
            Command::SetKind { id, .. } => Some(*id),
            _ => None,
        };
        let copy_of = match &cmd {
            Command::AddNode { node, .. } => match node.kind {
                NodeKind::Instance { of, .. } => Some(of),
                _ => None,
            },
            Command::SetKind { kind, .. } => match **kind {
                NodeKind::Instance { of, .. } => Some(of),
                _ => None,
            },
            _ => None,
        };
        let brought: Vec<NodeId> = match &cmd {
            Command::RestoreSubtree { subtree, .. } => subtree
                .nodes
                .iter()
                .filter_map(|(_, n)| match n.kind {
                    NodeKind::Instance { of, .. } => Some(of),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        };
        let removing = matches!(&cmd, Command::RemoveNode { .. });
        let restores = matches!(&cmd, Command::RestoreSubtree { .. });
        let counted = makes_copy || (grows && lands.is_some_and(|at| self.inside_copied(at)));
        let drawn_before = if counted {
            let mut known = HashMap::new();
            self.drawn_reach(self.root, 0, MAX_DEPTH, &mut known)
                .map(|(_, draws)| draws)
        } else {
            None
        };
        let mut inverse = self.apply_inner(cmd)?;
        // Depth first, and iteratively: the check below recurses, so a
        // command that nested the layers past what a stack can walk would
        // take the process with it rather than being refused.
        // Only a layer arriving is bounded by what came before it: the
        // other structural commands can move or restore a whole subtree
        // and so deepen the document by more than one level at a time,
        // and they are rare enough not to be worth the argument.
        let settled = cmd_was_add && self.nesting.is_some_and(|d| d < MAX_DEPTH);
        if settled {
            self.nesting = self.nesting.map(|d| d + 1);
        } else if structural {
            let deepest = self.depth();
            self.nesting = Some(deepest);
            if deepest > MAX_DEPTH {
                let _ = self.apply_inner(inverse);
                return Err(DocError::TooDeep { limit: MAX_DEPTH });
            }
        }
        let from = match touched {
            Some(Arrived::Node(id)) => id,
            Some(Arrived::Child(parent, index)) => self
                .children
                .get(&parent)
                .and_then(|kids| kids.get(index).copied())
                .unwrap_or(self.root),
            None => self.root,
        };
        if structural && self.instance_cycle_from(from) {
            // Put it back rather than leave the document in a state
            // nothing could draw.
            let _ = self.apply_inner(inverse);
            return Err(DocError::InstanceCycle);
        }
        // Held to what a file is opened with, and short of it: a page of
        // 401 copies of a 500-layer group was made and saved, and then
        // refused when opened; a chain of copies each in a group went on
        // until the stack ran out.
        if let Some(known) = &mut self.copied {
            known.extend(copy_of);
            known.extend(brought);
        }
        // A copy taken away may leave its original copied by nothing.
        if removing
            && matches!(&inverse, Command::RestoreSubtree { subtree, .. }
                if subtree.nodes.iter().any(|(_, n)| matches!(n.kind, NodeKind::Instance { .. })))
        {
            self.copied = None;
        }
        if counted || (deepens && self.has_copies()) {
            let mut known = HashMap::new();
            // Refused only where it raises the count past the most: a
            // document opened past it takes layers anywhere else, and a
            // copy pointed at something smaller.
            let reach = self.drawn_reach(self.root, 0, MAX_DEPTH, &mut known);
            let refusal = match reach {
                None => Some(DocError::TooDeep { limit: MAX_DEPTH }),
                Some((_, draws))
                    if draws > MAX_DRAWN && drawn_before.is_some_and(|before| draws > before) =>
                {
                    Some(DocError::TooMuchToDraw)
                }
                Some((_, draws)) if draws > OPEN_DRAWN => Some(DocError::TooMuchToDraw),
                Some(_) => None,
            };
            if let Some(refusal) = refusal {
                let _ = self.apply_inner(inverse);
                return Err(refusal);
            }
            self.drawn = reach.map(|(_, draws)| draws);
        } else if cmd_was_add {
            // Anywhere else a layer adds itself, and the document is held
            // short of what a file opens with: a document opened just short
            // of it took ten rectangles on the page, and saved a file that
            // would not open. Counted outright only near it, or when the
            // count is not known.
            let guess = self.drawn.map(|d| d + 1);
            if guess.is_none_or(|d| d + 1000 > OPEN_DRAWN) {
                // Walked as deep as a file is opened with, not as deep as
                // an edit is: copies drawn deeper than an edit counts but
                // within what opens went uncounted, and the add went
                // through to a file that then would not open.
                let mut known = HashMap::new();
                let reach = self.drawn_reach(self.root, 0, OPEN_DRAWN_DEPTH, &mut known);
                if reach.is_none_or(|(_, draws)| draws > OPEN_DRAWN) {
                    let _ = self.apply_inner(inverse);
                    return Err(DocError::TooMuchToDraw);
                }
                self.drawn = reach.map(|(_, draws)| draws);
            } else {
                self.drawn = guess;
            }
        } else if restores {
            // Put back, it draws what it drew; counted again when it is
            // next asked.
            self.drawn = None;
        }
        match unsettled {
            Unsettled::Nothing => {}
            Unsettled::Layer(id) => self.settle_layer_swatches(id),
            Unsettled::Regions => self.settle_region_swatches(),
            Unsettled::Everything if was_palette => {
                inverse = self.settle_for_palette(inverse);
            }
            Unsettled::Everything => {
                self.settle_swatches();
            }
        }
        Ok(inverse)
    }

    /// The layers live copies are of; see the field.
    fn copied(&mut self) -> &std::collections::HashSet<NodeId> {
        if self.copied.is_none() {
            let all = self
                .nodes
                .values()
                .filter_map(|n| match n.kind {
                    NodeKind::Instance { of, .. } => Some(of),
                    _ => None,
                })
                .collect();
            self.copied = Some(all);
        }
        self.copied.get_or_insert_with(Default::default)
    }

    /// Whether any layer is a live copy.
    fn has_copies(&mut self) -> bool {
        !self.copied().is_empty()
    }

    /// Whether `at`, or anything it is inside, is what a live copy is of
    /// — where a layer added is drawn once for every copy.
    fn inside_copied(&mut self, at: NodeId) -> bool {
        if self.copied().is_empty() {
            return false;
        }
        self.settle_parents();
        let mut here = Some(at);
        let mut steps = 0;
        while let Some(id) = here {
            if self.copied.as_ref().is_some_and(|c| c.contains(&id)) {
                return true;
            }
            steps += 1;
            if steps > MAX_DEPTH + 2 {
                return true;
            }
            here = self.parents.get(&id).copied();
        }
        false
    }

    /// Which colours a command can have left disagreeing with the
    /// palette, so that they can be pointed at it again.
    ///
    /// Two ways that happens. The palette itself changes, and every
    /// colour that reached for an entry now means something else — that
    /// is the whole point of reaching for one. Or a colour *arrives*
    /// already standing for a name and carrying its own idea of what the
    /// name means: a layer restored, a kind or an effect list replaced, a
    /// stroke laid down. Nothing in the editor makes one of those
    /// disagree — a swatch reached for is built from the entry as it
    /// reads — but a layer arriving from a document with a palette of its
    /// own can, and there is no reason for it to draw in the other
    /// document's colour here.
    fn unsettled_by(cmd: &Command) -> Unsettled {
        match cmd {
            Command::SetKind { id, .. }
            | Command::SetEffects { id, .. }
            | Command::SetMask { id, .. }
            | Command::AddStroke { id, .. }
            | Command::SetStroke { id, .. } => Unsettled::Layer(*id),
            Command::SetSelection { .. } | Command::SetRegions { .. } => Unsettled::Regions,
            // A batch is nothing of its own: every command in it goes
            // through `apply` itself and answers for what it brought. Which
            // matters as much for what it saves as for what it settles — a
            // drag of several layers at once is a batch of transforms a
            // frame, and calling that "everything" would walk the artwork
            // sixty times a second for a colour nothing in it had.
            Command::Batch(_) => Unsettled::Nothing,
            // A palette change reaches every layer; the other two bring
            // colours in without saying where they land.
            Command::SetSwatches { .. }
            | Command::AddNode { .. }
            | Command::RestoreSubtree { .. } => Unsettled::Everything,
            Command::RemoveNode { .. }
            | Command::MoveNode { .. }
            | Command::RemoveStroke { .. }
            | Command::SetName { .. }
            | Command::SetOpacity { .. }
            | Command::SetVisible { .. }
            | Command::SetLocked { .. }
            | Command::SetStyleLink { .. }
            | Command::SetClipped { .. }
            | Command::SetPinning { .. }
            | Command::SetBlendMode { .. }
            | Command::SetTransform { .. }
            | Command::SetGuides { .. }
            | Command::SetDpi { .. }
            // A comp keeps where layers were, and no colour.
            | Command::SetComps { .. }
            // A kept style's colours are settled with the palette, and
            // again on whatever layer it is given to.
            | Command::SetStyles { .. }
            | Command::ResizeCanvas { .. }
            | Command::TurnCanvas { .. }
            | Command::ScaleCanvas { .. }
            | Command::StraightenCanvas { .. }
            | Command::MirrorCanvas { .. } => Unsettled::Nothing,
        }
    }

    /// The same question asked from one layer rather than from the root:
    /// is any layer reachable from `from`, by holding it or by copying
    /// it, on a cycle?
    ///
    /// A whole-document walk costs a map entry per layer, which on a
    /// document of any size is most of what applying a command costs —
    /// and it is asked after every command that could nest anything. It
    /// does not need to be: see the note at the call.
    fn instance_cycle_from(&self, from: NodeId) -> bool {
        self.instance_cycle_among(&[from])
    }

    /// Whether any layer reachable from any of `from` is on a cycle, with
    /// one walk's worth of marks shared between them.
    fn instance_cycle_among(&self, from: &[NodeId]) -> bool {
        // Walked with a stack of its own, not by recursing: a file of a
        // hundred thousand copies, each a copy of the one before and all
        // flat on the page, ran the engine out of stack as it opened, and
        // a few tries later the engine was dead. On the way down is 1,
        // done is 2; met again on the way down is the cycle.
        let mut state: HashMap<NodeId, u8> = HashMap::new();
        let next_of = |id: NodeId, k: usize| -> Option<NodeId> {
            let node = self.node(id).ok()?;
            let of = match node.kind {
                NodeKind::Instance { of, .. } => Some(of),
                _ => None,
            };
            let children = self.children_of(id).unwrap_or(&[]);
            match (of, k) {
                (Some(of), 0) => Some(of),
                (Some(_), k) => children.get(k - 1).copied(),
                (None, k) => children.get(k).copied(),
            }
        };
        for &start in from {
            match state.get(&start) {
                Some(1) => return true,
                Some(_) => continue,
                None => {}
            }
            state.insert(start, 1);
            let mut stack: Vec<(NodeId, usize)> = vec![(start, 0)];
            while let Some(&(id, k)) = stack.last() {
                match next_of(id, k) {
                    Some(on) => {
                        if let Some(top) = stack.last_mut() {
                            top.1 += 1;
                        }
                        match state.get(&on) {
                            Some(1) => return true,
                            Some(_) => {}
                            None => {
                                state.insert(on, 1);
                                stack.push((on, 0));
                            }
                        }
                    }
                    None => {
                        state.insert(id, 2);
                        stack.pop();
                    }
                }
            }
        }
        false
    }

    fn apply_inner(&mut self, cmd: Command) -> Result<Command, DocError> {
        match cmd {
            Command::AddNode {
                parent,
                index,
                node,
            } => {
                if !self.node(parent)?.kind.holds_children() {
                    return Err(DocError::NotAGroup(parent));
                }
                // As for SetTransform: a layer arriving placed by infinity
                // (Repeat at ten thousand percent twenty times) saved as
                // null and the file would not open again.
                if !node.transform.within_reason()
                    || node.mask.as_ref().is_some_and(|m| !m.within_reason())
                    || !node.kind.sized_within_reason()
                {
                    return Err(DocError::PlacedPastReason);
                }
                let siblings = &self.children[&parent];
                if index > siblings.len() {
                    return Err(DocError::IndexOutOfBounds {
                        group: parent,
                        index,
                        len: siblings.len(),
                    });
                }
                if self.next_id >= LAST_SAFE_ID {
                    return Err(DocError::OutOfNumbers);
                }
                let id = NodeId(self.next_id);
                self.next_id += 1;
                self.settle_parents();
                if node.kind.holds_children() {
                    self.children.insert(id, Vec::new());
                }
                self.nodes.insert(id, *node);
                self.children.get_mut(&parent).unwrap().insert(index, id);
                self.parents.insert(id, parent);
                Ok(Command::RemoveNode { id })
            }
            Command::RemoveNode { id } => {
                if id == self.root {
                    return Err(DocError::CannotRemoveRoot);
                }
                self.node(id)?;
                self.settle_parents();
                let (parent, index) = self.parent_and_index(id).ok_or(DocError::UnknownNode(id))?;
                self.children.get_mut(&parent).unwrap().remove(index);
                // Removing a group takes its subtree with it; restore is a
                // whole-subtree re-add.
                let subtree = self.detach_subtree(id);
                Ok(Command::RestoreSubtree {
                    parent,
                    index,
                    subtree,
                })
            }
            Command::RestoreSubtree {
                parent,
                index,
                subtree,
            } => {
                self.children
                    .get(&parent)
                    .ok_or(DocError::UnknownNode(parent))?;
                let id = subtree.root_id;
                // Numbers the page can count, and none taken: put back
                // at 2^60 a layer was kept, and the file saved after it
                // was refused when opened.
                if subtree.nodes.iter().any(|(n, _)| n.0 >= LAST_SAFE_ID) {
                    return Err(DocError::OutOfNumbers);
                }
                if let Some((n, _)) = subtree
                    .nodes
                    .iter()
                    .find(|(n, _)| self.nodes.contains_key(n))
                {
                    return Err(DocError::NotATree(*n));
                }
                // And a subtree of its own layers: its root among them, and
                // every layer its groups hold one of them, each once. One
                // naming a layer already on the page, or a root it did not
                // carry, was kept and saved a file that would not open.
                let ours: std::collections::HashSet<NodeId> =
                    subtree.nodes.iter().map(|(n, _)| *n).collect();
                if !ours.contains(&id) {
                    return Err(DocError::UnknownNode(id));
                }
                if ours.len() != subtree.nodes.len() {
                    // A layer listed twice.
                    let mut seen = std::collections::HashSet::new();
                    let twice = subtree.nodes.iter().find(|(n, _)| !seen.insert(*n));
                    return Err(DocError::NotATree(twice.map_or(id, |(n, _)| *n)));
                }
                let mut held = std::collections::HashSet::new();
                let mut holders = std::collections::HashSet::new();
                for (holder, kids) in &subtree.children {
                    // Only a group or a frame of its own holds layers, and
                    // holds one list.
                    let holds = subtree
                        .nodes
                        .iter()
                        .find(|(n, _)| n == holder)
                        .is_some_and(|(_, node)| node.kind.holds_children());
                    if !holds || !holders.insert(*holder) {
                        return Err(DocError::NotATree(*holder));
                    }
                    for k in kids {
                        if !ours.contains(k) || *k == id || !held.insert(*k) {
                            return Err(DocError::NotATree(*k));
                        }
                    }
                }
                // Every layer but its root held by one of its groups: one
                // held by none was kept where nothing could reach it.
                if let Some((orphan, _)) = subtree
                    .nodes
                    .iter()
                    .find(|(n, _)| *n != id && !held.contains(n))
                {
                    return Err(DocError::NotATree(*orphan));
                }
                let siblings = self.children[&parent].len();
                if index > siblings {
                    return Err(DocError::IndexOutOfBounds {
                        group: parent,
                        index,
                        len: siblings,
                    });
                }
                // And its numbers counted from: put back above the count,
                // the next layer added was given one of them and wrote
                // over it.
                let highest = ours.iter().map(|n| n.0).max().unwrap_or(0);
                self.next_id = self.next_id.max(highest + 1);
                self.settle_parents();
                for (nid, node) in subtree.nodes {
                    if node.kind.holds_children() {
                        self.children.entry(nid).or_default();
                    }
                    self.nodes.insert(nid, node);
                }
                for (nid, kids) in subtree.children {
                    for k in &kids {
                        self.parents.insert(*k, nid);
                    }
                    self.children.insert(nid, kids);
                }
                self.children.get_mut(&parent).unwrap().insert(index, id);
                self.parents.insert(id, parent);
                Ok(Command::RemoveNode { id })
            }
            Command::SetOpacity { id, opacity } => {
                let node = self.nodes.get_mut(&id).ok_or(DocError::UnknownNode(id))?;
                let prev = node.opacity;
                node.opacity = opacity.clamp(0.0, 1.0);
                Ok(Command::SetOpacity { id, opacity: prev })
            }
            Command::SetVisible { id, visible } => {
                let node = self.nodes.get_mut(&id).ok_or(DocError::UnknownNode(id))?;
                let prev = node.visible;
                node.visible = visible;
                Ok(Command::SetVisible { id, visible: prev })
            }
            Command::SetLocked { id, locked } => {
                let node = self.nodes.get_mut(&id).ok_or(DocError::UnknownNode(id))?;
                let prev = node.locked;
                node.locked = locked;
                Ok(Command::SetLocked { id, locked: prev })
            }
            Command::SetStyleLink { id, style } => {
                let node = self.nodes.get_mut(&id).ok_or(DocError::UnknownNode(id))?;
                let prev = std::mem::replace(&mut node.style, style);
                Ok(Command::SetStyleLink { id, style: prev })
            }
            Command::SetClipped { id, clipped } => {
                let node = self.nodes.get_mut(&id).ok_or(DocError::UnknownNode(id))?;
                let prev = node.clipped;
                node.clipped = clipped;
                Ok(Command::SetClipped { id, clipped: prev })
            }
            Command::SetPinning { id, pinned } => {
                let node = self.nodes.get_mut(&id).ok_or(DocError::UnknownNode(id))?;
                let prev = node.pinned;
                node.pinned = pinned;
                Ok(Command::SetPinning { id, pinned: prev })
            }
            Command::SetBlendMode { id, blend } => {
                let node = self.nodes.get_mut(&id).ok_or(DocError::UnknownNode(id))?;
                let prev = node.blend;
                node.blend = blend;
                Ok(Command::SetBlendMode { id, blend: prev })
            }
            Command::SetTransform { id, transform } => {
                // Not a number a file can hold: past what an f32 holds a
                // place became infinity, a document saved after it said
                // null where a number belonged, and would not open again.
                // A billion pixels out is past any drawing as well.
                if !transform.within_reason() {
                    return Err(DocError::PlacedPastReason);
                }
                // The page is where everything is placed, not something
                // placed: the renderer draws it unmoved, while the dirty
                // tracking and the brushes read a transform given to it,
                // and the canvas and the strokes went somewhere else.
                if id == self.root && transform != Transform::default() {
                    return Err(DocError::PageHasNoPlace);
                }
                let node = self.nodes.get_mut(&id).ok_or(DocError::UnknownNode(id))?;
                let prev = node.transform;
                node.transform = transform;
                Ok(Command::SetTransform {
                    id,
                    transform: prev,
                })
            }
            Command::SetKind { id, kind } => {
                // A layer made one that holds others (a group, a frame, a
                // live copy) is given its list of children, and one that
                // holds none any more gives its list up — and one still
                // holding layers cannot become a kind that holds none.
                // Taken as it came, a layer made a frame had no list, and
                // the next layer moved into it stopped the engine for good;
                // a frame made a filter kept children nothing drew, and its
                // undo failed half done.
                if !kind.sized_within_reason() {
                    return Err(DocError::PlacedPastReason);
                }
                let holds = kind.holds_children();
                let held = self
                    .nodes
                    .get(&id)
                    .ok_or(DocError::UnknownNode(id))?
                    .kind
                    .holds_children();
                if held && !holds {
                    // The page itself always holds: made a leaf while
                    // empty, nothing could be added to it ever again.
                    if id == self.root
                        || self.children.get(&id).is_some_and(|kids| !kids.is_empty())
                    {
                        return Err(DocError::KindHoldsChildren(id));
                    }
                    self.children.remove(&id);
                } else if holds && !held {
                    self.children.entry(id).or_default();
                }
                let node = self.nodes.get_mut(&id).ok_or(DocError::UnknownNode(id))?;
                let prev = std::mem::replace(&mut node.kind, *kind);
                Ok(Command::SetKind {
                    id,
                    kind: Box::new(prev),
                })
            }
            Command::AddStroke {
                id,
                index,
                stroke,
                on_mask,
            } => {
                if !stroke_within_reason(&stroke) {
                    return Err(DocError::PlacedPastReason);
                }
                let strokes = self.strokes_mut(id, on_mask)?;
                if index > strokes.len() {
                    let len = strokes.len();
                    return Err(DocError::NoSuchStroke { id, index, len });
                }
                let mut stroke = *stroke;
                stroke.share_region(index.checked_sub(1).and_then(|i| strokes.get(i)));
                strokes.insert(index, stroke);
                Ok(Command::RemoveStroke { id, index, on_mask })
            }
            Command::RemoveStroke { id, index, on_mask } => {
                let strokes = self.strokes_mut(id, on_mask)?;
                if index >= strokes.len() {
                    let len = strokes.len();
                    return Err(DocError::NoSuchStroke { id, index, len });
                }
                let stroke = strokes.remove(index);
                Ok(Command::AddStroke {
                    id,
                    index,
                    stroke: Box::new(stroke),
                    on_mask,
                })
            }
            Command::SetStroke {
                id,
                index,
                stroke,
                on_mask,
            } => {
                if !stroke_within_reason(&stroke) {
                    return Err(DocError::PlacedPastReason);
                }
                let strokes = self.strokes_mut(id, on_mask)?;
                if index >= strokes.len() {
                    let len = strokes.len();
                    return Err(DocError::NoSuchStroke { id, index, len });
                }
                let mut stroke = *stroke;
                stroke.share_region(index.checked_sub(1).and_then(|i| strokes.get(i)));
                let prev = std::mem::replace(&mut strokes[index], stroke);
                Ok(Command::SetStroke {
                    id,
                    index,
                    stroke: Box::new(prev),
                    on_mask,
                })
            }
            Command::SetName { id, name } => {
                let node = self.nodes.get_mut(&id).ok_or(DocError::UnknownNode(id))?;
                let prev = std::mem::replace(&mut node.name, name);
                Ok(Command::SetName { id, name: prev })
            }
            Command::SetMask { id, mask } => {
                // A mask's points and softness held to what a layer's place
                // is held to: past it, the next page operation carried them
                // to infinity, and the file saved after would not open.
                if mask.as_ref().is_some_and(|m| !m.within_reason()) {
                    return Err(DocError::PlacedPastReason);
                }
                let node = self.nodes.get_mut(&id).ok_or(DocError::UnknownNode(id))?;
                let prev = std::mem::replace(&mut node.mask, mask.map(|m| *m));
                Ok(Command::SetMask {
                    id,
                    mask: prev.map(Box::new),
                })
            }
            Command::ResizeCanvas {
                width,
                height,
                dx,
                dy,
            } => {
                if !canvas_fits(width, height) {
                    return Err(DocError::BadCanvasSize(width, height));
                }
                self.page_map_fits(Transform::translation(dx, dy))?;
                let prev = (self.meta.width, self.meta.height);
                let filters = self.filter_kinds();
                self.meta.width = width;
                self.meta.height = height;
                // The shift is a transform of the page's space like any
                // other, so it goes through the one function that carries
                // everything on the page along with it: the layers, what
                // masks them, what they cast, and the guides. A crop that
                // left any of those behind would detach it from the
                // artwork it was placed against.
                self.map_page(Transform::translation(dx, dy), prev);
                Ok(Self::with_filters_back(
                    Command::ResizeCanvas {
                        width: prev.0,
                        height: prev.1,
                        dx: -dx,
                        dy: -dy,
                    },
                    filters,
                ))
            }
            Command::MirrorCanvas { across_x } => {
                let (w, h) = (self.meta.width as f32, self.meta.height as f32);
                let same = (self.meta.width, self.meta.height);
                let mirror = if across_x {
                    Transform {
                        a: -1.0,
                        e: w,
                        ..Default::default()
                    }
                } else {
                    Transform {
                        d: -1.0,
                        f: h,
                        ..Default::default()
                    }
                };
                self.page_map_fits(mirror)?;
                let filters = self.filter_kinds();
                self.map_page(mirror, same);
                Ok(Self::with_filters_back(
                    Command::MirrorCanvas { across_x },
                    filters,
                ))
            }
            Command::StraightenCanvas {
                degrees,
                width,
                height,
                keep,
            } => {
                if !canvas_fits(width, height) {
                    return Err(DocError::BadCanvasSize(width, height));
                }
                let prev = (self.meta.width, self.meta.height);
                let guides_were = self.guides.clone();
                let styles_were = self.styles.clone();
                let comps_were = self.comps.clone();
                let placed_were: Vec<(NodeId, Transform)> = self
                    .children
                    .get(&self.root)
                    .into_iter()
                    .flatten()
                    .filter_map(|id| self.nodes.get(id).map(|n| (*id, n.transform)))
                    .collect();
                // The radial masks as they are, for the way back.
                let was: Vec<(NodeId, Mask)> = self
                    .nodes
                    .iter()
                    .filter_map(|(id, n)| {
                        n.mask
                            .as_ref()
                            .filter(|m| m.holds_gradient(true))
                            .map(|m| (*id, m.clone()))
                    })
                    .collect();
                // And the region picked out, and those kept.
                let (selection_was, regions_were) = (self.selection.clone(), self.regions.clone());
                let (cx, cy) = (prev.0 as f32 / 2.0, prev.1 as f32 / 2.0);
                let (nx, ny) = (width as f32 / 2.0, height as f32 / 2.0);
                let (s, c) = degrees.to_radians().sin_cos();
                // Turned about the middle of the page it was, and landed
                // on the middle of the page it becomes: p' = R(p - old
                // middle) + new middle. Written out, the turn's own
                // translation is what carries the second half.
                let turn = Transform {
                    a: c,
                    b: s,
                    c: -s,
                    d: c,
                    e: nx - (c * cx - s * cy),
                    f: ny - (s * cx + c * cy),
                };
                self.page_map_fits(turn)?;
                self.meta.width = width;
                self.meta.height = height;
                let filters = self.filter_kinds();
                self.map_page(turn, prev);
                for (id, mask) in keep {
                    if let Some(node) = self.nodes.get_mut(&id) {
                        node.mask = Some(mask);
                    }
                }
                let back = Self::with_filters_back(
                    Command::StraightenCanvas {
                        degrees: -degrees,
                        width: prev.0,
                        height: prev.1,
                        keep: was,
                    },
                    filters,
                );
                // And the guides and the layers' places set back exactly.
                // A slanted guide is stood level through the page's middle,
                // which turning back cannot undo: each straighten undone
                // and redone moved the guides a little further (a guide at
                // 90 came to 75 in three), and a layer's place came back a
                // rounding off.
                let mut cmds = match back {
                    Command::Batch(cmds) => cmds,
                    one => vec![one],
                };
                cmds.push(Command::SetStyles {
                    styles: styles_were,
                });
                // (And the comps' own, or the one shown was shown no more
                // once a straighten was tried and let go of.)
                cmds.push(Command::SetComps { comps: comps_were });
                cmds.push(Command::SetGuides {
                    guides: guides_were,
                });
                cmds.push(Command::SetSelection {
                    selection: selection_was,
                });
                cmds.push(Command::SetRegions {
                    regions: regions_were,
                });
                cmds.extend(
                    placed_were
                        .into_iter()
                        .map(|(id, transform)| Command::SetTransform { id, transform }),
                );
                Ok(Command::Batch(cmds))
            }
            Command::TurnCanvas { quarters } => {
                let turns = quarters % 4;
                if turns == 0 {
                    return Ok(Command::TurnCanvas { quarters: 0 });
                }
                let (w, h) = (self.meta.width as f32, self.meta.height as f32);
                // The page's own corners decide where everything lands:
                // turned clockwise, the old page's top-left corner
                // becomes the new page's top-right one, so the turn
                // carries a shift with it that puts the page back over
                // its own origin.
                let turn = match turns {
                    1 => Transform {
                        a: 0.0,
                        b: 1.0,
                        c: -1.0,
                        d: 0.0,
                        e: h,
                        f: 0.0,
                    },
                    2 => Transform {
                        a: -1.0,
                        b: 0.0,
                        c: 0.0,
                        d: -1.0,
                        e: w,
                        f: h,
                    },
                    _ => Transform {
                        a: 0.0,
                        b: -1.0,
                        c: 1.0,
                        d: 0.0,
                        e: 0.0,
                        f: w,
                    },
                };
                self.page_map_fits(turn)?;
                let was = (self.meta.width, self.meta.height);
                if turns % 2 == 1 {
                    std::mem::swap(&mut self.meta.width, &mut self.meta.height);
                }
                let filters = self.filter_kinds();
                self.map_page(turn, was);
                Ok(Self::with_filters_back(
                    Command::TurnCanvas {
                        quarters: 4 - turns,
                    },
                    filters,
                ))
            }
            Command::ScaleCanvas {
                factor,
                width,
                height,
            } => {
                if !canvas_fits(width, height) {
                    return Err(DocError::BadCanvasSize(width, height));
                }
                if !(factor.is_finite() && factor > 0.0) {
                    return Err(DocError::BadCanvasSize(width, height));
                }
                let prev = (self.meta.width, self.meta.height);
                let filters = self.filter_kinds();
                // Where each layer on the page stood, to be set back to
                // exactly: scaled each way by what fills the page, there
                // and back came to 0.99999994 rather than 1.
                let placed: Vec<(NodeId, Transform)> = self
                    .children
                    .get(&self.root)
                    .into_iter()
                    .flatten()
                    .filter_map(|id| self.nodes.get(id).map(|n| (*id, n.transform)))
                    .collect();
                // And every layer's effects and mask, and the guides, as
                // they were: a blur or a feather is carried by the larger
                // of the two scales, which differ on a rounded page, and
                // the way back by its own larger — undo after undo the
                // shadows grew, a third of a percent each time.
                let looks: Vec<(NodeId, Vec<Effect>, Option<Box<Mask>>)> = self
                    .nodes
                    .iter()
                    .filter(|(_, n)| !n.effects.is_empty() || n.mask.is_some())
                    .map(|(id, n)| (*id, n.effects.clone(), n.mask.clone().map(Box::new)))
                    .collect();
                let guides_were = self.guides.clone();
                let styles_were = self.styles.clone();
                // And the page's own picked region, the regions kept by
                // name and the comps' places, the same way: carried there
                // and back, a selection's softness grew from 5.5 to 6.5
                // in fifty.
                let selection_was = self.selection.clone();
                let regions_were = self.regions.clone();
                let comps_were = self.comps.clone();
                // Each way by what fills the page, where the size said is
                // the scale's own rounded (or the rounding it undoes): a
                // page of 401 at a half is 201, and at exactly a half its
                // picture left the last column half covered.
                let along = |was: u32, now: u32| -> f32 {
                    let (was_f, now_f) = (was as f32, now as f32);
                    if was > 0
                        && ((was_f * factor).round() == now_f || (now_f / factor).round() == was_f)
                    {
                        now_f / was_f
                    } else {
                        factor
                    }
                };
                let scale = Transform {
                    a: along(prev.0, width),
                    d: along(prev.1, height),
                    ..Default::default()
                };
                self.page_map_fits(scale)?;
                self.meta.width = width;
                self.meta.height = height;
                self.map_page(scale, prev);
                let back = Self::with_filters_back(
                    Command::ScaleCanvas {
                        factor: 1.0 / factor,
                        width: prev.0,
                        height: prev.1,
                    },
                    filters,
                );
                let mut cmds = match back {
                    Command::Batch(cmds) => cmds,
                    one => vec![one],
                };
                cmds.extend(
                    placed
                        .into_iter()
                        .map(|(id, transform)| Command::SetTransform { id, transform }),
                );
                for (id, effects, mask) in looks {
                    cmds.push(Command::SetEffects { id, effects });
                    cmds.push(Command::SetMask { id, mask });
                }
                cmds.push(Command::SetGuides {
                    guides: guides_were,
                });
                cmds.push(Command::SetSelection {
                    selection: selection_was,
                });
                cmds.push(Command::SetRegions {
                    regions: regions_were,
                });
                cmds.push(Command::SetComps { comps: comps_were });
                cmds.push(Command::SetStyles {
                    styles: styles_were,
                });
                Ok(Command::Batch(cmds))
            }
            Command::SetDpi { dpi } => {
                let prev = std::mem::replace(&mut self.meta.dpi, dpi);
                Ok(Command::SetDpi { dpi: prev })
            }
            Command::SetGuides { guides } => {
                let prev = std::mem::replace(&mut self.guides, guides);
                Ok(Command::SetGuides { guides: prev })
            }
            Command::SetRegions { regions } => {
                if regions.iter().any(|r| !r.mask.within_reason()) {
                    return Err(DocError::PlacedPastReason);
                }
                let prev = std::mem::replace(&mut self.regions, regions);
                Ok(Command::SetRegions { regions: prev })
            }
            Command::SetComps { comps } => {
                let prev = std::mem::replace(&mut self.comps, comps);
                Ok(Command::SetComps { comps: prev })
            }
            Command::SetStyles { styles } => {
                if styles
                    .iter()
                    .any(|k| k.look.effects.len() > Effect::MOST_ON_A_LAYER)
                {
                    return Err(DocError::TooManyEffects);
                }
                let prev = std::mem::replace(&mut self.styles, styles);
                Ok(Command::SetStyles { styles: prev })
            }
            Command::SetSwatches { swatches } => {
                let prev = std::mem::replace(&mut self.swatches, swatches);
                // Every colour that reached for an entry follows — see
                // `unsettled_by`, which is where that happens, so that a
                // palette change and a layer arriving are settled the
                // same way.
                Ok(Command::SetSwatches { swatches: prev })
            }
            Command::SetSelection { selection } => {
                // Held as a layer's mask is: the selection is carried by
                // every change of the page, and one at 3e38 went to
                // infinity with the first turn and saved a file that
                // would not open.
                if selection.as_ref().is_some_and(|m| !m.within_reason()) {
                    return Err(DocError::PlacedPastReason);
                }
                let prev = std::mem::replace(&mut self.selection, selection);
                Ok(Command::SetSelection { selection: prev })
            }
            Command::SetEffects { id, effects } => {
                // As many as a file is held to on opening, and no more: a
                // kept style or a pasted look gave one layer thousands.
                if effects.len() > Effect::MOST_ON_A_LAYER {
                    return Err(DocError::TooManyEffects);
                }
                let node = self.nodes.get_mut(&id).ok_or(DocError::UnknownNode(id))?;
                let prev = std::mem::replace(&mut node.effects, effects);
                Ok(Command::SetEffects { id, effects: prev })
            }
            Command::MoveNode { id, parent, index } => {
                if id == self.root {
                    return Err(DocError::CannotRemoveRoot);
                }
                if !self.node(parent)?.kind.holds_children() {
                    return Err(DocError::NotAGroup(parent));
                }
                if self.is_descendant(id, parent) {
                    return Err(DocError::MoveIntoOwnSubtree(id));
                }
                self.settle_parents();
                let (old_parent, old_index) =
                    self.parent_and_index(id).ok_or(DocError::UnknownNode(id))?;
                self.children
                    .get_mut(&old_parent)
                    .unwrap()
                    .remove(old_index);
                let dest = self.children.get_mut(&parent).unwrap();
                dest.insert(index.min(dest.len()), id);
                self.parents.insert(id, parent);
                Ok(Command::MoveNode {
                    id,
                    parent: old_parent,
                    index: old_index,
                })
            }
            Command::Batch(cmds) => {
                let mut inverses = Vec::with_capacity(cmds.len());
                // Where the ids stood before any of this. A batch that
                // fails did not happen, so the ids it took are free
                // again — and giving them back is what makes "nothing
                // changed" true of the whole document rather than of
                // everything except a counter. This is not the same
                // question as undo, where the ids must stay taken: an
                // undone add can be redone, and whatever else referred
                // to that layer while it existed still says its id.
                let ids = self.next_id;
                for cmd in cmds {
                    match self.apply(cmd) {
                        Ok(inverse) => inverses.push(inverse),
                        Err(e) => {
                            // Roll back what already applied; these inverses
                            // came from successful applies, so they succeed.
                            for inverse in inverses.into_iter().rev() {
                                let _ = self.apply(inverse);
                            }
                            self.next_id = ids;
                            return Err(e);
                        }
                    }
                }
                inverses.reverse();
                Ok(Command::Batch(inverses))
            }
        }
    }

    /// How deep the layers nest, counted iteratively so that measuring it
    /// is safe on a tree too deep to walk.
    fn depth(&self) -> usize {
        let mut deepest = 0usize;
        let mut stack = vec![(self.root, 0usize)];
        while let Some((id, at)) = stack.pop() {
            deepest = deepest.max(at);
            if let Some(kids) = self.children.get(&id) {
                for &kid in kids {
                    stack.push((kid, at + 1));
                }
            }
        }
        deepest
    }

    /// Whether the layers form a tree, and refusing to say yes when they
    /// do not.
    ///
    /// Every command in this editor keeps them one, so nothing that has
    /// been applied can fail this. A *file* can: it says which layers
    /// there are and which layers each group holds as two separate lists,
    /// and nothing about the format stops one of those lists naming a
    /// layer that is not in the other, or naming the same layer twice, or
    /// naming one of its own ancestors.
    ///
    /// The last of those is why this exists rather than being tidiness. A
    /// group holding its own ancestor is a walk that never ends: opening
    /// such a file and drawing it overflowed the stack and took the
    /// process with it, which is a crash from being handed a file. So
    /// this is refused where the id counter was repaired — there is no
    /// version of a cycle that is what somebody meant, and no reading of
    /// it that keeps their work.
    ///
    /// The order matters: the tree is checked before the copies are,
    /// because the check for a copy of itself walks the layers and would
    /// go round a cycle in them forever.
    pub fn check_structure(&self) -> Result<(), DocError> {
        if !self.nodes.contains_key(&self.root) {
            return Err(DocError::UnknownNode(self.root));
        }
        // The page is a group of layers: a file whose page is a shape
        // opened blank, its layers gone without a word, and nothing could
        // be drawn on it.
        if !matches!(self.nodes[&self.root].kind, NodeKind::Group) {
            return Err(DocError::NotATree(self.root));
        }
        let mut seen = std::collections::HashSet::new();
        seen.insert(self.root);
        let mut stack = vec![self.root];
        while let Some(id) = stack.pop() {
            let kids = match self.children.get(&id) {
                Some(kids) => kids.clone(),
                None => continue,
            };
            for kid in kids {
                if !self.nodes.contains_key(&kid) {
                    return Err(DocError::UnknownNode(kid));
                }
                if !seen.insert(kid) {
                    return Err(DocError::NotATree(kid));
                }
                stack.push(kid);
            }
        }
        // Before the copies are asked about, because that check recurses
        // and a tree too deep to walk is what this refuses.
        if self.depth() > MAX_DEPTH {
            return Err(DocError::TooDeep { limit: MAX_DEPTH });
        }
        // From every layer a file holds, not the page alone: two copies of
        // each other held by nothing opened without a word, and Export ›
        // PSD, which reads every layer's box, went round them until the
        // engine stopped.
        let all: Vec<NodeId> = self.nodes.keys().copied().collect();
        if self.instance_cycle_among(&all) {
            return Err(DocError::InstanceCycle);
        }
        // And what drawing it would take, following copies to what they
        // copy: a 3 KB file of groups each holding two copies of the one
        // before doubled the work at every level and held the page for
        // minutes, and a chain of copies each wrapped in a group drew
        // deeper than the engine's stack goes.
        // Wider than an edit is held to, so whatever the editor let be
        // made, with layers added to an original after it was copied, a
        // group or two wrapped round it, still opens.
        let mut known = HashMap::new();
        match self.drawn_reach(self.root, 0, OPEN_DRAWN_DEPTH, &mut known) {
            None => {
                return Err(DocError::TooDeep {
                    limit: OPEN_DRAWN_DEPTH,
                })
            }
            // Only where the copies multiply the layers past all measure:
            // a file made to double at every level draws thousands of
            // times its own size.
            Some((_, draws)) if draws > OPEN_DRAWN => return Err(DocError::TooMuchToDraw),
            Some(_) => {}
        }
        Ok(())
    }

    /// How deep drawing `id` goes and how many layers it draws, a copy
    /// counted as what it copies. `None` past [`MAX_DEPTH`].
    fn drawn_reach(
        &self,
        id: NodeId,
        level: usize,
        most: usize,
        known: &mut HashMap<NodeId, (usize, u64)>,
    ) -> Option<(usize, u64)> {
        if let Some(&reach) = known.get(&id) {
            return (level + reach.0 <= most + 1).then_some(reach);
        }
        if level > most {
            return None;
        }
        let mut depth = 0;
        let mut draws: u64 = 1;
        let copied = match self.nodes.get(&id).map(|n| &n.kind) {
            Some(NodeKind::Instance { of, .. }) => Some(*of),
            _ => None,
        };
        let kids = self.children.get(&id).cloned().unwrap_or_default();
        for next in copied.into_iter().chain(kids) {
            let (d, n) = self.drawn_reach(next, level + 1, most, known)?;
            depth = depth.max(d);
            draws = draws.saturating_add(n);
        }
        let reach = (depth + 1, draws);
        known.insert(id, reach);
        Some(reach)
    }

    /// Every layer that holds others given a list of them, empty where a
    /// file named none: a page or a group read without one opened, and
    /// the first layer added to it stopped the engine.
    pub fn give_holders_lists(&mut self) {
        let holders: Vec<NodeId> = self
            .nodes
            .iter()
            .filter(|(_, n)| n.kind.holds_children())
            .map(|(id, _)| *id)
            .collect();
        for id in holders {
            self.children.entry(id).or_default();
        }
    }

    /// Forget the child lists of layers the page does not reach. A file
    /// says what each group holds as lists keyed by the group's id, and
    /// nothing stopped it keying one by a layer no group holds, or by an
    /// id no layer has: nothing drew those lists, but every walk up to a
    /// layer's parents read them, so one listing a layer of the page, or
    /// itself, gave that layer a second parent or a loop to walk round,
    /// and the first click stopped the engine. Repaired rather than
    /// refused: a list off the tree draws nothing and holds nothing the
    /// page shows. Owed, like `settle_next_id`, by anything that reads a
    /// document in, before anything asks a layer for its parent.
    ///
    /// So is a list keyed by a layer that holds nothing — a rectangle
    /// given children, or a group whose kind was made a shape with its
    /// list left behind. Nothing drew them, but the list was kept: the
    /// panel left them out, and deleting the layer could not be undone
    /// (putting it back refused a layer that holds nothing holding a list)
    /// and lost the step.
    pub fn drop_lists_off_the_tree(&mut self) {
        let mut seen = std::collections::HashSet::new();
        let mut stack = vec![self.root];
        while let Some(id) = stack.pop() {
            if !seen.insert(id) {
                continue;
            }
            let holds =
                id == self.root || self.nodes.get(&id).is_some_and(|n| n.kind.holds_children());
            if !holds {
                continue;
            }
            if let Some(kids) = self.children.get(&id) {
                stack.extend(kids.iter().copied());
            }
        }
        let before = self.children.len();
        let root = self.root;
        let nodes = &self.nodes;
        self.children.retain(|id, _| {
            seen.contains(id)
                && (*id == root || nodes.get(id).is_some_and(|n| n.kind.holds_children()))
        });
        if self.children.len() != before {
            self.parents_read.take();
            self.parents_built = false;
            self.parents.clear();
        }
    }

    /// Move the id counter past every id in the document, if it is behind.
    ///
    /// The counter is bookkeeping rather than artwork: nothing looks at it
    /// and it is only ever handed out. But it is written into a file along
    /// with everything else, and a file that says a smaller number than
    /// the ids it holds is a file where the next layer added *replaces* an
    /// existing one — the id is taken, the node under it is overwritten,
    /// and the tree is left with two places claiming the same layer. A
    /// hand-edited file can say that, and so can one written by something
    /// that got it wrong.
    ///
    /// Repaired rather than refused, deliberately. Where a file's account
    /// of its artwork contradicts the artwork — a resource whose size does
    /// not match its bytes — there is nothing to do but refuse it. A
    /// counter is not the artwork, and throwing somebody's work away over
    /// a number nobody sees would be the wrong trade.
    ///
    /// Anything that deserializes a `Document` owes this call; the
    /// container makes it for every file it opens.
    pub fn settle_next_id(&mut self) {
        let past = self
            .nodes
            .keys()
            .map(|id| id.0.saturating_add(1))
            .max()
            .unwrap_or(1);
        // A counter a file says is far past every layer it holds is put
        // back just past them: at the top of its range the next layer
        // took the last number and the count wrapped round to nought.
        // Held well short of where the page can no longer count (2^53):
        // put back at the edge itself, two layers added later crossed it,
        // and the file then saved was refused when opened.
        self.next_id = if self.next_id >= LAST_SAFE_ID {
            past
        } else {
            self.next_id.max(past)
        };
    }

    /// The largest number any layer has, if there is a layer. A file
    /// whose layers reach [`LAST_SAFE_ID`] is refused when it is opened.
    pub fn highest_id(&self) -> Option<u64> {
        self.nodes.keys().map(|id| id.0).max()
    }

    /// Read every copy's stand-ins as *positions* among the original's
    /// layers and point them at the layers themselves, for a file written
    /// when that is what they were.
    ///
    /// `NodeKind::Instance::replaces` used to say where, among the
    /// original's children, each of the copy's own layers stood; it says
    /// which layer it stands in for now, because a position is only true
    /// until those children are added to or reordered and then it quietly
    /// means a different layer. Both are lists of numbers in a file, so
    /// nothing about the bytes says which a file meant — the format
    /// version does, and this is called for the ones that meant
    /// positions. Answers how many copies it re-pointed.
    ///
    /// A position past the end of the original's layers is left as it is:
    /// it stood for nothing then and stands for nothing now, and what is
    /// wanted of such a layer — that it goes on being drawn after the
    /// original's contents — is what an id nothing matches already does.
    pub fn settle_stand_ins_from_positions(&mut self) -> usize {
        let was: Vec<(NodeId, Vec<usize>)> = self
            .nodes
            .iter()
            .filter_map(|(id, node)| match &node.kind {
                NodeKind::Instance { replaces, .. } if !replaces.is_empty() => {
                    Some((*id, replaces.iter().map(|r| r.0 as usize).collect()))
                }
                _ => None,
            })
            .collect();
        let mut moved = 0;
        for (id, positions) in was {
            let Some(NodeKind::Instance { of, .. }) = self.nodes.get(&id).map(|n| &n.kind) else {
                continue;
            };
            let theirs = self.children.get(of).cloned().unwrap_or_default();
            let now: Vec<NodeId> = positions
                .iter()
                .map(|&i| theirs.get(i).copied().unwrap_or(NodeId(u64::MAX)))
                .collect();
            if let Some(NodeKind::Instance { replaces, .. }) =
                self.nodes.get_mut(&id).map(|n| &mut n.kind)
            {
                *replaces = now;
                moved += 1;
            }
        }
        moved
    }

    /// Point every colour that stands for a swatch at what the palette
    /// now says it means, and answer how many were re-pointed.
    ///
    /// A colour reaching for a palette entry carries what that entry
    /// means as well as its name (see [`AuthoredColor::Named`]), so that
    /// it is still a colour away from this document — pasted into another
    /// file, handed to an exporter, or left behind when the name is taken
    /// out of the palette. This is the other half of that bargain: after
    /// it, no colour in the document disagrees with the palette about a
    /// name the palette has.
    ///
    /// A name the palette does not have is left alone, which is what
    /// makes taking an entry out of the palette leave the page looking
    /// exactly as it did.
    ///
    /// Anything that deserializes a `Document` owes this call, as it owes
    /// [`Document::settle_next_id`]: a file can say a red called "Ink"
    /// while its palette says "Ink" is blue, and the palette is the one
    /// that decides.
    ///
    /// [`AuthoredColor::Named`]: chitrakar_color::AuthoredColor::Named
    pub fn settle_swatches(&mut self) -> usize {
        // A document with no palette has nothing that could disagree with
        // it, and this runs after every command that could have brought a
        // colour in — a drag of several layers at once asks for it a
        // hundred times a second.
        if self.swatches.is_empty() {
            return 0;
        }
        let palette = self.palette();
        let mut moved = 0;
        let mut settle = |color: &mut chitrakar_color::AuthoredColor| {
            if settle_color(&palette, color) {
                moved += 1;
            }
        };
        for node in self.nodes.values_mut() {
            node.each_color_mut(&mut settle);
        }
        // The colours nothing draws are kept in step too — see
        // [`Mask::each_color_mut`].
        if let Some(picked) = &mut self.selection {
            picked.each_color_mut(&mut settle);
        }
        for kept in &mut self.regions {
            kept.mask.each_color_mut(&mut settle);
        }
        for kept in &mut self.styles {
            kept.look.each_color_mut(&mut settle);
        }
        moved
    }

    /// [`Document::settle_swatches`] after a palette change, with what it
    /// moved written into the change's inverse.
    ///
    /// Undoing the palette settles against the old one, which puts back
    /// every colour that reached for an entry the old palette had. It
    /// cannot put back one whose name the old palette did not hold — a
    /// colour pasted in from another file, or left behind by an entry
    /// taken out — so an entry added under that name moved it for good,
    /// and undo left it in the new colour. The colours that are about to
    /// move are kept as they stand and given back with the old palette.
    fn settle_for_palette(&mut self, inverse: Command) -> Command {
        if self.swatches.is_empty() {
            return inverse;
        }
        let palette = self.palette();
        let would = |c: &mut chitrakar_color::AuthoredColor| {
            let mut probe = c.clone();
            settle_color(&palette, &mut probe)
        };
        let mut moving: Vec<(NodeId, Node)> = Vec::new();
        for (id, node) in self.nodes.iter_mut() {
            let mut moves = false;
            node.each_color_mut(&mut |c| moves |= would(c));
            if moves {
                moving.push((*id, node.clone()));
            }
        }
        let mut picked_moves = false;
        if let Some(picked) = &mut self.selection {
            picked.each_color_mut(&mut |c| picked_moves |= would(c));
        }
        let picked_was = picked_moves.then(|| self.selection.clone());
        let mut kept_moves = false;
        for kept in &mut self.regions {
            kept.mask.each_color_mut(&mut |c| kept_moves |= would(c));
        }
        let kept_was = kept_moves.then(|| self.regions.clone());
        let mut style_moves = false;
        for kept in &mut self.styles {
            kept.look.each_color_mut(&mut |c| style_moves |= would(c));
        }
        let styles_were = style_moves.then(|| self.styles.clone());
        self.settle_swatches();
        if moving.is_empty() && picked_was.is_none() && kept_was.is_none() && styles_were.is_none()
        {
            return inverse;
        }
        moving.sort_by_key(|(id, _)| *id);
        let mut back = vec![inverse];
        for (id, node) in moving {
            back.push(Command::SetKind {
                id,
                kind: Box::new(node.kind),
            });
            back.push(Command::SetEffects {
                id,
                effects: node.effects,
            });
            back.push(Command::SetMask {
                id,
                mask: node.mask.map(Box::new),
            });
        }
        if let Some(selection) = picked_was {
            back.push(Command::SetSelection { selection });
        }
        if let Some(regions) = kept_was {
            back.push(Command::SetRegions { regions });
        }
        if let Some(styles) = styles_were {
            back.push(Command::SetStyles { styles });
        }
        Command::Batch(back)
    }

    /// [`Document::settle_swatches`] for one layer — what a command that
    /// brings colours in on a layer owes, without walking a document that
    /// a long brush stroke could make large.
    fn settle_layer_swatches(&mut self, id: NodeId) {
        if self.swatches.is_empty() {
            return;
        }
        let palette = self.palette();
        if let Some(node) = self.nodes.get_mut(&id) {
            node.each_color_mut(&mut |color| {
                settle_color(&palette, color);
            });
        }
    }

    /// The same for the region picked out of the page and the ones kept by
    /// name. A marquee drag lands one of these a frame, so it is worth not
    /// walking the artwork for a colour no part of the artwork holds.
    fn settle_region_swatches(&mut self) {
        if self.swatches.is_empty() {
            return;
        }
        let palette = self.palette();
        let mut settle = |color: &mut chitrakar_color::AuthoredColor| {
            settle_color(&palette, color);
        };
        if let Some(picked) = &mut self.selection {
            picked.each_color_mut(&mut settle);
        }
        for kept in &mut self.regions {
            kept.mask.each_color_mut(&mut settle);
        }
    }

    /// What each name in the palette means.
    ///
    /// A palette entry is a definition, so it is read flat: an entry that
    /// names another entry is not something the editor makes, and
    /// following one would be a lookup with no end in sight.
    fn palette(&self) -> HashMap<String, chitrakar_color::AuthoredColor> {
        self.swatches
            .iter()
            .map(|sw| (sw.name.clone(), sw.color.flat().clone()))
            .collect()
    }

    /// The id the next added node will get — lets callers build a [`Batch`]
    /// that adds a node and immediately references it (e.g. grouping).
    ///
    /// [`Batch`]: Command::Batch
    pub fn peek_next_id(&self) -> NodeId {
        NodeId(self.next_id)
    }

    fn detach_subtree(&mut self, id: NodeId) -> Subtree {
        let mut subtree = Subtree {
            root_id: id,
            nodes: Vec::new(),
            children: Vec::new(),
        };
        let mut stack = vec![id];
        while let Some(nid) = stack.pop() {
            if let Some(node) = self.nodes.remove(&nid) {
                subtree.nodes.push((nid, node));
            }
            self.parents.remove(&nid);
            if let Some(kids) = self.children.remove(&nid) {
                stack.extend(kids.iter().copied());
                subtree.children.push((nid, kids));
            }
        }
        subtree
    }
}

/// Content id of a resource: FNV-1a over dimensions and bytes, hex-encoded.
/// Stable across sessions so identical placements dedupe in the pool and in
/// saved containers.
pub fn content_id(width: u32, height: u32, rgba8: &[u8]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut eat = |b: u8| {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    };
    for b in width.to_le_bytes().into_iter().chain(height.to_le_bytes()) {
        eat(b);
    }
    for &b in rgba8 {
        eat(b);
    }
    format!("{hash:016x}")
}

/// A detached document fragment carried inside undo data.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Subtree {
    root_id: NodeId,
    nodes: Vec<(NodeId, Node)>,
    children: Vec<(NodeId, Vec<NodeId>)>,
}

impl Subtree {
    /// The node this subtree restores at its top.
    pub fn root_id(&self) -> NodeId {
        self.root_id
    }
}

/// Every mutation of a [`Document`]. Serializable — the foundation for undo,
/// history persistence, and future collaboration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Command {
    AddNode {
        parent: NodeId,
        index: usize,
        node: Box<Node>,
    },
    RemoveNode {
        id: NodeId,
    },
    RestoreSubtree {
        parent: NodeId,
        index: usize,
        subtree: Subtree,
    },
    SetOpacity {
        id: NodeId,
        opacity: f32,
    },
    SetVisible {
        id: NodeId,
        visible: bool,
    },
    /// Keep a layer from being picked or moved on the canvas.
    SetLocked {
        id: NodeId,
        locked: bool,
    },
    /// Say which kept style a layer follows, or that it follows none
    /// (`Node::style`). Changes nothing drawn: the look itself comes with
    /// the commands beside it.
    SetStyleLink {
        id: NodeId,
        #[serde(default)]
        style: Option<String>,
    },
    /// Confine a layer to the one below it, or let it out again.
    SetClipped {
        id: NodeId,
        clipped: bool,
    },
    /// Say what a layer does when the frame around it is resized.
    SetPinning {
        id: NodeId,
        pinned: Pinning,
    },
    SetBlendMode {
        id: NodeId,
        blend: BlendMode,
    },
    SetTransform {
        id: NodeId,
        transform: Transform,
    },
    SetKind {
        id: NodeId,
        kind: Box<NodeKind>,
    },
    /// Lay a stroke onto a paint layer, at `index` in the order the
    /// layer's strokes are painted in. With `on_mask`, it goes onto the
    /// node's painted mask instead of the node itself.
    AddStroke {
        id: NodeId,
        index: usize,
        stroke: Box<PaintStroke>,
        #[serde(default)]
        on_mask: bool,
    },
    /// Take one back off.
    RemoveStroke {
        id: NodeId,
        index: usize,
        #[serde(default)]
        on_mask: bool,
    },
    /// Replace one in place, which is what a brush gesture does to the
    /// stroke it is still drawing.
    SetStroke {
        id: NodeId,
        index: usize,
        stroke: Box<PaintStroke>,
        #[serde(default)]
        on_mask: bool,
    },
    SetName {
        id: NodeId,
        name: String,
    },
    /// Attach, replace, or clear (None) a node's mask.
    SetMask {
        id: NodeId,
        mask: Option<Box<Mask>>,
    },
    /// Replace a node's whole effect list. Whole rather than per-effect so
    /// adding, removing, reordering and retuning are all one command with
    /// one obvious inverse.
    SetEffects {
        id: NodeId,
        effects: Vec<Effect>,
    },
    /// The page's pixels an inch: what a millimetre of it is. Nothing on
    /// it moves; with the page resampled it is one step, which taken back
    /// leaves it the size on paper it was.
    SetDpi {
        dpi: f32,
    },
    /// Replace the document's guides. Whole-list, like effects: adding,
    /// moving and clearing one are then the same command with the same
    /// obvious inverse.
    SetGuides {
        guides: Vec<Guide>,
    },
    /// Replace the document's palette, the same whole-list way.
    SetSwatches {
        swatches: Vec<Swatch>,
    },
    /// Replace the looks kept by name, the same whole-list way.
    SetStyles {
        styles: Vec<KeptStyle>,
    },
    /// Replace the regions kept by name, the same whole-list way:
    /// keeping one, renaming one and forgetting one are then the same
    /// command with the same obvious inverse.
    SetRegions {
        regions: Vec<KeptRegion>,
    },
    /// Replace the states of the page kept by name, the same whole-list
    /// way.
    SetComps {
        comps: Vec<LayerComp>,
    },
    /// Replace the region picked out of the page — `None` for nothing
    /// picked out. Whole-value, so picking, adding to, taking from and
    /// dropping a selection are all the one command with the one
    /// obvious inverse.
    SetSelection {
        selection: Option<Box<Mask>>,
    },
    /// Change the page's size, shifting every top-level layer by
    /// `(dx, dy)` so a crop keeps the picture where it was. Its own
    /// inverse in shape: the old size, and the shift the other way.
    ResizeCanvas {
        width: u32,
        height: u32,
        dx: f32,
        dy: f32,
    },
    /// Mirror the page, left to right across its middle when `across_x`
    /// and top to bottom when not. The page keeps its size and
    /// everything on it — layers and guides — is reflected with it. Its
    /// own inverse: doing it twice is doing nothing.
    MirrorCanvas {
        across_x: bool,
    },
    /// Turn the page by any angle about its own middle and give it the
    /// size it should have afterwards, the middle of the new page landing
    /// on the middle of the old one. What a crooked horizon is put right
    /// with — and non-destructive here in a way it is not in a pixel
    /// editor, since a turned layer is a transform rather than resampled
    /// pixels, and the corners it takes in are off the page rather than
    /// gone.
    ///
    /// The size is asked for rather than worked out, so the command says
    /// exactly what it does: its inverse is the turn back with the old
    /// size, which lands every point where it started.
    /// [`straightened_size`] is what a caller usually asks for it.
    StraightenCanvas {
        degrees: f32,
        width: u32,
        height: u32,
        /// Radial masks to lay on once the page has turned, as they were:
        /// what an undo carries. A radial mask stays upright through a
        /// turn that is not a quarter one (`Mask::carried_through`), so
        /// turning back alone did not give the mask it began as, and each
        /// undo and redo drifted it further. Empty for a straighten asked
        /// for, which carries masks as a turn does.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        keep: Vec<(NodeId, Mask)>,
    },
    /// Turn the page a quarter of the way round, `quarters` times
    /// clockwise. An odd number swaps the page's width and height, and
    /// everything on it — layers and guides alike — turns with it, so
    /// what the page holds is unchanged and only its orientation is not.
    /// Its own inverse in shape: the same command with the turn made up
    /// to a full circle. A page that fits can always be stood on its
    /// end, since what a page may be is the same either way round.
    TurnCanvas {
        quarters: u8,
    },
    /// Scale everything on the page by `factor` (each way by exactly what
    /// fills the page, where `width` and `height` are the factor's own
    /// rounding), and make the page `width` by `height` — Photoshop's Image Size,
    /// Canva's Resize: the same design at another size, rather than the
    /// same artwork on a page of another size, which is
    /// [`Command::ResizeCanvas`]. One factor rather than one per axis
    /// because a length carried through a transform — a brush's radius,
    /// a shadow's blur, an edge's softness — goes by the larger scale,
    /// and only a scale that is the same both ways can be undone to
    /// where it started; and because a design stretched one way is not
    /// the same design. The size is said rather than worked out, as a
    /// straighten's is, so the inverse — the reciprocal, with the old
    /// size — lands the page exactly where it was and everything on it
    /// to within rounding. Layers, masks, effects and guides are carried
    /// through; what a layer holds in its own units — a blur's radius, a
    /// stroke's width — is not, since a transform does not reach it.
    ScaleCanvas {
        factor: f32,
        width: u32,
        height: u32,
    },
    /// Reparent/reorder a node. `index` is the position in the destination
    /// group's child list (painter's order: 0 = bottom).
    MoveNode {
        id: NodeId,
        parent: NodeId,
        index: usize,
    },
    /// Several commands applied atomically: all succeed, or the document is
    /// rolled back to its state before the batch. One undo step.
    Batch(Vec<Command>),
}

/// Linear undo/redo stacks of inverse commands.
#[derive(Debug, Default)]
pub struct History {
    undo: Vec<Command>,
    redo: Vec<Command>,
}

impl History {
    pub fn apply(&mut self, doc: &mut Document, cmd: Command) -> Result<(), DocError> {
        let inverse = doc.apply(cmd)?;
        self.undo.push(inverse);
        self.redo.clear();
        Ok(())
    }

    pub fn undo(&mut self, doc: &mut Document) -> Result<bool, DocError> {
        match self.undo.pop() {
            None => Ok(false),
            Some(inv) => {
                let redo = doc.apply(inv)?;
                self.redo.push(redo);
                Ok(true)
            }
        }
    }

    pub fn redo(&mut self, doc: &mut Document) -> Result<bool, DocError> {
        match self.redo.pop() {
            None => Ok(false),
            Some(cmd) => {
                let inv = doc.apply(cmd)?;
                self.undo.push(inv);
                Ok(true)
            }
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A guide, a comp's place and a filter's length a file puts at 3e38
    /// are held in reason on opening, as layers' places are: kept, the
    /// page scaled twice carried them to infinity and the file saved then
    /// would not open.
    #[test]
    fn guides_comps_and_filters_are_held_in_reason() {
        let mut doc = Document::new(64, 48, chitrakar_color::ColorMode::Rgb);
        let root = doc.root();
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(Node::filter("blur", Filter::GaussianBlur { sigma: 3e38 })),
        })
        .unwrap();
        let blur = doc.children_of(root).unwrap()[0];
        doc.guides = vec![Guide::Vertical(3e38), Guide::Horizontal(4.0)];
        let mut far = Transform::translation(3e38, 0.0);
        far.d = 2.0;
        doc.comps = vec![LayerComp {
            name: "far".into(),
            layers: vec![CompLayer {
                id: blur,
                visible: true,
                opacity: 1.0,
                transform: far,
                home: None,
                rank: None,
                mask: None,
                clipped_to: None,
                free: false,
            }],
        }];
        assert_eq!(doc.hold_places_in_reason(), 0, "no layer is held");
        assert_eq!(doc.hold_numbers_in_reason(), 3);
        assert_eq!(
            doc.guides,
            vec![Guide::Vertical(1e9), Guide::Horizontal(4.0)]
        );
        assert_eq!(doc.comps[0].layers[0].transform.e, 1e9);
        assert_eq!(doc.comps[0].layers[0].transform.d, 2.0);
        let NodeKind::Filter(Filter::GaussianBlur { sigma }) = doc.node(blur).unwrap().kind else {
            panic!("a blur")
        };
        assert_eq!(sigma, 1e9);
        // And held, nothing more to hold.
        assert_eq!(doc.hold_numbers_in_reason(), 0);
    }

    /// Strokes laid within one region hold one copy of it: as they are laid,
    /// written, read back, and carried elsewhere. And a file that wrote it on
    /// every stroke reads as it did.
    #[test]
    fn strokes_in_one_region_share_it() {
        use std::sync::Arc;
        let region = |x: f32| {
            Arc::new(Mask {
                kind: MaskKind::Vector {
                    shape: VectorShape::Rect {
                        width: 30.0,
                        height: 20.0,
                        radius: 0.0,
                    },
                    transform: Transform::translation(x, 4.0),
                },
                invert: false,
                feather: 0.0,
            })
        };
        let stroke = |clip: Option<Arc<Mask>>| PaintStroke {
            points: vec![[5.0, 5.0], [9.0, 7.0]],
            radii: vec![3.0],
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
            clip,
        };
        let mut doc = Document::new(64, 48, chitrakar_color::ColorMode::Rgb);
        let root = doc.root();
        let kind = NodeKind::Paint {
            strokes: Vec::new(),
        };
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(Node {
                kind,
                ..Node::group("painted")
            }),
        })
        .unwrap();
        let id = doc.children_of(root).unwrap()[0];
        // Three in one region, one in none, two in another: a copy apiece, as
        // the page sends them.
        for clip in [
            Some(region(1.0)),
            Some(region(1.0)),
            Some(region(1.0)),
            None,
            Some(region(8.0)),
            Some(region(8.0)),
        ] {
            let index = strokes_of(&doc, id).len();
            doc.apply(Command::AddStroke {
                id,
                on_mask: false,
                index,
                stroke: Box::new(stroke(clip)),
            })
            .unwrap();
        }
        fn strokes_of(doc: &Document, id: NodeId) -> &Vec<PaintStroke> {
            let NodeKind::Paint { strokes } = &doc.node(id).unwrap().kind else {
                panic!("paint");
            };
            strokes
        }
        let shared = |s: &[PaintStroke]| {
            let is = |a: usize, b: usize| {
                Arc::ptr_eq(s[a].clip.as_ref().unwrap(), s[b].clip.as_ref().unwrap())
            };
            is(0, 1) && is(1, 2) && s[3].clip.is_none() && is(4, 5) && !is(2, 4)
        };
        assert!(shared(strokes_of(&doc, id)), "as they are laid");
        let kind = doc.node(id).unwrap().kind.clone();
        let written = serde_json::to_string(&kind).unwrap();
        assert_eq!(written.matches("\"Rect\"").count(), 2, "{written}");
        let read: NodeKind = serde_json::from_str(&written).unwrap();
        assert_eq!(read, kind);
        let NodeKind::Paint { strokes } = &read else {
            panic!("paint");
        };
        assert!(shared(strokes), "and read back");
        // As it was written before, with the region on every stroke.
        let mut before: serde_json::Value = serde_json::from_str(&written).unwrap();
        let list = before["Paint"]["strokes"].as_array_mut().unwrap();
        for i in 0..list.len() {
            let stroke = list[i].as_object_mut().unwrap();
            if stroke.remove("clip_as_before").is_some() {
                let clip = list[i - 1]["clip"].clone();
                list[i]["clip"] = clip;
            }
        }
        let old: NodeKind = serde_json::from_value(before).unwrap();
        assert_eq!(old, kind);
        // A mask's strokes are written and shared the same way.
        let mask = Mask {
            kind: MaskKind::Painted {
                strokes: strokes.clone(),
            },
            invert: false,
            feather: 0.0,
        };
        let written = serde_json::to_string(&mask).unwrap();
        assert_eq!(written.matches("\"Rect\"").count(), 2);
        assert_eq!(serde_json::from_str::<Mask>(&written).unwrap(), mask);
        let carried = mask.carried_through(Transform::translation(3.0, 0.0));
        let MaskKind::Painted { strokes } = &carried.kind else {
            panic!("painted");
        };
        assert!(shared(strokes), "and carried elsewhere");
    }

    /// A page straightened and put back has its comps exactly as they were: a
    /// rounding off, the one shown was no longer the one shown.
    #[test]
    fn comps_come_back_exactly_from_a_straighten() {
        let mut doc = Document::new(64, 48, chitrakar_color::ColorMode::Rgb);
        let root = doc.root();
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(Node::group("one")),
        })
        .unwrap();
        let id = doc.children_of(root).unwrap()[0];
        let transform = Transform::translation(17.3, 5.7);
        doc.apply(Command::SetTransform { id, transform }).unwrap();
        doc.comps = vec![LayerComp {
            name: "first".into(),
            layers: vec![CompLayer {
                id,
                visible: true,
                opacity: 1.0,
                transform,
                home: None,
                rank: None,
                mask: None,
                clipped_to: None,
                free: false,
            }],
        }];
        let was = doc.comps.clone();
        let mut degrees = 0.7;
        for _ in 0..20 {
            let back = doc
                .apply(Command::StraightenCanvas {
                    degrees,
                    width: 66,
                    height: 50,
                    keep: Vec::new(),
                })
                .unwrap();
            assert_ne!(doc.comps[0].layers[0].transform, transform);
            doc.apply(back).unwrap();
            assert_eq!(doc.comps, was);
            assert_eq!(doc.node(id).unwrap().transform, transform);
            degrees += 0.37;
        }
    }

    /// A style's border a file puts at 3e38 is held in reason on opening,
    /// and grown by a group it is given in, it stays a number: it went to
    /// infinity and drew nothing.
    #[test]
    fn a_style_border_is_held_in_reason() {
        let mut doc = Document::new(64, 48, chitrakar_color::ColorMode::Rgb);
        let stroke: Stroke = serde_json::from_value(serde_json::json!({
            "color": chitrakar_color::AuthoredColor::Srgb { r: 0.0, g: 0.0, b: 0.0, a: 1.0 },
            "width": 3e38,
            "dash": [3e38, 2.0],
        }))
        .unwrap();
        let look = Look {
            fill: None,
            stroke: Some(stroke),
            gradient: None,
            effects: vec![Effect::Outline {
                width: 3e38,
                color: chitrakar_color::AuthoredColor::Srgb {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 1.0,
                },
                opacity: 1.0,
            }],
            opacity: 1.0,
            blend: BlendMode::Normal,
            text: None,
            page: true,
            type_page: true,
        };
        // An effect carried past what a number says is as far as can be,
        // not nothing: an outline of 3e38 given in a group grown four
        // times went to infinity, and was wiped to no outline at all.
        let mut far = look.effects[0].clone();
        if let Effect::Outline { width, .. } = &mut far {
            *width = f32::INFINITY;
        }
        far.hold_in_range();
        assert!(matches!(far, Effect::Outline { width, .. } if width == Effect::LONGEST));
        let grown = look.clone().bordered_by(4.0).stroke.unwrap();
        assert_eq!((grown.width, grown.dash[0], grown.dash[1]), (1e9, 1e9, 8.0));
        let carried = look
            .carried(
                Transform {
                    a: 4.0,
                    d: 4.0,
                    ..Transform::default()
                },
                Transform::default(),
            )
            .stroke
            .unwrap();
        assert_eq!(carried.width, 1e9);
        doc.styles = vec![KeptStyle {
            name: "far".into(),
            look,
            id: 1,
        }];
        assert_eq!(doc.hold_numbers_in_reason(), 2);
        let held = doc.styles[0].look.stroke.as_ref().unwrap();
        assert_eq!((held.width, held.dash[0], held.dash[1]), (1e9, 1e9, 2.0));
        assert!(matches!(
            doc.styles[0].look.effects[0],
            Effect::Outline { width, .. } if width == Effect::LONGEST
        ));
        assert_eq!(doc.hold_numbers_in_reason(), 0);
        // And a gradient's reach, however it runs.
        let mut node = Node::vector(
            "ramp",
            VectorShape::Rect {
                width: 10.0,
                height: 10.0,
                radius: 0.0,
            },
        );
        if let NodeKind::Vector { gradient, .. } = &mut node.kind {
            *gradient = Some(Gradient::Linear {
                from: [0.0, f32::NAN],
                to: [1e20, 0.5],
                stops: Vec::new(),
                spread: Default::default(),
            });
        }
        let root = doc.root();
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(node),
        })
        .unwrap();
        assert_eq!(doc.hold_numbers_in_reason(), 1);
        let ramp = doc.children_of(root).unwrap()[0];
        let NodeKind::Vector {
            gradient: Some(Gradient::Linear { from, to, .. }),
            ..
        } = &doc.node(ramp).unwrap().kind
        else {
            panic!("a ramp")
        };
        assert_eq!((*from, *to), ([0.0, 0.0], [1e9, 0.5]));
    }

    /// Two copies of each other held by nothing are a cycle as much as
    /// two on the page: let in, Export › PSD went round them until the
    /// engine stopped.
    #[test]
    fn copies_of_each_other_off_the_page_are_refused() {
        let mut doc = Document::new(64, 48, chitrakar_color::ColorMode::Rgb);
        let root = doc.root();
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(Node::vector(
                "box",
                VectorShape::Rect {
                    width: 20.0,
                    height: 20.0,
                    radius: 0.0,
                },
            )),
        })
        .unwrap();
        let mut json: serde_json::Value = serde_json::to_value(&doc).unwrap();
        let copy = |name: &str, of: u64| {
            let mut n = serde_json::to_value(Node::instance(name, NodeId(of))).unwrap();
            n["name"] = name.into();
            n
        };
        json["nodes"]["50"] = copy("a", 51);
        json["nodes"]["51"] = copy("b", 50);
        json["next_id"] = 52.into();
        let opened: Document = serde_json::from_value(json).unwrap();
        assert!(matches!(
            opened.check_structure(),
            Err(DocError::InstanceCycle)
        ));
    }

    /// A look carried out of a stretched or slanted group and back is
    /// the look it was: the border went by the larger side's scale both
    /// ways, which is not one there and back, and grew four times each
    /// time a style was kept and given again in a group four by one.
    #[test]
    fn a_look_carried_out_and_back_is_the_same() {
        let look = Look {
            fill: None,
            stroke: Some(Stroke {
                color: chitrakar_color::AuthoredColor::Srgb {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 1.0,
                },
                width: 1.0,
                widths: Vec::new(),
                dash: vec![4.0, 2.0],
                dash_offset: 0.0,
                cap: Default::default(),
                join: Default::default(),
                align: None,
                start_marker: Marker::None,
                end_marker: Marker::None,
                miter: None,
                gradient: None,
            }),
            gradient: None,
            effects: vec![Effect::DropShadow {
                dx: 2.0,
                dy: 3.0,
                blur: 1.0,
                color: chitrakar_color::AuthoredColor::Srgb {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 1.0,
                },
                opacity: 0.5,
                spread: 0.0,
            }],
            opacity: 1.0,
            blend: BlendMode::Normal,
            text: None,
            page: true,
            type_page: true,
        };
        for space in [
            Transform {
                a: 4.0,
                b: 0.0,
                c: 0.0,
                d: 1.0,
                e: 10.0,
                f: 0.0,
            },
            Transform {
                a: 1.0,
                b: 0.0,
                c: 0.7,
                d: 1.0,
                e: 0.0,
                f: 0.0,
            },
        ] {
            let there = look.carried(space, Transform::default());
            let back = there.carried(Transform::default(), space);
            let (w0, w1) = (look.stroke.as_ref().unwrap(), back.stroke.as_ref().unwrap());
            assert!(
                (w0.width - w1.width).abs() < 1e-4,
                "{} back as {}",
                w0.width,
                w1.width
            );
            assert!(w0
                .dash
                .iter()
                .zip(&w1.dash)
                .all(|(a, b)| (a - b).abs() < 1e-4));
        }
    }

    /// A look given to a block takes its superscripts with its size: a
    /// look twice as big made them a third of the text.
    #[test]
    fn a_looks_size_takes_raised_runs_with_it() {
        let black = chitrakar_color::AuthoredColor::Srgb {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        };
        let mut spec = TextSpec::new("E=mc2", 48.0, black.clone());
        let run = |size: f32, baseline: Option<f32>| StyleRun {
            start: 4,
            end: 5,
            fill: None,
            bold: None,
            italic: None,
            underline: None,
            strike: None,
            font: None,
            size: Some(size),
            baseline,
            list: None,
            letter_spacing: None,
            align: None,
        };
        spec.runs = vec![run(28.8, Some(0.33))];
        let big = TextLook::of(&TextSpec::new("Heading", 96.0, black.clone()));
        big.give(&mut spec);
        assert_eq!(spec.size, 96.0);
        assert_eq!(
            spec.runs[0].size,
            Some(57.6),
            "the superscript goes with it"
        );
        // A run sized on its own, on the baseline, stays as it was.
        let mut plain = TextSpec::new("Big word", 48.0, black);
        plain.runs = vec![run(30.0, None)];
        big.give(&mut plain);
        assert_eq!(plain.runs[0].size, Some(30.0));
    }

    fn rect(name: &str) -> Box<Node> {
        Box::new(Node::vector(
            name,
            VectorShape::Rect {
                width: 10.0,
                height: 10.0,
                radius: 0.0,
            },
        ))
    }

    /// A hue/saturation written before colorize was a field opens with it
    /// off, which is what it meant then.
    #[test]
    fn a_hue_saturation_from_before_colorize_opens_without_it() {
        let old: Adjustment = serde_json::from_str(
            r#"{"HueSaturation":{"hue_degrees":10.0,"saturation":0.2,"lightness":0.0}}"#,
        )
        .unwrap();
        assert!(matches!(
            old,
            Adjustment::HueSaturation {
                colorize: false,
                ..
            }
        ));
    }

    /// The list of every command really is a list of every command.
    ///
    /// Five audits are built on `fixture::every_command` — that each
    /// undoes exactly, that each dirties what it changes, that each
    /// survives a file, a gesture, and the JSON boundary the UI talks
    /// over — and every one of them is only as wide as that list. The
    /// file has said since it was written that adding a `Command`
    /// without adding it there is what makes those tests fail, and that
    /// was not true of anything: `RestoreSubtree`, the command a delete
    /// undoes to, was missing for as long as it had existed, so nothing
    /// had ever asked any of those five questions about putting a
    /// deleted layer back.
    ///
    /// Now the compiler asks first. `fixture::variant_name` matches on
    /// every variant with no arm for anything else, so a new one stops
    /// this file compiling; and this test says the named list and the
    /// list of things to do agree, so naming it is not the end of it
    /// either.
    #[test]
    fn the_list_holds_every_command_there_is() {
        let f = fixture::everything();
        let mut seen: Vec<&str> = Vec::new();
        // A batch is a command in its own right and also a way of
        // reaching the ones inside it, which is how `RestoreSubtree`
        // arrives — it only means anything on a document its subtree has
        // been taken out of, so it travels with the removal.
        fn note<'a>(cmd: &'a Command, seen: &mut Vec<&'a str>) {
            seen.push(fixture::variant_name(cmd));
            if let Command::Batch(inner) = cmd {
                for one in inner {
                    note(one, seen);
                }
            }
        }
        let each = fixture::every_command(&f);
        for cmd in &each {
            note(cmd, &mut seen);
        }
        let missing: Vec<&&str> = fixture::EVERY_VARIANT
            .iter()
            .filter(|name| !seen.contains(*name))
            .collect();
        assert!(
            missing.is_empty(),
            "no command in the list does these: {missing:?}"
        );
        // And nothing is named that does not exist, which is what a
        // variant renamed rather than added would leave behind.
        for name in &seen {
            assert!(
                fixture::EVERY_VARIANT.contains(name),
                "{name} is in the list but not in EVERY_VARIANT"
            );
        }
    }

    /// Every command's inverse puts the document back exactly as it was.
    ///
    /// That is the invariant the whole editor rests on — undo is the
    /// inverse stack, nothing else — and it was only ever tested one
    /// command at a time, which is how a new one gets added with an
    /// inverse nobody checks. Here it is asked of every kind at once,
    /// against a document with something of everything in it, and the
    /// comparison is the serialized document, so a field that quietly
    /// fails to come back is caught rather than a field somebody
    /// remembered to look at.
    /// The parent map is derived from the child lists and kept in step
    /// by hand at every place a child list changes; this asks, after
    /// every command there is and after its inverse, that the two still
    /// say the same thing — and that a document read back from a file,
    /// which carries no map, answers the same as the one that wrote it.
    #[test]
    fn parents_match_the_child_lists_after_every_command() {
        let f = fixture::everything();
        let each = fixture::every_command(&f);
        let doc = f.doc;
        let check = |doc: &Document, what: &str| {
            let truth = doc.parents_from_children();
            for (id, parent) in &truth {
                assert_eq!(
                    doc.parent_of(*id),
                    Some(*parent),
                    "{what}: {id:?} is in {parent:?}'s list and the map says {:?}",
                    doc.parent_of(*id)
                );
            }
            assert_eq!(
                doc.parent_of(doc.root),
                None,
                "{what}: the root has no parent"
            );
            for id in doc.nodes.keys() {
                if *id != doc.root {
                    assert!(
                        truth.contains_key(id),
                        "{what}: {id:?} is in no child list at all"
                    );
                }
            }
            // Once built, the map is exactly the child lists — no entry
            // for a layer that has gone. A stale entry is invisible to
            // the checks above, and it is not harmless: it puts the
            // count off, which reads as "never built", which rebuilds
            // the map on every question — the whole-document walk this
            // map exists to end, back again and silent about it.
            if !doc.parents.is_empty() {
                assert_eq!(
                    doc.parents, truth,
                    "{what}: the map is exactly the child lists"
                );
            }
        };
        check(&doc, "the fixture as it stands");
        let mut checked = 0;
        for cmd in each {
            let mut copy = doc.clone();
            let label = format!("{cmd:?}");
            let short: String = label.chars().take(60).collect();
            let inverse = match copy.apply(cmd) {
                Ok(inv) => inv,
                Err(_) => continue,
            };
            check(&copy, &format!("after {short}"));
            copy.apply(inverse).unwrap();
            check(&copy, &format!("after undoing {short}"));
            checked += 1;
        }
        assert!(checked > 40, "the list was walked ({checked})");

        // Read back from a file, the map is empty and is built on the
        // first question; and a change made before any question keeps
        // it right too, since the change builds it first.
        let text = serde_json::to_string(&doc).unwrap();
        let read: Document = serde_json::from_str(&text).unwrap();
        assert!(read.parents.is_empty(), "a file carries no parent map");
        check(&read, "read from a file");
        let mut changed: Document = serde_json::from_str(&text).unwrap();
        let root = changed.root();
        changed
            .apply(Command::AddNode {
                parent: root,
                index: 0,
                node: Box::new(Node::vector(
                    "new",
                    VectorShape::Rect {
                        width: 4.0,
                        height: 4.0,
                        radius: 0.0,
                    },
                )),
            })
            .unwrap();
        check(&changed, "read from a file and changed before being asked");
    }

    #[test]
    fn every_command_undoes_to_exactly_where_it_started() {
        let f = fixture::everything();
        let each = fixture::every_command(&f);
        let doc = f.doc;

        // An id is never handed out twice — a stale reference must never
        // find a different node — so a document that has had something
        // added and taken away again is not byte for byte where it
        // started: the next id it will use has moved on. Everything else
        // has to be, and the id may only ever go forwards.
        let state = |doc: &Document| {
            let next = serde_json::to_value(doc).expect("a document serializes")["next_id"]
                .as_u64()
                .expect("a document says its next id");
            (fixture::state(doc), next)
        };
        let (before, first_id) = state(&doc);
        for cmd in each {
            let mut copy = doc.clone();
            let label = format!("{cmd:?}");
            let exact = fixture::exact(&cmd);
            let inverse = copy
                .apply(cmd)
                .unwrap_or_else(|e| panic!("{label} could not be applied: {e:?}"));
            assert!(
                state(&copy).0 != before,
                "{label} changed nothing, so its inverse proves nothing"
            );
            copy.apply(inverse)
                .unwrap_or_else(|e| panic!("{label}'s inverse would not apply: {e:?}"));
            let (after, next_id) = state(&copy);
            // A page turned by anything but a quarter cannot be turned
            // back bit for bit — a sine and its cosine do not multiply
            // out to exactly one — and an axis-aligned guide cannot
            // record a tilt at all, so it comes back on its own axis
            // where it crosses the middle of the page rather than
            // exactly where it was. Everything else is exact, and this
            // is the one command allowed either.
            if let Err(what) = fixture::came_back(&after, &before, exact) {
                panic!("{label} did not undo to where it started: {what}");
            }
            assert!(
                next_id >= first_id,
                "{label} handed an id back to be used twice"
            );
        }
    }

    /// A whole *run* of commands undoes to exactly where it started, and
    /// redoes to exactly where it ended.
    ///
    /// The audit above asks each command on its own, against a document
    /// nothing has happened to yet. Undo is not that: it is a stack, and
    /// what it has to survive is a command applied to a document five
    /// other commands have already changed — a layer moved after the
    /// group it was in was taken away and put back, a transform set on a
    /// shape that has since been reordered, an inverse computed before
    /// the thing it names was touched again. None of that is reachable
    /// one command at a time, and all of it is what a person does.
    ///
    /// So: every command there is, shuffled into a run, applied through
    /// the real `History` (what will not apply is skipped — a command
    /// naming a layer an earlier one removed is not a failure, it is
    /// what the editor already refuses), then undone to the bottom and
    /// compared, then redone to the top and compared again. The orders
    /// are drawn from a seed rather than written out, because the point
    /// is the ones nobody thought to write.
    ///
    /// It is stronger than the audit above and the difference is not
    /// theoretical. Move a layer down within its own parent and the
    /// inverse index is read while the layer is still in the list, so
    /// putting it back only lands if the undo takes it out first. Add
    /// one to that index — the plausible mistake — and the audit above
    /// still passes, because the group it moves within holds two
    /// children and an index one too high clamps to the end, which is
    /// where it belonged. Under a run, other commands have put more
    /// children in that group, nothing clamps, and both this audit and
    /// the walk below fail.
    #[test]
    fn a_run_of_commands_undoes_to_exactly_where_it_started() {
        let f = fixture::everything();
        // Everything but the one command that cannot come back bit for
        // bit — a turn by anything but a quarter is a sine and a cosine
        // that do not multiply out to one. Its inexactness is already
        // what the audit above allows for; a run of them would compound
        // it, and then this audit would be about a tolerance rather than
        // about the stack.
        let pool: Vec<Command> = fixture::every_command(&f)
            .into_iter()
            .filter(fixture::exact)
            .collect();
        assert!(pool.len() > 30, "only {} commands to shuffle", pool.len());
        let start = f.doc;
        let before = fixture::state(&start);

        let mut seed = 0x5eed_1234_9abc_def0u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut deepest = 0usize;
        for run in 0..80u32 {
            let mut order: Vec<usize> = (0..pool.len()).collect();
            for i in (1..order.len()).rev() {
                order.swap(i, (next() % (i as u64 + 1)) as usize);
            }
            let mut doc = start.clone();
            let mut history = History::default();
            let mut applied: Vec<String> = Vec::new();
            for &i in &order {
                if history.apply(&mut doc, pool[i].clone()).is_ok() {
                    applied.push(format!("{:?}", pool[i]));
                }
            }
            let ended = fixture::state(&doc);
            assert!(
                applied.len() > 10,
                "run {run}: only {} of {} commands applied",
                applied.len(),
                pool.len()
            );
            assert!(ended != before, "run {run} changed nothing");
            deepest = deepest.max(applied.len());

            while history.undo(&mut doc).expect("an inverse applies") {}
            if fixture::state(&doc) != before {
                panic!(
                    "run {run} did not undo to where it started\n{}\nafter: {}",
                    applied.join("\n"),
                    fixture::differing(&fixture::state(&doc), &before)
                );
            }
            while history.redo(&mut doc).expect("a command reapplies") {}
            if fixture::state(&doc) != ended {
                panic!(
                    "run {run} did not redo to where it ended\n{}\nafter: {}",
                    applied.join("\n"),
                    fixture::differing(&fixture::state(&doc), &ended)
                );
            }
        }
        assert!(
            deepest > 30,
            "the deepest run was only {deepest} commands, which stacks nothing"
        );
    }

    /// Undo and redo *interleaved*, which is the shape a person makes.
    ///
    /// The run above goes all the way up and all the way back down. The
    /// stack's harder shape is the one where somebody undoes three
    /// things, does a fourth, and finds the redo stack gone — a branch
    /// thrown away — and then undoes to the bottom. What must hold
    /// through all of it is that the bottom is where the document
    /// started, whatever route was taken to get back to it, and that
    /// stepping one command back and forward again is the document
    /// unchanged.
    ///
    /// The walk is drawn from a seed: apply, undo or redo at every step,
    /// with the command drawn from the same list of every command there
    /// is. A walk that has undone to the bottom and then applies again
    /// is exactly the branch-discarding case.
    #[test]
    fn undo_and_redo_interleaved_come_back_to_where_it_started() {
        let f = fixture::everything();
        let pool: Vec<Command> = fixture::every_command(&f)
            .into_iter()
            .filter(fixture::exact)
            .collect();
        let start = f.doc;
        let before = fixture::state(&start);

        let mut seed = 0xf00d_c0de_1234_5678u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let (mut branches, mut steps_back) = (0u32, 0u32);
        for walk in 0..60u32 {
            let mut doc = start.clone();
            let mut history = History::default();
            let mut route: Vec<String> = Vec::new();
            let mut on_a_branch = false;
            for _ in 0..70 {
                match next() % 100 {
                    0..=59 => {
                        let cmd = pool[(next() % pool.len() as u64) as usize].clone();
                        let label = format!("{cmd:?}");
                        if history.apply(&mut doc, cmd).is_ok() {
                            if on_a_branch {
                                branches += 1;
                                on_a_branch = false;
                            }
                            route.push(label);
                            // One step back and forward again is the
                            // document unchanged: the narrowest claim
                            // the stack makes, checked where it is
                            // cheapest to check.
                            if next() % 4 == 0 {
                                let here = fixture::state(&doc);
                                assert!(history.undo(&mut doc).expect("an inverse applies"));
                                assert!(history.redo(&mut doc).expect("a command reapplies"));
                                if fixture::state(&doc) != here {
                                    panic!(
                                        "walk {walk}: one step back and forward moved the \
                                         document\n{}",
                                        fixture::differing(&fixture::state(&doc), &here)
                                    );
                                }
                            }
                        }
                    }
                    60..=84 => {
                        if history.undo(&mut doc).expect("an inverse applies") {
                            route.push("undo".into());
                            steps_back += 1;
                            on_a_branch = true;
                        }
                    }
                    _ => {
                        if history.redo(&mut doc).expect("a command reapplies") {
                            route.push("redo".into());
                        }
                    }
                }
            }
            // The redo stack is whatever is left of a branch; undoing to
            // the bottom must not need it.
            while history.undo(&mut doc).expect("an inverse applies") {}
            assert!(!history.can_undo(), "walk {walk}: the stack has a floor");
            if fixture::state(&doc) != before {
                panic!(
                    "walk {walk} did not come back to where it started\n{}\nafter: {}",
                    route.join("\n"),
                    fixture::differing(&fixture::state(&doc), &before)
                );
            }
        }
        // The two things this audit exists for, and neither is reached on
        // purpose: a redo stack thrown away by doing something else, and
        // a walk that went back at all.
        assert!(
            branches > 20 && steps_back > 200,
            "{branches} branches thrown away and {steps_back} steps back is not a walk"
        );
    }

    /// A guide is a line, and a page that moves carries it along as one.
    /// A quarter turn stands it on its end, a mirror reflects it, and a
    /// straighten leaves it on the axis it was on — which is what asking
    /// the mapped *direction* answers, where asking whether the two ends
    /// of it still share an x turned every vertical guide horizontal the
    /// moment the page was turned by anything but a right angle.
    #[test]
    fn a_guide_keeps_the_axis_the_page_leaves_it_on() {
        let upright = |doc: &Document| match doc.guides() {
            [Guide::Vertical(v)] => *v,
            other => panic!("expected one upright guide, got {other:?}"),
        };

        // A straighten of a few degrees: still upright, still about where
        // it was.
        let mut doc = Document::new(80, 60, ColorMode::Rgb);
        doc.apply(Command::SetGuides {
            guides: vec![Guide::Vertical(12.0)],
        })
        .unwrap();
        let (w, h) = straightened_size(80, 60, 7.5);
        doc.apply(Command::StraightenCanvas {
            degrees: 7.5,
            width: w,
            height: h,
            keep: Vec::new(),
        })
        .unwrap();
        // Still upright, and still the same way over from the middle of
        // the page — which is what a turn about the middle leaves it,
        // give or take the tilt it cannot record: a line 28 across from
        // the centre, tilted by seven and a half degrees, crosses the
        // middle row 28/cos of that away.
        let after = upright(&doc);
        let across = (doc.meta.width as f32 / 2.0 - after).abs();
        let want = 28.0 / 7.5f32.to_radians().cos();
        assert!(
            (across - want).abs() < 0.5,
            "a straightened page keeps its guide where it was: {across} across, wanted {want}"
        );

        // A quarter turn lays it down, at the page's new coordinates.
        let mut turned = Document::new(80, 60, ColorMode::Rgb);
        turned
            .apply(Command::SetGuides {
                guides: vec![Guide::Vertical(12.0)],
            })
            .unwrap();
        turned.apply(Command::TurnCanvas { quarters: 1 }).unwrap();
        match turned.guides() {
            [Guide::Horizontal(v)] => assert_eq!(*v, 12.0, "and lands where the turn put it"),
            other => panic!("a quarter turn lays a guide down: {other:?}"),
        }

        // And a mirror leaves it upright, on the other side of the page.
        let mut flipped = Document::new(80, 60, ColorMode::Rgb);
        flipped
            .apply(Command::SetGuides {
                guides: vec![Guide::Vertical(12.0)],
            })
            .unwrap();
        flipped
            .apply(Command::MirrorCanvas { across_x: true })
            .unwrap();
        assert_eq!(upright(&flipped), 68.0);
    }

    /// A copy that could reach itself would have nothing to draw, so the
    /// document refuses to make one and stays exactly as it was.
    #[test]
    fn a_copy_cannot_be_made_to_hold_itself() {
        let mut doc = Document::new(80, 60, ColorMode::Rgb);
        let root = doc.root();
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(Node::group("g")),
        })
        .unwrap();
        let group = doc.children_of(root).unwrap()[0];
        doc.apply(Command::AddNode {
            parent: group,
            index: 0,
            node: rect("r1"),
        })
        .unwrap();
        // A copy of the group, on the page: fine.
        doc.apply(Command::AddNode {
            parent: root,
            index: 1,
            node: Box::new(Node::instance("copy", group)),
        })
        .unwrap();
        let copy = doc.children_of(root).unwrap()[1];
        let before = doc.node_count();

        // The same copy moved inside what it copies: refused, and
        // nothing about the document changed.
        assert_eq!(
            doc.apply(Command::MoveNode {
                id: copy,
                parent: group,
                index: 1,
            })
            .err(),
            Some(DocError::InstanceCycle)
        );
        assert_eq!(doc.parent_of(copy), Some(root));
        assert_eq!(doc.children_of(group).unwrap().len(), 1);
        assert_eq!(doc.node_count(), before);

        // A copy of itself is refused the same way.
        assert_eq!(
            doc.apply(Command::AddNode {
                parent: group,
                index: 1,
                node: Box::new(Node::instance("self", group)),
            })
            .err(),
            Some(DocError::InstanceCycle)
        );
        assert_eq!(doc.node_count(), before);
    }

    /// A file of a hundred thousand copies, each of the one before and
    /// all flat on the page, is refused in words as it is checked, not
    /// by the engine running out of stack.
    #[test]
    fn a_long_chain_of_copies_is_refused_not_overflowed() {
        let mut doc = Document::new(100, 100, ColorMode::Rgb);
        let root = doc.root();
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: rect("r"),
        })
        .unwrap();
        let mut last = doc.children_of(root).unwrap()[0];
        for k in 0..100_000u64 {
            let id = NodeId(doc.next_id);
            doc.next_id += 1;
            doc.nodes.insert(id, Node::instance(&format!("c{k}"), last));
            doc.children.get_mut(&root).unwrap().push(id);
            last = id;
        }
        let said = std::thread::Builder::new()
            .stack_size(256 << 10)
            .spawn(move || doc.check_structure())
            .unwrap()
            .join()
            .expect("checked within a small stack");
        assert!(matches!(said, Err(DocError::TooDeep { .. })), "{said:?}");
    }

    /// Layers may nest to `MAX_DEPTH` and not one further, and the one
    /// that would go further changes nothing.
    ///
    /// This had no test at all, which mattered the day the check stopped
    /// walking the whole document after every command: a layer arriving
    /// adds exactly one level under the group it joins, so while the
    /// document is known to be shallower than the limit the walk is work
    /// nobody needs — and a bound that drifted upward would quietly stop
    /// refusing anything. So the limit is reached here a group at a
    /// time, which is the path that bound is on.
    #[test]
    fn layers_nest_to_the_limit_and_no_further() {
        let mut doc = Document::new(40, 30, ColorMode::Rgb);
        let mut at = doc.root();
        // The root sits at nothing, so a chain of `MAX_DEPTH` groups
        // under it takes the document to exactly the limit and the next
        // one is the one too many.
        for i in 1..=MAX_DEPTH {
            doc.apply(Command::AddNode {
                parent: at,
                index: 0,
                node: Box::new(Node::group(&format!("g{i}"))),
            })
            .unwrap_or_else(|e| panic!("group {i} of {MAX_DEPTH} was refused: {e:?}"));
            at = doc.children_of(at).unwrap()[0];
        }
        let full = doc.node_count();
        assert_eq!(
            doc.apply(Command::AddNode {
                parent: at,
                index: 0,
                node: Box::new(Node::group("one too many")),
            })
            .err(),
            Some(DocError::TooDeep { limit: MAX_DEPTH })
        );
        assert_eq!(doc.node_count(), full, "and nothing of it stayed");
        // A leaf at the bottom is still a layer arriving, and it is the
        // same answer: what the limit counts is levels, not groups.
        assert_eq!(
            doc.apply(Command::AddNode {
                parent: at,
                index: 0,
                node: rect("leaf"),
            })
            .err(),
            Some(DocError::TooDeep { limit: MAX_DEPTH })
        );
        assert_eq!(doc.node_count(), full);
        // And a document that has room takes the layer, which is what
        // says the refusals above are about the limit and not about
        // groups having stopped accepting children.
        let shallow = doc.children_of(doc.root()).unwrap()[0];
        assert!(doc
            .apply(Command::AddNode {
                parent: shallow,
                index: 0,
                node: rect("beside"),
            })
            .is_ok());
    }

    /// A copy told to copy one of its own ancestors is refused, the same
    /// as one moved inside what it copies.
    ///
    /// `SetKind` is the third way an edge between copies can be made and
    /// the only one that makes it without moving anything, so it is the
    /// one a cycle check that watches where layers *arrive* could miss.
    #[test]
    fn a_copy_retargeted_onto_its_own_ancestor_is_refused() {
        let mut doc = Document::new(80, 60, ColorMode::Rgb);
        let root = doc.root();
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(Node::group("outer")),
        })
        .unwrap();
        let outer = doc.children_of(root).unwrap()[0];
        doc.apply(Command::AddNode {
            parent: outer,
            index: 0,
            node: rect("r"),
        })
        .unwrap();
        // A copy of the rectangle, living inside the group.
        let inner = doc.children_of(outer).unwrap()[0];
        doc.apply(Command::AddNode {
            parent: outer,
            index: 1,
            node: Box::new(Node::instance("copy", inner)),
        })
        .unwrap();
        let copy = doc.children_of(outer).unwrap()[1];
        let before = doc.node_count();
        assert_eq!(
            doc.apply(Command::SetKind {
                id: copy,
                kind: Box::new(NodeKind::Instance {
                    of: outer,
                    replaces: Vec::new(),
                }),
            })
            .err(),
            Some(DocError::InstanceCycle)
        );
        assert_eq!(doc.node_count(), before);
        // It still copies what it copied, so the refusal put the layer
        // back rather than leaving it half changed.
        assert!(
            matches!(&doc.node(copy).unwrap().kind, NodeKind::Instance { of, .. } if *of == inner)
        );
    }

    /// Confining a layer to the one below it is a plain switch with a
    /// plain inverse, and a document written before it existed loads as
    /// what it was: nothing confined.
    #[test]
    fn clipping_a_layer_undoes_to_where_it_started() {
        let mut doc = Document::new(80, 60, ColorMode::Rgb);
        let mut history = History::default();
        let root = doc.root();
        history
            .apply(
                &mut doc,
                Command::AddNode {
                    parent: root,
                    index: 0,
                    node: rect("r1"),
                },
            )
            .unwrap();
        let id = doc.children_of(root).unwrap()[0];
        assert!(!doc.node(id).unwrap().clipped);
        history
            .apply(&mut doc, Command::SetClipped { id, clipped: true })
            .unwrap();
        assert!(doc.node(id).unwrap().clipped);
        assert!(history.undo(&mut doc).unwrap());
        assert!(!doc.node(id).unwrap().clipped);

        // A node written without the field reads as unconfined.
        let json = serde_json::to_value(doc.node(id).unwrap()).unwrap();
        let mut object = json.as_object().unwrap().clone();
        assert!(object.remove("clipped").is_some(), "it is written out");
        let old: Node = serde_json::from_value(object.into()).unwrap();
        assert!(!old.clipped);
    }

    #[test]
    fn add_then_undo_then_redo() {
        let mut doc = Document::new(800, 600, ColorMode::Rgb);
        let mut history = History::default();
        let root = doc.root();

        history
            .apply(
                &mut doc,
                Command::AddNode {
                    parent: root,
                    index: 0,
                    node: rect("r1"),
                },
            )
            .unwrap();
        assert_eq!(doc.children_of(root).unwrap().len(), 1);

        assert!(history.undo(&mut doc).unwrap());
        assert_eq!(doc.children_of(root).unwrap().len(), 0);
        assert_eq!(doc.node_count(), 1); // just root

        assert!(history.redo(&mut doc).unwrap());
        assert_eq!(doc.children_of(root).unwrap().len(), 1);
        assert_eq!(
            doc.node(doc.children_of(root).unwrap()[0]).unwrap().name,
            "r1"
        );
    }

    #[test]
    fn a_subtree_put_back_is_held_to_being_one() {
        let mut doc = Document::new(100, 100, ColorMode::Rgb);
        let root = doc.root();
        let group = doc.peek_next_id();
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(Node::group("g")),
        })
        .unwrap();
        let child = doc.peek_next_id();
        doc.apply(Command::AddNode {
            parent: group,
            index: 0,
            node: rect("child"),
        })
        .unwrap();
        let Ok(Command::RestoreSubtree { subtree, .. }) =
            doc.apply(Command::RemoveNode { id: group })
        else {
            panic!("a removal is put back as a subtree")
        };
        let put = |doc: &mut Document, index: usize, subtree: Subtree| {
            doc.apply(Command::RestoreSubtree {
                parent: root,
                index,
                subtree,
            })
        };
        // Past the end of its group: refused, where it stopped the engine.
        assert!(matches!(
            put(&mut doc, 5, subtree.clone()),
            Err(DocError::IndexOutOfBounds { .. })
        ));
        // A layer held by nobody, a shape holding layers, a layer listed
        // twice. (A copy of a layer not there is not refused: undo puts a
        // copy back before its original in the same step, and a copy of
        // something gone draws nothing.)
        let mut orphan = subtree.clone();
        orphan.nodes.push((NodeId(40), *rect("lost")));
        assert!(matches!(
            put(&mut doc, 0, orphan),
            Err(DocError::NotATree(NodeId(40)))
        ));
        let mut holding = subtree.clone();
        holding.nodes.push((NodeId(41), *rect("inner")));
        holding.children.push((child, vec![NodeId(41)]));
        assert!(matches!(
            put(&mut doc, 0, holding),
            Err(DocError::NotATree(_))
        ));
        let mut twice = subtree.clone();
        twice.nodes.push(twice.nodes[1].clone());
        assert!(matches!(
            put(&mut doc, 0, twice),
            Err(DocError::NotATree(_))
        ));
        assert_eq!(doc.node_count(), 1, "nothing refused was kept");
        // Numbered above the count: kept, and the count moves past it, so
        // the next layer added does not write over it.
        let shift = |n: NodeId| NodeId(n.0 + 100);
        let high = Subtree {
            root_id: shift(subtree.root_id),
            nodes: subtree
                .nodes
                .iter()
                .map(|(n, node)| (shift(*n), node.clone()))
                .collect(),
            children: subtree
                .children
                .iter()
                .map(|(n, kids)| (shift(*n), kids.iter().map(|k| shift(*k)).collect()))
                .collect(),
        };
        put(&mut doc, 0, high).unwrap();
        let next = doc.peek_next_id();
        assert!(next.0 > shift(child).0, "{next:?}");
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: rect("after"),
        })
        .unwrap();
        assert_eq!(doc.node_count(), 4);
        assert!(doc.check_structure().is_ok());
    }

    /// A child list keyed by a layer the page does not reach — one that
    /// lists itself and the page's root, or one that lists a layer of the
    /// page a second time — is forgotten on the way in, so no layer is
    /// given a second parent or a loop of them.
    /// A layer given more effects than one can wear keeps the first of
    /// them, and says how many it let go of.
    #[test]
    fn effects_past_the_most_are_let_go() {
        let mut doc = Document::new(100, 100, ColorMode::Rgb);
        let root = doc.root();
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: rect("many"),
        })
        .unwrap();
        let id = doc.children_of(root).unwrap()[0];
        let one = Effect::DropShadow {
            dx: 2.0,
            dy: 2.0,
            blur: 1.0,
            color: chitrakar_color::AuthoredColor::Srgb {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 1.0,
            },
            opacity: 0.5,
            spread: 0.0,
        };
        doc.nodes.get_mut(&id).unwrap().effects = vec![one.clone(); Effect::MOST_ON_A_LAYER + 7];
        assert_eq!(doc.hold_effect_counts(), 7);
        assert_eq!(doc.node(id).unwrap().effects.len(), Effect::MOST_ON_A_LAYER);
        assert_eq!(doc.hold_effect_counts(), 0);
        // And no more are given by a step, nor kept in a style.
        assert!(doc
            .apply(Command::SetEffects {
                id,
                effects: vec![one.clone(); Effect::MOST_ON_A_LAYER + 1],
            })
            .is_err());
        assert!(doc
            .apply(Command::SetEffects {
                id,
                effects: vec![one; Effect::MOST_ON_A_LAYER],
            })
            .is_ok());
    }

    #[test]
    fn lists_off_the_tree_are_forgotten() {
        let mut doc = Document::new(100, 100, ColorMode::Rgb);
        let root = doc.root();
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: rect("kept"),
        })
        .unwrap();
        let kept = doc.children_of(root).unwrap()[0];
        let json = serde_json::to_string(&doc).unwrap();
        let mut read: Document = serde_json::from_str(&json).unwrap();
        read.children.insert(NodeId(900), vec![NodeId(900), root]);
        read.children.insert(NodeId(901), vec![kept]);
        read.drop_lists_off_the_tree();
        assert_eq!(read.parent_of(root), None, "the page has no parent");
        assert_eq!(read.parent_of(kept), Some(root), "nor a layer a second one");
        assert_eq!(read.parent_of(NodeId(900)), None);
        assert!(read.check_structure().is_ok());
        // A list keyed by a layer that holds nothing — even an empty one —
        // is forgotten too, and the layer can then be removed and put back.
        for list in [vec![], vec![NodeId(900)]] {
            let mut read: Document = serde_json::from_str(&json).unwrap();
            read.children.insert(kept, list);
            read.drop_lists_off_the_tree();
            assert!(!read.children.contains_key(&kept));
            let mut history = History::default();
            history
                .apply(&mut read, Command::RemoveNode { id: kept })
                .unwrap();
            history.undo(&mut read).unwrap();
            assert_eq!(read.parent_of(kept), Some(root), "put back");
        }
    }

    #[test]
    fn removing_group_restores_whole_subtree_on_undo() {
        let mut doc = Document::new(100, 100, ColorMode::Cmyk);
        let mut history = History::default();
        let root = doc.root();

        history
            .apply(
                &mut doc,
                Command::AddNode {
                    parent: root,
                    index: 0,
                    node: Box::new(Node::group("g")),
                },
            )
            .unwrap();
        let group = doc.children_of(root).unwrap()[0];
        history
            .apply(
                &mut doc,
                Command::AddNode {
                    parent: group,
                    index: 0,
                    node: rect("child"),
                },
            )
            .unwrap();
        assert_eq!(doc.node_count(), 3);

        history
            .apply(&mut doc, Command::RemoveNode { id: group })
            .unwrap();
        assert_eq!(doc.node_count(), 1);

        history.undo(&mut doc).unwrap();
        assert_eq!(doc.node_count(), 3);
        let restored_group = doc.children_of(root).unwrap()[0];
        assert_eq!(restored_group, group);
        assert_eq!(doc.children_of(group).unwrap().len(), 1);
    }

    #[test]
    fn set_opacity_is_invertible_and_new_edit_clears_redo() {
        let mut doc = Document::new(100, 100, ColorMode::Rgb);
        let mut history = History::default();
        let root = doc.root();
        history
            .apply(
                &mut doc,
                Command::AddNode {
                    parent: root,
                    index: 0,
                    node: rect("r"),
                },
            )
            .unwrap();
        let id = doc.children_of(root).unwrap()[0];

        history
            .apply(&mut doc, Command::SetOpacity { id, opacity: 0.5 })
            .unwrap();
        assert_eq!(doc.node(id).unwrap().opacity, 0.5);

        history.undo(&mut doc).unwrap();
        assert_eq!(doc.node(id).unwrap().opacity, 1.0);
        assert!(history.can_redo());

        history
            .apply(&mut doc, Command::SetVisible { id, visible: false })
            .unwrap();
        assert!(!history.can_redo());
    }

    #[test]
    fn cannot_add_under_leaf_or_remove_root() {
        let mut doc = Document::new(100, 100, ColorMode::Rgb);
        let root = doc.root();
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: rect("r"),
        })
        .unwrap();
        let leaf = doc.children_of(root).unwrap()[0];

        let err = doc
            .apply(Command::AddNode {
                parent: leaf,
                index: 0,
                node: rect("x"),
            })
            .unwrap_err();
        assert_eq!(err, DocError::NotAGroup(leaf));
        assert_eq!(
            doc.apply(Command::RemoveNode { id: root }).unwrap_err(),
            DocError::CannotRemoveRoot
        );
    }

    /// A leaf cannot be made a group, nor a group a leaf, by changing its
    /// kind: the first had no list of children for the next layer moved
    /// into it, and the second kept children nothing drew.
    #[test]
    fn a_kind_change_cannot_cross_between_holding_and_not() {
        let mut doc = Document::new(100, 100, ColorMode::Rgb);
        let root = doc.root();
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: rect("r"),
        })
        .unwrap();
        let leaf = doc.children_of(root).unwrap()[0];
        let was_leaf = doc.node(leaf).unwrap().kind.clone();
        let back = doc
            .apply(Command::SetKind {
                id: leaf,
                kind: Box::new(NodeKind::Group),
            })
            .unwrap();
        assert_eq!(
            doc.children_of(leaf).unwrap().len(),
            0,
            "made a group, it can hold"
        );
        doc.apply(Command::AddNode {
            parent: leaf,
            index: 0,
            node: rect("inside"),
        })
        .unwrap();
        assert_eq!(
            doc.apply(back).unwrap_err(),
            DocError::KindHoldsChildren(leaf),
            "holding a layer, it cannot go back"
        );
        let inside = doc.children_of(leaf).unwrap()[0];
        doc.apply(Command::RemoveNode { id: inside }).unwrap();
        doc.apply(Command::SetKind {
            id: leaf,
            kind: Box::new(was_leaf),
        })
        .unwrap();
        assert_eq!(
            doc.apply(Command::AddNode {
                parent: leaf,
                index: 0,
                node: rect("x"),
            })
            .unwrap_err(),
            DocError::NotAGroup(leaf),
            "and empty, it can, and holds nothing after"
        );
        doc.apply(Command::AddNode {
            parent: root,
            index: 1,
            node: Box::new(Node::group("g")),
        })
        .unwrap();
        let group = doc.children_of(root).unwrap()[1];
        doc.apply(Command::AddNode {
            parent: group,
            index: 0,
            node: rect("kept"),
        })
        .unwrap();
        let was = doc.node(leaf).unwrap().kind.clone();
        assert_eq!(
            doc.apply(Command::SetKind {
                id: group,
                kind: Box::new(was),
            })
            .unwrap_err(),
            DocError::KindHoldsChildren(group)
        );
        assert!(doc.children_of(group).is_ok(), "and the group is as it was");
    }

    #[test]
    fn move_node_reorders_and_undoes() {
        let mut doc = Document::new(100, 100, ColorMode::Rgb);
        let mut history = History::default();
        let root = doc.root();
        for name in ["a", "b", "c"] {
            let index = doc.children_of(root).unwrap().len();
            history
                .apply(
                    &mut doc,
                    Command::AddNode {
                        parent: root,
                        index,
                        node: rect(name),
                    },
                )
                .unwrap();
        }
        let ids = doc.children_of(root).unwrap().to_vec();

        // Move bottom node "a" to the top.
        history
            .apply(
                &mut doc,
                Command::MoveNode {
                    id: ids[0],
                    parent: root,
                    index: 2,
                },
            )
            .unwrap();
        assert_eq!(doc.children_of(root).unwrap(), &[ids[1], ids[2], ids[0]]);

        history.undo(&mut doc).unwrap();
        assert_eq!(doc.children_of(root).unwrap(), &[ids[0], ids[1], ids[2]]);
    }

    #[test]
    fn move_node_rejects_own_subtree_and_reparents() {
        let mut doc = Document::new(100, 100, ColorMode::Rgb);
        let root = doc.root();
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(Node::group("g")),
        })
        .unwrap();
        let group = doc.children_of(root).unwrap()[0];
        doc.apply(Command::AddNode {
            parent: root,
            index: 1,
            node: rect("r"),
        })
        .unwrap();
        let r = doc.children_of(root).unwrap()[1];

        // Reparent the rect into the group.
        doc.apply(Command::MoveNode {
            id: r,
            parent: group,
            index: 0,
        })
        .unwrap();
        assert_eq!(doc.children_of(group).unwrap(), &[r]);

        // A group can't move into itself.
        assert_eq!(
            doc.apply(Command::MoveNode {
                id: group,
                parent: group,
                index: 0,
            })
            .unwrap_err(),
            DocError::MoveIntoOwnSubtree(group)
        );
    }

    #[test]
    fn set_name_is_invertible() {
        let mut doc = Document::new(10, 10, ColorMode::Rgb);
        let mut history = History::default();
        let root = doc.root();
        history
            .apply(
                &mut doc,
                Command::AddNode {
                    parent: root,
                    index: 0,
                    node: rect("old"),
                },
            )
            .unwrap();
        let id = doc.children_of(root).unwrap()[0];
        history
            .apply(
                &mut doc,
                Command::SetName {
                    id,
                    name: "new".into(),
                },
            )
            .unwrap();
        assert_eq!(doc.node(id).unwrap().name, "new");
        history.undo(&mut doc).unwrap();
        assert_eq!(doc.node(id).unwrap().name, "old");
    }

    fn near_or_why(
        a: &serde_json::Value,
        b: &serde_json::Value,
        at: String,
        why: &mut String,
    ) -> bool {
        use serde_json::Value;
        let ok = match (a, b) {
            (Value::Object(x), Value::Object(y)) if x.len() == y.len() => {
                return x.iter().all(|(k, v)| match y.get(k) {
                    Some(w) => near_or_why(v, w, format!("{at}/{k}"), why),
                    None => {
                        *why = format!("{at}/{k} is gone");
                        false
                    }
                })
            }
            (Value::Array(x), Value::Array(y)) if x.len() == y.len() => {
                return x
                    .iter()
                    .zip(y)
                    .enumerate()
                    .all(|(i, (v, w))| near_or_why(v, w, format!("{at}/{i}"), why))
            }
            _ => nearly(a, b),
        };
        if !ok {
            *why = format!("{at}: {a} became {b}");
        }
        ok
    }

    /// Two documents-as-values alike but for the last digits of numbers —
    /// and, within a unit, for the one thing a page turned and turned back
    /// genuinely cannot restore. A guide is a line on an axis and carries
    /// no tilt, so it comes back where it crosses the middle of the page
    /// rather than where it was; on the fixture's page that is half a
    /// pixel. A unit of slack keeps that and still catches a guide that
    /// came back somewhere else entirely.
    fn nearly(a: &serde_json::Value, b: &serde_json::Value) -> bool {
        use serde_json::Value;
        match (a, b) {
            (Value::Number(x), Value::Number(y)) => {
                let (x, y) = (x.as_f64().unwrap_or(0.0), y.as_f64().unwrap_or(0.0));
                (x - y).abs() <= 1.0 + 1e-3 * x.abs().max(y.abs())
            }
            (Value::Object(x), Value::Object(y)) => {
                x.len() == y.len()
                    && x.iter()
                        .all(|(k, v)| y.get(k).map(|w| nearly(v, w)).unwrap_or(false))
            }
            (Value::Array(x), Value::Array(y)) => {
                x.len() == y.len() && x.iter().zip(y).all(|(v, w)| nearly(v, w))
            }
            _ => a == b,
        }
    }

    /// A batch that fails leaves the document exactly as it was.
    ///
    /// That is what makes a batch worth having: a gesture, a group, a
    /// layer added and masked in one breath are each several commands
    /// that have to land together or not at all, and the not-at-all is
    /// the half nobody exercises. It was tested once, with one failing
    /// command and a node count for a witness — which would not notice a
    /// page left a little turned, a selection left behind, or an id
    /// counter that had moved on.
    ///
    /// So: every command the fixture knows, each put in front of one that
    /// cannot work, and the whole serialized document held against what
    /// it was. Then again with the failure inside a batch of its own,
    /// since a batch is a command like any other and rolling one back is
    /// the same work one level down.
    ///
    /// `StraightenCanvas` is the one exception, and the same one the
    /// inverse audit makes: a page turned by anything but a quarter
    /// cannot be turned back exactly, so a rollback across one lands
    /// near rather than on. Nothing batches a straighten — the engine
    /// and the UI both send it alone — so the case this test constructs
    /// is one only this test can reach; it is asserted as *near* rather
    /// than waved past, so a straighten that started coming back wildly
    /// wrong would still be caught.
    #[test]
    fn a_batch_that_fails_leaves_the_document_alone() {
        let f = fixture::everything();
        let mut checked = 0usize;
        for command in fixture::every_command(&f) {
            let what = format!("{command:?}");
            let what = what
                .split_once(" {")
                .map(|(a, _)| a)
                .unwrap_or(&what)
                .to_string();
            // A command nothing can do: the id is not in the document and
            // never was, so whatever came before it in the batch has to
            // be taken back.
            let doomed = Command::RemoveNode { id: NodeId(99_999) };
            for (how, batch) in [
                (
                    "beside it",
                    Command::Batch(vec![command.clone(), doomed.clone()]),
                ),
                (
                    "inside a batch of its own",
                    Command::Batch(vec![command.clone(), Command::Batch(vec![doomed.clone()])]),
                ),
            ] {
                let mut doc = f.doc.clone();
                let before = serde_json::to_string(&doc).unwrap();
                assert!(
                    doc.apply(batch).is_err(),
                    "{what} with a failure {how}: the batch fails"
                );
                let after = serde_json::to_string(&doc).unwrap();
                if fixture::exact(&command) {
                    assert_eq!(
                        after, before,
                        "{what} with a failure {how}: the document did not come back"
                    );
                } else {
                    // Near rather than on: the same document in every
                    // respect but the last digits of a few numbers, which
                    // is what turning a page and turning it back costs.
                    // Compared as values rather than as text, since a
                    // number a hair off is also a number written at a
                    // different length.
                    let a: serde_json::Value = serde_json::from_str(&before).unwrap();
                    let b: serde_json::Value = serde_json::from_str(&after).unwrap();
                    let mut why = String::new();
                    assert!(
                        near_or_why(&a, &b, String::new(), &mut why),
                        "{what} came back further off than rounding explains: {why}"
                    );
                }
                checked += 1;
            }
        }
        assert!(
            checked >= 2 * fixture::EVERY_VARIANT.len(),
            "the whole list was reached both ways: {checked}"
        );
    }

    #[test]
    fn batch_applies_atomically_and_rolls_back_on_failure() {
        let mut doc = Document::new(50, 50, ColorMode::Rgb);
        let mut history = History::default();
        let root = doc.root();

        // A batch that adds a group and moves a new rect into it, using the
        // predicted ids.
        let group_id = doc.peek_next_id();
        let rect_id = NodeId(group_id.0 + 1);
        history
            .apply(
                &mut doc,
                Command::Batch(vec![
                    Command::AddNode {
                        parent: root,
                        index: 0,
                        node: Box::new(Node::group("g")),
                    },
                    Command::AddNode {
                        parent: root,
                        index: 1,
                        node: rect("r"),
                    },
                    Command::MoveNode {
                        id: rect_id,
                        parent: group_id,
                        index: 0,
                    },
                ]),
            )
            .unwrap();
        assert_eq!(doc.children_of(root).unwrap(), &[group_id]);
        assert_eq!(doc.children_of(group_id).unwrap(), &[rect_id]);

        // One undo unwinds the whole batch; redo replays it, ids intact.
        history.undo(&mut doc).unwrap();
        assert_eq!(doc.node_count(), 1);
        history.redo(&mut doc).unwrap();
        assert_eq!(doc.children_of(group_id).unwrap(), &[rect_id]);

        // A failing step rolls the earlier steps back.
        let before = doc.node_count();
        let err = doc.apply(Command::Batch(vec![
            Command::AddNode {
                parent: root,
                index: 0,
                node: rect("orphan"),
            },
            Command::RemoveNode { id: NodeId(9999) },
        ]));
        assert!(err.is_err());
        assert_eq!(doc.node_count(), before, "partial batch rolled back");
    }

    #[test]
    fn set_mask_attaches_and_undoes() {
        let mut doc = Document::new(10, 10, ColorMode::Rgb);
        let mut history = History::default();
        let root = doc.root();
        history
            .apply(
                &mut doc,
                Command::AddNode {
                    parent: root,
                    index: 0,
                    node: rect("r"),
                },
            )
            .unwrap();
        let id = doc.children_of(root).unwrap()[0];

        let mask = Mask {
            kind: MaskKind::Vector {
                shape: VectorShape::Ellipse { rx: 5.0, ry: 5.0 },
                transform: Transform::default(),
            },
            invert: false,
            feather: 0.0,
        };
        history
            .apply(
                &mut doc,
                Command::SetMask {
                    id,
                    mask: Some(Box::new(mask.clone())),
                },
            )
            .unwrap();
        assert_eq!(doc.node(id).unwrap().mask.as_ref(), Some(&mask));

        history
            .apply(&mut doc, Command::SetMask { id, mask: None })
            .unwrap();
        assert!(doc.node(id).unwrap().mask.is_none());
        history.undo(&mut doc).unwrap();
        assert_eq!(doc.node(id).unwrap().mask.as_ref(), Some(&mask));
        history.undo(&mut doc).unwrap();
        assert!(doc.node(id).unwrap().mask.is_none());

        // A mask whose numbers are past what a page operation can carry is
        // refused, softness and gradient alike.
        let far = Mask {
            kind: MaskKind::Gradient {
                radial: false,
                from: [3.4e38, 3.4e38],
                to: [0.0, 0.0],
            },
            invert: false,
            feather: 0.0,
        };
        let soft = Mask {
            feather: f32::INFINITY,
            ..mask.clone()
        };
        for m in [far, soft] {
            assert!(matches!(
                history.apply(
                    &mut doc,
                    Command::SetMask {
                        id,
                        mask: Some(Box::new(m)),
                    },
                ),
                Err(DocError::PlacedPastReason)
            ));
        }
        assert!(doc.node(id).unwrap().mask.is_none());
    }

    #[test]
    fn resources_are_content_addressed_and_survive_manifest_roundtrip() {
        let mut doc = Document::new(10, 10, ColorMode::Rgb);
        let bytes = vec![7u8; 2 * 2 * 4];
        let id1 = doc.add_resource(2, 2, bytes.clone());
        let id2 = doc.add_resource(2, 2, bytes.clone());
        assert_eq!(id1, id2, "identical content shares one entry");
        assert_eq!(doc.resources().count(), 1);

        // Manifest serialization keeps dimensions but not bytes …
        let json = serde_json::to_string(&doc).unwrap();
        let mut restored: Document = serde_json::from_str(&json).unwrap();
        let res = restored.resource(&id1).unwrap();
        assert_eq!((res.width, res.height), (2, 2));
        assert!(res.rgba8.is_empty());

        // … and the container layer restores them, validating the length.
        assert!(!restored.restore_resource_bytes(&id1, vec![1u8; 3]));
        // And that they are the pixels the id names: other pixels of the
        // same size are not taken for them (so neither is any picture
        // under an id that is no content id — a path, say — and nothing
        // is ever written under one).
        let other = vec![9u8; bytes.len()];
        assert!(!restored.restore_resource_bytes(&id1, other));
        // The picture the id names, placed, fills it in.
        let mut placed = restored.clone();
        assert_eq!(placed.add_resource(2, 2, bytes.clone()), id1);
        assert_eq!(*placed.resource(&id1).unwrap().rgba8, bytes);
        assert!(restored.restore_resource_bytes(&id1, bytes.clone()));
        assert_eq!(*restored.resource(&id1).unwrap().rgba8, bytes);
    }

    #[test]
    fn a_path_written_before_bezier_handles_still_loads() {
        // Same additive contract as gradients: an older path has no handles
        // field, and must load as a plain polyline rather than failing.
        let json = r#"{ "Path": { "points": [[0.0, 0.0], [4.0, 4.0]], "closed": false } }"#;
        let shape: VectorShape = serde_json::from_str(json).unwrap();
        match shape {
            VectorShape::Path {
                handles,
                smooth,
                points,
                ..
            } => {
                assert!(handles.is_empty(), "absent handles default to none");
                assert!(!smooth, "and absent smooth defaults to off");
                assert_eq!(points.len(), 2);
            }
            other => panic!("expected a path, got {other:?}"),
        }
    }

    #[test]
    fn a_document_written_before_gradients_still_loads() {
        // File compatibility is additive: a Vector node serialized without
        // the gradient field must load, not fail the whole document.
        let json = r#"{
            "Vector": {
                "shape": { "Rect": { "width": 4.0, "height": 4.0 } },
                "fill": { "Srgb": { "r": 1.0, "g": 0.0, "b": 0.0, "a": 1.0 } },
                "stroke": null
            }
        }"#;
        let kind: NodeKind = serde_json::from_str(json).unwrap();
        match kind {
            NodeKind::Vector { gradient, fill, .. } => {
                assert!(gradient.is_none(), "absent gradient defaults to none");
                assert!(fill.is_some(), "the rest of the node still parses");
            }
            other => panic!("expected a vector node, got {other:?}"),
        }
    }

    #[test]
    fn document_roundtrips_through_json() {
        let mut doc = Document::new(640, 480, ColorMode::Rgb);
        let root = doc.root();
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: rect("r"),
        })
        .unwrap();
        let json = serde_json::to_string(&doc).unwrap();
        let restored: Document = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.node_count(), doc.node_count());
        assert_eq!(restored.meta.width, 640);
    }

    /// A colour can reach for a palette entry by name, and then changing
    /// the entry changes it: what makes a palette a set of decisions
    /// rather than a set of colours kept handy. The layer next to it,
    /// carrying its own copy of the same colour, does not follow — which
    /// is the difference between the two, and the reason the reference is
    /// worth having.
    /// A use of a solid palette colour keeps its own see-through as the
    /// palette settles it: a colour given to half see-through shapes made
    /// each one solid the moment it settled.
    #[test]
    fn a_named_colour_keeps_its_own_see_through_under_a_solid_entry() {
        let red = |a: f32| chitrakar_color::AuthoredColor::Srgb {
            r: 0.9,
            g: 0.1,
            b: 0.1,
            a,
        };
        let mut palette = HashMap::new();
        palette.insert("ink".to_string(), red(1.0));
        let mut used = chitrakar_color::AuthoredColor::Named {
            name: "ink".into(),
            means: Box::new(chitrakar_color::AuthoredColor::Srgb {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.5,
            }),
        };
        assert!(settle_color(&palette, &mut used));
        assert_eq!(used.flat(), &red(0.5));
        // A see-through entry says so for every use.
        palette.insert("ink".to_string(), red(0.25));
        assert!(settle_color(&palette, &mut used));
        assert_eq!(used.flat(), &red(0.25));
    }

    #[test]
    fn a_colour_that_stands_for_a_swatch_follows_the_palette() {
        let f = fixture::everything();
        let mut doc = f.doc;
        let ink = |doc: &Document, id: NodeId| -> chitrakar_color::AuthoredColor {
            match &doc.node(id).unwrap().kind {
                NodeKind::Vector { fill, .. } => fill.clone().expect("the shape is filled"),
                other => panic!("expected a shape, got {other:?}"),
            }
        };
        let was = ink(&doc, f.under);
        assert_eq!(
            was.swatch_name(),
            Some("ink"),
            "the fixture's lower shape reaches for the palette"
        );
        assert_eq!(
            was.flat(),
            &chitrakar_color::AuthoredColor::Srgb {
                r: 0.2,
                g: 0.45,
                b: 0.8,
                a: 1.0
            },
            "and means what the palette says it means"
        );
        let others_own = ink(&doc, f.over);
        assert_eq!(others_own.swatch_name(), None, "the other one does not");

        let red = chitrakar_color::AuthoredColor::Srgb {
            r: 0.9,
            g: 0.1,
            b: 0.1,
            a: 1.0,
        };
        let undo = doc
            .apply(Command::SetSwatches {
                swatches: vec![Swatch {
                    name: "ink".into(),
                    color: red.clone(),
                }],
            })
            .unwrap();
        let now = ink(&doc, f.under);
        assert_eq!(now.swatch_name(), Some("ink"), "still by name");
        assert_eq!(now.flat(), &red, "and now means red");
        assert_eq!(
            ink(&doc, f.over),
            others_own,
            "the shape carrying its own colour is untouched"
        );

        doc.apply(undo).unwrap();
        assert_eq!(
            ink(&doc, f.under),
            was,
            "and putting the palette back puts the colour back"
        );

        // Taking the entry out is not the same as changing it: nothing in
        // the palette says what "ink" means any more, so the layer keeps
        // the colour it was carrying and the page looks as it did.
        doc.apply(Command::SetSwatches {
            swatches: Vec::new(),
        })
        .unwrap();
        assert_eq!(
            ink(&doc, f.under),
            was,
            "a name the palette has lost is left alone"
        );
        // Given an entry under that name again, it follows the entry; and
        // undoing that gives it back what it was carrying, though the
        // palette it goes back to has nothing to say about "ink".
        let undo_add = doc
            .apply(Command::SetSwatches {
                swatches: vec![Swatch {
                    name: "ink".into(),
                    color: red.clone(),
                }],
            })
            .unwrap();
        assert_eq!(
            ink(&doc, f.under).flat(),
            &red,
            "an entry added is followed"
        );
        let redo_add = doc.apply(undo_add).unwrap();
        assert_eq!(
            ink(&doc, f.under),
            was,
            "and undone, the colour is as it was"
        );
        doc.apply(redo_add).unwrap();
        assert_eq!(ink(&doc, f.under).flat(), &red, "redone, it follows again");
        doc.apply(Command::SetSwatches {
            swatches: Vec::new(),
        })
        .unwrap();

        // And a colour arriving with its own idea of what a name means —
        // which a layer from a document with a palette of its own would
        // carry — lands saying what this palette says, inside a batch as
        // much as on its own.
        doc.apply(Command::SetSwatches {
            swatches: vec![Swatch {
                name: "ink".into(),
                color: red.clone(),
            }],
        })
        .unwrap();
        let mut kind = doc.node(f.over).unwrap().kind.clone();
        if let NodeKind::Vector { fill, .. } = &mut kind {
            *fill = Some(
                chitrakar_color::AuthoredColor::Srgb {
                    r: 0.0,
                    g: 1.0,
                    b: 0.0,
                    a: 1.0,
                }
                .standing_for("ink"),
            );
        }
        doc.apply(Command::Batch(vec![Command::SetKind {
            id: f.over,
            kind: Box::new(kind),
        }]))
        .unwrap();
        assert_eq!(
            ink(&doc, f.over).flat(),
            &red,
            "an arriving colour lands in the palette's colour, not its own"
        );
    }

    /// A file can say a colour called one thing while the palette says
    /// that name means another; the palette is where the name is defined,
    /// so settling reads the file the palette's way. Every colour a layer
    /// can hold is asked, not only its fill.
    /// After the palette moves, nothing in the document still means what
    /// it used to.
    ///
    /// Asked of the shared fixture and asked *structurally* — the
    /// document is serialized and every `Named.means` in the JSON is
    /// read — because the obvious way to ask it is to walk the colours,
    /// and the walk is the thing that was wrong. A colour the walk
    /// cannot see is a colour it cannot report either, so a test built
    /// on it would have passed on the very defect that prompted this.
    ///
    /// That is what makes the fixture's gradient map worth its place
    /// here rather than merely held: break the colour walk back to
    /// `Adjustment(_) => {}` and this fails on the shared document, which
    /// nothing else in the workspace does.
    ///
    /// *Every* entry is moved, not one. This once moved `ink` alone and
    /// asked what still meant ink's old colour — and the fixture's
    /// second frame, whose ground stands for `lilac`, could be skipped
    /// by the walk without this noticing, because lilac had not moved
    /// and its old meaning was still the right one. A colour that
    /// stands for an entry the test never touches is a colour the test
    /// never asks about; so the whole palette moves, and nothing may
    /// still mean what any of it said.
    #[test]
    fn a_palette_change_leaves_nothing_meaning_the_old_colour() {
        let f = crate::fixture::everything();
        let mut doc = f.doc;
        // What every entry says today, and what nothing may still mean
        // once the palette has moved.
        let before: Vec<serde_json::Value> = doc
            .swatches
            .iter()
            .map(|s| serde_json::to_value(&s.color).unwrap())
            .collect();
        assert!(
            before.len() >= 2,
            "the fixture has to keep at least two swatches for this to ask \
             about more than one name: {} kept",
            before.len()
        );
        // Each moved to a colour of its own that none of them was.
        let moved: Vec<Swatch> = doc
            .swatches
            .iter()
            .enumerate()
            .map(|(i, s)| Swatch {
                name: s.name.clone(),
                color: chitrakar_color::AuthoredColor::Srgb {
                    r: 0.97 - 0.1 * i as f32,
                    g: 0.13 + 0.1 * i as f32,
                    b: 0.51,
                    a: 1.0,
                },
            })
            .collect();
        for s in &moved {
            let now = serde_json::to_value(&s.color).unwrap();
            assert!(
                !before.contains(&now),
                "{} moved to a colour the palette already had",
                s.name
            );
        }
        doc.apply(Command::SetSwatches { swatches: moved }).unwrap();
        // Every `means` under a `Named`, wherever it sits in the tree.
        fn meanings(v: &serde_json::Value, out: &mut Vec<serde_json::Value>) {
            match v {
                serde_json::Value::Object(m) => {
                    if let Some(named) = m.get("Named") {
                        if let Some(means) = named.get("means") {
                            out.push(means.clone());
                        }
                    }
                    for (_, x) in m {
                        meanings(x, out);
                    }
                }
                serde_json::Value::Array(a) => {
                    for x in a {
                        meanings(x, out);
                    }
                }
                _ => {}
            }
        }
        let mut found = Vec::new();
        meanings(&serde_json::to_value(&doc).unwrap(), &mut found);
        // Non-vacuity: the document has to be carrying names at all, and
        // more than one, or this passes by finding nothing.
        assert!(
            found.len() >= 2,
            "the fixture has to carry at least two named colours for this \
             to ask anything: {} found",
            found.len()
        );
        let stale: Vec<&serde_json::Value> = found.iter().filter(|m| before.contains(m)).collect();
        assert!(
            stale.is_empty(),
            "{} named colours still mean what the palette said before it \
             moved: {stale:?}",
            stale.len()
        );
    }

    /// A named colour inside an adjustment follows the palette too.
    ///
    /// Twelve of the thirteen adjustments are read as numbers, and the
    /// walk that keeps a document's colours in step said so about all
    /// thirteen — `NodeKind::Adjustment(_) => {}`, with a comment
    /// explaining that neither an adjustment nor a filter holds a colour
    /// of its own. A **gradient map** is a ramp of colours and holds
    /// nothing else. So a stop standing for a palette entry never
    /// settled: the palette moved, every layer followed, and that one
    /// stop kept what it was authored with and went into the file that
    /// way.
    ///
    /// The walk's promise is that a kind holding a colour will not
    /// compile until it says so. The promise stopped at the `NodeKind`
    /// and never reached inside, which is why `Adjustment` and `Filter`
    /// have walks of their own now, each matching variant by variant.
    #[test]
    fn a_named_colour_in_an_adjustment_follows_the_palette() {
        let mut doc = Document::new(30, 20, ColorMode::Rgb);
        let root = doc.root();
        doc.apply(Command::SetSwatches {
            swatches: vec![Swatch {
                name: "ink".into(),
                color: chitrakar_color::AuthoredColor::Srgb {
                    r: 0.2,
                    g: 0.45,
                    b: 0.8,
                    a: 1.0,
                },
            }],
        })
        .unwrap();
        let stale = chitrakar_color::AuthoredColor::Srgb {
            r: 0.2,
            g: 0.45,
            b: 0.8,
            a: 1.0,
        }
        .standing_for("ink");
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(Node::adjustment(
                "a ramp",
                Adjustment::GradientMap {
                    stops: vec![
                        GradientStop {
                            offset: 0.0,
                            color: chitrakar_color::AuthoredColor::Srgb {
                                r: 0.0,
                                g: 0.0,
                                b: 0.0,
                                a: 1.0,
                            },
                        },
                        GradientStop {
                            offset: 1.0,
                            color: stale,
                        },
                    ],
                },
            )),
        })
        .unwrap();
        // And a photo filter whose glass is the same entry.
        doc.apply(Command::AddNode {
            parent: root,
            index: 1,
            node: Box::new(Node::adjustment(
                "a glass",
                Adjustment::PhotoFilter {
                    color: chitrakar_color::AuthoredColor::Srgb {
                        r: 0.2,
                        g: 0.45,
                        b: 0.8,
                        a: 1.0,
                    }
                    .standing_for("ink"),
                    density: 0.4,
                    preserve_luminosity: true,
                },
            )),
        })
        .unwrap();
        let glass = doc.children_of(root).unwrap()[1];
        let glass_red = |doc: &Document| {
            let NodeKind::Adjustment(Adjustment::PhotoFilter { color, .. }) =
                &doc.node(glass).unwrap().kind
            else {
                panic!("the glass is a photo filter");
            };
            match *color.flat() {
                chitrakar_color::AuthoredColor::Srgb { r, .. } => r,
                _ => panic!("the glass is an sRGB colour"),
            }
        };
        assert!((glass_red(&doc) - 0.2).abs() < 1e-6);
        let id = doc.children_of(root).unwrap()[0];
        let far = |doc: &Document| {
            let NodeKind::Adjustment(Adjustment::GradientMap { stops }) =
                &doc.node(id).unwrap().kind
            else {
                panic!("the ramp is a gradient map");
            };
            match *stops[1].color.flat() {
                chitrakar_color::AuthoredColor::Srgb { r, g, b, a } => [r, g, b, a],
                _ => panic!("the stop is an sRGB colour"),
            }
        };
        // Non-vacuity: it has to be standing for the name to begin with,
        // or the palette has nothing to reach.
        let before = far(&doc);
        assert!(
            (before[0] - 0.2).abs() < 1e-6,
            "the stop starts as what the palette said: {before:?}"
        );
        doc.apply(Command::SetSwatches {
            swatches: vec![Swatch {
                name: "ink".into(),
                color: chitrakar_color::AuthoredColor::Srgb {
                    r: 0.9,
                    g: 0.1,
                    b: 0.1,
                    a: 1.0,
                },
            }],
        })
        .unwrap();
        let after = far(&doc);
        assert!(
            (after[0] - 0.9).abs() < 1e-6 && (after[2] - 0.1).abs() < 1e-6,
            "a stop standing for the palette entry has to follow it when \
             it moves: {after:?}"
        );
        assert!(
            (glass_red(&doc) - 0.9).abs() < 1e-6,
            "and so does a photo filter's glass"
        );
    }

    #[test]
    fn settling_makes_every_colour_agree_with_the_palette() {
        let mut doc = Document::new(40, 30, ColorMode::Rgb);
        let root = doc.root();
        let ink = chitrakar_color::AuthoredColor::Srgb {
            r: 0.0,
            g: 0.0,
            b: 1.0,
            a: 1.0,
        };
        let stale = chitrakar_color::AuthoredColor::Srgb {
            r: 1.0,
            g: 1.0,
            b: 0.0,
            a: 1.0,
        }
        .standing_for("ink");
        let mut node = Node::vector(
            "shape",
            VectorShape::Rect {
                width: 10.0,
                height: 10.0,
                radius: 0.0,
            },
        );
        if let NodeKind::Vector {
            fill,
            stroke,
            gradient,
            ..
        } = &mut node.kind
        {
            *fill = Some(stale.clone());
            *stroke = Some(Stroke {
                color: stale.clone(),
                width: 1.0,
                widths: Vec::new(),
                dash: Vec::new(),
                dash_offset: 0.0,
                cap: Default::default(),
                join: Default::default(),
                align: None,
                start_marker: Marker::None,
                end_marker: Marker::None,
                miter: None,
                gradient: None,
            });
            *gradient = Some(Gradient::Linear {
                from: [0.0, 0.0],
                to: [1.0, 0.0],
                stops: vec![GradientStop {
                    offset: 0.0,
                    color: stale.clone(),
                }],
                spread: Default::default(),
            });
        }
        node.effects = vec![Effect::Outline {
            width: 1.0,
            color: stale.clone(),
            opacity: 1.0,
        }];
        // And in the mask, which nothing draws in colour at all: the
        // walk is meant to be total, and a colour left disagreeing is a
        // lie written in the file even where it cannot be seen.
        node.mask = Some(Mask {
            kind: MaskKind::Painted {
                strokes: vec![PaintStroke {
                    points: vec![[1.0, 1.0]],
                    radii: vec![2.0],
                    color: stale.clone(),
                    softness: 0.0,
                    opacity: 1.0,
                    erase: false,
                    source: [0.0, 0.0],
                    heal: false,
                    clip: None,
                }],
            },
            invert: false,
            feather: 0.0,
        });
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(node),
        })
        .unwrap();
        // Set the palette straight into the field, the way loading a file
        // does, so nothing has settled it yet.
        doc.swatches = vec![Swatch {
            name: "ink".into(),
            color: ink.clone(),
        }];

        let id = doc.children_of(root).unwrap()[0];
        assert_eq!(doc.settle_swatches(), 5, "fill, stroke, stop, effect, mask");
        assert_eq!(doc.settle_swatches(), 0, "and nothing left to settle");
        let mut seen = Vec::new();
        doc.nodes
            .get_mut(&id)
            .unwrap()
            .each_color_mut(&mut |c: &mut chitrakar_color::AuthoredColor| seen.push(c.clone()));
        assert_eq!(seen.len(), 5, "five colours on the layer");
        for c in &seen {
            assert_eq!(c.swatch_name(), Some("ink"), "each still by name");
            assert_eq!(c.flat(), &ink, "and each says what the palette says");
        }
    }

    /// Copies of copies that double at every level, and a chain of copies
    /// each in a group, are refused as a file's structure: drawing either
    /// held the page for minutes or went deeper than the stack.
    #[test]
    fn copies_that_draw_too_much_are_refused() {
        // Doubling at every level: refused as it is made, and what was
        // made before the refusal still opens.
        let mut doc = Document::new(20, 20, ColorMode::Rgb);
        let root = doc.root();
        let mut last = doc.peek_next_id();
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(Node::group("level 0")),
        })
        .unwrap();
        let mut refused = None;
        'build: for k in 1..30 {
            let group = doc.peek_next_id();
            doc.apply(Command::AddNode {
                parent: root,
                index: k,
                node: Box::new(Node::group(&format!("level {k}"))),
            })
            .unwrap();
            for at in 0..2 {
                if let Err(e) = doc.apply(Command::AddNode {
                    parent: group,
                    index: at,
                    node: Box::new(Node::instance("copy", last)),
                }) {
                    refused = Some(e);
                    break 'build;
                }
            }
            last = group;
        }
        assert!(
            matches!(refused, Some(DocError::TooMuchToDraw)),
            "{refused:?}"
        );
        assert!(
            doc.check_structure().is_ok(),
            "what the editor let be made opens"
        );

        // A chain of copies each in a group: refused as it is made too.
        let mut chain = Document::new(20, 20, ColorMode::Rgb);
        let root = chain.root();
        let mut last = chain.peek_next_id();
        chain
            .apply(Command::AddNode {
                parent: root,
                index: 0,
                node: Box::new(Node::group("start")),
            })
            .unwrap();
        let mut refused = None;
        for k in 1..400 {
            let group = chain.peek_next_id();
            chain
                .apply(Command::AddNode {
                    parent: root,
                    index: k,
                    node: Box::new(Node::group("wrap")),
                })
                .unwrap();
            if let Err(e) = chain.apply(Command::AddNode {
                parent: group,
                index: 0,
                node: Box::new(Node::instance("copy", last)),
            }) {
                refused = Some(e);
                break;
            }
            last = group;
        }
        assert!(
            matches!(refused, Some(DocError::TooDeep { .. })),
            "{refused:?}"
        );
        assert!(chain.check_structure().is_ok(), "and that one opens");

        // Layers drawn one at a time into a group copied ten thousand
        // times: no copy is made, and the count is still held, where it
        // used to grow until the file would not open.
        let mut tiles = Document::new(20, 20, ColorMode::Rgb);
        let root = tiles.root();
        let tile = tiles.peek_next_id();
        tiles
            .apply(Command::AddNode {
                parent: root,
                index: 0,
                node: Box::new(Node::group("tile")),
            })
            .unwrap();
        let mut last = tile;
        for level in 1..=4 {
            let group = tiles.peek_next_id();
            tiles
                .apply(Command::AddNode {
                    parent: root,
                    index: level,
                    node: Box::new(Node::group("level")),
                })
                .unwrap();
            for at in 0..10 {
                tiles
                    .apply(Command::AddNode {
                        parent: group,
                        index: at,
                        node: Box::new(Node::instance("copy", last)),
                    })
                    .unwrap();
            }
            last = group;
        }
        let mut refused = None;
        for at in 0..200 {
            if let Err(e) = tiles.apply(Command::AddNode {
                parent: tile,
                index: at,
                node: Box::new(Node::paint("dab")),
            }) {
                refused = Some(e);
                break;
            }
        }
        assert!(
            matches!(refused, Some(DocError::TooMuchToDraw)),
            "{refused:?}"
        );
        assert!(tiles.check_structure().is_ok(), "and what was drawn opens");
        // Elsewhere on the page a layer still goes in.
        tiles
            .apply(Command::AddNode {
                parent: root,
                index: 0,
                node: Box::new(Node::paint("beside")),
            })
            .unwrap();
    }

    /// The page has no place of its own, and a stroke's numbers are held
    /// to what a page can carry.
    #[test]
    fn the_page_is_not_moved_and_strokes_stay_in_reason() {
        let mut doc = Document::new(40, 40, ColorMode::Rgb);
        let root = doc.root();
        assert!(matches!(
            doc.apply(Command::SetTransform {
                id: root,
                transform: Transform::translation(5.0, 0.0),
            }),
            Err(DocError::PageHasNoPlace)
        ));
        let layer = doc.peek_next_id();
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(Node::paint("p")),
        })
        .unwrap();
        let stroke = |radius: f32| {
            Box::new(PaintStroke {
                points: vec![[10.0, 10.0]],
                radii: vec![radius],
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
            })
        };
        for bad in [3e9, -2.0, f32::NAN] {
            assert!(matches!(
                doc.apply(Command::AddStroke {
                    id: layer,
                    index: 0,
                    stroke: stroke(bad),
                    on_mask: false,
                }),
                Err(DocError::PlacedPastReason)
            ));
        }
        doc.apply(Command::AddStroke {
            id: layer,
            index: 0,
            stroke: stroke(4.0),
            on_mask: false,
        })
        .unwrap();
    }

    /// Undo puts back what was there whatever the copies draw: past the
    /// count by layers added to what they copy, the undo of a delete was
    /// refused and the layer lost.
    /// A kept file the document names and has lost is mended by keeping it
    /// again.
    #[test]
    fn a_lost_original_is_filled_in_when_it_is_kept_again() {
        let mut doc = Document::new(10, 10, ColorMode::Rgb);
        let id = doc.add_original("a.dng", vec![1, 2, 3]);
        doc.originals.get_mut(&id).unwrap().bytes = Vec::new().into();
        assert!(doc.original(&id).is_none(), "named, and not held");
        assert_eq!(doc.add_original("b.dng", vec![1, 2, 3]), id);
        let kept = doc.original(&id).unwrap();
        assert_eq!(
            (&kept.name[..], &kept.bytes[..]),
            ("a.dng", &[1u8, 2, 3][..])
        );
    }

    #[test]
    fn an_original_deleted_with_its_copy_comes_back() {
        let mut doc = Document::new(20, 20, ColorMode::Rgb);
        let root = doc.root();
        let original = doc.peek_next_id();
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(Node::group("symbol")),
        })
        .unwrap();
        let copy = doc.peek_next_id();
        doc.apply(Command::AddNode {
            parent: root,
            index: 1,
            node: Box::new(Node::instance("copy", original)),
        })
        .unwrap();
        // As Delete takes both: one step, whose undo puts the copy back
        // before its original. It was refused as a copy of nothing, and
        // both layers were lost.
        let back = doc
            .apply(Command::Batch(vec![
                Command::RemoveNode { id: original },
                Command::RemoveNode { id: copy },
            ]))
            .unwrap();
        doc.apply(back).expect("the delete undone");
        assert!(doc.node(original).is_ok() && doc.node(copy).is_ok());
        assert!(doc.check_structure().is_ok());
    }

    #[test]
    fn a_document_past_the_count_takes_layers_beside_its_copies() {
        let mut doc = Document::new(20, 20, ColorMode::Rgb);
        let root = doc.root();
        let group = doc.peek_next_id();
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(Node::group("G")),
        })
        .unwrap();
        for k in 0..100 {
            doc.apply(Command::AddNode {
                parent: group,
                index: k,
                node: Box::new(Node::paint("p")),
            })
            .unwrap();
        }
        // Opened that way: past the count.
        for k in 0..2100 {
            doc.apply_inner(Command::AddNode {
                parent: root,
                index: 1 + k,
                node: Box::new(Node::instance("copy", group)),
            })
            .unwrap();
        }
        // As a document read from a file knows nothing of its copies yet.
        doc.copied = None;
        let page = doc.children_of(root).unwrap().len();
        // A layer on the page beside the copies, and a group made there,
        // go in; one drawn into what is copied does not.
        doc.apply(Command::AddNode {
            parent: root,
            index: page,
            node: Box::new(Node::paint("beside")),
        })
        .expect("a layer beside the copies");
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(Node::group("new group")),
        })
        .expect("a group beside them");
        assert!(matches!(
            doc.apply(Command::AddNode {
                parent: group,
                index: 0,
                node: Box::new(Node::paint("into")),
            }),
            Err(DocError::TooMuchToDraw)
        ));
    }

    #[test]
    fn a_delete_undone_past_the_count_comes_back() {
        let mut doc = Document::new(20, 20, ColorMode::Rgb);
        let root = doc.root();
        let group = doc.peek_next_id();
        doc.apply(Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(Node::group("G")),
        })
        .unwrap();
        let rect = || {
            Box::new(Node::vector(
                "r",
                VectorShape::Rect {
                    width: 2.0,
                    height: 2.0,
                    radius: 0.0,
                },
            ))
        };
        for k in 0..100 {
            doc.apply(Command::AddNode {
                parent: group,
                index: k,
                node: rect(),
            })
            .unwrap();
        }
        let mut made = 0;
        while doc
            .apply(Command::AddNode {
                parent: root,
                index: 1,
                node: Box::new(Node::instance("copy", group)),
            })
            .is_ok()
        {
            made += 1;
        }
        assert!(made > 1000, "{made} copies before the count");
        // Drawing into the copied group is held to the count too…
        assert!(matches!(
            doc.apply(Command::AddNode {
                parent: group,
                index: 0,
                node: rect(),
            }),
            Err(DocError::TooMuchToDraw)
        ));
        // …so past it is a document opened that way.
        for k in 0..10 {
            doc.apply_inner(Command::AddNode {
                parent: group,
                index: k,
                node: rect(),
            })
            .unwrap();
        }
        doc.copied = None;
        let gone = doc.children_of(group).unwrap()[0];
        let back = doc.apply(Command::RemoveNode { id: gone }).unwrap();
        doc.apply(back).expect("the delete undone");
        assert!(doc.node(gone).is_ok());
        assert!(doc.check_structure().is_ok(), "and it opens");
    }
}
