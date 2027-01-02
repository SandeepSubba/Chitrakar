/**
 * A number typed into a box, the way a hand types one: what is typed is
 * kept as typed while the box has the caret, and a value is handed on
 * only once it is a whole number in range. So "-" on the way to "-5",
 * "1" on the way to "12" with a least of 3, and an emptied box on the way
 * to a new number are passed through rather than turned at once into 0,
 * the least or the most — which is what every box here used to do, since
 * `Number("")` is 0 and each keystroke was clamped as it came. When the
 * caret leaves, what is there is clamped into range and handed on, or,
 * if it is not a number at all, the box shows the value it had.
 *
 * Keys stay in the box (a digit is not a tool's key), except Escape and
 * Enter, which a window round it still hears; in the panel, where Escape would
 * let go of the layer, it lets go of the box instead, dropping what was
 * typed and not yet a number.
 */
import { useEffect, useRef, useState } from "react";
import { flushSync } from "react-dom";
import { commaIsDecimal, plainDigits, readWritten, settleTyped } from "./numberText";

// In every number box on the page: Arabic-Indic or Persian digits are
// digits, and a comma is a decimal or a thousands mark as `numberText`
// reads it. The page is English to the browser, so "12,5" typed into W
// came out 125 and ١٠٠ was dropped without a word; then, read always as
// a decimal, "1,920" typed into New document's width made a page two
// pixels wide. A box of numbers cannot hold a comma, so a typed one goes
// in as a point and is counted, and what it was is settled when the
// caret leaves the box or Enter is pressed: before three digits, or one
// of several, it was a thousands mark.
const typed = new WeakMap<HTMLInputElement, { commas: number; point: boolean }>();
/** Boxes whose whole text was just picked (Ctrl+A): what is typed next
 * replaces it, and what was counted of it goes. */
const wholly = new WeakSet<HTMLInputElement>();
const numberBox = (at: EventTarget | null): at is HTMLInputElement =>
  at instanceof HTMLInputElement && at.type === "number";
