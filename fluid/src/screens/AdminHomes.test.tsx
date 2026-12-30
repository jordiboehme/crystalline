/**
 * Administration > Move homes here, the choice "Reflections": one request on
 * opening, checks and starts one after another, one typed address per old
 * server, and rows that stay when their domain leaves the server's list.
 *
 * The server here keeps one takeover per domain, so a start, a cancel and a
 * finished restore change the list the way the real one does.
 */

import { onlineManager } from "@tanstack/react-query";
import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { focusManager } from "@tanstack/react-query";
import { MemoryRouter, useLocation } from "react-router";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import App from "../App";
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

const PAGE = "/admin/homes";
const LIST = "/reflection/takeovers";
const OLD = "https://old.example.com";
const OLDER = "https://older.example.com";
const THIRD = "https://third.example.com";

type Json = Record<string, unknown>;

const NONE: Json = {
  step: "none",
  mode: "take_over",
  refusal: null,
  number: null,
  url: null,
  old_home: null,
  files: 0,
  set_aside: null,
  finished_at: null,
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
const DONE: Json = {
  step: "done",
  mode: "restore",
  files: 48,
  finished_at: "2026-12-21T14:30:00Z",
};

interface Held {
  home: string;
  status: Json;
  preview: () => unknown;
  start: () => unknown;
  /** In place of the usual answers to Cancel and to a choice. */
  cancel?: () => unknown;
  resolve?: () => unknown;
}

/** What the server holds, by domain. */
let held: Record<string, Held>;

/** A domain with `home` as its old server. A test changes it as it goes. */
function put(domain: string, home = OLD, status: Json = {}): Held {
  const one: Held = {
    home,
    status: { ...NONE, ...status },
    preview: () => previewOf({ home: one.home }),
    start: () => {
      one.status = { ...NONE, step: "changing_home", can_cancel: true };
      return one.status;
    },
  };
  held[domain] = one;
  return one;
}

function previewOf(overrides: Json = {}): Json {
  return {
    ...NONE,
    files: 48,
    home: OLD,
    new_home: "https://new.example.com",
    evolve_moves: true,
    evolve_home: OLD,
    backup_at: "2026-12-21T14:02:00Z",
    only_here: ["draft-plan.md"],
    differs: [],
    too_large: [],
    direct: false,
    ...overrides,
  };
}

/** The rows: every domain whose home is not here yet. */
function listed(): Json[] {
  return Object.entries(held)
    .filter(([, { status }]) => status.mode !== "restore")
    .map(([domain, { home, status }]) => ({ domain, home, ...status }));
}

const takeover: Answer = (path, init) => {
  const domain = decodeURIComponent(path.split("/")[2] ?? "");
  const one = held[domain];
  if (one === undefined) {
    throw new ApiProblem(404, "not found", `no domain ${domain}`);
  }
  if (path.endsWith("?preview=true")) {
    return one.preview();
  }
  if (path.endsWith("/resolve")) {
    if (one.resolve !== undefined) {
      return one.resolve();
    }
    one.status = { ...one.status, step: "done" };
    return one.status;
  }
  switch (init?.method) {
    case "POST":
      return one.start();
    case "DELETE":
      if (one.cancel !== undefined) {
        return one.cancel();
      }
      one.status = { ...NONE, step: "declined" };
      return one.status;
    default:
      return one.status;
  }
};

function serve({
  role = "admin",
  me = {},
  list = () => ({ domains: listed() }),
}: { role?: Role; me?: Partial<MeResponse>; list?: Answer } = {}) {
  const others = answersFor({
    "/auth/me": () => meResponse({ user: userFixture({ role }), ...me }),
    "/domains": domainsResponse,
    "/activity": () => ({ timeframe: "7d", count: 0, engrams: [] }),
    [LIST]: list,
  });
  const perDomain = answersFor(
    Object.fromEntries(
      Object.keys(held).flatMap((domain) => {
        const path = `/domains/${encodeURIComponent(domain)}/reflection/takeover`;
        return [
          [path, takeover],
          [`${path}/resolve`, takeover],
        ];
      }),
    ),
  );
  apiMock.mockImplementation((path, init) =>
    path.includes("/reflection/takeover") && path.startsWith("/domains/")
      ? perDomain(path, init)
      : others(path, init),
  );
}

/** What the page sent about takeovers, in order, as "METHOD what". */
function sent(): string[] {
  return apiMock.mock.calls
    .filter(([path]) => path.includes("/reflection/takeover"))
    .map(([path, init]) => {
      const what = path.endsWith("?preview=true")
        ? "PREVIEW"
        : (init?.method ?? "GET");
      return `${what} ${path === LIST ? "list" : (path.split("/")[2] ?? "")}`;
    });
}
const of = (what: string) => sent().filter((one) => one.startsWith(what));

/** What the starts sent as confirmed, by domain. */
function bodies(): Record<string, unknown> {
  return Object.fromEntries(
    apiMock.mock.calls
      .filter(([, init]) => init?.method === "POST")
      .map(([path, init]) => [
        decodeURIComponent(path.split("/")[2] ?? ""),
        JSON.parse(init?.body as string) as unknown,
      ]),
  );
}

/** Read the list again, as a return to the tab does. */
async function refreshed() {
  const before = of("GET list").length;
  act(() => {
    window.dispatchEvent(new Event("visibilitychange"));
  });
  await waitFor(() => {
    expect(of("GET list").length).toBeGreaterThan(before);
  });
}

/** A promise a test settles when it wants to. */
function later(): {
  promise: Promise<unknown>;
  resolve: (value: unknown) => void;
  reject: (error: Error) => void;
} {
  let resolve: (value: unknown) => void = () => {};
  let reject: (error: Error) => void = () => {};
  const promise = new Promise((yes, no) => {
    resolve = yes;
    reject = no;
  });
  return { promise, resolve, reject };
}

async function settle(act_: () => void) {
  await act(async () => {
    act_();
    await Promise.resolve();
  });
}

async function list(): Promise<HTMLElement> {
  return screen.findByRole("list", {
    name: "Domains with their home on another server",
  });
}
function row(domain: string): HTMLElement {
  return screen.getByRole("listitem", { name: domain });
}
const box = (domain: string) => screen.getByRole("checkbox", { name: domain });
const details = (domain: string) =>
  within(row(domain)).getByRole("button", { name: `Details of ${domain}` });
/** Open the details of a row, as a reader does. */
async function unfold(domain: string) {
  expect(details(domain)).toHaveAttribute("aria-expanded", "false");
  await userEvent.click(details(domain));
}
const button = (name: string | RegExp) => screen.getByRole("button", { name });
const progress = () => screen.getByTestId("takeover-progress");

async function pick(...domains: string[]) {
  await list();
  for (const domain of domains) {
    await userEvent.click(box(domain));
  }
}
async function checked(...domains: string[]) {
  await pick(...domains);
  await userEvent.click(button("Check selected"));
  await waitFor(() => {
    expect(progress()).toHaveTextContent(/^(?!.*not checked).*\d selected: /);
  });
}
async function confirm(home = OLD) {
  const form = screen.getByRole("form", { name: `Old server ${home}` });
  await userEvent.type(within(form).getByRole("textbox"), home);
  await userEvent.click(
    within(form).getByRole("button", { name: /^Take over/ }),
  );
}

beforeEach(() => {
  apiMock.mockReset();
  localStorage.clear();
  held = {};
});
afterEach(() => {
  vi.useRealTimers();
});

describe("opening the page", () => {
  it("is not there for a non-admin, and asks nothing", async () => {
    put("eng");
    serve({ role: "editor" });
    renderApp(PAGE);
    expect(
      await screen.findByText(/nothing is filed at this address/i),
    ).toBeInTheDocument();
    expect(sent()).toEqual([]);
  });

  it("the old address leads to the page with its query", async () => {
    serve();
    let at = "";
    function Where() {
      const { pathname, search, hash } = useLocation();
      at = pathname + search + hash;
      return null;
    }
    render(
      <MemoryRouter initialEntries={["/admin/reflections?keep=1#here"]}>
        <App />
        <Where />
      </MemoryRouter>,
    );
    expect(
      await screen.findByRole("heading", { level: 1, name: "Move homes here" }),
    ).toBeVisible();
    expect(at).toBe("/admin/homes?keep=1#here");
  });

  it("sends one request, also with a takeover that runs", async () => {
    put("eng");
    put("ops", OLD, WAITING);
    serve();
    renderApp(PAGE);
    expect(
      await screen.findByRole("heading", {
        level: 1,
        name: "Move homes here",
      }),
    ).toBeVisible();
    await list();
    expect(row("eng")).toHaveTextContent("old.example.com");
    expect(within(row("ops")).getByRole("status")).toHaveTextContent(
      "Waiting for the merge",
    );
    expect(screen.queryByRole("checkbox", { name: "ops" })).toBeNull();
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 50));
    });
    expect(sent()).toEqual(["GET list"]);
  });

  it("follows one that ran already, cancels it, and offers it again", async () => {
    put("ops", OLD, WAITING);
    serve();
    renderApp(PAGE);
    await list();
    await unfold("ops");
    await userEvent.click(
      within(row("ops")).getByRole("button", { name: "Cancel" }),
    );
    expect(of("DELETE")).toEqual(["DELETE ops"]);
    const step = screen.getByRole("group", {
      name: "Reflection takeover of ops",
    });
    await waitFor(() => {
      expect(step).toHaveTextContent("Nothing was replaced");
    });
    expect(step).toHaveFocus();
    expect(await screen.findByRole("checkbox", { name: "ops" })).toBeVisible();
  });

  it("shuts the checkbox of a refused domain and ties the reason to it", async () => {
    const refusal = "'eng' has open sync conflicts; resolve them first";
    put("eng", OLD, { refusal });
    put("ops");
    serve();
    renderApp(PAGE);
    await list();
    expect(box("eng")).toHaveAttribute("aria-disabled", "true");
    expect(box("eng")).toHaveAccessibleDescription(
      expect.stringContaining(refusal) as string,
    );
    expect(within(row("eng")).getByText(refusal)).toBeVisible();
    await userEvent.click(box("eng"));
    expect(box("eng")).not.toBeChecked();
    expect(button("Check selected")).toHaveAttribute("aria-disabled", "true");
  });

  it("shows why a record cannot be read, without a checkbox", async () => {
    put("eng", OLD, { step: null, last_error: "the record is broken" });
    serve();
    renderApp(PAGE);
    await list();
    expect(row("eng")).toHaveTextContent("Not known");
    expect(row("eng")).toHaveTextContent("the record is broken");
    await unfold("eng");
    expect(row("eng")).toHaveTextContent("Reason: the record is broken");
    expect(screen.queryByRole("checkbox", { name: "eng" })).toBeNull();
  });

  it("says why the list is empty and where to restore", async () => {
    serve();
    renderApp(PAGE);
    expect(
      await screen.findByText(/has its home on another server/),
    ).toHaveTextContent(/settings of the domain/);
    expect(screen.queryByRole("button", { name: "Check selected" })).toBeNull();
  });

  it("shows the server's sentence when the list fails", async () => {
    serve({
      list: () => {
        throw new ApiProblem(409, "conflict", "the disk is not mounted");
      },
    });
    renderApp(PAGE);
    expect(await screen.findByText("the disk is not mounted")).toBeVisible();
    expect(screen.queryByText(/has its home on another server/)).toBeNull();
  });

  it("offers nothing on a read-only instance", async () => {
    put("eng");
    serve({ me: { read_only: true } });
    renderApp(PAGE);
    await list();
    expect(box("eng")).toHaveAccessibleDescription(/read only/);
    expect(box("eng")).toHaveAttribute("aria-disabled", "true");
  });
});

