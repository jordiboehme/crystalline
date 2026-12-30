/**
 * The living heroes' recipes: the mess table, the helper robot, the sleep
 * ring and the dome planters. What they share is the crew's life aboard:
 * clean white furniture and shells (the long mess table in its padded booth,
 * the robot's boxy body, the sleep pods, the planters' drums) and soft
 * lights set into them (the robot's pixel face, the pods' lit lids, the
 * grow lamps).
 *
 * Every recipe reads its sizes from `heroHalf` or, where a part is smaller
 * than the catalogue box (the mess table's top, the bird toy, a pod, a
 * dome), from its own numbers directly: the catalogue box is the outer
 * limit a recipe stays inside, not a size it must fill.
 *
 * The renderer draws no translucent surface, so glass is shown in two
 * ways: a lit pane that shines by itself reads as clear glass with a light
 * behind it (the sleep pods' lids), and an open strut lattice reads as a
 * clear dome because what is under it stays in view (the dome planters).
 * The drinking bird's glass is a plain pale tint, with its red liquid kept
 * outside every glass part so it never hides.
 *
 * Colours are the look's surfaces, or the named tints below for what no
 * palette carries: white furniture and shells, grey trim, glass, the red
 * liquid, the black hat, soil and plant greens, the lamps and screens.
 * Every look shows these heroes in the same colours on purpose: they are
 * recognised by them.
 */

import type { HeroKind } from "../../../world/types";
import { DECAL_LIFT, frameAt, type Frame, type Kit } from "../../kit";
import type { Rgb } from "../../looks";
import type { Surface } from "../../geometry";
import { LAYER } from "../../layers";
import {
  offset,
  profileAlong,
  sideways,
  strut,
  yawed,
  type KitAt,
  type Surfaces,
} from "../common";
import { ALUMINIUM, heroHalf, type HeroRecipe } from "./common";

/** The mess table, its bowls and the sleep pods' shells: a clean warm off-white. */
const TABLE_WHITE: Rgb = [0.9, 0.9, 0.88];

/** The mess table's foot: a soft gunmetal. */
const TRIM_GREY: Rgb = ALUMINIUM;

/** The drinking bird's red liquid, in its body bulb and the foot of its neck. */
const RED_LIQUID: Rgb = [0.75, 0.1, 0.1];

/** The drinking bird's top hat: black felt. */
const HAT_BLACK: Rgb = [0.05, 0.05, 0.05];

/** The drinking bird's stand, legs and pivot: bright chrome. */
const CHROME: Rgb = [0.75, 0.75, 0.77];

/** The booth's cushions: brown leather, a paler tone for what faces up, darker ones in the shade. */
const PAD_LIGHT: Rgb = [0.4, 0.27, 0.185];
const PAD_BROWN: Rgb = [0.31, 0.2, 0.135];
const PAD_BACK: Rgb = [0.27, 0.17, 0.115];
const PAD_DARK: Rgb = [0.2, 0.125, 0.085];

/** The booth's shell and the ribs between its cushions: a warm cream. */
const BOOTH_CREAM: Rgb = [0.86, 0.82, 0.71];

/** What is on the table: two cereals, a salad, berries, corn, a can and a bird's feather. */
const OATS: Rgb = [0.72, 0.55, 0.28];
const BRAN: Rgb = [0.36, 0.2, 0.1];
const SALAD: Rgb = [0.45, 0.62, 0.22];
const BERRIES: Rgb = [0.6, 0.08, 0.1];
const CORN: Rgb = [0.92, 0.72, 0.18];
const CAN_GREEN: Rgb = [0.1, 0.32, 0.2];
const FEATHER_BLUE: Rgb = [0.12, 0.45, 0.85];

/** The lit edges of the clear food boxes: a pale blue a little darker than the table. */
const BOX_EDGE: Rgb = [0.56, 0.7, 0.76];

/**
 * Plain clear glass: the drinking bird's neck and its water glass, one
 * pale tint.
 */
const GLASS_PALE: Rgb = [0.78, 0.88, 0.92];

/** The helper robot's body: a clean white plastic. */
const ROBOT_WHITE: Rgb = [0.9, 0.9, 0.88];

/** The helper robot's grey parts: its chassis, waist, hood, screen bezel and arms. */
const ROBOT_GREY: Rgb = [0.55, 0.56, 0.58];

