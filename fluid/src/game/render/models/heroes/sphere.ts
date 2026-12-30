/**
 * The sphere ship (0.43.0): it stands on a hangar pad, its hatch on `+d`.
 *
 * A white ball 6.7 m across that sits low on four short legs, its belly
 * 0.6 m over the pad. A broad black band runs round it just under the
 * middle with a ring of round blue portholes in it, a black cap closes the
 * top with a thin seam under it. The hatch is a tall arch through the
 * band, open, its door folded down as a ramp to the floor. The maker's word
 * stands over the hatch in two lines, the first one huge, and again on the
 * far side. Each leg is a truss arm out of the belly under a long white
 * cover, with an upright post and a round foot at its end. Under the belly
 * hang a squat engine skirt with the landing light round it, which breathes,
 * and a wide dish.
 *
 * The hull is one stack of lathe bands, so its paint is the bands' own
 * colour and has no thickness. What lies on the ball lies in a tilted frame,
 * tangent to it: a frame's `along` and `inward` may lean, only its `h` is
 * always straight up. So a flat piece laid across `along` and `inward` is
 * exact, and one with a thickness is sheared along the hull a little, which
 * the thin pieces here do not show.
 */

import type { HeroKind } from "../../../world/types";
import type { Surface, V3 } from "../../geometry";
import { DECAL_LIFT, frameAt, type Frame } from "../../kit";
import type { Rgb } from "../../looks";
import {
  RECESS,
  discOutline,
  profileAlong,
  tiltedBar,
  yawed,
  type KitAt,
  type Surfaces,
} from "../common";
import { MARKS } from "../marks";
import type { HeroRecipe } from "./common";
import { textRows } from "./pixels";

/** The hull's radius and its middle's height, in metres: its top is the kind's own. */
export const HULL = { r: 3.35, h: 3.95 } as const;

/** The hull's facets round the upright axis. */
const HULL_SIDES = 32;

const HULL_WHITE: Rgb = [1, 1, 1];
/** The hull under the band, a shade greyer. */
const BELLY_GREY: Rgb = [0.74, 0.79, 0.8];
const BAND_BLACK: Rgb = [0.045, 0.055, 0.06];
const SEAM_GREY: Rgb = [0.4, 0.44, 0.46];
/** The hatch's frame, a shade off the hull so its arch shows. */
const FRAME_GREY: Rgb = [0.8, 0.82, 0.87];
/** The hatch's inner step. */
const STEP_LILAC: Rgb = [0.5, 0.5, 0.6];
/** The legs' and struts' painted steel. */
const LEG_BLUE: Rgb = [0.36, 0.46, 0.68];
/** The word's black, a tint of its own so a test can tell it from the band. */
export const MARK_BLACK: Rgb = [0.03, 0.03, 0.035];
const PORT_BLUE: Rgb = [0.03, 0.2, 0.68];
/** The landing light. */
const LANDING_TINT: Rgb = [0.7, 0.95, 1.0];

const rad = (degrees: number) => (degrees * Math.PI) / 180;

/** The hull's paint from the top down: each band's lower edge and its steps, in degrees. */
const PAINT = [
  { to: 47, steps: 3, tint: BAND_BLACK },
  { to: 42.8, steps: 1, tint: HULL_WHITE },
  { to: 41.2, steps: 1, tint: SEAM_GREY },
  { to: -8, steps: 5, tint: HULL_WHITE },
  { to: -38, steps: 3, tint: BAND_BLACK },
  { to: -70, steps: 2, tint: BELLY_GREY },
] as const;

const ORIGIN = frameAt([0, 0, 0], 0);

/** The point `[d, h]` of the hull's upright outline at latitude `lat`, `out` metres off it. */
const rim = (lat: number, out = 0): [d: number, h: number] => [
  (HULL.r + out) * Math.cos(lat),
  HULL.h + (HULL.r + out) * Math.sin(lat),
];

/** The frame that faces longitude `lon`, `lon` growing to the right seen from outside. */
const facing = (lon: number): Frame => yawed(ORIGIN, 0, 0, -lon);

/** `p + q * k`. */
const plus = (p: V3, q: V3, k: number): V3 => [
  p[0] + q[0] * k,
  p[1] + q[1] * k,
  p[2] + q[2] * k,
];

/**
 * The hull's tangent plane at `lon` and `lat`, `out` metres off it: its
 * middle, the unit vector to the right and the one up the hull, both seen
 * from outside.
 */
