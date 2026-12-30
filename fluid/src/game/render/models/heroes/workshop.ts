/**
 * The workshop heroes' recipes: the core wall, the gun rack, the gun
 * bench, the tube bench and the field pack. What they share is the
 * workbench and the wall rack: heavy benches with tools and cables (the
 * two benches), wall frames that hold a piece (the gun rack, the long
 * machine of the core wall), ribbed hoses and tubes (the tube bench, the
 * pack) and glowing cores, tubes and status lights.
 *
 * Two helpers carry the shared shapes: `bigGun` (the oversized energy
 * weapon, identical wherever it is called, only its placement moves, with
 * `gunRests` saying where its supports go so they never meet its grip) and
 * `workbench` (the heavy desk under the gun bench and the tube bench: a
 * top slab, four legs, a lower shelf reaching them and a blank pegboard
 * rising `PEGBOARD_RISE` above the slab). The benches' top height and
 * their clear ends come from the catalogue's surface (`benchSurface`), so
 * no recipe repeats a catalogue number.
 *
 * A leaning or tilted part (a strut, a jointed lamp arm, the leaning pack)
 * is built with `tiltedBar` or a slanted profile inside `profileAlong`, in
 * the frame's own `(d, h)` plane; a part that swings about the vertical
 * (the tube box's open side door) is a plain box in a `yawed` frame; a
 * part that tilts in the wall plane (a tube of the Y, a gun grip) is a
 * `tiltedBar` given straight to `k.extrude`.
 */

import { HERO_CATALOGUE } from "../../../world/heroes";
import type { HeroKind, SurfaceSpec } from "../../../world/types";
import type { Surface } from "../../geometry";
import { DECAL_LIFT, frameAt, type Frame, type Kit } from "../../kit";
import { LAYER } from "../../layers";
import type { Rgb } from "../../looks";
import { MARKS } from "../marks";
import { toolPlate } from "../toolMark";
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
import { ALUMINIUM, cornerPosts, heroHalf, type HeroRecipe } from "./common";
import { type P3, quadFace } from "../facets";
import { MARK_PROUD, markLines, pixelPanel, textRows } from "./pixels";

/** A status light that says trouble, and a tool's red handle. */
const STATUS_RED: Rgb = [1.0, 0.15, 0.1];

/** The chamfer of a hero's housings, in metres. */
const HOUSING_BEVEL = 0.02;

/** A frame at the origin, facing the way every recipe here is built. */
const ORIGIN: Frame = frameAt([0, 0, 0], 0);

// --- The big gun ---------------------------------------------------

/** The big gun's shell: a neutral silver-grey, as the original's sprites. */
const GUN_SILVER: Rgb = [0.6, 0.61, 0.63];

/** Its dark parts: the muzzle housing, the vent core, the grip, seams and bolts. */
const GUN_DARK: Rgb = [0.16, 0.16, 0.17];

/** The power cylinders along the body's top: a brighter silver. */
const GUN_CELL: Rgb = [0.72, 0.73, 0.75];

/** The light vent slats behind the muzzle housing and the badge's letters. */
const GUN_SLAT: Rgb = [0.82, 0.82, 0.84];

/** The copper accents on the frame and the body. */
const GUN_COPPER: Rgb = [0.55, 0.33, 0.16];

/** The black cable that loops from the rear frame. */
const GUN_CABLE: Rgb = [0.06, 0.06, 0.06];

/** The big gun's plasma glow, in its muzzle and its vents: a vivid green. */
const CORE_GREEN: Rgb = [0.25, 0.95, 0.3];

/** The rubber pads a gun rests on, on the rack and the bench: a worn brown-grey. */
const PAD_RUBBER: Rgb = [0.35, 0.31, 0.27];

/** The big gun's overall length, rear frame to muzzle, in metres. */
const GUN_LENGTH = 1.3;
/** The body's depth (back to front) and height, in metres. */
const GUN_DEPTH = 0.22;
const GUN_HEIGHT = 0.3;
/** The rear frame's length and how far above `h0` its lower rail's belly sits. */
const FRAME_LEN = 0.2;
const FRAME_H0 = 0.05;
/** The body's length after the rear frame; the vents and the muzzle housing take the rest. */
const BODY_LEN = 0.6;
/** The muzzle housing's ribs' diameter: the gun's full depth. */
const HOUSING_SIDE = 0.22;
/** The grip's top point along the body (from the body's rear), and how far it hangs. */
const GRIP_AT = 0.12;
/** How far the grip hangs below the gun's belly: every support keeps this clear. */
const GRIP_DROP = 0.14;
/** Where the front rest sits along the vents and the housing, under a slat and a rib. */
const HOUSING_REST = 0.165;
/** A gun rest's half width along `a`. */
const REST_HALF = 0.06;

/**
 * The big gun's measures past the constants above, in metres, along `a`
 * from the part's start (`aStart`, `aBody` or `aHousing`) and in height
 * from `h0`; `d` is out from the gun's middle `dc`:
 * - `frame`: the open rear frame: the lower `rail` (`d` half, height
 *   band), the `butt` plate at the very rear, the rear `upright` from its
 *   foot to its head, the `top` rail from the upright forward into the
 *   body, and the diagonal `brace` across them, every bar `bar` wide and
 *   `barHalf` thick; `copper` the two accent bands on the lower rail;
 * - `cable`: the black cable looping back from the top rail, its points
 *   and width, beside the frame at `d`;
 * - `body`: the body's height and bevel; `cells`: the two power
 *   cylinders along its top edges, `d` out, height, radius, their span
 *   from before the body's rear to past its front, and their dark end
 *   caps; `trough`: the dark strip between them;
 * - `flank`: on the body's front face: the seam lines (`seamH`, `seamA`,
 *   `seamHalf`), the bolt heads (`bolts`, `bolt` half side, `boltProud`),
 *   the red light in its bezel (`light`) and the copper strip
 *   (`copper`), and the badge plate (`badge`);
 * - `vents`: the dark vent core's half side and length, the light slats
 *   (`slats` of them, `slat` thick, spaced `pitch` from `first`) out to
 *   the gun's full depth, and the green glow between them, `glowHalf`
 *   tall;
 * - `housing`: the round muzzle housing from `start`, its radius, the
 *   three silver `ribs` (`rib` long, out to `HOUSING_SIDE`), the thick
 *   `lip` round the muzzle, the dark `aperture` inside it and the green
 *   `glow` in its middle, each 8 mm proud of the one round it, so the
 *   steps hold in the depth buffer across a hall.
 */
const GUN = {
  frame: {
    rail: { half: 0.045, h0: FRAME_H0, h1: 0.1 },
    butt: { len: 0.04, half: 0.07, h0: FRAME_H0, h1: 0.2 },
    upright: [
      [0.03, 0.08],
      [0.1, 0.27],
    ],
    top: { a0: 0.08, h0: 0.25, h1: 0.28 },
    brace: [
      [0.06, 0.1],
      [0.19, 0.25],
    ],
    bar: 0.035,
    barHalf: 0.025,
    copper: [0.06, 0.13],
  },
  cable: {
    points: [
      [0.15, 0.265],
      [0.07, 0.29],
      [0.02, 0.255],
      [0.025, 0.18],
    ],
    width: 0.018,
    d0: 0.02,
    d1: 0.038,
  },
  body: { h1: 0.23, bevel: 0.025 },
  cells: { d: 0.057, h: 0.24, r: 0.05, a0: -0.02, a1: 0.04, cap: 0.015 },
  trough: { in: 0.05, half: 0.02, h1: 0.25 },
  flank: {
    seamH: 0.08,
    seamA: [0.2, 0.42],
    seamHalf: 0.004,
    bolts: [
      [0.03, 0.03],
      [0.03, 0.2],
      [0.57, 0.03],
      [0.57, 0.2],
    ],
    bolt: 0.008,
    boltProud: 0.006,
    light: { a: 0.3, h: 0.17, half: 0.016, bezel: 0.026, proud: 0.008 },
    copper: { a0: 0.06, a1: 0.18, h0: 0.03, h1: 0.045, proud: 0.004 },
    badge: { a0: 0.44, a1: 0.56, h0: 0.12, h1: 0.165, proud: 0.004 },
  },
  vents: {
    half: 0.09,
    len: 0.165,
    slats: 5,
    slat: 0.014,
    first: 0.015,
    pitch: 0.033,
    glowHalf: 0.06,
  },
  housing: {
    start: 0.16,
    r: 0.1,
    ribs: [0.175, 0.24, 0.305],
    rib: 0.025,
    lip: { len: 0.04, r: HOUSING_SIDE / 2 },
    aperture: { len: 0.05, r: 0.07 },
    glow: { len: 0.05, r: 0.04 },
  },
} as const;

/**
 * Where the big gun's three rests go for a gun placed with `bigGun(k, s,
 * a0, a1, ..., h0)`: under the rear frame's lower rail, under the body's
 * front end and under the vents and the housing's first rib, each with
 * the height its top must reach to carry the gun there. Every rest is
 * `REST_HALF` either side of its `a` and stays clear of the grip, which
 * hangs between the rear rest and the body rest.
 */
export function gunRests(
  a0: number,
  a1: number,
  h0: number,
): { a: number; top: number }[] {
  const aStart = (a0 + a1) / 2 - GUN_LENGTH / 2;
  return [
    { a: aStart + FRAME_LEN / 2, top: h0 + FRAME_H0 },
    { a: aStart + FRAME_LEN + BODY_LEN - 0.08, top: h0 },
    {
      a: aStart + FRAME_LEN + BODY_LEN + HOUSING_REST,
      top: h0 + (GUN_HEIGHT - HOUSING_SIDE) / 2,
    },
  ];
}

/**
 * The big gun: an oversized silver-grey energy weapon lying along `a`,
 * the same part sizes wherever it is called (only its placement moves).
 * It is `GUN_LENGTH` long, centred between `a0` and `a1`, and
 * `GUN_DEPTH` deep, centred between `d0` and `d1` (the caller keeps both
 * spans at least that long; nothing is stretched to fill them), and
 * `GUN_HEIGHT` tall from `h0`. From the rear: an open frame instead of a
 * stock (a lower rail with two copper bands, a dark butt plate, a rear
 * upright, a top rail and a diagonal brace) with a black cable looping
 * back from its top; a bevelled body with two power cylinders along its
 * top edges and a dark trough between them, and on its front face seam
 * lines, four bolt heads, a red light in a dark bezel, a copper strip and
 * a small dark badge plate with the gun's letters (`MARKS.gunBadge`); a
 * band of light vent slats round a dark core with green glowing slots
 * between them; and a round dark muzzle housing with three silver ribs,
 * a thick silver lip and a dark round aperture with the green glow in its
 * middle. A raked dark grip hangs `GRIP_DROP` under the body's rear;
 * `gunRests` says where supports go to miss it. The vents' slots and the
 * muzzle glow are blink group 0 (the kind's breathe bank); the red light
 * is steady.
 */
