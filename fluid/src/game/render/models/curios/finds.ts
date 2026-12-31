/**
 * The finds' recipes (2.6d): the treasure radar, the capsule case and the
 * reactor case. Colours and helpers stay in this file, which imports only
 * `common.ts` of the curio batches. Every readable mark comes from
 * `marks.ts` (C16) and is drawn with flat upright quads 1.5 mm proud of its
 * face (`MARK_PROUD`), one for each of `pixelRects`' pieces: boxes would
 * cost six times the triangles, and the capsules' and the plaque's marks
 * would not fit the curio budget.
 *
 * - The treasure radar is a round white handheld the size of a pocket
 *   watch lying screen up: a greyer lower half under a white shell whose
 *   bezel rises round a glowing green screen, crossed by a fine dark grid
 *   of seven lines each way, and a round button on a short stem at its top
 *   edge (`-d`), like a stopwatch's crown. A red triangle marks the middle.
 *   Four round yellow-orange dots stand round it and blink in groups 0 to 3
 *   of the `status` bank, each on a steady dim orange base (`s.signal`)
 *   that it never shows darker than; the screen is a steady `s.glow`. No
 *   text.
 * - The capsule case is a light grey tray with a dark foam top and a small
 *   latch at its front, its lid standing open upright at the back on a
 *   hinge barrel: grey outside, white inside, with a whiter label field
 *   carrying the maker's round C over its word (`CAPSULE_LOGO`,
 *   `MARKS.capsuleWord`) in dark blue. Five pill-shaped capsules stand in
 *   a row in the foam, each its own colour (`CAPSULE_TINTS`) over a white
 *   foot with a dark seam between them, a small dark push button on its
 *   domed top, and on a flat front facet
 *   a small round C over its number (`MARKS.capsuleNumbers`). No glow.
 * - The reactor case is a black plinth with a brass plaque over its whole
 *   front carrying `MARKS.reactorPlaque` in dark letters, cut into three
 *   lines at its spaces (`PLAQUE_LINES`) so it reads from a close view. On
 *   the plinth a black post holds the palm-sized reactor upright, facing
 *   `+d`: a deep dark housing, a steel ring, ten glowing wedge
 *   segments with ten copper coils between them, and a blue-white core in
 *   a steel collar; a steel plate with three bolts closes its back. The core breathes in
 *   group 0 and the segments in group 1 of the `breathe` bank. A lattice
 *   of twelve thin pale green bars draws the glass box round it, since the
 *   renderer draws no translucent surface.
 */

import type { CurioKind } from "../../../world/types";
import type { Surface } from "../../geometry";
import { frameAt, type Frame, type Kit } from "../../kit";
import type { Rgb } from "../../looks";
import { discOutline, yawed, type KitAt } from "../common";
import { MARK_PROUD, textRows } from "../heroes/pixels";
import { CAPSULE_LOGO, MARK_BLUE, MARKS } from "../marks";
import {
  curioHalf,
  flatFace,
  facetTint,
  leaf,
  pixelRects,
  smoothLathe,
  type CurioRecipe,
  type Point,
} from "./common";

/** Every curio in this file is built in this frame, at the origin. */
const ORIGIN: Frame = frameAt([0, 0, 0], 0);

/**
 * A short cylinder whose axis runs along `d` from `d0` to `d1` at `(a,
 * h)`: `cylinderAlong` in a frame yawed a quarter, whose `along` is the
 * old `inward`. For the radar's crown.
 */
function cylinderAlongD(
  kitAt: KitAt,
  a: number,
  h: number,
  d0: number,
  d1: number,
  radius: number,
  sides: number,
  s: Surface,
): void {
  kitAt(yawed(ORIGIN, a, 0, Math.PI / 2)).cylinderAlong(
    d0,
    d1,
    0,
    h,
    radius,
    sides,
    s,
  );
}

// --- Treasure radar ----------------------------------------------------------

