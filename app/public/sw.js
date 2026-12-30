// Chitrakar's service worker: the editor opens with no network, the
// way an app on a home screen is expected to.
//
// Two kinds of file, two rules. Everything under assets/ is named by
// its own contents, so a copy kept is right for as long as anything
// asks for that name: kept ones answer first. Everything else — the
// page itself, the manifest, the fonts — goes to the network first, so
// a new version arrives the moment there is one, and the kept copy
// answers only when the network does not.
//
// A page is not served by a worker on the visit that installed it, so
// what that first visit loaded never came through here. The page says
// what it loaded once the worker is in charge (see `offline.ts`), and
// those are kept then; kept files the page no longer loads go, so a
// cache does not grow by a build's worth on every update.

const CACHE = "chitrakar";

self.addEventListener("install", () => self.skipWaiting());
self.addEventListener("activate", (e) => e.waitUntil(self.clients.claim()));

const ours = (url) => new URL(url).origin === self.location.origin;

// Every file of ours goes out with the two headers that make the page
// cross-origin isolated, which is what lets it share memory between
// threads (the develop worker's engine, `developer.ts`). A host that
// sends them already (the dev server, the desktop shell) is not changed;
// a host that cannot (most that serve static files) gets them here, from
// the first visit the worker is in charge of.
const ISOLATION = {
  "Cross-Origin-Opener-Policy": "same-origin",
  "Cross-Origin-Embedder-Policy": "require-corp",
  "Cross-Origin-Resource-Policy": "same-origin",
};
function isolated(res) {
  if (!res || res.status === 0 || res.type === "opaque" || res.type === "opaqueredirect") return res;
  const headers = new Headers(res.headers);
  for (const [k, v] of Object.entries(ISOLATION)) headers.set(k, v);
  return new Response(res.body, { status: res.status, statusText: res.statusText, headers });
}
// And the threaded engine's folder of a build, named by its contents
// (vite.config.ts `threadsPlace`).
const named = (url) => /\/assets\/|\/wasm-threads\/[0-9a-f]{12}\//.test(new URL(url).pathname);

// A share from another app's share sheet arrives as a form posted here
// (`share_target` in the manifest), which no page can receive: the files
// are kept, and the page is opened to take them (`takeShared`).
const SHARED = "chitrakar-shared";
const sharing = (req) => req.method === "POST" && new URL(req.url).pathname.endsWith("/share-target");

async function share(req) {
  // Only a share the browser itself brings (the system's share sheet) or
  // one from this site: a form posted from any other site was taken as
  // the person's own share, and its file placed in their page. Told by
  // the post's Origin, which a worker is shown (Sec-Fetch-Site it is
  // not): another site's names that site.
  const from = req.headers.get("Origin");
  if (from && from !== "null" && from !== self.location.origin) {
    return Response.redirect(new URL("./", self.registration.scope).href, 303);
  }
  // A share the browser itself brings says Origin "null", or nothing —
  // and so does a form posted from another site's sandboxed frame, which
  // went through and had its file placed. Neither can be told from the
  // other here, so such a share is kept marked as unvouched, and the page
  // asks before it places it (`takeShared`). Marked on the files, not in
  // the address the page is opened at, which a page can write.
  const vouched = from === self.location.origin;
  const form = await req.formData();
  // A file that cannot be kept — the site's storage full of drafts — is
  // named to the page rather than failing the share: the put threw, and
  // the browser showed its own error page with the picture gone.
  const lost = [];
  let cache = null;
  try {
    cache = await caches.open(SHARED);
  } catch {
    cache = null;
  }
  // Each share's files under a name of its own, which the page is told:
  // a share whose page never took them was brought into the next one.
  const share = `${Date.now()}`;
  let i = 0;
  for (const f of form.getAll("files")) {
    if (typeof f === "string") continue;
    try {
      if (!cache) throw new Error("no cache");
      await cache.put(
        new URL(`./shared/${share}-${i++}`, self.registration.scope).href,
        new Response(f, {
          headers: { "Content-Type": f.type, "X-Name": encodeURIComponent(f.name), "X-Vouched": vouched ? "1" : "0" },
        }),
      );
    } catch {
      lost.push(f.name);
    }
  }
  const to = new URL(`./?shared=${share}`, self.registration.scope);
  if (lost.length > 0) to.searchParams.set("lost", lost.join("/"));
  return Response.redirect(to.href, 303);
}

/** What is kept of a request, whatever its headers: a host that says its
 * answers vary by them ("Vary: Origin", as many do for fonts) matched
 * nothing kept by address alone against what the page asks for, and the
 * editor opened blank offline with every file of it there. */
