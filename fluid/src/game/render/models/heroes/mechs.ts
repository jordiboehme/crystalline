/**
 * The machines' recipes: the giant robot head, the spider tank and the
 * garden robot, the big machines of the engineering and lab halls. What
 * they share is that each has living eyes: its lenses breathe on the
 * `breathe` bank (C13), and nothing moves. Each faces `+d` (C3).
 *
 * - The head is the helmeted head of a giant violet bio-machine, set down
 *   as a spare part in a low dark-grey maintenance cradle: two rails and
 *   two cross beams on the floor, a saddle under its neck, uprights on
 *   the rails, a clamp from each side in to the neck and three black
 *   hoses from the rails into the neck. The helmet is deep violet with
 *   lime-green trim lines: a long, narrow skull swept back and up, built
 *   of a row of overlapping squashed balls; a dark face with two narrow,
 *   slanted yellow-green eyes deep under a hard chevron brow; a forehead
 *   ridge from which one horn grows just above the brow, curving forward
 *   and up in tapering segments to the hero's top, with a lime band; a
 *   long jaw guard jutting to a point, its upper edge stepped like teeth
 *   and a lime line along its lower edge, narrowing in three slices;
 *   cheek plates on both sides sweeping back and up, edged in lime; and a
 *   hooked crest at the skull's back. No number, no emblem.
 * - The tank is pale sky blue with white joints and darker grey
 *   underparts: a tall rounded pod at its back, its panels split by three
 *   darker seams, with a hatch outline on its front and its back, two
 *   amber marker lights, white ball sensors on its flanks and a fourth,
 *   unlit eye under it; a low round head in front with a seam at its
 *   widest line, three white eye balls on its face (`TANK_LENSES`: two
 *   side by side, the larger one below), each with a glowing lens and
 *   three dark pinholes, and a periscope on its top; a short round gun in
 *   the snout under the head; two arms under its front, each with a white
 *   forearm and three grey fingers; and four stout tapering legs, each
 *   rising from its hip to a high knee and down to a white cuff and a
 *   round wheel foot on the floor, the wheels turned to roll along `d`.
 * - The garden robot is weathered olive-brown with moss: an egg of a body,
 *   wide at its shoulders and narrow at its waist, split by one level seam,
 *   with two long lobes and a small red mark on its chest; a thin dark
 *   waist and a ball of hips; long banded legs on small feet; very long
 *   thick arms of eight bands, each hanging from a shoulder ball almost to
 *   the floor, with four-fingered hands; a small bullet-shaped head on a
 *   thin neck, with a face plate that sits off its middle and carries two
 *   lenses of unequal size, of which only the larger one glows; moss draped
 *   over its upper body, its shoulders and its head; a small bird on its
 *   right shoulder (`+a`) and a few flowers on its left.
 *
 * The numbers each kind is built to are named in a table above its
 * recipe: `HEAD`, `TANK` with `TANK_LENSES`, `TANK_ARMS` and `TANK_LEGS`,
 * and `ROBOT`.
 * Round parts use few facets, as in every batch.
 */

import type { HeroKind } from "../../../world/types";
import { DECAL_LIFT, frameAt, type Frame, type Kit } from "../../kit";
import type { Surface } from "../../geometry";
import type { Rgb } from "../../looks";
import {
  discOutline,
  shade,
  sideways,
  tiltedBar,
  yawed,
  type KitAt,
  type Surfaces,
} from "../common";
import { heroHalf, type HeroRecipe } from "./common";

/** The recipe's own frame: the origin, facing north. */
const ORIGIN: Frame = frameAt([0, 0, 0], 0);

/** A point in a 2D plane: `(a, h)`, or `(d, h)` for a side profile. */
type P2 = readonly [number, number];

/**
 * A flat bar from `p` to `q` in a 2D plane, `width` wide: `tiltedBar`
 * given its two ends rather than its centre, length and angle.
 */
function barBetween(p: P2, q: P2, width: number): [number, number][] {
  const dx = q[0] - p[0];
  const dy = q[1] - p[1];
  return tiltedBar(
    (p[0] + q[0]) / 2,
    (p[1] + q[1]) / 2,
    Math.atan2(dy, dx),
    Math.hypot(dx, dy),
    width,
  );
}

/** The point `t` of the way from `p` to `q`. */
const lerp2 = (p: P2, q: P2, t: number): [number, number] => [
  p[0] + (q[0] - p[0]) * t,
  p[1] + (q[1] - p[1]) * t,
];

/**
 * A side profile of `[d, h]` points made ready for `extrude` in
 * `sideways(ORIGIN)`: there a point `(a', d')` is `(d', -a')` in the
 * recipe's frame, so `d` goes in as `-d`, and the extrusion's depth range
 * is the recipe's `a`.
 */
const across = (pts: readonly P2[]): [number, number][] =>
  pts.map(([d, h]) => [-d, h]);

/** The head's armour: a strong violet. */
const HEAD_VIOLET: Rgb = [0.42, 0.21, 0.66];

/** The head's cheek fins, chin and horn bands: a fresh green. */
const HEAD_GREEN: Rgb = [0.36, 0.78, 0.22];

/** The vents in the cheek fins: red. */
const HEAD_VENT: Rgb = [0.72, 0.08, 0.08];

/** The head's lower face: a cool grey. */
const HEAD_JAW: Rgb = [0.5, 0.52, 0.62];

/** The front of the head's neck: orange. */
const HEAD_THROAT: Rgb = [0.95, 0.5, 0.08];

/** The head's eyes: a warm yellow that breathes. */
const HEAD_EYE: Rgb = [1.0, 0.85, 0.3];

/** The dark face the eyes sit in, deep under the brow. */
const HEAD_FACE: Rgb = [0.08, 0.05, 0.1];

/** The cradle: a dark grey. */
const CRADLE_GREY: Rgb = [0.25, 0.26, 0.28];

/** The neck opening: near black. */
const NECK_DARK: Rgb = [0.1, 0.1, 0.11];

/** The hoses: black rubber. */
const HOSE_BLACK: Rgb = [0.05, 0.05, 0.06];

/**
 * A squashed ball round the vertical axis at `(a, d)`: radius `r`, its
 * middle at `h`, its lower half `down` and its upper half `up` high, with
 * `sides` facets and rings every 30 degrees. The skull is built of a row
 * of these.
 */
function ovoid(
  k: Kit,
  [a, d, h, r, down, up]: readonly [
    number,
    number,
    number,
    number,
    number,
    number,
  ],
  sides: number,
  s: Surface,
): void {
  const ring = (deg: number): [number, number] => {
    const t = (deg * Math.PI) / 180;
    const x = Math.abs(deg) === 90 ? 0 : r * Math.cos(t);
    return [x, h + (deg < 0 ? down : up) * Math.sin(t)];
  };
  k.lathe(a, d, [-90, -60, -30, 0, 30, 60, 90].map(ring), sides, s);
}

/**
 * A tapered bar through `pts` (`[d, h]`) in the side plane, `widths`
 * wide at each point (0 at a sharp tip). At an inner point its edge
 * follows the mean of the two segments' normals, so the pieces meet
 * edge to edge. One outline per segment, so a caller can give each its
 * own thickness.
 */
function taperedSegments(
  pts: readonly P2[],
  widths: readonly number[],
): [number, number][][] {
  const normal = (p: P2, q: P2): [number, number] => {
    const len = Math.hypot(q[0] - p[0], q[1] - p[1]);
    return [-(q[1] - p[1]) / len, (q[0] - p[0]) / len];
  };
  const at = pts.map((p, i) => {
    const prev = pts[i - 1];
    const next = pts[i + 1];
    const n0 = prev ? normal(prev, p) : null;
    const n1 = next ? normal(p, next) : null;
    const n = n0 && n1 ? [n0[0] + n1[0], n0[1] + n1[1]] : (n0 ?? n1 ?? [0, 1]);
    const len = Math.hypot(n[0] ?? 0, n[1] ?? 1);
    const w = (widths[i] ?? 0) / 2;
    const nx = ((n[0] ?? 0) / len) * w;
    const ny = ((n[1] ?? 1) / len) * w;
    return {
      lo: [p[0] - nx, p[1] - ny] as [number, number],
      hi: [p[0] + nx, p[1] + ny] as [number, number],
      tip: w === 0,
    };
  });
  const out: [number, number][][] = [];
  for (let i = 0; i + 1 < at.length; i++) {
    const p = at[i];
    const q = at[i + 1];
    if (!p || !q) continue;
    out.push(q.tip ? [p.lo, q.lo, p.hi] : [p.lo, q.lo, q.hi, p.hi]);
  }
  return out;
}

