/**
 * Which things in a room carry a live screen: the designer tower's variant 1,
 * whose monitor shows the block map, and the snow screen.
 *
 * Kept apart from `place.ts`, which adds each screen's pane: the panes come
 * from the models, the models read the layer numbers of `../layers.ts`, and
 * `layers.ts` has to know a room's screens to give them a layer. So this
 * module imports types alone.
 */

import type { RoomSpec } from "../../world/types";
import type { ScreenId } from "./index";

/**
 * A live screen's carrier: which screen it shows, the key of the screen's
 * texture layer (`layerPlan`), and where it stands, in cells and quarter
 * turns as its prop or hero does.
 */
export interface ScreenCarrier {
  id: ScreenId;
  key: `screen:${ScreenId}`;
  x: number;
  y: number;
  turn: number;
}

/**
 * The room's carriers, the block map's before the snow's: one of each at
 * most, the first in the room's order, since a screen has one layer.
 */
export function screenCarriers(room: RoomSpec): ScreenCarrier[] {
  const found: ScreenCarrier[] = [];
  const add = (
    id: ScreenId,
    at: { x: number; y: number; turn: number } | undefined,
  ) => {
    if (at !== undefined)
      found.push({ id, key: `screen:${id}`, x: at.x, y: at.y, turn: at.turn });
  };
  add(
    "defrag",
    room.props.find((p) => p.kind === "designer-tower" && p.variant === 1),
  );
  add(
    "snow",
    room.heroes.find((h) => h.kind === "snow-screen"),
  );
  return found;
}
