import { describe, expect, it } from "vitest";

import { LAYER_SIZE } from "../layers";
import {
  blockMeans,
  brightnessStep,
  changed,
  jumpsPerSecond,
  paintingContext,
  recordingContext,
} from "../outside/recorder";
import {
  NO_SCREEN_STATE,
  SCREEN_FPS,
  SCREEN_IDS,
  drawScreen,
  screenStillAt,
  type ScreenId,
  type ScreenState,
} from "./index";

/** Pixels a side of the blocks the flash check looks at. */
const BLOCK = 8;

/**
 * How far the mean of the whole picture may go between two pictures, of 255:
 * a fiftieth of the full range.
 */
const STEP = 5;

const LINE: ScreenState = { line: true };

/** Screen `id` painted at `t`, as the mean colour of every block. */
function blocks(id: ScreenId, t: number, state: ScreenState): Uint8Array {
  const { ctx, pixels } = paintingContext(1, LAYER_SIZE);
  drawScreen(ctx, id, t, state);
  return blockMeans(pixels, LAYER_SIZE, BLOCK);
}

describe("the live screens", () => {
  it("are the block map at 4 and the snow at 12 pictures a second", () => {
    expect(SCREEN_IDS).toEqual(["defrag", "snow"]);
    expect(SCREEN_FPS).toEqual({ defrag: 4, snow: 12 });
    expect(NO_SCREEN_STATE).toEqual({ line: false });
  });

  it.each(SCREEN_IDS)("%s draws the same at the same time", (id) => {
    // Mutation caught: a picture drawn with a random number or the clock.
    for (const t of [0, 0.5, 7.9, 61, 300, screenStillAt(id)])
      for (const state of [NO_SCREEN_STATE, LINE]) {
        const [a, b] = [recordingContext(), recordingContext()];
        drawScreen(a.ctx, id, t, state);
        drawScreen(b.ctx, id, t, state);
        expect(a.calls.length).toBeGreaterThan(0);
        expect(b.calls).toEqual(a.calls);
      }
  });

  it.each(SCREEN_IDS)("%s covers what was there before it", (id) => {
    // Mutation caught: a picture drawn for half the layer, or none at all;
    // both screens share one canvas.
    const { ctx, pixels } = paintingContext(1, LAYER_SIZE);
    ctx.fillStyle = "#ff00ff";
    ctx.fillRect(0, 0, LAYER_SIZE, LAYER_SIZE);
    drawScreen(ctx, id, 1, NO_SCREEN_STATE);
    let pink = 0;
    for (let i = 0; i < pixels.length; i += 3)
      if (pixels[i] === 255 && pixels[i + 1] === 0 && pixels[i + 2] === 255)
        pink++;
    expect(pink).toBe(0);
  });

  it("are all different", () => {
    const [a, b] = SCREEN_IDS.map((id) =>
      blocks(id, screenStillAt(id), NO_SCREEN_STATE),
    );
    expect(changed(a!, b!)).toBeGreaterThan(0.5);
  });

  it.each(SCREEN_IDS)(
    "%s never changes a quarter of its blocks more than three times a second",
    (id) => {
      // Binding, for people whom flashing light makes ill. A block of 8 by 8
      // pixels is looked at as one, so fine grain passes. A block counts as
      // changed from a tenth of the full range: what is fainter, or comes
      // three times a second at most, is left to the next check. Mutation
      // caught: large parts that go bright and dark.
      const fps = SCREEN_FPS[id];
      for (const state of [NO_SCREEN_STATE, LINE])
        expect(
          jumpsPerSecond((i) => blocks(id, i / fps, state), 3 * fps + 1, fps),
        ).toBeLessThanOrEqual(3);
    },
    30_000,
  );

  it.each(SCREEN_IDS)(
    "%s keeps the brightness of the whole picture between two pictures",
    (id) => {
      // Mutation caught: a tube that flickers as a whole, too faintly or too
      // seldom for the check above.
      const fps = SCREEN_FPS[id];
      for (const state of [NO_SCREEN_STATE, LINE])
        expect(
          brightnessStep((i) => blocks(id, i / fps, state), 3 * fps + 1),
        ).toBeLessThanOrEqual(STEP);
    },
    30_000,
  );
});

describe("the flash check on blocks", () => {
  /** A picture of `side` pixels whose pixel at x, y has the brightness `v`. */
  const picture = (side: number, v: (x: number, y: number) => number) => {
    const out = new Uint8Array(3 * side * side);
    for (let y = 0; y < side; y++)
      for (let x = 0; x < side; x++)
        out.fill(v(x, y), 3 * (y * side + x), 3 * (y * side + x) + 3);
    return out;
  };

  it("answers the mean of every block, row by row", () => {
    const means = blockMeans(
      picture(16, (x, y) => (x < 8 ? 0 : y < 8 ? 100 : (x % 2) * 200)),
      16,
      8,
    );
    expect([...means]).toEqual([
      0, 0, 0, 100, 100, 100, 0, 0, 0, 100, 100, 100,
    ]);
  });

  it("passes grain that boils and finds a tube that flickers", () => {
    // Mutation caught: the pixels compared one by one, where every snow
    // flashes, or a mean over the whole picture alone.
    const grain = (i: number) => picture(64, (x, y) => ((x + y + i) % 2) * 255);
    const flicker = (i: number) => picture(64, () => (i % 2) * 60);
    const jumps = (frame: (i: number) => Uint8Array) =>
      jumpsPerSecond((i) => blockMeans(frame(i), 64, BLOCK), 37, 12);
    expect(jumpsPerSecond(grain, 37, 12)).toBe(12);
    expect(jumps(grain)).toBe(0);
    expect(jumps(flicker)).toBe(12);
  });

  it("finds a whole tube that flickers faintly or once, in any colour", () => {
    // The check on the whole picture, on flickers that the check on blocks
    // lets pass. Mutation caught: the colours averaged into one grey.
    const step = (frame: (i: number) => Uint8Array) =>
      brightnessStep((i) => blockMeans(frame(i), 64, BLOCK), 37);
    const faint = (i: number) => picture(64, () => 100 + (i % 2) * 20);
    const once = (i: number) => picture(64, () => (i < 20 ? 0 : 200));
    const blue = (i: number) =>
      faint(i).map((v, at) => (at % 3 === 2 ? 100 + (i % 2) * 8 : v & 0));
    for (const frame of [faint, once, blue])
      expect(
        jumpsPerSecond((i) => blockMeans(frame(i), 64, BLOCK), 37, 12),
      ).toBeLessThanOrEqual(3);
    expect(step(faint)).toBe(20);
    expect(step(once)).toBe(200);
    expect(step(blue)).toBe(8);
    for (const frame of [faint, once, blue])
      expect(step(frame)).toBeGreaterThan(STEP);
    expect(step((i) => picture(64, (x, y) => ((x + y + i) % 2) * 255))).toBe(0);
  });
});
