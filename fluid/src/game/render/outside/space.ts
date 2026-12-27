/**
 * The views into space: ships and places far away, each drawn from simple
 * shapes over a field of stars. Every picture is a function of the time
 * since the hatch was opened and nothing else.
 *
 * The light dome's lamps follow the five-note call: `litLamp` reads the
 * timing the call is played with (`audio/signature.ts`), so the lamp of a
 * note lights when that note starts. It goes round every `DOME_PERIOD_S`,
 * for the eye alone after the first time.
 */

import {
  CALL_GAP_S,
  CALL_LAST_S,
  CALL_NOTE_S,
  FIVE_TONES,
} from "../../audio/signature";
import { createRng, seedFor } from "../../core/seed";
import {
  MID,
  SIDE,
  arc,
  fill,
  line,
  oval,
  poly,
  rect,
  round,
  starfield,
  type Ctx,
} from "./brush";

/** How long the cube comes closer, in seconds; then it holds. */
const APPROACH_S = 60;

/** A cube ship, all dark plates and green light, slowly coming closer. */
export function cubeShip(ctx: Ctx, t: number): void {
  starfield(ctx, "cube");
  const side = 13 + 27 * Math.min(1, t / APPROACH_S);
  // The cube seen from a corner: the edges run right, left and up.
  const [x, y] = [MID, MID - 2];
  const right = [side * 0.92, -side * 0.42] as const;
  const left = [-side * 0.92, -side * 0.42] as const;
  const up = [0, -side * 1.05] as const;
  const [ox, oy] = [x, y + side * 0.95];
  oval(ctx, "#04160c", x, y, side * 1.5);
  oval(ctx, "#062414", x, y, side * 1.25);
  const rng = createRng(seedFor("outside", "cube", "plates"));
  const face = (
    a: readonly [number, number],
    b: readonly [number, number],
    from: readonly [number, number],
    plates: readonly string[],
    light: string,
  ) => {
    const at = (u: number, v: number) => [
      from[0] + a[0] * u + b[0] * v,
      from[1] + a[1] * u + b[1] * v,
    ];
    const quad = (c: string, u0: number, v0: number, u1: number, v1: number) =>
      poly(ctx, c, ...at(u0, v0), ...at(u1, v0), ...at(u1, v1), ...at(u0, v1));
    quad(light, 0, 0, 1, 1);
    const n = 6;
    for (let i = 0; i < n; i++)
      for (let j = 0; j < n; j++) {
        const lit = rng.next() < 0.14;
        const plate = plates[Math.floor(rng.next() * plates.length)]!;
        const [u, v, m] = [i / n, j / n, 0.16 / n];
        quad(
          lit ? "#7dffa0" : plate,
          u + m,
          v + m,
          u + 1 / n - m,
          v + 1 / n - m,
        );
      }
  };
  const base = [ox, oy] as const;
  face(left, up, base, ["#26302a", "#1c2420", "#303c34"], "#1f9a4c");
  face(right, up, base, ["#121814", "#0c100e", "#1a221d"], "#15713a");
  face(
    right,
    left,
    [ox + up[0], oy + up[1]],
    ["#465048", "#38423c", "#525e56"],
    "#2fc665",
  );
}

/** A saucer on a neck over a long body with two nacelles, flying past. */
export function saucerShip(ctx: Ctx, t: number): void {
  starfield(ctx, "saucer");
  ctx.save();
  ctx.translate(-48 + 224 * round(t, 20), 70 - 12 * round(t, 20));
  // The far nacelle, its strut, the body, the neck and the saucer.
  rect(ctx, "#6d747c", -42, -17, 34, 4);
  poly(ctx, "#7d858d", -24, -13, -19, -13, -8, 6, -14, 6);
  poly(ctx, "#a3abb3", -28, 4, 6, 2, 12, 6, 12, 11, 4, 14, -18, 12);
  poly(ctx, "#7e868e", -28, 8, 12, 9, 4, 14, -18, 12);
  oval(ctx, "#4fb4ff", 12, 8, 2.5, 3.5);
  poly(ctx, "#8f979f", -4, 4, 8, 3, 20, -9, 10, -9);
  oval(ctx, "#828a92", 26, -9, 27, 5);
  oval(ctx, "#cdd4da", 26, -11, 27, 4.5);
  oval(ctx, "#e4e9ed", 26, -14, 10, 3);
  oval(ctx, "#fff", 26, -16, 3.5, 1.5);
  for (let i = -3; i <= 3; i++) rect(ctx, "#ffe9a0", 25 + i * 7, -8, 2, 1);
  // The near nacelle on its strut.
  poly(ctx, "#949ca4", -30, -16, -24, -16, -12, 8, -18, 8);
  rect(ctx, "#b9c1c8", -46, -22, 42, 6);
  rect(ctx, "#8b939b", -46, -18, 42, 2);
  rect(ctx, "#59b7ff", -40, -20, 28, 1.5);
  oval(ctx, "#ff5a3c", -4, -19, 3.5, 3);
  ctx.restore();
}

