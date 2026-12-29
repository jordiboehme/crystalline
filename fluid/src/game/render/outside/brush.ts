/**
 * The few shapes the views behind the escape hatch are drawn with: flat
 * fills on a 2D canvas of `SIDE` by `SIDE` pixels, no gradient, no stroke and
 * no picture from anywhere. What the player sees is the circle in the
 * middle, since the hatch's bore is round.
 */

import { createRng, seedFor } from "../../core/seed";

export type Ctx = CanvasRenderingContext2D;

/** The canvas's side, in pixels. */
export const SIDE = 128;
/** The middle of the canvas, and so of the round view. */
export const MID = SIDE / 2;

/** Covers the whole canvas. */
export function fill(ctx: Ctx, colour: string): void {
  rect(ctx, colour, 0, 0, SIDE, SIDE);
}

export function rect(
  ctx: Ctx,
  colour: string,
  x: number,
  y: number,
  w: number,
  h: number,
): void {
  ctx.fillStyle = colour;
  ctx.fillRect(x, y, w, h);
}

/** An ellipse, turned by `turn` radians; a disc when `ry` is left out. */
export function oval(
  ctx: Ctx,
  colour: string,
  x: number,
  y: number,
  rx: number,
  ry = rx,
  turn = 0,
): void {
  ctx.fillStyle = colour;
  ctx.beginPath();
  ctx.ellipse(x, y, rx, ry, turn, 0, 2 * Math.PI);
  ctx.fill();
}

/** A closed shape through points given as x, y, x, y and so on. */
export function poly(
  ctx: Ctx,
  colour: string,
  ...points: readonly number[]
): void {
  ctx.fillStyle = colour;
  ctx.beginPath();
  for (let i = 0; i + 1 < points.length; i += 2)
    ctx.lineTo(points[i]!, points[i + 1]!);
  ctx.closePath();
  ctx.fill();
}

/** A straight line `w` wide. */
export function line(
  ctx: Ctx,
  colour: string,
  x0: number,
  y0: number,
  x1: number,
  y1: number,
  w = 1,
): void {
  const n = w / 2 / Math.max(1e-6, Math.hypot(x1 - x0, y1 - y0));
  const [a, b] = [(y0 - y1) * n, (x1 - x0) * n];
  poly(
    ctx,
    colour,
    x0 + a,
    y0 + b,
    x1 + a,
    y1 + b,
    x1 - a,
    y1 - b,
    x0 - a,
    y0 - b,
  );
}

/** Part of an ellipse's rim, `w` wide inwards, from angle `from` to `to`. */
export function arc(
  ctx: Ctx,
  colour: string,
  x: number,
  y: number,
  rx: number,
  ry: number,
  w: number,
  from = 0,
  to = 2 * Math.PI,
  turn = 0,
): void {
  ctx.fillStyle = colour;
  ctx.beginPath();
  ctx.ellipse(x, y, rx, ry, turn, from, to);
  ctx.ellipse(
    x,
    y,
    Math.max(0, rx - w),
    Math.max(0, ry - (w * ry) / rx),
    turn,
    to,
    from,
    true,
  );
  ctx.fill();
}

/** The colours one under the other in equal bands from `y0` to `y1`. */
export function bands(
  ctx: Ctx,
  colours: readonly string[],
  y0: number,
  y1: number,
): void {
  const h = (y1 - y0) / colours.length;
  colours.forEach((c, i) =>
    rect(ctx, c, 0, Math.floor(y0 + i * h), SIDE, Math.ceil(h) + 1),
  );
}

/** Black with `n` stars, always the same ones for the same name. */
export function starfield(ctx: Ctx, name: string, n = 70): void {
  fill(ctx, "#020308");
  const rng = createRng(seedFor("outside", name));
  for (let i = 0; i < n; i++) {
    const size = rng.next() < 0.15 ? 2 : 1;
    const colour = ["#fff", "#aab4cc", "#667088"][Math.floor(rng.next() * 3)]!;
    rect(
      ctx,
      colour,
      Math.floor(rng.next() * SIDE),
      Math.floor(rng.next() * SIDE),
      size,
      size,
    );
  }
}

/** How far `t` is through a round of `period` seconds, 0 to 1. */
export const round = (t: number, period: number) => (t % period) / period;
