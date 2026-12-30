/**
 * The retro desk curios' recipes (2.6b): the pocket console standing on its
 * foot, the home-computer tape drive, the portable tape player with its
 * headphones, the video tape (in its sleeve, or lying bare beside it) and
 * the beige laptop. Colours and helpers stay in this file, which imports
 * only `common.ts` of the curio batches.
 *
 * Each follows its original's shape closely. The console, the tape drive
 * and the tape player carry their originals' badges (2.6f C13), the
 * strings of `MARKS` (`marks.ts`); the video tape and the laptop carry
 * none of their originals' names:
 * - The console is a tall light grey brick standing upright on a small dark
 *   foot (C15), its lower right corner a big round one. Its upper half
 *   holds a violet-grey bezel with two fine stripes round a pale
 *   yellow-green screen showing dark pixels, with a red battery light on
 *   the bezel left of the screen. Below: a black cross pad, two round
 *   magenta buttons in a slanted field, two small dark oblong buttons in
 *   the middle and six slanted speaker slits bottom right. In its back sits
 *   the cartridge, between four screws. The
 *   screen swaps two block-pixel pictures of our own (C16): a title word
 *   over a row of blocks (`CONSOLE_TITLE`) and a well with a stack and a
 *   falling piece (`CONSOLE_PLAY`).
 * - The tape drive is a low cream wedge with round corners: four thin
 *   raised ribs at the back, a silver plate with a dark cassette window
 *   (two reel hubs, an orange label), a red light, and a flat key deck at
 *   the front, 0.045 high, with six dark brown piano keys along its front
 *   edge, a small counter window with a pale strip and a reset knob, and a thick
 *   dark cable leaving the back and lying along it.
 * - The tape player lies flat: a blue body with a silver strip along
 *   one side, a framed lid window showing a cassette (a pale label strip,
 *   two hubs), a row of keys on the strip with one bright orange, two
 *   jacks and a slide switch on its side. Beside it lie the headphones:
 *   two thin dark earcups with thick round orange foam pads, joined by
 *   dark arms and a thin wire band lying on the surface, and a thin cable from one
 *   cup to a jack.
 * - The video tape is a black brick in a white card sleeve with a blue end
 *   and four slanted coloured bars, open at one short end where the tape
 *   looks out (v0), or lying bare beside its empty sleeve (v1): a lined
 *   label between two clear windows with a full and a nearly empty reel, and
 *   a label with the same bars on its long side.
 * - The laptop is a thick beige base with bevelled edges, a raised band at
 *   the back holding two dark drive slots either side of a small latch, a
 *   dark key well with 52 chunky light keys in five rows (the front row
 *   with a long bar), a plain palm rest in front of it, and a beige lid tilted back 15 degrees from vertical
 *   carrying the grey-green screen in a wide bezel in front and a block
 *   pixel "<=>" on the screen's face, in dark green-grey ink (C17).
 *
 * The badges (C17): the console's two words side by side on the grey
 * under its bezel, off the blinking screen, as `pixelPanel` quads
 * `MARK_PROUD` in front of the face. The drive's and the player's lie on
 * faces that look up, where no quad can lie (a kit frame only turns about
 * the upright), so each is built from thin pieces `MARK_PROUD` thick
 * instead: the drive's word as slabs on the plate's slope in front of its
 * window, the player's two words as boxes on its lid, the maker's at the
 * top end and the model's at the far end. Each piece is a run of lit
 * cells merged with the runs straight under it (`pixelRects`), which
 * keeps the player inside the curio budget. Both read from the curio's
 * front (`+d`), their first row towards `-d`.
 *
 * The laptop's lid is the one part that tilts. The kit has no pitched
 * frames, so the lid, its screen and every run of the mark are
 * `profileAlong` slabs of quadrilaterals in the lid's own `(s, o)` terms
 * (`LAPTOP_LID`): `s` up the lid from its hinge edge, `o` through it from
 * its back face (0) to its front face (`thickness`).
 *
 * Only the console blinks (C16): its title picture is groups 0 to 3 and
 * its play picture groups 4 to 7 of the `swap` bank, one group per column
 * quarter (`blinkPicture`), and no cell is in both. Its pixels are dark
 * on a pale screen, so a picture shows while its own groups are low (see
 * `CONSOLE_SCREEN`). The screen and the battery light are steady
 * `s.signal`s and the laptop's screen a steady `s.glow`; nothing else
 * lights.
 */

import type { CurioKind } from "../../../world/types";
import type { Surface } from "../../geometry";
import { DECAL_LIFT, frameAt, type Frame, type Kit } from "../../kit";
import type { Rgb } from "../../looks";
import {
  discOutline,
  profileAlong,
  tiltedBar,
  yawed,
  type KitAt,
  type Surfaces,
} from "../common";
import {
  blinkPicture,
  fit,
  MARK_PROUD,
  pixelPanel,
  pixelRuns,
  textRows,
} from "../heroes/pixels";
import { MARKS } from "../marks";
import {
  curioHalf,
  flatFace,
  facetTint,
  flatText,
  leaf,
  smoothLathe,
  type CurioRecipe,
  type Point,
} from "./common";

/** A point of a side profile: depth `d`, height `h`. */
type DH = readonly [d: number, h: number];

/** The frame every curio is built in: the origin at turn 0. */
const ORIGIN: Frame = frameAt([0, 0, 0], 0);

// --- Shared helpers --------------------------------------------------------

/**
 * A short cylinder whose axis runs along `d` from `d0` to `d1` at `(a,
 * h)`: `cylinderAlong` in a frame yawed a quarter, whose `along` is the
 * old `inward`. A point `(a', d')` of that frame is `(a - d', a')` in the
 * origin's terms, so the axis at `d' = 0` lies at `a`. For round buttons
 * on an upright face, jack sockets and plugs.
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

/**
 * A flat bar lying in plan from `(a0, d0)` to `(a1, d1)`, `width` wide and
 * running `h0` to `h1` in height, stretched `width / 2` past each end so a
 * chain of bars closes its corners: a box in a frame yawed along the bar.
 * For the headphones' wire band and cable.
 */
function planBar(
  kitAt: KitAt,
  a0: number,
  d0: number,
  a1: number,
  d1: number,
  width: number,
  h0: number,
  h1: number,
  s: Surface,
): void {
  const len = Math.hypot(a1 - a0, d1 - d0) / 2 + width / 2;
  const angle = Math.atan2(d1 - d0, a1 - a0);
  kitAt(yawed(ORIGIN, (a0 + a1) / 2, (d0 + d1) / 2, angle)).box(
    -len,
    len,
    -width / 2,
    width / 2,
    h0,
    h1,
    s,
  );
}

/**
 * A rectangle from `(a0, h0)` to `(a1, h1)` with round corners as an outline
 * for `extrude`: the radii go clockwise from the top left as the front
 * shows it, four steps to a big corner and one to a small one.
 */
function roundedBox(
  a0: number,
  a1: number,
  h0: number,
  h1: number,
  radii: readonly [number, number, number, number],
): [number, number][] {
  const [tl, tr, br, bl] = radii;
  return (
    [
      [a0 + tl, h1 - tl, tl, Math.PI],
      [a1 - tr, h1 - tr, tr, Math.PI / 2],
      [a1 - br, h0 + br, br, 0],
      [a0 + bl, h0 + bl, bl, -Math.PI / 2],
    ] as const
  ).flatMap(([a, h, r, from]) => {
    const steps = r > 0.006 ? 4 : 1;
    return Array.from({ length: steps + 1 }, (_, i): [number, number] => {
      const t = from - (i / steps) * (Math.PI / 2);
      return [a + r * Math.cos(t), h + r * Math.sin(t)];
    });
  });
}

// --- Pocket console --------------------------------------------------------

