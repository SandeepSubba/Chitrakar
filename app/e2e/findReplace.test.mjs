// Unit tests for `src/findReplace.ts` — Edit › Find and replace, one
// text block at a time. Transpiled the way the runs test is; the module
// imports `runs.ts`, so both go through esbuild into one bundle.
//
//   node e2e/findReplace.test.mjs
import { build } from "esbuild";
import { unlinkSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const tmp = join(here, "out", "findReplace.generated.mjs");
await build({
  entryPoints: [join(here, "..", "src", "findReplace.ts")],
  bundle: true,
  format: "esm",
  outfile: tmp,
  logLevel: "silent",
});
const { matchesIn, replaceIn } = await import("file://" + tmp);
unlinkSync(tmp);
await build({ entryPoints: [join(here, "..", "src", "runs.ts")], bundle: true, format: "esm", outfile: tmp + ".runs.mjs", logLevel: "silent" });
const { shiftRuns } = await import("file://" + tmp + ".runs.mjs");
unlinkSync(tmp + ".runs.mjs");

let ran = 0;
const fails = [];
const check = (cond, msg) => {
  ran += 1;
  if (!cond) fails.push(msg);
};
const enc = new TextEncoder();
const bytes = (s) => enc.encode(s).length;
// The run that covers `word` in `text`, as the engine keeps it: bytes.
const runOver = (text, word, extra = { bold: true }) => {
  const at = text.indexOf(word);
  return { start: bytes(text.slice(0, at)), end: bytes(text.slice(0, at + word.length)), ...extra };
};
const covered = (text, run) => new TextDecoder().decode(enc.encode(text).slice(run.start, run.end));
const loose = { matchCase: false, wholeWord: false };

// Finding: case, whole words, nothing for nothing.
{
  const t = "Cat cat category CAT";
  check(matchesIn(t, "cat", loose).length === 4, "any case, anywhere");
  check(matchesIn(t, "cat", { matchCase: true, wholeWord: false }).length === 2, "this case only");
  check(matchesIn(t, "cat", { matchCase: false, wholeWord: true }).length === 3, "whole words only");
  check(matchesIn(t, "cat", { matchCase: true, wholeWord: true }).length === 1, "both");
  check(matchesIn(t, "", loose).length === 0, "nothing finds nothing");
  check(matchesIn("a.b a+b", ".", loose).length === 1, "a dot is a dot, not any character");
  check(matchesIn("aaaa", "aa", loose).length === 2, "never overlapping");
  check(matchesIn("café cafés", "café", { matchCase: false, wholeWord: true }).length === 1, "a word boundary knows accents");
  check(matchesIn("कमी है कम", "कम", { matchCase: false, wholeWord: true }).length === 1, "a vowel sign is part of its word");
  check(JSON.stringify(matchesIn("un cafe\u0301, café", "café", loose)) === "[[3,8],[10,14]]", "an accent however it was typed");
  check(JSON.stringify(matchesIn("café", "cafe\u0301", { matchCase: true, wholeWord: true })) === "[[0,4]]", "and the other way");
  check(matchesIn("cafe\u0301", "cafe", loose).length === 0, "a letter is not found without its accent");
  check(matchesIn("İstanbul ISPARTA", "istanbul", loose).length === 1 && matchesIn("İstanbul ISPARTA", "ısparta", loose).length === 1, "Turkish letters in either case");
  check(matchesIn("İstanbul", "istanbul", { matchCase: true, wholeWord: false }).length === 0, "but not where case counts");
  check(matchesIn("각 가", "가", loose).length === 1, "a Korean syllable is whole");
  check(
    matchesIn("Vi\u00ea\u0323t", "Vi\u1ec7t", loose).length === 1 && matchesIn("Vi\u1ec7t", "Vi\u00ea\u0323t", loose).length === 1,
    "Vietnamese typed on Windows' own keyboard, either way",
  );
  check(matchesIn("cafe\u0301 cafe", "cafe", { matchCase: false, wholeWord: true }).length === 1, "and so is an accent typed on its own");
}

// Replacing: the text, the count, and nothing changed when nothing matched.
{
  const r = replaceIn("one fish two fish", [], "fish", "cat", loose);
  check(r.text === "one cat two cat" && r.count === 2, `replaced: ${r.text}`);
  const none = replaceIn("one fish", [], "bird", "cat", loose);
  check(none.text === "one fish" && none.count === 0, "nothing to replace");
  const longer = replaceIn("a b a", [], "a", "alpha", loose);
  check(longer.text === "alpha b alpha", `growing: ${longer.text}`);
}

// Runs: a styled word after the replacements is still that word; a styled
// word replaced is the replacement, styled; a run over accents and emoji
// keeps whole characters.
{
  const text = "the fish and the bold fish";
  const runs = [runOver(text, "bold")];
  const r = replaceIn(text, runs, "fish", "salmon", loose);
  check(covered(r.text, r.runs[0]) === "bold", `the styled word after is still that word: ${covered(r.text, r.runs[0])}`);
  const t2 = "a fish here";
  const r2 = replaceIn(t2, [runOver(t2, "fish")], "fish", "seahorse", loose);
  check(covered(r2.text, r2.runs[0]) === "seahorse", `the styled word replaced is styled: ${covered(r2.text, r2.runs[0])}`);
  const t3 = "é é 🐟 bold";
  const r3 = replaceIn(t3, [runOver(t3, "bold")], "é", "eee", loose);
  check(covered(r3.text, r3.runs[0]) === "bold", `past accents: ${covered(r3.text, r3.runs[0])}`);
  const r4 = replaceIn(t3, [runOver(t3, "bold")], "🐟", "fish", loose);
  check(covered(r4.text, r4.runs[0]) === "bold", `past an emoji: ${covered(r4.text, r4.runs[0])}`);
  // Taken away entirely, a run over only what was taken goes with it.
  const t5 = "keep gone keep";
  const r5 = replaceIn(t5, [runOver(t5, "gone")], "gone ", "", loose);
  check(r5.text === "keep keep" && r5.runs.length === 0, `a run over what went goes: ${JSON.stringify(r5.runs)}`);
}

// The match is where the edit is, so text next to a styled word that
// shares letters with it does not move its styling.
{
  const t6 = "Take the theme";
  const r6 = replaceIn(t6, [runOver(t6, "theme")], "the ", "", loose);
  check(
    r6.text === "Take theme" && covered(r6.text, r6.runs[0]) === "theme",
    `the styling stays on "theme": ${covered(r6.text, r6.runs[0])}`,
  );
  const t7 = "one two";
  const r7 = replaceIn(t7, [runOver(t7, "two")], "one", "one t", loose);
  check(covered(r7.text, r7.runs[0]) === "two", `and on "two": ${covered(r7.text, r7.runs[0])}`);
}

// All at once is one after another, as a keystroke moves the runs: over
// random texts, runs and words, and in good time over a long one.
{
  let seed = 164;
  const next = (n) => (seed = (seed * 1103515245 + 12345) % 2147483648) % n;
  const word = (n) => Array.from({ length: next(n) }, () => ["a", "b", "é", "🐟", " "][next(5)]).join("");
  for (let i = 0; i < 4000; i++) {
    const text = word(14);
    const find = word(4);
    const replace = word(4);
    const marks = [0];
    for (const c of text) marks.push(marks[marks.length - 1] + bytes(c));
    const runs = Array.from({ length: next(4) }, () => {
      const [a, b] = [marks[next(marks.length)], marks[next(marks.length)]];
      return { start: Math.min(a, b), end: Math.max(a, b), bold: true };
    }).filter((r) => r.end > r.start);
    let [out, carried, shift] = [text, runs, 0];
    for (const [a, b] of matchesIn(text, find, loose)) {
      const after = out.slice(0, a + shift) + replace + out.slice(b + shift);
      carried = shiftRuns(out, after, carried, [a + shift, b + shift]);
      out = after;
      shift += replace.length - (b - a);
    }
    const r = replaceIn(text, runs, find, replace, loose);
    if (r.text !== out || JSON.stringify(r.runs) !== JSON.stringify(carried)) {
      check(false, `one after another: ${JSON.stringify([text, find, replace, runs, r.runs, carried])}`);
      break;
    }
  }
  ran += 1;
  const long = "words and more ".repeat(4000);
  const many = Array.from({ length: 2000 }, (_, i) => ({ start: i * 30, end: i * 30 + 5, bold: true }));
  const t0 = performance.now();
  const r = replaceIn(long, many, " ", "  ", loose);
  const took = performance.now() - t0;
  check(r.count === 12000 && r.runs.length === 2000 && took < 1500, `a long text in good time (${took.toFixed(0)} ms)`);
}

if (fails.length) {
  console.error(`${fails.length} of ${ran} failed:\n  ` + fails.join("\n  "));
  process.exit(1);
}
console.log(`find and replace: ${ran} checks passed`);
