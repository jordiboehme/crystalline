/**
 * The steel skeleton and the arm in its case (0.43.0).
 *
 * Both are polished metal, and the renderer has no reflections: its light
 * tells one face from the next by less than a fifth. So the metal is made
 * by its tints alone. Every rounded part is built facet by facet, and each
 * facet is painted by the way it looks (`toneOf`): as if the part stood in
 * a bright room over a dark floor with a dark wall between two windows.
 * Faces that look up are nearly white, faces that look down nearly black,
 * and round an upright bar light and dark stripes follow each other, which
 * is what the eye takes for a polished bar.
 *
 * The kit's up is always the world's, so a bar that leans, or a hand that
 * hangs, is drawn by `metalwork`: flat facets, each in a frame of its own
 * that spans the facet's plane (as the console room's panels do), which
 * gives any part any pose.
 */

import type { HeroKind } from "../../../world/types";
import type { Surface, V3 } from "../../geometry";
import { frameAt, type Kit } from "../../kit";
import { LAYER } from "../../layers";
import type { Rgb } from "../../looks";
import { sideways, yawed, type KitAt, type Surfaces } from "../common";
import { GLASS_EDGE } from "../curios/finds";
import { heroHalf, type HeroRecipe } from "./common";

/** A point or direction in a recipe's own terms: along, inward, up. */
type P3 = readonly [a: number, d: number, h: number];

const plus = (p: P3, q: P3): P3 => [p[0] + q[0], p[1] + q[1], p[2] + q[2]];
const less = (p: P3, q: P3): P3 => [p[0] - q[0], p[1] - q[1], p[2] - q[2]];
const times = (p: P3, k: number): P3 => [p[0] * k, p[1] * k, p[2] * k];
const size = (p: P3) => Math.hypot(p[0], p[1], p[2]);
const unit = (p: P3): P3 => times(p, 1 / size(p));
/** The point `t` of the way from `p` to `q`. */
const mix = (p: P3, q: P3, t: number): P3 => plus(p, times(less(q, p), t));
/**
 * The cross product, in the sense that a face's corners read
 * counter-clockwise from outside give its outward normal. `(a, d, h)` is a
 * left-handed order (`along x up = inward`), hence the turned signs.
 */
const cross = (p: P3, q: P3): P3 => [
  p[2] * q[1] - p[1] * q[2],
  p[0] * q[2] - p[2] * q[0],
  p[1] * q[0] - p[0] * q[1],
];

/** The tint of a face that looks up, and of the light stripes. */
const CHROME_TOP: Rgb = [0.96, 0.98, 1.0];
/** The tint of a face that looks sideways. */
const CHROME_SIDE: Rgb = [0.37, 0.41, 0.48];
/** The tint of a face that looks down, and of the dark stripes. */
const CHROME_UNDER: Rgb = [0.09, 0.1, 0.13];
/** The joints, the gaps between plates and the cables. */
export const CHROME_JOINT: Rgb = [0.03, 0.03, 0.036];

/**
 * Chrome without reflections: a light tint on faces that look up, a mid
 * one on the sides, a dark one below, and near black for the joints.
 * `mirror` is any tint between: 1 is the light one, 0 the dark one.
 */
function chrome(s: Surfaces) {
  // The decal sheet is plain white in every texel, and a lit face takes no
  // alpha from it, so on it a part shows its tint and no grain or seam.
  const plain = (tint: Rgb) => s.tinted(tint, LAYER.decal);
  const between = (p: Rgb, q: Rgb, t: number): Rgb => [
    p[0] + (q[0] - p[0]) * t,
    p[1] + (q[1] - p[1]) * t,
    p[2] + (q[2] - p[2]) * t,
  ];
  return {
    top: plain(CHROME_TOP),
    side: plain(CHROME_SIDE),
    under: plain(CHROME_UNDER),
    joint: plain(CHROME_JOINT),
    mirror: (t: number): Surface =>
      plain(
        t > 0.5
          ? between(CHROME_SIDE, CHROME_TOP, 2 * t - 1)
          : between(CHROME_UNDER, CHROME_SIDE, 2 * t),
      ),
  };
}

type Chrome = ReturnType<typeof chrome>;

/**
 * The room an upright face mirrors, from straight ahead round to straight
 * behind, a step every 30 degrees, the same on both sides: 1 is light, 0
 * dark. A six-sided bar takes every other step, so its sides stand far
 * apart in tone, which is what keeps it from looking like grey paint.
 */
const STRIPES = [0.74, 0.4, 0.08, 0.86, 0.3, 0.55, 0.8] as const;

/**
 * What a polished face with normal `n` shows: a stripe of the room round
 * it when it stands upright, more and more of the ceiling's light the more
 * it looks up, and of the dark floor the more it looks down.
 */
function toneOf(c: Chrome, n: P3): Surface {
  const turn =
    (Math.abs(Math.atan2(n[0], n[1])) / Math.PI) * (STRIPES.length - 1);
  const i = Math.min(Math.floor(turn), STRIPES.length - 2);
  const [from, to] = [STRIPES[i] ?? 0, STRIPES[i + 1] ?? 0];
  const stripe = from + (to - from) * (turn - i);
  const tilt = Math.min(1, Math.max(0, (Math.abs(n[2]) - 0.12) / 0.5));
  return c.mirror(stripe + ((n[2] > 0 ? 0.97 : 0.04) - stripe) * tilt);
}

/**
 * Where a part's own points go: turned and moved, never bent. A `mirrored`
 * one also changes left for right, so its faces run the other way round.
 */
interface Pose {
  at: (p: P3) => P3;
  mirrored?: boolean;
}

/** A part drawn where its points say. */
const IN_PLACE: Pose = { at: (p) => p };

/** What a bar may be told: see `Metalwork.bar`. */
interface BarOptions {
  r1?: number;
  sides?: number;
  s?: Surface;
  caps?: "none" | "start" | "end" | "both";
}