describe("the checks", () => {
  it("load one preview after another, and not again on focus", async () => {
    const first = later();
    put("a").preview = () => first.promise;
    put("b");
    serve();
    renderApp(PAGE);
    await pick("a", "b");
    expect(of("PREVIEW")).toEqual([]);
    await userEvent.click(button("Check selected"));
    expect(progress()).toHaveTextContent("Checking the backup 1 of 2: a.");
    expect(row("b")).toHaveTextContent("Waiting for its check");
    expect(of("PREVIEW")).toEqual(["PREVIEW a"]);
    expect(screen.queryByRole("form")).toBeNull();

    await settle(() => {
      first.resolve(previewOf());
    });
    await waitFor(() => {
      expect(of("PREVIEW")).toEqual(["PREVIEW a", "PREVIEW b"]);
    });
    expect(await screen.findByRole("form")).toBeVisible();
    expect(row("a")).toHaveTextContent("48 files, 1 set aside");
    await unfold("a");
    expect(
      within(row("a")).getByRole("list", { name: "Not in the backup" }),
    ).toHaveTextContent("draft-plan.md");
    act(() => {
      window.dispatchEvent(new Event("visibilitychange"));
    });
    await waitFor(() => {
      expect(of("GET list").length).toBeGreaterThan(1);
    });
    expect(of("PREVIEW")).toHaveLength(2);
    expect(of("POST")).toEqual([]);
  });

  it("are needed again for a changed selection, only where they are missing", async () => {
    put("a");
    put("b");
    serve();
    renderApp(PAGE);
    await checked("a");
    expect(button("Take over 1 domain")).toBeVisible();
    await userEvent.click(box("b"));
    expect(screen.queryByRole("form")).toBeNull();
    await userEvent.click(button("Check selected"));
    expect(await screen.findByRole("form")).toBeVisible();
    expect(of("PREVIEW")).toEqual(["PREVIEW a", "PREVIEW b"]);
    expect(button("Take over 2 domains")).toBeVisible();

    await userEvent.click(box("a"));
    expect(button("Take over 1 domain")).toBeVisible();
    await userEvent.click(box("a"));
    expect(screen.queryByRole("form")).toBeNull();
  });

  it("stop after the one that runs when the page is left", async () => {
    const first = later();
    put("a").preview = () => first.promise;
    put("b");
    serve();
    const view = renderApp(PAGE);
    await pick("a", "b");
    await userEvent.click(button("Check selected"));
    view.unmount();
    await settle(() => {
      first.resolve(previewOf());
    });
    expect(of("PREVIEW")).toEqual(["PREVIEW a"]);
  });

  it("keep a domain out whose check failed, and check it again", async () => {
    put("a");
    const b = put("b");
    b.preview = () => {
      throw new ApiProblem(500, "internal error", "GitHub did not answer");
    };
    put("c");
    serve();
    renderApp(PAGE);
    await checked("a", "b", "c");
    expect(of("PREVIEW")).toHaveLength(3);
    expect(row("b")).toHaveTextContent("GitHub did not answer");
    expect(row("b")).toHaveTextContent("Left out");
    expect(button("Take over 2 domains")).toBeVisible();

    b.preview = () => previewOf();
    await userEvent.click(button("Check selected"));
    expect(
      await screen.findByRole("button", { name: "Take over 3 domains" }),
    ).toBeVisible();
    expect(of("PREVIEW").at(-1)).toBe("PREVIEW b");
    expect(of("PREVIEW")).toHaveLength(4);
  });

  it("leave out a domain whose home moved here, or nowhere", async () => {
    put("a").preview = () => previewOf({ mode: "restore" });
    put("b").preview = () => previewOf({ home: null });
    serve();
    renderApp(PAGE);
    await checked("a", "b");
    expect(row("a")).toHaveTextContent(/home is this server/);
    await unfold("a");
    expect(row("a")).toHaveTextContent(
      /home of this Reflection is this server/,
    );
    expect(
      within(row("a")).getByRole("link", { name: "settings of a" }),
    ).toHaveAttribute("href", "/d/a/settings#danger-zone");
    expect(row("b")).toHaveTextContent(/names no home/);
    expect(screen.queryByRole("form")).toBeNull();
    expect(progress()).toHaveTextContent("2 selected: 2 left out");
  });
});

