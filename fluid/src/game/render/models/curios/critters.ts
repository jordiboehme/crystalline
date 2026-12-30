/**
 * The critters' recipes (2.6d): the hover drone and the soot puffs.
 * Colours and helpers stay in this file, which imports only `common.ts`
 * of the curio batches. Nothing moves and neither carries any text.
 *
 * - The hover drone is built from its lift up (`CURIO_LIFT`), its middle
 *   `DRONE_MID` over its surface, facing `+d`. Its off-white shell
 *   (`SHELL_WHITE`) is eight smooth wedge plates, four in front and four
 *   behind (`eighth`), which make two four-pointed stars standing one
 *   behind the other with a cleft between them. The points up and down end
 *   in orange (`TIP_ORANGE`). A level gap runs all round between the upper
 *   and the lower plates, a dark band set back in it, and a short dark
 *   notch lies beside each crease. A dark round core
 *   (`CORE_DARK`, a lathe) fills the middle. On the front a grey barrel
 *   reaches out of it with black glass, and on the glass the eye: a steady
 *   dim blue diamond (`EYE_BASE`, `s.signal`) carrying a pale blue one
 *   (`EYE`) split down its middle round a small pupil, which breathes in group 0 of the `breathe` bank and
 *   is tinted past 1 so that at the bank's low it still shows the base's
 *   blue: the eye never reads dark. The bottom points are the lift and the
 *   top points the curio's top.
 * - The soot puffs huddle on the floor, three in v0 and five in v1
 *   (`PUFFS`). Each is a small round body in `SOOT_BLACK` under pointed
 *   tufts of hair (`FUZZ`) that stand out on all sides of it. On its front
 *   two big round `EYE_WHITE` eyes look out, a little turned apart, each
 *   with a small `PUPIL_BLACK` pupil. A few `CRUMB` specks lie on the floor round the
 *   huddle. No glow.
 */

import type { CurioKind } from "../../../world/types";
import type { Surface } from "../../geometry";
import { frameAt, type Frame, type Kit } from "../../kit";
import type { Rgb } from "../../looks";
import { discOutline, yawed, type KitAt } from "../common";
import {
  curioHalf,
  flatFace,
  facetTint,
  type CurioRecipe,
  type Point,
} from "./common";

/** Every critter is built in this frame, at the origin. */
const ORIGIN: Frame = frameAt([0, 0, 0], 0);

// --- Hover drone -------------------------------------------------------------

/** The shell's eight plates: an off-white. */
export const SHELL_WHITE: Rgb = [0.88, 0.88, 0.87];

/** The tips of the points that reach up and down. */
export const TIP_ORANGE: Rgb = [1.0, 0.48, 0.06];

/** The core, the band in the level gap and the notches: a dark gunmetal. */
export const CORE_DARK: Rgb = [0.13, 0.135, 0.15];

/** The barrel round the eye: a mid grey. */
const BARREL: Rgb = [0.36, 0.37, 0.4];

/** The eye's glass, near black. */
const GLASS: Rgb = [0.03, 0.03, 0.035];

/**
 * The breathe bank's low gain: the glow special's low level, 0.4 of its
 * level (`minLevelOf` in `lights.ts`), which the bank reads unclamped
 * since it lies above `BLINK_LOW`. The eye's tints are sized from it.
 */
const BREATHE_LOW = 0.4;

/**
 * The eye's steady base: a dim blue `s.signal` diamond behind the breathing
 * one, a little larger than it, so the eye never reads dark (R-a).
 */
const EYE_BASE: Rgb = [0.14, 0.32, 0.4];

/**
 * The breathing diamond: `EYE_BASE` over `BREATHE_LOW`, so at the breathe
 * bank's low it shows the base's own blue, and at its high a pale blue.
 */
const EYE: Rgb = [
  EYE_BASE[0] / BREATHE_LOW,
  EYE_BASE[1] / BREATHE_LOW,
  EYE_BASE[2] / BREATHE_LOW,
];

/** The drone's middle over its surface: half way between its lift (0.35) and its top (0.53). */
const DRONE_MID = 0.44;

/** How far the shell's points reach from the middle, in metres: the unit of the drone's shape. */
const REACH = 0.09;

/**
 * One eighth of the shell, in `REACH`es from the middle: to the right, up
 * and to the front of it; the other seven are its mirror images. The front
 * of the shell lies `RIDGE - SLOPE * min(a, h)` out, which gives each of
 * the four points a ridge down its middle and a crease where two of them
 * meet (`valley` to `corner`).
 */
