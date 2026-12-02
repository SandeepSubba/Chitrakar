import { defaultClientConditions, defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import { readFileSync, readdirSync, writeFileSync, existsSync, mkdirSync, renameSync } from "node:fs";
import { createHash } from "node:crypto";
import type { Plugin } from "vite";

/** The app's version, from the one place it is written, for the About
 * window. */
const { version } = JSON.parse(readFileSync("./package.json", "utf8"));

/** The two headers that make the page cross-origin isolated, which is
 * what lets the develop worker's threaded engine share its memory
 * (`src/developer.ts`). The shell sends them too (tauri.conf.json), and
 * the service worker adds them where a host does not. */
const ISOLATION = {
  "Cross-Origin-Opener-Policy": "same-origin",
  "Cross-Origin-Embedder-Policy": "require-corp",
};

/** The threaded engine's folder in a build, named by what is in it: its
 * files keep their names from build to build (a bundler must not rename
 * them), and a page of the last build still open after an update had its
 * raw files developed by the new build's engine, fetched under the same
 * name. In a folder of its own name, each build's page asks for its own
 * engine, and the service worker keeps it as it keeps assets/. */
function threadsFolder(): string {
  const at = "public/wasm-threads";
  if (!existsSync(at)) return "wasm-threads";
  const hash = createHash("sha256");
  const walk = (dir: string) => {
    for (const e of readdirSync(dir, { withFileTypes: true }).sort((a, b) => a.name.localeCompare(b.name))) {
      if (e.isDirectory()) walk(`${dir}/${e.name}`);
      else {
        hash.update(`${dir}/${e.name}`);
        hash.update(readFileSync(`${dir}/${e.name}`));
      }
    }
  };
  walk(at);
  return `wasm-threads/${hash.digest("hex").slice(0, 12)}`;
}

/** Where the develop worker finds the threaded engine: beside the page
 * while developing, and in its own named folder in a build, which is
 * moved there once the build is written. */
function threadsPlace(): Plugin {
  let out = "dist";
  let folder = "wasm-threads";
  return {
    name: "chitrakar-threads-place",
    config(_, env) {
      folder = env.command === "build" ? threadsFolder() : "wasm-threads";
      return { define: { __THREADS__: JSON.stringify(folder) } };
    },
    configResolved(config) {
      out = config.build.outDir;
    },
    closeBundle: {
      order: "pre",
      handler() {
        const from = `${out}/wasm-threads`;
        if (folder === "wasm-threads" || !existsSync(from)) return;
        const to = `${out}/${folder}`;
        mkdirSync(to, { recursive: true });
        for (const name of readdirSync(from)) {
          if (`wasm-threads/${name}` === folder) continue;
          renameSync(`${from}/${name}`, `${to}/${name}`);
        }
      },
    },
  };
}

/** Every file the build put in assets/, listed beside it for the service
 * worker (`public/sw.js`): kept files of this build are never pruned,
 * whether or not this visit loaded them. A list made from what the page
 * loaded lost the raw reader, the PDF reader and the workers, which
 * load later or from a worker, and they failed offline. */
function listAssets(): Plugin {
  let out = "dist";
  return {
    name: "chitrakar-list-assets",
    apply: "build",
    configResolved(config) {
      out = config.build.outDir;
    },
    closeBundle() {
      const dir = `${out}/assets`;
      if (!existsSync(dir)) return;
      // And the threaded engine a raw file is developed with, which is
      // served as it is rather than bundled: left off the list, offline
      // a raw developed on one thread, seven times slower, and nothing
      // said why.
      const threads: string[] = [];
      const walk = (sub: string) => {
        const at = `${out}/${sub}`;
        if (!existsSync(at)) return;
        for (const e of readdirSync(at, { withFileTypes: true })) {
          if (e.isDirectory()) walk(`${sub}/${e.name}`);
          else if (/\.(js|wasm)$/.test(e.name)) threads.push(`${sub}/${e.name}`);
        }
      };
      walk("wasm-threads");
      writeFileSync(
        `${out}/build-assets.json`,
        JSON.stringify([...readdirSync(dir).map((f) => `assets/${f}`), ...threads]),
      );
    },
  };
}

export default defineConfig({
  plugins: [react(), threadsPlace(), listAssets()],
  define: { __APP_VERSION__: JSON.stringify(version) },
  // Tauri dev server contract: fixed port, fail rather than drift.
  server: {
    port: 5173,
    strictPort: true,
    headers: ISOLATION,
  },
  preview: { headers: ISOLATION },
  // Relative asset paths so the bundle works from Tauri's frontendDist.
  base: "./",
  clearScreen: false,
  // The raw reader's worker loads its module with a dynamic import, which
  // a worker bundled as a classic script cannot do.
  worker: { format: "es" },
  // onnxruntime-web (the subject model's runtime) as its separate files
  // rather than one bundle: it starts its threads by spawning its own
  // script, and bundled into the worker that script would be the worker.
  resolve: { conditions: ["onnxruntime-web-use-extern-wasm", ...defaultClientConditions] },
});
