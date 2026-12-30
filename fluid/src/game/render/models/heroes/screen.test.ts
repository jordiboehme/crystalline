/**
 * The snow screen's shape test: it fills its envelope against the wall.
 */

import { describe, expect, it } from "vitest";

import type { V3 } from "../../geometry";
import { frameAt } from "../../kit";
import { partsOf, toLocal } from "../../modelChecks";

const EPS = 1e-6;

/** The model's box in local `(a, d, h)`, as `[low, high]` per axis. */
function boxOf(kind: "snow-screen", variant = 0) {
  const pts: V3[] = partsOf(kind, variant).flatMap((p) =>
    p.points.map((q) => toLocal(frameAt([0, 0, 0], 0), q)),
  );
  expect(pts.length).toBeGreaterThan(0);
  const span = (i: 0 | 1 | 2) =>
    [
      Math.min(...pts.map((q) => q[i])),
      Math.max(...pts.map((q) => q[i])),
    ] as const;
  return { a: span(0), d: span(1), h: span(2) };
}

/** Holds a box to its width, its depth and its height range. */
function expectBox(
  b: ReturnType<typeof boxOf>,
  [width, depth]: readonly [number, number],
  [h0, h1]: readonly [number, number],
) {
  // Never past its envelope, and most of it filled.
  for (const [[lo, hi], size] of [
    [b.a, width],
    [b.d, depth],
  ] as const) {
    expect(hi - lo).toBeLessThanOrEqual(size + EPS);
    expect(hi - lo).toBeGreaterThan(size * 0.9);
  }
  expect(b.h[0]).toBeCloseTo(h0, 6);
  expect(b.h[1]).toBeCloseTo(h1, 6);
}

describe("the snow screen", () => {
  it("stands on the floor with its back to the wall", () => {
    // Mutation caught: a wrong size, or a box that reaches behind the wall plane.
    const b = boxOf("snow-screen");
    expectBox(b, [0.9, 0.6], [0, 1.1]);
    expect(b.d[0]).toBeGreaterThanOrEqual(-EPS);
  });
});
