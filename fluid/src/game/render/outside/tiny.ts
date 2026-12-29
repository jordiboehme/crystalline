/**
 * The views in which the station turns out to be something small: under a
 * magnifying glass, in a marble, in a snow globe, on a circuit board.
 */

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
  type Ctx,
} from "./brush";

/** A huge eye behind a magnifying glass, under the lamps of a lab. */
export function giantEye(ctx: Ctx, t: number): void {
  fill(ctx, "#b9cdc8");
  rect(ctx, "#a5bbb6", 0, 40, SIDE, 88);
  // Two long lamps on the ceiling, and a shelf with glassware.
  for (const x of [24, 72]) {
    rect(ctx, "#8ea39e", x - 2, 10, 36, 9);
    rect(ctx, "#f6fff8", x, 12, 32, 5);
  }
  rect(ctx, "#7d918c", 0, 108, SIDE, 20);
  // The glass's handle, its rim, and the face seen through it.
  poly(ctx, "#3a2a20", 94, 96, 101, 89, 128, 118, 120, 126);
  poly(ctx, "#6a4a34", 95, 95, 98, 92, 126, 121, 123, 124);
  oval(ctx, "#5b6468", MID, 62, 47);
  oval(ctx, "#cfd8da", MID, 62, 45);
  oval(ctx, "#6d767a", MID, 62, 42);
  oval(ctx, "#dba78a", MID, 62, 40);
  oval(ctx, "#c28c70", MID, 45, 34, 11);
  oval(ctx, "#5c3a28", MID, 27.5, 21, 3.5);
  // The lids, the white, and the iris looking about. A closed eye is skin
  // with one dark line where the lids meet.
  if (t % 7 > 6.7) {
    line(ctx, "#4a2c20", MID - 34, 64, MID, 67, 2);
    line(ctx, "#4a2c20", MID, 67, MID + 34, 64, 2);
  } else {
    oval(ctx, "#8e5c48", MID, 63, 36, 24);
    oval(ctx, "#f4f1ea", MID, 63, 34, 20);
    const x = MID + 7 * Math.sin(t * 0.7);
    oval(ctx, "#1c4a5c", x, 63, 17);
    oval(ctx, "#3f9ab0", x, 63, 15);
    for (let i = 0; i < 14; i++) {
      const a = (i * Math.PI) / 7;
      line(
        ctx,
        "#8fd4dc",
        x + 8 * Math.cos(a),
        63 + 8 * Math.sin(a),
        x + 14 * Math.cos(a),
        63 + 14 * Math.sin(a),
        1,
      );
    }
    oval(ctx, "#06090c", x, 63, 8);
    oval(ctx, "#fff", x - 5, 57, 3.4);
    oval(ctx, "#fff", x + 5, 68, 1.6);
    for (let i = -3; i <= 3; i++)
      line(
        ctx,
        "#4a2c20",
        MID + i * 9,
        43.5 + i * i * 0.9,
        MID + i * 11,
        37 + i * i * 1.1,
        1.6,
      );
  }
  arc(ctx, "#eef6f6", MID, 62, 38, 38, 2.5, 3.5, 4.2);
}

