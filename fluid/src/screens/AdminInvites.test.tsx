/**
 * Administration > Invites.
 *
 * Pinned: a link is made with the role, the private domain and its level,
 * the label and the life asked for, and is shown once with a copy button; a
 * relative link is completed with this page's origin and keeps the base
 * path the server put in it; the local-account choice is offered only when
 * the instance signs people in through an identity provider; the list shows
 * pending and used links, and revoked and expired ones under the filter; a
 * pending link is revoked only after the second press; the server's
 * sentence for a refused link is shown.
 */

import { focusManager } from "@tanstack/react-query";
import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { ApiProblem, api } from "../api/client";
import type { Invite, InviteSignIn } from "../api/model";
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

const apiMock = vi.mocked(api);

function invite(overrides: Partial<Invite>): Invite {
  return {
    id: 1,
    role: "viewer",
    domain: null,
    level: null,
    label: null,
    local_account: false,
    created_by: "root",
    created_at: "2026-11-20T10:00:00Z",
    expires_at: "2026-11-27T10:00:00Z",
    used_at: null,
    used_by: null,
    revoked_at: null,
    state: "pending",
    ...overrides,
  };
}

function invites(): Invite[] {
  return [
    invite({ id: 4, label: "for Pia", domain: "team", level: "editor" }),
    invite({
      id: 3,
      label: "for Nina",
      state: "used",
      used_at: "2026-11-21T09:00:00Z",
      used_by: "nina",
    }),
    invite({ id: 2, state: "revoked", revoked_at: "2026-11-21T09:00:00Z" }),
    invite({ id: 1, label: "old", state: "expired" }),
  ];
}

/** The listing with one shared and one private domain. */
function domains() {
  const listing = domainsResponse();
  return {
    ...listing,
    domains: [
      ...listing.domains,
      { ...listing.domains[0], name: "team", private: true },
    ],
  };
}

/** The app signed in as an admin, with the invites and `routes` served. */
function serve(signIn: InviteSignIn = "local", post?: Answer) {
  apiMock.mockImplementation(
    answersFor({
      "/auth/me": () =>
        meResponse({ user: userFixture({ name: "root", role: "admin" }) }),
      "/domains": domains,
      "/invites": (path, init) => {
        if (init?.method === "POST") {
          if (!post) throw new ApiProblem(404, "not found", "no stub");
          return post(path, init);
        }
        return { invites: invites(), sign_in: signIn };
      },
      "/invites/4": () => undefined,
    }),
  );
}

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

function made(link: string, relative: boolean): Answer {
  return () => ({
    invite: invite({ id: 9 }),
    token: "cin_secret",
    link,
    relative,
  });
}

/** One of the lists, by its heading. */
async function listFor(title: string): Promise<HTMLElement> {
  const heading = await screen.findByRole("heading", { level: 3, name: title });
  const section = heading.closest("section");
  if (!section) throw new Error(`no list ${title}`);
  return section;
}

beforeEach(() => {
  apiMock.mockReset();
});

