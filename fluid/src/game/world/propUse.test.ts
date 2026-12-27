import { describe, expect, it } from "vitest";

import { poseKey } from "../render/models/common";
import { heroHallRoom } from "./canned";
import { heroFootprint } from "./footprints";
import { REACH } from "./interact";
import { spawnPlayer, type Player } from "./move";
import {
  boardAfter,
  propFocus,
  propUsesOf,
  useKey,
  type PropUse,
} from "./propUse";

const hall = heroHallRoom();
const NONE: ReadonlySet<string> = new Set();

/** A player at (x, z) metres, looking along `yaw` (0 is north). */
const at = (x: number, z: number, yaw = 0): Player => ({
  ...spawnPlayer(hall),
  x,
  z,
  yaw,
});

/** A use at (x, z) facing south, free unless `wall`. */
const useAt = (x: number, z: number, index: number, wall = false): PropUse => ({
  kind: "board",
  list: "heroes",
  index,
  point: { x, z, inward: [0, 1], along: [1, 0] },
  wall,
  mid: null,
});

describe("propUsesOf", () => {
  it("offers every hoverboard at the middle of its floor, from every side", () => {
    // Mutation caught: a board missed after the first one, the use point on
    // the wall side only, another hero offered as a board.
    const first = hall.heroes.findIndex((h) => h.kind === "hoverboard");
    const board = hall.heroes[first]!;
    const room = {
      ...hall,
      heroes: [...hall.heroes, { ...board, x: board.x + 4, turn: 1 }],
    };
    const uses = propUsesOf(room);
    expect(uses.map((u) => u.index)).toEqual([first, hall.heroes.length]);
    for (const u of uses) {
      expect(u).toMatchObject({
        kind: "board",
        list: "heroes",
        wall: false,
        mid: null,
      });
      const box = heroFootprint(room.heroes[u.index]!);
      expect(u.point.x).toBeCloseTo((box.x0 + box.x1) / 2, 9);
      expect(u.point.z).toBeCloseTo((box.z0 + box.z1) / 2, 9);
    }
  });

  it("is empty for a room without one", () => {
    expect(propUsesOf({ ...hall, heroes: [] })).toEqual([]);
  });
});

describe("propFocus", () => {
  it("takes the nearest the player looks at within reach", () => {
    const near = useAt(0, -1, 0);
    const far = useAt(0, -1.8, 1);
    expect(propFocus([far, near], at(0, 0), NONE)).toBe(near);
    expect(propFocus([useAt(0, -REACH - 0.1, 0)], at(0, 0), NONE)).toBeNull();
    expect(propFocus([near], at(0, 0, Math.PI), NONE)).toBeNull();
    expect(propFocus([], at(0, 0), NONE)).toBeNull();
  });

  it("leaves out what is busy, and offers the next one", () => {
    // Mutation caught: a board being ridden offered again in its corner.
    const near = useAt(0, -1, 0);
    const far = useAt(0, -1.8, 1);
    expect(propFocus([near], at(0, 0), new Set([useKey(near)]))).toBeNull();
    expect(propFocus([near, far], at(0, 0), new Set([useKey(near)]))).toBe(far);
  });

  it("uses a thing on a wall from its front only, a free one from any side", () => {
    const behind = at(0, -1, Math.PI);
    expect(propFocus([useAt(0, 0, 0, true)], behind, NONE)).toBeNull();
    expect(propFocus([useAt(0, 0, 0)], behind, NONE)).not.toBeNull();
    expect(propFocus([useAt(0, 0, 0, true)], at(0, 1), NONE)).not.toBeNull();
  });
});

describe("useKey", () => {
  it.each(["heroes", "curios"] as const)("is the pose's key in %s", (list) => {
    const use = { ...useAt(0, 0, 3), list };
    expect(useKey(use)).toBe(poseKey(list, 3));
    expect(useKey(use)).toBe(`${list}:3`);
  });
});

describe("boardAfter", () => {
  const board = hall.heroes.find((h) => h.kind === "hoverboard")!;
  const other = hall.heroes.find((h) => h.kind === "turret")!;
  const room = (...heroes: (typeof board)[]) => ({ ...hall, heroes });

  it("stays on the same board while its place in the list still names one", () => {
    expect(boardAfter(room(board, other, board), 2)).toBe(2);
  });

  it("moves to the first board when the list changed, and is null without one", () => {
    expect(boardAfter(room(other, board), 0)).toBe(1);
    expect(boardAfter(room(other, board), 7)).toBe(1);
    expect(boardAfter(room(other), 0)).toBeNull();
  });
});
