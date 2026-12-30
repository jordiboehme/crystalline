/**
 * The gold chest (0.43.0): variant 0 stands bare, variant 1 in its crate.
 *
 * - Bare, it is a gilded box on four round corner posts that end in paws.
 *   Every side is a dark field with a framed relief sunk into it. A ribbed
 *   cornice flares out under the lid, and a low railing of pointed finials
 *   runs round the lid's edge. On the lid two figures kneel at the ends,
 *   facing each other with bowed heads, and stretch their wings forward,
 *   almost level, until the four tips nearly meet over the middle. Two
 *   long poles run along the long sides through rings high on the posts,
 *   banded in red between them, with a tassel near each end. A strip of
 *   warm light breathes under the cornice.
 * - Crated, only the crate is seen: pale boards laid level with narrow
 *   gaps, two battens on each side, nail heads and knots. The lid has slid
 *   off its seat and turned, so the cleats under it stand on the crate's
 *   rim and warm light shows through the gap. The front carries the black
 *   stencil, three lines that climb to the right, and a crowbar leans on
 *   the `-a` end.
 *
 * The shader gives a face hardly any shade of its own, so the gold is made
 * of tones: a pale one on faces that look up, a warm one for posts, frames
 * and feathers, a deep amber for the fields and a brown one in the
 * recesses.
 */

import type { HeroKind } from "../../../world/types";
import { DECAL_LIFT, frameAt, type Frame, type Kit } from "../../kit";
import { LAYER } from "../../layers";
import type { Rgb } from "../../looks";
import {
  discOutline,
  offset,
  profileAlong,
  shade,
  sideways,
  tiltedBar,
  yawed,
  type KitAt,
  type Surfaces,
} from "../common";
import { MARKS } from "../marks";
import { heroHalf, type HeroRecipe } from "./common";
import { pixelPanel, textRows } from "./pixels";

/** The recipe's own frame: the origin, facing north. */
const ORIGIN: Frame = frameAt([0, 0, 0], 0);

/**
 * How high the bare chest reaches, in metres: lower than the crate, whose
 * top is the kind's catalogue top.
 */
export const BARE_CHEST_TOP = 0.98;

/** The bare chest's body: half its width and half its depth, in metres, over the corner posts. */
export const CHEST_BODY = { hw: 0.6, hd: 0.35 } as const;

/** Everything of the bare chest above this height is a figure's upper body or a wing. */
export const WING_LOW = 0.84;

/** The pale gold of faces that look up. */
const GOLD_LIGHT: Rgb = [1.2, 0.9, 0.38];
/** The warm gold of posts, frames, ribs and feathers. */
const GOLD: Rgb = [0.96, 0.6, 0.15];
/** The redder gold of the lid's field, which the pale figures stand out from. */
const GOLD_MID: Rgb = [0.84, 0.45, 0.085];
/** The deep amber of the fields. */
const GOLD_DEEP: Rgb = [0.6, 0.32, 0.065];
/** The brown gold in the recesses. */
const GOLD_DARK: Rgb = [0.32, 0.16, 0.035];
/** The red of the poles' painted bands. */
const BAND_RED: Rgb = [0.58, 0.2, 0.08];
/**
 * The warm light under the lid, bare and crated: bright enough past 1 that
 * it still reads as light at the breathe bank's lowest.
 */
const GLOW: Rgb = [1.9, 1.2, 0.45];

/** The golds as brushed metal. */
function golds(s: Surfaces) {
  return {
    light: s.tinted(GOLD_LIGHT, LAYER.metal),
    gold: s.tinted(GOLD, LAYER.metal),
    mid: s.tinted(GOLD_MID, LAYER.metal),
    deep: s.tinted(GOLD_DEEP, LAYER.metal),
    dark: s.tinted(GOLD_DARK, LAYER.metal),
  };
}

