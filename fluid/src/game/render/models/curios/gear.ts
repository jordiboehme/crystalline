/**
 * The gear curios' recipes (2.6b): the light sword (lying in its cradle,
 * or lit upright in its stand in blue or green), the green pistol, the pink
 * gadget (alone or in a cluster) and the winged meter. Colours and helpers
 * stay in this file, which imports only `common.ts` of the curio batches.
 *
 * Each follows its original's shape closely and copies no name or marking:
 * - The sword's hilt is a long thin chrome tube with a flared emitter and
 *   two clip tabs at its top, a small glass eye below them, a flat clamp
 *   box on the upper third carrying a gold ribbed strip and
 *   a round red button, a screw on its side, black rings, seven black
 *   grip ribs round the lower half and a bottom cap with a small D-ring
 *   (`hilt`). Lying, it rests in a low dark cradle whose two forks rise to
 *   the curio's top; upright, it stands pommel down in a round dark stand
 *   with its lit blade standing on the emitter. The blade is a mover of its
 *   own (`bladeMovers`), so it can go in and out. The blade and its rounded
 *   tip are one `lathe`, so the whole blade touches the emitter (the glow
 *   check's host).
 * - The pistol is a flat light grey box that goes over into a round grip
 *   angled down and back, with three green lenses in a dark recess of its
 *   slanted front, a tall dome of glowing green fluid upright on its top in
 *   a round collar, a red display behind that and a black dial at the back
 *   edge; a small stand under its front holds it level.
 * - The gadget is a skin-coloured drum standing on its edge in a pale
 *   cradle on a round foot, red fronds spread like a star out of its
 *   front, on its top a neck with two pale prongs and a cluster of pink
 *   balls (`gadget`); the cluster is three of them in a loose row.
 * - The meter is a black shield-shaped body with bevelled edges on a slim
 *   grip and a round foot. A hood stands out over its slanted green screen,
 *   under that sit three small lights, a bar and two red lights, and two
 *   silver wings curve up and out from its sides, each carrying amber
 *   lights on its front face.
 *
 * Blinking follows the curio bank rule (C16): the sword's blade (and, in
 * the cradle, its glass eye) and the pistol's chamber are group 0 of the
 * `breathe` bank, so they pulse slowly; the meter's eight wing lights, four
 * on each wing, take the `chase` bank's group of their place from the
 * hinge (root 0 to tip 3, the same on both wings), so the light climbs
 * both wings together from the hinge to the tips, and groups 4 to 7 are
 * the dark beat before it starts again at the root. The gadget and the
 * meter's readout do not blink.
 */

import type { Curio, CurioKind } from "../../../world/types";
import { CELL } from "../../../world/units";
import { bankSlot } from "../../blink";
import { createBuilder, type Surface, type V3 } from "../../geometry";
import { createKit, frameAt, type Frame, type Kit } from "../../kit";
import { LAYER } from "../../layers";
import type { Look, Rgb } from "../../looks";
import {
  discOutline,
  profileAlong,
  poseKey,
  propMover,
  strut,
  surfaces,
  tiltedBar,
  yawed,
  type KitAt,
  type Mover,
  type Surfaces,
} from "../common";
import {
  CURIO_BANK,
  curioHalf,
  flatFace,
  facetTint,
  type CurioRecipe,
  type Point,
} from "./common";

/** Every recipe's main frame: at the origin, facing north (`frameAt([0, 0, 0], 0)`). */
const ORIGIN: Frame = frameAt([0, 0, 0], 0);

/** A quarter turn, in radians: a `yawed` frame by this runs its `along` down the old `inward`. */
const QUARTER = Math.PI / 2;

/** The hilt's tube, cap and emitter: a worn brushed silver-grey metal. */
const HILT_METAL: Rgb = [0.92, 0.93, 0.96];

/** The hilt's clamp band: a darker steel than the tube. */
const CLAMP_STEEL: Rgb = [0.6, 0.61, 0.64];

/** The ribbed strip on the hilt's clamp: a gold, and the gaps in it. */
const STRIP_GOLD: Rgb = [0.95, 0.72, 0.2];
const STRIP_GAP: Rgb = [0.35, 0.22, 0.04];

/** The hilt's seven grip ribs: a black plastic. */
const RIB_BLACK: Rgb = [0.05, 0.05, 0.05];

/** The round push-button on the clamp: a bright red. */
const BUTTON_RED: Rgb = [0.75, 0.08, 0.06];

/** The glass eye's bezel: a clear silver. */
const EYE_BEZEL: Rgb = [0.8, 0.8, 0.8];

/** The glass eye's centre when it is not lit: a dark lens. */
const EYE_CENTRE: Rgb = [0.1, 0.1, 0.1];

/** The glass eye's faint glow while the sword lies in its cradle: a pale cold blue. */
const EYE_GLOW: Rgb = [0.7, 0.8, 1.0];

/** The cradle and the stand the sword rests in: a dark near-black grey. */
const STAND_DARK: Rgb = [0.18, 0.18, 0.2];

/** The blue sword's blade (variant 1). */
const BLADE_BLUE: Rgb = [0.35, 0.6, 1.0];

/** The green sword's blade (variant 2). */
const BLADE_GREEN: Rgb = [0.4, 1.0, 0.45];

/** The pistol's body, grip and collar: a light grey. */
const PISTOL_BODY: Rgb = [0.62, 0.63, 0.65];

/** The recess in the pistol's front, its dial and the frame round its display: a near black. */
const PISTOL_DARK: Rgb = [0.07, 0.07, 0.08];

/** The rims round the pistol's front lenses: a mid grey. */
const PISTOL_RIM: Rgb = [0.45, 0.46, 0.47];

/** The stand the pistol rests on: a dark grey. */
const PISTOL_STAND: Rgb = [0.2, 0.2, 0.22];

/** The pistol's chamber: a bright glowing green fluid. */
const FLUID_GREEN: Rgb = [0.3, 0.95, 0.2];

/** The fluid's dark foot in the collar, and the pale shine on the dome's glass. */
const FLUID_FOOT: Rgb = [0.08, 0.42, 0.06];
const GLASS_SHINE: Rgb = [0.55, 0.95, 0.45];

/** The pistol's three front lenses: the fluid's green, steady. */
const LENS_GREEN: Rgb = [0.22, 0.8, 0.16];

/** The pistol's display: a steady red. */
const DISPLAY_RED: Rgb = [0.7, 0.06, 0.04];

/** The gadget's drum and neck: a peach skin tone. */
export const GADGET_SKIN: Rgb = [0.95, 0.7, 0.54];

