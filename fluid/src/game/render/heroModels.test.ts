import { describe, expect, it } from "vitest";

import { HERO_FOOTING, heroFootprint, heroLift } from "../world/footprints";
import {
  HERO_CATALOGUE,
  HERO_FLOOR_TOP,
  HERO_KINDS,
  HERO_WALL_TOP,
  heroSurfaces,
} from "../world/heroes";
import { CURIO_CATALOGUE, CURIO_KINDS } from "../world/curios";
import { PROP_CATALOGUE, PROP_KINDS } from "../world/props";
import { turnForSide, wallAnchor } from "../world/sites";
import type { Hero, HeroKind, Side, WallSlot } from "../world/types";
import { CELL } from "../world/units";
import { FLAG, createBuilder, type MeshData, type V3 } from "./geometry";
import { createKit, frameAt, frameForSlot, type Frame } from "./kit";
import { LOOK } from "./looks";
import {
  clearAbove,
  floatingGlow,
  inBox,
  looseParts,
  placeMesh,
  placeParts,
  positions,
  sameTriangles,
  recordingKitAt,
  sharedPlanes,
  toLocal,
  upwardFaceAt,
  worstWinding,
  type Part,
} from "./modelChecks";
import { poseKey } from "./models/common";
import { buildCurio } from "./models/curios";
import { buildHero, buildHeroMesh, buildHeroMovers } from "./models/heroes";
import { BARE_CHEST_TOP } from "./models/heroes/chest";
import { CYCLE_OPEN, boxLeafMovers } from "./models/heroes/street";
import { HERO_BANK, WHOLE_MOVERS } from "./models/heroes/common";
import { buildProp } from "./models/props";
import { FLOOR_TOP, WALL_TOP } from "./models/props/common";

const EPS = 1e-4;
/**
 * A free hero's anchor, in cell units: the middle of a cell's width, on a row
 * line.
 */
const FREE_AT = { x: 4.5, y: 3 } as const;
const SIDES: readonly Side[] = ["n", "e", "s", "w"];

/**
 * The variants whose models stand lower than their kind's catalogue
 * top, by design, and the top each reaches instead: the bare gold chest
 * (`BARE_CHEST_TOP`), lower than the crated one, and the neon bike's open
 * variant (0.25.2), which has no canopy and stops at its tail
 * (`CYCLE_OPEN.top`). The catalogue keeps one top per kind, the closed
 * variant's, so that is still the ceiling the kind is placed under.
 */
const LOWER_TOPS: Partial<Record<HeroKind, Record<number, number>>> = {
  "neon-bike": { 1: CYCLE_OPEN.top },
  "gold-chest": { 0: BARE_CHEST_TOP },
};

/** The grid a catalogue surface is sampled on, in each direction. */
const SURFACE_GRID = 7;

/**
 * How high above a catalogue surface must stay clear of mesh, in metres:
 * enough room for a hand or a held object. The laser desk's arm passes
 * well above this over its desk top, so the rule holds there too; a kind
 * that turns out to need less is a finding for the report, not a reason to
 * shrink this number.
 */
const HEADROOM = 0.25;

/** The wall edge whose side takes turn `t`. */
function sideFor(t: number): Side {
  const side = SIDES.find((s) => turnForSide(s) === t);
  if (!side) throw new Error(`no side for turn ${String(t)}`);
  return side;
}

/** A hero built once at the origin, with every kit call recorded. */
function buildRecorded(
  kind: HeroKind,
  variant: number,
): { mesh: MeshData; parts: Part[] } {
  const builder = createBuilder();
  const parts: Part[] = [];
  buildHero(recordingKitAt(builder, parts), kind, variant, LOOK);
  return { mesh: builder.build(), parts };
}

/**
 * The hero at turn `t`: centred on `FREE_AT` for a free footing, on the
 * wall point of the edge at `(3, 4)` whose side takes the turn for a
 * wall-anchored one; its world offset in metres, and that edge.
 */
function heroAt(
  kind: HeroKind,
  variant: number,
  t: number,
): { hero: Hero; at: V3; edge: WallSlot | null } {
  if (HERO_FOOTING[kind] === "free") {
    return {
      hero: { kind, variant, x: FREE_AT.x, y: FREE_AT.y, turn: t, seed: 0 },
      at: [FREE_AT.x * CELL, 0, FREE_AT.y * CELL],
      edge: null,
    };
  }
  const edge: WallSlot = { x: 3, y: 4, side: sideFor(t) };
  const a = wallAnchor(edge);
  return {
    hero: { kind, variant, x: a.x, y: a.y, turn: t, seed: 0 },
    at: [a.x * CELL, 0, a.y * CELL],
    edge,
  };
}

/** Triangles per kind and variant at turn 0, for the table at the end. */
const triangles: string[] = [];

