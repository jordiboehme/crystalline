/**
 * The gold chest's shape tests: the bare chest and the crated one.
 */

import { describe, expect, it } from "vitest";

import { FLAG, type V3 } from "../../geometry";
import { frameAt } from "../../kit";
import {
  boxOfParts,
  cellsOf,
  expectBox,
  inked,
  partsOf,
  toLocal,
  trimmed,
  type Part,
} from "../../modelChecks";
import { MARKS } from "../marks";
import { textRows } from "./pixels";
import {
  BARE_CHEST_TOP,
  CHEST_BODY,
  STENCIL_INK,
  WIDE_N,
  WING_LOW,
} from "./chest";

const ORIGIN = frameAt([0, 0, 0], 0);

/** The points of some parts as local `[a, d, h]`. */
const local = (parts: readonly Part[]): V3[] =>
  parts.flatMap((p) => p.points.map((q) => toLocal(ORIGIN, q)));

const blinking = (parts: readonly Part[]): Part[] =>
  parts.filter((p) => p.flag >= FLAG.blink);

/**
 * The crate's stencil read back from its printed runs: how much its lines
 * climb per metre, and the lines from the top, each as its picture with the
 * dark round it cut off.
 */
function stencilLines(): { climb: number; lines: string[][] } {
  const ink = inked(partsOf("gold-chest", 1), STENCIL_INK, "panel");
  // A run's first two corners are the ends of its lower edge.
  const [p, q] = local(ink.slice(0, 1));
  if (!p || !q) throw new Error("no stencil");
  const climb = (q[2] - p[2]) / (q[0] - p[0]);
  const { rows } = cellsOf(ink, (w) => {
    const [a, , h] = toLocal(ORIGIN, w);
    return [a, climb * a - h];
  });
  const lines: string[][] = [[]];
  for (const row of rows)
    if (row.includes("#")) lines.at(-1)?.push(row);
    else if (lines.at(-1)?.length !== 0) lines.push([]);
  return { climb, lines: lines.map(trimmed) };
}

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
    const box = boxOfParts(ink);
    expect(box.d[0]).toBeGreaterThan(0.5);
    // Wide enough to read from 3 m, clear of the two battens.
    expect(box.a[1] - box.a[0]).toBeGreaterThan(1);
    expect(box.a[1] - box.a[0]).toBeLessThan(1.3);
  });

  it("sets the stencil in three climbing lines, the number on the middle one", () => {
    // Mutation caught: the lines in another order, the number on a line of
    // its own, the lines level, or the font's narrow N back in the stencil.
    const { climb, lines } = stencilLines();
    expect(climb).toBeGreaterThan(0.05);
    expect(climb).toBeLessThan(0.2);
    expect(lines).toHaveLength(3);
    const [first = [], middle = [], last = []] = lines;
    expect(first).toEqual(trimmed(textRows(MARKS.crateSecret)));
    const number = trimmed(textRows(MARKS.crateNumber));
    expect(middle.map((r) => r.slice(-(number[0]?.length ?? 0)))).toEqual(
      number,
    );
    // The marks up to their first N, which is the stencil's own.
    const upToN = (mark: string) => textRows(mark.slice(0, mark.indexOf("N")));
    for (const [line, mark] of [
      [middle, MARKS.crateOwner],
      [last, MARKS.crateWarning],
    ] as const) {
      const head = upToN(mark);
      const at = head[0]?.length ?? 0;
      expect(line.map((r) => r.slice(0, at))).toEqual(head);
      expect(line.map((r) => r.slice(at + 1, at + 5))).toEqual(WIDE_N);
    }
  });

  it("holds each pole in a ring on every post it passes, high on the body", () => {
    // Mutation caught: the rings left at the body's foot, off their posts or
    // off the pole.
    const rings = partsOf("gold-chest", 0)
      .filter((p) => p.method === "ring")
      .map((p) => boxOfParts([p]));
    expect(rings).toHaveLength(4);
    const mid = ([lo, hi]: readonly [number, number]) => (lo + hi) / 2;
    expect(
      rings
        .map(
          (b) =>
            `${String(Math.sign(mid(b.a)))},${String(Math.sign(mid(b.d)))}`,
        )
        .sort(),
    ).toEqual(["-1,-1", "-1,1", "1,-1", "1,1"]);
    for (const b of rings) {
      expect(Math.abs(mid(b.a))).toBeLessThan(CHEST_BODY.hw);
      expect(Math.abs(mid(b.a))).toBeGreaterThan(CHEST_BODY.hw - 0.08);
      expect(Math.min(...b.d.map(Math.abs))).toBeLessThan(
        CHEST_BODY.hd + 0.012,
      );
      expect(mid(b.h)).toBeGreaterThan(0.4);
      expect(mid(b.h)).toBeLessThan(0.55);
    }
  });

  it("lays the crate's lid a little askew on a square crate", () => {
    // Mutation caught: the lid turned back onto its seat, or the crate
    // turned with it.
    // A box's first two corners are the ends of its front lower edge.
    const turnOf = (p: Part): number => {
      const [l, r] = local([p]);
      if (!l || !r) throw new Error("no box");
      return Math.abs(Math.atan((r[1] - l[1]) / (r[0] - l[0])));
    };
    const wide = partsOf("gold-chest", 1).filter((p) => {
      const b = boxOfParts([p]);
      return p.method === "box" && b.a[1] - b.a[0] > 1.6;
    });
    const lid = wide.filter((p) => boxOfParts([p]).h[0] > 1.19);
    const walls = wide.filter((p) => boxOfParts([p]).h[1] < 1.18);
    expect(lid.length).toBeGreaterThanOrEqual(6);
    expect(walls.length).toBeGreaterThanOrEqual(14);
    for (const p of lid) {
      expect(turnOf(p)).toBeGreaterThan(0.05);
      expect(turnOf(p)).toBeLessThan(0.15);
    }
    for (const p of walls) expect(turnOf(p)).toBeCloseTo(0, 6);
  });

  it("keeps the strips of light apart from each other", () => {
    // Mutation caught: a short strip run on to a long one's outer face,
    // where the two blink groups fight for the corner.
    for (const v of [0, 1]) {
      const boxes = blinking(partsOf("gold-chest", v)).map((p) =>
        boxOfParts([p]),
      );
      for (const [i, p] of boxes.entries())
        for (const q of boxes.slice(i + 1)) {
          const shared = (["a", "d"] as const).map(
            (k) => Math.min(p[k][1], q[k][1]) - Math.max(p[k][0], q[k][0]),
          );
          expect(Math.min(...shared), `variant ${String(v)}`).toBeLessThan(
            1e-6,
          );
        }
    }
  });
});