/**
 * The giant robot head's measures, in metres (its footprint and top are
 * the catalogue's, read through `heroHalf`). The skull is long, narrow
 * and swept back; every side profile is `[d, h]`:
 * - `rail`: the cradle's two floor rails, `a` from `in` to `out` on each
 *   side, the half length `d` and height `h`; `beams`: the two cross
 *   beams' centres along `d`, their half depth and height, reaching a
 *   centimetre into each rail; `saddle`: the plate under the neck between
 *   the rails, a little darker;
 * - `posts`: the cradle's uprights on the rails, their `d`, half side and
 *   heights; `clamp`: on each side a post at the neck's `d` and a bar
 *   from it in to the neck, `a` from `in` to `out`, half depth and
 *   heights;
 * - `neck`: the neck's centre along `d`;
 * - `hoses`: `[side, d, h]` for each hose: it runs level from inside the
 *   neck (`hoseIn`) out to the rail at `a = side * hoseOut` at height
 *   `h`, then down into the rail; `hoseR` its radius;
 * - `skull`: the dark ball (`ovoid`) seen between crest and cheek plates;
 * - `lid`, `crest`, `mask`, `face`: the helmet's bodies as half rings
 *   `[d, ...[a, h]]` (`mirrored`): the lid over the eyes, the crest raised
 *   a step over its back, the mask below the eyes with its blunt snout,
 *   and the dark body in the gap between lid and mask;
 * - `eye`: on the dark body's slanted front, `at` `[a, d]` and its turn
 *   outward; the outline `[along, h]` runs from the inner end out and up;
 * - `cheek`, `fin`: each side's plate sweeping back and up and the green
 *   fin over its front, rings `[d, ...[a, h]]` (`plate`); `vent`: the red
 *   opening on the fin's front, `[a, h]`;
 * - `teeth`, `mouth`, `jaw`, `chin`: the lower face as half rings
 *   `[h, ...[a, d]]` from the top down: the jaw runs down to a long point
 *   and the green chin stands proud of its front;
 * - `throat`: the neck's profile `[r, h]` on the neck's centre, its orange
 *   facets (`strips`) and its `dark` ones, `[first, count]` of twelve;
 * - `horn`: from `root` `[d, h]` straight to `tipD` at the hero's top;
 *   `rings`: `[along, radius, colour from here on]`, the green bands
 *   standing `band` proud.
 */
const HEAD = {
  rail: { in: 0.5, out: 0.62, d: 0.9, h: 0.12 },
  beams: { at: [-0.75, 0.75], half: 0.05, h: 0.1 },
  saddle: { a: 0.5, d0: -0.55, d1: 0.35, h0: 0.04, h1: 0.12 },
  posts: { at: [-0.6, 0.35], half: 0.05, h: [0.12, 0.42] },
  clamp: {
    in: 0.22,
    out: 0.6,
    half: 0.06,
    h: [0.34, 0.44],
    post: [0.12, 0.48],
  },
  neck: { d: -0.12 },
  hoses: [
    [1, -0.35, 0.24],
    [-1, 0.08, 0.26],
    [-1, -0.38, 0.21],
  ],
  hoseIn: 0.15,
  hoseOut: 0.56,
  hoseR: 0.04,
  skull: [0, -0.42, 1.34, 0.27, 0.27, 0.27],
  lid: [
    [0.66, [0, 1.24], [0.03, 1.24], [0.05, 1.27], [0.035, 1.3], [0, 1.31]],
    [0.52, [0, 1.26], [0.15, 1.27], [0.19, 1.31], [0.13, 1.41], [0, 1.45]],
    [0.3, [0, 1.3], [0.31, 1.33], [0.33, 1.38], [0.21, 1.53], [0, 1.58]],
    [0.05, [0, 1.3], [0.38, 1.33], [0.395, 1.41], [0.26, 1.59], [0, 1.64]],
    [-0.2, [0, 1.32], [0.37, 1.36], [0.38, 1.43], [0.26, 1.6], [0, 1.65]],
  ],
  crest: [
    [-0.1, [0, 1.38], [0.39, 1.38], [0.415, 1.45], [0.285, 1.625], [0, 1.68]],
    [-0.4, [0, 1.42], [0.35, 1.43], [0.38, 1.49], [0.26, 1.66], [0, 1.715]],
    [-0.7, [0, 1.52], [0.22, 1.53], [0.26, 1.57], [0.17, 1.69], [0, 1.735]],
    [-0.92, [0, 1.66], [0.06, 1.66], [0.08, 1.68], [0.05, 1.725], [0, 1.74]],
  ],
  mask: [
    [0.63, [0, 1.12], [0.04, 1.12], [0.07, 1.15], [0.05, 1.2], [0, 1.21]],
    [0.5, [0, 1.07], [0.17, 1.06], [0.24, 1.13], [0.17, 1.21], [0, 1.21]],
    [0.26, [0, 1.03], [0.32, 1.01], [0.4, 1.12], [0.35, 1.23], [0, 1.23]],
    [-0.05, [0, 1.02], [0.37, 0.99], [0.44, 1.13], [0.39, 1.3], [0, 1.3]],
    [-0.3, [0, 1.1], [0.34, 1.08], [0.38, 1.15], [0.34, 1.28], [0, 1.28]],
  ],
  face: [
    [0.58, [0, 1.15], [0.06, 1.15], [0.06, 1.34], [0, 1.34]],
    [0.28, [0, 1.15], [0.31, 1.15], [0.31, 1.4], [0, 1.4]],
    [-0.15, [0, 1.15], [0.36, 1.15], [0.36, 1.4], [0, 1.4]],
  ],
  eye: {
    at: [0.185, 0.43],
    turn: Math.atan2(0.3, 0.25),
    pts: [
      [-0.13, 1.225],
      [-0.03, 1.275],
      [0.12, 1.3],
      [0.05, 1.235],
    ],
  },
  cheek: [
    [0.12, [0.36, 0.96], [0.42, 0.93], [0.5, 1.06], [0.42, 1.21], [0.36, 1.21]],
    [-0.3, [0.38, 0.86], [0.45, 0.84], [0.56, 1.04], [0.5, 1.25], [0.4, 1.25]],
    [
      -0.65,
      [0.38, 0.96],
      [0.47, 0.94],
      [0.57, 1.12],
      [0.5, 1.33],
      [0.41, 1.33],
    ],
    [
      -0.97,
      [0.38, 1.36],
      [0.41, 1.36],
      [0.43, 1.39],
      [0.41, 1.43],
      [0.38, 1.43],
    ],
  ],
  fin: [
    [0.26, [0.34, 0.9], [0.5, 0.92], [0.57, 1.02], [0.52, 1.1], [0.34, 1.07]],
    [
      -0.02,
      [0.34, 0.86],
      [0.5, 0.86],
      [0.61, 1.02],
      [0.55, 1.14],
      [0.34, 1.12],
    ],
    [
      -0.26,
      [0.36, 0.83],
      [0.46, 0.82],
      [0.58, 0.98],
      [0.54, 1.06],
      [0.36, 1.04],
    ],
  ],
  vent: [
    [0.38, 0.945],
    [0.49, 0.955],
    [0.535, 1.02],
    [0.5, 1.065],
    [0.38, 1.045],
  ],
  teeth: [
    [1.1, [0, 0.55], [0.1, 0.53], [0.24, 0.36], [0.22, 0]],
    [0.945, [0, 0.535], [0.085, 0.515], [0.2, 0.34], [0.18, 0]],
  ],
  mouth: [
    [1, [0, 0.5], [0.07, 0.48], [0.17, 0.32], [0.15, 0.02]],
    [0.85, [0, 0.5], [0.05, 0.48], [0.14, 0.32], [0.12, 0.05]],
  ],
  jaw: [
    [0.915, [0, 0.59], [0.085, 0.565], [0.21, 0.36], [0.19, 0]],
    [0.77, [0, 0.61], [0.065, 0.585], [0.15, 0.41], [0.12, 0.16]],
    [0.64, [0, 0.625], [0.05, 0.605], [0.07, 0.51], [0.05, 0.42]],
    [0.36, [0, 0.66], [0.022, 0.65], [0.022, 0.61], [0.01, 0.59]],
  ],
  chin: [
    [0.7, [0, 0.645], [0.012, 0.64], [0.012, 0.6], [0, 0.6]],
    [0.6, [0, 0.668], [0.034, 0.65], [0.034, 0.6], [0, 0.6]],
    [0.3, [0, 0.7], [0.028, 0.685], [0.028, 0.6], [0, 0.6]],
  ],
  throat: {
    profile: [
      [0.4, 0.12],
      [0.36, 0.3],
      [0.29, 0.62],
      [0.31, 1.04],
      [0, 1.06],
    ],
    strips: [
      [11, 1],
      [0, 1],
      [8, 2],
      [2, 2],
    ],
    dark: [
      [10, 1],
      [1, 1],
      [4, 4],
    ],
  },
  horn: {
    root: [0.42, 1.38],
    tipD: 0.985,
    rings: [
      [0, 0.115, "violet"],
      [0.13, 0.066, "violet"],
      [0.2, 0.06, "green"],
      [0.27, 0.056, "violet"],
      [0.305, 0.054, "green"],
      [0.34, 0.052, "violet"],
      [1, 0.016, "violet"],
    ],
    band: 0.006,
  },
} as const;

