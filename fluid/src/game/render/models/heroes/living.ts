/**
 * The living heroes' recipes: the mess table, the helper robot, the sleep
 * ring and the dome planters. What they share is the crew's life aboard:
 * clean white furniture and shells (the long mess table in its padded booth,
 * the robot's hung body, the sleep pods, the planters' drums) and soft
 * lights set into them (the robot's round face, the
 * console between the pods, the grow lamps).
 *
 * Every recipe reads its sizes from `heroHalf` or, where a part is smaller
 * than the catalogue box (the mess table's top, the bird toy, a pod, a
 * dome), from its own numbers directly: the catalogue box is the outer
 * limit a recipe stays inside, not a size it must fill.
 *
 * The renderer draws no translucent surface, so clear glass is shown by
 * its edges alone, and reads as clear because what is behind it stays in
 * view: the rims of the sleep pods' open lids, the edges of the mess
 * table's food boxes, the lattice of the dome planters.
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
  discOutline,
  offset,
  profileAlong,
  strut,
  tiltedBar,
  yawed,
  type KitAt,
  type Surfaces,
} from "../common";
import { ALUMINIUM, heroHalf, type HeroRecipe } from "./common";
import { quadFace } from "../facets";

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

/** The helper robot's body: a worn white, and the paler and darker tones of its other boxes. */
const ROBOT_WHITE: Rgb = [0.82, 0.82, 0.79];
const ROBOT_PALE: Rgb = [0.7, 0.71, 0.69];
const ROBOT_SHADE: Rgb = [0.56, 0.57, 0.56];

/** The helper robot's grey boxes, and the dark grey of its head, hood and cables. */
const ROBOT_GREY: Rgb = [0.42, 0.44, 0.46];
const ROBOT_DEEP: Rgb = [0.2, 0.21, 0.23];

/** The helper robot's lens, the rim and the eyes of its face: near black. */
const SCREEN_BLACK: Rgb = [0.03, 0.03, 0.035];

/** The helper robot's screen behind the face: a pale blue, kept under the bloom. */
const SCREEN_BLUE: Rgb = [0.3, 0.47, 0.56];

/** The helper robot's round face: a warm yellow, kept under the bloom. */
const FACE_GLOW: Rgb = [0.64, 0.4, 0.06];

/** The cold spot in the helper robot's lens, and its two lamps. */
const LENS_BLUE: Rgb = [0.5, 0.72, 0.85];
const LAMP_COLD: Rgb = [0.6, 0.75, 0.82];

/** The helper robot's print, its orange tab, the notes stuck on it, its mug and the rust under its vents. */
const MARK_INK: Rgb = [0.08, 0.08, 0.09];
const MARK_ORANGE: Rgb = [0.85, 0.32, 0.08];
const NOTE_YELLOW: Rgb = [0.88, 0.76, 0.32];
const MUG_ORANGE: Rgb = [0.72, 0.3, 0.1];
const RUST_STREAK: Rgb = [0.3, 0.22, 0.12];

/** The sleep pods and their hub: a warm cream, and its tones on slopes, in the shade and on the foot below. */
const POD_CREAM: Rgb = [0.9, 0.88, 0.82];
const POD_LIP: Rgb = [0.8, 0.78, 0.72];
const POD_SHADE: Rgb = [0.4, 0.385, 0.35];
const POD_FOOT: Rgb = [0.56, 0.54, 0.5];

/** The sleep pods' quilted pads and pillows. */
const PAD_WHITE: Rgb = [0.72, 0.76, 0.8];
const PILLOW: Rgb = [0.92, 0.92, 0.92];

/** An open lid's rim, a cool grey that stands out from white walls, and the finer line on its bubble. */
const LID_EDGE: Rgb = [0.3, 0.36, 0.42];
const LID_GLINT: Rgb = [0.62, 0.74, 0.8];

/** The sleep ring's console: its lit pane, its red readout and the sign's red and blue. */
const CONSOLE_PANE: Rgb = [0.48, 0.58, 0.6];
const READOUT_RED: Rgb = [0.5, 0.1, 0.05];
const SIGN_RED: Rgb = [0.6, 0.1, 0.1];
const SIGN_BLUE: Rgb = [0.1, 0.22, 0.42];

/** A sleep pod's status light at its outer end and the console's, the ones the chase runs round. */
const POD_LIGHT: Rgb = [0.45, 0.8, 1.0];

/** The dome planters' drums and base: a white hull with a touch of grey. */
const HULL_WHITE: Rgb = [0.8, 0.8, 0.82];

/** The shaded parts of their dishes. */
const HULL_SHADE: Rgb = [0.6, 0.61, 0.63];

/** Their gardens' grass and paths, and the lightest leaves. */
const GRASS_GREEN: Rgb = [0.2, 0.3, 0.12];
const PATH_GREY: Rgb = [0.5, 0.47, 0.41];
const LEAF_LIGHT: Rgb = [0.38, 0.52, 0.2];

/** The little machines between the domes, one colour each, and their feet. */
const HELPER_PAINT: readonly Rgb[] = [
  [0.8, 0.42, 0.13],
  [0.42, 0.62, 0.46],
];
const HELPER_FOOT: Rgb = [0.5, 0.15, 0.1];

/** The dome planters' lattice struts: light grey aluminium. */
const STRUT_GREY: Rgb = [0.75, 0.75, 0.75];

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
 * The helper robot's measures, in metres. `skin` is how far each box of
 * its front stands out along `d`. The screen is a third larger against the
 * body than the original's, so that the face carries across a room.
 */
