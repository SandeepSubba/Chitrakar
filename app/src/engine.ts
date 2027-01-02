/**
 * Typed wrapper around the WASM engine (generated bindings in ./wasm-pkg).
 *
 * The UI never mutates document state itself: it builds serde-JSON commands
 * mirroring `chitrakar_doc::Command`, sends them through `WasmSession.apply`,
 * and re-reads rendered pixels / layer state from the engine.
 */

import init, {
  WasmSession,
  display_p3_profile,
  engine_version,
} from "./wasm-pkg/chitrakar_engine";

export type NodeId = number;
/** The W3C compositing modes, which is what SVG's mix-blend-mode and
 * PDF's /BM name too, and ten of Photoshop's that neither does. */
export type BlendMode =
  | "Normal"
  | "Multiply"
  | "Screen"
  | "Overlay"
  | "Darken"
  | "Lighten"
  | "ColorDodge"
  | "ColorBurn"
  | "HardLight"
  | "SoftLight"
  | "Difference"
  | "Exclusion"
  | "Hue"
  | "Saturation"
  | "Color"
  | "Luminosity"
  | "LinearBurn"
  | "LinearDodge"
  | "VividLight"
  | "LinearLight"
  | "PinLight"
  | "Subtract"
  | "Divide"
  | "HardMix"
  | "DarkerColor"
  | "LighterColor";

/** A colour with components of its own, as opposed to one standing for a
 * swatch. */
export type SolidColor =
  | { Srgb: { r: number; g: number; b: number; a: number } }
  | { Cmyk: { c: number; m: number; y: number; k: number; a: number } };

export type AuthoredColor =
  | SolidColor
  /** A colour standing for one of the document's swatches: the name it
   * goes by, and what that name means at the moment. Changing the entry
   * in the palette changes every colour that reached for it. */
  | { Named: { name: string; means: AuthoredColor } };

export type VectorShape =
  | { Rect: { width: number; height: number; radius: number } }
  | { Ellipse: { rx: number; ry: number } }
  /** A regular polygon, or a star where `inner` is under one: `points`
   * corners (3..=100) round the ellipse of `rx` by `ry`, the first
   * straight up; a star's every other corner pulled in to `inner` of the
   * way out. Live: the count and the depth stay numbers. */
  | {
      Polygon: {
        rx: number;
        ry: number;
        points: number;
        inner: number;
        /** Each corner rounded off by an arc this wide; 0 is sharp. */
        corner: number;
      };
    }
  | {
      Path: {
        points: [number, number][];
        closed: boolean;
        smooth: boolean;
        /** Per-anchor bezier control offsets, [inX, inY, outX, outY]. Empty
         * means a plain polyline; when present they override `smooth`. */
        handles: [number, number, number, number][];
        /** Extra closed rings, filled even-odd with the main one — what a
         * boolean operation leaves behind when it makes a hole. */
        subpaths: PathRing[];
      };
    };

/** An outline of a path after its first: its anchors alone where every side
 * is straight, or with their handles (as `handles` above) where it bends. */
export type PathRing = [number, number][] | { points: [number, number][]; handles: [number, number, number, number][] };

