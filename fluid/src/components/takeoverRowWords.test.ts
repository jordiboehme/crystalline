/** What the closed row of one domain says in one chip and one short fact. */

import { describe, expect, it } from "vitest";

import type {
  ReflectionTakeover,
  ReflectionTakeoverPreview,
} from "../api/reflectionTakeover";
import { countsOf, lineOf } from "./takeoverRowWords";
import type { LineState } from "./takeoverRowWords";
import { stepWords } from "./takeoverWords";

const OLD = "https://old.example.com";

const TAKEOVER: ReflectionTakeover = {
  step: "none",
  mode: "take_over",
  refusal: null,
  number: null,
  url: null,
  oldHome: OLD,
  files: 0,
  setAside: null,
  finishedAt: null,
  lastError: null,
  nextTry: null,
  canCancel: false,
};
const PREVIEW: ReflectionTakeoverPreview = {
  mode: "take_over",
  home: OLD,
  newHome: "https://new.example.com",
  evolveMoves: false,
  evolveHome: null,
  backupAt: null,
  files: 48,
  onlyHere: [],
  differs: [],
  tooLarge: [],
  direct: false,
};
const IDLE: LineState = {
  place: undefined,
  sending: false,
  failed: null,
  unsent: undefined,
  takeover: undefined,
  readError: null,
  refusal: undefined,
  check: undefined,
};
const line = (state: Partial<LineState>) => lineOf({ ...IDLE, ...state });

describe("the counts of a check", () => {
  it("name what is set aside and too large only when there is any", () => {
    expect(countsOf(PREVIEW)).toBe("48 files");
    expect(
      countsOf({
        ...PREVIEW,
        files: 1,
        onlyHere: ["a.md"],
        differs: ["b.md"],
        tooLarge: [{ path: "c.mp4", bytes: 1 }],
      }),
    ).toBe("1 file, 2 set aside, 1 too large");
  });
});

