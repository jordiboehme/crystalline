import { describe, expect, it } from "vitest";

import { cannedDeckRoom, galleryRoom, heroHallRoom } from "../../world/canned";
import type { Hero, Prop, RoomSpec } from "../../world/types";
import { DEFRAG_PANE } from "../models/props/rare";
import { SNOW_PANE } from "../models/heroes/screen";
import { roomScreens } from "./place";

const gallery = galleryRoom();
const bare: RoomSpec = { ...gallery, props: [], heroes: [] };

const tower = (variant: number, x: number): Prop => ({
  kind: "designer-tower",
  variant,
  anchor: "floor",
  x,
  y: 4,
  turn: 1,
  seed: 1,
});
const snow = (x: number): Hero => ({
  kind: "snow-screen",
  variant: 0,
  x,
  y: 3,
  turn: 2,
  seed: 1,
});

describe("roomScreens", () => {
  it("finds none in a room whose towers all stand alone", () => {
    // Mutation caught: variant 0, which has no monitor, given a screen.
    expect(roomScreens(bare)).toEqual([]);
    expect(roomScreens({ ...bare, props: [tower(0, 5)] })).toEqual([]);
  });

  it("answers the block map and the snow, each where its carrier stands", () => {
    // Mutation caught: the order following the room (a later layer plan
    // would move), or a place in metres.
    expect(
      roomScreens({
        ...bare,
        props: [tower(0, 1), tower(1, 5)],
        heroes: [snow(7)],
      }),
    ).toEqual([
      {
        id: "defrag",
        key: "screen:defrag",
        x: 5,
        y: 4,
        turn: 1,
        pane: DEFRAG_PANE,
      },
      { id: "snow", key: "screen:snow", x: 7, y: 3, turn: 2, pane: SNOW_PANE },
    ]);
  });

  it("answers one of each at most, the first in the room's order", () => {
    // Mutation caught: two screens under one key, or the last one taken.
    const found = roomScreens({
      ...bare,
      props: [tower(1, 5), tower(1, 9)],
      heroes: [snow(7), snow(2)],
    });
    expect(found.map((s) => [s.id, s.x])).toEqual([
      ["defrag", 5],
      ["snow", 7],
    ]);
  });

  it("finds the canned rooms' screens", () => {
    const ids = (room: RoomSpec) => roomScreens(room).map((s) => s.id);
    expect(ids(gallery)).toEqual(["defrag"]);
    expect(ids(heroHallRoom())).toEqual(["snow"]);
    expect(ids(cannedDeckRoom(0))).toContain("snow");
  });

  it("gives both panes the shape of a tube, four to three", () => {
    // Mutation caught: a pane with its ends swapped, which would face the
    // carrier's back, or one far from the shape the pictures are drawn for.
    for (const p of [DEFRAG_PANE, SNOW_PANE]) {
      const shape = (p.a1 - p.a0) / (p.h1 - p.h0);
      expect(shape).toBeGreaterThan(1.25);
      expect(shape).toBeLessThan(1.4);
      expect(p.d).toBeGreaterThan(0);
    }
  });
});