export function bigGun(
  k: Kit,
  s: Surfaces,
  a0: number,
  a1: number,
  d0: number,
  d1: number,
  h0: number,
): void {
  const aStart = (a0 + a1) / 2 - GUN_LENGTH / 2;
  const aBody = aStart + FRAME_LEN;
  const aHousing = aBody + BODY_LEN;
  const aEnd = aStart + GUN_LENGTH;
  const dc = (d0 + d1) / 2;
  const dBack = dc - GUN_DEPTH / 2;
  const dFront = dc + GUN_DEPTH / 2;
  const hc = h0 + GUN_HEIGHT / 2;
  const silver = s.tinted(GUN_SILVER);
  const dark = s.tinted(GUN_DARK);
  const copper = s.tinted(GUN_COPPER);
  const glow = s.blink(CORE_GREEN, 0);
  /** A bar between two `[a, h]` points of the frame, `GUN.frame.bar` wide. */
  const bar = (p: readonly number[], q: readonly number[], w: number) =>
    tiltedBar(
      aStart + ((p[0] ?? 0) + (q[0] ?? 0)) / 2,
      h0 + ((p[1] ?? 0) + (q[1] ?? 0)) / 2,
      Math.atan2((q[1] ?? 0) - (p[1] ?? 0), (q[0] ?? 0) - (p[0] ?? 0)),
      Math.hypot((q[1] ?? 0) - (p[1] ?? 0), (q[0] ?? 0) - (p[0] ?? 0)),
      w,
    );

  // The grip first: the workshop test finds it as the gun's lowest part.
  const gripTopA = aBody + GRIP_AT;
  const gripFootA = gripTopA - 0.06;
  const gripFootH = h0 - GRIP_DROP + 0.015;
  const gripTopH = h0 + 0.02;
  k.extrude(
    tiltedBar(
      (gripTopA + gripFootA) / 2,
      (gripTopH + gripFootH) / 2,
      Math.atan2(gripTopH - gripFootH, gripTopA - gripFootA),
      Math.hypot(gripTopA - gripFootA, gripTopH - gripFootH),
      0.05,
    ),
    dc - 0.03,
    dc + 0.03,
    dark,
  );

  const F = GUN.frame;
  // The rail starts inside the butt, so the two share no plane.
  k.bevelBox(
    aStart + F.butt.len - 0.008,
    aBody + 0.02,
    dc - F.rail.half,
    dc + F.rail.half,
    h0 + F.rail.h0,
    h0 + F.rail.h1,
    0.01,
    silver,
  );
  k.bevelBox(
    aStart,
    aStart + F.butt.len,
    dc - F.butt.half,
    dc + F.butt.half,
    h0 + F.butt.h0,
    h0 + F.butt.h1,
    0.01,
    dark,
  );
  const [u0 = [0, 0], u1 = [0, 0]] = F.upright;
  const [b0 = [0, 0], b1 = [0, 0]] = F.brace;
  k.extrude(bar(u0, u1, F.bar), dc - F.barHalf, dc + F.barHalf, silver);
  k.box(
    aStart + F.top.a0,
    aBody + 0.02,
    dc - F.barHalf,
    dc + F.barHalf,
    h0 + F.top.h0,
    h0 + F.top.h1,
    silver,
  );
  k.extrude(bar(b0, b1, F.bar), dc - F.barHalf, dc + F.barHalf, silver);
  for (const a of F.copper)
    k.box(
      aStart + a - 0.012,
      aStart + a + 0.012,
      dc - F.rail.half - 0.004,
      dc + F.rail.half + 0.004,
      h0 + F.rail.h0 + 0.004,
      h0 + F.rail.h1 - 0.004,
      copper,
    );
  const C = GUN.cable;
  for (let i = 0; i + 1 < C.points.length; i++) {
    const [p, q] = [C.points[i], C.points[i + 1]];
    if (!p || !q) continue;
    k.extrude(bar(p, q, C.width), dc + C.d0, dc + C.d1, s.tinted(GUN_CABLE));
  }

  const B = GUN.body;
  k.bevelBox(aBody, aHousing, dBack, dFront, h0, h0 + B.h1, B.bevel, silver);
  const Ce = GUN.cells;
  for (const sg of [-1, 1]) {
    const d = dc + sg * Ce.d;
    const h = h0 + Ce.h;
    k.cylinderAlong(
      aBody + Ce.a0,
      aHousing + Ce.a1,
      d,
      h,
      Ce.r,
      10,
      s.tinted(GUN_CELL),
    );
    // The caps reach a few millimetres past the cylinder's ends, so no
    // end face shares a plane with the cylinder's own.
    for (const a of [aBody + Ce.a0 - 0.004, aHousing + Ce.a1 + 0.004 - Ce.cap])
      k.cylinderAlong(a, a + Ce.cap, d, h, Ce.r + 0.003, 10, dark);
  }
  const T = GUN.trough;
  k.box(
    aBody + T.in,
    aHousing - T.in,
    dc - T.half,
    dc + T.half,
    h0 + B.h1 - 0.005,
    h0 + T.h1,
    dark,
  );

  const Fl = GUN.flank;
  const face = dFront + DECAL_LIFT;
  k.panel(
    aBody + B.bevel,
    aHousing - B.bevel,
    face,
    h0 + Fl.seamH - Fl.seamHalf,
    h0 + Fl.seamH + Fl.seamHalf,
    dark,
  );
  for (const a of Fl.seamA)
    k.panel(
      aBody + a - Fl.seamHalf,
      aBody + a + Fl.seamHalf,
      face,
      h0 + B.bevel,
      h0 + B.h1 - B.bevel,
      dark,
    );
  for (const [a, h] of Fl.bolts)
    k.box(
      aBody + a - Fl.bolt,
      aBody + a + Fl.bolt,
      dFront - 0.002,
      dFront + Fl.boltProud,
      h0 + h - Fl.bolt,
      h0 + h + Fl.bolt,
      dark,
    );
  const Li = Fl.light;
  k.box(
    aBody + Li.a - Li.bezel,
    aBody + Li.a + Li.bezel,
    dFront - 0.002,
    dFront + Li.proud / 2,
    h0 + Li.h - Li.bezel,
    h0 + Li.h + Li.bezel,
    dark,
  );
  k.box(
    aBody + Li.a - Li.half,
    aBody + Li.a + Li.half,
    dFront,
    dFront + Li.proud,
    h0 + Li.h - Li.half,
    h0 + Li.h + Li.half,
    s.signal(STATUS_RED),
  );
  const Cu = Fl.copper;
  k.box(
    aBody + Cu.a0,
    aBody + Cu.a1,
    dFront - 0.002,
    dFront + Cu.proud,
    h0 + Cu.h0,
    h0 + Cu.h1,
    copper,
  );
  const Bd = Fl.badge;
  k.box(
    aBody + Bd.a0,
    aBody + Bd.a1,
    dFront - 0.002,
    dFront + Bd.proud,
    h0 + Bd.h0,
    h0 + Bd.h1,
    dark,
  );
  markLines(
    k,
    MARKS.gunBadge,
    [
      aBody + Bd.a0 + 0.008,
      aBody + Bd.a1 - 0.008,
      h0 + Bd.h0 + 0.006,
      h0 + Bd.h1 - 0.006,
    ],
    dFront + Bd.proud + MARK_PROUD,
    s.tinted(GUN_SLAT),
  );

  const V = GUN.vents;
  k.box(
    aHousing - 0.005,
    aHousing + V.len,
    dc - V.half,
    dc + V.half,
    hc - V.half,
    hc + V.half,
    dark,
  );
  const r = HOUSING_SIDE / 2;
  const slats = Array.from(
    { length: V.slats },
    (_, i) => aHousing + V.first + i * V.pitch,
  );
  for (const a of slats)
    k.box(a, a + V.slat, dc - r, dc + r, hc - r, hc + r, s.tinted(GUN_SLAT));
  for (let i = 0; i + 1 < slats.length; i++) {
    const [p = 0, q = 0] = [slats[i], slats[i + 1]];
    k.panel(
      p + V.slat + 0.004,
      q - 0.004,
      dc + V.half + DECAL_LIFT,
      hc - V.glowHalf,
      hc + V.glowHalf,
      glow,
    );
  }

  const Ho = GUN.housing;
  k.cylinderAlong(
    aHousing + Ho.start,
    aEnd - Ho.lip.len,
    dc,
    hc,
    Ho.r,
    16,
    dark,
  );
  for (const a of Ho.ribs)
    k.cylinderAlong(aHousing + a, aHousing + a + Ho.rib, dc, hc, r, 16, silver);
  k.cylinderAlong(
    aEnd - Ho.lip.len,
    aEnd - 0.016,
    dc,
    hc,
    Ho.lip.r,
    16,
    silver,
  );
  k.cylinderAlong(
    aEnd - Ho.aperture.len,
    aEnd - 0.008,
    dc,
    hc,
    Ho.aperture.r,
    16,
    s.tinted(GUN_CABLE),
  );
  k.cylinderAlong(aEnd - Ho.glow.len, aEnd, dc, hc, Ho.glow.r, 12, glow);
}

// --- The workbench ---------------------------------------------------

/** How far above the top slab the pegboard rises, in metres. */
const PEGBOARD_RISE = 0.5;

/** The thickness of the workbench's top slab. */
const SLAB_THICK = 0.05;

/** How far the legs' centres stand in from the slab's ends and from its back and front. */
const LEG_IN_A = 0.08;
const LEG_IN_D = 0.09;
/** Half a leg's side. */
const LEG_HALF = 0.03;

/** The lower shelf's height band. */
const SHELF_H0 = 0.26;
const SHELF_H1 = 0.31;

/**
 * A bench kind's one catalogue surface: its top height and its clear end.
 * Throws for a kind without one (only the benches call it).
 */
function benchSurface(kind: HeroKind): SurfaceSpec {
  const surface = HERO_CATALOGUE[kind].surfaces[0];
  if (surface === undefined)
    throw new Error(`workshop: ${kind} has no bench surface`);
  return surface;
}

/**
 * A heavy workbench, backed against its wall: a top slab from
 * `top - SLAB_THICK` to `top` over the whole footprint, four square legs
 * (`cornerPosts`) standing `LEG_IN_A` in from its ends and `LEG_IN_D` in
 * from its back and front, a lower shelf out to the legs' outer faces so
 * it rests in all four, and a blank pegboard panel standing at the wall
 * from `top` up to `top + PEGBOARD_RISE`. `hw` is the bench's half width
 * and `depth` its footprint depth (`heroHalf`'s `d1`); every recipe that
 * calls it adds its own gear on the slab and the board.
 */
export function workbench(
  k: Kit,
  s: Surfaces,
  hw: number,
  depth: number,
  top: number,
): void {
  k.bevelBox(-hw, hw, 0, depth, top - SLAB_THICK, top, 0.015, s.body);
  const legA = hw - LEG_IN_A;
  const legD = [LEG_IN_D, depth - LEG_IN_D];
  cornerPosts(k, [-legA, legA], legD, LEG_HALF, 0, top - SLAB_THICK, s.metal);
  const shelfA = legA + LEG_HALF;
  const [shelfD0, shelfD1] = [LEG_IN_D - LEG_HALF, depth - LEG_IN_D + LEG_HALF];
  k.box(-shelfA, shelfA, shelfD0, shelfD1, SHELF_H0, SHELF_H1, s.metal);
  k.box(-hw + 0.05, hw - 0.05, 0, 0.03, top, top + PEGBOARD_RISE, s.panel);
}

// --- The core wall -------------------------------------------------------

/** The machine's steel: a dark grey paint with a touch of green. */
const CORE_STEEL: Rgb = [0.215, 0.235, 0.24];

/** The rounded top edges, where the paint catches the light. */
const CORE_EDGE: Rgb = [0.35, 0.38, 0.385];

/** The door frames: a tone over the steel, so a door reads from across a hall. */
const CORE_TRIM: Rgb = [0.29, 0.315, 0.32];

/** The plinth and the glass behind the lamps. */
const CORE_BLACK: Rgb = [0.045, 0.045, 0.05];

/** The light frame round the lamp band. */
const BAND_FRAME: Rgb = [0.66, 0.67, 0.65];

/** The soffit and sides of the face's window, lit by its own lamps. */
const REVEAL_BROWN: Rgb = [0.42, 0.27, 0.13];

/** A red indicator lamp. */
const LAMP_RED: Rgb = [0.85, 0.1, 0.1];

/** An amber indicator lamp, warm like an incandescent bulb. */
const LAMP_AMBER: Rgb = [0.95, 0.55, 0.1];

/** A lamp that burns brighter than its red neighbours, and the name's letters. */
const LAMP_WHITE: Rgb = [0.95, 0.93, 0.85];

/** The band's lamps, picked by hash: mostly red, some amber, a few white. */
const LAMP_TINTS: readonly Rgb[] = [
  LAMP_RED,
  LAMP_RED,
  LAMP_AMBER,
  LAMP_RED,
  LAMP_RED,
  LAMP_AMBER,
  LAMP_RED,
  LAMP_WHITE,
];

/**
 * The core wall's measures, in metres (`d` out from the wall, `h` up):
 * - `plinth`: the dark foot, set back under the body;
 * - `low`: the wide lower body with its doors, `up`: the upper body set
 *   back on it with the lamp band; each with the `r` of its rounded top
 *   edge;
 * - `tower`: the head that stands right of the middle: its span, the front
 *   of its lower half (`doorD`, up to `doorH`), of its upper half (`d`)
 *   and of the glass in its window (`glassD`);
 * - `face`: the window's span and height band; the lamps in it `pitch`
 *   apart and `lamp` wide;
 * - `band`: the lamp band's window, its lamps' `pitch` and `lamp` size,
 *   and how wide the `post` in its middle is;
 * - `door`: how far a door's frame stands out and how wide its bars are.
 */