describe("a home that moves after the check", () => {
  it("makes the check worthless once the list says so", async () => {
    const a = put("a");
    put("b");
    serve();
    renderApp(PAGE);
    await checked("a", "b");
    a.home = THIRD;
    await refreshed();
    await waitFor(() => {
      expect(row("a")).toHaveTextContent("third.example.com");
    });
    expect(row("a")).toHaveTextContent("The home changed after the check.");
    await unfold("a");
    expect(row("a")).toHaveTextContent(/home of this Reflection changed/);
    expect(button("Take over 1 domain")).toBeVisible();
    await userEvent.click(button("Check selected"));
    const form = await screen.findByRole("form", {
      name: `Old server ${THIRD}`,
    });
    expect(form).toHaveTextContent("1 domain: a");
    expect(of("PREVIEW")).toEqual(["PREVIEW a", "PREVIEW b", "PREVIEW a"]);
  });

  it("is refused by the server, and needs a new check", async () => {
    const a = put("a");
    const sentence = `MANIFEST.md on GitHub names ${THIRD}`;
    a.start = () => {
      throw new ApiProblem(409, "conflict", sentence);
    };
    serve();
    renderApp(PAGE);
    await checked("a");
    a.preview = () => previewOf({ home: THIRD });
    await confirm();
    expect(await within(row("a")).findByRole("alert")).toHaveTextContent(
      sentence,
    );
    await userEvent.click(await screen.findByRole("checkbox", { name: "a" }));
    expect(screen.queryByRole("form")).toBeNull();
    await userEvent.click(button("Check selected"));
    expect(
      await screen.findByRole("form", { name: `Old server ${THIRD}` }),
    ).toBeVisible();
    // The list still names the old one; the row goes with the check.
    expect(row("a")).toHaveTextContent("third.example.com");
    a.start = () => a.status;
    await confirm(THIRD);
    await waitFor(() => {
      expect(bodies()).toEqual({ a: { mode: "take_over", home: THIRD } });
    });
  });
});

