/**
 * The exhibits' recipes: the stone hand, the moon rocket and the thunder
 * hammer. What they share is that each is one striking object standing
 * free in the band, like a piece in a museum: pure mass with no light and
 * no motion (their bank is `steady`, C13). The hand and the rocket stand
 * on low plinths; the hammer lies on the floor where it fell, in a small
 * crack of its own.
 *
 * - The hand is a red stone right hand, twice human size, standing on a
 *   thick round cuff on a black round plinth: the cuff has a raised band
 *   at its foot and below the wrist and circles and cracks carved between
 *   them; the hand is open, its palm to the front, three thick fingers of
 *   three stones each bent a little forward and the thumb on its `+a` side.
 * - The rocket is a slim red cigar with a needle nose, chequered in red
 *   and white over its upper half (`ROCKET`), standing on three legs that
 *   bow outward from its lower hull and end in fat rounded pods on a low
 *   round plinth, one at its back and two spread at its front. The hull
 *   ends in the air between them. No portholes, no lettering.
 * - The hammer's grey bevelled head is the screen prop's true size
 *   (`HAMMER_HEAD`), its long axis along `a`, flat on the floor, with two
 *   faint knotwork bands, and a band of runes cut into each long side
 *   (`+d` and `-d`) in the panel between them, in a grey darker than the
 *   knotwork (`RUNE_INK`). Its round leather handle with thin steel rings
 *   rises from the head's top middle towards `-d` at 55 degrees and ends in
 *   a flared pommel with a loop of strap hanging from it. Under the head a dark dent marks the floor,
 *   and flat jagged cracks a few millimetres high radiate from it,
 *   wide at the root and narrowing to a point, a few of them forking;
 *   the head is the hammer's one `bevelBox`.
 *
 * The numbers each kind is built to are named in a table above its
 * recipe: `HAND`, `ROCKET`, and `HAMMER_HEAD` with `HAMMER`.
 */

import type { HeroKind } from "../../../world/types";
import type { Surface } from "../../geometry";
import { DECAL_LIFT, frameAt, type Frame, type Kit } from "../../kit";
import type { Rgb } from "../../looks";
import { shade, sideways, tiltedBar, yawed } from "../common";
import { HAMMER_RUNES } from "../marks";
import { type HeroRecipe } from "./common";
import { fit, pixelPanel } from "./pixels";

/** The recipe's own frame: the origin, facing north. */
const ORIGIN: Frame = frameAt([0, 0, 0], 0);

/** The hand's round plinth: near black. */
const HAND_PLINTH: Rgb = [0.09, 0.09, 0.1];

/** The little plate on the hand's plinth: brass. */
const HAND_PLATE: Rgb = [0.72, 0.56, 0.24];

/** The hand's red stone. */
const STONE_RED: Rgb = [0.58, 0.12, 0.1];

/** The dark red-brown in the hand's cracks and carvings. */
const STONE_CRACK: Rgb = [0.24, 0.06, 0.055];

/**
 * The stone hand's measures, in metres. The palm looks out of the front
 * (`+d`), the thumb is on the `+a` side.
 * - `plinth`: the round plinth's profile `[r, h]` and facets; `plate`: the
 *   blank brass plate on it, its half width, `d` and `h` ranges;
 * - `cuff`: the round forearm's `sides` and its `rings`, `[shade, ...[r,
 *   h]]`: the broken foot, two raised bands with the carved barrel between
 *   them and the narrow wrist, each closed into its neighbour;
 * - `carved`: lines cut into the barrel and the bands: `r` how far out
 *   they stand, `circles` `[turn, h, radius, segments]` and `cracks`,
 *   jagged runs of `[turn, h, ...]` points, `turn` in radians from the
 *   front towards `+a`; `line` a line's width;
 * - `palm`: rings `[h, half width, back d, front d]` from the wrist up;
 *   `heel`: the ball of the thumb, `[a, d, h]` ends, half width and half
 *   thickness;
 * - `creases`: dark lines on the palm's front and the hand's back, each
 *   `[side, [a, h], ...]`, `side` 1 on the palm;
 * - `digits`: three fingers and the thumb, bent forward: the joints `[a, d,
 *   h]` from the root up, with `half` the half width and half thickness of
 *   its first stone and `taper` what each next one keeps of it.
 */