/** The fronds on the gadget's front: a wet red. */
export const GADGET_RED: Rgb = [0.98, 0.1, 0.13];

/** The balls on the gadget's neck: a bright pink. */
export const GADGET_PINK: Rgb = [0.94, 0.42, 0.52];

/** The gadget's foot, cradle and prongs: a pale cool grey. */
export const GADGET_GREY: Rgb = [0.74, 0.78, 0.84];

/** The meter's body, display bezel and knobs: a matte black. */
const METER_BLACK: Rgb = [0.06, 0.06, 0.07];

/** The meter's grip, foot and faceplate: a dark grey. */
const METER_GRIP: Rgb = [0.18, 0.18, 0.2];

/** The meter's wings and hinge knuckles: a metallic silver. */
const WING_SILVER: Rgb = [0.85, 0.86, 0.89];

/** The meter's wing lights: an amber. */
const WING_AMBER: Rgb = [1.0, 0.6, 0.12];

/** The meter's small readout: a green glow. */
const READOUT_GREEN: Rgb = [0.08, 0.62, 0.2];

/** The grid over the meter's screen: a near black green. */
const SCREEN_GRID: Rgb = [0.01, 0.12, 0.04];

/** The three small lights under the screen: amber, red and green. */
const LAMP_TINTS = [
  [0.75, 0.42, 0.05],
  [0.62, 0.03, 0.02],
  [0.05, 0.6, 0.18],
] as const satisfies readonly Rgb[];

/**
 * The sword's hilt, in metres, every distance along it (`e`) measured from
 * the emitter end: its whole length (emitter and cap included), the tube's
 * radius and facets; the emitter (its length, its radius, and the flare's
 * start, where it steps out from the tube); the two clip tabs past the
 * emitter's rim (how far past, their half width and how far in from the
 * rim they sit); the glass eye (where, its bezel's and centre's radii, how
 * far the centre stands out); the clamp's box on the tube (from and
 * to, how far its face stands from the axis, its half width); the red button (where, its radius, how far it stands proud of the clamp);
 * the seven ribs (their start, length, section across the tube and how
 * far they stand proud, each sunk 1 mm into the tube's facets); the bottom
 * cap (length, radius) and the D-ring (radius to the tube's middle and the
 * tube's radius). Exported so the sword's test can find ribs, clamp and
 * button by their numbers.
 */
export const HILT = {
  length: 0.27,
  r: 0.0175,
  sides: 10,
  emitter: { length: 0.03, r: 0.021, flare: 0.018 },
  tab: { out: 0.006, half: 0.003, inset: 0.004 },
  eye: { e: 0.05, bezel: 0.0055, centre: 0.0035, out: 0.0015 },
  clamp: [0.07, 0.11],
  clampHalf: 0.0205,
  clampWide: 0.0118,
  button: { e: 0.0745, r: 0.0035, proud: 0.005 },
  /** The gold strip on the clamp: from and to, half width, proud, gaps. */
  strip: { e: [0.0795, 0.1085], half: 0.0085, proud: 0.003, gaps: 6 },
  /** Black rings round the tube: from and to, all this radius. */
  rings: {
    r: 0.0187,
    at: [
      [0.0305, 0.035],
      [0.1105, 0.115],
      [0.146, 0.153],
    ],
  },
  /** The knurled screw on the tube's side. */
  screw: { e: 0.0605, r: 0.0062, out: 0.0075 },
  rib: { e0: 0.155, length: 0.092, width: 0.006, proud: 0.004, sink: 0.001 },
  cap: { length: 0.012, r: 0.019 },
  dRing: { radius: 0.0055, tube: 0.0015 },
} as const;

/**
 * The sword's cradle and stand, in metres: the lying hilt's axis height;
 * the cradle's base plate (half length, half width, height); its two
 * forks, each a U standing on the plate (where along `a` each stands,
 * its half thickness, the top of the U's floor just under the tube, the
 * prongs' inner and outer `d`; the prongs rise to the curio's top); the upright stand's disc
 * height, its collar (radius and top) and where the upright hilt's pommel
 * stands (`standBase`); the blade's radius and facets, and how far under
 * the top its rounded tip starts.
 */
export const SWORD = {
  lyingAxis: 0.045,
  plate: { hw: 0.14, hd: 0.04, h: 0.01 },
  forks: [-0.129, 0.09],
  fork: { half: 0.004, cross: 0.026, prong: [0.021, 0.025] },
  disc: 0.02,
  collar: { r: 0.025, top: 0.045 },
  standBase: 0.03,
  blade: { r: 0.012, sides: 8, tip: 0.03 },
} as const;

/**
 * Builds the sword's hilt: `lying` along `a` with its axis at height
 * `base`, the emitter towards `+a`, centred on `a` 0; or upright on the
 * vertical axis from its pommel at `base`, the emitter up, its eye and
 * button facing `+d`. `eye` is the glass eye centre's surface: a faint
 * blink in the cradle, the plain dark lens on the lit sword.
 *
 * From the emitter end: the flared emitter (two steps lying, a `lathe`
 * upright) with two small clip tabs past its rim, the glass eye (a bezel
 * disc with its centre standing out of it, facing up when lying and out
 * of the front when upright), the clamp's box with the round red
 * button on its outer face (the top when lying, the front upright), the
 * seven black grip ribs spaced evenly round the lower half (lying: each a
 * `profileAlong` of a small rotated rectangle; upright: a box in a
 * `yawed` frame), and the bottom cap with its small D-ring hanging off
 * the end. Upright, the stand's collar wraps the pommel, so the D-ring is
 * left out there: it would sit hidden inside the collar.
 */
