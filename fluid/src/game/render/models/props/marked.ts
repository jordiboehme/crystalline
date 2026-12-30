/**
 * The rare props that carry a painted mark (2.6d): the marked crate and
 * the gravity console. Both carry the capsule maker's round C over its
 * word (`CAPSULE_LOGO`, `MARKS.capsuleWord`) in dark blue (`MARK_BLUE`) at
 * `DECAL_LIFT` off their faces (C16): the word with `pixelPanel`, the C
 * with true curves (`roundC`).
 *
 * - **Marked crate.** A sturdy pale grey cargo crate, 1.0 by 0.8 by 0.8 m,
 *   with dark grey corner guards up all four corners and edge ribs along
 *   the top and bottom edges of all four sides. The mark is stencilled
 *   large on all four sides, as a cargo crate is marked, so whichever
 *   way the crate turns and wherever it is seen from, a mark faces the
 *   viewer. The rare step's mark relabels one
 *   accepted crate (C12): variant 0 stands alone, variant 1 tops a large
 *   framed crate in the look's machine colour, 1.2 by 1.1 by 0.85 m, with
 *   pockets for a lifter's forks (`baseCrate`), so the stack is 1.65 m.
 *   The marked crate has a lid with clasps, slats and handles. No light.
 * - **Gravity console.** A short white pillar at waist height on a dark
 *   plinth, under a light grey deck that slants up towards the back. At
 *   the back an upright white facia stands above the deck and carries one
 *   large round dial (a dark rim, a white face, twelve dark ticks and a
 *   red needle) and a small dark screen with the readout
 *   in amber pixels: `1G` at rest, `300G` while it is on. A row of six chunky
 *   square buttons stands stepped along the slant; two of them carry lit lamp
 *   caps, green and red. The mark is on the pillar's front, below the deck.
 *   The console stands wall-side, backed to the wall and facing the room
 *   (C13).
 *
 * The kit has no pitched frame: a part is either upright or flat, and only
 * a side profile (`profileAlong`) can slant. So the deck is a profile and
 * the buttons stand on it as upright boxes stepped with its height, while
 * the dial and the screen, which are discs and panels, sit on the upright
 * facia above the deck's back edge, clear of it, rather than on the slant.
 *
 * Lights (C18): the console has a bank of its own, `gravity` (`PROP_BANK`,
 * `GRAVITY_GROUP`), which knows whether 300G is on. Both readouts are built,
 * in one size and flush right, each pixel once: the ones both light, the
 * ones of `1G` alone and the ones of `300G` alone each have a group, and
 * the bank lights the right two. The two lamp caps strobe in groups 3 and
 * 4. Their tints are set above 1 so that at `BLINK_LOW` each still shows
 * the lit colour of an unlit lamp (a plain green, a plain red), never a
 * dark hole, and at the flash it clips to a bright one. The other four
 * buttons are plain grey.
 */

import { FOOTPRINTS } from "../../../world/footprints";
import type { FloorPropKind } from "../../../world/types";
import { GRAVITY_GROUP } from "../../blink";
import { DECAL_LIFT, frameAt, type Kit } from "../../kit";
import type { Surface } from "../../geometry";
import type { Rgb } from "../../looks";
import {
  discOutline,
  profileAlong,
  tiltedBar,
  yawed,
  type KitAt,
  type Surfaces,
} from "../common";
import { quadFace, type P3 } from "../heroes/facets";
import { fit, pixelPanel, textRows } from "../heroes/pixels";
import { CAPSULE_LOGO, MARK_BLUE, MARKS } from "../marks";
import type { PropRecipe } from "./common";

/** A floor kind's half-extents along `a` and `d`, from its footprint. */
function halfSize(
  kind: FloorPropKind,
  variant: number,
): { hw: number; hd: number } {
  const size = FOOTPRINTS.prop[kind][variant];
  if (!size) throw new Error(`${kind}: no variant ${String(variant)}`);
  return { hw: size.width / 2, hd: size.depth / 2 };
}