/** The radar's shell: a clean white. */
const RADAR_WHITE: Rgb = [0.92, 0.92, 0.9];
/** The radar's lower rim: the same white in shade, so the shell reads as two halves. */
const RADAR_RIM: Rgb = [0.58, 0.59, 0.58];
/** The screen's glowing green. */
const RADAR_SCREEN: Rgb = [0.17, 0.64, 0.24];
/** The grid lines: a near black green over the screen. */
const RADAR_GRID: Rgb = [0.01, 0.07, 0.03];
/** The marker in the middle: a red. */
export const RADAR_MARKER: Rgb = [0.85, 0.05, 0.04];
/** The crown's stem and cap: a mid grey. */
const RADAR_STEEL: Rgb = [0.5, 0.51, 0.52];
/**
 * A dot's steady base: a dim orange `s.signal` under each blinking dot,
 * a little wider than the dot, so the dot never reads dark.
 */
const DOT_BASE: Rgb = [0.5, 0.24, 0.03];
/**
 * The blinking dots: about `DOT_BASE` over `BLINK_LOW` (0.15), past 1
 * on purpose. A blink light is its tint times its gain, so at the strobe's
 * low the dot shows its base's own dim orange, and at the flash the
 * renderer's clamp takes it to a bright yellow-orange (red and green both
 * at 1, blue low).
 */
const RADAR_DOT: Rgb = [3.4, 1.6, 0.2];

/** The radar's body centre in plan, a little forward so the crown fits behind it. */
const RADAR_D = 0.005;
/** The body's radius and the screen's. */
const RADAR_R = 0.04;
const SCREEN_R = 0.0325;
/** Facets round the radar. */
const RADAR_SIDES = 24;
/** The bezel's highest edge: its radius, and its top, the curio's top. */
const BEZEL_R = 0.0355;
const RADAR_TOP = 0.03;
/** The screen's top, sunk in the bezel, and the grid's height over it. */
const SCREEN_TOP = 0.025;
const GRID_TOP = 0.0255;
/** The grid's line spacing and width: seven lines each way. */
const GRID_STEP = 0.0086;
const GRID_W = 0.0011;
/** A dot's radius, its bottom (sunk in its base) and its top. */
const DOT_R = 0.0024;
const DOT_BOTTOM = 0.0262;
const DOT_TOP = 0.0276;
/** A dot's base: its radius and its top, under the dot's top so no face is shared. */
const DOT_BASE_R = 0.0031;
const DOT_BASE_TOP = 0.0267;
/** The middle marker's height. */
const MARKER_H = 0.0262;
/** The dots, `[a, d]` from the screen's centre in metres. */
const DOTS: readonly (readonly [number, number])[] = [
  [0.0125, -0.0165],
  [-0.0185, -0.006],
  [0.019, 0.0105],
  [-0.0085, 0.0195],
];