export function hilt(
  k: Kit,
  kitAt: KitAt,
  s: Surfaces,
  lying: boolean,
  base: number,
  eye: Surface,
): void {
  const H = HILT;
  const L = H.length;
  const metal = s.tinted(HILT_METAL, LAYER.metal);
  const steel = s.tinted(CLAMP_STEEL, LAYER.metal);
  const rib = s.tinted(RIB_BLACK);
  const red = s.tinted(BUTTON_RED);
  const bezel = s.tinted(EYE_BEZEL, LAYER.metal);
  const E = H.emitter;
  const [c0, c1] = H.clamp;
  const ch = H.clampHalf;
  const rib0 = H.rib.e0;
  const rib1 = H.rib.e0 + H.rib.length;
  const rc = H.r - H.rib.sink + (H.rib.proud + H.rib.sink) / 2;
  const ribRadial = H.rib.proud + H.rib.sink;
  const ribAngle = (i: number) => QUARTER + (2 * Math.PI * i) / 7;
  // The details that lie and stand alike: `e` along the hilt, `x` across it
  // and `o` out of its face (up when lying, forward when upright).
  const place = (e: number, x: number, o: number): Point =>
    lying ? [L / 2 - e, x, base + o] : [x, o, base + L - e];
  const block = (
    e: readonly [number, number],
    x: readonly [number, number],
    o: readonly [number, number],
    c: Surface,
  ) => {
    const p = place(e[0], x[0], o[0]);
    const q = place(e[1], x[1], o[1]);
    const lo = (i: 0 | 1 | 2) => Math.min(p[i], q[i]);
    const hi = (i: 0 | 1 | 2) => Math.max(p[i], q[i]);
    k.box(lo(0), hi(0), lo(1), hi(1), lo(2), hi(2), c);
  };
  for (const [e0, e1] of H.rings.at) {
    if (lying)
      k.cylinderAlong(L / 2 - e1, L / 2 - e0, 0, base, H.rings.r, H.sides, rib);
    else
      k.cylinder(0, 0, base + L - e1, base + L - e0, H.rings.r, H.sides, rib);
  }
  const T = H.strip;
  const face = ch + T.proud;
  block(T.e, [-T.half, T.half], [ch - 0.001, face], s.tinted(STRIP_GOLD));
  const pitch = (T.e[1] - T.e[0]) / (T.gaps + 1);
  for (let i = 1; i <= T.gaps; i++) {
    const e = T.e[0] + i * pitch;
    const line = (x: number, de: number) => place(e + de, x, face + 0.0004);
    const w = T.half - 0.0012;
    flatFace(
      kitAt,
      [line(-w, -0.0008), line(w, -0.0008), line(w, 0.0008), line(-w, 0.0008)],
      place(e, 0, 0),
      facetTint(s, STRIP_GAP),
    );
  }
  const W = H.screw;
  if (lying) {
    k.extrude(
      discOutline(L / 2 - W.e, base, W.r, 8),
      H.r - 0.002,
      H.r + W.out,
      steel,
    );
    k.extrude(
      discOutline(L / 2 - W.e, base, W.r * 0.55, 6),
      H.r + W.out,
      H.r + W.out + 0.0015,
      rib,
    );
  } else {
    const h = base + L - W.e;
    k.cylinderAlong(H.r - 0.002, H.r + W.out, 0, h, W.r, 8, steel);
    k.cylinderAlong(
      H.r + W.out,
      H.r + W.out + 0.0015,
      0,
      h,
      W.r * 0.55,
      6,
      rib,
    );
  }
  if (lying) {
    const x = (e: number) => L / 2 - e;
    k.cylinderAlong(
      x(L - H.cap.length),
      x(E.length),
      0,
      base,
      H.r,
      H.sides,
      metal,
    );
    k.cylinderAlong(
      x(E.length),
      x(E.flare),
      0,
      base,
      (H.r + E.r) / 2,
      H.sides,
      metal,
    );
    k.cylinderAlong(x(E.flare), x(0), 0, base, E.r, H.sides, metal);
    for (const side of [-1, 1]) {
      const d0 = side * (E.r - H.tab.inset);
      const d1 = side * (E.r - H.tab.inset / 4);
      k.box(
        x(0) - 0.001,
        x(0) + H.tab.out,
        d0,
        d1,
        base - H.tab.half,
        base + H.tab.half,
        metal,
      );
    }
    const top = base + H.r;
    k.cylinder(
      x(H.eye.e),
      0,
      top - 0.002,
      top + H.eye.out,
      H.eye.bezel,
      6,
      bezel,
    );
    k.cylinder(
      x(H.eye.e),
      0,
      top - 0.001,
      top + 2 * H.eye.out,
      H.eye.centre,
      6,
      eye,
    );
    k.box(x(c1), x(c0), -H.clampWide, H.clampWide, base, base + ch, steel);
    k.cylinder(
      x(H.button.e),
      0,
      base + ch - 0.0005,
      base + ch + H.button.proud,
      H.button.r,
      6,
      red,
    );
    for (let i = 0; i < 7; i++) {
      const t = ribAngle(i);
      profileAlong(
        kitAt,
        ORIGIN,
        tiltedBar(
          rc * Math.cos(t),
          base + rc * Math.sin(t),
          t,
          ribRadial,
          H.rib.width,
        ),
        x(rib1),
        x(rib0),
        rib,
      );
    }
    k.cylinderAlong(
      x(L),
      x(L - H.cap.length),
      0,
      base,
      H.cap.r,
      H.sides,
      metal,
    );
    const R = H.dRing;
    k.ring(
      x(L) - R.radius + R.tube,
      0,
      base,
      R.radius,
      R.tube,
      3,
      6,
      steel,
      "inward",
    );
    return;
  }
  const y = (e: number) => base + L - e;
  k.cylinder(0, 0, y(L - H.cap.length), y(E.length), H.r, H.sides, metal);
  k.lathe(
    0,
    0,
    [
      [H.r * 0.95, y(E.length)],
      [(H.r + E.r) / 2, y(E.length)],
      [E.r, y(E.flare)],
      [E.r, y(0)],
      [0, y(0)],
    ],
    H.sides,
    metal,
  );
  for (const side of [-1, 1]) {
    const a0 = side * (E.r - H.tab.inset);
    const a1 = side * (E.r - H.tab.inset / 4);
    k.box(
      a0,
      a1,
      -H.tab.half,
      H.tab.half,
      y(0) - 0.001,
      y(0) + H.tab.out,
      metal,
    );
  }
  const front = H.r;
  k.extrude(
    discOutline(0, y(H.eye.e), H.eye.bezel, 6),
    front - 0.002,
    front + H.eye.out,
    bezel,
  );
  k.extrude(
    discOutline(0, y(H.eye.e), H.eye.centre, 6),
    front - 0.001,
    front + 2 * H.eye.out,
    eye,
  );
  k.box(-H.clampWide, H.clampWide, 0, ch, y(c1), y(c0), steel);
  kitAt(yawed(ORIGIN, 0, 0, QUARTER)).cylinderAlong(
    ch - 0.0005,
    ch + H.button.proud,
    0,
    y(H.button.e),
    H.button.r,
    6,
    red,
  );
  for (let i = 0; i < 7; i++) {
    kitAt(yawed(ORIGIN, 0, 0, ribAngle(i))).box(
      -H.rib.width / 2,
      H.rib.width / 2,
      H.r - H.rib.sink,
      H.r + H.rib.proud,
      y(rib1),
      y(rib0),
      rib,
    );
  }
  k.cylinder(0, 0, y(L), y(L - H.cap.length), H.cap.r, H.sides, metal);
}

