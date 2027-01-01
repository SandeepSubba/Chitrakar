// Unit tests for `src/numberText.ts` — how a number box reads commas and
// other scripts' digits.
//
//   node e2e/numberText.test.mjs
import { build } from "esbuild";
import { unlinkSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const tmp = join(here, "out", "numberText.generated.mjs");
await build({
  entryPoints: [join(here, "..", "src", "numberText.ts")],
  bundle: true,
  format: "esm",
  outfile: tmp,
  logLevel: "silent",
});
const { readWritten, settleTyped, plainDigits, commaIsDecimal, readAmount } = await import("file://" + tmp);
unlinkSync(tmp);

let ran = 0;
const fails = [];
const same = (got, want, msg) => {
  ran += 1;
  if (got !== want) fails.push(`${msg}: got ${JSON.stringify(got)}, want ${JSON.stringify(want)}`);
};

// Amounts typed into a box of lengths: sums, and units of their own.
same(readAmount("120*2", "px", 72, false), 240, "a product");
same(readAmount("100+20", "px", 72, false), 120, "a sum");
same(readAmount("(300 - 20) / 2", "px", 72, false), 140, "brackets");
same(readAmount("+20", "px", 72, false), 20, "a plus sign");
same(readAmount("-15", "px", 72, false), -15, "a minus sign");
same(readAmount("1in", "px", 300, false), 300, "inches in a box of pixels");
same(Math.round(readAmount("50mm", "px", 300, false) * 1000) / 1000, Math.round((50 / 25.4) * 300 * 1000) / 1000, "millimetres in a box of pixels");
same(Math.round(readAmount("2.54cm", "mm", 300, false)), 300, "centimetres in a box of millimetres, as pixels");
same(readAmount("72pt", "px", 144, false), 144, "points");
same(readAmount("10", "in", 300, false), 3000, "a bare number is the box's own unit");
same(readAmount("1in + 10px", "px", 100, false), 110, "units mixed in a sum");
same(readAmount("12,5", "px", 72, true), 12.5, "a decimal comma where the browser writes one");
same(readAmount("1,920", "px", 72, false), 1920, "a thousands comma");
same(readAmount("120*", "px", 72, false), null, "half a sum is not read");
same(readAmount("abc", "px", 72, false), null, "words are not read");
same(readAmount("", "px", 72, false), null, "nothing is not nought");
same(readAmount("10/0", "px", 72, false), null, "nor is a division by nothing");
// What a box of inches shows where the comma is the decimal ("1,236")
// reads back as itself, with a sum after it; shown with a point it was
// taken for a thousands mark.
same(readAmount("1,236", "in", 72, true), 1.236 * 72, "an inch and a quarter, shown with a comma");
same(Math.round(readAmount("1,236+1", "in", 72, true) * 1000) / 1000, 160.992, "and a sum after it");

// Written elsewhere, in an English browser.
same(readWritten("12,5", false), "12.5", "a decimal comma");
same(readWritten("1,920", false), "1920", "a thousands comma");
same(readWritten("1,920,000", false), "1920000", "two thousands commas");
same(readWritten("1,234.5", false), "1234.5", "thousands then point");
// Where the comma is the decimal, a point before three digits is the
// thousands mark: "1.920" in a German page's width was 1.92.
same(readWritten("1.920", true), "1920", "a German thousands point, pasted");
same(readWritten("1.920.000", true), "1920000", "two German thousands points");
same(readWritten("1.5", true), "1.5", "a point before one digit is still a point");
same(settleTyped("1.920", 0, true, true), "1920", "a German thousands point, typed");
same(settleTyped("0.500", 0, true, true), "0.500", "not after a nought");
same(settleTyped("12.5", 0, true, true), "12.5", "nor before fewer than three digits");
same(settleTyped("12.5", 1, false, true), "12.5", "a German decimal comma, typed");
same(readWritten("1.234,5", false), "1234.5", "points then decimal comma");
same(readWritten("-0,25", false), "-0.25", "negative decimal comma");
same(readWritten("12,50", false), "12.50", "two digits after is a decimal");
same(readWritten("١٢٫٥".replace("٫", ","), false), "12.5", "Arabic-Indic digits");
same(readWritten("۳۰۰", false), "300", "Persian digits");
same(readWritten("42", false), "42", "plain");
// In a browser whose language writes decimals with a comma.
same(readWritten("1,920", true), "1.920", "comma is decimal there");
same(readWritten("1.234,5", true), "1234.5", "and points are thousands there");

// Typed: commas went in as points on the way.
same(settleTyped("1.920", 1, false, false), "1920", "1,920 typed");
same(settleTyped("12.5", 1, false, false), "12.5", "12,5 typed");
same(settleTyped("1.920000", 2, false, false), "1920000", "1,920,000 typed");
same(settleTyped("1.920", 1, true, false), "1.920", "a point typed as well is a point");
same(settleTyped("1.920", 1, false, true), "1.920", "in a comma-decimal language");
same(settleTyped("1.920", 0, false, false), "1.920", "no comma typed");
same(settleTyped("-3.000", 1, false, false), "-3000", "negative thousands");
same(plainDigits("\u221220"), "-20", "a minus as it is printed");
same(plainDigits("٠١٢٣٤٥٦٧٨٩"), "0123456789", "every Arabic-Indic digit");
same(plainDigits("１２０ ５０．５ １００＋２０ १२३"), "120 50.5 100+20 123", "full-width digits and marks, and Devanagari ones");
same(readWritten("١٢٫٥", false), "12.5", "Arabic's own decimal mark");
same(readWritten("١٬٢٠٠", false), "1200", "and its thousands mark");
same(readWritten("0,500", false), "0.500", "a nought before a comma is a decimal");
same(settleTyped("0.500", 1, false, false), "0.500", "typed too");
same(typeof commaIsDecimal("de-DE"), "boolean", "the language is asked");

if (fails.length) {
  console.error(`numberText: ${fails.length} of ${ran} failed`);
  for (const f of fails) console.error("  " + f);
  process.exit(1);
}
console.log(`numberText: all ${ran} passed`);
