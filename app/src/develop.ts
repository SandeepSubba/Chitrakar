/** The develop window's arithmetic, kept apart from the window so it can
 * be tried without a browser (`e2e/develop.test.mjs`): the settings and
 * their defaults, the named lights, the temperature slider's scale, and
 * the histogram and clipping read off the developed preview. */

/** How a camera's raw file is developed: `RawDevelop` in the engine. */
export type RawSettings = {
  /** Kelvin and tint; absent for the camera's own. */
  white?: [number, number];
  exposure: number;
  contrast: number;
  highlights: number;
  shadows: number;
  whites: number;
  blacks: number;
  vibrance: number;
  saturation: number;
  /** Presence: contrast in the middle tones, edge-aware, -100 to 100. */
  clarity: number;
  /** Presence: the veil of air taken off (or put on), -100 to 100. */
  dehaze: number;
  /** Detail: unsharp mask on the brightness, 0 to 150. */
  sharpen: number;
  /** Detail: edge-aware smoothing, 0 to 100. */
  noise: number;
  /** Detail: noise reduction of the colour, 0 to 100 (Lightroom's Color;
   * `noise` is its Luminance). Absent follows `noise`, as one slider did
   * both before there were two. */
  color_noise?: number;
  /** Detail: how much of the sharpening is kept to edges, 0 (everywhere)
   * to 100 (only the steepest), so a smooth sky's grain is left as it is.
   * Lightroom's Masking. */
  masking: number;
  /** Leave off the lens corrections the file carries (a Fuji's RAF). */
  uncorrected?: boolean;
  /** The lens profile the corrections came from when it was developed
   * (lensfun's name), kept as a record: another device without it can
   * say so. */
  lens_profile?: string;
  /** Take out the colour fringes of a lens nothing else corrects them
   * for, measured from the photograph itself (Lightroom's "Remove
   * chromatic aberration"). */
  fringe?: boolean;
  /** Defringe: the colour taken out of purple, and of green, along strong
   * edges, nought to 100 each. Absent is none. */
  defringe?: [number, number];
  /** The tones a camera's own pictures have, under the rest: on for a new
   * development, off for one made before there was such a curve. */
  curve?: boolean;
  /** The tone curve drawn in the window, and one a channel: `[in, out]`
   * points from nought to one, as a Curves layer keeps them. Absent is
   * straight. */
  tone_curve?: [number, number][];
  red_curve?: [number, number][];
  green_curve?: [number, number][];
  blue_curve?: [number, number][];
  /** The colour mixer: hue, saturation and luminance, -100 to 100, for
   * each of the eight bands in `MIXER_BANDS`. Absent is untouched. */
  mixer?: [number, number, number][];
  /** Colour grading: `[hue, saturation, luminance]` for each zone (hue in
   * degrees, saturation 0 to 100, luminance -100 to 100), how far they
   * run into each other and where they divide. Absent is none. */
  grading?: Grading;
};

export type GradeZone = "shadows" | "midtones" | "highlights" | "global";
export type Grading = Record<GradeZone, [number, number, number]> & { blending: number; balance: number };
export const GRADE_ZONES: GradeZone[] = ["shadows", "midtones", "highlights", "global"];
export const NO_GRADING: Grading = {
  shadows: [0, 0, 0],
  midtones: [0, 0, 0],
  highlights: [0, 0, 0],
  global: [0, 0, 0],
  blending: 50,
  balance: 0,
};

/** Grading read from somewhere that might say anything: each zone three
 * numbers held to their ranges, blending and balance to theirs; a grading
 * that asks for nothing is none. */
export function cleanGrading(x: unknown): Grading | undefined {
  if (!x || typeof x !== "object") return undefined;
  const o = x as Record<string, unknown>;
  const num = (v: unknown, d: number, lo: number, hi: number) =>
    typeof v === "number" && Number.isFinite(v) ? Math.min(hi, Math.max(lo, v)) : d;
  const zone = (v: unknown): [number, number, number] => {
    const a = Array.isArray(v) ? v : [];
    return [((num(a[0], 0, -1e6, 1e6) % 360) + 360) % 360, num(a[1], 0, 0, 100), num(a[2], 0, -100, 100)];
  };
  const g: Grading = {
    shadows: zone(o.shadows),
    midtones: zone(o.midtones),
    highlights: zone(o.highlights),
    global: zone(o.global),
    blending: num(o.blending, 50, 0, 100),
    balance: num(o.balance, 0, -100, 100),
  };
  // Blending and Balance set before any zone is tinted are kept too:
  // dropped with the rest, each slid back to where it began.
  // And a hue picked with no saturation yet, as the engine keeps one
  // (`Grading::unset`): dropped, the saturation taken to nothing and back
  // came up red.
  return GRADE_ZONES.some((z) => g[z][0] !== 0 || g[z][1] !== 0 || g[z][2] !== 0) || g.blending !== 50 || g.balance !== 0
    ? g
    : undefined;
}

