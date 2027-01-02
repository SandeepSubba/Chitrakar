/**
 * A shoot sent out in one go: photographs chosen together, the raw ones
 * each developed with the same settings (the plain development or one
 * kept by name), the page's own adjustments laid on each where asked, and
 * all written as JPEGs — at a long edge, sharpened for a screen, carrying
 * their cameras' data — without one of them being opened on the page.
 * What a raw developer's batch export is.
 *
 * Each photograph is developed on a session of its own (an engine of
 * its own, made and let go of per file), so the page's document is not
 * touched, and its pixels are let go of before the next is read: a
 * forty-megapixel photograph is a third of a gigabyte developed. The
 * JPEGs, a few megabytes each, are kept until they are written together
 * — the downloads in a browser, one folder in the shell.
 */
import { confirmed } from "./ask";
import { whileHeld } from "./leaving";
import { useEffect, useMemo, useRef, useState } from "react";
import { RAW_FIRST, withDefaults, type DevelopPreset } from "./develop";
import { importKind, said } from "./imports";
import { enginePicture } from "./picture";
import { WasmSession } from "./engine";
import { ShareAgain, type Outgoing } from "./files";
import { developElsewhere } from "./developer";
import { giveLensProfiles, lensProfileTexts } from "./lensProfiles";
import { watermarkJson, type Prefs } from "./prefs";
import { WatermarkRow } from "./WatermarkRow";
import { NumberField } from "./NumberField";
import { readRaw } from "./raw";

/** A file chosen, as read. */
/** A raw file chosen for the batch, read only when its turn comes: read
 * up front, eight 43 MB files took the page from 51 MB to 396 MB before
 * anything was developed, and a whole shoot could not fit in a tab. */
export type BatchFile = { name: string; read: () => Promise<Uint8Array> };

const SHARPEN: [string, number][] = [
  ["Off", 0],
  ["Low", 0.3],
  ["Standard", 0.6],
  ["High", 1],
];

/** One raw file developed with `settings` and made a JPEG, as `opts`
 * asks: never made bigger than it is, named for its long edge when it
 * is given one. */
export async function developToJpeg(
  file: BatchFile,
  settings: string,
  opts: {
    longEdge: number;
    quality: number;
    sharpen: number;
    cameraData: boolean;
    watermark: string;
    /** The page's adjustments, to be laid on it. */
    adjustments: string | null;
  },
): Promise<Outgoing & { smaller: string | null }> {
  const raw = await file.read();
  const isRaw = (importKind(file.name, raw) ?? "picture") === "raw";
  const packed = isRaw ? await readRaw(raw) : null;
  const picture = isRaw ? null : await enginePicture(raw, "");
  const temp = new WasmSession(1, 1, false);
  try {
    if (packed) {
      await giveLensProfiles(temp);
      temp.raw_open(packed, raw, file.name);
      // On every core where the page can wait for them (the develop
      // worker), else here.
      const got = await developElsewhere(packed, file.name, settings, await lensProfileTexts());
      if (got) temp.place_raw_pixels(got.rgba, got.width, got.height, settings);
      else temp.place_raw(settings);
    } else if (picture) {
      temp.place_image(picture, file.name);
      const dpi = WasmSession.picture_dpi(raw);
      if (dpi > 0) temp.set_dpi(dpi);
    }
    // One larger than a page can be was placed taken down to fit; and one
    // whose file is cut short is said, or it went out half grey unseen.
    const notes = JSON.parse(temp.import_notes()) as string[];
    const cut = notes.find((n) => n.startsWith("its file ends"));
    const taken = notes.some((n) => n !== cut);
    if (packed) temp.raw_close();
    if (opts.adjustments) temp.lay_adjustments(opts.adjustments);
    const long = Math.max(temp.width, temp.height, 1);
    const scale = opts.longEdge > 0 ? Math.min(1, opts.longEdge / long) : 1;
    temp.set_output_sharpen(opts.sharpen);
    temp.set_output_watermark(opts.watermark);
    let bytes = temp.export_jpeg_at(scale, 0, 0, 0, 0, opts.quality);
    if (opts.cameraData) bytes = temp.jpeg_with_capture(bytes);
    const base = file.name.replace(/\.[^.]+$/, "");
    const edge = opts.longEdge > 0 && scale < 1 ? `-${opts.longEdge}` : "";
    const smaller = cut
      ? `${file.name}: ${cut}`
      : taken && scale === 1
        ? `${file.name}: larger than a page can be, so it is written taken down to ${temp.width} × ${temp.height}`
        : null;
    return { name: `${base}${edge}.jpg`, type: "image/jpeg", make: () => bytes, smaller };
  } finally {
    temp.let_copies_go();
    temp.free();
  }
}