/** One ring of a mirrored loft: its place on the loft's axis and its `+a` half. */
type HalfRing = readonly [number, ...(readonly (readonly [number, number])[])];

/**
 * A mirrored body from half rings `[at, ...[a, h]]` along `d`, or, with
 * `up`, `[h, ...[a, d]]` along `h`. A half ring runs from the centre line
 * out and back; a point off the centre line gets its twin on `-a`.
 */
function mirrored(
  k: Kit,
  rings: readonly HalfRing[],
  s: Surface,
  up = false,
): void {
  k.loft(
    rings.map(([at, ...half]) => {
      const twin = [...half].reverse().filter(([a]) => a > 0);
      return [...half, ...twin.map(([a, x]) => [-a, x] as const)].map(
        ([a, x]) => (up ? ([a, x, at] as const) : ([a, at, x] as const)),
      );
    }),
    s,
  );
}

/** One side's plate from rings `[d, ...[a, h]]` that close round it. */
function plate(
  k: Kit,
  sg: 1 | -1,
  rings: readonly HalfRing[],
  s: Surface,
): void {
  k.loft(
    rings.map(([d, ...pts]) => pts.map(([a, h]) => [sg * a, d, h] as const)),
    s,
  );
}

/**
 * The giant robot head on its cradle: the neck with its orange front, the
 * violet helmet with two slanted eyes in the gap under its lid, the long
 * horn, the cheek plates with their green fins, and the grey lower face
 * that runs down to a pointed green chin.
 */
const mechHead: HeroRecipe = ({ k, kitAt, s, variant, kind }) => {
  const { top } = heroHalf(kind, variant);
  const violet = s.tinted(HEAD_VIOLET);
  const green = s.tinted(HEAD_GREEN);
  const grey = s.tinted(CRADLE_GREY);
  const L = DECAL_LIFT;
  const R = HEAD.rail;
  for (const sg of [-1, 1])
    k.box(sg * R.in, sg * R.out, -R.d, R.d, 0, R.h, grey);
  const Bm = HEAD.beams;
  for (const d of Bm.at)
    k.box(-R.in - 0.01, R.in + 0.01, d - Bm.half, d + Bm.half, 0, Bm.h, grey);
  const S = HEAD.saddle;
  k.box(-S.a, S.a, S.d0, S.d1, S.h0, S.h1, s.tinted(shade(CRADLE_GREY, 0.8)));
  const Po = HEAD.posts;
  const Cl = HEAD.clamp;
  const N = HEAD.neck;
  const mid = (R.in + R.out) / 2;
  for (const sg of [-1, 1]) {
    for (const d of Po.at)
      k.bevelBox(
        sg * mid - Po.half,
        sg * mid + Po.half,
        d - Po.half,
        d + Po.half,
        Po.h[0],
        Po.h[1],
        0.015,
        grey,
      );
    k.box(
      sg * mid - Po.half,
      sg * mid + Po.half,
      N.d - Cl.half,
      N.d + Cl.half,
      Cl.post[0],
      Cl.post[1],
      grey,
    );
    k.box(
      sg * Cl.in,
      sg * Cl.out,
      N.d - Cl.half + 0.01,
      N.d + Cl.half - 0.01,
      Cl.h[0],
      Cl.h[1],
      grey,
    );
  }
  const hose = s.tinted(HOSE_BLACK);
  for (const [sg, d, h] of HEAD.hoses) {
    const out = sg * HEAD.hoseOut;
    k.cylinderAlong(sg * HEAD.hoseIn, out, d, h, HEAD.hoseR, 6, hose);
    k.cylinder(out, d, R.h - 0.01, h, HEAD.hoseR, 6, hose);
  }
  const Th = HEAD.throat;
  for (const only of Th.strips)
    k.lathe(0, N.d, Th.profile, 12, s.tinted(HEAD_THROAT), only);
  for (const only of Th.dark)
    k.lathe(0, N.d, Th.profile, 12, s.tinted(NECK_DARK), only);
  ovoid(k, HEAD.skull, 10, s.tinted(CRADLE_GREY));

  // The helmet: the mask below the eyes, the dark gap they sit in, the lid
  // over them and the raised crest behind.
  mirrored(k, HEAD.mask, violet);
  mirrored(k, HEAD.face, s.tinted(HEAD_FACE));
  mirrored(k, HEAD.lid, violet);
  mirrored(k, HEAD.crest, s.tinted(shade(HEAD_VIOLET, 0.92)));
  const E = HEAD.eye;
  for (const [g, sg] of [
    [0, -1],
    [1, 1],
  ] as const)
    kitAt(yawed(ORIGIN, sg * E.at[0], E.at[1], -sg * E.turn)).extrude(
      E.pts.map(([x, h]) => [sg * x, h] as const),
      0,
      L,
      s.blink(HEAD_EYE, g),
    );

  // The cheek plates sweeping back, a green fin with a red vent on each.
  for (const sg of [-1, 1] as const) {
    plate(k, sg, HEAD.cheek, violet);
    plate(k, sg, HEAD.fin, green);
    const front = HEAD.fin[0][0];
    k.extrude(
      HEAD.vent.map(([a, h]) => [sg * a, h] as const),
      front - 0.05,
      front + L,
      s.tinted(HEAD_VENT),
    );
  }

  // The grey lower face: the upper teeth, the dark mouth, the long pointed
  // jaw and the green chin.
  const jaw = s.tinted(HEAD_JAW);
  mirrored(k, HEAD.teeth, jaw, true);
  mirrored(k, HEAD.mouth, s.tinted(HEAD_FACE), true);
  mirrored(k, HEAD.jaw, jaw, true);
  mirrored(k, HEAD.chin, green, true);

  // The horn: six-sided, from its flared root in the lid to the hero's top.
  const Hn = HEAD.horn;
  const [rd, rh] = Hn.root;
  const tall = top - rh;
  const deep = Hn.tipD - rd;
  const long = Math.hypot(deep, tall);
  const [nd, nh] = [-tall / long, deep / long];
  const hornRing = (t: number, r: number) =>
    Array.from({ length: 6 }, (_, i) => {
      const w = (i * Math.PI) / 3;
      const out = r * Math.cos(w) * (1 - t);
      const y = r * Math.cos(w);
      return [
        r * 0.8 * Math.sin(w),
        rd + deep * t + nd * y,
        t === 1 ? top : rh + tall * t + nh * (t > 0.9 ? out : y),
      ] as const;
    });
  Hn.rings.forEach(([t, r, colour], i) => {
    const next = Hn.rings[i + 1];
    if (!next) return;
    const grow = colour === "green" ? Hn.band : 0;
    k.loft(
      [hornRing(t, r + grow), hornRing(next[0], next[1] + grow)],
      colour === "green" ? green : violet,
    );
  });
};