/** The frame every recipe here builds in. */
const ORIGIN = frameAt([0, 0, 0], 0);

/** The crate's pale grey-white body. */
const CRATE_WHITE: Rgb = [0.86, 0.87, 0.88];

/** The crate's corner guards and edge ribs: a darker grey. */
const GUARD_GREY: Rgb = [0.45, 0.47, 0.5];

/** The marked crate's own height in metres; its half-width and half-depth come from its variant 0 footprint (`halfSize`). */
const CRATE_H = 0.8;

/** The height of the seam under its lid: over the mark's highest point. */
const LID_H = 0.705;

/** How far the crate's body sits inside its footprint, in metres. */
const CRATE_INSET = 0.015;

/** The corner guards' side, in metres. */
const GUARD = 0.06;

/** The edge ribs' height, in metres; they stand as proud of the body as the guards. */
const RIB_H = 0.04;

/**
 * How far the body's top sits under the guards' and ribs' tops, in
 * metres, so no top face is shared.
 */
const TOP_DROP = 0.012;

/** The round C's pixel size on the crate, in metres: 11 pixels, 0.374 m. */
const CRATE_LOGO_PX = 0.034;

/** The round C's top above the crate's foot, in metres. */
const CRATE_LOGO_TOP = 0.68;

/** The word's pixel size on the crate, in metres: 51 columns, 0.612 m. */
const CRATE_WORD_PX = 0.012;

/** The word's top above the crate's foot, in metres. */
const CRATE_WORD_TOP = 0.25;

/** The stack's base crate: its height and its inset from the footprint, in metres. */
const STACK_BASE_H = 0.85;
const STACK_INSET = 0.02;

/** The gravity console's plinth: dark. */
const PLINTH_DARK: Rgb = [0.25, 0.25, 0.27];

/** The console's pillar and facia: white. */
const PILLAR_WHITE: Rgb = [0.9, 0.9, 0.88];

/** The console's slanted deck: a light grey, a shade under the pillar's white. */
export const DECK_GREY: Rgb = [0.8, 0.8, 0.8];

/** The dial's rim and ticks and the unlit buttons' collars: near black. */
const DIAL_DARK: Rgb = [0.13, 0.13, 0.15];

/** The dial's needle: red. */
export const NEEDLE: Rgb = [0.85, 0.15, 0.1];

/** The readouts' pixels: an amber bright enough to glow, as they are lit steadily. */
export const READOUT: Rgb = [1.35, 0.68, 0.08];
/** The readout's window: plain black, as a pixel that is not lit is, so no digit shows that is off. */
export const READOUT_WINDOW: Rgb = [0, 0, 0];

/** The unlit buttons: a mid grey. */
const BUTTON_GREY: Rgb = [0.55, 0.56, 0.58];

/** The two lit buttons' plastic, green and red. */
const BUTTON_GREEN: Rgb = [0.2, 0.55, 0.25];
const BUTTON_RED: Rgb = [0.65, 0.14, 0.1];

/** The two lit buttons' lamp caps, above 1 so their low phase is the plastic's own colour. */
const LAMP_GREEN: Rgb = [0.9, 3.2, 1.0];
const LAMP_RED: Rgb = [3.2, 0.75, 0.55];

/** The console's pillar: its top, in metres (waist height). */
const PILLAR_TOP = 0.85;

/**
 * The deck's side profile, `[d, h]`: a 1.5 cm lip at the front, rising
 * 0.1 m to the back edge, where it meets the facia.
 */
const DECK: readonly (readonly [number, number])[] = [
  [0.22, PILLAR_TOP],
  [0.22, 0.865],
  [-0.2, 0.965],
  [-0.2, PILLAR_TOP],
];

/** The deck's top at depth `d`, read off the slant of `DECK`. */
function deckAt(d: number): number {
  const [f, b] = [DECK[1], DECK[2]];
  if (!f || !b) throw new Error("the deck profile");
  return f[1] + ((f[0] - d) / (f[0] - b[0])) * (b[1] - f[1]);
}

