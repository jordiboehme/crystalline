/**
 * Walking: a classic corridor shooter's feel, the station's walls.
 *
 * Movement is fast with little inertia - the player reaches full speed in a
 * few ticks and stops almost as quickly - and the head bobs a little with the
 * stride. It advances one 35 Hz tick at a time, so it feels the same at any
 * frame rate.
 *
 * Collision is the player's circle against the room's grid and against the
 * blockers. Every void cell of the grid, and everything outside it, is a
 * solid square, so the walls between the hall, its bays and the backlink
 * corridor stop the player and the doorways between them let the player
 * through. The blockers are one box per free-standing thing: a terminal or
 * machine sized by its kind (`FOOTPRINTS` in `footprints.ts`), each piece
 * of the archetype's furniture turned with it, the scaffold frames of a room
 * under construction, every floor prop of the set dressing and every hero
 * prop but the flush wall-mounted ones (`heroBlocker`), and in the console
 * room its free-standing console (`interiorFootprint`). The grid's
 * bounding rectangle is still clamped to as a backstop. The two axes are
 * resolved one after the other, which is what lets the player slide along a
 * wall instead of stopping dead when walking into it at an angle.
 *
 * Riding the hoverboard (`Intent.hover`) is the same step with other
 * numbers: a little faster than a walk, slow to get going and slow to
 * stop, with a stride that stands still, so there is no head bob and no
 * footstep. The eye rides higher and floats (`stepRideEye`, `hoverEye`), and
 * `freeSpot` finds the player a place when the board comes back under them.
 */

import { TICK_HZ } from "../core/loop";
import { forwardOf, rightOf } from "../gl/math";
import {
  decorFootprint,
  footprintOf,
  heroBlocker,
  propFootprint,
} from "./footprints";
import { interiorFootprint } from "./consoleRoom";
import { isFloor } from "./layout";
import type { Box, RoomSpec } from "./types";
import { CELL } from "./units";

/** The player's state after a tick. */
export interface Player {
  x: number;
  z: number;
  vx: number;
  vz: number;
  yaw: number;
  pitch: number;
  /** Stride phase in radians, for the head bob. */
  bob: number;
}

/** What the controls ask for during one tick. */
export interface Intent {
  /** -1 back, 1 forward. */
  forward: number;
  /** -1 left, 1 right. */
  strafe: number;
  /** -1 right, 1 left (the turn keys). */
  turn: number;
  /** Mouse pixels since the last tick. */
  lookDx: number;
  lookDy: number;
  /** Whether the run key is held: `RUN_FACTOR` times the walk speed. */
  run: boolean;
  /** Whether heavy gravity is on: `HEAVY_FACTOR` times the speed, slower to get going, a slower and deeper bob. Turning and looking are unchanged. */
  heavy?: boolean;
  /** Whether the player rides the hoverboard: `HOVER_FACTOR` times the speed, a long glide, no stride. Never set together with `heavy`; it wins if it is. Turning and looking are unchanged. */
  hover?: boolean;
}

/** The player's collision radius, in metres. */
export const PLAYER_RADIUS = 0.35;
/** Eye height above the floor, in metres. */
export const EYE_HEIGHT = 1.6;
/** How far the camera can pitch up or down, in radians (+-30 degrees). */
export const MAX_PITCH = Math.PI / 6;

const DT = 1 / TICK_HZ;
const MAX_SPEED = 7;
/**
 * How much faster running is than walking: twice, as in the classic
 * layout, so 14 m/s, 0.4 m a tick. Turning keeps its speed.
 */
export const RUN_FACTOR = 2;
/** Fraction of velocity kept per tick with no input: quick stops. */
const FRICTION = 0.55;
/**
 * The speed factor of heavy gravity (the gravity console): walking and
 * running both reach 42 percent of their usual top speed.
 */
export const HEAVY_FACTOR = 0.42;
/**
 * Fraction of velocity kept per tick while heavy and asking for a move:
 * clearly more than `FRICTION`, so it takes a heavy player about a third of
 * a second to get going.
 * With no input the plain `FRICTION` applies, so a heavy player stops as
 * fast as any.
 */
