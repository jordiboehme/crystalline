/**
 * The floaters' shape tests: what `heroModels.test.ts` does not check
 * for every kind. Their lift and the float check from it are the
 * general test's; here, the block's mark and where it is drawn, the
 * board's kicks and the wordmark on its deck, and the cloud's tail.
 */

import { describe, expect, it } from "vitest";

import { heroLift } from "../../../world/footprints";
import { FLAG, type V3 } from "../../geometry";
import { DECAL_LIFT, frameAt } from "../../kit";
import {
  inked,
  partsOf,
  runsOfLines,
  toLocal,
  type Part,
} from "../../modelChecks";
import { MARKS } from "../marks";
import { DECK_LOGO_INK, QUESTION_MARK } from "./floaters";
import { textBlock } from "./pixels";

const local = (p: Part): V3[] =>
  p.points.map((q) => toLocal(frameAt([0, 0, 0], 0), q));

/**
 * A flat mark's pixel size: the smaller of its run's two extents across
 * the deck, `a` and `d` (a run is one pixel deep and one or more long).
 */
const pixelOf = (p: Part): number => {
  const ps = local(p);
  const span = (k: 0 | 1) =>
    Math.max(...ps.map((q) => q[k])) - Math.min(...ps.map((q) => q[k]));
  return Math.min(span(0), span(1));
};

/**
 * The board's flat middle, as `BOARD` builds it on the 0.9 by 0.25
 * footprint: `a` within the flat's 0.12 of the centre, `d` within the
 * print's half width, its top at the lift plus the body's 0.025 and the
 * print's 0.01.
 */
const FLAT = { a: 0.12, d: 0.11, top: 0.25 + 0.035 };

