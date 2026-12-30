/**
 * When the far thuds fall that ripple the water in the cup.
 *
 * Something heavy walks, far away: a run of a few slow steps, then a long
 * silence, then another run. It is all a function of the seconds in the room
 * and the cup's seed, so nothing is stored that could be played late: whoever
 * asks learns which thud was the last one and how long ago it fell
 * (`lastThud`), and from that how far its rings have died away (`ringPhase`).
 *
 * Every run has a minute of its own and starts somewhere in the first part of
 * it, so the last thud is found at once, however long the room is stood in.
 *
 * Pure: no picture, no sound and no session in here.
 */

import { createRng, seedFor } from "./core/seed";

/** Seconds between two thuds of a run. */
export const THUD_GAP_S = 1.4;

/** How long the rings stand after a thud. */
export const RING_S = 0.5;

/** The quiet before the first run can start, in seconds in the room. */
const FIRST_S = 8;

/**
 * From the earliest start of one run to that of the next, and how much later
 * than that a run may start, in seconds. With the length of a run this leaves
 * 41 to 68 s of quiet between two of them.
 */
const RUN_EVERY_S = 60;
const RUN_LATE_S = 12;

/** How many thuds a run has, at least and at most. */
const RUN_THUDS = [4, 6] as const;

/** A thud: its number, higher for every later one, and the seconds since it. */
export interface Thud {
  index: number;
  ago: number;
}

/** The last thud of run `n` at or before `t`, null when it has not begun. */
function thudOfRun(n: number, t: number, seed: number): Thud | null {
  if (n < 0) return null;
  const rng = createRng(seedFor(seed, "ripple", n));
  const start = FIRST_S + n * RUN_EVERY_S + rng.range(0, RUN_LATE_S);
  if (t < start) return null;
  const count = rng.int(...RUN_THUDS);
  const k = Math.min(count - 1, Math.floor((t - start) / THUD_GAP_S));
  return { index: n * RUN_THUDS[1] + k, ago: t - start - k * THUD_GAP_S };
}

/**
 * The last thud at or before `t` seconds in the room, null before the first:
 * runs of 4 to 6 thuds, over 40 s apart, from `seed`.
 */
export function lastThud(t: number, seed: number): Thud | null {
  const n = Math.floor((t - FIRST_S) / RUN_EVERY_S);
  return thudOfRun(n, t, seed) ?? thudOfRun(n - 1, t, seed);
}

/**
 * How far a thud's rings have died away `ago` seconds after it: 0..1, and 0
 * again when the water is flat.
 */
export function ringPhase(ago: number): number {
  const phase = ago / RING_S;
  return phase < 1 ? phase : 0;
}
