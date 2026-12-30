/**
 * The props that answer to Space with something of their own, apart from
 * the computers that read the room (`world/reading.ts`): the hoverboard,
 * which is ridden, the flying cloud, which is sent off (`flight.ts`), the
 * big gun, which fires (`render/flash.ts`), the field pack and the computer
 * tower, which start up, and the small things on a desk or a bench: a lit
 * sword, whose blade goes in and out, a foam can, which opens and shuts
 * (both by one switch, `flipSwitch`), and a handheld, which starts up too.
 * A tower that reads the room is a computer and not a use here
 * (`propUsesOf`).
 *
 * Session side and pure: a room goes in, use points come out
 * (`propUsesOf`), worked out once per entry; `propFocus` picks the one the
 * player faces by the computers' rule (`nearestFaced`), `aimedUse` the
 * small one they look right at. What a use does, and what it is offered
 * after, is the session's (`spaceTarget`).
 */

import { CAN_S } from "../timing";
import { curioMid, SWORD_HILT_MID } from "./curios";
import type { WallPoint } from "./interact";
import type { Player } from "./move";
import { propKey } from "./propKey";
import {
  facingPoint,
  heroPoint,
  nearestFaced,
  type ComputerPoint,
} from "./reading";
import type { Curio, Hero, HeroKind, RoomSpec } from "./types";
import { CELL } from "./units";

/** What a prop does on Space, by the prop that does it. */
export type PropUseKind =
  "board" | "cloud" | "sword" | "gun" | "pack" | "tower" | "handheld" | "can";

/**
 * What the HUD offers at a use of `kind`: `switched` when it is a sword whose
 * blade is in or on its way in, or a can that is open or on its way there.
 */
