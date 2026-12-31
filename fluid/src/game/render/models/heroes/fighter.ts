/**
 * The recruit's fighter (0.43.0): it lies flat on a hangar pad, its nose on
 * `+d`.
 *
 * From the front it is a bow tie: a round body, a wing on each side that
 * widens outwards like a slice of a ring and ends in a tall curved rim, and
 * a big engine at each of the four corners. A long narrow cockpit with a
 * canopy in two steps, the rear seat higher, reaches out far ahead of
 * everything. Dark gun tubes run along the body's four corners, black ball
 * turrets sit beside the cockpit, under its chin and at the back of each
 * rim. Each rim wears two stripes with a black band between them, which
 * ends in a black half round with a pale star, and black fields at its
 * corners. The four nozzles breathe blue. It stands on four feet under the
 * two lower engines, so a player walks between them under the belly and
 * under the nose (`HERO_SOLIDS` in `world/footprints.ts`).
 *
 * Every number here is in the ship's own terms, which are the proportions
 * that make it recognisable: `x` to the right and `y` up from the body's
 * axis, `z` towards the nose. `at` scales a point to the pad and stands it
 * on its feet. A rim's points are polar round the axis (`onRing`).
 */

import type { HeroKind } from "../../../world/types";
import { DECAL_LIFT, frameAt } from "../../kit";
import type { Rgb } from "../../looks";
import { sideways, strut, type KitAt, type Surfaces } from "../common";
import { facetTint, flatFace } from "../curios/common";
import type { P3 } from "../facets";
import { RIM_STAR } from "../marks";
import type { HeroRecipe } from "./common";
import { pixelPanel } from "./pixels";

const HULL: Rgb = [0.66, 0.7, 0.71];
const PALE: Rgb = [0.84, 0.88, 0.88];
const GREY: Rgb = [0.3, 0.32, 0.34];
const GUN: Rgb = [0.075, 0.08, 0.09];
/** The rims' fields, the balls and what lies in the dark. */
const BLACK: Rgb = [0.03, 0.03, 0.045];
const GRILLE: Rgb = [0.06, 0.07, 0.07];
const SLAT: Rgb = [0.17, 0.19, 0.19];
const GLASS: Rgb = [0.1, 0.16, 0.2];
/** The canopy's frame. */
const FRAME: Rgb = [0.8, 0.86, 0.88];
/** A rim's upper and lower stripe. */
export const STRIPES: readonly [Rgb, Rgb] = [
  [0.72, 0.26, 0.74],
  [0.27, 0.21, 0.78],
];
/** The thin ring round an engine's nose. */
const RING_RED: Rgb = [0.75, 0.16, 0.06];
export const STAR_INK: Rgb = [0.8, 0.88, 0.95];
/** The nozzles' light. */
export const ENGINE_BLUE: Rgb = [0.25, 0.45, 1.0];

/** The ship's own terms to metres, the height of its axis and its middle along `z`. */
const SHIP = { scale: 7.3 / 11.7, axis: 6.05, middle: 8.46 } as const;

const m = (n: number) => n * SHIP.scale;

/** A point of the ship as a recipe's `[a, d, h]`. */
const at = (x: number, y: number, z: number): P3 => [
  m(x),
  m(z - SHIP.middle),
  m(y + SHIP.axis),
];

const ORIGIN = frameAt([0, 0, 0], 0);
const rad = (degrees: number) => (degrees * Math.PI) / 180;

/** One section round `(x, y)` at `z`, `n` corners, one of them at the top. */
const circle = (
  x: number,
  y: number,
  z: number,
  r: number,
  n: number,
  tilt = 0,
): P3[] =>
  Array.from({ length: n }, (_, i) => {
    const w = (i / n + 0.25) * 2 * Math.PI;
    const up = r * Math.sin(w);
    return at(x + r * Math.cos(w), y + up, z + tilt * up);
  });

/** A point on side `s`, `r` off the axis and `w` degrees over the level. */
const onRing = (s: number, r: number, w: number, z: number): P3 =>
  at(s * r * Math.cos(rad(w)), r * Math.sin(rad(w)), z);

