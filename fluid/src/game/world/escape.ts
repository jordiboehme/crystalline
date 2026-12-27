/**
 * The escape hatch: a small round hatch on a free wall edge, with a lid
 * that opens into the room and a view of somewhere else behind it. It is
 * rare, leads nowhere and stands for nothing in the engram.
 *
 * **Where.** `placeEscape` reads a finished room without its decals and
 * takes about one room in `1 / ESCAPE_SHARE` (it asks a few more,
 * `ESCAPE_DRAW`, since some have no edge). The edge is drawn from every wall
 * edge that passes `escapeFits`:
 *
 * - it is free (`dressingSites`: no fixture, not beside the entrance, not
 *   in a doorway column);
 * - it carries no wall prop and no hero reserves it;
 * - the lane in front of it (`ESCAPE_LANE`) overlaps no taken box (fixture,
 *   furniture, scaffold), no floor prop, nothing a hero reserves and no
 *   curio that lies on the floor, so the player can stand at it.
 *
 * That is the rule of `freeEdgeTest` in `bridge.ts` with a lane of its own.
 * It is written again here because `bridge.ts` imports `generate.ts`, which
 * imports this module.
 *
 * Every choice is a draw of its own, seeded by the room's seed and a name,
 * so the hatch moves nothing else in the room and one choice never moves
 * another. The wall decals keep off its edge (`placeDecals`). Which rooms
 * ask for a hatch is `generate.ts`'s business. `refitEscape` is for a room
 * whose dressing ran again: it keeps the hatch where it was when it can.
 *
 * **What is outside.** `OUTSIDE_IDS` names the views and `OUTSIDE_WEIGHTS`
 * how often each is drawn. A room stores the index, so the order is part of
 * the generator: a new view goes to the end, or `GAME_VERSION` moves.
 *
 * **In play.** `escapeFocus` is `boxFocus`'s rule for the hatch: near
 * enough, in front of it, faced. `stepEscape` moves the lid towards its
 * target and never changes the target: only the session, on Space, does.
 *
 * Generator side: this module imports no session, sound, overlay or
 * renderer code, so the player is taken by shape (`Viewer`).
 */

import { createRng, seedFor } from "../core/seed";
import { footprint, propFootprint } from "./footprints";
import { curioBox } from "./curios";
import { heroReserve } from "./heroes";
import {
  dressingSites,
  edgeKey,
  edgeOf,
  overlaps,
  type CurioBase,
} from "./sites";
import type { Curio, EscapeHatch, RoomSpec, WallSlot } from "./types";
import {
  FACING,
  REACH,
  relative,
  wallPoint,
  type DoorState,
  type WallPoint,
} from "./wallPoint";

/** The share of generated rooms that is aimed for: about 1 in 15 has a hatch. */
export const ESCAPE_SHARE = 1 / 15;

/**
 * The chance a room draws a hatch. It is higher than `ESCAPE_SHARE`, because
 * a drawn hatch still needs an edge that fits, and only about 77 rooms in
 * 100 have one (measured over 15,000): the draw times that part is the share
 * that hangs. At 1 in 12 it is between 6.4 and 7 %. When a change to the
 * generator fills more walls, this number is the one to raise.
 */
export const ESCAPE_DRAW = 1 / 12;

/** The share of hatches with the six numbers inside the lid. */
export const NUMBERS_SHARE = 1 / 8;

/** The free floor in front of a hatch's edge, in metres. */
export const ESCAPE_LANE = { width: 1.0, depth: 0.9 } as const;

/** Every view a hatch can have, in the order `EscapeHatch.outside` counts. */
export const OUTSIDE_IDS = [
  "cube-ship",
  "saucer-ship",
  "black-hole",
  "wedge-ship",
  "slab-giant",
  "wheel-station",
  "ring-world",
  "light-dome",
  "falling-whale",
  "giant-eye",
  "marble",
  "snow-globe",
  "circuit-land",
  "crawl",
  "brick-wall",
  "mirror",
  "painted-sky",
  "garden",
  "the-end",
] as const;

/** The name of a view outside. */
export type OutsideId = (typeof OUTSIDE_IDS)[number];

/** How many of `OUTSIDE_IDS` are views; the rest, at the end, are gags. */
const VIEWS = 14;

/**
 * How often each view is drawn, in `OUTSIDE_IDS` order: 4 for a view and 1
 * for a gag, 61 in all, so a gag is behind about one hatch in twelve.
 */
export const OUTSIDE_WEIGHTS: readonly number[] = OUTSIDE_IDS.map((_, i) =>
  i < VIEWS ? 4 : 1,
);

/** The mover key of the hatch's lid and its light; a room has one hatch at most. */
export const ESCAPE_KEY = "escape";

