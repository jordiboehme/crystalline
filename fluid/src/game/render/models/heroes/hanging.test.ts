/**
 * The hanging figure's shape test: it spans its lift to its top, hangs from
 * the ceiling alone, and has one yellow eye, which is its lowest light.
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
  looseParts,
  partsOf,
  sub,
  toLocal,
  type Part,
} from "../../modelChecks";

const TOP = 8.95;
const PARTS = partsOf("hanging-eye");
const EYES = PARTS.filter((p) => p.flag >= FLAG.blink && p.flag < FLAG.decal);
/** The steady lights whose middle lies in the eye. */
const CORES = PARTS.filter((p) => {
  const eye = EYES[0];
  if (p.flag !== FLAG.signal || eye === undefined) return false;
  const [m, e] = [p, eye].map((x) =>
    ([0, 1, 2] as const).map(
      (i) => x.points.reduce((n, q) => n + q[i], 0) / x.points.length,
    ),
  );
  const away = [0, 1, 2].map((i) => (m?.[i] ?? 0) - (e?.[i] ?? 0));
  return Math.hypot(...away) < 0.1;
});
/** A part's corners in the hero's terms: along, to the front, up. */
const AT = frameAt([0, 0, 0], 0);
const corners = (p: Part): V3[] => [
  ...new Map(
    p.points.map((q) => [q.map((x) => x.toFixed(5)).join(), toLocal(AT, q)]),
  ).values(),
];
const tinted = (p: Part, [r, g, b]: V3) =>
  p.tint !== null && Math.hypot(...sub([...p.tint], [r, g, b])) < 1e-6;
/** The loose cables: the black ones that start up in the mount's core. */
const CABLES = PARTS.filter(
  (p) =>
    p.method === "extrude" &&
    tinted(p, [0.045, 0.045, 0.052]) &&
    Math.max(...corners(p).map((q) => q[2])) > 8.45,
);
/** One arm: its boxes and wires, the long parts out at that side. */
const armOf = (side: 1 | -1) =>
  PARTS.filter((p) => {
    const out = corners(p).map((q) => q[0] * side);
    return (
      p.method === "extrude" &&
      !CABLES.includes(p) &&
      Math.min(...out) > 0.35 &&
      Math.max(...out) > 0.5
    );
  });
/** The middle of the four corners that come first by `by`: one end of a rod. */
const endOf = (p: Part, by: (q: V3) => number): V3 => {
  const four = corners(p)
    .sort((q, r) => by(q) - by(r))
    .slice(0, 4);
  return ([0, 1, 2] as const).map(
    (i) => four.reduce((n, q) => n + q[i], 0) / four.length,
  ) as unknown as V3;
};
/** Whether a point lies in a closed part, or within 1 cm of its faces. */
const holds = (p: Part, at: V3): boolean => {
  let around = 0;
  const pts = p.points.map((q) => toLocal(AT, q));
  for (let t = 0; t + 2 < pts.length; t += 3) {
    const [a, b, c] = [pts[t], pts[t + 1], pts[t + 2]];
    if (!a || !b || !c) continue;
    if (Math.hypot(...sub(at, closestOnTriangle(at, a, b, c))) < 0.01)
      return true;
    // The solid angle the triangle fills, seen from the point: all of them
    // add up to a full sphere from inside and to nothing from outside.
    const [u, v, w] = [sub(a, at), sub(b, at), sub(c, at)];
    const [lu, lv, lw] = [Math.hypot(...u), Math.hypot(...v), Math.hypot(...w)];
    around +=
      2 *
      Math.atan2(
        dot(u, cross(v, w)),
        lu * lv * lw + dot(u, v) * lw + dot(v, w) * lu + dot(w, u) * lv,
      );
  }
  return Math.abs(around) > 2 * Math.PI;
};
const heldBy = (at: V3, chain: readonly Part[]) =>
  PARTS.some((p) => !chain.includes(p) && holds(p, at));
const lowest = (points: readonly (readonly number[])[]) =>
  Math.min(...points.map((p) => p[1] ?? NaN));

