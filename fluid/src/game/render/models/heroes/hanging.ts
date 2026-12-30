/**
 * The hanging figure (0.43.0): a white and black machine that hangs head
 * down from a hangar's ceiling over the aisle between the pads, and looks
 * down the hall at whoever comes in. From the ceiling down:
 *
 * - the mount: a dark round core in a big pale ring, on spokes;
 * - the trunk: thick black hoses with thin orange wires on them, which curl
 *   into the body from the front, and thin cables hanging loose round them;
 * - the upper body: a dark ring the hoses go into, a pale bracket and a
 *   drum with a red dot display on each side, and behind it a white shell
 *   bent like a C;
 * - the arms: a chain of dark boxes on an orange wire on each side, bowed
 *   outward, from the upper body to the lower one;
 * - the lower body: a white bowl with a ridge down its middle, dark boxes
 *   standing in it, and the struts of the neck;
 * - the head: a tall white slab bent round a hub, a thick C from the side
 *   and twice as high as wide from the front, with an upright black face
 *   let into it and one yellow eye, the only blinking light and the lowest
 *   light of the figure, with a steady core. The head gets about a third
 *   of the triangles.
 *
 * The figure does not move and makes no sound: it is built once, as any
 * hero, and gets no pose.
 *
 * The kit's primitives stand upright, and a shell that is bent two ways has
 * no upright faces. So its faces are made one by one: `corner` draws any
 * triangle as a flat disc of three sides and `patch` a slanted rectangle as
 * a box of no height, both in frames whose axes are not at right angles
 * (`createKit` places a point as a plain sum of the axes, and takes each
 * face's normal from the points it placed).
 *
 * Points are `[a, d, h]` in the hero's own terms, `d` to the front.
 */

import type { HeroKind } from "../../../world/types";
import { profileAlong, shade, sideways, yawed } from "../common";
import type { KitAt, Surfaces } from "../common";
import type { Surface, V3 } from "../../geometry";
import { DECAL_LIFT, frameAt, type Frame } from "../../kit";
import type { Rgb } from "../../looks";
import { heroHalf, type HeroRecipe } from "./common";

/** A point in the hero's terms: along, to the front, up. */
type P3 = readonly [a: number, d: number, h: number];

/** A point in the side view: to the front, up. */
type P2 = readonly [d: number, h: number];

/** The hero's own frame. */
const BASE: Frame = frameAt([0, 0, 0], 0);

/** Black rubber: the hoses and the loose cables. */
const RUBBER: Rgb = [0.045, 0.045, 0.052];
/** The side of a hose that catches the light. */
const RUBBER_SHINE: Rgb = [0.1, 0.1, 0.115];
/** The dark boxes and housings, a step off the hoses. */
const HOUSING: Rgb = [0.15, 0.15, 0.155];
/** The inside of the face, the darkest part. */
const FACE_BLACK: Rgb = [0.02, 0.02, 0.024];
/** The ring round the mount. */
const RING_GREY: Rgb = [0.62, 0.64, 0.66];
/** The wires along the trunk and through the arms. */
const WIRE_ORANGE: Rgb = [1.0, 0.5, 0.05];
/** The eye. */
const EYE_YELLOW: Rgb = [1.0, 0.78, 0.12];
/** The barrel round the eye. */
const BARREL_GREY: Rgb = [0.3, 0.3, 0.31];
/** The eye's core. */
const CORE_YELLOW: Rgb = [1.0, 0.86, 0.3];
/** The dot displays and the small lamps on the boxes. */
const DOT_RED: Rgb = [0.62, 0.05, 0.03];

const rad = (deg: number) => (deg * Math.PI) / 180;

/** The point at `deg` on a circle in the side view: 0 to the front, 90 up. */
const onCircle = (c: P2, r: number, deg: number): P2 => [
  c[0] + r * Math.cos(rad(deg)),
  c[1] + r * Math.sin(rad(deg)),
];

/** What every part here is drawn with. */
interface Pen {
  kitAt: KitAt;
  s: Surfaces;
}

/** The point a share `t` of the way from `p` to `q`. */
const between = (p: P3, q: P3, t: number): P3 => [
  p[0] + (q[0] - p[0]) * t,
  p[1] + (q[1] - p[1]) * t,
  p[2] + (q[2] - p[2]) * t,
];

/** A point or a way in the hero's terms, in the world's. */
const world = ([a, d, h]: P3): V3 => [
  BASE.along[0] * a + BASE.inward[0] * d,
  h,
  BASE.along[2] * a + BASE.inward[2] * d,
];

