/**
 * The vault curios' shape tests: the chip in its flask, and the can, shut
 * and open. The budget, the envelope at every turn, the winding and the
 * loose parts are `curioModels.test.ts`'s job.
 */

import { describe, expect, it } from "vitest";

import { CAN_S, CAN_TWIST_S } from "../../../timing";
import { createBuilder, type V3 } from "../../geometry";
import { frameAt } from "../../kit";
import { LOOK } from "../../looks";
import {
  boxOfParts,
  cellsOf,
  cross,
  curioPartsOf,
  dot,
  expectBox,
  inked,
  recordingKitAt,
  shape,
  toLocal,
  touching,
  trimmed,
  type Part,
} from "../../modelChecks";
import { REST_POSE, swungPoint } from "../../parts";
import { surfaces } from "../common";
import { buildCurio } from ".";
import { pixelRuns, textRows, WIDE_M, WIDE_N } from "../heroes/pixels";
import { CAN_WORDMARK, MARKS } from "../marks";
import { GLASS_EDGE } from "./finds";
import { BRAND, CAN, canPoses, canShell, FLASK, makerLines } from "./vault";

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

const unit = (v: V3): V3 => {
  const l = Math.hypot(...v);
  return [v[0] / l, v[1] / l, v[2] / l];
};

/** What is drawn of the foam can while it is shut. */
function shutCan(): Part[] {
  const parts: Part[] = [];
  const kitAt = recordingKitAt(createBuilder(), parts);
  buildCurio(kitAt, "foam-can", 0, LOOK, false);
  canShell(kitAt, surfaces(LOOK), AT);
  return parts;
}

/**
 * What an eye far off sees along `dir`: a function from a point its line of
 * sight goes through to the part it meets first, null for none. Only faces
 * turned to the eye count, as the renderer culls the others. A line across
 * a triangle is found by its place in the plane square to `dir`.
 */
function seenAlong(parts: readonly Part[], dir: V3): (q: V3) => Part | null {
  const right = unit(cross(dir, [0, 1, 0]));
  const up = cross(right, dir);
  const flat = (q: V3) => [dot(q, right), dot(q, up), dot(q, dir)] as const;
  const faces = parts.flatMap((part) =>
    Array.from({ length: part.points.length / 3 }, (_, i) => {
      const [a, b, c] = part.points.slice(3 * i, 3 * i + 3) as [V3, V3, V3];
      const [p, q, r] = [flat(a), flat(b), flat(c)];
      const area =
        (q[0] - p[0]) * (r[1] - p[1]) - (r[0] - p[0]) * (q[1] - p[1]);
      return { part, p, q, r, area };
    }).filter((f) => f.area > 1e-12),
  );
  return (at) => {
    const [x, y] = flat(at);
    let best: Part | null = null;
    let near = Infinity;
    for (const { part, p, q, r, area } of faces) {
      const v = (x - p[0]) * (r[1] - p[1]) - (r[0] - p[0]) * (y - p[1]);
      if (v < -1e-15) continue;
      const w = (q[0] - p[0]) * (y - p[1]) - (x - p[0]) * (q[1] - p[1]);
      if (w < -1e-15 || v + w > area + 1e-15) continue;
      const far = p[2] + ((q[2] - p[2]) * v + (r[2] - p[2]) * w) / area;
      if (far >= near) continue;
      near = far;
      best = part;
    }
    return best;
  };
}

