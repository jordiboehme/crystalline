import { describe, expect, it } from "vitest";

import { cannedDeckRoom, galleryRoom, heroHallRoom } from "../../world/canned";
import type { Hero, Prop, RoomSpec } from "../../world/types";
import { DEFRAG_PANE } from "../models/props/rare";
import { SNOW_PANE } from "../models/heroes/screen";
import { fpsView, mat4, multiply, perspective, type Vec3 } from "../../gl/math";
import { LOOK } from "../looks";
import { FLOATS_PER_VERTEX, buildRoomMesh } from "../geometry";
import { layerPlan } from "../layers";
import { glassOf, inView, roomScreens } from "./place";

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

/** The corners of the room's own mesh on texture layer `layer`. */
function drawnOn(room: RoomSpec, layer: number): { at: Vec3; normal: Vec3 }[] {
  const { vertices, count } = buildRoomMesh(room, LOOK).static;
  const three = (o: number): Vec3 => [
    vertices[o]!,
    vertices[o + 1]!,
    vertices[o + 2]!,
  ];
  return Array.from({ length: count }, (_, i) => i * FLOATS_PER_VERTEX)
    .filter((o) => vertices[o + 8] === layer)
    .map((o) => ({ at: three(o), normal: three(o + 3) }));
}

describe("glassOf", () => {
  it.each([0, 1, 2, 3])("is where the picture is drawn, at turn %i", (turn) => {
    // Mutation caught: a glass on the other side of its carrier, which is
    // never painted from the front, or one that forgets the carrier's turn.
    const room = { ...bare, heroes: [{ ...snow(7), turn }] };
    const glass = glassOf(roomScreens(room)[0]!);
    const { layer } = layerPlan(room).lookup("screen:snow");
    const drawn = drawnOn(room, layer);
    expect(drawn).toHaveLength(6);
    const near = (p: Vec3, q: Vec3) =>
      Math.hypot(p[0] - q[0], p[1] - q[1], p[2] - q[2]) < 1e-4;
    for (const c of glass.corners)
      expect(
        drawn.some((v) => near(v.at, c)),
        c.join(),
      ).toBe(true);
    for (const v of drawn) expect(near(v.normal, glass.out)).toBe(true);
  });
});

describe("inView", () => {
  const glass = glassOf(roomScreens({ ...bare, heroes: [snow(7)] })[0]!);
  /** From `eye`, looking along `yaw`, in a view as wide as it is tall. */
  const seen = (eye: Vec3, yaw: number) =>
    inView(
      glass,
      eye,
      multiply(
        mat4(),
        perspective(mat4(), Math.PI / 2, 1, 0.02, 200),
        fpsView(mat4(), eye, yaw, 0),
      ),
    );
  const [x, , z] = glass.corners[0]!;

  it("counts from the front only, and from close by too", () => {
    // Mutation caught: the back of the set in view, or a glass that fills
    // the view and has no corner in it left out.
    const towards = Math.atan2(glass.out[0], glass.out[2]);
    const from = (far: number): Vec3 => [
      x + far * glass.out[0],
      1,
      z + far * glass.out[2],
    ];
    expect(seen(from(3), towards)).toBe(true);
    expect(seen(from(0.1), towards)).toBe(true);
    expect(seen(from(3), towards + Math.PI)).toBe(false);
    expect(seen(from(-3), towards + Math.PI)).toBe(false);
  });
});
