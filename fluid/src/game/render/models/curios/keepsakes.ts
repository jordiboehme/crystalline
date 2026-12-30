/**
 * The keepsake curios' recipes (2.6b): the two collectible balls (the
 * orange one with stars inside and the red-and-white catch ball) and the
 * two under-desk curios (the trap box with its pedal and the fuel case).
 *
 * The balls are lathe spheres over one latitude profile (`sphereArc`). The
 * catch ball's two hemispheres are kept apart at the equator so the two
 * colours never share a triangle (no z-fighting seam).
 * Every proud decal (a hazard stripe, the fuel case's red band, label
 * and sticker, and the marks on them) sits a few millimetres inside its
 * curio's catalogue box, so the body it decorates is built a little
 * short of the box on every side that carries one, leaving room for the
 * decal to stand proud without ever leaving the envelope the model tests
 * pin.
 *
 * The fuel case is the one keepsake that carries its original's marks
 * (2.6f C13, C17): the radiation trefoil and three hazard lines
 * (`MARKS.caseLabels`). The trefoil is drawn geometry (three sectors and
 * a centre disc, each extruded proud of the label), which reads as the
 * symbol in both looks where an 11 by 11 cell picture reads as a block
 * shape; each line is flat quads `MARK_PROUD` in front of its face.
 * The trefoil and the hazard class line share the diamond label on the
 * front, the handling line runs along the front's foot, and the caution line sits on a cream sticker on the `-a` side, the case's
 * own right, which a three-quarter view from its front right shows.
 */

import type { CurioKind } from "../../../world/types";
import type { Surface } from "../../geometry";
import { frameAt, type Frame, type Kit } from "../../kit";
import type { Rgb } from "../../looks";
import { discOutline, profileAlong, strut, yawed } from "../common";
import { fit, MARK_PROUD, textRows } from "../heroes/pixels";
import { MARKS } from "../marks";
import {
  curioHalf,
  flatFace,
  facetTint,
  pixelRects,
  smoothLathe,
  type CurioRecipe,
  type Point,
} from "./common";

/** Every curio in this file is built in this frame, at the origin. */
const ORIGIN: Frame = frameAt([0, 0, 0], 0);

// --- Shared ball geometry (star-ball, catch-ball) -------------------------

/**
 * A sphere's latitude profile from segment `i0` to `i1` of `bandsTotal`
 * pole-to-pole segments, radius `r`, its lowest point at `h0`: a full ball
 * is `i0` 0 to `bandsTotal`; a hemisphere is one half, open at the shared
 * equator (`bandsTotal / 2`) and closed at its own pole, so two
 * hemispheres built from the two halves meet with no overlap and no gap.
 */
function sphereArc(
  h0: number,
  r: number,
  bandsTotal: number,
  i0: number,
  i1: number,
): [number, number][] {
  const pts: [number, number][] = [];
  for (let i = i0; i <= i1; i++) {
    const t = -Math.PI / 2 + (Math.PI * i) / bandsTotal;
    pts.push([r * Math.cos(t), h0 + r + r * Math.sin(t)]);
  }
  return pts;
}

// --- Star ball --------------------------------------------------------

/** The star ball's shell: a clear orange, past 1 since the station's light takes the red down. */
export const STAR_BALL_ORANGE: Rgb = [1.15, 0.5, 0.02];
/** The star ball's stars: a deep red, a dim light so that it stays red. */
export const STAR_RED: Rgb = [0.55, 0.012, 0.012];

/** The star ball's facets round and its latitude segments. */
const STAR_BALL_SIDES = 18;
const STAR_BALL_BANDS = 10;
/** A star's point and notch radius, in metres. */
const STAR_OUTER_R = 0.009;
const STAR_INNER_R = 0.0036;
/** How far the stars' corners lie over the ball's radius: their flat pieces just clear its facets. */
const STAR_OVER = 0.0011;
/**
 * The four stars, as `[azimuth, height, turn]`: azimuth and height angle on
 * the ball and the star's own turn, in degrees. A loose square, a little high
 * since a player looks down on the ball.
 */
const STARS: readonly (readonly [number, number, number])[] = [
  [-25, 43, 8],
  [24, 46, -9],
  [-22, 2, -6],
  [24, 4, 10],
];

/**
 * A point on a ball of radius `r` resting on 0: `x` to the right and `y` up
 * from the spot at azimuth `az` and height angle `el` (radians), laid on a
 * ball of radius `r + over`.
 */
