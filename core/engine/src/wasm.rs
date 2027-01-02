//! wasm-bindgen surface for the webview UI. Thin translation layer only:
//! all behavior lives in [`Session`](crate::Session).
//!
//! Conventions across the boundary:
//! - commands travel as serde-JSON strings of [`Command`](crate::Command);
//! - node ids travel as `f64` (they are sequence numbers, far below 2^53);
//! - frames stay in wasm memory: `render_frame` re-encodes only the dirty
//!   region into an internal RGBA8 buffer, exposed via `frame_ptr`/
//!   `frame_len` for zero-copy reads from JS.

use crate::{ColorMode, NodeId, Session};
use wasm_bindgen::prelude::*;

#[wasm_bindgen]
pub struct WasmSession {
    inner: Session,
    frame: Vec<u8>,
    /// What the last Photoshop export carried across differently.
    export_notes: Vec<String>,
}

#[wasm_bindgen]
impl WasmSession {
    #[wasm_bindgen(constructor)]
    pub fn new(width: u32, height: u32, cmyk: bool) -> WasmSession {
        let mode = if cmyk {
            ColorMode::Cmyk
        } else {
            ColorMode::Rgb
        };
        WasmSession {
            inner: Session::new(width, height, mode),
            frame: Vec::new(),
            export_notes: Vec::new(),
        }
    }

    /// Open a `.chitra` file.
    pub fn open(bytes: &[u8]) -> Result<WasmSession, JsError> {
        Ok(WasmSession {
            inner: Session::load(bytes).map_err(to_js)?,
            frame: Vec::new(),
            export_notes: Vec::new(),
        })
    }

    #[wasm_bindgen(getter)]
    pub fn width(&self) -> u32 {
        self.inner.document().meta.width
    }

    #[wasm_bindgen(getter)]
    pub fn height(&self) -> u32 {
        self.inner.document().meta.height
    }

    /// The document's resolution, in pixels per inch.
    #[wasm_bindgen(getter)]
    pub fn dpi(&self) -> f32 {
        self.inner.dpi()
    }

    /// Set the resolution (document setup, not an edit).
    pub fn set_dpi(&mut self, dpi: f32) -> Result<(), JsError> {
        self.inner.set_dpi(dpi).map_err(to_js)
    }

    #[wasm_bindgen(getter)]
    pub fn cmyk(&self) -> bool {
        self.inner.document().meta.color_mode == ColorMode::Cmyk
    }

    #[wasm_bindgen(getter)]
    pub fn root_id(&self) -> f64 {
        self.inner.document().root().0 as f64
    }

    pub fn apply(&mut self, command_json: &str) -> Result<(), JsError> {
        self.inner.apply_json(command_json).map_err(to_js)
    }

    /// A command under a history label of the caller's own (see
    /// `Session::apply_json_as`).
    pub fn apply_as(&mut self, command_json: &str, label: &str) -> Result<(), JsError> {
        self.inner.apply_json_as(command_json, label).map_err(to_js)
    }

    /// Apply a command as a live drag preview (no history until commit).
    pub fn preview(&mut self, command_json: &str) -> Result<(), JsError> {
        self.inner.preview_json(command_json).map_err(to_js)
    }

    /// Whether a gesture is being previewed and not yet ended.
    pub fn previewing(&self) -> bool {
        self.inner.previewing()
    }

    /// End the preview gesture as one undo step.
    pub fn commit_preview(&mut self) -> bool {
        self.inner.commit_preview()
    }

    /// Fold the newest history step into the one before it.
    pub fn merge_last(&mut self) -> bool {
        self.inner.merge_last()
    }

    /// The layer `below` masked with the shape `shape`, which is used up.
    pub fn mask_with_shape(&mut self, shape: f64, below: f64) -> Result<(), JsError> {
        self.inner
            .mask_with_shape(NodeId(shape as u64), NodeId(below as u64))
            .map_err(to_js)
    }

    /// Call the newest step what it was (see `Session::name_last`).
    pub fn name_last(&mut self, label: &str) {
        self.inner.name_last(label);
    }

    /// Abort the preview gesture, restoring pre-gesture state.
    pub fn cancel_preview(&mut self) -> Result<bool, JsError> {
        self.inner.cancel_preview().map_err(to_js)
    }

    /// A preview that is a window's, held open beside the editor
    /// (`Session::preview_held`).
    pub fn preview_held(&mut self, json: &str) -> Result<(), JsError> {
        self.inner.preview_held_json(json).map_err(to_js)
    }

    /// Whether another edit let a held preview go (`Session::take_dropped_preview`).
    pub fn take_dropped_preview(&mut self) -> bool {
        self.inner.take_dropped_preview()
    }

    pub fn undo(&mut self) -> Result<bool, JsError> {
        self.inner.undo().map_err(to_js)
    }

    /// Undo the newest step and forget it (`Session::take_back`).
    pub fn take_back(&mut self) -> Result<bool, JsError> {
        self.inner.take_back().map_err(to_js)
    }

    pub fn redo(&mut self) -> Result<bool, JsError> {
        self.inner.redo().map_err(to_js)
    }

    /// Width of the presented frame in device pixels: the document width
    /// times the view scale.
    pub fn frame_width(&self) -> u32 {
        self.inner.present_size().0
    }

    pub fn frame_height(&self) -> u32 {
        self.inner.present_size().1
    }

    /// Present only what a viewport of `width x height` device pixels can
    /// see, with the document's origin at `(x, y)` inside it and `scale`
    /// device pixels to the document pixel.
    pub fn set_viewport(&mut self, scale: f32, x: f32, y: f32, width: u32, height: u32) {
        self.inner.set_viewport(scale, x, y, width, height);
    }

    /// Re-render what changed since the last call into the internal RGBA8
    /// frame. Returns the dirty rect `[x, y, w, h]` in frame pixels, or an
    /// empty array when nothing changed. Read pixels via
    /// `frame_ptr`/`frame_len`.
    pub fn render_frame(&mut self) -> Result<Vec<u32>, JsError> {
        let Some(clip) = self.inner.present_into(&mut self.frame).map_err(to_js)? else {
            return Ok(Vec::new());
        };
        Ok(vec![clip.x0, clip.y0, clip.x1 - clip.x0, clip.y1 - clip.y0])
    }

    pub fn frame_ptr(&self) -> *const u8 {
        self.frame.as_ptr()
    }

    pub fn frame_len(&self) -> usize {
        self.frame.len()
    }

    /// The document as JSON — what a `.chitra` manifest holds, its
    /// pictures' bytes and its faces left out — for a mirror drawn
    /// elsewhere (the desktop shell's GPU presenter). Pictures travel by
    /// [`resource_rgba`](Self::resource_rgba), faces by
    /// [`font_file`](Self::font_file), each once.
    pub fn document_json(&self) -> String {
        serde_json::to_string(self.inner.document()).unwrap_or_default()
    }

    /// A picture's straight sRGB bytes by its content id; empty when the
    /// document holds no picture by that id.
    pub fn resource_rgba(&self, id: &str) -> Vec<u8> {
        self.inner
            .document()
            .resource(id)
            .map(|r| r.rgba8.to_vec())
            .unwrap_or_default()
    }

    /// A picture's `[width, height]` by its content id; empty when there
    /// is none.
    pub fn resource_size(&self, id: &str) -> Vec<u32> {
        self.inner
            .document()
            .resource(id)
            .map(|r| vec![r.width, r.height])
            .unwrap_or_default()
    }

    /// What a text block's own words are set in, for the box typed in over
    /// them (`text::words_face`): `[face, own, em, lean, wider, step,
    /// left, right]` in JSON, the last two the room at its sides,
    /// and nothing where the layer is no text.
    pub fn words_face(&self, id: f64) -> String {
        let id = NodeId(id as u64);
        let Some(chitrakar_doc::NodeKind::Text(spec)) =
            self.inner.document().node(id).ok().map(|n| &n.kind)
        else {
            return String::new();
        };
        let f = chitrakar_render::text::words_face(spec);
        let (left, right) = f.room;
        serde_json::to_string(&(f.face, f.own, f.em, f.lean, f.wider, f.step, left, right))
            .unwrap_or_default()
    }

    /// The file behind a face registered by name; empty for one that is
    /// not (the bundled face every build has is not handed over).
    pub fn font_file(&self, name: &str) -> Vec<u8> {
        chitrakar_render::text::font_bytes(name)
            .map(<[u8]>::to_vec)
            .unwrap_or_default()
    }

    /// Layers panel data: JSON array of `LayerInfo`, topmost first.
    pub fn layers_json(&self) -> String {
        serde_json::to_string(&self.inner.layers()).unwrap_or_else(|_| "[]".into())
    }

    /// The layers sharing a fill colour, a stroke colour or a kind with
    /// `id` (`what` is "fill", "stroke" or "kind"), topmost first, left
    /// out where they could not be clicked.
    pub fn alike(&self, id: f64, what: &str) -> Result<Vec<f64>, JsError> {
        Ok(self
            .inner
            .alike(id as u64, what)
            .map_err(to_js)?
            .into_iter()
            .map(|i| i as f64)
            .collect())
    }

    /// History labels as JSON `{past: [...oldest first], future: [...next
    /// redo first]}`.
    pub fn history_json(&self) -> String {
        let (past, future) = self.inner.history_labels();
        serde_json::to_string(&serde_json::json!({ "past": past, "future": future }))
            .unwrap_or_else(|_| "{}".into())
    }

    /// Move through history: negative undoes, positive redoes.
    pub fn jump(&mut self, delta: i32) -> Result<(), JsError> {
        self.inner.jump(delta).map_err(to_js)
    }

    /// Group same-parent nodes (one undo step); returns the group id.
    pub fn group_nodes(&mut self, ids: Vec<f64>, name: &str) -> Result<f64, JsError> {
        let ids: Vec<NodeId> = ids.into_iter().map(|i| NodeId(i as u64)).collect();
        self.inner
            .group_nodes(&ids, name)
            .map(|id| id.0 as f64)
            .map_err(to_js)
    }

    /// Line up or space out several layers (see `Session::align_nodes`).
    pub fn align_nodes(&mut self, ids: Vec<f64>, mode: &str) -> Result<(), JsError> {
        let ids: Vec<NodeId> = ids.into_iter().map(|i| NodeId(i as u64)).collect();
        self.inner.align_nodes(&ids, mode).map_err(to_js)
    }

    /// The same against a chosen box (see `Session::align_nodes_to`):
    /// `to` is "selection", "page" or "key", and `key` the key layer's id
    /// when it is the key.
    pub fn align_nodes_to(
        &mut self,
        ids: Vec<f64>,
        mode: &str,
        to: &str,
        key: f64,
    ) -> Result<(), JsError> {
        let ids: Vec<NodeId> = ids.into_iter().map(|i| NodeId(i as u64)).collect();
        let to = match to {
            "page" => crate::AlignTo::Page,
            "key" if key >= 0.0 => crate::AlignTo::Key(NodeId(key as u64)),
            _ => crate::AlignTo::Selection,
        };
        self.inner.align_nodes_to(&ids, mode, to).map_err(to_js)
    }

    /// The colour the page shows at a document point, as four bytes of
    /// straight sRGB with alpha; empty off the page.
    pub fn color_at(&self, x: f32, y: f32) -> Vec<u8> {
        self.inner
            .color_at(x, y)
            .map(|c| c.to_vec())
            .unwrap_or_default()
    }

    /// Bring an SVG in as a group of shape layers (see
    /// `Session::place_svg`). Returns the group's id.
    pub fn place_svg(&mut self, bytes: &[u8], name: &str) -> Result<f64, JsError> {
        self.inner
            .place_svg(bytes, name)
            .map(|id| id.0 as f64)
            .map_err(to_js)
    }

    /// Set a text block along a shape layer's outline (see
    /// `Session::text_along`).
    pub fn text_along(&mut self, text: f64, shape: f64) -> Result<(), JsError> {
        self.inner
            .text_along(NodeId(text as u64), NodeId(shape as u64))
            .map_err(to_js)
    }

    /// Text along a path to its other side (see `Session::turn_along`).
    pub fn turn_along(&mut self, text: f64) -> Result<(), JsError> {
        self.inner.turn_along(NodeId(text as u64)).map_err(to_js)
    }

    /// A small square picture of one layer on its own: RGBA8, `size`
    /// across. Empty when the layer has no picture of its own.
    pub fn thumbnail(&self, id: f64, size: u32) -> Vec<u8> {
        self.inner
            .thumbnail(NodeId(id as u64), size)
            .unwrap_or_default()
    }

    /// A small square picture of a layer's mask, fitted the way the
    /// layer's own picture is. Empty when there is no mask.
    pub fn mask_thumbnail(&self, id: f64, size: u32) -> Vec<u8> {
        self.inner
            .mask_thumbnail(NodeId(id as u64), size)
            .unwrap_or_default()
    }

    /// Add an empty layer to paint on at the top of the document.
    /// Returns its id.
    pub fn add_paint_layer(&mut self, name: &str) -> Result<f64, JsError> {
        self.inner
            .add_paint_layer(name)
            .map(|id| id.0 as f64)
            .map_err(to_js)
    }

    /// The same, into the frame the stroke begins in at (x, y), if any, and
    /// just above the layer `above` when one is given.
    pub fn add_paint_layer_at(
        &mut self,
        name: &str,
        x: f32,
        y: f32,
        above: Option<f64>,
    ) -> Result<f64, JsError> {
        self.inner
            .add_paint_layer_above(name, x, y, above.map(|id| NodeId(id as u64)))
            .map(|id| id.0 as f64)
            .map_err(to_js)
    }

    /// The heal or clone layer there is already for a stroke at a point,
    /// with the clone layer `picked` picked.
    pub fn clone_layer_for(&self, x: f32, y: f32, picked: f64) -> Option<f64> {
        self.inner
            .clone_layer_for(x, y, NodeId(picked as u64))
            .map(|id| id.0 as f64)
    }

