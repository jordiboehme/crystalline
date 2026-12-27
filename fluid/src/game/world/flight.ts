/**
 * The flying cloud's way out: where it is `t` seconds after it was sent
 * off, as the pose the renderer draws it at (`MoverPose`).
 *
 * It rises straight up for the first second, over the head of whoever
 * stands there. Then it goes round in a widening spiral, heading where it
 * flies, climbs a little more and shrinks as if it flew far away, until it
 * is gone at `FLIGHT_S`. The circle lies as near to the cloud's own place
 * as the hall's walls let it, so whoever sent it off has it overhead.
 *
 * Session side and pure. The clock is the caller's: the station's own,
 * which stands still in a pause.
 */

import type { MoverPose } from "../render/parts";
import { FOOTPRINTS, HERO_FRONT, heroLift, heroTurn } from "./footprints";
import { HERO_CATALOGUE } from "./heroes";
import type { Hero, RoomSpec } from "./types";
import { CELL } from "./units";

/** How long the cloud is in the air, in seconds. */
export const FLIGHT_S = 5;
/** How long of that it rises, in seconds. */
const RISE_S = 1;
/** The height of its underside when it has risen, in metres: over a rider's eye. */
const RISEN = 2.15;
/** The highest its underside gets, in metres, so it stays in view under a high ceiling. */
const HIGHEST = 3.2;
/** How far its top stays under the ceiling, in metres. */
const HEADROOM = 0.35;
/** The radius the spiral widens to, in metres, where the hall is wide enough. */
const RADIUS = 3;
/** How many times it goes round. */
const ROUNDS = 1.4;
/** The part of its size that is left at the end. */
const LAST_SCALE = 0.06;

const lerp = (a: number, b: number, k: number) => a + (b - a) * k;
/** 0 to 1 as `k` goes from 0 to 1, starting and stopping softly. */
const soft = (k: number) => k * k * (3 - 2 * k);
const clamp = (v: number, lo: number, hi: number) =>
  Math.max(lo, Math.min(hi, v));

/**
 * The cloud's pose at `t` seconds: up first, then a widening spiral inside
 * the hall, small at the end; null once gone.
 */
export function flightPose(
  room: RoomSpec,
  hero: Hero,
  t: number,
): MoverPose | null {
  if (t >= FLIGHT_S) return null;
  const size = FOOTPRINTS.hero[hero.kind][hero.variant];
  if (size === undefined) return null;
  const lift = heroLift(hero.kind);
  const tall = HERO_CATALOGUE[hero.kind].top - lift;
  const up = soft(clamp(t / RISE_S, 0, 1));
  const out = clamp((t - RISE_S) / (FLIGHT_S - RISE_S), 0, 1);

  // Under a low ceiling it has to be smaller to pass over a head.
  const fit = Math.min(1, (room.ceiling - HEADROOM - RISEN) / tall);
  const scale = lerp(1, fit, up) * lerp(1, LAST_SCALE, out * out);
  const highest = Math.min(HIGHEST, room.ceiling - HEADROOM - tall * scale);
  const under =
    lerp(lift, RISEN, up) + (Math.max(RISEN, highest) - RISEN) * soft(out);

  const home = { x: hero.x * CELL, z: hero.y * CELL };
  const [fx, fz] = HERO_FRONT[heroTurn(hero)] ?? [0, -1];
  const front = Math.atan2(-fz, fx);
  const wall = {
    x0: room.hall.x0 * CELL,
    x1: room.hall.x1 * CELL,
    z0: room.hall.y0 * CELL,
    z1: room.hall.y1 * CELL,
  };
  // The circle: its radius and its middle, clear of the walls whichever way
  // the cloud is turned.
  const clear = (Math.hypot(size.width, size.depth) / 2) * fit;
  const radius = Math.max(
    0,
    Math.min(
      RADIUS,
      (wall.x1 - wall.x0) / 2 - clear,
      (wall.z1 - wall.z0) / 2 - clear,
    ),
  );
  const rim = radius + clear;
  const middle = {
    x: clamp(home.x, wall.x0 + rim, wall.x1 - rim),
    z: clamp(home.z, wall.z0 + rim, wall.z1 - rim),
  };
  // It leaves the way it faces, and heads along the spiral from there: the
  // farther out, the more across the line from the middle.
  const turned = ROUNDS * 2 * Math.PI * out;
  const wide = radius * soft(out);
  const x0 =
    lerp(home.x, middle.x, soft(out)) + Math.cos(front + turned) * wide;
  const z0 =
    lerp(home.z, middle.z, soft(out)) - Math.sin(front + turned) * wide;
  const yaw =
    turned + Math.atan2(soft(out) * ROUNDS * 2 * Math.PI, 6 * out * (1 - out));

  // Held to the walls by its real width and depth, turned. At rest it is
  // inside, so a cloud close to a wall does not start with a jump.
  const facing = front + yaw;
  const [c, s] = [Math.abs(Math.cos(facing)), Math.abs(Math.sin(facing))];
  const reachX = ((c * size.depth + s * size.width) / 2) * scale;
  const reachZ = ((s * size.depth + c * size.width) / 2) * scale;
  const x = clamp(x0, wall.x0 + reachX, wall.x1 - reachX);
  const z = clamp(z0, wall.z0 + reachZ, wall.z1 - reachZ);
  return {
    offset: [x - home.x, under - lift, z - home.z],
    yaw,
    scale,
    stretch: 1,
  };
}
