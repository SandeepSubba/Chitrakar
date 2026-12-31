// Unit tests for `src/runs.ts` — the algebra of styling part of a text
// block.
//
// This is the one piece of the app that is pure arithmetic over bytes
// and can be asked about without a browser, and it is the piece most
// likely to be quietly wrong: the engine holds a run as a byte range,
// a textarea hands out UTF-16 offsets, and every keystroke in a text
// block runs the whole list through `shiftRuns`. Getting that wrong
// does not throw — it moves somebody's bold onto the wrong letters, or
// puts a range boundary in the middle of a character.
//
// TypeScript, so esbuild (already here, under vite) transpiles the file
// to a temporary module and this imports that. No new dependency, and
// nothing between the test and the source.
//
//   node e2e/runs.test.mjs
import { transform } from "esbuild";
import { readFileSync, writeFileSync, unlinkSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const src = readFileSync(join(here, "..", "src", "runs.ts"), "utf8");
// The only import is `import type`, which the transpile drops.
const js = (await transform(src, { loader: "ts", format: "esm" })).code;
const tmp = join(here, "out", "runs.generated.mjs");
writeFileSync(tmp, js);
const { byteAt, inFont, listOver, listSays, listsTyped, paragraphLists, shiftRuns, sizeBlock, styleBlock, styleRange, rangeSays, editOf, rangePieces, typedRuns, withTabs } = await import(
  "file://" + tmp
);
unlinkSync(tmp);

let ran = 0;
const fails = [];
const check = (cond, msg) => {
  ran += 1;
  if (!cond) fails.push(msg);
};

const enc = new TextEncoder();
const dec = new TextDecoder();
const bytes = (s) => enc.encode(s);
/** The text a byte range covers, or null when it does not land on
 * character boundaries — which is the failure worth catching. */
const slice = (s, from, to) => {
  const u = bytes(s);
  if (from < 0 || to > u.length || from > to) return null;
  const whole = (i) => i === u.length || (u[i] & 0xc0) !== 0x80;
  if (!whole(from) || !whole(to)) return null;
  return dec.decode(u.slice(from, to));
};

// ---------------------------------------------------------------- byteAt
check(byteAt("hello", 0) === 0, "byteAt at the start is zero");
check(byteAt("hello", 5) === 5, "ASCII counts one byte a letter");
check(byteAt("héllo", 2) === 3, "an accented letter is two bytes");
check(byteAt("a😀b", 3) === 5, "an emoji is four bytes and two code units");
check(byteAt("😀", 2) === 4, "and the whole of it is four");

// ------------------------------------------------------------- shiftRuns
{
  const run = (start, end) => ({ start, end, bold: true });
  // Typing in front of a run moves it along.
  let out = shiftRuns("world", "hello world", [run(0, 5)]);
  check(
    out.length === 1 && out[0].start === 6 && out[0].end === 11,
    `text in front carries the run along (${JSON.stringify(out)})`,
  );
  // Typing behind it leaves it alone.
  out = shiftRuns("world", "world!", [run(0, 5)]);
  check(
    out.length === 1 && out[0].start === 0 && out[0].end === 5,
    `text behind leaves it where it was (${JSON.stringify(out)})`,
  );
  // Deleting the whole of a run drops it rather than leaving an empty
  // range behind.
  out = shiftRuns("a bold word", "a  word", [run(2, 6)]);
  check(out.length === 0, `a run whose text went is dropped (${JSON.stringify(out)})`);
  // An edit inside a run shortens it rather than moving it.
  out = shiftRuns("abcdef", "abf", [run(0, 6)]);
  check(
    out.length === 1 && out[0].start === 0 && out[0].end === 3,
    `an edit inside shortens it (${JSON.stringify(out)})`,
  );
  // Nothing typed, nothing moved.
  const same = [run(1, 3)];
  check(shiftRuns("abc", "abc", same) === same, "no edit hands the runs straight back");
}

// A run's own text survives an edit that does not touch it.
//
// Written as a property over random strings and random edits rather
// than as a handful of cases: the arithmetic is about bytes, the text
// is about characters, and the two only part company on input somebody
// has to have thought to write down. Emoji and accents are in the
// alphabet on purpose.
{
  let seed = 0x2f6e2b1;
  const rnd = () => {
    seed = (seed * 1103515245 + 12345) & 0x7fffffff;
    return seed / 0x7fffffff;
  };
  const pick = (a) => a[Math.floor(rnd() * a.length)];
  const ALPHABET = [..."abcde ", "é", "ü", "😀", "→", "字"];
  const words = (n) =>
    Array.from({ length: n }, () => pick(ALPHABET)).join("");

  for (let round = 0; round < 4000; round += 1) {
    const before = words(1 + Math.floor(rnd() * 14));
    const u = bytes(before);
    // A run on a character boundary, as the app only ever makes.
    const cuts = [];
    for (let i = 0; i <= u.length; i += 1) {
      if (i === u.length || (u[i] & 0xc0) !== 0x80) cuts.push(i);
    }
    const [i, j] = [
      Math.floor(rnd() * cuts.length),
      Math.floor(rnd() * cuts.length),
    ].sort((x, y) => x - y);
    if (cuts[i] === cuts[j]) continue;
    const r = { start: cuts[i], end: cuts[j], bold: true };
    const covered = slice(before, r.start, r.end);

    // An edit: replace a stretch of characters with other ones, which
    // is what a keystroke, a paste and a deletion all are.
    const [p, q] = [
      Math.floor(rnd() * cuts.length),
      Math.floor(rnd() * cuts.length),
    ].sort((x, y) => x - y);
    const text = [...before];
    const at = (byteCut) => {
      // Characters up to a byte cut.
      let n = 0;
      let b = 0;
      for (const ch of text) {
        if (b >= byteCut) break;
        b += bytes(ch).length;
        n += 1;
      }
      return n;
    };
    const inserted = words(Math.floor(rnd() * 4));
    const after =
      text.slice(0, at(cuts[p])).join("") +
      inserted +
      text.slice(at(cuts[q])).join("");

    const [out] = shiftRuns(before, after, [r]);
    if (out === undefined) continue;
    const got = slice(after, out.start, out.end);
    check(
      got !== null,
      `a run must land on character boundaries: ${JSON.stringify({
        before,
        after,
        r,
        out,
      })}`,
    );
    // Where the edit is wholly after the run, or wholly before it, the
    // run still covers exactly the text it covered.
    //
    // "The edit" means the one the function can see, not the one this
    // test meant. Typing an "e" in front of an existing "e" is the same
    // pair of strings as typing it behind, and nothing can tell them
    // apart — so the property is stated against the longest common
    // prefix and suffix, which is how the function reads the edit.
    const [ub, ua] = [bytes(before), bytes(after)];
    let editFrom = 0;
    while (
      editFrom < ub.length &&
      editFrom < ua.length &&
      ub[editFrom] === ua[editFrom]
    )
      editFrom += 1;
    let back = 0;
    while (
      back < ub.length - editFrom &&
      back < ua.length - editFrom &&
      ub[ub.length - 1 - back] === ua[ua.length - 1 - back]
    )
      back += 1;
    const editTo = ub.length - back;
    const clear = editFrom >= r.end || editTo <= r.start;
    if (clear && got !== null) {
      check(
        got === covered,
        `an edit outside a run leaves its text alone: ${JSON.stringify({
          before,
          after,
          r,
          out,
          covered,
          got,
        })}`,
      );
    }
    check(out.end > out.start, "a run that survives is not empty");
  }
}

// --------------------------------------------------------- styleRange
{
  // Styling a stretch of an unstyled block puts one run there.
  const out = styleRange("hello world", [], 6, 11, { bold: true });
  check(
    out.length === 1 && out[0].start === 6 && out[0].end === 11 && out[0].bold === true,
    `styling a stretch makes one run (${JSON.stringify(out)})`,
  );
  // A run saying what the block already says is not a run: left behind
  // it would swallow the next Bold pressed on the block itself.
  const same = styleRange("hello", [], 0, 5, { bold: true }, { bold: true });
  check(
    same.length === 0,
    `a run that agrees with the block is dropped (${JSON.stringify(same)})`,
  );
  // Two touching runs that say the same thing become one.
  const joined = styleRange("hello", [], 0, 3, { bold: true });
  const both = styleRange("hello", joined, 3, 5, { bold: true });
  check(
    both.length === 1 && both[0].start === 0 && both[0].end === 5,
    `touching runs that agree are one run (${JSON.stringify(both)})`,
  );
}

// A raise off the line is a run like any other: kept where it is
// asked for, read back by rangeSays, and taken off again — with the
// smaller size it came with — leaving nothing, since a block sits on
// its line.
{
  const block = { size: 30, baseline: 0 };
  const up = styleRange("x2", [], 1, 2, { baseline: 0.33, size: 18 }, block);
  check(
    up.length === 1 && up[0].baseline === 0.33 && up[0].size === 18,
    `a raised stretch is one run (${JSON.stringify(up)})`,
  );
  check(rangeSays("x2", up, 1, 2, "baseline", 0) === 0.33, "and reads as raised");
  check(rangeSays("x2", up, 0, 1, "baseline", 0) === 0, "and the rest as on the line");
  const down = styleRange("x2", up, 1, 2, { baseline: null, size: null }, block);
  check(down.length === 0, `taken off, nothing is left (${JSON.stringify(down)})`);
  // Sized with its letters, it is as much of them as it was; alone, it is
  // given what it is given.
  const grown = styleRange("a x2 b", styleRange("a x2 b", [], 3, 4, { baseline: 0.33, size: 18 }, block), 2, 4, { size: 60 }, block);
  check(
    grown.length === 2 && grown[0].size === 60 && grown[1].size === 36 && grown[1].baseline === 0.33,
    `a raised figure grows with its letters (${JSON.stringify(grown)})`,
  );
  check(styleRange("x2", up, 1, 2, { size: 60 }, block)[0].size === 60, "and alone takes its own size");
  // The whole of it sized, picked or not: by the letters it is among, which
  // may have a size of their own.
  const t = { text: "a x2 b", size: 30, runs: grown };
  const all = styleBlock(t, [0, 6], { size: 40 });
  check(
    all.size === 40 && all.runs.length === 1 && all.runs[0].size === 24,
    `the block sized takes it by its letters (${JSON.stringify(all.runs)})`,
  );
  const kept = sizeBlock(t, 50).runs;
  check(
    kept[0].size === 60 && kept[1].size === 36,
    `letters of a size of their own keep theirs, and it with them (${JSON.stringify(kept)})`,
  );
  const went = sizeBlock({ text: "x2", size: 30, runs: up }, 60).runs;
  check(went[0].size === 36, `the block's own letters take it along (${JSON.stringify(went)})`);
  // One that starts a line, or stands before its letters, is theirs and not
  // of the line or the word before.
  const note = [{ start: 0, end: 6, size: 120 }, { start: 6, end: 7, size: 28.8, baseline: 0.33 }];
  const noted = sizeBlock({ text: "Title\n1 Note", size: 48, runs: note }, 100).runs;
  check(noted[1].size === 60, `a figure that starts a line goes with it (${JSON.stringify(noted)})`);
  const price = [{ start: 5, end: 6, size: 60, baseline: 0.33 }, { start: 6, end: 8, size: 100 }];
  const priced = sizeBlock({ text: "Only $19", size: 48, runs: price }, 100).runs;
  check(priced[0].size === 60, `and one before its letters with those (${JSON.stringify(priced)})`);
  const whole = styleBlock({ text: "Only $19", size: 48, runs: price }, [0, 8], { size: 100 }).runs;
  check(whole[0].size === 60, `with all of it picked too (${JSON.stringify(whole)})`);
  const flat = styleRange("x2", [], 1, 2, { baseline: 0 }, block);
  check(flat.length === 0, "a shift of nothing is no run");
}

// ---------------------------------------------------------- rangeSays
{
  const runs = styleRange("hello world", [], 0, 5, { bold: true });
  check(rangeSays("hello world", runs, 0, 5, "bold", false) === true, "all of it bold");
  check(
    rangeSays("hello world", runs, 6, 11, "bold", false) === false,
    "and none of the rest",
  );
  check(
    rangeSays("hello world", runs, 0, 11, "bold", false) === undefined,
    "a range of two minds says nothing",
  );
}

// An edit said exactly: where the text cut shares letters with what is
// beside it, the texts alone put the edit in the wrong place.
{
  const before = "Take the theme";
  const bold = [{ start: 9, end: 14, bold: true }];
  const sel = [5, 9]; // "the " picked
  const after = "Take theme";
  const edit = editOf(before, after, sel, 5);
  check(JSON.stringify(edit) === "[5,9]", `the cut is where it was picked (${JSON.stringify(edit)})`);
  const runs = shiftRuns(before, after, bold, edit);
  check(
    runs.length === 1 && after.slice(runs[0].start, runs[0].end) === "theme",
    `"theme" stays bold (${JSON.stringify(runs)})`,
  );
  // Backspace, delete and typing, with the caret where it was.
  check(JSON.stringify(editOf("abc", "ac", [2, 2], 1)) === "[1,2]", "backspace takes the one before");
  check(JSON.stringify(editOf("abc", "ac", [1, 1], 1)) === "[1,2]", "delete takes the one after");
  check(JSON.stringify(editOf("ac", "abc", [1, 1], 2)) === "[1,1]", "typing goes in at the caret");
  // A word dropped before the caret, and after it, with the dropped word
  // picked: put in where it lies, and not a backspace.
  check(JSON.stringify(editOf("See best of theme", "See best of the theme", [16, 16], 16)) === "[12,12]", "a drop goes in where it lies");
  check(JSON.stringify(editOf("aaa aaa aaa", "aaa aaa aaa aaa", [8, 8], 4)) === "[0,0]", "among words like it too");
  check(editOf("abc", "xyz", [1, 1], 2) === undefined, "and a change that is none of those is not read as one");
}

// The pieces of a range, each with the run that styles it.
{
  const runs = [{ start: 3, end: 6, size: 60 }];
  const pieces = rangePieces("abcdefgh", runs, 0, 8);
  check(
    JSON.stringify(pieces.map((p) => [p.start, p.end, p.run?.size ?? null])) === "[[0,3,null],[3,6,60],[6,8,null]]",
    `pieces cut where the runs change: ${JSON.stringify(pieces)}`,
  );
  check(rangePieces("abc", runs, 2, 2).length === 0, "an empty range has none");
}

// Typing over a picked bold word keeps the whole new word bold, letter
// by letter, as it is typed; once the caret moves off, typing at a
// run's end is outside it again.
{
  const carry = { at: null };
  let text = "Hello world";
  let runs = [{ start: 6, end: 11, bold: true }];
  let sel = [6, 11];
  for (const letter of "earth") {
    const caret = sel[0] + 1;
    const next = text.slice(0, sel[0]) + letter + text.slice(sel[1]);
    runs = typedRuns(text, next, runs, editOf(text, next, sel, caret), carry);
    text = next;
    sel = [caret, caret];
  }
  check(
    text === "Hello earth" && runs.length === 1 && text.slice(runs[0].start, runs[0].end) === "earth",
    `"earth" typed over "world" is bold throughout (${JSON.stringify(runs)})`,
  );
  // With nothing carried, typing at a run's end is outside it.
  const after = typedRuns("Hello earth", "Hello earth.", runs, [11, 11], { at: null });
  check(
    after[0].end === 11,
    `typing at a run's end with nothing carried stays outside (${JSON.stringify(after)})`,
  );
}

// The whole of a block picked is the block: a colour given to it is the
// block's own, and the next one given to the block shows.
{
  const red = { Srgb: { r: 1, g: 0, b: 0, a: 1 } };
  const blue = { Srgb: { r: 0, g: 0, b: 1, a: 1 } };
  const t = { text: "héllo wörld", fill: blue, size: 20, runs: [{ start: 0, end: 3, fill: blue, bold: true }] };
  const whole = styleBlock(t, [0, 13], { fill: red });
  check(whole.fill === red, "the block takes the colour");
  check(whole.runs.length === 1 && whole.runs[0].bold && !whole.runs[0].fill, "and its runs keep only what else they say");
  const part = styleBlock(t, [7, 13], { fill: red });
  check(part.fill === blue && part.runs.length === 2, "a part of it is a run");
  check(styleBlock(t, null, { fill: red }).runs === t.runs, "and with nothing picked the runs are left alone");
}

// A box shows a tab as the space it is on the page; an edit made there
// leaves every tab it did not touch a tab.
{
  const was = "a\tb c\t\td";
  const flat = was.replace(/\t/g, " ");
  const said = (from, to, put) =>
    withTabs(was, flat.slice(0, from) + put + flat.slice(to), [from, to], from + put.length);
  check(said(3, 3, "x") === "a\tbx c\t\td", "a letter typed");
  check(said(1, 2, "") === "ab c\t\td", "a tab picked and deleted");
  check(said(3, 4, "\t") === "a\tb\tc\t\td", "a tab pasted over a space");
  check(said(6, 7, " ") === was, "a space typed over a tab, which looks the same, leaves it");
  check(withTabs(was, "a b c  ", [8, 8], 7) === "a\tb c\t\t", "a backspace at the end");
  check(withTabs(was, "a b C  d", [0, 0], 0) === "a\tb C\t\td", "a word put right from elsewhere");
  let x = 7;
  const next = (n) => (x = (x * 48271) % 2147483647) % n;
  for (let i = 0; i < 400; i++) {
    const text = Array.from({ length: 12 }, () => "ab \t"[next(4)]).join("");
    const from = next(13);
    const to = from + next(13 - from);
    const put = ["", "z", " ", "\t", "q r"][next(5)];
    const want = text.slice(0, from) + put + text.slice(to);
    const shown = text.replace(/\t/g, " ");
    const got = withTabs(text, shown.slice(0, from) + put + shown.slice(to), [from, to], from + put.length);
    // (A space over a tab is no change a box can show.)
    if (shown.slice(from, to) !== put) check(got === want, `${JSON.stringify([text, from, to, put])}: ${JSON.stringify(got)}`);
  }
}

// Some of a block's paragraphs a list and the rest not; and it goes on being
// so as they are typed in, joined and parted.
{
  const text = "Buy\nmilk\nbread\nThen rest";
  const at = (word) => [byteAt(text, text.indexOf(word)), byteAt(text, text.indexOf(word) + word.length)];
  const t = { text, list: "None", runs: [{ start: at("ilk")[0], end: at("ilk")[1], bold: true }] };
  const lists = (b) => paragraphLists(b.text, b.runs, b.list).map((l) => l[0]).join("");
  const some = listOver(t, [at("ilk")[0], at("bre")[1]], "Bullet");
  check(lists(some) === "NBBN", `the two picked in are items (${lists(some)})`);
  check(some.runs.some((r) => r.bold && r.start === at("ilk")[0] && r.end === at("ilk")[1]), "and what is bold in them is");
  check(listSays(some, at("milk")) === "Bullet" && listSays(some, null) === undefined, "said of the one, and not of them all");
  check(lists(listOver(some, null, "Numbered")) === "1".repeat(0) + "NNNN", "nothing picked, it is all of them");
  check(listOver(some, null, "Numbered").runs.length === 1, "with no run left saying otherwise");
  const typed = (b, from, to, put) => {
    const after = b.text.slice(0, from) + put + b.text.slice(to);
    return { ...b, text: after, runs: listsTyped(b, after, shiftRuns(b.text, after, b.runs, [from, to]), [from, to]) };
  };
  const end = text.indexOf("bread") + 5;
  let more = typed(some, end, end, "\n");
  check(lists(more) === "NBBBN", `Enter after an item begins another (${lists(more)})`);
  more = typed(more, end + 1, end + 1, "e");
  check(lists(more) === "NBBBN", `which is one as it is typed (${lists(more)})`);
  let over = typed(typed(some, end, end, "\n"), end + 1, end + 1, "\n");
  over = typed(over, end + 2, end + 2, "x");
  check(lists(over)[4] === "N", `and after two, the list is over (${lists(over)})`);
  const start = typed(some, text.indexOf("milk"), text.indexOf("milk"), "oat ");
  check(lists(start) === "NBBN", "a word put before an item's first is the item's");
  const joined = typed(some, 3, 4, " ");
  check(lists(joined) === "NBN", `an item joined to what is over it is that (${lists(joined)})`);
  const before = text.indexOf("milk");
  const back = typed(typed(some, before, before, "\n"), before, before + 1, "");
  check(lists(back) === "NBBN", `Enter before an item and taken back is as it was (${lists(back)})`);
  const out = (word) => typed(some, text.indexOf(word), text.indexOf(word) + word.length + 1, "");
  check(lists(out("bread")) === "NBN", `an item taken out whole leaves the next as it was (${lists(out("bread"))})`);
  check(lists(out("Buy")) === "BBN", `and so does the heading over them (${lists(out("Buy"))})`);
  let x = 11;
  const next = (n) => (x = (x * 48271) % 2147483647) % n;
  for (let i = 0; i < 600; i++) {
    const words = Array.from({ length: 14 }, () => "ab é\n😀"[next(5)] ?? "a").join("").replace(/[\ud800-\udfff]/g, "z");
    const len = byteAt(words, words.length);
    const a = byteAt(words, next(words.length));
    const b = listOver({ text: words, list: ["None", "Bullet"][next(2)], runs: [] }, [a, Math.min(len, a + 1 + next(6))], "Numbered");
    const from = next(words.length + 1);
    const to = Math.min(words.length, from + next(4));
    const got = typed(b, from, to, ["", "q", "\n", "x\ny"][next(4)]);
    const size = byteAt(got.text, got.text.length);
    check(
      got.runs.every((r, k) => r.start < r.end && r.end <= size && (k === 0 || got.runs[k - 1].end <= r.start)),
      `runs in order, apart and inside the text: ${JSON.stringify([words, from, to, got.runs])}`,
    );
  }
}

// Another face, at the size it is seen at.
{
  const share = (f) => ({ Wide: 0.8, Tall: 1 })[f] ?? 0.9;
  const t = {
    text: "one two",
    font: "Wide",
    size: 100,
    runs: [{ start: 4, end: 7, size: 50, bold: true }],
  };
  const all = inFont(t, null, "Tall", share);
  check(all.font === "Tall" && all.size === 80 && all.runs[0].size === 40 && all.runs[0].bold, `each size as it is seen (${JSON.stringify(all)})`);
  const part = inFont(t, [0, 3], "Tall", share);
  check(part.font === "Wide" && part.size === 100 && part.runs[0].font === "Tall" && part.runs[0].size === 80, "a word of it alone");
  const same = inFont({ ...t, runs: [] }, [0, 3], "Wide", share);
  check(same.runs.length === 0, "the face it is in already is nothing said");
}

for (const f of fails) console.error("FAIL: " + f);
console.log(`${ran - fails.length} of ${ran} checks passed`);
if (fails.length > 0) process.exit(1);
console.log("ALL RUNS TESTS PASSED");