/** The way from `p` to `q`, `k` times as long. */
const way = (p: P3, q: P3, k = 1): P3 => [
  (q[0] - p[0]) * k,
  (q[1] - p[1]) * k,
  (q[2] - p[2]) * k,
];

/**
 * How large a triangle's disc is in its own frame, which is how much of the
 * panel texture runs over it. The texture starts on one of its seams:
 * `WORN` shows it as a fine crack, `SMOOTH` stays inside the seam, so the
 * triangle has one even tone, `SEAM` times as bright as a plate.
 */
const WORN = 0.07;
const SMOOTH = 0.0005;
const SEAM = 0.82;

/** One triangle, seen from the side `p q r` runs counter-clockwise on. */
function corner(
  kitAt: KitAt,
  p: P3,
  q: P3,
  r: P3,
  s: Surface,
  unit: number,
): void {
  const c = between(p, between(q, r, 0.5), 2 / 3);
  // Run from the middle out, a disc faces down; `along` from `q` to `r`
  // instead of back turns it over.
  kitAt({
    origin: world(c),
    along: world(way(q, r, 1 / Math.sqrt(3) / unit)),
    inward: world(way(c, p, 1 / unit)),
  }).lathe(
    0,
    0,
    [
      [0, 0.2],
      [0, 0],
      [unit, 0],
    ],
    3,
    s,
  );
}

/** The shells' white, `k` as bright: the faces that turn away get a darker one. */
const tone = (s: Surfaces, k: number): Surface =>
  s.tinted(shade(s.panel.tint, k));

/** `tone` for a smooth face, which the seam has darkened already. */
const smooth = (s: Surfaces, k: number): Surface =>
  tone(s, Math.min(1, k / SEAM));

/** A four sided face, turned so it is seen from the side away from `inside`. */
function patch(
  kitAt: KitAt,
  p: P3,
  q: P3,
  r: P3,
  t: P3,
  inside: P3,
  s: Surface,
  unit: number = SMOOTH,
): void {
  // Two of its edges and the way out, in the right-handed (a, h, d).
  const u = [r[0] - p[0], r[2] - p[2], r[1] - p[1]] as const;
  const v = [t[0] - q[0], t[2] - q[2], t[1] - q[1]] as const;
  const o = [p[0] - inside[0], p[2] - inside[2], p[1] - inside[1]] as const;
  const out =
    (u[1] * v[2] - u[2] * v[1]) * o[0] +
    (u[2] * v[0] - u[0] * v[2]) * o[1] +
    (u[0] * v[1] - u[1] * v[0]) * o[2];
  const slip = [0, 1, 2].map(
    (i) => (p[i] ?? 0) + (r[i] ?? 0) - (q[i] ?? 0) - (t[i] ?? 0),
  );
  if (Math.hypot(...slip) < 1e-6) {
    // Opposite sides alike: a box of no height, seen from both sides, whose
    // plate of the texture ends at its edges.
    kitAt({
      origin: world(p),
      along: world(way(p, q)),
      inward: world(way(p, t)),
    }).box(0, 1, 0, 1, 0, 0, s);
    return;
  }
  if (out >= 0) {
    corner(kitAt, p, q, r, s, unit);
    corner(kitAt, p, r, t, s, unit);
  } else {
    corner(kitAt, r, q, p, s, unit);
    corner(kitAt, t, r, p, s, unit);
  }
}

/** A line of points moved `k` to its left. */
function beside(line: readonly P2[], k: number): P2[] {
  return line.map((p, i): P2 => {
    const q0 = line[Math.max(0, i - 1)] ?? p;
    const q1 = line[Math.min(line.length - 1, i + 1)] ?? p;
    const len = Math.hypot(q1[0] - q0[0], q1[1] - q0[1]) || 1;
    return [
      p[0] - ((q1[1] - q0[1]) / len) * k,
      p[1] + ((q1[0] - q0[0]) / len) * k,
    ];
  });
}

/** A line of points as a band `width` wide, for `extrude`. */
const band = (line: readonly P2[], width: number): P2[] => [
  ...beside(line, width / 2),
  ...beside(line, -width / 2).reverse(),
];

