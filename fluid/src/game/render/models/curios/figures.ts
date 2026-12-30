/**
 * The figure and radio curios' recipes (0.25.1): the penguin figurine and
 * the radio set, the figure and radio slots' kinds. Colours and helpers
 * stay in this file, which imports only `common.ts` of the curio batches.
 * The measures follow the 0.25.1 small props research
 * (`plans/2026-10-12-small-props-research.md`, local).
 *
 * - The penguin figurine sits plump on the desk, facing `+d`, 0.2 m tall
 *   and 0.17 m wide across its feet. Its back and its head are one black
 *   skin (`PENGUIN_BLACK`), in it lies a white belly (`PENGUIN_WHITE`). Two
 *   big white ovals with black pupils are its eyes, over a broad
 *   yellow-orange beak (`PENGUIN_BEAK`). Its wings hang a little out from
 *   the body, and two webbed feet (`PENGUIN_FEET`) stand out in front,
 *   turned outwards. Nothing glows and it carries no text.
 * - The radio set is a generic 1980s short-wave transceiver on four small
 *   feet (`RADIO`): a black case (`RADIO_CASE`) with a dark grey front
 *   panel (`RADIO_PANEL`) carrying the analog signal meter at the top left
 *   (a cream scale, `METER_FACE`, breathing in group 1, with a black
 *   needle), the frequency window beside it (six amber digit cells,
 *   `WINDOW_DIGITS`, breathing in group 0, in a black bezel), the big
 *   silver tuning knob right of centre (`KNOB_SILVER`) and a row of small
 *   silver knobs along the bottom. A desk microphone stands at its right
 *   on a round black base, its cable running to the set. v0 has a yellow
 *   sticky note (`NOTE_YELLOW`) stuck on the panel's top right edge,
 *   standing up over the case, with `MARKS.radioNote` written on it in a
 *   dark pen (`NOTE_PEN`) through `markLines`, reading from the front. v1
 *   moves the set and the microphone to the left and lays an A5 sheet
 *   (`SHEET_PAPER`) beside them, the same words written across its back
 *   half through `flatText` and four faint log rules (`SHEET_RULE`) under
 *   them.
 */

import type { CurioKind } from "../../../world/types";
import type { Surface } from "../../geometry";
import { frameAt, type Frame, type Kit } from "../../kit";
import type { Rgb } from "../../looks";
import {
  discOutline,
  offset,
  tiltedBar,
  yawed,
  type KitAt,
  type Surfaces,
} from "../common";
import { MARK_PROUD, markLines } from "../heroes/pixels";
import { MARKS } from "../marks";
import {
  curioHalf,
  flatFace,
  facetTint,
  flatText,
  leaf,
  pixelRects,
  smoothLathe,
  type CurioRecipe,
  type Point,
} from "./common";

/** Every figure curio is built in this frame, at the origin. */
const ORIGIN: Frame = frameAt([0, 0, 0], 0);

// --- Penguin figurine --------------------------------------------------------

/** The back, the head and the flippers: a soft black. */
export const PENGUIN_BLACK: Rgb = [0.05, 0.05, 0.06];

/** The belly and the eyes: an off white. */
export const PENGUIN_WHITE: Rgb = [0.95, 0.95, 0.93];

/** The beak and the feet: a warm yellow-orange. */
export const PENGUIN_BEAK: Rgb = [1.0, 0.66, 0.05];

/** The beak's lower half: the same, in its own shade. */
const PENGUIN_CHIN: Rgb = [0.82, 0.46, 0.03];

/** The feet: a yellow-orange a shade deeper than the beak. */
export const PENGUIN_FEET: Rgb = [0.98, 0.62, 0.04];

/**
 * The penguin's measures, in metres. The body and the head are one skin:
 * `skin` is its outline as `[radius, height]` round `d`. The belly is a ball
 * set forward in it. The eyes are upright ovals (`half` wide and high) and
 * the pupils sit low in them. The beak's outline is `[a, d]` at its mouth,
 * under and over it a point; a foot's outline is `[a, d]` from its heel over
 * three toes, its instep a point over it.
 */
