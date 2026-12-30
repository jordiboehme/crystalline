/**
 * The hero props: rare, large pieces a room is remembered by (H2). They are
 * pure decoration like the set dressing, never data, but they are not
 * props: they have their own kinds (`HeroKind`), their own list
 * (`RoomSpec.heroes`), their own footprints (`FOOTPRINTS.hero`, free of
 * `MAX_FLOOR_PROP`) and this module. A hall holds at most one, or two when
 * both its sides reach `HERO_BIG_HALL` cells (`heroCap`).
 *
 * The catalogue (`HERO_CATALOGUE`, H8) says for each kind where it stands
 * (`HeroPlacement`), how many variants it has, how tall it is, how many
 * wall edges it takes, the tops a later pass may set a small prop on and
 * where a player would stand to use it. The pools (`HERO_POOLS`, H7) weight
 * each archetype's own kinds; the turret, the black slab and the question
 * block are drawn apart from every pool, at `TURRET_SHARE`, `SLAB_SHARE`
 * and `BLOCK_SHARE`, and the five any-archetype kinds (`ANY_POOL`) by one
 * draw of their own that only fills a slot the pools left empty (C9).
 *
 * Three rules read a kind's height and lift. A hero's top plus
 * `HERO_CEILING_GAP` stays under its lowest ceiling (`heroMinCeiling`:
 * `LOWEST_CEILING`, or its `HERO_MIN_CEILING` entry), and the pass skips a
 * kind whose ceiling the room does not reach (C7). A floor hero whose top
 * passes `HERO_FLOOR_TOP` is tall (`isTallHero`, C6), and its moat keeps
 * off every pipe run. A hovering hero (`heroLift` in `footprints.ts`, C4)
 * stands on the floor like any other in the pass; only its collision and
 * its mesh read the lift.
 *
 * What a hero reserves (`heroReserve`, H19) is what the dressing keeps off:
 * a free or backed hero's box grown by `HERO_CLEAR` on every side, a flush
 * wall hero's clear view box `HERO_VIEW` deep in front of it, and the wall
 * edges of every wall-anchored hero. The dressing reads it from the room
 * itself (`dressCandidates` in `dress.ts`, H3), so no caller can forget it.
 *
 * The pass (`placeHeroes`) runs in `generateRoom` after the scaffold and
 * before the dressing, on the room's sites (`dressingSites`, which read no
 * hero and no prop). In this order:
 *
 * 1. The draws (`heroDraws`, which is `heroDrawsOf(room.seed,
 *    heroCap(room.hall))`, H6, H7, C9): `seedFor(seed, "hero", "draw")`
 *    draws the slab's chance (`SLAB_SHARE`), then the turret's
 *    (`TURRET_SHARE`), then the question block's (`BLOCK_SHARE`), the third
 *    value on that stream; each of the `cap` pool slots draws a chance of
 *    `HERO_SHARE` and a roll from `seedFor(seed, "hero", "pick", i)`; the
 *    any-archetype draw a chance of `ANY_SHARE` and a roll from
 *    `seedFor(seed, "hero", "any")`.
 * 2. The slab, when drawn, unless a lower-seeded neighbour draws it (a
 *    solo draw, 2.6f C8: `near.heroesBelow`): one candidate, at the
 *    hall's centre x with its south face on the hall's centre line,
 *    facing the entrance (turn 2, H9). It stands only where the centre is
 *    free: its box grown by `HERO_CLEAR` also keeps off every pipe run's
 *    box.
 * 3. The turret, when drawn and a slot is left, unless a lower-seeded
 *    neighbour draws it (C8, as in step 2): the cells of the hall's
 *    corner zones that kept all four spots, centred on the cell and turned
 *    to face the hall's centre (H10).
 * 4. The question block, when drawn and a slot is left, unless a
 *    lower-seeded neighbour draws it (C8, as in step 2), as a band kind.
 * 5. The pool slots, in order, while a slot is left: a slot that drew its
 *    chance picks by its roll from the archetype's pool (`HERO_POOLS`) less
 *    the kinds already placed, and tries that kind, re-picked on a
 *    collision (2.6f C7): when a neighbour draws that kind raw
 *    (`near.heroes`), the same roll picks again from the list less every
 *    neighbour's kind (`skipNear`, the whole list when that leaves none),
 *    and when the re-picked kind finds no place the raw kind is tried. A
 *    kind that finds no place leaves its slot empty; nothing is drawn
 *    again.
 * 6. The any-archetype draw, when it took and a slot is left: it picks by
 *    its roll from `ANY_POOL` less the kinds already placed and tries that
 *    kind, re-picked on a collision as in step 5, so it only fills a slot
 *    the steps before left empty.
 * 7. Trying a kind: nothing when the room's ceiling is under the kind's
 *    `heroMinCeiling` (C7); else its candidates by placement, in the order of
 *    their seeds (`seedFor(room.seed, "hero", <anchor ints>, <token>)`, H18;
 *    ties by the anchor's y, then x):
 *    - `wall` and `backed`: every free wall edge of the hall that is not
 *      beside a door, hatch, portal, lift or exit on its run (H5) and not
 *      a placed hero's edge, token `wall-<side>`, anchored at `wallAnchor`;
 *      a backed kind never takes a run's first or last edge (H24), and the
 *      core wall takes an edge and the next one of its run, anchored
 *      between them;
 *    - `band`: every half-cell point of the interior band, token `band`,
 *      its box inside the band, turned by its second draw;
 *    - `corner`: as in step 3, token `corner`;
 *    - `centre`: as in step 2, token `centre`;
 *    - `set` (the hangar heroes): none, they are stood by hand;
 *    - `open` (the police box, 2.6e): every half-cell point of the hall,
 *      token `open`, turned to face the hall's centre (`faceCentre`), and
 *      standing only where it stands free (`standsFree`: its box grown by
 *      `HERO_WALKWAY` and the wall band inside the hall and on its floor),
 *      so it never stands against a wall and a walkway runs all round it.
 *    Each candidate's first draw is the variant. The first candidate whose
 *    hero's box fits the hall's floor and enters no lane is placed when,
 *    for a free or backed hero, the box grown by `HERO_CLEAR` overlaps no
 *    taken box and no placed hero (H20), and for a tall one (`isTallHero`,
 *    C6) no pipe run's box either, and, for a flush one, the box
 *    grown by `HERO_CLEAR` overlaps no placed free or backed hero (the
 *    same moat, seen from the flush side). Anchors are rounded to three
 *    decimals before they are measured.
 * 8. The output, sorted by `HERO_ORDER`.
 *
 * The neighbour shortcut (2.6f C6): `rawHero(draws, archetype)` reads a
 * room's raw hero, the one kind the pass above would place in a one-hero
 * hall where every kind fits and no neighbour is skipped, straight off its
 * draws and its archetype, with no layout, hosts or ceiling. It follows the
 * pass's own order (the slab, the turret or the block, then pool slot 0,
 * then the any-archetype draw) but tries none of the placement steps, so a
 * neighbouring room can learn what this room would draw without generating
 * it.
 *
 * The surface hook (H21, C3): `HERO_CATALOGUE[kind].surfaces` lists each
 * top in the hero's local terms (`SurfaceSpec`, with its free height
 * `clear` and its class `cls`), and `under` the spots below the top (the
 * floor in a knee space, or a lower shelf), which bypass the reserve since
 * they lie inside the hero's own box. `heroSurfaces` and `heroUnder` give
 * them in world metres for the curios (`curios.ts`), each rectangle
 * through `turnedBox` (`footprints.ts`), which turns its corners with
 * `turnedPoint` at the hero's anchor and turn, as `heroPoint` does.
 * `heroUsePoint` gives a kind's use point through `heroPoint`.
 *
 * This is the generator side: it imports `footprints.ts`, `sites.ts`,
 * `types.ts`, `units.ts` and the seeds (and may import `props.ts`), and
 * never `move.ts`, `generate.ts`, `interact.ts`, `malfunction.ts` or
 * anything under `render/` (ruling 20). `heroes.test.ts`, `dress.test.ts`
 * and `sites.test.ts` keep it so.
 */

