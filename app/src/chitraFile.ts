/**
 * A `.chitra` file of many photographs, put together and taken apart here
 * rather than in the engine.
 *
 * The file is a ZIP: a manifest and its fonts, and each picture and original
 * whole beside them. The engine makes it in one piece of its own memory, which
 * is four gigabytes for everything: a document of a dozen raw files had no
 * room left for a copy of itself, and Save stopped the engine every time. So a
 * large one is had from it as a draft is — the document without its pictures
 * (`save_skeleton`), then each picture on its own (`draft_part`) — and joined
 * into the same file outside. Opened, it is taken apart the same way, and the
 * pictures given back one at a time.
 */

/** Documents heavier than this, in bytes of pixels and originals, are saved in
 * parts, and files larger than this opened so. */
export const HEAVY = 600_000_000;

/** What the engine is asked for: `WasmSession`'s own. */
type Parted = {
  save_skeleton(): Uint8Array;
  draft_parts(): string;
  draft_part(name: string): Uint8Array;
};

const LOCAL = 0x04034b50;
const CENTRAL = 0x02014b50;
const END = 0x06054b50;
/** The most a plain ZIP says of its own sizes. */
const MOST = 0xffff_0000;

/** The checksum a ZIP keeps of each entry, eight bytes at a step: a byte at a
 * time, a gigabyte of photographs took ten seconds. */
const TABLES = (() => {
  const t = Array.from({ length: 8 }, () => new Uint32Array(256));
  for (let i = 0; i < 256; i++) {
    let c = i;
    for (let k = 0; k < 8; k++) c = c & 1 ? (c >>> 1) ^ 0xedb88320 : c >>> 1;
    t[0][i] = c;
  }
  for (let i = 0; i < 256; i++) {
    for (let k = 1; k < 8; k++) t[k][i] = (t[k - 1][i] >>> 8) ^ t[0][t[k - 1][i] & 255];
  }
  return t;
})();
export function crc32(b: Uint8Array): number {
  const [t0, t1, t2, t3, t4, t5, t6, t7] = TABLES;
  let c = -1;
  let i = 0;
  for (const end = b.length - 7; i < end; i += 8) {
    c ^= b[i] | (b[i + 1] << 8) | (b[i + 2] << 16) | (b[i + 3] << 24);
    c =
      t7[c & 255] ^
      t6[(c >>> 8) & 255] ^
      t5[(c >>> 16) & 255] ^
      t4[c >>> 24] ^
      t3[b[i + 4]] ^
      t2[b[i + 5]] ^
      t1[b[i + 6]] ^
      t0[b[i + 7]];
  }
  for (; i < b.length; i++) c = (c >>> 8) ^ t0[(c ^ b[i]) & 255];
  return ~c >>> 0;
}

type Entry = {
  /** Its record in the directory, whole. */
  record: Uint8Array;
  name: string;
  method: number;
  /** Where it starts, and where what it holds does and ends. */
  at: number;
  from: number;
  to: number;
};

const view = (b: Uint8Array) => new DataView(b.buffer, b.byteOffset, b.byteLength);

/** A ZIP's entries, or null for one this does not read: one that says its
 * sizes the long way, or anything out of its place. */
function entriesOf(b: Uint8Array): Entry[] | null {
  const v = view(b);
  let end = -1;
  for (let i = b.length - 22; i >= 0 && i > b.length - 22 - 65536; i--) {
    if (v.getUint32(i, true) === END && i + 22 + v.getUint16(i + 20, true) === b.length) {
      end = i;
      break;
    }
  }
  if (end < 0) return null;
  const count = v.getUint16(end + 10, true);
  let at = v.getUint32(end + 16, true);
  if (at === 0xffffffff || count === 0xffff) return null;
  const out: Entry[] = [];
  const words = new TextDecoder();
  for (let k = 0; k < count; k++) {
    if (at + 46 > end || v.getUint32(at, true) !== CENTRAL) return null;
    const flags = v.getUint16(at + 8, true);
    const [packed, size] = [v.getUint32(at + 20, true), v.getUint32(at + 24, true)];
    const [n, x, c] = [v.getUint16(at + 28, true), v.getUint16(at + 30, true), v.getUint16(at + 32, true)];
    const start = v.getUint32(at + 42, true);
    const whole = at + 46 + n + x + c;
    // (Encrypted, sized after what it holds, or sized the long way.)
    if (flags & 0x9 || packed === 0xffffffff || size === 0xffffffff || whole > end) return null;
    if (start + 30 > end || v.getUint32(start, true) !== LOCAL) return null;
    const from = start + 30 + v.getUint16(start + 26, true) + v.getUint16(start + 28, true);
    if (from + packed > end) return null;
    out.push({
      record: b.subarray(at, whole),
      name: words.decode(b.subarray(at + 46, at + 46 + n)),
      method: v.getUint16(at + 10, true),
      at: start,
      from,
      to: from + packed,
    });
    at = whole;
  }
  return out;
}

