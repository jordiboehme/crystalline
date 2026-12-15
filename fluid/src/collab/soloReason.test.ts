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

  it("names a refused or a missing engram when a read after a 1006 says so", () => {
    expect(soloReason(1006, 403)).toBe(
      "Editing solo. You no longer have access to this engram.",
    );
    expect(soloReason(1006, 404)).toBe(
      "Editing solo. This engram was deleted.",
    );
    expect(soloReason(1006, 500)).toBe(soloReason(1006));
    expect(soloReason(1006, null)).toBe(soloReason(1006));
  });
});