    /// A clone layer for a stroke begun at (x, y) and taking from
    /// (`from_x`, `from_y`): held to the photograph there, or in the frame.
    pub fn add_clone_layer_at(
        &mut self,
        name: &str,
        x: f32,
        y: f32,
        above: Option<f64>,
        from_x: f32,
        from_y: f32,
    ) -> Result<f64, JsError> {
        self.inner
            .add_clone_layer_above(
                name,
                x,
                y,
                above.map(|id| NodeId(id as u64)),
                Some((from_x, from_y)),
            )
            .map(|id| id.0 as f64)
            .map_err(to_js)
    }

    /// Put a frame on the page at (x, y), `width`×`height` in document
    /// units, with `background` an authored colour as JSON (or empty for
    /// a frame with no ground of its own). Returns its id.
    pub fn add_artboard(
        &mut self,
        name: &str,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        background: &str,
    ) -> Result<f64, JsError> {
        let color = if background.is_empty() {
            None
        } else {
            Some(from_page(background).map_err(|e| JsError::new(&e))?)
        };
        self.inner
            .add_artboard(name, x, y, width, height, color)
            .map(|id| id.0 as f64)
            .map_err(to_js)
    }

    /// How the page's tones are spread: 4 × 256 counts (red, green,
    /// blue, luminance) in the display encoding. A layer id asks for
    /// what that layer sees — everything under it — rather than for the
    /// finished page; pass -1 for the page itself.
    pub fn histogram(&self, below: f64) -> Result<Vec<u32>, JsError> {
        let below = (below >= 0.0).then(|| NodeId(below as u64));
        self.inner.histogram(below).map_err(to_js)
    }

    /// Where the picture's tones start and stop, as the two input points
    /// levels wants, in the linear light it works in. A layer id asks
    /// about what that layer sees; pass -1 for the page itself.
    pub fn auto_levels(&self, below: f64) -> Result<Vec<f32>, JsError> {
        let below = (below >= 0.0).then(|| NodeId(below as u64));
        self.inner
            .auto_levels(below)
            .map(|p| p.to_vec())
            .map_err(to_js)
    }

    /// Where each channel's own tones start and stop — six numbers, two
    /// to a channel in red, green, blue order, in the display encoding a
    /// curve is drawn in. Pass -1 for the page itself.
    pub fn auto_color(&self, below: f64) -> Result<Vec<f32>, JsError> {
        let below = (below >= 0.0).then(|| NodeId(below as u64));
        self.inner
            .auto_color(below)
            .map(|ends| ends.iter().flatten().copied().collect())
            .map_err(to_js)
    }

    /// The offset that stands text at the start, middle or end of its path.
    pub fn along_start(&self, id: f64, to: f32) -> Option<f32> {
        self.inner.along_start(NodeId(id as u64), to)
    }

    /// The temperature and tint that would make the colour at a document
    /// point neutral, read from what the layer is given rather than from
    /// the finished page. Pass -1 for the page itself. Empty where there
    /// is nothing to balance.
    pub fn neutral_balance(&self, below: f64, x: f32, y: f32) -> Result<Vec<f32>, JsError> {
        let below = (below >= 0.0).then(|| NodeId(below as u64));
        self.inner
            .neutral_balance(below, x, y)
            .map(|p| p.map(|v| v.to_vec()).unwrap_or_default())
            .map_err(to_js)
    }

    /// The frame under a document point, or -1 where there is none.
    pub fn frame_at(&self, x: f32, y: f32) -> f64 {
        self.inner.frame_at(x, y).map_or(-1.0, |id| id.0 as f64)
    }

    /// The frame under a point looking through the layers `passing`
    /// (those being put down there), or -1.
    pub fn frame_under(&self, x: f32, y: f32, passing: &[f64]) -> f64 {
        let passing: Vec<NodeId> = passing.iter().map(|&id| NodeId(id as u64)).collect();
        self.inner
            .frame_under(x, y, &passing)
            .map_or(-1.0, |id| id.0 as f64)
    }

    /// A document point in the coordinates layers inside `id` use.
    /// Empty when that space has collapsed.
    pub fn point_inside(&self, id: f64, x: f32, y: f32) -> Vec<f32> {
        self.inner
            .point_inside(NodeId(id as u64), x, y)
            .map(|p| p.to_vec())
            .unwrap_or_default()
    }

    /// How many layers a group or frame holds.
    pub fn child_count(&self, id: f64) -> usize {
        self.inner.child_count(NodeId(id as u64))
    }

    /// Move a layer to a new parent and slot, keeping it where it is on
    /// the page (see `Session::reparent`).
    pub fn reparent(&mut self, id: f64, parent: f64, index: usize) -> Result<(), JsError> {
        self.inner
            .reparent(NodeId(id as u64), NodeId(parent as u64), index)
            .map_err(to_js)
    }

    /// Move several layers into one place, in one step (see
    /// `Session::reparent_all`).
    pub fn reparent_all(
        &mut self,
        ids: Vec<f64>,
        parent: f64,
        index: usize,
    ) -> Result<(), JsError> {
        let ids: Vec<NodeId> = ids.into_iter().map(|id| NodeId(id as u64)).collect();
        self.inner
            .reparent_all(&ids, NodeId(parent as u64), index)
            .map_err(to_js)
    }

    /// Put a live copy of a layer beside it (see
    /// `Session::make_instance`). Returns the copy's id.
    pub fn make_instance(&mut self, of: f64) -> Result<f64, JsError> {
        self.inner
            .make_instance(NodeId(of as u64))
            .map(|id| id.0 as f64)
            .map_err(to_js)
    }

    /// Give a copy a layer of its own in place of the original's `index`
    /// (see `Session::override_child`). Returns the copy's own layer.
    pub fn override_child(&mut self, instance: f64, index: usize) -> Result<f64, JsError> {
        self.inner
            .override_child(NodeId(instance as u64), index)
            .map(|id| id.0 as f64)
            .map_err(to_js)
    }

    /// Take that stand-in away, so the copy follows the original there.
    pub fn clear_override(&mut self, instance: f64, index: usize) -> Result<(), JsError> {
        self.inner
            .clear_override(NodeId(instance as u64), index)
            .map_err(to_js)
    }

    /// Whether a copy's own layers are set aside, its original drawn as a
    /// whole (`Session::stand_ins_set_aside`).
    pub fn stand_ins_set_aside(&self, instance: f64) -> bool {
        self.inner.stand_ins_set_aside(NodeId(instance as u64))
    }

    /// The original's layers a copy could stand in for, as JSON: an
    /// array of `{name, own}`, `own` saying whether it already does.
    pub fn overridable_json(&self, instance: f64) -> String {
        let rows: Vec<_> = self
            .inner
            .overridable(NodeId(instance as u64))
            .into_iter()
            .map(|(name, own)| serde_json::json!({ "name": name, "own": own }))
            .collect();
        serde_json::to_string(&rows).unwrap_or_else(|_| "[]".into())
    }

    /// `Session::resized`: the command giving a shape the size a stretch
    /// would, as JSON; none where it is to be stretched.
    pub fn resized(
        &self,
        id: f64,
        transform_json: &str,
        bordered: bool,
    ) -> Result<Option<String>, JsError> {
        let transform = from_page(transform_json).map_err(|e| JsError::new(&e))?;
        let cmd = self.inner.resized(NodeId(id as u64), transform, bordered);
        cmd.map(|c| serde_json::to_string(&c).map_err(|e| JsError::new(&e.to_string())))
            .transpose()
    }

    /// The command that gives a frame a new size and moves what is in it
    /// by how each layer is pinned, as JSON — apply it with `preview`
    /// while a corner is being dragged and with `apply` when it is let
    /// go, so the whole drag is one entry. `dx`/`dy` shift the frame's
    /// own origin, in its coordinates before the resize.
    pub fn artboard_resize(
        &self,
        id: f64,
        width: f32,
        height: f32,
        dx: f32,
        dy: f32,
    ) -> Result<String, JsError> {
        self.inner
            .artboard_resize(NodeId(id as u64), width, height, dx, dy)
            .map_err(to_js)
    }

    /// A picture's corners as eight numbers, top left round to bottom
    /// left, then 1 if any has been moved off its rectangle and 0 if
    /// not; empty for a layer that is not a picture.
    pub fn raster_corners(&self, id: f64) -> Vec<f32> {
        match self.inner.raster_corners(NodeId(id as u64)) {
            Some((q, moved)) => {
                let mut out: Vec<f32> = q.iter().flatten().copied().collect();
                out.push(if moved { 1.0 } else { 0.0 });
                out
            }
            None => Vec::new(),
        }
    }

    /// The command putting a picture's corners at `corners` (eight
    /// numbers, top left round to bottom left), or back on its rectangle
    /// when it is empty — refused for four points that make no convex
    /// quad.
    pub fn corners_command(&self, id: f64, corners: Vec<f32>) -> Result<String, JsError> {
        let quad = match corners.as_slice() {
            [] => None,
            [a, b, c, d, e, f, g, h] => Some([[*a, *b], [*c, *d], [*e, *f], [*g, *h]]),
            _ => return Err(JsError::new("a picture has four corners")),
        };
        self.inner
            .corners_command(NodeId(id as u64), quad)
            .map_err(to_js)
    }

    /// Whether a layer exports as a frame: a frame, or a live copy of
    /// one (`chitrakar_render::frame_size`).
    pub fn is_frame(&self, id: f64) -> bool {
        chitrakar_render::frame_size(self.inner.document(), NodeId(id as u64)).is_some()
    }

    /// A frame's contents as a PNG, at the size it shows on the page
    /// times `scale`.
    pub fn export_artboard_png(&self, id: f64, scale: f32) -> Result<Vec<u8>, JsError> {
        self.inner
            .artboard_png(NodeId(id as u64), scale)
            .map_err(to_js)
    }

    /// Start a brush stroke on a paint layer. The point and the radius
    /// are in document units; `color` is an authored colour as JSON, the
    /// way a command carries one. The stroke previews as it is drawn and
    /// becomes one entry in history at `commit_preview`.
    #[allow(clippy::too_many_arguments)]
    pub fn paint_begin(
        &mut self,
        layer: f64,
        x: f32,
        y: f32,
        radius: f32,
        color: &str,
        softness: f32,
        erase: bool,
        on_mask: bool,
    ) -> Result<(), JsError> {
        let color = from_page(color).map_err(|e| JsError::new(&format!("colour: {e}")))?;
        self.inner
            .paint_begin(
                NodeId(layer as u64),
                x,
                y,
                radius,
                color,
                softness,
                erase,
                on_mask,
            )
            .map_err(to_js)
    }

    /// Give a layer a mask a brush can work on, when it has not got one.
    /// False when a mask of another kind is already there.
    pub fn ensure_painted_mask(&mut self, id: f64) -> Result<bool, JsError> {
        self.inner
            .ensure_painted_mask(NodeId(id as u64))
            .map_err(to_js)
    }

    /// A mask that shows none of a layer until it is brushed in
    /// (`Session::hide_for_brush`).
    pub fn hide_for_brush(&mut self, id: f64) -> Result<(), JsError> {
        self.inner.hide_for_brush(NodeId(id as u64)).map_err(to_js)
    }

    /// Put a new anchor on a path at the point nearest a document point,
    /// splitting the segment it lands on. Returns its index.
    pub fn insert_anchor(
        &mut self,
        id: f64,
        x: f32,
        y: f32,
        within: f32,
    ) -> Result<usize, JsError> {
        self.inner
            .insert_anchor(NodeId(id as u64), x, y, within)
            .map_err(to_js)
    }

    /// Scale the page by `factor`, the same both ways, and everything on
    /// it with it.
    pub fn scale_canvas(&mut self, factor: f32) -> Result<(), JsError> {
        self.inner.scale_canvas(factor).map_err(to_js)
    }

    /// The page resampled and its resolution set, as one step.
    pub fn resample(&mut self, factor: f32, dpi: f32) -> Result<(), JsError> {
        self.inner.resample(factor, dpi).map_err(to_js)
    }

    /// Make a rectangle or an ellipse a path, so its anchors can be taken
    /// hold of. `false` when it already was one.
    pub fn as_path(&mut self, id: f64) -> Result<bool, JsError> {
        self.inner.as_path(NodeId(id as u64)).map_err(to_js)
    }

    /// Take an anchor off a path.
    pub fn remove_anchor(&mut self, id: f64, index: usize) -> Result<(), JsError> {
        self.inner
            .remove_anchor(NodeId(id as u64), index)
            .map_err(to_js)
    }

    /// Add an empty layer to clone onto at the top of the document.
    /// Returns its id.
    pub fn add_clone_layer(&mut self, name: &str) -> Result<f64, JsError> {
        self.inner
            .add_clone_layer(name)
            .map(|id| id.0 as f64)
            .map_err(to_js)
    }

    /// Where the stroke being drawn reads from, in document units, and
    /// whether it heals rather than clones.
    pub fn paint_source(&mut self, dx: f32, dy: f32, heal: bool) -> Result<(), JsError> {
        self.inner.paint_source(dx, dy, heal).map_err(to_js)
    }

    /// How much of itself the stroke being drawn lays or takes off, 0..1.
    pub fn paint_opacity(&mut self, opacity: f32) -> Result<(), JsError> {
        self.inner.paint_opacity(opacity).map_err(to_js)
    }

    /// Carry the stroke being drawn on to another point.
    pub fn paint_extend(&mut self, x: f32, y: f32, radius: f32) -> Result<(), JsError> {
        self.inner.paint_extend(x, y, radius).map_err(to_js)
    }

    /// Whether a brush stroke is being drawn.
    pub fn is_painting(&self) -> bool {
        self.inner.is_painting()
    }

    /// A layer's look without its shape, as JSON: what it is painted
    /// with, what hangs off it, and how it sits on what is under it.
    pub fn copy_style(&self, id: f64) -> Result<String, JsError> {
        self.inner.copy_style(NodeId(id as u64)).map_err(to_js)
    }

    /// Give that look to every layer named, in one undo step.
    pub fn paste_style(&mut self, json: &str, ids: Vec<f64>) -> Result<(), JsError> {
        let ids: Vec<NodeId> = ids.into_iter().map(|i| NodeId(i as u64)).collect();
        self.inner.paste_style(json, &ids).map_err(to_js)
    }

