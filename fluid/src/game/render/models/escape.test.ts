/**
 * The escape hatch's model: its size and soundness, its marks and the way
 * its lid opens.
 */

import { describe, expect, it } from "vitest";

import { ESCAPE_KEY, ESCAPE_LANE } from "../../world/escape";
import { EYE_HEIGHT, HOVER_FLOAT, HOVER_LIFT } from "../../world/move";
import type { EscapeHatch, Side } from "../../world/types";
import { createBuilder, type V3 } from "../geometry";
import { DECAL_LIFT, frameForSlot } from "../kit";
import { LOOK } from "../looks";
import {
  floatingGlow,
  cellsOf,
  looseParts,
  positions,
  recordingKitAt,
  toLocal,
  trimmed,
  worstWinding,
  type Part,
} from "../modelChecks";
import { swungPoint } from "../parts";
import { FLUSH_DEPTH } from "./common";
import { platePicture } from "./decals";
import { LID_SWING, buildEscape, escapeLid, escapeLight } from "./escape";
import { textRows } from "./heroes/pixels";
import { MARKS } from "./marks";

const SIDES: readonly Side[] = ["n", "e", "s", "w"];
const hatch = (variant: 0 | 1, side: Side = "n"): EscapeHatch => ({
  slot: { x: 3, y: 4, side },
  variant,
  outside: 0,
  seed: 1,
});

/** The hatch built whole: its fixed mesh, its movers and every part of each. */
function build(variant: 0 | 1, side: Side = "n") {
  const e = hatch(variant, side);
  const b = createBuilder();
  const parts: Part[] = [];
  const movers = buildEscape(recordingKitAt(b, parts), e, LOOK);
  const [lid, light] = movers;
  if (lid === undefined || light === undefined) throw new Error("no movers");
  const lidParts: Part[] = [];
  escapeLid(recordingKitAt(createBuilder(), lidParts), e, LOOK);
  escapeLight(recordingKitAt(createBuilder(), parts), e, LOOK);
  parts.push(...lidParts);
  return {
    f: frameForSlot(e.slot),
    body: b.build(),
    parts,
    movers,
    lid,
    light,
    lidParts,
  };
}

/** The lit cells of the parts drawn in the darkest tint, or in the red. */
const inkOf = (
  parts: readonly Part[],
  pick: (t: readonly number[]) => boolean,
) =>
  parts.filter((p) => p.method === "panel" && p.tint !== null && pick(p.tint));
const isRed = (t: readonly number[]) => t[0]! > 0.5 && t[1]! < 0.1;
const isBlack = (t: readonly number[]) => t[0]! < 0.05;

