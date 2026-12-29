/**
 * Moving only the evolve home, in the danger zone of a domain's settings: when
 * it is drawn, the one question before it, and how a running move is followed.
 * Mounted through the settings screen, beside the takeover of the Reflection,
 * because only one of the two may run.
 */

import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { ApiProblem, api } from "../api/client";
import type { MeResponse, Role } from "../api/model";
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

const MOVE = "/domains/eng/evolve-home/move";
const TAKEOVER = "/domains/eng/reflection/takeover";
const OLD = "https://old.example.com";
const THIRD = "https://third.example.com";
const MOVE_HERE = "Move the evolve home here";
const QUESTION = "Move the evolve home of eng to this server?";
const CAPTION =
  "After that, scheduled evolve runs of this domain run on this server. The Reflection stays where it is.";
const TAKEOVER_RUNS =
  "a takeover or restore of the Reflection of 'eng' runs; wait until it is done, or cancel it, then move the evolve home";
const MOVE_RUNS = "a move of the evolve home of 'eng' runs";

type Json = Record<string, unknown>;

/** The status as the route answers it, for a domain another server evolves. */
function status(overrides: Json = {}): Json {
  return {
    step: "none",
    home: OLD,
    refusal: null,
    number: null,
    url: null,
    old_home: null,
    last_error: null,
    next_try: null,
    can_cancel: false,
    ...overrides,
  };
}

const WAITING = status({
  step: "waiting_merge",
  number: 7,
  url: "https://github.com/acme/kb/pull/7",
  old_home: OLD,
  can_cancel: true,
});
const DONE = status({ step: "done", home: null, old_home: OLD });

/** The takeover of the same domain; without a mode it is not offered. */
const NO_TAKEOVER: Json = { step: "none", mode: null, refusal: null };

/** What the server answers now; a test changes it while the page is open. */
let now: Json;
let takeover: Json;

function serve({
  role = "admin",
  me = {},
  routes = {},
}: {
  role?: Role;
  me?: Partial<MeResponse>;
  routes?: Record<string, Answer>;
} = {}) {
  apiMock.mockImplementation(
    answersFor({
      "/auth/me": () =>
        meResponse({ user: userFixture({ name: "ada", role }), ...me }),
      "/domains": domainsResponse,
      "/domains/eng/manifest": () => ({ domain: "eng", markdown: "# eng\n" }),
      "/domains/eng/tree": () => ({
        domain: "eng",
        path: "/",
        folders: [],
        engrams: [],
      }),
      "/vocabulary": () => ({ domain: "eng", tags: [] }),
      "/domains/eng/members": () => ({
        owner: role === "admin" ? null : "ada",
        visibility: role === "admin" ? "shared" : "private",
        members: [],
      }),
      [MOVE]: () => now,
      [TAKEOVER]: () => takeover,
      ...routes,
    }),
  );
}

/** A route that answers every press with `next`, and keeps it. */
function answer(next: Json): Answer {
  return (_path, init) => {
    if (init?.method !== undefined && init.method !== "GET") {
      now = next;
    }
    return now;
  };
}

/** How often the app sent this, by method and full path. */
function count(method: string, path: string): number {
  return apiMock.mock.calls.filter(
    ([sent, init]) => sent === path && (init?.method ?? "GET") === method,
  ).length;
}

/** What the starts sent. */
function bodies(): unknown[] {
  return apiMock.mock.calls
    .filter(([, init]) => init?.method === "POST")
    .map(([, init]) => JSON.parse(init?.body as string) as unknown);
}

const CARD = { name: "Home of the evolve loop" };
const card = () => screen.findByRole("region", CARD);
const step = () =>
  screen.getByRole("group", { name: "Move of the evolve home of eng" });
const button = (name: string) => screen.getByRole("button", { name });

/** Look again, as a return to the tab does. */
function look() {
  act(() => {
    window.dispatchEvent(new Event("visibilitychange"));
  });
}

function open() {
  serve();
  return renderApp("/d/eng/settings");
}