/** The metalworking tools of one part, in the pose it is drawn in. */
function metalwork(kitAt: KitAt, c: Chrome, pose: Pose = IN_PLACE) {
  /**
   * The regular polygon of `n` corners about `m`, squashed as its
   * half-axes `x` and `y` say: its corners run from `y` over `x`,
   * counter-clockwise seen from the side it faces. Drawn as a flat
   * one-sided lathe in a frame that spans its plane, with the frame's
   * scale kept near one so the texture's is too.
   */
  const flat = (m: P3, x: P3, y: P3, n: number, s?: Surface) => {
    const r = Math.max(size(x), size(y));
    const axis = (v: P3): V3 => [-v[0] / r, v[2] / r, -v[1] / r];
    kitAt({
      origin: [-m[0], m[2], -m[1]],
      along: axis(x),
      inward: axis(y),
    }).lathe(
      0,
      0,
      [
        [r, 0],
        [0, 0],
      ],
      n,
      s ?? toneOf(c, unit(cross(y, x))),
    );
  };

  /** A triangle, its corners counter-clockwise seen from outside. */
  const tri = (p0: P3, q0: P3, r0: P3, s?: Surface) => {
    const p = pose.at(p0);
    const [q, r] = pose.mirrored
      ? [pose.at(r0), pose.at(q0)]
      : [pose.at(q0), pose.at(r0)];
    const m = times(plus(plus(p, q), r), 1 / 3);
    flat(m, times(less(q, r), 1 / Math.sqrt(3)), less(p, m), 3, s);
  };

  /**
   * A four-cornered face: one flat piece where it is a parallelogram, else
   * two in one tone, so a slightly bent plate shows no seam.
   */
  const quad = (p0: P3, q0: P3, r0: P3, t0: P3, s?: Surface) => {
    const p = pose.at(p0);
    if (size(less(plus(p0, r0), plus(q0, t0))) > 1e-6) {
      const n = cross(less(pose.at(r0), p), less(pose.at(t0), pose.at(q0)));
      const tone = s ?? toneOf(c, unit(pose.mirrored ? times(n, -1) : n));
      tri(p0, q0, r0, tone);
      tri(p0, r0, t0, tone);
      return;
    }
    const m = times(plus(p, pose.at(r0)), 0.5);
    flat(m, less(pose.at(pose.mirrored ? t0 : q0), m), less(p, m), 4, s);
  };

  /**
   * A bar of flat sides from `p` to `q`, `r0` thick (half its width) at
   * `p` and `r1` at `q`, one side to the front; each side takes the tone it
   * would mirror unless `s` paints the whole bar.
   */
  const bar = (p: P3, q: P3, r0: number, opts: BarOptions = {}) => {
    const { r1 = r0, sides = 6, s, caps = "none" } = opts;
    const u = unit(less(q, p));
    const ref: P3 = Math.abs(u[1]) > 0.9 ? [0, 0, 1] : [0, 1, 0];
    const x = unit(cross(u, ref));
    const y = cross(x, u);
    const off = (r: number, i: number): P3 => {
      const t = (2 * Math.PI * (i + 0.5)) / sides;
      return plus(times(x, r * Math.sin(t)), times(y, r * Math.cos(t)));
    };
    const corner = (m: P3, r: number, i: number) => plus(m, off(r, i));
    for (let i = 0; i < sides; i++)
      quad(
        corner(p, r0, i),
        corner(p, r0, i + 1),
        corner(q, r1, i + 1),
        corner(q, r1, i),
        s,
      );
    const cap = (m: P3, r: number, up: boolean) => {
      const o = pose.at(m);
      const half = (i: number) => less(pose.at(plus(m, off(r, i))), o);
      const over = half(sides / 4);
      flat(
        o,
        up === !pose.mirrored ? over : times(over, -1),
        half(0),
        sides,
        s,
      );
    };
    if (caps === "end" || caps === "both") cap(q, r1, true);
    if (caps === "start" || caps === "both") cap(p, r0, false);
  };

  /**
   * A hydraulic piston from `p` to `q`: a sleeve `r` thick over `share` of
   * the way and a thin bright rod out of its end.
   */
  const piston = (p: P3, q: P3, r: number, share = 0.55) => {
    const m = mix(p, q, share);
    bar(p, m, r, { sides: 4, caps: "end" });
    bar(m, q, r * 0.5, { sides: 3, s: c.top });
  };

  /** A flat disc about `m`, facing `n`. */
  const disc = (m: P3, n: P3, r: number, sides: number, s?: Surface) => {
    const u = unit(n);
    const ref: P3 = Math.abs(u[2]) > 0.9 ? [0, 1, 0] : [0, 0, 1];
    const x = unit(cross(u, ref));
    const o = pose.at(m);
    const turned = (v: P3) => less(pose.at(plus(m, times(v, r))), o);
    const over = turned(x);
    flat(
      o,
      pose.mirrored ? times(over, -1) : over,
      turned(cross(x, u)),
      sides,
      s,
    );
  };

  /** A cable from `p` to `q`: one thin dark strip of metal hose. */
  const cable = (p: P3, q: P3, r: number) => {
    bar(p, q, r, { sides: 3, s: c.under });
  };

  return { tri, quad, bar, piston, disc, cable };
}

type Metalwork = ReturnType<typeof metalwork>;

/** The same point on the other side of the middle. */
const flip = (p: P3): P3 => [-p[0], p[1], p[2]];

/**
 * Draws `half` twice: as it is, on the `+a` side, and mirrored on the
 * other. `sg` is the side: 1 or -1.
 */
function bothSides(
  kitAt: KitAt,
  c: Chrome,
  half: (m: Metalwork, sg: 1 | -1) => void,
  at: (p: P3) => P3 = IN_PLACE.at,
): void {
  half(metalwork(kitAt, c, { at }), 1);
  half(metalwork(kitAt, c, { at: (p) => at(flip(p)), mirrored: true }), -1);
}

