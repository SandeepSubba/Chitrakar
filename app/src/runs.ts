/** Style runs: the algebra of styling part of a text block.
 *
 * The engine holds a block's runs as byte ranges into its text, sorted,
 * non-overlapping, and saying only what they change. A textarea hands
 * out UTF-16 offsets instead, so everything here converts on the way in
 * and rebuilds the whole list on the way out — a block's text is short
 * enough that rebuilding is simpler and safer than patching ranges in
 * place, and it keeps the list in the shape the engine expects. */
import type { AuthoredColor, StyleRun, TextAlign, TextList, TextSpec } from "./engine";

/** What one run can say. `null` clears a choice back to the block's. */
export type Styling = {
  fill?: AuthoredColor | null;
  bold?: boolean | null;
  italic?: boolean | null;
  underline?: boolean | null;
  strike?: boolean | null;
  font?: string | null;
  /** A size of the run's own, in document pixels as the block's is. */
  size?: number | null;
  /** How far the run is raised off the line, in its own size; lowered
   * when negative. */
  baseline?: number | null;
  /** What the paragraph it is in is (`paragraphLists`). */
  list?: TextList | null;
  /** Tracking of its own, in ems of its size. */
  letter_spacing?: number | null;
  /** How the paragraph it is in is set (`paragraphAligns`). */
  align?: TextAlign | null;
};

const KEYS = ["fill", "bold", "italic", "underline", "strike", "font", "size", "baseline", "list", "letter_spacing", "align"] as const;

/** The byte offset of a UTF-16 index into `text`: the engine counts
 * bytes and a textarea counts code units, and they part company at the
 * first character that is not ASCII. */
export function byteAt(text: string, index: number): number {
  return new TextEncoder().encode(text.slice(0, index)).length;
}

function says(run: Styling): boolean {
  return KEYS.some((k) => run[k] !== undefined && run[k] !== null);
}

function same(a: Styling, b: Styling): boolean {
  return KEYS.every((k) => JSON.stringify(a[k] ?? null) === JSON.stringify(b[k] ?? null));
}

/** A run reduced to what it actually changes: choices it does not make,
 * and choices that are the block's own anyway, are dropped.
 *
 * The second half matters more than it looks. A run saying "not bold"
 * over a block that is not bold reads as saying nothing — but it is not
 * nothing to the engine, which lets a run override the block. Left
 * behind, it would quietly swallow a later Bold pressed on the block. */
function styling(run: Styling, block: Styling): Styling {
  const out: Styling = {};
  for (const k of KEYS) {
    const v = run[k];
    if (v === undefined || v === null) continue;
    if (JSON.stringify(v) === JSON.stringify(block[k] ?? null)) continue;
    (out as Record<string, unknown>)[k] = v;
  }
  return out;
}

/** Every point in the text where the styling can change. */
function marks(runs: StyleRun[], len: number, extra: number[]): number[] {
  const points = new Set<number>([0, len, ...extra]);
  for (const r of runs) {
    points.add(r.start);
    points.add(r.end);
  }
  return [...points].filter((p) => p >= 0 && p <= len).sort((a, b) => a - b);
}

/** The run governing `start..end`, if one covers the whole of it. */
function governing(runs: StyleRun[], start: number, end: number): StyleRun | undefined {
  return runs.find((r) => r.start <= start && r.end >= end);
}

/** The block's runs with `change` laid over the bytes `start..end`.
 *
 * The list is rebuilt from the boundaries out, so runs that overlapped
 * the range are split, ones that end up saying nothing are dropped, and
 * neighbours saying the same thing are joined back together — which
 * keeps styling a word and then unstyling it from leaving debris.
 *
 * `block` is the block's own styling, so a run that would only repeat it
 * is dropped rather than kept as a run that says nothing. */
