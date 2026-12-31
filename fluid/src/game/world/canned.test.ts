/**
 * The model gallery's room: one of everything the station can draw, laid
 * out so each piece can be walked up to and judged, and valid enough that
 * the renderer, the light grid and the movement code take it as they take
 * a generated room.
 */

import { describe, expect, it } from "vitest";

import { lightGrid } from "../render/lightgrid";
import { GAME_VERSION } from "../version";
import { BAY, isFloor, wallRuns } from "./layout";
import {
  decorFootprint,
  footprintOf,
  heroBlocker,
  heroFootprint,
  HERO_FOOTING,
  pipeRunBox,
  propFootprint,
} from "./footprints";
import {
  HANGAR_HERO_KINDS,
  HERO_CATALOGUE,
  HERO_KINDS,
  faceCentre,
  heroEdges,
  heroReserve,
  standsFree,
} from "./heroes";
import { blockersFor, PLAYER_RADIUS, spawnPlayer } from "./move";
import { PROP_CATALOGUE, PROP_KINDS } from "./props";
import {
  CURIO_CATALOGUE,
  CURIO_KINDS,
  CURIO_ORDER,
  curioBox,
  curioFits,
  curiosClash,
  hostSurfaces,
  type HostSurface,
} from "./curios";
import {
  dressingSites,
  edgeKey,
  edgeOf as anchorEdge,
  fitsFloor,
  turnForSide,
  wallAnchor,
} from "./sites";
import { spotView } from "../dev/spots";
import {
  CANNED_DECK,
  CANNED_HANGAR,
  GALLERY_HALL_PROPS,
  cannedDeckRoom,
  cannedHangarRoom,
  galleryRoom,
  heroHallRoom,
  liftsHallRoom,
  row,
  VARIANTS_HALL_COUNCIL,
  VARIANTS_HALL_DECOR,
  variantsHallRoom,
} from "./canned";
import { plainFinish } from "./finish";
import { MACHINE_KINDS } from "./generate";
import { VARIANT_COUNTS } from "./variants";
import { ACCENT_STRIPE } from "../render/geometry";
import { DECAL_TILES } from "../render/textures";
import { bayNumber, deckNumber } from "./decals";
import { generateDeck } from "./deck";
import { escapeFits } from "./escape";
import { CELL } from "./units";
import type {
  Box,
  DecorKind,
  DoorStyle,
  Fixture,
  Hero,
  MachineKind,
  Prop,
  RoomSpec,
  Side,
  WallSlot,
} from "./types";

/**
 * The wall edge a wall or ceiling prop is anchored on (ruling 1), recovered
 * from its turn and anchor point: the inverse of `wallAnchor`.
 */
const SIDE_OF_TURN: readonly Side[] = ["s", "w", "n", "e"];
function edgeOf(p: Prop): WallSlot {
  const side = SIDE_OF_TURN[p.turn];
  if (side === undefined) throw new Error(`bad turn ${String(p.turn)}`);
  switch (side) {
    case "n":
      return { x: p.x - 0.5, y: p.y, side };
    case "s":
      return { x: p.x - 0.5, y: p.y - 1, side };
    case "w":
      return { x: p.x, y: p.y - 0.5, side };
    case "e":
      return { x: p.x - 1, y: p.y - 0.5, side };
  }
}

/**
 * Every decor kind and door style, as the keys of a record the compiler
 * holds to the union: a kind added to `DecorKind` or `DoorStyle` and not
 * here fails the typecheck, so the gallery test cannot silently miss it.
 */
const DECOR_KINDS = Object.keys({
  "command-console": true,
  "captain-chair": true,
  "round-table": true,
  "council-chair": true,
  generator: true,
  "pipe-run": true,
  "shelf-row": true,
  "lab-island": true,
  "specimen-tank": true,
} satisfies Record<DecorKind, true>) as DecorKind[];

const DOOR_STYLES = Object.keys({
  sliding: true,
  bulkhead: true,
  blast: true,
} satisfies Record<DoorStyle, true>) as DoorStyle[];

const FIXTURE_KINDS = Object.keys({
  door: true,
  hatch: true,
  machine: true,
  placard: true,
  portal: true,
  poster: true,
  terminal: true,
  lift: true,
  screen: true,
  exit: true,
} satisfies Record<Fixture["kind"], true>) as Fixture["kind"][];

/**
 * The fixture kinds an engram room carries: every kind but the station's
 * lift, screen and exit (M3 C7, C20, C28), which the gallery room does not
 * hold. They are judged in their own canned hall (`liftsHallRoom`), whose
 * test pins that the two rooms together carry every kind.
 */
const STATION_KINDS: readonly Fixture["kind"][] = ["lift", "screen", "exit"];
const ENGRAM_ROOM_KINDS = FIXTURE_KINDS.filter(
  (k) => !STATION_KINDS.includes(k),
);

const MACHINES = Object.keys({
  workbench: true,
  "lab-bench": true,
  "server-rack": true,
  "cryo-pod": true,
  fabricator: true,
  hydroponics: true,
  "nav-table": true,
  "comms-array": true,
  "reactor-coupling": true,
  "cargo-loader": true,
  "med-scanner": true,
  containment: true,
} satisfies Record<MachineKind, true>) as MachineKind[];

function inside(r: RoomSpec["hall"], x: number, y: number) {
  return x >= r.x0 && x < r.x1 && y >= r.y0 && y < r.y1;
}