/** A smooth line through `points`, `per` pieces between each two. */
function through(points: readonly P2[], per: number): P2[] {
  const at = (i: number): P2 =>
    points[Math.min(points.length - 1, Math.max(0, i))] ?? [0, 0];
  const out: P2[] = [];
  for (let i = 0; i + 1 < points.length; i++) {
    const [p0, p1, p2, p3] = [at(i - 1), at(i), at(i + 1), at(i + 2)];
    for (let j = 0; j < per; j++) {
      const t = j / per;
      const mix = (x: 0 | 1) =>
        0.5 *
        (2 * p1[x] +
          (p2[x] - p0[x]) * t +
          (2 * p0[x] - 5 * p1[x] + 4 * p2[x] - p3[x]) * t * t +
          (3 * p1[x] - p0[x] - 3 * p2[x] + p3[x]) * t * t * t);
      out.push([mix(0), mix(1)]);
    }
  }
  out.push(at(points.length - 1));
  return out;
}

/** An arc of the side view, `steps` pieces from `from` to `to` degrees. */
const arc = (c: P2, r: number, from: number, to: number, steps: number): P2[] =>
  Array.from({ length: steps + 1 }, (_, i) =>
    onCircle(c, r, from + ((to - from) * i) / steps),
  );

/** The same part on both sides of the middle: `f(1)`, then `f(-1)`. */
function both(f: (side: 1 | -1) => void): void {
  f(1);
  f(-1);
}

/** A band of the side view, `width` across it, from `a0` to `a1`. */
function sagittal(
  { kitAt }: Pen,
  line: readonly P2[],
  width: number,
  a0: number,
  a1: number,
  s: Surface,
): void {
  profileAlong(kitAt, BASE, band(line, width), a0, a1, s);
}

/**
 * A square rod or a hanging cable from `p` to `q`: the line runs in the
 * upright plane through both, over `via`, points of `[share of the way,
 * height]` between them.
 */
function run(
  { kitAt }: Pen,
  p: P3,
  q: P3,
  width: number,
  s: Surface,
  via: readonly P2[] = [],
  across = width,
): void {
  const [da, dd] = [q[0] - p[0], q[1] - p[1]];
  const len = Math.hypot(da, dd);
  const line: P2[] = [
    [0, p[2]],
    ...via.map(([t, h]): P2 => [t * len, h]),
    [len, q[2]],
  ];
  const k = kitAt(yawed(BASE, p[0], p[1], Math.atan2(dd, da)));
  k.extrude(
    band(via.length > 0 ? through(line, 2) : line, width),
    -across / 2,
    across / 2,
    s,
  );
}

/** The part of a shell's cross section on one side: `[a, how far in from the rim]`. */
type Section = readonly P2[];

/**
 * A shell bent round `c`: `section(deg, mid)` swept over the angles `degs`
 * (`mid` is the middle of the piece the angle bounds), both sides of the
 * middle, each strip of the section in its own surface.
 */
function shell(
  { kitAt }: Pen,
  c: P2,
  r: number,
  degs: readonly number[],
  section: (deg: number, mid: number) => Section,
  inks: readonly Surface[],
): void {
  const at = (deg: number, [a, sink]: P2, side: number): P3 => {
    const [d, h] = onCircle(c, r - sink, deg);
    return [a * side, d, h];
  };
  for (let i = 0; i + 1 < degs.length; i++) {
    const [g0 = 0, g1 = 0] = [degs[i], degs[i + 1]];
    const mid = (g0 + g1) / 2;
    const [s0, s1] = [section(g0, mid), section(g1, mid)];
    const inside: P3 = [0, ...onCircle(c, r * 0.5, mid)];
    for (let j = 0; j + 1 < s0.length; j++) {
      const ink = inks[j];
      const [p0, p1, q0, q1] = [s0[j], s0[j + 1], s1[j], s1[j + 1]];
      if (!ink || !p0 || !p1 || !q0 || !q1) continue;
      const middle = j === 0 && p0[0] === 0 && q0[0] === 0;
      if (middle) {
        // One face across the middle instead of two halves.
        patch(
          kitAt,
          at(g0, p1, -1),
          at(g0, p1, 1),
          at(g1, q1, 1),
          at(g1, q1, -1),
          inside,
          ink,
        );
        continue;
      }
      both((side) => {
        patch(
          kitAt,
          at(g0, p0, side),
          at(g0, p1, side),
          at(g1, q1, side),
          at(g1, q0, side),
          inside,
          ink,
          j === 0 ? WORN : SMOOTH,
        );
      });
    }
  }
}

