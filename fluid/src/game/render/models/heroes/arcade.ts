/**
 * The arcade heroes' recipes: the arcade cabinet and the recruitment
 * cabinet. What they share is the cabinet: a tall body extruded from one
 * side profile, side panels of the same profile with art standing on their
 * outer faces, a marquee, a control deck with a stick and buttons, and an
 * attract screen that swaps between its game's title card and its demo
 * (H14). A cabinet's variant is its game (`ARCADE_GAMES`).
 *
 * How the parts are built (the recruitment cabinet, on its pedestal with
 * its two control arms, builds its own body to the same rules):
 * - The body is `profileAlong` of the side profile in three pieces: two
 *   thin outer strips that keep the sloped screen face, and a middle
 *   piece whose profile stands vertical where the screen is, so the screen
 *   is a flat upright face set into the slope.
 * - The screen is layered on that face one `DECAL_LIFT` at a time: a dark
 *   bezel, a near-black glass, then the pixels. Titles and demos are
 *   block pixels (`pixels.ts`): one flat quad per run, emissive through
 *   the blink bank. The title card is blink groups 0 to 3 (one per column
 *   quarter of its lit width) in the upper band, the demo groups 4 to 7 in
 *   the lower band, so the swap bank shows one while the other dims, and
 *   no quad of one ever shares a place with a quad of the other.
 * - Side art is thin extruded shapes on the side panels' outer faces,
 *   built in a frame turned to face out of each side (`sideShape`).
 * - Colours are each game's palette (`ARCADE_GAMES`), the recruitment
 *   cabinet's named tints below and the look's `dark` and `metal` for the
 *   controls, so the cabinets keep their own colours in every look, as a
 *   real cabinet would.
 * - Nothing reaches past the footprint's front (`d1`): the use point in
 *   front of the control deck stays clear.
 */

import type { HeroKind } from "../../../world/types";
import type { Surface } from "../../geometry";
import { DECAL_LIFT, frameAt, type Frame, type Kit } from "../../kit";
import type { Rgb } from "../../looks";
import { LAYER } from "../../layers";
import { MARKS } from "../marks";
import {
  discOutline,
  profileAlong,
  shade,
  sideways,
  yawed,
  type KitAt,
  type Surfaces,
} from "../common";
import { heroHalf, type HeroRecipe } from "./common";
import {
  blinkPicture,
  fit,
  pixelPanel,
  pixelRuns,
  runsOf,
  textRows,
} from "./pixels";

/** A point of a side profile or a side shape: depth out from the wall, height. */
type DH = readonly [d: number, h: number];

/**
 * One game of the arcade cabinet (H14; every title and colour is ours):
 * its title in the block-pixel font, the cabinet's body colour, its side
 * panels' colour and its accent (marquee, buttons, title card), and its
 * demo picture for the attract screen's lower band, one row per string
 * from the top, `.` dark, `a` the accent, `s` the side colour and `w`
 * white.
 */
export interface ArcadeGame {
  title: string;
  body: Rgb;
  side: Rgb;
  accent: Rgb;
  demo: readonly string[];
}

/** TILEFALL's body: a dark blue. */
const TILE_NAVY: Rgb = [0.05, 0.07, 0.22];

/** TILEFALL's sides and resting blocks: cyan. */
const TILE_CYAN: Rgb = [0.1, 0.78, 0.88];

/** TILEFALL's accent and falling blocks: magenta. */
const TILE_MAGENTA: Rgb = [0.9, 0.14, 0.68];

/** ROCK RAIN's body: charcoal. */
const ROCK_CHARCOAL: Rgb = [0.13, 0.13, 0.14];

/** ROCK RAIN's sides and rocks: amber. */
const ROCK_AMBER: Rgb = [1.0, 0.6, 0.1];

/** ROCK RAIN's accent, ship and shots: a bright white. */
const ROCK_WHITE: Rgb = [0.95, 0.95, 0.92];

/** MAZE HUNT's body: near black. */
const MAZE_BLACK: Rgb = [0.03, 0.03, 0.04];

/** MAZE HUNT's sides and maze walls: a strong blue. */
const MAZE_BLUE: Rgb = [0.12, 0.24, 0.95];

/** MAZE HUNT's accent and its round chaser: yellow. */
const MAZE_YELLOW: Rgb = [1.0, 0.88, 0.1];

/** A demo's `w` pixels: a cool white, the well walls and the dots. */
const PIXEL_WHITE: Rgb = [0.82, 0.85, 0.9];

/** A screen's glass between the pixels: all but black. */
const SCREEN_BLACK: Rgb = [0.015, 0.02, 0.025];

/** The title on a lit marquee: dark ink over the glow. */
const MARQUEE_INK: Rgb = [0.04, 0.03, 0.05];

/** The coin slots' steady light: orange. */
const COIN_ORANGE: Rgb = [1.0, 0.5, 0.08];

/** The recruitment cabinet's body: a blue-black. */
const RECRUIT_BLACK: Rgb = [0.05, 0.05, 0.08];

/** The recruitment cabinet's edges, steady lit all round its side panels: a clear blue. */
const EDGE_BLUE: Rgb = [0.07, 0.25, 0.62];

/** The night sky on its side panels, and the planet in it. */
const NIGHT_BLUE: Rgb = [0.03, 0.05, 0.14];
const PLANET_VIOLET: Rgb = [0.3, 0.22, 0.52];

/** Its control plates and the frames of its button panels. */
const PLATE_GREY: Rgb = [0.16, 0.16, 0.18];
const FRAME_WHITE: Rgb = [0.72, 0.73, 0.76];

/** A star on the side panels: a cold white. */
const STAR_WHITE: Rgb = [0.55, 0.58, 0.64];

/** The fighter on the side panels: a pale hull with a darker keel. */
const FIGHTER_HULL: Rgb = [0.7, 0.71, 0.74];
const FIGHTER_KEEL: Rgb = [0.72, 0.16, 0.1];

/** The recruitment cabinet's fire buttons: red. */
const FIRE_RED: Rgb = [0.9, 0.08, 0.06];