function tangent(
  lon: number,
  lat: number,
  out: number,
): { at: V3; right: V3; up: V3 } {
  const f = facing(lon);
  const [d, h] = rim(lat, out);
  const away = plus([0, 0, 0], f.inward, -Math.sin(lat));
  return {
    at: plus([0, h, 0], f.inward, d),
    right: f.along,
    up: [away[0], Math.cos(lat), away[2]],
  };
}

/** The painted ball: one lathe a band, from the bottom up. */
function hull(kitAt: KitAt, s: Surfaces): void {
  const k = kitAt(ORIGIN);
  let from = 90;
  for (const { to, steps, tint } of PAINT) {
    const profile = Array.from({ length: steps + 1 }, (_, i) => {
      const [r, h] = rim(rad(to + ((from - to) * i) / steps));
      return [Math.max(0, r), h] as const;
    });
    k.lathe(0, 0, profile, HULL_SIDES, s.tinted(tint));
    from = to;
  }
}

/** How long a flat tile may be and still lie on the ball, in metres. */
const TILE_LONGEST = 0.52;

/**
 * The word's two lines: the middle's latitude and a pixel's height in
 * radians of latitude, and its width in radians of longitude, which makes it
 * square at that latitude, and its longest tile in cells.
 */
export const LINES = [
  { lat: rad(24.6), px: 0.15 },
  { lat: rad(13), px: 0.076 },
].map(({ lat, px }) => ({
  lat,
  longest: Math.floor(TILE_LONGEST / px),
  step: px / HULL.r,
  turn: px / (HULL.r * Math.cos(lat)),
}));

/** How far the word stands off the hull's true sphere, in metres. */
const MARK_LIFT = DECAL_LIFT;

/**
 * How far a tile runs on under or over the next one of its letter, in
 * metres. Each tile touches the ball at its own middle, so where two meet
 * their ends stand up to 8 mm apart in height, and seen from below, along
 * the hull, such a step would bare a strip of hull several times as wide.
 */
const TILE_LAP = 0.02;

/** A flat piece of a picture, in cells from its top left corner. */
interface Tile {
  col: number;
  row: number;
  cols: number;
  high: number;
  /** 1 on each side where the picture goes on past the tile's whole side, else 0. */
  on: { left: number; right: number; up: number; down: number };
}

/**
 * A picture's lit cells (`#`) cut into tiles one cell wide or high and at
 * most `longest` cells long, the longest first.
 */
function tiles(rows: readonly string[], longest: number): Tile[] {
  const lit = (row: number, col: number) => rows[row]?.[col] === "#";
  const taken = new Set<string>();
  const out: Tile[] = [];
  const shapes = Array.from({ length: longest }, (_, i) => longest - i).flatMap(
    (n) => [
      { cols: n, high: 1 },
      { cols: 1, high: n },
    ],
  );
  /** Every cell of a block, as `[row, col]`. */
  const block = (row: number, col: number, high: number, cols: number) =>
    Array.from(
      { length: cols * high },
      (_, i) => [row + Math.floor(i / cols), col + (i % cols)] as const,
    );
  const goesOn = (...at: Parameters<typeof block>) =>
    block(...at).every(([r, c]) => lit(r, c)) ? 1 : 0;
  for (const { cols, high } of shapes)
    for (let row = 0; row + high <= rows.length; row++)
      for (let col = 0; col + cols <= (rows[0]?.length ?? 0); col++) {
        const cells = block(row, col, high, cols);
        if (!cells.every(([r, c]) => lit(r, c) && !taken.has(`${r},${c}`)))
          continue;
        for (const [r, c] of cells) taken.add(`${r},${c}`);
        const on = {
          left: goesOn(row, col - 1, high, 1),
          right: goesOn(row, col + cols, high, 1),
          up: goesOn(row - 1, col, 1, cols),
          down: goesOn(row + high, col, 1, cols),
        };
        out.push({ col, row, cols, high, on });
      }
  return out;
}

/**
 * The maker's word round longitude `lon`, in two lines cut from the one
 * approved string. Each tile is a four-sided lathe of no height, whose
 * corners sit on its frame's axes: with half the tile's two diagonals as
 * `along` and `inward` it is the flat rectangle between them, tangent to the
 * hull.
 */