/** A ball at `(a, d, h)`: light above, dark below. */
function ball(k: Kit, c: Chrome, [a, d, h]: P3, r: number): void {
  const ring = (deg: number): [number, number] => {
    const t = (deg * Math.PI) / 180;
    return [Math.abs(deg) === 90 ? 0 : r * Math.cos(t), h + r * Math.sin(t)];
  };
  k.lathe(a, d, [ring(-90), ring(-25)], 6, c.under);
  k.lathe(a, d, [ring(-25), ring(25)], 6, c.side);
  k.lathe(a, d, [ring(25), ring(90)], 6, c.top);
}

/**
 * A drum lying along the wall from `a0` to `a1`, its axis at `(d, h)`:
 * light over dark, as a polished roller is.
 */
function roller(
  kitAt: KitAt,
  c: Chrome,
  a0: number,
  a1: number,
  [d, h]: readonly [number, number],
  r: number,
  sides: 6 | 8,
): void {
  const k = kitAt(sideways(FRONT));
  const arc = (from: number) =>
    Array.from({ length: sides / 2 + 1 }, (_, i): [number, number] => {
      const t = from + (2 * Math.PI * i) / sides;
      return [-d + r * Math.cos(t), h + r * Math.sin(t)];
    });
  k.extrude(arc(0), a0, a1, c.mirror(0.92));
  k.extrude(arc(Math.PI), a0, a1, c.mirror(0.2));
}

/** A short upright disc on the axis `(0, d)`: its rim and its upper face. */
function rung(
  k: Kit,
  c: Chrome,
  d: number,
  [h0, h1]: readonly [number, number],
  r: number,
  sides: number,
): void {
  k.lathe(
    0,
    d,
    [
      [r, h0],
      [r, h1],
    ],
    sides,
    c.mirror(0.66),
  );
  k.lathe(
    0,
    d,
    [
      [r, h1],
      [0, h1],
    ],
    sides,
    c.top,
  );
}

// The forearm and its hand, in metres, from the elbow's axis up.

/**
 * The forearm's measures: the elbow's drum (`drum`, `[radius, half
 * length]`) and its dark hub, the cuff over it, the two bars `apart` from
 * the middle up to the wrist, and the hand's base bar.
 */
const FOREARM = {
  drum: [0.036, 0.026],
  hub: 0.017,
  cuff: [0.03, 0.1, 0.039],
  bars: { apart: 0.021, r: 0.0105, from: 0.095, to: 0.262 },
  piston: { d: 0.02, r: 0.0125 },
  wrist: [0.255, 0.274, 0.029],
  palm: { h: 0.282, half: 0.034, r: 0.011 },
} as const;

/**
 * The four fingers: `a` of the foot of the hand bone, `a` and `h` of the
 * knuckle, and the three joints' lengths. The thumb is apart, since it
 * starts at the side of the palm.
 */
const FINGERS = [
  { foot: 0.026, a: 0.037, h: 0.35, joints: [0.052, 0.035, 0.028] },
  { foot: 0.009, a: 0.013, h: 0.36, joints: [0.058, 0.039, 0.03] },
  { foot: -0.009, a: -0.012, h: 0.355, joints: [0.053, 0.036, 0.028] },
  { foot: -0.026, a: -0.035, h: 0.342, joints: [0.041, 0.029, 0.023] },
] as const;

/** How far each finger joint bends on from the last one, in radians. */
const CURL = [0.18, 0.5, 0.5] as const;

/** The thumb's corners from the side of the palm to its tip. */
const THUMB: readonly P3[] = [
  [0.032, 0.006, 0.286],
  [0.062, 0.02, 0.318],
  [0.079, 0.034, 0.352],
  [0.083, 0.052, 0.38],
];

/**
 * The torn end of an arm that was cut off by a press: how far it is bent,
 * in radians (20 degrees), its stub's length and thickness, the splinters,
 * each `[a, d, length]` off the stub's end, and the four cables' corners
 * from the elbow to where each was torn off.
 */
const TORN = {
  bend: 0.35,
  stub: [0.066, 0.026],
  splinters: [
    [0.016, 0.01, 0.04],
    [-0.015, 0.01, 0.016],
    [0.001, -0.016, 0.028],
  ],
  cables: [
    [
      [0.024, 0.022, -0.02],
      [0.05, 0.034, -0.044],
      [0.05, 0.038, -0.082],
    ],
    [
      [-0.016, 0.024, -0.014],
      [-0.046, 0.036, -0.012],
      [-0.06, 0.044, -0.04],
    ],
    [
      [-0.014, -0.02, -0.03],
      [-0.024, -0.034, -0.07],
      [-0.012, -0.044, -0.112],
    ],
    [
      [0.024, -0.016, -0.02],
      [0.052, -0.022, -0.014],
      [0.066, -0.024, 0.014],
    ],
  ],
} as const;

/**
 * A forearm with its hand, built along +h from the elbow, the palm to the
 * front and the thumb on `+a`, used by both kinds: `torn` ends it below the
 * elbow as the press left it, `spread` is the angle between two fingers,
 * and `pins` draws the finger joints' dark pins, which only the arm under
 * glass is looked at closely enough to need.
 */