/** The tank's body: a pale sky blue. */
const TANK_BLUE: Rgb = [0.55, 0.75, 0.95];

/** The seams between the tank's body panels: a deeper blue. */
const TANK_SEAM: Rgb = [0.34, 0.5, 0.68];

/** The tank's joints, eyes, sensors and arms: white. */
const TANK_WHITE: Rgb = [0.92, 0.93, 0.95];

/** The tank's underparts, wheels, fingers and gun: a darker grey. */
const TANK_GREY: Rgb = [0.3, 0.32, 0.35];

/** The eyes' pinholes and the gun's muzzle: near black. */
export const TANK_BEZEL: Rgb = [0.08, 0.08, 0.1];

/** The small marker lights near the pod's top: amber, not lit. */
const TANK_AMBER: Rgb = [0.95, 0.6, 0.2];

/** The lenses' glow: a pale cyan that breathes. */
const TANK_LENS: Rgb = [0.5, 0.9, 1.0];

/**
 * The tank's three glowing eyes on its head's front: `a`, `d` and `h`
 * the white eye ball's centre, `r` its radius. Two smaller ones side by
 * side higher up and a larger one below them in the middle (the lowest
 * eye is the largest, which the shape test holds). Each ball carries a
 * glowing lens on its front, and the recipe builds the lenses from this
 * table, each glowing in its own blink group in this order.
 */
export const TANK_LENSES: readonly {
  a: number;
  d: number;
  h: number;
  r: number;
}[] = [
  { a: -0.24, d: 0.98, h: 1.58, r: 0.1 },
  { a: 0.24, d: 0.98, h: 1.58, r: 0.1 },
  { a: 0, d: 1.1, h: 1.33, r: 0.15 },
];

/**
 * The spider tank's body measures, in metres (the footprint is ±1.2 by
 * ±1.75; its top is the catalogue's, read through `heroHalf`):
 * - `pod`: the tall rear pod at `d`, a profile of `[r, h]` closed at the
 *   hero's top (`heroHalf`'s `top`), turned in `sides` facets with a
 *   corner pointing straight ahead and straight back, and its `bands`
 *   (`[first, last, colour]` index ranges that share their end rings,
 *   `colour` a shade of the body blue or `"seam"`), so three narrow
 *   darker bands read as the seams between its panels;
 * - `hatches`: the two hatch outlines on the pod, each `[side, i0, i1]`
 *   (`side` 1 on its front above the head, -1 on its back) between the
 *   seams at profile points `i0` and `i1`: two upright seam strips at
 *   `±hatchA`, `hatchHalf` wide, following the pod's facets from `sink`
 *   inside the face to `proud` outside it;
 * - `markers`: the two amber marker lights on the pod's front, at `±a`
 *   and height `h`, half side `half`;
 * - `sensors`: the white ball sensors on the pod's flanks, `[a, d, h,
 *   r]` (`a` mirrored), and `belly` the fourth eye under the pod, white
 *   and unlit;
 * - `head`: the low round head at `d`, a profile of `[r, h]` in `sides`
 *   facets and its `bands`, the seam at its widest line;
 * - `under`: the grey underparts joining the pod and the head;
 * - `lens`: each glowing lens's share of its eye's radius, how far in
 *   front of the ball it stands (`proud`) and from how deep it starts
 *   (`sink`, a share of the radius); `pins`: the three dark pinholes on
 *   each lens, their share of the radius and of the distance out from the
 *   centre, and their thickness;
 * - `scope`: the periscope stalk on the head's top, `a`, `d`, radius and
 *   heights, and its cap;
 * - `gun`: the short round gun in the snout under the head, its `h`, `d`
 *   range, radius, collar and muzzle slot.
 */
const TANK = {
  pod: {
    d: -0.65,
    sides: 16,
    profile: [
      [0, 0.98],
      [0.45, 1.02],
      [0.62, 1.22],
      [0.69, 1.48],
      [0.7, 1.52],
      [0.71, 1.8],
      [0.7, 1.96],
      [0.69, 2.0],
      [0.6, 2.24],
      [0.56, 2.29],
      [0.34, 2.45],
    ],
    bands: [
      [0, 3, 0.9],
      [3, 4, "seam"],
      [4, 6, 1],
      [6, 7, "seam"],
      [7, 8, 1],
      [8, 9, "seam"],
      [9, 11, 1.03],
    ],
  },
  hatches: [
    [1, 7, 8],
    [-1, 4, 6],
  ],
  hatchA: 0.2,
  hatchHalf: 0.012,
  sink: 0.012,
  proud: 0.006,
  markers: { a: 0.3, h: 2.12, half: 0.025, sink: 0.03, proud: 0.012 },
  sensors: { a: 0.7, d: -0.65, h: 1.75, r: 0.11 },
  belly: { a: 0, d: -0.95, h: 0.99, r: 0.08 },
  head: {
    d: 0.6,
    sides: 16,
    profile: [
      [0, 0.98],
      [0.42, 1.0],
      [0.53, 1.14],
      [0.56, 1.3],
      [0.56, 1.35],
      [0.52, 1.52],
      [0.42, 1.66],
      [0.24, 1.77],
      [0, 1.8],
    ],
    bands: [
      [0, 3, 0.94],
      [3, 4, "seam"],
      [4, 8, 1],
    ],
  },
  under: { a: 0.34, d0: -0.55, d1: 0.5, h0: 0.88, h1: 1.04, bevel: 0.05 },
  lens: { share: 0.6, proud: 0.006, sink: 0.6 },
  pins: { share: 0.16, out: 0.5, thick: 0.004 },
  scope: {
    a: 0.12,
    d: 0.55,
    r: 0.035,
    h0: 1.7,
    h1: 2.02,
    cap: 0.055,
    top: 2.08,
  },
  gun: {
    h: 1.04,
    d0: 0.85,
    d1: 1.3,
    r: 0.075,
    collar: { d0: 1.16, d1: 1.2, r: 0.09 },
    slot: { half: 0.045, h: 0.01, thick: 0.008 },
  },
} as const;

/**
 * The tank's arms, in the recipe's side plane (`[d, h]`), one at each of
 * `at` along `a`: the upper arm from the `shoulder` under the head to
 * the `elbow`, `upper` wide, and the forearm on to the `wrist`, `fore`
 * wide, both `half` thick across `a`; the grey elbow pin's radius and
 * half length; and three fingers from the wrist, the middle one to `tip`
 * and the outer two to `side`, `spread` either side of the arm's middle,
 * `finger` wide and `fingerHalf` thick.
 */
const TANK_ARMS = {
  at: [-0.27, 0.27],
  shoulder: [0.85, 0.98],
  elbow: [1.15, 0.78],
  wrist: [1.45, 0.82],
  upper: 0.11,
  fore: 0.09,
  half: 0.055,
  pin: { r: 0.06, half: 0.07 },
  tip: [1.63, 0.7],
  side: [1.59, 0.68],
  spread: 0.04,
  finger: 0.032,
  fingerHalf: 0.014,
} as const;