const HAND = {
  plinth: {
    sides: 20,
    profile: [
      [0, 0],
      [0.43, 0],
      [0.43, 0.05],
      [0.41, 0.075],
      [0, 0.075],
    ],
  },
  plate: { half: 0.11, d: [0.33, 0.35], h: [0.07, 0.17] },
  cuff: {
    sides: 16,
    rings: [
      [0.8, [0.2, 0.07], [0.205, 0.13]],
      [
        1,
        [0, 0.115],
        [0.215, 0.115],
        [0.232, 0.13],
        [0.236, 0.2],
        [0.228, 0.235],
        [0, 0.235],
      ],
      [0.92, [0.206, 0.2], [0.212, 0.36], [0.206, 0.56]],
      [
        1.04,
        [0, 0.525],
        [0.224, 0.525],
        [0.236, 0.545],
        [0.236, 0.635],
        [0.216, 0.66],
        [0, 0.665],
      ],
      [0.7, [0.17, 0.64], [0.15, 0.7], [0.14, 0.75], [0, 0.77]],
    ],
  },
  carved: {
    line: 0.012,
    r: 0.2135,
    band: 0.237,
    circles: [
      [-0.35, 0.38, 0.125, 16],
      [-0.35, 0.38, 0.072, 12],
      [-0.35, 0.38, 0.024, 6],
      [2.75, 0.38, 0.125, 16],
      [2.75, 0.38, 0.072, 12],
    ],
    cracks: [
      [0.28, 0.24, 0.42, 0.31, 0.36, 0.37, 0.6, 0.45, 0.52, 0.52],
      [0.6, 0.45, 0.95, 0.42, 1.2, 0.47, 1.5, 0.38, 1.62, 0.24],
      [-1.5, 0.52, -1.35, 0.42, -1.55, 0.33, -1.3, 0.24],
      [1.95, 0.52, 1.85, 0.4, 2.05, 0.3, 1.95, 0.24],
    ],
    bandCracks: [
      [0.1, 0.55, 0.16, 0.59, 0.08, 0.63],
      [0.75, 0.55, 0.7, 0.63],
      [-0.9, 0.55, -0.8, 0.6, -0.86, 0.63],
      [2.9, 0.55, 3.0, 0.63],
      [-0.25, 0.135, -0.18, 0.17, -0.28, 0.2],
      [0.62, 0.135, 0.7, 0.2],
      [2.3, 0.135, 2.4, 0.2],
    ],
  },
  palm: [
    [0.7, 0.15, -0.1, 0.1],
    [0.755, 0.205, -0.125, 0.125],
    [0.88, 0.222, -0.13, 0.12],
    [1.0, 0.22, -0.115, 0.1],
    [1.075, 0.2, -0.095, 0.07],
  ],
  heel: { from: [0.1, 0.1, 0.75], to: [0.18, 0.09, 0.94], half: [0.08, 0.06] },
  creases: [
    [
      1,
      [-0.15, 0.94],
      [-0.05, 0.965],
      [0.05, 0.93],
      [0.07, 0.86],
      [0.02, 0.78],
    ],
    [1, [-0.14, 0.86], [-0.06, 0.88], [-0.02, 0.8]],
    [-1, [-0.14, 0.98], [-0.06, 0.92], [-0.09, 0.84], [0.0, 0.79]],
    [-1, [0.13, 0.98], [0.07, 0.9], [0.12, 0.82]],
  ],
  digits: [
    {
      at: [
        [-0.142, -0.01, 1.03],
        [-0.158, -0.01, 1.135],
        [-0.162, 0.015, 1.225],
        [-0.146, 0.075, 1.295],
      ],
      half: [0.066, 0.068],
      taper: 0.94,
    },
    {
      at: [
        [0, -0.012, 1.04],
        [0, -0.012, 1.17],
        [0, 0.012, 1.285],
        [0, 0.07, 1.366],
      ],
      half: [0.069, 0.07],
      taper: 0.94,
    },
    {
      at: [
        [0.142, -0.01, 1.03],
        [0.156, -0.01, 1.15],
        [0.158, 0.018, 1.255],
        [0.14, 0.08, 1.33],
      ],
      half: [0.066, 0.068],
      taper: 0.94,
    },
    {
      at: [
        [0.18, 0.08, 0.88],
        [0.245, 0.105, 0.965],
        [0.268, 0.13, 1.065],
        [0.245, 0.17, 1.145],
      ],
      half: [0.062, 0.062],
      taper: 0.93,
    },
  ],
} as const;

/** A point `[a, h]` of an outline, or `[turn, h]` on the cuff. */
type P2 = readonly [number, number];

/** A point `[a, d, h]` of the recipe's frame. */
type Spot = readonly [number, number, number];