/**
 * The four sides of a box `hw` by `hd` (half sizes) about the origin: each
 * a frame whose `inward` looks out of the side, its half width and the
 * depth its face stands at. The front (`+d`) comes first, then a quarter
 * turn each.
 */
function sidesOf(
  hw: number,
  hd: number,
): { f: Frame; half: number; face: number; long: boolean }[] {
  return [0, 1, 2, 3].map((q) => {
    const long = q % 2 === 0;
    return {
      f: yawed(ORIGIN, 0, 0, (q * Math.PI) / 2),
      half: long ? hw : hd,
      face: long ? hd : hw,
      long,
    };
  });
}

/**
 * The bare chest's measures, in metres. `post` is a corner post's radius,
 * `paw` its foot's height, `field` the body between the posts, `glow` the
 * strip of light (`t` deep), then the ribbed `cornice`, its `lip` and the
 * `lid`: each from `h0` to `h1`, `hw` and `hd` half its width and depth.
 * `ribs` and
 * `finials` are counts per side; a pole lies at the depth `d` and the
 * height `h`, `half` its half length.
 */
const CHEST = {
  post: 0.036,
  paw: 0.1,
  field: { hw: 0.55, hd: 0.3, h0: 0.12, h1: 0.6 },
  glow: { h0: 0.594, h1: 0.617, hw: 0.612, hd: 0.362, t: 0.07 },
  cornice: { h0: 0.617, h1: 0.7, hw: 0.605, hd: 0.355 },
  ribs: { long: 18, short: 10 },
  lip: { h0: 0.7, h1: 0.722, hw: 0.735, hd: 0.46 },
  lid: { h1: 0.742, hw: 0.69, hd: 0.415 },
  finials: { long: 9, short: 5 },
  pole: { d: 0.396, h: 0.475, r: 0.02, half: 1.075 },
  ring: { r: 0.031, tube: 0.008 },
} as const;

/**
 * The relief on a panel: chased ribbons that sweep across it one over the
 * other, each by its heights at even steps, from 0 to 1 up the panel, and
 * its tone. They run like folds or water, no picture of anything.
 */
const RELIEF = [
  { tone: "gold", line: [0.7, 0.86, 0.9, 0.74, 0.8, 0.9] },
  { tone: "light", line: [0.42, 0.58, 0.74, 0.6, 0.5, 0.68] },
  { tone: "gold", line: [0.3, 0.3, 0.48, 0.46, 0.26, 0.38] },
  { tone: "light", line: [0.06, 0.12, 0.24, 0.3, 0.1, 0.08] },
] as const;

/** How wide a relief's ribbon is in its middle, as a share of the panel's height; its ends are half as wide. */
const RIBBON = 0.15;

