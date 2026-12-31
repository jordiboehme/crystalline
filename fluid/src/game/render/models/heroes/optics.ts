/**
 * The optics heroes' recipes: the turret, the black slab, the eye panel,
 * the photo console and the laser desk. What they share is a lens or a
 * screen: a glowing eye or lens set in a housing (the turret, the eye
 * panel, the laser desk's emitter), a screen bank on a desk (the photo
 * console, the laser desk's terminal), and the slab, which is all housing
 * and no light.
 *
 * This file sets the hero style the other batches follow:
 * - The footprint and top come from `heroHalf`; the heights and positions
 *   a kind is built to are the plan's, named in an `as const` table right
 *   above its recipe (`TURRET`, `EYE_PANEL`, `PHOTO_CONSOLE`,
 *   `LASER_DESK`), so a recipe reads its numbers by name.
 * - Housings are bevelled boxes (`HOUSING_BEVEL`, a thin chamfer that
 *   catches the light), except where a crisp edge is the point (the slab)
 *   and on the eye panel's small plate, which keeps a bevel of its own.
 * - Round parts use few facets: 10 to 16 around a body, a housing or a
 *   drum, 6 to 8 around a small post, pad or caster, 4 around a ring's
 *   tube, so every hero stays under the 4000 hero cap and its own triangle
 *   pin.
 * - A lens is always `lens`: a dark bezel ring with a glowing disc set just
 *   in front of its middle, so every eye in the station is built the same
 *   way and blinks with its kind's bank. Extras may sit on top of a `lens`
 *   (the eye panel's red dome and yellow centre dot), but the ring and disc
 *   under them always come from it.
 * - Colours are the look's surfaces, or the named tints below for what no
 *   palette carries (a white shell, a red lens, a screen's own hue).
 */

import type { HeroKind } from "../../../world/types";
import type { Surface } from "../../geometry";
import { DECAL_LIFT, frameAt, type Frame, type Kit } from "../../kit";
import { LAYER } from "../../layers";
import type { Rgb } from "../../looks";
import {
  discOutline,
  profileAlong,
  shade,
  strut,
  tiltedBar,
  yawed,
  type KitAt,
  type Surfaces,
} from "../common";
import { MARKS } from "../marks";
import {
  heroHalf,
  STATUS_AMBER,
  STATUS_GREEN,
  type HeroRecipe,
} from "./common";
import { type P3, sheet } from "../facets";
import { fit, MARK_PROUD, markLines, pixelPanel, textRows } from "./pixels";

/** The turret's shell: a clean glossy white, the same in every look. */
const WHITE_SHELL: Rgb = [0.92, 0.92, 0.9];

/**
 * The turret's black trim: its legs, hub, seam, eye socket and the works
 * between its shells, a near black with a hint of blue.
 */
const TURRET_BLACK: Rgb = [0.12, 0.12, 0.13];

/** The turret's shells seen from inside and on their cut edges. */
const SHELL_INSIDE: Rgb = [0.6, 0.6, 0.6];

/** The turret's hoses and the arms that hold its side shells. */
const HOSE_GREY: Rgb = [0.36, 0.37, 0.39];

/** The red marks in the turret's works: a dull red, well under the eye's. */
const WORKS_RED: Rgb = [0.5, 0.05, 0.03];

/**
 * A deep warning red, for every red light here: the lenses and the red
 * status lights.
 */
const SIGNAL_RED: Rgb = [1.0, 0.1, 0.06];

/** The slab's finish: a flat matte black (lit, so it still takes a faint edge). */
const SLAB_BLACK: Rgb = [0.02, 0.02, 0.02];

/** The eye panel's body, its frame, the ring round its eye and its grille: a bright brushed metal. */
const FACEPLATE_SILVER: Rgb = [0.74, 0.76, 0.79];

/** The dark red glass round the bright middle of its eye. */
const GLASS_RED: Rgb = [0.3, 0.02, 0.018];

/** The eye panel's face, round bezel, name badge and grille backing: a deep black. */
const BEZEL_BLACK: Rgb = [0.05, 0.05, 0.055];

/** The small bright dot in the middle of the eye panel's lens. */
const LENS_YELLOW: Rgb = [1.0, 0.85, 0.25];

/**
 * The blue field on the left of the eye panel's name badge, under the
 * badge's first word (`MARKS.panelName`).
 */
export const BADGE_BLUE: Rgb = [0.16, 0.32, 0.72];

/**
 * The eye panel's badge letters: a warm white, both words in it, the first
 * on the badge's blue field and the second on its black (2.6f C13). No
 * other part of the panel wears it, so a test can count the letters.
 */
export const BADGE_INK: Rgb = [0.94, 0.93, 0.88];

/**
 * The photo console's wordmark (`MARKS.deskBadge`): a dark brown-black
 * printed on the small cream plate under the tube (2.6f C13). No
 * other part of the console wears it, so a test can count the letters.
 */
export const DESK_BADGE_INK: Rgb = [0.1, 0.085, 0.075];

/** The photo console's boxes: a near black, like old camera cases. */
const CONSOLE_DARK: Rgb = [0.12, 0.122, 0.13];

/** Its frames, printer and keys: a tone lighter, so the boxes part. */
const CONSOLE_EDGE: Rgb = [0.21, 0.212, 0.22];

/** The one grey box at its left. */
const CONSOLE_GREY: Rgb = [0.42, 0.43, 0.46];

/** The desk under it: a dark brown wood. */
const DESK_BROWN: Rgb = [0.27, 0.17, 0.1];

/** The badge plate under the tube: an old cream plastic. */
const CASING_CREAM: Rgb = [0.84, 0.79, 0.66];

/** The grid over the picture: a clear blue. */
const GRID_BLUE: Rgb = [0.16, 0.34, 0.85];

/** The cross over the grid: a pale blue white. */
const CROSS_PALE: Rgb = [0.75, 0.84, 0.9];

/** The readout under the picture. */
const READOUT_CYAN: Rgb = [0.4, 0.85, 0.82];

/** The console's amber bars, its two small screens and its green strip. */
const BAR_AMBER: Rgb = [0.85, 0.42, 0.06];
const TUBE_BLUE: Rgb = [0.12, 0.45, 0.6];
const STRIP_GREEN: Rgb = [0.4, 0.52, 0.16];

/** The marks and hands of its dials. */
const DIAL_MARK: Rgb = [0.75, 0.75, 0.7];

/** A photographic print and the picture on it. */
const PRINT_WHITE: Rgb = [0.86, 0.85, 0.8];
const PRINT_TONE: Rgb = [0.3, 0.24, 0.2];

/** The square bottle and the glass on its desk, and what is in the bottle. */
const BOTTLE_GREY: Rgb = [0.55, 0.62, 0.6];
const WHISKY: Rgb = [0.6, 0.32, 0.08];

/**
 * The laser desk's laser pedestals, white can and stool seat: an
 * off-white, a little warm, like painted lab equipment.
 */
const LAB_WHITE: Rgb = [0.86, 0.86, 0.83];

/** The laser's barrel and screws and the rack's frame: a polished stainless steel. */
export const STAINLESS: Rgb = [0.74, 0.75, 0.77];

/** The laser's rods, bars and knob and the stool's post: chrome. */
const CHROME: Rgb = [0.84, 0.85, 0.87];

/** The red band round the laser's pedestal post. */
const BAND_RED: Rgb = [0.75, 0.12, 0.1];

/** The laser desk's control box: a cream instrument case. */
const CONTROL_CREAM: Rgb = [0.85, 0.82, 0.72];

/** The control box's post: a dark blue steel. */
const POST_BLUE: Rgb = [0.12, 0.2, 0.42];

/** The long tube that feeds the laser: a white enamel. */
export const LINE_WHITE: Rgb = [0.9, 0.9, 0.88];

/** The laser's beam guide: a cyan blue-white. */
const BEAM_CYAN: Rgb = [0.45, 0.85, 1.0];

/** The laser's lens: the violet-white glare at its port. */
const GLARE_VIOLET: Rgb = [0.8, 0.7, 1.0];

/** The laser desk's table: a light grey. */
const DESK_GREY: Rgb = [0.78, 0.79, 0.8];

/** The laser desk's terminal, keyboard and side unit: a pale cream plastic. */
const TERMINAL_CREAM: Rgb = [0.85, 0.84, 0.79];

/** The terminal's screen glass: near black. */
const SCREEN_BLACK: Rgb = [0.03, 0.03, 0.04];

/**
 * The terminal's text: a bright blue on the black screen. No other part of
 * the desk wears it, so a test can count the letters.
 */
export const SCREEN_BLUE: Rgb = [0.35, 0.65, 1.0];

/**
 * The terminal's mark in its screen's corner and its box: a light grey. No
 * other part of the desk wears it, so a test can count the letters.
 */
export const MARK_GREY: Rgb = [0.7, 0.7, 0.72];

/** The stool's seat: a white vinyl. */
const STOOL_WHITE: Rgb = [0.9, 0.9, 0.88];

/** The stool's column and its small back: a black. */
const STOOL_BLACK: Rgb = [0.08, 0.08, 0.09];

/** The chamfer of a hero's housings, in metres. */
const HOUSING_BEVEL = 0.02;

/** A lens bezel's tube radius as a share of the lens's radius. */
const BEZEL_SHARE = 0.25;

/**
 * The thinnest a lens bezel's tube gets, in metres, unless a recipe
 * passes its own tube to `lens` (only the eye panel does, to keep its
 * ring the original's width on a plate this small).
 */
const BEZEL_MIN = 0.012;

/** Facets around a lens: its bezel ring's segments and its disc's sides. */
const LENS_SIDES = 12;

/** Every recipe's main frame: at the origin, facing north (`frameAt([0, 0, 0], 0)`). */
const ORIGIN = frameAt([0, 0, 0], 0);

/** Which way a lens looks: out of the frame's wall plane, up or down. */
export type LensFacing = "front" | "up" | "down";

/**
 * A lens: a dark bezel ring of tube `max(BEZEL_MIN, radius * BEZEL_SHARE)`
 * (or the `tube` a caller passes) whose hole is exactly `radius`, centred at `(a, d, h)`, with a glowing
 * disc of `radius` in it, drawn with `s.blink(tint, group)` so it pulses
 * with its hero's blink bank. The disc stands from the bezel's back to
 * half a tube in front of the bezel's middle plane, so it sits recessed in
 * the ring and touches it all round (the glow check's host).
 *
 * `facing` `"front"` (the default) stands the ring in the frame's wall
 * plane, looking along `+d`; the disc is a thin extruded `LENS_SIDES`-gon.
 * A `Frame` is always upright, so no sub-frame can look up or down:
 * `"up"` and `"down"` lay the ring flat instead and make the disc a thin
 * upright cylinder, standing out of the ring on the side it looks to.
 */
