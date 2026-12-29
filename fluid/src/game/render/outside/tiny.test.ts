import { describe, expect, it } from "vitest";

import { paintingContext } from "./recorder";
import { circuitLand, giantEye, marble, snowGlobe } from "./tiny";
import type { Ctx } from "./brush";

const at = (draw: (ctx: Ctx, t: number) => void, t: number) => {
  const { ctx, pixels } = paintingContext();
  draw(ctx, t);
  return [...pixels];
};

describe("the views in which the station is small", () => {
  it.each([
    ["the eye looks about", giantEye],
    ["the marble's stars turn", marble],
    ["the snow falls", snowGlobe],
    ["the sparks run", circuitLand],
  ])("%s", (_, draw) => {
    // Mutation caught: a view that ignores the time.
    expect(at(draw, 1)).not.toEqual(at(draw, 2));
  });

  it("the eye blinks now and then, and only for a moment", () => {
    // The black of the pupil is there or not.
    const open = (t: number) => {
      const p = at(giantEye, t);
      return p.some((v, i) => i % 3 === 0 && v === 6 && p[i + 1] === 9);
    };
    const shut = Array.from({ length: 14 * 12 }, (_, i) => i / 12).filter(
      (t) => !open(t),
    );
    expect(shut.length).toBeGreaterThan(0);
    expect(shut.length).toBeLessThan(10);
  });
});
