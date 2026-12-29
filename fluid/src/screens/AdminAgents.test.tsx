/**
 * Administration > Agents.
 *
 * Pinned: the list shows each agent with its loops and its tokens (label,
 * expiry, last use), marks a live token that ends within 14 days, and shows
 * no runs; with `auth.mcp` off the page says so and the create button holds
 * back with that reason and sends nothing; a token is shown once in a field
 * with a copy button and goes when the person presses Done or leaves the
 * page; the server's sentence for a third token is shown; a token is revoked
 * and an agent removed only after the second press.
 */

import type { QueryClient } from "@tanstack/react-query";
import { focusManager } from "@tanstack/react-query";
import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { ApiProblem, api } from "../api/client";
import type { Agent, AgentsResponse } from "../api/model";
import type { Answer } from "../test/harness";
import {
  answersFor,
  domainsResponse,
  meResponse,
  renderApp,
  userFixture,
  heldAnswer,
} from "../test/harness";

vi.mock("../api/client", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../api/client")>();
  return { ...actual, api: vi.fn(), setCsrfToken: vi.fn() };
});

/** The client the app built, for the test that reads its cache. */
const built = vi.hoisted(() => ({ client: null as QueryClient | null }));

vi.mock("../query/client", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../query/client")>();
  return {
    ...actual,
    createQueryClient: () => (built.client = actual.createQueryClient()),
  };
});

const apiMock = vi.mocked(api);

const DAY_MS = 24 * 60 * 60 * 1000;

/** An instant `days` from now, as the server writes it. */
function inDays(days: number): string {
  return new Date(Date.now() + days * DAY_MS).toISOString();
}

function nightly(): Agent {
  return {
    name: "nightly",
    display: "Nightly runner",
    loops: "both",
    disabled: false,
    created_at: "2026-11-01T10:00:00Z",
    created_by: "root",
    tokens: [
      {
        id: 2,
        label: "soon",
        created_at: "2026-11-01T10:00:00Z",
        expires_at: inDays(3),
        last_used: null,
        revoked_at: null,
        state: "live",
      },
      {
        id: 1,
        label: "old",
        created_at: "2026-10-01T10:00:00Z",
        expires_at: inDays(2),
        last_used: "2026-11-02T08:00:00Z",
        revoked_at: "2026-11-03T08:00:00Z",
        state: "revoked",
      },
    ],
  };
}

function reflector(): Agent {
  return {
    name: "curator",
    display: "curator",
    loops: "reflect",
    disabled: false,
    created_at: "2026-11-01T10:00:00Z",
    created_by: "cli",
    tokens: [
      {
        id: 3,
        label: "far",
        created_at: "2026-11-01T10:00:00Z",
        expires_at: inDays(60),
        last_used: "2026-11-20T08:00:00Z",
        revoked_at: null,
        state: "live",
      },
    ],
  };
}

/** The app signed in as an admin, with the agents list and `routes` served. */
function serve(
  listing: Partial<AgentsResponse> = {},
  routes: Record<string, Answer> = {},
  readOnly = false,
) {
  apiMock.mockImplementation(
    answersFor({
      "/auth/me": () =>
        meResponse({
          user: userFixture({ name: "root", role: "admin" }),
          read_only: readOnly,
        }),
      "/domains": domainsResponse,
      "/agents": (_path, init) => {
        const write = routes["/agents"];
        if (write && init?.method === "POST") return write(_path, init);
        return {
          agents: [nightly(), reflector()],
          auth_mcp: true,
          listens_on_network: true,
          auth_mcp_source: "on (default, listens on the network)",
          ...listing,
        };
      },
      ...Object.fromEntries(
        Object.entries(routes).filter(([path]) => path !== "/agents"),
      ),
    }),
  );
}

/** The body of the request sent to `path` with `method`, parsed. */
function sentBody(path: string, method: string): unknown {
  const call = apiMock.mock.calls.find(
    ([sent, init]) => sent === path && init?.method === method,
  );
  if (!call) throw new Error(`no ${method} to ${path}`);
  const body = call[1]?.body;
  if (typeof body !== "string") {
    throw new Error(`the ${method} to ${path} carried no JSON body`);
  }
  return JSON.parse(body) as unknown;
}

function sent(path: string, method: string): boolean {
  return apiMock.mock.calls.some(
    ([to, init]) => to === path && init?.method === method,
  );
}

/** The card an agent is drawn in. */
async function cardFor(display: string): Promise<HTMLElement> {
  const heading = await screen.findByRole("heading", {
    level: 3,
    name: display,
  });
  const card = heading.closest("section");
  if (!card) throw new Error(`no card for ${display}`);
  return card;
}

beforeEach(() => {
  apiMock.mockReset();
});