/**
 * One rounded stone of a finger from `p` to `q`: an eight-sided block with
 * blunt ends that stops short of both, so a groove stays at the joint. `w`
 * is its half width along `a`, `t` its half thickness, `ends` its rings,
 * `[along, share of its size]`.
 */
function fingerStone(
  k: Kit,
  p: Spot,
  q: Spot,
  [w, t]: readonly [number, number],
  s: Surface,
  ends: readonly (readonly [number, number])[] = [
    [0.03, 0.84],
    [0.14, 1],
    [0.84, 1],
    [0.95, 0.84],
  ],
): void {
  const u = [q[0] - p[0], q[1] - p[1], q[2] - p[2]] as const;
  const long = Math.hypot(...u);
  const [ua, ud, uh] = [u[0] / long, u[1] / long, u[2] / long];
  // `e` runs across the finger, `f` out of its front.
  const el = Math.hypot(uh, ua);
  const e = [uh / el, 0, -ua / el] as const;
  const f = [ud * e[2], uh * e[0] - ua * e[2], -ud * e[0]] as const;
  k.loft(
    ends.map(([x = 0, r = 1]) =>
      Array.from({ length: 8 }, (_, i): Spot => {
        const g = ((i + 0.5) * Math.PI) / 4;
        const [y, z] = [Math.cos(g) * 1.08 * w * r, Math.sin(g) * 1.08 * t * r];
        return [
          p[0] + ua * long * x + e[0] * y + f[0] * z,
          p[1] + ud * long * x + e[1] * y + f[1] * z,
          p[2] + uh * long * x + e[2] * y + f[2] * z,
        ];
      }),
    ),
    s,
  );
}

/**
 * The stone hand: the round plinth with its plate, the thick round cuff
 * with its raised bands and carved circles, and the open hand on it: the
 * palm, the ball of the thumb, three fingers and the thumb, stone by stone.
 */
const stoneHand: HeroRecipe = ({ k, kitAt, s }) => {
  const stone = (x: number) => s.tinted(shade(STONE_RED, x));
  const crack = s.tinted(STONE_CRACK);
  k.lathe(0, 0, HAND.plinth.profile, HAND.plinth.sides, s.tinted(HAND_PLINTH));
  const Pl = HAND.plate;
  k.box(-Pl.half, Pl.half, ...Pl.d, ...Pl.h, s.tinted(HAND_PLATE));
  k.box(
    -Pl.half + 0.012,
    Pl.half - 0.012,
    Pl.d[1],
    Pl.d[1] + DECAL_LIFT,
    Pl.h[0] + 0.02,
    Pl.h[1] - 0.012,
    s.tinted(HAND_PLINTH),
  );
  const C = HAND.cuff;
  for (const [x, ...profile] of C.rings)
    k.lathe(0, 0, profile, C.sides, stone(x));

  // A line on the cuff: short straight cuts, each turned to its own place.
  const V = HAND.carved;
  const cut = (r: number, p: P2, q: P2) => {
    const turn = (p[0] + q[0]) / 2;
    const across = (q[0] - p[0]) * r;
    const up = q[1] - p[1];
    kitAt(yawed(ORIGIN, 0, 0, -turn)).extrude(
      tiltedBar(
        0,
        (p[1] + q[1]) / 2,
        Math.atan2(up, across),
        Math.hypot(across, up) + V.line / 2,
        V.line,
      ),
      r - 0.02,
      r,
      crack,
    );
  };
  for (const [turn, h, radius, n] of V.circles)
    for (let i = 0; i < n; i++) {
      const [p, q] = [i, i + 1].map((j): P2 => {
        const w = (2 * Math.PI * j) / n;
        return [turn + (radius * Math.cos(w)) / V.r, h + radius * Math.sin(w)];
      });
      if (p && q) cut(V.r, p, q);
    }
  for (const [r, runs] of [
    [V.r, V.cracks],
    [V.band, V.bandCracks],
  ] as const)
    for (const run of runs)
      for (let i = 0; i + 3 < run.length; i += 2)
        cut(
          r,
          [run[i] ?? 0, run[i + 1] ?? 0],
          [run[i + 2] ?? 0, run[i + 3] ?? 0],
        );

  k.loft(
    HAND.palm.map(([h, w, back, front]) => {
      const rim = [
        [0.72, front],
        [1, front * 0.45],
        [1, back * 0.45],
        [0.72, back],
      ] as const;
      return [
        ...rim.map(([x, d]): Spot => [x * w, d, h]),
        ...[...rim].reverse().map(([x, d]): Spot => [-x * w, d, h]),
      ];
    }),
    stone(1),
  );
  const He = HAND.heel;
  fingerStone(k, He.from, He.to, He.half, stone(0.94));
  // The palm leans back a little, so a crease follows it ring by ring.
  const faceAt = (sg: number, h: number) => {
    const j = HAND.palm.findIndex(([x]) => x >= h);
    const [lo, hi] = [HAND.palm[j - 1], HAND.palm[j]];
    if (!lo || !hi) return 0;
    const t = (h - lo[0]) / (hi[0] - lo[0]);
    const i = sg > 0 ? 3 : 2;
    return Math.abs(lo[i] + (hi[i] - lo[i]) * t);
  };
  for (const [sg, ...pts] of HAND.creases)
    pts.forEach((p, i) => {
      const q = pts[i + 1];
      if (!q) return;
      const mid = (p[1] + q[1]) / 2;
      const d = faceAt(sg, mid);
      k.extrude(
        tiltedBar(
          (p[0] + q[0]) / 2,
          mid,
          Math.atan2(q[1] - p[1], q[0] - p[0]),
          Math.hypot(q[0] - p[0], q[1] - p[1]) + 0.006,
          0.012,
        ),
        sg * (d - 0.02),
        sg * (d + 0.006),
        crack,
      );
    });
  HAND.digits.forEach(({ at, half, taper }, n) =>
    at.forEach((p, i) => {
      const q = at[i + 1];
      if (!q) return;
      const f = taper ** i;
      const core = [half[0] * f * 0.8, half[1] * f * 0.8] as const;
      const [c0, c1] = [i === 0 ? 0 : -0.12, i === 2 ? 0.9 : 1];
      fingerStone(k, p, q, core, crack, [
        [c0, 1],
        [c1, 1],
      ]);
      fingerStone(
        k,
        p,
        q,
        [half[0] * f, half[1] * f],
        stone((n + i) % 2 === 0 ? 1.05 : 0.9),
      );
    }),
  );
};