/** The station inside a glass marble, held up by a giant hand. */
export function marble(ctx: Ctx, t: number): void {
  fill(ctx, "#3d2f4e");
  rect(ctx, "#33273f", 0, 70, SIDE, 58);
  oval(ctx, "#54426a", 40, 30, 60, 34);
  const [skin, dark, nail] = ["#d99a78", "#a8684c", "#f2c6ac"];
  // The fingers reach up behind the marble from the palm under it.
  for (const deg of [-172, -138, -104, -70]) {
    const a = (deg * Math.PI) / 180;
    const [tx, ty] = [MID + 45 * Math.cos(a), 62 + 45 * Math.sin(a)];
    const [bx, by] = [MID - 6 + 26 * Math.cos(a), 92];
    line(ctx, dark, bx, by, tx, ty, 17);
    oval(ctx, dark, tx, ty, 8.5);
    line(ctx, skin, bx + 1, by, tx + 1, ty, 13);
    oval(ctx, skin, tx + 1, ty, 6.5);
  }
  oval(ctx, dark, MID, 116, 47, 38);
  oval(ctx, skin, MID - 2, 119, 43, 36);
  // The marble: deep space in a ball of glass, the station in its middle.
  const [x, y] = [MID, 62];
  oval(ctx, "#a8c8e8", x, y, 33);
  oval(ctx, "#070b1c", x, y, 31);
  const rng = createRng(seedFor("outside", "marble"));
  for (let i = 0; i < 26; i++) {
    const a = 2 * Math.PI * (rng.next() + round(t, 90));
    const r = 29 * Math.sqrt(rng.next());
    rect(ctx, "#cdd8f4", x + r * Math.cos(a), y + r * Math.sin(a), 1, 1);
  }
  poly(
    ctx,
    "#7d8794",
    x - 21,
    y + 1,
    x + 21,
    y - 5,
    x + 21,
    y + 1,
    x - 21,
    y + 7,
  );
  poly(
    ctx,
    "#c4ccd6",
    x - 21,
    y - 1,
    x + 21,
    y - 7,
    x + 21,
    y - 4,
    x - 21,
    y + 2,
  );
  rect(ctx, "#99a3b0", x - 6, y - 15, 12, 27);
  rect(ctx, "#d8dee6", x - 6, y - 15, 5, 27);
  oval(ctx, "#eef2f6", x, y - 15, 6, 2.4);
  for (const k of [-15, 15])
    rect(ctx, "#3a62a8", x + k - 4, y - 14 - k * 0.14, 8, 26);
  for (const k of [-15, 15])
    line(ctx, "#8fb4f0", x + k, y - 14 - k * 0.14, x + k, y + 12 - k * 0.14, 1);
  for (let i = 0; i < 4; i++) rect(ctx, "#ffe08a", x - 4, y - 10 + i * 6, 8, 2);
  // Light on the glass, then the thumb across its foot.
  arc(ctx, "#dff0ff", x, y, 28, 28, 3, 3.5, 4.4);
  oval(ctx, "#fff", x + 17, y + 17, 2.6);
  ctx.save();
  ctx.translate(80, 88);
  ctx.rotate(0.95);
  oval(ctx, dark, 0, 0, 20, 11.5);
  rect(ctx, dark, 0, -11.5, 80, 23);
  oval(ctx, skin, 1, 0, 18, 9.5);
  rect(ctx, skin, 1, -9.5, 80, 19);
  oval(ctx, nail, -7, 0, 7.6, 6);
  ctx.restore();
}