/** The colour mixer's bands, as Lightroom names them, with a colour to
 * draw each slider in. */
export const MIXER_BANDS: [string, string][] = [
  ["Red", "#e5484d"],
  ["Orange", "#f76b15"],
  ["Yellow", "#ffc53d"],
  ["Green", "#30a46c"],
  ["Aqua", "#12a594"],
  ["Blue", "#3e63dd"],
  ["Purple", "#8e4ec6"],
  ["Magenta", "#d6409f"],
];

/** The mixer read from somewhere that might say anything: eight bands of
 * three numbers held to -100..100; anything else, or all nought, is none. */
export function cleanMixer(x: unknown): [number, number, number][] | undefined {
  if (!Array.isArray(x) || x.length !== 8) return undefined;
  const out: [number, number, number][] = [];
  for (const band of x) {
    if (!Array.isArray(band) || band.length !== 3 || !band.every((v) => typeof v === "number" && Number.isFinite(v))) {
      return undefined;
    }
    out.push(band.map((v: number) => Math.min(100, Math.max(-100, v))) as [number, number, number]);
  }
  return out.some((b) => b.some((v) => v !== 0)) ? out : undefined;
}

/** The four drawn curves' names in the settings. */
export const CURVE_KEYS = ["tone_curve", "red_curve", "green_curve", "blue_curve"] as const;
export type CurveKey = (typeof CURVE_KEYS)[number];

/** What the develop window starts from: the size, the camera's own
 * white balance as a temperature and tint, and whether the file carries
 * lens corrections. */
export type RawInfo = {
  width: number;
  height: number;
  asShot: [number, number];
  lens?: boolean;
  /** The lens profile the corrections came from (lensfun's name for the
   * lens), where the file carried none of its own. */
  lensProfile?: string;
};

export const RAW_DEFAULTS: RawSettings = {
  exposure: 0,
  contrast: 0,
  highlights: 0,
  shadows: 0,
  whites: 0,
  blacks: 0,
  vibrance: 0,
  saturation: 0,
  clarity: 0,
  dehaze: 0,
  sharpen: 0,
  noise: 0,
  color_noise: 0,
  masking: 0,
  curve: true,
};

/** What a raw file opens at: Colour noise at Lightroom's own 25, which takes
 * the speckle of an indoor photograph and leaves what is coloured; at none,
 * every evening's pictures came in blotched. Kept apart from the defaults a
 * picture developed before is read with. */
export const RAW_FIRST: RawSettings = { ...RAW_DEFAULTS, color_noise: 25 };

/** Settings kept by name, to be given to another photograph in one
 * press: a look, or a way a camera's files want developing. About the
 * person, so kept in `prefs` rather than in a document. */
export type DevelopPreset = { name: string; settings: RawSettings };

/** What each setting can be, as the engine holds it to. */
const RANGES: Record<Exclude<keyof RawSettings, "white" | "uncorrected" | "lens_profile" | "fringe" | "defringe" | "color_noise" | "curve" | "mixer" | "grading" | CurveKey>, [number, number]> = {
  exposure: [-5, 5],
  contrast: [-100, 100],
  highlights: [-100, 100],
  shadows: [-100, 100],
  whites: [-100, 100],
  blacks: [-100, 100],
  vibrance: [-100, 100],
  saturation: [-100, 100],
  clarity: [-100, 100],
  dehaze: [-100, 100],
  sharpen: [0, 150],
  noise: [0, 100],
  masking: [0, 100],
};

/** Settings as a layer or a kept preset holds them, filled out with the
 * defaults — except that a picture developed before colour noise had a
 * slider of its own reduced it with Noise, and goes on doing so: the
 * default of 0 laid under it took that away on Develop again. */