/** The target display's lines: green, orange, blue and red. */
const SIGHT_GREEN: Rgb = [0.12, 0.85, 0.3];
const SIGHT_ORANGE: Rgb = [1.0, 0.48, 0.14];
const SIGHT_BLUE: Rgb = [0.22, 0.4, 1.0];
const SIGHT_RED: Rgb = [1.0, 0.16, 0.12];

/** The recruitment title card: gold. */
const TITLE_GOLD: Rgb = [1.0, 0.78, 0.2];

/**
 * The recruitment marquee's title (`MARKS.recruitMarquee`): white, steady
 * and lit (`s.signal`) on the hood's black, so it never reads dark (2.6f
 * C17). No other part of the cabinet wears it, so a test can count the
 * letters.
 */
export const RECRUIT_MARQUEE_INK: Rgb = [0.62, 0.64, 0.68];

/**
 * The arcade cabinet's three games, one per variant, each its own
 * palette and demo:
 * - 0 `TILEFALL`: a well (two walls and a floor) with stacked block pieces
 *   and one piece falling above them.
 * - 1 `ROCK RAIN`: drifting rock outlines, a small triangle ship and a
 *   dotted line of shots.
 * - 2 `MAZE HUNT`: blue maze walls, a round yellow chaser with its mouth
 *   open and a row of dots.
 */
export const ARCADE_GAMES = [
  {
    title: "TILEFALL",
    body: TILE_NAVY,
    side: TILE_CYAN,
    accent: TILE_MAGENTA,
    demo: [
      ".......w...aaa....w.......",
      ".......w....a.....w.......",
      ".......w..........w.......",
      ".......w..........w.......",
      ".......w..........w.......",
      ".......wss......aaw.......",
      ".......wssaa..ssaaw.......",
      ".......wsaaassss.aw.......",
      ".......wwwwwwwwwwww.......",
    ],
  },
  {
    title: "ROCK RAIN",
    body: ROCK_CHARCOAL,
    side: ROCK_AMBER,
    accent: ROCK_WHITE,
    demo: [
      "..sss..............sss....",
      ".s...s.....a......s...s...",
      ".s...s.............sss....",
      "..sss......a..............",
      "..........................",
      ".......ss..a..............",
      ".......ss.................",
      "...........a..............",
      "..........aaa.............",
    ],
  },
  {
    title: "MAZE HUNT",
    body: MAZE_BLACK,
    side: MAZE_BLUE,
    accent: MAZE_YELLOW,
    demo: [
      "ssssssssssssssssssssssssss",
      "s...........ss...........s",
      "s.ssss.ssss.ss.ssss.ssss.s",
      "s...........aaa..........s",
      "s.w.w.w.w..aa...w.w.w.w..s",
      "s...........aaa..........s",
      "s.ssss.ssss.ss.ssss.ssss.s",
      "s...........ss...........s",
      "ssssssssssssssssssssssssss",
    ],
  },
] as const satisfies readonly ArcadeGame[];

/** A game's title, the key its side art is held to (`SIDE_ART`). */
type GameTitle = (typeof ARCADE_GAMES)[number]["title"];

/** The recruitment cabinet's on-screen title: our own. */
export const RECRUIT_TITLE = "VOID WING";

/**
 * The recruitment cabinet's demo: a pilot's target display. A round sight
 * in green, orange and blue with a cross of white dots in its middle, a
 * small round gauge in each corner and a green frame round all of it
 * (`g` green, `o` orange, `b` blue, `r` red, `w` white). Exported for the
 * test that holds its rows to one width.
 */
export const RECRUIT_DEMO: readonly string[] = [
  "..ggggggggggggggggggggggggggggggggggggggggg..",
  ".g.........................................g.",
  "g...ggggg.........ggggggggg.........ggggg...g",
  "g..gg...gg......ggg.......ggg......gg...gg..g",
  "g.gg.....gg....ggo.........ogg....gg.....gg.g",
  "g.g.......g...gooo.........ooog...g.......g.g",
  "g.grrrrwwwg..goooo.bbbbbbb.oooog..gwwwrrrrg.g",
  "g.g.......g.ggoo.bb.......bb.oogg.g.......g.g",
  "g.gg.....gg.gooobb.........bbooog.gg.....gg.g",
  "g..gg...gg.ggoo.b.....w..rr.b.oogg.gg...gg..g",
  "g...ggggg..goo.b...w..w......b.oog..ggggg...g",
  "g..........goo.b......w......b.oog..........g",
  "g..........goo.b.............b.oog..........g",
  "g..r.r.r...goo.b..www...www..b.oog...r.r.r..g",
  "g..........goo.b.............b.oog..........g",
  "g..........goo.b......w......b.oog..........g",
  "g...ggggg..goo.b..w...w......b.oog..ggggg...g",
  "g..gg...gg.ggoo.b.....w.....b.oogg.gg...gg..g",
  "g.gg.....gg.gooobb.........bbooog.gg.....gg.g",
  "g.g.......g.ggoo.bb.......bb.oogg.g.......g.g",
  "g.g.rrrrr.g..goooo.bbbbbbb.oooog..g.rrrrr.g.g",
  "g.g.......g...gooo.........ooog...g.......g.g",
  "g.gg.....gg....ggo.........ogg....gg.....gg.g",
  "g..gg...gg......ggg.......ggg......gg...gg..g",
  "g...ggggg.........ggggggggg.........ggggg...g",
  ".g.........................................g.",
  "..ggggggggggggggggggggggggggggggggggggggggg..",
];

/** The frame every recipe builds in. */
const ORIGIN: Frame = frameAt([0, 0, 0], 0);

/**
 * A thin shape standing on a cabinet's side: `outline` in the side view's
 * `(d, h)`, extruded from `out0` to `out1` out from the middle on side
 * `side` (`1` the `+a` side, `-1` the `-a` side). Built in a frame turned
 * to look out of that side, so the same outline reads the same way on
 * both faces.
 */
