/**
 * The hovering heroes' recipes: the question block, the hoverboard and the
 * flying cloud. What they share is that they hover (C4): each is built at
 * its lift (`heroHalf`'s `lift`), so its lowest vertex is the height it
 * hovers at, while the instance itself stands at `y` 0. The block hangs
 * over the player's head at 2.3 m, the board level at 0.25 m and the
 * cloud's underside at 0.4 m. Only the block has a light: its four marks
 * breathe; the board and the cloud are unlit, as their originals are.
 *
 * Two marks are readable here. The block's (C12) is a "?" drawn as a pixel
 * picture, `QUESTION_MARK`, not a glyph of `PIXEL_FONT`, so the font still
 * refuses "?" and the block stays its only use. The board's is its
 * original's wordmark on its deck (`MARKS.boardLogo`, 2.6f C13), set in
 * the font as one two-line block on a yellow patch.
 *
 * The numbers each kind is built to are named in a table above its
 * recipe: `BLOCK` for the block, `BOARD` for the hoverboard, and `PUFFS`,
 * `CORE` and `TAIL` for the cloud, whose tail balls (`TAIL_BALLS`) are
 * walked out once from `TAIL`. The cloud is a heap of round yellow puffs,
 * each lit pale or gold over a darker underside, with one tapering wisp of
 * a tail. Round parts use few facets, as in every batch.
 */

import type { HeroKind } from "../../../world/types";
import type { Surface } from "../../geometry";
import { DECAL_LIFT, frameAt, type Frame, type Kit } from "../../kit";
import type { Rgb } from "../../looks";
import { MARKS } from "../marks";
import { yawed, type KitAt } from "../common";
import { heroHalf, type HeroRecipe } from "./common";
import { pixelPanel, pixelRuns, textBlock } from "./pixels";

/** The recipe's own frame: the origin, facing north. */
const ORIGIN: Frame = frameAt([0, 0, 0], 0);

/** The block's face gold. */
const BLOCK_GOLD: Rgb = [0.92, 0.65, 0.1];

/** The block's edges: a darker orange-brown. */
const BLOCK_EDGE: Rgb = [0.6, 0.32, 0.05];

/** The block's corner rivets: a dark brown. */
const BLOCK_RIVET: Rgb = [0.3, 0.18, 0.05];

/** The mark's white, which breathes. */
const MARK_WHITE: Rgb = [0.95, 0.95, 0.9];

/** The mark's drop shadow: the rivets' own dark brown. */
const MARK_SHADOW: Rgb = BLOCK_RIVET;

/**
 * The block's mark (C12): a chunky "?" two pixels thick (`#`) with a
 * one-pixel drop shadow to the lower right (`s`), row 0 at the top. It is
 * a picture, not a glyph of `PIXEL_FONT`, so `textRows` still refuses
 * "?": the one approved use of the mark is this block. One of the three
 * approved exceptions to the no-markings rule, with the core wall's
 * nameplate and the police box's sign.
 */
export const QUESTION_MARK: readonly string[] = [
  ".####..",
  "##ss##.",
  ".ss.##s",
  "...##ss",
  "..##ss.",
  "...ss..",
  "..##...",
  "...ss..",
];

/**
 * The block's measures, in metres from its centre, the same on all six
 * faces:
 * - `face`: how far the edge-coloured core reaches;
 * - `plate`: how far the gold plate on each face stands out;
 * - `inset`: how far each plate stops short of the core's edges, so a band
 *   of the edge colour that wide frames every face;
 * - `rivet`: half the side of a dark corner rivet, and `rivetIn`: how far
 *   a rivet's centre sits in from its plate's corner;
 * - `px`: the side of one of the mark's square pixels.
 * The rivets and the marks stand `DECAL_LIFT` proud of the plates, out to
 * the 0.3 half width, the top and the lift exactly.
 */
export const BLOCK = {
  face: 0.28,
  plate: 0.29,
  inset: 0.03,
  rivet: 0.02,
  rivetIn: 0.05,
  px: 0.05,
} as const;

/**
 * One plated face of the block, in the face's own terms: `u` and `v`
 * across it from its middle, `w` outward from the block's centre. `put`
 * lays a box of those ranges in the kit that owns the face.
 */
type FacePut = (
  u0: number,
  u1: number,
  v0: number,
  v1: number,
  w0: number,
  w1: number,
  s: Surface,
) => void;

