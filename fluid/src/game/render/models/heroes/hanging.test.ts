/**
 * The hanging figure's shape test: it spans its lift to its top.
 */

import { describe, it } from "vitest";

import { boxOfParts, expectBox, partsOf } from "../../modelChecks";

describe("the hanging figure", () => {
  it("hangs from 3.4 m up to 8.95 m, with nothing below", () => {
    // Mutation caught: the model built up from the floor.
    expectBox(boxOfParts(partsOf("hanging-eye")), [3.2, 3.2], [3.4, 8.95]);
  });
});
