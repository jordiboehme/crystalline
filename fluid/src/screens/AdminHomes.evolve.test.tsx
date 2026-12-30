/**
 * Administration > Move homes here, the choice "Only the evolve home": its own
 * list, one question without a field to type in, moves one after another, and
 * rows that stay when their domain leaves the server's list.
 *
 * The server here keeps one move per domain, so a start and a cancel change
 * the list the way the real one does.
 */

import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { focusManager } from "@tanstack/react-query";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { ApiProblem, api } from "../api/client";
import type { MeResponse } from "../api/model";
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

const PAGE = "/admin/homes";
const MOVES = "/evolve-home/moves";
const OLD = "https://old.example.com";
const OLDER = "https://older.example.com";
const ONLY_EVOLVE = "Only the evolve home. The Reflection stays where it is.";
const REFLECTIONS =
  "Reflections. The evolve home goes along when it is on the same server.";
const PICKS_ONE =
  "A domain without an evolve home is not listed. The first scheduled evolve run picks one.";

type Json = Record<string, unknown>;

const NONE: Json = {
  step: "none",
  refusal: null,
  number: null,
  url: null,
  old_home: null,
  last_error: null,
  next_try: null,
  can_cancel: false,
};
const WAITING: Json = {
  step: "waiting_merge",
  number: 7,
  url: "https://github.com/acme/kb/pull/7",
  can_cancel: true,
};

interface Held {
  /** Null once this server is the evolve home. */
  home: string | null;
  status: Json;
  start: () => unknown;
}

/** What the server holds, by domain. */
let held: Record<string, Held>;
/** The domains whose Reflection has its home elsewhere. */
let reflections: string[];

function put(domain: string, home = OLD, status: Json = {}): Held {
  const one: Held = {
    home,
    status: { ...NONE, ...status },
    start: () => {
      one.status = { ...NONE, step: "changing_home", can_cancel: true };
      return answerOf(one);
    },
  };
  held[domain] = one;
  return one;
}
const answerOf = (one: Held): Json => ({ ...one.status, home: one.home });

const move: Answer = (path, init) => {
  const one = held[decodeURIComponent(path.split("/")[2] ?? "")];
  if (one === undefined) {
    throw new ApiProblem(404, "not found", `no domain at ${path}`);
  }
  switch (init?.method) {
    case "POST":
      return one.start();
    case "DELETE":
      one.status = { ...NONE, step: "declined" };
      return answerOf(one);
    default:
      return answerOf(one);
  }
};

function serve(me: Partial<MeResponse> = {}) {
  apiMock.mockImplementation(
    answersFor({
      "/auth/me": () =>
        meResponse({ user: userFixture({ role: "admin" }), ...me }),
      "/domains": domainsResponse,
      "/activity": () => ({ timeframe: "7d", count: 0, engrams: [] }),
      "/reflection/takeovers": () => ({
        domains: reflections.map((domain) => ({
          ...NONE,
          domain,
          home: OLD,
        })),
      }),
      [MOVES]: () => ({
        domains: Object.entries(held)
          .filter(([, { home }]) => home !== null)
          .map(([domain, one]) => ({ domain, ...answerOf(one) })),
      }),
      ...Object.fromEntries(
        Object.keys(held).map((domain) => [
          `/domains/${domain}/evolve-home/move`,
          move,
        ]),
      ),
    }),
  );
}

/** What the page sent about homes, in order, as "METHOD path". */
function sent(): string[] {
  return apiMock.mock.calls
    .filter(([path]) => /takeover|evolve-home/.test(path))
    .map(([path, init]) => {
      const parts = path.split("/");
      return `${init?.method ?? "GET"} ${parts[1] === "domains" ? (parts[2] ?? "") : path}`;
    });
}
const of = (what: string) => sent().filter((one) => one.startsWith(what));

/** What each start sent, in order. */
function bodies(): unknown[] {
  return apiMock.mock.calls
    .filter(([, init]) => init?.method === "POST")
    .map(([path, init]) => [
      path.split("/")[2],
      JSON.parse(init?.body as string) as unknown,
    ]);
}

function later(): {
  promise: Promise<unknown>;
  resolve: (value: unknown) => void;
} {
  let resolve: (value: unknown) => void = () => {};
  const promise = new Promise((yes) => {
    resolve = yes;
  });
  return { promise, resolve };
}

/** Look again, as a return to the tab does. */
function look() {
  act(() => {
    window.dispatchEvent(new Event("visibilitychange"));
  });
}

const choice = (name: string) => screen.getByRole("radio", { name });
const row = (domain: string) => screen.getByRole("listitem", { name: domain });
const box = (domain: string) => screen.getByRole("checkbox", { name: domain });
const button = (name: string) => screen.getByRole("button", { name });
const progress = () => screen.getByTestId("takeover-progress");
const evolveList = () =>
  screen.findByRole("list", {
    name: "Domains with their evolve home on another server",
  });
