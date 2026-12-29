/**
 * The escape hatch's model: its size and soundness, its marks and the way
 * its lid opens.
 */

import { describe, expect, it } from "vitest";

import { ESCAPE_KEY, ESCAPE_LANE } from "../../world/escape";
import { EYE_HEIGHT, HOVER_FLOAT, HOVER_LIFT } from "../../world/move";
import type { EscapeHatch, Side } from "../../world/types";
import { FLAG, FLOATS_PER_VERTEX, createBuilder, type V3 } from "../geometry";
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
import {
  LID_SWING,
  PANE_TINT,
  buildEscape,
  escapeLid,
  escapeLight,
} from "./escape";
import { textRows } from "./heroes/pixels";
import { MARKS } from "./marks";

/** The layer the view is said to be in. */
const PANE_LAYER = 23;

const SIDES: readonly Side[] = ["n", "e", "s", "w"];
const hatch = (variant: 0 | 1, side: Side = "n"): EscapeHatch => ({
  slot: { x: 3, y: 4, side },
  variant,
  outside: 0,
  seed: 1,
});

/** The hatch built whole: its fixed mesh, its movers and every part of each. */
function build(variant: 0 | 1, side: Side = "n", dark = false) {
  const e = hatch(variant, side);
  const b = createBuilder();
  const parts: Part[] = [];
  const movers = buildEscape(
    recordingKitAt(b, parts),
    e,
    LOOK,
    PANE_LAYER,
    dark,
  );
  const [lid, light] = movers;
  if (lid === undefined || light === undefined) throw new Error("no movers");
  const lidParts: Part[] = [];
  escapeLid(recordingKitAt(createBuilder(), lidParts), e, LOOK, dark);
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
    for (const [variant, dark] of [
      [0, false],
      [1, false],
      [1, true],
    ] as const)
      for (const side of SIDES) {
        const { f, body, parts, movers } = build(variant, side, dark);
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

  it("shows the whole view on the pane, upright, filling the bore and hidden outside it", () => {
    // Mutation caught: the pane still black, a view mirrored or cut, a
    // corner of it standing out behind the collar.
    for (const side of SIDES) {
      const { f, body, parts } = build(0, side);
      const pane = parts.filter((p) => p.layer === PANE_LAYER);
      expect(pane.length).toBeGreaterThan(0);
      for (const p of pane) {
        expect(p.flag).toBe(FLAG.emissive);
        expect(p.tint).toEqual(PANE_TINT);
      }
      const at = pane.flatMap((p) => p.points.map((q) => toLocal(f, q)));
      const near = (r: number) => Math.cos(Math.PI / 16) * r;
      for (const [a, d, h] of at) {
        expect(d).toBeGreaterThan(0);
        expect(d).toBeLessThan(0.05);
        expect(Math.hypot(a, h - 1.35)).toBeLessThan(near(0.45));
      }
      // No colour of its own, and white just inside the bloom.
      expect(new Set(PANE_TINT).size).toBe(1);
      expect(PANE_TINT[0] * 1.4).toBeGreaterThan(LOOK.bloom.threshold);
      expect(PANE_TINT[0] * 1.4).toBeLessThan(LOOK.bloom.threshold * 1.25);
      // Every point of the bore has the pane behind it.
      const triangles = pane.flatMap((p) =>
        Array.from({ length: p.points.length / 3 }, (_, i) =>
          p.points.slice(3 * i, 3 * i + 3).map((q) => {
            const [a, , h] = toLocal(f, q);
            return [a, h - 1.35] as const;
          }),
        ),
      );
      const covered = (a: number, h: number) =>
        triangles.some((t) => {
          const turn = t.map(([x, y], i) => {
            const [u, v] = t[(i + 1) % 3]!;
            return (u - x) * (h - y) - (v - y) * (a - x);
          });
          return turn.every((c) => c >= -1e-9) || turn.every((c) => c <= 1e-9);
        });
      for (let i = 0; i < 64; i++)
        for (const r of [0, 0.1, 0.2, 0.3, 0.349]) {
          const t = (2 * Math.PI * i) / 64;
          expect(covered(r * Math.cos(t), r * Math.sin(t))).toBe(true);
        }
      // The view's place on the pane: its middle in the bore's middle, u to
      // the right, v up, and 0 to 1 over the bore's width.
      let seen = 0;
      for (let i = 0; i < body.count; i++) {
        const o = i * FLOATS_PER_VERTEX;
        const v = (k: number) => body.vertices[o + k]!;
        const q: V3 = [v(0), v(1), v(2)];
        if (v(8) !== PANE_LAYER) continue;
        seen++;
        const [a, , h] = toLocal(f, q);
        expect(v(6)).toBeCloseTo(0.5 + a / 0.7, 5);
        expect(v(7)).toBeCloseTo(0.5 + (h - 1.35) / 0.7, 5);
      }
      expect(seen).toBe(at.length);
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

  it("lets the word and its band glow a little in a dark room, and only there", () => {
    // Mutations caught: a lid nobody can read in the dark, one that glows in
    // a bright room or shines like a lamp, the whole lid lit.
    for (const variant of [0, 1] as const) {
      const [lit, dark] = [build(variant), build(variant, "n", true)];
      expect(lit.lidParts.every((p) => p.flag === FLAG.lit)).toBe(true);
      const glow = dark.lidParts.filter((p) => p.flag === FLAG.emissive);
      const bands = glow.filter((p) => p.method === "extrude");
      const words = glow.filter((p) => p.method === "panel");
      expect(bands).toHaveLength(1);
      expect(words).toHaveLength(inkOf(lit.lidParts, isRed).length);
      expect(glow).toHaveLength(bands.length + words.length);
      /** How bright a glowing part is drawn; a screen shines 1.4 times its tint. */
      const light = (p: Part) => {
        const [r, g, b] = p.tint!;
        return 1.4 * (0.2126 * r + 0.7152 * g + 0.0722 * b);
      };
      // Bright enough to read, well under the bloom, the word dark on it.
      for (const p of glow)
        for (const c of p.tint!)
          expect(c * 1.4).toBeLessThan(LOOK.bloom.threshold * 0.6);
      expect(light(bands[0]!)).toBeGreaterThan(0.15);
      for (const p of words) {
        expect(p.tint![0]).toBeGreaterThan(5 * p.tint![1]);
        expect(light(bands[0]!) / light(p)).toBeGreaterThan(3);
      }
      // The same shapes in the same places, and nothing else changed.
      expect(positions(dark.lid.mesh)).toEqual(positions(lit.lid.mesh));
      expect(dark.body).toEqual(lit.body);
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