function onBall(
  r: number,
  over: number,
  az: number,
  el: number,
  x: number,
  y: number,
): Point {
  const out = Math.cos(el) * r - Math.sin(el) * y;
  const p = [
    Math.sin(az) * out + Math.cos(az) * x,
    Math.cos(az) * out - Math.sin(az) * x,
    Math.sin(el) * r + Math.cos(el) * y,
  ] as const;
  const k = (r + over) / Math.hypot(...p);
  return [p[0] * k, p[1] * k, r + p[2] * k];
}

/**
 * The star ball: an orange ball with four red five-pointed stars in a loose
 * square, one point up. The stars follow the ball: each is five kites that
 * bend at its middle. As in the clear original they show from behind too,
 * so the same four lie on the back. They carry a steady dim signal light
 * (C16's `steady` bank) and stay red in a dark room; the shell is unlit.
 */
const starBall: CurioRecipe = ({ kitAt, s, variant, kind }) => {
  const { top } = curioHalf(kind, variant);
  const r = top / 2;
  smoothLathe(
    kitAt,
    0,
    0,
    sphereArc(0, r, STAR_BALL_BANDS, 0, STAR_BALL_BANDS),
    STAR_BALL_SIDES,
    facetTint(s, STAR_BALL_ORANGE),
  );
  const rad = Math.PI / 180;
  const middle: Point = [0, 0, r];
  const star = s.signal(STAR_RED);
  for (const behind of [0, Math.PI])
    for (const [az, el, turn] of STARS) {
      const at = (i: number, reach: number) => {
        const t = Math.PI / 2 + turn * rad + (i * Math.PI) / 5;
        return onBall(
          r,
          STAR_OVER,
          az * rad + behind,
          el * rad,
          reach * Math.cos(t),
          reach * Math.sin(t),
        );
      };
      for (let i = 0; i < 10; i += 2)
        flatFace(
          kitAt,
          [
            at(0, 0),
            at(i - 1, STAR_INNER_R),
            at(i, STAR_OUTER_R),
            at(i + 1, STAR_INNER_R),
          ],
          middle,
          star,
        );
    }
};

// --- Catch ball ---------------------------------------------------------

/** The catch ball's glossy top shell. */
const CATCH_RED: Rgb = [1.05, 0.06, 0.04];
/** The catch ball's glossy bottom shell. */
const CATCH_WHITE: Rgb = [0.95, 0.95, 0.95];
/** The catch ball's equator band and its front ring, a plain black. */
const BAND_BLACK: Rgb = [0.05, 0.05, 0.05];
/** The catch ball's front button. */
const BUTTON_WHITE: Rgb = [1, 1, 1];

/** The catch ball's facets round and its latitude segments. */
const CATCH_SIDES = 18;
const CATCH_BANDS = 10;

/** The equator band's radius: a touch proud of the ball's own. */
const BAND_R = 0.0382;
/** Half the equator band's height, in metres. */
const BAND_HALF_H = 0.0026;
/** The front ring's radius, the reach of its face and of its back, inside the ball. */
const RING = { r: 0.0118, face: 0.039, back: 0.034 } as const;
/** The button's rim and its raised middle: radius and reach. */
const BUTTON_RIM = { r: 0.0078, face: 0.0394 } as const;
const BUTTON = { r: 0.0054, face: 0.04 } as const;

/**
 * The catch ball: two hemispheres of `sphereArc`, red above the equator and
 * white below, a black band round the equator a shade wider than the ball
 * and, on its front, a black ring round a white button whose middle stands
 * a step out, with a fine dark line round the step. Nothing here lights.
 */
const catchBall: CurioRecipe = ({ k, kitAt, s, variant, kind }) => {
  const { top } = curioHalf(kind, variant);
  const r = top / 2;
  const half = CATCH_BANDS / 2;
  const shell = (from: number, to: number, tint: Rgb) => {
    smoothLathe(
      kitAt,
      0,
      0,
      sphereArc(0, r, CATCH_BANDS, from, to),
      CATCH_SIDES,
      facetTint(s, tint),
    );
  };
  shell(0, half, CATCH_WHITE);
  shell(half, CATCH_BANDS, CATCH_RED);
  const black = s.tinted(BAND_BLACK);
  k.cylinder(
    0,
    0,
    r - BAND_HALF_H,
    r + BAND_HALF_H,
    BAND_R,
    CATCH_SIDES,
    black,
  );
  // The ring and the button, discs standing upright in the ball's front.
  const disc = (radius: number, d0: number, d1: number, c: Surface) => {
    k.extrude(discOutline(0, r, radius, 18), d0, d1, c);
  };
  const white = s.tinted(BUTTON_WHITE);
  disc(RING.r, RING.back, RING.face, black);
  disc(BUTTON_RIM.r, RING.face, BUTTON_RIM.face, white);
  disc(BUTTON.r + 0.0005, BUTTON_RIM.face, BUTTON_RIM.face + 0.0002, black);
  disc(BUTTON.r, BUTTON_RIM.face, BUTTON.face, white);
};

