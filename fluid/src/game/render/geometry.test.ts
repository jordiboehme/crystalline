import { describe, expect, it } from "vitest";

import { boxKey } from "../world/box";
import { BLINK_GROUPS, bankSlot } from "./blink";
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
} from "../world/canned";
import { airlockRoom } from "../world/airlock";
import { INTERIOR_CATALOGUE, consoleRoom } from "../world/consoleRoom";
import { CURIO_CATALOGUE, CURIO_KINDS } from "../world/curios";
import { generateDeck } from "../world/deck";
import { ESCAPE_KEY } from "../world/escape";
import { plainFinish } from "../world/finish";
import { generateRoom } from "../world/generate";
import { gantryBeams, gantryLegEdges } from "../world/hangarShape";
import { BAY, isFloor, wallRuns } from "../world/layout";
import { HERO_FOOTING } from "../world/footprints";
import { HERO_CATALOGUE, HERO_KINDS } from "../world/heroes";
import { PROP_CATALOGUE, PROP_KINDS } from "../world/props";
import { edgeKey, edgeOf } from "../world/sites";
import type {
  Fixture,
  InteriorKind,
  PlaceInput,
  RoomSpec,
  Side,
  WallSlot,
} from "../world/types";
import { CELL } from "../world/units";
import {
  ACCENT_MARK,
  ACCENT_STRIPE,
  BASEBOARD,
  FLAG,
  UNDER_STRIPE,
  FLOATS_PER_VERTEX,
  LINTEL,
  WALL_PATTERN_LOOK,
  accentTint,
  buildRoomMesh,
  createBuilder,
  fixtureLook,
  wallPatternOf,
  type MeshData,
} from "./geometry";
import { DECAL_LIFT, createKit, frameAt } from "./kit";
import { LAYER, TEXT_BASE, layerPlan } from "./layers";
import { LOOK, accentFor, propLook, type Rgb } from "./looks";
import { positions, toLocal, worstWinding } from "./modelChecks";
import { insideKey } from "./models/curios/vault";
import { poseKey } from "./models/common";
import { buildHeroMesh } from "./models/heroes";
import { buildInteriorMesh } from "./models/interior";
import { CONSOLE_SHELL } from "./models/interior/common";
import { roomScreens } from "./screens/place";
import { COLUMN } from "./models/interior/console";
import { buildDecor, buildFixture, type ModelContext } from "./models";
import { buildCurioMesh } from "./models/curios";
import { buildHangar } from "./models/hangar";
import { buildPropMesh } from "./models/props";

const EPS = 1e-4;

function vertexOf(m: MeshData, i: number) {
  const o = i * FLOATS_PER_VERTEX;
  const v = (k: number) => m.vertices[o + k] ?? NaN;
  return {
    pos: [v(0), v(1), v(2)] as const,
    normal: [v(3), v(4), v(5)] as const,
    uv: [v(6), v(7)] as const,
    layer: v(8),
    tint: [v(9), v(10), v(11)],
    flag: v(12),
  };
}

type Vertex = ReturnType<typeof vertexOf>;

function all(m: MeshData): Vertex[] {
  return Array.from({ length: m.count }, (_, i) => vertexOf(m, i));
}

function triangles(m: MeshData): [Vertex, Vertex, Vertex][] {
  const vs = all(m);
  const out: [Vertex, Vertex, Vertex][] = [];
  for (let t = 0; t + 2 < vs.length; t += 3) {
    const [a, b, c] = [vs[t], vs[t + 1], vs[t + 2]];
    if (!a || !b || !c) throw new Error("short triangle");
    out.push([a, b, c]);
  }
  return out;
}

const ROOMS: [string, PlaceInput][] = [
  ["bridge", CANNED_BRIDGE],
  ["hub", CANNED_HUB],
  ["bridge under construction", { ...CANNED_BRIDGE, status: "draft" }],
  ["derelict bridge", { ...CANNED_BRIDGE, status: "archived" }],
];

for (const [name, place] of ROOMS) {
  describe(`buildRoomMesh: ${name}`, () => {
    const room = generateRoom(place);
    const built = buildRoomMesh(room, LOOK);
    const meshes = [built.static, ...built.movers.map((m) => m.mesh)];
    const plan = layerPlan(room);

    it("is whole triangles with nothing left over", () => {
      for (const m of meshes) {
        expect(m.count % 3).toBe(0);
        expect(m.vertices.length).toBe(m.count * FLOATS_PER_VERTEX);
      }
    });

    it("stays inside the grid's bounding box and below the ceiling", () => {
      const outside = meshes.flatMap((m) =>
        all(m).filter(({ pos: [x, y, z] }) => {
          const inside =
            x >= -EPS &&
            x <= room.width * CELL + EPS &&
            z >= -EPS &&
            z <= room.depth * CELL + EPS &&
            y >= -EPS &&
            y <= room.ceiling + EPS;
          return !inside;
        }),
      );
      expect(outside.map((v) => v.pos)).toEqual([]);
    });

    it("uses unit normals and layers the texture array has", () => {
      const wrong = meshes.flatMap((m) =>
        all(m).filter(
          (v) =>
            Math.abs(Math.hypot(...v.normal) - 1) > 1e-5 ||
            !Number.isInteger(v.layer) ||
            v.layer < 0 ||
            v.layer >= plan.count,
        ),
      );
      expect(wrong).toEqual([]);
    });

    it("winds every triangle counter-clockwise seen from its normal's side", () => {
      for (const m of meshes) expect(worstWinding(m)).toBeGreaterThan(0.999);
    });

    it("draws every text layer somewhere", () => {
      const used = new Set(all(built.static).map((v) => v.layer));
      for (let l = TEXT_BASE; l < plan.count; l++)
        expect(used.has(l)).toBe(true);
    });

    it("never puts a wall between two floor cells", () => {
      let walls = 0;
      for (const [a, b, c] of triangles(built.static)) {
        const n = a.normal;
        if (Math.abs(n[1]) > EPS) continue;
        const ys = [a.pos[1], b.pos[1], c.pos[1]];
        if (Math.min(...ys) > EPS) continue;
        if (Math.max(...ys) < room.ceiling - EPS) continue;
        // A full-height vertical triangle: which plane is it on?
        const alongX = Math.abs(n[2]) > 0.5;
        const plane = alongX ? a.pos[2] : a.pos[0];
        const onBorder =
          Math.abs(plane / CELL - Math.round(plane / CELL)) < EPS;
        const span = alongX
          ? Math.max(a.pos[0], b.pos[0], c.pos[0]) -
            Math.min(a.pos[0], b.pos[0], c.pos[0])
          : Math.max(a.pos[2], b.pos[2], c.pos[2]) -
            Math.min(a.pos[2], b.pos[2], c.pos[2]);
        if (!onBorder || Math.abs(span - CELL) > EPS) continue;
        walls++;
        // The cell the wall faces is floor, the one behind it is not.
        const mid = alongX
          ? (a.pos[0] + b.pos[0] + c.pos[0]) / 3
          : (a.pos[2] + b.pos[2] + c.pos[2]) / 3;
        const along = Math.floor(mid / CELL);
        const border = Math.round(plane / CELL);
        const facing = (alongX ? n[2] : n[0]) > 0 ? border : border - 1;
        const behind = (alongX ? n[2] : n[0]) > 0 ? border - 1 : border;
        const cell = (across: number) =>
          alongX
            ? isFloor(room.grid, along, across)
            : isFloor(room.grid, across, along);
        expect(cell(facing)).toBe(true);
        expect(cell(behind)).toBe(false);
      }
      expect(walls).toBeGreaterThan(0);
    });

    it("gives every way its movers", () => {
      const keys = room.fixtures.flatMap((f, i) => {
        switch (f.kind) {
          case "door":
            return [`door:${i}`, `lamp:${i}`, `spark:${i}`];
          case "hatch":
            return [`lid:${i}`];
          case "portal":
            return [`disc:${i}`];
          default:
            return [];
        }
      });
      expect(keys.length).toBeGreaterThan(0);
      // A way's movers name their fixture; what else moves (a hero to be
      // picked up, the escape hatch's lid) is no way.
      const ways = built.movers.filter((m) => m.fixture >= 0);
      expect(new Set(ways.map((m) => m.key))).toEqual(new Set(keys));
      // Nothing else may move without a fixture, so a way that forgets to
      // name its own is found here.
      const own = new Set([
        ...room.heroes.flatMap((h, i) => [
          poseKey("heroes", i),
          ...(h.kind === "police-box" ? [boxKey(i)] : []),
        ]),
        ...room.curios.map((_, i) => poseKey("curios", i)),
        ...(room.escape === undefined ? [] : [ESCAPE_KEY]),
      ]);
      for (const m of built.movers)
        if (m.fixture < 0) expect(own.has(m.key), m.key).toBe(true);
    });

    it("hangs one lamp panel per light zone", () => {
      const lamps = triangles(built.static).filter(
        ([a]) => a.flag === FLAG.lamp,
      );
      expect(lamps.length).toBe(room.lights.length * 2);
    });

    it("is the same every time", () => {
      const again = buildRoomMesh(room, LOOK).static.vertices;
      const first = built.static.vertices;
      expect(again.length).toBe(first.length);
      // A plain loop: toEqual on millions of floats is too slow for the hub.
      let differ = -1;
      for (let i = 0; i < first.length && differ < 0; i++)
        if (!Object.is(again[i], first[i])) differ = i;
      expect(differ).toBe(-1);
    }, 20_000);
  });
}

