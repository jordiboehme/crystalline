/**
 * The curios' world side (2.6b): the catalogue, the host surface tables,
 * the shared local-to-world transform and `hostSurfaces`, then the pass
 * itself (`curioDraws`, `placeCurios`): its shares, its invariants over
 * the canned places in every archetype and condition, the rooms where
 * nothing fits, the heights, the reach, the rates and one exact pin of a
 * surfaced hero with its curios (C11).
 */
import { describe, expect, it } from "vitest";

import { createRng, seedFor } from "../core/seed";
import { roomWithForcedHero } from "../dev/demo";
import { frameAt, frameForSlot } from "../render/kit";
import {
  CANNED_BRIDGE,
  CANNED_HUB,
  CANNED_WORKSHOP,
  galleryRoom,
  heroHallRoom,
} from "./canned";
import {
  BALL_FLOOR,
  BALL_POOL,
  BALL_SHARE,
  CAPSULE_BESIDE,
  CAPSULE_POOL,
  CAPSULE_SHARE,
  CURIO_CATALOGUE,
  CURIO_CEILING_GAP,
  CUP_POOL,
  CUP_SHARE,
  CURIO_KINDS,
  CURIO_LIFT,
  CURIO_MARGIN,
  CURIO_ORDER,
  DECOR_SURFACES,
  DESK_POOL,
  DESK_SHARE,
  FIGURE_POOLS,
  FIGURE_SHARE,
  FIXTURE_SURFACES,
  GEAR_POOLS,
  GEAR_SHARE,
  PAPER_POOLS,
  PAPER_SHARE,
  PROP_SURFACES,
  RADAR_BESIDE_BALL,
  RADAR_POOL,
  RADAR_SHARE,
  RADIO_POOLS,
  RADIO_SHARE,
  RETRO_POOLS,
  RETRO_SHARE,
  SNACK_POOL,
  SNACK_SHARE,
  TECH_POOLS,
  TECH_SHARE,
  UNDER_POOL,
  UNDER_SHARE,
  VAULT_POOLS,
  VAULT_SHARE,
  cornerSpots,
  curioBox,
  curioDraws,
  curioDrawsOf,
  curioFits,
  curioLift,
  curioOn,
  curioSize,
  curiosClash,
  hostSurfaces,
  placeCurios,
  rawCurios,
  type CurioDraws,
  type CurioSlot,
  type HostSurface,
} from "./curios";
import { dressRoom } from "./dress";
import {
  OPEN_CLEAR,
  decorFootprint,
  footprintOf,
  heroFootprint,
  propFootprint,
  turnedPoint,
} from "./footprints";
import { generateRoom } from "./generate";
import {
  HERO_CATALOGUE,
  HERO_KINDS,
  HERO_POOLS,
  heroCap,
  heroEdges,
  placeHeroes,
  type HeroDraws,
} from "./heroes";
import { blockersFor } from "./move";
import { PROP_CATALOGUE, PROP_KINDS } from "./props";
import { DEGENERATE_PLACES } from "./reachChecks";
import {
  dressingSites,
  edgeKey,
  edgeOf,
  NO_NEAR,
  overlaps,
  pickByRoll,
  wallAnchor,
  type CurioBase,
  type Near,
} from "./sites";
import type {
  Archetype,
  Box,
  Condition,
  Curio,
  CurioKind,
  PlaceInput,
  Prop,
  RoomSpec,
  Side,
  SurfaceSpec,
  WallSlot,
} from "./types";
import { CELL } from "./units";
import { GAME_VERSION } from "../version";

const SIDES: readonly Side[] = ["n", "e", "s", "w"];
/**
 * The kinds since 0.25.1, the desk, snack, figure, paper, radio, vault and
 * cup slots'.
 */
const NEW_KINDS: ReadonlySet<CurioKind> = new Set([
  "floppy-disk",
  "pizza-box",
  "lottery-ticket",
  "disk-525",
  "penguin-figure",
  "report-sheets",
  "radio-set",
  "chip-flask",
  "foam-can",
  "water-cup",
]);
const inside = (inner: Box, outer: Box, eps = 1e-6) =>
  inner.x0 >= outer.x0 - eps &&
  inner.x1 <= outer.x1 + eps &&
  inner.z0 >= outer.z0 - eps &&
  inner.z1 <= outer.z1 + eps;

describe("curio catalogue", () => {
  it("names every kind once, apart from every prop and hero kind", () => {
    expect(new Set(CURIO_KINDS).size).toBe(CURIO_KINDS.length);
    expect(Object.keys(CURIO_CATALOGUE).sort()).toEqual(
      [...CURIO_KINDS].sort(),
    );
    for (const k of CURIO_KINDS) {
      expect((PROP_KINDS as readonly string[]).includes(k), k).toBe(false);
      expect((HERO_KINDS as readonly string[]).includes(k), k).toBe(false);
    }
  });

  it("gives every variant a size, every kind a slot, a class and a facing", () => {
    for (const k of CURIO_KINDS) {
      const e = CURIO_CATALOGUE[k];
      expect(e.sizes.length, k).toBe(e.variants);
      for (const s of e.sizes) {
        expect(s.width, k).toBeGreaterThan(0);
        expect(s.depth, k).toBeGreaterThan(0);
        expect(s.top, k).toBeGreaterThan(0);
        expect(Math.max(s.width, s.depth), k).toBeLessThanOrEqual(0.65);
      }
      expect(e.classes.length, k).toBeGreaterThan(0);
      expect(e.slot === "under", k).toBe(e.classes.includes("under"));
      if (e.floorOnly) expect(e.classes, k).toEqual(["under"]);
      if (e.variantClasses !== undefined) {
        expect(e.variantClasses.length, k).toBe(e.variants);
        for (const vc of e.variantClasses)
          for (const cls of vc) expect(e.classes, k).toContain(cls);
      }
    }
  });

  it("keeps the laptop off the terminal ends (C8)", () => {
    const [laptop] = CURIO_CATALOGUE["beige-laptop"].sizes;
    const [end] = FIXTURE_SURFACES.terminal;
    if (laptop === undefined || end === undefined) throw new Error("tables");
    expect(end.a1 - end.a0).toBeLessThan(Math.min(laptop.width, laptop.depth));
  });

  it("carries no under spot on a terminal", () => {
    // The model draws the swivel chair in the terminal's knee space
    // (`render/models/terminal.ts`'s `TERMINAL_OCCLUDERS`), between the
    // wall and every spot a player can stand on, so no standing player
    // could ever see a curio placed there.
    const terminal: readonly SurfaceSpec[] = FIXTURE_SURFACES.terminal;
    expect(terminal.some((s) => s.cls === "under")).toBe(false);
  });
});

describe("turnedPoint (C4)", () => {
  it("matches frameAt at every turn", () => {
    for (let t = 0; t < 4; t++) {
      const f = frameAt([3 * CELL, 0, 5 * CELL], t);
      for (const [a, d] of [
        [0.3, -0.2],
        [-1.1, 0.4],
        [0, 0.9],
      ] as const) {
        const p = turnedPoint(3, 5, t, a, d);
        expect(p.x).toBeCloseTo(
          f.origin[0] + f.along[0] * a + f.inward[0] * d,
          9,
        );
        expect(p.z).toBeCloseTo(
          f.origin[2] + f.along[2] * a + f.inward[2] * d,
          9,
        );
      }
    }
  });

  it("matches frameForSlot on every wall side, from the slot's wall anchor", () => {
    for (const side of SIDES) {
      const slot: WallSlot = { x: 3, y: 4, side };
      const f = frameForSlot(slot);
      const w = wallAnchor(slot);
      for (const [a, d] of [
        [0.5, 0.3],
        [-0.66, 0.56],
        [0.2, 0.06],
      ] as const) {
        const p = turnedPoint(w.x, w.y, w.turn, a, d);
        expect(p.x, side).toBeCloseTo(
          f.origin[0] + f.along[0] * a + f.inward[0] * d,
          9,
        );
        expect(p.z, side).toBeCloseTo(
          f.origin[2] + f.along[2] * a + f.inward[2] * d,
          9,
        );
      }
    }
  });
});

describe("host surfaces", () => {
  it("finds every host kind of the gallery with its tables' counts", () => {
    const room = galleryRoom();
    const all = hostSurfaces(room);
    const hosts = new Set(all.map((s) => s.host));
    const count = (o: object) => all.filter((s) => s.anchorOf === o).length;
    const machines: Partial<Record<string, readonly unknown[]>> =
      FIXTURE_SURFACES.machine;
    const decorTable: Partial<Record<string, readonly unknown[]>> =
      DECOR_SURFACES;
    const propTable: Partial<Record<string, readonly (readonly unknown[])[]>> =
      PROP_SURFACES;
    for (const f of room.fixtures) {
      const want =
        f.kind === "terminal"
          ? FIXTURE_SURFACES.terminal.length
          : f.kind === "machine"
            ? (machines[f.machine]?.length ?? 0)
            : 0;
      expect(count(f), f.kind).toBe(want);
    }
    for (const d of room.decor)
      expect(count(d), d.kind).toBe(decorTable[d.kind]?.length ?? 0);
    for (const p of room.props)
      expect(count(p), `${p.kind} ${String(p.variant)}`).toBe(
        p.anchor === "floor"
          ? (propTable[p.kind]?.[p.variant]?.length ?? 0)
          : 0,
      );
    for (const h of [
      "terminal",
      "machine:workbench",
      "machine:lab-bench",
      "decor:lab-island",
      "decor:round-table",
      "prop:storage-shelf",
      "prop:filing-cabinet",
      "prop:crate",
    ])
      expect(hosts.has(h), h).toBe(true);
  });

  it("finds every hero top and under spot of the hero hall", () => {
    const room = heroHallRoom();
    const all = hostSurfaces(room);
    for (const h of room.heroes) {
      const e = HERO_CATALOGUE[h.kind];
      const mine = all.filter(
        (s) => s.host === `hero:${h.kind}` && s.anchorOf === h,
      );
      expect(mine.length, h.kind).toBe(e.surfaces.length + e.under.length);
    }
  });

  it("puts every surface box inside its host's footprint, at every side and turn (C5)", () => {
    // One host of each table at every side or turn, on its own.
    for (let t = 0; t < 4; t++) {
      const side = SIDES.find(
        (s) => wallAnchor({ x: 3, y: 4, side: s }).turn === t,
      );
      if (side === undefined) throw new Error("side");
      const slot: WallSlot = { x: 3, y: 4, side };
      const base = { ...galleryRoom(), heroes: [], props: [], decor: [] };
      const term = {
        kind: "terminal" as const,
        slot,
        heading: "x",
        lines: [],
        section: 0,
        seed: 1,
      };
      const wb = {
        kind: "machine" as const,
        slot,
        machine: "workbench" as const,
        tag: "t",
        hue: 0,
        seed: 1,
      };
      const lab = { ...wb, machine: "lab-bench" as const };
      for (const fx of [term, wb, lab]) {
        const room = { ...base, fixtures: [fx] };
        const box = footprintOf(fx);
        if (box === null) throw new Error("footprint");
        for (const s of hostSurfaces(room))
          expect(inside(s.box, box), `${s.host} ${side}`).toBe(true);
      }
      for (const kind of Object.keys(
        DECOR_SURFACES,
      ) as (keyof typeof DECOR_SURFACES)[]) {
        const d = { kind, x: 8.5, y: 6, turn: t, seed: 1 };
        const room = { ...base, fixtures: [], decor: [d] };
        const box = decorFootprint(d);
        if (box === null) throw new Error("decor footprint");
        for (const s of hostSurfaces(room))
          expect(inside(s.box, box), `${kind} ${t}`).toBe(true);
      }
      for (const kind of Object.keys(
        PROP_SURFACES,
      ) as (keyof typeof PROP_SURFACES)[]) {
        const variants = PROP_SURFACES[kind]?.length ?? 0;
        for (let v = 0; v < variants; v++) {
          const p = {
            kind,
            variant: v,
            anchor: "floor" as const,
            x: 8.5,
            y: 6.5,
            turn: t,
            seed: 1,
          };
          const room = { ...base, fixtures: [], props: [p] };
          const box = propFootprint(p);
          if (box === null) throw new Error("prop footprint");
          for (const s of hostSurfaces(room))
            expect(inside(s.box, box), `${kind} ${v} ${t}`).toBe(true);
        }
      }
    }
    // Every hero at every turn, not only the one the hall stands it at.
    const hall = heroHallRoom();
    for (const h0 of hall.heroes)
      for (let t = 0; t < 4; t++) {
        const h = { ...h0, turn: t };
        const room = {
          ...hall,
          fixtures: [],
          decor: [],
          props: [],
          heroes: [h],
        };
        const got = hostSurfaces(room);
        const e = HERO_CATALOGUE[h.kind];
        expect(got.length, `${h.kind} ${String(t)}`).toBe(
          e.surfaces.length + e.under.length,
        );
        for (const s of got)
          expect(
            inside(s.box, heroFootprint(h)),
            `${h.kind} ${String(t)}`,
          ).toBe(true);
      }
  });

  it("gives open tops OPEN_CLEAR and every shelf level less, but for the trolley's own open under spot", () => {
    const all = hostSurfaces(galleryRoom());
    for (const s of all) {
      expect(s.clear, s.host).toBeGreaterThan(0);
      expect(s.clear, s.host).toBeLessThanOrEqual(OPEN_CLEAR);
      // A desk, bench or table top is always open.
      if (s.cls === "desk" || s.cls === "bench" || s.cls === "table")
        expect(s.clear, s.host).toBe(OPEN_CLEAR);
      // Every under spot is tucked beneath something with a real, closed
      // gap, but the service trolley's own deck top: that curio rides the
      // open deck, so it takes OPEN_CLEAR like a table top would.
      if (s.cls === "under")
        if (s.host === "prop:trolley") expect(s.clear, s.host).toBe(OPEN_CLEAR);
        else expect(s.clear, s.host).toBeLessThan(OPEN_CLEAR);
    }
    // A shelf host's highest level is its open top; every level below is
    // closed by the one above it.
    const shelves = new Set(
      all.filter((s) => s.cls === "shelf").map((s) => s.anchorOf),
    );
    expect(shelves.size).toBeGreaterThan(0);
    let closed = 0;
    for (const host of shelves) {
      const mine = all
        .filter((s) => s.anchorOf === host && s.cls === "shelf")
        .sort((a, b) => a.h - b.h);
      for (const [i, s] of mine.entries()) {
        if (i === mine.length - 1) expect(s.clear, s.host).toBe(OPEN_CLEAR);
        else {
          expect(s.clear, s.host).toBeLessThan(OPEN_CLEAR);
          closed++;
        }
      }
    }
    expect(closed).toBeGreaterThan(0);
  });
});