if (typeof document !== "undefined") {
  const commaDecimal = commaIsDecimal(typeof navigator !== "undefined" ? navigator.language : undefined);
  document.addEventListener(
    "beforeinput",
    (e) => {
      const at = e.target;
      if (!numberBox(at)) return;
      const data = e.data ?? e.dataTransfer?.getData("text/plain") ?? null;
      if (!data) return;
      let plain: string;
      if (data.length > 1) {
        plain = readWritten(data, commaDecimal);
      } else {
        // What was counted is forgotten once the box is emptied or all
        // of it picked to be typed over: counted on, "2,5" corrected to
        // "7,5" settled as 75.
        const held = at.value;
        const emptied = held === "" && !at.validity.badInput;
        let marks = typed.get(at) ?? { commas: 0, point: false };
        if (emptied || wholly.has(at)) marks = { commas: 0, point: false };
        wholly.delete(at);
        const one = data === "," ? "," : plainDigits(data);
        // Typed over a part of it: the point in that part goes with it, and
        // the rest is a number half put right, whose marks are as they are.
        // Taken for a thousands mark, "12.5" with its ".5" typed over came
        // to 1257.
        const over = emptied ? "" : (window.getSelection()?.toString() ?? "");
        const part = over !== "" && over.length < held.length;
        if (part && over.includes(".")) marks = { commas: 0, point: false };
        // The point a comma went in as, taken back out: the comma was a
        // thousands mark after all.
        const unpoint = () => {
          if (!held.includes(".")) return;
          Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")?.set?.call(at, held.replace(/\./g, ""));
        };
        if (part && (one === "," || one === ".")) {
          plain = ".";
          marks = one === "," ? { commas: marks.commas + 1, point: marks.point } : { commas: marks.commas, point: true };
        } else if (one === "," && marks.commas === 0 && marks.point && (commaDecimal || /^[-+]?[1-9]\d{0,2}\.\d{3}$/.test(held))) {
          // "1.234,5": the point was the thousands mark, where the comma is
          // the decimal, and anywhere it is written so. Left in, the box
          // took the first and dropped the second, and a page 1234.5 wide
          // was made one pixel wide.
          unpoint();
          marks = { commas: 1, point: true };
          plain = ".";
        } else if (one === "," && !commaDecimal && (marks.commas > 0 || marks.point)) {
          // A second comma: the first was a thousands mark, and so is this.
          if (!marks.point) unpoint();
          marks = { commas: marks.commas + 1, point: true };
          plain = "";
        } else if (one === ",") {
          marks = { commas: marks.commas + 1, point: marks.point };
          plain = ".";
        } else if (one === "." && marks.commas > 0 && !marks.point) {
          // "1,920.5": a point after a comma makes the comma thousands.
          unpoint();
          marks = { commas: 0, point: true };
          plain = ".";
        } else if (one === "." && commaDecimal && marks.point && marks.commas === 0) {
          // A second point: the first was a thousands mark, and so is this.
          unpoint();
          plain = "";
        } else {
          if (one === ".") marks.point = true;
          plain = one;
        }
        typed.set(at, marks);
      }
      if (plain !== data) {
        e.preventDefault();
        if (plain) document.execCommand("insertText", false, plain);
      }
    },
    true,
  );
  const settle = (at: HTMLInputElement) => {
    const marks = typed.get(at);
    typed.delete(at);
    if (!marks) return;
    const value = settleTyped(at.value, marks.commas, marks.point, commaDecimal);
    if (value === at.value) return;
    // As though typed, so a box that keeps what was typed hears it.
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")?.set?.call(at, value);
    at.dispatchEvent(new Event("input", { bubbles: true }));
  };
  document.addEventListener("focusin", (e) => numberBox(e.target) && typed.delete(e.target), true);
  document.addEventListener("focusout", (e) => numberBox(e.target) && settle(e.target), true);
  document.addEventListener(
    "keydown",
    (e) => {
      if (!numberBox(e.target)) return;
      // And by Escape in a window that has taken each number as it was
      // typed: 1,500 let go of so was kept as 2.
      if (e.key === "Enter" || (e.key === "Escape" && e.target.closest(".modal"))) settle(e.target);
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "a") wholly.add(e.target);
      // Moving the caret lets go of the whole — with Ctrl or ⌘ held too
      // (Ctrl+End, ⌘→) — but a modifier alone, or Ctrl+C after Ctrl+A,
      // does not ("7,5" typed then was 75).
      else if (
        e.key.length > 1 &&
        !["Shift", "Control", "Meta", "Alt"].includes(e.key) &&
        (!(e.ctrlKey || e.metaKey) || /^(Arrow|Home|End|Page)/.test(e.key))
      )
        wholly.delete(e.target);
    },
    true,
  );
  // Emptied by Backspace or Delete, the box starts again.
  document.addEventListener(
    "input",
    (e) => {
      const at = e.target;
      if (!numberBox(at)) return;
      if (at.value === "" && !at.validity.badInput) typed.delete(at);
      // The point taken back out, typed as one or as a comma: what was
      // counted of it goes with it ("1," Backspace ",5" was 15, and "2.5"
      // put right to "2.75" was 275).
      else if ((e as InputEvent).inputType?.startsWith("delete") && !at.value.includes(".") && !at.validity.badInput) {
        typed.delete(at);
      }
    },
    true,
  );
}

type Props = {
  value: number;
  onValue: (v: number) => void;
  min?: number;
  max?: number;
  /** Whole numbers only. */
  integer?: boolean;
  /** What an emptied box means when the caret leaves it (a long edge
   * emptied is "none"); without it, an emptied box goes back. */
  blankAs?: number;
  /** Show this rather than the value (an empty box for "none"). */
  show?: string;
} & Omit<React.InputHTMLAttributes<HTMLInputElement>, "value" | "onChange" | "type" | "min" | "max">;

