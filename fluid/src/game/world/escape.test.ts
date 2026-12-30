/**
 * The escape hatch in the world: where it may be, how often it comes, what
 * lies outside, and how its lid moves.
 */

import { beforeAll, describe, expect, it } from "vitest";

import { seedFor } from "../core/seed";
import { airlockRoom } from "./airlock";
import { withArrivalBox } from "./arrival";
import { withBridge } from "./bridge";
import {
  CANNED_BRIDGE,
  CANNED_BRIDGE_DATA,
  CANNED_DECK,
  CANNED_DOMAINS,
  CANNED_HANGAR,
  CANNED_HUB,
  CANNED_WORKSHOP,
} from "./canned";
import { consoleRoom } from "./consoleRoom";
import { curioBox } from "./curios";
import { placeDecals } from "./decals";
import { generateDeck } from "./deck";
import { darkened } from "./diff";
import {
  ESCAPE_DRAW,
  ESCAPE_KEY,
  ESCAPE_LANE,
  ESCAPE_SHARE,
  ESCAPE_STEP,
  NUMBERS_SHARE,
  OUTSIDE_IDS,
  OUTSIDE_WEIGHTS,
  escapeFits,
  escapeFocus,
  escapeFront,
  placeEscape,
  refitEscape,
  stepEscape,
} from "./escape";
import { footprint, heroFootprint, propFootprint } from "./footprints";
import { furnish, generateRoom, nearFor, withHeroes } from "./generate";
import { heroEdges } from "./heroes";
import { FACING, REACH, wallFacingSpawn, type DoorState } from "./interact";
import { blockersFor } from "./move";
import {
  dressingSites,
  edgeKey,
  edgeOf,
  overlaps,
  wallAnchor,
  type RoomBase,
} from "./sites";
import type { PlaceInput, RoomSpec } from "./types";

const TYPES = ["decision", "runbook", "reference", "guide", "note"] as const;

/** Engram `i` of a family that takes in every archetype, size and condition. */
function placeAt(i: number): PlaceInput {
  const base = i % 8 === 0 ? CANNED_HUB : CANNED_WORKSHOP;
  return {
    ...base,
    permalink: `escape-${String(i)}`,
    type: TYPES[i % TYPES.length] ?? null,
    status: ["current", "draft", "superseded", "archived"][i % 4] ?? null,
  };
}

/** The room without its hatch, as `furnish` was handed it. */
function baseOf(room: RoomSpec): RoomBase {
  const base: Partial<RoomSpec> = { ...room, heroes: [] };
  delete base.props;
  delete base.curios;
  delete base.escape;
  delete base.finish;
  delete base.decals;
  return base as RoomBase;
}

type Hatched = RoomSpec & { escape: NonNullable<RoomSpec["escape"]> };
const hasHatch = (r: RoomSpec): r is Hatched => r.escape !== undefined;

const ROOMS = 2000;
let hatched: { place: PlaceInput; room: Hatched }[] = [];
/** How many of the rooms have an edge a hatch fits on, drawn or not. */
let able = 0;

beforeAll(() => {
  hatched = Array.from({ length: ROOMS }, (_, i) => placeAt(i)).flatMap(
    (place) => {
      const room = generateRoom(place);
      if (dressingSites(room).runs.flat().some(escapeFits(room))) able++;
      return hasHatch(room) ? [{ place, room }] : [];
    },
  );
}, 120_000);

/** For a test over many rooms: a loaded machine needs more than the usual 5 s. */
const LOADED = { timeout: 30_000 };