describe("curioBox", () => {
  it("is the variant's size centred on the curio, swapped at an odd turn", () => {
    const [size] = CURIO_CATALOGUE["beige-laptop"].sizes;
    if (size === undefined) throw new Error("size");
    const c = {
      kind: "beige-laptop" as const,
      variant: 0,
      x: 4,
      y: 5,
      h: 0.9,
      turn: 1,
      seed: 0,
    };
    const b = curioBox(c);
    expect(b.x1 - b.x0).toBeCloseTo(size.depth, 9);
    expect(b.z1 - b.z0).toBeCloseTo(size.width, 9);
    expect((b.x0 + b.x1) / 2).toBeCloseTo(4 * CELL, 9);
    expect((b.z0 + b.z1) / 2).toBeCloseTo(5 * CELL, 9);
  });
});

const ARCHETYPE_TYPES = {
  bridge: "manifest",
  council: "decision",
  engineering: "runbook",
  archive: "reference",
  lab: "guide",
} satisfies Record<Archetype, string>;

const STATUS = {
  clean: "stable",
  construction: "draft",
  dim: "deprecated",
  derelict: "archived",
} satisfies Record<Condition, string>;

interface Made {
  name: string;
  archetype: Archetype;
  room: RoomSpec;
}

/** The room of `place` in every archetype and every condition. */
function matrix(place: PlaceInput): Made[] {
  const out: Made[] = [];
  for (const [archetype, type] of Object.entries(ARCHETYPE_TYPES))
    for (const [condition, status] of Object.entries(STATUS))
      out.push({
        name: `${place.permalink} ${archetype} ${condition}`,
        archetype: archetype as Archetype,
        room: generateRoom({ ...place, type, status }),
      });
  return out;
}

const OFF = { take: false, roll: 0 };
const ALL_FORCED: CurioDraws = {
  retro: { take: true, roll: 0.5 },
  gear: { take: true, roll: 0.5 },
  ball: { take: true, roll: 0.5, floor: false },
  under: { take: true, roll: 0.5 },
  desk: { take: true, roll: 0.5 },
  snack: { take: true, roll: 0.5 },
  figure: { take: true, roll: 0.5 },
  paper: { take: true, roll: 0.5 },
  radio: { take: true, roll: 0.5 },
};
const WORKSHOPS = matrix(CANNED_WORKSHOP);
const ROOMS = [...WORKSHOPS, ...matrix(CANNED_BRIDGE), ...matrix(CANNED_HUB)];
const base = (r: RoomSpec): CurioBase => {
  const { curios, ...rest } = r;
  void curios;
  return rest;
};
const reseed = (r: RoomSpec, ...key: (string | number)[]): CurioBase => ({
  ...base(r),
  seed: seedFor(...key),
});
/** Draws that force `kind` into its own slot and take no other slot. */
const only = (kind: CurioKind): CurioDraws => {
  const slot = CURIO_CATALOGUE[kind].slot;
  const draw = (mine: CurioSlot) =>
    mine === slot ? { take: true, roll: 0, kind } : OFF;
  return {
    retro: draw("retro"),
    gear: draw("gear"),
    ball: { ...draw("ball"), floor: false },
    under: draw("under"),
    tech: draw("tech"),
    radar: { ...draw("radar"), paired: false },
    capsule: { ...draw("capsule"), paired: false },
    desk: draw("desk"),
    snack: draw("snack"),
    figure: draw("figure"),
    paper: draw("paper"),
    radio: draw("radio"),
    vault: draw("vault"),
    cup: draw("cup"),
  };
};
/** An archetype's whole retro pool weight (`RETRO_POOLS`). */
const retroTotal = (a: Archetype) =>
  RETRO_POOLS[a].reduce((sum, [, w]) => sum + w, 0);
/** A count's tolerance: 4 standard deviations of `n` draws at `p`. */
const within = (count: number, n: number, p: number) =>
  Math.abs(count - n * p) <= 4 * Math.sqrt(n * p * (1 - p));
const contains = (outer: Box, inner: Box, eps = 1e-6) =>
  inner.x0 >= outer.x0 - eps &&
  inner.x1 <= outer.x1 + eps &&
  inner.z0 >= outer.z0 - eps &&
  inner.z1 <= outer.z1 + eps;
/**
 * The surfaces a curio may stand on: each whose box holds its box, at its
 * height.
 */
const hostsOf = (surfaces: readonly HostSurface[], c: Curio) =>
  surfaces.filter((s) => s.h === c.h && contains(s.box, curioBox(c)));

/**
 * The footprint of the host a surface belongs to, found by its family in
 * the room's own lists; null for a host with none (or none found).
 */
function hostFootprint(room: CurioBase, s: HostSurface): Box | null {
  const family = s.host.split(":")[0];
  if (family === "terminal" || family === "machine") {
    const f = room.fixtures.find((x) => x === s.anchorOf);
    return f === undefined ? null : footprintOf(f);
  }
  if (family === "decor") {
    const d = room.decor.find((x) => x === s.anchorOf);
    return d === undefined ? null : decorFootprint(d);
  }
  if (family === "prop") {
    const p = room.props.find((x) => x === s.anchorOf);
    return p === undefined ? null : propFootprint(p);
  }
  const h = room.heroes.find((x) => x === s.anchorOf);
  return h === undefined ? null : heroFootprint(h);
}

/**
 * Every invariant of one pass's output: at most one curio per slot, each
 * standing on a surface it fits (a floor ball apart), no two clashing, the
 * list sorted by `CURIO_ORDER`.
 */
function expectInvariants(
  room: CurioBase,
  curios: readonly Curio[],
  name: string,
) {
  const slots = curios.map((c) => CURIO_CATALOGUE[c.kind].slot);
  expect(new Set(slots).size, name).toBe(slots.length);
  const surfaces = hostSurfaces(room);
  for (const c of curios) {
    if (c.h === 0 && hostsOf(surfaces, c).length === 0) {
      // Only a ball stands on the bare floor.
      expect(CURIO_CATALOGUE[c.kind].slot, `${name} ${c.kind}`).toBe("ball");
      continue;
    }
    expect(
      hostsOf(surfaces, c).some((s) => curioFits(room, c, s)),
      `${name} ${c.kind}`,
    ).toBe(true);
  }
  for (const [i, a] of curios.entries())
    for (const b of curios.slice(i + 1))
      expect(curiosClash(a, b), `${name} ${a.kind} ${b.kind}`).toBe(false);
  expect([...curios].sort(CURIO_ORDER), name).toEqual(curios);
}

