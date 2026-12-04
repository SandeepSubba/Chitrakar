/** Reading a PDF (or an Illustrator file) — through a module of its own,
 * fetched the first time one is opened rather than with the editor.
 *
 * The PDF renderer is most of a megabyte compressed, which was most of
 * what reading other programs' files added to every visit; few visits
 * open a PDF. The module is `core/pdfin` built by wasm-pack into
 * `wasm-pdf/`, and vite gives the dynamic import its own chunk. */

type PdfModule = typeof import("./wasm-pdf/chitrakar_pdf_in");

let loading: Promise<PdfModule> | null = null;

/** The PDF module, loaded and started once. */
export function pdfReader(): Promise<PdfModule> {
  loading ??= import("./wasm-pdf/chitrakar_pdf_in").then(async (m) => {
    await m.default();
    return m;
  });
  // A failed fetch (offline, before the module was ever kept) is tried
  // again next time rather than remembered.
  loading.catch(() => {
    loading = null;
  });
  return loading;
}

/** A page drawn by the module: its size and RGBA. */
export function unpackPage(out: Uint8Array): { width: number; height: number; rgba: Uint8Array } {
  const view = new DataView(out.buffer, out.byteOffset, 8);
  const [width, height] = [view.getUint32(0, true), view.getUint32(4, true)];
  return { width, height, rgba: out.subarray(8, 8 + width * height * 4) };
}

/** What the page drawn last left to stand-in faces, as the notes a
 * placed file's import gives: a font the file names but does not carry
 * is drawn in a stand-in, and one for Chinese, Japanese or Korean has
 * none, so its text is left out — a Japanese PDF came in blank and
 * nothing said why. */
export function missingFontNotes(pdf: PdfModule): string[] {
  let missing: [string, boolean][] = [];
  try {
    missing = JSON.parse(pdf.missing_fonts()) as [string, boolean][];
  } catch {
    return [];
  }
  const cjk = missing.filter(([, c]) => c).map(([n]) => n);
  const other = missing.filter(([, c]) => !c).map(([n]) => n);
  const notes: string[] = [];
  if (cjk.length > 0)
    notes.push(
      `its text in ${cjk.join(", ")} is left out: the file does not carry ${cjk.length > 1 ? "those fonts" : "that font"}, and the editor has none for Chinese, Japanese or Korean text`,
    );
  if (other.length > 0)
    notes.push(
      `its text in ${other.join(", ")} is drawn in a stand-in face: the file does not carry ${other.length > 1 ? "those fonts" : "that font"}`,
    );
  return notes;
}