import { createRng, seedFor, type Rng } from "../core/seed";
import { WALL_PROP_DEPTH } from "./props";
import {
  FOOTPRINTS,
  HERO_FOOTING,
  OPEN_CLEAR,
  heroFootprint,
  heroTurn,
  pipeRunBox,
  turnedBox,
  turnedPoint,
} from "./footprints";
import {
  EPS,
  dressingSites,
  edgeKey,
  fitsFloor,
  grow,
  inside,
  interiorBand,
  overlaps,
  NO_NEAR,
  pickByRoll,
  round3,
  skipNear,
  wallAnchor,
  type DressingSites,
  type Near,
  type Reserved,
  type SiteBase,
} from "./sites";
import type {
  Archetype,
  Box,
  Hero,
  HeroKind,
  HeroPlacement,
  Rect,
  Side,
  SurfaceClass,
  SurfaceSpec,
  WallSlot,
} from "./types";
import { CELL } from "./units";

/** Every hero kind, once each, in catalogue order. */
export const HERO_KINDS: readonly HeroKind[] = [
  "turret",
  "black-slab",
  "eye-panel",
  "photo-console",
  "laser-desk",
  "mess-table",
  "helper-robot",
  "sleep-ring",
  "dome-planters",
  "core-wall",
  "gun-rack",
  "gun-bench",
  "tube-bench",
  "field-pack",
  "arcade-cabinet",
  "recruit-cabinet",
  "stone-hand",
  "question-block",
  "mech-head",
  "red-bike",
  "hoverboard",
  "flying-cloud",
  "spider-tank",
  "garden-robot",
  "moon-rocket",
  "thunder-hammer",
  "police-box",
  "slab-walker",
  "turntable",
  "camera",
  "neon-bike",
  "snow-screen",
  "gold-chest",
  "hanging-eye",
  "steel-skeleton",
  "arm-case",
  "sphere-ship",
  "recruit-fighter",
];

/** Kinds no pool draws: they are stood by hand in a hall of their own. */
export const PLACED_HERO_KINDS: readonly HeroKind[] = [
  "snow-screen",
  "hanging-eye",
  "sphere-ship",
  "recruit-fighter",
];

/** Kinds too tall for the hero hall; the canned hangar shows them. */
export const HANGAR_HERO_KINDS: readonly HeroKind[] = [
  "hanging-eye",
  "sphere-ship",
  "recruit-fighter",
];

/**
 * One kind's entry: where it stands, how many variants, how tall, its edges
 * and its tops.
 */
export interface HeroEntry {
  placement: HeroPlacement;
  variants: number;
  top: number;
  /** Wall edges a wall or backed kind takes: 1, or 2 for the core wall. */
  edges: 1 | 2;
  /**
   * The tops a curio may stand on (H21, C3), in the hero's local terms at
   * turn 0 (`SurfaceSpec`: `a` along its width, `d` along its depth from
   * the wall point for a wall-anchored hero or from the centre for a free
   * one), each with its free height `clear` and its class `cls`.
   */
  surfaces: readonly SurfaceSpec[];
  /**
   * Spots below the top a curio of class `under` may stand on (C3); they
   * bypass the reserve, since they lie inside the hero's own box.
   */
  under: readonly SurfaceSpec[];
  /**
   * Where a player would stand to use it, in the same local terms, or null:
   * only the kinds a later spec gives a use keep one. The cabinets, the
   * thunder hammer and the police box keep one `HERO_USE_OUT` (0.45 m) in
   * front of the face on the centre line, the question block one under its
   * middle (C15). The arrival box's spawn reads the police box's use point
   * (`withArrivalBox`); every other kind's is read only by the tests.
   */
  use: { a: number; d: number } | null;
}

/**
 * How far in front of a cabinet's face its use point stands, in metres:
 * more than the player's radius (0.35 m), so a player standing there does
 * not touch the cabinet, and less than `HERO_CLEAR`, so the point lies in
 * the clear ring the cabinet reserves.
 */
export const HERO_USE_OUT = 0.45;

/**
 * Every hero kind (H8, H13): its placement, its variant count (one size
 * each in `FOOTPRINTS.hero`), its top in metres, its wall edges (1, unused,
 * for a kind that stands free), its surfaces (H21) and its use point. A
 * hero's top plus `HERO_CEILING_GAP` stays under the lowest ceiling it
 * may stand under (`heroMinCeiling`), a wall hero's top under
 * `HERO_WALL_TOP`; a top over `HERO_FLOOR_TOP` makes the kind tall
 * (`isTallHero`, C6), and a tall kind stands in the band, at the centre,
 * free in the open, backed against a wall or by hand, never in a corner. An
 * arcade cabinet's three variants are its three games, one size.
 */
