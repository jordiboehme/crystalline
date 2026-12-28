/**
 * The guided retire flow: three statuses, a successor picker gated to
 * "superseded", an optional valid_to bound, and the hard delete folded
 * behind it with an inbound-link warning fed by the graph neighborhood
 * rather than the detail payload's capped inbound sample.
 *
 * Mounted through `renderApp` on the engram page, the way `EngramEditor.test.tsx`
 * mounts the editor: the dialog needs the page's own cache wiring to prove the
 * retire status change lands optimistically, before any round trip answers.
 */

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { MemoryRouter, useLocation } from "react-router";
import { beforeEach, describe, expect, it, vi } from "vitest";

import App from "../App";
import { ApiProblem, api } from "../api/client";
import { RetireDialog } from "./RetireDialog";
import { domainEngramsRoot, singlePage } from "../api/engrams";
import { RETIRED_CLASS } from "../lifecycle";
import {
  answersFor,
  domainsResponse,
  meResponse,
  openedFlags,
  renderApp,
  userFixture,
} from "../test/harness";

// Above roughly load average 33 this file's slower tests exceed the 5000 ms
// default (a threshold effect measured 2026-08-14, plans history); the raise
// keeps a loaded machine from reading as a failure. Never raise the global
// default to hide this.
vi.setConfig({ testTimeout: 15000 });

vi.mock("../api/client", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../api/client")>();
  return { ...actual, api: vi.fn(), setCsrfToken: vi.fn() };
});

const apiMock = vi.mocked(api);

/** The detail payload, in the engine's own shape - mirrors EngramEditor.test.tsx. */
function detailResponse(overrides: Record<string, unknown> = {}) {
  return {
    domain: "eng",
    permalink: "alpha",
    title: "Alpha",
    url: "crystalline://eng/alpha",
    path: "alpha.md",
    content:
      "---\ntitle: Alpha\npermalink: alpha\nstatus: stable\ntype: engram\n---\n\n# Alpha\n\nA rule.\n",
    checksum: "3f8a1c05e2",
    frontmatter: { engram_type: "engram", status: "stable", tags: [] },
    observations: [],
    relations: [],
    links: [],
    inbound: { count: 1, refs: [] },
    ...overrides,
  };
}

/** The neighborhood: one inbound neighbor, Citer, pointing at Alpha. */
function graphResponse() {
  return {
    nodes: [
      {
        id: 1,
        domain: "eng",
        permalink: "alpha",
        title: "Alpha",
        status: "stable",
        type: "engram",
      },
      {
        id: 2,
        domain: "eng",
        permalink: "citer",
        title: "Citer",
        status: "stable",
        type: "engram",
      },
    ],
    edges: [{ from: 2, to: 1, rel_type: "relates_to" }],
    truncated: false,
    hidden: 0,
  };
}

function serve(
  routes: Record<string, (path: string, init?: RequestInit) => unknown> = {},
) {
  apiMock.mockImplementation(
    answersFor({
      "/auth/me": () => meResponse({ user: userFixture() }),
      "/domains": domainsResponse,
      "/domains/eng/engrams/alpha": () => detailResponse(),
      "/graph": () => graphResponse(),
      ...routes,
    }),
  );
}

beforeEach(() => {
  apiMock.mockReset();
});