    /// Set the opacity of several layers as one undo step.
    pub fn set_opacity_of(&mut self, ids: Vec<f64>, opacity: f32) -> Result<(), JsError> {
        let ids: Vec<NodeId> = ids.into_iter().map(|i| NodeId(i as u64)).collect();
        self.inner.set_opacity_of(&ids, opacity).map_err(to_js)
    }

    /// Set the blend mode of several layers as one undo step; `blend` is
    /// the mode's name, as the document spells it.
    pub fn set_blend_of(&mut self, ids: Vec<f64>, blend: &str) -> Result<(), JsError> {
        let blend = serde_json::from_str(&format!("\"{blend}\""))
            .map_err(|e| JsError::new(&e.to_string()))?;
        let ids: Vec<NodeId> = ids.into_iter().map(|i| NodeId(i as u64)).collect();
        self.inner.set_blend_of(&ids, blend).map_err(to_js)
    }

    /// Mirror layers about their shared box, left for right when
    /// `horizontal`, else top for bottom (see `Session::flip_nodes`).
    pub fn flip_nodes(&mut self, ids: Vec<f64>, horizontal: bool) -> Result<(), JsError> {
        let ids: Vec<NodeId> = ids.into_iter().map(|i| NodeId(i as u64)).collect();
        self.inner.flip_nodes(&ids, horizontal).map_err(to_js)
    }

    /// Combine shape layers into one compound path. `op` is one of
    /// "union", "intersect", "subtract" or "exclude". Returns the new
    /// layer's id.
    /// Turn a text layer into a group of shapes, one per letter; the
    /// group's id.
    pub fn text_to_outlines(&mut self, id: f64) -> Result<f64, JsError> {
        self.inner
            .text_to_outlines(NodeId(id as u64))
            .map(|n| n.0 as f64)
            .map_err(to_js)
    }

    /// Say a path's outline in as few anchors as stay within
    /// `tolerance` page pixels of it; `[before, after]`, the anchors
    /// there were and are.
    pub fn simplify_path(&mut self, id: f64, tolerance: f32) -> Result<Vec<f64>, JsError> {
        let (before, after) = self
            .inner
            .simplify_path(NodeId(id as u64), tolerance)
            .map_err(to_js)?;
        Ok(vec![before as f64, after as f64])
    }

    /// A copy of a shape with its outline moved `by` outward (inward
    /// below zero), put just above it; the new layer's id.
    pub fn offset_path(&mut self, id: f64, by: f32) -> Result<f64, JsError> {
        self.inner
            .offset_path(NodeId(id as u64), by)
            .map(|n| n.0 as f64)
            .map_err(to_js)
    }

    /// A picture traced into flat shapes in `colors` colours, each
    /// outline within `tolerance` pixels, in a group just above it; the
    /// group's id.
    pub fn trace_picture(&mut self, id: f64, colors: u32, tolerance: f32) -> Result<f64, JsError> {
        self.inner
            .trace_picture(NodeId(id as u64), colors, tolerance)
            .map(|n| n.0 as f64)
            .map_err(to_js)
    }

    /// What tracing a picture would lay down, drawn on its own as a PNG
    /// at most `side` pixels long; the document is not touched.
    pub fn trace_preview(
        &self,
        id: f64,
        colors: u32,
        tolerance: f32,
        side: u32,
    ) -> Result<Vec<u8>, JsError> {
        self.inner
            .trace_preview(NodeId(id as u64), colors, tolerance, side)
            .map_err(to_js)
    }

    /// `steps` shapes between two, in a group just above the lower; the
    /// group's id.
    pub fn blend_shapes(&mut self, a: f64, b: f64, steps: u32) -> Result<f64, JsError> {
        self.inner
            .blend_shapes(NodeId(a as u64), NodeId(b as u64), steps)
            .map(|n| n.0 as f64)
            .map_err(to_js)
    }

    /// Step and repeat: `copies` copies of the layers, each a step on —
    /// moved `dx`, `dy`, turned `degrees` about a pivot `px`, `py` from
    /// their middle, scaled by `scale` — as one step; every copy's id.
    #[allow(clippy::too_many_arguments)]
    pub fn repeat_nodes(
        &mut self,
        ids: &[f64],
        copies: u32,
        dx: f32,
        dy: f32,
        degrees: f32,
        scale: f32,
        px: f32,
        py: f32,
    ) -> Result<Vec<f64>, JsError> {
        let ids: Vec<NodeId> = ids.iter().map(|i| NodeId(*i as u64)).collect();
        self.inner
            .repeat_nodes(&ids, copies, dx, dy, degrees, scale, [px, py])
            .map(|v| v.into_iter().map(|n| n.0 as f64).collect())
            .map_err(to_js)
    }

    /// Cut a path at an anchor: a closed one opens there, an open one is
    /// cut in two. The ids of the layers the path is now.
    pub fn split_path(&mut self, id: f64, index: usize) -> Result<Vec<f64>, JsError> {
        self.inner
            .split_path(NodeId(id as u64), index)
            .map(|v| v.into_iter().map(|n| n.0 as f64).collect())
            .map_err(to_js)
    }

    /// The scissors: cut a path where a page point lies on its outline,
    /// within `within`, as one step; the ids of the layers it is now.
    pub fn cut_path_at(
        &mut self,
        id: f64,
        x: f32,
        y: f32,
        within: f32,
    ) -> Result<Vec<f64>, JsError> {
        self.inner
            .cut_path_at(NodeId(id as u64), x, y, within)
            .map(|v| v.into_iter().map(|n| n.0 as f64).collect())
            .map_err(to_js)
    }

    /// Join two open paths at their nearest ends, or close one joined
    /// to itself; the joined layer's id.
    pub fn join_paths(&mut self, a: f64, b: f64) -> Result<f64, JsError> {
        self.inner
            .join_paths(NodeId(a as u64), NodeId(b as u64))
            .map(|n| n.0 as f64)
            .map_err(to_js)
    }

    /// Turn a shape's stroke into a shape of its own; the id of the
    /// layer that took its place (a group of fill and outline when the
    /// shape had a fill).
    pub fn outline_stroke(&mut self, id: f64) -> Result<f64, JsError> {
        self.inner
            .outline_stroke(NodeId(id as u64))
            .map(|n| n.0 as f64)
            .map_err(to_js)
    }

    /// Whether merging ("merge"), combining ("combine") or joining
    /// ("join") these is refused, or does nothing: nothing to ask about
    /// first.
    /// `Session::sources_cut`.
    pub fn sources_cut(&mut self) -> Vec<f64> {
        self.inner
            .sources_cut()
            .iter()
            .map(|i| i.0 as f64)
            .collect()
    }

    /// `Session::healed_photograph`.
    pub fn healed_photograph(&self, id: f64) -> Option<f64> {
        let found = self.inner.healed_photograph(NodeId(id as u64))?;
        Some(found.0 as f64)
    }

    /// `Session::region_cuts`.
    pub fn region_cuts(&self, id: f64) -> bool {
        self.inner.region_cuts(NodeId(id as u64))
    }

    /// `Session::region_over`.
    pub fn region_over(&self, id: f64) -> bool {
        self.inner.region_over(NodeId(id as u64))
    }

    /// `Session::float_region`.
    pub fn float_region(&mut self, id: f64) -> Result<Vec<f64>, JsError> {
        self.inner
            .float_region(NodeId(id as u64))
            .map(|v| v.into_iter().map(|n| n.0 as f64).collect())
            .map_err(to_js)
    }

    /// `Session::duplicate_region`.
    pub fn duplicate_region(&mut self, id: f64) -> Result<Vec<f64>, JsError> {
        self.inner
            .duplicate_region(NodeId(id as u64))
            .map(|v| v.into_iter().map(|n| n.0 as f64).collect())
            .map_err(to_js)
    }

    /// `Session::mask_shows_at`.
    pub fn mask_shows_at(&self, id: f64, x: f32, y: f32) -> f32 {
        self.inner.mask_shows_at(NodeId(id as u64), x, y)
    }

    /// One more page after the one `after` is or is on; its frame.
    pub fn add_page(&mut self, after: Option<f64>) -> Result<f64, JsError> {
        self.inner
            .add_page(after.map(|id| NodeId(id as u64)))
            .map(|id| id.0 as f64)
            .map_err(to_js)
    }

    /// Pages made again; nothing where they are not pages all of them.
    pub fn copy_pages(&mut self, ids: Vec<f64>) -> Result<Vec<f64>, JsError> {
        self.inner
            .copy_pages(&node_ids(ids))
            .map(|made| {
                made.unwrap_or_default()
                    .iter()
                    .map(|id| id.0 as f64)
                    .collect()
            })
            .map_err(to_js)
    }

    /// Pasted pages stood after a page; whether they were pages.
    pub fn place_pages(&mut self, ids: Vec<f64>, after: Option<f64>) -> Result<bool, JsError> {
        self.inner
            .place_pages(&node_ids(ids), after.map(|id| NodeId(id as u64)))
            .map_err(to_js)
    }

    pub fn move_page(&mut self, id: f64, later: bool) -> Result<bool, JsError> {
        self.inner
            .move_page(NodeId(id as u64), later)
            .map_err(to_js)
    }

    /// Select and Mask (`matting.rs`): what is picked, or the mask of `id`,
    /// taken up. `id` below nought is no layer. What is told of it, as JSON.
    pub fn matte_begin(&mut self, id: f64) -> Result<String, JsError> {
        let id = (id >= 0.0).then_some(NodeId(id as u64));
        let info = self.inner.matte_begin(id).map_err(to_js)?;
        Ok(serde_json::to_string(&info)?)
    }

    /// A stroke of the window's brush: "edge", "edge-back", "keep" or "drop".
    pub fn matte_press(&mut self, brush: &str, x: f32, y: f32, radius: f32) {
        if let Some(brush) = crate::matting::MatteBrush::named(brush) {
            self.inner.matte_press(brush, [x, y], radius);
        }
    }

    pub fn matte_drag(&mut self, x: f32, y: f32) {
        self.inner.matte_drag([x, y]);
    }

    pub fn matte_undo(&mut self) -> bool {
        self.inner.matte_undo()
    }

    pub fn matte_redo(&mut self) -> bool {
        self.inner.matte_redo()
    }

    pub fn matte_strokes(&self) -> Vec<u32> {
        self.inner.matte_strokes().map(|n| n as u32).to_vec()
    }

    /// The window's view of it, as straight RGBA `w` by `h`.
    #[allow(clippy::too_many_arguments)]
    pub fn matte_view(
        &mut self,
        edge: &str,
        show: &str,
        full: f32,
        first: bool,
        band: bool,
        zoom: f32,
        x: f32,
        y: f32,
        w: u32,
        h: u32,
    ) -> Result<Vec<u8>, JsError> {
        let edge = serde_json::from_str(edge)?;
        let view = crate::matting::MatteView {
            zoom,
            origin: [x, y],
            size: [w, h],
        };
        self.inner
            .matte_view(edge, show, full, (first, band), view)
            .map_err(to_js)
    }

    /// It among the other layers, as a preview of the part in view.
    #[allow(clippy::too_many_arguments)]
    pub fn matte_try(
        &mut self,
        edge: &str,
        zoom: f32,
        x: f32,
        y: f32,
        w: u32,
        h: u32,
    ) -> Result<(), JsError> {
        let edge = serde_json::from_str(edge)?;
        let view = crate::matting::MatteView {
            zoom,
            origin: [x, y],
            size: [w, h],
        };
        self.inner.matte_try(edge, view).map_err(to_js)
    }

    /// Handed back as a "selection", a "mask" or a "layer": the layer it is
    /// on, or -1.
    pub fn matte_finish(&mut self, edge: &str, to: &str) -> Result<f64, JsError> {
        let edge = serde_json::from_str(edge)?;
        let on = self.inner.matte_finish(edge, to).map_err(to_js)?;
        Ok(on.map_or(-1.0, |id| id.0 as f64))
    }

    pub fn matte_end(&mut self) {
        self.inner.matte_end();
    }

    pub fn crop_page(&mut self, id: f64, dx: f32, dy: f32, w: f32, h: f32) -> Result<(), JsError> {
        self.inner
            .crop_page(NodeId(id as u64), [dx, dy], [w, h])
            .map_err(to_js)
    }

    pub fn number_pages(&mut self) -> Result<bool, JsError> {
        self.inner.number_pages().map_err(to_js)
    }

    pub fn pages_in_order(&self) -> Vec<f64> {
        self.inner
            .pages_in_order()
            .iter()
            .map(|id| id.0 as f64)
            .collect()
    }

    pub fn pages_laid(&self) -> Vec<f64> {
        self.inner
            .pages_laid()
            .iter()
            .map(|id| id.0 as f64)
            .collect()
    }

    pub fn settle_pages(&mut self, order: Vec<f64>) -> Result<bool, JsError> {
        self.inner.settle_pages(&node_ids(order)).map_err(to_js)
    }

    pub fn settle_rows(&mut self, was: Vec<f64>) -> Result<bool, JsError> {
        self.inner.settle_rows(&node_ids(was)).map_err(to_js)
    }

    /// `Session::mask_near`: 1 where it hides, and 2 more where it shows.
    pub fn mask_near(&self, id: f64, x: f32, y: f32, r: f32) -> u8 {
        let (hides, shows) = self.inner.mask_near(NodeId(id as u64), x, y, r);
        u8::from(hides) + 2 * u8::from(shows)
    }

    /// The heal being drawn, taken from one place for all of its stroke.
    pub fn heal_settled(&mut self) -> Result<bool, JsError> {
        self.inner.heal_settled().map_err(to_js)
    }

    /// What gives texts drawn larger or smaller whole the size they are
    /// drawn at, as JSON, or nothing.
    pub fn text_sized(&self, ids: Vec<f64>) -> Option<String> {
        let ids: Vec<NodeId> = ids.into_iter().map(|id| NodeId(id as u64)).collect();
        self.inner
            .text_sized(&ids)
            .and_then(|cmd| serde_json::to_string(&cmd).ok())
    }

    /// `Session::heal_from`: across and down, or nothing.
    pub fn heal_from(&self, x: f32, y: f32, r: f32) -> Vec<f32> {
        self.inner
            .heal_from(x, y, r)
            .map(|v| v.to_vec())
            .unwrap_or_default()
    }

