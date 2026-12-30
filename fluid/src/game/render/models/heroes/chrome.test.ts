/**
 * The chrome kinds' shape tests: the skeleton and the arm's case.
 */

import { describe, expect, it } from "vitest";

import { FLAG, type V3 } from "../../geometry";
import { frameAt } from "../../kit";
import {
  GLOWING,
  boxOfParts,
  closestOnTriangle,
  cross,
  dot,
  expectBox,
  inked,
  partsOf,
  sub,
  toLocal,
  type Part,
} from "../../modelChecks";
import { GLASS_EDGE } from "../curios/finds";
import {
  ARM_POSE,
  CASE,
  CHROME_JOINT,
  IVORY,
  SKULL,
  TRUNK_PISTONS,
} from "./chrome";

const AT = frameAt([0, 0, 0], 0);
/** A part's points as `[a, d, h]`. */
const local = (p: Part): V3[] => p.points.map((q) => toLocal(AT, q));
const triangles = (parts: readonly Part[]) =>
  parts.reduce((n, p) => n + p.points.length / 3, 0);
const lit = (parts: readonly Part[]) =>
  parts.filter((p) => GLOWING.includes(p.flag));
const middle = (pts: readonly V3[], i: 0 | 1 | 2) =>
  pts.reduce((n, q) => n + q[i], 0) / pts.length;

/**
 * The arm in the case, its parts as `[a, d, h]`: everything drawn after the
 * pin it stands on, the last round part that rises from the case's floor.
 */
function armParts(): V3[][] {
  const parts = partsOf("arm-case").map(local);
  const pin = parts.findLastIndex(
    (pts) =>
      pts.length > 0 &&
      Math.abs(Math.min(...pts.map((q) => q[2])) - CASE.glass.foot) < 1e-4 &&
      Math.max(...pts.map((q) => Math.hypot(q[0], q[1]))) < 0.01,
  );
  expect(pin).toBeGreaterThan(0);
  return parts.slice(pin + 1).filter((pts) => pts.length > 0);
}

/** A part's triangles. */
const facesOf = (pts: readonly V3[]) =>
  Array.from(
    { length: pts.length / 3 },
    (_, i) => pts.slice(3 * i, 3 * i + 3) as [V3, V3, V3],
  );

/** Where the way from `p` to `q` crosses a triangle, 0 at `p`, or null. */
function crossing(p: V3, q: V3, [a, b, c]: [V3, V3, V3]): number | null {
  const [e, f, way] = [sub(b, a), sub(c, a), sub(q, p)];
  const n = cross(way, f);
  const det = dot(e, n);
  if (Math.abs(det) < 1e-12) return null;
  const from = sub(p, a);
  const u = dot(from, n) / det;
  const m = cross(from, e);
  const v = dot(way, m) / det;
  const t = dot(f, m) / det;
  return u >= 0 && v >= 0 && u + v <= 1 && t >= 0 && t <= 1 ? t : null;
}