/** The console's body: a light warm grey. */
const CONSOLE_BODY: Rgb = [0.72, 0.71, 0.68];

/** The screen's bezel: a dark violet grey round the screen. */
const CONSOLE_BEZEL: Rgb = [0.33, 0.33, 0.4];

/** The two fine stripes over the screen: a magenta and a navy. */
const CONSOLE_STRIPES: readonly Rgb[] = [
  [0.55, 0.12, 0.32],
  [0.12, 0.13, 0.42],
];

/** Grooves and screws: the body's grey in deep shade. */
const CONSOLE_GROOVE: Rgb = [0.4, 0.4, 0.38];

/** The slanted field the round buttons sit in: the body, a shade lighter. */
const CONSOLE_FIELD: Rgb = [0.8, 0.79, 0.76];

/** The cartridge in the back: a darker grey. */
const CONSOLE_CART: Rgb = [0.52, 0.52, 0.52];

/**
 * The screen: a pale yellow-green, and the colour of its pixels too. The
 * screen is a steady `s.signal` and each pixel a blinking light of the
 * same tint, so a pixel whose group is lit matches the screen and vanishes
 * into it, and one whose group is low (`BLINK_LOW`) reads as a dark olive
 * dot: dark pixels on a pale screen, like the original's unlit display.
 * Shown through `SIGNAL_GAIN`, this tint lands near the original's pale
 * (0.75, 0.8, 0.6).
 */
export const CONSOLE_SCREEN: Rgb = [0.56, 0.6, 0.402];

/** The cross pad: all but black. */
const CONSOLE_PAD: Rgb = [0.08, 0.08, 0.08];

/** The two round buttons: a magenta. */
const CONSOLE_BUTTON: Rgb = [0.55, 0.07, 0.25];

/** The two small oblong buttons and the power switch: a dark grey. */
const CONSOLE_SMALL: Rgb = [0.2, 0.2, 0.2];

/** The battery light: red. */
export const CONSOLE_LED: Rgb = [0.8, 0.1, 0.1];

/** The speaker slits: a grey a step darker than the body, a groove in shade. */
const CONSOLE_SLIT: Rgb = [0.38, 0.38, 0.36];

/** The foot stand: a dark charcoal. */
const CONSOLE_STAND: Rgb = [0.12, 0.12, 0.13];

/** The badge's letters under the bezel: a dark navy, as the original prints them. */
export const CONSOLE_BADGE_INK: Rgb = [0.1, 0.12, 0.32];

/**
 * The console's badge (2.6f C13): the box `[a0, a1, h0, h1]` both words
 * are fitted into together, on the grey front between the controls
 * and the bezel's foot (0.088), and the dark
 * columns between the maker's word on the left and the console's name on
 * the right, wider than the space inside the name so the two read as
 * two marks. Both words share one pixel, about 1.2 mm, which the width
 * sets.
 */
const CONSOLE_BADGE = {
  box: [-0.042, 0.042, 0.0805, 0.0875],
  gap: 6,
} as const;

/**
 * The console's layout in metres (`a` across, `d` out of its face, `h`
 * up), the body 0.09 wide, 0.032 deep and 0.148 tall:
 * - `plate`: the foot plate's height (the plate fills the curio's box);
 * - `back`, `front`: the body's back and its front face;
 * - `half`: the body's half width;
 * - `switchH`: the power switch on the body's top, which ends at the
 *   curio's top, so the body ends that much under it;
 * - `bezel` and `lcd`: the bezel's and the screen window's `[a0, a1, h0,
 *   h1]`;
 * - `bezelFront`: the bezel's face, a little proud of the body's;
 * - `pixD`: the depth of the screen's pixels, `MARK_PROUD` in front of the
 *   pale screen, which lies on the bezel.
 */
const CONSOLE = {
  plate: 0.006,
  back: -0.018,
  front: 0.013,
  half: 0.045,
  switchH: 0.001,
  bezel: [-0.037, 0.037, 0.088, 0.146],
  lcd: [-0.025, 0.025, 0.094, 0.14],
  bezelFront: 0.0142,
  pixD: 0.0169,
} as const;

/** The pictures' width in pixels. */
const SCREEN_COLS = 17;

/** A dark row of a picture. */
const DARK_ROW = ".".repeat(SCREEN_COLS);

/**
 * The console screen's title picture: the word BLOK in the block-pixel
 * font over a row of four blocks, 17 by 16 pixels, `#` a pixel. Blink
 * groups 0 to 3 of the swap bank, one per column quarter. No cell of it is a pixel in
 * `CONSOLE_PLAY` too, so the two pictures never share a quad.
 */
export const CONSOLE_TITLE: readonly string[] = [
  DARK_ROW,
  DARK_ROW,
  DARK_ROW,
  ...textRows("BLOK").map((r) => `.${r}.`),
  DARK_ROW,
  DARK_ROW,
  "...##.##.##.##...",
  DARK_ROW,
  DARK_ROW,
  DARK_ROW,
  DARK_ROW,
  DARK_ROW,
];

/**
 * The console screen's play picture: a well (two walls and a floor), a
 * ragged stack of blocks at its bottom and one T-shaped piece falling near
 * its top, 17 by 16 pixels, `#` a pixel. Blink groups 4 to 7 of the swap
 * bank, one per column quarter.
 */
export const CONSOLE_PLAY: readonly string[] = [
  "#...............#",
  "#......###......#",
  "#.......#.......#",
  "#...............#",
  "#...............#",
  "#...............#",
  "#...............#",
  "#...............#",
  "#...............#",
  "#...............#",
  "#...............#",
  "#...........##..#",
  "#.##.......####.#",
  "#####.##.########",
  "###.#############",
  "#################",
];

/**
 * The pocket console, upright on its foot (C15), its screen facing `+d`.
 * The plate fills the curio's box; a lip at its front and a slanted prop
 * behind hold the body. The upper half is built round its screen: a back
 * slab, a body-coloured frame round the bezel, the bezel as a frame round
 * the screen window and the pale screen at the bottom of that window.
 */