export const PENGUIN = {
  /** The skin and the belly are flatter than round by this. */
  deep: 0.84,
  skin: {
    d: -0.0065,
    points: [
      [0, 0],
      [0.043, 0.002],
      [0.056, 0.018],
      [0.061, 0.043],
      [0.059, 0.068],
      [0.051, 0.093],
      [0.0415, 0.115],
      [0.0365, 0.132],
      [0.0355, 0.15],
      [0.0345, 0.166],
      [0.0295, 0.182],
      [0.0185, 0.195],
      [0, 0.2],
    ],
  },
  belly: { d: 0.0095, r: 0.0475, mid: 0.071, half: 0.067 },
  eye: { a: 0.0123, h: 0.1665, half: [0.0112, 0.0155], d0: 0.01, d1: 0.0265 },
  pupil: { a: 0.009, h: 0.163, half: [0.0045, 0.0068] },
  beak: {
    h: 0.1475,
    rim: [
      [-0.0235, 0.012],
      [-0.0205, 0.032],
      [-0.0095, 0.0475],
      [0.0095, 0.0475],
      [0.0205, 0.032],
      [0.0235, 0.012],
    ],
    over: [0, 0.03, 0.1595],
    under: [0, 0.026, 0.1365],
  },
  foot: {
    a: 0.041,
    d: 0.004,
    turn: 0.52,
    h: 0.0065,
    rim: [
      [-0.011, 0],
      [-0.0175, 0.022],
      [-0.0235, 0.045],
      [-0.0165, 0.05],
      [-0.0105, 0.0445],
      [-0.004, 0.0545],
      [0.004, 0.0545],
      [0.0105, 0.0445],
      [0.0165, 0.05],
      [0.0235, 0.045],
      [0.0175, 0.022],
      [0.011, 0],
    ],
    over: [0, 0.012, 0.021],
  },
} as const;

/** Facets round the penguin's skin and its belly. */
const PENGUIN_SIDES = 14;

/** Steps up a ball's profile, bottom to top. */
const BALL_STEPS = 8;

/**
 * A squashed ball's lathe profile: radius `r` at its middle `mid`, half
 * height `half`, from its bottom up to its top, so it closes both ends.
 */
function ballProfile(r: number, mid: number, half: number): [number, number][] {
  return Array.from({ length: BALL_STEPS + 1 }, (_, i) => {
    const t = -Math.PI / 2 + (Math.PI * i) / BALL_STEPS;
    const x = Math.cos(t);
    return [Math.abs(x) < 1e-12 ? 0 : r * x, mid + half * Math.sin(t)];
  });
}

/** An upright oval's outline round `(a, h)`. */
const oval = (
  a: number,
  h: number,
  [w, t]: readonly [number, number],
  sides: number,
): [number, number][] =>
  discOutline(0, 0, 1, sides).map(([x, y]) => [a + w * x, h + t * y]);

/**
 * The penguin figurine: one round black skin from the seat to the crown, a
 * white belly, two big open eyes, a broad beak, two wings hanging a little
 * out from the body, two webbed feet turned out and a stub of a tail.
 */