/** What the parts share: a kit at the origin, the recipe's kits and its surfaces. */
interface Draw {
  k: ReturnType<KitAt>;
  kitAt: KitAt;
  s: Surfaces;
}

/** A turret: a black ball with a pale strap round it. */
function ball({ k, s }: Draw, x: number, y: number, z: number, r: number) {
  const ring = (w: number, out = r) =>
    circle(x, y, z + out * Math.sin(rad(w)), out * Math.cos(rad(w)), 8);
  k.loft(
    [-75, -30, 30, 75].map((w) => ring(w)),
    s.tinted(BLACK),
  );
  k.loft(
    [circle(x, y, z - 0.09, r * 1.03, 8), circle(x, y, z + 0.09, r * 1.03, 8)],
    s.tinted(PALE),
  );
}

/** The body: a round drum that narrows towards the cockpit, its back in the dark. */
function body({ k, kitAt, s }: Draw): void {
  const n = 12;
  /** A section `w` wide each side, `t` high and `b` deep. */
  const drum = (z: number, w: number, t: number, b: number): P3[] =>
    Array.from({ length: n }, (_, i) => {
      const g = (i / n + 0.25) * 2 * Math.PI;
      const up = Math.sin(g);
      return at(w * Math.cos(g), up * (up > 0 ? t : b), z);
    });
  k.loft(
    [
      drum(4.2, 2.2, 2.25, 1.7),
      drum(5, 2.45, 2.45, 1.8),
      drum(8.2, 2.45, 2.45, 1.75),
      drum(9.7, 2.0, 2.05, 1.55),
      drum(11.6, 1.55, 0.5, 1.2),
    ],
    s.tinted(HULL),
  );
  k.loft(
    [circle(0, 0.3, 4.3, 1.3, 10), circle(0, 0.3, 3.7, 1.1, 10)],
    s.tinted(GREY),
  );
  // The back's raised spine with a row of dark vents on each side.
  k.loft(
    [4.5, 8.3].map((z) => [
      at(-0.95, 2.1, z),
      at(0.95, 2.1, z),
      at(0.75, 2.56, z),
      at(-0.75, 2.56, z),
    ]),
    s.tinted(PALE),
  );
  for (const side of [-1, 1])
    for (let i = 0; i < 5; i++) {
      const z = 4.9 + i * 0.66;
      const [x, y] = [side * 0.5, 2.56 + DECAL_LIFT * 1.7];
      flatFace(
        kitAt,
        [
          at(x - 0.1, y, z),
          at(x + 0.1, y, z),
          at(x + 0.1, y, z + 0.42),
          at(x - 0.1, y, z + 0.42),
        ],
        at(0, 0, z),
        facetTint(s, BLACK),
      );
    }
}

