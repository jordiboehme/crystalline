/**
 * The screen the app opens on: what this instance knows about, and what has
 * been learned lately.
 *
 * The cards are the answer to "what is in here", so what they say has to come
 * from the listing rather than from a guess: the count, the routing line the
 * MANIFEST carries, and a date that names which fact it is - the last thing
 * recorded, or, when nothing was, the last sync.
 */

import { focusManager } from "@tanstack/react-query";
import { screen, waitFor, within } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { ApiProblem, api } from "../api/client";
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

/** The activity payload, in the engine's own shape. */
function activityResponse() {
  return {
    timeframe: "7d",
    count: 1,
    engrams: [
      {
        domain: "eng",
        permalink: "notes/beta",
        title: "Beta",
        engram_type: "decision",
        status: "stable",
        tags: ["eng"],
        recorded_at: "2026-08-04",
      },
    ],
  };
}

function serve(routes: Record<string, () => unknown> = {}) {
  apiMock.mockImplementation(
    answersFor({
      "/auth/me": () => meResponse({ user: userFixture() }),
      "/domains": domainsResponse,
      "/activity": activityResponse,
      ...routes,
    }),
  );
}

/** The screen's own region, so the sidebar's domain links are out of scope. */
async function main() {
  return within(await screen.findByRole("main"));
}

beforeEach(() => {
  apiMock.mockReset();
  Reflect.deleteProperty(window, "matchMedia");
});