/** The facia's front face, in metres along `d`. */
const FACIA_FRONT = -0.2;

/** The console's top, in metres (C3). */
const CONSOLE_TOP = 1.15;

/** The dial: its centre along `a` and in height, and its rim's and face's radii. */
const DIAL = { a: -0.13, h: 1.058, rim: 0.085, face: 0.075 } as const;

/** The needle's length, width and lean from upright, towards `+a`. */
const NEEDLE_LEN = 0.065;
const NEEDLE_W = 0.008;
const NEEDLE_LEAN = (40 * Math.PI) / 180;

/** The screen's window, `a` and `h` ranges, and the readout's margin inside it. */
const SCREEN = { a0: 0.05, a1: 0.27, h0: 0.99, h1: 1.12 } as const;
const SCREEN_MARGIN = 0.015;

/** The buttons: their centres along `a`, their width, depth, front edge and height above the deck. */
const BUTTON_AS = [-0.25, -0.15, -0.05, 0.05, 0.15, 0.25] as const;
const BUTTON_W = 0.07;
const BUTTON_D = 0.05;
const BUTTON_FRONT = 0.1;
const BUTTON_H = 0.035;

/** The pillar's mark: the round C's pixel size and middle, the word's pixel size and middle. */
const PILLAR_LOGO_PX = 0.016;
const PILLAR_LOGO_MID = 0.6;
const PILLAR_WORD_PX = 0.0065;
const PILLAR_WORD_MID = 0.4;

/**
 * Two pixel pictures of one height laid over each other flush right, as
 * three of the wider one's size with no lit cell in common: what both
 * light, and what only `a` or only `b` does.
 */
export function sharedRows(
  a: readonly string[],
  b: readonly string[],
): { both: string[]; onlyA: string[]; onlyB: string[] } {
  const width = Math.max(a[0]?.length ?? 0, b[0]?.length ?? 0);
  const pick = (keep: (inA: boolean, inB: boolean) => boolean) =>
    a.map((row, y) => {
      const [ra, rb] = [row, b[y] ?? ""].map((r) => r.padStart(width, "."));
      return Array.from({ length: width }, (_, x) =>
        keep(ra?.[x] === "#", rb?.[x] === "#") ? "#" : ".",
      ).join("");
    });
  return {
    both: pick((inA, inB) => inA && inB),
    onlyA: pick((inA, inB) => inA && !inB),
    onlyB: pick((inA, inB) => !inA && inB),
  };
}

/** A picture's width in metres at pixel size `px`. */
const widthOf = (rows: readonly string[], px: number) =>
  (rows[0]?.length ?? 0) * px;

/** How many pieces a full round of the mark's ring is drawn in. */
const MARK_SIDES = 28;

/** Half the opening of the round C, to its right, in pieces of the ring. */
const MARK_GAP = 3;

/**
 * The round C (`CAPSULE_LOGO`) with true curves, as wide as the picture is
 * at pixel size `px`: a ring, and inside it a C open to the right. On a
 * crate's side the picture's own pixels would be as big as a hand.
 */
function roundC(k: Kit, d: number, mid: number, px: number, s: Surface): void {
  const arc = (r0: number, r1: number, from: number, to: number) => {
    const at = (r: number, i: number): P3 => {
      const t = (2 * Math.PI * i) / MARK_SIDES;
      return [r * px * Math.cos(t), d, mid + r * px * Math.sin(t)];
    };
    for (let i = from; i < to; i++)
      quadFace(k, at(r1, i), at(r1, i + 1), at(r0, i + 1), at(r0, i), s);
  };
  arc(4.65, CAPSULE_LOGO.length / 2, 0, MARK_SIDES);
  arc(2.1, 3.4, MARK_GAP, MARK_SIDES - MARK_GAP);
}

/**
 * The round C over the word, centred on `a` 0 at depth `d` of kit `k`,
 * facing `+d` in blue: the logo's middle at `logoMid`, the word's at
 * `wordMid`.
 */