const pocketConsole: CurioRecipe = ({ k, kitAt, s, variant, kind }) => {
  const { hw, hd, top } = curioHalf(kind, variant);
  const C = CONSOLE;
  const body = s.tinted(CONSOLE_BODY);
  const stand = s.tinted(CONSOLE_STAND);
  const bodyTop = top - C.switchH;

  // The foot: plate, front lip and back prop.
  k.box(-hw, hw, -hd, hd, 0, C.plate, stand);
  k.box(-0.04, 0.04, C.front, C.front + 0.006, C.plate, 0.012, stand);
  const propTop: DH = [C.back, 0.075];
  const propFoot: DH = [-hd + 0.003, C.plate];
  profileAlong(
    kitAt,
    ORIGIN,
    tiltedBar(
      (propTop[0] + propFoot[0]) / 2,
      (propTop[1] + propFoot[1]) / 2,
      Math.atan2(propTop[1] - propFoot[1], propTop[0] - propFoot[0]),
      Math.hypot(propTop[0] - propFoot[0], propTop[1] - propFoot[1]),
      0.004,
    ),
    -0.02,
    0.02,
    stand,
  );

  // The body in one piece with its big round corner at the lower right, a
  // groove under its top edge, and the bezel laid on its front with the
  // screen on it.
  const w = C.half;
  const [b0, b1, bh0, bh1] = C.bezel;
  const [l0, l1, lh0, lh1] = C.lcd;
  k.extrude(
    roundedBox(-w, w, C.plate, bodyTop, [0.004, 0.004, 0.02, 0.004]),
    C.back,
    C.front,
    body,
  );
  const groove = s.tinted(CONSOLE_GROOVE);
  const front = C.front + 0.0006;
  k.panel(
    -w + 0.001,
    w - 0.001,
    front,
    bodyTop - 0.0056,
    bodyTop - 0.0044,
    groove,
  );
  k.extrude(
    roundedBox(b0, b1, bh0, bh1, [0.003, 0.003, 0.011, 0.003]),
    C.front - 0.001,
    C.bezelFront,
    s.tinted(CONSOLE_BEZEL),
  );
  CONSOLE_STRIPES.forEach((c, i) => {
    const h = bh1 - 0.0022 - i * 0.0021;
    for (const [a0, a1] of [
      [b0 + 0.003, -0.016],
      [0.016, b1 - 0.003],
    ] as const)
      k.panel(a0, a1, C.bezelFront + 0.0005, h - 0.0012, h, s.tinted(c));
  });
  k.box(
    l0,
    l1,
    C.bezelFront - 0.001,
    C.pixD - MARK_PROUD,
    lh0,
    lh1,
    s.signal(CONSOLE_SCREEN),
  );

  // The battery light on the bezel, left of the screen.
  const ledA = (b0 + l0) / 2;
  const ledH = 0.124;
  k.box(
    ledA - 0.0015,
    ledA + 0.0015,
    C.bezelFront,
    C.bezelFront + 0.0015,
    ledH - 0.0015,
    ledH + 0.0015,
    s.signal(CONSOLE_LED),
  );

  // The back: the cartridge in its slot with its grip lines, four screws.
  const rear = kitAt(yawed(ORIGIN, 0, 0, Math.PI));
  const rb = -C.back;
  rear.box(
    -0.031,
    0.031,
    rb,
    rb + 0.0035,
    0.094,
    bodyTop - 0.002,
    s.tinted(CONSOLE_CART),
  );
  for (let i = 0; i < 4; i++) {
    const h = bodyTop - 0.008 - i * 0.004;
    rear.panel(-0.024, 0.024, rb + 0.0041, h - 0.0015, h, groove);
  }
  for (const a of [-0.038, 0.038])
    for (const h of [0.03, 0.084])
      rear.extrude(discOutline(a, h, 0.0026, 6), rb, rb + 0.0008, groove);

  // The power switch on the top edge, which is the curio's highest point.
  k.box(-0.035, -0.022, -0.008, 0.002, bodyTop, top, s.tinted(CONSOLE_SMALL));

  // The controls on the lower front.
  const face = C.front;
  const pad = s.tinted(CONSOLE_PAD);
  const [padA, padH, arm, thick] = [-0.024, 0.052, 0.0105, 0.0035];
  k.box(
    padA - arm,
    padA + arm,
    face,
    face + 0.0035,
    padH - thick,
    padH + thick,
    pad,
  );
  k.box(
    padA - thick,
    padA + thick,
    face,
    face + 0.0035,
    padH - arm,
    padH + arm,
    pad,
  );
  k.extrude(
    discOutline(padA, padH, 0.0028, 8),
    face + 0.0035,
    face + 0.004,
    s.tinted(CONSOLE_SMALL),
  );
  // The two round buttons on their slanted field.
  const field = tiltedBar(0.022, 0.0485, 0.42, 0.0365, 0.0165);
  k.extrude(field, face, face + 0.0008, s.tinted(CONSOLE_FIELD));
  const button = s.tinted(CONSOLE_BUTTON);
  for (const [a, h] of [
    [0.0128, 0.0444],
    [0.0312, 0.0526],
  ] as const)
    cylinderAlongD(kitAt, a, h, face, face + 0.0042, 0.0064, 10, button);
  const small = s.tinted(CONSOLE_SMALL);
  for (const a of [-0.0125, 0.0025])
    k.extrude(
      tiltedBar(a, 0.0275, 0.42, 0.0115, 0.0036),
      face,
      face + 0.002,
      small,
    );
  // The speaker's slits, leaning left, their row rising to the right.
  const slit = s.tinted(CONSOLE_SLIT);
  for (let i = 0; i < 6; i++)
    k.extrude(
      tiltedBar(0.0165 + i * 0.0043, 0.0178 + i * 0.0019, 2.02, 0.0135, 0.0016),
      face,
      face + 0.0008,
      slit,
    );

  // The screen's two pictures, which the swap bank shows in turn: a
  // picture's pixels go dark while its own groups are low, so the title
  // (groups 0 to 3) shows while the play picture's groups are lit and
  // melt into the screen, and the other way round.
  const screen = [
    l0 + 0.0015,
    l1 - 0.0015,
    lh0 + 0.0015,
    lh1 - 0.0015,
  ] as const;
  const ink = (ch: string) => (ch === "#" ? CONSOLE_SCREEN : null);
  blinkPicture(k, s, CONSOLE_TITLE, screen, C.pixD, 0, ink);
  blinkPicture(k, s, CONSOLE_PLAY, screen, C.pixD, 4, ink);

  // The badge under the bezel, the maker's word left of the console's
  // name: two marks at one pixel, steady, off the screen's blink bank.
  const [maker, name] = MARKS.consoleBadge.map((w) => textRows(w));
  const both = (maker ?? []).map(
    (r, i) => r + ".".repeat(CONSOLE_BADGE.gap) + (name?.[i] ?? ""),
  );
  const at = fit(both, ...CONSOLE_BADGE.box);
  const badge = s.tinted(CONSOLE_BADGE_INK);
  const letters = (ch: string) => (ch === "#" ? badge : null);
  const badgeFace = C.front + MARK_PROUD;
  pixelPanel(k, maker ?? [], at.left, at.top, at.px, badgeFace, letters);
  const nameLeft =
    at.left + ((maker?.[0]?.length ?? 0) + CONSOLE_BADGE.gap) * at.px;
  pixelPanel(k, name ?? [], nameLeft, at.top, at.px, badgeFace, letters);
};

// --- Tape drive ------------------------------------------------------------

/** The tape drive's body: a light warm cream. */
const DRIVE_BODY: Rgb = [0.88, 0.85, 0.75];

/** The plate round the window: a brushed silver. */
export const DRIVE_PLATE: Rgb = [0.62, 0.62, 0.61];

/** The cassette in the window: its label, and the red light beside it. */
const DRIVE_LABEL: Rgb = [0.85, 0.5, 0.12];
const DRIVE_LIGHT: Rgb = [0.6, 0.06, 0.04];

/** The piano keys: a dark brown, and the lighter ridge on each. */
export const DRIVE_KEY: Rgb = [0.2, 0.135, 0.1];
const DRIVE_RIDGE: Rgb = [0.36, 0.27, 0.21];

/** The cassette window and the counter: a dark smoky grey. */
export const DRIVE_WINDOW: Rgb = [0.15, 0.14, 0.13];

/** The badge's letters on the lid: a dark warm brown-grey. */
export const DRIVE_BADGE_INK: Rgb = [0.1, 0.09, 0.08];

/**
 * The drive's badge (2.6f C13): the box `[a0, a1, d0, d1]` its word is
 * fitted into, on the plate's strip between the window's front edge (0.029)
 * and the plate's own front, at the left, behind the first key. The strip's depth sets the pixel, 1.4 mm.
 */
const DRIVE_BADGE = [-0.088, -0.03, 0.0312, 0.0382] as const;

/** The reel hubs behind the window and the counter's strip: a pale grey. */
const DRIVE_HUB: Rgb = [0.8, 0.8, 0.78];

/** The cable: all but black. */
const DRIVE_CABLE: Rgb = [0.1, 0.1, 0.1];

/**
 * The tape drive's layout in metres:
 * - `cableRoom`: the strip behind the body the cable lies in, so the body
 *   is that much shallower than the curio's box (0.139 deep, not 0.15);
 * - `fall`: how much lower the body's top is at the front than at the
 *   back, the wedge;
 * - `rib`: the ribs' rise above the top, so the body's back top is
 *   `top - rib` and the rearmost rib reaches the curio's top;
 * - `lidFront`: where the slope ends and the key deck begins;
 * - `deck`: the key deck's height, a flat step from there to the body's
 *   front edge, so the front stands at 0.045 as the original's does;
 * - `corner`, `edge`: the round corners' radius and the top edge's bevel;
 * - `plate`: the silver plate's `[a0, a1, d0, d1]` and how far it stands
 *   up; `window`: the same of the cassette window on it;
 * - `cable`: the cable's radius.
 */