export function withDefaults(settings: Partial<RawSettings>): RawSettings {
  return {
    ...RAW_DEFAULTS,
    ...settings,
    color_noise: settings.color_noise ?? settings.noise ?? RAW_DEFAULTS.color_noise,
  };
}

/** Settings read from somewhere that might say anything (a kept preset,
 * a file): each a number within what it can be, else its default; a
 * white balance of two numbers, else the camera's own. */
export function cleanSettings(x: unknown): RawSettings {
  const o = (x && typeof x === "object" ? x : {}) as Record<string, unknown>;
  const out = { ...RAW_DEFAULTS };
  for (const [k, [lo, hi]] of Object.entries(RANGES) as [keyof typeof RANGES, [number, number]][]) {
    const v = o[k];
    if (typeof v === "number" && Number.isFinite(v)) out[k] = Math.min(hi, Math.max(lo, v));
  }
  const w = o.white;
  if (Array.isArray(w) && w.length === 2 && w.every((v) => typeof v === "number" && Number.isFinite(v))) {
    out.white = [Math.min(25000, Math.max(2000, w[0])), Math.min(150, Math.max(-150, w[1]))];
  }
  if (o.uncorrected === true) out.uncorrected = true;
  if (o.fringe === true) out.fringe = true;
  // A preset kept before there were two follows its one slider.
  if (typeof o.color_noise === "number" && Number.isFinite(o.color_noise)) {
    out.color_noise = Math.min(100, Math.max(0, o.color_noise));
  } else {
    out.color_noise = out.noise;
  }
  const d = o.defringe;
  if (Array.isArray(d) && d.length === 2 && d.every((v) => typeof v === "number" && Number.isFinite(v))) {
    const kept = d.map((v) => Math.min(100, Math.max(0, v))) as [number, number];
    if (kept[0] > 0 || kept[1] > 0) out.defringe = kept;
  }
  if (typeof o.curve === "boolean") out.curve = o.curve;
  for (const k of CURVE_KEYS) {
    const points = cleanCurve(o[k]);
    if (points) out[k] = points;
  }
  const mixer = cleanMixer(o.mixer);
  if (mixer) out.mixer = mixer;
  const grading = cleanGrading(o.grading);
  if (grading) out.grading = grading;
  return out;
}

/** A drawn curve read from somewhere that might say anything: two to
 * thirty-two points, each two numbers held to nought to one, in order of
 * their input; anything else, or the straight line, is no curve. */
export function cleanCurve(x: unknown, editing = false): [number, number][] | undefined {
  if (!Array.isArray(x) || x.length < 2 || x.length > 32) return undefined;
  const points: [number, number][] = [];
  for (const p of x) {
    if (!Array.isArray(p) || p.length !== 2 || !p.every((v) => typeof v === "number" && Number.isFinite(v))) {
      return undefined;
    }
    points.push([Math.min(1, Math.max(0, p[0])), Math.min(1, Math.max(0, p[1]))]);
  }
  points.sort((a, b) => a[0] - b[0]);
  // A straight line of more than its two ends is one being drawn — a
  // point just added on it, to be moved next — and is kept while it is:
  // dropped, "+" added nothing and the arrows moved the end instead.
  if (editing && points.length > 2) return points;
  return straightCurve(points) ? undefined : points;
}

/** Whether a curve, its points in order, is the diagonal from corner to
 * corner. One whose ends lie on it short of a corner is not: it is flat
 * past them, and lifts the blacks or holds the whites. */
export function straightCurve(points: [number, number][]): boolean {
  return (
    points.every(([a, b]) => Math.abs(a - b) < 1e-6) &&
    points[0][0] < 1e-6 &&
    points[points.length - 1][0] > 1 - 1e-6
  );
}

/** Each channel taken to its own ends, from the developed preview's
 * histogram: a thousandth of the picture left outside at each end, so a
 * speck of dust is not what decides where a channel's black is. What
 * pulls a colour cast out without being told what is grey — a channel
 * curve each, two points, the plainest curve that says it; a channel
 * with nothing to stretch is left straight. */