export type Adjustment =
  | { BrightnessContrast: { brightness: number; contrast: number } }
  | { Exposure: { stops: number } }
  | {
      HueSaturation: {
        hue_degrees: number;
        saturation: number;
        lightness: number;
        /** Every colour the one hue, at a saturation of
         * `(saturation + 1) / 2`, keeping its lightness. */
        colorize: boolean;
      };
    }
  | {
      Levels: {
        in_black: number;
        in_white: number;
        gamma: number;
        out_black: number;
        out_white: number;
        /** Worked on the values a device shows; without it, as in a
         * document from before, in light. */
        shown?: boolean;
      };
    }
  | {
      /** A master curve every channel goes through, and a curve of its
       * own for each channel, run after it. An empty channel list is the
       * identity. */
      Curves: {
        points: [number, number][];
        red: [number, number][];
        green: [number, number][];
        blue: [number, number][];
      };
    }
  | {
      WhiteBalance: {
        temperature: number;
        tint: number;
        /** Its ends as far as candlelight wants, a grey kept as bright;
         * without it, as in a document from before, half a channel. */
        whole?: boolean;
      };
    }
  | { Vibrance: { amount: number } }
  /** Monochrome, mixed by hand: the weights are normalized by their own
   * total, so moving one changes the mix and not the brightness. */
  | { BlackAndWhite: { red: number; green: number; blue: number } }
  /** Every tone replaced by the colour at its own place along a ramp. */
  | { GradientMap: { stops: GradientStop[] } }
  /** Turned inside out, on the values a device shows. */
  | { Invert: { amount: number } }
  /** Each channel held to `levels` steps (read whole, 2..=255), evenly
   * spaced as a device shows them. */
  | { Posterize: { levels: number } }
  /** White or black by the brightness a pixel shows at, against
   * `level` (0..=1). */
  | { Threshold: { level: number } }
  /** A coloured glass: every colour multiplied by `color` in light and
   * mixed back in by `density` (0..=1); with `preserve_luminosity` each
   * pixel keeps its brightness. */
  /** Every colour sent where a 3D table says, read on the values a
   * device shows: `table` names the resource it is kept in, `size` its
   * grid, `name` what the `.cube` file called itself. */
  | { ColorLookup: { table: string; size: number; name: string } }
  | {
      PhotoFilter: {
        color: AuthoredColor;
        density: number;
        preserve_luminosity: boolean;
      };
    }
  /** Each channel made again from all three, in light: `red` is how
   * much of the red, green and blue that went in makes the red that
   * comes out (each -2..=2, not normalized), with `constant` added
   * after (-1..=1). Monochrome makes every channel the red row's. */
  | {
      ChannelMixer: {
        red: [number, number, number];
        green: [number, number, number];
        blue: [number, number, number];
        constant: [number, number, number];
        monochrome: boolean;
      };
    }
  /** Hue, saturation and lightness asked of one band of colour at a
   * time — six triples in red, yellow, green, cyan, blue, magenta
   * order, each a hue shift, a saturation change and a lightness
   * change. */
  | { SelectiveHsl: { bands: [number, number, number][] } }
  /** The two ends of the tone range moved without touching the middle:
   * shadows above zero opens up what is dark, highlights above zero
   * pulls back what is bright, and both run to -1 for the opposite. */
  | { ShadowsHighlights: { shadows: number; highlights: number } }
  /** The three ranges of tone pushed along the three opponent pairs —
   * cyan/red, magenta/green, yellow/blue — each triple one number per
   * pair, -1..1. Which range a pixel is in is read from its lightness,
   * and `preserve_luminosity` holds that lightness while the colour
   * moves. */
  | {
      ColorBalance: {
        shadows: [number, number, number];
        midtones: [number, number, number];
        highlights: [number, number, number];
        preserve_luminosity: boolean;
      };
    };

/** How much each channel contributes to brightness: the Rec. 709
 * weights, and the default recipe for a black-and-white conversion. */
export const LUMA: [number, number, number] = [0.2126, 0.7152, 0.0722];

export interface Transform {
  a: number;
  b: number;
  c: number;
  d: number;
  e: number;
  f: number;
}

export interface Stroke {
  color: AuthoredColor;
  width: number;
  /** Per-anchor multipliers in 0..1 scaling `width` along the path. Empty
   * means a constant width. */
  widths: number[];
  /** Lengths on and off in turn, repeating, in the shape's own units.
   * Empty is a solid line. */
  dash: number[];
  /** How far into `dash` the line starts, in the same units — a file's
   * `stroke-dashoffset`. Left out, it is nought. */
  dash_offset?: number;
  /** How the line ends where it stops, and at either end of every dash.
   * Paths only: a rect's or an ellipse's stroke is a band inside a
   * closed outline, which never stops. */
  cap: StrokeCap;
  /** How the line turns a corner. Paths only, for the same reason. */
  join: StrokeJoin;
  /** How far a mitred corner reaches before it is cut off, in half widths,
   * where a file that came in says other than four. */
  miter?: number;
  /** Which side of the outline the band lies on, for a rect or an
   * ellipse. `null` is what the shape has always been stroked as, which
   * is a band inside the edge. A path is stroked down the middle of its
   * line whatever this says. */
  align: StrokeAlign | null;
  /** What sits at the line's first point, and at its last. An open path
   * only, and where the line stops rather than where each dash does. */
  start_marker: Marker;
  end_marker: Marker;
  /** What it is painted with in place of `color`, in the units of the
   * outline's own box. */
  gradient?: Gradient | null;
}

export type Marker = "None" | "Arrow" | "Bar" | "Dot";

