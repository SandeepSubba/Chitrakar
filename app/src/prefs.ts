/** Everything the app remembers about how you like to work.
 *
 * These were four localStorage keys under two different spellings
 * (`chitrakar:grid`, `chitrakar.units`) set from four places, and the
 * only way to change any of them was to find the one menu row that did
 * it. They are one object under one key now, which is what lets a
 * preferences window be a form over a value rather than a pile of
 * wires — and what stops the next setting from inventing a fifth
 * convention.
 *
 * What is *not* here: the panel's width and the toolbar's position.
 * Those are written on every frame of a drag, and a JSON blob rewritten
 * sixty times a second to remember a drag is not a preference, it is a
 * leak. They stay on their own keys.
 *
 * A preference is about the person, never the document: units, the grid
 * you work over, what export you reach for. Anything the file should
 * still say when it is opened on another machine belongs in the
 * document and goes through a `Command`.
 */

import { COMMANDS, ROW_CHORDS, asPressed, claimable, isChord, type CommandKeys, type MenuKeys } from "./commands";
import { useCallback, useEffect, useState } from "react";
import { cleanPresets, KEPT_MOST, NAME_MOST, type DevelopPreset } from "./develop";
import { ALWAYS_SHOWN, KEY_SETS, type KeySet, type Tool, type ToolKeys, isTool } from "./tools";

export type Units = "px" | "mm" | "in";
/** How the chrome is coloured: as the system says, or dark or light
 * whatever it says. */
export type Theme = "system" | "dark" | "light";
/** What one finger on the page does on a touch screen: draw, as a mouse
 * does; move the page, as in a drawing app where the pen draws; or the
 * second once a pen has touched the screen, which is how a tablet with
 * a pen is used without being asked. */
export type FingerDoes = "auto" | "draw" | "pan";
/** What the align buttons line layers up with: each other, the frame or
 * page each sits in, or the key layer — the picked one wearing the
 * handles, which stays put. */
export type AlignTo = "selection" | "page" | "key";
export type ExportFormat = "png" | "jpeg" | "webp" | "pdf" | "svg" | "tiff" | "psd";
/** A frame exports at the multiple the *frame* asks for, under a name
 * the frame gives it, so it stays a row on the menu rather than a
 * choice here — see `exportArtboard`. */
/** What leaves the document: the whole page, whatever is picked out,
 * every region kept by name — a slice each, in one press — or the page
 * once for every layer comp. */
export type ExportArea = "page" | "selection" | "regions" | "comps" | "frames";

/** A brush kept under a name: how wide, and how soft its edge. What
 * Photoshop's and Affinity's brush panels are a panel of; here a row of
 * chips over the same two numbers, since a brush is those two numbers
 * and a name. About the person, not the file — the same brushes in
 * every document — so it lives here. */
export type BrushPreset = { name: string; size: number; softness: number; /** All of it, where a brush kept before it existed does not say. */ opacity?: number };

/** An export kept by name: the four answers the export window asks
 * for, so a setup reached for often — the JPEG at 80 for the web, the
 * PNG set for an app — is one press rather than four. */
export type ExportSetup = {
  name: string;
  format: ExportFormat;
  area: ExportArea;
  scale: number;
  /** The long edge in pixels it was kept for, where it was kept for one
   * rather than a scale; absent or 0 for a scale. */
  longEdge?: number;
  jpegQuality: number;
  /** For a PDF, the press it was kept for: the bleed in mm and whether
   * it is marked. A setup kept before these were asked reads as none. */
  pdfBleed: number;
  pdfCropMarks: boolean;
  /** Sharpen for screen, whether the watermark goes on, and whether a
   * JPEG carries the camera's data, as they were when it was kept: a
   * setup kept before these were remembered leaves them as they are. */
  sharpen?: number;
  watermark?: boolean;
  cameraData?: boolean;
  /** How good a JPEG a PDF's photographs are, 0 for exactly; and whether
   * what is picked goes with what is round it, and a PNG on white. */
  pdfPictures?: number;
  around?: boolean;
  onWhite?: boolean;
};

/** What a PDF's photographs can be written as: a JPEG of this quality, or
 * exactly (0). */
export const PDF_PICTURES: readonly number[] = [92, 80, 0];

