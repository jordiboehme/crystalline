/**
 * One failure of the domain list, one announcement: by the sidebar while it
 * is an open column, by the page whenever it is not.
 */

import { screen, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { ApiProblem, api } from "../api/client";
import {
  answersFor,
  manifestSectionsResponse,
  meResponse,
  renderApp,
  userFixture,
} from "../test/harness";

vi.mock("../api/client", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../api/client")>();
  return { ...actual, api: vi.fn(), setCsrfToken: vi.fn() };
});

/** Long enough for the one retry a 500 gets. */
const LATE = { timeout: 4000 };

const PAGES = [
  ["Home", "/"],
  ["the domain page", "/d/eng/engrams"],
  ["the domain settings", "/d/eng/settings"],
  ["Search", "/search"],
  ["Maintenance", "/maintenance"],
  ["the invites", "/admin/invites"],
] as const;

beforeEach(() => {
  localStorage.clear();
  vi.mocked(api).mockImplementation(
    answersFor({
      "/auth/me": () => meResponse({ user: userFixture({ role: "admin" }) }),
      "/domains": () => {
        throw new ApiProblem(500, "internal", "the listing broke");
      },
      "/domains/eng/manifest": () => ({
        domain: "eng",
        markdown: "# Eng\n",
        sections: manifestSectionsResponse(),
      }),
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
      "/domains/eng/members": () => ({
        owner: null,
        visibility: "shared",
        members: [],
      }),
      "/vocabulary": () => ({ domain: "eng", tags: [] }),
    }),
  );
});

afterEach(() => {
  localStorage.clear();
});

/** What a failed listing says: the server's words, or the page's own. */
const FAILURE = /the listing broke|The domains could not be read/;

/** The alerts in `region` that are about the failed listing. */
function announcements(region: HTMLElement): HTMLElement[] {
  return within(region)
    .queryAllByRole("alert")
    .filter((alert) => FAILURE.test(alert.textContent));
}

describe("a failed domain list", () => {
  it.each(PAGES)(
    "is announced by %s when the sidebar is folded",
    async (_name, path) => {
      localStorage.setItem("fluid.nav", "rail");
      renderApp(path);
      const main = await screen.findByRole("main");
      await within(main).findByText(FAILURE, {}, LATE);
      expect(announcements(main)).toHaveLength(1);
      expect(announcements(document.body)).toHaveLength(1);
    },
    15000,
  );

  it.each(PAGES)(
    "is left to the open sidebar by %s",
    async (_name, path) => {
      renderApp(path);
      const main = await screen.findByRole("main");
      await within(main).findByText(FAILURE, {}, LATE);
      expect(announcements(main)).toHaveLength(0);
      expect(announcements(document.body)).toHaveLength(1);
    },
    15000,
  );
});