describe("the retire dialog", () => {
  it("sets a retired engram apart among those that point here", async () => {
    const graph = graphResponse();
    serve({
      "/graph": () => ({
        ...graph,
        nodes: graph.nodes.map((node) =>
          node.permalink === "citer" ? { ...node, status: "archived" } : node,
        ),
      }),
    });
    renderApp("/d/eng/e/alpha");
    await userEvent.click(
      await screen.findByRole("button", { name: "More actions" }),
    );
    await userEvent.click(
      await screen.findByRole("menuitem", { name: "Retire" }),
    );
    const dialog = await screen.findByRole("dialog", { name: /retire/i });
    await userEvent.click(
      within(dialog).getByRole("button", {
        name: "Delete permanently instead",
      }),
    );
    const citer = await within(dialog).findByText("Citer");
    expect(citer).toHaveClass(RETIRED_CLASS);
    expect(citer.className).not.toContain("opacity-");
  });

  it("retires with successor and valid_to, optimistically", async () => {
    const retired = vi.fn(() => ({
      domain: "eng",
      permalink: "alpha",
      status: "superseded",
      successor: "beta",
    }));
    serve({
      "/domains/eng/retire": (_path, init) =>
        init?.method === "POST" ? retired() : null,
      "/search": () =>
        singlePage([
          {
            domain: "eng",
            permalink: "beta",
            title: "Beta",
            type: null,
            status: null,
            tags: [],
            kind: null,
            line: null,
            snippet: null,
            recordedAt: null,
          },
        ]),
    });
    renderApp("/d/eng/e/alpha");
    // The header carries Edit alone; retirement and the move are rows in
    // its overflow menu.
    await userEvent.click(
      await screen.findByRole("button", { name: "More actions" }),
    );
    await userEvent.click(
      await screen.findByRole("menuitem", { name: "Retire" }),
    );
    const dialog = await screen.findByRole("dialog", { name: /retire/i });
    await userEvent.click(
      within(dialog).getByRole("radio", { name: "superseded" }),
    );
    await userEvent.type(within(dialog).getByLabelText("Successor"), "Beta");
    await userEvent.click(
      await within(dialog).findByRole("option", { name: /Beta/ }),
    );
    await userEvent.type(
      within(dialog).getByLabelText("Valid to"),
      "2026-08-09",
    );
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Retire engram" }),
    );
    await waitFor(() => {
      expect(retired).toHaveBeenCalled();
    });
    const call = apiMock.mock.calls.find(
      ([sent]) => sent === "/domains/eng/retire",
    );
    const body = call?.[1]?.body;
    if (typeof body !== "string") {
      throw new Error("no retire body");
    }
    expect(JSON.parse(body) as unknown).toEqual({
      permalink: "alpha",
      status: "superseded",
      successor: "beta",
      valid_to: "2026-08-09",
    });
    // Looking for a successor is no search of its own.
    expect(openedFlags(apiMock.mock.calls, "/search")).not.toContain(true);
    // Optimistic: the lifecycle banner is up without a refetch round trip.
    const banner = await screen.findByRole("note");
    expect(within(banner).getByText(/superseded/i)).toBeInTheDocument();
  });

  async function openWithKeys() {
    const more = await screen.findByRole("button", { name: "More actions" });
    more.focus();
    await userEvent.keyboard("{Enter}");
    (await screen.findByRole("menuitem", { name: "Retire" })).focus();
    await userEvent.keyboard("{Enter}");
    const dialog = await screen.findByRole("dialog", { name: /retire/i });
    await waitFor(() => {
      expect(dialog.contains(document.activeElement)).toBe(true);
    });
    return { more, dialog };
  }

  it("Escape gives the focus back to the menu that opened it", async () => {
    serve();
    renderApp("/d/eng/e/alpha");
    const { more } = await openWithKeys();
    await userEvent.keyboard("{Escape}");
    await waitFor(() => {
      expect(more).toHaveFocus();
    });
  });

  it("a delete leaves the focus to the page it lands on", async () => {
    serve({
      "/domains/eng/engrams/alpha": (_path, init) =>
        init?.method === "DELETE" ? null : detailResponse(),
    });
    renderApp("/d/eng/e/alpha");
    const { dialog } = await openWithKeys();
    await userEvent.click(
      within(dialog).getByRole("button", {
        name: "Delete permanently instead",
      }),
    );
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Delete permanently" }),
    );
    await waitFor(() => {
      expect(screen.getByRole("main")).toHaveFocus();
    });
    await new Promise((resolve) => {
      setTimeout(resolve, 50);
    });
    expect(screen.getByRole("main")).toHaveFocus();
  });

  it("a dialog that may not delete draws no permanent delete", async () => {
    serve();
    render(
      <MemoryRouter>
        <QueryClientProvider client={new QueryClient()}>
          <RetireDialog
            engram={detailResponse() as never}
            backlinks={[]}
            canDelete={false}
            onClose={vi.fn()}
          />
        </QueryClientProvider>
      </MemoryRouter>,
    );
    const dialog = await screen.findByRole("dialog", { name: /retire/i });
    expect(
      within(dialog).queryByRole("button", {
        name: "Delete permanently instead",
      }),
    ).toBeNull();
  });

  it("delete hides behind retire and warns with who points here", async () => {
    const deleted = vi.fn(() => undefined);
    serve({
      "/domains/eng/engrams/alpha": (_path, init) =>
        init?.method === "DELETE" ? deleted() : detailResponse(),
    });
    renderApp("/d/eng/e/alpha");
    // The header carries Edit alone; retirement and the move are rows in
    // its overflow menu.
    await userEvent.click(
      await screen.findByRole("button", { name: "More actions" }),
    );
    await userEvent.click(
      await screen.findByRole("menuitem", { name: "Retire" }),
    );
    const dialog = await screen.findByRole("dialog", { name: /retire/i });
    await userEvent.click(
      within(dialog).getByRole("button", {
        name: "Delete permanently instead",
      }),
    );
    // The warning names the inbound neighbor the graph reported.
    expect(await within(dialog).findByText(/Citer/)).toBeInTheDocument();
    expect(
      within(dialog).getByText(/1 reference into this engram would break/i),
    ).toBeInTheDocument();
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Delete permanently" }),
    );
    await waitFor(() => {
      expect(deleted).toHaveBeenCalled();
    });
    const call = apiMock.mock.calls.find(
      ([, init]) => init?.method === "DELETE",
    );
    expect(call?.[1]?.headers).toEqual({ "If-Match": '"3f8a1c05e2"' });
  });

  it("a delete lands on the engram view, even when the domain opens on its Reflection", async () => {
    serve({
      "/domains/eng/engrams/alpha": (_path, init) =>
        init?.method === "DELETE" ? undefined : detailResponse(),
      "/domains/eng/reflection": () => ({
        domain: "eng",
        state: "on",
        home: "local",
        home_url: null,
        right: "curate",
        engrams_visible: true,
        pending_engrams: [],
      }),
    });
    function LocationProbe() {
      const location = useLocation();
      return <div data-testid="probe">{location.pathname}</div>;
    }
    render(
      <MemoryRouter initialEntries={["/d/eng/e/alpha"]}>
        <App />
        <LocationProbe />
      </MemoryRouter>,
    );
    await userEvent.click(
      await screen.findByRole("button", { name: "More actions" }),
    );
    await userEvent.click(
      await screen.findByRole("menuitem", { name: "Retire" }),
    );
    const dialog = await screen.findByRole("dialog", { name: /retire/i });
    await userEvent.click(
      within(dialog).getByRole("button", {
        name: "Delete permanently instead",
      }),
    );
    await userEvent.click(
      await within(dialog).findByRole("button", { name: "Delete permanently" }),
    );
    await waitFor(() => {
      expect(screen.getByTestId("probe")).toHaveTextContent("/d/eng/engrams");
    });
  });

  it("moves the tree and the listings on, so nothing keeps showing what was retired", async () => {
    const retired = vi.fn(() => ({
      domain: "eng",
      permalink: "alpha",
      status: "archived",
      successor: null,
    }));
    serve({
      "/domains/eng/retire": (_path, init) =>
        init?.method === "POST" ? retired() : null,
      "/domains/eng/tree": () => ({
        domain: "eng",
        path: "/",
        folders: [],
        engrams: [
          {
            permalink: "alpha",
            title: "Alpha",
            type: "engram",
            status: "stable",
            path: "alpha.md",
          },
        ],
      }),
    });
    renderApp("/d/eng/e/alpha");
    await screen.findByRole("link", { name: "Alpha" });
    // The tree is fresh for a minute, so nothing but an invalidation can make
    // it be asked for again while this screen sits still.
    const before = trees().length;
    // The listings are the other half, and they cannot be watched the same
    // way: retiring happens on the engram screen, where no list of the domain
    // is mounted to refetch. The call itself is the fact under test - every
    // listing of this domain marked stale, so the next mount of one reads the
    // retired status instead of serving the row it cached before the write.
    // The spy calls through, so nothing about the run changes.
    const invalidated = vi.spyOn(QueryClient.prototype, "invalidateQueries");

    await userEvent.click(
      await screen.findByRole("button", { name: "More actions" }),
    );
    await userEvent.click(
      await screen.findByRole("menuitem", { name: "Retire" }),
    );
    const dialog = await screen.findByRole("dialog", { name: /retire/i });
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Retire engram" }),
    );

    await waitFor(() => {
      expect(retired).toHaveBeenCalled();
    });
    // A retirement is a fade in the tree beside the screen, so the tree is
    // read again rather than left saying the engram is current.
    await waitFor(() => {
      expect(trees().length).toBeGreaterThan(before);
    });
    await waitFor(() => {
      expect(invalidated).toHaveBeenCalledWith(
        expect.objectContaining({ queryKey: domainEngramsRoot("eng") }),
      );
    });
    invalidated.mockRestore();
  });
});