export const HELPER = {
  skin: { body: 0.3, side: 0.26, plate: 0.33, hood: 0.35, visor: 0.42 },
  screen: { a0: -0.45, a1: -0.12, h0: 1.135, h1: 1.335 },
  /** The face: its middle on the screen, its radius and its dark rim's. */
  face: { a: -0.285, h: 1.235, r: 0.083, rim: 0.09 },
  /** The smile's middle line: its radius about the face's middle, half its thickness and its ends in degrees. */
  smile: { r: 0.054, half: 0.0055, cuts: [196, 235, 305, 344] },
  /** The straight mouth. */
  straight: { half: 0.023, h0: -0.029, h1: -0.019 },
  lens: { a: -0.133, h: 1.49 },
} as const;

/** A flat band of `n` steps along a circle about `(a, h)`, from `t0` to `t1` degrees. */
function arcBand(
  a: number,
  h: number,
  r0: number,
  r1: number,
  t0: number,
  t1: number,
  n: number,
): [number, number][] {
  const at = (r: number, i: number): [number, number] => {
    const t = ((t0 + ((t1 - t0) * i) / n) * Math.PI) / 180;
    return [a + r * Math.cos(t), h + r * Math.sin(t)];
  };
  const steps = Array.from({ length: n + 1 }, (_, i) => i);
  return [
    ...steps.map((i) => at(r1, i)),
    ...steps.reverse().map((i) => at(r0, i)),
  ];
}

/**
 * The helper robot's screen: a pale blue picture in a deep hood, on it a
 * round yellow face with a dark rim and two tall eyes. It has two mouths, a
 * smile and a straight one, and shows one at a time: each is a piece of the
 * face's own yellow that the swap bank dims to a dark line while it is
 * shown, and that melts into the face while it is not. The straight mouth
 * is group 0, the smile groups 4 to 6.
 */
function helperFace(k: Kit, s: Surfaces, front: number): void {
  const { screen, face, smile, straight } = HELPER;
  const dark = s.tinted(SCREEN_BLACK, LAYER.decal);
  const at = (i: number) => front + i * DECAL_LIFT;
  k.panel(
    screen.a0,
    screen.a1,
    at(1),
    screen.h0,
    screen.h1,
    s.signal(SCREEN_BLUE),
  );
  k.extrude(discOutline(face.a, face.h, face.rim, 24), front, at(2), dark);
  k.extrude(
    discOutline(face.a, face.h, face.r, 24),
    at(1),
    at(3),
    s.signal(FACE_GLOW),
  );
  for (const side of [-1, 1])
    k.extrude(
      discOutline(0, 0, 1, 10).map(
        ([x, y]) =>
          [
            face.a + side * 0.025 + x * 0.0095,
            face.h + 0.024 + y * 0.021,
          ] as const,
      ),
      at(2),
      at(4),
      dark,
    );
  k.extrude(
    [
      [face.a - straight.half, face.h + straight.h0],
      [face.a + straight.half, face.h + straight.h0],
      [face.a + straight.half, face.h + straight.h1],
      [face.a - straight.half, face.h + straight.h1],
    ],
    at(2),
    at(4),
    s.blink(FACE_GLOW, 0),
  );
  for (const i of [0, 1, 2] as const)
    k.extrude(
      arcBand(
        face.a,
        face.h,
        smile.r - smile.half,
        smile.r + smile.half,
        smile.cuts[i] ?? 0,
        smile.cuts[i + 1] ?? 0,
        i === 1 ? 5 : 3,
      ),
      at(2),
      at(4),
      s.blink(FACE_GLOW, 4 + i),
    );
}

/** The helper robot's printed marks: dark dashes, corner triangles and notes, no words. */
function helperMarks(k: Kit, s: Surfaces): void {
  const ink = s.tinted(MARK_INK, LAYER.decal);
  const paper = s.tinted(NOTE_YELLOW, LAYER.decal);
  const { skin } = HELPER;
  const on = skin.body + DECAL_LIFT;
  const bar = (a0: number, a1: number, h0: number, h1: number, c = ink) => {
    k.panel(a0, a1, on, h0, h1, c);
  };
  // Two short lines of print at the top, a bolder one with an orange tab.
  bar(-0.02, 0.155, 1.665, 1.68);
  bar(-0.02, 0.13, 1.638, 1.65);
  bar(0.0, 0.018, 1.42, 1.462, s.tinted(MARK_ORANGE, LAYER.decal));
  bar(0.026, 0.215, 1.432, 1.462);
  bar(0.026, 0.215, 1.417, 1.425);
  // Two corner triangles.
  for (const [h0, h1] of [
    [1.685, 1.635],
    [1.03, 1.08],
  ] as const)
    k.extrude(
      [
        [0.27, h0],
        [0.215, h0],
        [0.27, h1],
      ],
      skin.body - 0.01,
      on,
      ink,
    );
  // The framed plate low on the front.
  bar(0.03, 0.145, 1.15, 1.27);
  k.panel(
    0.04,
    0.135,
    on + DECAL_LIFT,
    1.162,
    1.248,
    s.tinted(ROBOT_WHITE, LAYER.decal),
  );
  // Two yellow notes, the lower one written on by hand.
  for (const [a, h, turn, w, high] of [
    [-0.025, 1.305, 0.08, 0.085, 0.1],
    [0.07, 1.35, -0.05, 0.11, 0.075],
  ] as const)
    k.extrude(
      tiltedBar(a, h, turn, w, high),
      skin.body - 0.01,
      on + (a < 0 ? DECAL_LIFT : 0),
      paper,
    );
  for (const [h, w] of [
    [1.332, 0.055],
    [1.307, 0.045],
    [1.281, 0.06],
  ] as const)
    k.panel(-0.052, -0.052 + w, on + 2 * DECAL_LIFT, h, h + 0.011, ink);
}

