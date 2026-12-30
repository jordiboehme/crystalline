/**
 * The keepsake batch's own shape tests: what `curioModels.test.ts`'s
 * generic checks do not pin for the star ball, the catch ball, the trap
 * box and the fuel case. Parts are found by method, layer, shape and,
 * for the fuel case's marks, by colour (`recordingKitAt` keeps each kit
 * call's surface tint), in the recipe's own local `(a, d, h)` terms
 * (`toLocal`). The fuel case's three labels (2.6f C13), each rebuilt
 * from its parts cell by cell, must be the font's rows of its line, on
 * the face the original carries it, one `MARK_PROUD` off that face and
 * at least 1 mm a pixel.
 */

import { describe, expect, it } from "vitest";

import type { CurioKind } from "../../../world/types";
import { createBuilder, type V3 } from "../../geometry";
import { frameAt, type Frame } from "../../kit";
import { LOOK } from "../../looks";
import {
  cellsOf,
  inked,
  recordingKitAt,
  shape,
  toLocal,
  trimmed,
  type Part,
  type Shape,
} from "../../modelChecks";
import { MARK_PROUD, textRows } from "../heroes/pixels";
import { MARKS } from "../marks";
import { curioHalf, facetRgb, pixelRects } from "./common";
import { buildCurio } from "./index";
import {
  CASE_LABEL_INK,
  LABEL_WHITE,
  STAR_RED,
  STICKER_CREAM,
  TRAP_ALU,
  TRAP_TUBE,
  TRAP_YELLOW,
  TREFOIL_BLACK,
} from "./keepsakes";

/** Every curio in this batch is built in this frame, at the origin. */
const ORIGIN: Frame = frameAt([0, 0, 0], 0);

/** A keepsake kind's recorded parts, built once at the origin. */
function partsOf(kind: CurioKind): Part[] {
  const parts: Part[] = [];
  buildCurio(recordingKitAt(createBuilder(), parts), kind, 0, LOOK);
  return parts;
}

/** A part's shape in the recipe's own local `(a, d, h)` terms, not world metres. */
function localShape(p: Part): Shape {
  return shape(p.points.map((q) => toLocal(ORIGIN, q)));
}

/** A part's points in the recipe's own local `(a, d, h)` terms. */
const local = (p: Part): V3[] => p.points.map((q) => toLocal(ORIGIN, q));

/** A reader's `at` over local points, taking the recorded ones. */
const inLocal =
  (at: (q: V3) => readonly [x: number, y: number]) =>
  (q: V3): readonly [x: number, y: number] =>
    at(toLocal(ORIGIN, q));

describe("star ball", () => {
  it("lays four red stars on its front and four on its back, one point up", () => {
    const parts = partsOf("star-ball");
    const { top } = curioHalf("star-ball", 0);
    const red = inked(parts, STAR_RED).map(localShape);
    // Five kites of two pieces a star.
    expect(red).toHaveLength(8 * 5 * 2);
    for (const side of [-1, 1]) {
      const half = red.filter((p) => (p.lo[1] + p.hi[1]) * side > 0);
      expect(half).toHaveLength(4 * 5 * 2);
      // Spread over the face: right and left, over and under the middle.
      expect(Math.max(...half.map((p) => p.hi[0]))).toBeGreaterThan(top / 5);
      expect(Math.min(...half.map((p) => p.lo[0]))).toBeLessThan(-top / 5);
      expect(Math.max(...half.map((p) => p.hi[2]))).toBeGreaterThan(top * 0.85);
      expect(Math.min(...half.map((p) => p.lo[2]))).toBeLessThan(top * 0.45);
    }
  });

  it("rests on 0", () => {
    const lowest = Math.min(
      ...partsOf("star-ball").flatMap((p) => local(p).map((q) => q[2])),
    );
    expect(lowest).toBeCloseTo(0, 6);
  });
});

describe("catch ball", () => {
  it("is red above the band and white below", () => {
    const { top } = curioHalf("catch-ball", 0);
    const r = top / 2;
    const halves = partsOf("catch-ball")
      .filter((p) => p.method === "lathe")
      .map(localShape);
    expect(halves).toHaveLength(2);
    expect(halves.some((s) => s.lo[2] >= r - 1e-6)).toBe(true);
    expect(halves.some((s) => s.hi[2] <= r + 1e-6)).toBe(true);
  });

  it("has a white button in a black ring on its front, the button in front", () => {
    const { top } = curioHalf("catch-ball", 0);
    const discs = partsOf("catch-ball")
      .filter((p) => p.method === "extrude")
      .map(localShape);
    const ring = discs.reduce((x, y) => (y.hi[0] > x.hi[0] ? y : x));
    const button = discs.reduce((x, y) => (y.hi[1] > x.hi[1] ? y : x));
    for (const p of discs)
      expect((p.lo[2] + p.hi[2]) / 2).toBeCloseTo(top / 2, 3);
    expect(button.hi[0]).toBeLessThan(ring.hi[0] * 0.7);
    expect(button.hi[1]).toBeGreaterThan(ring.hi[1]);
  });
});