describe("the home screen", () => {
  it("gives every domain a card with its count and its routing line", async () => {
    serve();

    renderApp("/");

    const screenMain = await main();
    const card = await screenMain.findByRole("link", { name: "eng" });
    expect(card).toHaveAttribute("href", "/d/eng");
    expect(await screenMain.findByText("4 engrams")).toBeVisible();
    expect(
      await screenMain.findByText("Route here for eng questions."),
    ).toBeVisible();
    // What backs the domain is a fact about it, so it wears the same chip
    // every other fact in this app wears.
    expect(screenMain.getByText("file").className).toContain("slate");
  });

  it("badges a private domain's card and leaves a shared one plain", async () => {
    serve({
      "/domains": () => ({
        behavior: [],
        domains: [
          { name: "eng", kind: "file", engrams: 4, when_to_use: [] },
          {
            name: "lab",
            kind: "file",
            engrams: 2,
            private: true,
            when_to_use: [],
          },
        ],
      }),
    });

    renderApp("/");

    const screenMain = await main();
    const lab = (await screenMain.findByRole("link", { name: "lab" })).closest(
      "article",
    );
    expect(lab).toHaveTextContent("private");
    // A row that does not say it is private wears nothing, which is also what
    // a listing from a server that never heard of the field looks like.
    expect(
      (await screenMain.findByRole("link", { name: "eng" })).closest("article"),
    ).not.toHaveTextContent("private");
  });

  it("leaves the tagline to the screen that owns it", async () => {
    serve();

    renderApp("/");

    // Said once, on the way in. A subtitle repeating it under every visit is
    // the kind of line a reader stops seeing.
    await (await main()).findByRole("heading", { name: "Home", level: 1 });
    expect(screen.queryByText(/mind-meld/)).toBeNull();
  });

  it("dates a card by what was recorded, not by what was guessed", async () => {
    serve();

    renderApp("/");

    // The feed puts an engram in `eng` on 2026-08-04, so that is the card's
    // last activity. A domain the feed never mentions gets no invented date.
    expect(
      await (await main()).findByText("Last activity Aug 4, 2026"),
    ).toBeVisible();
  });

  it("lists what was recorded lately, linked to the engrams", async () => {
    serve();

    renderApp("/");

    const feed = await screen.findByRole("region", {
      name: /Recent activity/,
    });
    const entry = await within(feed).findByRole("link", { name: /Beta/ });
    expect(entry).toHaveAttribute("href", "/d/eng/e/notes/beta");
    expect(
      within(feed).getByText("Recorded in the last 7 days."),
    ).toBeVisible();
    expect(entry).toHaveTextContent("Aug 4, 2026");
  });

  it("says the feed is empty rather than showing an empty box", async () => {
    serve({
      "/activity": () => ({ timeframe: "7d", count: 0, engrams: [] }),
    });

    renderApp("/");

    expect(
      await screen.findByText("Nothing was recorded in the last 7 days."),
    ).toBeVisible();
    // An empty feed is a state with a way out of it: what fills it, and a
    // door into the first domain there is.
    expect(
      screen.getByText(
        "Activity appears as engrams are written, edited or verified.",
      ),
    ).toBeVisible();
    const feed = await screen.findByRole("region", { name: /Recent activity/ });
    expect(
      within(feed).getByRole("link", { name: "Start in eng" }),
    ).toHaveAttribute("href", "/d/eng");
  });

  it("breaks a long domain name and status in the feed", async () => {
    const name = "harbormasterlogbook".repeat(4).slice(0, 64);
    serve({
      "/activity": () => ({
        timeframe: "7d",
        count: 1,
        engrams: [
          {
            domain: name,
            permalink: "crane",
            title: "Crane check",
            status: "waitingforthetide".repeat(4),
            recorded_at: "2026-08-04",
          },
        ],
      }),
    });
    renderApp("/");
    const row = await (await main()).findByRole("link", { name: /Crane/ });
    expect(row).toHaveClass("wrap-anywhere");
    expect(within(row).getByText(name)).toBeVisible();
  });

  it("offers no door into a domain when there are none", async () => {
    serve({
      "/domains": () => ({ behavior: [], domains: [] }),
      "/activity": () => ({ timeframe: "7d", count: 0, engrams: [] }),
    });

    renderApp("/");

    await screen.findByText("Nothing was recorded in the last 7 days.");
    expect(screen.queryByRole("link", { name: /^Start in/ })).toBeNull();
  });

  it("says a failed domain listing once, with no loader and no empty list", async () => {
    serve({
      "/domains": () => {
        throw new ApiProblem(500, "internal", "the listing broke");
      },
    });

    renderApp("/");

    const body = await main();
    // Wide, the sidebar beside this screen is the one alert.
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("the listing broke");
    expect(screen.getAllByRole("alert")).toHaveLength(1);
    expect(body.queryByRole("alert")).toBeNull();
    await waitFor(() => {
      expect(
        screen.queryByRole("status", { name: "Loading domains" }),
      ).toBeNull();
    });
    expect(body.queryByText(/No domains are registered/)).toBeNull();
    expect(body.queryByRole("link", { name: /^Start in/ })).toBeNull();
  });

  it("makes the screen's own line the alert when the sidebar is a closed drawer", async () => {
    Object.defineProperty(window, "matchMedia", {
      configurable: true,
      value: (query: string) => ({
        matches: false,
        media: query,
        addEventListener: () => undefined,
        removeEventListener: () => undefined,
      }),
    });
    serve({
      "/domains": () => {
        throw new ApiProblem(500, "internal", "the listing broke");
      },
    });

    renderApp("/");

    const body = await main();
    expect(await body.findByRole("alert")).toHaveTextContent(
      "the listing broke",
    );
    expect(screen.getAllByRole("alert")).toHaveLength(1);
  });

  it("lists the domains from connected servers with a link to each server", async () => {
    serve({
      "/domains": () => ({
        ...domainsResponse(),
        mounted: [
          {
            name: "jordi-acme",
            source: "acme",
            source_url: "https://kb.acme.com",
            remote_name: "jordi",
            web_url: "https://kb.acme.com/d/jordi",
          },
        ],
      }),
    });
    renderApp("/");
    const section = await screen.findByRole("region", {
      name: "From connected servers",
    });
    const link = within(section).getByRole("link", {
      name: "jordi-acme on acme",
    });
    expect(link).toHaveAttribute("href", "https://kb.acme.com/d/jordi");
    expect(link).toHaveAttribute("target", "_blank");
    expect(link).toHaveAttribute("rel", "noopener noreferrer");
    expect(
      within(section).getByText(/opens on its server/),
    ).toBeInTheDocument();
  });

  it("shows no server section when nothing is connected", async () => {
    serve();
    renderApp("/");
    const home = await main();
    await home.findByRole("heading", { name: "Domains" });
    expect(
      home.queryByRole("region", { name: "From connected servers" }),
    ).not.toBeInTheDocument();
  });

  it("lists the domains a contributor works on, and never says the instance is empty", async () => {
    serve({
      "/domains": () => ({ behavior: [], domains: [] }),
      "/reflection/domains": () => ({
        domains: [
          {
            domain: "eng",
            state: "on",
            right: "edit",
            engrams_visible: false,
            home: "here",
            home_url: null,
            open_threads: 3,
          },
          {
            domain: "ops",
            state: "elsewhere",
            right: "read",
            engrams_visible: false,
            home: "elsewhere",
            home_url: "https://team.example.com",
            open_threads: 0,
          },
          {
            domain: "lab",
            state: "pending",
            right: "read",
            engrams_visible: false,
            home: null,
            home_url: null,
            open_threads: 0,
          },
        ],
      }),
    });
    renderApp("/");
    const section = await screen.findByRole("region", { name: "Reflection" });
    expect(within(section).getByRole("link", { name: "eng" })).toHaveAttribute(
      "href",
      "/d/eng/reflection",
    );
    expect(within(section).getByText("3 open threads")).toBeVisible();
    expect(
      within(section).getByRole("link", { name: "https://team.example.com" }),
    ).toBeVisible();
    // A Reflection that is not live yet says so instead of counting threads.
    expect(within(section).getByRole("link", { name: "lab" })).toHaveAttribute(
      "href",
      "/d/lab/reflection",
    );
    expect(within(section).getByText("Not open yet")).toBeVisible();
    // Nothing to list there, so no empty part above this one.
    expect(screen.queryByRole("region", { name: "Domains" })).toBeNull();
    expect(
      screen.queryByText("No domains are registered on this instance yet."),
    ).toBeNull();
  });

  it("keeps the Domains part while the Reflection listing is still out", async () => {
    let answer: (value: unknown) => void = () => undefined;
    const slow = new Promise((resolve) => {
      answer = resolve;
    });
    serve({
      "/domains": () => ({ behavior: [], domains: [] }),
      "/reflection/domains": () => slow,
    });
    renderApp("/");
    const body = await main();
    // The activity feed is there, so the empty listing has had its time too.
    await body.findByText("Beta");
    await waitFor(() => {
      expect(
        screen.queryByRole("status", { name: "Loading domains" }),
      ).toBeNull();
    });
    const part = body.getByRole("region", { name: "Domains" });
    const sentence = "No domains are registered on this instance yet.";
    expect(within(part).queryByText(sentence)).toBeNull();
    answer({ domains: [] });
    expect(await within(part).findByText(sentence)).toBeVisible();
    // The same part all along, not one that went and came back.
    expect(part).toBeInTheDocument();
  });

  it("keeps the Domains part for an admin, whose way to a new domain it holds", async () => {
    serve({
      "/auth/me": () => meResponse({ user: userFixture({ role: "admin" }) }),
      "/domains": () => ({ behavior: [], domains: [] }),
      "/reflection/domains": () => ({
        domains: [
          {
            domain: "eng",
            state: "on",
            right: "edit",
            engrams_visible: false,
            home: "here",
            home_url: null,
            open_threads: 0,
          },
        ],
      }),
    });
    renderApp("/");
    await screen.findByRole("region", { name: "Reflection" });
    expect(
      within(screen.getByRole("region", { name: "Domains" })).getByRole(
        "button",
        { name: "New domain" },
      ),
    ).toBeVisible();
  });

  it("says what a Reflection hosted by another instance, or without a home, is doing", async () => {
    serve({
      "/domains": () => ({ behavior: [], domains: [] }),
      "/reflection/domains": () => ({
        domains: [
          {
            domain: "a",
            state: "hosted_elsewhere",
            host_label: "node-2",
            right: "read",
            engrams_visible: false,
            home: null,
            home_url: null,
            open_threads: 0,
          },
          {
            domain: "b",
            state: "hosted_elsewhere",
            host_label: null,
            right: "read",
            engrams_visible: false,
            home: null,
            home_url: null,
            open_threads: 0,
          },
          {
            domain: "c",
            state: "homeless",
            right: "read",
            engrams_visible: false,
            home: null,
            home_url: null,
            open_threads: 0,
          },
        ],
      }),
    });
    renderApp("/");
    const section = await screen.findByRole("region", { name: "Reflection" });
    expect(
      within(section).getByText("Served by another instance: node-2"),
    ).toBeVisible();
    expect(
      within(section).getByText(
        "Being renamed. It opens again when the rename is done.",
      ),
    ).toBeVisible();
    expect(within(section).getAllByText("Not open yet")).toHaveLength(1);
  });

  it("leaves a domain whose engrams the caller reads out of the Reflection section", async () => {
    serve({
      "/reflection/domains": () => ({
        domains: [
          {
            domain: "eng",
            state: "on",
            right: "curate",
            engrams_visible: true,
            home: "here",
            home_url: null,
            open_threads: 1,
          },
        ],
      }),
    });
    renderApp("/");
    expect(
      await (await main()).findByRole("heading", { name: "Domains" }),
    ).toBeVisible();
    expect(screen.queryByRole("region", { name: "Reflection" })).toBeNull();
  });
});

