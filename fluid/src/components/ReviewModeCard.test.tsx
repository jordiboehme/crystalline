/**
 * The review-mode card: which way a write in this domain goes, and the plan
 * that has to be answered before anybody's private drafts end.
 *
 * Mounted through the domain screen the way `MembersCard` is, because what is
 * under test is compositional: the state the card draws comes off the domain
 * listing every screen already reads, not from a route of its own.
 *
 * The property under test throughout: the destructive half is never one press
 * away. Taking review mode off asks the server what it would end, shows every
 * actor and every draft, and sends an answer that names each of them.
 */

import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { ApiProblem, api } from "../api/client";
import { defined } from "../test/assert";
import type { Answer } from "../test/harness";
import {
  answersFor,
  domainsResponse,
  meResponse,
  renderApp,
  userFixture,
} from "../test/harness";

vi.mock("../api/client", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../api/client")>();
  return { ...actual, api: vi.fn(), setCsrfToken: vi.fn() };
});

const apiMock = vi.mocked(api);

/** The domain listing, with `eng` reviewing changes or not. */
function listing(reviewing: boolean) {
  const base = domainsResponse();
  return {
    ...base,
    domains: base.domains.map((row) => ({
      ...row,
      review: reviewing ? "overlay" : null,
    })),
  };
}

/** The plan `PUT /domains/eng/review` answers a body with no folds. */
function planResponse(overrides: Record<string, unknown> = {}) {
  return {
    domain: "eng",
    mode: "direct",
    review: "overlay",
    applied: false,
    actors: [
      {
        actor: "ada",
        entries: 2,
        drafts: [
          {
            path: "plan.md",
            permalink: "plan",
            tombstone: false,
            conflict: null,
          },
          {
            path: "notes/gone.md",
            permalink: "notes/gone.md",
            tombstone: true,
            conflict: null,
          },
        ],
      },
      {
        actor: "bo",
        entries: 1,
        drafts: [
          {
            path: "rota.md",
            permalink: "rota",
            tombstone: false,
            conflict:
              "the address 'rota' already belongs to other.md in the folder the team shares",
          },
        ],
      },
    ],
    contested_paths: [],
    contested_addresses: [],
    ...overrides,
  };
}

/** The JSON body a mocked call carried, typed rather than guessed at. */
function sent(init: RequestInit | undefined): {
  mode: string;
  folds?: Record<string, string>;
} {
  const body = init?.body;
  return JSON.parse(typeof body === "string" ? body : "{}") as {
    mode: string;
    folds?: Record<string, string>;
  };
}

function serve(routes: Record<string, Answer> = {}, reviewing = true) {
  apiMock.mockImplementation(
    answersFor({
      "/auth/me": () =>
        meResponse({ user: userFixture({ name: "ada", role: "admin" }) }),
      "/domains": () => listing(reviewing),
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
      "/domains/eng/members": () => ({
        owner: null,
        visibility: "shared",
        members: [],
      }),
      ...routes,
    }),
  );
}