describe("buildRoomMesh details", () => {
  it("builds the escape hatch into the wall, its lid and light as movers, and nothing without one", () => {
    // Mutation caught: the hatch left out of the room, or its movers under
    // another key than the one the session opens.
    const room = galleryRoom();
    const { escape, ...rest } = room;
    if (escape === undefined) throw new Error("no hatch in the gallery");
    const withIt = buildRoomMesh(room, LOOK);
    const without = buildRoomMesh(rest, LOOK);
    const parts = (m: typeof withIt) =>
      m.movers.filter((x) => x.key === ESCAPE_KEY).map((x) => x.part);
    expect(parts(withIt)).toEqual(["wing", "beacon"]);
    expect(parts(without)).toEqual([]);
    expect(withIt.movers.length).toBe(without.movers.length + 2);
    expect(withIt.static.count).toBeGreaterThan(without.static.count);
    expect(worstWinding(withIt.static)).toBeGreaterThan(0.999);
  });

  it.each([0, 1, 2, 3])(
    "builds one pane for each live screen, on its layer and to its carrier's front (turn %i)",
    (turn) => {
      // Mutation caught: the pane built at the room's origin or without the
      // carrier's turn, facing into the case, on the wrong layer, lit by the
      // room, or built twice.
      const gallery = galleryRoom();
      const room: RoomSpec = {
        ...gallery,
        props: gallery.props.map((p) =>
          p.kind === "designer-tower" ? { ...p, turn } : p,
        ),
        heroes: heroHallRoom()
          .heroes.filter((h) => h.kind === "snow-screen")
          .map((h) => ({ ...h, x: 10, y: 8, turn })),
      };
      const plan = layerPlan(room);
      const mesh = buildRoomMesh(room, LOOK).static;
      const screens = roomScreens(room);
      expect(screens.map((s) => s.id)).toEqual(["defrag", "snow"]);
      for (const s of screens) {
        const { layer } = plan.lookup(s.key);
        const quad = all(mesh).filter((v) => v.layer === layer);
        expect(quad).toHaveLength(6);
        const f = frameAt([s.x * CELL, 0, s.y * CELL], turn);
        const at = quad.map((v) => toLocal(f, [...v.pos]));
        for (const q of at) expect(q[1]).toBeCloseTo(s.pane.d + DECAL_LIFT, 5);
        // The picture's lower left corner is the pane's, seen from in front.
        quad.forEach((v, i) => {
          const [a, , h] = at[i]!;
          expect(a).toBeCloseTo(v.uv[0] === 0 ? s.pane.a0 : s.pane.a1, 5);
          expect(h).toBeCloseTo(v.uv[1] === 0 ? s.pane.h0 : s.pane.h1, 5);
          expect(v.flag).toBe(FLAG.emissive);
          v.normal.forEach((n, c) => expect(n).toBeCloseTo(f.inward[c]!, 5));
        });
      }
      expect(worstWinding(mesh)).toBeGreaterThan(0.999);
    },
  );

  it("builds no pane in a room without a live screen", () => {
    // Mutation caught: a pane for every tower, or on a layer nobody has.
    const room = generateRoom(CANNED_BRIDGE);
    expect(roomScreens(room)).toEqual([]);
    const { count } = layerPlan(room);
    expect(
      all(buildRoomMesh(room, LOOK).static).filter((v) => v.layer >= count),
    ).toEqual([]);
    const gallery = galleryRoom();
    const props = gallery.props.filter((p) => p.kind !== "designer-tower");
    const vertices = (r: RoomSpec) => buildRoomMesh(r, LOOK).static.count;
    expect(vertices({ ...gallery, props })).toBe(vertices(gallery) - 6);
  });

  it("lights the hatch's word in a dark room alone", () => {
    // Mutation caught: the room's condition not handed on to the hatch.
    const glows = (condition: RoomSpec["condition"]) =>
      buildRoomMesh({ ...galleryRoom(), condition }, LOOK)
        .movers.filter((m) => m.key === ESCAPE_KEY && m.part === "wing")
        .some((m) => all(m.mesh).some((v) => v.flag === FLAG.emissive));
    expect(
      (["clean", "construction", "dim", "derelict"] as const).map(glows),
    ).toEqual([false, false, false, true]);
  });

  it("hangs no lamp panel in the airlock, whose iris light is its lamp, and winds its whole shell and ring (M3 C24)", () => {
    // Mutation caught: the airlock's zone hanging a rectangular lamp panel
    // under its iris light, or a ring piece or shell face wound the wrong
    // way.
    const airlock = airlockRoom({ domains: CANNED_DOMAINS, here: null });
    const mesh = buildRoomMesh(airlock, LOOK).static;
    expect(mesh.count).toBeGreaterThan(0);
    expect(worstWinding(mesh)).toBeGreaterThan(0.999);
    expect(all(mesh).filter((v) => v.flag === FLAG.lamp)).toEqual([]);
    for (const v of all(mesh))
      expect(v.pos[1]).toBeLessThanOrEqual(airlock.ceiling + EPS);
    // The console room, whose light has no iris, still hangs its lamps.
    expect(
      all(buildRoomMesh(consoleRoom(), LOOK).static).some(
        (v) => v.flag === FLAG.lamp,
      ),
    ).toBe(true);
  });

  it("keeps everything under a low ceiling", () => {
    const room: RoomSpec = { ...generateRoom(CANNED_BRIDGE), ceiling: 3 };
    for (const v of all(buildRoomMesh(room, LOOK).static)) {
      expect(v.pos[1]).toBeLessThanOrEqual(room.ceiling + EPS);
    }
  });

  it("has a portal surface, door frames and lamps", () => {
    // The portal surface is a mover (its disc), so the movers count too.
    const built = buildRoomMesh(generateRoom(CANNED_BRIDGE), LOOK);
    const flags = new Set(
      [built.static, ...built.movers.map((m) => m.mesh)].flatMap((m) =>
        all(m).map((v) => v.flag),
      ),
    );
    expect(flags.has(FLAG.portal)).toBe(true);
    expect(flags.has(FLAG.frame)).toBe(true);
    expect(flags.has(FLAG.lamp)).toBe(true);
  });

  it("puts a lintel over every doorway between the hall and a bay or the corridor", () => {
    const room = generateRoom(CANNED_HUB);
    const tris = triangles(buildRoomMesh(room, LOOK).static);
    // Lintel triangles: vertical, from LINTEL up to the ceiling.
    const lintels = tris.filter(([a, b, c]) => {
      const ys = [a.pos[1], b.pos[1], c.pos[1]];
      return (
        Math.abs(a.normal[1]) < EPS &&
        Math.abs(Math.min(...ys) - LINTEL) < EPS &&
        Math.abs(Math.max(...ys) - room.ceiling) < EPS
      );
    });
    // Each lintel face, keyed by the cell it faces into and that side.
    const faces = new Map<string, number>();
    for (const [a, b, c] of lintels) {
      const n = a.normal;
      const mx = (a.pos[0] + b.pos[0] + c.pos[0]) / 3;
      const mz = (a.pos[2] + b.pos[2] + c.pos[2]) / 3;
      // Step half a cell along the normal from the face into its cell.
      const x = Math.floor((mx + (n[0] * CELL) / 2) / CELL);
      const y = Math.floor((mz + (n[2] * CELL) / 2) / CELL);
      const side =
        n[0] > 0.5 ? "w" : n[0] < -0.5 ? "e" : n[2] > 0.5 ? "n" : "s";
      const key = `${x},${y},${side}`;
      faces.set(key, (faces.get(key) ?? 0) + 1);
    }
    // The doorway columns: west of the hall when there is a corridor, and
    // before each bay east of it.
    const doorways = new Set<number>();
    if (room.hall.x0 > 0) doorways.add(room.hall.x0 - 1);
    for (let x = room.hall.x1; x < room.width; x += BAY + 1) doorways.add(x);
    expect(doorways.size).toBeGreaterThan(1);
    // One lintel face on each side of every edge where a doorway cell
    // meets another floor cell: both faces of both ends of every doorway.
    const expected: string[] = [];
    for (let y = 0; y < room.depth; y++) {
      for (let x = 0; x < room.width; x++) {
        if (!isFloor(room.grid, x, y)) continue;
        for (const [side, dx] of [
          ["w", -1],
          ["e", 1],
        ] as const) {
          const nx = x + dx;
          if (isFloor(room.grid, nx, y) && doorways.has(x) !== doorways.has(nx))
            expected.push(`${x},${y},${side}`);
        }
      }
    }
    expect([...faces.keys()].sort()).toEqual(expected.sort());
    // Two triangles per face: exactly one quad, never a doubled one.
    for (const count of faces.values()) expect(count).toBe(2);
  }, 20_000);

  it("stands the scaffold poles exactly on the scaffold boxes", () => {
    // Without fixtures and furniture the only metal left is the scaffold.
    const room: RoomSpec = {
      ...generateRoom({ ...CANNED_BRIDGE, status: "draft" }),
      fixtures: [],
      decor: [],
    };
    const boxes = room.scaffold;
    expect(boxes.length).toBeGreaterThan(0);
    const vs = all(buildRoomMesh(room, LOOK).static);
    const metal = vs.filter((v) => v.layer === LAYER.metal);
    expect(metal.length).toBeGreaterThan(0);
    const inside = (v: Vertex) =>
      boxes.some(
        (b) =>
          v.pos[0] >= b.x0 - EPS &&
          v.pos[0] <= b.x1 + EPS &&
          v.pos[2] >= b.z0 - EPS &&
          v.pos[2] <= b.z1 + EPS,
      );
    for (const v of metal) expect(inside(v)).toBe(true);
    // Each box has a pole in each of its corners.
    for (const b of boxes) {
      for (const [x, z] of [
        [b.x0, b.z0],
        [b.x1, b.z0],
        [b.x0, b.z1],
        [b.x1, b.z1],
      ] as const) {
        const near = metal.some(
          (v) =>
            Math.abs(v.pos[0] - x) < 0.2 &&
            Math.abs(v.pos[2] - z) < 0.2 &&
            v.pos[1] < EPS,
        );
        expect(near).toBe(true);
      }
    }
    expect(vs.some((v) => v.layer === LAYER.hazard)).toBe(true);
    expect(generateRoom(CANNED_BRIDGE).scaffold).toHaveLength(0);
  });

  it("builds no scaffold in a room that is not under construction", () => {
    // Without fixtures and furniture, scaffold poles are the only metal.
    for (const status of ["stable", "archived", "deprecated"]) {
      const room: RoomSpec = {
        ...generateRoom({ ...CANNED_BRIDGE, status }),
        fixtures: [],
        decor: [],
      };
      expect(room.condition).not.toBe("construction");
      const metal = all(buildRoomMesh(room, LOOK).static).filter(
        (v) => v.layer === LAYER.metal,
      );
      expect(metal).toHaveLength(0);
    }
  });

  it("tints the cross-domain portal in the look's other portal colour", () => {
    const alt = LOOK.palette.portalAlt;
    // The portal surface is its disc, a mover.
    const built = buildRoomMesh(generateRoom(CANNED_BRIDGE), LOOK);
    const portal = built.movers
      .filter((m) => m.part === "disc")
      .flatMap((m) => all(m.mesh))
      .filter((v) => v.flag === FLAG.portal);
    expect(portal.length).toBeGreaterThan(0);
    for (const v of portal) {
      v.tint.forEach((c, i) => expect(c).toBeCloseTo(alt[i] ?? NaN, 5));
    }
  });
});