function overlaps(a: Box, b: Box) {
  return a.x0 < b.x1 && b.x0 < a.x1 && a.z0 < b.z1 && b.z0 < a.z1;
}

describe("galleryRoom", () => {
  const room = galleryRoom();
  const of = <K extends Fixture["kind"]>(kind: K) =>
    room.fixtures.filter(
      (f): f is Extract<Fixture, { kind: K }> => f.kind === kind,
    );

  it("is a v2 room with a hall and four bays east of it", () => {
    expect(room.version).toBe(GAME_VERSION);
    expect(room.grid).toHaveLength(room.depth);
    for (const row of room.grid) expect(row).toHaveLength(room.width);
    expect(room.hall.x0).toBe(0);
    expect(room.bays).toHaveLength(4);
    expect(room.width).toBe(room.hall.x1 + 4 * (BAY + 1));
    expect(room.condition).toBe("clean");
    expect(room.dropped).toBe(0);
  });

  it("carries one of every engram room's fixture kind", () => {
    // The lift, the screen and the exit are judged in `liftsHallRoom`,
    // whose test pins that the two rooms together carry every kind.
    const kinds = new Set(room.fixtures.map((f) => f.kind));
    expect(ENGRAM_ROOM_KINDS).toHaveLength(7);
    expect([...kinds].sort()).toEqual([...ENGRAM_ROOM_KINDS].sort());
  });

  it("carries every door style open, and both sealed ways", () => {
    const doors = of("door");
    for (const style of DOOR_STYLES) {
      expect(doors.some((d) => d.style === style && d.address !== null)).toBe(
        true,
      );
    }
    const sealed = [...doors, ...of("portal")]
      .map((d) => d.sealedLabel)
      .filter((l) => l !== null);
    expect(new Set(sealed)).toEqual(new Set(["?FILE NOT FOUND", "NO ROUTE"]));
    const portals = of("portal");
    expect(portals.some((p) => p.crossDomain && p.address !== null)).toBe(true);
    expect(portals.some((p) => !p.crossDomain && p.address !== null)).toBe(
      true,
    );
  });

  it("carries every machine kind once, all of them in the bays", () => {
    const machines = of("machine");
    expect(machines.map((m) => m.machine).sort()).toEqual([...MACHINES].sort());
    for (const m of machines) {
      expect(inside(room.hall, m.slot.x, m.slot.y)).toBe(false);
    }
  });

  it("carries every decor kind once, in the hall", () => {
    expect(room.decor.map((d) => d.kind).sort()).toEqual(
      [...DECOR_KINDS].sort(),
    );
    for (const d of room.decor) {
      expect(inside(room.hall, Math.floor(d.x), Math.floor(d.y))).toBe(true);
    }
  });

  it("puts every fixture in its own slot on a floor cell", () => {
    const keys = room.fixtures.map(
      (f) => `${f.slot.x},${f.slot.y},${f.slot.side}`,
    );
    expect(new Set(keys).size).toBe(keys.length);
    for (const f of room.fixtures) {
      expect(isFloor(room.grid, f.slot.x, f.slot.y)).toBe(true);
    }
    expect(isFloor(room.grid, room.spawn.x, room.spawn.y)).toBe(true);
  });

  it("lets nothing that blocks overlap anything else that blocks", () => {
    const boxes = [
      ...room.fixtures.map(footprintOf),
      ...room.decor.map(decorFootprint),
      ...room.props.map(propFootprint),
    ].filter((b) => b !== null);
    expect(blockersFor(room)).toHaveLength(boxes.length);
    for (let i = 0; i < boxes.length; i++) {
      for (let j = i + 1; j < boxes.length; j++) {
        const a = boxes[i];
        const b = boxes[j];
        if (a === undefined || b === undefined) continue;
        expect(overlaps(a, b), `boxes ${String(i)} and ${String(j)}`).toBe(
          false,
        );
      }
    }
  });

  it("lights every floor cell", () => {
    const grid = lightGrid(room);
    for (let y = 0; y < room.depth; y++) {
      for (let x = 0; x < room.width; x++) {
        if (!isFloor(room.grid, x, y)) continue;
        expect(grid.zoneOfCell[y * room.width + x]).toBeGreaterThanOrEqual(0);
      }
    }
  });

  it("carries every prop kind and variant exactly once, a run counting once per variant", () => {
    for (const kind of PROP_KINDS) {
      const entry = PROP_CATALOGUE[kind];
      for (let variant = 0; variant < entry.variants; variant++) {
        const matches = room.props.filter(
          (p) => p.kind === kind && p.variant === variant,
        );
        expect(matches.length, `${kind} ${String(variant)}`).toBe(
          entry.run ? 2 : 1,
        );
      }
    }
  });

  it("puts every wall prop on a free wall edge that is no fixture edge, one to an edge", () => {
    const sites = dressingSites(room);
    const fixtureEdges = new Set(room.fixtures.map((f) => edgeKey(f.slot)));
    const seenWall = new Set<string>();
    const seenCeiling = new Set<string>();
    for (const p of room.props) {
      if (p.anchor !== "wall" && p.anchor !== "ceiling") continue;
      if (PROP_CATALOGUE[p.kind].span) continue;
      const e = edgeOf(p);
      const k = edgeKey(e);
      expect(wallAnchor(e), `${p.kind} ${k}`).toEqual({
        x: p.x,
        y: p.y,
        turn: p.turn,
      });
      expect(p.turn, `${p.kind} ${k}`).toBe(turnForSide(e.side));
      expect(sites.free.has(k), `${p.kind} ${k}`).toBe(true);
      expect(fixtureEdges.has(k), `${p.kind} ${k}`).toBe(false);
      const seen = p.anchor === "wall" ? seenWall : seenCeiling;
      expect(seen.has(k), `${p.kind} ${k} twice`).toBe(false);
      seen.add(k);
    }
    expect(seenWall.size).toBeGreaterThan(0);
    expect(seenCeiling.size).toBeGreaterThan(0);
  });

  it("puts every ceiling prop on bay 3's or bay 4's north wall edge", () => {
    const propBays = room.bays.slice(2, 4);
    for (const p of room.props) {
      if (p.anchor !== "ceiling") continue;
      if (PROP_CATALOGUE[p.kind].span) continue;
      const e = edgeOf(p);
      expect(e.side).toBe("n");
      expect(
        propBays.some(
          (b) => e.x >= b.x0 && e.x < b.x1 && e.y >= b.y0 && e.y < b.y1,
        ),
      ).toBe(true);
    }
  });

  it("hangs every span over row 6 of bay 3 or bay 4, along x", () => {
    const propBays = room.bays.slice(2, 4);
    const spans = room.props.filter((p) => PROP_CATALOGUE[p.kind].span);
    expect(spans).toHaveLength(4);
    for (const p of spans) {
      expect(p.anchor).toBe("ceiling");
      expect(p.turn).toBe(0);
      expect(p.y).toBe(6.5);
      const first = p.x - 1; // the segment's first cell
      expect(Number.isInteger(first)).toBe(true);
      expect(propBays.some((b) => first >= b.x0 && first + 1 < b.x1)).toBe(
        true,
      );
    }
  });

  it("centres every floor prop but the rare kinds on rows 1, 3, 5 or 7 of bays 3 and 4, turn 0", () => {
    const propBays = room.bays.slice(2, 4);
    // The rare floor kinds stand at fixed points in the hall instead
    // (`GALLERY_HALL_PROPS`, 2.6d C19): the bays hold too few cells for them.
    const floorProps = room.props.filter(
      (p) => p.anchor === "floor" && !PROP_CATALOGUE[p.kind].rare,
    );
    expect(floorProps.length).toBeGreaterThan(0);
    for (const p of floorProps) {
      expect(p.turn).toBe(0);
      expect(p.x % 1).toBeCloseTo(0.5, 6);
      expect(p.y % 1).toBeCloseTo(0.5, 6);
      const cx = Math.floor(p.x);
      const cy = Math.floor(p.y);
      expect([1, 3, 5, 7]).toContain(cy);
      expect(
        propBays.some(
          (b) => cx >= b.x0 && cx < b.x1 && cy >= b.y0 && cy < b.y1,
        ),
      ).toBe(true);
    }
  });

  it("puts the gallery's floor props but the rare kinds on rows 1, 3, 5 and then 7 of bays 3 and 4, never before a keep-clear wall prop", () => {
    const propBays = room.bays.slice(2, 4);
    // The rare floor kinds stand at fixed points in the hall instead
    // (`GALLERY_HALL_PROPS`, 2.6d C19): the bays hold too few cells for them.
    const floor = room.props.filter(
      (p) => p.anchor === "floor" && !PROP_CATALOGUE[p.kind].rare,
    );
    const kinds = new Map(
      room.props
        .filter((p) => p.anchor === "wall")
        .map(
          (p) =>
            [
              `${String(Math.floor(p.x))},${String(Math.floor(p.y))}`,
              p.kind,
            ] as const,
        ),
    );
    for (const p of floor) {
      const cx = Math.floor(p.x);
      const cy = Math.floor(p.y);
      expect([1, 3, 5, 7]).toContain(cy);
      expect(propBays.some((b) => cx > b.x0 && cx < b.x1 - 1)).toBe(true);
      if (cy === 7) {
        // A south wall prop's anchor lies on the cell's south edge (y = 8):
        // wallAnchor's "s" case returns { x: e.x + 0.5, y: e.y + 1 }, and a
        // row-7 cell's south edge is the cell y = 7's "s" slot, so e.y + 1 =
        // 8 is exactly the key a row-7 cell's south neighbour is stored
        // under.
        const k = kinds.get(`${String(cx)},8`);
        expect(k === undefined || !PROP_CATALOGUE[k].keepClear).toBe(true);
      }
    }
    expect(floor.filter((p) => Math.floor(p.y) === 7).length).toBeGreaterThan(
      0,
    );
  });

  it("stands every rare floor prop at its hall point, off every lane, framed from its front (2.6d C19)", () => {
    // Its boxes against every other blocker are held by "lets nothing that
    // blocks overlap anything else that blocks" above.
    // Mutation caught: a rare kind left in the bays' loop (the bays run out
    // of cells), or a hall point moved into a lane.
    const rare = room.props.filter(
      (p) => p.anchor === "floor" && PROP_CATALOGUE[p.kind].rare,
    );
    expect(
      rare.map((p) => [p.kind, p.variant, p.x, p.y, p.turn]).sort(),
    ).toEqual(GALLERY_HALL_PROPS.map((r) => [...r]).sort());
    const lanes = dressingSites(room).lanes;
    for (const p of rare) {
      const box = propFootprint(p);
      if (box === null) throw new Error("a floor prop has a box");
      expect(
        lanes.some((l) => overlaps(box, l)),
        p.kind,
      ).toBe(false);
      expect(
        spotView(
          room,
          `prop:${p.kind}:${String(room.props.filter((q) => q.kind === p.kind).indexOf(p))}`,
        ),
        p.kind,
      ).not.toBeNull();
    }
  });

  it("is the same room every time", () => {
    expect(JSON.stringify(galleryRoom())).toBe(JSON.stringify(room));
  });

  it("lays a tag, a scribble and a plate on bay walls no prop or fixture takes (0.25.1)", () => {
    // Mutation caught: a gallery decal on a prop's or a fixture's edge, on
    // the hall's walls, two on one edge, or one of the three left out.
    expect(room.decals.map((d) => d.kind)).toEqual([
      "tag",
      "scribble",
      "plate",
    ]);
    const sites = dressingSites(room);
    const wallProps = new Set(
      room.props
        .filter((p) => p.anchor === "wall")
        .map((p) => edgeKey(anchorEdge(p))),
    );
    const edges = room.decals.map((d) => edgeKey(anchorEdge(d)));
    expect(new Set(edges).size).toBe(3);
    room.decals.forEach((d, i) => {
      const e = anchorEdge(d);
      const k = edges[i]!;
      expect(d.on).toBe("wall");
      expect(sites.free.has(k), k).toBe(true);
      expect(wallProps.has(k), k).toBe(false);
      expect(
        room.bays.some(
          (b) => e.x >= b.x0 && e.x < b.x1 && e.y >= b.y0 && e.y < b.y1,
        ),
      ).toBe(true);
    });
  });
});

