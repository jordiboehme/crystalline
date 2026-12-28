/** The order of checks and starts for several domains, without a page. */

import { describe, expect, it } from "vitest";

import type { ReflectionTakeoverPreview } from "../api/reflectionTakeover";
import { homeKey } from "../api/reflectionTakeover";
import {
  EMPTY_BATCH,
  batchReducer,
  canCheck,
  checkOf,
  groupsToConfirm,
  progressOf,
  sumOf,
  uncheckedCount,
} from "./takeoverBatch";
import type { Batch, BatchAction } from "./takeoverBatch";

const OLD = "https://old.example.com";
const OLDER = "https://older.example.com";
const THIRD = "https://third.example.com";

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
});
/** The list as the server gives it now: each domain with its old server. */
const lists = (homes: Record<string, string>): BatchAction => ({
  type: "listed",
  choosable: Object.entries(homes).map(([domain, home]) => ({ domain, home })),
  running: [],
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
    expect(groupsToConfirm(batch)).toMatchObject([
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
    expect(groupsToConfirm(done)).toMatchObject([
      { home: OLD, domains: ["c"] },
    ]);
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
  it("say how many files are set aside or too large for all their domains", () => {
    const checked = (
      domain: string,
      of: Partial<ReflectionTakeoverPreview>,
    ): BatchAction => ({
      type: "checked",
      domain,
      result: { state: "passed", preview: preview(of) },
    });
    const big = { path: "demo.mp4", bytes: 9 };
    const batch = after(
      pick("a", "b"),
      check("a", "b"),
      checked("a", { onlyHere: ["x"], differs: ["y", "z"], tooLarge: [big] }),
      checked("b", { differs: ["y"] }),
    );
    expect(groupsToConfirm(batch)).toEqual([
      { home: OLD, domains: ["a", "b"], setAside: 4, tooLarge: 1 },
    ]);
  });

  it("are confirmed one by one, by the home the check found", () => {
    const batch = after(
      pick("a", "b", "c"),
      check("a", "b", "c"),
      passed("a", OLDER),
      passed("b", `${OLD}/`),
      passed("c"),
    );
    expect(groupsToConfirm(batch)).toMatchObject([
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

describe("the sum of the selection", () => {
  it("counts what is ready, left out and not checked", () => {
    const batch = after(
      pick("a", "b", "c", "d"),
      check("a", "b", "c"),
      passed("a"),
      failed("b"),
      passed("c", null),
    );
    expect(sumOf(batch)).toEqual({
      selected: 4,
      ready: 1,
      leftOut: 2,
      unchecked: 1,
    });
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
    expect([...batch.followed.keys()]).toEqual(["a"]);
    expect(progressOf(batch)).toEqual({
      doing: "start",
      domain: "a",
      at: 1,
      of: 2,
    });
    expect(groupsToConfirm(batch)).toMatchObject([
      { home: OLDER, domains: ["c"] },
    ]);
    batch = batchReducer(batch, answered("a"));
    expect([...batch.followed.keys()]).toEqual(["a", "b"]);
    batch = batchReducer(batch, answered("b"));
    expect(progressOf(batch)).toBeNull();
    expect(batch.started).toBe(true);
  });

  it("count one that could not be sent as answered, and say why", () => {
    let batch = after(
      pick("a", "b"),
      check("a", "b"),
      passed("a"),
      passed("b"),
      start("a", "b"),
      { type: "answered", domain: "a", unsent: "unread" },
    );
    // Its old server stays known, for a row that has left the list.
    expect(batch.unsent.get("a")).toEqual({ why: "unread", home: OLD });
    // Its status is asked anew with the next start.
    expect([...batch.followed.keys()]).toEqual(["b"]);
    batch = batchReducer(batch, pick("a"));
    expect(batch.unsent.size).toBe(0);
  });

  it("carry the address each check read, not the first one of the form", () => {
    const batch = after(
      pick("a", "b"),
      check("a", "b"),
      passed("a", `${OLD}/`),
      passed("b"),
      start("a", "b"),
    );
    expect(batch.starts).toEqual([
      { domain: "a", home: `${OLD}/` },
      { domain: "b", home: OLD },
    ]);
  });

  it("of a second server wait for the ones of the first", () => {
    let batch = after(
      pick("a", "b", "c"),
      check("a", "b", "c"),
      passed("a", OLDER),
      passed("b"),
      passed("c"),
      start("b", "c"),
      start("a"),
    );
    expect(batch.starts.map((one) => one.domain)).toEqual(["b", "c", "a"]);
    batch = batchReducer(batch, answered("b"));
    expect(progressOf(batch)).toEqual({
      doing: "start",
      domain: "c",
      at: 2,
      of: 3,
    });
    batch = [answered("c"), answered("a")].reduce(batchReducer, batch);
    expect([...batch.followed]).toEqual([
      ["b", OLD],
      ["c", OLD],
      ["a", OLDER],
    ]);
  });

  it("stay in the row when the list drops their domain", () => {
    const batch = after(
      lists({ a: OLD, b: OLD }),
      pick("a", "b"),
      check("a", "b"),
      passed("a"),
      passed("b"),
      start("a", "b"),
      lists({}),
    );
    expect(batch.starts.map((one) => one.domain)).toEqual(["a", "b"]);
  });
});

describe("what the list says", () => {
  it("takes a domain out of the selection once it cannot be chosen", () => {
    const batch = after(pick("a", "b"), check("a", "b"), passed("a"), {
      type: "listed",
      choosable: [{ domain: "b", home: OLD }],
      running: [{ domain: "a", home: OLD }],
    });
    expect(batch.selected).toEqual(["b"]);
    expect([...batch.followed]).toEqual([["a", OLD]]);
  });

  it("changes nothing when there is nothing new", () => {
    const batch = after(lists({ a: OLD }), pick("a"));
    expect(batchReducer(batch, lists({ a: OLD }))).toBe(batch);
  });

  it("makes a check worthless when it names another home than before", () => {
    let batch = after(
      lists({ a: OLD, b: OLD }),
      pick("a", "b"),
      check("a", "b"),
      passed("a"),
      passed("b"),
      lists({ a: THIRD, b: OLD }),
    );
    expect(checkOf(batch, "a")).toEqual({ state: "moved" });
    expect(groupsToConfirm(batch)).toMatchObject([
      { home: OLD, domains: ["b"] },
    ]);
    batch = [check("a", "b"), passed("a", THIRD)].reduce(batchReducer, batch);
    expect(groupsToConfirm(batch)).toMatchObject([
      { home: THIRD, domains: ["a"] },
      { home: OLD, domains: ["b"] },
    ]);
  });

  it("does so for a check that was running when the home changed", () => {
    const batch = after(
      lists({ a: OLD }),
      pick("a"),
      check("a"),
      lists({ a: THIRD }),
      passed("a"),
    );
    expect(checkOf(batch, "a")).toEqual({ state: "moved" });
    expect(canCheck(batch)).toBe(true);
  });

  it("keeps a check that read a newer home than the list knows", () => {
    const batch = after(
      lists({ a: OLD }),
      pick("a"),
      check("a"),
      passed("a", THIRD),
      lists({ a: OLD }),
      lists({ a: `${OLD}/` }),
    );
    expect(groupsToConfirm(batch)).toMatchObject([
      { home: THIRD, domains: ["a"] },
    ]);
  });

  it("keeps a check when it catches up with the home the check read", () => {
    const seen = [lists({ a: OLD }), pick("a"), check("a")];
    // Before and after the answer of the check.
    const early = after(...seen, lists({ a: THIRD }), passed("a", THIRD));
    const late = after(...seen, passed("a", THIRD), lists({ a: `${THIRD}/` }));
    for (const batch of [early, late]) {
      expect(checkOf(batch, "a")).toMatchObject({ state: "passed" });
      expect(checkOf(batchReducer(batch, lists({ a: OLD })), "a")).toEqual({
        state: "moved",
      });
    }
  });

  it("brings a followed domain its new home with the next list", () => {
    const batch = after(
      lists({ a: OLD }),
      pick("a"),
      check("a"),
      passed("a"),
      start("a"),
      answered("a"),
    );
    expect(batch.followed.get("a")).toBe(OLD);
    expect(batchReducer(batch, lists({ a: THIRD })).followed.get("a")).toBe(
      THIRD,
    );
  });

  it("may name a domain like something every object has", () => {
    let batch = after(lists({ constructor: OLD }), pick("constructor"));
    expect(batch.followed.has("constructor")).toBe(false);
    expect(checkOf(batch, "constructor")).toBeUndefined();
    batch = batchReducer(batch, {
      type: "listed",
      choosable: [],
      running: [{ domain: "constructor", home: OLD }],
    });
    expect(batch.followed.get("constructor")).toBe(OLD);
  });
});

describe("a list without checks", () => {
  it("send starts domains that had no check", () => {
    const batch = after(
      lists({ a: OLD, b: OLDER, c: OLD }),
      pick("a", "b", "c"),
      {
        type: "send",
        starts: [
          { domain: "a", home: OLD },
          { domain: "b", home: OLDER },
        ],
      },
    );
    expect(batch.starts).toEqual([
      { domain: "a", home: OLD },
      { domain: "b", home: OLDER },
    ]);
    expect(batch.selected).toEqual(["c"]);
    expect([...batch.followed]).toEqual([["a", OLD]]);
    expect(progressOf(batch)).toEqual({
      doing: "start",
      domain: "a",
      at: 1,
      of: 2,
    });
  });

  it("sends a domain once, also when it is asked for again", () => {
    const send: BatchAction = {
      type: "send",
      starts: [{ domain: "a", home: OLD }],
    };
    expect(after(lists({ a: OLD }), pick("a"), send, send).starts).toHaveLength(
      1,
    );
  });
});