/**
 * A carry handle: two posts rising from `base`, and a bar across them
 * whose axis is set so its top lands exactly on the curio's own `top`.
 * Shared by the trap box's lid handle and the fuel case's carry handle.
 */
function handle(
  k: Kit,
  half: number,
  base: number,
  top: number,
  postR: number,
  barR: number,
  sides: number,
  s: Surface,
): void {
  const axis = top - barR;
  for (const a of [-half, half]) k.cylinder(a, 0, base, axis, postR, sides, s);
  k.cylinderAlong(-half, half, 0, axis, barR, sides, s);
}

// --- Trap box and pedal ---------------------------------------------------

/** The trap's body, its pedal and its cable: a plain black. */
const TRAP_BLACK: Rgb = [0.055, 0.055, 0.06];
/** The stripes on the doors. Exported so the trap's test can find them. */
export const TRAP_YELLOW: Rgb = [1.0, 0.74, 0.03];
/** The plates on the trap's sides, its handle's arm and the pedal's tread: brushed aluminium. */
export const TRAP_ALU: Rgb = [0.66, 0.67, 0.7];
/** The two tubes on each side plate. Exported so the trap's test can find them. */
export const TRAP_TUBE: Rgb = [0.95, 0.08, 0.06];
/** The knob, the slits and the grip: a black a shade lighter than the body. */
const TRAP_GREY: Rgb = [0.14, 0.14, 0.15];
/** The three amber lights on the front housing. */
const BAR_AMBER: Rgb = [1.0, 0.6, 0.12];
/** The red light on the rear housing. */
const BEACON_RED: Rgb = [0.85, 0.15, 0.1];

/**
 * The trap's measures, in metres. Along `a`: the body from `a0` (the handle
 * reaches out past it to the curio's edge) to `a1` (the pedal lies past it),
 * a housing at each end and between them the two doors, meeting on the
 * middle line. `half` is the body's half depth, `h0` and `h1` its bottom,
 * on its rollers, and its top; the doors lie between the rails at `door`,
 * the housings reach `house`. A stripe is `stripe` wide on the slant with
 * as much black after it.
 */
const TRAP = {
  a0: -0.25,
  a1: 0.06,
  half: 0.095,
  h0: 0.012,
  h1: 0.142,
  doors: [-0.196, 0.02],
  door: 0.148,
  rail: 0.156,
  house: 0.164,
  stripe: 0.024,
  slant: 0.09,
  roller: 0.014,
  plate: { a0: -0.232, a1: 0.044, h0: 0.034, h1: 0.126, thick: 0.004 },
  tube: { a0: -0.088, a1: 0.022, r: 0.0085, h: [0.064, 0.094] },
} as const;

/** The pedal's box, in metres: its `a` and `d` range and its wedge heights. */
const PEDAL_A0 = 0.16;
const PEDAL_A1 = 0.28;
const PEDAL_D0 = -0.07;
const PEDAL_D1 = 0.07;
const PEDAL_LOW = 0.02;
const PEDAL_HIGH = 0.05;
/** The pedal's tread, inset from the wedge's own plateau. */
const PAD_INSET = 0.015;
const PAD_THICK = 0.003;
/** The cable's path on the floor from the trap to the pedal, as `[share of the way, d]`, its height and its half width. */
const CABLE_PATH = [
  [0, 0],
  [0.12, 0],
  [0.27, 0.022],
  [0.42, 0.028],
  [0.58, 0.004],
  [0.73, -0.02],
  [0.88, 0],
  [1, 0],
] as const;
const CABLE_H1 = 0.0095;
const CABLE_HALF = 0.0048;

