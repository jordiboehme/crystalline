/**
 * The account administration screen, built for hundreds of accounts.
 *
 * What is pinned here is the part an admin has to be able to trust: that the
 * screen exists for nobody else; that the search, filters, sort and page live
 * in the address and a bad value there falls back quietly; that the table
 * holds no edit field and a row opens the account at its own address; that a
 * change shows before the server has answered and un-shows itself when the
 * server refuses, in the server's own sentence (NOT_LAST_ADMIN above all);
 * and that a bulk change asks with the count first and reports every account,
 * refusals first.
 */

import type { QueryClient } from "@tanstack/react-query";
import { focusManager } from "@tanstack/react-query";
import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { ApiProblem, api } from "../api/client";
import type { User } from "../api/model";
import type { Answer } from "../test/harness";
import {
  answersFor,
  domainsResponse,
  meResponse,
  renderApp,
  userFixture,
} from "../test/harness";
import {
  DEFAULT_USERS_REQUEST,
  narrowed,
  readUsersSearch,
  writeUsersSearch,
} from "./usersQuery";

vi.mock("../api/client", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../api/client")>();
  return { ...actual, api: vi.fn(), setCsrfToken: vi.fn() };
});

/** The client the app built, for the one test that reads its cache. */
const built = vi.hoisted(() => ({ client: null as QueryClient | null }));

vi.mock("../query/client", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../query/client")>();
  return {
    ...actual,
    createQueryClient: () => (built.client = actual.createQueryClient()),
  };
});

const apiMock = vi.mocked(api);

/** The admin asking, a disabled editor with a GitHub link, and a none. */
function accounts(): User[] {
  return [
    {
      name: "root",
      display: "Root",
      email: null,
      role: "admin",
      reflection: "default",
      disabled: false,
      last_seen: "2026-08-08T09:00:00Z",
      sign_in: "password",
      github_linked: false,
    },
    {
      name: "eddy",
      display: "Eddy",
      email: "eddy@example.com",
      role: "editor",
      reflection: "default",
      disabled: true,
      last_seen: null,
      sign_in: "oidc",
      github_linked: true,
    },
    {
      name: "nora",
      display: "Nora",
      email: null,
      role: "none",
      reflection: "contributor",
      disabled: false,
      last_seen: null,
      sign_in: "token_only",
      github_linked: false,
    },
  ];
}

function account(name: string): User {
  const found = accounts().find((row) => row.name === name);
  if (!found) throw new Error(`no fixture ${name}`);
  return found;
}

/**
 * The listing as the server would answer the path: a `q` keeps the accounts
 * whose name starts with it, anything else answers every account.
 */
function listingFor(path: string, rows: User[] = accounts()) {
  const q = new URLSearchParams(path.split("?")[1] ?? "").get("q");
  const users = q === null ? rows : rows.filter((u) => u.name.startsWith(q));
  return { users, total: users.length };
}

/** What `GET /users/{name}` answers for a fixture account. */
function detailOf(name: string, extra: Record<string, unknown> = {}) {
  return { user: account(name), writes: null, drafts: [], ...extra };
}

/**
 * The app, signed in as `root` in the given role, with the listing served.
 *
 * Every fixture account answers `GET /users/{name}` with its detail, or with
 * what `reads` gives for its name; a route in `routes` for the same address
 * answers its writes.
 */
function serveAs(
  role: "admin" | "editor",
  routes: Record<string, Answer> = {},
  reads: Record<string, Answer> = {},
) {
  const perAccount = Object.fromEntries(
    accounts().map(({ name }): [string, Answer] => [
      `/users/${name}`,
      (path, init) => {
        if ((init?.method ?? "GET") === "GET") {
          const read = reads[name];
          return read ? read(path, init) : detailOf(name);
        }
        const write = routes[`/users/${name}`];
        if (!write)
          throw new ApiProblem(404, "not found", `no stub for ${path}`);
        return write(path, init);
      },
    ]),
  );
  apiMock.mockImplementation(
    answersFor({
      "/auth/me": () =>
        meResponse({ user: userFixture({ name: "root", role }) }),
      "/domains": domainsResponse,
      "/users": (path) => listingFor(path),
      ...routes,
      ...perAccount,
    }),
  );
}

/** Every listing request the screen sent, as its query parameters. */
function listingCalls(): URLSearchParams[] {
  return apiMock.mock.calls
    .map(([path]) => path)
    .filter((path) => path.startsWith("/users?") && path.includes("limit="))
    .map((path) => new URLSearchParams(path.split("?")[1]));
}

/** The last listing request, as its query parameters. */
function lastListing(): URLSearchParams {
  const last = listingCalls().at(-1);
  if (!last) throw new Error("no listing request");
  return last;
}

/** The table row an account is drawn in. */
async function rowFor(name: string): Promise<HTMLElement> {
  const table = await screen.findByRole("table");
  const link = await within(table).findByRole("link", { name });
  const row = link.closest("tr");
  if (!row) throw new Error(`no row for ${name}`);
  return row;
}

/** The detail panel, once it shows the account. */
async function panelFor(name: string): Promise<HTMLElement> {
  const back = await screen.findByRole("link", { name: "Back to users" });
  const panel = back.closest("section");
  if (!panel) throw new Error("no panel");
  await within(panel).findByText(name);
  return panel;
}

/** Open an account from its row. */
async function openFromRow(name: string): Promise<HTMLElement> {
  await userEvent.click(within(await rowFor(name)).getByRole("link", { name }));
  return panelFor(name);
}

/** The users screen's own search field. */
function searchField(): HTMLElement {
  return within(
    screen.getByRole("search", { name: "Find accounts" }),
  ).getByRole("searchbox");
}