function sideShape(
  kitAt: KitAt,
  side: 1 | -1,
  outline: readonly DH[],
  out0: number,
  out1: number,
  s: Surface,
): void {
  const f = side > 0 ? sideways(ORIGIN) : yawed(ORIGIN, 0, 0, Math.PI / 2);
  kitAt(f).extrude(
    outline.map(([d, h]) => [-side * d, h] as const),
    out0,
    out1,
    s,
  );
}

/** A rectangle `d0..d1` by `h0..h1` in the side view: an outline for `sideShape`. */
const rect = (d0: number, d1: number, h0: number, h1: number): DH[] => [
  [d0, h0],
  [d1, h0],
  [d1, h1],
  [d0, h1],
];

/**
 * A rock's outline: `n` corners around `(d, h)` at radius `r`, each
 * corner's radius scaled by `wobble` (cycled), starting at `turn` radians,
 * so the rock is lumpy rather than round.
 */
function rockOutline(
  d: number,
  h: number,
  r: number,
  n: number,
  wobble: readonly number[],
  turn: number,
): DH[] {
  return Array.from({ length: n }, (_, i) => {
    const t = turn + (2 * Math.PI * i) / n;
    const w = wobble[i % wobble.length] ?? 1;
    return [d + r * w * Math.cos(t), h + r * w * Math.sin(t)] as const;
  });
}

/**
 * The face of a side profile from `p` to `q` as a map from `(u, n)` to the
 * side view: `u` runs from 0 at `p` to 1 at `q`, `n` is metres out of the
 * face (a profile runs counter-clockwise in the side view, so out is to
 * the right of `p` to `q`). What stands on a sloped face (a deck plate, a
 * marquee on a hood, a star on it) is built in these terms, so its layers
 * keep their spacing along the face's normal, not only in height.
 */
function onFace(p: DH, q: DH): (u: number, n: number) => DH {
  const len = Math.hypot(q[0] - p[0], q[1] - p[1]);
  const nd = (q[1] - p[1]) / len;
  const nh = (p[0] - q[0]) / len;
  return (u, n) => [
    p[0] + u * (q[0] - p[0]) + n * nd,
    p[1] + u * (q[1] - p[1]) + n * nh,
  ];
}

/** A profile's point `i`, failing loudly on an index it does not have. */
function at(profile: readonly DH[], i: number): DH {
  const p = profile[i];
  if (!p) throw new Error(`cabinet: the profile has no point ${String(i)}`);
  return p;
}

/**
 * An outline drawn in by `by` metres on all its edges: each edge moves
 * along its normal and the corners are where the moved edges meet. For a
 * counter-clockwise outline whose edges are longer than twice `by`.
 */
function drawnIn(outline: readonly DH[], by: number): DH[] {
  const n = outline.length;
  const edges = outline.map((p, i) => {
    const q = at(outline, (i + 1) % n);
    const len = Math.hypot(q[0] - p[0], q[1] - p[1]);
    const u = [(q[0] - p[0]) / len, (q[1] - p[1]) / len] as const;
    return { p: [p[0] - by * u[1], p[1] + by * u[0]] as const, u };
  });
  return edges.map(({ p, u }, i): DH => {
    const before = edges[(i + n - 1) % n] ?? { p, u };
    const v = before.u;
    const t =
      ((p[0] - before.p[0]) * u[1] - (p[1] - before.p[1]) * u[0]) /
      (v[0] * u[1] - v[1] * u[0]);
    return [before.p[0] + t * v[0], before.p[1] + t * v[1]];
  });
}

/**
 * A side profile with its screen stood upright: the points `[screen.d,
 * screen.h0]` and `[screen.d, screen.h1]` inserted after point
 * `afterIndex` (the slope's foot), so the slope between them becomes a
 * vertical face at the screen's depth and the rest of the outline stays
 * the profile's own.
 */
function withScreen(
  profile: readonly DH[],
  afterIndex: number,
  screen: { d: number; h0: number; h1: number },
): DH[] {
  return [
    ...profile.slice(0, afterIndex + 1),
    [screen.d, screen.h0],
    [screen.d, screen.h1],
    ...profile.slice(afterIndex + 1),
  ];
}

/**
 * What a cabinet's shared construction needs:
 * - `profile`: the side profile (the plan's, verbatim).
 * - `slopeFoot`: the index of the slope's foot, after which `withScreen`
 *   stands the screen; `deckFront`: the index of the deck's front edge,
 *   the deck running from it to the next point.
 * - `screen`: the upright screen face's depth and its bottom and top;
 *   `screenHalf` the half width of that upright piece and its bezel;
 *   `glassHalf` and `glassInset` the black glass inside the bezel.
 * - `bodyHalf`: the body's half width, where the side panels start;
 *   `sideOut`: where they end.
 * - `plateHalf`: the half width of the dark plate on the deck.
 */
interface CabinetSpec {
  profile: readonly DH[];
  slopeFoot: number;
  deckFront: number;
  screen: { d: number; h0: number; h1: number };
  screenHalf: number;
  glassHalf: number;
  glassInset: number;
  bodyHalf: number;
  sideOut: number;
  plateHalf: number;
}

/** The share of the deck's length its plate leaves bare at each end. */
const PLATE_MARGIN = 0.1;

/**
 * What `cabinet` hands back for the parts a recipe adds: the pixels'
 * depth on the screen (`pixD`, three decal layers out from its face), the
 * plate's top at `t` along the deck (0 at its front edge, 1 at its back)
 * and the deck's rise (height per metre of depth), which a round part on
 * the plate needs so that its top clears the slope all round.
 */
interface CabinetParts {
  pixD: number;
  deck: (t: number) => { d: number; h: number };
  rise: number;
}

