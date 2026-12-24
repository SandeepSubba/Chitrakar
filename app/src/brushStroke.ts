/** What the vector Brush keeps of a stroke: a few anchors, their handles
 * and widths, whose curve stays by the line that was drawn. */

type Point = [number, number];
type Handles = [number, number, number, number];

export interface BrushPath {
  points: Point[];
  /** Each anchor's two handles, as offsets from it: in, then out. */
  handles: Handles[];
  widths: number[];
}

/** The anchors, handles and widths for a stroke drawn through `pts`, its
 * curve within `tol` of them. `near` is how far along the line its
 * direction at a point is read over: a hand's wobble, not its turns. */
export function brushPath(pts: Point[], widths: number[], tol: number, near: number): BrushPath {
  // Loosely first: the handles bend to what lies between.
  const at = keptAnchors(simplifyStroke(pts, tol * 3), widths);
  const handles = (kept: number[]): Handles[] => {
    const out = kept.map((): Handles => [0, 0, 0, 0]);
    const ways = kept.map((i) => directions(pts, i, near));
    for (let k = 0; k + 1 < kept.length; k++) {
      const [a, b] = [pts[kept[k]], pts[kept[k + 1]]];
      const long = Math.hypot(b[0] - a[0], b[1] - a[1]) / 3;
      // Two samples side by side have only the straight between them.
      if (kept[k + 1] - kept[k] < 2) continue;
      const [from, to] = [ways[k].out, ways[k + 1].into];
      out[k][2] = from[0] * long;
      out[k][3] = from[1] * long;
      out[k + 1][0] = -to[0] * long;
      out[k + 1][1] = -to[1] * long;
    }
    return out;
  };
  // Until every stretch of the curve is by the line: an anchor more where
  // what strays is furthest from the straight, which is where it turns, or
  // in its middle. Side by side, two samples are the line.
  const between = (lo: number, hi: number) => {
    let worst = tol / 2;
    let at = (lo + hi) >> 1;
    for (let i = lo + 1; i < hi; i++) {
      const d = pointToSegment(pts[i], pts[lo], pts[hi]);
      if (d > worst) {
        worst = d;
        at = i;
      }
    }
    return at;
  };
  let kept = at;
  let hs = handles(kept);
  for (let round = 0; round < 200; round++) {
    const next: number[] = [];
    for (let k = 0; k < kept.length; k++) {
      next.push(kept[k]);
      if (k + 1 === kept.length || kept[k + 1] - kept[k] < 2) continue;
      if (strays(pts, kept[k], kept[k + 1], hs[k], hs[k + 1], tol)) next.push(between(kept[k], kept[k + 1]));
    }
    if (next.length === kept.length) break;
    kept = next;
    hs = handles(kept);
  }
  return { points: kept.map((i) => pts[i]), handles: hs, widths: kept.map((i) => widths[i] ?? 1) };
}

/** The way a line goes into a point and out of it, as unit vectors: one
 * way where it runs through, two where it turns a corner. */
function directions(pts: Point[], i: number, near: number): { into: Point; out: Point } {
  const toward = (step: 1 | -1): Point | null => {
    let j = i;
    while (j + step >= 0 && j + step < pts.length) {
      j += step;
      const [dx, dy] = [pts[j][0] - pts[i][0], pts[j][1] - pts[i][1]];
      const d = Math.hypot(dx, dy);
      if (d >= near || ((j === 0 || j === pts.length - 1) && d > 1e-9)) return [(dx / d) * step, (dy / d) * step];
    }
    return null;
  };
  const before = toward(-1);
  const after = toward(1);
  if (!before || !after) {
    const one = before ?? after ?? [0, 0];
    return { into: one, out: one };
  }
  // More than a third of a right angle of turn within so short a way is a
  // corner, and is kept one.
  if (before[0] * after[0] + before[1] * after[1] < CORNER) return { into: before, out: after };
  const [x, y] = [before[0] + after[0], before[1] + after[1]];
  const d = Math.hypot(x, y);
  return { into: [x / d, y / d], out: [x / d, y / d] };
}
const CORNER = Math.cos(Math.PI / 6);