const HEAVY_KEPT = 0.78;
/** How much longer the heavy stride's period is than a light one's at the same input. */
const HEAVY_BOB_PERIOD = 1.6;
/** How much deeper the heavy head bob is. */
const HEAVY_BOB_DEPTH = 1.6;
/** How much faster than a walk the hoverboard glides: 8.4 m/s. */
export const HOVER_FACTOR = 1.2;
/** How much faster the board goes with the run key, in place of `RUN_FACTOR`: 12.6 m/s. */
export const HOVER_RUN_FACTOR = 1.5;
/** Fraction of velocity kept per tick on the board while asking for a move: it takes most of a second to get to full speed. */
export const HOVER_KEPT = 0.92;
/** Fraction of velocity kept per tick on the board with no input: a glide of about 3 m from full speed. */
export const HOVER_GLIDE = 0.93;
/** How much higher the eye is on the board, in metres. */
export const HOVER_LIFT = 0.35;
/** How long the eye takes to rise to it, and to sink back, in seconds. */
export const HOVER_RISE_S = 0.5;
/**
 * How long of that the eye takes to get to its full speed, and to stop, in
 * seconds: 5 ticks, which is how long it takes to turn half way too. At
 * 0.1 the start is so hard that, with the heavy bob on top, one tick's move
 * of the eye differs from the next by more than 1 cm.
 */
const HOVER_EASE_S = 0.14;
/** How far the board floats up and down about its height, in metres. */
export const HOVER_FLOAT = 0.03;
/** How long one float up and down takes, in seconds. */
export const HOVER_PERIOD_S = 3.2;
const TURN_SPEED = 3;
const MOUSE_SENSITIVITY = 0.0025;

/** The player at the room's entrance. */
export function spawnPlayer(room: RoomSpec): Player {
  return {
    x: (room.spawn.x + 0.5) * CELL,
    z: (room.spawn.y + 0.5) * CELL,
    vx: 0,
    vz: 0,
    yaw: room.spawn.yaw,
    pitch: 0,
    bob: 0,
  };
}

/**
 * The boxes the player collides with besides the grid: the terminals and
 * machines (`footprintOf`), the furniture (`decorFootprint`), the scaffold
 * frames the generator put up (`room.scaffold`), the floor props of the
 * set dressing (`propFootprint`), the heroes (`heroBlocker`) and the
 * console room's fittings (`interiorFootprint`: the console's desk). Flush
 * fixtures, pipe runs, the wall and ceiling props, the flush wall heroes
 * and the flush fittings are left out: they hang on a wall or overhead.
 * The heroes whose indices in `room.heroes` are in `gone` (a board being
 * ridden, a cloud that flew off) are left out too. Built once per room and
 * once per change of `gone`, not per tick.
 */
export function blockersFor(
  room: RoomSpec,
  gone: ReadonlySet<number> = new Set(),
): Box[] {
  const out: Box[] = [];
  for (const f of room.fixtures) {
    const box = footprintOf(f);
    if (box !== null) out.push(box);
  }
  for (const d of room.decor) {
    const box = decorFootprint(d);
    if (box !== null) out.push(box);
  }
  out.push(...room.scaffold);
  for (const p of room.props) {
    const box = propFootprint(p);
    if (box !== null) out.push(box);
  }
  for (const [i, h] of room.heroes.entries()) {
    if (gone.has(i)) continue;
    const box = heroBlocker(h);
    if (box !== null) out.push(box);
  }
  for (const p of room.interior ?? []) {
    const box = interiorFootprint(p);
    if (box !== null) out.push(box);
  }
  return out;
}

/** True when a circle of the player's radius at (x, z) overlaps the box. */
function overlaps(x: number, z: number, b: Box) {
  const nx = Math.max(b.x0, Math.min(x, b.x1));
  const nz = Math.max(b.z0, Math.min(z, b.z1));
  const dx = x - nx;
  const dz = z - nz;
  return dx * dx + dz * dz < PLAYER_RADIUS * PLAYER_RADIUS;
}

/**
 * Every box the player's circle at (x, z) could touch: the void cells under
 * its bounding square (anything outside the grid counts as void) and the
 * blockers.
 */