/** What a gradient does past the ends of its ramp — SVG's spreadMethod. */
export type GradientSpread = "Pad" | "Reflect" | "Repeat";

export type StrokeAlign = "Inside" | "Centre" | "Outside";
export type StrokeCap = "Butt" | "Round" | "Square";
export type StrokeJoin = "Miter" | "Round" | "Bevel";

export type Filter =
  | { GaussianBlur: { sigma: number } }
  | { Sharpen: { sigma: number; amount: number } }
  /** The detail alone: what is under it less its blur, on a grey of half. */
  | { HighPass: { sigma: number } }
  /** A dot screen: cells `size` across, turned `degrees`, each a black
   * dot as dark as the picture there. */
  | { Halftone: { size: number; degrees: number } }
  /** The picture turned about `center` (a share of the page), `degrees`
   * at the middle easing to none at a circle `radius` (a share of half
   * the page's shorter side) out. */
  | { Twirl: { degrees: number; radius: number; center: [number, number] } }
  /** Squeezed toward `center` for a positive `amount` (to 1), swollen
   * out from it for a negative one, inside the same circle. */
  | { Pinch: { amount: number; radius: number; center: [number, number] } }
  /** A lens's bowing taken out about the page's middle: positive draws
   * the corners in (undoing a barrel), negative pushes them out. */
  | { LensCorrection: { amount: number; center?: [number, number]; reach?: number } }
  /** Thick strokes (Kuwahara): each pixel the average of the smoothest
   * of four squares `radius` past it, so edges are kept. */
  | { OilPaint: { radius: number } }
  /** The edges dark on white, channel by channel, `amount` strong. */
  | { FindEdges: { amount: number } }
  /** Rippled glass: moved across by a sine of how far down, and down by
   * one of how far across, `amplitude` high and `wavelength` long. */
  | { Ripple: { amplitude: number; wavelength: number } }
  /** Grey relief: how light the picture is, taken as a height, lit from
   * `degrees` (the page's x axis turning with its y, so 225 is the upper
   * left), read `height` pixels either way, `amount` strong. */
  | { Emboss: { degrees: number; height: number; amount: number } }
  /** Squares of one colour each, the average of what they covered. The
   * grid is anchored in the document, so a block stays the same block
   * when the page is panned or zoomed. */
  | { Pixelate: { size: number } }
  | { MotionBlur: { distance: number; degrees: number } }
  /** A smear about a point: outward from it (zoomed: `amount` a share of
   * each pixel's distance from the centre, 0..=1) or round it (`spin`:
   * `amount` in degrees). `center` is a share of the page's width and
   * height. */
  | { RadialBlur: { amount: number; spin: boolean; center: [number, number] } }
  /** Grain: a function of where a speck sits in the document and of the
   * seed, so the same page grains the same way every time it is drawn. */
  | { Noise: { amount: number; grain: number; mono: boolean; seed: number } }
  /** The corners taken down (or brought up), measured from the middle of
   * the page in document units so it sits on the picture. */
  | { Vignette: { amount: number; radius: number; softness: number } }
  /** Noise taken out: every channel the middle value within `radius`
   * document pixels each way, so a speck goes and an edge stays. */
  | { Median: { radius: number } }
  /** Smoothed where flat, left alone at edges: a weighted average along
   * each row then down each column within `radius` document pixels, a
   * neighbour counting less the less alike it looks and not at all once
   * `threshold` (0..1, display encoding) apart. */
  | { SurfaceBlur: { radius: number; threshold: number } };

export type MaskKind =
  /** Brushed by hand: what a brush went over shows (or, inverted, hides). */
  | { Painted: { strokes: unknown[] } }
  | { Vector: { shape: VectorShape; transform: Transform } }
  /** All of it at `from`, none at `to`: along the line between them, or
   * out to the upright ellipse whose radii are how far `to` is from
   * `from` each way (radial). In the layer's parent space. */
  | { Gradient: { radial: boolean; from: [number, number]; to: [number, number] } }
  | {
      Raster: {
        resource_id: string;
        width: number;
        height: number;
        transform: Transform;
      };
    };

export interface Mask {
  kind: MaskKind;
  invert: boolean;
  /** How far the edge is softened over, in the mask's own units. Zero is
   * the hard edge a shape has. Additive: a mask written before this had
   * one, which is what its absence means. */
  feather?: number;
}

/** A live effect drawn around a layer, from the layer's own composite.
 * Offsets and blur are in the layer's parent space, so an effect follows
 * the group it is in. */