function word(kitAt: KitAt, s: Surfaces, lon: number): void {
  const ink = s.tinted(MARK_BLACK);
  const rows = textRows(MARKS.capsuleWord);
  const cut = MARKS.capsuleWord.indexOf(" ") * 4;
  const lines = [
    rows.map((r) => r.slice(0, cut - 1)),
    rows.map((r) => r.slice(cut + 4)),
  ];
  LINES.forEach((line, i) => {
    const picture = lines[i] ?? [];
    const width = picture[0]?.length ?? 0;
    const px = line.step * HULL.r;
    const lap = TILE_LAP / px;
    for (const { col, row, cols, high, on } of tiles(picture, line.longest)) {
      // The tile's edges in cells, run on where its letter goes on.
      const [x0, x1] = [col - lap * on.left, col + cols + lap * on.right];
      const [y0, y1] = [row - lap * on.up, row + high + lap * on.down];
      const lat = line.lat + ((picture.length - y0 - y1) / 2) * line.step;
      const { at, right, up } = tangent(
        lon + ((x0 + x1 - width) / 2) * line.turn,
        lat,
        MARK_LIFT,
      );
      const across = plus(
        [0, 0, 0],
        right,
        ((x1 - x0) * line.turn * HULL.r * Math.cos(lat)) / 2,
      );
      const half = ((y1 - y0) * px) / 2;
      kitAt({
        origin: at,
        along: plus(across, up, half),
        inward: plus(across, up, -half),
      }).lathe(
        0,
        0,
        [
          [1, 0],
          [0, 0],
        ],
        4,
        ink,
      );
    }
  });
}

/** The portholes' longitudes: twelve places round the band, less the hatch's. */
export const PORTHOLES: readonly number[] = Array.from({ length: 11 }, (_, i) =>
  rad(30 * (i + 1)),
);

/** A porthole: its latitude, its glass's and its rim's radius, and its facets. */
const PORT = { lat: rad(-22.5), glass: 0.4, rim: 0.49, sides: 12 } as const;

/**
 * One porthole, tangent to the band: a white rim ring with a wall back into
 * the hull, the lit blue glass in it and a pale shine at its upper left.
 */
function porthole(kitAt: KitAt, s: Surfaces, lon: number): void {
  const white = s.tinted(HULL_WHITE);
  /** A kit in the porthole's plane, `out` metres off the hull, `h` 0 in it. */
  const plane = (out: number, across = 0, up = 0) => {
    const t = tangent(lon, PORT.lat, out);
    return kitAt({
      origin: plus(plus(t.at, t.right, across), t.up, up),
      along: t.right,
      inward: t.up,
    });
  };
  const disc = (out: number, r0: number, r1: number, face: Surface) => {
    plane(out).lathe(
      0,
      0,
      [
        [r0, 0],
        [r1, 0],
      ],
      PORT.sides,
      face,
    );
  };
  disc(0.025, PORT.glass, PORT.rim, white);
  plane(0.025).cylinder(0, 0, 0, 0.16, PORT.rim, PORT.sides, white, false);
  disc(0.012, 0, PORT.glass + 0.01, s.glow(PORT_BLUE));
  plane(0.022, -0.13, 0.15).lathe(
    0,
    0,
    [
      [0, 0],
      [0.1, 0],
    ],
    6,
    white,
  );
}

/**
 * The hatch: the opening's half width, the frame's and the inner step's
 * width, the latitudes of the sill and of the line the arch springs from,
 * and how far frame, step and the dark behind them stand off the hull.
 */
const HATCH = {
  half: 0.52,
  step: 0.1,
  frame: 0.2,
  sill: rad(-42),
  spring: rad(-6),
  out: { frame: 0.2, step: 0.1, dark: 0.03 },
} as const;

/**
 * A strip of the hull's outline from the sill to the spring line, between
 * `a0` and `a1`, from 0.3 m inside the hull to `out` off it.
 */
function jamb(
  kitAt: KitAt,
  a0: number,
  a1: number,
  out: number,
  face: Surface,
): void {
  const steps = 3;
  const lats = Array.from(
    { length: steps + 1 },
    (_, i) => HATCH.sill + ((HATCH.spring - HATCH.sill) * i) / steps,
  );
  // The arch stands level on the spring line's height on the hull itself.
  const top = rim(HATCH.spring)[1];
  profileAlong(
    kitAt,
    ORIGIN,
    [
      ...lats.slice(0, -1).map((lat) => rim(lat, out)),
      [rim(HATCH.spring, out)[0], top],
      [rim(HATCH.spring, -0.3)[0], top],
      rim(HATCH.sill, -0.3),
    ],
    a0,
    a1,
    face,
  );
}

