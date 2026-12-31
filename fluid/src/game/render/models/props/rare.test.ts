/**
 * The rare props' own shape tests: what `propModels.test.ts`'s generic
 * checks do not pin for the canister cluster, the saucer poster and the
 * designer tower. Parts are found by their lighting flag and their tint,
 * in the recipe's own local `(a, d, h)` terms. The cluster stands its
 * canisters with a glowing crack and the maker's letters each, lays one
 * down with its open mouth glowing and spreads the puddle from that
 * mouth; the poster paints the saucer over the trees and sets its caption
 * in the band under the picture; the tower curves its front out of the
 * box behind it and carries the red display low and the badge high.
 */

import { describe, expect, it } from "vitest";

import type { PropKind } from "../../../world/types";
import { blinkFlag, createBuilder, FLAG, type V3 } from "../../geometry";
import { DECAL_LIFT, frameAt } from "../../kit";
import { LOOK } from "../../looks";
import { recordingKitAt, toLocal, type Part } from "../../modelChecks";
import { pixelRuns, textRows } from "../heroes/pixels";
import { MARKS, SIGNATURE } from "../marks";
import { buildProp } from "./index";
import {
  BADGE_PALE,
  SIGNATURE_INK,
  CAPTION_WHITE,
  CLOCK_RED,
  CONTROL_GREY,
  DEFRAG_PANE,
  LABEL_GLOW,
  LID_DARK,
  PIN_METAL,
  SAUCER_PICTURE,
  TUBE_DARK,
} from "./rare";

/** A prop kind's recorded parts, built once at the origin. */
function recorded(kind: PropKind, variant: number): Part[] {
  const builder = createBuilder();
  const parts: Part[] = [];
  buildProp(recordingKitAt(builder, parts), kind, variant, {
    look: LOOK,
  });
  return parts;
}

/** A part's points in the recipe's local `[a, d, h]`. */
const local = (p: Part): V3[] =>
  p.points.map((q) => toLocal(frameAt([0, 0, 0], 0), q));

/** The low end, high end and middle of some points along axis `i`. */
const span = (pts: readonly V3[], i: 0 | 1 | 2) => {
  const v = pts.map((q) => q[i]);
  return {
    lo: Math.min(...v),
    hi: Math.max(...v),
    mid: (Math.min(...v) + Math.max(...v)) / 2,
  };
};