const penguinFigure: CurioRecipe = ({ k, kitAt, s }) => {
  const p = PENGUIN;
  const black = facetTint(s, PENGUIN_BLACK);
  smoothLathe(
    kitAt,
    0,
    p.skin.d,
    p.skin.points,
    PENGUIN_SIDES,
    black,
    0,
    p.deep,
  );
  const w = p.belly;
  smoothLathe(
    kitAt,
    0,
    w.d,
    ballProfile(w.r, w.mid, w.half),
    PENGUIN_SIDES,
    facetTint(s, PENGUIN_WHITE),
    0,
    p.deep,
  );
  // The eyes, a small light in each pupil.
  const e = p.eye;
  const white = s.tinted(PENGUIN_WHITE);
  for (const side of [-1, 1]) {
    k.extrude(oval(side * e.a, e.h, e.half, 14), e.d0, e.d1, white);
    const u = p.pupil;
    k.extrude(
      oval(side * u.a, u.h, u.half, 10),
      e.d1,
      e.d1 + 0.0008,
      s.tinted(PENGUIN_BLACK),
    );
    k.extrude(
      oval(side * u.a + 0.0015, u.h + 0.003, [0.0013, 0.0016], 5),
      e.d1 + 0.0008,
      e.d1 + 0.0013,
      white,
    );
  }
  // A closed fan from `rim` to a point: the beak's halves and the feet.
  const fan = (
    rim: readonly Point[],
    over: Point,
    inside: Point,
    c: Surface,
  ) => {
    rim.forEach((q, i) => {
      flatFace(kitAt, [q, rim[(i + 1) % rim.length] ?? q, over], inside, c);
    });
  };
  const b = p.beak;
  const mouth = b.rim.map(([a, d]): Point => [a, d, b.h]);
  const inMouth: Point = [0, 0.02, b.h];
  fan(mouth, b.over, inMouth, facetTint(s, PENGUIN_BEAK));
  // The lower half, a little shorter, so the mouth shows as an edge.
  fan(
    b.rim.map(([a, d]): Point => [a * 0.88, d - 0.004, b.h]),
    b.under,
    inMouth,
    facetTint(s, PENGUIN_CHIN),
  );
  // The feet, each in its own frame turned out from the middle.
  const f = p.foot;
  const feet = facetTint(s, PENGUIN_FEET);
  for (const side of [-1, 1]) {
    const [c, z] = [Math.cos(f.turn), side * Math.sin(f.turn)];
    const at = (a: number, d: number, h: number): Point => [
      side * f.a + a * c + d * z,
      f.d - a * z + d * c,
      h,
    ];
    const heart = at(0, 0.024, 0.003);
    const rim = f.rim.map(([a, d]) => at(a, d, f.h));
    fan(rim, at(...f.over), heart, feet);
    rim.forEach((q, i) => {
      const r = rim[(i + 1) % rim.length] ?? q;
      flatFace(kitAt, [q, r, [r[0], r[1], 0], [q[0], q[1], 0]], heart, feet);
    });
  }
  // The wings: from the shoulder out and down to a blunt tip.
  for (const side of [-1, 1]) {
    k.extrude(
      (
        [
          [0.034, 0.123],
          [0.047, 0.117],
          [0.061, 0.094],
          [0.0725, 0.066],
          [0.0775, 0.044],
          [0.0735, 0.0385],
          [0.066, 0.045],
          [0.055, 0.06],
        ] as const
      ).map(([a, h]): [number, number] => [side * a, h]),
      -0.021,
      0.009,
      s.tinted(PENGUIN_BLACK),
    );
  }
  fan(
    [
      [-0.013, -0.046, 0.036],
      [-0.016, -0.044, 0.006],
      [0.016, -0.044, 0.006],
      [0.013, -0.046, 0.036],
    ],
    [0, -0.0598, 0.008],
    [0, -0.04, 0.02],
    black,
  );
};

// --- Radio set ---------------------------------------------------------------

/** The case: a near black metal. */
export const RADIO_CASE: Rgb = [0.07, 0.07, 0.08];

/** The front panel: a dark grey. */
export const RADIO_PANEL: Rgb = [0.17, 0.17, 0.18];

/** The tuning knob and the small knobs: a brushed silver. */
export const KNOB_SILVER: Rgb = [0.72, 0.73, 0.75];

/** The signal meter's lit scale: a warm cream. */
export const METER_FACE: Rgb = [1.0, 0.86, 0.58];

/** The frequency window's lit digit cells: an amber. */
export const WINDOW_DIGITS: Rgb = [1.0, 0.58, 0.12];

/** The window's bezel, the meter's needle and the microphone's base: a black. */
export const RADIO_BLACK: Rgb = [0.03, 0.03, 0.035];

/** The push buttons under the window: a mid grey, and one of them red. */
const RADIO_BUTTON: Rgb = [0.4, 0.41, 0.43];
const RADIO_RED: Rgb = [0.8, 0.1, 0.07];

/** The slits in the case's top and the vents in its back: a dark grey. */
const RADIO_FIN: Rgb = [0.16, 0.16, 0.17];

/**
 * The frequency in the window: each lit cell's dark parts, as a picture of
 * three by five pixels (`#` is dark).
 */
