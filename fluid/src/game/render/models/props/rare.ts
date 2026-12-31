/**
 * The other rare props (2.6d): the ooze canister cluster, the saucer
 * poster and the designer tower.
 *
 * - **Ooze canisters.** Slim glass cylinders of glowing green ooze, 0.22 m
 *   across and 0.42 m tall, held in brushed metal: a cap at each end, a
 *   collar with a ring of slot windows under each cap, and between the
 *   collars two plates, front and back, with the green glass open to both
 *   sides. The maker's letters (`MARKS.canister`) run up both plates,
 *   glowing as if they were cut out of the metal. Variant 0 stands two
 *   canisters and lays a third on its side, variant 1 one of each: the
 *   standing ones at the front, the tipped one behind them, lying along
 *   `a`, its cap off, its open mouth at `+a` showing a glowing disc inside
 *   a dark rim. From the mouth a puddle spreads across the floor and curls
 *   round to the front (C14): overlapping flat discs of differing facet
 *   counts, each a dark stain with a smaller glowing film on it, every
 *   disc half a millimetre higher than the one before so no two faces are
 *   coplanar. The puddle is part of the cluster's mesh and inside its
 *   footprint, which collides, so
 *   nobody wades into it. The bank is `breathe` (`PROP_BANK`): glass,
 *   letters, mouth and films breathe together in group 0, and their tint
 *   is set above 1 so the glow's low phase still shows a clear green,
 *   never a dark one.
 * - **Saucer poster.** A portrait paper sheet, 0.6 by 0.9 m, on its wall
 *   from 1.1 to 2.0 m, white round its edge. Its picture (`SAUCER_PICTURE`)
 *   is a photograph: a dark flying saucer, tilted a little, in a pale sky
 *   between a tall ragged tree at the left and lower crowns at the right,
 *   with the panel layer's fine grain laid over the whole picture once
 *   (`PHOTO_UV`). On the dark wood at its foot the caption (`MARKS.poster`)
 *   runs in two lines of tall white capitals, so it reads from across a
 *   room. Four pins hold the sheet; the lower right corner has
 *   come loose and curls a little off the wall, a white flap hinged on the
 *   sheet, with its pin above it, and the sheet and its picture are cut
 *   back under it. No light.
 * - **Designer tower.** An off-white PC tower, 0.25 by 0.43 by 0.62 m: an
 *   ordinary box behind, and in front a flowing curved facade, drawn as a
 *   smooth curve, that bulges most low down and sweeps back towards the
 *   top. The front is moulded as the original's is: a tall door with a
 *   scooped handle, a round lock, the maker's name (`MARKS.towerBadge`) on
 *   a blue badge and the designer's signature squiggle (`SIGNATURE`) at
 *   its top; under it a strip with a dark display showing the clock speed
 *   (`MARKS.towerClock`) in glowing red seven-segment digits (the font's
 *   own digits), two buttons with their lights and the round power
 *   button; then a floppy drive with a hollow for a thumb, and ribs down
 *   to the floor. The lights and the digits
 *   are steady `s.signal` lights; the bank is `steady`. Variant 1 stands
 *   a small white table beside it with a tube monitor in the tower's own
 *   plastic and with its badge (`tubeMonitor`), whose glass shows the block map
 *   (`DEFRAG_PANE`, `screens/defrag.ts`).
 *
 * Every string, and every picture that is a logo or a badge, comes from
 * `../marks.ts` (C16); the saucer's photograph (`SAUCER_PICTURE`) is
 * defined here instead, since it is the original's image, not a logo or
 * a text mark. The small marks (the canister's letters, the tower's
 * digits and badge) are `pixelBoxes` standing `MARK_PROUD` proud of their
 * faces; the poster's picture and caption are quads at `DECAL_LIFT`, one
 * per run of the font or the picture.
 */

import type { PropKind } from "../../../world/types";
import type { Surface } from "../../geometry";
import { DECAL_LIFT, frameAt, type Frame, type Kit } from "../../kit";
import { LAYER } from "../../layers";
import type { Rgb } from "../../looks";
import type { ScreenPane } from "../../screens/place";
import {
  discOutline,
  profileAlong,
  sideways,
  yawed,
  type KitAt,
  type Surfaces,
} from "../common";
import {
  MARK_PROUD,
  pixelBoxes,
  pixelRuns,
  runsOf,
  textRows,
} from "../heroes/pixels";
import { MARKS, SIGNATURE } from "../marks";
import type { PropRecipe } from "./common";

/** The frame every recipe here builds in. */
const ORIGIN = frameAt([0, 0, 0], 0);

// ---------------------------------------------------------------------------
// The ooze canisters.

/** The canisters' silver-grey metal. */
const CANISTER_METAL: Rgb = [0.72, 0.74, 0.76];

/** The canisters' knobs and the tipped one's rim: near black. */
export const LID_DARK: Rgb = [0.2, 0.2, 0.22];

/** The shaded metal of the collars. */
const COLLAR_METAL: Rgb = [0.5, 0.52, 0.55];

/**
 * The maker's letters, glowing with the ooze behind them: brighter than
 * the glass, so they read on their plate. No other part wears it, so a
 * test can count them.
 */
export const LABEL_GLOW: Rgb = [0.4, 1.3, 0.25];

/** The ooze seen through the glass: a deep green that stays under the bloom. */
const GLASS_OOZE: Rgb = [0.14, 0.62, 0.1];

/**
 * The ooze's glowing green, in blink group 0 of the breathe bank. Above 1
 * so that at the glow's low phase (0.4 of full) it is still a clear green,
 * and at the peak it clips to a pale, bright one.
 */
const OOZE: Rgb = [0.5, 1.8, 0.3];

/** The puddle's stain under each glowing film: a dark, wet green. */
const STAIN: Rgb = [0.1, 0.25, 0.08];

/** The canisters' facet count. */
const CANISTER_SIDES = 12;

/** The radii: the glass, the caps and the collars round it, in metres. */
const GLASS_R = 0.084;
const CAP_R = 0.098;
const CANISTER_R = 0.11;

/** A collar's two hoops, `[from, to]` up the canister, and its slot windows' count and bars' half width. */
const COLLARS = [
  [0.05, 0.068, 0.118, 0.136],
  [0.284, 0.302, 0.352, 0.37],
] as const;
const COLLAR_BARS = 6;
const BAR_HALF = 0.02;

