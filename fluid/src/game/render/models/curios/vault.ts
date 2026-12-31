/**
 * The vault curios' recipes (0.43.0): the chip in its flask, and the foam
 * can, which opens. Every colour the tests look for is a tint of its
 * own (`FLASK`, `CAN`).
 *
 * - The flask is a level glass cylinder between two bowed metal arms that
 *   rise from a thick metal tube on a dark stand. The glass is drawn by its
 *   edges alone (`GLASS_EDGE`): a ring at each end and four level bars, set
 *   where none crosses the chip for a player in front of it. Two rods run
 *   between the hubs at its ends and carry the chip: a dark red bar of small
 *   cubes over a golden core, a gold comb at its right end, its lower left
 *   corner broken off and the cubes beside the break burnt. The chip leans
 *   back (`CHIP_LEAN`), so its broad side looks up at who stands before it.
 *   The stand's front carries `MARKS.flaskMaker` in two lines.
 * - The can is a straight can of sixteen sides, dark blue above, with red
 *   and white stripes round its lower half that rise to the right, a white
 *   shoulder and a dark blue cap with a nozzle. A stripe's piece on a side
 *   is one leaning quad (`slanted`), so the stripes run round as a true
 *   spiral, and their ends are hidden in the shoulder's rim and the can's
 *   lip. The print has one seam, at the back, as a real can has. The dark
 *   blue field over the stripes (`CAN.field`) carries the
 *   wordmark (`CAN_WORDMARK`), bent round the front with the can.
 * - Shut, the can stands on its silver foot with a thin dark seam between
 *   them. Open, the same can stands 7 cm higher on a silver column, and a
 *   ring of ten vials stands round the column in two discs, over a fluted
 *   base with a red seal.
 * - The can is built in three pieces. The foot, the seam and the column
 *   stand still in the curio's own mesh, the column well inside the shut can.
 *   The can itself (`canShell`) is a mover, built shut, that twists and rises
 *   (`canPoses`). What stands round the column (`rack`) reaches almost to the
 *   shell, too near to lie behind it unseen, so it is a mover of its own that
 *   is drawn only while the shell is off the foot.
 * - The can stands on desks, benches and tables only, always under the
 *   eye, so the undersides of its foot, its lip and its discs are left out.
 */

import { CAN_S, CAN_TWIST_S } from "../../../timing";
import type { Curio, CurioKind } from "../../../world/types";
import { CELL } from "../../../world/units";
import { createBuilder, type Surface } from "../../geometry";
import { createKit, frameAt, type Frame, type Kit } from "../../kit";
import type { Look, Rgb } from "../../looks";
import { REST_POSE, type MoverPose } from "../../parts";
import {
  placedFrame,
  poseKey,
  propMover,
  profileAlong,
  surfaces,
  yawed,
  type KitAt,
  type Mover,
  type Surfaces,
} from "../common";
import {
  MARK_PROUD,
  pixelPanel,
  pixelRuns,
  type PixelRun,
  textRows,
  WIDE_M,
  WIDE_N,
  widened,
} from "../heroes/pixels";
import { CAN_WORDMARK, MARKS } from "../marks";
import type { CurioRecipe } from "./common";
import { GLASS_EDGE } from "./finds";

/** Every curio in this file is built in this frame, at the origin. */
const ORIGIN: Frame = frameAt([0, 0, 0], 0);

// --- The chip in its flask ---------------------------------------------------