describe("the invites page", () => {
  it("lists pending and used links, and the others under the filter", async () => {
    serve();
    renderApp("/admin/invites");

    const pending = await listFor("Pending");
    expect(pending).toHaveTextContent("for Pia");
    expect(pending).toHaveTextContent("editor in team");
    const used = await listFor("Used");
    expect(used).toHaveTextContent("for Nina");
    expect(used).toHaveTextContent("by nina");
    expect(screen.queryByText("link 2")).toBeNull();

    await userEvent.selectOptions(screen.getByLabelText("Show"), "revoked");
    expect(await listFor("Revoked")).toHaveTextContent("link 2");
    expect(screen.queryByRole("heading", { name: "Pending" })).toBeNull();
    await userEvent.selectOptions(screen.getByLabelText("Show"), "expired");
    expect(await listFor("Expired")).toHaveTextContent("old");
  });

  it("says who made a link under its name on a phone, and the time under the day", async () => {
    serve();
    renderApp("/admin/invites");
    const pending = await listFor("Pending");
    expect(
      within(pending).getByRole("columnheader", { name: "Made by" }),
    ).toHaveClass("max-sm:hidden");
    const [name, , madeBy, expires] = within(pending).getAllByRole("cell");
    expect(madeBy).toHaveClass("max-sm:hidden", "wrap-anywhere");
    // One of the two is drawn at any width, so it is read once.
    expect(name?.lastElementChild).toHaveTextContent(
      `by ${madeBy?.textContent ?? "nobody"}`,
    );
    expect(name?.lastElementChild).toHaveClass("sm:hidden");
    const [day, time] = expires?.querySelectorAll("span span") ?? [];
    expect(expires?.firstElementChild).toHaveClass("whitespace-nowrap");
    expect(day).toHaveTextContent(/^\d{4}-\d\d-\d\d$/);
    expect(time).toHaveTextContent(/^\d\d:\d\d$/);
    expect(time).toHaveClass("@max-lg:block");
    const used = await listFor("Used");
    const usedBy = within(used).getAllByText(/^by/)[1];
    expect(usedBy).toHaveTextContent("by nina");
    expect(usedBy).toHaveClass("wrap-anywhere");
  });

  it("makes a link for a private domain and shows it once", async () => {
    const writeText = vi.fn<(text: string) => Promise<void>>(() =>
      Promise.resolve(),
    );
    Object.defineProperty(navigator, "clipboard", {
      value: { writeText },
      configurable: true,
    });
    serve(
      "local",
      made("https://kb.example.com/crystalline/invite#cin_secret", false),
    );
    renderApp("/admin/invites");

    await listFor("Pending");
    const domain = screen.getByLabelText("Domain");
    // Only the private domain can be invited into.
    expect(
      within(domain)
        .getAllByRole("option")
        .map((option) => option.textContent),
    ).toEqual(["No domain", "team"]);
    await userEvent.selectOptions(screen.getByLabelText("Role"), "none");
    await userEvent.selectOptions(domain, "team");
    await userEvent.selectOptions(
      screen.getByLabelText("Level in team"),
      "manager",
    );
    await userEvent.type(screen.getByLabelText("Label"), "for Ida");
    const days = screen.getByLabelText("Expires in days");
    await userEvent.clear(days);
    await userEvent.type(days, "3");
    await userEvent.click(screen.getByRole("button", { name: "Make link" }));

    const shown = await screen.findByRole("group", { name: "Invite link" });
    expect(sentBody("/invites", "POST")).toEqual({
      role: "none",
      domain: "team",
      level: "manager",
      label: "for Ida",
      expires_in_days: 3,
      local_account: false,
    });
    expect(within(shown).getByLabelText("Invite link")).toHaveValue(
      "https://kb.example.com/crystalline/invite#cin_secret",
    );
    expect(shown).toHaveTextContent("It is not shown again.");
    await userEvent.click(
      within(shown).getByRole("button", { name: "Copy the invite link" }),
    );
    expect(writeText).toHaveBeenCalledWith(
      "https://kb.example.com/crystalline/invite#cin_secret",
    );
    await userEvent.click(within(shown).getByRole("button", { name: "Done" }));
    expect(screen.queryByDisplayValue(/cin_secret/)).toBeNull();
  });

  it("keeps the label that was sent until the answer", async () => {
    serve("local", () => new Promise<never>(() => {}));
    renderApp("/admin/invites");
    await listFor("Pending");
    const label = screen.getByLabelText("Label");
    await userEvent.type(label, "for Ida{Enter}");
    await waitFor(() => {
      expect(label).toHaveAttribute("readonly");
    });
  });

  it("completes a relative link with this page's origin", async () => {
    serve("local", made("/crystalline/invite#cin_secret", true));
    renderApp("/admin/invites");

    await listFor("Pending");
    await userEvent.click(screen.getByRole("button", { name: "Make link" }));
    expect(
      await screen.findByDisplayValue(
        `${window.location.origin}/crystalline/invite#cin_secret`,
      ),
    ).toBeInTheDocument();
    expect(sentBody("/invites", "POST")).toEqual({
      role: "viewer",
      domain: null,
      level: null,
      label: null,
      expires_in_days: 7,
      local_account: false,
    });
  });

  it("offers a local account only where an identity provider signs people in", async () => {
    serve("local");
    renderApp("/admin/invites");
    await listFor("Pending");
    expect(
      screen.queryByLabelText(/Allow a local account/),
    ).not.toBeInTheDocument();
  });

  it("sends the local-account choice behind a proxy", async () => {
    serve("proxy", made("/invite#cin_secret", true));
    renderApp("/admin/invites");
    await listFor("Pending");
    await userEvent.click(
      await screen.findByLabelText(/Allow a local account/),
    );
    await userEvent.click(screen.getByRole("button", { name: "Make link" }));
    await screen.findByRole("group", { name: "Invite link" });
    expect(sentBody("/invites", "POST")).toMatchObject({
      local_account: true,
    });
  });

  it("shows the server's sentence when a link is refused", async () => {
    const sentence = "pending invite links reached the account limit";
    serve("local", () => {
      throw new ApiProblem(409, "Conflict", sentence);
    });
    renderApp("/admin/invites");
    await listFor("Pending");
    await userEvent.click(screen.getByRole("button", { name: "Make link" }));
    expect(await screen.findByRole("alert")).toHaveTextContent(sentence);
    expect(screen.queryByRole("group", { name: "Invite link" })).toBeNull();
  });

  it("revokes a pending link only after the second press", async () => {
    serve();
    renderApp("/admin/invites");

    const pending = await listFor("Pending");
    await userEvent.click(
      within(pending).getByRole("button", { name: "Revoke for Pia (link 4)" }),
    );
    expect(sent("/invites/4", "DELETE")).toBe(false);
    // A used link offers no revoke.
    expect(
      within(await listFor("Used")).queryByRole("button", { name: /Revoke/ }),
    ).toBeNull();
    await userEvent.click(
      within(pending).getByRole("button", { name: "Confirm revoke of link 4" }),
    );
    await waitFor(() => {
      expect(sent("/invites/4", "DELETE")).toBe(true);
    });
    expect(await screen.findByRole("status")).toHaveTextContent(
      "Revoked for Pia.",
    );
    // The row and its buttons are gone: the focus goes to the list's
    // heading, not to the page body.
    await waitFor(() => {
      expect(
        screen.getByRole("heading", { name: "Invite links" }),
      ).toHaveFocus();
    });
  });

  it("leaves the focus in the question of another link when a revoke answers", async () => {
    let listed = [
      invite({ id: 4, label: "for Pia" }),
      invite({ id: 5, label: "for Ada" }),
    ];
    const held = heldAnswer();
    apiMock.mockImplementation(
      answersFor({
        "/auth/me": () =>
          meResponse({ user: userFixture({ name: "root", role: "admin" }) }),
        "/domains": domains,
        "/invites": () => ({ invites: listed, sign_in: "local" }),
        "/invites/4": async () => {
          await held.answer;
          listed = listed.filter((one) => one.id !== 4);
        },
      }),
    );
    renderApp("/admin/invites");
    const pending = await listFor("Pending");
    for (const name of [
      "Revoke for Pia (link 4)",
      "Confirm revoke of link 4",
      "Revoke for Ada (link 5)",
    ]) {
      await userEvent.click(within(pending).getByRole("button", { name }));
    }
    held.release();
    await screen.findByText("Revoked for Pia.");
    expect(
      within(pending).getByRole("button", { name: "Confirm revoke of link 5" }),
    ).toHaveFocus();
  });

  it("shows only the link being revoked as pending", async () => {
    apiMock.mockImplementation(
      answersFor({
        "/auth/me": () =>
          meResponse({ user: userFixture({ name: "root", role: "admin" }) }),
        "/domains": domains,
        "/invites": () => ({
          invites: [
            invite({ id: 4, label: "a" }),
            invite({ id: 5, label: "b" }),
          ],
          sign_in: "local",
        }),
        "/invites/4": () => new Promise(() => undefined),
      }),
    );
    renderApp("/admin/invites");

    const pending = await listFor("Pending");
    await userEvent.click(
      within(pending).getByRole("button", { name: "Revoke a (link 4)" }),
    );
    await userEvent.click(
      within(pending).getByRole("button", { name: "Confirm revoke of link 4" }),
    );
    await waitFor(() => {
      expect(
        within(pending).getByRole("button", { name: "Revoke a (link 4)" }),
      ).toHaveAttribute("aria-disabled", "true");
    });
    expect(
      within(pending).getByRole("button", { name: "Revoke b (link 5)" }),
    ).toHaveAttribute("aria-disabled", "false");
  });
});