export const HERO_CATALOGUE = {
  turret: {
    placement: "corner",
    variants: 1,
    top: 1.3,
    edges: 1,
    surfaces: [],
    under: [],
    use: null,
  },
  "black-slab": {
    placement: "centre",
    variants: 1,
    top: 2.7,
    edges: 1,
    surfaces: [],
    under: [],
    use: null,
  },
  "eye-panel": {
    placement: "wall",
    variants: 1,
    top: 1.8,
    edges: 1,
    surfaces: [],
    under: [],
    use: null,
  },
  "photo-console": {
    placement: "backed",
    variants: 1,
    top: 1.9,
    edges: 1,
    surfaces: [],
    under: [],
    use: null,
  },
  "laser-desk": {
    placement: "band",
    variants: 1,
    top: 2.2,
    edges: 1,
    surfaces: [
      {
        a0: -1.1,
        a1: -0.35,
        d0: -0.2,
        d1: 0.4,
        h: 0.74,
        clear: 1.15,
        cls: "desk",
      },
    ],
    under: [
      {
        a0: -1.05,
        a1: -0.3,
        d0: -0.2,
        d1: 0.4,
        h: 0,
        clear: 0.68,
        cls: "under",
      },
    ],
    use: null,
  },
  "mess-table": {
    placement: "band",
    variants: 1,
    top: 1.1,
    edges: 1,
    surfaces: [
      {
        a0: -2.1,
        a1: 0.9,
        d0: -0.4,
        d1: 0.4,
        h: 0.76,
        clear: OPEN_CLEAR,
        cls: "table",
      },
    ],
    // Nothing under the top: the spine and its foot plate fill it (C3).
    under: [],
    use: null,
  },
  "helper-robot": {
    placement: "band",
    variants: 1,
    top: 2.2,
    edges: 1,
    surfaces: [],
    under: [],
    use: null,
  },
  "sleep-ring": {
    placement: "band",
    variants: 1,
    top: 1.4,
    edges: 1,
    surfaces: [],
    under: [],
    use: null,
  },
  "dome-planters": {
    placement: "band",
    variants: 2,
    top: 1.5,
    edges: 1,
    surfaces: [],
    under: [],
    use: null,
  },
  "core-wall": {
    placement: "wall",
    variants: 1,
    top: 2.25,
    edges: 2,
    surfaces: [],
    under: [],
    use: null,
  },
  "gun-rack": {
    placement: "wall",
    variants: 1,
    top: 1.9,
    edges: 1,
    surfaces: [],
    under: [],
    use: null,
  },
  "gun-bench": {
    placement: "backed",
    variants: 1,
    top: 1.4,
    edges: 1,
    surfaces: [
      {
        a0: -0.9,
        a1: -0.55,
        d0: 0.1,
        d1: 0.8,
        h: 0.9,
        clear: OPEN_CLEAR,
        cls: "bench",
      },
    ],
    under: [
      {
        a0: -0.83,
        a1: 0.83,
        d0: 0.13,
        d1: 0.77,
        h: 0.31,
        clear: 0.52,
        cls: "under",
      },
    ],
    use: null,
  },
  "tube-bench": {
    placement: "backed",
    variants: 1,
    top: 2.0,
    edges: 1,
    surfaces: [
      {
        a0: -0.9,
        a1: -0.3,
        d0: 0.1,
        d1: 0.8,
        h: 0.9,
        clear: OPEN_CLEAR,
        cls: "bench",
      },
    ],
    under: [
      {
        a0: -0.83,
        a1: 0.2,
        d0: 0.13,
        d1: 0.77,
        h: 0.31,
        clear: 0.52,
        cls: "under",
      },
    ],
    use: null,
  },
  "field-pack": {
    placement: "corner",
    variants: 2,
    top: 1.6,
    edges: 1,
    surfaces: [],
    under: [],
    use: null,
  },
  "arcade-cabinet": {
    placement: "backed",
    variants: 3,
    top: 1.95,
    edges: 1,
    surfaces: [],
    under: [],
    use: { a: 0, d: 0.9 + HERO_USE_OUT },
  },
  "recruit-cabinet": {
    placement: "backed",
    variants: 1,
    top: 2.0,
    edges: 1,
    surfaces: [],
    under: [],
    use: { a: 0, d: 1.2 + HERO_USE_OUT },
  },
  "stone-hand": {
    placement: "band",
    variants: 1,
    top: 1.4,
    edges: 1,
    surfaces: [],
    under: [],
    use: null,
  },
  "question-block": {
    placement: "band",
    variants: 1,
    top: 2.9,
    edges: 1,
    surfaces: [],
    under: [],
    use: { a: 0, d: 0 },
  },
  "mech-head": {
    placement: "band",
    variants: 1,
    top: 2.1,
    edges: 1,
    surfaces: [],
    under: [],
    use: null,
  },
  "red-bike": {
    placement: "band",
    variants: 1,
    top: 1.2,
    edges: 1,
    surfaces: [],
    under: [],
    use: null,
  },
  hoverboard: {
    placement: "corner",
    variants: 1,
    top: 0.33,
    edges: 1,
    surfaces: [],
    under: [],
    use: null,
  },
  "flying-cloud": {
    placement: "band",
    variants: 1,
    top: 1.0,
    edges: 1,
    surfaces: [],
    under: [],
    use: null,
  },
  "spider-tank": {
    placement: "band",
    variants: 1,
    top: 2.5,
    edges: 1,
    surfaces: [],
    under: [],
    use: null,
  },
  "garden-robot": {
    placement: "band",
    variants: 1,
    top: 3.44,
    edges: 1,
    surfaces: [],
    under: [],
    use: null,
  },
  "moon-rocket": {
    placement: "band",
    variants: 1,
    top: 2.4,
    edges: 1,
    surfaces: [],
    under: [],
    use: null,
  },
  "thunder-hammer": {
    placement: "band",
    variants: 1,
    top: 0.5,
    edges: 1,
    surfaces: [],
    under: [],
    use: { a: 0, d: 0.4 + HERO_USE_OUT },
  },
  "police-box": {
    placement: "open",
    variants: 1,
    top: 2.7,
    edges: 1,
    surfaces: [],
    under: [],
    use: { a: 0, d: 0.65 + HERO_USE_OUT },
  },
  "slab-walker": {
    placement: "band",
    variants: 1,
    top: 1.8,
    edges: 1,
    surfaces: [],
    under: [],
    use: null,
  },
  turntable: {
    placement: "band",
    variants: 1,
    top: 1.02,
    edges: 1,
    surfaces: [],
    under: [],
    use: null,
  },
  camera: {
    placement: "band",
    variants: 1,
    top: 1.53,
    edges: 1,
    surfaces: [],
    under: [],
    use: null,
  },
  "neon-bike": {
    placement: "band",
    variants: 2,
    top: 1.28,
    edges: 1,
    surfaces: [],
    under: [],
    use: null,
  },
  "snow-screen": {
    placement: "backed",
    variants: 1,
    top: 1.1,
    edges: 1,
    surfaces: [],
    under: [],
    use: null,
  },
  // The crated variant's top; the bare chest (variant 0) stops at 0.98 m.
  "gold-chest": {
    placement: "open",
    variants: 2,
    top: 1.3,
    edges: 1,
    surfaces: [],
    under: [],
    use: null,
  },
  "hanging-eye": {
    placement: "set",
    variants: 1,
    top: 8.95,
    edges: 1,
    surfaces: [],
    under: [],
    use: null,
  },
  "steel-skeleton": {
    placement: "open",
    variants: 1,
    top: 1.85,
    edges: 1,
    surfaces: [],
    under: [],
    use: null,
  },
  "arm-case": {
    placement: "open",
    variants: 1,
    top: 1.75,
    edges: 1,
    surfaces: [],
    under: [],
    use: null,
  },
  "sphere-ship": {
    placement: "set",
    variants: 1,
    top: 7.3,
    edges: 1,
    surfaces: [],
    under: [],
    use: null,
  },
  "recruit-fighter": {
    placement: "set",
    variants: 1,
    top: 3.6,
    edges: 1,
    surfaces: [],
    under: [],
    use: null,
  },
} satisfies Record<HeroKind, HeroEntry>;