/** The helper robot's screen behind the pixels, and its camera lens: near black. */
const SCREEN_BLACK: Rgb = [0.05, 0.05, 0.05];

/** The helper robot's face pixels, both expressions: a warm yellow line drawing. */
const FACE_GLOW: Rgb = [0.95, 0.85, 0.15];

/** A steady "all is well" light: the robot's antenna tip and the sleep ring's column ring. */
const SIGNAL_TINT: Rgb = [0.55, 0.9, 1.0];

/** A sleep pod's lid: pale blue glass lit softly from inside. */
const POD_GLOW: Rgb = [0.55, 0.75, 0.95];

/** A sleep pod's status light on its hub end, the one the chase runs round. */
const POD_LIGHT: Rgb = [0.45, 0.8, 1.0];

/** The dome planters' drums and base: a white hull with a touch of grey. */
const HULL_WHITE: Rgb = [0.8, 0.8, 0.82];

/** The dome planters' lattice struts: light grey aluminium. */
const STRUT_GREY: Rgb = [0.75, 0.75, 0.75];

/** The dome planters' soil and tree trunks. */
const SOIL_BROWN: Rgb = [0.35, 0.25, 0.15];

/** The dome planters' bright leaves: a rich mid green. */
const PLANT_GREEN: Rgb = [0.25, 0.45, 0.2];

/** The dome planters' deep leaves, the tree canopies: a darker green for depth. */
const LEAF_DARK: Rgb = [0.13, 0.33, 0.12];

/** A grow lamp's underside glow: the warm amber of a lamp that keeps a garden alive. */
const GROW_TINT: Rgb = [0.95, 0.7, 0.35];

/** The chamfer of this file's housings, in metres. */
const LIVING_BEVEL = 0.02;

/** How far a stadium's round ends stay under its top, in metres. */
const STADIUM_STEP = 0.004;

/**
 * A flat stadium (a box with a half round at each end, seen from above)
 * from `a0` to `a1` along `a`, `2 * r` deep about `dm`: the box runs
 * between the two end centres and a cylinder of radius `r` stands at each.
 * The cylinders stop `STADIUM_STEP` under the box's top, so their caps never
 * fight the box's top face where the two overlap; from outside the step is
 * too small to see. The mess table's top.
 */
function stadium(
  k: Kit,
  a0: number,
  a1: number,
  dm: number,
  r: number,
  h0: number,
  h1: number,
  sides: number,
  s: Surface,
  bevel = 0,
): void {
  const c0 = a0 + r;
  const c1 = a1 - r;
  k.bevelBox(c0, c1, dm - r, dm + r, h0, h1, bevel, s);
  for (const c of [c0, c1])
    k.cylinder(c, dm, h0, h1 - STADIUM_STEP, r, sides, s);
}

/** Where the drinking bird stands on the mess table, along `a` (at `d` 0). */
export const BIRD_A = 1.15;

/**
 * The booth round the mess table, in metres. Down each side stand
 * `pads` straight segments, `pitch` apart; at each end two more swing in
 * about the point `end` on the table's middle line, `step` radians each.
 * The depths are measured from that middle line outward: the `seat`
 * cushion, the `back` cushion, the cream `shell` behind it, its `rail` and
 * the `outer` cushions on the far side. `gap` is the cream rib that shows
 * between two cushions.
 */
export const BOOTH = {
  pads: 3,
  pitch: 0.97,
  end: 1.455,
  step: (24 * Math.PI) / 180,
  gap: 0.02,
  seat: { d0: 0.7, d1: 1.05, h0: 0.32, h1: 0.45 },
  back: { d0: 0.95, d1: 1.06, h0: 0.47, h1: 0.7 },
  shell: { d0: 1.05, d1: 1.22, h1: 0.72 },
  rail: { d0: 1.0, d1: 1.265, h0: 0.72, h1: 0.76 },
  roll: { d0: 1.02, d1: 1.245, h1: 0.85 },
  outer: { d1: 1.26, high: [0.4, 0.69], low: [0.07, 0.37] },
} as const;

/** A cushion's outline from `a0` to `a1` and `h0` to `h1`, its corners cut by `c`. */
const cushion = (
  a0: number,
  a1: number,
  h0: number,
  h1: number,
  c = 0.045,
): [number, number][] => [
  [a0 + c, h0],
  [a1 - c, h0],
  [a1, h0 + c],
  [a1, h1 - c],
  [a1 - c, h1],
  [a0 + c, h1],
  [a0, h1 - c],
  [a0, h0 + c],
];

