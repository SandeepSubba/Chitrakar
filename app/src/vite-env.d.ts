/// <reference types="vite/client" />

/** The version in package.json, put here by vite.config.ts. */
declare const __APP_VERSION__: string;
/** Where the threaded engine is, beside the page: its own folder, named
 * by what is in it, in a build (vite.config.ts `threadsPlace`). */
declare const __THREADS__: string;