/** Every read of this domain's tree, in order. */
function trees(): string[] {
  return apiMock.mock.calls
    .map(([path]) => path)
    .filter((path) => path.startsWith("/domains/eng/tree"));
}

/** A read the server could not answer. */
function broken(): never {
  throw new ApiProblem(500, "internal", "the read failed");
}

/** Long enough for the one retry a 500 gets. */
const LATE = { timeout: 4000 };

describe("a retire dialog whose reads failed", () => {
  async function openRetire(): Promise<HTMLElement> {
    renderApp("/d/eng/e/alpha");
    await userEvent.click(
      await screen.findByRole("button", { name: "More actions" }),
    );
    await userEvent.click(
      await screen.findByRole("menuitem", { name: "Retire" }),
    );
    return screen.findByRole("dialog", { name: /retire/i });
  }

  it("says the engrams could not be searched", async () => {
    serve({ "/search": broken });
    const dialog = await openRetire();
    await userEvent.click(
      within(dialog).getByRole("radio", { name: "superseded" }),
    );
    await userEvent.type(within(dialog).getByLabelText("Successor"), "Beta");
    expect(
      await within(dialog).findByRole("alert", {}, LATE),
    ).toHaveTextContent("The engrams could not be searched.");
  });

  it("does not count no links when the links could not be read", async () => {
    serve({ "/graph": broken });
    const dialog = await openRetire();
    await userEvent.click(
      within(dialog).getByRole("button", {
        name: "Delete permanently instead",
      }),
    );
    expect(
      await within(dialog).findByText(
        "The links into this engram could not be read.",
        {},
        LATE,
      ),
    ).toHaveAttribute("role", "alert");
    expect(within(dialog).queryByText(/would break/)).toBeNull();
  });
});
