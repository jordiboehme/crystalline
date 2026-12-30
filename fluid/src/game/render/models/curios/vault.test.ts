/**
 * The vault curios' shape tests: the chip in its flask, and the can, closed
 * and opened. The budget, the envelope at every turn, the winding and the
 * loose parts are `curioModels.test.ts`'s job.
 */

import { describe, expect, it } from "vitest";

import { frameAt } from "../../kit";
import {
  boxOfParts,
  cellsOf,
  curioPartsOf,
  expectBox,
  inked,
  shape,
  toLocal,
  touching,
  trimmed,
  type Part,
} from "../../modelChecks";
import type { V3 } from "../../geometry";
import { WIDE_N } from "../heroes/chest";
import { textRows } from "../heroes/pixels";
import { MARKS } from "../marks";
import { GLASS_EDGE } from "./finds";
import { CAN, FLASK, makerLines, WIDE_M } from "./vault";

const AT = frameAt([0, 0, 0], 0);
/** A part's points in the curio's own `[a, d, h]`. */
const local = (p: Part): V3[] => p.points.map((q) => toLocal(AT, q));
/** The lowest and the highest value of one axis over some parts. */
const span = (parts: readonly Part[], i: 0 | 1 | 2): [number, number] => {
  const v = parts.flatMap(local).map((q) => q[i]);
  return [Math.min(...v), Math.max(...v)];
};
/** Whether two parts touch. */
const touch = (p: Part, q: Part) => touching(shape(p.points), shape(q.points));

describe("the vault curios", () => {
  it("stand on their host in their sizes, the opened can the taller", () => {
    // Mutation caught: the can's two variants built to one height.
    expectBox(boxOfParts(curioPartsOf("chip-flask")), [0.14, 0.1], [0, 0.22]);
    expectBox(boxOfParts(curioPartsOf("foam-can", 0)), [0.07, 0.07], [0, 0.19]);
    expectBox(boxOfParts(curioPartsOf("foam-can", 1)), [0.07, 0.07], [0, 0.26]);
  });
});