/** The cockpit: a flat tongue with a round tip, the canopy in two steps, two balls and the chin's. */
function cockpit(draw: Draw): void {
  const { k, kitAt, s } = draw;
  const half = [
    [1.7, 11.4],
    [1.55, 12.6],
    [1.25, 15],
    [1.05, 16.8],
    [0.8, 17.5],
    [0.4, 17.87],
  ] as const;
  const outline = [
    ...half,
    ...[...half].reverse().map(([x, z]) => [-x, z] as const),
  ];
  /** The tongue's outline at `y`, drawn in to `wide` of its width and `short` at both ends. */
  const layer = (y: number, wide: number, short: number) =>
    outline.map(([x, z]) =>
      at(x * wide, y, z > 17 ? z - short : z < 12 ? z + short : z),
    );
  k.loft([layer(-1.0, 0.72, 0.35), layer(-0.64, 0.97, 0.05)], s.tinted(GREY));
  k.loft(
    [layer(-0.66, 1, 0), layer(-0.42, 1, 0), layer(-0.28, 0.9, 0.15)],
    s.tinted(PALE),
  );
  // The dark plate before the canopy.
  flatFace(
    kitAt,
    [
      [0.62, 16.62],
      [0.55, 17.15],
      [0.25, 17.5],
      [-0.25, 17.5],
      [-0.55, 17.15],
      [-0.62, 16.62],
    ].map(([x = 0, z = 0]) => at(x, -0.28 + 1.7 * DECAL_LIFT, z)),
    at(0, -2, 17),
    facetTint(s, BLACK),
  );
  for (const side of [-1, 1])
    k.loft(
      [
        [1.6, -0.35, 11.9, 0.65],
        [2.05, -0.9, 10.9, 0.4],
      ].map(([x = 0, y = 0, z = 0, deep = 0]) => [
        at(side * x, y, z),
        at(side * x, y - deep, z),
        at(side * (x - 0.35), y - deep, z),
        at(side * (x - 0.35), y, z),
      ]),
      s.tinted(HULL),
    );

  /** A canopy's section at `z`: `w` wide each side at its foot, its top at `top`. */
  const arch = (z: number, w: number, top: number): P3[] => {
    const y = (f: number) => -0.4 + (top + 0.4) * f;
    return [
      at(w, y(0), z),
      at(w * 0.93, y(0.55), z),
      at(w * 0.55, y(0.94), z),
      at(-w * 0.55, y(0.94), z),
      at(-w * 0.93, y(0.55), z),
      at(-w, y(0), z),
    ];
  };
  const front = [
    arch(16.5, 0.55, -0.1),
    arch(15, 0.85, 0.55),
    arch(13.6, 1.1, 1.18),
    arch(12.9, 1.1, 1.12),
    arch(12.5, 0.98, 0.8),
  ];
  const rear = [
    arch(12.6, 0.8, 0.75),
    arch(11.4, 1.05, 1.3),
    arch(9.75, 1.3, 2.16),
  ];
  k.loft(front, s.tinted(GLASS));
  k.loft(rear, s.tinted(GLASS));
  const frame = s.tinted(FRAME);
  const bar = (p: P3 | undefined, q: P3 | undefined, width: number) => {
    if (p && q) strut(kitAt, ORIGIN, p, q, m(width), frame);
  };
  for (const j of [2, 3]) {
    for (let i = 0; i < 2; i++) {
      bar(front[i]?.[j], front[i + 1]?.[j], 0.13);
      bar(rear[i]?.[j], rear[i + 1]?.[j], 0.15);
    }
  }
  // The hoop over the front seat.
  for (let j = 0; j < 5; j++) bar(front[2]?.[j], front[2]?.[j + 1], 0.13);
  // The rear seat's headrest cover between the two, and the frame's long legs.
  k.loft(
    [
      [12.95, 0.24, 1.0, 1.3],
      [11.6, 0.32, 0.9, 1.56],
    ].map(([z = 0, w = 0, low = 0, high = 0]) => [
      at(w, low, z),
      at(-w, low, z),
      at(-w * 0.85, high, z),
      at(w * 0.85, high, z),
    ]),
    s.tinted(HULL),
  );
  for (const side of [-1, 1]) {
    bar(at(side * 1.62, -0.35, 11.75), at(side * 1.35, 1.95, 9.8), 0.24);
    ball(draw, side * 1.95, 0.62, 10.35, 0.62);
    k.loft(
      [
        circle(side * 1.95, 0.62, 10.05, 0.5, 8),
        circle(side * 2.1, 0.62, 8.0, 0.16, 8),
      ],
      s.tinted(HULL),
    );
  }
  ball(draw, 0, -1.55, 14.95, 0.6);
  k.loft(
    [circle(0, -1.38, 14.7, 0.42, 8), circle(0, -1.35, 12.8, 0.3, 8)],
    s.tinted(HULL),
  );
}

/** The four long dark guns along the body's corners, each with a heavy ribbed breech. */
function guns({ k, s }: Draw): void {
  for (const side of [-1, 1])
    for (const up of [-1, 1]) {
      const [x, y] = [side * 1.95, up * 1.9];
      k.loft(
        [
          circle(x, y, 9.8, 0.18, 8),
          circle(x, y, 9.35, 0.38, 8),
          circle(x, y, 4.3, 0.38, 8),
        ],
        s.tinted(GUN),
      );
      k.loft(
        [
          circle(x * 1.05, y * 1.05, 4.8, 0.38, 4),
          circle(x * 1.08, y * 1.08, 3.7, 0.6, 4),
          circle(x * 1.06, y * 1.06, 0.95, 0.54, 4),
        ],
        s.tinted(GUN),
      );
    }
}

