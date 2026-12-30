/**
 * The snow: grain that boils everywhere and changes its light nowhere, and
 * the line it reads.
 */

import { describe, expect, it } from "vitest";

import { LAYER_SIZE } from "../layers";
import { MARKS } from "../models/marks";
import {
  blockMeans,
  brightnessStep,
  changed,
  paintingContext,
  recordingContext,
} from "../outside/recorder";
import { NO_SCREEN_STATE, SCREEN_FPS, type ScreenState } from "./index";
import { snow } from "./snow";

const FPS = SCREEN_FPS.snow;
const LINE: ScreenState = { line: true };

/** Pixels a side of the blocks the flash check looks at. */
const BLOCK = 8;

/** The pixels of picture `i`. */
function picture(i: number, state: ScreenState = NO_SCREEN_STATE): Uint8Array {
  const { ctx, pixels } = paintingContext(1, LAYER_SIZE);
  snow(ctx, i / FPS, state);
  return pixels;
}

const means = (i: number, state?: ScreenState) =>
  blockMeans(picture(i, state), LAYER_SIZE, BLOCK);

/** The furthest any one value goes between two pictures. */
const furthest = (a: Uint8Array, b: Uint8Array) =>
  a.reduce((most, v, i) => Math.max(most, Math.abs(v - b[i]!)), 0);

describe("the snow", () => {
  it("is grain of two by two pixels", () => {
    // Mutation caught: grain of one pixel, which the mipmaps make grey, or
    // coarse grain.
    const p = picture(3);
    const at = (x: number, y: number) => p[3 * (y * LAYER_SIZE + x)]!;
    let [along, down] = [0, 0];
    for (let y = 0; y < LAYER_SIZE - 2; y += 2)
      for (let x = 0; x < LAYER_SIZE - 2; x += 2) {
        expect(at(x + 1, y)).toBe(at(x, y));
        expect(at(x, y + 1)).toBe(at(x, y));
        if (Math.abs(at(x + 2, y) - at(x, y)) > 60) along++;
        if (Math.abs(at(x, y + 2) - at(x, y)) > 60) down++;
      }
    const grains = (LAYER_SIZE / 2 - 1) ** 2;
    expect(along / grains).toBeGreaterThan(1 / 3);
    expect(down / grains).toBeGreaterThan(1 / 3);
  });

  it("differs in more than a third of its pixels from picture to picture", () => {
    // Mutation caught: a still picture, one that scrolls a row at a time, or
    // two pictures that take turns.
    const run = [0, 1, 2, 3].map((i) => picture(i));
    for (const [i, a] of run.entries())
      for (const b of run.slice(i + 1))
        expect(changed(a, b)).toBeGreaterThan(1 / 3);
  });

  it("keeps the light of every block of eight pixels", () => {
    // Mutation caught: plain random grain, whose blocks flicker one by one.
    let before = means(0);
    for (let i = 1; i <= 2 * FPS; i++) {
      const next = means(i);
      expect(furthest(before, next)).toBeLessThanOrEqual(8);
      before = next;
    }
  });

  it("is cold and bright: more blue than green than red, and no dark tube", () => {
    // Mutation caught: a neutral grey, or snow that is mostly black.
    const sums = [0, 0, 0];
    means(5).forEach((v, i) => (sums[i % 3]! += v));
    const [r, g, b] = sums.map((sum) => sum / (LAYER_SIZE / BLOCK) ** 2);
    expect(r!).toBeGreaterThan(110);
    expect(g!).toBeGreaterThan(r! + 8);
    expect(b!).toBeGreaterThan(g! + 15);
  });

  it("has a faint band that wanders over the tube", () => {
    // Mutation caught: no band, a band that stands, or one that jumps.
    const rows = (i: number) => {
      const m = means(i);
      const wide = LAYER_SIZE / BLOCK;
      return Array.from({ length: wide }, (_, y) => {
        let sum = 0;
        for (let x = 0; x < wide; x++) sum += m[3 * (y * wide + x)]!;
        return sum / wide;
      });
    };
    /** The row of the band's middle: the one furthest from the brightest. */
    const middle = (i: number) => {
      const r = rows(i);
      const low = Math.min(...r);
      expect(Math.max(...r) - low).toBeGreaterThan(5);
      expect(Math.max(...r) - low).toBeLessThan(40);
      const dark = r.flatMap((v, y) => (v < low + 2 ? [y] : []));
      return dark.reduce((a, b) => a + b, 0) / dark.length;
    };
    const [a, b, c] = [2 * FPS, 3 * FPS, 4 * FPS].map(middle);
    expect(b! - a!).toBeGreaterThan(1);
    expect(b! - a!).toBeLessThan(8);
    expect(Math.abs(c! - b! - (b! - a!))).toBeLessThan(2);
  });

  it("hands its grain over as one picture, with few calls", () => {
    // Mutation caught: a call for every grain, about 4,600 a picture and
    // twelve pictures a second.
    for (const [state, most] of [
      [NO_SCREEN_STATE, 10],
      [LINE, 40],
    ] as const) {
      const { ctx, calls } = recordingContext();
      snow(ctx, 1, state);
      expect(calls.filter(([name]) => name !== "set").length).toBeLessThan(
        most,
      );
    }
  });

  it("draws the same picture for the whole of its twelfth of a second", () => {
    const calls = (t: number) => {
      const r = recordingContext();
      snow(r.ctx, t, LINE);
      return r.calls;
    };
    expect(calls(7 / FPS + 0.01)).toEqual(calls(7 / FPS));
    expect(calls(8 / FPS)).not.toEqual(calls(7 / FPS));
  });
});