/**
 * The helper robot: a worn white box of a body, hung on the front of a
 * grey service column that runs from a floor plate up past it, as the
 * original's hangs from its rail. Its front is a stack of boxes that stand
 * out by different depths: the wide body, a lower box at its left with the
 * hooded screen (`helperFace`), and a plate with one round black lens that
 * has a cold spot of light in it. A bright lamp shines down on the body
 * from the grey head over it and another stands under it. At its right hang
 * a grey vent box and a loop of cables, at its left a shelf with a mug.
 * The bank is swap: the face changes its mouth.
 */
const helperRobot: HeroRecipe = ({ k, kitAt, s, variant, kind }) => {
  const { top } = heroHalf(kind, variant);
  const f = frameAt([0, 0, 0], 0);
  const plain = (c: Rgb) => s.tinted(c, LAYER.decal);
  const white = plain(ROBOT_WHITE);
  const pale = plain(ROBOT_PALE);
  const shadow = plain(ROBOT_SHADE);
  const grey = plain(ROBOT_GREY);
  const deep = plain(ROBOT_DEEP);
  const black = plain(SCREEN_BLACK);
  const { skin, screen, lens } = HELPER;

  // The floor plate and the column: a back wall behind the whole robot,
  // the lower post with its two handles, the neck and the grey head.
  k.bevelBox(-0.44, 0.46, -0.4, 0.36, 0, 0.05, LIVING_BEVEL, deep);
  k.box(-0.1, 0.22, -0.3, -0.08, 0.04, top - 0.1, grey);
  k.bevelBox(-0.14, 0.18, -0.12, 0.14, 0.04, 0.92, LIVING_BEVEL, pale);
  for (const a of [-0.055, 0.045]) {
    k.box(a, a + 0.05, 0.13, 0.15, 0.52, 0.86, deep);
    k.box(a + 0.012, a + 0.038, 0.14, 0.18, 0.56, 0.8, white);
  }
  k.box(-0.14, 0.18, 0.12, 0.15, 0.3, 0.32, deep);
  k.box(-0.11, 0.23, -0.1, 0.12, 1.68, 1.9, pale);
  for (const a of [-0.03, 0.06, 0.15])
    k.box(a - 0.004, a + 0.004, 0.11, 0.13, 1.7, 1.86, deep);
  k.bevelBox(-0.13, 0.26, -0.2, 0.27, 1.85, 1.99, LIVING_BEVEL, deep);
  k.bevelBox(-0.12, 0.25, -0.19, 0.24, 1.99, 2.08, LIVING_BEVEL, grey);
  k.bevelBox(-0.06, 0.19, -0.28, 0.12, 2.07, top, LIVING_BEVEL, deep);

  // The column's back: a cable run up the middle and rows of vents.
  k.box(0.035, 0.085, -0.34, -0.29, 0.04, 1.98, deep);
  for (let i = 0; i < 6; i++)
    for (const a of [-0.075, 0.11])
      k.box(a, a + 0.085, -0.312, -0.29, 1.3 + i * 0.09, 1.34 + i * 0.09, deep);
  for (const h of [0.35, 0.95, 1.95])
    k.box(-0.11, 0.23, -0.352, -0.28, h, h + 0.05, pale);

  // The two lamps: one down from the head, one under the body.
  k.box(-0.04, 0.17, 0.14, 0.25, 1.815, 1.86, s.signal(LAMP_COLD));
  k.box(-0.07, 0.15, 0.13, 0.24, 0.93, 0.975, s.signal(LAMP_COLD));
  k.box(-0.09, 0.17, 0.0, 0.22, 0.97, 1.01, deep);

  // The body, its left box with the stepped shoulder and the box under it.
  k.bevelBox(-0.25, 0.3, -0.12, skin.body, 0.995, 1.71, 0.025, white);
  k.bevelBox(-0.455, -0.24, -0.1, skin.side, 1.1, 1.61, 0.025, pale);
  k.box(-0.44, -0.27, skin.side - 0.01, skin.side + 0.012, 1.47, 1.575, white);
  k.box(-0.425, -0.235, -0.06, skin.side - 0.03, 0.9, 1.11, shadow);
  // The dark joints between them.
  k.box(-0.258, -0.246, 0.1, skin.side + 0.02, 1.4, 1.605, deep);

  // The lens on its raised plate.
  k.extrude(
    [
      [-0.21, 1.4],
      [-0.055, 1.4],
      [-0.055, 1.7],
      [-0.08, 1.725],
      [-0.185, 1.725],
      [-0.21, 1.7],
    ],
    skin.body - 0.05,
    skin.plate,
    pale,
  );
  for (const [r, d0, d1, c] of [
    [0.066, skin.plate - 0.01, skin.plate + 0.015, white],
    [0.05, skin.plate, skin.plate + 0.035, black],
    [0.017, skin.plate + 0.02, skin.plate + 0.045, s.signal(LENS_BLUE)],
  ] as const)
    k.extrude(discOutline(lens.a, lens.h, r, 16), d0, d1, c);

  // The hood round the screen: a block, a dark visor over it and cheeks.
  const { a0, a1, h0, h1 } = screen;
  k.bevelBox(
    a0 - 0.035,
    a1 + 0.035,
    0.18,
    skin.hood,
    h0 - 0.05,
    h1 + 0.03,
    0.015,
    white,
  );
  k.box(a0 - 0.045, a1 + 0.045, 0.2, skin.visor, h1 + 0.02, h1 + 0.045, deep);
  for (const a of [a0 - 0.045, a1 + 0.03])
    profileAlong(
      kitAt,
      f,
      [
        [0.2, h1 + 0.022],
        [skin.visor - 0.004, h1 + 0.022],
        [skin.hood, h1 - 0.1],
        [0.2, h1 - 0.1],
      ],
      a,
      a + 0.015,
      deep,
    );
  helperFace(k, s, skin.hood);
  helperMarks(k, s);

  // The shelf at the left with a mug on it.
  k.box(-0.595, -0.44, 0.06, 0.21, 1.145, 1.16, pale);
  k.lathe(
    -0.53,
    0.135,
    [
      [0, 1.16],
      [0.046, 1.16],
      [0.05, 1.275],
      [0.043, 1.275],
      [0.04, 1.25],
      [0, 1.25],
    ],
    10,
    plain(MUG_ORANGE),
  );
  k.lathe(
    -0.53,
    0.135,
    [
      [0.044, 1.172],
      [0.053, 1.172],
      [0.054, 1.19],
      [0.044, 1.19],
    ],
    10,
    black,
  );

  // The right side: a narrow box on the body, the grey vent box high up,
  // a pale one under it and the cables that loop from it to the post.
  k.bevelBox(0.29, 0.37, -0.02, 0.22, 1.33, 1.64, 0.012, pale);
  k.bevelBox(0.29, 0.585, -0.24, 0.16, 1.6, 2.0, LIVING_BEVEL, grey);
  k.bevelBox(0.32, 0.57, -0.22, 0.1, 1.99, 2.08, LIVING_BEVEL, pale);
  k.box(0.35, 0.565, -0.22, 0.08, 1.22, 1.61, pale);
  k.box(0.2, 0.4, -0.225, -0.14, 1.3, 1.95, deep);

  for (const a of [0.335, 0.4, 0.465, 0.53])
    k.panel(a - 0.018, a + 0.018, 0.16 + DECAL_LIFT, 1.86, 1.96, black);
  // Rust has run down from the vents.
  for (const [a, low] of [
    [0.33, 1.76],
    [0.4, 1.69],
    [0.47, 1.78],
    [0.535, 1.72],
  ] as const)
    k.panel(
      a - 0.005,
      a + 0.005,
      0.16 + DECAL_LIFT,
      low,
      1.855,
      plain(RUST_STREAK),
    );
  for (const [x, d, low] of [
    [0.42, 0.1, 0.78],
    [0.47, 0.06, 0.86],
    [0.52, 0.1, 0.7],
  ] as const) {
    const line = [
      [x, d, 1.62],
      [x, d + 0.03, 1.1],
      [x - 0.04, d + 0.01, low + 0.08],
      [x - 0.14, d - 0.02, low],
      [0.17, 0.02, low + 0.03],
    ] as const;
    line.slice(1).forEach((q, i) => {
      const p = line[i];
      if (p) strut(kitAt, f, p, q, 0.03, deep);
    });
  }
};