export function styleRange(
  text: string,
  runs: StyleRun[],
  start: number,
  end: number,
  change: Styling,
  block: Styling = {},
): StyleRun[] {
  const len = new TextEncoder().encode(text).length;
  const cuts = marks(runs, len, [start, end]);
  const out: StyleRun[] = [];
  // A size given to letters and what is raised or lowered among them is the
  // letters': a superscript stays the part of them it was. (Picked alone, it
  // is given the size itself.)
  const sizeOf = (a: number, b: number) => governing(runs, a, b)?.size ?? block.size ?? null;
  const raised = (a: number, b: number) => !!governing(runs, a, b)?.baseline;
  const picked = cuts
    .slice(0, -1)
    .map((a, i): [number, number] => [a, cuts[i + 1]])
    .filter(([a, b]) => a < b && a >= start && b <= end);
  const sized = (a: number, b: number): Styling => {
    if (typeof change.size !== "number" || !raised(a, b)) return change;
    const at = picked.findIndex(([from]) => from === a);
    const on = at < 0 ? undefined : lettersOf(text, picked, at, raised);
    const [was, letters] = [sizeOf(a, b), on ? sizeOf(...on) : null];
    if (!was || !letters) return change;
    return { ...change, size: Math.round((was / letters) * change.size * 100) / 100 };
  };
  for (let i = 0; i + 1 < cuts.length; i++) {
    const [a, b] = [cuts[i], cuts[i + 1]];
    if (a >= b) continue;
    let piece: Styling = styling(governing(runs, a, b) ?? {}, block);
    if (a >= start && b <= end) piece = styling({ ...piece, ...sized(a, b) }, block);
    if (!says(piece)) continue;
    const last = out[out.length - 1];
    if (last && last.end === a && same(last, piece)) last.end = b;
    else out.push({ ...piece, start: a, end: b });
  }
  return out;
}

/** Which of `pieces` (byte ranges, the text's own order) a raised or
 * lowered one belongs to: the letters it touches, those before it first,
 * and otherwise the nearest of its line. A "1" that starts a line went by
 * the heading over it, and the "$" of "Only $19" by "Only". */
function lettersOf(
  text: string,
  pieces: [number, number][],
  at: number,
  raised: (a: number, b: number) => boolean,
): [number, number] | undefined {
  const bytes = new TextEncoder().encode(text);
  let [first, last] = [at, at];
  while (first > 0 && raised(...pieces[first - 1])) first--;
  while (last + 1 < pieces.length && raised(...pieces[last + 1])) last++;
  const [before, after] = [pieces[first - 1], pieces[last + 1]];
  if (!before || !after) return before ?? after;
  const [start, end] = [pieces[first][0], pieces[last][1]];
  const space = (c: number) => c === 0x20 || (c >= 0x09 && c <= 0x0d);
  if (!space(bytes[start - 1])) return before;
  if (!space(bytes[end])) return after;
  // Set apart on both sides: those of its own line.
  const line = (c: number) => c === 0x0a || c === 0x0d;
  let k = start - 1;
  while (k >= 0 && space(bytes[k]) && !line(bytes[k])) k--;
  return k < 0 || line(bytes[k]) ? after : before;
}

/** The size of the letters a raised or lowered run stands among, and
 * whether it is one of their own rather than the block's. */
function lettersBy(t: TextSpec, r: StyleRun): { size: number; own: boolean } {
  const runs = t.runs ?? [];
  const cuts = marks(runs, new TextEncoder().encode(t.text).length, []);
  const pieces = cuts.slice(0, -1).map((a, i): [number, number] => [a, cuts[i + 1]]);
  const at = pieces.findIndex(([a]) => a >= r.start);
  const on = at < 0 ? undefined : lettersOf(t.text, pieces, at, (a, b) => !!governing(runs, a, b)?.baseline);
  const size = on && governing(runs, ...on)?.size;
  return typeof size === "number" ? { size, own: true } : { size: t.size, own: false };
}

/** The block given a size with none of its text picked: its superscripts
 * and subscripts go with the letters they are among, which are the block's
 * unless they have a size of their own. */