describe("where the escape hatch is", () => {
  it("keeps the hatch off every taken edge over 2000 rooms", () => {
    // Mutation caught: any one of the placement rules left out, or a decal
    // laid on the hatch's edge.
    expect(hatched.length).toBeGreaterThan(0);
    for (const { place, room } of hatched) {
      const where = place.permalink;
      const key = edgeKey(room.escape.slot);
      const sites = dressingSites(room);
      expect(sites.free.has(key), where).toBe(true);
      const walled = [
        ...room.props.filter((p) => p.anchor === "wall").map(edgeOf),
        ...room.fixtures.map((f) => f.slot),
        ...room.heroes.flatMap(heroEdges),
        ...room.decals.filter((d) => d.on === "wall").map(edgeOf),
      ].map(edgeKey);
      expect(walled, where).not.toContain(key);
      const lane = footprint(room.escape.slot, {
        along: ESCAPE_LANE.width,
        out: ESCAPE_LANE.depth,
      });
      const taken = [
        ...sites.taken,
        ...room.props.map(propFootprint).filter((b) => b !== null),
        ...room.heroes.map((h) => heroFootprint(h)),
        ...room.curios.filter((c) => c.h === 0).map(curioBox),
      ];
      expect(
        taken.some((b) => overlaps(lane, b)),
        where,
      ).toBe(false);
    }
  });

  it("puts a hatch in about 1 room in 15, the numbers on about 1 hatch in 8", () => {
    expect([ESCAPE_SHARE, NUMBERS_SHARE]).toEqual([1 / 15, 1 / 8]);
    const share = hatched.length / ROOMS;
    expect(share).toBeGreaterThanOrEqual(0.05);
    expect(share).toBeLessThanOrEqual(0.085);
    // The numbers are counted over many seeds of a bare hall, since 2000
    // rooms hold too few hatches for a share of a share.
    const many = manyHatches(5000);
    const numbers = many.filter((e) => e.variant === 1).length / many.length;
    expect(numbers).toBeGreaterThanOrEqual(0.08);
    expect(numbers).toBeLessThanOrEqual(0.17);
  });

  it("draws as many more as rooms have no edge for one, so the share aimed for hangs", () => {
    // The share counted above swings with its hundred hatches; the draw
    // times the part of the rooms that can hold one does not. Mutation
    // caught: the draw left at the share itself, which gives 1 room in 19.
    const share = ESCAPE_DRAW * (able / ROOMS);
    expect(share).toBeGreaterThan(ESCAPE_SHARE * 0.93);
    expect(share).toBeLessThan(ESCAPE_SHARE * 1.07);
  });

  it(
    "never puts one on a bridge, a deck, a hangar, the airlock or the console room",
    LOADED,
    () => {
      // Mutation caught: `furnish` placing one by default, or `generateRoom`
      // asking for one on a MANIFEST. Each family is large enough that its
      // seeds would have drawn some.
      const domains = Array.from({ length: 120 }, (_, i) => `d${String(i)}`);
      const bridges = domains.map((domain, i) =>
        generateRoom({
          ...CANNED_BRIDGE,
          domain,
          permalink: i % 2 === 0 ? "manifest" : "MANIFEST",
        }),
      );
      const decks = domains.flatMap((domain) => [
        generateDeck({ ...CANNED_DECK, domain }, 0),
        generateDeck({ ...CANNED_HANGAR, domain }, 0),
      ]);
      expect(decks.some((r) => r.space === "deck")).toBe(true);
      expect(decks.some((r) => r.space === "hangar")).toBe(true);
      for (const family of [bridges, decks]) {
        expect(family.some((r) => placeEscape(r) !== undefined)).toBe(true);
        expect(family.filter((r) => "escape" in r)).toEqual([]);
      }
      const others = [
        withBridge(
          CANNED_BRIDGE,
          generateRoom(CANNED_BRIDGE),
          CANNED_BRIDGE_DATA,
        ),
        airlockRoom({ domains: CANNED_DOMAINS, here: null }),
        consoleRoom(),
      ];
      for (const room of others) expect("escape" in room).toBe(false);
    },
  );

  it(
    "changes nothing else in the room but the decals of its own edge",
    LOADED,
    () => {
      // Mutation caught: the hatch's edge taken out of the pixel decals'
      // candidates, which moves a tag to another wall; the hatch drawn from
      // another pass's stream; the cap filled up again behind it.
      let lost = 0;
      for (const { place, room } of hatched.slice(0, 60)) {
        const without = furnish(baseOf(room), nearFor(place));
        const withIt = furnish(baseOf(room), nearFor(place), undefined, {
          escape: true,
        });
        expect(withIt).toEqual(room);
        expect("escape" in without).toBe(false);
        const key = edgeKey(room.escape.slot);
        const elsewhere = without.decals.filter(
          (d) => d.on !== "wall" || edgeKey(edgeOf(d)) !== key,
        );
        lost += without.decals.length - elsewhere.length;
        const back: Partial<RoomSpec> = { ...withIt, decals: without.decals };
        delete back.escape;
        expect(back).toEqual(without);
        expect(withIt.decals).toEqual(elsewhere);
      }
      // Some hatch does stand where a decal was, so the rule is exercised.
      expect(lost).toBeGreaterThan(0);
    },
  );

  it("stands after the curios and before the finish in the room's keys", () => {
    const keys = Object.keys(hatched[0]!.room);
    expect(keys.indexOf("escape")).toBe(keys.indexOf("curios") + 1);
    expect(keys.indexOf("finish")).toBe(keys.indexOf("escape") + 1);
  });
});

