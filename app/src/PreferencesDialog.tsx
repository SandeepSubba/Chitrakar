/** Everything the app remembers about how you like to work, in one
 * window.
 *
 * These settings existed before this did — they were just scattered
 * across the menus that happened to use them. Units, the grid and the
 * monitor profile were three separate stretches of the View menu; the
 * softness of a picked edge was an unlabelled number on a rail; how far
 * an arrow key moves a layer was a `1` written into the keyboard
 * handler and reachable from nowhere at all. A setting you cannot find
 * is a setting you do not have.
 *
 * The shape is Photoshop's and Affinity's both: a rail of categories on
 * the left, that category's settings on the right. It earns the extra
 * furniture at six groups — a flat list of eighteen controls is a
 * search problem, and every one of these apps arrived at the same
 * answer for the same reason.
 *
 * What is deliberately *not* here: anything about the open document.
 * Its size, its resolution, its press profile and its guides are the
 * file's own and travel with it; a preference is about the person and
 * stays on this machine. The one place they touch is "New documents",
 * which is not the document's size but the size the next one starts at.
 */

import { keepsFiles } from "./files";
import { confirmed } from "./ask";
import { Fragment, useEffect, useMemo, useRef, useState } from "react";
import { NumberField } from "./NumberField";
import { Icon, type IconName } from "./icons";
import {
  SUBJECT_MODEL,
  fetchSubjectModel,
  forgetSubjectModel,
  hasSubjectModel,
  stopSubjectFetch,
  subjectFetching,
  wasStopped,
} from "./subject";
import { isTauri } from "./nativeMenu";
import { said } from "./imports";
import {
  COMMANDS,
  COMMAND_GROUPS,
  boundChords,
  chordFromEvent,
  chordLabel,
  macWords,
  onAMac,
  browserKeeps,
  claimable,
  giveChord,
  restoreChord,
  restoreRow,
  type CommandId,
} from "./commands";
import { forgetFaces, keptNames } from "./localFonts";
import { UI_SCALES, withSettingsReset, type ExportFormat, type FingerDoes, type Prefs, type Theme, type Units, type WheelDoes } from "./prefs";
import {
  ALWAYS_SHOWN,
  KEY_SETS,
  KEY_SET_NAMES,
  type KeySet,
  RAIL,
  SELECT_TOOLS,
  SHAPE_TOOLS,
  TOOL_ABOUT,
  TOOL_ICONS,
  boundKeys,
  ownKey,
  type Tool,
  type ToolKeys,
} from "./tools";

export type PrefGroup =
  | "general"
  | "appearance"
  | "tools"
  | "keys"
  | "guides"
  | "selection"
  | "colour"
  | "new"
  | "export"
  | "raw";
type Group = PrefGroup;

const GROUPS: { id: Group; label: string; icon: IconName }[] = [
  { id: "general", label: "General", icon: "units" },
  { id: "appearance", label: "Appearance", icon: "palette" },
  { id: "tools", label: "Tools", icon: "brush" },
  { id: "keys", label: "Keys", icon: "keyboard" },
  { id: "guides", label: "Guides & grid", icon: "fit" },
  { id: "selection", label: "Selection", icon: "marquee" },
  { id: "colour", label: "Colour", icon: "proof" },
  { id: "new", label: "New documents", icon: "newDoc" },
  { id: "export", label: "Export", icon: "export" },
  { id: "raw", label: "Camera raw", icon: "image" },
];

/** Colours to reach for as an accent or for the sliders. Where one is
 * text on a panel it is lightened or darkened until it reads
 * (`accentAsText`), and a label on it is whichever of dark or white
 * reads better (`onColour`). */
const ACCENTS: [string, string][] = [
  ["Blue", "#5b7cfa"],
  ["Violet", "#9b72f2"],
  ["Teal", "#1fa79b"],
  ["Green", "#3fa35b"],
  ["Amber", "#e0a530"],
  ["Orange", "#ee7337"],
  ["Rose", "#e0517c"],
  ["Graphite", "#7d8494"],
];

const SCALE_NAMES: Record<number, string> = {
  0.9: "Compact",
  1: "Standard",
  1.125: "Large",
  1.25: "Larger",
};

const UNIT_NAMES: Record<Units, string> = {
  px: "Pixels",
  mm: "Millimetres",
  in: "Inches",
};

const FORMAT_NAMES: Record<ExportFormat, string> = {
  png: "PNG",
  jpeg: "JPEG",
  webp: "WebP",
  pdf: "PDF",
  svg: "SVG",
  tiff: "TIFF (CMYK)",
  psd: "PSD (layers)",
};

/** What each section of the rail is for, for those who hear the page. */
const RAIL_NAMES = ["Picking and moving", "Drawing", "Painting", "Changing the picture", "Looking"];
/** The rail's sections as the window lists them: the shared slots
 * opened out into the tools they hold, so each tool is its own row. */
const RAIL_ROWS: readonly (readonly Tool[])[] = RAIL.map((section) =>
  section.flatMap((t) =>
    t === "Select" ? [...SELECT_TOOLS] : t === "Rect" ? [...SHAPE_TOOLS] : [t],
  ),
);