function nearbySolids(
  x: number,
  z: number,
  grid: readonly string[],
  blockers: readonly Box[],
): Box[] {
  const out: Box[] = [];
  const cx0 = Math.floor((x - PLAYER_RADIUS) / CELL);
  const cx1 = Math.floor((x + PLAYER_RADIUS) / CELL);
  const cz0 = Math.floor((z - PLAYER_RADIUS) / CELL);
  const cz1 = Math.floor((z + PLAYER_RADIUS) / CELL);
  for (let cy = cz0; cy <= cz1; cy++) {
    for (let cx = cx0; cx <= cx1; cx++) {
      if (isFloor(grid, cx, cy)) continue;
      out.push({
        x0: cx * CELL,
        x1: (cx + 1) * CELL,
        z0: cy * CELL,
        z1: (cy + 1) * CELL,
      });
    }
  }
  for (const b of blockers) out.push(b);
  return out;
}

/**
 * True when the player's circle at (x, z) overlaps a void cell or a
 * blocker.
 */
function hits(
  x: number,
  z: number,
  grid: readonly string[],
  blockers: readonly Box[],
) {
  return nearbySolids(x, z, grid, blockers).some((b) => overlaps(x, z, b));
}

/** How many push-outs one tick may take before it gives up on them. */
const PUSH_ITERATIONS = 8;
/** A push-out lands this far past touching, so rounding never re-overlaps. */
const PUSH_SLACK = 1e-9;
/**
 * How far a corner push is turned when the player walks dead on at the
 * corner, in radians: enough to pick a side, too little to be seen.
 */
const CORNER_TIE_TURN = 0.05;

/**
 * Pushes the player's circle at (x, z) out of whatever it overlaps, the
 * deepest overlap first, each along the shortest way out: straight off a
 * face, or away from a corner along the line from the corner to the centre.
 * Pushing away from a corner is what makes the player slide round it, since
 * the push is never straight back along the walk unless the walk points
 * dead at the corner. That one case is a tie, and it is broken by turning
 * the push a little to the walk's left, always the same way, so the player
 * slides off instead of balancing on the point. `(mx, mz)` is the move this
 * tick. Returns the free position, or null when a few pushes did not find
 * one (a gap narrower than the player).
 */
function pushOut(
  x: number,
  z: number,
  mx: number,
  mz: number,
  grid: readonly string[],
  blockers: readonly Box[],
): [number, number] | null {
  const R = PLAYER_RADIUS;
  for (let i = 0; i < PUSH_ITERATIONS; i++) {
    let deepest: Box | null = null;
    let deepestD = Infinity;
    for (const b of nearbySolids(x, z, grid, blockers)) {
      if (!overlaps(x, z, b)) continue;
      const nx = Math.max(b.x0, Math.min(x, b.x1));
      const nz = Math.max(b.z0, Math.min(z, b.z1));
      const d = Math.hypot(x - nx, z - nz);
      if (d < deepestD) {
        deepestD = d;
        deepest = b;
      }
    }
    if (deepest === null) return [x, z];
    const b = deepest;
    const nx = Math.max(b.x0, Math.min(x, b.x1));
    const nz = Math.max(b.z0, Math.min(z, b.z1));
    if (deepestD === 0) {
      // The centre is inside the box: out through the nearest face.
      const exits = [
        { d: x - b.x0, x: b.x0 - R - PUSH_SLACK, z },
        { d: b.x1 - x, x: b.x1 + R + PUSH_SLACK, z },
        { d: z - b.z0, x, z: b.z0 - R - PUSH_SLACK },
        { d: b.z1 - z, x, z: b.z1 + R + PUSH_SLACK },
      ];
      exits.sort((a, c) => a.d - c.d);
      const exit = exits[0];
      if (exit === undefined) return null;
      x = exit.x;
      z = exit.z;
      continue;
    }
    let ux = (x - nx) / deepestD;
    let uz = (z - nz) / deepestD;
    const corner = (nx === b.x0 || nx === b.x1) && (nz === b.z0 || nz === b.z1);
    const len = Math.hypot(mx, mz);
    if (corner && len > 0) {
      // Dead on at the corner: the push points straight back along the walk.
      const cross = (ux * mz - uz * mx) / len;
      const dot = (ux * mx + uz * mz) / len;
      if (Math.abs(cross) < 1e-3 && dot < 0) {
        const c = Math.cos(CORNER_TIE_TURN);
        const s = Math.sin(CORNER_TIE_TURN);
        [ux, uz] = [ux * c - uz * s, ux * s + uz * c];
      }
    }
    x = nx + ux * (R + PUSH_SLACK);
    z = nz + uz * (R + PUSH_SLACK);
  }
  return hits(x, z, grid, blockers) ? null : [x, z];
}