/** The flask's sizes the tests hold it to, and its colours. */
export const FLASK = {
  /** The height of the glass cylinder's axis, and its radius. */
  axis: 0.187,
  glassR: 0.029,
  /** The arms, the end caps, the tube and the hubs: brushed steel in four shades. */
  arm: [0.44, 0.47, 0.53],
  cap: [0.6, 0.63, 0.69],
  tube: [0.52, 0.55, 0.61],
  hub: [0.66, 0.69, 0.74],
  rod: [0.7, 0.72, 0.75],
  /** The seals between the caps and the glass. */
  seal: [0.08, 0.08, 0.1],
  /** The stand and its letters. */
  stand: [0.13, 0.14, 0.17],
  letters: [0.82, 0.86, 0.92],
  /** The chip: its cubes, the burnt ones, the core between them, its comb. */
  red: [0.62, 0.07, 0.08],
  scorched: [0.2, 0.05, 0.05],
  core: [0.62, 0.4, 0.14],
  gold: [0.92, 0.7, 0.24],
} as const satisfies Record<string, number | Rgb>;

/** How far the chip leans back, in radians. */
const CHIP_LEAN = 0.35;

/**
 * A block of the chip, from `a0` to `a1` along, `u0` to `u1` up its broad
 * side from the axis and `t` thick to both sides, leaning with the chip.
 */
function chipBlock(
  kitAt: KitAt,
  a0: number,
  a1: number,
  u0: number,
  u1: number,
  t: number,
  s: Surface,
): void {
  const [c, n] = [Math.cos(CHIP_LEAN), Math.sin(CHIP_LEAN)];
  const at = (u: number, w: number) =>
    [w * c - u * n, FLASK.axis + u * c + w * n] as const;
  profileAlong(
    kitAt,
    ORIGIN,
    [at(u0, -t), at(u0, t), at(u1, t), at(u1, -t)],
    a0,
    a1,
    s,
  );
}

/** The chip's left end, its rows' and columns' step and the gap between two cubes. */
const CHIP_A0 = -0.025;
const CUBE_A = 0.0071;
const CUBE_U = 0.25 / 30;
const CUBE_GAP = 0.0013;
/** The cubes in a row, and how many of them the break took off each row's left end, from the top. */
const COLUMNS = 5;
const GONE: readonly number[] = [0, 1, 2];
/** Where the core's broken edge starts, for each half row from the top. */
const BREAK: readonly number[] = [
  -0.025, -0.0241, -0.0205, -0.0176, -0.0134, -0.0116,
];

function chip(kitAt: KitAt, s: Surfaces): void {
  const top = (3 * CUBE_U) / 2;
  const red = s.tinted(FLASK.red);
  const burnt = s.tinted(FLASK.scorched);
  const core = s.tinted(FLASK.core);
  const gold = s.tinted(FLASK.gold);
  BREAK.forEach((a, i) => {
    const u1 = top - (i * CUBE_U) / 2;
    chipBlock(kitAt, a, 0.011, u1 - CUBE_U / 2, u1, 0.003, core);
  });
  const g = CUBE_GAP / 2;
  GONE.forEach((gone, r) => {
    const u1 = top - r * CUBE_U;
    for (let c = gone; c < COLUMNS; c++) {
      const a = CHIP_A0 + c * CUBE_A;
      // The cube at the break is burnt.
      chipBlock(
        kitAt,
        a + g,
        a + CUBE_A - g,
        u1 - CUBE_U + g,
        u1 - g,
        0.005,
        c === gone ? burnt : red,
      );
    }
  });
  // The strip beside the cubes, the comb's teeth in it and its plate.
  const over = top + 0.0002;
  chipBlock(kitAt, 0.0106, 0.0142, -over, over, 0.0045, red);
  for (let i = 0; i < 6; i++) {
    const u = (i - 2.5) * 0.0036;
    chipBlock(kitAt, 0.0138, 0.018, u - 0.0009, u + 0.0009, 0.0028, gold);
  }
  chipBlock(kitAt, 0.0176, 0.025, -0.0102, 0.0102, 0.0022, gold);
}

/** One arm's outline, `[a, h]`, on the right: up from the tube, bowed out, in to the flask. */
const ARM: readonly (readonly [number, number])[] = [
  [0.055, 0.088],
  [0.067, 0.088],
  [0.0695, 0.1],
  [0.0695, 0.145],
  [0.063, 0.172],
  [0.061, 0.22],
  [0.0545, 0.22],
  [0.0545, 0.168],
  [0.058, 0.148],
  [0.058, 0.118],
  [0.055, 0.112],
];

