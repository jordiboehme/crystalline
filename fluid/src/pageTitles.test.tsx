/**
 * Every top-level screen names its page: the tab, the history and a saved PDF
 * read `<page> - Fluid`, and a page with no title yet reads `Fluid`.
 */

import { screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { api, engramPath } from "./api/client";
import {
  answersFor,
  domainsResponse,
  meResponse,
  renderApp,
  userFixture,
} from "./test/harness";

vi.mock("./api/client", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./api/client")>();
  return { ...actual, api: vi.fn(), setCsrfToken: vi.fn() };
});

const apiMock = vi.mocked(api);

function serve(routes: Record<string, () => unknown> = {}) {
  apiMock.mockImplementation(
    answersFor({
      "/auth/me": () => meResponse({ user: userFixture() }),
      "/domains": domainsResponse,
      "/vocabulary": () => ({ tags: [], categories: [], relation_types: [] }),
      "/search": () => ({
        mode: "text",
        total: 0,
        page: 1,
        limit: 50,
        count: 0,
        hits: [],
      }),
      "/graph": () => ({ nodes: [], edges: [], truncated: false }),
      ...routes,
    }),
  );
}

function engram(title: string) {
  return {
    domain: "eng",
    permalink: "alpha",
    title,
    type: "engram",
    status: "stable",
    url: "crystalline://eng/alpha",
    content: "Text.",
    checksum: "abc",
    frontmatter: { engram_type: "engram", status: "stable", tags: [] },
    observations: [],
    relations: [],
    links: [],
  };
}

async function titled(expected: string) {
  await waitFor(() => {
    expect(document.title).toBe(expected);
  });
}

beforeEach(() => {
  apiMock.mockReset();
  document.title = "Fluid";
});

describe("page titles", () => {
  it("names Home", async () => {
    serve();
    renderApp("/");
    await titled("Home - Fluid");
  });

  it("names Search and the Graph", async () => {
    serve();
    const first = renderApp("/search?q=gamma");
    await titled("Search - Fluid");
    first.unmount();
    renderApp("/graph");
    await titled("Graph - Fluid");
  });

  it("names an engram by its title, keeping slashes and quotes as text", async () => {
    const title = `A/B "final" plan`;
    serve({ [engramPath("eng", "alpha")]: () => engram(title) });
    renderApp("/d/eng/e/alpha");
    await titled(`${title} - Fluid`);
  });

  it("says Not found for an engram that is not there", async () => {
    serve();
    renderApp("/d/eng/e/missing");
    await titled("Not found - Fluid");
  });

  it("says Not found for a domain that is not there", async () => {
    serve({ "/reflection/domains": () => ({ domains: [] }) });
    renderApp("/d/missing");
    await screen.findByRole("heading", { name: "Domain not found" });
    await titled("Not found - Fluid");
  });

  it("says Not found for a Reflection and for a page in it that are not there", async () => {
    serve({
      "/domains/eng/reflection": () => ({
        domain: "eng",
        enabled: true,
        state: "on",
        home: "local",
        home_url: null,
        right: "edit",
        engrams_visible: true,
        pending_engrams: [],
      }),
    });
    const first = renderApp("/d/missing/reflection");
    await screen.findByRole("heading", { name: "Domain not found" });
    await titled("Not found - Fluid");
    first.unmount();
    expect(document.title).toBe("Fluid");
    // Its chunk is compiled on the first import, which can outlast a find.
    await import("./screens/ReflectionPage");
    renderApp("/d/eng/reflection/guides/missing.md");
    await screen.findByRole("heading", { name: "Page not found" });
    await titled("Not found - Fluid");
  });

  it("says Not found for an address nothing answers", async () => {
    serve();
    renderApp("/no/such/page");
    await titled("Not found - Fluid");
  });

  it("names the domain home by the domain", async () => {
    serve({
      "/domains/eng/tree": () => ({
        domain: "eng",
        path: "/",
        folders: [],
        engrams: [],
      }),
      "/domains/eng/manifest": () => ({ domain: "eng", markdown: "" }),
    });
    renderApp("/d/eng/engrams");
    await titled("eng - Fluid");
  });

  it("says Not found for an admin screen a non-admin is refused", async () => {
    serve();
    renderApp("/users");
    await titled("Not found - Fluid");
  });

  it("names an account by its login name, and the list by Users", async () => {
    serve({
      "/auth/me": () => meResponse({ user: userFixture({ role: "admin" }) }),
    });
    const first = renderApp("/admin/users/ada");
    await titled("ada - Users - Fluid");
    first.unmount();
    renderApp("/admin/users");
    await titled("Users - Fluid");
  });
});
