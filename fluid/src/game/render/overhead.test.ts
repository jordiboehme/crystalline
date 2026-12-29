/**
 * What hangs over the walkable floor, measured on the built models: the
 * player on the hoverboard has the eye at `EYE_HEIGHT + HOVER_LIFT +
 * HOVER_FLOAT`, higher than on foot, so everything that hangs must leave
 * `CLEAR` metres free.
 */

import { describe, expect, it } from "vitest";

import { airlockRoom } from "../world/airlock";
import {
  CANNED_BRIDGE,
  CANNED_DECK,
  CANNED_DOMAINS,
  CANNED_HANGAR,
  CANNED_HUB,
  CANNED_WORKSHOP,
  galleryRoom,
  heroHallRoom,
  liftsHallRoom,
  variantsHallRoom,
} from "../world/canned";
import { consoleRoom } from "../world/consoleRoom";
import { generateDeck } from "../world/deck";
import { generateRoom } from "../world/generate";
import { LOWEST_CEILING } from "../world/heroes";
import { isFloor } from "../world/layout";
import {
  EYE_HEIGHT,
  HOVER_FLOAT,
  HOVER_LIFT,
  PLAYER_RADIUS,
  blockersFor,
} from "../world/move";
import { PROP_CATALOGUE, PROP_KINDS } from "../world/props";
import type { Box, RoomSpec } from "../world/types";
import { CELL } from "../world/units";
import {
  FLOATS_PER_VERTEX,
  buildRoomMesh,
  type MeshData,
  type V3,
} from "./geometry";
import {
  INSTANCE_FLOATS,
  instanceGroups,
  type InstanceGroup,
} from "./instances";
import { LOOK } from "./looks";
import { placeMesh, positions } from "./modelChecks";
import { buildCurioMesh } from "./models/curios";
import { buildHeroMesh } from "./models/heroes";
import { buildInteriorMesh } from "./models/interior";
import { buildPropMesh } from "./models/props";

/** The free height over every place the player can stand, in metres. */
const CLEAR = 2.1;
/** What starts under this stands on the floor and does not hang. */
const GROUND = 0.3;
/** Nothing higher than this is looked at. */
const HIGH = 2.6;
/** How far apart a triangle is sampled, in metres. */
const SAMPLE = 0.05;

const built = new Map<string, MeshData>();

/** The mesh of one instance group, built once. */
function meshOf(g: InstanceGroup): MeshData {
  const held = built.get(g.key);
  if (held !== undefined) return held;
  const made = (() => {
    switch (g.family) {
      case "prop":
        return buildPropMesh(g.kind, g.variant, LOOK);
      case "hero":
        return buildHeroMesh(g.kind, g.variant, LOOK);
      case "curio":
        return buildCurioMesh(g.kind, g.variant, LOOK);
      case "interior":
        return buildInteriorMesh(g.kind, g.variant, LOOK);
    }
  })();
  built.set(g.key, made);
  return made;
}

/** Everything a room draws at rest, by name, in world space. */
function drawn(room: RoomSpec): [string, MeshData][] {
  const { static: shell, movers } = buildRoomMesh(room, LOOK);
  const out: [string, MeshData][] = [["room", shell]];
  for (const m of movers) out.push([m.key, m.mesh]);
  for (const g of instanceGroups(room)) {
    const mesh = meshOf(g);
    for (let i = 0; i < g.count; i++) {
      const o = i * INSTANCE_FLOATS;
      const [x = 0, y = 0, z = 0, turn = 0] = g.data.subarray(o, o + 4);
      out.push([g.key, placeMesh(mesh, turn % 4, [x, y, z])]);
    }
  }
  return out;
}

/**
 * Where the player can stand in `room`, read cell by cell: `free` at a
 * point, and `covered` for a triangle whose corners all lie in the reach of
 * one solid, where nobody stands. A box grown by the player's radius is
 * convex, so the whole triangle then lies in it, and the sampling skips it
 * (most of a room's models, and its walls).
 */