/** One side of the bare chest: its rails, its framed relief, its ribs and its finials. */
function chestSide(
  kitAt: KitAt,
  s: Surfaces,
  q: number,
  { f, half, face, long }: ReturnType<typeof sidesOf>[number],
): void {
  const g = golds(s);
  const k = kitAt(f);
  const C = CHEST;
  // The rails between the posts, top and bottom.
  k.box(-half, half, face, face + 0.03, 0.12, 0.155, g.gold);
  k.box(-half, half, face, face + 0.024, 0.565, 0.6, g.gold);
  // The sunk relief in its frame.
  const w = long ? 0.36 : 0.17;
  const [p0, p1] = [0.205, 0.405];
  const t = 0.018;
  k.panel(
    -w,
    w,
    face + DECAL_LIFT,
    p0,
    p1,
    s.tinted(shade(GOLD_DEEP, 0.72), LAYER.metal),
  );
  k.box(-w - t, w + t, face, face + 0.03, p0 - t, p0, g.light);
  k.box(-w - t, w + t, face, face + 0.03, p1, p1 + t, g.gold);
  for (const e of [-1, 1])
    k.box(e * w, e * (w + t), face, face + 0.03, p0, p1, g.gold);
  const at = (y: number) => p0 + y * (p1 - p0);
  for (const [i, { tone, line }] of RELIEF.entries()) {
    // An end's panel is half as wide, so it shows half of the sweep.
    const ys = long ? line : line.slice(q - 1, q + 2);
    const last = ys.length - 1;
    const edge = (up: number) =>
      ys.map((y, x) => {
        const wide = x === 0 || x === last ? RIBBON / 2 : RIBBON;
        return [-w + (2 * w * x) / last, at(y + up * wide)] as const;
      });
    k.extrude(
      [...edge(0), ...edge(1).reverse()],
      face,
      face + 0.021 + 0.003 * (i % 2),
      g[tone],
    );
  }
  // The cornice's ribs: wedges that flare out from its foot to the lip.
  const n = long ? C.ribs.long : C.ribs.short;
  const [cf, ch] = long
    ? [C.cornice.hd, C.cornice.hw]
    : [C.cornice.hw, C.cornice.hd];
  const [lf, lh] = long ? [C.lip.hd, C.lip.hw] : [C.lip.hw, C.lip.hd];
  const step = (2 * (ch + 0.03)) / n;
  for (let i = 0; i < n; i++) {
    const a = -ch - 0.03 + (i + 0.5) * step;
    profileAlong(
      kitAt,
      f,
      [
        [cf - 0.002, C.cornice.h0 + 0.014],
        [lf - 0.01, C.cornice.h1],
        [cf - 0.002, C.cornice.h1],
      ],
      a - step * 0.33,
      a + step * 0.33,
      g.gold,
    );
  }
  // The railing: pointed finials along the lid's edge, tied by a thin bar.
  const m = long ? C.finials.long : C.finials.short;
  const e = lf - 0.022;
  const gap = (2 * (lh - 0.022)) / m;
  k.box(-lh + 0.022, lh - 0.022, e - 0.003, e + 0.003, 0.742, 0.748, g.gold);
  for (let i = 0; i < m; i++) {
    const a = -lh + 0.022 + i * gap;
    k.extrude(
      [
        [a, 0.72],
        [a + 0.013, 0.762],
        [a, 0.79],
        [a - 0.013, 0.762],
      ],
      e - 0.004,
      e + 0.004,
      g.light,
    );
  }
}

/** One corner post at `(a, d)`: a round post, collared at its head and foot, on a paw with three toes. */
function chestPost(k: Kit, s: Surfaces, a: number, d: number): void {
  const g = golds(s);
  const r = CHEST.post;
  k.cylinder(a, d, CHEST.paw - 0.01, 0.6, r, 8, g.gold, false);
  for (const [h0, h1] of [
    [0.1, 0.125],
    [0.575, 0.6],
  ] as const)
    k.cylinder(a, d, h0, h1, r + 0.008, 8, g.light);
  k.box(a - r, a + r, d - r, d + r, 0.03, CHEST.paw, g.gold);
  const out = Math.sign(d);
  for (const i of [-1, 0, 1])
    k.box(
      a + i * 0.028 - 0.013,
      a + i * 0.028 + 0.013,
      d - out * 0.03,
      d + out * (0.056 - 0.006 * Math.abs(i)),
      0,
      0.042,
      g.light,
    );
}

