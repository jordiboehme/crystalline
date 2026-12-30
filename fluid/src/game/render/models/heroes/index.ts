/**
 * The hero props' models: one mesh per hero kind, variant and look, built
 * in code with the modelling kit like every other model, and drawn
 * instanced like the props (`instances.ts`), in their own key space.
 *
 * A hero is built once at the origin, in `frameAt([0, 0, 0], 0)`, and every
 * instance of it is turned by its quarter turn and moved to its anchor on
 * the GPU, so a recipe is a pure function of kind, variant and look. Its
 * slot is its kind's blink bank (`HERO_BANK`), which its blinking lights
 * pulse with.
 *
 * A hero's moving parts (the police box's two door leaves, 2.6e C10) are
 * not in its instanced mesh: `buildHeroMovers` builds them as movers in
 * world space at the hero's anchor and turn, which `buildRoomMesh` hands
 * the renderer with the fixtures' movers. `buildHero` builds them in place
 * by default, so the model checks see the whole hero; `buildHeroMesh`
 * leaves them out. Two kinds move as a whole (`WHOLE_MOVERS`, the hoverboard
 * and the flying cloud): their one mover is the hero itself and their
 * instanced mesh is empty.
 *
 * The recipes live in batch files grouped by the parts they share:
 * `optics.ts`, `living.ts`, `workshop.ts` and `arcade.ts`, and the large ones
 * in `floaters.ts` (the three hovering heroes), `exhibits.ts`, `mechs.ts`,
 * `street.ts` and `gear.ts` (the turntable and the camera on their exhibit
 * pieces),
 * all built on `common.ts`; `walker.ts` holds the slab walker's recipe
 * alone, and `screen.ts`, `chest.ts`, `hanging.ts`, `chrome.ts`, `sphere.ts`
 * and `fighter.ts` hold the seven of 0.43.0. The hero test (`heroModels.test.ts`)
 * builds every kind and variant, places it at every turn the way the GPU does
 * and checks the envelope (its footprint and its top), that it reaches its
 * top, the winding, the triangle budget, that nothing glows in mid-air, that
 * no part floats clear of the floor (or of its lift, for a hovering hero), its
 * wall or another part, that the mesh rests exactly at its lift, that blinking
 * parts appear exactly in the kinds whose bank blinks, and, for a kind with a
 * catalogue surface, that a grid over it lands on a real upward face with its
 * headroom clear. What that grid does not reach (a shape only a kind's own
 * recipe carries, a seam, a chase order) is the per-batch tests' job, one file
 * per batch under `models/heroes/`.
 */

import { heroLift } from "../../../world/footprints";
import { HERO_CATALOGUE } from "../../../world/heroes";
import type { Hero, HeroKind } from "../../../world/types";
import { CELL } from "../../../world/units";
import { bankSlot } from "../../blink";
import { createBuilder, type MeshData } from "../../geometry";
import { createKit, frameAt } from "../../kit";
import type { Look } from "../../looks";
import {
  placedFrame,
  poseKey,
  surfaces,
  type KitAt,
  type Mover,
} from "../common";
import { ARCADE_RECIPES } from "./arcade";
import { CHEST_RECIPES } from "./chest";
import { CHROME_RECIPES } from "./chrome";
import { HERO_BANK, WHOLE_MOVERS, type HeroRecipe } from "./common";
import { EXHIBIT_RECIPES } from "./exhibits";
import { FIGHTER_RECIPES } from "./fighter";
import { FLOATER_RECIPES } from "./floaters";
import { GEAR_RECIPES } from "./gear";
import { HANGING_RECIPES } from "./hanging";
import { LIVING_RECIPES } from "./living";
import { MECH_RECIPES } from "./mechs";
import { OPTICS_RECIPES } from "./optics";
import { SCREEN_RECIPES } from "./screen";
import { SPHERE_RECIPES } from "./sphere";
import { STREET_RECIPES, boxLeafMovers } from "./street";
import { WALKER_RECIPES } from "./walker";
import { WORKSHOP_RECIPES } from "./workshop";

