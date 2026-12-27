// Unit tests for `src/chitraFile.ts` — a large document's file joined and
// taken apart on the page's side. Checked against the system's own `unzip`
// where there is one.
//
//   node e2e/chitraFile.test.mjs
import { build } from "esbuild";
import { execFileSync } from "node:child_process";
import { mkdirSync, unlinkSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { crc32 as zlibCrc, deflateRawSync } from "node:zlib";

const here = dirname(fileURLToPath(import.meta.url));
mkdirSync(join(here, "out"), { recursive: true });
const tmp = join(here, "out", "chitraFile.generated.mjs");
await build({ entryPoints: [join(here, "..", "src", "chitraFile.ts")], bundle: true, format: "esm", outfile: tmp, logLevel: "silent" });
const { apart, apartIfHeavy, crc32, fileInPieces, joined } = await import("file://" + tmp);
unlinkSync(tmp);

let ran = 0;
const fails = [];
const check = (cond, msg) => {
  ran += 1;
  if (!cond) fails.push(msg);
};
const same = (a, b) => a.length === b.length && a.every((v, i) => v === b[i]);
let seed = 7;
const random = (n) => Uint8Array.from({ length: n }, () => ((seed = Math.imul(seed, 48271) & 0x7fffffff) >> 7) & 255);
check(crc32(new TextEncoder().encode("123456789")) === 0xcbf43926, "the checksum is a ZIP's");
if (zlibCrc) for (const n of [0, 1, 7, 8, 9, 1000]) {
  const b = random(n);
  check(crc32(b) === zlibCrc(b) >>> 0, `and of ${n} bytes`);
}

/** A ZIP as a tool writes one: a name, its bytes, deflated or not. */
const zipOf = (files) => {
  const [locals, central] = [[], []];
  let at = 0;
  for (const [name, bytes, packed] of files) {
    const body = packed ? deflateRawSync(bytes) : Buffer.from(bytes);
    const head = Buffer.alloc(30);
    head.writeUInt32LE(0x04034b50, 0);
    head.writeUInt16LE(packed ? 8 : 0, 8);
    head.writeUInt32LE(crc32(bytes), 14);
    head.writeUInt32LE(body.length, 18);
    head.writeUInt32LE(bytes.length, 22);
    head.writeUInt16LE(name.length, 26);
    const dir = Buffer.alloc(46);
    dir.writeUInt32LE(0x02014b50, 0);
    head.copy(dir, 8, 6, 30);
    dir.writeUInt32LE(at, 42);
    dir.writeUInt16LE(0, 30);
    locals.push(head, Buffer.from(name), body);
    central.push(dir, Buffer.from(name));
    at += 30 + name.length + body.length;
  }
  const c = Buffer.concat(central);
  const end = Buffer.alloc(22);
  end.writeUInt32LE(0x06054b50, 0);
  end.writeUInt16LE(files.length, 8);
  end.writeUInt16LE(files.length, 10);
  end.writeUInt32LE(c.length, 12);
  end.writeUInt32LE(at, 16);
  return new Uint8Array(Buffer.concat([...locals, c, end]));
};

const manifest = new TextEncoder().encode('{"a":1}'.repeat(50));
const font = random(300);
const pictures = { "resources/r1.png": random(1234), "originals/o1": random(77), "resources/r2.png": random(0) };
const session = {
  save_skeleton: () => zipOf([["manifest.json", manifest, true], ["fonts/0.ttf", font, false]]),
  draft_parts: () => JSON.stringify(Object.keys(pictures)),
  draft_part: (n) => pictures[n],
};
const file = joined(fileInPieces(session));
const back = apart(file);
check(back && [...back.parts.keys()].join() === "originals/o1,resources/r1.png,resources/r2.png", `each part by its name, originals first: ${back && [...back.parts.keys()]}`);
for (const [n, b] of Object.entries(pictures)) check(back && same(back.parts.get(n), b), `${n} is as it was`);
const again = back && apart(back.skeleton);
check(again && again.parts.size === 0 && same(back.skeleton.subarray(0, 4), [0x50, 0x4b, 3, 4]), "the rest is a file of its own");
try {
  const at = join(here, "out", "joined.zip");
  for (const [bytes, count] of [[file, 5], [back.skeleton, 2]]) {
    writeFileSync(at, bytes);
    const said = execFileSync("python3", ["-I", "-c", "import sys,zipfile;z=zipfile.ZipFile(sys.argv[1]);print(z.testzip(),len(z.namelist()))", at], { encoding: "utf8" });
    check(said.trim() === `None ${count}`, `another reader finds it sound: ${said.trim()}`);
  }
  unlinkSync(at);
} catch (e) {
  if (e.code !== "ENOENT") throw e;
}
// What is not read so is opened whole: cut short, a picture packed, none.
check(apart(file.subarray(0, file.length - 5)) === null, "a file cut short is not taken apart");
check(apart(zipOf([["manifest.json", manifest, true], ["resources/r.png", random(500), true]])) === null, "nor one whose pictures are packed");
check(apart(new Uint8Array(10)) === null, "nor what is no ZIP");

// A small file is opened in parts where its pictures and what is beside them
// come to more than there is sure to be room for.
{
  const head = (w, h) => {
    const b = Buffer.alloc(33);
    b.writeUInt32BE(w, 16);
    b.writeUInt32BE(h, 20);
    return b;
  };
  const shoot = (n) => zipOf([["manifest.json", manifest, true], ...Array.from({ length: n }, (_, i) => [`resources/r${i}.png`, head(6000, 4000), false])]);
  check(apartIfHeavy(shoot(4), 0) === null, "four photographs are opened whole");
  check(apartIfHeavy(shoot(4), 1.2e9)?.parts.size === 4, "and beside a dozen others in parts");
  check(apartIfHeavy(shoot(17), 0)?.parts.size === 17, "seventeen in parts in any case");
  check(apartIfHeavy(new Uint8Array(10), 4e9) === null, "what is no ZIP is not");
}

if (fails.length > 0) {
  for (const f of fails) console.error(`FAIL: ${f}`);
  process.exit(1);
}
console.log(`chitraFile: all ${ran} passed`);
