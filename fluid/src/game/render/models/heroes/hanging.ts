/**
 * The hanging figure (0.43.0): it hangs from a hangar's ceiling over the
 * aisle between the pads, from its lift up to its top.
 * A blockout for now: its footprint, its height and its blink bank.
 */

import type { HeroKind } from "../../../world/types";
import { heroBlockout, type HeroRecipe } from "./common";

/** This file's recipes. */
export const HANGING_RECIPES = {
  "hanging-eye": heroBlockout,
} satisfies Record<Extract<HeroKind, "hanging-eye">, HeroRecipe>;