/** An outline cut off at `a0` and at `a1`: the part of a convex outline between the two. */
function between(
  outline: readonly (readonly [a: number, d: number])[],
  a0: number,
  a1: number,
): (readonly [number, number])[] {
  const cut = (
    pts: readonly (readonly [number, number])[],
    at: number,
    side: 1 | -1,
  ) =>
    pts.flatMap((p, i): (readonly [number, number])[] => {
      const q = pts[(i + 1) % pts.length] ?? p;
      const [x, y] = [(p[0] - at) * side, (q[0] - at) * side];
      const f = x / (x - y);
      return [
        ...(x >= 0 ? [p] : []),
        ...(x * y < 0 ? [[at, p[1] + (q[1] - p[1]) * f] as const] : []),
      ];
    });
  return cut(cut(outline, a0, 1), a1, -1);
}

/**
 * The trap box: a long low black box on rollers, two doors on its top with
 * wide yellow stripes across them, an aluminium plate on each long side
 * with two red tubes, a knob and slits, a housing at each end, three amber
 * lights on the one and a red light on the other, and a grip on a slanted
 * arm. Beside it lies its foot pedal, black with a ribbed tread, on a
 * winding cable. Its lights are the `status` bank's groups 0 to 3 (C16).
 * Built centred on the curio's own box (`curioHalf`); the trap sits toward
 * `-a`, the pedal toward `+a`.
 */