export function sizeBlock(t: TextSpec, size: number): TextSpec {
  const runs = (t.runs ?? []).map((r) => {
    if (!r.baseline || typeof r.size !== "number") return r;
    const letters = lettersBy(t, r);
    if (letters.own || !(letters.size > 0)) return r;
    return { ...r, size: Math.round(((r.size * size) / letters.size) * 100) / 100 };
  });
  return { ...t, size, runs };
}

/** A text block with `change` made to the bytes picked in it, or to the
 * block where none are.
 *
 * The whole of it picked is the block: written as a run over every letter,
 * the change outranked the block for good, and what the block was given
 * after showed nothing. What runs said of it goes, so the block's word is
 * the one that shows — sizes of their own scaled with it, so a superscript
 * stays a superscript. */
export function styleBlock(t: TextSpec, range: [number, number] | null, change: Styling): TextSpec {
  const whole = range !== null && range[0] <= 0 && range[1] >= new TextEncoder().encode(t.text).length;
  if (range && !whole) {
    return {
      ...t,
      runs: styleRange(t.text, t.runs ?? [], range[0], range[1], change, blockLook(t)),
    };
  }
  const block: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(change)) block[k] = v ?? (k === "font" ? "" : false);
  if (!range) return { ...t, ...block };
  const keys = Object.keys(change) as (keyof Styling)[];
  const runs = (t.runs ?? [])
    .map((r) => {
      const out: StyleRun = { ...r };
      for (const k of keys) {
        if (k === "size" && typeof r.size === "number" && typeof change.size === "number" && t.size > 0) {
          out.size = r.baseline ? Math.round(((r.size * change.size) / (lettersBy(t, r).size || t.size)) * 100) / 100 : null;
        } else {
          (out as unknown as Record<string, unknown>)[k] = null;
        }
      }
      return out;
    })
    .filter((r) => KEYS.some((k) => r[k] !== null && r[k] !== undefined));
  return { ...t, ...block, runs };
}

/** A block, or the bytes `range` of it, set in another face at the size it
 * is seen at. A size is kept as the height a face says its letters take,
 * which is more of the em in one face than in another: a heading given
 * another font came out a tenth smaller. `share` is the em a face is set at
 * for each unit of size. */
export function inFont(t: TextSpec, range: [number, number] | null, font: string, share: (font: string) => number): TextSpec {
  const exact = (v: number) => Math.round(v * 1e4) / 1e4;
  const to = share(font);
  const by = (from: string | null | undefined) => (from == null ? share(t.font ?? "") : share(from)) / to;
  const whole = !range || (range[0] <= 0 && range[1] >= new TextEncoder().encode(t.text).length);
  if (whole) {
    const own = by(null);
    const runs = (t.runs ?? []).map((r) =>
      typeof r.size === "number" ? { ...r, size: exact(r.size * by(r.font)) } : r,
    );
    const next = styleBlock({ ...t, runs }, null, { font });
    return {
      ...next,
      size: exact(t.size * own),
      runs: (next.runs ?? []).map((r) => ({ ...r, font: null })).filter(says),
    };
  }
  let runs = t.runs ?? [];
  for (const piece of rangePieces(t.text, runs, range[0], range[1])) {
    const [was, k] = [piece.run?.size ?? t.size, by(piece.run?.font)];
    runs = styleRange(t.text, runs, piece.start, piece.end, k === 1 ? { font } : { font, size: exact(was * k) }, {
      fill: t.fill,
      bold: !!t.bold,
      italic: !!t.italic,
      underline: !!t.underline,
      strike: !!t.strike,
      font: t.font ?? "",
      size: t.size,
      baseline: 0,
    });
  }
  return { ...t, runs };
}

/** What the whole of `start..end` says for one property, or `undefined`
 * when it is not all of one mind — which is what a toggle needs to know
 * to decide whether pressing it turns the property on or off. */
