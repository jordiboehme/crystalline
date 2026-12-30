/**
 * The exhibits' shape tests: the hand has no light and stands open on a
 * thick round cuff, three fingers and a thumb, the rocket's hull is a chequered cigar on three bowed legs
 * whose pods stand on its plinth, and the hammer's head
 * is its true size with its crack flat on the floor and its runes cut
 * into its two long sides between the knotwork bands.
 */

import { describe, expect, it } from "vitest";

import { FLAG, type V3 } from "../../geometry";
import { DECAL_LIFT, frameAt } from "../../kit";
import { GLOWING, inked, partsOf, toLocal, type Part } from "../../modelChecks";
import { HAMMER_RUNES } from "../marks";
import { FLOOR_CRACK, HAMMER, HAMMER_HEAD, ROCKET, RUNE_INK } from "./exhibits";
import { runsOf } from "./pixels";

const local = (p: Part): V3[] =>
  p.points.map((q) => toLocal(frameAt([0, 0, 0], 0), q));
const extent = (pts: V3[], i: 0 | 1 | 2) =>
  Math.max(...pts.map((q) => q[i])) - Math.min(...pts.map((q) => q[i]));

/**
 * The head faces the runes are cut into: the two long sides (`+d` and
 * `-d`), one band each, as the original carries them.
 */
const RUNE_FACES = 2;

const same = (x: readonly number[] | null, y: readonly number[]) =>
  x !== null && x.every((v, i) => Math.abs(v - (y[i] ?? NaN)) < 1e-6);