function forearm(
  m: Metalwork,
  c: Chrome,
  opts: { torn: boolean; spread: number; pins: boolean },
): void {
  const F = FOREARM;
  const [dr, dh] = F.drum;
  m.bar([0, -dh, 0], [0, dh, 0], dr, { caps: "both" });
  for (const sg of [-1, 1])
    m.disc([0, sg * (dh + 0.004), 0], [0, sg, 0], F.hub, 6, c.joint);
  const [c0, c1, cr] = F.cuff;
  m.bar([0, 0, c0], [0, 0, c1], cr, { caps: "both" });
  const B = F.bars;
  for (const sg of [-1, 1]) {
    m.bar([sg * B.apart, 0, B.from], [sg * B.apart, 0, B.to], B.r);
    m.piston(
      [0, sg * F.piston.d, B.from],
      [0, sg * F.piston.d * 0.6, B.to],
      F.piston.r,
    );
  }
  m.cable([0.036, 0.016, B.from], [0.028, 0.01, B.to], 0.004);
  const [w0, w1, wr] = F.wrist;
  m.bar([0, 0, w0], [0, 0, w1], wr, { caps: "both" });
  const P = F.palm;
  m.bar([-P.half, 0, P.h], [P.half, 0, P.h], P.r, { sides: 4, caps: "both" });
  const link = (p: P3, q: P3, j: number, side: P3) => {
    if (opts.pins) {
      const pin = times(side, 0.0115 - 0.0015 * j);
      m.bar(less(p, pin), plus(p, pin), 0.0098 - 0.0012 * j, {
        caps: "both",
        s: c.under,
      });
    }
    m.bar(p, q, 0.0104 - 0.0017 * j, { sides: j < 2 ? 4 : 3, caps: "end" });
  };
  FINGERS.forEach((f, i) => {
    let p: P3 = [f.a, 0.004, f.h];
    m.bar([f.foot, 0, P.h], p, 0.0068, { sides: 3 });
    const lean = (1.5 - i) * opts.spread;
    let bend = 0;
    f.joints.forEach((len, j) => {
      bend += CURL[j] ?? 0;
      const q = plus(
        p,
        times(
          [
            Math.sin(lean) * Math.cos(bend),
            Math.sin(bend),
            Math.cos(lean) * Math.cos(bend),
          ],
          len,
        ),
      );
      link(p, q, j, [Math.cos(lean), 0, -Math.sin(lean)]);
      p = q;
    });
  });
  THUMB.slice(1).forEach((q, j) => {
    link(THUMB[j] ?? q, q, j, [0.45, -0.75, 0.48]);
  });
  if (!opts.torn) return;
  // What the press left of the elbow: a stub of the upper arm bent out of
  // line, its end split in splinters, and the cables torn off below it.
  const T = TORN;
  const along: P3 = [Math.sin(T.bend), 0, -Math.cos(T.bend)];
  const stub = times(along, T.stub[0]);
  m.bar([0, 0, 0], stub, T.stub[1], { sides: 6, caps: "end" });
  for (const [a, d, len] of T.splinters) {
    const p = plus(stub, [a, d, 0.012]);
    m.bar(p, plus(p, plus(times(along, len), [a, d, 0])), 0.011, {
      r1: 0.002,
      sides: 3,
    });
  }
  for (const [p, q, r] of T.cables) {
    m.cable(p, q, 0.0045);
    m.bar(q, r, 0.0045, { r1: 0.002, sides: 3, s: c.side });
  }
}

// The skeleton. Points are `[a, d, h]` in metres; the skull's are in
// centimetres from the chin's height.

/** Where the skull's own centimetres stand: its chin and its scale. */
export const SKULL = { h: 1.59, d: 0.012, cm: 0.0104 } as const;

/** The colour of the teeth: worn ivory, as a man's are. */
export const IVORY: Rgb = [0.84, 0.79, 0.64];

/** The eyes' red. */
const EYE_RED: Rgb = [1.0, 0.07, 0.03];

/** The corners of the skull's half on the `+a` side. */
const S = {
  // The cranium's ring under the dome and the brow's, front to back.
  g0: [0, 8.9, 20.8],
  g1: [4.47, 7.1, 20.8],
  g2: [7.23, 2.4, 20.8],
  g3: [7.23, -3.4, 20.8],
  g4: [4.47, -8.1, 20.8],
  g5: [0, -9.9, 20.8],
  b0: [0, 9.8, 16.6],
  b1: [3.4, 10.0, 17.2],
  b2: [6.7, 8.0, 17.9],
  b3: [7.9, 3.4, 17.4],
  b4: [8.1, -1.8, 16.6],
  b5: [6.2, -8.2, 16.2],
  b6: [0, -10.4, 16.0],
  // The brow's hard lower edge, low in the middle.
  l0: [0, 10.3, 14.6],
  l1: [3.4, 10.7, 15.7],
  l2: [7.0, 8.5, 17.0],
  l3: [7.9, 4.6, 16.2],
  // The socket's rim.
  s0: [1.5, 9.0, 14.4],
  s1: [3.6, 9.3, 15.3],
  s2: [6.6, 7.5, 16.3],
  s3: [7.2, 6.2, 14.2],
  s4: [5.9, 7.6, 12.7],
  s5: [2.9, 8.9, 12.4],
  s6: [1.4, 9.2, 13.2],
  // The nose's hole, the cheekbone and its arch back to the ear.
  x1: [0, 10.2, 13.0],
  x2: [1.5, 9.4, 9.9],
  x3: [0, 9.7, 9.4],
  y2: [2.4, 9.1, 9.0],
  y3: [4.6, 8.7, 9.4],
  y4: [6.9, 6.6, 10.3],
  y5: [8.0, 3.6, 11.2],
  y6: [8.1, -0.6, 11.8],
  z5: [8.1, 3.4, 13.7],
  z6: [8.1, -0.6, 13.7],
  u4: [4.6, 4.6, 9.4],
  // The upper gum.
  w0: [0, 10.1, 7.9],
  w1: [2.3, 9.4, 7.9],
  w2: [4.2, 7.2, 8.2],
  w3: [4.6, 4.6, 8.8],
  // The back of the head down to the neck.
  n3: [7.4, -2.2, 11.8],
  n4: [5.4, -7.0, 11.4],
  n5: [0, -9.0, 11.0],
  // The jaw: its gum, chin, lower edge and the branch up to the ear.
  j0: [0, 9.8, 4.7],
  j1: [2.5, 9.1, 4.6],
  j2: [5.3, 6.4, 5.4],
  j3: [6.0, 2.6, 6.8],
  p0: [0, 10.3, 2.8],
  p1: [2.8, 9.6, 2.6],
  q0: [0, 9.0, 0],
  q1: [2.9, 8.0, 0],
  q2: [5.6, 4.8, 0.9],
  q3: [6.8, -0.8, 4.2],
  q4: [6.7, -2.8, 5.6],
  r3: [7.1, 0.6, 10.4],
  r4: [6.9, -2.6, 10.6],
  k0: [0, -1.0, 3.6],
} as const satisfies Record<string, P3>;