/**
 * Each archetype's weighted pool (H7); the turret, the slab, the question
 * block and the any-archetype kinds (`ANY_POOL`) are drawn apart. The pools
 * are listed in catalogue order, and that order is part of the seeded result,
 * so do not reorder them. The archetype-only heroes stand at weight 2 (2.6f
 * C3): stone-hand (archive, lab), mech-head, red-bike, spider-tank
 * (engineering), garden-robot (lab), slab-walker (bridge, engineering),
 * turntable (council, 0.25.1), camera (archive, lab, 0.25.1) and
 * neon-bike (bridge, engineering, 0.25.1). The prop round's three (0.43.0)
 * stand last at the rarest weight, 1: gold-chest (council, archive),
 * steel-skeleton (engineering, lab) and arm-case (archive, lab). The kinds of
 * `PLACED_HERO_KINDS` are in no pool.
 */
export const HERO_POOLS = {
  bridge: [
    ["eye-panel", 4],
    ["photo-console", 4],
    ["laser-desk", 1],
    ["arcade-cabinet", 1],
    ["recruit-cabinet", 1],
    ["slab-walker", 2],
    ["neon-bike", 2],
  ],
  council: [
    ["mess-table", 6],
    ["arcade-cabinet", 1],
    ["recruit-cabinet", 1],
    ["turntable", 2],
    ["gold-chest", 1],
  ],
  engineering: [
    ["helper-robot", 3],
    ["sleep-ring", 3],
    ["gun-rack", 2],
    ["gun-bench", 1],
    ["tube-bench", 2],
    ["field-pack", 1],
    ["arcade-cabinet", 1],
    ["recruit-cabinet", 1],
    ["mech-head", 2],
    ["red-bike", 2],
    ["spider-tank", 2],
    ["slab-walker", 2],
    ["neon-bike", 2],
    ["steel-skeleton", 1],
  ],
  archive: [
    ["core-wall", 6],
    ["arcade-cabinet", 1],
    ["recruit-cabinet", 1],
    ["stone-hand", 2],
    ["camera", 2],
    ["gold-chest", 1],
    ["arm-case", 1],
  ],
  lab: [
    ["photo-console", 3],
    ["laser-desk", 2],
    ["dome-planters", 3],
    ["tube-bench", 2],
    ["field-pack", 1],
    ["arcade-cabinet", 1],
    ["recruit-cabinet", 1],
    ["stone-hand", 2],
    ["garden-robot", 2],
    ["camera", 2],
    ["steel-skeleton", 1],
    ["arm-case", 1],
  ],
} satisfies Record<Archetype, readonly (readonly [HeroKind, number])[]>;

/** Both hall sides at least this many cells: a second hero (H6). */
export const HERO_BIG_HALL = 16;
/** Chance a pool slot draws a hero (H7, 2.6f C2, 0.25.1): about 4 in 5. */
export const HERO_SHARE = 4 / 5;
/** Chance a room draws the turret (spec: about 1 room in 6). */
export const TURRET_SHARE = 1 / 6;
/**
 * Chance a room draws the slab (spec: about 1 room in 40, where the centre
 * is free).
 */
export const SLAB_SHARE = 1 / 40;
/**
 * Chance a room draws the question block (spec: about 1 hall in 20), after
 * the turret (C9).
 */
export const BLOCK_SHARE = 1 / 20;

/**
 * The any-archetype heroes drawn apart from every pool (C9), in catalogue
 * order, each at weight 1. Their one draw runs after the pool slots and
 * only fills a slot those left empty, so it never takes a place from an
 * earlier hero.
 */
export const ANY_POOL = [
  ["hoverboard", 1],
  ["flying-cloud", 1],
  ["moon-rocket", 1],
  ["thunder-hammer", 1],
  ["police-box", 1],
] as const satisfies readonly (readonly [HeroKind, number])[];

/** Chance the any-archetype draw takes (C9, 2.6f C2, 0.25.1): about 7 in 8. */
export const ANY_SHARE = 7 / 8;
/**
 * The moat around a free or backed hero, in metres (H19, H20): wider than
 * the player (0.7 m).
 */
export const HERO_CLEAR = 1.0;

/**
 * The walkway an `open` hero (the police box, 2.6e) keeps clear all round
 * it, in metres: wide enough for the player (0.7 m) to walk round it, so
 * it is plain that nothing lies behind it. Its moat (`HERO_CLEAR`) is
 * wider still, so the walkway holds no fixture, decor, scaffold, prop or
 * other hero; `standsFree` keeps the walls and what hangs on them out of
 * it.
 */
export const HERO_WALKWAY = 0.9;

