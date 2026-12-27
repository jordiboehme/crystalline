/**
 * The big gun's flash: one soft pulse of one colour over the whole picture,
 * how strong it is by the time since the shot. The last pass of the
 * renderer mixes the picture with `FLASH_TINT` by it, after the tone map,
 * so the bloom never makes it brighter; the text of the HUD lies over the
 * canvas and stays as it is. The session hands the strength to each frame
 * and keeps the shots `FLASH_PAUSE_S` apart, so there is never more than
 * one pulse in that time.
 */

import type { V3 } from "./geometry";

/** How long the flash takes up and down, in seconds. */
export const FLASH_RISE_S = 0.12;
export const FLASH_FALL_S = 0.9;
/** How much of the picture the flash takes at its strongest. */
export const FLASH_PEAK = 0.4;
/**
 * The same in a dark room (a derelict one, or one gone dark), where the
 * green is so much brighter than the room that half of it is enough.
 */
export const FLASH_PEAK_DARK = 0.2;
/** How long after a shot the next one is possible, in seconds. */
export const FLASH_PAUSE_S = 3;
/** The flash's colour: a soft green. */
export const FLASH_TINT: V3 = [0.45, 0.95, 0.55];

/**
 * The part of the rise that is eased, at each of its ends. Short, so the
 * even middle is not much steeper than a straight line: a whole smoothstep
 * would step 0.14 in a tick, this stays under 0.12.
 */
const EASE = 0.15;

/** 0 to 1 over 0 to 1: an even climb with a short eased start and end. */
function climb(u: number): number {
  const slope = 1 / (1 - EASE);
  if (u < EASE) return (slope * u * u) / (2 * EASE);
  if (u > 1 - EASE) return 1 - (slope * (1 - u) * (1 - u)) / (2 * EASE);
  return slope * (u - EASE / 2);
}

/**
 * How strong the flash is `t` seconds after the shot, with a smooth start
 * and end: 0 to `FLASH_PEAK`, or to `FLASH_PEAK_DARK` in a `dark` room.
 */
export function flashAt(t: number, dark = false): number {
  if (t <= 0 || t >= FLASH_RISE_S + FLASH_FALL_S) return 0;
  const peak = dark ? FLASH_PEAK_DARK : FLASH_PEAK;
  if (t < FLASH_RISE_S) return peak * climb(t / FLASH_RISE_S);
  const u = (t - FLASH_RISE_S) / FLASH_FALL_S;
  return peak * (1 - u * u * (3 - 2 * u));
}