/** A face's gold plate and its four rivets, through `put`. */
function platedFace(put: FacePut, gold: Surface, rivet: Surface): void {
  const p = BLOCK.face - BLOCK.inset;
  put(-p, p, -p, p, BLOCK.face, BLOCK.plate, gold);
  const r = p - BLOCK.rivetIn;
  const top = BLOCK.plate + DECAL_LIFT;
  for (const u of [-r, r])
    for (const v of [-r, r])
      put(
        u - BLOCK.rivet,
        u + BLOCK.rivet,
        v - BLOCK.rivet,
        v + BLOCK.rivet,
        BLOCK.plate,
        top,
        rivet,
      );
}

/**
 * The block: an edge-coloured core, a gold plate with four rivets on each
 * of its six faces, and the mark on the four sides, never the top or the
 * bottom. Its bottom rivets rest exactly at the lift and its top ones end
 * exactly at the top.
 */
const questionBlock: HeroRecipe = ({ k, kitAt, s, variant, kind }) => {
  const { lift, top } = heroHalf(kind, variant);
  const mid = (lift + top) / 2;
  const edge = s.tinted(BLOCK_EDGE);
  const gold = s.tinted(BLOCK_GOLD);
  const rivet = s.tinted(BLOCK_RIVET);
  const f = BLOCK.face;
  k.box(-f, f, -f, f, mid - f, mid + f, edge);
  // The top and the bottom.
  platedFace(
    (u0, u1, v0, v1, w0, w1, sf) =>
      k.box(u0, u1, v0, v1, mid + w0, mid + w1, sf),
    gold,
    rivet,
  );
  platedFace(
    (u0, u1, v0, v1, w0, w1, sf) =>
      k.box(u0, u1, v0, v1, mid - w1, mid - w0, sf),
    gold,
    rivet,
  );
  const cols = QUESTION_MARK[0]?.length ?? 0;
  const shadow = s.tinted(MARK_SHADOW);
  for (let i = 0; i < 4; i++) {
    const side = kitAt(yawed(ORIGIN, 0, 0, (i * Math.PI) / 2));
    platedFace(
      (u0, u1, v0, v1, w0, w1, sf) =>
        side.box(u0, u1, w0, w1, mid + v0, mid + v1, sf),
      gold,
      rivet,
    );
    pixelPanel(
      side,
      QUESTION_MARK,
      (-cols * BLOCK.px) / 2,
      mid + (QUESTION_MARK.length * BLOCK.px) / 2,
      BLOCK.px,
      BLOCK.plate + DECAL_LIFT,
      (ch) =>
        ch === "#" ? s.blink(MARK_WHITE, 0) : ch === "s" ? shadow : null,
    );
  }
};

/** The board's padded body and rim, and the strap on it: a hot pink. */
const BOARD_PINK: Rgb = [1.0, 0.2, 0.5];

/** The board's top between its stripes: a deep magenta. */
const BOARD_DECK: Rgb = [0.55, 0.05, 0.27];

/** The board's thin stripes: an off white. */
const BOARD_WHITE: Rgb = [0.86, 0.85, 0.8];

/** The tape along the board's top: lime green. */
const BOARD_LIME: Rgb = [0.42, 0.85, 0.16];

/** The board's round foot plate: a stronger green. */
const BOARD_GREEN: Rgb = [0.08, 0.6, 0.22];

/** The board's tips and the band its wordmark lies on: yellow. */
const BOARD_YELLOW: Rgb = [0.98, 0.78, 0.08];

/**
 * The board's wordmark letters (`MARKS.boardLogo`): a magenta on the
 * yellow patch, as the original prints it (2.6f C13). No other part of
 * the board wears it, so a test can count the letters.
 */
export const DECK_LOGO_INK: Rgb = [0.85, 0.1, 0.55];

/**
 * The hoverboard's measures, in metres. The body is `body` thick with a
 * bevel of `bevel` round its rim; along its length it is flat out to `flat`
 * from the centre, then ramps up (the kick) to a level shelf that starts at
 * `ramp` and lies `shelf` under the top. The nose (`+a`) is a half circle,
 * the tail (`-a`) has corners of radius `tail`; `steps` is how many facets
 * a quarter of either has. On the body lies the printed top, one
 * `DECAL_LIFT` thick and `inset` inside the outline, and on that the tape,
 * another `DECAL_LIFT`. The foot plate, a disc of radius `plate` and
 * `sides` facets, sits on the tail's shelf at `plateA`, under a strap
 * `strap` wide. The wordmark's patch spans `logo` either way of the middle
 * along `a`, inside the flat.
 */
