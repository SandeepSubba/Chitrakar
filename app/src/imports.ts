/** What a file brought into the editor is, and so which road it takes in.
 *
 * Decided by its first bytes where they say (a PDF, a Photoshop file, a
 * TIFF, a PNG …) and by its name where they do not — a camera's raw file
 * is often a TIFF inside, and read as one gives the small preview at its
 * front, so its extension is what says it is the photograph. One place
 * that knows, read by the file dialog's filter, a drop, a share, the
 * desktop shell's drop and the place step itself. Unit-tested in
 * `e2e/imports.test.mjs`.
 */

export type ImportKind =
  /** The editor's own document: opened, not placed. */
  | "document"
  /** Layers: a Photoshop file (PSD or PSB). */
  | "psd"
  /** A page drawn at a resolution asked for: PDF, or Illustrator. */
  | "pdf"
  /** Shapes: an SVG. */
  | "svg"
  /** A camera's raw file, developed by the engine. */
  | "raw"
  /** A picture: PNG, JPEG, TIFF, WebP, GIF, BMP, AVIF, HEIC … */
  | "picture";

/** The extensions cameras write raw files under — the engine's own list
 * (`core/codecs/src/raw.rs`), which this must keep up with. */
export const RAW_EXTENSIONS = [
  "3fr", "ari", "arw", "bay", "cap", "cr2", "cr3", "crw", "dcr", "dcs", "dng", "drf", "eip",
  "erf", "fff", "gpr", "iiq", "k25", "kdc", "mdc", "mef", "mos", "mrw", "nef", "nrw", "orf", "ori", "pef",
  "ptx", "raf", "raw", "rw2", "rwl", "sr2", "srf", "srw", "sti", "x3f",
];

const PICTURE_EXTENSIONS = [
  "png", "jpg", "jpeg", "jpe", "jfif", "tif", "tiff", "webp", "gif", "bmp", "avif", "heic", "heif",
];

/** Every extension the editor can bring in as layers. */
/** Photographs, a camera's raw files among them. */
export const PHOTOGRAPHS_ACCEPT = [...PICTURE_EXTENSIONS, ...RAW_EXTENSIONS].map((e) => `.${e}`).join(",");
export const PLACE_EXTENSIONS = ["svg", "svgz", "psd", "psb", "pdf", "ai", ...PICTURE_EXTENSIONS, ...RAW_EXTENSIONS];

/** What a browser's file dialog offers for Place. */
export const PLACE_ACCEPT = ["image/*", ...PLACE_EXTENSIONS.map((e) => `.${e}`)].join(",");

/** And for Open: the editor's own documents, and anything else it can
 * bring in, which opens as a new document of its own size. */
export const OPEN_ACCEPT = `.chitra,${PLACE_ACCEPT}`;

const extension = (name: string) => /\.([a-z0-9]+)$/i.exec(name)?.[1]?.toLowerCase() ?? "";

const starts = (b: Uint8Array, sig: number[], at = 0) =>
  b.length >= at + sig.length && sig.every((v, i) => b[at + i] === v);
const ascii = (s: string) => [...s].map((c) => c.charCodeAt(0));

/** Whether the bytes are a HEIF picture (an iPhone's HEIC) or an AVIF. */
export function heifBrand(b: Uint8Array): "heic" | "avif" | null {
  if (!starts(b, ascii("ftyp"), 4)) return null;
  const brand = String.fromCharCode(...b.slice(8, 12));
  if (["heic", "heix", "hevc", "hevx", "heim", "heis", "mif1", "msf1"].includes(brand)) return "heic";
  if (["avif", "avis"].includes(brand)) return "avif";
  return null;
}

/** Whether the first bytes are a camera's raw file: a DNG (a TIFF whose
 * first directory has the DNG version tag), a Canon CR2 ("CR" after the
 * TIFF header), an Olympus ORF, a Panasonic RW2, a Fuji RAF or a Canon
 * CR3 (an ISO box of brand "crx "). */