export function promptOf(kind: PropUseKind, switched = false): string {
  switch (kind) {
    case "board":
      return "SPACE RIDE";
    case "cloud":
      return "SPACE SEND OFF";
    case "sword":
      return switched ? "SPACE EXTEND" : "SPACE RETRACT";
    case "can":
      return switched ? "SPACE CLOSE" : "SPACE OPEN";
    case "gun":
      return "SPACE FIRE";
    case "pack":
      return "SPACE POWER";
    case "tower":
    case "handheld":
      return "SPACE START";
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
  /** The middle of a lit sword's hilt in metres of height; aimed at from there up to `mid`. */
  hilt?: number;
}

/** The key of a use among what is busy; a hero's or a curio's is its `poseKey`. */
export function propUseKey(use: PropUse): string {
  return propKey(use.list, use.index);
}

/** What a hero is used as, or null. */
function heroUse(h: Hero): PropUseKind | null {
  switch (h.kind) {
    case "hoverboard":
      return "board";
    case "flying-cloud":
      return "cloud";
    case "gun-rack":
    case "gun-bench":
      return "gun";
    case "field-pack":
      return "pack";
    default:
      return null;
  }
}

/** What a curio is used as, or null: a sword in its cradle has no blade to switch. */
function curioUse(c: Curio): PropUseKind | null {
  if (c.kind === "pocket-console") return "handheld";
  if (c.kind === "foam-can") return "can";
  return c.kind === "light-sword" && c.variant > 0 ? "sword" : null;
}

/**
 * Every prop use of the room: its hoverboards, clouds, big guns and field
 * packs, then its lit swords, foam cans and handhelds, then its computer towers. A
 * tower among `computers` reads the room, so Space there is the
 * computer's and the tower is not listed again. The gun on its rack hangs
 * on a wall and is used from its front only; everything else is used from
 * any side.
 */
export function propUsesOf(
  room: RoomSpec,
  computers: readonly ComputerPoint[] = [],
): PropUse[] {
  const uses: PropUse[] = [];
  for (const [index, h] of room.heroes.entries()) {
    const kind = heroUse(h);
    if (kind === null) continue;
    const wall = h.kind === "gun-rack";
    const point = heroPoint(h, wall);
    if (point === null) continue;
    uses.push({ kind, list: "heroes", index, point, wall, mid: null });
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
      ...(kind === "sword" ? { hilt: c.h + SWORD_HILT_MID } : {}),
    });
  }
  const reads = new Set(
    computers.filter((c) => c.list === "props").map((c) => c.index),
  );
  for (const [index, p] of room.props.entries()) {
    if (p.kind !== "designer-tower" || reads.has(index)) continue;
    const point = facingPoint(p.x * CELL, p.y * CELL, p.turn);
    uses.push({
      kind: "tower",
      list: "props",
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
 * (`nearestFaced`), those whose `propUseKey` is in `busy` left out.
 */
export function propFocus(
  uses: readonly PropUse[],
  player: Player,
  busy: ReadonlySet<string>,
): PropUse | null {
  return nearestFaced(
    uses.filter((u) => !busy.has(propUseKey(u))),
    player,
  );
}

/** How near to the view's middle a small thing must be to be looked right at, in radians. */
export const AIM = (8 * Math.PI) / 180;

/** The height of a fixture's or a large prop's middle, in metres: where one looks at it. */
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
 * view's middle, within `AIM` of it and nearer to it than `rival`, the use
 * point of the fixture or the large prop it competes with. It must be in
 * reach like any other (`nearestFaced`) and not `busy`. `eye` is the height
 * the view is drawn from, in metres. A sword is looked at by the nearest
 * point of the line from its hilt to the middle of the whole sword, with
 * its blade in or out.
 *
 * A small thing lies on a terminal's desk, a machine's bench or the gun's,
 * so without this what it lies on would take its Space.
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
    // How high the view passes the thing, kept to the thing's own line.
    const away = Math.hypot(u.point.x - player.x, u.point.z - player.z);
    const seen = eye + Math.tan(player.pitch) * away;
    const at = Math.min(u.mid, Math.max(u.hilt ?? u.mid, seen));
    const off = offView(player, eye, u.point, at);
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
  return heroAfter(room, "hoverboard", index);
}

/**
 * The hero that takes the place of the one of `kind` at `index` once `room`
 * is shown, by the rule of `boardAfter`.
 */
export function heroAfter(
  room: RoomSpec,
  kind: HeroKind,
  index: number,
): number | null {
  if (room.heroes[index]?.kind === kind) return index;
  const first = room.heroes.findIndex((h) => h.kind === kind);
  return first < 0 ? null : first;
}

/** How long a blade takes to come all the way out, and to go in, in seconds. */
export const BLADE_OUT_S = 0.35;
export const BLADE_IN_S = 0.45;

/** The uses that switch their thing between two ends. */
export type SwitchKind = Extract<PropUseKind, "sword" | "can">;

/** The end a thing nobody touched is at, and how long it takes to end 1 and to end 0, in seconds. */
const SWITCHES: Readonly<
  Record<SwitchKind, { start: 0 | 1; up: number; down: number }>
> = {
  /** A blade is out (1) or in (0). */
  sword: { start: 1, up: BLADE_OUT_S, down: BLADE_IN_S },
  /** A can is open (1) or shut (0). */
  can: { start: 0, up: CAN_S, down: CAN_S },
};

/** A thing since it was last switched: heading `to` one end from the place `from` it had `at` that time, in seconds. */
export interface Switched {
  kind: SwitchKind;
  to: 0 | 1;
  from: number;
  at: number;
}

/** Where the thing is between its ends at `seconds`, 0 to 1; there at once when `still`, for reduced motion. */
export function switchAt(
  thing: Switched,
  seconds: number,
  still: boolean,
): number {
  if (still) return thing.to;
  const { up, down } = SWITCHES[thing.kind];
  // A frame can carry a time from just before the press.
  const gone = Math.max(0, seconds - thing.at);
  return thing.to === 1
    ? Math.min(1, thing.from + gone / up)
    : Math.max(0, thing.from - gone / down);
}

/** The thing switched at `seconds`, from where it is; `undefined` is one nobody touched. */
export function flipSwitch(
  kind: SwitchKind,
  thing: Switched | undefined,
  seconds: number,
  still: boolean,
): Switched {
  const { start } = SWITCHES[kind];
  const was = thing ?? { kind, to: start, from: start, at: seconds };
  const to = was.to === 1 ? 0 : 1;
  // Switched at once: the thing is there, and does not run later either.
  return {
    kind,
    to,
    from: still ? to : switchAt(was, seconds, still),
    at: seconds,
  };
}

/** How long the thing moves on after its last switch, in seconds: 0 when that one was at once. */
export function travelLeft(thing: Switched): number {
  const { up, down } = SWITCHES[thing.kind];
  return Math.abs(thing.to - thing.from) * (thing.to === 1 ? up : down);
}

/** Whether the thing is away from the end it starts at, or on its way there. */
export function isSwitched(thing: Switched | undefined): boolean {
  return thing !== undefined && thing.to !== SWITCHES[thing.kind].start;
}

/**
 * The switched things, by curio index in `was`, by their index in `room`:
 * the dark room lays its curios out anew, so a thing is known by what it is
 * and where it stands. One that is no longer there is forgotten.
 */
export function switchesAfter(
  switches: ReadonlyMap<number, Switched>,
  was: RoomSpec,
  room: RoomSpec,
): Map<number, Switched> {
  const after = new Map<number, Switched>();
  for (const [index, thing] of switches) {
    const old = was.curios[index];
    const now = room.curios.findIndex(
      (c) =>
        c.kind === old?.kind &&
        c.variant === old.variant &&
        c.x === old.x &&
        c.y === old.y &&
        c.h === old.h,
    );
    if (now >= 0) after.set(now, thing);
  }
  return after;
}
