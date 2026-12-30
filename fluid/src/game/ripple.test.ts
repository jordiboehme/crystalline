import { describe, expect, it } from "vitest";

import { RING_S, THUD_GAP_S, ringPhase, thudAt } from "./ripple";

const SEEDS = [0, 1, 7, 42, 90210, 123456789];
/** The step the times are read at, in seconds: finer than a frame. */
const STEP = 0.01;

/** When each thud of the first `seconds` falls, by its index. */
function thuds(seed: number, seconds = 600): number[] {
  const at: number[] = [];
  for (let i = 0; i * STEP < seconds; i++) {
    const n = thudAt(i * STEP, seed);
    if (n === at.length) at.push(i * STEP);
    else if (n !== at.length - 1)
      throw new Error(`thud ${String(n)} at ${String(i * STEP)}`);
  }
  return at;
}

/** The thuds in runs: a new one wherever the pause is longer than a gap. */
function runs(at: readonly number[]): number[][] {
  const out: number[][] = [];
  for (const t of at) {
    const last = out.at(-1);
    if (last !== undefined && t - last.at(-1)! < 5) last.push(t);
    else out.push([t]);
  }
  return out;
}

describe("the far thuds", () => {
  it("gives the same answer for the same time and seed, in any order", () => {
    // Mutation caught: a generator that keeps its state between two calls.
    for (const seed of SEEDS) {
      const times = [300, 12, 77.7, 12, 300];
      const first = times.map((t) => [thudAt(t, seed), ringPhase(t, seed)]);
      expect(times.map((t) => [thudAt(t, seed), ringPhase(t, seed)])).toEqual(
        first,
      );
      expect(first[0]).toEqual(first[4]);
    }
    expect(new Set(SEEDS.map((s) => thuds(s, 60)[0])).size).toBeGreaterThan(3);
  });

  it("is silent for the first 8 s in a room, and not for much longer", () => {
    for (const seed of SEEDS) {
      expect(thudAt(-1, seed)).toBe(-1);
      expect(thudAt(7.99, seed)).toBe(-1);
      expect(ringPhase(7.99, seed)).toBe(0);
      expect(thudAt(21, seed)).toBeGreaterThanOrEqual(0);
    }
  });

  it("falls in runs of 4 to 6, evenly, with 40 to 70 s between two runs", () => {
    // Mutation caught: a run of another length, an uneven step, or a pause
    // counted from the run's start.
    const lengths = new Set<number>();
    for (const seed of SEEDS) {
      const all = runs(thuds(seed)).slice(0, -1);
      expect(all.length).toBeGreaterThan(4);
      all.forEach((run, i) => {
        lengths.add(run.length);
        expect(run.length).toBeGreaterThanOrEqual(4);
        expect(run.length).toBeLessThanOrEqual(6);
        for (let k = 1; k < run.length; k++)
          expect(Math.abs(run[k]! - run[k - 1]! - THUD_GAP_S)).toBeLessThan(
            2 * STEP,
          );
        const before = all[i - 1]?.at(-1);
        if (before === undefined) return;
        expect(run[0]! - before).toBeGreaterThanOrEqual(40 - STEP);
        expect(run[0]! - before).toBeLessThanOrEqual(70 + STEP);
      });
    }
    expect([...lengths].sort()).toEqual([4, 5, 6]);
  });

  it("lets the rings die away in their time and keeps the water flat until the next thud", () => {
    // Mutation caught: rings that stand on, jump back, or never reach their end.
    for (const seed of SEEDS)
      for (const t of thuds(seed, 90)) {
        let last = 0;
        for (let s = 0.02; s < RING_S - 0.02; s += 0.02) {
          const phase = ringPhase(t + s, seed);
          expect(phase).toBeGreaterThan(last);
          expect(phase).toBeLessThanOrEqual(1);
          last = phase;
        }
        expect(last).toBeGreaterThan(0.85);
        for (let s = RING_S; s < THUD_GAP_S - 0.02; s += 0.05)
          expect(ringPhase(t + s, seed)).toBe(0);
      }
  });
});
