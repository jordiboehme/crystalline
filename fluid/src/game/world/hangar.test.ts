/**
 * The hangar deck as a space (M3 C13 to C18): which folder is a hangar,
 * its layout (the bay door, the pads, the gantries, the doors on the
 * other walls), the dressing and the decals round the pads, the pad hero
 * seam and the golden.
 */
import { describe, expect, it } from "vitest";

import { seedFor } from "../core/seed";
import { CANNED_DECK, CANNED_HANGAR, cannedHangarRoom } from "./canned";
import { PLAYER_RADIUS, blockersFor } from "./move";
import { reachedTargets, targetsOf } from "./reachChecks";
import { curioBox } from "./curios";
import { bayNumber, deckNumber } from "./decals";
import { generateDeck, type DeckInput } from "./deck";
import { SECTION_SIZE } from "./folders";
import {
  footprint,
  heroFootprint,
  heroLift,
  propFootprint,
} from "./footprints";
import hangarGolden from "./golden/hangar.json?raw";
import {
  HANGAR_CEILING,
  HANGAR_DEPTH,
  HANGAR_WIDTH,
  PAD_SHARE,
  hangarHeroes,
  hangarLayout,
  isHangar,
  withHallHeroes,
} from "./hangar";
import hangarSource from "./hangar.ts?raw";
import {
  bayDoorApron,
  gantryBeams,
  gantryLegEdges,
  gantryLegs,
  padBox,
  padStencilSpots,
} from "./hangarShape";
import hangarShapeSource from "./hangarShape.ts?raw";
import {
  ANY_POOL,
  HANGAR_HERO_KINDS,
  HERO_CATALOGUE,
  HERO_POOLS,
  heroEdges,
  isTallHero,
} from "./heroes";
import { LANE_DEPTH, LANE_WIDTH, PROP_CATALOGUE, SPAN_CELLS } from "./props";
import { dressingSites, edgeKey, edgeOf, overlaps, spanBox } from "./sites";
import type { Box, Decal, Hero, HeroKind, RoomSpec } from "./types";
import { CELL } from "./units";

/** A door's way lane, as `dressingSites` gives a door. */
const WAY_LANE = { along: LANE_WIDTH, out: LANE_DEPTH };

/** A floor decal's box in metres, as `placeDecals` measures it. */
function floorBox(d: Decal): Box {
  const sideways = d.turn % 2 === 1;
  const hx = (sideways ? d.length : d.width) / 2;
  const hz = (sideways ? d.width : d.length) / 2;
  return {
    x0: d.x * CELL - hx,
    x1: d.x * CELL + hx,
    z0: d.y * CELL - hz,
    z1: d.y * CELL + hz,
  };
}

/** The hangar's floor stencils that carry a pad's letter (1 or 2). */
function padStencils(room: RoomSpec): Decal[] {
  return room.decals.filter(
    (d) =>
      d.kind === "stencil" &&
      d.on === "floor" &&
      d.stencil !== undefined &&
      d.stencil.letter > 0,
  );
}

/** The first `n` folders `bay<i>` of domain `station` that are hangars. */
function hangarFolders(n: number): string[] {
  const out: string[] = [];
  for (let f = 0; out.length < n; f++)
    if (isHangar("station", `bay${String(f)}`)) out.push(`bay${String(f)}`);
  return out;
}

/** A hangar folder's level: `n` engrams directly in it, nothing else. */
function hangarInput(folder: string, n: number): DeckInput {
  return {
    domain: "station",
    folder,
    rows: Array.from({ length: n }, (_, i) => ({
      permalink: `${folder}/e${String(i).padStart(3, "0")}`,
      title: `Entry ${String(i)}`,
      type: "engram",
      status: "stable",
    })),
    subfolders: [],
    total: n,
    truncated: false,
  };
}