/** A black hole, its glowing ring bent up and over it by its own pull. */
export function blackHole(ctx: Ctx, t: number): void {
  starfield(ctx, "hole", 90);
  const glow = ["#2a0d02", "#6e2a06", "#c25a10", "#ff9a34", "#ffd48a"];
  // The far side of the ring, seen over and under the hole.
  glow.forEach((c, i) => arc(ctx, c, MID, MID, 40 - i * 3.4, 38 - i * 3.4, 6));
  oval(ctx, "#000", MID, MID, 23);
  arc(ctx, "#fff0cc", MID, MID, 24.5, 24.5, 1.5);
  // The near side, a flat band across the front.
  glow.forEach((c, i) =>
    oval(ctx, c, MID, MID + 4, 63 - i * 6, 8.5 - i * 1.7, -0.06),
  );
  // Brighter knots go round with it, behind the hole and in front of it.
  for (let i = 0; i < 7; i++) {
    const a = 2 * Math.PI * (i / 7 + round(t, 24));
    if (Math.sin(a) < 0) continue;
    const r = 34 + (i % 3) * 8;
    oval(
      ctx,
      "#fffbe8",
      MID + r * Math.cos(a),
      MID + 4 + 4 * Math.sin(a),
      5,
      1,
    );
  }
}

/** The underside of a wedge ship, sliding away overhead, engines last. */
export function wedgeShip(ctx: Ctx, t: number): void {
  starfield(ctx, "wedge");
  // A flat ceiling `z` ahead of the eye, seen with the horizon low.
  const horizon = 96;
  const at = (x: number, z: number) => [MID + (x * 60) / z, horizon - 60 / z];
  const stern = -7 + 12 * round(t, 30);
  const nose = stern + 7.5;
  const near = 0.55;
  const wide = (z: number) => 1.5 * Math.max(0, (nose - z) / 7.5);
  const from = Math.max(near, stern);
  if (nose <= near) return;
  const slice = (c: string, z0: number, z1: number, k: number) => {
    const [a, b] = [Math.max(from, z0), Math.min(nose, z1)];
    if (b <= a) return;
    const w0 = wide(a) * k;
    const w1 = wide(b) * k;
    poly(ctx, c, ...at(-w0, a), ...at(w0, a), ...at(w1, b), ...at(-w1, b));
  };
  slice("#8b9199", from, nose, 1);
  slice("#7b8189", from, nose, 0.88);
  // Plates across the hull, and a darker keel with its bays.
  for (let i = 0; i < 15; i++)
    slice(
      i % 2 === 0 ? "#737981" : "#7f858d",
      stern + i * 0.5,
      stern + i * 0.5 + 0.5,
      0.8,
    );
  slice("#5f656d", stern + 0.4, nose - 1.6, 0.26);
  slice("#24282e", stern + 2.2, stern + 3.3, 0.18);
  slice("#e8edf2", stern + 2.5, stern + 2.6, 0.18);
  slice("#24282e", stern + 4.2, stern + 4.8, 0.16);
  if (stern <= near) return;
  // The stern wall under the tower, with three engines burning.
  const [x0, y0] = at(-1.5, stern) as [number, number];
  const [x1] = at(1.5, stern) as [number, number];
  const w = x1 - x0;
  poly(
    ctx,
    "#4c5259",
    x0,
    y0,
    x1,
    y0,
    x1 - w * 0.16,
    y0 - w * 0.13,
    x0 + w * 0.16,
    y0 - w * 0.13,
  );
  rect(ctx, "#656b73", MID - w * 0.09, y0 - w * 0.27, w * 0.18, w * 0.15);
  rect(ctx, "#767c84", MID - w * 0.17, y0 - w * 0.31, w * 0.34, w * 0.07);
  for (const k of [-0.24, 0, 0.24]) {
    oval(ctx, "#2f7fd6", MID + w * k, y0 - w * 0.065, w * 0.075, w * 0.055);
    oval(ctx, "#cfeaff", MID + w * k, y0 - w * 0.065, w * 0.045, w * 0.033);
  }
}