function mark(
  k: Kit,
  s: Surfaces,
  d: number,
  logoPx: number,
  logoMid: number,
  wordPx: number,
  wordMid: number,
): void {
  const blue = s.tinted(MARK_BLUE);
  const lit = (ch: string) => (ch === "." ? null : blue);
  const word = textRows(MARKS.capsuleWord);
  roundC(k, d, logoMid, logoPx, blue);
  pixelPanel(
    k,
    word,
    -widthOf(word, wordPx) / 2,
    wordMid + (word.length * wordPx) / 2,
    wordPx,
    d,
    lit,
  );
}

/**
 * The marked crate standing at `h0`: the pale body, the four corner
 * guards, the eight edge ribs between them and the mark on all four
 * sides.
 */
function markedBox(k: Kit, kitAt: KitAt, s: Surfaces, h0: number): void {
  const { hw, hd } = halfSize("marked-crate", 0);
  const h = CRATE_H;
  const bw = hw - CRATE_INSET;
  const bd = hd - CRATE_INSET;
  const white = s.tinted(CRATE_WHITE);
  const grey = s.tinted(GUARD_GREY);
  k.bevelBox(-bw, bw, -bd, bd, h0, h0 + h - TOP_DROP, 0.02, white);
  for (const sa of [-1, 1] as const)
    for (const sd of [-1, 1] as const)
      k.box(
        sa * hw,
        sa * (hw - GUARD),
        sd * hd,
        sd * (hd - GUARD),
        h0,
        h0 + h,
        grey,
      );
  // The ribs run between the guards, sunk as deep into the body as they
  // stand proud of it.
  const ia = hw - GUARD;
  const id = hd - GUARD;
  for (const [r0, r1] of [
    [h0, h0 + RIB_H],
    [h0 + h - RIB_H, h0 + h],
  ] as const)
    for (const sgn of [-1, 1] as const) {
      k.box(-ia, ia, sgn * (bd - CRATE_INSET), sgn * hd, r0, r1, grey);
      k.box(sgn * (bw - CRATE_INSET), sgn * hw, -id, id, r0, r1, grey);
    }
  // The lid: a seam all round under it, a clasp at each corner of the two
  // long sides, and on its top four slats and two folded handles.
  const dark = s.tinted(PLINTH_DARK);
  const top = h0 + h - TOP_DROP;
  for (const sgn of [-1, 1] as const) {
    const [f0, f1] = [sgn * (bd - 0.01), sgn * (bd + DECAL_LIFT)];
    k.box(-ia, ia, f0, f1, h0 + LID_H, h0 + LID_H + 0.008, dark);
    const [e0, e1] = [sgn * (bw - 0.01), sgn * (bw + DECAL_LIFT)];
    k.box(e0, e1, -id, id, h0 + LID_H, h0 + LID_H + 0.008, dark);
    for (const a of [-0.36, 0.36]) {
      k.box(
        a - 0.035,
        a + 0.035,
        f0,
        sgn * (bd + 0.004),
        h0 + LID_H - 0.05,
        h0 + LID_H + 0.035,
        grey,
      );
      k.box(
        a - 0.015,
        a + 0.015,
        f0,
        sgn * hd,
        h0 + LID_H - 0.035,
        h0 + LID_H + 0.02,
        dark,
      );
    }
    k.box(
      -0.1,
      0.1,
      sgn * (bd - 0.13),
      sgn * (bd - 0.17),
      top - 0.01,
      top + DECAL_LIFT,
      dark,
    );
  }
  for (const a of [-0.3, -0.1, 0.1, 0.3])
    k.box(a - 0.03, a + 0.03, -0.16, 0.16, top - 0.01, top + DECAL_LIFT, grey);
  const markOn = (kk: Kit, face: number) =>
    mark(
      kk,
      s,
      face + DECAL_LIFT,
      CRATE_LOGO_PX,
      h0 + CRATE_LOGO_TOP - (CAPSULE_LOGO.length * CRATE_LOGO_PX) / 2,
      CRATE_WORD_PX,
      h0 + CRATE_WORD_TOP - (5 * CRATE_WORD_PX) / 2,
    );
  // Each side in a frame turned so its `d` runs out of that side (the
  // front, `+a`, the back, `-a`), so every mark reads the right way round
  // from outside.
  const sides = [
    [0, bd],
    [-Math.PI / 2, bw],
    [Math.PI, bd],
    [Math.PI / 2, bw],
  ] as const;
  for (const [yaw, face] of sides)
    markOn(yaw === 0 ? k : kitAt(yawed(ORIGIN, 0, 0, yaw)), face);
}