export function autoChannels(h: Histogram): Partial<Record<CurveKey, [number, number][]>> {
  const ends = (bins: Uint32Array): [number, number] | null => {
    let total = 0;
    for (const n of bins) total += n;
    if (total === 0) return null;
    const cut = total / 1000;
    let lo = 0;
    for (let seen = 0; lo < 255 && seen + bins[lo] <= cut; lo++) seen += bins[lo];
    let hi = 255;
    for (let seen = 0; hi > 0 && seen + bins[hi] <= cut; hi--) seen += bins[hi];
    return hi - lo >= 8 ? [lo / 255, hi / 255] : null;
  };
  const out: Partial<Record<CurveKey, [number, number][]>> = {};
  for (const [key, bins] of [["red_curve", h.r], ["green_curve", h.g], ["blue_curve", h.b]] as const) {
    const e = ends(bins);
    if (e && (e[0] > 0.004 || e[1] < 0.996)) out[key] = [[e[0], 0], [e[1], 1]];
  }
  return out;
}

/** Kept presets as they are read back: a name each, once, and settings
 * that are settings. */
/** How many settings, brushes or setups are kept by name, and how long a
 * name may be. */
export const KEPT_MOST = 200;
export const NAME_MOST = 120;

export function cleanPresets(x: unknown): DevelopPreset[] {
  if (!Array.isArray(x)) return [];
  const seen = new Set<string>();
  const out: DevelopPreset[] = [];
  for (const p of x) {
    if (!p || typeof p !== "object") continue;
    const { name, settings } = p as { name?: unknown; settings?: unknown };
    if (typeof name !== "string" || name.trim() === "" || seen.has(name)) continue;
    seen.add(name);
    out.push({ name: name.slice(0, NAME_MOST), settings: cleanSettings(settings) });
    // As many as anybody keeps: thousands made every start wait.
    if (out.length >= KEPT_MOST) break;
  }
  return out;
}

/** The same values, read to a part in a hundred thousand: a curve's
 * point kept as 0.30000014734 came back from the engine as 0.30000016,
 * and the preset it was kept as never showed as the one in use. */
function near(a: unknown, b: unknown): boolean {
  if (typeof a === "number" && typeof b === "number") return Math.abs(a - b) <= 1e-5;
  if (Array.isArray(a) && Array.isArray(b)) return a.length === b.length && a.every((v, i) => near(v, b[i]));
  if (a && b && typeof a === "object" && typeof b === "object") {
    const ka = Object.keys(a as object);
    const kb = Object.keys(b as object);
    return (
      ka.length === kb.length &&
      ka.every((k) => near((a as Record<string, unknown>)[k], (b as Record<string, unknown>)[k]))
    );
  }
  return a === b;
}

/** Whether settings are a preset's: every one the same. */
export function samePreset(p: DevelopPreset, s: RawSettings): boolean {
  const keys = Object.keys(RANGES) as (keyof typeof RANGES)[];
  const white = (a?: [number, number], b?: [number, number]) => (!a && !b) || (!!a && !!b && near(a, b));
  return (
    keys.every((k) => near(p.settings[k], s[k])) &&
    white(p.settings.white, s.white) &&
    !!p.settings.uncorrected === !!s.uncorrected &&
    !!p.settings.fringe === !!s.fringe &&
    near(p.settings.color_noise ?? p.settings.noise, s.color_noise ?? s.noise) &&
    JSON.stringify(p.settings.defringe ?? [0, 0]) === JSON.stringify(s.defringe ?? [0, 0]) &&
    !!p.settings.curve === !!s.curve &&
    CURVE_KEYS.every((k) => near(p.settings[k] ?? null, s[k] ?? null)) &&
    near(p.settings.mixer ?? null, s.mixer ?? null) &&
    near(p.settings.grading ?? null, s.grading ?? null)
  );
}

/** Lightroom's names for a light, and what they are. */
export const LIGHTS: [string, [number, number] | null][] = [
  ["As shot", null],
  // Daylight is a little off the lamps' line that nought is, to the green,
  // which a tint of ten takes out: at none, a grey card in the sun came out
  // greenish.
  ["Daylight", [5500, 10]],
  ["Cloudy", [6500, 10]],
  ["Shade", [7500, 10]],
  ["Tungsten", [2850, 0]],
  ["Fluorescent", [3800, 20]],
  ["Flash", [5500, 10]],
];

/** Which named light settings are, "As shot" or "Custom" else. */
export function lightOf(s: RawSettings): string {
  if (!s.white) return "As shot";
  const [k, t] = s.white;
  return LIGHTS.find(([, w]) => w && w[0] === k && w[1] === t)?.[0] ?? "Custom";
}

