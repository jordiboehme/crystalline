/**
 * The water cup (0.43.0): a clear tapered cup, two thirds full, whose water
 * ripples to a far thud.
 *
 * The cup is drawn by its edges alone, thin pale bars: a hoop at the rim, one
 * at the foot and four uprights that end inside both. The uprights stand on
 * the axes: a cup is placed in quarter turns, so two of them always run down
 * its two edges. The foot is empty, as clear plastic is. The water over it is
 * one closed body, so it is seen from the side too: nearly the tone of the
 * desk behind it there, as water is that is looked through, and a shade
 * lighter on top, in three rings of shade side by side. A pale line runs
 * where its surface meets the wall.
 *
 * The rings are a mover. They are ridges with sloped sides, not flat rings: a
 * flat one a millimetre over the water would flicker through it from a few
 * metres on. At rest they lie inside the water's body, under its surface.
 * `ripplePose` lifts them out of it at a thud and lets them sink back. The
 * middle ring is the highest and the outer one the lowest, so sinking makes
 * the outer one go first: the ripple dies inwards.
 */

import type { Curio, CurioKind } from "../../../world/types";
import { CELL } from "../../../world/units";
import { createBuilder } from "../../geometry";
import { createKit, frameAt, type Kit } from "../../kit";
import { LAYER } from "../../layers";
import type { Look, Rgb } from "../../looks";
import type { MoverPose } from "../../parts";
import {
  placedFrame,
  poseKey,
  profileAlong,
  surfaces,
  yawed,
  type Mover,
  type Surfaces,
} from "../common";
import { curioHalf, type CurioRecipe } from "./common";
import { GLASS_EDGE } from "./finds";

/** The water's surface over the cup's foot, in metres: two thirds of its height. */
export const WATER_TOP = 0.0733;

/** The facets of the cup and of its water. */
const SIDES = 16;

/**
 * The cup's measures, in metres: the hoops' middle radius and half thickness
 * at the rim, the foot and the line round the water, an upright's half width,
 * the water's bottom (its radius and height) and its radius at its surface,
 * and where the rings' feet lie at rest. A bar thinner than an upright here
 * is under a pixel wide from standing height, and breaks into dashes.
 */
export const CUP = {
  rim: { r: 0.0375, tube: 0.0018 },
  foot: { r: 0.0275, tube: 0.002 },
  line: { r: 0.0336, tube: 0.0012 },
  barHalf: 0.0013,
  waterLow: { r: 0.0274, h: 0.017 },
  waterR: 0.0325,
  ringFoot: WATER_TOP - 0.0085,
} as const;

/**
 * The rings: their crest's radius as a part of the water's, and how high the
 * crest stands over the ring's foot.
 */
const RINGS = [
  { at: 0.3, high: 0.0043 },
  { at: 0.55, high: 0.0035 },
  { at: 0.8, high: 0.0028 },
] as const;

/**
 * Half a ring's width at its foot and at its crest, in metres. The crest is
 * flat and the sides are steep, so a ring stays as wide as it is until it
 * goes under: a sharp crest would thin out into specks.
 */
const RING_HALF = { foot: 0.0021, crest: 0.0012 } as const;

/**
 * The layer everything here is drawn on: its colour bytes are all white, so a
 * part shows its tint alone. The seams of the panel and the grain of the
 * metal would draw rings on water that lies flat.
 */
const PLAIN = LAYER.decal;
/** The water from the side, and its surface from the wall to the middle. */
export const WATER_SIDE: Rgb = [0.46, 0.53, 0.58];
const WATER_SHADES: readonly Rgb[] = [
  [0.53, 0.61, 0.66],
  [0.555, 0.635, 0.685],
  [0.58, 0.66, 0.71],
];
/** Where one shade of the surface ends and the next begins, as a part of its radius. */
const SHADE_EDGES = [1, 0.68, 0.36, 0] as const;
/** The line where the surface meets the wall: found by the tests, so no other part shares it. */
export const LINE_TINT: Rgb = [0.84, 0.92, 0.95];
/** The rings: paler than the water. */
export const RING_TINT: Rgb = [0.88, 0.95, 0.98];