function standing(room: RoomSpec): {
  free: (x: number, z: number) => boolean;
  covered: (corners: readonly V3[]) => boolean;
} {
  const byCell = new Map<string, Box[]>();
  const reach = (v: number) => Math.floor(v / CELL);
  const add = (b: Box) => {
    for (
      let y = reach(b.z0 - PLAYER_RADIUS);
      y <= reach(b.z1 + PLAYER_RADIUS);
      y++
    )
      for (
        let x = reach(b.x0 - PLAYER_RADIUS);
        x <= reach(b.x1 + PLAYER_RADIUS);
        x++
      ) {
        const key = `${String(x)},${String(y)}`;
        byCell.set(key, [...(byCell.get(key) ?? []), b]);
      }
  };
  for (const b of blockersFor(room)) add(b);
  for (let y = -1; y <= room.depth; y++)
    for (let x = -1; x <= room.width; x++)
      if (!isFloor(room.grid, x, y))
        add({
          x0: x * CELL,
          x1: (x + 1) * CELL,
          z0: y * CELL,
          z1: (y + 1) * CELL,
        });
  const near = (x: number, z: number) =>
    byCell.get(`${String(reach(x))},${String(reach(z))}`) ?? [];
  const blocks = (b: Box, x: number, z: number) =>
    Math.hypot(
      x - Math.max(b.x0, Math.min(x, b.x1)),
      z - Math.max(b.z0, Math.min(z, b.z1)),
    ) < PLAYER_RADIUS;
  return {
    free: (x, z) =>
      isFloor(room.grid, reach(x), reach(z)) &&
      !near(x, z).some((b) => blocks(b, x, z)),
    covered: (corners) =>
      near(corners[0]![0], corners[0]![2]).some((b) =>
        corners.every(([x, , z]) => blocks(b, x, z)),
      ),
  };
}

/**
 * The lowest point from `GROUND` to `HIGH` that hangs over a place the
 * player can stand, and what it belongs to ("nothing" at `HIGH` when there
 * is none): every triangle sampled every `SAMPLE`
 * metres, so a thin cable counts as a wide duct does.
 */
function lowestOverhead(room: RoomSpec): { what: string; at: V3 } {
  const { free, covered } = standing(room);
  let what = "nothing";
  let at: V3 = [0, HIGH, 0];
  for (const [name, mesh] of drawn(room)) {
    const v = mesh.vertices;
    const corner = (i: number): V3 => {
      const o = i * FLOATS_PER_VERTEX;
      return [v[o] ?? NaN, v[o + 1] ?? NaN, v[o + 2] ?? NaN];
    };
    for (let i = 0; i < mesh.count; i += 3) {
      const [p, q, r] = [corner(i), corner(i + 1), corner(i + 2)];
      if (Math.max(p[1], q[1], r[1]) < GROUND) continue;
      if (Math.min(p[1], q[1], r[1]) >= at[1]) continue;
      if (covered([p, q, r])) continue;
      const side = (a: V3, b: V3) =>
        Math.hypot(a[0] - b[0], a[1] - b[1], a[2] - b[2]);
      const n = Math.max(
        1,
        Math.ceil(Math.max(side(p, q), side(q, r), side(r, p)) / SAMPLE),
      );
      for (let a = 0; a <= n; a++)
        for (let b = 0; a + b <= n; b++) {
          const mix = (k: 0 | 1 | 2) =>
            (p[k] * a + q[k] * b + r[k] * (n - a - b)) / n;
          const y = mix(1);
          if (y < GROUND || y >= at[1]) continue;
          const [x, z] = [mix(0), mix(2)];
          if (!free(x, z)) continue;
          what = name;
          at = [x, y, z];
        }
    }
  }
  return { what, at };
}