/** How far the head looks down, in degrees. */
const HEAD_PITCH = 30;
/** The head's radius: it is twice this high. */
const HEAD_R = 0.72;
/** The head's middle, from the front. */
const HEAD_D = 0.86;
/**
 * The head's bend, from its lower edge over the front to its upper one, in
 * degrees off the way it looks. The corner at 90 degrees under the hall's
 * level (`-90 + HEAD_PITCH`) is the figure's lowest point.
 */
const HEAD_DEGS: readonly number[] = [
  -82, -60, -47, -35, -32, -26, -17, 0, 15, 24, 30, 33, 52, 71, 90, 110,
];
/** The head's half width at each part of its bend: a little narrower at the ends. */
const headHalf = (deg: number) =>
  0.37 - 0.055 * (deg / 90) ** 2 - (deg < 0 ? 0.05 * (deg / 90) ** 2 : 0);
/** The half width of the face let into the head at each angle, nothing past the ends. */
const FACE_HALF: ReadonlyMap<number, number> = new Map([
  [-35, 0.055],
  [-32, 0.115],
  [-26, 0.16],
  [-17, 0.185],
  [0, 0.188],
  [15, 0.185],
  [24, 0.16],
  [30, 0.115],
  [33, 0.055],
]);
/** The angles the face ends at. */
const FACE_LOW = -35;
const FACE_HIGH = 33;
/** How far in from its front the head's rim ends. */
const RIM_DEEP = 0.16;
/** How deep the face lies in the head. */
const FACE_DEEP = 0.15;
/** Where the eye sits: this far above the middle of the way the head looks. */
const EYE_DEG = 7;
/** The eye's radius. */
const EYE_R = 0.09;
/**
 * The radius of its bright core: no wider, or its lower edge stands so far
 * out of the ball that the core is a stub from the side.
 */
const EYE_CORE = 0.042;

