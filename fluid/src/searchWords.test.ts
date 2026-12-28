import { describe, expect, it } from "vitest";

import { searchedAs } from "./searchWords";

describe("what a search says when it ran by words only", () => {
  it("says it for both modes that need meaning", () => {
    const said =
      "Searched by words only: search by meaning is not ready on this server yet.";
    expect(searchedAs("hybrid", "text")).toBe(said);
    expect(searchedAs("semantic", "text")).toBe(said);
  });

  it("says nothing when the asked mode ran, or none is known", () => {
    expect(searchedAs("hybrid", "hybrid")).toBeNull();
    expect(searchedAs("text", "text")).toBeNull();
    expect(searchedAs("hybrid", null)).toBeNull();
  });
});
