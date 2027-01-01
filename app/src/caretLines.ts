/** Where the caret stands in a block of text and what a pick covers, as the
 * page sets it: read from the engine (`caret_lines`), whose lines, columns,
 * bullets and sizes no text box of a browser lays out. Offsets are a
 * script's (UTF-16), and lengths are the block's own pixels. */

export interface CaretLine {
  from: number;
  to: number;
  top: number;
  height: number;
  /** The caret before each letter and past the last: `to - from + 1`. */
  carets: Float32Array;
  /** Each letter's two sides. */
  lefts: Float32Array;
  rights: Float32Array;
}

export function readCaretLines(said: Float32Array): CaretLine[] {
  const out: CaretLine[] = [];
  let at = 0;
  while (at + 5 <= said.length) {
    const [from, to] = [said[at]!, said[at + 1]!];
    const n = to - from;
    if (!(n >= 0) || at + 5 + n * 3 > said.length) break;
    out.push({
      from,
      to,
      top: said[at + 2]!,
      height: said[at + 3]!,
      carets: said.subarray(at + 4, at + 5 + n),
      lefts: said.subarray(at + 5 + n, at + 5 + n * 2),
      rights: said.subarray(at + 5 + n * 2, at + 5 + n * 3),
    });
    at += 5 + n * 3;
  }
  return out;
}

/** Which line the caret at `index` is on: one it was broken after a space at
 * begins the next. */
export function lineOf(lines: CaretLine[], index: number): number {
  for (let i = lines.length - 1; i > 0; i--) if (lines[i]!.from <= index) return i;
  return 0;
}

export function caretAt(lines: CaretLine[], index: number): { x: number; top: number; height: number } | null {
  const line = lines[lineOf(lines, index)];
  if (!line) return null;
  const k = Math.max(0, Math.min(index - line.from, line.to - line.from));
  return { x: line.carets[k]!, top: line.top, height: line.height };
}

/** The last place on a line: before the space it was broken at. */
export function lineEnd(lines: CaretLine[], i: number): number {
  const [line, next] = [lines[i]!, lines[i + 1]];
  return next && next.from === line.to && line.to > line.from ? line.to - 1 : line.to;
}

type Pieces = { segment(t: string): Iterable<{ index: number; segment: string }> };
/** The browser's own cutter of text into letters or words, where it has one. */
function cutter(granularity: "grapheme" | "word"): Pieces | null {
  const Seg = (Intl as unknown as { Segmenter?: new (l?: string, o?: { granularity: string }) => Pieces }).Segmenter;
  return Seg ? new Seg(undefined, { granularity }) : null;
}

let stopsOf: { text: string; stops: Set<number> | null } = { text: "", stops: null };
/** The places between the letters of a text, as a person counts letters: a
 * Hindi or Thai consonant with its signs is one, and so is an accent typed
 * after its letter. Null where every place is one. */
function letterStops(text: string): Set<number> | null {
  if (stopsOf.text !== text) {
    // (Below the first combining mark there is none.)
    const cut = /[^\u0000-\u02ff]/.test(text) ? cutter("grapheme") : null;
    stopsOf = { text, stops: cut ? new Set([...cut.segment(text)].map((g) => g.index)).add(text.length) : null };
  }
  return stopsOf.stops;
}

/** The place in `text` nearest to a point of the block, never inside a
 * letter: a pick that ended there made bold half of one, and it came apart. */
export function indexAt(lines: CaretLine[], x: number, y: number, text: string, on = lineAt(lines, y)): number {
  const line = lines[on];
  if (!line) return 0;
  const last = lineEnd(lines, on) - line.from;
  const stops = letterStops(text);
  let [best, near] = [0, Infinity];
  for (let k = 0; k <= last; k++) {
    // (Not into the middle of a letter that is two of a script's.)
    if (k > 0 && k < last && line.lefts[k] === line.lefts[k - 1] && line.rights[k] === line.rights[k - 1] && line.rights[k]! > line.lefts[k]!) continue;
    if (k > 0 && k < last && stops && !stops.has(line.from + k)) continue;
    const far = Math.abs(line.carets[k]! - x);
    if (far < near) [best, near] = [k, far];
  }
  return line.from + best;
}