describe("the escape hatch's model", () => {
  it("is sound, flush and light, in both variants on every wall", () => {
    for (const variant of [0, 1] as const)
      for (const side of SIDES) {
        const { f, body, parts, movers } = build(variant, side);
        const meshes = [body, ...movers.map((m) => m.mesh)];
        for (const m of meshes) expect(worstWinding(m)).toBeGreaterThan(0.999);
        const at = meshes.flatMap(positions).map((p) => toLocal(f, p));
        expect(Math.min(...at.map((p) => p[1]))).toBeGreaterThanOrEqual(-1e-6);
        expect(Math.max(...at.map((p) => p[1]))).toBeLessThanOrEqual(
          FLUSH_DEPTH + 1e-6,
        );
        expect(Math.max(...at.map((p) => Math.abs(p[0])))).toBeLessThanOrEqual(
          ESCAPE_LANE.width / 2,
        );
        expect(Math.max(...at.map((p) => p[2]))).toBeLessThan(2);
        expect(meshes.reduce((n, m) => n + m.count / 3, 0)).toBeLessThan(2500);
        expect(looseParts(parts, f)).toEqual([]);
        expect(floatingGlow(parts, f)).toEqual([]);
      }
  });

  it("keeps the hinge's arm off the planes of the lid it lies on", () => {
    // Mutation caught: the arm's front or back in the same plane as the
    // band's, where the two fight for the same depth.
    for (const side of SIDES) {
      const { f, lidParts } = build(0, side);
      const depths = (p: Part) => p.points.map((q) => toLocal(f, q)[1]);
      const band = depths(lidParts.find((p) => p.tint?.[0] === 0.92)!);
      const arms = lidParts.filter((p) => p.method === "box");
      expect(arms).toHaveLength(1);
      const arm = depths(arms[0]!);
      expect(Math.max(...arm) - Math.max(...band)).toBeGreaterThan(0.005);
      expect(Math.min(...arm) - Math.min(...band)).toBeGreaterThan(0.002);
    }
  });

  it("carries the escape word on its outer face, red on the yellow band", () => {
    // Mutation caught: the word mirrored, on the inner face or left out.
    for (const variant of [0, 1] as const)
      for (const side of SIDES) {
        const { f, lidParts } = build(variant, side);
        const word = inkOf(lidParts, isRed);
        const cells = cellsOf(word, (q) => {
          const [a, , h] = toLocal(f, q);
          return [a, -h];
        });
        expect(cells.rows).toEqual(trimmed(textRows(MARKS.escapeWord)));
        expect(cells.px).toBeGreaterThanOrEqual(0.008);
        const depths = word.flatMap((p) => p.points.map((q) => toLocal(f, q)));
        const band = lidParts.find((p) => p.tint?.[0] === 0.92)!;
        const face = Math.max(...band.points.map((q) => toLocal(f, q)[1]));
        for (const [, d] of depths) expect(d).toBeCloseTo(face + DECAL_LIFT, 6);
      }
  });

  it("carries the quarantine word over the numbers inside the lid of variant 1 only", () => {
    expect(inkOf(build(0).lidParts, isBlack)).toEqual([]);
    for (const side of SIDES) {
      const { f, lidParts } = build(1, side);
      const ink = inkOf(lidParts, isBlack);
      const mid = 1.35;
      const upper = ink.filter((p) => toLocal(f, p.points[0]!)[2] > mid);
      const lower = ink.filter((p) => toLocal(f, p.points[0]!)[2] < mid);
      // Read from inside, so to the reader the right is the wall's left.
      const inside = (q: V3): readonly [number, number] => {
        const [a, , h] = toLocal(f, q);
        return [-a, -h];
      };
      expect(cellsOf(upper, inside).rows).toEqual(
        trimmed(textRows(MARKS.quarantineWord)),
      );
      expect(cellsOf(lower, inside).rows).toEqual(trimmed(platePicture()));
    }
  });

  it("hangs the lid on its left and opens it into the room, clear of the collar", () => {
    // Mutation caught: the hinge on the right, a swing into the wall, or a
    // plug so deep that it cuts the bore's edge on its way out.
    for (const side of SIDES) {
      const { f, lid, light } = build(1, side);
      expect([lid.part, light.part]).toEqual(["wing", "beacon"]);
      expect([lid.key, light.key]).toEqual([ESCAPE_KEY, ESCAPE_KEY]);
      expect(Math.abs(lid.swing)).toBeCloseTo((100 * Math.PI) / 180, 9);
      const pivot = lid.pivot!;
      expect(toLocal(f, pivot)[0]).toBeLessThan(0);
      const points = positions(lid.mesh);
      for (let k = 0; k <= 20; k++)
        for (const p of points) {
          const [a, d] = toLocal(f, swungPoint(p, pivot, (lid.swing * k) / 20));
          if (Math.abs(a) >= 0.35 && a > -0.42) expect(d).toBeGreaterThan(0.27);
          expect(d).toBeGreaterThan(0.19);
        }
      // Full open, the inner face looks at the right of a player in front.
      const tip = points
        .map((p) => toLocal(f, swungPoint(p, pivot, lid.swing)))
        .reduce((x, y) => (y[1] > x[1] ? y : x));
      expect(tip[1]).toBeGreaterThan(1);
      expect(tip[1]).toBeLessThan(1.2);
    }
  });

  it("stays under the eye of a player on the hoverboard, shut and open", () => {
    // The open lid blocks nobody, so it must not cut through what a rider
    // sees. Mutation caught: the hatch hung higher, or a larger lid.
    const eye = EYE_HEIGHT + HOVER_LIFT - HOVER_FLOAT;
    const { lid } = build(1);
    const top = Math.max(...positions(lid.mesh).map((p) => p[1]));
    expect(top).toBeLessThan(eye - 0.1);
    expect(LID_SWING).toBeGreaterThan(Math.PI / 2);
  });
});
