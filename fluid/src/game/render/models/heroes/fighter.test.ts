/**
 * The recruit's fighter's shape test: it fits its pad's envelope.
 */

import { describe, it } from "vitest";

import { boxOfParts, expectBox, partsOf } from "../../modelChecks";

describe("the recruit's fighter", () => {
  it("stands on its pad in its envelope", () => {
    // Mutation caught: a wrong size.
    expectBox(boxOfParts(partsOf("recruit-fighter")), [12.5, 12.5], [0, 3.6]);
  });
});