const trapBox: CurioRecipe = ({ k, kitAt, s, variant, kind }) => {
  const { hw, top } = curioHalf(kind, variant);
  const T = TRAP;
  const black = s.tinted(TRAP_BLACK);
  const alu = s.tinted(TRAP_ALU);
  const grey = s.tinted(TRAP_GREY);
  k.bevelBox(T.a0, T.a1, -T.half, T.half, T.h0, T.h1, 0.006, black);
  // The rollers, a pair under each end.
  const across = kitAt(yawed(ORIGIN, 0, 0, Math.PI / 2));
  for (const a of [T.a0 + 0.04, T.a1 - 0.04])
    across.cylinderAlong(-0.085, 0.085, -a, T.roller, T.roller, 10, grey);
  // The doors between two rails and two housings, and the stripes on them.
  const [d0, d1] = T.doors;
  k.box(d0, d1, -T.half + 0.012, T.half - 0.012, T.h1, T.door, black);
  for (const side of [-1, 1])
    k.box(d0, d1, side * (T.half - 0.012), side * T.half, T.h1, T.rail, black);
  const yellow = facetTint(s, TRAP_YELLOW);
  const z = T.half - 0.014;
  for (let x = d0 - T.slant; x < d1; x += 2 * T.stripe)
    for (const [near, far] of [
      [-z, -0.0015],
      [0.0015, z],
    ] as const) {
      // The slant runs on from one door over the gap to the other.
      const at = (d: number) => x + (T.slant * (d + z)) / (2 * z);
      const piece = between(
        [
          [at(near), near],
          [at(near) + T.stripe, near],
          [at(far) + T.stripe, far],
          [at(far), far],
        ],
        d0 + 0.002,
        d1 - 0.002,
      );
      if (piece.length > 2)
        flatFace(
          kitAt,
          piece.map(([a, d]): Point => [a, d, T.door + 0.001]),
          [0, 0, 0],
          yellow,
        );
    }
  // The housings, sloped towards the doors.
  const w = T.half - 0.004;
  k.extrude(
    [
      [T.a0 + 0.004, T.h1],
      [d0, T.h1],
      [d0, T.rail],
      [d0 - 0.012, T.house],
      [T.a0 + 0.004, T.house],
    ],
    -w,
    w,
    black,
  );
  k.extrude(
    [
      [d1, T.h1],
      [T.a1 - 0.004, T.h1],
      [T.a1 - 0.004, T.house],
      [d1 + 0.01, T.house],
      [d1, T.rail],
    ],
    -w,
    w,
    black,
  );
  for (const [i, d] of [-0.055, 0, 0.055].entries())
    k.box(
      T.a0 + 0.014,
      d0 - 0.018,
      d - 0.02,
      d + 0.02,
      T.house,
      T.house + 0.004,
      s.blink(BAR_AMBER, i),
    );
  k.cylinder(
    (d1 + T.a1) / 2 + 0.002,
    0.055,
    T.house,
    T.house + 0.009,
    0.009,
    10,
    s.blink(BEACON_RED, 3),
  );
  k.cylinder(
    (d1 + T.a1) / 2 + 0.002,
    -0.055,
    T.house,
    T.house + 0.008,
    0.011,
    10,
    grey,
  );
  // The grip on its arm, out of the end and up to the curio's top.
  const grip = { a: -hw + 0.0095, h: top - 0.0095 };
  strut(
    kitAt,
    ORIGIN,
    [T.a0 + 0.004, 0, 0.115],
    [grip.a + 0.008, 0, grip.h - 0.006],
    0.014,
    alu,
  );
  for (const side of [-1, 1])
    k.box(
      T.a0 - 0.004,
      T.a0,
      side * 0.05 - 0.016,
      side * 0.05 + 0.016,
      0.05,
      0.12,
      alu,
    );
  {
    // Round, its top edge the curio's top.
    const r = 0.0095;
    const n = 8;
    k.extrude(
      Array.from({ length: n }, (_, i): [number, number] => {
        const t = Math.PI / 2 + (2 * Math.PI * i) / n;
        return [grip.a + r * Math.cos(t), grip.h + r * Math.sin(t)];
      }),
      -0.06,
      0.06,
      grey,
    );
  }
  // The two sides alike, each in a frame that looks out of it.
  for (const turn of [0, Math.PI]) {
    const f = kitAt(yawed(ORIGIN, 0, 0, turn));
    const flip = turn === 0 ? 1 : -1;
    const P = T.plate;
    const span = (x0: number, x1: number): [number, number] =>
      flip > 0 ? [x0, x1] : [-x1, -x0];
    const face = T.half + P.thick;
    f.box(...span(P.a0, P.a1), T.half, face, P.h0, P.h1, alu);
    const U = T.tube;
    for (const h of U.h) {
      f.box(
        ...span(U.a0 - 0.008, U.a1 + 0.008),
        face,
        face + 0.002,
        h - 0.012,
        h + 0.012,
        grey,
      );
      f.cylinderAlong(
        ...span(U.a0, U.a1),
        face + 0.005,
        h,
        U.r,
        10,
        s.tinted(TRAP_TUBE),
      );
    }
    // The knob on its scale, the slits beside it and a screw in each corner.
    const mid = (x: number) => (flip > 0 ? x : -x);
    f.extrude(
      discOutline(mid(-0.19), 0.08, 0.021, 14),
      face,
      face + 0.002,
      grey,
    );
    f.extrude(
      discOutline(mid(-0.19), 0.08, 0.014, 12),
      face,
      face + 0.014,
      grey,
    );
    for (const h of [0.058, 0.07, 0.082, 0.094])
      f.box(...span(-0.152, -0.112), face, face + 0.001, h, h + 0.005, grey);
    for (const a of [P.a0 + 0.008, P.a1 - 0.008])
      for (const h of [P.h0 + 0.008, P.h1 - 0.008])
        f.extrude(discOutline(mid(a), h, 0.0035, 6), face, face + 0.0015, grey);
  }
  // The pedal: a black wedge with a ribbed tread, apart from the trap.
  const wedge: readonly (readonly [d: number, h: number])[] = [
    [PEDAL_D0, 0],
    [PEDAL_D0, PEDAL_LOW],
    [PEDAL_D0 + PAD_INSET, PEDAL_HIGH],
    [PEDAL_D1 - PAD_INSET, PEDAL_HIGH],
    [PEDAL_D1, PEDAL_LOW],
    [PEDAL_D1, 0],
  ];
  profileAlong(kitAt, ORIGIN, wedge, PEDAL_A0, PEDAL_A1, black);
  k.box(
    PEDAL_A0 + PAD_INSET,
    PEDAL_A1 - PAD_INSET,
    PEDAL_D0 + PAD_INSET,
    PEDAL_D1 - PAD_INSET,
    PEDAL_HIGH,
    PEDAL_HIGH + PAD_THICK,
    alu,
  );
  for (let i = 0; i < 6; i++) {
    const d = PEDAL_D0 + PAD_INSET + 0.009 + i * 0.0165;
    k.box(
      PEDAL_A0 + PAD_INSET + 0.005,
      PEDAL_A1 - PAD_INSET - 0.005,
      d,
      d + 0.0085,
      PEDAL_HIGH + PAD_THICK,
      PEDAL_HIGH + PAD_THICK + 0.003,
      grey,
    );
  }
  // The cable on the floor.
  const way = PEDAL_A0 - T.a1;
  CABLE_PATH.slice(1).forEach(([share, d], i) => {
    const [from, e] = CABLE_PATH[i] ?? [0, 0];
    const [x, y] = [(share - from) * way, d - e];
    const long = Math.hypot(x, y);
    // A corner's pieces run into each other; the two ends stop at the bodies.
    const over = i === 0 || i === CABLE_PATH.length - 2 ? 0 : 0.002;
    kitAt(yawed(ORIGIN, T.a1 + from * way, e, Math.atan2(y, x))).box(
      -over,
      long + over,
      -CABLE_HALF,
      CABLE_HALF,
      0,
      CABLE_H1,
      black,
    );
  });
};