/**
 * The tank's legs, in each leg's own frame (`yawed(ORIGIN, 0, d, turn)`,
 * so its `a` runs out along the leg and its `h` up):
 * - `hips`: `[d, turn]` for the four legs: the frame's origin on the
 *   centre line at `d` and its turn from `+a`, the front pair splayed
 *   forward and the back pair back, each wheel inside the footprint;
 * - `hip`, `knee`, `foot`: the joints' `[a, h]` along the leg; the leg
 *   tapers from `widths[0]` at the hip through `widths[1]` at the knee to
 *   `widths[2]` at the foot, `half` thick; `cuff`: the white cuff over the
 *   wheel, from `cuff.t0` to `cuff.t1` of the way down the lower leg,
 *   `cuff.width` wide and `cuff.half` thick;
 * - `joint`: the white joint pins' radius and half length across the
 *   leg; `wheel`: the wheel's radius (its lowest corner on the floor, the
 *   outline starting at its top so a corner points straight down), half
 *   width and facets; `hub`: the white hub's radius and how far it
 *   stands off each face.
 */
const TANK_LEGS = {
  hips: [
    [0.4, (45 * Math.PI) / 180],
    [0.4, Math.PI - (45 * Math.PI) / 180],
    [-0.6, -(39 * Math.PI) / 180],
    [-0.6, Math.PI + (39 * Math.PI) / 180],
  ],
  hip: [0.3, 1.3],
  knee: [0.95, 1.75],
  foot: [1.35, 0.24],
  widths: [0.28, 0.24, 0.15],
  half: 0.11,
  cuff: { t0: 0.72, t1: 0.84, width: 0.21, half: 0.125 },
  joint: { r: 0.13, half: 0.14 },
  wheel: { r: 0.24, half: 0.09, sides: 12 },
  hub: { r: 0.1, off: 0.015 },
} as const;

/**
 * How far from the axis a lathe of `sides` facets with a corner straight
 * ahead (as `k.lathe` turns one) has its face at `x` to the side of that
 * corner, for a profile radius `r`: the flat facet's depth, not the
 * circle's, so a part laid on it sits flush with the facets.
 */
function facetDepth(r: number, x: number, sides: number): number {
  const step = (2 * Math.PI) / sides;
  const ax = Math.abs(x);
  for (let j = 0; j < sides / 4; j++) {
    const [x0, y0] = [r * Math.sin(j * step), r * Math.cos(j * step)];
    const [x1, y1] = [
      r * Math.sin((j + 1) * step),
      r * Math.cos((j + 1) * step),
    ];
    if (ax <= x1) return y0 + ((y1 - y0) * (ax - x0)) / (x1 - x0);
  }
  return 0;
}

/**
 * A frame at `a` along frame `f`, facing as the recipe's own frame does:
 * a leg's foot, where the wheel is built square to the tank.
 */
function footFrame(f: Frame, a: number): Frame {
  return {
    origin: [
      f.origin[0] + f.along[0] * a,
      f.origin[1],
      f.origin[2] + f.along[2] * a,
    ],
    along: [...ORIGIN.along],
    inward: [...ORIGIN.inward],
  };
}

/**
 * One of the tank's legs in frame `f`: the blue leg tapering from the
 * white hip pin over the white knee pin down to the wheel, a white cuff
 * just above the wheel, and the grey wheel with a white hub on each
 * face, turned to roll along `d` and resting on the floor.
 */
function tankLeg(kitAt: KitAt, s: Surfaces, f: Frame): void {
  const L = TANK_LEGS;
  const k = kitAt(f);
  const blue = s.tinted(TANK_BLUE);
  const white = s.tinted(TANK_WHITE);
  for (const seg of taperedSegments([L.hip, L.knee, L.foot], L.widths))
    k.extrude(seg, -L.half, L.half, blue);
  const C = L.cuff;
  k.extrude(
    barBetween(
      lerp2(L.knee, L.foot, C.t0),
      lerp2(L.knee, L.foot, C.t1),
      C.width,
    ),
    -C.half,
    C.half,
    white,
  );
  // A pin across the leg: in the leg's sideways frame `cylinderAlong`
  // runs along the leg's `d`, with the leg's `a` as its depth.
  const pins = kitAt(sideways(f));
  for (const [a, h] of [L.hip, L.knee])
    pins.cylinderAlong(-L.joint.half, L.joint.half, a, h, L.joint.r, 8, white);
  const [fa, fh] = L.foot;
  const wheel = kitAt(sideways(footFrame(f, fa)));
  const W = L.wheel;
  wheel.extrude(
    discOutline(0, fh, W.r, W.sides, "top"),
    -W.half,
    W.half,
    s.tinted(TANK_GREY),
  );
  for (const sg of [-1, 1])
    wheel.extrude(
      discOutline(0, fh, L.hub.r, 8, "top"),
      sg * W.half,
      sg * (W.half + L.hub.off),
      white,
    );
}

/**
 * One of the tank's arms at `a`: the blue upper arm from under the head
 * to the grey elbow pin, the white forearm on to the wrist, and three
 * grey fingers reaching forward and down from it.
 */
function tankArm(k: Kit, kitAt: KitAt, s: Surfaces, a: number): void {
  const A = TANK_ARMS;
  const side = kitAt(sideways(ORIGIN));
  const grey = s.tinted(TANK_GREY);
  side.extrude(
    across(barBetween(A.shoulder, A.elbow, A.upper)),
    a - A.half,
    a + A.half,
    s.tinted(TANK_BLUE),
  );
  side.extrude(
    across(barBetween(A.elbow, A.wrist, A.fore)),
    a - A.half * 0.85,
    a + A.half * 0.85,
    s.tinted(TANK_WHITE),
  );
  const [ed, eh] = A.elbow;
  k.cylinderAlong(a - A.pin.half, a + A.pin.half, ed, eh, A.pin.r, 8, grey);
  for (const [off, tip] of [
    [-A.spread, A.side],
    [0, A.tip],
    [A.spread, A.side],
  ] as const)
    side.extrude(
      across(barBetween(A.wrist, tip, A.finger)),
      a + off - A.fingerHalf,
      a + off + A.fingerHalf,
      grey,
    );
}

/**
 * The spider tank: the tall rear pod in bands split by darker seams,
 * with a hatch outline on its front and its back, two amber marker
 * lights, two white ball sensors on its flanks and a fourth, unlit eye
 * under it; the grey underparts; the round head with its seam; the three
 * white eye balls, each with a glowing lens and three dark pinholes; the
 * periscope on the head; the short gun in the snout; the two arms; and
 * the four legs.
 */