/** Every hero kind's recipe, whatever its batch. */
const RECIPES = {
  ...OPTICS_RECIPES,
  ...LIVING_RECIPES,
  ...WORKSHOP_RECIPES,
  ...ARCADE_RECIPES,
  ...FLOATER_RECIPES,
  ...EXHIBIT_RECIPES,
  ...MECH_RECIPES,
  ...STREET_RECIPES,
  ...WALKER_RECIPES,
  ...GEAR_RECIPES,
  ...SCREEN_RECIPES,
  ...CHEST_RECIPES,
  ...HANGING_RECIPES,
  ...CHROME_RECIPES,
  ...SPHERE_RECIPES,
  ...FIGHTER_RECIPES,
} satisfies Record<HeroKind, HeroRecipe>;

/**
 * Builds variant `variant` of a hero kind into the kits `kitAt` makes, in
 * `frameAt([0, 0, 0], 0)`: at the origin, facing north, as a hero on a
 * south wall looks into the room. With `movers` (the default) the kind's
 * moving parts are built in place, closed, so the mesh is the whole hero;
 * without, they are left to `buildHeroMovers`, which is everything for a
 * kind in `WHOLE_MOVERS`. Throws on a variant the
 * catalogue does not give the kind, as `heroFootprint` does: a generator
 * bug should not pass silently.
 */
export function buildHero(
  kitAt: KitAt,
  kind: HeroKind,
  variant: number,
  look: Look,
  movers = true,
): void {
  const variants = HERO_CATALOGUE[kind].variants;
  if (!Number.isInteger(variant) || variant < 0 || variant >= variants) {
    throw new Error(`buildHero: ${kind} has no variant ${String(variant)}`);
  }
  if (!movers && WHOLE_MOVERS.has(kind)) return;
  RECIPES[kind]({
    k: kitAt(frameAt([0, 0, 0], 0)),
    kitAt,
    s: surfaces(look),
    look,
    variant,
    kind,
    movers,
  });
}

/**
 * One hero kind's variant as its own mesh, in the look's colours, ready to
 * be drawn instanced: the renderer builds one per kind, variant and look
 * and places each instance by its turn and anchor. The kind's moving parts
 * are left out: `buildHeroMovers` builds them. Empty for a kind in
 * `WHOLE_MOVERS`.
 */
export function buildHeroMesh(
  kind: HeroKind,
  variant: number,
  look: Look,
): MeshData {
  const b = createBuilder();
  buildHero((f) => createKit(b, f), kind, variant, look, false);
  return b.build();
}

/**
 * The moving parts of the hero at `index` in `room.heroes`, as movers in
 * world space at its anchor and turn: a police box's two door leaves
 * (`boxLeafMovers`, keyed `boxKey(index)`), the whole hero as one `prop`
 * mover for a kind in `WHOLE_MOVERS`, nothing for every other kind.
 * Together with `buildHeroMesh` they make exactly the whole hero
 * `buildHero` builds.
 */
export function buildHeroMovers(
  hero: Hero,
  index: number,
  look: Look,
): Mover[] {
  if (hero.kind === "police-box") return boxLeafMovers(hero, index, look);
  return WHOLE_MOVERS.has(hero.kind) ? [wholeMover(hero, index, look)] : [];
}

/**
 * The hero at `index` as one mover, keyed `poseKey("heroes", index)`: its
 * pivot is its anchor at its lift, so a pose turns and shrinks it about its
 * own middle and moves it from where it hovers.
 */
function wholeMover(hero: Hero, index: number, look: Look): Mover {
  const b = createBuilder();
  const [x, z] = [hero.x * CELL, hero.y * CELL];
  buildHero(
    (f) => createKit(b, placedFrame(f, hero.turn, [x, 0, z])),
    hero.kind,
    hero.variant,
    look,
  );
  return {
    key: poseKey("heroes", index),
    part: "prop",
    fixture: -1,
    mesh: b.build(),
    axis: [0, 0, 0],
    travel: 0,
    pivot: [x, heroLift(hero.kind), z],
    rest: 1,
    swing: 0,
    bank: bankSlot(HERO_BANK[hero.kind]),
  };
}