export function rawByBytes(bytes: Uint8Array): boolean {
  if (starts(bytes, ascii("FUJIFILMCCD-RAW"))) return true;
  if (starts(bytes, ascii("ftypcrx "), 4)) return true;
  if (starts(bytes, ascii("IIRO")) || starts(bytes, ascii("IIRS")) || starts(bytes, ascii("MMOR"))) return true;
  if (starts(bytes, [0x49, 0x49, 0x55, 0x00])) return true;
  const little = starts(bytes, ascii("II*\0"));
  if (!little && !starts(bytes, ascii("MM\0*"))) return false;
  const u16 = (at: number) =>
    at + 2 > bytes.length ? -1 : little ? bytes[at] | (bytes[at + 1] << 8) : (bytes[at] << 8) | bytes[at + 1];
  const u32 = (at: number) =>
    at + 4 > bytes.length
      ? -1
      : little
        ? (bytes[at] | (bytes[at + 1] << 8) | (bytes[at + 2] << 16)) + bytes[at + 3] * 2 ** 24
        : bytes[at] * 2 ** 24 + ((bytes[at + 1] << 16) | (bytes[at + 2] << 8) | bytes[at + 3]);
  const ifd = u32(4);
  // A CR2 says "CR", its version 2, and has its first directory straight
  // after that, at 16: an ordinary TIFF whose first pixel read "CR" was
  // sent to the raw reader and refused.
  if (starts(bytes, [0x43, 0x52, 0x02], 8) && ifd === 16) return true;
  const n = ifd < 0 ? -1 : u16(ifd);
  for (let i = 0; i < n; i++) {
    const tag = u16(ifd + 2 + i * 12);
    if (tag < 0) return false;
    if (tag === 0xc612) return true;
  }
  return false;
}

/** Other programs' files that are ZIPs inside, by name. */
const OTHER_ZIPS = [
  "docx", "xlsx", "pptx", "odt", "ods", "odp", "odg", "epub", "ora", "kra", "procreate",
  "sketch", "xd", "jar", "apk", "aab", "ipa", "3mf", "usdz", "key", "pages", "numbers",
];

/** What a file is, from its name and, when they are to hand, its first
 * bytes (a few dozen are enough). `null` for nothing the editor takes. */
export function importKind(name: string, bytes?: Uint8Array, type = ""): ImportKind | null {
  const ext = extension(name);
  // By name alone a .chitra is a document; with its bytes, what they are
  // decides — a PNG named .chitra was refused as a damaged document.
  if (ext === "chitra" && !bytes) return "document";
  if (bytes) {
    // A .chitra is a ZIP, and is one whatever it is called — a download
    // is often named by the browser rather than by its maker.
    // But not one whose name says it is another program's: Word, Krita,
    // OpenRaster and their kind are ZIPs too, and were called damaged
    // documents.
    if (starts(bytes, [0x50, 0x4b, 0x03, 0x04]))
      return OTHER_ZIPS.includes(ext) ? null : "document";
    if (starts(bytes, ascii("8BPS"))) return "psd";
    if (starts(bytes, ascii("%PDF-"))) return "pdf";
    // A raw file is a TIFF, or a format of the camera maker's own, and
    // never starts as a JPEG or a PNG does: one that does was named for
    // the camera rather than for what it holds (a phone's ".dng" that is
    // its JPEG), and is a picture.
    const jpegOrPng = starts(bytes, [0xff, 0xd8, 0xff]) || starts(bytes, [0x89, 0x50, 0x4e, 0x47]);
    if (RAW_EXTENSIONS.includes(ext) && !jpegOrPng) return "raw";
    // And by its bytes, under a name that says nothing — an Android
    // pick ("1234"), a share, a download: a DNG went to the TIFF reader,
    // which refused it in its own words.
    if (rawByBytes(bytes)) return "raw";
    if (
      starts(bytes, [0x89, 0x50, 0x4e, 0x47]) ||
      starts(bytes, [0xff, 0xd8, 0xff]) ||
      starts(bytes, ascii("II*\0")) ||
      starts(bytes, ascii("MM\0*")) ||
      starts(bytes, ascii("GIF8")) ||
      starts(bytes, ascii("BM")) ||
      (starts(bytes, ascii("RIFF")) && starts(bytes, ascii("WEBP"), 8)) ||
      heifBrand(bytes)
    )
      return "picture";
    // As far in as the bytes go (a long comment can come first), and
    // with a prefix (<svg:svg>) as well as without.
    // A UTF-8 byte-order mark before it is passed over (it read as "ï»¿"
    // and the file was "not a picture"), and a file that begins as XML is
    // looked through for its <svg as far as sixteen megabytes: a comment
    // of more than the first 64 KB hid it.
    const opening = new TextDecoder("latin1").decode(bytes.subarray(0, 1024)).replace(/^\xEF\xBB\xBF/, "");
    if (/^\s*(<\?xml|<(?:[\w-]+:)?svg|<!--|<!DOCTYPE)/i.test(opening)) {
      const xml = new TextDecoder("latin1").decode(bytes.subarray(0, 16 << 20));
      if (/<(?:[\w-]+:)?svg[\s>]/i.test(xml)) return "svg";
    }
    // A PDF's header may sit a little way in — asked after the pictures'
    // own signatures, since a PNG's comment or a JPEG's description that
    // says "%PDF-1.5" was sent to the PDF reader and refused.
    const head = String.fromCharCode(...bytes.slice(0, 1024));
    if (head.includes("%PDF-")) return "pdf";
  }
  // Bytes that are none of those, under the document's name: a damaged
  // document, and said to be one.
  if (ext === "chitra") return "document";
  if (ext === "psd" || ext === "psb") return "psd";
  if (ext === "pdf" || ext === "ai") return "pdf";
  // A gzipped SVG (.svgz) is an SVG to the reader, which unpacks it; it
  // was missing from Open's and Place's lists, though it opened when
  // forced.
  if (ext === "svg" || ext === "svgz" || type === "image/svg+xml") return "svg";
  if (RAW_EXTENSIONS.includes(ext)) return "raw";
  if (PICTURE_EXTENSIONS.includes(ext) || type.startsWith("image/")) return "picture";
  return null;
}

