/** Reading a camera's raw file, off the page: the reader (`core/rawin`)
 * runs in a worker (`rawWorker.ts`) fetched the first time a raw file is
 * opened, and hands back the sensor's values packed for the engine to
 * develop (`session.raw_open`).
 *
 * After any failure the worker is let go and the next read starts a new
 * one: a failure can be the reader's own panic, which leaves its module
 * in a state nothing should run in again.
 *
 * Where the page is cross-origin isolated the reader is given threads
 * (`rawThread.ts`, one worker each, made here so that one which fails is
 * seen here — the reader itself is busy inside the read): rawler decodes
 * Fuji's compressed RAF, Canon's CR2 and CR3 and others a strip to a
 * thread. A thread failing fails the read and retires them all. */

import { canThread, threadCount } from "./developer";

/** A raw file the reader could not read; printed as what it said. */
export class RawError extends Error {
  toString() {
    return this.message;
  }
}

let worker: Worker | null = null;
/** The reader's threads, if it has any. */
let threads: Worker[] = [];
let next = 0;
/** Reads asked for and not yet answered, each with the file (the
 * caller's own bytes, not a copy) so it can be asked again of a fresh
 * reader. */
const waiting = new Map<number, { done: (b: Uint8Array) => void; fail: (e: Error) => void; bytes: Uint8Array }>();

/** What a reader that never answered at all most likely was: one whose
 * code could not be fetched. Said as a file that "may be damaged",
 * offline it sent people looking for what was wrong with their photo. */
const UNFETCHED = "the raw reader could not be fetched";

function start(): Worker {
  const w = new Worker(new URL("./rawWorker.ts", import.meta.url), { type: "module" });
  let spoke = false;
  if (canThread()) {
    // What a thread said before it stopped, for the message.
    let said = "";
    threads = Array.from({ length: threadCount() }, () => {
      const t = new Worker(new URL("./rawThread.ts", import.meta.url), { type: "module" });
      t.onmessage = (e: MessageEvent<{ stderr?: string }>) => {
        said += e.data.stderr ?? "";
      };
      t.onerror = (e) => {
        e.preventDefault();
        const why =
          said.match(/panicked at [^\n]*\n([^\n]+)/)?.[1] ??
          (!said && !spoke && !e.message ? UNFETCHED : "a thread of the raw reader stopped");
        for (const [, job] of waiting) job.fail(new RawError(`camera raw: ${why}`));
        waiting.clear();
        retire(w);
      };
      return t;
    });
    const channels = threads.map(() => new MessageChannel());
    threads.forEach((t, i) => t.postMessage({ port: channels[i].port2 }, [channels[i].port2]));
    const ends = channels.map((c) => c.port1);
    w.postMessage({ kind: "threads", ports: ends }, ends);
  }
  w.onmessage = (e: MessageEvent<{ id: number; packed?: Uint8Array; error?: string; threads?: number }>) => {
    spoke = true;
    const job = waiting.get(e.data.id);
    waiting.delete(e.data.id);
    if (!job) return;
    if (e.data.packed) {
      if (e.data.threads) document.documentElement.dataset.rawThreads = String(e.data.threads);
      job.done(e.data.packed);
    } else {
      job.fail(new RawError(e.data.error ?? "the raw file could not be read"));
      retire(w);
      // The reads still waiting were not this file's failing: asked
      // again of a fresh reader. Left on the one retired, they were never
      // answered, and a develop-like run waiting on one hung for good.
      if (waiting.size > 0) {
        worker ??= start();
        for (const [id, rest] of waiting) {
          const copy = rest.bytes.slice();
          worker.postMessage({ id, bytes: copy }, [copy.buffer]);
        }
      }
    }
  };
  // A worker that dies outright (its module would not load, say) fails
  // everything waiting on it.
  w.onerror = (e) => {
    e.preventDefault();
    for (const [, job] of waiting) job.fail(new RawError(e.message || (spoke ? "the raw reader stopped" : UNFETCHED)));
    waiting.clear();
    retire(w);
  };
  return w;
}

function retire(w: Worker) {
  w.terminate();
  if (worker === w) {
    worker = null;
    for (const t of threads) t.terminate();
    threads = [];
  }
}

/** A raw file's mosaic, packed for the engine. The file is copied across,
 * so the caller keeps its own bytes for the document. */
export function readRaw(bytes: Uint8Array): Promise<Uint8Array> {
  worker ??= start();
  const id = next++;
  const copy = bytes.slice();
  return new Promise((done, fail) => {
    waiting.set(id, { done, fail, bytes });
    worker!.postMessage({ id, bytes: copy }, [copy.buffer]);
  });
}
