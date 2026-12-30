/** The fonts this computer has, and those a person has added.
 *
 * A page is told of the first only where the browser has a way to ask
 * (Chrome and Edge, with the person's leave) and the desktop shell reads
 * them itself; elsewhere a font is added from its file, as ever. One used is
 * kept in IndexedDB, bytes and all, so that it is there on the next visit:
 * a font added was gone when the page was opened again, and had to be found
 * and added afresh for each piece of work. */

import { listSystemFonts, readSystemFont } from "./files";
import { isTauri } from "./nativeMenu";

/** One cut of a family: how it is named, and its bytes when asked for. */
export type LocalFace = {
  postscript: string;
  bold: boolean;
  italic: boolean;
  /** How far from the plain weight and width it is: the nearest is taken. */
  off: number;
  read: () => Promise<Uint8Array>;
};
export type LocalFamily = { family: string; faces: LocalFace[] };

type FontData = { family: string; fullName: string; postscriptName: string; style: string; blob(): Promise<Blob> };
const query = () => (window as unknown as { queryLocalFonts?: () => Promise<FontData[]> }).queryLocalFonts;

/** Whether there is a way to ask what the computer has. */
export const canListFonts = () => isTauri() || typeof query() === "function";

const HEAVIER = /\b(thin|hairline|extra ?light|ultra ?light|light|semi ?light|book|medium|semi ?bold|demi ?bold|demi|extra ?bold|ultra ?bold|heavy|black)\b/i;
const NARROW = /\b(condensed|narrow|compressed|expanded|extended|wide)\b/i;

/** What a style's name says of it. */
export function cutOf(style: string): { bold: boolean; italic: boolean; off: number } {
  const italic = /italic|oblique|slanted|\bit\b/i.test(style);
  const weight = HEAVIER.exec(style)?.[1].toLowerCase().replace(/\s/g, "");
  const bold = /\bbold\b/i.test(style) && !weight;
  return { bold, italic, off: (weight ? (weight === "book" ? 1 : weight === "medium" ? 2 : 3) : 0) + (NARROW.test(style) ? 4 : 0) };
}

let listed: Promise<LocalFamily[]> | null = null;
/** Every family the computer has, by name; asked once. Throws where the
 * person says no. */
export function localFamilies(): Promise<LocalFamily[]> {
  listed ??= (async () => {
    const families = new Map<string, LocalFace[]>();
    const add = (family: string, face: LocalFace) => {
      const faces = families.get(family);
      if (faces) faces.push(face);
      else families.set(family, [face]);
    };
    if (isTauri()) {
      for (const f of await listSystemFonts())
        add(f.family, {
          postscript: f.postscript,
          bold: f.weight >= 600 && f.weight <= 700,
          italic: f.italic,
          off: Math.abs(f.weight - (f.weight >= 600 && f.weight <= 700 ? 700 : 400)) / 100 + Math.abs(f.stretch - 5),
          read: () => readSystemFont(f.path),
        });
    } else {
      for (const f of await query()!.call(window))
        add(f.family, {
          postscript: f.postscriptName,
          ...cutOf(f.style),
          read: async () => new Uint8Array(await (await f.blob()).arrayBuffer()),
        });
    }
    return [...families]
      .map(([family, faces]) => ({ family, faces }))
      .sort((a, b) => a.family.localeCompare(b.family));
  })();
  listed.catch(() => (listed = null));
  return listed;
}

/** The four cuts the editor sets text in, of all a family has: plain, and
 * bold, italic and both where it has them. */
export function cutsOf(faces: LocalFace[]): { suffix: "" | " Bold" | " Italic" | " Bold Italic"; face: LocalFace }[] {
  const nearest = (bold: boolean, italic: boolean) =>
    faces.filter((f) => f.bold === bold && f.italic === italic).sort((a, b) => a.off - b.off)[0];
  const plain = nearest(false, false) ?? [...faces].sort((a, b) => a.off - b.off)[0];
  const out: { suffix: "" | " Bold" | " Italic" | " Bold Italic"; face: LocalFace }[] = plain ? [{ suffix: "", face: plain }] : [];
  for (const [suffix, bold, italic] of [
    [" Bold", true, false],
    [" Italic", false, true],
    [" Bold Italic", true, true],
  ] as const) {
    const face = nearest(bold, italic);
    if (face && face !== plain) out.push({ suffix, face });
  }
  return out;
}

const DB = "chitrakar-fonts";
const STORE = "faces";
/** No more than this is kept, the first added going first. */
const MOST = 200 << 20;
type Kept = { name: string; bytes: Uint8Array; at: number };

function open(): Promise<IDBDatabase | null> {
  return new Promise((resolve) => {
    try {
      const req = indexedDB.open(DB, 1);
      req.onupgradeneeded = () => req.result.createObjectStore(STORE, { keyPath: "name" });
      req.onsuccess = () => resolve(req.result);
      req.onerror = () => resolve(null);
    } catch {
      resolve(null);
    }
  });
}

/** Every face kept, the first added first. Nothing where there is no
 * storage to keep it in. */
export async function keptFaces(): Promise<Kept[]> {
  const db = await open();
  if (!db) return [];
  return new Promise((resolve) => {
    const req = db.transaction(STORE).objectStore(STORE).getAll();
    req.onsuccess = () => {
      db.close();
      resolve((req.result as Kept[]).filter((f) => typeof f?.name === "string" && f.bytes instanceof Uint8Array).sort((a, b) => a.at - b.at));
    };
    req.onerror = () => {
      db.close();
      resolve([]);
    };
  });
}

/** The names of those kept, without reading the faces themselves. */
export async function keptNames(): Promise<string[]> {
  const db = await open();
  if (!db) return [];
  return new Promise((resolve) => {
    const req = db.transaction(STORE).objectStore(STORE).getAllKeys();
    req.onsuccess = () => {
      db.close();
      resolve((req.result as unknown[]).filter((n): n is string => typeof n === "string").sort((a, b) => a.localeCompare(b)));
    };
    req.onerror = () => {
      db.close();
      resolve([]);
    };
  });
}

/** Keep these for the next visit, making room for them. */
export async function keepFaces(faces: { name: string; bytes: Uint8Array }[]): Promise<void> {
  const had = await keptFaces();
  const db = await open();
  if (!db) return;
  await new Promise<void>((resolve) => {
    const tx = db.transaction(STORE, "readwrite");
    const store = tx.objectStore(STORE);
    let room = MOST - faces.reduce((n, f) => n + f.bytes.length, 0);
    for (const f of had.reverse()) {
      if (faces.some((n) => n.name === f.name)) continue;
      room -= f.bytes.length;
      if (room < 0) store.delete(f.name);
    }
    faces.forEach((f, i) => store.put({ ...f, at: Date.now() + i }));
    tx.oncomplete = tx.onerror = tx.onabort = () => resolve();
  });
  db.close();
}

/** Let these go. */
export async function forgetFaces(names: string[]): Promise<void> {
  const db = await open();
  if (!db) return;
  await new Promise<void>((resolve) => {
    const tx = db.transaction(STORE, "readwrite");
    for (const n of names) tx.objectStore(STORE).delete(n);
    tx.oncomplete = tx.onerror = tx.onabort = () => resolve();
  });
  db.close();
}