/**
 * The construction of a cabinet that stands on the floor in one piece:
 * - The body in `body`, `profileAlong` of the profile in three pieces:
 *   two strips from `screenHalf` out to `bodyHalf` keeping the sloped
 *   face, and the middle piece with the screen stood upright
 *   (`withScreen`).
 * - Side panels of the same profile from `bodyHalf` to `sideOut` in `side`.
 * - The screen stack on the upright face, one `DECAL_LIFT` per layer: a
 *   dark bezel over the whole face, the black glass, then (the recipe's)
 *   pixels.
 * - A dark plate on the deck, from `PLATE_MARGIN` to `1 - PLATE_MARGIN`
 *   along it, its top `DECAL_LIFT` out of the deck along the deck's
 *   normal.
 */
function cabinet(
  k: Kit,
  kitAt: KitAt,
  s: Surfaces,
  c: CabinetSpec,
  body: Surface,
  side: Surface,
): CabinetParts {
  const { profile, screen, screenHalf: w, bodyHalf, sideOut } = c;
  for (const [a0, a1] of [
    [-bodyHalf, -w],
    [w, bodyHalf],
  ] as const)
    profileAlong(kitAt, ORIGIN, profile, a0, a1, body);
  profileAlong(
    kitAt,
    ORIGIN,
    withScreen(profile, c.slopeFoot, screen),
    -w,
    w,
    body,
  );
  profileAlong(kitAt, ORIGIN, profile, -sideOut, -bodyHalf, side);
  profileAlong(kitAt, ORIGIN, profile, bodyHalf, sideOut, side);
  k.panel(-w, w, screen.d + DECAL_LIFT, screen.h0, screen.h1, s.dark);
  k.panel(
    -c.glassHalf,
    c.glassHalf,
    screen.d + 2 * DECAL_LIFT,
    screen.h0 + c.glassInset,
    screen.h1 - c.glassInset,
    s.tinted(SCREEN_BLACK),
  );
  const p = at(profile, c.deckFront);
  const q = at(profile, c.deckFront + 1);
  const deck = onFace(p, q);
  const [u0, u1] = [PLATE_MARGIN, 1 - PLATE_MARGIN];
  profileAlong(
    kitAt,
    ORIGIN,
    [
      deck(u0, -0.005),
      deck(u1, -0.005),
      deck(u1, DECAL_LIFT),
      deck(u0, DECAL_LIFT),
    ],
    -c.plateHalf,
    c.plateHalf,
    s.dark,
  );
  return {
    pixD: screen.d + 3 * DECAL_LIFT,
    deck: (t) => {
      const [d, h] = deck(t, DECAL_LIFT);
      return { d, h };
    },
    rise: Math.abs((q[1] - p[1]) / (q[0] - p[0])),
  };
}

/**
 * A round part standing on a cabinet's deck plate at `a` and `t` along
 * the deck: an upright cylinder of `radius` whose top stands `height`
 * above the plate's highest point under it and whose foot sinks below its
 * lowest, so it neither floats nor sinks into the slope.
 */
function onDeck(
  k: Kit,
  parts: CabinetParts,
  a: number,
  t: number,
  radius: number,
  height: number,
  sides: number,
  s: Surface,
): { d: number; top: number } {
  const { d, h } = parts.deck(t);
  const slack = radius * parts.rise;
  k.cylinder(a, d, h - slack - 0.01, h + slack + height, radius, sides, s);
  return { d, top: h + slack + height };
}

/** One piece of side art: its outline in the side view, its surface and its decal layer. */
interface ArtPiece {
  outline: DH[];
  surface: Surface;
  lift: 0 | 1;
}

/** A game's side art, drawn in its palette. */
type SideArt = (game: ArcadeGame, s: Surfaces) => ArtPiece[];

/**
 * TILEFALL's side art: stacked blocks in magenta and a deep cyan, one
 * block bar per run of cells (`runsOf`), each with a small gap round it.
 */
const blockArt: SideArt = (game, s) => {
  const cell = 0.085;
  const gap = 0.006;
  const rows = [
    "aa....",
    ".aa...",
    "......",
    "......",
    ".ss...",
    ".s....",
    ".s....",
    "......",
    "..a...",
    ".aaa..",
    "......",
    "s...ss",
    "ss.aas",
    "saaa.s",
    "sssaas",
  ];
  const accent = s.tinted(game.accent);
  const deepSide = s.tinted(shade(game.side, 0.45));
  return runsOf(rows)
    .filter((r) => r.ch !== ".")
    .map((r) => {
      const h1 = 0.18 + (rows.length - r.row) * cell;
      return {
        outline: rect(
          0.08 + r.col * cell + gap,
          0.08 + (r.col + r.len) * cell - gap,
          h1 - cell + gap,
          h1 - gap,
        ),
        surface: r.ch === "a" ? accent : deepSide,
        lift: 0,
      };
    });
};

/**
 * ROCK RAIN's side art: rocks of all sizes, each a white rock (layer 0)
 * with an amber one a little smaller on it (layer 1), so only the white
 * rim shows.
 */
const rockArt: SideArt = (game, s) => {
  const wobble = [1, 0.8, 1.05, 0.75, 0.95, 0.85, 1.1];
  const rim = s.tinted(game.accent);
  const middle = s.tinted(game.side);
  return (
    [
      [0.5, 0.55, 0.16],
      [0.22, 0.95, 0.1],
      [0.27, 1.32, 0.08],
      [0.17, 0.32, 0.11],
      [0.6, 0.22, 0.07],
      [0.42, 0.86, 0.05],
      [0.14, 1.64, 0.09],
      [0.4, 1.72, 0.06],
    ] as const
  ).flatMap(([d, h, r]) => [
    { outline: rockOutline(d, h, r, 7, wobble, 0.3), surface: rim, lift: 0 },
    {
      outline: rockOutline(d, h, r - 0.02, 7, wobble, 0.3),
      surface: middle,
      lift: 1,
    },
  ]);
};

/**
 * MAZE HUNT's side art: maze lines in the body's black on a grid of 5 cm
 * from (d 0.1, h 0.2), the horizontal lines in layer 0 and the vertical
 * ones in layer 1 so a corner or a junction never stacks two faces at one
 * depth, and the yellow chaser in the middle; over the maze it climbs again,
 * its mouth open to a row of dots.
 */