/**
 * One segment's cushions in its frame `f`, whose `inward` looks away from
 * the table: the seat, the back, the roll on the rail and two on the far
 * side. `half` gives half the segment's width at a depth, so a corner
 * segment's cushions narrow towards the table and never meet the next
 * one's.
 */
function boothPads(
  kitAt: KitAt,
  f: Frame,
  s: Surfaces,
  half: (d: number) => number,
): void {
  const { seat, back, shell, rail, roll, outer } = BOOTH;
  const plain = (c: Rgb) => s.tinted(c, LAYER.decal);
  const k = kitAt(f);
  const wide = (d: number) => half(d) - BOOTH.gap;
  const w = wide(seat.d0);
  profileAlong(
    kitAt,
    f,
    [
      [seat.d1, seat.h0],
      [seat.d0 + 0.03, seat.h0],
      [seat.d0, seat.h0 + 0.04],
      [seat.d0, seat.h1 - 0.04],
      [seat.d0 + 0.04, seat.h1],
      [seat.d1, seat.h1],
    ],
    -w,
    w,
    plain(PAD_BROWN),
  );
  const b = wide(back.d0);
  k.extrude(
    cushion(-b, b, back.h0, back.h1),
    back.d0,
    back.d1,
    plain(PAD_BACK),
  );
  const r = wide(roll.d0);
  profileAlong(
    kitAt,
    f,
    [
      [roll.d1, rail.h1 - 0.005],
      [roll.d0, rail.h1 - 0.005],
      [roll.d0, rail.h1 + 0.045],
      [roll.d0 + 0.05, roll.h1],
      [roll.d1 - 0.05, roll.h1],
      [roll.d1, rail.h1 + 0.045],
    ],
    -r,
    r,
    plain(PAD_LIGHT),
  );
  const o = wide(shell.d1);
  for (const [[h0, h1], tint] of [
    [outer.high, PAD_BROWN],
    [outer.low, PAD_DARK],
  ] as const)
    k.extrude(cushion(-o, o, h0, h1), shell.d1 - 0.01, outer.d1, plain(tint));
}

/** The booth: both long sides and the four corners that swing in round the table's ends. */
function booth(kitAt: KitAt, s: Surfaces): void {
  const f = frameAt([0, 0, 0], 0);
  const cream = s.tinted(BOOTH_CREAM, LAYER.decal);
  const { shell, rail, seat } = BOOTH;
  // The cream shell of a run of segments, `drop` lower than the next one's
  // so that no two tops share a plane where they overlap.
  const frame = (k: Kit, half: number, foot: number, drop: number) => {
    k.box(-half, half, shell.d0, shell.d1, 0, shell.h1 - drop, cream);
    k.box(-half, half, rail.d0, rail.d1, rail.h0 - drop, rail.h1 - drop, cream);
    k.box(
      -foot,
      foot,
      0.8,
      shell.d0 + 0.02,
      0.06,
      seat.h0 + 0.01 - drop,
      cream,
    );
  };
  for (const side of [0, Math.PI]) {
    const long = yawed(f, 0, 0, side);
    const run = (BOOTH.pads * BOOTH.pitch) / 2;
    frame(kitAt(long), run, run - 0.01, 0);
    for (let i = 0; i < BOOTH.pads; i++)
      boothPads(
        kitAt,
        offset(long, (i - (BOOTH.pads - 1) / 2) * BOOTH.pitch, 0),
        s,
        () => BOOTH.pitch / 2,
      );
    for (const end of [-1, 1] as const)
      for (const i of [0, 1]) {
        const corner = yawed(
          long,
          end * BOOTH.end,
          0,
          -end * (i + 0.5) * BOOTH.step,
        );
        const half = (d: number) => d * Math.tan(BOOTH.step / 2);
        frame(kitAt(corner), half(rail.d1), half(0.8), i === 0 ? 0.012 : 0.024);
        boothPads(kitAt, corner, s, half);
      }
  }
}

/**
 * A drinking bird at `a`, `d` on the table, facing its glass of water along
 * `d` (`face` 1 or -1): a chrome stand with two legs and a pivot, a red
 * body bulb, a neck red at its foot and clear above, a clear head with a
 * beak, a black top hat and a blue feather behind.
 */