describe("the confirmation", () => {
  it("needs the address of the old server, spaces and a last slash aside", async () => {
    put("a");
    serve();
    renderApp(PAGE);
    await checked("a");
    const field = screen.getByLabelText(`Type ${OLD} to confirm`);
    const take = button("Take over 1 domain");
    expect(take).toHaveAttribute("aria-disabled", "true");
    await userEvent.click(take);
    await userEvent.type(field, "https://other.example.com{Enter}");
    expect(of("POST")).toEqual([]);
    await userEvent.clear(field);
    await userEvent.type(field, ` ${OLD}/ `);
    expect(take).toHaveAttribute("aria-disabled", "false");
    await userEvent.keyboard("{Enter}");
    await waitFor(() => {
      expect(of("POST")).toEqual(["POST a"]);
    });
    expect(progress()).toHaveFocus();
  });

  it("asks once per old server, and starts only its own domains", async () => {
    put("a");
    put("b", OLDER);
    // The list is behind GitHub here: the preview names the newer home.
    put("c").preview = () => previewOf({ home: OLDER });
    serve();
    renderApp(PAGE);
    await checked("a", "b", "c");
    const older = screen.getByRole("form", { name: `Old server ${OLDER}` });
    expect(older).toHaveTextContent("b, c");
    await confirm(OLDER);
    await waitFor(() => {
      expect(of("POST")).toEqual(["POST b", "POST c"]);
    });
    expect(row("c")).toHaveTextContent("older.example.com");
    expect(box("a")).toBeChecked();
    await confirm(OLD);
    await waitFor(() => {
      expect(of("POST")).toEqual(["POST b", "POST c", "POST a"]);
    });
  });

  it("sends with each start what its own preview said", async () => {
    put("a", `${OLD}/`);
    put("b");
    serve();
    renderApp(PAGE);
    await checked("a", "b");
    await confirm(`${OLD}/`);
    await waitFor(() => {
      expect(bodies()).toEqual({
        a: { mode: "take_over", home: `${OLD}/` },
        b: { mode: "take_over", home: OLD },
      });
    });
  });

  it("takes a domain with an accent, or with the name of an object's field", async () => {
    put("caf\u00e9");
    put("constructor");
    serve();
    renderApp(PAGE);
    await list();
    await userEvent.click(screen.getByRole("checkbox", { name: "Select all" }));
    await userEvent.click(button("Check selected"));
    await screen.findByRole("form");
    await confirm();
    await waitFor(() => {
      expect(of("POST")).toEqual(["POST caf%C3%A9", "POST constructor"]);
    });
    await waitFor(() => {
      expect(row("caf\u00e9")).toHaveTextContent("Changing the home");
    });
    expect(row("constructor")).toHaveTextContent("old.example.com");
  });
});

