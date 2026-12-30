import { describe, expect, it } from "vitest";

import { poseKey } from "../render/models/common";
import { HILT, SWORD } from "../render/models/curios/gear";
import {
  CANNED_WORKSHOP as galleryPlace,
  galleryRoom,
  heroHallRoom,
} from "./canned";
import { curioBox, curioMid, SWORD_HILT_MID } from "./curios";
import { heroFootprint } from "./footprints";
import { REACH, type WallPoint } from "./interact";
import { EYE_HEIGHT, spawnPlayer, type Player } from "./move";
import {
  AIM,
  BLADE_IN_S,
  BLADE_OUT_S,
  aimedUse,
  boardAfter,
  flipSwitch,
  heroAfter,
  promptOf,
  propFocus,
  propUsesOf,
  propUseKey,
  switchAt,
  travelLeft,
  switchesAfter,
  type PropUse,
  type PropUseKind,
} from "./propUse";
import { CAN_S } from "../timing";
import { CELL } from "./units";
import { computersOf, facingPoint } from "./reading";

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
const placedUse = (
  x: number,
  z: number,
  index: number,
  wall = false,
): PropUse => ({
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
    const others = hall.heroes.map((h) =>
      ["flying-cloud", "gun-rack", "gun-bench", "field-pack"].includes(h.kind)
        ? { ...h, kind: "turret" as const }
        : h,
    );
    const room = {
      ...hall,
      heroes: [...others, { ...board, x: board.x + 4, turn: 1 }],
      curios: [],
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

  it("offers the flying cloud from every side, at the middle of its floor", () => {
    // Mutation caught: the cloud listed as a board, or left out.
    const uses = propUsesOf({ ...hall, curios: [] });
    const clouds = uses.filter((u) => u.kind === "cloud");
    expect(clouds.map((u) => hall.heroes[u.index]!.kind)).toEqual([
      "flying-cloud",
    ]);
    const [u] = clouds;
    expect(u).toMatchObject({ list: "heroes", wall: false, mid: null });
    const box = heroFootprint(hall.heroes[u!.index]!);
    expect(u!.point.x).toBeCloseTo((box.x0 + box.x1) / 2, 9);
    expect(u!.point.z).toBeCloseTo((box.z0 + box.z1) / 2, 9);
  });

  it("lists the lit swords and the handhelds at their middle", () => {
    // Mutations caught: the sword without a blade given a use, the green
    // one missed, the middle taken as the surface under the thing.
    const { curios } = galleryRoom();
    const sword = curios.findIndex((c) => c.kind === "light-sword");
    const handheld = curios.findIndex((c) => c.kind === "pocket-console");
    const room = {
      ...hall,
      heroes: [],
      curios: [
        { ...curios[sword]!, variant: 0 },
        { ...curios[sword]!, variant: 1 },
        { ...curios[sword]!, variant: 2 },
        curios[handheld]!,
        curios.find((c) => c.kind === "green-pistol")!,
      ],
    };
    const uses = propUsesOf(room);
    expect(uses.map((u) => [u.kind, u.index])).toEqual([
      ["sword", 1],
      ["sword", 2],
      ["handheld", 3],
    ]);
    for (const u of uses) {
      const c = room.curios[u.index]!;
      const box = curioBox(c);
      expect(u).toMatchObject({ list: "curios", wall: false });
      expect(u.mid).toBe(curioMid(c));
      expect(u.point.x).toBeCloseTo((box.x0 + box.x1) / 2, 9);
      expect(u.point.z).toBeCloseTo((box.z0 + box.z1) / 2, 9);
    }
  });

  it("is empty for a room without any", () => {
    expect(propUsesOf({ ...hall, heroes: [], curios: [] })).toEqual([]);
  });
});

describe("the packs' and the towers' uses", () => {
  const pack = (variant: number) => ({
    ...hall.heroes[0]!,
    kind: "field-pack" as const,
    variant,
    x: 10,
    y: 10,
    turn: 1,
  });
  const tower = {
    kind: "designer-tower" as const,
    variant: 0,
    anchor: "floor" as const,
    x: 4,
    y: 6,
    turn: 1,
    seed: 1,
  };
  const other = { ...tower, kind: "crate" as const };
  const room = { ...hall, heroes: [], curios: [], decor: [], props: [] };

  it("offers the pack in both variants, from every side", () => {
    // Mutation caught: one variant left out, or the pack used from its front.
    const uses = propUsesOf({ ...room, heroes: [pack(0), pack(1)] });
    expect(uses).toMatchObject([
      { kind: "pack", list: "heroes", index: 0, wall: false, mid: null },
      { kind: "pack", list: "heroes", index: 1, wall: false, mid: null },
    ]);
    const box = heroFootprint(pack(0));
    expect(uses[0]!.point.x).toBeCloseTo((box.x0 + box.x1) / 2, 9);
    expect(uses[0]!.point.z).toBeCloseTo((box.z0 + box.z1) / 2, 9);
  });

  it("offers a tower at the point a computer has", () => {
    // Mutation caught: the tower missed, or at another point than where it
    // reads the room from.
    const uses = propUsesOf({ ...room, props: [other, tower] });
    expect(uses).toEqual([
      {
        kind: "tower",
        list: "props",
        index: 1,
        point: facingPoint(4 * CELL, 6 * CELL, 1),
        wall: false,
        mid: null,
      },
    ]);
  });

  it("leaves out a tower that reads the room, so it is offered once", () => {
    // Mutation caught: the same tower as a prop use and as a computer, which
    // would put it before every other computer and lose its reading.
    const built = { ...room, title: "T", props: [tower, { ...tower, x: 8 }] };
    const computers = computersOf(built, galleryPlace);
    expect(computers).toHaveLength(2);
    expect(propUsesOf(built, computers)).toEqual([]);
    expect(propUsesOf(built, computers.slice(1)).map((u) => u.index)).toEqual([
      0,
    ]);
    // Another list's computer at the same index takes no tower away.
    const laptop = { ...computers[0]!, list: "curios" as const };
    expect(propUsesOf(built, [laptop]).map((u) => u.index)).toEqual([0, 1]);
  });

  it("says what each does", () => {
    expect(promptOf("pack")).toBe("SPACE POWER");
    expect(promptOf("tower")).toBe("SPACE START");
    expect(promptOf("handheld")).toBe("SPACE START");
  });
});

describe("propFocus", () => {
  it("takes the nearest the player looks at within reach", () => {
    const near = placedUse(0, -1, 0);
    const far = placedUse(0, -1.8, 1);
    expect(propFocus([far, near], at(0, 0), NONE)).toBe(near);
    expect(
      propFocus([placedUse(0, -REACH - 0.1, 0)], at(0, 0), NONE),
    ).toBeNull();
    expect(propFocus([near], at(0, 0, Math.PI), NONE)).toBeNull();
    expect(propFocus([], at(0, 0), NONE)).toBeNull();
  });

  it("leaves out what is busy, and offers the next one", () => {
    // Mutation caught: a board being ridden offered again in its corner.
    const near = placedUse(0, -1, 0);
    const far = placedUse(0, -1.8, 1);
    expect(propFocus([near], at(0, 0), new Set([propUseKey(near)]))).toBeNull();
    expect(propFocus([near, far], at(0, 0), new Set([propUseKey(near)]))).toBe(
      far,
    );
  });

  it("uses a thing on a wall from its front only, a free one from any side", () => {
    const behind = at(0, -1, Math.PI);
    expect(propFocus([placedUse(0, 0, 0, true)], behind, NONE)).toBeNull();
    expect(propFocus([placedUse(0, 0, 0)], behind, NONE)).not.toBeNull();
    expect(
      propFocus([placedUse(0, 0, 0, true)], at(0, 1), NONE),
    ).not.toBeNull();
  });
});

describe("aimedUse", () => {
  /** A small thing at (x, z), its middle at 0.85 m. */
  const small = (x: number, z: number, index = 0): PropUse => ({
    ...placedUse(x, z, index),
    kind: "handheld",
    list: "curios",
    mid: 0.85,
  });
  /** A player at the origin with the view `off` radians under the middle of `u`. */
  const aim = (u: PropUse, off = 0, eye = EYE_HEIGHT): Player => ({
    ...at(0, 0, Math.atan2(-u.point.x, -u.point.z)),
    pitch: Math.atan2(u.mid! - eye, Math.hypot(u.point.x, u.point.z)) - off,
  });
  const wall = (z: number): WallPoint => placedUse(0, z, 0).point;
  const thing = small(0, -1.5);

  it("takes a thing within AIM of the view's middle, up or down and sideways", () => {
    // Mutation caught: the pitch left out, or its sign turned round.
    for (const eye of [EYE_HEIGHT, 1.95])
      for (const sign of [1, -1]) {
        const seen = (off: number) =>
          aimedUse([thing], aim(thing, off * sign, eye), eye, null, NONE);
        expect(seen(0)).toBe(thing);
        expect(seen(AIM - 1e-6)).toBe(thing);
        expect(seen(AIM + 1e-6)).toBeNull();
        const aside = { ...aim(thing, 0, eye), yaw: sign * AIM * 2 };
        expect(aimedUse([thing], aside, eye, null, NONE)).toBeNull();
      }
    expect(aimedUse([thing], at(0, 0), EYE_HEIGHT, null, NONE)).toBeNull();
  });

  it("goes by the eye it is given", () => {
    // Mutation caught: the eye of a walker taken for a rider's.
    expect(
      aimedUse([thing], aim(thing, 0, 1.95), EYE_HEIGHT, null, NONE),
    ).toBeNull();
  });

  it("leaves the wall behind it to whoever looks nearer to that", () => {
    // The fixture's point is 1.3 m up. A blade as high as that, a little to
    // the side: which of the two is nearer to the view decides, within AIM.
    const blade: PropUse = { ...small(0.15, -1.5), kind: "sword", mid: 1.3 };
    const rival = wall(-1.5);
    const pitch = Math.atan2(1.3 - EYE_HEIGHT, 1.5);
    const look = (x: number) => ({ ...at(0, 0, Math.atan2(-x, 1.5)), pitch });
    const seen = (x: number, against: WallPoint | null) =>
      aimedUse([blade], look(x), EYE_HEIGHT, against, NONE);
    expect(seen(0.05, null)).toBe(blade);
    expect(seen(0.05, rival)).toBeNull();
    expect(seen(0.1, rival)).toBe(blade);
  });

  it("takes the one nearest to the view's middle, not the nearest one", () => {
    const near = small(0.15, -1.4, 1);
    expect(aimedUse([near, thing], aim(thing), EYE_HEIGHT, null, NONE)).toBe(
      thing,
    );
    expect(aimedUse([thing, near], aim(near), EYE_HEIGHT, null, NONE)).toBe(
      near,
    );
  });

  it("never takes what is busy, large or out of reach", () => {
    const seen = (u: PropUse, busy = NONE) =>
      aimedUse([u], aim({ ...u, mid: 0.85 }), EYE_HEIGHT, null, busy);
    expect(seen(thing, new Set([propUseKey(thing)]))).toBeNull();
    expect(seen({ ...thing, mid: null })).toBeNull();
    expect(seen(small(0, -REACH - 0.01))).toBeNull();
    expect(seen(small(0, -REACH + 0.01))).not.toBeNull();
  });

  it("takes a sword anywhere between its hilt and its middle", () => {
    // Mutations caught: only the middle of the whole sword aimed at, or only
    // the two ends, with a gap between them where nothing is offered.
    const plain: PropUse = { ...small(0, -1.1), kind: "sword", mid: 1.35 };
    const sword: PropUse = { ...plain, hilt: 0.945 };
    const seen = (height: number, use: PropUse = sword) =>
      aimedUse([use], aim({ ...use, mid: height }), EYE_HEIGHT, null, NONE);
    expect(seen(1.35)).toBe(sword);
    expect(seen(0.945)).toBe(sword);
    expect(seen(0.845)).toBe(sword);
    for (let h = 0.945; h < 1.35; h += 0.01) expect(seen(h)).toBe(sword);
    expect(seen(0.945, plain)).toBeNull();
    // Under the hilt's own cone of AIM there is nothing.
    expect(seen(0.6)).toBeNull();
  });
});

describe("promptOf", () => {
  const KINDS = Object.keys({
    board: true,
    cloud: true,
    sword: true,
    gun: true,
    pack: true,
    tower: true,
    handheld: true,
    can: true,
  } satisfies Record<PropUseKind, true>) as PropUseKind[];

  it("has words of its own for every kind there is", () => {
    // Mutation caught: a kind left with the placeholder prompt.
    for (const kind of KINDS)
      expect(promptOf(kind), kind).toMatch(/^SPACE (?!USE$)[A-Z ]+$/);
    expect(promptOf("cloud")).toBe("SPACE SEND OFF");
  });

  it("says what the next press does to a blade", () => {
    expect(promptOf("sword")).toBe("SPACE RETRACT");
    expect(promptOf("sword", true)).toBe("SPACE EXTEND");
  });

  it("says what the next press does to a can", () => {
    // Mutation caught: the two words the wrong way round.
    expect(promptOf("can")).toBe("SPACE OPEN");
    expect(promptOf("can", true)).toBe("SPACE CLOSE");
  });
});

describe("propUseKey", () => {
  it.each(["heroes", "curios"] as const)("is the pose's key in %s", (list) => {
    const use = { ...placedUse(0, 0, 3), list };
    expect(propUseKey(use)).toBe(poseKey(list, 3));
    expect(propUseKey(use)).toBe(`${list}:3`);
  });
});

describe("a blade", () => {
  it("goes in and comes out in its own time, evenly, and stays there", () => {
    // Mutation caught: the two times swapped, or a stretch past its ends.
    const inward = flipSwitch("sword", undefined, 10, false);
    expect(inward.to).toBe(0);
    expect(switchAt(inward, 10, false)).toBe(1);
    expect(switchAt(inward, 9.99, false)).toBe(1);
    expect(switchAt(inward, 10 + BLADE_IN_S / 2, false)).toBeCloseTo(0.5);
    expect(switchAt(inward, 10 + BLADE_IN_S, false)).toBeCloseTo(0);
    expect(switchAt(inward, 99, false)).toBe(0);
    const outward = flipSwitch("sword", inward, 20, false);
    expect(outward.to).toBe(1);
    expect(switchAt(outward, 20, false)).toBe(0);
    expect(switchAt(outward, 20 + BLADE_OUT_S / 2, false)).toBeCloseTo(0.5);
    expect(switchAt(outward, 99, false)).toBe(1);
    expect([BLADE_OUT_S, BLADE_IN_S]).toEqual([0.35, 0.45]);
  });

  it("turns round from where it is", () => {
    // Mutation caught: a second press that starts at one of the ends.
    const inward = flipSwitch("sword", undefined, 0, false);
    const back = flipSwitch("sword", inward, BLADE_IN_S / 3, false);
    expect(back.to).toBe(1);
    expect(switchAt(back, BLADE_IN_S / 3, false)).toBeCloseTo(2 / 3);
    // A third of the way is left, so it takes a third of the time.
    const end = BLADE_IN_S / 3 + BLADE_OUT_S / 3;
    expect(switchAt(back, end - 0.01, false)).toBeLessThan(1);
    expect(switchAt(back, end + 1e-9, false)).toBe(1);
  });

  it("switches at once when asked to keep still", () => {
    const inward = flipSwitch("sword", undefined, 5, true);
    expect(switchAt(inward, 5, true)).toBe(0);
    expect(switchAt(flipSwitch("sword", inward, 5, true), 5, true)).toBe(1);
  });

  it("is at its end for good when switched at once", () => {
    // Mutation caught: a blade that runs after all once the setting is off.
    const inward = flipSwitch("sword", undefined, 5, true);
    expect(switchAt(inward, 5, false)).toBe(0);
    const outward = flipSwitch("sword", inward, 6, true);
    expect(switchAt(outward, 6, false)).toBe(1);
  });
});

describe("a foam can", () => {
  it("starts shut, opens and shuts in 0.9 s, and stays there", () => {
    // Mutation caught: a can that starts open as a blade starts out, or one
    // that takes a blade's time.
    expect(CAN_S).toBe(0.9);
    const opening = flipSwitch("can", undefined, 10, false);
    expect(opening.to).toBe(1);
    expect(switchAt(opening, 10, false)).toBe(0);
    expect(switchAt(opening, 10 + CAN_S / 3, false)).toBeCloseTo(1 / 3);
    expect(switchAt(opening, 99, false)).toBe(1);
    const shutting = flipSwitch("can", opening, 20, false);
    expect(shutting.to).toBe(0);
    expect(switchAt(shutting, 20 + CAN_S / 3, false)).toBeCloseTo(2 / 3);
    expect(switchAt(shutting, 99, false)).toBe(0);
  });

  it("turns round from where it is, and is there at once when still", () => {
    const opening = flipSwitch("can", undefined, 0, false);
    const back = flipSwitch("can", opening, CAN_S / 3, false);
    expect(back.to).toBe(0);
    expect(switchAt(back, CAN_S / 3, false)).toBeCloseTo(1 / 3);
    expect(switchAt(back, (2 * CAN_S) / 3 + 1e-9, false)).toBeCloseTo(0);
    const still = flipSwitch("can", undefined, 5, true);
    expect(switchAt(still, 5, true)).toBe(1);
    expect(switchAt(still, 5, false)).toBe(1);
  });

  it("says how long it still moves after a press", () => {
    // Mutation caught: the whole 0.9 s after a press midway, or after one
    // that changed it at once.
    const opening = flipSwitch("can", undefined, 0, false);
    expect(travelLeft(opening)).toBeCloseTo(CAN_S);
    expect(
      travelLeft(flipSwitch("can", opening, CAN_S / 3, false)),
    ).toBeCloseTo(CAN_S / 3);
    expect(travelLeft(flipSwitch("can", undefined, 0, true))).toBe(0);
  });

  it("is used from any side, at its middle", () => {
    const can = hall.curios.find((c) => c.kind === "foam-can")!;
    const uses = propUsesOf({ ...hall, heroes: [], props: [], curios: [can] });
    expect(uses).toMatchObject([
      { kind: "can", list: "curios", index: 0, wall: false },
    ]);
    expect(uses[0]!.mid).toBe(curioMid(can));
  });
});

describe("switchesAfter", () => {
  const lit = galleryRoom().curios.find(
    (c) => c.kind === "light-sword" && c.variant > 0,
  )!;
  const other = { ...lit, x: lit.x + 1 };
  const room = (...curios: (typeof lit)[]) => ({ ...hall, curios });

  it("follows a sword to its new place in the list, and forgets one that is not there", () => {
    // Mutation caught: the switch kept by index, so another sword's blade is
    // in after the dark room laid its curios out anew.
    const drawn = flipSwitch("sword", undefined, 1, false);
    const blades = new Map([[0, drawn]]);
    const after = (...curios: (typeof lit)[]) => [
      ...switchesAfter(blades, room(lit), room(...curios)),
    ];
    expect(after(lit)).toEqual([[0, drawn]]);
    expect(after(other, { ...lit, seed: 9 })).toEqual([[1, drawn]]);
    expect(after(other)).toEqual([]);
    expect(after({ ...lit, variant: 0 })).toEqual([]);
    expect(after({ ...lit, h: lit.h + 0.2 })).toEqual([]);
  });
});

describe("heroAfter", () => {
  it("finds a cloud again by its place, else the first, like a board", () => {
    const cloud = hall.heroes.find((h) => h.kind === "flying-cloud")!;
    const board = hall.heroes.find((h) => h.kind === "hoverboard")!;
    const room = { ...hall, heroes: [board, cloud, cloud] };
    expect(heroAfter(room, "flying-cloud", 2)).toBe(2);
    expect(heroAfter(room, "flying-cloud", 0)).toBe(1);
    expect(
      heroAfter({ ...hall, heroes: [board] }, "flying-cloud", 0),
    ).toBeNull();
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

describe("a sword's hilt", () => {
  it("is aimed at in the middle of the model's hilt, on its stand", () => {
    // Mutation caught: a height that drifts from what is drawn.
    expect(SWORD_HILT_MID).toBeCloseTo(SWORD.standBase + HILT.length / 2, 9);
  });

  it("is part of a lit sword's use alone", () => {
    for (const u of propUsesOf(galleryRoom())) {
      const c = u.list === "curios" ? galleryRoom().curios[u.index]! : null;
      expect(u.hilt).toBe(
        u.kind === "sword" ? c!.h + SWORD_HILT_MID : undefined,
      );
    }
  });
});

describe("the big gun's uses", () => {
  const gun = (kind: "gun-rack" | "gun-bench", turn: number) => ({
    ...hall.heroes[0]!,
    kind,
    variant: 0,
    x: 10,
    y: 10,
    turn,
  });
  const usesOf = (...heroes: ReturnType<typeof gun>[]) =>
    propUsesOf({ ...hall, heroes, curios: [] });

  it("fires at the rack on the wall and at the bench", () => {
    // Mutation caught: one of the two heroes left out.
    expect(usesOf(gun("gun-rack", 0), gun("gun-bench", 0))).toMatchObject([
      { kind: "gun", list: "heroes", index: 0, wall: true, mid: null },
      { kind: "gun", list: "heroes", index: 1, wall: false, mid: null },
    ]);
  });

  it.each([0, 1, 2, 3])(
    "is at the rack's front and the bench's middle (turn %i)",
    (turn) => {
      // Mutation caught: the rack used from behind, through its wall, or the
      // bench from its front only.
      for (const [kind, fromBehind] of [
        ["gun-rack", false],
        ["gun-bench", true],
      ] as const) {
        const [use] = usesOf(gun(kind, turn));
        const { x, z, inward } = use!.point;
        const standing = (out: number) =>
          at(
            x + inward[0] * out,
            z + inward[1] * out,
            Math.atan2(inward[0] * out, inward[1] * out),
          );
        expect(propFocus([use!], standing(1), NONE)).toBe(use);
        expect(propFocus([use!], standing(-1), NONE)).toBe(
          fromBehind ? use : null,
        );
      }
    },
  );

  it("offers to fire", () => {
    expect(promptOf("gun")).toBe("SPACE FIRE");
  });
});
