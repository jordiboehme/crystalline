/**
 * The snow screen (0.43.0): a tube set against a wall of the root deck.
 * A blockout for now: its footprint, its height and its blink bank.
 */

import type { HeroKind } from "../../../world/types";
import { heroBlockout, type HeroRecipe } from "./common";

/** This file's recipes. */
export const SCREEN_RECIPES = {
  "snow-screen": heroBlockout,
} satisfies Record<Extract<HeroKind, "snow-screen">, HeroRecipe>;
