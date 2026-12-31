/**
 * The decal recipe (2.7 C20, C21): every decal of a room is a quad in the
 * static mesh on the decal layer, `DECAL_LIFT` off its wall, face or
 * floor, sampling its own kind's tile of the atlas; a floor arrow points
 * the way its turn says; no wall or face decal lies over a label, a
 * screen or a mark; every stencil is set from the approved marks; and a
 * room's decals stay inside their triangle budget.
 */

import { describe, expect, it } from "vitest";

import {
  CANNED_BRIDGE,
  CANNED_HUB,
  CANNED_WORKSHOP,
  galleryRoom,
} from "../../world/canned";
import { generateRoom } from "../../world/generate";
import { HERO_FRONT } from "../../world/footprints";
import type { Decal, RoomSpec } from "../../world/types";
import { CELL } from "../../world/units";
import {
  ACCENT_STRIPE,
  accentTint,
  createBuilder,
  FLAG,
  FLOATS_PER_VERTEX,
  buildRoomMesh,
  type MeshData,
  type V3,
} from "../geometry";
import { DECAL_LIFT, createKit } from "../kit";
import { LAYER, TEXT_BASE } from "../layers";
import { LOOK } from "../looks";
import { DECAL_TILES } from "../textures";
import {
  DECAL_BUDGET,
  DECAL_TINT,
  PIXEL_TINT,
  buildDecals,
  platePicture,
  scribblePicture,
  tagPicture,
} from "./decals";
import { textRows } from "./heroes/pixels";
import { MARKS, stencilMarks } from "./marks";

/** One vertex read back from a mesh. */
interface Vertex {
  p: V3;
  n: V3;
  u: number;
  v: number;
  layer: number;
  tint: V3;
  flag: number;
}

function vertexAt(mesh: MeshData, i: number): Vertex {
  const o = i * FLOATS_PER_VERTEX;
  const f = (k: number) => mesh.vertices[o + k] ?? NaN;
  return {
    p: [f(0), f(1), f(2)],
    n: [f(3), f(4), f(5)],
    u: f(6),
    v: f(7),
    layer: f(8),
    tint: [f(9), f(10), f(11)],
    flag: f(12),
  };
}

/** A quad or triangle read back as a flat rectangle in its own plane. */
interface Flat {
  normal: V3;
  /** The plane's offset along the normal, `p . n`. */
  plane: number;
  /** Its extent along the plane's horizontal axis and up (vertical planes). */
  a0: number;
  a1: number;
  y0: number;
  y1: number;
}

/** A decal quad read back from the mesh. */
interface DecalQuad extends Flat {
  flag: number;
  layer: number;
  tint: V3;
  minY: number;
  cx: number;
  cz: number;
  /** How far it stands in front of its wall or crate face, vertical quads only. */
  offWall: number;
  /** The atlas tile its uv centre falls in. */
  tile: number;
  topX: number;
  topZ: number;
  bottomX: number;
  bottomZ: number;
}

const dot = (p: V3, q: V3) => p[0] * q[0] + p[1] * q[1] + p[2] * q[2];

/** Whether a vertex tint is `t`, to float32's precision. */
const sameTint = (p: V3, t: readonly number[]) =>
  p.every((x, i) => Math.abs(x - (t[i] ?? NaN)) < 1e-6);

/** The horizontal axis of a vertical plane with normal `n`. */
const acrossOf = (n: V3): V3 => {
  const l = Math.hypot(n[0], n[2]) || 1;
  return [-n[2] / l, 0, n[0] / l];
};

function flatOf(vs: readonly Vertex[]): Flat {
  const first = vs[0]!;
  const n = first.n;
  const across = acrossOf(n);
  const as = vs.map((v) => dot(v.p, across));
  const ys = vs.map((v) => v.p[1]);
  return {
    normal: n,
    plane: dot(first.p, n),
    a0: Math.min(...as),
    a1: Math.max(...as),
    y0: Math.min(...ys),
    y1: Math.max(...ys),
  };
}

/**
 * Every decal quad of a mesh: six vertices at a time from each triangle
 * carrying `FLAG.decal` (the recipe emits every decal as whole quads, so
 * the pairs line up). A vertical quad's `offWall` is its distance in front
 * of the nearest plane behind it: a cell border (a wall) or, given the
 * room, one of its crate faces (a face decal's anchor lies on its face).
 */
