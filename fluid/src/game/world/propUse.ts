/**
 * The props that answer to Space with something of their own, apart from
 * the computers that read the room (`world/reading.ts`): the hoverboard,
 * which is ridden, and the small things on a desk or a bench, a lit sword
 * and a handheld, which do nothing yet (`READY_USES`).
 *
 * Session side and pure: a room goes in, use points come out
 * (`propUsesOf`), worked out once per entry; `propFocus` picks the one the
 * player faces by the computers' rule (`nearestFaced`), `aimedUse` the
 * small one they look right at. What a use does, and what it is offered
 * after, is the session's (`spaceTarget`).
 */

import { curioMid } from "./curios";
import type { WallPoint } from "./interact";
import type { Player } from "./move";
import { propKey } from "./propKey";
import { facingPoint, heroPoint, nearestFaced } from "./reading";
import type { Curio, RoomSpec } from "./types";
import { CELL } from "./units";

/** What a prop does on Space, by the prop that does it. */
export type PropUseKind =
  "board" | "cloud" | "sword" | "gun" | "pack" | "tower" | "handheld";

/** The kinds that do something by now. */
const READY = ["board"] as const satisfies readonly PropUseKind[];

/** A kind that does something by now. */
export type ReadyUseKind = (typeof READY)[number];

/**
 * The kinds that do something by now. The session offers no other, so a
 * kind goes on this list together with its effect: the session's switch
 * over `ReadyUseKind` does not compile without it.
 */
export const READY_USES: ReadonlySet<PropUseKind> = new Set(READY);

/** Whether `kind` does something by now (`READY_USES`). */
export function isReady(kind: PropUseKind): kind is ReadyUseKind {
  return READY_USES.has(kind);
}

/** What the HUD offers at a use of `kind`. */
export function promptOf(kind: PropUseKind): string {
  switch (kind) {
    case "board":
      return "SPACE RIDE";
    // Not ready yet: each gets its own words with its effect.
    case "cloud":
    case "sword":
    case "gun":
    case "pack":
    case "tower":
    case "handheld":
      return "SPACE USE";
  }
}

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

/** What a curio is used as, or null: a sword in its cradle has no blade to switch. */
function curioUse(c: Curio): PropUseKind | null {
  if (c.kind === "pocket-console") return "handheld";
  return c.kind === "light-sword" && c.variant > 0 ? "sword" : null;
}

/**
 * Every prop use of the room, ready or not: its hoverboards, then its lit
 * swords and its handhelds, each used from any side.
 */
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
  for (const [index, c] of room.curios.entries()) {
    const kind = curioUse(c);
    if (kind === null) continue;
    uses.push({
      kind,
      list: "curios",
      index,
      point: facingPoint(c.x * CELL, c.y * CELL, c.turn),
      wall: false,
      mid: curioMid(c),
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

/** How near to the view's middle a small thing must be to be looked right at, in radians. */
export const AIM = (8 * Math.PI) / 180;

/** The height of a fixture's middle, in metres: where on its wall one looks at it. */
const FIXTURE_MID = 1.3;

/** The angle between the view of `player`, pitch included, and a point in metres. */
function offView(
  player: Player,
  eye: number,
  { x, z }: { x: number; z: number },
  y: number,
): number {
  const dx = x - player.x;
  const dy = y - eye;
  const dz = z - player.z;
  const flat = Math.cos(player.pitch);
  const along =
    -Math.sin(player.yaw) * flat * dx +
    Math.sin(player.pitch) * dy -
    Math.cos(player.yaw) * flat * dz;
  const cos = along / Math.hypot(dx, dy, dz);
  return Math.acos(Math.max(-1, Math.min(1, cos)));
}

/**
 * The small use the player looks right at, or null: the one nearest to the
 * view's middle, within `AIM` of it and nearer to it than `rival`, the wall
 * point of the fixture in focus behind it. It must be in reach like any
 * other (`nearestFaced`) and not `busy`. `eye` is the height the view is
 * drawn from, in metres.
 *
 * A small thing lies on a terminal's desk or a machine's bench, so without
 * this the fixture would always take its Space.
 */
export function aimedUse(
  uses: readonly PropUse[],
  player: Player,
  eye: number,
  rival: WallPoint | null,
  busy: ReadonlySet<string>,
): PropUse | null {
  let best: PropUse | null = null;
  let bestOff =
    rival === null ? Infinity : offView(player, eye, rival, FIXTURE_MID);
  for (const u of uses) {
    if (u.mid === null || propFocus([u], player, busy) === null) continue;
    const off = offView(player, eye, u.point, u.mid);
    if (off > AIM || off >= bestOff) continue;
    best = u;
    bestOff = off;
  }
  return best;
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