export function rangeSays<K extends keyof Styling>(
  text: string,
  runs: StyleRun[],
  start: number,
  end: number,
  key: K,
  block: NonNullable<Styling[K]>,
): Styling[K] | undefined {
  const len = new TextEncoder().encode(text).length;
  if (start >= end) return undefined;
  const cuts = marks(runs, len, [start, end]).filter((p) => p >= start && p <= end);
  let answer: Styling[K] | undefined;
  for (let i = 0; i + 1 < cuts.length; i++) {
    const [a, b] = [cuts[i], cuts[i + 1]];
    if (a >= b) continue;
    const run = governing(runs, a, b);
    const here = (run?.[key] ?? block) as Styling[K];
    if (i > 0 && JSON.stringify(here) !== JSON.stringify(answer)) return undefined;
    answer = here;
  }
  return answer;
}

/** The bytes `start..end` cut where the runs change, each piece with the
 * run that styles it (none where the block's own styling holds): for a
 * change that depends on what each piece already is, such as making the
 * picked text a superscript a size smaller than each part's own. */
export function rangePieces(
  text: string,
  runs: StyleRun[],
  start: number,
  end: number,
): { start: number; end: number; run: StyleRun | undefined }[] {
  const len = new TextEncoder().encode(text).length;
  if (start >= end) return [];
  const cuts = marks(runs, len, [start, end]).filter((p) => p >= start && p <= end);
  const out: { start: number; end: number; run: StyleRun | undefined }[] = [];
  for (let i = 0; i + 1 < cuts.length; i++) {
    const [a, b] = [cuts[i], cuts[i + 1]];
    if (a < b) out.push({ start: a, end: b, run: governing(runs, a, b) });
  }
  return out;
}

/** What each paragraph of a block is, in order — an item of a list, and how
 * marked, or none: what the first run in it that says so says, and else what
 * the block does, as the engine reads it (`TextSpec::paragraph_lists`). An
 * empty one, with no letter for a run to be on, is what the one before it is,
 * so an item goes on past Enter; and after two, the list is over. */
export function paragraphLists(text: string, runs: StyleRun[], block: TextList): TextList[] {
  return paragraphsSay(text, runs, "list", block);
}

/** The same of either thing said of a paragraph and not of its letters: what
 * list it is in, or how it is set across the block. */
type OfParagraph = { list: TextList; align: TextAlign };
function paragraphsSay<K extends keyof OfParagraph>(
  text: string,
  runs: StyleRun[],
  key: K,
  block: OfParagraph[K],
): OfParagraph[K][] {
  const enc = new TextEncoder();
  const says = runs.filter((r) => r[key] != null).sort((a, b) => a.start - b.start);
  const out: OfParagraph[K][] = [];
  let at = 0;
  let wasEmpty = true;
  for (const paragraph of text.split("\n")) {
    const [from, to] = [at, at + enc.encode(paragraph).length];
    at = to + 1;
    const empty = to === from;
    out.push(
      empty && !wasEmpty
        ? out[out.length - 1]!
        : ((says.find((r) => r.start < to && r.end > from)?.[key] as OfParagraph[K] | undefined) ?? block),
    );
    wasEmpty = empty;
  }
  return out;
}

/** The runs with each paragraph said to be what `lists` says it is. */
function withSaid<K extends keyof OfParagraph>(
  text: string,
  runs: StyleRun[],
  key: K,
  each: OfParagraph[K][],
  block: OfParagraph[K],
): StyleRun[] {
  const enc = new TextEncoder();
  let out = runs.map((r): StyleRun => ({ ...r, [key]: null })).filter(says);
  let at = 0;
  text.split("\n").forEach((paragraph, i) => {
    const to = at + enc.encode(paragraph).length;
    const said = each[i] ?? block;
    if (to > at && said !== block) out = saidOver(out, at, to, { [key]: said });
    at = to + 1;
  });
  return out;
}