const treasureRadar: CurioRecipe = ({ k, kitAt, s }) => {
  const white = facetTint(s, RADAR_WHITE);
  const rim = facetTint(s, RADAR_RIM);
  const round = (
    points: readonly (readonly [number, number])[],
    c: Surface,
  ) => {
    smoothLathe(kitAt, 0, RADAR_D, points, RADAR_SIDES, c);
  };
  // The shell: a greyer lower half, a groove, the white upper half and the
  // bezel that rises round the screen, its top the curio's top.
  round(
    [
      [0, 0],
      [RADAR_R - 0.007, 0],
      [RADAR_R - 0.001, 0.005],
      [RADAR_R - 0.001, 0.0095],
      [RADAR_R - 0.0025, 0.0105],
    ],
    rim,
  );
  round(
    [
      [RADAR_R - 0.0025, 0.0105],
      [RADAR_R, 0.0115],
      [RADAR_R, 0.018],
      [RADAR_R - 0.0025, 0.025],
      [BEZEL_R, RADAR_TOP],
      [SCREEN_R, RADAR_TOP - 0.0015],
      [SCREEN_R, SCREEN_TOP - 0.001],
    ],
    white,
  );
  // The screen, glowing, and its fine grid.
  k.cylinder(
    0,
    RADAR_D,
    SCREEN_TOP - 0.004,
    SCREEN_TOP,
    SCREEN_R + 0.0005,
    RADAR_SIDES,
    s.glow(RADAR_SCREEN),
  );
  const line = leaf(kitAt, GRID_TOP, facetTint(s, RADAR_GRID));
  const w = GRID_W / 2;
  for (let i = -3; i <= 3; i++) {
    const o = i * GRID_STEP;
    const half = Math.sqrt(SCREEN_R * SCREEN_R - o * o) - 0.0008;
    line(o - w, o + w, RADAR_D - half, RADAR_D + half);
    line(-half, half, RADAR_D + o - w, RADAR_D + o + w);
  }
  // Where the holder stands: a red triangle in the middle.
  flatFace(
    kitAt,
    [
      [0, RADAR_D - 0.0042, MARKER_H],
      [0.0038, RADAR_D + 0.003, MARKER_H],
      [-0.0038, RADAR_D + 0.003, MARKER_H],
    ],
    [0, RADAR_D, 0],
    facetTint(s, RADAR_MARKER),
  );
  // The dots, each its own status group, each on its steady dim orange base.
  DOTS.forEach(([a, z], i) => {
    const d = RADAR_D + z;
    k.cylinder(
      a,
      d,
      SCREEN_TOP,
      DOT_BASE_TOP,
      DOT_BASE_R,
      8,
      s.signal(DOT_BASE),
    );
    k.cylinder(a, d, DOT_BOTTOM, DOT_TOP, DOT_R, 8, s.blink(RADAR_DOT, i));
  });
  // The crown at the top edge: a stem in a collar, and a round button.
  const back = RADAR_D - RADAR_R;
  const along = (
    d0: number,
    d1: number,
    r: number,
    sides: number,
    c: Surface,
  ) => {
    cylinderAlongD(kitAt, 0, 0.0145, back - d0, back - d1, r, sides, c);
  };
  const steel = s.tinted(RADAR_STEEL);
  along(-0.003, 0.0015, 0.0085, 10, s.tinted(RADAR_WHITE));
  along(0.0015, 0.0065, 0.0042, 8, steel);
  along(0.0065, 0.0125, 0.0085, 12, s.tinted(RADAR_WHITE));
  along(0.0125, 0.0148, 0.0062, 12, steel);
};

// --- Capsule case ------------------------------------------------------------

/**
 * The five capsules' colours, left to right: red, yellow, blue, green and
 * white. No other part of the case shares one, so a capsule is found by
 * its tint.
 */
export const CAPSULE_TINTS: readonly Rgb[] = [
  [0.85, 0.2, 0.15],
  [0.95, 0.8, 0.2],
  [0.2, 0.45, 0.85],
  [0.3, 0.7, 0.3],
  [0.92, 0.92, 0.9],
];

/** The tray and the lid's outside: a light grey. */
const CASE_GREY: Rgb = [0.72, 0.73, 0.75];
/** The foam: a dark grey. */
const CASE_FOAM: Rgb = [0.2, 0.2, 0.22];
/** The latch, the hinge and the capsules' buttons: a darker grey. */
const CASE_DARK: Rgb = [0.34, 0.35, 0.37];
/** The lid's inside: white, a shade off every capsule's tint. */
const LID_WHITE: Rgb = [0.96, 0.96, 0.94];
/** The label field behind the mark: the whitest white. */
const LABEL_WHITE: Rgb = [0.99, 0.99, 0.98];
/** The capsules' base rings: white, a shade off the white capsule's tint. */
const RING_WHITE: Rgb = [0.97, 0.97, 0.95];