const spiderTank: HeroRecipe = ({ k, kitAt, s, variant, kind }) => {
  const { top } = heroHalf(kind, variant);
  const white = s.tinted(TANK_WHITE);
  const grey = s.tinted(TANK_GREY);
  const dark = s.tinted(TANK_BEZEL);
  const seam = s.tinted(TANK_SEAM);
  const P = TANK.pod;
  const pod: readonly P2[] = [...P.profile, [0, top]];
  const band = (x: number | "seam") =>
    x === "seam" ? seam : s.tinted(shade(TANK_BLUE, x));
  for (const [i0, i1, x] of P.bands)
    k.lathe(0, P.d, pod.slice(i0, i1 + 1), P.sides, band(x));
  const side = kitAt(sideways(ORIGIN));
  for (const [dir, i0, i1] of TANK.hatches) {
    const at = (inset: number) =>
      pod
        .slice(i0, i1 + 1)
        .map(
          ([r, h]) =>
            [
              P.d + dir * (facetDepth(r, TANK.hatchA, P.sides) + inset),
              h,
            ] as const,
        );
    const outline = [...at(TANK.proud), ...at(-TANK.sink).reverse()];
    for (const sg of [-1, 1])
      side.extrude(
        across(outline),
        sg * TANK.hatchA - TANK.hatchHalf,
        sg * TANK.hatchA + TANK.hatchHalf,
        seam,
      );
  }
  const M = TANK.markers;
  const [mr0, mh0] = pod[7] ?? [0, 0];
  const [mr1, mh1] = pod[8] ?? [0, 0];
  const mr = mr0 + ((mr1 - mr0) * (M.h - mh0)) / (mh1 - mh0);
  const md = P.d + facetDepth(mr, M.a, P.sides);
  for (const sg of [-1, 1])
    k.box(
      sg * M.a - M.half,
      sg * M.a + M.half,
      md - M.sink,
      md + M.proud,
      M.h - M.half,
      M.h + M.half,
      s.tinted(TANK_AMBER),
    );
  const Sn = TANK.sensors;
  for (const sg of [-1, 1])
    ovoid(k, [sg * Sn.a, Sn.d, Sn.h, Sn.r, Sn.r, Sn.r], 10, white);
  const B = TANK.belly;
  ovoid(k, [B.a, B.d, B.h, B.r, B.r, B.r], 10, white);
  const U = TANK.under;
  k.bevelBox(-U.a, U.a, U.d0, U.d1, U.h0, U.h1, U.bevel, grey);
  const H = TANK.head;
  for (const [i0, i1, x] of H.bands)
    k.lathe(0, H.d, H.profile.slice(i0, i1 + 1), H.sides, band(x));
  const Ln = TANK.lens;
  const Pn = TANK.pins;
  TANK_LENSES.forEach(({ a, d, h, r }, g) => {
    ovoid(k, [a, d, h, r, r, r], 10, white);
    const front = d + r + Ln.proud;
    k.extrude(
      discOutline(a, h, Ln.share * r, 12),
      d + Ln.sink * r,
      front,
      s.blink(TANK_LENS, g),
    );
    // Three pinholes in a triangle, one up and two down.
    for (let i = 0; i < 3; i++) {
      const t = Math.PI / 2 + (i * 2 * Math.PI) / 3;
      const out = Pn.out * Ln.share * r;
      k.extrude(
        discOutline(
          a + out * Math.cos(t),
          h + out * Math.sin(t),
          Pn.share * r,
          6,
        ),
        front,
        front + Pn.thick,
        dark,
      );
    }
  });
  const Sc = TANK.scope;
  k.cylinder(Sc.a, Sc.d, Sc.h0, Sc.h1, Sc.r, 8, white);
  k.cylinder(Sc.a, Sc.d, Sc.h1, Sc.top, Sc.cap, 8, grey);
  // The gun lies along `d`: in the sideways frame `cylinderAlong` runs
  // along `-d`, with the recipe's `a` as its depth.
  const G = TANK.gun;
  side.cylinderAlong(-G.d1, -G.d0, 0, G.h, G.r, 10, grey);
  side.cylinderAlong(-G.collar.d1, -G.collar.d0, 0, G.h, G.collar.r, 10, white);
  k.box(
    -G.slot.half,
    G.slot.half,
    G.d1 - G.slot.thick,
    G.d1 + G.slot.thick,
    G.h - G.slot.h,
    G.h + G.slot.h,
    dark,
  );
  for (const a of TANK_ARMS.at) tankArm(k, kitAt, s, a);
  for (const [d, turn] of TANK_LEGS.hips)
    tankLeg(kitAt, s, yawed(ORIGIN, 0, d, turn));
};

/** The robot's shell: a weathered olive-brown. */
const ROBOT_OLIVE: Rgb = [0.47, 0.41, 0.24];

/** What shows between its shells: neck, waist and joints. */
const ROBOT_DARK: Rgb = [0.13, 0.12, 0.1];

/** The moss on its top and shoulders. */
const ROBOT_MOSS: Rgb = [0.28, 0.48, 0.16];

/** The lens sockets: near black. */
const ROBOT_SOCKET: Rgb = [0.05, 0.045, 0.04];

/** The small lens: dark glass, which never glows. */
export const ROBOT_GLASS: Rgb = [0.2, 0.2, 0.22];

/** The large lens: a faint amber that breathes. */
const ROBOT_EYE: Rgb = [1.0, 0.65, 0.2];

/** The small mark on its chest: a dark red. */
const ROBOT_MARK: Rgb = [0.5, 0.06, 0.08];

/** The bird: a small blue songbird. */
const BIRD_BLUE: Rgb = [0.25, 0.45, 0.8];

/** The bird's beak: yellow-orange. */
const BIRD_BEAK: Rgb = [0.95, 0.65, 0.15];

/** The flowers' stems: a fresh green. */
const STEM_GREEN: Rgb = [0.3, 0.6, 0.2];

/** The flowers' heads: yellow, pink and yellow. */
const FLOWER_TINTS: readonly Rgb[] = [
  [0.98, 0.85, 0.2],
  [0.95, 0.5, 0.7],
  [0.98, 0.85, 0.2],
];

/**
 * The garden robot's measures, in metres (the footprint is ±0.9 by
 * ±0.75; its top is the catalogue's, read through `heroHalf`). Limbs are
 * given on the `+a` side and mirrored:
 * - `sides` and `limbSides`: the facets round the body and round a limb;
 * - `lower` and `upper`: the body's two shells `[r, h]`, an egg widest at
 *   the `seam` they meet at, wide at the shoulders and narrow at the waist;
 *   `seam` is the dark groove between them;
 * - `flaps`: the two long lobes hanging on its chest, `a`, `d` and profile;
 *   `mark`: the small shield over them;
 * - `waist` and `hip`: the thin dark waist and the ball of the hips;
 * - `leg` and `arm`: the bands of a limb from its top down, `[a, r]` each,
 *   between `h1` and `h0`, all of one height; `d` how far the limb stands
 *   forward. A band's rim turns in by `lip` over `roll`, and a dark collar
 *   closes the joint to the next. The collar covers both rims, so two
 *   neighbours may differ only a little in `a` and `r`;
 * - `foot`: the instep and the lower toes, `[a0, a1, d0, d1, h0, h1]`;
 * - `shoulder`: the ball the arm hangs from;
 * - `palm`: the hand's block round the arm's last `a`, half width, half
 *   depth and heights; `fingers`: `[a, tip]` round it, ten centimetres off
 *   the floor at the lowest, from `root` down; `thumb` on the inner side,
 *   from and to `[a, h]`;
 * - `neck` and `head`: the thin dark neck and the bullet-shaped head, up to
 *   the hero's top;
 * - `plate`: the face plate, two discs of unequal size `[a, h, r]` and the
 *   band between them, its small end reaching past the head's side; `big`
 *   and `small`: the lenses' sockets and glass; `holes`: the pinholes;
 * - `moss`: a cover over the top of the body down to `from`, and the drapes
 *   that hang from it, `[first, count, h0]` in facets of the body and the
 *   height each hangs down to, all `off` outside the shell;
 *   `cap` the moss on each shoulder, `head` the drape down the back of the
 *   head, `arm` the thick cap over each arm's top: its `hem`, the rings
 *   over that and one facet that hangs down to `tongue`;
 * - `bird`: where on the right shoulder it perches; `flowers`: `[a, d,
 *   top]` for each stem on the left shoulder, `blooms` `[a, d, h]` the small
 *   ones that sit in the moss.
 */