describe("the vault curios", () => {
  it("stand on their host in their sizes, the can as high as it opens", () => {
    // Mutation caught: a can that opens past the room the generator left it.
    expectBox(boxOfParts(curioPartsOf("chip-flask")), [0.14, 0.1], [0, 0.22]);
    expectBox(boxOfParts(shutCan()), [0.07, 0.07], [0, 0.19]);
    expectBox(boxOfParts(curioPartsOf("foam-can")), [0.07, 0.07], [0, 0.26]);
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

  it("leans the chip back, its upper edge behind its lower one", () => {
    // Mutation caught: the lean the other way, which turns the chip's face
    // down, away from who stands before it.
    const across = (row: (h: number) => boolean) => {
      const d = chip.flatMap(local).flatMap(([, d, h]) => (row(h) ? [d] : []));
      return (Math.min(...d) + Math.max(...d)) / 2;
    };
    const [lo, hi] = span(chip, 2);
    const upper = across((h) => h > hi - 0.004);
    const lower = across((h) => h < lo + 0.004);
    expect(lower - upper).toBeGreaterThan(0.004);
  });

  it("draws the glass with four level bars, none of them across the chip", () => {
    // Mutation caught: a bar missing, or one before the chip for a player at
    // the desk, level with it or standing (eye 1.6 m, the flask on a desk
    // 0.78 m high). A bar behind the chip is hidden by it.
    const bars = inked(parts, GLASS_EDGE, "cylinderAlong");
    expect(bars).toHaveLength(4);
    for (const b of bars) {
      const [a0, a1] = span([b], 0);
      expect(a1 - a0).toBeGreaterThan(0.08);
      const [h0, h1] = span([b], 2);
      expect(h1 - h0).toBeLessThan(0.002);
    }
    for (const side of [1, -1])
      for (const dist of [0.4, 0.7, 1, 1.5, 3])
        for (const eye of [FLASK.axis, 1.6 - 0.78]) {
          // How far a point is from the eye, and how high it looks.
          const seen = (ps: readonly Part[]) =>
            ps.flatMap(local).map(([, d, h]) => {
              const [x, y] = [dist - side * d, h - eye];
              return { far: Math.hypot(x, y), up: Math.atan2(y, x) };
            });
          const it = seen(chip);
          const [low, high] = [
            Math.min(...it.map((p) => p.up)),
            Math.max(...it.map((p) => p.up)),
          ];
          const nearest = Math.min(...it.map((p) => p.far));
          const before = bars.filter((b) =>
            seen([b]).some((p) => p.far < nearest),
          );
          expect(before.length).toBeGreaterThan(0);
          for (const b of before) {
            const ups = seen([b]).map((p) => p.up);
            expect(
              Math.min(...ups) > high || Math.max(...ups) < low,
              `side ${String(side)}, ${String(dist)} m, eye ${String(eye)}`,
            ).toBe(true);
          }
        }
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
  const closed = shutCan();
  const open = curioPartsOf("foam-can");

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
        // The sides lap by 0.1 mm, on which a stripe rises by 0.03 mm.
        .some((q) => Math.abs(topEdge(q)[0] - right) < 1e-4);
      expect(on, `side ${String(next)}`).toBe(true);
    }
  });

  it("keeps the wordmark's field on the front free of stripes and flag", () => {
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

  it("hangs the red flag from the rim, over the wordmark's field", () => {
    // Mutation caught: the flag gone, a blue strip between it and the white
    // rim, or its upper edge poking through the rim.
    const flag = inked(closed, CAN.red, "panel").filter(
      (p) => span([p], 2)[0] > CAN.field[1],
    );
    expect(flag.map(sideOf).sort((x, y) => x - y)).toEqual([0, 1, 14, 15]);
    const [lo, hi] = span(flag, 2);
    expect(hi - lo).toBeGreaterThan(0.01);
    const rim = inked(closed, CAN.shoulder).flatMap(local);
    const out = (q: V3) => Math.hypot(q[0], q[1]);
    const reach = Math.max(...rim.map(out));
    // The rim's widest part, and the height it starts at.
    const edge = Math.min(
      ...rim.filter((q) => out(q) > reach - 1e-6).map((q) => q[2]),
    );
    expect(hi).toBeGreaterThanOrEqual(edge - 1e-9);
    expect(hi).toBeLessThan(edge + 0.002);
    expect(Math.max(...flag.flatMap(local).map(out))).toBeLessThan(
      reach - 0.0005,
    );
  });

  it("wears a pale shoulder under a dark blue cap", () => {
    // Mutation caught: a dark shoulder or a pale cap, by its colour or by
    // the wrong part painted with it.
    const [r, g, b] = CAN.nozzle;
    expect(Math.min(...CAN.shoulder)).toBeGreaterThan(0.85);
    expect(Math.max(r, g, b)).toBeLessThan(0.4);
    expect(b).toBeGreaterThan(2 * Math.max(r, g));
    for (const parts of [closed, open]) {
      const shoulder = inked(parts, CAN.shoulder);
      const cap = inked(parts, CAN.nozzle);
      expect(shoulder).toHaveLength(1);
      expect(cap).toHaveLength(2);
      const [low, high] = span(shoulder, 2);
      expect(high - low).toBeGreaterThan(0.02);
      expect(high).toBeGreaterThan(span(bandsOf(parts), 2)[1]);
      expect(span(cap, 2)[0]).toBeGreaterThan(low);
      expect(span(cap, 2)[1]).toBeGreaterThan(high + 0.015);
    }
  });

  it("draws every letter of the wordmark, a dark column between each two", () => {
    // Mutation caught: a letter lost or two run together.
    const lit = [...(CAN_WORDMARK[0] ?? "")]
      .map((_, col) => (CAN_WORDMARK.some((r) => r[col] === "#") ? "#" : " "))
      .join("");
    expect(lit.split(" ")).toHaveLength(MARKS.canBrand.length);
    expect(new Set(CAN_WORDMARK.map((r) => r.length)).size).toBe(1);
  });

  it("sets the wordmark across the front, inside its field, shut and open", () => {
    // Mutation caught: a letter's part left out, the word off the middle of the front, run
    // into the flag or the stripes, sunk into the can left behind by the
    // rising one, or so wide that its last letter is seen from the side.
    for (const [parts, lift] of [
      [closed, 0],
      [open, 0.07],
    ] as const) {
      const ink = inked(parts, CAN.letters, "panel");
      // Every lit pixel of the picture is there once.
      const area = ink.reduce((sum, p) => {
        const wide = Math.hypot(
          ...([0, 1] as const).map((n) => span([p], n)[1] - span([p], n)[0]),
        );
        return sum + wide * (span([p], 2)[1] - span([p], 2)[0]);
      }, 0);
      const lit = pixelRuns(CAN_WORDMARK).reduce((n, r) => n + r.len, 0);
      expect(area / (lit * BRAND.px * BRAND.tall)).toBeCloseTo(1, 6);
      const [a0, a1] = span(ink, 0);
      expect(a0 + a1).toBeCloseTo(0, 2);
      expect(a1 - a0).toBeGreaterThan(0.04);
      // No letter is turned further than 52 degrees from the front.
      for (const [a, d] of ink.flatMap(local))
        expect(Math.abs(a)).toBeLessThan(d * Math.tan((52 * Math.PI) / 180));
      const [h0, h1] = span(ink, 2);
      expect(h0).toBeGreaterThan(CAN.field[0] + lift + 0.003);
      expect(h1).toBeLessThan(CAN.field[1] + lift - 0.003);
      for (const [a, d] of ink.flatMap(local))
        expect(Math.hypot(a, d)).toBeGreaterThan(0.0325);
    }
  });

  it("stays in the budget", () => {
    // Mutation caught: faces nobody can see built again.
    for (const parts of [closed, open]) {
      const n = parts.reduce((sum, p) => sum + p.points.length / 3, 0);
      expect(n).toBeLessThan(1500);
    }
  });

  it("shows nothing of its secret when shut but the seam over the foot", () => {
    // Mutation caught: the rack left in the shut can, or no seam.
    for (const c of [
      CAN.liquid,
      CAN.vialCap,
      CAN.disc,
      CAN.label,
      CAN.base,
      CAN.ring,
      CAN.flute,
    ])
      expect(inked(closed, c)).toEqual([]);
    const seam = span(inked(closed, CAN.seam), 2);
    expect(seam[1] - seam[0]).toBeLessThan(0.004);
    expect(seam[0]).toBeCloseTo(span(inked(closed, CAN.foot), 2)[1], 9);
  });

  it("is closed all round when shut: no hole, and nothing of its inside", () => {
    // Mutations caught: a gap over the foot or under the rim that shows the
    // column or the desk behind, a column that comes near the shell.
    const column = inked(closed, CAN.column);
    expect(column).toHaveLength(1);
    const [colLow, colHigh] = span(column, 2);
    expect(colLow).toBeGreaterThanOrEqual(span(inked(closed, CAN.foot), 2)[0]);
    expect(colHigh).toBeLessThan(CAN.field[0]);
    for (const [a, d] of column.flatMap(local))
      expect(Math.hypot(a, d)).toBeLessThan(0.0325 - 0.01);
    const bad: string[] = [];
    let met = 0;
    for (let side = 0; side < 8; side++)
      for (const down of [0, 0.3, 0.8]) {
        const turn = (side * Math.PI) / 4 + 0.07;
        const [c, s] = [Math.cos(down), Math.sin(down)];
        const seen = seenAlong(closed, [
          -Math.sin(turn) * c,
          -s,
          -Math.cos(turn) * c,
        ]);
        for (let h = 0.001; h < 0.152; h += 0.0013)
          for (const w of [-0.028, -0.014, 0, 0.014, 0.028]) {
            // Through the can's axis, `h` up it, and `w` beside it.
            const part = seen([w * Math.cos(turn), h, -w * Math.sin(turn)]);
            // Looking down, the lowest lines pass over the foot's near edge.
            if (part === null && h > 0.036 * Math.tan(down) + 0.001)
              bad.push(
                `hole: side ${String(side)}, ${String(down)}, ${String(h)}, ${String(w)}`,
              );
            if (part?.tint?.join() === CAN.column.join())
              bad.push(
                `column: side ${String(side)}, ${String(down)}, ${String(h)}, ${String(w)}`,
              );
            if (part !== null) met++;
          }
      }
    expect(bad).toEqual([]);
    expect(met).toBeGreaterThan(10_000);
  });

  it("raises the same can by 7 cm to open it, its front still the front", () => {
    // Mutation caught: an open can that is shorter, printed otherwise or
    // left turned away.
    const of = (parts: readonly Part[], turn: number, lift: number) =>
      bandsOf(parts).map((p) =>
        p.points.map(([x, y, z]) => {
          const q = swungPoint([x, y, z], [0, 0, 0], turn);
          return [q[0], q[1] + lift, q[2]].map((v) => Math.round(v * 1e6) + 0);
        }),
      );
    expect(of(closed, 0, 0.07)).toEqual(of(open, 0, 0));
    for (const end of [0, 1]) expect(canPoses(end).shell.yaw).toBe(0);
  });

  it("laps each side of the wall over the next, so no pixel shows between", () => {
    // Mutation caught: sides that only meet. Their stripes end at other
    // heights on that edge, and what is behind the can shines through.
    const half = 0.0325 * Math.sin(Math.PI / 16);
    const flag = inked(closed, CAN.red, "panel").filter(
      (p) => span([p], 2)[0] > CAN.stripes,
    );
    expect(flag).toHaveLength(4);
    for (const band of bandsOf(closed).filter((p) => !flag.includes(p))) {
      const flat = local(band).map(([a, d]) => [a, d] as const);
      const wide = Math.max(
        ...flat.flatMap(([a, d]) =>
          flat.map(([b, e]) => Math.hypot(a - b, d - e)),
        ),
      );
      expect(wide).toBeGreaterThan(2 * half + 0.0001);
      expect(wide).toBeLessThan(2 * half + 0.0004);
    }
  });

  it("turns before it rises, softly, and shows its inside only off the foot", () => {
    // Mutations caught: the turn and the rise at once, a jump at an end, or
    // an inside that is there while the shell is still in its seat.
    const share = CAN_TWIST_S / CAN_S;
    expect(canPoses(0)).toEqual({ shell: REST_POSE, inside: null });
    for (let i = 0; i <= 20; i++) {
      const { shell, inside } = canPoses((share * i) / 20);
      expect(shell.offset[1]).toBe(0);
      expect(inside).toBeNull();
    }
    // It turns out as far as an eighth, and back all through the rise.
    const yaw = (at: number) => canPoses(at).shell.yaw;
    expect(yaw(share)).toBeCloseTo(Math.PI / 4, 9);
    for (let i = 1; i <= 20; i++) {
      expect(yaw((share * i) / 20)).toBeGreaterThan(
        yaw((share * (i - 1)) / 20),
      );
      expect(yaw(share + ((1 - share) * i) / 20)).toBeLessThan(
        yaw(share + ((1 - share) * (i - 1)) / 20),
      );
    }
    const high = (at: number) => canPoses(at).shell.offset[1];
    for (let at = share + 0.01; at < 1; at += 0.01) {
      expect(high(at)).toBeGreaterThan(high(at - 0.01));
      expect(canPoses(at).inside).toEqual(REST_POSE);
    }
    expect(high(1)).toBeCloseTo(0.07, 9);
    // Slow at both ends of the rise against its middle.
    const middle = (1 + share) / 2;
    const pace = (at: number) => high(at + 0.01) - high(at - 0.01);
    expect(pace(share + 0.02)).toBeLessThan(pace(middle) / 2);
    expect(pace(0.98)).toBeLessThan(pace(middle) / 2);
  });

  it("shows no jump as the inside comes in: the shell still hides all of it", () => {
    // Mutation caught: a seal that stands out into the seam, so the line over
    // the foot turns red from one frame to the next.
    const inside = open.filter(
      (p) =>
        ![CAN.foot, CAN.seam, CAN.column].some(
          (c) => c.join() === p.tint?.join(),
        ),
    );
    const rack = inside.filter((p) => span([p], 2)[1] < 0.0845 - 1e-6);
    expect(rack.length).toBeGreaterThan(20);
    for (let side = 0; side < 16; side++) {
      const turn = (side * Math.PI) / 8 + 0.07;
      const [c, s] = [Math.cos(0.5), Math.sin(0.5)];
      const seen = seenAlong(
        [...closed, ...rack],
        [-Math.sin(turn) * c, -s, -Math.cos(turn) * c],
      );
      for (let h = 0.001; h < 0.06; h += 0.0007)
        for (const w of [-0.03, -0.02, -0.01, 0, 0.01, 0.02, 0.03]) {
          const part = seen([w * Math.cos(turn), h, -w * Math.sin(turn)]);
          expect(part !== null && rack.includes(part)).toBe(false);
        }
    }
  });

  it("slides its shell over the base without the two meeting", () => {
    // Mutation caught: the base as wide as the wall, whose faces then flicker
    // through each other while the can rises. The can turns as it rises, so
    // a corner of the base passes the middle of the wall's sides.
    const nearest = (parts: readonly Part[]) =>
      Math.cos(Math.PI / 16) *
      Math.min(...parts.flatMap(local).map(([a, d]) => Math.hypot(a, d)));
    const wall = nearest(bandsOf(closed));
    // The seal is under the wall's end, inside the lip.
    const low = inked(closed, CAN.lip).flatMap(local);
    const lip = Math.max(...low.map(([a, d]) => Math.hypot(a, d)));
    for (const [a, d, h] of inked(open, CAN.ring).flatMap(local)) {
      expect(Math.hypot(a, d)).toBeLessThan(
        lip * Math.cos(Math.PI / 16) - 0.0005,
      );
      expect(h).toBeLessThan(span(inked(closed, CAN.lip), 2)[1] - 0.001);
    }
    const parts = [CAN.base, CAN.flute, CAN.liquid, CAN.vialCap].flatMap((c) =>
      inked(open, c),
    );
    for (const [a, d] of parts.flatMap(local))
      expect(Math.hypot(a, d)).toBeLessThan(wall - 0.0001);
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
    // Each vial stands out of the discs, so they cover none of it.
    const reach = (p: Part) =>
      Math.max(...local(p).map(([a, d]) => Math.hypot(a, d)));
    const rim = Math.max(...(discs ?? []).map(reach));
    const labels = inked(open, CAN.label);
    expect(labels).toHaveLength(10);
    for (const v of [...vials, ...labels])
      expect(reach(v)).toBeGreaterThan(rim + 0.0015);
    angles.sort((x, y) => x - y);
    angles.slice(1).forEach((t, i) => {
      expect(t - (angles[i] ?? 0)).toBeCloseTo(Math.PI / 5, 1);
    });
  });
});