/** The runs with `start..end` said to be `what`, their own words kept. */
function saidOver(runs: StyleRun[], start: number, end: number, what: Styling): StyleRun[] {
  const cuts = [...new Set([start, end, ...runs.flatMap((r) => [r.start, r.end])])]
    .filter((p) => p >= start && p <= end)
    .sort((a, b) => a - b);
  const inside = cuts.slice(0, -1).map((a, i): StyleRun => {
    const b = cuts[i + 1]!;
    return { ...governing(runs, a, b), start: a, end: b, ...what };
  });
  const outside = runs.flatMap((r): StyleRun[] => [
    ...(r.start < start ? [{ ...r, end: Math.min(r.end, start) }] : []),
    ...(r.end > end ? [{ ...r, start: Math.max(r.start, end) }] : []),
  ]);
  return [...outside, ...inside].sort((a, b) => a.start - b.start);
}

/** A block with the paragraphs `range` is in made items of a list, or none:
 * the whole block where nothing in it is picked. */
export function listOver(t: TextSpec, range: [number, number] | null, list: TextList): TextSpec {
  return paragraphsOver(t, range, "list", list);
}

/** And set across the block one way or another. */
export function alignOver(t: TextSpec, range: [number, number] | null, align: TextAlign): TextSpec {
  return paragraphsOver(t, range, "align", align);
}

const blockSays = { list: "None", align: "Left" } as const;

function paragraphsOver<K extends keyof OfParagraph>(
  t: TextSpec,
  range: [number, number] | null,
  key: K,
  what: OfParagraph[K],
): TextSpec {
  const runs = t.runs ?? [];
  const block = (t[key] ?? blockSays[key]) as OfParagraph[K];
  const all = new TextEncoder().encode(t.text).length;
  if (!range || (range[0] <= 0 && range[1] >= all)) {
    return { ...t, [key]: what, runs: runs.map((r): StyleRun => ({ ...r, [key]: null })).filter(says) };
  }
  const enc = new TextEncoder();
  let at = 0;
  const each = paragraphsSay(t.text, runs, key, block).map((was, i) => {
    const from = at;
    const to = from + enc.encode(t.text.split("\n")[i]!).length;
    at = to + 1;
    return range[0] <= to && range[1] > from ? what : was;
  });
  return { ...t, runs: withSaid(t.text, runs, key, each, block) };
}

/** What the paragraphs `range` is in are, or undefined where they differ. */
export function listSays(t: TextSpec, range: [number, number] | null): TextList | undefined {
  return pickedSays(t, range, "list");
}

/** And how they are set, or undefined where they differ. */
export function alignSays(t: TextSpec, range: [number, number] | null): TextAlign | undefined {
  return pickedSays(t, range, "align");
}

function pickedSays<K extends keyof OfParagraph>(
  t: TextSpec,
  range: [number, number] | null,
  key: K,
): OfParagraph[K] | undefined {
  const enc = new TextEncoder();
  let at = 0;
  const block = (t[key] ?? blockSays[key]) as OfParagraph[K];
  const each = paragraphsSay(t.text, t.runs ?? [], key, block).filter((_, i) => {
    const from = at;
    const to = from + enc.encode(t.text.split("\n")[i]!).length;
    at = to + 1;
    return to > from && (!range || (range[0] <= to && range[1] > from));
  });
  if (each.length === 0) return block;
  return each.every((l) => l === each[0]) ? each[0] : undefined;
}

/** The runs after an edit with each paragraph what it was before it: one
 * begun with Enter is what the one it was begun in is. */
export function listsTyped(t: TextSpec, after: string, runs: StyleRun[], edit?: [number, number]): StyleRun[] {
  return saidTyped(t, after, saidTyped(t, after, runs, "list", edit), "align", edit);
}