const BOARD = {
  body: 0.025,
  bevel: 0.007,
  flat: 0.12,
  ramp: 0.2,
  shelf: 0.025,
  tail: 0.055,
  steps: 5,
  inset: 0.014,
  plate: 0.088,
  plateA: -0.29,
  sides: 20,
  strap: 0.026,
  logo: 0.11,
} as const;

/** How far a stripe on the board's top runs along `a` per metre across. */
const SLANT = 0.45;

/**
 * The board's top from tail to nose: where along the middle line each
 * stripe ends, and its colour. The stripes fill the top with no gap, so no
 * two of them share a place.
 */
const BOARD_STRIPES: readonly (readonly [number, Rgb])[] = [
  [-0.4, BOARD_YELLOW],
  [-0.385, BOARD_WHITE],
  [-0.185, BOARD_DECK],
  [-0.17, BOARD_WHITE],
  [0.17, BOARD_YELLOW],
  [0.185, BOARD_WHITE],
  [0.235, BOARD_DECK],
  [0.28, BOARD_PINK],
  [0.29, BOARD_DECK],
  [0.335, BOARD_PINK],
  [0.35, BOARD_WHITE],
  [0.6, BOARD_DECK],
];

/**
 * The tapes on the board's top, each a line `[a0, d0, a1, d1]`. The last one
 * ends short of the foot plate, whose top is as high as the tapes'.
 */
const BOARD_TAPES = [
  [0.215, -0.13, 0.33, 0.02],
  [0.33, 0.02, 0.46, -0.035],
  [-0.185, 0.13, -0.207, 0.07],
] as const;

type Flat = readonly [a: number, d: number];

/** The part of a convex outline where `na * a + nd * d <= c`. */
function clipped(
  pts: readonly Flat[],
  na: number,
  nd: number,
  c: number,
): Flat[] {
  const over = ([a, d]: Flat) => na * a + nd * d - c;
  return pts.flatMap((p, i): Flat[] => {
    const q = pts[(i + 1) % pts.length] ?? p;
    const [x, y] = [over(p), over(q)];
    const cut: Flat[] =
      (x < -1e-9 && y > 1e-9) || (x > 1e-9 && y < -1e-9)
        ? [
            [
              p[0] + ((q[0] - p[0]) * x) / (x - y),
              p[1] + ((q[1] - p[1]) * x) / (x - y),
            ],
          ]
        : [];
    return x <= 1e-9 ? [p, ...cut] : cut;
  });
}

/**
 * Lays the board's wordmark flat on its deck's top at height `h`: the
 * lines of `MARKS.boardLogo` as one block (`textBlock`) on a patch one
 * pixel larger all round, fitted along `a` into `-half..half` and centred
 * across `d`, the first line at `-d` so the mark reads from the board's
 * front (`+d`). A frame cannot tilt, so no quad can face up: the patch is
 * one `k.box` one `DECAL_LIFT` thick on the deck and each lit run a
 * `k.box` one more `DECAL_LIFT` on the patch (C17's sticker, laid flat).
 */
function deckLogo(
  k: Kit,
  half: number,
  h: number,
  ink: Surface,
  patch: Surface,
): void {
  const block = textBlock(MARKS.boardLogo);
  const cols = (block[0]?.length ?? 0) + 2;
  const rows = block.length + 2;
  const px = Math.min((2 * half) / cols, (2 * half) / rows);
  const left = -(cols * px) / 2;
  const far = -(rows * px) / 2;
  k.box(left, -left, far, -far, h, h + DECAL_LIFT, patch);
  for (const r of pixelRuns(block))
    k.box(
      left + (r.col + 1) * px,
      left + (r.col + 1 + r.len) * px,
      far + (r.row + 1) * px,
      far + (r.row + 2) * px,
      h + DECAL_LIFT,
      h + 2 * DECAL_LIFT,
      ink,
    );
}

/**
 * The hoverboard: one padded pink body with a round nose at `+a` and a
 * squarer tail, flat in the middle and kicking up to a level shelf at each
 * end; its printed top of slanted stripes (`BOARD_STRIPES`) with the lime
 * tape over them; on the tail a round green foot plate with a pink strap
 * across; and on the yellow band in the middle the wordmark in magenta
 * (`deckLogo`). Level at its lift.
 */
