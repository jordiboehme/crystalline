/**
 * The marked props' own shape tests: what `propModels.test.ts`'s generic
 * checks do not pin for the marked crate and the gravity console. Parts
 * are found by their lighting flag and their tint, in the recipe's own
 * local `(a, d, h)` terms. The crate carries the maker's round C and its
 * word on all four of its sides, on the top crate when it stands on a
 * stack. The console sets its two readouts in three groups that share the
 * common pixels and two buttons in two more, slants its deck up to the back over a waist-high
 * pillar, and carries the dial's one needle above the pillar and the mark
 * on the pillar below the deck.
 */

import { describe, expect, it } from "vitest";

import type { PropKind } from "../../../world/types";
import { GRAVITY_GROUP } from "../../blink";
import { blinkFlag, createBuilder, type V3 } from "../../geometry";
import { frameAt } from "../../kit";
import { LOOK } from "../../looks";
import { recordingKitAt, toLocal, type Part } from "../../modelChecks";
import { pixelRuns, textRows } from "../heroes/pixels";
import { MARK_BLUE, MARKS } from "../marks";
import { PROP_BANK } from "./common";
import { buildProp } from "./index";
import {
  DECK_GREY,
  NEEDLE,
  READOUT,
  READOUT_WINDOW,
  sharedRows,
} from "./marked";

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

describe("sharedRows", () => {
  it("splits two pictures into what both light and what only one does, flush right", () => {
    // Mutation caught: the narrower one set flush left, or a cell in two.
    expect(sharedRows(["##", ".#"], ["#.#.", "..##"])).toEqual({
      both: ["..#.", "...#"],
      onlyA: ["...#", "...."],
      onlyB: ["#...", "..#."],
    });
    expect(sharedRows(["#"], ["#"])).toEqual({
      both: ["#"],
      onlyA: ["."],
      onlyB: ["."],
    });
  });
});