function saidTyped<K extends keyof OfParagraph>(
  t: TextSpec,
  after: string,
  runs: StyleRun[],
  key: K,
  edit?: [number, number],
): StyleRun[] {
  const before = t.text;
  if (before === after || !(t.runs ?? []).some((r) => r[key] != null)) return runs;
  let [from, to] = edit ?? [-1, -1];
  if (from < 0) {
    from = 0;
    while (from < before.length && from < after.length && before[from] === after[from]) from++;
    let tail = 0;
    while (tail < Math.min(before.length, after.length) - from && before[before.length - 1 - tail] === after[after.length - 1 - tail]) tail++;
    to = before.length - tail;
  }
  const count = (s: string) => s.split("\n").length - 1;
  const block = (t[key] ?? blockSays[key]) as OfParagraph[K];
  const lists = paragraphsSay(before, t.runs ?? [], key, block);
  const [first, last] = [count(before.slice(0, from)), count(before.slice(0, to))];
  const begun = Math.max(0, count(after) - (count(before) - (last - first)));
  // (One with nothing left of it joined to the next is the next: Enter before
  // an item's first word, and Backspace, took its bullet; and a line taken out
  // whole gave its own to the line after it.)
  if (last > first && begun === 0 && (from === 0 || before[from - 1] === "\n")) lists[first] = lists[last] ?? block;
  const now = [...lists.slice(0, first + 1), ...Array<OfParagraph[K]>(begun).fill(lists[first] ?? block), ...lists.slice(last + 1)];
  return withSaid(after, runs, key, now, block);
}

/** Words with the looks their stretches have (UTF-16 places in them). */
export type StyledWords = {
  text: string;
  spans: { from: number; to: number; styling: Styling }[];
  /** What the block they are out of says of them all: a red heading's words
   * came out of it plain. */
  block?: Styling;
};

/** The words between two places of a block, with what its runs say of them. */
export function wordsOf(t: TextSpec, from: number, to: number): StyledWords {
  const enc = new TextEncoder();
  const text = t.text.slice(from, to);
  const [a, b] = [byteAt(t.text, from), byteAt(t.text, to)];
  // (Bytes into them said again as a script counts.)
  const dec = new TextDecoder();
  const bytes = enc.encode(text);
  const place = (at: number) => dec.decode(bytes.subarray(0, at)).length;
  const spans = rangePieces(t.text, t.runs ?? [], a, b).flatMap(({ start, end, run }) => {
    const styling: Styling = {};
    for (const k of KEYS) if (run && run[k] !== undefined && run[k] !== null) (styling as Record<string, unknown>)[k] = run[k];
    return says(styling) ? [{ from: place(start - a), to: place(end - a), styling }] : [];
  });
  return { text, spans, block: blockLook(t) };
}

/** A block with the words between two places replaced by others in their own
 * looks. `whole` where those looks are all there is to say of them (words
 * out of this editor); else they are laid over what the place itself says
 * (bold and italics off a page). */
export function putWords(t: TextSpec, from: number, to: number, said: StyledWords, whole: boolean): TextSpec {
  const text = t.text.slice(0, from) + said.text + t.text.slice(to);
  const shifted = typedRuns(t.text, text, t.runs ?? [], [from, to], { at: null });
  let next: TextSpec = { ...t, text, runs: listsTyped(t, text, shifted, [from, to]) };
  const at = (i: number) => byteAt(text, from + i);
  const over = (a: number, b: number, change: Styling) => {
    next = {
      ...next,
      runs: styleRange(text, next.runs ?? [], at(a), at(b), change, { ...blockLook(t) }),
    };
  };
  if (whole && said.text) {
    const bare: Styling = {};
    for (const k of KEYS) if (k !== "list" && k !== "align") (bare as Record<string, unknown>)[k] = said.block?.[k] ?? null;
    over(0, said.text.length, bare);
  }
  for (const { from: a, to: b, styling } of said.spans) {
    const { list, align, ...letters } = styling;
    if (Object.keys(letters).length > 0) over(a, b, letters);
    // (What is said of a paragraph goes with a whole one only.)
    if (list && (!whole || said.text.includes("\n"))) next = listOver(next, [at(a), at(b)], list);
    if (align && said.text.includes("\n")) next = alignOver(next, [at(a), at(b)], align);
  }
  return next;
}

