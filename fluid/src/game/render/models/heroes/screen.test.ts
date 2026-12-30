/**
 * The snow screen's shape test: it fills its envelope against the wall.
 */

import { describe, expect, it } from "vitest";

import { boxOfParts, expectBox, partsOf } from "../../modelChecks";

describe("the snow screen", () => {
  it("stands on the floor with its back to the wall", () => {
    // Mutation caught: a wrong size, or a box that reaches behind the wall plane.
    const box = boxOfParts(partsOf("snow-screen"));
    expectBox(box, [0.9, 0.6], [0, 1.1]);
    expect(box.d[0]).toBeGreaterThanOrEqual(-1e-6);
  });
});
