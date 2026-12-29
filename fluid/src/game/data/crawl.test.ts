import { QueryClient } from "@tanstack/react-query";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { DomainListing, DomainSummary } from "../../api/domains";
import { crawlLines, loadCrawl } from "./crawl";

const api = vi.hoisted(() => ({ fetchDomains: vi.fn() }));
vi.mock("../../api/domains", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../../api/domains")>()),
  fetchDomains: api.fetchDomains,
}));

/** A row of the listing. */
const row = (name: string, more: Partial<DomainSummary> = {}) =>
  ({
    name,
    canonicalName: null,
    aliases: [],
    whenToUse: [],
    ...more,
  }) as unknown as DomainSummary;

const listing = (...domains: DomainSummary[]) =>
  ({ domains }) as unknown as DomainListing;

const ENG = row("eng", {
  aliases: ["engineering"],
  whenToUse: ["Route here for builds", "Also for CI"],
});
const PAY = row("pay", { whenToUse: ["Salaries, for the board alone"] });
const ALL = listing(PAY, ENG, row("x"));

describe("crawlLines", () => {
  it("gives the name and the routing bullets in capitals, by name and by alias", () => {
    // Mutation caught: the row looked up by its local name alone, or the
    // alias shown in place of the domain's name.
    const lines = ["ENG", "ROUTE HERE FOR BUILDS", "ALSO FOR CI"];
    expect(crawlLines(ALL, "eng")).toEqual(lines);
    expect(crawlLines(ALL, "engineering")).toEqual(lines);
  });

  it("shows the name the domain declares", () => {
    const declared = row("eng", { canonicalName: "Engine Room" });
    expect(crawlLines(listing(declared), "eng")).toEqual(["ENGINE ROOM"]);
    expect(crawlLines(listing(declared), "Engine Room")).toEqual([
      "ENGINE ROOM",
    ]);
  });

  it("never gives another domain's bullets", () => {
    // Mutation caught: the first row, or a row that nearly fits, taken for a
    // name the listing does not hold.
    for (const name of ["en", "ENG", "engineering2", "secret", ""])
      expect(crawlLines(ALL, name).join(" ")).toBe(name.toUpperCase());
    expect(crawlLines(ALL, "x")).toEqual(["X"]);
    // An alias two domains claim leads to neither.
    const both = listing(
      row("a", { aliases: ["old"], whenToUse: ["Of a"] }),
      row("b", { aliases: ["old"], whenToUse: ["Of b"] }),
    );
    expect(crawlLines(both, "old")).toEqual(["OLD"]);
  });

  it("gives the name alone without a listing, and nothing without a name", () => {
    expect(crawlLines(null, "eng")).toEqual(["ENG"]);
    expect(crawlLines(null, "")).toEqual([]);
  });
});

describe("loadCrawl", () => {
  afterEach(() => {
    api.fetchDomains.mockReset();
  });
  const client = () =>
    new QueryClient({ defaultOptions: { queries: { retry: false } } });

  it("reads the listing the station reads, once while it is fresh", async () => {
    // Mutation caught: a query of its own, which would ask again.
    api.fetchDomains.mockResolvedValue(ALL);
    const c = client();
    expect(await loadCrawl(c, "eng")).toEqual(crawlLines(ALL, "eng"));
    expect(await loadCrawl(c, "x")).toEqual(["X"]);
    expect(api.fetchDomains).toHaveBeenCalledTimes(1);
  });

  it("gives nothing when the listing cannot be read", async () => {
    // Mutation caught: the name alone, which would take the place of the
    // words a hatch already shows.
    api.fetchDomains.mockRejectedValue(new Error("down"));
    expect(await loadCrawl(client(), "eng")).toBeNull();
  });
});
