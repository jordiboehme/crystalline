/**
 * The snow screen (0.43.0): a console television of the late seventies
 * against a wall of the root deck. A deep cabinet in dark wood grain on a low
 * trolley with four castors; in its black front the tube at the left, a
 * silver strip beside it and at the right a control column: a clock that
 * nobody set, a pad of small buttons with a row of lamps, and the speaker
 * under it. No badge.
 *
 * The picture on the tube is the room's (`buildScreens`), 1 cm in front of
 * the glass here. The bezel steps down to it: a wide black mask whose opening
 * has the bulge and the round corners of a tube covers the picture's square
 * corners, and stands in front of the picture.
 */

import type { HeroKind } from "../../../world/types";
import { frameAt, type Kit } from "../../kit";
import { LAYER } from "../../layers";
import type { Surface } from "../../geometry";
import type { Rgb } from "../../looks";
import type { ScreenPane } from "../../screens/place";
import { shade, sideways, tiltedBar, type Surfaces } from "../common";
import { cornerPosts, type HeroRecipe } from "./common";

/** The tube's glass, left of the middle as seen from in front. */
export const SNOW_PANE: ScreenPane = {
  a0: -0.37,
  a1: 0.13,
  h0: 0.61,
  h1: 0.99,
  d: 0.52,
};

/** The cabinet's dark walnut; its grain is shades of it. */
const WOOD: Rgb = [0.3, 0.17, 0.095];
/** The front's black plastic, and the mask round the tube. */
const FRONT_BLACK: Rgb = [0.085, 0.085, 0.095];
const MASK_BLACK: Rgb = [0.05, 0.05, 0.06];
/** The tube's glass where no picture is on it. */
const GLASS: Rgb = [0.1, 0.12, 0.13];
/** The strip, the trim and the frame of the controls. */
const SILVER: Rgb = [0.72, 0.73, 0.76];
/** The buttons. */
const BUTTON: Rgb = [0.34, 0.34, 0.37];
/** The clock's and the channel's lit bars. */
const CLOCK_GREEN: Rgb = [0.18, 0.95, 0.5];
/** The lamps beside the buttons. */
const LAMP: Rgb = [0.42, 0.48, 0.58];
/** What the tube throws on the floor: a dim cold blue. */
const SPILL: Rgb = [0.13, 0.17, 0.25];

/** The cabinet: half its width, back, the front's rim, floor and top. */
const CAB = { hw: 0.425, d0: 0.04, d1: 0.575, h0: 0.53, h1: 1.1 } as const;
/** How thick the cabinet's sides are, and its top. */
const WALL = 0.03;
/** From here on forward the sides are one piece, the front's rim. */
const RIM = 0.52;
/** How far out the black front stands: behind the wooden rim. */
const FRONT = 0.55;
/** How far out the inner mask stands: 1 cm in front of the picture. */
const STEP = 0.54;

/**
 * The grain, streak by streak: how high it is, as a share, and how dark its
 * front and its back part are, which meet `change` metres from the back.
 * Broad streaks hardly differ and keep their shade; the fine dark ones
 * between them end on the way, each at another place, or they would read as
 * the joints of boards.
 */
const STREAKS: readonly (readonly [
  high: number,
  front: number,
  back: number,
  change: number,
])[] = [
  [5, 1, 1, 0.3],
  [1, 0.7, 0.98, 0.2],
  [7, 0.95, 0.95, 0.3],
  [1, 0.93, 0.68, 0.34],
  [4, 1.04, 1.04, 0.3],
  [1.4, 0.76, 0.76, 0.3],
  [6, 1.0, 1.0, 0.3],
  [1, 0.98, 0.72, 0.16],
  [3, 0.93, 0.93, 0.3],
  [1, 0.66, 0.92, 0.41],
  [8, 1.02, 1.02, 0.3],
  [1.4, 0.78, 0.98, 0.12],
  [5, 0.96, 0.96, 0.3],
  [1, 0.72, 0.72, 0.3],
  [4, 1.05, 1.05, 0.3],
  [1, 1.03, 0.74, 0.27],
  [7, 0.97, 0.97, 0.3],
  [1.4, 0.7, 0.94, 0.36],
  [5, 1.02, 1.02, 0.3],
];

/** Lays the streaks over `from` to `to`, handing `lay` each one's range. */
function streaks(
  from: number,
  to: number,
  lay: (x0: number, x1: number, streak: (typeof STREAKS)[number]) => void,
): void {
  const all = STREAKS.reduce((sum, [high]) => sum + high, 0);
  let x = from;
  for (const streak of STREAKS) {
    const next = x + ((to - from) * streak[0]) / all;
    lay(x, next, streak);
    x = next;
  }
}

/** Points on a quarter of the tube's opening. */
const QUARTER = 9;
/** How square the opening is: 2 is an ellipse, higher is squarer. */
const SQUARE = 8;

/**
 * A plate from `a0..a1`, `h0..h1` with the tube's opening in it, built as an
 * upper and a lower half: an outline cannot hold a hole. The opening is
 * `hw` by `hh` from the pane's middle, its sides bulging.
 */