describe("buildRoomMesh's hero movers", () => {
  it("gives every police box in a room its two leaves as movers, and no other hero any (2.6e C17)", () => {
    // Mutation caught: the hero movers not emitted, or keyed by the fixture
    // index.
    const room = heroHallRoom();
    const boxes = room.heroes.flatMap((h, i) =>
      h.kind === "police-box" ? [i] : [],
    );
    expect(boxes.length).toBeGreaterThan(0);
    const { movers } = buildRoomMesh(room, LOOK);
    const wings = movers.filter((m) => m.part === "wing");
    expect(wings.length).toBe(2 * boxes.length);
    expect(new Set(wings.map((m) => m.key))).toEqual(
      new Set(boxes.map(boxKey)),
    );
  });
});

describe("buildRoomMesh's prop movers", () => {
  it("lists the hoverboard, the flying cloud, each lit blade, the can's two parts and the cup's rings once, keyed by its place in the room", () => {
    // Mutation caught: a prop mover not emitted (the prop would just be
    // missing), emitted twice, keyed by the wrong index or list, or a
    // blade without the slot of its slow pulse.
    const room = heroHallRoom();
    const boards = room.heroes.flatMap((h, i) =>
      h.kind === "hoverboard" || h.kind === "flying-cloud"
        ? [poseKey("heroes", i)]
        : [],
    );
    const blades = room.curios.flatMap((c, i) =>
      c.kind === "light-sword" && c.variant > 0 ? [poseKey("curios", i)] : [],
    );
    const moving = room.curios.flatMap((c, i) =>
      c.kind === "foam-can"
        ? [poseKey("curios", i), insideKey(i)]
        : c.kind === "water-cup" || blades.includes(poseKey("curios", i))
          ? [poseKey("curios", i)]
          : [],
    );
    expect(boards).toHaveLength(2);
    expect(blades).toHaveLength(2);
    expect(moving).toHaveLength(5);
    const { movers } = buildRoomMesh(room, LOOK);
    const props = movers.filter((m) => m.part === "prop");
    expect(props.map((m) => m.key)).toEqual([...boards, ...moving]);
    for (const m of props) {
      expect(m.mesh.count, m.key).toBeGreaterThan(0);
      expect(m.bank, m.key).toBe(
        blades.includes(m.key) ? bankSlot("breathe") : 0,
      );
    }
    for (const m of movers.filter((x) => x.part !== "prop"))
      expect(m.bank, m.key).toBe(0);
  });
});

