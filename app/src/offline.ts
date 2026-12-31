/** The editor opening with no network, from a home screen: a service
 * worker (`public/sw.js`) keeps what the page loads. Only in a built
 * page in a browser — the shell's files are on the machine already,
 * and the dev server's change on every save. */

import { cameBy, type FileHandle } from "./files";
import { isTauri } from "./nativeMenu";

export function keepForOffline() {
  if (isTauri() || !import.meta.env.PROD || !("serviceWorker" in navigator)) return;
  window.addEventListener("load", () => {
    navigator.serviceWorker
      .register("./sw.js")
      .then(() => navigator.serviceWorker.ready)
      .then((reg) => {
        // What this visit loaded, said once the worker can keep it: the
        // page itself, its script, style and engine, and its fonts. And
        // said again whenever more has finished loading: the engine is
        // seven megabytes fetched by the script, and finishes after the
        // page's load as often as not — said only once, it was missing
        // from what was kept, and the editor opened offline without it.
        // And the build's whole list (`build-assets.json`), which the
        // worker keeps from being pruned though this visit did not load
        // all of it: the raw and PDF readers load when first asked for,
        // some from a worker, and pruned they failed offline.
        const built = fetch("./build-assets.json")
          .then((r) => (r.ok ? (r.json() as Promise<string[]>) : []))
          .then((list) => list.map((f) => new URL(`./${f}`, location.href).href))
          .catch(() => [] as string[]);
        const say = () => {
          const keep = [
            new URL("./", location.href).href,
            ...performance
              .getEntriesByType("resource")
              .map((e) => e.name)
              .filter((u) => new URL(u).origin === location.origin),
          ];
          // With when this page was opened: it prunes only what was kept
          // before then, never a newer build's files (`sw.js`).
          void built.then((build) => reg.active?.postMessage({ keep, build, since: performance.timeOrigin }));
        };
        say();
        // And, once the editor is up and quiet, the readers a file is
        // opened with, fetched into the cache ahead of being asked for:
        // kept only when a visit had loaded them, an installed editor
        // offline could open neither a PDF nor a camera's raw file it had
        // not opened before. Not the subject model's runtime, which is
        // fourteen megabytes and asked for in so many words; nor on a
        // connection that asks to be spared.
        const spare = (navigator as Navigator & { connection?: { saveData?: boolean } }).connection?.saveData;
        if (!spare) {
          window.setTimeout(() => {
            void built.then((build) => {
              const readers = build.filter((u) =>
                // The PDF reader's worker too, which came after this list:
                // without it, a PDF could not be opened offline at all.
                /chitrakar_(pdf|raw)_in|pdfWorker|rawWorker|rawThread|developWorker|wasm-threads\//.test(u),
              );
              if (readers.length > 0)
                reg.active?.postMessage({ keep: [new URL("./", location.href).href, ...readers], build, since: performance.timeOrigin });
            });
          }, 15000);
        }
        if (typeof PerformanceObserver !== "undefined") {
          let soon: number | undefined;
          new PerformanceObserver(() => {
            clearTimeout(soon);
            soon = window.setTimeout(say, 300);
          }).observe({ type: "resource" });
        }
      })
      .catch((err) => console.warn("offline:", err));
  });
}

/** Where the service worker keeps files shared to the app. */
const SHARED = "chitrakar-shared";

/** Files another app shared to this one through the system's share
 * sheet. The worker takes the share — a form posted to `share-target`,
 * which no page can receive — keeps the files, and opens the page with
 * `?shared`; the page takes them from there, once, and the address goes
 * back to plain so a reload does not take them twice. */
export async function takeShared(): Promise<{ files: File[]; lost: string[]; ask: boolean }> {
  const url = new URL(location.href);
  if (!url.searchParams.has("shared")) return { files: [], lost: [], ask: false };
  // What the worker could not keep, by name (the site's storage full).
  const lost = (url.searchParams.get("lost") ?? "").split("/").filter((n) => n.length > 0);
  // Which share this page is for (an older worker said only "1").
  const share = url.searchParams.get("shared") ?? "1";
  url.searchParams.delete("shared");
  url.searchParams.delete("lost");
  history.replaceState(null, "", url.href);
  if (!("caches" in window) || !(await caches.has(SHARED))) return { files: [], lost, ask: false };
  // Whether any file came in a share not vouched for as this site's own
  // (see sw.js): those are asked about before they are placed.
  let ask = false;
  const cache = await caches.open(SHARED);
  const files: File[] = [];
  for (const req of await cache.keys()) {
    // Only this share's files: a share whose page was closed before it
    // took them was brought into the next, the picture placed twice.
    // Those left over are let go once they are ten minutes old; younger
    // ones may be another window's share on its way.
    const key = new URL(req.url).pathname.split("/").pop() ?? "";
    const made = Number(key.split("-")[0]);
    const mine = share === "1" || key.startsWith(`${share}-`);
    if (!mine) {
      if (Number.isFinite(made) && Date.now() - made > 600_000) await cache.delete(req);
      continue;
    }
    const got = await cache.match(req);
    if (got) {
      const name = decodeURIComponent(got.headers.get("X-Name") ?? "shared");
      const type = got.headers.get("Content-Type") ?? "";
      if (got.headers.get("X-Vouched") !== "1") ask = true;
      files.push(new File([await got.blob()], name, { type }));
    }
    await cache.delete(req);
  }
  return { files, lost, ask };
}

/** Files the system opened with the app — a document or a picture
 * chosen in a phone's or a desktop's files, with the app installed and
 * named as one that opens them (`file_handlers` in the manifest). */
export function onLaunch(take: (files: File[]) => void, lost: (names: string[]) => void) {
  const queue = (window as unknown as { launchQueue?: LaunchQueue }).launchQueue;
  queue?.setConsumer(async (params) => {
    // Each on its own: one that has gone, or may not be read, took every
    // other opened with it, and nothing was said.
    const files: File[] = [];
    const gone: string[] = [];
    for (const h of params.files ?? []) {
      try {
        const file = await h.getFile();
        if ("createWritable" in h) cameBy(file, h as FileHandle);
        files.push(file);
      } catch {
        gone.push(h.name || "a file");
      }
    }
    if (files.length > 0) take(files);
    if (gone.length > 0) lost(gone);
  });
}

type LaunchQueue = {
  setConsumer(consumer: (params: { files?: { name?: string; getFile(): Promise<File> }[] }) => void): void;
};

/** Whether the host the page came from can be reached now: asked in a
 * way the service worker leaves alone, which would answer with a kept copy. */
export async function hostAnswers(): Promise<boolean> {
  try {
    await fetch(new URL("manifest.webmanifest", document.baseURI), {
      method: "HEAD",
      cache: "no-store",
      signal: AbortSignal.timeout(4000),
    });
    return true;
  } catch {
    return false;
  }
}
