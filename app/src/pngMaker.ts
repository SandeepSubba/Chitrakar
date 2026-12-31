/** A part of the crash draft made off the page's own thread
 * (`src/pngWorker.ts`), where it is a picture big enough to be worth it. */
import { getWasmMemory, type WasmSession } from "./engine";
import type { PngAnswer, PngRequest } from "./pngWorker";

/** Below this many bytes of pixels a PNG takes no time worth a worker. */
const WORTH_IT = 4_000_000;
/** The worker is let go of when nothing has been asked of it this long: an
 * engine of its own is memory a page of photographs has better use for. */
const IDLE_MS = 5_000;
/** One that has not answered by now never will. */
const PATIENCE_MS = 60_000;

let worker: Worker | null = null;
let asked = 0;
let idle: ReturnType<typeof setTimeout> | undefined;
const waiting = new Map<number, (png: Uint8Array | null) => void>();

function retire(): void {
  clearTimeout(idle);
  worker?.terminate();
  worker = null;
  for (const answer of waiting.values()) answer(null);
  waiting.clear();
}

function makerWorker(): Worker {
  if (worker) return worker;
  worker = new Worker(new URL("./pngWorker.ts", import.meta.url), { type: "module" });
  worker.onmessage = (e: MessageEvent<PngAnswer>) => {
    const answer = waiting.get(e.data.id);
    waiting.delete(e.data.id);
    answer?.("png" in e.data ? e.data.png : null);
    if (waiting.size === 0) idle = setTimeout(retire, IDLE_MS);
  };
  worker.onerror = (e) => {
    e.preventDefault();
    retire();
  };
  return worker;
}

/** The part's bytes, kept by the engine too, so the next save has them; null
 * where it is not a picture, is made already, or could not be made there:
 * the engine makes it then as it always did (`draft_part`). */
export function partMadeAside(session: WasmSession, name: string, gone: () => boolean): Promise<Uint8Array | null> {
  // (Asked for by one draft while another waits for it, it is made once.)
  let here = making.get(session);
  if (!here) making.set(session, (here = new Map()));
  let made = here.get(name);
  if (!made) {
    made = makeAside(session, name, gone).finally(() => here.delete(name));
    here.set(name, made);
  }
  return made;
}
const making = new WeakMap<WasmSession, Map<string, Promise<Uint8Array | null>>>();

async function makeAside(session: WasmSession, name: string, gone: () => boolean): Promise<Uint8Array | null> {
  if (typeof Worker === "undefined" || !name.startsWith("resources/")) return null;
  const [at, length, width, height] = session.part_unmade(name);
  if (!length || length < WORTH_IT) return null;
  try {
    const rgba = new Uint8Array(getWasmMemory().buffer, at, length).slice();
    const png = await new Promise<Uint8Array | null>((done) => {
      const id = ++asked;
      clearTimeout(idle);
      const late = setTimeout(retire, PATIENCE_MS);
      waiting.set(id, (made) => {
        clearTimeout(late);
        done(made);
      });
      makerWorker().postMessage({ id, width, height, rgba } satisfies PngRequest, [rgba.buffer]);
    });
    if (!png || gone() || !session.keep_part(name, png)) return null;
    return png;
  } catch {
    return null;
  }
}