export function lens(
  k: Kit,
  s: Surfaces,
  a: number,
  d: number,
  h: number,
  radius: number,
  tint: Rgb,
  group: number,
  facing: LensFacing = "front",
  tube: number = Math.max(BEZEL_MIN, radius * BEZEL_SHARE),
): void {
  const light = s.blink(tint, group);
  if (facing === "front") {
    k.ring(a, d, h, radius + tube, tube, 4, LENS_SIDES, s.dark, "inward");
    k.extrude(
      discOutline(a, h, radius, LENS_SIDES),
      d - tube,
      d + tube / 2,
      light,
    );
    return;
  }
  const out = facing === "up" ? 1 : -1;
  k.ring(a, d, h, radius + tube, tube, 4, LENS_SIDES, s.dark, "up");
  k.cylinder(
    a,
    d,
    h - out * tube,
    h + (out * tube) / 2,
    radius,
    LENS_SIDES,
    light,
  );
}

/**
 * The lab stool's measures, in metres: its seat (`seat`, bottom to top of
 * the round white seat, and its radius), the small black back (its height
 * band, half width and depth range behind the column, `-d` of the stool's
 * own frame), the chrome post that carries it (its half width, its arm
 * under the seat and its upright behind the seat's edge) and the reach of
 * the five-star base's arms. Exported so the laser desk's test can find
 * the seat and the back among the parts.
 */
export const LAB_STOOL = {
  seat: [0.44, 0.5],
  seatR: 0.2,
  back: { h0: 0.66, h1: 0.9, half: 0.16, d0: -0.27, d1: -0.24 },
  post: { half: 0.018, h0: 0.4, d0: -0.24, d1: -0.2 },
  arm: 0.27,
} as const;

/**
 * A lab stool centred at `(a, d)` of the frame `f`: a five-star base on
 * casters, one black column, a round white seat with a rounded rim, and a
 * chrome post that runs back under the seat and up behind it to a small
 * black back. It faces `+d` of `f` at `turn` 0 (its back towards `-d`)
 * and is turned about its column by `turn` quarter turns the way `yawed`
 * turns (each quarter swings its front from `+d` towards `-a`), so 2 faces
 * `-d`. It takes `kitAt` and a frame, not a kit: the base's arms run at
 * fifths of a turn, which only a yawed sub-frame can build.
 */
export function labStool(
  kitAt: KitAt,
  f: Frame,
  s: Surfaces,
  a: number,
  d: number,
  turn: number,
): void {
  const C = LAB_STOOL;
  const fc = yawed(f, a, d, (turn * Math.PI) / 2);
  const k = kitAt(fc);
  const black = s.tinted(STOOL_BLACK);
  const chrome = s.tinted(CHROME, LAYER.metal);
  for (let i = 0; i < 5; i++) {
    const arm = kitAt(yawed(fc, 0, 0, (2 * Math.PI * i) / 5));
    arm.box(-0.02, 0.02, 0.03, C.arm, 0.04, 0.07, s.dark);
    arm.cylinder(0, C.arm - 0.02, 0, 0.04, 0.025, 6, s.dark);
  }
  k.cylinder(0, 0, 0.03, 0.09, 0.05, 8, s.dark);
  const [s0, s1] = C.seat;
  k.cylinder(0, 0, 0.09, s0, 0.025, 8, black);
  const r = C.seatR;
  k.lathe(
    0,
    0,
    [
      [0, s0],
      [r - 0.03, s0],
      [r, s0 + 0.02],
      [r, s1 - 0.015],
      [r - 0.02, s1],
      [0, s1],
    ],
    14,
    s.tinted(STOOL_WHITE),
  );
  const P = C.post;
  k.box(-P.half, P.half, P.d1 - 0.02, -0.02, P.h0, s0, chrome);
  k.box(-P.half, P.half, P.d0, P.d1, P.h0, C.back.h0 + 0.08, chrome);
  const B = C.back;
  k.bevelBox(-B.half, B.half, B.d0, B.d1, B.h0, B.h1, 0.012, black);
}

/**
 * The turret's measures, in metres. The body is one upright egg (`egg`: the
 * height of its middle, and its half width, half depth and half height),
 * cut into a middle shell and two side shells that stand open:
 * - `spine`: the middle shell: how far round from the front (and from the
 *   back) it reaches at its middle, in radians, and the share of the half
 *   height above which it closes to a whole cap;
 * - `wing`: a side shell: how far out it stands, how far round to each
 *   side of the egg's widest point it reaches, and its foot and head as
 *   shares of the half height;
 * - `wall`: the shells' inner face as a share of their outer one, `core`
 *   the dark works inside likewise;
 * - `seam`: the black line down the middle, proud of the shell, its inner
 *   edge and its half width;
 * - `eye`: its height, its plane, the white collar and the black socket
 *   round the lens, the lens and the dark blades over it;
 * - `leg`: in a leg's side view (`[out, h]`): the bent hose from the hub,
 *   the white knee cover and the black blade, with their half widths;
 * - `hub`: the joint under the egg; `antenna`: the bent rod on the crown
 *   (`[d, h]`) and the short one behind it.
 */
const TURRET = {
  egg: { h: 0.78, a: 0.185, d: 0.225, half: 0.385 },
  spine: { round: 0.52, cap: 0.66 },
  wing: { out: 0.06, round: 0.98, foot: -0.93, head: 0.64 },
  wall: 0.93,
  core: 0.84,
  seam: { out: 0.004, inner: 0.95, half: 0.004 },
  eye: { h: 0.75, d: 0.226, collar: 0.074, socket: 0.064, r: 0.046 },
  leg: {
    hose: [
      [0.04, 0.4],
      [0.1, 0.345],
      [0.17, 0.36],
      [0.215, 0.45],
    ],
    hoseWidth: 0.02,
    knee: [
      [0.15, 0.47],
      [0.2, 0.505],
      [0.255, 0.495],
      [0.305, 0.45],
      [0.335, 0.375],
      [0.268, 0.352],
      [0.245, 0.41],
      [0.21, 0.445],
    ],
    kneeHalf: 0.03,
    blade: [
      [0.275, 0.4],
      [0.32, 0.4],
      [0.352, 0.24],
      [0.395, 0],
      [0.378, 0],
      [0.312, 0.2],
    ],
    bladeHalf: 0.016,
  },
  hub: { r: 0.05, h0: 0.37, h1: 0.46 },
  antenna: {
    long: [
      [-0.045, 1.13],
      [-0.045, 1.205],
      [-0.015, 1.232],
      [-0.015, 1.3],
    ],
    short: [
      [-0.075, 1.1],
      [-0.075, 1.185],
    ],
    width: 0.008,
  },
} as const;

/** The gaps the seam leaves for the eye, as heights. */
const EYE_GAP = [
  TURRET.eye.h - TURRET.eye.collar,
  TURRET.eye.h + TURRET.eye.collar,
] as const;

/**
 * A point of the turret's egg: `round` radians from the front towards `+a`,
 * at the share `up` (-1 to 1) of its half height, scaled by `size`.
 */
function eggPoint(round: number, up: number, size = 1): P3 {
  const { egg } = TURRET;
  const c = size * Math.sqrt(Math.max(0, 1 - up * up));
  return [
    egg.a * c * Math.sin(round),
    egg.d * c * Math.cos(round),
    egg.h + egg.half * size * up,
  ];
}

/** The side view of the egg's front edge from `h0` up to `h1`, `n` steps, scaled by `size`: `[d, h]`. */
function eggEdge(h0: number, h1: number, n: number, size: number) {
  const { egg } = TURRET;
  return Array.from({ length: n + 1 }, (_, i): [number, number] => {
    const h = h0 + ((h1 - h0) * i) / n;
    const up = Math.min(1, Math.max(-1, (h - egg.h) / egg.half));
    return [egg.d * Math.sqrt(1 - up * up) * size, egg.h + (h - egg.h) * size];
  });
}

/**
 * The turret: a white egg of thin shells on three legs, with one red eye.
 * - The middle shell is a slim spindle down the front and the back that
 *   closes to a cap on top; a side shell stands open on each flank, and in
 *   the gaps between them the dark works show.
 * - A thin black seam runs down the middle of both faces, broken only by
 *   the eye: a red `lens` (blink group 0, which the breathe bank pulses
 *   slowly) under dark blades, in a black socket in a white collar.
 * - Each leg is a black blade under a white bent knee cover, held by a
 *   hose from the hub under the egg. One points back.
 * - A thin bent antenna stands on the crown with a short one behind it.
 */