/** The hand-built rooms, and generated ones at the lowest ceiling. */
function rooms(): [string, RoomSpec][] {
  const low = { salience: 0 };
  return [
    ["gallery", galleryRoom()],
    ["hero hall", heroHallRoom()],
    ["lifts hall", liftsHallRoom()],
    ["variants hall", variantsHallRoom()],
    ["console room", consoleRoom()],
    ["airlock", airlockRoom({ domains: CANNED_DOMAINS, here: null })],
    ["deck", generateDeck(CANNED_DECK, 0)],
    ["hangar", generateDeck(CANNED_HANGAR, 0)],
    ...["manifest", "decision", "runbook", "reference", "guide"].flatMap(
      (type): [string, RoomSpec][] => [
        [
          `bridge, ${type}`,
          generateRoom({ ...CANNED_BRIDGE, ...low, type, status: "archived" }),
        ],
        [
          `workshop, ${type}`,
          generateRoom({ ...CANNED_WORKSHOP, ...low, type, status: "draft" }),
        ],
      ],
    ),
    ["hub", generateRoom({ ...CANNED_HUB, ...low })],
  ];
}

describe("the way over the player's head on the board", () => {
  it("keeps the eye under CLEAR, with a hand's width to spare", () => {
    expect(EYE_HEIGHT + HOVER_LIFT + HOVER_FLOAT).toBeLessThanOrEqual(
      CLEAR - 0.1,
    );
  });

  it("hangs nothing under 2.1 m over any place the player can stand", () => {
    // Mutation caught: a duct, a cable, a pipe run, a sign, a gantry beam or
    // a floating prop hung lower, or a footprint that leaves part of its
    // model over open floor.
    const seen = new Set<string>();
    let lowest = Infinity;
    let named = "";
    for (const [name, room] of rooms()) {
      for (const p of room.props) seen.add(p.kind);
      const { what, at } = lowestOverhead(room);
      expect(at[1], `${name}: ${what} at ${at.join(", ")}`).toBeGreaterThan(
        CLEAR,
      );
      if (at[1] < lowest) [lowest, named] = [at[1], what];
    }
    // Every kind that hangs was in one of the rooms.
    for (const kind of PROP_KINDS)
      if (PROP_CATALOGUE[kind].anchor === "ceiling")
        expect(seen.has(kind), kind).toBe(true);
    // The lowest of all is the question block, at its lift.
    expect(named).toBe("hero:question-block:0");
    expect(lowest).toBeCloseTo(2.3, 3);
  }, 60_000);

  it("finds what hangs too low", () => {
    // The check above, on a room whose ceiling came down half a metre and
    // on a hall whose question block sank to the player's eyes.
    const room = generateRoom({ ...CANNED_BRIDGE, salience: 0 });
    expect(room.ceiling).toBe(LOWEST_CEILING);
    const sunk = lowestOverhead({ ...room, ceiling: LOWEST_CEILING - 0.5 });
    expect(sunk.what).toContain("ceiling-tray");
    expect(sunk.at[1]).toBeLessThan(CLEAR);
    const block = heroHallRoom().heroes.find(
      (h) => h.kind === "question-block",
    );
    if (block === undefined) throw new Error("no question block");
    // A curio hung in the air over open floor, off every surface.
    const hung = lowestOverhead({
      ...heroHallRoom(),
      curios: [
        {
          ...heroHallRoom().curios[0]!,
          x: block.x,
          y: block.y,
          h: 1.9,
        },
      ],
    });
    expect(hung.what).toContain("curio");
    expect(hung.at[1]).toBeCloseTo(1.9, 1);
  });

  it("hangs every ceiling prop clear at the lowest ceiling, and keeps every wall prop within the player's reach of its wall", () => {
    for (const kind of PROP_KINDS) {
      const { anchor, variants } = PROP_CATALOGUE[kind];
      if (anchor === "floor") continue;
      for (let v = 0; v < variants; v++) {
        const points = positions(buildPropMesh(kind, v, LOOK));
        expect(points.length, kind).toBeGreaterThan(0);
        if (anchor === "ceiling") {
          const drop = Math.min(...points.map((p) => p[1]));
          expect(LOWEST_CEILING + drop, kind).toBeGreaterThan(CLEAR);
        } else {
          // A turn 0 prop hangs on a south wall and stands out north. Its
          // eye never gets nearer to a wall than the player's circle lets it.
          const out = Math.max(
            ...points.filter((p) => p[1] < CLEAR).map((p) => -p[2]),
          );
          expect(out, kind).toBeLessThan(PLAYER_RADIUS);
        }
      }
    }
  });
});
