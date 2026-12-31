/** Copied layers fetched from the tab they were copied in.
 *
 * Every tab has an engine of its own, and copies stay in it. A paste of
 * layers copied last in another tab asks that tab for them: first what they
 * are, then each picture by itself, so neither page holds them all twice.
 * Nothing is sent until it is asked for, and a copy costs what it did. */

import type { WasmSession } from "./engine";

type Ask = { ask: string; part?: number };
type Answer = { answer: string; part?: number; told?: string; parts?: number; bytes?: Uint8Array };

const talk: BroadcastChannel | null =
  typeof BroadcastChannel !== "undefined" ? new BroadcastChannel("chitrakar:layers") : null;

/** Answer other tabs' asking, where this one copied last. */
export function lendLayers(session: () => WasmSession | null, copiedLast: () => boolean): () => void {
  if (!talk) return () => {};
  const hear = (e: MessageEvent<Ask | Answer>) => {
    if (!("ask" in e.data) || !copiedLast()) return;
    const s = session();
    if (!s) return;
    const { ask, part } = e.data;
    try {
      if (part === undefined) {
        const told = s.clipboard_told();
        if (told) talk.postMessage({ answer: ask, told, parts: s.clipboard_parts() } satisfies Answer);
      } else {
        const bytes = s.clipboard_part(part);
        if (bytes) talk.postMessage({ answer: ask, part, bytes } satisfies Answer);
      }
    } catch {
      /* The asker says it had no answer. */
    }
  };
  talk.addEventListener("message", hear);
  return () => talk.removeEventListener("message", hear);
}

/** Take in what the other tab copied: whether there was one to ask. */
export async function borrowLayers(s: WasmSession): Promise<boolean> {
  if (!talk) return false;
  const id = Math.random().toString(36).slice(2);
  const asked = (part: number | undefined, wait: number) =>
    new Promise<Answer | null>((done) => {
      const hear = (e: MessageEvent<Ask | Answer>) => {
        if (!("answer" in e.data) || e.data.answer !== id || e.data.part !== part) return;
        end(e.data);
      };
      const late = window.setTimeout(() => end(null), wait);
      const end = (a: Answer | null) => {
        window.clearTimeout(late);
        talk.removeEventListener("message", hear);
        done(a);
      };
      talk.addEventListener("message", hear);
      talk.postMessage({ ask: id, part } satisfies Ask);
    });
  const first = await asked(undefined, 2500);
  if (!first?.told) return false;
  try {
    s.clipboard_hear(first.told);
    for (let part = 0; part < (first.parts ?? 0); part++) {
      const got = await asked(part, 30_000);
      if (!got?.bytes) {
        s.clipboard_stop();
        return false;
      }
      s.clipboard_take(got.bytes);
    }
    s.clipboard_all_here();
  } catch (err) {
    s.clipboard_stop();
    throw err;
  }
  return true;
}
