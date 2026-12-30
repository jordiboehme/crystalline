/**
 * The water cup (0.43.0).
 * Blockouts for now: their sizes and their blink bank.
 */

import type { CurioKind } from "../../../world/types";
import { curioBlockout, type CurioRecipe } from "./common";

/** This file's recipes. */
export const CUP_RECIPES = {
  "water-cup": curioBlockout,
} satisfies Record<Extract<CurioKind, "water-cup">, CurioRecipe>;