/** Where the capsules stand: their `a` positions and their `d`. */
const CAPSULE_AS: readonly number[] = [-0.068, -0.034, 0, 0.034, 0.068];
const CAPSULE_D = 0.005;
/** The capsule's radius at its widest, and its facets. */
const CAPSULE_R = 0.0135;
const CAPSULE_SIDES = 10;
/** The height where a capsule's white foot ends and its colour starts. */
const CAPSULE_SEAM = 0.054;
/** A capsule's white foot and its coloured, domed top, `[r, h]`, bottom to top. */
const CAPSULE_FOOT: readonly (readonly [number, number])[] = [
  [0.0095, 0.034],
  [CAPSULE_R, 0.0405],
  [CAPSULE_R, CAPSULE_SEAM],
];
const CAPSULE_TOP: readonly (readonly [number, number])[] = [
  [CAPSULE_R, CAPSULE_SEAM],
  [CAPSULE_R, 0.0855],
  [0.0112, 0.0925],
  [0.0065, 0.0965],
  [0, 0.0975],
];
/** The depth of a capsule's flat front facet: the lathe is turned half a facet so a face, not an edge, looks at `+d`. */
const CAPSULE_FACE = CAPSULE_D + CAPSULE_R * Math.cos(Math.PI / CAPSULE_SIDES);
/** A capsule's mark: the round C's pixel and top, the number's pixel and top. */
const CAP_LOGO_PX = 0.0007;
const CAP_LOGO_TOP = 0.0835;
const CAP_NUM_PX = 0.0018;
const CAP_NUM_TOP = 0.0722;
/** The lid's mark: the round C's pixel and top, the word's pixel and top. */
const LID_LOGO_PX = 0.0045;
const LID_LOGO_TOP = 0.1495;
const LID_WORD_PX = 0.0022;
const LID_WORD_TOP = 0.097;

/** A picture's width in metres at pixel size `px`. */
const widthOf = (rows: readonly string[], px: number) =>
  (rows[0]?.length ?? 0) * px;

/** Draws `rows` centred on `a` at depth `d`, row 0's top at `h1`, lit cells in `s`. */
function markAt(
  k: Kit,
  rows: readonly string[],
  a: number,
  h1: number,
  px: number,
  d: number,
  s: Surface,
): void {
  const left = a - widthOf(rows, px) / 2;
  for (const c of pixelRects(rows.map((r) => r.replace(/[^.]/g, "#"))))
    k.panel(
      left + c.col * px,
      left + (c.col + c.len) * px,
      d,
      h1 - (c.row + c.rows) * px,
      h1 - c.row * px,
      s,
    );
}

