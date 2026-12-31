/**
 * The optics heroes' shape tests: what `heroModels.test.ts` does not check
 * for every kind. Whether the laser desk's catalogue top lies on a real,
 * clear upward face is `heroModels.test.ts`'s check now, for every kind;
 * here, the laser desk's own top stays clear in the recipe's own terms
 * too, the slab keeps its 1 : 4 : 9, the turret's eye looks out of its
 * front and a seam splits its shell, the eye panel is a portrait plate
 * at the original's true size with a small dot at the middle of its
 * lens, the photo console's cross lies over its photograph, and the laser desk's
 * laser stands on the floor behind its stool and fires into the sitter's
 * back (0.25.1). The marks: the eye panel's two words on its badge, the
 * first on the blue field and the last on the black, the photo console's
 * wordmark on the plate under its tube, and the laser desk
 * terminal's two blue lines and its boxed mark on its screen.
 */

import { describe, expect, it } from "vitest";

import { HERO_CATALOGUE } from "../../../world/heroes";
import { blinkFlag, FLAG, type V3 } from "../../geometry";
import { DECAL_LIFT, frameAt } from "../../kit";
import { LOOK } from "../../looks";
import {
  inked,
  partsOf,
  placeMesh,
  positions,
  runsOfLines,
  toLocal,
  type Part,
} from "../../modelChecks";
import { MARKS } from "../marks";
import { buildHeroMesh } from ".";
import {
  BADGE_BLUE,
  BADGE_INK,
  CABLE_BLACK,
  DESK_BADGE_INK,
  LAB_STOOL,
  LASER_DESK,
  LINE_WHITE,
  MARK_GREY,
  SCREEN_BLUE,
  STAINLESS,
  WORKS_BLACK,
} from "./optics";

/**
 * How high the laser desk's catalogue top must stay clear of a part, in
 * the recipe's own `h`, in metres: the top's own headroom (h 0.74 plus a
 * clear 1.15) and a little more.
 */
const CLEAR_TO = 1.9;

/** A part's points in the recipe's local `[a, d, h]`. */
const local = (p: Part): V3[] =>
  p.points.map((q) => toLocal(frameAt([0, 0, 0], 0), q));

/** The height of a panel part: its pixel size, for a mark's run. */
const heightOf = (p: Part): number => {
  const hs = local(p).map((q) => q[2]);
  return Math.max(...hs) - Math.min(...hs);
};

/**
 * The eye panel's name badge, as `EYE_PANEL` builds it: its black plate's
 * `a` and `h` range and its front (the plate's face at 0.03 plus the
 * badge's 0.003), and the blue field's lift over that front.
 */
const BADGE = { a0: -0.046, a1: 0.046, h0: 1.766, h1: 1.788, front: 0.033 };
const BLUE_LIFT = 0.001;

/**
 * How far the badge's words stand proud of their field: 2.5 mm, inside
 * the 2 to 3 mm Jordi asked for (0.25.2), where a full `DECAL_LIFT` (10
 * mm) stood two thirds of the letters' height off the badge.
 */
const BADGE_INK_LIFT = 0.0025;

/**
 * The most the laser desk's beam may tilt off level, in radians: 2
 * degrees. It runs level from the lens into the sitter's back, as in the
 * film's shot; the 0.25.1 review measured an earlier beam dropping about
 * 21 degrees, which Jordi read as broken.
 */
const BEAM_TILT_MAX = (2 * Math.PI) / 180;

/**
 * The eye panel at the original's true size (0.25.1): the faceplate's
 * width and its bottom and top, the eye's centre height (standing eye
 * height) and the lens's radius (a 74 mm glass).
 */
const EYE_PANEL_SIZE = {
  width: 0.116,
  h0: 1.454,
  h1: 1.8,
  eyeH: 1.6,
  r: 0.037,
};

/**
 * The photo console's small plate under its tube, as `PHOTO_CONSOLE`
 * builds it: its span and height band and its front, 8 mm proud of the
 * case's face at d 0.6.
 */
const PLATE = { d: 0.608, a0: -0.222, a1: 0.002, h0: 0.905, h1: 0.975 };

/** The one part of a list, failing the test when there is not exactly one. */
function one(parts: readonly Part[]): Part {
  expect(parts).toHaveLength(1);
  const p = parts[0];
  if (!p) throw new Error("no part");
  return p;
}