/**
 * The angles a wing's skin turns at, in degrees: its edges, its black
 * corners' ends, the stripes' outer and inner edges.
 */
const TURNS = [-31, -20, -8, -2.6, 2.6, 8, 20, 31] as const;

/** How much of its angle a rim's corner keeps at the very back. */
const TAPER = 0.67;

/** A rim's outer skin and where it begins, bends and ends along `z`. */
const RIM = { r: 7.45, front: 5.35, bend: 2.6 } as const;

/** Where the front of a wing stands at `r`. */
const wingFront = (r: number) => 7.9 - ((r - 2.35) * (7.9 - 5.95)) / 4.55;

/** The black half round at the front of a rim: its middle, radius and how far out its face stands. */
const BADGE = { z: 4.62, r: 0.97, out: 7.52 } as const;

/** A wing on side `side` and the tall curved rim it ends in. */
function wing({ k, kitAt, s }: Draw, side: number): void {
  const lift = DECAL_LIFT / SHIP.scale;
  const inside = at(side * 4, 0, 3.5);
  /** A decal on one flat strip of the wing, between the angles `w0` and `w1`. */
  const strip = (
    [w0, w1]: readonly [number, number],
    [r0, z0]: readonly [number, number],
    [r1, z1]: readonly [number, number],
    tint: Rgb,
  ) => {
    flatFace(
      kitAt,
      [
        onRing(side, r0, w0, z0),
        onRing(side, r0, w1, z0),
        onRing(side, r1, w1, z1),
        onRing(side, r1, w0, z1),
      ],
      inside,
      facetTint(s, tint),
    );
  };

  // The slab from the body to the rim, one skin turned round the axis.
  k.loft(
    TURNS.map((w) =>
      (
        [
          [2.35, 7.9],
          [6.9, 5.95],
          [RIM.r, RIM.front],
          [RIM.r, RIM.bend],
          [2.35, 2.6],
        ] as const
      ).map(([r, z]) => onRing(side, r, w, z)),
    ),
    s.tinted(HULL),
  );
  // The rim's back, its corners drawn in.
  k.loft(
    TURNS.map((w) => {
      const behind = w * (Math.abs(w) < 10 ? 1 : TAPER);
      return [
        onRing(side, RIM.r, w, RIM.bend),
        onRing(side, 7.4, behind, 0),
        onRing(side, 6.6, behind, 0),
        onRing(side, 5.6, w, RIM.bend),
      ];
    }),
    s.tinted(HULL),
  );
  // Its black corners, each split from its inner front to its outer back, as
  // the skin under it is.
  for (const up of [-1, 1])
    flatFace(
      kitAt,
      [
        onRing(side, RIM.r + lift, up * 20, RIM.bend),
        onRing(side, RIM.r + lift, up * 31, RIM.bend),
        onRing(side, 7.4 + lift, up * 31 * TAPER, 0),
        onRing(side, 7.4 + lift, up * 20 * TAPER, 0),
      ],
      inside,
      facetTint(s, BLACK),
    );

  const pairs = TURNS.slice(1).map((w, i) => [TURNS[i] ?? w, w] as const);
  pairs.forEach((pair, i) => {
    // The rim: black corners, and the two stripes with black between them.
    const [low, high] = [i === 2, i === 4];
    const outer = i === 0 || i === pairs.length - 1;
    const tint = high ? STRIPES[0] : low ? STRIPES[1] : BLACK;
    if (outer || low || high || i === 3) {
      strip(
        pair,
        [RIM.r + lift, RIM.front - 0.06],
        [RIM.r + lift, RIM.bend],
        tint,
      );
      if (!outer)
        strip(pair, [RIM.r + lift, RIM.bend], [7.4 + lift, 0.08], tint);
    }
    // The front: a dark grille with pale slats, a dark seam at the body.
    const front = (r0: number, r1: number, out: number, ink: Rgb) => {
      strip(pair, [r0, wingFront(r0) + out], [r1, wingFront(r1) + out], ink);
    };
    if (outer) return;
    front(3.05, 5.95, lift * 1.2, GRILLE);
    for (let j = 0; j < 6; j++)
      front(3.2 + j * 0.47, 3.4 + j * 0.47, lift * 2.4, SLAT);
  });
  // A round port on each of the front's two pale arms.
  for (const w of [-25.5, 25.5]) {
    const [r, n] = [5.3, 8];
    flatFace(
      kitAt,
      Array.from({ length: n }, (_, i) => {
        const g = (i / n) * 2 * Math.PI;
        const out = r + 0.2 * Math.cos(g);
        return onRing(
          side,
          out,
          w + (0.2 * Math.sin(g) * 57.3) / r,
          wingFront(out) + lift * 2.4,
        );
      }),
      inside,
      facetTint(s, BLACK),
    );
  }

  // The black half round with the star, one flat plate let into the rim.
  const turn = sideways(ORIGIN);
  // In this frame `a` runs against the ship's `d` and `d` along its `a`.
  const flat = kitAt(
    side > 0
      ? turn
      : {
          origin: turn.origin,
          along: [-turn.along[0], -turn.along[1], -turn.along[2]],
          inward: [-turn.inward[0], -turn.inward[1], -turn.inward[2]],
        },
  );
  const mid = -side * m(BADGE.z - SHIP.middle);
  const high = m(SHIP.axis);
  flat.extrude(
    Array.from({ length: 12 }, (_, i) => {
      const g = ((i + 0.5) / 12) * 2 * Math.PI;
      return [
        mid + m(BADGE.r) * Math.cos(g),
        high + m(BADGE.r) * Math.sin(g),
      ] as const;
    }),
    m(6.8),
    m(BADGE.out),
    s.tinted(BLACK),
  );
  const px = (m(BADGE.r) * 1.72) / RIM_STAR.length;
  pixelPanel(
    flat,
    RIM_STAR,
    mid - (RIM_STAR.length / 2) * px,
    high + (RIM_STAR.length / 2) * px,
    px,
    m(BADGE.out) + DECAL_LIFT,
    (ch) => (ch === "#" ? s.tinted(STAR_INK) : null),
  );
}