/** A tall black slab before a banded giant, three moons in a line above. */
export function slabGiant(ctx: Ctx, t: number): void {
  starfield(ctx, "slab");
  const [gx, gy, r] = [62, 112, 58];
  oval(ctx, "#3a2414", gx, gy, r + 1.5);
  const belts = [
    "#d9b68a",
    "#b67a4c",
    "#ecd6b0",
    "#a05c38",
    "#e2bd90",
    "#c28a5a",
    "#f0dcb8",
    "#9a5a3a",
    "#d8ae80",
    "#b98050",
  ];
  belts.forEach((c, i) => {
    // Each belt is a stripe as wide as the giant is at its height.
    const y0 = gy - r + (i * r) / 8 + 1;
    const n = 7;
    for (let k = 0; k < n; k++) {
      const y = y0 + (k * r) / 8 / n;
      const half = Math.sqrt(Math.max(0, r * r - (y - gy) ** 2));
      rect(ctx, c, gx - half, y, 2 * half, r / 8 / n + 0.6);
    }
  });
  const spot = 24 + 60 * round(t, 80);
  oval(ctx, "#8e3f24", spot, 91, 8, 3.6);
  oval(ctx, "#c4694a", spot, 91, 5, 2);
  // The moons stand in one line over the slab.
  oval(ctx, "#cfc8bc", MID, 34, 5.5);
  oval(ctx, "#9c958a", MID + 1.5, 35, 3);
  oval(ctx, "#e6d7a8", MID, 20, 3.8);
  oval(ctx, "#b8c4cc", MID, 9.5, 2.6);
  const tilt = Math.sin(t / 6) * 1.5;
  poly(
    ctx,
    "#8d97a8",
    53.5,
    47 + tilt,
    75.5,
    47 - tilt,
    75.5,
    97 - tilt,
    53.5,
    97 + tilt,
  );
  poly(
    ctx,
    "#000",
    54.5,
    48 + tilt,
    74.5,
    48 - tilt,
    74.5,
    96 - tilt,
    54.5,
    96 + tilt,
  );
}

/** A white station of two wheels on one hub, turning over a blue world. */
export function wheelStation(ctx: Ctx, t: number): void {
  starfield(ctx, "wheel");
  oval(ctx, "#0f3f7c", 30, 178, 82);
  oval(ctx, "#2f78c0", 30, 180, 82);
  oval(ctx, "#e4f0f8", 52, 112, 13, 2.5, 0.3);
  oval(ctx, "#cfe2f0", 22, 108, 10, 2, -0.1);
  const a0 = 2 * Math.PI * round(t, 40);
  const wheel = (x: number, y: number, light: string, dark: string) => {
    const [rx, ry] = [38, 43];
    const on = (r: number, a: number) =>
      [x + rx * r * Math.cos(a), y + ry * r * Math.sin(a)] as const;
    arc(ctx, dark, x + 3, y + 1, rx, ry, 9);
    for (let i = 0; i < 4; i++) {
      const [sx, sy] = on(0.85, a0 + (i * Math.PI) / 2);
      line(ctx, dark, x + 1.5, y + 1, sx + 1.5, sy + 1, 6);
      line(ctx, light, x, y, sx, sy, 4);
    }
    arc(ctx, light, x, y, rx, ry, 8);
    for (let i = 0; i < 28; i++) {
      const a = a0 + (i * Math.PI) / 14;
      const [px, py] = on(0.9, a);
      // A window, and every seventh time a gap between two sections.
      if (i % 7 === 3) line(ctx, dark, ...on(0.8, a), ...on(1, a), 1.6);
      else rect(ctx, "#3a4656", px - 1, py - 1, 2, 2);
    }
  };
  wheel(76, 54, "#aab2ba", "#646c76");
  poly(ctx, "#8a929c", 54, 52, 76, 46, 76, 58, 54, 66);
  wheel(54, 58, "#f4f7fa", "#8f98a2");
  oval(ctx, "#dfe5ea", 54, 58, 9, 10);
  oval(ctx, "#59626e", 54, 58, 6, 7);
  rect(ctx, "#ffd36a", 50, 57, 8, 2.5);
}