/** The stand's front and the pixel of its letters. */
const STAND_D = 0.0465;
const LETTER_PX = 0.0031;

/** The maker's name in the font, its M and N wide, cut into two lines at its space. */
export function makerLines(): string[][] {
  const name = MARKS.flaskMaker;
  const cut = name.indexOf(" ");
  const rows = textRows(name);
  const line = (from: number, to: number) =>
    widened(
      name.slice(from, to),
      rows.map((row) => row.slice(4 * from)),
      { M: WIDE_M, N: WIDE_N },
    );
  return [line(0, cut), line(cut + 1, name.length)];
}

const chipFlask: CurioRecipe = ({ k, kitAt, s }) => {
  const { axis, glassR } = FLASK;
  // The stand, its upper edges sloped, and the maker's name on its front.
  profileAlong(
    kitAt,
    ORIGIN,
    [
      [-0.0465, 0],
      [STAND_D, 0],
      [STAND_D, 0.056],
      [0.026, 0.081],
      [-0.026, 0.081],
      [-0.0465, 0.056],
    ],
    -0.063,
    0.063,
    s.tinted(FLASK.stand),
  );
  const ink = s.tinted(FLASK.letters);
  makerLines().forEach((line, i) =>
    pixelPanel(
      k,
      line,
      (-(line[0]?.length ?? 0) * LETTER_PX) / 2,
      0.045 - i * 6 * LETTER_PX,
      LETTER_PX,
      STAND_D + MARK_PROUD,
      (ch) => (ch === "#" ? ink : null),
    ),
  );
  // The tube on it, with a collar near each end.
  k.cylinderAlong(-0.056, 0.056, 0, 0.1025, 0.024, 12, s.tinted(FLASK.tube));
  for (const a of [-0.047, 0.047])
    k.cylinderAlong(
      a - 0.0025,
      a + 0.0025,
      0,
      0.1025,
      0.0258,
      12,
      s.tinted(FLASK.cap),
    );
  // At each end an arm, the flask's cap, seal and inner ring, and the hub.
  const glass = s.tinted(GLASS_EDGE);
  for (const side of [-1, 1]) {
    k.extrude(
      ARM.map(([a, h]) => [a * side, h] as const),
      -0.017,
      0.017,
      s.tinted(FLASK.arm),
    );
    const along = (a0: number, a1: number, r: number, n: number, ink: Rgb) =>
      k.cylinderAlong(a0 * side, a1 * side, 0, axis, r, n, s.tinted(ink));
    along(0.05, 0.057, 0.0315, 12, FLASK.cap);
    along(0.046, 0.0505, 0.0285, 12, FLASK.seal);
    along(0.0425, 0.0465, 0.031, 12, FLASK.cap);
    along(0.031, 0.043, 0.012, 10, FLASK.hub);
    // The glass's end, a thin ring against the inner ring.
    kitAt(yawed(ORIGIN, 0.0418 * side, 0, Math.PI / 2)).ring(
      0,
      0,
      axis,
      glassR,
      0.0011,
      3,
      12,
      glass,
      "inward",
    );
  }
  // The glass between them: four level bars. Angles from the front, up.
  for (const t of [90, 215, 270, 325]) {
    const r = (t * Math.PI) / 180;
    k.cylinderAlong(
      -0.043,
      0.043,
      glassR * Math.cos(r),
      axis + glassR * Math.sin(r),
      0.0009,
      4,
      glass,
    );
  }
  // The rods, from hub to hub through the chip's upper and lower edge.
  for (const u of [-0.0092, 0.0092])
    k.cylinderAlong(
      -0.032,
      0.032,
      -u * Math.sin(CHIP_LEAN),
      axis + u * Math.cos(CHIP_LEAN),
      0.0009,
      4,
      s.tinted(FLASK.rod),
    );
  chip(kitAt, s);
};