describe("the chrome heroes", () => {
  it("stand on the floor in their envelopes", () => {
    // Mutation caught: one kind built with the other's size.
    expectBox(boxOfParts(partsOf("steel-skeleton")), [0.8, 0.5], [0, 1.85]);
    expectBox(boxOfParts(partsOf("arm-case")), [0.5, 0.5], [0, 1.75]);
  });

  it("keep to their triangles", () => {
    // Mutation caught: a bar with twice its sides, or a limb left out.
    const skeleton = triangles(partsOf("steel-skeleton"));
    expect(skeleton).toBeLessThan(4000);
    expect(skeleton).toBeGreaterThan(3500);
    const arm = triangles(partsOf("arm-case"));
    expect(arm).toBeLessThan(2500);
    expect(arm).toBeGreaterThan(1000);
  });

  it("light nothing on the skeleton but two red eyes, deep in their sockets", () => {
    // Mutation caught: an eye in front of the face, or a third light.
    const parts = partsOf("steel-skeleton");
    const eyes = lit(parts);
    expect(eyes).toHaveLength(2);
    expect(eyes.map((e) => e.flag)).toEqual([FLAG.blink, FLAG.blink]);
    const shell = parts.filter((p) => !eyes.includes(p)).flatMap(local);
    for (const eye of eyes.map(local)) {
      const [a, h] = [middle(eye, 0), middle(eye, 2)];
      const front = Math.max(...eye.map((q) => q[1]));
      for (const sg of [-1, 1]) {
        const rim = shell.filter(
          (q) =>
            Math.abs(q[0] - a) < 0.02 &&
            sg * (q[2] - h) > 0.008 &&
            sg * (q[2] - h) < 0.03,
        );
        expect(Math.max(...rim.map((q) => q[1]))).toBeGreaterThan(
          front + 0.015,
        );
      }
    }
    const sides = eyes.map((e) => Math.sign(middle(local(e), 0)));
    expect(sides.sort()).toEqual([-1, 1]);
  });

  it("shut the way from one eye socket to the other with something dark", () => {
    // Mutation caught: the room seen through the head from the side.
    const dark = inked(partsOf("steel-skeleton"), CHROME_JOINT)
      .map(local)
      .flatMap(facesOf);
    // `[depth, height]` in the skull's centimetres, level and from below, as
    // a player close by looks up through the socket.
    for (const [d, h] of [
      [5.6, 12.8],
      [5.6, 14],
      [8.5, 12.45],
      [8.9, 12.6],
      [6.5, 15.2],
      [7.5, 13.2],
      [7.5, 17],
      [8.6, 14],
      [8.6, 17.8],
      [9.6, 14.5],
    ] as const)
      for (const rise of [0, 0.007]) {
        const [y, z] = [SKULL.d + d * SKULL.cm, SKULL.h + h * SKULL.cm];
        const shut = dark.some(
          (f) =>
            crossing([0.03, y, z - rise], [-0.03, y, z + rise], f) !== null,
        );
        expect(shut, `d ${d}, h ${h}, rise ${rise}`).toBe(true);
      }
  });

  it("show no light through a socket from where a player stands", () => {
    // Mutation caught: a dark box behind the sockets that ends too low or too
    // far in, so that a sight line passes over it and out of the skull's
    // back, whose faces are not drawn from within.
    const head = partsOf("steel-skeleton")
      .map(local)
      .flatMap(facesOf)
      .filter((f) => Math.max(...f.map((q) => q[2])) > SKULL.h - 0.05);
    // The socket's rim on the `+a` side, in the skull's centimetres.
    const rim: V3[] = [
      [1.5, 9, 14.4],
      [3.6, 9.3, 15.3],
      [6.6, 7.5, 16.3],
      [7.2, 6.2, 14.2],
      [5.9, 7.6, 12.7],
      [2.9, 8.9, 12.4],
      [1.4, 9.2, 13.2],
    ];
    const mid: V3 = [4, 8, 14];
    const spread = Array.from({ length: 12 }, (_, i) => (i + 0.5) / 12);
    const holes = rim.flatMap((p, i) => {
      const q = rim[(i + 1) % rim.length]!;
      return spread.flatMap((u) =>
        spread
          .filter((v) => u + v < 1)
          .map((v): V3 => {
            const at = (k: 0 | 1 | 2) =>
              (mid[k] + (p[k] - mid[k]) * u + (q[k] - mid[k]) * v) * SKULL.cm;
            return [at(0), SKULL.d + at(1), SKULL.h + at(2)];
          }),
      );
    });
    // Standing, and at the lowest of the two bobs.
    for (const eye of [1.6, 1.555, 1.528])
      for (const [a, d] of [
        [0.69, 0.4],
        [0.57, 0.67],
        [0.4, 0.8],
      ] as const) {
        const from: V3 = [a, d, eye];
        const open = holes.filter((hole) => {
          const to = from.map((v, k) => v + 2 * (hole[k]! - v)) as V3;
          // Only faces turned to the eye are drawn; `local` is mirrored, so
          // their normals point the way the eye looks.
          return !head.some(
            (f) =>
              dot(cross(sub(f[1], f[0]), sub(f[2], f[0])), sub(to, from)) > 0 &&
              crossing(from, to, f) !== null,
          );
        });
        expect(open, `${String(a)}, ${String(d)}, eye ${String(eye)}`).toEqual(
          [],
        );
      }
  });

  it("hold both ends of the trunk's pistons on or in another part", () => {
    // Mutation caught: a rod that ends in the air before the ball.
    const parts = partsOf("steel-skeleton").map(local);
    TRUNK_PISTONS.forEach(([p, q, r], i) => {
      const [from, to]: [V3, V3] = [[...p], [...q]];
      const long = Math.hypot(...sub(to, from));
      const off = (x: V3) => {
        const t = dot(sub(x, from), sub(to, from)) / (long * long);
        const near = from.map(
          (v, k) => v + Math.min(1, Math.max(0, t)) * ((to[k] ?? 0) - v),
        ) as V3;
        return Math.hypot(...sub(x, near));
      };
      const others = parts
        .filter((pts) => pts.some((x) => off(x) > 1.1 * r))
        .flatMap(facesOf);
      for (const [end, start, thick] of [
        [from, to, r],
        [to, from, r / 2],
      ] as const) {
        const held = others.some((f) => {
          const near = Math.hypot(...sub(closestOnTriangle(end, ...f), end));
          const t = crossing(end, start, f);
          return near < thick || (t !== null && t * long < 0.04);
        });
        expect(held, `piston ${i}, h ${end[2]}`).toBe(true);
      }
    });
  });

  it("keep the thigh's rear piston clear of the bar beside it", () => {
    // Mutation caught: two faces that look the same way 2 mm apart, which
    // flicker from across a hall.
    const thigh = partsOf("steel-skeleton")
      .map(local)
      .filter((pts) => {
        const hs = pts.map((q) => q[2]);
        return (
          pts.length > 0 &&
          middle(pts, 0) > 0.05 &&
          middle(pts, 0) < 0.2 &&
          Math.min(...hs) > 0.5 &&
          Math.max(...hs) < 0.95
        );
      })
      .flatMap((pts, part) =>
        facesOf(pts).map((f) => {
          const n = cross(sub(f[1], f[0]), sub(f[2], f[0]));
          const long = Math.hypot(...n) || 1;
          return { part, f, n: n.map((v) => v / long) as unknown as V3 };
        }),
      );
    expect(thigh.length).toBeGreaterThan(30);
    // Points spread over a face, as shares of the way along two of its sides.
    const steps = Array.from({ length: 13 }, (_, i) => i / 12);
    const GRID = steps.flatMap((i) =>
      steps.filter((j) => i + j <= 1).map((j) => [i, j] as const),
    );
    let nearest = Infinity;
    for (const x of thigh)
      for (const y of thigh) {
        if (x.part === y.part || dot(x.n, y.n) < 0.99) continue;
        const [a, b, c] = x.f;
        for (const [i, j] of GRID) {
          const q = ([0, 1, 2] as const).map(
            (v) => a[v] + (b[v] - a[v]) * i + (c[v] - a[v]) * j,
          ) as unknown as V3;
          const gap = sub(q, closestOnTriangle(q, ...y.f));
          const far = Math.hypot(...gap);
          if (far < 1e-6 || Math.abs(dot(gap, y.n)) < 0.98 * far) continue;
          nearest = Math.min(nearest, far);
        }
      }
    // It is 8.2 mm; with either end 3 mm nearer it is 5.5 mm or less.
    expect(nearest).toBeGreaterThan(0.007);
  });

  it("bare two rows of eight teeth with gaps between them", () => {
    // Mutation caught: a row missing, or teeth so wide they run together.
    const teeth = inked(partsOf("steel-skeleton"), IVORY).map(local);
    expect(teeth).toHaveLength(16);
    const split = middle(teeth.flat(), 2);
    for (const upper of [true, false]) {
      const row = teeth
        .filter((t) => middle(t, 2) > split === upper)
        .map((t) => t.map((q) => q[0]))
        .map((as) => [Math.min(...as), Math.max(...as)] as const)
        .sort((p, q) => p[0] - q[0]);
      expect(row).toHaveLength(8);
      row.slice(1).forEach(([left], i) => {
        expect(left - (row[i]?.[1] ?? NaN)).toBeGreaterThan(0.0005);
      });
    }
  });

  it("keep the arm inside its glass, lit by steady lights only", () => {
    // Mutation caught: a finger or a torn cable through the glass, the
    // floor or the lid.
    const parts = partsOf("arm-case");
    const bars = inked(parts, GLASS_EDGE, "box").flatMap(local);
    const glass = Math.min(...bars.map((q) => Math.hypot(q[0], q[1])));
    const arm = armParts();
    expect(arm.length).toBeGreaterThan(100);
    for (const q of arm.flat()) {
      expect(Math.hypot(q[0], q[1])).toBeLessThan(glass - 0.01);
      expect(q[2]).toBeGreaterThan(CASE.glass.foot + 0.01);
      expect(q[2]).toBeLessThan(CASE.glass.head - 0.01);
    }
    expect(new Set(lit(parts).map((p) => p.flag))).toEqual(
      new Set([FLAG.emissive]),
    );
  });

  it("stand the skeleton's own forearm in the case", () => {
    // Mutation caught: the case given an arm of its own.
    const key = (pts: readonly V3[]) =>
      pts.map((q) => q.map((v) => (v + 5).toFixed(4)).join()).join(" ");
    const own = new Set(partsOf("steel-skeleton").map((p) => key(local(p))));
    // From the cuff to the wrist: the torn end is below, the fingers above.
    const shared = armParts()
      .map((pts) => pts.map(([a, d, h]) => [a, d, h - CASE.elbow] satisfies V3))
      .filter((pts) => pts.every((q) => q[2] > 0.025 && q[2] < 0.2745));
    expect(shared.length).toBeGreaterThan(40);
    const missing = shared.filter(
      (pts) => !own.has(key(pts.map((q) => [...ARM_POSE(q)]))),
    );
    expect(missing).toEqual([]);
  });
});
