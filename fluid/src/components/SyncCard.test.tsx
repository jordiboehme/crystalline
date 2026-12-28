/**
 * The team sync card, and the one thing a share surface cannot work out for
 * itself: what a reviewing domain is holding that no share would pick up.
 *
 * In review mode a write joins its author's own draft and never reaches the
 * folder the team shares, so `0 pending local changes` is true and reads as
 * "there is nothing here" over a pile of unshared work. The card says what this
 * session is holding, and - where the server sends it, which is its answer to
 * whether this caller may see it - who else is holding anything.
 *
 * Names and counts throughout. A draft is unshared by definition, so nothing
 * here ever draws a path or a line of somebody's text.
 */

import { screen, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { ApiProblem, api } from "../api/client";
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

/** The per-domain sync report, as the route flattens it. */
function syncResponse(overrides: Record<string, unknown> = {}) {
  return {
    domain: "eng",
    mode: "github",
    repo: "acme/eng",
    branch: "main",
    last_checked: "2026-09-10T09:00:00Z",
    local_changes: 0,
    open_proposals: [],
    declined_proposals: [],
    conflicts: [],
    behind: false,
    probe_error: null,
    connection: { connected: true },
    may_sync: true,
    ...overrides,
  };
}

function serve(routes: Record<string, Answer> = {}) {
  apiMock.mockImplementation(
    answersFor({
      "/auth/me": () =>
        meResponse({ user: userFixture({ name: "ada", role: "admin" }) }),
      "/domains": () => domainsResponse(),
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

describe("SyncCard", () => {
  beforeEach(() => {
    apiMock.mockReset();
  });

  it("shows a 404 that is not the server's own instead of no card", async () => {
    serve({
      "/domains/eng/sync": () => {
        throw new ApiProblem(
          404,
          "Not Found",
          "the proxy knows no such path",
          {},
          false,
        );
      },
    });
    renderApp("/d/eng");
    expect(
      await screen.findByText("the proxy knows no such path"),
    ).toBeVisible();
  });

  it("says what this session is holding and who else is drafting", async () => {
    serve({
      "/domains/eng/sync": () =>
        syncResponse({
          my_drafts: 2,
          drafts: [
            { actor: "ada", entries: 2 },
            { actor: "bo", entries: 1 },
          ],
        }),
    });
    renderApp("/d/eng");

    const region = await screen.findByRole("region", { name: "Team sync" });
    expect(
      await within(region).findByText(/2 draft changes of yours await sharing/),
    ).toBeInTheDocument();

    const table = within(region).getByRole("table", {
      name: "Drafts held here",
    });
    expect(within(table).getByText("ada")).toBeInTheDocument();
    expect(within(table).getByText("bo")).toBeInTheDocument();

    // The header says it too, and says it off the domain listing rather than
    // off this card's read, so a member who cannot reach the sync route still
    // gets it - pinned in `DomainHome.test.tsx`, where that listing is the
    // fixture.
    expect(screen.queryByText(/You have 2 draft changes here/)).toBeNull();
  });

  it("tells a caller their own count and nobody else's", async () => {
    serve({
      "/domains/eng/sync": () => syncResponse({ my_drafts: 1 }),
    });
    renderApp("/d/eng");

    const region = await screen.findByRole("region", { name: "Team sync" });
    expect(
      await within(region).findByText(/1 draft change of yours awaits sharing/),
    ).toBeInTheDocument();
    expect(
      within(region).queryByRole("table", { name: "Drafts held here" }),
    ).not.toBeInTheDocument();
  });

  it("says nothing about drafts on a domain that takes changes directly", async () => {
    serve({ "/domains/eng/sync": () => syncResponse() });
    renderApp("/d/eng");

    const region = await screen.findByRole("region", { name: "Team sync" });
    expect(
      await within(region).findByText(/pending local changes/),
    ).toBeInTheDocument();
    expect(within(region).queryByText(/draft/)).not.toBeInTheDocument();
    expect(screen.queryByText(/draft changes here/)).not.toBeInTheDocument();
  });

  describe("Sync now and the schedule", () => {
    afterEach(() => {
      vi.useRealTimers();
    });

    it("draws Sync now only for a caller who may sync", async () => {
      serve({ "/domains/eng/sync": () => syncResponse({ may_sync: true }) });
      const { unmount } = renderApp("/d/eng");
      const region = await screen.findByRole("region", { name: "Team sync" });
      expect(
        within(region).getByRole("button", { name: "Sync now" }),
      ).toBeVisible();
      unmount();

      serve({ "/domains/eng/sync": () => syncResponse({ may_sync: false }) });
      renderApp("/d/eng");
      const plain = await screen.findByRole("region", { name: "Team sync" });
      expect(within(plain).getByText("acme/eng")).toBeVisible();
      expect(
        within(plain).queryByRole("button", { name: "Sync now" }),
      ).toBeNull();
    });

    it("marks the last sync as succeeded or failed, and not before the first", async () => {
      for (const [last_result, name] of [
        [{ outcome: "up_to_date" }, "succeeded"],
        [{ outcome: "applied", applied: 2, conflicts: 0 }, "succeeded"],
        [{ outcome: "error" }, "failed"],
      ] as const) {
        serve({
          "/domains/eng/sync": () =>
            syncResponse({ may_sync: false, last_result }),
        });
        const { unmount } = renderApp("/d/eng");
        const region = await screen.findByRole("region", {
          name: "Team sync",
        });
        const icon = within(region).getByRole("img", { name });
        expect(icon.closest("dd")).not.toBeNull();
        expect(within(region).getByText("Last sync")).toBeVisible();
        // Without the reason, a failed pull is the cross and nothing more.
        expect(within(region).queryByText(/The last sync failed/)).toBeNull();
        unmount();
      }

      serve({
        "/domains/eng/sync": () =>
          syncResponse({ last_result: null, last_checked: null }),
      });
      // Nothing recorded and never checked: no mark at all.
      renderApp("/d/eng");
      const region = await screen.findByRole("region", { name: "Team sync" });
      expect(within(region).getByText("not yet")).toBeVisible();
      expect(
        within(region).queryByRole("img", { name: "succeeded" }),
      ).toBeNull();
      expect(within(region).queryByRole("img", { name: "failed" })).toBeNull();
    });

    it("reads a stored check as a successful sync after a restart", async () => {
      vi.useFakeTimers({ shouldAdvanceTime: true });
      vi.setSystemTime(new Date("2026-08-10T08:13:00Z"));
      // The server restarted, so it has no last result yet; the check it
      // stored is a sync that worked.
      serve({
        "/domains/eng/sync": () =>
          syncResponse({
            last_result: null,
            last_checked: "2026-08-10T08:00:00Z",
          }),
      });
      renderApp("/d/eng");
      const region = await screen.findByRole("region", { name: "Team sync" });
      const dd = within(region).getByText(
        `${localInstant("2026-08-10T08:00:00Z")}, 13 minutes ago`,
      );
      expect(within(dd).getByRole("img", { name: "succeeded" })).toBeVisible();
      expect(dd).toHaveAttribute("title", "2026-08-10T08:00:00Z");
    });

    it("shows the time of the last attempt, and of the last success after a failure", async () => {
      vi.useFakeTimers({ shouldAdvanceTime: true });
      vi.setSystemTime(new Date("2026-08-10T09:10:00Z"));
      serve({
        "/domains/eng/sync": () =>
          syncResponse({
            last_checked: "2026-08-10T08:00:00Z",
            last_result: { outcome: "error", at: "2026-08-10T09:00:00Z" },
          }),
      });
      const { unmount } = renderApp("/d/eng");
      const region = await screen.findByRole("region", { name: "Team sync" });
      const dd = within(region).getByText(
        `${localInstant("2026-08-10T09:00:00Z")}, 10 minutes ago, last success ${localInstant("2026-08-10T08:00:00Z")}`,
      );
      expect(within(dd).getByRole("img", { name: "failed" })).toBeVisible();
      expect(dd).toHaveAttribute("title", "2026-08-10T09:00:00Z");
      unmount();

      // A pull that worked shows its own time and nothing after it.
      serve({
        "/domains/eng/sync": () =>
          syncResponse({
            last_checked: "2026-08-10T09:00:00Z",
            last_result: { outcome: "up_to_date", at: "2026-08-10T09:00:00Z" },
          }),
      });
      renderApp("/d/eng");
      const fresh = await screen.findByRole("region", { name: "Team sync" });
      const ok = within(fresh).getByText(
        `${localInstant("2026-08-10T09:00:00Z")}, 10 minutes ago`,
      );
      expect(within(ok).getByRole("img", { name: "succeeded" })).toBeVisible();
      expect(within(fresh).queryByText(/last success/)).toBeNull();
    });

    it("says why the last sync failed to a caller who may sync", async () => {
      serve({
        "/domains/eng/sync": () =>
          syncResponse({
            last_result: { outcome: "error", error: "connection refused" },
          }),
      });
      renderApp("/d/eng");
      const region = await screen.findByRole("region", { name: "Team sync" });
      expect(within(region).getByRole("img", { name: "failed" })).toBeVisible();
      expect(
        within(region).getByText("The last sync failed: connection refused"),
      ).toBeVisible();
    });

    it("shows when the next sync runs, and leaves the row out without one", async () => {
      vi.useFakeTimers({ shouldAdvanceTime: true });
      vi.setSystemTime(new Date("2026-08-10T08:00:00Z"));
      serve({
        "/domains/eng/sync": () =>
          syncResponse({ next_due: "2026-08-10T08:05:30Z" }),
      });
      const { unmount } = renderApp("/d/eng");
      const region = await screen.findByRole("region", { name: "Team sync" });
      expect(within(region).getByText("Next sync")).toBeVisible();
      const dd = within(region).getByText(
        `${localInstant("2026-08-10T08:05:30Z")}, in 5 minutes`,
      );
      expect(dd.tagName).toBe("DD");
      expect(dd).toHaveAttribute("title", "2026-08-10T08:05:30Z");
      unmount();

      serve({
        "/domains/eng/sync": () => syncResponse({ next_due: null }),
      });
      renderApp("/d/eng");
      const without = await screen.findByRole("region", { name: "Team sync" });
      expect(within(without).getByText("Last sync")).toBeVisible();
      expect(within(without).queryByText("Next sync")).toBeNull();
    });

    it("says the next sync waits for GitHub's rate limit", async () => {
      vi.useFakeTimers({ shouldAdvanceTime: true });
      vi.setSystemTime(new Date("2026-08-10T08:00:00Z"));
      serve({
        "/domains/eng/sync": () =>
          syncResponse({
            next_due: "2026-08-10T08:05:30Z",
            rate_limited_until: "2026-08-10T10:00:30Z",
          }),
      });
      renderApp("/d/eng");
      const region = await screen.findByRole("region", { name: "Team sync" });
      const dd = within(region).getByText(
        `${localInstant("2026-08-10T10:00:30Z")}, in 2 hours (waiting for GitHub's rate limit)`,
      );
      expect(dd).toHaveAttribute("title", "2026-08-10T10:00:30Z");
    });

    it("keeps the scheduled time when the rate limit ends before it", async () => {
      vi.useFakeTimers({ shouldAdvanceTime: true });
      vi.setSystemTime(new Date("2026-08-10T08:00:00Z"));
      serve({
        "/domains/eng/sync": () =>
          syncResponse({
            next_due: "2026-08-10T08:05:30Z",
            rate_limited_until: "2026-08-10T08:01:00Z",
          }),
      });
      renderApp("/d/eng");
      const region = await screen.findByRole("region", { name: "Team sync" });
      expect(
        within(region).getByText(
          `${localInstant("2026-08-10T08:05:30Z")}, in 5 minutes`,
        ),
      ).toBeVisible();
      expect(within(region).queryByText(/rate limit/)).toBeNull();
    });
  });

  describe("Last sync", () => {
    afterEach(() => {
      vi.useRealTimers();
    });

    it("says not yet when there is no check on record", async () => {
      serve({
        "/domains/eng/sync": () => syncResponse({ last_checked: null }),
      });
      renderApp("/d/eng");

      const region = await screen.findByRole("region", { name: "Team sync" });
      const dd = within(region).getByText("not yet");
      expect(dd.tagName).toBe("DD");
      expect(dd).not.toHaveAttribute("title");
    });

    it("shows the local date and time, how long ago, and (stale) after it", async () => {
      vi.useFakeTimers({ shouldAdvanceTime: true });
      vi.setSystemTime(new Date("2026-08-10T08:13:00Z"));
      serve({
        "/domains/eng/sync": () =>
          syncResponse({
            last_checked: "2026-08-10T08:00:00Z",
            probe_error: "no route to github.com",
          }),
      });
      renderApp("/d/eng");

      const region = await screen.findByRole("region", { name: "Team sync" });
      const instant = localInstant("2026-08-10T08:00:00Z");

      const dd = within(region).getByText(`${instant}, 13 minutes ago (stale)`);
      expect(dd.tagName).toBe("DD");
      expect(dd).toHaveAttribute("title", "2026-08-10T08:00:00Z");
    });

    it("ticks the relative phrase once a minute without a refetch", async () => {
      vi.useFakeTimers({ shouldAdvanceTime: true });
      vi.setSystemTime(new Date("2026-08-10T08:00:30Z"));
      const sync = vi.fn(() =>
        syncResponse({ last_checked: "2026-08-10T08:00:00Z" }),
      );
      serve({ "/domains/eng/sync": sync });
      renderApp("/d/eng");

      const region = await screen.findByRole("region", { name: "Team sync" });
      expect(within(region).getByText(/, just now$/)).toBeInTheDocument();
      expect(sync).toHaveBeenCalledTimes(1);

      await vi.advanceTimersByTimeAsync(60_000);

      // The tick sets state outside act, so React draws it on its own
      // schedule, not inside the timer advance above; on a loaded machine
      // that draw can land after the advance returns. Wait for it.
      expect(
        await within(region).findByText(/, 1 minute ago$/),
      ).toBeInTheDocument();
      // The tick redraws the sentence; it never asks the server again.
      expect(sync).toHaveBeenCalledTimes(1);
    });
  });
});

/** An instant as this browser's local date and time, as the card draws it. */
function localInstant(value: string): string {
  const parsed = new Date(value);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${String(parsed.getFullYear())}-${pad(parsed.getMonth() + 1)}-${pad(parsed.getDate())} ${pad(parsed.getHours())}:${pad(parsed.getMinutes())}`;
}
