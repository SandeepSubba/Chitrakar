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

/** Whether a file was refused for want of its password (the module's own
 * words, `core/pdfin`). */
export const wantsPassword = (err: unknown) => err instanceof Error && /protected by a password/.test(err.message);

/** What a drawing stopped by `stop` is refused with. */
export const PDF_STOPPED = "stopped before the page was drawn";

/** A page drawn in a worker of its own (`src/pdfWorker.ts`), with what
 * its fonts left to stand-ins (the module's `missing_fonts`, as JSON):
 * and `stop`, which ends the worker and the drawing with it, for a page
 * that asks for more than it will finish. */
export function drawPdfPage(
  bytes: Uint8Array,
  page: number,
  dpi: number,
  password = "",
): { done: Promise<{ width: number; height: number; rgba: Uint8Array; missing: string }>; stop: () => void } {
  const worker = new Worker(new URL("./pdfWorker.ts", import.meta.url), { type: "module" });
  let stop = () => {};
  const done = new Promise<{ width: number; height: number; rgba: Uint8Array; missing: string }>((resolve, reject) => {
    stop = () => {
      worker.terminate();
      reject(new Error(PDF_STOPPED));
    };
    worker.onmessage = (e: MessageEvent<{ out?: Uint8Array; missing?: string; error?: string }>) => {
      worker.terminate();
      const { out, missing, error } = e.data;
      if (out) resolve({ ...unpackPage(out), missing: missing ?? "[]" });
      else reject(new Error(error ?? "the page could not be drawn"));
    };
    worker.onerror = (e) => {
      e.preventDefault();
      worker.terminate();
      // Nothing said is a reader that never came, not one that stopped:
      // offline, it is the one thing that can be missing.
      reject(
        new Error(
          e.message ||
            (navigator.onLine === false
              ? "the PDF reader could not be loaded while offline — open a PDF once while online and it is kept"
              : "the PDF reader could not be loaded"),
        ),
      );
    };
  });
  const copy = bytes.slice();
  worker.postMessage({ bytes: copy, page, dpi, password }, [copy.buffer]);
  return { done, stop };
}

/** How large each of a PDF's pages is, read in the worker as a page is
 * drawn there, with `stop`: read here, a damaged file of many pages held
 * the editor with nothing to stop it. */
export function readPdfPageSizes(bytes: Uint8Array, password = ""): { done: Promise<[number, number][]>; stop: () => void } {
  const worker = new Worker(new URL("./pdfWorker.ts", import.meta.url), { type: "module" });
  let stop = () => {};
  const done = new Promise<[number, number][]>((resolve, reject) => {
    stop = () => {
      worker.terminate();
      reject(new Error(PDF_STOPPED));
    };
    worker.onmessage = (e: MessageEvent<{ sizes?: string; error?: string }>) => {
      worker.terminate();
      const { sizes, error } = e.data;
      if (sizes !== undefined) resolve(JSON.parse(sizes) as [number, number][]);
      else reject(new Error(error ?? "the file could not be read"));
    };
    worker.onerror = (e) => {
      e.preventDefault();
      worker.terminate();
      reject(
        new Error(
          e.message ||
            (navigator.onLine === false
              ? "the PDF reader could not be loaded while offline — open a PDF once while online and it is kept"
              : "the PDF reader could not be loaded"),
        ),
      );
    };
  });
  const copy = bytes.slice();
  worker.postMessage({ bytes: copy, page: 0, dpi: 0, sizes: true, password }, [copy.buffer]);
  return { done, stop };
}

/** What a page's drawing left to stand-in faces (`missing_fonts`), as
 * the notes a placed file's import gives: a font the file names but does
 * not carry is drawn in a stand-in, and one for Chinese, Japanese or
 * Korean has none, so its text is left out — a Japanese PDF came in
 * blank and nothing said why. */
export function missingFontNotes(said: string): string[] {
  let missing: [string, boolean][] = [];
  try {
    missing = JSON.parse(said) as [string, boolean][];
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