describe("trap box", () => {
  it("lays yellow stripes on both doors on its top, a gap between the doors", () => {
    const stripes = inked(partsOf("trap-box"), facetRgb(TRAP_YELLOW)).map(
      localShape,
    );
    for (const side of [-1, 1])
      expect(
        stripes.filter((p) => (p.lo[1] + p.hi[1]) * side > 0).length,
      ).toBeGreaterThan(8);
    // Flat on the top, none over the middle line.
    for (const p of stripes) {
      expect(p.hi[2] - p.lo[2]).toBeCloseTo(0, 6);
      expect(p.lo[1] * p.hi[1]).toBeGreaterThan(0);
    }
  });

  it("carries a plate and two red tubes on each long side, the tubes touching their plate's mounts", () => {
    const parts = partsOf("trap-box");
    const tubes = inked(parts, TRAP_TUBE).map(localShape);
    const plates = inked(parts, TRAP_ALU)
      .map(localShape)
      .filter((p) => p.hi[0] - p.lo[0] > 0.2);
    expect(plates).toHaveLength(2);
    for (const side of [-1, 1]) {
      const mine = tubes.filter((p) => (p.lo[1] + p.hi[1]) * side > 0);
      expect(mine).toHaveLength(2);
      const plate = plates.find((p) => (p.lo[1] + p.hi[1]) * side > 0);
      const face = side > 0 ? plate?.hi[1] : plate?.lo[1];
      for (const p of mine)
        expect(p.lo[1] < (face ?? NaN) && p.hi[1] > (face ?? NaN)).toBe(true);
    }
  });

  it("keeps the pedal apart from the trap, its cable touching both", () => {
    const parts = partsOf("trap-box");
    const trapBody = parts.find((p) => p.method === "bevelBox");
    if (!trapBody) throw new Error("trap missing");
    const trapShape = localShape(trapBody);
    const pedalShape = parts
      .filter((p) => p.method === "extrude")
      .map(localShape)
      .find((p) => p.lo[0] > trapShape.hi[0]);
    if (!pedalShape) throw new Error("pedal missing");
    expect(pedalShape.lo[0]).toBeGreaterThan(trapShape.hi[0]);

    const cable = parts
      .filter((p) => p.method === "box")
      .map(localShape)
      .filter((s) => s.hi[2] <= 0.01);
    expect(cable.length).toBeGreaterThanOrEqual(3);
    expect(Math.min(...cable.map((s) => s.lo[0]))).toBeCloseTo(
      trapShape.hi[0],
      5,
    );
    expect(Math.max(...cable.map((s) => s.hi[0]))).toBeCloseTo(
      pedalShape.lo[0],
      5,
    );
  });
});