const turret: HeroRecipe = ({ k, kitAt, s }) => {
  const T = TURRET;
  const plain = (tint: Rgb) => s.tinted(tint, LAYER.decal);
  const black = plain(TURRET_BLACK);
  const white = plain(WHITE_SHELL);
  const inner = plain(SHELL_INSIDE);
  const steel = plain(HOSE_GREY);

  // The works, seen in the gaps: a dark egg inside the shells.
  kitAt({
    ...ORIGIN,
    along: [ORIGIN.along[0] * (T.egg.a / T.egg.d), 0, 0],
  }).lathe(
    0,
    0,
    Array.from({ length: 9 }, (_, i): [number, number] => {
      const t = -Math.PI / 2 + (Math.PI * i) / 8;
      return [
        i % 8 === 0 ? 0 : T.egg.d * T.core * Math.cos(t),
        T.egg.h + T.egg.half * T.core * Math.sin(t),
      ];
    }),
    12,
    black,
  );

  const { spine, wing } = T;
  const lowUp = (v: number) => -1 + (1 + spine.cap) * v;
  const spineRound = (v: number) =>
    spine.round * (v > 0.75 ? 1 + 0.5 * (v - 0.75) * 4 : 1);
  for (const face of [0, Math.PI]) {
    sheet(
      k,
      (u, v) => eggPoint(face + (2 * u - 1) * spineRound(v), lowUp(v)),
      4,
      8,
      white,
    );
    for (const side of [1, -1] as const)
      sheet(
        k,
        (u, v) =>
          eggPoint(
            face + side * spineRound(v),
            lowUp(v),
            side > 0 ? 1 - (1 - T.core) * u : T.core + (1 - T.core) * u,
          ),
        1,
        8,
        inner,
      );
  }
  // The cap: a whole crown, its rim closed underneath.
  const capUp = (v: number) => 1 - (1 - spine.cap) * (1 - v) ** 1.6;
  sheet(k, (u, v) => eggPoint((2 * u - 1) * Math.PI, capUp(v)), 16, 3, white);
  sheet(
    k,
    (u, v) =>
      eggPoint((2 * u - 1) * Math.PI, spine.cap, T.core + (1 - T.core) * v),
    16,
    1,
    inner,
  );

  // The side shells: an outer face, a grey inner face and a rim.
  const wingUp = (v: number) => wing.foot + (wing.head - wing.foot) * v;
  const wingRound = (v: number) =>
    wing.round * Math.max(0, 1 - (2 * v - 1) ** 4) ** 0.6;
  for (const side of [1, -1] as const) {
    const at = (u: number, v: number, size: number): P3 => {
      const [a, d, h] = eggPoint(
        side * (Math.PI / 2) + (2 * u - 1) * wingRound(v),
        wingUp(v),
        size,
      );
      return [a + side * wing.out, d, h];
    };
    sheet(k, (u, v) => at(u, v, 1), 5, 10, white);
    sheet(k, (u, v) => at(1 - u, v, T.wall), 5, 10, inner);
    sheet(k, (u, v) => at(1, v, 1 - (1 - T.wall) * u), 1, 10, white);
    sheet(k, (u, v) => at(0, v, T.wall + (1 - T.wall) * u), 1, 10, white);
    // The arm that carries it, with two red marks in the gap, and its slot.
    const [a0, a1] = [side * 0.12, side * 0.212];
    for (const h of [T.egg.h - 0.1, T.egg.h + 0.08])
      k.box(a0, a1, -0.05, 0.05, h - 0.03, h + 0.03, steel);
    for (const h of [T.egg.h - 0.1, T.egg.h + 0.08])
      k.box(
        a0 * 1.25,
        a0 * 1.62,
        0.05,
        0.058,
        h - 0.013,
        h + 0.013,
        s.signal(WORKS_RED),
      );
    k.box(
      side * 0.22,
      side * 0.2475,
      -0.075,
      -0.005,
      T.egg.h - 0.008,
      T.egg.h + 0.008,
      steel,
    );
  }

  // The seam, a hair wide, in two runs that leave out the eye.
  const { seam, egg } = T;
  const [foot, crown] = [egg.h - egg.half * 0.93, egg.h + egg.half * 0.985];
  const [out, inn] = [1 + seam.out / egg.d, seam.inner];
  const seamRun = (h0: number, h1: number, face: 1 | -1) =>
    profileAlong(
      kitAt,
      ORIGIN,
      [...eggEdge(h0, h1, 10, out), ...eggEdge(h0, h1, 10, inn).reverse()].map(
        ([d, h]) => [face * d, h] as const,
      ),
      -seam.half,
      seam.half,
      black,
    );
  seamRun(foot, EYE_GAP[0], 1);
  seamRun(EYE_GAP[1], crown, 1);
  seamRun(foot, crown, -1);

  const e = T.eye;
  k.extrude(discOutline(0, e.h, e.collar, 18), 0.12, e.d + 0.006, white);
  k.extrude(discOutline(0, e.h, e.socket, 18), 0.12, e.d + 0.016, black);
  lens(k, s, 0, e.d + 0.016, e.h, e.r, SIGNAL_RED, 0);
  const lensFront = e.d + 0.016 + Math.max(BEZEL_MIN, e.r * BEZEL_SHARE) / 2;
  for (let i = 0; i < 12; i++) {
    const t = (2 * Math.PI * i) / 12;
    const r = e.r * 0.68;
    k.extrude(
      tiltedBar(r * Math.cos(t), e.h + r * Math.sin(t), t, e.r * 0.6, 0.005),
      lensFront - 0.004,
      lensFront + 0.01,
      black,
    );
  }

  k.cylinder(0, 0, T.hub.h0, T.hub.h1, T.hub.r, 10, black);
  for (const yaw of [Math.PI, Math.PI / 3, -Math.PI / 3]) {
    const f = yawed(ORIGIN, 0, 0, yaw);
    const { hose, knee, blade, kneeHalf, bladeHalf, hoseWidth } = T.leg;
    for (let i = 0; i + 1 < hose.length; i++) {
      const [p, q] = [hose[i], hose[i + 1]];
      if (p && q)
        strut(kitAt, f, [0, p[0], p[1]], [0, q[0], q[1]], hoseWidth, steel);
    }
    profileAlong(kitAt, f, blade, -bladeHalf, bladeHalf, black);
    profileAlong(kitAt, f, knee, -kneeHalf, kneeHalf, white);
  }

  for (const rod of [T.antenna.long, T.antenna.short])
    for (let i = 0; i + 1 < rod.length; i++) {
      const [p, q] = [rod[i], rod[i + 1]];
      if (!p || !q) continue;
      const w = T.antenna.width / 2;
      const len = Math.hypot(q[0] - p[0], q[1] - p[1]);
      profileAlong(
        kitAt,
        ORIGIN,
        tiltedBar(
          (p[0] + q[0]) / 2,
          (p[1] + q[1]) / 2,
          Math.atan2(q[1] - p[1], q[0] - p[0]),
          len + (i + 2 < rod.length ? 2 * w : 0),
          2 * w,
        ),
        -w,
        w,
        black,
      );
    }
};

/**
 * The black slab: one plain box over the whole footprint from the floor
 * to its top, exactly 1 : 4 : 9 (0.3 by 1.2 by 2.7 m), a flat matte black
 * and lit. No bevel, no seam, no light: its crisp edges are the whole of
 * it. Every measure is the catalogue's, so it needs no table.
 */
const blackSlab: HeroRecipe = ({ k, s, variant, kind }) => {
  const { hw, d0, d1, top } = heroHalf(kind, variant);
  k.box(-hw, hw, d0, d1, 0, top, s.tinted(SLAB_BLACK));
};

/**
 * The eye panel's measures, in metres, at the original's true size: the
 * faceplate's half width, depth, bottom and own small bevel (a portrait
 * plate of about 3 : 1, 0.116 by 0.346 m, h 1.454 to 1.8, so the eye sits
 * at standing eye height); the name badge at the top (half width,
 * heights, depth, its blue field's `a` range, lift and inset, the
 * margin its second word keeps inside the blue, and how far its words
 * stand proud of their field, 2.5 mm, a sixth of the letters' height), sized so both words keep
 * the 3 mm pixel floor; the eye (its height, the black bezel disc's
 * radius and depth, the lens radius and its ring's tube, so the ring is
 * 96 mm across round a 74 mm glass as on the original, the red dome's
 * radius and how far it stands out of the bezel, the yellow centre dot's
 * radius and reach); and the grille at the foot of the plate (half width,
 * heights, backing depth, the slats' count, first height, pitch, height,
 * depth and how far in from the backing's ends they stop).
 */
const EYE_PANEL = {
  half: 0.058,
  body: 0.022,
  depth: 0.03,
  frame: { wide: 0.006, front: 0.036, sill: 1.533 },
  bottom: 1.454,
  bevel: 0.003,
  badge: {
    half: 0.046,
    h0: 1.766,
    h1: 1.788,
    depth: 0.003,
    blue: [-0.043, -0.002],
    lift: 0.001,
    inset: 0.003,
    margin: 0.0025,
    ink: 0.0025,
  },
  eye: {
    h: 1.6,
    bezelR: 0.053,
    ring: 0.007,
    bezelIn: 0.046,
    bezel: 0.009,
    r: 0.037,
    tube: 0.0055,
    domeR: 0.022,
    domeOut: 0.018,
    dotR: 0.005,
    dotOut: 0.02,
  },
  grille: {
    half: 0.052,
    h0: 1.458,
    h1: 1.529,
    back: 0.002,
    slats: 7,
    first: 1.4625,
    pitch: 0.0095,
    slat: 0.0062,
    slatDepth: 0.002,
    slatInset: 0.003,
  },
} as const;

/**
 * The eye panel, flush on its wall at the original's true size: a small
 * portrait plate (d 0 to 0.03, h 1.454 to the top, 0.116 m wide), black in
 * a thin frame of brushed silver, and on it, from the top down:
 * - a black name badge with a blue field on its left half, its two words
 *   (`MARKS.panelName`) split between them as the original splits them:
 *   the first on the blue, the second on the black, both in `BADGE_INK`
 *   2.5 mm proud of their field (`badge.ink`) and at one pixel size, so the two read at the same height;
 * - the eye at standing eye height (h 1.6): a silver ring round a black
 *   bezel, a `lens` of dark red glass (r 0.037, on a thinner ring than
 *   `BEZEL_MIN` so it fits the plate as the original's does), a smaller
 *   bright red dome standing out of its middle, and a small yellow dot at
 *   its very middle, all in blink group 0 so the whole eye breathes as one;
 * - under a silver sill a speaker grille of seven silver slats on a black
 *   backing.
 */