/** A snow globe on a desk, beside a home computer that runs a corridor. */
export function snowGlobe(ctx: Ctx, t: number): void {
  fill(ctx, "#5a4a3e");
  for (let i = 0; i < 9; i++) rect(ctx, "#66554a", i * 16, 0, 8, 88);
  rect(ctx, "#8a5c34", 0, 88, SIDE, 40);
  rect(ctx, "#a87444", 0, 88, SIDE, 3);
  rect(ctx, "#7a4e2a", 0, 106, SIDE, 1.5);
  // The screen on its case, a keyboard in front of it.
  poly(ctx, "#a59a80", 58, 30, 118, 30, 122, 34, 122, 86, 58, 86);
  rect(ctx, "#d8ceb2", 56, 30, 62, 56);
  rect(ctx, "#5e5646", 61, 35, 52, 42);
  rect(ctx, "#0c1020", 63, 37, 48, 38);
  // A corridor: floor, ceiling, two walls, and doors coming nearer.
  const [cx, cy] = [87, 56];
  poly(ctx, "#3a4a8a", 63, 37, 111, 37, cx + 5, cy - 4, cx - 5, cy - 4);
  poly(ctx, "#6a5030", 63, 75, 111, 75, cx + 5, cy + 4, cx - 5, cy + 4);
  poly(ctx, "#7a86a8", 63, 37, cx - 5, cy - 4, cx - 5, cy + 4, 63, 75);
  poly(ctx, "#5c6888", 111, 37, cx + 5, cy - 4, cx + 5, cy + 4, 111, 75);
  rect(ctx, "#e84a30", cx - 5, cy - 4, 10, 8);
  for (let i = 0; i < 4; i++) {
    const z = 1 + ((i + 1 - round(t, 1.6)) * 4) / 4;
    const [w, h] = [24 / z, 19 / z];
    if (w > 23.5) continue;
    for (const k of [-1, 1])
      line(
        ctx,
        "#1c2238",
        cx + k * w,
        cy - h,
        cx + k * w,
        cy + h,
        1.8 / z + 0.4,
      );
  }
  rect(ctx, "#48d05a", 110, 80, 3, 2);
  poly(ctx, "#d8ceb2", 60, 90, 118, 90, 126, 104, 54, 104);
  rect(ctx, "#a59a80", 54, 104, 72, 4);
  for (let j = 0; j < 3; j++)
    for (let i = 0; i < 12; i++)
      rect(
        ctx,
        "#5e5646",
        62 - j * 1.6 + i * (4.5 + j * 0.25),
        92 + j * 3.8,
        3.3,
        2.6,
      );
  // The globe on its foot, the station in the snow.
  const [x, y] = [34, 72];
  poly(ctx, "#4a2414", 14, 108, 54, 108, 49, 92, 19, 92);
  poly(ctx, "#7a3e22", 16, 104, 52, 104, 49, 92, 19, 92);
  rect(ctx, "#e8c060", 25, 97, 18, 4);
  oval(ctx, "#cfe4f4", x, y, 25);
  oval(ctx, "#2c4a78", x, y, 23.4);
  oval(ctx, "#f2f8ff", x, y + 14, 18.6, 8);
  rect(ctx, "#8c98a6", x - 12, y - 1, 24, 12);
  rect(ctx, "#c2ccd6", x - 14, y - 4, 28, 4);
  rect(ctx, "#a4b0bc", x - 4, y - 13, 8, 10);
  line(ctx, "#c2ccd6", x, y - 13, x, y - 19, 1);
  for (let i = 0; i < 4; i++) rect(ctx, "#ffd868", x - 10 + i * 6, y + 3, 3, 3);
  const rng = createRng(seedFor("outside", "snow"));
  for (let i = 0; i < 34; i++) {
    const u = 2 * rng.next() - 1;
    const v = ((rng.next() + t * (0.06 + 0.05 * rng.next())) % 1) * 2 - 1;
    const px = u * 20 + 2 * Math.sin(t + i);
    if (px * px + (v * 21) ** 2 > 440) continue;
    rect(ctx, "#fff", x + px, y + v * 21, 1.5, 1.5);
  }
  arc(ctx, "#fff", x, y, 21, 21, 2, 3.5, 4.3);
}

