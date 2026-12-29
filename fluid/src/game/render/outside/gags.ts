/**
 * The views that are jokes: a wall, the player, a sky made of paint, a
 * garden, and nothing at all with a card in it.
 */

import { createRng, seedFor } from "../../core/seed";
import { textRows } from "../models/heroes/pixels";
import { MARKS } from "../models/marks";
import {
  MID,
  SIDE,
  arc,
  bands,
  fill,
  line,
  oval,
  poly,
  rect,
  type Ctx,
} from "./brush";

/** A brick wall, right behind the hatch. */
export function brickWall(ctx: Ctx): void {
  fill(ctx, "#8d8378");
  const rng = createRng(seedFor("outside", "bricks"));
  const [w, h] = [26, 11];
  for (let row = 0; row * (h + 2) < SIDE; row++)
    for (let col = -1; col * (w + 2) < SIDE; col++) {
      const x = col * (w + 2) + (row % 2) * ((w + 2) / 2);
      const y = row * (h + 2) - 1;
      const colour = ["#a4442e", "#93402c", "#b04e34", "#843626"][
        Math.floor(rng.next() * 4)
      ]!;
      rect(ctx, colour, x, y, w, h);
      rect(ctx, "#c4694c", x, y, w, 1);
      rect(ctx, "#5e2418", x, y + h - 1.5, w, 1.5);
      if (rng.next() < 0.4)
        rect(
          ctx,
          "#6e2c1e",
          x + 3 + rng.next() * 16,
          y + 3 + rng.next() * 4,
          2,
          1.5,
        );
    }
}

/** A silver mirror, and somebody dark in it who looks back. */
export function mirror(ctx: Ctx): void {
  bands(
    ctx,
    [
      "#8f9ca8",
      "#a4b0ba",
      "#b9c4cc",
      "#c8d2d8",
      "#bac5cd",
      "#a8b4be",
      "#96a3ae",
    ],
    0,
    SIDE,
  );
  // The room behind the figure, back to front.
  poly(ctx, "#7c8994", 34, 34, 94, 34, 94, 96, 34, 96);
  rect(ctx, "#dfe8ec", 52, 38, 24, 5);
  poly(ctx, "#87949f", 0, SIDE, 34, 96, 94, 96, SIDE, SIDE);
  // The figure: head, neck, shoulders, arms.
  const dark = "#14181e";
  poly(
    ctx,
    dark,
    22,
    SIDE,
    25,
    92,
    34,
    80,
    53,
    73,
    75,
    73,
    94,
    80,
    103,
    92,
    106,
    SIDE,
  );
  rect(ctx, dark, 56, 60, 16, 16);
  oval(ctx, dark, MID, 47, 14.5, 18);
  arc(ctx, "#39434e", MID, 47, 14.5, 18, 1.6, -1.2, 1);
  line(ctx, "#39434e", 76, 73.8, 94, 80.6, 1.4);
  oval(ctx, "#8fa0ac", 58.5, 46, 1.8, 1.2);
  oval(ctx, "#8fa0ac", 69.5, 46, 1.8, 1.2);
  // Streaks of light across the glass, and its polished edge.
  ctx.globalAlpha = 0.28;
  poly(ctx, "#fff", 8, 70, 74, 4, 88, 4, 8, 84);
  poly(ctx, "#fff", 8, 92, 96, 4, 101, 4, 8, 97);
  ctx.globalAlpha = 1;
  arc(ctx, "#5c6874", MID, MID, 64, 64, 3);
  arc(ctx, "#f0f5f8", MID, MID, 61, 61, 2);
}

/** A sky that is a painted wall, with steps up to a door in it. */
export function paintedSky(ctx: Ctx): void {
  bands(ctx, ["#5aa2dc", "#6cb0e4", "#80bdea", "#96caee", "#acd6f2"], 0, 90);
  const cloud = (x: number, y: number, k: number) => {
    for (const [dx, dy, r] of [
      [-12, 2, 7],
      [-3, -3, 9],
      [8, -1, 8],
      [16, 3, 5],
    ] as const)
      oval(ctx, "#d4e6f2", x + dx * k, y + (dy + 1.6) * k, r * k);
    for (const [dx, dy, r] of [
      [-12, 1, 6],
      [-3, -4, 8],
      [8, -2, 7],
      [16, 2, 4],
    ] as const)
      oval(ctx, "#fff", x + dx * k, y + dy * k, r * k);
  };
  cloud(30, 34, 0.95);
  cloud(100, 26, 0.8);
  cloud(20, 68, 0.6);
  cloud(112, 60, 0.7);
  // The seams of the boards run straight through the clouds.
  for (const x of [26, 100]) rect(ctx, "#4c86b4", x, 0, 1, 90);
  rect(ctx, "#4c86b4", 0, 47, SIDE, 1);
  // The sea ends at the wall.
  bands(ctx, ["#2a6a94", "#2f78a4", "#24608a"], 90, SIDE);
  for (const [x, y] of [
    [14, 98],
    [96, 101],
    [20, 112],
    [92, 118],
  ] as const)
    rect(ctx, "#8cc4dc", x, y, 14, 1);
  // The door stands open on the dark, its shadow on the paint.
  rect(ctx, "#4c86b4", 54, 41, 27, 41);
  rect(ctx, "#e8eef0", 51, 38, 26, 42);
  rect(ctx, "#06080c", 53, 40, 22, 40);
  poly(ctx, "#9ac8e8", 53, 40, 45, 43, 45, 84, 53, 80);
  poly(ctx, "#7aaed4", 53, 40, 45, 43, 45, 44.5, 53, 41.5);
  oval(ctx, "#40505c", 46.6, 63, 1.1);
  for (let i = 0; i < 6; i++) {
    const y = 80 + i * 7;
    const w = 26 + i * 6;
    rect(ctx, "#f2f6f8", MID - w / 2, y, w, 3.4);
    rect(ctx, "#9aacb8", MID - w / 2, y + 3.4, w, 3.6);
  }
}

