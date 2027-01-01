/** Finding words across the document's text layers and putting others
 * in their place: Edit › Find and replace.
 *
 * Pure string work over one block at a time, so it is tested without a
 * browser (`e2e/findReplace.test.mjs`). What makes it more than a string
 * replace is that a block's styling is kept as byte ranges over its text
 * (`StyleRun`), and every replacement moves the ranges after it, as
 * `shiftRuns` moves them for a keystroke in the block — so a bold word
 * replaced is still bold, and the bold word after it is still that word.
 * All of them in one walk: gone through one replacement at a time, a long
 * text in many styles held the page for ten seconds. */

import type { StyleRun } from "./engine";

export interface FindOptions {
  /** `Cat` is not `cat`. */
  matchCase: boolean;
  /** `cat` is not the start of `category`: a match is not next to a
   * letter, a mark, a digit or an underscore on either side. */
  wholeWord: boolean;
}

/** What is looked for, as a pattern that finds it: the words literally,
 * every character that means something to a pattern escaped. Nothing
 * for nothing to find. */
function pattern(find: string, opts: FindOptions): RegExp | null {
  if (find.length === 0) return null;
  const literal = `${find.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}(?![\\u0300-\\u036f])`;
  // A mark (a vowel sign, a nikkud point, an accent typed on its own)
  // is part of the word it sits in.
  const word = "[\\p{L}\\p{M}\\p{N}_]";
  const body = opts.wholeWord ? `(?<!${word})${literal}(?!${word})` : literal;
  return new RegExp(body, opts.matchCase ? "gu" : "giu");
}

/** One character as it is looked for: an accent apart from its letter, so
 * that "é" is found however it was typed (a Mac writes it in two), and where
 * case does not count, İ and ı as the i they are. Korean is left whole, or a
 * syllable would be found in another it begins. */
function alike(c: string, matchCase: boolean): string {
  if (c >= "\uac00" && c <= "\ud7a3") return c;
  if (!matchCase && (c === "\u0130" || c === "\u0131")) return "i";
  return c.normalize("NFD");
}

/** A text's letters, each with the accents typed after it: their order is
 * settled over the lot ("ệ" typed as ê and a dot, or as one). */
const letters = (text: string): string[] => text.match(/[^][\u0300-\u036f]*/gu) ?? [];

/** A name as one typed to find it may be written. */
export function plainly(text: string): string {
  return letters(text).map((c) => alike(c, false)).join("").toLowerCase().replace(/i\u0307/g, "i");
}

/** Where `find` is in `text`, left to right and never overlapping, as
 * [start, end) in the string's own (UTF-16) offsets. */
export function matchesIn(text: string, find: string, opts: FindOptions): [number, number][] {
  const plain = (s: string) => /^[\u0000-\u007f]*$/.test(s);
  const same = plain(text) && plain(find);
  const re = pattern(same ? find : letters(find).map((c) => alike(c, opts.matchCase)).join(""), opts);
  if (!re) return [];
  const out: [number, number][] = [];
  if (same) {
    for (const m of text.matchAll(re)) out.push([m.index ?? 0, (m.index ?? 0) + m[0].length]);
    return out;
  }
  // Looked for in the text taken apart, and said where that is in the text:
  // where each character begins in both, and both ends.
  const places = new Map<number, number>();
  const parts: string[] = [];
  let [at, here] = [0, 0];
  for (const c of letters(text)) {
    places.set(at, here);
    const part = alike(c, opts.matchCase);
    parts.push(part);
    at += part.length;
    here += c.length;
  }
  places.set(at, here);
  for (const m of parts.join("").matchAll(re)) {
    const from = places.get(m.index ?? 0);
    const to = places.get((m.index ?? 0) + m[0].length);
    if (from !== undefined && to !== undefined && to > from) out.push([from, to]);
  }
  return out;
}

/** Every match of `find` in a block replaced by `replace`, the block's
 * runs carried across each replacement in turn. `count` is how many
 * were replaced; with none, the block comes back as it was. */
export function replaceIn(
  text: string,
  runs: StyleRun[],
  find: string,
  replace: string,
  opts: FindOptions,
): { text: string; runs: StyleRun[]; count: number } {
  const found = matchesIn(text, find, opts);
  if (found.length === 0) return { text, runs, count: 0 };
  const enc = new TextEncoder();
  const bytes = (s: string) => enc.encode(s).length;
  const put = bytes(replace);
  const parts: string[] = [];
  /** Where each edit was, in the block's bytes, and how far what follows it
   * is moved by it and all before. (What is replaced by itself is no edit.) */
  const edits: { from: number; to: number; moved: number }[] = [];
  let [at, here, moved] = [0, 0, 0];
  for (const [start, end] of found) {
    const was = text.slice(start, end);
    const between = text.slice(at, start);
    parts.push(between, replace);
    const from = here + bytes(between);
    const to = from + bytes(was);
    if (was !== replace) {
      moved += put - (to - from);
      edits.push({ from, to, moved });
    }
    [at, here] = [end, to];
  }
  parts.push(text.slice(at));
  // A run's end where it now is: past the edits before it, and brought back
  // to where an edit it was inside of began.
  const move = (i: number, inside: (e: { from: number; to: number }) => boolean) => {
    let [lo, hi] = [0, edits.length];
    while (lo < hi) {
      const mid = (lo + hi) >> 1;
      if (edits[mid].to <= i) lo = mid + 1;
      else hi = mid;
    }
    const before = lo > 0 ? edits[lo - 1].moved : 0;
    const e = edits[lo];
    return e && inside(e) ? e.from + before : i + before;
  };
  const carried =
    edits.length === 0
      ? runs
      : runs
          .map((r) => ({
            ...r,
            start: move(r.start, (e) => r.start >= e.from),
            end: move(r.end, (e) => r.end > e.from),
          }))
          .filter((r) => r.end > r.start);
  return { text: parts.join(""), runs: carried, count: found.length };
}