/** The height a lit sword's blade starts at: the top of its emitter. */
const BLADE_FOOT = SWORD.standBase + HILT.length;

/**
 * A lit sword's blade in the kit's frame, on the emitter up to the curio's
 * top: one `lathe`, a rod with a rounded tip, open at its foot where the
 * emitter's top closes it, blue for variant 1 and green for variant 2.
 */
function blade(k: Kit, s: Surfaces, variant: number): void {
  const { top } = curioHalf("light-sword", variant);
  const B = SWORD.blade;
  const tip = top - B.tip;
  k.lathe(
    0,
    0,
    [
      [B.r, BLADE_FOOT],
      [B.r, tip],
      [B.r * 0.7, tip + B.tip * 0.6],
      [0, top],
    ],
    B.sides,
    s.blink(variant === 1 ? BLADE_BLUE : BLADE_GREEN, 0),
  );
}

/**
 * The blade of the light sword at `index` in `room.curios` as a mover in
 * world space, keyed `poseKey("curios", index)`; none for variant 0, which
 * has no blade. Its pivot is the emitter's top, so stretching it draws it
 * in and out of the hilt, and it breathes with the sword's own bank.
 */
export function bladeMovers(curio: Curio, index: number, look: Look): Mover[] {
  if (curio.variant === 0) return [];
  const b = createBuilder();
  const [x, z] = [curio.x * CELL, curio.y * CELL];
  const k = createKit(b, frameAt([x, curio.h, z], curio.turn));
  blade(k, surfaces(look), curio.variant);
  return [
    propMover(
      poseKey("curios", index),
      b.build(),
      [x, curio.h + BLADE_FOOT, z],
      { bank: bankSlot(CURIO_BANK["light-sword"]) },
    ),
  ];
}

/**
 * The light sword. Variant 0 lies in a low dark cradle: a base plate and
 * two forks whose cross bars hold the hilt from below and whose prongs
 * rise either side of it to the curio's top, with the glass eye glowing
 * faint (blink group 0). Variants 1 (blue) and 2 (green) stand upright in
 * a round dark stand, pommel down in its collar, the blade on the emitter
 * up to the top (`blade`, only with `movers`: otherwise `bladeMovers` builds
 * it), breathing in blink group 0 like a slow hum. The eye stays a plain
 * dark lens there.
 */
const lightSword: CurioRecipe = ({ k, kitAt, s, variant, kind, movers }) => {
  const { hw, top } = curioHalf(kind, variant);
  const S = SWORD;
  const dark = s.tinted(STAND_DARK);
  if (variant === 0) {
    const P = S.plate;
    k.box(-P.hw, P.hw, -P.hd, P.hd, 0, P.h, dark);
    const F = S.fork;
    const [p0, p1] = F.prong;
    const fork: [number, number][] = [
      [-p1, P.h],
      [p1, P.h],
      [p1, top],
      [p0, top],
      [p0, F.cross],
      [-p0, F.cross],
      [-p0, top],
      [-p1, top],
    ];
    for (const a of S.forks)
      profileAlong(kitAt, ORIGIN, fork, a - F.half, a + F.half, dark);
    hilt(k, kitAt, s, true, S.lyingAxis, s.blink(EYE_GLOW, 0));
    return;
  }
  k.cylinder(0, 0, 0, S.disc, hw, 10, dark);
  k.cylinder(0, 0, S.disc, S.collar.top, S.collar.r, 8, dark);
  hilt(k, kitAt, s, false, S.standBase, s.tinted(EYE_CENTRE));
  if (movers) blade(k, s, variant);
};

/**
 * The pistol's measures, in metres, its long axis along `a` and its front
 * towards `+a`: the body's `h`; the sections its skin runs through from the
 * slanted front to the end of the grip (`Section`), so the box goes over
 * into the round grip in one piece; the recess in the front (how much
 * smaller than the front it is, how deep); the lenses in it (how far apart
 * across, their rim's and their own radius); the chamber (its place along
 * `a`, the collar's profile and the dome's as `[r, h]` from the body's top
 * up, closed on the axis at the curio's top; the fluid's dark foot and the
 * shine on the glass, both just outside the dome); the display behind it (its
 * `a`, half width, frame and how far frame and display stand up); the
 * ribbed dial at the back edge; the stand (its foot's `a`, half depth and
 * height, its post's `a` and half depth).
 */
export const PISTOL = {
  body: { a: [-0.04, 0.116], hd: 0.036, h: [0.062, 0.098] },
  skin: [
    [0.119, 0.08, 0.036, 0.0183, 0.002, -0.17],
    [-0.04, 0.08, 0.036, 0.018, 0.004, 0],
    [-0.058, 0.0785, 0.032, 0.0178, 0.008, 0.2],
    [-0.074, 0.071, 0.022, 0.0165, 0.0085, 0.66],
    [-0.087, 0.054, 0.0145, 0.0138, 0.0075, 1.05],
    [-0.098, 0.032, 0.0145, 0.0145, 0.0082, 1.13],
    [-0.107, 0.014, 0.0135, 0.0135, 0.0078, 1.13],
    [-0.112, 0.0055, 0.008, 0.008, 0.0045, 1.13],
  ],
  recess: { rim: 0.0035, deep: 0.012 },
  lens: { apart: 0.0212, rim: 0.0102, r: 0.0078 },
  chamber: {
    a: 0.045,
    collar: [
      [0.028, 0],
      [0.028, 0.005],
      [0.0255, 0.0085],
      [0.02, 0.0085],
    ],
    dome: [
      [0.0225, 0],
      [0.0225, 0.049],
      [0.0205, 0.059],
      [0.0145, 0.067],
      [0.0075, 0.071],
    ],
    foot: { r: 0.0233, h: 0.014 },
    shine: { r: 0.0232, at: 0.62, half: 0.09, h: [0.024, 0.049] },
  },
  display: {
    a: [-0.024, 0.006],
    hd: 0.023,
    frame: 0.003,
    out: [0.001, 0.0025],
  },
  dial: { a: -0.06, h: 0.092, r: 0.0115, up: 0.0095, lean: 0.28, ribs: 12 },
  stand: {
    foot: [0.04, 0.1],
    hd: 0.026,
    h: 0.004,
    post: [0.066, 0.074],
    half: 0.012,
  },
} as const;

/**
 * One section of a skin in the plane of `a` and `h`: its middle, its half
 * width along `d`, its half height, the cut of its corners and how far its
 * top leans back from upright, in radians.
 */