/** That the card stays away also once its answer has landed. */
async function expectNoCard() {
  await screen.findByRole("region", { name: "Danger zone" });
  await waitFor(() => {
    expect(count("GET", MOVE)).toBe(1);
  });
  await act(async () => {
    await new Promise((resolve) => {
      setTimeout(resolve, 20);
    });
  });
  expect(screen.queryByRole("region", CARD)).toBeNull();
}

async function moveIt() {
  await userEvent.click(button(MOVE_HERE));
  await userEvent.click(button("Move"));
}

beforeEach(() => {
  apiMock.mockReset();
  localStorage.clear();
  now = status();
  takeover = NO_TAKEOVER;
});

describe("who sees the card", () => {
  it("draws nothing when no other server is the evolve home", async () => {
    now = status({ home: null });
    open();
    await expectNoCard();
  });

  it("asks nothing for a person who is no instance admin", async () => {
    serve({ role: "editor" });
    renderApp("/d/eng/settings");
    const zone = await screen.findByRole("region", { name: "Danger zone" });
    await within(zone).findByRole("button", { name: "Unregister domain" });
    expect(screen.queryByRole("region", CARD)).toBeNull();
    expect(count("GET", MOVE)).toBe(0);
  });

  it("shows for a domain without a Reflection", async () => {
    open();
    expect(await card()).toHaveTextContent(`Now: ${OLD}`);
    expect(await card()).toHaveTextContent(CAPTION);
    expect(button(MOVE_HERE)).toBeVisible();
    expect(
      screen.queryByRole("region", { name: "Home of the Reflection" }),
    ).toBeNull();
  });

  it("says why the status could not be read", async () => {
    serve({
      routes: {
        [MOVE]: () => {
          throw new ApiProblem(409, "conflict", "the disk is not mounted");
        },
      },
    });
    renderApp("/d/eng/settings");
    expect(await screen.findByText("the disk is not mounted")).toBeVisible();
  });
});

describe("the question", () => {
  it("asks before it moves, and sends the home it showed", async () => {
    serve({ routes: { [MOVE]: answer(WAITING) } });
    renderApp("/d/eng/settings");
    await card();
    expect(screen.queryByText(QUESTION)).toBeNull();
    await userEvent.click(button(MOVE_HERE));
    expect(screen.getByText(QUESTION)).toBeVisible();
    expect(button("Move")).toHaveFocus();
    expect(button("Move")).toHaveAccessibleDescription(QUESTION);
    expect(screen.queryByLabelText(/to confirm/)).toBeNull();

    await userEvent.click(button("Cancel"));
    expect(screen.queryByText(QUESTION)).toBeNull();
    expect(button(MOVE_HERE)).toHaveFocus();
    expect(bodies()).toEqual([]);

    await moveIt();
    await waitFor(() => {
      expect(step()).toHaveFocus();
    });
    expect(bodies()).toEqual([{ home: OLD }]);
  });

  it("closes when another server became the home, and then asks about that one", async () => {
    serve({ routes: { [MOVE]: answer(WAITING) } });
    renderApp("/d/eng/settings");
    const region = await card();
    await userEvent.click(button(MOVE_HERE));
    now = status({ home: THIRD });
    look();
    await waitFor(() => {
      expect(region).toHaveTextContent(`Now: ${THIRD}`);
    });
    expect(screen.queryByText(QUESTION)).toBeNull();
    expect(button(MOVE_HERE)).toHaveFocus();
    await moveIt();
    expect(bodies()).toEqual([{ home: THIRD }]);
  });

  it("shows a refused start beside its button", async () => {
    const sentence = "MANIFEST.md on GitHub names no evolve home for 'eng' now";
    serve({
      routes: {
        [MOVE]: (_path, init) => {
          if (init?.method === "POST") {
            throw new ApiProblem(409, "conflict", sentence);
          }
          return now;
        },
      },
    });
    renderApp("/d/eng/settings");
    await card();
    await moveIt();
    expect(await screen.findByRole("alert")).toHaveTextContent(sentence);
    expect(button(MOVE_HERE)).toHaveAccessibleDescription(sentence);
    expect(button(MOVE_HERE)).toHaveFocus();
    expect(bodies()).toHaveLength(1);
    // Asking again takes the old failure away.
    await userEvent.click(button(MOVE_HERE));
    expect(screen.queryByRole("alert")).toBeNull();
  });
});