/** One pole at the depth `d`, with its rings, its bands and its tassels. */
function chestPole(k: Kit, kitAt: KitAt, s: Surfaces, d: number): void {
  const g = golds(s);
  const P = CHEST.pole;
  k.cylinderAlong(-P.half, P.half, d, P.h, P.r, 8, g.gold);
  // The painted length between the posts, cut by three gold rings.
  const red = s.tinted(BAND_RED);
  const [painted, r1] = [CHEST_BODY.hw - 0.14, P.r + 0.0015];
  k.cylinderAlong(-painted, painted, d, P.h, r1, 8, red);
  for (const a of [-0.25, 0, 0.25])
    k.cylinderAlong(a - 0.03, a + 0.03, d, P.h, r1 + 0.0015, 8, g.gold);
  const across = kitAt(sideways(ORIGIN));
  for (const e of [-1, 1]) {
    const a = e * (CHEST_BODY.hw - CHEST.post);
    across.ring(
      -d,
      a,
      P.h,
      CHEST.ring.r,
      CHEST.ring.tube,
      4,
      7,
      g.light,
      "inward",
    );
    // The tassel that hangs near the pole's end.
    const t = e * 0.9;
    k.box(t - 0.004, t + 0.004, d - 0.004, d + 0.004, 0.4, P.h, g.dark);
    k.lathe(
      t,
      d,
      [
        [0, 0.33],
        [0.021, 0.33],
        [0, 0.41],
      ],
      6,
      red,
    );
  }
}

/**
 * A kneeling figure's measures in its own side view, `[x, y]` in metres:
 * `x` from the back edge of its plinth towards the other figure, `y` up
 * from the lid. `robe` is the upright back, from the heels it sits on up
 * to the bent shoulders, at the plinth's rear; `skirt` the lap, whose knees
 * bulge forward over the plinth. `fold` is the line between the thigh and
 * the shin, a bar `[x, y, angle, length]`.
 */
const FIGURE = {
  base: -0.45,
  plinth: 0.026,
  robe: [
    [0.03, 0.03],
    [0.12, 0.03],
    [0.108, 0.085],
    [0.094, 0.118],
    [0.15, 0.165],
    [0.148, 0.195],
    [0.11, 0.216],
    [0.068, 0.206],
    [0.04, 0.17],
    [0.036, 0.125],
    [0.05, 0.095],
    [0.026, 0.06],
  ],
  skirt: [
    [0.045, 0.02],
    [0.2, 0.02],
    [0.226, 0.032],
    [0.238, 0.053],
    [0.228, 0.074],
    [0.2, 0.084],
    [0.1, 0.078],
    [0.04, 0.06],
  ],
  fold: [0.135, 0.049, 0.03, 0.18],
  head: { x: 0.15, y: 0.199, r: 0.039 },
} as const;

/**
 * One wing's three overlapping plates in the wing's own side view, `[u, y]`
 * in metres: `u` from the figure's back forward, `y` up from the lid. The
 * lowest plate holds the long feathers, whose ends step along its lower
 * edge up to the tip; the other two are the shorter rows over it, each
 * standing `out` farther from the lid's middle line.
 */
const WING = [
  {
    out: 0,
    tone: "gold",
    outline: [
      [0, 0.168],
      [0.04, 0.196],
      [0.12, 0.2],
      [0.24, 0.193],
      [0.371, 0.176],
      [0.335, 0.164],
      [0.328, 0.15],
      [0.285, 0.146],
      [0.278, 0.131],
      [0.232, 0.128],
      [0.225, 0.113],
      [0.18, 0.118],
      [0.17, 0.112],
      [0.05, 0.142],
    ],
  },
  {
    out: 0.008,
    tone: "deep",
    outline: [
      [0.004, 0.168],
      [0.042, 0.199],
      [0.12, 0.203],
      [0.29, 0.187],
      [0.25, 0.17],
      [0.242, 0.156],
      [0.198, 0.152],
      [0.19, 0.138],
      [0.14, 0.14],
      [0.05, 0.152],
    ],
  },
  {
    out: 0.016,
    tone: "light",
    outline: [
      [0.008, 0.17],
      [0.044, 0.202],
      [0.12, 0.206],
      [0.2, 0.196],
      [0.172, 0.178],
      [0.163, 0.166],
      [0.118, 0.164],
      [0.05, 0.166],
    ],
  },
] as const;

/**
 * One kneeling figure with its two wings, in the frame `f0` at the chest's
 * middle whose `+a` points at the other figure.
 */
