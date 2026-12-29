/**
 * Sharing from the browser: what a share would do, read before anybody commits
 * to doing it, and the outcome read back in place afterwards.
 *
 * Mounted through the domain screen rather than in isolation, for the same
 * reason the proposals card is: the button that opens this dialog is admin-only
 * and lives on that card, and a dialog tested on its own would pass while
 * nothing on the screen could open it.
 */

import { QueryClientProvider } from "@tanstack/react-query";
import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { MemoryRouter } from "react-router";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { ApiProblem, api } from "../api/client";
import { AuthProvider } from "../auth/AuthProvider";
import { createQueryClient } from "../query/client";
import { Tooltips } from "./primitives";
import ShareDialogBody from "./ShareDialogBody";
import { acrossElements } from "../test/assert";
import type { Answer } from "../test/harness";
import { repeatEnter } from "../test/heldEnter";
import {
  answersFor,
  defaultPolicyRows,
  domainsResponse,
  manifestSectionsResponse,
  meResponse,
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

/**
 * The sync status in the shape the real route sends. A team domain with one
 * open proposal, which is what puts the card on the screen; the share button
 * lives in its header either way.
 */
function syncResponse(overrides: Record<string, unknown> = {}) {
  return {
    domain: "eng",
    mode: "github",
    repo: "acme/knowledge",
    branch: "main",
    base_commit: "9f3c1a2",
    behind: false,
    local_changes: 1,
    last_checked: "2026-08-21T08:00:00Z",
    probe_error: null,
    connection: { connected: true, user: "octo", token_store: "keychain" },
    open_proposals: [
      {
        number: 4,
        url: "https://github.com/acme/knowledge/pull/4",
        title: "Refine 2 engrams in eng",
        status: "Open",
        review_state: null,
        amended_upstream: false,
        feedback: [],
        updated_at: null,
      },
    ],
    declined_proposals: [],
    conflicts: [],
    ...overrides,
  };
}

function serve(routes: Record<string, Answer> = {}) {
  apiMock.mockImplementation(
    answersFor({
      "/auth/me": () => meResponse({ user: userFixture({ role: "admin" }) }),
      "/domains": domainsResponse,
      "/domains/eng/manifest": () => ({ domain: "eng", markdown: "# eng\n" }),
      "/domains/eng/tree": () => ({
        domain: "eng",
        path: "/",
        folders: [],
        engrams: [],
      }),
      "/domains/eng/engrams": () => ({
        mode: "text",
        total: 0,
        page: 1,
        limit: 50,
        count: 0,
        hits: [],
      }),
      "/vocabulary": () => ({
        domain: "eng",
        tags: [],
        categories: [],
        relation_types: [],
      }),
      "/domains/eng/sync": () => syncResponse(),
      ...routes,
    }),
  );
}

/** Every path the app asked for, in order. */
function requested(): string[] {
  return apiMock.mock.calls.map((call) => call[0]);
}

/** Whether one element is drawn before another, in document order. */
function precedes(before: Element, after: Element): boolean {
  return (
    (before.compareDocumentPosition(after) &
      Node.DOCUMENT_POSITION_FOLLOWING) !==
    0
  );
}

/** `count` changes of one kind, named apart so each is findable. */
function changesOf(kind: string, count: number, prefix: string) {
  return Array.from({ length: count }, (_unused, index) => ({
    path: `notes/${prefix}-${String(index)}.md`,
    kind,
  }));
}

/** How many times a route was asked for, exactly. */
function reads(path: string): number {
  return requested().filter((asked) => asked === path).length;
}

/** How many shares were started: the POSTs, not the status reads. */
function shareRequests(): number {
  return apiMock.mock.calls.filter(
    ([path, init]) =>
      path === "/domains/eng/sync/share" && init?.method === "POST",
  ).length;
}

/** The body of the request the app sent to `path` with `method`, parsed. */
function sentBody(path: string, method: string): unknown {
  const call = apiMock.mock.calls.find(
    ([sent, init]) => sent === path && init?.method === method,
  );
  if (!call) {
    throw new Error(`no ${method} to ${path}`);
  }
  const body = call[1]?.body;
  if (typeof body !== "string") {
    throw new Error(`the ${method} to ${path} carried no JSON body`);
  }
  return JSON.parse(body) as unknown;
}

/**
 * The connection block of an instance that shares as whoever is acting, rather
 * than as the machine. The owner's own slot rides along on the real report and
 * is deliberately not what the browser reads: the acting identity here is the
 * session's, and `/me/github-identity` is what answers for it.
 */
function personalConnection(overrides: Record<string, unknown> = {}) {
  return {
    connected: true,
    user: "octo",
    token_store: "keychain",
    share_identity: "personal",
    owner_identity: { account: "owner", connected: false, user: null },
    ...overrides,
  };
}

/** The session's own identity, in the wire shape the profile surface sends. */
function identityPayload(overrides: Record<string, unknown> = {}) {
  return {
    account: "ada",
    connected: false,
    login: null,
    connected_at: null,
    token_store: null,
    pending: null,
    error: null,
    ...overrides,
  };
}

/** A plan with something in it, so the dialog has a share to offer. */
function createPlan() {
  return {
    action: "create",
    effective_title: "Share 1 new engram from eng",
    changes: [{ path: "notes/a.md", kind: "added" }],
  };
}

/** Open the dialog off the card's header button, once the card is up. */
async function openShareDialog(): Promise<HTMLElement> {
  const card = await screen.findByRole("region", { name: "Proposals" });
  await userEvent.click(
    within(card).getByRole("button", { name: "Share changes" }),
  );
  return screen.findByRole("dialog", { name: /share/i });
}

beforeEach(() => {
  apiMock.mockReset();
});

describe("the share dialog", () => {
  it("previews the action and shares with an edited title", async () => {
    const shared = vi.fn(() => ({
      outcome: "updated",
      proposal: { number: 4, url: "https://github.com/acme/knowledge/pull/4" },
    }));
    serve({
      "/domains/eng/sync/changes": () => ({
        action: "update",
        number: 4,
        url: "https://github.com/acme/knowledge/pull/4",
        effective_title: "Refine 1 engram in eng",
        changes: [{ path: "notes/a.md", kind: "modified" }],
      }),
      "/domains/eng/sync/share": (_path, init) =>
        init?.method === "POST" ? shared() : null,
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();
    const statusReads = reads("/domains/eng/sync");
    const planReads = reads("/domains/eng/sync/changes");

    // The action line names the update rather than promising a new proposal.
    expect(
      await within(dialog).findByText(/updates proposal #4/i),
    ).toBeInTheDocument();
    // What would go into it, by name: a share nobody can see the contents of
    // is a share nobody can decide about.
    expect(within(dialog).getByText("notes/a.md")).toBeInTheDocument();

    // The title arrives prefilled and editable.
    const title = within(dialog).getByLabelText("Title");
    expect(title).toHaveValue("Refine 1 engram in eng");
    await userEvent.clear(title);
    await userEvent.type(title, "Sharper title");
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Share" }),
    );

    await waitFor(() => {
      expect(shared).toHaveBeenCalled();
    });
    // The author's own words reach the server; an untouched description is
    // left out entirely, so the engine writes the body it would have written.
    expect(sentBody("/domains/eng/sync/share", "POST")).toEqual({
      title: "Sharper title",
    });

    // The outcome is surfaced where the decision was made, rather than the
    // dialog closing on nothing.
    expect(
      await within(dialog).findByText(acrossElements(/updated proposal #4/i)),
    ).toBeInTheDocument();
    // And the line that said what a share WOULD do goes with it. Left
    // standing, the header would sit above the outcome telling somebody their
    // share is still about to happen, which is the one thing the dialog is
    // there to settle.
    expect(within(dialog).queryByText(/sharing updates/i)).toBeNull();
    expect(within(dialog).getByText("Done.")).toBeInTheDocument();
    // And the card behind it reads the status again: the proposal it lists
    // just moved.
    await waitFor(() => {
      expect(reads("/domains/eng/sync")).toBeGreaterThan(statusReads);
    });
    // The plan does not. Its key sits under the `["domains"]` prefix the
    // domain listing is invalidated by, so a plan query left enabled would
    // answer that invalidation with a second `GET /sync/changes` - a route
    // that pulls the origin - to re-plan a share that already happened, and a
    // refetch that then failed would put the planning-error line over an
    // outcome saying the share landed. Waiting for the status above is what
    // makes this a settled answer rather than a race: both invalidations are
    // fired from the one success handler.
    expect(reads("/domains/eng/sync/changes")).toBe(planReads);
  });

  it("sends no title when the prefilled one was left alone", async () => {
    const shared = vi.fn(() => ({
      outcome: "proposed",
      number: 7,
      url: "https://github.com/acme/knowledge/pull/7",
    }));
    serve({
      "/domains/eng/sync/changes": () => ({
        action: "create",
        effective_title: "Share 2 new engrams from eng",
        changes: [
          { path: "notes/a.md", kind: "added" },
          { path: "notes/b.md", kind: "added" },
        ],
      }),
      "/domains/eng/sync/share": (_path, init) =>
        init?.method === "POST" ? shared() : null,
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();

    expect(
      await within(dialog).findByText(/opens a new proposal/i),
    ).toBeInTheDocument();
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Share" }),
    );

    await waitFor(() => {
      expect(shared).toHaveBeenCalled();
    });
    // The prefill is what the server would have generated anyway, and sending
    // it back as an explicit title would retitle a proposal nobody asked to
    // rename. An untouched field means "your title", not "this one".
    expect(sentBody("/domains/eng/sync/share", "POST")).toEqual({});
    expect(
      await within(dialog).findByText(acrossElements(/opened proposal #7/i)),
    ).toBeInTheDocument();
  });

  it("names the team marker a share adds, in the plan and after the share", async () => {
    const marker = {
      path: "MANIFEST.md",
      reason: "marks this repository as a team domain; added once",
    };
    serve({
      "/domains/eng/sync/changes": () => ({
        action: "create",
        effective_title: "Share 1 new engram from eng",
        changes: [{ path: "notes/a.md", kind: "added" }],
        team_marker: marker,
      }),
      "/domains/eng/sync/share": (_path, init) =>
        init?.method === "POST"
          ? {
              outcome: "proposed",
              number: 7,
              url: "https://github.com/acme/knowledge/pull/7",
              team_marker: marker,
            }
          : null,
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();
    const line =
      "MANIFEST.md also travels with this share: it marks this repository as a team domain; added once.";
    expect(await within(dialog).findByText(line)).toBeVisible();
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Share" }),
    );
    expect(
      await within(dialog).findByText(acrossElements(/opened proposal #7/i)),
    ).toBeInTheDocument();
    expect(
      within(dialog).getByText(
        "MANIFEST.md went with this share: it marks this repository as a team domain; added once.",
      ),
    ).toBeVisible();
  });

  it("sends the description somebody wrote, trimmed", async () => {
    const shared = vi.fn(() => ({
      outcome: "proposed",
      number: 7,
      url: "https://github.com/acme/knowledge/pull/7",
    }));
    serve({
      "/domains/eng/sync/changes": () => ({
        action: "create",
        effective_title: "Share 1 new engram from eng",
        changes: [{ path: "notes/a.md", kind: "added" }],
      }),
      "/domains/eng/sync/share": (_path, init) =>
        init?.method === "POST" ? shared() : null,
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();

    await userEvent.type(
      await within(dialog).findByLabelText("Description"),
      "  Sharper wording on the routing rules.  ",
    );
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Share" }),
    );

    await waitFor(() => {
      expect(shared).toHaveBeenCalled();
    });
    // The body of the proposal is the one thing here nobody else can write,
    // so it travels; the whitespace around it does not, and an untouched
    // title still stays behind.
    expect(sentBody("/domains/eng/sync/share", "POST")).toEqual({
      description: "Sharper wording on the routing rules.",
    });
  });

  it("names the layer a new proposal would stack on", async () => {
    serve({
      "/domains/eng/sync/changes": () => ({
        action: "stack",
        effective_title: "Refine 1 engram in eng",
        changes: [{ path: "notes/a.md", kind: "modified" }],
        top_number: 4,
        top_title: "Refine 2 engrams in eng",
      }),
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();

    // A stack is a proposal of its own, so the share is offered rather than
    // refused, and the line says what it would sit on.
    expect(
      await within(dialog).findByText(
        "Will stack a new proposal on top of #4.",
      ),
    ).toBeInTheDocument();
    await waitFor(() => {
      expect(
        within(dialog).getByRole("button", { name: "Share" }),
      ).toBeEnabled();
    });
  });

  it("offers the share on an amend plan, and says what it rebuilds", async () => {
    const shared = vi.fn(() => ({
      outcome: "updated",
      proposal: {
        number: 4,
        url: "https://github.com/acme/knowledge/pull/4",
        stack_number: 42,
        stack_position: [1, 2],
      },
    }));
    serve({
      "/domains/eng/sync/changes": () => ({
        action: "amend",
        effective_title: "Refine 1 engram in eng",
        changes: [{ path: "notes/a.md", kind: "modified" }],
        number: 4,
        url: "https://github.com/acme/knowledge/pull/4",
        layers_above: 1,
      }),
      "/domains/eng/sync/share": (_path, init) =>
        init?.method === "POST" ? shared() : null,
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();

    // An amend puts a fresh commit on a proposal that already exists, so it is
    // shareable like an update - and it says how much work above it would be
    // rebuilt, which is the whole difference from amending the top layer.
    expect(
      await within(dialog).findByText(
        "Sharing amends proposal #4 and re-bases 1 layer above it.",
      ),
    ).toBeInTheDocument();
    await waitFor(() => {
      expect(
        within(dialog).getByRole("button", { name: "Share" }),
      ).toBeEnabled();
    });
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Share" }),
    );

    await waitFor(() => {
      expect(shared).toHaveBeenCalled();
    });
    // The server already planned this target, so nothing names it again: the
    // number travels only when somebody picked a layer of their own.
    expect(sentBody("/domains/eng/sync/share", "POST")).toEqual({});
    expect(
      await within(dialog).findByText(
        acrossElements(/^Updated proposal #4, layer 1 of 2 on stack #42\.$/),
      ),
    ).toBeInTheDocument();
  });

  it("offers the open layers to amend, and names the one that was chosen", async () => {
    const shared = vi.fn(() => ({
      outcome: "updated",
      proposal: { number: 4, url: "https://github.com/acme/knowledge/pull/4" },
    }));
    serve({
      "/domains/eng/sync": () =>
        syncResponse({
          open_proposals: [
            {
              number: 4,
              url: "https://github.com/acme/knowledge/pull/4",
              title: "Refine 2 engrams in eng",
              status: "Open",
              review_state: "changes_requested",
              amended_upstream: false,
              feedback: [],
              updated_at: null,
            },
            {
              number: 7,
              url: "https://github.com/acme/knowledge/pull/7",
              title: "One more pass on the routing",
              status: "Open",
              review_state: null,
              amended_upstream: false,
              feedback: [],
              updated_at: null,
            },
          ],
          stack_number: 42,
        }),
      "/domains/eng/sync/changes": () => ({
        action: "stack",
        effective_title: "Refine 1 engram in eng",
        changes: [{ path: "notes/a.md", kind: "modified" }],
        top_number: 7,
        top_title: "One more pass on the routing",
      }),
      "/domains/eng/sync/share": (_path, init) =>
        init?.method === "POST" ? shared() : null,
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();

    // Stacking on top is the default: acting on a layer's review feedback is
    // the deliberate choice, and it is made by naming the layer.
    const select = await within(dialog).findByLabelText("Proposal");
    expect(select).toHaveValue("");
    await userEvent.selectOptions(select, "4");

    // The one thing somebody amending a lower layer has to know, because the
    // layer above it would simply overwrite the change.
    expect(
      within(dialog).getByText(
        "Changes to files a higher layer already touched belong in that layer instead.",
      ),
    ).toBeVisible();

    await userEvent.click(
      within(dialog).getByRole("button", { name: "Share" }),
    );
    await waitFor(() => {
      expect(shared).toHaveBeenCalled();
    });
    // The chosen layer is the whole of what the choice sends: the prefilled
    // title still stays behind.
    expect(sentBody("/domains/eng/sync/share", "POST")).toEqual({
      proposal: 4,
    });
  });

  it("offers the newest layer first, under the default that stacks", async () => {
    serve({
      "/domains/eng/sync": () =>
        syncResponse({
          open_proposals: [
            {
              number: 4,
              url: "https://github.com/acme/knowledge/pull/4",
              title: "Refine 2 engrams in eng",
              status: "Open",
              review_state: null,
              amended_upstream: false,
              feedback: [],
              updated_at: null,
            },
            {
              number: 7,
              url: "https://github.com/acme/knowledge/pull/7",
              title: "One more pass on the routing",
              status: "Open",
              review_state: null,
              amended_upstream: false,
              feedback: [],
              updated_at: null,
            },
          ],
        }),
      "/domains/eng/sync/changes": () => ({
        action: "stack",
        effective_title: "Refine 1 engram in eng",
        changes: [{ path: "notes/a.md", kind: "modified" }],
        top_number: 7,
        top_title: "One more pass on the routing",
      }),
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();
    const select = await within(dialog).findByLabelText("Proposal");

    // The report orders a chain bottom first, and a picker that repeated that
    // order would put the layer somebody just shared - the one their review
    // feedback is about - at the far end of the list. The layer that is
    // stacked on is the layer most likely to be amended, so it comes first,
    // under the default that stacks a new one over the top of it.
    expect(
      within(select)
        .getAllByRole("option")
        .map((option) => option.textContent),
    ).toEqual([
      "New proposal (stack on top)",
      "Amend #7 - One more pass on the routing",
      "Amend #4 - Refine 2 engrams in eng",
    ]);
  });

  it("groups a long change list by kind and keeps the rest one press away", async () => {
    serve({
      "/domains/eng/sync/changes": () => ({
        action: "create",
        effective_title: "Share 11 engrams from eng",
        changes: [
          ...changesOf("added", 3, "new"),
          ...changesOf("modified", 7, "mod"),
          { path: "notes/gone.md", kind: "deleted" },
        ],
      }),
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();

    // A sweep shares dozens to hundreds of files at once. The count per kind
    // is the shape of the share; the paths are the detail behind it.
    expect(await within(dialog).findByText("Added 3")).toBeVisible();
    expect(within(dialog).getByText("Modified 7")).toBeVisible();
    expect(within(dialog).getByText("Deleted 1")).toBeVisible();

    // A group under the cap is whole, so nothing offers to expand it.
    expect(within(dialog).getByText("notes/new-2.md")).toBeVisible();
    // The one over it shows its first few and counts the rest.
    expect(within(dialog).getByText("notes/mod-4.md")).toBeVisible();
    expect(within(dialog).queryByText("notes/mod-5.md")).toBeNull();

    // The toggle names its own group. Beside its heading the short words are
    // unambiguous, but a dialog with three over-cap groups would otherwise
    // offer three controls all called "and 2 more".
    const more = within(dialog).getByRole("button", {
      name: "Show 2 more modified",
    });
    expect(more).toHaveTextContent("and 2 more");
    expect(more).toHaveAttribute("aria-expanded", "false");
    await userEvent.click(more);

    // Nothing is lost: the whole group is one press away, inside the same
    // scrolling box rather than growing the dialog past the screen.
    expect(within(dialog).getByText("notes/mod-5.md")).toBeVisible();
    expect(within(dialog).getByText("notes/mod-6.md")).toBeVisible();
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Show fewer modified" }),
    );
    expect(within(dialog).queryByText("notes/mod-5.md")).toBeNull();
  });

  it("offers nothing to expand on a group that is exactly full", async () => {
    serve({
      "/domains/eng/sync/changes": () => ({
        action: "create",
        effective_title: "Share 5 new engrams from eng",
        changes: changesOf("added", 5, "new"),
      }),
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();

    // The cap is what a group draws, not what it draws before hiding one: a
    // group that fits exactly is whole, and a toggle over it would open onto
    // nothing.
    expect(await within(dialog).findByText("Added 5")).toBeVisible();
    expect(within(dialog).getByText("notes/new-4.md")).toBeVisible();
    expect(within(dialog).queryByText(/more$/)).toBeNull();
  });

  it("counts the single file over the cap as one", async () => {
    serve({
      "/domains/eng/sync/changes": () => ({
        action: "create",
        effective_title: "Share 6 new engrams from eng",
        changes: changesOf("added", 6, "new"),
      }),
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();

    // One over the cap is the first press worth offering, and it says one
    // rather than rounding up into a plural.
    const more = await within(dialog).findByRole("button", {
      name: "Show 1 more added",
    });
    expect(more).toHaveTextContent("and 1 more");
    expect(within(dialog).queryByText("notes/new-5.md")).toBeNull();
    await userEvent.click(more);
    expect(within(dialog).getByText("notes/new-5.md")).toBeVisible();
  });

  it("says nothing about folder listings ever", async () => {
    serve({
      "/domains/eng/sync/changes": () => ({
        action: "create",
        effective_title: "Share 2 engrams from eng",
        changes: [
          { path: "index.md", kind: "modified" },
          ...changesOf("added", 2, "new"),
          { path: "notes/index.md", kind: "modified" },
          { path: "runbooks/index.md", kind: "added" },
        ],
      }),
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();

    // The engrams are the share. A listing is rebuilt from the engrams beside
    // it and follows the domain's own configuration, so it is neither a row
    // nor a line nor a number anybody here is told about.
    expect(await within(dialog).findByText("Added 2")).toBeVisible();
    expect(within(dialog).queryByText("Modified 2")).toBeNull();
    expect(within(dialog).queryByText("notes/index.md")).toBeNull();
    expect(within(dialog).queryByText(/folder index/)).toBeNull();
  });

  it("draws no list and no line for a plan that only carries listings", async () => {
    serve({
      "/domains/eng/sync/changes": () => ({
        action: "create",
        effective_title: "Refresh the listings in eng",
        changes: [
          { path: "index.md", kind: "modified" },
          { path: "notes/index.md", kind: "modified" },
        ],
      }),
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();

    // Nothing to group and nothing to say: the share still goes, and the
    // button that sends it is live, which is all this plan is about.
    await waitFor(() => {
      expect(
        within(dialog).getByRole("button", { name: "Share" }),
      ).toBeEnabled();
    });
    expect(within(dialog).queryByText(/^Modified /)).toBeNull();
    expect(within(dialog).queryByText(/folder index/)).toBeNull();
  });

  it("badges each change with its kind letter and the word behind it", async () => {
    serve({
      "/domains/eng/sync/changes": () => ({
        action: "create",
        effective_title: "Share 3 engrams from eng",
        changes: [
          { path: "notes/a.md", kind: "added" },
          { path: "notes/b.md", kind: "modified" },
          { path: "notes/c.md", kind: "deleted" },
        ],
      }),
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();

    // The source-control idiom: one letter per row, color behind it rather
    // than under it, and the word itself for anything that reads the page -
    // color is never the only thing carrying the meaning.
    const added = await within(dialog).findByRole("img", { name: "Added" });
    expect(added).toHaveTextContent("A");
    expect(
      within(dialog).getByRole("img", { name: "Modified" }),
    ).toHaveTextContent("M");
    expect(
      within(dialog).getByRole("img", { name: "Deleted" }),
    ).toHaveTextContent("D");
  });

  it("keeps a kind it has not been taught, as the word it arrived as", async () => {
    serve({
      "/domains/eng/sync/changes": () => ({
        action: "create",
        effective_title: "Share 1 engram from eng",
        changes: [{ path: "notes/a.md", kind: "vaporized" }],
      }),
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();

    // A word this side has not been taught is somebody else's vocabulary
    // rather than a malformed one: it gets the neutral face and its own
    // initial, and the group still says what it is and how much of it there
    // is.
    expect(await within(dialog).findByText("vaporized 1")).toBeVisible();
    expect(
      within(dialog).getByRole("img", { name: "vaporized" }),
    ).toHaveTextContent("V");
  });

  it("asks which layer first, then says what the share would do", async () => {
    serve({
      "/domains/eng/sync": () =>
        syncResponse({
          open_proposals: [
            {
              number: 4,
              url: "https://github.com/acme/knowledge/pull/4",
              title: "Refine 2 engrams in eng",
              status: "Open",
              review_state: null,
              amended_upstream: false,
              feedback: [],
              updated_at: null,
            },
          ],
        }),
      "/domains/eng/sync/changes": () => ({
        action: "stack",
        effective_title: "Refine 1 engram in eng",
        changes: [{ path: "notes/a.md", kind: "modified" }],
        top_number: 4,
        top_title: "Refine 2 engrams in eng",
      }),
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();

    // The order the decision is actually made in: which layer this lands on
    // decides what the sentence under it says, the changes are what is being
    // landed, and the two fields are the wording somebody writes last.
    const select = await within(dialog).findByLabelText("Proposal");
    const line = within(dialog).getByText(
      "Will stack a new proposal on top of #4.",
    );
    const changes = within(dialog).getByText("Modified 1");
    const title = within(dialog).getByLabelText("Title");
    const description = within(dialog).getByLabelText("Description");

    expect(precedes(select, line)).toBe(true);
    expect(precedes(line, changes)).toBe(true);
    expect(precedes(changes, title)).toBe(true);
    expect(precedes(title, description)).toBe(true);

    // And the choice still rewrites the sentence rather than leaving the
    // server's own plan standing over a target somebody just changed.
    await userEvent.selectOptions(select, "4");
    expect(
      within(dialog).getByText("Sharing amends proposal #4."),
    ).toBeVisible();
  });

  it("says where the proposal it just opened sits in the chain", async () => {
    serve({
      "/domains/eng/sync/changes": () => ({
        action: "stack",
        effective_title: "Refine 1 engram in eng",
        changes: [{ path: "notes/a.md", kind: "modified" }],
        top_number: 4,
        top_title: "Refine 2 engrams in eng",
      }),
      "/domains/eng/sync/share": (_path, init) =>
        init?.method === "POST"
          ? {
              outcome: "proposed",
              number: 7,
              url: "https://github.com/acme/knowledge/pull/7",
              stack_number: 42,
              stack_position: [2, 2],
            }
          : null,
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();
    await waitFor(() => {
      expect(
        within(dialog).getByRole("button", { name: "Share" }),
      ).toBeEnabled();
    });
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Share" }),
    );

    expect(
      await within(dialog).findByText(
        acrossElements(/^Opened proposal #7, layer 2 of 2 on stack #42\.$/),
      ),
    ).toBeInTheDocument();
  });

  it("names no stack number for a chain that is not linked yet", async () => {
    serve({
      "/domains/eng/sync/changes": () => ({
        action: "stack",
        effective_title: "Refine 1 engram in eng",
        changes: [{ path: "notes/a.md", kind: "modified" }],
        top_number: 4,
        top_title: "Refine 2 engrams in eng",
      }),
      "/domains/eng/sync/share": (_path, init) =>
        init?.method === "POST"
          ? {
              outcome: "proposed",
              number: 7,
              url: "https://github.com/acme/knowledge/pull/7",
              // The layers all exist; the call that groups them has not
              // landed, so there is no number to name.
              stack_number: null,
              stack_position: [2, 2],
            }
          : null,
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();
    await waitFor(() => {
      expect(
        within(dialog).getByRole("button", { name: "Share" }),
      ).toBeEnabled();
    });
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Share" }),
    );

    expect(
      await within(dialog).findByText(
        acrossElements(
          /^Opened proposal #7, layer 2 of 2 \(stack link pending\)\.$/,
        ),
      ),
    ).toBeInTheDocument();
  });

  it("links the proposal number a proposed outcome names", async () => {
    serve({
      "/domains/eng/sync/changes": () => ({
        action: "create",
        effective_title: "Share 1 new engram from eng",
        changes: [{ path: "notes/a.md", kind: "added" }],
      }),
      "/domains/eng/sync/share": (_path, init) =>
        init?.method === "POST"
          ? {
              outcome: "proposed",
              number: 7,
              url: "https://github.com/acme/knowledge/pull/7",
            }
          : null,
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();
    await waitFor(() => {
      expect(
        within(dialog).getByRole("button", { name: "Share" }),
      ).toBeEnabled();
    });
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Share" }),
    );

    const link = await within(dialog).findByRole("link", { name: "#7" });
    expect(link).toHaveAttribute(
      "href",
      "https://github.com/acme/knowledge/pull/7",
    );
    expect(link).toHaveAttribute("target", "_blank");
    expect(link).toHaveAttribute("rel", "noopener noreferrer");
    expect(
      within(dialog).getByText(acrossElements(/opened proposal #7/i)),
    ).toBeVisible();
  });

  it("links the proposal number an updated outcome names", async () => {
    serve({
      "/domains/eng/sync/changes": () => ({
        action: "update",
        number: 4,
        url: "https://github.com/acme/knowledge/pull/4",
        effective_title: "Refine 1 engram in eng",
        changes: [{ path: "notes/a.md", kind: "modified" }],
      }),
      "/domains/eng/sync/share": (_path, init) =>
        init?.method === "POST"
          ? {
              outcome: "updated",
              proposal: {
                number: 4,
                url: "https://github.com/acme/knowledge/pull/4",
              },
            }
          : null,
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();
    await waitFor(() => {
      expect(
        within(dialog).getByRole("button", { name: "Share" }),
      ).toBeEnabled();
    });
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Share" }),
    );

    const link = await within(dialog).findByRole("link", { name: "#4" });
    expect(link).toHaveAttribute(
      "href",
      "https://github.com/acme/knowledge/pull/4",
    );
    expect(link).toHaveAttribute("target", "_blank");
    expect(link).toHaveAttribute("rel", "noopener noreferrer");
    expect(
      within(dialog).getByText(acrossElements(/updated proposal #4/i)),
    ).toBeVisible();
  });

  it("links the proposal number a proposal_diverged outcome names", async () => {
    serve({
      "/domains/eng/sync/changes": () => ({
        action: "update",
        number: 4,
        url: "https://github.com/acme/knowledge/pull/4",
        effective_title: "Refine 1 engram in eng",
        changes: [{ path: "notes/a.md", kind: "modified" }],
      }),
      "/domains/eng/sync/share": (_path, init) =>
        init?.method === "POST"
          ? {
              outcome: "proposal_diverged",
              proposal: {
                number: 4,
                url: "https://github.com/acme/knowledge/pull/4",
                branch: "crystalline/eng-20260821",
              },
              guidance: "Withdraw it or let the review finish.",
            }
          : null,
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();
    await waitFor(() => {
      expect(
        within(dialog).getByRole("button", { name: "Share" }),
      ).toBeEnabled();
    });
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Share" }),
    );

    const link = await within(dialog).findByRole("link", { name: "#4" });
    expect(link).toHaveAttribute(
      "href",
      "https://github.com/acme/knowledge/pull/4",
    );
    expect(link).toHaveAttribute("target", "_blank");
    expect(link).toHaveAttribute("rel", "noopener noreferrer");
    expect(
      within(dialog).getByText(
        acrossElements(/a reviewer amended proposal #4's branch/i),
      ),
    ).toBeVisible();
  });

  it("renders the proposal number as plain text when the outcome names no url", async () => {
    serve({
      "/domains/eng/sync/changes": () => ({
        action: "create",
        effective_title: "Share 1 new engram from eng",
        changes: [{ path: "notes/a.md", kind: "added" }],
      }),
      "/domains/eng/sync/share": (_path, init) =>
        init?.method === "POST"
          ? {
              outcome: "proposed",
              number: 7,
              url: null,
            }
          : null,
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();
    await waitFor(() => {
      expect(
        within(dialog).getByRole("button", { name: "Share" }),
      ).toBeEnabled();
    });
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Share" }),
    );

    expect(
      await within(dialog).findByText("Opened proposal #7."),
    ).toBeInTheDocument();
    expect(within(dialog).queryByRole("link")).toBeNull();
  });

  it("offers no layer to amend when nothing is open", async () => {
    serve({
      "/domains/eng/sync": () => syncResponse({ open_proposals: [] }),
      "/domains/eng/sync/changes": () => ({
        action: "create",
        effective_title: "Share 1 new engram from eng",
        changes: [{ path: "notes/a.md", kind: "added" }],
      }),
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();

    await within(dialog).findByText(/opens a new proposal/i);
    // A choice between one thing is not a choice, and there is no layer to
    // amend at all here.
    expect(within(dialog).queryByLabelText("Proposal")).toBeNull();
  });

  it("disables the share with the reason when there is nothing to confirm", async () => {
    serve({
      "/domains/eng/sync/changes": () => ({
        action: "conflicts_pending",
        count: 2,
        effective_title: "",
        changes: [],
      }),
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();

    await waitFor(() => {
      expect(
        within(dialog).getByRole("button", { name: "Share" }),
      ).toBeDisabled();
    });
    // With the count the report carried: "conflicts need settling" is advice,
    // and two of them is a size somebody can decide to sit down with now.
    expect(
      within(dialog).getByText("2 conflicts need settling before sharing."),
    ).toBeInTheDocument();
  });

  it("counts one conflict as one", async () => {
    serve({
      "/domains/eng/sync/changes": () => ({
        action: "conflicts_pending",
        count: 1,
        effective_title: "",
        changes: [],
      }),
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();

    expect(
      await within(dialog).findByText(
        "1 conflict needs settling before sharing.",
      ),
    ).toBeInTheDocument();
  });

  it.each([
    {
      action: "nothing_to_share",
      plan: {},
      says: /the team already has all of this/i,
    },
    {
      action: "proposal_diverged",
      plan: {
        number: 4,
        url: "https://github.com/acme/knowledge/pull/4",
        branch: "crystalline/eng-20260821",
      },
      says: /a reviewer amended proposal #4/i,
    },
  ])(
    "refuses to offer a share on a $action plan, and says why",
    async ({ action, plan, says }) => {
      serve({
        "/domains/eng/sync/changes": () => ({
          action,
          effective_title: "",
          changes: [],
          ...plan,
        }),
      });

      renderApp("/d/eng");
      const dialog = await openShareDialog();

      // The sentence is the whole of the help here: neither of these is a
      // failure to report, and neither is something pressing Share could fix.
      expect(await within(dialog).findByText(says)).toBeInTheDocument();
      expect(
        within(dialog).getByRole("button", { name: "Share" }),
      ).toBeDisabled();
    },
  );

  it("keeps a refused share in the dialog rather than swallowing it", async () => {
    serve({
      "/domains/eng/sync/changes": () => ({
        action: "create",
        effective_title: "Share 1 new engram from eng",
        changes: [{ path: "notes/a.md", kind: "added" }],
      }),
      "/domains/eng/sync/share": () => {
        throw new ApiProblem(409, "conflict", "GitHub is not connected");
      },
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();

    await waitFor(() => {
      expect(
        within(dialog).getByRole("button", { name: "Share" }),
      ).toBeEnabled();
    });
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Share" }),
    );

    // The dialog stays open with the refusal on it: the form still holds a
    // title somebody wrote, and closing it would throw that away.
    expect(await within(dialog).findByRole("alert")).toHaveTextContent(
      "GitHub is not connected",
    );
    expect(
      within(dialog).getByRole("button", { name: "Share" }),
    ).toBeInTheDocument();
  });

  describe("a share that runs long", () => {
    const planRoute = () => ({
      action: "create",
      effective_title: "Share 1 new engram from eng",
      changes: [{ path: "notes/a.md", kind: "added" }],
    });
    const running = (sent: number) => ({
      id: "1-1",
      domain: "eng",
      actor: "ada",
      started: "2026-12-15T10:00:00Z",
      state: "running",
      step: "uploading",
      files_total: 3000,
      files_sent: sent,
    });
    const jobReads = () =>
      apiMock.mock.calls.filter(
        ([path, init]) =>
          path === "/domains/eng/sync/share" &&
          (init?.method ?? "GET") === "GET",
      ).length;
    const posts = () =>
      apiMock.mock.calls.filter(
        ([path, init]) =>
          path === "/domains/eng/sync/share" && init?.method === "POST",
      ).length;

    async function clickShare(dialog: HTMLElement) {
      await waitFor(() => {
        expect(
          within(dialog).getByRole("button", { name: "Share" }),
        ).toBeEnabled();
      });
      await userEvent.click(
        within(dialog).getByRole("button", { name: "Share" }),
      );
    }

    it("shows the progress of a 202 and ends on today's success when the job is done", async () => {
      let reads202 = 0;
      serve({
        "/domains/eng/sync/changes": planRoute,
        "/domains/eng/sync/share": (_path, init) => {
          if (init?.method === "POST") {
            return running(120);
          }
          reads202 += 1;
          return reads202 === 1
            ? null
            : {
                id: "1-1",
                domain: "eng",
                actor: "ada",
                started: "2026-12-15T10:00:00Z",
                state: "done",
                result: {
                  outcome: "proposed",
                  number: 7,
                  url: "https://github.com/acme/knowledge/pull/7",
                },
              };
        },
      });

      renderApp("/d/eng");
      const dialog = await openShareDialog();
      await clickShare(dialog);

      expect(
        await within(dialog).findByText(/Sharing 120 of 3000 changes/),
      ).toBeInTheDocument();
      expect(within(dialog).getByRole("status")).toHaveTextContent(
        /uploading/i,
      );
      // The visible sentence and the live region's copy of it.
      expect(
        await within(dialog).findAllByText(
          acrossElements(/opened proposal #7/i),
          {},
          {
            timeout: 6000,
          },
        ),
      ).toHaveLength(2);
      expect(posts()).toBe(1);
      // The end is announced once, by the one live region, with the same
      // sentence the outcome shows.
      const live = within(dialog).getByRole("status");
      expect(live).toHaveTextContent(/opened proposal #7/i);
      expect(within(dialog).getAllByRole("status")).toHaveLength(1);
    });

    it("shows the job's message when it failed", async () => {
      serve({
        "/domains/eng/sync/changes": planRoute,
        "/domains/eng/sync/share": (_path, init) =>
          init?.method === "POST"
            ? running(5)
            : {
                id: "1-1",
                domain: "eng",
                actor: "ada",
                started: "2026-12-15T10:00:00Z",
                state: "failed",
                step: "uploading",
                files_sent: 5,
                message: "GitHub refused the upload of notes/a.md",
              },
      });

      renderApp("/d/eng");
      const dialog = await openShareDialog();
      await clickShare(dialog);

      expect(
        await within(dialog).findByText(
          /GitHub refused the upload of notes\/a\.md/,
          {},
          { timeout: 6000 },
        ),
      ).toBeInTheDocument();
    });

    it("names the job, its step, the files sent and the request that started it", async () => {
      serve({
        "/domains/eng/sync/changes": planRoute,
        "/domains/eng/sync/share": (_path, init) =>
          init?.method === "POST"
            ? running(5)
            : {
                id: "1-1",
                domain: "eng",
                actor: "ada",
                started: "2026-12-15T10:00:00Z",
                request_id: "req-9",
                state: "failed",
                step: "uploading",
                files_sent: 5,
                files_total: 3000,
                message: "GitHub refused the upload of notes/a.md",
              },
      });

      renderApp("/d/eng");
      const dialog = await openShareDialog();
      await clickShare(dialog);

      expect(
        await within(dialog).findByText(
          /^job 1-1 - uploading - 5 of 3000 files sent - \d\d:\d\d:\d\d - request req-9$/,
          {},
          { timeout: 6000 },
        ),
      ).toBeInTheDocument();
      expect(
        within(dialog).getByRole("button", { name: "Copy details" }),
      ).toBeVisible();
    });

    it("does not take another share's end for the one it followed", async () => {
      serve({
        "/domains/eng/sync/changes": planRoute,
        "/domains/eng/sync/share": (_path, init) =>
          init?.method === "POST"
            ? { ...running(5), request_id: "req-A" }
            : {
                id: "2-2",
                domain: "eng",
                actor: "bob",
                started: "2026-12-15T10:05:00Z",
                state: "failed",
                step: "committing",
                files_sent: 1,
                message: "bob's share failed",
              },
      });

      renderApp("/d/eng");
      const dialog = await openShareDialog();
      await clickShare(dialog);

      expect(
        await within(dialog).findByText(
          /The share this dialog followed has ended, and another share of this domain started/,
          {},
          { timeout: 6000 },
        ),
      ).toBeInTheDocument();
      expect(within(dialog).queryByText(/bob's share failed/)).toBeNull();
      expect(within(dialog).queryByText(/job 2-2/)).toBeNull();
    });

    it.each([
      [504, "gateway timeout"],
      [409, "a share of this domain is already running"],
    ])(
      "follows the running job when the POST answers %i, without a second share",
      async (status, detail) => {
        let posted = false;
        serve({
          "/domains/eng/sync/changes": planRoute,
          "/domains/eng/sync/share": (_path, init) => {
            if (init?.method === "POST") {
              posted = true;
              throw new ApiProblem(status, "failed", detail);
            }
            // No share ran when the dialog opened; one runs after the POST.
            return posted ? running(40) : null;
          },
        });

        renderApp("/d/eng");
        const dialog = await openShareDialog();
        await clickShare(dialog);

        expect(
          await within(dialog).findByText(/Sharing 40 of 3000 changes/),
        ).toBeInTheDocument();
        expect(within(dialog).queryByRole("alert")).toBeNull();
        expect(
          within(dialog).queryByRole("button", { name: "Share" }),
        ).toBeNull();
        expect(posts()).toBe(1);
      },
    );

    it("follows the running job when the POST was cut off with no answer at all", async () => {
      let posted = false;
      serve({
        "/domains/eng/sync/changes": planRoute,
        "/domains/eng/sync/share": (_path, init) => {
          if (init?.method === "POST") {
            posted = true;
            throw new ApiProblem(0, "network error", "could not reach");
          }
          return posted ? running(70) : null;
        },
      });

      renderApp("/d/eng");
      const dialog = await openShareDialog();
      await clickShare(dialog);

      expect(
        await within(dialog).findByText(/Sharing 70 of 3000 changes/),
      ).toBeInTheDocument();
      expect(posts()).toBe(1);
    });

    it("keeps the count out of the live region", async () => {
      serve({
        "/domains/eng/sync/changes": planRoute,
        "/domains/eng/sync/share": () => running(900),
      });

      renderApp("/d/eng");
      const dialog = await openShareDialog();
      await within(dialog).findByText(/Sharing 900 of 3000 changes/);

      const live = within(dialog).getByRole("status");
      expect(live).toHaveTextContent("Uploading the files.");
      expect(live).not.toHaveTextContent(/900/);
    });

    it("ends the wait with a plain sentence when the server loses the share", async () => {
      let reads = 0;
      serve({
        "/domains/eng/sync/changes": planRoute,
        "/domains/eng/sync/share": (_path, init) => {
          if (init?.method === "POST") {
            return running(5);
          }
          reads += 1;
          return null;
        },
      });

      renderApp("/d/eng");
      const dialog = await openShareDialog();
      await clickShare(dialog);

      expect(
        await within(dialog).findByText(
          "The server lost track of this share, maybe because it restarted. Open the changes again to see what is still unshared.",
          {},
          { timeout: 6000 },
        ),
      ).toBeInTheDocument();
      expect(within(dialog).queryByText(/Sharing 5 of/)).toBeNull();
      const after = reads;
      await act(async () => {
        await new Promise((resolve) => setTimeout(resolve, 2600));
      });
      expect(reads).toBe(after);
    });

    it("stops after three failed status reads in a row and says what the last one said", async () => {
      let reads = 0;
      serve({
        "/domains/eng/sync/changes": planRoute,
        "/domains/eng/sync/share": (_path, init) => {
          if (init?.method === "POST") {
            return running(5);
          }
          reads += 1;
          if (reads === 1) {
            return null;
          }
          throw new ApiProblem(500, "boom", "the status broke");
        },
      });

      renderApp("/d/eng");
      const dialog = await openShareDialog();
      await clickShare(dialog);

      // The first poll answers 404 only if it is the first read after the
      // POST, so the opening read above is the one that returned null.
      expect(
        await within(dialog).findByText(
          /the status broke/,
          {},
          { timeout: 10000 },
        ),
      ).toBeInTheDocument();
      expect(reads).toBe(4);
    });

    it("follows a share that is already running when the dialog opens", async () => {
      serve({
        "/domains/eng/sync/changes": planRoute,
        "/domains/eng/sync/share": () => running(900),
      });

      renderApp("/d/eng");
      const dialog = await openShareDialog();

      expect(
        await within(dialog).findByText(/Sharing 900 of 3000 changes/),
      ).toBeInTheDocument();
      expect(posts()).toBe(0);
    });

    it("stops asking for the status when the dialog closes", async () => {
      serve({
        "/domains/eng/sync/changes": planRoute,
        "/domains/eng/sync/share": () => running(900),
      });

      renderApp("/d/eng");
      const dialog = await openShareDialog();
      await within(dialog).findByText(/Sharing 900 of 3000 changes/);
      await userEvent.click(
        within(dialog).getByRole("button", { name: /close|cancel/i }),
      );
      await waitFor(() => {
        expect(screen.queryByRole("dialog", { name: /share/i })).toBeNull();
      });
      const after = jobReads();
      await act(async () => {
        await new Promise((resolve) => setTimeout(resolve, 4500));
      });
      expect(jobReads()).toBe(after);
    });
  });

  it("says what a read-only instance refused rather than showing an empty plan", async () => {
    serve({
      "/domains/eng/sync/changes": () => {
        throw new ApiProblem(
          403,
          "forbidden",
          "this instance is serving read-only",
        );
      },
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();

    expect(await within(dialog).findByRole("alert")).toHaveTextContent(
      "this instance is serving read-only",
    );
    // Nothing to share into, so nothing that offers to.
    expect(
      within(dialog).getByRole("button", { name: "Share" }),
    ).toBeDisabled();
  });

  it("offers to connect an identity, where a share goes out as whoever makes it", async () => {
    serve({
      "/domains/eng/sync": () =>
        syncResponse({ connection: personalConnection() }),
      "/me/github-identity": () => identityPayload(),
      "/domains/eng/sync/changes": createPlan,
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();

    // The plan endpoint really does answer a disconnected caller - it computes
    // on the instance credential, writes nothing and reads nothing a personal
    // token could not (pinned on the wire by
    // `rest_admin_api.rs::a_disconnected_editor_previews_a_share_and_is_still_refused_the_share`),
    // which is what this stub stands in for. So what a share would carry, down
    // to the tickable file, is on the screen before anybody connects.
    expect(
      await within(dialog).findByText(/opens a new proposal/i),
    ).toBeInTheDocument();
    expect(within(dialog).getByText("notes/a.md")).toBeInTheDocument();
    expect(
      within(dialog).getByRole("checkbox", { name: "notes/a.md" }),
    ).toBeInTheDocument();

    // The primary action is the one that can actually be taken, and it leads
    // where the identity is connected.
    const connect = await within(dialog).findByRole("link", {
      name: "Connect GitHub to share",
    });
    expect(connect).toHaveAttribute("href", "/profile");
    expect(within(dialog).queryByRole("button", { name: "Share" })).toBeNull();
  });

  it("offers the link fix to an unlinked person when the mode is the default and the plan is closed", async () => {
    const refusal =
      "You have not linked your GitHub account yet. GitHub decides who may change this domain, so link yours in your profile, under GitHub identity.";
    serve({
      // No `owner_identity`: the server sends that to an admin only.
      "/domains/eng/sync": () =>
        syncResponse({
          may_share: false,
          connection: {
            connected: true,
            user: null,
            token_store: "keyring",
            share_identity: "personal",
            share_identity_default: true,
          },
        }),
      "/me/github-identity": () => identityPayload(),
      "/domains/eng/sync/changes": () => {
        throw new ApiProblem(403, "forbidden", refusal);
      },
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();

    expect(await within(dialog).findByText(refusal)).toBeInTheDocument();
    const fix = await within(dialog).findByRole("link", {
      name: "Connect GitHub to share",
    });
    expect(fix).toHaveAttribute("href", "/profile");
    expect(within(dialog).queryByRole("button", { name: "Share" })).toBeNull();
    expect(dialog.textContent).not.toMatch(/crystalline |share_identity/);
  });

  it("names the identity a share would go out on", async () => {
    serve({
      "/domains/eng/sync": () =>
        syncResponse({ connection: personalConnection() }),
      "/me/github-identity": () =>
        identityPayload({ connected: true, login: "octo" }),
      "/domains/eng/sync/changes": createPlan,
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();

    // Quietly, beside the button: in personal mode the proposal carries
    // somebody's own name on the forge, and that is worth knowing before the
    // press rather than after it.
    expect(
      await within(dialog).findByText("Sharing as @octo"),
    ).toBeInTheDocument();
    await waitFor(() => {
      expect(
        within(dialog).getByRole("button", { name: "Share" }),
      ).toBeEnabled();
    });
  });

  it("asks nothing about your identity when the instance shares as itself", async () => {
    serve({ "/domains/eng/sync/changes": createPlan });

    renderApp("/d/eng");
    const dialog = await openShareDialog();

    await waitFor(() => {
      expect(
        within(dialog).getByRole("button", { name: "Share" }),
      ).toBeEnabled();
    });
    // The default mode is the whole install base of this feature's first day,
    // and the dialog it draws is the one it always drew: no line about whose
    // identity this is, and not one request asking.
    expect(within(dialog).queryByText(/sharing as/i)).toBeNull();
    expect(
      within(dialog).queryByRole("link", { name: /connect github/i }),
    ).toBeNull();
    expect(
      requested().filter((path) => path.startsWith("/me/github-identity")),
    ).toEqual([]);
  });

  it("shares only the ticked files", async () => {
    const shared = vi.fn(() => ({
      outcome: "proposed",
      number: 7,
      url: "https://github.com/acme/knowledge/pull/7",
    }));
    serve({
      "/domains/eng/sync/changes": () => ({
        action: "create",
        effective_title: "Share 2 engrams from eng",
        changes: [
          { path: "notes/a.md", kind: "added" },
          { path: "guides/g.md", kind: "added" },
          { path: "notes/index.md", kind: "modified" },
          { path: "guides/index.md", kind: "modified" },
        ],
      }),
      "/domains/eng/sync/share": (_path, init) =>
        init?.method === "POST" ? shared() : null,
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();

    await userEvent.click(
      await within(dialog).findByRole("checkbox", { name: "guides/g.md" }),
    );

    await userEvent.click(
      within(dialog).getByRole("button", { name: "Share" }),
    );
    await waitFor(() => {
      expect(shared).toHaveBeenCalled();
    });
    // Exactly what was ticked, and never the listings: those are the engine's
    // to add for the folders it was handed.
    expect(sentBody("/domains/eng/sync/share", "POST")).toEqual({
      files: ["notes/a.md"],
    });
  });

  it("preselects your own changes and says how much it left behind", async () => {
    const shared = vi.fn(() => ({ outcome: "proposed", number: 7 }));
    serve({
      "/domains/eng/sync/changes": () => ({
        action: "create",
        effective_title: "Share 3 engrams from eng",
        changes: [
          { path: "notes/mine.md", kind: "modified", last_author: "human:ada" },
          {
            path: "notes/theirs.md",
            kind: "modified",
            last_author: "human:bob",
          },
          { path: "notes/gone.md", kind: "deleted", last_author: null },
        ],
      }),
      "/domains/eng/sync/share": (_path, init) =>
        init?.method === "POST" ? shared() : null,
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();

    // The session is `ada`, so her own file opens ticked and the other two -
    // somebody else's edit and a deletion nobody is named for - do not.
    expect(
      await within(dialog).findByText(
        "Preselected your 1 change - 2 more from others left unticked.",
      ),
    ).toBeVisible();
    expect(
      within(dialog).getByRole("checkbox", { name: "notes/mine.md" }),
    ).toBeChecked();
    expect(
      within(dialog).getByRole("checkbox", { name: "notes/theirs.md" }),
    ).not.toBeChecked();
    expect(
      within(dialog).getByRole("checkbox", { name: "notes/gone.md" }),
    ).not.toBeChecked();

    await userEvent.click(
      within(dialog).getByRole("button", { name: "Share" }),
    );
    await waitFor(() => {
      expect(shared).toHaveBeenCalled();
    });
    expect(sentBody("/domains/eng/sync/share", "POST")).toEqual({
      files: ["notes/mine.md"],
    });
  });

  it("takes a whole group back in from its heading, and sends nothing when it is all of them", async () => {
    const shared = vi.fn(() => ({ outcome: "proposed", number: 7 }));
    serve({
      "/domains/eng/sync/changes": () => ({
        action: "create",
        effective_title: "Share 2 engrams from eng",
        changes: [
          { path: "notes/mine.md", kind: "modified", last_author: "human:ada" },
          {
            path: "notes/theirs.md",
            kind: "modified",
            last_author: "human:bob",
          },
        ],
      }),
      "/domains/eng/sync/share": (_path, init) =>
        init?.method === "POST" ? shared() : null,
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();

    const group = await within(dialog).findByRole("checkbox", {
      name: "Share all modified",
    });
    // Partly in, which is a third state rather than an unticked box: one
    // press from here is "all of it".
    expect(group).toHaveProperty("indeterminate", true);
    await userEvent.click(group);
    expect(
      within(dialog).getByRole("checkbox", { name: "notes/theirs.md" }),
    ).toBeChecked();
    // The line described the boxes as they opened; they have been changed, so
    // it steps out of the way rather than describing a state nobody is in.
    expect(within(dialog).queryByText(/preselected your/i)).toBeNull();

    await userEvent.click(
      within(dialog).getByRole("button", { name: "Share" }),
    );
    await waitFor(() => {
      expect(shared).toHaveBeenCalled();
    });
    // Everything is ticked again, so this is the request it has always been:
    // no file list at all.
    expect(sentBody("/domains/eng/sync/share", "POST")).toEqual({});
  });

  it("has nothing to share once every box is unticked", async () => {
    serve({
      "/domains/eng/sync/changes": () => ({
        action: "create",
        effective_title: "Share 1 engram from eng",
        changes: [{ path: "notes/a.md", kind: "added" }],
      }),
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();

    await userEvent.click(
      await within(dialog).findByRole("checkbox", { name: "notes/a.md" }),
    );
    // A share of nothing is not a share, and the button says so before the
    // press rather than the server saying it afterwards.
    await waitFor(() => {
      expect(
        within(dialog).getByRole("button", { name: "Share" }),
      ).toBeDisabled();
    });
  });

  it("on a direct domain hides the layer picker, says the commit sentence, labels the button and sends no proposal", async () => {
    const shared = vi.fn(() => ({
      outcome: "committed",
      sha: "9f2c1a7deadbeef",
      url: "https://github.com/acme/knowledge/commit/9f2c1a7deadbeef",
      branch: "main",
      added: ["notes/a.md"],
      updated: [],
      deleted: [],
      skipped_large: [],
      summary: "Shares 1 new engram.",
    }));
    serve({
      "/domains/eng/sync": () => syncResponse({ sharing: "direct" }),
      "/domains/eng/sync/changes": () => ({
        action: "commit",
        branch: "main",
        sharing: "direct",
        repo: "acme/knowledge",
        effective_title: "Share 1 new engram from eng",
        changes: [{ path: "notes/a.md", kind: "added" }],
      }),
      "/domains/eng/sync/share": (_path, init) =>
        init?.method === "POST" ? shared() : null,
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();

    // There is no proposal to land on, so there is nothing to choose.
    expect(
      within(dialog).queryByRole("combobox", { name: "Proposal" }),
    ).toBeNull();
    expect(
      await within(dialog).findByText(
        "Sharing commits straight to main, with no review.",
      ),
    ).toBeVisible();
    expect(
      within(dialog).getByText(
        "Optional. Becomes the body of the commit message.",
      ),
    ).toBeVisible();

    await userEvent.click(
      within(dialog).getByRole("button", { name: "Commit to main" }),
    );
    await waitFor(() => {
      expect(shared).toHaveBeenCalledTimes(1);
    });
    // Nothing to land on, so nothing is named: the request is the share of
    // everything it has always been.
    expect(sentBody("/domains/eng/sync/share", "POST")).not.toHaveProperty(
      "proposal",
    );

    // The commit itself is what a reader follows, by its short sha.
    const link = await within(dialog).findByRole("link", { name: "9f2c1a7" });
    expect(link).toHaveAttribute(
      "href",
      "https://github.com/acme/knowledge/commit/9f2c1a7deadbeef",
    );
    expect(
      within(dialog).getByText(acrossElements(/^Committed 9f2c1a7 to main\.$/)),
    ).toBeVisible();
  });

  it("re-reads the domain's files when a commit folded the drafts in", async () => {
    serve({
      "/domains/eng/sync": () => syncResponse({ sharing: "direct" }),
      "/domains/eng/sync/changes": () => ({
        action: "commit",
        branch: "main",
        sharing: "direct",
        effective_title: "t",
        changes: [{ path: "notes/a.md", kind: "added" }],
      }),
      "/domains/eng/sync/share": () => ({
        outcome: "committed",
        sha: "9f2c1a7",
        branch: "main",
        drafts_folded: 2,
      }),
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();
    const treeReads = reads("/domains/eng/tree");
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Commit to main" }),
    );

    // A reviewing domain's direct commit takes the caller's own drafts out of
    // their overlay and puts them in the domain, so every list that draws its
    // files has moved - counts are not what changed here.
    await waitFor(() => {
      expect(reads("/domains/eng/tree")).toBeGreaterThan(treeReads);
    });
  });

  it("names the proposal that blocks a direct share and offers no button to press", async () => {
    serve({
      "/domains/eng/sync": () => syncResponse({ sharing: "direct" }),
      "/domains/eng/sync/changes": () => ({
        action: "proposal_open",
        number: 4,
        url: "https://github.com/acme/knowledge/pull/4",
        title: "Refine 2 engrams in eng",
        sharing: "direct",
        effective_title: "",
        changes: [{ path: "notes/a.md", kind: "modified" }],
      }),
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();

    // A leftover proposal is waiting to land on the very branch a direct
    // share would commit onto, so it is named rather than committed past.
    expect(
      await within(dialog).findByText(
        "Proposal #4 (Refine 2 engrams in eng) is still open; merge or withdraw it before sharing directly.",
      ),
    ).toBeVisible();
    expect(
      within(dialog).getByRole("button", { name: "Share" }),
    ).toBeDisabled();
  });

  it("says in plain view why a locked domain cannot share", async () => {
    const LOCKED =
      "'eng' is read-only; its owner or a manager switches read_only off in the domain policies";
    serve({
      "/domains/eng/manifest": () => ({
        domain: "eng",
        markdown: "# eng\n",
        sections: manifestSectionsResponse({
          policies: defaultPolicyRows().map((row) =>
            row.key === "read_only"
              ? { ...row, declared: "on", effective: "on" }
              : row,
          ),
        }),
      }),
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();

    const caption = await within(dialog).findByText(LOCKED);
    expect(caption).toBeVisible();
    expect(caption).not.toHaveClass("sr-only");
    const share = within(dialog).getByRole("button", { name: "Share" });
    expect(share).toBeDisabled();
    expect(share).toHaveAccessibleDescription(LOCKED);
  });

  it("says to share again later when another person's proposal blocks the share", async () => {
    serve({
      "/domains/eng/sync": () => syncResponse({ sharing: "direct" }),
      "/domains/eng/sync/changes": () => ({
        action: "proposal_open",
        number: 5,
        url: "https://github.com/acme/knowledge/pull/5",
        title: "Theirs",
        own: false,
        sharing: "direct",
        effective_title: "",
        changes: [{ path: "notes/a.md", kind: "modified" }],
      }),
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();

    expect(
      await within(dialog).findByText(
        "Proposal #5 (Theirs) is another person's and is still open; share again once it is merged or closed.",
      ),
    ).toBeVisible();
    expect(
      within(dialog).getByRole("button", { name: "Share" }),
    ).toBeDisabled();
  });

  it("shows the server's sentence when another member's proposal blocks a reviewing domain", async () => {
    const UNOWNED =
      "Proposal #6 is still open, and Crystalline does not know who opened it. Share again when it is merged or closed, or withdraw it if it is yours.";
    serve({
      "/domains/eng/sync/changes": () => ({
        action: "proposal_open",
        number: 6,
        url: "https://github.com/acme/knowledge/pull/6",
        title: "Somebody's",
        own: false,
        guidance: UNOWNED,
        effective_title: "",
        changes: [{ path: "notes/a.md", kind: "modified" }],
      }),
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();

    expect(await within(dialog).findByText(UNOWNED)).toBeVisible();
    expect(
      within(dialog).getByRole("button", { name: "Share" }),
    ).toBeDisabled();
  });

  it("says when an update reached a proposal the team had already merged", async () => {
    const NOTE =
      "The team merged proposal #4 while this change was on its way. If your change is not in it, it stays in your drafts and you can share it again.";
    serve({
      "/domains/eng/sync/changes": () => ({
        action: "update",
        effective_title: "Refine 1 engram in eng",
        changes: [{ path: "notes/a.md", kind: "modified" }],
        number: 4,
        url: "https://github.com/acme/knowledge/pull/4",
      }),
      "/domains/eng/sync/share": (_path, init) =>
        init?.method === "POST"
          ? {
              outcome: "updated",
              proposal: {
                number: 4,
                url: "https://github.com/acme/knowledge/pull/4",
              },
              note: NOTE,
            }
          : null,
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();
    await waitFor(() => {
      expect(
        within(dialog).getByRole("button", { name: "Share" }),
      ).toBeEnabled();
    });
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Share" }),
    );

    expect(await within(dialog).findByText(NOTE)).toBeVisible();
    // No headline says it was updated above a sentence that it may not be.
    expect(within(dialog).queryByText(/^Updated/)).toBeNull();
  });

  const PROTECTED_GUIDANCE =
    "The branch main does not accept direct commits from you (Changes must be made through a pull request.). Share the same changes as a proposal instead: share_changes with as_proposal: true (crystalline origin share --proposal).";
  // What a person reads beside the button: no tool syntax.
  const PROTECTED_FOR_PEOPLE =
    "The branch main does not accept direct commits from you (Changes must be made through a pull request.). Share the same changes as a proposal instead.";
  const FELL_BACK =
    "The branch main does not accept direct commits from you, so this share opened a proposal.";
  const directPlan = () => ({
    action: "commit",
    branch: "main",
    sharing: "direct",
    effective_title: "t",
    changes: [{ path: "notes/a.md", kind: "added" }],
  });

  it("offers the same share as a proposal after a refused direct commit", async () => {
    const bodies: Record<string, unknown>[] = [];
    serve({
      "/domains/eng/sync": () => syncResponse({ sharing: "direct" }),
      "/domains/eng/sync/changes": directPlan,
      "/domains/eng/sync/share": (_path, init) => {
        // The status read on opening is a GET and answers no share.
        if (init?.method !== "POST") {
          return null;
        }
        const body = JSON.parse(
          typeof init?.body === "string" ? init.body : "{}",
        ) as Record<string, unknown>;
        bodies.push(body);
        return body.as_proposal === true
          ? {
              outcome: "proposed",
              number: 12,
              url: "https://github.com/acme/knowledge/pull/12",
              summary: "Share 1 new engram",
            }
          : {
              outcome: "branch_protected",
              branch: "main",
              message: "Changes must be made through a pull request.",
              guidance: PROTECTED_GUIDANCE,
              fallback: "proposal",
            };
      },
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Commit to main" }),
    );
    expect(await within(dialog).findByText(PROTECTED_FOR_PEOPLE)).toBeVisible();
    expect(within(dialog).queryByText(/share_changes/)).toBeNull();
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Share as a proposal" }),
    );
    expect(
      await within(dialog).findByRole("link", { name: "#12" }),
    ).toBeVisible();
    expect(bodies[0]).not.toHaveProperty("as_proposal");
    expect(bodies[1]).toMatchObject({ as_proposal: true });
    expect(
      within(dialog).queryByRole("button", { name: "Share as a proposal" }),
    ).toBeNull();
  });

  it("keeps the proposal offer when the proposal share itself fails", async () => {
    serve({
      "/domains/eng/sync": () => syncResponse({ sharing: "direct" }),
      "/domains/eng/sync/changes": directPlan,
      "/domains/eng/sync/share": (_path, init) => {
        // The status read on opening is a GET and answers no share.
        if (init?.method !== "POST") {
          return null;
        }
        const body = JSON.parse(
          typeof init?.body === "string" ? init.body : "{}",
        ) as Record<string, unknown>;
        if (body.as_proposal === true) {
          throw new ApiProblem(
            409,
            "conflict",
            "Another share is running on this domain.",
          );
        }
        return {
          outcome: "branch_protected",
          branch: "main",
          message: "Changes must be made through a pull request.",
          guidance: PROTECTED_GUIDANCE,
          fallback: "proposal",
        };
      },
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Commit to main" }),
    );
    expect(await within(dialog).findByText(PROTECTED_FOR_PEOPLE)).toBeVisible();
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Share as a proposal" }),
    );

    // The refusal is said beside the outcome it did not replace: the branch
    // still refuses direct commits, and the offer to try again stays.
    expect(await within(dialog).findByRole("alert")).toHaveTextContent(
      "Another share is running on this domain.",
    );
    expect(within(dialog).getByText(PROTECTED_FOR_PEOPLE)).toBeVisible();
    expect(
      within(dialog).getByRole("button", { name: "Share as a proposal" }),
    ).toBeEnabled();
    expect(shareRequests()).toBe(2);
  });

  it("holds the proposal button down while that share is in flight", async () => {
    let land = () => undefined as void;
    const landed = new Promise<void>((resolve) => {
      land = () => {
        resolve();
      };
    });
    serve({
      "/domains/eng/sync": () => syncResponse({ sharing: "direct" }),
      "/domains/eng/sync/changes": directPlan,
      "/domains/eng/sync/share": async (_path, init) => {
        if (init?.method !== "POST") {
          return null;
        }
        const body = JSON.parse(
          typeof init?.body === "string" ? init.body : "{}",
        ) as Record<string, unknown>;
        if (body.as_proposal !== true) {
          return {
            outcome: "branch_protected",
            branch: "main",
            message: "Changes must be made through a pull request.",
            guidance: PROTECTED_GUIDANCE,
            fallback: "proposal",
          };
        }
        await landed;
        return {
          outcome: "proposed",
          number: 12,
          url: "https://github.com/acme/knowledge/pull/12",
          summary: "Share 1 new engram",
        };
      },
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Commit to main" }),
    );
    const offer = await within(dialog).findByRole("button", {
      name: "Share as a proposal",
    });
    await userEvent.click(offer);

    // One proposal per press: while the first is on its way the button is
    // grey, and a second press does not open a second proposal.
    await waitFor(() => {
      expect(offer).toHaveAttribute("aria-disabled", "true");
    });
    expect(offer).toHaveFocus();
    await userEvent.keyboard("{Enter}");
    expect(shareRequests()).toBe(2);

    await act(async () => {
      land();
      await landed;
    });
    expect(
      await within(dialog).findByRole("link", { name: "#12" }),
    ).toBeVisible();
    expect(shareRequests()).toBe(2);
  });

  it("says when a share fell back to a proposal", async () => {
    serve({
      "/domains/eng/sync": () => syncResponse({ sharing: "direct" }),
      "/domains/eng/sync/changes": directPlan,
      "/domains/eng/sync/share": () => ({
        outcome: "proposed",
        number: 9,
        url: "https://github.com/acme/knowledge/pull/9",
        fell_back: true,
        note: FELL_BACK,
      }),
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Commit to main" }),
    );
    expect(await within(dialog).findByText(FELL_BACK)).toBeVisible();
    expect(within(dialog).getByRole("link", { name: "#9" })).toBeVisible();
  });

  it("says in the plan line that a share will fall back", async () => {
    serve({
      "/domains/eng/sync": () => syncResponse({ sharing: "direct" }),
      "/domains/eng/sync/changes": () => ({
        ...directPlan(),
        note: "This share tries a direct commit first. If the branch refuses it again, it opens a proposal.",
      }),
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();
    expect(
      await within(dialog).findByText(
        "This share tries a direct commit first. If the branch refuses it again, it opens a proposal.",
      ),
    ).toBeVisible();
  });

  it("shows the guidance of a protected or moved branch", async () => {
    for (const receipt of [
      {
        outcome: "branch_protected",
        branch: "main",
        message: "Changes must be made through a pull request.",
        guidance: PROTECTED_GUIDANCE,
      },
      {
        // Another person's proposal is open, so no proposal is offered.
        outcome: "branch_protected",
        branch: "main",
        message: "Changes must be made through a pull request.",
        guidance:
          "The branch main does not accept direct commits from you (Changes must be made through a pull request.). Another person's proposal is open on this domain, so share again once it is merged or closed.",
      },
      {
        outcome: "branch_moved",
        branch: "main",
        guidance:
          "the branch main moved again while this share was prepared; run update_domain (or `crystalline origin update`) and share again",
      },
    ]) {
      serve({
        "/domains/eng/sync": () => syncResponse({ sharing: "direct" }),
        "/domains/eng/sync/changes": () => ({
          action: "commit",
          branch: "main",
          sharing: "direct",
          effective_title: "t",
          changes: [{ path: "notes/a.md", kind: "added" }],
        }),
        "/domains/eng/sync/share": () => receipt,
      });

      const { unmount } = renderApp("/d/eng");
      const dialog = await openShareDialog();
      await userEvent.click(
        within(dialog).getByRole("button", { name: "Commit to main" }),
      );

      // Nothing was written, and the server's own words say what to do about
      // it rather than the dialog inventing a sentence per refusal.
      expect(await within(dialog).findByText(receipt.guidance)).toBeVisible();
      // No fallback in the receipt, so no button offers a proposal.
      expect(
        within(dialog).queryByRole("button", { name: "Share as a proposal" }),
      ).toBeNull();
      unmount();
    }
  });
});

describe("seeing and discarding changes from the dialog", () => {
  const PLAN = () => ({
    action: "create",
    effective_title: "Share 2 engrams from eng",
    changes: [
      { path: "notes/a.md", kind: "modified", sha: "9f2c" },
      { path: "notes/new.md", kind: "added", sha: "51ab" },
    ],
  });
  const DETAIL = () => ({
    path: "notes/a.md",
    kind: "modified",
    sha: "9f2c",
    binary: false,
    size_before: 8,
    size_after: 8,
    base: "the old rule\n",
    current: "the new rule\n",
    too_large: false,
  });

  it("opens a row's diff pane and comes back with the ticks intact", async () => {
    serve({
      "/domains/eng/sync/changes": PLAN,
      "/domains/eng/changes/notes/a.md": DETAIL,
    });
    renderApp("/d/eng");
    const dialog = await openShareDialog();
    await userEvent.click(
      await within(dialog).findByRole("checkbox", { name: "notes/new.md" }),
    );
    await userEvent.click(
      within(dialog).getByRole("button", { name: "notes/a.md" }),
    );
    expect(
      await within(dialog).findByRole("heading", {
        name: "notes/a.md",
        level: 2,
      }),
    ).toBeVisible();
    // The pane itself arrives a beat after its heading: the merge package is
    // behind a lazy import and both sides are a read of their own.
    expect(
      await within(dialog).findByRole("region", { name: "notes/a.md" }),
    ).toBeInTheDocument();
    expect(within(dialog).queryByRole("button", { name: "Share" })).toBeNull();
    expect(dialog).toHaveClass("w-[min(64rem,calc(100vw-2rem))]");
    await userEvent.keyboard("{Escape}");
    expect(
      await within(dialog).findByRole("button", { name: "Share" }),
    ).toBeVisible();
    expect(
      within(dialog).getByRole("checkbox", { name: "notes/new.md" }),
    ).not.toBeChecked();
    expect(
      within(dialog).getByRole("checkbox", { name: "notes/a.md" }),
    ).toBeChecked();
    expect(dialog).toHaveClass("w-[min(28rem,calc(100vw-2rem))]");
    expect(reads("/domains/eng/sync/changes")).toBe(1);
  });

  it("discards the ticked files after an inline confirmation and recounts", async () => {
    // The plan answers the discard the way the engine would: the file that
    // went back is not an unshared change any more, and the one that was
    // refused still is. Held in a variable rather than served twice, so the
    // refetch below reads the state this discard left behind.
    let plan = PLAN();
    const discarded = vi.fn(() => {
      plan = {
        ...plan,
        changes: plan.changes.filter((c) => c.path !== "notes/a.md"),
      };
      return {
        domain: "eng",
        restored: ["notes/a.md"],
        deleted: [],
        refused: [{ path: "notes/new.md", reason: "changed_since" }],
        cleared: [],
        reindexed: 1,
      };
    });
    serve({
      "/domains/eng/sync/changes": () => plan,
      "/domains/eng/changes/discard": (_path, init) =>
        init?.method === "POST" ? discarded() : null,
      "/sync": () => ({ connection: { connected: true }, domains: [] }),
    });
    renderApp("/d/eng");
    const dialog = await openShareDialog();
    await within(dialog).findByRole("checkbox", { name: "notes/a.md" });
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Discard selected" }),
    );
    expect(
      await within(dialog).findByText(
        "Discard 2 files? Their changes are put back the way the team has them.",
      ),
    ).toBeVisible();
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Confirm discard" }),
    );
    await waitFor(() => {
      expect(discarded).toHaveBeenCalled();
    });
    // The digests the plan was read with, one per ticked path.
    expect(sentBody("/domains/eng/changes/discard", "POST")).toEqual({
      paths: [
        { path: "notes/a.md", sha: "9f2c" },
        { path: "notes/new.md", sha: "51ab" },
      ],
    });
    await waitFor(() => {
      expect(
        within(dialog).queryByRole("checkbox", { name: "notes/a.md" }),
      ).toBeNull();
    });
    // What it did, said once above the list, and why the one file that stayed
    // stayed, said on its own row.
    expect(within(dialog).getByText("Discarded 1 file.")).toBeVisible();
    expect(within(dialog).getByText("Changed since you looked.")).toBeVisible();
    expect(
      within(dialog).getByRole("checkbox", { name: "notes/new.md" }),
    ).toBeInTheDocument();
    await waitFor(() => {
      expect(reads("/domains/eng/sync/changes")).toBe(2);
    });
    await waitFor(() => {
      expect(reads("/domains/eng/sync")).toBeGreaterThan(1);
    });
    // The instance-wide summary is invalidated with them and is deliberately
    // not asserted on: standing inside a domain whose own status answered,
    // the frame never asks `/sync` at all, so a count here would pin the
    // frame's own gating rather than this dialog's invalidation.
  });

  it("arms the strip for one path from the row menu and can cancel it", async () => {
    serve({ "/domains/eng/sync/changes": PLAN });
    renderApp("/d/eng");
    const dialog = await openShareDialog();
    const trigger = await within(dialog).findByRole("button", {
      name: "Actions for notes/a.md",
    });
    await userEvent.click(trigger);
    await userEvent.click(
      await screen.findByRole("menuitem", { name: "Discard" }),
    );
    expect(
      await within(dialog).findByText(
        "Discard notes/a.md? Their changes are put back the way the team has them.",
      ),
    ).toBeVisible();
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Cancel discard" }),
    );
    expect(within(dialog).queryByText(/Discard notes\/a\.md\?/)).toBeNull();
    expect(trigger).toHaveFocus();
  });

  it("reads Escape as a way out of the strip rather than out of the dialog", async () => {
    serve({ "/domains/eng/sync/changes": PLAN });
    renderApp("/d/eng");
    const dialog = await openShareDialog();
    await within(dialog).findByRole("checkbox", { name: "notes/a.md" });
    const armed = within(dialog).getByRole("button", {
      name: "Discard selected",
    });
    await userEvent.click(armed);
    expect(
      await within(dialog).findByRole("button", { name: "Confirm discard" }),
    ).toHaveFocus();

    // The dialog's own Escape means "leave, and lose every tick in it", which
    // is not what somebody backing out of a discard asked for. Answered by
    // the dialog rather than by the strip: Radix listens for Escape on the
    // document in the capture phase, so an event stopped inside the strip has
    // already been seen and acted on.
    await userEvent.keyboard("{Escape}");
    expect(within(dialog).queryByText(/Discard 2 files\?/)).toBeNull();
    expect(dialog).toBeInTheDocument();
    expect(armed).toHaveFocus();

    // And with nothing armed it means what it always meant.
    await userEvent.keyboard("{Escape}");
    await waitFor(() => {
      expect(screen.queryByRole("dialog", { name: /share/i })).toBeNull();
    });
  });

  it("posts the digest the strip was armed with, not one the plan grew since", async () => {
    let sha = "9f2c";
    const discarded = vi.fn(() => ({
      domain: "eng",
      restored: [],
      deleted: [],
      cleared: [],
      refused: [{ path: "notes/a.md", reason: "changed_since" }],
      reindexed: 0,
    }));
    serve({
      "/domains/eng/sync/changes": () => ({
        action: "create",
        effective_title: "Share 1 engram from eng",
        changes: [{ path: "notes/a.md", kind: "modified", sha }],
      }),
      "/domains/eng/changes/discard": (_path, init) =>
        init?.method === "POST" ? discarded() : null,
    });
    renderApp("/d/eng");
    const dialog = await openShareDialog();
    await within(dialog).findByRole("checkbox", { name: "notes/a.md" });
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Discard selected" }),
    );
    expect(
      await within(dialog).findByText(/Discard notes\/a\.md\?/),
    ).toBeVisible();

    // The file is edited while the question is on the screen, and the plan is
    // read again behind it - a window coming back is enough. What the strip
    // asks about is what the reader saw when they armed it, so the digest it
    // posts is that one and the engine refuses it.
    sha = "aaaa";
    await act(async () => {
      window.dispatchEvent(new Event("visibilitychange"));
      document.dispatchEvent(new Event("visibilitychange"));
      window.dispatchEvent(new Event("focus"));
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
    await waitFor(() => {
      expect(reads("/domains/eng/sync/changes")).toBe(2);
    });

    await userEvent.click(
      within(dialog).getByRole("button", { name: "Confirm discard" }),
    );
    await waitFor(() => {
      expect(discarded).toHaveBeenCalled();
    });
    expect(sentBody("/domains/eng/changes/discard", "POST")).toEqual({
      paths: [{ path: "notes/a.md", sha: "9f2c" }],
    });
    expect(
      await within(dialog).findByText("Changed since you looked."),
    ).toBeVisible();
  });

  it("shows the empty sentence once every change is gone", async () => {
    let plan = PLAN();
    serve({
      "/domains/eng/sync/changes": () => plan,
      "/domains/eng/changes/discard": (_path, init) => {
        if (init?.method !== "POST") return null;
        plan = { action: "nothing_to_share", effective_title: "", changes: [] };
        return {
          domain: "eng",
          restored: ["notes/a.md"],
          deleted: ["notes/new.md"],
          cleared: [],
          refused: [],
          reindexed: 2,
        };
      },
      "/sync": () => ({ connection: { connected: true }, domains: [] }),
    });
    renderApp("/d/eng");
    const dialog = await openShareDialog();
    await within(dialog).findByRole("checkbox", { name: "notes/a.md" });
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Discard selected" }),
    );
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Confirm discard" }),
    );
    expect(
      await within(dialog).findByText(
        "Nothing to share: the team already has all of this.",
      ),
    ).toBeVisible();
  });

  it("says a change of letter case did not travel, before and after the share", async () => {
    const note = "A share does not carry a change of letter case.";
    serve({
      "/domains/eng/sync/changes": () => ({
        action: "nothing_to_share",
        effective_title: "",
        changes: [],
        spelling_note: note,
      }),
    });
    renderApp("/d/eng");
    const dialog = await openShareDialog();
    expect(
      await within(dialog).findByText("Nothing to share."),
    ).toBeInTheDocument();
    expect(within(dialog).getByText(note)).toBeInTheDocument();
    expect(
      within(dialog).queryByText(/the team already has all of this/i),
    ).not.toBeInTheDocument();
  });

  it("names the spelling that did not travel in a share's outcome", async () => {
    const note = "A share does not carry a change of letter case.";
    serve({
      "/domains/eng/sync/changes": () => ({
        action: "create",
        effective_title: "Refine 1 engram in eng",
        changes: [{ path: "Plan.md", kind: "modified" }],
      }),
      "/domains/eng/sync/share": (_path, init) =>
        init?.method === "POST"
          ? {
              outcome: "proposed",
              url: "https://github.com/acme/knowledge/pull/4",
              number: 4,
              spelling_note: note,
            }
          : null,
    });
    renderApp("/d/eng");
    const dialog = await openShareDialog();
    await within(dialog).findByText("Plan.md");
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Share" }),
    );
    expect(await within(dialog).findByText(note)).toBeInTheDocument();
  });

  it("has no discard controls on a read-only instance", async () => {
    serve({
      "/auth/me": () =>
        meResponse({ user: userFixture({ role: "admin" }), read_only: true }),
      "/domains/eng/sync/changes": PLAN,
    });
    renderApp("/d/eng");
    const dialog = await openShareDialog();
    expect(
      within(dialog).queryByRole("button", { name: "Discard selected" }),
    ).toBeNull();
    await userEvent.click(
      await within(dialog).findByRole("button", {
        name: "Actions for notes/a.md",
      }),
    );
    expect(
      await screen.findByRole("menuitem", { name: "What changed" }),
    ).toBeVisible();
    expect(screen.queryByRole("menuitem", { name: "Discard" })).toBeNull();
  });
});

/** One of this session's draft conflicts, as a plan or a receipt names it. */
function draftEntry(path: string, overrides: Record<string, unknown> = {}) {
  return {
    id: "d1234567",
    path,
    kind: "EditEdit",
    moved_from: null,
    other: null,
    file: false,
    draft: true,
    ...overrides,
  };
}

/** The draft sides route for `d1234567`. */
function draftSidesRoute(path: string): Record<string, Answer> {
  return {
    "/domains/eng/drafts/conflicts/d1234567": () => ({
      ...draftEntry(path),
      base: "start",
      local: "my draft text",
      upstream: "the team's text",
      upstream_sha256: "sha-of-the-teams-text",
      note: null,
      detected_at: null,
    }),
    "/domains/eng/drafts/conflicts/d1234567/resolve": (_path, init) =>
      init?.method === "POST"
        ? { draft: true, kept: "mine", kept_copy: false, remaining: 0 }
        : null,
  };
}

describe("the share dialog with draft conflicts", () => {
  it("the share dialog turns off a conflicted box and shares the others with files", async () => {
    const shared = vi.fn(() => ({ outcome: "proposed", number: 7 }));
    serve({
      "/domains/eng/sync/changes": () => ({
        action: "create",
        effective_title: "Share 4 engrams from eng",
        changes: [
          { path: "notes/a.md", kind: "modified" },
          { path: "notes/b.md", kind: "modified" },
          { path: "notes/new.md", kind: "added" },
          { path: "notes/old.md", kind: "deleted" },
        ],
        draft_conflicts: [
          draftEntry("notes/a.md"),
          draftEntry("notes/new.md", {
            id: "d7654321",
            moved_from: "notes/old.md",
          }),
        ],
      }),
      "/domains/eng/sync/share": (_path, init) =>
        init?.method === "POST" ? shared() : null,
      ...draftSidesRoute("notes/a.md"),
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();

    // Both ends of a move are off, as is the plain conflict; the rest is
    // ticked and goes.
    // Each says why, through the caption that names them, and stays
    // reachable so a screen reader hears it; a press ticks nothing.
    const caption =
      "These files do not fit the team's text, so you cannot share them yet: notes/a.md, notes/new.md, notes/old.md. Press a path to settle it. You can share the other files now.";
    expect(await within(dialog).findByText(caption)).toBeVisible();
    for (const path of ["notes/a.md", "notes/new.md", "notes/old.md"]) {
      const box = within(dialog).getByRole("checkbox", { name: path });
      expect(box).toHaveAttribute("aria-disabled", "true");
      expect(box).not.toBeDisabled();
      expect(box).toHaveAccessibleDescription(caption);
      expect(box).not.toBeChecked();
      await userEvent.click(box);
      expect(box).not.toBeChecked();
    }
    expect(
      within(dialog).getByRole("checkbox", { name: "notes/b.md" }),
    ).toBeChecked();
    // A group's own box speaks for what can go: with all of that ticked it
    // reads as full, so one press takes it out and the next puts it back,
    // and the conflicted file is never taken in.
    const group = within(dialog).getByRole("checkbox", {
      name: "Share all modified",
    });
    expect(group).toBeChecked();
    await userEvent.click(group);
    expect(
      within(dialog).getByRole("checkbox", { name: "notes/b.md" }),
    ).not.toBeChecked();
    await userEvent.click(group);
    expect(
      within(dialog).getByRole("checkbox", { name: "notes/a.md" }),
    ).not.toBeChecked();
    expect(
      within(dialog).getByRole("checkbox", { name: "notes/b.md" }),
    ).toBeChecked();

    await userEvent.click(
      within(dialog).getByRole("button", { name: "Share" }),
    );
    await waitFor(() => {
      expect(shared).toHaveBeenCalled();
    });
    // Every other file was ticked, and the files still go by name: a share
    // of everything would be refused for the conflicted one.
    expect(sentBody("/domains/eng/sync/share", "POST")).toEqual({
      files: ["notes/b.md"],
    });
  });

  it("names the files even when every listed file is ticked", async () => {
    // Her conflict sits on a path the change list does not carry. A share of
    // everything would still be refused for it, so the ticked files go by
    // name.
    const shared = vi.fn(() => ({ outcome: "proposed", number: 7 }));
    serve({
      "/domains/eng/sync/changes": () => ({
        action: "create",
        effective_title: "Share 1 engram from eng",
        changes: [{ path: "notes/b.md", kind: "modified" }],
        draft_conflicts: [draftEntry("notes/a.md", { kind: "DeleteEdit" })],
      }),
      "/domains/eng/sync/share": (_path, init) =>
        init?.method === "POST" ? shared() : null,
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();
    expect(
      await within(dialog).findByRole("checkbox", { name: "notes/b.md" }),
    ).toBeChecked();
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Share" }),
    );
    await waitFor(() => {
      expect(shared).toHaveBeenCalled();
    });
    expect(sentBody("/domains/eng/sync/share", "POST")).toEqual({
      files: ["notes/b.md"],
    });
  });

  it("a press on a conflicted box is no pick once the conflict is settled", async () => {
    // Her own file opens ticked and bob's does not. Bob's is also a draft
    // conflict of hers; a press on its box while it is off must not leave a
    // pick behind that ticks it once the conflict is settled.
    let settled = false;
    serve({
      "/domains/eng/sync/changes": () => ({
        action: "create",
        effective_title: "Share 2 engrams from eng",
        changes: [
          { path: "notes/a.md", kind: "modified", last_author: "human:bob" },
          { path: "notes/b.md", kind: "modified", last_author: "human:ada" },
        ],
        ...(settled ? {} : { draft_conflicts: [draftEntry("notes/a.md")] }),
      }),
      ...draftSidesRoute("notes/a.md"),
      "/domains/eng/drafts/conflicts/d1234567/resolve": (_path, init) => {
        if (init?.method !== "POST") {
          return null;
        }
        settled = true;
        return { draft: true, kept: "mine", kept_copy: false, remaining: 0 };
      },
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();
    const box = await within(dialog).findByRole("checkbox", {
      name: "notes/a.md",
    });
    await userEvent.click(box);
    expect(box).not.toBeChecked();

    await userEvent.click(
      within(dialog).getByRole("button", { name: "notes/a.md" }),
    );
    const settle = await screen.findByRole("dialog", {
      name: "Settle conflict",
    });
    await userEvent.click(
      await within(settle).findByRole("button", { name: "Keep mine" }),
    );

    // The plan comes back with no conflict: the box is on again, and it is
    // as the preselection left it, unticked.
    await waitFor(() => {
      expect(
        within(dialog).getByRole("checkbox", { name: "notes/a.md" }),
      ).not.toHaveAttribute("aria-disabled");
    });
    expect(
      within(dialog).getByRole("checkbox", { name: "notes/a.md" }),
    ).not.toBeChecked();
    expect(
      within(dialog).getByRole("checkbox", { name: "notes/b.md" }),
    ).toBeChecked();
  });

  it("opens the settle dialog from a conflicted path, and Escape leaves only that", async () => {
    serve({
      "/domains/eng/sync/changes": () => ({
        action: "create",
        effective_title: "Share 2 engrams from eng",
        changes: [
          { path: "notes/a.md", kind: "modified" },
          { path: "notes/b.md", kind: "modified" },
        ],
        draft_conflicts: [draftEntry("notes/a.md")],
      }),
      ...draftSidesRoute("notes/a.md"),
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();

    await userEvent.click(
      await within(dialog).findByRole("button", { name: "notes/a.md" }),
    );
    const settle = await screen.findByRole("dialog", {
      name: "Settle conflict",
    });
    expect(await within(settle).findByText("my draft text")).toBeVisible();

    await userEvent.keyboard("{Escape}");
    await waitFor(() => {
      expect(
        screen.queryByRole("dialog", { name: "Settle conflict" }),
      ).toBeNull();
    });
    expect(
      screen.getByRole("dialog", { name: "Share changes" }),
    ).toBeInTheDocument();
  });

  it("an Enter held on Share does not close the answer", async () => {
    serve({
      "/domains/eng/sync/changes": () => createPlan(),
      "/domains/eng/sync/share": () => ({
        outcome: "proposed",
        number: 7,
        url: "https://example.com/7",
      }),
    });
    renderApp("/d/eng");
    const dialog = await openShareDialog();
    await within(dialog).findByRole("checkbox", { name: "notes/a.md" });
    within(dialog).getByRole("button", { name: "Share" }).focus();
    await userEvent.setup().keyboard("{Enter>}");
    await waitFor(() => {
      expect(
        within(dialog).getByRole("button", { name: "Close" }),
      ).toHaveFocus();
    });
    expect(repeatEnter()).toBe(false);
  });

  it("gives the focus back to the card's button", async () => {
    serve({ "/domains/eng/sync/changes": () => createPlan() });
    renderApp("/d/eng");
    const card = await screen.findByRole("region", { name: "Proposals" });
    const opener = within(card).getByRole("button", { name: "Share changes" });
    // As in Safari, which gives a clicked button no focus.
    screen.getByRole("main").focus();
    fireEvent.click(opener);
    await screen.findByRole("dialog", { name: "Share changes" });
    await userEvent.keyboard("{Escape}");
    await waitFor(() => {
      expect(opener).toHaveFocus();
    });
  });

  it("keeps the focus in the share dialog when a conflict closes", async () => {
    let settled = false;
    serve({
      "/domains/eng/sync/changes": () => ({
        action: "create",
        effective_title: "Share 1 engram from eng",
        changes: [{ path: "notes/a.md", kind: "modified" }],
        ...(settled ? {} : { draft_conflicts: [draftEntry("notes/a.md")] }),
      }),
      ...draftSidesRoute("notes/a.md"),
      "/domains/eng/drafts/conflicts/d1234567/resolve": () => {
        settled = true;
        return { draft: true, kept: "mine", kept_copy: false, remaining: 0 };
      },
    });
    renderApp("/d/eng");
    const dialog = await openShareDialog();
    const path = await within(dialog).findByRole("button", {
      name: "notes/a.md",
    });
    await userEvent.click(path);
    await screen.findByRole("dialog", { name: "Settle conflict" });
    await userEvent.keyboard("{Escape}");
    await waitFor(() => {
      expect(path).toHaveFocus();
    });
    // Settled, the path is no way in any more, and the dialog's title takes it.
    await userEvent.click(path);
    await userEvent.click(
      await screen.findByRole("button", { name: "Keep mine" }),
    );
    await waitFor(() => {
      expect(
        within(dialog).getByRole("heading", { name: "Share changes" }),
      ).toHaveFocus();
    });
  });

  it("the share dialog offers no share when only conflicted files are left", async () => {
    serve({
      "/domains/eng/sync/changes": () => ({
        action: "create",
        effective_title: "Share 1 engram from eng",
        changes: [{ path: "notes/a.md", kind: "modified" }],
        draft_conflicts: [draftEntry("notes/a.md")],
      }),
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();

    expect(
      await within(dialog).findByRole("checkbox", { name: "notes/a.md" }),
    ).toHaveAttribute("aria-disabled", "true");
    // The group's own box has nothing it could take in.
    expect(
      within(dialog).getByRole("checkbox", { name: "Share all modified" }),
    ).toBeDisabled();
    expect(
      within(dialog).getByText(
        "These files do not fit the team's text, so you cannot share them yet: notes/a.md. Press a path to settle it.",
      ),
    ).toBeVisible();
    expect(
      within(dialog).getByText("Conflicts need settling before sharing."),
    ).toBeVisible();
    expect(
      within(dialog).getByRole("button", { name: "Share" }),
    ).toBeDisabled();
  });

  it("a conflicts_pending receipt lists the paths and opens the dialog", async () => {
    serve({
      "/domains/eng/sync/changes": () => ({
        action: "create",
        effective_title: "Share 1 engram from eng",
        changes: [{ path: "notes/a.md", kind: "modified" }],
      }),
      "/domains/eng/sync/share": (_path, init) =>
        init?.method === "POST"
          ? {
              outcome: "conflicts_pending",
              count: 1,
              conflicts: [draftEntry("notes/a.md")],
            }
          : null,
      ...draftSidesRoute("notes/a.md"),
    });

    renderApp("/d/eng");
    const dialog = await openShareDialog();
    await userEvent.click(
      await within(dialog).findByRole("button", { name: "Share" }),
    );

    expect(
      await within(dialog).findByText(
        "Conflicts need settling before sharing. Nothing was shared.",
      ),
    ).toBeVisible();
    await userEvent.click(
      within(dialog).getByRole("button", { name: "notes/a.md" }),
    );
    const settle = await screen.findByRole("dialog", {
      name: "Settle conflict",
    });
    expect(await within(settle).findByText("my draft text")).toBeVisible();

    // Settled, its path leaves the receipt: pressing it again would open a
    // conflict that is no longer there.
    await userEvent.click(
      within(settle).getByRole("button", { name: "Keep mine" }),
    );
    await waitFor(() => {
      expect(
        within(dialog).queryByRole("button", { name: "notes/a.md" }),
      ).toBeNull();
    });
  });
});

describe("the share dialog without the open proposals", () => {
  it("says they could not be read", async () => {
    serve({
      "/domains/eng/sync": () => {
        throw new ApiProblem(500, "internal", "the read failed");
      },
      "/domains/eng/sync/changes": () => createPlan(),
    });
    render(
      <MemoryRouter>
        <QueryClientProvider client={createQueryClient()}>
          <Tooltips>
            <AuthProvider>
              <ShareDialogBody domain="eng" onClose={vi.fn()} />
            </AuthProvider>
          </Tooltips>
        </QueryClientProvider>
      </MemoryRouter>,
    );
    expect(
      await screen.findByText(
        "The open proposals could not be read.",
        {},
        { timeout: 4000 },
      ),
    ).toHaveAttribute("role", "alert");
  });
});

describe("the share dialog of a direct domain without the proposals", () => {
  it("says nothing about proposals", async () => {
    serve({
      "/domains/eng/sync": () => {
        throw new ApiProblem(500, "internal", "the read failed");
      },
      "/domains/eng/sync/changes": () => ({
        ...createPlan(),
        sharing: "direct",
      }),
    });
    const client = createQueryClient();
    render(
      <MemoryRouter>
        <QueryClientProvider client={client}>
          <Tooltips>
            <AuthProvider>
              <ShareDialogBody domain="eng" onClose={vi.fn()} />
            </AuthProvider>
          </Tooltips>
        </QueryClientProvider>
      </MemoryRouter>,
    );
    await waitFor(
      () => {
        expect(
          client
            .getQueryCache()
            .getAll()
            .some((query) => query.state.status === "error"),
        ).toBe(true);
      },
      { timeout: 4000 },
    );
    expect(
      await screen.findByRole("textbox", { name: /title/i }),
    ).toBeVisible();
    expect(
      screen.queryByText("The open proposals could not be read."),
    ).toBeNull();
  }, 15000);
});