const hoverboard: HeroRecipe = ({ k, kitAt, s, variant, kind }) => {
  const { hw, d1, lift, top } = heroHalf(kind, variant);
  const B = BOARD;
  const shelf = top - B.shelf - B.body - DECAL_LIFT;
  const under = (x: number): number =>
    lift +
    (shelf - lift) *
      Math.min(1, Math.max(0, Math.abs(x) - B.flat) / (B.ramp - B.flat));
  const pink = s.tinted(BOARD_PINK);

  // The outline's right half from tail to nose, `g` inside the footprint.
  const side = (g: number): Flat[] => {
    const arc = (r: number, a: number, from: number): Flat[] =>
      Array.from({ length: B.steps + 1 }, (_, i) => {
        const t = from + (i / B.steps) * (Math.PI / 2);
        return [a - r * Math.cos(t), d1 - g - r + r * Math.sin(t)];
      });
    const [r, n] = [B.tail - g, d1 - g];
    return [
      ...arc(r, -hw + g + r, 0),
      ...[-B.ramp, -B.flat, B.flat, B.ramp].map((a): Flat => [a, d1 - g]),
      ...arc(n, hw - g - n, Math.PI / 2),
    ];
  };
  const [rim, edge] = [side(0), side(B.bevel)];
  k.loft(
    rim.map(([a, w], i) => {
      const [b, v] = edge[i] ?? [a, w];
      const [lo, hi] = [under(a), under(a) + B.body];
      return [
        [b, -v, lo],
        [b, v, lo],
        [a, w, lo + B.bevel],
        [a, w, hi - B.bevel],
        [b, v, hi],
        [b, -v, hi],
        [a, -w, hi - B.bevel],
        [a, -w, lo + B.bevel],
      ] as const;
    }),
    pink,
  );

  // One flat piece of the top, cut to the outline and folded at the kicks.
  const half = side(B.inset);
  const outline: Flat[] = [
    ...half,
    ...half.map(([a, d]): Flat => [a, -d]).reverse(),
  ];
  const folds = [-hw, -B.ramp, -B.flat, B.flat, B.ramp, hw];
  const lay = (piece: readonly Flat[], h: number, face: Surface): void => {
    let pts = [...piece];
    outline.forEach(([a, d], i) => {
      const [b, e] = outline[(i + 1) % outline.length] ?? [a, d];
      if (Math.hypot(b - a, e - d) > 1e-6)
        pts = clipped(pts, d - e, b - a, (d - e) * a + (b - a) * d);
    });
    folds.slice(1).forEach((to, i) => {
      const from = folds[i] ?? to;
      // Corners under 2 mm apart are one corner: no slivers.
      const cut = clipped(clipped(pts, -1, 0, -from), 1, 0, to).filter(
        ([a, d], j, all) => {
          const [b, e] = all[(j + 1) % all.length] ?? [a, d];
          return Math.hypot(b - a, e - d) > 0.002;
        },
      );
      if (cut.length < 3) return;
      const at = (up: number) =>
        cut.map(([a, d]) => [a, d, under(a) + B.body + up] as const);
      k.loft([at(h), at(h + DECAL_LIFT)], face);
    });
  };
  const reach = SLANT * d1;
  let from = -hw - reach;
  for (const [to, tint] of BOARD_STRIPES) {
    lay(
      [
        [from - reach, d1],
        [to - reach, d1],
        [to + reach, -d1],
        [from + reach, -d1],
      ],
      0,
      s.tinted(tint),
    );
    from = to;
  }
  const lime = s.tinted(BOARD_LIME);
  for (const [a0, e0, a1, e1] of BOARD_TAPES) {
    const l = Math.hypot(a1 - a0, e1 - e0) / 0.015;
    const [x, y] = [(e0 - e1) / l, (a1 - a0) / l];
    lay(
      [
        [a0 + x, e0 + y],
        [a1 + x, e1 + y],
        [a1 - x, e1 - y],
        [a0 - x, e0 - y],
      ],
      DECAL_LIFT,
      lime,
    );
  }

  // The foot plate and the strap that arches across it.
  const seat = shelf + B.body + DECAL_LIFT;
  k.cylinder(
    B.plateA,
    0,
    seat - 0.002,
    seat + DECAL_LIFT,
    B.plate,
    B.sides,
    s.tinted(BOARD_GREEN),
  );
  const arch = [
    [-0.1, 0],
    [-0.08, 0.7],
    [-0.035, 1],
    [0.035, 1],
    [0.08, 0.7],
    [0.1, 0],
  ] as const;
  const thick = 0.009;
  const rise = top - thick - (seat - 0.002);
  kitAt(yawed(ORIGIN, B.plateA, 0, Math.PI / 2 - 0.2)).loft(
    arch.map(([a, h]) => {
      const low = seat - 0.002 + h * rise;
      return [
        [a * 0.9, -B.strap, low],
        [a * 0.9, B.strap, low],
        [a, B.strap, low + thick],
        [a, -B.strap, low + thick],
      ] as const;
    }),
    pink,
  );
  deckLogo(
    k,
    B.logo,
    lift + B.body + DECAL_LIFT,
    s.tinted(DECK_LOGO_INK),
    s.tinted(BOARD_YELLOW),
  );
};