function figure(kitAt: KitAt, s: Surfaces, f0: Frame): void {
  const g = golds(s);
  const F = FIGURE;
  const f = offset(f0, F.base, 0);
  const k = kitAt(f);
  const lid = CHEST.lid.h1;
  const up = (pts: readonly (readonly [number, number])[]) =>
    pts.map(([x, y]) => [x, lid + y] as const);
  k.bevelBox(
    0.01,
    0.225,
    -0.085,
    0.085,
    lid - 0.005,
    lid + 0.014,
    0.005,
    g.gold,
  );
  k.box(0.018, 0.217, -0.077, 0.077, lid + 0.014, lid + F.plinth, g.deep);
  k.extrude(up(F.skirt), -0.062, 0.062, g.light);
  k.extrude(up(F.robe), -0.044, 0.044, g.light);
  for (const side of [-1, 1]) {
    k.extrude(
      tiltedBar(F.fold[0], lid + F.fold[1], F.fold[2], F.fold[3], 0.011),
      side * 0.058,
      side * 0.069,
      g.deep,
    );
    // The arm, folded from the shoulder down to the lap.
    k.extrude(
      tiltedBar(0.142, lid + 0.126, -1.15, 0.085, 0.022),
      side * 0.03,
      side * 0.052,
      g.gold,
    );
  }
  // The bowed head: a low ball under a hood, its brow band and its face
  // turned down and forward.
  const { x, y, r } = F.head;
  k.lathe(
    x - 0.006,
    0,
    [
      [0, lid + y - r],
      [r * 0.8, lid + y - r * 0.7],
      [r, lid + y],
      [r * 0.72, lid + y + r * 0.68],
      [0, BARE_CHEST_TOP],
    ],
    8,
    g.light,
  );
  k.extrude(
    tiltedBar(x + 0.02, lid + y - 0.012, -1.1, 0.036, 0.022),
    -0.018,
    0.018,
    g.gold,
  );
  for (const side of [-1, 1]) {
    // From the shoulder in towards the lid's middle line, so the tips meet.
    const wing = kitAt(yawed(f, 0.072, side * 0.058, -side * 0.125));
    for (const { out, tone, outline } of WING)
      wing.extrude(
        up(outline),
        side * (out - 0.004),
        side * (out + 0.006),
        g[tone],
      );
  }
}

/** The chest as it is, without its crate. */
const bareChest: HeroRecipe = ({ k, kitAt, s }) => {
  const g = golds(s);
  const C = CHEST;
  const block = (
    { hw, hd }: { hw: number; hd: number },
    h0: number,
    h1: number,
    bevel: number,
    surface: ReturnType<Surfaces["tinted"]>,
  ) => {
    k.bevelBox(-hw, hw, -hd, hd, h0, h1, bevel, surface);
  };
  block(C.field, C.field.h0, C.field.h1, 0, g.deep);
  sidesOf(C.field.hw, C.field.hd).forEach((side, q) => {
    chestSide(kitAt, s, q, side);
  });
  for (const a of [-1, 1])
    for (const d of [-1, 1])
      chestPost(
        k,
        s,
        a * (CHEST_BODY.hw - C.post),
        d * (CHEST_BODY.hd - C.post),
      );
  // The end strips stop at the inside of the long ones, so no two share a
  // plane at the corners.
  sidesOf(C.glow.hw, C.glow.hd).forEach(({ f, half, face, long }, q) => {
    const reach = long ? half : half - C.glow.t;
    kitAt(f).box(
      -reach,
      reach,
      face - C.glow.t,
      face,
      C.glow.h0,
      C.glow.h1,
      s.blink(GLOW, q % 2),
    );
  });
  block(C.cornice, C.cornice.h0, C.cornice.h1, 0, g.dark);
  block(
    { hw: C.cornice.hw + 0.016, hd: C.cornice.hd + 0.016 },
    C.cornice.h0,
    C.cornice.h0 + 0.016,
    0,
    g.light,
  );
  block(C.lip, C.lip.h0, C.lip.h1, 0.007, g.light);
  block(C.lid, C.lip.h1, C.lid.h1 - 0.006, 0, g.gold);
  // The field the figures kneel on, a shade deeper so they stand out.
  block(
    { hw: C.lid.hw - 0.05, hd: C.lid.hd - 0.05 },
    C.lip.h1,
    C.lid.h1,
    0,
    g.mid,
  );
  for (const side of [-1, 1]) chestPole(k, kitAt, s, side * C.pole.d);
  figure(kitAt, s, ORIGIN);
  figure(kitAt, s, yawed(ORIGIN, 0, 0, Math.PI));
};

