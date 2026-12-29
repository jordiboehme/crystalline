import { render, screen } from "@testing-library/react";
import { MemoryRouter } from "react-router";
import { describe, expect, test } from "vitest";

import { Breadcrumbs, crumbsOf, reflectionCrumbsOf } from "./Breadcrumbs";

describe("crumbsOf", () => {
  test("the domain is for print only, folders link to their page, the title is last", () => {
    const crumbs = crumbsOf(
      "playground",
      "notes/deep/gamma",
      "Deep Gamma Note",
    );
    expect(crumbs).toEqual([
      { label: "playground", href: null, printOnly: true },
      { label: "notes", href: "/d/playground/engrams?path=notes" },
      { label: "deep", href: "/d/playground/engrams?path=notes%2Fdeep" },
      { label: "Deep Gamma Note", href: null },
    ]);
  });

  test("a single-segment permalink has no folder crumbs", () => {
    expect(
      crumbsOf("playground", "lantern-protocol", "Lantern Protocol"),
    ).toEqual([
      { label: "playground", href: null, printOnly: true },
      { label: "Lantern Protocol", href: null },
    ]);
  });
});

describe("reflectionCrumbsOf", () => {
  test("Reflection, the folders and the page's title, not its file name", () => {
    expect(
      reflectionCrumbsOf(
        "platform",
        "guides/deploying.md",
        "Deploying to production",
      ),
    ).toEqual([
      { label: "Reflection", href: "/d/platform/reflection" },
      { label: "guides", href: null },
      { label: "Deploying to production", href: null },
    ]);
  });
});

describe("Breadcrumbs", () => {
  test("renders a labelled trail with the leaf as the current page", () => {
    render(
      <MemoryRouter>
        <Breadcrumbs
          crumbs={crumbsOf("playground", "notes/deep/gamma", "Deep Gamma Note")}
        />
      </MemoryRouter>,
    );
    const nav = screen.getByRole("navigation", { name: "Breadcrumb" });
    expect(nav).toHaveTextContent("playground");
    expect(nav).toHaveTextContent("deep");
    expect(screen.getByText("Deep Gamma Note")).toHaveAttribute(
      "aria-current",
      "page",
    );
  });

  test("the middle levels give way below md, and are there on paper", () => {
    render(
      <MemoryRouter>
        <Breadcrumbs
          crumbs={reflectionCrumbsOf("eng", "guides/deep/a.md", "Alpha")}
        />
      </MemoryRouter>,
    );
    const level = (text: string) => screen.getByText(text).closest("li");
    for (const middle of ["guides", "deep"]) {
      expect(level(middle)).toHaveClass("hidden", "md:flex", "print:flex");
    }
    for (const end of ["Reflection", "Alpha"]) {
      expect(level(end)).toHaveClass("flex");
      expect(level(end)).not.toHaveClass("hidden");
    }
  });
});