const mazeArt: SideArt = (game, s) => {
  const step = 0.05;
  const w = 0.012;
  const lines: readonly (readonly [number, number, number, number])[] = [
    [0, 0, 11, 0],
    [0, 11, 11, 11],
    [0, 0, 0, 4],
    [0, 7, 0, 11],
    [11, 0, 11, 4],
    [11, 7, 11, 11],
    [2, 2, 4, 2],
    [7, 2, 9, 2],
    [2, 2, 2, 4],
    [9, 2, 9, 4],
    [4, 4, 7, 4],
    [5.5, 0, 5.5, 2],
    [2, 7, 2, 9],
    [9, 7, 9, 9],
    [2, 9, 4.5, 9],
    [6.5, 9, 9, 9],
    [4, 7, 7, 7],
    [5.5, 9, 5.5, 11],
  ];
  const ink = s.tinted(game.body);
  return [
    ...lines.map(([x0, y0, x1, y1]): ArtPiece => ({
      outline: rect(
        0.1 + x0 * step - w,
        0.1 + x1 * step + w,
        0.2 + y0 * step - w,
        0.2 + y1 * step + w,
      ),
      surface: ink,
      lift: x0 === x1 ? 1 : 0,
    })),
    {
      outline: discOutline(0.1 + 5.5 * step, 0.2 + 5.5 * step, 0.045, 10),
      surface: s.tinted(game.accent),
      lift: 0,
    },
    {
      outline: [
        [0.24, 1.17],
        ...Array.from({ length: 13 }, (_, i): DH => {
          const t = Math.PI * (3 / 4 + (3 / 2) * (i / 12));
          return [0.24 + 0.11 * Math.cos(t), 1.17 + 0.11 * Math.sin(t)];
        }),
      ],
      surface: s.tinted(game.accent),
      lift: 0,
    },
    ...[1.32, 1.44, 1.56, 1.68, 1.8].map((h): ArtPiece => ({
      outline: discOutline(0.24, h, h > 1.75 ? 0.035 : 0.018, 8),
      surface: s.tinted(PIXEL_WHITE),
      lift: 0,
    })),
  ];
};

/** Each game's side art, keyed by its title so a reordered game list keeps art and palette together. */
const SIDE_ART = {
  TILEFALL: blockArt,
  "ROCK RAIN": rockArt,
  "MAZE HUNT": mazeArt,
} satisfies Record<GameTitle, SideArt>;

/** The arcade cabinet's side profile (the plan's, verbatim): deck front, deck, screen slope, marquee, top. */
const ARCADE_PROFILE: readonly DH[] = [
  [0, 0],
  [0.75, 0],
  [0.75, 0.86],
  [0.55, 0.98],
  [0.47, 1.06],
  [0.42, 1.55],
  [0.56, 1.6],
  [0.56, 1.9],
  [0, 1.95],
];

/**
 * The arcade cabinet, backed against its wall, one game per variant
 * (`ARCADE_GAMES`), built on `cabinet`:
 * - The body in the game's body colour over `a` -0.35 to 0.35: an upright
 *   front to the control deck (h 0.86), the deck sloping back up, the
 *   screen slope, the marquee's upright face (d 0.56, h 1.6 to 1.9) and the
 *   top. Over the screen's width (`a` +-0.33) the slope stands upright at
 *   d 0.45 from h 1.08 to 1.5.
 * - Side panels from `a` +-0.35, their edges in the accent colour all
 *   round and their outer faces in the game's side colour, with its art
 *   (`SIDE_ART`) in the last two decal layers, so the art ends on the
 *   footprint's edge rather than past it.
 * - The screen: the title card (`textRows(title)`, groups 0 to 3) in the
 *   band h 1.33 to 1.47 and the demo (groups 4 to 7) in h 1.10 to 1.30, in
 *   the swap bank.
 * - The marquee (h 1.62 to 1.86, on the upright face at d 0.56): a steady
 *   `s.signal` glow in a softened accent colour with the title in dark
 *   pixels on it, between two metal strips.
 * - On the deck plate a joystick (a metal shaft and a ball in the accent
 *   colour), three accent buttons and two small white start buttons;
 *   under the deck two bands in the game's colours, a framed coin door
 *   with two small steady orange slots over their flaps, and a metal kick
 *   plate.
 */