/** The plates between the collars: half width and faces. */
const PLATE = { half: 0.05, in: 0.06, out: 0.096 } as const;

/** The letters' pixel size: the word runs 0.135 m up its plate. */
const LABEL_PX = 0.009;

/** The tipped canister's axis height: it rests on its collars. */
const TIPPED_H = CANISTER_R;

/** The tipped canister's open mouth: the rim's ring radius and the glowing disc's. */
const RIM_R = 0.092;
const MOUTH_R = 0.086;

/**
 * The puddle: each disc's centre along `a` past the mouth and across `d`
 * from the tipped canister's axis, its stain's radius and its facet
 * count, which differs from disc to disc so the outline is no chain of
 * circles. It runs out of the mouth and curls round towards the front,
 * `+d`, past the standing canisters. The films are `FILM_INSET` smaller.
 */
const PUDDLE: readonly (readonly [
  da: number,
  dd: number,
  r: number,
  sides: number,
])[] = [
  [0.08, 0.01, 0.1, 9],
  [0.16, 0.13, 0.12, 11],
  [0.12, 0.28, 0.1, 8],
  [0.21, 0.38, 0.07, 7],
  [0.06, 0.4, 0.06, 7],
];
const STAIN_THICK = 0.002;
const FILM_THICK = 0.0015;
const FILM_INSET = 0.02;
const PUDDLE_STEP = 0.0005;

/**
 * Each variant's layout: the standing canisters' centres, and the tipped
 * one's bottom, mouth and axis `d` and the scale of its puddle, which
 * variant 1's smaller footprint shrinks. The standing ones stand at the
 * front, their letters to the room, and the tipped one lies
 * behind them with its mouth to the right, where the puddle runs out
 * past them.
 */
const CLUSTERS: readonly {
  standing: readonly (readonly [number, number])[];
  tipped: { a0: number; a1: number; d: number; puddle: number };
}[] = [
  {
    standing: [
      [-0.33, 0.12],
      [-0.04, 0.22],
    ],
    tipped: { a0: -0.16, a1: 0.2, d: -0.2, puddle: 1 },
  },
  {
    standing: [[-0.22, 0.15]],
    tipped: { a0: -0.3, a1: 0.06, d: -0.18, puddle: 0.75 },
  },
];

/** One standing canister at `(a, d)`, its letters' plate turned by `yaw`. */
function standingCanister(
  kitAt: KitAt,
  s: Surfaces,
  a: number,
  d: number,
  yaw: number,
): void {
  const f = yawed(ORIGIN, a, d, yaw);
  const k = kitAt(f);
  const metal = s.tinted(CANISTER_METAL, LAYER.metal);
  const collar = s.tinted(COLLAR_METAL, LAYER.metal);
  const n = CANISTER_SIDES;
  k.lathe(
    0,
    0,
    [
      [0.075, 0],
      [CAP_R, 0.014],
      [CAP_R, 0.056],
      [GLASS_R - 0.01, 0.056],
    ],
    n,
    metal,
  );
  k.lathe(
    0,
    0,
    [
      [GLASS_R - 0.01, 0.364],
      [CAP_R, 0.364],
      [CAP_R, 0.386],
      [0.07, 0.404],
      [0, 0.404],
    ],
    n,
    metal,
  );
  k.cylinder(0, 0, 0.4, 0.42, 0.036, 8, s.tinted(LID_DARK));
  k.cylinder(0, 0, 0.05, 0.37, GLASS_R, n, s.blink(GLASS_OOZE, 0), false);
  for (const [h0, h1, h2, h3] of COLLARS) {
    for (const [lo, hi] of [
      [h0, h1],
      [h2, h3],
    ] as const)
      k.lathe(
        0,
        0,
        [
          [GLASS_R - 0.004, lo],
          [CANISTER_R, lo],
          [CANISTER_R, hi],
          [GLASS_R - 0.004, hi],
        ],
        n,
        collar,
      );
    for (let i = 0; i < COLLAR_BARS; i++)
      kitAt(yawed(f, 0, 0, ((2 * i + 1) * Math.PI) / COLLAR_BARS)).box(
        -BAR_HALF,
        BAR_HALF,
        GLASS_R - 0.006,
        CANISTER_R - 0.006,
        h1 - 0.004,
        h2 + 0.004,
        collar,
      );
  }
  // The plates, and the word up each: a column of the font is a step up.
  const rows = textRows(MARKS.canister);
  const long = rows[0]?.length ?? 0;
  const glow = s.blink(LABEL_GLOW, 0);
  const px = LABEL_PX;
  const mid = (COLLARS[0][3] + COLLARS[1][0]) / 2;
  for (const turn of [0, Math.PI]) {
    const kp = kitAt(yawed(f, 0, 0, turn));
    kp.box(
      -PLATE.half,
      PLATE.half,
      PLATE.in,
      PLATE.out,
      COLLARS[0][3] - 0.004,
      COLLARS[1][0] + 0.004,
      metal,
    );
    for (const run of pixelRuns(rows)) {
      const h = mid - (long * px) / 2 + run.col * px;
      const a0 = (run.row - rows.length / 2) * px;
      kp.box(
        a0,
        a0 + px,
        PLATE.out - 0.004,
        PLATE.out + MARK_PROUD,
        h,
        h + run.len * px,
        glow,
      );
    }
  }
}

/**
 * The tipped canister from `a0` (its bottom) to `a1` (its open mouth) at
 * depth `d`, lying on its collars, and the puddle spreading from its
 * mouth, scaled by `puddle`.
 */