// --- Fuel case ------------------------------------------------------------

/** The case's shell: a bright yellow. */
const CASE_YELLOW: Rgb = [0.98, 0.74, 0.02];
/** Every piece of metal on it: the edges, the corners, the latches and the handles. */
const STEEL_GREY: Rgb = [0.66, 0.67, 0.7];
/** The latches' levers and the hollows behind the grips. */
const STEEL_DARK: Rgb = [0.3, 0.3, 0.32];
/** The diamond label's paper. Exported so the case's test can find the label. */
export const LABEL_WHITE: Rgb = [0.94, 0.94, 0.9];
/** The label's upper half, behind the trefoil. */
const LABEL_YELLOW: Rgb = [1.0, 0.8, 0.12];
/** The trefoil on the label: black. */
export const TREFOIL_BLACK: Rgb = [0.05, 0.05, 0.05];
/** The three hazard lines' letters (`MARKS.caseLabels`): a black a shade deeper than the trefoil's. */
export const CASE_LABEL_INK: Rgb = [0.02, 0.02, 0.02];
/** The caution line's sticker on the case's side: a cream. */
export const STICKER_CREAM: Rgb = [0.93, 0.91, 0.84];

/** How far the case body is built inside its catalogue box on `a` and `d`, leaving room for every proud detail. */
const CASE_MARGIN = 0.02;
/** How much of the catalogue box's height is left above the case body for the handle. */
const CASE_HANDLE_ALLOW = 0.04;
/** The case body's own bevel. */
const CASE_BEVEL = 0.01;

/** A metal edge's width on each of its two faces, and how far it stands out. */
const EDGE = 0.014;
const EDGE_PROUD = 0.003;
/** A corner ball's radius. */
const CORNER_R = 0.013;
/** The lid seam's height range: a 7 mm band centred on 0.17. */
const SEAM_H0 = 0.1665;
const SEAM_H1 = 0.1735;
/** The two latches' place along the front. */
const LATCH_A = [-0.105, 0.105];
/** The handle's two posts and its bar, all past the case body's own top. */
const HANDLE_POST_A = 0.05;
const HANDLE_POST_R2 = 0.006;
const HANDLE_BAR_R2 = 0.008;
/** The diamond label on the front: its middle, half its diagonal, its black rim's width and its thickness. */
const LABEL = { h: 0.108, half: 0.054, rim: 0.004, thick: 0.001 } as const;
const TREFOIL_THICK = 0.001;
/** The trefoil's middle over the label's, its inner and outer radius, and its centre disc's radius. */
const TREFOIL_UP = 0.019;
const TREFOIL_R0 = 0.0042;
const TREFOIL_R1 = 0.0195;
const TREFOIL_CENTRE_R = 0.0032;
/** The trefoil's three sectors' centre angles, in degrees: one straight up, two down at 120 degrees either side. */
const TREFOIL_ANGLES = [90, 210, 330];
/** Half a sector's angular width, in degrees. */
const TREFOIL_HALF_DEG = 30;

/**
 * An annular sector outline from `r0` to `r1`, spanning `centreDeg` plus
 * or minus `halfDeg`, its arcs walked in a few segments: one of the
 * trefoil's three blades. Angles are degrees, standard turns (0 along
 * `+a`, 90 along `+h`).
 */
function sectorOutline(
  cx: number,
  cy: number,
  r0: number,
  r1: number,
  centreDeg: number,
  halfDeg: number,
): [number, number][] {
  const segs = 3;
  const at = (r: number, deg: number): [number, number] => {
    const t = (deg * Math.PI) / 180;
    return [cx + r * Math.cos(t), cy + r * Math.sin(t)];
  };
  const outer = Array.from({ length: segs + 1 }, (_, i) =>
    at(r1, centreDeg - halfDeg + (2 * halfDeg * i) / segs),
  );
  const inner = Array.from({ length: segs + 1 }, (_, i) =>
    at(r0, centreDeg + halfDeg - (2 * halfDeg * i) / segs),
  );
  return [...outer, ...inner];
}

