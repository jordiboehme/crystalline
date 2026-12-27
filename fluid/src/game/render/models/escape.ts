/**
 * The escape hatch's model (`world/escape.ts` places it): a thick round
 * collar on the wall, a lid that swings into the room, a warning light
 * over it, and what is behind.
 *
 * In the wall's own frame (`frameForSlot`: `a` to the viewer's right, `d`
 * out into the room, `h` up), all round `CENTRE` metres up:
 *
 * - **Collar.** A ring of `SEGMENTS` straight pieces from the bore
 *   (`BORE`) out to `COLLAR`, `PROUD` metres proud, with a clamp on each
 *   diagonal and the hinge's post on the left.
 * - **Pane.** The view outside (`render/outside/`) at the back of the bore,
 *   in front of the wall and its accent stripe. It is a screen: it shines by
 *   itself, the same in a dark room as in a lit one. Its square is as wide
 *   as the bore, cut back at the corners so that the collar hides them.
 * - **Lid** (a `wing` mover). A disc over the collar's front, cut in three
 *   so that a yellow band runs across its middle in the same face, with
 *   `MARKS.escapeWord` on it in red (in a dark room both shine a little by
 *   themselves, `NIGHT`, or nobody could read them); and a plug behind it
 *   that fills the mouth of the bore, so the open lid is seen to be thick.
 *   Variant 1 has `MARKS.quarantineWord` over the six numbers on the
 *   plug's inner face, in black. The hinge is on the left, so the lid opens to the left and
 *   its inner face then looks to the right, at a player in front.
 * - **Light** (a `beacon` mover). An amber lens on a small box over the
 *   collar. The lens at rest is part of the room, dark; the mover is a
 *   slightly larger one that shines, drawn only while the hatch is open
 *   (`moverDraw` in `render/parts.ts`).
 *
 * Shut, nothing is more than `FLUSH_DEPTH` from the wall, so the player's
 * circle never reaches it. Open, the lid stands `LID_SWING` into the room,
 * between knee and head height (0.93 to 1.77 m). It blocks nobody, as a
 * police box's leaves do not, and it stays under the eye of a player on
 * the hoverboard. The eye of a player on foot (1.6 m) is inside the open
 * lid's height, so the view can pass through it.
 */

import { ESCAPE_KEY } from "../../world/escape";
import type { EscapeHatch } from "../../world/types";
import { FLAG, createBuilder } from "../geometry";
import { DECAL_LIFT, createKit, frameForSlot, type Frame } from "../kit";
import type { Look, Rgb } from "../looks";
import {
  LAMP_TINT,
  discOutline,
  offset,
  shade,
  surfaces,
  yawed,
  type KitAt,
  type Mover,
  type Surfaces,
} from "./common";
import { platePicture } from "./decals";
import { fit, markLines, pixelPanel } from "./heroes/pixels";
import { MARKS } from "./marks";

/** How far the lid opens, in radians: 100 degrees, a little past square. */
export const LID_SWING = (100 * Math.PI) / 180;

/** How high the middle of the hatch is, in metres. */
const CENTRE = 1.35;
/** The collar's outer radius, its bore's, and how far it stands out. */
const COLLAR = 0.45;
const BORE = 0.35;
const PROUD = 0.28;
/** How many straight pieces the collar is made of. */
const SEGMENTS = 16;
/** The lid's radius, and how thick its disc is on the collar's front. */
const LID = 0.41;
const LID_THICK = 0.01;
/** The radius of the lid's plug, and how deep it goes into the bore. */
const PLUG = 0.33;
const PLUG_DEEP = 0.07;
/** Half the height of the yellow band across the lid. */
const BAND = 0.09;

const YELLOW: Rgb = [0.92, 0.72, 0.08];
const RED: Rgb = [0.72, 0.04, 0.03];
const BLACK: Rgb = [0.01, 0.01, 0.012];
/**
 * How much of its colour the band and the word keep where they shine by
 * themselves: enough to read from where the hatch is used, far under the
 * bloom.
 */