describe("the line in the snow", () => {
  it("is drawn in one row across the middle, and only while it is on", () => {
    // Mutation caught: the line there all the time, broken into two rows, or
    // spelled anywhere but in the marks.
    const words = (state: ScreenState) => {
      const { ctx, calls } = recordingContext();
      snow(ctx, 1, state);
      return calls.filter(([name]) => name === "fillText").map((c) => c[1]);
    };
    expect(words(NO_SCREEN_STATE)).toEqual([]);
    expect(new Set(words(LINE))).toEqual(new Set([MARKS.snowLine]));
    // The rows the line changes, on the painting context.
    const [off, on] = [picture(9), picture(9, LINE)];
    const hit: number[] = [];
    for (let i = 0; i < off.length; i += 3)
      if (Math.abs(off[i]! - on[i]!) >= 26)
        hit.push(Math.floor(i / 3 / LAYER_SIZE));
    const [top, bottom] = [Math.min(...hit), Math.max(...hit)];
    expect(bottom - top).toBeLessThan(LAYER_SIZE / 5);
    expect(Math.abs((top + bottom) / 2 - LAYER_SIZE / 2)).toBeLessThan(6);
  });

  it("lets the grain show through its letters at about half strength", () => {
    // Mutation caught: solid letters, or letters the grain eats. The painting
    // context fills each letter's box, so the middle row is all letter.
    const y = LAYER_SIZE / 2;
    const span = (p: Uint8Array) => {
      const row = Array.from({ length: 100 }, (_, x) => {
        return p[3 * (y * LAYER_SIZE + 78 + x)]!;
      });
      return Math.max(...row) - Math.min(...row);
    };
    const ratio = span(picture(9, LINE)) / span(picture(9));
    expect(ratio).toBeGreaterThan(0.35);
    expect(ratio).toBeLessThan(0.65);
  });

  it("comes, goes and comes again without a flash", () => {
    // Binding, for people whom flashing light makes ill: the moments the
    // line switches, within one picture and from one to the next. Mutation
    // caught: a line on a dark or bright bar right across the tube.
    const steps = [false, true, false, true, false];
    for (const move of [0, 1]) {
      const frame = (i: number) => means(20 + i * move, { line: steps[i]! });
      for (let i = 1; i < steps.length; i++)
        expect(changed(frame(i - 1), frame(i))).toBeLessThan(0.25);
      expect(brightnessStep(frame, steps.length)).toBeLessThanOrEqual(5);
    }
  });
});