/** The rocket's red. */
const ROCKET_RED: Rgb = [0.8, 0.08, 0.05];

/** The rocket's white. */
const ROCKET_WHITE: Rgb = [0.95, 0.95, 0.92];

/** The rocket's plinth: a mid grey. */
const ROCKET_PLINTH: Rgb = [0.4, 0.4, 0.42];

/** The seam round each pod's foot: a dark red. */
const ROCKET_SEAM: Rgb = [0.4, 0.04, 0.03];

/**
 * The moon rocket's chequer, in metres: `sectors` fields round the hull,
 * each `facets` facets wide, in `bands` rings from `h0` up to `h1`, so a
 * field is about 0.2 high and 0.11 wide. `plinth` is the round plinth's
 * top, which the three pods stand on.
 */
export const ROCKET = {
  sectors: 8,
  facets: 2,
  bands: 5,
  h0: 1.055,
  h1: 2.055,
  plinth: 0.12,
} as const;

/**
 * The rocket's parts, in metres:
 * - `plinthR` and `plinthSides`: the round plinth's radius and facets;
 * - `hull`: the hull's profile `[radius, height]` from its flat end, which
 *   hangs clear of the plinth, up to the needle of its nose: a cigar,
 *   widest a third down from the tip. Its points lie on the chequer's band
 *   edges and middles, so a field is cut out of it (`hullBetween`);
 * - `fin`: one leg's outline `[a, h]` in its own frame, out from the hull:
 *   its outer edge bows outward from the hull down to the pod, its inner
 *   edge arches back up to the hull's end. It is laid twice, `slabs` giving
 *   how far each is inset and its half thickness, so the leg's edge reads
 *   as rounded;
 * - `finTurn`: the first leg's heading (the back), the other two follow a
 *   third of a turn apart;
 * - `podAt` and `pod`: how far out a pod stands, and its profile
 *   `[radius, height]`: a rounded foot on the plinth, fattest low down, and
 *   a long pointed top; `seam` the dark line round its foot.
 */