export type Effect =
  | {
      DropShadow: {
        dx: number;
        dy: number;
        blur: number;
        color: AuthoredColor;
        opacity: number;
        /** 0..0.95: the shadow held solid further out (see
         * `chitrakar_doc::spread_gain`). Absent in what older code built. */
        spread?: number;
      };
    }
  | { Outline: { width: number; color: AuthoredColor; opacity: number } }
  | {
      InnerShadow: {
        dx: number;
        dy: number;
        blur: number;
        color: AuthoredColor;
        opacity: number;
        /** The same hardening, which inside the shape is a choke. */
        spread?: number;
      };
    }
  | {
      /** The layer raised and lit (`chitrakar_doc::Effect::Bevel`):
       * `size` how far in the slope runs, `depth` how steep it is,
       * `(lx, ly)` the way to the light across the page with y down —
       * a direction, so it turns with the layer exactly — and
       * `altitude` how high it stands, in degrees. */
      Bevel: {
        size: number;
        depth: number;
        lx: number;
        ly: number;
        altitude: number;
        highlight: AuthoredColor;
        shadow: AuthoredColor;
        opacity: number;
      };
    }
  /** The layer in one colour, its soft edge and all: every pixel
   * `opacity` of the way to `color` at its own cover. */
  | { ColorOverlay: { color: AuthoredColor; opacity: number } }
  /** The layer itself out of focus: its own pixels blurred by `sigma`,
   * before a shadow or an outline is grown from it. */
  | { Blur: { sigma: number } };

/** The variant name of an effect — its single key. */
export type EffectKind = "DropShadow" | "Outline" | "InnerShadow" | "Bevel" | "ColorOverlay" | "Blur";

export function effectKind(e: Effect): EffectKind {
  return Object.keys(e)[0] as EffectKind;
}

/** The parameters an effect carries, whichever variant it is. */
export function effectBody(e: Effect): Record<string, number | AuthoredColor> {
  return Object.values(e)[0];
}

/** Justify sets every line but a paragraph's last flush to both edges of
 * a wrapping block's width; without a width it is Left. */
export type TextAlign = "Left" | "Center" | "Right" | "Justify";

/** Whether a block's paragraphs are a list, and how each is marked. */
export type TextList = "None" | "Bullet" | "Numbered";

/** A stretch of a block set differently from the rest: the same choices
 * the block itself makes, made again over a range of its text, with
 * `null` meaning "however the block does it". Offsets are into the
 * text's UTF-8 bytes, which is how the engine counts. */
export interface StyleRun {
  start: number;
  end: number;
  fill?: AuthoredColor | null;
  bold?: boolean | null;
  italic?: boolean | null;
  underline?: boolean | null;
  strike?: boolean | null;
  font?: string | null;
  /** A size of its own; the line it is on is as tall as its tallest. */
  size?: number | null;
  /** Raised off the line by this share of its own size; lowered when
   * negative. */
  baseline?: number | null;
  /** What the paragraphs it is in are, where not as the block says. */
  list?: TextList | null;
  /** Tracking of its own, in ems of its size. */
  letter_spacing?: number | null;
  /** How the paragraphs it is in are set, where not as the block is. */
  align?: TextAlign | null;
}

export interface TextSpec {
  text: string;
  size: number;
  fill: AuthoredColor;
  /** Where each line sits inside the block's own width. */
  align: TextAlign;
  /** Multiple of the font's natural line height. */
  line_height: number;
  /** Tracking, in ems, so it follows the size. */
  letter_spacing: number;
  /** Space after each paragraph (after a newline, not a wrap), in ems of
   * the size. Absent in what older code built. */
  paragraph_spacing?: number;
  /** Each paragraph an item of a list, marked in the margin. Absent in
   * what older code built, which is no list. */
  list?: TextList;
  /** The language words are broken in at a line's end, by its two letters
   * ("en"); absent or empty, words are left whole. */
  hyphens?: string;
  /** Wrap width in document pixels; zero fits the text instead. */
  width: number;
  /** The face's registered name; empty is the bundled DejaVu Sans. */
  font: string;
  /** Italic: the face's oblique twin when one is registered, else a
   * lean the rasterizer synthesizes. */
  italic: boolean;
  /** Bold: the family's "… Bold" cut when one is registered, else a
   * thickening the rasterizer synthesizes. */
  bold: boolean;
  /** A line under each line of text, and one through it. */
  underline: boolean;
  strike: boolean;
  /** Stretches of the text set differently from the rest of it. */
  runs: StyleRun[];
  /** A guide in the block's own space to set the text along, and how far
   * along it the text starts. */
  along: VectorShape | null;
  along_offset: number;
}

