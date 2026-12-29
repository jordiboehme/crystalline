/**
 * Where a wall slot stands in world metres, and from where a thing on it
 * can be used: the wall's own point and frame (`WallPoint`, `wallPoint`,
 * `relative`), how near and how squarely the player must face it (`REACH`,
 * `FACING`), and the state of a door (`DoorState`).
 *
 * A module of its own because both sides need it. `interact.ts` uses it
 * for the fixtures and hands every name on, so the session side goes on
 * importing them from there. The generator side may not import
 * `interact.ts`, and the escape hatch (`escape.ts`) keeps its placing, its
 * focus and its steps in one file, so it reads them here.
 */

import type { WallSlot } from "./types";
import { CELL } from "./units";

/** How far away a fixture can be used, in metres. */
export const REACH = 2.2;

/**
 * How far off the view direction a fixture may lie and still be faced, in
 * radians.
 */
export const FACING = Math.PI / 4;

/**
 * One door's state: how far open it stands (`open`, 0 shut to 1 open) and
 * where it is heading (`target`). `open` moves `DOOR_STEP` towards `target`
 * each tick, so a door takes twelve ticks, about a third of a second, to
 * open or shut.
 */
export type DoorState = { open: number; target: 0 | 1 };

/**
 * A fixture's wall in world metres: the middle of the wall at floor level
 * (`x`, `z`), the horizontal direction into the room (`inward`) and the one
 * along the wall (`along`). The same frame `frameForSlot` gives the models.
 */
export interface WallPoint {
  x: number;
  z: number;
  inward: readonly [number, number];
  along: readonly [number, number];
}

/** The wall point of a slot; see `WallPoint`. */
export function wallPoint(slot: WallSlot): WallPoint {
  const cx = (slot.x + 0.5) * CELL;
  const cz = (slot.y + 0.5) * CELL;
  switch (slot.side) {
    case "n":
      return { x: cx, z: slot.y * CELL, inward: [0, 1], along: [1, 0] };
    case "s":
      return { x: cx, z: (slot.y + 1) * CELL, inward: [0, -1], along: [-1, 0] };
    case "w":
      return { x: slot.x * CELL, z: cz, inward: [1, 0], along: [0, -1] };
    case "e":
      return { x: (slot.x + 1) * CELL, z: cz, inward: [-1, 0], along: [0, 1] };
  }
}

/**
 * Where the player stands relative to a wall: `depth` metres in front of it
 * (negative behind it) and `side` metres along it from its middle. Shared
 * with `box.ts`'s police box front, in the same terms.
 */
export function relative(w: WallPoint, x: number, z: number) {
  const dx = x - w.x;
  const dz = z - w.z;
  return {
    depth: dx * w.inward[0] + dz * w.inward[1],
    side: dx * w.along[0] + dz * w.along[1],
  };
}
