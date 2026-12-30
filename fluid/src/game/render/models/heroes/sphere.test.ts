/**
 * The sphere ship's shape test: it fits its pad's envelope.
 */

import { describe, it } from "vitest";

import { boxOfParts, expectBox, partsOf } from "../../modelChecks";

describe("the sphere ship", () => {
  it("stands on its pad in its envelope", () => {
    // Mutation caught: a wrong size.
    expectBox(boxOfParts(partsOf("sphere-ship")), [9, 9], [0, 7.3]);
  });
});
