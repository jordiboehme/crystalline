/**
 * The opened header: one request of a page or a search a person opened
 * carries it, and no request the tab makes by itself does.
 */

import { focusManager } from "@tanstack/react-query";
import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { MemoryRouter, useNavigate } from "react-router";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import App from "./App";
import { api } from "./api/client";
import { FakeEventSource } from "./events/testSupport";
import { FOLLOWS_MOVE } from "./opened";
import type { Answer } from "./test/harness";
import {
  answersFor,
  domainsResponse,
  meResponse,
  openedFlags,
  renderApp,
  userFixture,
} from "./test/harness";

vi.mock("./api/client", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./api/client")>();
  return { ...actual, api: vi.fn(), setCsrfToken: vi.fn() };
});
const apiMock = vi.mocked(api);

vi.setConfig({ testTimeout: 15000 });

const ALPHA = "/domains/eng/engrams/alpha";
const PAGE = "/domains/eng/reflections/guides/deploying.md";

function detail(permalink = "alpha") {
  return {
    domain: "eng",
    permalink,
    title: "Alpha",
    type: "engram",
    status: "stable",
    path: `${permalink}.md`,
    content: "# Alpha\n\nText.\n",
    checksum: "c1",
    frontmatter: {},
  };
}

function hits(total = 1) {
  return {
    mode: "text",
    total,
    page: 1,
    limit: 50,
    count: 1,
    hits: [
      {
        domain: "eng",
        permalink: "alpha",
        title: "Alpha",
        snippet: "The rule.",
        engram_type: "engram",
        status: "stable",
        tags: [],
        kind: "engram",
      },
    ],
  };
}

function serve(routes: Record<string, Answer> = {}) {
  apiMock.mockImplementation(
    answersFor({
      "/auth/me": () => meResponse({ user: userFixture() }),
      "/domains": domainsResponse,
      "/vocabulary": () => ({ tags: [], categories: [], relation_types: [] }),
      "/search": () => hits(),
      [ALPHA]: () => detail(),
      "/domains/eng/engrams/topics/alpha": () => detail("topics/alpha"),
      "/domains/eng/reflection": () => ({
        domain: "eng",
        enabled: true,
        state: "on",
        home: "local",
        home_url: null,
        right: "curate",
        engrams_visible: true,
        pending_engrams: [],
      }),
      "/domains/eng/reflection/search": () => ({
        domain: "eng",
        query: "night",
        mode: "hybrid",
        total: 25,
        page: 1,
        limit: 20,
        count: 1,
        hits: [
          {
            path: "a.md",
            title: "Night page",
            section: "_top",
            heading: "",
            snippet: "Intro.",
          },
        ],
      }),
      [PAGE]: () => ({
        domain: "eng",
        path: "guides/deploying.md",
        title: "Deploying",
        markdown: "# Deploying\n\nShort intro.\n",
        checksum: "c1",
        sections: [],
        threads: [],
      }),
      ...routes,
    }),
  );
}

/** Whether each request for `path` came with the header, in order. */
function flags(path: string): boolean[] {
  return openedFlags(apiMock.mock.calls, path);
}

/** The window loses the focus and gets it back. */
function refocus() {
  act(() => {
    focusManager.setFocused(false);
    focusManager.setFocused(true);
  });
}

/** One frame of the change stream, as the server sends it. */
async function emit(event: string, change: Record<string, unknown>) {
  const source = FakeEventSource.instances.at(-1);
  if (!source) throw new Error("the shell opened no stream");
  if (!source.opened) {
    act(() => {
      source.open();
    });
  }
  // The leading tab asks who the stream is for before it passes a frame on.
  await act(async () => {
    for (let i = 0; i < 20; i++) await Promise.resolve();
  });
  act(() => {
    source.emit(event, { domain: "eng", from: null, actor: "ada", ...change });
  });
}

const CHANGED = {
  permalink: "alpha",
  path: "alpha.md",
  kind: "modified",
  checksum: "c2",
  draft_of: null,
};

beforeEach(() => {
  apiMock.mockReset();
  FakeEventSource.instances = [];
  vi.stubGlobal("EventSource", FakeEventSource);
  vi.stubGlobal("scrollTo", vi.fn());
});
afterEach(() => {
  vi.useRealTimers();
  focusManager.setFocused(undefined);
  vi.unstubAllGlobals();
});