const ROBOT = {
  sides: 16,
  limbSides: 7,
  lower: [
    [0, 1.97],
    [0.15, 1.97],
    [0.25, 2.04],
    [0.36, 2.18],
    [0.445, 2.35],
    [0.49, 2.5],
    [0.495, 2.55],
  ],
  seam: [
    [0.495, 2.55],
    [0.47, 2.56],
    [0.492, 2.57],
  ],
  upper: [
    [0.492, 2.57],
    [0.478, 2.67],
    [0.43, 2.77],
    [0.34, 2.86],
    [0.2, 2.915],
    [0, 2.94],
  ],
  flaps: {
    a: 0.26,
    d: 0.39,
    ball: [
      [0, 2.24],
      [0.045, 2.275],
      [0.068, 2.38],
      [0.068, 2.54],
      [0.045, 2.63],
      [0, 2.665],
    ],
  },
  mark: { a: -0.02, h: 2.69, d: [0.4, 0.482] },
  waist: { r: 0.13, h: [1.86, 2.0] },
  hip: [
    [0, 1.5],
    [0.12, 1.51],
    [0.2, 1.57],
    [0.23, 1.68],
    [0.23, 1.8],
    [0.2, 1.88],
    [0, 1.9],
  ],
  lip: 0.035,
  roll: 0.028,
  leg: {
    h0: 0.16,
    h1: 1.66,
    d: 0,
    bands: [
      [0.243, 0.195],
      [0.25, 0.207],
      [0.248, 0.21],
      [0.236, 0.203],
      [0.226, 0.188],
      [0.214, 0.172],
    ],
  },
  arm: {
    h0: 0.56,
    h1: 2.8,
    d: 0.03,
    bands: [
      [0.68, 0.165],
      [0.692, 0.172],
      [0.703, 0.177],
      [0.712, 0.18],
      [0.718, 0.18],
      [0.718, 0.175],
      [0.715, 0.165],
      [0.71, 0.15],
    ],
  },
  foot: {
    instep: [0.07, 0.33, -0.17, 0.2, 0, 0.2],
    toes: [0.055, 0.345, 0.12, 0.36, 0.004, 0.11],
  },
  shoulder: {
    a: 0.53,
    h: 2.72,
    ball: [
      [0, -0.11],
      [0.075, -0.08],
      [0.11, 0],
      [0.075, 0.08],
      [0, 0.11],
    ],
  },
  palm: { half: 0.13, d: 0.065, h: [0.36, 0.62] },
  fingers: {
    r: 0.03,
    root: 0.42,
    at: [
      [-0.1, 0.13],
      [-0.034, 0.1],
      [0.034, 0.105],
      [0.1, 0.15],
    ],
  },
  thumb: { from: [-0.11, 0.54], to: [-0.18, 0.3], width: 0.06, half: 0.03 },
  neck: [
    [0.075, 2.92],
    [0.055, 2.96],
    [0.035, 3.02],
    [0.03, 3.1],
  ],
  head: [
    [0, 3.08],
    [0.138, 3.08],
    [0.145, 3.1],
    [0.145, 3.24],
    [0.133, 3.32],
    [0.103, 3.385],
    [0.055, 3.428],
  ],
  plate: {
    discs: [
      [0.025, 3.245, 0.092],
      [-0.125, 3.225, 0.056],
    ],
    d: [0.06, 0.18],
  },
  big: { at: [0.025, 3.25], socket: 0.052, glass: 0.032 },
  small: { at: [-0.125, 3.225], socket: 0.034, glass: 0.018 },
  lensD: [0.17, 0.19, 0.2],
  holes: [
    [-0.052, 3.275],
    [-0.056, 3.205],
  ],
  moss: {
    from: 2.77,
    drapes: [
      [1, 3, 2.57],
      [6, 4, 2.57],
      [12, 3, 2.67],
    ],
    off: 0.018,
    cap: [
      [0.1, 0],
      [0.118, 0.01],
      [0.085, 0.09],
      [0, 0.128],
    ],
    head: { facets: [4, 3], from: 3.32, off: 0.01 },
    arm: {
      hem: 2.68,
      tongue: 2.575,
      facets: { left: 6, right: 0 },
      top: [
        [0.183, 2.775],
        [0.13, 2.835],
        [0, 2.86],
      ],
    },
  },
  bird: { a: 0.53, d: 0.02 },
  flowers: [
    [-0.5, 0.03, 2.97],
    [-0.56, 0.05, 3.03],
    [-0.54, -0.03, 2.95],
  ],
  blooms: [
    [-0.66, 0.16, 2.81],
    [-0.76, 0.09, 2.81],
    [0.63, 0.15, 2.82],
    [0.74, 0.12, 2.81],
    [-0.21, 0.27, 2.89],
    [0.27, 0.25, 2.88],
  ],
} as const;

/**
 * One banded limb on the `sg` side: its bands from the top down, each a
 * barrel whose rims turn in, its own shade of olive, and at every joint a
 * dark collar that closes the two open rims. The first band's top and the
 * last one's end are closed.
 */
function bandedLimb(
  k: Kit,
  s: Surfaces,
  sg: 1 | -1,
  limb: typeof ROBOT.arm | typeof ROBOT.leg,
): void {
  const { lip, roll } = ROBOT;
  const n = limb.bands.length;
  const tall = (limb.h1 - limb.h0) / n;
  limb.bands.forEach(([a, r], i) => {
    const h1 = limb.h1 - i * tall;
    const h0 = h1 - tall;
    k.lathe(
      sg * a,
      limb.d,
      [
        ...(i === n - 1 ? [[0, h0] as const] : []),
        [r - lip, h0],
        [r, h0 + roll],
        [r, h1 - roll],
        [r - lip, h1],
        ...(i === 0 ? [[0, h1] as const] : []),
      ],
      ROBOT.limbSides,
      s.tinted(shade(ROBOT_OLIVE, i % 2 === 0 ? 1 : 0.9)),
    );
    const next = limb.bands[i + 1];
    if (next === undefined) return;
    k.cylinder(
      (sg * (a + next[0])) / 2,
      limb.d,
      h0 - roll * 0.95,
      h0 + roll * 0.95,
      Math.max(r, next[1]) - lip + Math.abs(a - next[0]) / 2 + 0.01,
      ROBOT.limbSides,
      s.tinted(ROBOT_DARK),
      false,
    );
  });
}

/** One hand on the `sg` side: the palm, four fingers and the thumb, hanging. */
function robotHand(k: Kit, s: Surfaces, sg: 1 | -1): void {
  const A = ROBOT.arm;
  const at = A.bands[A.bands.length - 1]?.[0] ?? 0;
  const P = ROBOT.palm;
  const F = ROBOT.fingers;
  const T = ROBOT.thumb;
  const shell = s.tinted(ROBOT_OLIVE);
  const finger = s.tinted(shade(ROBOT_OLIVE, 0.85));
  k.bevelBox(
    sg * (at - P.half),
    sg * (at + P.half),
    A.d - P.d,
    A.d + P.d,
    P.h[0],
    P.h[1],
    0.035,
    shell,
  );
  for (const [a, tip] of F.at)
    k.lathe(
      sg * (at + a),
      A.d + 0.01,
      [
        [0, tip],
        [F.r * 0.7, tip + 0.012],
        [F.r, (tip + F.root) / 2],
        [F.r, F.root],
      ],
      5,
      finger,
    );
  const thumb = ([a, h]: P2): P2 => [sg * (at + a), h];
  k.extrude(
    barBetween(thumb(T.from), thumb(T.to), T.width),
    A.d - T.half,
    A.d + T.half,
    finger,
  );
}

/** The face plate's outline: a small disc and a large one in one skin. */
function plateOutline(): [number, number][] {
  const [big, small] = ROBOT.plate.discs;
  const [dx, dy] = [small[0] - big[0], small[1] - big[1]];
  const heading = Math.atan2(dy, dx);
  // Where the skin's straight edges leave the discs.
  const leave = Math.acos((big[2] - small[2]) / Math.hypot(dx, dy));
  const arc = (
    [a, h, r]: readonly [number, number, number],
    from: number,
    to: number,
    n: number,
  ) =>
    Array.from({ length: n + 1 }, (_, i): [number, number] => {
      const t = from + ((to - from) * i) / n;
      return [a + r * Math.cos(t), h + r * Math.sin(t)];
    });
  return [
    ...arc(big, heading + leave, heading + 2 * Math.PI - leave, 9),
    ...arc(small, heading - leave, heading + leave, 4),
  ];
}

/**
 * A strip of moss over a round part: `profile` from its hem up, `sides`
 * and `only` as the part's own lathe, with a hem that turns in and a thin
 * wall down each side, so nothing shows between the moss and the shell.
 */
function drape(
  kitAt: KitAt,
  profile: readonly P2[],
  sides: number,
  only: readonly [first: number, count: number],
  sf: Surface,
  at: Frame = ORIGIN,
): void {
  const [r0, h0] = profile[0] ?? [0, 0];
  const hem: P2 = [r0 - 0.03, h0 - 0.02];
  kitAt(at).lathe(0, 0, [hem, ...profile], sides, sf, only);
  const last = profile[profile.length - 1] ?? hem;
  const inner: P2 = [Math.max(0, last[0] - 0.06), last[1] - 0.001];
  for (const facet of [only[0], only[0] + only[1]])
    kitAt(yawed(at, 0, 0, Math.PI / 2 - (2 * Math.PI * facet) / sides)).extrude(
      [hem, ...profile, inner],
      -0.001,
      0.001,
      sf,
    );
}