const CORE = {
  plinth: { half: 1.74, d: 0.2, h: 0.12 },
  low: { half: 1.8, d: 0.25, h: 0.96, r: 0.05 },
  up: { half: 1.7, d: 0.19, h: 1.78, r: 0.11 },
  tower: {
    a0: 0.52,
    a1: 1.5,
    doorD: 0.277,
    doorH: 0.99,
    d: 0.265,
    glassD: 0.2,
    r: 0.14,
  },
  face: { half: 0.37, h0: 1.5, h1: 1.98, pitch: 0.04, lamp: 0.029 },
  band: { a0: -1.52, a1: 0.34, h0: 1.16, h1: 1.52, pitch: 0.04, lamp: 0.028 },
  door: { proud: 0.012, bar: 0.022 },
} as const;

/** One block of the face: its lowest left lamp, its columns and rows and its tint. */
export const CORE_FACE: readonly {
  col: number;
  row: number;
  cols: number;
  rows: number;
  tint: Rgb;
}[] = [
  // The eyes, the mouth under and between them, and the dotted columns.
  { col: -6, row: 6, cols: 4, rows: 4, tint: LAMP_AMBER },
  { col: 3, row: 6, cols: 4, rows: 4, tint: LAMP_AMBER },
  { col: -3, row: 1, cols: 7, rows: 4, tint: LAMP_RED },
  { col: -8, row: 1, cols: 1, rows: 9, tint: LAMP_AMBER },
  { col: 8, row: 1, cols: 1, rows: 9, tint: LAMP_AMBER },
];

/**
 * The name on the machine's tower: one of the three approved exceptions
 * to the rule that no name or marking from a film, comic or game appears
 * in this code (with the block's mark and the police box's sign, C12 of
 * the 2.6c plan). This string only, and every identifier and test round
 * it stays generic.
 */
const CORE_NAMEPLATE = "W.O.P.R.";

/** The name's pixel size, in metres. */
const NAMEPLATE_PX = 0.022;

/**
 * A lamp's hash: an integer mix of its block, row and column, so
 * neighbouring lamps land in unrelated groups and tints and the lamps
 * churn with no stripes. Its low three bits pick the blink group, the
 * next three the tint and the two after them whether it is lit at all.
 */
function lampHash(block: number, row: number, col: number): number {
  let h =
    Math.imul(block + 1, 0x9e3779b1) ^
    Math.imul(row + 1, 0x85ebca6b) ^
    Math.imul(col + 1, 0xc2b2ae35);
  h ^= h >>> 15;
  h = Math.imul(h, 0x2c1b3c6d);
  h ^= h >>> 12;
  return h >>> 0;
}

/** A side view from the wall to `d` with its top front edge rounded by `r`: the body up to the curve, and the curve. */
function roundedShoulder(
  d0: number,
  d: number,
  h0: number,
  h1: number,
  r: number,
) {
  const arc = Array.from({ length: 5 }, (_, i): [number, number] => {
    const t = (i / 4) * (Math.PI / 2);
    return [d - r + r * Math.cos(t), h1 - r + r * Math.sin(t)];
  });
  const body: [number, number][] = [
    [d0, h0],
    [d, h0],
    [d, h1 - r],
    [d0, h1 - r],
  ];
  return { body, cap: [[d0, h1 - r], ...arc, [d0, h1]] as [number, number][] };
}

/** A door on the front face `d`: a raised frame, a round latch with its slot under the frame's head. */
function coreDoor(
  k: Kit,
  s: Surfaces,
  [a0, a1]: readonly [number, number],
  [h0, h1]: readonly [number, number],
  d: number,
): void {
  const { proud, bar } = CORE.door;
  const trim = s.tinted(CORE_TRIM, LAYER.decal);
  k.box(a0, a1, d - 0.002, d + proud, h1 - bar, h1, trim);
  k.box(a0, a1, d - 0.002, d + proud, h0, h0 + bar, trim);
  for (const a of [a0, a1 - bar])
    k.box(a, a + bar, d - 0.002, d + proud - 0.002, h0 + bar, h1 - bar, trim);
  const [am, hm] = [(a0 + a1) / 2, h1 - 0.12];
  k.extrude(discOutline(am, hm, 0.05, 14), d - 0.002, d + 0.008, s.metal);
  k.extrude(
    discOutline(am, hm, 0.036, 14),
    d,
    d + 0.013,
    s.tinted(CORE_BLACK, LAYER.decal),
  );
  k.extrude(tiltedBar(am, hm, 0.35, 0.07, 0.016), d, d + 0.022, s.metal);
}

/**
 * The core wall: one long dark steel machine along the wall, not a row of
 * cabinets. A wide lower body with doors stands on a dark plinth, the
 * upper body is set back on it, and both have a rounded top edge. Left of
 * the middle a long window shows two halves of small lamps in a light
 * frame, mostly red. Right of the middle a head stands out and above it
 * all: in its window the lamps make a face (`CORE_FACE`: two amber eyes, a
 * wide red mouth, a dotted amber column at each side), under it stands
 * `CORE_NAMEPLATE` in light letters (`s.signal`, steady) and below that a
 * door. Every lamp's twinkle group comes from `lampHash`, so all eight
 * groups churn over the band and the face. In the band about one lamp in
 * four is out.
 */
const coreWall: HeroRecipe = ({ k, kitAt, s, variant, kind }) => {
  const { top } = heroHalf(kind, variant);
  const plain = (tint: Rgb) => s.tinted(tint, LAYER.decal);
  const steel = plain(CORE_STEEL);
  const edge = plain(CORE_EDGE);
  const black = plain(CORE_BLACK);
  const { plinth, low, up, tower: T, face: F, band: B } = CORE;

  k.box(-plinth.half, plinth.half, 0, plinth.d, 0, plinth.h, black);
  const body = (
    [a0, a1]: readonly [number, number],
    d0: number,
    d: number,
    h0: number,
    h1: number,
    r: number,
  ) => {
    const p = roundedShoulder(d0, d, h0, h1, r);
    profileAlong(kitAt, ORIGIN, p.body, a0, a1, steel);
    profileAlong(kitAt, ORIGIN, p.cap, a0, a1, edge);
  };
  body([-low.half, low.half], 0, low.d, plinth.h, low.h, low.r);
  body([-up.half, up.half], 0, up.d, low.h, up.h, up.r);

  // The head: its core behind the glass, then its front round the window.
  const mid = (T.a0 + T.a1) / 2;
  const [f0, f1] = [mid - F.half, mid + F.half];
  k.box(f0 - 0.02, f1 + 0.02, 0, T.glassD, F.h0 - 0.02, F.h1 + 0.02, black);
  k.box(T.a0, T.a1, 0, T.doorD, 0.05, T.doorH - 0.03, steel);
  k.box(T.a0, T.a1, 0, T.doorD - 0.006, T.doorH - 0.03, T.doorH, edge);
  k.box(T.a0, T.a1, 0, T.d, T.doorH, F.h0, steel);
  k.box(T.a0, f0, 0, T.d, F.h0, F.h1, steel);
  k.box(f1, T.a1, 0, T.d, F.h0, F.h1, steel);
  body([T.a0, T.a1], 0, T.d, F.h1, top, T.r);
  const reveal = plain(REVEAL_BROWN);
  k.box(f0, f1, T.glassD, T.d - 0.004, F.h0, F.h0 + 0.012, reveal);
  k.box(f0, f1, T.glassD, T.d - 0.004, F.h1 - 0.012, F.h1, reveal);
  for (const a of [f0, f1 - 0.012])
    k.box(
      a,
      a + 0.012,
      T.glassD,
      T.d - 0.004,
      F.h0 + 0.012,
      F.h1 - 0.012,
      reveal,
    );

  const lamp = (
    a: number,
    h: number,
    d: number,
    side: number,
    tint: Rgb,
    group: number,
  ) => {
    k.panel(
      a - side / 2,
      a + side / 2,
      d,
      h - side / 2,
      h + side / 2,
      s.blink(tint, group % 8),
    );
  };
  const faceD = T.glassD + DECAL_LIFT;
  const faceH0 = (F.h0 + F.h1) / 2 - 5 * F.pitch;
  CORE_FACE.forEach((b, i) => {
    for (let row = 0; row < b.rows; row++)
      for (let col = 0; col < b.cols; col++)
        lamp(
          mid + (b.col + col) * F.pitch,
          faceH0 + (b.row + row) * F.pitch,
          faceD,
          F.lamp,
          b.tint,
          lampHash(100 + i, row, col),
        );
  });

  // The band: black glass in a light frame, a post between its halves.
  const frame = plain(BAND_FRAME);
  const fw = 0.018;
  const fd = up.d + 0.02;
  k.box(B.a0, B.a1, up.d - 0.002, up.d + 0.01, B.h0, B.h1, black);
  k.box(B.a0 - fw, B.a1 + fw, up.d - 0.002, fd, B.h1, B.h1 + fw, frame);
  k.box(B.a0 - fw, B.a1 + fw, up.d - 0.002, fd, B.h0 - fw, B.h0, frame);
  k.box(B.a0 - fw, B.a0, up.d - 0.002, fd, B.h0, B.h1, frame);
  k.box(B.a1, B.a1 + fw, up.d - 0.002, fd, B.h0, B.h1, frame);
  const bandD = up.d + 0.01 + DECAL_LIFT;
  const cols = Math.floor((B.a1 - B.a0) / B.pitch) - 1;
  const rows = Math.floor((B.h1 - B.h0) / B.pitch);
  const la = (B.a0 + B.a1) / 2 - ((cols - 1) / 2) * B.pitch;
  const lh = (B.h0 + B.h1) / 2 - ((rows - 1) / 2) * B.pitch;
  const post = (cols - 1) / 2;
  for (let row = 0; row < rows; row++)
    for (let col = 0; col < cols; col++) {
      const hash = lampHash(col > post ? 1 : 0, row, col);
      if (Math.abs(col - post) < 1 || ((hash >>> 6) & 3) === 0) continue;
      const tint = LAMP_TINTS[(hash >>> 3) % LAMP_TINTS.length] ?? LAMP_RED;
      lamp(la + col * B.pitch, lh + row * B.pitch, bandD, B.lamp, tint, hash);
    }

  const lowDoor = [0.2, low.h - low.r - 0.06] as const;
  coreDoor(k, s, [-1.68, -0.98], lowDoor, low.d);
  coreDoor(k, s, [-0.86, -0.16], lowDoor, low.d);
  coreDoor(k, s, [T.a0 + 0.12, T.a1 - 0.12], [0.2, 0.86], T.doorD);
  // The bolted plate between the doors and the head.
  const trim = plain(CORE_TRIM);
  k.box(0.04, 0.32, low.d - 0.002, low.d + 0.006, 0.42, 0.8, trim);
  for (const a of [0.075, 0.285])
    for (const h of [0.455, 0.61, 0.765])
      k.extrude(discOutline(a, h, 0.011, 6), low.d, low.d + 0.012, s.metal);

  const nameRows = textRows(CORE_NAMEPLATE);
  const nameW = (nameRows[0]?.length ?? 0) * NAMEPLATE_PX;
  const nameH = nameRows.length * NAMEPLATE_PX;
  pixelPanel(
    k,
    nameRows,
    mid - nameW / 2,
    1.27 + nameH / 2,
    NAMEPLATE_PX,
    T.d + DECAL_LIFT,
    (ch) => (ch === "#" ? s.signal(LAMP_WHITE) : null),
  );
};

// --- The gun rack ----------------------------------------------------

/** The gun rack's backboard: its height band and its depth. */
const RACK_BACK_H0 = 0.7;
const RACK_BACK_H1 = 1.9;
const RACK_BACK_D = 0.04;

/** Its colours: a dark slate board, lighter plates and a steel frame, and the lamp's warm white. */
const BOARD_SLATE: Rgb = [0.13, 0.145, 0.16];
const BOARD_PLATE: Rgb = [0.21, 0.23, 0.25];
const BOARD_FRAME: Rgb = [0.5, 0.52, 0.55];
const RACK_LAMP: Rgb = [0.62, 0.58, 0.48];

/** The gun's placement on the rack: its span along the wall, its back and front, its base. */
const RACK_GUN_A0 = -0.8;
const RACK_GUN_A1 = 0.85;
const RACK_GUN_D0 = 0.055;
const RACK_GUN_D1 = 0.275;
const RACK_GUN_H0 = 1.15;

/** How deep a cradle bracket reaches under the gun, and how tall it is. */
const CRADLE_FRONT = 0.25;
const CRADLE_TALL = 0.12;