const eyePanel: HeroRecipe = ({ k, s, variant, kind }) => {
  const P = EYE_PANEL;
  const { top } = heroHalf(kind, variant);
  const face = P.depth;
  const black = s.tinted(BEZEL_BLACK);
  const silver = s.tinted(FACEPLATE_SILVER, LAYER.metal);
  k.bevelBox(-P.half, P.half, 0, P.body, P.bottom, top, P.bevel, silver);
  // The black face, and the silver frame and sill standing round it.
  const F = P.frame;
  const inner = P.half - F.wide;
  k.box(
    -inner,
    inner,
    P.body - 0.004,
    face,
    P.bottom + F.wide,
    top - F.wide,
    black,
  );
  for (const side of [-1, 1] as const)
    k.box(
      side * inner,
      side * P.half,
      P.body - 0.004,
      F.front,
      P.bottom + F.wide,
      top - F.wide,
      silver,
    );
  for (const h of [P.bottom, F.sill, top - F.wide])
    k.box(-P.half, P.half, P.body - 0.004, F.front, h, h + F.wide, silver);
  const b = P.badge;
  const [blue0, blue1] = b.blue;
  k.box(-b.half, b.half, face, face + b.depth, b.h0, b.h1, black);
  k.box(
    blue0,
    blue1,
    face + b.depth,
    face + b.depth + b.lift,
    b.h0 + b.inset,
    b.h1 - b.inset,
    s.tinted(BADGE_BLUE),
  );
  // The badge's words: both at the one pixel size that fits the first
  // into the blue field and the second on the black right of it,
  // both centred on the badge's height.
  const [first = "", second = ""] = MARKS.panelName;
  const ink = s.tinted(BADGE_INK);
  const mid = (b.h0 + b.h1) / 2;
  const wide = (word: string, a0: number, a1: number) =>
    fit(textRows(word), a0, a1, b.h0 + b.inset, b.h1 - b.inset).px;
  const px = Math.min(
    wide(first, blue0 + b.margin, blue1 - b.margin),
    wide(second, blue1 + 0.001, b.half - 0.001),
  );
  markLines(
    k,
    first,
    [blue0 + b.margin, blue1 - b.margin, mid - 2.5 * px, mid + 2.5 * px],
    face + b.depth + b.lift + b.ink,
    ink,
  );
  const blackMid = (blue1 + b.half) / 2;
  const half = ((textRows(second)[0]?.length ?? 0) * px) / 2;
  markLines(
    k,
    second,
    [blackMid - half, blackMid + half, mid - 2.5 * px, mid + 2.5 * px],
    face + b.depth + b.ink,
    ink,
  );
  // The eye: the silver ring, the bezel disc in it, the lens seated on it, the dome and the dot.
  const e = P.eye;
  const front = face + e.bezel;
  k.extrude(discOutline(0, e.h, e.bezelR, 24), P.body, face + e.ring, silver);
  k.extrude(discOutline(0, e.h, e.bezelIn, 24), face, front, black);
  lens(k, s, 0, front + e.tube, e.h, e.r, GLASS_RED, 0, "front", e.tube);
  k.extrude(
    discOutline(0, e.h, e.domeR, LENS_SIDES),
    front,
    front + e.domeOut,
    s.blink(SIGNAL_RED, 0),
  );
  k.extrude(
    discOutline(0, e.h, e.dotR, 8),
    front,
    front + e.dotOut,
    s.blink(LENS_YELLOW, 0),
  );
  const g = P.grille;
  const slat = silver;
  k.box(-g.half, g.half, face, face + g.back, g.h0, g.h1, black);
  for (let i = 0; i < g.slats; i++) {
    const h = g.first + i * g.pitch;
    k.box(
      -g.half + g.slatInset,
      g.half - g.slatInset,
      face + g.back,
      face + g.back + g.slatDepth,
      h,
      h + g.slat,
      slat,
    );
  }
};

/**
 * The photograph on the photo console's screen, one letter a pixel: a dark
 * brown room with a bright window at the left, a doorway with a round
 * mirror at the right and a table with a few pale things on it. A dot
 * leaves the glass dark, which rounds the tube's corners.
 */
const CONSOLE_PHOTO: readonly string[] = [
  "...kkkkkkkkkkkkkkkkkkkkk...",
  ".kkkkkkkkbbbbbbbbbbbbbkkkk.",
  "kkkkkkkbbbbbbbbbbbbbbbbkkkk",
  "kkooooobbbbbbbbbbkkkkkkbbkk",
  "kkoyyyyoobbbbbbbbkddddkbbkk",
  "kkoywwwyyobbbbbbbkdyydkbbbk",
  "kkoywwwwyyobbbbbbkymmykbbbk",
  "kkoywwwwwyobbbbbbkymwykbbbk",
  "kkoywwwwwyobbbbbbkdyydkbbbk",
  "kkoywwwwwyobbbbbbkddddkbbbk",
  "kkoywwwwyyobbbbbbkddddkbbbk",
  "kkoyywwyyoobbbbbbkdoddkbbbk",
  "kkooyyyyoobbbkkkbkdoodkbbkk",
  "kkbooooobbbbkoookkdoodkbbkk",
  "kkbbbbbbbbbbkoyokkddddkbkkk",
  "kkbbbbbkkkkkkoookkkkkkkkkkk",
  "kkkkkkkddoddddddddyydddkkkk",
  "kkkkddoooyywodddoowyoodddkk",
  "kkddddoyywwyoddddoooodddddk",
  "kdddddddooodddddddddddddddk",
  ".kddddddddddddddddddddddkk.",
  "...kkkkkkkkkkkkkkkkkkkkk...",
];

/** The tones of `CONSOLE_PHOTO`, by letter. */
const PHOTO_TONES: Readonly<Record<string, Rgb>> = {
  k: [0.05, 0.045, 0.06],
  d: [0.13, 0.09, 0.075],
  b: [0.23, 0.17, 0.14],
  o: [0.5, 0.33, 0.18],
  y: [0.64, 0.53, 0.33],
  w: [0.74, 0.7, 0.58],
  m: [0.4, 0.5, 0.62],
};

/** The readout under the picture: three words of bars too small to read. */
const CONSOLE_READOUT: readonly string[] = [
  "#.#.###.#.##.###...##.#.###.##.#...#.###.##.#.#",
  "###.#.#.##.#.###...#.##.###.#.##...###.#.##.###",
];

/**
 * The photo console's measures, in metres (`a` along the wall, `d` out,
 * `h` up). The machine is a pile of dark boxes on a wooden desk:
 * - `desk`: its top's height, thickness and half width, and its pedestals'
 *   inner edge;
 * - `foot`: the low units under the case, the left one with two small blue
 *   screens and the right one with a strip of green;
 * - `case`: the big box with the tube: its span, its front and height
 *   band; `frame` the raised plate round the tube, `tube` the glass (the
 *   pixel size of `CONSOLE_PHOTO` gives its size) and its middle;
 * - `column`: the strip at the case's right, with the grille, the lit
 *   panel and the keys;
 * - `lid`: the printer on top with its slot;
 * - `gauges`: the two dial boxes at the upper right;
 * - `badge`: the small plate under the tube.
 */
const PHOTO_CONSOLE = {
  desk: { h: 0.72, t: 0.05, half: 0.88, knee: 0.42 },
  foot: { d: 0.68, h0: 0.72, h1: 0.87 },
  case: { a0: -0.46, a1: 0.5, d0: 0.08, d: 0.6, h0: 0.87, h1: 1.57 },
  frame: { a0: -0.42, a1: 0.2, h0: 1.0, h1: 1.53, proud: 0.022 },
  tube: { a: -0.11, h: 1.265, px: 0.0205 },
  column: { a0: 0.24, a1: 0.47 },
  lid: { d: 0.62, h0: 1.585, h1: 1.88 },
  gauges: { a0: 0.54, a1: 0.76, d0: 0.24, d: 0.56, hs: [1.36, 1.6], h: 0.2 },
  badge: { a0: -0.21, a1: -0.01, h0: 0.915, h1: 0.965 },
} as const;

/**
 * The photo console: a machine for looking into a photograph, a pile of
 * dark boxes on a wooden desk against its wall.
 * - The big case holds a tube with rounded corners in a raised frame. On
 *   it stands a photograph in warm browns (`CONSOLE_PHOTO`) under a blue grid and
 *   a pale cross, with a small readout below, all `s.glow` and steady.
 * - At the case's right a grille, a panel of amber bars and a field of
 *   keys, over them two dial boxes. On top the printer, amber bars under
 *   its slot and a print hanging out of it. At the left a camera on a
 *   post over a block with sockets.
 * - The low units under the case carry two blue screens and a green strip.
 *   The amber bars, the two screens and the strip blink in groups 0 to 5
 *   of the status bank.
 * - The console's lower-case wordmark (`MARKS.deskBadge`) is printed in
 *   `DESK_BADGE_INK` on the small pale plate under the tube.
 */