describe("exhibit hero models", () => {
  it("builds the hand from stone alone, with no light", () => {
    // Mutation caught: a glowing part slipped into the pure-mass hero, and
    // a hand with no parts at all (the loop would pass on nothing).
    const parts = partsOf("stone-hand");
    expect(parts.length).toBeGreaterThan(0);
    for (const p of parts) expect(GLOWING, p.method).not.toContain(p.flag);
  });

  it("opens the hand over a round cuff: three fingers up, the thumb apart", () => {
    // Mutation caught: a closed fist, a finger lost or one too many, or a
    // cuff thinner than its two raised bands.
    const parts = partsOf("stone-hand");
    const tips = (from: number) =>
      parts.filter((p) => {
        const top = Math.max(...local(p).map((q) => q[2]));
        const low = Math.min(...local(p).map((q) => q[2]));
        return p.method === "loft" && low > from && top > from + 0.08;
      });
    const columns = new Set(
      tips(1.12).map((p) => {
        const a = local(p).map((q) => q[0]);
        return Math.round((Math.min(...a) + Math.max(...a)) / 0.3);
      }),
    );
    expect(columns).toEqual(new Set([-1, 0, 1]));
    const thumb = Math.max(
      ...parts.flatMap((p) => local(p).map((q) => q[0])).filter((a) => a < 0.4),
    );
    expect(thumb).toBeGreaterThan(0.28);
    const bands = parts.filter((p) => {
      const pts = local(p);
      const low = Math.min(...pts.map((q) => q[2]));
      return p.method === "lathe" && low > 0.1 && extent(pts, 0) > 0.46;
    });
    expect(bands).toHaveLength(2);
  });

  it("chequers the rocket's hull: every band alternates red and white round it, and neighbouring bands swap", () => {
    // Mutation caught: a stripe instead of a chequer (every band the same),
    // or a field that misses its neighbour and leaves a gap in the hull.
    const band = (ROCKET.h1 - ROCKET.h0) / ROCKET.bands;
    const fields = partsOf("moon-rocket").filter((p) => {
      const pts = local(p);
      const low = Math.min(...pts.map((q) => q[2]));
      return (
        p.method === "lathe" &&
        low > ROCKET.h0 - 1e-6 &&
        Math.abs(extent(pts, 2) - band) < 1e-6
      );
    });
    expect(fields).toHaveLength(ROCKET.sectors * ROCKET.bands);
    const tints = fields.map((p) => p.tint);
    const first = tints[0] ?? null;
    for (let b = 0; b < ROCKET.bands; b++)
      for (let i = 0; i < ROCKET.sectors; i++) {
        const t = tints[b * ROCKET.sectors + i] ?? null;
        expect(same(t, first ?? []), `${b},${i}`).toBe((b + i) % 2 === 0);
        const here = local(fields[b * ROCKET.sectors + i] as Part);
        const next = local(
          fields[b * ROCKET.sectors + ((i + 1) % ROCKET.sectors)] as Part,
        );
        const shared = here.filter((p) =>
          next.some((q) => Math.hypot(...p.map((v, n) => v - q[n]!)) < 1e-6),
        );
        expect(shared.length, `${b},${i}`).toBeGreaterThan(0);
      }
  });

  it("tapers the rocket's hull like a cigar, widest a third down from its tip", () => {
    // Mutation caught: a straight tube, or a hull that is fattest at its
    // foot. The hull is what lies near the axis and above the legs' roots,
    // plus its open end over the plinth.
    const pts = partsOf("moon-rocket")
      .filter((p) => p.method === "lathe")
      .map(local)
      .filter((q) => q.every((v) => Math.hypot(v[0], v[1]) < 0.2))
      .flat();
    const tall = Math.max(...pts.map((q) => q[2])) - ROCKET.plinth;
    const wide = (from: number, to: number) => {
      const at = pts.filter((q) => {
        const down = 1 - (q[2] - ROCKET.plinth) / tall;
        return down >= from && down <= to;
      });
      return 2 * Math.max(...at.map((q) => Math.hypot(q[0], q[1])));
    };
    const widest = wide(0, 1);
    expect(widest / tall).toBeGreaterThan(0.11);
    expect(widest / tall).toBeLessThan(0.14);
    expect(wide(0.28, 0.45)).toBeCloseTo(widest, 6);
    expect(wide(0, 0.16)).toBeLessThan(0.8 * widest);
    expect(wide(0.7, 1)).toBeLessThan(0.9 * widest);
    // It ends in the air between its legs.
    expect(Math.min(...pts.map((q) => q[2]))).toBeGreaterThan(
      ROCKET.plinth + 0.15 * tall,
    );
  });

  it("stands the rocket on three pods, one at its back, each joined to the hull by a bowed leg", () => {
    // Mutation caught: a pod floating over the plinth, a leg missing, one
    // that is a straight plank, or a pair at the back.
    const parts = partsOf("moon-rocket");
    const mid = (p: Part, i: 0 | 1) => {
      const v = local(p).map((q) => q[i]);
      return (Math.min(...v) + Math.max(...v)) / 2;
    };
    const pods = parts.filter(
      (p) => p.method === "lathe" && Math.hypot(mid(p, 0), mid(p, 1)) > 0.3,
    );
    expect(pods).toHaveLength(3);
    for (const p of pods)
      expect(Math.min(...local(p).map((q) => q[2]))).toBeCloseTo(
        ROCKET.plinth,
        4,
      );
    expect(pods.filter((p) => mid(p, 1) < -0.3)).toHaveLength(1);
    expect(pods.filter((p) => mid(p, 1) > 0.1)).toHaveLength(2);
    const legs = parts.filter(
      (p) => p.method === "extrude" && extent(local(p), 2) > 0.5,
    );
    expect(legs).toHaveLength(6);
    for (const l of legs) {
      // Halfway out from its root to its far end, the leg's upper edge
      // stands over the straight line between the two.
      const edge = (r: number) =>
        Math.max(
          ...local(l)
            .filter((q) => Math.abs(Math.hypot(q[0], q[1]) - r) < 0.03)
            .map((q) => q[2]),
        );
      expect(edge(0.31)).toBeGreaterThan((edge(0.13) + edge(0.49)) / 2 + 0.03);
    }
  });

  it("gives the hammer the screen prop's head and lays its crack flat round it", () => {
    // Mutation caught: a head larger than `HAMMER_HEAD`, or a crack rising
    // above `HAMMER.crack.h`.
    const parts = partsOf("thunder-hammer");
    const head = parts.find((p) => p.method === "bevelBox");
    if (head === undefined) throw new Error("no head");
    const pts = local(head);
    expect(extent(pts, 0)).toBeCloseTo(HAMMER_HEAD.long, 4);
    expect(extent(pts, 1)).toBeCloseTo(HAMMER_HEAD.side, 4);
    expect(extent(pts, 2)).toBeCloseTo(HAMMER_HEAD.side, 4);
    const cracks = parts.filter(
      (p) => p.tint !== null && p.tint.every((c, i) => c === FLOOR_CRACK[i]),
    );
    expect(cracks.length).toBeGreaterThanOrEqual(6);
    for (const c of cracks) {
      expect(c.flag).toBe(FLAG.lit);
      expect(Math.max(...local(c).map((q) => q[2]))).toBeLessThanOrEqual(
        HAMMER.crack.h + 1e-6,
      );
    }
  });

  it("cuts the runes into the hammer head's faces, inside its size (2.6f C13)", () => {
    // Mutation caught: the runes missing, on one face only when the
    // original carries them on both, or standing off the head.
    // `pixelPanel` lays one quad per run of equal characters (`runsOf`).
    const runs = runsOf(HAMMER_RUNES).filter((r) => r.ch !== ".").length;
    expect(runs).toBeGreaterThan(3);
    const ink = inked(partsOf("thunder-hammer"), RUNE_INK, "panel");
    expect(ink).toHaveLength(RUNE_FACES * runs);
    for (const p of ink)
      for (const q of local(p)) {
        expect(Math.abs(q[0])).toBeLessThanOrEqual(
          HAMMER_HEAD.long / 2 + 0.005,
        );
        expect(q[2]).toBeLessThanOrEqual(HAMMER_HEAD.side + 0.005);
      }
  });

  it("sets one rune band on each long side, one lift proud, between the knotwork bands (2.6f C17)", () => {
    // Mutation caught: both bands on the same side, a band floating off
    // its face or sunk into it, and a band run over a knotwork band.
    const ink = inked(partsOf("thunder-hammer"), RUNE_INK, "panel");
    expect(ink.length).toBeGreaterThan(0);
    const face = HAMMER_HEAD.side / 2 + DECAL_LIFT;
    const inner = Math.min(...HAMMER.bands.map(Math.abs)) - HAMMER.bandHalf;
    let front = 0;
    for (const p of ink) {
      const pts = local(p);
      if ((pts[0]?.[1] ?? 0) > 0) front++;
      for (const q of pts) {
        expect(Math.abs(q[1])).toBeCloseTo(face, 6);
        expect(Math.abs(q[0])).toBeLessThanOrEqual(inner + 1e-9);
        expect(q[2]).toBeGreaterThanOrEqual(0);
      }
    }
    expect(front * 2).toBe(ink.length);
  });
});