/** A land that is a circuit board: chips for houses, light in the roads. */
export function circuitLand(ctx: Ctx, t: number): void {
  fill(ctx, "#03060f");
  // A dark sky with a glow where the board ends.
  const horizon = 44;
  ["#04101c", "#06202e", "#0a3a48", "#12606a"].forEach((c, i) =>
    rect(ctx, c, 0, horizon - 20 + i * 5, SIDE, 21 - i * 5),
  );
  rect(ctx, "#073a2c", 0, horizon, SIDE, SIDE);
  // The board, `z` ahead and `x` across, seen from above it.
  const at = (x: number, z: number, up = 0) =>
    [MID + (x * 64) / z, horizon + ((1 - up) * 84) / z] as const;
  const road = (c: string, w: number, ...p: readonly number[]) => {
    for (let i = 0; i + 3 < p.length; i += 2) {
      const [x0, z0, x1, z1] = [p[i]!, p[i + 1]!, p[i + 2]!, p[i + 3]!];
      // Wide where it is near, so each piece is a shape on the ground.
      if (z0 === z1)
        poly(
          ctx,
          c,
          ...at(x0 - w, z0 - w),
          ...at(x1 + w, z0 - w),
          ...at(x1 + w, z0 + w),
          ...at(x0 - w, z0 + w),
        );
      else
        poly(
          ctx,
          c,
          ...at(x0 - w, z0),
          ...at(x0 + w, z0),
          ...at(x1 + w, z1),
          ...at(x1 - w, z1),
        );
    }
  };
  const roads: readonly (readonly number[])[] = [
    [-0.12, 0.9, -0.12, 2.2, -1.6, 2.2, -1.6, 9],
    [0.16, 0.9, 0.16, 3.2, 1.5, 3.2, 1.5, 9],
    [-0.75, 0.9, -0.75, 1.55, -2.6, 1.55, -2.6, 9],
    [0.8, 0.9, 0.8, 1.7, 2.9, 1.7, 2.9, 9],
    [0.02, 3.6, 0.02, 9],
    [-0.6, 3.1, -0.6, 9],
  ];
  for (const r of roads) road("#0c6a58", 0.07, ...r);
  for (const r of roads) road("#28e0b4", 0.028, ...r);
  // Sparks run along the roads, away into the distance.
  roads.forEach((r, k) => {
    const legs = [];
    let all = 0;
    for (let i = 0; i + 3 < r.length; i += 2) {
      const d = Math.abs(r[i + 2]! - r[i]!) + Math.abs(r[i + 3]! - r[i + 1]!);
      legs.push({ i, from: all, d });
      all += d;
    }
    for (let n = 0; n < 3; n++) {
      const s = ((round(t, 9) + n / 3 + k * 0.13) % 1) * all;
      const leg = legs.find((l) => s < l.from + l.d) ?? legs[0]!;
      const u = (s - leg.from) / leg.d;
      const z = r[leg.i + 1]! + (r[leg.i + 3]! - r[leg.i + 1]!) * u;
      const [x, y] = at(r[leg.i]! + (r[leg.i + 2]! - r[leg.i]!) * u, z);
      oval(ctx, "#28e0b4", x, y, 6 / z, 3.6 / z);
      oval(ctx, "#f0fffa", x, y, 3.6 / z, 2.2 / z);
    }
  });
  // The chips, the far ones first: a front, a top, and legs of tin.
  const chip = (x: number, z: number, w: number, d: number, up: number) => {
    const [x0, x1] = [x - w, x + w];
    for (let i = 0; i < 6; i++) {
      const lx = x0 + ((i + 0.5) * 2 * w) / 6;
      poly(
        ctx,
        "#c8d0d4",
        ...at(lx - 0.03, z - 0.06),
        ...at(lx + 0.03, z - 0.06),
        ...at(lx + 0.03, z, up * 0.6),
        ...at(lx - 0.03, z, up * 0.6),
      );
    }
    poly(
      ctx,
      "#10151c",
      ...at(x0, z, 0.06),
      ...at(x1, z, 0.06),
      ...at(x1, z, up),
      ...at(x0, z, up),
    );
    poly(
      ctx,
      "#2c3644",
      ...at(x0, z, up),
      ...at(x1, z, up),
      ...at(x1, z + d, up),
      ...at(x0, z + d, up),
    );
    // The inner side, towards the middle of the board.
    const s = x < 0 ? x1 : x0;
    poly(
      ctx,
      "#1a212b",
      ...at(s, z, 0),
      ...at(s, z + d, 0),
      ...at(s, z + d, up),
      ...at(s, z, up),
    );
    oval(
      ctx,
      "#5a6a7e",
      ...at(x0 + w * 0.3, z + d * 0.25, up),
      2.4 / z,
      1.2 / z,
    );
  };
  chip(-2.6, 5.2, 0.6, 1.2, 0.9);
  chip(2.3, 4.8, 0.5, 1.4, 1.1);
  chip(-1, 4.2, 0.28, 0.9, 1.2);
  chip(0.75, 3.7, 0.3, 0.8, 0.8);
  chip(-1.25, 2.6, 0.36, 0.7, 0.7);
  chip(1.05, 2, 0.34, 0.7, 0.62);
  chip(-0.72, 1.75, 0.3, 0.4, 0.4);
  // Two round parts standing up like towers.
  for (const [x, z, c] of [
    [0.5, 1.35, "#3a62c8"],
    [-0.42, 1.2, "#c8803a"],
  ] as const) {
    const [px, py] = at(x, z);
    const [, top] = at(x, z, 0.42);
    const w = 7 / z;
    oval(ctx, c, px, py, w, w * 0.42);
    rect(ctx, c, px - w, top, 2 * w, py - top);
    rect(
      ctx,
      "#e4e8ee",
      px - w,
      top + (py - top) * 0.2,
      w * 0.4,
      (py - top) * 0.8,
    );
    oval(ctx, "#d4dae2", px, top, w, w * 0.42);
  }
}