const RIDGE = 0.85;
const SLOPE = RIDGE / 0.54;
/** Half the level gap between the upper and the lower plates. */
const GAP = 0.055;
const onFront = (a: number, h: number): Point => [
  a,
  RIDGE - SLOPE * Math.min(a, h),
  h,
];
const EIGHTH = {
  /** Where two neighbour points of the front and two of the back meet. */
  valley: onFront(0.54, 0.54),
  /** The eye's opening: over the eye, at its corner and beside it. */
  over: onFront(0, 0.45),
  corner: onFront(0.31, 0.31),
  beside: onFront(0.43, GAP),
  /** The upper point: its ridge's end, its outer and its back corner. */
  tip: onFront(0, 1),
  tipOut: onFront(0.15, 1),
  tipBack: [0, 0.45, 1],
  /** Where the orange ends, on the ridge and on the outer edge. */
  dyeRidge: onFront(0, 0.79),
  dyeOut: onFront(0.2, 0.941),
  /** The bottom of the cleft between the front's upper point and the back's. */
  cleft: [0, 0, 0.58],
  /** The side point: along the gap, its upper and its back corner. */
  side: onFront(1, GAP),
  sideOut: onFront(1, 0.15),
  sideBack: [1, 0.45, GAP],
  sideCleft: [0.58, 0, GAP],
} as const satisfies Record<string, Point>;

/** How far in the walls of the eye's opening reach. */
const WALL_IN = 0.3;

/** The notch on the upper point beside the crease: its ends and its half width, `[a, h]`. */
const NOTCH = { from: [0.31, 0.4], to: [0.41, 0.5], half: 0.014 } as const;

/** How far a notch lies before its plate. */
const NOTCH_OUT = 0.016;

/**
 * The dark band in the level gap: its half height, a little past the gap,
 * and its outline from the eye's opening out to the point and back in,
 * `[a, d]`, set back from the plates' edges all round.
 */
const BAND_HALF = 0.075;
const BAND = [
  [0.45, 0],
  [0.45, 0.7],
  [0.93, 0.7],
  [0.93, 0.44],
  [0.54, 0],
] as const;

/** The core's radius, its facets and its profile's steps from pole to pole. */
const CORE_R = 0.46;
const CORE_SIDES = 10;
const CORE_STEPS = 6;

/**
 * The housing the eye sits in: a dark drum through the core that fills both
 * openings of the shell, so nothing shows through beside the barrel.
 */
const HOUSING = { r: 0.47, front: 0.33 } as const;

/** The eye, in `REACH`es: the barrel's and the glass's radii, the half heights of the two diamonds, and how far out each ends. */
const BARREL_R = 0.33;
const GLASS_R = 0.265;
const BASE_HALF = 0.205;
const EYE_HALF = 0.18;
const PUPIL_R = 0.045;
const SPLIT = { half: 0.012, r: 0.07 } as const;
const FRONTS = {
  barrel: 0.68,
  glass: 0.72,
  base: 0.75,
  eye: 0.78,
  split: 0.8,
  pupil: 0.82,
} as const;

/** The mirror signs of the shell's eighths. */
const SIGNS = [-1, 1] as const;

/** One eighth of the shell, mirrored by `sa`, `sd` and `sh`. */
function eighth(
  kitAt: KitAt,
  sa: number,
  sd: number,
  sh: number,
  surf: { white: Surface; orange: Surface; dark: Surface },
): void {
  const E = EIGHTH;
  const at = ([a, d, h]: Point): Point => [
    sa * a * REACH,
    sd * d * REACH,
    DRONE_MID + sh * h * REACH,
  ];
  const lay = (points: readonly Point[], inside: Point, s: Surface) => {
    flatFace(kitAt, points.map(at), at(inside), s);
  };
  const deep = ([a, , h]: Point): Point => [a, WALL_IN, h];
  // The upper point.
  const up: Point = [0.12, 0.45, 0.68];
  lay([E.tip, E.tipOut, E.dyeOut, E.dyeRidge], up, surf.orange);
  lay([E.tip, E.tipOut, E.tipBack], up, surf.orange);
  lay([E.dyeOut, E.valley, E.corner, E.over, E.dyeRidge], up, surf.white);
  lay([E.tipBack, E.tipOut, E.valley, E.cleft], up, surf.white);
  lay([E.over, E.corner, deep(E.corner), deep(E.over)], up, surf.white);
  // The side point.
  const out: Point = [0.68, 0.45, 0.12];
  lay([E.side, E.sideOut, E.valley, E.corner, E.beside], out, surf.white);
  lay([E.side, E.sideOut, E.sideBack], out, surf.white);
  lay([E.sideBack, E.sideOut, E.valley, E.sideCleft], out, surf.white);
  lay(
    [E.beside, E.side, E.sideBack, E.sideCleft, [E.beside[0], 0, GAP]],
    out,
    surf.white,
  );
  lay([E.beside, E.corner, deep(E.corner), deep(E.beside)], out, surf.white);
  // The notch beside the crease.
  const [a0, h0] = NOTCH.from;
  const [a1, h1] = NOTCH.to;
  const n = NOTCH.half;
  const flat = [
    [a0 - n, h0 + n],
    [a0 + n, h0 - n],
    [a1 + n, h1 - n],
    [a1 - n, h1 + n],
  ] as const;
  const raise = ([a, d, h]: Point): Point => [a, d + NOTCH_OUT, h];
  lay(
    flat.map(([a, h]) => raise(onFront(a, h))),
    up,
    surf.dark,
  );
}

