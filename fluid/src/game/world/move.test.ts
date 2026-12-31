import { describe, expect, it } from "vitest";

import { createRng } from "../core/seed";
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
} from "./canned";
import { airlockRoom } from "./airlock";
import { generateDeck } from "./deck";
import {
  INTERIOR_CATALOGUE,
  consoleRoom,
  interiorFootprint,
} from "./consoleRoom";
import {
  FIXTURE_DEPTH,
  FIXTURE_WIDTH,
  FOOTPRINTS,
  decorFootprint,
  footprintOf,
  heroFootprint,
  propFootprint,
} from "./footprints";
import { generateRoom } from "./generate";
import { BAY, isFloor } from "./layout";
import {
  HOVER_FACTOR,
  HOVER_FLOAT,
  HOVER_LIFT,
  HOVER_PERIOD_S,
  HOVER_RISE_S,
  HOVER_RUN_FACTOR,
  MAX_PITCH,
  ON_FOOT,
  PLAYER_RADIUS,
  RUN_FACTOR,
  blockersFor,
  HEAVY_FACTOR,
  freeSpot,
  headBob,
  hoverEye,
  lookDelta,
  spawnPlayer,
  stepPlayer,
  stepRideEye,
  type Intent,
  type Player,
  type RideEye,
} from "./move";
import { wallAnchor } from "./sites";
import type { Box, Decor, Hero, Prop, RoomSpec } from "./types";
import { CELL } from "./units";

const room = generateRoom(CANNED_BRIDGE);
const blockers = blockersFor(room);
const idle: Intent = {
  forward: 0,
  strafe: 0,
  turn: 0,
  lookDx: 0,
  lookDy: 0,
  run: false,
};

function run(p: Player, intent: Intent, ticks: number) {
  let q = p;
  for (let i = 0; i < ticks; i++) q = stepPlayer(q, intent, room, blockers);
  return q;
}

/** Steps until `stop` is true or 2000 ticks pass, whichever comes first. */
function walkUntil(p: Player, intent: Intent, stop: (q: Player) => boolean) {
  let q = p;
  for (let i = 0; i < 2000 && !stop(q); i++) {
    q = stepPlayer(q, intent, room, blockers);
  }
  return q;
}

describe("spawnPlayer", () => {
  it("stands in the middle of the entrance cell, facing north", () => {
    const p = spawnPlayer(room);
    expect(p.x).toBeCloseTo((room.spawn.x + 0.5) * CELL);
    expect(p.z).toBeCloseTo((room.spawn.y + 0.5) * CELL);
    expect(p.yaw).toBe(0);
  });
});

describe("stepPlayer", () => {
  it("walks north when forward is held", () => {
    const p = spawnPlayer(room);
    const q = run(p, { ...idle, forward: 1 }, 10);
    expect(q.z).toBeLessThan(p.z);
    expect(q.x).toBeCloseTo(p.x, 3);
  });

  it("gets up to speed quickly and stops quickly (little inertia)", () => {
    const p = spawnPlayer(room);
    const moving = run(p, { ...idle, forward: 1 }, 6);
    expect(Math.hypot(moving.vx, moving.vz)).toBeGreaterThan(5);
    const stopped = run(moving, idle, 6);
    expect(Math.hypot(stopped.vx, stopped.vz)).toBeLessThan(0.5);
  });

  it("never leaves the room however long it walks", () => {
    let p = spawnPlayer(room);
    for (const dir of [
      { forward: 1 },
      { strafe: 1 },
      { forward: -1 },
      { strafe: -1 },
    ]) {
      p = run(p, { ...idle, ...dir }, 400);
      expect(p.x).toBeGreaterThanOrEqual(PLAYER_RADIUS - 1e-6);
      expect(p.x).toBeLessThanOrEqual(room.width * CELL - PLAYER_RADIUS + 1e-6);
      expect(p.z).toBeGreaterThanOrEqual(PLAYER_RADIUS - 1e-6);
      expect(p.z).toBeLessThanOrEqual(room.depth * CELL - PLAYER_RADIUS + 1e-6);
    }
  });

  it("does not walk through a fixture", () => {
    // A straight walk up the spawn column never meets a fixture (every
    // terminal and machine sits off to the side), so this drives the player
    // sideways into one of each kind instead: north to a fixture's depth,
    // then into its wall. The target box comes straight from the room's own
    // fixtures via `footprintOf`, not from `blockers`, so this stays a live
    // check of `stepPlayer`'s collision even if `blockersFor` broke.
    const terminalFixture = room.fixtures.find((f) => f.kind === "terminal");
    const machineFixture = room.fixtures.find((f) => f.kind === "machine");
    if (!terminalFixture || !machineFixture) {
      throw new Error(
        "the canned room has no terminal or machine to walk into",
      );
    }

    const terminal = footprintOf(terminalFixture);
    if (terminal === null) throw new Error("a terminal has a footprint");
    const terminalZ = (terminal.z0 + terminal.z1) / 2;
    let west = walkUntil(
      spawnPlayer(room),
      { ...idle, forward: 1 },
      (p) => p.z <= terminalZ,
    );
    west = run(west, { ...idle, strafe: -1 }, 400);
    expect(west.x).toBeGreaterThanOrEqual(terminal.x1 + PLAYER_RADIUS - 1e-6);

    const machine = footprintOf(machineFixture);
    if (machine === null) throw new Error("a machine has a footprint");
    const machineZ = (machine.z0 + machine.z1) / 2;
    let east = walkUntil(
      spawnPlayer(room),
      { ...idle, forward: 1 },
      (p) => p.z <= machineZ,
    );
    east = run(east, { ...idle, strafe: 1 }, 400);
    expect(east.x).toBeLessThanOrEqual(machine.x0 - PLAYER_RADIUS + 1e-6);
  });

  it("slides along a wall instead of sticking to it", () => {
    let p = spawnPlayer(room);
    p = run(p, { ...idle, strafe: -1 }, 400);
    const before = p.z;
    p = run(p, { ...idle, strafe: -1, forward: 1 }, 10);
    expect(p.z).toBeLessThan(before);
  });

  it("clamps pitch to 30 degrees either way", () => {
    const p = spawnPlayer(room);
    expect(run(p, { ...idle, lookDy: -10000 }, 1).pitch).toBeCloseTo(MAX_PITCH);
    expect(run(p, { ...idle, lookDy: 10000 }, 1).pitch).toBeCloseTo(-MAX_PITCH);
  });

  it("turns left with the left arrow and right with the mouse moving right", () => {
    const p = spawnPlayer(room);
    expect(run(p, { ...idle, turn: 1 }, 5).yaw).toBeGreaterThan(0);
    expect(run(p, { ...idle, lookDx: 50 }, 1).yaw).toBeLessThan(0);
  });

  it("does not move faster on a diagonal", () => {
    const p = spawnPlayer(room);
    const straight = run(p, { ...idle, forward: 1 }, 3);
    const diagonal = run(p, { ...idle, forward: 1, strafe: 1 }, 3);
    expect(Math.hypot(diagonal.vx, diagonal.vz)).toBeCloseTo(
      Math.hypot(straight.vx, straight.vz),
      3,
    );
  });
});

/**
 * One tick's travel at full speed, in metres: how short of contact a stop
 * can land.
 */
const STEP = 7 / 35 + 1e-6;

/** A player standing still at a point, facing north. */
function at(x: number, z: number): Player {
  return { x, z, vx: 0, vz: 0, yaw: 0, pitch: 0, bob: 0 };
}

function runIn(r: RoomSpec, p: Player, intent: Intent, ticks: number) {
  const bs = blockersFor(r);
  let q = p;
  for (let i = 0; i < ticks; i++) q = stepPlayer(q, intent, r, bs);
  return q;
}

/** True when the player's circle overlaps a void cell or the outside. */
function touchesVoid(r: RoomSpec, p: Player) {
  const R = PLAYER_RADIUS - 1e-6;
  for (
    let y = Math.floor((p.z - R) / CELL);
    y <= Math.floor((p.z + R) / CELL);
    y++
  ) {
    for (
      let x = Math.floor((p.x - R) / CELL);
      x <= Math.floor((p.x + R) / CELL);
      x++
    ) {
      if (isFloor(r.grid, x, y)) continue;
      const nx = Math.max(x * CELL, Math.min(p.x, (x + 1) * CELL));
      const nz = Math.max(y * CELL, Math.min(p.z, (y + 1) * CELL));
      if (Math.hypot(p.x - nx, p.z - nz) < R) return true;
    }
  }
  return false;
}

