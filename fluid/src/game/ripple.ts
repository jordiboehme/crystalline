/**
 * When the far thuds fall that ripple the water in the cup.
 *
 * Something heavy walks, far away: a run of a few slow steps, then a long
 * silence, then another run. It is all a function of the seconds in the room
 * and the cup's seed, so nothing is stored that could be played late: whoever
 * asks learns which thud was the last one (`thudAt`) and how far its rings
 * have died away (`ringPhase`).
 *
 * Pure: no picture, no sound and no session in here.
 */

import { createRng, seedFor } from "./core/seed";

/** Seconds between two thuds of a run. */
export const THUD_GAP_S = 1.4;

/** How long the rings stand after a thud. */
export const RING_S = 0.5;

/** The quiet before the first run in a room, in seconds: at least and at most. */
const FIRST_S = [8, 20] as const;

/** How many thuds a run has, at least and at most. */
const RUN_THUDS = [4, 6] as const;

/** From a run's last thud to the next run's first, in seconds. */
const QUIET_S = [40, 70] as const;

/** The last thud at or before `t`: its index and when it fell. Null before the first. */
function lastThud(
  t: number,
  seed: number,
): { index: number; at: number } | null {
  const rng = createRng(seedFor(seed, "ripple"));
  let last: { index: number; at: number } | null = null;
  let first = 0;
  let start = rng.range(...FIRST_S);
  while (start <= t) {
    const count = rng.int(...RUN_THUDS);
    const k = Math.min(count - 1, Math.floor((t - start) / THUD_GAP_S));
    last = { index: first + k, at: start + k * THUD_GAP_S };
    first += count;
    start += (count - 1) * THUD_GAP_S + rng.range(...QUIET_S);
  }
  return last;
}

/**
 * The index of the last thud at or before `t` seconds in the room, or -1.
 * Runs of 4 to 6 thuds, 40 to 70 s apart, from `seed`.
 */
export function thudAt(t: number, seed: number): number {
  return lastThud(t, seed)?.index ?? -1;
}

/**
 * 0 when the water is flat, else 0..1: how far the last thud's rings have
 * died away.
 */
export function ringPhase(t: number, seed: number): number {
  const last = lastThud(t, seed);
  if (last === null) return 0;
  const phase = (t - last.at) / RING_S;
  return phase < 1 ? phase : 0;
}
