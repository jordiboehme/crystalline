/**
 * The sphere ship's shape tests: it fits its pad's envelope, stands on its
 * four feet and its ramp's end alone, and wears its maker's word on the
 * hull, the right way round, over the hatch and on the far side.
 */

import { describe, expect, it } from "vitest";

import { FLAG, type V3 } from "../../geometry";
import { frameAt } from "../../kit";
import { boxOfParts, inked, partsOf, toLocal } from "../../modelChecks";
import { MARKS } from "../marks";
import { textRows } from "./pixels";
import { HULL, LINES, MARK_BLACK, PORTHOLES } from "./sphere";

const PARTS = partsOf("sphere-ship");
const AT = frameAt([0, 0, 0], 0);
/** Every point of the ship as local `[a, d, h]`. */
const POINTS = PARTS.flatMap((p) => p.points.map((q) => toLocal(AT, q)));

/** How far a local point lies from the hull's true sphere, outward positive. */
const off = ([a, d, h]: V3) => Math.hypot(a, d, h - HULL.h) - HULL.r;

/** A local point's longitude to the viewer's right of `facing`, and its latitude. */
function lonLat([a, d, h]: V3, facing: number): [number, number] {
  const lon = Math.atan2(a, d) - facing;
  return [
    Math.atan2(Math.sin(lon), Math.cos(lon)),
    Math.atan2(h - HULL.h, Math.hypot(a, d)),
  ];
}

/** The word's tiles. */
const INK = inked(PARTS, MARK_BLACK).map((p) =>
  p.points.map((q) => toLocal(AT, q)),
);

describe("the sphere ship", () => {
  it("stands on its pad inside its envelope, up to its top", () => {
    // Mutation caught: a wrong size, or a leg or the ramp past the pad's box.
    const b = boxOfParts(PARTS);
    for (const [lo, hi] of [b.a, b.d]) {
      expect(lo).toBeGreaterThanOrEqual(-4.5);
      expect(hi).toBeLessThanOrEqual(4.5);
    }
    expect(b.h[0]).toBeCloseTo(0, 6);
    expect(b.h[1]).toBeCloseTo(7.3, 6);
  });

  it("stays under the triangle budget", () => {
    const n = PARTS.reduce((sum, p) => sum + p.points.length / 3, 0);
    expect(n).toBeLessThan(4000);
  });

  it("touches the floor with its four feet and its ramp's end alone", () => {
    // Mutation caught: a leg too short, a belly or a brace on the floor, a
    // ramp that hangs in the air.
    const low = POINTS.filter((p) => p[2] < 0.02);
    const feet = [0, 0, 0, 0];
    let ramp = 0;
    for (const [a, d] of low) {
      if (Math.abs(a) < 1 && d > 4) ramp++;
      else {
        expect(Math.hypot(a, d)).toBeGreaterThan(3.6);
        expect(Math.hypot(a, d)).toBeLessThan(4.8);
        const i = (a > 0 ? 1 : 0) + (d > 0 ? 2 : 0);
        feet[i] = (feet[i] ?? 0) + 1;
      }
    }
    expect(ramp).toBeGreaterThan(0);
    for (const n of feet) expect(n).toBeGreaterThan(0);
  });

  it("lays every piece of the word on the hull within 2 cm", () => {
    // Mutation caught: letters on one flat board across the ball, or sunk
    // into the hull.
    expect(INK.length).toBeGreaterThan(0);
    for (const p of INK.flat()) {
      expect(off(p)).toBeGreaterThan(0);
      expect(off(p)).toBeLessThan(0.02);
    }
  });

  for (const [side, facing] of [
    ["over the hatch", 0],
    ["on the far side", Math.PI],
  ] as const)
    it(`sets the word in two lines ${side}, read from outside`, () => {
      // Mutation caught: a mirrored word, a missing letter, a line at the
      // wrong size, one side left bare.
      const word = textRows(MARKS.capsuleWord);
      const cut = MARKS.capsuleWord.indexOf(" ") * 4;
      const want = [
        word.map((r) => r.slice(0, cut - 1)),
        word.map((r) => r.slice(cut + 4)),
      ];
      want.forEach((rows, i) => {
        const line = LINES[i];
        if (line === undefined) throw new Error("no line");
        const cols = rows[0]?.length ?? 0;
        const got = rows.map(() => Array.from({ length: cols }, () => "."));
        for (const tile of INK) {
          const at = tile.map((p) => lonLat(p, facing));
          const lons = at.map((p) => p[0]);
          const lats = at.map((p) => p[1]);
          const half = (rows.length * line.step) / 2;
          if (Math.max(...lons.map(Math.abs)) > Math.PI / 2) continue;
          if (Math.max(...lats) > line.lat + half + 0.01) continue;
          if (Math.min(...lats) < line.lat - half - 0.01) continue;
          const col = (lon: number) => Math.round(lon / line.turn + cols / 2);
          const row = (lat: number) =>
            Math.round((line.lat + half - lat) / line.step);
          for (let r = row(Math.max(...lats)); r < row(Math.min(...lats)); r++)
            for (
              let c = col(Math.min(...lons));
              c < col(Math.max(...lons));
              c++
            ) {
              const cells = got[r];
              if (cells) cells[c] = "#";
            }
        }
        expect(got.map((r) => r.join(""))).toEqual(rows);
      });
    });

  it("rings its dark band with lit portholes, none behind the hatch", () => {
    // Mutation caught: a porthole left out, unlit or through the doorway.
    const lit = PARTS.filter((p) => p.flag === FLAG.emissive);
    expect(PORTHOLES).toHaveLength(11);
    expect(lit.length).toBeGreaterThanOrEqual(PORTHOLES.length);
    for (const p of lit)
      for (const q of p.points) {
        const [a, d, h] = toLocal(AT, q);
        expect(h).toBeLessThan(HULL.h);
        expect(d > 0 && Math.abs(a) < 0.9).toBe(false);
      }
  });

  it("breathes under its belly, inside the ring of its feet", () => {
    // Mutation caught: the landing light gone, or up on the hull.
    const lights = PARTS.filter((p) => p.flag >= FLAG.blink).filter(
      (p) => p.flag < FLAG.decal,
    );
    expect(lights.length).toBeGreaterThan(0);
    for (const q of lights.flatMap((p) => p.points)) {
      const [a, d, h] = toLocal(AT, q);
      expect(h).toBeLessThan(1);
      expect(Math.hypot(a, d)).toBeLessThan(2);
    }
  });
});