/**
 * The cranium's dome over the ring of the corners `g0` to `g5`: the
 * ring's middle, half width and half depth, and the dome's profile as
 * `[share of the ring, height]`.
 */
const DOME = {
  d: -0.5,
  a: 7.6,
  deep: 9.4,
  low: [
    [1, 20.8],
    [0.93, 22.4],
  ],
  high: [
    [0.93, 22.4],
    [0.72, 24.0],
    [0, 25],
  ],
} as const;

/** The half skull's faces, their corners counter-clockwise from outside. */
const SKULL_FACES: readonly (readonly P3[])[] = [
  [S.b0, S.b1, S.g1, S.g0],
  [S.b1, S.b2, S.g2, S.g1],
  [S.b2, S.b3, S.g2],
  [S.b3, S.b4, S.g3, S.g2],
  [S.b4, S.b5, S.g4, S.g3],
  [S.b5, S.b6, S.g5, S.g4],
  [S.l0, S.l1, S.b1, S.b0],
  [S.l1, S.l2, S.b2, S.b1],
  [S.l2, S.l3, S.b3, S.b2],
  [S.s0, S.s1, S.l1, S.l0],
  [S.s1, S.s2, S.l2, S.l1],
  [S.s2, S.s3, S.l3, S.l2],
  [S.x1, S.s6, S.s0, S.l0],
  [S.x2, S.s5, S.s6, S.x1],
  [S.x2, S.y2, S.y3, S.s5],
  [S.y3, S.y4, S.s4, S.s5],
  [S.y4, S.s3, S.s4],
  [S.y4, S.y5, S.z5, S.s3],
  [S.y5, S.y6, S.z6, S.z5],
  [S.s3, S.z5, S.l3],
  [S.z5, S.b3, S.l3],
  [S.z5, S.z6, S.b4, S.b3],
  [S.y4, S.y3, S.u4],
  [S.y5, S.y4, S.u4],
  [S.x3, S.y2, S.x2],
  [S.w0, S.w1, S.y2, S.x3],
  [S.w1, S.w2, S.y3, S.y2],
  [S.w2, S.w3, S.u4, S.y3],
  [S.z6, S.n3, S.n4, S.b5, S.b4],
  [S.y6, S.n3, S.z6],
  [S.n4, S.n5, S.b6, S.b5],
  [S.p0, S.p1, S.j1, S.j0],
  [S.p1, S.q2, S.j2, S.j1],
  [S.q0, S.q1, S.p1, S.p0],
  [S.q1, S.q2, S.p1],
  [S.q2, S.q3, S.j3, S.j2],
  [S.q3, S.r3, S.j3],
  [S.q3, S.q4, S.r4, S.r3],
  [S.q0, S.k0, S.q1],
  [S.q1, S.k0, S.q2],
  [S.q2, S.k0, S.q3],
];

/**
 * The teeth: eight to a row on an arch round `d`, `[radius, tooth's
 * width]`, the angle from the middle of each tooth of a half row, and the
 * rows' heights, in the skull's centimetres.
 */
const TEETH = {
  d: 4.7,
  r: 4.7,
  angles: [6.8, 20.5, 34.5, 49],
  rows: [
    { h: [6.35, 8.05], width: 0.92 },
    { h: [4.55, 6.15], width: 0.84 },
  ],
} as const;

/** The eyes: the middle of the lit disc and its radius, in centimetres. */
const EYE = { a: 3.8, d: 6.35, h: 14.1, r: 0.98, ring: 1.45 } as const;

/** The skull: its shell, its dark inside, the eyes, the teeth, the jaw's pistons. */
function skull(k: Kit, kitAt: KitAt, s: Surfaces, c: Chrome): void {
  const { h: h0, d: d0, cm } = SKULL;
  const at = (p: P3): P3 => [p[0] * cm, d0 + p[1] * cm, h0 + p[2] * cm];
  const box = (
    a: number,
    d: readonly [number, number],
    h: readonly [number, number],
  ) => {
    k.box(
      -a * cm,
      a * cm,
      d0 + d[0] * cm,
      d0 + d[1] * cm,
      h0 + h[0] * cm,
      h0 + h[1] * cm,
      c.joint,
    );
  };
  // Behind every hole in the shell it is dark.
  box(7.2, [0, 5.4], [11.8, 17.9]);
  box(1.9, [4, 8.4], [9.2, 13.4]);
  box(4.4, [-4, 4.4], [2.4, 5.6]);
  box(5.3, [-3, 3.6], [5.6, 11]);
  k.cylinder(
    0,
    d0 + TEETH.d * cm,
    h0 + 4 * cm,
    h0 + 8.6 * cm,
    4.35 * cm,
    12,
    c.joint,
    false,
  );

  // The dome, a round lathe squashed to the skull's plan.
  const D = DOME;
  const dome = kitAt({
    origin: [0, h0, -(d0 + D.d * cm)],
    along: [-D.a * cm, 0, 0],
    inward: [0, 0, -D.deep * cm],
  });
  const up = (p: readonly (readonly [number, number])[]) =>
    p.map(([r, h]) => [r, h * cm] as const);
  dome.lathe(0, 0, up(D.low), 10, c.mirror(0.8));
  dome.lathe(0, 0, up(D.high), 10, c.top);

  bothSides(
    kitAt,
    c,
    (m) => {
      for (const f of SKULL_FACES) {
        const [p, q, r, t, v] = f;
        if (!p || !q || !r) continue;
        if (!t) m.tri(p, q, r);
        else m.quad(p, q, r, t);
        if (t && v) m.tri(p, t, v);
      }
      const E = EYE;
      m.disc([E.a, E.d, E.h], [0, 1, 0], E.ring, 8, c.side);
      m.disc([E.a, E.d + 0.4, E.h], [0, 1, 0], E.r, 8, s.blink(EYE_RED, 0));
      m.piston([5.9, 6.6, 9.8], [5.6, 6.0, 3.4], 0.5);
      // A dark wall in the skull's middle, from behind the nose up under the
      // brow: no way to see from one socket out through the other.
      m.quad(
        [0.05, 5.3, 11.8],
        [0.05, 9.7, 11.8],
        [0.05, 9.7, 16.6],
        [0.05, 5.3, 16.6],
        c.joint,
      );
      m.tri([0.05, 5.3, 16.6], [0.05, 9.7, 16.6], [0.05, 5.3, 23.6], c.joint);
      // The works behind the temple: a short drum out of the skull.
      m.bar([6, -3, 18], [8.25, -3, 18], 2.3, { caps: "end" });
      m.disc([8.6, -3, 18], [1, 0, 0], 1.5, 6, c.joint);
    },
    at,
  );

  const T = TEETH;
  for (const row of T.rows)
    for (const sg of [-1, 1])
      for (const deg of T.angles) {
        const t = (sg * deg * Math.PI) / 180;
        const f = yawed(FRONT, 0, d0 + T.d * cm, -t);
        const w = (row.width / 2) * cm;
        const lift = h0 + (deg > 40 ? 0.25 * cm : 0);
        kitAt(f).panel(
          -w,
          w,
          T.r * cm,
          lift + row.h[0] * cm,
          lift + row.h[1] * cm,
          s.tinted(IVORY, LAYER.decal),
        );
      }
}

