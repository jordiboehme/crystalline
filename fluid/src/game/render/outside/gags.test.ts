import { describe, expect, it } from "vitest";

import { textRows } from "../models/heroes/pixels";
import { MARKS } from "../models/marks";
import type { Ctx } from "./brush";
import { brickWall, garden, mirror, paintedSky, theEnd } from "./gags";
import { recordingContext } from "./recorder";

const callsOf = (draw: (ctx: Ctx, t: number) => void, t: number) => {
  const { ctx, calls } = recordingContext();
  draw(ctx, t);
  return calls;
};

describe("the jokes", () => {
  it("hold still where nothing moves, and move where something does", () => {
    for (const draw of [brickWall, mirror, paintedSky])
      expect(callsOf(draw, 0)).toEqual(callsOf(draw, 5));
    for (const draw of [garden, theEnd])
      expect(callsOf(draw, 0)).not.toEqual(callsOf(draw, 1));
  });

  it("set the card's words from the marks, cell for cell", () => {
    // Mutation caught: a card with words of its own, or cut at its edge.
    const calls = callsOf(theEnd, 0);
    const lit = textRows(MARKS.endCard).join("").replaceAll(".", "").length;
    const ink = calls.findIndex(
      (c) => c[1] === "fillStyle" && c[2] === "#1c1824",
    );
    const cells = calls.slice(ink).filter(([name]) => name === "fillRect");
    expect(cells).toHaveLength(lit);
    // Every cell is inside the round view.
    for (const [, x, y, w, h] of cells as [string, ...number[]][])
      for (const [a, b] of [
        [x, y],
        [x! + w!, y! + h!],
      ] as [number, number][])
        expect(Math.hypot(a - 64, b - 64)).toBeLessThan(60);
  });
});
