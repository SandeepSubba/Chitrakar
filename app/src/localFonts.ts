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
import { WasmSession } from "./engine";

/** One cut of a family: how it is named, and its bytes when asked for. */
export type LocalFace = {
  postscript: string;
  bold: boolean;
  italic: boolean;
  /** How far from the plain weight and width it is: the nearest is taken. */
  off: number;
  /** What sets it apart from the family's plain and bold: "Light",
   * "Condensed SemiBold"; nothing for those. */
  cut: string;
  read: () => Promise<Uint8Array>;
};
export type LocalFamily = {
  family: string;
  faces: LocalFace[];
  /** The weights and widths beside its plain and bold, each set as a family
   * of its own. */
  others?: LocalFamily[];
  /** How a page shows it: the family it is of, and which of its weights. */
  shown?: { family: string; weight: number };
};

type FontData = { family: string; fullName: string; postscriptName: string; style: string; blob(): Promise<Blob> };
const query = () => (window as unknown as { queryLocalFonts?: () => Promise<FontData[]> }).queryLocalFonts;

/** Whether there is a way to ask what the computer has. */
export const canListFonts = () => isTauri() || typeof query() === "function";

const HEAVIER = /\b(thin|hairline|extra ?light|ultra ?light|light|semi ?light|book|medium|semi ?bold|demi ?bold|demi|extra ?bold|ultra ?bold|heavy|black)\b/i;
const NARROW = /\b(condensed|narrow|compressed|expanded|extended|wide)\b/i;

/** What a style's name says of it. */
export function cutOf(style: string): { bold: boolean; italic: boolean; off: number; cut: string } {
  const italic = /italic|oblique|slanted|\bit\b/i.test(style);
  const weight = HEAVIER.exec(style)?.[1].toLowerCase().replace(/\s/g, "");
  const bold = /\bbold\b/i.test(style) && !weight;
  return {
    bold,
    italic,
    off: (weight ? (weight === "book" ? 1 : weight === "medium" ? 2 : 3) : 0) + (NARROW.test(style) ? 4 : 0),
    cut: cutName(style),
  };
}

/** A style's name without what every family has: "Extra Bold Italic" is
 * "ExtraBold", "Bold Oblique" nothing. */
export function cutName(style: string): string {
  const said = style
    .replace(/\b(italic|oblique|slanted|it|regular|normal|roman|plain)\b/gi, " ")
    .replace(/\b(extra|ultra|semi|demi) ?(bold|light|condensed|expanded|narrow|wide)\b/gi, (_, a: string, b: string) => {
      const big = (s: string) => s[0]!.toUpperCase() + s.slice(1).toLowerCase();
      return big(a) + big(b);
    })
    // (A width's bold is the bold of that width.)
    .replace(/\bbold\b/gi, " ")
    .replace(/\s+/g, " ")
    .trim();
  return said;
}

const WEIGHTS: [RegExp, number][] = [
  [/thin|hairline/i, 100],
  [/(extra|ultra) ?light/i, 200],
  [/light/i, 300],
  [/medium/i, 500],
  [/(semi|demi) ?bold|demi/i, 600],
  [/(extra|ultra) ?bold|heavy/i, 800],
  [/black/i, 900],
];
/** How heavy a cut of that name is. */
export const weightOf = (cut: string): number => WEIGHTS.find(([says]) => says.test(cut))?.[1] ?? 400;

/** What a weight and a width said in numbers are called. */
function cutSaid(weight: number, stretch: number): string {
  const widths = ["", "UltraCondensed", "ExtraCondensed", "Condensed", "SemiCondensed", "", "SemiExpanded", "Expanded", "ExtraExpanded", "UltraExpanded"];
  const heavy: Record<number, string> = { 100: "Thin", 200: "ExtraLight", 300: "Light", 500: "Medium", 600: "SemiBold", 800: "ExtraBold", 900: "Black" };
  const at = Math.round(weight / 100) * 100;
  return `${widths[stretch] ?? ""} ${heavy[at] ?? (at > 900 ? "Black" : "")}`.trim();
}

/** The families with the weights and widths `cutsOf` leaves out each a
 * family of its own beside them ("Inter Light"), with its italic, and the
 * family's bold for what is made bold in a light one. */
export function withOthers(families: LocalFamily[]): LocalFamily[] {
  return families.map((f) => {
    const own = new Set(cutsOf(f.faces).map((c) => c.face));
    const rest = f.faces.filter((face) => face.cut !== "" && !own.has(face));
    const byCut = new Map<string, LocalFace[]>();
    for (const face of rest) byCut.set(face.cut, [...(byCut.get(face.cut) ?? []), face]);
    // (The italic of a weight that is the family's own plain or bold is that
    // family's already.)
    const others = [...byCut]
      .filter(([, faces]) => faces.some((x) => !x.italic))
      .map(([cut, faces]): LocalFamily => {
        const weight = weightOf(cut);
        const bold = weight < 600 && !NARROW.test(cut) ? f.faces.filter((x) => x.bold && x.cut === "") : [];
        return {
          family: `${f.family} ${cut}`,
          faces: [...faces.map((x) => ({ ...x, bold: x.bold && weight === 400, off: 0 })), ...bold],
          shown: { family: f.family, weight },
        };
      })
      .sort((a, b) => a.shown!.weight - b.shown!.weight || a.family.localeCompare(b.family));
    return others.length > 0 ? { ...f, others } : f;
  });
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
          cut: f.weight === 700 && f.stretch === 5 ? "" : cutSaid(f.weight === 700 ? 400 : f.weight, f.stretch),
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
    return withOthers([...families].map(([family, faces]) => ({ family, faces }))).sort((a, b) =>
      a.family.localeCompare(b.family),
    );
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

/** A cut a variable font holds (`WasmSession.font_cuts`). */
export type FontCut = { name: string; weight: number; italic: boolean; plain: boolean; at: [string, number][] };

/** The cuts of a variable font; none of any other. */
export function fontCuts(bytes: Uint8Array): FontCut[] {
  try {
    return JSON.parse(WasmSession.font_cuts(bytes)) as FontCut[];
  } catch {
    return [];
  }
}

/** The one of them nearest to a weight, upright or not as asked, and by the
 * name asked for where one has it. */
export function nearestCut(cuts: FontCut[], weight: number, italic: boolean, named = ""): FontCut | undefined {
  const far = (c: FontCut) =>
    Math.abs(c.weight - weight) + (c.italic === italic ? 0 : 5000) + (named && cutName(c.name) === named ? -2000 : 0) + (c.plain ? 0 : 1000);
  return [...cuts].sort((a, b) => far(a) - far(b))[0];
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