/** The crate's pale pine. */
const PINE: Rgb = [1.12, 0.87, 0.57];
/** How light each board is, in turn, so neighbours tell apart. */
const BOARD_TONES = [1, 0.91, 1.04, 0.95, 1.02, 0.89, 0.98] as const;
/** The dark between two boards. */
const CRATE_DARK: Rgb = [0.16, 0.1, 0.06];
/** The nail heads' and the knots' browns. */
const NAIL: Rgb = [0.2, 0.17, 0.15];
const KNOT: Rgb = [0.5, 0.31, 0.16];
/** The stencil's black. */
export const STENCIL_INK: Rgb = [0.05, 0.045, 0.04];
/** The crowbar's dark steel. */
const STEEL: Rgb = [0.2, 0.22, 0.26];

/**
 * The crate's measures, in metres: `hw` and `hd` half its size over the
 * battens, which stand `batten` proud of the boards; `rim` the height its
 * boards end at, `gap` the lid's height over the rim, `split` the gap
 * between two boards, wide enough to draw as a line from 3 m; `lid` its
 * half sizes, how far it has slid and turned and the height its boards end
 * at.
 */
const CRATE = {
  hw: 0.85,
  hd: 0.575,
  batten: 0.024,
  foot: 0.05,
  rim: 1.17,
  gap: 0.028,
  split: 0.008,
  boards: 7,
  lid: { hw: 0.845, hd: 0.542, slide: -0.006, turn: 0.08, h1: 1.262 },
} as const;

/** The stencil: its pixel's size, its climb per metre and its middle's height. */
const STENCIL = { px: 0.0165, climb: 0.1, h: 0.7 } as const;

/**
 * The stencil's own N, a column wider than the font's: in three columns an
 * N has no room for its slant and reads as a small n.
 */
export const WIDE_N: readonly string[] = [
  "#..#",
  "##.#",
  "#.##",
  "#..#",
  "#..#",
];

/** A mark's rows in the font, every N of it drawn as `WIDE_N`. */
function stencilMark(mark: string): string[] {
  return textRows(mark).map((row, y) =>
    [...mark]
      .map((c, i) =>
        c === "N" ? (WIDE_N[y] ?? "") : row.slice(4 * i, 4 * i + 3),
      )
      .join("."),
  );
}

/**
 * The stencil's three lines as one picture, centred: the owner and the
 * number share the middle line, each set as a mark of its own with the
 * font's own space between them.
 */
function stencilRows(): string[] {
  const owner = stencilMark(MARKS.crateOwner);
  const number = stencilMark(MARKS.crateNumber);
  const lines = [
    stencilMark(MARKS.crateSecret),
    owner.map((r, i) => `${r}.....${number[i] ?? ""}`),
    stencilMark(MARKS.crateWarning),
  ];
  const width = Math.max(...lines.map((l) => l[0]?.length ?? 0));
  return lines.flatMap((rows, i) => {
    const pad = width - (rows[0]?.length ?? 0);
    const left = Math.floor(pad / 2);
    const set = rows.map((r) => ".".repeat(left) + r + ".".repeat(pad - left));
    const blank = ".".repeat(width);
    return i === 0 ? set : [blank, blank, ...set];
  });
}