const capsuleCase: CurioRecipe = ({ k, kitAt, s }) => {
  const { hw, hd, top } = curioHalf("capsule-case", 0);
  const grey = s.tinted(CASE_GREY);
  const dark = s.tinted(CASE_DARK);
  const blue = s.tinted(MARK_BLUE);
  const trayBack = -0.06;
  const trayFront = hd - 0.002;
  // The tray, its foam top and the latch at its front.
  k.bevelBox(-hw, hw, trayBack, trayFront, 0, 0.03, 0.004, grey);
  k.box(
    -hw + 0.005,
    hw - 0.005,
    trayBack + 0.005,
    trayFront - 0.005,
    0.03,
    0.035,
    s.tinted(CASE_FOAM),
  );
  k.box(-0.012, 0.012, trayFront - 0.002, hd, 0.012, 0.026, dark);
  // The capsules, each turned half a facet so a flat face looks forward.
  CAPSULE_AS.forEach((a, i) => {
    const tint = CAPSULE_TINTS[i] ?? RING_WHITE;
    const kc = kitAt(yawed(ORIGIN, a, CAPSULE_D, Math.PI / CAPSULE_SIDES));
    kc.lathe(0, 0, CAPSULE_FOOT, CAPSULE_SIDES, s.tinted(RING_WHITE));
    kc.lathe(0, 0, CAPSULE_TOP, CAPSULE_SIDES, s.tinted(tint));
    // The dark seam between the two halves.
    kc.lathe(
      0,
      0,
      [
        [CAPSULE_R + 0.0004, CAPSULE_SEAM - 0.0012],
        [CAPSULE_R + 0.0004, CAPSULE_SEAM + 0.0012],
      ],
      CAPSULE_SIDES,
      dark,
    );
    k.cylinder(a, CAPSULE_D, 0.0955, 0.1015, 0.0045, 8, dark);
    const front = CAPSULE_FACE + MARK_PROUD;
    markAt(k, CAPSULE_LOGO, a, CAP_LOGO_TOP, CAP_LOGO_PX, front, blue);
    markAt(
      k,
      textRows(MARKS.capsuleNumbers[i] ?? ""),
      a,
      CAP_NUM_TOP,
      CAP_NUM_PX,
      front,
      blue,
    );
  });
  // The lid, open upright at the back: grey outside, white inside.
  k.box(-hw, hw, -hd, -0.065, 0.03, top, grey);
  k.box(-hw, hw, -0.065, trayBack, 0.03, top, s.tinted(LID_WHITE));
  k.cylinderAlong(-hw + 0.005, hw - 0.005, -0.065, 0.03, 0.004, 8, dark);
  // The label field and the mark on the lid's inner face.
  const field = trayBack + 0.0015;
  k.box(-0.062, 0.062, trayBack, field, 0.083, 0.152, s.tinted(LABEL_WHITE));
  markAt(
    k,
    CAPSULE_LOGO,
    0,
    LID_LOGO_TOP,
    LID_LOGO_PX,
    field + MARK_PROUD,
    blue,
  );
  markAt(
    k,
    textRows(MARKS.capsuleWord),
    0,
    LID_WORD_TOP,
    LID_WORD_PX,
    field + MARK_PROUD,
    blue,
  );
};

// --- Reactor case ------------------------------------------------------------

/** The plinth and the post: near black. */
const CASING: Rgb = [0.05, 0.05, 0.05];
/** The plinth's top slab and the reactor's housing: black a shade lighter, so the edges read. */
const CASING_TOP: Rgb = [0.11, 0.11, 0.12];
/** The reactor's rings: a bright steel. */
const REACTOR_RING: Rgb = [0.7, 0.72, 0.76];
/** The coils' copper, and the dark gaps between their turns. */
export const COPPER: Rgb = [0.78, 0.4, 0.2];
const COPPER_GAP: Rgb = [0.3, 0.13, 0.06];
/** The core's blue-white, below what burns out to plain white. */
const CORE: Rgb = [0.34, 0.66, 0.84];
/** The segments: the core's blue, deeper. */
const SEGMENT: Rgb = [0.16, 0.5, 0.74];

/** The glass lattice's pale tint: found by the tests, so no other part shares it. */
export const GLASS_EDGE: Rgb = [0.62, 0.86, 0.8];
/** The plaque's pale brass: found by the tests, so no other part shares it. */
export const PLAQUE: Rgb = [0.75, 0.65, 0.4];
/** The plaque's letters: a dark engraved brown on the brass. */
export const PLAQUE_TEXT: Rgb = [0.14, 0.11, 0.06];

/** The plinth's top, and the top slab the glass stands on. */
const PLINTH_TOP = 0.07;
const SLAB_TOP = 0.072;
/** The plaque: its half width, its bottom and top, its back and its face. */
const PLAQUE_HW = 0.075;
const PLAQUE_H0 = 0.006;
const PLAQUE_H1 = 0.066;
const PLAQUE_BACK = 0.077;
const PLAQUE_FACE = 0.0785;
/** The plaque's letters' pixel, and the gap between its lines in pixels. */
const PLAQUE_PX = 0.0033;
const LINE_GAP = 1;
/** The reactor's centre height and its ring's radius and tube. */
const REACTOR_H = 0.14;
const RING_R = 0.0445;
const RING_TUBE = 0.0065;
/** The coils round the light: how many, and the band `[r0, r1]` they stand on. */
const COILS = 10;
const COIL_R = [0.0195, 0.0405] as const;
/** The reactor's round housing behind its ring: its radius and its back, so it reads as deep as the original from the side. */
const HOUSING_R = 0.047;
const HOUSING_BACK = -0.024;
/** The glass box's half width and its bars' side. */
const GLASS_HALF = 0.075;
const BAR = 0.003;