/**
 * The sleep ring's measures, in metres. A pod's depths run outward from
 * the ring's middle: its `shell`, the `foot` it stands on, set back all
 * round, and its `bed`, an oval opening `w` by `l` (half sizes) about
 * `at`, whose rim leans down towards the feet by `lean` (rise per metre).
 * The `lid` is the opening's own oval swung up about its end at the hub by
 * `lift` radians.
 */
export const POD = {
  count: 7,
  turn: Math.PI / 4,
  shell: { d0: 0.7, d1: 2.44, half: 0.36, h0: 0.28, h1: 0.56 },
  foot: { d1: 2.02, half: 0.25 },
  bed: { at: 1.42, w: 0.27, l: 0.67, h: 0.665, rim: 0.06, lean: -0.13 },
  lid: { hinge: 0.76, h: 0.8, w: 0.27, l: 0.63, lift: 0.47 },
} as const;

/** The circle an oval is drawn as before its frame stretches it, in metres. */
const OVAL_R = 0.45;

/**
 * A frame that turns a circle of radius `OVAL_R` round its origin into an
 * oval `w` by `l` (half sizes) lying along `f`'s `inward`, its middle at
 * the depth `d` and the height `h`, rising by `slope` per metre outward.
 * Heights in it stay upright and in metres.
 */
function ovalFrame(
  f: Frame,
  d: number,
  h: number,
  w: number,
  l: number,
  slope: number,
): Frame {
  const o = offset(f, 0, d);
  const [x, y] = [w / OVAL_R, l / OVAL_R];
  return {
    origin: [o.origin[0], o.origin[1] + h, o.origin[2]],
    along: [f.along[0] * x, f.along[1] * x, f.along[2] * x],
    inward: [f.inward[0] * y, slope * y, f.inward[2] * y],
  };
}

/**
 * One sleep pod, number `pod` (0 to 6), built into the ring's frame `f`: it
 * lies outward along its own `d`, `pod + 1` eighths of a turn round from
 * the console, so its outward heading in `f` is `(-sin, cos)` of that angle
 * in `(a, d)`. A long chamfered cream shell over a set-back foot, an oval
 * bed with a quilted white pad and a pillow at the hub end, and the lid
 * swung up over it: the thin rim of a clear bubble. One small status light
 * (blink group `pod`) sits at the shell's outer end. Exported so a test
 * can build a single pod.
 */
