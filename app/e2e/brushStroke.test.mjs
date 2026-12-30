// Unit tests for `src/brushStroke.ts` — the anchors and handles the vector
// Brush keeps of a stroke. Pure arithmetic, asked without a browser.
//
//   node e2e/brushStroke.test.mjs
import { build } from "esbuild";
import { unlinkSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const tmp = join(here, "out", "brushStroke.generated.mjs");
await build({
  entryPoints: [join(here, "..", "src", "brushStroke.ts")],
  bundle: true,
  format: "esm",
  outfile: tmp,
  logLevel: "silent",
});
const { brushPath } = await import("file://" + tmp);
unlinkSync(tmp);

let ran = 0;
const fails = [];
const check = (cond, msg) => {
  ran += 1;
  if (!cond) fails.push(msg);
};

/** A line through `corners`, sampled every `step`. */
const drawn = (corners, step = 4) => {
  const out = [corners[0]];
  for (let i = 1; i < corners.length; i++) {
    const [a, b] = [corners[i - 1], corners[i]];
    const n = Math.max(1, Math.round(Math.hypot(b[0] - a[0], b[1] - a[1]) / step));
    for (let k = 1; k <= n; k++) out.push([a[0] + ((b[0] - a[0]) * k) / n, a[1] + ((b[1] - a[1]) * k) / n]);
  }
  return out;
};
const segment = (p, a, b) => {
  const [dx, dy] = [b[0] - a[0], b[1] - a[1]];
  const l = dx * dx + dy * dy;
  const t = l === 0 ? 0 : Math.max(0, Math.min(1, ((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / l));
  return Math.hypot(p[0] - a[0] - t * dx, p[1] - a[1] - t * dy);
};
/** The furthest the kept curve is from the line drawn. */
const furthest = (pts, path) => {
  let most = 0;
  for (let k = 0; k + 1 < path.points.length; k++) {
    const [a, b] = [path.points[k], path.points[k + 1]];
    const c = [a[0] + path.handles[k][2], a[1] + path.handles[k][3]];
    const d = [b[0] + path.handles[k + 1][0], b[1] + path.handles[k + 1][1]];
    for (let s = 0; s <= 40; s++) {
      const t = s / 40;
      const u = 1 - t;
      const p = [0, 1].map((i) => u * u * u * a[i] + 3 * u * u * t * c[i] + 3 * u * t * t * d[i] + t * t * t * b[i]);
      let least = Infinity;
      for (let i = 0; i + 1 < pts.length; i++) least = Math.min(least, segment(p, pts[i], pts[i + 1]));
      most = Math.max(most, least);
    }
  }
  return most;
};

const shapes = {
  "a right angle": drawn([[0, 0], [300, 0], [300, 300]]),
  "a square": drawn([[0, 0], [300, 0], [300, 300], [0, 300], [0, 0]]),
  "a tick": drawn([[0, 60], [50, 120], [220, 0]]),
  "a zigzag": drawn([[0, 0], [60, 120], [120, 0], [180, 120], [240, 0]]),
  "a line there and back": drawn([[0, 0], [200, 0], [0, 0]]),
};
for (const [name, pts] of Object.entries(shapes)) {
  const path = brushPath(pts, [], 2, 8);
  check(furthest(pts, path) <= 2.05, `${name} strays ${furthest(pts, path).toFixed(2)}`);
  check(path.points.length <= 14, `${name} is a handful of anchors (${path.points.length})`);
}
// A smooth curve keeps few anchors, and no corner in it.
{
  const circle = Array.from({ length: 200 }, (_, i) => [
    150 * Math.cos((i / 199) * 2 * Math.PI),
    150 * Math.sin((i / 199) * 2 * Math.PI),
  ]);
  const path = brushPath(circle, [], 2, 8);
  check(furthest(circle, path) <= 2.05, `a circle strays ${furthest(circle, path).toFixed(2)}`);
  check(path.points.length <= 24, `a circle is a few anchors (${path.points.length})`);
  for (let k = 1; k + 1 < path.points.length; k++) {
    const [ix, iy, ox, oy] = path.handles[k];
    const [i, o] = [Math.hypot(ix, iy), Math.hypot(ox, oy)];
    check(i > 0 && o > 0 && -(ix * ox + iy * oy) / (i * o) > 0.999, `a circle runs through anchor ${k}`);
  }
}
// Tight bends are bends, sampled close or far apart as a quick hand's are:
// a small circle, a wave's crests, a row of loops.
{
  const curves = {
    "a small circle": [(t) => [20 * Math.cos(t * 2 * Math.PI), 20 * Math.sin(t * 2 * Math.PI)], 1.3],
    "a wave": [(t) => [440 * t, 30 * Math.sin(t * 8 * Math.PI)], 2],
    loops: [(t) => [420 * t + 14 * Math.cos(t * 24 * Math.PI), 14 * Math.sin(t * 24 * Math.PI)], 2],
  };
  for (const [name, [f, most]] of Object.entries(curves)) {
    for (const gap of [3, 9]) {
      const fine = Array.from({ length: 6000 }, (_, i) => f(i / 5999));
      const pts = [fine[0]];
      for (const p of fine) if (Math.hypot(p[0] - pts.at(-1)[0], p[1] - pts.at(-1)[1]) >= gap) pts.push(p);
      const whole = pts.map((p) => p.map(Math.round));
      const path = brushPath(whole, [], 2, 9);
      const off = furthest(fine.filter((_, i) => i % 4 === 0), path);
      check(off <= most + (gap > 5 ? 0.9 : 0), `${name}, a sample each ${gap}: ${off.toFixed(2)} off the curve`);
      let kinks = 0;
      for (let k = 1; k + 1 < path.points.length; k++) {
        const [ix, iy, ox, oy] = path.handles[k];
        const [i, o] = [Math.hypot(ix, iy), Math.hypot(ox, oy)];
        if (!(i > 0 && o > 0 && -(ix * ox + iy * oy) / (i * o) > 0.99)) kinks++;
      }
      check(kinks <= path.points.length / 20, `${name}, a sample each ${gap}: ${kinks} corners of ${path.points.length}`);
    }
  }
}
// The widths come with the anchors, and pressure keeps one of its own.
{
  const pts = drawn([[0, 0], [400, 0]]);
  const widths = pts.map(([x]) => 1 - 0.8 * Math.abs(x / 200 - 1));
  const path = brushPath(pts, widths, 2, 8);
  check(path.widths.length === path.points.length, "a width to an anchor");
  check(Math.max(...path.widths) > 0.95, "and the press in the middle is kept");
}
// Random scribbles, jittered as a hand's are, stay by what was drawn.
let seed = 7;
const rand = () => (seed = (seed * 1103515245 + 12345) & 0x7fffffff) / 0x7fffffff;
for (let n = 0; n < 300; n++) {
  const corners = Array.from({ length: 2 + Math.floor(rand() * 7) }, () => [rand() * 400, rand() * 400]);
  // (Between two samples far apart the curve may round out as an arc does.)
  const gap = 3 + rand() * 20;
  const pts = drawn(corners, gap).map(([x, y]) => [x + rand() - 0.5, y + rand() - 0.5]);
  const path = brushPath(pts, pts.map(() => rand()), 2, 8);
  const off = furthest(pts, path);
  check(off <= Math.max(2.4, gap * 0.25) && path.handles.flat().every(Number.isFinite), `scribble ${n} strays ${off.toFixed(2)}`);
}
for (const pts of [[[5, 5]], [[5, 5], [5.01, 5]], [[5, 5], [5, 5], [5, 5]]]) {
  const path = brushPath(pts, [1], 2, 8);
  check(path.points.length >= 1 && path.handles.flat().every(Number.isFinite), "a dot is a dot");
}

if (fails.length > 0) {
  console.log(`brushStroke: ${fails.length} of ${ran} failed`);
  for (const f of fails.slice(0, 20)) console.log("  " + f);
  process.exit(1);
}
console.log(`brushStroke: all ${ran} passed`);
