import { describe, expect, it } from "vitest";

import { rankedBy, searchedAs } from "./searchWords";

describe("what a search says when it ran by words only", () => {
  it("says it for both modes that need meaning", () => {
    const said =
      "Searched by words only. Search by meaning is not available right now.";
    expect(searchedAs("hybrid", "text")).toBe(said);
    expect(searchedAs("semantic", "text")).toBe(said);
  });

  it("says nothing when the asked mode ran, or none is known", () => {
    expect(searchedAs("hybrid", "hybrid")).toBeNull();
    expect(searchedAs("text", "text")).toBeNull();
    expect(searchedAs("hybrid", null)).toBeNull();
  });
});

describe("what a search was ranked by", () => {
  it("says it in plain words, whatever mode ran", () => {
    expect(rankedBy("hybrid")).toBe("ranked by words and meaning");
    expect(rankedBy("text")).toBe("ranked by words");
    expect(rankedBy("semantic")).toBe("ranked by meaning");
    // As the mode control calls it.
    expect(rankedBy("title")).toBe("ranked by title");
  });
});
