/**
 * The gear curios' shape tests: what `curioModels.test.ts` does not check
 * for every kind. The light sword keeps its seven grip ribs on the lower
 * half of the hilt and its red button on the clamp in every variant,
 * lying or upright; lying in its cradle nothing rises over the prongs;
 * upright, the blade stands on the emitter at least 0.85 m long and the
 * blue and the green sword differ only in the blade's tint. The pistol's
 * glowing chamber sits on the body's top and is its highest part, three
 * steady lenses lie in its front and a red display behind the chamber. The
 * gadget is a drum on its edge between a round foot and a cluster of balls,
 * red fronds on its front, and the cluster stands on three feet. The meter carries four wing lights on each wing, at
 * mirrored places, whose groups rise from the hinge to the tip, so the
 * chase climbs both wings together.
 */

import { describe, expect, it } from "vitest";

import { createBuilder, FLAG, type V3 } from "../../geometry";
import { createKit, frameAt } from "../../kit";
import { LOOK, type Rgb } from "../../looks";
import {
  recordingKitAt,
  shape,
  toLocal,
  touching,
  type Part,
} from "../../modelChecks";
import { surfaces } from "../common";
import { buildCurio, buildCurioMesh } from ".";
import { curioHalf, facetTint } from "./common";
import {
  GADGET,
  GADGET_GREY,
  GADGET_PINK,
  GADGET_RED,
  GADGET_SKIN,
  HILT,
  PISTOL,
  SWORD,
} from "./gear";

/** A curio's recorded parts, built at the origin. */
function partsOf(
  kind: "light-sword" | "green-pistol" | "pink-gadget" | "wing-meter",
  variant: number,
): Part[] {
  const parts: Part[] = [];
  buildCurio(recordingKitAt(createBuilder(), parts), kind, variant, LOOK);
  return parts;
}

/** A part's points in the recipe's local `[a, d, h]`. */
const local = (p: Part): V3[] =>
  p.points.map((q) => toLocal(frameAt([0, 0, 0], 0), q));

/** The bounds of a part in local `[a, d, h]`. */
function bounds(p: Part): { lo: V3; hi: V3 } {
  const ps = local(p);
  const lo = (k: 0 | 1 | 2) => Math.min(...ps.map((q) => q[k]));
  const hi = (k: 0 | 1 | 2) => Math.max(...ps.map((q) => q[k]));
  return { lo: [lo(0), lo(1), lo(2)], hi: [hi(0), hi(1), hi(2)] };
}

/** The middle of a part's local bounds. */
function centre(p: Part): V3 {
  const { lo, hi } = bounds(p);
  return [(lo[0] + hi[0]) / 2, (lo[1] + hi[1]) / 2, (lo[2] + hi[2]) / 2];
}

/** Whether a part is a light in one of the eight blink groups. */
const blinks = (p: Part) => p.flag >= FLAG.blink && p.flag < FLAG.blink + 8;

/** The parts in one tint, laid as facets or plain. */
const tinted = (parts: readonly Part[], tint: Rgb, facets = false) => {
  const want = facets ? facetTint(surfaces(LOOK), tint).tint : tint;
  return parts.filter((p) => p.tint?.join() === want.join());
};

/** Whether two parts touch, as the float check reads it. */
const meets = (p: Part, q: Part) => touching(shape(p.points), shape(q.points));

/**
 * The hilt's axis for a sword variant: `0` (`a`, lying in the cradle) or
 * `2` (`h`, upright in the stand), and where along it a distance `e` from
 * the emitter end lies.
 */
function axisOf(variant: number): { k: 0 | 2; at: (e: number) => number } {
  if (variant === 0) return { k: 0, at: (e) => HILT.length / 2 - e };
  return { k: 2, at: (e) => SWORD.standBase + HILT.length - e };
}