describe("the agents page", () => {
  it("shows Add agent as not ready while the agents are unknown", async () => {
    serve();
    const answers = apiMock.getMockImplementation();
    apiMock.mockImplementation((path, init) =>
      path === "/agents"
        ? new Promise(() => undefined)
        : (answers?.(path, init) as Promise<never>),
    );
    renderApp("/admin/agents");

    // Grey: half transparent would say that a request of its own runs.
    const add = await screen.findByRole("button", { name: "Add agent" });
    expect(add).toHaveAttribute("aria-disabled", "true");
    expect(add).toHaveAttribute("data-off");
  });

  it("lists each agent with its loops and its tokens", async () => {
    serve();
    renderApp("/admin/agents");

    const card = await cardFor("Nightly runner");
    expect(within(card).getByText("nightly")).toBeInTheDocument();
    expect(
      within(card).getByText("Loops: Reflect and evolve"),
    ).toBeInTheDocument();
    const table = within(card).getByRole("table", {
      name: "Tokens of nightly",
    });
    const rows = within(table).getAllByRole("row");
    expect(rows[1]).toHaveTextContent("soon");
    expect(rows[1]).toHaveTextContent("Live");
    expect(rows[1]).toHaveTextContent("Never");
    // The ended one waits behind its count.
    expect(within(table).queryByRole("row", { name: /Revoked/ })).toBeNull();
    const other = await cardFor("curator");
    expect(within(other).getByText("Loops: Reflect")).toBeInTheDocument();
    // No run is shown: run records live per domain.
    expect(screen.queryByText(/last run/i)).not.toBeInTheDocument();
    expect(screen.queryByRole("note")).not.toBeInTheDocument();
  });

  it("marks a live token that ends within 14 days, and only that one", async () => {
    serve();
    renderApp("/admin/agents");

    const card = await cardFor("Nightly runner");
    await userEvent.click(
      within(card).getByRole("button", { name: "1 ended token" }),
    );
    const live = within(card).getByRole("row", { name: /^soon/ });
    expect(live).toHaveTextContent("Ends in 3 days.");
    // Revoked, so it ends nothing, even if its date is near.
    const ended = within(card).getByRole("row", { name: /^old/ });
    expect(ended).toHaveTextContent("Revoked");
    expect(ended).not.toHaveTextContent(/Ends/);
    expect(await cardFor("curator")).not.toHaveTextContent(/Ends/);
  });

  it("keeps ended tokens behind their count and live ones in view", async () => {
    const agent = nightly();
    const [live, old] = agent.tokens;
    if (!live || !old) throw new Error("the fixture has two tokens");
    agent.tokens = [
      ...Array.from({ length: 7 }, (_, index) => ({
        ...old,
        id: 10 + index,
        label: `old ${String(index + 1)}`,
        state: index === 0 ? ("expired" as const) : ("revoked" as const),
      })),
      live,
    ];
    serve({ agents: [agent] });
    renderApp("/admin/agents");

    const card = await cardFor("Nightly runner");
    expect(within(card).getByRole("row", { name: /^soon/ })).toBeVisible();
    const toggle = within(card).getByRole("button", { name: "7 ended tokens" });
    expect(toggle).toHaveAttribute("aria-expanded", "false");
    expect(
      document.getElementById(toggle.getAttribute("aria-controls") ?? ""),
    ).toContainElement(within(card).getByText("old 1"));
    expect(within(card).getByText("old 1")).not.toBeVisible();

    await userEvent.click(toggle);
    expect(toggle).toHaveAttribute("aria-expanded", "true");
    expect(toggle).toHaveFocus();
    expect(within(card).getAllByRole("row", { name: /^old/ })).toHaveLength(7);
    expect(within(card).getByText("old 1")).toBeVisible();
  });

  it("says that no token is live when all have ended", async () => {
    const agent = nightly();
    agent.tokens = agent.tokens.slice(1);
    serve({ agents: [agent] });
    renderApp("/admin/agents");
    const card = await cardFor("Nightly runner");
    expect(within(card).getByText("No live token.")).toBeVisible();
    expect(
      within(card).getByRole("button", { name: "1 ended token" }),
    ).toBeVisible();
  });

  it("says the last use under the expiry on a phone", async () => {
    serve();
    renderApp("/admin/agents");
    const card = await cardFor("Nightly runner");
    const row = within(card).getByRole("row", { name: /^soon/ });
    const [label, , expires, used] = within(row).getAllByRole("cell");
    expect(label).toHaveClass("wrap-anywhere");
    expect(used).toHaveClass("max-sm:hidden", "whitespace-nowrap");
    // One of the two is drawn at any width, so it is read once.
    const small = expires?.lastElementChild;
    expect(small).toHaveClass("sm:hidden");
    expect(small).toHaveTextContent(
      used?.textContent === "Never"
        ? "Never used"
        : `Last used ${used?.textContent ?? "nothing"}`,
    );
    expect(
      within(card).getByRole("columnheader", { name: "Last used" }),
    ).toHaveClass("max-sm:hidden");
  });

  it("keeps what was sent for a new agent until the answer", async () => {
    serve({ agents: [] }, { "/agents": () => new Promise<never>(() => {}) });
    renderApp("/admin/agents");
    await screen.findByText("No agents yet.");
    await userEvent.type(screen.getByLabelText("Name"), "builder{Enter}");
    await waitFor(() => {
      expect(screen.getByLabelText("Name")).toHaveAttribute("readonly");
    });
    for (const label of [
      "Display name",
      "First token label",
      "Token life in days",
    ]) {
      expect(screen.getByLabelText(label)).toHaveAttribute("readonly");
    }
  });

  it("says when auth.mcp is off and holds the create button back", async () => {
    serve({
      auth_mcp: false,
      listens_on_network: true,
      auth_mcp_source: "off (set)",
    });
    renderApp("/admin/agents");

    const note = await screen.findByRole("note", { name: "auth.mcp is off" });
    expect(note).toHaveTextContent("Agents work only with auth.mcp on");
    expect(note).toHaveTextContent("restart the server");
    const create = screen.getByRole("button", { name: "Add agent" });
    expect(create).toHaveAttribute("aria-disabled", "true");
    expect(create).toHaveAccessibleDescription(
      "Agents work only with auth.mcp on, and it is off on this instance.",
    );
    await userEvent.type(screen.getByLabelText("Name"), "nightly2");
    await userEvent.click(create);
    expect(sent("/agents", "POST")).toBe(false);
  });

  it("says agents are for a shared server on an instance only this machine reaches", async () => {
    serve({
      auth_mcp: false,
      listens_on_network: false,
      auth_mcp_source: "off (default, loopback)",
    });
    renderApp("/admin/agents");

    const note = await screen.findByRole("note", {
      name: "This instance is not shared",
    });
    expect(note).toHaveTextContent(
      "Agents are for a shared server. This instance only listens on this machine.",
    );
    expect(note).not.toHaveTextContent("auth.mcp");
    expect(
      screen.queryByRole("note", { name: "auth.mcp is off" }),
    ).not.toBeInTheDocument();
    const create = screen.getByRole("button", { name: "Add agent" });
    expect(create).toHaveAttribute("aria-disabled", "true");
    expect(create).toHaveAccessibleDescription(
      "Agents are for a shared server. This instance only listens on this machine.",
    );
  });

  it("shows auth.mcp and where its value came from, as status does", async () => {
    serve();
    renderApp("/admin/agents");

    expect(
      await screen.findByText(
        "MCP sign-in: auth.mcp on (default, listens on the network)",
      ),
    ).toBeInTheDocument();
  });

  it("shows the source on a local instance too, above its note", async () => {
    serve({
      auth_mcp: false,
      listens_on_network: false,
      auth_mcp_source: "off (default, loopback)",
    });
    renderApp("/admin/agents");

    const line = await screen.findByText(
      "MCP sign-in: auth.mcp off (default, loopback)",
    );
    const note = screen.getByRole("note", {
      name: "This instance is not shared",
    });
    expect(
      line.compareDocumentPosition(note) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
  });

  it("shows no note while auth.mcp is on", async () => {
    serve();
    renderApp("/admin/agents");

    await cardFor("Nightly runner");
    expect(screen.queryByRole("note")).not.toBeInTheDocument();
  });

  it("makes an agent and shows its token once, until Done", async () => {
    const writeText = vi.fn<(text: string) => Promise<void>>(() =>
      Promise.resolve(),
    );
    Object.defineProperty(navigator, "clipboard", {
      value: { writeText },
      configurable: true,
    });
    serve(
      { agents: [] },
      {
        "/agents": () => ({
          agent: { ...reflector(), name: "builder", display: "Builder" },
          token: {
            id: 9,
            label: "issued 2026-11-23",
            expires_at: inDays(90),
            token: "cag_secret",
          },
        }),
      },
    );
    renderApp("/admin/agents");

    expect(await screen.findByText("No agents yet.")).toBeInTheDocument();
    await userEvent.type(screen.getByLabelText("Name"), "builder");
    await userEvent.type(screen.getByLabelText("Display name"), "Builder");
    await userEvent.selectOptions(screen.getByLabelText("Loops"), "evolve");
    await userEvent.click(screen.getByRole("button", { name: "Add agent" }));

    const shown = await screen.findByRole("group", {
      name: "Token for builder",
    });
    expect(sentBody("/agents", "POST")).toEqual({
      name: "builder",
      display: "Builder",
      loops: "evolve",
      label: null,
      expires_days: 90,
    });
    const field = within(shown).getByLabelText("Token for builder");
    expect(field).toHaveValue("cag_secret");
    expect(field).toHaveFocus();
    expect(shown).toHaveTextContent("It is not shown again.");
    await userEvent.click(
      within(shown).getByRole("button", { name: "Copy the token" }),
    );
    expect(writeText).toHaveBeenCalledWith("cag_secret");
    await waitFor(() => {
      expect(within(shown).getByRole("status")).toHaveTextContent("Copied");
    });
    // The form is empty again for the next one.
    expect(screen.getByLabelText("Name")).toHaveValue("");

    await userEvent.click(within(shown).getByRole("button", { name: "Done" }));
    expect(screen.queryByDisplayValue("cag_secret")).not.toBeInTheDocument();
  });

  it("forgets a shown token when the person leaves the page", async () => {
    serve(
      {},
      {
        "/agents/nightly/tokens": () => ({
          id: 5,
          label: "second",
          expires_at: inDays(90),
          token: "cag_second",
        }),
      },
    );
    renderApp("/admin/agents");

    const card = await cardFor("Nightly runner");
    await userEvent.type(within(card).getByLabelText("Token label"), "second");
    await userEvent.click(
      within(card).getByRole("button", { name: "Issue a token for nightly" }),
    );
    expect(await screen.findByDisplayValue("cag_second")).toBeInTheDocument();
    expect(sentBody("/agents/nightly/tokens", "POST")).toEqual({
      label: "second",
      expires_days: 90,
    });

    const nav = screen.getByRole("navigation", { name: "Administration" });
    await userEvent.click(within(nav).getByRole("link", { name: "General" }));
    await screen.findByRole("heading", { level: 1, name: "General" });
    await userEvent.click(within(nav).getByRole("link", { name: "Agents" }));
    await cardFor("Nightly runner");
    expect(screen.queryByDisplayValue("cag_second")).not.toBeInTheDocument();
  });

  it("shows the server's sentence when a third token is refused", async () => {
    const sentence =
      "nightly already has 2 live tokens: revoke one with 'crystalline agents revoke' first";
    serve(
      {},
      {
        "/agents/nightly/tokens": () => {
          throw new ApiProblem(409, "Conflict", sentence);
        },
      },
    );
    renderApp("/admin/agents");

    const card = await cardFor("Nightly runner");
    await userEvent.click(
      within(card).getByRole("button", { name: "Issue a token for nightly" }),
    );
    expect(await screen.findByRole("alert")).toHaveTextContent(sentence);
    expect(screen.queryByRole("group", { name: /Token for/ })).toBeNull();
  });

  it("leaves the focus with another agent when a revoke answers", async () => {
    const held = heldAnswer();
    serve({}, { "/agents/nightly/tokens/2": () => held.answer });
    renderApp("/admin/agents");
    await cardFor("Nightly runner");
    for (const name of [
      "Revoke soon (token 2)",
      "Confirm revoke of token 2",
      "Revoke far (token 3)",
    ]) {
      await userEvent.click(screen.getByRole("button", { name }));
    }
    held.release();
    await screen.findByText("Revoked soon of nightly.");
    expect(
      screen.getByRole("button", { name: "Confirm revoke of token 3" }),
    ).toHaveFocus();
  });

  it("leaves the focus with another agent when a removal answers", async () => {
    const held = heldAnswer();
    const listing = { agents: [nightly(), reflector()] };
    serve(listing, {
      "/agents/nightly": async () => {
        await held.answer;
        listing.agents = [reflector()];
      },
    });
    renderApp("/admin/agents");
    await cardFor("Nightly runner");
    for (const name of [
      "Remove nightly",
      "Confirm remove of nightly",
      "Remove curator",
    ]) {
      await userEvent.click(screen.getByRole("button", { name }));
    }
    held.release();
    await waitFor(() => {
      expect(
        screen.queryByRole("heading", { name: "Nightly runner" }),
      ).toBeNull();
    });
    expect(
      screen.getByRole("button", { name: "Confirm remove of curator" }),
    ).toHaveFocus();
  });

  it("shows Add agent as not ready after a read that failed", async () => {
    serve();
    const answers = apiMock.getMockImplementation();
    apiMock.mockImplementation((path, init) =>
      path === "/agents"
        ? Promise.reject(new ApiProblem(500, "internal", "the read failed"))
        : (answers?.(path, init) as Promise<never>),
    );
    renderApp("/admin/agents");
    expect(
      await screen.findByText(/the read failed/, {}, { timeout: 9000 }),
    ).toBeVisible();
    const add = screen.getByRole("button", { name: "Add agent" });
    expect(add).toHaveAttribute("aria-disabled", "true");
    expect(add).toHaveAttribute("data-off");
  }, 15000);

  it("revokes a token only after the second press", async () => {
    serve({}, { "/agents/nightly/tokens/2": () => undefined });
    renderApp("/admin/agents");

    const card = await cardFor("Nightly runner");
    await userEvent.click(
      within(card).getByRole("button", { name: "Revoke soon (token 2)" }),
    );
    expect(sent("/agents/nightly/tokens/2", "DELETE")).toBe(false);
    // The revoked token offers no revoke.
    expect(
      within(card).queryByRole("button", { name: "Revoke old (token 1)" }),
    ).toBeNull();
    await userEvent.click(
      within(card).getByRole("button", { name: "Confirm revoke of token 2" }),
    );
    await waitFor(() => {
      expect(sent("/agents/nightly/tokens/2", "DELETE")).toBe(true);
    });
    expect(await screen.findByRole("status")).toHaveTextContent(
      "Revoked soon of nightly.",
    );
    // Its buttons are gone: the focus goes to the agent's heading.
    await waitFor(() => {
      expect(
        within(card).getByRole("heading", { name: "Nightly runner" }),
      ).toHaveFocus();
    });
  });

  it("keeps the agent when the person steps back from the remove", async () => {
    serve();
    renderApp("/admin/agents");

    const card = await cardFor("Nightly runner");
    expect(card).toHaveTextContent("discards its drafts");
    const trigger = within(card).getByRole("button", {
      name: "Remove nightly",
    });
    await userEvent.click(trigger);
    await userEvent.keyboard("{Escape}");
    expect(trigger).toHaveFocus();
    expect(
      within(card).queryByRole("button", { name: "Confirm remove of nightly" }),
    ).toBeNull();
    expect(sent("/agents/nightly", "DELETE")).toBe(false);
  });

  it("removes an agent after the second press", async () => {
    serve({}, { "/agents/nightly": () => undefined });
    renderApp("/admin/agents");

    const card = await cardFor("Nightly runner");
    await userEvent.click(
      within(card).getByRole("button", { name: "Remove nightly" }),
    );
    await userEvent.click(
      within(card).getByRole("button", { name: "Confirm remove of nightly" }),
    );
    await waitFor(() => {
      expect(sent("/agents/nightly", "DELETE")).toBe(true);
    });
    expect(await screen.findByRole("status")).toHaveTextContent(
      "Removed nightly.",
    );
    // The card is gone: the focus goes to the list's heading.
    await waitFor(() => {
      expect(
        screen.getByRole("heading", { name: "Agents on this instance" }),
      ).toHaveFocus();
    });
  });

  it("marks a token by the exact time left, so 13.2 days counts", async () => {
    const agent = reflector();
    serve({
      agents: [
        {
          ...agent,
          tokens: [{ ...agent.tokens[0]!, expires_at: inDays(13.2) }],
        },
      ],
    });
    renderApp("/admin/agents");

    const card = await cardFor("curator");
    expect(card).toHaveTextContent("Ends in 14 days.");
  });

  it("holds the add button back until the list has answered", async () => {
    apiMock.mockImplementation(
      answersFor({
        "/auth/me": () =>
          meResponse({ user: userFixture({ name: "root", role: "admin" }) }),
        "/domains": domainsResponse,
        "/agents": () => new Promise(() => undefined),
      }),
    );
    renderApp("/admin/agents");

    const create = await screen.findByRole("button", { name: "Add agent" });
    expect(create).toHaveAttribute("aria-disabled", "true");
    await userEvent.type(screen.getByLabelText("Name"), "early");
    await userEvent.click(create);
    expect(sent("/agents", "POST")).toBe(false);
  });

  it("gives a second token a fresh field with the focus and no old status", async () => {
    const writeText = vi.fn<(text: string) => Promise<void>>(() =>
      Promise.resolve(),
    );
    Object.defineProperty(navigator, "clipboard", {
      value: { writeText },
      configurable: true,
    });
    serve(
      {},
      {
        "/agents/nightly/tokens": () => ({
          id: 5,
          label: "a",
          expires_at: inDays(90),
          token: "cag_first",
        }),
        "/agents/curator/tokens": () => ({
          id: 6,
          label: "b",
          expires_at: inDays(90),
          token: "cag_second",
        }),
      },
    );
    renderApp("/admin/agents");

    await userEvent.click(
      within(await cardFor("Nightly runner")).getByRole("button", {
        name: "Issue a token for nightly",
      }),
    );
    const first = await screen.findByRole("group", {
      name: "Token for nightly",
    });
    await userEvent.click(
      within(first).getByRole("button", { name: "Copy the token" }),
    );
    await waitFor(() => {
      expect(within(first).getByRole("status")).toHaveTextContent("Copied");
    });

    await userEvent.click(
      within(await cardFor("curator")).getByRole("button", {
        name: "Issue a token for curator",
      }),
    );
    const second = await screen.findByRole("group", {
      name: "Token for curator",
    });
    const field = within(second).getByLabelText("Token for curator");
    expect(field).toHaveValue("cag_second");
    expect(field).toHaveFocus();
    expect(within(second).getByRole("status")).toHaveTextContent("");
  });

  it("shows only the row being revoked as pending", async () => {
    const agent = nightly();
    serve(
      {
        agents: [
          {
            ...agent,
            tokens: [
              agent.tokens[0]!,
              { ...agent.tokens[0]!, id: 7, label: "other" },
            ],
          },
        ],
      },
      { "/agents/nightly/tokens/2": () => new Promise(() => undefined) },
    );
    renderApp("/admin/agents");

    const card = await cardFor("Nightly runner");
    await userEvent.click(
      within(card).getByRole("button", { name: "Revoke soon (token 2)" }),
    );
    await userEvent.click(
      within(card).getByRole("button", { name: "Confirm revoke of token 2" }),
    );
    await waitFor(() => {
      expect(
        within(card).getByRole("button", { name: "Revoke soon (token 2)" }),
      ).toHaveAttribute("aria-disabled", "true");
    });
    expect(
      within(card).getByRole("button", { name: "Revoke other (token 7)" }),
    ).toHaveAttribute("aria-disabled", "false");
  });

  it("holds every change back on a read-only instance", async () => {
    serve({}, {}, true);
    renderApp("/admin/agents");

    const card = await cardFor("Nightly runner");
    expect(screen.getByRole("button", { name: "Add agent" })).toHaveAttribute(
      "aria-disabled",
      "true",
    );
    expect(
      within(card).getByRole("button", { name: "Remove nightly" }),
    ).toHaveAttribute("aria-disabled", "true");
    expect(
      within(card).getByRole("button", { name: "Issue a token for nightly" }),
    ).toHaveAttribute("aria-disabled", "true");
  });

  it("a refused new agent says so in its form", async () => {
    serve(
      {},
      {
        "/agents": () => {
          throw new ApiProblem(409, "Conflict", "the name is taken");
        },
      },
    );
    renderApp("/admin/agents");
    await cardFor("curator");
    const form = screen.getByRole("region", { name: "Add an agent" });
    const name = within(form).getByLabelText("Name");
    await userEvent.type(name, "nightly");
    await userEvent.click(
      within(form).getByRole("button", { name: "Add agent" }),
    );
    expect(await within(form).findByRole("alert")).toHaveTextContent(
      "the name is taken",
    );
    expect(name).toHaveValue("nightly");
    await waitFor(() => {
      expect(name).toHaveFocus();
    });
  });

  it("a new token is shown in the agent's own card, and Done gives the focus back", async () => {
    serve(
      {},
      {
        "/agents/curator/tokens": () => ({
          id: 6,
          label: "b",
          expires_at: inDays(90),
          token: "cag_second",
        }),
      },
    );
    renderApp("/admin/agents");
    const card = await cardFor("curator");
    const issue = within(card).getByRole("button", {
      name: "Issue a token for curator",
    });
    await userEvent.click(issue);
    const shown = await within(card).findByRole("group", {
      name: "Token for curator",
    });
    expect(
      within(card).getByText("Issued a token for curator."),
    ).toHaveAttribute("role", "status");
    await userEvent.click(within(shown).getByRole("button", { name: "Done" }));
    expect(issue).toHaveFocus();
    // The sentence goes with the token it was about.
    expect(screen.queryByText("Issued a token for curator.")).toBeNull();
  });

  it("the first token is shown with the form, and Done gives the focus back", async () => {
    serve(
      {},
      {
        "/agents": () => ({
          agent: { ...reflector(), name: "ada", display: "Ada" },
          token: {
            id: 9,
            label: "x",
            expires_at: inDays(90),
            token: "cag_first",
          },
        }),
      },
    );
    renderApp("/admin/agents");
    await cardFor("curator");
    const form = screen.getByRole("region", { name: "Add an agent" });
    await userEvent.type(within(form).getByLabelText("Name"), "ada");
    const add = within(form).getByRole("button", { name: "Add agent" });
    await userEvent.click(add);
    await within(form).findByDisplayValue("cag_first");
    expect(within(form).getByText("Added ada.")).toBeVisible();
    await userEvent.click(within(form).getByRole("button", { name: "Done" }));
    expect(add).toHaveFocus();
    expect(screen.queryByText("Added ada.")).toBeNull();
  });

  it("each refusal stands beside its button, one in a card at a time", async () => {
    const no = (sentence: string) => () => {
      throw new ApiProblem(409, "Conflict", sentence);
    };
    serve(
      {},
      {
        "/agents/nightly/tokens": no("two tokens are live"),
        "/agents/curator/tokens": no("curator was refused"),
        "/agents/nightly/tokens/2": no("no such token"),
        "/agents/nightly": no("the agent is at work"),
      },
    );
    renderApp("/admin/agents");
    const other = await cardFor("curator");
    await userEvent.click(
      within(other).getByRole("button", { name: "Issue a token for curator" }),
    );
    await within(other).findByRole("alert");

    const card = await cardFor("Nightly runner");
    await userEvent.click(
      within(card).getByRole("button", { name: "Issue a token for nightly" }),
    );
    const form = within(card).getByRole("form", {
      name: "New token for nightly",
    });
    expect(await within(form).findByRole("alert")).toHaveTextContent(
      "two tokens are live",
    );

    await userEvent.click(
      within(card).getByRole("button", { name: "Revoke soon (token 2)" }),
    );
    await userEvent.click(
      within(card).getByRole("button", { name: "Confirm revoke of token 2" }),
    );
    const table = within(card).getByRole("table");
    expect(await within(table).findByRole("alert")).toHaveTextContent(
      "no such token",
    );
    expect(within(card).getAllByRole("alert")).toHaveLength(1);

    const remove = within(card).getByRole("button", { name: "Remove nightly" });
    await userEvent.click(remove);
    await userEvent.click(
      within(card).getByRole("button", { name: "Confirm remove of nightly" }),
    );
    await waitFor(() => {
      expect(within(card).getByRole("alert")).toHaveTextContent(
        "the agent is at work",
      );
    });
    expect(remove).toHaveFocus();
    expect(within(other).getByRole("alert")).toHaveTextContent(
      "curator was refused",
    );
  });

  it("says a removed agent beside the heading that takes the focus", async () => {
    serve({}, { "/agents/nightly": () => undefined });
    renderApp("/admin/agents");
    const card = await cardFor("Nightly runner");
    await userEvent.click(
      within(card).getByRole("button", { name: "Remove nightly" }),
    );
    await userEvent.click(
      within(card).getByRole("button", { name: "Confirm remove of nightly" }),
    );
    const list = screen.getByRole("region", {
      name: "Agents on this instance",
    });
    const said = await within(list).findByText("Removed nightly.");
    expect(
      said.compareDocumentPosition(within(list).getByRole("list")) &
        Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
  });
});

describe("a shown token stays with what it is about", () => {
  /** An agent named ada and its first token, as the server makes them. */
  function ada(): Agent {
    return {
      ...reflector(),
      name: "ada",
      display: "Ada",
      tokens: [{ ...reflector().tokens[0]!, id: 9, label: "first" }],
    };
  }

  /** A server that keeps its agents, with a list that can be broken. */
  function live() {
    const state = {
      agents: [nightly()],
      broken: false,
      refuse: false,
      next: 20,
      secret: null as string | null,
      remove: (): unknown => undefined,
    };
    const no = (sentence: string): never => {
      throw new ApiProblem(409, "Conflict", sentence);
    };
    apiMock.mockImplementation(
      answersFor({
        "/auth/me": () =>
          meResponse({ user: userFixture({ name: "root", role: "admin" }) }),
        "/domains": domainsResponse,
        "/agents": (_path, init) => {
          if (init?.method === "POST") {
            const body = JSON.parse(init.body as string) as { name: string };
            if (body.name !== "ada" && body.name !== "eng") no("name taken");
            const made = { ...ada(), name: body.name, display: body.name };
            // The server never gives an id a second time.
            const again = state.secret !== null;
            const id = body.name !== "ada" ? 10 : again ? 11 : 9;
            made.tokens = [{ ...made.tokens[0]!, id }];
            state.agents = [...state.agents, made];
            return {
              agent: made,
              token: {
                id,
                label: "first",
                expires_at: inDays(90),
                token: state.secret ?? `cag_${body.name}`,
              },
            };
          }
          if (state.broken) {
            throw new ApiProblem(422, "broken", "the list is broken");
          }
          return {
            agents: state.agents,
            auth_mcp: true,
            listens_on_network: true,
            auth_mcp_source: "on (set)",
          };
        },
        "/agents/ada": () => {
          const answer = state.remove();
          state.agents = state.agents.filter((agent) => agent.name !== "ada");
          return answer;
        },
        "/agents/nightly": () => state.remove(),
        "/agents/ada/tokens/9": () => undefined,
        "/agents/nightly/tokens": () => {
          if (state.refuse) no("two tokens are live");
          const id = state.next++;
          // No label was typed, so the server names both after the day.
          const label = "issued 2026-12-28";
          const [first, ...others] = state.agents;
          state.agents = [
            {
              ...first!,
              tokens: [
                ...first!.tokens,
                { ...reflector().tokens[0]!, id, label },
              ],
            },
            ...others,
          ];
          return {
            id,
            label,
            expires_at: inDays(90),
            token: `cag_${String(id)}`,
          };
        },
        "/agents/nightly/tokens/20": () => undefined,
      }),
    );
    return state;
  }

  async function add(name: string) {
    await userEvent.type(screen.getByLabelText("Name"), name);
    await userEvent.click(screen.getByRole("button", { name: "Add agent" }));
  }

  function readAgain() {
    act(() => {
      focusManager.setFocused(false);
      focusManager.setFocused(true);
      focusManager.setFocused(undefined);
    });
  }

  it("removing the agent just added takes its dead token away", async () => {
    live();
    renderApp("/admin/agents");
    await cardFor("Nightly runner");
    await add("ada");
    await screen.findByDisplayValue("cag_ada");
    const card = await cardFor("ada");
    await userEvent.click(
      within(card).getByRole("button", { name: "Remove ada" }),
    );
    await userEvent.click(
      within(card).getByRole("button", { name: "Confirm remove of ada" }),
    );
    await screen.findByText("Removed ada.");
    expect(screen.queryByDisplayValue("cag_ada")).toBeNull();
    expect(screen.queryByText("Added ada.")).toBeNull();
  });

  it("removing one new agent leaves the token of the other", async () => {
    live();
    renderApp("/admin/agents");
    await cardFor("Nightly runner");
    await add("ada");
    await screen.findByDisplayValue("cag_ada");
    await add("eng");
    await screen.findByDisplayValue("cag_eng");
    const card = await cardFor("ada");
    await userEvent.click(
      within(card).getByRole("button", { name: "Remove ada" }),
    );
    await userEvent.click(
      within(card).getByRole("button", { name: "Confirm remove of ada" }),
    );
    await screen.findByText("Removed ada.");
    expect(screen.queryByDisplayValue("cag_ada")).toBeNull();
    expect(screen.queryByText("Added ada.")).toBeNull();
    // The other new agent is still there, and so is its token.
    expect(screen.getByDisplayValue("cag_eng")).toBeVisible();
    expect(screen.getByText("Added eng.")).toBeVisible();
  });

  it("two new agents keep a token each, with a Done each", async () => {
    live();
    renderApp("/admin/agents");
    await cardFor("Nightly runner");
    await add("ada");
    await screen.findByDisplayValue("cag_ada");
    await add("eng");
    const second = await screen.findByRole("group", { name: "Token for eng" });
    expect(screen.getByDisplayValue("cag_ada")).toBeVisible();
    await userEvent.click(within(second).getByRole("button", { name: "Done" }));
    expect(screen.queryByDisplayValue("cag_eng")).toBeNull();
    expect(screen.queryByText("Added eng.")).toBeNull();
    expect(screen.getByDisplayValue("cag_ada")).toBeVisible();
  });

  it("Issue token looks off where nothing may change, as Add agent does", async () => {
    serve({}, {}, true);
    renderApp("/admin/agents");
    const card = await cardFor("Nightly runner");
    const issue = within(card).getByRole("button", {
      name: "Issue a token for nightly",
    });
    expect(issue).toHaveAttribute("aria-disabled", "true");
    expect(issue).toHaveAttribute("data-off", "true");
  });

  it("two tokens of one agent stay apart, and a revoke takes only its own", async () => {
    live();
    renderApp("/admin/agents");
    const card = await cardFor("Nightly runner");
    const issue = within(card).getByRole("button", {
      name: "Issue a token for nightly",
    });
    await userEvent.click(issue);
    await within(card).findByDisplayValue("cag_20");
    await userEvent.click(issue);
    await within(card).findByDisplayValue("cag_21");
    const first = within(card).getByRole("group", {
      name: "Token for nightly (issued 2026-12-28, token 20)",
    });
    const second = within(card).getByRole("group", {
      name: "Token for nightly (issued 2026-12-28, token 21)",
    });
    expect(within(first).getByDisplayValue("cag_20")).toBeVisible();
    expect(within(second).getByDisplayValue("cag_21")).toBeVisible();

    await userEvent.click(
      await within(card).findByRole("button", {
        name: "Revoke issued 2026-12-28 (token 20)",
      }),
    );
    await userEvent.click(
      within(card).getByRole("button", { name: "Confirm revoke of token 20" }),
    );
    await within(card).findByText("Revoked issued 2026-12-28 of nightly.");
    expect(within(card).queryByDisplayValue("cag_20")).toBeNull();
    expect(within(card).getByDisplayValue("cag_21")).toBeVisible();
  });

  it("no token enters the mutation cache, also not with a remove that is refused", async () => {
    const state = live();
    state.remove = () => {
      throw new ApiProblem(409, "Conflict", "it holds drafts");
    };
    renderApp("/admin/agents");
    const card = await cardFor("Nightly runner");
    await userEvent.click(
      within(card).getByRole("button", { name: "Issue a token for nightly" }),
    );
    await within(card).findByDisplayValue("cag_20");
    await add("ada");
    await screen.findByDisplayValue("cag_ada");
    for (const name of ["nightly", "ada"]) {
      await userEvent.click(
        screen.getByRole("button", { name: `Remove ${name}` }),
      );
      await userEvent.click(
        screen.getByRole("button", { name: `Confirm remove of ${name}` }),
      );
      await waitFor(() => {
        expect(screen.getAllByText("it holds drafts").length).toBe(
          name === "ada" ? 2 : 1,
        );
      });
    }
    // Refused, so both are live and still shown.
    expect(screen.getByDisplayValue("cag_20")).toBeVisible();
    expect(screen.getByDisplayValue("cag_ada")).toBeVisible();
    const kept = JSON.stringify(built.client?.getMutationCache().getAll());
    expect(kept).toContain("it holds drafts");
    expect(kept).not.toContain("cag_");
  });

  it("a remove that is answered late leaves the token of a new agent with the name", async () => {
    const state = live();
    let answer: () => void = () => undefined;
    state.remove = () =>
      new Promise<void>((resolve) => {
        answer = resolve;
      });
    renderApp("/admin/agents");
    await cardFor("Nightly runner");
    await add("ada");
    const old = await screen.findByDisplayValue("cag_ada");
    const card = await cardFor("ada");
    await userEvent.click(
      within(card).getByRole("button", { name: "Remove ada" }),
    );
    await userEvent.click(
      within(card).getByRole("button", { name: "Confirm remove of ada" }),
    );
    state.secret = "cag_ada_again";
    await add("ada");
    await screen.findByDisplayValue("cag_ada_again");
    act(() => {
      answer();
    });
    await waitFor(() => {
      expect(old).not.toBeInTheDocument();
    });
    expect(screen.getByDisplayValue("cag_ada_again")).toBeVisible();
  });

  it("revoking a token that is shown takes it off the screen", async () => {
    live();
    renderApp("/admin/agents");
    const card = await cardFor("Nightly runner");
    await add("ada");
    await screen.findByDisplayValue("cag_ada");
    const other = await cardFor("ada");
    await userEvent.click(
      within(other).getByRole("button", { name: "Revoke first (token 9)" }),
    );
    await userEvent.click(
      within(other).getByRole("button", { name: "Confirm revoke of token 9" }),
    );
    await screen.findByText("Revoked first of ada.");
    expect(screen.queryByDisplayValue("cag_ada")).toBeNull();

    await userEvent.click(
      within(card).getByRole("button", { name: "Issue a token for nightly" }),
    );
    await within(card).findByDisplayValue("cag_20");
    await userEvent.click(
      await within(card).findByRole("button", {
        name: "Revoke issued 2026-12-28 (token 20)",
      }),
    );
    await userEvent.click(
      within(card).getByRole("button", { name: "Confirm revoke of token 20" }),
    );
    await screen.findByText("Revoked issued 2026-12-28 of nightly.");
    expect(screen.queryByDisplayValue("cag_20")).toBeNull();
  });

  it("Done takes only the token away, not a refusal that came after it", async () => {
    const state = live();
    renderApp("/admin/agents");
    const card = await cardFor("Nightly runner");
    const issue = within(card).getByRole("button", {
      name: "Issue a token for nightly",
    });
    await userEvent.click(issue);
    const shown = await within(card).findByRole("group", {
      name: "Token for nightly",
    });
    state.refuse = true;
    await userEvent.click(issue);
    await within(card).findByRole("alert");
    expect(shown).toBeInTheDocument();
    await userEvent.click(within(shown).getByRole("button", { name: "Done" }));
    expect(within(card).getByRole("alert")).toHaveTextContent(
      "two tokens are live",
    );

    const form = screen.getByRole("region", { name: "Add an agent" });
    await add("ada");
    const first = await within(form).findByRole("group", {
      name: "Token for ada",
    });
    await add("nightly");
    await within(form).findByRole("alert");
    await userEvent.click(within(first).getByRole("button", { name: "Done" }));
    expect(within(form).getByRole("alert")).toHaveTextContent("name taken");
  });

  it("tokens, answers and typed text survive a list that changes or fails", async () => {
    const state = live();
    renderApp("/admin/agents");
    const card = await cardFor("Nightly runner");
    await add("ada");
    await screen.findByDisplayValue("cag_ada");
    await userEvent.click(
      within(card).getByRole("button", { name: "Issue a token for nightly" }),
    );
    await within(card).findByDisplayValue("cag_20");
    state.refuse = true;
    await userEvent.click(
      within(card).getByRole("button", { name: "Issue a token for nightly" }),
    );
    await within(card).findByRole("alert");
    await userEvent.type(within(card).getByLabelText("Token label"), "typed");
    const survives = () => {
      expect(screen.getByDisplayValue("cag_ada")).toBeVisible();
      expect(within(card).getByDisplayValue("cag_20")).toBeVisible();
      expect(within(card).getByRole("alert")).toHaveTextContent(
        "two tokens are live",
      );
      expect(within(card).getByLabelText("Token label")).toHaveValue("typed");
    };
    state.agents = [reflector(), ...state.agents];
    readAgain();
    await cardFor("curator");
    survives();
    state.broken = true;
    readAgain();
    await screen.findByText("the list is broken");
    survives();
  });
});