/**
 * True when a circle of the player's radius at (x, z) overlaps the box, the
 * same clamp-and-distance check `move.ts` collides the player with.
 */
function circleOverlapsBox(x: number, z: number, b: Box): boolean {
  const nx = Math.max(b.x0, Math.min(x, b.x1));
  const nz = Math.max(b.z0, Math.min(z, b.z1));
  const dx = x - nx;
  const dz = z - nz;
  return dx * dx + dz * dz < PLAYER_RADIUS * PLAYER_RADIUS;
}

/**
 * The host surface a curio's box sits exactly inside, or undefined: shared
 * by the hero hall's and the gallery's own curio tests.
 */
function hostOf(room: RoomSpec, c: RoomSpec["curios"][number]) {
  const box = curioBox(c);
  return hostSurfaces(room).find(
    (s) =>
      Math.abs(s.h - c.h) < 1e-6 &&
      box.x0 >= s.box.x0 - 1e-6 &&
      box.x1 <= s.box.x1 + 1e-6 &&
      box.z0 >= s.box.z0 - 1e-6 &&
      box.z1 <= s.box.z1 + 1e-6,
  );
}

describe("liftsHallRoom (M3 C7, C24, C28)", () => {
  const room = liftsHallRoom();

  it("holds one lift, one screen with a key line and one exit, each on a wall edge of its own", () => {
    // Mutation caught: a kind dropped from the hall or doubled, two
    // fixtures on one edge, a fixture off the wall, the screen's key line
    // lost, the lift off the entrance edge.
    const count = (kind: Fixture["kind"]) =>
      room.fixtures.filter((f) => f.kind === kind).length;
    expect(STATION_KINDS.length).toBe(3);
    for (const kind of STATION_KINDS) expect(count(kind), kind).toBe(1);
    const walls = new Set(wallRuns(room.grid).flat().map(edgeKey));
    const edges = room.fixtures.map((f) => edgeKey(f.slot));
    for (const e of edges) expect(walls.has(e), e).toBe(true);
    expect(new Set(edges).size).toBe(edges.length);
    const screen = room.fixtures.find((f) => f.kind === "screen");
    if (screen?.kind !== "screen") throw new Error("no screen");
    expect(screen.keys.length).toBeGreaterThan(0);
    for (const k of screen.keys) expect(screen.lines[k]).toBeDefined();
    const lift = room.fixtures.find((f) => f.kind === "lift");
    expect(lift?.slot).toEqual({ ...room.entrance, side: "s" });
  });

  it("carries, with the gallery, every fixture kind", () => {
    // Mutation caught: a kind dropped from the hall (or from the gallery).
    const kinds = new Set(
      [...galleryRoom().fixtures, ...room.fixtures].map((f) => f.kind),
    );
    expect(FIXTURE_KINDS.length).toBe(10);
    expect([...kinds].sort()).toEqual([...FIXTURE_KINDS].sort());
  });

  it("is the same room on every call", () => {
    // Mutation caught: a random or clock-driven pick in the hall.
    expect(JSON.stringify(liftsHallRoom())).toBe(JSON.stringify(room));
  });
});