describe("the curio pass (C6, C7, C9, C10, C12)", () => {
  it("draws each slot at its share", () => {
    const room = generateRoom(CANNED_WORKSHOP);
    const n = 5000;
    const counts = { retro: 0, gear: 0, ball: 0, under: 0, floor: 0 };
    for (let i = 0; i < n; i++) {
      const d = curioDraws(reseed(room, "draws", i));
      if (d.retro.take) counts.retro++;
      if (d.gear.take) counts.gear++;
      if (d.ball.take) counts.ball++;
      if (d.under.take) counts.under++;
      if (d.ball.floor) counts.floor++;
    }
    expect(within(counts.retro, n, RETRO_SHARE), `retro ${counts.retro}`).toBe(
      true,
    );
    expect(within(counts.gear, n, GEAR_SHARE), `gear ${counts.gear}`).toBe(
      true,
    );
    expect(within(counts.ball, n, BALL_SHARE), `ball ${counts.ball}`).toBe(
      true,
    );
    expect(within(counts.under, n, UNDER_SHARE), `under ${counts.under}`).toBe(
      true,
    );
    expect(within(counts.floor, n, BALL_FLOOR), `floor ${counts.floor}`).toBe(
      true,
    );
  });

  it("places one curio per forced slot in every room that has a host for it, and keeps every invariant", () => {
    for (const { name, room } of ROOMS) {
      const b = base(room);
      const got = placeCurios(b, ALL_FORCED);
      const slots = new Set(got.map((c) => CURIO_CATALOGUE[c.kind].slot));
      expect(slots.has("retro"), `${name} retro`).toBe(true);
      // Beside the retro curio too: a spot is left for it in every room
      // (GAME_VERSION 6; the bridge had only the one at 5).
      expect(slots.has("gear"), `${name} gear`).toBe(true);
      // The under slot needs an under spot (a workbench's lower shelf, a
      // hydroponics trough, a round table, a bench, a service trolley's
      // deck or a hero's), which not every canned room draws, so it is
      // checked only where one exists.
      const hasUnderHost = hostSurfaces(b).some((s) => s.cls === "under");
      expect(slots.has("under"), `${name} under`).toBe(hasUnderHost);
      expectInvariants(b, got, name);
      expect(placeCurios(b, ALL_FORCED), name).toEqual(got);
    }
  });

  it("never stands an under-slot curio on a terminal, across a sweep of generated rooms", () => {
    // A wide sweep: every room `ROOMS` already varies by archetype and
    // condition, plus the gallery (a workbench and a round table) and the
    // hero hall (hero under spots), both hand-built,
    // reseeded a few times each and at a few rolls, so the under slot's
    // pool picks both kinds and its candidates come up in different
    // orders (`candidatesOf`'s seed order depends on `room.seed`).
    const rooms: readonly { name: string; room: RoomSpec }[] = [
      ...ROOMS,
      { name: "gallery", room: galleryRoom() },
      { name: "hero hall", room: heroHallRoom() },
    ];
    let underCurios = 0;
    for (const { name, room } of rooms) {
      for (const roll of [0, 0.5, 0.99]) {
        for (let i = 0; i < 5; i++) {
          const b = reseed(room, "under-sweep", roll, i);
          const got = placeCurios(b, {
            ...ALL_FORCED,
            under: { take: true, roll },
          });
          const surfaces = hostSurfaces(b);
          for (const c of got) {
            if (CURIO_CATALOGUE[c.kind].slot !== "under") continue;
            underCurios++;
            const hosts = hostsOf(surfaces, c).filter((s) =>
              curioFits(b, c, s),
            );
            for (const s of hosts)
              expect(s.host, `${name} ${roll} ${String(i)}`).not.toBe(
                "terminal",
              );
          }
        }
      }
    }
    expect(underCurios).toBeGreaterThan(0);
  });

  it("places the floor ball in a free corner only, and falls back to the surfaces", () => {
    const draws: CurioDraws = {
      ...ALL_FORCED,
      ball: { take: true, roll: 0.25, floor: true },
    };
    // Corners with both walls bare are rare (a wall prop takes 2/3 of the
    // free edges), and every archetype and condition of one place shares
    // its wall props, so the rooms vary by permalink.
    const rooms = [
      ...ROOMS,
      ...Array.from({ length: 16 }, (_, i) =>
        Object.values(ARCHETYPE_TYPES).map((type) => ({
          name: `pipe-shop-${String(i)} ${type}`,
          room: generateRoom({
            ...CANNED_WORKSHOP,
            permalink: `pipe-shop-${String(i)}`,
            type,
          }),
        })),
      ).flat(),
    ];
    let floorBalls = 0;
    for (const { name, room } of rooms) {
      const b = base(room);
      const got = placeCurios(b, draws);
      expectInvariants(b, got, name);
      const balls = got.filter((c) => CURIO_CATALOGUE[c.kind].slot === "ball");
      // Every room has a desk, so the ball always lands somewhere.
      expect(balls.length, name).toBe(1);
      const sites = dressingSites(b);
      const hall = room.hall;
      for (const c of balls) {
        if (c.h !== 0) continue; // fell back to a surface
        floorBalls++;
        const x = c.x * CELL;
        const z = c.y * CELL;
        const nearX = Math.min(x - hall.x0 * CELL, hall.x1 * CELL - x);
        const nearZ = Math.min(z - hall.y0 * CELL, hall.y1 * CELL - z);
        expect(nearX, name).toBeLessThanOrEqual(0.2);
        expect(nearZ, name).toBeLessThanOrEqual(0.2);
        // Neither hall wall edge of its corner carries a wall prop or a
        // hero's edge, and both are free.
        const cx = Math.floor(c.x);
        const cy = Math.floor(c.y);
        const sx = c.x - cx < 0.5 ? "w" : "e";
        const sy = c.y - cy < 0.5 ? "n" : "s";
        const walled = new Set([
          ...room.props
            .filter((p) => p.anchor === "wall")
            .map((p) => edgeKey(edgeOf(p))),
          ...room.heroes.flatMap((h) => heroEdges(h).map(edgeKey)),
        ]);
        for (const side of [sx, sy] as const) {
          const k = edgeKey({ x: cx, y: cy, side });
          expect(sites.free.has(k), `${name} ${k}`).toBe(true);
          expect(walled.has(k), `${name} ${k}`).toBe(false);
        }
        const box = curioBox(c);
        for (const lane of sites.lanes)
          expect(overlaps(box, lane), name).toBe(false);
        for (const t of sites.taken) expect(overlaps(box, t), name).toBe(false);
        for (const p of room.props) {
          const f = propFootprint(p);
          if (f !== null)
            expect(overlaps(box, f), `${name} ${p.kind}`).toBe(false);
        }
        for (const h of room.heroes)
          expect(overlaps(box, heroFootprint(h)), `${name} ${h.kind}`).toBe(
            false,
          );
      }
    }
    expect(floorBalls).toBeGreaterThan(0);
  });

  it("keeps every curio under its clear and the ceiling", () => {
    // The clear: every curio's top against the `clear` of each surface
    // found by its box and height alone, not by `curioFits`, with the gear
    // slot forced to the lit sword so the tall upright ones are tried
    // everywhere: in an archive hub full of shelf levels, and in rooms
    // with the laser desk forced in, whose top has a shelf 1.15 m over it,
    // under the upright sword's 1.22 m.
    const rooms: RoomSpec[] = [
      generateRoom({ ...CANNED_HUB, type: ARCHETYPE_TYPES.archive }),
    ];
    for (const place of [CANNED_HUB, CANNED_WORKSHOP])
      for (const type of [ARCHETYPE_TYPES.lab, ARCHETYPE_TYPES.bridge]) {
        const { room, placed } = roomWithForcedHero(
          { ...place, type },
          "laser-desk",
        );
        if (placed !== null) rooms.push(room);
      }
    expect(rooms.length).toBeGreaterThan(1);
    let swords = 0;
    let underClear = 0;
    for (const [r, room] of rooms.entries())
      for (let i = 0; i < 40; i++) {
        const b = reseed(room, "clear", r, i);
        const got = placeCurios(b, {
          ...curioDraws(b),
          gear: { take: true, roll: 0, kind: "light-sword" },
        });
        expectInvariants(b, got, `clear ${String(r)} ${String(i)}`);
        const surfaces = hostSurfaces(b);
        for (const c of got) {
          const top = curioSize(c).top;
          const hosts = hostsOf(surfaces, c);
          if (c.h > 0) expect(hosts.length, c.kind).toBeGreaterThan(0);
          for (const s of hosts) {
            expect(top, `${c.kind} on ${s.host}`).toBeLessThanOrEqual(s.clear);
            if (s.clear < OPEN_CLEAR) underClear++;
          }
          if (c.kind === "light-sword") swords++;
        }
      }
    expect(swords).toBeGreaterThan(0);
    expect(underClear).toBeGreaterThan(0);

    // The ceiling: a generated ceiling is at least 3.0 m, where no curio
    // top reaches `ceiling - CURIO_CEILING_GAP`, so the clause is tried on
    // a room lowered to 2.2 m. An upright lit sword on a desk end would
    // reach 0.78 + 1.22 = 2.0 m, over 2.2 - 0.3 = 1.9, so every sword
    // that lands there is the lying one, while the same rooms at their own
    // ceiling do stand upright swords.
    const workshop = generateRoom({
      ...CANNED_WORKSHOP,
      type: ARCHETYPE_TYPES.council,
    });
    let lying = 0;
    let uprightHigh = 0;
    for (let i = 0; i < 40; i++) {
      const high = reseed(workshop, "ceiling", i);
      const forced: CurioDraws = {
        ...curioDraws(high),
        gear: { take: true, roll: 0, kind: "light-sword" },
      };
      uprightHigh += placeCurios(high, forced).filter(
        (c) => c.kind === "light-sword" && c.variant > 0,
      ).length;
      const low = { ...high, ceiling: 2.2 };
      const got = placeCurios(low, forced);
      expectInvariants(low, got, `ceiling ${String(i)}`);
      for (const c of got) {
        expect(c.h + curioSize(c).top, c.kind).toBeLessThanOrEqual(
          2.2 - CURIO_CEILING_GAP,
        );
        if (c.kind === "light-sword") {
          expect(c.variant, `sword at h ${String(c.h)}`).toBe(0);
          lying++;
        }
      }
    }
    expect(uprightHigh).toBeGreaterThan(0);
    expect(lying).toBeGreaterThan(0);
  });

  it("leaves a slot empty where nothing fits, and never throws", () => {
    for (const [name, place] of Object.entries(DEGENERATE_PLACES)) {
      const b = base(generateRoom(place));
      let got: Curio[] = [];
      expect(() => (got = placeCurios(b, ALL_FORCED)), name).not.toThrow();
      expectInvariants(b, got, name);
    }
    const archive = base(
      generateRoom({ ...CANNED_WORKSHOP, type: ARCHETYPE_TYPES.archive }),
    );
    expect(
      placeCurios(archive, {
        retro: { take: true, roll: 0, kind: "beige-laptop" },
        gear: OFF,
        ball: { ...OFF, floor: false },
        under: OFF,
      }),
    ).toEqual([]);
    const bridge = base(generateRoom(CANNED_BRIDGE));
    const got = placeCurios(bridge, {
      ...ALL_FORCED,
      retro: { take: true, roll: 0.5, kind: "beige-laptop" },
    });
    expect(got.some((c) => c.kind === "beige-laptop")).toBe(false);
    const slots = new Set(got.map((c) => CURIO_CATALOGUE[c.kind].slot));
    for (const slot of ["gear", "ball"] as const)
      expect(slots.has(slot), slot).toBe(true);
    // The canned bridge draws no host with an under spot (a terminal has
    // none), so the under slot is exactly the "nothing fits" case this test
    // is named for.
    expect(hostSurfaces(bridge).some((s) => s.cls === "under")).toBe(false);
    expect(slots.has("under")).toBe(false);
    expectInvariants(bridge, got, "bridge");
  });

  it("changes no blocker and no reach", () => {
    for (const { name, room } of ROOMS) {
      const b = base(room);
      const curios = placeCurios(b, ALL_FORCED);
      const withCurios: RoomSpec = {
        ...b,
        curios,
        finish: room.finish,
        decals: [],
      };
      expect(blockersFor(withCurios), name).toEqual(
        blockersFor({ ...withCurios, curios: [] }),
      );
      const surfaces = hostSurfaces(b);
      for (const c of curios) {
        const hosts = hostsOf(surfaces, c).filter((s) => curioFits(b, c, s));
        if (c.h === 0 && hosts.length === 0) continue; // a floor ball
        expect(hosts.length, `${name} ${c.kind}`).toBeGreaterThan(0);
        expect(
          hosts.some((s) => {
            const foot = hostFootprint(room, s);
            return foot !== null && contains(foot, curioBox(c));
          }),
          `${name} ${c.kind}`,
        ).toBe(true);
      }
    }
  });

  it("rolls only over the kinds that fit (C6)", () => {
    const retroOnly = (roll: number): CurioDraws => ({
      retro: { take: true, roll },
      gear: OFF,
      ball: { ...OFF, floor: false },
      under: OFF,
    });
    const laptops = (rooms: readonly Made[], n: number) => {
      let placed = 0;
      let laptop = 0;
      // The laptop's expected count: its weight of 4 over the archetype's
      // whole retro pool, summed over the rooms that placed one, since
      // every retro kind fits these wide tops.
      let expected = 0;
      for (let i = 0; i < n; i++) {
        const made = rooms[i % rooms.length];
        if (made === undefined) throw new Error("rooms");
        const b = reseed(made.room, "fit", i);
        const got = placeCurios(b, retroOnly(curioDraws(b).retro.roll));
        placed += got.length;
        laptop += got.filter((c) => c.kind === "beige-laptop").length;
        expected += got.length * (4 / retroTotal(made.archetype));
      }
      return { placed, laptop, expected };
    };
    const wide = WORKSHOPS.filter(
      (m) => m.archetype === "council" || m.archetype === "lab",
    );
    const a = laptops(wide, 600);
    expect(a.placed).toBe(600);
    expect(
      within(a.laptop, a.placed, a.expected / a.placed),
      `laptops ${a.laptop}`,
    ).toBe(true);
    const archive = laptops(
      WORKSHOPS.filter((m) => m.archetype === "archive"),
      600,
    );
    expect(archive.placed).toBeGreaterThan(0);
    expect(archive.laptop).toBe(0);
  });

  it("the laptop lands now and then, and a ball about 1 room in 20", () => {
    const wide = WORKSHOPS.filter(
      (m) => m.archetype === "council" || m.archetype === "lab",
    );
    let laptops = 0;
    // `RETRO_SHARE * 4 / total(archetype)` per room drawn, summed, with
    // `total` the archetype's whole `RETRO_POOLS` weight (15 in a council
    // room, 16 in a lab), so a later weight change cannot leave it stale.
    let expected = 0;
    for (let i = 0; i < 600; i++) {
      const made = wide[i % wide.length];
      if (made === undefined) throw new Error("rooms");
      const got = placeCurios(reseed(made.room, "laptop", i));
      laptops += got.filter((c) => c.kind === "beige-laptop").length;
      expected += (RETRO_SHARE * 4) / retroTotal(made.archetype);
    }
    expect(within(laptops, 600, expected / 600), `laptops ${laptops}`).toBe(
      true,
    );
    let balls = 0;
    for (let i = 0; i < 1500; i++) {
      const made = WORKSHOPS[i % WORKSHOPS.length];
      if (made === undefined) throw new Error("rooms");
      const got = placeCurios(reseed(made.room, "ball", i));
      balls += got.filter(
        (c) => CURIO_CATALOGUE[c.kind].slot === "ball",
      ).length;
    }
    expect(within(balls, 1500, BALL_SHARE), `balls ${balls}`).toBe(true);
  });

  it("places an under curio in about 1 in 7 across all archetypes", () => {
    // The realized rate, counted on what `generateRoom` actually placed,
    // over 1000 rooms: the three canned places in turn, each permalink its
    // own (so its own room seed), with 0 to 5 made-up tags (so the machine
    // mix, and with it the workbench and the hydroponics trough, varies),
    // in all five archetypes. The spec asks for 1 room in 10; the rate is
    // `UNDER_SHARE` times the share of rooms with a visible under host,
    // which is about 0.99 in a council chamber (its round table and its
    // benches) and about 0.76 to 0.97 elsewhere (a workbench, a
    // hydroponics trough, a hero's under spot or a service trolley, which
    // a bridge, an engineering bay, an archive and a lab all draw but a
    // council chamber never does), so about 0.89 overall and 1 room in
    // about 11 in all. Two bands pin it: the host share within 0.80 to
    // 0.95 (losing the trolley alone drops it to about 0.52), and the
    // rooms that hold an under curio within 4 standard deviations of
    // `UNDER_SHARE` of the hosted rooms, so the share and the fit cannot
    // drift either.
    const n = 200;
    const rooms: Record<Archetype, { rooms: number; hosted: number }> = {
      bridge: { rooms: 0, hosted: 0 },
      council: { rooms: 0, hosted: 0 },
      engineering: { rooms: 0, hosted: 0 },
      archive: { rooms: 0, hosted: 0 },
      lab: { rooms: 0, hosted: 0 },
    };
    let hosted = 0;
    let placed = 0;
    for (let i = 0; i < n; i++) {
      const place = [CANNED_WORKSHOP, CANNED_BRIDGE, CANNED_HUB][i % 3];
      if (place === undefined) throw new Error("places");
      const tags = Array.from(
        { length: i % 6 },
        (_, j) => `under-${String(i)}-${String(j)}`,
      );
      for (const [archetype, type] of Object.entries(ARCHETYPE_TYPES)) {
        const room = generateRoom({
          ...place,
          permalink: `under-rate-${String(i)}-${archetype}`,
          tags,
          type,
        });
        const tally = rooms[archetype as Archetype];
        tally.rooms++;
        if (hostSurfaces(base(room)).some((s) => s.cls === "under")) {
          tally.hosted++;
          hosted++;
        }
        if (room.curios.some((c) => CURIO_CATALOGUE[c.kind].slot === "under"))
          placed++;
      }
    }
    const total = n * 5;
    expect(hosted / total, `hosted ${String(hosted)}`).toBeGreaterThanOrEqual(
      0.8,
    );
    expect(hosted / total, `hosted ${String(hosted)}`).toBeLessThanOrEqual(
      0.95,
    );
    expect(
      within(placed, hosted, UNDER_SHARE),
      `placed ${String(placed)} of ${String(hosted)} hosted`,
    ).toBe(true);
    expect(rooms.council.hosted / rooms.council.rooms).toBeGreaterThan(0.9);
    for (const [archetype, t] of Object.entries(rooms))
      expect(t.hosted, archetype).toBeGreaterThan(0);
  }, 30_000);

  it("puts a curio where it is told on a surface, and throws where it cannot stand (curioOn)", () => {
    const surfaces = hostSurfaces(base(generateRoom(CANNED_WORKSHOP)));
    const desk = surfaces.find((s) => s.cls === "desk");
    if (desk === undefined) throw new Error("surfaces");
    // The workshop has no under spot, so the "cannot stand" probe below
    // borrows the gallery's first one, its workbench's lower shelf.
    const under = hostSurfaces(galleryRoom()).find((s) => s.cls === "under");
    if (under === undefined) throw new Error("no under surface");
    const c = curioOn(desk, "pocket-console", 0, 0, 1, 7);
    expect(c.h).toBe(desk.h);
    expect(c.turn).toBe(desk.turn);
    expect(c.seed).toBe(7);
    expect(contains(desk.box, curioBox(c))).toBe(true);
    // u 0 hugs the low x edge by the margin, v 1 the high z edge.
    expect(curioBox(c).x0).toBeCloseTo(desk.box.x0 + 0.02, 2);
    expect(curioBox(c).z1).toBeCloseTo(desk.box.z1 - 0.02, 2);
    expect(() => curioOn(under, "pocket-console", 0, 0.5, 0.5, 1)).toThrow();
    expect(() => curioOn(desk, "beige-laptop", 0, 0.5, 0.5, 1)).toThrow();
    const shelf = hostSurfaces(galleryRoom()).find(
      (x) => x.cls === "shelf" && x.clear === OPEN_CLEAR,
    );
    if (shelf === undefined) throw new Error("no open shelf top");
    expect(() => curioOn(shelf, "light-sword", 1, 0.5, 0.5, 1)).toThrow();
    expect(curioOn(shelf, "light-sword", 0, 0.5, 0.5, 1).h).toBe(shelf.h);
  });

  it("stands an upright lit sword on no shelf class top", () => {
    // Default ceilings, archive rooms full of shelves and cabinets.
    let upright = 0;
    let lyingOnShelf = 0;
    for (const place of [CANNED_HUB, CANNED_WORKSHOP]) {
      const room = generateRoom({ ...place, type: ARCHETYPE_TYPES.archive });
      for (let i = 0; i < 200; i++) {
        const b = reseed(room, "sword", place.permalink, i);
        const got = placeCurios(b, {
          ...curioDraws(b),
          gear: { take: true, roll: 0, kind: "light-sword" },
        });
        const surfaces = hostSurfaces(b);
        for (const c of got) {
          if (c.kind !== "light-sword") continue;
          const shelf = hostsOf(surfaces, c).some((s) => s.cls === "shelf");
          if (c.variant === 0) {
            if (shelf) lyingOnShelf++;
            continue;
          }
          upright++;
          expect(shelf, `upright sword at h ${String(c.h)}`).toBe(false);
        }
      }
    }
    expect(upright).toBeGreaterThan(0);
    expect(lyingOnShelf).toBeGreaterThan(0);
  });

  it("never turns a front curio to the wall, and faces a fixed one out from its wall host (C10)", () => {
    const kinds = CURIO_KINDS.filter(
      (k) => CURIO_CATALOGUE[k].facing !== "any",
    );
    let onWall = 0;
    let onFree = 0;
    for (const kind of kinds) {
      const { facing } = CURIO_CATALOGUE[kind];
      for (const [i, { name, room }] of ROOMS.entries())
        for (let r = 0; r < 3; r++) {
          const b = r === 0 ? base(room) : reseed(room, "facing", i, r);
          const surfaces = hostSurfaces(b);
          for (const c of placeCurios(b, only(kind))) {
            const [s] = hostsOf(surfaces, c).filter((x) => curioFits(b, c, x));
            if (s === undefined) throw new Error(`${name} ${kind}: no host`);
            if (s.free) {
              onFree++;
              continue;
            }
            onWall++;
            const rel = (((c.turn - s.turn) % 4) + 4) % 4;
            if (facing === "front") expect(rel, `${name} ${kind}`).not.toBe(2);
            else expect(rel, `${name} ${kind}`).toBe(0);
          }
        }
    }
    expect(onWall).toBeGreaterThan(0);
    expect(onFree).toBeGreaterThan(0);
  });

  it("clusters the pink gadget only in a lab or an engineering room", () => {
    let cluster = 0;
    let alone = 0;
    for (const [i, m] of WORKSHOPS.entries())
      for (let r = 0; r < 10; r++) {
        const b = reseed(m.room, "gadget", i, r);
        for (const c of placeCurios(b, only("pink-gadget"))) {
          if (m.archetype === "lab" || m.archetype === "engineering") {
            if (c.variant === 1) cluster++;
            continue;
          }
          alone++;
          expect(c.variant, m.name).toBe(0);
        }
      }
    expect(alone).toBeGreaterThan(0);
    expect(cluster).toBeGreaterThan(0);
  });

  it("keeps a corner spot off a floor prop and off a wall prop (cornerSpots)", () => {
    // A room of the varied workshops whose south-west corner alone is
    // usable as generated (GAME_VERSION 6).
    const b = base(
      generateRoom({
        ...CANNED_WORKSHOP,
        permalink: "pipe-shop-10",
        type: ARCHETYPE_TYPES.council,
      }),
    );
    const spots = cornerSpots(b);
    expect(spots).toEqual([{ cx: 0, cy: 11, x: 0.06, y: 11.94 }]);
    const crate: Prop = {
      kind: "crate",
      variant: 0,
      anchor: "floor",
      x: 0.25,
      y: 11.8,
      turn: 0,
      seed: 1,
    };
    expect(cornerSpots({ ...b, props: [...b.props, crate] })).toEqual([]);
    const edge: WallSlot = { x: 0, y: 11, side: "w" };
    const grille: Prop = {
      kind: "vent-grille",
      variant: 0,
      anchor: "wall",
      ...wallAnchor(edge),
      seed: 1,
    };
    expect(cornerSpots({ ...b, props: [...b.props, grille] })).toEqual([]);
  });

  it("re-places the curios on the re-dressed room in the forced-hero seam", () => {
    let moved = 0;
    for (const type of Object.values(ARCHETYPE_TYPES))
      for (const kind of ["mess-table", "turret", "laser-desk"] as const) {
        const place = { ...CANNED_WORKSHOP, type };
        const { room } = roomWithForcedHero(place, kind);
        const b = base(room);
        // Every curio stands on a surface of the re-dressed room that it
        // fits, and none clashes (`expectInvariants`).
        expectInvariants(b, room.curios, `${type} ${kind}`);
        if (
          JSON.stringify(room.curios) !==
          JSON.stringify(generateRoom(place).curios)
        )
          moved++;
      }
    // The seam matters: some forced hero moves a curio's host.
    expect(moved).toBeGreaterThan(0);
  });

  it("draws the slots in their fixed order (a pin of curioDraws)", () => {
    expect(curioDraws(base(generateRoom(CANNED_WORKSHOP)))).toEqual({
      retro: { take: false, roll: 0.966120423283428 },
      gear: { take: true, roll: 0.39623255911283195 },
      ball: { take: false, roll: 0.5641565755940974, floor: true },
      under: { take: false, roll: 0.3609783509746194 },
      // The three 2.6d slots, appended after every old value (2.6d C5).
      tech: { take: true, roll: 0.3696679773274809 },
      radar: { take: false, paired: true, roll: 0.3338247404899448 },
      capsule: { take: true, paired: true, roll: 0.17299320246092975 },
      // The two 0.25.1 slots, appended after every older value.
      desk: { take: true, roll: 0.2526365246158093 },
      snack: { take: false, roll: 0.40522888000123203 },
      // The three later 0.25.1 slots, after the desk and snack values.
      figure: { take: false, roll: 0.5161295467987657 },
      paper: { take: true, roll: 0.30861011845991015 },
      radio: { take: false, roll: 0.06392289488576353 },
      // The two 0.43.0 slots, after every older value.
      vault: { take: false, roll: 0.11378853721544147 },
      cup: { take: false, roll: 0.11260658176615834 },
    });
    expect(curioDraws(base(generateRoom(CANNED_BRIDGE)))).toEqual({
      retro: { take: true, roll: 0.8020257621537894 },
      gear: { take: false, roll: 0.36489421920850873 },
      ball: { take: false, roll: 0.2105902093462646, floor: false },
      under: { take: false, roll: 0.6037010557483882 },
      // The three 2.6d slots, appended after every old value (2.6d C5).
      tech: { take: true, roll: 0.316853579133749 },
      radar: { take: false, paired: false, roll: 0.0028041552286595106 },
      capsule: { take: false, paired: false, roll: 0.03335039643570781 },
      // The two 0.25.1 slots, appended after every older value.
      desk: { take: false, roll: 0.21386564290151 },
      snack: { take: true, roll: 0.8613441637717187 },
      // The three later 0.25.1 slots, after the desk and snack values.
      figure: { take: false, roll: 0.6775785135105252 },
      paper: { take: false, roll: 0.015367873013019562 },
      radio: { take: true, roll: 0.4121427705977112 },
      // The two 0.43.0 slots, after every older value.
      vault: { take: false, roll: 0.8663133757654577 },
      cup: { take: false, roll: 0.4265533769503236 },
    });
  });

  it("pins one surfaced hero and its curios exactly (C11)", () => {
    const place = { ...CANNED_WORKSHOP, type: ARCHETYPE_TYPES.council };
    const built = generateRoom(place);
    expect(built.archetype).toBe("council");
    const pool = HERO_POOLS.council;
    const at = pool.findIndex(([k]) => k === "mess-table");
    const entry = pool[at];
    if (entry === undefined)
      throw new Error("the council pools the mess table");
    const before = pool.slice(0, at).reduce((sum, [, w]) => sum + w, 0);
    const total = pool.reduce((sum, [, w]) => sum + w, 0);
    const picks = Array.from({ length: heroCap(built.hall) }, () => ({
      take: false,
      roll: 0,
    }));
    picks[0] = { take: true, roll: (before + entry[1] / 2) / total };
    const draws: HeroDraws = { slab: false, turret: false, picks };
    const heroes = placeHeroes(built, draws, dressingSites(built));
    expect(heroes.map((h) => h.kind)).toEqual(["mess-table"]);
    const withHeroes = { ...base(built), heroes };
    const dressed: CurioBase = { ...withHeroes, props: dressRoom(withHeroes) };
    const forced: CurioDraws = {
      retro: { take: true, roll: 0, kind: "beige-laptop" },
      gear: { take: true, roll: 0, kind: "light-sword" },
      ball: { take: true, roll: 0, floor: false, kind: "star-ball" },
      under: { take: true, roll: 0, kind: "trap-box" },
    };
    const got = placeCurios(dressed, forced);
    expect(got).toEqual(PINNED);
    expectInvariants(dressed, got, "pinned");
    const { room } = roomWithForcedHero(place, "mess-table");
    expect(placeCurios(base(room), forced)).toEqual(PINNED);
  });

  it("pins a curio on a hero top exactly (C11)", () => {
    // The engineering workshop with the mess table forced in, through the
    // dev seam: the laptop's first fitting candidate is the table's top.
    const { room, placed } = roomWithForcedHero(CANNED_WORKSHOP, "mess-table");
    expect(placed).toBe("mess-table");
    const b = base(room);
    const got = placeCurios(b, {
      retro: { take: true, roll: 0, kind: "beige-laptop" },
      gear: { take: true, roll: 0, kind: "light-sword" },
      ball: { take: true, roll: 0, floor: false, kind: "star-ball" },
      under: { take: true, roll: 0, kind: "trap-box" },
    });
    expect(got).toEqual(PINNED_ON_HERO);
    expectInvariants(b, got, "on hero");
    const laptop = got.find((c) => c.kind === "beige-laptop");
    if (laptop === undefined) throw new Error("no laptop");
    const hosts = hostsOf(hostSurfaces(b), laptop).filter((s) =>
      curioFits(b, laptop, s),
    );
    expect(hosts.map((s) => s.host)).toEqual(["hero:mess-table"]);
  });
});