describe("the chip in its flask", () => {
  const parts = curioPartsOf("chip-flask");
  const chip = [FLASK.red, FLASK.scorched, FLASK.core, FLASK.gold].flatMap(
    (c) => inked(parts, c),
  );

  it("holds the chip inside the glass, its broad side to the front", () => {
    // Mutation caught: a chip that pokes through the glass or the caps, or
    // one that lies flat or stands end on.
    const glass = span(inked(parts, GLASS_EDGE), 0);
    for (const [a, d, h] of chip.flatMap(local)) {
      expect(a).toBeGreaterThan(glass[0]);
      expect(a).toBeLessThan(glass[1]);
      expect(Math.hypot(d, h - FLASK.axis)).toBeLessThan(FLASK.glassR - 0.005);
    }
    const [a, d, h] = ([0, 1, 2] as const).map((i) => {
      const [lo, hi] = span(chip, i);
      return hi - lo;
    });
    expect(a).toBeCloseTo(0.05, 6);
    expect(h).toBeGreaterThan(0.022);
    expect(d).toBeLessThan(h ?? 0);
  });

  it("builds twelve cubes of a grid of fifteen, the lower left corner broken off", () => {
    // Mutation caught: a whole grid, or the gap in the middle.
    const cubes = [
      ...inked(parts, FLASK.red),
      ...inked(parts, FLASK.scorched),
    ].filter((p) => {
      const [lo, hi] = span([p], 2);
      return hi - lo < 0.012; // the strip beside the comb runs over all rows
    });
    expect(cubes).toHaveLength(12);
    for (const [a, , h] of chip.flatMap(local))
      expect(a < -0.016 && h < FLASK.axis - 0.0075).toBe(false);
  });

  it("ends in a gold comb of six teeth on the right", () => {
    // Mutation caught: the comb on the broken end, or a plain plate.
    const gold = inked(parts, FLASK.gold);
    expect(gold).toHaveLength(7);
    expect(span(gold, 0)[0]).toBeGreaterThan(0.01);
    expect(span(gold, 0)[1]).toBeCloseTo(span(chip, 0)[1], 9);
  });

  it("hangs the chip on two rods, each held at both ends", () => {
    // Mutation caught: a rod that ends in the air before its hub.
    const rods = inked(parts, FLASK.rod);
    const hubs = inked(parts, FLASK.hub);
    expect(rods).toHaveLength(2);
    expect(hubs).toHaveLength(2);
    for (const r of rods) {
      for (const h of hubs) expect(touch(r, h)).toBe(true);
      expect(chip.some((c) => touch(r, c))).toBe(true);
    }
  });

  it("carries the flask between two arms that stand on the tube", () => {
    // Mutation caught: an arm short of the flask or of the tube under it.
    const arms = inked(parts, FLASK.arm);
    expect(arms).toHaveLength(2);
    const caps = inked(parts, FLASK.cap);
    const tube = inked(parts, FLASK.tube)[0];
    if (tube === undefined) throw new Error("no tube");
    for (const arm of arms) {
      expect(caps.some((c) => touch(arm, c))).toBe(true);
      expect(touch(arm, tube)).toBe(true);
    }
  });

  it("sets the maker's name on the stand's front in two lines", () => {
    // Mutation caught: the name mirrored, cut short, or off its plate.
    const ink = inked(parts, FLASK.letters, "panel");
    const { rows, px } = cellsOf(ink, (q) => {
      const [a, , h] = toLocal(AT, q);
      return [a, -h];
    });
    expect(px).toBeGreaterThanOrEqual(0.0025);
    // The letters are the font's, but for the M and the N, which it has no
    // room for in three columns.
    const [upper = [], lower = []] = makerLines();
    const font = textRows(MARKS.flaskMaker);
    expect(upper.map((r) => r.slice(0, 27))).toEqual(
      font.map((r) => r.slice(0, 27)),
    );
    expect(upper.map((r) => r.slice(28, 32))).toEqual(WIDE_N);
    expect(lower.map((r) => r.slice(20, 25))).toEqual(WIDE_M);
    expect(rows).toHaveLength(11);
    expect(trimmed(rows.slice(0, 5))).toEqual(trimmed(upper));
    expect(trimmed(rows.slice(6))).toEqual(trimmed(lower));
    const plate = inked(parts, FLASK.stand);
    for (const i of [0, 2] as const) {
      expect(span(ink, i)[0]).toBeGreaterThan(span(plate, i)[0]);
      expect(span(ink, i)[1]).toBeLessThan(span(plate, i)[1]);
    }
    expect(span(ink, 1)[0]).toBeGreaterThan(span(plate, 1)[1]);
  });
});

/** The can's printed bands. */
const bandsOf = (parts: readonly Part[]) =>
  [CAN.navy, CAN.red, CAN.white].flatMap((c) => inked(parts, c, "panel"));

/** A band's side of the can, 0 to 15, counted from the front to the right. */
function sideOf(p: Part): number {
  const [a, d] = [0, 1].map(
    (i) => (span([p], i as 0 | 1)[0] + span([p], i as 0 | 1)[1]) / 2,
  );
  const t = Math.atan2(a ?? 0, d ?? 0) / (2 * Math.PI);
  return Math.floor(((t + 1) % 1) * 16);
}

/** A band's height on its left and its right edge, its top. */
function topEdge(p: Part): [number, number] {
  const mid = ((sideOf(p) + 0.5) * Math.PI) / 8;
  const along = local(p).map(
    ([a, d, h]) => [a * Math.cos(mid) - d * Math.sin(mid), h] as const,
  );
  const top = (left: boolean) =>
    Math.max(...along.filter(([x]) => x < 0 === left).map(([, h]) => h));
  return [top(true), top(false)];
}

