/**
 * A domain from a connected server, as the sidebar lists it: a link out to
 * the server's own page in a tab of its own, never a route here.
 */

import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";

import type { MountedDomain } from "../api/domains";
import { MountedDomainLink } from "./MountedDomainLink";

afterEach(cleanup);

function mounted(overrides: Partial<MountedDomain> = {}): MountedDomain {
  return {
    name: "corp",
    source: "team",
    sourceUrl: "https://team.example",
    remoteName: "handbook",
    webUrl: "https://team.example/d/handbook",
    ...overrides,
  };
}

describe("a mounted domain in the sidebar", () => {
  it("opens the server's page in a new tab, with nothing of this page behind it", () => {
    render(<MountedDomainLink mounted={mounted()} />);
    const link = screen.getByRole("link", {
      name: "corp on team (opens the server in a new tab)",
    });
    expect(link).toHaveAttribute("href", "https://team.example/d/handbook");
    expect(link).toHaveAttribute("target", "_blank");
    expect(link).toHaveAttribute("rel", "noopener noreferrer");
    expect(link).toHaveTextContent("corp");
  });

  it("is plain text when there is no page to open", () => {
    render(<MountedDomainLink mounted={mounted({ webUrl: null })} />);
    expect(screen.queryByRole("link")).toBeNull();
    expect(screen.getByText("corp")).toBeVisible();
  });
});