export interface GradientStop {
  offset: number;
  color: AuthoredColor;
}

/** Gradient geometry is in the shape's own bounding box, 0..1 per axis. */
export type Gradient =
  | {
      Linear: {
        from: [number, number];
        to: [number, number];
        stops: GradientStop[];
        /** Past the ends of the ramp. Left out, `Pad`. */
        spread?: GradientSpread;
      };
    }
  | {
      Radial: {
        center: [number, number];
        radius: number;
        stops: GradientStop[];
        /** A 2×2 matrix by rows the offset from the centre goes through
         * before its length is taken — a file's radial as it came in.
         * Left out, the identity. */
        axes?: [number, number, number, number] | null;
        /** Past the ends of the ramp. Left out, `Pad`. */
        spread?: GradientSpread;
        /** Where the rings start from, in the same units as `center` —
         * a highlight off to one side. Left out or null, the centre. */
        focus?: [number, number] | null;
      };
    }
  | {
      /** Once round `center` from `angle` degrees (clockwise on the
       * page from pointing right), in the box's units. */
      Conic: {
        center: [number, number];
        angle: number;
        stops: GradientStop[];
      };
    };

/** A gradient's stops, whichever kind it is. */
export const gradientStops = (g: Gradient): GradientStop[] =>
  "Linear" in g ? g.Linear.stops : "Radial" in g ? g.Radial.stops : g.Conic.stops;

/** What a layer does when the frame around it is given a new size. */
export type Pin = "Start" | "End" | "Middle" | "Stretch";
export interface Pinning {
  x: Pin;
  y: Pin;
}

/** One colour in the document's palette. */
export interface Swatch {
  name: string;
  color: AuthoredColor;
}

/** A layer's look without its shape, and one kept by name. */
export interface Look {
  fill: AuthoredColor | null;
  stroke: Stroke | null;
  gradient: Gradient | null;
  effects: Effect[];
  opacity: number;
  blend: BlendMode;
  /** How a block of text is set, when the look was taken off one —
   * given to text, passed over by anything else, absent otherwise. */
  text?: TextLook | null;
}
/** A block of text's own settings, without its words: what a paragraph
 * style is (`chitrakar_doc::TextLook`). */
export interface TextLook {
  font: string;
  size: number;
  bold: boolean;
  italic: boolean;
  underline: boolean;
  strike: boolean;
  align: TextAlign;
  line_height: number;
  letter_spacing: number;
  paragraph_spacing: number;
  list: TextList;
  hyphens?: string;
}
export interface KeptStyle {
  name: string;
  look: Look;
}

export type NodeKind =
  | "Group"
  | {
      Vector: {
        shape: VectorShape;
        fill: AuthoredColor | null;
        stroke: Stroke | null;
        /** Paints in place of `fill` when set. */
        gradient: Gradient | null;
      };
    }
  | { Adjustment: Adjustment }
  | { Filter: Filter }
  | { Text: TextSpec }
  | { Instance: { of: NodeId } }
  | {
      /** A frame: a group with a size of its own that cuts its contents
       * to that box and grounds it. */
      Artboard: {
        width: number;
        height: number;
        background: AuthoredColor | null;
        /** How many pixels a pixel of the frame exports as: which
         * multiple belongs to which frame is a property of the frame. A
         * file written before this reads as 1. */
        export_scale: number;
      };
    };

export interface NodePayload {
  name: string;
  kind: NodeKind;
  transform: Transform;
  opacity: number;
  visible: boolean;
  blend: BlendMode;
}