describe("the starts", () => {
  it("lock the choice of what to move until the last one has its answer", async () => {
    const first = later();
    const second = later();
    put("a").start = () => first.promise;
    put("b").start = () => second.promise;
    serve();
    renderApp(PAGE);
    await checked("a", "b");
    const locked = () =>
      screen
        .getAllByRole("radio")
        .map((radio) => radio.getAttribute("aria-disabled"));
    expect(locked()).toEqual([null, null]);
    await confirm();
    await waitFor(() => {
      expect(of("POST")).toEqual(["POST a"]);
    });
    expect(locked()).toEqual(["true", "true"]);

    const started = { ...NONE, step: "changing_home" };
    await settle(() => {
      first.resolve(started);
    });
    await waitFor(() => {
      expect(of("POST")).toEqual(["POST a", "POST b"]);
    });
    expect(locked()).toEqual(["true", "true"]);
    await userEvent.click(screen.getByRole("radio", { name: /^Only the/ }));
    expect(screen.getByRole("radio", { name: /^Reflections/ })).toBeChecked();

    await settle(() => {
      second.resolve(started);
    });
    await waitFor(() => {
      expect(locked()).toEqual([null, null]);
    });
  });

  it("go one after another, each after its own status, and say what leaving does", async () => {
    const a = put("a");
    const answer = later();
    a.start = () => answer.promise;
    put("b");
    serve();
    renderApp(PAGE);
    await checked("a", "b");
    await confirm();
    await waitFor(() => {
      expect(of("POST")).toEqual(["POST a"]);
    });
    const all = sent();
    expect(all.indexOf("GET a")).toBeGreaterThan(-1);
    expect(all.indexOf("GET a")).toBeLessThan(all.indexOf("POST a"));
    expect(of("GET b")).toEqual([]);
    expect(progress()).toHaveTextContent("Sending start 1 of 2: a.");
    expect(row("b")).toHaveTextContent("Waiting for its start");
    expect(
      screen.getByText(/If you leave it, the rest is not started/),
    ).toBeVisible();
    const leaving = new Event("beforeunload", { cancelable: true });
    window.dispatchEvent(leaving);
    expect(leaving.defaultPrevented).toBe(true);

    a.status = { ...NONE, step: "changing_home" };
    await settle(() => {
      answer.resolve(a.status);
    });
    await waitFor(() => {
      expect(of("POST")).toEqual(["POST a", "POST b"]);
    });
    await waitFor(() => {
      expect(screen.queryByText(/If you leave it/)).toBeNull();
    });
    expect(progress()).toHaveTextContent(/Every start has its answer/);
    const after = new Event("beforeunload", { cancelable: true });
    window.dispatchEvent(after);
    expect(after.defaultPrevented).toBe(false);
  });

  it("go on after one that is refused, which shows why and can be chosen again", async () => {
    put("a");
    const b = put("b");
    b.start = () => {
      throw new ApiProblem(409, "conflict", "the branch is archived");
    };
    put("c");
    serve();
    renderApp(PAGE);
    await checked("a", "b", "c");
    await confirm();
    await waitFor(() => {
      expect(of("POST")).toEqual(["POST a", "POST b", "POST c"]);
    });
    expect(within(row("b")).getByRole("alert")).toHaveTextContent(
      "the branch is archived",
    );
    const again = await screen.findByRole("checkbox", { name: "b" });
    expect(again).toHaveAccessibleDescription(/the branch is archived/);
    expect(screen.queryByRole("checkbox", { name: "a" })).toBeNull();

    await userEvent.click(again);
    expect(within(row("b")).queryByRole("alert")).toBeNull();
    b.start = () => {
      b.status = { ...NONE, ...WAITING };
      return b.status;
    };
    await userEvent.click(button("Check selected"));
    await screen.findByRole("form");
    expect(of("PREVIEW")).toHaveLength(4);
    await confirm();
    await waitFor(() => {
      expect(row("b")).toHaveTextContent("Waiting for the merge");
    });
  });

  it("have the last word although a domain that was left out is still selected", async () => {
    put("a");
    put("b").preview = () => {
      throw new ApiProblem(409, "conflict", "no backup");
    };
    serve();
    renderApp(PAGE);
    await checked("a", "b");
    await confirm();
    await waitFor(() => {
      expect(progress()).toHaveTextContent(/Every start has its answer/);
    });
    await userEvent.click(button("Check selected"));
    await waitFor(() => {
      expect(progress()).toHaveTextContent(/^1 selected: 1 left out/);
    });
  });

  it("go on after an answer that was lost, which is looked for", async () => {
    const a = put("a");
    a.start = () => {
      throw new ApiProblem(0, "network error", "Could not reach the server.");
    };
    put("b");
    serve();
    renderApp(PAGE);
    await checked("a", "b");
    await confirm();
    await waitFor(() => {
      expect(of("POST")).toEqual(["POST a", "POST b"]);
    });
    expect(row("a")).toHaveTextContent("This page keeps looking");
    // Nobody knows whether it started, so it is not offered again.
    expect(screen.queryByRole("checkbox", { name: "a" })).toBeNull();
  });

  it("leave out one whose status cannot be read or whose home is here by now", async () => {
    const a = put("a");
    const b = put("b");
    put("c");
    serve();
    renderApp(PAGE);
    await checked("a", "b", "c");
    Object.defineProperty(a, "status", {
      configurable: true,
      get: () => {
        throw new ApiProblem(409, "conflict", "the folder is missing");
      },
    });
    b.status = { ...NONE, mode: "restore" };
    serve({
      list: () => ({
        domains: ["a", "b", "c"].map((domain) => ({
          ...NONE,
          domain,
          home: OLD,
        })),
      }),
    });
    await confirm();
    await waitFor(() => {
      expect(of("POST")).toEqual(["POST c"]);
    });
    expect(row("a")).toHaveTextContent("Not started");
    expect(row("b")).toHaveTextContent("Not started");
    await unfold("a");
    await unfold("b");
    expect(row("a")).toHaveTextContent("Nothing was started");
    expect(row("a")).toHaveTextContent("the folder is missing");
    expect(row("b")).toHaveTextContent("Nothing was started");
    expect(row("b")).toHaveTextContent(
      /home of this Reflection is this server/,
    );
  });

  it("read the status anew each time, and send nothing without one", async () => {
    const a = put("a");
    a.start = () => {
      throw new ApiProblem(409, "conflict", "not now");
    };
    serve();
    renderApp(PAGE);
    await checked("a");
    await confirm();
    expect(await within(row("a")).findByRole("alert")).toHaveTextContent(
      "not now",
    );
    await userEvent.click(await screen.findByRole("checkbox", { name: "a" }));
    await userEvent.click(button("Check selected"));
    await screen.findByRole("form");
    // The page has an older status, and this read fails.
    const rows = listed();
    Object.defineProperty(a, "status", {
      configurable: true,
      get: () => {
        throw new ApiProblem(409, "conflict", "the folder is missing");
      },
    });
    serve({ list: () => ({ domains: rows }) });
    await confirm();
    await waitFor(() => {
      expect(row("a")).toHaveTextContent("Not started");
    });
    await unfold("a");
    expect(row("a")).toHaveTextContent(/Nothing was started, because/);
    expect(row("a")).toHaveTextContent("the folder is missing");
    expect(of("POST")).toEqual(["POST a"]);
  });

  it("wait while another old server is confirmed, also for a domain that left the list", async () => {
    const a = put("a");
    const answer = later();
    a.start = () => answer.promise;
    const b = put("b");
    put("c", OLDER);
    serve();
    renderApp(PAGE);
    await checked("a", "b", "c");
    await confirm(OLD);
    await confirm(OLDER);
    expect(progress()).toHaveTextContent("Sending start 1 of 3: a.");
    // Somebody else took it over: it is in no list any more.
    b.status = { ...NONE, ...DONE };
    await refreshed();
    expect(row("b")).toHaveTextContent("Waiting for its start");
    expect(row("b")).toHaveTextContent("old.example.com");
    expect(row("c")).toHaveTextContent("Waiting for its start");
    await settle(() => {
      answer.resolve({ ...NONE, step: "changing_home" });
    });
    await waitFor(() => {
      expect(of("POST")).toEqual(["POST a", "POST c"]);
    });
    expect(row("b")).toHaveTextContent("Not started");
  });

  it("keep the row of one that was not sent and left the list", async () => {
    const a = put("a");
    put("b");
    serve();
    renderApp(PAGE);
    await checked("a");
    Object.defineProperty(a, "status", {
      configurable: true,
      get: () => {
        throw new ApiProblem(409, "conflict", "the folder is missing");
      },
    });
    serve({ list: () => ({ domains: [{ ...NONE, domain: "b", home: OLD }] }) });
    await confirm();
    await waitFor(() => {
      expect(row("a")).toHaveTextContent("Not started");
    });
    await refreshed();
    expect(row("a")).toHaveTextContent("old.example.com");
    await unfold("a");
    expect(row("a")).toHaveTextContent(OLD);
    expect(row("a")).toHaveTextContent(/Nothing was started, because/);
  });

  it("are not sent later when the page was left offline", async () => {
    put("a");
    serve();
    const view = renderApp(PAGE);
    await checked("a");
    try {
      act(() => {
        onlineManager.setOnline(false);
      });
      await confirm();
      expect(of("POST")).toEqual([]);
      view.unmount();
    } finally {
      act(() => {
        onlineManager.setOnline(true);
      });
    }
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 50));
    });
    expect(of("POST")).toEqual([]);
  });

  it("stop when the page is left", async () => {
    const a = put("a");
    const answer = later();
    a.start = () => answer.promise;
    put("b");
    serve();
    const view = renderApp(PAGE);
    await checked("a", "b");
    await confirm();
    await waitFor(() => {
      expect(of("POST")).toEqual(["POST a"]);
    });
    view.unmount();
    await settle(() => {
      answer.resolve({ ...NONE, step: "changing_home" });
    });
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 50));
    });
    expect(of("POST")).toEqual(["POST a"]);
    expect(of("GET b")).toEqual([]);
  });
});

