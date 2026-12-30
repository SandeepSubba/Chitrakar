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
  const literal = find.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  // A mark (a vowel sign, a nikkud point, an accent typed on its own)
  // is part of the word it sits in.
  const word = "[\\p{L}\\p{M}\\p{N}_]";
  const body = opts.wholeWord ? `(?<!${word})${literal}(?!${word})` : literal;
  return new RegExp(body, opts.matchCase ? "gu" : "giu");
}

/** Where `find` is in `text`, left to right and never overlapping, as
 * [start, end) in the string's own (UTF-16) offsets. */
export function matchesIn(text: string, find: string, opts: FindOptions): [number, number][] {
  const re = pattern(find, opts);
  if (!re) return [];
  const out: [number, number][] = [];
  for (const m of text.matchAll(re)) {
    const at = m.index ?? 0;
    out.push([at, at + m[0].length]);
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