export function BatchDialog({
  files,
  presets,
  prefs,
  setPrefs,
  write,
  adjustments,
  onClose,
}: {
  files: BatchFile[];
  /** The open page's adjustments (`adjustments_told`), or none. */
  adjustments: string | null;
  presets: DevelopPreset[];
  prefs: Prefs;
  setPrefs: (p: Partial<Prefs>) => void;
  write: (files: Outgoing[]) => Promise<boolean>;
  onClose: () => void;
}) {
  /** Which settings: "" is the plain development, else a kept one's name. */
  // The one last used, while it is still kept: chosen again each time,
  // where the rest of the window was remembered.
  const [preset, choosePreset] = useState(() =>
    presets.some((p) => p.name === prefs.batchPreset) ? prefs.batchPreset : "",
  );
  const setPreset = (name: string) => {
    choosePreset(name);
    setPrefs({ batchPreset: name });
  };
  /** What they are called, numbered; blank for each its file's own name. */
  const [called, setCalled] = useState("");
  const named = (i: number) =>
    // (Nothing a file's name cannot hold.)
    `${called.trim().replace(/[\\/:*?"<>|]+/g, "-")}-${String(i + 1).padStart(Math.max(3, String(files.length).length), "0")}`;
  const anyRaw = files.some((f) => importKind(f.name) === "raw");
  /** What the page's adjustments are, by name, and how many are of its own
   * photograph alone. */
  const theirs = useMemo(() => {
    if (!adjustments) return null;
    const told = JSON.parse(adjustments) as { layers: { name: string }[]; left_out: number };
    return { names: told.layers.map((l) => l.name), left: told.left_out };
  }, [adjustments]);
  const [lay, setLay] = useState(false);
  const [running, setRunning] = useState<string | null>(null);
  const [failures, setFailures] = useState<string[]>([]);
  const stop = useRef(false);
  // Escape puts the window away like any other — not while a shoot is
  // being developed, which "Stop after this one" is for.
  const runningRef = useRef(running);
  runningRef.current = running;
  const unwritten = useRef<{ key: string; done: Outgoing[]; failed: string[] } | null>(null);
  /** Put the window away, asking first where that throws developed
   * photographs out. */
  const leave = () => {
    const n = unwritten.current?.done.length ?? 0;
    if (
      n > 0 &&
      !confirmed(
        `${n} developed ${n === 1 ? "photograph has" : "photographs have"} not been written. Close and lose ${n === 1 ? "it" : "them"}?`,
        onClose,
      )
    )
      return;
    onClose();
  };
  // And leaving the page asks too, while they wait.
  useEffect(() => {
    const ask = (e: BeforeUnloadEvent) => {
      if (unwritten.current) e.preventDefault();
    };
    window.addEventListener("beforeunload", ask);
    return () => window.removeEventListener("beforeunload", ask);
  }, []);
  const goRef = useRef<HTMLButtonElement>(null);
  const leaveRef = useRef(leave);
  leaveRef.current = leave;
  useEffect(() => {
    const key = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !runningRef.current) leaveRef.current();
      // Enter in a box is the window's answer, as in every other.
      if (e.key === "Enter" && e.target instanceof HTMLInputElement && !runningRef.current) goRef.current?.click();
    };
    document.addEventListener("keydown", key);
    return () => document.removeEventListener("keydown", key);
  }, []);

  // Asked about before the page is left while it runs: a reload at the
  // last photograph of a shoot lost every one, the files written only at
  // the end.
  const run = () => whileHeld(runNow);
  const runNow = async () => {
    const kept = presets.find((p) => p.name === preset);
    const settings = JSON.stringify(kept ? withDefaults(kept.settings) : RAW_FIRST);
    const opts = {
      longEdge: prefs.batchLongEdge,
      quality: prefs.jpegQuality,
      sharpen: prefs.exportSharpen,
      cameraData: prefs.exportCameraData,
      watermark: watermarkJson(prefs.exportWatermark),
      adjustments: lay ? adjustments : null,
    };
    stop.current = false;
    // What was developed and not written — a folder panel put away, a
    // Replace answered No — is kept, so asking again writes it rather
    // than developing the whole shoot again.
    const key = JSON.stringify([settings, opts, called.trim(), files.map((f) => f.name)]);
    const waiting = unwritten.current?.key === key ? unwritten.current : null;
    const done: Outgoing[] = waiting ? [...waiting.done] : [];
    const failed: string[] = waiting ? [...waiting.failed] : [];
    for (const [i, f] of (waiting ? [] : files).entries()) {
      if (stop.current) {
        // Stopped is said, with what was left: the window closed on one
        // of two written and nothing said of the other.
        const left = files.slice(i).map((g) => g.name);
        failed.push(
          `Stopped: ${left.length} not done (${left.slice(0, 6).join(", ")}${left.length > 6 ? ", …" : ""})`,
        );
        break;
      }
      setRunning(`${importKind(f.name) === "raw" ? "Developing" : "Making"} ${i + 1} of ${files.length}: ${f.name}`);
      try {
        const { smaller, ...made } = await developToJpeg(f, settings, opts);
        done.push(called.trim() ? { ...made, name: `${named(i)}.jpg` } : made);
        if (smaller) failed.push(smaller);
      } catch (err) {
        // As Place says it, in words a person reads (`said`): the
        // reader's own ("subview_until_eof(): Offset … is behind EOF")
        // were put in brackets after ours.
        const text = String(err);
        const plain = said(err);
        failed.push(
          /outside the bounds/i.test(text)
            ? `${f.name}: the file is damaged (its parts point outside it)`
            : plain !== text.replace(/^(?:Error|RuntimeError|JsError):\s*/i, "").trim()
              ? `${f.name}: ${plain}`
              : importKind(f.name) === "raw" && /camera raw|decode|EOF|corrupt/i.test(text)
                ? `${f.name}: it may be damaged, or from a camera this editor does not know yet`
                : `${f.name}: ${plain}`,
        );
      }
    }
    setRunning(done.length > 0 ? "Writing…" : null);
    let written = true;
    /** Why what was developed is still to be written. */
    let why = "Nothing was written.";
    try {
      if (done.length > 0) written = await write(done);
    } catch (err) {
      // Kept as well: a full disk, or a shoot that took longer to develop
      // than the press lasts on a tablet, threw every photograph out, with
      // Close the only button left.
      written = false;
      why = err instanceof ShareAgain ? "Ready to send." : `Not all of it was written: ${said(err)}.`.replace("..", ".");
    }
    setRunning(null);
    // Nothing written, and nothing gone wrong: the person put the folder
    // panel away or would not replace a file. The window stays, with
    // what it developed, as the Export window does — it closed, and the
    // shoot developed was thrown away without a word.
    if (!written) {
      unwritten.current = { key, done, failed };
      // With what would not develop, said now rather than on the next try.
      setFailures([
        `${why} ${done.length} developed ${done.length === 1 ? "photograph waits" : "photographs wait"}: export again to choose where.`,
        ...failed,
      ]);
      return;
    }
    unwritten.current = null;
    if (failed.length > 0) setFailures(failed);
    else onClose();
  };

  return (
    <div className="modal-scrim">
      <div className="modal batch" role="dialog" aria-label="Batch export" onPointerDown={(e) => e.stopPropagation()}>
        <h2>
          {anyRaw ? "Develop and export" : "Export"} {files.length} {files.length === 1 ? "photograph" : "photographs"}
        </h2>
        <p className="modal-aside" aria-label="Files">
          {files.length <= 4
            ? files.map((f) => f.name).join(", ")
            : `${files.slice(0, 3).map((f) => f.name).join(", ")} and ${files.length - 3} more`}
        </p>
        {anyRaw && <label className="row">
          Develop with
          <select value={preset} onChange={(e) => setPreset(e.target.value)} aria-label="Develop with" disabled={!!running}>
            <option value="">The plain development</option>
            {presets.map((p) => (
              <option key={p.name} value={p.name}>
                {p.name}
              </option>
            ))}
          </select>
        </label>}
        {theirs && theirs.names.length > 0 && (
          <label className="row check">
            <input
              type="checkbox"
              checked={lay}
              disabled={!!running}
              onChange={(e) => setLay(e.target.checked)}
              aria-label="With this page's adjustments"
            />
            With this page's adjustments
            <span className="hint">
              {theirs.names.slice(0, 4).join(", ")}
              {theirs.names.length > 4 ? ` and ${theirs.names.length - 4} more` : ""}
              {theirs.left > 0 ? `; not ${theirs.left} masked by hand, which ${theirs.left === 1 ? "is" : "are"} of this photograph alone` : ""}
            </span>
          </label>
        )}
        <label className="row">
          Name
          <input
            type="text"
            value={called}
            disabled={!!running}
            placeholder="Each its own"
            onChange={(e) => setCalled(e.target.value)}
            aria-label="Batch name"
          />
          {called.trim() && <span className="hint">{named(0)}{files.length > 1 ? "…" : ""}</span>}
        </label>
        <label className="row">
          Long edge
          <NumberField
            min={16}
            max={16384}
            integer
            blankAs={0}
            show={prefs.batchLongEdge ? undefined : ""}
            placeholder="Full size"
            value={prefs.batchLongEdge}
            disabled={!!running}
            onValue={(v) => setPrefs({ batchLongEdge: v })}
            aria-label="Batch long edge"
          />
          px
        </label>
        <label className="row">
          Quality
          <input
            type="range"
            min={1}
            max={100}
            value={prefs.jpegQuality}
            disabled={!!running}
            onChange={(e) => setPrefs({ jpegQuality: Number(e.target.value) })}
            aria-label="Batch quality"
          />
          <span className="hint">{prefs.jpegQuality}</span>
        </label>
        <label className="row">
          Sharpen for screen
          <select
            value={String(prefs.exportSharpen)}
            disabled={!!running}
            onChange={(e) => setPrefs({ exportSharpen: Number(e.target.value) })}
            aria-label="Batch sharpen for screen"
          >
            {SHARPEN.map(([name, v]) => (
              <option key={name} value={String(v)}>
                {name}
              </option>
            ))}
          </select>
        </label>
        <WatermarkRow
          mark={prefs.exportWatermark}
          onChange={(exportWatermark) => setPrefs({ exportWatermark })}
          disabled={!!running}
        />
        <label className="row check">
          <input
            type="checkbox"
            checked={prefs.exportCameraData}
            disabled={!!running}
            onChange={(e) => setPrefs({ exportCameraData: e.target.checked })}
            aria-label="Batch camera data"
          />
          Camera data, your name and copyright (never where it was taken)
        </label>
        {running && (
          <p className="modal-aside" role="status" aria-label="Batch progress">
            {running}
          </p>
        )}
        {failures.length > 0 && (
          <div className="modal-aside" role="alert" aria-label="Batch failures">
            {failures.map((f) => (
              <p key={f}>{f}</p>
            ))}
          </div>
        )}
        <div className="modal-actions">
          {running ? (
            <button
              className="mask-button"
              // It takes the place of the button pressed to start, which
              // went from under the focus: the focus goes to it rather
              // than to the page for the whole run.
              ref={(el) => {
                if (el && (document.activeElement === document.body || document.activeElement === null)) el.focus();
              }}
              // Nor is a double-click on Export its press: this button
              // comes up under the second half of one.
              onClick={(e) => {
                if (e.detail < 2) stop.current = true;
              }}
            >
              Stop after this one
            </button>
          ) : (
            <>
              <button className="mask-button" onClick={leave}>{failures.length > 0 ? "Close" : "Cancel"}</button>
              {(failures.length === 0 || unwritten.current !== null) && (
                <button ref={goRef} className="mask-button primary" data-first-stop onClick={() => void run()}>
                  Export {files.length}
                </button>
              )}
            </>
          )}
        </div>
      </div>
    </div>
  );
}
