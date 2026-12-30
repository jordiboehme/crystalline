/**
 * The recruit's fighter (0.43.0): it stands on a hangar pad, its nose on
 * `+d`.
 * A blockout for now: its footprint, its height and its blink bank.
 */

import type { HeroKind } from "../../../world/types";
import { heroBlockout, type HeroRecipe } from "./common";

/** This file's recipes. */
export const FIGHTER_RECIPES = {
  "recruit-fighter": heroBlockout,
} satisfies Record<Extract<HeroKind, "recruit-fighter">, HeroRecipe>;