/** The recipe's own frame: the origin, facing north. */
const FRONT = frameAt([0, 0, 0], 0);

/** The trunk's corners on the `+a` side: the breast, the back, the hips. */
const TRUNK = {
  breast: {
    inner: [
      [0.02, 0.078, 1.492],
      [0.02, 0.106, 1.405],
      [0.02, 0.141, 1.297],
      [0.02, 0.144, 1.283],
      [0.02, 0.12, 1.185],
    ],
    outer: [
      [0.056, 0.07, 1.498],
      [0.062, 0.095, 1.405],
      [0.129, 0.107, 1.294],
      [0.13, 0.109, 1.28],
      [0.11, 0.09, 1.185],
    ],
    tones: [0.75, 0.52, 0.95, 0.22],
    wing: [
      [0.115, 0.075, 1.335],
      [0.176, 0.035, 1.32],
      [0.18, 0.03, 1.265],
      [0.16, 0.025, 1.2],
    ],
  },
  back: [
    [0.03, -0.092, 1.475],
    [0.055, -0.1, 1.29],
    [0.15, -0.055, 1.355],
    [0.15, -0.05, 1.472],
  ],
  hipTop: [
    [0.02, 0.08, 1.005],
    [0.075, 0.075, 1.02],
    [0.148, 0.045, 1.06],
    [0.155, -0.02, 1.064],
    [0.1, -0.075, 1.05],
    [0.02, -0.085, 1.02],
  ],
  hipLow: [
    [0.02, 0.062, 0.915],
    [0.055, 0.055, 0.91],
    [0.1, 0.03, 0.965],
    [0.11, -0.02, 0.97],
    [0.075, -0.06, 0.94],
    [0.02, -0.068, 0.92],
  ],
} as const satisfies Record<string, unknown>;

/** The spine's nine discs: the lowest one's height, their pitch and size. */
const SPINE = { h: 0.99, pitch: 0.05, r: 0.046, thick: 0.034 } as const;

/**
 * The trunk's pistons on the `+a` side, `[from, to, thickness]`: the
 * collar's and the breast's to the shoulder's ball, and the belly's from
 * the works in the breast to those between the hips.
 */
export const TRUNK_PISTONS: readonly (readonly [P3, P3, number])[] = [
  [[0.045, 0.066, 1.494], [0.215, 0.012, 1.475], 0.0145],
  [[0.14, 0.055, 1.31], [0.207, 0.02, 1.425], 0.015],
  [[0.093, 0.03, 1.225], [0.08, 0.01, 0.985], 0.0195],
];

/** The trunk: neck, breast, back, spine and hips. */
function trunk(k: Kit, kitAt: KitAt, c: Chrome): void {
  // Neck, and the spine from the hips up behind the breast.
  k.cylinder(0, 0, 1.44, 1.68, 0.034, 6, c.joint, false);
  for (const h of [1.505, 1.55, 1.595]) rung(k, c, 0, [h, h + 0.03], 0.055, 6);
  for (let i = 0; i < 9; i++) {
    const h = SPINE.h + i * SPINE.pitch;
    rung(k, c, -0.024 - 0.0075 * i, [h, h + SPINE.thick], SPINE.r, 6);
  }
  k.cylinder(0, -0.03, 0.96, 1.2, 0.027, 6, c.joint, false);
  // The works inside the breast and between the hips.
  k.box(-0.1, 0.1, -0.05, 0.07, 1.2, 1.46, c.joint);
  k.box(-0.09, 0.09, -0.055, 0.045, 0.93, 1.0, c.joint);
  // The breastbone, behind the gap between the two plates.
  k.panel(-0.03, 0.03, 0.098, 1.205, 1.4, c.under);
  roller(kitAt, c, -0.12, 0.12, [0, 0.945], 0.03, 6);
  for (const sg of [-1, 1]) {
    roller(kitAt, c, sg * 0.05, sg * 0.165, [0, 1.445], 0.036, 6);
    roller(kitAt, c, sg * 0.163, sg * 0.18, [0, 1.445], 0.052, 6);
    ball(k, c, [sg * 0.215, 0, 1.445], 0.05);
  }

  bothSides(kitAt, c, (w) => {
    const { inner, outer, wing } = TRUNK.breast;
    TRUNK.breast.tones.forEach((tone, i) => {
      const [p, q, r, t] = [inner[i + 1], outer[i + 1], outer[i], inner[i]];
      if (p && q && r && t) w.quad(p, q, r, t, c.mirror(tone));
    });
    const [w0, w1, w2, w3] = wing;
    w.tri(outer[2], w0, outer[1]);
    w.quad(outer[3], w2, w1, w0);
    w.quad(outer[4], w3, w2, outer[3]);
    w.tri(w0, [0.09, -0.01, 1.35], outer[1]);
    w.tri(w1, [0.09, -0.01, 1.35], w0, c.side);
    const [b0, b1, b2, b3] = TRUNK.back;
    w.tri(b0, b3, b2, c.mirror(0.8));
    w.tri(b0, b2, b1, c.mirror(0.3));
    // The ribs below the shoulder plates, over the dark works.
    for (const h of [1.202, 1.244, 1.286])
      w.quad(
        [0.03, -0.054, h + 0.028],
        [0.102, -0.054, h + 0.028],
        [0.102, -0.054, h],
        [0.03, -0.054, h],
        c.mirror(0.6),
      );
    const { hipTop: ht, hipLow: hl } = TRUNK;
    for (let i = 0; i < 5; i++) {
      const [p, q, r, t] = [hl[i], hl[i + 1], ht[i + 1], ht[i]];
      if (!p || !q || !r || !t) continue;
      w.quad(p, q, r, t);
      if (i > 0 && i < 4) w.quad(t, r, q, p, c.under);
    }
    for (const [p, q, r] of TRUNK_PISTONS) w.piston(p, q, r);
    // The neck's piston, and the cable that hangs from the skull.
    w.piston([0.058, 0.035, 1.495], [0.05, 0.022, 1.635], 0.012);
    w.cable([0.064, -0.015, 1.69], [0.085, 0.035, 1.46], 0.0055);
  });
}