const photoConsole: HeroRecipe = ({ k, kitAt, s, variant, kind }) => {
  const C = PHOTO_CONSOLE;
  const { d1 } = heroHalf(kind, variant);
  const plain = (tint: Rgb) => s.tinted(tint, LAYER.decal);
  const shell = plain(CONSOLE_DARK);
  const shellEdge = plain(CONSOLE_EDGE);
  const black = plain(BEZEL_BLACK);
  const wood = s.tinted(DESK_BROWN);
  const woodDark = s.tinted(shade(DESK_BROWN, 0.7));

  // The desk: a top on two pedestals with drawers, open at the knees.
  const D = C.desk;
  k.bevelBox(-D.half, D.half, 0, d1 - 0.01, D.h - D.t, D.h, 0.008, wood);
  k.box(-D.knee, D.knee, 0.04, 0.08, 0.25, D.h - D.t, woodDark);
  for (const side of [1, -1] as const) {
    const [a0, a1] = [side * D.knee, side * (D.half - 0.03)];
    k.box(a0, a1, 0.02, d1 - 0.06, 0.05, D.h - D.t, wood);
    k.box(a0, a1, 0.04, d1 - 0.1, 0, 0.05, black);
    for (const [h0, h1] of [
      [0.08, 0.34],
      [0.36, 0.5],
      [0.52, 0.65],
    ] as const) {
      k.box(
        a0 + side * 0.02,
        a1 - side * 0.02,
        d1 - 0.062,
        d1 - 0.046,
        h0,
        h1,
        woodDark,
      );
      const am = (a0 + a1) / 2;
      k.box(
        am - 0.05,
        am + 0.05,
        d1 - 0.048,
        d1 - 0.034,
        h1 - 0.05,
        h1 - 0.036,
        s.metal,
      );
    }
  }

  // The low units under the case.
  const F = C.foot;
  const B = C.case;
  k.box(B.a0 - 0.03, B.a1 + 0.03, 0.1, F.d - 0.06, F.h0, F.h1, shell);
  k.bevelBox(
    B.a0 + 0.01,
    0.02,
    0.3,
    F.d + 0.02,
    F.h0,
    F.h1 - 0.015,
    0.008,
    shellEdge,
  );
  for (const [i, a] of [-0.33, -0.12].entries()) {
    k.box(
      a - 0.075,
      a + 0.075,
      F.d,
      F.d + 0.03,
      F.h0 + 0.03,
      F.h1 - 0.03,
      black,
    );
    k.panel(
      a - 0.06,
      a + 0.06,
      F.d + 0.03 + DECAL_LIFT,
      F.h0 + 0.042,
      F.h1 - 0.042,
      s.blink(TUBE_BLUE, 4 + i),
    );
  }
  k.box(
    0.05,
    B.a1 + 0.01,
    F.d - 0.07,
    F.d - 0.045,
    F.h0 + 0.025,
    F.h1 - 0.045,
    black,
  );
  k.panel(
    0.07,
    B.a1 - 0.01,
    F.d - 0.045 + DECAL_LIFT,
    F.h0 + 0.04,
    F.h1 - 0.06,
    s.blink(STRIP_GREEN, 3),
  );

  // The case, the frame round the tube and the picture on it.
  k.bevelBox(B.a0, B.a1, B.d0, B.d, B.h0, B.h1, 0.012, shell);
  const R = C.frame;
  k.bevelBox(
    R.a0,
    R.a1,
    B.d - 0.02,
    B.d + R.proud,
    R.h0,
    R.h1,
    0.01,
    shellEdge,
  );
  const T = C.tube;
  const half = ((CONSOLE_PHOTO[0]?.length ?? 0) * T.px) / 2;
  const tall = (CONSOLE_PHOTO.length * T.px) / 2;
  const cut = 0.05;
  const round = (r: number): [number, number][] => [
    [T.a - half - r, T.h - tall + cut],
    [T.a - half + cut, T.h - tall - r],
    [T.a + half - cut, T.h - tall - r],
    [T.a + half + r, T.h - tall + cut],
    [T.a + half + r, T.h + tall - cut],
    [T.a + half - cut, T.h + tall + r],
    [T.a - half + cut, T.h + tall + r],
    [T.a - half - r, T.h + tall - cut],
  ];
  const glassD = B.d + R.proud + 0.008;
  k.extrude(round(0.016), B.d, glassD, black);
  const picD = glassD + 0.008;
  pixelPanel(k, CONSOLE_PHOTO, T.a - half, T.h + tall, T.px, picD, (ch) => {
    const tone = PHOTO_TONES[ch];
    return tone ? s.glow(tone) : null;
  });
  const gridD = picD + 0.006;
  const line = (
    a0: number,
    a1: number,
    h0: number,
    h1: number,
    tint: Rgb,
    d: number,
  ) => {
    k.panel(a0, a1, d, h0, h1, s.glow(tint));
  };
  const [gw, gh] = [half - 0.004, tall - 0.004];
  for (let i = -3; i <= 3; i++) {
    if (i === 0) continue;
    const a = T.a + (i * half * 2) / 8;
    line(a - 0.0025, a + 0.0025, T.h - gh, T.h + gh, GRID_BLUE, gridD);
    if (Math.abs(i) < 3) {
      const h = T.h + (i * tall * 2) / 6;
      line(T.a - gw, T.a + gw, h - 0.0025, h + 0.0025, GRID_BLUE, gridD);
    }
  }
  const crossD = gridD + 0.005;
  line(T.a - 0.0045, T.a + 0.0045, T.h - gh, T.h + gh, CROSS_PALE, crossD);
  line(T.a - gw, T.a + gw, T.h - 0.0045, T.h + 0.0045, CROSS_PALE, crossD);
  const rpx = 0.0085;
  pixelPanel(
    k,
    CONSOLE_READOUT,
    T.a - ((CONSOLE_READOUT[0]?.length ?? 0) * rpx) / 2,
    T.h - tall + 0.075,
    rpx,
    crossD - 0.002,
    (ch) => (ch === "#" ? s.glow(READOUT_CYAN) : null),
  );
  const P = C.badge;
  k.box(
    P.a0 - 0.012,
    P.a1 + 0.012,
    B.d - 0.002,
    B.d + 0.008,
    P.h0 - 0.01,
    P.h1 + 0.01,
    plain(CASING_CREAM),
  );
  markLines(
    k,
    MARKS.deskBadge,
    [P.a0, P.a1, P.h0, P.h1],
    B.d + 0.008 + DECAL_LIFT,
    plain(DESK_BADGE_INK),
  );

  // The column: the grille, the panel of amber bars and the keys.
  const { a0: c0, a1: c1 } = C.column;
  k.box(c0, c1, B.d - 0.002, B.d + 0.01, 1.22, 1.53, black);
  for (let i = 0; i < 9; i++) {
    const h = 1.24 + i * 0.031;
    k.box(
      c0 + 0.015,
      c1 - 0.015,
      B.d + 0.008,
      B.d + 0.022,
      h,
      h + 0.016,
      shellEdge,
    );
  }
  k.box(c0, c1, B.d - 0.002, B.d + 0.014, 0.9, 1.2, black);
  const bar = (a0: number, a1: number, h: number, d: number, group: number) => {
    k.panel(a0, a1, d + DECAL_LIFT, h, h + 0.014, s.blink(BAR_AMBER, group));
  };
  bar(c0 + 0.12, c0 + 0.18, 1.165, B.d + 0.014, 0);
  bar(c0 + 0.12, c0 + 0.18, 1.142, B.d + 0.014, 1);
  bar(c0 + 0.05, c0 + 0.18, 1.112, B.d + 0.014, 2);
  for (let row = 0; row < 4; row++)
    for (let col = 0; col < 5; col++) {
      const a = c0 + 0.031 + col * 0.042;
      const h = 0.925 + row * 0.042;
      k.box(
        a - 0.014,
        a + 0.014,
        B.d + 0.012,
        B.d + 0.028,
        h - 0.014,
        h + 0.014,
        shellEdge,
      );
    }

  // The printer on top: a chamfered box, its slot and the print in it.
  const L = C.lid;
  profileAlong(
    kitAt,
    ORIGIN,
    [
      [0.1, L.h0],
      [L.d, L.h0],
      [L.d, L.h1 - 0.09],
      [L.d - 0.07, L.h1],
      [0.1, L.h1],
    ],
    B.a0 + 0.01,
    B.a1 - 0.01,
    shellEdge,
  );
  k.box(
    B.a0 + 0.02,
    B.a1 - 0.02,
    0.12,
    B.d - 0.02,
    B.h1 - 0.01,
    L.h0 + 0.01,
    black,
  );
  k.box(-0.32, 0.3, L.d - 0.002, L.d + 0.012, 1.69, 1.745, black);
  k.box(-0.13, 0.07, L.d + 0.01, L.d + 0.024, 1.635, 1.72, plain(PRINT_WHITE));
  k.box(
    -0.115,
    0.055,
    L.d + 0.014,
    L.d + 0.034,
    1.655,
    1.708,
    plain(PRINT_TONE),
  );
  bar(-0.4, -0.35, 1.625, L.d, 0);
  bar(-0.32, -0.16, 1.625, L.d, 1);
  bar(0.12, 0.3, 1.625, L.d, 2);
  k.box(0.38, 0.43, L.d - 0.002, L.d + 0.012, 1.62, 1.66, black);

  // The dial boxes at the upper right, each with a face, ticks and a hand.
  const G = C.gauges;
  const am = (G.a0 + G.a1) / 2;
  k.box(B.a1 - 0.01, G.a0 + 0.02, 0.28, 0.42, 1.3, 1.78, black);
  G.hs.forEach((h0, i) => {
    k.bevelBox(G.a0, G.a1, G.d0, G.d, h0, h0 + G.h, 0.01, shell);
    const h = h0 + G.h / 2;
    k.extrude(
      discOutline(am, h, 0.082, 16),
      G.d - 0.002,
      G.d + 0.01,
      shellEdge,
    );
    k.extrude(discOutline(am, h, 0.073, 16), G.d, G.d + 0.02, black);
    const mark = plain(DIAL_MARK);
    for (let j = 0; j < 8; j++) {
      const t = (j * Math.PI) / 4;
      k.extrude(
        tiltedBar(
          am + 0.06 * Math.cos(t),
          h + 0.06 * Math.sin(t),
          t,
          0.014,
          0.005,
        ),
        G.d + 0.01,
        G.d + 0.03,
        mark,
      );
    }
    const t = i === 0 ? 0.7 : 1.9;
    k.extrude(
      tiltedBar(
        am + 0.02 * Math.cos(t),
        h + 0.02 * Math.sin(t),
        t,
        0.06,
        0.007,
      ),
      G.d + 0.01,
      G.d + 0.034,
      mark,
    );
  });

  // The left: a block with sockets on the case, a grey box and the camera.
  const [j0, j1] = [-0.57, B.a0 + 0.01];
  k.box(j0, j1, 0.2, 0.54, 0.98, 1.42, shellEdge);
  for (const h of [1.04, 1.13, 1.22, 1.31])
    k.extrude(discOutline(-0.515, h, 0.022, 10), 0.53, 0.552, s.metal);
  k.bevelBox(
    -0.78,
    j0 + 0.005,
    0.24,
    0.58,
    1.06,
    1.26,
    0.01,
    plain(CONSOLE_GREY),
  );
  k.extrude(discOutline(-0.68, 1.165, 0.03, 10), 0.57, 0.592, black);
  k.bevelBox(-0.8, -0.5, 0.22, 0.556, 1.33, 1.46, 0.02, shell);
  k.bevelBox(-0.77, -0.52, 0.2, 0.5, 1.45, 1.55, 0.02, shell);
  k.extrude(discOutline(-0.7, 1.47, 0.058, 14), 0.5, 0.6, black);
  k.extrude(discOutline(-0.7, 1.47, 0.042, 14), 0.59, 0.612, s.metal);
  k.extrude(discOutline(-0.7, 1.47, 0.028, 14), 0.6, 0.624, black);
  // The post behind it, ribbed, up from the desk.
  k.cylinder(-0.68, 0.15, D.h, 1.86, 0.03, 10, s.metal);
  for (let i = 0; i < 5; i++)
    k.cylinder(
      -0.68,
      0.15,
      1.6 + i * 0.05,
      1.622 + i * 0.05,
      0.04,
      10,
      s.metal,
    );
  k.box(-0.715, -0.64, 0.14, 0.24, 1.36, 1.44, black);

  // What stands about on the desk: a square bottle, a glass, prints.
  const glass = plain(BOTTLE_GREY);
  k.box(0.62, 0.74, 0.5, 0.62, D.h, D.h + 0.09, plain(WHISKY));
  k.bevelBox(0.62, 0.74, 0.5, 0.62, D.h + 0.09, D.h + 0.2, 0.02, glass);
  k.box(0.64, 0.72, 0.61, 0.63, D.h + 0.045, D.h + 0.13, plain(PRINT_WHITE));
  k.cylinder(0.68, 0.56, D.h + 0.19, D.h + 0.25, 0.022, 10, glass);
  k.cylinder(0.68, 0.56, D.h + 0.25, D.h + 0.285, 0.027, 10, black);
  k.lathe(
    0.68,
    0.76,
    [
      [0, D.h],
      [0.034, D.h],
      [0.04, D.h + 0.085],
      [0.034, D.h + 0.085],
      [0.03, D.h + 0.035],
      [0, D.h + 0.035],
    ],
    8,
    glass,
  );
  [
    [-0.66, 0.72, 0.3],
    [-0.56, 0.78, -0.25],
    [-0.7, 0.6, -0.1],
  ].forEach(([a = 0, d = 0, yaw = 0], i) => {
    const kp = kitAt(yawed(ORIGIN, a, d, yaw));
    const h = D.h + 0.011 * (i + 1);
    kp.box(-0.055, 0.055, -0.045, 0.045, D.h, h, plain(PRINT_WHITE));
    kp.box(-0.045, 0.045, -0.03, 0.037, h - 0.002, h + 0.01, plain(PRINT_TONE));
  });
};

