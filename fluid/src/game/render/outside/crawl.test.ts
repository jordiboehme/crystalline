import { describe, expect, it } from "vitest";

import { CRAWL_PERIOD_S, VANISH, crawl, crawlRows, crawlText } from "./crawl";
import { recordingContext } from "./recorder";
import { CUT_MARK } from "../../textFlow";

const LINES = ["ENG", "ROUTE HERE FOR BUILDS", "ALSO FOR CI"];

/** The words painted at `t`. */
const wordsAt = (t: number, lines: readonly string[]) => {
  const { ctx, calls } = recordingContext();
  crawl(ctx, t, lines);
  return calls.filter(([name]) => name === "fillText").map((c) => c[1]);
};

describe("crawlRows", () => {
  it("starts every row under the vanishing line, one under the other", () => {
    expect(VANISH).toBe(24);
    const rows = crawlRows(12, 0);
    expect(rows.map((r) => r.line)).toEqual([...Array(12).keys()]);
    rows.forEach((r, i) => {
      expect(r.y).toBeGreaterThan(VANISH);
      if (i > 0) expect(r.y).toBeGreaterThan(rows[i - 1]!.y);
    });
  });

  it("only rises and only shrinks, up to the end of its time", () => {
    // Mutation caught: a row that waits at one place, comes back, or grows.
    for (const count of [1, 5, 40]) {
      let before = crawlRows(count, 0);
      for (let t = 0.25; t < CRAWL_PERIOD_S; t += 0.25) {
        const now = crawlRows(count, t);
        now.forEach((r, i) => {
          expect(r.y).toBeLessThan(before[i]!.y);
          expect(r.scale).toBeLessThan(before[i]!.scale);
          expect(r.y).toBeGreaterThan(VANISH);
          expect(r.scale).toBeGreaterThan(0);
        });
        before = now;
      }
    }
  });

  it("starts again after 40 seconds", () => {
    expect(CRAWL_PERIOD_S).toBe(40);
    expect(crawlRows(7, 40)).toEqual(crawlRows(7, 0));
    expect(crawlRows(7, 53)).toEqual(crawlRows(7, 13));
  });

  it("gives no rows for no lines", () => {
    expect(crawlRows(0, 3)).toEqual([]);
  });
});

describe("the crawl", () => {
  it("shows every word it is given and no other", () => {
    // Mutation caught: a heading of its own, a bullet cut off or left out.
    const seen = new Set<unknown>();
    for (let t = 0; t < CRAWL_PERIOD_S; t += 0.5)
      for (const w of wordsAt(t, LINES)) seen.add(w);
    const rows = crawlText(LINES).filter((r) => r !== "");
    expect(seen).toEqual(new Set(rows));
    expect(rows.join(" ")).toBe(LINES.join(" "));
  });

  it("shows stars alone without a line", () => {
    expect(crawlText([])).toEqual([]);
    expect(wordsAt(5, [])).toEqual([]);
  });

  it("keeps a very long text to forty rows", () => {
    const long = Array.from({ length: 60 }, () => "MANY WORDS ABOUT THINGS");
    expect(crawlText(long)).toHaveLength(40);
  });

  it("marks where a long text is cut, and no other", () => {
    // Mutation caught: a cut with no sign of it, a mark on a blank row or
    // past the letters that fit, a mark on a text that ends by itself.
    const marked = (rows: string[]) => rows.filter((r) => r.endsWith(CUT_MARK));
    const long = Array.from({ length: 60 }, () => "MANY WORDS ABOUT THINGS");
    const rows = crawlText(long);
    expect(marked(rows)).toEqual([rows.at(-1)]);
    expect(rows.at(-1)!.length).toBeLessThanOrEqual(15);
    // Every bullet one row: row 40 would be the blank before the last one.
    const short = Array.from({ length: 30 }, (_, i) => `BULLET ${String(i)}`);
    const cut = crawlText(["ENG", ...short]);
    expect(cut.at(-1)).toBe(`BULLET 18${CUT_MARK}`);
    expect(marked(cut)).toHaveLength(1);
    expect(marked(crawlText(LINES))).toEqual([]);
    expect(marked(crawlText(["ENG", ...short.slice(0, 19)]))).toEqual([]);
  });
});
