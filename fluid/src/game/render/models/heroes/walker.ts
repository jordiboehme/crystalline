/**
 * The slab walker's recipe (2.6d C17): a robot of four tall slabs of
 * brushed steel side by side, stopped in mid-stride. Colours and helpers
 * stay in this file, which imports only `common.ts` of the hero batches.
 *
 * - The four slabs run along `a`, each `WALKER.slab` wide and
 *   `WALKER.depth` deep, `WALKER.gap` apart, so the front reads as one block
 *   cut in four and spans the footprint's 0.9 m.
 * - They stand like an A seen from the side: the inner pair leans back by
 *   `WALKER.lean` with its feet forward (`+d`), the outer pair leans forward
 *   by as much with its feet back, all four on the floor by an edge of
 *   their feet, and the two pairs cross at `WALKER.cross`. The kit has no
 *   pitch, so every piece is an outline in the side view, pushed along `a`
 *   (`profileAlong`).
 * - Each slab is a dark core with steel bricks round it, `GROOVE` apart, so
 *   its lines are real grooves and no face lies in another's plane: one or
 *   three run down its length, one crosses it at half its height, and the
 *   outer slabs carry finer cross cuts near both ends.
 * - The inner pair wears two near-black panels right across, one under its
 *   top and one over its feet. They do not glow. Under the upper one, on the
 *   slab at `-a` (left, seen from the front), stand an amber strip of plain
 *   strokes and a double row of amber dots; they spell nothing.
 * - One small indicator in the upper panel's corner is the only light: a
 *   soft white-blue `s.signal`. The bank is `steady`.
 */

import type { HeroKind } from "../../../world/types";
import type { Surface } from "../../geometry";
import { DECAL_LIFT, frameAt, type Frame } from "../../kit";
import { LAYER } from "../../layers";
import type { Rgb } from "../../looks";
import { profileAlong, type KitAt } from "../common";
import { heroHalf, type HeroRecipe } from "./common";

/** The walker is built in this frame, at the origin. */
const ORIGIN: Frame = frameAt([0, 0, 0], 0);

/**
 * The walker's sizes, in metres and radians (C17): each slab's width
 * along `a`, the gap between two slabs, the slabs' depth along `d`, how far
 * each leans from upright and the height at which the two pairs cross on
 * the centre line (`d` 0).
 */
export const WALKER = {
  slab: 0.22,
  gap: 0.005,
  depth: 0.25,
  lean: (15 * Math.PI) / 180,
  cross: 1.35,
} as const;

/** The inner slabs' brushed steel, and the outer slabs', a little darker. */
const STEEL: Rgb = [0.5, 0.515, 0.54];
const STEEL_OUTER: Rgb = [0.42, 0.435, 0.46];

/** The core that shows in the grooves: near black. */
const CORE_DARK: Rgb = [0.13, 0.13, 0.14];

/** The two panels: black glass, unlit. */
export const PANEL_DARK: Rgb = [0.035, 0.037, 0.042];

/** The marks under the upper panel: a dull amber, unlit. */
export const MARK_AMBER: Rgb = [0.85, 0.48, 0.12];

/** The indicator light: a soft white-blue. */
const INDICATOR: Rgb = [0.7, 0.85, 1.0];

/** How wide a groove between two bricks is, and how deep it goes. */
const GROOVE = 0.009;
const GROOVE_DEEP = 0.01;

/**
 * Where a slab is cut across, as shares of its length from the top: the
 * bricks lie between two neighbouring cuts. The inner slabs' `PANELS` are
 * the rows that are black panels.
 */
const INNER_CUTS = [0, 0.13, 0.26, 0.5, 0.74, 0.86, 1] as const;
const PANELS: ReadonlySet<number> = new Set([1, 4]);
const OUTER_CUTS = [
  0, 0.07, 0.14, 0.2, 0.225, 0.25, 0.275, 0.5, 0.725, 0.75, 0.775, 0.8, 1,
] as const;

/** The marks' strip under the upper panel, as shares of the slab's length. */
const MARKS_AT = { from: 0.285, to: 0.47 } as const;

/**
 * The strokes of the amber strip in its own cells, `[x0, x1, y0, y1]`, `x`
 * across the slab in fifths and `y` down it in sixteenths.
 */
const STROKES: readonly (readonly [number, number, number, number])[] = [
  [0, 5, 0, 1],
  [2, 3, 1, 3],
  [0, 1, 4, 5],
  [0, 5, 5, 6],
  [0, 1, 6, 7],
  [0, 5, 8, 9],
  [4, 5, 9, 11],
  [0, 3, 10, 11],
  [0, 2, 12, 13],
  [3, 5, 12, 13],
  [0, 5, 14, 15],
];

/** The double row of dots beside the strokes: `[column, sixteenths down]`. */
const DOTS: readonly (readonly [number, number])[] = [
  [0, 0.5],
  [1, 2],
  [0, 4.5],
  [1, 4.5],
  [0, 6],
  [1, 9],
  [0, 10.5],
  [1, 13],
  [0, 13],
  [1, 14.5],
];

/** The indicator's side. */
const LIGHT = 0.014;

/** A slab's centre along `a`: `i` 0 to 3 from `-a` to `+a`. */
const slabCentre = (i: number) => (i - 1.5) * (WALKER.slab + WALKER.gap);

/** A point of a slab in its own terms: `down` from its top, `out` across it. */
type SlabPoint = (down: number, out: number) => [d: number, h: number];

/**
 * A slab's length: long enough that, leaning on an edge of its foot, its
 * upper edge is at `top`.
 */