export type Command =
  | { AddNode: { parent: NodeId; index: number; node: NodePayload } }
  | { RemoveNode: { id: NodeId } }
  | { SetOpacity: { id: NodeId; opacity: number } }
  | { SetVisible: { id: NodeId; visible: boolean } }
  | { SetLocked: { id: NodeId; locked: boolean } }
  | { SetClipped: { id: NodeId; clipped: boolean } }
  | { SetPinning: { id: NodeId; pinned: Pinning } }
  | { SetBlendMode: { id: NodeId; blend: BlendMode } }
  | { SetTransform: { id: NodeId; transform: Transform } }
  | { SetKind: { id: NodeId; kind: NodeKind } }
  | { SetName: { id: NodeId; name: string } }
  /** Which kept style a layer follows, or none (`Node::style`). */
  | { SetStyleLink: { id: NodeId; style: string | null } }
  | { SetMask: { id: NodeId; mask: Mask | null } }
  | { SetEffects: { id: NodeId; effects: Effect[] } }
  | { SetDpi: { dpi: number } }
  | { SetGuides: { guides: ({ Vertical: number } | { Horizontal: number })[] } }
  | { SetSwatches: { swatches: Swatch[] } }
  | { SetSelection: { selection: Mask | null } }
  | { MoveNode: { id: NodeId; parent: NodeId; index: number } }
  /** Turn the page by any angle about its own middle and give it the size
   * it should have afterwards — what straightening a crooked horizon is
   * made of. `Session::straighten_size` answers the size. */
  | { StraightenCanvas: { degrees: number; width: number; height: number } }
  | { Batch: Command[] };

/** Mirror of `chitrakar_engine::LayerInfo`. */
export interface LayerInfo {
  id: NodeId;
  name: string;
  kind:
    | "group"
    | "vector"
    | "raster"
    | "adjustment"
    | "filter"
    | "text"
    | "paint"
    | "clone"
    | "artboard"
    | "instance";
  visible: boolean;
  opacity: number;
  blend: BlendMode;
  has_mask: boolean;
  painted_mask: boolean;
  has_effects: boolean;
  /** A picture developed from a camera's raw file the document keeps:
   * Layer › Develop again… opens it. */
  developed: boolean;
  /** Cannot be picked or moved on the canvas. */
  locked: boolean;
  /** Shows only where the layer below it does, and goes when it goes. */
  clipped: boolean;
  /** What it does when the frame around it is resized. */
  pinned: Pinning;
  /** The kept style it follows: kept again, the style's new look comes
   * to this layer too. */
  style: string | null;
  /** The layer this one is a live copy of, or 0 when it is not a copy. */
  copies: NodeId;
  depth: number;
  /** Slot in the parent group, painter's order (0 = bottom). */
  parent: NodeId;
  index: number;
  sibling_count: number;
}

export const identity = (tx = 0, ty = 0): Transform => ({
  a: 1,
  b: 0,
  c: 0,
  d: 1,
  e: tx,
  f: ty,
});

export function nodePayload(
  name: string,
  kind: NodeKind,
  tx = 0,
  ty = 0,
): NodePayload {
  return {
    name,
    kind,
    transform: identity(tx, ty),
    opacity: 1,
    visible: true,
    blend: "Normal",
  };
}

/** Parse "#rrggbb" into an sRGB authored color. */
export function hexColor(hex: string, alpha = 1): AuthoredColor {
  const n = parseInt(hex.slice(1), 16);
  return {
    Srgb: {
      r: ((n >> 16) & 0xff) / 255,
      g: ((n >> 8) & 0xff) / 255,
      b: (n & 0xff) / 255,
      a: alpha,
    },
  };
}

/** Parse "#rrggbb" into CMYK ink values (naive device conversion) — how
 * colors are authored in CMYK documents so a press profile can drive their
 * rendering and export. */
export function hexToCmykColor(hex: string, alpha = 1): AuthoredColor {
  const n = parseInt(hex.slice(1), 16);
  const r = ((n >> 16) & 0xff) / 255;
  const g = ((n >> 8) & 0xff) / 255;
  const b = (n & 0xff) / 255;
  const k = 1 - Math.max(r, g, b);
  const den = 1 - k;
  return {
    Cmyk: {
      c: den > 0 ? (1 - r - k) / den : 0,
      m: den > 0 ? (1 - g - k) / den : 0,
      y: den > 0 ? (1 - b - k) / den : 0,
      k,
      a: alpha,
    },
  };
}

/** The colour itself, with any swatch name peeled off. */
export function flatColor(color: AuthoredColor): SolidColor {
  let at = color;
  while ("Named" in at) at = at.Named.means;
  return at;
}

/** The swatch a colour stands for, if it stands for one. */
export function swatchName(color: AuthoredColor): string | null {
  return "Named" in color ? color.Named.name : null;
}

