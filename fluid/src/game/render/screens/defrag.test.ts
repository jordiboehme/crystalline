/**
 * The block map: its cells as a pure function of the time, how little of it
 * changes from one picture to the next, and that it goes on from pass to pass
 * without a flash.
 */

import { describe, expect, it } from "vitest";

import { LAYER_SIZE } from "../layers";
import { BLOCK_MAP_WORDS } from "../models/marks";
import {
  blockMeans,
  brightnessStep,
  jumpsPerSecond,
  paintingContext,
  recordingContext,
} from "../outside/recorder";
import {
  BLOCK,
  DEFRAG_PASS,
  DEFRAG_RUN,
  MAP_COLS,
  MAP_FPS,
  MAP_ROWS,
  defrag,
  defragCells,
} from "./defrag";
import { SCREEN_FPS, screenStillAt } from "./index";

/** Seconds between two pictures. */
const PICTURE = 1 / SCREEN_FPS.defrag;

const count = (cells: Uint8Array, state: number): number =>
  cells.reduce((n, c) => n + (c === state ? 1 : 0), 0);

/** The times of all pictures from `from` up to and without `until`. */
const times = (from: number, until: number): number[] =>
  Array.from(
    { length: Math.round((until - from) / PICTURE) },
    (_, i) => from + i * PICTURE,
  );

describe("defragCells", () => {
  it("answers 38 by 9 cells, the same at the same time", () => {
    // Mutation caught: a map that remembers what it was asked before.
    const late = 2.4 * DEFRAG_PASS;
    const first = defragCells(late);
    expect([MAP_COLS, MAP_ROWS]).toEqual([38, 9]);
    expect(first).toHaveLength(38 * 9);
    defragCells(3)[7] = 99;
    defragCells(late)[0] = 99;
    expect(defragCells(late)).toEqual(first);
    expect(defragCells(3)).not.toContain(99);
    for (const c of first) expect(Object.values(BLOCK)).toContain(c);
  });

  it("holds one read and one write mark and changes three cells at most, over some hundred passes", () => {
    // Whole passes, so the rests and the restarts are in it too. The faults
    // are gathered and looked at once, since an `expect` for each of so many
    // pictures would take most of the time. Mutation caught: the write mark
    // set on the block still being read, which every third pass or so comes to,
    // a mark left behind, or a new layout put up in one go.
    const faults: string[] = [];
    let before = defragCells(0);
    for (const t of times(0, 150 * DEFRAG_PASS)) {
      const cells = defragCells(t);
      let [reading, writing, moved] = [0, 0, 0];
      for (let i = 0; i < cells.length; i++) {
        if (cells[i] === BLOCK.reading) reading++;
        if (cells[i] === BLOCK.writing) writing++;
        if (cells[i] !== before[i]) moved++;
      }
      if (reading !== 1 || writing !== 1 || moved > 3)
        faults.push(`${String(t)}: ${[reading, writing, moved].join(" ")}`);
      before = cells;
    }
    expect(faults).toEqual([]);
  }, 30_000);

  it("moves as often as its pictures are shown", () => {
    // Mutation caught: one of the two rates changed alone, so that marks jump
    // or pictures repeat.
    expect(MAP_FPS).toBe(SCREEN_FPS.defrag);
  });

  it("grows one done run from the top left, which never shrinks in a pass", () => {
    // Mutation caught: a done block behind a gap, or one that falls back.
    for (const pass of [0, 1, 7]) {
      const from = pass * DEFRAG_PASS;
      let before = 0;
      for (const t of times(from, from + DEFRAG_RUN)) {
        const cells = defragCells(t);
        const done = count(cells, BLOCK.done);
        expect(done).toBeGreaterThanOrEqual(before);
        before = done;
        const run = cells.slice(0, cells.lastIndexOf(BLOCK.done) + 1);
        expect(
          run.every(
            (c) => c === BLOCK.done || c === BLOCK.bad || c === BLOCK.unmovable,
          ),
          String(t),
        ).toBe(true);
      }
      const start = defragCells(from);
      expect(count(start, BLOCK.done)).toBeGreaterThan(0);
      const end = defragCells(from + DEFRAG_RUN);
      expect(count(end, BLOCK.used)).toBe(0);
      expect(count(end, BLOCK.done)).toBeGreaterThan(150);
    }
  });

  it("moves the front within any two seconds of a run", () => {
    // Mutation caught: a front that waits, so two looks show one picture.
    for (const t of times(0, DEFRAG_RUN - 2))
      expect(count(defragCells(t + 2), BLOCK.done)).toBeGreaterThan(
        count(defragCells(t), BLOCK.done),
      );
  });

  it("starts every pass with a layout of its own, on the same disk", () => {
    // Mutation caught: the pass number left out of the layout.
    const [a, b, c] = [0, 1, 2].map((p) => defragCells(p * DEFRAG_PASS));
    const differ = (x: Uint8Array, y: Uint8Array) =>
      x.filter((v, i) => v !== y[i]).length;
    expect(differ(a!, b!)).toBeGreaterThan(40);
    expect(differ(b!, c!)).toBeGreaterThan(40);
    for (const state of [BLOCK.bad, BLOCK.unmovable]) {
      const at = (cells: Uint8Array) =>
        [...cells].flatMap((v, i) => (v === state ? [i] : []));
      expect(at(a!).length).toBeGreaterThan(0);
      expect(at(b!)).toEqual(at(a!));
    }
  });

  it("holds still, with reduced motion, with the front about a third down", () => {
    // Mutation caught: a still at the start of a pass, with no front to see.
    const cells = defragCells(screenStillAt("defrag"));
    const row = cells.indexOf(BLOCK.writing) / MAP_COLS;
    expect(row).toBeGreaterThan(2.5);
    expect(row).toBeLessThan(4);
    expect(count(cells, BLOCK.used)).toBeGreaterThan(60);
  });
});