describe("floating hero models", () => {
  it("draws the mark as the question mark with its shadow one pixel down and right", () => {
    // Mutation caught: a shadow cell off by one, or a glyph cell lost.
    expect(QUESTION_MARK).toEqual([
      ".####..",
      "##ss##.",
      ".ss.##s",
      "...##ss",
      "..##ss.",
      "...ss..",
      "..##...",
      "...ss..",
    ]);
    QUESTION_MARK.forEach((row, y) =>
      [...row].forEach((ch, x) => {
        const up = QUESTION_MARK[y - 1]?.[x - 1];
        if (ch === "s") expect(up, `${x},${y}`).toBe("#");
        if (ch === "." && up === "#")
          throw new Error(`missing shadow at ${x},${y}`);
      }),
    );
  });

  it("shows the mark on the block's four sides and never on its top or bottom", () => {
    // Mutation caught: a side without its mark, or a mark on the top.
    const marks = partsOf("question-block").filter((p) => p.flag >= FLAG.blink);
    const sides = new Set<string>();
    for (const p of marks) {
      const pts = local(p);
      const hs = pts.map((q) => q[2]);
      expect(Math.max(...hs) - Math.min(...hs)).toBeGreaterThan(0);
      const as = pts.map((q) => q[0]);
      const ds = pts.map((q) => q[1]);
      if (Math.max(...as) - Math.min(...as) < 1e-6)
        sides.add(`a${Math.sign(as[0] ?? 0)}`);
      else if (Math.max(...ds) - Math.min(...ds) < 1e-6)
        sides.add(`d${Math.sign(ds[0] ?? 0)}`);
      else throw new Error("a mark quad that faces up or down");
    }
    expect([...sides].sort()).toEqual(["a-1", "a1", "d-1", "d1"]);
  });

  it("lifts both ends of the board by the same kick", () => {
    // Mutation caught: one kick missing or the deck tilted, and a middle
    // with no deck (the empty set's -Infinity would pass the kick check).
    // Only the padded body counts: the print, the plate and the strap lie
    // on it.
    const pts = partsOf("hoverboard").slice(0, 1).flatMap(local);
    const end = (sign: number) =>
      Math.max(...pts.filter((q) => sign * q[0] > 0.4).map((q) => q[2]));
    expect(end(1)).toBeCloseTo(end(-1), 4);
    const middle = pts
      .filter((q) => Math.abs(q[0]) <= FLAT.a + 1e-9)
      .map((q) => q[2]);
    expect(middle.length).toBeGreaterThan(0);
    // The deck's middle lies on the lift, and it is a thin flat deck.
    const lift = heroLift("hoverboard");
    expect(Math.min(...middle)).toBeCloseTo(lift, 6);
    expect(Math.max(...middle)).toBeLessThan(lift + 0.05);
    const mid = Math.max(...middle);
    expect(end(1)).toBeGreaterThan(mid + 0.015);
  });

  it("lays the print, the tapes, the plate and the strap on the board's deck, kicks and all", () => {
    // Mutation caught: a layer left level where the deck kicks up, so it
    // floats over the deck or sinks into it.
    const [body, ...rest] = partsOf("hoverboard");
    if (!body) throw new Error("no body");
    // The deck's height along the board: its highest vertex at each `a` up
    // to where the kicks end, level from there on (past it the round ends'
    // bevel starts).
    const KICK = 0.2;
    const tops = new Map<number, number>();
    for (const [a, , h] of local(body)) {
      if (Math.abs(a) > KICK + 1e-5) continue;
      const key = Math.round(a * 1e5) / 1e5;
      tops.set(key, Math.max(tops.get(key) ?? 0, h));
    }
    const line = [...tops].sort((p, q) => p[0] - q[0]);
    expect(line).toHaveLength(4);
    const deck = (at: number): number => {
      const a = Math.max(-KICK, Math.min(KICK, at));
      const i = line.findIndex((p) => p[0] >= a - 1e-5);
      const [q, p] = [line[i], line[Math.max(0, i - 1)]];
      if (!p || !q) throw new Error(`no deck at ${String(a)}`);
      const t = q[0] === p[0] ? 0 : (a - p[0]) / (q[0] - p[0]);
      return p[1] + (q[1] - p[1]) * t;
    };
    const over = rest.map((p) => {
      const hs = local(p).map((q) => q[2] - deck(q[0]));
      return { p, lo: Math.min(...hs), hi: Math.max(...hs) };
    });
    const near = (x: number, y: number) => Math.abs(x - y) < 1e-4;
    const lofts = over.filter((o) => o.p.method === "loft");
    const layer = (n: number) =>
      lofts.filter(
        (o) => near(o.lo, n * DECAL_LIFT) && near(o.hi, (n + 1) * DECAL_LIFT),
      );
    // Twelve stripes, some folded in two at a kick, and three tapes on
    // them; what is left is the one strap.
    expect(layer(0).length).toBeGreaterThanOrEqual(12);
    expect(layer(1).length).toBeGreaterThanOrEqual(3);
    const others = lofts.filter(
      (o) => !layer(0).includes(o) && !layer(1).includes(o),
    );
    expect(others).toHaveLength(1);
    const plates = over.filter((o) => o.p.method === "cylinder");
    expect(plates).toHaveLength(1);
    // Both are sunk a little into the print, and the strap arches over the
    // plate.
    const [strap, plate] = [others[0], plates[0]];
    if (!strap || !plate) return;
    for (const o of [strap, plate]) {
      expect(o.lo).toBeGreaterThan(0);
      expect(o.lo).toBeLessThan(DECAL_LIFT);
    }
    expect(strap.hi).toBeGreaterThan(plate.hi + 0.005);
  });

  it("straps one round green plate to the board's tail and slants its stripes", () => {
    // Mutation caught: the plate on both ends or gone, or the stripes laid
    // straight across, which makes the board a plain skateboard.
    const parts = partsOf("hoverboard");
    const plates = parts.filter((p) => p.method === "cylinder");
    expect(plates).toHaveLength(1);
    expect(Math.max(...plates.flatMap(local).map((q) => q[0]))).toBeLessThan(
      -0.15,
    );
    const white = parts.filter(
      (p) => p.method === "loft" && Math.min(...(p.tint ?? [0])) > 0.7,
    );
    expect(white.length).toBeGreaterThanOrEqual(4);
    for (const p of white) {
      const as = local(p).map((q) => q[0]);
      expect(Math.max(...as) - Math.min(...as)).toBeGreaterThan(0.03);
    }
  });

  it("builds the movers without slivers, which turn over far from the origin", () => {
    // Mutation caught: a strap arch or a stripe cut into a triangle under
    // half a millimetre high. These two are baked at their place in the
    // world, where single precision bends such a triangle off its normal.
    for (const kind of ["hoverboard", "flying-cloud"] as const)
      for (const p of partsOf(kind)) {
        const pts = local(p);
        for (let i = 0; i + 2 < pts.length; i += 3) {
          const [a, b, c] = pts.slice(i, i + 3) as [V3, V3, V3];
          const side = (p: V3, q: V3): V3 => [
            q[0] - p[0],
            q[1] - p[1],
            q[2] - p[2],
          ];
          const [e, f, g] = [side(a, b), side(a, c), side(b, c)];
          const area = Math.hypot(
            e[1] * f[2] - e[2] * f[1],
            e[2] * f[0] - e[0] * f[2],
            e[0] * f[1] - e[1] * f[0],
          );
          const long = Math.max(...[e, f, g].map((v) => Math.hypot(...v)));
          if (area < 1e-9) continue;
          expect(area / long, `${kind} ${p.method}`).toBeGreaterThan(5e-4);
        }
      }
  });

  it("curls the cloud's tail up and to one side at its back", () => {
    // Mutation caught: the tail at the front, or flat.
    const pts = partsOf("flying-cloud").flatMap(local);
    const tail = pts.filter((q) => q[1] < -0.6);
    const body = pts.filter((q) => q[1] > -0.4);
    expect(tail.length).toBeGreaterThan(0);
    expect(Math.max(...tail.map((q) => q[2]))).toBeGreaterThan(
      Math.max(...body.map((q) => q[2])),
    );
    const mean = tail.reduce((s, q) => s + q[0], 0) / tail.length;
    expect(Math.abs(mean)).toBeGreaterThan(0.1);
  });

  it("heaps the cloud of many round puffs, each darker under its middle", () => {
    // Mutation caught: a handful of domes, balls of one size, a flat
    // underside, or a puff in one tone. Each ball is two lathes, its
    // underside first, and the body's balls are those that reach a middle
    // before the tail.
    const parts = partsOf("flying-cloud");
    expect(parts.length % 2).toBe(0);
    const puffs = parts.flatMap((under, i) => {
      const over = parts[i + 1];
      if (i % 2 === 1 || over === undefined) return [];
      const pts = [...local(under), ...local(over)];
      const at = (k: 0 | 1 | 2) => pts.map((q) => q[k]);
      return [
        {
          d: (Math.min(...at(1)) + Math.max(...at(1))) / 2,
          low: Math.min(...at(2)),
          r: (Math.max(...at(2)) - Math.min(...at(2))) / 2,
          bright: (p: Part) => (p.tint ?? []).reduce((n, c) => n + c, 0),
          under,
          over,
        },
      ];
    });
    for (const p of puffs)
      expect(p.bright(p.over)).toBeGreaterThan(p.bright(p.under));
    const body = puffs.filter((p) => p.d > -0.1);
    expect(body.length).toBeGreaterThanOrEqual(25);
    const sizes = body.map((p) => p.r);
    expect(Math.max(...sizes)).toBeGreaterThan(2 * Math.min(...sizes));
    const lift = heroLift("flying-cloud");
    const resting = body.filter((p) => p.low < lift + 1e-6);
    expect(resting.length).toBeGreaterThan(0);
    expect(resting.length).toBeLessThan(body.length / 3);
  });

  it("prints the wordmark on the board's deck between the plate and the nose, over the floor (2.6f C13)", () => {
    // Mutation caught: the wordmark missing, set from the wrong lines, on
    // a kick instead of the flat, off its patch (sunk into it or floating
    // over it), or below the floor.
    expect(runsOfLines(MARKS.boardLogo)).toBeGreaterThan(3);
    const ink = inked(partsOf("hoverboard"), DECK_LOGO_INK);
    expect(ink).toHaveLength(runsOfLines(MARKS.boardLogo));
    for (const p of ink) {
      expect(pixelOf(p)).toBeGreaterThanOrEqual(0.003 - 1e-9);
      for (const q of local(p)) {
        expect(Math.abs(q[0])).toBeLessThanOrEqual(FLAT.a + 1e-9);
        expect(Math.abs(q[1])).toBeLessThanOrEqual(FLAT.d + 1e-9);
        expect(q[2]).toBeGreaterThanOrEqual(FLAT.top + DECAL_LIFT - 1e-9);
        expect(q[2]).toBeLessThanOrEqual(FLAT.top + 2 * DECAL_LIFT + 1e-9);
      }
    }
  });

  it("reads the wordmark from the board's front: the first line far, left to right (2.6f C17)", () => {
    // Mutation caught: the lines swapped, or the block turned about or
    // mirrored, so it reads upside down or backwards from the front. The
    // lit cells are rebuilt from the boxes, the far edge as row 0 and the
    // low-`a` edge as column 0, and must be the block itself.
    const block = textBlock(MARKS.boardLogo);
    const ink = inked(partsOf("hoverboard"), DECK_LOGO_INK).map(local);
    const px = Math.min(
      ...ink.map(
        (ps) =>
          Math.max(...ps.map((q) => q[1])) - Math.min(...ps.map((q) => q[1])),
      ),
    );
    const a0 = Math.min(...ink.flatMap((ps) => ps.map((q) => q[0])));
    const d0 = Math.min(...ink.flatMap((ps) => ps.map((q) => q[1])));
    const grid = block.map((r) => [...r].map(() => "."));
    for (const ps of ink) {
      const row = Math.round((Math.min(...ps.map((q) => q[1])) - d0) / px);
      const c0 = Math.round((Math.min(...ps.map((q) => q[0])) - a0) / px);
      const c1 = Math.round((Math.max(...ps.map((q) => q[0])) - a0) / px);
      for (let c = c0; c < c1; c++) {
        const line = grid[row];
        if (line) line[c] = "#";
      }
    }
    expect(grid.map((r) => r.join(""))).toEqual(block);
  });
});