type Section = readonly [
  a: number,
  h: number,
  w: number,
  t: number,
  cut: number,
  lean: number,
];

/** A section's eight corners, once round. */
function corners([a, h, w, t, cut, lean]: Section): Point[] {
  const at = (d: number, up: number): Point => [
    a - up * Math.sin(lean),
    d,
    h + up * Math.cos(lean),
  ];
  return [
    at(w - cut, t),
    at(w, t - cut),
    at(w, cut - t),
    at(w - cut, -t),
    at(cut - w, -t),
    at(-w, cut - t),
    at(-w, t - cut),
    at(cut - w, t),
  ];
}

/**
 * The skin through `sections`, one after the other: eight faces between
 * each two, seen from outside, or from within when `hollow`. Its ends stay
 * open.
 */
function skin(
  kitAt: KitAt,
  sections: readonly Section[],
  s: Surface,
  hollow = false,
): void {
  sections.slice(1).forEach((next, i) => {
    const from = sections[i] ?? next;
    const [p, q] = [corners(from), corners(next)];
    const mid: Point = [(from[0] + next[0]) / 2, 0, (from[1] + next[1]) / 2];
    p.forEach((p0, j) => {
      const n = (j + 1) % p.length;
      const [p1, q0, q1] = [p[n] ?? p0, q[j] ?? p0, q[n] ?? p0];
      const face = [p0, p1, q1, q0];
      const over = (k: 0 | 1 | 2) =>
        face.reduce((sum, c) => sum + c[k], 0) / 2 - mid[k];
      flatFace(kitAt, face, hollow ? [over(0), over(1), over(2)] : mid, s);
    });
  });
}

/**
 * The green pistol, a toy-like prop of a gadget: a flat light grey box that
 * goes over into a round grip leaning down and back in one skin, no barrel,
 * in its slanted front a dark recess with three green lenses side by side,
 * on its top a tall clear dome of green fluid upright in a round collar,
 * behind it a red display in a dark frame and at the back edge a black
 * ribbed dial. A small dark stand under its front holds it level. The dome
 * breathes in blink group 0 and is the highest part; lenses and display
 * are steady.
 */
const greenPistol: CurioRecipe = ({ k, kitAt, s, variant, kind }) => {
  const { top } = curioHalf(kind, variant);
  const P = PISTOL;
  const body = facetTint(s, PISTOL_BODY);
  const dark = s.tinted(PISTOL_DARK);
  const b1 = P.body.h[1];
  skin(kitAt, P.skin, body);
  const [front, tail] = [P.skin[0], P.skin[P.skin.length - 1] ?? P.skin[0]];
  const [fa, fh, fw, ft, , lean] = front;
  flatFace(kitAt, corners(tail), [0, 0, 0.08], body);
  // The recess: the rim round it, its walls and its floor.
  const R = P.recess;
  const mouth: Section = [fa, fh, fw - R.rim, ft - R.rim, 0.001, lean];
  const floor: Section = [fa - R.deep, fh, fw - R.rim, ft - R.rim, 0.001, lean];
  const [rim, hole] = [corners(front), corners(mouth)];
  rim.forEach((p0, j) => {
    const n = (j + 1) % rim.length;
    flatFace(
      kitAt,
      [p0, rim[n] ?? p0, hole[n] ?? p0, hole[j] ?? p0],
      [0, 0, fh],
      body,
    );
  });
  const inner = facetTint(s, PISTOL_DARK);
  skin(kitAt, [mouth, floor], inner, true);
  flatFace(kitAt, corners(floor), [0, 0, fh], inner);
  // The lenses, on the recess's floor and just behind its mouth.
  const L = P.lens;
  for (const side of [-1, 0, 1]) {
    const d = side * L.apart;
    const back = fa - R.deep - 0.006;
    k.cylinderAlong(back, fa - 0.007, d, fh, L.rim, 10, s.tinted(PISTOL_RIM));
    k.cylinderAlong(back, fa - 0.0045, d, fh, L.r, 10, s.signal(LENS_GREEN));
  }
  // The chamber in its collar.
  const C = P.chamber;
  const onTop = ([r, h]: readonly [number, number]) => [r, b1 + h] as const;
  k.lathe(C.a, 0, C.collar.map(onTop), 16, s.tinted(PISTOL_BODY));
  k.lathe(
    C.a,
    0,
    [[0, b1], ...C.dome.map(onTop), [0, top]],
    16,
    s.blink(FLUID_GREEN, 0),
  );
  k.cylinder(
    C.a,
    0,
    b1 + 0.004,
    b1 + C.foot.h,
    C.foot.r,
    16,
    s.signal(FLUID_FOOT),
    false,
  );
  // The shine: an upright streak on the glass, on either side.
  for (const side of [0, Math.PI]) {
    const [t0, t1] = [
      side + C.shine.at - C.shine.half,
      side + C.shine.at + C.shine.half,
    ];
    const on = (t: number): readonly [number, number] => [
      C.shine.r * Math.sin(t),
      C.shine.r * Math.cos(t),
    ];
    const [[x0, y0], [x1, y1]] = [on(t0), on(t1)];
    const streak = kitAt({
      origin: [ORIGIN.along[0] * (C.a + x0), 0, ORIGIN.inward[2] * y0],
      along: [ORIGIN.along[0] * (x1 - x0), 0, ORIGIN.inward[2] * (y1 - y0)],
      inward: [
        (ORIGIN.along[0] * (x0 + x1)) / 2 / C.shine.r,
        0,
        (ORIGIN.inward[2] * (y0 + y1)) / 2 / C.shine.r,
      ],
    });
    streak.box(
      0,
      1,
      -0.0015,
      0.0003,
      b1 + C.shine.h[0],
      b1 + C.shine.h[1],
      s.signal(GLASS_SHINE),
    );
  }
  // The display, in its frame.
  const D = P.display;
  const [a0, a1] = D.a;
  const f = D.frame;
  k.box(a0, a1, -D.hd, D.hd, b1 - 0.002, b1 + D.out[0], dark);
  k.box(
    a0 + f,
    a1 - f,
    f - D.hd,
    D.hd - f,
    b1 - 0.001,
    b1 + D.out[1],
    s.signal(DISPLAY_RED),
  );
  // The dial, leaning back with the edge it sits on, ribbed round its side.
  const K = P.dial;
  const dial = kitAt({
    origin: [ORIGIN.along[0] * K.a, K.h, ORIGIN.along[2] * K.a],
    along: [ORIGIN.along[0], K.lean, ORIGIN.along[2]],
    inward: ORIGIN.inward,
  });
  dial.cylinder(0, 0, 0, K.up, K.r - 0.0015, K.ribs, dark);
  for (let i = 0; i < K.ribs / 2; i++) {
    const t = (Math.PI * i) / (K.ribs / 2);
    const [x, y] = [Math.cos(t) * K.r, Math.sin(t) * K.r];
    for (const side of [-1, 1])
      dial.cylinder(side * x, side * y, 0, K.up - 0.0015, 0.0018, 3, dark);
  }
  // The stand: a foot and a slim post up into the body.
  const S = P.stand;
  const stand = s.tinted(PISTOL_STAND);
  k.box(S.foot[0], S.foot[1], -S.hd, S.hd, 0, S.h, stand);
  k.box(
    S.post[0],
    S.post[1],
    -S.half,
    S.half,
    S.h - 0.001,
    P.body.h[0] + 0.004,
    stand,
  );
};