function drinkingBird(
  kitAt: KitAt,
  s: Surfaces,
  a: number,
  d: number,
  face: 1 | -1,
  sides: number,
): void {
  const k = kitAt(offset(frameAt([0, 0, 0], 0), a, d));
  const glass = s.tinted(GLASS_PALE);
  const chrome = s.tinted(CHROME);
  k.cylinder(0, 0, 0.76, 0.77, 0.045, sides, chrome);
  for (const da of [-0.03, 0.03])
    k.box(da - 0.004, da + 0.004, -0.004, 0.004, 0.77, 0.93, chrome);
  k.cylinderAlong(-0.039, 0.039, 0, 0.93, 0.006, 5, chrome);
  k.lathe(
    0,
    0,
    [
      [0, 0.79],
      [0.022, 0.797],
      [0.032, 0.815],
      [0.03, 0.835],
      [0.012, 0.852],
      [0.01, 0.9],
      [0, 0.9],
    ],
    sides,
    s.tinted(RED_LIQUID),
  );
  k.lathe(
    0,
    0,
    [
      [0.01, 0.9],
      [0.01, 1.02],
    ],
    6,
    glass,
  );
  k.lathe(
    0,
    0,
    [
      [0, 1.015],
      [0.018, 1.022],
      [0.025, 1.038],
      [0.018, 1.054],
      [0, 1.062],
    ],
    sides - 2,
    s.tinted(RED_LIQUID),
  );
  k.box(-0.007, 0.007, face * 0.02, face * 0.055, 1.032, 1.042, s.dark);
  k.lathe(
    0,
    0,
    [
      [0, 1.058],
      [0.038, 1.058],
      [0.038, 1.064],
      [0.021, 1.064],
      [0.022, 1.1],
      [0, 1.1],
    ],
    sides,
    s.tinted(HAT_BLACK),
  );
  // The feather, standing out behind the neck.
  profileAlong(
    kitAt,
    offset(frameAt([0, 0, 0], 0), a, d),
    [
      [face * -0.008, 0.905],
      [face * -0.05, 0.95],
      [face * -0.075, 1.03],
      [face * -0.035, 1.0],
      [face * -0.008, 0.93],
    ],
    -0.006,
    0.006,
    s.tinted(FEATHER_BLUE, LAYER.decal),
  );
  k.cylinder(0, face * 0.1, 0.76, 0.84, 0.03, sides, glass);
}

/**
 * A tall clear food box standing on the table: food up to `fill`, and over
 * it only the box's four edges and its rim, open, so it reads as clear.
 */
function foodBox(
  kitAt: KitAt,
  s: Surfaces,
  [a, d]: readonly [number, number],
  r: number,
  fill: number,
  top: number,
  food: Rgb,
): void {
  const f = offset(frameAt([0, 0, 0], 0), a, d);
  const k = kitAt(f);
  const glass = s.tinted(BOX_EDGE, LAYER.decal);
  const h = 0.76;
  k.box(
    -r + 0.004,
    r - 0.004,
    -r + 0.004,
    r - 0.004,
    h,
    h + fill,
    s.tinted(food),
  );
  for (const x of [-r, r])
    for (const y of [-r, r])
      k.box(x - 0.004, x + 0.004, y - 0.004, y + 0.004, h, h + top, glass);
  kitAt(yawed(f, 0, 0, Math.PI / 4)).ring(
    0,
    0,
    h + top,
    r * Math.SQRT2,
    0.011,
    4,
    4,
    glass,
    "up",
  );
}

/** An open bowl or a deep plate on the table, filled to its shoulder with `food`. */
function dish(
  k: Kit,
  s: Surfaces,
  a: number,
  d: number,
  r: number,
  high: number,
  food: Rgb,
): void {
  const h = 0.76;
  k.lathe(
    a,
    d,
    [
      [0, h],
      [r * 0.55, h],
      [r, h + high],
      [r * 0.9, h + high],
      [r * 0.8, h + high * 0.7],
    ],
    9,
    s.tinted(TABLE_WHITE, LAYER.decal),
  );
  k.lathe(
    a,
    d,
    [
      [r * 0.82, h + high * 0.68],
      [r * 0.45, h + high * 0.95],
      [0, h + high * 1.05],
    ],
    7,
    s.tinted(food, LAYER.decal),
  );
}