function lineAt(lines: CaretLine[], y: number): number {
  for (let i = lines.length - 1; i > 0; i--) {
    const [above, line] = [lines[i - 1]!, lines[i]!];
    // Between two paragraphs, the nearer.
    const foot = above.top + above.height;
    if (y >= (foot < line.top ? (foot + line.top) / 2 : line.top)) return i;
  }
  return 0;
}

/** What a pick covers, a rectangle or more a line: `[x, y, w, h]`. */
export function pickBoxes(lines: CaretLine[], start: number, end: number): [number, number, number, number][] {
  const out: [number, number, number, number][] = [];
  for (const [i, line] of lines.entries()) {
    if (start > line.to || end < line.from || start === end) continue;
    const [a, b] = [Math.max(start, line.from) - line.from, Math.min(end, line.to) - line.from];
    let run: [number, number] | null = null;
    const put = () => {
      if (run && run[1] > run[0]) out.push([run[0], line.top, run[1] - run[0], line.height]);
      run = null;
    };
    for (let k = a; k < b; k++) {
      const [l, r] = [line.lefts[k]!, line.rights[k]!];
      if (run && (Math.abs(l - run[1]) < 0.6 || Math.abs(r - run[0]) < 0.6 || (l >= run[0] && r <= run[1]))) {
        run = [Math.min(run[0], l), Math.max(run[1], r)];
      } else {
        put();
        run = [l, r];
      }
    }
    put();
    // The line break itself, picked with what is after it.
    if (end > line.to && start <= line.to && lines[i + 1] && lines[i + 1]!.from > line.to) {
      const x = line.carets[line.to - line.from]!;
      out.push([x, line.top, line.height * 0.25, line.height]);
    }
  }
  return out;
}

/** Up or down a line, to the place nearest to where the caret was; past the
 * first line or the last, to the text's own end. */
export function lineStep(lines: CaretLine[], index: number, by: 1 | -1, x: number, text: string): number {
  const to = lineOf(lines, index) + by;
  if (to < 0) return 0;
  if (to >= lines.length) return lines[lines.length - 1]?.to ?? 0;
  return indexAt(lines, x, 0, text, to);
}

/** Written with no space between its words. */
const UNSPACED =
  /[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Thai}\p{Script=Lao}\p{Script=Khmer}\p{Script=Myanmar}]/u;
const LETTER = /[\p{L}\p{N}\p{M}'’_]/u;

/** The word `index` is in, as two presses pick it, or what is between. */
export function wordAt(text: string, index: number): [number, number] {
  const letters = [...text.matchAll(/./gsu)].map((m): [number, string] => [m.index, m[0]]);
  let k = letters.findIndex(([at, c]) => index < at + c.length);
  if (k < 0) k = letters.length - 1;
  if (k < 0) return [0, 0];
  // On the edge after a word, the word.
  if (!LETTER.test(letters[k]![1]) && k > 0 && letters[k]![0] === index && LETTER.test(letters[k - 1]![1])) k--;
  const kind = (c: string) => (LETTER.test(c) ? 1 : c === "\n" ? 2 : /\s/.test(c) ? 3 : 4);
  const of = kind(letters[k]![1]);
  if (of === 2) return [index, index];
  let [a, b] = [k, k];
  while (a > 0 && kind(letters[a - 1]![1]) === of) a--;
  while (b + 1 < letters.length && kind(letters[b + 1]![1]) === of) b++;
  const [from, to] = [letters[a]![0], letters[b]![0] + letters[b]![1].length];
  // Of Japanese, Chinese or Thai that is the whole sentence: the word in it,
  // by the browser's own dictionary.
  const run = text.slice(from, to);
  const cut = of === 1 && UNSPACED.test(run) ? cutter("word") : null;
  for (const w of cut ? cut.segment(run) : []) {
    const [s, e] = [from + w.index, from + w.index + w.segment.length];
    if (index < e || e === to) return [s, e];
  }
  return [from, to];
}

/** The paragraph it is in, as three presses pick it. */
export function paragraphAt(text: string, index: number): [number, number] {
  const from = text.lastIndexOf("\n", index - 1) + 1;
  const to = text.indexOf("\n", index);
  return [from, to < 0 ? text.length : to];
}