    /// `Session::letters_missing`.
    pub fn letters_missing(&self, id: f64) -> String {
        self.inner.letters_missing(NodeId(id as u64))
    }

    /// `Session::export_lacks`, as JSON: `{unread, boxes}`.
    pub fn export_lacks(&self) -> String {
        let (unread, boxes) = self.inner.export_lacks();
        serde_json::json!({ "unread": unread, "boxes": boxes, "coarse": self.inner.coarse_pictures() })
            .to_string()
    }

    /// `Session::works_on_unpicked`, as JSON: `{works, under}`.
    pub fn works_on_unpicked(&self, ids: Vec<f64>) -> String {
        let ids: Vec<NodeId> = ids.into_iter().map(|i| NodeId(i as u64)).collect();
        let (works, under) = self.inner.works_on_unpicked(&ids);
        serde_json::json!({ "works": works, "under": under }).to_string()
    }

    pub fn takes_none(&self, doing: &str, ids: Vec<f64>) -> bool {
        let ids: Vec<NodeId> = ids.into_iter().map(|i| NodeId(i as u64)).collect();
        self.inner.takes_none(doing, &ids)
    }

    /// Whether the last merge changed the page, a blend in it having worked
    /// on more than was merged.
    pub fn merge_moved(&self) -> bool {
        self.inner.merge_moved()
    }

    /// Whether the last merge lost light brighter than white.
    pub fn merge_dimmed(&self) -> bool {
        self.inner.merge_dimmed()
    }

    /// Draw the picked layers into one picture that takes their place;
    /// the picture's id.
    pub fn merge_layers(&mut self, ids: Vec<f64>) -> Result<f64, JsError> {
        let ids: Vec<NodeId> = ids.into_iter().map(|i| NodeId(i as u64)).collect();
        self.inner
            .merge_layers(&ids)
            .map(|n| n.0 as f64)
            .map_err(to_js)
    }

    /// `Session::divide_nodes`.
    pub fn divide_nodes(&mut self, ids: Vec<f64>) -> Result<Vec<f64>, JsError> {
        let ids: Vec<NodeId> = ids.into_iter().map(|i| NodeId(i as u64)).collect();
        self.inner
            .divide_nodes(&ids)
            .map(|v| v.into_iter().map(|n| n.0 as f64).collect())
            .map_err(to_js)
    }

    /// `Session::mirror_copies`.
    pub fn mirror_copies(&mut self, ids: Vec<f64>, horizontal: bool) -> Result<Vec<f64>, JsError> {
        let ids: Vec<NodeId> = ids.into_iter().map(|i| NodeId(i as u64)).collect();
        self.inner
            .mirror_copies(&ids, horizontal)
            .map(|v| v.into_iter().map(|n| n.0 as f64).collect())
            .map_err(to_js)
    }

    pub fn boolean_nodes(&mut self, ids: Vec<f64>, op: &str) -> Result<f64, JsError> {
        let ids: Vec<NodeId> = ids.into_iter().map(|i| NodeId(i as u64)).collect();
        self.inner
            .boolean_nodes(&ids, op)
            .map(|id| id.0 as f64)
            .map_err(to_js)
    }

    /// Pick a region out of the page: a box, an ellipse or a freehand
    /// outline, in page coordinates.
    ///
    /// `how` is "replace", or one of "union", "subtract", "intersect"
    /// and "exclude" — the same names the shape combinations go by,
    /// because adding to a selection is a union of outlines and the same
    /// code does it. A lasso arrives as `points`, a marquee as a box or
    /// an ellipse of `width` by `height` at `(x, y)`.
    pub fn pick_region(
        &mut self,
        kind: &str,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        points: Vec<f64>,
        how: &str,
    ) -> Result<(), JsError> {
        // A place or a size past what the editor holds (infinity, NaN) was
        // kept, and the file saved after it would not open again.
        let finite = |v: f64| v.is_finite() && v.abs() <= f32::MAX as f64;
        if ![x, y, width, height]
            .into_iter()
            .chain(points.iter().copied())
            .all(finite)
        {
            return Err(JsError::new("a number past what the editor can hold"));
        }
        let shape = match kind {
            "rect" => crate::VectorShape::Rect {
                width: width as f32,
                height: height as f32,
                radius: 0.0,
            },
            "ellipse" => crate::VectorShape::Ellipse {
                rx: width as f32 / 2.0,
                ry: height as f32 / 2.0,
            },
            "path" => crate::VectorShape::Path {
                points: points
                    .chunks_exact(2)
                    .map(|p| [p[0] as f32, p[1] as f32])
                    .collect(),
                closed: true,
                smooth: false,
                handles: Vec::new(),
                subpaths: Vec::new(),
            },
            other => return Err(JsError::new(&format!("unknown region kind {other:?}"))),
        };
        // A box and an ellipse are both laid out from their corner (an
        // ellipse's middle is at its radii), so the caller's box puts
        // either where it was dragged. The ellipse was once moved on by
        // half its size, which picked out a region below and right of
        // the one drawn.
        let at = match kind {
            "path" => crate::Transform::default(),
            _ => crate::Transform::translation(x as f32, y as f32),
        };
        self.inner.pick_region(shape, at, how).map_err(to_js)
    }

    /// Pick out the pixels round `(x, y)` that look like it — the wand.
    /// `tolerance` is 0 for exactly that colour and 1 for the whole
    /// page; `touching` keeps to the run the click landed in, and
    /// without it every pixel of that colour is picked wherever it is.
    pub fn pick_similar(
        &mut self,
        x: f64,
        y: f64,
        tolerance: f64,
        touching: bool,
        how: &str,
    ) -> Result<(), JsError> {
        self.inner
            .pick_similar(x as f32, y as f32, tolerance as f32, touching, how)
            .map_err(to_js)
    }

    /// Pick the subject out of a photograph — what stands in front of
    /// its background.
    ///
    /// `id` is the layer holding the picture: the edges of *that* are
    /// read for the background's colours, not the edges of the page it
    /// sits on. `tolerance` is how readily a colour counts as
    /// background, 0 to 1, with a half leaving the decision to the
    /// picture — higher leaves less of it a subject. `feather` softens
    /// the edge as part of the same pick, so one press is one thing to
    /// undo.
    pub fn pick_subject(
        &mut self,
        id: f64,
        tolerance: f64,
        feather: f64,
        how: &str,
    ) -> Result<(), JsError> {
        self.inner
            .pick_subject(NodeId(id as u64), tolerance as f32, feather as f32, how)
            .map_err(to_js)
    }

    /// Pick out a subject worked out by something else, handed over as
    /// a matte encoded as a PNG.
    ///
    /// The way in for the system's own model on platforms that have one,
    /// which knows things no reasoning about colour can reach — a white
    /// shirt in front of a white curtain is still a shirt. Kept as a
    /// matte rather than traced, so a soft edge stays soft. `confine`
    /// holds it to a layer; pass a negative id for the whole page.
    pub fn pick_matte_png(
        &mut self,
        png: &[u8],
        confine: f64,
        feather: f64,
        how: &str,
    ) -> Result<(), JsError> {
        let confine = (confine >= 0.0).then(|| NodeId(confine as u64));
        self.inner
            .pick_matte_png(png, confine, feather as f32, how)
            .map_err(to_js)
    }

    /// `pick_matte_png` for a matte already in hand as grey bytes,
    /// `width` by `height` (the browser's subject model hands back one).
    pub fn pick_matte_grey(
        &mut self,
        grey: &[u8],
        width: u32,
        height: u32,
        confine: f64,
        feather: f64,
        how: &str,
    ) -> Result<(), JsError> {
        let confine = (confine >= 0.0).then(|| NodeId(confine as u64));
        self.inner
            .pick_matte(grey, width, height, confine, feather as f32, how)
            .map_err(to_js)
    }

    /// Pick out the whole page.
    pub fn pick_all(&mut self) -> Result<(), JsError> {
        self.inner.pick_all().map_err(to_js)
    }

    /// Let go of what is picked out. False when nothing was.
    pub fn pick_none(&mut self) -> Result<bool, JsError> {
        self.inner.pick_none().map_err(to_js)
    }

    /// Soften the edge of what is picked out, in page pixels.
    pub fn feather_selection(&mut self, feather: f64) -> Result<bool, JsError> {
        self.inner.feather_selection(feather as f32).map_err(to_js)
    }

    /// Swap what is picked out for what is not. False when nothing is.
    pub fn pick_inverse(&mut self) -> Result<bool, JsError> {
        self.inner.pick_inverse().map_err(to_js)
    }

    /// The outline of what is picked out, in page coordinates: a flat
    /// list of rings, each a flat list of x, y.
    ///
    /// The app draws the marching ants from this rather than working the
    /// outline out again from the shape — a rounded box, an ellipse and
    /// a freehand path each flatten to a polygon differently, and having
    /// two answers to that would show as ants that do not sit on the
    /// edge the region actually has.
    pub fn selection_outline_json(&self) -> String {
        // The same outline the arithmetic works on, which for an
        // inverted region is the page's own rectangle with what was
        // picked as a hole in it: the ants should run round both, since
        // both are the edge of what is picked.
        let rings = self.inner.selection_outline();
        serde_json::to_string(&rings).unwrap_or_else(|_| "[]".into())
    }

    /// What tells one outline from another: the same for as long as the
    /// outline is the same, so the page asks for the outline itself only
    /// when it has changed. A grainy region's is megabytes of numbers,
    /// and written, read and laid out again after every dab of a brush
    /// it was most of what the dab cost.
    pub fn selection_feather(&self) -> f32 {
        let region = self.inner.document().selection();
        region.map_or(0.0, |m| m.feather)
    }

    pub fn selection_outline_mark(&self) -> String {
        use std::hash::{Hash, Hasher};
        let mut mark = std::collections::hash_map::DefaultHasher::new();
        for ring in &self.inner.selection_outline() {
            ring.len().hash(&mut mark);
            for p in ring {
                p[0].to_bits().hash(&mut mark);
                p[1].to_bits().hash(&mut mark);
            }
        }
        format!("{:x}", mark.finish())
    }

    /// Whether the page point is inside what is picked out — which is
    /// what tells dragging the region apart from drawing a new one.
    pub fn selection_covers(&self, x: f64, y: f64) -> bool {
        self.inner.selection_covers(x as f32, y as f32)
    }

    /// What is picked out of the page, as a mask's JSON, or "null".
    pub fn selection_json(&self) -> String {
        serde_json::to_string(&self.inner.selection()).unwrap_or_else(|_| "null".into())
    }

    /// Take what of a layer is inside the region picked out off it.
    pub fn delete_in_region(&mut self, id: f64) -> Result<(), JsError> {
        self.inner
            .delete_in_region(NodeId(id as u64))
            .map_err(to_js)
    }

    /// Give a layer the region picked out of the page as its mask, or —
    /// with `hide` — everything but that region, which is what deleting
    /// a selection means, done without cutting anything out.
    pub fn mask_from_selection(&mut self, id: f64, hide: bool) -> Result<(), JsError> {
        self.inner
            .mask_from_selection(NodeId(id as u64), hide)
            .map_err(to_js)
    }

    /// Take what is picked out further out, or — with a negative
    /// `by` — further in, by a distance in page pixels.
    pub fn grow_selection(&mut self, by: f32) -> Result<bool, JsError> {
        self.inner.grow_selection(by).map_err(to_js)
    }

    /// Pick out a layer's mask as a region over the page — the way back
    /// from handing a region to a layer, and what reshaping a mask is.
    pub fn pick_layer_mask(&mut self, id: f64, how: &str) -> Result<(), JsError> {
        self.inner
            .pick_layer_mask(NodeId(id as u64), how)
            .map_err(to_js)
    }

    /// Pick out the shape a layer covers — the other way round from
    /// handing a region to a layer.
    pub fn pick_from_layer(&mut self, id: f64, how: &str) -> Result<(), JsError> {
        self.inner
            .pick_from_layer(NodeId(id as u64), how)
            .map_err(to_js)
    }

    /// Show one layer on its own, or the whole page again with a
    /// negative id. A setting of the view: nothing about the document
    /// changes, so nothing goes into the history or the file.
    pub fn set_solo(&mut self, id: f64) -> bool {
        self.inner.set_solo((id >= 0.0).then(|| NodeId(id as u64)))
    }

    /// See `Session::set_masks_stay`.
    pub fn set_paste_in_place(&mut self, there: bool) {
        self.inner.set_paste_in_place(there);
    }

    pub fn set_masks_stay(&mut self, stay: bool) {
        self.inner.set_masks_stay(stay);
    }

    /// Show the picture as it was before the work: the page with every
    /// layer that only changes what is under it left out. A setting of
    /// the view, so nothing goes into the history or the file.
    pub fn set_untouched(&mut self, untouched: bool) -> bool {
        self.inner.set_untouched(untouched)
    }

    /// Whether the view is showing the picture under the work.
    pub fn untouched(&self) -> bool {
        self.inner.untouched()
    }

    /// The layer being shown on its own, or -1.
    pub fn solo(&self) -> f64 {
        self.inner.solo().map_or(-1.0, |id| id.0 as f64)
    }

    /// Add a layer from its JSON, held to what is picked out when
    /// something is — one entry in the history, since a region picked
    /// and a layer put over it are one wish. Returns the new id.
    /// Whether an export of `width` × `height` can be made now, with
    /// the memory the document leaves (sharpened or not): asked by the
    /// export windows before the press rather than said after it.
    pub fn export_fits(&self, width: u32, height: u32, scale: f32, sharpening: bool) -> bool {
        self.inner.export_fits(width, height, scale, sharpening)
    }

    /// Sharpen what goes out for the screen (0 none, 0.3, 0.6, 1); the
    /// export window sets it around its own encodes.
    pub fn set_output_sharpen(&mut self, amount: f32) {
        self.inner.set_output_sharpen(amount);
    }

    /// The layers that are half clear, as JSON (see `Session::half_clear`).
    pub fn half_clear(&self) -> String {
        serde_json::to_string(&self.inner.half_clear()).unwrap_or_else(|_| "[]".into())
    }