describe("the opened header", () => {
  it("goes with the first read of an engram and with no refetch", async () => {
    serve();
    renderApp("/d/eng/e/alpha");
    await screen.findByRole("heading", { name: "Alpha" });
    expect(flags(ALPHA)).toEqual([true]);
    refocus();
    await waitFor(() => {
      expect(flags(ALPHA)).toEqual([true, false]);
    });
    await emit("engram", CHANGED);
    await waitFor(() => {
      expect(flags(ALPHA)).toEqual([true, false, false]);
    });
  });

  it("stays away when the page follows a move", async () => {
    serve();
    renderApp("/d/eng/e/alpha");
    await screen.findByRole("heading", { name: "Alpha" });
    await emit("engram", {
      ...CHANGED,
      permalink: "topics/alpha",
      path: "topics/alpha.md",
      kind: "moved",
      from: { path: "alpha.md", permalink: "alpha" },
    });
    await waitFor(() => {
      expect(flags("/domains/eng/engrams/topics/alpha")).toEqual([false]);
    });
  });

  it("goes with the first read of a reflection and with no refetch", async () => {
    serve();
    renderApp("/d/eng/reflection/guides/deploying.md");
    await screen.findByText("Short intro.");
    expect(flags(PAGE)).toEqual([true]);
    refocus();
    await waitFor(() => {
      expect(flags(PAGE)).toEqual([true, false]);
    });
    await emit("reflection", { path: "guides/deploying.md", kind: "threads" });
    await waitFor(() => {
      expect(flags(PAGE)).toEqual([true, false, false]);
    });
  });

  it("stays away from a reflection somebody just moved", async () => {
    serve();
    function Move() {
      const navigate = useNavigate();
      return (
        <button
          onClick={() => {
            void navigate("/d/eng/reflection/guides/deploying.md", {
              state: FOLLOWS_MOVE,
            });
          }}
        >
          Test move
        </button>
      );
    }
    render(
      <MemoryRouter>
        <App />
        <Move />
      </MemoryRouter>,
    );
    await userEvent.click(screen.getByRole("button", { name: "Test move" }));
    await screen.findByText("Short intro.");
    expect(flags(PAGE)).toEqual([false]);
  });

  // The browser keeps the state of a history entry, so a reload and the back
  // button bring it along. Both open the page anew.
  it("goes with a reload of an engram that moved", async () => {
    serve();
    renderApp({
      pathname: "/d/eng/e/alpha",
      state: { followedFrom: "older/alpha" },
    });
    await screen.findByRole("heading", { name: "Alpha" });
    expect(flags(ALPHA)).toEqual([true]);
  });

  it("goes with a reload of a reflection that moved", async () => {
    serve();
    renderApp({
      pathname: "/d/eng/reflection/guides/deploying.md",
      state: FOLLOWS_MOVE,
    });
    await screen.findByText("Short intro.");
    expect(flags(PAGE)).toEqual([true]);
  });

  it("goes with a search and with no refetch", async () => {
    serve();
    renderApp("/search?q=rule");
    await screen.findByRole("link", { name: /Alpha/ });
    expect(flags("/search")).toEqual([true]);
    refocus();
    await waitFor(() => {
      expect(flags("/search")).toEqual([true, false]);
    });
    await emit("engram", CHANGED);
    await waitFor(() => {
      expect(flags("/search")).toEqual([true, false, false]);
    });
  });

  it("goes with a search once in ten seconds while somebody types", async () => {
    vi.useFakeTimers({ toFake: ["Date"] });
    serve();
    renderApp("/search?q=rule");
    await screen.findByRole("link", { name: /Alpha/ });
    const field = screen.getByRole("searchbox", { name: "Search query" });
    await userEvent.type(field, "s");
    await waitFor(() => {
      expect(flags("/search")).toEqual([true, false]);
    });
    vi.setSystemTime(Date.now() + 10_000);
    await userEvent.type(field, "x");
    await waitFor(() => {
      expect(flags("/search")).toEqual([true, false, true]);
    });
  });

  it("goes with a search of the Reflection once in ten seconds", async () => {
    vi.useFakeTimers({ toFake: ["Date"] });
    serve();
    renderApp("/d/eng/reflection?q=night");
    await screen.findByRole("link", { name: "Night page" });
    const search = "/domains/eng/reflection/search";
    const field = screen.getByRole("searchbox", {
      name: "Search the Reflection",
    });
    await userEvent.type(field, "s{Enter}");
    await waitFor(() => {
      expect(flags(search)).toEqual([true, false]);
    });
    vi.setSystemTime(Date.now() + 10_000);
    await userEvent.type(field, "x{Enter}");
    await waitFor(() => {
      expect(flags(search)).toEqual([true, false, true]);
    });
  });

  it("goes with a search of the Reflection, not with its next page or a refetch", async () => {
    serve();
    renderApp("/d/eng/reflection?q=night");
    await screen.findByRole("link", { name: "Night page" });
    const search = "/domains/eng/reflection/search";
    expect(flags(search)).toEqual([true]);
    refocus();
    await waitFor(() => {
      expect(flags(search)).toEqual([true, false]);
    });
    await userEvent.click(screen.getByRole("button", { name: "Next page" }));
    await waitFor(() => {
      expect(flags(search)).toEqual([true, false, false]);
    });
  });
});
