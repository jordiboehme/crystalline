/**
 * The MANIFEST editor's own session behavior, as opposed to the route wiring
 * and the admin gate `ManifestRoute.test.tsx` proves.
 *
 * The screen holds none of this itself any more: buffer, checksum, the Mod-S
 * save and the draft safety net all come from `useEditorSession`, which the
 * engram editor uses too. That is exactly why the screen needs its own net -
 * a change to the shared shell must not be able to quietly unwire the editor
 * that has no other test watching it, and the save keybinding in particular
 * now raises the shared `crystalline:save` event rather than a name of its
 * own.
 */

import { EditorView } from "@codemirror/view";
import { focusManager } from "@tanstack/react-query";
import {
  act,
  fireEvent,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { ApiProblem, api } from "../api/client";
import type { Answer } from "../test/harness";
import { repeatEnter } from "../test/heldEnter";
import {
  STARTER_DOCUMENT,
  answersFor,
  defaultPolicyRows,
  domainsResponse,
  manifestSectionsResponse,
  meResponse,
  renderApp,
  userFixture,
} from "../test/harness";

vi.mock("../api/client", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../api/client")>();
  return { ...actual, api: vi.fn(), setCsrfToken: vi.fn() };
});

const apiMock = vi.mocked(api);

const MARKDOWN = "---\ntitle: Eng\n---\n\n# Eng\n\nRoute here for eng.\n";

/** The detail read the editor mounts on, in the engine's own shape. */
function manifestResponse(overrides: Record<string, unknown> = {}) {
  return {
    domain: "eng",
    markdown: MARKDOWN,
    checksum: "m1",
    // One endpoint answers the reading page and this one, so the editor is
    // sent the startable sections too: that registry is where a seeded
    // section's text comes from.
    sections: manifestSectionsResponse(),
    ...overrides,
  };
}

/** An empty tree, so the sidebar under the editor mounts with nothing else
 *  to say. */
function emptyTree() {
  return { domain: "eng", path: "", folders: [], engrams: [] };
}

/** The app signed in as the admin this screen is gated to. */
function serveEditor(routes: Record<string, Answer> = {}) {
  apiMock.mockImplementation(
    answersFor({
      "/auth/me": () => meResponse({ user: userFixture({ role: "admin" }) }),
      "/domains": domainsResponse,
      "/domains/eng/manifest": () => manifestResponse(),
      "/domains/eng/tree": () => emptyTree(),
      "/validate": () => ({ findings: [], errors: 0 }),
      // What the domain page reads on landing: the editor leaves to it, so
      // every walkout below renders it rather than a screen of refusals.
      "/domains/eng/engrams": () => ({
        mode: "text",
        total: 0,
        page: 1,
        limit: 50,
        count: 0,
        hits: [],
      }),
      "/vocabulary": () => ({ domain: "eng", tags: [] }),
      "/domains/eng/members": () => ({
        owner: null,
        visibility: "shared",
        members: [],
      }),
      ...routes,
    }),
  );
}

/** A manifest route that answers a PUT from `put` and a GET from the fixture. */
function savingManifest(put: () => unknown): Record<string, Answer> {
  return {
    "/domains/eng/manifest": (_path, init) =>
      init?.method === "PUT" ? put() : manifestResponse(),
  };
}

/**
 * A PUT that is held open until the test says otherwise, so a save can be in
 * flight while the author goes on working - which is where every rule about
 * what a landing save may still do to the buffer behind it lives.
 */
function gatedPut() {
  let land = () => undefined as void;
  const landed = new Promise<void>((resolve) => {
    land = () => {
      resolve();
    };
  });
  const put = vi.fn(async () => {
    await landed;
    return manifestResponse({ checksum: "m2" });
  });
  return { put, land: () => land() };
}

/** Let everything a landed save scheduled flush, a navigation included. */
async function settled(): Promise<void> {
  await act(async () => {
    await new Promise((resolve) => {
      setTimeout(resolve, 0);
    });
  });
}

/** The `If-Match` header of the first PUT the mock has seen. */
function firstIfMatch(): string | undefined {
  const call = apiMock.mock.calls.find(([, init]) => init?.method === "PUT");
  const headers = call?.[1]?.headers as Record<string, string> | undefined;
  return headers?.["If-Match"];
}

/**
 * Put text into the buffer the way an author would leave it - a transaction on
 * the live view. This screen has no form beside the buffer to type through, so
 * the dispatch IS the edit; what the tests below care about is the session
 * state it leaves behind, not the keystrokes that produced it.
 */
async function typeIntoBuffer(
  content: HTMLElement,
  text: string,
): Promise<void> {
  const host = content.closest(".cm-editor");
  const view = host ? EditorView.findFromDOM(host as HTMLElement) : null;
  if (!view) {
    throw new Error("no EditorView is mounted on the buffer");
  }
  act(() => {
    view.dispatch({ changes: { from: view.state.doc.length, insert: text } });
  });
  await screen.findByText("Unsaved changes");
}

beforeEach(() => {
  apiMock.mockReset();
  localStorage.clear();
});