describe("the 2.6d curios (2.6d C3 to C9)", () => {
  const HUB_ROOMS = matrix(CANNED_HUB);

  it("makes a room's curio draws from its seed alone (2.6f C6)", () => {
    // Mutation caught: curioDrawsOf reading another stream or order. Every
    // room's own seed depends only on its domain and permalink (never its
    // archetype or condition), so a room's own `room.seed` would repeat
    // across ROOMS' matrix of archetypes and conditions; `reseed` mints a
    // fresh seed per sample instead, the way the hero test's `reseeded`
    // does, to exercise many distinct seeds across every archetype, the
    // bridge and the hub.
    const seeds = new Set<number>();
    let n = 0;
    for (const made of ROOMS)
      for (let i = 0; i < 5; i++) {
        const b = reseed(made.room, "draws-f", made.name, i);
        seeds.add(b.seed);
        n++;
        expect(curioDraws(b)).toEqual(curioDrawsOf(b.seed));
      }
    expect(n).toBeGreaterThan(0);
    expect(seeds.size).toBeGreaterThan(100);
  });

  it("lists a room's raw curios slot by slot from the whole pools (2.6f C6)", () => {
    // Mutation caught: the fit filter applied (it needs the room), a
    // paired slot taken without its partner, or an archetype-bound slot
    // kept for an unknown archetype.
    // The kinds only an archetype's own pool gives: no slot outside the
    // retro, gear, tech, figure, paper, radio and vault slots holds one.
    const bound = new Set<CurioKind>(
      [
        ...Object.values(RETRO_POOLS),
        ...Object.values(GEAR_POOLS),
        ...Object.values(TECH_POOLS),
        ...Object.values(FIGURE_POOLS),
        ...Object.values(PAPER_POOLS),
        ...Object.values(RADIO_POOLS),
        ...Object.values(VAULT_POOLS),
      ]
        .flat()
        .map(([k]) => k),
    );
    expect(bound.size).toBeGreaterThan(10);
    let placed = 0;
    let inRaw = 0;
    let unknownSeen = 0;
    for (const made of ROOMS)
      for (let i = 0; i < 10; i++) {
        const b = reseed(made.room, "raw-f", made.name, i);
        const raw = rawCurios(curioDraws(b), made.archetype);
        const got = placeCurios(b);
        placed += got.length;
        inRaw += got.filter((c) => raw.includes(c.kind)).length;
        for (const k of rawCurios(curioDraws(b), null)) {
          unknownSeen++;
          expect(bound.has(k), k).toBe(false);
        }
      }
    expect(unknownSeen).toBeGreaterThan(0);
    expect(placed).toBeGreaterThan(100);
    // The planner measured 81 percent.
    expect(inRaw / placed).toBeGreaterThan(0.7);
  }, 30_000);

  it("skips a neighbour's curio only on a collision, and drops a one-kind slot for a lower neighbour (2.6f C7, C8)", () => {
    // Mutation caught: every pick moved when a neighbour's kind is merely
    // among the fitting kinds, the skip ignored, the solo rule reading
    // `curios` instead of `curiosBelow`, or a forced draw reading `near`.
    const near = (all: CurioKind[], below: CurioKind[] = []): Near => ({
      ...NO_NEAR,
      curios: new Set(all),
      curiosBelow: new Set(below),
    });
    const poolOfKind = (kind: CurioKind, a: Archetype) =>
      ({
        retro: RETRO_POOLS[a],
        gear: GEAR_POOLS[a],
        ball: BALL_POOL,
        under: UNDER_POOL,
        tech: TECH_POOLS[a],
        radar: RADAR_POOL,
        capsule: CAPSULE_POOL,
        desk: DESK_POOL,
        snack: SNACK_POOL,
        figure: FIGURE_POOLS[a],
        paper: PAPER_POOLS[a],
        radio: RADIO_POOLS[a],
        vault: VAULT_POOLS[a],
        cup: CUP_POOL,
      })[CURIO_CATALOGUE[kind].slot];
    let untouched = 0;
    let moved = 0;
    let radars = 0;
    for (const made of ROOMS)
      for (let i = 0; i < 10; i++) {
        const b = reseed(made.room, "skip-f", made.name, i);
        const plain = placeCurios(b);
        const kinds = plain.map((c) => c.kind);
        // A neighbour's kind the room did not place changes nothing.
        const absent = CURIO_KINDS.find((k) => !kinds.includes(k));
        if (absent !== undefined) {
          expect(placeCurios(b, curioDraws(b), near([absent]))).toEqual(plain);
          untouched++;
        }
        for (const c of plain) {
          const pool = poolOfKind(c.kind, made.archetype);
          if (pool.length < 2) continue;
          const got = placeCurios(b, curioDraws(b), near([c.kind])).map(
            (x) => x.kind,
          );
          if (got.includes(c.kind)) {
            // A repeat only when no other kind of its slot fits here,
            // beside the curios the earlier slots place: the room's own
            // draws with only this slot forced to the other kind.
            const slot = CURIO_CATALOGUE[c.kind].slot;
            for (const [k] of pool)
              if (k !== c.kind) {
                const forced = {
                  ...curioDraws(b),
                  [slot]: {
                    ...curioDraws(b)[slot],
                    take: true,
                    roll: 0,
                    kind: k,
                  },
                };
                expect(
                  placeCurios(b, forced).map((x) => x.kind),
                  `${made.name} ${k}`,
                ).not.toContain(k);
              }
          } else moved++;
        }
        if (kinds.includes("treasure-radar")) {
          radars++;
          expect(
            placeCurios(b, curioDraws(b), near([], ["treasure-radar"])).map(
              (x) => x.kind,
            ),
          ).not.toContain("treasure-radar");
          // Not below: the one-kind pool has nothing else, so the radar stays.
          expect(
            placeCurios(b, curioDraws(b), near(["treasure-radar"])).map(
              (x) => x.kind,
            ),
          ).toContain("treasure-radar");
          // A forced draw never reads its neighbours (2.6f C9): the radar
          // forced alone lands even beside a lower neighbour's.
          expect(
            placeCurios(
              b,
              only("treasure-radar"),
              near(["treasure-radar"], ["treasure-radar"]),
            ).map((x) => x.kind),
          ).toEqual(["treasure-radar"]);
        }
      }
    expect(untouched).toBeGreaterThan(50);
    expect(moved).toBeGreaterThan(20);
    expect(radars).toBeGreaterThan(0);
  }, 30_000);

  it("names exactly one hovering curio and its lift (2.6d C4)", () => {
    // Mutation caught: a second floater added without a conscious change,
    // or the drone's lift dropped.
    expect(CURIO_LIFT).toEqual({ "hover-drone": 0.35 });
    for (const kind of CURIO_KINDS) {
      expect(curioLift(kind), kind).toBe(kind === "hover-drone" ? 0.35 : 0);
      for (const s of CURIO_CATALOGUE[kind].sizes)
        expect(s.top, kind).toBeGreaterThan(curioLift(kind));
    }
  });

  it("fits the drone on a terminal's desk end (2.6d C3, Review Focus 2)", () => {
    // Mutation caught: the drone's box widened to the spec's 0.2 m, which
    // no terminal end holds.
    const [end] = FIXTURE_SURFACES.terminal;
    const [drone] = CURIO_CATALOGUE["hover-drone"].sizes;
    if (end === undefined || drone === undefined) throw new Error("tables");
    expect(end.a1 - end.a0 - 2 * CURIO_MARGIN).toBeGreaterThanOrEqual(
      Math.max(drone.width, drone.depth) - 1e-9,
    );
  });

  it("keeps the two computers in the one retro slot, never both in a room (2.6d C6, Review Focus 1)", () => {
    // Mutation caught: either computer moved to another slot, or dropped
    // from an archetype's retro pool.
    const both = ["breadbin-computer", "slim-computer"] as const;
    for (const kind of both) {
      expect(CURIO_CATALOGUE[kind].slot, kind).toBe("retro");
      for (const [a, pool] of Object.entries(RETRO_POOLS))
        expect(
          pool.some(([k]) => k === kind),
          `${a} ${kind}`,
        ).toBe(true);
    }
    const seen = { "breadbin-computer": 0, "slim-computer": 0 };
    for (let i = 0; i < 3000; i++) {
      const made = HUB_ROOMS[i % HUB_ROOMS.length];
      if (made === undefined) throw new Error("rooms");
      const got = placeCurios(reseed(made.room, "computers", i));
      const here = got.filter(
        (c) => c.kind === "breadbin-computer" || c.kind === "slim-computer",
      );
      expect(here.length, `${made.name} ${String(i)}`).toBeLessThanOrEqual(1);
      for (const c of here) seen[c.kind as (typeof both)[number]]++;
    }
    expect(seen["breadbin-computer"]).toBeGreaterThan(0);
    expect(seen["slim-computer"]).toBeGreaterThan(0);
    for (const kind of both) {
      const hub = base(generateRoom(CANNED_HUB));
      expect(
        placeCurios(hub, only(kind)).map((c) => c.kind),
        kind,
      ).toEqual([kind]);
      const bridge = base(generateRoom(CANNED_BRIDGE));
      expect(() => placeCurios(bridge, only(kind)), kind).not.toThrow();
      expect(placeCurios(bridge, only(kind)), kind).toEqual([]);
    }
  });

  it("stands the space bricks in the retro slot, a little more often in lab and bridge rooms (2.6d C6)", () => {
    // Mutation caught: the bricks put in another slot, or their lab and
    // bridge weight left at 1.
    expect(CURIO_CATALOGUE["space-bricks"].slot).toBe("retro");
    const weight = (a: Archetype) =>
      RETRO_POOLS[a].find(([k]) => k === "space-bricks")?.[1] ?? 0;
    expect(weight("lab")).toBeGreaterThan(weight("council"));
    expect(weight("bridge")).toBeGreaterThan(weight("engineering"));
  });

  it("stands the soot puffs only on the floor under a host (2.6d C7)", () => {
    // Mutation caught: `floorOnly` ignored, so the puffs ride a trolley
    // deck or a workbench's lower shelf.
    let placed = 0;
    for (const { name, room } of ROOMS) {
      for (const c of placeCurios(base(room), only("soot-puffs"))) {
        expect(c.h, name).toBe(0);
        placed++;
      }
    }
    expect(placed).toBeGreaterThan(0);
    // The workshop's only under hosts are its trolleys' decks.
    expect(
      placeCurios(base(generateRoom(CANNED_WORKSHOP)), only("soot-puffs")),
    ).toEqual([]);
  });

  it("holds a hand-built soot puff to the floor in curioFits too (2.6d C7)", () => {
    // Mutation caught: the `floorOnly` clause dropped from `curioFits`, so
    // a hand-built room could stand the puffs on a trolley deck.
    const surfaces = hostSurfaces(galleryRoom());
    const deck = surfaces.find((s) => s.host === "prop:trolley");
    const floor = surfaces.find((s) => s.cls === "under" && s.h === 0);
    if (deck === undefined || floor === undefined)
      throw new Error("the gallery has a trolley and a floor-level under spot");
    expect(deck.h).toBeGreaterThan(0);
    const onDeck = curioOn(deck, "soot-puffs", 0, 0.5, 0.5, 1);
    expect(curioFits(galleryRoom(), onDeck, deck)).toBe(false);
    const onFloor = curioOn(floor, "soot-puffs", 0, 0.5, 0.5, 1);
    expect(curioFits(galleryRoom(), onFloor, floor)).toBe(true);
  });

  it("pins the 2.6d pools and shares as C9 states them", () => {
    // Mutation caught: any C9 weight or share drifting, which the share
    // sweeps (measured against the constants themselves) cannot see.
    const tails = Object.fromEntries(
      Object.entries(RETRO_POOLS).map(([a, pool]) => [a, pool.slice(-3)]),
    );
    expect(tails).toEqual({
      bridge: [
        ["breadbin-computer", 2],
        ["slim-computer", 2],
        ["space-bricks", 2],
      ],
      council: [
        ["breadbin-computer", 1],
        ["slim-computer", 1],
        ["space-bricks", 1],
      ],
      engineering: [
        ["breadbin-computer", 1],
        ["slim-computer", 1],
        ["space-bricks", 1],
      ],
      archive: [
        ["breadbin-computer", 2],
        ["slim-computer", 2],
        ["space-bricks", 1],
      ],
      lab: [
        ["breadbin-computer", 1],
        ["slim-computer", 1],
        ["space-bricks", 2],
      ],
    });
    expect(TECH_POOLS).toEqual({
      bridge: [["hover-drone", 1]],
      council: [["hover-drone", 1]],
      engineering: [
        ["reactor-case", 2],
        ["hover-drone", 1],
      ],
      archive: [["hover-drone", 1]],
      lab: [
        ["reactor-case", 2],
        ["hover-drone", 1],
      ],
    });
    expect(UNDER_POOL).toEqual([
      ["trap-box", 1],
      ["fuel-case", 1],
      ["soot-puffs", 1],
    ]);
    expect(TECH_SHARE).toBe(1 / 4);
    expect(RADAR_SHARE).toBe(1 / 10);
    expect(RADAR_BESIDE_BALL).toBe(1 / 2);
    expect(CAPSULE_SHARE).toBe(1 / 10);
    expect(CAPSULE_BESIDE).toBe(1 / 3);
  });

  it("takes the curios half as often again (2.6f C4)", () => {
    // Measured by the planner: 3516 curios in 4000 rooms (0.879) at the
    // 2.6f shares, 2321 (0.580) at the old ones. Measured again in 0.25.1:
    // 5656 (1.414) at the 0.25.1 shares, about 1.6x the 2.6f ones. Mutation caught: any
    // share left at its old value moves the count by 120 or more, and
    // the pins below catch each alone.
    expect([
      RETRO_SHARE,
      GEAR_SHARE,
      BALL_SHARE,
      UNDER_SHARE,
      TECH_SHARE,
      RADAR_SHARE,
      CAPSULE_SHARE,
    ]).toEqual([2 / 5, 3 / 10, 1 / 12, 1 / 4, 1 / 4, 1 / 10, 1 / 10]);
    expect([RADAR_BESIDE_BALL, CAPSULE_BESIDE, BALL_FLOOR]).toEqual([
      1 / 2,
      1 / 3,
      1 / 4,
    ]);
    const rooms = [...WORKSHOPS, ...matrix(CANNED_BRIDGE)];
    expect(rooms.length).toBeGreaterThan(0);
    let n = 0;
    let curios = 0;
    for (const made of rooms)
      for (let i = 0; i < 100; i++) {
        n++;
        // The 2.6f kinds alone: the 0.25.1 slots come after them and
        // have rates of their own.
        curios += placeCurios(reseed(made.room, "rate-f", made.name, i)).filter(
          (c) => !NEW_KINDS.has(c.kind),
        ).length;
      }
    const perRoom = curios / n;
    console.info(
      `2.6f curios per room: ${perRoom.toFixed(3)} over ${String(n)}`,
    );
    expect(perRoom).toBeGreaterThanOrEqual(1.36);
    expect(perRoom).toBeLessThanOrEqual(1.46);
  }, 30_000);

  it("hovers the drone over a terminal's desk end first, where the room has one (2.6d C8, Review Focus 2)", () => {
    // Mutation caught: the terminal preference dropped, so a lab bench's
    // end wins by seed in some room.
    let rooms = 0;
    for (const { name, room } of WORKSHOPS) {
      const b = base(room);
      const [d] = placeCurios(b, only("hover-drone"));
      if (d === undefined) throw new Error(`${name}: no drone`);
      expect(hostsOf(hostSurfaces(b), d)[0]?.host, name).toBe("terminal");
      expect(d.h, name).toBe(FIXTURE_SURFACES.terminal[0]?.h);
      rooms++;
    }
    expect(rooms).toBeGreaterThan(0);
  });

  it("takes the radar beside a star ball and the capsule case beside either, at their paired chance (2.6d C5)", () => {
    // Mutation caught: the pairing read from the wrong slot, or the
    // paired chance ignored.
    const hub = base(generateRoom(CANNED_HUB));
    const draws = (ball: CurioKind | null, radar: boolean): CurioDraws => ({
      retro: OFF,
      gear: OFF,
      ball:
        ball === null
          ? { ...OFF, floor: false }
          : { take: true, roll: 0, kind: ball, floor: false },
      under: OFF,
      tech: OFF,
      radar: { take: radar, paired: true, roll: 0 },
      capsule: { take: false, paired: true, roll: 0 },
    });
    const kinds = (d: CurioDraws) =>
      placeCurios(hub, d)
        .map((c) => c.kind)
        .sort();
    expect(kinds(draws("star-ball", false))).toEqual([
      "capsule-case",
      "star-ball",
      "treasure-radar",
    ]);
    expect(kinds(draws("catch-ball", false))).toEqual(["catch-ball"]);
    expect(kinds(draws(null, false))).toEqual([]);
    expect(kinds(draws(null, true))).toEqual([
      "capsule-case",
      "treasure-radar",
    ]);
  });

  it("draws the new slots at their shares (2.6d C9)", () => {
    // Mutation caught: a paired slot's `take` compared against its paired
    // chance instead of its share, or `paired` against the share.
    const room = generateRoom(CANNED_WORKSHOP);
    const n = 5000;
    const c = {
      tech: 0,
      radar: 0,
      radarPaired: 0,
      capsule: 0,
      capsulePaired: 0,
    };
    for (let i = 0; i < n; i++) {
      const d = curioDraws(reseed(room, "draws-d", i));
      if (d.tech?.take) c.tech++;
      if (d.radar?.take) c.radar++;
      if (d.radar?.paired) c.radarPaired++;
      if (d.capsule?.take) c.capsule++;
      if (d.capsule?.paired) c.capsulePaired++;
    }
    expect(within(c.tech, n, TECH_SHARE), `tech ${c.tech}`).toBe(true);
    expect(within(c.radar, n, RADAR_SHARE), `radar ${c.radar}`).toBe(true);
    expect(
      within(c.radarPaired, n, RADAR_BESIDE_BALL),
      `paired ${c.radarPaired}`,
    ).toBe(true);
    expect(within(c.capsule, n, CAPSULE_SHARE), `capsule ${c.capsule}`).toBe(
      true,
    );
    expect(
      within(c.capsulePaired, n, CAPSULE_BESIDE),
      `paired ${c.capsulePaired}`,
    ).toBe(true);
  });

  it("places every new kind with a host in the hub and keeps every invariant with every slot forced", () => {
    // Mutation caught: a new kind that finds no candidate in the hub (its
    // classes emptied), or a new slot placing a curio that clashes with
    // or stands off its surface.
    const ALL: CurioDraws = {
      ...ALL_FORCED,
      tech: { take: true, roll: 0.5 },
      radar: { take: true, paired: true, roll: 0.5 },
      capsule: { take: true, paired: true, roll: 0.5 },
    };
    const landed = new Set<CurioSlot>();
    for (const { name, room } of ROOMS) {
      const got = placeCurios(base(room), ALL);
      for (const c of got) landed.add(CURIO_CATALOGUE[c.kind].slot);
      expectInvariants(base(room), got, name);
    }
    // Every slot lands somewhere, so each one is clash-checked against the
    // others at least once.
    expect([...landed].sort()).toEqual(
      [
        "retro",
        "gear",
        "ball",
        "under",
        "tech",
        "radar",
        "capsule",
        "desk",
        "snack",
        "figure",
        "paper",
        "radio",
      ].sort(),
    );
    // The report sheets (0.25.1) stand on desk, bench and table tops at
    // least 0.256 m wide. The hub's desks are its terminals' 0.22 m ends,
    // too narrow, so there they land on a bench; they are also held to
    // land in the council workshop, whose round table has four such
    // places.
    for (const kind of CURIO_KINDS.slice(CURIO_KINDS.indexOf("treasure-radar")))
      expect(
        placeCurios(base(generateRoom(CANNED_HUB)), only(kind)).length,
        kind,
      ).toBe(1);
    expect(
      placeCurios(
        base(
          generateRoom({ ...CANNED_WORKSHOP, type: ARCHETYPE_TYPES.council }),
        ),
        only("report-sheets"),
      ).map((c) => c.kind),
    ).toEqual(["report-sheets"]);
  });

  it("logs each new kind's realized rate over 1000 hubs and 1000 workshops", () => {
    // Mutation caught: any of the eight new kinds' pool emptied (the
    // radar's, or a natural-draw kind like the soot puffs' or the
    // reactor's, which no forced-landing test covers), so it never lands.
    const counts = new Map<string, number>();
    const pool = [...HUB_ROOMS, ...WORKSHOPS];
    for (let i = 0; i < 2000; i++) {
      const made = pool[i % pool.length];
      if (made === undefined) throw new Error("rooms");
      for (const c of placeCurios(reseed(made.room, "rate-d", i)))
        counts.set(c.kind, (counts.get(c.kind) ?? 0) + 1);
    }
    const newKinds = CURIO_KINDS.slice(CURIO_KINDS.indexOf("treasure-radar"));
    const line = newKinds
      .map((k) => `${k} ${String(counts.get(k) ?? 0)}`)
      .join(", ");
    console.info(`2.6d curios per 2000 rooms: ${line}`);
    for (const k of newKinds) expect(counts.get(k) ?? 0, k).toBeGreaterThan(0);
  });
});