// --- The foam can ------------------------------------------------------------

/** The can's print the tests hold it to, in the closed can's heights, and its colours. */
export const CAN = {
  /** Over this height no stripe runs. */
  stripes: 0.115,
  /** The wordmark's field on the front, dark blue: its bottom and top. */
  field: [0.093, 0.128],
  navy: [0.07, 0.1, 0.3],
  red: [0.78, 0.09, 0.1],
  white: [0.93, 0.93, 0.92],
  /** The wordmark's letters. */
  letters: [0.95, 0.95, 0.95],
  /** The shoulder, and the cap with its nozzle. */
  shoulder: [0.95, 0.95, 0.94],
  nozzle: [0.08, 0.12, 0.34],
  /** The can's own rolled lip, the foot under it and the seam between them. */
  lip: [0.56, 0.58, 0.62],
  foot: [0.58, 0.6, 0.64],
  seam: [0.06, 0.06, 0.07],
  /** The rack: its seal, its fluted base, its column and its two discs. */
  ring: [0.55, 0.16, 0.1],
  base: [0.55, 0.57, 0.61],
  flute: [0.28, 0.3, 0.33],
  column: [0.6, 0.62, 0.66],
  disc: [0.5, 0.52, 0.56],
  /** A vial: what is in it, its label, its cap and the yellow in the cap. */
  liquid: [0.8, 0.82, 0.12],
  label: [0.96, 0.96, 0.95],
  vialCap: [0.86, 0.87, 0.8],
  vialTop: [0.85, 0.8, 0.2],
} as const satisfies Record<string, number | readonly [number, number] | Rgb>;

/** The can's sides, its printed wall's radius at a corner, and at a side's middle. */
const SIDES = 16;
const WALL_R = 0.0325;
const WALL_FACE = WALL_R * Math.cos(Math.PI / SIDES);
const WALL_HALF = WALL_R * Math.sin(Math.PI / SIDES);
/**
 * How far a side of the wall reaches over the next one. The stripes of two
 * sides end at other heights on the edge between them, and sides that only
 * met there let single pixels of what is behind the can through.
 */
const LAP = 0.0001;
/** Where the closed can's lip starts: everything over the seam. */
const CAN_FOOT = 0.0145;
/** How far the open can stands higher, and how far it turns out of its seat before it rises, in radians: an eighth of a turn. */
const RAISED = 0.07;
const TWIST = Math.PI / 4;
/** A stripe's height. Four of them climb once round, so red meets red and white meets white. */
const STRIPE = 0.0138;
/** The uppermost stripe's top on the middle of the front. */
const STRIPE_TOP = 0.083;
/** How many stripes there are, the first and the last red. */
const STRIPES = 5;
/** The printed wall's ends, hidden inside the lip and the shoulder's rim. */
const WALL_LOW = CAN_FOOT + 0.0027;
const WALL_HIGH = 0.149;
/** The red flag's bottom and top: it hangs from the rim, its top just behind the rim's widest part. */
const FLAG = [0.131, 0.147] as const;

/**
 * The width and height of a pixel of the wordmark: its letters are tall and
 * narrow, as the original's are. The word goes about 100 degrees round: wider,
 * its last letter is seen from the side and reads as a slash, and narrower,
 * strokes get lost from a metre away.
 */
export const BRAND = { px: 0.0013, tall: 0.0036 } as const;

/** Where on the wall texture a quad of the print starts: clear of the texture's lines, which run at 0. */
const CLEAR = 0.2;
/** The frame the round parts of a can in `from` are built in, so their texture's line is at the back, on the print's seam. */
const backOf = (from: Frame): Frame => yawed(from, 0, 0, Math.PI);

/** The frame of the side of a can in `from` whose middle is `angle` round from the front, rising by `slope` along it. */
function slanted(from: Frame, angle: number, slope: number): Frame {
  const f = yawed(from, 0, 0, -angle);
  return { ...f, along: [f.along[0], slope, f.along[2]] };
}