/** The rings, their feet at height `foot`. */
function rings(k: Kit, s: Surfaces, foot: number): void {
  for (const { at, high } of RINGS) {
    const r = at * CUP.waterR;
    k.lathe(
      0,
      0,
      [
        [r + RING_HALF.foot, foot],
        [r + RING_HALF.crest, foot + high],
        [r - RING_HALF.crest, foot + high],
        [r - RING_HALF.foot, foot],
      ],
      SIDES,
      s.tinted(RING_TINT, PLAIN),
    );
  }
}

const waterCup: CurioRecipe = ({ k, kitAt, s, variant, kind, movers }) => {
  const { top } = curioHalf(kind, variant);
  const glass = s.tinted(GLASS_EDGE, PLAIN);
  const { rim, foot, line, waterLow } = CUP;
  const [rimH, footH] = [top - rim.tube, foot.tube];
  k.ring(0, 0, rimH, rim.r, rim.tube, 4, SIDES, glass, "up");
  k.ring(0, 0, footH, foot.r, foot.tube, 4, SIDES, glass, "up");
  // The uprights stand over the hoops' corners, end in their middle and run
  // down both edges of the cup from every quarter turn.
  for (let i = 0; i < 4; i++) {
    const at = yawed(frameAt([0, 0, 0], 0), 0, 0, i * (Math.PI / 2));
    const b = CUP.barHalf;
    profileAlong(
      kitAt,
      at,
      [
        [foot.r - b, footH],
        [foot.r + b, footH],
        [rim.r + b, rimH],
        [rim.r - b, rimH],
      ],
      -b,
      b,
      glass,
    );
  }
  k.lathe(
    0,
    0,
    [
      [0, waterLow.h],
      [waterLow.r, waterLow.h],
      [CUP.waterR, WATER_TOP],
    ],
    SIDES,
    s.tinted(WATER_SIDE, PLAIN),
  );
  k.ring(
    0,
    0,
    WATER_TOP,
    line.r,
    line.tube,
    4,
    SIDES,
    s.tinted(LINE_TINT, PLAIN),
    "up",
  );
  WATER_SHADES.forEach((tint, i) => {
    k.lathe(
      0,
      0,
      [
        [SHADE_EDGES[i]! * CUP.waterR, WATER_TOP],
        [SHADE_EDGES[i + 1]! * CUP.waterR, WATER_TOP],
      ],
      SIDES,
      s.tinted(tint, PLAIN),
    );
  });
  if (movers) rings(k, s, CUP.ringFoot);
};

/** How far the rings are lifted at a thud, and how far they have sunk again at its end. */
const LIFT = 0.0085;
const SINK = 0.0043;

/**
 * Where the rings are `phase` (0..1, `ringPhase`) into a thud's ripple: out
 * of the water at once and slowly back into it, spreading a little.
 */
export function ripplePose(phase: number): MoverPose {
  return {
    offset: [0, LIFT - SINK * phase ** 1.2, 0],
    yaw: 0,
    scale: 0.92 + 0.08 * phase,
    stretch: 1,
  };
}

/**
 * The rings of the cup at `index` in `room.curios` as one mover in world
 * space, keyed `poseKey("curios", index)`. Its pivot is the middle of the
 * rings' feet.
 */
export function cupMovers(curio: Curio, index: number, look: Look): Mover[] {
  const b = createBuilder();
  const at: [number, number, number] = [
    curio.x * CELL,
    curio.h,
    curio.y * CELL,
  ];
  const frame = placedFrame(frameAt([0, 0, 0], 0), curio.turn, at);
  rings(createKit(b, frame), surfaces(look), CUP.ringFoot);
  return [
    {
      key: poseKey("curios", index),
      part: "prop",
      fixture: -1,
      mesh: b.build(),
      axis: [0, 0, 0],
      travel: 0,
      pivot: [at[0], at[1] + CUP.ringFoot, at[2]],
      rest: 1,
      swing: 0,
      bank: 0,
    },
  ];
}

/** This file's recipes. */
export const CUP_RECIPES = {
  "water-cup": waterCup,
} satisfies Record<Extract<CurioKind, "water-cup">, CurioRecipe>;
