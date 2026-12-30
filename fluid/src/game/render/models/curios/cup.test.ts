/**
 * The water cup's shape test.
 */

import { describe, expect, it } from "vitest";

import { createBuilder, type V3 } from "../../geometry";
import { frameAt } from "../../kit";
import { LOOK } from "../../looks";
import { recordingKitAt, toLocal, type Part } from "../../modelChecks";
import { buildCurio } from "./index";

const EPS = 1e-6;

/** The model's box in local `(a, d, h)`, as `[low, high]` per axis. */
function boxOf(kind: "water-cup", variant = 0) {
  const parts: Part[] = [];
  buildCurio(recordingKitAt(createBuilder(), parts), kind, variant, LOOK);
  const pts: V3[] = parts.flatMap((p) =>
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

describe("the water cup", () => {
  it("stands on its host in its size", () => {
    // Mutation caught: a wrong size.
    expectBox(boxOf("water-cup"), [0.08, 0.08], [0, 0.11]);
  });
});