function decalQuads(mesh: MeshData, room?: RoomSpec): DecalQuad[] {
  const faces = (room?.decals ?? []).filter((d) => d.on === "face");
  const out: DecalQuad[] = [];
  for (let i = 0; i + 2 < mesh.count; i += 3) {
    if (vertexAt(mesh, i).flag !== FLAG.decal) continue;
    const vs = Array.from({ length: 6 }, (_, k) => vertexAt(mesh, i + k));
    i += 3;
    const first = vs[0]!;
    const flat = flatOf(vs);
    const n = first.n;
    const c = flat.plane;
    let offWall = c - CELL * Math.floor(c / CELL + 1e-9);
    for (const f of faces) {
      const diff = c - dot([f.x * CELL, 0, f.y * CELL], n);
      if (diff > -1e-4 && diff < offWall) offWall = diff;
    }
    const u = vs.reduce((s, v) => s + v.u, 0) / 6;
    const v = vs.reduce((s, x) => s + x.v, 0) / 6;
    const vMax = Math.max(...vs.map((x) => x.v));
    const vMin = Math.min(...vs.map((x) => x.v));
    const mean = (list: Vertex[], k: 0 | 2) =>
      list.reduce((s, x) => s + x.p[k], 0) / list.length;
    const top = vs.filter((x) => x.v > vMax - 1e-6);
    const bottom = vs.filter((x) => x.v < vMin + 1e-6);
    const xs = vs.map((x) => x.p[0]);
    const zs = vs.map((x) => x.p[2]);
    out.push({
      ...flat,
      flag: first.flag,
      layer: first.layer,
      tint: first.tint,
      minY: Math.min(...vs.map((x) => x.p[1])),
      cx: (Math.min(...xs) + Math.max(...xs)) / 2,
      cz: (Math.min(...zs) + Math.max(...zs)) / 2,
      offWall,
      tile: Math.floor(v * 4) * 4 + Math.floor(u * 4),
      topX: mean(top, 0),
      topZ: mean(top, 2),
      bottomX: mean(bottom, 0),
      bottomZ: mean(bottom, 2),
    });
  }
  return out;
}

/**
 * Every vertical triangle that shows text or a screen: on a text layer
 * (`TEXT_BASE` and up), or emissive (screens, tag strips, labels' glow).
 */
function textQuads(mesh: MeshData): Flat[] {
  const out: Flat[] = [];
  for (let i = 0; i + 2 < mesh.count; i += 3) {
    const vs = [0, 1, 2].map((k) => vertexAt(mesh, i + k));
    const first = vs[0]!;
    if (first.layer < TEXT_BASE && first.flag !== FLAG.emissive) continue;
    if (Math.abs(first.n[1]) > 0.01) continue;
    out.push(flatOf(vs));
  }
  return out;
}

/**
 * Whether two flat pieces lie on one plane, facing the same way within
 * `tolerance` metres, and share area in it.
 */
function coplanarOverlap(p: Flat, q: Flat, tolerance: number): boolean {
  if (dot(p.normal, q.normal) < 0.99) return false;
  if (Math.abs(p.plane - q.plane) > tolerance) return false;
  const eps = 1e-6;
  return (
    p.a0 < q.a1 - eps &&
    q.a0 < p.a1 - eps &&
    p.y0 < q.y1 - eps &&
    q.y0 < p.y1 - eps
  );
}

/** The derelict hub the cap cuts (`hub-2` since GAME_VERSION 6, `hub-4` before; the first over the cap with no tag, scribble or plate of its own), at 160 decals. */
const cappedHub = () =>
  generateRoom({ ...CANNED_HUB, status: "archived", permalink: "hub-2" });

