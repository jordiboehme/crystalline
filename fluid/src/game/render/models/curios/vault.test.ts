/**
 * The vault curios' shape tests: the flask and the can, closed and opened.
 */

import { describe, it } from "vitest";

import { boxOfParts, expectBox, curioPartsOf } from "../../modelChecks";

describe("the vault curios", () => {
  it("stand on their host in their sizes, the opened can the taller", () => {
    // Mutation caught: the can's two variants built to one height.
    expectBox(boxOfParts(curioPartsOf("chip-flask")), [0.14, 0.1], [0, 0.22]);
    expectBox(boxOfParts(curioPartsOf("foam-can", 0)), [0.07, 0.07], [0, 0.19]);
    expectBox(boxOfParts(curioPartsOf("foam-can", 1)), [0.07, 0.07], [0, 0.26]);
  });
});