/**
 * The large crate under the stack's marked one, `hw` by `hd` at its
 * widest: the body in the look's machine colour, dark corner posts and
 * rails, two uprights on each side, and in the foot of the long sides two
 * pockets for a lifter's forks.
 */
function baseCrate(k: Kit, kitAt: KitAt, s: Surfaces): void {
  const { hw, hd } = halfSize("marked-crate", 1);
  const [bw, bd] = [hw - 0.045, hd - 0.045];
  const [ow, od] = [hw - STACK_INSET, hd - STACK_INSET];
  const h = STACK_BASE_H;
  // The frame rises round the crate that stands on the body's top.
  const rim = h + TOP_DROP;
  const grey = s.tinted(GUARD_GREY);
  const dark = s.tinted(PLINTH_DARK);
  k.box(-bw, bw, -bd, bd, 0.01, h, s.body);
  for (const sa of [-1, 1] as const)
    for (const sd of [-1, 1] as const)
      k.box(sa * (ow - 0.08), sa * ow, sd * (od - 0.08), sd * od, 0, rim, grey);
  for (const [yaw, half, out] of [
    [0, ow, od],
    [Math.PI, ow, od],
    [Math.PI / 2, od, ow],
    [-Math.PI / 2, od, ow],
  ] as const) {
    const ks = kitAt(yawed(ORIGIN, 0, 0, yaw));
    const run = half - 0.08;
    ks.box(-run, run, out - 0.08, out - 0.012, 0, 0.14, grey);
    ks.box(-run, run, out - 0.08, out - 0.012, h - 0.07, rim, grey);
    for (const a of [-0.19, 0.19])
      ks.box(a - 0.03, a + 0.03, out - 0.04, out - 0.022, 0.13, h - 0.06, grey);
    if (half === ow)
      for (const a of [-0.28, 0.28])
        ks.box(a - 0.09, a + 0.09, out - 0.02, out, 0.03, 0.105, dark);
  }
}

/** The marked crate: alone, or on top of a large plain crate. */
const markedCrate: PropRecipe = ({ k, kitAt, s, variant }) => {
  if (variant === 0) {
    markedBox(k, kitAt, s, 0);
    return;
  }
  baseCrate(k, kitAt, s);
  markedBox(k, kitAt, s, STACK_BASE_H);
};

/** The dial on the facia: rim, face, ticks, needle and hub, each a step nearer the room. */
function dial(k: Kit, s: Surfaces): void {
  const { a, h } = DIAL;
  const dark = s.tinted(DIAL_DARK);
  k.extrude(discOutline(a, h, DIAL.rim, 20), FACIA_FRONT, -0.19, dark);
  k.extrude(
    discOutline(a, h, DIAL.face, 20),
    FACIA_FRONT,
    -0.188,
    s.tinted(PILLAR_WHITE),
  );
  for (let i = 0; i < 12; i++) {
    const t = (2 * Math.PI * i) / 12;
    const long = i % 3 === 0;
    const len = long ? 0.018 : 0.011;
    const r = DIAL.face - 0.006 - len / 2;
    k.extrude(
      tiltedBar(
        a + r * Math.cos(t),
        h + r * Math.sin(t),
        t,
        len,
        long ? 0.006 : 0.004,
      ),
      -0.188,
      -0.186,
      dark,
    );
  }
  const t = Math.PI / 2 - NEEDLE_LEAN;
  k.extrude(
    tiltedBar(
      a + (NEEDLE_LEN / 2) * Math.cos(t),
      h + (NEEDLE_LEN / 2) * Math.sin(t),
      t,
      NEEDLE_LEN,
      NEEDLE_W,
    ),
    -0.188,
    -0.184,
    s.tinted(NEEDLE),
  );
  k.extrude(discOutline(a, h, 0.009, 8), -0.188, -0.182, dark);
}

