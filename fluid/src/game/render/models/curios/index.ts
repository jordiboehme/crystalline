/**
 * The curios' models (2.6b): one mesh per curio kind, variant and look,
 * built in code with the modelling kit like every other model, and drawn
 * instanced like the props and heroes (`instances.ts`), in their own key
 * space (`curio:<kind>:<variant>`).
 *
 * A curio is built once at the origin, in `frameAt([0, 0, 0], 0)`, centred
 * with its base at `h` 0 (the hovering drone from its lift, `CURIO_LIFT`),
 * and every instance of it is turned by its quarter turn and moved to its
 * anchor on the GPU, at the height of the surface it stands on, so a
 * recipe is a pure function of kind, variant and look. Its slot is its
 * kind's blink bank (`CURIO_BANK`), which its blinking lights pulse with.
 *
 * A curio's moving part (a lit sword's blade, the rings on the water in the
 * cup, a foam can's shell and what is in it) is not in its instanced mesh:
 * `buildCurioMovers` builds it as a mover in world space at the curio's
 * anchor, height and turn, which `buildRoomMesh` hands the renderer with the
 * heroes' movers. `buildCurio` builds it in place by default, so the model
 * checks see the whole curio; `buildCurioMesh` leaves it out.
 *
 * The recipes live in ten batch files on disjoint lists of kinds:
 * `gear.ts`, `retro.ts`, `keepsakes.ts`, `finds.ts`, `desktop.ts`,
 * `critters.ts`, `office.ts`, `figures.ts`, `vault.ts` and `cup.ts`, all built
 * on `common.ts`. The
 * curio test (`curioModels.test.ts`) builds every kind and variant, places
 * it at every turn on a surface the way the GPU does and checks the
 * envelope (its turned size and its top), that it reaches its top and
 * sits on its surface (the hovering drone from its lift), the winding, the
 * triangle budget, that nothing glows in mid-air, that no part floats
 * clear of its base or another part, and that blinking parts appear
 * exactly in the kinds whose bank blinks.
 */

import { CURIO_CATALOGUE } from "../../../world/curios";
import type { Curio, CurioKind } from "../../../world/types";
import { createBuilder, type MeshData } from "../../geometry";
import { createKit, frameAt } from "../../kit";
import type { Look } from "../../looks";
import { surfaces, type KitAt, type Mover } from "../common";
import type { CurioRecipe } from "./common";
import { CRITTER_RECIPES } from "./critters";
import { CUP_RECIPES, cupMovers } from "./cup";
import { DESKTOP_RECIPES } from "./desktop";
import { FIGURE_RECIPES } from "./figures";
import { FIND_RECIPES } from "./finds";
import { GEAR_RECIPES, bladeMovers } from "./gear";
import { KEEPSAKE_RECIPES } from "./keepsakes";
import { OFFICE_RECIPES } from "./office";
import { RETRO_RECIPES } from "./retro";
import { VAULT_RECIPES, canMovers } from "./vault";

/** Every curio kind's recipe, whatever its batch. */
const RECIPES = {
  ...GEAR_RECIPES,
  ...RETRO_RECIPES,
  ...KEEPSAKE_RECIPES,
  ...FIND_RECIPES,
  ...DESKTOP_RECIPES,
  ...CRITTER_RECIPES,
  ...OFFICE_RECIPES,
  ...FIGURE_RECIPES,
  ...VAULT_RECIPES,
  ...CUP_RECIPES,
} satisfies Record<CurioKind, CurioRecipe>;

/**
 * Builds variant `variant` of a curio kind into the kits `kitAt` makes, in
 * `frameAt([0, 0, 0], 0)`: centred on the origin, its base at `h` 0 (the
 * hovering drone from its lift) and its front towards `+d`. With `movers`
 * (the default) the kind's moving parts are built in place, so the mesh is
 * the whole curio; without, they are left to `buildCurioMovers`. Throws
 * `buildCurio: <kind> has no variant <n>` on a variant the catalogue does
 * not give the kind, as `buildHero` does: a generator bug should not pass
 * silently.
 */
export function buildCurio(
  kitAt: KitAt,
  kind: CurioKind,
  variant: number,
  look: Look,
  movers = true,
): void {
  const variants = CURIO_CATALOGUE[kind].variants;
  if (!Number.isInteger(variant) || variant < 0 || variant >= variants) {
    throw new Error(`buildCurio: ${kind} has no variant ${String(variant)}`);
  }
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
 * One curio kind's variant as its own mesh, in the look's colours, ready to
 * be drawn instanced: the renderer builds one per kind, variant and look
 * and places each instance by its turn, its anchor and its height. The
 * kind's moving parts are left out: `buildCurioMovers` builds them.
 */
export function buildCurioMesh(
  kind: CurioKind,
  variant: number,
  look: Look,
): MeshData {
  const b = createBuilder();
  buildCurio((f) => createKit(b, f), kind, variant, look, false);
  return b.build();
}

/**
 * The moving parts of the curio at `index` in `room.curios`, as movers in
 * world space at its anchor, height and turn: a lit light sword's blade
 * (`bladeMovers`), the water cup's rings (`cupMovers`) and the foam can's
 * shell and inside (`canMovers`, built shut), nothing for every
 * other kind and for the sword without a blade. Together with
 * `buildCurioMesh` they make exactly the whole curio `buildCurio` builds, the
 * can once it is open (`canPoses`).
 */
export function buildCurioMovers(
  curio: Curio,
  index: number,
  look: Look,
): Mover[] {
  switch (curio.kind) {
    case "light-sword":
      return bladeMovers(curio, index, look);
    case "foam-can":
      return canMovers(curio, index, look);
    case "water-cup":
      return cupMovers(curio, index, look);
    default:
      return [];
  }
}
