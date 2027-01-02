/** Select and Mask: what is picked out, or a layer's mask, and its edge.
 *
 * A workspace rather than a window over the page: the page is drawn here,
 * over the canvas, as the cut-out looks on black, on white or as a mask, and
 * everything else in the editor stands back until it is closed. The engine
 * holds the cut-out and the brush strokes (`core/engine/src/matting.rs`);
 * nothing in the document changes before OK. */
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import type { WasmSession } from "./wasm-pkg/chitrakar_engine";
import { enterMeansGo } from "./dialogKeys";
import { macWords } from "./commands";
import { Icon, type IconName } from "./icons";
import { NumberField } from "./NumberField";

/** What the engine says of the cut-out as the window opens. */
export interface MatteInfo {
  layer: number | null;
  name: string;
  picture: boolean;
  selection: boolean;
  locked: boolean;
  hair: number;
}

interface View {
  x: number;
  y: number;
  zoom: number;
}

const NONE = { radius: 0, smart: false, smooth: 0, feather: 0, contrast: 0, shift: 0, invert: false };
type Edge = typeof NONE;

const SHOWN = [
  ["onion", "Onion skin", "O"],
  ["overlay", "Overlay", "V"],
  ["black", "On black", "A"],
  ["white", "On white", "T"],
  ["mask", "Black & white", "K"],
  ["layers", "On layers", "Y"],
] as const;
type Shown = (typeof SHOWN)[number][0];

const BRUSHES = [
  ["edge", "Refine edge brush", "wand", "Paint over hair, fur or leaves: what is fine in there is found (R)"],
  ["keep", "Add brush", "brush", "Paint over what belongs to it (B)"],
  ["drop", "Take away brush", "eraser", "Paint over what does not belong to it (E)"],
  ["hand", "Hand", "hand", "Move the page; the space bar does too (H)"],
] as const satisfies readonly (readonly [string, string, IconName, string])[];
type Brush = (typeof BRUSHES)[number][0];

type Out = "selection" | "mask" | "layer";

const said = (err: unknown) => (err instanceof Error ? err.message : String(err));

/** How you last looked at it, for the next time this visit. */
let lastShown: { show: Shown; covers: Record<string, number> } = { show: "overlay", covers: {} };
/** How far each view covers what is left out, to begin with: an overlay is
 * seen through, a ground is not. */
const coverOf = (show: Shown) => (show === "overlay" ? 50 : 100);