function tippedCanister(
  kitAt: KitAt,
  k: Kit,
  s: Surfaces,
  { a0, a1, d, puddle }: { a0: number; a1: number; d: number; puddle: number },
): void {
  const metal = s.tinted(CANISTER_METAL, LAYER.metal);
  const collar = s.tinted(COLLAR_METAL, LAYER.metal);
  const ooze = s.blink(OOZE, 0);
  const n = CANISTER_SIDES;
  // In the sideways frame `d'` runs along `a` and `a'` against `d`, so a
  // shape drawn in its wall plane and extruded lies along the canister.
  const side = kitAt(sideways(ORIGIN));
  const disc = (r: number) => discOutline(-d, TIPPED_H, r, n);
  side.extrude(disc(CAP_R), a0, a0 + 0.052, metal);
  side.extrude(disc(GLASS_R), a0 + 0.05, a1 - 0.004, s.blink(GLASS_OOZE, 0));
  const bar = (turn: number, half: number, r0: number, r1: number) => {
    const [c, sn] = [Math.cos(turn), Math.sin(turn)];
    return (
      [
        [r0, -half],
        [r1, -half],
        [r1, half],
        [r0, half],
      ] as const
    ).map(
      ([r, w]) => [-d + r * c - w * sn, TIPPED_H + r * sn + w * c] as const,
    );
  };
  // The hoops touch the floor with a flat side; the bars stay inside them.
  const hoop = discOutline(-d, TIPPED_H, CANISTER_R, n);
  for (const [h0, h1, h2, h3] of COLLARS) {
    side.extrude(hoop, a0 + h0, a0 + h1, collar);
    side.extrude(hoop, a0 + h2, Math.min(a0 + h3, a1 - 0.012), collar);
    for (let i = 0; i < COLLAR_BARS; i++)
      side.extrude(
        bar(
          ((2 * i + 1) * Math.PI) / COLLAR_BARS,
          BAR_HALF,
          GLASS_R - 0.006,
          CANISTER_R - 0.008,
        ),
        a0 + h1 - 0.004,
        a0 + h2 + 0.002,
        collar,
      );
  }
  for (const turn of [0.35, 0.35 + Math.PI])
    side.extrude(
      bar(turn, PLATE.half, PLATE.in, PLATE.out),
      a0 + COLLARS[0][3] - 0.004,
      a0 + COLLARS[1][0] + 0.004,
      metal,
    );
  side.ring(-d, a1, TIPPED_H, RIM_R, 0.01, 4, n, s.tinted(LID_DARK), "inward");
  side.extrude(disc(MOUTH_R), a1 - 0.002, a1 + 0.002, ooze);
  // The puddle: stain and film per disc, each disc a step higher, each a
  // lathe with no bottom, since the floor and the stain hide it.
  const stain = s.tinted(STAIN);
  PUDDLE.forEach(([da, dd, r, sides], i) => {
    const top = STAIN_THICK + i * PUDDLE_STEP;
    const film = top + FILM_THICK;
    const [pa, pd, pr] = [a1 + da * puddle, d + dd * puddle, r * puddle];
    const fr = pr - FILM_INSET;
    k.lathe(
      pa,
      pd,
      [
        [pr, 0],
        [pr, top],
        [0, top],
      ],
      sides,
      stain,
    );
    k.lathe(
      pa,
      pd,
      [
        [fr, top],
        [fr, film],
        [0, film],
      ],
      sides,
      ooze,
    );
  });
}

/** The canister cluster: the variant's standing canisters and its tipped one. */
const oozeCanisters: PropRecipe = ({ k, kitAt, s, variant }) => {
  const cluster = CLUSTERS[variant];
  if (!cluster)
    throw new Error(`ooze-canisters: no variant ${String(variant)}`);
  cluster.standing.forEach(([a, d], i) => {
    standingCanister(kitAt, s, a, d, 0.25 - 0.55 * i);
  });
  tippedCanister(kitAt, k, s, cluster.tipped);
};

// ---------------------------------------------------------------------------
// The saucer poster.

/**
 * The poster's picture, 70 rows of 46, row 0 at the top: a pale sky (`s`)
 * with haze (`h`); the saucer, tilted a little, with its lit dome and rim
 * (`u`), the shade between (`m`), its dark belly (`d`) and a few warm
 * glints on it (`g`); a tall ragged tree at the left edge and lower crowns
 * to the right of it (`t`, their lit leaves `v` and `o`), which close to
 * one dark wood where the caption stands. The cells marked `.` are left
 * out: there the corner of the sheet has curled away.
 */
