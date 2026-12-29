/**
 * The two slots over the editor with chunks that cannot load, as without a
 * network: nothing is drawn, and nothing reaches the page's boundary.
 */

import { EditorView } from "@codemirror/view";
import { act, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import type { MockInstance } from "vitest";

import { FloatingBarSlot } from "./FloatingBarSlot";
import type { ElementEdit } from "./elementEdit";
import {
  elementEditListener,
  openElementEdit,
  requestElementEdit,
} from "./elementEdit";
import { ElementPopoverSlot } from "./popovers/ElementPopoverSlot";

vi.mock("./FloatingBar", () => {
  throw new TypeError("Failed to fetch dynamically imported module");
});
vi.mock("./popovers/ElementPopover", () => {
  throw new TypeError("Failed to fetch dynamically imported module");
});

/** Long enough for a refused import to come back. */
async function settle(): Promise<void> {
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 50));
  });
}

let logged: MockInstance<typeof console.error>;
beforeEach(() => {
  logged = vi.spyOn(console, "error").mockImplementation(() => {});
});
afterEach(() => {
  vi.restoreAllMocks();
});

/** The one line in the console, which names why the chunk did not load. */
function expectLogged(): void {
  expect(logged).toHaveBeenCalledTimes(1);
  const cause = logged.mock.calls[0]?.[0] as Error;
  expect((cause.cause as Error).message).toContain(
    "Failed to fetch dynamically imported module",
  );
}

describe("an aid that cannot load", () => {
  test("the floating bar is missing and the page stays", async () => {
    render(
      <>
        <p>the text</p>
        <FloatingBarSlot
          main={null}
          context={{ kind: "text", rect: new DOMRect(0, 0, 10, 10) }}
          wikilinks
        />
      </>,
    );
    await settle();
    expect(screen.getByText("the text")).toBeInTheDocument();
    expect(screen.queryByRole("toolbar")).toBeNull();
    expectLogged();
  });

  test("the popover is missing, the page stays and the request is closed", async () => {
    const view = new EditorView({
      doc: "text",
      extensions: elementEditListener(() => {}),
    });
    const edit: ElementEdit = {
      kind: "new-link",
      rect: new DOMRect(),
      range: { from: 0, to: 4 },
    };
    requestElementEdit(view, edit);
    expect(openElementEdit(view)).not.toBeNull();
    render(
      <>
        <p>the text</p>
        <ElementPopoverSlot main={view} request={{ edit, view }} />
      </>,
    );
    await settle();
    expect(screen.getByText("the text")).toBeInTheDocument();
    expect(screen.queryByRole("dialog")).toBeNull();
    expectLogged();
    expect(openElementEdit(view)).toBeNull();
    view.destroy();
  });
});