/** The turret in its fairing at the back of a rim. */
function rimTurret(draw: Draw, side: number): void {
  const { k, s } = draw;
  k.loft(
    [
      circle(side * 7.1, 0, 2.2, 0.12, 8),
      circle(side * 7.1, 0, 1.3, 0.55, 8),
      circle(side * 7.05, 0, -0.2, 0.56, 8),
    ],
    s.tinted(PALE),
  );
  ball(draw, side * 7.02, 0, -0.4, 0.52);
}

/** An engine: how far out and up its middle stands, its radius and its facets. */
const ENGINE = { x: 4.36, y: 4.4, r: 1.25, n: 12 } as const;

/** One engine at the corner `side`, `up`, with the pylon that holds it. */
function engine({ k, kitAt, s }: Draw, side: number, up: number): void {
  const { r, n } = ENGINE;
  const [x, y] = [side * ENGINE.x, up * ENGINE.y];
  /** A section; its nose leans `lean` towards the body. */
  const ring = (z: number, radius: number, lean = 0, tilt = 0) =>
    circle(
      x - side * 0.2 * lean,
      y - up * 0.22 * lean,
      z,
      radius,
      n,
      tilt * up,
    );

  // The nose cone with its open mouth and the red ring, then the pale barrel.
  k.loft(
    [
      ring(9.62, 0.52, 1.2),
      ring(8.2, 0.8, 0.8),
      ring(7.4, 1.1, 0.2),
      ring(6.3, r),
      ring(4.9, r),
    ],
    s.tinted(HULL),
  );
  flatFace(
    kitAt,
    ring(9.62 + 1.7 * DECAL_LIFT, 0.4, 1.2),
    at(x, y, 0),
    facetTint(s, BLACK),
  );
  k.loft([ring(9.32, 0.61, 1.13), ring(9.2, 0.635, 1.1)], s.tinted(RING_RED));

  // The dark ribbed sleeve and the wide nozzle, a tilted pale rim round the light.
  const tilt = 0.18;
  k.loft(
    [ring(5.0, 1.21), ring(2.5, 1.21), ring(0.95, 1.02, 0, tilt)],
    s.tinted(GREY),
  );
  for (let i = 0; i < n; i++) {
    // Ribs on the sleeve's outer side only, where they are seen.
    const g = (i / n) * 2 * Math.PI;
    if (Math.cos(g) * side + Math.sin(g) * up < 0.2) continue;
    const [c, q] = [Math.cos(g), Math.sin(g)];
    k.loft(
      [4.85, 2.65].map((z) =>
        (
          [
            [1.1, -0.2],
            [1.25, -0.2],
            [1.25, 0.2],
            [1.1, 0.2],
          ] as const
        ).map(([out, w]) => at(x + out * c - w * q, y + out * q + w * c, z)),
      ),
      s.tinted(GUN),
    );
  }
  k.loft([ring(1.12, 1.07, 0, tilt), ring(0.9, 1.05, 0, tilt)], s.tinted(PALE));
  flatFace(
    kitAt,
    ring(0.9 - 1.7 * DECAL_LIFT, 0.9, 0, tilt),
    at(x, y, 4),
    s.blink(ENGINE_BLUE, up > 0 ? 0 : 1),
  );

  // Two round intakes, one to the side and one up
  // (the one that would look at the floor is left out).
  for (const upright of up > 0 ? [false, true] : [false]) {
    const rim = (radius: number, out: number): P3[] =>
      Array.from({ length: 8 }, (_, i) => {
        const g = ((i + 0.5) / 8) * 2 * Math.PI;
        const [z, w] = [
          7.6 + radius * Math.sin(g),
          radius * Math.cos(g),
        ] as const;
        return upright
          ? at(x + w, y + up * out, z)
          : at(x + side * out, y + w, z);
      });
    k.loft([rim(0.5, 0.7), rim(0.46, 1.2)], s.tinted(PALE));
    flatFace(
      kitAt,
      rim(0.34, 1.2 + 1.7 * DECAL_LIFT),
      at(x, y, 7.6),
      facetTint(s, BLACK),
    );
  }

  // The pylon from the wing's corner.
  const root = (radius: number, w: number, z: number) =>
    onRing(side, radius, up * w, z);
  k.loft(
    [
      [6.1, 5.4, 5.1, 5.6],
      [2.7, 2.7, 2.7, 2.7],
    ].map(([z0 = 0, z1 = 0, z2 = 0, z3 = 0]) => [
      root(4.7, 29, z0),
      root(7.2, 29, z1),
      root(6.6, 40, z2),
      root(5.3, 43, z3),
    ]),
    s.tinted(PALE),
  );

  // The lower engines carry the ship's feet.
  if (up > 0) return;
  for (const z of [3.1, 6.4]) {
    const pad = (h: number, half: number) => [
      at(x - half, h, z - half),
      at(x + half, h, z - half),
      at(x + half, h, z + half),
      at(x - half, h, z + half),
    ];
    k.loft([pad(-5.4, 0.25), pad(-5.96, 0.35)], s.tinted(GREY));
    k.loft([pad(-5.93, 0.6), pad(-SHIP.axis, 0.7)], s.tinted(GUN));
  }
}

/** This file's recipes. */
export const FIGHTER_RECIPES = {
  "recruit-fighter": ({ k, kitAt, s }) => {
    const draw: Draw = { k, kitAt, s };
    body(draw);
    cockpit(draw);
    guns(draw);
    for (const side of [-1, 1]) {
      wing(draw, side);
      rimTurret(draw, side);
      for (const up of [-1, 1]) engine(draw, side, up);
    }
  },
} satisfies Record<Extract<HeroKind, "recruit-fighter">, HeroRecipe>;