describe("the console room's shell (2.6e C4)", () => {
  /** The shell's floor: upward faces at height 0 on the floor layer. */
  const floorOf = (m: MeshData) =>
    all(m).filter(
      (v) =>
        v.layer === LAYER.floor &&
        Math.abs(v.pos[1]) < EPS &&
        Math.abs(v.normal[1] - 1) < EPS,
    );
  const expectTint = (tint: readonly number[], want: Rgb) => {
    expect(tint[0]).toBeCloseTo(want[0], 5);
    expect(tint[1]).toBeCloseTo(want[1], 5);
    expect(tint[2]).toBeCloseTo(want[2], 5);
  };

  it("draws the floor, the ceiling and the walls in the room's own tints in every look", () => {
    // Mutation caught: the shell of a room with fittings drawn in the
    // look's palette, so the console room's colours change with the look.
    const look = LOOK;
    const m = buildRoomMesh(consoleRoom(), look).static;
    const floor = floorOf(m);
    expect(floor.length).toBeGreaterThan(0);
    for (const v of floor) expectTint(v.tint, CONSOLE_SHELL.floor);
    const ceiling = all(m).filter((v) => v.layer === LAYER.ceiling);
    const panels = ceiling.filter((v) => v.flag === FLAG.shell);
    expect(panels.length).toBeGreaterThan(0);
    for (const v of panels) expectTint(v.tint, CONSOLE_SHELL.ceiling);
    const walls = all(m).filter(
      (v) => v.layer === LAYER.panel && Math.abs(v.normal[1]) < EPS,
    );
    expect(walls.length).toBeGreaterThan(0);
    for (const v of walls) expectTint(v.tint, CONSOLE_SHELL.wall);
  });

  it("leaves a generated room's floor in the look's own colour", () => {
    // Mutation caught: every room's shell drawn in the console room's
    // tints.
    const look = LOOK;
    const floor = floorOf(
      buildRoomMesh(generateRoom(CANNED_BRIDGE), look).static,
    );
    expect(floor.length).toBeGreaterThan(0);
    for (const v of floor) expectTint(v.tint, look.palette.floor);
  });
});

describe("the console room's movers and size (2.6e C9, C19)", () => {
  it("gives the console room exactly one mover, the rotor, and it stays inside the column (2.6e C9)", () => {
    // Mutation caught: a second moving part (the doors, the scanner), or the
    // rotor travelling through the column's top ring.
    const { movers } = buildRoomMesh(consoleRoom(), LOOK);
    expect(movers.map((m) => m.part)).toEqual(["rotor"]);
    const m = movers[0]!;
    const top = Math.max(...positions(m.mesh).map((p) => p[1])) + m.travel;
    expect(top).toBeLessThanOrEqual(COLUMN.h1 - 0.1);
    const r = Math.max(
      ...positions(m.mesh).map((p) => Math.hypot(p[0] - 6, p[2] - 6)),
    );
    expect(r).toBeLessThan(COLUMN.radius);
  });

  it("keeps the whole console room under 60,000 triangles (2.6e C19)", () => {
    // Mutation caught: a fitting or the shell grown past the room's share
    // of the frame.
    const room = consoleRoom();
    const { static: s, movers } = buildRoomMesh(room, LOOK);
    const pieces = (room.interior ?? []).reduce(
      (n, p) => n + buildInteriorMesh(p.kind, p.variant, LOOK).count,
      0,
    );
    const total =
      (s.count + pieces + movers.reduce((n, m) => n + m.mesh.count, 0)) / 3;
    expect(total).toBeLessThan(60_000);
  });
});

/**
 * The accent stripe's quads in a mesh: walked six vertices at a time, the
 * vertical quads whose tint carries the accent mark and that span a whole
 * cell edge `DECAL_LIFT` off a cell border (a model's accent parts, such as
 * a terminal's chair back, are neither), each with its tint, its bottom and
 * top height and the key of the cell edge it lies on (read back from its
 * world x and z and its normal, as `edgeQuad` places it).
 */
