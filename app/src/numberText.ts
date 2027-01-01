/**
 * How a number written by a person is read into a number box: digits of
 * any writing, and full-width ones, as digits, and a comma as whichever mark it
 * must be. A comma before exactly three digits, or one of several, is a
 * thousands mark ("1,920" is 1920, "1,920,000" a million) — unless the
 * browser's own language writes its decimals with a comma, where it is
 * always the decimal. Any other comma is a decimal ("12,5" is 12.5).
 * With both a comma and a point, the later of them is the decimal
 * ("1.234,5" and "1,234.5" are both 1234.5).
 */
const ZEROS = [
  // Arabic, Persian, Devanagari, Bengali, Gurmukhi, Gujarati, Tamil, Telugu,
  // Kannada, Malayalam, Thai, Lao, Burmese, Khmer.
  0x0660, 0x06f0, 0x0966, 0x09e6, 0x0a66, 0x0ae6, 0x0be6, 0x0c66, 0x0ce6, 0x0d66, 0x0e50, 0x0ed0, 0x1040, 0x17e0,
];

export function plainDigits(text: string): string {
  return text
    // Arabic's own decimal and thousands marks.
    .replace(/\u066b/g, ".")
    .replace(/\u066c/g, "")
    // A minus as it is printed, copied out of a page.
    .replace(/\u2212/g, "-")
    // Full width, as an input method left on writes them: １２０, ５０．５.
    .replace(/[\uff01-\uff5e]/g, (c) => String.fromCharCode(c.charCodeAt(0) - 0xfee0))
    .replace(/[^\u0000-\u065f]/g, (c) => {
      const zero = ZEROS.find((z) => c.charCodeAt(0) >= z && c.charCodeAt(0) < z + 10);
      return zero === undefined ? c : String(c.charCodeAt(0) - zero);
    });
}

/** Whether the browser's language writes 1.5 as "1,5". */
export function commaIsDecimal(locale?: string): boolean {
  try {
    return (1.5).toLocaleString(locale).includes(",");
  } catch {
    return false;
  }
}

/** Whole text written elsewhere (pasted, dropped), as a number box takes it. */
export function readWritten(text: string, commaDecimal: boolean): string {
  const t = plainDigits(text.trim());
  const comma = t.lastIndexOf(",");
  const point = t.lastIndexOf(".");
  // Where the comma is the decimal, a point before three digits (or
  // several of them) is the thousands mark: "1.920" pasted into a German
  // page's width made it two pixels wide.
  if (comma < 0) return commaDecimal && /^[-+]?[1-9]\d{0,2}(\.\d{3})+$/.test(t) ? t.replace(/\./g, "") : t;
  if (point >= 0) {
    return comma > point ? t.replace(/\./g, "").replace(",", ".") : t.replace(/,/g, "");
  }
  const commas = t.split(",").length - 1;
  if (!commaDecimal && (commas > 1 || /^[-+]?[1-9]\d{0,2},\d{3}$/.test(t))) return t.replace(/,/g, "");
  if (commas > 1) return t.replace(/,/g, "");
  return t.replace(",", ".");
}

/**
 * What a box holds when the caret leaves it, after commas typed into it
 * were taken as points on the way (a box of numbers cannot hold a
 * comma): `commas` of them, and `point` if a point was typed too. Two
 * or more, or one before exactly three digits, were thousands marks.
 */
export function settleTyped(value: string, commas: number, point: boolean, commaDecimal: boolean): string {
  // The other way round where the comma is the decimal: a point typed
  // before exactly three digits was a thousands mark ("1.920" is 1920).
  if (commaDecimal && point && commas === 0 && /^[-+]?[1-9]\d{0,2}\.\d{3}$/.test(value))
    return value.replace(/\./g, "");
  if (commas === 0 || point || commaDecimal) return value;
  // Not after a nought: "0,500" is a half.
  if (commas > 1 || /^[-+]?[1-9]\d{0,2}\.\d{3}$/.test(value)) return value.replace(/\./g, "");
  return value;
}

/** Units a length can be written in, beside a number. */
const LENGTH_UNITS = ["px", "mm", "cm", "in", "pt"] as const;
type LengthUnit = (typeof LENGTH_UNITS)[number];

/** How many pixels one of `unit` is, at `dpi`. */
export function pixelsPer(unit: LengthUnit, dpi: number): number {
  return unit === "px" ? 1 : unit === "in" ? dpi : unit === "mm" ? dpi / 25.4 : unit === "cm" ? dpi / 2.54 : dpi / 72;
}

/**
 * An amount typed into a box of lengths shown in `units`, as pixels: a
 * number, or a sum of them (`120*2`, `100+20`, `(300-20)/2`), each number
 * in the box's own units unless it says another (`50mm`, `2in`, `12pt`,
 * `3cm`, `40px`). `null` for what is none of those, which is said rather
 * than read as something else: a box of numbers kept the digits of
 * `120*2` and took 1202, and `50mm` as 50 pixels.
 */
export function readAmount(text: string, units: "px" | "mm" | "in", dpi: number, commaDecimal: boolean): number | null {
  const s = plainDigits(text).replace(/×/g, "*").replace(/÷/g, "/").replace(/\s+/g, "");
  if (s === "") return null;
  let at = 0;
  const per = pixelsPer(units, dpi);
  const peek = () => s[at];
  const number = (): number | null => {
    const m = /^[0-9.,]+/.exec(s.slice(at));
    if (!m) return null;
    at += m[0].length;
    const n = Number(readWritten(m[0], commaDecimal));
    if (!Number.isFinite(n)) return null;
    const u = /^(px|mm|cm|in|pt)/i.exec(s.slice(at));
    if (!u) return n;
    at += u[0].length;
    // In the box's own units, so it adds to and multiplies with the rest.
    return (n * pixelsPer(u[0].toLowerCase() as LengthUnit, dpi)) / per;
  };
  const factor = (): number | null => {
    const c = peek();
    if (c === "-" || c === "+") {
      at++;
      const f = factor();
      return f === null ? null : c === "-" ? -f : f;
    }
    if (c === "(") {
      at++;
      const e = sum();
      if (e === null || peek() !== ")") return null;
      at++;
      return e;
    }
    return number();
  };
  const product = (): number | null => {
    let v = factor();
    while (v !== null && (peek() === "*" || peek() === "/")) {
      const op = s[at++];
      const f = factor();
      if (f === null) return null;
      v = op === "*" ? v * f : v / f;
    }
    return v;
  };
  const sum = (): number | null => {
    let v = product();
    while (v !== null && (peek() === "+" || peek() === "-")) {
      const op = s[at++];
      const p = product();
      if (p === null) return null;
      v = op === "+" ? v + p : v - p;
    }
    return v;
  };
  const v = sum();
  if (v === null || at !== s.length || !Number.isFinite(v)) return null;
  return v * per;
}