/** True when the player's circle overlaps one of the blockers. */
function touchesBlocker(bs: readonly Box[], p: Player) {
  const R = PLAYER_RADIUS - 1e-6;
  return bs.some((b) => {
    const nx = Math.max(b.x0, Math.min(p.x, b.x1));
    const nz = Math.max(b.z0, Math.min(p.z, b.z1));
    return Math.hypot(p.x - nx, p.z - nz) < R;
  });
}

const hub = generateRoom(CANNED_HUB);

/** A world direction on the diagonal: -1 or 1 along x and along z. */
type Diagonal = readonly [-1 | 1, -1 | 1];

/**
 * Holds the diagonal intent that walks the unturned player along `dir` (x
 * is strafe, z is back) for `ticks`, starting 0.45 m short of `corner` on
 * that diagonal and `offset` metres to one side of it. Fails on any tick
 * that ends overlapping void or a blocker; returns where the player ended.
 */
function diagonalInto(
  r: RoomSpec,
  corner: { x: number; z: number },
  dir: Diagonal,
  offset: number,
  ticks = 60,
) {
  const bs = blockersFor(r);
  const [dx, dz] = dir;
  const k = 0.45 / Math.SQRT2;
  const side = offset / Math.SQRT2;
  let p = at(corner.x - dx * k - dz * side, corner.z - dz * k + dx * side);
  expect(touchesVoid(r, p)).toBe(false);
  expect(touchesBlocker(bs, p)).toBe(false);
  const intent: Intent = { ...idle, strafe: dx, forward: -dz };
  for (let i = 0; i < ticks; i++) {
    p = stepPlayer(p, intent, r, bs);
    expect(touchesVoid(r, p)).toBe(false);
    expect(touchesBlocker(bs, p)).toBe(false);
  }
  return p;
}

const distance = (p: Player, c: { x: number; z: number }) =>
  Math.hypot(p.x - c.x, p.z - c.z);