/** The one box of a list, failing the test when there is not exactly one. */
function only(boxes: readonly { lo: V3; hi: V3 }[]): { lo: V3; hi: V3 } {
  expect(boxes).toHaveLength(1);
  const b = boxes[0];
  if (!b) throw new Error("no box");
  return b;
}

/** The bounds of a list of local points. */
function bounds(points: readonly V3[]): { lo: V3; hi: V3 } {
  const lo = (k: 0 | 1 | 2) => Math.min(...points.map((p) => p[k]));
  const hi = (k: 0 | 1 | 2) => Math.max(...points.map((p) => p[k]));
  return { lo: [lo(0), lo(1), lo(2)], hi: [hi(0), hi(1), hi(2)] };
}

/** The middle of a list of local points' bounds. */
function centre(points: readonly V3[]): V3 {
  const mid = (k: 0 | 1 | 2) =>
    (Math.min(...points.map((p) => p[k])) +
      Math.max(...points.map((p) => p[k]))) /
    2;
  return [mid(0), mid(1), mid(2)];
}

describe("optics hero models", () => {
  it("keeps the laser desk's catalogue top clear in the recipe's own terms", () => {
    // The catalogue's own rectangle and height: nothing may stand on it
    // below `CLEAR_TO`, neither a vertex nor a part whose bounds span the
    // area (a long box whose corners all lie outside it).
    const [surf] = HERO_CATALOGUE["laser-desk"].surfaces;
    if (!surf) throw new Error("laser-desk has no catalogue surface");
    const { a0, a1, d0, d1, h: h0 } = surf;
    const h1 = CLEAR_TO;
    const parts = partsOf("laser-desk");
    const inside = (p: V3) =>
      p[0] > a0 &&
      p[0] < a1 &&
      p[1] > d0 &&
      p[1] < d1 &&
      p[2] > h0 + 1e-6 &&
      p[2] < h1;
    expect(parts.flatMap(local).filter(inside)).toEqual([]);
    const over = parts
      .map((p, i) => ({ i, method: p.method, b: bounds(local(p)) }))
      .filter(
        ({ b }) =>
          b.lo[0] < a1 &&
          b.hi[0] > a0 &&
          b.lo[1] < d1 &&
          b.hi[1] > d0 &&
          b.lo[2] < h1 &&
          b.hi[2] > h0 + 1e-6,
      )
      .map(({ i, method }) => `${String(i)}:${method}`);
    expect(over).toEqual([]);
  });

  it("the slab is 1 : 4 : 9", () => {
    const ps = positions(
      placeMesh(buildHeroMesh("black-slab", 0, LOOK), 0, [0, 0, 0]),
    );
    const extent = (k: 0 | 1 | 2) =>
      Math.max(...ps.map((p) => p[k])) - Math.min(...ps.map((p) => p[k]));
    expect(extent(0)).toBeCloseTo(1.2, 6);
    expect(extent(2)).toBeCloseTo(0.3, 6);
    expect(extent(1)).toBeCloseTo(2.7, 6);
  });

  it("the turret's eye faces front", () => {
    const eye = one(partsOf("turret").filter((p) => p.flag === blinkFlag(0)));
    const [, d, h] = centre(local(eye));
    expect(d).toBeGreaterThan(0.2);
    // A little under the middle of its egg (h 0.4 to 1.16), as the
    // original's.
    expect(h).toBeGreaterThan(0.7);
    expect(h).toBeLessThan(0.78);
  });

  it("the turret's side shells stand open, off its middle shell", () => {
    // Mutation caught: the side shells back in the egg's own surface, or a
    // light part that closes the gap seen from the front.
    const light = partsOf("turret").filter(
      (p) => p.flag === FLAG.lit && Math.min(...(p.tint ?? [0])) > 0.85,
    );
    const atEye = light
      .map((p) => bounds(local(p)))
      .filter((b) => b.lo[2] < 0.9 && b.hi[2] > 0.9 && b.hi[1] > 0);
    const reach = atEye.map((b) =>
      b.lo[0] >= 0 ? [b.lo[0], b.hi[0]] : [-b.hi[0], -b.lo[0]],
    );
    const spine = reach.filter(([lo = 0]) => lo < 0.1).map(([, hi = 0]) => hi);
    const wing = reach.filter(([lo = 0]) => lo >= 0.1).map(([lo = 0]) => lo);
    expect(wing.length).toBeGreaterThan(0);
    expect(Math.min(...wing) - Math.max(...spine)).toBeGreaterThan(0.03);
  });

  it("stands the laser on the floor behind the stool, aimed at the sitter's back (0.25.1)", () => {
    // Jordi, 2026-10-12: the laser fires from behind the seated person, as
    // in the original's shot. Mutation caught: the laser back over the
    // stool or in front of it, its lens turned away from the stool, its
    // lens below the seat or far above a sitter's shoulders, the stool
    // turned with its back away from the laser, or the pedestal off the
    // floor.
    const parts = partsOf("laser-desk");
    const [s0, s1] = LAB_STOOL.seat;
    const B = LAB_STOOL.back;
    const spans = (p: Part, h0: number, h1: number) => {
      const hs = local(p).map((q) => q[2]);
      return (
        Math.abs(Math.min(...hs) - h0) < 1e-6 &&
        Math.abs(Math.max(...hs) - h1) < 1e-6
      );
    };
    const seat = one(
      parts.filter((p) => p.method === "lathe" && spans(p, s0, s1)),
    );
    const back = one(
      parts.filter((p) => p.method === "bevelBox" && spans(p, B.h0, B.h1)),
    );
    const lensDisc = one(parts.filter((p) => p.flag === blinkFlag(0)));
    const [sa, sd] = centre(local(seat));
    const [ba, bd] = centre(local(back));
    const [la, ld, lh] = centre(local(lensDisc));
    // The stool faces from its back towards its seat; the lens lies in its
    // rear arc, more than 135 degrees off the way it faces.
    const [fa, fd] = [sa - ba, sd - bd];
    const [ta, td] = [la - sa, ld - sd];
    const cos = (fa * ta + fd * td) / (Math.hypot(fa, fd) * Math.hypot(ta, td));
    expect(cos).toBeLessThan(Math.cos((135 * Math.PI) / 180));
    // Behind the stool's back, level with it: at a sitter's mid back.
    expect(Math.hypot(la - sa, ld - sd)).toBeGreaterThan(
      Math.hypot(ba - sa, bd - sd),
    );
    expect(lh).toBeGreaterThan(B.h0);
    expect(lh).toBeLessThan(B.h1);
    // The lens is a thin disc standing upright, facing along d.
    const lb = bounds(local(lensDisc));
    expect(lb.hi[1] - lb.lo[1]).toBeLessThan(0.03);
    expect(lb.hi[2] - lb.lo[2]).toBeGreaterThan(0.08);
    // The pedestal's foot stands on the floor just behind the lens.
    const foot = parts.filter((p) => {
      if (p.method !== "cylinder") return false;
      const b = bounds(local(p));
      const [ca, cd] = centre(local(p));
      return (
        Math.abs(b.lo[2]) < 1e-9 &&
        Math.abs(ca - la) < 1e-6 &&
        cd > ld &&
        cd - ld < 0.25 &&
        b.hi[0] - b.lo[0] > 0.25
      );
    });
    expect(foot).toHaveLength(1);
    // Nothing of the laser hangs over the stool: no part but the beam
    // guide reaches over the seat above the stool's back.
    const over = parts.filter((p) => {
      if (p.flag === blinkFlag(1)) return false;
      return local(p).some(
        (q) =>
          Math.hypot(q[0] - sa, q[1] - sd) < LAB_STOOL.seatR &&
          q[2] > B.h1 + 1e-6,
      );
    });
    expect(over).toEqual([]);
  });

  it("runs the beam guide level from inside the lens into the stool's back (0.25.1)", () => {
    // Jordi, 2026-10-12: a sloping beam that does not move looks broken.
    // Mutation caught: the beam tilted by more than 2 degrees, off the
    // lens's axis, starting in front of the lens or in the air, ending
    // short of the stool's back or running through it, or thick.
    const parts = partsOf("laser-desk");
    const beam = one(parts.filter((p) => p.flag === blinkFlag(1)));
    const lensDisc = one(parts.filter((p) => p.flag === blinkFlag(0)));
    const back = one(
      parts.filter((p) => {
        if (p.method !== "bevelBox") return false;
        const hs = local(p).map((q) => q[2]);
        return (
          Math.abs(Math.min(...hs) - LAB_STOOL.back.h0) < 1e-6 &&
          Math.abs(Math.max(...hs) - LAB_STOOL.back.h1) < 1e-6
        );
      }),
    );
    const b = bounds(local(beam));
    const lb = bounds(local(lensDisc));
    const kb = bounds(local(back));
    const [la, , lh] = centre(local(lensDisc));
    const width = LASER_DESK.beam.width;
    // Thin, and centred on the lens's axis.
    expect(b.hi[0] - b.lo[0]).toBeCloseTo(width, 9);
    expect((b.lo[0] + b.hi[0]) / 2).toBeCloseTo(la, 9);
    expect((b.lo[2] + b.hi[2]) / 2).toBeCloseTo(lh, 9);
    // Level within `BEAM_TILT_MAX`: what it rises over its run beyond its
    // own thickness.
    const run = b.hi[1] - b.lo[1];
    const rise = b.hi[2] - b.lo[2] - width;
    expect(run).toBeGreaterThan(0.1);
    expect(Math.atan2(Math.abs(rise), run)).toBeLessThan(BEAM_TILT_MAX);
    // It starts inside the lens disc and ends on the back's rear face.
    expect(b.hi[1]).toBeGreaterThan(lb.lo[1]);
    expect(b.hi[1]).toBeLessThan(lb.hi[1]);
    expect(b.hi[2] - b.lo[2]).toBeLessThan(lb.hi[2] - lb.lo[2]);
    expect(b.lo[1]).toBeCloseTo(kb.hi[1], 9);
    expect(b.lo[2]).toBeGreaterThan(kb.lo[2]);
    expect(b.hi[2]).toBeLessThan(kb.hi[2]);
  });

  it("gives the laser desk its five lights, one part each, in the breathe groups 0 to 4", () => {
    // Mutation caught: a light dropped or doubled, or a group moved.
    const parts = partsOf("laser-desk");
    for (let g = 0; g < 5; g++)
      expect(
        parts.filter((p) => p.flag === blinkFlag(g)),
        `group ${String(g)}`,
      ).toHaveLength(1);
    const blinking = parts.filter((p) => p.flag >= FLAG.blink);
    expect(blinking).toHaveLength(5);
  });

  it("keeps every laser desk part inside its footprint and on or over the floor", () => {
    // Mutation caught: a part of the laser, its tube or its rack
    // pushed past the 2.4 by 3.0 m footprint or under the floor.
    for (const p of partsOf("laser-desk"))
      for (const q of local(p)) {
        expect(Math.abs(q[0])).toBeLessThanOrEqual(1.2 + 1e-9);
        expect(Math.abs(q[1])).toBeLessThanOrEqual(1.5 + 1e-9);
        expect(q[2]).toBeGreaterThanOrEqual(-1e-9);
      }
  });

  it("keeps the laser desk under its triangle pin", () => {
    // 0.43.0: the rows of keys, the laser's works and the instrument rack
    // took it from 3094 to 3956, just inside the 4000 hero cap.
    expect(buildHeroMesh("laser-desk", 0, LOOK).count / 3).toBeLessThan(3980);
  });

  it("gives the laser a dark body on its white pedestal and a violet ring round the lens (0.43.0)", () => {
    // Mutation caught: the laser thin or pale again, off its pedestal, or
    // the ring gone, hidden behind the nose or no wider than the lens.
    const parts = partsOf("laser-desk");
    const lensBox = bounds(
      local(one(parts.filter((p) => p.flag === blinkFlag(0)))),
    );
    const L = LASER_DESK;
    const works = one(
      parts.filter((p) => {
        const b = bounds(local(p));
        return (
          p.method === "bevelBox" &&
          Math.abs(b.lo[2] - L.works.h0) < 1e-6 &&
          Math.abs(b.hi[2] - L.works.h1) < 1e-6
        );
      }),
    );
    expect(Math.max(...(works.tint ?? [1]))).toBeLessThan(0.15);
    const wb = bounds(local(works));
    expect(wb.hi[0] - wb.lo[0]).toBeGreaterThan(0.18);
    expect(wb.lo[2]).toBeLessThan(lensBox.lo[2]);
    expect(wb.hi[2]).toBeGreaterThan(lensBox.hi[2]);
    const halo = bounds(
      local(
        one(
          parts.filter(
            (p) =>
              p.method === "extrude" &&
              p.flag !== FLAG.lit &&
              (p.tint?.[2] ?? 0) > 0.9 &&
              (p.tint?.[0] ?? 1) < 0.3,
          ),
        ),
      ),
    );
    expect(halo.hi[0] - halo.lo[0]).toBeGreaterThan(
      1.4 * (lensBox.hi[0] - lensBox.lo[0]),
    );
    // In front of the nose, behind the lens's face.
    expect(halo.lo[1]).toBeLessThan(L.barrel.nose[1]);
    expect(halo.lo[1]).toBeGreaterThan(lensBox.lo[1]);
    // The pedestal reaches up into the works.
    const post = L.pedestal[L.pedestal.length - 1]?.[1] ?? 0;
    expect(post).toBeGreaterThan(wb.lo[2]);
  });

  it("lays the terminal's keys on its sloped deck, in front of the screen (0.43.0)", () => {
    // Mutation caught: the keys gone, off the deck, sunk into its slope or
    // floating over it.
    const { deck, monitor } = LASER_DESK;
    const [, , [fd, fh], [bd, bh]] = deck.side;
    const keys = partsOf("laser-desk")
      .filter((p) => p.method === "facet")
      .map((p) => local(p))
      .filter((ps) => bounds(ps).lo[1] > bd && bounds(ps).hi[2] < bh + 0.01);
    // The well, one long key and four rows of fourteen: a facet each half.
    expect(keys.length).toBeGreaterThanOrEqual(2 + 2 * 2 * (1 + 4 * 14));
    for (const ps of keys)
      for (const [a, d, h] of ps) {
        expect(a).toBeGreaterThan(deck.a0);
        expect(a).toBeLessThan(deck.a1);
        expect(d).toBeGreaterThan(monitor.d1);
        expect(d).toBeLessThan(fd);
        const over = h - (fh + ((bh - fh) * (fd - d)) / (fd - bd));
        expect(over).toBeGreaterThan(-1e-9);
        expect(over).toBeLessThan(0.0085);
      }
  });

  it("closes the monitor's bezel behind: its skirt starts inside the case (0.43.0)", () => {
    // Mutation caught: the skirt's rear edge standing off the case, a slit
    // to look into the hollow rim from behind and above.
    const M = LASER_DESK.monitor;
    const skirt = partsOf("laser-desk")
      .filter((p) => p.method === "facet")
      .map(local)
      .filter((ps) => {
        const b = bounds(ps);
        return b.lo[1] < M.d1 - 0.04 && b.hi[1] > M.d1 + 0.04;
      });
    expect(skirt).toHaveLength(16);
    const rear = skirt.flat().filter((q) => q[1] < M.d1 - 0.04);
    for (const [a, d, h] of rear) {
      expect(d).toBeGreaterThan(M.d0);
      expect(a).toBeGreaterThan(M.a0 + 0.002);
      expect(a).toBeLessThan(M.a1 - 0.002);
      expect(h).toBeGreaterThan(M.h0 + 0.002);
      expect(h).toBeLessThan(M.top - 0.002);
    }
  });

  it("rests the tube in its cradle and ends the cables in what they serve (0.43.0)", () => {
    // Mutation caught: the tube floating over its pedestal, the rack's
    // cable ending in the air beside the frame, or the monitor's cable
    // ending on the floor instead of in the side unit.
    const parts = partsOf("laser-desk");
    const boxesOf = (tint: Parameters<typeof inked>[1], method: string) =>
      inked(parts, tint, method).map((p) => bounds(local(p)));
    type Box = ReturnType<typeof bounds>;
    const meet = (p: Box, q: Box) =>
      ([0, 1, 2] as const).every(
        (k) => Math.min(p.hi[k], q.hi[k]) - Math.max(p.lo[k], q.lo[k]) > 0.002,
      );
    const { line, unit, rack, monitorBack, desk } = LASER_DESK;
    const tube = boxesOf(LINE_WHITE, "cylinderAlong");
    expect(tube).toHaveLength(1);
    const cradle = boxesOf(WORKS_BLACK, "box").filter(
      (b) => Math.abs((b.lo[0] + b.hi[0]) / 2 - line.foot) < 1e-6,
    );
    expect(cradle).toHaveLength(1);
    expect(tube.some((t) => cradle.some((c) => meet(t, c)))).toBe(true);
    const cables = boxesOf(CABLE_BLACK, "extrude");
    const top = cables.reduce((p, q) => (q.hi[2] > p.hi[2] ? q : p));
    const frame = boxesOf(STAINLESS, "box").filter(
      (b) => b.hi[2] > rack.top - 0.03,
    );
    expect(frame.some((f) => meet(f, top))).toBe(true);
    const behind = cables.filter((b) => b.hi[1] < 0);
    const unitBox: Box = {
      lo: [unit.a0, unit.d0, desk.top],
      hi: [unit.a1, unit.d1, unit.top],
    };
    const backBox: Box = {
      lo: [monitorBack.a0, monitorBack.d0, LASER_DESK.monitor.h0],
      hi: [monitorBack.a1, 0, monitorBack.top],
    };
    expect(behind.some((b) => meet(b, unitBox))).toBe(true);
    expect(behind.some((b) => meet(b, backBox))).toBe(true);
    for (const b of behind) expect(b.lo[2]).toBeGreaterThan(desk.top);
  });

  it("sets the terminal's two lines in blue and its boxed mark in grey on the screen (0.25.1)", () => {
    // Mutation caught: a line or the mark missing, set from the wrong
    // string, under the 3 mm floor, off the screen, or the second line not
    // set in under the end of the first.
    const parts = partsOf("laser-desk");
    const S = LASER_DESK.screen;
    const M = LASER_DESK.monitor;
    const onScreen = (p: Part) =>
      local(p).every(
        (q) =>
          q[0] >= S.a0 - 1e-9 &&
          q[0] <= S.a1 + 1e-9 &&
          q[2] >= S.h0 - 1e-9 &&
          q[2] <= S.h1 + 1e-9 &&
          q[1] > M.d1 + S.depth &&
          q[1] < M.d1 + S.depth + 0.003,
      );
    const blue = inked(parts, SCREEN_BLUE, "panel");
    expect(blue).toHaveLength(runsOfLines(MARKS.terminalLines));
    const grey = inked(parts, MARK_GREY, "panel");
    // The mark's runs and the four lines of its box.
    expect(grey).toHaveLength(runsOfLines(MARKS.terminalMark) + 4);
    for (const p of [...blue, ...grey]) expect(onScreen(p)).toBe(true);
    for (const p of blue) expect(heightOf(p)).toBeGreaterThanOrEqual(0.003);
    // Every stroke of the mark and its box is at least 3 mm across.
    for (const p of grey) {
      const b = bounds(local(p));
      expect(b.hi[0] - b.lo[0]).toBeGreaterThanOrEqual(0.003 - 1e-9);
      expect(b.hi[2] - b.lo[2]).toBeGreaterThanOrEqual(0.003 - 1e-9);
    }
    // The second line starts right of the first line's end and lower.
    const [first = ""] = MARKS.terminalLines;
    const firstRuns = runsOfLines(first);
    const firstBox = bounds(blue.slice(0, firstRuns).flatMap(local));
    const secondBox = bounds(blue.slice(firstRuns).flatMap(local));
    expect(secondBox.lo[0]).toBeGreaterThan(firstBox.hi[0]);
    expect(secondBox.hi[2]).toBeLessThan(firstBox.lo[2]);
    // The mark sits in the lower right, under and right of the text.
    const markBox = bounds(grey.flatMap(local));
    expect(markBox.hi[2]).toBeLessThan(secondBox.lo[2]);
    expect(markBox.lo[0]).toBeGreaterThan((S.a0 + S.a1) / 2);
  });

  it("splits the turret's shell with a seam down its front", () => {
    const seams = partsOf("turret").filter((p) => {
      const ps = local(p);
      const b = bounds(ps);
      return (
        p.flag === FLAG.lit &&
        Math.max(Math.abs(b.lo[0]), Math.abs(b.hi[0])) < 0.006 &&
        b.hi[1] > 0.2 &&
        b.lo[2] < 0.45
      );
    });
    expect(seams.length).toBeGreaterThan(0);
  });

  it("the eye panel is a portrait plate with a small dot in the middle of its lens", () => {
    const parts = partsOf("eye-panel");
    const plate = one(parts.filter((p) => p.method === "bevelBox"));
    const b = bounds(local(plate));
    const ratio = (b.hi[2] - b.lo[2]) / (b.hi[0] - b.lo[0]);
    expect(ratio).toBeGreaterThan(2.8);
    expect(ratio).toBeLessThan(3.2);
    const eye = parts.filter((p) => p.flag === blinkFlag(0)).map(local);
    const mids = eye.map(centre);
    for (const m of mids) {
      expect(m[0]).toBeCloseTo(mids[0]?.[0] ?? NaN, 6);
      expect(m[2]).toBeCloseTo(mids[0]?.[2] ?? NaN, 6);
    }
    const front = eye.reduce((f, p) =>
      bounds(p).hi[1] > bounds(f).hi[1] ? p : f,
    );
    const fb = bounds(front);
    expect(fb.hi[0] - fb.lo[0]).toBeLessThan(0.05);
  });

  it("builds the eye panel at the original's true size, its eye at standing eye height (0.25.1)", () => {
    // Mutation caught: the plate, the eye or the lens back at the old,
    // too large size, or the eye off its height.
    const S = EYE_PANEL_SIZE;
    expect(HERO_CATALOGUE["eye-panel"].top).toBe(S.h1);
    const parts = partsOf("eye-panel");
    const plate = bounds(
      local(one(parts.filter((p) => p.method === "bevelBox"))),
    );
    expect(plate.hi[0] - plate.lo[0]).toBeCloseTo(S.width, 9);
    expect(plate.lo[2]).toBeCloseTo(S.h0, 9);
    expect(plate.hi[2]).toBeCloseTo(S.h1, 9);
    const eye = parts.filter((p) => p.flag === blinkFlag(0)).map(local);
    const mid = centre(eye[0] ?? []);
    expect(mid[0]).toBeCloseTo(0, 9);
    expect(mid[2]).toBeCloseTo(S.eyeH, 9);
    const reach = (q: readonly V3[]) =>
      Math.max(...q.map((p) => Math.hypot(p[0] - mid[0], p[2] - mid[2])));
    const widest = Math.max(...eye.map(reach));
    expect(widest).toBeCloseTo(S.r, 9);
    // Every part stays on the plate.
    for (const p of parts) {
      const b = bounds(local(p));
      expect(b.lo[0]).toBeGreaterThanOrEqual(-S.width / 2 - 1e-9);
      expect(b.hi[0]).toBeLessThanOrEqual(S.width / 2 + 1e-9);
      expect(b.lo[2]).toBeGreaterThanOrEqual(S.h0 - 1e-9);
      expect(b.hi[2]).toBeLessThanOrEqual(S.h1 + 1e-9);
    }
  });

  it("the photo console's cross crosses in the middle of its photograph, in front of it", () => {
    // Mutation caught: the cross off the middle, behind the picture, or the
    // picture not filling the tube.
    const glows = partsOf("photo-console")
      .filter((p) => p.flag === FLAG.emissive)
      .map((p) => bounds(local(p)));
    const wide = (b: { lo: V3; hi: V3 }) => b.hi[0] - b.lo[0];
    const tall = (b: { lo: V3; hi: V3 }) => b.hi[2] - b.lo[2];
    const front = Math.max(...glows.map((b) => b.hi[1]));
    const cross = glows.filter((b) => b.hi[1] > front - 1e-6);
    const bar = only(cross.filter((b) => wide(b) > 0.4));
    const post = only(cross.filter((b) => tall(b) > 0.4));
    const all = {
      lo: Math.min(...glows.map((b) => b.lo[0])),
      hi: Math.max(...glows.map((b) => b.hi[0])),
    };
    const mid = (post.lo[0] + post.hi[0]) / 2;
    expect(mid).toBeCloseTo((all.lo + all.hi) / 2, 6);
    expect((bar.lo[2] + bar.hi[2]) / 2).toBeCloseTo(
      (post.lo[2] + post.hi[2]) / 2,
      6,
    );
    const back = Math.min(...glows.map((b) => b.lo[1]));
    expect(front - back).toBeGreaterThan(0.005);
  });

  it("names the eye panel on its badge, the words split as the original splits them (2.6f C13)", () => {
    // Mutation caught: the badge left blank, both words on the black, or
    // the words below the floor.
    expect(runsOfLines(MARKS.panelName)).toBeGreaterThan(3);
    const parts = partsOf("eye-panel");
    const ink = inked(parts, BADGE_INK, "panel");
    expect(ink).toHaveLength(runsOfLines(MARKS.panelName));
    const badge = parts
      .filter((p) => p.tint?.join() === BADGE_BLUE.join())
      .flatMap(local);
    expect(badge.length).toBeGreaterThan(0);
    for (const p of ink)
      expect(heightOf(p)).toBeGreaterThanOrEqual(0.003 - 1e-9);
    // The first word sits on the blue field.
    const first = MARKS.panelName.at(0) ?? "";
    const onBlue = ink.filter((p) =>
      local(p).every((q) => q[0] <= Math.max(...badge.map((b) => b[0])) + 1e-6),
    );
    expect(onBlue.length).toBeGreaterThanOrEqual(runsOfLines(first));
  });

  it("sets the first word inside the blue field and the last on the black, 2.5 mm proud and the same size (2.6f C17, 0.25.2)", () => {
    // Mutation caught: both words on the blue, a word off the badge, the
    // ink sunk into or floating off its field, or the two words at two
    // different sizes.
    const [first = "", last = ""] = MARKS.panelName;
    const parts = partsOf("eye-panel");
    const ink = inked(parts, BADGE_INK, "panel");
    const blue = parts
      .filter((p) => p.tint?.join() === BADGE_BLUE.join())
      .flatMap(local);
    const as = blue.map((q) => q[0]);
    const hs = blue.map((q) => q[2]);
    const [b0, b1] = [Math.min(...as), Math.max(...as)];
    const [c0, c1] = [Math.min(...hs), Math.max(...hs)];
    const inside = (q: V3, a0: number, a1: number, h0: number, h1: number) =>
      q[0] >= a0 - 1e-9 &&
      q[0] <= a1 + 1e-9 &&
      q[2] >= h0 - 1e-9 &&
      q[2] <= h1 + 1e-9;
    const onBlue = ink.filter((p) =>
      local(p).every((q) => inside(q, b0, b1, c0, c1)),
    );
    const onBlack = ink.filter((p) =>
      local(p).every((q) => inside(q, b1, BADGE.a1, BADGE.h0, BADGE.h1)),
    );
    expect(onBlue).toHaveLength(runsOfLines(first));
    expect(onBlack).toHaveLength(runsOfLines(last));
    for (const p of onBlack)
      for (const q of local(p))
        expect(q[1]).toBeCloseTo(BADGE.front + BADGE_INK_LIFT, 9);
    for (const p of onBlue)
      for (const q of local(p))
        expect(q[1]).toBeCloseTo(BADGE.front + BLUE_LIFT + BADGE_INK_LIFT, 9);
    expect(BADGE_INK_LIFT).toBeGreaterThanOrEqual(0.002);
    expect(BADGE_INK_LIFT).toBeLessThanOrEqual(0.003);
    const sizes = ink.map(heightOf);
    for (const h of sizes) expect(h).toBeCloseTo(sizes[0] ?? NaN, 9);
  });

  it("prints the photo console's wordmark in its own dark ink on the plate under its tube (2.6f C13)", () => {
    // Mutation caught: the wordmark missing or set from the wrong string,
    // off its plate, floating or sunk, or below the floor.
    expect(runsOfLines(MARKS.deskBadge)).toBeGreaterThan(3);
    const ink = inked(partsOf("photo-console"), DESK_BADGE_INK, "panel");
    expect(ink).toHaveLength(runsOfLines(MARKS.deskBadge));
    for (const p of ink) {
      expect(heightOf(p)).toBeGreaterThanOrEqual(0.003 - 1e-9);
      for (const q of local(p)) {
        expect(q[1]).toBeCloseTo(PLATE.d + DECAL_LIFT, 9);
        expect(q[2]).toBeGreaterThanOrEqual(PLATE.h0 - 1e-9);
        expect(q[2]).toBeLessThanOrEqual(PLATE.h1 + 1e-9);
        expect(q[0]).toBeGreaterThanOrEqual(PLATE.a0 - 1e-9);
        expect(q[0]).toBeLessThanOrEqual(PLATE.a1 + 1e-9);
      }
    }
  });
});