const arcadeCabinet: HeroRecipe = ({ k, kitAt, s, variant, kind }) => {
  const { hw } = heroHalf(kind, variant);
  const game = ARCADE_GAMES[variant];
  if (!game) throw new Error(`arcade: no game for variant ${String(variant)}`);
  const accent = s.tinted(game.accent);
  const sideOut = hw - 3 * DECAL_LIFT;
  const side = s.tinted(game.side);
  const parts = cabinet(
    k,
    kitAt,
    s,
    {
      profile: ARCADE_PROFILE,
      slopeFoot: 4,
      deckFront: 2,
      screen: { d: 0.45, h0: 1.08, h1: 1.5 },
      screenHalf: 0.33,
      glassHalf: 0.3,
      glassInset: 0.015,
      bodyHalf: hw - 0.05,
      sideOut,
      plateHalf: 0.3,
    },
    s.tinted(game.body),
    accent,
  );
  for (const way of [1, -1] as const) {
    sideShape(
      kitAt,
      way,
      drawnIn(ARCADE_PROFILE, 0.016),
      sideOut,
      sideOut + DECAL_LIFT,
      side,
    );
    for (const { outline, surface, lift } of SIDE_ART[game.title](game, s)) {
      const out0 = sideOut + (1 + lift) * DECAL_LIFT;
      sideShape(kitAt, way, outline, out0, out0 + DECAL_LIFT, surface);
    }
  }
  blinkPicture(
    k,
    s,
    textRows(game.title),
    [-0.28, 0.28, 1.33, 1.47],
    parts.pixD,
    0,
    (ch) => (ch === "#" ? game.accent : null),
  );
  const demoTint: Record<string, Rgb> = {
    a: game.accent,
    s: game.side,
    w: PIXEL_WHITE,
  };
  blinkPicture(
    k,
    s,
    game.demo,
    [-0.28, 0.28, 1.1, 1.3],
    parts.pixD,
    4,
    (ch) => demoTint[ch] ?? null,
  );
  // The marquee.
  const md = at(ARCADE_PROFILE, 6)[0];
  k.panel(
    -0.34,
    0.34,
    md + DECAL_LIFT,
    1.62,
    1.86,
    s.signal(shade(game.accent, 0.66)),
  );
  for (const h of [1.61, 1.87])
    k.box(
      -0.34,
      0.34,
      md - 0.01,
      md + 2 * DECAL_LIFT,
      h - 0.008,
      h + 0.008,
      s.metal,
    );
  const title = textRows(game.title);
  const m = fit(title, -0.31, 0.31, 1.66, 1.82);
  const ink = s.tinted(MARQUEE_INK);
  pixelPanel(k, title, m.left, m.top, m.px, md + 2 * DECAL_LIFT, (ch) =>
    ch === "#" ? ink : null,
  );
  // The joystick and the buttons.
  const t = 0.45;
  const shaft = onDeck(k, parts, -0.15, t, 0.011, 0.1, 6, s.metal);
  const ballH = shaft.top;
  k.lathe(
    -0.15,
    shaft.d,
    [
      [0, ballH - 0.01],
      [0.02, ballH - 0.004],
      [0.028, ballH + 0.015],
      [0.02, ballH + 0.034],
      [0, ballH + 0.04],
    ],
    8,
    accent,
  );
  for (const a of [0.04, 0.12, 0.2])
    onDeck(k, parts, a, t, 0.024, 0.012, 8, accent);
  // The two start buttons at the back of the deck.
  for (const a of [-0.24, 0.27])
    onDeck(k, parts, a, 0.72, 0.014, 0.01, 8, s.tinted(PIXEL_WHITE));
  // The front: two bands in the game's colours, the coin door with its
  // slots and their return flaps, and a metal kick plate.
  const front = at(ARCADE_PROFILE, 1)[0];
  for (const [h, tall, band] of [
    [0.74, 0.05, accent],
    [0.685, 0.03, side],
  ] as const)
    k.box(-0.34, 0.34, front - 0.01, front + DECAL_LIFT, h, h + tall, band);
  k.box(-0.34, 0.34, front - 0.01, front + DECAL_LIFT, 0.012, 0.09, s.metal);
  k.box(-0.15, 0.15, front - 0.01, front + DECAL_LIFT, 0.2, 0.62, s.metal);
  k.box(-0.135, 0.135, front, front + 2 * DECAL_LIFT, 0.215, 0.605, s.dark);
  for (const a of [-0.06, 0.06]) {
    k.box(
      a - 0.012,
      a + 0.012,
      front + DECAL_LIFT,
      front + 3 * DECAL_LIFT,
      0.49,
      0.55,
      s.signal(COIN_ORANGE),
    );
    k.box(
      a - 0.035,
      a + 0.035,
      front + DECAL_LIFT,
      front + 3 * DECAL_LIFT,
      0.27,
      0.35,
      s.metal,
    );
  }
};

/**
 * The recruitment cabinet's side panels in the side view: a head with a
 * hood, and an arm that reaches out under it. They start over the floor:
 * under them the cabinet stands on a narrower pedestal.
 */
const RECRUIT_SIDE: readonly DH[] = [
  [0, 0.64],
  [0.86, 0.64],
  [1.13, 0.74],
  [1.13, 0.92],
  [0.78, 1.03],
  [0.7, 1.22],
  [0.66, 1.68],
  [0.74, 1.83],
  [0.65, 2.0],
  [0, 2.0],
];

/**
 * The body between the side panels: an upright front behind the arms, the
 * sloped face of the button panels, the screen's upright face and the
 * hood (points 5 to 6), which carries the marquee.
 */
const RECRUIT_BODY: readonly DH[] = [
  [0, 0.66],
  [0.72, 0.66],
  [0.72, 1.0],
  [0.62, 1.22],
  [0.6, 1.72],
  [0.72, 1.84],
  [0.64, 1.99],
  [0, 1.99],
];

/** The two control arms' shape in the side view; points 3 to 4 are the deck, front to back. */
const RECRUIT_ARM: readonly DH[] = [
  [0.7, 0.67],
  [0.85, 0.67],
  [1.11, 0.77],
  [1.11, 0.86],
  [0.7, 0.98],
];

/** The stars on the recruitment side panels, in the side view. */
const SIDE_STARS: readonly DH[] = [
  [0.1, 0.75],
  [0.22, 0.92],
  [0.1, 1.12],
  [0.3, 0.72],
  [0.72, 0.72],
  [0.96, 0.8],
  [0.84, 0.92],
  [0.1, 1.45],
  [0.17, 1.72],
  [0.08, 1.9],
  [0.55, 1.88],
  [0.52, 1.5],
  [0.58, 1.12],
];

/**
 * The button panels on the slope under the screen, left to right: each
 * one's edges across the cabinet and its lights as a small picture, `b`
 * blue, `y` yellow, `r` red, `g` green, `o` orange.
 */
const BUTTON_PANELS: readonly {
  a: readonly [number, number];
  lights: readonly string[];
}[] = [
  { a: [-0.41, -0.21], lights: ["g.g.", "bbyb", "bbyb"] },
  { a: [-0.17, -0.07], lights: ["wr", "wg", "wy"] },
  { a: [-0.04, 0.17], lights: ["bo.yrr", "wb.yor", "gr.oyr"] },
  { a: [0.21, 0.41], lights: ["oooo", "w.rr", "w.rr"] },
];

/** The marquee's place on the hood's face: the title's box, `a` half width and `u` range, and its two lines. */
const HOOD_TITLE = { u0: 0.2, u1: 0.8, half: 0.4 } as const;