describe("walking on the grid", () => {
  it("enters the backlink corridor through its doorway, not beside it", () => {
    const hall = hub.hall;
    const doorway = hall.x0 - 1;
    const rows = hub.grid
      .map((_, y) => y)
      .filter((y) => isFloor(hub.grid, doorway, y));
    expect(rows.length).toBe(2);
    const [first] = rows as [number, number];

    // Down the middle of the two corridor rows: through the doorway and on.
    const through = runIn(
      hub,
      at((hall.x0 + 1) * CELL, (first + 1) * CELL),
      { ...idle, strafe: -1 },
      400,
    );
    expect(through.x).toBeLessThan(doorway * CELL);

    // One row north of the doorway: the void column stops the player.
    const beside = runIn(
      hub,
      at((hall.x0 + 1) * CELL, (first - 0.5) * CELL),
      { ...idle, strafe: -1 },
      400,
    );
    expect(beside.x).toBeGreaterThanOrEqual(
      hall.x0 * CELL + PLAYER_RADIUS - 1e-6,
    );
    expect(beside.x).toBeLessThanOrEqual(hall.x0 * CELL + PLAYER_RADIUS + STEP);
  });

  it("walks into a bay through its doorway and stops at the wall beside it", () => {
    const hall = hub.hall;
    // The first bay's doorway is the hall's east neighbour column, rows 3
    // and 4.
    expect(isFloor(hub.grid, hall.x1, 3)).toBe(true);
    expect(isFloor(hub.grid, hall.x1, 4)).toBe(true);
    expect(isFloor(hub.grid, hall.x1, 2)).toBe(false);

    const through = runIn(
      hub,
      at((hall.x1 - 1) * CELL, 4 * CELL),
      { ...idle, strafe: 1 },
      400,
    );
    expect(through.x).toBeGreaterThan((hall.x1 + 1) * CELL);

    const beside = runIn(
      hub,
      at((hall.x1 - 1) * CELL, 2.5 * CELL),
      { ...idle, strafe: 1 },
      400,
    );
    expect(beside.x).toBeLessThanOrEqual(hall.x1 * CELL - PLAYER_RADIUS + 1e-6);
    expect(beside.x).toBeGreaterThanOrEqual(
      hall.x1 * CELL - PLAYER_RADIUS - STEP,
    );
  });

  it("stops at a terminal's own footprint, not the old fixed box", () => {
    const terminal = room.fixtures.find((f) => f.kind === "terminal");
    if (terminal === undefined) throw new Error("the bridge has terminals");
    expect(terminal.slot.side).toBe("w");
    const wall = terminal.slot.x * CELL;
    const cz = (terminal.slot.y + 0.5) * CELL;

    // Head on: the desk's 0.9 m depth plus the radius.
    const head = runIn(room, at(wall + 3, cz), { ...idle, strafe: -1 }, 400);
    expect(head.x).toBeGreaterThanOrEqual(wall + 0.9 + PLAYER_RADIUS - 1e-6);
    expect(head.x).toBeLessThanOrEqual(wall + 0.9 + PLAYER_RADIUS + STEP);

    // A lane 1.2 m off its centre clears the 1.4 m desk and reaches the wall,
    // where the old 2 m box would have stopped the player 0.9 m short.
    // Undressed: a crate stands in that lane since GAME_VERSION 6.
    const lane = runIn(
      { ...room, props: [] },
      at(wall + 3, cz + 1.2),
      { ...idle, strafe: -1 },
      400,
    );
    expect(lane.x).toBeLessThanOrEqual(wall + PLAYER_RADIUS + STEP);
  });

  it("sizes machines per kind", () => {
    const slot = { x: 4, y: 3, side: "e" as const };
    const box = (machine: "server-rack" | "workbench") =>
      footprintOf({
        kind: "machine",
        slot,
        machine,
        tag: "t",
        hue: 0,
        seed: 1,
      }) as Box;
    const rack = box("server-rack");
    const bench = box("workbench");
    expect(rack.z1 - rack.z0).toBeCloseTo(0.8);
    expect(rack.x1 - rack.x0).toBeCloseTo(1.0);
    expect(rack.z1 - rack.z0).toBeLessThan(FIXTURE_WIDTH);
    expect(rack.z1 - rack.z0).toBeLessThan(bench.z1 - bench.z0);
    expect(bench.z1 - bench.z0).toBeCloseTo(1.8);
    expect(bench.x1 - bench.x0).toBeCloseTo(0.9);
    // Against the east wall: flush with the cell's east edge.
    expect(rack.x1).toBeCloseTo(5 * CELL);
    expect(FOOTPRINTS.machine["comms-array"]).toEqual({ along: 1.2, out: 0.6 });
    expect(FIXTURE_DEPTH).toBe(0.9);
  });

  it("leaves flush fixtures out of the blockers", () => {
    for (const f of hub.fixtures) {
      const flush =
        f.kind === "door" ||
        f.kind === "portal" ||
        f.kind === "hatch" ||
        f.kind === "poster" ||
        f.kind === "placard";
      expect(footprintOf(f) === null).toBe(flush);
    }
  });

  it("turns decor footprints with the piece", () => {
    const d = { kind: "lab-island" as const, x: 5, y: 6, seed: 1 };
    const north = decorFootprint({ ...d, turn: 0 }) as Box;
    const east = decorFootprint({ ...d, turn: 1 }) as Box;
    expect(north).toEqual({ x0: 8.5, x1: 11.5, z0: 11.3, z1: 12.7 });
    expect(east).toEqual({ x0: 9.3, x1: 10.7, z0: 10.5, z1: 13.5 });
    expect(FOOTPRINTS.decor["shelf-row"]).toEqual({ width: 4, depth: 0.8 });
  });

  it("is blocked by a crate and not by a wall prop or a ceiling prop", () => {
    // The bridge with nothing in it but three props on the middle column:
    // a crate in the hall, a vent on the north wall, a beacon above it.
    const crate: Prop = {
      kind: "crate",
      variant: 1,
      anchor: "floor",
      x: 3.5,
      y: 2.5,
      turn: 0,
      seed: 1,
    };
    const vent: Prop = {
      kind: "vent-grille",
      variant: 0,
      anchor: "wall",
      x: 3.5,
      y: 0,
      turn: 2,
      seed: 2,
    };
    const beacon: Prop = {
      ...vent,
      kind: "beacon",
      anchor: "ceiling",
      seed: 3,
    };
    // No heroes either: the canned bridge's own flying cloud blocks too.
    const bare: RoomSpec = {
      ...room,
      fixtures: [],
      decor: [],
      props: [],
      heroes: [],
    };
    const dressed: RoomSpec = { ...bare, props: [crate, vent, beacon] };
    const box = propFootprint(crate);
    if (box === null) throw new Error("a crate stands on the floor");
    expect(blockersFor(dressed)).toEqual([box]);
    expect(propFootprint(vent)).toBeNull();
    expect(propFootprint(beacon)).toBeNull();
    // Walking north from the spawn stops at the crate...
    const x = 3.5 * CELL;
    const stopped = runIn(
      dressed,
      at(x, 5.5 * CELL),
      { ...idle, forward: 1 },
      200,
    );
    expect(stopped.z).toBeGreaterThanOrEqual(box.z1 + PLAYER_RADIUS - 1e-6);
    expect(stopped.z).toBeLessThanOrEqual(box.z1 + PLAYER_RADIUS + STEP);
    // ...and from north of it the player reaches the wall under the vent.
    const wall = runIn(
      dressed,
      at(x, 1.5 * CELL),
      { ...idle, forward: 1 },
      200,
    );
    expect(wall.z).toBeCloseTo(PLAYER_RADIUS, 3);
    expect(
      runIn(bare, at(x, 5.5 * CELL), { ...idle, forward: 1 }, 200).z,
    ).toBeCloseTo(PLAYER_RADIUS, 3);
  });

  it("is blocked by a council chair and walks under a pipe run", () => {
    const council = generateRoom({ ...CANNED_HUB, type: "decision" });
    const chair = council.decor.find((d) => d.kind === "council-chair");
    if (chair === undefined) throw new Error("a council has chairs");
    const box = decorFootprint(chair);
    if (box === null) throw new Error("a chair blocks");
    expect(blockersFor(council)).toContainEqual(box);
    // The first chair sits north of the table: walk south into it.
    const cx = (box.x0 + box.x1) / 2;
    const stopped = runIn(
      council,
      at(cx, box.z0 - 3),
      { ...idle, forward: -1 },
      400,
    );
    expect(stopped.z).toBeLessThanOrEqual(box.z0 - PLAYER_RADIUS + 1e-6);
    expect(stopped.z).toBeGreaterThanOrEqual(box.z0 - PLAYER_RADIUS - STEP);

    const engineering = generateRoom({ ...CANNED_HUB, type: "runbook" });
    const pipe = engineering.decor.find((d) => d.kind === "pipe-run");
    if (pipe === undefined) throw new Error("engineering has pipe runs");
    expect(pipe.turn).toBe(0);
    expect(decorFootprint(pipe)).toBeNull();
    // Beside the generator, south across the pipe run's line, on the first
    // column near it whose way south is clear of every blocker (3 m east of
    // the pipe run's centre until GAME_VERSION 4 moved a blocker there).
    const pz = pipe.y * CELL;
    const blockers = blockersFor(engineering);
    const px = [3, 4, 5, 6, -3, -4, -5, -6]
      .map((o) => pipe.x * CELL + o)
      .find((x) => {
        const way = {
          x0: x - PLAYER_RADIUS,
          x1: x + PLAYER_RADIUS,
          z0: pz - 2 - PLAYER_RADIUS,
          z1: pz + 1.5 + PLAYER_RADIUS,
        };
        return !blockers.some(
          (b) =>
            b.x0 < way.x1 && way.x0 < b.x1 && b.z0 < way.z1 && way.z0 < b.z1,
        );
      });
    if (px === undefined) throw new Error("no clear way across the pipe run");
    const under = runIn(
      engineering,
      at(px, pz - 2),
      { ...idle, forward: -1 },
      30,
    );
    expect(under.z).toBeGreaterThan(pz + 1);
  });

  it("puts up to two scaffold frames in the hall's interior band of a room under construction", () => {
    const built = generateRoom({ ...CANNED_HUB, status: "draft" });
    expect(built.condition).toBe("construction");
    const frames = built.scaffold;
    // Its shelf rows may take a frame (see the next test), never both.
    expect(frames.length).toBeGreaterThanOrEqual(1);
    expect(frames.length).toBeLessThanOrEqual(2);
    const h = built.hall;
    for (const f of frames) {
      expect(f.x1 - f.x0).toBeCloseTo(1.4);
      expect(f.z1 - f.z0).toBeCloseTo(1.4);
      expect(f.x0).toBeGreaterThanOrEqual((h.x0 + 2) * CELL);
      expect(f.x1).toBeLessThanOrEqual((h.x1 - 2) * CELL);
      expect(f.z0).toBeGreaterThanOrEqual((h.y0 + 2) * CELL);
      expect(f.z1).toBeLessThanOrEqual((h.y1 - 2) * CELL);
      expect(blockersFor(built)).toContainEqual(f);
    }
    // Generated once, the same every time the place is entered.
    expect(generateRoom({ ...CANNED_HUB, status: "draft" }).scaffold).toEqual(
      frames,
    );
    expect(hub.scaffold).toEqual([]);
    // The smallest hall has no decor, so its first frame always stands; its
    // band is so small that the second one mostly overlaps the first.
    const small = generateRoom({ ...CANNED_BRIDGE, status: "draft" });
    expect(small.scaffold.length).toBeGreaterThanOrEqual(1);
  });

  // A sweep over many seeded rooms: about 4 s at load average 80 (measured
  // 2026-10-28), close to the 5 s default, and past it under heavier load.
  it("skips a scaffold frame that would stand in the decor or the other frame", () => {
    const share = (a: Box, b: Box) =>
      a.x0 < b.x1 && b.x0 < a.x1 && a.z0 < b.z1 && b.z0 < a.z1;
    let skipped = 0;
    for (const type of [
      "manifest",
      "decision",
      "runbook",
      "reference",
      "guide",
    ]) {
      for (let i = 0; i < 12; i++) {
        const r = generateRoom({
          ...CANNED_HUB,
          type,
          status: "draft",
          permalink: `site-${i}`,
        });
        const frames = r.scaffold;
        const decor = r.decor
          .map(decorFootprint)
          .filter((b): b is Box => b !== null);
        for (const f of frames) {
          for (const d of decor) expect(share(f, d)).toBe(false);
        }
        const [a, b] = frames;
        if (a !== undefined && b !== undefined) expect(share(a, b)).toBe(false);
        skipped += 2 - frames.length;
      }
    }
    // Sixty building sites among the shelves and tables: some frame had to go.
    expect(skipped).toBeGreaterThan(0);
  }, 20_000);

  it("never ends inside a void cell, whatever it is asked", () => {
    for (const place of [
      CANNED_HUB,
      { ...CANNED_HUB, status: "draft" },
      { ...CANNED_BRIDGE, status: "draft" },
    ]) {
      const r = generateRoom(place);
      const bs = blockersFor(r);
      const rng = createRng(2026);
      let p = spawnPlayer(r);
      expect(touchesVoid(r, p)).toBe(false);
      for (let i = 0; i < 2000; i++) {
        const intent: Intent = {
          forward: rng.int(-1, 1),
          strafe: rng.int(-1, 1),
          turn: rng.int(-1, 1),
          lookDx: rng.range(-40, 40),
          lookDy: 0,
          run: rng.int(0, 1) === 1,
        };
        const ticks = rng.int(1, 12);
        for (let t = 0; t < ticks; t++) {
          p = stepPlayer(p, intent, r, bs);
          expect(touchesVoid(r, p)).toBe(false);
          expect(touchesBlocker(bs, p)).toBe(false);
          expect(
            isFloor(r.grid, Math.floor(p.x / CELL), Math.floor(p.z / CELL)),
          ).toBe(true);
        }
      }
    }
    // The dressed hub carries about 240 props since every cluster block
    // fills, so the walk takes longer under a loaded test run.
  }, 20_000);
});

