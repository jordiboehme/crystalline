import { describe, expect, it } from "vitest";

import {
  CALL_GAP_S,
  CALL_LAST_S,
  CALL_NOTE_S,
  FIVE_TONES,
} from "../../audio/signature";
import { paintingContext, recordingContext } from "./recorder";
import {
  DOME_PERIOD_S,
  LAMP_COLOURS,
  cubeShip,
  lightDome,
  litLamp,
} from "./space";

/** Which lamp colours are painted at `t`. */
const lampsAt = (t: number) => {
  const { ctx, calls } = recordingContext();
  lightDome(ctx, t);
  return LAMP_COLOURS.filter((c) =>
    calls.some((call) => call[1] === "fillStyle" && call[2] === c),
  );
};

describe("the light dome", () => {
  it("lights the lamp of a note when the note starts, and one at a time", () => {
    // Mutation caught: the lamps on a beat of their own, the order turned
    // round, a lamp that stays lit into the next note.
    expect(LAMP_COLOURS).toHaveLength(FIVE_TONES.length);
    FIVE_TONES.forEach((_, i) => {
      const start = i * (CALL_NOTE_S + CALL_GAP_S);
      const length = i === FIVE_TONES.length - 1 ? CALL_LAST_S : CALL_NOTE_S;
      for (const t of [start, start + length - 0.01]) {
        expect(litLamp(t)).toBe(i);
        expect(lampsAt(t)).toEqual([LAMP_COLOURS[i]]);
      }
      expect(litLamp(start + length + 0.01)).toBeNull();
      expect(lampsAt(start + length + 0.01)).toEqual([]);
    });
  });

  it("comes round again, and is dark in between", () => {
    expect(litLamp(5)).toBeNull();
    expect(litLamp(DOME_PERIOD_S - 0.01)).toBeNull();
    expect(litLamp(DOME_PERIOD_S)).toBe(0);
    expect(DOME_PERIOD_S).toBe(10);
  });
});

describe("the cube ship", () => {
  /** How wide the cube and its glow are at `t`. */
  const wide = (t: number) => {
    const { ctx, pixels } = paintingContext();
    cubeShip(ctx, t);
    const n = 128;
    let [min, max] = [n, 0];
    for (let i = 0; i < n * n; i++) {
      const [r, g, b] = [
        pixels[i * 3]!,
        pixels[i * 3 + 1]!,
        pixels[i * 3 + 2]!,
      ];
      if (g > r + 40 && g > b + 20) {
        min = Math.min(min, i % n);
        max = Math.max(max, i % n);
      }
    }
    return max - min;
  };

  it("comes closer for a minute and then holds", () => {
    const at = [0, 20, 40, 60].map(wide);
    expect(at).toEqual([...at].sort((a, b) => a - b));
    expect(at[3]! / at[0]!).toBeGreaterThan(2.5);
    expect(wide(90)).toBe(at[3]);
  });
});