describe("the 0.25.1 curios: the floppy, the 5.25 inch disk, the ticket and the pizza box", () => {
  /** About 2000 rooms: every canned room in every archetype and condition, reseeded. */
  const SWEEP = Array.from({ length: Math.ceil(2000 / ROOMS.length) }, (_, i) =>
    ROOMS.map((made) => reseed(made.room, "office", made.name, i)),
  ).flat();
  /** The kinds of the catalogue before 0.25.1. */
  const OLD = new Set<CurioKind>(CURIO_KINDS.filter((k) => !NEW_KINDS.has(k)));
  /** The desk slot's kinds. */
  const DESK_KINDS = ["floppy-disk", "disk-525", "lottery-ticket"] as const;

  it("draws the desk slot from the floppy, the 5.25 inch disk and the ticket, 3 to 2 to 2", () => {
    // Mutation caught: the 5.25 inch disk left out of the pool, a weight
    // changed, or the pool reordered (order is part of the seeded result).
    expect(DESK_POOL).toEqual([
      ["floppy-disk", 3],
      ["disk-525", 2],
      ["lottery-ticket", 2],
    ]);
    expect(
      CURIO_KINDS.filter((k) => CURIO_CATALOGUE[k].slot === "desk"),
    ).toEqual(["floppy-disk", "lottery-ticket", "disk-525"]);
  });

  it("catalogues the 5.25 inch disk flat on the desks and the floppy's two labels at one size", () => {
    // Mutation caught: the disk's size or classes off the brief, the
    // second label given a size of its own.
    expect(CURIO_CATALOGUE["disk-525"]).toEqual({
      slot: "desk",
      variants: 1,
      facing: "front",
      classes: ["desk", "bench", "table"],
      sizes: [{ width: 0.133, depth: 0.133, top: 0.003 }],
    });
    const floppy = CURIO_CATALOGUE["floppy-disk"];
    expect(floppy.variants).toBe(2);
    expect(floppy.sizes).toHaveLength(2);
    expect(floppy.sizes[1]).toEqual(floppy.sizes[0]);
  });

  it("splits the floppy's draws evenly between its two labels", () => {
    // Mutation caught: the second label never drawn, or the variant pick
    // weighted.
    const counts = [0, 0];
    for (const b of SWEEP)
      for (const c of placeCurios(b, only("floppy-disk")))
        if (c.kind === "floppy-disk")
          counts[c.variant] = (counts[c.variant] ?? 0) + 1;
    const [v0 = 0, v1 = 0] = counts;
    expect(v0 + v1).toBeGreaterThan(1000);
    const share = v1 / (v0 + v1);
    expect(share, `v1 ${String(share)}`).toBeGreaterThanOrEqual(0.45);
    expect(share, `v1 ${String(share)}`).toBeLessThanOrEqual(0.55);
  }, 60_000);

  it("keeps the version the goldens were written at, and the old draws in order (0.25.1)", () => {
    // Mutation caught: a new draw inserted before the capsule's, which
    // moves every older slot's roll; the version left at 5 while the
    // goldens move.
    expect(GAME_VERSION).toBe(6);
    const seeds = Array.from({ length: 200 }, (_, i) => seedFor("draws", i));
    expect(seeds.length).toBeGreaterThan(0);
    for (const s of seeds) {
      const d = curioDrawsOf(s);
      const rng = createRng(seedFor(s, "curio", "draw"));
      // Replay the pre-0.25.1 stream: 2 + 2 + 3 + 2 + 2 + 2 + 2 values.
      for (let i = 0; i < 15; i++) rng.next();
      expect(d.desk).toEqual({
        take: rng.next() < DESK_SHARE,
        roll: rng.next(),
      });
      expect(d.snack).toEqual({
        take: rng.next() < SNACK_SHARE,
        roll: rng.next(),
      });
    }
  });

  it("gives the crates' lids to the pizza box alone, one lid per crate variant", () => {
    // Mutation caught: a crate variant without its lid, a second surface
    // on one, or an older kind standing on a crate (which would move its
    // candidates).
    expect(PROP_SURFACES.crate).toHaveLength(PROP_CATALOGUE.crate.variants);
    for (const specs of PROP_SURFACES.crate) {
      expect(specs).toHaveLength(1);
      for (const spec of specs) expect(spec.cls).toBe("crate");
    }
    const onCrate = CURIO_KINDS.filter((k) =>
      CURIO_CATALOGUE[k].classes.includes("crate"),
    );
    expect(onCrate).toEqual(["pizza-box"]);
  });

  it("places the new curios at their rates over 2000 rooms", () => {
    // Mutation caught: a share off by a factor.
    let deskRooms = 0;
    let deskGot = 0;
    let snackRooms = 0;
    let snackGot = 0;
    for (const b of SWEEP) {
      const kinds = placeCurios(b).map((c) => c.kind);
      const deskFits = DESK_KINDS.some(
        (k) => placeCurios(b, only(k)).length > 0,
      );
      if (deskFits) {
        deskRooms++;
        if (DESK_KINDS.some((k) => kinds.includes(k))) deskGot++;
      }
      if (placeCurios(b, only("pizza-box")).length > 0) {
        snackRooms++;
        if (kinds.includes("pizza-box")) snackGot++;
      }
    }
    expect(deskRooms).toBeGreaterThan(1000);
    expect(snackRooms).toBeGreaterThan(1000);
    const desk = deskGot / deskRooms;
    const snack = snackGot / snackRooms;
    expect(desk, `desk ${String(desk)}`).toBeGreaterThanOrEqual(0.37);
    expect(desk, `desk ${String(desk)}`).toBeLessThanOrEqual(0.43);
    expect(snack, `snack ${String(snack)}`).toBeGreaterThanOrEqual(0.175);
    expect(snack, `snack ${String(snack)}`).toBeLessThanOrEqual(0.225);
  }, 60_000);

  it("stands the pizza box on a crate only closed or stacked", () => {
    // Mutation caught: `variantClasses` ignored, so the open box with its
    // lid up stands on a crate.
    let onCrates = 0;
    let open = 0;
    for (const b of SWEEP) {
      const surfaces = hostSurfaces(b);
      for (const draws of [curioDraws(b), only("pizza-box")])
        for (const c of placeCurios(b, draws)) {
          if (c.kind !== "pizza-box") continue;
          if (c.variant === 3) open++;
          const hosts = hostsOf(surfaces, c).filter((s) => curioFits(b, c, s));
          if (!hosts.some((s) => s.cls === "crate")) continue;
          onCrates++;
          expect(c.variant).toBeLessThanOrEqual(2);
        }
    }
    expect(onCrates).toBeGreaterThan(0);
    expect(open).toBeGreaterThan(0);
  }, 60_000);

  it("never moves an old curio for a new one", () => {
    // Mutation caught: the new slots placed before the old ones.
    let compared = 0;
    let withNew = 0;
    for (const b of SWEEP.slice(0, 500)) {
      const draws = curioDraws(b);
      const old: CurioDraws = { ...draws };
      delete old.desk;
      delete old.snack;
      delete old.figure;
      delete old.paper;
      delete old.radio;
      delete old.vault;
      delete old.cup;
      const got = placeCurios(b, draws);
      if (got.some((c) => !OLD.has(c.kind))) withNew++;
      expect(got.filter((c) => OLD.has(c.kind))).toEqual(placeCurios(b, old));
      compared++;
    }
    expect(compared).toBe(500);
    expect(withNew).toBeGreaterThan(50);
  }, 60_000);
});