/**
 * The mess table: a long thick white top with rounded ends on one white
 * spine, and a padded booth wrapped round it (`booth`), brown leather
 * cushions in a cream shell, open at both ends. Past the catalogue's
 * surface the table is laid: tall clear boxes of cereal, bowls, fruit,
 * drink cans and two drinking birds, the first at `BIRD_A`. The surface
 * itself (`a` -2.1 to 0.9, `d` -0.4 to 0.4, at 0.76) lies on the top's flat
 * face, left bare for the curios. The bank is steady: nothing blinks.
 */
const messTable: HeroRecipe = ({ k, kitAt, s }) => {
  const white = s.tinted(TABLE_WHITE);
  const plain = (c: Rgb) => s.tinted(c, LAYER.decal);

  // The thick top with rounded ends, its spine and its foot.
  stadium(k, -2.38, 2.38, 0, 0.48, 0.66, 0.76, 16, white, LIVING_BEVEL);
  k.box(-1.5, 1.5, -0.16, 0.16, 0.05, 0.67, white);
  k.box(-1.65, 1.65, -0.3, 0.3, 0, 0.05, s.tinted(TRIM_GREY));

  booth(kitAt, s);

  drinkingBird(kitAt, s, BIRD_A, 0, 1, 9);
  drinkingBird(kitAt, s, 1.83, 0.2, -1, 7);

  for (const [at, r, fill, top, food] of [
    [[1.36, 0.27], 0.06, 0.16, 0.3, OATS],
    [[1.42, -0.24], 0.065, 0.21, 0.27, BRAN],
    [[2.08, -0.02], 0.06, 0.13, 0.31, OATS],
    [[-2.21, 0.13], 0.055, 0.17, 0.28, OATS],
    [[-2.21, -0.14], 0.055, 0.1, 0.2, BRAN],
  ] as const)
    foodBox(kitAt, s, at, r, fill, top, food);

  dish(k, s, 1.66, -0.06, 0.13, 0.1, SALAD);
  dish(k, s, 1.72, -0.33, 0.08, 0.05, BERRIES);
  dish(k, s, 1.6, 0.32, 0.085, 0.055, CORN);
  // Two drink cans and a mug.
  for (const [a, d, tint] of [
    [1.38, 0.03, RED_LIQUID],
    [1.98, -0.24, CAN_GREEN],
  ] as const) {
    k.cylinder(a, d, 0.76, 0.875, 0.032, 8, plain(tint));
    k.cylinder(a, d, 0.875, 0.885, 0.027, 8, s.metal);
  }
  k.cylinder(2.18, 0.2, 0.76, 0.85, 0.04, 8, plain(TABLE_WHITE));
};

/**
 * The helper robot: a boxy white body with a grey hood on a grey waist and
 * chassis, riding two dark tank treads on road wheels. Its front carries a
 * square screen in a grey bezel, near black behind block pixels, with a
 * small dark camera lens beside it. Two short grey arms reach forward from
 * its sides to small grippers, and a thin antenna on the hood ends in a
 * steady signal tip at the catalogue's top.
 *
 * The screen shows one of two yellow faces at a time, both filling its
 * middle: face A (groups 0 to 3) two square eyes and a wide smile, face B
 * (groups 4 to 7) two closed eyes and a small round mouth. Their pixels
 * interleave so that no quad of one overlaps a quad of the other. The
 * bank is swap: the faces alternate, one always dim.
 */