    /// White behind what goes out (see `Session::set_output_on_white`).
    pub fn set_output_on_white(&mut self, on: bool) {
        self.inner.set_output_on_white(on);
    }

    /// Whether the page is clear anywhere (see `Session::page_is_clear`).
    pub fn page_is_clear(&self) -> bool {
        self.inner.page_is_clear()
    }

    /// Set these side by side in a box of the page (see `Session::lay_out`).
    pub fn lay_out(
        &mut self,
        ids: Vec<f64>,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
    ) -> Result<bool, JsError> {
        let ids: Vec<NodeId> = ids.into_iter().map(|id| NodeId(id as u64)).collect();
        self.inner.lay_out(&ids, [x, y, w, h]).map_err(to_js)
    }

    /// The frames that show, as pages, in the order they stand on the page.
    pub fn frames_in_order(&self) -> Vec<f64> {
        chitrakar_codecs::pdf::frames_of(self.inner.document())
            .into_iter()
            .map(|id| id.0 as f64)
            .collect()
    }

    /// Hide all but these for an export (see `Session::only_these`).
    pub fn only_these(&mut self, ids: Vec<f64>) -> Result<(), JsError> {
        let ids: Vec<NodeId> = ids.into_iter().map(|id| NodeId(id as u64)).collect();
        self.inner.only_these(&ids).map_err(to_js)
    }

    /// The page as it is again (see `Session::all_again`).
    pub fn all_again(&mut self) {
        self.inner.all_again();
    }

    /// A line laid on what goes out, as JSON (`{text, size, corner,
    /// opacity, dark}`); empty, or anything unreadable, for none. The
    /// export windows set it around their own encodes.
    pub fn set_output_watermark(&mut self, json: &str) {
        self.inner
            .set_output_watermark(serde_json::from_str::<crate::Watermark>(json).ok());
    }

    /// A dodge (`lighten`) or burn layer: an exposure layer whose mask
    /// shows none of it until the brush paints it in. Its id.
    pub fn add_dodge_burn(
        &mut self,
        parent: f64,
        index: usize,
        lighten: bool,
    ) -> Result<f64, JsError> {
        self.inner
            .add_dodge_burn(NodeId(parent as u64), index, lighten)
            .map(|id| id.0 as f64)
            .map_err(to_js)
    }

    pub fn add_over_selection(
        &mut self,
        parent: f64,
        index: usize,
        node_json: &str,
    ) -> Result<f64, JsError> {
        let node = from_page(node_json).map_err(|e| JsError::new(&e))?;
        self.inner
            .add_over_selection(NodeId(parent as u64), index, node)
            .map(|id| id.0 as f64)
            .map_err(to_js)
    }

    /// Keep what is picked out under a name, to be picked up again. A
    /// name already kept is replaced.
    pub fn keep_selection(&mut self, name: &str) -> Result<(), JsError> {
        self.inner.keep_selection(name).map_err(to_js)
    }

    /// Pick out a region kept earlier, combining it the way `how` says.
    pub fn pick_kept(&mut self, index: usize, how: &str) -> Result<(), JsError> {
        self.inner.pick_kept(index, how).map_err(to_js)
    }

    /// Forget a kept region.
    pub fn forget_region(&mut self, index: usize) -> Result<(), JsError> {
        self.inner.forget_region(index).map_err(to_js)
    }

    /// The names of the regions kept, in order, as JSON.
    pub fn kept_regions_json(&self) -> String {
        serde_json::to_string(&self.inner.kept_regions()).unwrap_or_else(|_| "[]".into())
    }

    /// What is picked out as a wash over what is not: a page-sized PNG,
    /// clear where the region is and tinted where it is not.
    pub fn selection_veil(&self) -> Result<Vec<u8>, JsError> {
        self.inner.selection_veil().map_err(to_js)
    }

    /// The page inside what is picked out, as a PNG with the region's
    /// own coverage in the alpha.
    pub fn selection_png(&self, scale: f32) -> Result<Vec<u8>, JsError> {
        self.inner.selection_png(scale).map_err(to_js)
    }

    /// The box `[x, y, w, h]` an export of a region is, in page pixels:
    /// the kept region at `index`, or with a negative index what is
    /// picked out. Empty where there is none.
    pub fn region_export_box(&self, index: i32) -> Vec<u32> {
        self.inner
            .region_export_box(usize::try_from(index).ok())
            .map(|b| b.to_vec())
            .unwrap_or_default()
    }

    /// A region kept by name as its own PNG, without picking it first —
    /// what a set of slices is written from.
    pub fn kept_region_png(&self, index: usize, scale: f32) -> Result<Vec<u8>, JsError> {
        self.inner.kept_region_png(index, scale).map_err(to_js)
    }

    /// The page inside what is picked out as a lossless WebP, the
    /// region's coverage in its alpha as in the PNG.
    pub fn selection_webp(&self, scale: f32) -> Result<Vec<u8>, JsError> {
        self.inner
            .selection_raster(scale, crate::Raster::Webp)
            .map_err(to_js)
    }

    /// A region kept by name as its own lossless WebP.
    /// The page as the comp at `index` keeps it, as a PNG at `scale`;
    /// the document is left as it was.
    pub fn comp_png(&mut self, index: usize, scale: f32) -> Result<Vec<u8>, JsError> {
        self.inner
            .comp_raster(index, scale, crate::Raster::Png)
            .map_err(to_js)
    }

    /// The same as a JPEG, on white.
    /// A JPEG made from the page, carrying how its photograph was taken
    /// as its EXIF (the camera, lens, exposure and when; never where), as
    /// it came where the page holds no photograph that said.
    pub fn jpeg_with_capture(&self, jpeg: &[u8]) -> Vec<u8> {
        self.inner.jpeg_with_capture(jpeg)
    }

    /// Let go of everything the document holds — its pictures, its
    /// history, what was drawn of it — another having taken its place.
    /// What is left is an empty page of one pixel, which answers every
    /// call a page still holding on to it makes, where a session freed
    /// would throw at them.
    pub fn let_go(&mut self) {
        // Its own pictures' copies, and no others: another document has taken
        // its place by now, and one of twenty photographs had each drawn small
        // for its first frame and then all over again for its second.
        let ids: Vec<String> = self
            .inner
            .document()
            .resources()
            .map(|(id, _)| id.clone())
            .collect();
        self.inner = Session::new(1, 1, ColorMode::Rgb);
        chitrakar_render::pyramid::forget(ids.iter());
    }

    /// About to be let go of, a photograph exported among many: the smaller
    /// copies its pictures were drawn from go with it. Kept as another
    /// document's would be, fifty photographs of a shoot filled the memory and
    /// the page the window was opened over could not be exported.
    pub fn let_copies_go(&mut self) {
        chitrakar_render::pyramid::forget(self.inner.document().resources().map(|(id, _)| id));
    }

    /// The page is one the person chose in the New window: the first
    /// picture placed on it is placed, not opened in its place.
    pub fn keep_page(&mut self) {
        self.inner.keep_page();
    }

    /// `jpeg_with_capture` for an export of what is picked: the camera
    /// of the photograph among the layers `ids`, or none.
    pub fn jpeg_with_capture_of(&self, jpeg: &[u8], ids: &[f64]) -> Vec<u8> {
        let ids: Vec<NodeId> = ids.iter().map(|&i| NodeId(i as u64)).collect();
        self.inner.jpeg_with_capture_of(jpeg, &ids)
    }

    /// `capture_summary` among the layers `ids`.
    pub fn capture_summary_of(&self, ids: &[f64]) -> String {
        let ids: Vec<NodeId> = ids.iter().map(|&i| NodeId(i as u64)).collect();
        summary(self.inner.capture_among(&ids))
    }

    /// The camera and lens the page's photograph was taken with, for the
    /// export window to say what it will carry; empty where none.
    pub fn capture_summary(&self) -> String {
        summary(self.inner.capture())
    }

    pub fn comp_jpeg(&mut self, index: usize, scale: f32, quality: u8) -> Result<Vec<u8>, JsError> {
        self.inner.comp_jpeg(index, scale, quality).map_err(to_js)
    }

    pub fn comp_jpeg_with_capture(
        &mut self,
        index: usize,
        jpeg: &[u8],
    ) -> Result<Vec<u8>, JsError> {
        self.inner
            .comp_jpeg_with_capture(index, jpeg)
            .map_err(to_js)
    }

    /// A kept region as a JPEG: the box that holds it, on white.
    pub fn kept_region_jpeg(
        &self,
        index: usize,
        scale: f32,
        quality: u8,
    ) -> Result<Vec<u8>, JsError> {
        self.inner
            .kept_region_jpeg(index, scale, quality)
            .map_err(to_js)
    }

    /// The same as a lossless WebP.
    pub fn comp_webp(&mut self, index: usize, scale: f32) -> Result<Vec<u8>, JsError> {
        self.inner
            .comp_raster(index, scale, crate::Raster::Webp)
            .map_err(to_js)
    }

    pub fn kept_region_webp(&self, index: usize, scale: f32) -> Result<Vec<u8>, JsError> {
        self.inner
            .kept_region_raster(index, scale, crate::Raster::Webp)
            .map_err(to_js)
    }

    /// Take the page in to the artwork on it, the edge read off the
    /// page's top-left corner; false when there was nothing to trim.
    pub fn trim_page(&mut self) -> Result<bool, JsError> {
        self.inner.trim_page().map_err(to_js)
    }

    /// Take the page in to what is picked out.
    pub fn crop_to_selection(&mut self) -> Result<(), JsError> {
        self.inner.crop_to_selection().map_err(to_js)
    }

    /// Turn what is picked out into a shape layer of its own, in the
    /// colour given as an AuthoredColor's JSON — the same way every
    /// other colour crosses this boundary. Returns the new layer's id.
    pub fn fill_selection(&mut self, color_json: &str) -> Result<f64, JsError> {
        let color = from_page(color_json).map_err(|e| JsError::new(&format!("colour: {e}")))?;
        self.inner
            .fill_selection(color)
            .map(|id| id.0 as f64)
            .map_err(to_js)
    }

    /// A line along the edge of what is picked out, as a shape layer: the
    /// colour as an AuthoredColor's JSON, the width, and which side of the
    /// edge it lies on — "inside", "centre" or "outside". The new layer.
    pub fn stroke_selection(
        &mut self,
        color_json: &str,
        width: f32,
        align: &str,
    ) -> Result<f64, JsError> {
        let color = from_page(color_json).map_err(|e| JsError::new(&format!("colour: {e}")))?;
        self.inner
            .stroke_selection(color, width, align)
            .map(|id| id.0 as f64)
            .map_err(to_js)
    }

    /// Scope an adjustment or filter to one layer: the layer and the new
    /// node (as AddNode's node JSON) go into a group together. Returns the
    /// group's id.
    pub fn adjust_node(&mut self, id: f64, node_json: &str) -> Result<f64, JsError> {
        let node: crate::Node = from_page(node_json).map_err(|e| JsError::new(&e))?;
        self.inner
            .adjust_node(NodeId(id as u64), node)
            .map(|id| id.0 as f64)
            .map_err(to_js)
    }

    /// Put a node and its subtree on the clipboard.
    pub fn copy_node(&self, id: f64) -> Result<(), JsError> {
        self.inner.copy_node(NodeId(id as u64)).map_err(to_js)
    }

    /// Put several layers and their subtrees on the clipboard, in the
    /// order the document holds them.
    pub fn copy_nodes(&self, ids: Vec<f64>) -> Result<(), JsError> {
        let ids: Vec<NodeId> = ids.into_iter().map(|i| NodeId(i as u64)).collect();
        self.inner.copy_nodes(&ids).map_err(to_js)
    }

    /// Put what of a layer is inside the region picked out of the page on
    /// the clipboard: the layer, wearing the region as its mask.
    pub fn copy_region(&mut self, id: f64) -> Result<(), JsError> {
        self.inner.copy_region(NodeId(id as u64)).map_err(to_js)
    }

    /// Paste the clipboard into the root; returns the new layers' ids,
    /// bottom first, and nothing at all when the clipboard is empty.
    pub fn paste(&mut self) -> Result<Vec<f64>, JsError> {
        self.inner
            .paste(None)
            .map(|ids| ids.into_iter().map(|i| i.0 as f64).collect())
            .map_err(to_js)
    }

    /// The same, at a place among `parent`'s layers.
    pub fn paste_at(&mut self, parent: f64, index: usize) -> Result<Vec<f64>, JsError> {
        self.inner
            .paste_at(Some(NodeId(parent as u64)), Some(index))
            .map(|ids| ids.into_iter().map(|i| i.0 as f64).collect())
            .map_err(to_js)
    }

    /// What is on this page's clipboard, as text for another tab's to take
    /// (`carry`), and how many parts go with it.
    pub fn clipboard_told(&self) -> Option<String> {
        crate::carry::told()
    }

    pub fn clipboard_parts(&self) -> usize {
        crate::carry::parts()
    }

    pub fn clipboard_part(&self, at: usize) -> Option<Vec<u8>> {
        crate::carry::part(at)
    }

    /// And the same taken in: what it is, each part, and then all of it.
    pub fn clipboard_hear(&self, json: &str) -> Result<(), JsError> {
        crate::carry::hear_of(json).map_err(to_js)
    }

    pub fn clipboard_take(&self, bytes: Vec<u8>) -> Result<(), JsError> {
        crate::carry::take_part(bytes).map_err(to_js)
    }

    pub fn clipboard_all_here(&self) -> Result<(), JsError> {
        crate::carry::all_here().map_err(to_js)
    }

    pub fn clipboard_stop(&self) {
        crate::carry::stop()
    }

    /// The page's adjustments, to be laid on other photographs
    /// (`Session::adjustments_told`), and one page's laid on this.
    pub fn adjustments_told(&self) -> Option<String> {
        self.inner.adjustments_told()
    }

    pub fn lay_adjustments(&mut self, told: &str) -> Result<(), JsError> {
        self.inner.lay_adjustments(told).map_err(to_js)
    }

