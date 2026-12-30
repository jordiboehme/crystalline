/**
 * The hanging figure's shape test: it spans its lift to its top, hangs from
 * the ceiling alone, and has one yellow eye, which is its lowest light.
 */

import { describe, expect, it } from "vitest";

import { heroLift } from "../../../world/footprints";
import { FLAG } from "../../geometry";
import { frameAt } from "../../kit";
import {
  GLOWING,
  boxOfParts,
  expectBox,
  looseParts,
  partsOf,
  toLocal,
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
const lowest = (points: readonly (readonly number[])[]) =>
  Math.min(...points.map((p) => p[1] ?? NaN));

describe("the hanging figure", () => {
  it("hangs from 3.4 m up to 8.95 m, with nothing below", () => {
    // Mutation caught: the model built up from the floor.
    expectBox(boxOfParts(PARTS), [3.2, 3.2], [3.4, TOP]);
  });

  it("stays under 4000 triangles", () => {
    const corners = PARTS.reduce((n, p) => n + p.points.length, 0);
    expect(corners / 3).toBeLessThan(4000);
  });

  it("holds every part from the ceiling, the head and the cables too", () => {
    // Mutation caught: a neck that stops short of the head, or a cable that
    // ends in the air. The hero test alone holds parts from the lift up, so
    // a head hung on nothing would pass there.
    expect(looseParts(PARTS, null, -Infinity, TOP)).toEqual([]);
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
    const at = frameAt([0, 0, 0], 0);
    const eye = (EYES[0]?.points ?? []).map((p) => toLocal(at, p));
    const mid = (i: 0 | 1) =>
      eye.reduce((n, p) => n + p[i], 0) / Math.max(1, eye.length);
    expect(Math.abs(mid(0))).toBeLessThan(0.01);
    expect(mid(1)).toBeGreaterThan(1);
    expect(heroLift("hanging-eye")).toBeCloseTo(3.4, 6);
  });
});
