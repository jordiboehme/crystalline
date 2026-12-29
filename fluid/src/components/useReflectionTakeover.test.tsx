/** What is read again once a step has moved on, for each kind of home. */

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, renderHook, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { beforeEach, expect, it, vi } from "vitest";

import { api } from "../api/client";
import { syncStatusKey } from "../api/admin";
import { automationKey } from "../api/automation";
import { manifestKey } from "../api/domain";
import { EVOLVE_MOVES_KEY, evolveMoveKey } from "../api/evolveHomeMove";
import type { HomeKind } from "../api/homeMoves";
import { reflectionStatusKey } from "../api/reflectionDomains";
import { TAKEOVERS_KEY, takeoverKey } from "../api/reflectionTakeover";
import { useReflectionTakeover } from "./useReflectionTakeover";

vi.mock("../api/client", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../api/client")>();
  return { ...actual, api: vi.fn() };
});
const apiMock = vi.mocked(api);

beforeEach(() => {
  apiMock.mockReset();
});

/** Every key that is stale after the step of `kind` went to `done`. */
async function staleAfterDone(kind: HomeKind | undefined) {
  const client = new QueryClient();
  const keys = {
    manifest: manifestKey("eng"),
    sync: syncStatusKey("eng"),
    automation: automationKey("eng"),
    reflection: reflectionStatusKey("eng"),
    takeovers: TAKEOVERS_KEY,
    moves: EVOLVE_MOVES_KEY,
    // Of the other kind: each refuses while the other runs.
    otherStatus: kind === "evolve" ? takeoverKey("eng") : evolveMoveKey("eng"),
  };
  for (const key of Object.values(keys)) {
    client.setQueryData(key, {});
  }
  apiMock.mockResolvedValue({ step: "changing_home", home: "https://old" });
  const { result } = renderHook(
    () => useReflectionTakeover("eng", true, 0, kind),
    {
      wrapper: ({ children }: { children: ReactNode }) => (
        <QueryClientProvider client={client}>{children}</QueryClientProvider>
      ),
    },
  );
  await waitFor(() => {
    expect(result.current.takeover?.step).toBe("changing_home");
  });
  apiMock.mockResolvedValue({ step: "done", home: null });
  await act(async () => {
    await result.current.read();
  });
  await waitFor(() => {
    expect(client.getQueryState(keys.manifest)?.isInvalidated).toBe(true);
  });
  return Object.entries(keys)
    .filter(([, key]) => client.getQueryState(key)?.isInvalidated)
    .map(([name]) => name);
}

it("reads the MANIFEST, the sync state, the automation, the list and the takeover after an evolve move", async () => {
  expect(await staleAfterDone("evolve")).toEqual([
    "manifest",
    "sync",
    "automation",
    "moves",
    "otherStatus",
  ]);
  expect(apiMock.mock.calls.map(([path]) => path)).toEqual([
    "/domains/eng/evolve-home/move",
    "/domains/eng/evolve-home/move",
  ]);
});

it("reads the Reflection and the evolve move after a takeover, which stays the default", async () => {
  expect(await staleAfterDone(undefined)).toEqual([
    "manifest",
    "sync",
    "reflection",
    "takeovers",
    "otherStatus",
  ]);
});