/**
 * Lays `rows` of a pixel text on a sloped face of a side profile, as the
 * recruitment marquee carries its title: fitted with `fit` into `a0..a1`
 * across the face by `s0..s1` metres up it, each lit run a thin block
 * from `n0` to `n1` out of the face (`profileAlong` over `face`, `onFace`'s
 * map, whose `u` runs over `len` metres), so the letters lean with the
 * face rather than stand upright off it. Returns the pixel size.
 */
function faceText(
  kitAt: KitAt,
  face: (u: number, n: number) => DH,
  len: number,
  rows: readonly string[],
  box: readonly [a0: number, a1: number, s0: number, s1: number],
  n0: number,
  n1: number,
  sf: Surface,
): number {
  const { px, left, top } = fit(rows, ...box);
  for (const r of pixelRuns(rows)) {
    const u1 = (top - r.row * px) / len;
    const u0 = (top - (r.row + 1) * px) / len;
    profileAlong(
      kitAt,
      ORIGIN,
      [face(u0, n0), face(u1, n0), face(u1, n1), face(u0, n1)],
      left + r.col * px,
      left + (r.col + r.len) * px,
      sf,
    );
  }
  return px;
}

/** The fighter on the recruitment side panels, nose up: its hull with two swept wings, and its keel. */
const FIGHTER: readonly DH[] = [
  [0.34, 1.8],
  [0.39, 1.55],
  [0.54, 1.36],
  [0.54, 1.27],
  [0.4, 1.34],
  [0.34, 1.29],
  [0.28, 1.34],
  [0.14, 1.27],
  [0.14, 1.36],
  [0.29, 1.55],
];
const KEEL: readonly DH[] = [
  [0.34, 1.7],
  [0.32, 1.5],
  [0.34, 1.36],
  [0.36, 1.5],
];

/** Half the side of a star square, in metres. */
const STAR_HALF = 0.007;

/**
 * The recruitment cabinet, backed against its wall, wider and deeper than
 * the arcade cabinet and shaped as a pilot's seat of controls:
 * - A narrow black pedestal with a coin door, and on it the wide head
 *   (`RECRUIT_BODY`) between two side panels (`RECRUIT_SIDE`).
 * - Two control arms reach out to the player, one at each side with an
 *   open gap between them, each with a grey plate, a flight stick with a
 *   red button and two small buttons.
 * - The side panels' edges are lit a steady blue all round; on their
 *   outer faces a night sky with stars, a planet and a fighter.
 * - The screen: `VOID WING` in the upper band (groups 0 to 3) and the
 *   target display (`RECRUIT_DEMO`, groups 4 to 7) under it, in the swap
 *   bank; on the slope under it four white-framed panels of small lights.
 * - The hood's leaning face carries the original's title
 *   (`MARKS.recruitMarquee`, C18) in `RECRUIT_MARQUEE_INK`, steady and
 *   lit, between two thin white lines, its letters thin blocks that lean
 *   with the hood (`faceText`).
 */
