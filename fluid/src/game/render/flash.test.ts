import { describe, expect, it } from "vitest";

import { TICK_HZ } from "../core/loop";
import {
  FLASH_FALL_S,
  FLASH_PAUSE_S,
  FLASH_PEAK,
  FLASH_PEAK_DARK,
  FLASH_RISE_S,
  FLASH_TINT,
  flashAt,
} from "./flash";

/** One tick of the loop, in seconds. */
const TICK_S = 1 / TICK_HZ;

/** Every millisecond from the shot to well after the flash. */
const TIMES = Array.from({ length: 2000 }, (_, i) => i / 1000);

describe("the flash", () => {
  it("keeps its numbers", () => {
    expect([FLASH_RISE_S, FLASH_FALL_S, FLASH_PEAK, FLASH_PAUSE_S]).toEqual([
      0.12, 0.9, 0.4, 3,
    ]);
    expect(FLASH_PEAK_DARK).toBe(0.2);
  });

  it("is the same pulse at the lower peak in a dark room", () => {
    // Mutations caught: the peak left at 0.4 in the dark, another length.
    expect(flashAt(FLASH_RISE_S, true)).toBeCloseTo(FLASH_PEAK_DARK, 9);
    for (const t of [-1, ...TIMES, 60])
      expect(flashAt(t, true)).toBeCloseTo(
        (flashAt(t) * FLASH_PEAK_DARK) / FLASH_PEAK,
        9,
      );
  });

  it("is a soft green", () => {
    const [r, g, b] = FLASH_TINT;
    expect(g).toBeGreaterThan(r + 0.2);
    expect(g).toBeGreaterThan(b + 0.2);
    for (const c of FLASH_TINT) expect(c).toBeGreaterThanOrEqual(0.25);
  });

  it("is nothing before the shot, at it and from 1.02 s on", () => {
    expect(flashAt(-0.1)).toBe(0);
    expect(flashAt(0)).toBe(0);
    for (const t of [1.02, 1.5, 60, Infinity]) expect(flashAt(t)).toBe(0);
    expect(flashAt(1)).toBeGreaterThan(0);
  });

  it("rises once to its peak and falls once", () => {
    // Mutations caught: two pulses, a rise that overshoots, a peak that is
    // never reached.
    expect(flashAt(FLASH_RISE_S)).toBeCloseTo(FLASH_PEAK, 9);
    for (const t of TIMES) {
      const [now, next] = [flashAt(t), flashAt(t + 0.001)];
      expect(now).toBeGreaterThanOrEqual(0);
      expect(now).toBeLessThanOrEqual(FLASH_PEAK);
      if (t + 0.001 <= FLASH_RISE_S) expect(next).toBeGreaterThanOrEqual(now);
      if (t >= FLASH_RISE_S) expect(next).toBeLessThanOrEqual(now);
    }
  });

  it("never steps more than 0.12 in a tick, wherever the tick falls", () => {
    // Mutation caught: a rise eased so hard that its middle jumps.
    for (const t of TIMES)
      expect(Math.abs(flashAt(t + TICK_S) - flashAt(t))).toBeLessThanOrEqual(
        0.12,
      );
  });

  it("starts and ends smoothly, the peak included", () => {
    // Mutation caught: a straight line up, which starts and turns with a jolt.
    const slope = (t: number) => (flashAt(t + 1e-4) - flashAt(t)) / 1e-4;
    const steepest = FLASH_PEAK / FLASH_RISE_S;
    for (const t of [0, FLASH_RISE_S - 1e-4, FLASH_RISE_S, 1.02 - 1e-4])
      expect(Math.abs(slope(t))).toBeLessThan(steepest * 0.05);
    for (const t of TIMES)
      expect(Math.abs(slope(t + 1e-4) - slope(t))).toBeLessThan(
        steepest * 0.01,
      );
  });
});