function mask(
  k: Kit,
  [a0, a1, h0, h1]: readonly [number, number, number, number],
  hw: number,
  hh: number,
  d0: number,
  d1: number,
  s: Surface,
): void {
  const am = (SNOW_PANE.a0 + SNOW_PANE.a1) / 2;
  const hm = (SNOW_PANE.h0 + SNOW_PANE.h1) / 2;
  const bow = (x: number) => Math.sign(x) * Math.abs(x) ** (2 / SQUARE);
  for (const up of [1, -1]) {
    const rim = Array.from({ length: 2 * QUARTER + 1 }, (_, i) => {
      const t = (Math.PI * i) / (2 * QUARTER);
      const c = i === QUARTER ? 0 : Math.cos(t);
      return [am - hw * bow(c), hm + up * hh * bow(Math.sin(t))] as const;
    });
    rim[0] = [am - hw, hm];
    rim[2 * QUARTER] = [am + hw, hm];
    const far = up === 1 ? h1 : h0;
    k.extrude([[a0, hm], ...rim, [a1, hm], [a1, far], [a0, far]], d0, d1, s);
  }
}

/** The cabinet: streaked wood behind a black front in a wooden rim. */
function cabinet(k: Kit, s: Surfaces): void {
  const wood = (shadeOf: number) => s.tinted(shade(WOOD, shadeOf), LAYER.metal);
  const { hw, d0, d1, h0, h1 } = CAB;
  const top = h1 - WALL;
  // The sides, streak on streak, and the top's streaks from side to side.
  for (const side of [-1, 1])
    streaks(h0, top, (x0, x1, [, front, back, change]) => {
      const [out, inner] = [side * hw, side * (hw - WALL)];
      if (front === back) {
        k.box(out, inner, d0, RIM, x0, x1, wood(front));
        return;
      }
      k.box(out, inner, d0, d0 + change, x0, x1, wood(back));
      k.box(out, inner, d0 + change, RIM, x0, x1, wood(front));
    });
  for (const side of [-1, 1])
    k.box(side * hw, side * (hw - WALL), RIM, d1, h0, top, wood(1.04));
  streaks(d0, d1, (x0, x1, [, front, back, change]) => {
    if (front === back) {
      k.box(-hw, hw, x0, x1, top, h1, wood(front));
      return;
    }
    const a = hw - 2 * hw * (change / (d1 - d0));
    k.box(-hw, a, x0, x1, top, h1, wood(front));
    k.box(a, hw, x0, x1, top, h1, wood(back));
  });
  // The back: pressed board with its slots.
  k.box(-hw + WALL, hw - WALL, d0 + 0.02, 0.1, h0, top, s.dark);
  for (let i = 0; i < 6; i++)
    k.box(
      -0.28,
      0.28,
      d0,
      d0 + 0.03,
      0.72 + i * 0.04,
      0.735 + i * 0.04,
      s.dark,
    );
  k.box(-0.36, 0.36, 0.1, 0.49, h0, h0 + 0.02, s.dark);
  // The ledge the cabinet stands on, a step wider and further out.
  k.bevelBox(-0.45, 0.45, 0.03, 0.6, 0.47, h0, 0.012, wood(1.12));
}