/**
 * One gadget's measures at scale 1, in metres, centred on its foot: the
 * drum standing on its edge (its middle's height, radius and `d` range);
 * the cradle round its lower side (radii, `d` range, how far it reaches
 * round from straight down, in radians); the foot's radius; the neck
 * (radius and `h` range); the balls (their radius and how the rings of
 * them lie round the neck: how many, how far off its axis, how high); the
 * fronds (their thickness); the prongs' thickness and their three points
 * on the `+a` side.
 */
export const GADGET = {
  drum: { h: 0.083, r: 0.054, d: [-0.03, 0.0275] },
  cradle: { r: [0.052, 0.0578], d: [-0.026, 0.0295], half: 1.12 },
  foot: { r: 0.0495, neck: 0.011, h: 0.0285 },
  neck: { r: 0.0115, h: [0.13, 0.185] },
  ball: 0.0168,
  frond: 0.0056,
  prong: {
    width: 0.0038,
    points: [
      [0.009, -0.014, 0.134],
      [0.026, -0.014, 0.153],
      [0.02, 0.016, 0.157],
    ],
  },
} as const;

/**
 * The fronds of a gadget: `[turn, out, length]`, the way each points on
 * the drum's front (0 to `+a`, a quarter turn up), how far it leans off
 * the front, both in degrees, and its length in metres.
 */
const FRONDS = [
  [92, 24, 0.043],
  [52, 26, 0.045],
  [18, 22, 0.044],
  [-14, 28, 0.043],
  [-48, 20, 0.047],
  [-88, 24, 0.043],
  [-146, 26, 0.041],
  [152, 30, 0.036],
  [116, 42, 0.036],
  [70, 48, 0.037],
  [-32, 46, 0.036],
  [-108, 46, 0.034],
] as const;

/**
 * How finely a gadget is built: the one alone in full, the three of the
 * cluster coarser, so that they stay under the budget together.
 */
const GADGET_FINE = {
  sides: 24,
  arc: 9,
  foot: 18,
  fronds: 12,
  ball: { sides: 8, bands: 5 },
  rings: [
    [5, 0.0195, 0.2],
    [5, 0.0185, 0.1785],
  ],
} as const;
const GADGET_COARSE = {
  sides: 14,
  arc: 5,
  foot: 8,
  fronds: 7,
  ball: { sides: 6, bands: 3 },
  rings: [
    [4, 0.0185, 0.2],
    [4, 0.0185, 0.1785],
  ],
} as const;

/**
 * One gadget at `(a, d)`, scaled by `scale` in every dimension and turned
 * by `turn`, up to `top` at scale 1: a pale round foot that rises to a
 * cradle, in it a skin-coloured drum standing on its edge, red fronds
 * spread like a star out of the middle of its front, on its top a neck
 * with two pale prongs at its foot, and round the neck's end a cluster of
 * pink balls, the topmost reaching the top.
 */