export function sleepPod(
  kitAt: KitAt,
  f: Frame,
  s: Surfaces,
  pod: number,
): void {
  const plain = (c: Rgb) => s.tinted(c, LAYER.decal);
  const { shell, foot, bed, lid } = POD;
  const fp = yawed(f, 0, 0, (pod + 1) * POD.turn);
  const kp = kitAt(fp);
  kp.box(
    -foot.half,
    foot.half,
    shell.d0,
    foot.d1,
    0,
    shell.h0 + 0.02,
    plain(POD_FOOT),
  );
  kp.bevelBox(
    -shell.half,
    shell.half,
    shell.d0,
    shell.d1,
    shell.h0,
    shell.h1,
    0.075,
    plain(POD_CREAM),
  );

  // The raised lip round the bed, its shaded inside and the pad.
  const oval = kitAt(ovalFrame(fp, bed.at, bed.h, bed.w, bed.l, bed.lean));
  const R = OVAL_R;
  const rim = bed.rim;
  oval.lathe(
    0,
    0,
    [
      [R * 1.26, -0.21],
      [R * 1.06, rim],
    ],
    16,
    plain(POD_LIP),
  );
  oval.lathe(
    0,
    0,
    [
      [R * 1.06, rim],
      [R * 0.98, rim],
    ],
    16,
    plain(POD_CREAM),
  );
  oval.lathe(
    0,
    0,
    [
      [R * 0.98, rim],
      [R * 0.95, 0],
    ],
    16,
    plain(POD_SHADE),
  );
  oval.lathe(
    0,
    0,
    [
      [R * 0.95, 0],
      [0, 0.02],
    ],
    16,
    plain(PAD_WHITE),
  );
  // The quilting's seams and the pillow. In this frame `d` is stretched.
  for (const [d, w] of [
    [-0.07, 0.35],
    [0.13, 0.33],
  ] as const)
    oval.box(-w, w, d - 0.004, d + 0.004, 0.01, 0.032, plain(POD_SHADE));
  oval.box(-0.24, 0.24, -0.35, -0.21, 0.01, 0.055, plain(PILLOW));

  // The lid, open: the bubble's rim, and a finer line higher up on it.
  const [run, rise] = [Math.cos(lid.lift), Math.sin(lid.lift)];
  const lidAt = (along: number, w: number, l: number, up: number) =>
    kitAt(
      ovalFrame(
        fp,
        lid.hinge + along * run - up * rise,
        lid.h + along * rise + up * run,
        w,
        l * run,
        rise / run,
      ),
    );
  lidAt(lid.l, lid.w, lid.l, 0).ring(
    0,
    0,
    0,
    R,
    0.014,
    3,
    18,
    plain(LID_EDGE),
    "up",
  );
  lidAt(lid.l * 0.9, lid.w * 0.62, lid.l * 0.7, 0.07).ring(
    0,
    0,
    0,
    R,
    0.006,
    3,
    12,
    plain(LID_GLINT),
    "up",
  );
  // Its hinge on the hub.
  kp.box(
    -0.05,
    0.05,
    lid.hinge - 0.06,
    lid.hinge + 0.02,
    lid.h - 0.05,
    lid.h + 0.02,
    plain(POD_SHADE),
  );

  kp.box(
    -0.035,
    0.035,
    2.2,
    2.27,
    shell.h1 - 0.01,
    shell.h1 + 0.015,
    s.blink(POD_LIGHT, pod),
  );
}

/**
 * The control console between the first pod and the last, on the front: a
 * sloped desk with a dark readout, a small lit screen, rows of keys, dials
 * and a white keypad, and under it a red-framed sign with a blue triangle.
 */
function sleepConsole(kitAt: KitAt, f: Frame, s: Surfaces): void {
  const plain = (c: Rgb) => s.tinted(c, LAYER.decal);
  const dark = plain(SCREEN_BLACK);
  profileAlong(
    kitAt,
    f,
    [
      [0.5, 0.28],
      [1.06, 0.28],
      [1.06, 0.52],
      [0.98, 0.58],
      [0.57, 1.01],
      [0.5, 1.01],
    ],
    -0.3,
    0.3,
    plain(POD_CREAM),
  );
  // The desk's own plane: `d` runs down its slope from the top edge.
  const [dd, dh] = [0.98 - 0.57, 0.58 - 1.01];
  const len = Math.hypot(dd, dh);
  const top = offset(f, 0, 0.57);
  const k = kitAt({
    origin: [top.origin[0], 1.01, top.origin[2]],
    along: [...f.along],
    inward: [(f.inward[0] * dd) / len, dh / len, (f.inward[2] * dd) / len],
  });
  k.box(-0.1, 0.1, 0.05, 0.17, -0.01, 0.018, plain(POD_LIP));
  k.box(-0.08, 0.08, 0.065, 0.155, 0, 0.03, dark);
  k.box(-0.06, 0.06, 0.09, 0.13, 0.01, 0.042, s.signal(READOUT_RED));
  k.box(-0.24, 0.24, 0.2, 0.42, -0.01, 0.014, plain(POD_LIP));
  k.box(-0.065, 0.065, 0.215, 0.325, 0, 0.028, s.signal(CONSOLE_PANE));
  for (const side of [-1, 1])
    for (const [i, d] of [0.23, 0.265, 0.3].entries())
      for (const a of [0.1, 0.14, 0.18, 0.22])
        if ((i + Math.round(a * 25)) % 3 !== 0)
          k.box(
            side * a - 0.011,
            side * a + 0.011,
            d - 0.009,
            d + 0.009,
            0,
            0.026,
            dark,
          );
  for (const a of [-0.2, -0.14, 0.14, 0.2])
    k.cylinder(a, 0.375, 0, 0.034, 0.023, 6, dark);
  k.box(-0.08, 0.08, 0.36, 0.46, 0, 0.045, plain(PILLOW));
  for (const a of [-0.045, 0, 0.045])
    k.box(a - 0.014, a + 0.014, 0.385, 0.43, 0.03, 0.056, dark);
  k.box(0.1, 0.13, 0.44, 0.465, -0.01, 0.02, s.blink(POD_LIGHT, 7));

  // The sign on the desk's front edge.
  const front = kitAt(f);
  front.extrude(
    cushion(-0.085, 0.085, 0.31, 0.48, 0.025),
    1.05,
    1.06 + DECAL_LIFT,
    plain(SIGN_RED),
  );
  front.panel(
    -0.062,
    0.062,
    1.06 + 2 * DECAL_LIFT,
    0.333,
    0.457,
    plain(PILLOW),
  );
  front.extrude(
    [
      [0, 0.37],
      [0.048, 0.437],
      [-0.048, 0.437],
    ],
    1.06,
    1.06 + 3 * DECAL_LIFT,
    plain(SIGN_BLUE),
  );
  front.panel(
    -0.048,
    0.02,
    1.06 + 3 * DECAL_LIFT,
    0.345,
    0.358,
    plain(SIGN_BLUE),
  );
}

