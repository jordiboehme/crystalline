/**
 * The cloud's flight, checked on the built model: every vertex of the
 * cloud is moved by the pose as the shader moves it, in every hand-built
 * room with a cloud, and in the canned engrams' rooms with one put in, as
 * they are and under the lowest ceiling the generator makes.
 */

import { describe, expect, it } from "vitest";

import { TICK_HZ } from "../core/loop";
import { roomWithForcedHero } from "../dev/demo";
import { FLOATS_PER_VERTEX } from "../render/geometry";
import { LOOK } from "../render/looks";
import { buildHeroMovers } from "../render/models/heroes";
import { REST_POSE, moverDraw, swungPoint } from "../render/parts";
import {
  CANNED_BRIDGE,
  CANNED_HUB,
  CANNED_WORKSHOP,
  galleryRoom,
  heroHallRoom,
  liftsHallRoom,
  variantsHallRoom,
} from "./canned";
import { heroFootprint, heroLift } from "./footprints";
import { LOWEST_CEILING } from "./heroes";
import { FLIGHT_S, flightPose } from "./flight";
import type { Hero, RoomSpec } from "./types";
import { CELL } from "./units";

const cloudIn = (room: RoomSpec): Hero | undefined =>
  room.heroes.find((h) => h.kind === "flying-cloud");

/** The rooms, each with a cloud in it. */
const ROOMS: [string, RoomSpec, Hero][] = [
  ...[galleryRoom(), heroHallRoom(), liftsHallRoom(), variantsHallRoom()].map(
    (room, i) => [`hand-built ${String(i)}`, room] as const,
  ),
  ...[CANNED_BRIDGE, CANNED_WORKSHOP, CANNED_HUB].map(
    (place) =>
      [
        place.permalink,
        roomWithForcedHero(place, "flying-cloud").room,
      ] as const,
  ),
]
  .flatMap(([name, room]) => [
    [name, room] as const,
    [`${name}, low`, { ...room, ceiling: LOWEST_CEILING }] as const,
  ])
  .flatMap(([name, room]) => {
    const cloud = cloudIn(room);
    if (cloud === undefined) return [];
    // At every turn, and also right in the corner of the hall.
    const box = heroFootprint(cloud);
    const half = Math.max(box.x1 - box.x0, box.z1 - box.z0) / 2 / CELL;
    return [0, 1, 2, 3].flatMap((turn): [string, RoomSpec, Hero][] => [
      [`${name}, turn ${String(turn)}`, room, { ...cloud, turn }],
      [
        `${name}, turn ${String(turn)}, cornered`,
        room,
        {
          ...cloud,
          turn,
          x: room.hall.x0 + half + 0.01,
          y: room.hall.y0 + half + 0.01,
        },
      ],
    ]);
  });

/** Every distinct vertex of the cloud, in world metres at rest. */
function pointsOf(hero: Hero): [number, number, number][] {
  const [mover] = buildHeroMovers(hero, 0, LOOK);
  const { vertices, count } = mover!.mesh;
  const seen = new Map<string, [number, number, number]>();
  for (let i = 0; i < count; i++) {
    const at = i * FLOATS_PER_VERTEX;
    const p = [vertices[at]!, vertices[at + 1]!, vertices[at + 2]!] as [
      number,
      number,
      number,
    ];
    seen.set(p.join(), p);
  }
  return [...seen.values()];
}

/** The cloud's box at `t`, its points moved as the shader does it. */
function boxAt(room: RoomSpec, hero: Hero, points: number[][], t: number) {
  const pivot: [number, number, number] = [
    hero.x * CELL,
    heroLift(hero.kind),
    hero.y * CELL,
  ];
  const draw = moverDraw(
    { part: "prop", slide: [0, 0, 0], pivot, rest: 1, swing: 0 },
    0,
    undefined,
    t,
    flightPose(room, hero, t),
  );
  if (draw === null) return null;
  const lo = [Infinity, Infinity, Infinity];
  const hi = [-Infinity, -Infinity, -Infinity];
  for (const p of points) {
    const q = swungPoint(
      [0, 1, 2].map((i) => pivot[i]! + (p[i]! - pivot[i]!) * draw.scale) as [
        number,
        number,
        number,
      ],
      pivot,
      draw.yaw,
    );
    for (let i = 0; i < 3; i++) {
      const v = q[i]! + draw.offset[i]!;
      lo[i] = Math.min(lo[i]!, v);
      hi[i] = Math.max(hi[i]!, v);
    }
  }
  return { lo, hi };
}