describe("the rare props' models", () => {
  it("stands two canisters and lays one down in v0, one and one in v1, the puddle on the floor at the tipped one's mouth", () => {
    // Mutation caught: a canister missing, the puddle off the floor, or the
    // puddle away from the mouth.
    for (const [v, standing] of [
      [0, 2],
      [1, 1],
    ] as const) {
      const parts = recorded("ooze-canisters", v);
      // The knob alone reaches over 0.41 m: one per standing canister.
      const lids = parts.filter(
        (p) =>
          p.tint?.join() === LID_DARK.join() && span(local(p), 2).hi > 0.41,
      );
      expect(lids.length, `lids ${String(v)}`).toBe(standing);
      const glow = parts.filter((p) => p.flag === blinkFlag(0));
      const films = glow.filter((p) => span(local(p), 2).hi <= 0.006);
      expect(films.length, `films ${String(v)}`).toBeGreaterThanOrEqual(2);
      const mouth = glow.filter((p) => {
        const q = local(p);
        // The disc in the tipped canister's mouth: flat across `a`, wide in `d`.
        return (
          span(q, 0).hi - span(q, 0).lo < 0.01 &&
          span(q, 1).hi - span(q, 1).lo > 0.15
        );
      });
      expect(mouth.length, `mouth ${String(v)}`).toBe(1);
      const m = mouth[0];
      if (m === undefined) throw new Error("a mouth");
      const ma = span(local(m), 0).mid;
      for (const f of films)
        expect(span(local(f), 0).lo, `film ${String(v)}`).toBeGreaterThan(
          ma - 0.15,
        );
      // The glass of a standing canister glows over most of its height.
      const glass = glow.filter(
        (p) =>
          span(local(p), 2).lo < 0.06 &&
          span(local(p), 2).hi - span(local(p), 2).lo > 0.3,
      );
      expect(glass.length, `glass ${String(v)}`).toBe(standing);
      const label = parts.filter((p) => p.tint?.join() === LABEL_GLOW.join());
      expect(label.length, `label ${String(v)}`).toBe(
        2 * standing * pixelRuns(textRows(MARKS.canister)).length,
      );
    }
  });

  it("paints the saucer over the trees under a pale sky, with lights only under the disc", () => {
    // Mutation caught: the saucer below the tree line, or lights with no
    // disc above them.
    expect(SAUCER_PICTURE).toHaveLength(70);
    for (const r of SAUCER_PICTURE) expect(r).toHaveLength(46);
    const rowsWith = (ch: string) =>
      SAUCER_PICTURE.flatMap((r, y) => (r.includes(ch) ? [y] : []));
    expect(rowsWith("u").length).toBeGreaterThan(0);
    // The tall tree stands beside the saucer, never behind or before it.
    for (const row of SAUCER_PICTURE)
      if (/[umd]/.test(row)) expect(row).toMatch(/^[to]*[sh]+[umdg]+[sh]+$/);
    expect(Math.max(...rowsWith("u"), ...rowsWith("d"))).toBeLessThan(30);
    expect(
      SAUCER_PICTURE.slice(-19).every((row) => /^t+\.*$/.test(row)),
      "dark wood behind the caption",
    ).toBe(true);
    SAUCER_PICTURE.forEach((r, y) =>
      [...r].forEach((c, x) => {
        if (c !== "g") return;
        expect(
          SAUCER_PICTURE.slice(0, y).some((up) => /[umd]/.test(up[x] ?? "")),
          `${String(x)},${String(y)}`,
        ).toBe(true);
      }),
    );
  });

  it("hangs the sheet from 1.1 to 2.0 m, the caption as the font's runs in two lines low on the picture, four pins and one curled corner", () => {
    // Mutation caught: the caption above the picture, a pin missing, or a
    // flat corner.
    const parts = recorded("saucer-poster", 0);
    const pts = parts.flatMap(local);
    expect(span(pts, 2).lo).toBeGreaterThanOrEqual(1.1 - 1e-6);
    expect(span(pts, 2).hi).toBeLessThanOrEqual(2.0 + 1e-6);
    const caption = parts.filter(
      (p) => p.tint?.join() === CAPTION_WHITE.join(),
    );
    expect(caption).toHaveLength(
      pixelRuns(textRows("I WANT TO")).length +
        pixelRuns(textRows("BELIEVE")).length,
    );
    for (const p of caption) expect(span(local(p), 2).hi).toBeLessThan(1.37);
    expect(
      parts.filter((p) => p.tint?.join() === PIN_METAL.join()),
    ).toHaveLength(4);
    expect(
      parts.some((p) => p.method === "extrude" && span(local(p), 1).hi > 0.015),
    ).toBe(true);
  });

  it("shows the 40 in red low on the curved front, and the badge and signature near the top", () => {
    // Mutation caught: the display unlit, or the badge set as a plain bar.
    const parts = recorded("designer-tower", 0);
    const red = parts.filter(
      (p) => p.flag === FLAG.signal && p.tint?.join() === CLOCK_RED.join(),
    );
    expect(red).toHaveLength(pixelRuns(textRows(MARKS.towerClock)).length);
    for (const p of red) expect(span(local(p), 2).hi).toBeLessThan(0.4);
    const badge = parts.filter((p) => p.tint?.join() === BADGE_PALE.join());
    expect(badge).toHaveLength(pixelRuns(textRows(MARKS.towerBadge)).length);
    const signed = parts.filter((p) => p.tint?.join() === SIGNATURE_INK.join());
    expect(signed).toHaveLength(pixelRuns(SIGNATURE).length);
    for (const p of [...badge, ...signed])
      expect(span(local(p), 2).lo).toBeGreaterThan(0.45);
  });

  it("curves the tower's front out from the box behind it", () => {
    // Mutation caught: a flat box front.
    const pts = recorded("designer-tower", 0).flatMap(local);
    const frontAt = (h0: number, h1: number) =>
      Math.max(...pts.filter((q) => q[2] >= h0 && q[2] <= h1).map((q) => q[1]));
    expect(frontAt(0.1, 0.3)).toBeGreaterThan(frontAt(0.58, 0.62) + 0.03);
  });

  /** Variant 1's parts: the tower's, at the `+a` end, and the table's with its monitor. */
  const monitorParts = () => {
    const parts = recorded("designer-tower", 1);
    const beside = parts.filter((p) => span(local(p), 0).mid < 0.1);
    return { parts, beside, tower: parts.filter((p) => !beside.includes(p)) };
  };

  it("stands variant 1's tower at the +a end, whole, and the table at the -a end", () => {
    // Mutation caught: the table on the desk's side (`dress.ts` turns the
    // `+a` end to the desk), or the two standing in each other.
    const { beside, tower } = monitorParts();
    const bare = recorded("designer-tower", 0);
    expect(tower).toHaveLength(bare.length);
    const box = beside.flatMap(local);
    const own = tower.flatMap(local);
    expect(span(box, 0).lo).toBeCloseTo(-0.475, 6);
    expect(span(own, 0).lo).toBeGreaterThan(span(box, 0).hi + 0.1);
    const alone = bare.flatMap(local);
    for (const i of [0, 1, 2] as const)
      expect(span(own, i).hi - span(own, i).lo).toBeCloseTo(
        span(alone, i).hi - span(alone, i).lo,
        6,
      );
  });

  it("keeps variant 1 inside its footprint and under its top, the same floats twice", () => {
    // Mutation caught: a foot or a control that sticks out of the envelope
    // `world/footprints.ts` fixes.
    const once = monitorParts().parts.flatMap(local);
    expect(monitorParts().parts.flatMap(local)).toEqual(once);
    for (const [i, half] of [
      [0, 0.475],
      [1, 0.225],
    ] as const) {
      expect(span(once, i).lo).toBeGreaterThanOrEqual(-half - 1e-6);
      expect(span(once, i).hi).toBeLessThanOrEqual(half + 1e-6);
    }
    expect(span(once, 2).lo).toBeCloseTo(0, 6);
    expect(span(once, 2).hi).toBeLessThanOrEqual(0.95 + 1e-6);
    expect(span(once, 2).hi).toBeGreaterThan(0.88);
  });

  it("sets the picture in front of the tube's face and behind the bezel's front, with nothing before it", () => {
    // Mutation caught: a picture that stands out of the case, one inside the
    // tube, or a bezel that covers a corner of it.
    const { beside } = monitorParts();
    const pane = DEFRAG_PANE;
    const picture = pane.d + DECAL_LIFT;
    const tube = beside.filter((p) => p.tint?.join() === TUBE_DARK.join());
    expect(tube).toHaveLength(1);
    const face = local(tube[0]!);
    expect(span(face, 1).hi).toBeCloseTo(pane.d, 6);
    expect(span(face, 0).lo).toBeLessThan(pane.a0);
    expect(span(face, 0).hi).toBeGreaterThan(pane.a1);
    expect(span(face, 2).lo).toBeLessThan(pane.h0);
    expect(span(face, 2).hi).toBeGreaterThan(pane.h1);
    const front = span(beside.flatMap(local), 1).hi;
    expect(front).toBeGreaterThan(picture + 0.003);
    // No corner of a part that reaches past the picture lies over it.
    for (const p of beside)
      for (const [a, d, h] of local(p))
        if (d > pane.d + 1e-6)
          expect(
            a > pane.a0 && a < pane.a1 && h > pane.h0 && h < pane.h1,
            `${String(a)} ${String(d)} ${String(h)}`,
          ).toBe(false);
  });

  it("gives the monitor one green lamp, five controls and the badge at its lower left", () => {
    // Mutation caught: the lamp unlit, the badge left out, run into the
    // controls or over the opening's edge, or the signature drawn with it.
    const { beside } = monitorParts();
    const lamps = beside.filter((p) => p.flag === FLAG.signal);
    expect(lamps).toHaveLength(1);
    const [r, g] = lamps[0]?.tint ?? [1, 0];
    expect(g).toBeGreaterThan(r * 2);
    const controls = beside.filter(
      (p) => p.tint?.join() === CONTROL_GREY.join(),
    );
    expect(controls).toHaveLength(5);
    const name = beside.filter((p) => p.tint?.join() === BADGE_PALE.join());
    expect(name).toHaveLength(pixelRuns(textRows(MARKS.towerBadge)).length);
    const ink = name.flatMap(local);
    expect(span(ink, 0).lo).toBeGreaterThan(DEFRAG_PANE.a0 - 0.03);
    expect(span(ink, 0).hi).toBeLessThan(
      span(controls.flatMap(local), 0).lo - 0.005,
    );
    expect(span(ink, 2).hi).toBeLessThan(DEFRAG_PANE.h0 - 0.02);
    expect(
      beside.filter((p) => p.tint?.join() === SIGNATURE_INK.join()),
    ).toHaveLength(0);
  });
});