export function PreferencesDialog({
  initialGroup,
  prefs,
  setPrefs,
  resetPrefs,
  hasScreenIcc,
  onLoadScreenIcc,
  onDisplayP3,
  onClearScreenIcc,
  lensFiles = [],
  onListLensFiles,
  onAddLensFiles,
  onForgetLensFile,
  menuRows = [],
  onClose,
}: {
  initialGroup?: PrefGroup;
  /** Every menu row a person may give a chord of their own, with the
   * way to it through the menus. */
  menuRows?: { id: string; path: string; label: string }[];
  prefs: Prefs;
  setPrefs: (p: Partial<Prefs>) => void;
  resetPrefs: () => void;
  hasScreenIcc: boolean;
  onLoadScreenIcc: () => void;
  onDisplayP3: () => void;
  onClearScreenIcc: () => void;
  /** lensfun's database files the editor reads lens profiles from: a
   * person's own, and in the desktop shell the system's. */
  lensFiles?: { name: string; lenses: number; system?: boolean }[];
  onListLensFiles?: () => void;
  onAddLensFiles?: (files: File[]) => void;
  onForgetLensFile?: (name: string) => void;
  onClose: () => void;
}) {
  const [group, setGroup] = useState<Group>(initialGroup ?? "general");
  // Each page opens at its top: the scroll of a long page was carried
  // onto the next, and the Keys page opened with its search field
  // above the fold.
  const paneRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    for (let el: HTMLElement | null = paneRef.current; el; el = el.parentElement) {
      if (el.scrollTop) el.scrollTop = 0;
      if (el.getAttribute("role") === "dialog") break;
    }
  }, [group]);
  /** Whether the subject model is kept in this browser (null while it is
   * being looked for), and how much of it is fetched while it is. */
  /** The faces added here or taken from the computer, by name. */
  const [fonts, setFonts] = useState<string[]>([]);
  const [subjectKept, setSubjectKept] = useState<boolean | null>(null);
  // A download started here and left running when the window closed is
  // shown again when it opens, and joined rather than started twice.
  const [subjectFetched, setSubjectFetched] = useState<number | null>(subjectFetching);
  const fetchSubject = async () => {
    // One joined, shown again, says nothing of how it ends: the press
    // that began it does. Each showing of this page said it again, four
    // windows for one stalled download.
    const joined = subjectFetching() !== null;
    setSubjectFetched(subjectFetching() ?? 0);
    try {
      await fetchSubjectModel(setSubjectFetched);
      setSubjectKept(true);
    } catch (err) {
      if (!wasStopped(err) && !joined) alert(`The subject model could not be downloaded: ${said(err)}.`);
    } finally {
      setSubjectFetched(null);
    }
  };
  useEffect(() => {
    if (group === "selection" && !isTauri()) {
      void hasSubjectModel().then(setSubjectKept);
      if (subjectFetching() !== null) void fetchSubject();
    }
    // Looked for each time the page is opened.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [group]);
  const lensInput = useRef<HTMLInputElement>(null);
  useEffect(() => {
    if (group === "raw") onListLensFiles?.();
    if (group === "general") void keptNames().then(setFonts);
    // Listed again each time the page is opened, not on every render.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [group]);
  const closeRef = useRef(onClose);
  closeRef.current = onClose;

  useEffect(() => {
    const key = (e: KeyboardEvent) => {
      if (e.key === "Escape") closeRef.current();
    };
    document.addEventListener("keydown", key);
    return () => document.removeEventListener("keydown", key);
  }, []);

  /** The tool keys as they stand, and which tool is waiting for a key
   * to be pressed for it. */
  const keys = useMemo(() => boundKeys(prefs.toolKeys, prefs.keySet), [prefs.toolKeys, prefs.keySet]);
  const [listening, setListening] = useState<Tool | null>(null);
  /** The chords as they stand, and which command or menu row is
   * waiting for one: `cmd:<id>` or `row:<id>`. */
  const chords = useMemo(
    () => boundChords(prefs.commandKeys, prefs.menuKeys),
    [prefs.commandKeys, prefs.menuKeys],
  );
  const [catching, setCatching] = useState<string | null>(null);
  /** Why the last key pressed was not taken, said under its own row. */
  const [refused, setRefused] = useState<string | null>(null);
  // A key button left waiting stops waiting when its page is left: out
  // of sight, it went on catching every key typed on the next page, and
  // a 5 typed into a number box became the Brush's key.
  useEffect(() => {
    setListening(null);
    setCatching(null);
    setRefused(null);
  }, [group]);
  // And when the hand goes elsewhere on it: a word typed to find a command
  // was caught as a chord, and Space on a tick given to a tool.
  useEffect(() => {
    if (!catching && !listening) return;
    const left = (e: Event) => {
      if (e.target instanceof Element && e.target.closest(".prefs-key.listening")) return;
      setListening(null);
      setCatching(null);
      setRefused(null);
    };
    window.addEventListener("pointerdown", left, true);
    window.addEventListener("focusin", left, true);
    return () => {
      window.removeEventListener("pointerdown", left, true);
      window.removeEventListener("focusin", left, true);
    };
  }, [catching, listening]);
  /** Words to find a menu row by. */
  const [rowQuery, setRowQuery] = useState("");
  useEffect(() => {
    if (!catching) return;
    const command = catching.startsWith("cmd:") ? (catching.slice(4) as CommandId) : null;
    const target: { command: CommandId } | { row: string } = command
      ? { command }
      : { row: catching.slice(4) };
    // Ahead of everyone else, so the chord pressed is caught rather than
    // obeyed: this window is reached by one of the chords being rebound.
    const key = (e: KeyboardEvent) => {
      if (e.key !== "Tab") e.preventDefault();
      e.stopPropagation();
      if (e.key === "Escape") {
        setRefused(null);
        setCatching(null);
        return;
      }
      // Tab is the way on, here as anywhere.
      if (e.key === "Tab" && !e.ctrlKey && !e.altKey && !e.metaKey) {
        setCatching(null);
        setRefused(null);
        return;
      }
      // A modifier on its own is the start of a chord, not a chord.
      if (["Control", "Meta", "Alt", "Shift", "Dead"].includes(e.key)) return;
      let next;
      if (e.key === "Backspace") {
        // Back to what it shipped with — a command's chord, taken back
        // from whoever holds it now; a menu row to its own, or to none.
        next = command
          ? restoreChord(command, prefs.commandKeys, prefs.menuKeys)
          : restoreRow((target as { row: string }).row, prefs.commandKeys, prefs.menuKeys);
      } else if (e.key === "Delete") {
        // No chord at all.
        next = giveChord(target, "", prefs.commandKeys, prefs.menuKeys);
      } else {
        const pressed = chordFromEvent(e);
        if (!claimable(pressed)) {
          // A letter on its own is a tool's, a bracket the brush's: say
          // so and keep listening rather than taking it.
          setRefused(
            pressed
              ? `${chordLabel(pressed)} on its own belongs to the tools — hold ${onAMac() ? "Cmd or Option" : "Ctrl or Alt"} with it.`
              : macWords("That key cannot be given; try a letter, a digit or a sign with Ctrl or Alt."),
          );
          return;
        }
        next = giveChord(target, pressed, prefs.commandKeys, prefs.menuKeys);
      }
      setRefused(null);
      setPrefs({ commandKeys: next.commandKeys, menuKeys: next.menuKeys });
      setCatching(null);
    };
    window.addEventListener("keydown", key, true);
    return () => window.removeEventListener("keydown", key, true);
  }, [catching, prefs.commandKeys, prefs.menuKeys, setPrefs]);
  useEffect(() => {
    if (!listening) return;
    const tool = listening;
    // On the window and ahead of everyone else, so the letter pressed
    // rebinds the tool rather than picking one, and Escape ends the
    // listening rather than the window.
    const key = (e: KeyboardEvent) => {
      if (e.key !== "Tab") e.preventDefault();
      e.stopPropagation();
      if (e.key === "Escape" || e.key === "Tab") {
        setRefused(null);
        setListening(null);
        return;
      }
      if (["Control", "Meta", "Alt", "Shift", "Dead"].includes(e.key)) return;
      // A letter that is not a Latin one is the key it stands on, as the
      // editor reads it when a tool is picked by it.
      const latin = /^Key([A-Z])$/.exec(e.code);
      const pressed =
        latin && !/[\x20-\x7e]/.test(e.key)
          ? latin[1].toLowerCase()
          : // And a digit's key is that digit, on a French keyboard too.
            /^Digit[0-9]$/.test(e.code)
            ? e.code.slice(5)
            : e.key.toLowerCase();
      const next: ToolKeys = { ...prefs.toolKeys };
      const restoring = e.key === "Backspace" || e.key === "Delete";
      // Back to the default is the default key asked for, changing hands
      // as any other key does: given back by dropping the rebindings
      // that held it, a chain of swaps left a tool with no key at all
      // (Brush given V, Pen given B, then Move restored: Brush's own B
      // was Pen's, and P picked nothing).
      const asked = restoring
        ? (ownKey(prefs.keySet, tool) ?? "")
        : pressed;
      if (restoring || (/^[a-z0-9]$/.test(pressed) && !e.ctrlKey && !e.metaKey && !e.altKey)) {
        // A key another tool holds changes hands: that tool gets the
        // key this one had, so nothing is left unreachable by the
        // swap. A key nobody holds is simply taken.
        const holder = keys.byKey[asked];
        const had = keys.own[tool].toLowerCase();
        if (holder && holder !== tool && keys.own[holder].toLowerCase() === asked) {
          // Restoring, the tool that held this default goes back to its
          // own when that is free (or is this tool's, which is moving
          // off it), and only otherwise takes the key this one had.
          const own = ownKey(prefs.keySet, holder);
          const ownFree = own !== undefined && (!keys.byKey[own] || keys.byKey[own] === tool);
          if (restoring && ownFree) delete next[holder];
          else if (had) next[holder] = had;
          else delete next[holder];
        }
        if (asked) next[tool] = asked;
        else delete next[tool];
      } else {
        // A modifier or an arrow is not a tool key, and nor is a chord
        // (Ctrl+B was taken as a plain B); keep listening, and say so.
        setRefused("A tool's key is one letter or digit on its own. Escape leaves it as it is.");
        return;
      }
      setRefused(null);
      // A rebinding that only says the default again is not kept.
      // (Of this tool's: another's may be what it was given in the other
      // set of letters, and is its key there.)
      if (next[tool] && ownKey(prefs.keySet, tool) === next[tool]) delete next[tool];
      setPrefs({ toolKeys: next });
      setListening(null);
    };
    window.addEventListener("keydown", key, true);
    return () => window.removeEventListener("keydown", key, true);
  }, [listening, keys, prefs.toolKeys, prefs.keySet, setPrefs]);

  /** A number typed into a field, kept as typed until it is one in
   * range (`NumberField`): a field cleared to type a new number read as
   * nought — `Number("")` is 0, not NaN — and was clamped to the least
   * at once, so clearing "0.5" and typing "5" gave 0.15. */
  const num = (
    label: string,
    value: number,
    set: (v: number) => void,
    opts: { min?: number; max?: number; step?: number; hint?: string } = {},
  ) => (
    <label className="row">
      {label}
      <NumberField
        min={opts.min ?? 0}
        max={opts.max}
        step={opts.step ?? 1}
        value={value}
        onValue={set}
        aria-label={label}
      />
      {opts.hint && <span className="hint">{opts.hint}</span>}
    </label>
  );

  const check = (
    label: string,
    value: boolean,
    set: (v: boolean) => void,
    hint?: string,
  ) => (
    <label className="row prefs-check">
      <input
        type="checkbox"
        checked={value}
        onChange={(e) => set(e.target.checked)}
        aria-label={label}
      />
      <span>{label}</span>
      {hint && <span className="hint">{hint}</span>}
    </label>
  );

  /** The accent the theme in force has of its own, read off the
   * stylesheet with the person's taken away for a moment — what the
   * colour picker starts from when nothing is chosen. */
  const readAccent = () => {
    const root = document.documentElement;
    const held = root.style.getPropertyValue("--accent");
    root.style.removeProperty("--accent");
    const own = getComputedStyle(root).getPropertyValue("--accent").trim();
    if (held) root.style.setProperty("--accent", held);
    return /^#[0-9a-f]{6}$/i.test(own) ? own : "#6c8cff";
  };
  const [themeAccent, setThemeAccent] = useState(readAccent);
  // Read again when the theme changes under it — once the page has taken
  // the new theme, which the editor round this window lays on after the
  // window has drawn: read as it drew, it was the other theme's accent.
  useEffect(() => {
    const frame = requestAnimationFrame(() => setThemeAccent(readAccent()));
    // And when the theme the page wears changes without the preference
    // changing — "as the system", and the system turned dark — which
    // left the picker on the other theme's accent.
    const watch = new MutationObserver(() => setThemeAccent(readAccent()));
    watch.observe(document.documentElement, { attributes: true, attributeFilter: ["data-theme"] });
    return () => {
      cancelAnimationFrame(frame);
      watch.disconnect();
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [prefs.theme]);

  /** A row of colours to choose from, the first being none of them:
   * the theme's own, or the accent's. */
  const swatchRow = (value: string, set: (c: string) => void, name: string, none: string) => (
    <>
      <button
        type="button"
        className={value === "" ? "prefs-swatch none active" : "prefs-swatch none"}
        aria-pressed={value === ""}
        aria-label={`${name}: ${none}`}
        title={none}
        onClick={() => set("")}
      />
      {ACCENTS.map(([label, hex]) => (
        <button
          key={hex}
          type="button"
          className={value === hex ? "prefs-swatch active" : "prefs-swatch"}
          style={{ background: hex }}
          aria-pressed={value === hex}
          aria-label={`${name}: ${label}`}
          title={label}
          onClick={() => set(hex)}
        />
      ))}
    </>
  );

  /** Why the key pressed was not taken, beside the button waiting for it
   * and spoken: at the head of the page it was far out of sight. */
  const refusal = (
    <p className="modal-note" role="status">
      {refused}
    </p>
  );

  /** One command or menu row and the button that takes a chord for it. */
  const chordRow = (key: string, label: string, chord: string, path?: string) => (
    <Fragment key={key}>
      <label className="row prefs-check prefs-tool">
        <span>
          {label}
          {path && <span className="prefs-path"> · {path}</span>}
          {!isTauri() && browserKeeps(chord) && (
            <span className="prefs-path"> · a browser keeps this chord for itself; give it another to use it here</span>
          )}
        </span>
        <button
          type="button"
          className={catching === key ? "prefs-key listening" : "prefs-key"}
          aria-label={`${label} chord: ${catching === key ? "waiting for keys" : chord ? chordLabel(chord) : "none"}`}
          title={
            catching === key
              ? "Press the keys for it; Escape leaves it as it is"
              : `The chord that runs ${label}: press to change it`
          }
          onClick={(e) => {
            e.preventDefault();
            setRefused(null);
            setCatching(catching === key ? null : key);
          }}
        >
          {catching === key ? "press…" : chord ? chordLabel(chord) : "none"}
        </button>
      </label>
      {catching === key && refusal}
    </Fragment>
  );

  return (
    <div className="modal-scrim" onPointerDown={onClose}>
      <div
        className="modal prefs-modal"
        role="dialog"
        aria-label="Preferences"
        onPointerDown={(e) => e.stopPropagation()}
      >
        <h2>Preferences</h2>
        <div className="prefs-body">
          <nav className="prefs-rail" aria-label="Preference groups">
            {GROUPS.map((g) => (
              <button
                key={g.id}
                className={g.id === group ? "prefs-tab active" : "prefs-tab"}
                aria-pressed={g.id === group}
                data-first-stop={g.id === group ? (group === "tools" ? "ahead" : "") : undefined}
                // Named outright: on a phone the word beside the icon is
                // put away, and a hidden word names nothing.
                aria-label={g.label}
                title={g.label}
                onClick={() => setGroup(g.id)}
              >
                <Icon name={g.icon} />
                <span>{g.label}</span>
              </button>
            ))}
          </nav>

          <div className="prefs-pane" ref={paneRef}>
            {group === "appearance" && (
              <>
                <label className="row">
                  Theme
                  <select
                    value={prefs.theme}
                    onChange={(e) => setPrefs({ theme: e.target.value as Theme })}
                    aria-label="Theme"
                  >
                    <option value="system">As the system</option>
                    <option value="dark">Dark</option>
                    <option value="light">Light</option>
                  </select>
                  <span className="hint">the windows and panels; the page is the page</span>
                </label>
                <div className="row prefs-colours" role="group" aria-label="Accent">
                  <span className="prefs-colours-name">Accent</span>
                  <div className="prefs-swatches">
                    {swatchRow(prefs.accent, (c) => setPrefs({ accent: c }), "Accent", "The theme's own")}
                    <input
                      type="color"
                      value={prefs.accent || themeAccent}
                      onChange={(e) => setPrefs({ accent: e.target.value })}
                      aria-label="Accent colour"
                      title="Any colour"
                    />
                  </div>
                </div>
                <p className="modal-aside">
                  The active tool, the picked layer, the buttons that say
                  yes. What is drawn over the picture keeps its own white
                  and black.
                </p>
                <div className="row prefs-colours" role="group" aria-label="Sliders and ticks">
                  <span className="prefs-colours-name">Sliders and ticks</span>
                  <div className="prefs-swatches">
                    {swatchRow(
                      prefs.sliderColor,
                      (c) => setPrefs({ sliderColor: c }),
                      "Slider colour",
                      "The same as the accent",
                    )}
                    <input
                      type="color"
                      value={prefs.sliderColor || prefs.accent || themeAccent}
                      onChange={(e) => setPrefs({ sliderColor: e.target.value })}
                      aria-label="Slider colour"
                      title="Any colour"
                    />
                  </div>
                </div>
                <label className="row">
                  Interface size
                  <select
                    value={prefs.uiScale}
                    onChange={(e) => setPrefs({ uiScale: Number(e.target.value) })}
                    aria-label="Interface size"
                  >
                    {UI_SCALES.map((s) => (
                      <option key={s} value={s}>
                        {SCALE_NAMES[s] ?? `${Math.round(s * 100)}%`}
                      </option>
                    ))}
                  </select>
                  <span className="hint">the menus, panels and windows; not the page</span>
                </label>
                {/* What the choices look like together, live. */}
                {/* A picture of controls, not controls: hidden from what
                    reads the page, which listed a second "Done". */}
                <div className="prefs-preview" aria-hidden="true">
                  <button type="button" className="mask-button primary" tabIndex={-1}>
                    Done
                  </button>
                  <span className="prefs-preview-row">Picked layer</span>
                  <input type="range" min={0} max={100} defaultValue={60} tabIndex={-1} aria-hidden />
                  <input type="checkbox" defaultChecked tabIndex={-1} aria-hidden />
                </div>
              </>
            )}

            {group === "general" && (
              <>
                <label className="row">
                  Units
                  <select
                    value={prefs.units}
                    onChange={(e) =>
                      setPrefs({ units: e.target.value as Units })
                    }
                    aria-label="Units"
                  >
                    {(Object.keys(UNIT_NAMES) as Units[]).map((u) => (
                      <option key={u} value={u}>
                        {UNIT_NAMES[u]}
                      </option>
                    ))}
                  </select>
                  <span className="hint">rulers and geometry fields</span>
                </label>
                <label className="row">
                  One finger
                  <select
                    value={prefs.finger}
                    onChange={(e) => setPrefs({ finger: e.target.value as FingerDoes })}
                    aria-label="One finger"
                  >
                    <option value="auto">Draws, until a pen is used</option>
                    <option value="draw">Draws</option>
                    <option value="pan">Moves the page</option>
                  </select>
                  <span className="hint">on a touch screen; two fingers always move it</span>
                </label>
                <label className="row">
                  The wheel
                  <select
                    value={prefs.wheel}
                    onChange={(e) => setPrefs({ wheel: e.target.value as WheelDoes })}
                    aria-label="The wheel"
                  >
                    <option value="auto">Zooms; two fingers on a trackpad scroll</option>
                    <option value="zoom">Zooms, a trackpad's too</option>
                    <option value="scroll">Scrolls, a mouse's too</option>
                  </select>
                  <span className="hint">{macWords("Ctrl or Alt held always zooms")}</span>
                </label>
                {num("Arrow key moves", prefs.nudge, (v) => setPrefs({ nudge: v }), {
                  min: 0.1,
                  max: 100,
                  step: 0.5,
                  hint: "px",
                })}
                {num(
                  "With shift held",
                  prefs.nudgeBig,
                  (v) => setPrefs({ nudgeBig: v }),
                  { min: 0.1, max: 1000, step: 1, hint: "px" },
                )}
                {check(
                  "Remember the open document",
                  prefs.keepDraft,
                  (v) => setPrefs({ keepDraft: v }),
                  "offered back next visit",
                )}
                {/* Only the desktop app has a graphics card of its own to
                    draw with: the browser's engine draws on the processor. */}
                {isTauri() &&
                  check(
                    "Draw the page with the graphics card",
                    prefs.gpuFrames,
                    (v) => setPrefs({ gpuFrames: v }),
                    "falls back to the processor wherever the card cannot draw a frame exactly",
                  )}
              </>
            )}

            {group === "general" && fonts.length > 0 && (
              <section className="prefs-fonts" aria-label="Fonts added here">
                <h3>Fonts added here</h3>
                <p className="modal-aside">
                  Kept for every visit. One taken off stays in the list, and on the page, until the editor is next opened.
                </p>
                <ul className="lens-files">
                  {fonts.map((name) => (
                    <li key={name}>
                      <span>{name}</span>
                      <button
                        type="button"
                        className="mask-button"
                        aria-label={`Take off ${name}`}
                        onClick={() => {
                          setFonts((all) => all.filter((n) => n !== name));
                          void forgetFaces([name]);
                        }}
                      >
                        Take off
                      </button>
                    </li>
                  ))}
                </ul>
              </section>
            )}

            {group === "keys" && (
              <>
                <p className="modal-aside">
                  What each command answers to. Press the chord shown
                  beside one and then the keys you want; a chord another
                  command holds changes hands. {onAMac() ? "Delete" : "Backspace"} puts one back to
                  what it shipped with and {onAMac() ? "Fn with Delete" : "Delete"} leaves it with none.
                  The tools' own keys are on the Tools page.
                </p>
                {/* At the top, and finding the commands as well as the
                    menus' rows: it stood halfway down the page, where
                    Edit › Keyboard shortcuts… gave it the focus out of
                    sight. */}
                <input
                  type="search"
                  className="prefs-find"
                  placeholder="Find a command"
                  aria-label="Find a command"
                  value={rowQuery}
                  onChange={(e) => setRowQuery(e.target.value)}
                  // Its letters are its own; Escape still closes the window,
                  // and a chord goes on to be kept from the browser.
                  onKeyDown={(e) => e.key !== "Escape" && !e.ctrlKey && !e.metaKey && e.stopPropagation()}
                />
                {COMMAND_GROUPS.map((section) => {
                  const q = rowQuery.trim().toLowerCase();
                  const found = COMMANDS.filter(
                    (c) =>
                      c.group === section &&
                      // (Only where a document has a file to save as another.)
                      (c.id !== "save-as" || isTauri() || keepsFiles()) &&
                      (!q || `${section} ${c.label}`.toLowerCase().includes(q)),
                  );
                  if (found.length === 0) return null;
                  return (
                    <div className="prefs-tools prefs-chords" key={section} role="group" aria-label={`${section} commands`}>
                      <span className="prefs-chord-group">{section}</span>
                      {found.map((c) => chordRow(`cmd:${c.id}`, c.label, chords.of[c.id]))}
                    </div>
                  );
                })}
                {menuRows.length > 0 && (
                  <div
                    className="prefs-tools prefs-chords"
                    role="group"
                    aria-label="Everything else in the menus"
                  >
                    <span className="prefs-chord-group">Everything else in the menus</span>
                    {menuRows
                      .filter((r) => {
                        const q = rowQuery.trim().toLowerCase();
                        return !q || `${r.path} ${r.label}`.toLowerCase().includes(q);
                      })
                      .map((r) =>
                        chordRow(`row:${r.id}`, r.label, chords.menuOf[r.id] ?? "", r.path),
                      )}
                  </div>
                )}
              </>
            )}

            {group === "tools" && (
              <>
                <p className="modal-aside">
                  Which tools are on the rail, and the key each answers
                  to. One put away is not gone: its key still picks it,
                  and it waits behind the slot at the end of the rail
                  with the others put away. Press a key to change it;
                  a key another tool holds changes hands, and {onAMac() ? "Delete" : "Backspace"}{" "}
                  puts a key back to what it shipped as.
                </p>
                <label className="row">
                  Tool letters
                  <select
                    value={prefs.keySet}
                    // The keys a person gave stay theirs over either.
                    onChange={(e) => setPrefs({ keySet: e.target.value as KeySet })}
                    aria-label="Tool letters"
                  >
                    {KEY_SETS.map((s) => (
                      <option key={s} value={s}>
                        {KEY_SET_NAMES[s]}
                      </option>
                    ))}
                  </select>
                </label>
                {RAIL_ROWS.map((section, i) => (
                  <div className="prefs-tools" key={i} role="group" aria-label={RAIL_NAMES[i]}>
                    {section.map((t) => {
                      const hidden = prefs.hiddenTools.includes(t);
                      const fixed = t === ALWAYS_SHOWN;
                      return (
                        <Fragment key={t}>
                          <label
                            className="row prefs-check prefs-tool"
                            title={fixed ? "The one tool the rail cannot do without" : macWords(TOOL_ABOUT[t])}
                          >
                            <input
                              type="checkbox"
                              checked={!hidden}
                              disabled={fixed}
                              onChange={(e) =>
                                setPrefs({
                                  hiddenTools: e.target.checked
                                    ? prefs.hiddenTools.filter((h) => h !== t)
                                    : [...prefs.hiddenTools, t],
                                })
                              }
                              aria-label={`${t} on the rail`}
                            />
                            <Icon name={TOOL_ICONS[t]} size={16} />
                            <span>{t}</span>
                            <button
                              type="button"
                              className={
                                listening === t ? "prefs-key listening" : "prefs-key"
                              }
                              aria-label={`${t} key: ${listening === t ? "waiting for a key" : keys.own[t] || (keys.hint[t] ? keys.hint[t].replace(/^.*then /, "") : "none")}`}
                              title={
                                listening === t
                                  ? "Press the key for it; Escape leaves it as it is"
                                  : `The key that picks ${t}: press to change it${
                                      t in prefs.toolKeys && prefs.toolKeys[t] !== ownKey(prefs.keySet, t) ? " (rebound)" : ""
                                    }`
                              }
                              onClick={(e) => {
                                e.preventDefault();
                                setRefused(null);
                                setListening(listening === t ? null : t);
                              }}
                            >
                              {listening === t ? "press…" : keys.own[t] || (keys.hint[t] ? keys.hint[t].replace(/^.*then /, "") : "none")}
                            </button>
                          </label>
                          {listening === t && refusal}
                        </Fragment>
                      );
                    })}
                  </div>
                ))}
                <p className="modal-aside">
                  And which groups of buttons the bar along the top shows.
                  Everything on them is on a menu as well.
                </p>
                {check("Document actions on the bar", prefs.barDocument, (v) =>
                  setPrefs({ barDocument: v }),
                  "new, open, place, save, export",
                )}
                {check("Region actions on the bar, while picking", prefs.barSelection, (v) =>
                  setPrefs({ barSelection: v }),
                  "pick out, invert, subject, feather",
                )}
                {check("Zoom on the bar", prefs.barZoom, (v) =>
                  setPrefs({ barZoom: v }),
                )}
              </>
            )}

            {group === "guides" && (
              <>
                {check("Show guides", prefs.showGuides, (v) =>
                  setPrefs({ showGuides: v }),
                )}
                <label className="row">
                  Grid
                  <select
                    value={prefs.grid}
                    onChange={(e) => setPrefs({ grid: Number(e.target.value) })}
                    aria-label="Grid"
                  >
                    <option value={0}>No grid</option>
                    {[8, 16, 32, 64].map((s) => (
                      <option key={s} value={s}>
                        Every {s} px
                      </option>
                    ))}
                  </select>
                </label>
                {num("Catches within", prefs.snap, (v) => setPrefs({ snap: v }), {
                  min: 0,
                  max: 64,
                  hint: "screen px · 0 to never catch",
                })}
              </>
            )}

            {group === "selection" && (
              <>
                {num("Soften the edge by", prefs.feather, (v) =>
                  setPrefs({ feather: v }),
                  { min: 0, max: 200, hint: "px · what a new region starts at" },
                )}
                <label className="row">
                  Subject pick lets go at
                  <input
                    type="range"
                    min={0}
                    max={100}
                    value={Math.round(prefs.subjectTolerance * 100)}
                    onChange={(e) =>
                      setPrefs({ subjectTolerance: Number(e.target.value) / 100 })
                    }
                    aria-label="Subject pick lets go at"
                  />
                  <span className="hint">
                    {Math.round(prefs.subjectTolerance * 100)}
                  </span>
                </label>
                <p className="modal-aside">
                  Higher leaves less of the picture a subject; lower takes in more
                  of what surrounds it. Only the
                  colour pick reads this — a subject model answers on its own
                  terms.
                </p>
                {!isTauri() && (
                  <>
                    <div className="row">
                      <span>Subject model</span>
                      {subjectFetched !== null ? (
                        <>
                          <progress max={1} value={subjectFetched} />
                          <span className="hint">{Math.round(subjectFetched * 100)}%</span>
                          <button className="mask-button" onClick={stopSubjectFetch}>
                            Stop
                          </button>
                        </>
                      ) : subjectKept ? (
                        <>
                          <span className="hint">Downloaded</span>
                          <button
                            className="mask-button"
                            onClick={async () => {
                              await forgetSubjectModel();
                              setSubjectKept(false);
                            }}
                          >
                            Remove
                          </button>
                        </>
                      ) : (
                        <button
                          className="mask-button"
                          disabled={subjectKept === null}
                          onClick={() => void fetchSubject()}
                        >
                          Download ({Math.round(SUBJECT_MODEL.bytes / 1e6)} MB)
                        </button>
                      )}
                    </div>
                    <label className="row check">
                      <input
                        type="checkbox"
                        checked={!prefs.subjectQuick}
                        onChange={(e) => setPrefs({ subjectQuick: !e.target.checked })}
                        aria-label="Offer the subject model"
                      />
                      Offer the model when selecting a subject
                    </label>
                    <p className="modal-aside">
                      Select › Subject picks the way a person would with the model —
                      the whole person, everyone in a group, a white shirt against a
                      white wall. It is U²-Net (Apache-2.0), downloaded once from
                      Hugging Face and kept in this browser. Without it the subject
                      is picked by colour.
                    </p>
                  </>
                )}
              </>
            )}

            {group === "colour" && (
              <>
                <p className="modal-aside">
                  How this screen shows colour. Nothing here changes the
                  document — the profile it will be printed through is the
                  file's own and is loaded from Image › Load press profile….
                </p>
                <div className="row">
                  <span>Monitor profile</span>
                  <button className="mask-button" onClick={onLoadScreenIcc}>
                    {hasScreenIcc ? "Replace…" : "Load…"}
                  </button>
                  <button className="mask-button" onClick={onDisplayP3}>
                    Display P3
                  </button>
                  {hasScreenIcc && (
                    <button className="mask-button" onClick={onClearScreenIcc}>
                      Show sRGB as it is
                    </button>
                  )}
                </div>
              </>
            )}

            {group === "raw" && (
              <>
                <p className="modal-aside">
                  A raw file from a camera that writes no lens corrections
                  into it (Canon, Nikon, Sony, and others) can be put right
                  from lensfun's lens profiles: distortion, colour fringes
                  and dark corners, at the focal length and aperture the
                  photograph was taken at. They are not included with the
                  editor — lensfun's database is shared under CC BY-SA 3.0 —
                  so add the files for your cameras: lensfun's{" "}
                  <code>data/db</code> folder, such as{" "}
                  <code>slr-canon.xml</code> and <code>mil-canon.xml</code>.
                  Fuji's and DNG files carry their own corrections and do
                  not need them.
                </p>
                <div className="row">
                  <span>Lens profiles</span>
                  <button className="mask-button" onClick={() => lensInput.current?.click()}>
                    Add files…
                  </button>
                  <input
                    ref={lensInput}
                    type="file"
                    accept=".xml,application/xml,text/xml"
                    multiple
                    hidden
                    aria-label="Lens profile files"
                    onChange={(e) => {
                      const picked = Array.from(e.target.files ?? []);
                      e.target.value = "";
                      if (picked.length > 0) onAddLensFiles?.(picked);
                    }}
                  />
                </div>
                {lensFiles.length === 0 ? (
                  <p className="modal-aside">None yet.</p>
                ) : (
                  <ul className="lens-files" aria-label="Lens profile list">
                    {lensFiles.map((f) => (
                      <li key={`${f.system ? "system" : "mine"}:${f.name}`}>
                        <span className="lens-file-name">{f.name}</span>
                        <span className="lens-file-count">
                          {f.lenses} {f.lenses === 1 ? "lens" : "lenses"}
                          {f.system ? " · this computer's" : ""}
                        </span>
                        {!f.system && (
                          <button
                            className="mask-button"
                            aria-label={`Forget ${f.name}`}
                            onClick={() => onForgetLensFile?.(f.name)}
                          >
                            Forget
                          </button>
                        )}
                      </li>
                    ))}
                  </ul>
                )}
              </>
            )}

            {group === "new" && (
              <>
                {num("Width", prefs.newWidth, (v) => setPrefs({ newWidth: v }), {
                  min: 1,
                  max: 30000,
                  hint: "px",
                })}
                {num(
                  "Height",
                  prefs.newHeight,
                  (v) => setPrefs({ newHeight: v }),
                  { min: 1, max: 30000, hint: "px" },
                )}
                {num("Resolution", prefs.newDpi, (v) => setPrefs({ newDpi: v }), {
                  min: 1,
                  max: 9600,
                  hint: "dpi",
                })}
                <p className="modal-aside">
                  What the new-document window opens on. It can still be
                  changed there.
                </p>
              </>
            )}

            {group === "export" && (
              <>
                <label className="row">
                  Format
                  <select
                    value={prefs.exportFormat}
                    onChange={(e) =>
                      setPrefs({ exportFormat: e.target.value as ExportFormat })
                    }
                    aria-label="Format"
                  >
                    {(Object.keys(FORMAT_NAMES) as ExportFormat[]).map((f) => (
                      <option key={f} value={f}>
                        {FORMAT_NAMES[f]}
                      </option>
                    ))}
                  </select>
                </label>
                <label className="row">
                  JPEG quality
                  <input
                    type="range"
                    min={1}
                    max={100}
                    value={prefs.jpegQuality}
                    onChange={(e) =>
                      setPrefs({ jpegQuality: Number(e.target.value) })
                    }
                    aria-label="JPEG quality"
                  />
                  <span className="hint">{prefs.jpegQuality}</span>
                </label>
                <p className="modal-aside">
                  What the export window opens on. The size of the file is
                  shown there before anything is written.
                </p>
              </>
            )}
          </div>
        </div>

        <div className="modal-actions">
          <button
            className="mask-button"
            onClick={(e) => {
              const done = e.currentTarget.nextElementSibling;
              const back = () => {
                resetPrefs();
                // The button greys itself out, having nothing left to put
                // back, and the focus would fall out of the window: it
                // goes to Done beside it.
                if (done instanceof HTMLElement) done.focus();
              };
              if (
                confirmed(
                  "Put every setting back as it came? Your kept brushes, export setups, develop presets, recent files and colours and the watermark stay.",
                  back,
                )
              )
                back();
            }}
            disabled={
              JSON.stringify(prefs) === JSON.stringify(withSettingsReset(prefs))
            }
          >
            Put everything back
          </button>
          <button className="mask-button primary" onClick={onClose}>
            Done
          </button>
        </div>
      </div>
    </div>
  );
}