/** One side of the crate: its level boards, its two battens, its nails and its knots. */
function crateSide(
  kitAt: KitAt,
  s: Surfaces,
  q: number,
  { f, half, face, long }: ReturnType<typeof sidesOf>[number],
): void {
  const k = kitAt(f);
  const C = CRATE;
  const pine = (x: number) => s.tinted(shade(PINE, x), LAYER.metal);
  const nail = s.tinted(NAIL);
  const out = face - C.batten;
  // The long sides' boards cover the short sides' ends.
  const reach = long ? half - C.batten : half - C.batten - 0.022;
  const step = (C.rim - C.foot) / C.boards;
  for (let i = 0; i < C.boards; i++) {
    const h = C.foot + i * step;
    k.box(
      -reach,
      reach,
      out - 0.022,
      out,
      h,
      h + step - (i === C.boards - 1 ? 0 : C.split),
      pine(BOARD_TONES[(i + 3 * q) % BOARD_TONES.length] ?? 1),
    );
  }
  const b = long ? 0.7 : 0.46;
  for (const e of [-1, 1]) {
    k.bevelBox(
      e * (b - 0.05),
      e * (b + 0.05),
      out,
      face,
      0,
      C.rim,
      0.004,
      pine(e > 0 ? 1.1 : 1.04),
    );
    // Nail heads need no `DECAL_LIFT`: 2 mm holds to about 25 m, where a
    // head of 12 mm is far smaller than a pixel.
    for (let i = 0; i < C.boards; i++)
      for (const [da, dh] of [
        [-0.025, 0.045],
        [0.022, 0.11],
      ] as const) {
        const a = e * b + da;
        const h = C.foot + i * step + dh;
        k.panel(a - 0.006, a + 0.006, face + 0.002, h - 0.006, h + 0.006, nail);
      }
  }
  const knots: readonly (readonly [number, number])[] = [
    [-0.72, 0.12],
    [0.55, 0.2],
    [-0.2, 0.19],
    [0.34, 0.9],
    [-0.5, 0.93],
  ];
  const knot = s.tinted(KNOT);
  knots.forEach(([x, y], i) => {
    if (!long && i > 2) return;
    k.extrude(
      discOutline(
        x * (b - 0.08) * (q > 1 ? -1 : 1),
        C.foot + y * (C.rim - C.foot),
        0.014 + 0.004 * (i % 2),
        7,
      ),
      out - 0.002,
      out + 0.002,
      knot,
    );
  });
}

/** The crate's lid, slid and turned off its seat: its boards, its two battens and the cleats it stands on. */
function crateLid(kitAt: KitAt, s: Surfaces, top: number): void {
  const C = CRATE;
  const L = C.lid;
  const k = kitAt(yawed(ORIGIN, 0, L.slide, L.turn));
  const pine = (x: number) => s.tinted(shade(PINE, x), LAYER.metal);
  const h0 = C.rim + C.gap;
  // The underboard, set back so it shares no plane with the boards' ends.
  const [uw, ud] = [L.hw - 0.01, L.hd - 0.01];
  k.box(-uw, uw, -ud, ud, h0, h0 + 0.012, pine(0.55));
  const n = 6;
  const step = (2 * L.hd) / n;
  for (let i = 0; i < n; i++)
    k.box(
      -L.hw,
      L.hw,
      -L.hd + i * step,
      -L.hd + (i + 1) * step - C.split,
      h0 + 0.002,
      L.h1,
      pine((BOARD_TONES[(i + 2) % BOARD_TONES.length] ?? 1) * 1.08),
    );
  for (const e of [-1, 1]) {
    const [a0, a1] = [e * 0.65, e * 0.75];
    k.bevelBox(a0, a1, -L.hd, L.hd, L.h1, top - 0.003, 0.005, pine(1.16));
    k.box(a0, a1, -L.hd + 0.01, L.hd - 0.01, C.rim, h0 + 0.004, pine(0.7));
    for (let i = 0; i < n; i++) {
      const d = -L.hd + (i + 0.5) * step;
      const a = e * 0.7 + (i % 2 === 0 ? 0.02 : -0.02);
      k.box(
        a - 0.006,
        a + 0.006,
        d - 0.006,
        d + 0.006,
        top - 0.006,
        top,
        s.tinted(NAIL),
      );
    }
  }
}