/**
 * The gun rack: flush on its wall. A dark backboard (h `RACK_BACK_H0` to
 * `RACK_BACK_H1`, the width less 0.05 m each side) in a bolted steel frame,
 * with two raised plates, hazard stripes at its foot and a lamp over the
 * gun, carries three rubber
 * cradle brackets at `gunRests`, and `bigGun` lies across them along `a`
 * from `RACK_GUN_A0` to `RACK_GUN_A1`, its grip hanging free between two
 * of them in front of the board. The gun's vent slots and muzzle glow
 * blink group 0 of the breathe bank.
 */
const gunRack: HeroRecipe = ({ k, s, variant, kind }) => {
  const { hw } = heroHalf(kind, variant);
  const bw = hw - 0.05;
  k.bevelBox(
    -bw,
    bw,
    0,
    RACK_BACK_D,
    RACK_BACK_H0,
    RACK_BACK_H1,
    0.01,
    s.tinted(BOARD_SLATE),
  );
  // The frame, a bolt in each corner of it and half way along.
  const steel = s.tinted(BOARD_FRAME, LAYER.metal);
  const [f0, f1] = [RACK_BACK_D - 0.01, RACK_BACK_D + 0.025];
  const [h0, h1] = [RACK_BACK_H0, RACK_BACK_H1];
  const w = 0.055;
  for (const [low, high] of [
    [h0, h0 + w],
    [h1 - w, h1],
  ] as const)
    k.box(-bw, bw, f0, f1, low, high, steel);
  for (const side of [-1, 1] as const)
    k.box(side * (bw - w), side * bw, f0, f1, h0 + w, h1 - w, steel);
  for (const a of [-bw + w / 2, -bw / 3, bw / 3, bw - w / 2])
    for (const h of [h0 + w / 2, h1 - w / 2])
      k.extrude(
        discOutline(a, h, 0.014, 6),
        f1 - 0.005,
        f1 + 0.012,
        s.tinted(GUN_DARK),
      );
  // A lamp over the gun in its housing, and hazard stripes along the foot.
  k.box(-0.5, 0.5, f0, 0.11, 1.755, 1.8, s.tinted(GUN_DARK));
  k.box(-0.47, 0.47, 0.05, 0.1, 1.74, 1.756, s.signal(RACK_LAMP));
  k.box(-bw + w, bw - w, f0, f1 - 0.01, h0 + w, h0 + w + 0.07, s.hazard);
  // Two raised plates behind the gun, with a gap between them.
  for (const [a0, a1] of [
    [-bw + w + 0.05, -0.03],
    [0.03, bw - w - 0.05],
  ] as const)
    k.bevelBox(
      a0,
      a1,
      f0,
      RACK_BACK_D + 0.012,
      0.9,
      1.66,
      0.008,
      s.tinted(BOARD_PLATE),
    );
  for (const rest of gunRests(RACK_GUN_A0, RACK_GUN_A1, RACK_GUN_H0))
    k.bevelBox(
      rest.a - REST_HALF,
      rest.a + REST_HALF,
      RACK_BACK_D,
      CRADLE_FRONT,
      rest.top - CRADLE_TALL,
      rest.top,
      0.015,
      s.tinted(PAD_RUBBER),
    );
  bigGun(k, s, RACK_GUN_A0, RACK_GUN_A1, RACK_GUN_D0, RACK_GUN_D1, RACK_GUN_H0);
};

// --- The gun bench -----------------------------------------------------

/** The gun's placement on the bench: its span along the bench, its back and front. */
const BENCH_GUN_A0 = -0.5;
const BENCH_GUN_A1 = 0.9;
const BENCH_GUN_D0 = 0.32;
const BENCH_GUN_D1 = 0.54;
/** How far the gun's belly sits above the bench top: the grip's drop and a little air. */
const BENCH_GUN_LIFT = GRIP_DROP + 0.02;

/**
 * The pegboard's tool silhouettes, all on the free left part behind the
 * catalogue surface, clear of the gun: their a-centres, heights and head
 * widths.
 */
const BENCH_TOOLS: readonly {
  a: number;
  h0: number;
  h1: number;
  head: number;
}[] = [
  { a: -0.82, h0: 1.0, h1: 1.32, head: 0.05 },
  { a: -0.69, h0: 1.05, h1: 1.28, head: 0.035 },
  { a: -0.56, h0: 1.02, h1: 1.3, head: 0.05 },
];

/** The tool maker's mark plate on the pegboard: below the silhouettes, along the bench's left end. */
const BENCH_MARK: readonly [number, number, number, number] = [
  -0.87, -0.55, 0.915, 0.99,
];

/**
 * The gun bench: `workbench` at the catalogue surface's height, `bigGun`
 * lying over its right part (`BENCH_GUN_A0` to `BENCH_GUN_A1`) on three
 * rubber pads at `gunRests`, its belly `BENCH_GUN_LIFT` above the top so
 * the grip hangs clear, and a few tool silhouettes (a handle and a head
 * each) on the pegboard. The bench's left end, the catalogue's surface,
 * is left clear. The gun's vent slots and muzzle glow blink group 0 of
 * the breathe bank.
 */
const gunBench: HeroRecipe = ({ k, s, variant, kind }) => {
  const { hw, d1 } = heroHalf(kind, variant);
  const top = benchSurface(kind).h;
  workbench(k, s, hw, d1, top);
  const h0 = top + BENCH_GUN_LIFT;
  const benchGunD = (BENCH_GUN_D0 + BENCH_GUN_D1) / 2;
  for (const rest of gunRests(BENCH_GUN_A0, BENCH_GUN_A1, h0))
    k.bevelBox(
      rest.a - REST_HALF,
      rest.a + REST_HALF,
      benchGunD - GUN_DEPTH / 2 + 0.01,
      benchGunD + GUN_DEPTH / 2 - 0.01,
      top,
      rest.top,
      0.01,
      s.tinted(PAD_RUBBER),
    );
  bigGun(k, s, BENCH_GUN_A0, BENCH_GUN_A1, BENCH_GUN_D0, BENCH_GUN_D1, h0);
  // The tool maker's mark on the pegboard, under the silhouettes.
  toolPlate(k, s, BENCH_MARK, 0.031);
  for (const t of BENCH_TOOLS) {
    // The shaft ends inside the head.
    k.box(t.a - 0.012, t.a + 0.012, 0.03, 0.045, t.h0, t.h1 - 0.01, s.dark);
    k.box(
      t.a - t.head / 2,
      t.a + t.head / 2,
      0.03,
      0.05,
      t.h1 - 0.05,
      t.h1,
      s.metal,
    );
  }
};

// --- The tube bench ----------------------------------------------------

/** The glass of a tube, always warm: under the bloom, so the Y shows at rest. */
const TUBE_WARM: Rgb = [0.62, 0.42, 0.17];

/** The light that runs along the tubes to the middle: a pale amber. */
const TUBE_AMBER: Rgb = [1.0, 0.76, 0.38];

/** The box's paint: a plain grey with a touch of blue. */
const BOX_GREY: Rgb = [0.4, 0.43, 0.46];

/** The rubber round the window and the black board behind the tubes. */
const BOX_BLACK: Rgb = [0.045, 0.045, 0.05];

/** The tubes' terminals: old brass. */
const TERMINAL_BRASS: Rgb = [0.62, 0.44, 0.17];

/** The rubber boots on the terminals and the cables that leave them. */
const BOOT_ORANGE: Rgb = [0.75, 0.2, 0.06];
const CABLE_YELLOW: Rgb = [0.85, 0.63, 0.06];

/** The pipes on the box: a pale cast metal; and the blue nuts of its small line. */
const PIPE_SILVER: Rgb = [0.68, 0.69, 0.7];
const NUT_BLUE: Rgb = [0.1, 0.25, 0.65];

/** The sketch pinned up behind the bench. */
const SKETCH_PAPER: Rgb = [0.84, 0.8, 0.68];

/**
 * The box's warning labels' tape: the deep red of embossing tape (2.6f
 * C13). Each label is one strip of it, one `DECAL_LIFT` proud of the face
 * it sticks to.
 */
export const LABEL_TAPE: Rgb = [0.65, 0.08, 0.06];

/**
 * The labels' letters: the pale core an embossed letter shows through the
 * tape, one more `DECAL_LIFT` proud. No other part of the bench wears it,
 * so a test can count the letters.
 */
export const LABEL_INK: Rgb = [0.96, 0.95, 0.93];

/**
 * A label tape's height, and the one pixel size its letters take: the
 * font's 5 rows with one pixel of tape above and below. All labels share
 * it, as one tape would. 4.3 mm, over C13's 3 mm floor.
 */
const TAPE_PX = 0.0043;
const TAPE_TALL = 7 * TAPE_PX;

/** The soldering lamp's bulb: a warm white filament. */
const LAMP_WARM: Rgb = [1.0, 0.92, 0.75];

/**
 * The metal box with the tubes in it, in metres, its heights over the
 * bench's top:
 * - `a` its middle, `half` and `tall` its body's half width and height,
 *   `d0` and `d1` its back and front, `wall` its sheet's thickness;
 * - `plate`: the front plate that stands out round the body: its half
 *   width, its top and its face;
 * - `window`: the opening's half width and its foot and head; `gasket` the
 *   rubber round it: how wide it is, how far it stands proud and its
 *   corners' radius;
 * - `tapes`: the middle heights of the labels: the one across the window
 *   and the two over it.
 */
export const TUBE_BOX = {
  a: 0.42,
  half: 0.225,
  tall: 0.62,
  d0: 0.34,
  d1: 0.64,
  wall: 0.02,
  plate: { half: 0.26, top: 0.655, d: 0.665 },
  window: { half: 0.185, h0: 0.075, h1: 0.525 },
  gasket: { wide: 0.036, proud: 0.022, r: 0.06 },
  tapes: { low: 0.118, high: [0.625, 0.588] },
} as const;

/**
 * The Y of tubes, its heights over the bench's top: its middle, the depth
 * band of the glass, its width, how many steps the light takes along a
 * tube, and where the three terminals stand off the middle (`[a, h]`).
 */
export const TUBE_Y = {
  h: 0.315,
  d0: 0.555,
  d1: 0.575,
  width: 0.026,
  steps: 7,
  ends: [
    [-0.115, 0.13],
    [0.115, 0.13],
    [0, -0.15],
  ],
  hubR: 0.024,
  terminalR: 0.034,
} as const;

/** The soldering lamp: its base, its two jointed arms and the shade hanging from the second. */
const LAMP_A = -0.15;
const LAMP_BASE_D = 0.16;
const LAMP_BASE_T = 0.04;
const LAMP_ARM1_ANGLE = (80 * Math.PI) / 180;
const LAMP_ARM1_LEN = 0.95;
const LAMP_ARM2_ANGLE = (-35 * Math.PI) / 180;
const LAMP_ARM2_LEN = 0.34;
/** The shade's rim radius and its height from rim to apex. */
const SHADE_RADIUS = 0.1;
const SHADE_TALL = 0.13;

/** The cable coil on the lower shelf under the box: its centre and radius. */
const COIL_A = 0.4;
const COIL_D = 0.45;
const COIL_RADIUS = 0.07;

/**
 * The Y of three glowing tubes, two arms up and out and the stem straight
 * down, meeting at a small round hub. Each tube is a warm glass that
 * always shows (`s.signal`) with `TUBE_Y.steps` lights in front of it on
 * the chase bank, group 0 at the far end: the light runs in from all three
 * ends at once and flashes on the hub, group 7. At its far end a tube
 * plugs into a brass terminal on the board behind, with an orange boot and
 * a yellow cable.
 */