/** How far a small status light stands out of its face, in metres. */
const LIGHT_DEPTH = 0.01;

/**
 * The laser desk's measures, in metres, after the film's frames.
 * - The desk: its top's depth range, underside and top, the legs' inset and
 *   half side, the rails' height band.
 * - The terminal, one cream machine: the `deck` in its side view, the
 *   keyboard's place on the deck's slope (`keys`), the head's front case and
 *   its narrower back, the bezel round the glass (its outer edge, its front
 *   edge and how far it stands out), the glass, the text's pixel size and
 *   places and the mark's; and the side unit with its green readout.
 * - The stool's place.
 * - The laser: its place, the turned `pedestal` (`[radius, height]`) that it
 *   and the beam line share, the red band, the `axis` height, the parts of
 *   the barrel along `d` (`barrel`: radius, from, to), the lens and the
 *   violet ring round it, the black `works`, the block and the rods on them.
 * - The beam: how far into the lens it starts, and its width. It runs level
 *   to the stool's back.
 * - The `line`: the long tube that feeds the laser from the left (its parts
 *   along `a`: radius, from, to) and its pedestal's place.
 * - The control box on its post, and the instrument rack in the corner.
 */
export const LASER_DESK = {
  desk: { d0: -0.3, d1: 0.5, under: 0.7, top: 0.74, leg: 0.05, legHalf: 0.02 },
  rails: { h0: 0.12, h1: 0.15 },
  deck: {
    a0: 0.06,
    a1: 0.74,
    side: [
      [-0.27, 0.74],
      [0.46, 0.74],
      [0.46, 0.765],
      [0.2, 0.805],
      [-0.27, 0.805],
    ],
  },
  keys: {
    a0: 0.17,
    d0: 0.44,
    pitch: 0.033,
    deep: 0.042,
    gap: 0.006,
    tall: 0.008,
  },
  monitor: { a0: 0.1, a1: 0.7, d0: -0.04, d1: 0.16, h0: 0.82, top: 1.21 },
  monitorBack: { a0: 0.17, a1: 0.63, d0: -0.25, top: 1.13 },
  bezel: { out: 0.01, rim: 0.022, d: 0.205, cut: 0.03 },
  screen: { a0: 0.15, a1: 0.65, h0: 0.855, h1: 1.17, depth: 0.004 },
  text: { px: 0.005, a0: 0.2, top: 1.12, gap: 0.01, indent: 0.015 },
  mark: { px: 0.004, a1: 0.62, h0: 0.89, pad: 0.005, line: 0.003 },
  unit: { a0: 0.8, a1: 1.14, d0: -0.2, d1: 0.34, top: 0.9 },
  readout: { a0: 1.02, a1: 1.09, h0: 0.845, h1: 0.87 },
  stool: { a: 0.4, d: 0.62 },
  laser: { a: 0.4, d: 1.3 },
  foot: { r: 0.16, h: 0.035 },
  pedestal: [
    [0.118, 0.034],
    [0.108, 0.115],
    [0.096, 0.13],
    [0.052, 0.135],
    [0.048, 0.43],
    [0.038, 0.44],
    [0.036, 0.76],
  ],
  band: { r: 0.043, h0: 0.57, h1: 0.6 },
  axis: 0.86,
  barrel: {
    nose: [0.1, 1.142, 1.165],
    tube: [0.064, 1.16, 1.23],
    collar: [0.08, 1.185, 1.205],
    rear: [0.09, 1.395, 1.415],
    plate: [0.074, 1.41, 1.428],
    knob: [0.026, 1.42, 1.465],
  },
  lensR: 0.052,
  halo: { r: 0.088, d0: 1.134, d1: 1.146 },
  works: { half: 0.098, d0: 1.225, d1: 1.4, h0: 0.755, h1: 0.965 },
  block: { half: 0.066, d0: 1.245, d1: 1.37, h1: 1.05 },
  rods: [
    [-0.036, 1.285, 1.31],
    [0.03, 1.33, 1.25],
  ],
  rod: 0.011,
  can: { r: 0.026, h0: 1.17, h1: 1.27 },
  beam: { into: 0.005, width: 0.022 },
  line: {
    glass: [0.068, -1.0, 0.12],
    collars: [
      [0.086, -1.03, -0.96],
      [0.086, -0.5, -0.43],
      [0.086, 0.06, 0.13],
    ],
    ends: [
      [0.045, -1.15, -1.02],
      [0.034, 0.12, 0.31],
    ],
    foot: -0.73,
  },
  control: { a0: 0.58, a1: 0.8, d0: 1.28, d1: 1.42, h0: 0.7, h1: 0.88 },
  controlPost: { a: 0.69, d: 1.35, r: 0.025, foot: 0.07 },
  controlLights: { a0: 0.615, pitch: 0.055, w: 0.035, h0: 0.82, h1: 0.848 },
  buttons: { a0: 0.61, pitch: 0.035, w: 0.022, h0: 0.75, h1: 0.772, n: 5 },
  card: { a0: 0.62, a1: 0.74, d0: 1.34, d1: 1.35, h1: 0.96 },
  rack: {
    a: 1.01,
    d: 1.31,
    half: 0.17,
    deep: 0.15,
    post: 0.024,
    h0: 0.05,
    h1: 1.36,
    top: 2.12,
    shelf: 1.72,
  },
} as const;

/** The black of the laser's works: machined parts, not rubber. */
export const WORKS_BLACK: Rgb = [0.09, 0.09, 0.1];

/** The violet ring round the laser's lens. */
const HALO_VIOLET: Rgb = [0.24, 0.2, 0.95];

/** The instrument rack's paint, and its instruments' black faces. */
const RACK_BLUE: Rgb = [0.31, 0.37, 0.43];
const RACK_FACE: Rgb = [0.07, 0.075, 0.085];

/** The hoses of the laser: black cables and one tan air hose. */
export const CABLE_BLACK: Rgb = [0.07, 0.07, 0.075];
const HOSE_TAN: Rgb = [0.72, 0.55, 0.38];

/** The terminal's keys: dark ones, the pale ones at the left and the red one among them. */
const KEY_WELL: Rgb = [0.03, 0.03, 0.035];
const KEY_DARK: Rgb = [0.17, 0.17, 0.19];
const KEY_PALE: Rgb = [0.7, 0.69, 0.64];

/** A place on the panel texture clear of its lines. */
const EVEN = [0.2, 0.2] as const;

/** A four-cornered face, counter-clockwise from outside, in one even tone: too small for the texture's lines. */
function evenFace(k: Kit, p: P3, q: P3, r: P3, t: P3, s: Surface): void {
  k.facet(p, q, r, s, EVEN);
  k.facet(p, r, t, s, EVEN);
}

/** A hose or cable through `points`, square in section and `width` thick. */
function run(
  kitAt: KitAt,
  points: readonly P3[],
  width: number,
  s: Surface,
): void {
  points.slice(1).forEach((q, i) => {
    const p = points[i];
    if (p) strut(kitAt, ORIGIN, p, q, width, s);
  });
}

/**
 * The laser desk, standing free: `d` from -1.5 to 1.5, its front at `+d`,
 * after the film's laser bay: the laser stands on the floor behind the
 * person at the terminal and fires into their back.
 * - A lab table: a thin light-grey top over `a` -1.2 to 1.2 on four slim
 *   legs with rails low down. The top from `a` -1.1 to -0.35 stays clear,
 *   and so does the space under it: they are the catalogue's surface and
 *   under space.
 * - The terminal (`terminal`) on its right, facing `+d`.
 * - A lab stool facing the terminal (`-d`), its back towards the laser.
 * - The laser (`laserHead`), right behind the stool, its lens at a sitter's
 *   mid back. A cyan beam runs level along `-d` from inside the lens to the
 *   rear face of the stool's back, where a sitter's back would be.
 * - On the laser's left the long tube that feeds it lies on a pedestal of
 *   its own, low enough that the desk's top is seen over it. On its right a
 *   cream control box on a blue post, its three status lights, a row of
 *   buttons and a white card turned to the front; and in the corner the
 *   instrument rack (`instrumentRack`), which takes the model to its
 *   catalogue top. Cables hang from the rack to the laser.
 * Lights: the lens is blink group 0, the beam group 1 and the control
 * box's lights groups 2 to 4, all in the breathe bank. The screen's text,
 * the readout, the ring round the lens and the rack's lamps are steady.
 */