/** A diamond's outline round the drone's middle, `half` high and wide. */
const diamond = (half: number): [number, number][] => [
  [half, DRONE_MID],
  [0, DRONE_MID + half],
  [-half, DRONE_MID],
  [0, DRONE_MID - half],
];

const hoverDrone: CurioRecipe = ({ k, kitAt, s }) => {
  const R = REACH;
  const dark = s.tinted(CORE_DARK);
  // The core: a dark faceted ball in the middle.
  const core: [number, number][] = Array.from(
    { length: CORE_STEPS + 1 },
    (_, i) => {
      const t = -Math.PI / 2 + (Math.PI * i) / CORE_STEPS;
      const pole = i === 0 || i === CORE_STEPS;
      return [
        pole ? 0 : CORE_R * R * Math.cos(t),
        DRONE_MID + CORE_R * R * Math.sin(t),
      ];
    },
  );
  k.lathe(0, 0, core, CORE_SIDES, dark);
  k.extrude(
    discOutline(0, DRONE_MID, HOUSING.r * R, 16),
    -HOUSING.front * R,
    HOUSING.front * R,
    dark,
  );
  // The shell, one eighth at a time.
  const surf = {
    white: facetTint(s, SHELL_WHITE),
    orange: facetTint(s, TIP_ORANGE),
    dark: facetTint(s, CORE_DARK),
  };
  for (const sa of SIGNS)
    for (const sd of SIGNS)
      for (const sh of SIGNS) eighth(kitAt, sa, sd, sh, surf);
  // The dark band in the level gap.
  for (const sa of SIGNS)
    for (const sd of SIGNS)
      BAND.slice(1).forEach((q, i) => {
        const p = BAND[i] ?? q;
        const at = ([a, d]: readonly [number, number], h: number): Point => [
          sa * a * R,
          sd * d * R,
          DRONE_MID + h * R,
        ];
        const side = [
          at(p, -BAND_HALF),
          at(q, -BAND_HALF),
          at(q, BAND_HALF),
          at(p, BAND_HALF),
        ];
        flatFace(kitAt, side, at([0.68, 0.45], 0), surf.dark);
      });
  // The eye: a grey barrel out of the core, the black glass in it, the
  // steady blue diamond on the glass and the breathing one on that, each proud of the one behind, so no two share a plane.
  const F = FRONTS;
  k.extrude(
    discOutline(0, DRONE_MID, BARREL_R * R, 16),
    0,
    F.barrel * R,
    s.tinted(BARREL),
  );
  k.extrude(
    discOutline(0, DRONE_MID, GLASS_R * R, 16),
    F.barrel * R - 0.001,
    F.glass * R,
    s.tinted(GLASS),
  );
  k.extrude(
    diamond(BASE_HALF * R),
    F.glass * R - 0.001,
    F.base * R,
    s.signal(EYE_BASE),
  );
  k.extrude(
    diamond(EYE_HALF * R),
    F.base * R - 0.0005,
    F.eye * R,
    s.blink(EYE, 0),
  );
  // The dark split down the middle and round the pupil.
  const split = s.tinted(GLASS);
  for (const side of SIGNS)
    k.box(
      -SPLIT.half * R,
      SPLIT.half * R,
      F.eye * R - 0.001,
      (F.eye + F.split) * (R / 2),
      DRONE_MID + side * SPLIT.r * 0.8 * R,
      DRONE_MID + side * EYE_HALF * R,
      split,
    );
  k.extrude(
    discOutline(0, DRONE_MID, SPLIT.r * R, 10),
    F.eye * R - 0.0005,
    F.split * R,
    split,
  );
  k.extrude(
    discOutline(0, DRONE_MID, PUPIL_R * R, 10),
    F.split * R - 0.0005,
    F.pupil * R,
    s.blink(EYE, 0),
  );
};