/** Why a file could not be read. Past two gigabytes a browser reads none
 * of it, and says so as a question of permissions, which it is not. */
export function unread(file: { size: number }, err: unknown): string {
  return file.size >= 2 ** 31 - 1 ? "it is larger than 2 GB, more than the browser can read of one file" : said(err);
}

/** Words pasted into a text box, each of their line breaks one the page
 * breaks a line at: a word processor's soft break comes as a vertical tab,
 * a page break as a form feed, and both drew as an empty box. */
export function plainLines(text: string): string {
  return text.replace(/\r\n?|[\v\f\u0085\u2028\u2029]/g, "\n");
}

/** What an engine's refusal says, in words a person reads: without the
 * "Error: invalid command:" every refusal came wrapped in, and with a
 * decoder's own words (a CRC in hex, a serde field and column, "out of
 * memory") said as what they mean for the file. A sentence the engine
 * already wrote for a person comes through as it was. */
export function said(err: unknown): string {
  const text = String((err as { message?: unknown } | null)?.message ?? err)
    .trim()
    .replace(/^(?:Error|RuntimeError|JsError):\s*/i, "")
    .replace(/^invalid command:\s*/i, "")
    .replace(/^(?:Error|io error):\s*/i, "")
    // A library's own name for what went wrong, in brackets after the
    // sentence that already says it.
    .replace(/\s*\((?:InvalidProfile|UnsupportedProfileConnection|InvalidFont)\)/g, "");
  const plain: [RegExp, string][] = [
    // A reader's WebAssembly stopping on the file (the PDF reader on an
    // image that says it is two billion pixels wide, a content stream
    // that unpacks to gigabytes) said nothing but "unreachable".
    [/^unreachable$|^unreachable executed|wasm trap|function signature mismatch/i, "the reader stopped on this file: it may be damaged, or too large to draw"],
    // A size worked out past any a list may have is a count the file got
    // wrong, not a big picture: a one-byte change to a 120 KB raw was
    // said to be too large to hold.
    [/capacity overflow/i, "the file is damaged (it gives a size no picture has)"],
    [/out of memory|memory limit exceeded|allocation/i, "it is larger than the editor can hold in memory"],
    // The raw reader's words for a camera it does not know, or a file
    // that ends where its parts say they go on.
    [/no decoder found/i, "the raw reader does not know this camera, or the file is damaged"],
    // Whole JPEGs of a kind the reader does not take: said as damage,
    // which they are not.
    [
      /header `DAC`|arithmetic|bits of precision/i,
      "it is a JPEG of a rarer kind (arithmetic-coded, or 12-bit) that the editor cannot read — save it again as an ordinary JPEG",
    ],
    // A colour sampling the reader does not take (3×1): whole, but rare.
    [
      /sample is not a power of two/i,
      "it is a JPEG with an unusual colour sampling (3×1) that the editor cannot read — save it again as an ordinary JPEG",
    ],
    [/behind EOF|is behind eof/i, "the file is damaged or cut short"],
    [
      // The last, the browser's words for a reader that ran off its own
      // memory: a raw whose directories point back at themselves.
      /crc error|format error decoding|unexpected ?eof|unexpected end|failed to fill whole buffer|invalid (?:png|jpeg|signature)|corrupt|outside the bounds of the DataView/i,
      "the file is damaged or cut short",
    ],
    [/manifest error|missing field|invalid type: .* expected/i, "the document inside the file is damaged, or from a version that wrote it differently"],
    // Before "not well-formed": a drawing whose uses of one another fan
    // out past the reader's count is whole, only too big to read.
    // usvg's words for a drawing saved as UTF-16, ahead of the rest.
    [/has not an? UTF-8 encoding|not valid utf-8|invalid utf-8/i, "the SVG is not written in UTF-8 (it may be saved as UTF-16, or in an older encoding such as Latin-1) — save it again as UTF-8 first"],
    [/nodes limit reached|elements limit/i, "the drawing has more parts than can be read (its uses of one another multiply too far)"],
    [/svg data parsing failed|xml|unexpected .* tag|expected '.*' tag/i, "the SVG is not well-formed (an unclosed or mismatched tag)"],
    [/invalid zip|zip archive|could not find central directory|invalid checksum/i, "the file is damaged: it is not a whole .chitra"],
    // Whole, but of a kind nothing here reads.
    [
      /image format (?:Pnm|OpenExr|Qoi|Hdr|Dds|Farbfeld|Tga|Pcx) is not supported/i,
      "it is a kind of picture this editor does not read — save it as PNG, JPEG or TIFF first",
    ],
    [/image format \w+ is not supported/i, "the picture could not be decoded here (it may be damaged)"],
    // A TIFF's reader on a kind it does not take: Lab, or more channels
    // than colour and one transparency (a saved selection beside them).
    [
      /does not support the image format `CIELab/i,
      "it is a Lab TIFF, which the editor does not read — save it as RGB first",
    ],
    [
      /does not support the image format `\w+ with \[[\d, ]+\] bits per sample/i,
      "the TIFF holds channels in a way the editor does not read (CMYK with transparency, or extra channels such as a saved selection) — save it as RGB, or without the extra channels, first",
    ],
    [/image format could not be determined/i, "it is not a picture this editor can read"],
    // A TIFF's reader's own words, said as what they mean for the file.
    [
      /16 bits per channel not supported/i,
      "it is a TIFF of half-precision (16-bit floating-point) values, which the editor does not read — save it as 16-bit integer or 32-bit float first",
    ],
    [/required tag `?\w+`? not found|incomplete deflate stream|invalid (?:lzw|deflate)/i, "the file is damaged or cut short"],
    [/decoder limits are exceeded/i, "it is larger than the editor can read"],
    [/^InvalidFont$/i, "it is not a font file this editor can read"],
    // A colour profile's reader's own words.
    [/^InvalidProfile$/i, "the file is damaged, or is not a colour profile"],
    // The library's word alone: a profile that describes its colours one
    // way only, which cannot be worked back to a screen's numbers.
    [
      /^UnsupportedProfileConnection$/i,
      "its colours cannot be worked back from the page's (it describes them one way only) — choose a profile made for this screen",
    ],
    [/profile device space is Gray, expected RGB/i, "it is a grey profile, and a screen's is a colour (RGB) one"],
    [/profile device space is \w+, expected RGB/i, "it is not a screen's colour (RGB) profile"],
    [/profile device space is \w+, expected CMYK/i, "it is not a press (CMYK) profile"],
    [
      /specified file not found in archive/i,
      "it holds no document of this editor's — another program's file packed the same way, or a .chitra that is damaged",
    ],
    [
      /failed to fetch dynamically imported module|importing a module script failed|error loading dynamically imported module/i,
      // Reload, not just try again: a browser keeps a module that failed
      // to load as failed for as long as the page is open.
      // Or, online, a window opened before an update, whose reader the
      // update has replaced: "connect to the internet" was no help there.
      "the part of the editor that reads it could not be loaded — it has not been downloaded yet, or the editor has been updated since this window was opened. Reload the editor (online, if you are not), then try again",
    ],
    // Any other download the browser could not make: after the one above,
    // which is the same words about a part of the editor.
    [/failed to fetch|networkerror|load failed|network request failed/i, "the connection failed — check it and try again"],
  ];
  for (const [re, says] of plain) if (re.test(text)) return says;
  return text;
}