/**
 * The line cut into its lines at spaces: every way of cutting it at
 * `lines - 1` of its spaces, the one whose longest line is shortest.
 * Returns each line's first and last-plus-one character index.
 */
function lineBreaks(text: string, lines: number): [number, number][] {
  const spaces = [...text].flatMap((c, i) => (c === " " ? [i] : []));
  let best: [number, number][] = [[0, text.length]];
  let bestLong = text.length;
  const choose = (from: number, left: number, cuts: number[]) => {
    if (left === 0) {
      const edges = [-1, ...cuts, text.length];
      const spans = edges
        .slice(1)
        .map((e, j) => [(edges[j] ?? 0) + 1, e] as [number, number]);
      const long = Math.max(...spans.map(([a, b]) => b - a));
      if (long < bestLong) {
        bestLong = long;
        best = spans;
      }
      return;
    }
    for (let j = from; j < spaces.length; j++)
      choose(j + 1, left - 1, [...cuts, spaces[j] ?? 0]);
  };
  choose(0, lines - 1, []);
  return best;
}

/**
 * The plaque's line in three lines of pixel rows, cut out of the whole
 * line's `textRows` at its spaces: glyph `i` covers columns `4i` to `4i +
 * 2`, so the line from character `a` to `b` is columns `4a` to `4b - 2`.
 */
export const PLAQUE_LINES: readonly (readonly string[])[] = (() => {
  const rows = textRows(MARKS.reactorPlaque);
  return lineBreaks(MARKS.reactorPlaque, 3).map(([a, b]) =>
    rows.map((r) => r.slice(4 * a, 4 * b - 1)),
  );
})();