const helperRobot: HeroRecipe = ({ k, kitAt, s, variant, kind }) => {
  const { d0, d1 } = heroHalf(kind, variant);
  const white = s.tinted(ROBOT_WHITE);
  const grey = s.tinted(ROBOT_GREY);
  const black = s.tinted(SCREEN_BLACK);

  // Two treads, nearly full depth, on three road wheels each.
  for (const [a0, a1] of [
    [-0.58, -0.36],
    [0.36, 0.58],
  ] as const) {
    k.bevelBox(a0, a1, d0 + 0.08, d1 - 0.08, 0, 0.28, 0.04, s.dark);
    for (const d of [-0.38, 0, 0.38])
      k.cylinderAlong(a0 - 0.01, a1 + 0.01, d, 0.14, 0.1, 8, s.metal);
  }

  // The chassis, the waist, the white body and its grey hood.
  k.bevelBox(-0.4, 0.4, -0.5, 0.5, 0.2, 0.34, LIVING_BEVEL, grey);
  k.bevelBox(-0.32, 0.32, -0.36, 0.38, 0.34, 0.5, LIVING_BEVEL, grey);
  k.bevelBox(-0.42, 0.42, -0.42, 0.46, 0.5, 1.42, 0.03, white);
  k.bevelBox(-0.44, 0.44, -0.44, 0.48, 1.42, 1.5, LIVING_BEVEL, grey);

  // The square screen: a grey bezel, the black glass on it.
  k.box(-0.3, 0.3, 0.46, 0.48, 0.78, 1.36, grey);
  k.box(-0.26, 0.26, 0.48, 0.49, 0.82, 1.32, black);

  // The camera lens beside the screen, looking out of the front. In the
  // sideways frame `a'` runs along `-d` and `d'` along `a`.
  kitAt(sideways(frameAt([0, 0, 0], 0))).cylinderAlong(
    -0.5,
    -0.46,
    0.35,
    1.26,
    0.035,
    8,
    black,
  );

  // Two short arms: a shoulder out of each side, a forearm reaching
  // forward and a two-finger gripper.
  for (const side of [-1, 1] as const) {
    const span = (x: number, y: number) =>
      [Math.min(side * x, side * y), Math.max(side * x, side * y)] as const;
    const [s0, s1] = span(0.42, 0.55);
    k.box(s0, s1, -0.06, 0.06, 0.8, 0.9, grey);
    const [f0, f1] = span(0.47, 0.55);
    k.box(f0, f1, 0.06, 0.34, 0.81, 0.89, grey);
    k.box(f0, f1, 0.34, 0.42, 0.87, 0.9, s.dark);
    k.box(f0, f1, 0.34, 0.42, 0.8, 0.83, s.dark);
  }

  // A thin antenna on the hood, with a steady signal tip.
  k.cylinder(0.3, -0.3, 1.5, 1.58, 0.008, 6, s.dark);
  k.box(0.28, 0.32, -0.32, -0.28, 1.58, 1.6, s.signal(SIGNAL_TINT));

  const screen = 0.49 + DECAL_LIFT;
  const pixel = (a0: number, a1: number, h0: number, h1: number, g: number) => {
    k.panel(a0, a1, screen, h0, h1, s.blink(FACE_GLOW, g));
  };
  // Face A (groups 0-3): two square eyes, a smile's bottom and its corners.
  pixel(-0.15, -0.07, 1.14, 1.22, 0);
  pixel(0.07, 0.15, 1.14, 1.22, 1);
  pixel(-0.1, 0.1, 0.92, 0.96, 2);
  pixel(-0.15, -0.1, 0.96, 1.0, 3);
  pixel(0.1, 0.15, 0.96, 1.0, 3);
  // Face B (groups 4-7): two closed eyes under A's, a small round mouth
  // between A's smile and B's eyes.
  pixel(-0.16, -0.06, 1.08, 1.11, 4);
  pixel(0.06, 0.16, 1.08, 1.11, 5);
  pixel(-0.04, 0.04, 1.01, 1.06, 6);
};

/** How far a pod's shell reaches from the ring's centre, and how wide it is. */
const POD = { start: 0.6, end: 2.0, half: 0.38, top: 0.42 } as const;

/**
 * One sleep pod, number `pod` (0 to 5), built into the ring's frame `f`:
 * the frame yawed `pod` sixths of a turn, the pod lying outward along its
 * `d`, so its outward heading in `f` is `(-sin, cos)` of `pod * 60`
 * degrees in `(a, d)`. A white shell with a rounded outer end, a soft blue lit lid
 * with a domed outer end over it, and the status light (blink group
 * `pod`) on the shell's top at the hub end. Exported so a test can build a
 * single pod and check its lid lies over its own shell.
 */
