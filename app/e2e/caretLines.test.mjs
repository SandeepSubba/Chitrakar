// Unit tests for `src/caretLines.ts` — where the caret stands in a block and
// what a pick covers, from the lines the engine gives. Arithmetic over
// numbers, asked without a browser.
//
//   node e2e/caretLines.test.mjs
import { transform } from "esbuild";
import { readFileSync, writeFileSync, unlinkSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const src = readFileSync(join(here, "..", "src", "caretLines.ts"), "utf8");
const js = (await transform(src, { loader: "ts", format: "esm" })).code;
const tmp = join(here, "out", "caretLines.generated.mjs");
writeFileSync(tmp, js);
const c = await import("file://" + tmp);
unlinkSync(tmp);

let ran = 0;
const fails = [];
const same = (got, want, msg) => {
  ran += 1;
  if (JSON.stringify(got) !== JSON.stringify(want)) fails.push(`${msg}: ${JSON.stringify(got)}, not ${JSON.stringify(want)}`);
};

// "ab cd" broken after its space, "e" after a line break, ten to a letter
// and twenty to a line; the last line read leftward: "xy" at 0..20.
const line = (from, letters, top, left = 0, rtl = false) => {
  const n = letters;
  const l = Array.from({ length: n }, (_, k) => left + (rtl ? n - 1 - k : k) * 10);
  const r = l.map((v) => v + 10);
  const carets = [...(rtl ? r : l), rtl ? left : left + n * 10];
  return [from, from + n, top, 18, ...carets, ...l, ...r];
};
const lines = c.readCaretLines(new Float32Array([...line(0, 3, 0), ...line(3, 2, 20), ...line(6, 1, 50), ...line(8, 2, 70, 0, true)]));
same(lines.map((l) => [l.from, l.to, l.top]), [[0, 3, 0], [3, 5, 20], [6, 7, 50], [8, 10, 70]], "read as they were written");
same([0, 2, 3, 5, 6, 10].map((i) => c.lineOf(lines, i)), [0, 0, 1, 1, 2, 3], "the line of each place");
same([0, 1].map((i) => c.lineEnd(lines, i)), [2, 5], "a broken line ends before its space");
same(c.caretAt(lines, 4), { x: 10, top: 20, height: 18 }, "the caret before a letter");
same(c.caretAt(lines, 8).x, 20, "and of a line read leftward at its right");
same([[-5, -9], [14, 4], [16, 4], [99, 4], [99, 25], [0, 43], [0, 46], [19, 75], [1, 999]].map(([x, y]) => c.indexAt(lines, x, y, "")), [0, 1, 2, 2, 5, 3, 6, 8, 10], "the place nearest to a point");
same(c.pickBoxes(lines, 1, 4), [[10, 0, 20, 18], [0, 20, 10, 18]], "a pick over two lines");
same(c.pickBoxes(lines, 5, 7), [[20, 20, 4.5, 18], [0, 50, 10, 18]], "and over a line break, which shows");
same(c.pickBoxes(lines, 8, 10), [[0, 70, 20, 18]], "a word read leftward is one box");
same([c.lineStep(lines, 1, 1, 10, ""), c.lineStep(lines, 0, -1, 0, ""), c.lineStep(lines, 9, 1, 0, ""), c.lineStep(lines, 4, 1, 10, "")], [4, 0, 10, 7], "up and down");
same([c.wordAt("Tea, don’t go", 5), c.wordAt("Tea, don’t go", 3), c.wordAt("a  b", 2), c.wordAt("ab\ncd", 2), c.wordAt("", 0)], [[5, 10], [0, 3], [1, 3], [0, 2], [0, 0]], "a word pressed twice");
same([c.paragraphAt("ab\ncd\n", 4), c.paragraphAt("ab\ncd\n", 0), c.paragraphAt("ab\ncd\n", 6)], [[3, 5], [0, 2], [6, 6]], "a paragraph pressed three times");

// कि in two of a script's letters, and é in two.
const hindi = c.readCaretLines(new Float32Array(line(0, 5, 0)));
same([9, 11, 29, 31].map((x) => c.indexAt(hindi, x, 5, "किताब")), [0, 2, 2, 4], "never inside a letter");
same([4, 12, 24].map((x) => c.indexAt(hindi, x, 5, "abcde")), [0, 1, 2], "every place of plain letters");
same([c.wordAt("東京都に住んでいます。", 0), c.wordAt("東京に hello", 5)], [[0, 2], [4, 9]], "a word of Japanese, not the sentence");
same(c.wordAt("ภาษาไทยง่าย", 0), [0, 4], "and of Thai");

for (const f of fails) console.error("FAIL: " + f);
console.log(`caretLines: ${fails.length ? `${fails.length} of ${ran} failed` : `all ${ran} passed`}`);
if (fails.length) process.exit(1);