/** The head, its face, its eye and the works in its open side. */
function head(pen: Pen, c: P2): void {
  const { kitAt, s } = pen;
  const k = kitAt(BASE);
  const white = s.panel;
  const dark = s.tinted(HOUSING);
  const degs = HEAD_DEGS.map((g) => g - HEAD_PITCH);
  const [low = 0, high = 0] = [degs[0], degs[degs.length - 1]];
  const faceAt = (deg: number, mid: number) => {
    const g = mid + HEAD_PITCH;
    if (g < FACE_LOW || g > FACE_HIGH) return 0;
    return FACE_HALF.get(Math.round(deg + HEAD_PITCH)) ?? 0;
  };
  shell(
    pen,
    c,
    HEAD_R,
    degs,
    (deg, mid) => {
      const w = headHalf(deg + HEAD_PITCH);
      return [
        [faceAt(deg, mid), 0],
        [0.24, 0],
        [w - 0.022, 0.045],
        [w, RIM_DEEP],
      ];
    },
    [white, smooth(s, 0.82), smooth(s, 0.7)],
  );
  // The dark under the shell. The shell and the walls of the face are seen
  // from one side only, so this closes the hollow between them from rim to
  // rim, piece by piece on the shell's own edges.
  degs.forEach((g0, i) => {
    const g1 = degs[i + 1];
    if (g1 === undefined) return;
    const rim = (g: number, side: number): P3 => [
      side * headHalf(g + HEAD_PITCH),
      ...onCircle(c, HEAD_R - RIM_DEEP, g),
    ];
    patch(
      kitAt,
      rim(g0, -1),
      rim(g0, 1),
      rim(g1, 1),
      rim(g1, -1),
      [0, ...onCircle(c, HEAD_R, (g0 + g1) / 2)],
      dark,
    );
  });
  // The black band that stands over the top edge.
  const wHigh = headHalf(110);
  sagittal(
    pen,
    [onCircle(c, HEAD_R + 0.03, high), onCircle(c, HEAD_R - 0.17, high)],
    0.04,
    -wHigh,
    wHigh,
    s.tinted(RUBBER),
  );
  // The lower edge, cut to the shell's section.
  const wLow = headHalf(-82);
  const end = (a: number, sink: number): P3 => [
    a,
    ...onCircle(c, HEAD_R - sink, low),
  ];
  const within: P3 = [0, ...onCircle(c, HEAD_R, low + 20)];
  patch(
    kitAt,
    end(-0.24, 0),
    end(0.24, 0),
    end(0.24, RIM_DEEP),
    end(-0.24, RIM_DEEP),
    within,
    s.metal,
  );
  both((side) => {
    patch(
      kitAt,
      end(side * 0.24, 0),
      end(side * (wLow - 0.022), 0.045),
      end(side * wLow, RIM_DEEP),
      end(side * 0.24, RIM_DEEP),
      within,
      s.metal,
    );
  });

  // The face: black walls going in from its edge, and the black behind.
  const black = s.tinted(FACE_BLACK);
  const rows = [...FACE_HALF.entries()];
  rows.forEach(([g0, w0], i) => {
    const [g1, w1] = rows[i + 1] ?? [g0, w0];
    const mid = onCircle(c, HEAD_R, (g0 + g1) / 2 - HEAD_PITCH);
    const at = (g: number, w: number, r: number): P3 => [
      w,
      ...onCircle(c, r, g - HEAD_PITCH),
    ];
    if (g1 !== g0)
      both((side) => {
        patch(
          kitAt,
          at(g0, side * w0, HEAD_R),
          at(g0, side * w0, HEAD_R - FACE_DEEP),
          at(g1, side * w1, HEAD_R - FACE_DEEP),
          at(g1, side * w1, HEAD_R),
          [side, ...mid],
          s.tinted(shade(HOUSING, 0.45)),
        );
      });
  });
  // The upper and the lower end of the face.
  for (const g of [FACE_LOW, FACE_HIGH]) {
    const w = FACE_HALF.get(g) ?? 0;
    const at = (a: number, r: number): P3 => [
      a,
      ...onCircle(c, r, g - HEAD_PITCH),
    ];
    patch(
      kitAt,
      at(-w, HEAD_R),
      at(w, HEAD_R),
      at(w, HEAD_R - FACE_DEEP),
      at(-w, HEAD_R - FACE_DEEP),
      [0, ...onCircle(c, HEAD_R, g * 2 - HEAD_PITCH)],
      s.tinted(shade(HOUSING, 0.45)),
    );
  }
  sagittal(
    pen,
    arc(c, HEAD_R - FACE_DEEP + 0.012, -38 - HEAD_PITCH, 36 - HEAD_PITCH, 4),
    0.03,
    -0.2,
    0.2,
    black,
  );
  // The slide the eye runs on, a shade off the black.
  sagittal(
    pen,
    arc(c, HEAD_R - 0.115, -29 - HEAD_PITCH, 27 - HEAD_PITCH, 3),
    0.04,
    -0.115,
    0.115,
    s.tinted(shade(HOUSING, 0.5)),
  );

  // The eye: a ball in a barrel that looks where the head looks.
  const g = EYE_DEG - HEAD_PITCH;
  const seat = onCircle(c, HEAD_R - 0.06, g);
  const ahead = (out: number): P3 => [0, ...onCircle(seat, out, g)];
  const barrel = kitAt({
    origin: world(ahead(0)),
    along: world(way(ahead(0), ahead(1))),
    inward: world([-1, 0, 0]),
  });
  barrel.cylinderAlong(
    -0.08,
    0.015,
    0,
    0,
    EYE_R + 0.026,
    12,
    s.tinted(BARREL_GREY),
  );
  const ball = Array.from({ length: 7 }, (_, i): P2 => {
    const t = -Math.PI / 2 + (Math.PI * i) / 6;
    return [EYE_R * Math.cos(t), seat[1] + EYE_R * Math.sin(t)];
  });
  k.lathe(0, seat[0], ball, 12, s.blink(EYE_YELLOW, 0));
  // Its core does not breathe, so the eye is the brightest spot at its
  // dimmest too: a round lens that starts inside the ball and ends in front.
  barrel.cylinderAlong(0.04, 0.097, 0, 0, EYE_CORE, 14, s.signal(CORE_YELLOW));

  // The works in the open side: a pale plate and the hub's gear.
  both((side) => {
    sagittal(
      pen,
      arc(c, HEAD_R - 0.29, low + 8, high - 20, 5),
      0.13,
      side * 0.2,
      side * 0.27,
      s.metal,
    );
    // The arms that carry the plate and the shell from the hub.
    for (const deg of [-45, 55])
      sagittal(
        pen,
        [
          onCircle(c, 0.1, deg - HEAD_PITCH),
          onCircle(c, HEAD_R - 0.14, deg - HEAD_PITCH),
        ],
        0.11,
        side * 0.1,
        side * 0.24,
        dark,
      );
  });
  // Each runs through the head from side to side, so no two share a face.
  for (const [r, a, sides, ink] of [
    [0.24, 0.27, 10, dark],
    [0.18, 0.31, 10, s.metal],
    [0.08, 0.335, 8, dark],
  ] as const)
    k.cylinderAlong(-a, a, c[0], c[1], r, sides, ink);
}