/** The cloud's lit colour on its upper puffs: a pale yellow. */
const CLOUD_PALE: Rgb = [1.0, 0.92, 0.42];

/** The cloud's yellow: the puffs round its sides. */
const CLOUD_YELLOW: Rgb = [1.0, 0.83, 0.24];

/** The cloud's gold: its lowest puffs, and the shade under an upper one. */
const CLOUD_GOLD: Rgb = [0.95, 0.68, 0.1];

/** The cloud's warm orange-yellow: the shade under its lower puffs. */
const CLOUD_SHADE: Rgb = [0.82, 0.48, 0.06];

/**
 * The cloud's puffs, `[a, d, h, r]` with `h` the middle's height over the
 * lift: round balls in three sizes, heaped over a core so the outline is
 * all bumps, above, at the sides and below. The heap is about 1.0 m wide,
 * 1.2 m long and 0.55 m high, tallest a little before its middle and
 * falling towards its back, where the tail leaves it. The lowest puffs rest
 * on the lift.
 */
const PUFFS: readonly (readonly [number, number, number, number])[] = [
  // The crown.
  [0.03, 0.4, 0.33, 0.21],
  [-0.17, 0.16, 0.31, 0.18],
  [0.18, 0.12, 0.28, 0.18],
  [-0.21, 0.52, 0.27, 0.17],
  [0.23, 0.5, 0.29, 0.16],
  [0.0, -0.06, 0.25, 0.17],
  [0.02, 0.68, 0.24, 0.17],
  // Round the sides.
  [-0.34, 0.33, 0.21, 0.155],
  [0.345, 0.3, 0.22, 0.15],
  [-0.31, 0.04, 0.19, 0.15],
  [0.33, 0.02, 0.18, 0.14],
  [-0.29, 0.64, 0.16, 0.14],
  [0.3, 0.63, 0.17, 0.145],
  [-0.12, 0.79, 0.15, 0.125],
  [0.15, 0.78, 0.13, 0.13],
  [-0.17, -0.18, 0.18, 0.13],
  [0.17, -0.18, 0.17, 0.125],
  // Below.
  [0.0, 0.52, 0.15, 0.15],
  [-0.19, 0.34, 0.14, 0.14],
  [0.2, 0.36, 0.13, 0.13],
  [0.02, 0.14, 0.14, 0.14],
  [-0.2, 0.08, 0.115, 0.115],
  [0.2, 0.1, 0.11, 0.11],
  [0.02, -0.14, 0.13, 0.11],
  // Small ones that break the big curves.
  [0.41, 0.17, 0.29, 0.085],
  [-0.4, 0.48, 0.28, 0.09],
  [-0.12, 0.32, 0.46, 0.08],
  [0.36, 0.47, 0.13, 0.09],
  [-0.38, 0.17, 0.12, 0.09],
  [0.14, 0.62, 0.36, 0.09],
];

/**
 * The puffs' tones by the height of their middles over the lift, highest
 * first: `[from, lit, shaded]`.
 */
const TONES: readonly (readonly [number, Rgb, Rgb])[] = [
  [0.235, CLOUD_PALE, CLOUD_GOLD],
  [0.125, CLOUD_YELLOW, CLOUD_GOLD],
  [0, CLOUD_GOLD, CLOUD_SHADE],
];

/** The core the puffs are heaped over: `[a, d, h, r]` balls, no gap shows through. */
const CORE: readonly (readonly [number, number, number, number])[] = [
  [0, 0.45, 0.24, 0.2],
  [0, 0.1, 0.22, 0.18],
];