/** The end of a ZIP of `count` entries, whose directory is `size` long at
 * `at`. */
function ending(count: number, size: number, at: number): Uint8Array {
  const end = new Uint8Array(22);
  const v = view(end);
  v.setUint32(0, END, true);
  v.setUint16(8, count, true);
  v.setUint16(10, count, true);
  v.setUint32(12, size, true);
  v.setUint32(16, at, true);
  return end;
}

const isPart = (name: string) => /^(resources|originals)\//.test(name);
const lengthOf = (pieces: Uint8Array[]) => pieces.reduce((n, p) => n + p.length, 0);

/** A document's file, in the pieces it is made of, one after another. */
export function fileInPieces(session: Parted): Uint8Array[] {
  const skeleton = session.save_skeleton();
  const kept = entriesOf(skeleton);
  if (!kept) throw new Error("the document could not be put into a file");
  const start = Math.min(...kept.map((e) => e.record.byteOffset)) - skeleton.byteOffset;
  const pieces: Uint8Array[] = [skeleton.subarray(0, start)];
  const directory = kept.map((e) => e.record);
  let at = start;
  const words = new TextEncoder();
  for (const name of JSON.parse(session.draft_parts()) as string[]) {
    const bytes = session.draft_part(name);
    const said = words.encode(name);
    const crc = crc32(bytes);
    const local = new Uint8Array(30 + said.length);
    const l = view(local);
    l.setUint32(0, LOCAL, true);
    l.setUint16(4, 20, true);
    l.setUint16(12, 0x21, true); // the first day there is
    l.setUint32(14, crc, true);
    l.setUint32(18, bytes.length, true);
    l.setUint32(22, bytes.length, true);
    l.setUint16(26, said.length, true);
    local.set(said, 30);
    const record = new Uint8Array(46 + said.length);
    const r = view(record);
    r.setUint32(0, CENTRAL, true);
    r.setUint16(4, 20, true);
    r.setUint16(6, 20, true);
    r.setUint16(14, 0x21, true);
    r.setUint32(16, crc, true);
    r.setUint32(20, bytes.length, true);
    r.setUint32(24, bytes.length, true);
    r.setUint16(28, said.length, true);
    r.setUint32(42, at, true);
    record.set(said, 46);
    pieces.push(local, bytes);
    directory.push(record);
    at += local.length + bytes.length;
    if (at > MOST) throw new Error("it comes to more than the 4 GB one file holds: take some pictures out, or save them as two documents");
  }
  pieces.push(...directory, ending(directory.length, lengthOf(directory), at));
  return pieces;
}

/** Pieces as one array, for whoever can only take that. */
export function joined(pieces: Uint8Array[]): Uint8Array {
  const out = new Uint8Array(lengthOf(pieces));
  let at = 0;
  for (const p of pieces) {
    out.set(p, at);
    at += p.length;
  }
  return out;
}

/** A file as its document without the pictures, and each picture and original
 * by its name: what a draft is opened from. Null for one that has to be opened
 * whole. The originals first, which are smaller and have no other way back:
 * a picture there is no room to draw is kept as it is and drawn as nothing. */
export function apart(file: Uint8Array): { skeleton: Uint8Array; parts: Map<string, Uint8Array> } | null {
  const entries = entriesOf(file);
  if (!entries) return null;
  const parts = new Map<string, Uint8Array>();
  const pieces: Uint8Array[] = [];
  const directory: Uint8Array[] = [];
  let at = 0;
  const last = (e: Entry) => (e.name.startsWith("originals/") ? 0 : 1);
  for (const e of [...entries].sort((a, b) => last(a) - last(b))) {
    if (isPart(e.name)) {
      if (e.method !== 0) return null;
      parts.set(e.name, file.subarray(e.from, e.to));
      continue;
    }
    const piece = file.subarray(e.at, e.to);
    const record = e.record.slice();
    view(record).setUint32(42, at, true);
    pieces.push(piece);
    directory.push(record);
    at += piece.length;
  }
  pieces.push(...directory, ending(directory.length, lengthOf(directory), at));
  return { skeleton: joined(pieces), parts };
}