describe("the block map's picture", () => {
  const painted = (t: number) => {
    const { ctx, pixels } = paintingContext(1, LAYER_SIZE);
    defrag(ctx, t);
    return pixels;
  };

  it("does not flash across the end of a pass and the start of the next", () => {
    // The limits of `index.test.ts`, run where the whole map is laid out
    // anew. Mutation caught: a restart in one picture.
    const fps = SCREEN_FPS.defrag;
    const means = new Map<number, Uint8Array>();
    const frame = (from: number) => (i: number) => {
      const t = from + i / fps;
      const known = means.get(t) ?? blockMeans(painted(t), LAYER_SIZE, 8);
      means.set(t, known);
      return known;
    };
    for (const pass of [1, 2])
      for (const [from, until] of [
        [DEFRAG_RUN - 3, DEFRAG_RUN + 12],
        [DEFRAG_PASS - 6, DEFRAG_PASS + 3],
      ] as const) {
        const at = frame((pass - 1) * DEFRAG_PASS + from);
        const frames = Math.round((until - from) * fps);
        expect(jumpsPerSecond(at, frames, fps)).toBeLessThanOrEqual(3);
        expect(brightnessStep(at, frames)).toBeLessThanOrEqual(5);
      }
  }, 60_000);

  it("sets its letters on the alphabetic baseline, inside the layer", () => {
    // Mutation caught: a word that runs off its box, or a letter as wide as
    // the font makes it and not as its column.
    const { ctx, calls } = recordingContext();
    defrag(ctx, screenStillAt("defrag"));
    const drawn = calls.filter(([name]) => name === "fillText");
    expect(drawn.length).toBeGreaterThan(100);
    for (const [, letter, x, y, width] of drawn) {
      expect(letter).toHaveLength(1);
      expect(x).toBeGreaterThan(0);
      expect(x).toBeLessThan(LAYER_SIZE);
      expect(y).toBeLessThan(LAYER_SIZE);
      expect(width).toBeLessThanOrEqual(LAYER_SIZE / 40);
    }
    expect(
      calls.some(
        ([, name, v]) => name === "textBaseline" && v !== "alphabetic",
      ),
    ).toBe(false);
  });

  /** The words on the screen at `t`, 40 letters a row; fails on two in one place. */
  const textAt = (t: number): string => {
    const { ctx, calls } = recordingContext();
    defrag(ctx, t);
    const rows = new Map<number, Map<number, string>>();
    for (const [name, letter, x, y] of calls) {
      if (name !== "fillText") continue;
      const row = rows.get(y as number) ?? new Map<number, string>();
      const col = Math.floor((x as number) / (LAYER_SIZE / 40));
      expect(row.has(col), `${String(letter)} on another letter`).toBe(false);
      rows.set(y as number, row.set(col, letter as string));
    }
    return [...rows]
      .sort(([a], [b]) => a - b)
      .map(([, row]) =>
        Array.from({ length: 40 }, (_, col) => row.get(col) ?? " ").join(""),
      )
      .join("\n");
  };

  it("reads its words from the marks, row by row", () => {
    // Mutation caught: a word left out, or set across another one.
    const text = textAt(screenStillAt("defrag"));
    const { reading, writing, ...always } = BLOCK_MAP_WORDS;
    for (const word of Object.values(always)) expect(text).toContain(word);
    expect(text.includes(reading) || text.includes(writing)).toBe(true);
    expect(text).toMatch(/\d%/);
    expect(text).toMatch(/00:0\d:\d\d/);
  });

  it("starts every row of the left box in one column", () => {
    // Mutation caught: the lower rows set half a letter further in.
    const { ctx, calls } = recordingContext();
    defrag(ctx, screenStillAt("defrag"));
    const first = (row: number) =>
      Math.min(
        ...calls.flatMap(([name, , x, y]) =>
          name === "fillText" && Math.floor((y as number) / 16) === row
            ? [x as number]
            : [],
        ),
      );
    expect([13, 14].map(first)).toEqual([first(11), first(11)]);
  });

  it("keeps the place and the share apart, at the end of a pass too", () => {
    // Mutation caught: the full share set right behind the longest number.
    for (const pass of [0, 1, 2])
      expect(textAt(pass * DEFRAG_PASS + DEFRAG_RUN)).toMatch(
        /\w \d,\d{3} 100%/,
      );
  });
});