/**
 * Where the case's marks are fitted, each a box `[a0, a1, h0, h1]` on its
 * face, the pixel as large as the box allows (`fit`): the hazard class line
 * just under the diamond label's middle, where it is widest; the handling
 * line along the front's foot, under the label; the cream sticker's plate on
 * the `-a` side (`a` across the side, from `-d` to `+d`, as its reader sees
 * it) and the caution line inside it.
 */
const CASE_MARKS = {
  classLine: [-0.0405, 0.0405, 0.0965, 0.1045],
  handling: [-0.13, 0.13, 0.022, 0.044],
  sticker: [-0.085, 0.085, 0.118, 0.148],
  caution: [-0.08, 0.08, 0.123, 0.143],
} as const;

/**
 * Draws a pixel picture fitted into `box` (`[a0, a1, h0, h1]`) as
 * quads facing `+d` at depth `d`, one per rectangle of lit cells, in `ink`:
 * one of the fuel case's marks.
 */
function caseMark(
  k: Kit,
  rows: readonly string[],
  box: readonly [a0: number, a1: number, h0: number, h1: number],
  d: number,
  ink: Surface,
): void {
  const { px, left, top } = fit(rows, ...box);
  for (const r of pixelRects(rows))
    k.panel(
      left + r.col * px,
      left + (r.col + r.len) * px,
      d,
      top - (r.row + r.rows) * px,
      top - r.row * px,
      ink,
    );
}

/**
 * The fuel case: a yellow transport case with metal edges and round metal
 * corners, a metal band where the lid closes, two big latches over it, a
 * handle on the lid and a grip on each side. On the front stands a diamond
 * label, a black radiation trefoil (three sectors and a centre disc) on its
 * yellow upper half over the hazard class line; along the foot runs the
 * handling line; a cream sticker on the `-a` side carries the caution line,
 * and a second diamond lies on the lid. No lights: the case's bank is
 * steady.
 */