/** The middle of the ring in the upper body, and of the drums on its sides. */
const HIP: P2 = [-0.28, 6.15];
/** The middle of the white shell behind, and its radius. */
const BACK: P2 = [-0.42, 6.05];
const BACK_R = 1.12;
/** The middle of the white bowl, and its radius. */
const BOWL: P2 = [-0.42, 4.98];
const BOWL_R = 0.95;

/** The round mount: the core, the pale ring round it and its spokes. */
function mount({ kitAt, s }: Pen, top: number, hw: number): void {
  const k = kitAt(BASE);
  k.lathe(
    0,
    0,
    [
      [0, top - 0.62],
      [0.62, top - 0.6],
      [0.66, top - 0.34],
      [0.98, top - 0.26],
      [0.98, top],
    ],
    14,
    s.tinted(shade(HOUSING, 0.8)),
  );
  const tube = 0.13;
  k.ring(0, 0, top - tube, hw - tube, tube, 5, 18, s.tinted(RING_GREY), "up");
  for (let i = 0; i < 6; i++)
    kitAt(yawed(BASE, 0, 0, rad(60 * i))).box(
      0.85,
      hw - tube,
      -0.04,
      0.04,
      top - 0.2,
      top - 0.09,
      s.tinted(HOUSING),
    );
}

/** The trunk of hoses, the orange wires on it and the loose cables. */
function trunk(pen: Pen, top: number): void {
  const { s } = pen;
  const rubber = s.tinted(RUBBER);
  const shine = s.tinted(RUBBER_SHINE);
  const wire = s.tinted(WIRE_ORANGE);
  const from = top - 0.55;
  /** The trunk's line in the side view, moved out by `out`. */
  const line = (out: number): P2[] =>
    through(
      [
        [-0.14 + out * 0.6, from],
        [0.0 + out * 0.8, 7.7],
        [0.34 + out, 6.95],
        [0.24 + out, 6.3],
        [-0.2, 6.08 - out * 0.3],
      ],
      2,
    );
  // The high part of a hose ends a little inside its wide part and the wires
  // on it a little further in, so the ends share no plane.
  const shorter = (path: readonly P2[], by: number): P2[] =>
    path.map((p, i): P2 => {
      const q = i === 0 ? path[1] : i === path.length - 1 ? path[i - 1] : p;
      const [x, y] = [(q?.[0] ?? p[0]) - p[0], (q?.[1] ?? p[1]) - p[1]];
      const t = by / (Math.hypot(x, y) || 1);
      return [p[0] + x * t, p[1] + y * t];
    });
  // Two sections, one wide and one high, make a hose of twelve sides.
  const hose = (path: readonly P2[], a: number, w: number) => {
    sagittal(pen, path, w, a - w * 0.3, a + w * 0.3, rubber);
    sagittal(pen, shorter(path, 0.01), w * 0.62, a - w / 2, a + w / 2, shine);
  };
  hose(line(0), 0, 0.3);
  both((side) => {
    hose(line(-0.03), side * 0.24, 0.26);
  });
  sagittal(pen, line(-0.24), 0.26, -0.24, 0.24, rubber);
  sagittal(pen, shorter(beside(line(0), 0.155), 0.015), 0.03, 0.04, 0.08, wire);
  sagittal(
    pen,
    shorter(beside(line(-0.03), 0.09), 0.015),
    0.03,
    -0.38,
    -0.34,
    wire,
  );

  // The loose cables, from the core out and down in arcs to the body.
  const loose: readonly (readonly [P3, P3, readonly P2[]])[] = [
    [
      [0.4, -0.45, from + 0.1],
      [0.62, -0.62, 6.75],
      [
        [1.9, 7.9],
        [2.4, 7.2],
      ],
    ],
    [
      [-0.5, 0.25, from + 0.1],
      [-0.5, -0.2, 6.4],
      [
        [-0.75, 7.7],
        [-0.6, 6.95],
      ],
    ],
    [
      [-0.45, -0.4, from + 0.1],
      [-0.66, -0.6, 6.75],
      [
        [2.4, 7.8],
        [2.7, 7.1],
      ],
    ],
    [
      [0.5, 0.3, from + 0.1],
      [0.47, -0.15, 6.4],
      [
        [-0.35, 7.7],
        [-0.3, 7.0],
      ],
    ],
  ];
  for (const [p, q, via] of loose) run(pen, p, q, 0.042, rubber, via);
}