// --- Soot puffs --------------------------------------------------------------

/** The puffs' bodies: a sooty black. */
export const SOOT_BLACK: Rgb = [0.04, 0.04, 0.05];

/** The hair round each body: a black a little lighter, so its tufts catch some light. */
const FUZZ: Rgb = [0.085, 0.085, 0.095];

/** The eyes' whites. */
export const EYE_WHITE: Rgb = [0.95, 0.95, 0.92];

/** The pupils. */
export const PUPIL_BLACK: Rgb = [0.02, 0.02, 0.02];

/** The crumbs on the floor. */
export const CRUMB: Rgb = [0.08, 0.08, 0.09];

/** The body's outline as `[radius, height]` in shares of the puff's radius, and its facets. */
const PUFF_BODY = [
  [0, 0],
  [0.55, 0.12],
  [0.86, 0.6],
  [0.86, 1.15],
  [0.55, 1.6],
  [0, 1.76],
] as const;
const PUFF_SIDES = 7;

/** The tufts of hair on a puff, by variant: the smaller huddle has more. */
const TUFTS = [30, 17] as const;

/**
 * A tuft: how far from the middle its foot sits and its shortest and
 * longest tip, and its foot's radius, all in shares of the puff's radius.
 */
const TUFT = { foot: 0.62, tip: [1.12, 1.42], wide: 0.27 } as const;

/**
 * An eye: its radius, how far it is turned out from the front, its height,
 * where its white starts and ends in front of the middle; and the pupil's
 * radius, all in shares of the puff's radius (the turn in radians).
 */
const PUFF_EYE = {
  r: 0.31,
  turn: 0.41,
  h: 1.12,
  d: [0.4, 0.93],
  pupil: 0.1,
} as const;

/**
 * One puff: its centre `(a, d)`, its radius, its yaw (a small turn so
 * the huddle looks about) and where its pupils look, `-1` to `1` of the
 * room the white leaves them.
 */
interface Puff {
  a: number;
  d: number;
  r: number;
  yaw: number;
  look: readonly [number, number];
}

/**
 * The huddles: v0 three puffs, v1 five, each inside its variant's box
 * with its fuzz; the tallest reaches the box's top.
 */
const PUFFS: readonly (readonly Puff[])[] = [
  [
    { a: -0.052, d: -0.006, r: 0.03, yaw: 0.25, look: [0.6, -0.3] },
    { a: 0.012, d: 0.012, r: 0.035, yaw: 0, look: [-0.2, -0.5] },
    { a: 0.068, d: -0.012, r: 0.026, yaw: -0.3, look: [-0.7, 0.2] },
  ],
  [
    { a: -0.11, d: 0.01, r: 0.028, yaw: 0.35, look: [0.6, 0] },
    { a: -0.05, d: -0.02, r: 0.034, yaw: 0.15, look: [0.3, -0.4] },
    { a: 0.012, d: 0.02, r: 0.04, yaw: 0, look: [0, -0.6] },
    { a: 0.075, d: -0.015, r: 0.031, yaw: -0.2, look: [-0.5, 0.2] },
    { a: 0.125, d: 0.028, r: 0.025, yaw: -0.4, look: [-0.8, -0.2] },
  ],
];

/** The crumbs, `[a, d, side]`, each on the floor round its huddle. */
const CRUMBS: readonly (readonly (readonly [number, number, number])[])[] = [
  [
    [-0.095, 0.045, 0.006],
    [-0.02, 0.055, 0.005],
    [0.05, 0.05, 0.007],
    [0.098, 0.03, 0.005],
    [-0.09, -0.045, 0.006],
  ],
  [
    [-0.155, 0.06, 0.006],
    [-0.08, 0.075, 0.005],
    [0.04, 0.08, 0.007],
    [0.105, 0.07, 0.006],
    [0.16, -0.03, 0.005],
    [-0.15, -0.06, 0.008],
  ],
];

/** The crumbs' height. */
const CRUMB_H = 0.004;

/**
 * A puff's hair: `n` pointed tufts spread evenly over its ball, each a
 * thin three-sided spike of its own length, leaning a little. None stands
 * before the eyes, none dips under the floor or over `top`, and the one on
 * the crown ends at the puff's own top.
 */