export function NumberField({ value, onValue, min, max, integer, blankAs, show, onKeyDown, onBlur, onFocus, ...rest }: Props) {
  const [draft, setDraft] = useState<string | null>(null);
  /** Escape let go of the box: what was typed is dropped, not settled. */
  const dropping = useRef(false);
  /** The value the box had as it was gone into: a number begun in it and
   * rubbed out again is not one, and the window was left at its first digit
   * — a page five pixels wide, from a box with nothing in it. */
  const had = useRef(value);
  /** The value this box last handed on: a value that comes back as
   * anything else was changed from outside — an Undo, a preset, a
   * double-click on the slider — and the box shows it rather than what
   * was being typed. */
  const handed = useRef(value);
  /** A number was just handed on, and the value coming back is the
   * window's answer to it — rounded to whole pixels, or worked back into
   * millimetres — not a change from outside: taken as one, it replaced
   * what was being typed under the caret, "100" mm becoming "1.06" after
   * its first digit, and Enter made the page four pixels wide. */
  const answering = useRef(false);
  useEffect(() => {
    if (value !== handed.current) {
      handed.current = value;
      if (answering.current) {
        answering.current = false;
        return;
      }
      setDraft(null);
      // And is what the box goes back to when it is rubbed out: undone after
      // an Enter, the number Enter took came back.
      had.current = value;
    }
  }, [value]);
  /** The window's own key handler as it stands after the latest render:
   * Enter settles what was typed first, and the window has to act on the
   * settled number, not the one before it. */
  const latestKeyDown = useRef(onKeyDown);
  latestKeyDown.current = onKeyDown;
  const give = (v: number) => {
    handed.current = v;
    answering.current = true;
    onValue(v);
    // Only the render this hands on brings the answer.
    setTimeout(() => {
      answering.current = false;
    }, 0);
  };
  const shown = show ?? (Number.isFinite(value) ? String(Math.round(value * 1000) / 1000) : "");
  const fits = (v: number) => (min === undefined || v >= min) && (max === undefined || v <= max);
  const read = (text: string): number | null => {
    if (text.trim() === "") return null;
    const v = Number(text);
    if (!Number.isFinite(v)) return null;
    return integer ? Math.round(v) : v;
  };
  // The browser counts a box's steps from its least: a scale that may be
  // as small as 0.001 went from 100 to 100.001 at a press of the arrow,
  // and one from 0.1 by halves from 1 to 1.1. The box is told the first
  // whole step at or over the least instead, so the arrows land on whole
  // steps; what may be typed is still held to the least itself.
  const by = rest.step === undefined ? 1 : Number(rest.step);
  let least = min;
  if (min !== undefined && by > 0) {
    const steps = min / by;
    if (Math.abs(steps - Math.round(steps)) > 1e-6) {
      const whole = Number((Math.ceil(steps) * by).toPrecision(12));
      if (max === undefined || whole <= max) least = whole;
    }
  }
  const settle = (text: string) => {
    setDraft(null);
    const v = read(text);
    // (What was taken is what it has now: rubbed out after an Enter, a
    // feather went back to what it was before the number Enter took.)
    if (v !== null) had.current = Math.min(max ?? Infinity, Math.max(min ?? -Infinity, v));
    if (v === null) {
      if (text.trim() === "" && blankAs !== undefined && blankAs !== value) give(blankAs);
      return;
    }
    const held = Math.min(max ?? Infinity, Math.max(min ?? -Infinity, v));
    if (held !== value) give(held);
  };
  return (
    <input
      {...rest}
      type="number"
      min={least}
      max={max}
      value={draft ?? shown}
      onFocus={(e) => {
        setDraft(e.currentTarget.value);
        had.current = value;
        onFocus?.(e);
      }}
      onChange={(e) => {
        const text = e.target.value;
        setDraft(text);
        const v = read(text);
        // (A step of the box's arrows is a number whole, as one typed is once
        // it is taken: rubbed out after two of them, it went back past both.)
        if (v !== null && fits(v) && !(e.nativeEvent instanceof InputEvent)) had.current = v;
        if (v !== null && fits(v) && v !== value) give(v);
        // Past the most, the most is what Enter will take, so it is what
        // the window is told now: kept at the last number that fitted, a
        // width of 40000 was said to print at 4000's size, and Enter made
        // a page 30000 wide. (Below the least is a number not yet typed
        // out — 5 on the way to 50 — and Enter does nothing with it.)
        else if (v !== null && max !== undefined && v > max && max !== value) give(max);
        else if (text.trim() === "" && e.target.validity.valid) {
          const blank = blankAs ?? had.current;
          if (!Object.is(blank, value)) give(blank);
        }
      }}
      onBlur={(e) => {
        if (dropping.current) {
          dropping.current = false;
          setDraft(null);
        } else {
          // A number past the box's range, left by pressing the window's
          // button: the box is held to the range and shows it, and the
          // press that left it is not acted on — acted on, a width of 0
          // made a page one pixel wide while the window still showed the
          // last width in range. Pressed again, it acts on what is shown.
          const typed = read(e.currentTarget.value);
          if (typed !== null && !fits(typed) && e.currentTarget.closest(".modal, .straighten-panel, .matte-window")) {
            // Only the window's own button, the one that acts on it: a
            // press elsewhere (Preferences' Put everything back) is its own.
            const stop = (ev: MouseEvent) => {
              if (!(ev.target instanceof Element && ev.target.closest(".primary"))) return;
              ev.stopPropagation();
              ev.preventDefault();
            };
            window.addEventListener("click", stop, { capture: true, once: true });
            window.setTimeout(() => window.removeEventListener("click", stop, { capture: true }), 700);
          }
          settle(e.currentTarget.value);
        }
        onBlur?.(e);
      }}
      onKeyDown={(e) => {
        const inWindow = !!e.currentTarget.closest(".modal, .straighten-panel, .matte-window");
        if (e.key === "Enter") {
          // What was typed is settled — held to the box's range — and the
          // window drawn with it before the window acts: acting first, it
          // used the last number in range on the way (a PDF placed at 200
          // dpi for 2000 typed, a stroke the old width), and the settled
          // one came after as a stray preview of its own.
          const text = e.currentTarget.value;
          // Below the least the box takes, Enter does nothing at all: held
          // up to it and acted on, a nought typed into Image size's scale
          // made the page one pixel square, and a Long edge of 5 wrote a
          // picture 16 wide — neither of them what the window showed,
          // which had put its button out. Leaving the box still holds it
          // up to the least, which the box then shows.
          // Above the most it is held to the most and acted on, which the
          // window then shows (Straighten's 60 is its 45).
          const typed = read(text);
          if (typed !== null && min !== undefined && typed < min) {
            e.preventDefault();
            e.stopPropagation();
            return;
          }
          flushSync(() => settle(text));
          latestKeyDown.current?.(e);
          // In a window that answers Enter itself (New document, Export)
          // it goes on to the window, unless the box's own handler took
          // it: held here, no box of New document could finish it.
          if (!e.defaultPrevented && inWindow) return;
        } else {
          onKeyDown?.(e);
        }
        if (e.key === "Escape") {
          // A window round the box hears it, the panels Straighten and
          // Feather stand in as much as a modal one.
          if (inWindow) return;
          dropping.current = true;
          e.currentTarget.blur();
        }
        // Its own keys stay its own, but a chord goes on to the editor:
        // undo or save with the caret here did nothing.
        if (!e.ctrlKey && !e.metaKey) e.stopPropagation();
      }}
    />
  );
}