describe("the decal recipe", () => {
  it("lifts every decal off its surface and maps it to its kind's tile (2.7 C21)", () => {
    // Mutation caught: a decal flush with its wall (depth fighting), a floor
    // decal under the floor, or a quad sampling another kind's tile.
    const room = generateRoom({ ...CANNED_WORKSHOP, status: "archived" });
    expect(room.decals.length).toBeGreaterThan(0);
    expect(room.decals.some((d) => d.on === "face")).toBe(true);
    const quads = decalQuads(buildRoomMesh(room, LOOK).static, room);
    expect(quads.length).toBeGreaterThanOrEqual(room.decals.length);
    for (const q of quads) {
      expect(q.layer).toBe(LAYER.decal);
      if (q.normal[1] > 0.99) expect(q.minY).toBeCloseTo(DECAL_LIFT, 6);
      // Four places: the mesh is float32, a few micrometres at 40 m. A
      // door plate's numbers and a tag's fill stand twice the lift off the
      // wall, over the plate and the tag's dark silhouette (0.25.1).
      else
        expect(q.offWall).toBeCloseTo(
          ([PIXEL_TINT.plateInk, ...PIXEL_TINT.tag].some((t) =>
            sameTint(q.tint, t),
          )
            ? 2
            : 1) * DECAL_LIFT,
          4,
        );
    }
  });

  it("points every built floor arrow the way its turn says", () => {
    // Mutation caught: the arrow's uv flipped (it would point into the room
    // instead of out), or the floor quad turned the wrong way.
    const room = generateRoom(CANNED_HUB);
    const arrows = room.decals.filter((d) => d.kind === "arrow");
    expect(arrows.length).toBeGreaterThan(0);
    const quads = decalQuads(buildRoomMesh(room, LOOK).static).filter(
      (q) => q.tile === DECAL_TILES.arrow[0],
    );
    expect(quads.length).toBe(arrows.length);
    const DIR: Record<number, [number, number]> = {
      0: [0, -1],
      1: [1, 0],
      2: [0, 1],
      3: [-1, 0],
    };
    for (const q of quads) {
      const a = arrows.find(
        (d) =>
          Math.abs(d.x * CELL - q.cx) < 0.01 &&
          Math.abs(d.y * CELL - q.cz) < 0.01,
      );
      expect(a).toBeDefined();
      const [dx, dz] = DIR[a!.turn]!;
      // The vertices at the tile's top v lie further along the turn than those at its bottom v.
      expect(
        (q.topX - q.bottomX) * dx + (q.topZ - q.bottomZ) * dz,
      ).toBeGreaterThan(0.5);
    }
  });

  it("never lays a decal quad over a label, a screen or a mark (the spec's test)", () => {
    // Mutation caught: a wall decal on a text surface's plane and rectangle,
    // in any condition.
    for (const status of ["stable", "draft", "deprecated", "archived"])
      for (const p of [CANNED_BRIDGE, CANNED_WORKSHOP, CANNED_HUB]) {
        const room = generateRoom({ ...p, status });
        const mesh = buildRoomMesh(room, LOOK).static;
        const text = textQuads(mesh); // layer >= TEXT_BASE, or emissive screens
        const decals = decalQuads(mesh).filter((q) => q.normal[1] < 0.99);
        expect(text.length).toBeGreaterThan(0);
        for (const d of decals)
          for (const t of text) expect(coplanarOverlap(d, t, 0.05)).toBe(false);
      }
    // Every decal against every text quad in twelve rooms: about 9 s of CPU
    // on a quiet machine and well over 15 s with every core busy, so the
    // budget is several times the loaded time rather than twice it.
  }, 120_000);

  it("sets every possible stencil through allowed marks only (Review Focus 3)", () => {
    // Mutation caught: a stencil drawn from a template string ("DECK 23"),
    // which the runtime guard would reject, or a numeral outside MARKS.
    const allowed = new Set<string>([
      MARKS.deckWord,
      MARKS.bayWord,
      ...MARKS.numerals,
      ...MARKS.bayLetters,
    ]);
    for (let n = 1; n <= 99; n++)
      for (const letter of [0, 1, 2, 3, 4])
        for (const lines of [1, 2] as const)
          for (const line of stencilMarks({ deck: n, bay: n, letter, lines }))
            for (const mark of line) expect(allowed.has(mark)).toBe(true);
  });

  it("tints each kind as C20 says, from its own tiles (2.7 C20)", () => {
    // Mutation caught: a kind drawn in another kind's colour or tile, an
    // arrow in a fixed colour instead of the room's accent, a wall stencil
    // light or a floor stencil dark, or a stencil off the solid tile.
    const room = generateRoom({ ...CANNED_HUB, status: "deprecated" });
    const quads = decalQuads(buildRoomMesh(room, LOOK).static);
    const kinds = new Set<string>();
    const same = (p: V3, q: readonly number[]) =>
      p.every((x, i) => Math.abs(x - (q[i] ?? NaN)) < 1e-6);
    const inTiles = (k: keyof typeof DECAL_TILES, t: number) =>
      DECAL_TILES[k].includes(t);
    const pixelTints: readonly (readonly number[])[] = [
      ...PIXEL_TINT.tag,
      PIXEL_TINT.tagOutline,
      ...PIXEL_TINT.scribble,
      PIXEL_TINT.plate,
      PIXEL_TINT.plateInk,
    ];
    for (const q of quads) {
      if (inTiles("chevrons", q.tile)) {
        expect(same(q.tint, DECAL_TINT.chevrons)).toBe(true);
        kinds.add("chevrons");
      } else if (inTiles("arrow", q.tile)) {
        expect([...q.tint]).toEqual(accentTint(1));
        kinds.add("arrow");
      } else if (inTiles("grime", q.tile)) {
        expect(same(q.tint, DECAL_TINT.grime)).toBe(true);
        kinds.add("grime");
      } else if (inTiles("streak", q.tile)) {
        expect(same(q.tint, DECAL_TINT.streak)).toBe(true);
        kinds.add("streak");
      } else if (inTiles("rust", q.tile)) {
        expect(same(q.tint, DECAL_TINT.rust)).toBe(true);
        kinds.add("rust");
      } else if (pixelTints.some((t) => same(q.tint, t))) {
        // A tag, scribble or plate (0.25.1): its own tints, on the wall.
        expect(q.tile).toBe(DECAL_TILES.solid[0]);
        expect(q.normal[1]).toBeLessThan(0.99);
      } else {
        expect(q.tile).toBe(DECAL_TILES.solid[0]);
        const floor = q.normal[1] > 0.99;
        expect(
          same(
            q.tint,
            floor ? DECAL_TINT.floorStencil : DECAL_TINT.wallStencil,
          ),
        ).toBe(true);
        kinds.add(floor ? "floor stencil" : "wall stencil");
      }
    }
    expect([...kinds]).toEqual(
      expect.arrayContaining([
        "arrow",
        "chevrons",
        "floor stencil",
        "grime",
        "rust",
        "wall stencil",
      ]),
    );
  });

  it("keeps every wall decal off the accent stripe's band (2.7 C9, C21)", () => {
    // Mutation caught: a streak hung across the stripe in one quad, the
    // two coplanar at `DECAL_LIFT` and fighting for the same depth.
    let crossing = 0;
    for (const status of ["deprecated", "archived"])
      for (const p of [
        CANNED_BRIDGE,
        CANNED_WORKSHOP,
        CANNED_HUB,
        // The first reseeded workshop with a decal across the band both
        // ways (GAME_VERSION 5): the canned places have none.
        { ...CANNED_WORKSHOP, permalink: "pipe-shop-5" },
      ]) {
        const room = generateRoom({ ...p, status });
        crossing += room.decals.filter(
          (d) =>
            d.on === "wall" &&
            d.h < ACCENT_STRIPE.h1 &&
            d.h + d.length > ACCENT_STRIPE.h0,
        ).length;
        const quads = decalQuads(buildRoomMesh(room, LOOK).static);
        for (const q of quads) {
          if (q.normal[1] > 0.99) continue;
          expect(
            q.y0 < ACCENT_STRIPE.h1 - 1e-4 && q.y1 > ACCENT_STRIPE.h0 + 1e-4,
          ).toBe(false);
        }
      }
    // Some wall decals do cross the band, so the split is exercised.
    expect(crossing).toBeGreaterThan(0);
  });

  it(`keeps a room's decals under ${String(DECAL_BUDGET)} triangles: the hub at every condition and at the cap (2.7 C21)`, () => {
    // Mutation caught: a stencil's runs drawn as boxes (six faces each,
    // as `pixelBoxes` lays them) instead of one quad each, which takes the
    // derelict hub past the budget.
    expect(DECAL_BUDGET).toBe(1500);
    const rooms = [
      ...["stable", "draft", "deprecated", "archived"].map((status) =>
        generateRoom({ ...CANNED_HUB, status }),
      ),
      cappedHub(),
    ];
    expect(rooms.at(-1)!.decals.length).toBe(160);
    for (const room of rooms) {
      const mesh = buildRoomMesh(room, LOOK).static;
      let vertices = 0;
      for (let i = 0; i < mesh.count; i++)
        if (mesh.vertices[i * FLOATS_PER_VERTEX + 12] === FLAG.decal)
          vertices++;
      expect(vertices).toBeGreaterThan(0);
      expect(vertices / 3).toBeLessThan(DECAL_BUDGET);
    }
  }, 30_000);

  it("lays no decal triangle on the plane of the baseboard, the stripe or any other surface it overlaps (2.7 C21)", () => {
    // Mutation caught: wall decals not cut out of the construction
    // baseboard's band (0 to 0.3 m, `DECAL_LIFT` off the wall like the
    // decals), so a low smear or a riser's bleed fights the hazard stripes
    // for depth; or not cut out of the accent stripe's band.
    const rooms: RoomSpec[] = [];
    for (const status of ["stable", "draft", "deprecated", "archived"])
      for (const p of [CANNED_BRIDGE, CANNED_WORKSHOP, CANNED_HUB])
        rooms.push(generateRoom({ ...p, status }));
    for (let i = 0; i < 12; i++)
      for (const p of [CANNED_BRIDGE, CANNED_WORKSHOP])
        rooms.push(
          generateRoom({
            ...p,
            status: "draft",
            permalink: `${p.permalink}-${String(i)}`,
          }),
        );
    let checked = 0;
    let low = 0;
    for (const room of rooms) {
      const mesh = buildRoomMesh(room, LOOK).static;
      const key = (n: V3, plane: number) =>
        `${n[0].toFixed(2)},${n[2].toFixed(2)},${String(Math.round(plane * 100))}`;
      const others = new Map<string, Flat[]>();
      const decals: Flat[] = [];
      for (let i = 0; i + 2 < mesh.count; i += 3) {
        const vs = [0, 1, 2].map((k) => vertexAt(mesh, i + k));
        const first = vs[0]!;
        if (Math.abs(first.n[1]) > 0.01) continue;
        const f = flatOf(vs);
        if (first.flag === FLAG.decal) decals.push(f);
        else {
          const k = key(f.normal, f.plane);
          const list = others.get(k) ?? [];
          list.push(f);
          others.set(k, list);
        }
      }
      if (room.condition === "construction")
        low += room.decals.filter((d) => d.on === "wall" && d.h < 0.3).length;
      for (const d of decals) {
        checked++;
        for (const dp of [-1, 0, 1])
          for (const o of others.get(key(d.normal, d.plane + dp / 100)) ?? [])
            expect(coplanarOverlap(d, o, 1e-3)).toBe(false);
      }
    }
    expect(checked).toBeGreaterThan(1000);
    // Wall decals do reach down into the baseboard's band in construction
    // rooms, so the cut is exercised.
    expect(low).toBeGreaterThan(0);
  }, 30_000);

  it("reads every stencil the right way round on the floor at each turn and on the wall (2.7 C19)", () => {
    // Mutation caught: a stencil line laid turned half round in place
    // (mirrored left to right and flipped top to bottom), which reads
    // upside down, or the floor quad's axes swapped.
    const base = {
      kind: "stencil" as const,
      along: 0,
      variant: 0,
      seed: 0,
      width: 1.0,
      length: 0.3,
    };
    const quadsOf = (d: Decal) => {
      const b = createBuilder();
      buildDecals((f) => createKit(b, f), b, { ...galleryRoom(), decals: [d] });
      const mesh = b.build();
      expect(mesh.count % 6).toBe(0);
      return Array.from({ length: mesh.count / 6 }, (_, q) => {
        const vs = Array.from({ length: 6 }, (_, k) =>
          vertexAt(mesh, q * 6 + k),
        );
        const mean = (k: 0 | 1 | 2) => vs.reduce((s, v) => s + v.p[k], 0) / 6;
        return [mean(0), mean(1), mean(2)] as V3;
      });
    };
    for (const turn of [0, 1, 2, 3]) {
      const quads = quadsOf({
        ...base,
        on: "floor",
        x: 5.5,
        y: 5.5,
        turn,
        h: 0,
        stencil: { deck: 1, bay: 23, letter: 2, lines: 1 },
      });
      expect(quads.length).toBeGreaterThan(10);
      const [fx, fz] = HERO_FRONT[turn]!;
      const right = (p: V3) => -fz * p[0] + fx * p[2];
      const up = (p: V3) => fx * p[0] + fz * p[2];
      // The first run laid is row 0's first (top left), the last row 4's
      // last (bottom right).
      const first = quads[0]!;
      const last = quads.at(-1)!;
      expect(right(first), `turn ${String(turn)}`).toBeLessThan(
        right(last) - 0.5,
      );
      expect(up(first), `turn ${String(turn)}`).toBeGreaterThan(up(last) + 0.1);
    }
    const wall = quadsOf({
      ...base,
      on: "wall",
      x: 2.5,
      y: 3,
      turn: 0,
      h: 1.5,
      width: 0.9,
      stencil: { deck: 23, bay: 45, letter: 0, lines: 2 },
    });
    // A south wall's slot frame runs `along` towards -x; the lines' split
    // is the middle of the block (11 rows, the gap row in the middle).
    const mid = 1.5 + (11 * 0.024) / 2;
    for (const line of [
      wall.filter((p) => p[1] > mid),
      wall.filter((p) => p[1] < mid),
    ]) {
      expect(line.length).toBeGreaterThan(10);
      const first = line[0]!;
      const last = line.at(-1)!;
      expect(-first[0]).toBeLessThan(-last[0] - 0.3);
      expect(first[1]).toBeGreaterThan(last[1] + 0.05);
    }
    // DECK over BAY.
    expect(wall[0]![1]).toBeGreaterThan(mid);
  });
});