const NIGHT = 0.2;
/**
 * The pane's tint, a plain grey. A screen shines 1.4 times as bright as its
 * picture, and in white a sunny view lost its colours in the glow: with
 * this, white glows a little and every other colour keeps its own.
 */
export const PANE_TINT: Rgb = [0.77, 0.77, 0.77];
/** How far the pane is in front of the wall. */
const PANE = 0.02;
/** Where the pane is cut narrower, above and below its middle. */
const PANE_CUT = 0.24;

/** The point at `turn` (0 to 1, from the right, upwards first) on radius `r`. */
function rim(r: number, turn: number): [number, number] {
  const t = 2 * Math.PI * turn;
  return [r * Math.cos(t), CENTRE + r * Math.sin(t)];
}

/**
 * The fixed parts: collar, clamps, hinge post, the pane with texture layer
 * `pane` on it, and the light's box.
 */
function buildBody(kitAt: KitAt, f: Frame, s: Surfaces, pane: number): void {
  const k = kitAt(f);
  for (let i = 0; i < SEGMENTS; i++) {
    const [t0, t1] = [i / SEGMENTS, (i + 1) / SEGMENTS];
    const piece = [rim(COLLAR, t0), rim(COLLAR, t1), rim(BORE, t1)];
    k.extrude([...piece, rim(BORE, t0)], 0, PROUD, s.metal);
  }
  // The pane in three strips, the outer two as wide as the bore is there.
  const view = { layer: pane, tint: PANE_TINT, flag: FLAG.emissive };
  const narrow = Math.sqrt(BORE ** 2 - PANE_CUT ** 2);
  const at = (x: number) => 0.5 + x / (2 * BORE);
  for (const [w, h0, h1] of [
    [narrow, -BORE, -PANE_CUT],
    [BORE, -PANE_CUT, PANE_CUT],
    [narrow, PANE_CUT, BORE],
  ] as const)
    k.panel(
      -w,
      w,
      PANE,
      CENTRE + h0,
      CENTRE + h1,
      view,
      w / BORE,
      at(h1) - at(h0),
      at(-w),
      at(h0),
    );
  // A clamp on each diagonal, gripping the collar from outside the lid.
  for (const turn of [1, 3, 5, 7]) {
    const [a, h] = rim(COLLAR + 0.01, turn / 8);
    k.box(
      a - 0.035,
      a + 0.035,
      0.16,
      PROUD + 0.01,
      h - 0.035,
      h + 0.035,
      s.dark,
    );
  }
  // The hinge's post, on the collar's left.
  k.box(
    -COLLAR - 0.03,
    -COLLAR + 0.03,
    0.18,
    0.27,
    CENTRE - 0.13,
    CENTRE + 0.13,
    s.dark,
  );
  // The light's box on the wall over the collar, and its lens, unlit.
  k.box(-0.08, 0.08, 0, 0.14, 1.84, 1.9, s.dark);
  k.cylinder(0, 0.07, 1.9, 1.97, 0.036, 8, s.tinted(shade(LAMP_TINT, 0.25)));
}

/**
 * The lid, shut, built into the kits `kitAt` makes; in a `dark` room its
 * band and its word glow.
 */
