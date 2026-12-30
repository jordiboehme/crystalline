/**
 * The snow on the snow screen's tube: grain of two by two pixels that boils
 * twelve times a second, a faint dark band that wanders down over it, and
 * for a while after a change one line that stands in it.
 *
 * Every block of four by four grains holds the same number of dark ones, in
 * a pattern that a hash of the block and the picture picks. So every grain
 * may change and the light of no part of the tube does: snow whose blocks
 * flicker one by one would be a flash (`index.test.ts`).
 */

import { LAYER_SIZE } from "../layers";
import { MARKS } from "../models/marks";
import { SCREEN_FPS, type ScreenState } from "./index";

/** The two greys of the snow, both cold: the tube's light is blue-white. */
const PALE = "#d8e8ff";
const DARK = "#365ca8";
/** The rim round the letters, darker than any grain. */
const INK = "#041470";

/** Pixels a side of a grain. */
const GRAIN = 2;
/** Grains a side of a block, 8 pixels: the block the flash check looks at. */
const SIDE = 4;
/** Dark grains in every block of 16. */
const DARK_GRAINS = 6;
/** Blocks a side of the picture. */
const BLOCKS = LAYER_SIZE / (GRAIN * SIDE);

/** Every pattern of a block with `DARK_GRAINS` dark grains, a bit a grain. */
const PATTERNS: readonly number[] = Array.from(
  { length: 1 << (SIDE * SIDE) },
  (_, bits) => bits,
).filter((bits) => {
  let n = 0;
  for (let b = bits; b > 0; b >>= 1) n += b & 1;
  return n === DARK_GRAINS;
});

/** The dark runs of a row of four grains, by its bits: first grain, length. */
const RUNS: readonly (readonly (readonly [number, number])[])[] = Array.from(
  { length: 1 << SIDE },
  (_, bits) => {
    const runs: [number, number][] = [];
    for (let i = 0; i < SIDE; i++) {
      if (((bits >> i) & 1) === 0) continue;
      const last = runs.at(-1);
      if (last !== undefined && last[0] + last[1] === i) last[1]++;
      else runs.push([i, 1]);
    }
    return runs;
  },
);

/** The pattern of block `block` in picture `n`. */
function patternOf(block: number, n: number): number {
  let h = Math.imul(block + 1, 0x9e3779b1) ^ Math.imul(n + 1, 0x85ebca6b);
  h = Math.imul(h ^ (h >>> 15), 0x2c1b3c6d);
  h = Math.imul(h ^ (h >>> 12), 0x297a2d39);
  return PATTERNS[((h ^ (h >>> 15)) >>> 0) % PATTERNS.length] ?? 0;
}

/** The dark grains of the rows of blocks from `from` up to `to`. */
function grains(
  ctx: CanvasRenderingContext2D,
  n: number,
  from: number,
  to: number,
): void {
  ctx.fillStyle = DARK;
  for (let by = from; by < to; by++)
    for (let bx = 0; bx < BLOCKS; bx++) {
      const bits = patternOf(by * BLOCKS + bx, n);
      for (let row = 0; row < SIDE; row++)
        for (const [first, length] of RUNS[(bits >> (row * SIDE)) & 15] ?? [])
          ctx.fillRect(
            GRAIN * (bx * SIDE + first),
            GRAIN * (by * SIDE + row),
            GRAIN * length,
            GRAIN,
          );
    }
}

/** The band: pixels a second it wanders down, and its half height. */
const BAND_SPEED = 24;
const BAND_HALF = 40;
/** The band is laid in steps, each a little narrower and this dark. */
const BAND_STEPS = 5;
const BAND_ALPHA = 0.035;

/** The dark band at `t` seconds; it is gone for a moment before it comes again. */
function band(ctx: CanvasRenderingContext2D, t: number): void {
  const way = LAYER_SIZE + 3 * BAND_HALF;
  const middle = ((t * BAND_SPEED) % way) - BAND_HALF;
  ctx.fillStyle = DARK;
  ctx.globalAlpha = BAND_ALPHA;
  for (let i = 1; i <= BAND_STEPS; i++) {
    const half = (BAND_HALF * i) / BAND_STEPS;
    ctx.fillRect(0, middle - half, LAYER_SIZE, 2 * half);
  }
  ctx.globalAlpha = 1;
}

/** The line's letters, in pixels of the layer's height. */
const LETTER = 50;
/**
 * The layer is square and the tube wider than tall, so the letters are set
 * narrow; a little more than that, so that they can be taller.
 */
const NARROW = 0.6;
/** The most the line may take of the width, in pixels. */
const LINE_WIDTH = 238;
/** How far out each letter is laid again, left and right: a heavier stroke. */
const HEAVY = 0.8;
/** The dark rim round the letters: how far out it is laid, and how dark. */
const RIM = 5;
const RIM_ALPHA = 0.42;
/** The rows of blocks the letters stand in, for the grain laid over them. */
const LINE_ROWS = [BLOCKS / 2 - 3, BLOCKS / 2 + 3] as const;

/**
 * The line in one row across the middle: a soft dark rim, the pale letters,
 * and the same grain over them again at half its strength.
 */
function line(ctx: CanvasRenderingContext2D, n: number): void {
  ctx.save();
  ctx.translate(LAYER_SIZE / 2, LAYER_SIZE / 2 + 0.36 * LETTER);
  ctx.scale(NARROW, 1);
  ctx.font = `bold ${String(LETTER)}px Arial, Helvetica, sans-serif`;
  ctx.textAlign = "center";
  ctx.textBaseline = "alphabetic";
  const write = (x: number, y: number) =>
    ctx.fillText(MARKS.snowLine, x / NARROW, y, LINE_WIDTH / NARROW);
  ctx.fillStyle = INK;
  ctx.globalAlpha = RIM_ALPHA;
  for (let i = 0; i < 8; i++) {
    const a = (i * Math.PI) / 4;
    write(RIM * Math.cos(a), RIM * Math.sin(a));
  }
  ctx.globalAlpha = 1;
  ctx.fillStyle = "#ffffff";
  for (const x of [-HEAVY, 0, HEAVY]) write(x, 0);
  ctx.restore();
  ctx.globalAlpha = 0.5;
  grains(ctx, n, ...LINE_ROWS);
  ctx.globalAlpha = 1;
}

/** Draws the snow at `t` seconds, with the line in it while `state.line`. */
export function snow(
  ctx: CanvasRenderingContext2D,
  t: number,
  state: ScreenState,
): void {
  // A hair is added, as where the renderer counts the pictures.
  const fps = SCREEN_FPS.snow;
  const n = Math.floor(t * fps + 1e-6);
  ctx.fillStyle = PALE;
  ctx.fillRect(0, 0, LAYER_SIZE, LAYER_SIZE);
  grains(ctx, n, 0, BLOCKS);
  if (state.line) line(ctx, n);
  band(ctx, n / fps);
}