/** How far apart the rings are that `freeSpot` searches, in metres. */
const SPOT_STEP = 0.05;
/** How far out `freeSpot` searches, in metres: a cell. */
const SPOT_REACH = CELL;
/** How many points `freeSpot` tries on each ring. */
const SPOT_TURNS = 32;

/**
 * A free point near (x, z) for the player's circle, or null when there is
 * none within reach: the push-out of a walk (`pushOut`) with no walk, for a
 * player who stands where a blocker has just come back. A free point is
 * answered as it is; for any other the answer is a near one, not always the
 * nearest. The push-out gives up where the nearest side of a blocker leads
 * into a wall and the wall leads straight back (a board in a corner cell),
 * so the points round (x, z) are then tried ring by ring, `SPOT_STEP`
 * apart, out to `SPOT_REACH`.
 */
export function freeSpot(
  room: RoomSpec,
  blockers: readonly Box[],
  x: number,
  z: number,
): { x: number; z: number } | null {
  const free = pushOut(x, z, 0, 0, room.grid, blockers);
  if (free !== null) return { x: free[0], z: free[1] };
  for (let ring = 1; ring * SPOT_STEP <= SPOT_REACH; ring++) {
    for (let i = 0; i < SPOT_TURNS; i++) {
      const a = (i / SPOT_TURNS) * 2 * Math.PI;
      const px = x + Math.cos(a) * ring * SPOT_STEP;
      const pz = z + Math.sin(a) * ring * SPOT_STEP;
      if (!hits(px, pz, room.grid, blockers)) return { x: px, z: pz };
    }
  }
  return null;
}

/**
 * One step of the move: the player's circle at (px, pz) moved by (dx, dz),
 * clamped to the grid's rectangle and pushed out of whatever it then
 * overlaps (see `stepPlayer`), and whether anything stopped it.
 */
function moveCircle(
  px: number,
  pz: number,
  dx: number,
  dz: number,
  room: RoomSpec,
  blockers: readonly Box[],
): { x: number; z: number; collided: boolean } {
  const minX = PLAYER_RADIUS;
  const maxX = room.width * CELL - PLAYER_RADIUS;
  const minZ = PLAYER_RADIUS;
  const maxZ = room.depth * CELL - PLAYER_RADIUS;
  const clampX = (v: number) => Math.max(minX, Math.min(maxX, v));
  const clampZ = (v: number) => Math.max(minZ, Math.min(maxZ, v));

  const rawX = px + dx;
  const rawZ = pz + dz;
  const tx = clampX(rawX);
  const tz = clampZ(rawZ);
  let x = tx;
  let z = tz;
  // A wall on the grid's edge stops the player through the clamp, not
  // through `hits`, and must stop the stride just the same.
  let collided = tx !== rawX || tz !== rawZ;
  if (hits(tx, tz, room.grid, blockers)) {
    collided = true;
    const pushed = pushOut(tx, tz, tx - px, tz - pz, room.grid, blockers);
    const free =
      pushed !== null &&
      !hits(clampX(pushed[0]), clampZ(pushed[1]), room.grid, blockers);
    if (pushed !== null && free) {
      x = clampX(pushed[0]);
      z = clampZ(pushed[1]);
    } else {
      // Backstop: milestone 1's axis by axis rule.
      x = hits(tx, pz, room.grid, blockers) ? px : tx;
      z = hits(x, tz, room.grid, blockers) ? pz : tz;
    }
  }
  return { x, z, collided };
}

/**
 * One tick of movement: turn and pitch from the intent, blend the velocity
 * towards the wished one, then move.
 *
 * The move is taken on both axes at once and the player's circle is then
 * pushed out of every void cell and blocker it overlaps (`pushOut`), so the
 * player slides along a wall walked into at an angle, slides round a corner
 * instead of snagging on it, and stops head on exactly at the wall's edge
 * plus the radius. The velocity becomes what the player really moved, so
 * the part of it that went into a wall is gone. Should the push-out find no
 * free place, milestone 1's rule takes over as a backstop: x then z, each
 * axis refused when it would overlap, which never leaves the player inside
 * anything. The grid's bounding rectangle is clamped to first, and a
 * clamp counts as a collision too: a wall on the grid's edge (every hall's
 * north wall, and its west wall when there is no corridor) takes the
 * velocity into it just as a wall of void cells does. A move longer than
 * `PLAYER_RADIUS` (a run) is taken in equal steps no longer than it, each
 * resolved that way (`moveCircle`).
 */
