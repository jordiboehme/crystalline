/** The order of checks and starts for several domains, without a page. */

import { describe, expect, it } from "vitest";

import type { ReflectionTakeoverPreview } from "../api/reflectionTakeover";
import { homeKey } from "../api/reflectionTakeover";
import {
  EMPTY_BATCH,
  batchReducer,
  checkOf,
  groupsToConfirm,
  progressOf,
  uncheckedCount,
} from "./takeoverBatch";
import type { Batch, BatchAction } from "./takeoverBatch";

const OLD = "https://old.example.com";
const OLDER = "https://older.example.com";

function preview(
  overrides: Partial<ReflectionTakeoverPreview> = {},
): ReflectionTakeoverPreview {
  return {
    mode: "take_over",
    home: OLD,
    newHome: "https://new.example.com",
    evolveMoves: false,
    evolveHome: null,
    backupAt: null,
    files: 1,
    onlyHere: [],
    differs: [],
    tooLarge: [],
    direct: false,
    ...overrides,
  };
}

function after(...actions: BatchAction[]): Batch {
  return actions.reduce(batchReducer, EMPTY_BATCH);
}

const pick = (...domains: string[]): BatchAction => ({
  type: "select",
  domains,
  on: true,
});
const drop = (...domains: string[]): BatchAction => ({
  type: "select",
  domains,
  on: false,
});
const check = (...order: string[]): BatchAction => ({ type: "check", order });
const passed = (domain: string, home: string | null = OLD): BatchAction => ({
  type: "checked",
  domain,
  result: { state: "passed", preview: preview({ home }) },
});
const failed = (domain: string): BatchAction => ({
  type: "checked",
  domain,
  result: { state: "failed", error: new Error("no backup") },
});
const start = (...domains: string[]): BatchAction => ({
  type: "start",
  domains,
  home: OLD,
});
const answered = (domain: string): BatchAction => ({
  type: "answered",
  domain,
});

describe("the checks", () => {
  it("run one after another in the order of the page", () => {
    let batch = after(pick("c", "a", "b"), check("a", "b", "c"));
    expect(batch.checking?.domain).toBe("a");
    expect(checkOf(batch, "b")).toBe("waiting");
    expect(progressOf(batch)).toEqual({
      doing: "check",
      domain: "a",
      at: 1,
      of: 3,
    });
    batch = batchReducer(batch, failed("a"));
    expect(batch.checking?.domain).toBe("b");
    expect(progressOf(batch)).toMatchObject({ at: 2, of: 3 });
    batch = [passed("b"), passed("c")].reduce(batchReducer, batch);
    expect(batch.checking).toBeNull();
    expect(progressOf(batch)).toBeNull();
    // The failed one is out and holds nothing up.
    expect(uncheckedCount(batch)).toBe(0);
    expect(groupsToConfirm(batch)).toEqual([
      { home: OLD, domains: ["b", "c"] },
    ]);
  });

  it("are kept while the selection keeps the domain, and repeated otherwise", () => {
    let batch = after(pick("a"), check("a"), passed("a"), pick("b"));
    expect(groupsToConfirm(batch)).toEqual([]);
    expect(uncheckedCount(batch)).toBe(1);
    batch = batchReducer(batch, check("a", "b"));
    expect(batch.checking?.domain).toBe("b");
    batch = [passed("b"), drop("a"), pick("a")].reduce(batchReducer, batch);
    expect(uncheckedCount(batch)).toBe(1);
    expect(checkOf(batch, "a")).toBeUndefined();
  });

  it("go on through a changed selection", () => {
    const running = after(pick("a", "b", "c"), check("a", "b", "c"));
    const without = [drop("a", "b")].reduce(batchReducer, running);
    // One that runs cannot be called back; one that waits is left out.
    expect(without.checking?.domain).toBe("a");
    const next = batchReducer(without, passed("a"));
    expect(checkOf(next, "a")).toBeUndefined();
    expect(next.checking?.domain).toBe("c");

    // Taken back in while it runs, its answer counts.
    const back = [pick("a"), passed("a")].reduce(batchReducer, without);
    expect(checkOf(back, "a")).toMatchObject({ state: "passed" });
  });

  it("run again after a failure only", () => {
    const batch = after(
      pick("a", "b"),
      check("a", "b"),
      passed("a"),
      failed("b"),
      check("a", "b"),
    );
    expect(batch.checking?.domain).toBe("b");
    expect(checkOf(batch, "a")).toMatchObject({ state: "passed" });
  });

  it("leave out what has its home here, or nowhere, by now", () => {
    const batch = after(pick("a", "b", "c"), check("a", "b", "c"), {
      type: "checked",
      domain: "a",
      result: { state: "passed", preview: preview({ mode: "restore" }) },
    });
    const done = [passed("b", null), passed("c")].reduce(batchReducer, batch);
    expect(groupsToConfirm(done)).toEqual([{ home: OLD, domains: ["c"] }]);
  });

  it("do not start while a start is on its way", () => {
    let batch = after(pick("a"), check("a"), passed("a"), start("a"));
    batch = [pick("b"), check("b")].reduce(batchReducer, batch);
    expect(batch.checking).toBeNull();
    expect(checkOf(batch, "b")).toBe("waiting");
    batch = batchReducer(batch, answered("a"));
    expect(batch.checking?.domain).toBe("b");
  });
});