describe("the MANIFEST editor", () => {
  it("opens for a manager who is an instance viewer, and is not found for an editor member", async () => {
    const members = (level: string) => () => ({
      owner: "grace",
      visibility: "private",
      members: [
        {
          principal: "ada",
          level,
          reflection: "default",
          added_by: "grace",
          added_at: "2026-09-01T00:00:00Z",
        },
      ],
    });
    serveEditor({
      "/auth/me": () => meResponse({ user: userFixture({ role: "viewer" }) }),
      "/domains/eng/members": members("manager"),
    });
    const first = renderApp("/d/eng/manifest/edit");
    expect(await screen.findByLabelText("MANIFEST source")).toBeVisible();
    first.unmount();

    serveEditor({
      "/auth/me": () => meResponse({ user: userFixture({ role: "editor" }) }),
      "/domains/eng/members": members("editor"),
    });
    renderApp("/d/eng/manifest/edit");
    expect(
      await screen.findByText("nothing is filed at this address"),
    ).toBeVisible();
    expect(screen.queryByLabelText("MANIFEST source")).toBeNull();
  });

  it("is not found on a locked domain, and on a read-only instance, even for a manager", async () => {
    const lockedPolicies = defaultPolicyRows().map((row) =>
      row.key === "read_only"
        ? { ...row, declared: "on", effective: "on" }
        : row,
    );
    serveEditor({
      "/domains/eng/manifest": () =>
        manifestResponse({
          sections: manifestSectionsResponse({ policies: lockedPolicies }),
        }),
    });
    const first = renderApp("/d/eng/manifest/edit");
    expect(
      await screen.findByText("nothing is filed at this address"),
    ).toBeVisible();
    first.unmount();

    serveEditor({
      "/auth/me": () =>
        meResponse({ user: userFixture({ role: "admin" }), read_only: true }),
    });
    renderApp("/d/eng/manifest/edit");
    expect(
      await screen.findByText("nothing is filed at this address"),
    ).toBeVisible();
  });

  it("says so when the members read fails, instead of claiming nothing is there", async () => {
    serveEditor({
      "/auth/me": () => meResponse({ user: userFixture({ role: "editor" }) }),
      "/domains/eng/members": () => {
        throw new ApiProblem(500, "boom", "The members could not be read.");
      },
    });
    renderApp("/d/eng/manifest/edit");
    expect(
      await screen.findByText("The members could not be read."),
    ).toBeVisible();
    expect(screen.queryByText("nothing is filed at this address")).toBeNull();
  });

  it("keeps the findings under the buffer at full width", async () => {
    // The one thing this screen's column held, and it is never what goes: the
    // notice above the buffer names the findings, and jumping to the line a
    // finding is about is offered nowhere else on the screen.
    localStorage.setItem("fluid.layout.width", "full");
    serveEditor();

    renderApp("/d/eng/manifest/edit");
    await screen.findByLabelText("MANIFEST source");

    // The mode is on: one column, at every viewport.
    const main = await screen.findByRole("main");
    expect(main.querySelector('[class*="lg:grid-cols-"]')).toBeNull();
    expect(
      await screen.findByRole("region", { name: "Validation findings" }),
    ).toBeVisible();
  });

  it("loads the exact file text and saves it back with the If-Match token", async () => {
    const put = vi.fn(() => manifestResponse({ checksum: "m2" }));
    serveEditor(savingManifest(put));
    renderApp("/d/eng/manifest/edit");
    const editor = await screen.findByLabelText("MANIFEST source");
    await waitFor(() => {
      expect(editor.textContent).toContain("Route here for eng.");
    });
    // Frontmatter is in the buffer too: the whole file is the document.
    expect(editor.textContent).toContain("title: Eng");

    await userEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => {
      expect(put).toHaveBeenCalled();
    });
    expect(firstIfMatch()).toBe('"m1"');
    expect(await screen.findByText("Saved")).toBeInTheDocument();
  });

  it("says when a save became the caller's draft in a domain that reviews changes", async () => {
    const put = vi.fn(() => manifestResponse({ checksum: "m2", draft: true }));
    serveEditor(savingManifest(put));
    renderApp("/d/eng/manifest/edit");
    await screen.findByLabelText("MANIFEST source");
    await userEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => {
      expect(put).toHaveBeenCalled();
    });
    expect(
      await screen.findByText(
        "Saved to your draft. The domain's MANIFEST changes when the draft is shared and lands.",
      ),
    ).toBeInTheDocument();
  });

  it("says nothing of a draft when the save landed in the domain", async () => {
    const put = vi.fn(() => manifestResponse({ checksum: "m2" }));
    serveEditor(savingManifest(put));
    renderApp("/d/eng/manifest/edit");
    await screen.findByLabelText("MANIFEST source");
    await userEvent.click(screen.getByRole("button", { name: "Save" }));
    expect(await screen.findByText("Saved")).toBeInTheDocument();
    expect(screen.queryByText(/Saved to your draft/)).toBeNull();
  });

  it("appends the seeded section and leaves it unsaved", async () => {
    const put = vi.fn(() => manifestResponse({ checksum: "m2" }));
    serveEditor(savingManifest(put));

    renderApp({
      pathname: "/d/eng/manifest/edit",
      state: { seedSection: "Tag Aliases" },
    });

    const editor = await screen.findByLabelText("MANIFEST source");
    await waitFor(() => {
      expect(editor.textContent).toContain("## Tag Aliases");
    });
    // The server's own example, not a spelling this side invented.
    expect(editor.textContent).toContain("k8s -> kubernetes");
    // What was already there is still there, and it is still first.
    expect(editor.textContent).toContain("Route here for eng.");
    // Nothing reached disk: the person saves, or leaves and is asked.
    expect(put).not.toHaveBeenCalled();
    expect(await screen.findByText("Unsaved changes")).toBeVisible();
  });

  it("leaves the buffer alone when nothing was seeded", async () => {
    serveEditor();

    renderApp("/d/eng/manifest/edit");

    const editor = await screen.findByLabelText("MANIFEST source");
    await waitFor(() => {
      expect(editor.textContent).toContain("Route here for eng.");
    });
    expect(editor.textContent).not.toContain("## Tag Aliases");
    expect(screen.queryByText("Unsaved changes")).toBeNull();
  });

  it("seeds a whole starter document over a MANIFEST that is blank", async () => {
    serveEditor({
      "/domains/eng/manifest": () =>
        manifestResponse({ markdown: "", checksum: "m0" }),
    });

    renderApp({
      pathname: "/d/eng/manifest/edit",
      state: { seedSection: "MANIFEST" },
    });

    const editor = await screen.findByLabelText("MANIFEST source");
    await waitFor(() => {
      expect(editor.textContent).toContain("## When to Use");
    });
    expect(editor.textContent).toContain("## Scope");
    // The frontmatter comes with it and starts the document, or the file
    // would not verify and the Save button would never enable.
    expect(STARTER_DOCUMENT.startsWith("---")).toBe(true);
    expect(editor.textContent).toContain("type: manifest");
  });

  it("opens a MANIFEST that is not there yet on the starter document", async () => {
    const empty =
      "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    const put = vi.fn(() => manifestResponse({ checksum: "m2" }));
    serveEditor({
      "/domains/eng/manifest": (_path, init) =>
        init?.method === "PUT"
          ? put()
          : manifestResponse({ markdown: "", checksum: empty, missing: true }),
    });

    // Straight to the editor, the way the domain page's Edit link goes: no
    // seed was asked for, and a missing MANIFEST gets the whole one anyway,
    // because an empty buffer is a document that cannot be saved.
    renderApp("/d/eng/manifest/edit");

    const editor = await screen.findByLabelText("MANIFEST source");
    await waitFor(() => {
      expect(editor.textContent).toContain("## When to Use");
    });
    expect(editor.textContent).toContain("type: manifest");
    await userEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => {
      expect(put).toHaveBeenCalled();
    });
    expect(firstIfMatch()).toBe(`"${empty}"`);
  });

  it("leaves the buffer alone when the daemon offered no such section", async () => {
    serveEditor({
      "/domains/eng/manifest": () =>
        manifestResponse({
          sections: manifestSectionsResponse({ starters: [] }),
        }),
    });

    renderApp({
      pathname: "/d/eng/manifest/edit",
      state: { seedSection: "Tag Aliases" },
    });

    const editor = await screen.findByLabelText("MANIFEST source");
    await waitFor(() => {
      expect(editor.textContent).toContain("Route here for eng.");
    });
    // Nothing to seed is nothing done, rather than a guess at the syntax.
    expect(editor.textContent).not.toContain("## Tag Aliases");
    expect(screen.queryByText("Unsaved changes")).toBeNull();
  });

  it("carries the format bar's table verbs", async () => {
    // A MANIFEST is markdown like any engram, and this screen builds its own
    // extension array: the context listener has to be in THIS one too, or the
    // segment never appears here however well the engram editor works.
    serveEditor();
    renderApp("/d/eng/manifest/edit");
    const editor = await screen.findByLabelText("MANIFEST source");
    await waitFor(() => {
      expect(editor.textContent).toContain("Route here for eng.");
    });
    expect(
      screen.queryByRole("button", { name: "Add column after" }),
    ).toBeNull();

    // Inserting a table leaves the caret in the header row it just wrote. The
    // button opens a size picker now; its default cell is the skeleton this
    // screen used to get from the button itself.
    await userEvent.click(screen.getByRole("button", { name: "Insert table" }));
    await userEvent.click(
      await screen.findByRole("button", { name: "2 columns by 2 rows" }),
    );
    expect(
      await screen.findByRole("button", { name: "Add column after" }),
    ).toBeInTheDocument();
  });

  it("carries the trail above its actions, where the reading page has them", async () => {
    serveEditor();
    renderApp("/d/eng/manifest/edit");
    await screen.findByLabelText("MANIFEST source");

    // The reading page draws the trail on its own line and puts the one
    // control it has in the row beside the heading. This screen drew no trail
    // at all and stood its buttons a row higher, so opening the editor moved
    // them up the screen and losing the trail moved the address off it.
    const trail = await screen.findByRole("navigation", { name: "Breadcrumb" });
    const title = screen.getByRole("heading", { level: 1 });
    const row = title.closest("header");
    expect(row).not.toBeNull();
    expect(
      within(row as HTMLElement).getByRole("button", { name: "Save" }),
    ).toBeInTheDocument();
    expect((row as HTMLElement).previousElementSibling).toBe(trail);
  });

  it("saves from inside the buffer, on the keyboard", async () => {
    const put = vi.fn(() => manifestResponse({ checksum: "m2" }));
    serveEditor(savingManifest(put));
    renderApp("/d/eng/manifest/edit");
    const editor = await screen.findByLabelText("MANIFEST source");
    editor.focus();
    // Mod is Control off the Mac, which is what the test environment says it
    // is running on. The keymap raises the shared save event on the editor's
    // own node and the session answers it there.
    await userEvent.keyboard("{Control>}s{/Control}");
    await waitFor(() => {
      expect(put).toHaveBeenCalled();
    });
    expect(firstIfMatch()).toBe('"m1"');
  });

  it("hints at Close in the app's tooltip rather than the browser's", async () => {
    serveEditor();
    renderApp("/d/eng/manifest/edit");
    await screen.findByLabelText("MANIFEST source");

    // The engram editor's row carries the app's own tooltip surface; this one
    // is the same editor with a different subject, and a native `title` here
    // would make the pair disagree about what a hint looks like.
    const close = screen.getByRole("button", { name: "Done" });
    expect(close).not.toHaveAttribute("title");
    await userEvent.hover(close);
    expect(
      await screen.findByRole("tooltip", {}, { timeout: 2000 }),
    ).toHaveTextContent("Leave the editor");
  });

  it("Close leaves a clean buffer at once, with nothing to ask about", async () => {
    const put = vi.fn(() => manifestResponse({ checksum: "m2" }));
    serveEditor(savingManifest(put));
    renderApp("/d/eng/manifest/edit");
    await screen.findByLabelText("MANIFEST source");

    await userEvent.click(screen.getByRole("button", { name: "Done" }));

    // Nothing was typed, so there is nothing to keep and nothing to lose.
    // The way out is the domain page, where the MANIFEST is read.
    expect(
      await screen.findByRole("heading", { name: "eng", level: 1 }),
    ).toBeInTheDocument();
    expect(put).not.toHaveBeenCalled();
    expect(screen.queryByText("Leave the editor?")).not.toBeInTheDocument();
  });

  it("Escape on the question gives the focus back to the text", async () => {
    serveEditor();
    renderApp("/d/eng/manifest/edit");
    const editor = await screen.findByLabelText("MANIFEST source");
    await waitFor(() => {
      expect(editor.textContent).toContain("Route here for eng.");
    });
    await typeIntoBuffer(editor, "More.");
    await screen.findByText("Unsaved changes");
    await userEvent.click(screen.getByRole("button", { name: "Done" }));
    await screen.findByText("Leave the editor?");
    await userEvent.keyboard("{Escape}");
    await waitFor(() => {
      expect(editor).toHaveFocus();
    });
  });

  it("Done asks before leaving unsaved text, and Save and leave keeps it", async () => {
    const put = vi.fn(() => manifestResponse({ checksum: "m2" }));
    serveEditor(savingManifest(put));
    renderApp("/d/eng/manifest/edit");
    const editor = await screen.findByLabelText("MANIFEST source");
    await waitFor(() => {
      expect(editor.textContent).toContain("Route here for eng.");
    });
    await typeIntoBuffer(editor, "\nAnd a second line.\n");

    await userEvent.click(screen.getByRole("button", { name: "Done" }));
    expect(await screen.findByText("Leave the editor?")).toBeVisible();
    await userEvent.click(
      screen.getByRole("button", { name: "Save and leave" }),
    );

    // The write lands first and the leaving hangs off its receipt, exactly as
    // it does on the engram editor: the two screens are one editor. And the
    // editor leaves to the domain page, which is headed by the domain's name.
    await waitFor(() => {
      expect(put).toHaveBeenCalled();
    });
    expect(
      await screen.findByRole("heading", { name: "eng", level: 1 }),
    ).toBeInTheDocument();
  });

  it("Done during a save says that the save is still written", async () => {
    const { put, land } = gatedPut();
    serveEditor(savingManifest(put));
    renderApp("/d/eng/manifest/edit");
    const editor = await screen.findByLabelText("MANIFEST source");
    await waitFor(() => {
      expect(editor.textContent).toContain("Route here for eng.");
    });
    await typeIntoBuffer(editor, "\nOne.\n");
    await userEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => {
      expect(put).toHaveBeenCalled();
    });
    await typeIntoBuffer(editor, "\nTwo.\n");
    await userEvent.click(screen.getByRole("button", { name: "Done" }));
    expect(await screen.findByRole("dialog")).toHaveTextContent(
      "A save is running and will still be written.",
    );
    land();
    await settled();
  });

  it("Discard changes walks out and takes the recovery draft with it", async () => {
    const put = vi.fn(() => manifestResponse({ checksum: "m2" }));
    serveEditor(savingManifest(put));
    renderApp("/d/eng/manifest/edit");
    const editor = await screen.findByLabelText("MANIFEST source");
    await waitFor(() => {
      expect(editor.textContent).toContain("Route here for eng.");
    });
    await typeIntoBuffer(editor, "\nA line nobody wants.\n");
    // The safety net has caught it by now, which is what makes discarding a
    // real question: left behind, the snapshot would offer this text back on
    // the next visit.
    await waitFor(
      () => {
        expect(localStorage.getItem("fluid.draft.ada.eng/MANIFEST")).toContain(
          "A line nobody wants.",
        );
      },
      { timeout: 4000 },
    );

    await userEvent.click(screen.getByRole("button", { name: "Done" }));
    await screen.findByText("Leave the editor?");
    await userEvent.click(
      screen.getByRole("button", { name: "Discard changes" }),
    );

    // Out to the domain page, the address the editor returns to.
    await screen.findByRole("heading", { name: "eng", level: 1 });
    expect(put).not.toHaveBeenCalled();
    expect(localStorage.getItem("fluid.draft.ada.eng/MANIFEST")).toBeNull();
  });

  it("Discard changes outlives a save that lands after the walkout", async () => {
    const { put, land } = gatedPut();
    serveEditor(savingManifest(put));
    renderApp("/d/eng/manifest/edit");
    const editor = await screen.findByLabelText("MANIFEST source");
    await waitFor(() => {
      expect(editor.textContent).toContain("Route here for eng.");
    });
    await typeIntoBuffer(editor, "\nThe first line.\n");
    await userEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => {
      expect(put).toHaveBeenCalledTimes(1);
    });

    // Still typing while that round trip is out, so the save is carrying a
    // version the buffer has already moved past.
    await typeIntoBuffer(editor, "A line nobody wants.\n");
    await waitFor(
      () => {
        expect(localStorage.getItem("fluid.draft.ada.eng/MANIFEST")).toContain(
          "A line nobody wants.",
        );
      },
      { timeout: 4000 },
    );

    await userEvent.click(screen.getByRole("button", { name: "Done" }));
    await screen.findByText("Leave the editor?");
    await userEvent.click(
      screen.getByRole("button", { name: "Discard changes" }),
    );
    // Out to the domain page again, this time over a save still in flight.
    await screen.findByRole("heading", { name: "eng", level: 1 });
    expect(localStorage.getItem("fluid.draft.ada.eng/MANIFEST")).toBeNull();

    // The save the author walked out on lands behind them, and must not put
    // the discarded text back for the next visit to offer.
    land();
    await settled();
    expect(localStorage.getItem("fluid.draft.ada.eng/MANIFEST")).toBeNull();
  });

  it("Save and leave never finishes on a save that no longer carries the buffer", async () => {
    const { put, land } = gatedPut();
    serveEditor(savingManifest(put));
    renderApp("/d/eng/manifest/edit");
    const editor = await screen.findByLabelText("MANIFEST source");
    await waitFor(() => {
      expect(editor.textContent).toContain("Route here for eng.");
    });
    await typeIntoBuffer(editor, "\nThe first line.\n");
    await userEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => {
      expect(put).toHaveBeenCalledTimes(1);
    });
    await typeIntoBuffer(editor, "A later line.\n");

    // The answer rides the save that is already out, and that save is a
    // receipt for text this author has already left behind. Leaving on it
    // would take the newer lines off the screen under an answer that promised
    // to keep the work - the same rule the engram editor holds, pinned here
    // too because this screen has its own copy of the line that applies it.
    await userEvent.click(screen.getByRole("button", { name: "Done" }));
    await userEvent.click(
      screen.getByRole("button", { name: "Save and leave" }),
    );
    land();

    expect(await screen.findByText("Saved")).toBeInTheDocument();
    await settled();
    expect(screen.getByLabelText("MANIFEST source")).toBeInTheDocument();
    // Nobody left, so the domain page's heading is nowhere on screen.
    expect(screen.queryByRole("heading", { name: "eng", level: 1 })).toBeNull();
  });

  it("keeps unsaved text on screen when a later read fails", async () => {
    let broken = false;
    let failed = 0;
    serveEditor({
      "/domains/eng/manifest": () => {
        if (broken) {
          failed += 1;
          throw new ApiProblem(422, "internal", "the index is locked");
        }
        return manifestResponse();
      },
    });
    renderApp("/d/eng/manifest/edit");
    const editor = await screen.findByLabelText("MANIFEST source");
    act(() => {
      const view = EditorView.findFromDOM(editor);
      view?.dispatch({
        changes: { from: view.state.doc.length, insert: "Fresh words." },
      });
    });
    broken = true;
    // Late enough that coming back to the window reads the text again.
    const later = Date.now() + 60_000;
    const clock = vi.spyOn(Date, "now").mockReturnValue(later);
    act(() => {
      focusManager.setFocused(false);
      focusManager.setFocused(true);
    });
    await waitFor(() => {
      expect(failed).toBeGreaterThan(0);
    });
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 50));
    });
    clock.mockRestore();
    focusManager.setFocused(undefined);
    expect(screen.getByLabelText("MANIFEST source").textContent).toContain(
      "Fresh words.",
    );
  });

  it("offers a stored draft and restores it into the buffer", async () => {
    // The MANIFEST has no permalink of its own; the draft key uses the fixed
    // MANIFEST slot in its place.
    localStorage.setItem(
      "fluid.draft.ada.eng/MANIFEST",
      JSON.stringify({
        content: MARKDOWN.replace("Route here for eng.", "A recovered line."),
        baseChecksum: "m1",
        savedAt: "2026-08-09T10:00:00Z",
      }),
    );
    serveEditor();
    renderApp("/d/eng/manifest/edit");
    expect(
      await screen.findByText(
        /unsaved draft .* from 2026-08-(08|09|10) \d\d:\d\d is on/i,
      ),
    ).toBeInTheDocument();
    await userEvent.click(
      screen.getByRole("button", { name: "Restore draft" }),
    );
    await waitFor(() => {
      expect(screen.getByLabelText("MANIFEST source").textContent).toContain(
        "A recovered line.",
      );
    });
  });

  it("restores a stored draft over the starter a missing MANIFEST opens on", async () => {
    const empty =
      "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    const put = vi.fn(() => manifestResponse({ checksum: "m2" }));
    localStorage.setItem(
      "fluid.draft.ada.eng/MANIFEST",
      JSON.stringify({
        content: MARKDOWN.replace("Route here for eng.", "A recovered line."),
        baseChecksum: empty,
        savedAt: "2026-08-09T10:00:00Z",
      }),
    );
    serveEditor({
      "/domains/eng/manifest": (_path, init) =>
        init?.method === "PUT"
          ? put()
          : manifestResponse({ markdown: "", checksum: empty, missing: true }),
    });

    renderApp("/d/eng/manifest/edit");
    const editor = await screen.findByLabelText("MANIFEST source");
    // The seed lands first, because a missing MANIFEST has nothing else.
    await waitFor(() => {
      expect(editor.textContent).toContain("## When to Use");
    });
    expect(await screen.findByText(/unsaved draft/i)).toBeInTheDocument();
    await userEvent.click(
      screen.getByRole("button", { name: "Restore draft" }),
    );

    // The draft replaces the seed rather than landing beside it, and the
    // save still creates the file under the empty text's checksum.
    await waitFor(() => {
      expect(editor.textContent).toContain("A recovered line.");
    });
    expect(editor.textContent).not.toContain("## When to Use");
    await userEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => {
      expect(put).toHaveBeenCalled();
    });
    expect(firstIfMatch()).toBe(`"${empty}"`);
  });

  it("discarding the draft keeps the server text and drops the banner", async () => {
    localStorage.setItem(
      "fluid.draft.ada.eng/MANIFEST",
      JSON.stringify({
        content: "something else entirely",
        baseChecksum: "m1",
        savedAt: "",
      }),
    );
    serveEditor();
    renderApp("/d/eng/manifest/edit");
    await screen.findByText(/unsaved draft/i);
    await userEvent.click(
      screen.getByRole("button", { name: "Discard draft" }),
    );
    await waitFor(() => {
      expect(screen.queryByText(/unsaved draft/i)).not.toBeInTheDocument();
    });
    expect(localStorage.getItem("fluid.draft.ada.eng/MANIFEST")).toBeNull();
    expect(screen.getByLabelText("MANIFEST source").textContent).toContain(
      "Route here for eng.",
    );
  });
});