describe("ReviewModeCard", () => {
  beforeEach(() => {
    apiMock.mockReset();
  });

  it("says which way a write goes, and turns the mode on", async () => {
    const calls: unknown[] = [];
    serve(
      {
        "/domains/eng/review": (_path, init) => {
          calls.push(sent(init));
          return {};
        },
        "/domains/eng/sync": () => ({ domains: [{ name: "eng" }] }),
      },
      false,
    );
    renderApp("/d/eng/settings");

    const region = await screen.findByRole("region", { name: "Review mode" });
    expect(
      within(region).getByText(/lands in the folder straight away/),
    ).toBeInTheDocument();

    await userEvent.click(
      within(region).getByRole("button", {
        name: "Review changes before they land",
      }),
    );
    await waitFor(() => {
      expect(calls).toEqual([{ mode: "overlay" }]);
    });
  });

  it("asks what leaving would end before it ends anything", async () => {
    const calls: unknown[] = [];
    serve({
      "/domains/eng/review": (_path, init) => {
        const body = sent(init);
        calls.push(body);
        return body.folds === undefined ? planResponse() : {};
      },
    });
    renderApp("/d/eng/settings");

    const region = await screen.findByRole("region", { name: "Review mode" });
    await userEvent.click(
      within(region).getByRole("button", { name: "Take review mode off" }),
    );

    // The plan, not the change: every actor, every draft, and the deletion said
    // to be one.
    await screen.findByText(/ada \(2\)/);
    expect(screen.getByText(/drafted plan.md/)).toBeInTheDocument();
    expect(screen.getByText(/deleted notes\/gone.md/)).toBeInTheDocument();
    expect(screen.getByText(/already belongs to other.md/)).toBeInTheDocument();
    expect(calls).toEqual([{ mode: "direct" }]);

    // One answer per actor, and the one that ends somebody's work is chosen
    // rather than defaulted into.
    await userEvent.click(
      defined(
        screen.getAllByRole("radio", { name: "End them" })[1],
        "bo's End them radio",
      ),
    );
    await userEvent.click(
      defined(
        screen.getAllByRole("button", { name: "Take review mode off" })[0],
        "the answered plan's Take review mode off button",
      ),
    );
    await waitFor(() => {
      expect(calls[1]).toEqual({
        mode: "direct",
        folds: { ada: "fold", bo: "discard" },
      });
    });
  });

  it("names an actor whose files could not be read", async () => {
    serve({
      "/domains/eng/review": (_path, init) =>
        sent(init).folds === undefined
          ? planResponse({
              actors: [
                {
                  actor: "ada",
                  entries: 0,
                  files_unreadable: true,
                  drafts: [],
                },
              ],
            })
          : {},
    });
    renderApp("/d/eng/settings");

    const region = await screen.findByRole("region", { name: "Review mode" });
    await userEvent.click(
      within(region).getByRole("button", { name: "Take review mode off" }),
    );

    // She is in the plan rather than left out of it, and the plan says what
    // could not be read: taking review mode off is refused until it can be.
    await screen.findByText(/The files ada has drafted could not be read/);
    expect(
      within(region).getByText(
        /review mode cannot be taken off until they can/,
      ),
    ).toBeInTheDocument();
  });

  it("names an actor whose conflicts could not be read, in the server's sentence", async () => {
    serve({
      "/domains/eng/review": (_path, init) =>
        sent(init).folds === undefined
          ? planResponse({
              actors: [
                {
                  actor: "ada",
                  entries: 1,
                  conflicts_unreadable: true,
                  conflicts_unreadable_reason:
                    "The draft records of 'ada' could not be read, so their drafts cannot be folded safely. Choose discard for 'ada', which ends their text, or ask an admin to repair the records and fold again.",
                  drafts: [
                    {
                      path: "notes/a.md",
                      permalink: "notes/a",
                      tombstone: false,
                      conflict: null,
                    },
                  ],
                },
              ],
            })
          : {},
    });
    renderApp("/d/eng/settings");

    const region = await screen.findByRole("region", { name: "Review mode" });
    await userEvent.click(
      within(region).getByRole("button", { name: "Take review mode off" }),
    );

    // Why writing her drafts into the folder is refused, said before anybody
    // answers, on her own row, in the server's own sentence.
    expect(
      await within(region).findByText(
        "The draft records of 'ada' could not be read, so their drafts cannot be folded safely. Choose discard for 'ada', which ends their text, or ask an admin to repair the records and fold again.",
      ),
    ).toBeVisible();
  });

  it("says which of the draft changes is a file", async () => {
    serve({
      "/domains/eng/review": (_path, init) =>
        sent(init).folds === undefined
          ? planResponse({
              actors: [
                {
                  actor: "ada",
                  entries: 3,
                  drafts: [
                    {
                      path: "plan.md",
                      permalink: "plan",
                      tombstone: false,
                      conflict: null,
                    },
                    {
                      path: "assets/deck.png",
                      kind: "file",
                      tombstone: false,
                      conflict: null,
                    },
                    {
                      path: "assets/old.png",
                      kind: "file",
                      tombstone: true,
                      conflict: null,
                    },
                  ],
                },
              ],
            })
          : {},
    });
    renderApp("/d/eng/settings");

    const region = await screen.findByRole("region", { name: "Review mode" });
    await userEvent.click(
      within(region).getByRole("button", { name: "Take review mode off" }),
    );

    // Her line counts everything she is holding and says how much of it is
    // files, and each file row says which it is: folding a file puts bytes in
    // the team's folder, which is not what folding a page does.
    await screen.findByText(/ada \(3 draft changes, 2 of them files\)/);
    expect(
      within(region).getByText(/drafted the file assets\/deck.png/),
    ).toBeInTheDocument();
    expect(
      within(region).getByText(/deleted the file assets\/old.png/),
    ).toBeInTheDocument();
    expect(within(region).getByText(/drafted plan.md/)).toBeInTheDocument();
  });

  it("names both kinds of trouble a fold runs into", async () => {
    serve({
      "/domains/eng/review": (_path, init) =>
        sent(init).folds === undefined
          ? planResponse({
              contested_paths: [{ path: "plan.md", actors: ["ada", "bo"] }],
              contested_addresses: [
                {
                  permalink: "shared",
                  paths: ["alpha.md", "beta.md"],
                  actors: ["ada", "bo"],
                },
              ],
            })
          : {},
    });
    renderApp("/d/eng/settings");

    const region = await screen.findByRole("region", { name: "Review mode" });
    await userEvent.click(
      within(region).getByRole("button", { name: "Take review mode off" }),
    );
    await screen.findByText(/ada \(2\)/);
    // A path two people are drafting, and an address two of their different
    // paths both answer to. A plan that showed one and hid the other would
    // read as clean and then be refused at the confirm.
    expect(
      within(region).getByText(/plan.md is drafted by ada and bo/),
    ).toBeInTheDocument();
    expect(
      within(region).getByText(/alpha.md and beta.md/),
    ).toBeInTheDocument();
  });

  it("shows the server's refusal in the server's own words", async () => {
    serve({
      "/domains/eng/review": (_path, init) => {
        const body = sent(init);
        if (body.folds === undefined) {
          return planResponse();
        }
        throw new ApiProblem(
          409,
          "Conflict",
          "'ada' and 'bo' are both drafting plan.md in domain 'eng', and only one of them can be the file",
        );
      },
    });
    renderApp("/d/eng/settings");

    const region = await screen.findByRole("region", { name: "Review mode" });
    await userEvent.click(
      within(region).getByRole("button", { name: "Take review mode off" }),
    );
    await screen.findByText(/ada \(2\)/);
    await userEvent.click(
      defined(
        screen.getAllByRole("button", { name: "Take review mode off" })[0],
        "the answered plan's Take review mode off button",
      ),
    );
    // Scoped to the card: the app frame carries live regions of its own, and a
    // bare role query would find whichever came first.
    await waitFor(() => {
      expect(within(region).getByRole("alert")).toHaveTextContent(
        /only one of them can be the file/,
      );
    });
  });

  /** The card of a domain that does not review, and what the server was sent. */
  async function openCard(
    sync: Answer,
    row: Record<string, unknown> = {},
    reviewing = false,
  ) {
    const calls: unknown[] = [];
    serve(
      {
        "/domains": () => {
          const base = listing(reviewing);
          return {
            ...base,
            domains: base.domains.map((each) => ({ ...each, ...row })),
          };
        },
        "/domains/eng/sync": sync,
        "/domains/eng/review": (_path, init) => {
          calls.push(sent(init));
          return reviewing ? planResponse() : {};
        },
      },
      reviewing,
    );
    renderApp("/d/eng/settings");
    const region = await screen.findByRole("region", { name: "Review mode" });
    return { region, calls };
  }
  const REVIEW = { name: "Review changes before they land" };
  const noOrigin = () => {
    throw new ApiProblem(404, "not found", "domain 'eng' has no origin");
  };

  it("says a domain without a repository has to be connected first, and sends nothing", async () => {
    const { region, calls } = await openCard(noOrigin);
    const button = within(region).getByRole("button", REVIEW);
    expect(button).toHaveAttribute("aria-disabled", "true");
    expect(button).toBeEnabled();
    expect(button).toHaveAccessibleDescription(
      "Connect this domain to a GitHub repository first.",
    );
    await userEvent.click(button);
    expect(calls).toEqual([]);
  });

  it("lets the server decide while the sync state failed for another reason", async () => {
    const { region, calls } = await openCard(() => {
      throw new ApiProblem(409, "conflict", "GitHub is off");
    });
    const button = within(region).getByRole("button", REVIEW);
    expect(button).not.toHaveAttribute("aria-disabled", "true");
    expect(button).not.toHaveAccessibleDescription();
    await userEvent.click(button);
    await waitFor(() => {
      expect(calls).toEqual([{ mode: "overlay" }]);
    });
  });

  it("does not tell a domain in the database to connect a repository", async () => {
    const { region } = await openCard(noOrigin, { kind: "virtual" });
    expect(within(region).queryByText(/Connect this domain/)).toBeNull();
  });

  it("always takes review mode off, also without a repository", async () => {
    const { region, calls } = await openCard(noOrigin, {}, true);
    expect(within(region).queryByText(/Connect this domain/)).toBeNull();
    await userEvent.click(
      within(region).getByRole("button", { name: "Take review mode off" }),
    );
    await waitFor(() => {
      expect(calls).toEqual([{ mode: "direct" }]);
    });
  });

  it("lets the server decide after a 404 that is not the server's own", async () => {
    let asked = false;
    const { region, calls } = await openCard(() => {
      asked = true;
      throw new ApiProblem(
        404,
        "Not Found",
        "the proxy knows no such path",
        {},
        false,
      );
    });
    await waitFor(() => {
      expect(asked).toBe(true);
    });
    // Nothing on this page says that the answer has landed.
    await act(async () => {
      await new Promise((done) => setTimeout(done, 50));
    });
    expect(within(region).queryByText(/Connect this domain/)).toBeNull();
    await userEvent.click(within(region).getByRole("button", REVIEW));
    await waitFor(() => {
      expect(calls).toEqual([{ mode: "overlay" }]);
    });
  });
});
