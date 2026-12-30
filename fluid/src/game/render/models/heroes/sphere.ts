/**
 * The sphere ship (0.43.0): it stands on a hangar pad, its hatch on `+d`.
 * A blockout for now: its footprint, its height and its blink bank.
 */

import type { HeroKind } from "../../../world/types";
import { heroBlockout, type HeroRecipe } from "./common";

/** This file's recipes. */
export const SPHERE_RECIPES = {
  "sphere-ship": heroBlockout,
} satisfies Record<Extract<HeroKind, "sphere-ship">, HeroRecipe>;