describe("gear curio models", () => {
  it("keeps seven ribs on the hilt's lower half and the button on its clamp, in every variant", () => {
    for (let v = 0; v < 3; v++) {
      const parts = partsOf("light-sword", v);
      const { k, at } = axisOf(v);
      // A rib is long along the hilt's axis and thin across it.
      const ribs = parts.filter((p) => {
        const { lo, hi } = bounds(p);
        const across = ([0, 1, 2] as const).filter((j) => j !== k);
        return (
          p.flag === FLAG.lit &&
          Math.abs(hi[k] - lo[k] - HILT.rib.length) < 1e-6 &&
          across.every((j) => hi[j] - lo[j] < 0.012)
        );
      });
      expect(ribs, `variant ${String(v)}`).toHaveLength(7);
      // The lower half is the half away from the emitter end.
      const [h0, h1] = [at(HILT.length / 2), at(HILT.length)].sort(
        (x, y) => x - y,
      );
      for (const r of ribs) {
        const { lo, hi } = bounds(r);
        expect(lo[k]).toBeGreaterThanOrEqual((h0 ?? 0) - 1e-6);
        expect(hi[k]).toBeLessThanOrEqual((h1 ?? 0) + 1e-6);
      }
      // The clamp is the lit box spanning the clamp's stretch of the axis;
      // the button is a small part in that stretch that stands proud of
      // it and touches it.
      const [c0, c1] = [at(HILT.clamp[1]), at(HILT.clamp[0])];
      const clamp = parts.filter((p) => {
        const { lo, hi } = bounds(p);
        return (
          p.method === "box" &&
          Math.abs(lo[k] - c0) < 1e-6 &&
          Math.abs(hi[k] - c1) < 1e-6
        );
      });
      expect(clamp, `variant ${String(v)}`).toHaveLength(1);
      const band = clamp[0];
      if (!band) throw new Error("no clamp");
      const outer = bounds(band).hi[v === 0 ? 2 : 1];
      const buttons = parts.filter((p) => {
        const c = centre(p);
        const { lo, hi } = bounds(p);
        const small = ([0, 1, 2] as const).every((j) => hi[j] - lo[j] < 0.012);
        return (
          small && c[k] > c0 && c[k] < c1 && hi[v === 0 ? 2 : 1] > outer + 1e-3
        );
      });
      expect(buttons, `variant ${String(v)}`).toHaveLength(1);
      const button = buttons[0];
      if (!button) throw new Error("no button");
      expect(meets(button, band)).toBe(true);
    }
  });

  it("lies in its cradle with nothing over the prongs, its eye the one light", () => {
    const parts = partsOf("light-sword", 0);
    const { top } = curioHalf("light-sword", 0);
    const hs = parts.flatMap(local).map((p) => p[2]);
    expect(Math.max(...hs)).toBeLessThanOrEqual(top + 1e-9);
    const lights = parts.filter(blinks);
    expect(lights).toHaveLength(1);
    expect(lights[0]?.flag).toBe(FLAG.blink);
  });

  it("stands the blade on the emitter, and the blue and green swords differ only in its tint", () => {
    for (const v of [1, 2]) {
      const parts = partsOf("light-sword", v);
      const lights = parts.filter(blinks);
      expect(lights, `variant ${String(v)}`).toHaveLength(1);
      const blade = lights[0];
      if (!blade) throw new Error("no blade");
      expect(blade.flag).toBe(FLAG.blink);
      const { lo, hi } = bounds(blade);
      expect(hi[2] - lo[2]).toBeGreaterThanOrEqual(0.85);
      const emitterTop = SWORD.standBase + HILT.length;
      expect(lo[2]).toBeCloseTo(emitterTop, 6);
      const hosts = parts.filter(
        (p) => p.flag === FLAG.lit && bounds(p).hi[2] >= emitterTop - 1e-6,
      );
      expect(hosts.some((p) => meets(blade, p))).toBe(true);
    }
    const strip = (ps: Part[]) =>
      ps.map((p) => ({ method: p.method, flag: p.flag, points: p.points }));
    expect(strip(partsOf("light-sword", 2))).toEqual(
      strip(partsOf("light-sword", 1)),
    );
    // The instanced mesh is the hilt in its stand, the same for both; the
    // whole sword differs in its blade.
    expect(buildCurioMesh("light-sword", 2, LOOK)).toEqual(
      buildCurioMesh("light-sword", 1, LOOK),
    );
    const whole = (variant: number) => {
      const b = createBuilder();
      buildCurio((f) => createKit(b, f), "light-sword", variant, LOOK);
      return b.build();
    };
    const blue = whole(1);
    const green = whole(2);
    expect(green.count).toBe(blue.count);
    expect(Array.from(green.vertices)).not.toEqual(Array.from(blue.vertices));
  });

  it("sets the pistol's glowing chamber on the body's top as its highest part", () => {
    const parts = partsOf("green-pistol", 0);
    // The dome and the fluid's dark foot round it, in one group: a steady
    // foot is brighter than the dome at the low point of its breath.
    const lights = parts.filter(blinks);
    expect(lights).toHaveLength(2);
    expect(new Set(lights.map((p) => p.flag)).size).toBe(1);
    const [bulb, foot] = lights;
    for (const i of [0, 1, 2] as const)
      expect(foot?.tint?.[i]).toBeLessThan((bulb?.tint?.[i] ?? 0) / 2);
    if (!bulb) throw new Error("no bulb");
    const { lo, hi } = bounds(bulb);
    expect(lo[2]).toBeCloseTo(PISTOL.body.h[1], 6);
    expect(lo[0]).toBeGreaterThan(PISTOL.body.a[0]);
    expect(hi[0]).toBeLessThan(PISTOL.body.a[1]);
    const others = parts.filter((p) => p !== bulb);
    for (const p of others) expect(bounds(p).hi[2]).toBeLessThan(hi[2] - 1e-3);
    expect(hi[2]).toBeCloseTo(curioHalf("green-pistol", 0).top, 6);
  });

  it("puts three steady green lenses in the pistol's front and a steady red display behind its dome", () => {
    // Mutation caught: a barrel back on the front, a lens missing, or the
    // display or a lens breathing with the dome.
    const parts = partsOf("green-pistol", 0);
    const steady = parts.filter((p) => p.flag === FLAG.signal);
    const more = (p: Part, i: 0 | 1, j: 0 | 1) =>
      (p.tint?.[i] ?? 0) > 3 * (p.tint?.[j] ?? 0);
    const front = PISTOL.body.a[1];
    const lenses = steady.filter(
      (p) => more(p, 1, 0) && centre(p)[0] > front - 0.02,
    );
    expect(lenses).toHaveLength(3);
    const ds = lenses.map((p) => centre(p)[1]).sort((x, y) => x - y);
    expect(ds[0]).toBeCloseTo(-PISTOL.lens.apart, 6);
    expect(ds[1]).toBeCloseTo(0, 6);
    expect(ds[2]).toBeCloseTo(PISTOL.lens.apart, 6);
    const ahead = Math.max(...parts.map((p) => bounds(p).hi[0]));
    for (const p of lenses) {
      expect(centre(p)[2]).toBeGreaterThan(PISTOL.body.h[0]);
      expect(bounds(p).hi[2]).toBeLessThan(PISTOL.body.h[1]);
      expect(ahead - bounds(p).hi[0]).toBeLessThan(0.012);
    }
    const display = steady.filter((p) => more(p, 0, 1));
    expect(display).toHaveLength(1);
    const red = bounds(display[0] ?? lenses[0]!);
    expect(red.hi[0]).toBeLessThan(
      PISTOL.chamber.a - PISTOL.chamber.collar[0][0],
    );
    expect(red.hi[2]).toBeGreaterThan(PISTOL.body.h[1] + 1e-3);
    expect(red.hi[2]).toBeLessThan(PISTOL.body.h[1] + 0.005);
  });

  it("runs the pistol's box over into a grip that leans down and back to just over the surface", () => {
    // Mutation caught: the grip upright, cut short, or left out.
    const parts = partsOf("green-pistol", 0);
    const points = parts.flatMap(local);
    const back = points.filter((p) => p[0] < -0.09);
    expect(back.length).toBeGreaterThan(0);
    const low = Math.min(...back.map((p) => p[2]));
    expect(low).toBeGreaterThan(0);
    expect(low).toBeLessThan(0.005);
    expect(Math.max(...back.map((p) => p[2]))).toBeLessThan(PISTOL.body.h[1]);
    // Only the stand under the front touches the surface.
    const stands = parts.filter((p) => bounds(p).lo[2] < 1e-6);
    expect(stands).toHaveLength(1);
    expect(centre(stands[0]!)[0]).toBeGreaterThan(0);
  });

  it("builds the gadget from the ground up: foot, cradle, drum on its edge, neck and balls", () => {
    // Mutation caught: the drum lying flat, a part left out or standing in
    // the wrong order, or the balls drawn as one bulb.
    for (const [v, balls] of [
      [0, 11],
      [1, 27],
    ] as const) {
      const parts = partsOf("pink-gadget", v);
      const label = `variant ${String(v)}`;
      expect(tinted(parts, GADGET_PINK, true), label).toHaveLength(balls);
    }
    const parts = partsOf("pink-gadget", 0);
    const { top } = curioHalf("pink-gadget", 0);
    const drum = tinted(parts, GADGET_SKIN)
      .map(bounds)
      .find(({ lo, hi }) => Math.abs(hi[0] - lo[0] - 2 * GADGET.drum.r) < 1e-3);
    if (!drum) throw new Error("no drum");
    // On its edge: as high as it is wide, and about half as thick.
    expect(drum.hi[2] - drum.lo[2]).toBeCloseTo(2 * GADGET.drum.r, 3);
    expect(drum.hi[1] - drum.lo[1]).toBeLessThan(1.2 * GADGET.drum.r);
    expect(drum.lo[2]).toBeGreaterThan(0.02);
    const pink = tinted(parts, GADGET_PINK, true).map(bounds);
    expect(Math.min(...pink.map((b) => b.lo[2]))).toBeGreaterThan(drum.hi[2]);
    expect(Math.max(...pink.map((b) => b.hi[2]))).toBeCloseTo(top, 6);
    // The cradle holds the drum's lower side and leaves its upper one free.
    const cradle = tinted(parts, GADGET_GREY).filter(
      (p) => p.method === "extrude" && bounds(p).hi[0] - bounds(p).lo[0] > 0.08,
    );
    expect(cradle).toHaveLength(1);
    const holds = bounds(cradle[0]!);
    expect(holds.lo[2]).toBeLessThan(drum.lo[2]);
    expect(holds.hi[2]).toBeLessThan(GADGET.drum.h);
  });

  it("spreads the gadget's red fronds like a star out of its drum's front", () => {
    // Mutation caught: the fronds on the back, lying in the face, or all
    // to one side.
    for (const [v, n] of [
      [0, 12],
      [1, 21],
    ] as const)
      expect(tinted(partsOf("pink-gadget", v), GADGET_RED)).toHaveLength(n);
    const fronds = tinted(partsOf("pink-gadget", 0), GADGET_RED);
    const [, face] = GADGET.drum.d;
    const quarters = new Set<string>();
    for (const p of fronds) {
      const tip = local(p).reduce((far, q) =>
        Math.hypot(q[0], q[2] - GADGET.drum.h) >
        Math.hypot(far[0], far[2] - GADGET.drum.h)
          ? q
          : far,
      );
      expect(tip[1]).toBeGreaterThan(face + 0.005);
      expect(Math.hypot(tip[0], tip[2] - GADGET.drum.h)).toBeLessThan(
        GADGET.drum.r,
      );
      quarters.add(`${String(tip[0] > 0)},${String(tip[2] > GADGET.drum.h)}`);
    }
    expect(quarters.size).toBe(4);
  });

  it("stands the gadget cluster on three round feet", () => {
    const parts = partsOf("pink-gadget", 1);
    const feet = tinted(parts, GADGET_GREY).filter(
      (p) => p.method === "lathe" && Math.abs(bounds(p).lo[2]) < 1e-9,
    );
    expect(feet).toHaveLength(3);
    const as = feet.map((p) => centre(p)[0]).sort((x, y) => x - y);
    expect(as[0]).toBeCloseTo(-0.12, 6);
    expect(as[1]).toBeCloseTo(0, 6);
    expect(as[2]).toBeCloseTo(0.12, 6);
  });

  it("carries four wing lights on each wing, their chase climbing from the hinge to the tips on both at once", () => {
    // Mutation caught: a light missing or on the wrong wing, the old
    // jumping order, the groups falling from root to tip, or the two
    // wings out of step or out of mirror.
    const parts = partsOf("wing-meter", 0);
    const lights = parts.filter(blinks);
    expect(lights).toHaveLength(8);
    // A wing is a long lit extrusion on one side of the body.
    const wings = parts.filter((p) => {
      const { lo, hi } = bounds(p);
      return (
        p.method === "extrude" && p.flag === FLAG.lit && hi[0] - lo[0] > 0.08
      );
    });
    expect(wings).toHaveLength(2);
    const side = (p: Part) => Math.sign(centre(p)[0]);
    // Each wing's lights from the root (nearest the body's middle) out to
    // the tip.
    const fromRoot = (dir: number) =>
      lights
        .filter((p) => side(p) === dir)
        .sort((p, q) => Math.abs(centre(p)[0]) - Math.abs(centre(q)[0]));
    const left = fromRoot(-1);
    const right = fromRoot(1);
    expect(left).toHaveLength(4);
    expect(right).toHaveLength(4);
    const group = (p: Part) => p.flag - FLAG.blink;
    expect(left.map(group)).toEqual([0, 1, 2, 3]);
    for (const row of [left, right]) {
      for (let i = 1; i < row.length; i++) {
        const [p, q] = [row[i - 1], row[i]];
        if (!p || !q) throw new Error("no light");
        expect(group(q)).toBeGreaterThan(group(p));
        expect(centre(q)[2]).toBeGreaterThan(centre(p)[2]);
      }
    }
    right.forEach((p, i) => {
      const twin = left[i];
      if (!twin) throw new Error("no twin");
      expect(group(p)).toBe(group(twin));
      const [a, d, h] = centre(p);
      const [ta, td, th] = centre(twin);
      expect(a).toBeCloseTo(-ta, 9);
      expect(d).toBeCloseTo(td, 9);
      expect(h).toBeCloseTo(th, 9);
    });
    for (const p of lights) {
      const wing = wings.find((w) => side(w) === side(p));
      if (!wing) throw new Error("no wing");
      expect(meets(p, wing)).toBe(true);
      expect(centre(p)[1]).toBeGreaterThan(0);
    }
  });
});