describe("the old servers", () => {
  it("are confirmed one by one, by the home the check found", () => {
    const batch = after(
      pick("a", "b", "c"),
      check("a", "b", "c"),
      passed("a", OLDER),
      passed("b", `${OLD}/`),
      passed("c"),
    );
    expect(groupsToConfirm(batch)).toEqual([
      { home: OLDER, domains: ["a"] },
      { home: `${OLD}/`, domains: ["b", "c"] },
    ]);
  });

  it.each([
    [` ${OLD}/ `, true],
    ["https://OLD.example.com", true],
    ["old.example.com", false],
    ["http://old.example.com", false],
    ["https://old.example.com/other", false],
    ["https://old.example.co", false],
    ["", false],
  ])("compare %j as a person expects", (typed, same) => {
    expect(homeKey(typed) === homeKey(OLD)).toBe(same);
  });
});

describe("the starts", () => {
  it("go one after another, and leave the selection", () => {
    let batch = after(
      pick("a", "b", "c"),
      check("a", "b", "c"),
      passed("a"),
      passed("b"),
      passed("c", OLDER),
      start("a", "b"),
    );
    expect(batch.selected).toEqual(["c"]);
    expect(batch.starts.map((one) => one.domain)).toEqual(["a", "b"]);
    // Only the one whose turn it is asks the server.
    expect(Object.keys(batch.followed)).toEqual(["a"]);
    expect(progressOf(batch)).toEqual({
      doing: "start",
      domain: "a",
      at: 1,
      of: 2,
    });
    expect(groupsToConfirm(batch)).toEqual([{ home: OLDER, domains: ["c"] }]);
    batch = batchReducer(batch, answered("a"));
    expect(Object.keys(batch.followed)).toEqual(["a", "b"]);
    batch = batchReducer(batch, answered("b"));
    expect(progressOf(batch)).toBeNull();
    expect(batch.started).toBe(true);
  });

  it("count one that could not be sent as answered, and say why", () => {
    let batch = after(pick("a", "b"), start("a", "b"), {
      type: "answered",
      domain: "a",
      unsent: "unread",
    });
    expect(batch.unsent).toEqual({ a: "unread" });
    // Its status is asked anew with the next start.
    expect(Object.keys(batch.followed)).toEqual(["b"]);
    batch = batchReducer(batch, pick("a"));
    expect(batch.unsent).toEqual({});
  });
});

describe("what the list says", () => {
  it("takes a domain out of the selection once it cannot be chosen", () => {
    const batch = after(pick("a", "b"), check("a", "b"), passed("a"), {
      type: "listed",
      choosable: ["b"],
      running: [{ domain: "a", home: OLD }],
    });
    expect(batch.selected).toEqual(["b"]);
    expect(batch.followed).toEqual({ a: OLD });
  });

  it("changes nothing when there is nothing new", () => {
    const batch = after(pick("a"));
    expect(
      batchReducer(batch, { type: "listed", choosable: ["a"], running: [] }),
    ).toBe(batch);
  });
});