function hair(kitAt: KitAt, p: Puff, n: number, top: number, s: Surface): void {
  const { r } = p;
  const heart: Point = [p.a, p.d, r];
  const golden = Math.PI * (3 - Math.sqrt(5));
  for (let i = 0; i < n; i++) {
    const up = i === 0 ? 1 : 1 - (1.72 * i) / n;
    const out = Math.sqrt(Math.max(0, 1 - up * up));
    const t = i * golden + p.a * 40;
    const [x, y] = [out * Math.cos(t), out * Math.sin(t)];
    if (y > 0.5 && up > -0.45 && up < 0.6) continue;
    const [lo, hi] = TUFT.tip;
    const reach = (lo + (hi - lo) * ((i * 0.618) % 1)) * r;
    const tip: Point =
      i === 0
        ? [p.a + 0.12 * r, p.d, Math.min(top, 2 * r)]
        : [
            p.a + (x + 0.12 * y) * reach,
            p.d + (y - 0.12 * x) * reach,
            Math.min(top, Math.max(0.0015, r + (up + 0.1) * reach)),
          ];
    // Two directions across the tuft: one level, one square to both.
    const u = out < 1e-6 ? [1, 0, 0] : [-y / out, x / out, 0];
    const v = out < 1e-6 ? [0, 1, 0] : [(-x * up) / out, (-y * up) / out, out];
    const foot = [0, 1, 2].map((j): Point => {
      const g = (2 * Math.PI * j) / 3 + i;
      const [c, z] = [Math.cos(g) * TUFT.wide * r, Math.sin(g) * TUFT.wide * r];
      const at = (axis: 0 | 1 | 2, n: number) =>
        heart[axis] +
        n * TUFT.foot * r +
        c * (u[axis] ?? 0) +
        z * (v[axis] ?? 0);
      return [at(0, x), at(1, y), Math.max(0.0015, at(2, up))];
    });
    const mid: Point = [
      (tip[0] + heart[0] + x * TUFT.foot * r) / 2,
      (tip[1] + heart[1] + y * TUFT.foot * r) / 2,
      (tip[2] + heart[2] + up * TUFT.foot * r) / 2,
    ];
    foot.forEach((q, j) => {
      flatFace(kitAt, [q, foot[(j + 1) % 3] ?? q, tip], mid, s);
    });
  }
}

/** One puff: its body, its hair and, in frames turned out, its two eyes. */
function puff(
  kitAt: KitAt,
  p: Puff,
  tufts: number,
  top: number,
  surf: {
    body: Surface;
    fuzz: Surface;
    white: Surface;
    pupil: Surface;
  },
): void {
  const { r } = p;
  kitAt(yawed(ORIGIN, p.a, p.d, p.yaw)).lathe(
    0,
    0,
    PUFF_BODY.map(([x, h]) => [x * r, h * r] as const),
    PUFF_SIDES,
    surf.body,
  );
  hair(kitAt, p, tufts, top, surf.fuzz);
  const e = PUFF_EYE.r * r;
  const [d0, d1] = [PUFF_EYE.d[0] * r, PUFF_EYE.d[1] * r];
  for (const side of [-1, 1]) {
    const k: Kit = kitAt(yawed(ORIGIN, p.a, p.d, p.yaw + side * PUFF_EYE.turn));
    k.extrude(discOutline(0, PUFF_EYE.h * r, e, 9), d0, d1, surf.white);
    const room = e - PUFF_EYE.pupil * r - 0.0012;
    k.extrude(
      discOutline(
        p.look[0] * room,
        PUFF_EYE.h * r + p.look[1] * room,
        PUFF_EYE.pupil * r,
        5,
      ),
      d1 - 0.001,
      d1 + 0.001,
      surf.pupil,
    );
  }
}

const sootPuffs: CurioRecipe = ({ k, kitAt, s, variant, kind }) => {
  const { top } = curioHalf(kind, variant);
  const surf = {
    body: s.tinted(SOOT_BLACK),
    fuzz: facetTint(s, FUZZ),
    white: s.tinted(EYE_WHITE),
    pupil: s.tinted(PUPIL_BLACK),
  };
  const tufts = variant === 0 ? TUFTS[0] : TUFTS[1];
  for (const p of PUFFS[variant] ?? []) puff(kitAt, p, tufts, top, surf);
  const crumb = s.tinted(CRUMB);
  for (const [a, d, side] of CRUMBS[variant] ?? [])
    k.box(
      a - side / 2,
      a + side / 2,
      d - side / 2,
      d + side / 2,
      0,
      CRUMB_H,
      crumb,
    );
};

/** The critters' recipes. */
export const CRITTER_RECIPES = {
  "hover-drone": hoverDrone,
  "soot-puffs": sootPuffs,
} satisfies Record<
  Extract<CurioKind, "hover-drone" | "soot-puffs">,
  CurioRecipe
>;