/** The front: the tube in its two steps of mask, the strip and the controls. */
function front(k: Kit, s: Surfaces): void {
  const black = s.tinted(FRONT_BLACK);
  const inky = s.tinted(MASK_BLACK);
  const silver = s.tinted(SILVER, LAYER.metal);
  const [in0, in1] = [-CAB.hw + WALL, CAB.hw - WALL];
  const [low, high] = [CAB.h0, CAB.h1 - WALL];
  const P = SNOW_PANE;
  const split = 0.165;

  k.box(in0, split, 0.49, P.d, low, high, s.tinted(GLASS));
  mask(k, [in0, split, low, high], 0.246, 0.186, P.d - 0.005, STEP, inky);
  mask(
    k,
    [in0, split, low, high],
    0.265,
    0.205,
    STEP - 0.005,
    FRONT + 0.012,
    black,
  );
  // The thin silver line over the whole front.
  k.box(in0, in1, FRONT - 0.02, FRONT + 0.022, high - 0.012, high, silver);

  // The strip beside the tube, and the column.
  k.box(split, split + 0.022, 0.49, CAB.d1, low, high - 0.012, silver);
  const c0 = split + 0.022;
  k.box(c0, in1, 0.49, 0.53, low, high - 0.012, black);

  // The controls' silver frame round two black windows.
  const [f0, f1, g0, g1] = [c0 + 0.012, in1 - 0.012, 0.79, high - 0.024];
  const [w0, w1] = [f0 + 0.014, f1 - 0.014];
  const clock = 0.985;
  k.box(f0, w0, 0.525, FRONT, g0, g1, silver);
  k.box(w1, f1, 0.525, FRONT, g0, g1, silver);
  for (const [h0, h1] of [
    [g0, g0 + 0.014],
    [clock - 0.014, clock],
    [g1 - 0.012, g1],
  ] as const)
    k.box(w0, w1, 0.525, FRONT, h0, h1, silver);

  // A clock nobody set: four dashes and its two dots, and the channel's two.
  const lit = s.signal(CLOCK_GREEN);
  const mid = (w0 + w1) / 2;
  const at = (clock + g1 - 0.012) / 2;
  for (const a of [-0.055, -0.029, 0.029, 0.055])
    k.box(
      mid + a - 0.009,
      mid + a + 0.009,
      0.525,
      0.541,
      at - 0.003,
      at + 0.003,
      lit,
    );
  for (const h of [-0.009, 0.009])
    k.box(
      mid - 0.003,
      mid + 0.003,
      0.525,
      0.541,
      at + h - 0.003,
      at + h + 0.003,
      lit,
    );
  for (const a of [0.012, 0.036])
    k.box(mid + a - 0.008, mid + a + 0.008, 0.525, 0.541, 0.947, 0.953, lit);

  // Five rows: a lamp, then three buttons.
  for (let row = 0; row < 5; row++) {
    const h = 0.822 + row * 0.022;
    k.box(w0 + 0.012, w0 + 0.032, 0.525, 0.543, h, h + 0.007, s.signal(LAMP));
    for (let i = 0; i < 3; i++) {
      const a = w0 + 0.05 + i * 0.032;
      k.box(a, a + 0.022, 0.525, 0.545, h - 0.002, h + 0.01, s.tinted(BUTTON));
    }
  }

  // The speaker: slats with dark between them.
  for (let i = 0; i < 11; i++) {
    const h = 0.548 + i * 0.021;
    k.box(f0, f1, 0.525, 0.546, h, h + 0.009, s.tinted(shade(BUTTON, 0.6)));
  }
}

/** The trolley: a tube frame with a low shelf, on four castors. */
function trolley(k: Kit, side: Kit, s: Surfaces): void {
  const steel = s.tinted(SILVER, LAYER.metal);
  const [as, ds] = [
    [-0.38, 0.38],
    [0.1, 0.5],
  ];
  cornerPosts(k, as, ds, 0.0125, 0.075, 0.48, steel);
  for (const d of ds)
    k.box(-0.38, 0.38, d - 0.006, d + 0.006, 0.435, 0.46, steel);
  k.bevelBox(
    -0.4,
    0.4,
    0.08,
    0.52,
    0.17,
    0.195,
    0.006,
    s.tinted(shade(WOOD, 0.9), LAYER.metal),
  );
  for (const a of as)
    for (const d of ds) {
      // The wheel, its two cheeks and the plate under the post.
      k.cylinderAlong(a - 0.012, a + 0.012, d + 0.012, 0.03, 0.03, 12, s.dark);
      for (const cheek of [-1, 1])
        side.extrude(
          tiltedBar(-(d + 0.006), 0.052, 1.75, 0.056, 0.018),
          a + cheek * 0.016 - 0.003,
          a + cheek * 0.016 + 0.003,
          steel,
        );
      k.cylinder(a, d, 0.068, 0.085, 0.024, 10, steel);
    }
}

/** The pool of light on the floor: its middle, half width and half depth. */
const POOL = { a: -0.04, d: 0.44, hw: 0.36, hd: 0.16 } as const;
/** The tiles the pool is laid in, across and out. */
const POOL_TILES = [14, 7] as const;

/**
 * The tube's light on the floor under its front: tiles side by side, never
 * one over another, dimmer towards the pool's round edge. Each row lies in a
 * dark strip that nothing shows of, since a light needs a body.
 */
function spill(k: Kit, s: Surfaces): void {
  const [across, out] = POOL_TILES;
  const [w, h] = [(2 * POOL.hw) / across, (2 * POOL.hd) / out];
  for (let j = 0; j < out; j++) {
    const v = (2 * j + 1) / out - 1;
    const d = POOL.d - POOL.hd + j * h;
    const row = Math.sqrt(1 - v * v) * POOL.hw - w;
    k.box(POOL.a - row, POOL.a + row, d + 0.01, d + h - 0.01, 0, 0.004, s.dark);
    for (let i = 0; i < across; i++) {
      const u = (2 * i + 1) / across - 1;
      const near = 1 - (u * u + v * v);
      if (near <= 0) continue;
      const a = POOL.a - POOL.hw + i * w;
      const tint = shade(SPILL, 0.3 + 0.7 * near);
      k.box(a, a + w, d, d + h, 0.002, 0.014, s.signal(tint));
    }
  }
}

const snowScreen: HeroRecipe = ({ k, kitAt, s }) => {
  cabinet(k, s);
  front(k, s);
  trolley(k, kitAt(sideways(frameAt([0, 0, 0], 0))), s);
  spill(k, s);
};

/** This file's recipes. */
export const SCREEN_RECIPES = {
  "snow-screen": snowScreen,
} satisfies Record<Extract<HeroKind, "snow-screen">, HeroRecipe>;