/**
 * The sleep ring: seven cream pods and a control console round one stepped
 * hub, an eighth of a turn each, the console on the front. Every lid stands
 * open, so the clear bubbles' rims rise round the hub like petals. The hub
 * is eight-sided: a skirt the pods grow out of, a sloped shoulder and a
 * wide flat head with spokes. A pair of slippers waits before the console.
 * The bank is chase: one small light on each pod, and one on the console
 * run round the ring in order.
 */
const sleepRing: HeroRecipe = ({ kitAt, s }) => {
  const f = frameAt([0, 0, 0], 0);
  const plain = (c: Rgb) => s.tinted(c, LAYER.decal);

  // The hub, turned so that its eight faces look along the pods.
  const hub = yawed(f, 0, 0, Math.PI / 8);
  const kh = kitAt(hub);
  const turned = (line: readonly (readonly [number, number])[], c: Rgb) => {
    kh.lathe(0, 0, line, 8, plain(c));
  };
  turned(
    [
      [0, 0],
      [0.8, 0],
      [0.8, 0.29],
    ],
    POD_FOOT,
  );
  turned(
    [
      [0.7, 0.28],
      [0.98, 0.28],
      [0.98, 0.585],
    ],
    POD_CREAM,
  );
  turned(
    [
      [0.98, 0.585],
      [0.58, 0.98],
    ],
    POD_LIP,
  );
  turned(
    [
      [0.58, 0.98],
      [0.52, 1.0],
      [0.52, 1.07],
    ],
    POD_SHADE,
  );
  turned(
    [
      [0.5, 1.06],
      [0.62, 1.06],
      [0.62, 1.11],
      [0.55, 1.13],
    ],
    POD_CREAM,
  );
  turned(
    [
      [0.55, 1.13],
      [0.2, 1.2],
    ],
    POD_LIP,
  );
  turned(
    [
      [0.2, 1.18],
      [0.2, 1.24],
      [0, 1.25],
    ],
    POD_CREAM,
  );
  // The spokes on its head and the dark slots round its edge.
  for (let i = 0; i < 8; i++) {
    const g = yawed(hub, 0, 0, (i * Math.PI) / 4);
    kitAt({
      ...g,
      inward: [g.inward[0], -0.2, g.inward[2]],
    }).box(-0.015, 0.015, 0.18, 0.53, 1.225, 1.26, plain(POD_CREAM));
    kitAt(yawed(g, 0, 0, Math.PI / 8)).box(
      -0.16,
      0.16,
      0.55,
      0.62 * Math.cos(Math.PI / 8) + DECAL_LIFT,
      1.073,
      1.093,
      plain(POD_SHADE),
    );
  }

  sleepConsole(kitAt, f, s);
  for (let pod = 0; pod < POD.count; pod++) sleepPod(kitAt, f, s, pod);

  // The slippers.
  for (const [a, turn] of [
    [0.1, 0.15],
    [0.22, -0.2],
  ] as const) {
    const ks = kitAt(yawed(f, a, 1.62, turn));
    ks.box(-0.045, 0.045, -0.13, 0.13, 0, 0.022, plain(PILLOW));
    ks.box(-0.05, 0.05, 0, 0.09, 0.012, 0.055, plain(POD_LIP));
  }
};

/**
 * The dome planters' measures, in metres: the lattice's sphere (`r`, with
 * its middle at `mid`, just over the ring's rim), its struts' width, the
 * height of the garden's ground, and the apex hub's top.
 */
const DOME = { r: 0.72, mid: 0.6, strut: 0.012, bed: 0.55, top: 1.4 } as const;

/** A dome's local `a` positions for `count` domes, 1.6 m apart, centred on 0. */
function domePositions(count: number): number[] {
  const spacing = 1.6;
  return Array.from(
    { length: count },
    (_, i) => (i - (count - 1) / 2) * spacing,
  );
}

type Point = readonly [a: number, d: number, h: number];

/**
 * The upper half of a two-frequency geodesic sphere: the icosahedron with
 * every edge halved and the new corners pushed out to the sphere. With one
 * corner straight up it splits into two halves along a ring of ten
 * corners, which here lies on the garden's rim. Returns the 55 struts over
 * that ring; the ring itself is the rim. Pure in the dome's centre `a`.
 */