const FREQUENCY: readonly (readonly string[])[] = [
  ["#.#", "..#", "#.#", "#.#", "..."],
  [".#.", ".#.", "...", "##.", "##."],
  ["...", "##.", "...", ".##", "..."],
  ["...", ".#.", ".#.", ".#.", "..."],
  ["...", ".##", "...", "##.", "..."],
  ["...", ".#.", ".#.", ".#.", "..."],
];

/** The sticky note: a yellow, 76 by 76 mm. */
export const NOTE_YELLOW: Rgb = [0.98, 0.9, 0.35];

/** The writing on the note and the sheet: a dark blue pen. */
export const NOTE_PEN: Rgb = [0.1, 0.12, 0.35];

/** The A5 sheet beside the set: a white paper. */
export const SHEET_PAPER: Rgb = [0.93, 0.93, 0.9];

/** The sheet's faint log rules: a pale grey-blue. */
export const SHEET_RULE: Rgb = [0.62, 0.66, 0.74];

/**
 * The radio set's measures, in metres, in the set's own terms (its block
 * of set and microphone centred on `a` 0): the case's box on its feet,
 * the panel's face, the meter, the window and its six digit cells, the
 * tuning knob, the small knobs, the microphone, the note, and the A5
 * sheet `gap` to the right of the block, its writing's box and its log
 * rules.
 */
export const RADIO = {
  block: 0.36,
  case: { a0: -0.18, a1: 0.09, d0: -0.14, d1: 0.13, h0: 0.012, h1: 0.108 },
  foot: { r: 0.008, inset: 0.02 },
  face: 0.135,
  meter: { a0: -0.165, a1: -0.112, h0: 0.058, h1: 0.096 },
  window: { a0: -0.098, a1: -0.008, h0: 0.072, h1: 0.096 },
  digits: 6,
  knob: { a: 0.035, h: 0.045, r: 0.03, d: 0.012 },
  small: { a0: -0.158, step: 0.029, n: 5, h: 0.0275, r: 0.007, d: 0.008 },
  mic: { a: 0.135, d: 0.02, base: 0.04, stem: 0.006, head: 0.022 },
  note: { a0: 0.006, side: 0.076, h0: 0.078, thick: 0.0008 },
  sheet: { gap: 0.02, w: 0.148, d: 0.21, thick: 0.0005 },
  sheetText: { margin: 0.01, d0: -0.075, d1: -0.035 },
  sheetRules: [0.0, 0.025, 0.05, 0.075],
} as const;

/** The lit tints: as bright as they go before the meter's cream burns white. */
const LIT = { window: 1.15, meter: 0.62 } as const;

/** A colour scaled by `k`, past 1 for a light that must never read dark. */
const bright = (c: Rgb, x: number): Rgb => [c[0] * x, c[1] * x, c[2] * x];

/**
 * The set and its microphone with `k`, their block centred on `a` 0:
 * case, feet, panel, meter, window, knobs and the microphone on its base.
 */
