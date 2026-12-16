import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";

import { ApiProblem } from "../api/client";
import { ProblemNotice } from "./ProblemNotice";

function failure(): ApiProblem {
  return new ApiProblem(
    502,
    "bad gateway",
    "The proxy did not answer.",
    {},
    false,
    {
      method: "POST",
      path: "/domains/eng/sync/share",
      at: "2026-12-15T13:03:22.000Z",
      requestId: "3f2a9c",
    },
  );
}

afterEach(() => {
  Object.defineProperty(navigator, "clipboard", {
    configurable: true,
    value: undefined,
  });
});

describe("ProblemNotice", () => {
  it("shows the message as the alert and the details line beside it", () => {
    render(<ProblemNotice error={failure()} />);
    expect(screen.getByRole("alert")).toHaveTextContent(
      "The proxy did not answer.",
    );
    // The alert reads the message alone: the line and the button sit beside it.
    expect(screen.getByRole("alert")).not.toHaveTextContent("Copy details");
    expect(
      screen.getByText(
        /^HTTP 502 - POST \/domains\/eng\/sync\/share - \d\d:\d\d:\d\d - request 3f2a9c$/,
      ),
    ).toBeVisible();
  });

  it("lets the details line wrap inside a narrow box, the id in full", () => {
    render(<ProblemNotice error={failure()} />);
    const line = screen.getByText(/^HTTP 502/);
    expect(line).toHaveClass("min-w-0", "wrap-anywhere");
    expect(line).toHaveTextContent("request 3f2a9c");
  });

  it("copies the details and says so politely", async () => {
    const writeText = vi.fn((_text: string) => Promise.resolve());
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: { writeText },
    });
    render(<ProblemNotice error={failure()} />);
    await userEvent.click(screen.getByRole("button", { name: "Copy details" }));
    expect(writeText).toHaveBeenCalledTimes(1);
    const copied = writeText.mock.calls[0]?.[0] ?? "";
    expect(copied).toContain("Message: The proxy did not answer.");
    expect(copied).toContain("Request id: 3f2a9c");
    const said = await screen.findByText("Copied");
    expect(said).toHaveAttribute("aria-live", "polite");
  });

  it("says when the browser refused the copy", async () => {
    render(<ProblemNotice error={new Error("boom")} />);
    await userEvent.click(screen.getByRole("button", { name: "Copy details" }));
    expect(await screen.findByText("Could not copy")).toBeVisible();
  });
});