const fuelCase: CurioRecipe = ({ k, kitAt, s, variant, kind }) => {
  const { hw, hd, top } = curioHalf(kind, variant);
  const bw = hw - CASE_MARGIN;
  const bd = hd - CASE_MARGIN;
  const bh = top - CASE_HANDLE_ALLOW;
  const o = EDGE_PROUD;
  k.bevelBox(-bw, bw, -bd, bd, o, bh - o, CASE_BEVEL, s.tinted(CASE_YELLOW));

  // The metal edges: four upright, four round the foot and four round the lid.
  const steel = s.tinted(STEEL_GREY);
  const dark = s.tinted(STEEL_DARK);
  const [x, z] = [bw + o, bd + o];
  for (const sa of [-1, 1])
    for (const sd of [-1, 1])
      k.box(
        sa * (x - EDGE),
        sa * x,
        sd * (z - EDGE),
        sd * z,
        EDGE,
        bh - EDGE,
        steel,
      );
  for (const [h0, h1] of [
    [0, EDGE],
    [bh - EDGE, bh],
  ] as const) {
    for (const side of [-1, 1]) {
      k.box(-x, x, side * (z - EDGE), side * z, h0, h1, steel);
      k.box(side * (x - EDGE), side * x, -z + EDGE, z - EDGE, h0, h1, steel);
    }
    // The round corners, on the front: the back stands to the wall.
    for (const sa of [-1, 1])
      smoothLathe(
        kitAt,
        sa * (x - 0.004),
        z - 0.004,
        sphereArc(h0 === 0 ? 0 : bh - 2 * CORNER_R + 0.004, CORNER_R, 4, 0, 4),
        6,
        facetTint(s, STEEL_GREY),
      );
  }

  // The band where the lid closes, round all four faces.
  k.box(-bw, bw, bd, z, SEAM_H0, SEAM_H1, steel);
  k.box(-bw, bw, -z, -bd, SEAM_H0, SEAM_H1, steel);
  k.box(bw, x, -bd, bd, SEAM_H0, SEAM_H1, steel);
  k.box(-x, -bw, -bd, bd, SEAM_H0, SEAM_H1, steel);

  // Two latches over the band: a plate on the lid, one on the case, the
  // hook between them and a lever.
  for (const a of LATCH_A) {
    k.box(a - 0.02, a + 0.02, bd, bd + 0.005, 0.176, bh - EDGE, steel);
    k.box(a - 0.024, a + 0.024, bd, bd + 0.005, 0.098, 0.164, steel);
    k.box(a - 0.013, a + 0.013, bd + 0.004, bd + 0.009, 0.135, 0.183, steel);
    k.box(a - 0.009, a + 0.009, bd + 0.004, bd + 0.01, 0.106, 0.137, dark);
    k.box(a - 0.005, a + 0.005, bd + 0.009, bd + 0.014, 0.11, 0.152, steel);
  }

  // The handle on the lid, on its plate, and a grip in a dark hollow on
  // each side.
  k.box(-0.066, 0.066, -0.022, 0.022, bh - o, bh + 0.002, steel);
  handle(k, HANDLE_POST_A, bh, top, HANDLE_POST_R2, HANDLE_BAR_R2, 8, steel);
  for (const side of [-1, 1]) {
    const f = kitAt(yawed(ORIGIN, side * bw, 0, (side * -Math.PI) / 2));
    f.box(-0.05, 0.05, 0, 0.003, 0.045, 0.103, steel);
    f.box(-0.04, 0.04, 0.003, 0.0036, 0.055, 0.093, dark);
    f.box(-0.034, 0.034, 0.0036, 0.011, 0.07, 0.08, steel);
  }

  // The diamond label on the front and its trefoil.
  const L = LABEL;
  const black = s.tinted(TREFOIL_BLACK);
  const diamond = (half: number, d0: number, c: Surface) => {
    k.extrude(discOutline(0, L.h, half, 4), d0, d0 + L.thick, c);
  };
  diamond(L.half + L.rim, bd, black);
  diamond(L.half, bd + L.thick, s.tinted(LABEL_WHITE));
  const labelD1 = bd + 2 * L.thick;
  k.extrude(
    [
      [-L.half + 0.003, L.h + 0.0015],
      [L.half - 0.003, L.h + 0.0015],
      [0, L.h + L.half - 0.0015],
    ],
    labelD1,
    labelD1 + 0.0005,
    s.tinted(LABEL_YELLOW),
  );
  const trefoilD0 = labelD1 + 0.0005;
  const cy = L.h + TREFOIL_UP;
  for (const deg of TREFOIL_ANGLES)
    k.extrude(
      sectorOutline(0, cy, TREFOIL_R0, TREFOIL_R1, deg, TREFOIL_HALF_DEG),
      trefoilD0,
      trefoilD0 + TREFOIL_THICK,
      black,
    );
  k.extrude(
    discOutline(0, cy, TREFOIL_CENTRE_R, 10),
    trefoilD0,
    trefoilD0 + TREFOIL_THICK,
    black,
  );
  // The lid's diamond: the same one lying flat behind the handle.
  const flat = (half: number, h: number, c: Rgb) => {
    flatFace(
      kitAt,
      discOutline(0, 0, half, 4).map(([a, d]): Point => [a, d - 0.068, h]),
      [0, 0, 0],
      facetTint(s, c),
    );
  };
  flat(0.034, bh - o + 0.0006, TREFOIL_BLACK);
  flat(0.031, bh - o + 0.0014, LABEL_WHITE);

  // The hazard class line under the label's middle.
  const [classLine, cautionLine, handlingLine] = MARKS.caseLabels;
  const letters = s.tinted(CASE_LABEL_INK);
  caseMark(
    k,
    textRows(classLine),
    CASE_MARKS.classLine,
    labelD1 + MARK_PROUD,
    letters,
  );

  // The handling line along the front's foot.
  caseMark(
    k,
    textRows(handlingLine),
    CASE_MARKS.handling,
    bd + MARK_PROUD,
    letters,
  );

  // The caution sticker on the `-a` side, read from that side: a frame
  // turned a quarter so its `d` points out of the side and its `a` runs
  // from `-d` to `+d`.
  const [s0, s1, sh0, sh1] = CASE_MARKS.sticker;
  k.box(-bw - L.thick, -bw, s0, s1, sh0, sh1, s.tinted(STICKER_CREAM));
  caseMark(
    kitAt(yawed(ORIGIN, -bw, 0, Math.PI / 2)),
    textRows(cautionLine),
    CASE_MARKS.caution,
    L.thick + MARK_PROUD,
    letters,
  );
};

/** The keepsake kinds' recipes, one per kind. */
export const KEEPSAKE_RECIPES = {
  "star-ball": starBall,
  "catch-ball": catchBall,
  "trap-box": trapBox,
  "fuel-case": fuelCase,
} satisfies Record<
  Extract<CurioKind, "star-ball" | "catch-ball" | "trap-box" | "fuel-case">,
  CurioRecipe
>;