export function sleepPod(
  kitAt: KitAt,
  f: Frame,
  s: Surfaces,
  pod: number,
): void {
  const white = s.tinted(TABLE_WHITE);
  const lid = s.signal(POD_GLOW);
  const fp = yawed(f, 0, 0, (pod * Math.PI) / 3);
  const kp = kitAt(fp);
  // The shell, its rounded outer end.
  kp.bevelBox(-POD.half, POD.half, POD.start, POD.end, 0, POD.top, 0.04, white);
  kp.cylinder(0, POD.end, 0, POD.top - 0.001, POD.half, 12, white);
  // The lid along the pod: in the sideways frame `a'` runs along `-d`,
  // so the pod's `d` from 0.88 to `POD.end` is `a'` from `-POD.end` to
  // -0.88. The lid's lower half sinks into the shell.
  kitAt(sideways(fp)).cylinderAlong(-POD.end, -0.88, 0, POD.top, 0.28, 10, lid);
  kp.lathe(
    0,
    POD.end,
    [
      [0, POD.top - 0.1],
      [0.28, POD.top],
      [0.2, POD.top + 0.2],
      [0, POD.top + 0.28],
    ],
    10,
    lid,
  );
  // The status light on the shell's top at the hub end.
  kp.box(
    -0.06,
    0.06,
    0.76,
    0.84,
    POD.top,
    POD.top + 0.05,
    s.blink(POD_LIGHT, pod),
  );
}

/**
 * The sleep ring: six white pods lying like the petals of a flower round a
 * round white hub. The hub is a low drum with a rounded shoulder and a
 * white column up to the catalogue's top, banded in grey, with a steady
 * signal ring near its head. Each pod is a white shell with a rounded
 * outer end, under a long lid with a domed outer end; the lid is a soft
 * blue pane lit from inside (the renderer has no clear glass, so a lit pane
 * is how a clear lid with a light under it reads). One status light sits
 * on each pod's hub end. The bank is chase: the six status lights run
 * round the ring one at a time, in pod order; the lids glow steadily.
 */
const sleepRing: HeroRecipe = ({ k, kitAt, s }) => {
  const f = frameAt([0, 0, 0], 0);
  const white = s.tinted(TABLE_WHITE);

  // The hub: a drum with a rounded shoulder, a banded column and a ring.
  k.lathe(
    0,
    0,
    [
      [0, 0],
      [0.72, 0],
      [0.72, 0.4],
      [0.62, 0.52],
      [0.3, 0.56],
      [0, 0.56],
    ],
    16,
    white,
  );
  k.cylinder(0, 0, 0.56, 1.4, 0.16, 10, white);
  for (const h of [0.7, 1.12]) k.cylinder(0, 0, h, h + 0.04, 0.17, 10, s.metal);
  k.ring(0, 0, 1.3, 0.17, 0.02, 4, 16, s.signal(SIGNAL_TINT), "up");

  // Six pods, each yawed a further 60 degrees, lying radially outward.
  for (let pod = 0; pod < 6; pod++) sleepPod(kitAt, f, s, pod);
};

/** The planters' dome: its sphere's radius, the drum top it sits on and the lattice's strut width. */
const DOME = { r: 0.7255, base: 0.42, strut: 0.025 } as const;

/** A dome's local `a` positions for `count` domes, 1.6 m apart, centred on 0. */
function domePositions(count: number): number[] {
  const spacing = 1.6;
  return Array.from(
    { length: count },
    (_, i) => (i - (count - 1) / 2) * spacing,
  );
}

/**
 * The top of a one-frequency geodesic sphere, the icosahedron's own: an
 * apex, an upper ring of five and a lower ring of five turned a fifth of a
 * half turn, on a sphere of radius `DOME.r` whose lower ring stands on the
 * drum at `DOME.base`. Returns the struts from the apex to the upper ring,
 * round the upper ring and in a zigzag down to the lower ring; the lower
 * ring itself is the drum's collar. Pure in the dome's centre `a`.
 */
function domeStruts(
  a: number,
): [readonly [number, number, number], readonly [number, number, number]][] {
  const lift = DOME.r / Math.sqrt(5);
  const across = (2 * DOME.r) / Math.sqrt(5);
  const centre = DOME.base + lift;
  const apex = [a, 0, centre + DOME.r] as const;
  const ring = (i: number, turn: number, h: number) =>
    [
      a + across * Math.cos(((2 * i + turn) * Math.PI) / 5),
      across * Math.sin(((2 * i + turn) * Math.PI) / 5),
      h,
    ] as const;
  const out: [
    readonly [number, number, number],
    readonly [number, number, number],
  ][] = [];
  for (let i = 0; i < 5; i++) {
    const up = ring(i, 0, centre + lift);
    out.push([apex, up]);
    out.push([up, ring(i + 1, 0, centre + lift)]);
    out.push([up, ring(i, 1, DOME.base)]);
    out.push([up, ring(i - 1, 1, DOME.base)]);
  }
  return out;
}