const DRIVE = {
  cableRoom: 0.011,
  fall: 0.01,
  rib: 0.001,
  lidFront: 0.04,
  deck: 0.045,
  corner: 0.016,
  edge: 0.003,
  plate: [-0.0945, 0.0435, -0.033, 0.0392],
  plateUp: 0.0008,
  window: [-0.071, 0.02, -0.0275, 0.029],
  cable: 0.0045,
} as const;

/** The piano keys' count. */
const DRIVE_KEYS = 6;

/**
 * The tape drive, lying flat with its keys along the front: a cream case
 * with round corners and a bevelled top edge, its back part sloping to a
 * flat key deck. The plate, the window and the ribs are thin slabs on the
 * slope, so each follows it.
 */
const tapeDrive: CurioRecipe = ({ k, kitAt, s, variant, kind }) => {
  const { hw, hd, top } = curioHalf(kind, variant);
  const D = DRIVE;
  const back = -hd + D.cableRoom;
  const backH = top - D.rib;
  const lidH = (d: number) => backH - ((d - back) / (hd - back)) * D.fall;
  const plateH = (d: number) => lidH(d) + D.plateUp;
  const body = s.tinted(DRIVE_BODY);
  const skin = facetTint(s, DRIVE_BODY);
  /** A slab on the slope from `d0` to `d1`, `lo` to `hi` above the line `at`. */
  const onSlope = (
    at: (d: number) => number,
    d0: number,
    d1: number,
    lo: number,
    hi: number,
    a0: number,
    a1: number,
    sf: Surface,
  ) =>
    profileAlong(
      kitAt,
      ORIGIN,
      [
        [d0, at(d0) + lo],
        [d1, at(d1) + lo],
        [d1, at(d1) + hi],
        [d0, at(d0) + hi],
      ],
      a0,
      a1,
      sf,
    );
  /**
   * A part of the case: a plan outline (`roundedBox`, its second axis `d`)
   * from the ground up to `at`, its top edge bevelled.
   */
  const moulded = (
    plan: readonly (readonly [number, number])[],
    at: (d: number) => number,
  ) => {
    const md = plan.reduce((sum, [, d]) => sum + d, 0) / plan.length;
    const heart: Point = [0, md, 0.02];
    const wide = Math.max(...plan.map(([a]) => a));
    const deep = Math.max(...plan.map(([, d]) => Math.abs(d - md)));
    const inner = plan.map(([a, d]): Point => {
      const y = md + (d - md) * (1 - D.edge / deep);
      return [a * (1 - D.edge / wide), y, at(y)];
    });
    plan.forEach(([a, d], i) => {
      const j = (i + 1) % plan.length;
      const [b, e] = plan[j] ?? [a, d];
      const low = at(d) - D.edge;
      const lowNext = at(e) - D.edge;
      flatFace(
        kitAt,
        [
          [a, d, 0],
          [b, e, 0],
          [b, e, lowNext],
          [a, d, low],
        ],
        heart,
        skin,
      );
      const [p, q] = [inner[i], inner[j]];
      if (p && q)
        flatFace(kitAt, [[a, d, low], [b, e, lowNext], q, p], heart, skin);
    });
    flatFace(kitAt, inner, heart, skin);
  };
  const c = D.corner;
  moulded(roundedBox(-hw, hw, back, D.lidFront, [0.001, 0.001, c, c]), lidH);
  moulded(
    roundedBox(-hw, hw, D.lidFront, hd, [c, c, 0.001, 0.001]),
    () => D.deck,
  );
  for (let i = 0; i < 4; i++) {
    const d0 = back + 0.0045 + i * 0.0065;
    onSlope(lidH, d0, d0 + 0.003, -0.0005, D.rib, -0.082, 0.082, body);
  }
  const [p0, p1, p2, p3] = D.plate;
  onSlope(lidH, p2, p3, -0.0005, D.plateUp, p0, p1, s.tinted(DRIVE_PLATE));
  // The window with the cassette in it: an orange label between two hubs.
  const [w0, w1, w2, w3] = D.window;
  onSlope(plateH, w2, w3, -0.0002, 0.0008, w0, w1, s.tinted(DRIVE_WINDOW));
  const wm = (w0 + w1) / 2;
  const label = s.tinted(DRIVE_LABEL);
  onSlope(plateH, -0.006, 0.01, 0.0008, 0.0016, wm - 0.012, wm + 0.012, label);
  const hub = s.tinted(DRIVE_HUB);
  const dark = s.tinted(DRIVE_WINDOW);
  for (const a of [wm - 0.025, wm + 0.025]) {
    const h = plateH(0.002);
    k.cylinder(a, 0.002, h, h + 0.0018, 0.0085, 10, hub);
    k.cylinder(a, 0.002, h + 0.0018, h + 0.0026, 0.0045, 6, dark);
  }

  // Six piano keys along the front edge, a ridge across each.
  for (let i = 0; i < DRIVE_KEYS; i++) {
    const a0 = -0.083 + i * 0.0206;
    const [d0, d1] = [0.0455, hd - 0.0005];
    const h = D.deck + 0.007;
    k.box(a0, a0 + 0.0188, d0, d1, D.deck - 0.004, h, s.tinted(DRIVE_KEY));
    k.box(
      a0 + 0.002,
      a0 + 0.0168,
      d1 - 0.009,
      d1 - 0.006,
      h,
      h + 0.0008,
      s.tinted(DRIVE_RIDGE),
    );
  }
  k.cylinder(
    0.07,
    0.026,
    lidH(0.03) - 0.001,
    lidH(0.022) + 0.0015,
    0.0035,
    8,
    s.tinted(DRIVE_LIGHT),
  );

  // The counter window with its pale strip, and its reset knob.
  k.box(0.054, 0.08, 0.049, 0.065, D.deck - 0.001, D.deck + 0.003, dark);
  k.box(0.058, 0.076, 0.053, 0.061, D.deck + 0.003, D.deck + 0.0038, hub);
  k.cylinder(0.088, 0.057, D.deck - 0.001, D.deck + 0.004, 0.0035, 8, dark);

  // The cable: a grommet on the back, a stub out of it and a run along it.
  const cable = s.tinted(DRIVE_CABLE);
  const r = D.cable;
  const exitA = 0.07;
  const runD = -hd + r + 0.0005;
  k.box(exitA - 0.008, exitA + 0.008, back - 0.003, back, 0, 0.012, cable);
  cylinderAlongD(kitAt, exitA, r, runD, back, r, 6, cable);
  k.cylinderAlong(-0.03, exitA + r, runD, r, r, 6, cable);

  // The badge on the plate's front strip: each piece a slab on the slope,
  // standing `MARK_PROUD` off the plate.
  const badge = s.tinted(DRIVE_BADGE_INK);
  flatText(MARKS.driveBadge, DRIVE_BADGE, (a0, a1, d0, d1) =>
    onSlope(plateH, d0, d1, 0, MARK_PROUD, a0, a1, badge),
  );
};

// --- Tape player -----------------------------------------------------------

/** The strip along the player's side and the wire band: a bright silver. */
const PLAYER_SILVER: Rgb = [0.86, 0.87, 0.9];

/** The player's body: a metallic blue. */
export const PLAYER_BLUE: Rgb = [0.13, 0.22, 0.56];

/** The one bright button: orange. */
export const PLAYER_ORANGE: Rgb = [0.9, 0.45, 0.08];