/** How far the lid moves in one tick: fourteen ticks from shut to open. */
export const ESCAPE_STEP = 1 / 14;

/** A finished room before its decals, as the hatch is placed in it. */
type EscapeBase = CurioBase & { curios: readonly Curio[] };

/** Whether a hatch may be on an edge of `room`; see the module doc. */
export function escapeFits(room: EscapeBase): (edge: WallSlot) => boolean {
  const sites = dressingSites(room);
  const reserved = heroReserve(room.heroes);
  const walled = new Set<string>();
  const boxes = [...sites.taken, ...reserved.boxes];
  for (const p of room.props) {
    if (p.anchor === "wall") walled.add(edgeKey(edgeOf(p)));
    const box = propFootprint(p);
    if (box !== null) boxes.push(box);
  }
  for (const c of room.curios) if (c.h === 0) boxes.push(curioBox(c));
  return (edge) => {
    const key = edgeKey(edge);
    if (!sites.free.has(key) || walled.has(key) || reserved.edges.has(key))
      return false;
    const lane = footprint(edge, {
      along: ESCAPE_LANE.width,
      out: ESCAPE_LANE.depth,
    });
    return !boxes.some((b) => overlaps(lane, b));
  };
}

/** The view a roll in [0, 1) lands on, by `OUTSIDE_WEIGHTS`. */
function outsideAt(roll: number): number {
  let left = roll * OUTSIDE_WEIGHTS.reduce((a, b) => a + b, 0);
  const at = OUTSIDE_WEIGHTS.findIndex((w) => (left -= w) < 0);
  return at === -1 ? OUTSIDE_IDS.length - 1 : at;
}

/**
 * The hatch of a finished room without its decals, or undefined: for most
 * rooms, and for a room with no edge that fits. The same room always gives
 * the same hatch.
 */
export function placeEscape(room: EscapeBase): EscapeHatch | undefined {
  const draw = (name: string) =>
    createRng(seedFor(room.seed, "escape", name)).next();
  if (draw("take") >= ESCAPE_DRAW) return undefined;
  const edges = dressingSites(room).runs.flat().filter(escapeFits(room));
  const slot = edges[Math.floor(draw("slot") * edges.length)];
  if (slot === undefined) return undefined;
  return {
    slot: { x: slot.x, y: slot.y, side: slot.side },
    variant: draw("numbers") < NUMBERS_SHARE ? 1 : 0,
    outside: outsideAt(draw("outside")),
    seed: seedFor(room.seed, "escape"),
  };
}

/**
 * `room` after its dressing ran again: with the hatch it had when that
 * still fits, else with the one `placeEscape` gives, else with none. A room
 * without a hatch comes back as it is, so a room that never has one (a
 * bridge, a deck) gets none here either.
 */
export function refitEscape(room: RoomSpec): RoomSpec {
  if (room.escape === undefined || escapeFits(room)(room.escape.slot))
    return room;
  const escape = placeEscape(room);
  if (escape !== undefined) return { ...room, escape };
  const bare = { ...room };
  delete bare.escape;
  return bare;
}

/** The point on the wall under the hatch; see `WallPoint`. */
export function escapeFront(e: EscapeHatch): WallPoint {
  return wallPoint(e.slot);
}

/** What of the player the focus reads: where they stand and look. */
interface Viewer {
  x: number;
  z: number;
  yaw: number;
}

/**
 * Whether the player can use the room's hatch: within `REACH` of it, in
 * front of its wall and facing it within `FACING`. False in a room without.
 */
export function escapeFocus(room: RoomSpec, player: Viewer): boolean {
  if (room.escape === undefined) return false;
  const w = escapeFront(room.escape);
  if (relative(w, player.x, player.z).depth <= 0) return false;
  const dx = w.x - player.x;
  const dz = w.z - player.z;
  const distance = Math.hypot(dx, dz);
  if (distance > REACH) return false;
  const ahead = -dx * Math.sin(player.yaw) - dz * Math.cos(player.yaw);
  return ahead >= distance * Math.cos(FACING);
}

/**
 * The lid one tick later: `ESCAPE_STEP` nearer to its target and no
 * further. Undefined is a lid nobody has touched, and it stays so.
 */
export function stepEscape(
  state: DoorState | undefined,
): DoorState | undefined {
  if (state === undefined) return undefined;
  const { open, target } = state;
  const gap = target - open;
  // The last step snaps, so fourteen additions end on the target itself.
  return Math.abs(gap) < ESCAPE_STEP + 1e-9
    ? { open: target, target }
    : { open: open + Math.sign(gap) * ESCAPE_STEP, target };
}