export function stepPlayer(
  p: Player,
  intent: Intent,
  room: RoomSpec,
  blockers: readonly Box[],
): Player {
  const yaw =
    p.yaw + intent.turn * TURN_SPEED * DT - intent.lookDx * MOUSE_SENSITIVITY;
  const pitch = Math.max(
    -MAX_PITCH,
    Math.min(MAX_PITCH, p.pitch - intent.lookDy * MOUSE_SENSITIVITY),
  );
  const [fx, fz] = forwardOf(yaw);
  const [rx, rz] = rightOf(yaw);
  let wx = fx * intent.forward + rx * intent.strafe;
  let wz = fz * intent.forward + rz * intent.strafe;
  const len = Math.hypot(wx, wz);
  if (len > 1) {
    wx /= len;
    wz /= len;
  }
  // Blend towards the wished velocity: most of the way in one tick on
  // foot, a little of it on the board.
  const hover = intent.hover === true;
  const heavy = intent.heavy === true && !hover;
  const running = hover ? HOVER_RUN_FACTOR : RUN_FACTOR;
  const base = intent.run ? MAX_SPEED * running : MAX_SPEED;
  const top = base * (hover ? HOVER_FACTOR : heavy ? HEAVY_FACTOR : 1);
  const kept = hover
    ? len > 0
      ? HOVER_KEPT
      : HOVER_GLIDE
    : heavy && len > 0
      ? HEAVY_KEPT
      : FRICTION;
  let vx = p.vx * kept + wx * top * (1 - kept);
  let vz = p.vz * kept + wz * top * (1 - kept);

  // A move longer than the player's radius is taken in equal steps no
  // longer than it (running is two), so the push-out never finds the
  // centre past the middle of a thin blocker and pushes it out the far
  // side. A walk is always one step.
  const steps = Math.max(
    1,
    Math.ceil((Math.hypot(vx, vz) * DT) / PLAYER_RADIUS),
  );
  let x = p.x;
  let z = p.z;
  let collided = false;
  for (let i = 0; i < steps; i++) {
    const moved = moveCircle(
      x,
      z,
      (vx * DT) / steps,
      (vz * DT) / steps,
      room,
      blockers,
    );
    x = moved.x;
    z = moved.z;
    if (moved.collided) collided = true;
  }
  if (collided) {
    vx = (x - p.x) / DT;
    vz = (z - p.z) / DT;
  }

  const speed = Math.hypot(x - p.x, z - p.z) / DT;
  return {
    x,
    z,
    vx,
    vz,
    yaw,
    pitch,
    // The heavy stride's rate makes its period `HEAVY_BOB_PERIOD` times a
    // light one's at the same input, though the speed itself is lower. A
    // ride has no stride: its phase stands still, so no footstep sounds.
    bob: hover
      ? p.bob
      : p.bob +
        speed * DT * 2.2 * (heavy ? 1 / (HEAVY_FACTOR * HEAVY_BOB_PERIOD) : 1),
  };
}

/**
 * The head bob for the current stride, in metres: deeper while `heavy`,
 * scaled to the heavy walking speed so a heavy walk bobs fully.
 */
export function headBob(p: Player, heavy = false): number {
  const top = heavy ? MAX_SPEED * HEAVY_FACTOR : MAX_SPEED;
  const speed = Math.min(1, Math.hypot(p.vx, p.vz) / top);
  return Math.sin(p.bob) * 0.045 * (heavy ? HEAVY_BOB_DEPTH : 1) * speed;
}

/** The eye around a ride on the hoverboard, from tick to tick (`stepRideEye`). */
export interface RideEye {
  /** How far up the eye is: 0 on foot, 1 on the board. */
  lift: number;
  /** `lift` a tick ago; a frame is drawn between the two. */
  before: number;
  /** How much `lift` changed in the last tick, below 0 while sinking. */
  speed: number;
  /** How much of the heavy bob (300G) the eye has, 0 to 1. */
  weight: number;
  /** Whether a heavy bob from before a ride is still going out. */
  fading: boolean;
}