function radioBody(k: Kit, kitAt: KitAt, f0: Frame, s: Surfaces): void {
  const r = RADIO;
  const c = r.case;
  const black = s.tinted(RADIO_BLACK);
  const silver = s.tinted(KNOB_SILVER);
  // Four small feet, then the case on them and the panel on its front.
  for (const a of [c.a0 + r.foot.inset, c.a1 - r.foot.inset])
    for (const d of [c.d0 + r.foot.inset, c.d1 - r.foot.inset])
      k.cylinder(a, d, 0, c.h0, r.foot.r, 8, black);
  k.bevelBox(c.a0, c.a1, c.d0, c.d1, c.h0, c.h1, 0.004, s.tinted(RADIO_CASE));
  k.box(
    c.a0 + 0.003,
    c.a1 - 0.003,
    c.d1 - 0.002,
    r.face,
    c.h0 + 0.003,
    c.h1 - 0.003,
    s.tinted(RADIO_PANEL),
  );
  const f = r.face;
  // The signal meter: its lit scale and a black needle leaning right.
  const m = r.meter;
  k.box(
    m.a0,
    m.a1,
    f - 0.002,
    f + 0.001,
    m.h0,
    m.h1,
    s.blink(bright(METER_FACE, LIT.meter), 1),
  );
  k.extrude(
    tiltedBar(
      (m.a0 + m.a1) / 2 + 0.006,
      (m.h0 + m.h1) / 2,
      Math.PI / 2 - 0.5,
      0.03,
      0.0016,
    ),
    f + 0.0014,
    f + 0.002,
    black,
  );
  // The meter's dark frame, its scale's ticks, the last ones red, and a
  // dark foot.
  const frame = (a0: number, a1: number, h0: number, h1: number) => {
    k.box(a0, a1, f - 0.002, f + 0.0026, h0, h1, black);
  };
  frame(m.a0 - 0.002, m.a1 + 0.002, m.h1, m.h1 + 0.002);
  frame(m.a0 - 0.002, m.a1 + 0.002, m.h0 - 0.002, m.h0 + 0.006);
  frame(m.a0 - 0.002, m.a0, m.h0, m.h1);
  frame(m.a1, m.a1 + 0.002, m.h0, m.h1);
  for (let i = 0; i < 8; i++) {
    const a = m.a0 + 0.006 + i * 0.0058;
    k.panel(
      a,
      a + 0.0016,
      f + 0.0013,
      m.h1 - (i % 2 === 0 ? 0.011 : 0.009),
      m.h1 - 0.004,
      i > 5 ? s.tinted(RADIO_RED) : black,
    );
  }
  // The frequency window: a black bezel and six lit digit cells in it.
  const w = r.window;
  k.box(w.a0, w.a1, f - 0.002, f + 0.001, w.h0, w.h1, black);
  const cell = (w.a1 - w.a0 - 0.008) / r.digits;
  for (let i = 0; i < r.digits; i++) {
    const a0 = w.a0 + 0.004 + i * cell;
    k.box(
      a0 + 0.0015,
      a0 + cell - 0.0015,
      f + 0.001,
      f + 0.0017,
      w.h0 + 0.005,
      w.h1 - 0.005,
      s.blink(bright(WINDOW_DIGITS, LIT.window), 0),
    );
    // What is dark in the digit, just in front of its lit cell.
    const px = [(cell - 0.003) / 3, (w.h1 - w.h0 - 0.01) / 5] as const;
    for (const c of pixelRects(FREQUENCY[i] ?? []))
      k.panel(
        a0 + 0.0015 + c.col * px[0],
        a0 + 0.0015 + (c.col + c.len) * px[0],
        f + 0.0022,
        w.h1 - 0.005 - (c.row + c.rows) * px[1],
        w.h1 - 0.005 - c.row * px[1],
        black,
      );
  }
  // Two rows of push buttons under the window.
  for (let i = 0; i < 8; i++) {
    const a = w.a0 + 0.001 + (i % 4) * 0.0225;
    const h = i < 4 ? 0.056 : 0.043;
    k.box(
      a,
      a + 0.0195,
      f - 0.001,
      f + 0.003,
      h,
      h + 0.0095,
      s.tinted(i === 7 ? RADIO_RED : RADIO_BUTTON),
    );
  }
  // The big tuning knob in its dark ring, with a dark grip round it and a
  // finger dimple, and the small knobs.
  const kn = r.knob;
  k.extrude(discOutline(kn.a, kn.h, kn.r + 0.003, 16), f, f + 0.003, black);
  k.extrude(
    discOutline(kn.a, kn.h, kn.r * 0.8, 16),
    f + kn.d,
    f + kn.d + 0.002,
    s.tinted(RADIO_FIN),
  );
  k.extrude(discOutline(kn.a, kn.h, kn.r, 16), f - 0.001, f + kn.d, silver);
  k.extrude(
    discOutline(kn.a + kn.r * 0.45, kn.h + kn.r * 0.3, 0.0055, 8),
    f + kn.d + 0.002,
    f + kn.d + 0.003,
    silver,
  );
  const sm = r.small;
  for (let i = 0; i < sm.n; i++)
    k.extrude(
      discOutline(sm.a0 + i * sm.step, sm.h, sm.r, 8),
      f - 0.001,
      f + sm.d,
      silver,
    );
  // Slits in the case's top, and on its back its vents and the aerial's socket.
  const slit = leaf(kitAt, c.h1 + 0.0006, facetTint(s, RADIO_FIN));
  const shift = -f0.origin[0];
  for (let i = 0; i < 6; i++) {
    const d = -0.09 + i * 0.016;
    slit(shift - 0.12, shift + 0.03, d, d + 0.006);
  }
  const rear = kitAt(yawed(f0, 0, 0, Math.PI));
  for (let i = 0; i < 7; i++) {
    const a = -c.a0 - 0.03 - i * 0.02;
    rear.panel(a - 0.007, a, -c.d0 + 0.0015, 0.03, 0.095, s.tinted(RADIO_FIN));
  }
  rear.extrude(
    discOutline(-0.05, 0.05, 0.008, 8),
    -c.d0,
    -c.d0 + 0.009,
    silver,
  );
  // The desk microphone: base, push-to-talk bar, stem, head and cable.
  const mc = r.mic;
  k.cylinder(mc.a, mc.d, 0, 0.012, mc.base, 16, black);
  k.box(
    mc.a - 0.012,
    mc.a + 0.012,
    mc.d + mc.base - 0.014,
    mc.d + mc.base - 0.004,
    0.012,
    0.018,
    silver,
  );
  k.cylinder(mc.a, mc.d, 0.012, 0.11, mc.stem, 8, silver);
  k.lathe(
    mc.a,
    mc.d,
    ballProfile(mc.head, 0.135, 0.025),
    10,
    s.tinted(RADIO_PANEL),
  );
  k.cylinder(mc.a, mc.d, 0.131, 0.139, mc.head + 0.001, 12, silver);
  k.box(c.a1 - 0.002, mc.a - mc.base + 0.004, 0.016, 0.024, 0, 0.006, black);
}

