import { describe, expect, it } from "vitest";

import { soloReason } from "./soloReason";

describe("soloReason", () => {
  it("says the access changed for 4401 and 4403", () => {
    expect(soloReason(4401)).toBe(
      "Editing solo. You no longer have access to live editing of this engram.",
    );
    expect(soloReason(4403)).toBe(soloReason(4401));
  });

  it("says the engram was deleted for 4404", () => {
    expect(soloReason(4404)).toBe(
      "Editing solo. This engram was deleted on the server.",
    );
  });

  it("says the connection failed for anything else, with the code", () => {
    expect(soloReason(1006)).toBe(
      "Editing solo. The live connection failed (close code 1006).",
    );
  });

  it("says the connection failed when no socket ever closed", () => {
    expect(soloReason(null)).toBe(
      "Editing solo. The live connection could not be opened.",
    );
  });
});