const laserDesk: HeroRecipe = ({ k, kitAt, s, variant, kind }) => {
  const L = LASER_DESK;
  const { hw } = heroHalf(kind, variant);
  // The table.
  const D = L.desk;
  k.bevelBox(-hw, hw, D.d0, D.d1, D.under, D.top, 0.008, s.tinted(DESK_GREY));
  const legA = hw - D.leg;
  const legDs = [D.d0 + D.leg, D.d1 - D.leg] as const;
  const q = D.legHalf;
  for (const a of [-legA, legA])
    for (const d of legDs)
      k.box(a - q, a + q, d - q, d + q, 0, D.under, s.metal);
  const R = L.rails;
  for (const a of [-legA, legA])
    k.box(a - q, a + q, legDs[0] + q, legDs[1] - q, R.h0, R.h1, s.metal);
  k.box(-legA + q, legA - q, legDs[0] - q, legDs[0] + q, R.h0, R.h1, s.metal);
  terminal(k, kitAt, s);
  // The stool, pulled in to the terminal, its back to the laser.
  labStool(kitAt, ORIGIN, s, L.stool.a, L.stool.d, 2);
  laserHead(k, kitAt, s);
  // The beam: one level line of light along -d, from inside the lens to the
  // rear face of the stool's back.
  const { a: la, d: ld } = L.laser;
  const H = L.axis;
  const w = L.beam.width / 2;
  k.box(
    la - w,
    la + w,
    L.stool.d - LAB_STOOL.back.d0,
    L.halo.d0 + L.beam.into,
    H - w,
    H + w,
    s.blink(BEAM_CYAN, 1),
  );
  // The tube that feeds the laser, on its pedestal.
  const N = L.line;
  const along = (
    [r, a0, a1]: readonly [number, number, number],
    ink: Surface,
  ) => {
    k.cylinderAlong(a0, a1, ld, H, r, 12, ink);
  };
  along(N.glass, s.tinted(LINE_WHITE));
  for (const c of N.collars) along(c, s.tinted(WORKS_BLACK));
  for (const e of N.ends) along(e, s.tinted(STAINLESS, LAYER.metal));
  pedestal(k, s, N.foot, ld);
  // The control box on its blue post, its lights, buttons and card.
  const CP = L.controlPost;
  const CB = L.control;
  k.cylinder(CP.a, CP.d, 0, 0.02, CP.foot, 10, s.dark);
  k.cylinder(CP.a, CP.d, 0.02, CB.h0, CP.r, 8, s.tinted(POST_BLUE), false);
  k.bevelBox(
    CB.a0,
    CB.a1,
    CB.d0,
    CB.d1,
    CB.h0,
    CB.h1,
    0.01,
    s.tinted(CONTROL_CREAM),
  );
  const CL = L.controlLights;
  [STATUS_GREEN, STATUS_AMBER, SIGNAL_RED].forEach((tint, i) => {
    const a = CL.a0 + i * CL.pitch;
    k.box(
      a,
      a + CL.w,
      CB.d1,
      CB.d1 + LIGHT_DEPTH,
      CL.h0,
      CL.h1,
      s.blink(tint, 2 + i),
    );
  });
  const BT = L.buttons;
  for (let i = 0; i < BT.n; i++) {
    const a = BT.a0 + i * BT.pitch;
    k.box(a, a + BT.w, CB.d1, CB.d1 + LIGHT_DEPTH, BT.h0, BT.h1, s.dark);
  }
  const CD = L.card;
  k.box(CD.a0, CD.a1, CD.d0, CD.d1, CB.h1, CD.h1, s.tinted(STOOL_WHITE));
  instrumentRack(kitAt, s);
  // The cables that hang from the rack to the laser, and the hose from the
  // laser to the control box's foot.
  const black = s.tinted(CABLE_BLACK);
  run(
    kitAt,
    [
      [0.86, 1.2, 2.1],
      [0.78, 1.22, 1.72],
      [0.66, 1.25, 1.36],
      [0.53, 1.28, 1.12],
      [0.45, 1.3, 1.03],
    ],
    0.016,
    black,
  );
  run(
    kitAt,
    [
      [0.86, 1.42, 1.2],
      [0.76, 1.44, 1.06],
      [0.62, 1.43, 1.02],
      [0.49, 1.38, 0.95],
    ],
    0.014,
    black,
  );
  run(
    kitAt,
    [
      [la + 0.04, ld - 0.04, 0.77],
      [la + 0.13, ld - 0.06, 0.66],
      [la + 0.19, ld - 0.05, 0.46],
      [la + 0.2, ld - 0.02, 0.22],
      [la + 0.25, ld + 0.02, 0.02],
    ],
    0.022,
    s.tinted(HOSE_TAN),
  );
};

/** A white turned pedestal at `(a, d)`: a round foot, a stepped base and a post up to the laser's axis, with a red band. */
function pedestal(k: Kit, s: Surfaces, a: number, d: number): void {
  const { foot, band, pedestal: profile } = LASER_DESK;
  const white = s.tinted(LAB_WHITE);
  k.cylinder(a, d, 0, foot.h, foot.r, 16, white);
  k.lathe(a, d, profile, 12, white);
  k.cylinder(a, d, band.h0, band.h1, band.r, 12, s.tinted(BAND_RED));
  // The cradle on the post, under what it carries.
  const post = profile[profile.length - 1]?.[1] ?? 0;
  k.box(
    a - 0.06,
    a + 0.06,
    d - 0.05,
    d + 0.05,
    post - 0.01,
    post + 0.045,
    s.tinted(WORKS_BLACK),
  );
}

/**
 * The terminal: one cream machine as deep as the table. A deck slopes down
 * to the front, with rows of dark keys in a black well, pale ones and a red
 * one at their left. On it stands the head: a case with a deep back and a
 * bezel with cut corners that slopes in to the black glass, with the two
 * lines of blue text and the light-grey mark in a thin box in its lower
 * right corner. The side unit has a dark front with a slot and the green
 * readout.
 */
function terminal(k: Kit, kitAt: KitAt, s: Surfaces): void {
  const L = LASER_DESK;
  const top = L.desk.top;
  const cream = s.tinted(TERMINAL_CREAM);
  const DK = L.deck;
  profileAlong(kitAt, ORIGIN, DK.side, DK.a0, DK.a1, cream);
  // The keys, on the deck's slope: `on(d, up)` is a height over it.
  const [, , [fd, fh], [bd, bh]] = DK.side;
  const on = (d: number, up: number) =>
    fh + ((bh - fh) * (fd - d)) / (fd - bd) + up;
  const K = L.keys;
  const flat = (
    a0: number,
    a1: number,
    d0: number,
    d1: number,
    up: number,
    ink: Surface,
  ) => {
    evenFace(
      k,
      [a0, d1, on(d1, up)],
      [a1, d1, on(d1, up)],
      [a1, d0, on(d0, up)],
      [a0, d0, on(d0, up)],
      ink,
    );
  };
  const rows = 5;
  const cols = 14;
  const well = K.d0 - rows * K.deep;
  flat(
    K.a0 - 0.01,
    K.a0 + cols * K.pitch + 0.004,
    well - 0.004,
    K.d0 + 0.004,
    MARK_PROUD,
    s.tinted(KEY_WELL),
  );
  const key = (col: number, wide: number, row: number, tint: Rgb) => {
    const a0 = K.a0 + col * K.pitch;
    const a1 = a0 + wide * K.pitch - K.gap;
    const d1 = K.d0 - row * K.deep;
    const ink = s.tinted(tint);
    flat(a0, a1, d1 - K.deep + K.gap, d1, K.tall, ink);
    evenFace(
      k,
      [a0, d1, on(d1, 0)],
      [a1, d1, on(d1, 0)],
      [a1, d1, on(d1, K.tall)],
      [a0, d1, on(d1, K.tall)],
      ink,
    );
  };
  key(3, 8, 0, KEY_DARK);
  for (let row = 1; row < rows; row++)
    for (let col = 0; col < cols; col++)
      key(
        col,
        1,
        row,
        col > 1 ? KEY_DARK : row === 1 && col === 1 ? BAND_RED : KEY_PALE,
      );
  // The head: a dark joint on the deck, the deep back and the front case.
  const M = L.monitor;
  const MB = L.monitorBack;
  const deck = bh;
  k.box(
    MB.a0 + 0.02,
    MB.a1 - 0.02,
    MB.d0 + 0.03,
    M.d1 - 0.02,
    deck - 0.005,
    M.h0 + 0.005,
    s.dark,
  );
  k.bevelBox(MB.a0, MB.a1, MB.d0, M.d0, M.h0, MB.top, HOUSING_BEVEL, cream);
  k.bevelBox(M.a0, M.a1, M.d0 - 0.01, M.d1, M.h0, M.top, HOUSING_BEVEL, cream);
  // Vents in the back's rear and top, and the cable to the side unit.
  for (let i = 0; i < 5; i++) {
    const h = 0.94 + i * 0.026;
    k.box(
      MB.a0 + 0.07,
      MB.a1 - 0.07,
      MB.d0 - 0.003,
      MB.d0 + 0.01,
      h,
      h + 0.011,
      s.dark,
    );
  }
  run(
    kitAt,
    [
      [0.55, -0.245, 0.88],
      [0.6, -0.285, 0.83],
      [0.86, -0.285, 0.78],
      [0.9, -0.19, 0.8],
    ],
    0.014,
    s.tinted(CABLE_BLACK),
  );
  // The bezel: outer side, front edge and the slope in to the glass.
  const sc = L.screen;
  const Z = L.bezel;
  const outline = (
    a0: number,
    a1: number,
    h0: number,
    h1: number,
    cut: number,
    d: number,
  ): P3[] => [
    [a0 + cut, d, h0],
    [a1 - cut, d, h0],
    [a1, d, h0 + cut],
    [a1, d, h1 - cut],
    [a1 - cut, d, h1],
    [a0 + cut, d, h1],
    [a0, d, h1 - cut],
    [a0, d, h0 + cut],
  ];
  const outer = (d: number) =>
    outline(M.a0 - Z.out, M.a1 + Z.out, M.h0 - Z.out, M.top + Z.out, Z.cut, d);
  const loops = [
    // Inside the case, so that no slit opens behind the bezel.
    outline(
      M.a0 + 0.003,
      M.a1 - 0.003,
      M.h0 + 0.003,
      M.top - 0.003,
      0.02,
      M.d1 - 0.05,
    ),
    outer(Z.d),
    outline(
      M.a0 - Z.out + Z.rim,
      M.a1 + Z.out - Z.rim,
      M.h0 - Z.out + Z.rim,
      M.top + Z.out - Z.rim,
      Z.cut * 0.8,
      Z.d,
    ),
    outline(sc.a0, sc.a1, sc.h0, sc.h1, 0.014, M.d1 - 0.002),
  ];
  loops.slice(1).forEach((loop, j) => {
    const before = loops[j] ?? loop;
    loop.forEach((_, i) => {
      const n = (i + 1) % loop.length;
      const [p, q2, r, t] = [before[i], before[n], loop[n], loop[i]];
      if (p && q2 && r && t) evenFace(k, p, q2, r, t, cream);
    });
  });
  // The glass, its text and its mark.
  const glass = M.d1 + sc.depth;
  k.box(sc.a0, sc.a1, M.d1 - 0.01, glass, sc.h0, sc.h1, s.tinted(SCREEN_BLACK));
  const T = L.text;
  const ink = s.glow(SCREEN_BLUE);
  const [first, second] = MARKS.terminalLines;
  const firstRows = textRows(first);
  pixelPanel(k, firstRows, T.a0, T.top, T.px, glass + MARK_PROUD, (ch) =>
    ch === "#" ? ink : null,
  );
  pixelPanel(
    k,
    textRows(second),
    T.a0 + (firstRows[0]?.length ?? 0) * T.px + T.indent,
    T.top - firstRows.length * T.px - T.gap,
    T.px,
    glass + MARK_PROUD,
    (ch) => (ch === "#" ? ink : null),
  );
  const MK = L.mark;
  const markRows = textRows(MARKS.terminalMark);
  const markA0 = MK.a1 - (markRows[0]?.length ?? 0) * MK.px;
  const markH1 = MK.h0 + markRows.length * MK.px;
  const grey = s.tinted(MARK_GREY);
  pixelPanel(k, markRows, markA0, markH1, MK.px, glass + MARK_PROUD, (ch) =>
    ch === "#" ? grey : null,
  );
  // The mark's thin box, a line `MK.line` wide `MK.pad` outside its letters.
  const [ba0, ba1] = [markA0 - MK.pad, MK.a1 + MK.pad];
  const [bh0, bh1] = [MK.h0 - MK.pad, markH1 + MK.pad];
  const line = MK.line;
  const lineD = glass + MARK_PROUD;
  k.panel(ba0, ba1, lineD, bh0, bh0 + line, grey);
  k.panel(ba0, ba1, lineD, bh1 - line, bh1, grey);
  k.panel(ba0, ba0 + line, lineD, bh0 + line, bh1 - line, grey);
  k.panel(ba1 - line, ba1, lineD, bh0 + line, bh1 - line, grey);
  // The side unit: a dark front with a slot and the readout, vents on top.
  const U = L.unit;
  k.bevelBox(U.a0, U.a1, U.d0, U.d1, top, U.top, 0.012, cream);
  const face = U.d1 + 0.004;
  k.box(
    U.a0 + 0.03,
    U.a1 - 0.03,
    U.d1 - 0.01,
    face,
    top + 0.035,
    U.top - 0.02,
    s.tinted(RACK_FACE),
  );
  k.box(
    U.a0 + 0.05,
    U.a0 + 0.19,
    face - 0.004,
    face + 0.004,
    top + 0.075,
    top + 0.087,
    s.tinted(STAINLESS),
  );
  for (let i = 0; i < 4; i++) {
    const d = -0.13 + i * 0.03;
    k.box(
      U.a0 + 0.06,
      U.a1 - 0.06,
      d,
      d + 0.012,
      U.top - 0.01,
      U.top + 0.003,
      s.dark,
    );
  }
  const ro = L.readout;
  k.panel(ro.a0, ro.a1, face + DECAL_LIFT, ro.h0, ro.h1, s.glow(STATUS_GREEN));
}