/** The other buttons, the jacks, the switch, the cassette hubs and the earcups: a dark grey. */
const PLAYER_DARK: Rgb = [0.15, 0.15, 0.15];

/** The headphones' foam pads: orange. */
export const PLAYER_FOAM: Rgb = [1.0, 0.42, 0.04];

/** The cassette's label strip seen through the lid: an off white. */
export const PLAYER_LABEL: Rgb = [0.85, 0.84, 0.8];

/** The lid's window: a smoky blue-grey, light enough for the dark hubs to show. */
export const PLAYER_SMOKE: Rgb = [0.24, 0.24, 0.27];

/** The badges' letters on the lid: a silver white on the blue. */
export const PLAYER_BADGE_INK: Rgb = [0.93, 0.94, 0.96];

/**
 * The player's two badges (2.6f C13), each the `d0..d1` strip of the blue
 * lid its word is fitted into, centred on it: the maker's word at the top
 * end, the model's at the far end, either side of the window. The strips'
 * width and depth set the pixels, 2.2 mm and 1.8 mm.
 */
const PLAYER_BADGE = {
  maker: [0.043, 0.054],
  model: [-0.061, -0.051],
} as const;

/**
 * The tape player's layout in metres:
 * - `width`, `depth`, `height`: the player's body (`a`, `d`, `h`), lying
 *   at the `-a` end of the curio's box;
 * - `strip`: how wide the silver strip along its side is;
 * - `window`: the lid window's half width and its `d0`, `d1`;
 * - `cups`: the headphones' centre `(a, d)`; the earcups lie `band` either
 *   side of it along `a`, joined by the wire band's half circle towards
 *   `+d`;
 * - `cup`, `pad`: the earcups' and the foam pads' radius.
 */
const PLAYER = {
  width: 0.088,
  depth: 0.134,
  height: 0.029,
  strip: 0.0215,
  window: { half: 0.0185, d: [-0.044, 0.035] },
  cups: [0.05, -0.03],
  band: 0.07,
  cup: 0.018,
  pad: 0.022,
} as const;

/** The keys on the silver strip, and which one is orange. */
const PLAYER_BUTTONS = 4;

/** The index of the orange key in the row, from the top end. */
const ORANGE_BUTTON = 0;

/** The wire band's segments round its half circle. */
const BAND_SEGMENTS = 10;

/** A foam pad's round, dished outline as `[radius, height]`. */
const PAD_PROFILE = [
  [0, 0.007],
  [0.018, 0.007],
  [PLAYER.pad, 0.0115],
  [PLAYER.pad, 0.0155],
  [0.0175, 0.0205],
  [0.0085, 0.0195],
  [0, 0.0175],
] as const;

/**
 * The portable tape player lying flat at the curio's `-a` end, blue with a
 * silver strip along the side that faces its headphones, which lie beside
 * it. Its keys stand on the strip and reach the curio's top; the jacks and
 * the slide switch sit on the strip's side.
 */
const tapePlayer: CurioRecipe = ({ k, kitAt, s, variant, kind }) => {
  const { hw, top } = curioHalf(kind, variant);
  const P = PLAYER;
  const a0 = -hw;
  const a1 = a0 + P.width;
  const seam = a1 - P.strip;
  const dh = P.depth / 2;
  const lidTop = P.height;
  const silver = s.tinted(PLAYER_SILVER);
  const dark = s.tinted(PLAYER_DARK);

  k.box(a0, seam - 0.0008, -dh, dh, 0, lidTop, s.tinted(PLAYER_BLUE));
  k.box(
    seam - 0.0008,
    seam,
    -dh + 0.001,
    dh - 0.001,
    0.001,
    lidTop - 0.001,
    dark,
  );
  k.box(seam, a1, -dh, dh, 0, lidTop, silver);

  // The lid window in its silver frame with the cassette behind it: two
  // hubs on a line along the player, and the pale label strip beside it.
  const mid = (a0 + seam) / 2;
  const [w0, w1] = P.window.d;
  const wh = P.window.half;
  k.box(mid - wh, mid + wh, w0, w1, lidTop, lidTop + 0.0008, silver);
  k.box(
    mid - wh + 0.0016,
    mid + wh - 0.0016,
    w0 + 0.0016,
    w1 - 0.0016,
    lidTop + 0.0008,
    lidTop + 0.0016,
    s.tinted(PLAYER_SMOKE),
  );
  k.box(
    mid + 0.006,
    mid + 0.0145,
    w0 + 0.012,
    w1 - 0.012,
    lidTop + 0.0016,
    lidTop + 0.0024,
    s.tinted(PLAYER_LABEL),
  );
  for (const d of [w0 + 0.019, w1 - 0.019]) {
    k.cylinder(
      mid - 0.003,
      d,
      lidTop + 0.0016,
      lidTop + 0.0024,
      0.0075,
      10,
      silver,
    );
    k.cylinder(
      mid - 0.003,
      d,
      lidTop + 0.0024,
      lidTop + 0.0032,
      0.0045,
      6,
      dark,
    );
  }

  // The badges on the lid, flat boxes `MARK_PROUD` thick.
  const badge = s.tinted(PLAYER_BADGE_INK);
  const [makerWord, modelWord] = MARKS.playerBadge;
  for (const [word, [d0, d1]] of [
    [makerWord, PLAYER_BADGE.maker],
    [modelWord, PLAYER_BADGE.model],
  ] as const)
    flatText(word, [a0 + 0.004, seam - 0.004, d0, d1], (x0, x1, y0, y1) =>
      k.box(x0, x1, y0, y1, lidTop, lidTop + MARK_PROUD, badge),
    );

  // The row of keys on the silver strip, the one at the top end orange.
  for (let i = 0; i < PLAYER_BUTTONS; i++) {
    const d1 = dh - 0.006 - i * 0.0185;
    const face = i === ORANGE_BUTTON ? s.tinted(PLAYER_ORANGE) : dark;
    k.box(seam + 0.0055, a1 - 0.0045, d1 - 0.015, d1, lidTop, top, face);
  }

  // Two jacks and the slide switch on the side facing the headphones.
  const jackH = P.height / 2;
  for (const d of [0.048, 0.058])
    k.cylinderAlong(a1, a1 + 0.0035, d, jackH, 0.0028, 6, dark);
  k.box(a1, a1 + 0.0025, -0.035, -0.018, jackH - 0.0035, jackH + 0.0035, dark);

  // The headphones: earcups with foam pads, the wire band and the cable.
  const [ca, cd] = P.cups;
  const foam = facetTint(s, PLAYER_FOAM);
  for (const a of [ca - P.band, ca + P.band]) {
    k.cylinder(a, cd, 0, 0.007, P.cup, 10, dark);
    smoothLathe(kitAt, a, cd, PAD_PROFILE, 14, foam);
  }
  const wire = s.tinted(PLAYER_SILVER);
  for (let i = 0; i < BAND_SEGMENTS; i++) {
    const t0 = (Math.PI * i) / BAND_SEGMENTS;
    const t1 = (Math.PI * (i + 1)) / BAND_SEGMENTS;
    // The band's ends are the cups' dark arms.
    const arm = i < 2 || i >= BAND_SEGMENTS - 2;
    planBar(
      kitAt,
      ca + P.band * Math.cos(t0),
      cd + P.band * Math.sin(t0),
      ca + P.band * Math.cos(t1),
      cd + P.band * Math.sin(t1),
      arm ? 0.007 : 0.0025,
      0,
      arm ? 0.005 : 0.003,
      arm ? dark : wire,
    );
  }
  const plugD = 0.048;
  const cableW = 0.0022;
  const foot = [a1 + 0.014, cableW / 2] as const;
  planBar(kitAt, ca - P.band, cd, foot[0], plugD, cableW, 0, cableW, dark);
  k.extrude(
    tiltedBar(
      (foot[0] + a1 + 0.008) / 2,
      (foot[1] + jackH) / 2,
      Math.atan2(jackH - foot[1], a1 + 0.008 - foot[0]),
      Math.hypot(jackH - foot[1], a1 + 0.008 - foot[0]),
      cableW,
    ),
    plugD - cableW / 2,
    plugD + cableW / 2,
    dark,
  );
  k.cylinderAlong(a1 + 0.002, a1 + 0.01, plugD, jackH, 0.0022, 6, dark);
};