const question = (domains: string) =>
  screen.queryByRole("region", {
    name: `Move the evolve home of ${domains} to this server?`,
  });

/** Open the page and take the second choice. */
async function open() {
  renderApp(PAGE);
  await userEvent.click(
    await screen.findByRole("radio", { name: ONLY_EVOLVE }),
  );
}
async function pick(...domains: string[]) {
  await evolveList();
  for (const domain of domains) {
    await userEvent.click(box(domain));
  }
}
async function moveThem(...domains: string[]) {
  await pick(...domains);
  await userEvent.click(button("Move selected"));
  await userEvent.click(button("Move"));
}
async function unfold(domain: string) {
  await userEvent.click(button(`Details of ${domain}`));
}

beforeEach(() => {
  apiMock.mockReset();
  localStorage.clear();
  held = {};
  reflections = [];
});

describe("the choice", () => {
  it("opening the page asks only for the Reflections, the second choice only for the evolve homes", async () => {
    reflections = ["notes"];
    put("eng");
    serve();
    renderApp(PAGE);
    const group = await screen.findByRole("radiogroup", {
      name: "What to move",
    });
    expect(within(group).getAllByRole("radio")).toHaveLength(2);
    expect(choice(REFLECTIONS)).toBeChecked();
    await screen.findByRole("listitem", { name: "notes" });
    expect(sent()).toEqual(["GET /reflection/takeovers"]);

    await userEvent.click(choice(ONLY_EVOLVE));
    await evolveList();
    expect(row("eng")).toHaveTextContent("old.example.com");
    expect(screen.queryByRole("listitem", { name: "notes" })).toBeNull();
    expect(screen.getByText(PICKS_ONE)).toBeVisible();
    expect(sent()).toEqual(["GET /reflection/takeovers", `GET ${MOVES}`]);
  });

  it("a changed choice clears the selection", async () => {
    put("eng");
    serve();
    await open();
    await pick("eng");
    expect(progress()).toHaveTextContent("1 selected");
    await userEvent.click(choice(REFLECTIONS));
    await userEvent.click(choice(ONLY_EVOLVE));
    await evolveList();
    expect(box("eng")).not.toBeChecked();
    expect(progress()).toHaveTextContent("");
  });

  it("the choice is locked until every start has its answer", async () => {
    const answer = later();
    const a = put("a");
    a.start = () => answer.promise;
    serve();
    await open();
    expect(choice(REFLECTIONS)).not.toHaveAttribute("aria-disabled", "true");
    await moveThem("a");
    await waitFor(() => {
      expect(of("POST")).toEqual(["POST a"]);
    });
    for (const name of [REFLECTIONS, ONLY_EVOLVE]) {
      expect(choice(name)).toHaveAttribute("aria-disabled", "true");
      expect(choice(name)).toHaveAccessibleDescription(
        "Wait until every start is sent.",
      );
    }
    await userEvent.click(choice(REFLECTIONS));
    expect(choice(ONLY_EVOLVE)).toBeChecked();
    expect(row("a")).toHaveTextContent("Starting");
    expect(screen.getByText(/^Keep this page open/)).toBeVisible();

    a.status = { ...NONE, step: "changing_home" };
    await act(async () => {
      answer.resolve(answerOf(a));
      await Promise.resolve();
    });
    await waitFor(() => {
      expect(choice(REFLECTIONS)).not.toHaveAttribute("aria-disabled", "true");
    });
    expect(choice(REFLECTIONS)).toHaveAccessibleDescription("");
    await userEvent.click(choice(REFLECTIONS));
    expect(choice(REFLECTIONS)).toBeChecked();
  });
});