const ROCKET_PARTS = {
  plinthR: 0.68,
  plinthSides: 24,
  hull: [
    [0, 0.6],
    [0.098, 0.6],
    [0.106, 0.63],
    [0.122, 0.85],
    [0.13, 1.055],
    [0.135, 1.155],
    [0.139, 1.255],
    [0.142, 1.355],
    [0.1435, 1.455],
    [0.1435, 1.555],
    [0.142, 1.655],
    [0.138, 1.755],
    [0.132, 1.855],
    [0.123, 1.955],
    [0.111, 2.055],
    [0.086, 2.16],
    [0.053, 2.275],
    [0.021, 2.36],
    [0, 2.4],
  ],
  fin: [
    [0.08, 1.07],
    [0.13, 1.05],
    [0.22, 0.965],
    [0.32, 0.86],
    [0.42, 0.72],
    [0.487, 0.56],
    [0.51, 0.4],
    [0.51, 0.24],
    [0.42, 0.24],
    [0.39, 0.36],
    [0.33, 0.48],
    [0.25, 0.575],
    [0.17, 0.63],
    [0.08, 0.65],
  ],
  slabs: [
    [0, 0.028],
    [0.014, 0.045],
  ],
  finTurn: -Math.PI / 2,
  podAt: 0.49,
  pod: [
    [0, 0.12],
    [0.05, 0.122],
    [0.088, 0.145],
    [0.108, 0.19],
    [0.115, 0.26],
    [0.11, 0.36],
    [0.094, 0.47],
    [0.064, 0.57],
    [0.028, 0.65],
    [0, 0.68],
  ],
  podSides: 12,
  seam: { r: 0.106, tube: 0.006, h: 0.19 },
} as const;

/** The hull's profile from height `h0` to `h1`, both among its points. */
const hullBetween = (h0: number, h1: number) =>
  ROCKET_PARTS.hull.filter(([, h]) => h >= h0 - 1e-9 && h <= h1 + 1e-9);

/**
 * An outline `[a, h]` pulled in by `by` on every side, for a leg's thicker
 * inner slab: each corner moves along the bisector of its two edges.
 */
function insetOutline(
  pts: readonly (readonly [number, number])[],
  by: number,
): [number, number][] {
  const area = pts.reduce((n, p, i) => {
    const q = pts[(i + 1) % pts.length] ?? p;
    return n + p[0] * q[1] - q[0] * p[1];
  }, 0);
  const side = area > 0 ? 1 : -1;
  return pts.map((p, i) => {
    const o = pts[(i + pts.length - 1) % pts.length] ?? p;
    const q = pts[(i + 1) % pts.length] ?? p;
    const normal = (u: readonly number[], v: readonly number[]) => {
      const [x, y] = [(v[0] ?? 0) - (u[0] ?? 0), (v[1] ?? 0) - (u[1] ?? 0)];
      const l = Math.hypot(x, y);
      return [(-y / l) * side, (x / l) * side] as const;
    };
    const [m, n] = [normal(o, p), normal(p, q)];
    const [x, y] = [m[0] + n[0], m[1] + n[1]];
    const k = (2 * by) / (x * x + y * y);
    return [p[0] + x * k, p[1] + y * k];
  });
}

/**
 * The moon rocket: the plinth, the red hull below and above the chequer,
 * the chequer field by field, cut out of the same hull, and the three legs
 * with their pods.
 */
const moonRocket: HeroRecipe = ({ k, kitAt, s }) => {
  const red = s.tinted(ROCKET_RED);
  const white = s.tinted(ROCKET_WHITE);
  const seam = s.tinted(ROCKET_SEAM);
  const P = ROCKET_PARTS;
  const R = ROCKET;
  k.cylinder(
    0,
    0,
    0,
    R.plinth,
    P.plinthR,
    P.plinthSides,
    s.tinted(ROCKET_PLINTH),
  );
  const sides = R.sectors * R.facets;
  k.lathe(0, 0, hullBetween(0, R.h0), sides, red);
  const band = (R.h1 - R.h0) / R.bands;
  for (let b = 0; b < R.bands; b++) {
    const profile = hullBetween(R.h0 + b * band, R.h0 + (b + 1) * band);
    for (let i = 0; i < R.sectors; i++)
      k.lathe(0, 0, profile, sides, (b + i) % 2 === 1 ? red : white, [
        i * R.facets,
        R.facets,
      ]);
  }
  k.lathe(0, 0, hullBetween(R.h1, Infinity), sides, red);
  for (let j = 0; j < 3; j++) {
    const leg = kitAt(yawed(ORIGIN, 0, 0, P.finTurn + (j * 2 * Math.PI) / 3));
    for (const [inset, half] of P.slabs)
      leg.extrude(insetOutline(P.fin, inset), -half, half, red);
    leg.lathe(P.podAt, 0, P.pod, P.podSides, red);
    leg.ring(
      P.podAt,
      0,
      P.seam.h,
      P.seam.r,
      P.seam.tube,
      4,
      P.podSides,
      seam,
      "up",
    );
  }
};