/**
 * Whether `box` (a footprint in metres) stands free in `room`'s hall
 * (2.6e): grown by `HERO_WALKWAY` and the wall band (`WALL_PROP_DEPTH`,
 * the deepest a wall prop or a flush wall hero stands out), it lies inside
 * the hall and on its floor. So no wall, and nothing hung on a wall,
 * reaches the walkway round it, whichever way the box faces. The hero
 * pass holds an `open` hero to it, and the arrival box (`world/arrival.ts`)
 * too.
 */
export function standsFree(room: SiteBase, box: Box): boolean {
  const ring = grow(box, HERO_WALKWAY + WALL_PROP_DEPTH);
  const h = room.hall;
  return (
    ring.x0 >= h.x0 * CELL - EPS &&
    ring.x1 <= h.x1 * CELL + EPS &&
    ring.z0 >= h.y0 * CELL - EPS &&
    ring.z1 <= h.y1 * CELL + EPS &&
    fitsFloor(room, ring)
  );
}
/**
 * How deep the clear view box in front of a flush wall hero is, in metres
 * (H19).
 */
export const HERO_VIEW = 1.5;
/** The slab's height (H9): nine of its 0.3 m depth. */
export const SLAB_TOP = 2.7;
/**
 * The world side's copy of the models' `WALL_TOP` (2.25), the highest a
 * flush hero reaches; `heroModels.test.ts` pins them equal (H13).
 */
export const HERO_WALL_TOP = 2.25;

/** The lowest ceiling the generator makes, in metres (salience 0). */
export const LOWEST_CEILING = 3.0;

/**
 * How far under the ceiling a hero's top stays at the least, in metres (the
 * models' `HEADROOM`).
 */
export const HERO_CEILING_GAP = 0.05;

/**
 * The world side's copy of the props' `FLOOR_TOP` (2.2), the highest a
 * floor prop reaches; `heroModels.test.ts` pins them equal. A hero whose
 * top passes it is tall (`isTallHero`, C6).
 */
export const HERO_FLOOR_TOP = 2.2;

/**
 * The kinds that need a higher ceiling than `LOWEST_CEILING` (C7), in
 * metres: the garden robot (3.44 m tall) and the three hangar kinds, which
 * stand under a hangar's 9 m alone. The pass skips a kind whose ceiling the
 * room does not reach.
 */
export const HERO_MIN_CEILING = {
  "garden-robot": 3.7,
  "hanging-eye": 9,
  "sphere-ship": 9,
  "recruit-fighter": 9,
} as const satisfies Partial<Record<HeroKind, number>>;

/**
 * The lowest ceiling a kind stands under: its `HERO_MIN_CEILING` entry, else
 * `LOWEST_CEILING`.
 */
export function heroMinCeiling(kind: HeroKind): number {
  return (
    (HERO_MIN_CEILING as Partial<Record<HeroKind, number>>)[kind] ??
    LOWEST_CEILING
  );
}

/**
 * Whether a kind is tall (C6): a floor hero whose top passes
 * `HERO_FLOOR_TOP`, so it reaches the band where pipe runs and spans
 * hang. A tall hero's moat keeps off every pipe run box. A wall hero is
 * never tall: it hangs flush on its wall under `HERO_WALL_TOP` like a wall
 * prop, so the core wall (2.25 m) is not.
 */
export function isTallHero(kind: HeroKind): boolean {
  const e = HERO_CATALOGUE[kind];
  return e.placement !== "wall" && e.top > HERO_FLOOR_TOP;
}

/**
 * How many heroes a hall holds (H6): 2 when both sides reach
 * `HERO_BIG_HALL`, else 1.
 */
export function heroCap(hall: Rect): 1 | 2 {
  return hall.x1 - hall.x0 >= HERO_BIG_HALL &&
    hall.y1 - hall.y0 >= HERO_BIG_HALL
    ? 2
    : 1;
}

/**
 * The wall a wall-anchored hero at each quarter turn stands on:
 * `turnForSide` inverted.
 */
const SIDE_FOR_TURN: readonly Side[] = ["s", "w", "n", "e"];

/**
 * The wall edges a wall-anchored hero takes, from its wall point (the
 * inverse of `wallAnchor` in `sites.ts`): none for a `free` footing. The
 * side is the one whose `turnForSide` is the hero's turn. A one-edge hero's
 * cell is `(x - 0.5, y)` on an `n` wall, `(x - 0.5, y - 1)` on `s`,
 * `(x, y - 0.5)` on `w` and `(x - 1, y - 0.5)` on `e`. A two-edge hero (the
 * core wall) is anchored on the cell border between its two edges, so its
 * cells are columns `x - 1` and `x` of that row on an `n` or `s` wall, and
 * rows `y - 1` and `y` of that column on a `w` or `e` wall.
 */
export function heroEdges(h: Hero): WallSlot[] {
  if (HERO_FOOTING[h.kind] === "free") return [];
  const side = SIDE_FOR_TURN[heroTurn(h)] ?? "s";
  const two = HERO_CATALOGUE[h.kind].edges === 2;
  const along = side === "n" || side === "s";
  // The cell just inside the wall, before the anchor's along-wall half.
  const row = side === "s" ? h.y - 1 : h.y;
  const col = side === "e" ? h.x - 1 : h.x;
  if (along) {
    const y = Math.round(row);
    return two
      ? [
          { x: Math.round(h.x - 1), y, side },
          { x: Math.round(h.x), y, side },
        ]
      : [{ x: Math.round(h.x - 0.5), y, side }];
  }
  const x = Math.round(col);
  return two
    ? [
        { x, y: Math.round(h.y - 1), side },
        { x, y: Math.round(h.y), side },
      ]
    : [{ x, y: Math.round(h.y - 0.5), side }];
}

/**
 * What the heroes reserve for the dressing (H19): for a free or backed
 * hero its box (`heroFootprint`) grown by `HERO_CLEAR` on every side, which
 * for a backed hero is also the clear use box in front of it; for a flush
 * wall hero its view box, its own width and `HERO_VIEW` deep out from its
 * wall point along `HERO_FRONT` (`heroFootprint(h, HERO_VIEW)`). Every
 * wall-anchored hero, backed or flush, also reserves its wall edges
 * (`heroEdges`).
 */