describe("the airlock's hazard ring (M3 C24)", () => {
  it("draws a word stencil dark, not in the floor stencil's light tint", () => {
    // Mutation caught: a word stencil folded into the floor stencil's
    // branch, so CYCLE is drawn pale on the airlock's pale floor.
    const b = createBuilder();
    buildDecals((f) => createKit(b, f), b, {
      ...galleryRoom(),
      decals: [
        {
          kind: "stencil",
          on: "floor",
          x: 2.5,
          y: 2.5,
          turn: 0,
          along: 0,
          h: 0,
          width: 2.4,
          length: 0.6,
          variant: 0,
          seed: 0,
          word: "cycle",
        },
      ],
    });
    const mesh = b.build();
    expect(mesh.count).toBeGreaterThan(0);
    for (let i = 0; i < mesh.count; i++) {
      const tint = vertexAt(mesh, i).tint;
      tint.forEach((c, k) =>
        expect(c).toBeCloseTo(DECAL_TINT.wordStencil[k] ?? NaN, 5),
      );
    }
    expect(DECAL_TINT.wordStencil[0]).toBeLessThan(0.3);
  });

  const ringDecal: Decal = {
    kind: "ring",
    on: "floor",
    x: 5.5,
    y: 5.5,
    turn: 0,
    along: 0,
    h: 0,
    width: 6.4,
    length: 0.5,
    variant: 0,
    seed: 0,
  };
  const built = () => {
    const b = createBuilder();
    buildDecals((f) => createKit(b, f), b, {
      ...galleryRoom(),
      decals: [ringDecal],
    });
    return b.build();
  };

  it("lays a black band and the yellow stripes over it, round its centre, facing up", () => {
    // Mutation caught: the band not closed round (too few pieces or a
    // wrong angle), a piece wound face down, the stripes at the band's
    // height (fighting it) or off the chevrons' tiles, a piece off the
    // band's radii.
    const mesh = built();
    const vs = Array.from({ length: mesh.count }, (_, i) => vertexAt(mesh, i));
    expect(vs.length).toBeGreaterThan(0);
    const cx = ringDecal.x * CELL;
    const cz = ringDecal.y * CELL;
    const outer = ringDecal.width / 2;
    const inner = outer - ringDecal.length;
    const angles = new Set<number>();
    for (let i = 0; i + 2 < vs.length; i += 3) {
      const [a, b, c] = [vs[i]!, vs[i + 1]!, vs[i + 2]!];
      // Counter-clockwise seen from above: the face's normal points up.
      const up =
        (b.p[2] - a.p[2]) * (c.p[0] - a.p[0]) -
        (b.p[0] - a.p[0]) * (c.p[2] - a.p[2]);
      expect(up).toBeGreaterThan(0);
      for (const v of [a, b, c]) {
        expect(v.n).toEqual([0, 1, 0]);
        expect(v.flag).toBe(FLAG.decal);
        const r = Math.hypot(v.p[0] - cx, v.p[2] - cz);
        expect(r).toBeGreaterThanOrEqual(inner - 1e-6);
        expect(r).toBeLessThanOrEqual(outer + 1e-6);
        angles.add(
          Math.round(Math.atan2(v.p[2] - cz, v.p[0] - cx) * 1000) / 1000,
        );
      }
    }
    // Pieces all the way round: at least 12 distinct corner angles, spread
    // over every quarter.
    expect(angles.size).toBeGreaterThanOrEqual(12);
    for (const q of [0, 1, 2, 3]) {
      const lo = -Math.PI + (q * Math.PI) / 2;
      expect([...angles].some((t) => t >= lo && t < lo + Math.PI / 2)).toBe(
        true,
      );
    }
    const base = vs.filter((v) => Math.abs(v.p[1] - DECAL_LIFT) < 1e-9);
    const stripes = vs.filter((v) => Math.abs(v.p[1] - 2 * DECAL_LIFT) < 1e-9);
    expect(base.length + stripes.length).toBe(vs.length);
    expect(base.length).toBe(stripes.length);
    const tinted = (v: Vertex, t: readonly number[]) =>
      v.tint.every((c, k) => Math.abs(c - (t[k] ?? NaN)) < 1e-6);
    for (const v of base) expect(tinted(v, DECAL_TINT.ringBase)).toBe(true);
    for (const v of stripes) {
      expect(tinted(v, DECAL_TINT.ring)).toBe(true);
      const tile = Math.floor(v.v * 4 - 1e-9) * 4 + Math.floor(v.u * 4 - 1e-9);
      expect(DECAL_TILES.chevrons).toContain(tile);
    }
  });
});

