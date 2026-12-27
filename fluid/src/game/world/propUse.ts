/**
 * The props that answer to Space with something of their own, apart from
 * the computers that read the room (`world/reading.ts`): for now the
 * hoverboard, which is ridden.
 *
 * Session side and pure: a room goes in, use points come out
 * (`propUsesOf`), worked out once per entry; `propFocus` picks the one the
 * player faces by the computers' rule (`nearestFaced`). What a use does,
 * and what it is offered after, is the session's.
 */

import type { WallPoint } from "./interact";
import type { Player } from "./move";
import { propKey } from "./propKey";
import { heroPoint, nearestFaced } from "./reading";
import type { RoomSpec } from "./types";

/** What a prop does on Space, by the prop that does it. */
export type PropUseKind =
  "board" | "cloud" | "sword" | "gun" | "pack" | "tower" | "handheld";

/**
 * One prop's use: what it does, the thing it belongs to (`list` and
 * `index` name it in the room) and its use point in metres, used from its
 * front only when it is on a wall.
 */
export interface PropUse {
  kind: PropUseKind;
  list: "heroes" | "curios" | "props";
  index: number;
  point: WallPoint;
  wall: boolean;
  /** The middle of a small thing in metres of height; null for a large one. */
  mid: number | null;
}

/** The key of a use among what is busy; a hero's or a curio's is its `poseKey`. */
export function useKey(use: PropUse): string {
  return propKey(use.list, use.index);
}

/** Every prop use of the room: its hoverboards, each used from any side. */
export function propUsesOf(room: RoomSpec): PropUse[] {
  const uses: PropUse[] = [];
  for (const [index, h] of room.heroes.entries()) {
    if (h.kind !== "hoverboard") continue;
    const point = heroPoint(h, false);
    if (point === null) continue;
    uses.push({
      kind: "board",
      list: "heroes",
      index,
      point,
      wall: false,
      mid: null,
    });
  }
  return uses;
}

/**
 * The use the player faces, or null: the nearest one by the computers' rule
 * (`nearestFaced`), those whose `useKey` is in `busy` left out.
 */
export function propFocus(
  uses: readonly PropUse[],
  player: Player,
  busy: ReadonlySet<string>,
): PropUse | null {
  return nearestFaced(
    uses.filter((u) => !busy.has(useKey(u))),
    player,
  );
}

/**
 * The board a ride on hero `index` goes on with once `room` is shown: the
 * same place in the list while it still names a hoverboard, else the room's
 * first one, or null when it has none.
 */
export function boardAfter(room: RoomSpec, index: number): number | null {
  if (room.heroes[index]?.kind === "hoverboard") return index;
  const first = room.heroes.findIndex((h) => h.kind === "hoverboard");
  return first < 0 ? null : first;
}