export function escapeLid(
  kitAt: KitAt,
  e: EscapeHatch,
  look: Look,
  dark = false,
): void {
  const f = frameForSlot(e.slot);
  const s = surfaces(look);
  const sign = (tint: Rgb) =>
    dark ? s.glow(shade(tint, NIGHT)) : s.tinted(tint);
  const k = kitAt(f);
  const front = PROUD + LID_THICK;
  // The disc's rim, cut where the band's edges cross it.
  const cut = Math.asin(BAND / LID);
  const arc = (from: number, to: number) =>
    Array.from({ length: 9 }, (_, i) =>
      rim(LID, (from + ((to - from) * i) / 8) / (2 * Math.PI)),
    );
  k.extrude(arc(cut, Math.PI - cut), PROUD, front, s.metal);
  k.extrude(arc(Math.PI + cut, 2 * Math.PI - cut), PROUD, front, s.metal);
  const band = [
    rim(LID, cut / (2 * Math.PI)),
    rim(LID, 0.5 - cut / (2 * Math.PI)),
  ];
  const under = [rim(LID, 0.5), rim(LID, 0.5 + cut / (2 * Math.PI))];
  k.extrude(
    [...band, ...under, rim(LID, 1 - cut / (2 * Math.PI)), rim(LID, 0)],
    PROUD,
    front,
    sign(YELLOW),
  );
  markLines(
    k,
    MARKS.escapeWord,
    [-0.35, 0.35, CENTRE - 0.06, CENTRE + 0.06],
    front + DECAL_LIFT,
    sign(RED),
  );
  k.extrude(
    discOutline(0, CENTRE, PLUG, SEGMENTS),
    PROUD - PLUG_DEEP,
    PROUD,
    s.panel,
  );
  // The arm from the lid to the hinge, let into the lid and proud of its
  // front, so no face of it shares a plane with one of the lid's.
  k.box(
    -COLLAR,
    -LID + 0.04,
    PROUD + LID_THICK / 2,
    front + DECAL_LIFT,
    CENTRE - 0.05,
    CENTRE + 0.05,
    s.dark,
  );
  if (e.variant === 0) return;
  // Seen from inside: a frame turned to look back at the wall.
  const back = kitAt(yawed(f, 0, PROUD - PLUG_DEEP, Math.PI));
  const ink = s.tinted(BLACK);
  markLines(
    back,
    MARKS.quarantineWord,
    [-0.27, 0.27, CENTRE + 0.02, CENTRE + 0.1],
    DECAL_LIFT,
    ink,
  );
  const rows = platePicture();
  const at = fit(rows, -0.27, 0.27, CENTRE - 0.1, CENTRE - 0.02);
  pixelPanel(back, rows, at.left, at.top, at.px, DECAL_LIFT, (ch) =>
    ch === "#" ? ink : null,
  );
}

/** The lit lens of the light, built into the kits `kitAt` makes. */
export function escapeLight(kitAt: KitAt, e: EscapeHatch, look: Look): void {
  kitAt(frameForSlot(e.slot)).cylinder(
    0,
    0.07,
    1.9,
    1.975,
    0.042,
    8,
    surfaces(look).signal(LAMP_TINT),
  );
}

/**
 * Builds the hatch into the room's own mesh and returns what moves: the
 * lid and the light, both under `ESCAPE_KEY`, so one fraction drives both.
 * `pane` is the texture layer of the view outside (`layerPlan`), and `dark`
 * whether the room is a dark one (derelict; one gone dark has no hatch).
 */
export function buildEscape(
  kitAt: KitAt,
  e: EscapeHatch,
  look: Look,
  pane: number,
  dark = false,
): Mover[] {
  const f = frameForSlot(e.slot);
  buildBody(kitAt, f, surfaces(look), pane);
  const mover = (
    part: "wing" | "beacon",
    swing: number,
    build: typeof escapeLid,
  ): Mover => {
    const b = createBuilder();
    build((g) => createKit(b, g), e, look, dark);
    return {
      key: ESCAPE_KEY,
      part,
      fixture: -1,
      mesh: b.build(),
      axis: [0, 0, 0],
      travel: 0,
      pivot: part === "wing" ? offset(f, -COLLAR, PROUD).origin : null,
      rest: 1,
      swing,
      bank: 0,
    };
  };
  return [
    mover("wing", -LID_SWING, escapeLid),
    mover("beacon", 0, escapeLight),
  ];
}