function tubeY(k: Kit, kitAt: KitAt, s: Surfaces, top: number): void {
  const Y = TUBE_Y;
  const plain = (tint: Rgb) => s.tinted(tint, LAYER.decal);
  const am = TUBE_BOX.a;
  const hm = top + Y.h;
  const board = TUBE_BOX.d0 + TUBE_BOX.wall;
  k.extrude(discOutline(am, hm, Y.hubR, 12), board, Y.d1 + 0.016, s.dark);
  k.extrude(
    discOutline(am, hm, Y.hubR * 0.7, 10),
    Y.d1,
    Y.d1 + 0.026,
    s.blink(TUBE_AMBER, 7),
  );
  for (const [da, dh] of Y.ends) {
    const len = Math.hypot(da, dh);
    const angle = Math.atan2(dh, da);
    const bar = (from: number, to: number, width: number) =>
      tiltedBar(
        am + (Math.cos(angle) * (from + to)) / 2,
        hm + (Math.sin(angle) * (from + to)) / 2,
        angle,
        to - from,
        width,
      );
    k.extrude(bar(0, len, 0.01), Y.d0 - 0.008, Y.d0 + 0.004, s.dark);
    k.extrude(bar(0, len, Y.width), Y.d0, Y.d1, s.signal(TUBE_WARM));
    const [r0, r1] = [Y.hubR + 0.006, len - Y.terminalR - 0.004];
    const step = (r1 - r0) / Y.steps;
    for (let i = 0; i < Y.steps; i++) {
      const far = r1 - i * step;
      k.extrude(
        bar(far - step + 0.004, far, Y.width * 0.42),
        Y.d1 - 0.004,
        Y.d1 + 0.012,
        s.blink(TUBE_AMBER, i),
      );
    }
    const [ta, th] = [am + da, hm + dh];
    k.extrude(
      discOutline(ta, th, Y.terminalR, 14),
      board,
      Y.d0 - 0.03,
      plain(TERMINAL_BRASS),
    );
    k.extrude(
      bar(len - 0.022, len + 0.016, 0.037),
      Y.d0 - 0.034,
      Y.d1 + 0.016,
      plain(BOOT_ORANGE),
    );
    // The cable: out of the boot, round and back into the board.
    const side = da < 0 ? 1 : -1;
    const run: [number, number, number][] = [
      [ta, Y.d1, th],
      [ta - side * 0.034, Y.d1 - 0.005, th - 0.022],
      [ta - side * 0.036, Y.d1 - 0.03, th - (dh > 0 ? 0.075 : 0.03)],
      [ta - side * 0.012, board + 0.01, th - (dh > 0 ? 0.095 : 0.036)],
    ];
    for (let i = 0; i + 1 < run.length; i++) {
      const [p, q] = [run[i], run[i + 1]];
      if (p && q) strut(kitAt, ORIGIN, p, q, 0.011, plain(CABLE_YELLOW));
    }
  }
}

/**
 * One warning label (`MARKS.benchLabels`): a strip of red tape centred on
 * `(am, hm)`, `TAPE_TALL` high and one `TAPE_PX` longer than its text at
 * each end, stuck to a face at depth `face` one `DECAL_LIFT` proud, and
 * the text in `LABEL_INK` one more `DECAL_LIFT` proud, set by `markLines`
 * at `TAPE_PX` (C17's sticker). `back` gives the tape a body behind it,
 * for the one that spans the open window.
 */
function tapeLabel(
  k: Kit,
  s: Surfaces,
  text: string,
  am: number,
  hm: number,
  face: number,
  back = false,
): void {
  const cols = textRows(text)[0]?.length ?? 0;
  const half = ((cols + 2) * TAPE_PX) / 2;
  const h0 = hm - TAPE_TALL / 2;
  const h1 = hm + TAPE_TALL / 2;
  if (back)
    k.box(am - half, am + half, face - 0.014, face - 0.003, h0, h1, s.dark);
  k.panel(
    am - half,
    am + half,
    face + DECAL_LIFT,
    h0,
    h1,
    s.tinted(LABEL_TAPE),
  );
  markLines(
    k,
    text,
    [am - half + TAPE_PX, am + half - TAPE_PX, h0 + TAPE_PX, h1 - TAPE_PX],
    face + 2 * DECAL_LIFT,
    s.tinted(LABEL_INK),
  );
}

/** A rectangle with rounded corners about `(am, hm)`, counter-clockwise from its right side: `n` steps a corner. */
function roundedRect(
  am: number,
  hm: number,
  half: number,
  tall: number,
  r: number,
  n: number,
): [number, number][] {
  return [0, 1, 2, 3].flatMap((q) => {
    const [sa, sh] = [q === 0 || q === 3 ? 1 : -1, q < 2 ? 1 : -1];
    return Array.from({ length: n + 1 }, (_, i): [number, number] => {
      const t = ((q + i / n) * Math.PI) / 2;
      return [
        am + sa * (half - r) + r * Math.cos(t),
        hm + sh * (tall - r) + r * Math.sin(t),
      ];
    });
  });
}

/**
 * The metal box on the bench: a grey case taller than wide, open to the
 * front behind a plate that stands out round it, and in the plate a window
 * with a thick black rubber round it, its corners rounded. Its three
 * labels (`tapeLabel`) sit as the original's do: one across the window
 * over the stem, two over the window. On top a wide silver elbow and a
 * thin line with blue nuts, a second elbow on its right side between two
 * clasps, and three small switches on its left.
 */
function tubeBox(k: Kit, kitAt: KitAt, s: Surfaces, top: number): void {
  const B = TUBE_BOX;
  const plain = (tint: Rgb) => s.tinted(tint, LAYER.decal);
  const grey = plain(BOX_GREY);
  const black = plain(BOX_BLACK);
  const silver = plain(PIPE_SILVER);
  const [a0, a1] = [B.a - B.half, B.a + B.half];
  const roof = top + B.tall;
  k.box(
    a0 + B.wall,
    a1 - B.wall,
    B.d0,
    B.d0 + B.wall,
    top + B.wall,
    roof - B.wall,
    black,
  );
  for (const [w0, w1] of [
    [a0, a0 + B.wall],
    [a1 - B.wall, a1],
  ] as const)
    k.box(w0, w1, B.d0 - 0.001, B.d1, top, roof - B.wall, grey);
  k.box(a0, a1, B.d0 - 0.001, B.d1, roof - B.wall, roof, grey);
  k.box(a0 + B.wall, a1 - B.wall, B.d0, B.d1, top, top + B.wall, black);

  // The plate, in four pieces round its opening, and the rubber on it.
  const P = B.plate;
  const W = B.window;
  const [p0, p1] = [B.a - P.half, B.a + P.half];
  const [w0, w1] = [B.a - W.half, B.a + W.half];
  k.box(p0, p1, B.d1, P.d, top, top + W.h0, grey);
  k.box(p0, p1, B.d1, P.d, top + W.h1, top + P.top, grey);
  k.box(p0, w0, B.d1, P.d, top + W.h0, top + W.h1, grey);
  k.box(w1, p1, B.d1, P.d, top + W.h0, top + W.h1, grey);
  const G = B.gasket;
  const hm = top + (W.h0 + W.h1) / 2;
  const tall = (W.h1 - W.h0) / 2;
  const ring = (grow: number) =>
    roundedRect(B.a, hm, W.half + grow, tall + grow, G.r + grow, 4);
  // Four rings of points: the rubber's outer foot, its two front edges and its inner foot.
  const front = P.d + G.proud;
  const rings = (
    [
      [0.016, P.d - 0.002],
      [0.008, front],
      [0.022 - G.wide, front],
      [0.014 - G.wide, B.d1],
    ] as const
  ).map(([grow, d]) => ring(grow).map(([a, h]): P3 => [a, d, h]));
  for (let i = 0; i + 1 < rings.length; i++) {
    const [outer = [], inner = []] = [rings[i], rings[i + 1]];
    outer.forEach((p, j) => {
      const n = (j + 1) % outer.length;
      const [q, r, t] = [outer[n], inner[n], inner[j]];
      if (q && r && t) quadFace(k, p, q, r, t, black);
    });
  }

  tubeY(k, kitAt, s, top);
  const [low = "", ...high] = MARKS.benchLabels;
  tapeLabel(k, s, low, B.a, top + B.tapes.low, front, true);
  high.forEach((text, i) =>
    tapeLabel(k, s, text, B.a, top + (B.tapes.high[i] ?? 0), P.d),
  );

  // The wide elbow on top, bent to the left, and the thin line beside it.
  const [ea, ed] = [B.a - 0.02, B.d0 + 0.13];
  k.cylinder(ea, ed, roof, roof + 0.03, 0.075, 14, silver);
  k.cylinder(ea, ed, roof + 0.03, roof + 0.075, 0.06, 14, silver);
  k.lathe(
    ea,
    ed,
    [
      [0.06, roof + 0.075],
      [0.055, roof + 0.105],
      [0.035, roof + 0.13],
      [0, roof + 0.137],
    ],
    14,
    silver,
  );
  k.cylinderAlong(ea - 0.13, ea, ed, roof + 0.077, 0.058, 14, silver);
  k.cylinderAlong(ea - 0.155, ea - 0.13, ed, roof + 0.077, 0.068, 14, silver);
  k.cylinderAlong(ea - 0.16, ea - 0.15, ed, roof + 0.077, 0.05, 14, black);
  const la = B.a + 0.15;
  k.cylinder(la, ed, roof, roof + 0.11, 0.012, 8, silver);
  for (const h of [0.012, 0.075])
    k.cylinder(la, ed, roof + h, roof + h + 0.022, 0.02, 6, plain(NUT_BLUE));
  k.cylinderAlong(la - 0.01, la + 0.05, ed, roof + 0.115, 0.013, 8, silver);

  // The right side: a second elbow and two clasps; the left: three switches.
  const [sd, sh] = [B.d0 + 0.15, top + 0.3];
  k.cylinderAlong(a1, a1 + 0.02, sd, sh, 0.06, 12, silver);
  k.cylinderAlong(a1 + 0.02, a1 + 0.08, sd, sh, 0.045, 12, silver);
  k.lathe(
    a1 + 0.08,
    sd,
    [
      [0.045, sh],
      [0.038, sh + 0.028],
      [0, sh + 0.045],
    ],
    12,
    silver,
  );
  k.cylinder(a1 + 0.08, sd, sh - 0.075, sh, 0.045, 12, silver);
  k.cylinder(a1 + 0.08, sd, sh - 0.09, sh - 0.075, 0.053, 12, silver);
  for (const h of [0.12, 0.5]) {
    k.box(
      a1,
      a1 + 0.016,
      B.d1 - 0.09,
      B.d1 - 0.004,
      top + h - 0.03,
      top + h + 0.03,
      s.metal,
    );
    k.box(
      a1 + 0.014,
      a1 + 0.024,
      B.d1 - 0.06,
      B.d1 - 0.012,
      top + h - 0.015,
      top + h + 0.015,
      s.metal,
    );
  }
  for (const h of [0.2, 0.28, 0.36]) {
    k.box(
      a0 - 0.006,
      a0,
      sd - 0.05,
      sd + 0.05,
      top + h - 0.016,
      top + h + 0.016,
      s.tinted(LABEL_TAPE),
    );
    k.cylinderAlong(a0 - 0.03, a0, sd + 0.07, top + h, 0.009, 6, s.metal);
  }
}

/**
 * The wall over the bench's free end: a sketch of the Y pinned to the
 * board, three circles joined by lines, and a few tools on their hooks.
 */
function benchWall(k: Kit, s: Surfaces, top: number): void {
  const paper = s.tinted(SKETCH_PAPER, LAYER.decal);
  const ink = s.tinted(BOX_BLACK, LAYER.decal);
  const board = 0.03;
  const [am, hm] = [-0.72, top + 0.31];
  k.extrude(
    tiltedBar(am, hm, 0.06, 0.2, 0.25),
    board - 0.002,
    board + 0.012,
    paper,
  );
  const face = board + 0.012;
  for (const [da, dh] of [
    [-0.055, 0.055],
    [0.055, 0.06],
    [0.004, -0.075],
  ] as const) {
    const angle = Math.atan2(dh, da);
    const len = Math.hypot(da, dh);
    k.extrude(
      tiltedBar(am + da * 0.45, hm + dh * 0.45, angle, len * 0.9, 0.006),
      face,
      face + 0.008,
      ink,
    );
    k.extrude(discOutline(am + da, hm + dh, 0.018, 10), face, face + 0.01, ink);
    k.extrude(
      discOutline(am + da, hm + dh, 0.011, 10),
      face,
      face + 0.02,
      paper,
    );
  }
  const red = s.tinted(STATUS_RED, LAYER.decal);
  k.cylinderAlong(
    am - 0.006,
    am + 0.006,
    face + 0.004,
    hm + 0.108,
    0.008,
    6,
    red,
  );

  // A spanner, a hammer and two screwdrivers, hung by their heads.
  const hang = (a: number, h0: number, h1: number, half: number, sf: Surface) =>
    k.box(a - half, a + half, board, board + 0.016, top + h0, top + h1, sf);
  hang(-0.5, 0.16, 0.38, 0.011, s.metal);
  hang(-0.5, 0.38, 0.41, 0.024, s.metal);
  hang(-0.5, 0.13, 0.16, 0.02, s.metal);
  hang(-0.41, 0.14, 0.36, 0.011, s.tinted(PAD_RUBBER));
  hang(-0.41, 0.36, 0.4, 0.045, s.dark);
  for (const [a, sf] of [
    [-0.33, red],
    [-0.27, s.tinted(CABLE_YELLOW, LAYER.decal)],
  ] as const) {
    hang(a, 0.3, 0.4, 0.013, sf);
    hang(a, 0.17, 0.3, 0.005, s.metal);
  }
}