function stripeQuads(
  m: MeshData,
): { tint: number[]; h0: number; h1: number; edge: string }[] {
  const vs = all(m);
  const out: { tint: number[]; h0: number; h1: number; edge: string }[] = [];
  for (let q = 0; q + 5 < vs.length; q += 6) {
    const quad = vs.slice(q, q + 6);
    const first = quad[0];
    if (first === undefined) continue;
    if (!quad.every((v) => v.tint[0] === ACCENT_MARK)) continue;
    if (!quad.every((v) => Math.abs(v.normal[1]) < EPS)) continue;
    const [nx, , nz] = first.normal;
    const [plane, run]: [0 | 2, 0 | 2] = Math.abs(nz) > 0.5 ? [2, 0] : [0, 2];
    const at = first.pos[plane];
    const lift = Math.abs(at - Math.round(at / CELL) * CELL);
    const runs = quad.map((v) => v.pos[run]);
    const span = Math.max(...runs) - Math.min(...runs);
    if (Math.abs(lift - DECAL_LIFT) > EPS || Math.abs(span - CELL) > EPS)
      continue;
    const side: Side = nz > 0.5 ? "n" : nz < -0.5 ? "s" : nx > 0.5 ? "w" : "e";
    const mid = (k: 0 | 2) =>
      quad.reduce((sum, v) => sum + v.pos[k], 0) / quad.length;
    const ys = quad.map((v) => v.pos[1]);
    out.push({
      tint: first.tint,
      h0: Math.min(...ys),
      h1: Math.max(...ys),
      edge: edgeKey({
        x: Math.floor(mid(0) / CELL),
        y: Math.floor(mid(2) / CELL),
        side,
      }),
    });
  }
  return out;
}

/**
 * True when a prop or hero mesh, built at the origin against its wall
 * (`z` 0, the room towards `-z`), has a face that looks into the room from
 * between the wall and `DECAL_LIFT` and reaches into `ACCENT_STRIPE`'s
 * band: the stripe, `DECAL_LIFT` off the wall, would be drawn over it.
 */
function underStripe(m: MeshData): boolean {
  return triangles(m).some((t) => {
    if (!t.every((v) => v.normal[2] < -1 + EPS)) return false;
    const zs = t.map((v) => v.pos[2]);
    if (Math.max(...zs) - Math.min(...zs) > EPS) return false;
    const depth = -(zs[0] ?? 0);
    if (depth < -EPS || depth > DECAL_LIFT + EPS) return false;
    const ys = t.map((v) => v.pos[1]);
    return (
      Math.min(...ys) < ACCENT_STRIPE.h1 - EPS &&
      Math.max(...ys) > ACCENT_STRIPE.h0 + EPS
    );
  });
}

describe("the accent stripe (2.7 C8, C9)", () => {
  it("runs the accent stripe on every full wall but fixture edges and the entrance (2.7 C9)", () => {
    // Mutation caught: a stripe on a door's edge, on the entrance, on a
    // lintel, at the wrong height, or tinted with a real colour instead of
    // the accent mark.
    const room = generateRoom(CANNED_BRIDGE);
    const stripes = stripeQuads(buildRoomMesh(room, LOOK).static);
    expect(stripes.length).toBeGreaterThan(0);
    const fixtureEdges = new Set(room.fixtures.map((f) => edgeKey(f.slot)));
    const entrance = edgeKey({ ...room.entrance, side: "s" });
    for (const q of stripes) {
      expect(q.tint).toEqual(accentTint(1));
      expect(q.h0).toBeCloseTo(ACCENT_STRIPE.h0, 6);
      expect(q.h1).toBeCloseTo(ACCENT_STRIPE.h1, 6);
      expect(fixtureEdges.has(q.edge)).toBe(false);
      expect(q.edge).not.toBe(entrance);
    }
    // Every free wall edge carries one.
    const walls = wallRuns(room.grid).flat().map(edgeKey);
    const expected = walls.filter(
      (e) => !fixtureEdges.has(e) && e !== entrance,
    );
    expect(new Set(stripes.map((q) => q.edge))).toEqual(new Set(expected));
  });

  it("uploads the look's accent at the room's index, and draws no stripe in the console room (Review Focus 5)", () => {
    // Mutation caught: the stripe drawn in a room with fittings, or the
    // accent read from another look.
    expect(stripeQuads(buildRoomMesh(consoleRoom(), LOOK).static)).toEqual([]);
    const room = {
      ...generateRoom(CANNED_BRIDGE),
      finish: { ...plainFinish(0), accent: 3 },
    };
    expect(accentFor(room, LOOK)).toEqual(LOOK.accents[3]);
  });

  it("holds UNDER_STRIPE to exactly the wall props and wall heroes with a face under the stripe (2.7 C9)", () => {
    // Mutation caught: the saucer poster dropped from `UNDER_STRIPE` (the
    // stripe runs across its sheet and band again), or a kind listed that
    // has no face under the stripe (the stripe skips a wall for nothing).
    const props = new Set<string>();
    for (const kind of PROP_KINDS) {
      if (PROP_CATALOGUE[kind].anchor !== "wall") continue;
      for (let v = 0; v < PROP_CATALOGUE[kind].variants; v++)
        if (underStripe(buildPropMesh(kind, v, LOOK))) props.add(kind);
    }
    const heroes = new Set<string>();
    for (const kind of HERO_KINDS) {
      if (HERO_FOOTING[kind] === "free") continue;
      for (let v = 0; v < HERO_CATALOGUE[kind].variants; v++)
        if (underStripe(buildHeroMesh(kind, v, LOOK))) heroes.add(kind);
    }
    expect(props).toEqual(new Set(UNDER_STRIPE.props));
    expect(heroes).toEqual(new Set(UNDER_STRIPE.heroes));
    expect(props.has("saucer-poster")).toBe(true);
  }, 30_000);

  it("draws no stripe on the saucer poster's edge (2.7 C9)", () => {
    // Mutation caught: the stripe drawn on every free wall edge again,
    // running across the poster's sheet and band in the gallery (which
    // holds one, plain finish) and in the first reseeded bridge the
    // generator gives one.
    const reseeded = Array.from({ length: 100 }, (_, i) =>
      generateRoom({ ...CANNED_BRIDGE, permalink: `bridge-${String(i)}` }),
    ).find((r) => r.props.some((p) => p.kind === "saucer-poster"));
    expect(reseeded).toBeDefined();
    const rooms = [galleryRoom(), reseeded!];
    let covered = 0;
    for (const room of rooms) {
      const edges = new Set(
        room.props
          .filter((p) => p.kind === "saucer-poster")
          .map((p) => edgeKey(edgeOf(p))),
      );
      covered += edges.size;
      const stripes = stripeQuads(buildRoomMesh(room, LOOK).static);
      expect(stripes.length).toBeGreaterThan(0);
      // A single-edge wall prop lies inside its own edge, so a stripe on
      // any other edge cannot overlap it.
      for (const q of stripes) expect(edges.has(q.edge), q.edge).toBe(false);
    }
    expect(covered).toBe(rooms.length);
  }, 30_000);
});

/**
 * The shell's full-height wall quads in a mesh (Review Focus 1): walked six
 * vertices at a time, every vertical quad on one of the wall pattern's own
 * layers (never the accent stripe) that spans the room's whole height,
 * with its layer, the uv spans `du` and `dv` across the quad, its height
 * and the cell `(cx, cy)` it faces into (read back from its position and
 * its normal, as `edgeQuad` places it).
 */
