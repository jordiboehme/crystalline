/**
 * A tab left open across an update still names the old chunk. The full screen
 * then says so and offers a reload, instead of staying empty.
 */

import { screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";

import { api } from "../api/client";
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

vi.mock("./ExploreRoute", () => {
  throw new TypeError("Failed to fetch dynamically imported module");
});

afterEach(() => {
  vi.restoreAllMocks();
});

it("offers a reload when its chunk is gone", async () => {
  // React and lazyChunk report the failed import; that is expected here.
  vi.spyOn(console, "error").mockImplementation(() => {});
  vi.mocked(api).mockImplementation(
    answersFor({
      "/auth/me": () => meResponse({ user: userFixture() }),
      "/domains": domainsResponse,
    }),
  );
  renderApp("/\u03c0");
  expect(await screen.findByRole("alert")).toHaveTextContent(
    "This part of Fluid could not load.",
  );
  expect(screen.getByRole("button", { name: "Reload" })).toBeVisible();
});