describe("the rows afterwards", () => {
  it("stay when their domain is done and leaves the list", async () => {
    const a = put("a");
    put("b");
    serve();
    renderApp(PAGE);
    await checked("a");
    await confirm();
    await waitFor(() => {
      expect(row("a")).toHaveTextContent("Changing the home");
    });
    a.status = { ...NONE, ...DONE };
    act(() => {
      window.dispatchEvent(new Event("visibilitychange"));
    });
    await waitFor(() => {
      expect(row("a")).toHaveTextContent("48 files restored");
    });
    await waitFor(() => {
      expect(listed().map((one) => one.domain)).toEqual(["b"]);
    });
    await waitFor(() => {
      expect(of("GET list").length).toBeGreaterThan(2);
    });
    expect(row("a")).toHaveTextContent("48 files restored");
    expect(screen.queryByRole("checkbox", { name: "a" })).toBeNull();
    expect(box("b")).toBeVisible();
  });

  it("offer the two choices for a backup on hold", async () => {
    const a = put("a", OLD, { step: "restoring" });
    serve();
    renderApp(PAGE);
    await list();
    a.status = { ...NONE, step: "backup_held", mode: "restore" };
    act(() => {
      window.dispatchEvent(new Event("visibilitychange"));
    });
    const keep = await screen.findByRole(
      "button",
      {
        name: "Keep this server's copy",
      },
      { timeout: 4_000 },
    );
    await userEvent.click(keep);
    await userEvent.type(screen.getByLabelText("Type a to confirm"), "a");
    expect(of("POST")).toEqual([]);
    await userEvent.click(
      screen.getByRole("button", { name: "Confirm replacing the backup" }),
    );
    await waitFor(() => {
      expect(of("POST")).toEqual(["POST a"]);
    });
    await waitFor(() => {
      expect(row("a")).toHaveTextContent("Done");
    });
  });
});