    /// Several anchors taken off a path in one step
    /// (`Session::remove_anchors`): whether anything would be left of it.
    pub fn remove_anchors(&mut self, id: f64, gone: Vec<u32>) -> Result<bool, JsError> {
        let gone: Vec<usize> = gone.iter().map(|g| *g as usize).collect();
        self.inner
            .remove_anchors(NodeId(id as u64), &gone)
            .map_err(to_js)
    }

    /// A path's outline given anew (`Session::set_path`), as JSON.
    pub fn set_path(
        &mut self,
        id: f64,
        shape_json: &str,
        label: &str,
        before: usize,
    ) -> Result<(), JsError> {
        let shape = serde_json::from_str(shape_json)
            .map_err(|e| JsError::new(&format!("bad shape: {e}")))?;
        self.inner
            .set_path(NodeId(id as u64), shape, label, before)
            .map_err(to_js)
    }

    /// The red of an eye at a point made its own dark (`Session::fix_red_eye`).
    pub fn fix_red_eye(
        &mut self,
        parent: f64,
        index: usize,
        x: f32,
        y: f32,
    ) -> Result<f64, JsError> {
        self.inner
            .fix_red_eye(NodeId(parent as u64), index, x, y)
            .map(|id| id.0 as f64)
            .map_err(to_js)
    }

    /// Another picture put where layer `id`'s is (`Session::replace_picture`).
    pub fn replace_picture(&mut self, id: f64, bytes: &[u8], name: &str) -> Result<(), JsError> {
        self.inner
            .replace_picture(NodeId(id as u64), bytes, name)
            .map_err(to_js)
    }

    /// Whether the clipboard holds only photographs and work done over them.
    #[wasm_bindgen(getter)]
    pub fn clipboard_is_pictorial(&self) -> bool {
        self.inner.clipboard_is_pictorial()
    }

    #[wasm_bindgen(getter)]
    pub fn has_clipboard(&self) -> bool {
        crate::clipboard_has_content()
    }

    /// Copy a node and its subtree just above itself; returns the copy's id.
    /// Duplicate several layers as one undo step (see
    /// `Session::duplicate_nodes`); the copies come back in order.
    pub fn duplicate_nodes(&mut self, ids: Vec<f64>, offset: bool) -> Result<Vec<f64>, JsError> {
        let ids: Vec<NodeId> = ids.into_iter().map(|i| NodeId(i as u64)).collect();
        self.inner
            .duplicate_nodes(&ids, offset)
            .map(|copies| copies.into_iter().map(|id| id.0 as f64).collect())
            .map_err(to_js)
    }

    pub fn duplicate_node(&mut self, id: f64) -> Result<f64, JsError> {
        self.inner
            .duplicate_node(NodeId(id as u64))
            .map(|id| id.0 as f64)
            .map_err(to_js)
    }

    /// Dissolve a group into its parent (one undo step).
    pub fn ungroup_node(&mut self, id: f64) -> Result<(), JsError> {
        self.inner.ungroup_node(NodeId(id as u64)).map_err(to_js)
    }

    /// The seen shape's anchor nearest to a point, `[x, y]`; empty for none
    /// within `reach` (see `Session::anchor_near`).
    pub fn anchor_near(&self, x: f32, y: f32, reach: f32) -> Vec<f32> {
        let at = self.inner.anchor_near(x, y, reach);
        at.map_or_else(Vec::new, |p| p.to_vec())
    }

    /// Topmost clickable node at a document-space point, or undefined.
    pub fn hit_test_near(&self, x: f32, y: f32, reach: f32) -> Option<f64> {
        self.inner.hit_test_near(x, y, reach).map(|id| id.0 as f64)
    }

    pub fn hit_test(&self, x: f32, y: f32) -> Option<f64> {
        self.inner.hit_test(x, y).map(|id| id.0 as f64)
    }

    /// Full affine transform of a node as `[a, b, c, d, e, f]`.
    pub fn transform_of(&self, id: f64) -> Result<Vec<f32>, JsError> {
        let t = self.inner.transform_of(NodeId(id as u64)).map_err(to_js)?;
        Ok(vec![t.a, t.b, t.c, t.d, t.e, t.f])
    }

    /// The least and the most a wrapped text block could be wide and break
    /// where it does, and its widest line; empty for a layer that is no wrapped text (see `text::wrap_room`).
    pub fn wrap_room(&self, id: f64) -> Vec<f32> {
        match self
            .inner
            .document()
            .node(NodeId(id as u64))
            .map(|n| &n.kind)
        {
            Ok(chitrakar_doc::NodeKind::Text(spec)) => chitrakar_render::text::wrap_room(spec)
                .map_or_else(Vec::new, |(least, most, widest)| vec![least, most, widest]),
            _ => Vec::new(),
        }
    }

    /// Where the caret stands in a text layer and what a pick covers (see
    /// `text::caret_lines`); empty for what has no lines.
    pub fn caret_lines(&self, id: f64) -> Vec<f32> {
        let node = self.inner.document().node(NodeId(id as u64));
        match node.map(|n| &n.kind) {
            Ok(chitrakar_doc::NodeKind::Text(spec)) => chitrakar_render::text::caret_lines(spec),
            _ => Vec::new(),
        }
    }

    /// A node's kind parameters as JSON (see `Session::kind_json`).
    pub fn kind_json(&self, id: f64) -> Result<String, JsError> {
        self.inner.kind_json(NodeId(id as u64)).map_err(to_js)
    }

    /// A layer's mask softened by `feather` (`Session::mask_feathered`),
    /// as JSON; `null` when unmasked.
    pub fn mask_feathered(&self, id: f64, feather: f64) -> Result<String, JsError> {
        let mask = self
            .inner
            .mask_feathered(NodeId(id as u64), feather as f32)
            .map_err(to_js)?;
        serde_json::to_string(&mask).map_err(|e| JsError::new(&e.to_string()))
    }

    /// `kind_json` for the panel to read (`Session::kind_brief_json`).
    pub fn kind_brief_json(&self, id: f64) -> Result<String, JsError> {
        self.inner.kind_brief_json(NodeId(id as u64)).map_err(to_js)
    }

    /// `mask_json` for the panel to read (`Session::mask_brief_json`).
    pub fn mask_brief_json(&self, id: f64) -> Result<String, JsError> {
        self.inner.mask_brief_json(NodeId(id as u64)).map_err(to_js)
    }

    /// A node's mask as JSON, `null` when unmasked.
    pub fn mask_json(&self, id: f64) -> Result<String, JsError> {
        self.inner.mask_json(NodeId(id as u64)).map_err(to_js)
    }

    /// Resize the page, shifting top-level layers so the picture stays
    /// put. Cropping is this with the crop rect's size and negated origin.
    pub fn resize_canvas(
        &mut self,
        width: u32,
        height: u32,
        dx: f32,
        dy: f32,
    ) -> Result<(), JsError> {
        self.inner
            .resize_canvas(width, height, dx, dy)
            .map_err(to_js)
    }

    /// Turn the page a quarter of the way round, `quarters` times
    /// clockwise; an odd number swaps its width and height.
    pub fn turn_canvas(&mut self, quarters: u8) -> Result<(), JsError> {
        self.inner.turn_canvas(quarters).map_err(to_js)
    }

    /// Mirror the page across its own middle: left to right when
    /// The page size a straighten by this angle would leave, as
    /// [width, height]: the largest rectangle of the page's own
    /// proportions that still fits once it has been turned.
    pub fn straighten_size(&self, degrees: f32) -> Vec<u32> {
        let (w, h) = self.inner.straighten_size(degrees);
        vec![w, h]
    }

    /// `across_x`, top to bottom when not.
    pub fn mirror_canvas(&mut self, across_x: bool) -> Result<(), JsError> {
        self.inner.mirror_canvas(across_x).map_err(to_js)
    }

    /// Force the next `render_frame` to redraw everything, for when the
    /// canvas it is copied into has been replaced.
    pub fn invalidate(&mut self) {
        self.inner.invalidate();
    }

    /// The document's guides as JSON: an array of `{"Vertical": x}` or
    /// `{"Horizontal": y}`.
    pub fn guides_json(&self) -> String {
        self.inner.guides_json()
    }

    /// The document's palette as JSON: an array of `{name, color}`.
    pub fn swatches_json(&self) -> String {
        self.inner.swatches_json()
    }

    /// The looks kept by name, as JSON: an array of `{name, look}`.
    pub fn styles_json(&self) -> String {
        self.inner.styles_json()
    }

    /// Keep a layer's look under a name.
    pub fn keep_style(&mut self, name: &str, id: f64) -> Result<(), JsError> {
        self.inner
            .keep_style(name, NodeId(id as u64))
            .map_err(to_js)
    }

    /// Give the look kept under a name to every layer named.
    pub fn apply_style(&mut self, name: &str, ids: &[f64]) -> Result<(), JsError> {
        let ids: Vec<NodeId> = ids.iter().map(|&id| NodeId(id as u64)).collect();
        self.inner.apply_style(name, &ids).map_err(to_js)
    }

    /// The comps kept by name, as JSON: each one's name, how many layers
    /// it knows, and whether the page is showing it now.
    pub fn comps_json(&self) -> String {
        let list: Vec<serde_json::Value> = self
            .inner
            .document()
            .comps()
            .iter()
            .map(|c| {
                serde_json::json!({
                    "name": c.name,
                    "layers": c.layers.len(),
                    "showing": self.inner.comp_showing(&c.name),
                })
            })
            .collect();
        serde_json::Value::Array(list).to_string()
    }

    /// Keep the page as it is now under `name`.
    pub fn keep_comp(&mut self, name: &str) -> Result<(), JsError> {
        self.inner.keep_comp(name).map_err(to_js)
    }

    /// Put the page back as `name` kept it; false where nothing changed.
    pub fn apply_comp(&mut self, name: &str) -> Result<bool, JsError> {
        self.inner.apply_comp(name).map_err(to_js)
    }

    /// Read a `.cube` file into the document and answer the kind of
    /// layer that reads it, as JSON — for the panel to put where it is
    /// putting any adjustment.
    pub fn color_lookup_kind(&mut self, cube: &str, name: &str) -> Result<String, JsError> {
        let kind = self.inner.color_lookup_kind(cube, name).map_err(to_js)?;
        serde_json::to_string(&kind).map_err(|e| JsError::new(&e.to_string()))
    }

    pub fn forget_comp(&mut self, name: &str) -> Result<(), JsError> {
        self.inner.forget_comp(name).map_err(to_js)
    }

    pub fn rename_comp(&mut self, from: &str, to: &str) -> Result<(), JsError> {
        self.inner.rename_comp(from, to).map_err(to_js)
    }

    /// Take a kept style out of the document.
    pub fn forget_style(&mut self, name: &str) -> Result<(), JsError> {
        self.inner.forget_style(name).map_err(to_js)
    }

    /// A node's effect list as JSON.
    pub fn effects_json(&self, id: f64) -> Result<String, JsError> {
        self.inner.effects_json(NodeId(id as u64)).map_err(to_js)
    }

    /// Doc-space bounds of a node as `[x, y, w, h]`; empty if it has none.
    pub fn bounds_of(&self, id: f64) -> Vec<f32> {
        self.inner
            .bounds_of(NodeId(id as u64))
            .map(|b| b.to_vec())
            .unwrap_or_default()
    }

    /// The same, held to where any of it is seen (`Session::seen_bounds_of`);
    /// nothing where none of it is.
    pub fn seen_bounds_of(&self, id: f64) -> Vec<f32> {
        self.inner
            .seen_bounds_of(NodeId(id as u64))
            .map(|b| b.to_vec())
            .unwrap_or_default()
    }

    /// The same of many layers at once: four numbers each, in order, none
    /// of them a number where none of the layer is seen.
    pub fn seen_bounds_of_all(&self, ids: Vec<f64>) -> Vec<f32> {
        let ids: Vec<NodeId> = ids.iter().map(|id| NodeId(*id as u64)).collect();
        self.inner
            .seen_bounds_of_all(&ids)
            .into_iter()
            .flat_map(|b| b.unwrap_or([f32::NAN; 4]))
            .collect()
    }

    /// The same, held to where its mask lets it be seen.
    pub fn shown_bounds_of(&self, id: f64) -> Vec<f32> {
        self.inner
            .shown_bounds_of(NodeId(id as u64))
            .map(|b| b.to_vec())
            .unwrap_or_default()
    }

    /// Whether a layer reaches the whole page (`Session::reaches_page`).
    pub fn reaches_page(&self, id: f64) -> bool {
        self.inner.reaches_page(NodeId(id as u64))
    }

    /// Where the history stands (`Session::history_mark`): what a save
    /// is remembered against.
    pub fn history_mark(&self) -> f64 {
        self.inner.history_mark() as f64
    }

    /// Whether the step a mark was taken after is still done.
    pub fn history_holds(&self, mark: f64) -> bool {
        self.inner.history_holds(mark as u64)
    }

    /// Every palette name a colour in the document stands for, as JSON.
    pub fn colour_names_in_use(&self) -> String {
        serde_json::to_string(&self.inner.colour_names_in_use()).unwrap_or_else(|_| "[]".into())
    }

    /// Delete layers in one step, letting a live copy's stand-ins go
    /// from its record as well (`Session::delete_layers`).
    pub fn delete_layers(&mut self, ids: &[f64]) -> Result<(), JsError> {
        let ids: Vec<NodeId> = ids.iter().map(|i| NodeId(*i as u64)).collect();
        self.inner.delete_layers(&ids).map_err(to_js)
    }

    /// How many live copies follow a layer.
    pub fn copies_following(&self, id: f64) -> usize {
        self.inner.copies_following(NodeId(id as u64))
    }

    /// An sRGB colour separated into the press profile's inks, `[c, m,
    /// y, k]` in 0..=1; empty without a profile.
    /// An ink as the page shows it, `[r, g, b]` sRGB 0..1, through the
    /// press profile where there is one.
    pub fn ink_shown(&self, c: f32, m: f32, y: f32, k: f32) -> Vec<f32> {
        self.inner.ink_shown(c, m, y, k).to_vec()
    }

    pub fn separate(&self, r: f32, g: f32, b: f32) -> Vec<f32> {
        self.inner
            .separate(r, g, b)
            .map(|v| v.to_vec())
            .unwrap_or_default()
    }

