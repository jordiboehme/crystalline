/**
 * The hanging figure's shape test: it spans its lift to its top.
 */

import { describe, expect, it } from "vitest";

import type { V3 } from "../../geometry";
import { frameAt } from "../../kit";
import { partsOf, toLocal } from "../../modelChecks";

const EPS = 1e-6;

/** The model's box in local `(a, d, h)`, as `[low, high]` per axis. */
function boxOf(kind: "hanging-eye", variant = 0) {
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

describe("the hanging figure", () => {
  it("hangs from 3.4 m up to 8.95 m, with nothing below", () => {
    // Mutation caught: the model built up from the floor.
    expectBox(boxOf("hanging-eye"), [3.2, 3.2], [3.4, 8.95]);
  });
});