/**
 * The laser: black machined works on a white turned pedestal. In front a
 * short steel barrel looks along `-d` at the stool's back, a glowing violet
 * ring in its black nose round a violet-white lens; behind, a black plate
 * with a chrome knob; on top a smaller block with two chrome rods, a clamp
 * and a white can; screws at its sides and two chrome bars slanting down.
 */
function laserHead(k: Kit, kitAt: KitAt, s: Surfaces): void {
  const L = LASER_DESK;
  const { a: la, d: ld } = L.laser;
  const H = L.axis;
  const black = s.tinted(WORKS_BLACK);
  const steel = s.tinted(STAINLESS, LAYER.metal);
  const chrome = s.tinted(CHROME, LAYER.metal);
  pedestal(k, s, la, ld);
  const W = L.works;
  k.bevelBox(la - W.half, la + W.half, W.d0, W.d1, W.h0, W.h1, 0.014, black);
  const disc = (
    [r, d0, d1]: readonly [number, number, number],
    ink: Surface,
    sides = 12,
  ) => {
    k.extrude(discOutline(la, H, r, sides), d0, d1, ink);
  };
  const B = L.barrel;
  disc(B.nose, black);
  disc(B.tube, steel);
  disc(B.collar, black);
  disc(B.rear, steel);
  disc(B.plate, black);
  disc(B.knob, chrome, 8);
  disc([L.halo.r, L.halo.d0, L.halo.d1], s.glow(HALO_VIOLET));
  lens(
    kitAt(yawed(ORIGIN, la, L.halo.d0, Math.PI)),
    s,
    0,
    0,
    H,
    L.lensR,
    GLARE_VIOLET,
    0,
  );
  // The block on top, its rods, the clamp between them and the can.
  const BK = L.block;
  k.bevelBox(
    la - BK.half,
    la + BK.half,
    BK.d0,
    BK.d1,
    W.h1 - 0.01,
    BK.h1,
    0.01,
    black,
  );
  for (const [a, d, h1] of L.rods)
    k.cylinder(la + a, d, BK.h1 - 0.01, h1, L.rod, 8, chrome);
  const [[ra, rd]] = L.rods;
  strut(
    kitAt,
    ORIGIN,
    [la - 0.036, 1.285, 1.11],
    [la + 0.03, 1.33, 1.11],
    0.03,
    black,
  );
  k.cylinder(la + ra, rd, L.can.h0, L.can.h1, L.can.r, 10, s.tinted(LAB_WHITE));
  // The screws at the sides, and the two bars that slant down in front.
  for (const side of [-1, 1] as const) {
    const at = (x: number) => la + side * x;
    k.cylinderAlong(at(W.half - 0.01), at(0.135), 1.265, 0.92, 0.011, 6, steel);
    k.cylinderAlong(
      at(0.13),
      at(0.155),
      1.265,
      0.92,
      0.022,
      8,
      side === 1 ? s.tinted(BAND_RED) : chrome,
    );
    strut(
      kitAt,
      ORIGIN,
      [at(0.07), 1.25, 0.775],
      [at(0.15), 1.17, 0.66],
      0.018,
      chrome,
    );
  }
}

/**
 * The instrument rack: a blue-grey cabinet in an open frame of four posts.
 * To the front it shows black instruments, two meters and rows of knobs with
 * three steady lamps, a vent and a door with a handle; to the terminal a
 * vent and a door. A power supply stands on a shelf in the open top.
 */
function instrumentRack(kitAt: KitAt, s: Surfaces): void {
  const C = LASER_DESK.rack;
  const blue = s.tinted(RACK_BLUE);
  const face = s.tinted(RACK_FACE);
  const steel = s.tinted(STAINLESS, LAYER.metal);
  const at = kitAt(yawed(ORIGIN, C.a, C.d, 0));
  const p = C.post;
  for (const a of [-1, 1] as const)
    for (const d of [-1, 1] as const)
      at.box(
        a * C.half,
        a * (C.half - p),
        d * C.deep,
        d * (C.deep - p),
        0,
        C.top,
        steel,
      );
  const [ia, id] = [C.half - 0.006, C.deep - 0.006];
  at.box(-ia, ia, -id, id, C.h0, C.h1, blue);
  // The frame's upper beams, between the posts, and the shelf.
  const [b0, b1] = [C.top - p - 0.004, C.top - 0.004];
  for (const d of [-1, 1] as const)
    at.box(
      -C.half + p,
      C.half - p,
      d * (C.deep - 0.003),
      d * (C.deep - p + 0.003),
      b0,
      b1,
      steel,
    );
  for (const a of [-1, 1] as const)
    at.box(
      a * (C.half - 0.003),
      a * (C.half - p + 0.003),
      -C.deep + p,
      C.deep - p,
      b0,
      b1,
      steel,
    );
  const { shelf } = C;
  at.box(
    -C.half + 0.004,
    C.half - 0.004,
    -C.deep + 0.004,
    C.deep - 0.004,
    shelf,
    shelf + 0.018,
    blue,
  );
  at.box(
    -0.12,
    0.12,
    -0.1,
    0.11,
    shelf + 0.014,
    shelf + 0.17,
    s.tinted(CONTROL_CREAM),
  );
  at.box(-0.1, 0.1, 0.1, 0.114, shelf + 0.03, shelf + 0.15, face);
  const wide = C.half - p - 0.008;
  const front = kitAt(yawed(ORIGIN, C.a, C.d, 0));
  const back = kitAt(yawed(ORIGIN, C.a, C.d, Math.PI));
  const out = id + 0.008;
  const knob = (a: number, h: number, r: number) => {
    front.extrude(discOutline(a, h, r, 7), out - 0.002, out + 0.018, steel);
  };
  const meter = (a: number, h: number) => {
    front.box(
      a - 0.045,
      a + 0.045,
      out - 0.002,
      out + 0.005,
      h - 0.03,
      h + 0.03,
      s.tinted(PRINT_WHITE),
    );
    front.extrude(
      tiltedBar(a + 0.008, h, 1.1, 0.045, 0.005),
      out + 0.003,
      out + 0.008,
      s.tinted(BAND_RED),
    );
  };
  front.box(-wide, wide, id - 0.01, out, 1.1, 1.32, face);
  for (const a of [-0.065, 0.065]) {
    meter(a, 1.265);
    knob(a, 1.165, 0.024);
  }
  front.box(-wide, wide, id - 0.01, out, 0.86, 1.075, face);
  for (let i = 0; i < 4; i++) knob(-0.09 + i * 0.06, 0.915, 0.017);
  [STATUS_GREEN, STATUS_GREEN, STATUS_AMBER].forEach((tint, i) => {
    front.box(
      -0.1 + i * 0.05,
      -0.075 + i * 0.05,
      out - 0.002,
      out + 0.006,
      1.0,
      1.02,
      s.glow(tint),
    );
  });
  // The vents and the doors, on both faces.
  for (const [f, low] of [
    [front, 0.64],
    [back, 1.08],
  ] as const) {
    for (let i = 0; i < 4; i++)
      f.box(
        -wide + 0.02,
        wide - 0.02,
        id - 0.01,
        id + 0.003,
        low + i * 0.036,
        low + 0.016 + i * 0.036,
        s.dark,
      );
    f.box(
      -wide,
      wide,
      id - 0.01,
      id + 0.006,
      0.1,
      low - 0.04,
      s.tinted(shade(RACK_BLUE, 1.18)),
    );
    f.box(
      wide - 0.04,
      wide - 0.02,
      id,
      id + 0.022,
      low - 0.2,
      low - 0.08,
      steel,
    );
  }
}

/** The optics kinds' recipes. */
export const OPTICS_RECIPES = {
  turret,
  "black-slab": blackSlab,
  "eye-panel": eyePanel,
  "photo-console": photoConsole,
  "laser-desk": laserDesk,
} satisfies Record<
  Extract<
    HeroKind,
    "turret" | "black-slab" | "eye-panel" | "photo-console" | "laser-desk"
  >,
  HeroRecipe
>;