/** The height of a dome's apex: `DOME.base` plus the icosahedron's cap height. */
const DOME_APEX = DOME.base + DOME.r / Math.sqrt(5) + DOME.r;

/**
 * The dome planters: a low white base the whole length of the footprint
 * carrying two (variant 0) or three (variant 1) gardens 1.6 m apart along
 * `a`. Each garden is a white drum with a grey collar and a soil bed,
 * planted with a small tree and a ring of dense shrubs in two greens,
 * under an open geodesic lattice of light grey struts (the icosahedron's
 * cap: twenty struts meeting at a white apex hub). The renderer has no
 * clear glass, so the dome is left unglazed: its openness is what reads
 * as clear, and the garden stays in view. From each apex hub a rod hangs
 * a grow lamp over the tree whose underside glows warm amber. The bank is
 * breathe: each lamp is its dome's own group, so the lamps glow out of
 * step with each other.
 */
const domePlanters: HeroRecipe = ({ k, kitAt, s, variant, kind }) => {
  const { hw } = heroHalf(kind, variant);
  const f = frameAt([0, 0, 0], 0);
  const hull = s.tinted(HULL_WHITE);
  const struts = s.tinted(STRUT_GREY);
  const soil = s.tinted(SOIL_BROWN);
  const green = s.tinted(PLANT_GREEN);
  const deep = s.tinted(LEAF_DARK);

  // The long low base.
  k.bevelBox(-(hw - 0.05), hw - 0.05, -0.55, 0.55, 0, 0.1, LIVING_BEVEL, hull);

  domePositions(variant === 0 ? 2 : 3).forEach((a, i) => {
    // The drum, its collar and the soil bed, which also caps the collar
    // (the drum and collar are open tubes: their ends are never seen).
    k.cylinder(a, 0, 0.1, 0.36, 0.68, 10, hull, false);
    k.cylinder(a, 0, 0.36, DOME.base, 0.7, 10, s.metal, false);
    k.cylinder(a, 0, DOME.base, DOME.base + 0.02, 0.7, 10, soil);

    // The garden: a small tree in the middle, dense shrubs round it.
    const bed = DOME.base + 0.02;
    k.cylinder(a, 0, bed, bed + 0.36, 0.03, 5, soil, false);
    k.lathe(
      a,
      0,
      [
        [0, bed + 0.26],
        [0.28, bed + 0.36],
        [0.3, bed + 0.5],
        [0.18, bed + 0.64],
        [0, bed + 0.68],
      ],
      6,
      deep,
    );
    for (let j = 0; j < 5; j++) {
      const t = ((2 * j + 1) * Math.PI) / 5;
      const [sa, sd] = [a + 0.4 * Math.cos(t), 0.4 * Math.sin(t)];
      const tall = j % 2 === 0 ? 0.34 : 0.26;
      k.lathe(
        sa,
        sd,
        [
          [0, bed],
          [0.2, bed + 0.08],
          [0.16, bed + tall * 0.75],
          [0, bed + tall],
        ],
        5,
        j % 2 === 0 ? green : deep,
      );
    }

    // The open lattice and its apex hub.
    for (const [p, q] of domeStruts(a))
      strut(kitAt, f, p, q, DOME.strut, struts);
    k.cylinder(a, 0, DOME_APEX - 0.04, 1.5, 0.045, 6, hull);

    // The grow lamp hanging from the hub: a rod, a housing and its glow.
    k.cylinder(a, 0, 1.2, DOME_APEX - 0.04, 0.012, 6, s.metal, false);
    k.box(a - 0.1, a + 0.1, -0.1, 0.1, 1.2, 1.25, s.dark);
    k.box(a - 0.08, a + 0.08, -0.08, 0.08, 1.18, 1.2, s.blink(GROW_TINT, i));
  });
};

/** The living kinds' recipes. */
export const LIVING_RECIPES = {
  "mess-table": messTable,
  "helper-robot": helperRobot,
  "sleep-ring": sleepRing,
  "dome-planters": domePlanters,
} satisfies Record<
  Extract<
    HeroKind,
    "mess-table" | "helper-robot" | "sleep-ring" | "dome-planters"
  >,
  HeroRecipe
>;