describe("the question", () => {
  it("the question names the domains and their old servers, and Cancel sends nothing", async () => {
    put("eng");
    put("ops", OLDER);
    put("work");
    serve();
    await open();
    await pick("ops", "eng");
    expect(question("2 domains")).toBeNull();
    await userEvent.click(button("Move selected"));
    const asked = question("2 domains");
    expect(asked).toBeVisible();
    expect(
      within(asked as HTMLElement)
        .getAllByRole("listitem")
        .map((one) => one.textContent),
    ).toEqual(["eng, now on old.example.com", "ops, now on older.example.com"]);
    expect(
      screen.getByRole("heading", {
        name: "Move the evolve home of 2 domains to this server?",
      }),
    ).toHaveFocus();
    await userEvent.click(button("Cancel"));
    expect(question("2 domains")).toBeNull();
    expect(button("Move selected")).toHaveFocus();
    expect(box("eng")).toBeChecked();
    expect(sent().filter((one) => !one.startsWith("GET /"))).toEqual([]);
  });

  it("closes when the selection changes", async () => {
    put("eng");
    put("ops");
    serve();
    await open();
    await pick("eng");
    await userEvent.click(button("Move selected"));
    expect(question("1 domain")).toBeVisible();
    await userEvent.click(box("ops"));
    expect(question("1 domain")).toBeNull();
    expect(question("2 domains")).toBeNull();
    // Also when it is as before again.
    await userEvent.click(box("ops"));
    expect(question("1 domain")).toBeNull();
  });

  it("closes when the list names another old server, and keeps the reader on the page", async () => {
    const eng = put("eng");
    serve();
    await open();
    await pick("eng");
    await userEvent.click(button("Move selected"));
    eng.home = OLDER;
    look();
    await waitFor(() => {
      expect(row("eng")).toHaveTextContent("older.example.com");
    });
    expect(question("1 domain")).toBeNull();
    expect(progress()).toHaveFocus();
    expect(of("POST")).toEqual([]);
  });

  it("a second press of Move selected leads back to the open question", async () => {
    put("eng");
    serve();
    await open();
    await pick("eng");
    await userEvent.click(button("Move selected"));
    const heading = screen.getByRole("heading", {
      name: "Move the evolve home of 1 domain to this server?",
    });
    const scrolled = vi.fn();
    heading.scrollIntoView = scrolled;
    await userEvent.click(button("Move selected"));
    expect(heading).toHaveFocus();
    expect(scrolled).toHaveBeenCalledTimes(1);
  });

  it("keeps the reader on the page when the last domain leaves the list", async () => {
    const eng = put("eng");
    serve();
    await open();
    await pick("eng");
    await userEvent.click(button("Move selected"));
    eng.home = null;
    look();
    const empty = await screen.findByText(/^There is nothing to move/);
    expect(question("1 domain")).toBeNull();
    expect(empty).toHaveFocus();
  });

  it("there is no Check selected and no field to type in", async () => {
    put("eng");
    serve();
    await open();
    await evolveList();
    expect(button("Move selected")).toHaveAttribute("aria-disabled", "true");
    expect(button("Move selected")).toHaveAccessibleDescription(
      "Select a domain first.",
    );
    await userEvent.click(button("Move selected"));
    expect(screen.queryByRole("button", { name: "Move" })).toBeNull();
    await pick("eng");
    expect(button("Move selected")).toHaveAccessibleDescription("");
    await userEvent.click(button("Move selected"));
    expect(button("Move")).toBeVisible();
    expect(screen.queryByRole("button", { name: "Check selected" })).toBeNull();
    expect(
      within(question("1 domain") as HTMLElement).queryByRole("textbox"),
    ).toBeNull();
  });
});

describe("the moves", () => {
  it("moves go one after another with the home of the list, and a refused one does not stop the next", async () => {
    const answer = later();
    put("a").start = () => answer.promise;
    put("b", OLDER);
    serve();
    await open();
    await userEvent.click(
      await screen.findByRole("checkbox", { name: "Select all" }),
    );
    await userEvent.click(button("Move selected"));
    await userEvent.click(button("Move"));
    expect(progress()).toHaveFocus();
    await waitFor(() => {
      expect(of("POST")).toEqual(["POST a"]);
    });
    expect(progress()).toHaveTextContent("Sending start 1 of 2: a.");
    expect(row("b")).toHaveTextContent("Waiting for its start");
    await act(async () => {
      answer.resolve(
        Promise.reject(new ApiProblem(409, "conflict", "it was renamed")),
      );
      await Promise.resolve();
    });
    await waitFor(() => {
      expect(bodies()).toEqual([
        ["a", { home: OLD }],
        ["b", { home: OLDER }],
      ]);
    });
    expect(within(row("a")).getByRole("alert")).toHaveTextContent(
      "it was renamed",
    );
    await waitFor(() => {
      expect(row("b")).toHaveTextContent("Changing the home");
    });
    expect(progress()).toHaveTextContent(/Every start has its answer/);
  });

  it("does not send one whose evolve home moved meanwhile", async () => {
    const eng = put("eng");
    serve();
    await open();
    await pick("eng");
    await userEvent.click(button("Move selected"));
    eng.home = null;
    await userEvent.click(button("Move"));
    await waitFor(() => {
      expect(row("eng")).toHaveTextContent("Not started");
    });
    await unfold("eng");
    expect(row("eng")).toHaveTextContent(
      "No other server is the evolve home of this domain now. Nothing was started.",
    );
    expect(of("POST")).toEqual([]);
  });

  it("Done tells to point the runner here and stays after the domain left the list", async () => {
    const eng = put("eng");
    put("ops");
    serve();
    await open();
    await moveThem("eng");
    await waitFor(() => {
      expect(row("eng")).toHaveTextContent("Changing the home");
    });
    eng.status = { ...NONE, step: "done" };
    eng.home = null;
    look();
    await waitFor(() => {
      expect(row("eng")).toHaveTextContent("Point your evolve runner here.");
    });
    const asked = of("GET /").length;
    look();
    await waitFor(() => {
      expect(of("GET /").length).toBeGreaterThan(asked);
    });
    expect(within(row("eng")).getByRole("status")).toHaveTextContent("Done");
    expect(row("eng")).toHaveTextContent("Point your evolve runner");
    expect(row("eng")).not.toHaveTextContent("restored");
    expect(screen.queryByRole("checkbox", { name: "eng" })).toBeNull();
  });

  it("Cancel closes a waiting move and offers it again", async () => {
    put("eng", OLD, WAITING);
    serve();
    await open();
    await evolveList();
    expect(
      within(row("eng")).getByRole("link", { name: "Pull request #7" }),
    ).toHaveAttribute("href", "https://github.com/acme/kb/pull/7");
    expect(screen.queryByRole("checkbox", { name: "eng" })).toBeNull();
    await unfold("eng");
    const step = screen.getByRole("group", {
      name: "Move of the evolve home of eng",
    });
    expect(step).toHaveTextContent("Evolve runs here after the merge.");
    await userEvent.click(within(step).getByRole("button", { name: "Cancel" }));
    expect(of("DELETE")).toEqual(["DELETE eng"]);
    await waitFor(() => {
      expect(step).toHaveTextContent(
        "The last move ended. This server did not become the evolve home.",
      );
    });
    expect(step).toHaveFocus();
    expect(await screen.findByRole("checkbox", { name: "eng" })).toBeVisible();
  });
});

