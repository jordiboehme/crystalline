/**
 * Where a room's live screens are: each carrier (`carriers.ts`) with its
 * glass, whose size its model names (`DEFRAG_PANE`, `SNOW_PANE`).
 */

import type { RoomSpec } from "../../world/types";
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
