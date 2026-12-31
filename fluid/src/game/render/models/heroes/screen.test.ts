/**
 * The snow screen's shape test: it fills its envelope against the wall, its
 * tube sits behind its bezel, and it stands on four castors.
 */

import { describe, expect, it } from "vitest";

import { FLAG } from "../../geometry";
import { DECAL_LIFT, frameAt } from "../../kit";
import {
  boxOfParts,
  expectBox,
  partsOf,
  toLocal,
  type Part,
} from "../../modelChecks";
import { SNOW_PANE } from "./screen";

const PARTS = partsOf("snow-screen");
/** One part's ranges in the recipe's own frame. */
const boxOf = (p: Part) => boxOfParts([p]);
const P = SNOW_PANE;

describe("the snow screen", () => {
  it("stands on the floor with its back to the wall", () => {
    // Mutation caught: a wrong size, or a box that reaches behind the wall plane.
    const box = boxOfParts(PARTS);
    expectBox(box, [0.9, 0.6], [0, 1.1]);
    expect(box.d[0]).toBeGreaterThanOrEqual(-1e-6);
  });

  it("covers the picture's corners with a mask that stands in front of it", () => {
    // Mutation caught: a tube level with its bezel, so that the picture
    // stands out of the case, or a mask with a square opening.
    const picture = P.d + DECAL_LIFT;
    const over = PARTS.filter((p) => {
      const b = boxOf(p);
      return (
        p.method === "extrude" && b.a[0] < P.a0 - 0.01 && b.a[1] > P.a1 + 0.01
      );
    });
    expect(over).toHaveLength(4);
    for (const p of over)
      expect(boxOf(p).d[1]).toBeGreaterThan(picture + 0.009);
    // The opening's own points: none near the picture's middle, all inside
    // its edges, and those at its corners well in, on both sides of the row.
    const [am, hm] = [(P.a0 + P.a1) / 2, (P.h0 + P.h1) / 2];
    const inner = over
      .filter((p) => boxOf(p).d[0] < P.d)
      .flatMap((p) => p.points.map((q) => toLocal(frameAt([0, 0, 0], 0), q)))
      .map(([a, , h]) => [Math.abs(a - am), Math.abs(h - hm)] as const)
      .filter(([a, h]) => a < 0.25 && h < 0.19);
    expect(inner.length).toBeGreaterThan(40);
    for (const [a, h] of inner)
      expect(Math.max(a / 0.25, h / 0.19)).toBeGreaterThan(0.85);
    const corner = inner.filter(
      ([a, h]) => Math.abs(a / 0.25 - h / 0.19) < 0.06,
    );
    expect(corner.length).toBeGreaterThan(0);
    for (const [a] of corner) expect(a).toBeLessThan(0.24);
  });

  it("keeps everything out of the picture's sight but the mask", () => {
    // Mutation caught: a knob, a rod or a strip across the tube.
    const [am, hm] = [(P.a0 + P.a1) / 2, (P.h0 + P.h1) / 2];
    for (const p of PARTS) {
      if (p.method === "extrude") continue;
      const b = boxOf(p);
      const across = b.a[0] < am + 0.2 && b.a[1] > am - 0.2;
      const level = b.h[0] < hm + 0.15 && b.h[1] > hm - 0.15;
      if (across && level) expect(b.d[1]).toBeLessThanOrEqual(P.d + 1e-6);
    }
  });

  it("rolls on four castors, one under each corner", () => {
    // Mutation caught: a set that stands on its cabinet, or on two wheels.
    const wheels = PARTS.filter((p) => p.method === "cylinderAlong").map(boxOf);
    expect(wheels).toHaveLength(4);
    const corners = new Set(
      wheels.map((w) => {
        expect(w.h[0]).toBeCloseTo(0, 6);
        return `${w.a[0] < 0 ? "l" : "r"}${w.d[0] < 0.3 ? "b" : "f"}`;
      }),
    );
    expect(corners.size).toBe(4);
  });

  it("shines with steady lights alone, none of them pulsing", () => {
    // Mutation caught: a blink part, whose bank here is the steady one.
    const flags = new Set(PARTS.map((p) => p.flag));
    expect([...flags].sort()).toEqual([FLAG.lit, FLAG.signal].sort());
  });
});