describe("heroHallRoom", () => {
  const hall = heroHallRoom();

  it("holds one of every hero kind and variant", () => {
    const counts = new Map<string, number>();
    for (const h of hall.heroes) {
      const key = `${h.kind}:${String(h.variant)}`;
      counts.set(key, (counts.get(key) ?? 0) + 1);
    }
    const expected = new Map<string, number>();
    // The hangar kinds are too tall for this hall: the canned hangar shows
    // them.
    for (const kind of HERO_KINDS.filter((k) => !HANGAR_HERO_KINDS.includes(k)))
      for (let variant = 0; variant < HERO_CATALOGUE[kind].variants; variant++)
        expected.set(`${kind}:${String(variant)}`, 1);
    expect(counts).toEqual(expected);
  });

  it("lets no blocking hero overlap another, and stands every hero on the hall's floor", () => {
    const blockers: { h: Hero; box: Box }[] = [];
    for (const h of hall.heroes) {
      const box = heroBlocker(h);
      if (box !== null) blockers.push({ h, box });
    }
    for (let i = 0; i < blockers.length; i++)
      for (let j = i + 1; j < blockers.length; j++) {
        const a = blockers[i];
        const b = blockers[j];
        if (a === undefined || b === undefined) continue;
        expect(overlaps(a.box, b.box), `${a.h.kind} ${b.h.kind}`).toBe(false);
      }

    const wallEdges = new Set(wallRuns(hall.grid).flat().map(edgeKey));
    for (const h of hall.heroes) {
      if (heroBlocker(h) !== null) {
        expect(fitsFloor(hall, heroFootprint(h)), h.kind).toBe(true);
      }
      if (HERO_FOOTING[h.kind] === "free") continue;
      for (const e of heroEdges(h)) {
        expect(wallEdges.has(edgeKey(e)), h.kind).toBe(true);
      }
    }
  });

  it("stands its police box free, a walkway all round it, facing the hall's centre (2.6e)", () => {
    // Mutation caught: the box put back on a wall's edge, or turned away
    // from the hall.
    const room = heroHallRoom();
    const box = room.heroes.find((h) => h.kind === "police-box");
    if (box === undefined) throw new Error("no police box");
    expect(standsFree(room, heroFootprint(box))).toBe(true);
    expect(box.turn).toBe(faceCentre(room.hall, box.x, box.y));
  });

  it("keeps the entrance and the spawn clear", () => {
    const blockers = blockersFor(hall);
    const player = spawnPlayer(hall);
    for (const b of blockers) {
      expect(circleOverlapsBox(player.x, player.z, b)).toBe(false);
    }
  });

  it("is the same room on every call", () => {
    expect(JSON.stringify(heroHallRoom())).toBe(JSON.stringify(hall));
  });

  it("stands every round table and the lab island clear of the heroes, the lanes and each other (0.25.1)", () => {
    // Mutation caught: a table or the island moved into a hero's reserve
    // or onto a lane (the entrance lane up column 11), or two pieces
    // overlapping.
    expect(hall.decor.filter((d) => d.kind === "round-table")).toHaveLength(5);
    expect(hall.decor.filter((d) => d.kind === "lab-island")).toHaveLength(1);
    const tables = hall.decor;
    expect(tables).toHaveLength(6);
    const reserve = heroReserve(hall.heroes).boxes;
    const heroBoxes = hall.heroes.flatMap((h) => {
      const blocker = heroBlocker(h);
      return blocker === null
        ? [heroFootprint(h)]
        : [blocker, heroFootprint(h)];
    });
    const lanes = dressingSites(hall).lanes;
    const feet = tables.map((d) => {
      const f = decorFootprint(d);
      if (f === null) throw new Error("a round table has a footprint");
      return f;
    });
    feet.forEach((f, i) => {
      const at = `table ${String(i)}`;
      for (const b of reserve)
        expect(overlaps(f, b), `${at} reserve`).toBe(false);
      for (const b of heroBoxes)
        expect(overlaps(f, b), `${at} hero`).toBe(false);
      for (const b of lanes) expect(overlaps(f, b), `${at} lane`).toBe(false);
      feet.forEach((g, j) => {
        if (j !== i)
          expect(overlaps(f, g), `${at} table ${String(j)}`).toBe(false);
      });
    });
  });

  it("holds one of every curio kind and variant, each fitting its host's surface", () => {
    const counts = new Map<string, number>();
    for (const c of hall.curios) {
      const key = `${c.kind}:${String(c.variant)}`;
      counts.set(key, (counts.get(key) ?? 0) + 1);
    }
    const expected = new Map<string, number>();
    for (const kind of CURIO_KINDS)
      for (let variant = 0; variant < CURIO_CATALOGUE[kind].variants; variant++)
        expected.set(`${kind}:${String(variant)}`, 1);
    expect(counts).toEqual(expected);

    for (const c of hall.curios) {
      const s = hostOf(hall, c);
      expect(s, `${c.kind}:${String(c.variant)}`).toBeDefined();
      if (s !== undefined) expect(curioFits(hall, c, s)).toBe(true);
    }

    for (let i = 0; i < hall.curios.length; i++)
      for (let j = i + 1; j < hall.curios.length; j++) {
        const a = hall.curios[i];
        const b = hall.curios[j];
        if (a === undefined || b === undefined) continue;
        expect(curiosClash(a, b), `${a.kind} ${b.kind}`).toBe(false);
      }

    expect([...hall.curios].sort(CURIO_ORDER)).toEqual(hall.curios);
  });

  it("lays every row along its host's local a axis: a curio row's centres differ only there, never along d", () => {
    // `row` lays a surface's curios along the host's own wall-parallel `a`
    // axis (world x at an even
    // turn, world z at an odd one, `turnedPoint` in `footprints.ts`), never
    // along `d`, the axis running from the wall into the room. Grouped by
    // the surface's own key (its anchor ints and token, since the hall's
    // round tables share their tokens), since `hostOf` recomputes
    // `hostSurfaces` per call and never returns the same object twice.
    const groups = new Map<
      string,
      { turn: number; along: number; cross: number }[]
    >();
    for (const c of hall.curios) {
      const s = hostOf(hall, c);
      if (s === undefined) continue;
      const box = curioBox(c);
      const cx = (box.x0 + box.x1) / 2;
      const cz = (box.z0 + box.z1) / 2;
      const aIsX = (((Math.round(s.turn) % 4) + 4) % 4) % 2 === 0;
      const point = {
        turn: s.turn,
        along: aIsX ? cx : cz,
        cross: aIsX ? cz : cx,
      };
      const key = s.key.join(",");
      const list = groups.get(key) ?? [];
      list.push(point);
      groups.set(key, list);
    }
    let rowsChecked = 0;
    for (const [host, points] of groups) {
      if (points.length < 2) continue;
      rowsChecked++;
      const cross = new Set(points.map((p) => Math.round(p.cross * 1e6)));
      expect(cross.size, `${host}: cross-axis centres`).toBe(1);
      const along = new Set(points.map((p) => Math.round(p.along * 1e6)));
      expect(along.size, `${host}: along-axis centres`).toBe(points.length);
    }
    // The mess table, the tube bench, the laser desk, the first round
    // table's place 0, place 2 and south under spot, and the second round
    // table's place 0 (0.25.1) each carry more than one curio; a row of
    // one (the gun bench, the first round table's places 1 and 3, the
    // pizza boxes) has nothing to compare.
    expect(rowsChecked).toBe(7);
  });
});