/** The arms' joints on the `+a` side. */
const ARM = {
  shoulder: [0.225, 0, 1.435],
  elbow: [0.292, -0.03, 1.165],
  wrist: [0.338, 0.05, 0.92],
  spread: 0.1,
} as const satisfies Record<string, unknown>;

/**
 * The pose of the arm on the `-a` side, a right one as the build is: the
 * elbow's end at the elbow, the forearm down to the wrist, the thumb to
 * the front and the palm to the body. The other arm is its mirror image.
 */
export const ARM_POSE = ((): ((p: P3) => P3) => {
  const e = flip(ARM.elbow);
  const up = unit(less(flip(ARM.wrist), e));
  const palm = unit(cross([0, 1, 0], up));
  const thumb = cross(up, palm);
  return ([a, d, h]) =>
    plus(e, plus(plus(times(thumb, a), times(palm, d)), times(up, h)));
})();

/** Both arms. */
function arms(kitAt: KitAt, c: Chrome): void {
  bothSides(kitAt, c, (m) => {
    const { shoulder: sh, elbow: el } = ARM;
    m.bar(mix(sh, el, 0.1), mix(sh, el, 0.93), 0.024, { r1: 0.021 });
    for (const [a, d] of [
      [0.012, 0.036],
      [0.012, -0.036],
    ] as const) {
      const off: P3 = [a, d, 0];
      m.piston(
        plus(mix(sh, el, 0.24), off),
        plus(mix(sh, el, 0.92), times(off, 0.7)),
        0.0125,
      );
    }
  });
  const whole = { torn: false, spread: ARM.spread, pins: false };
  forearm(metalwork(kitAt, c, { at: ARM_POSE }), c, whole);
  forearm(
    metalwork(kitAt, c, { at: (p) => flip(ARM_POSE(p)), mirrored: true }),
    c,
    whole,
  );
}

/** The legs' joints on the `+a` side, and how far apart the feet step. */
const LEG = {
  hip: [0.098, 0, 0.945],
  knee: [0.122, 0.03, 0.5],
  ankle: [0.132, -0.03, 0.085],
  step: 0.095,
  toes: { knuckle: 0.105, tip: 0.18, apart: 0.021 },
  heel: -0.085,
} as const satisfies Record<string, unknown>;

/** Both legs, the one on the `+a` side a step ahead. */
function legs(k: Kit, kitAt: KitAt, c: Chrome): void {
  bothSides(kitAt, c, (m, sg) => {
    const L = LEG;
    const ahead = (p: P3, share: number): P3 =>
      plus(p, [0, sg * L.step * share, 0]);
    const hip: P3 = L.hip;
    const knee = ahead(L.knee, 0.5);
    const ankle = ahead(L.ankle, 1);
    // Hip and knee drums.
    roller(kitAt, c, sg * 0.108, sg * 0.158, [0, 0.945], 0.044, 6);
    const [ka, kd, kh] = knee;
    roller(kitAt, c, sg * (ka - 0.038), sg * (ka + 0.038), [kd, kh], 0.042, 8);
    for (const o of [-1, 1])
      m.disc([ka + o * 0.042, kd, kh], [o, 0, 0], 0.02, 6, c.joint);
    // Thigh: one thick bar that tapers to the knee, and two pistons beside it.
    const top = plus(hip, [0.036, 0.01, -0.01]);
    m.bar(top, mix(top, knee, 0.95), 0.04, { r1: 0.031 });
    m.piston(
      plus(hip, [-0.04, 0.02, -0.02]),
      plus(knee, [-0.03, 0.01, 0.04]),
      0.02,
      0.6,
    );
    m.piston(
      plus(hip, [0.0, -0.038, -0.02]),
      plus(knee, [0, -0.038, 0.03]),
      0.018,
      0.6,
    );
    // Shin: a cuff, two bars and a piston before and behind them.
    const down = (t: number) => mix(knee, ankle, t);
    m.bar(down(0.1), down(0.28), 0.041, { caps: "end" });
    for (const a of [-0.021, 0.021])
      m.bar(
        plus(down(0.26), [a, 0, 0]),
        plus(down(0.97), [a * 0.8, 0, 0]),
        0.0135,
      );
    m.piston(
      plus(down(0.24), [0, 0.029, 0]),
      plus(down(0.95), [0, 0.016, 0]),
      0.0165,
      0.6,
    );
    m.piston(
      plus(down(0.24), [0, -0.029, 0]),
      plus(down(0.95), [0, -0.018, 0]),
      0.0145,
      0.5,
    );
    // Foot: the ankle's drum, the plate and five toes.
    roller(
      kitAt,
      c,
      sg * (ankle[0] - 0.034),
      sg * (ankle[0] + 0.034),
      [ankle[1], ankle[2]],
      0.025,
      6,
    );
    // All of it has sloped tops: the floor's contact shadow blackens every
    // level face this low.
    const T = L.toes;
    const ridge = (a: number, half: number, h: number) =>
      [
        [a - half, 0],
        [a + half, 0],
        [a, h],
      ] as const;
    for (let i = -2; i <= 2; i++) {
      const short = Math.abs(i + 1) * 0.008;
      const root = plus(ankle, [i * 0.012, 0.012, -0.012]);
      const mid: P3 = [
        ankle[0] + i * T.apart,
        ankle[1] + T.knuckle - short,
        0.02,
      ];
      m.bar(root, mid, 0.0105, { sides: 3 });
      const a = sg * mid[0];
      k.extrude(
        ridge(a, 0.0065, 0.02),
        mid[1] - 0.008,
        ankle[1] + T.tip - short,
        // In turns, or the five read as one block from the side.
        i % 2 === 0 ? c.top : c.mirror(0.5),
      );
    }
    k.extrude(
      ridge(sg * ankle[0], 0.04, 0.034),
      ankle[1] + L.heel,
      ankle[1] + 0.075,
      c.mirror(0.6),
    );
    m.bar(
      plus(ankle, [0, -0.01, -0.02]),
      [ankle[0], ankle[1] - 0.066, 0.03],
      0.02,
      {
        sides: 4,
        caps: "end",
      },
    );
  });
}