function domeStruts(a: number): [Point, Point][] {
  const out = (p: Point): Point => {
    const k = DOME.r / Math.hypot(...p);
    return [p[0] * k, p[1] * k, p[2] * k];
  };
  const mid = (p: Point, q: Point): Point =>
    out([(p[0] + q[0]) / 2, (p[1] + q[1]) / 2, (p[2] + q[2]) / 2]);
  const ring = (turn: number, h: number): Point[] =>
    Array.from({ length: 5 }, (_, i): Point => {
      const t = ((2 * i + turn) * Math.PI) / 5;
      return out([2 * Math.cos(t), 2 * Math.sin(t), h]);
    });
  const apex: Point = [0, 0, DOME.r];
  const [upper, lower] = [ring(0, 1), ring(1, -1)];
  const pairs = (p: Point[], q: Point[]) =>
    p.flatMap((x, i) => [...(q[i] ? [mid(x, q[i])] : [])]);
  const next = (p: Point[], by: number) => [...p.slice(by), ...p.slice(0, by)];
  const corners: Point[] = [
    apex,
    ...upper,
    ...upper.map((p) => mid(apex, p)),
    ...pairs(upper, next(upper, 1)),
    ...pairs(upper, lower),
    ...pairs(upper, next(lower, 4)),
  ];
  const struts: [Point, Point][] = [];
  const low = (p: Point) => p[2] < 1e-6;
  const put = (p: Point): Point => [p[0] + a, p[1], p[2] + DOME.mid];
  corners.forEach((p, i) =>
    corners.slice(i + 1).forEach((q) => {
      const far = Math.hypot(p[0] - q[0], p[1] - q[1], p[2] - q[2]);
      if (far < 0.65 * DOME.r && !(low(p) && low(q)))
        struts.push([put(p), put(q)]);
    }),
  );
  return struts;
}

/**
 * One thin three-sided bar from `p` to `q`, `r` from its middle to its
 * edges, one edge outwards from the dome's middle `a`: half the triangles
 * of a square `strut`, whose ends nobody sees where bars meet.
 */
function domeBar(k: Kit, a: number, p: Point, q: Point, r: number, s: Surface) {
  const unit = (v: Point): Point => {
    const n = Math.hypot(...v);
    return [v[0] / n, v[1] / n, v[2] / n];
  };
  const cross = (u: Point, v: Point): Point => [
    u[1] * v[2] - u[2] * v[1],
    u[2] * v[0] - u[0] * v[2],
    u[0] * v[1] - u[1] * v[0],
  ];
  const along = unit([q[0] - p[0], q[1] - p[1], q[2] - p[2]]);
  const out = unit([
    (p[0] + q[0]) / 2 - a,
    (p[1] + q[1]) / 2,
    (p[2] + q[2]) / 2 - DOME.mid,
  ]);
  const side = cross(along, out);
  const edge = (c: Point, i: number): Point => {
    const t = (2 * Math.PI * i) / 3;
    const [x, y] = [r * Math.cos(t), r * Math.sin(t)];
    return [
      c[0] + out[0] * x + side[0] * y,
      c[1] + out[1] * x + side[1] * y,
      c[2] + out[2] * x + side[2] * y,
    ];
  };
  for (let i = 0; i < 3; i++)
    quadFace(k, edge(q, i), edge(q, i + 1), edge(p, i + 1), edge(p, i), s);
}

/**
 * The plants of one garden, `[a, d, height, width]` from its middle: `fir`
 * the slim dark trees, `bush` the round ones. They leave a path free from
 * the front to the clearing in the middle.
 */
const GARDEN = {
  fir: [
    [-0.3, -0.3, 0.44, 0.13],
    [0.02, -0.46, 0.38, 0.12],
    [0.33, -0.26, 0.48, 0.14],
    [-0.48, 0.02, 0.33, 0.11],
    [0.5, 0.1, 0.3, 0.1],
    [0.1, -0.2, 0.42, 0.12],
  ],
  bush: [
    [-0.2, 0.0, 0.26, 0.15],
    [-0.34, 0.33, 0.18, 0.13],
    [0.32, 0.36, 0.2, 0.14],
    [0.28, 0.06, 0.24, 0.14],
    [-0.12, -0.2, 0.2, 0.12],
  ],
} as const;

/**
 * The little machine that tends the gardens, standing at `(a, d)` on the
 * base and turned by `yaw`: a painted body that slopes in at its sides, a
 * dark grille and an opening in its front with an arm in it, on two ribbed
 * legs with broad red feet. 0.36 m tall.
 */
function gardenHelper(
  kitAt: KitAt,
  s: Surfaces,
  a: number,
  d: number,
  yaw: number,
  tint: Rgb,
): void {
  const k = kitAt(yawed(frameAt([0, 0, 0], 0), a, d, yaw));
  const plain = (c: Rgb) => s.tinted(c, LAYER.decal);
  const foot = plain(HELPER_FOOT);
  const h = 0.1;
  for (const side of [1, -1] as const) {
    k.box(side * 0.045, side * 0.135, -0.05, 0.075, h, h + 0.022, foot);
    k.box(side * 0.06, side * 0.12, -0.035, 0.05, h + 0.02, h + 0.036, foot);
    k.cylinder(side * 0.09, 0, h + 0.03, h + 0.15, 0.02, 6, s.metal, false);
    for (let i = 0; i < 2; i++)
      k.cylinder(
        side * 0.09,
        0,
        h + 0.07 + i * 0.022,
        h + 0.08 + i * 0.022,
        0.027,
        6,
        s.dark,
      );
  }
  k.extrude(
    [
      [-0.05, h + 0.09],
      [0.05, h + 0.09],
      [0.145, h + 0.14],
      [0.145, h + 0.19],
      [0.085, h + 0.33],
      [-0.085, h + 0.33],
      [-0.145, h + 0.19],
      [-0.145, h + 0.14],
    ],
    -0.085,
    0.07,
    plain(tint),
  );
  k.box(-0.06, 0.06, -0.06, 0.05, h + 0.32, h + 0.345, plain(tint));
  k.box(-0.066, 0.07, 0.06, 0.09, h + 0.11, h + 0.315, plain(tint));
  k.box(-0.058, 0.0, 0.08, 0.1, h + 0.17, h + 0.305, s.dark);
  for (let i = 0; i < 4; i++)
    k.box(
      -0.052,
      -0.006,
      0.09,
      0.11,
      h + 0.182 + i * 0.03,
      h + 0.192 + i * 0.03,
      foot,
    );
  k.box(0.01, 0.062, 0.08, 0.1, h + 0.255, h + 0.305, s.metal);
  k.box(0.01, 0.062, 0.08, 0.1, h + 0.12, h + 0.24, s.dark);
  // The arm, out of its opening and forward.
  const f = yawed(frameAt([0, 0, 0], 0), a, d, yaw);
  strut(kitAt, f, [0.036, 0.09, h + 0.2], [0.036, 0.15, h + 0.15], 0.02, foot);
  strut(
    kitAt,
    f,
    [0.036, 0.15, h + 0.15],
    [0.036, 0.2, h + 0.19],
    0.01,
    s.metal,
  );
}