// --- Video tape ------------------------------------------------------------

/** The sleeve: white card. */
const TAPE_SLEEVE: Rgb = [0.94, 0.93, 0.9];

/** The sleeve's printed end: a strong blue. */
export const TAPE_BLUE: Rgb = [0.05, 0.22, 0.6];

/** The coloured bars beside the blue, from it outwards. */
export const TAPE_BARS: readonly Rgb[] = [
  [0.9, 0.08, 0.06],
  [1.0, 0.42, 0.04],
  [1.0, 0.8, 0.08],
  [0.1, 0.6, 0.35],
];

/** The tape's shell: black plastic. */
const TAPE_BLACK: Rgb = [0.05, 0.05, 0.055];

/** The labels: white paper. */
export const TAPE_LABEL: Rgb = [0.95, 0.95, 0.92];

/** The lines to write on: a pale grey. */
export const TAPE_LINE: Rgb = [0.5, 0.52, 0.56];

/** The tape wound on the reels: a dark brown. */
export const TAPE_REEL: Rgb = [0.16, 0.1, 0.08];

/** The flap over the tape along the back: a black a shade lighter than the shell. */
const TAPE_FLAP: Rgb = [0.13, 0.13, 0.14];

/** The clear windows over the reels: a smoky grey. */
const TAPE_WINDOW: Rgb = [0.42, 0.43, 0.47];

/** The reels' hubs: white. */
const TAPE_HUB: Rgb = [0.95, 0.95, 0.93];

/**
 * The video tape's sizes in metres: the tape (`length` along `a`, `depth`
 * along `d`, `height`), the sleeve round it (`sleeveLength`, `sleeveDepth`;
 * its height is the curio's top), the cardboard's thickness (`wall`), how
 * far a print stands out (`print`), and the print on the sleeve: the blue's
 * reach along the back and the front edge and a bar's width and step.
 */
const VIDEO = {
  length: 0.187,
  depth: 0.103,
  height: 0.025,
  sleeveLength: 0.184,
  sleeveDepth: 0.108,
  wall: 0.0015,
  print: 0.0006,
  blue: [0.03, 0.062],
  bar: 0.006,
  step: 0.0085,
} as const;

/**
 * An empty sleeve from `a0` to `a0 + sleeveLength`, lying flat, `top`
 * tall, open at its `open` end (`1` the `+a` end, `-1` the `-a` end): a
 * bottom, a top, two long sides and the closed end. Its print runs over the
 * top and down both long sides: blue at the `-a` end, cut off on a slant,
 * four coloured bars along the slant, and on the white a blue bar over two
 * grey lines in place of the writing.
 */
function sleeve(
  k: Kit,
  kitAt: KitAt,
  s: Surfaces,
  a0: number,
  top: number,
  open: 1 | -1,
): void {
  const V = VIDEO;
  const a1 = a0 + V.sleeveLength;
  const dh = V.sleeveDepth / 2;
  const w = V.wall;
  const card = s.tinted(TAPE_SLEEVE);
  const h1 = top - V.print;
  k.box(a0, a1, -dh, dh, 0, w, card);
  k.box(a0, a1, -dh, dh, h1 - w, h1, card);
  k.box(a0, a1, -dh, -dh + w, w, h1 - w, card);
  k.box(a0, a1, dh - w, dh, w, h1 - w, card);
  const shut = open === 1 ? a0 : a1 - w;
  k.box(shut, shut + w, -dh + w, dh - w, w, h1 - w, card);
  // One printed strip: from `x0` to `x1` along the back edge and as far
  // apart along the front edge, over the top and down both sides.
  const [back, front] = V.blue;
  const strip = (x0: number, x1: number, tint: Rgb, slant0 = true) => {
    const near = front - back;
    const ink = s.tinted(tint);
    const f0 = slant0 ? x0 + near : x0;
    flatFace(
      kitAt,
      [
        [a0 + x0, -dh, top],
        [a0 + x1, -dh, top],
        [a0 + x1 + near, dh, top],
        [a0 + f0, dh, top],
      ],
      [a0, 0, 0],
      facetTint(s, tint),
    );
    k.box(a0 + x0, a0 + x1, -dh - V.print, -dh, 0, top, ink);
    k.box(a0 + f0, a0 + x1 + near, dh, dh + V.print, 0, top, ink);
  };
  strip(0, back, TAPE_BLUE, false);
  // The blue end: all of the closed end, or just the open end's edge between
  // the cardboard and the print on it.
  const blue = s.tinted(TAPE_BLUE);
  if (open === 1) k.box(a0 - V.print, a0, -dh, dh, 0, top, blue);
  else k.box(a0, a0 + 0.001, -dh, dh, h1, top - 0.0001, blue);
  TAPE_BARS.forEach((tint, i) => {
    const x = back + V.step - V.bar + i * V.step;
    strip(x, x + V.bar, tint);
  });
  // The writing's place, on the top and on the front's long side.
  const line = (
    x0: number,
    x1: number,
    d: number,
    width: number,
    tint: Rgb,
  ) => {
    k.box(a1 - x0, a1 - x1, d, d + width, h1, top, s.tinted(tint));
  };
  line(0.062, 0.012, -0.036, 0.013, TAPE_BLUE);
  line(0.062, 0.012, -0.016, 0.003, TAPE_LINE);
  line(0.062, 0.026, -0.009, 0.003, TAPE_LINE);
  k.box(
    a1 - 0.062,
    a1 - 0.012,
    dh,
    dh + V.print,
    0.01,
    0.019,
    s.tinted(TAPE_BLUE),
  );
}

/**
 * The bare cassette from `t0` on at height `h0`: a black brick with the flap
 * along its back, a white label with lines between two clear windows, in
 * each a reel of brown tape on a white hub, the left one full and the right
 * one nearly empty, and on its long front side a white label with the
 * sleeve's coloured bars.
 */
function cassette(
  k: Kit,
  kitAt: KitAt,
  s: Surfaces,
  t0: number,
  h0: number,
): void {
  const V = VIDEO;
  const dh = V.depth / 2;
  const h = h0 + V.height;
  const t1 = t0 + V.length;
  const mid = (t0 + t1) / 2;
  k.box(t0, t1, -dh, dh, h0, h, s.tinted(TAPE_BLACK));
  k.box(
    t0 + 0.002,
    t1 - 0.002,
    -dh,
    -dh + 0.017,
    h,
    h + 0.0008,
    s.tinted(TAPE_FLAP),
  );
  for (const [side, wound] of [
    [-1, 0.0225],
    [1, 0.0135],
  ] as const) {
    const a = mid + side * 0.054;
    k.box(
      a - 0.0255,
      a + 0.0255,
      -0.024,
      0.03,
      h,
      h + 0.0005,
      s.tinted(TAPE_WINDOW),
    );
    const disc = (r: number, d0: number, d1: number, tint: Rgb, n: number) => {
      smoothLathe(
        kitAt,
        a,
        0.003,
        [
          [r, h + d0],
          [r, h + d1],
          [0, h + d1],
        ],
        n,
        facetTint(s, tint),
      );
    };
    disc(wound, 0.0005, 0.001, TAPE_REEL, 18);
    disc(0.0095, 0.001, 0.0015, TAPE_HUB, 12);
    disc(0.005, 0.0015, 0.002, TAPE_BLACK, 6);
  }
  // The label between the windows: a blue head and lines to write on.
  const label = (d0: number, d1: number, lift: number, tint: Rgb, in_ = 0) => {
    k.box(
      mid - 0.026 + in_,
      mid + 0.026 - in_,
      d0,
      d1,
      h,
      h + lift,
      s.tinted(tint),
    );
  };
  label(-0.024, 0.03, 0.0008, TAPE_LABEL);
  label(-0.0235, -0.013, 0.0013, TAPE_BLUE, 0.0005);
  for (const d of [-0.002, 0.008, 0.018])
    label(d, d + 0.0012, 0.0013, TAPE_LINE, 0.004);
  // The label on the long side.
  const side = (a0: number, a1: number, z: number, c: Rgb, in_ = 0) => {
    const [y0, y1] = [h0 + 0.004 + in_, h0 + 0.021 - in_];
    k.box(a0, a1, dh, dh + z, y0, y1, s.tinted(c));
  };
  side(t0 + 0.02, t1 - 0.02, 0.0008, TAPE_LABEL);
  TAPE_BARS.forEach((tint, i) => {
    const x = t0 + 0.024 + i * 0.0085;
    side(x, x + 0.006, 0.0014, tint, 0.0005);
  });
}

