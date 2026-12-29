/**
 * The move dialog: a destination path prefilled with the file the engram
 * lives in and an optional target domain, landing on the engram at its new
 * address once the move answers.
 */

import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { MemoryRouter, useLocation, useNavigationType } from "react-router";
import { beforeEach, describe, expect, it, vi } from "vitest";

import App from "../App";
import { ApiProblem, api } from "../api/client";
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
    ...overrides,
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
      "/graph": () => ({ nodes: [], edges: [], truncated: false, hidden: 0 }),
      ...routes,
    }),
  );
}

beforeEach(() => {
  apiMock.mockReset();
});

describe("the move dialog", () => {
  it("replaces the old address in history, so Back does not land on it", async () => {
    // The old address answers nothing after the move, and a reading page
    // there follows the move forward again: Back would seem to do nothing.
    serve({
      "/domains/eng/move": (_path, init) =>
        init?.method === "POST"
          ? {
              from: { domain: "eng", permalink: "alpha", path: "alpha.md" },
              to: { domain: "eng", path: "guides/alpha.md" },
              cross_domain: false,
              links_rewritten: 0,
            }
          : null,
      "/domains/eng/engrams/guides/alpha": () =>
        detailResponse({ permalink: "guides/alpha" }),
    });
    function Probe() {
      const how = useNavigationType();
      const { pathname } = useLocation();
      return <output data-testid="navigation">{`${how} ${pathname}`}</output>;
    }
    render(
      <MemoryRouter
        initialEntries={["/d/eng", "/d/eng/e/alpha"]}
        initialIndex={1}
      >
        <App />
        <Probe />
      </MemoryRouter>,
    );
    await userEvent.click(
      await screen.findByRole("button", { name: "More actions" }),
    );
    await userEvent.click(
      await screen.findByRole("menuitem", { name: "Move" }),
    );
    const dialog = await screen.findByRole("dialog", { name: /move/i });
    await userEvent.clear(within(dialog).getByLabelText("Destination path"));
    await userEvent.type(
      within(dialog).getByLabelText("Destination path"),
      "guides/alpha",
    );
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Move engram" }),
    );
    await waitFor(() => {
      expect(screen.getByTestId("navigation")).toHaveTextContent(
        "REPLACE /d/eng/e/guides/alpha",
      );
    });
  });

  it("moves to the picked destination and navigates to the new address", async () => {
    const moved = vi.fn(() => ({
      from: { domain: "eng", permalink: "alpha", path: "alpha.md" },
      to: { domain: "eng", path: "guides/alpha.md" },
      cross_domain: false,
      links_rewritten: 3,
    }));
    serve({
      "/domains/eng/move": (_path, init) =>
        init?.method === "POST" ? moved() : null,
      "/domains/eng/engrams/guides/alpha": () =>
        detailResponse({ permalink: "guides/alpha" }),
    });
    renderApp("/d/eng/e/alpha");
    // The header carries Edit alone; retirement and the move are rows in
    // its overflow menu.
    await userEvent.click(
      await screen.findByRole("button", { name: "More actions" }),
    );
    await userEvent.click(
      await screen.findByRole("menuitem", { name: "Move" }),
    );
    const dialog = await screen.findByRole("dialog", { name: /move/i });
    await userEvent.clear(within(dialog).getByLabelText("Destination path"));
    await userEvent.type(
      within(dialog).getByLabelText("Destination path"),
      "guides/alpha",
    );
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Move engram" }),
    );
    await waitFor(() => {
      expect(moved).toHaveBeenCalled();
    });
    // Landed on the engram at its new address, which the screen says as the
    // trail it now lives under: the folder it was moved into is a crumb of
    // its own rather than half of a permalink string.
    //
    // The trail is re-queried on every attempt rather than captured once: a
    // find that resolves before the navigation completes hands back the OLD
    // page's breadcrumb, and that node never receives "guides" no matter how
    // long the assertion waits.
    await waitFor(() => {
      const trail = screen.getByRole("navigation", { name: "Breadcrumb" });
      expect(within(trail).getByText("guides")).toBeInTheDocument();
    });
    // It is the page that was open, so nobody opened another one.
    const landed = "/domains/eng/engrams/guides/alpha";
    const opened = openedFlags(apiMock.mock.calls, landed);
    expect(opened.length).toBeGreaterThan(0);
    expect(opened).not.toContain(true);
    // A move that left nothing behind says nothing: the dialog is gone and
    // there is no notice to dismiss.
    expect(screen.queryByRole("dialog", { name: /move/i })).toBeNull();
  });

  it("holds the dialog open on an attachment warning and travels only on the button", async () => {
    const moved = vi.fn(() => ({
      from: { domain: "eng", permalink: "alpha", path: "alpha.md" },
      to: { domain: "eng", path: "guides/alpha.md" },
      cross_domain: false,
      links_rewritten: 0,
      attachment_warnings: [
        "assets/2026/08/shot.png is referenced but stayed in eng",
      ],
    }));
    serve({
      "/domains/eng/move": (_path, init) =>
        init?.method === "POST" ? moved() : null,
      "/domains/eng/engrams/guides/alpha": () =>
        detailResponse({ permalink: "guides/alpha" }),
    });
    renderApp("/d/eng/e/alpha");
    await userEvent.click(
      await screen.findByRole("button", { name: "More actions" }),
    );
    await userEvent.click(
      await screen.findByRole("menuitem", { name: "Move" }),
    );
    const dialog = await screen.findByRole("dialog", { name: /move/i });
    await userEvent.clear(within(dialog).getByLabelText("Destination path"));
    await userEvent.type(
      within(dialog).getByLabelText("Destination path"),
      "guides/alpha",
    );
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Move engram" }),
    );

    // The move landed; what it left behind is on screen, in the one surface
    // still mounted. Navigating now would take the notice with it.
    await waitFor(() => {
      expect(moved).toHaveBeenCalled();
    });
    expect(within(dialog).getByRole("alert")).toHaveTextContent(
      "assets/2026/08/shot.png is referenced but stayed in eng",
    );
    // Nobody has travelled: the new address has not been read, which is the
    // first thing landing on it would do.
    expect(reads("/domains/eng/engrams/guides/alpha")).toBe(0);

    await userEvent.click(
      within(dialog).getByRole("button", { name: "Continue to the engram" }),
    );
    await waitFor(() => {
      const landed = screen.getByRole("navigation", { name: "Breadcrumb" });
      expect(within(landed).getByText("guides")).toBeInTheDocument();
    });
    expect(screen.queryByRole("dialog", { name: /move/i })).toBeNull();
  });

  it("holds the dialog open on links it could not rewrite and names them", async () => {
    const moved = vi.fn(() => ({
      from: { domain: "eng", permalink: "alpha", path: "alpha.md" },
      to: { domain: "eng", path: "guides/alpha.md" },
      cross_domain: false,
      links_rewritten: 1,
      attachment_warnings: [],
      links_failed: [
        { domain: "eng", path: "beta.md", reason: "the file is locked" },
        { domain: "ops", path: "runbook.md", reason: "" },
      ],
    }));
    serve({
      "/domains/eng/move": (_path, init) =>
        init?.method === "POST" ? moved() : null,
      "/domains/eng/engrams/guides/alpha": () =>
        detailResponse({ permalink: "guides/alpha" }),
    });
    renderApp("/d/eng/e/alpha");
    await userEvent.click(
      await screen.findByRole("button", { name: "More actions" }),
    );
    await userEvent.click(
      await screen.findByRole("menuitem", { name: "Move" }),
    );
    const dialog = await screen.findByRole("dialog", { name: /move/i });
    await userEvent.clear(within(dialog).getByLabelText("Destination path"));
    await userEvent.type(
      within(dialog).getByLabelText("Destination path"),
      "guides/alpha",
    );
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Move engram" }),
    );

    // The move landed and says so; the engrams that still link the old
    // address are listed plainly, the other domain named with its path.
    const listed = await within(dialog).findByRole("status");
    expect(listed).toHaveTextContent(
      "These engrams still link the old address:",
    );
    expect(listed).toHaveTextContent("beta.md (the file is locked)");
    expect(listed).toHaveTextContent("ops / runbook.md");
    expect(within(dialog).getByText("The engram moved.")).toBeInTheDocument();
    // The way on names what it leaves behind, and a long list scrolls
    // inside the dialog rather than pushing the button off screen.
    const onward = within(dialog).getByRole("button", {
      name: "Continue to the engram",
    });
    expect(onward).toHaveAccessibleDescription(
      /These engrams still link the old address:/,
    );
    expect(dialog).toHaveClass("overflow-y-auto");
    expect(within(dialog).queryByRole("alert")).toBeNull();
    expect(reads("/domains/eng/engrams/guides/alpha")).toBe(0);

    await userEvent.click(
      within(dialog).getByRole("button", { name: "Continue to the engram" }),
    );
    await waitFor(() => {
      const landed = screen.getByRole("navigation", { name: "Breadcrumb" });
      expect(within(landed).getByText("guides")).toBeInTheDocument();
    });
    expect(screen.queryByRole("dialog", { name: /move/i })).toBeNull();
  });

  it("repairs a permalink that drifted off its folder in place and says what followed", async () => {
    const moved = vi.fn((init?: RequestInit) => {
      expect(JSON.parse(init?.body as string)).toEqual({
        permalink: "velog/alpha",
        destination: "projects/velog/alpha",
        new_permalink: "path",
      });
      return {
        from: {
          domain: "eng",
          permalink: "velog/alpha",
          path: "projects/velog/alpha.md",
        },
        to: {
          domain: "eng",
          permalink: "projects/velog/alpha",
          path: "projects/velog/alpha.md",
        },
        cross_domain: false,
        links_rewritten: 2,
        references_rewritten: 3,
      };
    });
    serve({
      "/domains/eng/engrams/velog/alpha": () =>
        detailResponse({
          permalink: "velog/alpha",
          path: "projects/velog/alpha.md",
        }),
      "/domains/eng/move": (_path, init) =>
        init?.method === "POST" ? moved(init) : null,
      "/domains/eng/engrams/projects/velog/alpha": () =>
        detailResponse({
          permalink: "projects/velog/alpha",
          path: "projects/velog/alpha.md",
        }),
    });
    renderApp("/d/eng/e/velog/alpha");
    await userEvent.click(
      await screen.findByRole("button", { name: "More actions" }),
    );
    await userEvent.click(
      await screen.findByRole("menuitem", { name: "Move" }),
    );
    const dialog = await screen.findByRole("dialog", { name: /move/i });

    // Prefilled with the file, not the drifted address, and saying the
    // permalink would stay: moving it nowhere changes nothing yet.
    expect(within(dialog).getByLabelText("Destination path")).toHaveValue(
      "projects/velog/alpha",
    );
    expect(within(dialog).getByText("velog/alpha")).toBeInTheDocument();
    expect(
      within(dialog).getByRole("button", { name: "Move engram" }),
    ).toBeDisabled();

    await userEvent.click(
      within(dialog).getByRole("checkbox", {
        name: "Update the permalink to match",
      }),
    );
    expect(
      within(dialog).getByText("projects/velog/alpha"),
    ).toBeInTheDocument();
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Move engram" }),
    );
    await waitFor(() => {
      expect(moved).toHaveBeenCalled();
    });
    expect(
      await screen.findByRole("status", { name: "Moved" }),
    ).toHaveTextContent("Rewrote 3 references in 2 engrams to point here.");
  });

  it("previews a draft keeping its permalink in a reviewing domain", async () => {
    serve({
      "/domains": () => {
        const listing = domainsResponse();
        return {
          ...listing,
          domains: listing.domains.map((entry) => ({
            ...entry,
            review: "overlay",
          })),
        };
      },
    });
    renderApp("/d/eng/e/alpha");
    await userEvent.click(
      await screen.findByRole("button", { name: "More actions" }),
    );
    await userEvent.click(
      await screen.findByRole("menuitem", { name: "Move" }),
    );
    const dialog = await screen.findByRole("dialog", { name: /move/i });
    await userEvent.clear(within(dialog).getByLabelText("Destination path"));
    await userEvent.type(
      within(dialog).getByLabelText("Destination path"),
      "guides/alpha",
    );
    // The draft carries its address along unless asked, so the preview says
    // "alpha" and the offer to match the folder is there.
    expect(within(dialog).getByText("alpha")).toBeInTheDocument();
    await userEvent.click(
      within(dialog).getByRole("checkbox", {
        name: "Update the permalink to match",
      }),
    );
    expect(within(dialog).getByText("guides/alpha")).toBeInTheDocument();
  });

  it("offers no permalink update when the permalink already follows the file", async () => {
    serve();
    renderApp("/d/eng/e/alpha");
    await userEvent.click(
      await screen.findByRole("button", { name: "More actions" }),
    );
    await userEvent.click(
      await screen.findByRole("menuitem", { name: "Move" }),
    );
    const dialog = await screen.findByRole("dialog", { name: /move/i });
    await userEvent.clear(within(dialog).getByLabelText("Destination path"));
    await userEvent.type(
      within(dialog).getByLabelText("Destination path"),
      "guides/alpha",
    );
    // In step with its path, so it follows the file on its own.
    expect(within(dialog).getByText("guides/alpha")).toBeInTheDocument();
    expect(
      within(dialog).queryByRole("checkbox", {
        name: "Update the permalink to match",
      }),
    ).toBeNull();
  });

  it("moves the tree on, so the sidebar shows the new address", async () => {
    const moved = vi.fn(() => ({
      from: { domain: "eng", permalink: "alpha", path: "alpha.md" },
      to: { domain: "eng", path: "guides/alpha.md" },
      cross_domain: false,
      links_rewritten: 0,
    }));
    serve({
      "/domains/eng/move": (_path, init) =>
        init?.method === "POST" ? moved() : null,
      "/domains/eng/engrams/guides/alpha": () =>
        detailResponse({ permalink: "guides/alpha" }),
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
    // it be asked for again.
    const before = trees().length;

    await userEvent.click(
      await screen.findByRole("button", { name: "More actions" }),
    );
    await userEvent.click(
      await screen.findByRole("menuitem", { name: "Move" }),
    );
    const dialog = await screen.findByRole("dialog", { name: /move/i });
    await userEvent.clear(within(dialog).getByLabelText("Destination path"));
    await userEvent.type(
      within(dialog).getByLabelText("Destination path"),
      "guides/alpha",
    );
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Move engram" }),
    );

    await waitFor(() => {
      expect(moved).toHaveBeenCalled();
    });
    // A move is exactly the write that changes the shape of a domain, so the
    // tree is read again rather than left pointing at where the engram was.
    await waitFor(() => {
      expect(trees().length).toBeGreaterThan(before);
    });
  });
});