function wallQuads(m: MeshData): {
  layer: number;
  du: number;
  dv: number;
  height: number;
  cx: number;
  cy: number;
}[] {
  const vs = all(m);
  const patternLayers = new Set(WALL_PATTERN_LOOK.map((p) => p.layer));
  const candidates: {
    layer: number;
    du: number;
    dv: number;
    height: number;
    cx: number;
    cy: number;
  }[] = [];
  for (let q = 0; q + 5 < vs.length; q += 6) {
    const quad = vs.slice(q, q + 6);
    const first = quad[0];
    if (first === undefined) continue;
    if (!patternLayers.has(first.layer)) continue;
    if (quad.some((v) => v.tint[0] === ACCENT_MARK)) continue;
    if (!quad.every((v) => Math.abs(v.normal[1]) < EPS)) continue;
    const ys = quad.map((v) => v.pos[1]);
    const height = Math.max(...ys) - Math.min(...ys);
    const us = quad.map((v) => v.uv[0]);
    const vs2 = quad.map((v) => v.uv[1]);
    const du = Math.max(...us) - Math.min(...us);
    const dv = Math.max(...vs2) - Math.min(...vs2);
    const [nx, , nz] = first.normal;
    const mid = (k: 0 | 2) =>
      quad.reduce((sum, v) => sum + v.pos[k], 0) / quad.length;
    const cx = Math.floor((mid(0) + nx * CELL * 0.5 + EPS) / CELL);
    const cy = Math.floor((mid(2) + nz * CELL * 0.5 + EPS) / CELL);
    candidates.push({ layer: first.layer, du, dv, height, cx, cy });
  }
  const full = Math.max(...candidates.map((c) => c.height));
  return candidates.filter((c) => Math.abs(c.height - full) < EPS);
}

describe("wall patterns (2.7 C11)", () => {
  it("gives each bay and the corridor a pattern of their own, on the built walls (Review Focus 1)", () => {
    // Mutation caught: every wall on the hall's layer, a bay's walls on the
    // hall's pattern, or the pattern's uv scale left out (the seams
    // would not move).
    const room = generateRoom(CANNED_HUB);
    expect(room.bays.length).toBeGreaterThan(0);
    expect(room.corridor).not.toBeNull();
    const walls = wallQuads(buildRoomMesh(room, LOOK).static);
    expect(walls.length).toBeGreaterThan(0);
    for (const w of walls) {
      const want = WALL_PATTERN_LOOK[wallPatternOf(room, w.cx, w.cy)]!;
      expect(w.layer).toBe(want.layer);
      expect(w.du / CELL).toBeCloseTo(want.u, 6); // uv run along one 2 m edge over 2 m
      expect(w.dv / w.height).toBeCloseTo(want.v, 6);
    }
    const bayCell = { x: room.bays[0]!.x0 + 1, y: room.bays[0]!.y0 + 1 };
    expect(wallPatternOf(room, bayCell.x, bayCell.y)).toBe(
      room.finish.bayWalls[0],
    );
    expect(room.finish.bayWalls[0]).not.toBe(room.finish.hallWalls);
  });
});

describe("the decals in the static mesh (2.7 C20, C21)", () => {
  it("gives the decals a flag of their own, past the blink groups (2.7 C20)", () => {
    // Mutation caught: the decal flag sharing a blink group's number, which
    // would draw every decal as a blinking light.
    expect(FLAG.decal).toBe(FLAG.blink + BLINK_GROUPS);
    expect(Object.values(FLAG).filter((f) => f === FLAG.decal)).toHaveLength(1);
  });

  it("builds a room's decals into its static mesh, and none into a room without any (2.7 C21)", () => {
    // Mutation caught: `buildRoomMesh` never calling the decal recipe, or
    // the hand-built rooms drawing decals they do not have.
    const count = (room: RoomSpec) => {
      const m = buildRoomMesh(room, LOOK).static;
      let n = 0;
      for (let i = 0; i < m.count; i++)
        if (m.vertices[i * FLOATS_PER_VERTEX + 12] === FLAG.decal) n++;
      return n;
    };
    const bridge = generateRoom(CANNED_BRIDGE);
    expect(bridge.decals.length).toBeGreaterThan(0);
    expect(count(bridge)).toBeGreaterThanOrEqual(6 * bridge.decals.length);
    expect(heroHallRoom().decals).toEqual([]);
    expect(count(heroHallRoom())).toBe(0);
    expect(count(consoleRoom())).toBe(0);
  });
});

/**
 * The cell edges a mesh draws a construction baseboard on: walked six
 * vertices at a time, the vertical hazard-striped quads that span a whole
 * cell edge from the floor up to `BASEBOARD`, just off a cell border, each
 * read back to the key of its cell edge as `stripeQuads` reads a stripe.
 */
function baseboardEdges(m: MeshData): Set<string> {
  const vs = all(m);
  const out = new Set<string>();
  for (let q = 0; q + 5 < vs.length; q += 6) {
    const quad = vs.slice(q, q + 6);
    const first = quad[0];
    if (first === undefined) continue;
    if (!quad.every((v) => v.layer === LAYER.hazard)) continue;
    if (!quad.every((v) => Math.abs(v.normal[1]) < EPS)) continue;
    const ys = quad.map((v) => v.pos[1]);
    if (Math.abs(Math.min(...ys)) > EPS) continue;
    if (Math.abs(Math.max(...ys) - BASEBOARD) > EPS) continue;
    const [nx, , nz] = first.normal;
    const [plane, run]: [0 | 2, 0 | 2] = Math.abs(nz) > 0.5 ? [2, 0] : [0, 2];
    const at = first.pos[plane];
    const lift = Math.abs(at - Math.round(at / CELL) * CELL);
    const runs = quad.map((v) => v.pos[run]);
    const span = Math.max(...runs) - Math.min(...runs);
    if (lift > 0.05 || Math.abs(span - CELL) > EPS) continue;
    const side: Side = nz > 0.5 ? "n" : nz < -0.5 ? "s" : nx > 0.5 ? "w" : "e";
    const mid = (k: 0 | 2) =>
      quad.reduce((sum, v) => sum + v.pos[k], 0) / quad.length;
    out.add(
      edgeKey({
        x: Math.floor(mid(0) / CELL),
        y: Math.floor(mid(2) / CELL),
        side,
      }),
    );
  }
  return out;
}