/** A world shaped like a ring, a thin bright band right round its sun. */
export function ringWorld(ctx: Ctx, t: number): void {
  starfield(ctx, "ring", 90);
  const turn = -0.42;
  ctx.save();
  ctx.translate(MID, MID);
  ctx.rotate(turn);
  // The far half, seen from inside: a thin arc with land and sea on it.
  arc(ctx, "#9fd4f4", 0, -4, 57, 21, 3.4, Math.PI, 2 * Math.PI);
  const start = round(t, 120) * 2 * Math.PI;
  for (let i = 0; i < 18; i++) {
    const a = (start + (i * Math.PI) / 9) % (2 * Math.PI);
    if (a < Math.PI + 0.02 || a > 2 * Math.PI - 0.24) continue;
    arc(
      ctx,
      i % 3 === 0 ? "#f4faff" : "#58a860",
      0,
      -4,
      56.4,
      20.6,
      2.2,
      a,
      a + 0.2,
    );
  }
  for (const [r, c] of [
    [15, "#3a2608"],
    [12, "#8a5a10"],
    [9.5, "#ffc23c"],
    [7, "#fff6cc"],
  ] as const)
    oval(ctx, c, 0, -2, r);
  // The near half shows its dark outer wall, with only its rim lit.
  ctx.fillStyle = "#4a5262";
  ctx.beginPath();
  ctx.ellipse(0, -4, 57, 21, 0, 0, Math.PI);
  ctx.ellipse(0, 3, 57, 24, 0, Math.PI, 0, true);
  ctx.fill();
  arc(ctx, "#d6f0ff", 0, -4, 57.5, 21.6, 1.6, 0, Math.PI);
  for (let i = 0; i < 20; i++) {
    const a = 0.12 + (i * (Math.PI - 0.24)) / 19;
    const [c, s] = [Math.cos(a), Math.sin(a)];
    line(ctx, "#343b48", 57 * c, -2 + 21 * s, 57 * c, 3 + 23 * s, 1);
  }
  ctx.restore();
}

/** How long the dome's lamps take to come round again, in seconds. */
export const DOME_PERIOD_S = 10;

/** The dome's lamps, one for each note of the call, in the call's order. */
export const LAMP_COLOURS = [
  "#ff4a3c",
  "#ff9c2a",
  "#ffe94a",
  "#4a8cff",
  "#c46aff",
];
const LAMP_REST = ["#4a1a16", "#4a3014", "#4a441a", "#1a2a4a", "#38204a"];

/** Which of the dome's lamps is lit `t` seconds after the call began. */
export function litLamp(t: number): number | null {
  const at = t % DOME_PERIOD_S;
  // A hair is added, so that a time counted in twelfths never falls short.
  const i = Math.min(
    FIVE_TONES.length - 1,
    Math.floor(at / (CALL_NOTE_S + CALL_GAP_S) + 1e-9),
  );
  const since = at - i * (CALL_NOTE_S + CALL_GAP_S);
  const length = i === FIVE_TONES.length - 1 ? CALL_LAST_S : CALL_NOTE_S;
  return since < length ? i : null;
}

/** A dark dome over a mountain, five coloured lamps answering the call. */
export function lightDome(ctx: Ctx, t: number): void {
  starfield(ctx, "dome", 60);
  const lit = litLamp(t);
  oval(ctx, "#171b28", MID, 52, 57, 40);
  oval(ctx, "#232838", MID, 50, 54, 36);
  oval(ctx, "#2e3448", MID, 44, 42, 26);
  oval(ctx, "#3b425a", MID, 38, 26, 15);
  // Small steady lights in rows round the dome.
  for (const [y, rx, n] of [
    [42, 38, 11],
    [30, 26, 8],
    [20, 14, 5],
  ] as const)
    for (let i = 0; i < n; i++) {
      const u = (2 * i) / (n - 1) - 1;
      rect(
        ctx,
        i % 2 === 0 ? "#ffe9b0" : "#9fc4ff",
        MID + rx * u - 0.8,
        y + 5 * (1 - u * u),
        1.6,
        1.6,
      );
    }
  oval(ctx, "#0a0c14", MID, 66, 58, 13);
  LAMP_COLOURS.forEach((colour, i) => {
    const x = MID + (i - 2) * 21;
    const y = 66 + 5 * (1 - ((i - 2) / 2) ** 2);
    if (i === lit) {
      // The lamp's light falls on the ground under it.
      ctx.globalAlpha = 0.3;
      poly(ctx, colour, x - 6, y, x + 6, y, x + 14, SIDE, x - 14, SIDE);
      ctx.globalAlpha = 1;
    }
    oval(ctx, i === lit ? colour : LAMP_REST[i]!, x, y, 8, 6);
    if (i === lit) oval(ctx, "#fff", x, y, 4, 2.6);
  });
  // The mountain with its flat top, and somebody small in front of it.
  poly(
    ctx,
    "#1b1a26",
    0,
    122,
    22,
    114,
    40,
    98,
    44,
    92,
    84,
    92,
    88,
    98,
    106,
    114,
    128,
    122,
    128,
    128,
    0,
    128,
  );
}