/** The dots lit on the drums: no letter and no sign, a pattern only. */
const DRUM_DOTS: readonly string[] = ["....#.", ".##.##", "#####.", "####.#"];

/** A red dot display on a face at `a` that looks to `side`. */
function dots(
  { kitAt, s }: Pen,
  side: 1 | -1,
  a: number,
  [d, h]: P2,
  picture: readonly string[],
  step: number,
): void {
  const f = sideways(BASE);
  const k = kitAt({
    origin: f.origin,
    along: [f.along[0] * side, 0, f.along[2] * side],
    inward: [f.inward[0] * side, 0, f.inward[2] * side],
  });
  picture.forEach((row, y) => {
    [...row].forEach((ch, x) => {
      if (ch !== "#") return;
      const u = -side * d + (x - row.length / 2) * step;
      const v = h + (picture.length / 2 - y - 1) * step;
      const size = step * 0.7;
      k.panel(u, u + size, a + DECAL_LIFT, v, v + size, s.signal(DOT_RED));
    });
  });
}

/** The upper body: the ring, the drums, the brackets and the white C behind. */
function upperBody(pen: Pen): void {
  const { kitAt, s } = pen;
  const k = kitAt(BASE);
  const dark = s.tinted(HOUSING);
  const deep = s.tinted(shade(HOUSING, 0.6));
  k.ring(0, HIP[0] + 0.12, HIP[1], 0.42, 0.1, 4, 12, dark, "inward");
  // The housing behind the ring, and the spine down to the lower body.
  k.box(-0.4, 0.4, -0.74, -0.24, 5.74, 6.6, deep);
  profileAlong(
    kitAt,
    BASE,
    [
      [-0.72, 5.9],
      [-0.1, 5.9],
      [-0.02, 5.3],
      [-0.12, 4.7],
      [-0.75, 4.7],
      [-0.85, 5.3],
    ],
    -0.24,
    0.24,
    deep,
  );
  both((side) => {
    // Each smaller one starts inside the larger one.
    for (const [r, a0, a1, sides, ink] of [
      [0.36, 0.38, 0.56, 12, dark],
      [0.3, 0.43, 0.59, 12, s.metal],
      [0.24, 0.48, 0.6, 8, s.tinted(RUBBER)],
    ] as const)
      k.cylinderAlong(side * a0, side * a1, ...HIP, r, sides, ink);
    dots(pen, side, 0.6, HIP, DRUM_DOTS, 0.055);
    // The pale bracket round the front of the drum.
    sagittal(
      pen,
      arc(HIP, 0.5, -75, 95, 4),
      0.1,
      side * 0.38,
      side * 0.48,
      s.metal,
    );
  });

  shell(
    pen,
    BACK,
    BACK_R,
    Array.from({ length: 8 }, (_, i) => 98 + 20.7 * i),
    (deg) => {
      const w = 0.62 - 0.1 * ((deg - 170) / 75) ** 2;
      return [
        [0, 0],
        [0.32, 0],
        [w - 0.03, 0.07],
        [w, 0.2],
      ];
    },
    [s.panel, smooth(s, 0.82), smooth(s, 0.7)],
  );
  // Its inside, dark, and the ribs that hold it to the housing.
  sagittal(pen, arc(BACK, BACK_R - 0.15, 98, 243, 5), 0.05, -0.5, 0.5, deep);
  for (const deg of [135, 195])
    sagittal(
      pen,
      [onCircle(BACK, 0.25, deg), onCircle(BACK, BACK_R - 0.14, deg)],
      0.2,
      -0.3,
      0.3,
      dark,
    );
}

/** The arms: a chain of dark boxes on an orange wire, bowed outward. */
function arms(pen: Pen, hw: number): void {
  const { s } = pen;
  both((side) => {
    const joints: readonly P3[] = [
      [side * 0.42, -0.72, 6.95],
      [side * (hw - 0.62), -0.55, 6.5],
      [side * (hw - 0.3), -0.3, 5.85],
      [side * (hw - 0.34), -0.04, 5.35],
      // In the white plate at the bowl's front corner, clear of its rim.
      [side * 0.42, 0.15, 5.05],
    ];
    joints.forEach((p, i) => {
      const q = joints[i + 1];
      if (!q) return;
      run(pen, p, q, 0.075, s.tinted(WIRE_ORANGE));
      // A long box at each end, two short ones in each piece between.
      const long = i === 0 || i === 3;
      const cuts: readonly P2[] = long
        ? [[0.1, 0.9]]
        : [
            [0.08, 0.42],
            [0.6, 0.94],
          ];
      for (const [t0, t1] of cuts)
        run(
          pen,
          between(p, q, t0),
          between(p, q, t1),
          0.25,
          s.tinted(shade(HOUSING, long ? 1 : 1.3)),
          [],
          0.22,
        );
    });
  });
}