describe("the construction baseboard (M3 C28)", () => {
  it("draws no baseboard on a lift's or an exit's edge", () => {
    // Mutation caught: the lift or the exit missing from `openings`, so a
    // hazard baseboard runs across the foot of its doors.
    const base = generateRoom(CANNED_WORKSHOP);
    expect(base.condition).toBe("construction");
    const boards = baseboardEdges(buildRoomMesh(base, LOOK).static);
    const entrance: WallSlot = { ...base.entrance, side: "s" };
    const taken = new Set(base.fixtures.map((f) => edgeKey(f.slot)));
    const free = wallRuns(base.grid)
      .flat()
      .find(
        (e) =>
          !taken.has(edgeKey(e)) &&
          edgeKey(e) !== edgeKey(entrance) &&
          boards.has(edgeKey(e)),
      );
    if (free === undefined) throw new Error("no free wall edge");
    // Both edges carry a baseboard before the lift and the exit stand there.
    expect(boards.has(edgeKey(entrance))).toBe(true);
    expect(boards.has(edgeKey(free))).toBe(true);
    const fitted: Fixture[] = [
      { kind: "lift", slot: entrance, stops: [], note: null, seed: 1 },
      {
        kind: "exit",
        slot: free,
        label: "DECK 1",
        to: { kind: "airlock" },
        seed: 2,
      },
    ];
    const room: RoomSpec = { ...base, fixtures: [...base.fixtures, ...fitted] };
    const after = baseboardEdges(buildRoomMesh(room, LOOK).static);
    expect(after.size).toBeGreaterThan(0);
    expect(after.has(edgeKey(entrance))).toBe(false);
    expect(after.has(edgeKey(free))).toBe(false);
  });
});

describe("the hangar in the room mesh (M3 C15)", () => {
  it("runs no accent stripe across the bay door's span or a gantry leg's edge", () => {
    // Mutation caught: the stripe's skip set not extended to the hangar
    // (the stripe would run behind the bay door and through the legs).
    const room = generateDeck(CANNED_HANGAR, 0);
    const hangar = room.hangar!;
    const skipped = new Set([
      ...gantryLegEdges(room).map(edgeKey),
      ...Array.from({ length: hangar.bayDoor.x1 - hangar.bayDoor.x0 }, (_, i) =>
        edgeKey({ x: hangar.bayDoor.x0 + i, y: 0, side: "n" }),
      ),
    ]);
    expect(skipped.size).toBe(14);
    const stripes = stripeQuads(buildRoomMesh(room, LOOK).static);
    expect(stripes.length).toBeGreaterThan(0);
    for (const q of stripes) expect(skipped.has(q.edge), q.edge).toBe(false);
    // The rest of the north wall keeps its stripe.
    expect(
      stripes.some((q) => q.edge === edgeKey({ x: 3, y: 0, side: "n" })),
    ).toBe(true);
  });

  it("draws the hangar's structure into the static mesh", () => {
    // Mutation caught: `buildRoomMesh` not building the hangar (only the
    // shell's lamp panels would be up at the gantries' height).
    const room = generateDeck(CANNED_HANGAR, 0);
    const beams = gantryBeams(room);
    const h = room.hangar!.gantries[0]!.h;
    expect(beams.length).toBe(2);
    const high = all(buildRoomMesh(room, LOOK).static).filter(
      (v) => v.pos[1] > h + 0.1 && v.pos[1] < room.ceiling - 0.1,
    );
    for (const bm of beams)
      expect(
        high.some(
          (v) =>
            v.pos[0] > bm.x0 &&
            v.pos[0] < bm.x1 &&
            v.pos[2] > bm.z0 &&
            v.pos[2] < bm.z1,
        ),
      ).toBe(true);
  });

  it("builds nothing of the hangar into a plain deck", () => {
    // Mutation caught: the hangar's structure (or its stripe skip) built
    // for every deck. The count is the plain deck's static triangles,
    // first taken at c0799a87, the commit before the hangar was drawn, and
    // taken again at GAME_VERSION 6, which moved the deck's seeds.
    const room = generateDeck(CANNED_DECK, 1);
    expect(room.hangar).toBeUndefined();
    const mesh = buildRoomMesh(room, LOOK).static;
    for (const v of all(mesh))
      expect(v.pos[1]).toBeLessThanOrEqual(room.ceiling + EPS);
    expect(room.ceiling).toBe(4);
    expect(mesh.count / 3).toBe(2048);
  });
});