export const EXPORT_FORMATS: readonly ExportFormat[] = ["png", "jpeg", "webp", "pdf", "svg", "tiff", "psd"];

export type WheelDoes = "auto" | "zoom" | "scroll";

export type Prefs = {
  /** What the rulers and the geometry fields read in. */
  units: Units;
  /** The chrome's colours: the system's choice, or one of the two
   * outright. The page is the page under either. */
  theme: Theme;
  /** The chrome's accent — the active tool, the picked layer, the
   * buttons that say yes — as `#rrggbb`, or "" for the theme's own. */
  accent: string;
  /** What the sliders, ticks and radio dots are drawn in, or "" to
   * follow the accent. */
  sliderColor: string;
  /** How large the chrome is drawn, as a share of the standard: its
   * text and everything measured from it. The page is not scaled. */
  uiScale: number;
  /** What one finger on the page does on a touch screen. About the
   * hand and the device, so here. */
  finger: FingerDoes;
  /** What the align buttons line layers up with. A way of working, so
   * it is remembered rather than asked each time. */
  alignTo: AlignTo;
  /** In the desktop app, draw the page with the graphics card: the
   * shell keeps a mirror of the document and draws each frame there,
   * and the webview draws a frame itself whenever the card cannot draw
   * it exactly (`app/src/gpuFrames.ts`). About the machine, so here. */
  gpuFrames: boolean;
  /** How far apart the grid's lines are, in document pixels; 0 for none. */
  grid: number;
  /** Whether guides are drawn. */
  showGuides: boolean;
  /** What the wheel does over the page: a mouse's zooms and two fingers on
   * a trackpad move it, or both the one or the other. */
  wheel: WheelDoes;
  /** How near a thing has to come before it catches, in screen pixels. */
  snap: number;
  /** The brushes in hand: the vector brush's width, the paint brush's
   * width and how much of it its edge fades over — kept, as every other
   * tool's settings are, so a reload does not hand back the defaults. */
  brushWidth: number;
  paintWidth: number;
  paintSoftness: number;
  /** And how much of itself a stroke of it lays, or takes off. */
  paintOpacity: number;
  /** How far an arrow key moves a layer, and how far with shift held. */
  nudge: number;
  nudgeBig: number;
  /** Whether the open document is kept in the browser between visits. */
  keepDraft: boolean;
  /** What a new document starts as, when nothing else is asked for. */
  newWidth: number;
  newHeight: number;
  newDpi: number;
  /** What the export window opens on. */
  exportFormat: ExportFormat;
  exportArea: ExportArea;
  /** Of what is picked, the page as it shows there rather than the layers by
   * themselves. */
  exportAround: boolean;
  /** White behind a PNG or a WebP where the page has nothing, as it is
   * shown, rather than clear. */
  exportOnWhite: boolean;
  /** The face the last block of text was set in, which the next one is. */
  textFont: string;
  exportScale: number;
  /** A size asked for as its long edge in pixels — 2048 for the web,
   * whatever the photograph's own — which then stands in for the scale;
   * 0 for none. */
  exportLongEdge: number;
  /** The same for Export many photographs, on its own: a shoot sent out at
   * 900 pixels had the next page exported as small. */
  batchLongEdge: number;
  /** The kept development a batch was last made with, by name: "" for
   * the plain one. */
  batchPreset: string;
  /** Whether a JPEG goes out with how its photograph was taken (camera,
   * lens, exposure, date — never place) as its EXIF. */
  exportCameraData: boolean;
  /** How much a picture going out is sharpened for a screen: 0 (off),
   * 0.3, 0.6 or 1. */
  exportSharpen: number;
  /** A line laid on pictures going out (the Export window's PNG, JPEG
   * and WebP, and batch export): a photographer's name in a corner. */
  exportWatermark: Watermark;
  /** The develop window's sections folded away, by their headings. */
  developFolded: string[];
  /** JPEG quality, 1–100. */
  jpegQuality: number;
  /** How far a PDF runs past its trim for the press, in millimetres —
   * printers ask for three or five; 0 for a page that stops at its edge. */
  pdfBleed: number;
  /** Whether a PDF carries crop marks in a slug round its trim. */
  pdfCropMarks: boolean;
  /** How good a JPEG a PDF's photographs are written as, 0 for exactly. */
  pdfPictures: number;
  /** How far the edge of a picked region is softened, in pixels. */
  feather: number;
  /** How readily the subject pick lets go of a colour, 0–1. */
  subjectTolerance: number;
  /** Select › Subject in the browser picks by colour without offering
   * the subject model (`subject.ts`): asked for, not the default. */
  subjectQuick: boolean;
  /** A layer moved leaves its mask where it is (`set_masks_stay`). */
  masksStay: boolean;
  /** The tools put away from the rail. They are still there — behind
   * the slot at the rail's end, and on their keys — but not in the way.
   * A list of what is *hidden* rather than what is shown, so a tool
   * this version adds appears for someone whose settings predate it. */
  hiddenTools: Tool[];
  /** The tool keys rebound: the key each named tool answers to instead
   * of its default. Only what differs from the defaults is kept, so a
   * default that changes reaches everyone who did not rebind it. */
  toolKeys: ToolKeys;
  /** Whose letters the rest answer to. */
  keySet: KeySet;
  /** The command chords rebound: what each named command answers to
   * instead of the chord it shipped with. Only what differs is kept. */
  commandKeys: CommandKeys;
  /** Chords given to menu rows that ship with none, by the row's id. */
  menuKeys: MenuKeys;
  /** Which of the bar's groups of buttons are shown. Everything on them
   * is on a menu as well, so a group put away costs nothing but reach. */
  barDocument: boolean;
  barSelection: boolean;
  barZoom: boolean;
  /** The brushes kept by name. */
  brushes: BrushPreset[];
  /** The exports kept by name. */
  exportSetups: ExportSetup[];
  /** Camera raw settings kept by name, chips in the develop window. */
  developPresets: DevelopPreset[];
  /** The documents opened or saved most lately, by path, newest first.
   * Only the desktop shell has paths to keep; in a browser this stays
   * empty. About the person and the machine, which is why it is here
   * and not in any document. */
  recent: string[];
  /** The colours used most lately, newest first, as `#rrggbb`: chosen in
   * the system's picker, or given to a layer. About the person — the
   * same few colours follow them from one document to the next, which is
   * what a document's own palette is not for. */
  recentColors: string[];
};