export const SAUCER_PICTURE: readonly string[] = [
  "hhhhhhhhhhhhhhhhhhhsssssssssssssssssssssssssss",
  "hhhhhhhhhhhhhhhhhhhsssssssssssssssssssssssssss",
  "hhhhhhhhhhhhhhhhhhhsssssssssssssssssssssssssss",
  "shhhhhhhhhhhhhhhhhhsssssssssssssssssssssssssss",
  "tthhhhhhhhhhhhhhhhhsssssssssssssssssssssssssss",
  "tshhhhhhhhhhhhhhhhssssssssssssssssssssssssssss",
  "tthhhhhhhhhhhhhhhhsssssssssssssssssssssssssssh",
  "tttthhhhhhhhhhhhhsssssssssssssssssssssssssshhh",
  "tttthhhhhhhhhhhhsssssssssssssssssssssssssshhhh",
  "ttsshhhhhhhhhhhssssssssssssssssssssssssssshhhh",
  "ttssshhhhhhhhhssssssssssssssssssssssssssshhhhh",
  "tttssshhhhhhssssssssssssssssssssssssssssshhhhh",
  "ttttttshhhsssssssssssssmmmssssssssssssssshhhhh",
  "tttttsssssssssssssssssuuuuummmssssssssssshhhhh",
  "tttsssssssssssssssssssuuuuuuuuusssssssssshhhhh",
  "tttsssssssssssssssssssuuuuuuuuusssssssssshhhhh",
  "ttttttsssssssmmmmmuuuuuuuuuuuuusssssssssshhhhh",
  "ttttttttsssssssddmmmmmmmmmuuuuuuusssssssshhhhh",
  "ttttttssssssssssdddddddddmmmmmmmmmuussssshhhhh",
  "ttttssssssssssssssdddggddddddddddmmmmmmshhhhhs",
  "ttttssssssssssssssssdddddddddddddgdddssshhhhhs",
  "tttttttssssssssssssssssddddddggddsssssshhhhhhs",
  "tttttttttssssssssssssssssssssssssssssshhhhhhhs",
  "tttttthhssssssssssssssssssssssssssssshhhhhhhhs",
  "ttttthhhssssssssssssssssssssssssssshhhhhhhhhhh",
  "tttttttthssssssssssssssssssssssssshhhhhhhhhhhh",
  "tttoottttsssssssssssssssssssssssshhhhhhhhhhhhh",
  "tttttttttssssssssssssssssssssssshhhhhhhhhhhhhh",
  "ttttttthhsssssssssssssssssssssshhhhhhhhhhhhhhh",
  "ttttttthhssssssssssssssssssssshhhhhhhhhhhhhhhh",
  "ttttttoohsssssssssssssssssssshhhhhhhhhhhhhhhhh",
  "tttttttooosssssssssssssssssshhhhhhhhhhhhhhhhhh",
  "tttttttthssssssssssssssssvshhhhhhhhhhhhhhhhhhh",
  "tttttoottsssssssssssssssstvhhhhhhhhhhhhhhhhhhh",
  "ttttttttttsssssssssssssssvthhhhhhhhhhhhhhhhhhh",
  "ttttttttttssssssssssssssttvhhtthhvhhhhhhhhhhhh",
  "ttttttttssssssssssssssstvvtthvtttthhhhhhhhhhhh",
  "ttttttttssssssssssssssstttvvttttvvhhhhhhhhhhhh",
  "ttttttttttssssssssvvtssvttttvvttthhhhhhhhhhhhh",
  "ttttttttttttssssssttvvttttttttttthhhhhhhhhhhhh",
  "tttttttttootttssssstttvvttttttttttthhhvvhhthvv",
  "ttttttttttttsssssssttttttttttttttttthhtthhvvtt",
  "ttttttttoootsssssssttttttttttttttttthhvvttttvh",
  "tttttttttttttsssststtttttttttttttttthhhtvvttth",
  "tttttttttttttssssttttttttttttttttttthhvvttttvt",
  "ttttttttttttsssstttttttttttttttttttthhtttttttt",
  "tttttttttttttsssttttttttttttttttthhhhtvttttttt",
  "ttttttttttttttssstttttttttttttttthhvtttttttttt",
  "ttttttttttttttttssttttttttttttttttttvvtttttttt",
  "ttttttttttttttttsttttttttttttttttttttttttttttt",
  "tttttttttttttttstttttttttttttttttttttttttttttt",
  "tttttttttttttttttttttttttttttttttttttttttttttt",
  "tttttttttttttttttttttttttttttttttttttttttttttt",
  "tttttttttttttttttttttttttttttttttttttttttttttt",
  "tttttttttttttttttttttttttttttttttttttttttttttt",
  "tttttttttttttttttttttttttttttttttttttttttttttt",
  "tttttttttttttttttttttttttttttttttttttttttttttt",
  "tttttttttttttttttttttttttttttttttttttttttttttt",
  "tttttttttttttttttttttttttttttttttttttttttttttt",
  "tttttttttttttttttttttttttttttttttttttttttttttt",
  "tttttttttttttttttttttttttttttttttttttttttttttt",
  "tttttttttttttttttttttttttttttttttttttttttttttt",
  "tttttttttttttttttttttttttttttttttttttttttttttt",
  "tttttttttttttttttttttttttttttttttttttttttttttt",
  "tttttttttttttttttttttttttttttttttttttttttttttt",
  "tttttttttttttttttttttttttttttttttttttttttttttt",
  "ttttttttttttttttttttttttttttttttttttttttttttt.",
  "tttttttttttttttttttttttttttttttttttttttttttt..",
  "ttttttttttttttttttttttttttttttttttttttttttt...",
  "tttttttttttttttttttttttttttttttttttttttttt....",
];

/** Each picture character's colour. */
const PICTURE_TINTS: Readonly<Record<string, Rgb>> = {
  s: [0.72, 0.79, 0.87],
  h: [0.78, 0.83, 0.87],
  u: [0.42, 0.38, 0.38],
  m: [0.25, 0.22, 0.23],
  d: [0.12, 0.1, 0.11],
  g: [0.6, 0.34, 0.2],
  t: [0.07, 0.09, 0.07],
  v: [0.17, 0.24, 0.12],
  o: [0.42, 0.27, 0.12],
};

/** The poster's paper. */
const PAPER_WHITE: Rgb = [0.93, 0.93, 0.9];

/** The caption's white. */
export const CAPTION_WHITE: Rgb = [0.97, 0.97, 0.97];

/** The pins' metal. */
export const PIN_METAL: Rgb = [0.75, 0.75, 0.78];

/** The sheet's half width, its thickness and its bottom and top edges, in metres (C3, C11). */
const POSTER_HALF = 0.3;
const SHEET_D = 0.004;
const POSTER_H = [1.1, 2.0] as const;

/** The picture's pixel size and its left and top edges: the paper stays white in a rim round it. */
const PICTURE_PX = 0.0125;
const PICTURE_LEFT = -0.2875;
const PICTURE_TOP = 1.9875;

/**
 * The caption stands on the picture's dark wood in two lines, in
 * condensed capitals that read from across a
 * room: the pixels' width, how many times taller they are, the top of the
 * first line and the step to the second.
 */
const CAPTION = { px: 0.0148, stretch: 1.4, top: 1.36, step: 0.127 } as const;

/** The pins: their side, their inset from the sheet's edges and how far they stand out. */
const PIN = 0.008;
const PIN_INSET = 0.015;
const PIN_FRONT = SHEET_D + DECAL_LIFT + 0.006;

/** The curled corner: the flap's legs, its thickness and how far it is turned off the wall. */
const CURL = 0.07;
const CURL_THICK = 0.002;
const CURL_YAW = (25 * Math.PI) / 180;

/**
 * The picture's texture coordinates: the whole picture maps into one
 * quarter of the panel layer, from `PHOTO_UV[0]` to `PHOTO_UV[1]` both
 * ways, clear of the layer's bevel lines (at every half) and of every
 * whole uv line. So the layer's fine grain lies over the photograph once,
 * as the print's grain, and a look that draws edge lines along whole uv
 * lines leaves the picture alone instead of outlining every run of it.
 */
const PHOTO_UV = [0.02, 0.48] as const;

/**
 * The picture at depth `d`: one quad per run of `SAUCER_PICTURE`, as
 * `pixelPanel` lays them, each quad taking its own share of the picture's
 * uv square (`PHOTO_UV`).
 */