function gadget(
  kitAt: KitAt,
  s: Surfaces,
  a: number,
  d: number,
  scale: number,
  turn: number,
  top: number,
  fine: boolean,
): void {
  const G = GADGET;
  const Q = fine ? GADGET_FINE : GADGET_COARSE;
  const own = yawed(ORIGIN, a, d, turn);
  const k = kitAt(own);
  const z = (x: number) => x * scale;
  const skinTone = s.tinted(GADGET_SKIN);
  const red = s.tinted(GADGET_RED);
  const pink = facetTint(s, GADGET_PINK);
  const grey = s.tinted(GADGET_GREY);
  // The foot, a flat cone hollowed towards its neck.
  const F = G.foot;
  const foot: readonly (readonly [number, number])[] = fine
    ? [
        [0, 0],
        [F.r, 0],
        [F.r, 0.003],
        [0.03, 0.0105],
        [0.016, 0.018],
        [F.neck, F.h],
      ]
    : [
        [0, 0],
        [F.r, 0],
        [F.r, 0.003],
        [F.neck, F.h],
      ];
  k.lathe(
    0,
    0,
    foot.map(([r, h]) => [z(r), z(h)] as const),
    Q.foot,
    grey,
  );
  // The cradle, an open band under the drum.
  const D = G.drum;
  const C = G.cradle;
  const arc = (r: number) =>
    Array.from({ length: Q.arc + 1 }, (_, i): [number, number] => {
      const t = -Math.PI / 2 + C.half * ((2 * i) / Q.arc - 1);
      return [z(r * Math.cos(t)), z(D.h + r * Math.sin(t))];
    });
  k.extrude(
    [...arc(C.r[1]), ...arc(C.r[0]).reverse()],
    z(C.d[0]),
    z(C.d[1]),
    grey,
  );
  // The drum, round the way the gadget faces; the one alone has its front
  // edge set in.
  const [d0, d1] = D.d;
  const lip = fine ? 0.0025 : 0;
  const drum = kitAt(yawed(own, 0, 0, QUARTER));
  const tube = (from: number, to: number, radius: number) => {
    drum.cylinderAlong(z(from), z(to), 0, z(D.h), z(radius), Q.sides, skinTone);
  };
  tube(d0, d1 - lip, D.r);
  // Its front is a face of its own, which the plates' seams stay off: a
  // round step on the one alone, on the others no more than the face.
  k.extrude(
    discOutline(0, z(D.h), z(D.r - lip), Q.sides),
    z(d1 + (fine ? -lip - 0.001 : 0.0008)),
    z(d1 + (fine ? 0 : 0.0008)),
    skinTone,
  );
  // The fronds, each a finger in the upright plane it points in.
  const w = z(G.frond);
  for (const [deg, lean, length] of FRONDS.slice(0, Q.fronds)) {
    const [t, g] = [(deg * Math.PI) / 180, (lean * Math.PI) / 180];
    const [side, out] = [Math.cos(g) * Math.cos(t), Math.sin(g)];
    const run = Math.hypot(side, out);
    const rise = Math.cos(g) * Math.sin(t);
    // `e` along the finger, `v` across it.
    const at = (e: number, v: number): [number, number] => [
      run * z(length) * e - rise * w * v,
      z(D.h) + rise * z(length) * e + run * w * v,
    ];
    const outline = fine
      ? [
          at(0, -0.35),
          at(0.75, -0.5),
          at(1, -0.2),
          at(1, 0.2),
          at(0.75, 0.5),
          at(0, 0.35),
        ]
      : [at(0, -0.4), at(1, -0.4), at(1, 0.4), at(0, 0.4)];
    kitAt(yawed(own, 0, z(d1 - 0.002), Math.atan2(out, side))).extrude(
      outline,
      -w / 2,
      w / 2,
      red,
    );
  }
  // The neck and the prongs at its foot.
  const N = G.neck;
  k.cylinder(
    0,
    0,
    z(N.h[0]),
    z(N.h[1]),
    z(N.r),
    fine ? 12 : 5,
    skinTone,
    false,
  );
  const P = G.prong;
  for (const side of [-1, 1]) {
    const [p0, p1, p2] = P.points.map(
      ([x, y, h]) => [side * z(x), z(y), z(h)] as const,
    );
    if (!p0 || !p1 || !p2) continue;
    if (fine) strut(kitAt, own, p0, p1, z(P.width), grey);
    strut(kitAt, own, fine ? p1 : p0, p2, z(P.width), grey);
  }
  // The balls: one on top, the others in rings round the neck's end.
  // Built small in a frame as much larger, which keeps the plates' seams off
  // them.
  const B = Q.ball;
  const small = 0.01;
  const big = (v: V3): V3 => [v[0] / small, 0, v[2] / small];
  const ball = (x: number, y: number, h: number) => {
    const profile = Array.from(
      { length: B.bands + 1 },
      (_, i): [number, number] => {
        const t = -Math.PI / 2 + (Math.PI * i) / B.bands;
        const pole = i === 0 || i === B.bands;
        return [
          pole ? 0 : z(G.ball * small * Math.cos(t)),
          z(h + G.ball * Math.sin(t)),
        ];
      },
    );
    const { origin, along, inward } = yawed(own, z(x), z(y), 0);
    kitAt({ origin, along: big(along), inward: big(inward) }).lathe(
      0,
      0,
      profile,
      B.sides,
      pink,
    );
  };
  ball(0, 0, top - G.ball);
  Q.rings.forEach(([n, r, h], ring) => {
    for (let i = 0; i < n; i++) {
      const t = (2 * Math.PI * (i + ring / 2)) / n + 0.35;
      ball(r * Math.cos(t), r * Math.sin(t), h + (i % 2 ? 0.0025 : -0.0015));
    }
  });
}

/**
 * The cluster's three gadgets: `[a, d, scale, turn]`, a loose row whose
 * first, at scale 1, reaches the curio's top.
 */
const CLUSTER = [
  [-0.12, 0.004, 1, 0.12],
  [0, -0.02, 0.86, -0.2],
  [0.12, 0.008, 0.94, -0.12],
] as const;

/**
 * The pink gadget: variant 0 one gadget on the origin, variant 1 three
 * in a loose row (`CLUSTER`), all through `gadget`. Nothing lights.
 */
const pinkGadget: CurioRecipe = ({ kitAt, s, variant, kind }) => {
  const { top } = curioHalf(kind, variant);
  if (variant === 0) {
    gadget(kitAt, s, 0, 0, 1, 0, top, true);
    return;
  }
  for (const [a, d, scale, turn] of CLUSTER)
    gadget(kitAt, s, a, d, scale, turn, top, false);
};

/**
 * The meter's measures, in metres. The body is a shield: `body` is its
 * outline as `[a, h]`, right half, from the bottom up, and `depth` how far
 * its straight sides reach, its bevels and its face (shrunk by `bevel`).
 * The hood is a wedge that stands out over the slanted screen, as `[d, h]`
 * points; the screen's grid counts lines across and up. Under it stand
 * three small lights, a bar and two red lights. The wings are arcs: where
 * they leave the body (`a`, their hinge's height follows from the top, see
 * `wingHinge`), the way they start and end (angles up from `a`), their
 * radius, half width and half thickness, and how many pieces make one. The
 * lights sit on the wing's front at fractions of its arc, root to tip, the
 * same on both wings, so the two rows mirror each other. The light at place
 * `i` from the root takes chase group `i` on both wings, so the chase bank
 * lights each pair in turn from the hinge out and up to the tips and holds
 * its dark beat on the groups beyond the last light.
 */
export const METER = {
  body: [
    [0.021, 0.098],
    [0.034, 0.126],
    [0.0395, 0.165],
    [0.0395, 0.222],
    [0.029, 0.258],
    [0.015, 0.266],
  ],
  depth: { side: 0.022, face: 0.032, bevel: 0.007 },
  hood: {
    hw: 0.0215,
    side: [
      [0.031, 0.186],
      [0.035, 0.186],
      [0.0475, 0.226],
      [0.0475, 0.234],
      [0.031, 0.246],
    ],
  },
  screen: { hw: 0.0175, from: 0.08, to: 0.94, lines: 4 },
  lamps: { h: [0.1725, 0.1785], a: [-0.0125, 0, 0.0125], hw: 0.0042 },
  bar: { h: 0.161, hw: 0.013, r: 0.0036 },
  reds: { h: [0.1325, 0.1385], a: [-0.0095, 0.0095], hw: 0.004 },
  grip: { hw: 0.0165, hd: 0.0175, h: [0.008, 0.108] },
  foot: { r: 0.034, h: 0.01 },
  wing: {
    a: 0.036,
    from: (60 * Math.PI) / 180,
    to: (4 * Math.PI) / 180,
    radius: 0.146,
    half: 0.0085,
    hd: 0.005,
    steps: 7,
  },
  light: { side: 0.0095, proud: 0.004, at: [0.28, 0.5, 0.72, 0.94] },
} as const;

/**
 * The height of the wings' hinges for a meter `top` tall: so low that the
 * tip's upper edge ends exactly at `top`.
 */
function wingHinge(top: number): number {
  const { from, to, radius, half } = METER.wing;
  return top - (radius + half) * Math.cos(to) + radius * Math.cos(from);
}

