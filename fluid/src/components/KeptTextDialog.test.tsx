/**
 * A kept copy that is a file, not text: the dialog says so in the server's
 * own sentence, and offers no text to copy.
 */

import {
  QueryClient,
  QueryClientProvider,
  focusManager,
} from "@tanstack/react-query";
import { act, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { ApiProblem, api } from "../api/client";
import type { KeptTextEntry } from "../api/kept";
import { openedFlags } from "../test/harness";
import { KeptTextDialog } from "./KeptTextDialog";
import { repeatEnter } from "../test/heldEnter";

vi.mock("../api/client", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../api/client")>();
  return { ...actual, api: vi.fn() };
});
const apiMock = vi.mocked(api);

const SENTENCE =
  "This kept copy is a file, not text. Download it from the kept list.";

function entry(): KeptTextEntry {
  return {
    id: "f1",
    draft: true,
    kind: "engram",
    path: "assets/deck.png",
    file: true,
    kept_at: "2026-11-09T08:00:00Z",
    bytes: 20,
    sender: null,
    sender_account: null,
  };
}

afterEach(() => {
  focusManager.setFocused(undefined);
});

describe("KeptTextDialog", () => {
  it("says it was opened once, not again when the window gets the focus", async () => {
    apiMock.mockReset();
    apiMock.mockResolvedValue({
      domain: "team",
      ...entry(),
      file: false,
      text: "Kept words.",
    });
    render(
      <QueryClientProvider client={new QueryClient()}>
        <KeptTextDialog domain="team" entry={entry()} onClose={() => {}} />
      </QueryClientProvider>,
    );
    await screen.findByText("Kept words.");
    const path = "/domains/team/kept/f1";
    expect(openedFlags(apiMock.mock.calls, path)).toEqual([true]);
    act(() => {
      focusManager.setFocused(false);
      focusManager.setFocused(true);
    });
    await waitFor(() => {
      expect(openedFlags(apiMock.mock.calls, path)).toEqual([true, false]);
    });
  });

  it("an Enter held since before it opened presses nothing in it", async () => {
    apiMock.mockReset();
    apiMock.mockResolvedValue({ domain: "team", ...entry(), text: "Words." });
    render(
      <QueryClientProvider client={new QueryClient()}>
        <KeptTextDialog domain="team" entry={entry()} onClose={() => {}} />
      </QueryClientProvider>,
    );
    await screen.findByRole("dialog");
    expect(repeatEnter()).toBe(false);
  });

  it("says a kept file is a file and where it is", async () => {
    apiMock.mockImplementation(async () => {
      await Promise.resolve();
      throw new ApiProblem(422, "Unprocessable Entity", SENTENCE);
    });
    const client = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    });
    render(
      <QueryClientProvider client={client}>
        <KeptTextDialog domain="team" entry={entry()} onClose={() => {}} />
      </QueryClientProvider>,
    );
    expect(await screen.findByRole("alert")).toHaveTextContent(SENTENCE);
    expect(screen.queryByRole("button", { name: "Copy" })).toBeNull();
  });
});