function photo(k: Kit, s: Surfaces, d: number): void {
  const rows = SAUCER_PICTURE.length;
  const cols = SAUCER_PICTURE[0]?.length ?? 0;
  const [u0, u1] = PHOTO_UV;
  const span = u1 - u0;
  for (const r of runsOf(SAUCER_PICTURE)) {
    if (r.ch === ".") continue;
    const tint = PICTURE_TINTS[r.ch];
    if (tint === undefined) throw new Error(`photo: no colour ${r.ch}`);
    k.panel(
      PICTURE_LEFT + r.col * PICTURE_PX,
      PICTURE_LEFT + (r.col + r.len) * PICTURE_PX,
      d,
      PICTURE_TOP - (r.row + 1) * PICTURE_PX,
      PICTURE_TOP - r.row * PICTURE_PX,
      s.tinted(tint),
      (r.len / cols) * span,
      span / rows,
      u0 + (r.col / cols) * span,
      u0 + ((rows - 1 - r.row) / rows) * span,
    );
  }
}

/** The saucer poster: sheet, picture, caption, pins and the curled corner. */
const saucerPoster: PropRecipe = ({ k, kitAt, s }) => {
  const [h0, h1] = POSTER_H;
  const paper = s.tinted(PAPER_WHITE);
  // The sheet, cut back under the curled corner.
  k.extrude(
    [
      [-POSTER_HALF, h0],
      [POSTER_HALF - CURL, h0],
      [POSTER_HALF, h0 + CURL],
      [POSTER_HALF, h1],
      [-POSTER_HALF, h1],
    ],
    0,
    SHEET_D,
    paper,
  );
  photo(k, s, SHEET_D + DECAL_LIFT);
  // The caption's two lines, each centred.
  const white = s.tinted(CAPTION_WHITE);
  MARKS.poster.forEach((line, i) => {
    const rows = textRows(line);
    const left = -((rows[0]?.length ?? 0) * CAPTION.px) / 2;
    const top = CAPTION.top - i * CAPTION.step;
    const tall = CAPTION.px * CAPTION.stretch;
    for (const r of pixelRuns(rows))
      k.panel(
        left + r.col * CAPTION.px,
        left + (r.col + r.len) * CAPTION.px,
        SHEET_D + 2 * DECAL_LIFT,
        top - (r.row + 1) * tall,
        top - r.row * tall,
        white,
      );
  });
  // The pins: three at their corners, the lower right one above the flap
  // that has come loose under it.
  const metal = s.tinted(PIN_METAL);
  const pinAt = (a: number, h: number) => {
    k.box(
      a - PIN / 2,
      a + PIN / 2,
      SHEET_D,
      PIN_FRONT,
      h - PIN / 2,
      h + PIN / 2,
      metal,
    );
  };
  const ea = POSTER_HALF - PIN_INSET;
  pinAt(-ea, h1 - PIN_INSET);
  pinAt(ea, h1 - PIN_INSET);
  pinAt(-ea, h0 + PIN_INSET);
  pinAt(ea, h0 + CURL + 0.02);
  // The flap, hinged on the sheet at its inner end and turned off the wall.
  kitAt(yawed(ORIGIN, POSTER_HALF - CURL, SHEET_D, CURL_YAW)).extrude(
    [
      [0, h0],
      [CURL, h0],
      [CURL, h0 + CURL],
    ],
    0,
    CURL_THICK,
    paper,
  );
};

// ---------------------------------------------------------------------------
// The designer tower.

/** The tower's off-white plastic. */
const TOWER_WHITE: Rgb = [0.92, 0.91, 0.87];

/** The slots, the display window and the button collars: near black. */
const SLOT_DARK: Rgb = [0.1, 0.1, 0.11];

/** The buttons' plastic: a mid grey that stands out from the case. */
const BUTTON_GREY: Rgb = [0.62, 0.62, 0.6];

/** The display's red digits, a steady signal light. */
export const CLOCK_RED: Rgb = [1.0, 0.15, 0.1];

/** The power and drive lights. */
const POWER_GREEN: Rgb = [0.2, 1.0, 0.3];
const DRIVE_AMBER: Rgb = [1.0, 0.6, 0.1];

/** The badge's pale letters and the designer's dark signature. */
export const BADGE_PALE: Rgb = [0.82, 0.84, 0.88];
export const SIGNATURE_INK: Rgb = [0.22, 0.22, 0.24];

/** The badge plate: blue. */
const BADGE_BLUE: Rgb = [0.1, 0.18, 0.52];

/** The seams and hollows moulded in the plastic: its own white in shade. */
const TOWER_SHADE: Rgb = [0.5, 0.49, 0.45];

/** The box behind the facade, in metres. */
const TOWER = { a: 0.125, back: -0.215, front: 0.13, top: 0.62 } as const;

/**
 * The facade's side profile, `[d, h]`, bottom to top: out from the box's
 * front, bulging most low down and sweeping back to it at the top.
 */
const FACADE: readonly (readonly [number, number])[] = [
  [0.13, 0],
  [0.19, 0.03],
  [0.205, 0.14],
  [0.199, 0.32],
  [0.18, 0.46],
  [0.15, 0.57],
  [0.13, 0.62],
];

/** How many pieces each span of `FACADE` is cut into for the smooth curve. */
const FACADE_STEPS = 2;

/**
 * The facade's profile drawn smooth: a Catmull-Rom curve through every
 * point of `FACADE`, each span cut into `FACADE_STEPS`, so the front
 * reads as one flowing curve rather than six flat facets. It passes
 * through the points themselves, so the bulge keeps its depth.
 */
const SMOOTH_FACADE: readonly (readonly [number, number])[] = (() => {
  const at = (i: number) =>
    FACADE[Math.max(0, Math.min(FACADE.length - 1, i))] ?? [0, 0];
  const out: [number, number][] = [];
  for (let i = 0; i + 1 < FACADE.length; i++) {
    const [p0, p1, p2, p3] = [at(i - 1), at(i), at(i + 1), at(i + 2)];
    for (let j = 0; j < FACADE_STEPS; j++) {
      const t = j / FACADE_STEPS;
      const c = (k: 0 | 1) =>
        0.5 *
        (2 * p1[k] +
          (p2[k] - p0[k]) * t +
          (2 * p0[k] - 5 * p1[k] + 4 * p2[k] - p3[k]) * t * t +
          (3 * p1[k] - p0[k] - 3 * p2[k] + p3[k]) * t * t * t);
      out.push([c(0), c(1)]);
    }
  }
  out.push([...at(FACADE.length - 1)]);
  return out;
})();

/** The facade's half width, a little inside the box's. */
const FACADE_HALF = 0.12;