describe("the 0.25.1 curios: the penguin figurine, the report sheets and the radio set", () => {
  /** About 3000 rooms: every canned room in every archetype and condition, reseeded. */
  const SWEEP = Array.from({ length: Math.ceil(3000 / ROOMS.length) }, (_, i) =>
    ROOMS.map((made) => ({
      archetype: made.archetype,
      room: reseed(made.room, "figures", made.name, i),
    })),
  ).flat();
  const THREE = ["penguin-figure", "report-sheets", "radio-set"] as const;

  it("catalogues the three as the brief and the research give them", () => {
    // Mutation caught: a size, a class, a facing or the terminal
    // preference off the brief, or the penguin's width off the research.
    expect(CURIO_CATALOGUE["penguin-figure"]).toEqual({
      slot: "figure",
      variants: 1,
      facing: "front",
      prefers: "terminal",
      classes: ["desk", "bench", "table", "shelf"],
      sizes: [{ width: 0.17, depth: 0.12, top: 0.2 }],
    });
    expect(CURIO_CATALOGUE["report-sheets"]).toEqual({
      slot: "paper",
      variants: 3,
      facing: "front",
      classes: ["desk", "bench", "table"],
      sizes: [
        { width: 0.216, depth: 0.279, top: 0.002 },
        { width: 0.23, depth: 0.29, top: 0.03 },
        { width: 0.24, depth: 0.3, top: 0.08 },
      ],
    });
    expect(CURIO_CATALOGUE["radio-set"]).toEqual({
      slot: "radio",
      variants: 2,
      facing: "fixed",
      classes: ["desk", "bench", "table"],
      sizes: [
        { width: 0.36, depth: 0.3, top: 0.16 },
        { width: 0.54, depth: 0.3, top: 0.16 },
      ],
    });
  });

  it("pins the three pools and shares as the brief states them", () => {
    // Mutation caught: a weight, a share or an archetype's pool drifting.
    expect(FIGURE_POOLS).toEqual({
      bridge: [["penguin-figure", 1]],
      council: [],
      engineering: [["penguin-figure", 2]],
      archive: [["penguin-figure", 1]],
      lab: [],
    });
    expect(PAPER_POOLS).toEqual({
      bridge: [["report-sheets", 1]],
      council: [["report-sheets", 2]],
      engineering: [],
      archive: [["report-sheets", 2]],
      lab: [],
    });
    expect(RADIO_POOLS).toEqual({
      bridge: [["radio-set", 2]],
      council: [["radio-set", 1]],
      engineering: [],
      archive: [],
      lab: [],
    });
    expect([FIGURE_SHARE, PAPER_SHARE, RADIO_SHARE]).toEqual([
      1 / 5,
      4 / 15,
      1 / 6,
    ]);
  });

  it("keeps every earlier draw when the three slots are added", () => {
    // Mutation caught: a new draw inserted before the desk's or the
    // snack's, which moves every later roll, or the three read out of
    // order.
    const seeds = Array.from({ length: 200 }, (_, i) => seedFor("draws-3", i));
    for (const s of seeds) {
      const d = curioDrawsOf(s);
      const rng = createRng(seedFor(s, "curio", "draw"));
      // The pre-0.25.1 stream, then the desk and the snack values.
      for (let i = 0; i < 15; i++) rng.next();
      expect(d.desk).toEqual({
        take: rng.next() < DESK_SHARE,
        roll: rng.next(),
      });
      expect(d.snack).toEqual({
        take: rng.next() < SNACK_SHARE,
        roll: rng.next(),
      });
      expect(d.figure).toEqual({
        take: rng.next() < FIGURE_SHARE,
        roll: rng.next(),
      });
      expect(d.paper).toEqual({
        take: rng.next() < PAPER_SHARE,
        roll: rng.next(),
      });
      expect(d.radio).toEqual({
        take: rng.next() < RADIO_SHARE,
        roll: rng.next(),
      });
    }
  });

  it("leaves a slot with an empty pool untaken", () => {
    // Mutation caught: an empty pool falling back to another archetype's,
    // or a pick from nothing returning a kind.
    expect(pickByRoll(0.5, [])).toBeNull();
    expect(pickByRoll(0, FIGURE_POOLS.council)).toBeNull();
    const council = ROOMS.find((m) => m.archetype === "council");
    if (council === undefined) throw new Error("no council room");
    const b = base(council.room);
    const taken: CurioDraws = {
      retro: OFF,
      gear: OFF,
      ball: { ...OFF, floor: false },
      under: OFF,
      figure: { take: true, roll: 0.5 },
    };
    expect(placeCurios(b, taken)).toEqual([]);
    // The same draw in an engineering room places the penguin.
    const engineering = ROOMS.find((m) => m.archetype === "engineering");
    if (engineering === undefined) throw new Error("no engineering room");
    expect(
      placeCurios(base(engineering.room), taken).map((c) => c.kind),
    ).toEqual(["penguin-figure"]);
  });

  it("places the three only in their archetypes", () => {
    // Mutation caught: a slot reading another archetype's pool, so a
    // penguin lands in a council room or a radio in an archive.
    const never: Record<(typeof THREE)[number], readonly Archetype[]> = {
      "penguin-figure": ["council", "lab"],
      "report-sheets": ["engineering", "lab"],
      "radio-set": ["engineering", "archive", "lab"],
    };
    const seen = new Map<CurioKind, number>();
    for (const { archetype, room } of SWEEP)
      for (const c of placeCurios(room)) {
        if (!(THREE as readonly CurioKind[]).includes(c.kind)) continue;
        seen.set(c.kind, (seen.get(c.kind) ?? 0) + 1);
        const kind = c.kind as (typeof THREE)[number];
        expect(never[kind], `${kind} in ${archetype}`).not.toContain(archetype);
      }
    for (const k of THREE) expect(seen.get(k) ?? 0, k).toBeGreaterThan(10);
  }, 60_000);

  it("prefers a terminal's desk end for the penguin", () => {
    // Mutation caught: `prefers` dropped, so the penguin stands wherever
    // its seed order puts it.
    let rooms = 0;
    let onTerminal = 0;
    for (const { room } of SWEEP.slice(0, 600)) {
      if (!room.fixtures.some((f) => f.kind === "terminal")) continue;
      const [c] = placeCurios(room, only("penguin-figure"));
      if (c === undefined) continue;
      rooms++;
      const hosts = hostsOf(hostSurfaces(room), c).filter((s) =>
        curioFits(room, c, s),
      );
      if (hosts.some((s) => s.host === "terminal")) onTerminal++;
    }
    expect(rooms).toBeGreaterThan(300);
    // The brief asks for 70 percent; every one of these rooms has a
    // terminal end that holds it, so all 600 stand there (without the
    // preference, about two in three).
    expect(onTerminal / rooms).toBeGreaterThanOrEqual(0.95);
  }, 60_000);

  it("fits the penguin on a terminal's desk end either way round", () => {
    // Mutation caught: the penguin widened past a terminal end's 0.18 m.
    const [end] = FIXTURE_SURFACES.terminal;
    const [size] = CURIO_CATALOGUE["penguin-figure"].sizes;
    if (end === undefined || size === undefined) throw new Error("tables");
    expect(end.a1 - end.a0 - 2 * CURIO_MARGIN).toBeGreaterThanOrEqual(
      Math.max(size.width, size.depth) - 1e-9,
    );
  });
});