    /// Live copies left following nothing were these layers, and all
    /// inside them, taken away.
    pub fn copies_left_empty(&self, ids: &[f64]) -> usize {
        let ids: Vec<NodeId> = ids.iter().map(|&i| NodeId(i as u64)).collect();
        self.inner.copies_left_empty(&ids)
    }

    /// Doc-space bounds of a node with its effects' reach, as `[x, y, w,
    /// h]`; empty if it has none.
    pub fn drawn_bounds_of(&self, id: f64) -> Vec<f32> {
        self.inner
            .drawn_bounds_of(NodeId(id as u64))
            .map(|b| b.to_vec())
            .unwrap_or_default()
    }

    /// What follows a path layer given a new origin by an anchor's drag, its
    /// live copies and the comps that keep it: a command's JSON to lay on
    /// with the drag's own, or an empty string where nothing does.
    pub fn following_path(&self, id: f64, transform_json: &str) -> Result<String, JsError> {
        let transform: chitrakar_doc::Transform = serde_json::from_str(transform_json)
            .map_err(|e| JsError::new(&format!("transform: {e}")))?;
        Ok(self
            .inner
            .following_path(NodeId(id as u64), transform)
            .map(|c| serde_json::to_string(&c).unwrap_or_default())
            .unwrap_or_default())
    }

    /// Transform from a node's parent space into document space, as
    /// `[a, b, c, d, e, f]`.
    pub fn parent_space_of(&self, id: f64) -> Vec<f32> {
        self.inner.parent_space_of(NodeId(id as u64)).to_vec()
    }

    /// Local-space bounds of a node as `[x0, y0, x1, y1]`; empty if none.
    /// The part of [`Self::local_bounds_of`] a layer's mask lets show; empty
    /// where that is all of it, or no box.
    pub fn held_bounds_of(&self, id: f64) -> Vec<f32> {
        chitrakar_render::held_bounds_of(self.inner.document(), NodeId(id as u64))
            .map(|b| b.to_vec())
            .unwrap_or_default()
    }

    pub fn local_bounds_of(&self, id: f64) -> Vec<f32> {
        self.inner
            .local_bounds_of(NodeId(id as u64))
            .map(|b| b.to_vec())
            .unwrap_or_default()
    }

    /// Decode a picture — PNG, JPEG, TIFF, or a camera's raw file, told by
    /// its name — and place it as a raster object (undoable).
    pub fn place_image(&mut self, bytes: &[u8], name: &str) -> Result<f64, JsError> {
        self.inner
            .place_image(bytes, name)
            .map(|id| id.0 as f64)
            .map_err(to_js)
    }

    /// Bring a Photoshop file in as its layers (see `Session::place_psd`).
    pub fn place_psd(&mut self, bytes: &[u8], name: &str) -> Result<f64, JsError> {
        self.inner
            .place_psd(bytes, name)
            .map(|id| id.0 as f64)
            .map_err(to_js)
    }

    /// Take a camera's raw file to develop: its mosaic as the raw module
    /// (in its worker) packed it, and the file. JSON `{width, height,
    /// asShot: [kelvin, tint], lens, lensProfile?}`. Kept until placed or `raw_close`.
    pub fn raw_open(
        &mut self,
        packed: &[u8],
        file: Vec<u8>,
        name: &str,
    ) -> Result<String, JsError> {
        let info = self.inner.raw_open(packed, file, name).map_err(to_js)?;
        serde_json::to_string(&info).map_err(|e| JsError::new(&e.to_string()))
    }

    /// Add one of lensfun's XML files to the lens profiles a raw file
    /// without corrections of its own is looked up in; how many lens
    /// calibrations it held (see `Session::add_lens_profiles`).
    pub fn add_lens_profiles(&mut self, xml: &str) -> Result<u32, JsError> {
        self.inner
            .add_lens_profiles(xml)
            .map(|n| n as u32)
            .map_err(to_js)
    }

    /// Forget every lens profile.
    pub fn clear_lens_profiles(&mut self) {
        self.inner.clear_lens_profiles();
    }

    /// The raw file a layer was developed from, for the raw module to read
    /// again before `raw_open_layer`.
    pub fn raw_original(&self, id: f64) -> Result<Vec<u8>, JsError> {
        self.inner
            .raw_original(NodeId(id as u64))
            .map(|(_, b)| b.to_vec())
            .map_err(to_js)
    }

    /// Open the raw file a layer was developed from; JSON `{info,
    /// settings}`.
    pub fn raw_open_layer(&mut self, id: f64) -> Result<String, JsError> {
        let (info, settings) = self
            .inner
            .raw_open_layer(NodeId(id as u64))
            .map_err(to_js)?;
        serde_json::to_string(&serde_json::json!({ "info": info, "settings": settings }))
            .map_err(|e| JsError::new(&e.to_string()))
    }

    /// The open raw file developed with `settings` (JSON), small: eight
    /// bytes of width and height (little-endian u32s), then RGBA.
    pub fn raw_preview(&mut self, settings: &str, longest: u32) -> Result<Vec<u8>, JsError> {
        let s = raw_settings(settings)?;
        let img = self.inner.raw_preview(&s, longest).map_err(to_js)?;
        let mut out = Vec::with_capacity(8 + img.rgba8.len());
        out.extend_from_slice(&img.width.to_le_bytes());
        out.extend_from_slice(&img.height.to_le_bytes());
        out.extend_from_slice(&img.rgba8);
        Ok(out)
    }

    /// A square of the open raw file at its own size, developed in full
    /// (Detail and all), centred at fractions (`fx`, `fy`) of the picture:
    /// width and height as two little-endian u32s, then RGBA.
    pub fn raw_square(
        &self,
        settings: &str,
        fx: f32,
        fy: f32,
        size: u32,
    ) -> Result<Vec<u8>, JsError> {
        let img = self
            .inner
            .raw_square(&raw_settings(settings)?, fx, fy, size)
            .map_err(to_js)?;
        let mut out = Vec::with_capacity(8 + img.rgba8.len());
        out.extend_from_slice(&img.width.to_le_bytes());
        out.extend_from_slice(&img.height.to_le_bytes());
        out.extend_from_slice(&img.rgba8);
        Ok(out)
    }

    /// The white balance, JSON `[kelvin, tint]`, that makes a point of the
    /// last preview grey; undefined where it cannot.
    pub fn raw_white_at(&self, x: u32, y: u32) -> Option<String> {
        self.inner
            .raw_white_at(x, y)
            .and_then(|w| serde_json::to_string(&w).ok())
    }

    /// Develop the open raw file in full and place it; returns its id.
    pub fn place_raw(&mut self, settings: &str) -> Result<f64, JsError> {
        let s = raw_settings(settings)?;
        self.inner
            .place_raw(&s)
            .map(|id| id.0 as f64)
            .map_err(to_js)
    }

    /// Develop the open raw file in full and hand back its pixels (RGBA,
    /// the size `raw_open` said) without placing it: the develop worker's
    /// half, on as many threads as its pool has.
    pub fn raw_develop(&self, settings: &str) -> Result<Vec<u8>, JsError> {
        let s = raw_settings(settings)?;
        self.inner
            .raw_develop(&s)
            .map(|img| img.rgba8)
            .map_err(to_js)
    }

    /// Place the open raw file as the develop worker developed it.
    pub fn place_raw_pixels(
        &mut self,
        rgba: Vec<u8>,
        width: u32,
        height: u32,
        settings: &str,
    ) -> Result<f64, JsError> {
        let s = raw_settings(settings)?;
        self.inner
            .place_raw_developed(image_of(rgba, width, height), &s)
            .map(|id| id.0 as f64)
            .map_err(to_js)
    }

    /// `redevelop`, as the develop worker developed it.
    pub fn redevelop_pixels(
        &mut self,
        id: f64,
        rgba: Vec<u8>,
        width: u32,
        height: u32,
        settings: &str,
    ) -> Result<(), JsError> {
        let s = raw_settings(settings)?;
        self.inner
            .redevelop_developed(NodeId(id as u64), image_of(rgba, width, height), &s)
            .map_err(to_js)
    }

    /// `stage_redevelop`, as the develop worker developed it.
    pub fn stage_redevelop_pixels(
        &mut self,
        id: f64,
        rgba: Vec<u8>,
        width: u32,
        height: u32,
        settings: &str,
    ) -> Result<(), JsError> {
        let s = raw_settings(settings)?;
        self.inner
            .stage_redevelop_developed(NodeId(id as u64), image_of(rgba, width, height), &s)
            .map_err(to_js)
    }

    /// Develop a layer's raw file again with new settings (one undo step).
    pub fn redevelop(&mut self, id: f64, settings: &str) -> Result<(), JsError> {
        let s = raw_settings(settings)?;
        self.inner.redevelop(NodeId(id as u64), &s).map_err(to_js)
    }

    /// The open raw file's light worked out from the picture, as JSON
    /// `[kelvin, tint]`; nothing where it cannot be read.
    pub fn raw_auto_white(&mut self) -> Option<String> {
        self.inner
            .raw_auto_white()
            .and_then(|w| serde_json::to_string(&w).ok())
    }

    /// Auto: the open raw file's tone worked out from it, from
    /// `settings` (JSON, whose white balance and colour are kept).
    pub fn raw_auto(&mut self, settings: &str) -> Result<String, JsError> {
        let s = self
            .inner
            .raw_auto(&raw_settings(settings)?)
            .map_err(to_js)?;
        serde_json::to_string(&s).map_err(|e| JsError::new(&e.to_string()))
    }

    /// The settings a layer was developed with, as JSON.
    pub fn developed_settings(&self, id: f64) -> Result<String, JsError> {
        let s = self
            .inner
            .developed_settings(NodeId(id as u64))
            .map_err(to_js)?;
        serde_json::to_string(&s).map_err(|e| JsError::new(&e.to_string()))
    }

    /// Develop a layer again with `settings` (JSON) from the open raw file,
    /// kept aside to go into the history with the others as one step.
    pub fn stage_redevelop(&mut self, id: f64, settings: &str) -> Result<(), JsError> {
        let s = raw_settings(settings)?;
        self.inner
            .stage_redevelop(NodeId(id as u64), &s)
            .map_err(to_js)
    }

    /// Let go of the staged developments without a step.
    pub fn discard_staged_develop(&mut self) {
        self.inner.discard_staged_develop()
    }

    /// Apply what was staged as one step; how many pictures it was.
    pub fn commit_staged_develop(&mut self) -> Result<u32, JsError> {
        self.inner
            .commit_staged_develop()
            .map(|n| n as u32)
            .map_err(to_js)
    }

    /// Let the open raw file go.
    pub fn raw_close(&mut self) {
        self.inner.raw_close();
    }

    /// What the last file brought in could not carry across, as a JSON
    /// array of sentences.
    pub fn import_notes(&self) -> String {
        serde_json::to_string(self.inner.import_notes()).unwrap_or_else(|_| "[]".into())
    }

    /// The names of the layers whose pictures the document lacks, as JSON.
    pub fn missing_pictures(&self) -> String {
        serde_json::to_string(&self.inner.missing_pictures()).unwrap_or_else(|_| "[]".into())
    }

    /// A Photoshop file with layers; what came across differently is
    /// then `export_notes`.
    pub fn export_psd(&mut self) -> Result<Vec<u8>, JsError> {
        let (bytes, notes) = self.inner.export_psd().map_err(to_js)?;
        self.export_notes = notes;
        Ok(bytes)
    }

    /// What the last Photoshop export carried across differently, as a
    /// JSON array of sentences.
    pub fn export_notes(&self) -> String {
        serde_json::to_string(&self.export_notes).unwrap_or_else(|_| "[]".into())
    }

    /// Pixels drawn elsewhere (a PDF's page, drawn by the PDF module)
    /// placed as a picture: `width` by `height`, RGBA with straight alpha.
    pub fn place_rgba(
        &mut self,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
        name: &str,
    ) -> Result<f64, JsError> {
        self.inner
            .place_rendered(width, height, rgba, name)
            .map(|id| id.0 as f64)
            .map_err(to_js)
    }

    /// Register a font (TrueType/OpenType bytes) under a name text blocks
    /// can use. Process-wide, so once is enough per page load.
    pub fn register_font(name: &str, bytes: &[u8]) -> Result<(), JsError> {
        Session::register_font(name, bytes.to_vec()).map_err(to_js)
    }

    /// A face added by hand: under `name`, or beside it ("Brand 2") when
    /// another face already has that name. Answers the name it is under.
    pub fn register_font_beside(name: &str, bytes: &[u8]) -> Result<String, JsError> {
        Session::register_font_beside(name, bytes.to_vec()).map_err(to_js)
    }

    /// The same of one face of a file that may hold several (a Mac's
    /// `.ttc`), by its PostScript name.
    pub fn register_font_of(name: &str, bytes: &[u8], postscript: &str) -> Result<String, JsError> {
        let face = chitrakar_render::text::face_of_collection(bytes.to_vec(), postscript);
        Session::register_font_beside(name, face).map_err(to_js)
    }

    /// The cuts a variable font holds, as JSON: `[{name, weight, italic,
    /// plain, at}]`, none for a font of one cut (see `codecs::varied`).
    pub fn font_cuts(bytes: &[u8]) -> String {
        let cuts = chitrakar_codecs::varied::cuts(bytes);
        serde_json::to_string(&cuts).unwrap_or_else(|_| "[]".into())
    }

    /// One of them as a font of its own, by its `at` said as JSON; empty
    /// where it cannot be written.
    pub fn font_cut(bytes: &[u8], at: &str) -> Vec<u8> {
        serde_json::from_str::<Vec<(String, f32)>>(at)
            .ok()
            .and_then(|at| chitrakar_codecs::varied::cut_out(bytes, &at))
            .unwrap_or_default()
    }

    /// The resolution a picture file says it was made at, or 0 when it
    /// says none (PNG, JPEG, TIFF, PSD).
    pub fn picture_dpi(bytes: &[u8]) -> f64 {
        chitrakar_codecs::picture_dpi(bytes).map_or(0.0, f64::from)
    }