/** What a block itself says of its letters, which a run need not repeat. */
function blockLook(t: TextSpec): Styling {
  return {
    fill: t.fill,
    bold: !!t.bold,
    italic: !!t.italic,
    underline: !!t.underline,
    strike: !!t.strike,
    font: t.font ?? "",
    size: t.size,
    baseline: 0,
    letter_spacing: t.letter_spacing ?? 0,
  };
}

/** The runs carried across an edit to the block's text.
 *
 * An edit is read as one replaced stretch — everything between the
 * common prefix and the common suffix — which is what a keystroke, a
 * paste or a deletion actually is. Offsets before it stand, offsets
 * after it move by the change in length, and offsets inside it collapse
 * to where it began. Without this, typing a word in front of a bold one
 * would leave the bold on whatever letters happened to land there. */
export function shiftRuns(
  before: string,
  after: string,
  runs: StyleRun[],
  /** Where in `before` the edit was, `[from, to)` in its characters
   * (UTF-16), when the caller knows: worked out from the two texts it is
   * a guess, and where the text cut or put in shares letters with what
   * is beside it ("the " taken from "Take the theme") the guess put the
   * edit in the wrong place and the styling slid. */
  edit?: [number, number],
): StyleRun[] {
  if (before === after || runs.length === 0) return runs;
  const enc = new TextEncoder();
  if (edit) {
    const [from, to] = edit;
    const kept = before.length - to;
    if (
      from >= 0 &&
      from <= to &&
      to <= before.length &&
      after.length >= from + kept &&
      after.startsWith(before.slice(0, from)) &&
      after.endsWith(before.slice(to))
    ) {
      const head = enc.encode(before.slice(0, from)).length;
      const cutEnd = enc.encode(before.slice(0, to)).length;
      const delta = enc.encode(after).length - enc.encode(before).length;
      const moveStart = (i: number) => (i < head ? i : i >= cutEnd ? i + delta : head);
      const moveEnd = (i: number) => (i <= head ? i : i >= cutEnd ? i + delta : head);
      return runs
        .map((r) => ({ ...r, start: moveStart(r.start), end: moveEnd(r.end) }))
        .filter((r) => r.end > r.start);
    }
  }
  const [b, a] = [enc.encode(before), enc.encode(after)];
  // A byte that is not a UTF-8 continuation byte starts a character.
  const starts = (u: Uint8Array, i: number) => i >= u.length || (u[i] & 0xc0) !== 0x80;
  let head = 0;
  while (head < b.length && head < a.length && b[head] === a[head]) head++;
  while (head > 0 && !(starts(b, head) && starts(a, head))) head--;
  let tail = 0;
  while (
    tail < b.length - head &&
    tail < a.length - head &&
    b[b.length - 1 - tail] === a[a.length - 1 - tail]
  )
    tail++;
  while (tail > 0 && !(starts(b, b.length - tail) && starts(a, a.length - tail))) tail--;

  const cutEnd = b.length - tail;
  const delta = a.length - b.length;
  // The two ends of a run answer differently where the edit lands
  // exactly on one of them, and it is only text *inserted* there that
  // can tell them apart. A start is attached to the character after it,
  // so text typed at a run's start belongs before the run and pushes it
  // along; an end is attached to the character before it, so text typed
  // at a run's end belongs after the run and leaves it where it is.
  //
  // Treating both ends the same is how typing a word in front of a bold
  // one made the new word bold as well — which is the thing this
  // function exists to prevent.
  const moveStart = (i: number) => (i < head ? i : i >= cutEnd ? i + delta : head);
  const moveEnd = (i: number) => (i <= head ? i : i >= cutEnd ? i + delta : head);
  return runs
    .map((r) => ({ ...r, start: moveStart(r.start), end: moveEnd(r.end) }))
    .filter((r) => r.end > r.start);
}