/** The eye of a player on the floor who has not ridden, with the light bob. */
export const ON_FOOT: RideEye = {
  lift: 0,
  before: 0,
  speed: 0,
  weight: 0,
  fading: false,
};

/** The full speed of the lift per tick, and how much its speed may change in one. */
const LIFT_SPEED = DT / (HOVER_RISE_S - HOVER_EASE_S);
const LIFT_GAIN = (LIFT_SPEED * DT) / HOVER_EASE_S;
/** The heavy bob comes and goes evenly over `HOVER_RISE_S`. */
const WEIGHT_STEP = DT / HOVER_RISE_S;
/** A lift this near its end is there: rounding only. */
const LIFT_SLACK = 1e-9;

/**
 * The fastest a lift may go now and still stop within `rest`, losing at
 * most `LIFT_GAIN` a tick: with `n` ticks to go, `rest` is `n` steps, each
 * `LIFT_GAIN` shorter than the one before.
 */
function stoppingSpeed(rest: number): number {
  const n = Math.max(
    1,
    Math.ceil((Math.sqrt(1 + (8 * rest) / LIFT_GAIN) - 1) / 2 - LIFT_SLACK),
  );
  return rest / n + (LIFT_GAIN * (n - 1)) / 2;
}

/**
 * One tick of the eye. It heads up while `hovering`, else down, over
 * `HOVER_RISE_S`, starting and stopping softly; asked to turn round half
 * way it slows down first, so it turns within a few ticks and passes
 * neither end.
 *
 * The bob follows `heavy` at once for a player on foot. Around a ride it is
 * eased: out from the start of the rise, on the floor too when the ride was
 * shorter than that, and in only once the eye is down again, since the end
 * of the sinking and the deep bob together would be a jolt.
 */
export function stepRideEye(
  eye: RideEye,
  hovering: boolean,
  heavy: boolean,
): RideEye {
  const way = hovering ? 1 : -1;
  const end = hovering ? 1 : 0;
  const rest = Math.abs(end - eye.lift);
  const gained = eye.speed * way + LIFT_GAIN;
  const move = Math.min(LIFT_SPEED, gained, stoppingSpeed(rest));
  // Held to its ends: braking right at one can round past it.
  const next = Math.max(0, Math.min(1, eye.lift + move * way));
  const lift = move >= rest - LIFT_SLACK ? end : next;

  let weight = eye.weight;
  let fading = false;
  if (!heavy) {
    const easing = lift > 0 || eye.lift > 0 || eye.fading;
    weight = easing ? Math.max(0, weight - WEIGHT_STEP) : 0;
    fading = weight > 0;
  } else if (lift === 0) {
    // Just down, or still coming in after that; else a walker's switch.
    const easing = eye.lift > 0 || weight > 0;
    weight = easing ? Math.min(1, weight + WEIGHT_STEP) : 1;
  }
  return { lift, before: eye.lift, speed: lift - eye.lift, weight, fading };
}

/**
 * The eye's height over `EYE_HEIGHT` at `lift` and `weight` (`RideEye`), in
 * metres: the lift, the float on the clock's `seconds` (left out when
 * `still`, for reduced motion) and the walk's head bob, the float coming in
 * and the bob going out with the lift. The bob is `weight` of the heavy one
 * (300G), so the eye goes over from one bob into the other. On foot it is
 * `headBob`.
 */
export function hoverEye(
  p: Player,
  lift: number,
  seconds: number,
  still: boolean,
  weight = 0,
): number {
  const float = still
    ? 0
    : HOVER_FLOAT * Math.sin((seconds / HOVER_PERIOD_S) * 2 * Math.PI);
  const bob = headBob(p) * (1 - weight) + headBob(p, true) * weight;
  return (HOVER_LIFT + float) * lift + bob * (1 - lift);
}

/**
 * The vertical look handed to `stepPlayer`, after the player's choice of
 * inverted look (key I): the mouse's `dy` as it came, or negated when
 * inverted, so moving the mouse forward looks down instead of up. Kept apart
 * from `stepPlayer` so the choice lives in one place and the session only
 * passes a flag.
 */
export function lookDelta(dy: number, inverted: boolean): number {
  return inverted ? -dy : dy;
}
