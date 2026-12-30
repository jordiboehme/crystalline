/**
 * The snow screen (0.43.0): a tube set against a wall of the root deck.
 * A blockout for now: its footprint, its height and its blink bank.
 */

import type { HeroKind } from "../../../world/types";
import type { ScreenPane } from "../../screens/place";
import { heroBlockout, type HeroRecipe } from "./common";

/** The tube's glass, left of the middle as seen from in front. */
export const SNOW_PANE: ScreenPane = {
  a0: -0.37,
  a1: 0.13,
  h0: 0.6,
  h1: 0.98,
  d: 0.6,
};

/** This file's recipes. */
export const SCREEN_RECIPES = {
  "snow-screen": heroBlockout,
} satisfies Record<Extract<HeroKind, "snow-screen">, HeroRecipe>;
