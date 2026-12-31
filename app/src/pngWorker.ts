/** The PNG worker: writes a picture's pixels as a PNG off the page's own
 * thread, for the crash draft. A photograph just placed is written there a
 * moment later, and made on the page it stopped everything for half a
 * second to two, in the middle of whatever came next. */

import init, { WasmSession } from "./wasm-pkg/chitrakar_engine";

export type PngRequest = { id: number; width: number; height: number; rgba: Uint8Array };
export type PngAnswer = { id: number; png: Uint8Array } | { id: number; error: string };

let ready: Promise<unknown> | null = null;

self.onmessage = async (e: MessageEvent<PngRequest>) => {
  const { id, width, height, rgba } = e.data;
  try {
    ready ??= init();
    await ready;
    const png = WasmSession.png_of(width, height, rgba);
    (self as unknown as Worker).postMessage({ id, png } satisfies PngAnswer, [png.buffer]);
  } catch (err) {
    (self as unknown as Worker).postMessage({ id, error: String(err) } satisfies PngAnswer);
  }
};