/**
 * The hammer head's true size, in metres (the screen prop's): `long`
 * along its long axis (`a`), `side` across it and up.
 */
export const HAMMER_HEAD = { long: 0.235, side: 0.14 } as const;

/** The hammer head's grey metal. */
const HAMMER_GREY: Rgb = [0.45, 0.45, 0.47];

/** The knotwork bands: a slightly darker grey. */
const KNOT_GREY: Rgb = [0.36, 0.36, 0.38];

/**
 * The runes' ink: a grey darker than `KNOT_GREY`, so the runes read as
 * cut into the metal rather than painted on it (2.6f C13).
 */
export const RUNE_INK: Rgb = [0.28, 0.28, 0.3];

/** The handle's dark brown leather. */
const LEATHER: Rgb = [0.21, 0.11, 0.065];

/** The strap: a lighter brown than the handle. */
const STRAP: Rgb = [0.36, 0.18, 0.09];

/** The handle's rings, collar and pommel: a bright steel. */
const HAMMER_STEEL: Rgb = [0.62, 0.62, 0.65];

/** The crack in the floor: near black. */
export const FLOOR_CRACK: Rgb = [0.15, 0.14, 0.14];

/** The dent under the head: a dark scorched grey. */
const FLOOR_DENT: Rgb = [0.28, 0.27, 0.26];

/**
 * The hammer's measures past its head, in metres and radians:
 * - `bevel`: the head's broad bevel;
 * - `bands`: the knotwork bands' centres along `a`, each `bandHalf` either
 *   side and `bandOut` proud of the head all round; the panel between them,
 *   less `margin` all round, holds the runes;
 * - `knots`: the darker knotwork laid into the bevels round both ends of
 *   the head: its length along an edge (half), its breadth and how far it
 *   stands proud;
 * - `handle`: the round handle's centre `(c, h)` in the sideways frame (`c`
 *   runs towards `-d`), its angle up from the floor, length, radius and
 *   `sides`;
 * - `sink`: how far inside the steel the leather starts and ends;
 * - `foot`, `pommel`: the steel collar where the handle leaves the head and
 *   the flared pommel on its end, rings `[metres along the handle, radius]`
 *   from its foot;
 * - `rings`: where along the handle (0 at its foot, 1 at its end) each thin
 *   steel ring sits, `ringLen` long and `ringOut` proud;
 * - `strap`: the loop of leather through the pommel, `[c, h]` from the
 *   pommel's end, `width` its thickness and `half` its half breadth;
 * - `dent`: the flat dark patch under the head, a disc of radius `r`
 *   and `sides` facets, `h` over the floor: the head covers its middle,
 *   so it shows as a scorched ring where the hammer struck;
 * - `crack`: the floor's eight flat cracks, `h` over the floor (well over
 *   the dent, so neither fights the other or the floor). Each heads out
 *   from `from`, under the head, as a chain of bars given by `steps`
 *   (`[length, half width]`): wide at the root and narrowing to a point.
 *   At each joint the next bar turns by that crack's `kinks` entry and
 *   starts `overlap` back inside the last, so the crack jags without a
 *   notch; the bars share one colour and one height, so where two overlap
 *   nothing shows. `to` is the reach of the first crack's third bar end
 *   from the centre, `grow` times `k % 3` more for crack `k`. `forks`
 *   names the cracks that fork: a fork leaves where the second bar
 *   starts, `forkAt` along it, turned `forkTurn` away (to alternate
 *   sides), and narrows over `forkSteps`.
 */
