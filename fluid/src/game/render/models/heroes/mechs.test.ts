/**
 * The mechs' shape tests: the head's one horn sweeps forward and up over
 * two eyes; the tank's four legs end in wheels on the floor, its lower
 * lens is the largest, each lens carries three pinholes, its tall pod is
 * split by three darker seams, and two three-fingered arms and the
 * snout's gun hang under its head; the garden robot's banded arms hang
 * almost to the floor, it stands on long banded legs and its small head
 * has two unequal lenses, of which one glows.
 */

import { describe, expect, it } from "vitest";

import { FLAG, blinkFlag, type V3 } from "../../geometry";
import { frameAt } from "../../kit";
import { partsOf, toLocal, type Part } from "../../modelChecks";
import { ROBOT_GLASS, TANK_BEZEL } from "./mechs";

const local = (p: Part): V3[] =>
  p.points.map((q) => toLocal(frameAt([0, 0, 0], 0), q));
const lo = (p: Part) => Math.min(...local(p).map((q) => q[2]));
const hi = (p: Part) => Math.max(...local(p).map((q) => q[2]));
const extent = (pts: V3[], i: 0 | 1 | 2) =>
  Math.max(...pts.map((q) => q[i])) - Math.min(...pts.map((q) => q[i]));

describe("mech hero models", () => {
  it("sweeps the head's single horn forward and up, over two eyes", () => {
    // Mutation caught: the horn swept back, or a second horn.
    const parts = partsOf("mech-head");
    const top = Math.max(...parts.map(hi));
    const horn = parts.filter((p) => hi(p) > top - 0.05);
    expect(horn).toHaveLength(1);
    const pts = local(horn[0] as Part);
    const tip = pts.reduce((m, q) => (q[2] > m[2] ? q : m));
    const root = pts.reduce((m, q) => (q[2] < m[2] ? q : m));
    expect(tip[1]).toBeGreaterThan(root[1] + 0.2);
    expect(
      parts.filter((p) => p.flag === blinkFlag(0) || p.flag === blinkFlag(1)),
    ).toHaveLength(2);
  });

  it("runs the head's grey jaw down to a long point below the eyes", () => {
    // Mutation caught: a broad bill instead of the narrow chin, or a jaw
    // that ends right below the eyes.
    const parts = partsOf("mech-head");
    const eyes = parts.filter((p) => p.flag >= FLAG.blink);
    const eyeline = Math.min(...eyes.map(lo));
    const front = parts.filter(
      (p) =>
        p.method === "loft" &&
        lo(p) < eyeline - 0.6 &&
        Math.max(...local(p).map((q) => q[1])) > 0.6,
    );
    expect(front).toHaveLength(2);
    for (const p of front) {
      const tip = local(p).filter((q) => q[2] < lo(p) + 1e-6);
      const wide = Math.max(...tip.map((q) => Math.abs(q[0])));
      expect(wide).toBeLessThan(0.04);
    }
  });

  it("stands the tank on four wheels and makes its lower lens the largest", () => {
    // Mutation caught: a leg off the floor, the lenses the wrong way round,
    // or a recipe that ignores `r` (measured from the built glow discs, not
    // read off the table, so a fixed radius cannot pass).
    const wheels = partsOf("spider-tank").filter(
      (p) => p.method === "extrude" && lo(p) < 1e-4,
    );
    expect(wheels).toHaveLength(4);
    const lenses = partsOf("spider-tank").filter((p) => p.flag >= FLAG.blink);
    expect(lenses).toHaveLength(3);
    const radius = (p: Part) => extent(local(p), 0) / 2;
    const height = (p: Part) => (lo(p) + hi(p)) / 2;
    const lowest = [...lenses].sort((x, y) => height(x) - height(y))[0];
    if (lowest === undefined) throw new Error("no lens");
    for (const l of lenses)
      if (l !== lowest) expect(radius(lowest)).toBeGreaterThan(radius(l));
  });

  it("gives each of the tank's lenses three dark pinholes on its front", () => {
    // Mutation caught: a lens without its pinholes, or pinholes left
    // behind the glow where the lens hides them.
    const parts = partsOf("spider-tank");
    const lenses = parts.filter((p) => p.flag >= FLAG.blink);
    expect(lenses).toHaveLength(3);
    for (const lens of lenses) {
      const l = local(lens);
      const front = Math.max(...l.map((q) => q[1]));
      const within = (q: V3) =>
        q[0] >= Math.min(...l.map((x) => x[0])) - 1e-6 &&
        q[0] <= Math.max(...l.map((x) => x[0])) + 1e-6 &&
        q[2] >= lo(lens) - 1e-6 &&
        q[2] <= hi(lens) + 1e-6;
      // Named by their own colour (the bezel black), then placed by the
      // lens they sit on.
      const pins = parts.filter(
        (p) =>
          p !== lens &&
          p.flag < FLAG.blink &&
          p.tint?.every((c, i) => c === TANK_BEZEL[i]) === true &&
          local(p).every((q) => q[1] >= front - 1e-6 && within(q)),
      );
      expect(pins).toHaveLength(3);
    }
  });

  it("builds the tank's tall pod in panels split by three darker seams", () => {
    // Mutation caught: the pod back to one smooth shell, a seam the same
    // shade as its panels, or a pod squashed wider than it is tall.
    const bands = partsOf("spider-tank")
      .filter((p) => {
        const l = local(p);
        const d =
          (Math.min(...l.map((q) => q[1])) + Math.max(...l.map((q) => q[1]))) /
          2;
        return p.method === "lathe" && d < -0.3 && extent(l, 0) > 1;
      })
      .sort((x, y) => lo(x) - lo(y));
    expect(bands.length).toBeGreaterThanOrEqual(6);
    const bright = (p: Part) =>
      (p.tint ?? [0, 0, 0]).reduce((n, c) => n + c, 0);
    const seams = bands.filter((b, i) => {
      const [below, above] = [bands[i - 1], bands[i + 1]];
      return (
        below !== undefined &&
        above !== undefined &&
        bright(b) < bright(below) &&
        bright(b) < bright(above)
      );
    });
    expect(seams).toHaveLength(3);
    const pts = bands.flatMap(local);
    const tall =
      Math.max(...pts.map((q) => q[2])) - Math.min(...pts.map((q) => q[2]));
    expect(tall).toBeGreaterThan(extent(pts, 0) * 1.0);
  });

  it("hangs two three-fingered arms and the snout's gun under the tank's head", () => {
    // Mutation caught: an arm missing, a hand with two fingers, or the gun
    // back on the roof.
    const parts = partsOf("spider-tank");
    const front = (p: Part) => Math.max(...local(p).map((q) => q[1]));
    const fingers = parts.filter(
      (p) =>
        p.method === "extrude" &&
        front(p) > 1.55 &&
        hi(p) < 0.9 &&
        extent(local(p), 0) < 0.04,
    );
    for (const sign of [-1, 1])
      expect(
        fingers.filter((p) => Math.sign(local(p)[0]?.[0] ?? 0) === sign),
      ).toHaveLength(3);
    const lenses = parts.filter((p) => p.flag >= FLAG.blink);
    const lowestLens = Math.min(...lenses.map(lo));
    const guns = parts.filter(
      (p) =>
        p.method === "cylinderAlong" &&
        hi(p) < lowestLens &&
        front(p) > 1.25 &&
        local(p).every((q) => Math.abs(q[0]) < 0.1),
    );
    expect(guns).toHaveLength(1);
  });

  it("hangs the garden robot's two banded arms almost to the floor beside its body", () => {
    // Mutation caught: thin or short arms (a hand 0.2 m higher lifts the
    // fingers from 0.1 m to 0.3 m), one arm missing, or an arm that runs
    // into the body.
    const parts = partsOf("garden-robot");
    const mid = (p: Part, i: 0 | 1 | 2) => {
      const v = local(p).map((q) => q[i]);
      return (Math.min(...v) + Math.max(...v)) / 2;
    };
    const body = parts.filter(
      (p) =>
        p.method === "lathe" &&
        Math.abs(mid(p, 0)) < 1e-6 &&
        lo(p) > 1.9 &&
        lo(p) < 2.6 &&
        hi(p) < 2.945,
    );
    const half = Math.max(...body.map((p) => extent(local(p), 0))) / 2;
    expect(half).toBeGreaterThan(0.45);
    for (const sign of [-1, 1]) {
      const side = parts.filter((p) => sign * mid(p, 0) > 0.6);
      const bands = side.filter(
        (p) =>
          p.method === "lathe" && extent(local(p), 0) > 0.29 && lo(p) < 2.6,
      );
      expect(bands).toHaveLength(8);
      for (const b of bands.filter((p) => mid(p, 2) < 2.5))
        expect(Math.min(...local(b).map((q) => sign * q[0]))).toBeGreaterThan(
          half,
        );
      expect(Math.max(...bands.map(hi))).toBeGreaterThan(2.7);
      const reach = Math.min(...side.map(lo));
      expect(reach).toBeGreaterThan(0.05);
      expect(reach).toBeLessThan(0.15);
    }
  });

  it("stands the garden robot on two long banded legs", () => {
    // Mutation caught: the stubby block legs, or a leg missing.
    const parts = partsOf("garden-robot");
    for (const sign of [-1, 1]) {
      const bands = parts.filter((p) => {
        const a = local(p).map((q) => sign * q[0]);
        const mid = (Math.min(...a) + Math.max(...a)) / 2;
        return (
          p.method === "lathe" &&
          mid > 0.19 &&
          mid < 0.257 &&
          hi(p) < 1.7 &&
          extent(local(p), 0) > 0.29
        );
      });
      expect(bands).toHaveLength(6);
      expect(
        Math.max(...bands.map(hi)) - Math.min(...bands.map(lo)),
      ).toBeCloseTo(1.5, 1);
    }
  });

  it("gives the garden robot a small head with two unequal lenses off its middle, of which the larger glows", () => {
    // Mutation caught: a second glowing eye, one centred eye, two alike, or
    // the glow in the small one.
    const parts = partsOf("garden-robot");
    const glowing = parts.filter((p) => p.flag >= FLAG.blink);
    const glass = parts.filter((p) =>
      p.tint?.every((c, i) => c === ROBOT_GLASS[i]),
    );
    expect(glowing).toHaveLength(1);
    expect(glass).toHaveLength(1);
    const [big, small] = [glowing[0] as Part, glass[0] as Part];
    expect(extent(local(big), 0)).toBeGreaterThan(
      1.4 * extent(local(small), 0),
    );
    const at = (p: Part) => {
      const a = local(p).map((q) => q[0]);
      return (Math.min(...a) + Math.max(...a)) / 2;
    };
    expect(at(big) - at(small)).toBeGreaterThan(0.1);
    expect(Math.abs(at(big) + at(small))).toBeGreaterThan(0.05);
    const head = parts.filter((p) => p.method === "lathe" && hi(p) > 3.43);
    const wide = Math.max(...head.map((p) => extent(local(p), 0)));
    expect(wide).toBeLessThan(0.32);
  });
});
