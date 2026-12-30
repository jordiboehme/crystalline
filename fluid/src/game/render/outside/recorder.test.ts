import { describe, expect, it } from "vitest";

import { paintingContext } from "./recorder";

/** The box of what was painted on a black canvas, in pixels; null for nothing. */
function painted(draw: (ctx: CanvasRenderingContext2D) => void) {
  const side = 64;
  const { ctx, pixels } = paintingContext(1, side);
  ctx.fillStyle = "#ffffff";
  draw(ctx);
  const [xs, ys]: [number[], number[]] = [[], []];
  for (let i = 0; i < side * side; i++)
    if (pixels[3 * i] === 255) {
      xs.push(i % side);
      ys.push(Math.floor(i / side));
    }
  if (xs.length === 0) return null;
  return {
    x: [Math.min(...xs), Math.max(...xs) + 1],
    y: [Math.min(...ys), Math.max(...ys) + 1],
  };
}

describe("the painting context's words", () => {
  it("are painted without a widest width too, and never wider than one", () => {
    // Mutation caught: a width of NaN, which paints nothing, so that no check
    // sees words that come and go.
    const words = (width?: number) =>
      painted((ctx) => {
        ctx.font = "bold 12px Arial, sans-serif";
        ctx.textAlign = "center";
        ctx.fillText("FOUR", 32, 40, width);
      });
    expect(words()).toEqual({ x: [14, 50], y: [31, 40] });
    expect(words(20)).toEqual({ x: [22, 42], y: [31, 40] });
  });

  it("take the size of their font and stand where they are aligned", () => {
    // Mutation caught: every font taken for one of 12 pixels, or every word
    // for a centred one.
    const at = (align: CanvasTextAlign) =>
      painted((ctx) => {
        ctx.font = "16px monospace";
        ctx.textAlign = align;
        ctx.fillText("AB", 30, 40);
      })?.x;
    expect(at("center")).toEqual([18, 42]);
    for (const left of ["left", "start"] as const)
      expect(at(left)).toEqual([30, 54]);
    for (const right of ["right", "end"] as const)
      expect(at(right)).toEqual([6, 30]);
  });

  it("go back to their font and alignment with restore", () => {
    const x = painted((ctx) => {
      ctx.font = "16px monospace";
      ctx.save();
      ctx.font = "8px monospace";
      ctx.textAlign = "right";
      ctx.restore();
      ctx.fillText("AB", 30, 40);
    })?.x;
    expect(x).toEqual([30, 54]);
  });

  it("throw at a font, an alignment or a baseline it does not know", () => {
    // Mutation caught: a guess, which would check another picture than the
    // one on the screen.
    const words = (settings: Record<string, string>) => () =>
      painted((ctx) => {
        Object.assign(ctx, settings);
        ctx.fillText("AB", 30, 40);
      });
    expect(words({ font: "1.5em serif" })).toThrow("no font size");
    expect(words({ textAlign: "justify" })).toThrow("no alignment");
    expect(words({ textBaseline: "middle" })).toThrow("no baseline");
    expect(words({ font: "bold 10.5px serif" })).not.toThrow();
  });
});