/**
 * `n` hatches of one bare hall under many seeds: the draws alone, without
 * a dressed room to build for each.
 */
function manyHatches(n: number) {
  const hall = { x0: 0, y0: 0, x1: 5, y1: 5 };
  const room: RoomSpec = {
    ...generateRoom(CANNED_WORKSHOP),
    width: 5,
    depth: 5,
    grid: Array.from({ length: 5 }, () => "....."),
    hall,
    bays: [],
    corridor: null,
    entrance: { x: 2, y: 4 },
    fixtures: [],
    decor: [],
    scaffold: [],
    heroes: [],
    props: [],
    curios: [],
  };
  const out = [];
  for (let i = 0; out.length < n; i++) {
    const e = placeEscape({ ...room, seed: seedFor("many-hatches", i) });
    if (e !== undefined) out.push(e);
    if (i > n * 40) throw new Error("too few hatches");
  }
  return out;
}

describe("what is outside", () => {
  it("shows the same outside for the same room, gags about 1 in 12", () => {
    expect(OUTSIDE_IDS).toHaveLength(19);
    expect(new Set(OUTSIDE_IDS).size).toBe(19);
    // A room stores the place in the list, so a view keeps its place.
    expect(OUTSIDE_IDS[6]).toBe("sun-ring");
    expect(OUTSIDE_WEIGHTS).toEqual([
      ...Array.from({ length: 14 }, () => 4),
      ...Array.from({ length: 5 }, () => 1),
    ]);
    const many = manyHatches(5000);
    expect(manyHatches(200)).toEqual(many.slice(0, 200));
    const counts = OUTSIDE_IDS.map(
      (_, i) => many.filter((e) => e.outside === i).length,
    );
    expect(Math.min(...counts)).toBeGreaterThan(0);
    expect(counts.reduce((a, b) => a + b, 0)).toBe(5000);
    const gags = counts.slice(14).reduce((a, b) => a + b, 0) / 5000;
    expect(gags).toBeGreaterThanOrEqual(0.05);
    expect(gags).toBeLessThanOrEqual(0.11);
  });
});

describe("a room dressed again", () => {
  it("keeps the hatch when the arrival box moves in", LOADED, () => {
    let kept = 0;
    let moved = 0;
    for (const { place, room } of hatched) {
      const { room: next, box } = withArrivalBox(place, room);
      if (box === null) continue;
      expect(withArrivalBox(place, room).room).toEqual(next);
      if (next.escape === undefined) continue;
      // Wherever it is now, it fits there and carries no decal.
      const { escape } = next;
      expect(escapeFits(next)(escape.slot)).toBe(true);
      const key = edgeKey(escape.slot);
      expect(
        next.decals.some((d) => d.on === "wall" && edgeKey(edgeOf(d)) === key),
      ).toBe(false);
      if (escapeFits(next)(room.escape.slot)) {
        expect(escape).toEqual(room.escape);
        kept++;
      } else moved++;
    }
    // Mutation caught: the hatch placed anew each time, which moves it, or
    // kept although a prop now hangs on its edge.
    expect(kept).toBeGreaterThan(0);
    expect(kept).toBeGreaterThan(moved);
  });

  it("moves to an edge that fits when something else takes its own, and goes when none is left", () => {
    // Mutation caught: a refit that keeps the hatch behind a prop, or drops
    // it although the wall has room.
    let moved = 0;
    for (const { room } of hatched.slice(0, 40)) {
      const grille = {
        kind: "vent-grille",
        variant: 0,
        anchor: "wall",
        ...wallAnchor(room.escape.slot),
        seed: 1,
      } as const;
      const full: RoomSpec = { ...room, props: [...room.props, grille] };
      const next = refitEscape(full);
      const edges = dressingSites(full).runs.flat().filter(escapeFits(full));
      if (next.escape === undefined) expect(edges).toEqual([]);
      else {
        moved++;
        expect(edgeKey(next.escape.slot)).not.toBe(edgeKey(room.escape.slot));
        expect(escapeFits(full)(next.escape.slot)).toBe(true);
      }
      expect("escape" in next).toBe(edges.length > 0);
    }
    expect(moved).toBeGreaterThan(0);
    const { room } = hatched[0]!;
    expect(refitEscape(room)).toBe(room);
  });

  it("gives the same room back for its own heroes, with or without a hatch", () => {
    expect(hatched.length).toBeGreaterThan(0);
    for (const { place, room } of hatched.slice(0, 20))
      expect(withHeroes(place, room, room.heroes)).toEqual(room);
    // The canned workshop has a hatch of its own since GAME_VERSION 6.
    const plain = generateRoom({
      ...CANNED_WORKSHOP,
      permalink: "pipe-shop-0",
    });
    expect(plain.escape).toBeUndefined();
    expect(refitEscape(plain)).toBe(plain);
  });

  it("drops it from a darkened room", () => {
    for (const { room } of hatched.slice(0, 20)) {
      const dark = darkened(room, "eng");
      expect("escape" in dark).toBe(false);
      expect(dark.fixtures.length).toBeGreaterThan(room.fixtures.length);
      expect(room.escape).toBeDefined();
    }
    // Also in a room with no edge left for the way out, which only dims.
    const { room } = hatched[0]!;
    const full = { ...room, grid: room.grid.map((r) => ".".repeat(r.length)) };
    const sealed = {
      ...full,
      fixtures: dressingSites(full)
        .runs.flat()
        .map((slot) => ({
          kind: "poster" as const,
          slot,
          category: "x",
          lines: [],
          seed: 1,
        })),
    };
    const dark = darkened(sealed, "eng");
    expect(dark.fixtures).toHaveLength(sealed.fixtures.length);
    expect("escape" in dark).toBe(false);
  });
});