/**
 * The winged meter: the black shield of a body with bevelled edges on a
 * slim grip and a round foot, on its front the hood over the slanted green
 * screen, three small lights, a bar and two red lights, all steady, and the
 * two silver wings, which leave the body's sides and curve up and out. The
 * eight amber lights stand on the wings' front faces, four on each wing at
 * the same places, and each takes the chase group of its place from the
 * root, so the light climbs both wings at once.
 */
const wingMeter: CurioRecipe = ({ k, kitAt, s, variant, kind }) => {
  const { top } = curioHalf(kind, variant);
  const M = METER;
  const black = s.tinted(METER_BLACK);
  const dark = s.tinted(METER_GRIP);
  const silver = s.tinted(WING_SILVER, LAYER.metal);
  // The body: its straight sides, then a bevel to its face and to its back.
  const outline = [
    ...M.body,
    ...[...M.body].reverse().map(([a, h]) => [-a, h] as const),
  ];
  const D = M.depth;
  k.extrude(outline, -D.side, D.side, black);
  const mid = 0.182;
  const shrunk = outline.map(([a, h]): readonly [number, number] => {
    const r = Math.hypot(a, h - mid);
    const f = (r - D.bevel) / r;
    return [a * f, mid + (h - mid) * f];
  });
  const skin = facetTint(s, METER_BLACK);
  const edge = facetTint(s, METER_GRIP);
  for (const dir of [-1, 1]) {
    outline.forEach((p, i) => {
      const j = (i + 1) % outline.length;
      const q = outline[j] ?? p;
      const [u, v] = [shrunk[i] ?? p, shrunk[j] ?? q];
      flatFace(
        kitAt,
        [
          [p[0], dir * D.side, p[1]],
          [q[0], dir * D.side, q[1]],
          [v[0], dir * D.face, v[1]],
          [u[0], dir * D.face, u[1]],
        ],
        [0, 0, mid],
        edge,
      );
    });
    flatFace(
      kitAt,
      shrunk.map(([a, h]): Point => [a, dir * D.face, h]),
      [0, 0, mid],
      skin,
    );
  }
  // The hood, its slanted front the screen with a fine dark grid.
  const H = M.hood;
  profileAlong(kitAt, ORIGIN, H.side, -H.hw, H.hw, dark);
  const [, foot, brow] = H.side;
  const S = M.screen;
  const slope = (a: number, f: number, out: number): Point => [
    a,
    foot[0] + (brow[0] - foot[0]) * f + out,
    foot[1] + (brow[1] - foot[1]) * f,
  ];
  const onSlope = (
    a0: number,
    a1: number,
    f0: number,
    f1: number,
    out: number,
    c: Surface,
  ) => {
    flatFace(
      kitAt,
      [
        slope(a0, f0, out),
        slope(a1, f0, out),
        slope(a1, f1, out),
        slope(a0, f1, out),
      ],
      [0, 0, 0.2],
      c,
    );
  };
  onSlope(-S.hw, S.hw, S.from, S.to, 0.0008, s.signal(READOUT_GREEN));
  for (let i = 1; i < S.lines; i++) {
    const a = -S.hw + (i * 2 * S.hw) / S.lines;
    const f = S.from + (i * (S.to - S.from)) / S.lines;
    const line = facetTint(s, SCREEN_GRID);
    onSlope(a - 0.0006, a + 0.0006, S.from, S.to, 0.0014, line);
    onSlope(-S.hw, S.hw, f - 0.013, f + 0.013, 0.0014, line);
  }
  // The small lights, the bar on its two posts, and the red pair.
  const f = D.face;
  LAMP_TINTS.forEach((c, i) => {
    const a = M.lamps.a[i] ?? 0;
    const [h0, h1] = M.lamps.h;
    k.box(a - M.lamps.hw, a + M.lamps.hw, f, f + 0.0025, h0, h1, s.signal(c));
  });
  for (const a of M.reds.a) {
    const [h0, h1] = M.reds.h;
    k.box(
      a - M.reds.hw,
      a + M.reds.hw,
      f,
      f + 0.0025,
      h0,
      h1,
      s.signal(LAMP_TINTS[1]),
    );
    k.panel(a - 0.003, a + 0.003, f + 0.0012, h0 - 0.007, h0 - 0.004, silver);
  }
  const B = M.bar;
  k.cylinderAlong(-B.hw, B.hw, f + 0.0045, B.h, B.r, 8, silver);
  for (const a of [-B.hw + 0.003, B.hw - 0.003])
    k.box(a - 0.002, a + 0.002, f, f + 0.004, B.h - 0.0025, B.h + 0.0025, dark);
  // The grip with two silver screws at its top, and the round foot.
  const G = M.grip;
  k.bevelBox(-G.hw, G.hw, -G.hd, G.hd, G.h[0], G.h[1], 0.005, dark);
  for (const a of [-0.007, 0.007])
    k.extrude(
      discOutline(a, G.h[1] - 0.018, 0.0028, 6),
      G.hd,
      G.hd + 0.0015,
      silver,
    );
  k.cylinder(0, 0, 0, M.foot.h, M.foot.r, 12, black);
  // The wings.
  const W = M.wing;
  const hinge = wingHinge(top);
  const L = M.light;
  const turn = (t: number) => W.from + (W.to - W.from) * t;
  for (const dir of [-1, 1]) {
    // `off` across the wing from its middle line, up and in positive.
    const at = (t: number, off: number): [number, number] => [
      dir *
        (W.a +
          W.radius * Math.sin(W.from) -
          (W.radius + off) * Math.sin(turn(t))),
      hinge +
        (W.radius + off) * Math.cos(turn(t)) -
        W.radius * Math.cos(W.from),
    ];
    const steps = Array.from({ length: W.steps + 1 }, (_, i) => i / W.steps);
    k.extrude(
      [
        ...steps.map((t) => at(t, W.half)),
        ...[...steps].reverse().map((t) => at(t, -W.half)),
      ],
      -W.hd,
      W.hd,
      silver,
    );
    L.at.forEach((t, i) => {
      const [la, lh] = at(t, 0);
      k.extrude(
        tiltedBar(la, lh, dir * turn(t), L.side, L.side),
        W.hd,
        W.hd + L.proud,
        s.blink(WING_AMBER, i),
      );
    });
  }
};

/** The gear kinds' recipes, one per kind. */
export const GEAR_RECIPES = {
  "light-sword": lightSword,
  "green-pistol": greenPistol,
  "pink-gadget": pinkGadget,
  "wing-meter": wingMeter,
} satisfies Record<
  Extract<
    CurioKind,
    "light-sword" | "green-pistol" | "pink-gadget" | "wing-meter"
  >,
  CurioRecipe
>;