describe("the marked props' models", () => {
  it("stencils the round C and the word on all four sides of the crate, on the top crate of the stack", () => {
    // Mutation caught: a side left blank, or the mark on the stack's base.
    const runs = pixelRuns(textRows(MARKS.capsuleWord)).length;
    const flat = (q: readonly V3[], i: 0 | 1) =>
      span(q, i).hi - span(q, i).lo < 1e-6;
    for (const v of [0, 1]) {
      const marks = recorded("marked-crate", v).filter(
        (p) => p.tint?.join() === MARK_BLUE.join(),
      );
      const faces = new Map<string, number>();
      for (const p of marks) {
        const q = local(p);
        const face =
          flat(q, 1) && span(q, 1).lo > 0
            ? "front"
            : flat(q, 1) && span(q, 1).hi < 0
              ? "back"
              : flat(q, 0) && span(q, 0).lo > 0
                ? "right"
                : flat(q, 0) && span(q, 0).hi < 0
                  ? "left"
                  : null;
        if (face === null)
          throw new Error(`a mark part off every face (variant ${String(v)})`);
        faces.set(face, (faces.get(face) ?? 0) + 1);
        if (v === 1)
          expect(span(q, 2).lo, "on the top crate").toBeGreaterThan(0.85);
      }
      expect([...faces.keys()].sort(), String(v)).toEqual([
        "back",
        "front",
        "left",
        "right",
      ]);
      for (const [face, n] of faces)
        expect(n, `${face} ${String(v)}`).toBeGreaterThanOrEqual(runs);
    }
  });

  it("sets both readouts in one place, 1G in groups 0 and 1 and 300G in groups 0 and 2", () => {
    // Mutations caught: 1G in a size of its own or set flush left, a pixel
    // drawn twice (it would shimmer), or a digit in the wrong group.
    const parts = recorded("gravity-console", 0);
    const inGroup = (n: number) => parts.filter((p) => p.flag === blinkFlag(n));
    const G = GRAVITY_GROUP;
    const shapes = [G.both, G.rest, G.on].map((n) =>
      inGroup(n).map((p) => {
        expect(p.tint).toEqual(READOUT);
        const q = local(p);
        return { a: span(q, 0), h: span(q, 2) };
      }),
    );
    const all = shapes.flat();
    const left = Math.min(...all.map((s) => s.a.lo));
    const top = Math.max(...all.map((s) => s.h.hi));
    const px = (top - Math.min(...all.map((s) => s.h.lo))) / 5;
    const want = textRows(MARKS.gravity);
    /** The cells some groups light, each with how often it is drawn. */
    const cells = (groups: typeof shapes) => {
      const seen = new Map<string, number>();
      for (const s of groups.flat()) {
        const row = Math.round((top - s.h.hi) / px);
        const to = Math.round((s.a.hi - left) / px);
        for (let c = Math.round((s.a.lo - left) / px); c < to; c++) {
          const cell = `${String(row)},${String(c)}`;
          seen.set(cell, (seen.get(cell) ?? 0) + 1);
        }
      }
      return seen;
    };
    const picture = (groups: typeof shapes) => {
      const lit = cells(groups);
      return want.map((row, y) =>
        [...row]
          .map((_, x) => (lit.has(`${String(y)},${String(x)}`) ? "#" : "."))
          .join(""),
      );
    };
    const [both, rest, on] = shapes as [
      (typeof shapes)[number],
      (typeof shapes)[number],
      (typeof shapes)[number],
    ];
    expect(picture([both, on])).toEqual(want);
    const width = want[0]!.length;
    expect(picture([both, rest])).toEqual(
      textRows(MARKS.gravityRest).map((row) => row.padStart(width, ".")),
    );
    expect(Math.max(...cells(shapes).values())).toBe(1);
    // The G is shared: it stands still when the console is switched.
    expect(picture([both]).map((row) => row.slice(-3))).toEqual(textRows("G"));
  });

  it("stands the digits on a window as black as a digit that is off", () => {
    // Mutation caught: a grey window, on which the unlit 300G shows beside
    // the 1G.
    expect(READOUT_WINDOW).toEqual([0, 0, 0]);
    const windows = recorded("gravity-console", 0).filter(
      (p) => p.tint?.every((v) => v === 0) === true,
    );
    expect(windows).toHaveLength(1);
  });

  it("lights the two lamp buttons in groups of their own", () => {
    const parts = recorded("gravity-console", 0);
    const G = GRAVITY_GROUP;
    const lamps = [G.green, G.red].map((n) =>
      parts.filter((p) => p.flag === blinkFlag(n)),
    );
    expect(lamps.map((l) => l.length)).toEqual([1, 1]);
    const [green, red] = lamps.map((l) => l[0]!.tint!);
    expect(green![1]).toBeGreaterThan(green![0]);
    expect(red![0]).toBeGreaterThan(red![1]);
    expect(parts.filter((p) => p.flag > blinkFlag(4))).toEqual([]);
    expect(PROP_BANK["gravity-console"]).toBe("gravity");
  });

  it("slants the deck up to the back over a waist-high pillar, with the dial's needle above and the mark below", () => {
    // Mutation caught: a flat deck, the needle missing, or the mark on the
    // deck instead of the pillar.
    const parts = recorded("gravity-console", 0);
    const pts = parts.flatMap(local);
    const topAt = (lo: number, hi: number) =>
      Math.max(...pts.filter((q) => q[1] >= lo && q[1] <= hi).map((q) => q[2]));
    expect(topAt(-0.2, -0.1)).toBeGreaterThan(topAt(0.12, 0.22) + 0.08);
    // The facia behind the deck reaches the back band on its own, so the
    // deck's own points are held to the same rule.
    const deck = parts
      .filter((p) => p.tint?.join() === DECK_GREY.join())
      .flatMap(local);
    const deckTop = (lo: number, hi: number) =>
      Math.max(
        ...deck.filter((q) => q[1] >= lo && q[1] <= hi).map((q) => q[2]),
      );
    expect(deckTop(-0.2, -0.1)).toBeGreaterThan(deckTop(0.12, 0.22) + 0.08);
    expect(deckTop(0.12, 0.22)).toBeGreaterThanOrEqual(0.85);
    expect(parts.filter((p) => p.tint?.join() === NEEDLE.join())).toHaveLength(
      1,
    );
    const mark = parts.filter((p) => p.tint?.join() === MARK_BLUE.join());
    expect(mark.length).toBeGreaterThan(0);
    for (const p of mark) expect(span(local(p), 2).hi).toBeLessThan(0.85);
  });
});