/** The garden gnome, row by row: hat, face, beard, coat, belt, boots. */
const GNOME: readonly string[] = [
  "......r......",
  ".....rrr.....",
  ".....rrr.....",
  "....rrrrr....",
  "....rrrrd....",
  "...rrrrrrd...",
  "...rrrrrrd...",
  "..rrrrrrrdd..",
  "..ffffffff...",
  "..fkffffkf...",
  "..fffnnfff...",
  "..wwwnnwww...",
  ".wwwwwwwwww..",
  ".bwwwwwwwwb..",
  "bbbwwwwwwbbb.",
  "bbbbwwwwbbbb.",
  "ffbbbwwbbbff.",
  "ffbyyyyyybff.",
  "..bbbbbbbb...",
  "..bbbbbbbb...",
  "..ggg..ggg...",
  ".gggg..gggg..",
];

const GNOME_COLOURS: Readonly<Record<string, string>> = {
  r: "#e0301e",
  d: "#a81c10",
  f: "#f2b48c",
  k: "#1c1410",
  n: "#e0805c",
  w: "#fbfbf6",
  b: "#2c5cc0",
  y: "#e8c040",
  g: "#4a3020",
};

/** A sunny garden with a fence, flowers and a gnome. */
export function garden(ctx: Ctx, t: number): void {
  bands(ctx, ["#58b4f0", "#74c4f4", "#94d4f8", "#b4e2fa"], 0, 70);
  oval(ctx, "#ffe98a", 97, 28, 13);
  oval(ctx, "#fff6c4", 97, 28, 9.5);
  for (const [x, y, r] of [
    [24, 30, 8],
    [35, 27, 10],
    [47, 31, 7],
  ] as const)
    oval(ctx, "#fff", x, y, r, r * 0.8);
  oval(ctx, "#4a9a3e", 20, 74, 40, 16);
  oval(ctx, "#5aac48", 112, 76, 42, 18);
  // The fence, then the lawn in strips.
  for (let i = 0; i < 13; i++) {
    const x = i * 10 + 1;
    poly(ctx, "#fff", x, 80, x, 60, x + 3.5, 55, x + 7, 60, x + 7, 80);
    rect(ctx, "#c8d4dc", x + 5.6, 60, 1.4, 20);
  }
  rect(ctx, "#eaf0f2", 0, 64, SIDE, 3);
  rect(ctx, "#eaf0f2", 0, 73, SIDE, 3);
  bands(ctx, ["#5cbc3c", "#52ae36", "#5cbc3c", "#4aa030", "#56b038"], 78, SIDE);
  for (const [i, [x, y, c]] of (
    [
      [18, 96, "#ff5a8a"],
      [28, 106, "#ffd83c"],
      [36, 94, "#fff"],
      [92, 98, "#ff5a8a"],
      [101, 90, "#c06aff"],
      [88, 112, "#ffd83c"],
      [44, 114, "#c06aff"],
      [80, 88, "#fff"],
    ] as const
  ).entries()) {
    const sway = Math.sin(t * 1.4 + i);
    line(ctx, "#2c7a24", x, y + 9, x + sway, y, 1.4);
    for (let k = 0; k < 5; k++) {
      const a = (k * 2 * Math.PI) / 5;
      oval(ctx, c, x + sway + 2.6 * Math.cos(a), y + 2.6 * Math.sin(a), 2);
    }
    oval(ctx, "#ff9a1c", x + sway, y, 1.5);
  }
  oval(ctx, "#3a8026", 65, 112, 19, 4);
  const px = 3;
  GNOME.forEach((row, j) =>
    [...row].forEach((ch, i) => {
      const colour = GNOME_COLOURS[ch];
      if (colour !== undefined)
        rect(ctx, colour, 45 + i * px, 49 + j * px, px, px);
    }),
  );
}

/** Nothing at all, and in it a small card that asks. */
export function theEnd(ctx: Ctx, t: number): void {
  fill(ctx, "#08070c");
  [58, 46, 34].forEach((r, i) =>
    oval(ctx, ["#0c0b13", "#11101b", "#171624"][i]!, MID, MID, r),
  );
  const rows = textRows(MARKS.endCard);
  const w = rows[0]?.length ?? 0;
  const px = 3;
  const y = MID + Math.round(2 * Math.sin(t * 0.8));
  rect(ctx, "#000", MID - 55, y - 14, 114, 34);
  rect(ctx, "#f4efe0", MID - 57, y - 17, 114, 34);
  rect(ctx, "#a89c80", MID - 55, y - 15, 110, 30);
  rect(ctx, "#f4efe0", MID - 54, y - 14, 108, 28);
  rows.forEach((row, j) =>
    [...row].forEach((ch, i) => {
      if (ch === "#")
        rect(
          ctx,
          "#1c1824",
          MID - (w * px) / 2 + i * px,
          y - (rows.length * px) / 2 + j * px,
          px,
          px,
        );
    }),
  );
}