describe("the foam can", () => {
  const closed = curioPartsOf("foam-can", 0);
  const open = curioPartsOf("foam-can", 1);

  it("winds its stripes round it without a step, rising to the right", () => {
    // Mutation caught: stripes that fall, or a step from side to side. The
    // one seam is at the back, between sides 7 and 8.
    const red = inked(closed, CAN.red, "panel").filter(
      (p) => span([p], 2)[1] < CAN.stripes,
    );
    expect(new Set(red.map(sideOf)).size).toBe(16);
    for (const p of red) {
      const [left, right] = topEdge(p);
      expect(right).toBeGreaterThan(left);
      const next = (sideOf(p) + 1) % 16;
      if (next === 8) continue;
      const on = red
        .filter((q) => sideOf(q) === next)
        .some((q) => Math.abs(topEdge(q)[0] - right) < 1e-6);
      expect(on, `side ${String(next)}`).toBe(true);
    }
  });

  it("keeps the wordmark's field on the front plain dark blue", () => {
    // Mutation caught: a stripe or the red flag run into the field.
    const front = bandsOf(closed).filter((p) =>
      [14, 15, 0, 1].includes(sideOf(p)),
    );
    for (const p of front) {
      if (p.tint?.join() === CAN.navy.join()) continue;
      const [lo, hi] = span([p], 2);
      expect(hi < CAN.field[0] || lo > CAN.field[1]).toBe(true);
    }
    expect(CAN.field[1] - CAN.field[0]).toBeGreaterThan(0.025);
  });

  it("shows nothing of its secret when closed but the seam over the foot", () => {
    // Mutation caught: the rack left in the closed can, or no seam.
    for (const c of [CAN.liquid, CAN.vialCap, CAN.disc, CAN.label])
      expect(inked(closed, c)).toEqual([]);
    const seam = span(inked(closed, CAN.seam), 2);
    expect(seam[1] - seam[0]).toBeLessThan(0.004);
    expect(seam[0]).toBeCloseTo(span(inked(closed, CAN.foot), 2)[1], 9);
  });

  it("raises the same can by 7 cm when opened", () => {
    // Mutation caught: an opened can that is shorter or printed otherwise.
    const of = (parts: readonly Part[], lift: number) =>
      bandsOf(parts).map((p) =>
        local(p).map(([a, d, h]) => [a, d, h - lift].map((x) => x.toFixed(6))),
      );
    expect(of(open, 0.07)).toEqual(of(closed, 0));
  });

  it("stands ten vials in a ring between the foot and the can, each held at both ends", () => {
    // Mutation caught: a vial missing, one that floats over the base, or
    // one whose cap hangs clear of the upper disc.
    const [liquid, caps, discs] = [CAN.liquid, CAN.vialCap, CAN.disc].map((c) =>
      inked(open, c),
    );
    const base = inked(open, CAN.base);
    expect(liquid).toHaveLength(10);
    expect(caps).toHaveLength(10);
    expect(discs).toHaveLength(2);
    const vials = [...(liquid ?? []), ...(caps ?? [])];
    expect(span(vials, 2)[0]).toBeGreaterThan(
      span(inked(open, CAN.foot), 2)[1],
    );
    expect(span(vials, 2)[1]).toBeLessThan(span(bandsOf(open), 2)[0]);
    const upper = [...(discs ?? [])].sort(
      (p, q) => span([q], 2)[1] - span([p], 2)[1],
    )[0];
    if (upper === undefined) throw new Error("no upper disc");
    const angles = (liquid ?? []).map((v) => {
      expect(base.some((b) => touch(v, b))).toBe(true);
      const [a, d] = [span([v], 0), span([v], 1)].map(
        ([lo, hi]) => (lo + hi) / 2,
      );
      return Math.atan2(a ?? 0, d ?? 0);
    });
    for (const c of caps ?? []) expect(touch(c, upper)).toBe(true);
    angles.sort((x, y) => x - y);
    angles.slice(1).forEach((t, i) => {
      expect(t - (angles[i] ?? 0)).toBeCloseTo(Math.PI / 5, 1);
    });
  });
});