/** How many colours the recent row keeps. */
export const RECENT_COLORS_MOST = 8;

/** `colors` with `hex` put first, spelled one way, once. */
export const withRecentColor = (colors: string[], hex: string): string[] => {
  const c = hex.toLowerCase();
  if (!/^#[0-9a-f]{6}$/.test(c)) return colors;
  return [c, ...colors.filter((o) => o !== c)].slice(0, RECENT_COLORS_MOST);
};

/** How many documents File › Open recent remembers. */
export const RECENT_MOST = 10;

/** `recent` with `path` put first: opened or saved again, it is the
 * newest, and it is in the list once. */
export const withRecent = (recent: string[], path: string): string[] =>
  [path, ...recent.filter((r) => r !== path)].slice(0, RECENT_MOST);

export const DEFAULTS: Prefs = {
  units: "px",
  theme: "system",
  accent: "",
  sliderColor: "",
  uiScale: 1,
  finger: "auto",
  alignTo: "selection",
  gpuFrames: false,
  grid: 0,
  showGuides: true,
  snap: 6,
  wheel: "auto",
  brushWidth: 8,
  paintWidth: 24,
  paintSoftness: 0.5,
  paintOpacity: 1,
  nudge: 1,
  nudgeBig: 10,
  keepDraft: true,
  newWidth: 1024,
  newHeight: 768,
  newDpi: 72,
  exportFormat: "png",
  exportArea: "page",
  exportAround: false,
  exportOnWhite: false,
  textFont: "",
  exportScale: 1,
  exportLongEdge: 0,
  batchLongEdge: 0,
  batchPreset: "",
  exportCameraData: true,
  exportSharpen: 0,
  exportWatermark: { on: false, text: "", size: 0.03, corner: "bottom-right", dark: false, opacity: 0.7 },
  developFolded: [],
  jpegQuality: 92,
  pdfBleed: 0,
  pdfCropMarks: false,
  pdfPictures: 92,
  feather: 0,
  subjectTolerance: 0.5,
  subjectQuick: false,
  masksStay: false,
  hiddenTools: [],
  toolKeys: {},
  keySet: "photoshop",
  commandKeys: {},
  menuKeys: {},
  exportSetups: [],
  developPresets: [],
  recent: [],
  recentColors: [],
  barDocument: true,
  barSelection: true,
  barZoom: true,
  // Three to start with, the way every editor's panel has a few: a
  // fine hard one, a soft wide one, and one in between.
  brushes: [
    { name: "Fine", size: 4, softness: 0.1 },
    { name: "Medium", size: 24, softness: 0.5 },
    { name: "Soft", size: 60, softness: 0.9 },
  ],
};

const KEY = "chitrakar:prefs";

/** A colour as the colour pickers give it and the stylesheet takes it. */
const HEX = /^#[0-9a-fA-F]{6}$/;

/** What reads on a colour: near-black on a light one, white on a dark
 * one, by its relative luminance — so a yellow accent's buttons do not
 * carry white labels nobody can read. */
export function onColour(hex: string): string {
  // Whichever of the two reads better: a fixed switch at a luminance of
  // 0.25 gave white labels at 3.7:1 on mid blues and reds, where the
  // dark one read at 5.
  const lum = luminance(hex);
  return contrast(lum, luminance("#10101a")) >= contrast(lum, 1) ? "#10101a" : "#ffffff";
}

/** An accent fill moved on, away from the panel it is held against,
 * until a label on it reads at four and a half to one: between a
 * luminance of about 0.18 and 0.2 neither the dark label nor the white
 * one does, and dark accents held to three to one on the dark theme
 * landed there (navy's "Export" read at 4.4). Lighter on the dark
 * theme, darker on the light one, by steps of a twentieth. */
export function labelledAccent(fill: string, light: boolean): string {
  const reads = (hex: string) => {
    const lum = luminance(hex);
    return Math.max(contrast(lum, luminance("#10101a")), contrast(lum, 1)) >= 4.5;
  };
  const rgb = [1, 3, 5].map((i) => parseInt(fill.slice(i, i + 2), 16));
  if (rgb.some((v) => Number.isNaN(v))) return fill;
  const toward = light ? 0 : 255;
  let hex = fill;
  for (let step = 1; step <= 20 && !reads(hex); step++) {
    const t = step / 20;
    hex = `#${rgb
      .map((v) => Math.round(v + (toward - v) * t).toString(16).padStart(2, "0"))
      .join("")}`;
  }
  return hex;
}

/** A colour's relative luminance, as WCAG measures it. *//** A colour's relative luminance, as WCAG measures it. */
function luminance(hex: string): number {
  const c = [1, 3, 5].map((i) => {
    const v = parseInt(hex.slice(i, i + 2), 16) / 255;
    return v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
}

function contrast(a: number, b: number): number {
  return (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05);
}

/** The accent as text on a panel of the given colour: the accent itself
 * where it reads (4.5:1, what small text needs), or as little of it
 * mixed toward white on a dark panel, black on a light one, as gets it
 * there. Amber as text on the light theme's white read at 2.2:1. */
export function accentAsText(hex: string, panel: string, least = 4.5): string {
  const ground = luminance(panel);
  const toward = ground < 0.5 ? 255 : 0;
  const rgb = [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16));
  for (let k = 0; k <= 20; k++) {
    const t = k / 20;
    const mixed = "#" + rgb.map((v) => Math.round(v + (toward - v) * t).toString(16).padStart(2, "0")).join("");
    if (contrast(luminance(mixed), ground) >= least) return mixed;
  }
  return toward ? "#ffffff" : "#000000";
}

/** The sizes the chrome can be drawn at: compact, standard, large, larger. */
export const UI_SCALES: readonly number[] = [0.9, 1, 1.125, 1.25];

/** The keys this replaced. Read once, so that a grid and a unit chosen
 * before any of this existed are still there afterwards — a preferences
 * window that silently resets what you had is worse than none. */
function legacy(): Partial<Prefs> {
  const was: Partial<Prefs> = {};
  try {
    const u = localStorage.getItem("chitrakar.units");
    if (u === "mm" || u === "in" || u === "px") was.units = u;
    const g = Number(localStorage.getItem("chitrakar:grid"));
    if (Number.isFinite(g) && g > 0) was.grid = g;
  } catch {
    // A browser that will not say is a browser with nothing to carry over.
  }
  return was;
}

/** Whatever is worth keeping out of a stored blob, defaults for the
 * rest. Every field is checked against the default's own type rather
 * than trusted: this is JSON from a disk that another version of the
 * app wrote, and a string where a number belongs would otherwise reach
 * the engine. */
export function readPrefs(): Prefs {
  let stored: unknown = null;
  try {
    stored = JSON.parse(localStorage.getItem(KEY) ?? "null");
  } catch {
    stored = null;
  }
  const from = { ...legacy(), ...(stored && typeof stored === "object" ? stored : {}) };
  const out = { ...DEFAULTS };
  for (const k of Object.keys(DEFAULTS) as (keyof Prefs)[]) {
    const v = (from as Record<string, unknown>)[k];
    if (typeof v === typeof DEFAULTS[k]) (out as Record<string, unknown>)[k] = v;
  }
  return clamp(out);
}

/** Preferences that cannot hurt anything downstream. A number typed
 * into a field arrives here before it reaches the engine, so this is
 * where a grid of -4 or a quality of 900 stops. */
export function clamp(p: Prefs): Prefs {
  const n = (v: number, lo: number, hi: number, fallback: number) =>
    Number.isFinite(v) ? Math.min(hi, Math.max(lo, v)) : fallback;
  return {
    ...p,
    // A value written by a version that offered more than these two
    // must not reach the window as an area it cannot show.
    exportArea:
      p.exportArea === "selection" || p.exportArea === "regions" || p.exportArea === "comps" || p.exportArea === "frames"
        ? p.exportArea
        : "page",
    exportFormat: EXPORT_FORMATS.includes(p.exportFormat) ? p.exportFormat : "png",
    exportAround: p.exportAround === true,
    exportOnWhite: p.exportOnWhite === true,
    textFont: typeof p.textFont === "string" ? p.textFont.slice(0, 200) : "",
    theme: p.theme === "dark" || p.theme === "light" ? p.theme : "system",
    // A colour the stylesheet can take whole, or the theme's own.
    accent: HEX.test(p.accent) ? p.accent.toLowerCase() : "",
    sliderColor: HEX.test(p.sliderColor) ? p.sliderColor.toLowerCase() : "",
    uiScale: UI_SCALES.includes(p.uiScale) ? p.uiScale : 1,
    finger: p.finger === "draw" || p.finger === "pan" ? p.finger : "auto",
    // A unit the rulers know: one they did not ("cm" written by hand, or
    // a later version's) left the page blank on every load.
    units: p.units === "mm" || p.units === "in" ? p.units : "px",
    alignTo: p.alignTo === "page" || p.alignTo === "key" ? p.alignTo : "selection",
    grid: n(Math.round(p.grid), 0, 512, 0),
    snap: n(Math.round(p.snap), 0, 64, 6),
    wheel: (["auto", "zoom", "scroll"] as const).find((w) => w === p.wheel) ?? "auto",
    brushWidth: n(p.brushWidth, 1, 64, 8),
    paintWidth: n(p.paintWidth, 1, 1000, 24),
    paintSoftness: n(p.paintSoftness, 0, 1, 0.5),
    paintOpacity: n(p.paintOpacity, 0.01, 1, 1),
    nudge: n(p.nudge, 0.1, 100, 1),
    nudgeBig: n(p.nudgeBig, 0.1, 1000, 10),
    newWidth: n(Math.round(p.newWidth), 1, 30000, 1024),
    newHeight: n(Math.round(p.newHeight), 1, 30000, 768),
    newDpi: n(Math.round(p.newDpi), 1, 9600, 72),
    // Zero is not a scale but the set — 1×, 2× and 3× in one press —
    // and the window never hands it to the engine as one.
    exportScale: p.exportScale === 0 ? 0 : n(p.exportScale, 0.05, 16, 1),
    exportCameraData: p.exportCameraData !== false,
    exportSharpen: [0, 0.3, 0.6, 1].includes(p.exportSharpen) ? p.exportSharpen : 0,
    exportWatermark: cleanWatermark(p.exportWatermark),
    developFolded: Array.isArray(p.developFolded)
      ? p.developFolded.filter((t): t is string => typeof t === "string").slice(0, 32)
      : [],
    batchPreset: typeof p.batchPreset === "string" ? p.batchPreset.slice(0, 200) : "",
    // None, or a whole number of pixels a long edge can be.
    exportLongEdge:
      typeof p.exportLongEdge === "number" && p.exportLongEdge > 0
        ? n(Math.round(p.exportLongEdge), 16, 16384, 0)
        : 0,
    batchLongEdge:
      typeof p.batchLongEdge === "number" && p.batchLongEdge > 0
        ? n(Math.round(p.batchLongEdge), 16, 16384, 0)
        : 0,
    jpegQuality: n(Math.round(p.jpegQuality), 1, 100, 92),
    // The engine keeps a bleed to 25 mm as well; held here so the field
    // does not show what will not be written.
    pdfBleed: n(p.pdfBleed, 0, 25, 0),
    pdfPictures: PDF_PICTURES.includes(p.pdfPictures as number) ? (p.pdfPictures as number) : 92,
    feather: n(p.feather, 0, 200, 0),
    subjectTolerance: n(p.subjectTolerance, 0, 1, 0.5),
    // Only names that are tools, each once, and never the one tool the
    // rail cannot do without. `typeof []` is "object" and so is
    // `typeof null`, which is why the field-by-field read above is not
    // enough here.
    hiddenTools: Array.isArray(p.hiddenTools)
      ? p.hiddenTools.filter(
          (t, i, all) => isTool(t) && t !== ALWAYS_SHOWN && all.indexOf(t) === i,
        )
      : [],
    // Only named commands, one chord each, each chord once, and
    // nothing that only says the default again.
    commandKeys: (() => {
      const out: CommandKeys = {};
      const raw = p.commandKeys;
      if (!raw || typeof raw !== "object") return out;
      const seen = new Set<string>();
      for (const [id, chord] of Object.entries(raw as Record<string, unknown>)) {
        const known = COMMANDS.find((c) => c.id === id);
        // An empty chord is a command given none, on purpose.
        if (known && chord === "") {
          out[known.id] = "";
          continue;
        }
        if (!known || !isChord(chord) || seen.has(chord)) continue;
        if (known.chord === chord) continue;
        // A chord the Keys page would not give (a bare letter, which is a
        // tool's), as it will be pressed: kept from a hand-edited value,
        // or from before "shift+!" was read as Shift+1, one press ran a
        // tool and the command both.
        if (!claimable(asPressed(chord))) continue;
        seen.add(chord);
        out[known.id] = chord;
      }
      return out;
    })(),
    // Rows by id, a chord each that a row may take, each chord once.
    menuKeys: (() => {
      const out: MenuKeys = {};
      const raw = p.menuKeys;
      if (!raw || typeof raw !== "object") return out;
      const seen = new Set<string>();
      for (const [row, chord] of Object.entries(raw as Record<string, unknown>)) {
        if (typeof chord !== "string" || !row || row.length > 80) continue;
        // (None, for a row that ships with one.)
        if (chord === "" && row in ROW_CHORDS) out[row] = "";
        if (!claimable(chord) || seen.has(chord)) continue;
        seen.add(chord);
        out[row] = chord;
      }
      return out;
    })(),
    keySet: KEY_SETS.find((s) => s === p.keySet) ?? DEFAULTS.keySet,
    // One character each, each key once. (One that says what its tool has
    // in the letters in use is kept: it says something else in the others.)
    toolKeys: (() => {
      const out: ToolKeys = {};
      const raw = p.toolKeys;
      if (!raw || typeof raw !== "object") return out;
      const seen = new Set<string>();
      for (const [t, k] of Object.entries(raw as Record<string, unknown>)) {
        if (!isTool(t) || typeof k !== "string") continue;
        const key = k.toLowerCase();
        if (!/^[a-z0-9]$/.test(key) || seen.has(key)) continue;
        seen.add(key);
        out[t] = key;
      }
      return out;
    })(),
    // Each setup a name and four answers the window can take; names
    // each once; anything else is dropped rather than offered.
    developPresets: cleanPresets(p.developPresets),
    exportSetups: Array.isArray(p.exportSetups)
      ? p.exportSetups
          .filter(
            (e): e is ExportSetup =>
              !!e &&
              typeof e === "object" &&
              typeof e.name === "string" &&
              e.name.trim() !== "" &&
              EXPORT_FORMATS.includes(e.format) &&
              typeof e.scale === "number" &&
              typeof e.jpegQuality === "number",
          )
          .filter(once())
          .slice(0, KEPT_MOST)
          .map((e) => ({
            name: e.name.slice(0, NAME_MOST),
            format: e.format,
            area:
              e.area === "selection" || e.area === "regions" || e.area === "comps" || e.area === "frames"
                ? e.area
                : "page",
            scale: e.scale === 0 ? 0 : n(e.scale, 0.05, 16, 1),
            ...(typeof e.longEdge === "number" && e.longEdge >= 16
              ? { longEdge: n(Math.round(e.longEdge), 16, 16384, 2048) }
              : {}),
            jpegQuality: n(Math.round(e.jpegQuality), 1, 100, 92),
            pdfBleed: typeof e.pdfBleed === "number" ? n(e.pdfBleed, 0, 25, 0) : 0,
            pdfCropMarks: e.pdfCropMarks === true,
            ...([0, 0.3, 0.6, 1].includes(e.sharpen as number) ? { sharpen: e.sharpen } : {}),
            ...(typeof e.watermark === "boolean" ? { watermark: e.watermark } : {}),
            ...(typeof e.cameraData === "boolean" ? { cameraData: e.cameraData } : {}),
            ...(PDF_PICTURES.includes(e.pdfPictures as number) ? { pdfPictures: e.pdfPictures } : {}),
            ...(typeof e.around === "boolean" ? { around: e.around } : {}),
            ...(typeof e.onWhite === "boolean" ? { onWhite: e.onWhite } : {}),
          }))
      : [],
    // Paths each once, as many as the menu shows.
    // Colours each once, spelled one way, as many as the row shows.
    recentColors: Array.isArray(p.recentColors)
      ? p.recentColors
          .filter((c): c is string => typeof c === "string" && /^#[0-9a-f]{6}$/i.test(c))
          .map((c) => c.toLowerCase())
          .filter((c, i, all) => all.indexOf(c) === i)
          .slice(0, RECENT_COLORS_MOST)
      : [],
    recent: Array.isArray(p.recent)
      ? p.recent
          .filter((r): r is string => typeof r === "string" && r !== "")
          .filter((r, i, all) => all.indexOf(r) === i)
          .slice(0, RECENT_MOST)
      : [],
    // Each brush a name and two numbers within what the brush takes,
    // names each once; anything else on the list is dropped rather than
    // handed to a tool.
    brushes: Array.isArray(p.brushes)
      ? p.brushes
          .filter(
            (b): b is BrushPreset =>
              !!b &&
              typeof b === "object" &&
              typeof b.name === "string" &&
              b.name.trim() !== "" &&
              typeof b.size === "number" &&
              typeof b.softness === "number",
          )
          .filter(once())
          .slice(0, KEPT_MOST)
          .map((b) => ({
            name: b.name.slice(0, NAME_MOST),
            size: n(Math.round(b.size), 1, 1000, 24),
            softness: n(b.softness, 0, 1, 0.5),
            opacity: n(b.opacity ?? 1, 0.01, 1, 1),
          }))
      : [],
  };
}

/** A filter keeping each name's first: by a set, since asked of every
 * other one (findIndex), twenty thousand brushes took four seconds a
 * start. */
function once<T extends { name: string }>() {
  const seen = new Set<string>();
  return (x: T) => (seen.has(x.name) ? false : (seen.add(x.name), true));
}

export function writePrefs(p: Prefs) {
  try {
    // What this build does not know is carried through as it was: a
    // newer version's settings, stored beside these, were erased by an
    // older tab the moment it wrote — and every tab writes when another
    // changes a setting.
    let kept: Record<string, unknown> = {};
    try {
      const stored = JSON.parse(localStorage.getItem(KEY) ?? "null");
      if (stored && typeof stored === "object" && !Array.isArray(stored)) {
        for (const [k, v] of Object.entries(stored as Record<string, unknown>)) {
          if (!(k in DEFAULTS)) kept[k] = v;
        }
      }
    } catch {
      kept = {};
    }
    // In one order whatever the build: in its own (the keys it does not
    // know first, then its defaults'), two builds open side by side never
    // wrote the same text, and each answered the other's write with one
    // of its own, hundreds a second, for as long as both stood open.
    const merged: Record<string, unknown> = { ...kept, ...p };
    const text = JSON.stringify(
      Object.fromEntries(Object.keys(merged).sort().map((k) => [k, merged[k]])),
    );
    // Only what changed: written back unchanged, an answer to another
    // tab's change would be one more change for it to answer.
    if (localStorage.getItem(KEY) !== text) localStorage.setItem(KEY, text);
  } catch {
    // Out of room, or a browser told not to. The app works the same
    // this session; it just starts over on the next one.
  }
}

/** The preferences, and a way to change one or many of them. Held in
 * one state so a window that sets six at once is one render, and
 * written out whenever it changes. */
export function usePrefs() {
  const [prefs, setAll] = useState<Prefs>(readPrefs);
  useEffect(() => writePrefs(prefs), [prefs]);
  // Another tab's change is taken up here as it is made. Without it each
  // tab wrote back the whole of what it had read when it opened, so a
  // colour used in one tab threw away the export setups, brushes and
  // presets kept in another since.
  useEffect(() => {
    const taken = (e: StorageEvent) => {
      if (e.key !== KEY && e.key !== null) return;
      // Only when something did change: read afresh, the same settings
      // were new objects, and an open Export window took its watermark's
      // for a change and began its encoding again at every write.
      const next = readPrefs();
      setAll((p) => (JSON.stringify(p) === JSON.stringify(next) ? p : next));
    };
    window.addEventListener("storage", taken);
    return () => window.removeEventListener("storage", taken);
  }, []);
  // A patch, or a patch worked out from the preferences as they are
  // when it lands — for a change made after waiting on something, by
  // which time the ones it was read from may not be the ones there are.
  const set = useCallback(
    (patch: Partial<Prefs> | ((p: Prefs) => Partial<Prefs>)) =>
      setAll((p) => clamp({ ...p, ...(typeof patch === "function" ? patch(p) : patch) })),
    [],
  );
  const reset = useCallback(() => setAll((p) => withSettingsReset(p)), []);
  return { prefs, set, reset };
}

/** What a person has kept by name, which putting the settings back
 * leaves alone: brushes, export setups, develop presets, the files and
 * colours used lately, the watermark's words. "Put everything back"
 * erased them all with no question and no undo. */
const KEPT_BY_NAME = ["brushes", "exportSetups", "developPresets", "recent", "recentColors", "exportWatermark"] as const;

/** The settings as they came, and what is kept by name as it is. */
export function withSettingsReset(p: Prefs): Prefs {
  const kept = Object.fromEntries(KEPT_BY_NAME.map((k) => [k, p[k]])) as Partial<Prefs>;
  return { ...DEFAULTS, ...kept };
}

/** Where a watermark can stand. */
export const WATERMARK_CORNERS = ["bottom-right", "bottom-left", "top-right", "top-left", "middle"] as const;

/** A line laid on pictures going out. `size` is its height against the
 * picture's shorter side, so it reads the same at any size. */
export type Watermark = {
  on: boolean;
  text: string;
  size: number;
  corner: (typeof WATERMARK_CORNERS)[number];
  dark: boolean;
  opacity: number;
};

/** A watermark read from somewhere that might say anything. */
export function cleanWatermark(x: unknown): Watermark {
  const o = (x && typeof x === "object" ? x : {}) as Record<string, unknown>;
  const num = (v: unknown, lo: number, hi: number, d: number) =>
    typeof v === "number" && Number.isFinite(v) ? Math.min(hi, Math.max(lo, v)) : d;
  return {
    on: o.on === true,
    text: typeof o.text === "string" ? o.text.slice(0, 200) : "",
    size: num(o.size, 0.01, 0.2, 0.03),
    corner: WATERMARK_CORNERS.includes(o.corner as Watermark["corner"]) ? (o.corner as Watermark["corner"]) : "bottom-right",
    dark: o.dark === true,
    opacity: num(o.opacity, 0.05, 1, 0.7),
  };
}

/** What the engine is handed for `set_output_watermark`: the line, or
 * nothing when it is off or says nothing. */
export function watermarkJson(w: Watermark): string {
  if (!w.on || !w.text.trim()) return "";
  // Its words made whole first: half an emoji is written as an escape
  // the engine refuses, and the watermark was left off without a word.
  const text = w.text.replace(/[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(?<![\uD800-\uDBFF])[\uDC00-\uDFFF]/g, "\uFFFD");
  return JSON.stringify({ text, size: w.size, corner: w.corner, dark: w.dark, opacity: w.opacity });
}