/**
 * The wordmark round the front of the can in `from`, in the middle of its
 * field. It is set as on the print laid flat, and cut where two sides meet,
 * so the letters bend with the can.
 */
function canWord(kitAt: KitAt, s: Surfaces, from: Frame): void {
  const rows = CAN_WORDMARK;
  const letters = s.tinted(CAN.letters);
  const { px, tall } = BRAND;
  const face = WALL_FACE + MARK_PROUD;
  const side = 2 * face * Math.tan(Math.PI / SIDES);
  const left = -((rows[0]?.length ?? 0) * px) / 2;
  const top = (CAN.field[0] + CAN.field[1] + rows.length * tall) / 2;
  const runs = pixelRuns(rows);
  const same = (p: PixelRun, row: number) =>
    runs.some((q) => q.row === row && q.col === p.col && q.len === p.len);
  for (const run of runs) {
    const { col, row, len } = run;
    // Equal runs one over the other are one quad, from the uppermost down.
    if (same(run, row - 1)) continue;
    let end = row + 1;
    while (same(run, end)) end++;
    const a0 = left + col * px;
    const a1 = a0 + len * px;
    for (let i = Math.floor(a0 / side); i * side < a1 - 1e-6; i++) {
      const [low, high] = [
        Math.max(a0, i * side),
        Math.min(a1, (i + 1) * side),
      ];
      if (high - low < 1e-6) continue;
      const mid = (i + 0.5) * side;
      kitAt(slanted(from, ((i + 0.5) * 2 * Math.PI) / SIDES, 0)).panel(
        low - mid,
        high - mid,
        face,
        top - end * tall,
        top - row * tall,
        letters,
      );
    }
  }
}

/** The can from its lip up, its print and all, in the frame `from`: what moves as it opens. */
export function canShell(kitAt: KitAt, s: Surfaces, from: Frame): void {
  const k = kitAt(backOf(from));
  const [navy, red, white] = [CAN.navy, CAN.red, CAN.white].map((c) =>
    s.tinted(c),
  ) as [Surface, Surface, Surface];
  const step = (2 * Math.PI) / SIDES;
  const slope = (4 * STRIPE) / SIDES / (2 * WALL_HALF);
  for (let i = 0; i < SIDES; i++) {
    // From the seam at the back round the front to the seam again.
    const angle = (i + 0.5) * step - Math.PI;
    const wall = kitAt(slanted(from, angle, slope));
    const first = STRIPE_TOP + (4 * STRIPE * angle) / (2 * Math.PI);
    const band = (h0: number, h1: number, ink: Surface) => {
      const low = Math.max(h0, WALL_LOW);
      if (h1 - low < 1e-6) return;
      wall.panel(
        -WALL_HALF - LAP,
        WALL_HALF + LAP,
        WALL_FACE,
        low,
        h1,
        ink,
        2 * WALL_HALF,
        h1 - low,
        CLEAR,
        CLEAR,
      );
    };
    band(first, WALL_HIGH, navy);
    for (let j = 0; j < STRIPES; j++)
      band(
        first - (j + 1) * STRIPE,
        first - j * STRIPE,
        j % 2 === 0 ? red : white,
      );
    band(WALL_LOW, first - STRIPES * STRIPE, navy);
    // The red flag over the wordmark's field, on the four front sides.
    if (Math.abs(angle) < 2 * step) {
      // Wider than a side by its lift, so its four quads meet.
      const face = WALL_FACE + MARK_PROUD;
      const half = face * Math.tan(step / 2);
      kitAt(slanted(from, angle, 0)).panel(
        -half,
        half,
        face,
        FLAG[0],
        FLAG[1],
        red,
        2 * half,
        FLAG[1] - FLAG[0],
        CLEAR,
        CLEAR,
      );
    }
  }
  canWord(kitAt, s, from);
  const turned = (
    profile: readonly (readonly [number, number])[],
    sides: number,
    ink: Rgb,
  ) => k.lathe(0, 0, profile, sides, s.tinted(ink));
  turned(
    [
      [0.0335, CAN_FOOT],
      [0.0335, CAN_FOOT + 0.0045],
      [0.0312, CAN_FOOT + 0.0055],
    ],
    SIDES,
    CAN.lip,
  );
  turned(
    [
      [0.0312, 0.1455],
      [0.035, 0.147],
      [0.035, 0.151],
      [0.03, 0.1535],
      [0.0265, 0.1625],
      [0.016, 0.1685],
    ],
    SIDES,
    CAN.shoulder,
  );
  turned(
    [
      [0.0168, 0.1665],
      [0.0168, 0.1745],
      [0.0135, 0.1755],
      [0.0125, 0.188],
      [0, 0.19],
    ],
    12,
    CAN.nozzle,
  );
  k.box(-0.004, 0.004, -0.0205, -0.01, 0.1795, 0.1855, s.tinted(CAN.nozzle));
}