describe("sliding around corners", () => {
  // Each case walks diagonally at a convex corner from the one quadrant
  // that is open floor, both a little to either side of the corner and dead
  // on it, and must get past it instead of freezing there.
  const offsets = [-0.06, 0, 0.06];

  it("slides past each jamb of a bay doorway", () => {
    // Undressed: a prop may stand beside a doorway and stop the slide
    // short, as one does since GAME_VERSION 5.
    const bare: RoomSpec = { ...hub, props: [] };
    const X = bare.hall.x1 * CELL;
    const jambs: [{ x: number; z: number }, Diagonal][] = [
      [{ x: X, z: 3 * CELL }, [1, -1]],
      [{ x: X, z: 5 * CELL }, [1, 1]],
      [{ x: X + CELL, z: 3 * CELL }, [-1, -1]],
      [{ x: X + CELL, z: 5 * CELL }, [-1, 1]],
    ];
    for (const [corner, dir] of jambs) {
      for (const offset of offsets) {
        const p = diagonalInto(bare, corner, dir, offset);
        expect(distance(p, corner)).toBeGreaterThan(1);
      }
    }
  });

  it("slides past both room-side corners of a terminal", () => {
    // Undressed: a wall-side floor prop may stand between the bridge's
    // terminals since the wall-side chance went up (E7).
    const bare: RoomSpec = { ...room, props: [] };
    const terminal = bare.fixtures.find((f) => f.kind === "terminal");
    if (terminal === undefined) throw new Error("the bridge has terminals");
    const box = footprintOf(terminal) as Box;
    const corners: [{ x: number; z: number }, Diagonal][] = [
      [{ x: box.x1, z: box.z0 }, [-1, 1]],
      [{ x: box.x1, z: box.z1 }, [-1, -1]],
    ];
    for (const [corner, dir] of corners) {
      for (const offset of offsets) {
        const p = diagonalInto(bare, corner, dir, offset, 40);
        // Past the corner, or slid along the desk into the pocket between
        // it and the wall; frozen at the corner is neither.
        const inPocket =
          Math.abs(p.x - (terminal.slot.x * CELL + PLAYER_RADIUS)) < 1e-6;
        expect(inPocket || distance(p, corner) > 1).toBe(true);
      }
    }
  });

  it("slides past every corner of a council chair", () => {
    const council = generateRoom({ ...CANNED_HUB, type: "decision" });
    const chairs = council.decor.filter((d) => d.kind === "council-chair");
    // The chairs due north and due south of the table.
    const north = decorFootprint(chairs[0] as Decor) as Box;
    const south = decorFootprint(chairs[3] as Decor) as Box;
    const corners: [{ x: number; z: number }, Diagonal][] = [
      [{ x: north.x0, z: north.z0 }, [1, 1]],
      [{ x: north.x1, z: north.z0 }, [-1, 1]],
      [{ x: south.x0, z: south.z1 }, [1, -1]],
      [{ x: south.x1, z: south.z1 }, [-1, -1]],
    ];
    for (const [corner, dir] of corners) {
      for (const offset of offsets) {
        const p = diagonalInto(council, corner, dir, offset, 40);
        expect(distance(p, corner)).toBeGreaterThan(1);
      }
    }
  });

  it("walks diagonally into a corner of void cells and settles in it", () => {
    // The first bay's south-east corner: void on both sides (the next bay's
    // doorway column east, the rows below the bay south), no fixture near.
    // Undressed: a floor prop may stand in that corner (it does since
    // GAME_VERSION 4), and the walk is about the void, not the props.
    const bare: RoomSpec = { ...hub, props: [] };
    const corner = { x: (hub.hall.x1 + 1 + BAY) * CELL, z: BAY * CELL };
    expect(isFloor(hub.grid, hub.hall.x1 + BAY, BAY - 1)).toBe(true);
    expect(isFloor(hub.grid, hub.hall.x1 + BAY + 1, BAY - 1)).toBe(false);
    expect(isFloor(hub.grid, hub.hall.x1 + BAY, BAY)).toBe(false);
    const p = diagonalInto(
      bare,
      { x: corner.x - 3, z: corner.z - 3 },
      [1, 1],
      0.3,
      80,
    );
    expect(p.x).toBeCloseTo(corner.x - PLAYER_RADIUS, 3);
    expect(p.z).toBeCloseTo(corner.z - PLAYER_RADIUS, 3);
    expect(p.vx).toBeCloseTo(0, 6);
    expect(p.vz).toBeCloseTo(0, 6);
    expect(headBob(p)).toBeCloseTo(0, 6);
  });

  it("stops the stride at a wall on the grid's edge", () => {
    // The bridge's west wall is the grid's west edge: between its terminals.
    // Undressed: a wall-side floor prop may stand there since the wall-side
    // chance went up (E7).
    const bridge: RoomSpec = { ...room, props: [] };
    expect(bridge.hall.x0).toBe(0);
    const west = runIn(bridge, at(3, 7), { ...idle, strafe: -1 }, 60);
    expect(west.x).toBeCloseTo(PLAYER_RADIUS, 6);
    expect(west.vx).toBeCloseTo(0, 9);
    expect(west.vz).toBeCloseTo(0, 9);
    expect(headBob(west)).toBeCloseTo(0, 9);

    // The hub's north wall is the grid's north edge.
    const cx = ((hub.hall.x0 + hub.hall.x1) / 2) * CELL;
    const north = runIn(hub, at(cx, 3), { ...idle, forward: 1 }, 60);
    expect(north.z).toBeCloseTo(PLAYER_RADIUS, 6);
    expect(north.vx).toBeCloseTo(0, 9);
    expect(north.vz).toBeCloseTo(0, 9);
    expect(headBob(north)).toBeCloseTo(0, 9);

    // Sliding along it diagonally keeps only the speed along the wall.
    const slide = runIn(hub, north, { ...idle, forward: 1, strafe: 1 }, 20);
    expect(slide.z).toBeCloseTo(PLAYER_RADIUS, 6);
    expect(slide.vz).toBeCloseTo(0, 9);
    expect(slide.vx).toBeCloseTo(7 / Math.SQRT2, 2);
    expect(slide.x - north.x).toBeGreaterThan(2);
  });

  it("stops head on at a wall's edge plus the radius", () => {
    // Undressed: a floor prop may stand against this wall since GAME_VERSION 3.
    const bare: RoomSpec = { ...hub, props: [] };
    const wall = hub.hall.x0 * CELL;
    const p = runIn(bare, at(wall + 3, 3), { ...idle, strafe: -1 }, 60);
    expect(p.x).toBeCloseTo(wall + PLAYER_RADIUS, 6);
    expect(p.vx).toBeCloseTo(0, 6);
  });
});

describe("lookDelta", () => {
  it("passes the vertical look through, or negates it when inverted", () => {
    expect(lookDelta(12, false)).toBe(12);
    expect(lookDelta(-3, false)).toBe(-3);
    expect(lookDelta(12, true)).toBe(-12);
    expect(lookDelta(-3, true)).toBe(3);
  });

  it("turns the pitch the other way when inverted", () => {
    const p = spawnPlayer(room);
    const down = run(p, { ...idle, lookDy: lookDelta(40, false) }, 1);
    const up = run(p, { ...idle, lookDy: lookDelta(40, true) }, 1);
    expect(down.pitch).toBeLessThan(0);
    expect(up.pitch).toBeGreaterThan(0);
  });
});

