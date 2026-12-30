/**
 * Where a room's live screens are: each carrier (`carriers.ts`) with its
 * glass, whose size its model names (`DEFRAG_PANE`, `SNOW_PANE`).
 */

import { transformPoint, type Mat4, type Vec3 } from "../../gl/math";
import { CELL } from "../../world/units";
import type { RoomSpec } from "../../world/types";
import { DECAL_LIFT, frameAt } from "../kit";
import { SNOW_PANE } from "../models/heroes/screen";
import { DEFRAG_PANE } from "../models/props/rare";
import { screenCarriers, type ScreenCarrier } from "./carriers";
import type { ScreenId } from "./index";

/**
 * A screen's glass in its carrier's own frame, in metres: across from `a0` to
 * `a1`, from `h0` up to `h1`, and `d`, how far out towards the front the face
 * of the tube is. The picture is drawn `DECAL_LIFT`, 1 cm, in front of it
 * (`buildRoomMesh`), since less flickers across a large hall. So a model sets
 * its tube's face more than 1 cm behind the front of its bezel, or the picture
 * stands out of the case.
 */
export interface ScreenPane {
  a0: number;
  a1: number;
  h0: number;
  h1: number;
  d: number;
}

/** A live screen in a room: its carrier and its glass. */
export interface RoomScreen extends ScreenCarrier {
  pane: ScreenPane;
}

/** The glass of screen `id`; read on call, since the models load in a cycle. */
function paneOf(id: ScreenId): ScreenPane {
  switch (id) {
    case "defrag":
      return DEFRAG_PANE;
    case "snow":
      return SNOW_PANE;
  }
}

/**
 * The room's live screens: the tower's variant 1 and the snow screen. One of
 * each id at most, the first in the room's order.
 */
export function roomScreens(room: RoomSpec): RoomScreen[] {
  return screenCarriers(room).map((c) => ({ ...c, pane: paneOf(c.id) }));
}

/** A screen's picture in the room: its corners in metres, and where it faces. */
export interface Glass {
  corners: readonly Vec3[];
  out: Vec3;
}

/** Where the picture of a screen is, as `buildRoomMesh` lays it. */
export function glassOf({ x, y, turn, pane }: RoomScreen): Glass {
  const f = frameAt([x * CELL, 0, y * CELL], turn);
  const d = pane.d + DECAL_LIFT;
  const at = (a: number, h: number): Vec3 => [
    f.origin[0] + a * f.along[0] + d * f.inward[0],
    f.origin[1] + h,
    f.origin[2] + a * f.along[2] + d * f.inward[2],
  ];
  return {
    corners: [
      at(pane.a0, pane.h0),
      at(pane.a1, pane.h0),
      at(pane.a1, pane.h1),
      at(pane.a0, pane.h1),
    ],
    out: f.inward,
  };
}

/**
 * Whether any of `glass` may be in the picture of a camera at `eye` with this
 * `viewProjection`: false from behind it, and when all its corners are beyond
 * one side of the view. What stands in between is not looked at, so a screen
 * behind a wall of its own room counts as in view.
 */
export function inView(
  { corners, out }: Glass,
  eye: Vec3,
  viewProjection: Mat4,
): boolean {
  const [c] = corners;
  if (c === undefined) return false;
  const before = [0, 1, 2].reduce(
    (sum, i) => sum + ((eye[i] ?? 0) - (c[i] ?? 0)) * (out[i] ?? 0),
    0,
  );
  if (before <= 0) return false;
  const clip = corners.map((p) => transformPoint(viewProjection, p));
  return ![0, 1, 2].some(
    (i) =>
      clip.every((p) => (p[i] ?? 0) > p[3]) ||
      clip.every((p) => (p[i] ?? 0) < -p[3]),
  );
}