/** The rack in the opened can: the base's top, the discs' bottoms and their thickness. */
const BASE_TOP = 0.026;
const DISCS: readonly number[] = [0.0435, 0.0585];
const DISC = 0.0025;
/** The discs' radius: a vial's outer half stands out of them, so it is seen whole from its cap to its tip. */
const DISC_R = 0.0265;
/** The vials: how many, their ring's radius and their sides. */
const VIALS = 10;
const VIAL_RING = 0.0245;
const VIAL_SIDES = 5;
/** The base's radius: a little inside the shell, which slides over it. */
const BASE_R = 0.0315;

/** What stands round the column between the foot and the raised can, in the frame `from`. */
function rack(kitAt: KitAt, s: Surfaces, from: Frame): void {
  const k = kitAt(backOf(from));
  // The seal lies over the seam, behind the shut can's lip: the rising can
  // uncovers it, where a seal in the seam would be there from one frame to
  // the next.
  k.lathe(
    0,
    0,
    [
      [0.0319, CAN_FOOT],
      [BASE_R, 0.0168],
    ],
    SIDES,
    s.tinted(CAN.ring),
  );
  k.lathe(
    0,
    0,
    [
      [BASE_R, 0.0166],
      [BASE_R, 0.025],
      [BASE_R - 0.0012, BASE_TOP],
      [0, BASE_TOP],
    ],
    SIDES,
    s.tinted(CAN.base),
  );
  for (let i = 0; i < SIDES; i++)
    kitAt(slanted(from, ((i + 0.5) * 2 * Math.PI) / SIDES, 0)).panel(
      -0.0022,
      0.0022,
      BASE_R * Math.cos(Math.PI / SIDES) + MARK_PROUD / 2,
      0.0172,
      0.0238,
      s.tinted(CAN.flute),
      0.0044,
      0.0066,
      CLEAR,
      CLEAR,
    );
  for (const h of DISCS)
    k.lathe(
      0,
      0,
      [
        [DISC_R, h],
        [DISC_R, h + DISC],
        [0, h + DISC],
      ],
      12,
      s.tinted(CAN.disc),
    );
  const [lower = 0, upper = 0] = DISCS;
  for (let i = 0; i < VIALS; i++) {
    // Half a step off, so two vials flank the middle of the front.
    const t = ((i + 0.5) * 2 * Math.PI) / VIALS;
    const vial = (profile: readonly (readonly [number, number])[], ink: Rgb) =>
      k.lathe(
        VIAL_RING * Math.sin(t),
        VIAL_RING * Math.cos(t),
        profile,
        VIAL_SIDES,
        s.tinted(ink),
      );
    // The tip stands in the base, the cap sits in the upper disc.
    vial(
      [
        [0, BASE_TOP - 0.0008],
        [0.0048, 0.037],
        [0.0048, lower + DISC / 2],
      ],
      CAN.liquid,
    );
    vial(
      [
        [0.0048, lower + DISC / 2],
        [0.0048, upper + DISC / 2],
      ],
      CAN.label,
    );
    vial(
      [
        [0.0058, upper + DISC / 2],
        [0.0058, 0.07],
        [0.0038, 0.0706],
      ],
      CAN.vialCap,
    );
    vial(
      [
        [0.0038, 0.0706],
        [0, 0.0708],
      ],
      CAN.vialTop,
    );
  }
}

