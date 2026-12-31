/**
 * The recruit's fighter's shape test: it fits its pad's envelope, keeps the
 * proportions it is known by, stands on its feet alone, and leaves the room
 * under it that the player may walk in.
 */

import { describe, expect, it } from "vitest";

import { HERO_WALK_UNDER, heroBlockers } from "../../../world/footprints";
import { LOOK } from "../../looks";
import {
  add,
  boxOfParts,
  expectBox,
  heroAt,
  inked,
  partsOf,
  placeParts,
  scale,
  toLocal,
} from "../../modelChecks";
import { frameAt, turnPoint } from "../../kit";
import type { V3 } from "../../geometry";
import { surfaces } from "../common";
import { facetTint } from "../curios/common";
import { ENGINE_BLUE, STAR_INK, STRIPES } from "./fighter";

const parts = partsOf("recruit-fighter");
const local = (p: V3) => toLocal(frameAt([0, 0, 0], 0), p);
/** Every point of the ship as `[a, d, h]`. */
const points = parts.flatMap((p) => p.points.map(local));
/** Where the parts of one colour lie. */
const boxOf = (tint: readonly number[]) => boxOfParts(inked(parts, tint));
const paint = (tint: (typeof STRIPES)[number]) =>
  facetTint(surfaces(LOOK), tint).tint;

describe("the recruit's fighter", () => {
  it("lies on its pad in its envelope, longer than wide and wider than high", () => {
    // Mutation caught: a wrong size, or the ship squashed or stretched off
    // the proportions it is known by (1 to 0.8 to 0.6).
    const box = boxOfParts(parts);
    expectBox(box, [10, 12.5], [0, 7.3]);
    const [wide, long] = [box.a, box.d].map(([lo, hi]) => hi - lo);
    expect((wide ?? 0) / (long ?? 1)).toBeCloseTo(0.8, 1);
    expect(7.3 / (long ?? 1)).toBeCloseTo(0.6, 1);
  });

  it("mirrors left and right", () => {
    // Mutation caught: a part built on one side only or off its place.
    const key = (a: number, d: number, h: number) =>
      [a, d, h].map((x) => Math.round(x * 100) + 0).join();
    const near = new Set(
      points.flatMap(([a, d, h]) =>
        [-0.004, 0.004].flatMap((i) =>
          [-0.004, 0.004].flatMap((j) =>
            [-0.004, 0.004].map((l) => key(a + i, d + j, h + l)),
          ),
        ),
      ),
    );
    for (const [a, d, h] of points)
      expect(near.has(key(-a, d, h)), [a, d, h].join()).toBe(true);
  });

  it("has an engine with a blue light at each of its four corners", () => {
    // Mutation caught: an engine left out, or its light at the front or in
    // the old orange.
    const lights = inked(parts, ENGINE_BLUE).map((p) => {
      const mid = p.points
        .map(local)
        .reduce((sum, q) => add(sum, scale(q, 1 / p.points.length)), [
          0, 0, 0,
        ] as V3);
      expect(mid[1]).toBeLessThan(-4);
      return `${mid[0] < 0 ? "left" : "right"} ${mid[2] < 3.65 ? "low" : "high"}`;
    });
    expect([...new Set(lights)].sort()).toEqual([
      "left high",
      "left low",
      "right high",
      "right low",
    ]);
  });

  it("reaches out with a narrow nose far ahead of its engines", () => {
    // Mutation caught: the cockpit shortened or widened into a wedge.
    const nose = points.filter(([, d]) => d > 1.5);
    const tip = Math.max(...nose.map(([, d]) => d));
    expect(tip).toBeGreaterThan(5.5);
    expect(Math.max(...nose.map(([a]) => Math.abs(a)))).toBeLessThan(1.7);
  });

  it("wears its star and its two stripes on both rims, the red one on top", () => {
    // Mutation caught: a star or a stripe on one side only, sunk into the
    // rim, or the stripes swapped.
    const [red, blue] = STRIPES;
    for (const tint of [STAR_INK, paint(red), paint(blue)]) {
      const box = boxOf(tint);
      expect(box.a[0]).toBeLessThan(-4.5);
      expect(box.a[1]).toBeGreaterThan(4.5);
    }
    expect(boxOf(paint(red)).h[0]).toBeGreaterThan(boxOf(paint(blue)).h[1]);
    const star = boxOf(STAR_INK).h;
    expect((star[0] + star[1]) / 2).toBeCloseTo(3.775, 2);
  });

  it("stands on four feet and nothing else", () => {
    // Mutation caught: a foot left out, or an engine sunk into the floor.
    const feet = new Set(
      points
        .filter(([, , h]) => h < 0.05)
        .map(([a, d]) => `${String(a > 0)} ${String(d > -2.3)}`),
    );
    expect(feet.size).toBe(4);
    const low = parts.filter((p) => p.points.some((q) => local(q)[2] < 0.05));
    expect(low).toHaveLength(4);
  });

  it.each([0, 1, 2, 3])(
    "blocks the player wherever it comes down lower than a head, and only near there, at turn %i",
    (turn) => {
      // Mutation caught: a solid moved, left out or not turned with the ship,
      // so the player walks through an engine, or the whole pad blocked again.
      const hero = { ...heroAt("recruit-fighter"), x: 0, y: 0, turn };
      const boxes = heroBlockers(hero);
      expect(boxes).toHaveLength(4);
      const held = ([x, , z]: V3) =>
        boxes.some((b) => x > b.x0 && x < b.x1 && z > b.z0 && z < b.z1);
      const between = (a: V3, b: V3, t: number) =>
        add(scale(a, 1 - t), scale(b, t));
      const low: string[] = [];
      const n = 12;
      for (const p of placeParts(parts, turn, [0, 0, 0]))
        for (let t = 0; t + 2 < p.points.length; t += 3) {
          const [a, b, c] = p.points.slice(t, t + 3);
          if (!a || !b || !c) continue;
          if (Math.min(a[1], b[1], c[1]) >= HERO_WALK_UNDER) continue;
          const spots: V3[] = [];
          for (let i = 0; i <= n; i++)
            for (let j = 0; i + j <= n; j++)
              spots.push(
                add(
                  add(scale(a, i / n), scale(b, j / n)),
                  scale(c, (n - i - j) / n),
                ),
              );
          // Where an edge passes the head's height: the low part's outermost
          // points, which the grid above can miss.
          for (const [q, r] of [
            [a, b],
            [b, c],
            [c, a],
          ] as const)
            if (q[1] < HERO_WALK_UNDER !== r[1] < HERO_WALK_UNDER) {
              const at = (HERO_WALK_UNDER - q[1]) / (r[1] - q[1]);
              const [x, , z] = between(q, r, at);
              spots.push([x, HERO_WALK_UNDER - 1e-6, z]);
            }
          for (const q of spots)
            if (q[1] < HERO_WALK_UNDER && !held(q))
              low.push(q.map((x) => x.toFixed(3)).join());
        }
      expect(low.slice(0, 5)).toEqual([]);
      // The middle of the pad, right under the belly, is free.
      expect(held([0, 0, 0])).toBe(false);
      expect(held(turnPoint([0, 0, -5], turn))).toBe(false);
    },
  );
});