/** The runs after one edit of a text box, as `shiftRuns` moves them —
 * and with a look typed on carried on. Text typed over a picked stretch
 * takes that stretch's look (the run is cut down to what replaced it),
 * and what is typed straight after it is more of the same word: by
 * `shiftRuns` alone, text typed at a run's end is outside the run, so
 * retyping a bold word bolded its first letter only. `carry` is where,
 * in bytes, such a run ends now, kept by the box between edits; any
 * other edit lets it go. */
export function typedRuns(
  before: string,
  after: string,
  runs: StyleRun[],
  edit: [number, number] | undefined,
  carry: { at: number | null },
): StyleRun[] {
  let out = shiftRuns(before, after, runs, edit);
  if (!edit) {
    carry.at = null;
    return out;
  }
  const [from, to] = edit;
  const inserted = after.length - (before.length - (to - from));
  if (inserted <= 0) {
    carry.at = null;
    return out;
  }
  const enc = new TextEncoder();
  const at = enc.encode(before.slice(0, from)).length;
  const end = at + enc.encode(after.slice(from, from + inserted)).length;
  if (from < to) {
    // What replaced a picked stretch: carried on if a run ends with it.
    carry.at = out.some((r) => r.end === end && r.start < end) ? end : null;
  } else if (carry.at === at) {
    out = out.map((r) => (r.end === at && r.start < at ? { ...r, end } : r));
    carry.at = end;
  } else {
    carry.at = null;
  }
  return out;
}

/** What a text box that shows tabs as spaces says now, with the tabs of
 * what it said before put back wherever the edit left them alone. `shown`
 * is the box's own words after an edit made with `selection` picked, the
 * caret then standing at `caret`. */
export function withTabs(before: string, shown: string, selection: [number, number], caret: number): string {
  if (!before.includes("\t")) return shown;
  const flat = before.replace(/\t/g, " ");
  if (flat === shown) return before;
  let [from, to] = editOf(flat, shown, selection, caret) ?? [-1, -1];
  if (from < 0) {
    // Edited some other way (a word put right by the keyboard): all that is
    // the same at either end.
    const most = Math.min(flat.length, shown.length);
    from = 0;
    while (from < most && flat[from] === shown[from]) from++;
    let end = 0;
    while (end < most - from && flat[flat.length - 1 - end] === shown[shown.length - 1 - end]) end++;
    to = flat.length - end;
  }
  return before.slice(0, from) + shown.slice(from, shown.length - (before.length - to)) + before.slice(to);
}

/** Where in `before` one edit of a text box was, from the selection it
 * had before the edit (`[start, end)`) and the caret after it: what was
 * picked replaced, a character taken back before the caret or after it,
 * or text put in, which ends at the caret: at the old one where it was
 * typed, anywhere where it was dropped (a word dragged to a place before
 * the caret read as a backspace, and took the bold of the word it was
 * dropped before). `undefined` where the two texts do not agree
 * with that reading (a paste the browser reshaped, an undo), and the
 * edit is worked out from the texts alone. */
export function editOf(
  before: string,
  after: string,
  selection: [number, number],
  caret: number,
): [number, number] | undefined {
  const [s0, e0] = selection;
  const fits = (from: number, to: number) =>
    from >= 0 &&
    to <= before.length &&
    after.length >= from + (before.length - to) &&
    after.startsWith(before.slice(0, from)) &&
    after.endsWith(before.slice(to));
  if (s0 !== e0) return fits(s0, e0) ? [s0, e0] : undefined;
  const put = caret - (after.length - before.length);
  if (put < caret && fits(put, put)) return [put, put];
  if (caret < s0) return fits(caret, s0) ? [caret, s0] : undefined;
  if (caret === s0 && after.length < before.length) {
    const to = s0 + (before.length - after.length);
    return fits(s0, to) ? [s0, to] : undefined;
  }
  if (caret > s0) return fits(s0, s0) ? [s0, s0] : undefined;
  return undefined;
}