export const HAMMER = {
  bevel: 0.027,
  bands: [-0.06, 0.06],
  bandHalf: 0.004,
  bandOut: 0.002,
  margin: 0.015,
  knots: { half: 0.034, breadth: 0.024, out: 0.002 },
  handle: {
    c: 0.1,
    h: 0.283,
    angle: (55 * Math.PI) / 180,
    length: 0.35,
    r: 0.0185,
    sides: 10,
  },
  sink: 0.005,
  foot: [
    [0, 0.029],
    [0.045, 0.029],
    [0.055, 0.022],
  ],
  pommel: [
    [0.312, 0.0215],
    [0.33, 0.024],
    [0.375, 0.03],
    [0.392, 0.03],
    [0.398, 0.022],
  ],
  rings: [0.26, 0.38, 0.5, 0.62, 0.74, 0.86],
  ringLen: 0.006,
  ringOut: 0.003,
  strap: {
    loop: [
      [-0.005, -0.012],
      [0.028, -0.006],
      [0.052, -0.04],
      [0.056, -0.095],
      [0.04, -0.145],
      [0.014, -0.16],
      [-0.006, -0.135],
      [-0.008, -0.08],
      [-0.012, -0.03],
    ],
    width: 0.005,
    half: 0.009,
  },
  dent: { r: 0.2, sides: 12, h: 0.002 },
  crack: {
    from: 0.05,
    h: 0.0045,
    steps: [
      [0.09, 0.013],
      [0.07, 0.008],
      [0, 0.004],
      [0.025, 0.0018],
    ],
    to: 0.27,
    grow: 0.03,
    overlap: 0.004,
    kinks: [
      [0.3, -0.35, 0.2],
      [-0.3, 0.25, -0.3],
      [0.15, -0.4, 0.25],
      [-0.2, 0.35, -0.15],
      [0.35, -0.2, 0.3],
      [-0.25, 0.3, -0.25],
      [0.2, -0.3, 0.35],
      [-0.35, 0.2, -0.2],
    ],
    forks: [1, 4, 6],
    forkAt: 0.01,
    forkTurn: 0.55,
    forkSteps: [
      [0.05, 0.0035],
      [0.025, 0.0015],
    ],
  },
} as const;

/**
 * The thunder hammer: the broadly bevelled head with its two bands, its
 * runes and the knotwork round its ends, the round leather handle with its
 * steel rings, collar and pommel, the loop of the strap, and the crack in
 * the floor round the head.
 */