describe("the vault and the cup slots", () => {
  it("catalogues the flask, the can and the cup with their sizes", () => {
    // Mutation caught: a size or a slot off the plan's table, or the cup's
    // terminal preference dropped.
    expect(CURIO_KINDS.slice(-3)).toEqual([
      "chip-flask",
      "foam-can",
      "water-cup",
    ]);
    const classes = ["desk", "bench", "table"];
    expect(CURIO_CATALOGUE["chip-flask"]).toEqual({
      slot: "vault",
      variants: 1,
      facing: "fixed",
      classes,
      sizes: [{ width: 0.14, depth: 0.1, top: 0.22 }],
    });
    expect(CURIO_CATALOGUE["foam-can"]).toEqual({
      slot: "vault",
      variants: 2,
      facing: "fixed",
      classes,
      sizes: [
        { width: 0.07, depth: 0.07, top: 0.19 },
        { width: 0.07, depth: 0.07, top: 0.26 },
      ],
    });
    expect(CURIO_CATALOGUE["water-cup"]).toEqual({
      slot: "cup",
      variants: 1,
      facing: "any",
      prefers: "terminal",
      classes,
      sizes: [{ width: 0.08, depth: 0.08, top: 0.11 }],
    });
  });

  it("pins the two pools and shares", () => {
    const both = [
      ["chip-flask", 1],
      ["foam-can", 1],
    ];
    expect(VAULT_POOLS).toEqual({
      bridge: both,
      council: [],
      engineering: both,
      archive: both,
      lab: both,
    });
    expect(CUP_POOL).toEqual([["water-cup", 1]]);
    expect([VAULT_SHARE, CUP_SHARE]).toEqual([1 / 8, 1 / 10]);
  });

  it("draws both after every earlier value", () => {
    // Mutation caught: a new draw before the radio's, which moves it.
    for (let i = 0; i < 200; i++) {
      const s = seedFor("draws-vault", i);
      const d = curioDrawsOf(s);
      const rng = createRng(seedFor(s, "curio", "draw"));
      // The stream up to the snack's roll, then figure and paper.
      for (let j = 0; j < 23; j++) rng.next();
      expect(d.radio).toEqual({
        take: rng.next() < RADIO_SHARE,
        roll: rng.next(),
      });
      expect(d.vault).toEqual({
        take: rng.next() < VAULT_SHARE,
        roll: rng.next(),
      });
      expect(d.cup).toEqual({ take: rng.next() < CUP_SHARE, roll: rng.next() });
    }
  });

  it("moves no earlier curio: untaken it changes nothing, taken it only adds", () => {
    // Mutation caught: a new slot walked before an older one, or an untaken
    // one placing something.
    let added = 0;
    for (const made of ROOMS)
      for (let i = 0; i < 5; i++) {
        const b = reseed(made.room, "vault", made.name, i);
        const { vault, cup, ...old } = curioDraws(b);
        void vault;
        void cup;
        const before = placeCurios(b, old);
        expect(placeCurios(b, { ...old, vault: OFF, cup: OFF })).toEqual(
          before,
        );
        const after = placeCurios(b, {
          ...old,
          vault: { take: true, roll: 0.9 },
          cup: { take: true, roll: 0.5 },
        });
        const fresh = after.filter((c) =>
          ["vault", "cup"].includes(CURIO_CATALOGUE[c.kind].slot),
        );
        added += fresh.length;
        expect(after.filter((c) => !fresh.includes(c))).toEqual(before);
      }
    expect(added).toBeGreaterThan(0);
  }, 30_000);

  it("stands the cup on a terminal's desk end wherever the room has a free one", () => {
    let rooms = 0;
    for (const made of ROOMS) {
      const b = base(made.room);
      if (!b.fixtures.some((f) => f.kind === "terminal")) continue;
      const [c] = placeCurios(b, only("water-cup"));
      if (c === undefined) throw new Error(`${made.name}: no cup`);
      rooms++;
      expect(
        hostsOf(hostSurfaces(b), c).some((s) => s.host === "terminal"),
        made.name,
      ).toBe(true);
    }
    expect(rooms).toBeGreaterThan(0);
  });

  it.each(["chip-flask", "foam-can"] as const)(
    "turns the %s's front to the room at every turn roll",
    (kind) => {
      // Mutation caught: one of them back to `front`, which stands the flask
      // end on and puts the can's flag at its edge at half of the rolls. On a
      // free host they face front or back.
      const wall = new Set<number>();
      const free = new Set<number>();
      for (const [i, { name, room }] of ROOMS.entries())
        for (let r = 0; r < 6; r++) {
          const b = reseed(room, "vault turn", i, r);
          const surfaces = hostSurfaces(b);
          for (const c of placeCurios(b, only(kind))) {
            const [s] = hostsOf(surfaces, c).filter((x) => curioFits(b, c, x));
            if (s === undefined) throw new Error(`${name}: no host`);
            // The trial's stream: the variant, then the turn roll.
            const rng = createRng(c.seed);
            rng.int(0, CURIO_CATALOGUE[kind].variants - 1);
            const roll = rng.int(0, 3);
            const rel = (((c.turn - s.turn) % 4) + 4) % 4;
            (s.free ? free : wall).add(roll);
            if (s.free) expect(rel % 2, `${name} roll ${String(roll)}`).toBe(0);
            else expect(rel, `${name} roll ${String(roll)}`).toBe(0);
          }
        }
      expect([...wall].sort()).toEqual([0, 1, 2, 3]);
      expect([...free].sort()).toEqual([0, 1, 2, 3]);
    },
  );

  it("opens the can by the curio's seed", () => {
    const variants = new Set<number>();
    for (let i = 0; i < 40; i++)
      for (const c of placeCurios(
        reseed(ROOMS[0]!.room, "can", i),
        only("foam-can"),
      ))
        variants.add(c.variant);
    expect([...variants].sort()).toEqual([0, 1]);
  });
});