describe("the details of a row", () => {
  it("are closed until they are asked for, and hold everything", async () => {
    put("a").preview = () =>
      previewOf({ too_large: [{ path: "demo.mp4", bytes: 12_582_912 }] });
    serve();
    renderApp(PAGE);
    await list();
    // Nothing more to say yet.
    expect(
      within(row("a")).queryByRole("button", { name: /^Details/ }),
    ).toBeNull();
    await checked("a");
    expect(row("a")).toHaveTextContent("48 files, 1 set aside, 1 too large");
    expect(row("a")).not.toHaveTextContent("draft-plan.md");
    details("a").focus();
    await userEvent.keyboard("{Enter}");
    expect(details("a")).toHaveAttribute("aria-expanded", "true");
    expect(details("a")).toHaveFocus();
    const open = row("a");
    expect(open).toHaveTextContent("draft-plan.md");
    expect(open).toHaveTextContent("demo.mp4 (12 MiB)");
    // The one address is the row's own, and the page's heading names the other.
    expect(within(open).getByText(OLD)).toBeVisible();
    expect(open).not.toHaveTextContent("Home now");
    expect(open).not.toHaveTextContent("New home");
    await userEvent.keyboard("{Enter}");
    expect(row("a")).not.toHaveTextContent("draft-plan.md");
  });

  it("open by themselves once for a decision, and stay closed after that", async () => {
    const a = put("a", OLD, { step: "restoring" });
    serve();
    renderApp(PAGE);
    await list();
    expect(details("a")).toHaveAttribute("aria-expanded", "false");
    a.status = { ...NONE, step: "backup_held", mode: "restore" };
    act(() => {
      window.dispatchEvent(new Event("visibilitychange"));
    });
    await screen.findByRole(
      "button",
      { name: "Restore again" },
      { timeout: 4_000 },
    );
    expect(details("a")).toHaveAttribute("aria-expanded", "true");
    await userEvent.click(details("a"));
    await refreshed();
    expect(details("a")).toHaveAttribute("aria-expanded", "false");
    expect(row("a")).toHaveTextContent("Choose which one to keep.");
  });

  it("open by themselves for a lost answer, which is told once", async () => {
    put("a").start = () => {
      throw new ApiProblem(0, "network error", "Could not reach the server.");
    };
    serve();
    renderApp(PAGE);
    await checked("a");
    await confirm();
    await waitFor(() => {
      expect(details("a")).toHaveAttribute("aria-expanded", "true");
    });
    expect(within(row("a")).getAllByRole("alert")).toHaveLength(1);
  });

  it("open again for a refused Cancel the reader closed them over", async () => {
    const answer = later();
    put("a", OLD, WAITING).cancel = () => answer.promise;
    serve();
    renderApp(PAGE);
    await list();
    await unfold("a");
    await userEvent.click(
      within(row("a")).getByRole("button", { name: "Cancel" }),
    );
    await userEvent.click(details("a"));
    expect(details("a")).toHaveAttribute("aria-expanded", "false");
    await settle(() => {
      answer.reject(new ApiProblem(409, "conflict", "it is merged already"));
    });
    expect(await within(row("a")).findByRole("alert")).toHaveTextContent(
      "it is merged already",
    );
    // Once: the reader can close it again.
    await userEvent.click(details("a"));
    await refreshed();
    expect(details("a")).toHaveAttribute("aria-expanded", "false");
  });

  it("open again for a refused choice the reader closed them over", async () => {
    const answer = later();
    const a = put("a", OLD, { step: "restoring" });
    a.resolve = () => answer.promise;
    serve();
    renderApp(PAGE);
    await list();
    a.status = { ...NONE, step: "backup_held", mode: "restore" };
    act(() => {
      window.dispatchEvent(new Event("visibilitychange"));
    });
    await userEvent.click(
      await screen.findByRole(
        "button",
        { name: "Restore again" },
        { timeout: 4_000 },
      ),
    );
    await userEvent.click(details("a"));
    await settle(() => {
      answer.reject(new ApiProblem(409, "conflict", "the branch is gone"));
    });
    expect(await within(row("a")).findByRole("alert")).toHaveTextContent(
      "the branch is gone",
    );
  }, 15_000);

  it("are not needed for the pull request", async () => {
    put("a", OLD, WAITING);
    serve();
    renderApp(PAGE);
    await list();
    expect(
      within(row("a")).getByRole("link", { name: "Pull request #7" }),
    ).toHaveAttribute("href", "https://github.com/acme/kb/pull/7");
    expect(
      within(row("a")).queryByRole("button", { name: "Cancel" }),
    ).toBeNull();
  });
});

describe("a text that is cut", () => {
  it("has the details with the whole of it, a short one does not repeat", async () => {
    const wide = vi
      .spyOn(Element.prototype, "scrollWidth", "get")
      .mockImplementation(function (this: Element) {
        return (this.textContent ?? "").length > 20 ? 500 : 0;
      });
    try {
      const long = "the-knowledge-of-a-whole-department";
      put(long);
      put("b");
      serve();
      renderApp(PAGE);
      await list();
      expect(
        within(row("b")).queryByRole("button", { name: /^Details/ }),
      ).toBeNull();
      expect(within(row(long)).getAllByText(long)).toHaveLength(1);
      await unfold(long);
      expect(within(row(long)).getAllByText(long)).toHaveLength(2);
      expect(row(long)).toHaveTextContent(`From ${OLD}`);
    } finally {
      wide.mockRestore();
    }
  });
});

describe("a name that is cut", () => {
  it("is still measured after the checkbox is gone", async () => {
    const watching = new Set<() => void>();
    const usual = globalThis.ResizeObserver;
    globalThis.ResizeObserver = class {
      measure: () => void;
      constructor(measure: ResizeObserverCallback) {
        this.measure = () => {
          measure([], this);
        };
      }
      observe() {
        watching.add(this.measure);
      }
      unobserve() {}
      disconnect() {
        watching.delete(this.measure);
      }
    };
    // As in a browser: what is not on the page has no width.
    const wide = vi
      .spyOn(Element.prototype, "scrollWidth", "get")
      .mockImplementation(function (this: Element) {
        return this.isConnected && (this.textContent ?? "").length > 20
          ? 500
          : 0;
      });
    try {
      const long = "the-knowledge-of-a-whole-department";
      const one = put(long);
      serve();
      renderApp(PAGE);
      await list();
      await unfold(long);
      expect(within(row(long)).getAllByText(long)).toHaveLength(2);
      one.status = { ...NONE, step: "changing_home" };
      await refreshed();
      await waitFor(() => {
        expect(screen.queryByRole("checkbox", { name: long })).toBeNull();
      });
      act(() => {
        for (const measure of watching) {
          measure();
        }
      });
      expect(within(row(long)).getAllByText(long)).toHaveLength(2);
    } finally {
      wide.mockRestore();
      globalThis.ResizeObserver = usual;
    }
  });
});

describe("a refusal behind a start that failed", () => {
  it("is still the reason of the shut checkbox", async () => {
    const a = put("a");
    a.start = () => {
      a.status = { ...NONE, refusal: "'a' has open sync conflicts" };
      throw new ApiProblem(409, "conflict", "the branch is archived");
    };
    serve();
    renderApp(PAGE);
    await checked("a");
    await confirm();
    await waitFor(() => {
      expect(row("a")).toHaveTextContent("the branch is archived");
    });
    await refreshed();
    await waitFor(() => {
      expect(box("a")).toHaveAttribute("aria-disabled", "true");
    });
    expect(box("a")).toHaveAccessibleDescription(/the branch is archived/);
    expect(box("a")).toHaveAccessibleDescription(/'a' has open sync conflicts/);
  });
});