export function heroReserve(heroes: readonly Hero[]): Reserved {
  const boxes: Box[] = [];
  const edges = new Set<string>();
  for (const h of heroes) {
    const footing = HERO_FOOTING[h.kind];
    if (footing === "flush") boxes.push(heroFootprint(h, HERO_VIEW));
    else {
      const box = heroFootprint(h);
      boxes.push({
        x0: box.x0 - HERO_CLEAR,
        x1: box.x1 + HERO_CLEAR,
        z0: box.z0 - HERO_CLEAR,
        z1: box.z1 + HERO_CLEAR,
      });
    }
    if (footing !== "free") for (const e of heroEdges(h)) edges.add(edgeKey(e));
  }
  return { boxes, edges };
}

/**
 * Where a hero's local point `(a, d)` lies in world metres: `a` along the
 * hero's width and `d` along its depth, in the terms the models are built
 * in (`frameAt` in `render/kit.ts`). It is `turnedPoint` (`footprints.ts`,
 * C4) at the hero's anchor and turn: `anchor * CELL + along * a + front *
 * d`, with `front = HERO_FRONT[turn]` (the frame's `inward`) and `along =
 * [front[1], -front[0]]`, the frame's `along`: `[-1, 0]` at turn 0, since
 * a piece facing north has its `along` running west. Every helper that
 * turns a catalogue point into the world goes through `turnedPoint`, so
 * they all mirror the kit alike (`heroes.test.ts` pins this against
 * `frameAt` and `turnPoint` at every turn, `curios.test.ts` pins
 * `turnedPoint` itself).
 */
export function heroPoint(
  h: Hero,
  a: number,
  d: number,
): { x: number; z: number } {
  return turnedPoint(h.x, h.y, heroTurn(h), a, d);
}

/**
 * One of a hero's surfaces in world metres: its box, height, free height
 * and class.
 */
export interface HeroSurface {
  box: Box;
  h: number;
  clear: number;
  cls: SurfaceClass;
}

/**
 * Each of `specs` in world metres for hero `h`: its four corners turned
 * as `heroPoint` turns them (`turnedBox` in `footprints.ts`), and its box
 * spanning their extremes. What `heroSurfaces` and `heroUnder` share.
 */
function heroRects(h: Hero, specs: readonly SurfaceSpec[]): HeroSurface[] {
  const turn = heroTurn(h);
  return specs.map((s) => ({
    box: turnedBox(h.x, h.y, turn, s),
    h: s.h,
    clear: s.clear,
    cls: s.cls,
  }));
}

/**
 * The hero's tops (H21) in world metres, each with its height `h`, its
 * free height `clear` and its class `cls`: each top through `turnedBox`
 * (`footprints.ts`), whose four corners go through `turnedPoint` at the
 * hero's anchor and turn, as `heroPoint` turns a point, and whose box spans
 * their extremes.
 */
export function heroSurfaces(h: Hero): HeroSurface[] {
  const specs: readonly SurfaceSpec[] = HERO_CATALOGUE[h.kind].surfaces;
  return heroRects(h, specs);
}

/**
 * The hero's under spots (C3) in world metres, in the same shape as
 * `heroSurfaces`: the catalogue's `under` list turned the same way.
 */
export function heroUnder(h: Hero): HeroSurface[] {
  const specs: readonly SurfaceSpec[] = HERO_CATALOGUE[h.kind].under;
  return heroRects(h, specs);
}

/**
 * The heroes' order in `RoomSpec.heroes`: by `y`, then `x`, then kind by
 * code point.
 */
export const HERO_ORDER = (a: Hero, b: Hero): number =>
  a.y - b.y || a.x - b.x || (a.kind < b.kind ? -1 : a.kind > b.kind ? 1 : 0);

/**
 * Where a player would stand to use a hero, in world metres, or null for a
 * kind with no use point: the catalogue's `use` through `heroPoint`, as
 * `heroSurfaces` turns its tops. For a cabinet it is `HERO_USE_OUT` in
 * front of its face, on its centre line.
 */
export function heroUsePoint(h: Hero): { x: number; z: number } | null {
  const use = HERO_CATALOGUE[h.kind].use;
  if (use === null) return null;
  return heroPoint(h, use.a, use.d);
}

/**
 * The draws of one room (H6, H7, C9): the slab, the turret, the question
 * block, each pool slot's chance and roll, and the any-archetype draw's
 * chance and roll. `block` and `any` are optional: absent means not drawn,
 * so a forced-draws literal without them draws neither.
 */
export interface HeroDraws {
  slab: boolean;
  turret: boolean;
  block?: boolean;
  picks: readonly { take: boolean; roll: number }[];
  any?: { take: boolean; roll: number };
}

/**
 * A room's hero draws: `heroDrawsOf(room.seed, heroCap(room.hall))`.
 */
export function heroDraws(room: SiteBase): HeroDraws {
  return heroDrawsOf(room.seed, heroCap(room.hall));
}

/**
 * The draws of the room with seed `seed` and `cap` pool slots, exactly as
 * `heroDraws` makes them (2.6f C6): `seedFor(seed, "hero", "draw")` draws
 * the slab's chance, then the turret's, then the question block's
 * (`BLOCK_SHARE`); pool slot `i` (one per `cap`) draws its chance of
 * `HERO_SHARE` and its roll from `seedFor(seed, "hero", "pick", i)`; the
 * any-archetype draw its chance of `ANY_SHARE` and its roll from
 * `seedFor(seed, "hero", "any")`. They read nothing of a room but its seed
 * and its cap, so a neighbour's draws (`rawHero`) are made from its seed
 * alone, with no need for its layout, hosts or ceiling.
 */
export function heroDrawsOf(seed: number, cap: number): HeroDraws {
  const rng = createRng(seedFor(seed, "hero", "draw"));
  const slab = rng.chance(SLAB_SHARE);
  const turret = rng.chance(TURRET_SHARE);
  // Third on the same stream, so the slab's and the turret's stay as they were.
  const block = rng.chance(BLOCK_SHARE);
  const picks = Array.from({ length: cap }, (_, i) => {
    const r = createRng(seedFor(seed, "hero", "pick", i));
    return { take: r.chance(HERO_SHARE), roll: r.next() };
  });
  const a = createRng(seedFor(seed, "hero", "any"));
  return {
    slab,
    turret,
    block,
    picks,
    any: { take: a.chance(ANY_SHARE), roll: a.next() },
  };
}