/** The facade's depth at height `h`, read off its smooth profile. */
function facadeAt(h: number): number {
  for (let i = 0; i + 1 < SMOOTH_FACADE.length; i++) {
    const [d0, g0] = SMOOTH_FACADE[i] ?? [0, 0];
    const [d1, g1] = SMOOTH_FACADE[i + 1] ?? [0, 0];
    if (h >= g0 && h <= g1) return d0 + ((h - g0) / (g1 - g0)) * (d1 - d0);
  }
  throw new Error(`facadeAt: ${String(h)} off the facade`);
}

/** The facade's front over heights `h0` to `h1`: its furthest depth there. */
const facadeOver = (h0: number, h1: number) =>
  Math.max(...[0, 0.25, 0.5, 0.75, 1].map((t) => facadeAt(h0 + (h1 - h0) * t)));

/** How far a slot, the display and the badge stand out past the facade. */
const PROUD = 0.002;

/** The door over the drives: its half width and heights, its seam's width, and its scooped handle. */
const DOOR = { a: 0.104, h0: 0.37, h1: 0.6, seam: 0.003 } as const;
const HANDLE = { h: 0.525, half: 0.036, tall: 0.03 } as const;

/** The door's round lock. */
const LOCK = { a: -0.08, h: 0.51, r: 0.009 } as const;

/** The control strip under the door: the display at its left, two buttons, the power button at its right. */
const DISPLAY = { a0: -0.095, a1: -0.035, h0: 0.31, h1: 0.35 } as const;
const DIGIT_PX = 0.0055;
const BUTTONS = [-0.012, 0.024] as const;
const POWER = { a: 0.08, h: 0.33, r: 0.013, collar: 0.018 } as const;
const LIGHT = 0.006;

/** The floppy drive under the strip: its panel, its slot and the hollow for a thumb. */
const FLOPPY = { a: 0.075, h0: 0.232, h1: 0.284, slot: 0.262 } as const;

/** The ribs of the lower front: how many, the lowest one's height and their step. */
const RIBS = { count: 7, h: 0.03, step: 0.026, half: 0.1 } as const;

/** The badge plate low on the door, and the pixel sizes of the name and the signature. */
const BADGE = { a0: -0.096, a1: 0.016, h0: 0.462, h1: 0.487 } as const;
const BADGE_PX = 0.0025;
const SIGNATURE_PX = 0.0028;

/** The maker's name in pale letters round `a` and `h`, on a plate whose front is at `face`. */
function badgeName(
  k: Kit,
  s: Surfaces,
  a: number,
  h: number,
  face: number,
): void {
  const name = textRows(MARKS.towerBadge);
  const wide = (name[0]?.length ?? 0) * BADGE_PX;
  const pale = s.tinted(BADGE_PALE);
  pixelBoxes(
    k,
    name,
    a - wide / 2,
    h + (name.length * BADGE_PX) / 2,
    BADGE_PX,
    face,
    face + MARK_PROUD,
    (ch) => (ch === "#" ? pale : null),
  );
}

/** A box on the facade over `a0..a1` by `h0..h1`, from inside it to `PROUD` past its front there. */
function onFacade(
  k: Kit,
  a0: number,
  a1: number,
  h0: number,
  h1: number,
  s: Surface,
): number {
  const face = facadeOver(h0, h1) + PROUD;
  k.box(a0, a1, TOWER.front - 0.01, face, h0, h1, s);
  return face;
}

/**
 * Where variant 1 stands its two parts across its footprint, in metres: the
 * tower's middle at the `+a` end, which `world/dress.ts` turns to the desk,
 * and the table over `a0..a1` at the `-a` end.
 */
const WITH_TABLE = {
  tower: 0.35,
  table: { a0: -0.475, a1: 0.075, d0: -0.21, d1: 0.21, top: 0.52 },
} as const;

/** The table's white, brighter than the monitor's plastic on it. */
const TABLE_WHITE: Rgb = [0.98, 0.98, 0.97];

/** The unlit edge of the tube round its picture. */
export const TUBE_DARK: Rgb = [0.04, 0.04, 0.05];

/** The five controls under the monitor's screen. */
export const CONTROL_GREY: Rgb = [0.5, 0.5, 0.49];

/**
 * The monitor on the table, in metres: the middle of its width `a`, the front
 * frame's half width and heights, its depth from `back` to `front`, and how
 * far its outer edges are cut (`cut`).
 */
const FRAME = {
  a: (WITH_TABLE.table.a0 + WITH_TABLE.table.a1) / 2,
  half: 0.18,
  h0: 0.565,
  h1: 0.895,
  back: 0.1,
  front: 0.19,
  cut: 0.008,
} as const;

/**
 * The opening in the front frame: its middle height, its half width and half
 * height at the tube (`w`, `t`), how much wider it is at the front (`flare`),
 * how deep its sloped walls go (`d`), the radius of its corners and how far
 * out the corners' faces stand.
 */
const OPENING = {
  h: 0.748,
  w: 0.142,
  t: 0.107,
  flare: 0.012,
  d: 0.165,
  corner: 0.03,
  cornerFront: 0.183,
} as const;

/** The monitor's glass: the picture's size and the front of the tube. */
export const DEFRAG_PANE: ScreenPane = {
  a0: FRAME.a - 0.135,
  a1: FRAME.a + 0.135,
  h0: OPENING.h - 0.1,
  h1: OPENING.h + 0.1,
  d: 0.175,
};

/**
 * The designer tower: variant 0 the tower alone, variant 1 the tower with a
 * table and a monitor beside it.
 */
const designerTower: PropRecipe = (r) => {
  if (r.variant === 0) {
    towerCase(r, ORIGIN);
    return;
  }
  sideTable(r);
  tubeMonitor(r);
  towerCase(r, yawed(ORIGIN, WITH_TABLE.tower, 0, 0));
};

/** Variant 1's table: a slab on an apron and four square legs. */
function sideTable({ k, s }: Parameters<PropRecipe>[0]): void {
  const { a0, a1, d0, d1, top } = WITH_TABLE.table;
  const white = s.tinted(TABLE_WHITE);
  k.bevelBox(a0, a1, d0, d1, top - 0.03, top, 0.006, white);
  k.box(
    a0 + 0.03,
    a1 - 0.03,
    d0 + 0.03,
    d1 - 0.03,
    top - 0.08,
    top - 0.02,
    white,
  );
  const leg = 0.04;
  for (const a of [a0 + 0.015, a1 - 0.015 - leg])
    for (const d of [d0 + 0.015, d1 - 0.015 - leg])
      k.box(a, a + leg, d, d + leg, 0, top - 0.02, white);
}