describe("the line above the list", () => {
  it("leads to the question that is left after the starts", async () => {
    put("a");
    put("b", OLDER);
    serve();
    renderApp(PAGE);
    await checked("a", "b");
    await confirm();
    await waitFor(() => {
      expect(progress()).toHaveTextContent(
        /^1 selected: 1 ready\. Every start has its answer\. Confirm the takeover$/,
      );
    });
  });

  it("sums up the selection when nothing runs", async () => {
    put("a");
    put("b").preview = () => {
      throw new ApiProblem(409, "conflict", "no backup");
    };
    put("c");
    serve();
    renderApp(PAGE);
    await pick("a", "b");
    expect(progress()).toHaveTextContent("2 selected");
    await checked();
    expect(progress()).toHaveTextContent("2 selected: 1 ready, 1 left out");
    await userEvent.click(box("c"));
    expect(progress()).toHaveTextContent(
      "3 selected: 1 ready, 1 left out, 1 not checked",
    );
    expect(
      screen.queryByRole("link", { name: "Confirm the takeover" }),
    ).toBeNull();
  });
});

describe("the question at the end", () => {
  it("says for each old server what it covers", async () => {
    for (let i = 0; i < 9; i += 1) {
      put(`many-${String(i)}`);
    }
    put("one", OLDER).preview = () =>
      previewOf({
        home: OLDER,
        only_here: [],
        too_large: [{ path: "demo.mp4", bytes: 9 }],
      });
    serve();
    renderApp(PAGE);
    await list();
    await userEvent.click(screen.getByRole("checkbox", { name: "Select all" }));
    await userEvent.click(button("Check selected"));
    const many = await screen.findByRole("form", { name: `Old server ${OLD}` });
    const names = within(many).getByText(/many-8/);
    expect(names).not.toBeVisible();
    await userEvent.click(within(many).getByText("9 domains"));
    expect(names).toBeVisible();
    expect(many).toHaveTextContent("9 files are set aside, not deleted.");
    expect(many).not.toHaveTextContent("too large");
    const one = screen.getByRole("form", { name: `Old server ${OLDER}` });
    expect(one).toHaveTextContent("1 domain: one");
    expect(one).toHaveTextContent("1 file is too large and stays on GitHub.");
    expect(one).not.toHaveTextContent("set aside");
  });
});

describe("many domains", () => {
  it("are selected at once, without the ones that cannot be", async () => {
    const names = Array.from(
      { length: 30 },
      (_, i) => `domain-${String(i).padStart(2, "0")}`,
    );
    for (const name of names) {
      put(name);
    }
    put("shut", OLD, { refusal: "not now" });
    put("runs", OLD, WAITING);
    serve();
    renderApp(PAGE);
    await list();
    const all = screen.getByRole("checkbox", { name: "Select all" });
    await userEvent.click(box("domain-03"));
    expect(all).toBePartiallyChecked();
    await userEvent.click(all);
    expect(all).toBeChecked();
    expect(box("shut")).not.toBeChecked();
    await userEvent.click(button("Check selected"));
    expect(
      await screen.findByRole(
        "button",
        { name: "Take over 30 domains" },
        { timeout: 10_000 },
      ),
    ).toBeVisible();
    expect(of("PREVIEW")).toEqual(names.map((name) => `PREVIEW ${name}`));
    await confirm();
    await waitFor(() => {
      expect(of("POST")).toEqual(names.map((name) => `POST ${name}`));
    });
  }, 20_000);
});

describe("the keyboard alone", () => {
  it("selects, checks, confirms and lands on the progress", async () => {
    put("a");
    serve();
    renderApp(PAGE);
    await list();
    box("a").focus();
    await userEvent.keyboard(" ");
    expect(box("a")).toBeChecked();
    await userEvent.tab({ shift: true });
    expect(button("Check selected")).toHaveFocus();
    await userEvent.keyboard("{Enter}");
    await screen.findByRole("form");
    // The focus stays where the reader is.
    expect(button("Check selected")).toHaveFocus();
    // The way to the question, past every row.
    await userEvent.tab();
    expect(
      screen.getByRole("link", { name: "Confirm the takeover" }),
    ).toHaveFocus();
    await userEvent.keyboard("{Enter}");
    expect(
      screen.getByRole("heading", { name: "Confirm the takeover" }),
    ).toHaveFocus();
    await userEvent.tab();
    expect(screen.getByRole("textbox", { name: /^Type/ })).toHaveFocus();
    await userEvent.keyboard(`${OLD}{Tab}{Enter}`);
    expect(progress()).toHaveFocus();
    await waitFor(() => {
      expect(of("POST")).toEqual(["POST a"]);
    });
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

describe("a takeover list that was empty and then could not be read", () => {
  it("claims nothing to take over", async () => {
    serve({ list: () => ({ domains: [] }) });
    renderApp(PAGE);
    await screen.findByText(/^There is nothing to take over/);
    // Nothing comes back from a backup when nothing moves.
    expect(screen.queryByText(/^The pages come back/)).toBeNull();
    failAndLookAgain();
    expect(
      await screen.findByRole("alert", {}, { timeout: 4000 }),
    ).toBeInTheDocument();
    // Each request of the page fails for itself, so the first error can show
    // a moment before this one's text goes.
    await waitFor(
      () => {
        expect(screen.queryByText(/^There is nothing to take over/)).toBeNull();
      },
      { timeout: 4000 },
    );
    focusManager.setFocused(undefined);
  }, 15000);
});