describe("blockersFor", () => {
  it("takes no door or fault state: the room alone is asked for", () => {
    // blockersFor(room, gone = none): a second parameter without a default
    // (doors, a fault frame map) would raise this past 1. The one with a
    // default is the set of heroes taken out.
    expect(blockersFor.length).toBe(1);
  });

  it("leaves out the boxes of heroes that are gone, and only those", () => {
    // Mutation caught: the index read against a filtered list, or an
    // invisible wall left where the board stood.
    const room = heroHallRoom();
    const board = room.heroes.findIndex((h) => h.kind === "hoverboard");
    const hero = room.heroes[board];
    if (hero === undefined) throw new Error("no hoverboard");
    const all = blockersFor(room);
    const box = heroFootprint(hero);
    expect(all).toContainEqual(box);
    const left = blockersFor(room, new Set([board]));
    expect(left).toHaveLength(all.length - 1);
    expect(left).toEqual(
      all.filter((b) => JSON.stringify(b) !== JSON.stringify(box)),
    );
    expect(blockersFor(room, new Set())).toEqual(all);
  });

  it("collides with every hero but the flush ones (Review Focus 5)", () => {
    // The gallery hall's cell (4, 14) is open floor with no blocker within
    // 2 m of the turret's box, so every push below meets the turret alone.
    const room = { ...galleryRoom(), heroes: [] as Hero[] };
    const free: Hero = {
      kind: "turret",
      variant: 0,
      x: 4.5,
      y: 14,
      turn: 0,
      seed: 1,
    };
    const wall = wallAnchor({ x: 0, y: 13, side: "w" });
    const flush: Hero = {
      kind: "eye-panel",
      variant: 0,
      x: wall.x,
      y: wall.y,
      turn: wall.turn,
      seed: 1,
    };
    const withHeroes = { ...room, heroes: [free, flush] };
    const blockers = blockersFor(withHeroes);
    expect(blockers).toContainEqual(heroFootprint(free));
    expect(blockers).toHaveLength(blockersFor(room).length + 1);

    // Pushed into the turret from the north, east, south and west for 2 s,
    // the player stops PLAYER_RADIUS off its box.
    const b = heroFootprint(free);
    const cx = (b.x0 + b.x1) / 2;
    const cz = (b.z0 + b.z1) / 2;
    const pushes: {
      from: Player;
      intent: Intent;
      gap: (p: Player) => number;
    }[] = [
      {
        from: at(cx, b.z0 - 1.5),
        intent: { ...idle, forward: -1 },
        gap: (p) => b.z0 - p.z,
      },
      {
        from: at(b.x1 + 1.5, cz),
        intent: { ...idle, strafe: -1 },
        gap: (p) => p.x - b.x1,
      },
      {
        from: at(cx, b.z1 + 1.5),
        intent: { ...idle, forward: 1 },
        gap: (p) => p.z - b.z1,
      },
      {
        from: at(b.x0 - 1.5, cz),
        intent: { ...idle, strafe: 1 },
        gap: (p) => b.x0 - p.x,
      },
    ];
    for (const { from, intent, gap } of pushes) {
      const p = runIn(withHeroes, from, intent, 70);
      expect(Math.abs(gap(p) - PLAYER_RADIUS)).toBeLessThan(1e-6);
    }

    // Walking north along the west wall past the eye panel, between the
    // two terminals either side of its edge, nothing stops the player: a
    // flush hero does not collide.
    const panel = heroFootprint(flush);
    let q = at(PLAYER_RADIUS + 0.01, panel.z1 + 0.4);
    expect(touchesBlocker(blockers, q)).toBe(false);
    for (let i = 0; i < 70 && q.z > panel.z0 - 0.3; i++) {
      q = stepPlayer(q, { ...idle, forward: 1 }, withHeroes, blockers);
      expect(touchesBlocker(blockers, q)).toBe(false);
    }
    expect(q.z).toBeLessThan(panel.z0 - 0.3);
    expect(q.x).toBeCloseTo(PLAYER_RADIUS + 0.01);
  });
});

describe("running", () => {
  it("runs at about twice the walk speed", () => {
    expect(RUN_FACTOR).toBe(2);
    const p = spawnPlayer(room);
    const walked = run(p, { ...idle, forward: 1 }, 12);
    const ran = run(p, { ...idle, forward: 1, run: true }, 12);
    const walkSpeed = Math.hypot(walked.vx, walked.vz);
    const runSpeed = Math.hypot(ran.vx, ran.vz);
    expect(walkSpeed).toBeCloseTo(7, 1);
    expect(runSpeed).toBeCloseTo(14, 1);
    expect(p.z - ran.z).toBeGreaterThan(1.8 * (p.z - walked.z));
  });

  it("runs no faster on the diagonal than straight ahead", () => {
    const p = spawnPlayer(room);
    const q = run(p, { ...idle, forward: 1, strafe: 1, run: true }, 3);
    expect(Math.hypot(q.vx, q.vz)).toBeLessThanOrEqual(14 + 1e-9);
  });

  it("never runs through a thin blocker, from any start", () => {
    // A board 2 cm thick across an open floor, run at head on from
    // twenty starts a little apart, so every phase of the 0.4 m running
    // stride meets it. One unsplit step that long would carry the centre
    // past the board's middle from some of them, and the push-out would
    // then land the player on the far side.
    const board: Box = { x0: 0, x1: room.width * CELL, z0: 0, z1: 0.02 };
    const z0 = spawnPlayer(room).z - 1.5;
    board.z0 = z0;
    board.z1 = z0 + 0.02;
    const bs = [board];
    for (let i = 0; i < 20; i++) {
      let p = { ...spawnPlayer(room), z: z0 + 1.2 + i * 0.02 };
      for (let t = 0; t < 40; t++) {
        p = stepPlayer(p, { ...idle, forward: 1, run: true }, room, bs);
        expect(p.z).toBeGreaterThanOrEqual(board.z1 + PLAYER_RADIUS - 1e-6);
      }
    }
  });
});

describe("the console room's console (2.6e C8)", () => {
  it("stops the player walking at it from the spawn outside its footprint", () => {
    // Mutation caught: the interior pieces' footprints left out of
    // `blockersFor`, so the player walks through the console to the north
    // wall.
    const r = consoleRoom();
    const bs = blockersFor(r);
    const desk = (r.interior ?? []).find((p) => p.kind === "console");
    if (desk === undefined) throw new Error("no console");
    const box = interiorFootprint(desk);
    if (box === null) throw new Error("no console footprint");
    let p = spawnPlayer(r);
    expect(p.z).toBeGreaterThan(box.z1 + PLAYER_RADIUS);
    for (let i = 0; i < 70; i++)
      p = stepPlayer(p, { ...idle, forward: 1 }, r, bs);
    expect(p.x).toBeCloseTo(6);
    expect(p.z).toBeGreaterThanOrEqual(box.z1 + PLAYER_RADIUS - 1e-6);
    expect(p.z).toBeLessThan(box.z1 + PLAYER_RADIUS + 0.05);
  });
});

describe("the airlock's fittings (M3 C24)", () => {
  const r = airlockRoom({ domains: CANNED_DOMAINS, here: null });
  const bs = blockersFor(r);

  it("walks the player from the lift under the iris light to the outer hatch, and stops there", () => {
    // Mutation caught: the iris light given a footprint (a box in the
    // middle of the floor the player walks into), the hatch given none, or
    // its box turned into the wall (the player walks into its wheel). The
    // stop is measured from the north wall, never from the box itself.
    const depth = INTERIOR_CATALOGUE["outer-hatch"].depth;
    let p = spawnPlayer(r);
    const x = p.x;
    for (let i = 0; i < 200; i++)
      p = stepPlayer(p, { ...idle, forward: 1, run: true }, r, bs);
    expect(p.x).toBeCloseTo(x);
    expect(p.z).toBeGreaterThanOrEqual(depth + PLAYER_RADIUS - 1e-6);
    expect(p.z).toBeLessThan(depth + PLAYER_RADIUS + 0.05);
  });

  it("stops the player at a suit locker", () => {
    // Mutation caught: the lockers left flush (no footprint) or their
    // boxes turned into the wall, so the player walks into them to the
    // wall. The stop is measured from the west wall, never from the box.
    const depth = INTERIOR_CATALOGUE["suit-locker"].depth;
    // Stand in the middle of the room facing west, and walk.
    let p = { ...spawnPlayer(r), z: (r.depth * CELL) / 2, yaw: Math.PI / 2 };
    for (let i = 0; i < 200; i++)
      p = stepPlayer(p, { ...idle, forward: 1, run: true }, r, bs);
    expect(p.x).toBeGreaterThanOrEqual(depth + PLAYER_RADIUS - 1e-6);
    expect(p.x).toBeLessThan(depth + PLAYER_RADIUS + 0.05);
  });
});

