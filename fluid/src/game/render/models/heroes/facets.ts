/**
 * Bent sheets for the hero recipes: the shells no box, lathe or extrusion
 * draws, made of the kit's flat facets. Points are a recipe's own
 * `[a, d, h]`: right as seen from the front, out to the front, and up.
 */

import type { Surface } from "../../geometry";
import type { Kit } from "../../kit";

/** A point of a recipe: `[a, d, h]`, in metres. */
export type P3 = readonly [a: number, d: number, h: number];

/** A four-cornered face, its corners counter-clockwise as seen from outside. */
export function quadFace(
  k: Kit,
  p: P3,
  q: P3,
  r: P3,
  t: P3,
  s: Surface,
): void {
  k.facet(p, q, r, s);
  k.facet(p, r, t, s);
}

/**
 * A bent sheet of `nu` by `nv` faces through `at(u, v)`, `u` and `v` from 0
 * to 1. Seen from its outside, `u` runs to the right and `v` up.
 */
export function sheet(
  k: Kit,
  at: (u: number, v: number) => P3,
  nu: number,
  nv: number,
  s: Surface,
): void {
  for (let i = 0; i < nu; i++)
    for (let j = 0; j < nv; j++)
      quadFace(
        k,
        at(i / nu, j / nv),
        at((i + 1) / nu, j / nv),
        at((i + 1) / nu, (j + 1) / nv),
        at(i / nu, (j + 1) / nv),
        s,
      );
}
