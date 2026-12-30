/**
 * The slab walker's shape tests: what `heroModels.test.ts` does not check
 * for every kind. Its four slabs stand on the floor side by side across its
 * width, the inner pair leaning back and the outer pair leaning forward, so
 * they cross like an A; two unlit black panels lie across the inner pair;
 * amber marks stand under the upper one; and one small indicator near the
 * top of an inner slab is its only light.
 */

import { describe, expect, it } from "vitest";

import { FLAG, type V3 } from "../../geometry";
import { frameAt } from "../../kit";
import { inked, partsOf, toLocal, type Part } from "../../modelChecks";
import { MARK_AMBER, PANEL_DARK, WALKER } from "./walker";

/** A part's points in the recipe's local `[a, d, h]`. */
const local = (p: Part): V3[] =>
  p.points.map((q) => toLocal(frameAt([0, 0, 0], 0), q));

/** The low end, high end and middle of some points along axis `i`. */
const span = (pts: readonly V3[], i: 0 | 1 | 2) => {
  const v = pts.map((q) => q[i]);
  return {
    lo: Math.min(...v),
    hi: Math.max(...v),
    mid: (Math.min(...v) + Math.max(...v)) / 2,
  };
};

describe("the slab walker's model", () => {
  /** The parts of slab `i`, 0 to 3 from `-a`, by the middle of each. */
  const slabParts = (i: number) => {
    const at = (i - 1.5) * (WALKER.slab + WALKER.gap);
    return partsOf("slab-walker").filter((p) => {
      const { lo, hi } = span(local(p), 0);
      return (
        lo > at - WALKER.slab / 2 - 1e-6 && hi < at + WALKER.slab / 2 + 1e-6
      );
    });
  };

  it("stands all four slabs on the floor, the inner pair leaning back and the outer pair leaning forward", () => {
    // Mutation caught: a slab left upright or off the floor, a pair that
    // splits its lean, or both pairs leaning the same way.
    const leans = [0, 1, 2, 3].map((i) => {
      const pts = slabParts(i).flatMap(local);
      const foot = pts.reduce((m, q) => (q[2] < m[2] ? q : m));
      const head = pts.reduce((m, q) => (q[2] > m[2] ? q : m));
      expect(foot[2]).toBeCloseTo(0, 6);
      expect(head[2]).toBeCloseTo(1.8, 6);
      return head[1] - foot[1];
    });
    for (const i of [1, 2]) expect(leans[i]).toBeLessThan(-0.15);
    for (const i of [0, 3]) expect(leans[i]).toBeGreaterThan(0.15);
    // The feet stand well apart.
    const foot = (i: number) =>
      span(
        slabParts(i)
          .flatMap(local)
          .filter((q) => q[2] < 0.1),
        1,
      ).mid;
    expect(foot(1) - foot(0)).toBeGreaterThan(0.6);
    expect(foot(2)).toBeCloseTo(foot(1), 6);
    expect(foot(3)).toBeCloseTo(foot(0), 6);
  });

  it("sets the four slabs side by side across its width, each cut by a groove down its length", () => {
    // Mutation caught: a slab missing or out of line, or one left as a
    // single plain block.
    [0, 1, 2, 3].forEach((i) => {
      const parts = slabParts(i);
      const all = span(parts.flatMap(local), 0);
      expect(all.hi - all.lo).toBeCloseTo(WALKER.slab, 6);
      const narrow = parts.filter((p) => {
        const w = span(local(p), 0);
        return p.flag === FLAG.lit && w.hi - w.lo < 0.6 * WALKER.slab;
      });
      expect(narrow.length, String(i)).toBeGreaterThanOrEqual(8);
    });
    const whole = span(partsOf("slab-walker").flatMap(local), 0);
    expect(whole.hi - whole.lo).toBeLessThanOrEqual(0.9);
    expect(whole.hi - whole.lo).toBeGreaterThan(0.88);
  });

  it("lays two unlit black panels across the inner pair, one high and one low, with amber marks under the upper one", () => {
    // Mutation caught: a panel that glows, one missing or on an outer slab,
    // or the marks set on the panel or below the slab's middle.
    const panels = inked(partsOf("slab-walker"), PANEL_DARK, "extrude");
    expect(panels).toHaveLength(4);
    for (const p of panels) {
      expect(p.flag).toBe(FLAG.lit);
      const w = span(local(p), 0);
      expect(Math.max(Math.abs(w.lo), Math.abs(w.hi))).toBeLessThan(0.23);
    }
    const mids = panels.map((p) => span(local(p), 2).mid);
    expect(mids.filter((h) => h > 1.35 && h < 1.6)).toHaveLength(2);
    expect(mids.filter((h) => h > 0.2 && h < 0.5)).toHaveLength(2);
    const marks = inked(partsOf("slab-walker"), MARK_AMBER, "extrude");
    expect(marks.length).toBeGreaterThan(10);
    const pts = marks.flatMap(local);
    expect(span(pts, 0).hi).toBeLessThan(0);
    expect(span(pts, 2).hi).toBeLessThan(1.4);
    expect(span(pts, 2).lo).toBeGreaterThan(0.9);
  });

  it("glows at one small indicator near the top of an inner slab, and nowhere else", () => {
    // Mutation caught: a panel or a mark that glows.
    const lit = partsOf("slab-walker").filter((p) => p.flag !== FLAG.lit);
    expect(lit).toHaveLength(1);
    const [light] = lit;
    if (light === undefined) throw new Error("one light");
    expect(light.flag).toBe(FLAG.signal);
    expect(span(local(light), 2).lo).toBeGreaterThan(1.5);
    expect(Math.abs(span(local(light), 0).mid)).toBeLessThan(0.22);
  });
});