describe("flightPose", () => {
  it("is tried in more than one room", () => {
    expect(ROOMS.length).toBeGreaterThanOrEqual(24);
  });

  it.each(ROOMS)("stays inside %s and over the player", (_name, room, hero) => {
    // Mutations caught: the spiral drawn round the cloud's own place without
    // a look at the walls, a tail through a wall as it turns, a climb into a
    // low ceiling.
    const points = pointsOf(hero);
    const { hall } = room;
    for (let tick = 0; tick < FLIGHT_S * TICK_HZ; tick++) {
      const t = tick / TICK_HZ;
      const box = boxAt(room, hero, points, t);
      expect(box, String(t)).not.toBeNull();
      const { lo, hi } = box!;
      expect(lo[0]).toBeGreaterThanOrEqual(hall.x0 * CELL);
      expect(hi[0]).toBeLessThanOrEqual(hall.x1 * CELL);
      expect(lo[2]).toBeGreaterThanOrEqual(hall.y0 * CELL);
      expect(hi[2]).toBeLessThanOrEqual(hall.y1 * CELL);
      expect(hi[1]).toBeLessThanOrEqual(room.ceiling - 0.3);
      if (t >= 1) expect(lo[1]).toBeGreaterThan(2.1);
    }
  });

  it.each(ROOMS)("flies smoothly in %s", (_name, room, hero) => {
    // Mutation caught: a jump at the start, at the end of the rise, or
    // where the heading passes a full turn.
    let last = REST_POSE;
    for (let tick = 0; tick < FLIGHT_S * TICK_HZ; tick++) {
      const pose = flightPose(room, hero, tick / TICK_HZ)!;
      const moved = Math.hypot(
        ...pose.offset.map((v, i) => v - last.offset[i]!),
      );
      expect(moved).toBeLessThan(0.4);
      expect(Math.abs(pose.yaw - last.yaw)).toBeLessThan(0.35);
      expect(Math.abs(pose.scale - last.scale)).toBeLessThan(0.05);
      if (tick === 0) expect(pose).toEqual(REST_POSE);
      last = pose;
    }
  });

  it("goes up first, then round in a widening spiral, and is small at the end", () => {
    const room = heroHallRoom();
    const hero = cloudIn(room)!;
    const at = (t: number) => flightPose(room, hero, t)!;
    // Straight up for the first second.
    for (const t of [0.3, 0.7, 1]) {
      expect(Math.hypot(at(t).offset[0], at(t).offset[2])).toBeLessThan(0.01);
      expect(at(t).offset[1]).toBeGreaterThan(0);
      expect(at(t).scale).toBeCloseTo(1, 6);
    }
    // Round about: the heading makes a whole turn and more.
    expect(Math.abs(at(4.95).yaw - at(1).yaw)).toBeGreaterThan(2 * Math.PI);
    // Wider: the second half reaches farther than the first.
    const reach = (from: number, to: number) => {
      const xs: number[] = [];
      for (let t = from; t < to; t += 0.05) xs.push(at(t).offset[0]);
      return Math.max(...xs) - Math.min(...xs);
    };
    expect(reach(3, 5)).toBeGreaterThan(reach(1, 3) * 1.3);
    expect(at(4.95).scale).toBeLessThan(0.2);
  });

  it("is over at FLIGHT_S", () => {
    const room = heroHallRoom();
    const hero = cloudIn(room)!;
    expect(FLIGHT_S).toBe(5);
    expect(flightPose(room, hero, 4.99)).not.toBeNull();
    for (const t of [5, 5.01, 1000])
      expect(flightPose(room, hero, t)).toBeNull();
  });
});