/** What never moves: the foot, the seam over it, and the column that runs up into the open can's bottom. */
function canFoot(k: Kit, s: Surfaces): void {
  k.lathe(
    0,
    0,
    [
      [0.034, 0],
      [0.034, 0.0105],
      [0.0325, 0.012],
    ],
    SIDES,
    s.tinted(CAN.foot),
  );
  // It leans in over the foot's rim, so it closes the foot's top too.
  k.lathe(
    0,
    0,
    [
      [0.0325, 0.012],
      [0.0312, CAN_FOOT],
    ],
    SIDES,
    s.tinted(CAN.seam),
  );
  k.cylinder(
    0,
    0,
    0.012,
    CAN_FOOT + RAISED + 0.001,
    0.01,
    10,
    s.tinted(CAN.column),
    false,
  );
}

/** The foam can, whole while `movers` are built in place: open, as high as its size says. */
const foamCan: CurioRecipe = ({ kitAt, s, movers }) => {
  canFoot(kitAt(backOf(ORIGIN)), s);
  if (!movers) return;
  canShell(kitAt, s, { ...ORIGIN, origin: [0, RAISED, 0] });
  rack(kitAt, s, ORIGIN);
};

/** Slow at both ends, 0 to 1. */
const eased = (x: number): number => {
  const t = Math.min(1, Math.max(0, x));
  return t * t * (3 - 2 * t);
};

/**
 * Where a can's shell and its inside are drawn when it is `open` (0 shut, 1
 * open, even in time): the shell turns first, and turns back as it rises, so
 * its front is the front at both ends. The inside is there while the shell is
 * off the foot. Shutting runs the same way back.
 */
export function canPoses(open: number): {
  shell: MoverPose;
  inside: MoverPose | null;
} {
  const t = open * CAN_S;
  const rise = eased((t - CAN_TWIST_S) / (CAN_S - CAN_TWIST_S));
  const lift = RAISED * rise;
  return {
    shell: {
      ...REST_POSE,
      offset: [0, lift, 0],
      yaw: TWIST * eased(t / CAN_TWIST_S) * (1 - rise),
    },
    inside: lift > 0 ? REST_POSE : null,
  };
}

/** The pose key of what is inside the can at `index` in `room.curios`; its shell has the curio's own. */
export function insideKey(index: number): string {
  return `${poseKey("curios", index)}:inside`;
}

/**
 * The foam can at `index` in `room.curios` as two movers in world space, both
 * about its axis: its shell, built shut, and its inside, which its rest gain
 * of 0 keeps out of sight until a pose brings it out.
 */
export function canMovers(curio: Curio, index: number, look: Look): Mover[] {
  const at: [number, number, number] = [
    curio.x * CELL,
    curio.h,
    curio.y * CELL,
  ];
  const frame = placedFrame(ORIGIN, curio.turn, at);
  const mover = (
    key: string,
    rest: number,
    build: (kitAt: KitAt, s: Surfaces, from: Frame) => void,
  ): Mover => {
    const b = createBuilder();
    build((f) => createKit(b, f), surfaces(look), frame);
    return propMover(key, b.build(), at, { rest });
  };
  return [
    mover(poseKey("curios", index), 1, canShell),
    mover(insideKey(index), 0, rack),
  ];
}

/** This file's recipes. */
export const VAULT_RECIPES = {
  "chip-flask": chipFlask,
  "foam-can": foamCan,
} satisfies Record<Extract<CurioKind, "chip-flask" | "foam-can">, CurioRecipe>;