/** The lower body: the white bowl, what stands in it, and the neck to `headAt`. */
function lowerBody(pen: Pen, headAt: P2): void {
  const { kitAt, s } = pen;
  const k = kitAt(BASE);
  const dark = s.tinted(HOUSING);
  const deep = s.tinted(shade(HOUSING, 0.6));
  shell(
    pen,
    BOWL,
    BOWL_R,
    Array.from({ length: 8 }, (_, i) => 200 + 22 * i),
    (deg) => {
      const w = 0.7 - 0.12 * ((deg - 275) / 75) ** 2;
      return [
        [0, 0],
        [0.17, 0],
        [0.2, 0.08],
        [w - 0.04, 0.14],
        [w, 0.3],
      ];
    },
    [tone(s, 0.84), smooth(s, 0.38), smooth(s, 0.76), smooth(s, 0.62)],
  );
  sagittal(pen, arc(BOWL, BOWL_R - 0.24, 200, 349, 4), 0.06, -0.5, 0.5, deep);
  // The black oval hole in the front of the ridge, flat on the piece of the
  // shell from 310 to 332 degrees.
  const flat = BOWL_R * Math.cos(rad(11)) + DECAL_LIFT;
  kitAt({
    origin: world([0, ...onCircle(BOWL, flat, 321)]),
    along: world([0.12, 0, 0]),
    inward: world([0, ...onCircle([0, 0], 0.15, 321 + 90)]),
  }).lathe(
    0,
    0,
    [
      [0, 0],
      [1, 0],
    ],
    12,
    s.tinted(FACE_BLACK),
  );

  // The dark boxes in the bowl, and the white plates at its front corners.
  k.box(-0.46, 0.46, -0.95, 0.12, 4.42, 4.95, deep);
  profileAlong(
    kitAt,
    BASE,
    [
      [-0.2, 5.0],
      [0.3, 4.86],
      [0.44, 5.32],
      [-0.06, 5.46],
    ],
    -0.36,
    0.36,
    dark,
  );
  both((side) => {
    profileAlong(
      kitAt,
      BASE,
      [
        [0.02, 4.78],
        [0.36, 4.84],
        [0.36, 5.28],
        [0.06, 5.32],
      ],
      side * 0.355,
      side * 0.45,
      tone(s, 0.9),
    );
    // Two red lamps on the front box.
    k.box(side * 0.18, side * 0.23, 0.38, 0.41, 5.13, 5.18, s.signal(DOT_RED));
    // The struts of the neck.
    run(
      pen,
      [side * 0.2, 0.22, 4.95],
      [side * 0.15, headAt[0] - 0.02, headAt[1] + 0.05],
      0.07,
      dark,
    );
    run(
      pen,
      [side * 0.3, 0.05, 4.6],
      [side * 0.17, headAt[0] - 0.05, headAt[1] - 0.06],
      0.06,
      s.metal,
    );
  });
  run(pen, [0, 0, 4.75], [0, ...headAt], 0.2, deep);
}

/** The figure, from its mount down to its head. */
const hangingEye: HeroRecipe = ({ kitAt, s, variant, kind }) => {
  const { hw, top, lift } = heroHalf(kind, variant);
  const pen: Pen = { kitAt, s };
  // The head rests on the lift by the lowest corner of its bend.
  const low = Math.min(...HEAD_DEGS.map((g) => Math.sin(rad(g - HEAD_PITCH))));
  const headAt: P2 = [HEAD_D, lift - HEAD_R * low];
  mount(pen, top, hw);
  trunk(pen, top);
  upperBody(pen);
  arms(pen, hw);
  lowerBody(pen, headAt);
  head(pen, headAt);
};

/** This file's recipes. */
export const HANGING_RECIPES = {
  "hanging-eye": hangingEye,
} satisfies Record<Extract<HeroKind, "hanging-eye">, HeroRecipe>;
