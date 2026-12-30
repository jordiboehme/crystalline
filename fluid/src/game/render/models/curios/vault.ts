/**
 * The flask that holds a chip, and the foam can, closed and opened (0.43.0).
 * Blockouts for now: their sizes and their blink bank.
 */

import type { CurioKind } from "../../../world/types";
import { curioBlockout, type CurioRecipe } from "./common";

/** This file's recipes. */
export const VAULT_RECIPES = {
  "chip-flask": curioBlockout,
  "foam-can": curioBlockout,
} satisfies Record<Extract<CurioKind, "chip-flask" | "foam-can">, CurioRecipe>;