/** The sentence to say when a picture could not be read, rather than a
 * decoder's error: for HEIC, which only a system with its own decoder
 * can read, how to get it in anyway. */
export function unreadable(name: string, bytes: Uint8Array, err: unknown, verb = "place"): string {
  // Read, and too large to hold: said in numbers, as any picture is. Taken
  // for a decoder that could not read it, an AVIF of 151 megapixels the
  // browser had read was said to be damaged, or the browser too old.
  if (/megapixel|more than the|memory|larger than/i.test(said(err))) {
    return `Could not ${verb} ${name}: ${said(err)}`;
  }
  if (heifBrand(bytes) === "heic") {
    return (
      `${name} is a HEIC picture, which this system has no decoder for. ` +
      "Export it as JPEG first — Photos does this with File › Export, and an iPhone " +
      "takes JPEGs from the start with Settings › Camera › Formats › Most Compatible."
    );
  }
  if (heifBrand(bytes) === "avif") {
    // Which of the two it is the browser does not say: a current one
    // reads AVIF, and one the file is cut short in says the same as one
    // with no decoder at all.
    return `${name} is an AVIF picture this browser could not decode: the file may be damaged, or the browser too old to read AVIF (a current Chrome, Firefox or Safari reads it). Save it as PNG first if it opens elsewhere.`;
  }
  return `Could not ${verb} ${name}: ${said(err)}`;
}

