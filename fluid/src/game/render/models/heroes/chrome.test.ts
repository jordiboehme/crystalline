/**
 * The chrome kinds' shape tests: the skeleton and the arm's case.
 */

import { describe, expect, it } from "vitest";

import { FLAG, type V3 } from "../../geometry";
import { frameAt } from "../../kit";
import {
  GLOWING,
  boxOfParts,
  expectBox,
  inked,
  partsOf,
  toLocal,
  type Part,
} from "../../modelChecks";
import { GLASS_EDGE } from "../curios/finds";
import { ARM_POSE, CASE, IVORY } from "./chrome";

const AT = frameAt([0, 0, 0], 0);
/** A part's points as `[a, d, h]`. */
const local = (p: Part): V3[] => p.points.map((q) => toLocal(AT, q));
const triangles = (parts: readonly Part[]) =>
  parts.reduce((n, p) => n + p.points.length / 3, 0);
const lit = (parts: readonly Part[]) =>
  parts.filter((p) => GLOWING.includes(p.flag));
const middle = (pts: readonly V3[], i: 0 | 1 | 2) =>
  pts.reduce((n, q) => n + q[i], 0) / pts.length;

/** What stands in the case's glass: every part between its two caps. */
function insideGlass(): V3[][] {
  const { foot, head } = CASE.glass;
  return partsOf("arm-case")
    .filter((p) => p.tint?.join() !== GLASS_EDGE.join())
    .map(local)
    .filter(
      (pts) =>
        pts.length > 0 &&
        pts.every((q) => q[2] > foot + 0.02 && q[2] < head - 0.02),
    );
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
    // Mutation caught: a finger or a torn cable through the glass.
    const parts = partsOf("arm-case");
    const bars = inked(parts, GLASS_EDGE, "box").flatMap(local);
    const glass = Math.min(...bars.map((q) => Math.hypot(q[0], q[1])));
    const arm = insideGlass();
    expect(arm.length).toBeGreaterThan(100);
    for (const q of arm.flat())
      expect(Math.hypot(q[0], q[1])).toBeLessThan(glass - 0.01);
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
    const shared = insideGlass()
      .map((pts) => pts.map(([a, d, h]) => [a, d, h - CASE.elbow] satisfies V3))
      .filter((pts) => pts.every((q) => q[2] > 0.025 && q[2] < 0.2745));
    expect(shared.length).toBeGreaterThan(40);
    const missing = shared.filter(
      (pts) => !own.has(key(pts.map((q) => [...ARM_POSE(q)]))),
    );
    expect(missing).toEqual([]);
  });
});