describe("an instance with no domain while the Reflections are still read", () => {
  it("waits for them before it says there is none", async () => {
    let answer: (value: unknown) => void = () => undefined;
    serve({
      "/domains": () => ({ behavior: [], domains: [] }),
      "/reflection/domains": () =>
        new Promise((resolve) => {
          answer = resolve;
        }),
    });
    renderApp("/");
    const body = await main();
    await waitFor(() => {
      expect(
        body.queryByRole("status", { name: "Loading domains" }),
      ).toBeNull();
    });
    expect(body.queryByText(/No domains are registered/)).toBeNull();

    answer({ domains: [] });
    expect(
      await body.findByText("No domains are registered on this instance yet."),
    ).toBeVisible();
  });

  it("says it too when they could not be read", async () => {
    serve({
      "/domains": () => ({ behavior: [], domains: [] }),
      "/reflection/domains": () => {
        throw new ApiProblem(500, "internal", "the listing broke");
      },
    });
    renderApp("/");
    const body = await main();
    expect(
      await body.findByText(
        "No domains are registered on this instance yet.",
        {},
        { timeout: 4000 },
      ),
    ).toBeVisible();
  });
});

describe("a domain list that was empty and then could not be read", () => {
  it("claims no empty instance any longer", async () => {
    let fail = false;
    serve({
      "/domains": () => {
        if (fail) {
          throw new ApiProblem(500, "internal", "the listing broke");
        }
        return { behavior: [], domains: [] };
      },
    });
    renderApp("/");
    const body = await main();
    await body.findByText("No domains are registered on this instance yet.");

    fail = true;
    focusManager.setFocused(false);
    focusManager.setFocused(true);

    await waitFor(
      () => {
        expect(body.queryByText(/No domains are registered/)).toBeNull();
      },
      { timeout: 4000 },
    );
    focusManager.setFocused(undefined);
  }, 15000);
});
