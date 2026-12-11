/** The PDF worker: draws a page of a PDF off the page's own thread.
 *
 * The renderer has no budget of its own, and a file can ask for more
 * than it will ever finish — a tiling pattern whose cell draws forms
 * that draw forms, a Type3 glyph that does the same. Drawn on the page,
 * one held the editor for good; drawn here, the page stays and can stop
 * it (`drawPdfPage` in `src/pdf.ts` ends the worker). */

import init, { missing_fonts, render_page } from "./wasm-pdf/chitrakar_pdf_in";

export type PdfRequest = { bytes: Uint8Array; page: number; dpi: number };
export type PdfAnswer = { out: Uint8Array; missing: string } | { error: string };

let ready: Promise<unknown> | null = null;

self.onmessage = async (e: MessageEvent<PdfRequest>) => {
  const { bytes, page, dpi } = e.data;
  try {
    ready ??= init();
    await ready;
    const out = render_page(bytes, page, dpi);
    const answer: PdfAnswer = { out, missing: missing_fonts() };
    (self as unknown as Worker).postMessage(answer, [out.buffer]);
  } catch (err) {
    const answer: PdfAnswer = { error: err instanceof Error ? err.message : String(err) };
    (self as unknown as Worker).postMessage(answer);
  }
};
