/**
 * The water cup's shape test.
 */

import { describe, it } from "vitest";

import { boxOfParts, expectBox, curioPartsOf } from "../../modelChecks";

describe("the water cup", () => {
  it("stands on its host in its size", () => {
    // Mutation caught: a wrong size.
    expectBox(boxOfParts(curioPartsOf("water-cup")), [0.08, 0.08], [0, 0.11]);
  });
});