    /// The names text blocks can be set in, as a JSON array.
    pub fn font_names() -> String {
        serde_json::to_string(&Session::font_names()).unwrap_or_else(|_| "[]".into())
    }

    /// The node the last command touched, or undefined. Undo hands the
    /// layer it brought back here so the selection can follow it.
    pub fn last_touched_node(&self) -> Option<f64> {
        self.inner.last_touched_node().map(|id| id.0 as f64)
    }

    /// Set the CMYK press profile from ICC bytes.
    pub fn set_cmyk_profile(&mut self, icc: &[u8]) -> Result<(), JsError> {
        self.inner.set_cmyk_profile(icc.to_vec()).map_err(to_js)
    }

    /// Show through a monitor's own profile, from ICC bytes: everything
    /// presented is taken from sRGB to that screen's numbers. A view
    /// setting — nothing about the document, or what it exports, moves.
    pub fn set_display_profile(&mut self, icc: &[u8]) -> Result<(), JsError> {
        self.inner.set_display_profile(icc).map_err(to_js)
    }

    /// Go back to showing sRGB as it is.
    pub fn clear_display_profile(&mut self) {
        self.inner.clear_display_profile();
    }

    #[wasm_bindgen(getter)]
    pub fn has_display_profile(&self) -> bool {
        self.inner.has_display_profile()
    }

    /// Toggle display soft-proofing (and gamut warning) through the press
    /// profile.
    /// Whether the frame is the composite's own sRGB, with no soft proof
    /// over it and no screen profile after it.
    pub fn frame_is_plain_srgb(&self) -> bool {
        self.inner.frame_is_plain_srgb()
    }

    pub fn set_proofing(&mut self, proof: bool, gamut_warn: bool) -> Result<(), JsError> {
        self.inner.set_proofing(proof, gamut_warn).map_err(to_js)
    }

    /// Take the press profile out again.
    pub fn clear_cmyk_profile(&mut self) {
        self.inner.clear_cmyk_profile();
    }

    #[wasm_bindgen(getter)]
    pub fn has_cmyk_profile(&self) -> bool {
        self.inner.has_cmyk_profile()
    }

    /// Serialize to `.chitra` bytes.
    pub fn save(&self) -> Result<Vec<u8>, JsError> {
        self.inner.save().map_err(to_js)
    }

    /// What the document's pictures and originals come to in memory, in
    /// bytes: past some of it a file is had in parts (`chitraFile.ts`).
    #[wasm_bindgen(getter)]
    pub fn weight(&self) -> f64 {
        let doc = self.inner.document();
        let pictures: usize = doc.resources().map(|(_, r)| r.rgba8.len()).sum();
        let originals: usize = doc.originals().map(|(_, o)| o.bytes.len()).sum();
        (pictures + originals) as f64
    }

    /// The draft kept after an edit: `.chitra` bytes without the pictures
    /// and originals, which are `draft_parts`.
    pub fn save_skeleton(&self) -> Result<Vec<u8>, JsError> {
        self.inner.save_skeleton().map_err(to_js)
    }

    /// The draft, with a gesture in flight set aside when a press is
    /// held (a drag held still) — see `Session::save_skeleton_pressed`.
    pub fn save_skeleton_pressed(&self, pressed: bool) -> Result<Vec<u8>, JsError> {
        self.inner.save_skeleton_pressed(pressed).map_err(to_js)
    }

    /// JSON: the names of the parts a skeleton leaves out.
    pub fn draft_parts(&self) -> String {
        serde_json::to_string(&self.inner.draft_parts()).unwrap_or_else(|_| "[]".into())
    }

    /// One part's bytes, by its name: laid straight into the page's memory,
    /// since a second copy in the engine's was more than there was room for.
    pub fn draft_part(&self, name: &str) -> Result<js_sys::Uint8Array, JsError> {
        self.inner
            .draft_part(name)
            .map(|b| js_sys::Uint8Array::from(b.as_slice()))
            .map_err(to_js)
    }

    /// Where the picture a part is made from lies in the engine's memory, and
    /// its size, `[at, length, width, height]`, where the part has yet to be
    /// made: for a worker to make it (`keep_part`). Empty otherwise.
    pub fn part_unmade(&self, name: &str) -> Vec<f64> {
        self.inner.part_unmade(name).map_or_else(Vec::new, |r| {
            vec![
                r.rgba8.as_ptr() as usize as f64,
                r.rgba8.len() as f64,
                f64::from(r.width),
                f64::from(r.height),
            ]
        })
    }

    /// The part made there, kept as if it had been made here.
    pub fn keep_part(&self, name: &str, png: Vec<u8>) -> bool {
        self.inner.keep_part(name, png)
    }

    /// A picture's pixels as a PNG, for the worker that makes them.
    pub fn png_of(width: u32, height: u32, rgba: &[u8]) -> Result<js_sys::Uint8Array, JsError> {
        chitrakar_codecs::encode_png(width, height, rgba)
            .map(|b| js_sys::Uint8Array::from(b.as_slice()))
            .map_err(|e| JsError::new(&e.to_string()))
    }

    /// Let go of undo steps holding pictures taken off the page, for room to
    /// save in (see `Session::let_go_of_spare_pictures`).
    pub fn let_go_of_spare_pictures(&mut self) -> bool {
        self.inner.let_go_of_spare_pictures()
    }

    /// Put a part back into a document opened from a skeleton.
    /// `coming` is how many bytes of parts are still to be put back after it.
    pub fn restore_part(&mut self, name: &str, bytes: Vec<u8>, coming: Option<f64>) -> bool {
        self.inner
            .restore_part_before(name, bytes, coming.unwrap_or(0.0) as usize)
    }

    /// Render and encode as PNG (export).
    pub fn export_png(&self) -> Result<Vec<u8>, JsError> {
        self.inner.render_png().map_err(to_js)
    }

    /// Render and encode as JPEG (export); transparency flattens onto white.
    pub fn export_jpeg(&self, quality: u8) -> Result<Vec<u8>, JsError> {
        self.inner.export_jpeg(quality).map_err(to_js)
    }

    /// PNG at `scale` pixels per document pixel, of the region
    /// `[x, y, w, h]` in document pixels — or of the whole page when `w`
    /// or `h` is zero.
    pub fn export_png_at(
        &self,
        scale: f32,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
    ) -> Result<Vec<u8>, JsError> {
        let region = (w > 0.0 && h > 0.0).then_some([x, y, w, h]);
        self.inner.render_png_at(scale, region).map_err(to_js)
    }

    /// The same as a lossless WebP, which keeps transparency as a PNG
    /// does.
    pub fn export_webp_at(
        &self,
        scale: f32,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
    ) -> Result<Vec<u8>, JsError> {
        let region = (w > 0.0 && h > 0.0).then_some([x, y, w, h]);
        self.inner
            .render_raster_at(scale, region, crate::Raster::Webp)
            .map_err(to_js)
    }

    /// The same for JPEG.
    #[allow(clippy::too_many_arguments)]
    pub fn export_jpeg_at(
        &self,
        scale: f32,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        quality: u8,
    ) -> Result<Vec<u8>, JsError> {
        let region = (w > 0.0 && h > 0.0).then_some([x, y, w, h]);
        self.inner
            .export_jpeg_at(scale, region, quality)
            .map_err(to_js)
    }

    /// Export a one-page PDF (CMYK-separated when a press profile is set).
    pub fn export_pdf(&self) -> Result<Vec<u8>, JsError> {
        self.inner.export_pdf().map_err(to_js)
    }

    /// The document's frames as the pages of one PDF, each page its
    /// frame's own size.
    pub fn export_pdf_frames(&self) -> Result<Vec<u8>, JsError> {
        self.inner.export_pdf_frames().map_err(to_js)
    }

    /// A PDF for the press: `bleed_mm` past the trim, crop marks when
    /// asked, the trim and bleed in its boxes; `frames` for a page a frame.
    pub fn export_pdf_marked(
        &self,
        frames: bool,
        bleed_mm: f32,
        crop_marks: bool,
        jpeg: u8,
    ) -> Result<Vec<u8>, JsError> {
        self.inner
            .export_pdf_marked(frames, bleed_mm, crop_marks, jpeg)
            .map_err(to_js)
    }

    /// Round the corners of the shapes named by `radius`, in one step:
    /// a rectangle's and a polygon's live, a path's sharp corners
    /// rewritten as arcs — only the anchor `anchor` when it is not
    /// negative. How many were rounded.
    pub fn round_corners(
        &mut self,
        ids: &[f64],
        radius: f32,
        anchor: i32,
    ) -> Result<usize, JsError> {
        let ids: Vec<NodeId> = ids.iter().map(|i| NodeId(*i as u64)).collect();
        self.inner
            .round_corners(&ids, radius, usize::try_from(anchor).ok())
            .map_err(to_js)
    }

    /// Cut shapes along the line from (`ax`, `ay`) to (`bx`, `by`) on
    /// the page — those named, or every visible unlocked shape when none
    /// is. The pieces, bottom first.
    pub fn knife(
        &mut self,
        ids: &[f64],
        ax: f32,
        ay: f32,
        bx: f32,
        by: f32,
    ) -> Result<Vec<f64>, JsError> {
        let ids: Vec<NodeId> = ids.iter().map(|i| NodeId(*i as u64)).collect();
        self.inner
            .knife(&ids, [ax, ay], [bx, by])
            .map(|v| v.into_iter().map(|n| n.0 as f64).collect())
            .map_err(to_js)
    }

    /// Export as SVG markup.
    /// (As bytes: a page's string holds half a gigabyte of letters at the
    /// most, and eight photographs were written as an empty file.)
    pub fn export_svg(&self) -> Result<Vec<u8>, JsError> {
        self.inner
            .export_svg()
            .map(String::into_bytes)
            .map_err(to_js)
    }

    /// The same of a box of the page (`Session::part_of_the_page`).
    pub fn export_svg_of(&self, x: f32, y: f32, w: f32, h: f32) -> Result<Vec<u8>, JsError> {
        self.inner
            .part_of_the_page(x, y, w, h)
            .and_then(|part| part.export_svg())
            .map(String::into_bytes)
            .map_err(to_js)
    }

    /// A box of the page as a PDF page of its own, bled and marked as the
    /// whole page is (`export_pdf_marked`).
    #[allow(clippy::too_many_arguments)]
    pub fn export_pdf_of(
        &self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        bleed_mm: f32,
        crop_marks: bool,
        jpeg: u8,
    ) -> Result<Vec<u8>, JsError> {
        self.inner
            .part_of_the_page(x, y, w, h)
            .and_then(|part| part.export_pdf_marked(false, bleed_mm, crop_marks, jpeg))
            .map_err(to_js)
    }

    /// The em a face is set at for each unit of a text's size
    /// (`text::em_share`).
    pub fn em_share(font: &str, bold: bool, italic: bool) -> f32 {
        chitrakar_render::text::em_share(font, bold, italic)
    }

    /// Export a print-ready CMYK TIFF (needs a loaded press profile).
    pub fn export_cmyk_tiff(&self) -> Result<Vec<u8>, JsError> {
        self.inner.export_cmyk_tiff().map_err(to_js)
    }

    /// Export an RGB TIFF with transparency (no press profile needed).
    pub fn export_rgb_tiff(&self) -> Result<Vec<u8>, JsError> {
        self.inner.export_rgb_tiff().map_err(to_js)
    }
}

fn node_ids(ids: Vec<f64>) -> Vec<NodeId> {
    ids.into_iter().map(|id| NodeId(id as u64)).collect()
}

fn to_js(e: crate::EngineError) -> JsError {
    JsError::new(&e.to_string())
}

/// The bytes of the Display P3 profile, so a screen known to be P3 — most
/// of what Apple has shipped for years — can be shown properly without
/// hunting down an .icc file for it. Any other screen wants its own
/// profile loaded from a file.
#[wasm_bindgen]
pub fn display_p3_profile() -> Vec<u8> {
    chitrakar_color::cms::display_p3_profile_bytes()
}

/// Which engine this is, for the About window: the app and the engine
/// are versioned together, and the window shows both so that a bundle
/// carrying an engine from another build says so rather than looks the
/// same.
#[wasm_bindgen]
pub fn engine_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

/// How many threads the engine's parallel work (developing a raw file)
/// runs on: the worker pool in the threaded build, once
/// `initThreadPool` has made it; one otherwise.
#[wasm_bindgen]
pub fn engine_threads() -> u32 {
    chitrakar_codecs::threads() as u32
}

/// The threaded build's pool: `initThreadPool(n)` from the page, awaited
/// once before anything parallel runs.
#[cfg(feature = "threads")]
pub use wasm_bindgen_rayon::init_thread_pool;

/// Pixels from the page, as the engine keeps a picture.
fn image_of(rgba8: Vec<u8>, width: u32, height: u32) -> chitrakar_codecs::SourceImage {
    chitrakar_codecs::SourceImage {
        width,
        height,
        rgba8,
        inks: None,
    }
}

/// Develop settings from the page.
fn raw_settings(json: &str) -> Result<crate::RawDevelop, JsError> {
    serde_json::from_str(json).map_err(|e| JsError::new(&e.to_string()))
}

/// JSON from the page, refused where a number in it is past what a
/// single-precision number holds: it came in as infinity, which a file
/// cannot say, and the document saved after it would not open again.
fn from_page<T: serde::de::DeserializeOwned>(json: &str) -> Result<T, String> {
    let value: serde_json::Value = serde_json::from_str(json).map_err(|e| e.to_string())?;
    if crate::past_f32(&value) {
        return Err("a number in it is past what the editor can hold".into());
    }
    serde_json::from_value(value).map_err(|e| e.to_string())
}

/// A camera and lens said in a line, as the export window shows it.
fn summary(capture: Option<chitrakar_doc::Capture>) -> String {
    capture.map_or(String::new(), |c| {
        // "Canon · Canon EOS 6D" says the make twice.
        let make = if c.model.starts_with(&c.make) {
            ""
        } else {
            c.make.as_str()
        };
        [make, c.model.as_str(), c.lens_model.as_str()]
            .iter()
            .filter(|s| !s.is_empty())
            .copied()
            .collect::<Vec<_>>()
            .join(" · ")
    })
}