/**
 * The soldering lamp: a weighted base, a long arm rising steeply to a
 * knuckle near the top, a short second arm reaching forward and down, and
 * a cone shade hanging from it, its wide rim at the bottom and its apex at
 * the arm (a `lathe` from the bottom up for the outside and from the top
 * down for the inside, so it reads from below too), with a socket and a
 * warm bulb inside the rim glowing down (`s.signal`).
 */
function solderingLamp(k: Kit, kitAt: KitAt, s: Surfaces, top: number): void {
  const baseTop = top + LAMP_BASE_T;
  k.bevelBox(
    LAMP_A - 0.06,
    LAMP_A + 0.06,
    LAMP_BASE_D - 0.08,
    LAMP_BASE_D + 0.08,
    top,
    baseTop,
    0.01,
    s.dark,
  );
  const j1d = LAMP_BASE_D + LAMP_ARM1_LEN * Math.cos(LAMP_ARM1_ANGLE);
  const j1h = baseTop + LAMP_ARM1_LEN * Math.sin(LAMP_ARM1_ANGLE);
  const j2d = j1d + LAMP_ARM2_LEN * Math.cos(LAMP_ARM2_ANGLE);
  const j2h = j1h + LAMP_ARM2_LEN * Math.sin(LAMP_ARM2_ANGLE);
  const arm = (
    d0: number,
    h0: number,
    d1: number,
    h1: number,
    angle: number,
    len: number,
  ) =>
    profileAlong(
      kitAt,
      ORIGIN,
      tiltedBar((d0 + d1) / 2, (h0 + h1) / 2, angle, len, 0.025),
      LAMP_A - 0.012,
      LAMP_A + 0.012,
      s.metal,
    );
  arm(LAMP_BASE_D, baseTop, j1d, j1h, LAMP_ARM1_ANGLE, LAMP_ARM1_LEN);
  arm(j1d, j1h, j2d, j2h, LAMP_ARM2_ANGLE, LAMP_ARM2_LEN);
  k.cylinderAlong(LAMP_A - 0.025, LAMP_A + 0.025, j1d, j1h, 0.02, 8, s.dark);

  const rim = j2h - SHADE_TALL;
  k.lathe(
    LAMP_A,
    j2d,
    [
      [SHADE_RADIUS, rim],
      [0.075, rim + 0.07],
      [0.03, j2h - 0.01],
      [0, j2h],
    ],
    10,
    s.dark,
  );
  k.lathe(
    LAMP_A,
    j2d,
    [
      [0, j2h - 0.012],
      [0.028, j2h - 0.022],
      [0.072, rim + 0.07],
      [SHADE_RADIUS - 0.004, rim],
    ],
    10,
    s.metal,
  );
  k.cylinder(LAMP_A, j2d, rim + 0.06, j2h - 0.01, 0.015, 6, s.dark);
  k.cylinder(
    LAMP_A,
    j2d,
    rim + 0.03,
    rim + 0.06,
    0.04,
    10,
    s.signal(LAMP_WARM),
  );
}

/**
 * The tube bench: `workbench` at the catalogue surface's height. On its
 * right part the metal box with its window, its warning labels on red tape
 * and the tube Y inside (`tubeBox`); on the wall behind a pinned sketch and
 * hung tools (`benchWall`); left of the box a small tool box and a
 * screwdriver on the top; the soldering lamp (`solderingLamp`) reaching
 * over the middle; and a coil of cable lying on the lower shelf with its
 * lead rising into the slab under the box. The bench's left end, the
 * catalogue's surface, is left clear. Lights: the chase bank runs along
 * the tubes in groups 0 to 6 and flashes on their hub in group 7, the
 * tubes' glass and the lamp's bulb are steady.
 */
const tubeBench: HeroRecipe = ({ k, kitAt, s, variant, kind }) => {
  const { hw, d1 } = heroHalf(kind, variant);
  const top = benchSurface(kind).h;
  workbench(k, s, hw, d1, top);
  tubeBox(k, kitAt, s, top);
  benchWall(k, s, top);
  solderingLamp(k, kitAt, s, top);

  k.bevelBox(-0.05, 0.07, 0.72, 0.84, top, top + 0.06, 0.008, s.dark);
  k.box(-0.26, -0.12, 0.655, 0.675, top, top + 0.015, s.metal);
  k.box(-0.12, -0.06, 0.65, 0.68, top, top + 0.028, s.tinted(STATUS_RED));

  for (const h of [SHELF_H1 + 0.012, SHELF_H1 + 0.036])
    k.ring(COIL_A, COIL_D, h, COIL_RADIUS, 0.012, 3, 8, s.dark, "up");
  k.cylinder(
    COIL_A + COIL_RADIUS,
    COIL_D,
    SHELF_H1 + 0.03,
    top - SLAB_THICK,
    0.01,
    6,
    s.dark,
  );
};

// --- The field pack ----------------------------------------------------

/** The pack's shell: a matte black. */
const PACK_BLACK: Rgb = [0.06, 0.06, 0.07];

/** The pack's frame, the cyclotron and the wand's barrel: bare aluminium. */
const FRAME_GREY: Rgb = ALUMINIUM;

/** The wand's body: a mid grey. */
export const WAND_GREY: Rgb = [0.42, 0.43, 0.45];

/** The cyclotron's four lights: a deep red behind red lenses. */
const CYCLOTRON_RED: Rgb = [0.75, 0.08, 0.08];

/** The power cell's column of lights: a clear blue. */
const CELL_BLUE: Rgb = [0.15, 0.35, 0.85];

/** The wand's tip: a small orange light. */
export const TIP_ORANGE: Rgb = [0.95, 0.6, 0.2];

/** The pack body's size: width, depth (back to front) and height. */
export const PACK_W = 0.4;
export const PACK_D = 0.24;
const PACK_H = 0.68;

/** The frame's bar side and its bottom plate's thickness. */
const FRAME_T = 0.03;
const PLATE_H = 0.025;
/**
 * Where the frame's uprights stand along `a`: behind the body, a little
 * wider than it, so the grey frame shows past both its sides.
 */
const FRAME_A = PACK_W / 2 + 0.005;
/** How far the frame's uprights rise over the body's top. */
const FRAME_OVER = 0.02;

/** How far v0's body top leans back of its bottom, in metres. */
const PACK_LEAN = 0.08;

/** The rack's deck and its posts (v1). */
const RACK_DECK_T = 0.03;
const RACK_HALF_A = 0.3;
const RACK_HALF_D = 0.22;
const RACK_POST_A = 0.28;
const RACK_POST_D = 0.2;
const RACK_RAIL_H = 0.25;

/** v0's easel: its front legs' feet along `a`, and its back struts' feet in `d`. */
const EASEL_FOOT_A = 0.32;
const EASEL_FOOT_D = -0.32;

/** The wand's length, gunbox to tip, and where its axis stands off the body's side. */
const WAND_LEN = 0.5;
const WAND_OFF = 0.065;
/** How far under the body's top the hanging wand's top stands. */
const WAND_DROP = 0.04;
/** The wand's gunbox's height. */
const WAND_BOX = 0.17;

/** The ribbed hose's radius, its ribs' radius and their spacing along the hose. */
const HOSE_RADIUS = 0.02;
const RIB_RADIUS = 0.027;
const RIB_PITCH = 0.06;

/**
 * The field pack's shape at one variant: where the body's bottom is, how
 * far it leans back at a height, and so the depth of its front and back
 * faces at any height (`front(h)`, `back(h)`), which every part built
 * against a face reads so it touches it exactly where it is built.
 */
interface PackPose {
  plate: number;
  bottom: number;
  top: number;
  lean(h: number): number;
  front(h: number): number;
  back(h: number): number;
}

/**
 * The pose of variant `variant` under the catalogue top `top`: in both the
 * frame's plate sits so the frame's top reaches `top`; v0 leans back on its
 * easel, v1 stands upright on its rack.
 */
function packPose(variant: number, top: number): PackPose {
  const plate = top - FRAME_OVER - PACK_H - PLATE_H;
  const bottom = plate + PLATE_H;
  const lean = (h: number) =>
    variant === 0 ? (PACK_LEAN * (h - bottom)) / PACK_H : 0;
  return {
    plate,
    bottom,
    top: bottom + PACK_H,
    lean,
    front: (h) => PACK_D / 2 - lean(h),
    back: (h) => -PACK_D / 2 - lean(h),
  };
}

/**
 * The body and its own grey frame: the black body (an upright bevelled
 * box, or v0's leaning parallelogram through `profileAlong`) standing on
 * the frame's bottom plate, two uprights behind its back following its
 * lean, a top bar joining them over the body and a middle bar.
 */
function packBody(k: Kit, kitAt: KitAt, s: Surfaces, p: PackPose): void {
  const shell = s.tinted(PACK_BLACK);
  const grey = s.tinted(FRAME_GREY);
  if (p.lean(p.top) === 0)
    k.bevelBox(
      -PACK_W / 2,
      PACK_W / 2,
      -PACK_D / 2,
      PACK_D / 2,
      p.bottom,
      p.top,
      HOUSING_BEVEL,
      shell,
    );
  else
    profileAlong(
      kitAt,
      ORIGIN,
      [
        [p.back(p.bottom), p.bottom],
        [p.front(p.bottom), p.bottom],
        [p.front(p.top), p.top],
        [p.back(p.top), p.top],
      ],
      -PACK_W / 2,
      PACK_W / 2,
      shell,
    );
  k.box(
    -PACK_W / 2 - 0.01,
    PACK_W / 2 + 0.01,
    p.back(p.bottom) - FRAME_T,
    p.front(p.bottom) - 0.02,
    p.plate,
    p.bottom,
    grey,
  );
  const frameTop = p.top + FRAME_OVER;
  const strip = (h0: number, h1: number, a0: number, a1: number) =>
    profileAlong(
      kitAt,
      ORIGIN,
      [
        [p.back(h0) - FRAME_T, h0],
        [p.back(h0), h0],
        [p.back(h1), h1],
        [p.back(h1) - FRAME_T, h1],
      ],
      a0,
      a1,
      grey,
    );
  const ua = FRAME_A;
  for (const a of [-ua, ua])
    strip(p.bottom, frameTop, a - FRAME_T / 2, a + FRAME_T / 2);
  strip(frameTop - FRAME_T, frameTop, -ua - FRAME_T / 2, ua + FRAME_T / 2);
  const mid = p.bottom + PACK_H * 0.45;
  strip(mid, mid + FRAME_T, -ua, ua);
}

/** The cyclotron's housing: a black a shade lighter than the shell. */
const CYCLOTRON_BLACK: Rgb = [0.11, 0.11, 0.12];

/** The pack's fittings (gearbox, N-filter, power cell housing): a dark grey. */
const FITTING_GREY: Rgb = [0.17, 0.17, 0.18];

/** The crank knob's copper coil. */
export const COPPER: Rgb = [0.72, 0.45, 0.2];

/** The gearbox's warning plate: a red orange, its letters too small to set. */
export const WARNING_PLATE: Rgb = [0.85, 0.32, 0.18];

/** The cyclotron's label on the bumper: a clear blue. */
const LABEL_BLUE: Rgb = [0.2, 0.42, 0.8];

/** The frame's straps: an olive green webbing. */
export const STRAP_OLIVE: Rgb = [0.3, 0.33, 0.2];

/** The thin wires and tubes: the red wire, the blue and the yellow tube. */
export const WIRE = {
  red: [0.8, 0.1, 0.1],
  blue: [0.2, 0.4, 0.9],
  yellow: [0.95, 0.8, 0.15],
} as const satisfies Record<string, Rgb>;

/** The ribbon cable's stripes, side by side. */
export const RIBBON: readonly Rgb[] = [
  [0.8, 0.2, 0.2],
  [0.95, 0.6, 0.15],
  [0.95, 0.85, 0.2],
  [0.3, 0.7, 0.3],
  [0.25, 0.45, 0.85],
  [0.6, 0.35, 0.75],
];

/** The wand's clippard valves: a blue one and a silver one. */
const VALVE_BLUE: Rgb = [0.2, 0.45, 0.85];