/**
 * The dome planters: a low white base the whole length of the footprint
 * carrying two (variant 0) or three (variant 1) gardens 1.6 m apart along
 * `a`. Each garden is a wide white dish on a slim foot: a flared rim with
 * ribs under its edge, and inside it a piece of forest,
 * dark firs and round bushes on grass with a path to a clearing. Over it
 * stands an open geodesic dome of thin light struts (`domeStruts`). The
 * renderer has no clear glass, so the dome is left unglazed: its openness
 * is what reads as clear, and the garden stays in view. From each apex hub
 * a grow lamp hangs whose underside glows warm amber. The bank is breathe:
 * each lamp is its dome's own group, so the lamps glow out of step with
 * each other. Between two gardens a little machine stands with its tools
 * (`gardenHelper`), one a gap, each in its own colour.
 */
const domePlanters: HeroRecipe = ({ k, kitAt, s, variant, kind }) => {
  const { hw } = heroHalf(kind, variant);
  const f = frameAt([0, 0, 0], 0);
  const plain = (c: Rgb) => s.tinted(c, LAYER.decal);
  const hull = plain(HULL_WHITE);
  const hullShade = plain(HULL_SHADE);
  const struts = plain(STRUT_GREY);
  const grass = plain(GRASS_GREEN);
  const path = plain(PATH_GREY);
  const green = plain(PLANT_GREEN);
  const deep = plain(LEAF_DARK);
  const lit = plain(LEAF_LIGHT);

  // The long low base.
  k.bevelBox(
    -(hw - 0.05),
    hw - 0.05,
    -0.55,
    0.55,
    0,
    0.1,
    LIVING_BEVEL,
    s.tinted(HULL_WHITE),
  );

  const domes = domePositions(variant === 0 ? 2 : 3);
  domes.forEach((a, i) => {
    // The foot, the flared dish and its rim.
    const turned = (profile: [number, number][], sf: Surface) => {
      k.lathe(a, 0, profile, 16, sf);
    };
    turned(
      [
        [0.4, 0.1],
        [0.3, 0.16],
        [0.3, 0.3],
        [0.64, 0.45],
      ],
      hull,
    );
    turned(
      [
        [0.64, 0.45],
        [0.7, 0.555],
      ],
      hullShade,
    );
    turned(
      [
        [0.7, 0.555],
        [0.77, 0.6],
        [0.69, 0.615],
        [0.69, DOME.bed - 0.01],
      ],
      hull,
    );
    // Ribs under the rim.
    for (let j = 0; j < 8; j++)
      kitAt(yawed(f, a, 0, ((j + 0.5) * Math.PI) / 4)).box(
        -0.03,
        0.03,
        0.62,
        0.745,
        0.475,
        0.565,
        hull,
      );

    // The garden, each dome turned another way so no two look alike.
    const bed = DOME.bed;
    k.lathe(
      a,
      0,
      [
        [0.7, bed],
        [0, bed],
      ],
      16,
      grass,
    );
    const g = yawed(f, a, 0, i * 0.5 - 0.25);
    const kg = kitAt(g);
    kg.box(-0.035, 0.03, 0.12, 0.64, bed - 0.01, bed + 0.012, path);
    kg.cylinder(0, 0.06, bed - 0.01, bed + 0.022, 0.1, 8, path);
    GARDEN.fir.forEach(([pa, pd, tall, r], j) => {
      const tone = j % 3 === 1 ? green : deep;
      kg.lathe(
        pa,
        pd,
        [
          [r, bed],
          [r * 0.45, bed + tall * 0.55],
          [r * 0.68, bed + tall * 0.55],
          [0, bed + tall],
        ],
        5,
        tone,
      );
    });
    GARDEN.bush.forEach(([pa, pd, tall, r], j) => {
      kg.lathe(
        pa,
        pd,
        [
          [r * 0.85, bed],
          [r, bed + tall * 0.35],
          [r * 0.75, bed + tall * 0.8],
          [0, bed + tall],
        ],
        5,
        j % 2 === 0 ? lit : green,
      );
    });

    // The open lattice, its apex hub and the grow lamp on its rod.
    for (const [p, q] of domeStruts(a)) domeBar(k, a, p, q, DOME.strut, struts);
    const apex = DOME.mid + DOME.r;
    k.cylinder(a, 0, apex - 0.03, apex + 0.03, 0.05, 6, hull);
    k.cylinder(a, 0, apex + 0.03, DOME.top, 0.016, 5, hullShade);
    k.cylinder(a, 0, 1.23, apex - 0.02, 0.01, 6, s.metal, false);
    k.box(a - 0.09, a + 0.09, -0.06, 0.06, 1.2, 1.235, s.dark);
    k.box(
      a - 0.075,
      a + 0.075,
      -0.045,
      0.045,
      1.18,
      1.2,
      s.blink(GROW_TINT, i),
    );
  });

  domes.slice(1).forEach((b, i) => {
    const a = (b + (domes[i] ?? 0)) / 2;
    gardenHelper(
      kitAt,
      s,
      a,
      0.32,
      i === 0 ? 0.35 : -0.3,
      HELPER_PAINT[i] ?? HULL_WHITE,
    );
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