export function SelectAndMask({
  session,
  info,
  host,
  size,
  view,
  setView,
  fit,
  width,
  refresh,
  onClose,
}: {
  session: WasmSession;
  info: MatteInfo;
  /** What the canvas stands in, which the picture is laid over. */
  host: HTMLElement;
  size: [number, number];
  view: View;
  setView: (next: (v: View) => View) => void;
  fit: () => void;
  /** As wide as the panel it stands in front of. */
  width: number;
  refresh: () => void;
  /** Put away; with the layer it was given back to, where it was. */
  onClose: (kept: { to: Out; layer: number } | null) => void;
}) {
  const [edge, setEdge] = useState<Edge>(NONE);
  const [clean, setClean] = useState(false);
  const [amount, setAmount] = useState(100);
  const [show, setShow] = useState<Shown>(lastShown.show);
  const [covers, setCovers] = useState(lastShown.covers);
  const full = covers[show] ?? coverOf(show);
  const [band, setBand] = useState(false);
  const [first, setFirst] = useState(false);
  const [out, setOut] = useState<Out>(info.selection || info.layer === null || info.locked ? "selection" : "mask");
  const [brush, setBrush] = useState<Brush>("edge");
  const [width_, setBrushWidth] = useState(Math.max(8, info.hair * 3));
  const [busy, setBusy] = useState(false);
  const [trouble, setTrouble] = useState("");
  const [turn, setTurn] = useState(0);
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const ringRef = useRef<HTMLDivElement | null>(null);
  const settings = JSON.stringify({ ...edge, clean: clean ? amount / 100 : 0 });

  useEffect(() => {
    lastShown = { show, covers };
  }, [show, covers]);

  // Everything else in the editor waits: its tools and panels work on a
  // document this has in hand. The window's own buttons (close, a drag by
  // its bar) stay.
  useLayoutEffect(() => {
    const rest = [
      ...document.querySelectorAll<HTMLElement>(".topbar-tools, .topbar-menus > :not(.window-buttons), .workspace > *, .sheet-toggle"),
    ].filter((el) => !el.contains(host) && !el.inert);
    for (const el of rest) el.inert = true;
    return () => {
      for (const el of rest) el.inert = false;
    };
  }, [host]);

  // The picture, as it is set: rough at once while a slider moves or a
  // stroke is drawn, and at the screen's own sharpness a breath after.
  const slow = useRef(1);
  const tried = useRef(false);
  const draw = useCallback(
    (sharp: number) => {
      const canvas = canvasRef.current;
      if (!canvas) return;
      const [vw, vh] = size;
      const began = performance.now();
      try {
        if (show === "layers" && !first && !band) {
          canvas.hidden = true;
          session.matte_try(settings, view.zoom * sharp, view.x * sharp, view.y * sharp, Math.round(vw * sharp), Math.round(vh * sharp));
          tried.current = true;
          refresh();
        } else {
          if (tried.current) {
            tried.current = false;
            session.cancel_preview();
            refresh();
          }
          const [w, h] = [Math.max(1, Math.round(vw * sharp)), Math.max(1, Math.round(vh * sharp))];
          const as = show === "layers" ? "onion" : show;
          const seen = session.matte_view(settings, band ? "mask" : as, show === "layers" ? 1 : full / 100, first, band, view.zoom * sharp, view.x * sharp, view.y * sharp, w, h);
          canvas.width = w;
          canvas.height = h;
          canvas.getContext("2d")!.putImageData(new ImageData(new Uint8ClampedArray(seen), w, h), 0, 0);
          canvas.hidden = false;
        }
        setTrouble("");
      } catch (err) {
        setTrouble(said(err));
      }
      return performance.now() - began;
    },
    [session, settings, show, full, band, first, size, view, refresh],
  );
  useEffect(() => {
    const sharp = Math.min(window.devicePixelRatio || 1, Math.sqrt(4e6 / Math.max(1, size[0] * size[1])));
    let later = 0;
    const now = requestAnimationFrame(() => {
      const rough = Math.min(sharp, 1) * slow.current;
      const took = draw(rough) ?? 0;
      // A machine that cannot keep up is given fewer pixels to work out.
      if (took > 140) slow.current = Math.max(0.35, slow.current * 0.7);
      else if (took < 50) slow.current = Math.min(1, slow.current * 1.2);
      if (rough < sharp) later = window.setTimeout(() => draw(sharp), 180);
    });
    return () => {
      cancelAnimationFrame(now);
      window.clearTimeout(later);
    };
  }, [draw, size, turn]);

  // Strokes, and the page moved under them.
  const space = useRef(false);
  const fingers = useRef(new Map<number, [number, number]>());
  const held = useRef<{ id: number; does: "brush" | "pan"; x: number; y: number } | null>(null);
  const counted = useCallback(() => {
    setTurn((n) => n + 1);
  }, []);
  // What Ctrl+Z goes back through, in the order it was done: the strokes,
  // and between them the numbers as they were before each change (one drag
  // of a slider, or one number typed, is one change).
  type Set = { edge: Edge; clean: boolean; amount: number };
  const past = useRef<("stroke" | Set)[]>([]);
  const ahead = useRef<("stroke" | Set)[]>([]);
  const was = useRef<Set>({ edge, clean, amount });
  const changedAt = useRef(0);
  const [, setSteps] = useState(0);
  useEffect(() => {
    const before = was.current;
    was.current = { edge, clean, amount };
    if (before.edge === edge && before.clean === clean && before.amount === amount) return;
    const now = performance.now();
    if (now - changedAt.current > 700 || typeof past.current.at(-1) !== "object") past.current.push(before);
    changedAt.current = now;
    ahead.current = [];
    setSteps((n) => n + 1);
  }, [edge, clean, amount]);
  const step = useCallback(
    (back: boolean) => {
      if (held.current?.does === "brush") return;
      const [from, to] = back ? [past.current, ahead.current] : [ahead.current, past.current];
      const last = from.pop();
      if (!last) return;
      if (last === "stroke") {
        to.push(last);
        if (back ? session.matte_undo() : session.matte_redo()) counted();
      } else {
        to.push(was.current);
        was.current = last;
        setEdge(last.edge);
        setClean(last.clean);
        setAmount(last.amount);
      }
      changedAt.current = 0;
      setSteps((n) => n + 1);
    },
    [session, counted],
  );
  const lastAt = useRef<[number, number] | null>(null);
  const pageAt = (e: { clientX: number; clientY: number }): [number, number] => {
    const b = host.getBoundingClientRect();
    return [(e.clientX - b.left - view.x) / view.zoom, (e.clientY - b.top - view.y) / view.zoom];
  };
  const placeRing = (e: { clientX: number; clientY: number } | null) => {
    const ring = ringRef.current;
    if (!ring) return;
    ring.hidden = !e || brush === "hand";
    if (!e) return;
    const b = host.getBoundingClientRect();
    ring.style.transform = `translate(${e.clientX - b.left}px, ${e.clientY - b.top}px) translate(-50%, -50%)`;
  };
  const onDown = (e: React.PointerEvent) => {
    if (busy) return;
    (e.currentTarget as Element).setPointerCapture(e.pointerId);
    if (e.pointerType === "touch") {
      fingers.current.set(e.pointerId, [e.clientX, e.clientY]);
      // A second finger moves the page, and what the first had begun to
      // paint goes.
      if (fingers.current.size === 2) {
        if (held.current?.does === "brush") {
          session.matte_undo();
          past.current.pop();
          counted();
        }
        held.current = null;
        return;
      }
      if (fingers.current.size > 2) return;
    }
    if (held.current || (e.button !== 0 && e.button !== 1)) return;
    const pans = e.button === 1 || space.current || brush === "hand";
    held.current = { id: e.pointerId, does: pans ? "pan" : "brush", x: e.clientX, y: e.clientY };
    if (pans) return;
    const kind = brush === "edge" ? (e.altKey ? "edge-back" : "edge") : (brush === "keep") !== e.altKey ? "keep" : "drop";
    const [x, y] = pageAt(e);
    // With Shift, straight from where the last stroke ended.
    const line = e.shiftKey ? lastAt.current : null;
    session.matte_press(kind, ...(line ?? [x, y]), width_ / 2);
    if (line) session.matte_drag(x, y);
    lastAt.current = [x, y];
    past.current.push("stroke");
    ahead.current = [];
    counted();
  };
  const onMove = (e: React.PointerEvent) => {
    placeRing(e);
    const two = fingers.current;
    const was = two.get(e.pointerId);
    if (was && two.size === 2) {
      const other = [...two.entries()].find(([id]) => id !== e.pointerId)![1];
      const now: [number, number] = [e.clientX, e.clientY];
      const b = host.getBoundingClientRect();
      const apart = (p: [number, number]) => Math.max(1, Math.hypot(p[0] - other[0], p[1] - other[1]));
      const by = apart(now) / apart(was);
      const mid = (p: [number, number]) => [(p[0] + other[0]) / 2 - b.left, (p[1] + other[1]) / 2 - b.top];
      const [from, to] = [mid(was), mid(now)];
      two.set(e.pointerId, now);
      setView((v) => {
        const zoom = Math.min(64, Math.max(0.01, v.zoom * by));
        const k = zoom / v.zoom;
        return { zoom, x: to[0] - (from[0] - v.x) * k, y: to[1] - (from[1] - v.y) * k };
      });
      return;
    }
    const h = held.current;
    if (!h || h.id !== e.pointerId) return;
    if (h.does === "pan") {
      const [dx, dy] = [e.clientX - h.x, e.clientY - h.y];
      [h.x, h.y] = [e.clientX, e.clientY];
      setView((v) => ({ ...v, x: v.x + dx, y: v.y + dy }));
      return;
    }
    const between = e.nativeEvent.getCoalescedEvents?.() ?? [];
    for (const at of between.length ? between : [e]) {
      // A point every pixel or two of the screen is as fine as is seen.
      if (Math.hypot(at.clientX - h.x, at.clientY - h.y) < 1.5) continue;
      [h.x, h.y] = [at.clientX, at.clientY];
      lastAt.current = pageAt(at);
      session.matte_drag(...lastAt.current);
    }
    setTurn((n) => n + 1);
  };
  const onUp = (e: React.PointerEvent) => {
    fingers.current.delete(e.pointerId);
    if (held.current?.id === e.pointerId) held.current = null;
  };

  const cancel = useCallback(() => {
    session.matte_end();
    onClose(null);
  }, [session, onClose]);
  const give = useCallback(() => {
    if (busy) return;
    setBusy(true);
    // Said before it is begun: a large photograph takes a few seconds whole.
    window.setTimeout(() => {
      try {
        const layer = session.matte_finish(settings, out);
        onClose({ to: out, layer });
      } catch (err) {
        setTrouble(said(err));
        setBusy(false);
        setTurn((n) => n + 1);
      }
    }, 30);
  }, [busy, session, settings, out, onClose]);

  const sizeStep = (up: boolean) =>
    setBrushWidth((w) => Math.max(1, Math.min(2000, up ? Math.ceil(w * 1.25) : Math.floor(w / 1.25))));
  const zoomMid = (by: number) =>
    setView((v) => {
      const [cx, cy] = [size[0] / 2, size[1] / 2];
      const zoom = Math.min(64, Math.max(0.01, v.zoom * by));
      return { zoom, x: cx - ((cx - v.x) / v.zoom) * zoom, y: cy - ((cy - v.y) / v.zoom) * zoom };
    });
  const keys = (e: KeyboardEvent) => {
    if (e.isComposing) return;
    const t = e.target as Element | null;
    // A question asked over this one has the keys.
    if (document.querySelector(".modal-scrim, .sheet-scrim")) return;
    if (e.key === "Escape") {
      e.preventDefault();
      // In a number it lets go of the number: the whole window went with it.
      if (t instanceof HTMLInputElement && t.type !== "range" && t.type !== "checkbox") return t.blur();
      if (!busy) cancel();
      return;
    }
    const mod = e.ctrlKey || e.metaKey;
    const pressed = /^Key[A-Z]$/.test(e.code) && !/[a-z]/i.test(e.key) ? e.code.slice(3).toLowerCase() : e.key.toLowerCase();
    if (mod) {
      const does: Record<string, () => void> = {
        z: () => step(!e.shiftKey),
        y: () => step(false),
        "0": fit,
        "1": () => zoomMid(1 / view.zoom),
        "=": () => zoomMid(1.25),
        "+": () => zoomMid(1.25),
        "-": () => zoomMid(0.8),
        // Not the browser's own save, nor anything of the editor's.
        s: () => {},
      };
      if (does[pressed]) {
        e.preventDefault();
        does[pressed]();
      }
      return;
    }
    // From a tick box too: one is ticked last thing before OK.
    if (enterMeansGo(e) || (e.key === "Enter" && t instanceof HTMLInputElement)) {
      e.preventDefault();
      give();
      return;
    }
    if (e.key === " " && !(t instanceof HTMLButtonElement || t instanceof HTMLSelectElement || (t instanceof HTMLInputElement && t.type === "checkbox"))) {
      space.current = true;
      e.preventDefault();
      return;
    }
    if (e.altKey) return;
    const view_ = SHOWN.find(([, , key]) => key.toLowerCase() === pressed);
    const tool = { r: "edge", b: "keep", e: "drop", h: "hand" }[pressed] as Brush | undefined;
    if (view_) setShow(view_[0]);
    else if (tool) setBrush(tool);
    else if (pressed === "f") setShow((s) => SHOWN[(SHOWN.findIndex(([id]) => id === s) + 1) % SHOWN.length][0]);
    else if (pressed === "j") setBand((b) => !b);
    else if (pressed === "p") setFirst((b) => !b);
    else if (e.key === "[" || e.key === "]") sizeStep(e.key === "]");
    else return;
    e.preventDefault();
  };
  const latest = useRef(keys);
  latest.current = keys;
  useEffect(() => {
    const down = (e: KeyboardEvent) => latest.current(e);
    const up = (e: KeyboardEvent) => {
      if (e.key === " ") space.current = false;
    };
    const away = () => {
      space.current = false;
    };
    document.addEventListener("keydown", down);
    document.addEventListener("keyup", up);
    window.addEventListener("blur", away);
    return () => {
      document.removeEventListener("keydown", down);
      document.removeEventListener("keyup", up);
      window.removeEventListener("blur", away);
    };
  }, []);

  const slider = (label: string, key: "radius" | "smooth" | "feather" | "contrast" | "shift", min: number, max: number, unit: string, title: string, step = 1) => {
    // Most of what is ever wanted of a distance is at its low end.
    const curved = max === 250;
    const to = (v: number) => (curved ? Math.sqrt(v / max) * 1000 : v);
    const from = (v: number) => {
      const own = curved ? (v / 1000) ** 2 * max : v;
      return own < 10 && step < 1 ? Math.round(own * 10) / 10 : Math.round(own);
    };
    return (
      <label className="row" title={title}>
        <span>{label}</span>
        <input
          type="range"
          min={to(min)}
          max={curved ? 1000 : max}
          value={to(edge[key])}
          onChange={(e) => setEdge({ ...edge, [key]: from(Number(e.target.value)) })}
          onDoubleClick={() => setEdge({ ...edge, [key]: 0 })}
          aria-label={`${label} slider`}
          aria-valuetext={`${edge[key]} ${unit}`}
        />
        <NumberField min={min} max={max} step={step} value={edge[key]} onValue={(v) => setEdge((was) => ({ ...was, [key]: v }))} aria-label={label} />
        <span className="unit">{unit}</span>
      </label>
    );
  };
  const noLayer = info.layer === null;
  // The window itself has the keys as it opens: in its first list, the
  // letters would be the list's.
  const windowRef = useRef<HTMLDivElement | null>(null);
  useLayoutEffect(() => windowRef.current?.focus({ preventScroll: true }), []);

  return (
    <>
      {createPortal(
        <div
          className={`matte-stage${brush === "hand" ? " handing" : ""}`}
          onPointerDown={(e) => {
            e.stopPropagation();
            onDown(e);
          }}
          onPointerMove={(e) => {
            e.stopPropagation();
            onMove(e);
          }}
          onPointerUp={(e) => {
            e.stopPropagation();
            onUp(e);
          }}
          onPointerCancel={onUp}
          onPointerLeave={() => placeRing(null)}
          onContextMenu={(e) => {
            e.preventDefault();
            e.stopPropagation();
          }}
          onDoubleClick={(e) => e.stopPropagation()}
        >
          <canvas ref={canvasRef} style={{ width: size[0], height: size[1] }} role="img" aria-label="The cut-out" />
          <div ref={ringRef} className="matte-ring" hidden style={{ width: width_ * view.zoom, height: width_ * view.zoom }} />
        </div>,
        host,
      )}
      <div ref={windowRef} tabIndex={-1} className="matte-window" role="dialog" aria-label="Select and Mask" aria-busy={busy} style={{ width, "--matte-top": `${Math.round(host.getBoundingClientRect().top)}px` } as React.CSSProperties}>
        <h2>Select and Mask</h2>
        <p className="modal-aside">{info.selection ? "What is selected" : "The mask"}{info.name ? ` on “${info.name}”` : ""}</p>

        <section aria-label="View">
          <h3>View</h3>
          <label className="row">
            <span>Show</span>
            <select value={show} onChange={(e) => setShow(e.target.value as Shown)} aria-label="Show it" title="How the cut-out is shown (F goes through them)">
              {SHOWN.map(([id, name, key]) => (
                <option key={id} value={id}>
                  {name} ({key})
                </option>
              ))}
            </select>
          </label>
          {show !== "mask" && show !== "layers" && (
            <label className="row" title="How far what is left out is covered">
              <span>Opacity</span>
              <input type="range" min={0} max={100} value={full} onChange={(e) => setCovers({ ...covers, [show]: Number(e.target.value) })} aria-label="View opacity" />
              <span className="unit wide">{full}%</span>
            </label>
          )}
          <div className="row checks">
            <label title="Where the edge is looked for (J)">
              <input type="checkbox" checked={band} onChange={(e) => setBand(e.target.checked)} /> Show edge
            </label>
            <label title="As it was before this window (P)">
              <input type="checkbox" checked={first} onChange={(e) => setFirst(e.target.checked)} /> Show original
            </label>
          </div>
        </section>

        <section aria-label="Brushes">
          <h3>Brushes</h3>
          <div className="row matte-tools" role="group" aria-label="Brush in hand">
            {BRUSHES.map(([id, name, icon, title]) => (
              <button key={id} className="chrome-button icon-only" aria-pressed={brush === id} aria-label={name} title={`${name} — ${title}`} onClick={() => setBrush(id)}>
                <Icon name={icon} />
              </button>
            ))}
            <span className="matte-steps">
              <button className="chrome-button icon-only" aria-label="Undo stroke" title={macWords("Undo the last stroke or change (Ctrl+Z)")} disabled={past.current.length === 0} onClick={() => step(true)}>
                <Icon name="undo" />
              </button>
              <button className="chrome-button icon-only" aria-label="Redo stroke" title={macWords("Redo it (Ctrl+Shift+Z)")} disabled={ahead.current.length === 0} onClick={() => step(false)}>
                <Icon name="redo" />
              </button>
            </span>
          </div>
          {brush !== "hand" && (
            <label className="row" title="[ and ] change it too">
              <span>Size</span>
              <input
                type="range"
                min={0}
                max={1000}
                value={Math.sqrt(width_ / 2000) * 1000}
                onChange={(e) => setBrushWidth(Math.max(1, Math.round((Number(e.target.value) / 1000) ** 2 * 2000)))}
                aria-label="Brush size slider"
              />
              <NumberField min={1} max={2000} value={width_} onValue={setBrushWidth} aria-label="Brush size" />
              <span className="unit">px</span>
            </label>
          )}
          <p className="modal-aside">{macWords(brush === "edge" ? "Alt puts it back as it was." : brush === "hand" ? "Drag to move the page." : "Alt does the opposite.")}</p>
        </section>

        <section aria-label="Edge detection">
          <h3>Edge detection</h3>
          {slider("Radius", "radius", 0, 250, "px", "How far from the edge hair, fur or leaves are looked for", 0.1)}
          <div className="row checks">
            <label title="Look far only where there is hair, and close by where the edge is clean">
              <input type="checkbox" checked={edge.smart} onChange={(e) => setEdge({ ...edge, smart: e.target.checked })} /> Smart radius
            </label>
            <button
              className="mask-button"
              title="A radius for hair by the size of the photograph, smart, with the background's colour taken out"
              onClick={() => {
                setEdge({ ...edge, radius: info.hair, smart: true });
                if (info.picture && !info.locked) {
                  setClean(true);
                  if (out === "selection") setOut("layer");
                }
              }}
            >
              Refine hair
            </button>
          </div>
        </section>

        <section aria-label="Global refinements">
          <h3>Global refinements</h3>
          {slider("Smooth", "smooth", 0, 100, "", "Round off jags along the edge")}
          {slider("Feather", "feather", 0, 250, "px", "Soften the edge over this many pixels", 0.1)}
          {slider("Contrast", "contrast", 0, 100, "%", "Make a soft edge crisper")}
          {slider("Shift edge", "shift", -100, 100, "%", "Take the edge in (below 0) or out (above)")}
          <div className="row checks">
            <label title="Keep what is left out, and leave out what is kept">
              <input type="checkbox" checked={edge.invert} onChange={(e) => setEdge({ ...edge, invert: e.target.checked })} /> Invert
            </label>
            <button
              className="mask-button"
              title="Every slider back to nothing; the strokes stay"
              onClick={() => {
                setEdge(NONE);
                setClean(false);
              }}
            >
              Reset
            </button>
          </div>
        </section>

        <section aria-label="Output">
          <h3>Output</h3>
          <div className="row checks">
            <label title={info.picture ? "Take the old background's colour out of the edge" : "Only a photograph's own colours can be changed"}>
              <input
                type="checkbox"
                checked={clean}
                disabled={!info.picture}
                onChange={(e) => {
                  setClean(e.target.checked);
                  // A selection carries no colours.
                  if (e.target.checked && out === "selection") setOut("layer");
                }}
              />{" "}
              Decontaminate colours
            </label>
          </div>
          {clean && (
            <label className="row">
              <span>Amount</span>
              <input type="range" min={0} max={100} value={amount} onChange={(e) => setAmount(Number(e.target.value))} aria-label="Decontaminate amount" />
              <span className="unit wide">{amount}%</span>
            </label>
          )}
          <label className="row">
            <span>Output to</span>
            <select
              value={out}
              onChange={(e) => {
                setOut(e.target.value as Out);
                if (e.target.value === "selection") setClean(false);
              }}
              aria-label="Output to"
            >
              <option value="selection">Selection</option>
              <option value="mask" disabled={noLayer || info.locked}>
                Layer mask
              </option>
              <option value="layer" disabled={!info.picture}>
                New layer with mask
              </option>
            </select>
          </label>
        </section>

        <p className="modal-aside" role="status">
          {busy ? "Working it out at full size…" : trouble}
        </p>
        <div className="modal-actions">
          <button className="mask-button" onClick={cancel} disabled={busy}>
            Cancel
          </button>
          <button className="mask-button primary" onClick={give} disabled={busy}>
            OK
          </button>
        </div>
      </div>
    </>
  );
}