describe("a move", () => {
  it("follows the pull request and cancels it", async () => {
    now = WAITING;
    serve({ routes: { [MOVE]: answer(status({ step: "declined" })) } });
    renderApp("/d/eng/settings");
    expect(await card()).toHaveTextContent(`Now: ${OLD}`);
    expect(within(step()).getByRole("status")).toHaveTextContent(
      "Waiting for the merge",
    );
    expect(
      within(step()).getByRole("link", { name: "Pull request #7" }),
    ).toHaveAttribute("href", "https://github.com/acme/kb/pull/7");
    expect(screen.queryByRole("button", { name: MOVE_HERE })).toBeNull();

    await userEvent.click(button("Cancel"));
    await waitFor(() => {
      expect(step()).toHaveTextContent(
        "The last move ended. This server did not become the evolve home.",
      );
    });
    expect(count("DELETE", MOVE)).toBe(1);
    expect(step()).toHaveFocus();
    expect(button(MOVE_HERE)).toBeVisible();
  });

  it.each([
    ["after a step it showed", WAITING],
    ["also when it saw no step before", status()],
  ])("stays with Done until the page is left, %s", async (_when, before) => {
    now = before;
    const first = open();
    const region = await card();
    now = DONE;
    look();
    await waitFor(() => {
      expect(step()).toHaveTextContent(
        "Evolve runs here now. Point your evolve runner at this server.",
      );
    });
    expect(region).not.toHaveTextContent("Now:");
    expect(screen.queryByRole("button", { name: MOVE_HERE })).toBeNull();
    const asked = count("GET", MOVE);
    look();
    await waitFor(() => {
      expect(count("GET", MOVE)).toBeGreaterThan(asked);
    });
    expect(region).toBeVisible();
    first.unmount();

    apiMock.mockReset();
    open();
    await expectNoCard();
  });

  it("starts again after a record that cannot be read", async () => {
    now = status({ step: null, last_error: "the record cannot be read" });
    serve({ routes: { [MOVE]: answer(WAITING) } });
    renderApp("/d/eng/settings");
    await card();
    expect(step()).toHaveTextContent("Reason: the record cannot be read");
    await moveIt();
    await waitFor(() => {
      expect(step()).toHaveTextContent("Waiting for the merge");
    });
    expect(step()).not.toHaveTextContent("the record cannot be read");
    expect(bodies()).toEqual([{ home: OLD }]);
  });
});

describe("what shuts it", () => {
  it.each<[string, Json, Partial<MeResponse>, Json, string]>([
    [
      "while a takeover runs",
      status({ refusal: TAKEOVER_RUNS }),
      {},
      {},
      TAKEOVER_RUNS,
    ],
    [
      "on a read-only server",
      status(),
      { read_only: true },
      {},
      "This instance is read only, so nothing here can be changed.",
    ],
    [
      "during a rename",
      status(),
      {},
      { renaming: true },
      "A rename of this domain is already running.",
    ],
  ])("is shut with its reason %s", async (_when, answered, me, row, reason) => {
    now = answered;
    serve({
      me,
      routes: {
        "/domains": () => ({
          ...domainsResponse(),
          domains: [{ ...domainsResponse().domains[0], ...row }],
        }),
      },
    });
    renderApp("/d/eng/settings");
    const region = await card();
    await waitFor(() => {
      expect(button(MOVE_HERE)).toHaveAccessibleDescription(reason);
    });
    expect(button(MOVE_HERE)).toHaveAttribute("aria-disabled", "true");
    expect(within(region).getByRole("status")).toHaveTextContent(reason);
    await userEvent.click(button(MOVE_HERE));
    expect(screen.queryByText(QUESTION)).toBeNull();
  });

  it("cancels nothing on a read-only server", async () => {
    now = WAITING;
    serve({ me: { read_only: true } });
    renderApp("/d/eng/settings");
    await card();
    expect(step()).toHaveTextContent("Waiting for the merge");
    expect(screen.queryByRole("button", { name: "Cancel" })).toBeNull();
  });
});