/**
 * The tail: a chain of balls overlapping so closely (each `step` of its
 * radius on from the last) that it reads as one wisp. It leaves the body's
 * back (`start`, `[a, d, h]` over the lift) `r0` thick, thins quickly
 * (`thin`) and runs out to `r1` at its tip over `length` metres. It heads
 * to `-d`, runs level first, and then curls round by `turn` radians towards
 * `+a` and up by `rise`, to the cloud's highest point.
 */
const TAIL = {
  start: [-0.08, -0.16, 0.22],
  length: 0.92,
  step: 0.52,
  r0: 0.13,
  r1: 0.016,
  thin: 1.9,
  turn: (150 * Math.PI) / 180,
  rise: 0.36,
} as const;

/** The tail's balls, `[a, d, h, r]`, walked out along the tail once. */
const TAIL_BALLS: readonly (readonly [number, number, number, number])[] =
  (() => {
    const T = TAIL;
    const out: [number, number, number, number][] = [];
    let [a, d]: [number, number] = [T.start[0], T.start[1]];
    let arc = 0;
    while (arc <= T.length) {
      const t = arc / T.length;
      const r = T.r1 + (T.r0 - T.r1) * (1 - t) ** T.thin;
      out.push([a, d, T.start[2] + T.rise * t ** 2.4, r]);
      const step = T.step * r;
      const heading = T.turn * ((arc + step / 2) / T.length) ** 2.2;
      a += Math.sin(heading) * step;
      d -= Math.cos(heading) * step;
      arc += step;
    }
    return out;
  })();

/**
 * How a ball of the cloud is faceted: `sides` facets around, and the ring
 * angles of its shaded underside and its lit upper part in degrees, bottom
 * to top. The two share the ring they meet at.
 */
interface BallShape {
  sides: number;
  under: readonly number[];
  over: readonly number[];
}

/** A puff: nine facets, shaded up to its middle. */
const PUFF_BALL: BallShape = {
  sides: 9,
  under: [-90, -42, 0],
  over: [0, 30, 60, 90],
};

/** A tail ball: plainer, as the tail has many. */
const TAIL_BALL: BallShape = {
  sides: 6,
  under: [-90, -15],
  over: [-15, 35, 90],
};

/**
 * One ball of the cloud, `[a, d, h, r]` with `h` in the hero's own height:
 * its underside in `under`, the rest in `over`. `turn` spins it about the
 * vertical, so no two puffs show their facets the same way.
 */
function ball(
  kitAt: KitAt,
  [a, d, h, r]: readonly [number, number, number, number],
  turn: number,
  shape: BallShape,
  under: Surface,
  over: Surface,
): void {
  const ring = (deg: number): [number, number] => {
    const t = (deg * Math.PI) / 180;
    return [
      Math.abs(deg) === 90 ? 0 : r * Math.cos(t),
      h + (Math.abs(deg) === 90 ? Math.sign(deg) * r : r * Math.sin(t)),
    ];
  };
  const k = kitAt(yawed(ORIGIN, a, d, turn));
  k.lathe(0, 0, shape.under.map(ring), shape.sides, under);
  k.lathe(0, 0, shape.over.map(ring), shape.sides, over);
}

/** The flying cloud: the core, the heap of puffs over it and the tail at the back. */
const flyingCloud: HeroRecipe = ({ kitAt, s, variant, kind }) => {
  const { lift } = heroHalf(kind, variant);
  const warm = s.tinted(CLOUD_SHADE);
  const gold = s.tinted(CLOUD_GOLD);
  for (const [a, d, h, r] of CORE)
    ball(kitAt, [a, d, lift + h, r], 0, TAIL_BALL, warm, gold);
  PUFFS.forEach(([a, d, h, r], i) => {
    const [, lit, shaded] = TONES.find(([from]) => h >= from) ?? TONES[0]!;
    ball(
      kitAt,
      [a, d, lift + h, r],
      i * 0.4,
      PUFF_BALL,
      s.tinted(shaded),
      s.tinted(lit),
    );
  });
  const yellow = s.tinted(CLOUD_YELLOW);
  for (const [a, d, h, r] of TAIL_BALLS)
    ball(kitAt, [a, d, lift + h, r], 0, TAIL_BALL, gold, yellow);
};

/** The floating kinds' recipes. */
export const FLOATER_RECIPES = {
  "question-block": questionBlock,
  hoverboard,
  "flying-cloud": flyingCloud,
} satisfies Record<
  Extract<HeroKind, "question-block" | "hoverboard" | "flying-cloud">,
  HeroRecipe
>;