describe("the look's seams on the room shell only", () => {
  /** The fixture kinds whose surfaces keep the seams, leaves included. */
  const SHELL_KINDS: readonly Fixture["kind"][] = [
    "door",
    "portal",
    "hatch",
    "lift",
    "screen",
    "exit",
    "poster",
    "placard",
  ];
  const flagsOf = (m: MeshData) => all(m).map((v) => v.flag);
  const ctxOf = (room: RoomSpec): ModelContext => {
    const plan = layerPlan(room);
    return {
      look: LOOK,
      ceiling: room.ceiling,
      hall: room.hall,
      textLayer: (key) => plan.lookup(key),
    };
  };
  /**
   * The float offset in `whole` where `part` sits, compared on every float
   * but the flag, which the room mesh may have turned into `shell`.
   */
  const offsetOf = (whole: Float32Array, part: Float32Array): number => {
    const F = FLOATS_PER_VERTEX;
    for (let o = 0; o + part.length <= whole.length; o += F) {
      let same = true;
      for (let k = 0; k < part.length && same; k++)
        if (k % F !== F - 1 && whole[o + k] !== part[k]) same = false;
      if (same) return o;
    }
    return -1;
  };
  /**
   * How the room mesh flagged a piece built on its own: its own flags and,
   * vertex for vertex, the flags the same floats carry in `stat`.
   */
  const asBuilt = (stat: Float32Array, own: MeshData) => {
    const at = offsetOf(stat, own.vertices);
    expect(at).toBeGreaterThanOrEqual(0);
    return flagsOf(own).map((flag, j) => ({
      own: flag,
      room: stat[at + j * FLOATS_PER_VERTEX + FLOATS_PER_VERTEX - 1],
    }));
  };
  const airlock = () => airlockRoom({ domains: CANNED_DOMAINS, here: null });
  const rooms = (): [string, RoomSpec][] => [
    ["gallery", galleryRoom()],
    ["lifts hall", liftsHallRoom()],
    ["airlock", airlock()],
    ["bridge", generateRoom(CANNED_BRIDGE)],
  ];

  it("marks the floor, the ceiling and the full walls as shell, and leaves no lit vertex on them", () => {
    // Mutation caught: the shell never marked (b.markShell() dropped), so
    // the look would draw no seams on the walls at all.
    for (const [name, room] of [
      ["bridge", generateRoom(CANNED_BRIDGE)],
      ["airlock", airlock()],
    ] as const) {
      const vs = all(buildRoomMesh(room, LOOK).static);
      const floor = vs.filter(
        (v) =>
          v.layer === LAYER.floor &&
          Math.abs(v.pos[1]) < EPS &&
          Math.abs(v.normal[1] - 1) < EPS,
      );
      const ceiling = vs.filter(
        (v) => v.layer === LAYER.ceiling && v.flag !== FLAG.lamp,
      );
      const patternLayers = new Set(WALL_PATTERN_LOOK.map((p) => p.layer));
      const walls: Vertex[] = [];
      for (let q = 0; q + 5 < vs.length; q += 6) {
        const quad = vs.slice(q, q + 6);
        const ys = quad.map((v) => v.pos[1]);
        if (
          quad.every(
            (v) => patternLayers.has(v.layer) && Math.abs(v.normal[1]) < EPS,
          ) &&
          Math.min(...ys) < EPS &&
          Math.max(...ys) > room.ceiling - EPS
        )
          walls.push(...quad);
      }
      for (const [part, list] of [
        ["floor", floor],
        ["ceiling", ceiling],
        ["walls", walls],
      ] as const) {
        expect(list.length, `${name} ${part}`).toBeGreaterThan(0);
        expect(
          list.filter((v) => v.flag !== FLAG.shell).map((v) => v.flag),
          `${name} ${part}`,
        ).toEqual([]);
      }
    }
  });

  it("marks the hangar's bay door, pads and gantries and the scaffolding as shell", () => {
    // Mutation caught: b.markShell() called before buildHangar, or before
    // the scaffold, so the hangar's structure or the scaffold poles would
    // stay lit and lose their seams.
    const hangar = generateDeck(CANNED_HANGAR, 0);
    expect(hangar.hangar).toBeDefined();
    const own = createBuilder();
    buildHangar(own, hangar, LOOK);
    const flags = asBuilt(
      buildRoomMesh(hangar, LOOK).static.vertices,
      own.build(),
    );
    expect(flags.some((f) => f.own === FLAG.lit)).toBe(true);
    expect(
      flags.filter((f) =>
        f.own === FLAG.lit ? f.room !== FLAG.shell : f.room !== f.own,
      ),
    ).toEqual([]);

    // Without fixtures and furniture the only metal left is the scaffold.
    const building: RoomSpec = {
      ...generateRoom({ ...CANNED_BRIDGE, status: "draft" }),
      fixtures: [],
      decor: [],
    };
    expect(building.scaffold.length).toBeGreaterThan(0);
    const poles = all(buildRoomMesh(building, LOOK).static).filter(
      (v) => v.layer === LAYER.metal,
    );
    expect(poles.length).toBeGreaterThan(0);
    expect(
      poles.filter((v) => v.flag !== FLAG.shell).map((v) => v.flag),
    ).toEqual([]);
  });

  it("keeps the seams on every way through, screen and sign, leaves included, and on no terminal or machine", () => {
    // Mutation caught: "screen" (or any way or sign) dropped from
    // SHELL_FIXTURES, "terminal" added to it, or a way's movers left lit
    // (the leaves would lose their seams as they slide).
    const seen = new Set<Fixture["kind"]>();
    for (const [name, room] of rooms()) {
      const built = buildRoomMesh(room, LOOK);
      const ctx = ctxOf(room);
      room.fixtures.forEach((fx, i) => {
        seen.add(fx.kind);
        const b = createBuilder();
        buildFixture((f) => createKit(b, f), fx, i, {
          ...ctx,
          look: fixtureLook(fx.kind, ctx.look),
        });
        const want = SHELL_KINDS.includes(fx.kind) ? FLAG.shell : FLAG.lit;
        const label = `${name} ${fx.kind}:${String(i)}`;
        const flags = asBuilt(built.static.vertices, b.build());
        expect(
          flags.some((f) => f.own === FLAG.lit),
          label,
        ).toBe(true);
        const wrong = flags.filter((f) =>
          f.own === FLAG.lit ? f.room !== want : f.room !== f.own,
        );
        expect(wrong, label).toEqual([]);
        for (const m of built.movers.filter(
          (m) => m.fixture === i && !m.key.startsWith("box:"),
        )) {
          const moverFlags = flagsOf(m.mesh);
          expect(moverFlags, `${label} ${m.key}`).not.toContain(
            want === FLAG.shell ? FLAG.lit : FLAG.shell,
          );
        }
      });
    }
    for (const kind of [...SHELL_KINDS, "terminal", "machine"] as const)
      expect(seen.has(kind), kind).toBe(true);
    // A way's leaves are among the movers checked above.
    const liftLeaves = buildRoomMesh(airlock(), LOOK).movers.filter((m) =>
      m.key.startsWith("door:"),
    );
    expect(liftLeaves.length).toBeGreaterThan(0);
    for (const m of liftLeaves) expect(flagsOf(m.mesh)).toContain(FLAG.shell);
  }, 60_000);

  it("leaves props, heroes, curios, fittings and decor plain, the airlock's outer hatch among them", () => {
    // Mutation caught: the room marked as shell after the heroes, the
    // fittings or the decor (b.markShell() moved down), a mover of a hero
    // or a fitting marked, or an instanced model flagged shell.
    for (const kind of PROP_KINDS)
      for (let v = 0; v < PROP_CATALOGUE[kind].variants; v++)
        expect(flagsOf(buildPropMesh(kind, v, LOOK))).not.toContain(FLAG.shell);
    for (const kind of HERO_KINDS)
      expect(flagsOf(buildHeroMesh(kind, 0, LOOK))).not.toContain(FLAG.shell);
    for (const kind of CURIO_KINDS)
      for (let v = 0; v < CURIO_CATALOGUE[kind].variants; v++)
        expect(flagsOf(buildCurioMesh(kind, v, LOOK))).not.toContain(
          FLAG.shell,
        );
    for (const kind of Object.keys(INTERIOR_CATALOGUE) as InteriorKind[])
      expect(flagsOf(buildInteriorMesh(kind, 0, LOOK))).not.toContain(
        FLAG.shell,
      );
    const hatch = flagsOf(buildInteriorMesh("outer-hatch", 0, LOOK));
    expect(hatch).toContain(FLAG.lit);

    // The movers of heroes, curios and fittings: a police box's leaves, the
    // rotor, and the props that move (a board, a cloud, a lit blade).
    for (const room of [heroHallRoom(), consoleRoom(), airlock()]) {
      const { movers } = buildRoomMesh(room, LOOK);
      const own = movers.filter(
        (m) =>
          m.key.startsWith("box:") || m.part === "rotor" || m.part === "prop",
      );
      for (const m of own)
        expect(flagsOf(m.mesh), m.key).not.toContain(FLAG.shell);
    }
    const heroMovers = buildRoomMesh(heroHallRoom(), LOOK).movers;
    expect(heroMovers.some((m) => m.key.startsWith("box:"))).toBe(true);
    expect(heroMovers.some((m) => m.part === "prop")).toBe(true);

    // The decor (pipes among it), found in the static mesh by its floats.
    let decor = 0;
    for (const [, room] of [
      ...rooms(),
      ["workshop", generateRoom(CANNED_WORKSHOP)] as const,
    ]) {
      if (room.decor.length === 0) continue;
      const stat = buildRoomMesh(room, LOOK).static.vertices;
      const ctx = ctxOf(room);
      for (const d of room.decor) {
        const b = createBuilder();
        buildDecor((f) => createKit(b, f), d, {
          ...ctx,
          look: propLook(ctx.look),
        });
        const flags = asBuilt(stat, b.build());
        expect(flags.some((f) => f.own === FLAG.lit)).toBe(true);
        expect(flags.filter((f) => f.room !== f.own)).toEqual([]);
        decor++;
      }
    }
    expect(decor).toBeGreaterThan(0);
  }, 60_000);
});