/** Whether the curve between two anchors leaves the line drawn between
 * them by more than `tol`, either way about. */
function strays(pts: Point[], lo: number, hi: number, from: Handles, to: Handles, tol: number): boolean {
  const [a, b] = [pts[lo], pts[hi]];
  const [c, d] = [
    [a[0] + from[2], a[1] + from[3]],
    [b[0] + to[0], b[1] + to[1]],
  ];
  const curve: Point[] = [];
  for (let s = 0; s <= 16; s++) {
    const t = s / 16;
    const u = 1 - t;
    const [w0, w1, w2, w3] = [u * u * u, 3 * u * u * t, 3 * u * t * t, t * t * t];
    curve.push([w0 * a[0] + w1 * c[0] + w2 * d[0] + w3 * b[0], w0 * a[1] + w1 * c[1] + w2 * d[1] + w3 * b[1]]);
  }
  const off = (p: Point, line: Point[], i0: number, i1: number) => {
    let least = Infinity;
    for (let i = i0; i < i1; i++) least = Math.min(least, pointToSegment(p, line[i], line[i + 1]));
    return least;
  };
  // Every sample of a long stretch asked of the curve, a few of the curve's
  // points asked of the samples.
  for (const p of curve) if (off(p, pts, lo, hi) > tol) return true;
  for (let i = lo + 1; i < hi; i++) if (off(pts[i], curve, 0, 16) > tol) return true;
  return false;
}

/** The anchors a stroke keeps, with the ones its pressure needs added
 * back: kept only where its line bends, a straight stroke pressed light,
 * heavy and light again was two anchors and a uniform line. Wherever a
 * width departs by more than a tenth from the straight run between the
 * kept anchors either side, the furthest is kept as well, until none
 * does. */
function keptAnchors(kept: number[], widths: number[]): number[] {
  if (widths.length === 0) return kept;
  const out: number[] = [];
  const between = (a: number, b: number) => {
    let worst = -1;
    let far = 0.1;
    for (let i = a + 1; i < b; i++) {
      const t = (i - a) / (b - a);
      const line = (widths[a] ?? 1) + ((widths[b] ?? 1) - (widths[a] ?? 1)) * t;
      const off = Math.abs((widths[i] ?? 1) - line);
      if (off > far) {
        far = off;
        worst = i;
      }
    }
    if (worst < 0) return;
    between(a, worst);
    out.push(worst);
    between(worst, b);
  };
  for (let k = 0; k < kept.length; k++) {
    if (k > 0) between(kept[k - 1], kept[k]);
    out.push(kept[k]);
  }
  return out;
}

/** Ramer-Douglas-Peucker, returning the *indices* it keeps so per-sample
 * data (the widths) can be carried along with the points. A raw stroke is
 * hundreds of points at screen resolution, which renders the same and
 * cannot be edited by hand; this keeps the shape within `tol` of what was
 * drawn and leaves a handful of anchors to grab afterwards. */
function simplifyStroke(pts: Point[], tol: number): number[] {
  if (pts.length < 3) return pts.map((_, i) => i);
  const keep = new Set([0, pts.length - 1]);
  const todo: Point[] = [[0, pts.length - 1]];
  while (todo.length > 0) {
    const [lo, hi] = todo.pop()!;
    let worst = 0;
    let at = lo;
    for (let i = lo + 1; i < hi; i++) {
      const d = pointToSegment(pts[i], pts[lo], pts[hi]);
      if (d > worst) {
        worst = d;
        at = i;
      }
    }
    if (worst <= tol) continue;
    keep.add(at);
    todo.push([lo, at], [at, hi]);
  }
  return [...keep].sort((a, b) => a - b);
}

function pointToSegment(p: Point, a: Point, b: Point): number {
  const [dx, dy] = [b[0] - a[0], b[1] - a[1]];
  const len2 = dx * dx + dy * dy;
  const t = len2 < 1e-9 ? 0 : Math.max(0, Math.min(1, ((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / len2));
  return Math.hypot(p[0] - (a[0] + t * dx), p[1] - (a[1] + t * dy));
}