describe("the canned hangar and the canned deck as the gallery shows them", () => {
  it("stands every hangar hero in the canned hangar, whatever its seed draws", () => {
    // Mutation caught: the hall left to the seed, or its own heroes dropped.
    const room = cannedHangarRoom();
    const plain = generateDeck(CANNED_HANGAR, 0);
    const isPad = (h: Hero) => HANGAR_HERO_KINDS.includes(h.kind);
    expect(
      room.heroes
        .filter(isPad)
        .map((h) => h.kind)
        .sort(),
    ).toEqual([...HANGAR_HERO_KINDS].sort());
    expect(room.heroes.filter((h) => !isPad(h))).toEqual(
      plain.heroes.filter((h) => !isPad(h)),
    );
    expect(room.fixtures).toEqual(plain.fixtures);
    expect(cannedHangarRoom()).toEqual(room);
    for (const h of room.heroes)
      for (const p of room.props) {
        const foot = propFootprint(p);
        if (foot !== null)
          expect(overlaps(foot, heroFootprint(h)), `${h.kind} ${p.kind}`).toBe(
            false,
          );
      }
  });

  it("stands one snow screen on either section of the canned deck, clear of its lane", () => {
    // Mutation caught: the gallery's deck left without the screen, since the
    // canned folder is no root.
    for (const section of [0, 1]) {
      const room = cannedDeckRoom(section);
      const plain = generateDeck(CANNED_DECK, section);
      const screens = room.heroes.filter((h) => h.kind === "snow-screen");
      expect(screens).toHaveLength(1);
      expect(room.heroes.filter((h) => h.kind !== "snow-screen")).toEqual(
        plain.heroes,
      );
      const lane = {
        x0: room.entrance.x * CELL,
        x1: (room.entrance.x + 1) * CELL,
        z0: 0,
        z1: room.depth * CELL,
      };
      for (const h of screens)
        expect(overlaps(heroFootprint(h), lane)).toBe(false);
      for (const p of room.props) {
        const foot = propFootprint(p);
        if (foot !== null) expect(overlaps(foot, lane), p.kind).toBe(false);
      }
    }
  });
});