const recruitCabinet: HeroRecipe = ({ k, kitAt, s, variant, kind }) => {
  const { hw } = heroHalf(kind, variant);
  const plain = (c: Rgb) => s.tinted(c, LAYER.decal);
  const black = plain(RECRUIT_BLACK);
  const plate = plain(PLATE_GREY);
  const frame = plain(FRAME_WHITE);
  const inner = hw - 0.055;
  const panel = hw - 3 * DECAL_LIFT;
  // The pedestal and its coin door.
  k.bevelBox(-0.36, 0.36, 0, 0.76, 0, 0.09, 0.015, black);
  k.box(-0.29, 0.29, 0.012, 0.66, 0.08, 0.67, black);
  k.box(-0.13, 0.13, 0.65, 0.68, 0.22, 0.54, plate);
  for (const a of [-0.05, 0.05]) {
    k.box(a - 0.028, a + 0.028, 0.67, 0.69, 0.4, 0.49, black);
    k.box(a - 0.007, a + 0.007, 0.68, 0.7, 0.42, 0.47, frame);
  }
  k.box(-0.06, 0.06, 0.67, 0.69, 0.25, 0.32, black);
  // The head between its side panels, and their pictures.
  profileAlong(kitAt, ORIGIN, RECRUIT_BODY, -inner, inner, black);
  const star = s.signal(STAR_WHITE);
  const r = STAR_HALF;
  for (const side of [1, -1] as const) {
    sideShape(kitAt, side, RECRUIT_SIDE, inner, panel, s.signal(EDGE_BLUE));
    sideShape(
      kitAt,
      side,
      drawnIn(RECRUIT_SIDE, 0.014),
      panel,
      panel + DECAL_LIFT,
      plain(NIGHT_BLUE),
    );
    const art = [
      [FIGHTER, plain(FIGHTER_HULL), 1],
      [KEEL, plain(FIGHTER_KEEL), 2],
      [discOutline(0.52, 0.88, 0.14, 16), plain(PLANET_VIOLET), 1],
      ...SIDE_STARS.map(
        ([d, h]) => [rect(d - r, d + r, h - r, h + r), star, 1] as const,
      ),
    ] as const;
    for (const [outline, surface, lifts] of art)
      sideShape(
        kitAt,
        side,
        outline,
        hw + (lifts - 3) * DECAL_LIFT,
        hw + (lifts - 2) * DECAL_LIFT,
        surface,
      );
  }
  // The arms with their plates, sticks and buttons.
  const deck = onFace(at(RECRUIT_ARM, 3), at(RECRUIT_ARM, 4));
  const onArm = (
    a0: number,
    a1: number,
    [u0, u1]: readonly [number, number],
    [n0, n1]: readonly [number, number],
    sf: Surface,
  ) => {
    profileAlong(
      kitAt,
      ORIGIN,
      [deck(u0, n0), deck(u1, n0), deck(u1, n1), deck(u0, n1)],
      a0,
      a1,
      sf,
    );
  };
  for (const side of [1, -1] as const) {
    const [a0, a1] = side > 0 ? [0.17, inner] : [-inner, -0.17];
    const mid = (a0 + a1) / 2;
    // Into the side panel, so that no two ends share a plane.
    const reach = side * DECAL_LIFT;
    profileAlong(
      kitAt,
      ORIGIN,
      RECRUIT_ARM,
      a0 + Math.min(reach, 0),
      a1 + Math.max(reach, 0),
      black,
    );
    onArm(a0 + 0.03, a1 - 0.03, [0.1, 0.92], [-0.01, 0.01], plate);
    // The rim on the arm's inner edge.
    const rim = side > 0 ? a0 : a1;
    onArm(rim - 0.012, rim + 0.012, [0.0, 0.98], [-0.03, 0.03], black);
    const [d, h] = deck(0.52, 0.01);
    k.cylinder(mid, d, h - 0.02, h + 0.03, 0.045, 10, black);
    k.cylinder(mid, d, h + 0.02, h + 0.1, 0.014, 6, s.metal);
    k.lathe(
      mid,
      d,
      [
        [0.018, h + 0.08],
        [0.028, h + 0.13],
        [0.022, h + 0.2],
        [0.03, h + 0.235],
        [0, h + 0.25],
      ],
      8,
      black,
    );
    k.cylinder(mid, d, h + 0.24, h + 0.258, 0.012, 6, plain(FIRE_RED));
    for (const [i, tint] of [FIRE_RED, TITLE_GOLD].entries())
      onArm(
        mid - 0.06 + i * 0.08,
        mid - 0.02 + i * 0.08,
        [0.16, 0.25],
        [0, 0.025],
        plain(tint),
      );
  }
  // The button panels on the slope under the screen.
  const slope = onFace(at(RECRUIT_BODY, 2), at(RECRUIT_BODY, 3));
  const rise = Math.hypot(0.1, 0.22);
  const onSlope = (
    [a0, a1]: readonly [number, number],
    [s0, s1]: readonly [number, number],
    [n0, n1]: readonly [number, number],
    sf: Surface,
  ) => {
    const [u0, u1] = [s0 / rise, s1 / rise];
    profileAlong(
      kitAt,
      ORIGIN,
      [slope(u0, n0), slope(u1, n0), slope(u1, n1), slope(u0, n1)],
      a0,
      a1,
      sf,
    );
  };
  const lamps: Record<string, Surface> = {
    b: s.signal([0.14, 0.32, 0.64]),
    y: s.signal([0.64, 0.5, 0.06]),
    r: s.signal([0.64, 0.08, 0.05]),
    g: s.signal([0.1, 0.55, 0.16]),
    o: s.signal([0.64, 0.3, 0.05]),
    w: frame,
  };
  for (const { a, lights } of BUTTON_PANELS) {
    const [a0, a1] = a;
    const [s0, s1] = [0.045, 0.205];
    onSlope([a0, a1], [s0, s1], [-DECAL_LIFT, DECAL_LIFT], frame);
    onSlope(
      [a0 + DECAL_LIFT, a1 - DECAL_LIFT],
      [s0 + DECAL_LIFT, s1 - DECAL_LIFT],
      [0, 2 * DECAL_LIFT],
      black,
    );
    lights.forEach((row, i) => {
      const step = (a1 - a0 - 0.024) / row.length;
      const up = s1 - 0.035 - i * 0.045;
      [...row].forEach((ch, j) => {
        const lamp = lamps[ch];
        const at0 = a0 + 0.012 + (j + 0.5) * step;
        if (lamp)
          onSlope(
            [at0 - 0.0075, at0 + 0.0075],
            [up - 0.008, up + 0.008],
            [DECAL_LIFT, 3 * DECAL_LIFT],
            lamp,
          );
      });
    });
  }
  // The screen in its frame.
  const face = kitAt(ORIGIN);
  const [sd, sh0, sh1] = [0.63, 1.24, 1.71];
  face.box(-0.42, 0.42, 0.58, sd, sh0, sh1, plate);
  face.panel(
    -0.39,
    0.39,
    sd + DECAL_LIFT,
    sh0 + 0.02,
    sh1 - 0.015,
    s.tinted(SCREEN_BLACK, LAYER.decal),
  );
  const pix = sd + 2 * DECAL_LIFT;
  blinkPicture(
    k,
    s,
    textRows(RECRUIT_TITLE),
    [-0.22, 0.22, 1.625, 1.685],
    pix,
    0,
    (ch) => (ch === "#" ? TITLE_GOLD : null),
  );
  const demoTint: Record<string, Rgb> = {
    g: SIGHT_GREEN,
    o: SIGHT_ORANGE,
    b: SIGHT_BLUE,
    r: SIGHT_RED,
    w: PIXEL_WHITE,
  };
  blinkPicture(
    k,
    s,
    RECRUIT_DEMO,
    [-0.36, 0.36, 1.27, 1.615],
    pix,
    4,
    (ch) => demoTint[ch] ?? null,
  );
  // The marquee on the hood's face, between its two lines.
  const p = at(RECRUIT_BODY, 5);
  const q = at(RECRUIT_BODY, 6);
  const hood = onFace(p, q);
  const len = Math.hypot(q[0] - p[0], q[1] - p[1]);
  const T = HOOD_TITLE;
  faceText(
    kitAt,
    hood,
    len,
    textRows(MARKS.recruitMarquee),
    [-T.half, T.half, T.u0 * len, T.u1 * len],
    0,
    DECAL_LIFT,
    s.signal(RECRUIT_MARQUEE_INK),
  );
  for (const u of [0.07, 0.93])
    profileAlong(
      kitAt,
      ORIGIN,
      [
        hood(u - 0.02, -0.005),
        hood(u + 0.02, -0.005),
        hood(u + 0.02, DECAL_LIFT),
        hood(u - 0.02, DECAL_LIFT),
      ],
      -0.43,
      0.43,
      frame,
    );
};

/** The arcade kinds' recipes. */
export const ARCADE_RECIPES = {
  "arcade-cabinet": arcadeCabinet,
  "recruit-cabinet": recruitCabinet,
} satisfies Record<
  Extract<HeroKind, "arcade-cabinet" | "recruit-cabinet">,
  HeroRecipe
>;
