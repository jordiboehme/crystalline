/**
 * The gold chest's shape tests: the bare chest and the crated one.
 */

import { describe, expect, it } from "vitest";

import { FLAG, type V3 } from "../../geometry";
import { frameAt } from "../../kit";
import {
  boxOfParts,
  expectBox,
  inked,
  partsOf,
  runsOfLines,
  toLocal,
  type Part,
} from "../../modelChecks";
import { MARKS } from "../marks";
import { BARE_CHEST_TOP, CHEST_BODY, STENCIL_INK, WING_LOW } from "./chest";

const ORIGIN = frameAt([0, 0, 0], 0);

/** The points of some parts as local `[a, d, h]`. */
const local = (parts: readonly Part[]): V3[] =>
  parts.flatMap((p) => p.points.map((q) => toLocal(ORIGIN, q)));

const blinking = (parts: readonly Part[]): Part[] =>
  parts.filter((p) => p.flag >= FLAG.blink);

describe("the gold chest", () => {
  it("stands bare at its own lower top, and crated at the full one", () => {
    // Mutation caught: both variants built to the catalogue top, or swapped.
    expect(BARE_CHEST_TOP).toBe(0.98);
    expectBox(
      boxOfParts(partsOf("gold-chest", 0)),
      [2.2, 0.95],
      [0, BARE_CHEST_TOP],
    );
    expectBox(boxOfParts(partsOf("gold-chest", 1)), [1.8, 1.25], [0, 1.3]);
  });

  it("stays under the triangle budget in both variants", () => {
    // Mutation caught: a rib, a feather or a nail count turned up too far.
    for (const v of [0, 1]) {
      const n = local(partsOf("gold-chest", v)).length / 3;
      expect(n, `variant ${String(v)}`).toBeLessThan(4000);
    }
  });

  it("brings the four wing tips together over the lid's middle", () => {
    // Mutation caught: a figure facing out, one wing short, or the wings
    // spread apart across the lid.
    const high = local(partsOf("gold-chest", 0)).filter((p) => p[2] > WING_LOW);
    const tips = [-1, 1].flatMap((end) =>
      [-1, 1].map((side) => {
        const wing = high.filter((p) => p[0] * end > 0 && p[1] * side > 0);
        return wing.reduce((m, p) => (Math.abs(p[0]) < Math.abs(m[0]) ? p : m));
      }),
    );
    for (const [i, p] of tips.entries()) {
      expect(Math.abs(p[1])).toBeLessThan(0.1);
      for (const q of tips.slice(i + 1))
        expect(Math.hypot(p[0] - q[0], p[1] - q[1], p[2] - q[2])).toBeLessThan(
          0.05,
        );
    }
  });

  it("lifts the figures over all else, their heads highest and apart", () => {
    // Mutation caught: the figures sunk into the lid's railing, or moved
    // to the middle.
    const top = local(partsOf("gold-chest", 0)).filter(
      (p) => p[2] > BARE_CHEST_TOP - 0.01,
    );
    expect(top.some((p) => p[0] < -0.25)).toBe(true);
    expect(top.some((p) => p[0] > 0.25)).toBe(true);
    for (const p of top) expect(Math.abs(p[0])).toBeGreaterThan(0.25);
  });

  it("carries two poles that stand out at both ends of the body", () => {
    // Mutation caught: a pole cut to the body, or both on one side.
    const poles = partsOf("gold-chest", 0)
      .filter((p) => p.method === "cylinderAlong")
      .map((p) => boxOfParts([p]))
      .filter((b) => b.a[1] - b.a[0] > 2);
    expect(poles).toHaveLength(2);
    expect(poles.map((b) => Math.sign(b.d[0])).sort()).toEqual([-1, 1]);
    for (const b of poles) {
      expect(b.a[0]).toBeLessThan(-CHEST_BODY.hw - 0.4);
      expect(b.a[1]).toBeGreaterThan(CHEST_BODY.hw + 0.4);
      expect(Math.min(...b.d.map(Math.abs))).toBeGreaterThan(CHEST_BODY.hd);
    }
  });

  it("glows warm under the lid of both variants", () => {
    // Mutation caught: a cold or a missing strip.
    for (const v of [0, 1]) {
      const strips = blinking(partsOf("gold-chest", v));
      expect(strips.length).toBeGreaterThanOrEqual(4);
      for (const p of strips) {
        const [r = 0, g = 0, b = 0] = p.tint ?? [];
        expect(r).toBeGreaterThan(g);
        expect(g).toBeGreaterThan(b);
      }
    }
  });

  it("stencils the crate's four marks on its front alone", () => {
    // Mutation caught: a mark left out or set twice, or the stencil laid on
    // the back, where it would read mirrored or not at all.
    expect(inked(partsOf("gold-chest", 0), STENCIL_INK)).toEqual([]);
    const ink = inked(partsOf("gold-chest", 1), STENCIL_INK, "panel");
    expect(ink).toHaveLength(
      runsOfLines([
        MARKS.crateSecret,
        MARKS.crateOwner,
        MARKS.crateNumber,
        MARKS.crateWarning,
      ]),
    );
    const box = boxOfParts(ink);
    expect(box.d[0]).toBeGreaterThan(0.5);
    // Wide enough to read from 3 m, clear of the two battens.
    expect(box.a[1] - box.a[0]).toBeGreaterThan(1);
    expect(box.a[1] - box.a[0]).toBeLessThan(1.3);
  });
});