describe("the hanging figure", () => {
  it("hangs from 3.4 m up to 8.95 m, with nothing below", () => {
    // Mutation caught: the model built up from the floor.
    expectBox(boxOfParts(PARTS), [3.2, 3.2], [3.4, TOP]);
  });

  it("stays under 4000 triangles", () => {
    const points = PARTS.reduce((n, p) => n + p.points.length, 0);
    expect(points / 3).toBeLessThan(4000);
  });

  it("holds every part from the ceiling, the head too", () => {
    // Mutation caught: a neck that stops short of the head. The hero test
    // alone holds parts from the lift up, so a head hung on nothing would
    // pass there. A part held at one end only passes here: the next two
    // tests look at both ends.
    expect(looseParts(PARTS, null, -Infinity, TOP)).toEqual([]);
  });

  it("holds every loose cable at both ends", () => {
    // Mutation caught: a cable that ends in the air beside the body.
    expect(CABLES).toHaveLength(4);
    for (const p of CABLES) {
      expect(
        heldBy(
          endOf(p, (q) => -q[2]),
          [p],
        ),
      ).toBe(true);
      expect(
        heldBy(
          endOf(p, (q) => q[2]),
          [p],
        ),
      ).toBe(true);
    }
  });

  it("holds both arms at the shoulder and at the lower body", () => {
    // Mutation caught: the last wire of an arm stops short of the lower
    // body, so the arm hangs from its shoulder alone.
    for (const side of [1, -1] as const) {
      const arm = armOf(side);
      const wires = arm.filter((p) => tinted(p, [1, 0.5, 0.05]));
      expect(arm).toHaveLength(10);
      expect(wires).toHaveLength(4);
      const byHeight = wires.sort(
        (p, q) => lowest(q.points) - lowest(p.points),
      );
      for (const p of [byHeight[0], byHeight[3]]) {
        if (p === undefined) throw new Error("an arm without wires");
        // Both ends of an arm are the ones nearest the body.
        const end = endOf(p, (q) => q[0] * side);
        expect(heldBy(end, arm), `${String(side)}: ${end.join()}`).toBe(true);
      }
    }
  });

  it("has one yellow eye", () => {
    // Mutation caught: a second eye, or one in a red or a white light.
    expect(EYES).toHaveLength(1);
    const [r, g, b] = EYES[0]?.tint ?? [0, 0, 0];
    expect(r).toBeGreaterThan(0.9);
    expect(g).toBeGreaterThan(0.5);
    expect(g).toBeLessThan(r);
    expect(b).toBeLessThan(0.3);
  });

  it("has a yellow core in the eye that shines whatever the bank does", () => {
    // Mutation caught: an eye that is duller than the white round it while
    // the bank is at its lowest.
    expect(CORES).toHaveLength(1);
    const [r, g, b] = CORES[0]?.tint ?? [0, 0, 0];
    expect(Math.min(r, g)).toBeGreaterThan(0.8);
    expect(b).toBeLessThan(0.5);
  });

  it("lays the core on the ball as a lens, seen from the side too", () => {
    // Mutation caught: a core so wide that its lower edge stands 4 cm out of
    // the ball and it reads as a stub from the side, or a front so close to
    // the ball that it flickers from afar.
    const ball = EYES[0]?.points ?? [];
    const mid = ([0, 1, 2] as const).map(
      (i) =>
        (Math.min(...ball.map((p) => p[i])) +
          Math.max(...ball.map((p) => p[i]))) /
        2,
    ) as unknown as V3;
    const off = (p: V3) => Math.hypot(...sub(p, mid));
    const radius = Math.max(...ball.map(off));
    const core = CORES.flatMap((p) => p.points.map((q): V3 => [...q]));
    const furthest = Math.max(...core.map(off));
    expect(furthest).toBeGreaterThan(radius + 0.01);
    expect(furthest).toBeLessThan(radius + 0.03);
    // Its rim is in the ball, so no gap shows behind it.
    expect(Math.min(...core.map(off))).toBeLessThan(radius);
    // Still wide enough to be the eye's bright spot from the aisle.
    const wide = Math.max(...core.map((p) => Math.abs(p[0])));
    expect(wide).toBeGreaterThan(0.035);
  });

  it("carries no other light as low as the eye", () => {
    const eye = Math.max(...(EYES[0]?.points ?? []).map((p) => p[1]));
    const others = PARTS.filter(
      (p) =>
        GLOWING.includes(p.flag) && !EYES.includes(p) && !CORES.includes(p),
    );
    expect(others.length).toBeGreaterThan(0);
    for (const p of others) expect(lowest(p.points)).toBeGreaterThan(eye);
  });

  it("looks out of the front of the head, on the middle line", () => {
    // Mutation caught: a figure built back to front, its eye to the bay door.
    const eye = (EYES[0]?.points ?? []).map((p) => toLocal(AT, p));
    const mid = (i: 0 | 1) =>
      eye.reduce((n, p) => n + p[i], 0) / Math.max(1, eye.length);
    expect(Math.abs(mid(0))).toBeLessThan(0.01);
    expect(mid(1)).toBeGreaterThan(1);
  });
});