describe("the focus after the move dialog", () => {
  async function openWithKeys() {
    const more = await screen.findByRole("button", { name: "More actions" });
    more.focus();
    await userEvent.keyboard("{Enter}");
    (await screen.findByRole("menuitem", { name: "Move" })).focus();
    await userEvent.keyboard("{Enter}");
    const dialog = await screen.findByRole("dialog", { name: /move/i });
    const field = within(dialog).getByLabelText("Destination path");
    await waitFor(() => {
      expect(field).toHaveFocus();
    });
    return { more, field };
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

  it("a finished move leaves the focus to the new page", async () => {
    serve({
      "/domains/eng/move": () => ({
        from: { domain: "eng", permalink: "alpha", path: "alpha.md" },
        to: { domain: "eng", path: "guides/alpha.md" },
        cross_domain: false,
        links_rewritten: 0,
      }),
      "/domains/eng/engrams/guides/alpha": () =>
        detailResponse({ permalink: "guides/alpha" }),
    });
    renderApp("/d/eng/e/alpha");
    const { field } = await openWithKeys();
    await userEvent.clear(field);
    await userEvent.type(field, "guides/alpha{Enter}");
    await waitFor(() => {
      expect(screen.getByRole("main")).toHaveFocus();
    });
    // Also once the timer has passed in which a dialog gives the focus back.
    await new Promise((resolve) => {
      setTimeout(resolve, 50);
    });
    expect(screen.getByRole("main")).toHaveFocus();
  });

  it("a move that keeps the address gives the focus back to the menu", async () => {
    serve({
      "/domains/eng/engrams/alpha": () =>
        detailResponse({
          permalink: "alpha",
          path: "guides/first.md",
        }),
      "/domains/eng/move": () => ({
        from: { domain: "eng", permalink: "alpha", path: "guides/first.md" },
        to: { domain: "eng", permalink: "alpha", path: "guides/second.md" },
        cross_domain: false,
        links_rewritten: 0,
      }),
    });
    renderApp("/d/eng/e/alpha");
    const { field } = await openWithKeys();
    await userEvent.clear(field);
    await userEvent.type(field, "guides/second{Enter}");
    await waitFor(() => {
      expect(screen.queryByRole("dialog")).toBeNull();
    });
    await waitFor(() => {
      expect(
        screen.getByRole("button", { name: "More actions" }),
      ).toHaveFocus();
    });
  });
});

/** How many times one route was asked for. */
function reads(route: string): number {
  return apiMock.mock.calls.filter(([path]) => path === route).length;
}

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

describe("a move dialog without the domain list", () => {
  it("says the domains could not be read", async () => {
    serve({ "/domains": broken });
    renderApp("/d/eng/e/alpha");
    await userEvent.click(
      await screen.findByRole("button", { name: "More actions" }),
    );
    await userEvent.click(
      await screen.findByRole("menuitem", { name: "Move" }),
    );
    const dialog = await screen.findByRole("dialog", { name: /move/i });
    expect(
      await within(dialog).findByText(
        "The domains could not be read.",
        {},
        LATE,
      ),
    ).toHaveAttribute("role", "alert");
  }, 15000);
});