describe("fuel case", () => {
  const parts = partsOf("fuel-case");
  const label = localShape(
    inked(parts, LABEL_WHITE)[0] ??
      (() => {
        throw new Error("the label");
      })(),
  );
  /** The ink parts lying `MARK_PROUD` off the plane `axis = at`, on the side `out` (1 or -1) points to. */
  const onPlane = (ink: readonly Part[], axis: 0 | 1, at: number, out = 1) =>
    ink.filter((p) =>
      local(p).every((q) => Math.abs(q[axis] - (at + out * MARK_PROUD)) < 1e-9),
    );

  it("prints all three labels as the font's strokes, no more (2.6f C13)", () => {
    // Mutation caught: a label left off, or drawn twice.
    expect(inked(parts, CASE_LABEL_INK)).toHaveLength(
      MARKS.caseLabels.flatMap((l) => pixelRects(textRows(l))).length,
    );
  });

  it("carries three trefoil sectors and a centre disc on the label's upper half", () => {
    const shapes = parts
      .filter(
        (p) =>
          p.method === "extrude" &&
          p.tint?.join() === TREFOIL_BLACK.join() &&
          localShape(p).lo[1] >= label.hi[1],
      )
      .map(localShape);
    expect(shapes).toHaveLength(4);
    const diagonal = (s: Shape) =>
      Math.hypot(s.hi[0] - s.lo[0], s.hi[2] - s.lo[2]);
    expect(shapes.filter((s) => diagonal(s) > 0.012)).toHaveLength(3);
    for (const s of shapes)
      expect(s.lo[2]).toBeGreaterThan((label.lo[2] + label.hi[2]) / 2);
  });

  it("prints the hazard class line on the label under the trefoil, one mark proud (2.6f C13)", () => {
    // Mutation caught: the line missing, over the trefoil, off the label,
    // turned about or mirrored, floating or sunk, or under the 1 mm floor.
    const trefoil = parts.filter(
      (p) =>
        p.method === "extrude" &&
        p.tint?.join() === TREFOIL_BLACK.join() &&
        localShape(p).lo[1] >= label.hi[1],
    );
    expect(trefoil).toHaveLength(4);
    const trefoilLow = Math.min(...trefoil.flatMap(local).map((q) => q[2]));
    const line = onPlane(inked(parts, CASE_LABEL_INK), 1, label.hi[1]);
    const text = cellsOf(
      line,
      inLocal((q) => [q[0], -q[2]]),
    );
    expect(text.rows).toEqual(trimmed(textRows(MARKS.caseLabels[0])));
    expect(text.px).toBeGreaterThanOrEqual(0.001 - 1e-9);
    for (const q of line.flatMap(local)) {
      expect(q[0]).toBeGreaterThanOrEqual(label.lo[0]);
      expect(q[0]).toBeLessThanOrEqual(label.hi[0]);
      expect(q[2]).toBeGreaterThanOrEqual(label.lo[2]);
      expect(q[2]).toBeLessThan(trefoilLow);
    }
  });

  it("prints the handling line on the case's front under the label, one mark proud (2.6f C13)", () => {
    // Mutation caught: the line left off, on the label or over it, turned
    // about or mirrored, floating or sunk, or under the 1 mm floor.
    const body = parts.find((p) => p.method === "bevelBox");
    if (!body) throw new Error("the case body");
    const front = localShape(body).hi[1];
    const line = onPlane(inked(parts, CASE_LABEL_INK), 1, front);
    const text = cellsOf(
      line,
      inLocal((q) => [q[0], -q[2]]),
    );
    expect(text.rows).toEqual(trimmed(textRows(MARKS.caseLabels[2])));
    expect(text.px).toBeGreaterThanOrEqual(0.001 - 1e-9);
    for (const q of line.flatMap(local)) expect(q[2]).toBeLessThan(label.lo[2]);
  });

  it("prints the caution line on a cream sticker on the case's own right side, reading from that side (2.6f C13)", () => {
    // Mutation caught: the sticker or its line left off, the line off the
    // sticker, turned about or mirrored, floating or sunk, or under the
    // 1 mm floor.
    const stickers = inked(parts, STICKER_CREAM).map(localShape);
    expect(stickers).toHaveLength(1);
    const sticker = stickers[0] as Shape;
    // The case faces `+d`, so its own right is `-a`.
    expect(sticker.hi[0]).toBeLessThan(0);
    const line = onPlane(inked(parts, CASE_LABEL_INK), 0, sticker.lo[0], -1);
    const text = cellsOf(
      line,
      inLocal((q) => [q[1], -q[2]]),
    );
    expect(text.rows).toEqual(trimmed(textRows(MARKS.caseLabels[1])));
    expect(text.px).toBeGreaterThanOrEqual(0.001 - 1e-9);
    for (const q of line.flatMap(local)) {
      expect(q[1]).toBeGreaterThanOrEqual(sticker.lo[1]);
      expect(q[1]).toBeLessThanOrEqual(sticker.hi[1]);
      expect(q[2]).toBeGreaterThanOrEqual(sticker.lo[2]);
      expect(q[2]).toBeLessThanOrEqual(sticker.hi[2]);
    }
  });

  it("bands the lid seam about 0.17 high", () => {
    const seam = parts
      .filter((p) => p.method === "box")
      .map(localShape)
      .filter((s) => s.lo[2] > 0.16 && s.hi[2] < 0.18);
    expect(seam).toHaveLength(4);
    for (const s of seam) {
      expect(s.hi[2] - s.lo[2]).toBeCloseTo(0.007, 3);
      expect((s.lo[2] + s.hi[2]) / 2).toBeCloseTo(0.17, 2);
    }
  });

  it("edges all twelve sides in metal", () => {
    // Mutation caught: an edge left bare.
    const { hw, hd } = curioHalf("fuel-case", 0);
    const long = parts
      .filter((p) => p.method === "box")
      .map(localShape)
      .filter((s) =>
        ([0, 1, 2] as const).some((axis) =>
          ([0, 1, 2] as const).every((i) =>
            i === axis
              ? s.hi[i] - s.lo[i] > 0.15
              : Math.abs(s.hi[i] - s.lo[i] - 0.014) < 1e-9,
          ),
        ),
      );
    expect(long).toHaveLength(12);
    for (const s of long) {
      expect(s.hi[0]).toBeLessThanOrEqual(hw);
      expect(s.hi[1]).toBeLessThanOrEqual(hd);
    }
  });
});