const thunderHammer: HeroRecipe = ({ k, kitAt, s }) => {
  const grey = s.tinted(HAMMER_GREY);
  const la = HAMMER_HEAD.long / 2;
  const ld = HAMMER_HEAD.side / 2;
  const top = HAMMER_HEAD.side;
  k.bevelBox(-la, la, -ld, ld, 0, top, HAMMER.bevel, grey);
  // Sideways: `(c, h)` with `c` towards -d, and the thickness along `a`.
  const side = kitAt(sideways(ORIGIN));
  const knot = s.tinted(KNOT_GREY);
  const o = HAMMER.bandOut;
  const b = HAMMER.bevel;
  const girth = (
    [
      [ld, b],
      [ld, top - b],
      [ld - b, top],
    ] as const
  ).map(([c, h]) => [c + (c === ld ? o : 0), h + (h === top ? o : 0)] as const);
  const round = [
    [ld - b, 0] as const,
    ...girth,
    ...[...girth].reverse().map(([c, h]) => [-c, h] as const),
    [b - ld, 0] as const,
  ];
  for (const a of HAMMER.bands)
    side.extrude(round, a - HAMMER.bandHalf, a + HAMMER.bandHalf, knot);
  // The knotwork in the bevels round both ends: along the top edge and down
  // the four upright ones.
  const Kn = HAMMER.knots;
  const thick = Kn.out + 0.004;
  const deep = (Kn.out - thick / 2) * Math.SQRT1_2;
  for (const sg of [-1, 1] as const) {
    k.extrude(
      tiltedBar(
        sg * (la - b / 2 + deep),
        top - b / 2 + deep,
        (-sg * Math.PI) / 4,
        Kn.breadth,
        thick,
      ),
      -Kn.half,
      Kn.half,
      knot,
    );
    for (const sd of [-1, 1] as const)
      kitAt(
        yawed(
          ORIGIN,
          sg * (la - b / 2 + deep),
          sd * (ld - b / 2 + deep),
          (-sg * sd * Math.PI) / 4,
        ),
      ).box(
        -Kn.breadth / 2,
        Kn.breadth / 2,
        -thick / 2,
        thick / 2,
        top / 2 - Kn.half,
        top / 2 + Kn.half,
        knot,
      );
  }
  // The runes: `HAMMER_RUNES` fitted into the panel between the bands,
  // on `+d` and, through a kit turned half round, on `-d`, so each band
  // reads left to right from its own side.
  const ra0 = HAMMER.bands[0] + HAMMER.bandHalf + HAMMER.margin;
  const ra1 = HAMMER.bands[1] - HAMMER.bandHalf - HAMMER.margin;
  const r = fit(HAMMER_RUNES, ra0, ra1, HAMMER.margin, top - HAMMER.margin);
  const rune = s.tinted(RUNE_INK);
  for (const kit of [k, kitAt(yawed(ORIGIN, 0, 0, Math.PI))])
    pixelPanel(kit, HAMMER_RUNES, r.left, r.top, r.px, ld + DECAL_LIFT, (ch) =>
      ch === "#" ? rune : null,
    );
  const H = HAMMER.handle;
  const dir = [Math.cos(H.angle), Math.sin(H.angle)] as const;
  // Round parts on the handle's axis, from rings `[metres from its foot, r]`.
  const turned = (
    rings: readonly (readonly [number, number])[],
    sf: Surface,
  ) => {
    k.loft(
      rings.map(([t, r]) =>
        Array.from({ length: H.sides }, (_, i): Spot => {
          const w = (2 * Math.PI * i) / H.sides;
          const [x, y] = [r * Math.sin(w), r * Math.cos(w)];
          const l = t - H.length / 2;
          return [
            x,
            -(H.c + dir[0] * l - dir[1] * y),
            H.h + dir[1] * l + dir[0] * y,
          ];
        }),
      ),
      sf,
    );
  };
  const steel = s.tinted(HAMMER_STEEL);
  // The leather starts and ends inside the steel, so no two ends share a
  // plane.
  turned(
    [
      [HAMMER.sink, H.r],
      [H.length - HAMMER.sink, H.r],
    ],
    s.tinted(LEATHER),
  );
  turned(HAMMER.foot, steel);
  turned(HAMMER.pommel, steel);
  for (const f of HAMMER.rings)
    turned(
      [-0.5, 0.5].map((x) => [
        f * H.length + x * HAMMER.ringLen,
        H.r + HAMMER.ringOut,
      ]),
      steel,
    );
  const St = HAMMER.strap;
  const end = HAMMER.pommel[3][0] - H.length / 2;
  const [pc, ph] = [H.c + dir[0] * end, H.h + dir[1] * end];
  St.loop.forEach((p, i) => {
    const q = St.loop[(i + 1) % St.loop.length] ?? p;
    const [dc, dh] = [q[0] - p[0], q[1] - p[1]];
    side.extrude(
      tiltedBar(
        pc + p[0] + dc / 2,
        ph + p[1] + dh / 2,
        Math.atan2(dh, dc),
        Math.hypot(dc, dh) + 0.002,
        St.width,
      ),
      -St.half,
      St.half,
      s.tinted(STRAP),
    );
  });
  const D = HAMMER.dent;
  k.cylinder(0, 0, 0, D.h, D.r, D.sides, s.tinted(FLOOR_DENT));
  const C = HAMMER.crack;
  const dark = s.tinted(FLOOR_CRACK);
  // A chain of bars from `start` along `f`, each turned by the next of
  // `turns` at its joint; returns the frame each bar was laid in.
  const chain = (
    f: Frame,
    start: number,
    steps: readonly (readonly [number, number])[],
    turns: readonly number[],
  ): Frame[] => {
    const frames: Frame[] = [];
    let at = f;
    let from = start;
    steps.forEach(([len, half], n) => {
      if (n > 0) at = yawed(at, from, 0, turns[n - 1] ?? 0);
      const a0 = n === 0 ? start : -C.overlap;
      const a1 = n === 0 ? start + len : len;
      kitAt(at).box(a0, a1, -half, half, 0, C.h, dark);
      frames.push(at);
      from = a1;
    });
    return frames;
  };
  const fixed = C.steps.reduce((sum, [len]) => sum + len, 0);
  for (let i = 0; i < 8; i++) {
    const theta = (i * Math.PI) / 4 + 0.2 * (((i * 7) % 3) - 1);
    const reach = C.to + C.grow * (i % 3);
    const steps = C.steps.map(([len, half], n) =>
      n === 2
        ? ([reach - C.from - fixed, half] as const)
        : ([len, half] as const),
    );
    const frames = chain(
      yawed(ORIGIN, 0, 0, theta),
      C.from,
      steps,
      C.kinks[i] ?? [],
    );
    const second = frames[1];
    if (second !== undefined && (C.forks as readonly number[]).includes(i)) {
      const side = i % 2 === 0 ? 1 : -1;
      chain(yawed(second, C.forkAt, 0, side * C.forkTurn), 0, C.forkSteps, [
        -side * 0.2,
      ]);
    }
  }
};

/** The exhibit kinds' recipes. */
export const EXHIBIT_RECIPES = {
  "stone-hand": stoneHand,
  "moon-rocket": moonRocket,
  "thunder-hammer": thunderHammer,
} satisfies Record<
  Extract<HeroKind, "stone-hand" | "moon-rocket" | "thunder-hammer">,
  HeroRecipe
>;