/** The hangar golden's room: `CANNED_HANGAR`, section 0. */
function hangarRoom(): RoomSpec {
  return generateDeck(CANNED_HANGAR, 0);
}

describe("the hangar deck (M3 C13 to C18)", () => {
  it("makes one folder in five a hangar, never the root", () => {
    // Mutation caught: the modulus changed, the root allowed, the raw
    // folder hashed instead of its slug.
    const names = Array.from(
      { length: 2000 },
      (_, i) => `Wing ${String(i)}/Store Room`,
    );
    expect(names.length).toBe(2000);
    const share =
      names.filter((n) => isHangar("station", n)).length / names.length;
    expect(share).toBeGreaterThanOrEqual(0.17);
    expect(share).toBeLessThanOrEqual(0.23);

    // The root: some of these domains hash their empty folder to a
    // hangar, so a root let through turns this red.
    const domains = Array.from({ length: 50 }, (_, i) => `d${String(i)}`);
    expect(domains.some((d) => seedFor("hangar", d, "") % 5 === 0)).toBe(true);
    for (const d of domains) expect(isHangar(d, ""), d).toBe(false);

    // Pinned answers, slug hashes measured once: `flight-deck` is 0 mod 5,
    // `landing-bays` 4 and `ship-yard` 0.
    expect(isHangar("station", "Flight Deck")).toBe(true);
    expect(isHangar("station", "Landing Bays")).toBe(false);
    expect(isHangar("station", "Ship Yard")).toBe(true);
    expect(isHangar(CANNED_DECK.domain, CANNED_DECK.folder)).toBe(false);
    expect(isHangar(CANNED_HANGAR.domain, CANNED_HANGAR.folder)).toBe(true);
    // The canned hangar's raw name is no hangar: only its slug is, so a
    // hash of the raw folder turns the line above red.
    expect(
      seedFor("hangar", CANNED_HANGAR.domain, CANNED_HANGAR.folder) % 5,
    ).not.toBe(0);
  });

  it("lays out the hangar: bay door north, two pads, gantries, doors on the other walls", () => {
    // Mutation caught: the leg edges left in the slot list, a door under
    // the bay door.
    const room = hangarRoom();
    expect([room.width, room.depth]).toEqual([HANGAR_WIDTH, HANGAR_DEPTH]);
    expect([room.width, room.depth]).toEqual([20, 16]);
    expect(room.ceiling).toBe(HANGAR_CEILING);
    expect(room.ceiling).toBe(9);
    expect(room.entrance).toEqual({ x: 10, y: 15 });
    expect(room.space).toBe("hangar");
    expect(room.grid.every((row) => row === ".".repeat(20))).toBe(true);
    const hangar = room.hangar;
    if (hangar === undefined) throw new Error("no hangar");
    expect(
      hangar.pads.map(({ x0, y0, x1, y1 }) => ({ x0, y0, x1, y1 })),
    ).toEqual([
      { x0: 2, y0: 4, x1: 9, y1: 11 },
      { x0: 11, y0: 4, x1: 18, y1: 11 },
    ]);
    for (const p of hangar.pads)
      expect(p.envelope).toEqual({ w: 13, l: 13, h: 7.5 });
    expect(hangar.bayDoor).toEqual({ x0: 5, x1: 15, h: 7 });
    expect(hangar.gantries).toEqual([
      { y: 3, h: 7.5 },
      { y: 12, h: 7.5 },
    ]);

    const legEdges = gantryLegEdges(room);
    expect(legEdges.map(edgeKey).sort()).toEqual(
      ["0,3,w", "19,3,e", "0,12,w", "19,12,e"]
        .map((k) => {
          const [x, y, side] = k.split(",");
          return edgeKey({
            x: Number(x),
            y: Number(y),
            side: side as "w" | "e",
          });
        })
        .sort(),
    );
    const legKeys = new Set(legEdges.map(edgeKey));

    // C15's count: every wall slot less the leg edges, the entrance edge
    // and the bay door's span leaves 28, however many rows ask.
    const free = hangarLayout({ rows: 40, seed: room.seed }).doorSlots;
    expect(free.length).toBe(28);
    // Every engram of a full section finds a door slot: a section size past
    // the free slots would drop doors silently (`generateDeck` skips a row
    // with no slot).
    expect(
      hangarLayout({ rows: SECTION_SIZE, seed: room.seed }).doorSlots.length,
    ).toBe(SECTION_SIZE);
    expect(hangarLayout({ rows: 24, seed: room.seed }).doorSlots).toEqual(
      free.slice(0, 24),
    );
    for (const e of free) {
      const at = edgeKey(e);
      expect(
        e.side === "n" && e.x >= hangar.bayDoor.x0 && e.x < hangar.bayDoor.x1,
        at,
      ).toBe(false);
      expect(legKeys.has(at), at).toBe(false);
      expect(at).not.toBe(edgeKey({ ...room.entrance, side: "s" }));
    }
    const legs = gantryLegs(room);
    expect(legs.length).toBe(4);

    const doors = room.fixtures.filter((f) => f.kind === "door");
    expect(doors.length).toBe(24);
    expect(new Set(doors.map((d) => edgeKey(d.slot))).size).toBe(24);
    expect(doors[0]?.slot).toEqual({ x: 0, y: 14, side: "w" });
    for (const d of doors) {
      const at = edgeKey(d.slot);
      expect(
        d.slot.side === "n" &&
          d.slot.x >= hangar.bayDoor.x0 &&
          d.slot.x < hangar.bayDoor.x1,
        at,
      ).toBe(false);
      expect(at).not.toBe(edgeKey({ ...room.entrance, side: "s" }));
      expect(legKeys.has(at), at).toBe(false);
      const lane = footprint(d.slot, WAY_LANE);
      for (const leg of legs) expect(overlaps(leg, lane), at).toBe(false);
    }
    expect(room.fixtures.find((f) => f.kind === "lift")?.slot).toEqual({
      ...room.entrance,
      side: "s",
    });
    expect(room.fixtures.find((f) => f.kind === "screen")?.slot).toEqual({
      x: 4,
      y: 0,
      side: "n",
    });
    // C19: every zone lit at 224, steady.
    expect(room.lights.length).toBeGreaterThan(0);
    for (const z of room.lights) {
      expect(z.level).toBe(224);
      expect(z.special).toBe("steady");
    }
  });

  it("keeps the pads, the gantry legs and the bay door's apron clear", () => {
    // Mutation caught: `sites.ts` not taking the pads, not taking the
    // gantry legs, or not taking the bay door's apron (a crate or trolley
    // against the bay door).
    const rooms = [
      hangarRoom(),
      ...hangarFolders(8).flatMap((f) => [
        generateDeck(hangarInput(f, 24), 0),
        generateDeck(hangarInput(f, 7), 0),
      ]),
    ];
    expect(rooms.length).toBe(17);
    let props = 0;
    let heroes = 0;
    let curios = 0;
    for (const room of rooms) {
      const hangar = room.hangar;
      if (hangar === undefined) throw new Error("no hangar");
      const kept = [
        ...hangar.pads.map(padBox),
        ...gantryLegs(room),
        bayDoorApron(hangar),
      ];
      expect(kept.length).toBe(7);
      props += room.props.length;
      heroes += room.heroes.length;
      curios += room.curios.length;
      for (const box of kept) {
        const at = `${room.permalink} ${String(box.x0)},${String(box.z0)}`;
        for (const p of room.props) {
          const foot = propFootprint(p);
          if (foot !== null)
            expect(overlaps(foot, box), `${at} ${p.kind}`).toBe(false);
        }
        // A ship lands on its pad, and on nothing else that is kept clear.
        for (const h of room.heroes)
          if (
            !hangar.pads.some(
              (p) =>
                overlaps(padBox(p), box) &&
                HANGAR_HERO_KINDS.includes(h.kind) &&
                h.kind !== "hanging-eye",
            )
          )
            expect(overlaps(heroFootprint(h), box), `${at} ${h.kind}`).toBe(
              false,
            );
        for (const c of room.curios)
          expect(overlaps(curioBox(c), box), `${at} ${c.kind}`).toBe(false);
      }
    }
    expect(props).toBeGreaterThan(0);
    expect(heroes).toBeGreaterThan(0);
    expect(curios).toBeGreaterThan(0);

    const room = hangarRoom();
    const hangar = room.hangar;
    if (hangar === undefined) throw new Error("no hangar");
    const pads = hangar.pads.map(padBox);

    const stencils = padStencils(room);
    expect(stencils.map((d) => d.stencil)).toEqual([
      {
        deck: deckNumber(room.domain, room.permalink),
        bay: bayNumber(room.domain, room.permalink),
        letter: 1,
        lines: 1,
      },
      {
        deck: deckNumber(room.domain, room.permalink),
        bay: bayNumber(room.domain, room.permalink),
        letter: 2,
        lines: 1,
      },
    ]);
    stencils.forEach((d, i) => {
      const pad = pads[i];
      if (pad === undefined) throw new Error("no pad");
      const box = floorBox(d);
      expect(d.turn).toBe(0);
      expect(box.x0 >= pad.x0 && box.x1 <= pad.x1).toBe(true);
      expect(box.z0 >= pad.z0 && box.z1 <= pad.z1).toBe(true);
    });
    expect(padStencilSpots(hangar).map((s) => s.letter)).toEqual([1, 2]);
  });

  it("hangs nothing on the bay door or a gantry leg's wall edge", () => {
    // Mutation caught: the bay door's span or the leg edges left in the
    // free edges (a pipe run, a sign or a smear across the bay door). The
    // first hangar beside the golden one with a hero on a wall edge
    // (GAME_VERSION 6).
    const room = generateDeck(
      { ...CANNED_HANGAR, folder: `${CANNED_HANGAR.folder}-45` },
      0,
    );
    const hangar = room.hangar;
    if (hangar === undefined) throw new Error("no hangar");
    const kept = [
      ...gantryLegEdges(room),
      ...Array.from(
        { length: hangar.bayDoor.x1 - hangar.bayDoor.x0 },
        (_, i) => ({ x: hangar.bayDoor.x0 + i, y: 0, side: "n" as const }),
      ),
    ].map(edgeKey);
    expect(kept.length).toBe(14);
    const sites = dressingSites(room);
    for (const k of kept) {
      expect(sites.noRun.has(k), k).toBe(true);
      expect(sites.free.has(k), k).toBe(false);
    }
    const keptSet = new Set(kept);
    expect(
      room.props.filter((p) => p.anchor === "wall").length,
    ).toBeGreaterThan(0);
    expect(room.decals.filter((d) => d.on === "wall").length).toBeGreaterThan(
      0,
    );
    expect(room.heroes.flatMap(heroEdges).length).toBeGreaterThan(0);
    for (const p of room.props)
      if (p.anchor === "wall")
        expect(keptSet.has(edgeKey(edgeOf(p))), p.kind).toBe(false);
    for (const d of room.decals)
      if (d.on === "wall")
        expect(keptSet.has(edgeKey(edgeOf(d))), d.kind).toBe(false);
    for (const h of room.heroes)
      for (const e of heroEdges(h))
        expect(keptSet.has(edgeKey(e)), h.kind).toBe(false);
  });

  it("hangs no ceiling span across or along a gantry", () => {
    // Mutation caught: the span lines not keeping off the gantries' beams
    // (a duct run through a truss or its catwalk).
    const rooms = [
      hangarRoom(),
      ...hangarFolders(20).map((f) => generateDeck(hangarInput(f, 0), 0)),
    ];
    expect(rooms.length).toBe(21);
    let spans = 0;
    for (const room of rooms) {
      expect(room.space).toBe("hangar");
      const beams = gantryBeams(room);
      expect(beams.length).toBe(2);
      for (const p of room.props) {
        if (!PROP_CATALOGUE[p.kind].span) continue;
        spans++;
        const box =
          p.turn === 0
            ? spanBox("x", { x: p.x - SPAN_CELLS / 2, y: p.y - 0.5 })
            : spanBox("y", { x: p.x - 0.5, y: p.y - SPAN_CELLS / 2 });
        for (const b of beams)
          expect(overlaps(box, b), `${room.permalink} ${p.kind}`).toBe(false);
      }
    }
    expect(spans).toBeGreaterThan(0);
  });

  it("stands heroes on the pads through the seam (C18)", () => {
    // Mutation caught: the pad stencils appended outside `placeDecals`
    // (they vanish on the re-run), the heroes re-sorted away.
    const golden = hangarRoom();
    const hangar = golden.hangar;
    if (hangar === undefined) throw new Error("no hangar");
    expect(withHallHeroes(golden, golden.heroes)).toEqual(golden);

    expect(isTallHero("black-slab")).toBe(true);
    const onPads: Hero[] = hangar.pads.map((p) => ({
      kind: "black-slab",
      variant: 0,
      x: (p.x0 + p.x1) / 2,
      y: (p.y0 + p.y1) / 2,
      turn: 0,
      seed: p.seed,
    }));
    expect(onPads.length).toBe(2);
    // The golden hangar's own seed, or the first reseed whose fitted room
    // holds a curio, so the curios' check below has one to check: the
    // golden's draws place none since GAME_VERSION 4. A reseeded room is
    // laid afresh through the seam with its own heroes, as the golden is.
    const room = [
      golden,
      ...Array.from({ length: 20 }, (_, i) =>
        withHallHeroes(
          { ...golden, seed: seedFor("pad-heroes", i) },
          golden.heroes,
        ),
      ),
    ].find(
      (r) => withHallHeroes(r, [...r.heroes, ...onPads]).curios.length > 0,
    );
    if (room === undefined) throw new Error("no hangar seed places a curio");
    const fitted = withHallHeroes(room, [...room.heroes, ...onPads]);
    expect(fitted.heroes.length).toBe(room.heroes.length + 2);
    for (const h of onPads) expect(fitted.heroes).toContainEqual(h);
    expect(fitted.props.length).toBeGreaterThan(0);
    expect(fitted.curios.length).toBeGreaterThan(0);
    expect(
      fitted.decals.filter((d) => d.on === "floor").length,
    ).toBeGreaterThan(0);
    for (const h of onPads) {
      const foot = heroFootprint(h);
      for (const p of fitted.props) {
        const box = propFootprint(p);
        if (box !== null) expect(overlaps(box, foot), p.kind).toBe(false);
      }
      for (const c of fitted.curios)
        expect(overlaps(curioBox(c), foot), c.kind).toBe(false);
      for (const d of fitted.decals)
        if (d.on === "floor")
          expect(overlaps(floorBox(d), foot), d.kind).toBe(false);
    }
    expect(padStencils(fitted)).toEqual(padStencils(room));
    expect(padStencils(fitted).length).toBe(2);
    // Nothing but the heroes and what is laid round them moves.
    const still = (r: RoomSpec) => ({
      ...r,
      heroes: [],
      props: [],
      curios: [],
      decals: [],
    });
    expect(still(fitted)).toEqual(still(room));
  });

  it("stands every pad hero in its pad's envelope and hangs one over the aisle, none overlapping", () => {
    // Mutation caught: a ship off its pad's centre, a ship over the
    // envelope, the hanging one over a pad or turned from the entrance, a
    // ship facing the wrong way.
    const golden = hangarRoom();
    const hangar = golden.hangar;
    if (hangar === undefined) throw new Error("no hangar");
    let ships = 0;
    for (let i = 0; i < 40; i++) {
      const room = { ...golden, seed: seedFor("pads", i) };
      const heroes = hangarHeroes(room);
      expect(heroes).toEqual(hangarHeroes(room));
      const hanging = heroes.filter((h) => h.kind === "hanging-eye");
      expect(hanging).toHaveLength(1);
      expect(hanging[0]).toMatchObject({ x: 10, y: 8, turn: 2, variant: 0 });
      for (const h of heroes) {
        if (h.kind === "hanging-eye") continue;
        ships++;
        const n = hangar.pads.findIndex(
          (p) => h.x > p.x0 && h.x < p.x1 && h.y > p.y0 && h.y < p.y1,
        );
        const pad = hangar.pads[n];
        if (pad === undefined) throw new Error(`${h.kind} on no pad`);
        const cx = ((pad.x0 + pad.x1) / 2) * CELL;
        const cz = ((pad.y0 + pad.y1) / 2) * CELL;
        const box = heroFootprint(h);
        expect(box.x0).toBeGreaterThanOrEqual(cx - pad.envelope.w / 2);
        expect(box.x1).toBeLessThanOrEqual(cx + pad.envelope.w / 2);
        expect(box.z0).toBeGreaterThanOrEqual(cz - pad.envelope.l / 2);
        expect(box.z1).toBeLessThanOrEqual(cz + pad.envelope.l / 2);
        expect(HERO_CATALOGUE[h.kind].top).toBeLessThanOrEqual(pad.envelope.h);
        // The fighter's nose to the entrance, the sphere's hatch to the aisle.
        expect(h.turn, h.kind).toBe(
          h.kind === "recruit-fighter" ? 2 : n === 0 ? 1 : 3,
        );
      }
      heroes.forEach((a, j) => {
        for (const b of heroes.slice(j + 1))
          expect(
            overlaps(heroFootprint(a), heroFootprint(b)),
            `${a.kind} ${b.kind}`,
          ).toBe(false);
      });
      expect(new Set(heroes.map((h) => h.seed)).size).toBe(heroes.length);
    }
    expect(ships).toBeGreaterThan(0);
    // No hangar, no pad heroes.
    expect(hangarHeroes(generateDeck(CANNED_DECK, 0))).toEqual([]);
  });

  it("takes each pad in about two hangars of three, with either ship on either pad", () => {
    // Mutation caught: one chance for both pads, a kind dealt twice, or the
    // same kind always first.
    const golden = hangarRoom();
    const pads = [0, 0];
    const seen = new Set<string>();
    for (let i = 0; i < 200; i++) {
      const heroes = hangarHeroes({ ...golden, seed: seedFor("share", i) });
      const kinds = heroes.map((h) => h.kind);
      expect(new Set(kinds).size).toBe(kinds.length);
      for (const h of heroes) {
        expect(HANGAR_HERO_KINDS).toContain(h.kind);
        if (h.kind === "hanging-eye") continue;
        const n = h.x < 10 ? 0 : 1;
        pads[n] = (pads[n] ?? 0) + 1;
        seen.add(`${h.kind} ${String(n)}`);
      }
      seen.add(`count ${String(heroes.length)}`);
    }
    expect(PAD_SHARE).toBeCloseTo(2 / 3);
    for (const n of pads) {
      expect(n / 200).toBeGreaterThan(0.56);
      expect(n / 200).toBeLessThan(0.77);
    }
    expect([...seen].sort()).toEqual([
      "count 1",
      "count 2",
      "count 3",
      "recruit-fighter 0",
      "recruit-fighter 1",
      "sphere-ship 0",
      "sphere-ship 1",
    ]);
  });

  it("reaches past the pad heroes every target it reaches without them", () => {
    // Mutation caught: a ship or the hanging figure in the way of a door,
    // the lift or the screen.
    for (const room of [cannedHangarRoom(), hangarRoom()]) {
      const bare = { ...room, props: [], heroes: [] };
      const without = reachedTargets(bare, blockersFor(bare));
      expect(without.size).toBeGreaterThan(0);
      const withAll = reachedTargets(room, blockersFor(room));
      for (const t of without) expect(withAll.has(t), t).toBe(true);
    }
  }, 30_000);

  it("reaches every door and the lift of generated hangars, with no floor prop in a pad hero", () => {
    // Two guards keep the cargo out of a ship: the pads are taken, and the
    // hall is dressed again round the ships. Mutation caught: both gone.
    const folders = hangarFolders(24);
    expect(folders).toHaveLength(24);
    let ships = 0;
    for (const [i, f] of folders.entries()) {
      const room = generateDeck(hangarInput(f, (i * 5) % 25), 0);
      const targets = targetsOf(room).map((t) => t.label);
      expect(targets.length).toBeGreaterThan(0);
      expect([...reachedTargets(room, blockersFor(room))].sort(), f).toEqual(
        targets.sort(),
      );
      for (const h of room.heroes) {
        if (!HANGAR_HERO_KINDS.includes(h.kind)) continue;
        if (h.kind !== "hanging-eye") ships++;
        for (const p of room.props) {
          const foot = propFootprint(p);
          if (foot !== null)
            expect(
              overlaps(foot, heroFootprint(h)),
              `${f} ${h.kind} ${p.kind}`,
            ).toBe(false);
        }
      }
    }
    expect(ships).toBeGreaterThan(0);
  }, 30_000);

  it("lets the player walk round the fighter and under its belly, clear of all else in the hall", () => {
    // Mutation caught: the whole ship blocking again, a crate or a curio
    // under it, or its size grown into a gantry, the aisle or the apron.
    let seen = 0;
    for (const f of hangarFolders(60)) {
      const room = generateDeck(hangarInput(f, 6), 0);
      const ship = room.heroes.find((h) => h.kind === "recruit-fighter");
      if (ship === undefined || room.hangar === undefined) continue;
      seen++;
      const foot = heroFootprint(ship);
      const taken = [
        ...gantryBeams(room),
        ...gantryLegs(room),
        bayDoorApron(room.hangar),
        // The aisle between the pads, under the hanging figure.
        { x0: 9 * CELL, x1: 11 * CELL, z0: 0, z1: HANGAR_DEPTH * CELL },
        ...room.heroes.filter((h) => h !== ship).map((h) => heroFootprint(h)),
        ...room.curios.map(curioBox),
      ];
      for (const b of taken) expect(overlaps(foot, b), f).toBe(false);
      const blockers = blockersFor(room);
      const free = (x: number, z: number) =>
        !blockers.some((b) =>
          overlaps(b, {
            x0: x - PLAYER_RADIUS,
            x1: x + PLAYER_RADIUS,
            z0: z - PLAYER_RADIUS,
            z1: z + PLAYER_RADIUS,
          }),
        );
      const mid = (foot.x0 + foot.x1) / 2;
      const out = 0.4;
      for (let i = 0; i <= 40; i++) {
        const x = foot.x0 - out + ((foot.x1 - foot.x0 + 2 * out) * i) / 40;
        const z = foot.z0 - out + ((foot.z1 - foot.z0 + 2 * out) * i) / 40;
        for (const [px, pz] of [
          [x, foot.z0 - out],
          [x, foot.z1 + out],
          [foot.x0 - out, z],
          [foot.x1 + out, z],
          // Under the belly, from the nozzles to the nose.
          [mid, z],
        ] as const)
          expect(free(px, pz), `${f} ${String(px)} ${String(pz)}`).toBe(true);
      }
    }
    expect(seen).toBeGreaterThan(20);
  }, 30_000);

  it("leaves a gap over whatever hero stands under the hanging figure", () => {
    // Mutation caught: the lift lowered, or a kind a hangar draws grown into
    // the figure over it.
    const lift = heroLift("hanging-eye");
    const drawn: HeroKind[] = [
      "black-slab",
      "turret",
      "question-block",
      ...HERO_POOLS.engineering.map(([k]) => k),
      ...ANY_POOL.map(([k]) => k),
    ];
    for (const kind of drawn)
      expect(lift - HERO_CATALOGUE[kind].top, kind).toBeGreaterThanOrEqual(0.5);
    // A generated hangar with the slab right under the figure.
    const room = generateDeck({ ...hangarInput("f239", 20), domain: "s" }, 0);
    const under = room.heroes.filter(
      (h) =>
        h.kind !== "hanging-eye" &&
        room.heroes.some(
          (o) =>
            o.kind === "hanging-eye" &&
            overlaps(heroFootprint(o), heroFootprint(h)),
        ),
    );
    expect(under.map((h) => h.kind)).toEqual(["black-slab"]);
  });

  it("pins one hangar's pad heroes exactly, with both ships", () => {
    // Mutation caught: the draw's order, the stream's or a seed's name
    // changed.
    const room = { ...hangarRoom(), seed: seedFor("both-ships", 2) };
    expect(hangarHeroes(room)).toEqual([
      {
        kind: "sphere-ship",
        variant: 0,
        x: 5.5,
        y: 7.5,
        turn: 1,
        seed: 1661216347014441,
      },
      {
        kind: "recruit-fighter",
        variant: 0,
        x: 14.5,
        y: 7.5,
        turn: 2,
        seed: 7310274257328140,
      },
      {
        kind: "hanging-eye",
        variant: 0,
        x: 10,
        y: 8,
        turn: 2,
        seed: 92474692216009,
      },
    ]);
  });

  it("generates a hangar with its pad heroes standing", () => {
    // Mutation caught: `generateDeck` not handing `hangarHeroes` to the seam.
    const room = hangarRoom();
    const stood = room.heroes.filter((h) => HANGAR_HERO_KINDS.includes(h.kind));
    expect(stood.length).toBeGreaterThan(0);
    expect(stood).toEqual(expect.arrayContaining(hangarHeroes(room)));
    expect(stood).toHaveLength(hangarHeroes(room).length);
  });

  it("keeps the hangar's shape a leaf and the deck a type-only import", () => {
    // Mutation caught: `hangarShape.ts` importing anything but the types
    // and the units (a cycle through `sites.ts`), `hangar.ts` importing
    // `deck.ts` at run time (a cycle through `generateDeck`).
    const imports = [
      ...hangarShapeSource.matchAll(/\bfrom\s*["']([^"']+)["']/g),
    ].map((m) => m[1]);
    expect(imports.length).toBeGreaterThan(0);
    for (const i of imports) expect(["./types", "./units"]).toContain(i);
    expect(hangarSource).not.toMatch(
      /^import\s+(?!type\b)[^;]*from\s*["']\.\/deck["']/m,
    );
    expect(hangarSource).not.toMatch(
      /\b(?:from|import)\s*\(?\s*["'](?:\.\.\/(?:ui|render|session)(?:\/[^"']*)?|\.\/(?:move|malfunction|interact|box|arrival|station))["']/,
    );
  });

  it("builds the same hangar twice and matches the golden byte for byte", () => {
    // Mutation caught: any change to the builder's output, key order included.
    expect(hangarRoom()).toEqual(hangarRoom());
    const text = JSON.stringify(hangarRoom(), null, 2) + "\n";
    expect(Object.keys(hangarRoom()).slice(3, 6)).toEqual([
      "permalink",
      "space",
      "hangar",
    ]);
    expect(text).toBe(hangarGolden);
  });
});
