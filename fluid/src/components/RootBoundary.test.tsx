import { render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { RootBoundary } from "./RootBoundary";

function Broken(): never {
  throw new TypeError("cannot read properties of undefined");
}

afterEach(() => {
  vi.restoreAllMocks();
});

describe("RootBoundary", () => {
  it("shows the page that stopped working instead of a white page", () => {
    // React reports the caught error on the console; that is expected here.
    vi.spyOn(console, "error").mockImplementation(() => {});
    render(
      <RootBoundary>
        <Broken />
      </RootBoundary>,
    );
    expect(
      screen.getByRole("heading", { name: "This page stopped working." }),
    ).toBeVisible();
    expect(
      screen.getByText("cannot read properties of undefined"),
    ).toBeVisible();
    expect(screen.getByRole("button", { name: "Reload" })).toBeVisible();
    expect(screen.getByRole("button", { name: "Copy details" })).toBeVisible();
  });

  it("draws its children while nothing is wrong", () => {
    render(
      <RootBoundary>
        <p>all fine</p>
      </RootBoundary>,
    );
    expect(screen.getByText("all fine")).toBeVisible();
  });
});