const keptOf = async (cache, req, how) => {
  const kept = await cache.match(req, { ...how, ignoreVary: true });
  // One kept by an earlier worker in a file's place is nothing kept.
  return kept && pageFor(req, kept) ? undefined : kept;
};

/** The last page whose build is kept whole: what opens offline, and on a
 * stalled connection, ahead of a newer page whose files could not all
 * be kept. */
const WHOLE = new URL("./__whole-page", self.registration.scope).href;
const keptPage = async (cache, req) =>
  (await keptOf(cache, WHOLE)) ??
  (await keptOf(cache, pageKey(req))) ??
  (await keptOf(cache, new URL("./", self.location.href).href));

/** Where a page is kept: under its address without a query. Kept under
 * its full address, the share's "?shared=1" was a page of its own that
 * nothing refreshed, and offline, after an update, it was the page that
 * answered — the last build's, whose scripts had gone: blank. */
const pageKey = (req) => {
  const u = new URL(req.url);
  u.search = "";
  u.hash = "";
  return u.href;
};

self.addEventListener("fetch", (e) => {
  const req = e.request;
  if (sharing(req) && ours(req.url)) {
    e.respondWith(share(req));
    return;
  }
  if (req.method !== "GET" || !ours(req.url)) return;
  e.respondWith(answer(req).then(isolated));
});

// A host that answers for a file it has lost with a page — "200 OK", its
// front page or a word that it is being mended, as many do — had that page
// kept as the editor's script, under a name that is never asked after
// again: blank from then on, the host long since well.
function pageFor(req, res) {
  const path = new URL(req.url ?? req, self.location.href).pathname;
  const file = /\.[a-z0-9]+$/i.exec(path);
  return file !== null && !/^\.html?$/i.test(file[0]) && /^\s*text\/html/i.test(res.headers.get("Content-Type") ?? "");
}

// Kept with when it was kept: a page prunes only what was kept before it
// was opened (see "message"), never what a newer build's page has kept.
async function keepIt(cache, req, res) {
  if (pageFor(req, res)) return;
  // What cannot be kept is still served: with the site's storage full
  // (drafts of large photographs fill it), a put that threw made the
  // answer itself fail, and the editor would not start even online.
  try {
    const headers = new Headers(res.headers);
    headers.set("X-Kept-At", String(Date.now()));
    await cache.put(req, new Response(await res.blob(), { status: res.status, statusText: res.statusText, headers }));
  } catch (err) {
    console.warn("not kept for offline use:", req.url ?? req, err);
  }
}

async function answer(req) {
  const cache = await caches.open(CACHE);
  if (named(req.url)) {
    const kept = await keptOf(cache, req);
    if (kept) return kept;
    const got = await fetch(req);
    if (got.ok) await keepIt(cache, req, got.clone());
    return got;
  }
  // What is kept answers if the network has not within a few seconds: a
  // connection that stalled rather than failed showed nothing for
  // minutes, where offline the kept page opened at once — and the page
  // itself alone was answered so, and came back without its faces. The
  // fetch goes on, and keeps what it brings for the next visit.
  // The page and its faces only: files that go in pairs (the threaded
  // engine's script and its WebAssembly, under names that do not change)
  // came one new and one kept on a slow link that was working, and did
  // not fit each other.
  const page = req.mode === "navigate";
  if (page || /\/fonts\//.test(new URL(req.url).pathname)) {
    const kept = page ? await keptPage(cache, req) : await keptOf(cache, req);
    if (kept) {
      const fresh = fromNetwork(cache, req);
      fresh.catch(() => {});
      const late = new Promise((done) => setTimeout(() => done(null), PAGE_WAIT_MS));
      const first = await Promise.race([fresh.catch(() => null), late]);
      return first ?? kept;
    }
  }
  return fromNetwork(cache, req);
}

/** How long a request waits on the network before its kept copy answers. */
const PAGE_WAIT_MS = 4000;

async function fromNetwork(cache, req) {
  try {
    const got = await fetch(req);
    if (got.ok) await keepIt(cache, req.mode === "navigate" ? pageKey(req) : req, got.clone());
    // A host that has no page at an address with a query in it — the
    // share's "?shared=1" — still has the page.
    if (!got.ok && req.mode === "navigate") {
      // A host that is down answers for none of its files: the page whose
      // files are all kept, as with no network. The newest page's were
      // asked of the host, and the editor was blank.
      if (got.status >= 500) {
        const whole = await keptPage(cache, req);
        if (whole) return whole;
      }
      const page = await keptOf(cache, new URL("./", self.location.href).href);
      if (page) return page;
    }
    return got;
  } catch (err) {
    // A navigation to the page under any query is the page.
    const kept =
      req.mode === "navigate" ? await keptPage(cache, req) : await keptOf(cache, req, { ignoreSearch: true });
    if (kept) return kept;
    throw err;
  }
}