/**
 * The monitor: a deep front frame with cut edges and a sloped, round-cornered
 * opening, the tube's dark face in it, a narrower housing behind with vents in
 * its top, a round neck on a flat foot, five controls and a green lamp under
 * the screen, and the tower's blue badge at the lower left.
 */
function tubeMonitor({ k, kitAt, s }: Parameters<PropRecipe>[0]): void {
  const white = s.tinted(TOWER_WHITE);
  const dark = s.tinted(SLOT_DARK);
  const { a, half, h0, h1, back, front, cut } = FRAME;
  const { h, w, t, flare, d, corner, cornerFront } = OPENING;
  // The top and the bottom of the frame, each one piece with its slope.
  const flat = half - cut;
  for (const up of [1, -1] as const) {
    const edge = up === 1 ? h1 : h0;
    profileAlong(
      kitAt,
      ORIGIN,
      [
        [back, edge],
        [front - cut, edge],
        [front, edge - up * cut],
        [front, h + up * (t + flare)],
        [d, h + up * t],
        [back, h + up * t],
      ],
      a - flat,
      a + flat,
      white,
    );
  }
  for (const side of [1, -1] as const) {
    const at = (x: number) => a + side * x;
    // The side of the frame between them, and the strip outside all three.
    k.box(
      at(w + flare),
      at(flat),
      back,
      front,
      h - t - flare,
      h + t + flare,
      white,
    );
    k.box(at(flat), at(half), back, front - cut, h0 + cut, h1 - cut, white);
    // The side's slope and its cut edge: slabs turned about the vertical.
    const slab = (
      [x0, y0]: readonly [number, number],
      [x1, y1]: readonly [number, number],
      low: number,
      high: number,
    ) => {
      const [along, out] = [side * (x1 - x0), y1 - y0];
      kitAt(yawed(ORIGIN, at(x0), y0, Math.atan2(out, along))).box(
        0,
        Math.hypot(along, out),
        0,
        -0.006 * side,
        low,
        high,
        white,
      );
    };
    slab([w, d], [w + flare, front], h - t - flare, h + t + flare);
    slab(
      [flat, front],
      [half, front - cut],
      h0 + cut + 0.002,
      h1 - cut - 0.002,
    );
    // The opening's round corners.
    for (const up of [1, -1] as const) {
      const [ca, ch] = [w + 0.008 - corner, t + 0.008 - corner];
      const arc = Array.from({ length: 7 }, (_, i): [number, number] => {
        const turn = (i / 6) * (Math.PI / 2);
        return [
          at(ca + corner * Math.cos(turn)),
          h + up * (ch + corner * Math.sin(turn)),
        ];
      });
      k.extrude(
        [...arc, [at(w + 0.008), h + up * (t + 0.008)]],
        d,
        cornerFront,
        white,
      );
    }
  }
  k.box(
    a - w - 0.006,
    a + w + 0.006,
    0.12,
    DEFRAG_PANE.d,
    h - t - 0.006,
    h + t + 0.006,
    s.tinted(TUBE_DARK),
  );
  // The board that closes the frame's back, then the housing behind it.
  k.box(
    a - half + 0.004,
    a + half - 0.004,
    back - 0.01,
    back + 0.01,
    h0 + 0.004,
    h1 - 0.004,
    white,
  );
  // Its bottom rises to the back, as the tube narrows.
  const top = h1 - 0.025;
  profileAlong(
    kitAt,
    ORIGIN,
    [
      [back + 0.005, h0 + 0.02],
      [-0.03, h0 + 0.02],
      [-0.19, h0 + 0.09],
      [-0.19, top - 0.04],
      [-0.165, top],
      [back + 0.005, top],
    ],
    a - 0.15,
    a + 0.15,
    white,
  );
  for (let i = 0; i < 9; i++) {
    const at = 0.05 - 0.024 * i;
    k.box(
      a - 0.11,
      a + 0.11,
      at - 0.005,
      at + 0.005,
      top - 0.01,
      top + 0.003,
      dark,
    );
  }
  // The neck and the foot, on the table.
  const table = WITH_TABLE.table.top;
  k.bevelBox(
    a - 0.13,
    a + 0.13,
    -0.11,
    0.15,
    table - 0.01,
    table + 0.018,
    0.008,
    white,
  );
  k.lathe(
    a,
    0.02,
    [
      [0, table + 0.01],
      [0.1, table + 0.01],
      [0.1, table + 0.028],
      [0.075, h0 + 0.045],
      [0, h0 + 0.045],
    ],
    16,
    white,
  );
  // The controls and the lamp, on the front under the screen's right half.
  const row = (h0 + (h - t - flare)) / 2;
  for (let i = 0; i < 5; i++) {
    const at = a - 0.02 + 0.027 * i;
    k.box(
      at - 0.008,
      at + 0.008,
      front - 0.01,
      front + 0.005,
      row - 0.005,
      row + 0.005,
      s.tinted(CONTROL_GREY),
    );
  }
  k.box(
    a + 0.128,
    a + 0.14,
    front - 0.01,
    front + 0.003,
    row - 0.004,
    row + 0.004,
    s.signal(POWER_GREEN),
  );
  // The badge, as wide as the tower's, its left end under the opening's.
  const [b0, wide, tall] = [
    a - 0.156,
    BADGE.a1 - BADGE.a0,
    BADGE.h1 - BADGE.h0,
  ];
  k.box(
    b0,
    b0 + wide,
    front - 0.01,
    front + PROUD,
    row - tall / 2,
    row + tall / 2,
    s.tinted(BADGE_BLUE),
  );
  badgeName(k, s, b0 + wide / 2, row, front + PROUD);
}

/**
 * The tower in frame `at`: box, curved facade, slots, button, lights,
 * display and badge.
 */