/**
 * The crowbar as bars `[a, h, angle, length]` in the plane of the crate's
 * end: the flat foot on the floor, the long shaft and the claw bent over at
 * its head.
 */
const CROWBAR = [
  [0.232, 0.04663, 1.95, 0.09],
  [0.11, 0.42, 1.82, 0.74],
  [0.007, 0.81, 2.0, 0.07],
  [-0.025, 0.842, 2.9, 0.06],
  [-0.071, 0.833, 3.9, 0.06],
  [-0.1, 0.795, 4.5, 0.06],
] as const;

/** The crowbar leaning on the crate's `-a` end. */
function crowbar(kitAt: KitAt, s: Surfaces): void {
  const k = kitAt(yawed(ORIGIN, 0, 0, Math.PI / 2));
  const steel = s.tinted(STEEL, LAYER.metal);
  for (const [a, h, angle, length] of CROWBAR)
    k.extrude(
      tiltedBar(a, h, angle, length, 0.026),
      CRATE.hw - CRATE.batten,
      CRATE.hw - CRATE.batten + 0.026,
      steel,
    );
}

/** The chest in its crate: only the crate is seen. */
const cratedChest: HeroRecipe = ({ k, kitAt, s, variant, kind }) => {
  const C = CRATE;
  // The dark behind the boards' gaps, nearly flush with them so a gap reads
  // as a line from above too, and the light just inside the rim, up to the
  // lid.
  const [iw, id] = [C.hw - C.batten - 0.02, C.hd - C.batten - 0.02];
  k.box(
    -iw - 0.015,
    iw + 0.015,
    -id - 0.015,
    id + 0.015,
    C.foot + 0.01,
    C.rim - 0.02,
    s.tinted(CRATE_DARK),
  );
  sidesOf(C.hw, C.hd).forEach((side, q) => {
    crateSide(kitAt, s, q, side);
  });
  sidesOf(iw + 0.01, id + 0.01).forEach(({ f, half, face, long }, q) => {
    // As on the bare chest: the end strips stop inside the long ones.
    const reach = long ? half : half - 0.02;
    kitAt(f).box(
      -reach,
      reach,
      face - 0.02,
      face,
      C.rim - 0.02,
      C.rim + C.gap + 0.001,
      s.blink(GLOW, q % 2),
    );
  });
  crateLid(kitAt, s, heroHalf(kind, variant).top);
  crowbar(kitAt, s);
  // The stencil climbs. `Frame.along` is a horizontal unit vector everywhere
  // else; here it rises by `climb` and is a little longer than 1, on
  // purpose: every line slants up to the right while the letters stay
  // upright. The quads stay in the wall's plane, so `panel`'s normal, the
  // frame's `inward`, is still theirs.
  const { px, climb, h } = STENCIL;
  const rows = stencilRows();
  const ink = s.tinted(STENCIL_INK);
  pixelPanel(
    kitAt({
      ...ORIGIN,
      along: [ORIGIN.along[0], climb, ORIGIN.along[2]],
    }),
    rows,
    (-(rows[0]?.length ?? 0) * px) / 2,
    h + (rows.length * px) / 2,
    px,
    C.hd - C.batten + DECAL_LIFT,
    (ch) => (ch === "#" ? ink : null),
  );
};

const goldChest: HeroRecipe = (r) => {
  (r.variant === 0 ? bareChest : cratedChest)(r);
};

/** This file's recipes. */
export const CHEST_RECIPES = {
  "gold-chest": goldChest,
} satisfies Record<Extract<HeroKind, "gold-chest">, HeroRecipe>;