/** Render an authored color as "#rrggbb" for a color input (alpha dropped). */
/** How the open document shows an ink: through its press profile where
 * it has one, as the renderer draws it. Set by the editor for the
 * session in hand; without it an ink is shown by the plain formula. */
let inkShown: ((c: number, m: number, y: number, k: number) => ArrayLike<number>) | null = null;
export function showInksWith(session: { ink_shown(c: number, m: number, y: number, k: number): ArrayLike<number> } | null) {
  inkShown = session ? (c, m, y, k) => session.ink_shown(c, m, y, k) : null;
}

export function colorToHex(named: AuthoredColor): string {
  const color = flatColor(named);
  let c: { r: number; g: number; b: number };
  if ("Srgb" in color) c = color.Srgb;
  else {
    const { c: cy, m, y, k } = color.Cmyk;
    let shown: ArrayLike<number> | null = null;
    try {
      shown = inkShown ? inkShown(cy, m, y, k) : null;
    } catch {
      shown = null;
    }
    c =
      shown && shown.length === 3
        ? { r: shown[0], g: shown[1], b: shown[2] }
        : // The plain formula, where no document says otherwise.
          { r: (1 - cy) * (1 - k), g: (1 - m) * (1 - k), b: (1 - y) * (1 - k) };
  }
  const h = (v: number) =>
    Math.round(Math.min(1, Math.max(0, v)) * 255)
      .toString(16)
      .padStart(2, "0");
  return `#${h(c.r)}${h(c.g)}${h(c.b)}`;
}

let wasmReady: Promise<unknown> | null = null;
let wasmMemory: WebAssembly.Memory | null = null;

/** Whether this browser runs WebAssembly with SIMD, which the engine and
 * the readers are built with (`.cargo/config.toml`): the smallest module
 * that uses a SIMD instruction, asked whether it would compile. Chrome
 * and Edge 91, Firefox 89 and Safari 16.4 do. */
export function wasmSupported(): boolean {
  try {
    return WebAssembly.validate(
      new Uint8Array([
        0, 97, 115, 109, 1, 0, 0, 0, 1, 5, 1, 96, 0, 1, 123, 3, 2, 1, 0, 10, 10, 1, 8, 0, 65, 0,
        253, 15, 253, 98, 11,
      ]),
    );
  } catch {
    return false;
  }
}

/** What to say when the engine cannot run here. */
export const UNSUPPORTED =
  "This browser is too old to run Chitrakar: it needs WebAssembly with SIMD, " +
  "which Chrome and Edge have had since version 91, Firefox since 89 and Safari since 16.4. " +
  "Updating the browser, or the system it comes with, will let it open.";

/** Idempotent engine module initialization. Fails, saying why, in a
 * browser the engine cannot run in. */
export function initEngine(): Promise<unknown> {
  if (!wasmSupported()) return Promise.reject(new Error(UNSUPPORTED));
  wasmReady ??= init().then((exports) => {
    wasmMemory = (exports as { memory: WebAssembly.Memory }).memory;
    return exports;
  });
  return wasmReady;
}

/** Linear memory of the engine module (frames are read from it in place). */
export function getWasmMemory(): WebAssembly.Memory {
  if (!wasmMemory) throw new Error("engine not initialized");
  return wasmMemory;
}

export { WasmSession };

/** Half an emoji — a surrogate without its other half, as a clipboard
 * cut mid-character can carry — made the replacement character, as
 * UTF-8 makes it. */
const LONE_SURROGATE = /[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(?<![\uD800-\uDBFF])[\uDC00-\uDFFF]/g;
function wellFormed(text: string): string {
  return text.replace(LONE_SURROGATE, "\uFFFD");
}

/** A command as the engine reads it. Its strings are made whole first:
 * JSON writes half an emoji as an escape the engine refuses, and every
 * edit of a text block holding one was dropped, unsaid, with the words. */
export function commandJson(cmd: unknown): string {
  return JSON.stringify(cmd, (_key, value: unknown) => (typeof value === "string" ? wellFormed(value) : value));
}

export function sendCommand(session: WasmSession, cmd: Command): void {
  session.apply(commandJson(cmd));
}

/** Apply a command as part of a live drag gesture (see Session::preview). */
export function sendPreview(session: WasmSession, cmd: Command): void {
  session.preview(commandJson(cmd));
}

/** The Display P3 profile's own bytes, for a screen known to be P3 —
 * most of what Apple has shipped for years — without hunting down an
 * .icc file for it. */
export { display_p3_profile, engine_version };
