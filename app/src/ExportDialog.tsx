/** Getting the picture out, in one window.
 *
 * This replaced thirteen rows on the File menu — PNG, PNG at 2×, PNG at
 * 3×, the same three again for what is picked, this artboard, every
 * artboard, JPEG, SVG, PDF, PDF of the frames, TIFF — which is a menu
 * doing a dialog's job. Every one of them was a guess made in advance
 * and then frozen into a row: 92 was the JPEG quality because somebody
 * typed 92 once, and there was no way to ask for 80.
 *
 * What the window adds over those rows is the thing Affinity and
 * Photoshop both put at the bottom of theirs: the size of the file
 * before you commit to it. Theirs is an estimate. This one is not — the
 * bytes are encoded in-process, so the number shown is the number of
 * bytes that will land on the disk, which is what makes a quality
 * slider worth dragging.
 *
 * Beside the settings is the picture, and it is the same bytes again:
 * the encode that gives the size is handed to the browser to decode, so
 * a JPEG at quality 5 shows its blocks before it is taken, which is the
 * one thing a number cannot tell you. A PDF and a TIFF the browser
 * cannot show, and for those the page is drawn as the engine draws it,
 * labelled as such — the picture, not the file.
 *
 * Three things decide an export and they are asked in the order that
 * matters: what form it takes, how much of the page goes, and how big.
 * Everything a format cannot do is disabled rather than hidden, so the
 * window does not change shape under the pointer — the reason a choice
 * is unavailable is more useful than its absence.
 */

import { chipHold, chipKeys } from "./chipKeys";
import { KEPT_MOST } from "./develop";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { WasmSession } from "./engine";
import { watermarkJson, type ExportArea, type ExportFormat, type ExportSetup, type Prefs } from "./prefs";
import { WatermarkRow } from "./WatermarkRow";
import { NumberField } from "./NumberField";
import { said } from "./imports";
import { enterMeansGo } from "./dialogKeys";
import { macWords } from "./commands";

/** As far as the engine scales a page going out (`render_scaled`). */
const MOST_SCALE = 16;
/** The least scale the engine draws at (`MIN_EXPORT_SCALE`): a long edge
 * of 16 on a page 20,000 wide was said 16 × 1 and written 20 × 1. */
const LEAST_SCALE = 0.001;
import { fileSafe, forgetReadyShare, ShareAgain, type Outgoing } from "./files";

/** What each format is called, what it writes, and what it can do.
 *
 * `scales` is whether the format is pixels at all: a PDF and an SVG
 * carry shapes, and asking one for "2×" is asking a question the file
 * has no place to record. `area` is whether anything but the whole page
 * can leave that way, which is the same distinction seen from the other
 * side. */
const FORMATS: Record<
  ExportFormat,
  {
    label: string;
    ext: string;
    mime: string;
    /** Whether a scale multiplier means anything. */
    scales: boolean;
    /** Whether it can carry less than the whole page. */
    area: boolean;
    /** Whether it can carry what is picked, as a page of that size. */
    picked?: boolean;
    /** Whether a browser can show the file itself, so the preview can
     * be the very bytes that will be written. */
    shows: boolean;
    note: string;
  }
> = {
  png: {
    label: "PNG",
    ext: "png",
    mime: "image/png",
    scales: true,
    area: true,
    shows: true,
    note: "Lossless, keeps transparency.",
  },
  jpeg: {
    label: "JPEG",
    ext: "jpg",
    mime: "image/jpeg",
    scales: true,
    area: true,
    shows: true,
    note: "Lossy, and transparency flattens onto white.",
  },
  webp: {
    label: "WebP",
    ext: "webp",
    mime: "image/webp",
    scales: true,
    area: true,
    shows: true,
    note: "Lossless and keeps transparency, like a PNG — usually smaller.",
  },
  pdf: {
    label: "PDF",
    ext: "pdf",
    mime: "application/pdf",
    scales: false,
    area: false,
    picked: true,
    shows: false,
    note: "Vectors stay vectors.",
  },
  svg: {
    label: "SVG",
    ext: "svg",
    mime: "image/svg+xml",
    scales: false,
    area: false,
    picked: true,
    shows: true,
    note: "Markup. Adjustment layers, most filters and clone layers cannot go this way.",
  },
  tiff: {
    label: "TIFF",
    ext: "tif",
    mime: "image/tiff",
    scales: false,
    area: false,
    shows: false,
    note: "RGB with transparency; CMYK when a press profile is loaded, every colour separated through it afresh: black type is four inks there. A PDF keeps the inks as they were given, and a CMYK picture’s own where no adjustment or effect is laid on it; what is healed or cloned on one is separated afresh.",
  },
  psd: {
    label: "PSD",
    ext: "psd",
    mime: "image/vnd.adobe.photoshop",
    scales: false,
    area: false,
    shows: false,
    note: "Layers for Photoshop: groups, names, opacity, blend modes, hidden layers and clipping, as Photoshop's own. Text and shapes go as pixels, and adjustments as pictures of what they do.",
  },
};

const SCALES = [0.5, 1, 2, 3];
/** How much a picture going out is sharpened for a screen, by name. */
const SHARPEN_FOR_SCREEN: [string, number][] = [
  ["Off", 0],
  ["Low", 0.3],
  ["Standard", 0.6],
  ["High", 1],
];
/** The set an asset pipeline wants: one press, three files, named
 * `@1x`, `@2x` and `@3x`. Kept in the preference as a scale of zero,
 * which is not a scale, and never reaches the engine as one. */
const SET = [1, 2, 3];

