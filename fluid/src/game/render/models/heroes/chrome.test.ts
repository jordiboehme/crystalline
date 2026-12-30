/**
 * The chrome kinds' shape tests: the skeleton and the arm's case.
 */

import { describe, it } from "vitest";

import { boxOfParts, expectBox, partsOf } from "../../modelChecks";

describe("the chrome heroes", () => {
  it("stand on the floor in their envelopes", () => {
    // Mutation caught: one kind built with the other's size.
    expectBox(boxOfParts(partsOf("steel-skeleton")), [0.8, 0.5], [0, 1.85]);
    expectBox(boxOfParts(partsOf("arm-case")), [0.5, 0.5], [0, 1.75]);
  });
});