/** The open hatch: a pale arch, a lilac step inside it and the dark behind. */
function hatch(kitAt: KitAt, s: Surfaces): void {
  const k = kitAt(ORIGIN);
  const { half, step, frame, out, spring } = HATCH;
  const h = rim(spring)[1];
  /** Half a ring over the spring line, from radius `r0` to `r1`. */
  const arch = (r0: number, r1: number, proud: number, face: Surface) => {
    const bow = (r: number) => discOutline(0, h, r, 16).slice(0, 9);
    k.extrude(
      [...bow(r1), ...bow(r0).reverse()],
      2.9,
      rim(spring, proud)[0],
      face,
    );
  };
  const rings = [
    [half + step, half + step + frame, out.frame, s.tinted(FRAME_GREY)],
    [half, half + step, out.step, s.tinted(STEP_LILAC)],
  ] as const;
  for (const [r0, r1, proud, face] of rings) {
    arch(r0, r1, proud, face);
    jamb(kitAt, r0, r1, proud, face);
    jamb(kitAt, -r1, -r0, proud, face);
  }
  const dark = s.tinted(RECESS);
  jamb(kitAt, -half, half, out.dark, dark);
  k.extrude(
    discOutline(0, h, half, 16).slice(0, 9),
    2.9,
    rim(spring, out.dark)[0],
    dark,
  );
}

/**
 * The ramp: its hinge, the depth of its far end, half its width, the
 * plate's thickness, the tread's inset and the number of tread bars.
 */
const RAMP = {
  d: 2.45,
  h: 1.66,
  end: 4.45,
  half: 0.72,
  thick: 0.11,
  inset: 0.12,
  bars: 7,
} as const;

/**
 * A straight square bar of `width` from `p` to `q` (each `[a, d, h]` in
 * `f`'s terms), at any slope and heading, a bar's width past both ends so
 * two that meet close the joint.
 */
function bar(
  kitAt: KitAt,
  f: Frame,
  p: readonly [number, number, number],
  q: readonly [number, number, number],
  width: number,
  face: Surface,
): void {
  const run = Math.hypot(q[0] - p[0], q[1] - p[1]);
  const rise = q[2] - p[2];
  kitAt(yawed(f, p[0], p[1], Math.atan2(q[1] - p[1], q[0] - p[0]))).extrude(
    tiltedBar(
      run / 2,
      (p[2] + q[2]) / 2,
      Math.atan2(rise, run),
      Math.hypot(run, rise) + width,
      width,
    ),
    -width / 2,
    width / 2,
    face,
  );
}

/**
 * The hatch's door, folded down: a white plate with a round end that rests
 * on the floor, a grey tread with dark bars, a low rail on both sides and
 * the two struts that hold it from inside the frame.
 */
function ramp(kitAt: KitAt, s: Surfaces): void {
  const { half, thick, inset } = RAMP;
  const run = RAMP.end - RAMP.d;
  const fall = RAMP.h - thick;
  const length = Math.hypot(run, fall);
  // The plate's own frame: `d` runs down it from the hinge, `h` stays upright.
  const k = kitAt({
    origin: plus([0, RAMP.h, 0], ORIGIN.inward, RAMP.d),
    along: ORIGIN.along,
    inward: plus([0, -fall / length, 0], ORIGIN.inward, run / length),
  });
  const white = s.tinted(HULL_WHITE);
  const tread = s.tinted(STEP_LILAC);
  const blue = s.tinted(LEG_BLUE);
  const turn = length - half;
  k.box(-half, half, 0, turn, -thick, 0, white);
  k.cylinder(0, turn, -thick, 0, half, 16, white);
  // The round end's disc lies a little lower, so the straight tread hides
  // its inner half and the two never share a plane.
  k.box(-half + inset, half - inset, 0, turn, 0, 0.012, tread);
  k.lathe(
    0,
    turn,
    [
      [half - inset, 0.008],
      [0, 0.008],
    ],
    16,
    tread,
  );
  for (let i = 0; i < RAMP.bars; i++) {
    const d = 0.18 + (i * (turn + 0.1)) / RAMP.bars;
    k.box(-half + inset, half - inset, d, d + 0.05, 0.012, 0.03, s.dark);
  }
  for (const side of [-1, 1] as const) {
    k.box(side * half, side * (half - inset), 0, turn, 0, 0.1, white);
    const a = side * (half - 0.03);
    bar(
      kitAt,
      ORIGIN,
      [a, 3.0, 2.75],
      [a, RAMP.d + (1.3 * run) / length, RAMP.h - (1.3 * fall) / length + 0.08],
      0.09,
      blue,
    );
  }
}