describe("the hatch in play", () => {
  it("is used from the front, near and faced", () => {
    const { room } = hatched[0]!;
    const w = escapeFront(room.escape);
    const at = (depth: number, side: number, turn = 0) => ({
      x: w.x + w.inward[0] * depth + w.along[0] * side,
      z: w.z + w.inward[1] * depth + w.along[1] * side,
      yaw: wallFacingSpawn(room.escape.slot).yaw + turn,
    });
    expect(escapeFocus(room, at(1, 0))).toBe(true);
    expect(escapeFocus(room, at(REACH - 0.01, 0))).toBe(true);
    expect(escapeFocus(room, at(REACH + 0.01, 0))).toBe(false);
    expect(escapeFocus(room, at(1, 0, FACING - 0.01))).toBe(true);
    expect(escapeFocus(room, at(1, 0, FACING + 0.01))).toBe(false);
    expect(escapeFocus(room, at(-1, 0, Math.PI))).toBe(false);
    const none: RoomSpec = { ...room };
    delete none.escape;
    expect(escapeFocus(none, at(1, 0))).toBe(false);
  });

  it("opens in 14 steps and never moves by itself", () => {
    expect(ESCAPE_KEY).toBe("escape");
    expect(ESCAPE_STEP).toBe(1 / 14);
    expect(stepEscape(undefined)).toBeUndefined();
    const run = (from: DoorState, n: number) => {
      let s: DoorState | undefined = from;
      for (let i = 0; i < n; i++) s = stepEscape(s);
      return s;
    };
    const opening: DoorState = { open: 0, target: 1 };
    expect(run(opening, 13)!.open).toBeLessThan(1);
    expect(run(opening, 14)).toEqual({ open: 1, target: 1 });
    expect(run(opening, 500)).toEqual({ open: 1, target: 1 });
    expect(run({ open: 1, target: 0 }, 14)).toEqual({ open: 0, target: 0 });
    expect(run({ open: 0, target: 0 }, 500)).toEqual({ open: 0, target: 0 });
    expect(run({ open: 0.5, target: 0 }, 1)!.open).toBeCloseTo(0.5 - 1 / 14);
  });

  it("stands in nobody's way, so the lid never pushes or traps the player", () => {
    // Mutation caught: the hatch added to the blockers. The lid is thin and
    // hangs clear of the floor, as a police box's leaves do.
    expect(hatched.length).toBeGreaterThan(0);
    for (const { room } of hatched.slice(0, 20)) {
      const none: RoomSpec = { ...room };
      delete none.escape;
      expect(blockersFor(room)).toEqual(blockersFor(none));
    }
  });

  it("lays no decal on the edge wherever the hatch is put", () => {
    // A room without a hatch of its own (GAME_VERSION 6).
    const room = generateRoom({
      ...CANNED_WORKSHOP,
      permalink: "pipe-shop-0",
      status: "archived",
    });
    expect(room.escape).toBeUndefined();
    const walls = room.decals.filter((d) => d.on === "wall");
    expect(walls.length).toBeGreaterThan(0);
    for (const d of walls) {
      const slot = edgeOf(d);
      const hatch = { slot, variant: 0 as const, outside: 0, seed: 1 };
      const decals = placeDecals({ ...room, escape: hatch });
      expect(decals).toEqual(
        room.decals.filter(
          (o) => o.on !== "wall" || edgeKey(edgeOf(o)) !== edgeKey(slot),
        ),
      );
    }
  });
});