/**
 * A room's raw hero (2.6f C6): the one kind its draws would place in a
 * one-hero hall where every kind fits and no neighbour is skipped. In the
 * pass's order: the slab, the turret or the block when drawn; else pool
 * slot 0's pick from the archetype's whole pool when it takes (null when
 * the archetype is unknown, since that pick cannot be known); else the
 * any-archetype draw's pick from `ANY_POOL` when it takes; else null.
 * What a neighbouring room draws (`nearOf` in `neighbours.ts`), so it never
 * needs this room's layout.
 */
export function rawHero(
  draws: HeroDraws,
  archetype: Archetype | null,
): HeroKind | null {
  if (draws.slab) return "black-slab";
  if (draws.turret) return "turret";
  if (draws.block === true) return "question-block";
  const pick = draws.picks[0];
  if (pick?.take === true)
    return archetype === null
      ? null
      : pickByRoll(pick.roll, HERO_POOLS[archetype]);
  const any = draws.any;
  if (any?.take === true) return pickByRoll(any.roll, ANY_POOL);
  return null;
}

/**
 * One place a hero may be tried at: its seed, its anchor and how to make
 * the hero.
 */
interface HeroCandidate {
  seed: number;
  x: number;
  y: number;
  make(rng: Rng): Hero;
}

/**
 * The quarter turn that faces a corner hero at `(x, y)` towards the hall's
 * centre as near as a quarter turn allows (H10): north or south when the
 * centre lies at least as far along y as along x, else east or west.
 * Exported so `canned.ts`'s hand-placed hero hall can turn its turret the
 * same way a generated room's corner hero would, rather than keep its own
 * copy.
 */
export function faceCentre(hall: Rect, x: number, y: number): number {
  const dx = (hall.x0 + hall.x1) / 2 - x;
  const dy = (hall.y0 + hall.y1) / 2 - y;
  if (Math.abs(dy) >= Math.abs(dx)) return dy < 0 ? 0 : 2;
  return dx > 0 ? 1 : 3;
}

/**
 * Whether edge `i` of `run` has a neighbour on both sides: a `backed` hero
 * takes no other, since it stands deeper into the hall than a wall hero.
 */
export const insideRun = (run: readonly WallSlot[], i: number): boolean =>
  i > 0 && i < run.length - 1;

/**
 * Which wall edges a hero may take in `room`: for the heroes that stand
 * already, the test of an edge. It is in the hall, free (`sites.free`), no
 * standing hero's own, and no run neighbour of a way's edge (H5): a door,
 * hatch or portal, and a lift or exit (M3 C26, C28).
 */
export function freeHeroEdge(
  room: SiteBase,
  sites: DressingSites,
): (standing: readonly Hero[]) => (e: WallSlot) => boolean {
  const beside = new Set<string>();
  const ways = new Set(
    room.fixtures
      .filter(
        (f) =>
          f.kind === "door" ||
          f.kind === "hatch" ||
          f.kind === "portal" ||
          f.kind === "lift" ||
          f.kind === "exit",
      )
      .map((f) => edgeKey(f.slot)),
  );
  for (const run of sites.runs)
    for (const [i, e] of run.entries()) {
      if (!ways.has(edgeKey(e))) continue;
      for (const n of [run[i - 1], run[i + 1]])
        if (n !== undefined) beside.add(edgeKey(n));
    }
  return (standing) => {
    const taken = new Set(standing.flatMap(heroEdges).map(edgeKey));
    return (e) => {
      const k = edgeKey(e);
      return (
        inside(room.hall, e.x, e.y) &&
        sites.free.has(k) &&
        !beside.has(k) &&
        !taken.has(k)
      );
    };
  };
}

/**
 * Whether a hero fits in `room` beside the ones that stand already: its box
 * on the floor and out of every lane, inside the band or with a walkway all
 * round it where its placement asks for that, and its moat (`HERO_CLEAR`)
 * clear of everything solid, a tall kind's of the pipe runs too.
 */
export function heroFit(
  room: SiteBase,
  sites: DressingSites,
): (h: Hero, standing: readonly Hero[]) => boolean {
  const band = interiorBand(room.hall);
  const pipeRuns = room.decor
    .map((d) => pipeRunBox(d, room.hall))
    .filter((b) => b !== null);
  return (h, standing) => {
    const kind = h.kind;
    const box = heroFootprint(h);
    if (!fitsFloor(room, box)) return false;
    if (sites.lanes.some((l) => overlaps(box, l))) return false;
    const placement = HERO_CATALOGUE[kind].placement;
    if (
      placement === "band" &&
      (band === null ||
        box.x0 < band.x0 * CELL - EPS ||
        box.x1 > band.x1 * CELL + EPS ||
        box.z0 < band.y0 * CELL - EPS ||
        box.z1 > band.y1 * CELL + EPS)
    )
      return false;
    if (placement === "open" && !standsFree(room, box)) return false;
    if (HERO_FOOTING[kind] === "flush") {
      // The moat rule run the other way: a flush hero stays out of the
      // moat of every blocking hero placed before it.
      const ring = grow(box, HERO_CLEAR);
      return !standing.some(
        (o) =>
          HERO_FOOTING[o.kind] !== "flush" && overlaps(ring, heroFootprint(o)),
      );
    }
    const moat = grow(box, HERO_CLEAR);
    const solid = [
      ...sites.taken,
      ...standing.map((o) => heroFootprint(o)),
      ...(isTallHero(kind) ? pipeRuns : []),
    ];
    return !solid.some((b) => overlaps(moat, b));
  };
}

/**
 * The hero pass: the heroes of a room, at most `heroCap(room.hall)` of
 * them, no two of a kind, sorted by `HERO_ORDER` (see the module doc's
 * numbered pass). `draws` default to the room's own (`heroDraws`) and
 * `sites` to `dressingSites(room)`; the tests pass forced draws, and one
 * sites object per layout, since the sites never read the seed. `near`
 * (2.6f C7, C8) is what the room's neighbours draw raw, which the pass
 * skips; it defaults to `NO_NEAR`, which skips nothing, and the generator
 * passes the room's own (`nearFor` in `generate.ts`) with its own draws
 * and sites.
 */