/**
 * The steel skeleton: a man's bones in polished metal, upright on both
 * feet with one a step ahead, its arms a little away from the body. The
 * two eyes are its only lights.
 */
const steelSkeleton: HeroRecipe = ({ k, kitAt, s }) => {
  const c = chrome(s);
  legs(k, kitAt, c);
  trunk(k, kitAt, c);
  arms(kitAt, c);
  skull(k, kitAt, s, c);
};

/**
 * The case's measures: the plinth's top, the lower cap's two steps, the
 * glass from `foot` to `head` at radius `r`, the upper cap, the light ring
 * in the floor and the pin the arm stands on, up to the arm's elbow.
 */
export const CASE = {
  plinth: 0.95,
  steps: [
    [0.2, 0.95, 0.985],
    [0.182, 0.985, 1.015],
  ],
  glass: { r: 0.168, foot: 1.015, head: 1.7, bars: 6, half: 0.0018 },
  cap: { r: 0.182, step: 0.13 },
  light: [0.118, 0.158],
  elbow: 1.15,
} as const;

/** The light in the case: a cold white, as in a vault. */
const CASE_LIGHT: Rgb = [0.72, 0.88, 1.0];

/**
 * The arm in its case: a plain dark plinth, a glass cylinder between two
 * metal caps, drawn by its edges, lit from its floor and from its lid, and
 * in it a forearm with its hand standing on a pin, torn off at the elbow.
 */
const armCase: HeroRecipe = ({ k, kitAt, s, variant, kind }) => {
  const { hw, d0, d1, top } = heroHalf(kind, variant);
  const c = chrome(s);
  const C = CASE;
  const plinth = s.tinted([0.1, 0.105, 0.12], LAYER.decal);
  k.box(-hw + 0.02, hw - 0.02, d0 + 0.02, d1 - 0.02, 0, 0.05, c.joint);
  k.bevelBox(-hw, hw, d0, d1, 0.05, C.plinth, 0.012, plinth);
  for (const [r, h0, h1] of C.steps) {
    k.lathe(
      0,
      0,
      [
        [r, h0],
        [r, h1],
      ],
      20,
      c.mirror(0.42),
    );
    k.lathe(
      0,
      0,
      [
        [r, h1],
        [0, h1],
      ],
      20,
      c.mirror(0.8),
    );
  }
  const G = C.glass;
  const [l0, l1] = C.light;
  const light = s.glow(CASE_LIGHT);
  const floor = G.foot + 0.004;
  k.lathe(
    0,
    0,
    [
      [l1, G.foot],
      [l1, floor],
      [l0, floor],
      [l0, G.foot],
    ],
    20,
    light,
  );
  k.lathe(
    0,
    0,
    [
      [0, G.head - 0.004],
      [l1, G.head - 0.004],
      [l1, G.head],
    ],
    20,
    light,
  );
  k.lathe(
    0,
    0,
    [
      [0, G.head],
      [C.cap.r, G.head],
      [C.cap.r, top - 0.018],
    ],
    20,
    c.mirror(0.42),
  );
  k.lathe(
    0,
    0,
    [
      [C.cap.r, top - 0.018],
      [C.cap.step, top],
      [0, top],
    ],
    20,
    c.mirror(0.8),
  );

  const glass = s.tinted(GLASS_EDGE);
  for (let i = 0; i < G.bars; i++)
    kitAt(yawed(FRONT, 0, 0, ((i + 0.5) * 2 * Math.PI) / G.bars)).box(
      -G.half,
      G.half,
      G.r - G.half,
      G.r + G.half,
      G.foot,
      G.head,
      glass,
    );
  for (const h of [G.foot + 0.006, G.head - 0.006])
    k.ring(0, 0, h, G.r, 0.004, 4, 20, glass, "up");

  k.lathe(
    0,
    0,
    [
      [0.03, G.foot],
      [0.012, G.foot + 0.018],
      [0, G.foot + 0.018],
    ],
    8,
    c.side,
  );
  k.cylinder(0, 0, G.foot, C.elbow - 0.03, 0.007, 6, c.top);
  forearm(metalwork(kitAt, c, { at: (p) => plus(p, [0, 0, C.elbow]) }), c, {
    torn: true,
    spread: 0.17,
    pins: true,
  });
};

/** This file's recipes. */
export const CHROME_RECIPES = {
  "steel-skeleton": steelSkeleton,
  "arm-case": armCase,
} satisfies Record<
  Extract<HeroKind, "steel-skeleton" | "arm-case">,
  HeroRecipe
>;