/** The gravity console: plinth, pillar, slanted deck, facia, dial, screen, buttons and mark. */
const gravityConsole: PropRecipe = ({ k, kitAt, s }) => {
  const white = s.tinted(PILLAR_WHITE);
  const { hw } = halfSize("gravity-console", 0);
  k.box(-0.22, 0.22, -0.17, 0.17, 0, 0.05, s.tinted(PLINTH_DARK));
  k.bevelBox(-0.2, 0.2, -0.15, 0.15, 0.05, PILLAR_TOP, 0.02, white);
  profileAlong(kitAt, ORIGIN, DECK, -hw, hw, s.tinted(DECK_GREY));
  k.box(-hw, hw, -0.25, FACIA_FRONT, PILLAR_TOP, CONSOLE_TOP, white);
  dial(k, s);
  // The screen's black window and its two readouts, `300G` fitted inside a margin.
  const screenFront = FACIA_FRONT + 0.005;
  k.box(
    SCREEN.a0,
    SCREEN.a1,
    FACIA_FRONT,
    screenFront,
    SCREEN.h0,
    SCREEN.h1,
    s.tinted(READOUT_WINDOW),
  );
  const rows = textRows(MARKS.gravity);
  const { px, left, top } = fit(
    rows,
    SCREEN.a0 + SCREEN_MARGIN,
    SCREEN.a1 - SCREEN_MARGIN,
    SCREEN.h0 + SCREEN_MARGIN,
    SCREEN.h1 - SCREEN_MARGIN,
  );
  const { both, onlyA, onlyB } = sharedRows(textRows(MARKS.gravityRest), rows);
  for (const [part, group] of [
    [both, GRAVITY_GROUP.both],
    [onlyA, GRAVITY_GROUP.rest],
    [onlyB, GRAVITY_GROUP.on],
  ] as const) {
    const readout = s.blink(READOUT, group);
    pixelPanel(k, part, left, top, px, screenFront + DECAL_LIFT, (ch) =>
      ch === "#" ? readout : null,
    );
  }
  // The buttons, each standing on the slant from the deck's height at its
  // front edge, its back sunk into the rising deck behind it.
  const foot = deckAt(BUTTON_FRONT);
  const back = BUTTON_FRONT - BUTTON_D;
  BUTTON_AS.forEach((a, i) => {
    const [a0, a1] = [a - BUTTON_W / 2, a + BUTTON_W / 2];
    const lamp = i === 1 ? LAMP_GREEN : i === 4 ? LAMP_RED : null;
    const plastic = i === 1 ? BUTTON_GREEN : i === 4 ? BUTTON_RED : BUTTON_GREY;
    k.box(a0, a1, back, BUTTON_FRONT, foot, foot + BUTTON_H, s.tinted(plastic));
    if (lamp === null) return;
    const c = 0.007;
    k.box(
      a0 + c,
      a1 - c,
      back + c,
      BUTTON_FRONT - c,
      foot + BUTTON_H,
      foot + BUTTON_H + 0.003,
      s.blink(lamp, i === 1 ? GRAVITY_GROUP.green : GRAVITY_GROUP.red),
    );
  });
  mark(
    k,
    s,
    0.15 + DECAL_LIFT,
    PILLAR_LOGO_PX,
    PILLAR_LOGO_MID,
    PILLAR_WORD_PX,
    PILLAR_WORD_MID,
  );
};

/** The marked rare props' recipes. */
export const MARKED_RECIPES = {
  "marked-crate": markedCrate,
  "gravity-console": gravityConsole,
} satisfies Record<
  Extract<FloorPropKind, "marked-crate" | "gravity-console">,
  PropRecipe
>;