describe("heavy gravity (the gravity console)", () => {
  // Hold the key for 20 ticks from the spawn (both have settled by then), and read the speed.
  const open = { ...room, props: [] };
  const speedOf = (intent: Intent) => {
    const q = runIn(open, spawnPlayer(open), intent, 20);
    return Math.hypot(q.vx, q.vz);
  };

  // Mutation caught: the factor ignored, or applied to the walk only.
  it("walks and runs at HEAVY_FACTOR of the plain top speed", () => {
    for (const run of [false, true]) {
      const plain = speedOf({ ...idle, forward: 1, run });
      const heavy = speedOf({ ...idle, forward: 1, run, heavy: true });
      expect(heavy / plain, String(run)).toBeGreaterThan(HEAVY_FACTOR * 0.98);
      expect(heavy / plain, String(run)).toBeLessThan(HEAVY_FACTOR * 1.02);
      expect(heavy / plain, String(run)).toBeCloseTo(0.42, 2);
    }
  });

  // Mutation caught: heavy getting up to speed as fast as light.
  it("gets going slower than the plain player does", () => {
    const one = (heavy: boolean) => {
      const q = runIn(
        open,
        spawnPlayer(open),
        { ...idle, forward: 1, heavy },
        3,
      );
      return Math.hypot(q.vx, q.vz);
    };
    expect(one(true) / (7 * HEAVY_FACTOR)).toBeLessThan(one(false) / 7);
    // After three ticks it has barely half of its own speed.
    expect(one(true) / (7 * HEAVY_FACTOR)).toBeCloseTo(1 - 0.78 ** 3, 6);
  });

  // Mutation caught: turning or the mouse look scaled by the weight.
  it("turns and looks exactly as the plain player does", () => {
    const turn = { ...idle, turn: 1, lookDx: 12, lookDy: 5 };
    const a = stepPlayer(spawnPlayer(open), turn, open, []);
    const b = stepPlayer(spawnPlayer(open), { ...turn, heavy: true }, open, []);
    expect(b.yaw).toBe(a.yaw);
    expect(b.pitch).toBe(a.pitch);
  });

  // Mutation caught: a heavy player who keeps sliding, friction weakened.
  it("still stops with no input, as fast as the plain player", () => {
    const moving = runIn(
      open,
      at(3, 7),
      { ...idle, forward: 1, heavy: true },
      70,
    );
    const heavy = runIn(open, moving, { ...idle, heavy: true }, 6);
    const plain = runIn(
      open,
      runIn(open, spawnPlayer(open), { ...idle, forward: 1 }, 20),
      idle,
      6,
    );
    expect(Math.hypot(heavy.vx, heavy.vz)).toBeLessThan(0.15);
    expect(Math.hypot(heavy.vx, heavy.vz)).toBeLessThanOrEqual(
      Math.hypot(plain.vx, plain.vz),
    );
  });

  // Mutation caught: the bob left as it is while heavy.
  it("bobs slower and deeper", () => {
    // Period about twice as long: phase gained over the second second.
    const gain = (heavy: boolean) => {
      const first = runIn(
        open,
        spawnPlayer(open),
        { ...idle, forward: 1, heavy },
        15,
      );
      const second = runIn(open, first, { ...idle, forward: 1, heavy }, 15);
      return second.bob - first.bob;
    };
    expect(gain(false) / gain(true)).toBeGreaterThan(1.95);
    expect(gain(false) / gain(true)).toBeLessThan(2.1);
    let deep = 0;
    let shallow = 0;
    const p = runIn(
      open,
      spawnPlayer(open),
      { ...idle, forward: 1, heavy: true },
      20,
    );
    for (let a = 0; a < Math.PI * 2; a += 0.05) {
      deep = Math.max(deep, Math.abs(headBob({ ...p, bob: a }, true)));
      shallow = Math.max(
        shallow,
        Math.abs(
          headBob(
            {
              ...runIn(open, spawnPlayer(open), { ...idle, forward: 1 }, 20),
              bob: a,
            },
            false,
          ),
        ),
      );
    }
    expect(deep / shallow).toBeGreaterThan(1.5);
    expect(deep / shallow).toBeLessThan(1.7);
  });
});

describe("hovering", () => {
  /** An empty hall 60 m square, so nothing cuts a glide short. */
  const open: RoomSpec = {
    ...room,
    width: 30,
    depth: 30,
    grid: Array.from({ length: 30 }, () => ".".repeat(30)),
  };
  const go = (p: Player, intent: Intent, ticks: number) => {
    let q = p;
    for (let i = 0; i < ticks; i++) q = stepPlayer(q, intent, open, []);
    return q;
  };
  const start = at(30, 55);
  const ahead: Intent = { ...idle, forward: 1 };
  const speed = (p: Player) => Math.hypot(p.vx, p.vz);

  it("glides 1.2 times as fast as a walk, and takes its time to get there", () => {
    // Mutation caught: the factor left out, or a walk's friction kept, so
    // the board starts like feet.
    const walk = speed(go(start, ahead, 60));
    const glide = speed(go(start, { ...ahead, hover: true }, 60));
    expect(Math.abs(glide / walk / HOVER_FACTOR - 1)).toBeLessThan(0.02);
    expect(HOVER_FACTOR).toBe(1.2);
    expect(speed(go(start, { ...ahead, hover: true }, 3))).toBeLessThan(
      glide / 2,
    );
  });

  it("goes HOVER_RUN_FACTOR faster with the run key, not a run's twice", () => {
    const slow = speed(go(start, { ...ahead, hover: true }, 90));
    const fast = speed(go(start, { ...ahead, hover: true, run: true }, 90));
    expect(fast / slow).toBeCloseTo(HOVER_RUN_FACTOR, 6);
  });

  it("glides on after letting go, and comes to rest", () => {
    // Mutation caught: a walk's friction with no input (a dead stop), or a
    // glide that never ends.
    const hover: Intent = { ...idle, hover: true };
    const moving = go(start, { ...ahead, hover: true }, 60);
    const later = go(moving, hover, 10);
    const next = stepPlayer(later, hover, open, []);
    expect(distance(next, later)).toBeGreaterThan(0.05);
    const last = go(moving, hover, 90);
    expect(distance(stepPlayer(last, hover, open, []), last)).toBeLessThan(
      0.001,
    );
  });

  it("wins over heavy gravity when both are asked for", () => {
    expect(go(start, { ...ahead, hover: true, heavy: true }, 20)).toEqual(
      go(start, { ...ahead, hover: true }, 20),
    );
  });

  it("never moves the stride, so a ride makes no footstep", () => {
    let p = { ...start, bob: 1.3 };
    for (const run of [false, true]) {
      for (let i = 0; i < 60; i++) {
        p = stepPlayer(p, { ...ahead, hover: true, run }, open, []);
        expect(p.bob).toBe(1.3);
      }
    }
  });

  it("turns and looks as on foot", () => {
    const look: Intent = { ...ahead, turn: 1, lookDx: 12, lookDy: 7 };
    const foot = go(start, look, 15);
    const board = go(start, { ...look, hover: true }, 15);
    expect(board.yaw).toBe(foot.yaw);
    expect(board.pitch).toBe(foot.pitch);
    expect(board.yaw).not.toBe(start.yaw);
    expect(board.pitch).not.toBe(start.pitch);
  });

  it("is stopped by a wall with no part of the circle inside", () => {
    // Mutation caught: the glide's kept speed carried on into the wall
    // after the push-out.
    for (const run of [false, true]) {
      let p = at(30, 12);
      for (let i = 0; i < 120; i++) {
        p = stepPlayer(p, { ...ahead, hover: true, run }, open, []);
        expect(touchesVoid(open, p)).toBe(false);
      }
      expect(p.z).toBeCloseTo(PLAYER_RADIUS, 6);
      expect(p.vz).toBeCloseTo(0, 6);
    }
  });

  /** Every hand-built or canned room, by name. */
  const halls: [string, RoomSpec][] = [
    ["bridge", room],
    ["workshop", generateRoom(CANNED_WORKSHOP)],
    ["hub", hub],
    ["deck", generateDeck(CANNED_DECK, 0)],
    ["hangar", generateDeck(CANNED_HANGAR, 0)],
    ["gallery", galleryRoom()],
    ["hero hall", heroHallRoom()],
    ["lifts hall", liftsHallRoom()],
    ["variants hall", variantsHallRoom()],
    ["console room", consoleRoom()],
    ["airlock", airlockRoom({ domains: CANNED_DOMAINS, here: null })],
  ];

  it("passes no canned hall's thin blocker at run speed", () => {
    // Every blocker under 0.6 m thick, ridden at across its thin side at
    // full speed from both sides, from starts a little apart so every
    // phase of a tick's move meets it. Mutation caught: a tick's move at
    // the ride's run speed taken in one step past a blocker's middle.
    const top = 7 * HOVER_FACTOR * HOVER_RUN_FACTOR;
    let ridden = 0;
    for (const [name, r] of halls) {
      const bs = blockersFor(r);
      for (const b of bs) {
        const alongX = b.x1 - b.x0 < b.z1 - b.z0;
        const [t0, t1] = alongX ? [b.x0, b.x1] : [b.z0, b.z1];
        if (t1 - t0 >= 0.6) continue;
        const mid = alongX ? (b.z0 + b.z1) / 2 : (b.x0 + b.x1) / 2;
        for (const dir of [-1, 1]) {
          for (let i = 0; i < 6; i++) {
            const from =
              (dir > 0 ? t0 : t1) - dir * (PLAYER_RADIUS + 0.02 + i * 0.06);
            let p: Player = alongX
              ? { ...at(from, mid), vx: dir * top }
              : { ...at(mid, from), vz: dir * top };
            // Something else stands there: no run-up on this side.
            if (touchesVoid(r, p) || touchesBlocker(bs, p)) continue;
            ridden++;
            const intent: Intent = {
              ...idle,
              ...(alongX ? { strafe: dir } : { forward: -dir }),
              run: true,
              hover: true,
            };
            for (let k = 0; k < 6; k++) {
              p = stepPlayer(p, intent, r, bs);
              expect(touchesBlocker(bs, p), name).toBe(false);
              expect(touchesVoid(r, p), name).toBe(false);
              const c = alongX ? p.x : p.z;
              const across = alongX ? p.z : p.x;
              // Still on its side while in front of the blocker: sliding
              // round its end is a way past, through it is not.
              const [a0, a1] = alongX ? [b.z0, b.z1] : [b.x0, b.x1];
              if (across > a0 && across < a1)
                expect((c - (dir > 0 ? t0 : t1)) * dir, name).toBeLessThan(0);
              else break;
            }
          }
        }
      }
    }
    expect(ridden).toBeGreaterThan(100);
  });

  it("never rides through a board 2 cm thick", () => {
    const z0 = 30;
    const board: Box = { x0: 0, x1: 60, z0, z1: z0 + 0.02 };
    const intent: Intent = { ...ahead, run: true, hover: true };
    for (let i = 0; i < 40; i++) {
      let p: Player = {
        ...at(30, board.z1 + PLAYER_RADIUS + i * 0.01),
        vz: -7 * HOVER_FACTOR * HOVER_RUN_FACTOR,
      };
      for (let t = 0; t < 20; t++) {
        p = stepPlayer(p, intent, open, [board]);
        expect(p.z).toBeGreaterThanOrEqual(board.z1 + PLAYER_RADIUS - 1e-6);
      }
    }
  });
});