describe("the MANIFEST editor and a changed domain name", () => {
  const NAMED =
    "---\ntitle: Eng\ndomain_name: eng\n---\n\n# Eng\n\nRoute here for eng.\n";

  /** The PUT bodies and rename bodies the mock has seen, parsed. */
  function sent(method: string, path: string) {
    return apiMock.mock.calls
      .filter(
        ([p, init]) =>
          String(p).startsWith(path) && (init?.method ?? "GET") === method,
      )
      .map(([, init]) => JSON.parse(init?.body as string) as unknown);
  }

  /** Replace the name in the live buffer, as an edit of that line. */
  function setName(editor: HTMLElement, name: string) {
    const host = editor.closest(".cm-editor");
    const view = host ? EditorView.findFromDOM(host as HTMLElement) : null;
    if (!view) {
      throw new Error("no EditorView is mounted on the buffer");
    }
    const text = view.state.doc.toString();
    const at = text.indexOf("domain_name: eng");
    act(() => {
      view.dispatch({
        changes: {
          from: at + "domain_name: ".length,
          to: at + "domain_name: eng".length,
          insert: name,
        },
      });
    });
    return view;
  }

  function serveNamed(extra: Record<string, Answer> = {}) {
    const put = vi.fn(() =>
      manifestResponse({ markdown: NAMED, checksum: "m2" }),
    );
    serveEditor({
      "/domains/eng/manifest": (_path, init) =>
        init?.method === "PUT" ? put() : manifestResponse({ markdown: NAMED }),
      ...extra,
    });
    return put;
  }

  async function openDialog() {
    renderApp("/d/eng/manifest/edit");
    const editor = await screen.findByLabelText("MANIFEST source");
    await waitFor(() => {
      expect(editor.textContent).toContain("domain_name: eng");
    });
    const view = setName(editor, "ops");
    await screen.findByText("Unsaved changes");
    await userEvent.click(screen.getByRole("button", { name: "Save" }));
    const dialog = await screen.findByRole("dialog", {
      name: "You changed the domain name",
    });
    return { dialog, view };
  }

  it("asks before it saves a new name and writes nothing meanwhile", async () => {
    const put = serveNamed();
    const { dialog } = await openDialog();
    expect(
      within(dialog).getByText("The MANIFEST now says ops instead of eng."),
    ).toBeVisible();
    expect(put).not.toHaveBeenCalled();
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("puts the old name back on Undo the name change and saves nothing", async () => {
    const put = serveNamed();
    const { dialog, view } = await openDialog();
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Undo the name change" }),
    );
    await waitFor(() => {
      expect(view.state.doc.toString()).toContain("domain_name: eng");
    });
    expect(view.state.doc.toString()).not.toContain("ops");
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(put).not.toHaveBeenCalled();
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("Escape gives the focus back to Save, which opened it", async () => {
    serveNamed();
    await openDialog();
    await userEvent.keyboard("{Escape}");
    await waitFor(() => {
      expect(screen.getByRole("button", { name: "Save" })).toHaveFocus();
    });
  });

  it("gives the focus back to a Save that was clicked in Safari", async () => {
    serveNamed();
    renderApp("/d/eng/manifest/edit");
    const editor = await screen.findByLabelText("MANIFEST source");
    await waitFor(() => {
      expect(editor.textContent).toContain("domain_name: eng");
    });
    setName(editor, "ops");
    await screen.findByText("Unsaved changes");
    // Safari gives a clicked button no focus, the page around it has it.
    screen.getByRole("main").focus();
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await screen.findByRole("dialog");
    await userEvent.keyboard("{Escape}");
    await waitFor(() => {
      expect(screen.getByRole("button", { name: "Save" })).toHaveFocus();
    });
    // From the keyboard it is the text again, also after a click on Save.
    editor.focus();
    await userEvent.keyboard("{Control>}s{/Control}");
    await screen.findByRole("dialog");
    await userEvent.keyboard("{Escape}");
    await waitFor(() => {
      expect(editor).toHaveFocus();
    });
  });

  it("Save has the focus again while it saves, and sends once", async () => {
    let answer: (value: unknown) => void = () => undefined;
    let sent = 0;
    const waits = new Promise((resolve) => {
      answer = resolve;
    });
    serveNamed({
      "/domains/eng/manifest": (_path, init) =>
        init?.method === "PUT"
          ? ((sent += 1), waits)
          : manifestResponse({ markdown: NAMED }),
    });
    const { dialog } = await openDialog();
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Save without renaming" }),
    );
    const save = await screen.findByRole("button", { name: "Save" });
    await waitFor(() => {
      expect(save).toHaveFocus();
      expect(save).toHaveAttribute("aria-disabled", "true");
    });
    await userEvent.keyboard("{Enter}{Enter}");
    expect(sent).toBe(1);
    answer(manifestResponse({ markdown: NAMED, checksum: "m2" }));
    await waitFor(() => {
      expect(save).not.toHaveAttribute("aria-disabled");
    });
    expect(save).toHaveFocus();
  });

  it("a second press on Save without renaming does not stop Save and leave", async () => {
    let answer: (value: unknown) => void = () => undefined;
    const waits = new Promise((resolve) => {
      answer = resolve;
    });
    serveNamed({
      "/domains/eng/manifest": (_path, init) =>
        init?.method === "PUT" ? waits : manifestResponse({ markdown: NAMED }),
    });
    renderApp("/d/eng/manifest/edit");
    const editor = await screen.findByLabelText("MANIFEST source");
    await waitFor(() => {
      expect(editor.textContent).toContain("domain_name: eng");
    });
    const view = setName(editor, "ops");
    await screen.findByText("Unsaved changes");
    const ask = async () => {
      await userEvent.click(screen.getByRole("button", { name: "Done" }));
      (await screen.findByRole("button", { name: "Save and leave" })).focus();
      await userEvent.keyboard("{Enter}");
      return screen.findByRole("button", { name: "Save without renaming" });
    };
    // Whoever stays goes on in the text.
    await ask();
    await userEvent.keyboard("{Escape}");
    await waitFor(() => {
      expect(editor).toHaveFocus();
    });
    (await ask()).focus();
    await userEvent.keyboard("{Enter}");
    await settled();
    const before = view.state.doc.toString();
    await userEvent.keyboard("{Enter}");
    expect(view.state.doc.toString()).toBe(before);
    expect(editor).not.toHaveFocus();
    answer(
      manifestResponse({
        markdown: NAMED.replace("domain_name: eng", "domain_name: ops"),
        checksum: "m2",
      }),
    );
    expect(
      await screen.findByRole("heading", { name: "eng", level: 1 }),
    ).toBeInTheDocument();
  });

  for (const from of ["Done", "Save"]) {
    it(`an Enter held on ${from} answers no question`, async () => {
      const put = serveNamed();
      renderApp("/d/eng/manifest/edit");
      const editor = await screen.findByLabelText("MANIFEST source");
      await waitFor(() => {
        expect(editor.textContent).toContain("domain_name: eng");
      });
      const view = setName(editor, "ops");
      await screen.findByText("Unsaved changes");
      const user = userEvent.setup();
      screen.getByRole("button", { name: from }).focus();
      await user.keyboard("{Enter>}");
      const dialog = await screen.findByRole("dialog", {
        name:
          from === "Done" ? "Leave the editor?" : "You changed the domain name",
      });
      expect([repeatEnter(), repeatEnter()]).toEqual([false, false]);
      expect(dialog).toBeVisible();
      expect(view.state.doc.toString()).toContain("domain_name: ops");
      expect(put).not.toHaveBeenCalled();
    });
  }

  it("a leave that hard errors refuse does not ride on the next save", async () => {
    let errors = 0;
    let checked = 0;
    const put = serveNamed({
      "/validate": () => {
        checked += 1;
        return { findings: [], errors };
      },
    });
    renderApp("/d/eng/manifest/edit");
    const editor = await screen.findByLabelText("MANIFEST source");
    await waitFor(() => {
      expect(editor.textContent).toContain("domain_name: eng");
    });
    const view = setName(editor, "ops");
    await screen.findByText("Unsaved changes");
    await userEvent.click(screen.getByRole("button", { name: "Done" }));
    await userEvent.click(
      await screen.findByRole("button", { name: "Save and leave" }),
    );
    const keep = await screen.findByRole("button", {
      name: "Save without renaming",
    });
    // The findings come in late, while the question is open.
    errors = 1;
    act(() => {
      view.dispatch({
        changes: { from: view.state.doc.length, insert: "More.\n" },
      });
    });
    await screen.findByText(/hard error block saving/);
    await userEvent.click(keep);
    await waitFor(() => {
      expect(editor).toHaveFocus();
    });
    expect(put).not.toHaveBeenCalled();

    // Put right and saved, the person stays.
    errors = 0;
    const before = checked;
    act(() => {
      view.dispatch({
        changes: { from: view.state.doc.length, insert: "Right.\n" },
      });
    });
    await waitFor(() => {
      expect(checked).toBeGreaterThan(before);
    });
    const save = screen.getByRole("button", { name: "Save" });
    await waitFor(() => {
      expect(save).toBeEnabled();
    });
    await userEvent.click(save);
    await userEvent.click(
      await screen.findByRole("button", { name: "Save without renaming" }),
    );
    await waitFor(() => {
      expect(put).toHaveBeenCalledTimes(1);
    });
    await settled();
    expect(screen.getByLabelText("MANIFEST source")).toBeVisible();
  });

  it("the key that answered Save and leave does not undo the name", async () => {
    const put = serveNamed();
    renderApp("/d/eng/manifest/edit");
    const editor = await screen.findByLabelText("MANIFEST source");
    await waitFor(() => {
      expect(editor.textContent).toContain("domain_name: eng");
    });
    const view = setName(editor, "ops");
    await screen.findByText("Unsaved changes");
    await userEvent.click(screen.getByRole("button", { name: "Done" }));
    (await screen.findByRole("button", { name: "Save and leave" })).focus();
    const user = userEvent.setup();
    await user.keyboard("{Enter>}");
    expect(
      await screen.findByRole("button", { name: "Undo the name change" }),
    ).toHaveFocus();
    // A repeat, which would press the button if nothing held it back.
    expect(repeatEnter()).toBe(false);
    expect(screen.getByRole("dialog")).toBeVisible();
    expect(view.state.doc.toString()).toContain("domain_name: ops");
    // Let go and pressed again, it answers.
    await user.keyboard("{/Enter}{Enter}");
    await waitFor(() => {
      expect(screen.queryByRole("dialog")).toBeNull();
    });
    expect(view.state.doc.toString()).toContain("domain_name: eng");
    expect(put).not.toHaveBeenCalled();
  });

  it("saves as typed with rename keep on Save without renaming", async () => {
    const put = serveNamed();
    const { dialog } = await openDialog();
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Save without renaming" }),
    );
    await waitFor(() => {
      expect(put).toHaveBeenCalled();
    });
    expect(sent("PUT", "/domains/eng/manifest")).toEqual([
      {
        markdown: NAMED.replace("domain_name: eng", "domain_name: ops"),
        rename: "keep",
      },
    ]);
    expect(sent("POST", "/domains/eng/rename")).toEqual([]);
  });

  it("saves the old name with the other edits, then renames the domain", async () => {
    const put = serveNamed({
      "/domains/eng/rename": () => ({
        domain: "ops",
        previous: "eng",
        local_only: false,
        manifest_written: true,
        manifest_draft: false,
        rewritten: [],
        left_behind: [],
        aliases: ["eng"],
        shadows: [],
      }),
    });
    const { dialog, view } = await openDialog();
    act(() => {
      view.dispatch({
        changes: { from: view.state.doc.length, insert: "More prose.\n" },
      });
    });
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Rename the domain" }),
    );
    await waitFor(() => {
      expect(sent("POST", "/domains/eng/rename")).toHaveLength(1);
    });
    expect(put).toHaveBeenCalledTimes(1);
    expect(sent("PUT", "/domains/eng/manifest")).toEqual([
      { markdown: `${NAMED}More prose.\n` },
    ]);
    expect(sent("POST", "/domains/eng/rename")).toEqual([
      { name: "ops", local_only: false },
    ]);
  });

  it("says in words when the rename fails after the save", async () => {
    const put = serveNamed({
      "/domains/eng/rename": () => {
        throw new ApiProblem(409, "name taken", "The name ops is taken.");
      },
    });
    const { dialog } = await openDialog();
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Rename the domain" }),
    );
    expect(await screen.findByText(/The name ops is taken/)).toBeVisible();
    expect(put).toHaveBeenCalledTimes(1);
    expect(screen.getByLabelText("MANIFEST source")).toBeVisible();

    // A later save that renames nothing lands, and the old complaint goes.
    const view = EditorView.findFromDOM(
      screen
        .getByLabelText("MANIFEST source")
        .closest(".cm-editor") as HTMLElement,
    );
    act(() => {
      view?.dispatch({
        changes: { from: view.state.doc.length, insert: "More.\n" },
      });
    });
    await userEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => {
      expect(put).toHaveBeenCalledTimes(2);
    });
    await waitFor(() => {
      expect(screen.queryByText(/The name ops is taken/)).toBeNull();
    });
  });

  it("closes on Escape and saves nothing", async () => {
    const put = serveNamed();
    const { view } = await openDialog();
    await userEvent.keyboard("{Escape}");
    await waitFor(() => {
      expect(screen.queryByRole("dialog")).toBeNull();
    });
    expect(put).not.toHaveBeenCalled();
    expect(view.state.doc.toString()).toContain("domain_name: ops");
  });

  it("keeps the choice through a 412 and the overwrite that retries", async () => {
    let calls = 0;
    const put = vi.fn(() => {
      calls += 1;
      if (calls === 1) {
        throw new ApiProblem(412, "stale", "The MANIFEST changed.", {
          current_etag: '"m9"',
          current_content: NAMED,
        });
      }
      return manifestResponse({ markdown: NAMED, checksum: "m10" });
    });
    serveEditor({
      "/domains/eng/manifest": (_path, init) =>
        init?.method === "PUT" ? put() : manifestResponse({ markdown: NAMED }),
    });
    const { dialog } = await openDialog();
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Save without renaming" }),
    );
    await userEvent.click(
      await screen.findByRole("button", { name: "Save mine over it" }),
    );
    await waitFor(() => {
      expect(put).toHaveBeenCalledTimes(2);
    });
    const bodies = sent("PUT", "/domains/eng/manifest");
    expect(bodies).toHaveLength(2);
    expect(bodies[1]).toEqual(bodies[0]);
    expect(bodies[1]).toMatchObject({ rename: "keep" });
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("asks when a name is added to a MANIFEST that had none", async () => {
    const put = vi.fn(() => manifestResponse({ checksum: "m2" }));
    serveEditor(savingManifest(put));
    renderApp("/d/eng/manifest/edit");
    const editor = await screen.findByLabelText("MANIFEST source");
    await waitFor(() => {
      expect(editor.textContent).toContain("title: Eng");
    });
    const host = editor.closest(".cm-editor");
    const view = EditorView.findFromDOM(host as HTMLElement);
    act(() => {
      view?.dispatch({ changes: { from: 4, insert: "domain_name: ops\n" } });
    });
    await userEvent.click(screen.getByRole("button", { name: "Save" }));
    const dialog = await screen.findByRole("dialog", {
      name: "You changed the domain name",
    });
    expect(
      within(dialog).getByText("The MANIFEST now says ops instead of eng."),
    ).toBeVisible();
    expect(put).not.toHaveBeenCalled();
  });

  it("opens no dialog when the name line is removed", async () => {
    const put = serveNamed();
    renderApp("/d/eng/manifest/edit");
    const editor = await screen.findByLabelText("MANIFEST source");
    await waitFor(() => {
      expect(editor.textContent).toContain("domain_name: eng");
    });
    const host = editor.closest(".cm-editor");
    const view = EditorView.findFromDOM(host as HTMLElement);
    const at = NAMED.indexOf("domain_name: eng\n");
    act(() => {
      view?.dispatch({
        changes: { from: at, to: at + "domain_name: eng\n".length },
      });
    });
    await userEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => {
      expect(put).toHaveBeenCalled();
    });
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("opens no dialog when the save leaves the name alone", async () => {
    const put = serveNamed();
    renderApp("/d/eng/manifest/edit");
    const editor = await screen.findByLabelText("MANIFEST source");
    await waitFor(() => {
      expect(editor.textContent).toContain("domain_name: eng");
    });
    await typeIntoBuffer(editor, "More prose.\n");
    await userEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => {
      expect(put).toHaveBeenCalled();
    });
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(sent("PUT", "/domains/eng/manifest")).toEqual([
      { markdown: `${NAMED}More prose.\n` },
    ]);
  });

  it("never opens the dialog for a name that fails validation", async () => {
    const put = serveNamed({
      "/validate": () => ({ findings: [], errors: 1 }),
    });
    renderApp("/d/eng/manifest/edit");
    const editor = await screen.findByLabelText("MANIFEST source");
    await waitFor(() => {
      expect(editor.textContent).toContain("domain_name: eng");
    });
    setName(editor, "Not A Name!");
    expect(await screen.findByText(/hard error block saving/)).toBeVisible();
    expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(put).not.toHaveBeenCalled();
  });
});