/**
 * The video tape: a little way out of its printed sleeve (v0), or lying bare
 * at the `-a` end beside its empty sleeve, whose open end faces it (v1).
 */
const videoTape: CurioRecipe = ({ k, kitAt, s, variant, kind }) => {
  const { hw, top } = curioHalf(kind, variant);
  const V = VIDEO;
  if (variant === 0) {
    sleeve(k, kitAt, s, -hw + V.print, top, 1);
    const dh = V.depth / 2;
    const spine = hw - 0.0008;
    const black = s.tinted(TAPE_BLACK);
    k.box(spine - V.length, spine, -dh, dh, V.wall, V.wall + V.height, black);
    // A label on the short end.
    k.box(
      spine,
      hw,
      -0.03,
      0.04,
      V.wall + 0.005,
      V.wall + 0.02,
      s.tinted(TAPE_LABEL),
    );
    return;
  }
  cassette(k, kitAt, s, -hw + 0.002, 0);
  sleeve(k, kitAt, s, hw - 0.002 - V.sleeveLength, top, -1);
};

// --- Beige laptop ----------------------------------------------------------

/** The laptop's case: beige. */
const LAPTOP_BEIGE: Rgb = [0.8, 0.75, 0.63];

/** The keys: a light cream. */
export const LAPTOP_KEY: Rgb = [0.88, 0.86, 0.8];

/** The keys at both ends of a row: a brown grey a step darker. */
export const LAPTOP_SIDE_KEY: Rgb = [0.6, 0.56, 0.48];

/** The bezel round the screen, the vents and the hinge: the case in shade. */
const LAPTOP_SHADE: Rgb = [0.56, 0.52, 0.43];

/** The two small lights on the band: green and amber. */
const LAPTOP_LIGHTS = [
  [0.08, 0.6, 0.14],
  [0.75, 0.4, 0.04],
] as const satisfies readonly Rgb[];

/** The key well round the keys: a dark warm grey. */
const LAPTOP_WELL: Rgb = [0.3, 0.29, 0.27];

/** The drive slots: all but black. */
export const LAPTOP_SLOT: Rgb = [0.1, 0.1, 0.1];

/** The latch between the slots: a beige a shade darker than the case. */
export const LAPTOP_LATCH: Rgb = [0.68, 0.63, 0.52];

/** The monochrome screen: a grey-green, glowing faintly. */
const LAPTOP_LCD: Rgb = [0.6, 0.63, 0.55];

/** The "<=>" mark on the screen's face: a dark green-grey, tinted, not glowing. */
export const LAPTOP_INK: Rgb = [0.16, 0.2, 0.14];

/**
 * The laptop's base in metres: `width` along `a`, `depth` along `d` (its
 * front at the curio's `+d` edge), `height`, the `bevel` of its edges, the
 * raised band's `band` depth and `bandH` top, and the key well's
 * `wellMargin` from the case's sides and its `rowPitch`, from one row of
 * keys to the next; the keys stop after five rows and the plain beige
 * palm rest runs from there to the front edge.
 */
const LAPTOP = {
  width: 0.405,
  depth: 0.305,
  height: 0.035,
  bevel: 0.003,
  band: 0.05,
  bandH: 0.045,
  wellMargin: 0.0125,
  rowPitch: 0.031,
} as const;

/**
 * The laptop's lid, in the side view's `(d, h)`: it is hinged along the
 * back top edge of the raised band, its back face's lower edge at
 * `(hingeD, hingeH)`, and tilted back `tilt` radians from vertical. `up`
 * is the unit vector up the lid and `out` the unit normal out of its front
 * face, so a point `s` up the lid and `o` through it from the back face is
 * `hinge + s * up + o * out`. `length` is chosen so the lid's front top
 * corner lands exactly on the curio's top (about 0.2897 m, for the 0.29
 * of the original); `width` is along `a`. Exported so the laptop's test
 * can put the mark back into the lid's terms.
 */
export const LAPTOP_LID = (() => {
  const tilt = (15 * Math.PI) / 180;
  const { hd, top } = curioHalf("beige-laptop", 0);
  const hingeD = hd - LAPTOP.depth + LAPTOP.bevel;
  const hingeH = LAPTOP.bandH;
  const thickness = 0.02;
  const length = (top - hingeH - thickness * Math.sin(tilt)) / Math.cos(tilt);
  return {
    tilt,
    hingeD,
    hingeH,
    thickness,
    length,
    width: 0.4,
    up: [-Math.sin(tilt), Math.cos(tilt)] as const,
    out: [Math.cos(tilt), Math.sin(tilt)] as const,
  };
})();

/**
 * The screen's extent in lid terms: `s0..s1` up the lid, `a` half-width
 * along it, and `o` the height of its face through the lid from the back.
 */
export const LAPTOP_SCREEN = {
  s0: 0.05,
  s1: LAPTOP_LID.length - 0.04,
  a: 0.155,
  o: LAPTOP_LID.thickness + 0.001,
} as const;

/** The mark's pixel size on the screen, in metres. */
export const MARK_PX = 0.012;

/** The keyboard's rows from the back: how many keys each holds; the front row holds the bar. */
const KEY_ROWS = [12, 12, 11, 10] as const;

/** The front row: small keys either side of the bar, and the bar's width in key pitches. */
const BAR_ROW = { side: 3, bar: 6 } as const;

/** A point `s` up the laptop's lid and `o` through it from its back face, in `(d, h)`. */
function lidPoint(s: number, o: number): DH {
  const L = LAPTOP_LID;
  return [
    L.hingeD + s * L.up[0] + o * L.out[0],
    L.hingeH + s * L.up[1] + o * L.out[1],
  ];
}

/** A slab of the lid's tilted outline: `s0..s1` up the lid, `o0..o1` through it, `a0..a1` along. */
function lidSlab(
  kitAt: KitAt,
  s0: number,
  s1: number,
  o0: number,
  o1: number,
  a0: number,
  a1: number,
  sf: Surface,
): void {
  profileAlong(
    kitAt,
    ORIGIN,
    [lidPoint(s0, o0), lidPoint(s1, o0), lidPoint(s1, o1), lidPoint(s0, o1)],
    a0,
    a1,
    sf,
  );
}

/**
 * The beige laptop, keyboard to the front, lid tilted up at the back (it
 * stands only where its front is free, `fixed` in the catalogue).
 *
 * The mark is read from the front, where `-a` is on the viewer's left, so
 * column 0 starts at `-MARK_PX * cols / 2` and each run takes `a` from
 * `start + col * MARK_PX` to `start + (col + len) * MARK_PX`. Row 0 is the
 * highest up the lid. Each run is its own slab standing `DECAL_LIFT` proud
 * of the screen's face (`LAPTOP_SCREEN.o`), centred on the screen.
 */