describe("galleryRoom curios", () => {
  const room = galleryRoom();

  it("shows a curio on every non-hero host kind", () => {
    const hosts = new Set<string>();
    for (const c of room.curios) {
      const s = hostOf(room, c);
      expect(s, c.kind).toBeDefined();
      if (s === undefined) continue;
      expect(curioFits(room, c, s), c.kind).toBe(true);
      hosts.add(s.host);
    }
    expect([...hosts].sort()).toEqual(
      [
        "terminal",
        "machine:workbench",
        "machine:lab-bench",
        "decor:lab-island",
        "decor:round-table",
        "prop:storage-shelf",
        "prop:filing-cabinet",
        "prop:crate",
      ].sort(),
    );

    const heights = (host: string) =>
      new Set(
        room.curios
          .filter((c) => hostOf(room, c)?.host === host)
          .map((c) => c.h),
      );
    // terminal: its desk end only (a terminal has no under spot).
    expect(heights("terminal").size).toBe(1);
    // machine:workbench: top and shelf (the shelf carries both under-desk
    // curios, the trap and the fuel case, side by side).
    expect(heights("machine:workbench").size).toBe(2);
    // prop:storage-shelf: a v1 level and the v0 top.
    expect(heights("prop:storage-shelf").size).toBe(2);
    // prop:filing-cabinet: its two variants' tops.
    expect(heights("prop:filing-cabinet").size).toBe(2);
  });

  it("gives every curio its own seed, in the gallery and in the hero hall", () => {
    const hall = heroHallRoom();
    for (const [name, curios] of [
      ["gallery", room.curios],
      ["hero hall", hall.curios],
    ] as const) {
      const seeds = curios.map((c) => c.seed);
      expect(new Set(seeds).size, name).toBe(seeds.length);
    }
  });
});