self.addEventListener("message", (e) => {
  const urls = Array.isArray(e.data?.keep) ? e.data.keep.filter((u) => typeof u === "string" && ours(u)) : [];
  if (urls.length === 0) return;
  e.waitUntil(
    (async () => {
      const cache = await caches.open(CACHE);
      const wanted = new Set(urls.map((u) => new URL(u).href.split("#")[0]));
      // The build's own files stay whether or not this visit loaded them
      // (the readers load later, some from a worker); only a file no
      // longer in the build goes. Without the list, what was loaded.
      const build = Array.isArray(e.data?.build)
        ? new Set(e.data.build.filter((u) => typeof u === "string" && ours(u)).map((u) => new URL(u).href))
        : null;
      const stays = (url) => wanted.has(url) || (build !== null && build.size > 0 && build.has(url));
      // Only what was kept before this page was opened: a page of the
      // last build still open after an update pruned every file the new
      // build had kept, and the editor opened blank offline. A page that
      // does not say when it was opened (an older build's) prunes nothing.
      const since = typeof e.data?.since === "number" ? e.data.since : -Infinity;
      // And nothing while another window is open: it may be of the last
      // build, still asking for its readers by their old names, and a PDF
      // dropped on it after an update could not be opened, online or off.
      // Pruned on a later visit, with the window alone.
      const windows = await self.clients.matchAll({ type: "window" });
      const alone = windows.length <= 1;
      for (const url of wanted) {
        // A file named by its contents is right while it is kept. One
        // that is not (the threaded engine under wasm-threads/, which a
        // bundler must not rename) is asked after again, so an update's
        // copy replaces the last build's: kept once, offline the new page
        // drove the old build's engine. Asked "no-cache", so an unchanged
        // file costs a revalidation and not its megabytes.
        if (!named(url) || !(await keptOf(cache, url))) {
          try {
            const got = await fetch(url, { cache: "no-cache" });
            if (got.ok) await keepIt(cache, url, got);
          } catch {
            // Offline already: what is kept is what there is.
          }
        }
      }
      // Pruned only once this build is kept whole — its page script,
      // style and engine count whether or not this visit has loaded them
      // yet — and only then is its page the one offline opens with
      // (`WHOLE`). With the site's storage full, the new build's engine
      // could not be kept, the last build's was pruned all the same (and
      // deleting frees nothing until the browser gets round to it), and
      // offline the editor could not start at all; now the last build
      // opens, whole, until there is room for the new one.
      const essential = (url) => /\/assets\/(index-[^/]*\.(js|css)|chitrakar_engine_bg-[^/]*\.wasm)$/.test(new URL(url).pathname);
      let whole = true;
      for (const url of new Set([...wanted, ...(build ?? [])])) {
        if (!named(url) || (!wanted.has(url) && !essential(url))) continue;
        if (!(await keptOf(cache, url))) {
          whole = false;
          break;
        }
      }
      // And only the page of the build just checked: an older build's
      // window, still open, sends what it loaded, and asking for "./"
      // above brought the newer build's page — marked whole against the
      // older build's files, offline it opened blank. The page's own
      // scripts are what say which build it is.
      const page = await keptOf(cache, new URL("./", self.registration.scope).href);
      let checkedPage = false;
      if (whole && page) {
        const html = await page.clone().text();
        const scripts = [...html.matchAll(/["']([^"']*assets\/index-[^"']*\.js)["']/g)].map(
          (m) => new URL(m[1], self.registration.scope).href,
        );
        const checked = new Set([...wanted, ...(build ?? [])]);
        checkedPage = scripts.length > 0 && scripts.every((u) => checked.has(u));
      }
      if (checkedPage) await keepIt(cache, WHOLE, page);
      for (const req of alone ? await cache.keys() : []) {
        if (req.url === WHOLE) continue;
        // A page kept under an address with a query, by a build that
        // kept pages so, is no page anybody asks for now.
        if (!named(req.url) && new URL(req.url).search && !stays(req.url)) {
          await cache.delete(req);
          continue;
        }
        if (!whole || !named(req.url) || stays(req.url)) continue;
        const kept = Number((await keptOf(cache, req))?.headers.get("X-Kept-At") ?? 0);
        if (kept < since) await cache.delete(req);
      }
      e.source?.postMessage({ kept: wanted.size });
    })(),
  );
});