/**
 * The garden robot: feet, banded legs, hips and waist, the egg of its body
 * with its flaps and its mark, the banded arms with their hands, the neck,
 * the head with its face plate and two lenses, and what grows and sits on
 * it.
 */
const gardenRobot: HeroRecipe = ({ k, kitAt, s, variant, kind }) => {
  const { top } = heroHalf(kind, variant);
  const R = ROBOT;
  const olive = (x: number) => s.tinted(shade(ROBOT_OLIVE, x));
  const dark = s.tinted(ROBOT_DARK);
  const moss = s.tinted(ROBOT_MOSS);
  const Sh = R.shoulder;
  const M = R.moss;
  for (const sg of [-1, 1] as const) {
    for (const [part, x, bevel] of [
      [R.foot.instep, 0.95, 0.05],
      [R.foot.toes, 0.85, 0.035],
    ] as const) {
      const [a0, a1, d0, d1, h0, h1] = part;
      k.bevelBox(sg * a0, sg * a1, d0, d1, h0, h1, bevel, olive(x));
    }
    bandedLimb(k, s, sg, R.leg);
    bandedLimb(k, s, sg, R.arm);
    robotHand(k, s, sg);
    k.lathe(sg * R.flaps.a, R.flaps.d, R.flaps.ball, 6, olive(1.06));
    const round = (pts: readonly P2[]) =>
      pts.map(([r, dh]) => [r, Sh.h + dh] as const);
    k.lathe(sg * Sh.a, 0, round(Sh.ball), 6, olive(0.92));
    k.lathe(sg * Sh.a, 0, round(M.cap), 6, moss);
  }
  k.lathe(0, 0, R.hip, 8, olive(0.95));
  k.cylinder(0, 0, R.waist.h[0], R.waist.h[1], R.waist.r, 8, dark, false);
  k.lathe(0, 0, R.lower, R.sides, olive(0.97));
  k.lathe(0, 0, R.seam, R.sides, dark);
  k.lathe(0, 0, R.upper, R.sides, olive(1.05));
  const Mk = R.mark;
  k.extrude(
    [
      [Mk.a - 0.028, Mk.h + 0.022],
      [Mk.a - 0.024, Mk.h - 0.01],
      [Mk.a, Mk.h - 0.036],
      [Mk.a + 0.024, Mk.h - 0.01],
      [Mk.a + 0.028, Mk.h + 0.022],
    ],
    Mk.d[0],
    Mk.d[1],
    s.tinted(ROBOT_MARK),
  );
  k.lathe(0, 0, R.neck, 8, dark);
  k.lathe(0, 0, [...R.head, [0, top]], 10, olive(1));

  const [p0, p1] = R.plate.d;
  k.extrude(plateOutline(), p0, p1, olive(1.2));
  const socket = s.tinted(ROBOT_SOCKET);
  const [l0, l1, l2] = R.lensD;
  for (const [lens, glass] of [
    [R.big, s.blink(ROBOT_EYE, 0)],
    [R.small, s.tinted(ROBOT_GLASS)],
  ] as const) {
    const [a, h] = lens.at;
    k.extrude(discOutline(a, h, lens.socket, 10), l0, l1, socket);
    k.extrude(discOutline(a, h, lens.glass, 8), l1 - 0.005, l2, glass);
  }
  for (const [a, h] of R.holes)
    k.box(a - 0.007, a + 0.007, l0, l1, h - 0.007, h + 0.007, socket);

  // The moss: the cover, its drapes, one down the back of the head, then
  // the thick caps on the arms.
  const upper = R.upper.map(
    ([r, h]) => [r === 0 ? 0 : r + M.off, h + M.off * 0.8] as const,
  );
  const cover = upper.filter((_, i) => (R.upper[i]?.[1] ?? 0) >= M.from - 1e-9);
  const [v0, v1] = cover[0] ?? [0, 0];
  k.lathe(0, 0, [[v0 - 0.03, v1 - 0.02], ...cover], R.sides, moss);
  for (const [first, count, h0] of M.drapes)
    drape(
      kitAt,
      upper.filter((_, i) => {
        const h = R.upper[i]?.[1] ?? 0;
        return h >= h0 - 1e-9 && h <= M.from + 1e-9;
      }),
      R.sides,
      [first, count],
      s.tinted(shade(ROBOT_MOSS, first % 2 === 0 ? 0.92 : 1.06)),
    );
  drape(
    kitAt,
    [
      ...R.head
        .filter(([, h]) => h >= M.head.from - 1e-9)
        .map(([r, h]) => [r + M.head.off, h + 0.004] as const),
      [0, top],
    ],
    10,
    M.head.facets,
    moss,
  );
  const [aa, ar] = R.arm.bands[0];
  const wrap = ar + M.off;
  for (const sg of [-1, 1] as const) {
    const at = yawed(ORIGIN, sg * aa, R.arm.d, 0);
    kitAt(at).lathe(
      0,
      0,
      [[wrap - 0.03, M.arm.hem - 0.02], [wrap, M.arm.hem], ...M.arm.top],
      R.limbSides,
      s.tinted(shade(ROBOT_MOSS, 1.08)),
    );
    drape(
      kitAt,
      [
        [wrap, M.arm.tongue],
        [wrap, M.arm.hem],
      ],
      R.limbSides,
      [sg < 0 ? M.arm.facets.left : M.arm.facets.right, 1],
      moss,
      at,
    );
  }

  // The bird on the right shoulder.
  const Bd = R.bird;
  const b0 = Sh.h + (M.cap[3]?.[1] ?? 0);
  const blue = s.tinted(BIRD_BLUE);
  k.lathe(
    Bd.a,
    Bd.d,
    [
      [0, b0 - 0.015],
      [0.035, b0 + 0.005],
      [0.05, b0 + 0.04],
      [0.03, b0 + 0.075],
      [0, b0 + 0.085],
    ],
    6,
    blue,
  );
  k.lathe(
    Bd.a,
    Bd.d + 0.035,
    [
      [0, b0 + 0.06],
      [0.028, b0 + 0.08],
      [0.022, b0 + 0.105],
      [0, b0 + 0.11],
    ],
    6,
    blue,
  );
  k.box(
    Bd.a - 0.008,
    Bd.a + 0.008,
    Bd.d + 0.055,
    Bd.d + 0.085,
    b0 + 0.08,
    b0 + 0.092,
    s.tinted(BIRD_BEAK),
  );
  k.box(
    Bd.a - 0.015,
    Bd.a + 0.015,
    Bd.d - 0.1,
    Bd.d - 0.03,
    b0 + 0.02,
    b0 + 0.035,
    blue,
  );

  // The flowers: three on stems on the left shoulder, and small blooms in
  // the moss of both.
  R.blooms.forEach(([a, d, h], i) => {
    k.lathe(
      a,
      d,
      [
        [0, h - 0.01],
        [0.034, h],
        [0.03, h + 0.022],
        [0, h + 0.032],
      ],
      5,
      s.tinted(FLOWER_TINTS[i % 3] ?? ROBOT_MOSS),
    );
  });
  const stem = s.tinted(STEM_GREEN);
  R.flowers.forEach(([a, d, tip], i) => {
    k.box(a - 0.006, a + 0.006, d - 0.006, d + 0.006, Sh.h + 0.05, tip, stem);
    k.lathe(
      a,
      d,
      [
        [0, tip - 0.012],
        [0.032, tip + 0.008],
        [0, tip + 0.022],
      ],
      6,
      s.tinted(FLOWER_TINTS[i] ?? ROBOT_MOSS),
    );
  });
};

/** The machine kinds' recipes. */
export const MECH_RECIPES = {
  "mech-head": mechHead,
  "spider-tank": spiderTank,
  "garden-robot": gardenRobot,
} satisfies Record<
  Extract<HeroKind, "mech-head" | "spider-tank" | "garden-robot">,
  HeroRecipe
>;