describe("the ride's eye", () => {
  const still = at(3, 3);
  const walking: Player = { ...at(3, 3), vz: -7, bob: 1.1 };

  /** The eye after `ticks` more ticks of riding or not, heavy or not. */
  const stepped = (
    from: RideEye,
    ticks: number,
    hovering: boolean,
    heavy = false,
  ) => {
    let eye = from;
    for (let i = 0; i < ticks; i++) eye = stepRideEye(eye, hovering, heavy);
    return eye;
  };
  const UP = stepped(ON_FOOT, 40, true);

  it("rises in about HOVER_RISE_S and sinks back, held at both ends", () => {
    for (const [from, on, end] of [
      [ON_FOOT, true, 1],
      [UP, false, 0],
    ] as const) {
      let eye = from;
      let ticks = 0;
      while (eye.lift !== end && ticks < 100) {
        const next = stepRideEye(eye, on, false);
        expect((next.lift - eye.lift) * (on ? 1 : -1)).toBeGreaterThan(0);
        expect(next.before).toBe(eye.lift);
        eye = next;
        ticks++;
      }
      expect(Math.abs(ticks / 35 - HOVER_RISE_S)).toBeLessThan(0.05);
      // Held there, and at rest: the next tick has no move left over.
      eye = stepped(eye, 2, on);
      expect(eye).toMatchObject({ lift: end, before: end, speed: 0 });
    }
  });

  it("turns round within a few ticks, wherever the rider changes their mind", () => {
    // Mutations caught: the eye going on to the end before it turns, a turn
    // on the spot (up to 5 cm from one tick's move to the next), an end
    // overshot.
    for (const rising of [true, false])
      for (const after of [1, 5, 10, 15]) {
        let eye = stepped(rising ? ON_FOOT : UP, after, rising);
        let moved = (eye.lift - eye.before) * HOVER_LIFT;
        let turnedAt = 0;
        for (let i = 1; i <= 40; i++) {
          eye = stepRideEye(eye, !rising, false);
          const now = (eye.lift - eye.before) * HOVER_LIFT;
          expect(Math.abs(now - moved)).toBeLessThan(0.01);
          expect(eye.lift).toBeGreaterThanOrEqual(0);
          expect(eye.lift).toBeLessThanOrEqual(1);
          if (turnedAt === 0 && (rising ? now < 0 : now > 0)) turnedAt = i;
          moved = now;
        }
        expect(turnedAt).toBeGreaterThan(0);
        expect(turnedAt).toBeLessThanOrEqual(6);
        expect(eye.lift).toBe(rising ? 0 : 1);
      }
  });

  it("switches the bob at once both ways for a player on foot", () => {
    // Mutation caught: the bob eased for a walker who never rode.
    const heavy = stepRideEye(ON_FOOT, false, true);
    expect(heavy.weight).toBe(1);
    expect(stepRideEye(heavy, false, true).weight).toBe(1);
    expect(stepRideEye(heavy, false, false).weight).toBe(0);
  });

  it("brings the heavy bob in only after the sinking, over HOVER_RISE_S", () => {
    let eye = UP;
    while (eye.lift > 0) {
      expect(eye.weight).toBe(0);
      eye = stepRideEye(eye, false, true);
    }
    let ticks = 1;
    while (eye.weight < 1 && ticks < 100) {
      const next = stepRideEye(eye, false, true);
      expect(next.weight).toBeGreaterThan(eye.weight);
      eye = next;
      ticks++;
    }
    expect(ticks).toBe(Math.ceil(HOVER_RISE_S * 35));
    // Off again half way in: the player is on foot, so at once.
    const half = stepped(UP, 26, false, true);
    expect(half.weight).toBeGreaterThan(0);
    expect(half.weight).toBeLessThan(1);
    expect(stepRideEye(half, false, false).weight).toBe(0);
  });

  it.each([1, 2, 3, 4, 5])(
    "keeps the eye smooth for a heavy walker who gets off after %i ticks",
    (ridden) => {
      // Mutation caught: what is left of the heavy bob dropped at once when
      // the eye is down again (3.5 cm after one tick at the crest).
      for (let phase = 0; phase < 24; phase++) {
        const p: Player = {
          ...at(3, 3),
          vz: -7 * HEAVY_FACTOR,
          bob: (phase / 24) * 2 * Math.PI,
        };
        let ride = stepRideEye(ON_FOOT, false, true);
        const height = () => hoverEye(p, ride.lift, 0, true, ride.weight);
        let before = height();
        let moved = 0;
        for (let i = 0; i < 60; i++) {
          ride = stepRideEye(ride, i < ridden, false);
          const now = height() - before;
          expect(Math.abs(now - moved)).toBeLessThan(0.01);
          before += now;
          moved = now;
        }
        expect(height()).toBe(headBob(p));
        // On foot again, 300G switches at once as ever.
        ride = stepRideEye(ride, false, true);
        expect(ride.weight).toBe(1);
        expect(stepRideEye(ride, false, false).weight).toBe(0);
      }
    },
  );

  it("fades the heavy bob out during the rise", () => {
    let eye = stepRideEye(ON_FOOT, false, true);
    for (let i = 0; i < 10; i++) {
      const next = stepRideEye(eye, true, false);
      expect(next.weight).toBeLessThan(eye.weight);
      expect(next.weight).toBeGreaterThan(0);
      eye = next;
    }
    expect(stepped(eye, 10, true).weight).toBe(0);
  });

  it("goes from the bob to the board and back without a jump", () => {
    // The rise itself is 0.35 m in 0.5 s, so 2 cm a tick on average: what
    // must stay under 1 cm is how much one tick's move differs from the
    // one before it, the start and the end of the rise included. Mutation
    // caught: the lift not eased (2 cm at once at both ends), the bob or
    // the float cut in or out whole.
    for (const quiet of [false, true])
      for (const p of [walking, { ...walking, bob: -1.5 }, still]) {
        for (let phase = 0; phase < 8; phase++) {
          let ride = ON_FOOT;
          let tick = phase * 14;
          let before = hoverEye(p, ride.lift, tick / 35, quiet);
          let moved = 0;
          for (const on of [true, false])
            for (let i = 0; i < 25; i++) {
              ride = stepRideEye(ride, on, false);
              const eye = hoverEye(p, ride.lift, ++tick / 35, quiet);
              const now = eye - before;
              expect(Math.abs(now - moved)).toBeLessThan(0.01);
              expect(Math.abs(now)).toBeLessThan(0.04);
              before = eye;
              moved = now;
            }
        }
      }
  });

  it("floats HOVER_FLOAT either way about HOVER_LIFT, and stands still when asked", () => {
    const heights = Array.from({ length: 321 }, (_, i) =>
      hoverEye(walking, 1, (i / 320) * HOVER_PERIOD_S, false),
    );
    expect(Math.max(...heights)).toBeCloseTo(HOVER_LIFT + HOVER_FLOAT, 9);
    expect(Math.min(...heights)).toBeCloseTo(HOVER_LIFT - HOVER_FLOAT, 9);
    expect(heights.at(-1)).toBeCloseTo(heights[0]!, 9);
    expect([HOVER_LIFT, HOVER_FLOAT, HOVER_PERIOD_S]).toEqual([
      0.35, 0.03, 3.2,
    ]);
    for (const s of [0, 0.4, 0.8, 1.9, 2.4, 77])
      expect(hoverEye(walking, 1, s, true)).toBe(HOVER_LIFT);
  });

  it("is the head bob on foot, exactly", () => {
    for (const s of [0, 0.8, 2.4])
      for (const quiet of [false, true]) {
        expect(hoverEye(walking, 0, s, quiet)).toBe(headBob(walking));
        expect(hoverEye(still, 0, s, quiet)).toBe(headBob(still));
      }
    expect(headBob(walking)).not.toBe(0);
  });

  it("sinks into a heavy walk without a jump, whatever the stride", () => {
    // The same 1 cm rule, with 300G switched on up on the board or in the
    // middle of the rise and the stride going on under it. Mutations
    // caught: the heavy bob taken whole at once (3 cm for a heavy walk), or
    // eased in while the board still sinks (the deep bob comes on top of
    // the end of the lift).
    const stride = (7 * HEAVY_FACTOR * 2.2) / 35 / (HEAVY_FACTOR * 2);
    for (const risen of [5, 8, 12, 40])
      for (let phase = 0; phase < 24; phase++) {
        let p: Player = { ...at(3, 3), vz: -7 * HEAVY_FACTOR, bob: phase / 4 };
        let ride = stepped(ON_FOOT, risen - 1, true);
        const height = () => hoverEye(p, ride.lift, 0, true, ride.weight);
        /** One tick of the stride and the ride, and how far the eye moved. */
        const move = (hovering: boolean, heavy: boolean) => {
          const before = height();
          p = { ...p, bob: p.bob + stride };
          ride = stepRideEye(ride, hovering, heavy);
          return height() - before;
        };
        let moved = move(true, false);
        for (let i = 0; i < 60; i++) {
          const now = move(false, true);
          expect(Math.abs(now - moved)).toBeLessThan(0.01);
          moved = now;
        }
        expect(height()).toBe(headBob(p, true));
        expect(hoverEye(p, 0, 0, true, 0)).toBe(headBob(p));
        expect(hoverEye(p, 1, 0, true, 1)).toBe(HOVER_LIFT);
      }
  });
});