/**
 * The forced council workshop's curios (C11), written from the pass's
 * output after a look at each host (GAME_VERSION 6): the trap under the
 * round table at (6.5, 6), the laptop on the same table's top at its west
 * place, the star ball on a desk end of the west terminal at row 6, and the
 * upright green sword on a desk end of the west terminal at row 10. The
 * mess table stands at (3.5, 4.5) turned 1; no curio's first fitting
 * candidate is on it, by the seed order of C9, and it has no under spot of
 * its own.
 */
const PINNED: Curio[] = [
  {
    kind: "trap-box",
    variant: 0,
    x: 6.502,
    y: 5.585,
    h: 0,
    turn: 0,
    seed: 82061028887348,
  },
  {
    kind: "beige-laptop",
    variant: 0,
    x: 6.113,
    y: 5.998,
    h: 0.78,
    turn: 0,
    seed: 3311305925628321,
  },
  {
    kind: "star-ball",
    variant: 0,
    x: 0.057,
    y: 6.225,
    h: 0.78,
    turn: 3,
    seed: 2421106319371989,
  },
  {
    kind: "light-sword",
    variant: 2,
    x: 0.094,
    y: 10.226,
    h: 0.78,
    turn: 1,
    seed: 721276223515795,
  },
];

/**
 * The forced engineering workshop's curios with the mess table at (3.5, 4.5)
 * turned 1 (GAME_VERSION 6): the laptop on the table's top (h 0.76), turned
 * to face the table's front, the star ball on a desk end of the west
 * terminal at row 6, the upright green sword on a desk end of the west
 * terminal at row 10, and the trap on the deck (h 0.27) of the service
 * trolley (v0) its `runbook` dressing draws at (1.5, 10.5). This
 * engineering room has no workbench, no hydroponics trough, no round table
 * and no bench, and the mess table has no under spot of its own, but the
 * trolley is a host for the under slot too.
 */
const PINNED_ON_HERO: Curio[] = [
  {
    kind: "beige-laptop",
    variant: 0,
    x: 3.548,
    y: 4.675,
    h: 0.76,
    turn: 1,
    seed: 3974375323340909,
  },
  {
    kind: "star-ball",
    variant: 0,
    x: 0.057,
    y: 6.225,
    h: 0.78,
    turn: 3,
    seed: 2421106319371989,
  },
  {
    kind: "light-sword",
    variant: 2,
    x: 0.094,
    y: 10.226,
    h: 0.78,
    turn: 1,
    seed: 721276223515795,
  },
  {
    kind: "trap-box",
    variant: 0,
    x: 1.479,
    y: 10.514,
    h: 0.27,
    turn: 3,
    seed: 1014128051313000,
  },
];