/** Temperature rides its slider in mireds (a million over kelvin), where
 * a step is a step of colour: 2000 K and 2500 K are as far apart as
 * 5000 K and 10000 K. The slider runs 0 to 1000. */
const MIRED_WARM = 1e6 / 2000;
const MIRED_COOL = 1e6 / 25000;
export const kelvinToSlider = (k: number) =>
  ((MIRED_WARM - 1e6 / k) / (MIRED_WARM - MIRED_COOL)) * 1000;
/** And back, to the nearest 50 K. */
export const sliderToKelvin = (p: number) =>
  Math.round(1e6 / (MIRED_WARM - (p / 1000) * (MIRED_WARM - MIRED_COOL)) / 50) * 50;

/** A temperature moved by `steps` of 50 K (the steps a temperature is
 * kept in), held to the slider's 2000 K to 25000 K: what an arrow key
 * does, where a step of the slider itself can be less than 50 K and
 * round back to where it was. */
export const stepKelvin = (k: number, steps: number) =>
  Math.min(25000, Math.max(2000, Math.round(k / 50) * 50 + steps * 50));

/** A picture's histogram, a count per level per channel, and how much of
 * it is clipped: any channel at 255 (a highlight with nothing left in
 * it), or every channel at 0 (a shadow with nothing in it). */
export type Histogram = {
  r: Uint32Array;
  g: Uint32Array;
  b: Uint32Array;
  /** Fractions of the picture. */
  high: number;
  low: number;
};

export function histogram(rgba: Uint8ClampedArray | Uint8Array): Histogram {
  const r = new Uint32Array(256);
  const g = new Uint32Array(256);
  const b = new Uint32Array(256);
  let high = 0;
  let low = 0;
  const n = Math.floor(rgba.length / 4);
  for (let i = 0; i < n * 4; i += 4) {
    const [pr, pg, pb] = [rgba[i], rgba[i + 1], rgba[i + 2]];
    r[pr]++;
    g[pg]++;
    b[pb]++;
    if (pr === 255 || pg === 255 || pb === 255) high++;
    else if (pr === 0 && pg === 0 && pb === 0) low++;
  }
  return { r, g, b, high: n ? high / n : 0, low: n ? low / n : 0 };
}

/** Paint what is clipped over a picture, in place: highlights red, shadows
 * blue — the colours every raw developer has used for it. */
export function markClipping(rgba: Uint8ClampedArray | Uint8Array, high: boolean, low: boolean) {
  for (let i = 0; i < rgba.length; i += 4) {
    const [pr, pg, pb] = [rgba[i], rgba[i + 1], rgba[i + 2]];
    if (high && (pr === 255 || pg === 255 || pb === 255)) {
      rgba[i] = 255;
      rgba[i + 1] = 0;
      rgba[i + 2] = 0;
    } else if (low && pr === 0 && pg === 0 && pb === 0) {
      rgba[i] = 0;
      rgba[i + 1] = 80;
      rgba[i + 2] = 255;
    }
  }
}

/** The histogram drawn: each channel as a filled curve, added together
 * so where all three agree it is white, as Lightroom draws it. Heights
 * are taken against the tallest level but the two ends, which a clipped
 * picture piles up in and would flatten everything else. */
export function drawHistogram(ctx: CanvasRenderingContext2D, h: Histogram, w: number, ht: number) {
  ctx.clearRect(0, 0, w, ht);
  let top = 1;
  for (const ch of [h.r, h.g, h.b]) for (let i = 1; i < 255; i++) top = Math.max(top, ch[i]);
  ctx.globalCompositeOperation = "lighter";
  const colours: [Uint32Array, string][] = [
    [h.r, "rgba(230, 60, 60, 0.85)"],
    [h.g, "rgba(60, 200, 80, 0.85)"],
    [h.b, "rgba(70, 110, 240, 0.85)"],
  ];
  for (const [ch, colour] of colours) {
    ctx.fillStyle = colour;
    ctx.beginPath();
    ctx.moveTo(0, ht);
    for (let i = 0; i < 256; i++) {
      // The square root: a level with a hundredth as many pixels still shows.
      const v = Math.min(1, Math.sqrt(ch[i] / top));
      ctx.lineTo((i / 255) * w, ht - v * ht);
    }
    ctx.lineTo(w, ht);
    ctx.closePath();
    ctx.fill();
  }
  ctx.globalCompositeOperation = "source-over";
}
