/**
 * The gold chest (0.43.0): variant 0 stands bare, variant 1 in its crate.
 * A blockout for now: its footprint, its height and its blink bank.
 */

import type { HeroKind } from "../../../world/types";
import { heroBlockoutTo, heroHalf, type HeroRecipe } from "./common";

/**
 * How high the bare chest reaches, in metres: lower than the crate, whose
 * top is the kind's catalogue top.
 */
export const BARE_CHEST_TOP = 0.98;

const goldChest: HeroRecipe = (r) => {
  heroBlockoutTo(
    r,
    r.variant === 0 ? BARE_CHEST_TOP : heroHalf(r.kind, r.variant).top,
  );
};

/** This file's recipes. */
export const CHEST_RECIPES = {
  "gold-chest": goldChest,
} satisfies Record<Extract<HeroKind, "gold-chest">, HeroRecipe>;