/** The form that adds an account. */
function createForm(): HTMLElement {
  return screen.getByRole("region", { name: "Add an account" });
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

beforeEach(() => {
  apiMock.mockReset();
});

describe("the users address", () => {
  it("reads every value it knows and writes back only what is not a default", () => {
    const search =
      "q=ed&role=editor&state=disabled&kind=token_only&github=true&seen_after=2026-01-02&seen_before=2026-03-04&sort=last_seen&dir=desc&page=3&size=25";
    const read = readUsersSearch(new URLSearchParams(search));
    expect(read).toEqual({
      q: "ed",
      role: "editor",
      state: "disabled",
      kind: "token_only",
      github: true,
      seenAfter: "2026-01-02",
      seenBefore: "2026-03-04",
      sort: "last_seen",
      dir: "desc",
      page: 3,
      size: 25,
    });
    expect(writeUsersSearch(read).toString()).toBe(search);
    expect(writeUsersSearch(DEFAULT_USERS_REQUEST).toString()).toBe("");
  });

  it("falls back to the defaults for anything it does not know", () => {
    expect(
      readUsersSearch(
        new URLSearchParams(
          "role=god&state=gone&kind=magic&github=yes&seen_after=2026-02-30&seen_before=soon&sort=age&dir=up&page=-1&size=7",
        ),
      ),
    ).toEqual(DEFAULT_USERS_REQUEST);
    expect(readUsersSearch(new URLSearchParams("page=0")).page).toBe(1);
    expect(readUsersSearch(new URLSearchParams("page=2.5")).page).toBe(1);
  });

  it("starts again at the first page when what is listed changes", () => {
    const onPage4 = { ...DEFAULT_USERS_REQUEST, page: 4 };
    expect(narrowed(onPage4, { role: "admin" })).toMatchObject({
      role: "admin",
      page: 1,
    });
  });
});

describe("the users table", () => {
  it("lists accounts with role, state, sign-in and last seen, and no edit field", async () => {
    serveAs("admin");
    renderApp("/admin/users");

    const eddy = await rowFor("eddy");
    expect(within(eddy).getByText("Disabled")).toBeInTheDocument();
    expect(within(eddy).getByText("SSO")).toBeInTheDocument();
    expect(within(eddy).getByText("Never")).toBeInTheDocument();
    const nora = await rowFor("nora");
    expect(within(nora).getByText("Token only")).toBeInTheDocument();
    const root = await rowFor("root");
    expect(within(root).getByText("2026-08-08")).toBeInTheDocument();
    const table = screen.getByRole("table");
    expect(within(table).queryAllByRole("combobox")).toHaveLength(0);
    expect(within(table).queryAllByRole("textbox")).toHaveLength(0);
    expect(lastListing().toString()).toBe("sort=name&dir=asc&page=1&limit=50");
  });

  it("asks the server for what the address says", async () => {
    serveAs("admin");
    renderApp(
      "/admin/users?q=ed&role=editor&kind=oidc&github=true&seen_after=2026-01-02&sort=last_seen&dir=desc&page=2&size=25",
    );

    await waitFor(() => {
      expect(listingCalls().length).toBeGreaterThan(0);
    });
    const sent = listingCalls()[0];
    expect(sent?.get("q")).toBe("ed");
    expect(sent?.get("role")).toBe("editor");
    expect(sent?.get("kind")).toBe("oidc");
    expect(sent?.get("github")).toBe("true");
    expect(sent?.get("seen_after")).toBe("2026-01-02T00:00:00Z");
    expect(sent?.get("sort")).toBe("last_seen");
    expect(sent?.get("dir")).toBe("desc");
    expect(sent?.get("page")).toBe("2");
    expect(sent?.get("limit")).toBe("25");
    expect(searchField()).toHaveValue("ed");
    // Sorting by last seen says that paging can shift.
    expect(
      screen.getByText(/an account that signs in while you page can move/),
    ).toBeInTheDocument();
  });

  it("falls back to the defaults without an error for a bad address", async () => {
    serveAs("admin");
    renderApp("/admin/users?sort=age&page=nope&size=7&role=god");

    await rowFor("eddy");
    expect(listingCalls()[0]?.toString()).toBe(
      "sort=name&dir=asc&page=1&limit=50",
    );
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("sorts by a column header, and flips the direction on a second click", async () => {
    const user = userEvent.setup();
    serveAs("admin");
    renderApp("/admin/users");
    await rowFor("eddy");

    await user.click(screen.getByRole("button", { name: "Display name" }));
    await waitFor(() => {
      expect(lastListing().get("sort")).toBe("display");
    });
    expect(lastListing().get("dir")).toBe("asc");
    expect(
      screen.getByRole("button", { name: "Display name" }).closest("th"),
    ).toHaveAttribute("aria-sort", "ascending");

    await user.click(screen.getByRole("button", { name: "Display name" }));
    await waitFor(() => {
      expect(lastListing().get("dir")).toBe("desc");
    });
    expect(
      screen.getByRole("button", { name: "Display name" }).closest("th"),
    ).toHaveAttribute("aria-sort", "descending");

    // Last seen starts with the most recent.
    await user.click(screen.getByRole("button", { name: "Last seen" }));
    await waitFor(() => {
      expect(lastListing().get("sort")).toBe("last_seen");
    });
    expect(lastListing().get("dir")).toBe("desc");
  });

  it("offers a sort on every column", async () => {
    serveAs("admin");
    renderApp("/admin/users");
    const table = await screen.findByRole("table");
    for (const name of [
      "Name",
      "Display name",
      "Role",
      "State",
      "Sign-in",
      "Last seen",
    ]) {
      expect(within(table).getByRole("button", { name })).toBeInTheDocument();
    }
  });

  it("keeps to login, role and state on a phone", async () => {
    serveAs("admin");
    renderApp("/admin/users");
    const table = await screen.findByRole("table");
    const hidden = within(table)
      .getAllByRole("columnheader")
      .filter((head) => head.classList.contains("max-sm:hidden"))
      .map((head) => head.textContent);
    expect(hidden).toEqual(["Display name", "Sign-in", "Last seen"]);
    // The cells go with their headers.
    const row = await rowFor("eddy");
    const cells = within(row).getAllByRole("cell");
    expect(
      cells
        .filter((cell) => cell.classList.contains("max-sm:hidden"))
        .map((cell) => cell.textContent),
    ).toEqual(["Eddy", "SSO", "Never"]);
    expect(within(row).getByRole("link", { name: "eddy" })).toHaveClass(
      "wrap-anywhere",
    );
  });

  it("says on a phone what a hidden column sorts by", async () => {
    const user = userEvent.setup();
    serveAs("admin");
    renderApp("/admin/users?sort=display&dir=desc");
    await screen.findByRole("table");
    expect(screen.getByText("Sorted by display name, descending.")).toHaveClass(
      "sm:hidden",
    );
    await user.click(screen.getByRole("button", { name: "Role" }));
    await waitFor(() => {
      expect(screen.queryByText(/^Sorted by/)).toBeNull();
    });
    await user.click(screen.getByRole("button", { name: "Last seen" }));
    const line = await screen.findByText(/^Sorted by last seen/);
    expect(within(line).getByText(", descending")).toHaveClass("sm:hidden");
  });

  it("searches after a pause, and from the first page", async () => {
    const user = userEvent.setup();
    serveAs("admin");
    renderApp("/admin/users?page=3");
    await screen.findByRole("search", { name: "Find accounts" });

    await user.type(searchField(), "ed");
    // Not yet: the list waits for the typing to stop.
    expect(listingCalls().some((call) => call.get("q") === "ed")).toBe(false);
    await waitFor(() => {
      expect(lastListing().get("q")).toBe("ed");
    });
    expect(lastListing().get("page")).toBe("1");
    // The address changed under the field, and the typing goes on there.
    expect(searchField()).toHaveFocus();
  });

  it("searches at once on Enter", async () => {
    const user = userEvent.setup();
    serveAs("admin");
    renderApp("/admin/users");
    await screen.findByRole("search", { name: "Find accounts" });

    await user.type(searchField(), "no{Enter}");
    // At once, without the pause the typing waits for.
    expect(lastListing().get("q")).toBe("no");
  });

  it("filters by role, state, sign-in, GitHub and last seen", async () => {
    const user = userEvent.setup();
    serveAs("admin");
    renderApp("/admin/users?page=2");
    const find = await screen.findByRole("search", { name: "Find accounts" });

    await user.selectOptions(within(find).getByLabelText("Role"), "editor");
    await waitFor(() => {
      expect(lastListing().get("role")).toBe("editor");
    });
    expect(lastListing().get("page")).toBe("1");
    await user.selectOptions(within(find).getByLabelText("State"), "active");
    await user.selectOptions(
      within(find).getByLabelText("Sign-in"),
      "token_only",
    );
    await user.selectOptions(within(find).getByLabelText("GitHub"), "false");
    await user.type(within(find).getByLabelText("Seen until"), "2026-05-06");
    // Until a day includes the day: up to the start of the next one.
    await waitFor(() => {
      expect(lastListing().get("seen_before")).toBe("2026-05-07T00:00:00Z");
    });
    const sent = lastListing();
    expect(sent.get("state")).toBe("active");
    expect(sent.get("kind")).toBe("token_only");
    expect(sent.get("github")).toBe("false");

    await user.click(
      within(find).getByRole("button", { name: "Clear filters" }),
    );
    await waitFor(() => {
      expect(lastListing().toString()).toBe(
        "sort=name&dir=asc&page=1&limit=50",
      );
    });
  });

  it("keeps the focus on the pager at the last page and the first", async () => {
    const user = userEvent.setup();
    serveAs("admin", {
      "/users": () => ({ users: [account("nora")], total: 100 }),
    });
    renderApp("/admin/users");
    const pages = await screen.findByRole("navigation", { name: "Pages" });
    const next = within(pages).getByRole("button", { name: "Next page" });
    const previous = within(pages).getByRole("button", {
      name: "Previous page",
    });
    for (const [button, page] of [
      [next, "2"],
      [previous, "1"],
    ] as const) {
      button.focus();
      await user.keyboard("{Enter}");
      expect(
        await within(pages).findByText(`Page ${page} of 2`),
      ).toBeInTheDocument();
      expect(button).toHaveAttribute("aria-disabled", "true");
      expect(button).toHaveFocus();
      // There is no page behind it.
      await user.keyboard("{Enter}");
      expect(within(pages).getByText(`Page ${page} of 2`)).toBeInTheDocument();
      expect(lastListing().get("page")).toBe(page);
    }
  });

  it("pages with the total, and changes the page size", async () => {
    const user = userEvent.setup();
    const many = Array.from({ length: 50 }, (_, index) => ({
      ...account("nora"),
      name: `user${String(index).padStart(3, "0")}`,
    }));
    serveAs("admin", {
      "/users": () => ({ users: many, total: 120 }),
    });
    renderApp("/admin/users");

    const pages = await screen.findByRole("navigation", { name: "Pages" });
    expect(within(pages).getByText("1 to 50 of 120")).toBeInTheDocument();
    expect(within(pages).getByText("Page 1 of 3")).toBeInTheDocument();
    expect(
      within(pages).getByRole("button", { name: "Previous page" }),
    ).toHaveAttribute("aria-disabled", "true");

    await user.click(within(pages).getByRole("button", { name: "Next page" }));
    await waitFor(() => {
      expect(lastListing().get("page")).toBe("2");
    });
    await user.selectOptions(within(pages).getByLabelText("Per page"), "25");
    await waitFor(() => {
      expect(lastListing().get("limit")).toBe("25");
    });
    expect(lastListing().get("page")).toBe("1");
  });

  it("goes to the last page there is when the address asks past the end", async () => {
    serveAs("admin");
    renderApp("/admin/users?page=9");

    await waitFor(() => {
      expect(lastListing().get("page")).toBe("1");
    });
    await rowFor("eddy");
  });

  it("says when nothing matches", async () => {
    serveAs("admin", { "/users": () => ({ users: [], total: 0 }) });
    renderApp("/admin/users?q=zz");
    expect(await screen.findByText("No account matches.")).toBeInTheDocument();
  });

  it("teaches what to do when no account is listed", async () => {
    serveAs("admin", { "/users": () => ({ users: [], total: 0 }) });
    renderApp("/admin/users");

    expect(await screen.findByText(/no accounts yet/i)).toBeInTheDocument();
  });

  it("is not there for a non-admin", async () => {
    serveAs("editor");
    renderApp("/admin/users");

    await waitFor(() => {
      expect(
        screen.queryByRole("heading", { name: /users/i }),
      ).not.toBeInTheDocument();
    });
    // The address leaks nothing: it is the not-found screen, not a shell with
    // an empty table in it.
    expect(
      await screen.findByText(/nothing is filed at this address/i),
    ).toBeInTheDocument();
    expect(
      apiMock.mock.calls.filter(([path]) => path.startsWith("/users")),
    ).toHaveLength(0);
    // And the frame does not advertise a screen this session cannot open.
    expect(
      screen.queryByRole("link", { name: /users/i }),
    ).not.toBeInTheDocument();
  });

  it("is not there for a non-admin at an account's address either", async () => {
    serveAs("editor");
    renderApp("/admin/users/eddy");

    expect(
      await screen.findByText(/nothing is filed at this address/i),
    ).toBeInTheDocument();
    expect(
      apiMock.mock.calls.filter(([path]) => path.startsWith("/users")),
    ).toHaveLength(0);
  });

  it("offers the nav entry to an admin", async () => {
    serveAs("admin");
    renderApp("/admin/users");

    // Inside the identity menu rather than on an icon of its own: who you are
    // and the accounts only you may administer are one subject, and the frame
    // gathers them in one place.
    await userEvent.click(
      await screen.findByRole("button", { name: "Ada Lovelace" }),
    );
    expect(
      await screen.findByRole("menuitem", { name: "Administration" }),
    ).toHaveAttribute("href", "/admin");
  });
});

describe("an account's detail panel", () => {
  it("opens from the row at its own address, keeping the list's search", async () => {
    serveAs("admin");
    renderApp("/admin/users?role=editor");

    const row = await rowFor("eddy");
    expect(within(row).getByRole("link", { name: "eddy" })).toHaveAttribute(
      "href",
      "/admin/users/eddy?role=editor",
    );
    const panel = await openFromRow("eddy");
    expect(
      within(panel).getByRole("heading", { name: "Eddy" }),
    ).toBeInTheDocument();
    expect(
      within(panel).getByRole("link", { name: "Back to users" }),
    ).toHaveAttribute("href", "/admin/users?role=editor");
    expect(within(panel).getByText("SSO")).toBeInTheDocument();
    expect(within(panel).getByText("eddy@example.com")).toBeInTheDocument();
    // The Users entry of the area stays the current page.
    expect(
      screen
        .getByRole("navigation", { name: "Administration" })
        .querySelector('[aria-current="page"]'),
    ).toHaveTextContent("Users");
  });

  it("reads a linked account from its own address", async () => {
    serveAs("admin");
    renderApp("/admin/users/eddy");

    const panel = await panelFor("eddy");
    expect(
      within(panel).getByRole("heading", { name: "Eddy" }),
    ).toBeInTheDocument();
    expect(apiMock).toHaveBeenCalledWith("/users/eddy");
    // Opened directly, the panel leaves the focus where the page put it.
    expect(
      within(panel).getByRole("heading", { name: "Eddy" }),
    ).not.toHaveFocus();
  });

  it("says when there is no such account", async () => {
    serveAs("admin");
    renderApp("/admin/users/ghost");

    expect(
      await screen.findByRole("heading", { name: "No such account" }),
    ).toBeInTheDocument();
    expect(screen.getByText("There is no account named ghost.")).toBeVisible();
  });

  it("sets the Reflection level beside the role, and shows curator for editors", async () => {
    serveAs("admin");
    renderApp("/admin/users/nora");

    const nora = await panelFor("nora");
    expect(
      within(nora).getByRole("combobox", { name: "Role for nora" }),
    ).toHaveValue("none");
    expect(
      within(nora).getByRole("combobox", { name: "Reflection for nora" }),
    ).toHaveValue("contributor");
    const roles = within(
      within(nora).getByRole("combobox", { name: "Role for nora" }),
    )
      .getAllByRole("option")
      .map((option) => option.textContent);
    expect(roles).toEqual(["none", "viewer", "editor", "admin"]);

    const eddy = await openFromRow("eddy");
    expect(within(eddy).getByText("curator")).toBeVisible();
    expect(
      within(eddy).queryByRole("combobox", { name: "Reflection for eddy" }),
    ).toBeNull();
  });

  it("sends a Reflection change as a patch of its own", async () => {
    serveAs("admin", {
      "/users/nora": () => ({
        user: { ...account("nora"), reflection: "reader" },
      }),
    });
    renderApp("/admin/users/nora");

    const nora = await panelFor("nora");
    await userEvent.selectOptions(
      within(nora).getByRole("combobox", { name: "Reflection for nora" }),
      "reader",
    );
    await waitFor(() => {
      expect(sentBody("/users/nora", "PATCH")).toEqual({
        reflection: "reader",
      });
    });
  });

  it("moves an account to none with a Reflection level in the same patch", async () => {
    serveAs("admin", {
      "/users/eddy": () => ({ user: account("eddy") }),
    });
    renderApp("/admin/users/eddy");

    const eddy = await panelFor("eddy");
    await userEvent.selectOptions(
      within(eddy).getByRole("combobox", { name: "Role for eddy" }),
      "none",
    );
    await waitFor(() => {
      expect(sentBody("/users/eddy", "PATCH")).toEqual({
        role: "none",
        reflection: "reader",
      });
    });
  });

  it("surfaces a NOT_LAST_ADMIN refusal in the server's words", async () => {
    serveAs("admin", {
      "/users/root": () => {
        throw new ApiProblem(
          409,
          "conflict",
          "refusing to demote the last admin ('root'): add or enable another admin first",
        );
      },
    });
    renderApp("/admin/users/root");

    const panel = await panelFor("root");
    const roleSelect = within(panel).getByRole("combobox", {
      name: "Role for root",
    });
    await userEvent.selectOptions(roleSelect, "viewer");

    expect(
      await screen.findByText(/add or enable another admin first/i),
    ).toBeInTheDocument();
    // And the optimistic change is taken back: the panel and the row say what
    // the server still holds, not what was asked for.
    await waitFor(() => {
      expect(roleSelect).toHaveValue("admin");
    });
    expect(within(await rowFor("root")).getByText("admin")).toBeInTheDocument();
  });

  it("takes a refused change back even before the panel has read the account", async () => {
    serveAs(
      "admin",
      {
        "/users/root": () => {
          throw new ApiProblem(
            409,
            "conflict",
            "add or enable another admin first",
          );
        },
      },
      // The panel's own read never answers, so it shows the table's row.
      { root: () => new Promise(() => undefined) },
    );
    renderApp("/admin/users/root");

    const panel = await panelFor("root");
    const roleSelect = within(panel).getByRole("combobox", {
      name: "Role for root",
    });
    await userEvent.selectOptions(roleSelect, "viewer");
    expect(await screen.findByText(/another admin first/)).toBeInTheDocument();
    await waitFor(() => {
      expect(roleSelect).toHaveValue("admin");
    });
  });

  it("shows a role change in the panel and the row before the server has answered", async () => {
    // A patch the test holds open, so what the screen shows in the meantime
    // is the optimistic copy rather than anything the server has said.
    const gate: { settle: () => void } = { settle: () => undefined };
    serveAs("admin", {
      "/users/eddy": () =>
        new Promise((resolve) => {
          gate.settle = () => {
            resolve({ user: { ...account("eddy"), role: "admin" } });
          };
        }),
    });
    renderApp("/admin/users/eddy");

    const panel = await panelFor("eddy");
    const roleSelect = within(panel).getByRole("combobox", {
      name: "Role for eddy",
    });
    await userEvent.selectOptions(roleSelect, "admin");

    expect(roleSelect).toHaveValue("admin");
    expect(within(await rowFor("eddy")).getByText("admin")).toBeInTheDocument();
    act(() => {
      gate.settle();
    });
  });

  it("reactivates a disabled account, and never offers the caller their own", async () => {
    serveAs("admin", {
      "/users/eddy": () => ({ user: { ...account("eddy"), disabled: false } }),
    });
    renderApp("/admin/users/root");
    await panelFor("root");

    // The caller cannot lock themselves out from here: the server refuses it,
    // and the screen does not offer it.
    expect(
      screen.queryByRole("button", { name: /deactivate root/i }),
    ).not.toBeInTheDocument();

    await openFromRow("eddy");
    await userEvent.click(
      screen.getByRole("button", { name: "Reactivate eddy" }),
    );
    await waitFor(() => {
      expect(sentBody("/users/eddy", "PATCH")).toEqual({ disabled: false });
    });
  });

  it("replaces a password and says what that cost", async () => {
    const reset = vi.fn(() => ({ user: account("eddy") }));
    serveAs("admin", { "/users/eddy/password": () => reset() });
    renderApp("/admin/users/eddy");
    const panel = await panelFor("eddy");

    await userEvent.click(
      within(panel).getByRole("button", { name: "Reset password" }),
    );
    await userEvent.type(
      screen.getByLabelText("New password for eddy"),
      "correct horse",
    );
    await userEvent.click(
      screen.getByRole("button", { name: "Set password for eddy" }),
    );

    await waitFor(() => {
      expect(reset).toHaveBeenCalled();
    });
    expect(sentBody("/users/eddy/password", "POST")).toEqual({
      password: "correct horse",
    });
    expect(await screen.findByText(/signed out/i)).toBeInTheDocument();
  });

  it("renames an account's display", async () => {
    serveAs("admin", {
      "/users/eddy": () => ({
        user: { ...account("eddy"), display: "Edward" },
      }),
    });
    renderApp("/admin/users/eddy");
    const panel = await panelFor("eddy");

    const save = within(panel).getByRole("button", {
      name: "Save display for eddy",
    });
    expect(save).toHaveAttribute("aria-disabled", "true");
    const display = within(panel).getByRole("textbox", {
      name: "Display name for eddy",
    });
    await userEvent.clear(display);
    await userEvent.type(display, "Edward");
    save.focus();
    await userEvent.keyboard("{Enter}");
    // The name shows at once, so there is nothing to save: the focus stays.
    await waitFor(() => {
      expect(save).toHaveAttribute("aria-disabled", "true");
    });
    expect(save).toHaveFocus();

    await waitFor(() => {
      expect(sentBody("/users/eddy", "PATCH")).toEqual({ display: "Edward" });
    });
  });

  it("deactivate asks first and says what ends, reactivate is one press", async () => {
    let disabled = false;
    const sent: unknown[] = [];
    serveAs(
      "admin",
      {
        "/users/nora": (_path, init) => {
          const body = JSON.parse(init?.body as string) as {
            disabled: boolean;
          };
          sent.push(body);
          disabled = body.disabled;
          return { user: { ...account("nora"), disabled } };
        },
      },
      {
        nora: () => ({
          ...detailOf("nora"),
          user: { ...account("nora"), disabled },
        }),
      },
    );
    renderApp("/admin/users/nora");
    const panel = await panelFor("nora");
    const button = within(panel).getByRole("button", {
      name: "Deactivate nora",
    });
    await userEvent.click(button);
    expect(sent).toEqual([]);
    const text =
      "Signs nora out and ends the agent connections. Its tokens work again after a reactivate.";
    expect(within(panel).getByText(text)).toBeVisible();
    await userEvent.click(within(panel).getByRole("button", { name: "Keep" }));
    expect(button).toHaveFocus();
    expect(within(panel).queryByText(text)).toBeNull();

    await userEvent.click(button);
    await userEvent.click(
      within(panel).getByRole("button", { name: "Confirm deactivate of nora" }),
    );
    expect(
      await within(panel).findByText("Deactivated Nora (nora)."),
    ).toBeVisible();
    expect(sent).toEqual([{ disabled: true }]);
    // The same button, which now does the other thing at one press.
    expect(button).toHaveAccessibleName("Reactivate nora");
    expect(button).toHaveFocus();
    await userEvent.click(button);
    expect(
      await within(panel).findByText("Reactivated Nora (nora)."),
    ).toBeVisible();
    expect(sent).toEqual([{ disabled: true }, { disabled: false }]);
  });

  it("a deactivate question does not come back after a deactivate from elsewhere", async () => {
    let disabled = false;
    serveAs(
      "admin",
      {
        "/users/nora": () => {
          disabled = false;
          return { user: account("nora") };
        },
      },
      {
        nora: () => ({
          ...detailOf("nora"),
          user: { ...account("nora"), disabled },
        }),
      },
    );
    renderApp("/admin/users/nora");
    const panel = await panelFor("nora");
    const button = within(panel).getByRole("button", {
      name: "Deactivate nora",
    });
    await userEvent.click(button);
    disabled = true;
    act(() => {
      focusManager.setFocused(false);
      focusManager.setFocused(true);
      focusManager.setFocused(undefined);
    });
    await waitFor(() => {
      expect(button).toHaveAccessibleName("Reactivate nora");
    });
    expect(button).toHaveFocus();
    await userEvent.click(button);
    await within(panel).findByText("Reactivated Nora (nora).");
    expect(button).toHaveAccessibleName("Deactivate nora");
    expect(
      within(panel).queryByRole("button", { name: /^Confirm deactivate/ }),
    ).toBeNull();
    expect(button).toHaveFocus();
  });

  it("holds the state button while a deactivate runs, also when the role changes", async () => {
    const state = held();
    serveAs("admin", {
      "/users/nora": (_path, init) =>
        (init?.body as string).includes("disabled")
          ? state.answer()
          : { user: { ...account("nora"), role: "viewer" } },
    });
    renderApp("/admin/users/nora");
    const panel = await panelFor("nora");
    const button = within(panel).getByRole("button", {
      name: "Deactivate nora",
    });
    await userEvent.click(button);
    await userEvent.click(
      within(panel).getByRole("button", { name: "Confirm deactivate of nora" }),
    );
    await userEvent.selectOptions(
      within(panel).getByRole("combobox", { name: "Role for nora" }),
      "viewer",
    );
    await within(panel).findByText("Saved");
    expect(button).toHaveAttribute("aria-disabled", "true");
    state.give({ user: { ...account("nora"), disabled: true } });
    await waitFor(() => {
      expect(button).toHaveAttribute("aria-disabled", "false");
    });
  });

  it("says nothing of a refused role while a newer one is on its way", async () => {
    const patch = held();
    serveAs("admin", { "/users/eddy": () => patch.answer() });
    renderApp("/admin/users/eddy");
    const panel = await panelFor("eddy");
    const select = within(panel).getByRole("combobox", {
      name: "Role for eddy",
    });
    await userEvent.selectOptions(select, "admin");
    await userEvent.selectOptions(select, "viewer");
    patch.refuse();
    await act(() => new Promise((resolve) => setTimeout(resolve, 50)));
    expect(within(panel).queryByRole("alert")).toBeNull();
    patch.give({ user: { ...account("eddy"), role: "viewer" } });
    expect(await within(panel).findByText("Saved")).toBeVisible();
    expect(within(panel).queryByRole("alert")).toBeNull();
  });

  it("takes the Reflection level back too when a role of none is refused", async () => {
    const patch = held();
    let reads = 0;
    serveAs(
      "admin",
      { "/users/eddy": () => patch.answer() },
      {
        eddy: () =>
          reads++ === 0
            ? detailOf("eddy", {
                user: {
                  ...account("eddy"),
                  role: "viewer",
                  reflection: "default",
                },
              })
            : new Promise(() => undefined),
      },
    );
    renderApp("/admin/users/eddy");
    const panel = await panelFor("eddy");
    await within(panel).findByText("No drafts.");
    const role = within(panel).getByRole("combobox", { name: "Role for eddy" });
    const level = within(panel).getByRole("combobox", {
      name: "Reflection for eddy",
    });
    await userEvent.selectOptions(role, "none");
    expect(level).toHaveValue("reader");
    patch.refuse();
    await within(panel).findByRole("alert");
    expect(role).toHaveValue("viewer");
    expect(level).toHaveValue("default");
  });

  it("shows the saved role beside Saved, also after a read in between", async () => {
    const patch = held();
    let reads = 0;
    serveAs(
      "admin",
      { "/users/eddy": () => patch.answer() },
      {
        // The read before the change and one while it runs give the old role.
        eddy: () =>
          reads++ < 2 ? detailOf("eddy") : new Promise(() => undefined),
      },
    );
    renderApp("/admin/users/eddy");
    const panel = await panelFor("eddy");
    await within(panel).findByText("No drafts.");
    const role = within(panel).getByRole("combobox", { name: "Role for eddy" });
    await userEvent.selectOptions(role, "viewer");
    expect(role).toHaveValue("viewer");
    readAgain();
    await waitFor(() => {
      expect(role).toHaveValue("editor");
    });
    patch.give({ user: { ...account("eddy"), role: "viewer" } });
    await within(panel).findByText("Saved");
    expect(role).toHaveValue("viewer");
  });

  it("goes back to the role the server has when two changes are refused", async () => {
    const patch = held();
    let reads = 0;
    serveAs(
      "admin",
      { "/users/eddy": () => patch.answer() },
      {
        // Only the first read answers, so what shows is the rollback.
        eddy: () =>
          reads++ === 0 ? detailOf("eddy") : new Promise(() => undefined),
      },
    );
    renderApp("/admin/users/eddy");
    const panel = await panelFor("eddy");
    const select = within(panel).getByRole("combobox", {
      name: "Role for eddy",
    });
    await within(panel).findByText("No drafts.");
    await userEvent.selectOptions(select, "admin");
    await userEvent.selectOptions(select, "viewer");
    patch.refuse();
    patch.refuse();
    await within(panel).findByRole("alert");
    expect(select).toHaveValue("editor");
  });

  it("a changed role says Saved, a refused one goes back and says why", async () => {
    const patch = held();
    let role = "editor";
    serveAs(
      "admin",
      { "/users/eddy": () => patch.answer() },
      {
        eddy: () => ({
          ...detailOf("eddy"),
          user: { ...account("eddy"), role },
        }),
      },
    );
    renderApp("/admin/users/eddy");
    const panel = await panelFor("eddy");
    const select = within(panel).getByRole("combobox", {
      name: "Role for eddy",
    });
    await userEvent.selectOptions(select, "admin");
    // Not before the server took it.
    expect(within(panel).queryByText("Saved")).toBeNull();
    role = "admin";
    patch.give({ user: { ...account("eddy"), role } });
    expect(await within(partOf(select)).findByRole("status")).toHaveTextContent(
      "Saved",
    );

    await userEvent.selectOptions(select, "viewer");
    expect(within(panel).queryByText("Saved")).toBeNull();
    patch.refuse();
    expect(await within(partOf(select)).findByRole("alert")).toHaveTextContent(
      "that was refused",
    );
    expect(select).toHaveValue("admin");
  });

  it("does not say Saved while a newer role is on its way", async () => {
    const patch = held();
    serveAs("admin", { "/users/eddy": () => patch.answer() });
    renderApp("/admin/users/eddy");
    const panel = await panelFor("eddy");
    const select = within(panel).getByRole("combobox", {
      name: "Role for eddy",
    });
    await userEvent.selectOptions(select, "admin");
    await userEvent.selectOptions(select, "viewer");
    patch.give({ user: { ...account("eddy"), role: "admin" } });
    await act(() => new Promise((resolve) => setTimeout(resolve, 50)));
    expect(within(panel).queryByText("Saved")).toBeNull();
    patch.give({ user: { ...account("eddy"), role: "viewer" } });
    expect(await within(panel).findByText("Saved")).toBeVisible();
  });

  it("unlinks GitHub and passes on the warning", async () => {
    let linked = true;
    serveAs(
      "admin",
      {
        "/users/eddy/github-link": () => ({
          linked: false,
          unlinked: true,
          warning: "unlinked here; revoke it in your GitHub settings",
        }),
      },
      {
        eddy: () => ({
          ...detailOf("eddy"),
          user: { ...account("eddy"), github_linked: linked },
        }),
      },
    );
    renderApp("/admin/users/eddy");
    const panel = await panelFor("eddy");
    expect(within(panel).getByText("Linked")).toBeInTheDocument();

    await userEvent.click(
      within(panel).getByRole("button", { name: "Unlink eddy from GitHub" }),
    );
    // One press only asks, and says what goes.
    const sent = () =>
      apiMock.mock.calls.filter(([, init]) => init?.method === "DELETE").length;
    expect(sent()).toBe(0);
    expect(within(panel).getByText(/Until eddy links again/)).toBeVisible();
    linked = false;
    await userEvent.click(
      within(panel).getByRole("button", {
        name: "Confirm unlink of eddy from GitHub",
      }),
    );
    const said = await screen.findByText(/revoke it in your GitHub settings/);
    expect(said).toHaveAttribute("role", "alert");
    expect(sent()).toBe(1);
    // The button goes with the link, and the answer has the focus.
    expect(await within(panel).findByText("Not linked")).toBeVisible();
    expect(document.activeElement).toContainElement(said);
    expect(
      apiMock.mock.calls.some(
        ([path, init]) =>
          path === "/users/eddy/github-link" && init?.method === "DELETE",
      ),
    ).toBe(true);
  });

  it("offers no unlink for an account without a GitHub link", async () => {
    serveAs("admin");
    renderApp("/admin/users/nora");
    const panel = await panelFor("nora");
    expect(within(panel).getByText("Not linked")).toBeInTheDocument();
    expect(within(panel).queryByRole("button", { name: /unlink/i })).toBeNull();
  });

  it("shows that an account has no write list, and saves a typed one", async () => {
    const saved = vi.fn(() => ({ name: "nora", writes: ["agents-*", "eng"] }));
    serveAs("admin", { "/users/nora/writes": () => saved() });
    renderApp("/admin/users/nora");
    const panel = await panelFor("nora");
    expect(
      await within(panel).findByText(/No list: it writes wherever/),
    ).toBeInTheDocument();
    const save = within(panel).getByRole("button", {
      name: "Save write list for nora",
    });
    expect(save).toHaveAttribute("aria-disabled", "true");
    expect(
      within(panel).queryByRole("button", { name: /remove the write list/i }),
    ).toBeNull();

    await userEvent.type(
      within(panel).getByRole("textbox", { name: "Write list for nora" }),
      "eng, agents-*, ",
    );
    save.focus();
    await userEvent.keyboard("{Enter}");
    await waitFor(() => {
      expect(sentBody("/users/nora/writes", "PUT")).toEqual({
        writes: ["eng", "agents-*"],
      });
    });
    expect(
      await screen.findByText("Saved the write list of Nora (nora)."),
    ).toBeInTheDocument();
    expect(
      within(panel).getByRole("textbox", { name: "Write list for nora" }),
    ).toHaveValue("agents-*, eng");
    // Nothing to save any more, and the focus is still there.
    expect(save).toHaveAttribute("aria-disabled", "true");
    expect(save).toHaveFocus();
    expect(
      within(panel).getByText("It writes only to these domains."),
    ).toBeVisible();
  });

  it("a saved write list leaves the focus to its answer", async () => {
    serveAs("admin", {
      "/users/nora/writes": () =>
        new Promise((resolve) => {
          setTimeout(() => {
            resolve({ name: "nora", writes: ["eng"] });
          }, 50);
        }),
    });
    renderApp("/admin/users/nora");
    const panel = await panelFor("nora");
    const field = await within(panel).findByRole("textbox", {
      name: "Write list for nora",
    });
    await userEvent.type(field, "eng{Enter}");
    // The person has left the field before the answer.
    field.blur();
    const said = await screen.findByText(
      "Saved the write list of Nora (nora).",
    );
    // A lost focus goes to the answer, and only Remove sends it to the field.
    await waitFor(() => {
      expect(document.activeElement).not.toBe(document.body);
    });
    expect(field).not.toHaveFocus();
    expect(document.activeElement).toContainElement(said);
  });

  it("removes a write list, and shows a refused one in the server's words", async () => {
    let refuse = true;
    serveAs(
      "admin",
      {
        "/users/eddy/writes": () => {
          if (refuse) {
            refuse = false;
            throw new ApiProblem(
              422,
              "unprocessable",
              "'a/b' is not a domain name or a name prefix with one * at the end",
            );
          }
          return { name: "eddy", writes: null };
        },
      },
      { eddy: () => detailOf("eddy", { writes: ["eng"] }) },
    );
    renderApp("/admin/users/eddy");
    const panel = await panelFor("eddy");
    const field = await within(panel).findByRole("textbox", {
      name: "Write list for eddy",
    });
    expect(field).toHaveValue("eng");

    await userEvent.clear(field);
    await userEvent.type(field, "a/b");
    await userEvent.click(
      within(panel).getByRole("button", { name: "Save write list for eddy" }),
    );
    expect(
      await screen.findByText(/'a\/b' is not a domain name/),
    ).toHaveAttribute("role", "alert");

    await userEvent.click(
      within(panel).getByRole("button", {
        name: "Remove the write list of eddy",
      }),
    );
    await waitFor(() => {
      expect(
        apiMock.mock.calls.filter(
          ([path, init]) =>
            path === "/users/eddy/writes" &&
            init?.body === JSON.stringify({ writes: null }),
        ),
      ).toHaveLength(1);
    });
    expect(
      await screen.findByText("Removed the write list of Eddy (eddy)."),
    ).toBeInTheDocument();
    // The button went with the list, so the focus is on the field.
    expect(
      within(panel).queryByRole("button", { name: /remove the write list/i }),
    ).toBeNull();
    expect(field).toHaveFocus();
  });

  it("counts the drafts an account holds, and changes none of them", async () => {
    serveAs(
      "admin",
      {},
      {
        eddy: () =>
          detailOf("eddy", {
            drafts: [
              { domain: "eng", count: 2 },
              { domain: "ops", count: 1 },
            ],
          }),
        nora: () => detailOf("nora", { drafts: null }),
      },
    );
    renderApp("/admin/users/eddy");
    const eddy = await panelFor("eddy");
    const items = (await within(eddy).findAllByRole("listitem")).map(
      (item) => item.textContent,
    );
    expect(items).toEqual(["eng: 2 drafts", "ops: 1 draft"]);
    expect(within(eddy).getByText(/Drafts belong to the person/)).toBeVisible();

    const nora = await openFromRow("nora");
    expect(
      await within(nora).findByText("The drafts could not be read."),
    ).toBeInTheDocument();
    const root = await openFromRow("root");
    expect(await within(root).findByText("No drafts.")).toBeInTheDocument();
  });

  it("follows a display name changed elsewhere, but never over typed text", async () => {
    let display = "Eddy";
    serveAs(
      "admin",
      { "/users/eddy": () => ({ user: account("eddy") }) },
      {
        eddy: () => detailOf("eddy", { user: { ...account("eddy"), display } }),
      },
    );
    renderApp("/admin/users/eddy");
    const panel = await panelFor("eddy");
    const field = within(panel).getByRole("textbox", {
      name: "Display name for eddy",
    });
    expect(field).toHaveValue("Eddy");

    // Somebody else renames it; the next read brings the new name.
    display = "Edwin";
    await userEvent.selectOptions(
      within(panel).getByRole("combobox", { name: "Role for eddy" }),
      "viewer",
    );
    await waitFor(() => {
      expect(field).toHaveValue("Edwin");
    });
    expect(
      within(panel).getByRole("button", { name: "Save display for eddy" }),
    ).toHaveAttribute("aria-disabled", "true");

    await userEvent.clear(field);
    await userEvent.type(field, "Ed");
    display = "Edmund";
    await userEvent.selectOptions(
      within(panel).getByRole("combobox", { name: "Role for eddy" }),
      "editor",
    );
    await waitFor(() => {
      expect(
        within(panel).getByRole("heading", { name: "Edmund" }),
      ).toBeInTheDocument();
    });
    expect(field).toHaveValue("Ed");
  });

  it("puts the focus on the panel it opens, and back on the row when it closes", async () => {
    serveAs("admin");
    renderApp("/admin/users");
    const panel = await openFromRow("eddy");
    await waitFor(() => {
      expect(
        within(panel).getByRole("heading", { name: "Eddy" }),
      ).toHaveFocus();
    });

    await userEvent.click(
      within(panel).getByRole("link", { name: "Back to users" }),
    );
    await waitFor(() => {
      expect(
        within(screen.getByRole("table")).getByRole("link", { name: "eddy" }),
      ).toHaveFocus();
    });
  });

  it("asks twice before deleting, then goes back to the list", async () => {
    const deleted = vi.fn(() => undefined);
    serveAs("admin", {
      "/users/eddy": () => deleted(),
    });
    renderApp("/admin/users/eddy?role=editor");
    const panel = await panelFor("eddy");

    await userEvent.click(
      within(panel).getByRole("button", { name: "Delete eddy" }),
    );
    expect(deleted).not.toHaveBeenCalled();

    await userEvent.click(
      screen.getByRole("button", { name: "Confirm delete of eddy" }),
    );
    await waitFor(() => {
      expect(deleted).toHaveBeenCalled();
    });
    expect(await screen.findByText("Deleted Eddy (eddy).")).toBeInTheDocument();
    await waitFor(() => {
      expect(
        screen.queryByRole("link", { name: "Back to users" }),
      ).not.toBeInTheDocument();
    });
  });

  it("takes back the confirmation on escape, with the focus", async () => {
    serveAs("admin");
    renderApp("/admin/users/eddy");
    await panelFor("eddy");

    const trigger = screen.getByRole("button", { name: "Delete eddy" });
    await userEvent.click(trigger);
    expect(
      screen.getByRole("button", { name: "Confirm delete of eddy" }),
    ).toBeInTheDocument();

    await userEvent.keyboard("{Escape}");
    expect(
      screen.queryByRole("button", { name: "Confirm delete of eddy" }),
    ).not.toBeInTheDocument();
    expect(trigger).toHaveFocus();
  });
});

describe("bulk changes", () => {
  it("selects accounts on the page, but never the caller's own", async () => {
    const user = userEvent.setup();
    serveAs("admin");
    renderApp("/admin/users");
    const root = await rowFor("root");
    // The caller's own row says why it cannot be ticked.
    expect(
      within(root).getByRole("checkbox", {
        name: "Your own account cannot be selected",
      }),
    ).toBeDisabled();

    await user.click(
      screen.getByRole("checkbox", {
        name: "Select every account on this page",
      }),
    );
    expect(screen.getByRole("checkbox", { name: "Select eddy" })).toBeChecked();
    expect(screen.getByRole("checkbox", { name: "Select nora" })).toBeChecked();
    expect(screen.getByText("2 accounts selected")).toBeInTheDocument();

    await user.click(screen.getByRole("checkbox", { name: "Select nora" }));
    expect(screen.getByText("1 account selected")).toBeInTheDocument();
    expect(
      screen.getByRole("checkbox", {
        name: "Select every account on this page",
      }),
    ).toHaveProperty("indeterminate", true);
  });

  it("asks with the count, then reports every account, refusals first", async () => {
    const user = userEvent.setup();
    serveAs("admin", {
      "/users/bulk": () => ({
        results: [
          { name: "eddy", done: true },
          {
            name: "nora",
            done: false,
            message: "refusing to disable the last admin",
          },
        ],
      }),
    });
    renderApp("/admin/users");
    await rowFor("eddy");
    await user.click(screen.getByRole("checkbox", { name: "Select eddy" }));
    await user.click(screen.getByRole("checkbox", { name: "Select nora" }));

    const bar = screen.getByRole("region", { name: "Selected accounts" });
    await user.click(within(bar).getByRole("button", { name: "Deactivate" }));
    expect(within(bar).getByText("Deactivate for 2 accounts?")).toBeVisible();
    expect(apiMock.mock.calls.some(([path]) => path === "/users/bulk")).toBe(
      false,
    );
    await user.click(
      within(bar).getByRole("button", { name: "Deactivate 2 accounts" }),
    );

    await waitFor(() => {
      expect(sentBody("/users/bulk", "POST")).toEqual({
        names: ["eddy", "nora"],
        action: "deactivate",
      });
    });
    const results = await screen.findByRole("alert", {
      name: "Bulk results",
    });
    // The answer to the confirm takes the focus the confirm had.
    await waitFor(() => {
      expect(results).toHaveFocus();
    });
    expect(
      within(results).getByText("Deactivate: 1 done, 1 refused."),
    ).toBeVisible();
    const items = within(results)
      .getAllByRole("listitem")
      .map((item) => item.textContent);
    expect(items).toEqual([
      "nora: refusing to disable the last admin",
      "eddy: done",
    ]);
    // The selection is used up.
    expect(
      screen.getByRole("checkbox", { name: "Select eddy" }),
    ).not.toBeChecked();
  });

  it("changes the role of the selection", async () => {
    const user = userEvent.setup();
    serveAs("admin", {
      "/users/bulk": () => ({ results: [{ name: "nora", done: true }] }),
    });
    renderApp("/admin/users");
    await rowFor("nora");
    await user.click(screen.getByRole("checkbox", { name: "Select nora" }));

    const bar = screen.getByRole("region", { name: "Selected accounts" });
    await user.selectOptions(
      within(bar).getByLabelText("New role for the selected accounts"),
      "editor",
    );
    await user.click(within(bar).getByRole("button", { name: "Set role" }));
    expect(
      within(bar).getByText("Set role editor for 1 account?"),
    ).toBeVisible();
    await user.click(
      within(bar).getByRole("button", { name: "Set role editor 1 account" }),
    );
    await waitFor(() => {
      expect(sentBody("/users/bulk", "POST")).toEqual({
        names: ["nora"],
        action: "role",
        role: "editor",
      });
    });
    expect(
      await screen.findByRole("status", { name: "Bulk results" }),
    ).toHaveTextContent("Set role editor: 1 done.");
  });

  it("asks nothing when the confirm is cancelled", async () => {
    const user = userEvent.setup();
    serveAs("admin");
    renderApp("/admin/users");
    await rowFor("eddy");
    await user.click(screen.getByRole("checkbox", { name: "Select eddy" }));
    const bar = screen.getByRole("region", { name: "Selected accounts" });
    await user.click(within(bar).getByRole("button", { name: "Reactivate" }));
    await user.click(within(bar).getByRole("button", { name: "Cancel" }));
    expect(within(bar).queryByText(/for 1 account\?/)).toBeNull();
    expect(apiMock.mock.calls.some(([path]) => path === "/users/bulk")).toBe(
      false,
    );
  });

  it("never counts or sends a tick that is not on the page shown", async () => {
    const user = userEvent.setup();
    const later: { answer: () => void } = { answer: () => undefined };
    const other = { ...account("nora"), name: "olga" };
    serveAs("admin", {
      "/users": (path) => {
        if (new URLSearchParams(path.split("?")[1]).get("page") !== "2") {
          return { users: accounts(), total: 120 };
        }
        return new Promise((resolve) => {
          later.answer = () => {
            resolve({ users: [other], total: 120 });
          };
        });
      },
    });
    renderApp("/admin/users");
    await rowFor("eddy");
    await user.click(screen.getByRole("button", { name: "Next page" }));
    await waitFor(() => {
      expect(lastListing().get("page")).toBe("2");
    });
    // The first page is still drawn while the second loads; a tick there
    // belongs to no row of the page that arrives.
    await user.click(screen.getByRole("checkbox", { name: "Select nora" }));
    // The range still names the rows on screen, not the page on its way.
    expect(screen.getByText("1 to 3 of 120")).toBeInTheDocument();
    act(() => {
      later.answer();
    });
    await rowFor("olga");
    expect(screen.queryByText(/selected$/)).toBeNull();
  });

  it("starts with nothing selected on another page or sort", async () => {
    const user = userEvent.setup();
    serveAs("admin");
    renderApp("/admin/users");
    await rowFor("eddy");
    await user.click(screen.getByRole("checkbox", { name: "Select eddy" }));
    expect(screen.getByText("1 account selected")).toBeInTheDocument();

    await user.click(
      within(screen.getByRole("table")).getByRole("button", { name: "Role" }),
    );
    await waitFor(() => {
      expect(lastListing().get("sort")).toBe("role");
    });
    expect(screen.queryByText("1 account selected")).toBeNull();
    expect(
      screen.getByRole("checkbox", { name: "Select eddy" }),
    ).not.toBeChecked();
  });
});

describe("adding accounts and ending drafts", () => {
  it("creates an account through the form and opens it", async () => {
    const created = vi.fn(() => ({
      user: { ...account("nora"), name: "bob" },
    }));
    serveAs("admin", {
      "/users": (path, init) =>
        init?.method === "POST" ? created() : listingFor(path),
    });
    renderApp("/admin/users");
    await rowFor("root");

    const form = createForm();
    await userEvent.type(within(form).getByLabelText("Login name"), "bob");
    await userEvent.type(within(form).getByLabelText("Password"), "hunter2");
    await userEvent.click(
      within(form).getByRole("button", { name: "Add user" }),
    );

    await waitFor(() => {
      expect(created).toHaveBeenCalled();
    });
    expect(sentBody("/users", "POST")).toMatchObject({
      name: "bob",
      password: "hunter2",
      role: "viewer",
    });
    expect(await screen.findByText("Added Nora (bob).")).toBeInTheDocument();
    await waitFor(() => {
      expect(apiMock).toHaveBeenCalledWith("/users/bob");
    });
  });

  it("keeps what was typed when the server refuses a new account", async () => {
    serveAs("admin", {
      "/users": (path, init) => {
        if (init?.method === "POST") {
          throw new ApiProblem(
            409,
            "conflict",
            "an account named 'bob' already exists",
          );
        }
        return listingFor(path);
      },
    });
    renderApp("/admin/users");
    await rowFor("root");

    const form = createForm();
    const nameField = within(form).getByLabelText("Login name");
    await userEvent.type(nameField, "bob");
    await userEvent.type(within(form).getByLabelText("Password"), "hunter2");
    await userEvent.click(
      within(form).getByRole("button", { name: "Add user" }),
    );

    expect(await screen.findByText(/already exists/i)).toBeInTheDocument();
    // The fix for a name in use is a different name, not typing it all again.
    expect(nameField).toHaveValue("bob");
  });

  it("resets a chosen Reflection level when the new account's role curates", async () => {
    serveAs("admin", {
      "/users": (path, init) =>
        init?.method === "POST" ? { user: account("eddy") } : listingFor(path),
    });
    renderApp("/admin/users");

    await rowFor("nora");
    const form = createForm();
    await userEvent.type(within(form).getByLabelText("Login name"), "kim");
    await userEvent.type(within(form).getByLabelText("Password"), "pw");
    await userEvent.selectOptions(
      within(form).getByLabelText("Reflection"),
      "contributor",
    );
    await userEvent.selectOptions(
      within(form).getByLabelText("Role"),
      "editor",
    );
    expect(within(form).getByLabelText("Reflection")).toHaveTextContent(
      "curator",
    );
    await userEvent.click(
      within(form).getByRole("button", { name: "Add user" }),
    );
    await waitFor(() => {
      expect(sentBody("/users", "POST")).toEqual({
        name: "kim",
        password: "pw",
        role: "editor",
      });
    });
  });

  it("adds an account at none with a Reflection level, never with nothing", async () => {
    serveAs("admin", {
      "/users": (path, init) =>
        init?.method === "POST" ? { user: account("nora") } : listingFor(path),
    });
    renderApp("/admin/users");

    await rowFor("nora");
    const form = createForm();
    await userEvent.type(within(form).getByLabelText("Login name"), "kim");
    await userEvent.type(within(form).getByLabelText("Password"), "pw");
    await userEvent.selectOptions(within(form).getByLabelText("Role"), "none");
    expect(within(form).getByLabelText("Reflection")).toHaveValue("reader");
    await userEvent.click(
      within(form).getByRole("button", { name: "Add user" }),
    );
    await waitFor(() => {
      expect(sentBody("/users", "POST")).toEqual({
        name: "kim",
        password: "pw",
        role: "none",
        reflection: "reader",
      });
    });
  });

  it("ends a removed account's drafts only once the name is typed twice", async () => {
    const user = userEvent.setup();
    serveAs("admin", {
      "/users/ada/drafts": () => ({
        account: "ada",
        domains: [{ domain: "team", discarded: 2, left: [] }],
      }),
    });
    renderApp("/admin/users");
    const end = await screen.findByRole("button", { name: "End these drafts" });
    expect(end).toHaveAttribute("aria-disabled", "true");

    await user.type(screen.getByLabelText("Removed account's name"), "ada");
    expect(end).toHaveAttribute("aria-disabled", "true");
    await user.type(screen.getByLabelText("Type the name again"), "adb");
    expect(end).toHaveAttribute("aria-disabled", "true");
    await user.clear(screen.getByLabelText("Type the name again"));
    await user.type(screen.getByLabelText("Type the name again"), "ada");
    expect(end).toHaveAttribute("aria-disabled", "false");
    end.focus();
    await user.keyboard("{Enter}");

    expect(await screen.findByText(/team: 2 ended/)).toBeVisible();
    // The fields are empty again, and the focus is still on the button.
    expect(end).toHaveAttribute("aria-disabled", "true");
    expect(end).toHaveFocus();
    expect(
      apiMock.mock.calls.some(
        ([sent, init]) =>
          sent === "/users/ada/drafts" && init?.method === "DELETE",
      ),
    ).toBe(true);
  });

  it("says what stayed when another instance hosts a domain or it failed half way", async () => {
    const user = userEvent.setup();
    serveAs("admin", {
      "/users/ada/drafts": () => ({
        account: "ada",
        domains: [
          {
            domain: "far",
            discarded: 1,
            left: [],
            not_hosted: true,
            where: "Another instance hosts this domain. Run this there",
          },
          { domain: "team", discarded: 3, left: [], error: "disk full" },
        ],
      }),
    });
    renderApp("/admin/users");
    await user.type(
      await screen.findByLabelText("Removed account's name"),
      "ada",
    );
    await user.type(screen.getByLabelText("Type the name again"), "ada");
    await user.click(screen.getByRole("button", { name: "End these drafts" }));
    const said = await screen.findByText(/team: 3 ended/);
    expect(said).toHaveAttribute("role", "alert");
    expect(said).toHaveTextContent("Another instance hosts this domain");
    expect(said).toHaveTextContent("disk full");
  });

  it("does not say a name holds no drafts when its kept texts could not be read", async () => {
    const user = userEvent.setup();
    serveAs("admin", {
      "/users/gone/drafts": () => ({
        account: "gone",
        domains: [],
        error: "the kept texts of domain 'team' could not be read",
      }),
    });
    renderApp("/admin/users");
    await user.type(
      await screen.findByLabelText("Removed account's name"),
      "gone",
    );
    await user.type(screen.getByLabelText("Type the name again"), "gone");
    await user.click(screen.getByRole("button", { name: "End these drafts" }));
    const said = await screen.findByText(/could not be read/);
    expect(said).toHaveAttribute("role", "alert");
    expect(screen.queryByText(/holds no drafts/)).toBeNull();
  });

  it("shows the server's refusal for a name with an account", async () => {
    const user = userEvent.setup();
    serveAs("admin", {
      "/users/eddy/drafts": () => {
        throw new ApiProblem(409, "conflict", "'eddy' is an account");
      },
    });
    renderApp("/admin/users");
    await user.type(
      await screen.findByLabelText("Removed account's name"),
      "eddy",
    );
    await user.type(screen.getByLabelText("Type the name again"), "eddy");
    await user.click(screen.getByRole("button", { name: "End these drafts" }));
    expect(await screen.findByText("'eddy' is an account")).toBeVisible();
  });
});

/** The group of the panel that holds a control, by the control's name. */
function partOf(control: HTMLElement): HTMLElement {
  const part =
    control.closest<HTMLElement>("[data-part]") ??
    control.closest<HTMLElement>("form");
  if (!part) throw new Error("the control is in no part");
  return part;
}

function refuse(status: number, sentence: string): never {
  throw new ApiProblem(status, "refused", sentence);
}

describe("the answer stands where the person asked", () => {
  it("a refused new account says so in its form", async () => {
    let status = 409;
    serveAs("admin", {
      "/users": (path, init) =>
        init?.method === "POST"
          ? refuse(status, "that account was refused")
          : listingFor(path),
    });
    renderApp("/admin/users");
    await rowFor("root");
    const form = createForm();
    const nameField = within(form).getByLabelText("Login name");
    const password = within(form).getByLabelText("Password");
    const add = within(form).getByRole("button", { name: "Add user" });
    await userEvent.type(nameField, "ada");
    await userEvent.type(password, "hunter2");
    await userEvent.click(add);

    expect(await within(form).findByRole("alert")).toHaveTextContent(
      "that account was refused",
    );
    expect(screen.getAllByRole("alert")).toHaveLength(1);
    expect(nameField).toHaveValue("ada");
    expect(password).toHaveValue("hunter2");
    // A 409 is about the name.
    await waitFor(() => {
      expect(nameField).toHaveFocus();
    });

    // Any other refusal names no field: the focus stays in the form.
    status = 422;
    await waitFor(() => {
      expect(add).not.toHaveAttribute("aria-disabled");
    });
    await userEvent.click(add);
    await waitFor(() => {
      expect(within(form).getByRole("alert")).toBeVisible();
      expect(add).not.toHaveAttribute("aria-disabled");
    });
    expect(nameField).not.toHaveFocus();
    expect(form).toContainElement(document.activeElement as HTMLElement);
  });

  it("Add user stays focused while it runs and sends once", async () => {
    let refuseNow = () => {};
    let sent = 0;
    serveAs("admin", {
      "/users": (path, init) => {
        if (init?.method !== "POST") {
          return listingFor(path);
        }
        sent += 1;
        return new Promise((_resolve, reject) => {
          refuseNow = () => {
            reject(new ApiProblem(422, "refused", "that password is short"));
          };
        });
      },
    });
    renderApp("/admin/users");
    await rowFor("root");
    const form = createForm();
    const password = within(form).getByLabelText("Password");
    const add = within(form).getByRole("button", { name: "Add user" });
    await userEvent.type(within(form).getByLabelText("Login name"), "ada");
    await userEvent.type(password, "hunter2");
    add.focus();
    // Twice before the page is drawn again.
    act(() => {
      add.click();
      add.click();
    });
    await waitFor(() => {
      expect(add).toHaveAttribute("aria-disabled", "true");
    });
    // What is typed now would be lost with the answer.
    for (const label of ["Login name", "Display name", "Password"]) {
      expect(within(form).getByLabelText(label)).toHaveAttribute("readonly");
    }
    expect(add).toHaveFocus();
    await userEvent.keyboard("{Enter}");
    await userEvent.type(password, "{Enter}");
    expect(sent).toBe(1);

    act(refuseNow);
    await within(form).findByRole("alert");
    expect(add).not.toHaveAttribute("aria-disabled");
    await userEvent.click(add);
    expect(sent).toBe(2);
  });

  it("a refused end of drafts says so in its form", async () => {
    serveAs("admin", {
      "/users/eddy/drafts": () => refuse(409, "'eddy' is an account"),
    });
    renderApp("/admin/users");
    await rowFor("root");
    const form = screen.getByRole("region", {
      name: "End a removed account's drafts",
    });
    const nameField = within(form).getByLabelText("Removed account's name");
    const again = within(form).getByLabelText("Type the name again");
    await userEvent.type(nameField, "eddy");
    await userEvent.type(again, "eddy");
    await userEvent.click(
      within(form).getByRole("button", { name: "End these drafts" }),
    );

    expect(await within(form).findByRole("alert")).toHaveTextContent(
      "'eddy' is an account",
    );
    expect(nameField).toHaveValue("eddy");
    expect(again).toHaveValue("eddy");
    await waitFor(() => {
      expect(nameField).toHaveFocus();
    });
  });

  it("a new answer replaces the old one in its form and leaves the others", async () => {
    let refused = true;
    serveAs("admin", {
      "/users": (path, init) =>
        init?.method === "POST"
          ? refuse(409, "the name holds drafts")
          : listingFor(path),
      "/users/ada/drafts": () =>
        refused
          ? refuse(500, "the disk is full")
          : {
              account: "ada",
              domains: [{ domain: "eng", discarded: 2, left: [] }],
            },
    });
    renderApp("/admin/users");
    await rowFor("root");
    const form = createForm();
    await userEvent.type(within(form).getByLabelText("Login name"), "ada");
    await userEvent.type(within(form).getByLabelText("Password"), "hunter2");
    await userEvent.click(
      within(form).getByRole("button", { name: "Add user" }),
    );
    await within(form).findByRole("alert");

    const drafts = screen.getByRole("region", {
      name: "End a removed account's drafts",
    });
    const end = within(drafts).getByRole("button", {
      name: "End these drafts",
    });
    await userEvent.type(
      within(drafts).getByLabelText("Removed account's name"),
      "ada",
    );
    await userEvent.type(
      within(drafts).getByLabelText("Type the name again"),
      "ada",
    );
    await userEvent.click(end);
    await within(drafts).findByRole("alert");
    refused = false;
    await waitFor(() => {
      expect(end).toHaveAttribute("aria-disabled", "false");
    });
    await userEvent.click(end);

    expect(await within(drafts).findByRole("status")).toHaveTextContent(
      "eng: 2 ended",
    );
    expect(within(drafts).queryByRole("alert")).toBeNull();
    expect(within(form).getByRole("alert")).toHaveTextContent(
      "the name holds drafts",
    );
  });

  it("a refused bulk change says so next to the bar, and keeps the selection", async () => {
    const user = userEvent.setup();
    serveAs("admin", { "/users/bulk": () => refuse(422, "too many names") });
    renderApp("/admin/users");
    await rowFor("eddy");
    await user.click(screen.getByRole("checkbox", { name: "Select eddy" }));
    const bar = screen.getByRole("region", { name: "Selected accounts" });
    await user.click(within(bar).getByRole("button", { name: "Reactivate" }));
    await user.click(
      within(bar).getByRole("button", { name: "Reactivate 1 account" }),
    );

    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("too many names");
    const answer = bar.nextElementSibling;
    expect(answer).toContainElement(alert);
    expect(screen.getByRole("checkbox", { name: "Select eddy" })).toBeChecked();
    // It goes with the selection it was about.
    await user.click(
      within(bar).getByRole("button", { name: "Clear selection" }),
    );
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("a refused display name says so in its part and keeps what was typed", async () => {
    serveAs("admin", {
      "/users/eddy": () => refuse(422, "a display name is too long"),
    });
    renderApp("/admin/users/eddy");
    const panel = await panelFor("eddy");
    const field = within(panel).getByRole("textbox", {
      name: "Display name for eddy",
    });
    await userEvent.clear(field);
    await userEvent.type(field, "Edward");
    await userEvent.click(
      within(panel).getByRole("button", { name: "Save display for eddy" }),
    );

    expect(await within(partOf(field)).findByRole("alert")).toHaveTextContent(
      "a display name is too long",
    );
    await waitFor(() => {
      expect(
        within(panel).getByRole("heading", { name: "Eddy" }),
      ).toBeInTheDocument();
    });
    expect(field).toHaveValue("Edward");
    expect(field).toHaveFocus();
    expect(
      within(panel).getByRole("button", { name: "Save display for eddy" }),
    ).toBeEnabled();
  });

  it("a refused role, state and write list each say so in their own part", async () => {
    serveAs("admin", {
      "/users/nora": (_path, init) =>
        refuse(
          409,
          typeof init?.body === "string" && init.body.includes("disabled")
            ? "the state was refused"
            : "the role was refused",
        ),
      "/users/nora/writes": () => refuse(422, "'a/b' is no domain name"),
    });
    renderApp("/admin/users/nora");
    const panel = await panelFor("nora");
    const role = within(panel).getByRole("combobox", { name: "Role for nora" });
    await userEvent.selectOptions(role, "admin");
    expect(await within(partOf(role)).findByRole("alert")).toHaveTextContent(
      "the role was refused",
    );
    const state = within(panel).getByRole("button", {
      name: "Deactivate nora",
    });
    await userEvent.click(state);
    await userEvent.click(
      within(panel).getByRole("button", {
        name: "Confirm deactivate of nora",
      }),
    );
    expect(await within(partOf(state)).findByRole("alert")).toHaveTextContent(
      "the state was refused",
    );
    const list = await within(panel).findByRole("textbox", {
      name: "Write list for nora",
    });
    await userEvent.type(list, "a/b");
    await userEvent.click(
      within(panel).getByRole("button", { name: "Save write list for nora" }),
    );
    expect(await within(partOf(list)).findByRole("alert")).toHaveTextContent(
      "'a/b' is no domain name",
    );
    expect(list).toHaveValue("a/b");
    expect(list).toHaveFocus();
    // The answers of the other parts stay.
    expect(within(partOf(role)).getByRole("alert")).toBeVisible();
    expect(within(partOf(state)).getByRole("alert")).toBeVisible();
  });

  it("a refused password keeps its form, and Cancel and Set password give the focus back", async () => {
    let refused = true;
    serveAs("admin", {
      "/users/eddy/password": () =>
        refused
          ? refuse(422, "the password is too short")
          : { user: account("eddy") },
    });
    renderApp("/admin/users/eddy");
    const panel = await panelFor("eddy");
    const open = () =>
      within(panel).getByRole("button", { name: "Reset password" });
    await userEvent.click(open());
    await userEvent.click(
      within(panel).getByRole("button", {
        name: "Cancel the password reset for eddy",
      }),
    );
    expect(open()).toHaveFocus();

    await userEvent.click(open());
    await userEvent.keyboard("{Escape}");
    expect(open()).toHaveFocus();

    await userEvent.click(open());
    const field = within(panel).getByLabelText("New password for eddy");
    await userEvent.type(field, "short");
    await userEvent.click(
      within(panel).getByRole("button", { name: "Set password for eddy" }),
    );
    expect(await within(partOf(field)).findByRole("alert")).toHaveTextContent(
      "the password is too short",
    );
    expect(field).toHaveValue("short");
    await waitFor(() => {
      expect(field).toHaveFocus();
    });

    // Cancel takes the refusal along with what was typed.
    await userEvent.click(
      within(panel).getByRole("button", {
        name: "Cancel the password reset for eddy",
      }),
    );
    expect(within(panel).queryByRole("alert")).toBeNull();

    refused = false;
    await userEvent.click(open());
    await userEvent.type(
      within(panel).getByLabelText("New password for eddy"),
      "long enough now",
    );
    await userEvent.click(
      within(panel).getByRole("button", { name: "Set password for eddy" }),
    );
    await waitFor(() => {
      expect(open()).toHaveFocus();
    });
    expect(within(partOf(open())).getByRole("status")).toHaveTextContent(
      "Replaced the password for Eddy (eddy).",
    );
    expect(within(panel).queryByRole("alert")).toBeNull();
  });

  it("a refused delete says so beside its button", async () => {
    serveAs("admin", {
      "/users/eddy": () => refuse(409, "the account owns a domain"),
    });
    renderApp("/admin/users/eddy");
    const panel = await panelFor("eddy");
    const trigger = within(panel).getByRole("button", { name: "Delete eddy" });
    await userEvent.click(trigger);
    await userEvent.click(
      within(panel).getByRole("button", { name: "Confirm delete of eddy" }),
    );
    expect(await within(partOf(trigger)).findByRole("alert")).toHaveTextContent(
      "the account owns a domain",
    );
    expect(trigger).toHaveFocus();
  });

  it("deleting an account says so above the list, with the focus beside it", async () => {
    let gone = false;
    serveAs("admin", {
      "/users": () => {
        const users = accounts().filter((row) => !gone || row.name !== "eddy");
        return { users, total: users.length };
      },
      "/users/eddy": () => {
        gone = true;
      },
    });
    renderApp("/admin/users");
    const panel = await openFromRow("eddy");
    await userEvent.click(
      within(panel).getByRole("button", { name: "Delete eddy" }),
    );
    await userEvent.click(
      within(panel).getByRole("button", { name: "Confirm delete of eddy" }),
    );
    const said = await screen.findByText("Deleted Eddy (eddy).");
    expect(said).toHaveAttribute("role", "status");
    expect(
      said.compareDocumentPosition(screen.getByRole("table")) &
        Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
    // Not on the row, which is about to go or gone already.
    await waitFor(() => {
      expect(screen.getByRole("heading", { name: "Users" })).toHaveFocus();
    });
    expect(
      within(screen.getByRole("table")).queryByRole("link", { name: "eddy" }),
    ).toBeNull();

    // It is about the list: opening another account takes it away.
    await openFromRow("nora");
    expect(screen.queryByText("Deleted Eddy (eddy).")).toBeNull();
  });

  it("an added account is said in the panel it opens, and only that once", async () => {
    const users = accounts();
    serveAs("admin", {
      "/users": (path, init) => {
        if (init?.method !== "POST") return listingFor(path, users);
        const made = { ...account("nora"), name: "ada", display: "Ada" };
        users.push(made);
        return { user: made };
      },
      "/users/ada": () => ({ user: users.at(-1), writes: null, drafts: [] }),
    });
    renderApp("/admin/users");
    await rowFor("root");
    const form = createForm();
    await userEvent.type(within(form).getByLabelText("Login name"), "ada");
    await userEvent.type(within(form).getByLabelText("Password"), "hunter2");
    await userEvent.click(
      within(form).getByRole("button", { name: "Add user" }),
    );
    const panel = await panelFor("ada");
    expect(within(panel).getByText("Added Ada (ada).")).toHaveAttribute(
      "role",
      "status",
    );
    await openFromRow("eddy");
    expect(screen.queryByText("Added Ada (ada).")).toBeNull();
    await openFromRow("ada");
    expect(screen.queryByText("Added Ada (ada).")).toBeNull();
  });

  it("a late answer names its person and stays out of the panel of another", async () => {
    let answer: () => void = () => undefined;
    serveAs("admin", {
      "/users/eddy/password": () =>
        new Promise((_resolve, reject) => {
          answer = () => {
            reject(new ApiProblem(422, "refused", "the password is too short"));
          };
        }),
    });
    renderApp("/admin/users/eddy");
    const eddy = await panelFor("eddy");
    await userEvent.click(
      within(eddy).getByRole("button", { name: "Reset password" }),
    );
    await userEvent.type(
      within(eddy).getByLabelText("New password for eddy"),
      "short",
    );
    await userEvent.click(
      within(eddy).getByRole("button", { name: "Set password for eddy" }),
    );
    const nora = await openFromRow("nora");
    act(() => {
      answer();
    });
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("Eddy (eddy): the password is too short");
    expect(nora).not.toContainElement(alert);
  });

  it("a delete that is answered late does not close the panel of another", async () => {
    let answer: () => void = () => undefined;
    serveAs("admin", {
      "/users/eddy": () =>
        new Promise<void>((resolve) => {
          answer = resolve;
        }),
    });
    renderApp("/admin/users/eddy");
    const eddy = await panelFor("eddy");
    await userEvent.click(
      within(eddy).getByRole("button", { name: "Delete eddy" }),
    );
    await userEvent.click(
      within(eddy).getByRole("button", { name: "Confirm delete of eddy" }),
    );
    await openFromRow("nora");
    act(() => {
      answer();
    });
    expect(await screen.findByText("Deleted Eddy (eddy).")).toBeVisible();
    expect(
      screen.getByRole("combobox", { name: "Role for nora" }),
    ).toBeInTheDocument();
  });
});

/** An answer that waits until the test gives it. */
function held() {
  const waiting: { resolve: (value: unknown) => void; fail: () => void }[] = [];
  return {
    answer: () =>
      new Promise((resolve, reject) => {
        waiting.push({
          resolve,
          fail: () => {
            reject(new ApiProblem(422, "refused", "that was refused"));
          },
        });
      }),
    give: (value?: unknown) => {
      act(() => {
        waiting.shift()?.resolve(value);
      });
    },
    refuse: () => {
      act(() => {
        waiting.shift()?.fail();
      });
    },
  };
}

/** Read again what is on the screen, as a return to the window does. */
function readAgain() {
  act(() => {
    focusManager.setFocused(false);
    focusManager.setFocused(true);
    focusManager.setFocused(undefined);
  });
}

describe("a late answer stays with what it is about", () => {
  async function submitAda() {
    const form = createForm();
    await userEvent.type(within(form).getByLabelText("Login name"), "ada");
    await userEvent.type(within(form).getByLabelText("Password"), "hunter2");
    await userEvent.click(
      within(form).getByRole("button", { name: "Add user" }),
    );
  }
  const ada = { user: { ...account("nora"), name: "ada", display: "Ada" } };

  it("an account that is added late does not close the panel of another", async () => {
    const post = held();
    serveAs("admin", {
      "/users": (path, init) =>
        init?.method === "POST" ? post.answer() : listingFor(path),
    });
    renderApp("/admin/users");
    await rowFor("root");
    await submitAda();
    const nora = await openFromRow("nora");
    const field = within(nora).getByRole("textbox", {
      name: "Display name for nora",
    });
    await userEvent.type(field, " typed");
    post.give(ada);

    expect(await screen.findByText("Added Ada (ada).")).toBeVisible();
    expect(nora).toBeInTheDocument();
    expect(field).toHaveValue("Nora typed");
    expect(field).toHaveFocus();
    expect(nora).not.toContainElement(screen.getByText("Added Ada (ada)."));
  });

  it("nor does it open for somebody who opened another and came back", async () => {
    const post = held();
    serveAs("admin", {
      "/users": (path, init) =>
        init?.method === "POST" ? post.answer() : listingFor(path),
    });
    renderApp("/admin/users");
    await rowFor("root");
    await submitAda();
    const nora = await openFromRow("nora");
    await userEvent.click(
      within(nora).getByRole("link", { name: "Back to users" }),
    );
    post.give(ada);
    expect(await screen.findByText("Added Ada (ada).")).toBeVisible();
    expect(screen.queryByRole("link", { name: "Back to users" })).toBeNull();
  });

  it("holds the password form while the password is sent, and says so", async () => {
    const post = held();
    serveAs("admin", { "/users/eddy/password": () => post.answer() });
    renderApp("/admin/users/eddy");
    const panel = await panelFor("eddy");
    await userEvent.click(
      within(panel).getByRole("button", { name: "Reset password" }),
    );
    const field = within(panel).getByLabelText("New password for eddy");
    await userEvent.type(field, "first password");
    const set = within(panel).getByRole("button", {
      name: "Set password for eddy",
    });
    await userEvent.click(set);

    expect(
      await within(panel).findByText("Setting the password..."),
    ).toHaveAttribute("role", "status");
    const cancel = within(panel).getByRole("button", {
      name: "Cancel the password reset for eddy",
    });
    expect(cancel).toHaveAttribute("aria-disabled", "true");
    expect(set).toHaveAttribute("aria-disabled", "true");
    await userEvent.click(cancel);
    await userEvent.type(field, " more");
    await userEvent.click(set);
    expect(field).toHaveValue("first password");
    expect(
      apiMock.mock.calls.filter(([path]) => path === "/users/eddy/password"),
    ).toHaveLength(1);

    post.give({ user: account("eddy") });
    await waitFor(() => {
      expect(
        within(panel).getByRole("button", { name: "Reset password" }),
      ).toHaveFocus();
    });
    expect(within(panel).queryByText("Setting the password...")).toBeNull();
    const said = within(panel).getByText(/Replaced the password/);

    // The next opening starts without the last answer.
    await userEvent.click(
      within(panel).getByRole("button", { name: "Reset password" }),
    );
    expect(said).not.toBeInTheDocument();
  });

  it("a refusal lets go of the password form again", async () => {
    const post = held();
    serveAs("admin", { "/users/eddy/password": () => post.answer() });
    renderApp("/admin/users/eddy");
    const panel = await panelFor("eddy");
    await userEvent.click(
      within(panel).getByRole("button", { name: "Reset password" }),
    );
    await userEvent.type(
      within(panel).getByLabelText("New password for eddy"),
      "short",
    );
    await userEvent.click(
      within(panel).getByRole("button", { name: "Set password for eddy" }),
    );
    post.refuse();
    await within(panel).findByRole("alert");
    const cancel = within(panel).getByRole("button", {
      name: "Cancel the password reset for eddy",
    });
    await waitFor(() => {
      expect(cancel).not.toHaveAttribute("aria-disabled", "true");
    });
    await userEvent.click(cancel);
    expect(within(panel).queryByRole("alert")).toBeNull();
  });

  async function reactivateEddy() {
    await userEvent.click(
      screen.getByRole("checkbox", { name: "Select eddy" }),
    );
    const bar = screen.getByRole("region", { name: "Selected accounts" });
    await userEvent.click(
      within(bar).getByRole("button", { name: "Reactivate" }),
    );
    await userEvent.click(
      within(bar).getByRole("button", { name: "Reactivate 1 account" }),
    );
  }

  it("a bulk refusal goes when another list is shown", async () => {
    serveAs("admin", { "/users/bulk": () => refuse(422, "too many names") });
    renderApp("/admin/users");
    await rowFor("eddy");
    await reactivateEddy();
    await screen.findByRole("alert");
    await userEvent.click(screen.getByRole("button", { name: "Display name" }));
    await waitFor(() => {
      expect(screen.queryByRole("alert")).toBeNull();
    });
  });

  it("a bulk refusal that comes after such a change is still said", async () => {
    const post = held();
    serveAs("admin", { "/users/bulk": () => post.answer() });
    renderApp("/admin/users");
    await rowFor("eddy");
    await reactivateEddy();
    await userEvent.click(screen.getByRole("button", { name: "Display name" }));
    await waitFor(() => {
      expect(lastListing().get("sort")).toBe("display");
    });
    post.refuse();
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "that was refused",
    );
  });

  it("a late delete moves the focus from the row it takes away", async () => {
    const del = held();
    let gone = false;
    serveAs("admin", {
      "/users": () => {
        const users = accounts().filter((row) => !gone || row.name !== "eddy");
        return { users, total: users.length };
      },
      "/users/eddy": () => del.answer(),
    });
    renderApp("/admin/users");
    const panel = await openFromRow("eddy");
    await userEvent.click(
      within(panel).getByRole("button", { name: "Delete eddy" }),
    );
    await userEvent.click(
      within(panel).getByRole("button", { name: "Confirm delete of eddy" }),
    );
    await userEvent.click(
      within(panel).getByRole("link", { name: "Back to users" }),
    );
    const row = within(await rowFor("eddy")).getByRole("link", {
      name: "eddy",
    });
    await waitFor(() => {
      expect(row).toHaveFocus();
    });
    gone = true;
    del.give();
    expect(await screen.findByText("Deleted Eddy (eddy).")).toBeVisible();
    await waitFor(() => {
      expect(row).not.toBeInTheDocument();
    });
    expect(screen.getByRole("heading", { name: "Users" })).toHaveFocus();
  });

  it("answers and typed text survive a list that changes or fails", async () => {
    let state: "same" | "changed" | "broken" = "same";
    serveAs(
      "admin",
      {
        "/users": (path, init) => {
          if (init?.method === "POST") refuse(409, "the name is taken");
          if (state === "broken") refuse(422, "the list is broken");
          return state === "changed"
            ? { users: accounts().slice(0, 2), total: 2 }
            : listingFor(path);
        },
        "/users/eddy": () => refuse(422, "a display name is too long"),
      },
      {
        eddy: () =>
          state === "broken"
            ? refuse(422, "the read is broken")
            : detailOf("eddy"),
      },
    );
    renderApp("/admin/users");
    await rowFor("nora");
    await submitAda();
    const form = createForm();
    await within(form).findByRole("alert");
    const panel = await openFromRow("eddy");
    const field = within(panel).getByRole("textbox", {
      name: "Display name for eddy",
    });
    await userEvent.clear(field);
    await userEvent.type(field, "Edward");
    await userEvent.click(
      within(panel).getByRole("button", { name: "Save display for eddy" }),
    );
    await within(partOf(field)).findByRole("alert");

    const survives = () => {
      expect(within(form).getByLabelText("Login name")).toHaveValue("ada");
      expect(within(form).getByRole("alert")).toHaveTextContent(
        "the name is taken",
      );
      expect(field).toHaveValue("Edward");
      expect(within(partOf(field)).getByRole("alert")).toHaveTextContent(
        "a display name is too long",
      );
    };
    state = "changed";
    readAgain();
    await waitFor(() => {
      expect(screen.queryByRole("link", { name: "nora" })).toBeNull();
    });
    survives();
    state = "broken";
    readAgain();
    await screen.findByText("the list is broken");
    await screen.findByText("the read is broken");
    survives();
  });
});

/** A read the server could not answer. */
function broken(): never {
  throw new ApiProblem(500, "internal", "the read failed");
}

/** Long enough for the one retry a 500 gets. */
const LATE = { timeout: 4000 };

describe("a typed password", () => {
  /** What the app keeps about every change it has sent. */
  function kept(): string {
    const mutations = built.client?.getMutationCache().getAll() ?? [];
    expect(mutations.length).toBeGreaterThan(0);
    return JSON.stringify(mutations);
  }

  it("of a new account never enters the mutation cache", async () => {
    const post = held();
    serveAs("admin", {
      "/users": (path, init) =>
        init?.method === "POST" ? post.answer() : listingFor(path),
    });
    renderApp("/admin/users");
    await rowFor("root");
    const form = createForm();
    await userEvent.type(within(form).getByLabelText("Login name"), "ada");
    await userEvent.type(within(form).getByLabelText("Password"), "hunter2");
    await userEvent.click(
      within(form).getByRole("button", { name: "Add user" }),
    );
    expect(sentBody("/users", "POST")).toMatchObject({
      name: "ada",
      password: "hunter2",
    });
    expect(kept()).not.toContain("hunter2");
    post.give({ user: { ...account("nora"), name: "ada", display: "Ada" } });
    await screen.findByText("Added Ada (ada).");
    expect(kept()).not.toContain("hunter2");
  });

  it("of a reset never enters the mutation cache", async () => {
    const post = held();
    serveAs("admin", { "/users/eddy/password": () => post.answer() });
    renderApp("/admin/users/eddy");
    const panel = await panelFor("eddy");
    await userEvent.click(
      within(panel).getByRole("button", { name: "Reset password" }),
    );
    await userEvent.type(
      within(panel).getByLabelText("New password for eddy"),
      "hunter2{Enter}",
    );
    expect(sentBody("/users/eddy/password", "POST")).toEqual({
      password: "hunter2",
    });
    expect(kept()).not.toContain("hunter2");
    post.give({ user: account("eddy") });
    await within(panel).findByText(/Replaced the password/);
    expect(kept()).not.toContain("hunter2");
  });
});

describe("an account list that could not be read", () => {
  it("does not say there are no accounts", async () => {
    let fail = false;
    serveAs("admin", {
      "/users": () => (fail ? broken() : { users: [], total: 0 }),
    });
    renderApp("/admin/users");
    await screen.findByText(/no accounts yet/i);

    fail = true;
    focusManager.setFocused(false);
    focusManager.setFocused(true);

    expect(await screen.findByRole("alert", {}, LATE)).toBeInTheDocument();
    expect(
      screen.queryByText(/no accounts yet|no account matches/i),
    ).toBeNull();
    focusManager.setFocused(undefined);
  }, 15000);
});
