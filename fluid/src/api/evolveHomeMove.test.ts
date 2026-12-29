/** What a move of the evolve home sends, and how its answers are read. */

import { beforeEach, describe, expect, it, vi } from "vitest";

import { api } from "./client";
import {
  cancelEvolveMove,
  evolveMoveKey,
  fetchEvolveMove,
  fetchEvolveMoves,
  startEvolveMove,
} from "./evolveHomeMove";

vi.mock("./client", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./client")>();
  return { ...actual, api: vi.fn() };
});
const apiMock = vi.mocked(api);

const OLD = "https://old.example.com";
const WAITING = {
  step: "waiting_merge",
  home: OLD,
  refusal: null,
  number: 7,
  url: "https://github.com/acme/kb/pull/7",
  old_home: OLD,
  last_error: null,
  next_try: "2026-12-28T12:05:00Z",
  can_cancel: true,
};

beforeEach(() => {
  apiMock.mockReset();
});

describe("the status of a move", () => {
  it("reads as a takeover that restores nothing", async () => {
    apiMock.mockResolvedValue(WAITING);
    expect(await fetchEvolveMove("eng")).toEqual({
      step: "waiting_merge",
      mode: "take_over",
      refusal: null,
      number: 7,
      url: "https://github.com/acme/kb/pull/7",
      oldHome: OLD,
      files: 0,
      setAside: null,
      finishedAt: null,
      lastError: null,
      nextTry: "2026-12-28T12:05:00Z",
      canCancel: true,
    });
    expect(apiMock).toHaveBeenCalledWith("/domains/eng/evolve-home/move");
  });

  it("offers nothing without another server as the home", async () => {
    apiMock.mockResolvedValue({ ...WAITING, step: "done", home: null });
    expect(await fetchEvolveMove("eng")).toMatchObject({
      step: "done",
      mode: "restore",
    });
  });

  it("names the home as the old one, also before the first move", async () => {
    apiMock.mockResolvedValue({ ...WAITING, step: "none", old_home: null });
    expect((await fetchEvolveMove("eng")).oldHome).toBe(OLD);
    apiMock.mockResolvedValue({ ...WAITING, step: "done", home: null });
    expect((await fetchEvolveMove("eng")).oldHome).toBe(OLD);
  });

  it("keeps the reason of a record that cannot be read", async () => {
    apiMock.mockResolvedValue({ ...WAITING, step: null, last_error: "broken" });
    expect(await fetchEvolveMove("eng")).toMatchObject({
      step: null,
      mode: "take_over",
      lastError: "broken",
    });
  });
});

describe("the requests", () => {
  it("start with the home only, and cancel with a DELETE", async () => {
    apiMock.mockResolvedValue(WAITING);
    await startEvolveMove("caf\u00e9", { mode: "take_over", home: OLD });
    await cancelEvolveMove("caf\u00e9");
    const path = "/domains/caf%C3%A9/evolve-home/move";
    expect(apiMock.mock.calls).toEqual([
      [path, { method: "POST", body: JSON.stringify({ home: OLD }) }],
      [path, { method: "DELETE" }],
    ]);
  });

  it("list the domains with their old server", async () => {
    apiMock.mockResolvedValue({ domains: [{ domain: "eng", ...WAITING }] });
    expect(await fetchEvolveMoves()).toMatchObject([
      { domain: "eng", home: OLD, step: "waiting_merge", number: 7 },
    ]);
    expect(apiMock).toHaveBeenCalledWith("/evolve-home/moves");
  });

  it("have a key of their own for each domain", () => {
    expect(evolveMoveKey("eng")).toEqual(["evolve-home-move", "eng"]);
  });
});