/** A whale and a bowl of flowers, both falling, high over a world. */
export function fallingWhale(ctx: Ctx, t: number): void {
  fill(ctx, "#0c1a3c");
  bandsOfAir(ctx);
  const fall = round(t, 14);
  ctx.save();
  ctx.translate(54, -34 + 200 * fall);
  ctx.rotate(0.35 + 0.2 * Math.sin(t));
  // The tail goes up behind, since it falls nose first.
  poly(ctx, "#5f7f9c", -18, -8, -40, -20, -42, -14, -20, 6);
  poly(ctx, "#5f7f9c", -36, -18, -54, -26, -50, -16, -40, -13);
  poly(ctx, "#4d6c88", -38, -17, -46, -36, -35, -30, -34, -18);
  oval(ctx, "#6d90ae", 2, 0, 29, 16);
  oval(ctx, "#e8eef2", 8, 7, 22, 8.5);
  oval(ctx, "#6d90ae", 2, -3, 28, 11.5);
  for (let i = 0; i < 5; i++)
    line(ctx, "#b4c2cc", 2 + i * 5, 10, 6 + i * 5, 13.5 - i * 0.8, 0.9);
  line(ctx, "#33495e", 14, 5, 30, 2, 1.2);
  oval(ctx, "#fff", 19, -1, 3.2);
  oval(ctx, "#101820", 20, -0.6, 1.6);
  poly(ctx, "#4d6c88", 0, 7, 12, 8, -4, 21);
  ctx.restore();
  // The bowl falls beside it, a little later.
  ctx.save();
  ctx.translate(94, -52 + 200 * fall);
  ctx.rotate(-0.3 + 0.35 * Math.sin(t * 0.8));
  for (const [x, y, c] of [
    [-6, -8, "#ff6ab0"],
    [0, -12, "#ffa0d0"],
    [6, -8, "#d85aff"],
    [2, -6, "#ff6ab0"],
  ] as const) {
    line(ctx, "#3f9a48", x * 0.5, 0, x, y, 1.4);
    oval(ctx, c, x, y, 4);
    oval(ctx, "#ffe860", x, y, 1.4);
  }
  poly(ctx, "#c9703c", -10, -2, 10, -2, 6, 9, -6, 9);
  rect(ctx, "#e08a50", -11, -4, 22, 3);
  ctx.restore();
}

/** Thin air over a round world, seen from very high. */
function bandsOfAir(ctx: Ctx): void {
  const rng = createRng(seedFor("outside", "whale"));
  for (let i = 0; i < 26; i++)
    rect(
      ctx,
      "#c8d4f0",
      Math.floor(rng.next() * SIDE),
      Math.floor(rng.next() * 60),
      1,
      1,
    );
  const [x, y] = [70, 208];
  for (const [r, c] of [
    [118, "#1c3c78"],
    [113, "#3468b0"],
    [109, "#7cb4e4"],
    [106, "#2f7fae"],
  ] as const)
    oval(ctx, c, x, y, r);
  oval(ctx, "#4f9a58", 40, 116, 17, 6, -0.3);
  oval(ctx, "#4f9a58", 88, 112, 22, 5, 0.15);
  oval(ctx, "#eef6fa", 62, 110, 15, 2.4, -0.05);
  oval(ctx, "#eef6fa", 100, 119, 14, 2.6, 0.3);
}