const beigeLaptop: CurioRecipe = ({ k, kitAt, s, variant, kind }) => {
  const { hd } = curioHalf(kind, variant);
  const B = LAPTOP;
  const L = LAPTOP_LID;
  const beige = s.tinted(LAPTOP_BEIGE);
  const back = hd - B.depth;
  const half = B.width / 2;
  const inner = half - B.bevel;

  // The base, its raised band, the drive slots and the latch.
  k.bevelBox(-half, half, back, hd, 0, B.height, B.bevel, beige);
  const bandFront = back + B.band;
  k.box(-inner, inner, back + B.bevel, bandFront, B.height, B.bandH, beige);
  const slot = s.tinted(LAPTOP_SLOT);
  const slotGrey = s.tinted(LAPTOP_WELL);
  const slotH = (B.height + B.bandH) / 2;
  for (const side of [-1, 1] as const) {
    const [x0, x1] = [side * 0.0225, side * 0.1175];
    k.box(
      x0,
      x1,
      bandFront,
      bandFront + 0.0012,
      slotH - 0.002,
      slotH + 0.002,
      slot,
    );
  }
  k.box(
    -0.012,
    0.012,
    bandFront,
    bandFront + 0.003,
    slotH - 0.003,
    slotH + 0.003,
    s.tinted(LAPTOP_LATCH),
  );

  // On the band: two small lights at the left, vents in its top at both
  // sides. On the base's back: the ports under a lip.
  LAPTOP_LIGHTS.forEach((c, i) => {
    const a = -0.178 + i * 0.016;
    k.box(
      a,
      a + 0.008,
      bandFront,
      bandFront + 0.0012,
      slotH - 0.0015,
      slotH + 0.0015,
      s.signal(c),
    );
  });
  const shade = s.tinted(LAPTOP_SHADE);
  const vent = leaf(kitAt, B.bandH + 0.0006, facetTint(s, LAPTOP_SHADE));
  for (const side of [-1, 1])
    for (let i = 0; i < 6; i++) {
      const a = side * (0.105 + i * 0.013);
      vent(a - 0.0025, a + 0.0025, bandFront - 0.02, bandFront - 0.005);
    }
  const rear = kitAt(yawed(ORIGIN, 0, 0, Math.PI));
  for (const [a0, a1] of [
    [-0.15, -0.09],
    [-0.07, -0.03],
    [0.06, 0.15],
  ] as const)
    rear.box(a0, a1, -back - 0.001, -back + 0.0015, 0.009, 0.024, slotGrey);

  // The key well and the keys: four rows and the front row with the bar,
  // then the plain beige palm rest to the front edge.
  const keyRows = KEY_ROWS.length + 1;
  const wellA = half - B.wellMargin;
  const well0 = bandFront + 0.008;
  const well1 = well0 + 0.008 + keyRows * B.rowPitch;
  const keyH = B.height + 0.001;
  k.box(-wellA, wellA, well0, well1, B.height, keyH, s.tinted(LAPTOP_WELL));
  const pitch = (2 * wellA - 0.004) / 12;
  const keyW = pitch - 0.004;
  const rowPitch = B.rowPitch;
  const keyD = rowPitch - 0.006;
  const key = s.tinted(LAPTOP_KEY);
  const sideKey = s.tinted(LAPTOP_SIDE_KEY);
  const rowD = (r: number) => well0 + 0.004 + r * rowPitch;
  KEY_ROWS.forEach((n, r) => {
    const start = -(n * pitch) / 2;
    for (let i = 0; i < n; i++) {
      const a0 = start + i * pitch + 0.002;
      const c = i === 0 || i === n - 1 ? sideKey : key;
      k.box(a0, a0 + keyW, rowD(r), rowD(r) + keyD, keyH, keyH + 0.005, c);
    }
  });
  const barRow = rowD(KEY_ROWS.length);
  const rowStart = -6 * pitch;
  const cells = [
    ...Array.from({ length: BAR_ROW.side }, (_, i) => [i, 1] as const),
    [BAR_ROW.side, BAR_ROW.bar] as const,
    ...Array.from(
      { length: BAR_ROW.side },
      (_, i) => [BAR_ROW.side + BAR_ROW.bar + i, 1] as const,
    ),
  ];
  for (const [at, span] of cells) {
    const a0 = rowStart + at * pitch + 0.002;
    k.box(
      a0,
      a0 + span * pitch - 0.004,
      barRow,
      barRow + keyD,
      keyH,
      keyH + 0.005,
      span > 1 ? key : sideKey,
    );
  }

  // The lid, the screen in its wide bezel, and the mark on the screen's face.
  lidSlab(kitAt, 0, L.length, 0, L.thickness, -L.width / 2, L.width / 2, beige);
  const S = LAPTOP_SCREEN;
  const lip = [L.thickness - 0.001, L.thickness + 0.003] as const;
  const rail = 0.004;
  lidSlab(kitAt, S.s1, S.s1 + rail, ...lip, -S.a - rail, S.a + rail, shade);
  lidSlab(kitAt, S.s0 - rail, S.s0, ...lip, -S.a - rail, S.a + rail, shade);
  for (const a of [-S.a - rail, S.a])
    lidSlab(kitAt, S.s0, S.s1, ...lip, a, a + rail, shade);
  // The lid's back: a raised panel, grip ribs above it, the hinge below.
  lidSlab(kitAt, 0.03, 0.2, -0.0018, 0.0005, -0.18, 0.18, beige);
  for (let i = 0; i < 4; i++) {
    const s0 = 0.212 + i * 0.008;
    lidSlab(kitAt, s0, s0 + 0.004, -0.0015, 0.0005, -0.06, 0.06, shade);
  }
  for (const a of [-0.15, 0.1])
    k.cylinderAlong(a, a + 0.05, L.hingeD + 0.003, L.hingeH, 0.006, 8, shade);
  lidSlab(
    kitAt,
    LAPTOP_SCREEN.s0,
    LAPTOP_SCREEN.s1,
    L.thickness - 0.0005,
    LAPTOP_SCREEN.o,
    -LAPTOP_SCREEN.a,
    LAPTOP_SCREEN.a,
    s.glow(LAPTOP_LCD),
  );
  const rows = textRows(MARKS.laptopMark);
  const cols = rows[0]?.length ?? 0;
  const start = -(cols * MARK_PX) / 2;
  const sMid = (LAPTOP_SCREEN.s0 + LAPTOP_SCREEN.s1) / 2;
  const sTop = sMid + (rows.length * MARK_PX) / 2;
  const ink = s.tinted(LAPTOP_INK);
  for (const run of pixelRuns(rows))
    lidSlab(
      kitAt,
      sTop - (run.row + 1) * MARK_PX,
      sTop - run.row * MARK_PX,
      LAPTOP_SCREEN.o,
      LAPTOP_SCREEN.o + DECAL_LIFT,
      start + run.col * MARK_PX,
      start + (run.col + run.len) * MARK_PX,
      ink,
    );
};

/**
 * The retro kinds' recipes, one per kind: the pocket console, the tape
 * drive, the tape player, the video tape (two variants) and the beige
 * laptop, each described in this module's doc.
 */
export const RETRO_RECIPES = {
  "pocket-console": pocketConsole,
  "tape-drive": tapeDrive,
  "tape-player": tapePlayer,
  "video-tape": videoTape,
  "beige-laptop": beigeLaptop,
} satisfies Record<
  Extract<
    CurioKind,
    | "pocket-console"
    | "tape-drive"
    | "tape-player"
    | "video-tape"
    | "beige-laptop"
  >,
  CurioRecipe
>;
