import { beforeEach, describe, expect, it, vi } from "vitest";

import { ApiProblem, api } from "./client";
import {
  fetchHistory,
  fetchVersion,
  historyProblemText,
  isLostRestore,
  isStaleRestore,
  restoreVersion,
} from "./history";

vi.mock("./client", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./client")>();
  return { ...actual, api: vi.fn() };
});
const apiMock = vi.mocked(api);

const ENGRAM = { kind: "engram", address: "guides/a b" } as const;
const PAGE = { kind: "reflection", address: "arch/größe & db.md" } as const;

function problem(status: number, detail = "words", retryAfter?: number) {
  return new ApiProblem(status, "title", detail, {}, true, {
    retryAfter: retryAfter ?? null,
  });
}

beforeEach(() => {
  apiMock.mockReset();
});

describe("the three history calls", () => {
  it("name the page once, percent-encoded", async () => {
    apiMock.mockResolvedValue({ connected: true, versions: [], more: false });
    await fetchHistory("my domain", ENGRAM, 2);
    expect(apiMock.mock.calls[0]?.[0]).toBe(
      "/domains/my%20domain/history?engram=guides%2Fa+b&page=2",
    );
    await fetchHistory("eng", PAGE, 1);
    const asked = new URLSearchParams(
      String(apiMock.mock.calls[1]?.[0]).split("?")[1],
    );
    expect(asked.get("reflection")).toBe("arch/größe & db.md");
    expect(asked.has("engram")).toBe(false);
  });

  it("reads a list, and a row that names nobody and nothing", async () => {
    apiMock.mockResolvedValue({
      connected: true,
      more: true,
      newer_here: true,
      held: "Why.",
      versions: [
        {
          commit: "c1",
          at: null,
          authors: [],
          server_backup: true,
          message: null,
          url: null,
        },
        { at: "2026-12-01T10:00:00Z" },
      ],
    });
    expect(await fetchHistory("eng", PAGE, 3)).toEqual({
      page: 3,
      connected: true,
      more: true,
      newerHere: true,
      held: "Why.",
      versions: [
        {
          commit: "c1",
          at: null,
          authors: [],
          serverBackup: true,
          message: null,
          url: null,
          page: 3,
        },
      ],
    });
  });

  it("keeps apart that nothing is newer here and that the server does not say", async () => {
    const answer = { connected: true, versions: [], more: false };
    apiMock.mockResolvedValue({ ...answer, newer_here: false });
    expect((await fetchHistory("eng", PAGE, 1)).newerHere).toBe(false);
    apiMock.mockResolvedValue(answer);
    expect((await fetchHistory("eng", PAGE, 1)).newerHere).toBeNull();
  });

  it("asks for a version on the page that showed it, and keeps an empty text apart from none", async () => {
    apiMock.mockResolvedValue({
      commit: "c1",
      text: "",
      before: null,
      added: 0,
      removed: null,
      writer: null,
      restorable: true,
    });
    const version = await fetchVersion("eng", ENGRAM, "c1", 4);
    expect(apiMock.mock.calls[0]?.[0]).toBe(
      "/domains/eng/history/version?engram=guides%2Fa+b&page=4&commit=c1",
    );
    expect(version).toEqual({
      text: "",
      before: null,
      added: 0,
      removed: null,
      writer: null,
      restorable: true,
      note: null,
    });
  });

  it("restores with the checksum the page was read at", async () => {
    apiMock.mockResolvedValue({ room: "conflict" });
    expect(await restoreVersion("eng", PAGE, "c1", 2, "sum")).toEqual({
      room: "conflict",
    });
    const [path, init] = apiMock.mock.calls[0] ?? [];
    expect(path).toBe("/domains/eng/history/restore");
    expect(init?.method).toBe("POST");
    expect(JSON.parse(init?.body as string)).toEqual({
      reflection: "arch/größe & db.md",
      page: 2,
      commit: "c1",
      expected_checksum: "sum",
    });
  });
});

describe("a stale restore", () => {
  it("is a 412, or a 409 that says stale edit, and nothing else", () => {
    expect(isStaleRestore(problem(412))).toBe(true);
    expect(isStaleRestore(problem(409, "stale edit: expected a"))).toBe(true);
    expect(isStaleRestore(problem(409, "it lives elsewhere"))).toBe(false);
    expect(isStaleRestore(new Error("x"))).toBe(false);
  });
});

describe("a restore with an unknown end", () => {
  it("is one whose answer was lost or did not come from the server's rules", () => {
    expect(isLostRestore(problem(0))).toBe(true);
    expect(isLostRestore(problem(500))).toBe(true);
    expect(isLostRestore(new ApiProblem(502, "t", "d", {}, false))).toBe(true);
    // A proxy may describe these two in a body of its own.
    expect(isLostRestore(problem(502))).toBe(true);
    expect(isLostRestore(problem(504))).toBe(true);
    expect(isLostRestore(new Error("x"))).toBe(true);
    for (const status of [401, 403, 404, 409, 412, 422, 503]) {
      expect(isLostRestore(problem(status)), String(status)).toBe(false);
    }
    expect(isLostRestore(null)).toBe(false);
  });
});

describe("what a failure says", () => {
  it("says how long to wait when GitHub limits the server", () => {
    expect(historyProblemText(problem(503, "limited", 700), "list")).toBe(
      "GitHub limits how often this server may ask. Try again in 12 minutes.",
    );
    expect(historyProblemText(problem(503, "limited", 5), "list")).toMatch(
      /Try again in a minute\.$/,
    );
    expect(historyProblemText(problem(503, "limited", 7200), "list")).toMatch(
      /Try again in 2 hours\.$/,
    );
  });

  it("keeps the server's sentence when it named no time", () => {
    expect(historyProblemText(problem(503, "GitHub is away."), "list")).toBe(
      "GitHub is away.",
    );
  });

  it("explains a lost session, a lost page and a lost version", () => {
    expect(historyProblemText(problem(401), "list")).toMatch(/signed out/);
    expect(historyProblemText(problem(404), "list")).toMatch(
      /page.*(gone|read it)/,
    );
    expect(historyProblemText(problem(404), "version")).toMatch(/version/);
    expect(historyProblemText(new Error("boom"), "list")).toBe("boom");
  });
});