describe("hero models", () => {
  for (const kind of HERO_KINDS) {
    const entry = HERO_CATALOGUE[kind];
    for (let v = 0; v < entry.variants; v++) {
      const { mesh, parts } = buildRecorded(kind, v);
      triangles.push(`${kind} ${String(v)}: ${String(mesh.count / 3)}`);

      it(`${kind} variant ${String(v)} builds the same floats twice`, () => {
        // Built as the checks build it, moving parts in place.
        const b = createBuilder();
        buildHero((f) => createKit(b, f), kind, v, LOOK);
        const again = b.build();
        expect(again.count).toBe(mesh.count);
        expect(Array.from(again.vertices)).toEqual(Array.from(mesh.vertices));
      });

      it(`${kind} variant ${String(v)} stands on the floor, its wall or another part`, () => {
        const wall =
          HERO_FOOTING[kind] === "free" ? null : frameAt([0, 0, 0], 0);
        expect(looseParts(parts, wall, heroLift(kind))).toEqual([]);
      });

      if (HERO_FOOTING[kind] !== "flush")
        it(`${kind} variant ${String(v)} rests exactly at its lift`, () => {
          // Mutation caught: a floater whose part hangs below its lift, or
          // a standing hero that floats clear of the floor.
          const low = Math.min(...positions(mesh).map((p) => p[1]));
          expect(low).toBeCloseTo(heroLift(kind), 4);
        });

      for (let t = 0; t < 4; t++) {
        describe(`${kind} variant ${String(v)} turned ${String(t)}`, () => {
          const { hero, at, edge } = heroAt(kind, v, t);
          const placed = placeMesh(mesh, t, at);
          const wall: Frame | null = edge === null ? null : frameForSlot(edge);

          it("stays inside its footprint and under its top", () => {
            const box = heroFootprint(hero);
            const points = positions(placed);
            expect(points.length).toBeGreaterThan(0);
            for (const p of points) {
              expect(inBox(box, p, EPS)).toBe(true);
              expect(p[1]).toBeGreaterThanOrEqual(heroLift(kind) - EPS);
              expect(p[1]).toBeLessThanOrEqual(entry.top + EPS);
            }
          });

          it("reaches its top", () => {
            const top = Math.max(...positions(placed).map((p) => p[1]));
            const want = LOWER_TOPS[kind]?.[v] ?? entry.top;
            expect(top).toBeGreaterThanOrEqual(want - 0.15);
            expect(want).toBeLessThanOrEqual(entry.top);
          });

          it("winds every triangle with its normal", () => {
            expect(placed.count).toBeGreaterThan(0);
            expect(placed.count % 3).toBe(0);
            expect(worstWinding(placed)).toBeGreaterThan(0.999);
          });

          it("stays under the triangle budget", () => {
            expect(placed.count / 3).toBeLessThan(4000);
          });

          it("glows only on or in its body", () => {
            expect(floatingGlow(placeParts(parts, t, at), wall)).toEqual([]);
          });

          if (entry.surfaces.length > 0) {
            it("puts every catalogue surface on a real, clear face of the mesh", () => {
              const tops = heroSurfaces(hero);
              expect(tops.length).toBeGreaterThan(0);
              for (const surf of tops) {
                for (let ix = 0; ix < SURFACE_GRID; ix++)
                  for (let iz = 0; iz < SURFACE_GRID; iz++) {
                    const x =
                      surf.box.x0 +
                      ((surf.box.x1 - surf.box.x0) * ix) / (SURFACE_GRID - 1);
                    const z =
                      surf.box.z0 +
                      ((surf.box.z1 - surf.box.z0) * iz) / (SURFACE_GRID - 1);
                    const label = `${kind} v${String(v)} t${String(t)} (${String(ix)},${String(iz)})`;
                    expect(upwardFaceAt(placed, x, z, surf.h), label).toBe(
                      true,
                    );
                    expect(
                      clearAbove(placed, x, z, surf.h, HEADROOM),
                      label,
                    ).toBe(true);
                  }
              }
            });
          }
        });
      }
    }
  }

  it("lays no two parts of different looks in one plane, over every hero, prop and curio", () => {
    // Mutation caught: a decal, tape or end cap flush with the part under
    // it, which flickers through it on screen.
    const at = frameAt([0, 0, 0], 0);
    const found: string[] = [];
    const check = (name: string, parts: readonly Part[], wall: boolean) => {
      for (const f of sharedPlanes(parts, wall ? at : null)) {
        const where = toLocal(at, f.at).map((x) => x.toFixed(3));
        const what = f.parts.map(
          (i) => `${String(i)}:${parts[i]?.method ?? ""}`,
        );
        found.push(
          `${name} ${what.join(" and ")}, ${(f.area * 1e4).toFixed(2)} cm2 at ${where.join(" ")}`,
        );
      }
    };
    for (const kind of HERO_KINDS)
      for (let v = 0; v < HERO_CATALOGUE[kind].variants; v++)
        check(
          `${kind} ${String(v)}`,
          buildRecorded(kind, v).parts,
          HERO_FOOTING[kind] !== "free",
        );
    for (const kind of PROP_KINDS)
      for (let v = 0; v < PROP_CATALOGUE[kind].variants; v++) {
        const parts: Part[] = [];
        buildProp(recordingKitAt(createBuilder(), parts), kind, v, {
          look: LOOK,
        });
        check(
          `${kind} ${String(v)}`,
          parts,
          PROP_CATALOGUE[kind].anchor === "wall",
        );
      }
    for (const kind of CURIO_KINDS)
      for (let v = 0; v < CURIO_CATALOGUE[kind].variants; v++) {
        const parts: Part[] = [];
        buildCurio(recordingKitAt(createBuilder(), parts), kind, v, LOOK);
        check(`${kind} ${String(v)}`, parts, false);
      }
    expect(found).toEqual([]);
  });

  it("gives the world the models' wall top", () => {
    expect(HERO_WALL_TOP).toBe(WALL_TOP);
  });

  it("gives the world the props' floor top", () => {
    expect(HERO_FLOOR_TOP).toBe(FLOOR_TOP);
  });

  it("puts blink-flagged parts exactly in the kinds whose bank blinks", () => {
    for (const kind of HERO_KINDS)
      for (let v = 0; v < HERO_CATALOGUE[kind].variants; v++) {
        const { parts } = buildRecorded(kind, v);
        const blinks = parts.some((p) => p.flag >= FLAG.blink);
        expect(blinks, `${kind} ${String(v)}`).toBe(
          HERO_BANK[kind] !== "steady",
        );
      }
  });

  it("checks the police box with its door leaves in place (2.6e C19)", () => {
    // Mutation caught: buildHero's default turned to leave the moving parts
    // out, so the loop above would check a doorless police box's envelope,
    // winding, glow contact, float and budget and never the leaves'.
    const { mesh } = buildRecorded("police-box", 0);
    const explicit = createBuilder();
    buildHero(recordingKitAt(explicit, []), "police-box", 0, LOOK, true);
    const body = buildHeroMesh("police-box", 0, LOOK);
    const wings = boxLeafMovers(
      { kind: "police-box", variant: 0, x: 3, y: 4, turn: 0, seed: 0 },
      0,
      LOOK,
    );
    expect(mesh.count).toBe(explicit.build().count);
    expect(mesh.count).toBe(
      body.count + wings.reduce((n, m) => n + m.mesh.count, 0),
    );
    expect(mesh.count).toBeGreaterThan(body.count);
    expect(mesh.count / 3).toBeLessThan(4000);
  });

  it("draws the hoverboard and the flying cloud once, as a mover, at every turn", () => {
    // Mutation caught: a hero drawn twice (instanced and as a mover) or
    // not at all, or a mover built off its anchor or its turn.
    expect([...WHOLE_MOVERS].sort()).toEqual(["flying-cloud", "hoverboard"]);
    for (const kind of WHOLE_MOVERS) {
      const { mesh } = buildRecorded(kind, 0);
      const instanced = buildHeroMesh(kind, 0, LOOK);
      expect(instanced.count, kind).toBe(0);
      for (let t = 0; t < 4; t++) {
        const { hero, at } = heroAt(kind, 0, t);
        const movers = buildHeroMovers(hero, 7, LOOK);
        const label = `${kind} t${String(t)}`;
        expect(
          movers.map((m) => m.key),
          label,
        ).toEqual([poseKey("heroes", 7)]);
        const [m] = movers;
        expect(m, label).toMatchObject({
          part: "prop",
          fixture: -1,
          travel: 0,
          rest: 1,
          swing: 0,
          bank: 0,
          pivot: [at[0], heroLift(kind), at[2]],
        });
        expect(
          sameTriangles(
            [placeMesh(instanced, t, at), ...movers.map((x) => x.mesh)],
            [placeMesh(mesh, t, at)],
          ),
          label,
        ).toBe(true);
      }
    }
  });

  it("gives every other hero its whole mesh and no prop mover", () => {
    // Mutation caught: a third kind emptied, or the police box's leaves
    // keyed or posed as a prop.
    for (const kind of HERO_KINDS) {
      if (WHOLE_MOVERS.has(kind)) continue;
      const { hero } = heroAt(kind, 0, 0);
      expect(buildHeroMesh(kind, 0, LOOK).count, kind).toBeGreaterThan(0);
      const parts = buildHeroMovers(hero, 0, LOOK).map((m) => m.part);
      expect(parts, kind).toEqual(
        kind === "police-box" ? ["wing", "wing"] : [],
      );
    }
  });

  it("refuses a variant the catalogue does not have", () => {
    expect(() => buildHeroMesh("turret", 1, LOOK)).toThrow(/no variant 1/);
    expect(() => buildHeroMesh("arcade-cabinet", -1, LOOK)).toThrow(
      /no variant -1/,
    );
  });

  it("logs every kind and variant's triangle count at turn 0", () => {
    expect(triangles).toHaveLength(
      HERO_KINDS.reduce((n, k) => n + HERO_CATALOGUE[k].variants, 0),
    );
    console.info(`hero triangles at turn 0:\n${triangles.join("\n")}`);
  });
});