/** The wand's bar graph, bottom to top: green, then yellow, then red. */
const BAR_GRAPH: readonly Rgb[] = [
  [0.2, 0.75, 0.3],
  [0.2, 0.75, 0.3],
  [0.2, 0.75, 0.3],
  [0.9, 0.8, 0.2],
  [0.9, 0.8, 0.2],
  [0.85, 0.2, 0.15],
];

/**
 * The cyclotron, in metres: its centre `a` and its centre's height over
 * the body's bottom; its housing's steps `[radius, how far its face stands
 * out of the body's face]`, the outer ring, the inner ring the lenses sit
 * on and the round lid; the lenses' ring radius, their bezels' radius and
 * their own.
 */
export const CYCLOTRON = {
  a: 0,
  h: 0.175,
  steps: [
    [0.175, 0.04],
    [0.155, 0.06],
    [0.085, 0.075],
  ],
  ring: 0.12,
  bezel: 0.03,
  lens: 0.021,
} as const;

/**
 * The bumper across the cyclotron's lower half: its half length along
 * `a`, its heights under the cyclotron's centre and how far it stands
 * out of the body's face.
 */
export const BUMPER = { half: 0.215, h: [-0.06, -0.015], out: 0.095 } as const;

/**
 * One cable on the pack's face, as `[a, h, out]` points: `out` how far its
 * middle stands off the face it lies on at that point. `width` its width
 * and its depth.
 */
interface PackCable {
  pts: readonly (readonly [number, number, number])[];
  width: number;
}

/**
 * The details on the body's front face (the side that faces the room,
 * the pack's back as worn), as the replicas place them, seen from the
 * room with `-a` on the left:
 * - the cyclotron low on it: a large round housing in three steps, its
 *   four red lenses in dark bezels at its diagonals (chase groups 0, 2, 4
 *   and 6 in order round the ring) round the round lid;
 * - the bumper across its lower half with the copper crank knob and the
 *   blue label;
 * - the power cell at the upper left, its housing ribbed down its left
 *   edge, a column of eight blue lights in it (chase groups 0 to 7,
 *   bottom to top), and the ion arm under it down the left edge, ending
 *   in the round shock mount;
 * - the booster frame rising in the middle with the booster tube at its
 *   top; the gearbox in the middle with its warning plate; the N-filter
 *   at the top right with its vent slots and grey knob; the synchronous
 *   generator over the cyclotron on the right; two filler tubes and the
 *   red-banded gas cylinder on the left over the cyclotron;
 * - the rainbow ribbon cable from the power cell down to the cyclotron,
 *   the black corrugated hose from the N-filter down to the generator, a
 *   red wire round the cyclotron's rim, a blue tube looping at the top and
 *   a yellow one down the booster frame's side into a filler tube.
 */
function packFace(k: Kit, kitAt: KitAt, s: Surfaces, p: PackPose): void {
  const grey = s.tinted(FRAME_GREY);
  const black = s.tinted(PACK_BLACK);
  const fitting = s.tinted(FITTING_GREY);
  const b = p.bottom;
  /**
   * A slab on the face from `a0` to `a1` and `h0` to `h1`, its back sunk
   * a little into the body (a black one less deep, so where one reaches
   * past the body its back shares no plane with its neighbour's) and its
   * front `t` out of the face, following the face's lean.
   */
  const slab = (
    a0: number,
    a1: number,
    h0: number,
    h1: number,
    t: number,
    surf: Surface,
  ) => {
    const sunk = surf === black ? 0.002 : 0.004;
    profileAlong(
      kitAt,
      ORIGIN,
      [
        [p.front(h0) - sunk, h0],
        [p.front(h0) + t, h0],
        [p.front(h1) + t, h1],
        [p.front(h1) - sunk, h1],
      ],
      a0,
      a1,
      surf,
    );
  };
  /** A round puck facing the room at `(a, h)`, `t` out of the face. */
  const puck = (
    a: number,
    h: number,
    r: number,
    t: number,
    sides: number,
    surf: Surface,
  ) =>
    k.extrude(
      discOutline(a, h, r, sides),
      p.front(h + r) - 0.004,
      p.front(h) + t,
      surf,
    );

  // The cyclotron: its steps, the lenses in their bezels, the bumper.
  const C = CYCLOTRON;
  const cycH = b + C.h;
  let face = 0;
  C.steps.forEach(([r, out], i) => {
    const d0 = i === 0 ? p.front(cycH + r) - 0.004 : face;
    face = p.front(cycH) + out;
    k.extrude(
      discOutline(C.a, cycH, r, i === 2 ? 12 : 16),
      d0,
      face,
      s.tinted(i === 1 ? shade(CYCLOTRON_BLACK, 0.75) : CYCLOTRON_BLACK),
    );
  });
  const lensFace = p.front(cycH) + (C.steps[1]?.[1] ?? 0);
  [45, 315, 225, 135].forEach((deg, i) => {
    const t = (deg * Math.PI) / 180;
    const la = C.a + C.ring * Math.cos(t);
    const lh = cycH + C.ring * Math.sin(t);
    k.extrude(
      discOutline(la, lh, C.bezel, 10),
      lensFace,
      lensFace + 0.006,
      s.dark,
    );
    k.extrude(
      discOutline(la, lh, C.lens, 8),
      lensFace,
      lensFace + 0.014,
      s.blink(CYCLOTRON_RED, 2 * i),
    );
  });
  const B = BUMPER;
  const [bh0, bh1] = [cycH + B.h[0], cycH + B.h[1]];
  const bumperFront = p.front(cycH) + B.out;
  k.bevelBox(
    -B.half,
    B.half,
    p.front(bh1) - 0.004,
    bumperFront,
    bh0,
    bh1,
    0.006,
    black,
  );
  const knobA = -0.07;
  const knobH = (bh0 + bh1) / 2;
  const knob = kitAt(yawed(ORIGIN, knobA, 0, Math.PI / 2));
  knob.cylinderAlong(
    bumperFront - 0.004,
    bumperFront + 0.035,
    0,
    knobH,
    0.018,
    8,
    s.tinted(COPPER),
  );
  for (const at of [0.008, 0.018, 0.028])
    knob.cylinderAlong(
      bumperFront + at - 0.003,
      bumperFront + at + 0.003,
      0,
      knobH,
      0.022,
      8,
      s.tinted(shade(COPPER, 0.8)),
    );
  knob.cylinderAlong(
    bumperFront + 0.035,
    bumperFront + 0.042,
    0,
    knobH,
    0.012,
    8,
    grey,
  );
  k.panel(
    0.05,
    0.14,
    bumperFront + DECAL_LIFT,
    bh0 + 0.01,
    bh1 - 0.01,
    s.tinted(LABEL_BLUE),
  );

  // The power cell: its housing, its ribbed left edge and its lights.
  const cellA0 = -0.19;
  const cellA1 = -0.09;
  const cellH0 = b + 0.37;
  const cellH1 = b + 0.63;
  const cellT = 0.035;
  slab(cellA0, cellA1, cellH0, cellH1, cellT, fitting);
  for (let i = 0; i < 6; i++) {
    const h = cellH0 + 0.02 + i * 0.04;
    slab(cellA0 - 0.006, cellA0 + 0.02, h, h + 0.018, cellT + 0.008, black);
  }
  const cells = 8;
  const pitch = (cellH1 - cellH0 - 0.02) / cells;
  for (let i = 0; i < cells; i++) {
    const h = cellH0 + 0.01 + i * pitch;
    const d = p.front(h + pitch / 2) + cellT + DECAL_LIFT;
    k.panel(
      cellA0 + 0.035,
      cellA1 - 0.015,
      d,
      h + 0.006,
      h + pitch - 0.006,
      s.blink(CELL_BLUE, i),
    );
  }

  // The ion arm down the left edge under the cell, and its shock mount.
  slab(-0.206, -0.178, b + 0.2, cellH0 + 0.02, 0.05, black);
  const mountH = b + 0.215;
  kitAt(yawed(ORIGIN, -0.192, 0, Math.PI / 2)).cylinderAlong(
    p.front(mountH) + 0.04,
    p.front(mountH) + 0.07,
    0,
    mountH,
    0.022,
    8,
    grey,
  );

  // The booster frame, two rails and four rungs, and its tube on top.
  const topH = p.top;
  for (const a of [-0.075, -0.025])
    slab(a, a + 0.01, b + 0.36, topH - 0.02, 0.03, grey);
  for (let i = 0; i < 4; i++) {
    const h = b + 0.4 + i * 0.06;
    slab(-0.075, -0.015, h, h + 0.012, 0.022, grey);
  }
  k.cylinder(
    -0.045,
    p.front(topH - 0.06) + 0.035,
    topH - 0.13,
    topH - 0.005,
    0.03,
    10,
    fitting,
  );

  // The gearbox and its plate; the N-filter, its vents and its knob.
  slab(-0.005, 0.13, b + 0.43, b + 0.56, 0.05, fitting);
  slab(0.01, 0.115, b + 0.46, b + 0.53, 0.054, s.tinted(WARNING_PLATE));
  slab(0.02, 0.17, topH - 0.12, topH - 0.01, 0.045, fitting);
  for (let i = 0; i < 4; i++) {
    const a = 0.05 + i * 0.028;
    slab(a, a + 0.01, topH - 0.105, topH - 0.03, 0.047, black);
  }
  k.cylinder(
    0.13,
    p.front(topH) + 0.022,
    topH - 0.012,
    topH + 0.015,
    0.02,
    10,
    grey,
  );

  // The synchronous generator, the filler tubes and the gas cylinder.
  puck(0.14, b + 0.395, 0.04, 0.03, 12, fitting);
  puck(0.14, b + 0.395, 0.016, 0.045, 8, grey);
  for (const a of [-0.07, -0.025]) puck(a, b + 0.39, 0.018, 0.05, 8, black);
  const gasD = p.front(b + 0.39) + 0.012;
  k.cylinder(0.04, gasD, b + 0.36, b + 0.425, 0.016, 8, black);
  k.cylinder(0.04, gasD, b + 0.38, b + 0.405, 0.018, 8, s.tinted(WIRE.red));

  // The cables.
  const cable = (c: PackCable, surf: Surface, along = 0) => {
    for (let i = 0; i + 1 < c.pts.length; i++) {
      const [a0, h0, o0] = c.pts[i] ?? [0, 0, 0];
      const [a1, h1, o1] = c.pts[i + 1] ?? [0, 0, 0];
      const len = Math.hypot(a1 - a0, h1 - h0);
      const [nx, nh] = [-(h1 - h0) / len, (a1 - a0) / len];
      const out = (o0 + o1) / 2;
      const d = p.front((h0 + h1) / 2) + out;
      k.extrude(
        tiltedBar(
          (a0 + a1) / 2 + nx * along,
          (h0 + h1) / 2 + nh * along,
          Math.atan2(h1 - h0, a1 - a0),
          len + c.width,
          c.width,
        ),
        d - c.width / 2,
        d + c.width / 2,
        surf,
      );
    }
  };
  const ribbon: PackCable = {
    pts: [
      [-0.12, cellH0 + 0.01, cellT + 0.006],
      [-0.165, b + 0.31, 0.03],
      [-0.165, b + 0.24, 0.045],
      [-0.12, b + 0.19, 0.064],
    ],
    width: 0.008,
  };
  RIBBON.forEach((c, i) =>
    cable(ribbon, s.tinted(c), (i - (RIBBON.length - 1) / 2) * 0.008),
  );
  const hose: PackCable = {
    pts: [
      [0.16, topH - 0.12, 0.04],
      [0.18, b + 0.5, 0.035],
      [0.175, b + 0.45, 0.035],
      [0.15, b + 0.42, 0.04],
    ],
    width: 0.024,
  };
  cable(hose, black);
  const rim: PackCable = {
    pts: [100, 70, 40, 15].map((deg): [number, number, number] => {
      const t = (deg * Math.PI) / 180;
      return [
        C.a + 0.165 * Math.cos(t),
        cycH + 0.165 * Math.sin(t),
        (C.steps[0]?.[1] ?? 0) + 0.003,
      ];
    }),
    width: 0.006,
  };
  cable(rim, s.tinted(WIRE.red));
  cable(
    {
      pts: [
        [-0.06, topH - 0.13, 0.04],
        [-0.03, topH - 0.17, 0.05],
        [0.0, topH - 0.15, 0.05],
        [0.02, topH - 0.1, 0.045],
      ],
      width: 0.008,
    },
    s.tinted(WIRE.blue),
  );
  cable(
    {
      pts: [
        [-0.084, topH - 0.14, 0.035],
        [-0.084, b + 0.425, 0.035],
        [-0.07, b + 0.405, 0.05],
      ],
      width: 0.007,
    },
    s.tinted(WIRE.yellow),
  );
}