describe("row", () => {
  /** A free-standing 0.5 by 0.5 m desk surface, turn 0, for a synthetic row. */
  const NARROW_DESK: HostSurface = {
    host: "test:narrow-desk",
    anchorOf: {},
    box: { x0: 0, x1: 0.5, z0: 0, z1: 0.5 },
    h: 0.7,
    clear: 1.3,
    cls: "desk",
    turn: 0,
    free: true,
    key: [0, 0, "test-0"],
  };

  it("throws, naming the host and the kind, when a row does not fit", () => {
    // The pocket console (0.1 m) fits alone; the laptop (0.41 m) also fits
    // the 0.46 m budget alone, but not after the console and two gaps have
    // already used 0.16 m of it (0.16 + 0.41 = 0.57 m, over the 0.46 m
    // budget): a cumulative overflow `curioOn`'s own per-item size check
    // never sees, since it only ever looks at one item against the bare
    // surface.
    expect(() =>
      row(NARROW_DESK, [
        { kind: "pocket-console", variant: 0, seed: 1 },
        { kind: "beige-laptop", variant: 0, seed: 2 },
      ]),
    ).toThrowError(/beige-laptop.*test:narrow-desk/);
  });

  it("still lays out a row that fits", () => {
    const curios = row(NARROW_DESK, [
      { kind: "pocket-console", variant: 0, seed: 1 },
    ]);
    expect(curios).toHaveLength(1);
    expect(curios[0]?.kind).toBe("pocket-console");
  });
});

describe("the showcase halls' escape hatches", () => {
  const halls = [
    ["the gallery", galleryRoom(), 0],
    ["the variants hall", variantsHallRoom(), 1],
  ] as const;

  it("hang on a free bay wall, with no prop and no decal on the edge", () => {
    // Mutation caught: a hatch on a prop's or a decal's edge, on the hall's
    // wall, or both of one variant.
    for (const [name, room, variant] of halls) {
      const e = room.escape!;
      expect(e.variant, name).toBe(variant);
      expect(escapeFits(room)(e.slot), name).toBe(true);
      const k = edgeKey(e.slot);
      const taken = [
        ...room.props.filter((p) => p.anchor !== "floor"),
        ...room.decals.filter((d) => d.on === "wall"),
      ].map((p) => edgeKey(anchorEdge(p)));
      expect(taken, name).not.toContain(k);
      expect(
        room.bays.some(
          (b) =>
            e.slot.x >= b.x0 &&
            e.slot.x < b.x1 &&
            e.slot.y >= b.y0 &&
            e.slot.y < b.y1,
        ),
        name,
      ).toBe(true);
    }
  });

  it("sit after the curios and before the finish, and only there", () => {
    for (const [name, room] of halls) {
      const keys = Object.keys(room);
      expect(keys.indexOf("escape"), name).toBe(keys.indexOf("curios") + 1);
      expect(keys.indexOf("finish"), name).toBe(keys.indexOf("escape") + 1);
    }
    expect(heroHallRoom().escape).toBeUndefined();
    expect(liftsHallRoom().escape).toBeUndefined();
  });
});