describe("what cannot be moved", () => {
  it("a refused domain has a shut checkbox with its reason", async () => {
    const refusal = "'eng' has open sync conflicts; resolve them first";
    put("eng", OLD, { refusal });
    serve();
    await open();
    await evolveList();
    expect(box("eng")).toHaveAttribute("aria-disabled", "true");
    expect(box("eng")).toHaveAccessibleDescription(
      expect.stringContaining(refusal) as string,
    );
    await userEvent.click(box("eng"));
    expect(box("eng")).not.toBeChecked();
  });

  it("a read-only server shows both lists and no buttons", async () => {
    reflections = ["notes"];
    put("eng");
    put("ops", OLD, WAITING);
    serve({ read_only: true });
    renderApp(PAGE);
    await screen.findByRole("listitem", { name: "notes" });
    expect(screen.queryByRole("button", { name: "Check selected" })).toBeNull();
    await userEvent.click(choice(ONLY_EVOLVE));
    await evolveList();
    expect(box("eng")).toHaveAttribute("aria-disabled", "true");
    expect(box("eng")).toHaveAccessibleDescription(/read only/);
    expect(screen.queryByRole("button", { name: "Move selected" })).toBeNull();
    expect(screen.queryByRole("checkbox", { name: "Select all" })).toBeNull();
    await unfold("ops");
    expect(screen.queryByRole("button", { name: "Cancel" })).toBeNull();
  });

  it("an unreadable record is said", async () => {
    put("eng", OLD, { step: null, last_error: "the record is broken" });
    serve();
    await open();
    await evolveList();
    expect(row("eng")).toHaveTextContent("Not known");
    await unfold("eng");
    expect(row("eng")).toHaveTextContent(
      "The server cannot read how the last move ended.",
    );
    expect(row("eng")).toHaveTextContent("Reason: the record is broken");
  });

  it("says that nothing is there to move", async () => {
    serve();
    await open();
    expect(
      await screen.findByText(
        "There is nothing to move: no domain has its evolve home on another server.",
      ),
    ).toBeVisible();
    expect(screen.getByText(PICKS_ONE)).toBeVisible();
    expect(screen.queryByRole("button", { name: "Move selected" })).toBeNull();
  });
});

/** Every read fails from here on, and the window comes back to ask again. */
function failAndLookAgain(): void {
  apiMock.mockImplementation(() =>
    Promise.reject(new ApiProblem(500, "internal", "the read failed")),
  );
  focusManager.setFocused(false);
  focusManager.setFocused(true);
}

describe("a list that was empty and then could not be read", () => {
  it("claims nothing to move", async () => {
    serve();
    await open();
    await screen.findByText(/^There is nothing to move/);
    failAndLookAgain();
    expect(
      await screen.findByRole("alert", {}, { timeout: 4000 }),
    ).toBeInTheDocument();
    // Each request of the page fails for itself, so the first error can show
    // a moment before this one's text goes.
    await waitFor(
      () => {
        expect(screen.queryByText(/^There is nothing to move/)).toBeNull();
      },
      { timeout: 4000 },
    );
    focusManager.setFocused(undefined);
  }, 15000);
});
