/**
 * The gold chest's shape tests: the bare chest and the crated one.
 */

import { describe, expect, it } from "vitest";

import { boxOfParts, expectBox, partsOf } from "../../modelChecks";
import { BARE_CHEST_TOP } from "./chest";

describe("the gold chest", () => {
  it("stands bare at its own lower top, and crated at the full one", () => {
    // Mutation caught: both variants built to the catalogue top, or swapped.
    expect(BARE_CHEST_TOP).toBe(0.98);
    expectBox(
      boxOfParts(partsOf("gold-chest", 0)),
      [2.2, 0.95],
      [0, BARE_CHEST_TOP],
    );
    expectBox(boxOfParts(partsOf("gold-chest", 1)), [1.8, 1.25], [0, 1.3]);
  });
});