describe("the variants hall (2.7 C24)", () => {
  const room = variantsHallRoom();
  it("stands every machine, terminal and decor variant once, in hall order", () => {
    // Mutation caught: a variant missing, or a count raised without the hall following.
    const machines = room.fixtures.filter((f) => f.kind === "machine");
    const want = MACHINE_KINDS.flatMap((m) =>
      Array.from(
        { length: VARIANT_COUNTS.machine[m] },
        (_, v) => `${m}:${String(v)}`,
      ),
    );
    expect(want.length).toBeGreaterThan(0);
    expect(
      machines.map((f) => `${f.machine}:${String(f.variant ?? 0)}`),
    ).toEqual(want);
    const terminals = room.fixtures.filter((f) => f.kind === "terminal");
    expect(terminals.map((f) => f.variant ?? 0)).toEqual(
      Array.from({ length: VARIANT_COUNTS.terminal }, (_, v) => v),
    );
    // Then the council row: its table and six chairs of one variant.
    const council = VARIANTS_HALL_COUNCIL;
    expect(
      room.decor.map((d) => ({ kind: d.kind, variant: d.variant ?? 0 })),
    ).toEqual([
      ...VARIANTS_HALL_DECOR,
      { kind: "round-table", variant: council.table },
      ...Array.from({ length: 6 }, () => ({
        kind: "council-chair",
        variant: council.chairs,
      })),
    ]);
  });

  it("keeps every piece on the floor, clear of the others and of every lane", () => {
    // Mutation caught: two decor pieces overlapping, or one in a machine's lane.
    const sites = dressingSites(room);
    const boxes = room.decor
      .map(decorFootprint)
      .filter((b): b is Box => b !== null);
    expect(boxes.length).toBeGreaterThan(0);
    boxes.forEach((b, i) => {
      expect(fitsFloor(room, b)).toBe(true);
      boxes.forEach((c, j) => {
        if (i !== j) expect(overlaps(b, c)).toBe(false);
      });
      for (const lane of sites.lanes) expect(overlaps(b, lane)).toBe(false);
    });
  });

  it("lays one of every decal kind and tile on its south wall and its floor, and both stencils (2.7 C24)", () => {
    // Mutation caught: a kind or a tile missing from the wall or the
    // floor, a stencil left out, a decal on a fixture's edge or across the
    // accent stripe, two decals overlapping, or a floor decal on a lane,
    // on a footprint or off the floor.
    const want = (["chevrons", "arrow", "grime", "streak", "rust"] as const)
      .flatMap((k) => DECAL_TILES[k].map((_, v) => `${k}:${String(v)}`))
      .sort();
    expect(want.length).toBe(10);
    const on = (where: string) =>
      room.decals.filter((d) => d.on === where && d.kind !== "stencil");
    expect(
      on("wall")
        .map((d) => `${d.kind}:${String(d.variant)}`)
        .sort(),
    ).toEqual(want);
    expect(
      on("floor")
        .map((d) => `${d.kind}:${String(d.variant)}`)
        .sort(),
    ).toEqual(want);
    expect(room.decals.filter((d) => d.on === "face")).toEqual([]);
    const stencils = room.decals.filter((d) => d.kind === "stencil");
    const text = {
      deck: deckNumber(room.domain, room.permalink),
      bay: bayNumber(room.domain, room.permalink),
      letter: 0,
    };
    expect(stencils.map((d) => [d.on, d.stencil])).toEqual([
      ["wall", { ...text, lines: 2 }],
      ["floor", { ...text, lines: 1 }],
    ]);

    // The wall: the hall's south wall, off every fixture edge (the wall
    // stencil on the entrance's east neighbour, as C19 stands it), inside
    // its edge, clear of the stripe and of each other.
    const sites = dressingSites(room);
    const walls = room.decals.filter((d) => d.on === "wall");
    const south = room.hall.y1 - 1;
    for (const d of walls) {
      const e = anchorEdge(d);
      expect(e.side).toBe("s");
      expect(e.y).toBe(south);
      expect(sites.fixtureEdges.has(edgeKey(e))).toBe(false);
      expect(Math.abs(d.along) + d.width / 2).toBeLessThanOrEqual(CELL / 2);
      const clear =
        d.h + d.length <= ACCENT_STRIPE.h0 || d.h >= ACCENT_STRIPE.h1;
      expect(clear).toBe(true);
    }
    const stencilEdge = anchorEdge(stencils[0]!);
    expect([stencilEdge.x, stencilEdge.y]).toEqual([
      room.entrance.x + 1,
      room.entrance.y,
    ]);
    walls.forEach((d, i) =>
      walls.forEach((c, j) => {
        if (i >= j || edgeKey(anchorEdge(d)) !== edgeKey(anchorEdge(c))) return;
        const apart =
          Math.abs(d.along - c.along) >= (d.width + c.width) / 2 ||
          d.h >= c.h + c.length ||
          c.h >= d.h + d.length;
        expect(apart).toBe(true);
      }),
    );

    // The floor: on the floor, clear of every lane, footprint and other
    // floor decal.
    const floors = room.decals.filter((d) => d.on === "floor");
    const boxOf = (d: (typeof floors)[number]): Box => {
      const side = d.turn % 2 === 1;
      const hx = (side ? d.length : d.width) / 2;
      const hz = (side ? d.width : d.length) / 2;
      return {
        x0: d.x * CELL - hx,
        x1: d.x * CELL + hx,
        z0: d.y * CELL - hz,
        z1: d.y * CELL + hz,
      };
    };
    const boxes = floors.map(boxOf);
    const decor = room.decor
      .map(decorFootprint)
      .filter((b): b is Box => b !== null);
    boxes.forEach((b, i) => {
      expect(fitsFloor(room, b)).toBe(true);
      for (const lane of sites.lanes) expect(overlaps(b, lane)).toBe(false);
      for (const t of [...sites.taken, ...decor])
        expect(overlaps(b, t)).toBe(false);
      boxes.forEach((c, j) => {
        if (i !== j) expect(overlaps(b, c)).toBe(false);
      });
    });
  });

  it("turns both pipe runs along the hall, so they neither cross nor leave it (2.7 C24)", () => {
    // Mutation caught: the pipe runs left at turn 0, where a run lies
    // across the hall and pokes out past its west wall.
    const runs = room.decor.filter((d) => d.kind === "pipe-run");
    expect(runs.length).toBe(VARIANT_COUNTS.decor["pipe-run"]);
    const boxes = runs.map((d) => {
      expect(d.turn).toBe(1);
      const box = pipeRunBox(d, room.hall);
      if (box === null) throw new Error("a pipe run with no box");
      return box;
    });
    const hall: Box = {
      x0: room.hall.x0 * CELL,
      x1: room.hall.x1 * CELL,
      z0: room.hall.y0 * CELL,
      z1: room.hall.y1 * CELL,
    };
    boxes.forEach((b, i) => {
      expect(b.x0).toBeGreaterThanOrEqual(hall.x0);
      expect(b.x1).toBeLessThanOrEqual(hall.x1);
      expect(b.z0).toBeGreaterThanOrEqual(hall.z0);
      expect(b.z1).toBeLessThanOrEqual(hall.z1);
      boxes.forEach((c, k) => {
        if (i !== k) expect(overlaps(b, c)).toBe(false);
      });
    });
  });
});

describe("the gallery and the hero hall keep the plain finish (Review Focus 5)", () => {
  it("draws the gallery and the hero hall in accent 0 and pattern 0 everywhere", () => {
    // Mutation caught: a hand-built room drawn with a picked finish, so its
    // walls or its stripe would change with its seed instead of staying
    // plain.
    const gallery = galleryRoom();
    expect(gallery.finish).toEqual(plainFinish(gallery.bays.length));
    const hall = heroHallRoom();
    expect(hall.finish).toEqual(plainFinish(hall.bays.length));
  });
});