describe("freeSpot", () => {
  const hall = heroHallRoom();
  const index = hall.heroes.findIndex((h) => h.kind === "hoverboard");
  const board = heroFootprint(hall.heroes[index]!);
  const all = blockersFor(hall);
  const cx = (board.x0 + board.x1) / 2;
  const cz = (board.z0 + board.z1) / 2;

  it("answers a free point as it is", () => {
    const p = { x: board.x1 + 1, z: cz };
    expect(touchesBlocker(all, at(p.x, p.z))).toBe(false);
    expect(freeSpot(hall, all, p.x, p.z)).toEqual(p);
    // The board gone, its own middle is free too.
    const left = blockersFor(hall, new Set([index]));
    expect(freeSpot(hall, left, cx, cz)).toEqual({ x: cx, z: cz });
  });

  it("brings a point inside the board's box out at its nearest side", () => {
    // Mutation caught: always the same side, or a push along the long way.
    const R = PLAYER_RADIUS;
    const north = freeSpot(hall, all, cx, board.z0 + 0.03)!;
    expect(north.x).toBe(cx);
    expect(north.z).toBeCloseTo(board.z0 - R, 6);
    const south = freeSpot(hall, all, cx, board.z1 - 0.03)!;
    expect(south.x).toBe(cx);
    expect(south.z).toBeCloseTo(board.z1 + R, 6);
    const west = freeSpot(hall, all, board.x0 + 0.02, cz)!;
    expect(west.x).toBeCloseTo(board.x0 - R, 6);
    expect(west.z).toBe(cz);
    const east = freeSpot(hall, all, board.x1 - 0.02, cz)!;
    expect(east.x).toBeCloseTo(board.x1 + R, 6);
    expect(east.z).toBe(cz);
  });

  it("gets the player out from every place the board can come back on", () => {
    // A ride can end anywhere the circle fits once the board is gone. In a
    // generated room the board stands in a corner cell, where the way out
    // at its nearest side can lead into the wall and straight back.
    // The canned bridge has a neighbour that draws the board since
    // GAME_VERSION 5, so none of its rooms had one: these are workshops.
    // Mutation caught: the walk's push-out alone, which gives up there.
    const corner = generateRoom({ ...CANNED_WORKSHOP, permalink: "ride-100" });
    const beside = generateRoom({ ...CANNED_WORKSHOP, permalink: "ride-43" });
    let tried = 0;
    for (const r of [hall, corner, beside]) {
      const at0 = r.heroes.findIndex((h) => h.kind === "hoverboard");
      const box = heroFootprint(r.heroes[at0]!);
      const with0 = blockersFor(r);
      const without = blockersFor(r, new Set([at0]));
      const R = PLAYER_RADIUS;
      for (let x = box.x0 - R; x <= box.x1 + R; x += 0.05)
        for (let z = box.z0 - R; z <= box.z1 + R; z += 0.05) {
          const p = at(x, z);
          if (touchesVoid(r, p) || touchesBlocker(without, p)) continue;
          tried++;
          const out = freeSpot(r, with0, x, z);
          expect(out, `${String(x)}, ${String(z)}`).not.toBeNull();
          const q = at(out!.x, out!.z);
          expect(touchesVoid(r, q) || touchesBlocker(with0, q)).toBe(false);
          expect(distance(q, p)).toBeLessThan(0.8);
        }
    }
    expect(tried).toBeGreaterThan(500);
  });

  it("answers null where the player fits nowhere near", () => {
    const shut: Box = { x0: 0, x1: hall.width * CELL, z0: 0, z1: 0 };
    shut.z1 = hall.depth * CELL;
    expect(freeSpot(hall, [shut], 10, 10)).toBeNull();
  });
});