const reactorCase: CurioRecipe = ({ k, kitAt, s }) => {
  const { hw, hd, top } = curioHalf("reactor-case", 0);
  const casing = s.tinted(CASING);
  const casingTop = s.tinted(CASING_TOP);
  // The plinth and the slab the glass stands on.
  k.bevelBox(-hw, hw, -hd, PLAQUE_BACK, 0, PLINTH_TOP, 0.003, casing);
  k.box(
    -GLASS_HALF,
    GLASS_HALF,
    -GLASS_HALF,
    GLASS_HALF,
    PLINTH_TOP,
    SLAB_TOP,
    casingTop,
  );
  // The plaque and its line, centred line by line.
  k.box(
    -PLAQUE_HW,
    PLAQUE_HW,
    PLAQUE_BACK,
    PLAQUE_FACE,
    PLAQUE_H0,
    PLAQUE_H1,
    s.tinted(PLAQUE),
  );
  const letters = s.tinted(PLAQUE_TEXT);
  const block =
    (PLAQUE_LINES.length * 5 + (PLAQUE_LINES.length - 1) * LINE_GAP) *
    PLAQUE_PX;
  const textTop = (PLAQUE_H0 + PLAQUE_H1) / 2 + block / 2;
  PLAQUE_LINES.forEach((rows, i) =>
    markAt(
      k,
      rows,
      0,
      textTop - i * (5 + LINE_GAP) * PLAQUE_PX,
      PLAQUE_PX,
      PLAQUE_FACE + MARK_PROUD,
      letters,
    ),
  );
  // The post, up into the reactor's housing.
  k.cylinder(0, 0, SLAB_TOP, REACTOR_H - HOUSING_R + 0.006, 0.012, 12, casing);
  // The reactor, upright and facing +d: a deep round housing, the ring
  // on its face, the segments and the core.
  k.extrude(
    discOutline(0, REACTOR_H, HOUSING_R, 16),
    HOUSING_BACK,
    0.004,
    casingTop,
  );
  k.ring(
    0,
    0,
    REACTOR_H,
    RING_R,
    RING_TUBE,
    5,
    16,
    s.tinted(REACTOR_RING),
    "inward",
  );
  // Ten lit segments, and over the gaps between them ten copper coils,
  // each with the dark gaps between its turns.
  const step = (2 * Math.PI) / COILS;
  const at = (r: number, t: number): [number, number] => [
    r * Math.cos(t),
    REACTOR_H + r * Math.sin(t),
  ];
  const wedge = (r0: number, r1: number, t0: number, t1: number) => [
    at(r0, t0),
    at(r1, t0),
    at(r1, t1),
    at(r0, t1),
  ];
  const [r0, r1] = COIL_R;
  const gap = facetTint(s, COPPER_GAP);
  for (let i = 0; i < COILS; i++) {
    const t0 = (i + 0.25) * step;
    k.extrude(
      wedge(0.023, 0.0375, t0 - 0.02, t0 + step * 0.5 + 0.02),
      0.004,
      0.008,
      s.blink(SEGMENT, 1),
    );
    const c0 = (i + 0.75) * step;
    const c1 = c0 + step * 0.5;
    k.extrude(wedge(r0, r1, c0, c1), 0.004, 0.0125, s.tinted(COPPER));
    for (const f of [0.3, 0.62]) {
      const r = r0 + f * (r1 - r0);
      flatFace(
        kitAt,
        wedge(r, r + 0.0018, c0, c1).map(([a, h]): Point => [a, 0.013, h]),
        [0, 0, REACTOR_H],
        gap,
      );
    }
  }
  // The core in its steel collar.
  const steel = s.tinted(REACTOR_RING);
  k.extrude(discOutline(0, REACTOR_H, 0.0185, 14), 0.004, 0.0115, steel);
  k.extrude(
    discOutline(0, REACTOR_H, 0.0145, 14),
    0.0115,
    0.0135,
    s.blink(CORE, 0),
  );
  // The back: a steel plate with a dark hub and three bolts.
  const rear = kitAt(yawed(ORIGIN, 0, 0, Math.PI));
  const back = -HOUSING_BACK;
  rear.extrude(discOutline(0, REACTOR_H, 0.034, 16), back, back + 0.003, steel);
  rear.extrude(
    discOutline(0, REACTOR_H, 0.015, 10),
    back + 0.003,
    back + 0.006,
    casingTop,
  );
  for (let i = 0; i < 3; i++) {
    const [a, h] = at(0.025, Math.PI / 2 + (i * 2 * Math.PI) / 3);
    rear.extrude(
      discOutline(a, h, 0.0035, 5),
      back + 0.003,
      back + 0.005,
      casing,
    );
  }
  // The glass box: twelve thin pale bars on its edges.
  const glass = s.tinted(GLASS_EDGE);
  const g = GLASS_HALF;
  for (const a of [-g, g - BAR])
    for (const d of [-g, g - BAR])
      k.box(a, a + BAR, d, d + BAR, SLAB_TOP, top, glass);
  for (const h of [SLAB_TOP, top - BAR])
    for (const d of [-g, g - BAR]) {
      k.box(-g + BAR, g - BAR, d, d + BAR, h, h + BAR, glass);
      k.box(d, d + BAR, -g + BAR, g - BAR, h, h + BAR, glass);
    }
};

/** The finds' recipes. */
export const FIND_RECIPES = {
  "treasure-radar": treasureRadar,
  "capsule-case": capsuleCase,
  "reactor-case": reactorCase,
} satisfies Record<
  Extract<CurioKind, "treasure-radar" | "capsule-case" | "reactor-case">,
  CurioRecipe
>;
