/**
 * The water cup's shape test: a clear tapered cup of pale bars, its water
 * closed on every side and well under the rim, and the rings that a thud
 * lifts out of it.
 */

import { describe, expect, it } from "vitest";

import type { Curio } from "../../../world/types";
import { CELL } from "../../../world/units";
import { LOOK } from "../../looks";
import {
  boxOfParts,
  curioPartsOf,
  expectBox,
  inked,
  positions,
} from "../../modelChecks";
import { poseKey } from "../common";
import {
  CUP,
  LINE_TINT,
  RING_TINT,
  WATER_SIDE,
  WATER_TOP,
  cupMovers,
  ripplePose,
} from "./cup";
import { GLASS_EDGE } from "./finds";

const parts = curioPartsOf("water-cup");
const glass = inked(parts, GLASS_EDGE);
const r = (p: readonly number[]) => Math.hypot(p[0]!, p[2]!);

/** The crests of the rings, by their radius from the middle outwards. */
const rings = inked(parts, RING_TINT).map((p) => {
  const top = Math.max(...p.points.map((q) => q[1]));
  const crest = p.points.filter((q) => q[1] > top - 1e-6);
  return { top, foot: Math.min(...p.points.map((q) => q[1])), crest, p };
});

describe("the water cup", () => {
  it("stands on its host in its size", () => {
    // Mutation caught: a wrong size.
    expectBox(boxOfParts(parts), [0.08, 0.08], [0, 0.11]);
  });

  it("is a tapered cup of bars that all end in both its hoops", () => {
    // Mutation caught: an upright that stops short of the rim or the foot,
    // or a cup as wide at its foot as at its rim.
    const hoops = glass.filter((p) => p.method === "ring");
    const uprights = glass.filter((p) => p.method !== "ring");
    expect(hoops).toHaveLength(2);
    expect(uprights).toHaveLength(4);
    const [foot, rim] = [...hoops].sort(
      (a, b) => a.points[0]![1] - b.points[0]![1],
    );
    const middle = (p: (typeof hoops)[number]) => {
      const rs = p.points.map(r);
      return (Math.min(...rs) + Math.max(...rs)) / 2;
    };
    expect(2 * middle(rim!)).toBeCloseTo(0.075, 2);
    expect(2 * middle(foot!)).toBeCloseTo(0.055, 2);
    const heights = (p: (typeof hoops)[number]) => p.points.map((q) => q[1]);
    for (const u of uprights) {
      expect(Math.min(...heights(u))).toBeLessThan(Math.max(...heights(foot!)));
      expect(Math.max(...heights(u))).toBeGreaterThan(
        Math.min(...heights(rim!)),
      );
      // It leans with the wall: further out at the rim than at the foot.
      const low = u.points.filter((q) => q[1] < 0.02).map(r);
      const high = u.points.filter((q) => q[1] > 0.09).map(r);
      expect(Math.min(...high)).toBeGreaterThan(Math.max(...low));
    }
  });

  it("has a bar down both its edges at every quarter turn, on the hoops' corners", () => {
    // Mutation caught: uprights at the quarters, which leave the cup's two
    // edges open from the front, or a hoop that turns no corner there.
    const angle = (p: readonly number[]) => Math.atan2(p[0]!, p[2]!);
    const off = (a: number, step: number) =>
      Math.abs(a / step - Math.round(a / step)) * step;
    const uprights = glass.filter((p) => p.method !== "ring");
    const sides = uprights.map((p) => {
      const x = p.points.reduce((sum, q) => sum + q[0], 0);
      const z = p.points.reduce((sum, q) => sum + q[2], 0);
      expect(off(Math.atan2(x, z), Math.PI / 2)).toBeLessThan(1e-6);
      return Math.round(Math.atan2(x, z) / (Math.PI / 2) + 4) % 4;
    });
    expect([...sides].sort()).toEqual([0, 1, 2, 3]);
    for (const hoop of glass.filter((p) => p.method === "ring"))
      for (let i = 0; i < 4; i++)
        expect(
          hoop.points.some((q) => {
            const d = angle(q) - (i * Math.PI) / 2;
            return Math.abs(Math.sin(d / 2)) < 1e-6;
          }),
        ).toBe(true);
  });

  it("draws a pale line where the surface meets the wall", () => {
    // Mutation caught: no line, one on the water's face, or one through the
    // wall.
    const lines = inked(parts, LINE_TINT);
    expect(lines).toHaveLength(1);
    const rs = lines[0]!.points.map(r);
    const hs = lines[0]!.points.map((q) => q[1]);
    expect(Math.min(...rs)).toBeGreaterThan(CUP.waterR - 0.0005);
    expect(Math.max(...rs)).toBeLessThan(0.0355);
    expect((Math.min(...hs) + Math.max(...hs)) / 2).toBeCloseTo(WATER_TOP, 6);
  });

  it("stands on a clear foot, with the water well over it", () => {
    // Mutation caught: water down to the desk, or something solid in the
    // foot that reads as water.
    const water = inked(parts, WATER_SIDE);
    const low = Math.min(...water.flatMap((p) => p.points.map((q) => q[1])));
    expect(low).toBeGreaterThanOrEqual(0.016);
    expect(low).toBeLessThanOrEqual(0.018);
    for (const p of parts) {
      if (p.method === "ring" || glass.includes(p)) continue;
      const hs = p.points.map((q) => q[1]);
      if (Math.min(...hs) < low) expect(Math.max(...hs)).toBeLessThan(0.005);
    }
  });

  it("holds pale water, its surface a shade lighter than its body", () => {
    // Mutation caught: a body as dark as paint, or a surface that is lost in
    // it or in the rings.
    const light = (t: readonly number[]) => (t[0]! + t[1]! + t[2]!) / 3;
    const surface = parts
      .filter((p) => p.points.every((q) => Math.abs(q[1] - WATER_TOP) < 1e-6))
      .map((p) => light(p.tint!));
    expect(light(WATER_SIDE)).toBeGreaterThan(0.48);
    expect(WATER_SIDE[2]).toBeGreaterThan(WATER_SIDE[0]);
    expect(WATER_SIDE[2] - WATER_SIDE[0]).toBeLessThan(0.15);
    expect(Math.min(...surface)).toBeGreaterThan(light(WATER_SIDE) + 0.03);
    expect(Math.max(...surface)).toBeLessThan(light(RING_TINT) - 0.2);
  });

  it("is two thirds full, its water inside the bars", () => {
    expect(WATER_TOP / 0.11).toBeCloseTo(2 / 3, 2);
    const top = parts.filter((p) =>
      p.points.every((q) => Math.abs(q[1] - WATER_TOP) < 1e-6),
    );
    // Lighter towards the middle, with no two shades on top of each other.
    const shades = top
      .map((p) => ({
        light: p.tint![1],
        r0: Math.min(...p.points.map(r)),
        r1: Math.max(...p.points.map(r)),
      }))
      .sort((a, b) => a.r1 - b.r1);
    expect(shades).toHaveLength(3);
    expect(shades[0]!.r0).toBe(0);
    for (const i of [1, 2]) {
      expect(shades[i]!.r0).toBeCloseTo(shades[i - 1]!.r1, 6);
      expect(shades[i]!.light).toBeLessThan(shades[i - 1]!.light);
    }
    expect(shades[2]!.r1).toBeCloseTo(CUP.waterR, 6);
  });

  it("keeps three round rings well under its surface at rest", () => {
    // Mutation caught: rings that show between two thuds, a ring off the
    // middle, or one that reaches the wall.
    expect(rings).toHaveLength(3);
    rings.forEach(({ top, foot, crest, p }, i) => {
      expect(top).toBeLessThan(WATER_TOP - 0.0025);
      expect(top - foot).toBeGreaterThan(0.002);
      const rs = crest.map(r);
      expect((Math.min(...rs) + Math.max(...rs)) / 2).toBeCloseTo(
        [0.3, 0.55, 0.8][i]! * CUP.waterR,
        6,
      );
      // Thin: a ring is narrower than the water between two of them.
      const all = p.points.map(r);
      expect(Math.max(...all) - Math.min(...all)).toBeLessThan(
        (0.25 * CUP.waterR) / 1.9,
      );
      expect(Math.max(...p.points.map(r))).toBeLessThan(CUP.waterR - 0.003);
    });
  });

  it("lifts every ring clear of the water at a thud and lets them die inwards", () => {
    // Mutation caught: a ring that lies in the water's face, one that jumps
    // up again, or an outer ring that outlives an inner one.
    /** How far ring `i` stands over the water at `phase`, in metres. */
    const over = (i: number, phase: number) => {
      const pose = ripplePose(phase);
      const pivot = CUP.ringFoot;
      return (
        pivot +
        (rings[i]!.top - pivot) * pose.scale +
        pose.offset[1] -
        WATER_TOP
      );
    };
    for (const i of [0, 1, 2]) {
      expect(over(i, 0)).toBeGreaterThan(0.0015);
      expect(over(i, 1)).toBeLessThanOrEqual(1e-9);
      for (let p = 0.05; p <= 1; p += 0.05)
        expect(over(i, p)).toBeLessThan(over(i, p - 0.05));
    }
    const gone = [0, 1, 2].map((i) => {
      let p = 0;
      while (p < 1 && over(i, p) > 0) p += 0.01;
      return p;
    });
    expect(gone[2]).toBeLessThan(gone[1]!);
    expect(gone[1]).toBeLessThan(gone[0]!);
    expect(gone[2]).toBeGreaterThan(0.5);
    // Nothing moves sideways, and the rings spread by under a tenth.
    expect(ripplePose(0).scale).toBeCloseTo(0.92, 9);
    expect(ripplePose(1).scale).toBeCloseTo(1, 9);
    for (const p of [0, 0.5, 1])
      expect(ripplePose(p)).toMatchObject({ yaw: 0, stretch: 1 });
  });

  it("builds the rings as one mover at the cup's own place", () => {
    const cup: Curio = {
      kind: "water-cup",
      variant: 0,
      x: 4.5,
      y: 3,
      h: 0.78,
      turn: 1,
      seed: 0,
    };
    const movers = cupMovers(cup, 6, LOOK);
    expect(movers).toHaveLength(1);
    expect(movers[0]).toMatchObject({
      key: poseKey("curios", 6),
      part: "prop",
      fixture: -1,
      rest: 1,
      bank: 0,
      pivot: [4.5 * CELL, 0.78 + CUP.ringFoot, 3 * CELL],
    });
    for (const p of positions(movers[0]!.mesh))
      expect(Math.hypot(p[0] - 4.5 * CELL, p[2] - 3 * CELL)).toBeLessThan(
        CUP.waterR,
      );
  });
});