describe("beside the takeover of the Reflection", () => {
  const OFFERED: Json = { step: "none", mode: "take_over", refusal: null };

  it("a start here shuts the takeover at once, and a cancel opens it", async () => {
    takeover = OFFERED;
    serve({
      routes: {
        [MOVE]: (_path, init) => {
          if (init?.method === "POST") {
            now = WAITING;
            takeover = { ...OFFERED, refusal: MOVE_RUNS };
          }
          if (init?.method === "DELETE") {
            now = status({ step: "declined" });
            takeover = OFFERED;
          }
          return now;
        },
      },
    });
    renderApp("/d/eng/settings");
    await card();
    const take = await screen.findByRole("button", {
      name: "Take over the Reflection",
    });
    expect(take).toHaveAttribute("aria-disabled", "false");
    await moveIt();
    await waitFor(() => {
      expect(take).toHaveAccessibleDescription(MOVE_RUNS);
    });
    await userEvent.click(button("Cancel"));
    await waitFor(() => {
      expect(take).toHaveAttribute("aria-disabled", "false");
    });
    // The preview is what asks GitHub.
    expect(count("GET", `${TAKEOVER}?preview=true`)).toBe(0);
  });

  it("opens again once a takeover is cancelled", async () => {
    now = status({ refusal: TAKEOVER_RUNS });
    takeover = { ...OFFERED, step: "waiting_merge", can_cancel: true };
    serve({
      routes: {
        [TAKEOVER]: (_path, init) => {
          if (init?.method === "DELETE") {
            takeover = { ...OFFERED, step: "declined" };
            now = status();
          }
          return takeover;
        },
      },
    });
    renderApp("/d/eng/settings");
    await card();
    expect(button(MOVE_HERE)).toHaveAttribute("aria-disabled", "true");
    await userEvent.click(
      await screen.findByRole("button", { name: "Cancel" }),
    );
    await waitFor(() => {
      expect(button(MOVE_HERE)).toHaveAttribute("aria-disabled", "false");
    });
  });

  /** A press the server refuses, because another admin was faster. */
  function overtaken(by: () => void, refusal: string, read: () => Json) {
    return ((_path, init) => {
      if (init?.method === "POST") {
        by();
        throw new ApiProblem(409, "conflict", refusal);
      }
      return read();
    }) satisfies Answer;
  }

  it("shows the takeover another admin started when a start here is refused", async () => {
    takeover = OFFERED;
    serve({
      routes: {
        [MOVE]: overtaken(
          () => {
            takeover = { ...OFFERED, step: "waiting_merge" };
            now = status({ refusal: TAKEOVER_RUNS });
          },
          TAKEOVER_RUNS,
          () => now,
        ),
      },
    });
    renderApp("/d/eng/settings");
    await card();
    await screen.findByRole("button", { name: "Take over the Reflection" });
    await moveIt();
    expect(
      await screen.findByRole("group", { name: "Reflection takeover of eng" }),
    ).toHaveTextContent("Waiting for the merge");
    expect(count("GET", `${TAKEOVER}?preview=true`)).toBe(0);
  });

  it("shows the move another admin started when a takeover is refused", async () => {
    takeover = OFFERED;
    const start = overtaken(
      () => {
        now = WAITING;
        takeover = { ...OFFERED, refusal: MOVE_RUNS };
      },
      MOVE_RUNS,
      () => takeover,
    );
    serve({
      routes: {
        [TAKEOVER]: (path, init) =>
          path.endsWith("?preview=true")
            ? { ...OFFERED, home: OLD, new_home: "https://new.example.com" }
            : start(path, init),
      },
    });
    renderApp("/d/eng/settings");
    await card();
    await userEvent.click(
      await screen.findByRole("button", { name: "Take over the Reflection" }),
    );
    await screen.findByText("The backup is checked. This will happen:");
    await userEvent.type(screen.getByLabelText("Type eng to confirm"), "eng");
    await userEvent.click(button("Confirm takeover"));
    await waitFor(() => {
      expect(step()).toHaveTextContent("Waiting for the merge");
    });
  });
});