describe("the answer stands where the person asked", () => {
  it("a refused invite link says so in its form", async () => {
    serve("local", () => {
      throw new ApiProblem(409, "Conflict", "the account limit is reached");
    });
    renderApp("/admin/invites");
    await listFor("Pending");
    const form = screen.getByRole("region", { name: "Make an invite link" });
    const label = within(form).getByLabelText("Label");
    await userEvent.type(label, "for ada");
    const make = within(form).getByRole("button", { name: "Make link" });
    await userEvent.click(make);
    expect(await within(form).findByRole("alert")).toHaveTextContent(
      "the account limit is reached",
    );
    expect(label).toHaveValue("for ada");
    expect(make).toHaveFocus();
  });

  it("a new link is shown with the form, and Done gives the focus back", async () => {
    serve("local", made("/invite#cin_secret", true));
    renderApp("/admin/invites");
    await listFor("Pending");
    const form = screen.getByRole("region", { name: "Make an invite link" });
    const make = within(form).getByRole("button", { name: "Make link" });
    await userEvent.click(make);
    await within(form).findByRole("group", { name: "Invite link" });
    expect(within(form).getByText("Made an invite link.")).toBeVisible();
    await userEvent.click(within(form).getByRole("button", { name: "Done" }));
    expect(make).toHaveFocus();
    expect(screen.queryByText("Made an invite link.")).toBeNull();
  });

  it("a refused revoke says so under its row, a done one above the lists", async () => {
    let refused = true;
    apiMock.mockImplementation(
      answersFor({
        "/auth/me": () =>
          meResponse({ user: userFixture({ name: "root", role: "admin" }) }),
        "/domains": domains,
        "/invites": () => ({
          invites: invites().filter((row) => refused || row.id !== 4),
          sign_in: "local",
        }),
        "/invites/4": () => {
          if (refused)
            throw new ApiProblem(500, "internal", "the disk is full");
          return undefined;
        },
      }),
    );
    renderApp("/admin/invites");
    const pending = await listFor("Pending");
    const revoke = within(pending).getByRole("button", {
      name: "Revoke for Pia (link 4)",
    });
    await userEvent.click(revoke);
    await userEvent.click(
      within(pending).getByRole("button", { name: "Confirm revoke of link 4" }),
    );
    const alert = await within(pending).findByRole("alert");
    expect(alert).toHaveTextContent("the disk is full");
    expect(revoke.closest("tr")?.nextElementSibling).toContainElement(alert);

    refused = false;
    await userEvent.click(revoke);
    await userEvent.click(
      within(pending).getByRole("button", { name: "Confirm revoke of link 4" }),
    );
    const list = screen.getByRole("region", { name: "Invite links" });
    const said = await within(list).findByText("Revoked for Pia.");
    expect(screen.queryByRole("alert")).toBeNull();
    // The row is gone and the answer is still there, before the lists.
    await screen.findByText("No pending links.");
    expect(
      said.compareDocumentPosition(await listFor("Pending")) &
        Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
  });
});

describe("a shown link and an answer stay with what they are about", () => {
  /** A server that keeps its links, with switches for what goes wrong. */
  function live() {
    const state = {
      rows: invites(),
      broken: false,
      refuse: false,
      next: 10,
      revoke: (): unknown => undefined,
    };
    const drop = (id: number) => async () => {
      await state.revoke();
      state.rows = state.rows.filter((row) => row.id !== id);
    };
    apiMock.mockImplementation(
      answersFor({
        "/auth/me": () =>
          meResponse({ user: userFixture({ name: "root", role: "admin" }) }),
        "/domains": domains,
        "/invites": (_path, init) => {
          if (init?.method === "POST") {
            if (state.refuse) {
              throw new ApiProblem(409, "Conflict", "the limit is reached");
            }
            const id = state.next++;
            const { label } = JSON.parse(init.body as string) as {
              label: string | null;
            };
            const row = invite({ id, label });
            state.rows = [row, ...state.rows];
            return {
              invite: row,
              token: "x",
              link: `https://kb.example.com/invite#cin_${String(id)}`,
              relative: false,
            };
          }
          if (state.broken) {
            throw new ApiProblem(422, "broken", "the list is broken");
          }
          return { invites: state.rows, sign_in: "local" };
        },
        "/invites/4": drop(4),
        "/invites/10": drop(10),
      }),
    );
    return state;
  }

  function readAgain() {
    act(() => {
      focusManager.setFocused(false);
      focusManager.setFocused(true);
      focusManager.setFocused(undefined);
    });
  }

  async function revoke(name: string, id: number) {
    await userEvent.click(await screen.findByRole("button", { name }));
    await userEvent.click(
      screen.getByRole("button", {
        name: `Confirm revoke of link ${String(id)}`,
      }),
    );
  }

  it("two links stay apart, and a revoke or Done takes only its own", async () => {
    live();
    renderApp("/admin/invites");
    await listFor("Pending");
    const make = screen.getByRole("button", { name: "Make link" });
    await userEvent.click(make);
    await screen.findByDisplayValue(/cin_10/);
    await userEvent.click(make);
    await screen.findByDisplayValue(/cin_11/);
    const second = screen.getByRole("group", { name: "Invite link (link 11)" });
    expect(
      screen.getByRole("group", { name: "Invite link (link 10)" }),
    ).toBeVisible();
    await revoke("Revoke link 10", 10);
    await screen.findByText("Revoked link 10.");
    expect(screen.queryByDisplayValue(/cin_10/)).toBeNull();
    expect(screen.getByDisplayValue(/cin_11/)).toBeVisible();
    await userEvent.click(within(second).getByRole("button", { name: "Done" }));
    expect(screen.queryByDisplayValue(/cin_11/)).toBeNull();
  });

  it("Done leaves a refusal that came after the link", async () => {
    const state = live();
    renderApp("/admin/invites");
    await listFor("Pending");
    const make = screen.getByRole("button", { name: "Make link" });
    await userEvent.click(make);
    const shown = await screen.findByRole("group", { name: "Invite link" });
    state.refuse = true;
    await userEvent.click(make);
    await screen.findByRole("alert");
    await userEvent.click(within(shown).getByRole("button", { name: "Done" }));
    expect(screen.getByRole("alert")).toHaveTextContent("the limit is reached");
  });

  it("a refused revoke is said above the lists when its row is not shown", async () => {
    const state = live();
    let fail: () => void = () => undefined;
    state.revoke = () =>
      new Promise((_resolve, reject) => {
        fail = () => {
          reject(new ApiProblem(409, "Conflict", "it is used"));
        };
      });
    renderApp("/admin/invites");
    await revoke("Revoke for Pia (link 4)", 4);
    await userEvent.selectOptions(screen.getByLabelText("Show"), "revoked");
    act(() => {
      fail();
    });
    const list = screen.getByRole("region", { name: "Invite links" });
    expect(await within(list).findByRole("alert")).toHaveTextContent(
      "for Pia: it is used",
    );
  });

  it("two links with one label are told apart by their numbers", async () => {
    live();
    renderApp("/admin/invites");
    await listFor("Pending");
    const make = screen.getByRole("button", { name: "Make link" });
    for (const id of [10, 11]) {
      await userEvent.type(screen.getByLabelText("Label"), "for Pia");
      await userEvent.click(make);
      await screen.findByDisplayValue(new RegExp(`cin_${String(id)}`));
    }
    for (const id of [10, 11]) {
      const box = screen.getByRole("group", {
        name: `Invite link (for Pia, link ${String(id)})`,
      });
      expect(
        within(box).getByDisplayValue(new RegExp(`cin_${String(id)}`)),
      ).toBeVisible();
    }
  });

  it("a refused revoke goes when other links are shown", async () => {
    const state = live();
    state.revoke = () => {
      throw new ApiProblem(409, "Conflict", "the revoke was refused");
    };
    renderApp("/admin/invites");
    await revoke("Revoke for Pia (link 4)", 4);
    await screen.findByRole("alert");
    await userEvent.selectOptions(screen.getByLabelText("Show"), "revoked");
    expect(screen.queryByRole("alert")).toBeNull();
    await userEvent.selectOptions(screen.getByLabelText("Show"), "current");
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("links, answers and typed text survive a list that changes or fails", async () => {
    const state = live();
    state.revoke = () => {
      throw new ApiProblem(409, "Conflict", "the revoke was refused");
    };
    renderApp("/admin/invites");
    await listFor("Pending");
    await userEvent.click(screen.getByRole("button", { name: "Make link" }));
    await screen.findByDisplayValue(/cin_10/);
    await userEvent.type(screen.getByLabelText("Label"), "typed");
    await revoke("Revoke for Pia (link 4)", 4);
    await screen.findByRole("alert");
    const survives = () => {
      expect(screen.getByDisplayValue(/cin_10/)).toBeVisible();
      expect(screen.getByLabelText("Label")).toHaveValue("typed");
      expect(screen.getByText(/the revoke was refused/)).toBeVisible();
    };
    state.rows = [invite({ id: 30, label: "new" }), ...state.rows];
    readAgain();
    await screen.findByText("new");
    survives();
    // Its row goes away: the answer moves above the lists.
    state.rows = state.rows.filter((row) => row.id !== 4);
    readAgain();
    await waitFor(() => {
      expect(
        screen.queryByRole("button", { name: "Revoke for Pia (link 4)" }),
      ).toBeNull();
    });
    survives();
    state.broken = true;
    readAgain();
    await screen.findByText("the list is broken");
    survives();
  });
});

/** A read the server could not answer. */
function broken(): never {
  throw new ApiProblem(500, "internal", "the read failed");
}

/** Long enough for the one retry a 500 gets. */
const LATE = { timeout: 4000 };

describe("a failed read on the invites page", () => {
  function serveBroken(routes: Record<string, Answer>) {
    apiMock.mockImplementation(
      answersFor({
        "/auth/me": () =>
          meResponse({ user: userFixture({ name: "root", role: "admin" }) }),
        "/domains": domains,
        "/invites": () => ({ invites: [], sign_in: "local" }),
        ...routes,
      }),
    );
  }

  it("is not an empty list", async () => {
    serveBroken({ "/invites": broken });
    renderApp("/admin/invites");

    expect(await screen.findByRole("alert", {}, LATE)).toBeInTheDocument();
    expect(screen.queryByText("No pending links.")).toBeNull();
    expect(screen.queryByText("No link has been used yet.")).toBeNull();
  });

  it("says why no domain is on offer", async () => {
    serveBroken({ "/domains": broken });
    renderApp("/admin/invites");

    // In words only: the open sidebar has the alert (`sidebarState.test.tsx`).
    expect(
      await screen.findByText("The domains could not be read.", {}, LATE),
    ).not.toHaveAttribute("role");
  });
});