/** Whether text reads as an SVG from its start: past an XML declaration,
 * comments, white space and a DOCTYPE (with an internal subset, as
 * Illustrator writes one), an `<svg` or a prefixed `<svg:svg`. A walk in
 * one pass: read with a pattern whose comments could stretch over one
 * another, a run of two hundred bytes of empty comments copied from a
 * page held the editor for seconds on a paste, and longer for minutes. */
export function startsAsSvg(text: string): boolean {
  let at = 0;
  const n = text.length;
  const space = () => {
    while (at < n && /\s/.test(text[at])) at++;
  };
  const opens = (word: string) => text.slice(at, at + word.length).toLowerCase() === word;
  space();
  if (opens("<?xml")) {
    const end = text.indexOf(">", at);
    if (end < 0) return false;
    at = end + 1;
  }
  for (;;) {
    space();
    if (opens("<!--")) {
      const end = text.indexOf("-->", at + 4);
      if (end < 0) return false;
      at = end + 3;
    } else if (opens("<!doctype")) {
      // To its closing '>', past a bracketed internal subset.
      const close = text.indexOf(">", at);
      if (close < 0) return false;
      // Looked for no further than that: through the whole text for every
      // doctype of thousands, a paste held the page for a minute.
      const inside = text.slice(at, close).indexOf("[");
      if (inside >= 0) {
        const shut = text.indexOf("]", at + inside);
        if (shut < 0) return false;
        const after = text.indexOf(">", shut);
        if (after < 0) return false;
        at = after + 1;
      } else {
        at = close + 1;
      }
    } else {
      break;
    }
  }
  return /^<(?:[\w-]+:)?svg[\s>]/i.test(text.slice(at, at + 64));
}