describe("the pixel wall decals (0.25.1 D-2, D-4)", () => {
  /** A wall decal on a south wall's edge (2, 3): its anchor, turn 0. */
  const onSouth = (
    kind: "tag" | "scribble" | "plate",
    size: { h: number; width: number; length: number },
    variant = 0,
  ): Decal => ({
    kind,
    on: "wall",
    x: 2.5,
    y: 4,
    turn: 0,
    along: 0.1,
    variant,
    seed: 1234,
    ...size,
  });

  /** One quad of a built decal, in the wall's terms: `a` along (the slot frame's, -x here), `y` up. */
  interface WallQuad {
    a0: number;
    a1: number;
    y0: number;
    y1: number;
    off: number;
    tint: V3;
    layer: number;
    flag: number;
  }
  const quadsOf = (d: Decal): WallQuad[] => {
    const b = createBuilder();
    buildDecals((f) => createKit(b, f), b, { ...galleryRoom(), decals: [d] });
    const mesh = b.build();
    expect(mesh.count % 6).toBe(0);
    return Array.from({ length: mesh.count / 6 }, (_, q) => {
      const vs = Array.from({ length: 6 }, (_, k) => vertexAt(mesh, q * 6 + k));
      const as = vs.map((v) => d.x * CELL - v.p[0]);
      const ys = vs.map((v) => v.p[1]);
      for (const v of vs) expect(v.n[2]).toBeCloseTo(-1, 6);
      return {
        a0: Math.min(...as),
        a1: Math.max(...as),
        y0: Math.min(...ys),
        y1: Math.max(...ys),
        off: d.y * CELL - vs[0]!.p[2],
        tint: vs[0]!.tint,
        layer: vs[0]!.layer,
        flag: vs[0]!.flag,
      };
    });
  };
  const same = (p: V3, q: readonly number[]) =>
    p.every((x, i) => Math.abs(x - (q[i] ?? NaN)) < 1e-6);
  /**
   * The lit cells `"row,col"` the quads in `ink` cover, on the grid all
   * of `quads` share: its pixel the smallest quad height, its left and
   * top the quads' own extremes.
   */
  const cellsOf = (quads: WallQuad[], ink: readonly number[]) => {
    const px = Math.min(...quads.map((q) => q.y1 - q.y0));
    const left = Math.min(...quads.map((q) => q.a0));
    const top = Math.max(...quads.map((q) => q.y1));
    const out = new Set<string>();
    for (const q of quads) {
      if (!same(q.tint, ink)) continue;
      const row = Math.round((top - q.y1) / px);
      const col = Math.round((q.a0 - left) / px);
      const len = Math.round((q.a1 - q.a0) / px);
      for (let c = col; c < col + len; c++)
        out.add(`${String(row)},${String(c)}`);
    }
    return out;
  };
  const litCells = (rows: readonly string[], dr = 0, dc = 0) => {
    const out = new Set<string>();
    rows.forEach((line, r) =>
      [...line].forEach((ch, c) => {
        if (ch === "#") out.add(`${String(r + dr)},${String(c + dc)}`);
      }),
    );
    return out;
  };

  it("sets the tag slanted, one cell left per three rows down, ringed by its outline", () => {
    // Mutation caught: a tag set unslanted, slanted the other way or
    // mirrored, its fill at the silhouette's depth (two quads fighting),
    // or a fill off its variant's colour.
    for (const variant of [0, 1, 2]) {
      const d = onSouth("tag", { h: 0.6, width: 1.4, length: 0.45 }, variant);
      const quads = quadsOf(d);
      const fill = PIXEL_TINT.tag[variant]!;
      const text = textRows(MARKS.sprayTag);
      const want = new Set<string>();
      text.forEach((line, r) =>
        [...line].forEach((ch, c) => {
          if (ch === "#")
            want.add(
              `${String(r + 1)},${String(c + 1 + Math.floor((4 - r) / 3))}`,
            );
        }),
      );
      expect(cellsOf(quads, fill)).toEqual(want);
      // The dark silhouette under the fill: the fill and its outline ring.
      const dark = cellsOf(quads, PIXEL_TINT.tagOutline);
      const ring = [...dark].filter((c) => !want.has(c));
      expect(ring.length).toBeGreaterThan(want.size / 2);
      for (const c of want) expect(dark.has(c)).toBe(true);
      expect(dark.size).toBe(tagPicture().join("").replace(/\./g, "").length);
      for (const q of quads) {
        expect(q.layer).toBe(LAYER.decal);
        expect(q.flag).toBe(FLAG.decal);
        expect(q.off).toBeCloseTo((same(q.tint, fill) ? 2 : 1) * DECAL_LIFT, 6);
        expect(same(q.tint, fill) || same(q.tint, PIXEL_TINT.tagOutline)).toBe(
          true,
        );
        // Inside its box: the pixels as large as the box allows.
        expect(q.a0).toBeGreaterThanOrEqual(d.along - d.width / 2 - 1e-6);
        expect(q.a1).toBeLessThanOrEqual(d.along + d.width / 2 + 1e-6);
        expect(q.y0).toBeGreaterThanOrEqual(d.h - 1e-6);
        expect(q.y1).toBeLessThanOrEqual(d.h + d.length + 1e-6);
      }
      // The pixel is as large as the box allows: the picture's columns
      // fill its width (a tag is long, so width binds, not height).
      const pic = tagPicture();
      const px = Math.min(...quads.map((q) => q.y1 - q.y0));
      expect(px).toBeCloseTo(
        Math.min(d.width / pic[0]!.length, d.length / pic.length),
        6,
      );
    }
    // Every outline cell touches the fill up, down, left or right, and
    // every such neighbour of the fill is outline; a cell that touches the
    // fill only at a corner stays bare, so the letters keep their shape.
    // Mutation caught: the outline grown all eight ways.
    const pic = tagPicture();
    const at = (r: number, c: number) => pic[r]?.[c] ?? ".";
    let corners = 0;
    pic.forEach((line, r) =>
      [...line].forEach((ch, c) => {
        if (ch === "#") return;
        const side = [
          [r - 1, c],
          [r + 1, c],
          [r, c - 1],
          [r, c + 1],
        ].some(([y, x]) => at(y!, x!) === "#");
        const corner = [
          [r - 1, c - 1],
          [r - 1, c + 1],
          [r + 1, c - 1],
          [r + 1, c + 1],
        ].some(([y, x]) => at(y!, x!) === "#");
        expect(ch === "o").toBe(side);
        if (corner && !side) corners++;
      }),
    );
    expect(corners).toBeGreaterThan(0);
  });

  it("writes the scribble's numbers in order, each glyph a pixel up, down or level", () => {
    // Mutation caught: the numbers out of order, one left out, every glyph
    // on one line (no hand), or an ink off the variant's.
    const glyphsOf = (mark: string) => {
      const rows = textRows(mark);
      const n = ((rows[0]?.length ?? 0) + 1) / 4;
      return Array.from({ length: n }, (_, g) =>
        rows.map((r) => r.slice(g * 4, g * 4 + 3)),
      );
    };
    for (const seed of [1, 2, 3, 1234]) {
      const pic = scribblePicture(seed);
      expect(pic.length).toBe(7);
      let col = 0;
      const shifts: number[] = [];
      MARKS.numbers.forEach((mark, i) => {
        if (i > 0) col += 5;
        glyphsOf(mark).forEach((glyph, g) => {
          if (g > 0) col += 1;
          const cut = pic.map((r) => r.slice(col, col + 3));
          const shift = [0, 1, 2].find((s) =>
            cut.every((line, r) => line === (glyph[r - s] ?? "...")),
          );
          expect(shift, `${String(seed)} ${mark} ${String(g)}`).toBeDefined();
          shifts.push(shift!);
          col += 3;
        });
      });
      expect(col).toBe(pic[0]!.length);
      expect(new Set(shifts).size).toBeGreaterThan(1);
    }
    for (const variant of [0, 1]) {
      const d = onSouth(
        "scribble",
        { h: 1.3, width: 0.7, length: 0.12 },
        variant,
      );
      const quads = quadsOf(d);
      const ink = PIXEL_TINT.scribble[variant]!;
      for (const q of quads) expect(same(q.tint, ink)).toBe(true);
      const pic = scribblePicture(d.seed);
      // The picture's first row may be dark: the grid's top is the topmost lit row.
      const first = pic.findIndex((r) => r.includes("#"));
      const lead = Math.min(
        ...pic.map((r) => (r.includes("#") ? r.indexOf("#") : Infinity)),
      );
      expect(cellsOf(quads, ink)).toEqual(litCells(pic, -first, -lead));
    }
  });

  it("stencils the plate's numbers black over its grey plate, each at its own lift", () => {
    // Mutation caught: the numbers at the plate's depth (fighting it), the
    // plate missing, or numbers other than MARKS.numbers.
    const d = onSouth("plate", { h: 1.55, width: 0.32, length: 0.08 });
    const quads = quadsOf(d);
    const plate = quads.filter((q) => same(q.tint, PIXEL_TINT.plate));
    expect(plate.length).toBe(1);
    expect(plate[0]!.off).toBeCloseTo(DECAL_LIFT, 6);
    expect(plate[0]!.a1 - plate[0]!.a0).toBeCloseTo(d.width, 6);
    expect(plate[0]!.y0).toBeCloseTo(d.h, 6);
    expect(plate[0]!.y1).toBeCloseTo(d.h + d.length, 6);
    const ink = quads.filter((q) => same(q.tint, PIXEL_TINT.plateInk));
    expect(ink.length + plate.length).toBe(quads.length);
    for (const q of ink) expect(q.off).toBeCloseTo(2 * DECAL_LIFT, 6);
    const want = Array.from({ length: 5 }, () => "");
    MARKS.numbers.forEach((mark, i) =>
      textRows(mark).forEach((r, k) => {
        want[k] += (i === 0 ? "" : ".....") + r;
      }),
    );
    expect(
      platePicture()
        .slice(1, 6)
        .map((r) => r.slice(1, -1)),
    ).toEqual(want);
    const lead = Math.min(
      ...want.map((r) => (r.includes("#") ? r.indexOf("#") : Infinity)),
    );
    expect(cellsOf(ink, PIXEL_TINT.plateInk)).toEqual(litCells(want, 0, -lead));
  });

  it(`keeps the capped hub under ${String(DECAL_BUDGET)} triangles with a tag, a scribble and a plate on top (2.7 C21)`, () => {
    // Mutation caught: a tag's pixels drawn one quad per cell instead of
    // one per run, which takes the full room past the budget. The tag and
    // the scribble sit at their highest and lowest, each clear of the
    // stripe, as the generator lays them.
    const count = (room: RoomSpec) => {
      const mesh = buildRoomMesh(room, LOOK).static;
      let n = 0;
      for (let i = 0; i < mesh.count; i++)
        if (mesh.vertices[i * FLOATS_PER_VERTEX + 12] === FLAG.decal) n++;
      return n / 3;
    };
    const hub = cappedHub();
    const extra = [
      onSouth("tag", { h: 0.7, width: 1.6, length: 0.45 }),
      onSouth("scribble", { h: 1.3, width: 0.7, length: 0.12 }),
      onSouth("plate", { h: 1.55, width: 0.32, length: 0.08 }),
    ];
    const pixels = count({ ...galleryRoom(), decals: extra });
    expect(pixels).toBeGreaterThan(100);
    expect(count(hub) + pixels).toBeLessThan(DECAL_BUDGET);
    // The scribble at its lowest (1.3 m) never crosses the stripe.
    const low = { ...galleryRoom(), decals: [extra[1]!] };
    const scribble = decalQuads(buildRoomMesh(low, LOOK).static, low);
    expect(scribble.length).toBeGreaterThan(0);
    for (const q of scribble)
      expect(q.y0).toBeGreaterThanOrEqual(ACCENT_STRIPE.h1 - 1e-4);
  }, 30_000);

  it("draws the gallery's tag, scribble and plate, lifted off their walls and off the stripe", () => {
    // Mutation caught: a pixel decal dropped by the recipe, or one laid
    // across the accent stripe in one quad.
    const room = galleryRoom();
    expect(room.decals.map((d) => d.kind)).toEqual([
      "tag",
      "scribble",
      "plate",
    ]);
    const quads = decalQuads(buildRoomMesh(room, LOOK).static, room);
    expect(quads.length).toBeGreaterThan(100);
    for (const q of quads) {
      expect(q.normal[1]).toBeLessThan(0.99);
      const ink = [PIXEL_TINT.plateInk, ...PIXEL_TINT.tag].some((t) =>
        same(q.tint, t),
      );
      expect(q.offWall).toBeCloseTo((ink ? 2 : 1) * DECAL_LIFT, 4);
      expect(
        q.y0 < ACCENT_STRIPE.h1 - 1e-4 && q.y1 > ACCENT_STRIPE.h0 + 1e-4,
      ).toBe(false);
    }
  });
});