describe("the line of a row", () => {
  it("is empty for a domain nobody touched", () => {
    expect(line({})).toEqual({ chip: null, fact: null });
  });

  it.each([
    ["waiting", "Waiting for its check"],
    ["running", "Checking"],
  ] as const)("says that a check is %s", (check, says) => {
    expect(line({ check }).chip?.text).toBe(says);
    expect(line({ check }).fact).toBeNull();
  });

  it("gives the counts of a passed check, which are never cut", () => {
    expect(line({ check: { state: "passed", preview: PREVIEW } })).toEqual({
      chip: { text: "Ready", variant: "positive" },
      fact: { text: "48 files", cut: false },
    });
  });

  it.each([
    [
      { state: "failed", error: new Error("no backup here") },
      "no backup here",
    ] as const,
    [{ state: "moved" }, "The home changed after the check."] as const,
    [
      { state: "passed", preview: { ...PREVIEW, mode: "restore" } },
      "The home is this server by now.",
    ] as const,
    [
      { state: "passed", preview: { ...PREVIEW, home: null } },
      "The domain names no home any more.",
    ] as const,
  ])("leaves a domain out with the reason: %j", (check, says) => {
    const { chip, fact } = line({ check });
    expect(chip?.text).toBe("Left out");
    expect(fact).toEqual({ text: says, cut: true });
  });

  it("puts a refusal in place of the chip, before an old result", () => {
    expect(
      line({
        refusal: "open conflicts",
        takeover: { ...TAKEOVER, step: "declined" },
      }),
    ).toEqual({ chip: null, fact: { text: "open conflicts", cut: true } });
  });

  it("follows the start", () => {
    expect(line({ place: "waiting" }).chip?.text).toBe("Waiting for its start");
    expect(line({ place: "turn" }).chip?.text).toBe("Starting");
    const refused = line({
      failed: { says: "the branch is archived", refused: true },
      takeover: TAKEOVER,
    });
    expect(refused.chip).toEqual({ text: "Refused", variant: "danger" });
    expect(refused.fact).toEqual({
      text: "the branch is archived",
      cut: true,
      alert: true,
    });
    expect(
      line({ failed: { says: "did not arrive", refused: false } }).chip?.text,
    ).toBe("No answer");
    expect(line({ unsent: "unread" }).chip?.text).toBe("Not started");
    expect(line({ unsent: "home_here" }).fact?.text).toBe(
      "The home is this server by now.",
    );
  });

  it("names the step, and what a reader needs of it", () => {
    const step = (takeover: Partial<ReflectionTakeover>) =>
      line({ takeover: { ...TAKEOVER, ...takeover } });
    const waiting = step({ step: "waiting_merge", number: 7, url: "u" });
    expect(waiting.chip?.text).toBe("Waiting for the merge");
    expect(waiting.pullRequest).toEqual({ number: 7, url: "u" });
    expect(step({ step: "restoring" }).fact).toBeNull();
    expect(step({ step: "restoring", lastError: "disk full" }).fact?.text).toBe(
      "disk full",
    );
    expect(step({ step: "done", files: 48 }).fact).toEqual({
      text: "48 files restored",
      cut: false,
    });
    expect(step({ step: "backup_held", mode: "restore" }).fact?.text).toBe(
      "Choose which one to keep.",
    );
    expect(step({ step: null, lastError: "broken" })).toMatchObject({
      chip: { text: "Not known" },
      fact: { text: "broken" },
    });
  });

  it("says why a status could not be read, also with an older one", () => {
    expect(
      line({
        takeover: { ...TAKEOVER, step: "restoring" },
        readError: "the server restarts",
      }).fact?.text,
    ).toBe("the server restarts");
  });

  it("shows a new check and a refusal before an old backup on hold", () => {
    // Another server is the home by now, so the choice is no longer here.
    const takeover = { ...TAKEOVER, step: "backup_held" as const };
    expect(line({ takeover }).chip?.text).toBe("Backup on hold");
    expect(line({ takeover, check: "running" }).chip?.text).toBe("Checking");
    expect(
      line({ takeover, check: { state: "passed", preview: PREVIEW } }),
    ).toEqual({
      chip: { text: "Ready", variant: "positive" },
      fact: { text: "48 files", cut: false },
    });
    expect(line({ takeover, refusal: "open conflicts" })).toEqual({
      chip: null,
      fact: { text: "open conflicts", cut: true },
    });
  });

  it("shows a new check of a domain whose last takeover ended", () => {
    expect(
      line({
        takeover: { ...TAKEOVER, step: "declined" },
        check: { state: "passed", preview: PREVIEW },
      }).chip?.text,
    ).toBe("Ready");
  });
});

describe("an evolve move", () => {
  const evolve = (state: Partial<LineState>) =>
    lineOf({ ...IDLE, ...state }, "evolve");
  const at = (step: ReflectionTakeover["step"]) =>
    evolve({ takeover: { ...TAKEOVER, step } });

  it("an evolve move has words of its own", () => {
    const says = Object.fromEntries(
      (
        ["changing_home", "waiting_merge", "done", "declined", null] as const
      ).map((step) => {
        const words = stepWords(step, "evolve");
        return [words.chip, words.says];
      }),
    );
    expect(says).toEqual({
      "Changing the home":
        "This server becomes the evolve home. The change must be on GitHub and on this server.",
      "Waiting for the merge":
        "The new evolve home is in a pull request. Evolve runs here after the merge.",
      Done: "Evolve runs here now. Point your evolve runner at this server.",
      Ended: "The last move ended. This server did not become the evolve home.",
      "Not known": "The server cannot read how the last move ended.",
    });
    expect(at("done").fact).toEqual({
      text: "Evolve runs here now. Point your evolve runner at this server.",
      cut: true,
    });
  });

  it("says why it was not sent", () => {
    expect(evolve({ unsent: "home_here" }).fact?.text).toBe(
      "No other server is the evolve home of this domain now.",
    );
    expect(evolve({ unsent: "unread" }).fact?.text).toBe(
      "The server could not say where the move stands.",
    );
  });
});