/** A count of bytes as a person reads it. */
function inBytes(n: number): string {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(0)} kB`;
  return `${(n / (1024 * 1024)).toFixed(1)} MB`;
}

/** Above this many pixels the size is not worked out until it is asked
 * for. Encoding is synchronous and on the same thread as the window, so
 * a nine-megapixel page re-encoded on every drag of the quality slider
 * would freeze the very control being dragged.
 * ponytail: a fixed ceiling, not a measurement — move the encode to a
 * worker if this ever needs to be live at print sizes. */
const AUTO_LIMIT = 4_000_000;

export function ExportDialog({
  session,
  prefs,
  setPrefs,
  fileName,
  hasRegion,
  selectionBounds,
  pickedIds,
  pickedName,
  pickedWorksUnder,
  hasIcc,
  keptRegions,
  keptComps,
  frames,
  write,
  share,
  onClose,
}: {
  session: WasmSession;
  prefs: Prefs;
  setPrefs: (p: Partial<Prefs>) => void;
  fileName: () => string;
  /** Whether a *region* is picked out of the page — ants on the canvas.
   * Not the same question as whether layers are picked, and the two
   * leave by different doors: a region goes out in the shape it was
   * picked in, layers go out as the box that holds them. */
  hasRegion: boolean;
  /** The picked layers' box, when there is no region but there are layers. */
  selectionBounds: () => [number, number, number, number] | null;
  /** The picked layers, whose photograph's camera an export of what is
   * picked carries (not the bottom photograph on the page). */
  pickedIds: () => number[];
  /** The name of the one layer picked, for its file's. */
  pickedName: string | null;
  /** Whether all that is picked only changes what is under it. */
  pickedWorksUnder: () => boolean;
  /** Whether a press profile is loaded — the only way a TIFF can go. */
  hasIcc: boolean;
  /** The regions kept by name, in the order the engine holds them: a
   * slice each, when the area asked for is all of them. */
  keptRegions: string[];
  /** The layer comps, in the order the engine holds them: the page once
   * for each, when the area asked for is all of them. */
  keptComps: string[];
  /** The frames that show, in the order they stand on the page, each a page
   * of its own: with what lies over it on the page and is not in it. */
  frames: { id: number; name: string; box: [number, number, number, number]; over: string[] }[];
  /** Write the files out, the way the platform writes them; false is a
   * panel cancelled, a failure throws. */
  write: (files: Outgoing[]) => Promise<boolean>;
  /** Hand the files to the system's share sheet instead, where the
   * device has one; absent where it does not. */
  share?: (files: Outgoing[]) => Promise<boolean>;
  onClose: () => void;
}) {
  /** Whether this window is still up: a write it began can end after it
   * was put away and another opened. */
  const open = useRef(true);
  const format = prefs.exportFormat;
  const spec = FORMATS[format];
  const asked: ExportArea =
    spec.area || (spec.picked && (prefs.exportArea === "selection" || prefs.exportArea === "frames"))
      ? prefs.exportArea
      : "page";
  // Regions only where there are some, and only in a format that can
  // carry less than the whole page: a setup kept when there were
  // regions must not ask a PDF for one now.
  const area: ExportArea =
    (asked === "regions" && keptRegions.length === 0) ||
    (asked === "comps" && keptComps.length === 0) ||
    (asked === "frames" && frames.length === 0)
      ? "page"
      : asked;
  /** Layers picked, and only they going out (no region): their own
   * photograph's camera is what the file carries. */
  const pickedOnly = area === "selection" && !hasRegion;
  /** The layers by themselves, on nothing: with what lay over and under them
   * in the box, a logo went out with a piece of the poster behind it, and of
   * six photographs in a pile each was the top one's picture. */
  // (Nor what only changes what is under it, which by itself is nothing.)
  const alone = pickedOnly && !prefs.exportAround && !pickedWorksUnder();
  const canBeClear = format === "png" || format === "webp";
  // eslint-disable-next-line react-hooks/exhaustive-deps
  const halfClear = useMemo(() => JSON.parse(session.half_clear()) as string[], [session]);
  /** The layers shown whose blend is one of Photoshop's own. */
  const beyondSvg = useMemo(
    () =>
      (JSON.parse(session.layers_json()) as { name: string; blend: string; visible: boolean }[])
        .filter((l) => l.visible && ["LinearBurn", "LinearDodge", "VividLight", "LinearLight", "PinLight", "Subtract", "Divide", "HardMix", "DarkerColor", "LighterColor"].includes(l.blend))
        .map((l) => l.name),
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [session],
  );
  /** A region goes out in the shape it was picked in, clear round it. */
  const hasRegionShape = (area === "selection" && hasRegion) || area === "regions";
  // eslint-disable-next-line react-hooks/exhaustive-deps
  const pageIsClear = useMemo(() => session.page_is_clear(), [session]);
  /** The names a file each is written for, when the area is one of the
   * two that write several: the regions, or the comps. */
  // (Two frames of a name are told apart by a number: the second file wrote
  // over the first.)
  const frameNames = useMemo(() => {
    const had = new Map<string, number>();
    return frames.map(({ name }) => {
      const n = (had.get(name) ?? 0) + 1;
      had.set(name, n);
      return n > 1 ? `${name} ${n}` : name;
    });
  }, [frames]);
  // (A PDF is one file with a page for each frame.)
  const framesApart = area === "frames" && format !== "pdf";
  const many: string[] = area === "regions" ? keptRegions : area === "comps" ? keptComps : framesApart ? frameNames : [];
  const boxes = useMemo(
    () => new Map<number, [number, number, number, number] | null>(),
    // Nothing on the page changes while the window is over it.
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [session, keptRegions.join("\u0000"), session.width, session.height],
  );
  /** A kept region's box, worked out by encoding nothing: the engine
   * knows where it is, and the window only needs its size. Nothing for
   * a region that is not on the page. */
  const regionBox = (at: number): [number, number, number, number] | null => {
    if (area === "frames") {
      const f = frames[at]?.box;
      return f ? [0, 0, f[2] - f[0], f[3] - f[1]] : null;
    }
    // Asked of the engine once: a region that is a matte is looked at
    // over the whole page, and every render asked of each several times.
    const had = boxes.get(at);
    if (had !== undefined) return had;
    // The box the engine exports the region in, whichever the format.
    const b = session.region_export_box(at);
    const box: [number, number, number, number] | null = b.length === 4 ? [0, 0, b[2], b[3]] : null;
    boxes.set(at, box);
    return box;
  };
  /** Which of `many` are written: every comp, and every region that is
   * on the page. One off it used to stop the whole write at the first
   * file, so a region that was there was never written either. */
  const ats: number[] = many.map((_, i) => i).filter((i) => area !== "regions" || regionBox(i) !== null);
  /** How many kept regions are on the page, whichever area is chosen. */
  const onPageRegions = area === "frames" ? keptRegions.length : keptRegions.filter((_, i) => regionBox(i) !== null).length;
  /** The regions left out for being off the page, said by name. */
  const offPage: string[] = area === "regions" ? many.filter((_, i) => !ats.includes(i)) : [];
  /** Every slice that will be written, with where it is among `many`,
   * or one file with no name of its own. `null` is the whole page or
   * what is picked out. */
  const slices: [string | null, number | null][] = many.length > 0 ? ats.map((i) => [many[i], i]) : [[null, null]];
  /** The first slice, which stands for the rest in what is shown. */
  const first: number | null = many.length > 0 ? (ats[0] ?? null) : null;
  /** Whether the set is asked for rather than one size. */
  const set = spec.scales && prefs.exportScale === 0;
  /** A long edge asked for in pixels, which stands in for the scale. */
  const longEdge = spec.scales && !set ? prefs.exportLongEdge : 0;
  /** The page's own size, which everything shown is worked out from. */
  const [pageW, pageH] = [session.width, session.height];

  /** What is exported at its own size: the page, or the box a picked
   * region sits in, since a region is exported in the shape it was
   * picked in. */
  const baseSize = (): [number, number] => {
    if (area === "frames" && !framesApart) return [frames[0].box[2] - frames[0].box[0], frames[0].box[3] - frames[0].box[1]];
    if (area === "regions" || framesApart) {
      // The first slice stands for the set here, as the first of the
      // `@1x` set does: they are different sizes and the window has one
      // line to say it in.
      const box = first === null ? null : regionBox(first);
      if (box) return [box[2] - box[0], box[3] - box[1]];
    }
    if (area === "selection") {
      const box = selectionBounds();
      if (box) return [box[2] - box[0], box[3] - box[1]];
    }
    return [pageW, pageH];
  };
  const [baseW, baseH] = baseSize();
  /** The largest scale a long edge can ask for: sixteen times, and no
   * more than what can be held at once (30,000 a side, or WebP's 16,383,
   * and a hundred megapixels). Held to sixteen times alone, a long edge
   * typed past it was shown as "as large as it goes" at a size the
   * window then refused. */
  /** A side at a scale in whole pixels, worked out as the engine works it
   * out — in single precision — so the size said is the size written:
   * worked out in double, a long edge of 175 said 122 across and wrote 123. */
  const px = (side: number, k: number) =>
    Math.max(1, Math.round(Math.fround(Math.fround(side) * Math.fround(Math.max(LEAST_SCALE, k)))));
  /** A picture drawn whole at the size it goes out (the formats that
   * are pixels), which the engine's memory has to hold at once. */
  const drawnWhole = format === "png" || format === "jpeg" || format === "webp" || format === "tiff";
  const sharpening = (format === "png" || format === "jpeg" || format === "webp") && prefs.exportSharpen > 0;
  /** Whether the engine has room for a picture this size now. The
   * browser gives it 4 GB, less what the document holds, which is far
   * under the hundred megapixels a page may be: a 48-megapixel photo
   * with a watermark, a Set's @3x and a long edge "as large as it goes"
   * were all offered here and then refused for memory once pressed. */
  /** At the scale it is drawn at: a picked badge sixteen times over is
   * not a page at one, and its shadow reaches sixteen times as far. */
  const roomFor = (w: number, h: number, k: number) => !drawnWhole || session.export_fits(w, h, k, sharpening);
  const heldScale = (w: number, h: number) => {
    let k = Math.min(
      MOST_SCALE,
      (format === "webp" ? 16383 : 30000) / Math.max(1, w, h),
      Math.sqrt(100_000_000 / Math.max(1, w * h)),
    );
    // Each side is rounded to whole pixels, and rounded up both can come
    // to a hair past a hundred megapixels: an A4 page "as large as it
    // goes" was 8409 × 11893, which the same window then refused.
    for (let i = 0; i < 64; i++) {
      const across = px(w, k);
      const down = px(h, k);
      if (across * down <= 100_000_000) break;
      k *= 1 - 1 / Math.max(across, down);
    }
    // And as large as the memory left will draw.
    for (let i = 0; i < 40 && !roomFor(px(w, k), px(h, k), k); i++) k *= 0.95;
    return k;
  };
  /** The one scale everything shown is worked out at; the set's other
   * two are multiples of it. A long edge is a scale worked out from
   * the size, so 2048 is 2048 whatever the photograph was. */
  const scale =
    spec.scales && !set
      ? longEdge > 0
        ? Math.min(heldScale(baseW, baseH), longEdge / Math.max(1, baseW, baseH))
        : prefs.exportScale
      : 1;
  /** A long edge further than the engine will scale to: what goes out is
   * as long as it can be, and the window says so rather than promising
   * 4000 and writing 3200. */
  const capped = longEdge > 0 && !set && longEdge / Math.max(1, baseW, baseH) > heldScale(baseW, baseH);
  /** The scale a slice is written at: a long edge is each kept
   * region's own, since they are different sizes; anything else is the
   * one scale. */
  const scaleFor = (at: number | null): number => {
    if (longEdge > 0 && !set && (area === "regions" || framesApart) && at !== null) {
      const box = regionBox(at);
      if (box) {
        const [bw, bh] = [box[2] - box[0], box[3] - box[1]];
        return Math.min(heldScale(bw, bh), longEdge / Math.max(1, bw, bh));
      }
    }
    return scale;
  };
  /** The long edge a slice comes out at, which its file is named for. */
  const edgeOf = (at: number | null): number => {
    if (at !== null && (area === "regions" || framesApart)) {
      const box = regionBox(at);
      if (box) return px(Math.max(box[2] - box[0], box[3] - box[1]), scaleFor(at));
    }
    return Math.max(outW, outH);
  };
  /** Every scale that will be written. */
  const scales = set ? SET : [scale];
  /** What will actually be written, in pixels. */
  const [outW, outH] = [
    px(baseW, scale),
    px(baseH, scale),
  ];

  /** Every file's size, for the regions each its own: judged by the
   * first region alone, a page-sized second region at 3× was refused only
   * once it was pressed, and at 2× encoded 48 megapixels unasked. */
  const slicesOut: [number, number][] =
    (area === "regions" || framesApart) && ats.length > 0
      ? ats.map((i) => {
          const b = regionBox(i);
          const k = scaleFor(i);
          return b
            ? [px(b[2] - b[0], k), px(b[3] - b[1], k)]
            : [outW, outH];
        })
      : // Each comp is the page once: counted once, eight comps of a
        // four-megapixel page were encoded unasked on every change.
        area === "comps" && keptComps.length > 0
        ? keptComps.map((): [number, number] => [outW, outH])
        : [[outW, outH]];
  const allPixels = slicesOut.reduce((n, [w, h]) => n + w * h, 0);

  /** Whether this combination can be exported at all, and why not. */
  const refuses = (): string | null => {
    if (many.length > 0 && ats.length === 0) {
      return many.length === 1
        ? `The region “${many[0]}” is not on the page.`
        : "None of the kept regions is on the page.";
    }
    if (area === "selection" && !hasRegion && !selectionBounds()) {
      return pickedIds().length === 0 ? "Nothing is picked." : "Nothing of what is picked is on the page.";
    }
    // The engine's own limits (`canvas_fits`: 30,000 a side, 100
    // megapixels), and WebP's, which holds no more than 16,383 a side:
    // asked for and refused here, before the export is pressed, rather
    // than after it with a size the window never showed. It said 16,384
    // for every format, so a 20,000-wide page could not be exported at
    // all from here, though Quick export wrote it.
    const most = set ? 3 : 1;
    const side = format === "webp" ? 16383 : 30000;
    // Each file by its own size and scale: a banner's width beside a tall
    // region's height was a picture nobody was making, and too large.
    const files = slicesOut.map(([w, h], i) => ({
      w: w * most,
      h: h * most,
      at: (area === "regions" || framesApart ? scaleFor(ats[i] ?? null) : scale) * most,
    }));
    const past = files.find(({ w, h }) => w > side || h > side || w * h > 100_000_000);
    if (past) {
      return `That comes to ${past.w.toLocaleString()} × ${past.h.toLocaleString()}, which is past what can be held at once (${side.toLocaleString()} a side${
        format === "webp" ? " in a WebP" : ""
      }, ${(100).toLocaleString()} megapixels).`;
    }
    const tight = files.find(({ w, h, at }) => !roomFor(w, h, at));
    if (tight) {
      // Advice the window can follow: a format drawn only at its own size
      // (TIFF) has no long edge or scale to lower, and was told to.
      return `That comes to ${tight.w.toLocaleString()} × ${tight.h.toLocaleString()}, more than there is memory left to draw at once with this document open. ${
        spec.scales
          ? `Make it smaller (a long edge, or a lower scale)${set ? ", or export one size at a time" : ""}.`
          : spec.area
            ? "Export a smaller area (a selection or a frame), or save and reopen the document to free memory."
            : "Save and reopen the document to free memory, or choose a format that can be made smaller (PNG, JPEG, WebP)."
      }`;
    }
    return null;
  };
  const refusal = refuses();

  /** The bytes, made once and used for both the size shown and the file
   * written — so what the window says and what lands are the same
   * encode, not two that might differ. */
  const encodePlain = useCallback(
    (scale: number, slice: number | null = null): Uint8Array => {
      if (slice !== null && area === "frames") {
        const [x0, y0, x1, y1] = frames[slice].box;
        const [w, h] = [x1 - x0, y1 - y0];
        if (format === "svg") return session.export_svg_of(x0, y0, w, h);
        return format === "webp"
          ? session.export_webp_at(scale, x0, y0, w, h)
          : format === "jpeg"
            ? session.export_jpeg_at(scale, x0, y0, w, h, prefs.jpegQuality)
            : session.export_png_at(scale, x0, y0, w, h);
      }
      if (slice !== null && area === "comps") {
        return format === "webp"
          ? session.comp_webp(slice, scale)
          : format === "jpeg"
            ? session.comp_jpeg(slice, scale, prefs.jpegQuality)
            : session.comp_png(slice, scale);
      }
      if (slice !== null) {
        // A JPEG of a region is the box that holds it, on white — the
        // shape has nowhere to go. (It used to be a PNG's bytes under a
        // name ending .jpg.)
        return format === "webp"
          ? session.kept_region_webp(slice, scale)
          : format === "jpeg"
            ? session.kept_region_jpeg(slice, scale, prefs.jpegQuality)
            : session.kept_region_png(slice, scale);
      }
      return encodeOne(scale);
    },
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [session, format, area, frames, hasRegion, prefs.jpegQuality, selectionBounds],
  );
  /** A JPEG goes out saying how its photograph was taken — the camera,
   * the lens, the exposure, when; never where — unless asked not to. In
   * the encode, so the size shown is the size written. */
  /** Whether the format is pixels, which sharpening for the screen is for. */
  const pixels = format === "png" || format === "jpeg" || format === "webp";
  // Each file made once for these settings: the size beside them was
  // worked out by encoding, and Export then encoded everything again —
  // a PSD of two thousand layers froze the window twice over.
  const encodeAt = useMemo(() => {
    const made = new Map<string, Uint8Array>();
    return (scale: number, slice: number | null = null): Uint8Array => {
      const key = `${scale}|${slice}`;
      const kept = made.get(key);
      if (kept) return kept;
      // Sharpened for the screen around this encode alone, and put back
      // after, so no other export is sharpened by what this window asked.
      session.set_output_sharpen(pixels ? prefs.exportSharpen : 0);
      session.set_output_watermark(pixels ? watermarkJson(prefs.exportWatermark) : "");
      session.set_output_on_white(canBeClear && prefs.exportOnWhite);
      let bytes: Uint8Array;
      // A frame by itself, but where something lies over it: then as the page
      // shows it there.
      const byItself = slice !== null && area === "frames" && frames[slice].over.length === 0 ? [frames[slice].id] : alone ? pickedIds() : null;
      try {
        if (byItself) session.only_these(new Float64Array(byItself));
        bytes = encodePlain(scale, slice);
      } finally {
        if (byItself) session.all_again();
        session.set_output_sharpen(0);
        session.set_output_watermark("");
        session.set_output_on_white(false);
      }
      // A comp's camera is its own photograph's, asked with the comp shown.
      const out =
        format === "jpeg" && prefs.exportCameraData
          ? slice !== null && area === "comps"
            ? session.comp_jpeg_with_capture(slice, bytes)
            : pickedOnly
              ? session.jpeg_with_capture_of(bytes, new Float64Array(pickedIds()))
              : session.jpeg_with_capture(bytes)
          : bytes;
      made.set(key, out);
      return out;
    };
  }, [area, alone, canBeClear, encodePlain, format, frames, pixels, pickedOnly, pickedIds, prefs.exportCameraData, prefs.exportOnWhite, prefs.exportSharpen, prefs.exportWatermark, session]);
  /** How many layers a Photoshop file draws, each alone over the page. */
  const layerCount = useMemo(() => {
    try {
      return (JSON.parse(session.layers_json()) as unknown[]).length;
    } catch {
      return 1;
    }
  }, [session]);
  /** How many layers a PDF draws a page-sized picture for: a soft mask
   * for each mask and each shadow, glow or outline, and the page under
   * each adjustment or filter. Six masked and
   * shadowed photographs held the window fourteen seconds after PDF was
   * pressed, encoded without being asked. */
  const softCount = useMemo(() => {
    try {
      // And an adjustment or a filter, which goes in as the page it makes
      // of what is under it: one Exposure layer held the window three
      // seconds after PDF was pressed.
      return (
        JSON.parse(session.layers_json()) as { has_mask?: boolean; has_effects?: boolean; kind?: string }[]
      ).filter((l) => l.has_mask || l.has_effects || l.kind === "adjustment" || l.kind === "filter" || beyondSvg.length > 0).length;
    } catch {
      return 0;
    }
  }, [session]);
  /** The sides of the page its artwork comes to and does not go past as far as
   * the bleed asked for: a photograph the size of the page was printed with a
   * white rim, and nothing had said so. */
  const bareSides = useMemo((): string[] => {
    if (format !== "pdf" || !(prefs.pdfBleed > 0) || area !== "page") return [];
    try {
      const shown = (JSON.parse(session.layers_json()) as { id: number; visible: boolean; depth: number; kind: string }[]).filter(
        (l) => l.visible && l.depth === 0 && l.kind !== "adjustment" && l.kind !== "filter",
      );
      const [w, h, past] = [session.width, session.height, (prefs.pdfBleed / 25.4) * (session.dpi || 72) * 0.9];
      let [left, top, right, foot] = [Infinity, Infinity, -Infinity, -Infinity];
      for (const l of shown) {
        const b = session.drawn_bounds_of(l.id);
        if (b.length !== 4) continue;
        left = Math.min(left, b[0]!);
        top = Math.min(top, b[1]!);
        right = Math.max(right, b[0]! + b[2]!);
        foot = Math.max(foot, b[1]! + b[3]!);
      }
      return [
        left < 1 && left > -past ? "left" : "",
        top < 1 && top > -past ? "top" : "",
        right > w - 1 && right < w + past ? "right" : "",
        foot > h - 1 && foot < h + past ? "bottom" : "",
      ].filter(Boolean);
    } catch {
      return [];
    }
  }, [session, format, area, prefs.pdfBleed]);
  /** What no format will have as it should be: pictures kept unread, and
   * letters no font here has. */
  const lacks = useMemo(
    () => JSON.parse(session.export_lacks()) as { unread: string[]; boxes: string[]; coarse: [string, number][] },
    [session],
  );
  const covered = [...new Set(frames.flatMap((f) => f.over))];
  const listed = (names: string[]) =>
    names.length > 3
      ? `${names.slice(0, 2).map((n) => `“${n}”`).join(", ")} and ${names.length - 2} other layers`
      : names.map((n) => `“${n}”`).join(", ");
  /** The photograph's camera and lens, for the window to say what a JPEG
   * will carry; empty where the page holds no photograph that said. */
  const cameraSummary = useMemo(
    () => (pickedOnly ? session.capture_summary_of(new Float64Array(pickedIds())) : session.capture_summary()),
    [session, pickedOnly, pickedIds],
  );

  const encodeOne = useCallback((scale: number): Uint8Array => {
    switch (format) {
      case "pdf":
        {
          const box = area === "selection" ? selectionBounds() : null;
          if (box)
            return session.export_pdf_of(
              box[0],
              box[1],
              box[2] - box[0],
              box[3] - box[1],
              prefs.pdfBleed,
              prefs.pdfCropMarks,
              prefs.pdfPictures,
            );
        }
        // Asked for no bleed and no marks, this is the PDF it always was.
        return session.export_pdf_marked(area === "frames", prefs.pdfBleed, prefs.pdfCropMarks, prefs.pdfPictures);
      case "svg": {
        const box = area === "selection" ? selectionBounds() : null;
        return box ? session.export_svg_of(box[0], box[1], box[2] - box[0], box[3] - box[1]) : session.export_svg();
      }
      // CMYK through the press profile when there is one; RGB, with its
      // transparency, when there is not — offered beside PNG and JPEG,
      // it was a button that could only say no.
      case "tiff":
        return hasIcc ? session.export_cmyk_tiff() : session.export_rgb_tiff();
      case "psd": {
        const bytes = session.export_psd();
        setPsdNotes(JSON.parse(session.export_notes()) as string[]);
        return bytes;
      }
      case "jpeg": {
        // A JPEG has no alpha, so a region leaves as the box that holds
        // it, flattened onto white — the shape it was picked in has
        // nowhere to be recorded.
        const box = area === "selection" ? selectionBounds() : null;
        return box
          ? session.export_jpeg_at(
              scale,
              box[0],
              box[1],
              box[2] - box[0],
              box[3] - box[1],
              prefs.jpegQuality,
            )
          : session.export_jpeg_at(scale, 0, 0, 0, 0, prefs.jpegQuality);
      }
      default: {
        // A PNG or a WebP: the same picture either way, and the same
        // transparency, so the one question is which file to make.
        const webp = format === "webp";
        const at = (x: number, y: number, w: number, h: number) =>
          webp
            ? session.export_webp_at(scale, x, y, w, h)
            : session.export_png_at(scale, x, y, w, h);
        if (area === "selection") {
          // A region goes out in the shape it was picked in; picked
          // layers go out as the box that holds them.
          if (hasRegion) {
            return webp ? session.selection_webp(scale) : session.selection_png(scale);
          }
          const box = selectionBounds();
          if (box) return at(box[0], box[1], box[2] - box[0], box[3] - box[1]);
        }
        return at(0, 0, 0, 0);
      }
    }
  }, [
    format,
    area,
    hasRegion,
    hasIcc,
    prefs.jpegQuality,
    prefs.pdfBleed,
    prefs.pdfCropMarks,
    prefs.pdfPictures,
    session,
    selectionBounds,
  ]);
  /** A picture of what goes out, for a format no browser shows. */
  const pictureOfIt = (): Uint8Array => {
    const box = area === "selection" ? selectionBounds() : area === "frames" ? frames[0].box : null;
    if (!box) return session.export_png_at(1, 0, 0, 0, 0);
    try {
      if (alone) session.only_these(new Float64Array(pickedIds()));
      return session.export_png_at(1, box[0], box[1], box[2] - box[0], box[3] - box[1]);
    } finally {
      if (alone) session.all_again();
    }
  };
  /** The bytes at the one scale shown — the set's first, or the first
   * slice when a slice each is what is being written. */
  const encode = useCallback(
    () => encodeAt(scale, first),
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [encodeAt, scale, area, first],
  );

  /** How big the file comes out. `null` while it is being worked out,
   * `-1` when it is too big to work out without being asked. */
  const [size, setSize] = useState<number | null>(null);
  /** What a Photoshop file carries across differently, once made. */
  const [psdNotes, setPsdNotes] = useState<string[]>([]);
  const [failed, setFailed] = useState<string | null>(null);
  /** The files are being made, which holds the window. */
  const [busy, setBusy] = useState(false);
  /** The files a share made are ready and wait for a second press. */
  const [ready, setReady] = useState(false);
  /** The picture beside the settings: a URL the browser can show, and
   * whether it is the file itself or the page standing in for one the
   * browser cannot decode. */
  /** The preview's width over its height, once it has loaded. */
  const [previewShape, setPreviewShape] = useState<number | null>(null);
  const [preview, setPreview] = useState<{ url: string; standIn: boolean } | null>(null);
  // A blob URL holds its bytes until it is let go of, so the last one is
  // revoked whenever a new one takes its place, and when the window goes.
  useEffect(() => () => {
    if (preview) URL.revokeObjectURL(preview.url);
  }, [preview]);
  /** Bumped to ask for a size that was too big to take automatically. */
  const [measure, setMeasure] = useState(0);

  useEffect(() => {
    // Whatever changed, files kept for a second Share press are not what
    // the window now says.
    forgetReadyShare();
    setReady(false);
    if (refusal) {
      setSize(null);
      setFailed(null);
      setPreview(null);
      return;
    }
    // The set is one, four and nine times the page — `outW` by `outH`
    // is its first — and the ceiling counts all of it.
    // A Photoshop file draws every layer alone over the whole page, so
    // it costs the page once a layer: two thousand small shapes froze
    // the window for a minute and a half before it said a size.
    const layers =
      format === "psd" ? Math.max(1, layerCount) : format === "pdf" ? 1 + softCount : 1;
    const big = allPixels * layers * (set ? SET.reduce((n, s) => n + s * s, 0) : 1) > AUTO_LIMIT;
    if (big && measure === 0) {
      setSize(-1);
      setFailed(null);
      setPreview(null);
      return;
    }
    setSize(null);
    // A breath after the last change, so dragging a slider does not
    // encode the page once a frame.
    const timer = setTimeout(() => {
      try {
        const bytes = encode();
        // Every file that will be written: each scale of the set, and
        // within it each slice, at the scale that slice is written at.
        const at: (number | null)[] = slices.map(([, i]) => i);
        let total = 0;
        for (const s of set ? SET : [null]) {
          for (const i of at) {
            // The first of them is the one already made.
            const first = (set ? s === 1 : true) && i === at[0];
            total += first ? bytes.length : encodeAt(s ?? scaleFor(i), i).length;
          }
        }
        setSize(total);
        setFailed(null);
        // The browser shows a PNG, a JPEG, a WebP or an SVG as it is; a PDF or
        // a TIFF it cannot, so the page stands in, drawn as the engine
        // draws it.
        const shown = spec.shows
          ? { bytes, mime: spec.mime, standIn: false }
          : {
              bytes: pictureOfIt(),
              mime: "image/png",
              standIn: true,
            };
        setPreview({
          url: URL.createObjectURL(
            new Blob([shown.bytes as BlobPart], { type: shown.mime }),
          ),
          standIn: shown.standIn,
        });
      } catch (err) {
        setSize(null);
        setPreview(null);
        setFailed(said(err));
      }
    }, 350);
    return () => clearTimeout(timer);
  }, [encode, encodeAt, set, refusal, outW, outH, measure, spec.shows, spec.mime, session, format, layerCount, softCount]);

  // Asking for a size is about the export as it now stands, so changing
  // any of it puts the question back.
  useEffect(
    () => setMeasure(0),
    [format, area, scale, prefs.jpegQuality, prefs.pdfBleed, prefs.pdfCropMarks, prefs.pdfPictures, prefs.exportCameraData, prefs.exportSharpen, prefs.exportWatermark, prefs.exportAround, prefs.exportOnWhite],
  );

  // Named for its size where a size was asked for — `-2048` — rather
  // than for the scale that came to, which is a fraction nobody chose.
  // Shown as it will be written: a region's slash or colon made safe.
  const nameAt = (s: number, slice: string | null = null, at: number | null = null) =>
    fileSafe(`${fileName()}${slice !== null ? `-${slice}` : area === "selection" ? (pickedOnly && pickedName ? `-${pickedName}` : "-selection") : area === "frames" ? "-pages" : ""}${
      longEdge > 0 && !set ? `-${edgeOf(at)}` : s !== 1 || set ? `@${s}x` : ""
    }.${spec.ext}`);
  const more = slices.length > 1 ? `, and ${slices.length - 1} more` : "";
  const [firstName] = slices[0] ?? [null];
  const name = set
    ? `${nameAt(1, firstName)}, @2x, @3x${more}`
    : first !== null
      ? `${nameAt(scale, firstName, first)}${more}`
      : nameAt(scale);

  const run = useCallback(async (via: "write" | "share" = "write") => {
    if (refusal) return;
    // Every scale asked for, and within each, every slice: the set
    // and the slices multiply rather than choosing between each
    // other, which is what an asset pipeline wanting three sizes of
    // four slices means by it.
    const files: Outgoing[] = scales.flatMap((s) =>
      slices.map(([slice, at]) => ({
        name: nameAt(s, slice, at),
        type: spec.mime,
        make: () => encodeAt(set ? s : scaleFor(at), at),
      })),
    );
    // Said first, and drawn, before what holds the window: a large photograph
    // took ten seconds with nothing to show that it had been asked for.
    if (allPixels > AUTO_LIMIT) {
      setBusy(true);
      await new Promise((done) => {
        requestAnimationFrame(() => setTimeout(done, 0));
        // (In a tab behind another nothing is drawn.)
        setTimeout(done, 300);
      });
    }
    try {
      // A panel put away leaves the window up, with what was in it:
      // nobody who cancels a save panel meant to start again.
      // Only this window's own closing: one put away while its files were
      // still being written, and the window opened again after it, was
      // closed under the person when the first one's writing ended.
      if ((await (via === "share" && share ? share : write)(files)) && open.current) onClose();
    } catch (err) {
      if (!open.current) return;
      // Made, but too late for the press that asked: kept for the next.
      if (err instanceof ShareAgain) setReady(true);
      else setFailed(said(err));
    } finally {
      setBusy(false);
    }
    // `scales` and `nameAt` are made afresh each render from what the
    // dependencies below say.
  }, [encodeAt, set, scale, area, format, fileName, spec.mime, spec.ext, refusal, write, share, onClose, ats.join(",")]);

  const runRef = useRef(run);
  runRef.current = run;
  useEffect(() => {
    open.current = true;
    return () => {
      open.current = false;
    };
  }, []);
  useEffect(() => {
    const key = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
      if (enterMeansGo(e)) runRef.current();
    };
    document.addEventListener("keydown", key);
    return () => document.removeEventListener("keydown", key);
  }, [onClose]);

  return (
    <div className="modal-scrim" onPointerDown={onClose}>
      <div
        className="modal export-modal"
        role="dialog"
        aria-label="Export"
        onPointerDown={(e) => e.stopPropagation()}
      >
        <h2>Export</h2>

        <div className="export-body">
        <figure className="export-preview" aria-label="Preview">
          {preview ? (
            // The picture its own shape inside the square, so that its
            // checkerboard ends where it does: drawn to fill the square,
            // the bands either side of a wide picture read as more of
            // it, transparent, and the page looked square.
            <div className="export-preview-frame">
              <img
                // Dragged, the browser offers it as a file, and let go of a
                // few pixels on it was a picture dropped on the page.
                draggable={false}
                src={preview.url}
                alt={preview.standIn ? "The page as it draws" : "The file as it will be written"}
                onLoad={(e) => {
                  const { naturalWidth: w, naturalHeight: h } = e.currentTarget;
                  setPreviewShape(w > 0 && h > 0 ? w / h : null);
                }}
                style={
                  previewShape === null
                    ? undefined
                    : previewShape >= 1
                      ? { width: "13rem", height: "auto", aspectRatio: `${previewShape}` }
                      : // The frame's own size, not a share of it: a
                        // share of a grid cell's height came to nothing,
                        // and a tall picture spilled out over the window.
                        { height: "13rem", width: "auto", aspectRatio: `${previewShape}` }
                }
              />
            </div>
          ) : (
            <span className="hint">
              {refusal ? "" : size === -1 ? "Too big to show unasked" : "…"}
            </span>
          )}
          <figcaption className="hint">
            {preview
              ? preview.standIn
                ? `As the page draws — a ${spec.label} carries what the browser cannot show`
                : "The file itself, decoded"
              : "\u00a0"}
          </figcaption>
        </figure>
        <div className="export-settings">

        {/* The exports kept by name: a press answers all four questions
            at once, alt forgets one, and + keeps what the window says
            now under a name made from it. What is in hand is marked. */}
        <div className="export-setups" role="group" aria-label="Setups">
          {prefs.exportSetups.map((st) => {
            const inHand =
              st.format === format &&
              st.area === area &&
              (st.longEdge ?? 0) === longEdge &&
              (longEdge > 0 || st.scale === (set ? 0 : scale)) &&
              (format !== "jpeg" || st.jpegQuality === prefs.jpegQuality) &&
              (format !== "pdf" ||
                (st.pdfBleed === prefs.pdfBleed &&
                  st.pdfCropMarks === prefs.pdfCropMarks &&
                  (st.pdfPictures === undefined || st.pdfPictures === prefs.pdfPictures))) &&
              (area !== "selection" || st.around === undefined || st.around === prefs.exportAround) &&
              (!canBeClear || st.onWhite === undefined || st.onWhite === prefs.exportOnWhite) &&
              (st.sharpen === undefined || st.sharpen === prefs.exportSharpen) &&
              (st.watermark === undefined || st.watermark === prefs.exportWatermark.on) &&
              (st.cameraData === undefined || st.cameraData === prefs.exportCameraData);
            return (
              <button
                key={st.name}
                className={inHand ? "preset setup active" : "preset setup"}
                aria-pressed={inHand}
                aria-label={`Setup ${st.name}`}
                title={macWords(`${st.name} — alt-click, Delete or a long press to forget it`)}
                {...chipHold(st.name, () =>
                  setPrefs({
                    exportSetups: prefs.exportSetups.filter((o) => o.name !== st.name),
                  }),
                )}
                onKeyDown={chipKeys(() =>
                  setPrefs({
                    exportSetups: prefs.exportSetups.filter((o) => o.name !== st.name),
                  }),
                )}
                onClick={(e) => {
                  if (e.altKey) {
                    if (e.detail > 1) return;
                    setPrefs({
                      exportSetups: prefs.exportSetups.filter((o) => o.name !== st.name),
                    });
                    return;
                  }
                  setPrefs({
                    exportFormat: st.format,
                    exportArea: st.area,
                    exportScale: st.scale,
                    exportLongEdge: st.longEdge ?? 0,
                    jpegQuality: st.jpegQuality,
                    // A PDF kept for a press brings that press back; any
                    // other setup leaves what the PDF was last asked alone.
                    ...(st.format === "pdf"
                      ? {
                          pdfBleed: st.pdfBleed,
                          pdfCropMarks: st.pdfCropMarks,
                          ...(st.pdfPictures !== undefined ? { pdfPictures: st.pdfPictures } : {}),
                        }
                      : {}),
                    // (Kept too: a logo kept clear came out on white.)
                    ...(st.around !== undefined ? { exportAround: st.around } : {}),
                    ...(st.onWhite !== undefined ? { exportOnWhite: st.onWhite } : {}),
                    // And how it was finished: kept and not given back, a
                    // setup said it was in hand with the watermark and the
                    // sharpening it was kept with both gone.
                    ...(st.sharpen !== undefined ? { exportSharpen: st.sharpen } : {}),
                    ...(st.watermark !== undefined
                      ? { exportWatermark: { ...prefs.exportWatermark, on: st.watermark } }
                      : {}),
                    ...(st.cameraData !== undefined ? { exportCameraData: st.cameraData } : {}),
                  });
                }}
              >
                {st.name}
              </button>
            );
          })}
          <button
            className="preset setup add"
            aria-label="Keep these settings"
            title="Keep what the window says now — format, area, size, quality — by name"
            onClick={() => {
              // Named for what it is: the format, the size when it is not
              // one to one, the quality when it is a JPEG, the area when
              // it is not the page — and a number when that name is taken.
              const base = [
                spec.label,
                set
                  ? "set"
                  : longEdge > 0
                    ? `${longEdge}px`
                    : scale !== 1 && spec.scales
                      ? `${scale}×`
                      : "",
                format === "jpeg" ? `q${prefs.jpegQuality}` : "",
                format === "pdf" && prefs.pdfBleed > 0 ? `${prefs.pdfBleed} mm` : "",
                format === "pdf" && prefs.pdfCropMarks ? "marks" : "",
                area === "selection" ? "picked" : area === "frames" ? "frames" : "",
              ]
                .filter(Boolean)
                .join(" ");
              if (prefs.exportSetups.length >= KEPT_MOST) {
                alert(macWords(`${KEPT_MOST} setups are kept, as many as are kept: forget one (alt-click or a long press) to keep this one.`));
                return;
              }
              const taken = new Set(prefs.exportSetups.map((o) => o.name));
              let name = base;
              for (let n = 2; taken.has(name); n++) name = `${base} ${n}`;
              const kept: ExportSetup = {
                name,
                format,
                area,
                scale: set ? 0 : longEdge > 0 ? 1 : scale,
                ...(longEdge > 0 ? { longEdge } : {}),
                jpegQuality: prefs.jpegQuality,
                pdfBleed: prefs.pdfBleed,
                pdfCropMarks: prefs.pdfCropMarks,
                sharpen: prefs.exportSharpen,
                watermark: prefs.exportWatermark.on,
                cameraData: prefs.exportCameraData,
                ...(format === "pdf" ? { pdfPictures: prefs.pdfPictures } : {}),
                ...(area === "selection" ? { around: prefs.exportAround } : {}),
                ...(canBeClear ? { onWhite: prefs.exportOnWhite } : {}),
              };
              setPrefs({ exportSetups: [...prefs.exportSetups, kept] });
            }}
          >
            {/* Said in words until there is a setup beside it to say
                what the row is for; a bare + above the formats said
                nothing. */}
            {prefs.exportSetups.length === 0 ? "+ Keep these settings" : "+"}
          </button>
        </div>

        <div className="export-formats" role="group" aria-label="Format">
          {(Object.keys(FORMATS) as ExportFormat[]).map((f) => (
            <button
              key={f}
              className={f === format ? "preset active" : "preset"}
              aria-pressed={f === format}
              onClick={() => setPrefs({ exportFormat: f })}
            >
              {FORMATS[f].label}
            </button>
          ))}
        </div>
        <p className="modal-aside">
          {spec.note}
          {/* A CMYK document with no press profile has no way to inks: its
              PDF went out as screen colour with nothing said, while the
              bar said CMYK. */}
          {format === "pdf" && session.cmyk && !hasIcc
            ? " This CMYK document has no press profile, so its PDF is in screen colour (RGB): load the printer's profile (Image › Load press profile…) to write inks."
            : ""}
        </p>
        {lacks.coarse.length > 0 && !pickedOnly && (
          <p className="modal-aside export-notes" role="status" aria-label="Pictures small for print">
            {`Soft on paper: ${listed(lacks.coarse.map(([name]) => name))}, ${
              lacks.coarse.length > 1 ? `as few as ${Math.min(...lacks.coarse.map(([, dpi]) => dpi))}` : lacks.coarse[0][1]
            } pixels to the inch as placed. 300 is sharp in the hand, 150 enough for a poster.`}
          </p>
        )}
        {(lacks.unread.length > 0 || lacks.boxes.length > 0) && (
          <p className="modal-aside export-notes" role="alert" aria-label="What is missing">
            {lacks.unread.length > 0 &&
              `Not in this file: ${listed(lacks.unread)}, too large to be opened with the rest of the document. `}
            {lacks.boxes.length > 0 &&
              `${listed(lacks.boxes)} ${lacks.boxes.length > 1 ? "have" : "has"} letters the font does not, written as empty boxes: Text › Add font… adds one that has them.`}
          </p>
        )}
        {!spec.scales && format !== "tiff" && format !== "pdf" && halfClear.length > 0 && (
          <p className="modal-aside export-notes" role="status" aria-label="What is darker">
            {listed(halfClear)} {halfClear.length > 1 ? "are" : "is"} partly see-through. The page mixes such layers with what
            is under them as light does; {format === "psd" ? "Photoshop" : `${/^[AEIOS]/.test(spec.label) ? "an" : "a"} ${spec.label}`}{" "}
            mixes them as the colours are shown, so they come out darker there than here. A PNG, a TIFF or a PDF has them as
            they look.
          </p>
        )}
        {format === "svg" && beyondSvg.length > 0 && (
          <p className="modal-aside export-notes" role="status" aria-label="What blends otherwise">
            {listed(beyondSvg)} {beyondSvg.length > 1 ? "blend" : "blends"} in a way an SVG has no name for, so the file has the
            nearest it does. A PNG has it as it looks.
          </p>
        )}
        {format === "psd" && psdNotes.length > 0 && (
          <p className="modal-aside export-notes" role="status" aria-label="What changes">
            Not as they are here: {psdNotes.join("; ")}.
          </p>
        )}

        <label className="row">
          Area
          <select
            value={area}
            disabled={!spec.area && !spec.picked}
            onChange={(e) =>
              setPrefs({ exportArea: e.target.value as ExportArea })
            }
            aria-label="Area"
          >
            <option value="page">Whole page</option>
            <option value="selection">What is picked</option>
            {(spec.area || spec.picked) && frames.length > 0 && (
              <option value="frames">
                {format === "pdf" ? `Every frame, a page each (${frames.length})` : `Each frame (${frames.length})`}
              </option>
            )}
            {spec.area && keptRegions.length > 0 && (
              <option value="regions">
                {/* How many will be written, of how many kept: the ones off
                    the page are left out, and seven said here wrote two. */}
                Each kept region ({onPageRegions < keptRegions.length ? `${onPageRegions} of ${keptRegions.length}` : keptRegions.length})
              </option>
            )}
            {spec.area && keptComps.length > 0 && (
              <option value="comps">Each layer comp ({keptComps.length})</option>
            )}
          </select>
          {!spec.area && !spec.picked ? (
            <span className="hint">{spec.label} carries the whole page</span>
          ) : (format === "jpeg" && (area === "selection" || area === "regions")) || (spec.picked && area === "selection" && hasRegion) ? (
            <span className="hint">as the box that holds it</span>
          ) : null}
        </label>

        {pickedOnly && (
          <label
            className="row check"
            title="The part of the page they are on, with what lies over them and under them and what adjusts them; otherwise the layers by themselves"
          >
            <input
              type="checkbox"
              checked={prefs.exportAround}
              onChange={(e) => setPrefs({ exportAround: e.target.checked })}
              aria-label="With what is around it"
            />
            With what is around it
          </label>
        )}
        {canBeClear && !hasRegionShape && (alone || pageIsClear) && (
          <label
            className="row check"
            title="Where there is no layer the page is shown white, and is clear in the file: tick this to have the white"
          >
            <input
              type="checkbox"
              checked={prefs.exportOnWhite}
              onChange={(e) => setPrefs({ exportOnWhite: e.target.checked })}
              aria-label="White behind it"
            />
            White behind it
            {!prefs.exportOnWhite && <span className="hint">clear where there is nothing</span>}
          </label>
        )}

        {area === "frames" && covered.length > 0 && (
          <p className="modal-aside export-notes" role="status" aria-label="What lies over">
            {listed(covered)} {covered.length > 1 ? "lie" : "lies"} over the frames on the page and {covered.length > 1 ? "are" : "is"} not in{" "}
            {format === "pdf"
              ? "any: the PDF is without. Dragged onto its frame in the layers list, a layer goes in."
              : "any: what is written there is what the page shows."}
          </p>
        )}

        <div className="row export-scale-row" role="group" aria-label="Scale">
          <span>Size</span>
          <div className="export-scales">
            {SCALES.map((s) => (
              <button
                key={s}
                className={!set && !longEdge && s === scale ? "preset active" : "preset"}
                disabled={!spec.scales}
                aria-pressed={!set && !longEdge && s === scale}
                onClick={() => setPrefs({ exportScale: s, exportLongEdge: 0 })}
              >
                {s === 1 ? "1×" : `${s}×`}
              </button>
            ))}
            <button
              className={set ? "preset active" : "preset"}
              disabled={!spec.scales}
              aria-pressed={set}
              title="1×, 2× and 3×: three files in one press, named @1x, @2x and @3x"
              onClick={() => setPrefs({ exportScale: 0, exportLongEdge: 0 })}
            >
              Set
            </button>
            {/* The way a photograph is sized for somewhere else: its long
                edge in pixels, whatever the camera gave it. */}
            <label
              className={longEdge ? "export-long active" : "export-long"}
              title="The long edge in pixels — 2048 for the web — whatever the picture's own size; empty for the scale"
            >
              <NumberField
                min={16}
                max={16384}
                step={1}
                integer
                blankAs={0}
                show={longEdge ? undefined : ""}
                placeholder="Long edge"
                disabled={!spec.scales}
                value={longEdge}
                onValue={(v) =>
                  setPrefs({
                    exportLongEdge: v,
                    // Asked for one size, the set is let go of.
                    ...(set ? { exportScale: 1 } : {}),
                  })
                }
                aria-label="Long edge"
              />
              px
            </label>
          </div>
          <span className="hint">
            {!spec.scales
              ? "as drawn"
              : set
                ? `${(outW).toLocaleString()} × ${(outH).toLocaleString()} px, ×2, ×3`
                : area === "regions" || (framesApart && frames.length > 1)
                  ? `${(outW).toLocaleString()} × ${(outH).toLocaleString()} px, and each other ${framesApart ? "frame" : "region"}'s own`
                  : `${(outW).toLocaleString()} × ${(outH).toLocaleString()} px${capped ? ` — as large as it goes, ${+scale.toFixed(2)} times ${area === "page" ? "the page" : "its size"}` : ""}`}
          </span>
        </div>

        {format === "jpeg" && (
          <label className="row">
            Quality
            <input
              type="range"
              min={1}
              max={100}
              value={prefs.jpegQuality}
              onChange={(e) =>
                setPrefs({ jpegQuality: Number(e.target.value) })
              }
              aria-label="Quality"
            />
            <span className="hint">{prefs.jpegQuality}</span>
          </label>
        )}

        {/* Lightroom's "sharpen for screen": what a photograph made
            smaller loses at its edges, given back at the size it goes
            out at. */}
        {pixels && (
          <label className="row">
            Sharpen for screen
            <select
              value={String(prefs.exportSharpen)}
              onChange={(e) => setPrefs({ exportSharpen: Number(e.target.value) })}
              aria-label="Sharpen for screen"
              title="Sharpening for a screen, at the size the picture goes out at — what making it smaller softened"
            >
              {SHARPEN_FOR_SCREEN.map(([name, v]) => (
                <option key={name} value={String(v)}>
                  {name}
                </option>
              ))}
            </select>
          </label>
        )}

        {pixels && (
          <WatermarkRow mark={prefs.exportWatermark} onChange={(exportWatermark) => setPrefs({ exportWatermark })} />
        )}

        {format === "jpeg" && cameraSummary && (
          <label
            className="row check"
            title="The camera, lens, exposure and date the photograph was taken with, and the name and copyright the file carries, as its EXIF — never where it was taken"
          >
            <input
              type="checkbox"
              checked={prefs.exportCameraData}
              onChange={(e) => setPrefs({ exportCameraData: e.target.checked })}
              aria-label="Camera data"
            />
            Camera data
            <span className="hint">{cameraSummary}</span>
          </label>
        )}

        {format === "pdf" && (
          <div className="row" role="group" aria-label="For the press">
            <label>
              Bleed
              <NumberField
                min={0}
                max={25}
                step={0.5}
                value={prefs.pdfBleed}
                onValue={(mm) => setPrefs({ pdfBleed: mm })}
                aria-label="Bleed"
              />
              <span className="hint">mm</span>
            </label>
            <label>
              <input
                type="checkbox"
                checked={prefs.pdfCropMarks}
                onChange={(e) => setPrefs({ pdfCropMarks: e.target.checked })}
                aria-label="Crop marks"
              />
              Crop marks
            </label>
            {/* (In a press's inks they are always exact.) */}
            {!(session.cmyk && hasIcc) && <label title="How photographs are written: a JPEG is a sixth of the size or less, and drawings and flat pictures are always kept exactly">
              Photographs
              <select
                value={prefs.pdfPictures}
                onChange={(e) => setPrefs({ pdfPictures: Number(e.target.value) })}
                aria-label="Photographs"
              >
                <option value={92}>High quality</option>
                <option value={80}>Smaller file</option>
                <option value={0}>Exact, largest</option>
              </select>
            </label>}
          </div>
        )}

        {format === "pdf" && prefs.pdfBleed > 0 && bareSides.length > 0 && (
          <p className="modal-aside" role="status" aria-label="Bleed">
            What is on the page ends at its {bareSides.length === 4 ? "edges" : `${bareSides.join(" and ")} edge`}, so the bleed past{" "}
            {bareSides.length === 1 || bareSides.length === 4 ? "it" : "them"} will be white: draw it {prefs.pdfBleed} mm past the page.
          </p>
        )}
        </div>
        </div>

        <p className="export-size" role="status">
          {busy ? (
            <span>Writing {name}: this takes some seconds…</span>
          ) : refusal ? (
            <span className="export-refusal">{refusal}</span>
          ) : failed ? (
            <span className="export-refusal">Could not be made: {failed}</span>
          ) : ready ? (
            <span>Ready: press Share… again to send it.</span>
          ) : size === -1 ? (
            <>
              <span>{name}</span>
              <button className="mask-button" onClick={() => setMeasure(1)}>
                Work out the size
              </button>
            </>
          ) : (
            <>
              <span>{name}</span>
              <strong>{size === null ? "…" : inBytes(size)}</strong>
            </>
          )}
        </p>
        {!refusal && offPage.length > 0 && (
          <p className="export-size export-left-out">
            Left out, not on the page: {offPage.map((n) => `“${n}”`).join(", ")}
          </p>
        )}

        <div className="modal-actions">
          <button className="mask-button" onClick={onClose}>
            Cancel
          </button>
          {share && (
            // The same bytes as Export, to the share sheet: on a phone
            // that is where a picture goes next, and Save to Files is
            // one of its answers.
            <button
              className="mask-button"
              disabled={!!refusal}
              onClick={() => {
                setReady(false);
                void run("share");
              }}
            >
              Share…
            </button>
          )}
          <button
            className="mask-button primary"
            // Where the window opens for a format with no box to fill: on
            // the first button, Enter kept a setup and wrote nothing.
            data-first-stop
            disabled={!!refusal}
            onClick={() => run()}
            // Beside Share rather than pushed away from it: the two are
            // the same question with two answers.
            style={share ? { marginLeft: 0 } : undefined}
          >
            Export
          </button>
        </div>
      </div>
    </div>
  );
}