function towerCase(
  { kitAt, s }: Pick<Parameters<PropRecipe>[0], "kitAt" | "s">,
  at: Frame,
): void {
  const k = kitAt(at);
  const white = s.tinted(TOWER_WHITE);
  const dark = s.tinted(SLOT_DARK);
  k.bevelBox(
    -TOWER.a,
    TOWER.a,
    TOWER.back,
    TOWER.front,
    0,
    TOWER.top,
    0.015,
    white,
  );
  profileAlong(kitAt, at, SMOOTH_FACADE, -FACADE_HALF, FACADE_HALF, white);
  const shaded = s.tinted(TOWER_SHADE);
  const grey = s.tinted(BUTTON_GREY);
  // The door: its seam, drawn up the curve in short pieces, and the lines
  // of the control strip and the ribs under it.
  const D = DOOR;
  for (const h of [D.h0, D.h1, 0.296])
    onFacade(k, -D.a, D.a, h - D.seam / 2, h + D.seam / 2, shaded);
  const pieces = 6;
  const tall = (D.h1 - D.h0) / pieces;
  for (const a of [-D.a, D.a])
    for (let i = 0; i < pieces; i++)
      onFacade(
        k,
        a - D.seam / 2,
        a + D.seam / 2,
        D.h0 + i * tall,
        D.h0 + (i + 1) * tall,
        shaded,
      );
  // The scooped handle: a half round in shade under its dark hollow.
  const scoop = (half: number, high: number, up = 0) =>
    Array.from({ length: 9 }, (_, i): [number, number] => {
      const t = (Math.PI * i) / 8;
      return [half * Math.cos(t), HANDLE.h + up + high * Math.sin(t)];
    });
  const hf = facadeAt(HANDLE.h);
  k.extrude(scoop(HANDLE.half, HANDLE.tall), hf - 0.03, hf + PROUD, shaded);
  k.extrude(
    scoop(HANDLE.half - 0.007, HANDLE.tall - 0.01, 0.003),
    hf - 0.02,
    hf + 2 * PROUD,
    dark,
  );
  const round = (a: number, h: number, r0: number, d: number, sf: Surface) => {
    const face = facadeOver(h - r0, h + r0);
    k.extrude(discOutline(a, h, r0, 12), face - 0.01, face + d, sf);
  };
  round(LOCK.a, LOCK.h, LOCK.r, PROUD, shaded);
  round(LOCK.a, LOCK.h, LOCK.r - 0.004, 2 * PROUD, dark);
  // The power button, a short round stud in a dark collar.
  round(POWER.a, POWER.h, POWER.collar, PROUD, dark);
  round(POWER.a, POWER.h, POWER.r, 0.008, grey);
  // The two buttons, each with its light over it.
  BUTTONS.forEach((a, i) => {
    onFacade(k, a - 0.015, a + 0.015, 0.31, 0.351, shaded);
    round(a, 0.325, 0.011, 0.007, grey);
    const lit = facadeOver(0.342, 0.348) + 2 * PROUD;
    k.box(
      a - LIGHT / 2,
      a + LIGHT / 2,
      lit - 0.01,
      lit,
      0.342,
      0.348,
      s.signal(i === 0 ? POWER_GREEN : DRIVE_AMBER),
    );
  });
  // The display: a dark window and the red digits on it.
  const face = onFacade(
    k,
    DISPLAY.a0,
    DISPLAY.a1,
    DISPLAY.h0,
    DISPLAY.h1,
    dark,
  );
  const digits = textRows(MARKS.towerClock);
  const dw = (digits[0]?.length ?? 0) * DIGIT_PX;
  const red = s.signal(CLOCK_RED);
  pixelBoxes(
    k,
    digits,
    (DISPLAY.a0 + DISPLAY.a1) / 2 - dw / 2,
    (DISPLAY.h0 + DISPLAY.h1) / 2 + (digits.length * DIGIT_PX) / 2,
    DIGIT_PX,
    face,
    face + MARK_PROUD,
    (ch) => (ch === "#" ? red : null),
  );
  // The floppy drive: a panel in a shaded seam, the slot and its hollow.
  const F = FLOPPY;
  onFacade(k, -F.a, F.a, F.h0, F.h1, shaded);
  const ff = facadeOver(F.h0, F.h1) + 2 * PROUD;
  k.box(
    -F.a + 0.004,
    F.a - 0.004,
    ff - 0.01,
    ff,
    F.h0 + 0.004,
    F.h1 - 0.004,
    white,
  );
  k.box(
    -0.06,
    0.06,
    ff - 0.01,
    ff + PROUD,
    F.slot - 0.003,
    F.slot + 0.003,
    dark,
  );
  k.extrude(
    Array.from({ length: 7 }, (_, i): [number, number] => {
      const t = Math.PI + (Math.PI * i) / 6;
      return [0.026 * Math.cos(t), F.slot - 0.003 + 0.015 * Math.sin(t)];
    }),
    ff - 0.01,
    ff + PROUD,
    shaded,
  );
  // The ribs of the lower front: a dark gap under each lip.
  for (let i = 0; i < RIBS.count; i++) {
    const h = RIBS.h + i * RIBS.step;
    const out = onFacade(k, -RIBS.half, RIBS.half, h, h + 0.013, shaded);
    k.box(
      -RIBS.half + 0.035,
      RIBS.half - 0.035,
      out - 0.01,
      out + PROUD,
      h + 0.002,
      h + 0.011,
      dark,
    );
    k.box(
      -RIBS.half - 0.006,
      RIBS.half + 0.006,
      out - 0.012,
      Math.min(out + 0.006, 0.215),
      h + 0.013,
      h + 0.019,
      white,
    );
  }
  // The badge on the door, the name on it, and the signature at the door's top.
  const B = BADGE;
  const plate = onFacade(k, B.a0, B.a1, B.h0, B.h1, s.tinted(BADGE_BLUE));
  badgeName(k, s, (B.a0 + B.a1) / 2, (B.h0 + B.h1) / 2, plate);
  const ink = s.tinted(SIGNATURE_INK);
  const top = 0.592;
  const sf = facadeOver(top - SIGNATURE.length * SIGNATURE_PX, top);
  pixelBoxes(
    k,
    SIGNATURE,
    -0.095,
    top,
    SIGNATURE_PX,
    sf - 0.01,
    sf + MARK_PROUD,
    (ch) => (ch === "#" ? ink : null),
  );
}

/** The other rare props' recipes. */
export const RARE_RECIPES = {
  "ooze-canisters": oozeCanisters,
  "designer-tower": designerTower,
  "saucer-poster": saucerPoster,
} satisfies Record<
  Extract<PropKind, "ooze-canisters" | "saucer-poster" | "designer-tower">,
  PropRecipe
>;