export function placeHeroes(
  room: SiteBase,
  draws: HeroDraws = heroDraws(room),
  sites: DressingSites = dressingSites(room),
  near: Near = NO_NEAR,
): Hero[] {
  const hall = room.hall;
  const cap = heroCap(hall);
  const out: Hero[] = [];
  const band = interiorBand(hall);
  const freeEdge = freeHeroEdge(room, sites);
  const heroFits = heroFit(room, sites);
  const fits = (h: Hero): boolean => heroFits(h, out);

  // Every hero is made here: the candidate's first draw is the variant,
  // then `at` gives the anchor and turn (a band hero draws its turn second,
  // the slab's anchor reads the variant's depth), rounded to three
  // decimals before anything measures it.
  const hero = (
    kind: HeroKind,
    rng: Rng,
    seed: number,
    at: (variant: number) => { x: number; y: number; turn: number },
  ): Hero => {
    const variant = rng.int(0, HERO_CATALOGUE[kind].variants - 1);
    const { x, y, turn } = at(variant);
    return { kind, variant, x: round3(x), y: round3(y), turn, seed };
  };

  const candidates = (kind: HeroKind): HeroCandidate[] => {
    const entry = HERO_CATALOGUE[kind];
    const list: HeroCandidate[] = [];
    switch (entry.placement) {
      case "wall":
      case "backed": {
        const usable = freeEdge(out);
        for (const run of sites.runs)
          for (const [i, e] of run.entries()) {
            if (!usable(e)) continue;
            if (entry.placement === "backed" && !insideRun(run, i)) continue;
            let a = wallAnchor(e);
            if (entry.edges === 2) {
              const n = run[i + 1];
              if (n === undefined || !usable(n)) continue;
              const b = wallAnchor(n);
              a = { x: (a.x + b.x) / 2, y: (a.y + b.y) / 2, turn: a.turn };
            }
            const seed = seedFor(room.seed, "hero", e.x, e.y, `wall-${e.side}`);
            const { x, y, turn } = a;
            list.push({
              seed,
              x,
              y,
              make: (rng) => hero(kind, rng, seed, () => ({ x, y, turn })),
            });
          }
        break;
      }
      case "band": {
        if (band === null) break;
        for (let y2 = 2 * band.y0; y2 <= 2 * band.y1; y2++)
          for (let x2 = 2 * band.x0; x2 <= 2 * band.x1; x2++) {
            const seed = seedFor(room.seed, "hero", x2, y2, "band");
            const x = x2 / 2;
            const y = y2 / 2;
            list.push({
              seed,
              x,
              y,
              make: (rng) =>
                hero(kind, rng, seed, () => ({ x, y, turn: rng.int(0, 3) })),
            });
          }
        break;
      }
      case "corner":
        for (const zone of sites.zones.slice(0, 4)) {
          if (zone.spots.length !== 4) continue;
          for (const s of zone.spots) {
            const seed = seedFor(room.seed, "hero", s.cx, s.cy, "corner");
            const x = s.cx + 0.5;
            const y = s.cy + 0.5;
            const turn = faceCentre(hall, x, y);
            list.push({
              seed,
              x,
              y,
              make: (rng) => hero(kind, rng, seed, () => ({ x, y, turn })),
            });
          }
        }
        break;
      case "open":
        for (let y2 = 2 * hall.y0; y2 <= 2 * hall.y1; y2++)
          for (let x2 = 2 * hall.x0; x2 <= 2 * hall.x1; x2++) {
            const seed = seedFor(room.seed, "hero", x2, y2, "open");
            const x = x2 / 2;
            const y = y2 / 2;
            const turn = faceCentre(hall, x, y);
            list.push({
              seed,
              x,
              y,
              make: (rng) => hero(kind, rng, seed, () => ({ x, y, turn })),
            });
          }
        break;
      case "centre": {
        const seed = seedFor(room.seed, "hero", "centre");
        const x = (hall.x0 + hall.x1) / 2;
        list.push({
          seed,
          x,
          y: (hall.y0 + hall.y1) / 2,
          make: (rng) =>
            hero(kind, rng, seed, (variant) => ({
              x,
              y:
                (hall.y0 + hall.y1) / 2 -
                (FOOTPRINTS.hero[kind][variant]?.depth ?? 0) / 2 / CELL,
              turn: 2,
            })),
        });
        break;
      }
      case "set":
        // Stood by hand (`hangarHeroes` in `hangar.ts`): no candidate here.
        break;
    }
    return list.sort((a, b) => a.seed - b.seed || a.y - b.y || a.x - b.x);
  };

  const tryPlace = (kind: HeroKind): boolean => {
    // The ceiling gate (C7): a kind the room's ceiling does not clear.
    if (heroMinCeiling(kind) > room.ceiling + EPS) return false;
    for (const c of candidates(kind)) {
      const h = c.make(createRng(c.seed));
      if (fits(h)) {
        out.push(h);
        return true;
      }
    }
    return false;
  };

  // A pick (2.6f C7): the kind the roll gives from `left`; only when a
  // neighbour draws that kind raw, the same roll picks again from `left`
  // less every neighbour's kind, as far as `left` allows. When the
  // re-picked kind finds no place, the raw one is tried, so the skip
  // never empties a hall. Nothing is drawn again.
  const pickAndPlace = (
    roll: number,
    left: readonly (readonly [HeroKind, number])[],
  ) => {
    const raw = pickByRoll(roll, left);
    if (raw === null) return;
    if (!near.heroes.has(raw)) {
      tryPlace(raw);
      return;
    }
    const kind = pickByRoll(roll, skipNear(left, near.heroes)) ?? raw;
    if (!tryPlace(kind) && kind !== raw) tryPlace(raw);
  };
  // A solo draw (2.6f C8) is not tried when a neighbour with a lower seed
  // draws the same kind raw; its slot goes on to the pools.
  const solo = (kind: HeroKind) => !near.heroesBelow.has(kind);

  if (draws.slab && out.length < cap && solo("black-slab"))
    tryPlace("black-slab");
  if (draws.turret && out.length < cap && solo("turret")) tryPlace("turret");
  if (draws.block === true && out.length < cap && solo("question-block"))
    tryPlace("question-block");
  const pool: readonly (readonly [HeroKind, number])[] =
    HERO_POOLS[room.archetype];
  for (const pick of draws.picks) {
    if (out.length >= cap) break;
    if (!pick.take) continue;
    pickAndPlace(
      pick.roll,
      pool.filter(([k]) => !out.some((h) => h.kind === k)),
    );
  }
  // The any-archetype draw (C9): only a slot the pools left empty.
  const any = draws.any;
  if (any !== undefined && any.take && out.length < cap)
    pickAndPlace(
      any.roll,
      ANY_POOL.filter(([k]) => !out.some((h) => h.kind === k)),
    );
  return out.sort(HERO_ORDER);
}
