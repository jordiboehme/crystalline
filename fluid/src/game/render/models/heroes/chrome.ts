/**
 * The steel skeleton and the arm in its case (0.43.0).
 * A blockout for now: its footprint, its height and its blink bank.
 */

import type { HeroKind } from "../../../world/types";
import { heroBlockout, type HeroRecipe } from "./common";

/** This file's recipes. */
export const CHROME_RECIPES = {
  "steel-skeleton": heroBlockout,
  "arm-case": heroBlockout,
} satisfies Record<
  Extract<HeroKind, "steel-skeleton" | "arm-case">,
  HeroRecipe
>;