/**
 * The frame's two olive shoulder straps, down the back of its uprights
 * from the top bar to the middle bar.
 */
function packStraps(kitAt: KitAt, s: Surfaces, p: PackPose): void {
  const olive = s.tinted(STRAP_OLIVE);
  // A little short of the bars at both ends, so no two share a plane.
  const h0 = p.bottom + PACK_H * 0.45 + 0.003;
  const h1 = p.top + FRAME_OVER - 0.003;
  for (const a of [-FRAME_A + 0.04, FRAME_A - 0.04])
    profileAlong(
      kitAt,
      ORIGIN,
      [
        [p.back(h0) - FRAME_T - 0.012, h0],
        [p.back(h0) - FRAME_T + 0.002, h0],
        [p.back(h1) - FRAME_T + 0.002, h1],
        [p.back(h1) - FRAME_T - 0.012, h1],
      ],
      a - 0.025,
      a + 0.025,
      olive,
    );
}

/**
 * The wand, hanging tip down on its axis `(a, d)` from `top`, as it rests
 * on the pack's gun mount: the grey gunbox on top with its black heat
 * sink and its bar graph facing the room, a blue and a silver clippard
 * valve on its outer side and the black top handle; the black front
 * handle jutting towards the room under it, the finned collar, the slim
 * barrel and the orange tip at the bottom (chase group 7); and a dark
 * socket on the gunbox's top, where the hose plugs in. `side` is the
 * outer side's sign along `a`.
 */
function wand(
  k: Kit,
  s: Surfaces,
  a: number,
  d: number,
  top: number,
  side: number,
): void {
  const box0 = top - WAND_BOX;
  k.box(
    a - 0.035,
    a + 0.035,
    d - 0.045,
    d + 0.045,
    box0,
    top,
    s.tinted(WAND_GREY),
  );
  for (let i = 0; i < 4; i++) {
    const h = box0 + 0.03 + i * 0.022;
    k.box(
      a - 0.03,
      a + 0.03,
      d + 0.045,
      d + 0.058,
      h,
      h + 0.01,
      s.tinted(PACK_BLACK),
    );
  }
  BAR_GRAPH.forEach((c, i) => {
    const h = box0 + 0.122 + i * 0.008;
    k.panel(
      a - 0.012,
      a + 0.012,
      d + 0.045 + DECAL_LIFT,
      h,
      h + 0.006,
      s.tinted(c),
    );
  });
  const out = a + side * 0.035;
  for (const [h, c] of [
    [box0 + 0.04, VALVE_BLUE],
    [box0 + 0.1, FRAME_GREY],
  ] as const)
    k.cylinder(
      out + side * 0.009,
      d - 0.032,
      h,
      h + 0.035,
      0.009,
      8,
      s.tinted(c),
    );
  k.box(
    Math.min(out, out + side * 0.03),
    Math.max(out, out + side * 0.03),
    d - 0.012,
    d + 0.012,
    box0 + 0.05,
    box0 + 0.15,
    s.tinted(PACK_BLACK),
  );
  k.box(
    a - 0.018,
    a + 0.018,
    d + 0.045,
    d + 0.11,
    box0 - 0.11,
    box0 - 0.03,
    s.tinted(PACK_BLACK),
  );
  k.cylinder(a, d, box0 - 0.05, box0, 0.032, 8, s.dark);
  for (const h of [box0 - 0.02, box0 - 0.042])
    k.cylinder(a, d, h, h + 0.008, 0.042, 6, s.dark);
  const tip = top - WAND_LEN;
  k.cylinder(a, d, tip + 0.02, box0 - 0.05, 0.017, 8, s.tinted(FRAME_GREY));
  k.cylinder(a, d, tip, tip + 0.02, 0.021, 8, s.blink(TIP_ORANGE, 7));
  k.cylinder(a, d, top, top + 0.03, 0.022, 6, s.dark);
}

/**
 * The beamline, the ribbed hose from the body's side (`side` the sign of
 * its `a`) to the wand's socket: a straight run out of the body along
 * `a` at `hSide`, an elbow, a ribbed run up or down beside the wand at
 * depth `dHose` to `hWand`, an elbow, and a short run along `d` into the
 * socket at `(aWand, dWand)`. Every piece starts where the last ends, so
 * the hose is one connected run.
 */
function ribbedHose(
  k: Kit,
  kitAt: KitAt,
  s: Surfaces,
  aWand: number,
  dWand: number,
  dHose: number,
  hSide: number,
  hWand: number,
  side: number,
): void {
  const hose = s.tinted(PACK_BLACK);
  k.cylinderAlong(
    aWand,
    side * (PACK_W / 2 - 0.02),
    dHose,
    hSide,
    HOSE_RADIUS,
    6,
    hose,
  );
  const [h0, h1] = hSide < hWand ? [hSide, hWand] : [hWand, hSide];
  k.cylinder(
    aWand,
    dHose,
    h0 - HOSE_RADIUS,
    h1 + HOSE_RADIUS,
    HOSE_RADIUS,
    6,
    hose,
  );
  const ribs = Math.floor((h1 - h0 - 0.04) / RIB_PITCH);
  for (let i = 1; i <= ribs; i++) {
    const h = h0 + 0.02 + i * RIB_PITCH - RIB_PITCH / 2;
    k.cylinder(
      aWand,
      dHose,
      h - 0.008,
      h + 0.008,
      RIB_RADIUS,
      6,
      s.dark,
      false,
    );
  }
  kitAt(yawed(ORIGIN, aWand, 0, Math.PI / 2)).cylinderAlong(
    dHose,
    dWand,
    0,
    hWand,
    HOSE_RADIUS,
    6,
    hose,
  );
}

/**
 * v0's easel: two front legs splayed out along `a` from under the frame's
 * plate down to the floor, with a crossbar between them, and two struts
 * from the frame's uprights, low on its back, down behind it, a foot pad
 * under every leg, so the leaning pack is propped at full height.
 */
function packV0Easel(k: Kit, kitAt: KitAt, s: Surfaces, p: PackPose): void {
  const grey = s.tinted(FRAME_GREY);
  const footH = 0.03;
  const legD1 = p.front(p.bottom) - 0.03;
  const legD0 = legD1 - FRAME_T;
  const topA = FRAME_A - 0.03;
  const legA = (h: number) =>
    topA + ((EASEL_FOOT_A - topA) * (p.plate - h)) / (p.plate - footH);
  for (const side of [-1, 1]) {
    const [a0, h0, a1, h1] = [side * topA, p.plate, side * EASEL_FOOT_A, footH];
    k.extrude(
      tiltedBar(
        (a0 + a1) / 2,
        (h0 + h1) / 2,
        Math.atan2(h1 - h0, a1 - a0),
        Math.hypot(a1 - a0, h1 - h0),
        0.025,
      ),
      legD0,
      legD1,
      grey,
    );
    k.cylinder(a1, (legD0 + legD1) / 2, 0, footH, 0.025, 8, s.dark);
  }
  const barH = p.plate * 0.4;
  k.cylinderAlong(
    -legA(barH),
    legA(barH),
    (legD0 + legD1) / 2,
    barH,
    0.012,
    6,
    grey,
  );
  const joinH = p.bottom + 0.35;
  const joinD = p.back(joinH) - FRAME_T;
  for (const a of [-FRAME_A, FRAME_A]) {
    profileAlong(
      kitAt,
      ORIGIN,
      tiltedBar(
        (joinD + EASEL_FOOT_D) / 2,
        (joinH + footH) / 2,
        Math.atan2(joinH - footH, joinD - EASEL_FOOT_D),
        Math.hypot(joinH - footH, joinD - EASEL_FOOT_D),
        0.025,
      ),
      a - FRAME_T / 2,
      a + FRAME_T / 2,
      grey,
    );
    k.cylinder(a, EASEL_FOOT_D, 0, footH, 0.025, 8, s.dark);
  }
}

/**
 * The gun mount: a ribbed grey clip on the body's side (`side` the sign of
 * its `a`), centred on depth `d`, that the hanging wand's gunbox (its
 * axis at `aWand`, its bottom at `base`) rests in.
 */
function wandMount(
  k: Kit,
  s: Surfaces,
  aWand: number,
  d: number,
  base: number,
  side: number,
): void {
  const mount0 = (side * PACK_W) / 2;
  const mount1 = aWand - side * 0.035;
  k.box(
    mount1,
    mount0,
    d - 0.06,
    d + 0.06,
    base + 0.02,
    base + 0.16,
    s.tinted(FRAME_GREY),
  );
  for (const h of [base + 0.04, base + 0.085, base + 0.13])
    k.box(
      mount1 + side * 0.006,
      mount0,
      d - 0.065,
      d + 0.065,
      h,
      h + 0.012,
      s.dark,
    );
}

/**
 * v1's rack: a deck the frame's plate stands on, four corner posts
 * (`cornerPosts`) down to the floor and two low rails joining them along
 * `a`.
 */
function packV1Rack(k: Kit, s: Surfaces, p: PackPose): void {
  const deck0 = p.plate - RACK_DECK_T;
  k.box(
    -RACK_HALF_A,
    RACK_HALF_A,
    -RACK_HALF_D,
    RACK_HALF_D,
    deck0,
    p.plate,
    s.metal,
  );
  cornerPosts(
    k,
    [-RACK_POST_A, RACK_POST_A],
    [-RACK_POST_D, RACK_POST_D],
    0.02,
    0,
    deck0,
    s.metal,
  );
  for (const d of [-RACK_POST_D, RACK_POST_D])
    k.box(
      -RACK_POST_A,
      RACK_POST_A,
      d - 0.015,
      d + 0.015,
      RACK_RAIL_H,
      RACK_RAIL_H + 0.03,
      s.metal,
    );
}

/**
 * The field pack: a matte black backpack unit on a grey metal frame of
 * its own with olive straps (`packBody`, `packStraps`), its front face
 * carrying the cyclotron with its bumper, the power cell, the ion arm,
 * the booster frame, the gearbox, the N-filter, the generator and the
 * cables (`packFace`), and the wand (`wand`) joined to the pack's right
 * side by the ribbed beamline (`ribbedHose`).
 *
 * Both variants stand the frame's top at the catalogue top (`heroHalf`),
 * with the wand hanging tip down on its gun mount on the body's right
 * side (`wandMount`), as on the original, and the hose rising from low
 * on that side to the socket on its gunbox. v0 leans back `PACK_LEAN` on
 * an A-frame easel (`packV0Easel`); v1 stands upright on a four-post rack
 * (`packV1Rack`).
 *
 * The kind's bank is chase, which lights one group of eight at a time in
 * order: one dot climbs the power cell's whole column each cycle (light i
 * is group i, bottom to top), while the cyclotron's light goes round its
 * ring once (groups 0, 2, 4 and 6, a dark step between lenses), and the
 * wand's tip flashes with the column's top step (group 7).
 */
const fieldPack: HeroRecipe = ({ k, kitAt, s, variant, kind }) => {
  const p = packPose(variant, heroHalf(kind, variant).top);
  const side = 1;
  const aWand = side * (PACK_W / 2 + WAND_OFF + 0.035);
  const top = p.top - WAND_DROP;
  const dWand = -p.lean(top - WAND_LEN / 2);
  packBody(k, kitAt, s, p);
  packStraps(kitAt, s, p);
  packFace(k, kitAt, s, p);
  if (variant === 0) packV0Easel(k, kitAt, s, p);
  else packV1Rack(k, s, p);
  wandMount(k, s, aWand, dWand, top - WAND_BOX, side);
  wand(k, s, aWand, dWand, top, side);
  ribbedHose(
    k,
    kitAt,
    s,
    aWand,
    dWand,
    dWand - 0.07,
    p.bottom + 0.12,
    top + 0.015,
    side,
  );
};

/** The workshop kinds' recipes. */
export const WORKSHOP_RECIPES = {
  "core-wall": coreWall,
  "gun-rack": gunRack,
  "gun-bench": gunBench,
  "tube-bench": tubeBench,
  "field-pack": fieldPack,
} satisfies Record<
  Extract<
    HeroKind,
    "core-wall" | "gun-rack" | "gun-bench" | "tube-bench" | "field-pack"
  >,
  HeroRecipe
>;