/** A leg: how far out its foot stands, its cover's height, half width and inner end. */
const LEG = { out: 4.2, cover: 1.26, half: 0.46, from: 2.1 } as const;

/**
 * One leg, in a frame that faces out along it: a truss arm from a block in
 * the belly to the post, a long white cover with a round end over it, and
 * the post with its piston and its round foot.
 */
function leg(kitAt: KitAt, s: Surfaces, lon: number): void {
  const f = facing(lon);
  const k = kitAt(f);
  const white = s.tinted(HULL_WHITE);
  const pale = s.tinted(BELLY_GREY);
  const blue = s.tinted(LEG_BLUE);
  const { out, cover, half, from } = LEG;

  // The cover: one section, straight along the arm and turned round its end.
  const section = [
    [half - 0.05, cover],
    [half, cover + 0.07],
    [half - 0.12, cover + 0.2],
  ] as const;
  k.extrude(
    [...section, ...[...section].reverse().map(([a, h]) => [-a, h] as const)],
    from,
    out,
    white,
  );
  k.lathe(0, out, [...section, [0, cover + 0.23]], 12, white);

  // The arm: a flat rail under the cover and a low one on each side, laced with diagonals.
  k.box(-0.26, 0.26, 1.5, 2.1, 0.86, cover, blue);
  k.box(-0.25, 0.25, 2.0, out, cover - 0.11, cover, blue);
  for (const a of [-0.2, 0.2]) {
    k.box(a - 0.05, a + 0.05, 2.0, out, 0.84, 0.93, blue);
    bar(kitAt, f, [a, 2.2, 0.9], [a, 2.95, 1.2], 0.06, blue);
    bar(kitAt, f, [a, 2.95, 1.2], [a, 3.8, 0.9], 0.06, blue);
  }

  // The post, its piston and its foot.
  k.lathe(
    0,
    out,
    [
      [0.14, 0.5],
      [0.29, 0.52],
      [0.24, cover],
    ],
    12,
    blue,
  );
  k.cylinder(0, out, 0.2, 0.5, 0.15, 10, s.metal, false);
  k.lathe(
    0,
    out,
    [
      [0.5, 0],
      [0.5, 0.05],
      [0.15, 0.24],
    ],
    12,
    pale,
  );
}

/** The engine skirt with the landing light round it, and the dish under it. */
function engine(kitAt: KitAt, s: Surfaces): void {
  const k = kitAt(ORIGIN);
  k.lathe(
    0,
    0,
    [
      [1.24, 0.5],
      [1.42, 0.98],
    ],
    24,
    s.metal,
  );
  k.lathe(
    0,
    0,
    [
      [1.36, 0.56],
      [1.4, 0.7],
      [1.31, 0.7],
    ],
    24,
    s.blink(LANDING_TINT, 0),
  );
  k.cylinder(0, 0, 0.36, 0.6, 0.6, 12, s.dark, false);
  k.lathe(
    0,
    0,
    [
      [0.7, 0.25],
      [1.1, 0.4],
      [0.5, 0.46],
    ],
    24,
    s.tinted(BELLY_GREY),
  );
}

/** The sphere ship. */
const sphereShip: HeroRecipe = ({ kitAt, s }) => {
  hull(kitAt, s);
  for (const lon of [0, Math.PI]) word(kitAt, s, lon);
  for (const lon of PORTHOLES) porthole(kitAt, s, lon);
  hatch(kitAt, s);
  ramp(kitAt, s);
  for (const lon of [45, 135, 225, 315]) leg(kitAt, s, rad(lon));
  engine(kitAt, s);
};

/** This file's recipes. */
export const SPHERE_RECIPES = {
  "sphere-ship": sphereShip,
} satisfies Record<Extract<HeroKind, "sphere-ship">, HeroRecipe>;
