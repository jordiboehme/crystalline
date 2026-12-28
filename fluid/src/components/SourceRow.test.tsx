/**
 * One source row: a source a connected server serves links out to its page
 * there, whatever its state, because this instance holds no copy to open.
 */

import { cleanup, render, screen } from "@testing-library/react";
import { MemoryRouter } from "react-router";
import { afterEach, describe, expect, it } from "vitest";

import type { SourceView } from "../api/reflection";
import { SourceRow } from "./SourceRow";

afterEach(cleanup);

function row(source: SourceView) {
  render(
    <MemoryRouter>
      <ul>
        <SourceRow pageDomain="eng" source={source} />
      </ul>
    </MemoryRouter>,
  );
}

const CONNECTED: SourceView = {
  permalink: "guides/onboarding",
  title: "Onboarding",
  state: "current",
  domain: "corp",
  webUrl: "https://team.example/d/handbook/e/guides/onboarding",
};

describe("a source row", () => {
  it("links a connected source to its page on the server, in a new tab", () => {
    row(CONNECTED);
    const link = screen.getByRole("link", { name: /^Onboarding/ });
    expect(link).toHaveAttribute(
      "href",
      "https://team.example/d/handbook/e/guides/onboarding",
    );
    expect(link).toHaveAttribute("target", "_blank");
    expect(link).toHaveAttribute("rel", "noopener noreferrer");
    expect(link).toHaveAccessibleName(
      "Onboarding in domain corp (opens the server in a new tab)",
    );
  });

  it("still links a connected source its server cannot be asked about", () => {
    row({ ...CONNECTED, state: "unavailable" });
    const link = screen.getByRole("link", { name: /^Onboarding/ });
    expect(link).toHaveAttribute(
      "href",
      "https://team.example/d/handbook/e/guides/onboarding",
    );
    expect(link).toHaveAttribute("target", "_blank");
    expect(screen.getByText("not checked here")).toBeVisible();
  });

  it("says why an unavailable source cannot be checked", () => {
    row({
      ...CONNECTED,
      state: "unavailable",
      note: "corp comes from team, which did not answer (connection refused)",
    });
    expect(
      screen.getByText(
        "corp comes from team, which did not answer (connection refused).",
      ),
    ).toBeVisible();
  });

  it("links a local source into its own domain here", () => {
    row({
      permalink: "runbooks/deploy",
      title: "Deploy runbook",
      state: "current",
      domain: null,
      webUrl: null,
    });
    const link = screen.getByRole("link", { name: "Deploy runbook" });
    expect(link).toHaveAttribute("href", "/d/eng/e/runbooks/deploy");
    expect(link).not.toHaveAttribute("target");
  });

  it("gives a long title its own line instead of squeezing the words beside it", () => {
    const note = "corp comes from team, which did not answer";
    row({ ...CONNECTED, state: "unavailable", webUrl: null, note });
    expect(screen.getByRole("listitem")).toHaveClass("flex", "flex-wrap");
    // A name or a note without a place to break still breaks.
    expect(screen.getByText("corp")).toHaveClass("wrap-anywhere");
    expect(screen.getByText(`${note}.`)).toHaveClass("wrap-anywhere");
  });

  it("shows a missing source as text, because there is no engram to open", () => {
    const missing: SourceView = {
      permalink: "notes/gone",
      title: "notes/gone",
      state: "missing",
      domain: null,
      webUrl: null,
    };
    row(missing);
    expect(screen.getByText("notes/gone")).toHaveClass("wrap-anywhere");
    expect(screen.getByText("missing")).toBeVisible();
    expect(screen.queryByRole("link")).toBeNull();
    cleanup();
    // A changed one is still there to read.
    row({ ...missing, state: "changed" });
    expect(screen.getByRole("link", { name: "notes/gone" })).toBeVisible();
  });
});