const slabLength = (top: number) =>
  (top - WALKER.depth * Math.sin(WALKER.lean)) / Math.cos(WALKER.lean);

/**
 * The side view of a slab that leans back with its foot forward (`sg` 1) or
 * the other way (-1), its axis through `(0, WALKER.cross)`. `out` runs
 * towards the side that faces `+d`.
 */
function leaning(sg: 1 | -1, top: number): SlabPoint {
  const W = WALKER;
  const [s, c] = [Math.sin(W.lean), Math.cos(W.lean)];
  // The foot's lower edge lies half a depth across the axis and on the floor.
  const footH = (W.depth / 2) * s;
  const footD = sg * (W.cross - footH) * (s / c);
  const long = slabLength(top);
  return (down, out) => {
    const up = long - down;
    return [footD - sg * s * up + c * out, footH + c * up + sg * s * out];
  };
}

/** A box on a slab: `down` and `out` ranges in its side view, `a0` to `a1` across. */
function brick(
  kitAt: KitAt,
  at: SlabPoint,
  [t0, t1]: readonly [number, number],
  [n0, n1]: readonly [number, number],
  [a0, a1]: readonly [number, number],
  sf: Surface,
): void {
  profileAlong(
    kitAt,
    ORIGIN,
    [at(t0, n0), at(t1, n0), at(t1, n1), at(t0, n1)],
    a0,
    a1,
    sf,
  );
}

/**
 * One slab centred at `a`: the core, `GROOVE_DEEP` inside on the sides and
 * the top, and the bricks between its cuts, `columns` side by side. A row
 * that is a panel is one brick over the full width.
 */
function slab(
  kitAt: KitAt,
  at: SlabPoint,
  long: number,
  a: number,
  columns: number,
  cuts: readonly number[],
  core: Surface,
  steel: Surface,
  panel: Surface | null,
): void {
  const W = WALKER;
  const hd = W.depth / 2;
  const [a0, a1] = [a - W.slab / 2, a + W.slab / 2];
  const g = GROOVE / 2;
  const e = GROOVE_DEEP;
  brick(kitAt, at, [e, long - e], [e - hd, hd - e], [a0 + e, a1 - e], core);
  cuts.slice(1).forEach((to, row) => {
    const t0 = (cuts[row] ?? 0) * long + (row === 0 ? 0 : g);
    const t1 = to * long - (row === cuts.length - 2 ? 0 : g);
    const black = panel !== null && PANELS.has(row);
    const n = black ? 1 : columns;
    for (let c = 0; c < n; c++)
      brick(
        kitAt,
        at,
        [t0, t1],
        [-hd, hd],
        [
          a0 + (W.slab * c) / n + (c === 0 ? 0 : g),
          a0 + (W.slab * (c + 1)) / n - (c === n - 1 ? 0 : g),
        ],
        black ? panel : steel,
      );
  });
}

const slabWalker: HeroRecipe = ({ kitAt, s, variant, kind }) => {
  const W = WALKER;
  const { top } = heroHalf(kind, variant);
  const long = slabLength(top);
  const core = s.tinted(CORE_DARK);
  const steel = s.tinted(STEEL, LAYER.metal);
  const outer = s.tinted(STEEL_OUTER, LAYER.metal);
  const panel = s.tinted(PANEL_DARK);
  const back = leaning(1, top);
  const fore = leaning(-1, top);
  for (const i of [1, 2])
    slab(kitAt, back, long, slabCentre(i), 2, INNER_CUTS, core, steel, panel);
  // A dark web closes the gap between the inner two, so no light shows
  // through it.
  const deep = W.depth / 2 - 2 * GROOVE_DEEP;
  brick(
    kitAt,
    back,
    [2 * GROOVE_DEEP, long - 2 * GROOVE_DEEP],
    [-deep, deep],
    [-W.gap / 2 - GROOVE_DEEP / 2, W.gap / 2 + GROOVE_DEEP / 2],
    core,
  );
  for (const i of [0, 3])
    slab(kitAt, fore, long, slabCentre(i), 3, OUTER_CUTS, core, outer, null);

  // The amber marks and the light on the front of the inner slab at `-a`.
  const face = W.depth / 2;
  const proud = [face - 0.004, face + DECAL_LIFT] as const;
  const left = slabCentre(1) - W.slab / 2;
  const amber = s.tinted(MARK_AMBER);
  const [m0, m1] = [MARKS_AT.from * long, MARKS_AT.to * long];
  const cell = (m1 - m0) / 16;
  const wide = 0.075 / 5;
  for (const [x0, x1, y0, y1] of STROKES)
    brick(
      kitAt,
      back,
      [m0 + y0 * cell, m0 + y1 * cell],
      proud,
      [left + 0.018 + x0 * wide, left + 0.018 + x1 * wide],
      amber,
    );
  for (const [x, y] of DOTS) {
    const a = left + 0.142 + x * 0.036;
    const t = m0 + (y + 0.5) * cell;
    brick(
      kitAt,
      back,
      [t - 0.008, t + 0.008],
      proud,
      [a - 0.008, a + 0.008],
      amber,
    );
  }
  const t = 0.13 * long + 0.03;
  brick(
    kitAt,
    back,
    [t, t + LIGHT],
    proud,
    [left + 0.025, left + 0.025 + LIGHT * 1.6],
    s.signal(INDICATOR),
  );
};

/** The slab walker's recipe. */
export const WALKER_RECIPES = {
  "slab-walker": slabWalker,
} satisfies Record<Extract<HeroKind, "slab-walker">, HeroRecipe>;