/** The radio set: v0 the note stuck on it, v1 the sheet beside it. */
const radioSet: CurioRecipe = ({ k, kitAt, s, kind, variant }) => {
  const { hw, top } = curioHalf(kind, variant);
  const r = RADIO;
  const pen = s.tinted(NOTE_PEN);
  if (variant === 0) {
    radioBody(k, kitAt, ORIGIN, s);
    // The note stuck on the panel's top right edge, standing over the
    // case, and the writing on it.
    const n = r.note;
    const a1 = n.a0 + n.side;
    const d0 = r.face;
    const d1 = d0 + n.thick;
    k.box(n.a0, a1, d0, d1, n.h0, n.h0 + n.side, s.tinted(NOTE_YELLOW));
    const m = 0.005;
    markLines(
      k,
      MARKS.radioNote,
      [n.a0 + m, a1 - m, n.h0 + m, n.h0 + n.side - m],
      d1 + MARK_PROUD,
      pen,
    );
    if (n.h0 + n.side > top)
      throw new Error("the radio's note is taller than its box");
    return;
  }
  if (variant !== 1)
    throw new Error(`the radio set has no variant ${String(variant)}`);
  // The set at the left end and the A5 sheet beside it.
  const shift = -hw + r.block / 2;
  const place = offset(ORIGIN, shift, 0);
  radioBody(kitAt(place), kitAt, place, s);
  const sh = r.sheet;
  const a0 = shift + r.block / 2 + sh.gap;
  k.box(a0, a0 + sh.w, -sh.d / 2, sh.d / 2, 0, sh.thick, s.tinted(SHEET_PAPER));
  const t = r.sheetText;
  flatText(
    MARKS.radioNote,
    [a0 + t.margin, a0 + sh.w - t.margin, t.d0, t.d1],
    leaf(kitAt, 2 * sh.thick, facetTint(s, NOTE_PEN)),
  );
  for (const d of r.sheetRules)
    k.box(
      a0 + 0.01,
      a0 + sh.w - 0.01,
      d,
      d + 0.0014,
      sh.thick,
      sh.thick + 0.0002,
      s.tinted(SHEET_RULE),
    );
};

/** The figure and radio curios' recipes. */
export const FIGURE_RECIPES = {
  "penguin-figure": penguinFigure,
  "radio-set": radioSet,
} satisfies Record<
  Extract<CurioKind, "penguin-figure" | "radio-set">,
  CurioRecipe
>;
