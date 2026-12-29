/**
 * The editor screen: what it loads, who it is offered to, and what a save is
 * allowed to do.
 *
 * The whole file is the document - frontmatter included - because that is what
 * the engine writes back, and the save carries the If-Match token of the
 * version it read. A save that renamed the engram through its frontmatter
 * answers at the new address, and the editor follows it there rather than
 * leaving somebody editing a page that now 404s.
 */

import { undo } from "@codemirror/commands";
import { EditorState } from "@codemirror/state";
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
import { useSyncExternalStore } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { Awareness } from "y-protocols/awareness";
import * as Y from "yjs";

import { ApiProblem, api } from "../api/client";
import { JOIN_KEY_STORAGE } from "../api/draftLinks";
import { TEXT_NAME } from "../collab/provider";
import type { CollabConflict, CollabSession } from "../collab/useCollabSession";
import { useCollabSession } from "../collab/useCollabSession";
import type { Draft } from "../editor/drafts";
import { readDraft } from "../editor/drafts";
import { marksOnEditLine } from "../editor/marks/mode";
import { docText } from "../editor/setup";
import { SAVE_EVENT } from "../editor/useEditorSession";
import { FakeEventSource } from "../events/testSupport";
import { LAYOUT_WIDTH_KEY } from "../layoutWidth";
import {
  answersFor,
  domainsResponse,
  heldAnswer,
  meResponse,
  renderApp,
  soloCollabSession,
  userFixture,
} from "../test/harness";
import { typeText } from "../test/markKit";
import { parsedView } from "../test/parse";

// Above roughly load average 33 this file's slower tests exceed the 5000 ms
// default (a threshold effect measured 2026-08-14, plans history); the raise
// keeps a loaded machine from reading as a failure. Never raise the global
// default to hide this.
vi.setConfig({ testTimeout: 15000 });

vi.mock("../api/client", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../api/client")>();
  return { ...actual, api: vi.fn(), setCsrfToken: vi.fn() };
});

// The session hook is mocked wholesale rather than driven through a fake
// socket: what this file is about is the screen's two surfaces, and the hook
// has its own tests next door. `importOriginal` keeps `fileSpace`, which the
// screen imports from the same module, real.
const fieldKit = vi.hoisted(() => ({
  settle: null as null | (() => Promise<string | null>),
}));

vi.mock("../editor/diagram/draws", async (importOriginal) => {
  const real = await importOriginal<typeof import("../editor/diagram/draws")>();
  return {
    ...real,
    settleFieldDraft: (view: Parameters<typeof real.settleFieldDraft>[0]) =>
      fieldKit.settle === null
        ? real.settleFieldDraft(view)
        : fieldKit.settle(),
  };
});

vi.mock("../collab/useCollabSession", async (importOriginal) => {
  const actual =
    await importOriginal<typeof import("../collab/useCollabSession")>();
  return { ...actual, useCollabSession: vi.fn() };
});

const apiMock = vi.mocked(api);
const collabMock = vi.mocked(useCollabSession);

const CONTENT =
  "---\ntitle: Alpha\npermalink: alpha\nstatus: stable\ntype: engram\n---\n\n# Alpha\n\nA rule.\n";

/** The detail payload, in the engine's own shape. */
function detailResponse(overrides: Record<string, unknown> = {}) {
  return {
    domain: "eng",
    permalink: "alpha",
    title: "Alpha",
    url: "crystalline://eng/alpha",
    path: "alpha.md",
    content: CONTENT,
    checksum: "3f8a1c05e2",
    frontmatter: { engram_type: "engram", status: "stable", tags: [] },
    observations: [],
    relations: [],
    links: [],
    ...overrides,
  };
}

/** The neighborhood, which is what says where a resolved wikilink landed. */
function graphResponse() {
  return {
    nodes: [
      {
        id: 1,
        domain: "eng",
        permalink: "alpha",
        title: "Alpha",
        status: "stable",
        type: "engram",
      },
      {
        id: 2,
        domain: "eng",
        permalink: "beta",
        title: "Beta",
        status: "stable",
        type: "engram",
      },
    ],
    edges: [{ from: 1, to: 2, rel_type: "links_to" }],
    truncated: false,
  };
}

function serveEditor(
  routes: Record<string, (path: string, init?: RequestInit) => unknown> = {},
) {
  apiMock.mockImplementation(
    answersFor({
      "/auth/me": () => meResponse({ user: userFixture() }),
      "/domains": domainsResponse,
      "/domains/eng/engrams/alpha": () => detailResponse(),
      // The editor asks for the neighborhood too: it is what turns a
      // reference the index resolved into somewhere the chip can point.
      "/graph": () => graphResponse(),
      "/validate": () => ({ findings: [], errors: 0 }),
      ...routes,
    }),
  );
}

/** The parsed body of the `index`th PUT the mock has seen, in call order. */
function putBody(index: number): unknown {
  const calls = apiMock.mock.calls.filter(([, init]) => init?.method === "PUT");
  const body = calls[index]?.[1]?.body;
  if (typeof body !== "string") {
    throw new Error(`no PUT body at index ${index}`);
  }
  return JSON.parse(body) as unknown;
}

/** The `If-Match` header of the `index`th PUT the mock has seen. */
function putIfMatch(index: number): string | undefined {
  const calls = apiMock.mock.calls.filter(([, init]) => init?.method === "PUT");
  const headers = calls[index]?.[1]?.headers as
    Record<string, string> | undefined;
  return headers?.["If-Match"];
}

/**
 * Save the way an author would, saying which way that is: the Save button,
 * which stands only while a solo buffer holds unsaved text, or the keyboard
 * (Mod-S), which reaches the same `requestSave` on a clean buffer and in a
 * room. Each call names the one it expects, so a Save that is missing or
 * present when it should not be fails the test rather than being stepped
 * around.
 */
async function saveNow(by: "button" | "keyboard"): Promise<void> {
  if (by === "button") {
    const button = await screen.findByRole("button", { name: "Save" });
    await waitFor(() => {
      expect(button).toBeEnabled();
    });
    await userEvent.click(button);
    return;
  }
  // A clean buffer, or a room: no Save button stands, and the keyboard is
  // the way to save.
  expect(screen.queryByRole("button", { name: "Save" })).toBeNull();
  screen.getByLabelText("Engram source").focus();
  await userEvent.keyboard("{Control>}s{/Control}");
}

/** Type at the end of the buffer, as an author adding a line would. */
function typeAtEnd(editor: HTMLElement, text: string): void {
  const view = mountedView(editor);
  act(() => {
    const end = view.state.doc.length;
    view.dispatch({
      changes: { from: end, insert: text },
      selection: { anchor: end + text.length },
      userEvent: "input.type",
    });
  });
}

/** A validate route that refuses the buffer with one hard error. */
function refusedByFindings() {
  return {
    "/validate": () => ({
      errors: 1,
      findings: [
        {
          rule: "E001",
          severity: "error",
          message: "frontmatter will not parse",
          line: 1,
          fix: null,
        },
      ],
    }),
  };
}

/**
 * An edit the save gate will not accept: the buffer is dirty, so there is text
 * to lose, and the findings hold the write back.
 */
async function typeUnsavableStatus() {
  const status = await screen.findByLabelText("Status");
  await userEvent.clear(status);
  await userEvent.type(status, "brewing");
  await userEvent.tab();
  await waitFor(() => {
    expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();
  });
}

/**
 * A joined room over a real Y.Text, so the binding under test is the real
 * `yCollab` one: a remote edit here is an actual Yjs update, not a prop.
 */
function joinedSession(overrides: Partial<CollabSession> = {}) {
  const doc = new Y.Doc();
  const ytext = doc.getText(TEXT_NAME);
  ytext.insert(0, CONTENT);
  const awareness = new Awareness(doc);
  awareness.setLocalStateField("user", {
    name: "Ada Lovelace",
    color: "#0ea5e9",
    colorLight: "#0ea5e933",
  });
  const flush = vi.fn();
  const session: CollabSession = {
    ...soloCollabSession(),
    mode: "collab",
    ytext,
    awareness,
    epoch: "e1",
    status: "connected",
    participants: [
      { name: "Ada Lovelace", color: "#0ea5e9", self: true, agent: false },
      { name: "Grace Hopper", color: "#f59e0b", self: false, agent: false },
    ],
    flush,
    ...overrides,
  };
  collabMock.mockReturnValue(session);
  return { session, doc, ytext, flush };
}

/** A live room session the test can change while the editor is mounted. */
function liveRoom() {
  const first = joinedSession({ live: true });
  let current: CollabSession = first.session;
  const listeners = new Set<() => void>();
  collabMock.mockImplementation(() =>
    useSyncExternalStore(
      (listener) => {
        listeners.add(listener);
        return () => listeners.delete(listener);
      },
      () => current,
    ),
  );
  return {
    ytext: first.ytext,
    set: (next: Partial<CollabSession>) => {
      act(() => {
        current = { ...current, ...next };
        for (const listener of listeners) {
          listener();
        }
      });
    },
  };
}

/** The mounted buffer's own view - `view.dom` is where SAVE_EVENT travels. */
function mountedView(content: HTMLElement): EditorView {
  const host = content.closest(".cm-editor");
  const view = host ? EditorView.findFromDOM(host as HTMLElement) : null;
  if (!view) {
    throw new Error("no EditorView is mounted on the buffer");
  }
  return view;
}

/**
 * The screen's own buffer, up and fully parsed.
 *
 * The last line is what makes the decoration assertions in this file mean
 * something. The buffer belongs to the screen rather than to the test, so the
 * parse cannot be finished on the state before mounting the way the editor
 * unit tests do it; it is finished through the mounted view instead, which is
 * the same path the idle `parseWorker` takes. Without it these tests read
 * whatever of the syntax tree fitted in CodeMirror's 20ms wall-clock budget,
 * and under load that was measured here twice: "# Alpha" still carrying its
 * heading mark, and a json fence still drawn in the prose face.
 */
async function openBuffer(shows = "A rule."): Promise<HTMLElement> {
  const editor = await screen.findByLabelText("Engram source");
  await waitFor(() => {
    expect(editor.textContent).toContain(shows);
  });
  parsedView(mountedView(editor));
  return editor;
}

/**
 * Insert a table the way the bar now offers one: the button opens a size
 * picker, and the default cell under the keyboard reproduces exactly what the
 * button used to insert on its own. The grid is portalled out of the toolbar,
 * so only the trigger can be looked up inside it.
 *
 * Every table these tests need arrives through that route rather than by
 * dispatching one into the buffer, which would be the shorter way in: what
 * each of them is worth is the real route. One undo takes the picker's
 * insertion back out, the fold guard survives it, and a room sees exactly one
 * write from it - three properties a hand-dispatched table would quietly stop
 * proving while the tests kept passing. The route lives here once, so the
 * next change to it is one edit.
 */
async function insertTable(bar?: HTMLElement): Promise<void> {
  const trigger = bar
    ? within(bar).getByRole("button", { name: "Insert table" })
    : screen.getByRole("button", { name: "Insert table" });
  await userEvent.click(trigger);
  await userEvent.click(
    await screen.findByRole("button", { name: "2 columns by 2 rows" }),
  );
  // The table these tests then act on is found through the syntax tree, and
  // the parse of the buffer the insertion just changed is cut off after 20ms
  // of wall clock - so on a loaded machine the verbs would be asked about a
  // table that is not in the tree yet. The screen builds its own buffer, so
  // the parse is finished through the mounted view rather than through the
  // state. It lives here because every table these tests use comes through
  // this route.
  parsedView(mountedView(screen.getByLabelText("Engram source")));
}

/**
 * A PUT answered as the server answers one: with the text it stored, which is
 * the text that was sent. A mock that answered with the old content would
 * leave the buffer unsaved after every save.
 */
function stored(
  init: RequestInit | undefined,
  overrides: Record<string, unknown> = {},
) {
  return detailResponse({
    ...overrides,
    content: (JSON.parse(init?.body as string) as { content: string }).content,
  });
}

/**
 * A PUT that stays in flight until the test lets it land, which is what makes
 * "the buffer moved while the save was out" a thing a test can arrange rather
 * than a race it has to hope for.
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
    return detailResponse({ checksum: "next111" });
  });
  return { put, land: () => land() };
}

/**
 * Let everything a landed save scheduled flush, a navigation included.
 *
 * An assertion that a screen did NOT leave has to outlast whatever would have
 * taken it away: the transport navigates before react-query's own success
 * handler raises the notice, so a check made the moment the notice appears can
 * beat the router's render and pass while the navigation is still on its way.
 */
async function settled(): Promise<void> {
  await act(async () => {
    await new Promise((resolve) => {
      setTimeout(resolve, 0);
    });
  });
}

/** Every PUT the api mock has seen. */
function puts() {
  return apiMock.mock.calls.filter(([, init]) => init?.method === "PUT");
}

/** Every read of this domain's tree, in order. */
function trees(): string[] {
  return apiMock.mock.calls
    .map(([path]) => path)
    .filter((path) => path.startsWith("/domains/eng/tree"));
}

beforeEach(() => {
  apiMock.mockReset();
  collabMock.mockReset();
  // Every test that is not about the room runs on the solo surface, exactly
  // as the screen behaved before there was a session to join.
  collabMock.mockReturnValue(soloCollabSession());
  localStorage.clear();
  // The join lives in session storage, and a leftover one would put the next
  // test's editor inside somebody else's draft.
  sessionStorage.clear();
});

afterEach(() => {
  // The change-stream case stubs the global `EventSource`; every other case
  // runs with the shell's stream inert, as jsdom has none.
  vi.unstubAllGlobals();
});

describe("the engram editor's tab title", () => {
  it("names the page by the engram it edits, and not-found by Fluid", async () => {
    serveEditor();
    const { unmount } = renderApp("/d/eng/edit/alpha");
    await openBuffer();
    expect(document.title).toBe("Alpha - Fluid");
    unmount();
    expect(document.title).toBe("Fluid");
  });
});

describe("the engram editor on a domain GitHub governs", () => {
  /** A viewer's session, with `row` folded into the listing's one domain. */
  function serveViewer(row: Record<string, unknown>) {
    serveEditor({
      "/auth/me": () => meResponse({ user: userFixture({ role: "viewer" }) }),
      "/domains": () => ({
        ...domainsResponse(),
        domains: [{ ...domainsResponse().domains[0], ...row }],
      }),
    });
  }

  it("lets an instance viewer with GitHub write edit and save", async () => {
    serveViewer({ may_share: true });
    renderApp("/d/eng/edit/alpha");
    const editor = await openBuffer();
    typeAtEnd(editor, "x");
    expect(screen.getByRole("button", { name: "Save" })).toBeInTheDocument();
  });

  it("opens no editor for a GitHub reader", async () => {
    serveViewer({ may_share: false, read_only: true });
    renderApp("/d/eng/edit/alpha");
    expect(await screen.findByText(/not found/i)).toBeInTheDocument();
    expect(screen.queryByLabelText("Engram source")).toBeNull();
  });

  it("keeps the role rule for a server that sends no per-domain answer", async () => {
    serveViewer({});
    renderApp("/d/eng/edit/alpha");
    expect(await screen.findByText(/not found/i)).toBeInTheDocument();
    expect(screen.queryByLabelText("Engram source")).toBeNull();
  });
});

describe("the engram editor", () => {
  it("keeps the bytes and the caret when the marks setting flips, and the next key lands at the caret", async () => {
    serveEditor();
    renderApp("/d/eng/edit/alpha");
    const editor = await openBuffer();
    const view = mountedView(editor);
    expect(view.state.facet(marksOnEditLine)).toBe(false);
    const at = view.state.doc.toString().indexOf("rule");
    act(() => {
      view.dispatch({ selection: { anchor: at } });
    });
    const before = docText(view.state);

    const menu = userEvent.setup();
    await menu.click(
      await screen.findByRole("button", { name: "Ada Lovelace" }),
    );
    await menu.click(
      await screen.findByRole("menuitemcheckbox", {
        name: "Show Markdown marks on the line I edit",
      }),
    );

    await waitFor(() => {
      expect(view.state.facet(marksOnEditLine)).toBe(true);
    });
    expect(docText(view.state)).toBe(before);
    expect(view.state.selection.main.head).toBe(at);
    expect(view.state.selection.ranges).toHaveLength(1);

    act(() => {
      typeText(view, "X");
    });
    expect(docText(view.state)).toBe(
      `${before.slice(0, at)}X${before.slice(at)}`,
    );
  });

  it("builds the buffer showing marks, first frame and after a draft rebuild, for a person who has the setting on", async () => {
    localStorage.setItem("fluid-marks-on-edit-line", "on");
    localStorage.setItem(
      "fluid.draft.ada.eng/alpha",
      JSON.stringify({
        content: CONTENT.replace("A rule.", "A recovered rule."),
        baseChecksum: "3f8a1c05e2",
        savedAt: "2026-08-09T10:00:00Z",
      }),
    );
    // The states the screen builds, read before any effect can correct them.
    const built: EditorState[] = [];
    const create = EditorState.create.bind(EditorState);
    vi.spyOn(EditorState, "create").mockImplementation((config) => {
      const state = create(config);
      built.push(state);
      return state;
    });
    serveEditor();
    renderApp("/d/eng/edit/alpha");
    const editor = await openBuffer();
    const first = built.find((state) =>
      state.doc.toString().includes("A rule."),
    );
    expect(first?.facet(marksOnEditLine)).toBe(true);
    expect(mountedView(editor).state.facet(marksOnEditLine)).toBe(true);

    // Restoring a draft rebuilds the state on the same view, and nothing
    // else reapplies the setting afterwards.
    await userEvent.click(
      await screen.findByRole("button", { name: "Restore draft" }),
    );
    await waitFor(() => {
      expect(screen.getByLabelText("Engram source").textContent).toContain(
        "A recovered rule.",
      );
    });
    expect(
      mountedView(screen.getByLabelText("Engram source")).state.facet(
        marksOnEditLine,
      ),
    ).toBe(true);
  });

  it("loads the exact file text into the buffer", async () => {
    serveEditor();
    renderApp("/d/eng/edit/alpha");
    const editor = await openBuffer();
    // Frontmatter is in the buffer too: the whole file is the document. In
    // preview mode the block is hidden - the Details rail is the metadata
    // surface there, and no chip stands in its place - so the plain text of
    // it is what Raw shows, which is the mode that shows the file as written.
    expect(editor.textContent).not.toContain("permalink: alpha");
    expect(editor.textContent).not.toContain("Frontmatter");
    await userEvent.click(screen.getByRole("button", { name: "Raw" }));
    await waitFor(() => {
      expect(screen.getByLabelText("Engram source").textContent).toContain(
        "permalink: alpha",
      );
    });
  });

  it("offers the crystalline:// address beside the permalink while editing", async () => {
    serveEditor();

    renderApp("/d/eng/edit/alpha");
    await screen.findByRole("heading", { name: "Editing Alpha" });

    // The address is what a person hands an agent to join this document, and
    // the editor is where they are when they want to.
    const copy = screen.getByRole("button", {
      name: "Copy crystalline:// address",
    });
    expect(copy).toBeVisible();
    // CopyAddress draws its own wrapper span around the button and its live
    // region, so the title row - which is what has to hold both the
    // permalink and this control - is two hops up from the button.
    expect(copy.parentElement?.parentElement?.textContent).toContain("alpha");
  });

  it("draws no section links in the buffer", async () => {
    serveEditor();

    renderApp("/d/eng/edit/alpha");
    await screen.findByRole("heading", { name: "Editing Alpha" });

    // The editor is a buffer with its own preview decorations and never
    // mounts the reading renderer at all, so there is nothing here to link
    // into: an anchor names a heading on a page, and this is the text before
    // it is one.
    expect(
      screen.queryByRole("button", { name: "Link to this section" }),
    ).toBeNull();
  });

  it("wears Raw as a word at the end of the toolbar, with a hint on what it shows", async () => {
    serveEditor();
    renderApp("/d/eng/edit/alpha");
    await screen.findByLabelText("Engram source");

    // Raw is the way to the frontmatter as text now that the preview hides
    // the block, so it says its name: the visible word is the accessible
    // name, and it stands in the format bar's row, past the verbs.
    const raw = screen.getByRole("button", { name: "Raw" });
    expect(raw).toHaveTextContent("Raw");
    expect(
      within(screen.getByRole("toolbar", { name: "Formatting" })).getByRole(
        "button",
        { name: "Raw" },
      ),
    ).toBe(raw);
    expect(raw).not.toHaveAttribute("title");
    raw.focus();
    expect(await screen.findByRole("tooltip")).toHaveTextContent(
      "frontmatter included",
    );
  });

  it("says what Save and Done promise in the app's tooltip, not the browser's", async () => {
    serveEditor();
    renderApp("/d/eng/edit/alpha");
    const editor = await openBuffer();
    // Save stands only while there is unsaved text.
    typeAtEnd(editor, "x");

    // One row, one tooltip idiom. Raw's hint is the app's own surface after
    // the app's own delay; a native `title` on the two controls beside it drew
    // a second surface, a beat later, in a font this page does not choose.
    const save = screen.getByRole("button", { name: "Save" });
    const close = screen.getByRole("button", { name: "Done" });
    expect(save).not.toHaveAttribute("title");
    expect(close).not.toHaveAttribute("title");

    await userEvent.hover(save);
    expect(
      await screen.findByRole("tooltip", {}, { timeout: 2000 }),
    ).toHaveTextContent("Save and keep editing");
  });

  it("renders live preview and hands the raw text back on demand", async () => {
    serveEditor();
    renderApp("/d/eng/edit/alpha");
    const editor = await openBuffer();
    // The cursor sits at the top of the document, so the heading line is
    // inactive and its marker is folded away.
    expect(editor.textContent).toContain("Alpha");
    expect(editor.textContent).not.toContain("# Alpha");

    const raw = screen.getByRole("button", { name: "Raw" });
    expect(raw).toHaveAttribute("aria-pressed", "false");
    await userEvent.click(raw);
    expect(raw).toHaveAttribute("aria-pressed", "true");
    // The state is visible as well as announced. Asserted as "the pressed
    // face brings its own color and drops the unpressed one" rather than as
    // pixels: accent utilities layered ON TOP of the ghost tier's own color
    // lose to it in the emitted stylesheet, which is a silent failure with
    // no other test signal.
    expect(raw.className).toContain("bg-accent-100");
    expect(raw.className).not.toContain("text-slate-600");
    // Decorations off: the same buffer, now showing exactly what is in it.
    await waitFor(() => {
      expect(screen.getByLabelText("Engram source").textContent).toContain(
        "# Alpha",
      );
    });

    await userEvent.click(screen.getByRole("button", { name: "Raw" }));
    await waitFor(() => {
      expect(screen.getByLabelText("Engram source").textContent).not.toContain(
        "# Alpha",
      );
    });
    // Nothing the toggle did was an edit: the file is unchanged either way.
    expect(screen.queryByText("Unsaved changes")).not.toBeInTheDocument();
    await saveNow("keyboard");
    await screen.findByText("Saved");
    expect(putBody(0)).toEqual({ content: CONTENT });
  });

  it("inserts a table from the format bar and leaves one undo behind", async () => {
    serveEditor();
    renderApp("/d/eng/edit/alpha");
    const editor = await openBuffer();

    const bar = screen.getByRole("toolbar", { name: "Formatting" });
    const view = mountedView(editor);
    // The cursor opens at the top of the file, which is inside the
    // frontmatter; an author inserting a table has it down in the prose.
    act(() => {
      view.dispatch({ selection: { anchor: view.state.doc.length } });
    });
    await insertTable(bar);

    // The skeleton landed once - a second copy would be the command
    // dispatching twice - and the caret went back to the buffer, which is
    // where the next thing typed belongs.
    const text = docText(view.state);
    expect(text.split("| Column | Column |")).toHaveLength(2);
    expect(text).toContain("| --- | --- |");
    expect(view.hasFocus).toBe(true);
    await screen.findByText("Unsaved changes");

    // One undo takes the whole block back out. The command tags itself
    // `input` rather than `input.type`, which is what keeps the history from
    // folding it into the typing around it - or splitting it per character.
    act(() => {
      undo(view);
    });
    expect(docText(view.state)).toBe(CONTENT);
  });

  /**
   * The format bar's "Attach a file" against a domain with no files yet:
   * the PUT stores the file where it was asked to.
   */
  async function attachThroughPicker(): Promise<void> {
    const input =
      document.querySelector<HTMLInputElement>('input[type="file"]');
    // Nothing opens a real dialog in jsdom, and the upload clicks it too.
    input?.addEventListener(
      "click",
      (event) => {
        event.preventDefault();
      },
      { once: true },
    );
    await userEvent.click(
      screen.getByRole("button", { name: "Attach a file" }),
    );
    await userEvent.upload(
      input as HTMLInputElement,
      new File(["x"], "shot.png", { type: "image/png" }),
    );
  }

  function serveFiles() {
    serveEditor({
      "/domains/eng/attachments": () => ({ attachments: [] }),
    });
    const base = apiMock.getMockImplementation();
    apiMock.mockImplementation(async (path: string, init?: RequestInit) => {
      if (path.startsWith("/domains/eng/files/") && init?.method === "PUT") {
        const stored = path.slice("/domains/eng/files/".length);
        return { path: stored, mime: "image/png", size: 1, sha256: "a" };
      }
      return await base?.(path, init);
    });
  }

  it("attaches a file at the end when no caret was placed", async () => {
    serveFiles();
    renderApp("/d/eng/edit/alpha");
    const view = mountedView(await openBuffer());
    // The untouched caret sits at the top of the file, in the frontmatter.
    expect(view.state.selection.main.head).toBe(0);
    await attachThroughPicker();
    await waitFor(() => {
      expect(docText(view.state)).toMatch(
        /# Alpha\n\nA rule\.\n\n!\[shot\.png\]\([^)]*shot\.png\)\n$/,
      );
    });
  });

  it("attaches a file below the line where the caret was placed", async () => {
    serveFiles();
    renderApp("/d/eng/edit/alpha");
    const view = mountedView(await openBuffer());
    act(() => {
      view.dispatch({
        selection: { anchor: CONTENT.indexOf("# Alpha") + "# Alpha".length },
        userEvent: "select.pointer",
      });
    });
    await attachThroughPicker();
    await waitFor(() => {
      expect(docText(view.state)).toMatch(
        /# Alpha\n\n!\[shot\.png\]\([^)]*shot\.png\)\n\n\nA rule\.\n$/,
      );
    });
  });

  it("attaches a dropped file where it was dropped", async () => {
    serveFiles();
    renderApp("/d/eng/edit/alpha");
    const editor = await openBuffer();
    const view = mountedView(editor);
    act(() => {
      view.dispatch({
        selection: { anchor: CONTENT.indexOf("# Alpha") + "# Alpha".length },
      });
    });
    const event = new Event("drop", { bubbles: true, cancelable: true });
    Object.defineProperty(event, "dataTransfer", {
      value: {
        files: [new File(["x"], "shot.png", { type: "image/png" })],
        types: ["Files"],
        getData: () => "",
      },
    });
    editor.dispatchEvent(event);
    await waitFor(() => {
      expect(docText(view.state)).toMatch(
        /# Alpha\n\n!\[shot\.png\]\([^)]*shot\.png\)\n\n\nA rule\.\n$/,
      );
    });
  });

  it("shows the table verbs only while the caret is in a table", async () => {
    // The wiring, end to end: the listener inside `surfaceExtensions`, the
    // state it writes and the prop the bar is given. The verbs themselves are
    // tested next door - what this pins is that the screen carries the
    // listener at all, which is the piece a buffer rebuild can silently drop.
    serveEditor();
    renderApp("/d/eng/edit/alpha");
    const editor = await openBuffer();
    const bar = screen.getByRole("toolbar", { name: "Formatting" });
    const view = mountedView(editor);
    expect(
      within(bar).queryByRole("button", { name: "Add column after" }),
    ).toBeNull();

    act(() => {
      view.dispatch({ selection: { anchor: view.state.doc.length } });
    });
    // Inserting a table leaves the caret in the header row of what it wrote,
    // which is the shortest honest way into a table from this screen.
    await insertTable(bar);
    // The grid chunk draws this table and takes the verbs into its own menu;
    // Raw gives the pipe source (and the bar's verbs) back.
    await waitFor(() => {
      expect(
        within(bar).queryByRole("button", { name: "Add column after" }),
      ).toBeNull();
    });
    await userEvent.click(screen.getByRole("button", { name: "Raw" }));
    await within(bar).findByRole("button", { name: "Add column after" });

    // And leaving it takes them away again.
    act(() => {
      view.dispatch({ selection: { anchor: 0 } });
    });
    await waitFor(() => {
      expect(
        within(bar).queryByRole("button", { name: "Add column after" }),
      ).toBeNull();
    });
  });

  it("keeps a format-bar insertion out of the folded frontmatter", async () => {
    // The mount-time caret sits at position 0, inside the block the summary
    // chip is hiding, and nothing has clicked into the buffer yet - the fold
    // is atomic for cursor MOTION only, so without a guard in the command the
    // table would land between the opening fence and the first key, invisible
    // behind the chip, and the file would stop parsing.
    serveEditor();
    renderApp("/d/eng/edit/alpha");
    const editor = await openBuffer();
    const view = mountedView(editor);

    await insertTable();

    expect(docText(view.state)).toBe(
      CONTENT.replace(
        "---\n\n# Alpha",
        "---\n| Column | Column |\n| --- | --- |\n|  |  |\n\n# Alpha",
      ),
    );
  });

  it("changes a heading level at once, with no question asked", async () => {
    // The engram adapter has no sections to join: an id-shaped comment under
    // a heading is ordinary text here.
    const content = CONTENT.replace(
      "A rule.",
      "A rule.\n\n## Part\n<!-- r:aaaa0001 -->\n",
    );
    serveEditor({
      "/domains/eng/engrams/alpha": () => detailResponse({ content }),
    });
    renderApp("/d/eng/edit/alpha");
    const editor = await openBuffer();
    const view = mountedView(editor);
    act(() => {
      view.dispatch({ selection: { anchor: content.indexOf("## Part") + 3 } });
    });
    const user = userEvent.setup();
    await user.click(screen.getByRole("button", { name: "Text style" }));
    await user.click(
      await screen.findByRole("menuitemradio", { name: "Heading 2" }),
    );
    expect(screen.queryByRole("alertdialog")).toBeNull();
    expect(docText(view.state)).toContain("### Part\n<!-- r:aaaa0001 -->\n");
  });

  it("offers Wiki link, which a Reflection page does not", async () => {
    serveEditor();
    renderApp("/d/eng/edit/alpha");
    await openBuffer();
    expect(
      within(screen.getByRole("toolbar", { name: "Formatting" })).getByRole(
        "button",
        { name: "Wiki link" },
      ),
    ).toBeInTheDocument();
  });

  it("runs format-bar buttons from the keyboard", async () => {
    serveEditor();
    renderApp("/d/eng/edit/alpha");
    const editor = await openBuffer();
    const bar = screen.getByRole("toolbar", { name: "Formatting" });
    const view = mountedView(editor);
    act(() => {
      view.dispatch({ selection: { anchor: view.state.doc.length } });
    });

    // Ordinary tab stops running on the ordinary button keys: Space and
    // Enter both activate, because nothing here intercepts a key - they are
    // native buttons in a named toolbar.
    within(bar).getByRole("button", { name: "Bulleted list" }).focus();
    await userEvent.keyboard(" ");
    expect(docText(view.state)).toContain("- ");

    // Diagrams sit in the Insert menu now, so the keyboard route is Enter to
    // open it on Callout, Down to Diagram, Right to open the starters on the
    // flowchart, and Enter to take it. Like the table above it, this goes
    // through the real route rather than dispatching a fence in: that the
    // keyboard still reaches a diagram, and still ends with the caret back in
    // the buffer, is what the screen is worth pinning for, and it is exactly
    // what a menu in front of the starters could break.
    within(bar).getByRole("button", { name: "Insert" }).focus();
    await userEvent.keyboard("{Enter}");
    await screen.findByRole("menuitem", { name: "Callout" });
    await userEvent.keyboard("{ArrowDown}{ArrowRight}");
    await screen.findByRole("menuitem", { name: "Flowchart" });
    await userEvent.keyboard("{Enter}");
    expect(docText(view.state)).toContain("```mermaid");
    expect(docText(view.state)).toContain("flowchart TD");
    expect(view.hasFocus).toBe(true);
  });

  it("keeps a language-tagged fence in the code face while prose is proportional", async () => {
    // The scroller is proportional now, and `tags.monospace` cannot hold a
    // fence that names a language: the nested parser mounts over the body and
    // the highlighter drops the inherited class on the way in. This asserts
    // the layer that does hold it is actually installed on the screen, in the
    // preview branch, rather than only unit-tested next door.
    const fenced = CONTENT.replace(
      "A rule.",
      'A rule.\n\n```json\n{ "answer": 42 }\n```\n',
    );
    serveEditor({
      "/domains/eng/engrams/alpha": () => detailResponse({ content: fenced }),
    });
    renderApp("/d/eng/edit/alpha");
    const editor = await openBuffer('{ "answer": 42 }');
    const body = Array.from(editor.querySelectorAll(".cm-line")).find(
      (line) => line.textContent === '{ "answer": 42 }',
    );
    expect(body?.className).toContain("cm-fence-mono");
    // And in Raw mode it is gone, because the whole buffer is mono there:
    // the face belongs to the preview layer, not to the document.
    await userEvent.click(screen.getByRole("button", { name: "Raw" }));
    await waitFor(() => {
      const raw = Array.from(
        screen.getByLabelText("Engram source").querySelectorAll(".cm-line"),
      ).find((line) => line.textContent === '{ "answer": 42 }');
      expect(raw?.className).not.toContain("cm-fence-mono");
    });
  });

  it("draws a resolved wikilink as a chip and hands the brackets back raw", async () => {
    const linked = CONTENT.replace("A rule.", "A rule about [[Beta]].");
    serveEditor({
      "/domains/eng/engrams/alpha": () =>
        detailResponse({
          content: linked,
          links: [
            {
              line: 9,
              resolved: true,
              target: { domain: null, target: "Beta" },
            },
          ],
        }),
    });
    renderApp("/d/eng/edit/alpha");
    const editor = await screen.findByLabelText("Engram source");
    // The completion is installed on the buffer whatever the toggle says.
    expect(editor).toHaveAttribute("aria-autocomplete", "list");
    // The chip appears once the neighborhood lands, which is what turns the
    // resolved reference into a place.
    await waitFor(() => {
      expect(editor.querySelector(".cm-wikilink-resolved")?.textContent).toBe(
        "Beta",
      );
    });
    expect(editor.textContent).not.toContain("[[Beta]]");

    // Raw is the file as written, brackets included.
    await userEvent.click(screen.getByRole("button", { name: "Raw" }));
    await waitFor(() => {
      expect(screen.getByLabelText("Engram source").textContent).toContain(
        "[[Beta]]",
      );
    });
    // And nothing the chips did was an edit.
    await saveNow("keyboard");
    await screen.findByText("Saved");
    expect(putBody(0)).toEqual({ content: linked });
  });

  it("draws a wikilink spelled with a domain's canonical name or an alias as resolved", async () => {
    // Registered here as `moonbase`, called `moon` by its MANIFEST and `lunar`
    // before a rename: the chips place both spellings through the same table
    // the reading page uses.
    const linked = CONTENT.replace(
      "A rule.",
      "A rule about [[moon:Crater Base]] and [[lunar:Crater Base]].",
    );
    const listing = domainsResponse();
    const graph = graphResponse();
    serveEditor({
      "/domains": () => ({
        ...listing,
        domains: [
          ...listing.domains,
          {
            name: "moonbase",
            kind: "file",
            canonical_name: "moon",
            aliases: ["lunar"],
            shadowed: false,
          },
        ],
      }),
      "/domains/eng/engrams/alpha": () =>
        detailResponse({
          content: linked,
          links: [
            {
              line: 9,
              resolved: true,
              target: { domain: "moon", target: "Crater Base" },
            },
            {
              line: 9,
              resolved: true,
              target: { domain: "lunar", target: "Crater Base" },
            },
          ],
        }),
      "/graph": () => ({
        ...graph,
        nodes: [
          ...graph.nodes,
          {
            id: 3,
            domain: "moonbase",
            permalink: "crater-base",
            title: "Crater Base",
            status: "stable",
            type: "engram",
          },
        ],
      }),
    });
    renderApp("/d/eng/edit/alpha");
    const editor = await screen.findByLabelText("Engram source");
    await waitFor(() => {
      const resolved = [
        ...editor.querySelectorAll(".cm-wikilink-resolved"),
      ].map((chip) => chip.textContent);
      expect(resolved).toEqual(["Crater Base", "Crater Base"]);
    });
  });

  it("keeps the Details rail at full width, so the hidden frontmatter stays in reach", async () => {
    // The frame's own preference, read by the screen through the context the
    // frame provides. Full width widens the text column; it does not drop the
    // rail, because the preview hides the frontmatter block and the rail is
    // where its fields are edited outside Raw.
    localStorage.setItem("fluid.layout.width", "full");
    serveEditor();

    renderApp("/d/eng/edit/alpha");
    await screen.findByLabelText("Engram source");

    const details = screen.getByRole("complementary", { name: "Details" });
    expect(
      within(details).getByRole("region", { name: "Frontmatter form" }),
    ).toBeInTheDocument();
    expect(
      await within(details).findByRole("region", {
        name: "Validation findings",
      }),
    ).toBeInTheDocument();
  });

  it("assists the frontmatter beside the buffer, writing single lines into it", async () => {
    serveEditor({
      "/domains/eng/engrams/alpha": (_path, init) =>
        init?.method === "PUT"
          ? stored(init, { checksum: "next111" })
          : detailResponse(),
    });
    renderApp("/d/eng/edit/alpha");
    await screen.findByLabelText("Engram source");
    // The form reads the buffer rather than the detail payload.
    expect(await screen.findByLabelText("Status")).toHaveValue("stable");

    const status = screen.getByLabelText("Status");
    await userEvent.clear(status);
    await userEvent.type(status, "draft");
    await userEvent.tab();
    // The edit lands inside the hidden block: in the document, and not on
    // screen, where the rail is what shows it.
    await waitFor(() => {
      expect(
        mountedView(screen.getByLabelText("Engram source")).state.sliceDoc(),
      ).toContain("status: draft");
    });
    expect(screen.getByLabelText("Engram source").textContent).not.toContain(
      "status: draft",
    );
    // And the line itself is in the document, which Raw shows unconditionally.
    await userEvent.click(screen.getByRole("button", { name: "Raw" }));
    await waitFor(() => {
      expect(screen.getByLabelText("Engram source").textContent).toContain(
        "status: draft",
      );
    });

    await saveNow("button");
    await screen.findByText("Saved");
    // One line changed; every other byte of the file is what it was.
    expect(putBody(0)).toEqual({
      content: CONTENT.replace("status: stable", "status: draft"),
    });
  });

  it("is not offered to a viewer", async () => {
    apiMock.mockImplementation(
      answersFor({
        "/auth/me": () => meResponse({ user: userFixture({ role: "viewer" }) }),
        "/domains": domainsResponse,
      }),
    );
    renderApp("/d/eng/edit/alpha");
    await waitFor(() => {
      expect(screen.queryByLabelText("Engram source")).not.toBeInTheDocument();
    });
  });

  it("saves with the If-Match token and reports it", async () => {
    const put = vi.fn(() => detailResponse({ checksum: "next111" }));
    serveEditor({
      "/domains/eng/engrams/alpha": (_path, init) =>
        init?.method === "PUT" ? put() : detailResponse(),
    });
    renderApp("/d/eng/edit/alpha");
    await screen.findByLabelText("Engram source");
    await saveNow("keyboard");
    await waitFor(() => {
      expect(put).toHaveBeenCalled();
    });
    const call = apiMock.mock.calls.find(([, init]) => init?.method === "PUT");
    expect(call?.[1]?.headers).toEqual({ "If-Match": '"3f8a1c05e2"' });
    expect(await screen.findByText("Saved")).toBeInTheDocument();
  });

  it("shows the save receipt's neighbours advisory, and dismisses it", async () => {
    const put = vi.fn(() =>
      detailResponse({
        checksum: "next111",
        similar: [
          {
            domain: "eng",
            permalink: "retry-queue-gotcha",
            title: "Retry queue gotcha",
            status: "stable",
            type: "engram",
          },
        ],
        guidance: "read the one that fits",
      }),
    );
    serveEditor({
      "/domains/eng/engrams/alpha": (_path, init) =>
        init?.method === "PUT" ? put() : detailResponse(),
    });
    renderApp("/d/eng/edit/alpha");
    await screen.findByLabelText("Engram source");
    await saveNow("keyboard");

    const panel = await screen.findByRole("status", {
      name: "Similar engrams",
    });
    expect(
      within(panel).getByRole("link", { name: /Retry queue gotcha/ }),
    ).toBeInTheDocument();

    await userEvent.click(screen.getByRole("button", { name: "Dismiss" }));
    expect(
      screen.queryByRole("status", { name: "Similar engrams" }),
    ).not.toBeInTheDocument();
    // Dismissing takes the Dismiss button itself out of the document, and
    // a reader who reached it from the keyboard should land back in the
    // buffer they were editing rather than at document.body, which would
    // restart the next Tab from the top of the page.
    expect(document.body).not.toHaveFocus();
    expect(screen.getByLabelText("Engram source")).toHaveFocus();
  });

  it("carries no neighbours advisory when the save answers with none", async () => {
    const put = vi.fn(() => detailResponse({ checksum: "next111" }));
    serveEditor({
      "/domains/eng/engrams/alpha": (_path, init) =>
        init?.method === "PUT" ? put() : detailResponse(),
    });
    renderApp("/d/eng/edit/alpha");
    await screen.findByLabelText("Engram source");
    await saveNow("keyboard");
    await screen.findByText("Saved");
    expect(
      screen.queryByRole("status", { name: "Similar engrams" }),
    ).not.toBeInTheDocument();
  });

  it("saves from inside the buffer, on the keyboard", async () => {
    const put = vi.fn(() => detailResponse({ checksum: "next111" }));
    serveEditor({
      "/domains/eng/engrams/alpha": (_path, init) =>
        init?.method === "PUT" ? put() : detailResponse(),
    });
    renderApp("/d/eng/edit/alpha");
    const editor = await screen.findByLabelText("Engram source");
    editor.focus();
    // Mod is Control off the Mac, which is what the test environment says it
    // is running on.
    await userEvent.keyboard("{Control>}s{/Control}");
    await waitFor(() => {
      expect(put).toHaveBeenCalled();
    });
  });

  it("follows a rename to the engram's new address", async () => {
    serveEditor({
      "/domains/eng/engrams/alpha": (_path, init) =>
        init?.method === "PUT"
          ? detailResponse({ permalink: "sharper-alpha", checksum: "next222" })
          : detailResponse(),
      "/domains/eng/engrams/sharper-alpha": () =>
        detailResponse({ permalink: "sharper-alpha", checksum: "next222" }),
    });
    renderApp("/d/eng/edit/alpha");
    await screen.findByLabelText("Engram source");
    await saveNow("keyboard");
    // The header echoes the address the engram now answers at.
    expect(await screen.findByText("sharper-alpha")).toBeInTheDocument();
  });

  it("moves the tree on after a save, so a renamed row stops pointing at nothing", async () => {
    serveEditor({
      "/domains/eng/engrams/alpha": (_path, init) =>
        init?.method === "PUT"
          ? detailResponse({ permalink: "sharper-alpha", checksum: "next222" })
          : detailResponse(),
      "/domains/eng/engrams/sharper-alpha": () =>
        detailResponse({ permalink: "sharper-alpha", checksum: "next222" }),
      "/domains/eng/tree": () => ({
        domain: "eng",
        path: "/",
        folders: [],
        engrams: [
          {
            permalink: "alpha",
            title: "Alpha",
            type: "engram",
            status: "stable",
            path: "alpha.md",
          },
        ],
      }),
    });
    renderApp("/d/eng/edit/alpha");
    await screen.findByLabelText("Engram source");
    await screen.findByRole("link", { name: "Alpha" });
    // The tree is fresh for a minute, so nothing but an invalidation can make
    // it be asked for again while this editor sits still.
    const before = trees().length;

    await saveNow("keyboard");

    // A save can rename the engram, retitle it or retire it, and all three are
    // what a tree row is drawn from. Without this the sidebar keeps a row
    // pointing at an address that answers 404 until the freshness runs out.
    await waitFor(() => {
      expect(trees().length).toBeGreaterThan(before);
    });
  });

  it("leaves the open engram's detail to its room when the change stream names it, and still moves the tree on", async () => {
    // Catches the stream refetching the detail under a live document: the
    // room owns the text, and a second answer would race it. The tree
    // refetch is the witness that the frame was read and the window flushed.
    vi.stubGlobal("EventSource", FakeEventSource);
    FakeEventSource.instances = [];
    serveEditor({
      "/domains/eng/tree": () => ({
        domain: "eng",
        path: "/",
        folders: [],
        engrams: [
          {
            permalink: "alpha",
            title: "Alpha",
            type: "engram",
            status: "stable",
            path: "alpha.md",
          },
        ],
      }),
    });
    renderApp("/d/eng/edit/alpha");
    await screen.findByLabelText("Engram source");
    await screen.findByRole("link", { name: "Alpha" });
    const details = () =>
      apiMock.mock.calls.filter(
        ([path, init]) =>
          path.split("?")[0] === "/domains/eng/engrams/alpha" &&
          (init?.method ?? "GET") === "GET",
      ).length;
    const detailsBefore = details();
    const treesBefore = trees().length;
    expect(detailsBefore).toBe(1);
    expect(FakeEventSource.instances, "one stream").toHaveLength(1);
    const source = FakeEventSource.instances[0];
    if (!source) throw new Error("no stream was opened");
    // The session cookie has to ride along, or the stream answers 401.
    expect(source.url).toBe("/api/v1/events");
    expect(source.withCredentials).toBe(true);

    const frame = (permalink: string) => ({
      domain: "eng",
      permalink,
      path: `${permalink}.md`,
      kind: "modified",
      checksum: "9f",
      actor: "ada",
      draft_of: null,
    });
    // A real `EventSource` fires `open` before any message, and the
    // leading tab asks who the stream is for before it passes one on.
    act(() => {
      source.open();
    });
    await settled();
    act(() => {
      source.emit("engram", frame("alpha"), "1:1");
    });
    await waitFor(() => {
      expect(trees().length).toBeGreaterThan(treesBefore);
    });
    await settled();
    expect(details(), "the open engram's detail is left alone").toBe(
      detailsBefore,
    );

    const treesAfterAlpha = trees().length;
    act(() => {
      source.emit("engram", frame("beta"), "1:2");
    });
    await waitFor(() => {
      expect(trees().length).toBeGreaterThan(treesAfterAlpha);
    });
    expect(details()).toBe(detailsBefore);
  });

  it("carries its actions in the trail's own row, where reading mode has them", async () => {
    serveEditor();
    renderApp("/d/eng/edit/alpha");
    await screen.findByLabelText("Engram source");

    // The reading page puts the trail on the left of a row and the controls at
    // its right end (`EngramPage.test.tsx` pins that). Editing the same engram
    // keeps that row: the trail with an Editing chip, and Done at the right.
    const trail = await screen.findByRole("navigation", { name: "Breadcrumb" });
    const row = trail.closest("header");
    expect(row).not.toBeNull();
    expect(row).toHaveClass("justify-between");
    expect(within(row as HTMLElement).getByText("Editing")).toBeVisible();
    expect(
      within(row as HTMLElement).getByRole("button", { name: "Done" }),
    ).toBeInTheDocument();

    // The page's heading names what is being edited for assistive tech; on
    // screen the trail and the chip say it.
    const title = screen.getByRole("heading", { level: 1 });
    expect(title).toHaveTextContent("Editing Alpha");
    expect(title).toHaveClass("sr-only");
    expect(row).not.toContainElement(title);
  });

  it("shows one save state at a time, and Save only while there is unsaved text", async () => {
    serveEditor({
      // The server answers with what it stored: the text that was sent.
      "/domains/eng/engrams/alpha": (_path, init) =>
        init?.method === "PUT"
          ? detailResponse({
              checksum: "next111",
              content: (JSON.parse(init.body as string) as { content: string })
                .content,
            })
          : detailResponse(),
    });
    renderApp("/d/eng/edit/alpha");
    const editor = await openBuffer();
    // Clean: nothing to save, so no Save and no state yet.
    expect(screen.queryByRole("button", { name: "Save" })).toBeNull();
    expect(document.querySelectorAll("[data-save-state]")).toHaveLength(0);

    typeAtEnd(editor, "More.");
    expect(await screen.findByText("Unsaved changes")).toBeInTheDocument();
    const save = await screen.findByRole("button", { name: "Save" });
    save.focus();
    await waitFor(() => {
      expect(save).toBeEnabled();
    });
    await userEvent.click(save);

    expect(await screen.findByText("Saved")).toBeInTheDocument();
    expect(screen.queryByText("Unsaved changes")).toBeNull();
    expect(document.querySelectorAll("[data-save-state]")).toHaveLength(1);
    // Save went away with the unsaved text, and the keyboard is back in the
    // buffer rather than on the page.
    expect(screen.queryByRole("button", { name: "Save" })).toBeNull();
    expect(screen.getByLabelText("Engram source")).toHaveFocus();
  });

  it("takes a text the server normalized on save into the buffer, and calls it saved", async () => {
    serveEditor({
      // The server stores a normalized spelling of what was sent.
      "/domains/eng/engrams/alpha": (_path, init) =>
        init?.method === "PUT"
          ? detailResponse({
              checksum: "next111",
              content: (
                JSON.parse(init.body as string) as { content: string }
              ).content.replace("[[old-alias:Beta]]", "[[eng:Beta]]"),
            })
          : detailResponse(),
    });
    renderApp("/d/eng/edit/alpha");
    const editor = await openBuffer();
    typeAtEnd(editor, "See [[old-alias:Beta]].");
    await saveNow("button");
    expect(await screen.findByText("Saved")).toBeInTheDocument();
    const text = mountedView(editor).state.sliceDoc();
    expect(text).toContain("See [[eng:Beta]].");
    expect(text).not.toContain("old-alias");
    expect(screen.queryByText("Unsaved changes")).toBeNull();
    expect(screen.queryByRole("button", { name: "Save" })).toBeNull();
    // The adoption is not a step of the author's: undo does not bring the
    // old spelling back.
    const view = mountedView(editor);
    act(() => {
      undo(view);
    });
    expect(view.state.sliceDoc()).not.toContain("old-alias");
  });

  it("goes back to Unsaved changes on the next keystroke after a save", async () => {
    serveEditor({
      "/domains/eng/engrams/alpha": (_path, init) =>
        init?.method === "PUT"
          ? detailResponse({
              checksum: "next111",
              content: (JSON.parse(init.body as string) as { content: string })
                .content,
            })
          : detailResponse(),
    });
    renderApp("/d/eng/edit/alpha");
    const editor = await openBuffer();
    typeAtEnd(editor, "More.");
    await saveNow("button");
    expect(await screen.findByText("Saved")).toBeInTheDocument();
    typeAtEnd(editor, "!");
    expect(await screen.findByText("Unsaved changes")).toBeInTheDocument();
    expect(screen.queryByText("Saved")).toBeNull();
    expect(screen.getByRole("button", { name: "Save" })).toBeInTheDocument();
  });

  it("Done with unsaved text asks before it leaves, and Keep editing stays", async () => {
    serveEditor();
    renderApp("/d/eng/edit/alpha");
    const editor = await openBuffer();
    typeAtEnd(editor, "More.");
    await userEvent.click(screen.getByRole("button", { name: "Done" }));
    expect(await screen.findByText("Leave the editor?")).toBeVisible();
    await userEvent.click(screen.getByRole("button", { name: "Keep editing" }));
    expect(screen.getByLabelText("Engram source")).toBeInTheDocument();
    expect(screen.getByText("Unsaved changes")).toBeInTheDocument();
    await waitFor(() => {
      expect(screen.getByLabelText("Engram source")).toHaveFocus();
    });
  });

  it("puts the frontmatter fields, the findings and the address in a Details rail", async () => {
    serveEditor();
    renderApp("/d/eng/edit/alpha");
    await openBuffer();
    const details = screen.getByRole("complementary", { name: "Details" });
    for (const label of ["Type", "Status", "Description", "Salience"]) {
      expect(within(details).getByLabelText(label)).toBeInTheDocument();
    }
    expect(within(details).getByLabelText("Add tag")).toBeInTheDocument();
    expect(
      within(details).getByRole("button", { name: "Valid to: Forever" }),
    ).toBeInTheDocument();
    expect(
      await within(details).findByRole("region", {
        name: "Validation findings",
      }),
    ).toBeInTheDocument();
    expect(
      within(details).getByRole("button", {
        name: "Copy crystalline:// address",
      }),
    ).toBeInTheDocument();
    // On a narrow screen the rail is one press away, above the text.
    const disclosure = within(details).getByRole("button", { name: "Details" });
    expect(disclosure).toHaveAttribute("aria-expanded", "false");
    await userEvent.click(disclosure);
    expect(disclosure).toHaveAttribute("aria-expanded", "true");
  });

  it("shows a status colour finding from validate in the findings rail", async () => {
    serveEditor({
      "/validate": () => ({
        errors: 0,
        findings: [
          {
            rule: "Q006",
            severity: "warning",
            message: "unknown status colour `orange`",
            line: 9,
            fix: null,
          },
        ],
      }),
    });
    renderApp("/d/eng/edit/alpha");
    await openBuffer();
    const rail = await screen.findByRole("region", {
      name: "Validation findings",
    });
    expect(
      await within(rail).findByText(/unknown status colour `orange`/),
    ).toBeInTheDocument();
  });

  it("Close leaves a clean buffer at once, with nothing to ask about", async () => {
    const put = vi.fn(() => detailResponse({ checksum: "next111" }));
    serveEditor({
      "/domains/eng/engrams/alpha": (_path, init) =>
        init?.method === "PUT" ? put() : detailResponse(),
    });
    renderApp("/d/eng/edit/alpha");
    await screen.findByLabelText("Engram source");
    // Nothing typed, so no Save stands: it is there only for unsaved text.
    expect(screen.queryByRole("button", { name: "Save" })).toBeNull();

    await userEvent.click(screen.getByRole("button", { name: "Done" }));

    // Nothing was typed, so there is nothing to keep and nothing to lose:
    // asking would be a question with one answer, and writing the file again
    // would be a round trip for bytes the server already has.
    expect(
      await screen.findByRole("heading", { name: "Alpha", level: 1 }),
    ).toBeInTheDocument();
    expect(put).not.toHaveBeenCalled();
    expect(screen.queryByText("Leave the editor?")).not.toBeInTheDocument();
  });

  it("Done during a save says that the save is still written", async () => {
    const held = heldAnswer();
    serveEditor({
      "/domains/eng/engrams/alpha": async (_path, init) => {
        if (init?.method === "PUT") await held.answer;
        return detailResponse();
      },
    });
    renderApp("/d/eng/edit/alpha");
    const editor = await openBuffer();
    typeAtEnd(editor, "One.");
    await userEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => {
      expect(
        apiMock.mock.calls.some(([, init]) => init?.method === "PUT"),
      ).toBe(true);
    });
    typeAtEnd(editor, "Two.");
    await userEvent.click(screen.getByRole("button", { name: "Done" }));
    expect(await screen.findByRole("dialog")).toHaveTextContent(
      "A save is running and will still be written.",
    );
    held.release();
  });

  it("Save and leave writes the buffer and then leaves for the reading page", async () => {
    const put = vi.fn(() => detailResponse({ checksum: "next111" }));
    serveEditor({
      "/domains/eng/engrams/alpha": (_path, init) =>
        init?.method === "PUT" ? put() : detailResponse(),
    });
    renderApp("/d/eng/edit/alpha");
    await screen.findByLabelText("Engram source");
    // Something to save: the form's own dispatch, which is an edit like any
    // other as far as the buffer is concerned.
    const status = await screen.findByLabelText("Status");
    await userEvent.clear(status);
    await userEvent.type(status, "draft");
    await userEvent.tab();
    await waitFor(() => {
      expect(screen.getByRole("button", { name: "Save" })).toBeEnabled();
    });

    // Close no longer saves on its own: it asks what should happen to the text
    // it is about to walk away from, and this is the answer that keeps it.
    await userEvent.click(screen.getByRole("button", { name: "Done" }));
    expect(await screen.findByText("Leave the editor?")).toBeVisible();
    await userEvent.click(
      screen.getByRole("button", { name: "Save and leave" }),
    );

    // Both halves: the write landed, and the reading page is where the answer
    // ends up. The navigation hangs off the server's receipt, so a refused
    // write could never take somebody away from text it did not keep.
    await waitFor(() => {
      expect(put).toHaveBeenCalled();
    });
    expect(putBody(0)).toEqual({
      content: CONTENT.replace("status: stable", "status: draft"),
    });
    expect(
      await screen.findByRole("heading", { name: "Alpha", level: 1 }),
    ).toBeInTheDocument();
    expect(screen.queryByLabelText("Engram source")).not.toBeInTheDocument();
  });

  it("Close leaves a clean buffer with hard errors without asking", async () => {
    const put = vi.fn(() => detailResponse({ checksum: "next111" }));
    serveEditor({
      "/validate": () => ({
        errors: 1,
        findings: [
          {
            rule: "E001",
            severity: "error",
            message: "frontmatter will not parse",
            line: 1,
            fix: null,
          },
        ],
      }),
      "/domains/eng/engrams/alpha": (_path, init) =>
        init?.method === "PUT" ? put() : detailResponse(),
    });
    renderApp("/d/eng/edit/alpha");
    await screen.findByLabelText("Engram source");
    await screen.findByText(/block saving/i);

    await userEvent.click(screen.getByRole("button", { name: "Done" }));

    // The findings are about the file, not about this session: nothing was
    // typed, so there is still nothing at risk and the exit is still free.
    expect(
      await screen.findByRole("heading", { name: "Alpha", level: 1 }),
    ).toBeInTheDocument();
    expect(put).not.toHaveBeenCalled();
    expect(screen.queryByText("Leave the editor?")).not.toBeInTheDocument();
  });

  /*
   * The words of the last second, which the draft's own pause has not kept
   * yet, on each way out of the editor.
   */
  describe("the last words", () => {
    const stored = (permalink = "alpha") =>
      readDraft("ada", "eng", permalink)?.content;

    it("are kept when the page goes without a question", async () => {
      serveEditor();
      const { unmount } = renderApp("/d/eng/edit/alpha");
      typeAtEnd(await openBuffer(), "Last words.");
      unmount();
      expect(stored()).toContain("Last words.");
    });

    it("leave no draft after Discard changes", async () => {
      serveEditor();
      renderApp("/d/eng/edit/alpha");
      typeAtEnd(await openBuffer(), "Last words.");
      fireEvent.click(screen.getByRole("button", { name: "Done" }));
      fireEvent.click(
        await screen.findByRole("button", { name: "Discard changes" }),
      );
      await screen.findByRole("heading", { name: "Alpha", level: 1 });
      expect(stored()).toBeUndefined();
    });

    it("leave no draft after Save and leave", async () => {
      serveEditor({
        "/domains/eng/engrams/alpha": (_path, init) =>
          init?.method === "PUT"
            ? detailResponse({
                content: `${CONTENT}Last words.`,
                checksum: "next111",
              })
            : detailResponse(),
      });
      renderApp("/d/eng/edit/alpha");
      typeAtEnd(await openBuffer(), "Last words.");
      fireEvent.click(screen.getByRole("button", { name: "Done" }));
      fireEvent.click(
        await screen.findByRole("button", { name: "Save and leave" }),
      );
      await screen.findByRole("heading", { name: "Alpha", level: 1 });
      expect(stored()).toBeUndefined();
    });

    it("leave no draft after a log out", async () => {
      let signedIn = true;
      serveEditor({
        "/auth/me": () =>
          signedIn ? meResponse({ user: userFixture() }) : meResponse(),
        "/auth/logout": () => {
          signedIn = false;
          return { ok: true };
        },
      });
      renderApp("/d/eng/edit/alpha");
      const editor = await openBuffer();
      await userEvent.click(
        screen.getByRole("button", { name: "Ada Lovelace" }),
      );
      const logOut = await screen.findByRole("menuitem", { name: "Log out" });
      typeAtEnd(editor, "Last words.");
      fireEvent.click(logOut);
      await screen.findByLabelText("Name");
      expect(stored()).toBeUndefined();
    });

    it.each([
      { saveState: "pending", live: true, kept: false },
      { saveState: "ok", live: true, kept: false },
      { saveState: "pending", live: false, kept: true },
      { saveState: "failed", live: true, kept: true },
      { saveState: "conflict", live: true, kept: true },
    ] as const)(
      "in a room that is $saveState (live: $live) are kept: $kept",
      async ({ saveState, live, kept }) => {
        joinedSession({ saveState, live });
        serveEditor();
        const { unmount } = renderApp("/d/eng/edit/alpha");
        typeAtEnd(await openBuffer(), "Last words.");
        unmount();
        expect(stored()?.includes("Last words.") ?? false).toBe(kept);
      },
    );

    it("go along to a moved engram and leave no draft at the old address", async () => {
      collabMock.mockReturnValue({
        ...soloCollabSession(),
        movedTo: {
          domain: "eng",
          path: "guides/alpha.md",
          permalink: "guides/alpha",
        },
      });
      serveEditor({
        "/domains/eng/engrams/guides/alpha": () =>
          detailResponse({ permalink: "guides/alpha" }),
      });
      renderApp("/d/eng/edit/alpha");
      typeAtEnd(await openBuffer(), "Last words.");
      fireEvent.click(screen.getByRole("button", { name: "Open it there" }));
      await screen.findByRole("button", { name: "Restore draft" });
      expect(stored("guides/alpha")).toContain("Last words.");
      expect(stored()).toBeUndefined();
    });

    it("of a deleted engram are in the draft its notice names, once", async () => {
      joinedSession({
        closed: true,
        closedReason: "deleted",
        saveState: "pending",
        live: false,
      });
      serveEditor();
      const { unmount } = renderApp("/d/eng/edit/alpha");
      await screen.findByText(
        "This engram was deleted; your text is kept as a draft",
      );
      const before = localStorage.getItem("fluid.draft.ada.eng/alpha");
      expect(before).not.toBeNull();
      unmount();
      expect(localStorage.getItem("fluid.draft.ada.eng/alpha")).toBe(before);
    });
  });

  it("a second Enter on Save and leave does not reach the text", async () => {
    let refuse: (cause: Error) => void = () => undefined;
    let land: () => void = () => undefined;
    let puts = 0;
    serveEditor({
      "/domains/eng/engrams/alpha": (_path, init) => {
        if (init?.method !== "PUT") {
          return detailResponse();
        }
        puts += 1;
        return new Promise((resolve, reject) => {
          refuse = reject;
          land = () => {
            resolve({
              ...detailResponse(),
              ...stored(init, { checksum: "next111" }),
            });
          };
        });
      },
    });
    renderApp("/d/eng/edit/alpha");
    const editor = await openBuffer();
    typeAtEnd(editor, "More.");
    for (const answer of ["refuse", "land"]) {
      const before = editor.textContent;
      await userEvent.click(screen.getByRole("button", { name: "Done" }));
      (await screen.findByRole("button", { name: "Save and leave" })).focus();
      const heading = screen.getByText(/^Editing /, { selector: "main h1" });
      const focus = vi.spyOn(heading, "focus");
      await userEvent.keyboard("{Enter}");
      await settled();
      // Without a jump to the top: a refusal leaves the person here.
      expect(heading).toHaveFocus();
      expect(focus.mock.calls).toEqual([[{ preventScroll: true }]]);
      focus.mockRestore();
      await userEvent.keyboard("{Enter}");
      expect(editor).not.toHaveFocus();
      expect(editor.textContent).toBe(before);
      // Safari would write at a selection that is left in the text.
      expect(editor.contains(window.getSelection()?.anchorNode ?? null)).toBe(
        false,
      );
      await waitFor(() => {
        expect(puts).toBe(answer === "refuse" ? 1 : 2);
      });
      if (answer === "refuse") {
        // The person stays after all, so the text has the focus again.
        refuse(new ApiProblem(500, "internal", "the save failed"));
        await waitFor(() => {
          expect(editor).toHaveFocus();
        });
      } else {
        land();
        expect(
          await screen.findByRole("heading", { name: "Alpha", level: 1 }),
        ).toBeVisible();
      }
    }
  });

  it("Save and leave keeps the author here when the findings refuse the save", async () => {
    serveEditor(refusedByFindings());
    renderApp("/d/eng/edit/alpha");
    await screen.findByLabelText("Engram source");
    await typeUnsavableStatus();

    await userEvent.click(screen.getByRole("button", { name: "Done" }));
    expect(await screen.findByText("Leave the editor?")).toBeVisible();
    // The question says why the save may not land, in the same count the
    // screen behind it carries.
    expect(
      screen.getByText(
        /1 hard error blocks saving, so Save and leave keeps you here/,
      ),
    ).toBeVisible();

    await userEvent.click(
      screen.getByRole("button", { name: "Save and leave" }),
    );

    // The gate refuses, so the answer cannot be honoured: the question goes
    // away rather than standing there unanswerable, and the author is left on
    // their own text with the findings that hold it back in plain sight.
    await waitFor(() => {
      expect(screen.queryByText("Leave the editor?")).not.toBeInTheDocument();
    });
    expect(screen.getByLabelText("Engram source")).toBeInTheDocument();
    expect(screen.getByText(/block saving/)).toBeVisible();
    expect(
      screen.queryByRole("heading", { name: "Alpha", level: 1 }),
    ).toBeNull();
    // Nothing was sent, so the person stays with the text.
    await waitFor(() => {
      expect(screen.getByLabelText("Engram source")).toHaveFocus();
    });
  });

  it("Keep editing puts the question away and leaves the buffer standing", async () => {
    serveEditor(refusedByFindings());
    renderApp("/d/eng/edit/alpha");
    await screen.findByLabelText("Engram source");
    await typeUnsavableStatus();
    await userEvent.click(screen.getByRole("button", { name: "Done" }));
    await screen.findByText("Leave the editor?");

    await userEvent.click(screen.getByRole("button", { name: "Keep editing" }));

    // The answer that changes nothing: the text is where it was, on the screen
    // it was on.
    await waitFor(() => {
      expect(screen.queryByText("Leave the editor?")).not.toBeInTheDocument();
    });
    expect(screen.getByLabelText("Status")).toHaveValue("brewing");
    expect(screen.getByLabelText("Engram source")).toBeInTheDocument();
  });

  it("Keep editing after a late refusal leaves the buffer standing", async () => {
    const { put, land } = gatedPut();
    let landVerdict = () => {};
    const verdict = new Promise<void>((resolve) => {
      landVerdict = () => {
        resolve();
      };
    });
    serveEditor({
      // The refusal is held rather than instant, which is the whole shape of
      // this interleave: the findings lag the buffer by the dry-run debounce,
      // so there is a window where the text is already unsavable and this
      // screen does not know it yet.
      "/validate": async (_path, init) => {
        const body = typeof init?.body === "string" ? init.body : "";
        if (!body.includes("status: brewing")) {
          return { errors: 0, findings: [] };
        }
        await verdict;
        return {
          errors: 1,
          findings: [
            {
              rule: "E001",
              severity: "error",
              message: "frontmatter will not parse",
              line: 1,
              fix: null,
            },
          ],
        };
      },
      "/domains/eng/engrams/alpha": (_path, init) =>
        init?.method === "PUT" ? put() : detailResponse(),
    });
    renderApp("/d/eng/edit/alpha");
    await screen.findByLabelText("Engram source");
    const status = await screen.findByLabelText("Status");
    await userEvent.clear(status);
    await userEvent.type(status, "brewing");
    await userEvent.tab();

    // Close #1 lands inside that window: the gate is still open, so Save and
    // close starts an ordinary PUT and arms the exit that rides it.
    await userEvent.click(screen.getByRole("button", { name: "Done" }));
    await userEvent.click(
      screen.getByRole("button", { name: "Save and leave" }),
    );
    await waitFor(() => {
      expect(put).toHaveBeenCalled();
    });

    // The verdict catches up while the save is still in the air.
    landVerdict();
    expect(await screen.findByText(/block saving/)).toBeVisible();

    // Close #2 asks again, and this time the author turns the exit down.
    await userEvent.click(screen.getByRole("button", { name: "Done" }));
    await screen.findByText("Leave the editor?");
    await userEvent.click(screen.getByRole("button", { name: "Keep editing" }));

    // The save that was already on its way lands on a buffer that still
    // matches what it carried. Nothing may act on the exit the author has
    // since withdrawn: choosing to stay means staying.
    land();
    await settled();
    expect(screen.getByLabelText("Engram source")).toBeInTheDocument();
    expect(
      screen.queryByRole("heading", { name: "Alpha", level: 1 }),
    ).toBeNull();
  });

  it("Discard changes walks out and takes the recovery draft with it", async () => {
    serveEditor(refusedByFindings());
    renderApp("/d/eng/edit/alpha");
    await screen.findByLabelText("Engram source");
    await typeUnsavableStatus();
    // The safety net has caught this text by now, which is exactly what makes
    // the discard a real question: without clearing it, the next visit would
    // offer back the very text that was thrown away.
    await waitFor(
      () => {
        expect(readDraft("ada", "eng", "alpha")?.content).toContain(
          "status: brewing",
        );
      },
      { timeout: 4000 },
    );

    await userEvent.click(screen.getByRole("button", { name: "Done" }));
    await screen.findByText("Leave the editor?");
    await userEvent.click(
      screen.getByRole("button", { name: "Discard changes" }),
    );

    await screen.findByRole("heading", { name: "Alpha", level: 1 });
    expect(readDraft("ada", "eng", "alpha")).toBeNull();
  });

  it("Discard changes outlives a save that lands after the walkout", async () => {
    const { put, land } = gatedPut();
    serveEditor({
      "/domains/eng/engrams/alpha": (_path, init) =>
        init?.method === "PUT" ? put() : detailResponse(),
    });
    renderApp("/d/eng/edit/alpha");
    await screen.findByLabelText("Engram source");
    const status = await screen.findByLabelText("Status");
    await userEvent.clear(status);
    await userEvent.type(status, "draft");
    await userEvent.tab();
    await saveNow("button");
    await waitFor(() => {
      expect(put).toHaveBeenCalledTimes(1);
    });

    // The author keeps working while that round trip is out, so what the save
    // is carrying is already a version behind what is on screen.
    await userEvent.clear(await screen.findByLabelText("Status"));
    await userEvent.type(screen.getByLabelText("Status"), "legacy");
    await userEvent.tab();
    await waitFor(
      () => {
        expect(readDraft("ada", "eng", "alpha")?.content).toContain(
          "status: legacy",
        );
      },
      { timeout: 4000 },
    );

    await userEvent.click(screen.getByRole("button", { name: "Done" }));
    await screen.findByText("Leave the editor?");
    await userEvent.click(
      screen.getByRole("button", { name: "Discard changes" }),
    );
    await screen.findByRole("heading", { name: "Alpha", level: 1 });
    expect(readDraft("ada", "eng", "alpha")).toBeNull();

    // And now the save the author left behind lands. The rule that keeps text
    // a save did not carry is right in every other case and wrong in this one:
    // there is no text to keep any more, and writing the buffer back here
    // would offer the discarded version on the next visit - the exact thing
    // the word discard promises will not happen.
    land();
    await settled();
    expect(readDraft("ada", "eng", "alpha")).toBeNull();
  });

  it("a second Close disarms the exit the first one left riding", async () => {
    const { put, land } = gatedPut();
    serveEditor({
      "/domains/eng/engrams/alpha": (_path, init) =>
        init?.method === "PUT" ? put() : detailResponse(),
    });
    renderApp("/d/eng/edit/alpha");
    await screen.findByLabelText("Engram source");
    const status = await screen.findByLabelText("Status");
    await userEvent.clear(status);
    await userEvent.type(status, "draft");
    await userEvent.tab();
    await waitFor(() => {
      expect(screen.getByRole("button", { name: "Save" })).toBeEnabled();
    });

    // Answered once: the PUT is out and the exit is riding it.
    await userEvent.click(screen.getByRole("button", { name: "Done" }));
    await userEvent.click(
      screen.getByRole("button", { name: "Save and leave" }),
    );
    await waitFor(() => {
      expect(put).toHaveBeenCalledTimes(1);
    });

    // Asked again while it is still in the air. Every press decides afresh, so
    // the standing exit is dropped here rather than left to fire out from
    // under a question the author has not answered yet.
    await userEvent.click(screen.getByRole("button", { name: "Done" }));
    expect(await screen.findByText("Leave the editor?")).toBeVisible();

    land();
    await settled();
    expect(screen.getByText("Leave the editor?")).toBeVisible();
    expect(screen.getByLabelText("Engram source")).toBeInTheDocument();
    expect(
      screen.queryByRole("heading", { name: "Alpha", level: 1 }),
    ).toBeNull();
  });

  it("a refused Save and leave leaves no exit riding the next save", async () => {
    const put = vi.fn(() => detailResponse({ checksum: "next111" }));
    serveEditor({
      // Refused only while the buffer says brewing, so the author can fix the
      // finding and press the ordinary Save afterwards.
      "/validate": (_path, init) => {
        const body = typeof init?.body === "string" ? init.body : "";
        return body.includes("status: brewing")
          ? {
              errors: 1,
              findings: [
                {
                  rule: "E001",
                  severity: "error",
                  message: "frontmatter will not parse",
                  line: 1,
                  fix: null,
                },
              ],
            }
          : { errors: 0, findings: [] };
      },
      "/domains/eng/engrams/alpha": (_path, init) =>
        init?.method === "PUT"
          ? { ...put(), ...stored(init, { checksum: "next111" }) }
          : detailResponse(),
    });
    renderApp("/d/eng/edit/alpha");
    await screen.findByLabelText("Engram source");
    await typeUnsavableStatus();

    await userEvent.click(screen.getByRole("button", { name: "Done" }));
    await screen.findByText("Leave the editor?");
    await userEvent.click(
      screen.getByRole("button", { name: "Save and leave" }),
    );
    await waitFor(() => {
      expect(screen.queryByText("Leave the editor?")).not.toBeInTheDocument();
    });

    // The findings refused, so nothing was saved and nothing may still be
    // waiting to leave on the next one. The author fixes the error and presses
    // Save, which is a save and only a save: being walked out of the editor by
    // a request the gate already turned down would be the worst kind of
    // surprise, because the press that caused it did not ask for it.
    await userEvent.clear(await screen.findByLabelText("Status"));
    await userEvent.type(screen.getByLabelText("Status"), "draft");
    await userEvent.tab();
    await saveNow("button");

    expect(await screen.findByText("Saved")).toBeInTheDocument();
    await settled();
    expect(screen.getByLabelText("Engram source")).toBeInTheDocument();
    expect(
      screen.queryByRole("heading", { name: "Alpha", level: 1 }),
    ).toBeNull();
  });

  it("Close rides a save that is already in flight and finishes on it", async () => {
    const { put, land } = gatedPut();
    serveEditor({
      "/domains/eng/engrams/alpha": (_path, init) =>
        init?.method === "PUT" ? put() : detailResponse(),
    });
    renderApp("/d/eng/edit/alpha");
    await screen.findByLabelText("Engram source");
    const status = await screen.findByLabelText("Status");
    await userEvent.clear(status);
    await userEvent.type(status, "draft");
    await userEvent.tab();
    await waitFor(() => {
      expect(screen.getByRole("button", { name: "Save" })).toBeEnabled();
    });

    await saveNow("button");
    await waitFor(() => {
      expect(put).toHaveBeenCalledTimes(1);
    });
    // Answered while the round trip is still out: a second save cannot start,
    // so the answer rides the one that is already carrying this text.
    await userEvent.click(screen.getByRole("button", { name: "Done" }));
    await userEvent.click(
      screen.getByRole("button", { name: "Save and leave" }),
    );
    land();

    expect(
      await screen.findByRole("heading", { name: "Alpha", level: 1 }),
    ).toBeInTheDocument();
    expect(put).toHaveBeenCalledTimes(1);
  });

  it("Close never finishes on a save that no longer carries what is on screen", async () => {
    const { put, land } = gatedPut();
    serveEditor({
      "/domains/eng/engrams/alpha": (_path, init) =>
        init?.method === "PUT" ? put() : detailResponse(),
    });
    renderApp("/d/eng/edit/alpha");
    await screen.findByLabelText("Engram source");
    const status = await screen.findByLabelText("Status");
    await userEvent.clear(status);
    await userEvent.type(status, "draft");
    await userEvent.tab();
    await waitFor(() => {
      expect(screen.getByRole("button", { name: "Save" })).toBeEnabled();
    });

    await saveNow("button");
    await waitFor(() => {
      expect(put).toHaveBeenCalledTimes(1);
    });
    // The author keeps working while the round trip is out, and only then asks
    // to be closed out. What is in flight is a version of this engram that has
    // already been left behind.
    await userEvent.clear(await screen.findByLabelText("Status"));
    await userEvent.type(screen.getByLabelText("Status"), "legacy");
    await userEvent.tab();
    await waitFor(() => {
      expect(
        mountedView(screen.getByLabelText("Engram source")).state.sliceDoc(),
      ).toContain("legacy");
    });
    await userEvent.click(screen.getByRole("button", { name: "Done" }));
    await userEvent.click(
      screen.getByRole("button", { name: "Save and leave" }),
    );
    land();

    // Closing on it would be a lie about text the server has never seen, so
    // the save lands and leaves the author on their own newer buffer, which
    // the header still calls unsaved: the receipt was for older text.
    await waitFor(() => {
      expect(put).toHaveBeenCalledTimes(1);
    });
    await settled();
    expect(screen.getByText("Unsaved changes")).toBeInTheDocument();
    expect(screen.queryByText("Saved")).toBeNull();
    expect(screen.getByLabelText("Engram source")).toBeInTheDocument();
    expect(
      screen.queryByRole("heading", { name: "Alpha", level: 1 }),
    ).toBeNull();
    // And the newer text is recoverable: the save's own success handler must
    // not delete the one copy of what it did not carry.
    expect(readDraft("ada", "eng", "alpha")?.content).toContain(
      "status: legacy",
    );
  });

  it("a refused save disarms the exit rather than taking the next one", async () => {
    const put = vi.fn(() => {
      throw new ApiProblem(500, "server error", "the index is on fire");
    });
    serveEditor({
      "/domains/eng/engrams/alpha": (_path, init) =>
        init?.method === "PUT" ? put() : detailResponse(),
    });
    renderApp("/d/eng/edit/alpha");
    await screen.findByLabelText("Engram source");
    const status = await screen.findByLabelText("Status");
    await userEvent.clear(status);
    await userEvent.type(status, "draft");
    await userEvent.tab();
    await waitFor(() => {
      expect(screen.getByRole("button", { name: "Save" })).toBeEnabled();
    });

    await userEvent.click(screen.getByRole("button", { name: "Done" }));
    await userEvent.click(
      screen.getByRole("button", { name: "Save and leave" }),
    );

    expect(await screen.findByText(/the index is on fire/)).toBeInTheDocument();
    await settled();
    expect(screen.getByLabelText("Engram source")).toBeInTheDocument();
    expect(
      screen.queryByRole("heading", { name: "Alpha", level: 1 }),
    ).toBeNull();
  });

  it("Close never saves twice for one press", async () => {
    const put = vi.fn(() => detailResponse({ checksum: "next111" }));
    serveEditor({
      "/domains/eng/engrams/alpha": (_path, init) =>
        init?.method === "PUT" ? put() : detailResponse(),
    });
    renderApp("/d/eng/edit/alpha");
    await screen.findByLabelText("Engram source");
    // Save, then Close - the order the smoke journey presses them in. The
    // save left the buffer clean, so the second press has nothing to ask
    // about and nothing left to write: it only leaves.
    await saveNow("keyboard");
    await screen.findByText("Saved");
    await userEvent.click(screen.getByRole("button", { name: "Done" }));
    expect(
      await screen.findByRole("heading", { name: "Alpha", level: 1 }),
    ).toBeInTheDocument();
    expect(put).toHaveBeenCalledTimes(1);
  });

  it("keeps unsaved text on screen when a later read fails", async () => {
    let broken = false;
    let failed = 0;
    serveEditor({
      "/domains/eng/engrams/alpha": () => {
        if (broken) {
          failed += 1;
          throw new ApiProblem(422, "internal", "the index is locked");
        }
        return detailResponse();
      },
    });
    renderApp("/d/eng/edit/alpha");
    const editor = await screen.findByLabelText("Engram source");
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
    expect(screen.getByLabelText("Engram source").textContent).toContain(
      "Fresh words.",
    );
  });

  it("offers a stored draft and restores it", async () => {
    localStorage.setItem(
      "fluid.draft.ada.eng/alpha",
      JSON.stringify({
        content: CONTENT.replace("A rule.", "A recovered rule."),
        baseChecksum: "3f8a1c05e2",
        savedAt: "2026-08-09T10:00:00Z",
      }),
    );
    serveEditor();
    renderApp("/d/eng/edit/alpha");
    // The reader's own clock, and no stored timestamp.
    expect(
      await screen.findByText(
        /unsaved draft .* from 2026-08-(08|09|10) \d\d:\d\d is on/i,
      ),
    ).toBeInTheDocument();
    await userEvent.click(
      screen.getByRole("button", { name: "Restore draft" }),
    );
    await waitFor(() => {
      expect(screen.getByLabelText("Engram source").textContent).toContain(
        "A recovered rule.",
      );
    });
  });

  it("restoring a draft rebuilds the buffer when the line separator differs", async () => {
    const crlfContent = CONTENT.replace(/\n/g, "\r\n");
    const lfDraftContent = CONTENT.replace("A rule.", "A recovered rule.");
    localStorage.setItem(
      "fluid.draft.ada.eng/alpha",
      JSON.stringify({
        content: lfDraftContent,
        baseChecksum: "3f8a1c05e2",
        savedAt: "2026-08-09T10:00:00Z",
      }),
    );
    serveEditor({
      "/domains/eng/engrams/alpha": (_path, init) =>
        init?.method === "PUT"
          ? stored(init, { checksum: "after99" })
          : detailResponse({ content: crlfContent }),
    });
    renderApp("/d/eng/edit/alpha");
    await screen.findByText(/unsaved draft/i);
    await userEvent.click(
      screen.getByRole("button", { name: "Restore draft" }),
    );
    await waitFor(() => {
      expect(screen.getByLabelText("Engram source").textContent).toContain(
        "A recovered rule.",
      );
    });
    // Counted in Raw mode, where every line of the file is a rendered line:
    // preview folds the frontmatter block behind one chip, and the question
    // here is about the document rather than about what decorates it.
    await userEvent.click(screen.getByRole("button", { name: "Raw" }));
    // One buffer line per "\n" in the draft's own content: a dispatch that
    // kept splitting on the CRLF-mounted state's own separator would
    // collapse the whole thing onto a single line instead.
    const expectedLines = lfDraftContent.split("\n").length;
    expect(
      screen.getByLabelText("Engram source").querySelectorAll(".cm-line"),
    ).toHaveLength(expectedLines);
    await saveNow("button");
    await screen.findByText("Saved");
    // What went on the wire is the draft's exact bytes, not a corrupted
    // round trip through the wrong separator.
    expect(putBody(0)).toEqual({ content: lfDraftContent });
  });

  it("restoring a draft with a matching line separator still uses the cheap dispatch", async () => {
    const crlfContent = CONTENT.replace(/\n/g, "\r\n");
    const crlfDraftContent = crlfContent.replace(
      "A rule.\r\n",
      "A recovered rule.\r\n",
    );
    localStorage.setItem(
      "fluid.draft.ada.eng/alpha",
      JSON.stringify({
        content: crlfDraftContent,
        baseChecksum: "3f8a1c05e2",
        savedAt: "2026-08-09T10:00:00Z",
      }),
    );
    serveEditor({
      "/domains/eng/engrams/alpha": (_path, init) =>
        init?.method === "PUT"
          ? stored(init, { checksum: "after99" })
          : detailResponse({ content: crlfContent }),
    });
    renderApp("/d/eng/edit/alpha");
    await screen.findByText(/unsaved draft/i);
    await userEvent.click(
      screen.getByRole("button", { name: "Restore draft" }),
    );
    await waitFor(() => {
      expect(screen.getByLabelText("Engram source").textContent).toContain(
        "A recovered rule.",
      );
    });
    // Raw for the count, for the same reason as the test above.
    await userEvent.click(screen.getByRole("button", { name: "Raw" }));
    const expectedLines = crlfDraftContent.split("\r\n").length;
    expect(
      screen.getByLabelText("Engram source").querySelectorAll(".cm-line"),
    ).toHaveLength(expectedLines);
    await saveNow("button");
    await screen.findByText("Saved");
    expect(putBody(0)).toEqual({ content: crlfDraftContent });
  });

  it("discarding the draft keeps the server text and drops the banner", async () => {
    localStorage.setItem(
      "fluid.draft.ada.eng/alpha",
      JSON.stringify({
        content: "other",
        baseChecksum: "3f8a1c05e2",
        savedAt: "",
      }),
    );
    serveEditor();
    renderApp("/d/eng/edit/alpha");
    await screen.findByText(/unsaved draft/i);
    await userEvent.click(
      screen.getByRole("button", { name: "Discard draft" }),
    );
    await waitFor(() => {
      expect(screen.queryByText(/unsaved draft/i)).not.toBeInTheDocument();
    });
    expect(localStorage.getItem("fluid.draft.ada.eng/alpha")).toBeNull();
  });

  it("clears the draft on a successful save", async () => {
    serveEditor({
      "/domains/eng/engrams/alpha": (_path, init) =>
        init?.method === "PUT"
          ? detailResponse({ checksum: "next111" })
          : detailResponse(),
    });
    renderApp("/d/eng/edit/alpha");
    await screen.findByLabelText("Engram source");
    localStorage.setItem(
      "fluid.draft.ada.eng/alpha",
      JSON.stringify({
        content: "mid-edit",
        baseChecksum: "3f8a1c05e2",
        savedAt: "",
      }),
    );
    await saveNow("keyboard");
    await screen.findByText("Saved");
    expect(localStorage.getItem("fluid.draft.ada.eng/alpha")).toBeNull();
  });

  function conflictAnswer() {
    return new ApiProblem(
      412,
      "precondition failed",
      "stale edit: engram changed since it was read",
      {
        current_etag: '"srv999"',
        current_content: CONTENT.replace("A rule.", "Somebody else's rule."),
      },
    );
  }

  it("a stale save opens the conflict view with both versions", async () => {
    serveEditor({
      "/domains/eng/engrams/alpha": (_path, init) => {
        if (init?.method === "PUT") {
          throw conflictAnswer();
        }
        return detailResponse();
      },
    });
    renderApp("/d/eng/edit/alpha");
    await screen.findByLabelText("Engram source");
    await saveNow("keyboard");
    expect(
      await screen.findByRole("dialog", { name: /someone else saved/i }),
    ).toBeInTheDocument();
    expect(screen.getByText(/Somebody else's rule\./)).toBeInTheDocument();
    // What to do, and none of the server's checksums.
    expect(
      screen.getByText("Nothing is lost yet. Pick the version to keep."),
    ).toBeInTheDocument();
  });

  it("the conflict view gives the focus back to the text", async () => {
    serveEditor({
      "/domains/eng/engrams/alpha": (_path, init) => {
        if (init?.method === "PUT") {
          throw conflictAnswer();
        }
        return detailResponse();
      },
    });
    renderApp("/d/eng/edit/alpha");
    await screen.findByLabelText("Engram source");
    for (const way of ["Escape", "Take the server version"]) {
      await saveNow("keyboard");
      await screen.findByRole("dialog", { name: /someone else saved/i });
      if (way === "Escape") {
        await userEvent.keyboard("{Escape}");
      } else {
        await userEvent.click(screen.getByRole("button", { name: way }));
      }
      await waitFor(() => {
        expect(screen.getByLabelText("Engram source")).toHaveFocus();
      });
    }
  });

  it("overwrite retries with the server's current token and keeps my text", async () => {
    let puts = 0;
    const seen: Array<Record<string, string>> = [];
    serveEditor({
      "/domains/eng/engrams/alpha": (_path, init) => {
        if (init?.method === "PUT") {
          seen.push((init.headers ?? {}) as Record<string, string>);
          puts += 1;
          if (puts === 1) {
            throw conflictAnswer();
          }
          return detailResponse({ checksum: "after99" });
        }
        return detailResponse();
      },
    });
    renderApp("/d/eng/edit/alpha");
    await screen.findByLabelText("Engram source");
    await saveNow("keyboard");
    await screen.findByRole("dialog", { name: /someone else saved/i });
    await userEvent.click(
      screen.getByRole("button", { name: "Save mine over it" }),
    );
    await screen.findByText("Saved");
    expect(seen[1]).toEqual({ "If-Match": '"srv999"' });
  });

  it("taking the server version snapshots my text as a draft first", async () => {
    serveEditor({
      "/domains/eng/engrams/alpha": (_path, init) => {
        if (init?.method === "PUT") {
          throw conflictAnswer();
        }
        return detailResponse();
      },
    });
    renderApp("/d/eng/edit/alpha");
    await screen.findByLabelText("Engram source");
    await saveNow("keyboard");
    await screen.findByRole("dialog", { name: /someone else saved/i });
    await userEvent.click(
      screen.getByRole("button", { name: "Take the server version" }),
    );
    await waitFor(() => {
      expect(screen.getByLabelText("Engram source").textContent).toContain(
        "Somebody else's rule.",
      );
    });
    // Mine is not gone: it is the draft now.
    const draft = localStorage.getItem("fluid.draft.ada.eng/alpha");
    expect(draft).not.toBeNull();
    const parsedDraft = JSON.parse(draft ?? "{}") as { content: string };
    expect(parsedDraft.content).toEqual(expect.stringContaining("A rule."));
  });

  it("taking the server version rebuilds the buffer when the line separator differs", async () => {
    const crlfContent = CONTENT.replace(/\n/g, "\r\n");
    const lfServerContent = CONTENT.replace("A rule.", "Somebody else's rule.");
    serveEditor({
      "/domains/eng/engrams/alpha": (_path, init) => {
        if (init?.method === "PUT") {
          throw new ApiProblem(
            412,
            "precondition failed",
            "stale edit: engram changed since it was read",
            { current_etag: '"srv999"', current_content: lfServerContent },
          );
        }
        return detailResponse({ content: crlfContent });
      },
    });
    renderApp("/d/eng/edit/alpha");
    await openBuffer();
    await saveNow("keyboard");
    await screen.findByRole("dialog", { name: /someone else saved/i });
    await userEvent.click(
      screen.getByRole("button", { name: "Take the server version" }),
    );
    await waitFor(() => {
      expect(screen.getByLabelText("Engram source").textContent).toContain(
        "Somebody else's rule.",
      );
    });
    // Raw for the count, so the folded frontmatter block is rendered as its
    // lines: this is a question about the rebuilt document.
    await userEvent.click(screen.getByRole("button", { name: "Raw" }));
    // One buffer line per "\n" in the server's content: a dispatch that kept
    // splitting on the CRLF-mounted state's own separator would collapse the
    // whole thing onto a single line instead.
    const expectedLines = lfServerContent.split("\n").length;
    expect(
      screen.getByLabelText("Engram source").querySelectorAll(".cm-line"),
    ).toHaveLength(expectedLines);
  });

  it("a buffer rebuilt while raw comes back raw, not silently decorated", async () => {
    const crlfContent = CONTENT.replace(/\n/g, "\r\n");
    const lfServerContent = CONTENT.replace("A rule.", "Somebody else's rule.");
    serveEditor({
      "/domains/eng/engrams/alpha": (_path, init) => {
        if (init?.method === "PUT") {
          throw new ApiProblem(
            412,
            "precondition failed",
            "stale edit: engram changed since it was read",
            { current_etag: '"srv999"', current_content: lfServerContent },
          );
        }
        return detailResponse({ content: crlfContent });
      },
    });
    renderApp("/d/eng/edit/alpha");
    await openBuffer();
    await userEvent.click(screen.getByRole("button", { name: "Raw" }));
    await waitFor(() => {
      expect(screen.getByLabelText("Engram source").textContent).toContain(
        "# Alpha",
      );
    });
    // The separator differs, so this swap rebuilds the whole state rather
    // than dispatching into it - the path that would drop the compartment.
    await saveNow("keyboard");
    await screen.findByRole("dialog", { name: /someone else saved/i });
    await userEvent.click(
      screen.getByRole("button", { name: "Take the server version" }),
    );
    await waitFor(() => {
      expect(screen.getByLabelText("Engram source").textContent).toContain(
        "Somebody else's rule.",
      );
    });
    // Still raw, in the button's state and in the buffer alike.
    expect(screen.getByRole("button", { name: "Raw" })).toHaveAttribute(
      "aria-pressed",
      "true",
    );
    expect(screen.getByLabelText("Engram source").textContent).toContain(
      "# Alpha",
    );
    // And the toggle still reaches the rebuilt state.
    await userEvent.click(screen.getByRole("button", { name: "Raw" }));
    await waitFor(() => {
      expect(screen.getByLabelText("Engram source").textContent).not.toContain(
        "# Alpha",
      );
    });
  });

  it("keep editing closes the dialog without touching the buffer, the draft or the stale token", async () => {
    serveEditor({
      "/domains/eng/engrams/alpha": (_path, init) => {
        if (init?.method === "PUT") {
          throw conflictAnswer();
        }
        return detailResponse();
      },
    });
    renderApp("/d/eng/edit/alpha");
    const editor = await screen.findByLabelText("Engram source");
    const beforeText = editor.textContent;
    await saveNow("keyboard");
    await screen.findByRole("dialog", { name: /someone else saved/i });
    expect(localStorage.getItem("fluid.draft.ada.eng/alpha")).toBeNull();
    await userEvent.click(screen.getByRole("button", { name: "Keep editing" }));
    await waitFor(() => {
      expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    });
    // The buffer is exactly what it was.
    expect(screen.getByLabelText("Engram source").textContent).toBe(beforeText);
    // No draft appeared: cancelling wrote nothing.
    expect(localStorage.getItem("fluid.draft.ada.eng/alpha")).toBeNull();
    // The token never moved: the next save meets the same stale checksum and
    // the same refusal, rather than a fresh If-Match it was never granted.
    await saveNow("keyboard");
    await screen.findByRole("dialog", { name: /someone else saved/i });
    expect(putIfMatch(0)).toBe('"3f8a1c05e2"');
    expect(putIfMatch(1)).toBe('"3f8a1c05e2"');
    expect(putBody(0)).toEqual({ content: CONTENT });
    expect(putBody(1)).toEqual({ content: CONTENT });
  });

  it("hard errors disable saving", async () => {
    serveEditor({
      "/validate": () => ({
        errors: 1,
        findings: [
          {
            rule: "E001",
            severity: "error",
            message: "frontmatter will not parse",
            line: 1,
            fix: null,
          },
        ],
      }),
    });
    renderApp("/d/eng/edit/alpha");
    const editor = await openBuffer();
    expect(await screen.findByText(/block saving/i)).toBeInTheDocument();
    // The findings the alert points at are in reach on a phone too: the
    // Details disclosure opens when hard errors appear.
    expect(screen.getByRole("button", { name: "Details" })).toHaveAttribute(
      "aria-expanded",
      "true",
    );
    // Save stands once there is unsaved text, and the findings hold it back.
    typeAtEnd(editor, "x");
    await waitFor(() => {
      expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();
    });
  });

  it("hard errors block the keyboard save too, not only the button", async () => {
    const put = vi.fn(() => detailResponse({ checksum: "next111" }));
    serveEditor({
      "/validate": () => ({
        errors: 1,
        findings: [
          {
            rule: "E001",
            severity: "error",
            message: "frontmatter will not parse",
            line: 1,
            fix: null,
          },
        ],
      }),
      "/domains/eng/engrams/alpha": (_path, init) =>
        init?.method === "PUT" ? put() : detailResponse(),
    });
    renderApp("/d/eng/edit/alpha");
    const editor = await screen.findByLabelText("Engram source");
    await screen.findByText(/block saving/i);
    editor.focus();
    // Mod-S dispatches the same `requestSave` the button's `onClick` calls;
    // the hard-error check lives there, not only in the button's `disabled`
    // attribute, so this exercises the keyboard path rather than the button.
    await userEvent.keyboard("{Control>}s{/Control}");
    expect(put).not.toHaveBeenCalled();
  });

  it("rule warnings never block saving", async () => {
    const put = vi.fn(() => detailResponse({ checksum: "next111" }));
    serveEditor({
      "/validate": () => ({
        errors: 0,
        findings: [
          {
            rule: "T005",
            severity: "warning",
            message: "superseded without successor",
            line: null,
            fix: "add - superseded_by [[Target]]",
          },
        ],
      }),
      "/domains/eng/engrams/alpha": (_path, init) =>
        init?.method === "PUT" ? put() : detailResponse(),
    });
    renderApp("/d/eng/edit/alpha");
    await screen.findByLabelText("Engram source");
    await waitFor(() => {
      expect(
        screen.getByText(/superseded without successor/),
      ).toBeInTheDocument();
    });
    // The finding is visible, but it never touched the gate.
    typeAtEnd(await openBuffer(), "x");
    expect(await screen.findByRole("button", { name: "Save" })).toBeEnabled();
    await saveNow("button");
    await waitFor(() => {
      expect(put).toHaveBeenCalled();
    });
  });

  it("says checking is unavailable rather than promising forever when /validate is refused", async () => {
    serveEditor({
      "/validate": () => {
        throw new ApiProblem(403, "forbidden", "validation is not available");
      },
    });
    renderApp("/d/eng/edit/alpha");
    await screen.findByLabelText("Engram source");
    await waitFor(() => {
      expect(screen.getByText(/unavailable/i)).toBeInTheDocument();
    });
    // No verdict landed at all, hard or otherwise: a dry run that cannot
    // even be asked never blocks a save.
    typeAtEnd(await openBuffer(), "x");
    expect(await screen.findByRole("button", { name: "Save" })).toBeEnabled();
  });

  it("the hard-error gate holds through an in-flight revalidation and lifts only when a clean report lands", async () => {
    // Two `/validate` answers this test controls the timing of, so the
    // second request can be left hanging while the gate is checked.
    let resolveFirst: (value: unknown) => void = () => undefined;
    let resolveSecond: (value: unknown) => void = () => undefined;
    const first = new Promise((resolve) => {
      resolveFirst = resolve;
    });
    const second = new Promise((resolve) => {
      resolveSecond = resolve;
    });
    let calls = 0;
    serveEditor({
      "/validate": () => {
        calls += 1;
        return calls === 1 ? first : second;
      },
    });
    renderApp("/d/eng/edit/alpha");
    await screen.findByLabelText("Engram source");
    await waitFor(() => {
      expect(calls).toBe(1);
    });
    resolveFirst({
      errors: 1,
      findings: [
        {
          rule: "E001",
          severity: "error",
          message: "frontmatter will not parse",
          line: 1,
          fix: null,
        },
      ],
    });
    await screen.findByText(/block saving/i);

    // A further edit changes the buffer, which - once the debounce settles
    // - changes the validate query's key and starts a second request that
    // has not answered yet.
    const status = screen.getByLabelText("Status");
    await userEvent.clear(status);
    await userEvent.type(status, "draft");
    await userEvent.tab();
    await waitFor(() => {
      expect(calls).toBe(2);
    });

    // The server never re-checks these rule families on save (the verify
    // ceiling), so this gate is the only enforcement there is: the stale
    // hard-error verdict must hold through the window where the fresh one
    // has not landed, or a click here would save invalid content.
    expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();

    resolveSecond({ errors: 0, findings: [] });
    await waitFor(() => {
      expect(screen.getByRole("button", { name: "Save" })).toBeEnabled();
    });
  });

  // Sharing is for your own unfolded work, and a granted draft is not that.
  it("offers Share on an own draft and names the owner on a granted one", async () => {
    serveEditor({
      "/domains/eng/engrams/alpha": () => detailResponse({ draft: true }),
    });
    renderApp("/d/eng/edit/alpha");
    expect(
      await screen.findByRole("button", { name: "Share draft" }),
    ).toBeVisible();
  });

  it("closing the share dialog gives the focus back to Share draft", async () => {
    serveEditor({
      "/domains/eng/engrams/alpha": () => detailResponse({ draft: true }),
      "/draft-links": () => [],
    });
    renderApp("/d/eng/edit/alpha");
    const share = await screen.findByRole("button", { name: "Share draft" });
    share.focus();
    await userEvent.keyboard("{Enter}");
    await screen.findByRole("dialog", { name: "Share this draft" });
    await userEvent.keyboard("{Escape}");
    await waitFor(() => {
      expect(share).toHaveFocus();
    });
  });

  it("names whose draft a granted one is, and offers no Share on it", async () => {
    serveEditor({
      "/domains/eng/engrams/alpha": () =>
        detailResponse({ draft: true, draft_owner: "alice" }),
    });
    renderApp("/d/eng/edit/alpha");
    // The editor must say whose work is in the buffer: it is the one screen
    // that would otherwise show somebody else's text as though it were yours.
    expect(await screen.findByText("alice's draft")).toBeVisible();
    expect(
      screen.queryByRole("button", { name: "Share draft" }),
    ).not.toBeInTheDocument();
  });

  /** The join this window holds, as the `/draft/<token>` screen stores it. */
  function holdJoin(overrides: Record<string, string> = {}) {
    sessionStorage.setItem(
      JOIN_KEY_STORAGE,
      JSON.stringify({
        key: "k1",
        domain: "eng",
        path: "alpha.md",
        owner: "alice",
        permalink: "alpha",
        ...overrides,
      }),
    );
  }

  /** The options the screen last asked the session hook for. */
  function askedFor(): Record<string, unknown> {
    const call = collabMock.mock.calls.at(-1);
    if (!call) {
      throw new Error("the screen opened no session");
    }
    return call[0] as unknown as Record<string, unknown>;
  }

  // The header says whose draft this is; the room has to be over the same
  // document, or every keystroke lands in a draft of this reader's own while
  // the screen says otherwise.
  it("opens the owner's room on a granted draft this window joined", async () => {
    holdJoin();
    serveEditor({
      "/domains/eng/engrams/alpha": () =>
        detailResponse({ draft: true, draft_owner: "alice" }),
    });
    renderApp("/d/eng/edit/alpha");
    expect(await screen.findByText("alice's draft")).toBeVisible();
    expect(askedFor().overlay).toBe("alice");
    expect(askedFor().enabled).toBe(true);
  });

  // Seeing a draft and editing it are two steps: with no join there is no
  // room to open at all, and the buffer stays the draft the read handed over.
  it("opens no room on a granted draft this window has not joined", async () => {
    serveEditor({
      "/domains/eng/engrams/alpha": () =>
        detailResponse({
          draft: true,
          draft_owner: "alice",
          content: CONTENT.replace("A rule.", "What alice has not shared yet."),
        }),
    });
    renderApp("/d/eng/edit/alpha");
    expect(await screen.findByText("alice's draft")).toBeVisible();
    expect(askedFor().overlay).toBeUndefined();
    expect(askedFor().enabled).toBe(false);
    // And what stands in the buffer is her draft, which is what the read
    // handed over: the property the room binding exists to keep true.
    await openBuffer("What alice has not shared yet.");
  });

  // A join to a different page is not a join to this one.
  it("opens no room when the held join names another document", async () => {
    holdJoin({ permalink: "beta", path: "beta.md" });
    serveEditor({
      "/domains/eng/engrams/alpha": () =>
        detailResponse({ draft: true, draft_owner: "alice" }),
    });
    renderApp("/d/eng/edit/alpha");
    expect(await screen.findByText("alice's draft")).toBeVisible();
    expect(askedFor().overlay).toBeUndefined();
    expect(askedFor().enabled).toBe(false);
  });

  // Nothing changes for an ordinary page: this account's own document, which
  // is what a room with no owner named is.
  it("opens this account's own room on a page nobody granted", async () => {
    serveEditor();
    renderApp("/d/eng/edit/alpha");
    await screen.findByLabelText("Engram source");
    expect(askedFor().overlay).toBeUndefined();
    expect(askedFor().enabled).toBe(true);
  });
});

describe("the engram editor in a session", () => {
  /** Mount the editor on a joined room and wait for the bound buffer. */
  async function openRoom(overrides: Partial<CollabSession> = {}) {
    const room = joinedSession(overrides);
    serveEditor();
    renderApp("/d/eng/edit/alpha");
    const editor = await openBuffer();
    return { ...room, editor };
  }

  it("waits on a skeleton while the session is still connecting", async () => {
    collabMock.mockReturnValue({ ...soloCollabSession(), mode: "connecting" });
    serveEditor();
    renderApp("/d/eng/edit/alpha");
    expect(
      await screen.findByLabelText("Connecting the session"),
    ).toBeInTheDocument();
    expect(screen.queryByLabelText("Engram source")).not.toBeInTheDocument();
  });

  it("names everybody in the room, the local author included", async () => {
    await openRoom();
    const chips = screen.getByRole("list", { name: /in this session/i });
    expect(chips).toHaveAccessibleName(/Ada Lovelace/);
    expect(chips).toHaveAccessibleName(/Grace Hopper/);
    expect(chips.textContent).toContain("Grace Hopper");
    // The local author is marked rather than listed as a stranger.
    expect(chips).toHaveAccessibleName(/Ada Lovelace \(you\)/);
    // Overlapping avatars in each person's own color, initial on top.
    const avatars = within(chips).getAllByRole("listitem");
    expect(avatars).toHaveLength(2);
    expect(avatars[1]).toHaveStyle({ backgroundColor: "#f59e0b" });
    expect(avatars[1]?.textContent).toContain("G");
  });

  /**
   * An agent working in the room is a peer of the room, not an event that
   * happens to the text: it gets a chip with its own name, a glyph that says
   * it is an agent, and a color like anybody else's.
   *
   * The glyph is decorative rather than announced: the server already appends
   * "(agent: ...)" onto the participant's own name, so a screen reader that
   * also read the glyph's label would hear "agent" twice for the same chip.
   * The chip's accessible name is the room list's own label plus the name
   * text, which already carries the word.
   *
   * Run at both widths, because the strip lives above the buffer rather than
   * in the details column: a presence feature that vanished at full width
   * would vanish for exactly the person who widened the window to work
   * alongside somebody. Each leg proves it took by the column itself, which
   * is the difference between the two.
   */
  describe.each([
    { width: "the reading measure", fullWidth: false },
    { width: "full width", fullWidth: true },
  ])("with an agent in the room at $width", ({ fullWidth }) => {
    it("names the agent as its own peer, with a decorative robot glyph", async () => {
      localStorage.setItem(LAYOUT_WIDTH_KEY, fullWidth ? "full" : "reading");
      await openRoom({
        participants: [
          { name: "Ada Lovelace", color: "#0ea5e9", self: true, agent: false },
          {
            name: "ada (agent: claude-code/2.0)",
            color: "#f59e0b",
            self: false,
            agent: true,
          },
        ],
      });
      // The Details rail stands at both widths now; the leg is told apart
      // by the frame's own attribute.
      expect(screen.getByRole("main").getAttribute("data-width")).toBe(
        fullWidth ? "full" : null,
      );
      const chips = screen.getByRole("list", { name: /in this session/i });
      expect(chips.textContent).toContain("ada (agent: claude-code/2.0)");
      expect(chips).toHaveAccessibleName(/ada \(agent: claude-code\/2.0\)/);
      // One glyph, on the one peer that is not a person, hidden from
      // assistive tech since the name already carries the agent word.
      const glyphs = chips.querySelectorAll('svg[aria-hidden="true"]');
      expect(glyphs).toHaveLength(1);
    });
  });

  it("has no Save button in a room, and Mod-S asks the session to flush and never PUTs", async () => {
    const { flush } = await openRoom();
    // The server saves the room on its own: Save is for a solo buffer only.
    expect(screen.queryByRole("button", { name: "Save" })).toBeNull();
    await saveNow("keyboard");
    expect(flush).toHaveBeenCalled();
    expect(puts()).toHaveLength(0);
  });

  it("the keyboard save in a session flushes and never PUTs", async () => {
    // The exact leak the collab transport exists to prevent: a Mod-S that
    // still ran the solo mutation would PUT the mount-time checksum at a
    // server that is debounce-saving the same engram.
    const { flush, editor } = await openRoom();
    const view = mountedView(editor);
    act(() => {
      view.dom.dispatchEvent(new CustomEvent(SAVE_EVENT));
    });
    expect(flush).toHaveBeenCalled();
    expect(puts()).toHaveLength(0);
  });

  it("Done in a room that still owes a save asks it to flush and waits", async () => {
    const { flush } = await openRoom({ saveState: "pending" });
    await userEvent.click(screen.getByRole("link", { name: "Done" }));
    expect(flush).toHaveBeenCalled();
    expect(
      await screen.findByText("Saving before you leave."),
    ).toBeInTheDocument();
    expect(screen.getByLabelText("Engram source")).toBeInTheDocument();
  });

  it("Done is the plain way out of a room that owes nothing, saving nothing itself", async () => {
    const { flush } = await openRoom();
    // The server owns the write in a session, so the promise this control can
    // keep is leaving - and it keeps it as a link, the way it always has.
    const done = screen.getByRole("link", { name: "Done" });
    expect(done).toHaveAttribute("href", "/d/eng/e/alpha");
    await userEvent.click(done);
    expect(
      await screen.findByRole("heading", { name: "Alpha", level: 1 }),
    ).toBeInTheDocument();
    expect(puts()).toHaveLength(0);
    expect(flush).not.toHaveBeenCalled();
  });

  it("a rename the room reports moves the tree on, so the sidebar stops pointing at nothing", async () => {
    joinedSession({ permalink: "sharper-alpha" });
    // The editor is held back until the sidebar has read the tree, so the
    // count below is the count before the receipt rather than a race with it.
    let release: () => void = () => undefined;
    const opened = new Promise<void>((resolve) => {
      release = resolve;
    });
    apiMock.mockImplementation(
      answersFor({
        "/auth/me": () => meResponse({ user: userFixture() }),
        "/domains": domainsResponse,
        "/domains/eng/engrams/alpha": async () => {
          await opened;
          return detailResponse();
        },
        "/domains/eng/engrams/sharper-alpha": () =>
          detailResponse({ permalink: "sharper-alpha" }),
        "/graph": () => graphResponse(),
        "/validate": () => ({ findings: [], errors: 0 }),
        "/domains/eng/tree": () => ({
          domain: "eng",
          path: "/",
          folders: [],
          engrams: [
            {
              permalink: "alpha",
              title: "Alpha",
              type: "engram",
              status: "stable",
              path: "alpha.md",
            },
          ],
        }),
      }),
    );
    renderApp("/d/eng/edit/alpha");
    await screen.findByRole("link", { name: "Alpha" });
    const before = trees().length;

    release();

    // The room renamed the engram, which is one of the things a tree row is
    // drawn from. The server saves a session on its own schedule, so this
    // discrete receipt is the one moment the sidebar can be told - once.
    await waitFor(() => {
      expect(trees().length).toBeGreaterThan(before);
    });
  });

  it("a format-bar insertion reaches the shared text exactly once", async () => {
    const { editor, ytext } = await openRoom();
    const view = mountedView(editor);
    act(() => {
      view.dispatch({ selection: { anchor: view.state.doc.length } });
    });
    await insertTable();
    // The command is a plain transaction on the bound buffer, so the binding
    // writes it into Y.Text once. A skeleton that had been pushed into the
    // shared text by hand as well would be in here twice.
    expect(ytext.toJSON().split("| Column | Column |")).toHaveLength(2);
    expect(ytext.toJSON()).toBe(docText(view.state));
  });

  it("shows a refused session save in the server's own words", async () => {
    await openRoom({
      saveState: "failed",
      saveDetail: "the file is read only",
    });
    // The server's words verbatim, and announced rather than merely shown.
    const alert = await screen.findByText("the file is read only");
    expect(alert).toHaveAttribute("role", "alert");
  });

  it("says so while the session is writing", async () => {
    await openRoom({ saveState: "pending" });
    expect(screen.getByText("Saving")).toBeInTheDocument();
    expect(screen.queryByText("Saved")).toBeNull();
  });

  it("raises the room's notice when an outside change was folded in", async () => {
    await openRoom({ mergeNotice: true });
    const notice = await screen.findByText(/folded into this session/i);
    expect(notice).toHaveAttribute("role", "status");
  });

  it("normalizes pasted CRLF text at the end of the document to LF", async () => {
    const { editor, ytext } = await openRoom();
    const view = mountedView(editor);
    const end = view.state.doc.length;
    const pasted = "x\r\ny\r\n";
    act(() => {
      // Shaped like the paste it stands in for, cursor after the insert
      // included: that selection belongs to the longer, unrewritten text, so
      // a filter that handed it back would put it past the end of the
      // document it rewrote and CodeMirror would refuse the transaction.
      view.dispatch({
        changes: { from: end, insert: pasted },
        selection: { anchor: end + pasted.length },
      });
    });
    // Nothing threw, and no stray CR reached the buffer or the shared text -
    // a CR in LF session space would land in every participant's file.
    expect(view.state.doc.toString()).toContain("x\ny\n");
    expect(view.state.doc.toString()).not.toContain("\r");
    expect(ytext.toJSON()).toContain("x\ny\n");
    expect(ytext.toJSON()).not.toContain("\r");
  });

  it("takes a remote line carrying a lone CR exactly as the room sent it", async () => {
    // The normalization above must never touch the binding's own write-back.
    // Rebuilding that transaction drops the annotation y-codemirror.next
    // checks, so its sync plugin would write the remote insert BACK into the
    // shared text: the whole room ends up with the line twice and the buffer
    // and the document never agree again. A lone CR is a real line to
    // receive - the server admits a stray-CR file and broadcasts such lines.
    const { doc, ytext, editor } = await openRoom();
    const view = mountedView(editor);
    act(() => {
      doc.transact(() => {
        ytext.insert(ytext.length, "a stray\rcarriage return\n");
      }, "a remote author");
    });
    await waitFor(() => {
      expect(editor.textContent).toContain("carriage return");
    });
    // One copy in the shared text, and the buffer is that text verbatim.
    expect(ytext.toJSON()).toBe(`${CONTENT}a stray\rcarriage return\n`);
    expect(view.state.doc.toString()).toBe(ytext.toJSON());
  });

  it("shows a remote edit in the frontmatter form beside the buffer", async () => {
    const { doc, ytext, editor } = await openRoom();
    expect(await screen.findByLabelText("Status")).toHaveValue("stable");
    act(() => {
      doc.transact(() => {
        ytext.delete(CONTENT.indexOf("stable"), "stable".length);
        ytext.insert(CONTENT.indexOf("stable"), "draft");
      }, "a remote author");
    });
    // The binding put it in the buffer, and the form reads the buffer: the
    // rail beside the text is a view over what the room agreed on.
    await waitFor(() => {
      expect(mountedView(editor).state.sliceDoc()).toContain("status: draft");
    });
    expect(await screen.findByLabelText("Status")).toHaveValue("draft");
  });

  it("does not offer a draft that is the room's own text on a CRLF file", async () => {
    // The room is LF space and the stored draft is file space, so a CRLF
    // engram whose draft is byte-identical to what everyone is looking at
    // would otherwise be offered on every mount - and accepting it would
    // dispatch a whole-document rewrite into the shared text.
    localStorage.setItem(
      "fluid.draft.ada.eng/alpha",
      JSON.stringify({
        content: CONTENT.replace(/\n/g, "\r\n"),
        baseChecksum: "3f8a1c05e2",
        savedAt: "2026-08-09T10:00:00Z",
      }),
    );
    await openRoom({ separator: "\r\n" });
    expect(screen.queryByText(/unsaved draft/i)).not.toBeInTheDocument();
  });

  it("says it is reconnecting and grays the room out while the socket is down", async () => {
    await openRoom({ status: "reconnecting" });
    const notice = await screen.findByText("Offline, kept on this device");
    // Announced: the socket dropped without anybody asking, and what the
    // author needs to know is that their typing is not being lost.
    expect(notice).toHaveAttribute("role", "status");
    expect(screen.queryByText("Saved")).toBeNull();
    // The chips are still there - those people are still in the room - but
    // dimmed, because who is where stopped being current the moment the
    // awareness channel went quiet.
    const chips = screen.getByRole("list", { name: /in this session/i });
    expect(chips.className).toContain("grayscale");
  });

  it("says nothing about the connection while the room is connected", async () => {
    await openRoom();
    expect(screen.queryByText(/offline/i)).not.toBeInTheDocument();
    const chips = screen.getByRole("list", { name: /in this session/i });
    expect(chips.className).not.toContain("grayscale");
  });

  it("prompts on unload while the session still owes a save", async () => {
    await openRoom({ saveState: "pending" });
    const event = new Event("beforeunload", { cancelable: true });
    act(() => {
      window.dispatchEvent(event);
    });
    // The session's own verdict, not the solo dirty flag: in a room the
    // server saves, and "pending" means it has not said it landed yet.
    expect(event.defaultPrevented).toBe(true);
  });

  it("lets an unload through once the session says everything is saved", async () => {
    await openRoom({ saveState: "ok" });
    const event = new Event("beforeunload", { cancelable: true });
    act(() => {
      window.dispatchEvent(event);
    });
    expect(event.defaultPrevented).toBe(false);
  });

  it("lets a session save through the client's own hard errors", async () => {
    // The server's parse refusal is the gate in a room, and it answers on
    // the control channel. Blocking the button while Mod-S and the server's
    // own debounce save anyway would be a lie told by a disabled control.
    const { flush } = joinedSession();
    serveEditor({
      "/validate": () => ({
        errors: 1,
        findings: [
          {
            rule: "E001",
            severity: "error",
            message: "frontmatter will not parse",
            line: 1,
            fix: null,
          },
        ],
      }),
    });
    renderApp("/d/eng/edit/alpha");
    await screen.findByLabelText("Engram source");
    await waitFor(() => {
      expect(screen.getByText(/hard error/i)).toBeInTheDocument();
    });
    expect(screen.queryByRole("button", { name: "Save" })).toBeNull();
    await saveNow("keyboard");
    expect(flush).toHaveBeenCalled();
    expect(puts()).toHaveLength(0);
    // And the wording does not claim a block that is not happening.
    expect(screen.queryByText(/block saving/i)).not.toBeInTheDocument();
  });

  it("offers the pre-gap text as a draft once the room rebuilt on a new epoch", async () => {
    // What the hook writes when a reconnect lands on a restarted daemon:
    // the text as it stood, in file space, under this author's draft key.
    // The rebuilt room syncs the file's own text, so the two differ and the
    // surface's ordinary draft banner is what offers the work back.
    localStorage.setItem(
      "fluid.draft.ada.eng/alpha",
      JSON.stringify({
        content: CONTENT.replace("A rule.", "A rule I was still writing."),
        baseChecksum: "3f8a1c05e2",
        savedAt: "2026-08-09T10:00:00Z",
      }),
    );
    const { ytext } = await openRoom({ epoch: "e2" });
    expect(await screen.findByText(/unsaved draft/i)).toBeInTheDocument();
    await userEvent.click(
      screen.getByRole("button", { name: "Restore draft" }),
    );
    // Restored INTO the room: a draft recovered in a session is an ordinary
    // edit of the shared text, not a private buffer beside it.
    await waitFor(() => {
      expect(ytext.toJSON()).toContain("A rule I was still writing.");
    });
  });

  it("still offers a genuinely different draft on a CRLF file", async () => {
    localStorage.setItem(
      "fluid.draft.ada.eng/alpha",
      JSON.stringify({
        content: CONTENT.replace("A rule.", "A recovered rule.").replace(
          /\n/g,
          "\r\n",
        ),
        baseChecksum: "3f8a1c05e2",
        savedAt: "2026-08-09T10:00:00Z",
      }),
    );
    await openRoom({ separator: "\r\n" });
    expect(await screen.findByText(/unsaved draft/i)).toBeInTheDocument();
  });
});

describe("the engram editor with no session to join", () => {
  it("says it is editing solo once the attempt to join gave up", async () => {
    // The whole Group B surface, plus one quiet line saying why there are no
    // chips: a server without a session route, an old daemon, a proxy that
    // will not upgrade. Quiet on purpose - solo editing is not a failure.
    collabMock.mockReturnValue({
      ...soloCollabSession(),
      mode: "solo",
      status: "failed",
    });
    serveEditor();
    renderApp("/d/eng/edit/alpha");
    const notice = await screen.findByText(/editing solo/i);
    expect(notice).toHaveAttribute("role", "status");
    // And it is the solo surface in full: this tab saves for itself again.
    await saveNow("keyboard");
    await screen.findByText("Saved");
    expect(putBody(0)).toEqual({ content: CONTENT });
  });

  it("says why it edits alone: the access changed, the engram is gone, or the connection failed", async () => {
    for (const [closeCode, words] of [
      [4403, /no longer have access/],
      [4404, /engram was deleted/],
      [1006, /connection failed \(close code 1006\)/],
    ] as const) {
      collabMock.mockReturnValue({
        ...soloCollabSession(),
        mode: "solo",
        status: "failed",
        closeCode,
      });
      serveEditor();
      const { unmount } = renderApp("/d/eng/edit/alpha");
      expect(await screen.findByText(words)).toHaveAttribute("role", "status");
      unmount();
    }
  });

  it("reads the engram once after a 1006 and says when it is gone", async () => {
    collabMock.mockReturnValue({
      ...soloCollabSession(),
      mode: "solo",
      status: "failed",
      closeCode: 1006,
    });
    let reads = 0;
    serveEditor({
      "/domains/eng/engrams/alpha": () => {
        reads += 1;
        if (reads > 1) {
          throw new ApiProblem(404, "not found", "no such engram");
        }
        return detailResponse();
      },
    });
    renderApp("/d/eng/edit/alpha");
    expect(
      await screen.findByText("Editing solo. This engram was deleted."),
    ).toHaveAttribute("role", "status");
    expect(reads).toBe(2);
  });

  it("says nothing about solo when no session was ever attempted", async () => {
    collabMock.mockReturnValue({
      ...soloCollabSession(),
      mode: "solo",
      status: "connecting",
    });
    serveEditor();
    renderApp("/d/eng/edit/alpha");
    await screen.findByLabelText("Engram source");
    expect(screen.queryByText(/editing solo/i)).not.toBeInTheDocument();
  });
});

describe("the engram editor resolving a session conflict", () => {
  /** The room, mid-conflict, with the resolution the room picked recorded. */
  async function openConflict(conflict: CollabConflict) {
    const resolve = vi.fn(() => true);
    const room = joinedSession({
      saveState: "conflict",
      saveDetail: conflict.detail,
      conflict,
      resolve,
    });
    serveEditor();
    renderApp("/d/eng/edit/alpha");
    const editor = await openBuffer();
    return { ...room, resolve, editor };
  }

  const EDIT_CONFLICT: CollabConflict = {
    kind: "edit",
    theirs: CONTENT.replace("A rule.", "Their rule."),
    detail: "an agent rewrote this engram",
  };

  it("keeps the dialog open and says so when the room is not connected yet", async () => {
    const room = joinedSession({
      saveState: "conflict",
      saveDetail: EDIT_CONFLICT.detail,
      conflict: EDIT_CONFLICT,
      resolve: vi.fn(() => false),
    });
    serveEditor();
    renderApp("/d/eng/edit/alpha");
    await openBuffer();
    await userEvent.click(screen.getByRole("button", { name: "Resolve" }));
    const dialog = await screen.findByRole("dialog");
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Keep the session text" }),
    );
    expect(room.session.resolve).toHaveBeenCalledWith("mine");
    expect(within(dialog).getByRole("alert")).toHaveTextContent(
      "Not connected yet. Try again in a moment.",
    );
    expect(screen.getByRole("dialog")).toBeVisible();
  });

  it("does not carry an old refusal into the next conflict", async () => {
    const room = liveRoom();
    room.set({
      saveState: "conflict",
      conflict: EDIT_CONFLICT,
      resolve: vi.fn(() => false),
    });
    serveEditor();
    renderApp("/d/eng/edit/alpha");
    await openBuffer();
    await userEvent.click(screen.getByRole("button", { name: "Resolve" }));
    await userEvent.click(
      await screen.findByRole("button", { name: "Keep the session text" }),
    );
    expect(screen.getByText(/^Not connected yet/)).toBeVisible();
    // Somebody else settles it, and the next one is asked about.
    room.set({ saveState: "ok", conflict: null });
    room.set({ saveState: "conflict", conflict: { ...EDIT_CONFLICT } });
    await userEvent.click(
      await screen.findByRole("button", { name: "Resolve" }),
    );
    expect(await screen.findByRole("dialog")).toBeVisible();
    expect(screen.queryByText(/^Not connected yet/)).toBeNull();
  });

  it("pauses saving behind a banner that opens both sides", async () => {
    await openConflict(EDIT_CONFLICT);
    const banner = await screen.findByText(
      "Saving is paused: this engram changed outside the session.",
    );
    // Announced, not merely shown: saving stopped without anybody asking.
    expect(banner.closest("[role='alert']")).not.toBeNull();
    await userEvent.click(screen.getByRole("button", { name: "Resolve" }));
    // The server's own words, and both texts, before anybody chooses.
    const view = within(await screen.findByRole("dialog"));
    expect(view.getByText("an agent rewrote this engram")).toBeVisible();
    expect(view.getByText(/Their rule\./)).toBeVisible();
    expect(view.getByText(/A rule\./)).toBeVisible();
  });

  it("keeping the session text resolves as mine and leaves the buffer alone", async () => {
    const { resolve, editor } = await openConflict(EDIT_CONFLICT);
    await userEvent.click(screen.getByRole("button", { name: "Resolve" }));
    await userEvent.click(
      screen.getByRole("button", { name: "Keep the session text" }),
    );
    expect(resolve).toHaveBeenCalledWith("mine");
    // Nothing was thrown away locally: the server applies the choice and the
    // room's text is still the room's text.
    expect(editor.textContent).toContain("A rule.");
    // The dialog closes on the choice; the banner clears when the server says
    // the conflict is over.
    await waitFor(() => {
      expect(
        screen.queryByRole("button", { name: "Keep the session text" }),
      ).not.toBeInTheDocument();
    });
  });

  it("taking the file version snapshots the session text as a draft first", async () => {
    // A box rather than a bare variable: what the assertion needs is what the
    // draft store held AT the moment the choice travelled.
    const seen: { draft: Draft | null } = { draft: null };
    const resolve = vi.fn(() => {
      seen.draft = readDraft("ada", "eng", "alpha");
      return true;
    });
    joinedSession({
      saveState: "conflict",
      saveDetail: EDIT_CONFLICT.detail,
      conflict: EDIT_CONFLICT,
      resolve,
    });
    serveEditor();
    renderApp("/d/eng/edit/alpha");
    await openBuffer();
    await userEvent.click(screen.getByRole("button", { name: "Resolve" }));
    await userEvent.click(
      screen.getByRole("button", { name: "Take the file version" }),
    );
    expect(resolve).toHaveBeenCalledWith("theirs");
    // The snapshot is written BEFORE the choice travels, the same order the
    // solo 412 flow uses: the room's text is about to be replaced by theirs.
    expect(seen.draft).not.toBeNull();
    expect(seen.draft?.content).toContain("A rule.");
  });

  it("keep editing leaves the conflict pending and writes nothing", async () => {
    const { resolve } = await openConflict(EDIT_CONFLICT);
    await userEvent.click(screen.getByRole("button", { name: "Resolve" }));
    await userEvent.click(screen.getByRole("button", { name: "Keep editing" }));
    expect(resolve).not.toHaveBeenCalled();
    expect(readDraft("ada", "eng", "alpha")).toBeNull();
    // The banner stands: saving is still suspended and the way back in is
    // still on screen.
    expect(
      await screen.findByText(
        "Saving is paused: this engram changed outside the session.",
      ),
    ).toBeVisible();
    expect(screen.getByRole("button", { name: "Resolve" })).toBeVisible();
    await waitFor(() => {
      expect(screen.getByLabelText("Engram source")).toHaveFocus();
    });
  });

  it("offers the deletion its own wording and can restore with the room's text", async () => {
    const { resolve } = await openConflict({
      kind: "deleted",
      theirs: null,
      detail: "the file was deleted outside this session",
    });
    await userEvent.click(screen.getByRole("button", { name: "Resolve" }));
    const view = within(await screen.findByRole("dialog"));
    expect(
      view.getByText("This engram's file was deleted outside the session"),
    ).toBeVisible();
    // The room's text is readable while the choice is made, whichever side
    // wins: accepting the deletion gives it up.
    expect(view.getByText(/A rule\./)).toBeVisible();
    await userEvent.click(
      screen.getByRole("button", { name: "Restore with the session text" }),
    );
    expect(resolve).toHaveBeenCalledWith("mine");
  });

  it("an accepted deletion keeps the text as a draft and walks the author out", async () => {
    joinedSession({ closed: true, closedReason: "deleted" });
    serveEditor({
      "/domains/eng/manifest": () => ({ content: "# eng\n" }),
      "/domains/eng/tree": () => ({ folders: [], engrams: [] }),
      "/domains/eng/tags": () => ({ tags: [] }),
      "/domains/eng/engrams": () => ({ engrams: [], total: 0 }),
    });
    renderApp("/d/eng/edit/alpha");
    expect(
      await screen.findByText(
        "This engram was deleted; your text is kept as a draft",
      ),
    ).toBeInTheDocument();
    // The text survives the engram: the same store a crash would have used.
    const draft = readDraft("ada", "eng", "alpha");
    expect(draft?.content).toContain("A rule.");
    // And the author is not left editing a page that is gone: the notice gets
    // its beat on screen, then the domain page takes over.
    expect(
      await screen.findByRole("heading", { name: "eng" }, { timeout: 3000 }),
    ).toBeInTheDocument();
  });
  it("names a field's text it could not keep, and does not leave by itself (R100)", async () => {
    fieldKit.settle = () => Promise.resolve("a %%{ b");
    try {
      joinedSession({ closed: true, closedReason: "deleted" });
      serveEditor({
        "/domains/eng/manifest": () => ({ content: "# eng\n" }),
        "/domains/eng/tree": () => ({ folders: [], engrams: [] }),
        "/domains/eng/tags": () => ({ tags: [] }),
        "/domains/eng/engrams": () => ({ engrams: [], total: 0 }),
      });
      renderApp("/d/eng/edit/alpha");
      const said = await screen.findByText(/a %%\{ b/);
      expect(said).toBeVisible();
      await new Promise((resolve) => setTimeout(resolve, 1600));
      expect(screen.queryByRole("heading", { name: "eng" })).toBeNull();
      expect(screen.getByText(/a %%\{ b/)).toBeVisible();
      expect(readDraft("ada", "eng", "alpha")?.content).toContain("A rule.");
    } finally {
      fieldKit.settle = null;
    }
  });

  it("a field's settle that fails still snapshots and walks out", async () => {
    fieldKit.settle = () => Promise.reject(new Error("the room went"));
    try {
      joinedSession({ closed: true, closedReason: "deleted" });
      serveEditor({
        "/domains/eng/manifest": () => ({ content: "# eng\n" }),
        "/domains/eng/tree": () => ({ folders: [], engrams: [] }),
        "/domains/eng/tags": () => ({ tags: [] }),
        "/domains/eng/engrams": () => ({ engrams: [], total: 0 }),
      });
      renderApp("/d/eng/edit/alpha");
      expect(
        await screen.findByRole("heading", { name: "eng" }, { timeout: 3000 }),
      ).toBeInTheDocument();
      expect(readDraft("ada", "eng", "alpha")?.content).toContain("A rule.");
    } finally {
      fieldKit.settle = null;
    }
  });

  it("waits for a good draft's write before the snapshot and the walk out (R100)", async () => {
    let answer: (lost: string | null) => void = () => undefined;
    fieldKit.settle = () =>
      new Promise((resolve) => {
        answer = resolve;
      });
    try {
      joinedSession({ closed: true, closedReason: "deleted" });
      serveEditor({
        "/domains/eng/manifest": () => ({ content: "# eng\n" }),
        "/domains/eng/tree": () => ({ folders: [], engrams: [] }),
        "/domains/eng/tags": () => ({ tags: [] }),
        "/domains/eng/engrams": () => ({ engrams: [], total: 0 }),
      });
      renderApp("/d/eng/edit/alpha");
      await screen.findByText(
        "This engram was deleted; your text is kept as a draft",
      );
      await new Promise((resolve) => setTimeout(resolve, 1400));
      expect(readDraft("ada", "eng", "alpha")).toBeNull();
      expect(screen.queryByRole("heading", { name: "eng" })).toBeNull();
      answer(null);
      expect(
        await screen.findByRole("heading", { name: "eng" }, { timeout: 3000 }),
      ).toBeInTheDocument();
      expect(readDraft("ada", "eng", "alpha")?.content).toContain("A rule.");
    } finally {
      fieldKit.settle = null;
    }
  });

  it("a moved engram says where it went and opens there with the text carried", async () => {
    const { session } = joinedSession({
      closed: true,
      closedReason: "moved",
      movedTo: {
        domain: "eng",
        path: "guides/alpha.md",
        permalink: "guides/alpha",
      },
    });
    // At the new address the room holds the text the move saved, without
    // the line this tab typed after it.
    const moved = new Y.Doc();
    moved
      .getText(TEXT_NAME)
      .insert(
        0,
        CONTENT.replace("permalink: alpha", "permalink: guides/alpha"),
      );
    const there: CollabSession = {
      ...session,
      closed: false,
      closedReason: null,
      movedTo: null,
      ytext: moved.getText(TEXT_NAME),
      awareness: new Awareness(moved),
      epoch: "e2",
      permalink: "guides/alpha",
    };
    collabMock.mockImplementation((options) =>
      options.permalink === "guides/alpha" ? there : session,
    );
    serveEditor({
      "/domains/eng/engrams/guides/alpha": () =>
        detailResponse({
          permalink: "guides/alpha",
          path: "guides/alpha.md",
          content: CONTENT.replace(
            "permalink: alpha",
            "permalink: guides/alpha",
          ),
        }),
    });
    renderApp("/d/eng/edit/alpha");
    expect(
      await screen.findByText("This engram was moved to guides/alpha.md."),
    ).toBeInTheDocument();
    // Nothing is gone, so the author is not walked out.
    await new Promise((settle) => setTimeout(settle, 1500));
    expect(
      screen.getByText("This engram was moved to guides/alpha.md."),
    ).toBeInTheDocument();
    expect(readDraft("ada", "eng", "alpha")?.content).toContain("A rule.");
    await userEvent.click(
      screen.getByRole("button", { name: "Open it there" }),
    );
    // The draft moved with the engram, and the editor at the new address
    // offers it because it differs from what is there.
    expect(readDraft("ada", "eng", "alpha")).toBeNull();
    expect(readDraft("ada", "eng", "guides/alpha")?.content).toContain(
      "permalink: alpha",
    );
    expect(
      await screen.findByRole("button", { name: "Restore draft" }),
    ).toBeInTheDocument();
    expect(
      screen.queryByText("This engram was moved to guides/alpha.md."),
    ).not.toBeInTheDocument();
  });

  it("names no place when the engram moved where this person cannot go", async () => {
    joinedSession({ closed: true, closedReason: "moved", movedTo: null });
    serveEditor();
    renderApp("/d/eng/edit/alpha");
    expect(
      await screen.findByText(
        "This engram was moved to a place you cannot open. Your text is kept as a draft.",
      ),
    ).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Open it there" })).toBeNull();
    expect(readDraft("ada", "eng", "alpha")?.content).toContain("A rule.");
    // The notice stays: nothing walks the author away.
    await new Promise((settle) => setTimeout(settle, 1500));
    expect(
      screen.getByText(
        "This engram was moved to a place you cannot open. Your text is kept as a draft.",
      ),
    ).toBeInTheDocument();
  });

  it("tells an editor that never joined the room where the engram went", async () => {
    collabMock.mockReturnValue({
      ...soloCollabSession(),
      closed: true,
      closedReason: "moved",
      movedTo: {
        domain: "eng",
        path: "guides/alpha.md",
        permalink: "guides/alpha",
      },
    });
    serveEditor({
      "/domains/eng/engrams/guides/alpha": () =>
        detailResponse({ permalink: "guides/alpha", path: "guides/alpha.md" }),
    });
    renderApp("/d/eng/edit/alpha");
    expect(
      await screen.findByText("This engram was moved to guides/alpha.md."),
    ).toBeInTheDocument();
    await userEvent.click(
      screen.getByRole("button", { name: "Open it there" }),
    );
    await waitFor(() => {
      expect(
        apiMock.mock.calls.some(([path]) =>
          String(path).includes("/engrams/guides/alpha"),
        ),
      ).toBe(true);
    });
  });

  it("says the access ended when a join into somebody's draft ended", async () => {
    joinedSession({ closed: true, closedReason: "left" });
    serveEditor({
      "/domains/eng/manifest": () => ({ content: "# eng\n" }),
      "/domains/eng/tree": () => ({ folders: [], engrams: [] }),
      "/domains/eng/tags": () => ({ tags: [] }),
      "/domains/eng/engrams": () => ({ engrams: [], total: 0 }),
    });
    renderApp("/d/eng/edit/alpha");
    expect(
      await screen.findByText(
        "Your access to this draft ended. Your text is kept as a draft.",
      ),
    ).toBeInTheDocument();
  });

  it("a session that ended for another reason does not claim a deletion", async () => {
    joinedSession({ closed: true, closedReason: "internal" });
    serveEditor({
      "/domains/eng/manifest": () => ({ content: "# eng\n" }),
      "/domains/eng/tree": () => ({ folders: [], engrams: [] }),
      "/domains/eng/tags": () => ({ tags: [] }),
      "/domains/eng/engrams": () => ({ engrams: [], total: 0 }),
    });
    renderApp("/d/eng/edit/alpha");
    expect(
      await screen.findByText(
        "The session ended; your text is kept as a draft",
      ),
    ).toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: "Open it there" }),
    ).not.toBeInTheDocument();
  });
});

describe("the engram editor's kept text notice", () => {
  const KEPT = CONTENT.replace("A rule.", "A rule the room kept.");

  function keptEntry(overrides: Record<string, unknown> = {}) {
    return {
      id: "k1",
      draft: false,
      kind: "engram",
      path: "alpha.md",
      kept_at: "2026-10-15T08:00:00Z",
      bytes: KEPT.length,
      sender: null,
      ...overrides,
    };
  }

  /** Serve the editor with `entries` kept, and record every drop. */
  function serveKept(
    entries: unknown[],
    routes: Record<string, (path: string, init?: RequestInit) => unknown> = {},
    text = KEPT,
  ) {
    let listed = entries;
    const dropped: string[] = [];
    serveEditor({
      "/domains/eng/engrams/alpha": (_path, init) =>
        init?.method === "PUT"
          ? stored(init, { checksum: "after99" })
          : detailResponse(),
      "/domains/eng/kept": () => ({ domain: "eng", kept: listed }),
      "/domains/eng/kept/k1": (_path, init) => {
        if (init?.method === "DELETE") {
          dropped.push("k1");
          listed = [];
          return undefined;
        }
        return { domain: "eng", ...keptEntry(), text };
      },
      ...routes,
    });
    return dropped;
  }

  async function replace(): Promise<HTMLElement> {
    const notice = await screen.findByRole("note", { name: "Kept text" });
    await userEvent.click(
      within(notice).getByRole("button", { name: "Replace with it" }),
    );
    return notice;
  }

  it("says a kept text is there", async () => {
    serveKept([keptEntry()]);
    renderApp("/d/eng/edit/alpha");
    await openBuffer();
    const notice = await screen.findByRole("note", { name: "Kept text" });
    expect(notice).toHaveTextContent(
      "The server kept unsaved text for this page.",
    );
  });

  it("Replace with it is one undoable change, and the kept copy goes with the save that holds it", async () => {
    const dropped = serveKept([keptEntry()]);
    renderApp("/d/eng/edit/alpha");
    const editor = await openBuffer();
    const notice = await replace();
    const view = mountedView(editor);
    await waitFor(() => {
      expect(docText(view.state)).toBe(KEPT);
    });
    expect(
      await within(notice).findByText("Waiting for the save."),
    ).toBeVisible();
    expect(dropped).toEqual([]);
    await saveNow("button");
    await waitFor(() => {
      expect(dropped).toEqual(["k1"]);
    });
    await waitFor(() => {
      expect(
        screen.queryByRole("note", { name: "Kept text" }),
      ).not.toBeInTheDocument();
    });
    act(() => {
      undo(view);
    });
    expect(docText(view.state)).toBe(CONTENT);
  });

  it("lets the kept copy go with the first save after the replace, even when the text was edited before it", async () => {
    const dropped = serveKept([keptEntry()]);
    renderApp("/d/eng/edit/alpha");
    const editor = await openBuffer();
    await replace();
    await waitFor(() => {
      expect(docText(mountedView(editor).state)).toBe(KEPT);
    });
    // The person works on top of it before saving.
    typeAtEnd(editor, "and more on top\n");
    await saveNow("button");
    await waitFor(() => {
      expect(dropped).toEqual(["k1"]);
    });
  });

  it("keeps the kept copy when a save that was already under way lands after the replace", async () => {
    let land: () => void = () => undefined;
    let first = true;
    const dropped = serveKept([keptEntry()], {
      "/domains/eng/engrams/alpha": async (_path, init) => {
        if (init?.method !== "PUT") {
          return detailResponse();
        }
        if (first) {
          first = false;
          await new Promise<void>((resolve) => {
            land = resolve;
          });
        }
        return stored(init, { checksum: `c${String(Date.now())}` });
      },
    });
    renderApp("/d/eng/edit/alpha");
    const editor = await openBuffer();
    typeAtEnd(editor, "typed before\n");
    await saveNow("button");
    // That save is on its way when the kept text goes in.
    await replace();
    await waitFor(() => {
      expect(docText(mountedView(editor).state)).toBe(KEPT);
    });
    act(() => {
      land();
    });
    await settled();
    expect(dropped).toEqual([]);
    expect(screen.getByText("Waiting for the save.")).toBeVisible();
    // The next save began after the replace, and lets it go.
    await saveNow("button");
    await waitFor(() => {
      expect(dropped).toEqual(["k1"]);
    });
  });

  it("keeps a one-line text's undo and the file's CRLF endings", async () => {
    const crlf = CONTENT.replace(/\n/g, "\r\n");
    serveKept(
      [keptEntry()],
      {
        "/domains/eng/engrams/alpha": (_path, init) =>
          init?.method === "PUT"
            ? stored(init, { checksum: "after99" })
            : detailResponse({ content: crlf }),
      },
      "just one line",
    );
    renderApp("/d/eng/edit/alpha");
    const editor = await openBuffer();
    await replace();
    const view = mountedView(editor);
    await waitFor(() => {
      expect(docText(view.state)).toBe("just one line");
    });
    // Still the file's own endings: no rebuild swapped the separator.
    expect(view.state.lineBreak).toBe("\r\n");
    act(() => {
      undo(view);
    });
    expect(docText(view.state)).toBe(crlf);
  });

  it("in a room, replaces the shared text and never drops the kept copy on its own", async () => {
    const dropped = serveKept([keptEntry()]);
    const room = liveRoom();
    renderApp("/d/eng/edit/alpha");
    await openBuffer();
    const notice = await replace();
    await waitFor(() => {
      expect(room.ytext.toJSON()).toBe(KEPT);
    });
    expect(
      await within(notice).findByText(
        "Your text is back in the editor. Drop the kept copy once it is saved.",
      ),
    ).toBeVisible();
    // The room saves on its own; the note claims nothing and drops nothing.
    room.set({ saveState: "pending" });
    room.set({ saveState: "ok" });
    await settled();
    expect(dropped).toEqual([]);
    expect(screen.queryByText("Waiting for the save.")).toBeNull();
  });

  it("in a room, Drop after the replace drops the kept copy", async () => {
    const dropped = serveKept([keptEntry()]);
    liveRoom();
    renderApp("/d/eng/edit/alpha");
    await openBuffer();
    const notice = await replace();
    await within(notice).findByText(
      "Your text is back in the editor. Drop the kept copy once it is saved.",
    );
    await userEvent.click(
      within(notice).getByRole("button", { name: "Drop the kept text" }),
    );
    await userEvent.click(
      within(notice).getByRole("button", { name: "Drop it" }),
    );
    await waitFor(() => {
      expect(dropped).toEqual(["k1"]);
    });
  });

  it("offers no replace while the room is not live, or once it is closed", async () => {
    serveKept([keptEntry()]);
    const room = liveRoom();
    renderApp("/d/eng/edit/alpha");
    await openBuffer();
    const notice = await screen.findByRole("note", { name: "Kept text" });
    expect(
      within(notice).getByRole("button", { name: "Replace with it" }),
    ).toBeVisible();
    // The socket is open again but the room has not taken this tab back.
    room.set({ status: "connected", live: false });
    expect(
      within(notice).queryByRole("button", { name: "Replace with it" }),
    ).toBeNull();
    room.set({ live: true });
    expect(
      within(notice).getByRole("button", { name: "Replace with it" }),
    ).toBeVisible();
    room.set({ closed: true, closedReason: "deleted" });
    expect(
      within(notice).queryByRole("button", { name: "Replace with it" }),
    ).toBeNull();
  });

  it("changes and drops nothing when the room ends while the text is read", async () => {
    let answer: (value: unknown) => void = () => undefined;
    const dropped = serveKept([keptEntry()], {
      "/domains/eng/kept/k1": (_path, init) => {
        if (init?.method === "DELETE") {
          dropped.push("k1");
          return undefined;
        }
        return new Promise((resolve) => {
          answer = resolve;
        });
      },
    });
    const room = liveRoom();
    renderApp("/d/eng/edit/alpha");
    await openBuffer();
    const notice = await replace();
    room.set({ closed: true, closedReason: "deleted" });
    await act(async () => {
      answer({ domain: "eng", ...keptEntry(), text: KEPT });
      await Promise.resolve();
    });
    expect(await within(notice).findByRole("alert")).toHaveTextContent(
      "The editor cannot take the text now. Nothing changed.",
    );
    expect(room.ytext.toJSON()).toBe(CONTENT);
    expect(dropped).toEqual([]);
    expect(screen.getByRole("note", { name: "Kept text" })).toBeVisible();
  });

  it("Drop asks first, drops, and gives the focus to the text", async () => {
    const dropped = serveKept([keptEntry()]);
    renderApp("/d/eng/edit/alpha");
    const editor = await openBuffer();
    const notice = await screen.findByRole("note", { name: "Kept text" });
    await userEvent.click(
      within(notice).getByRole("button", { name: "Drop the kept text" }),
    );
    expect(dropped).toEqual([]);
    await userEvent.click(
      within(notice).getByRole("button", { name: "Drop it" }),
    );
    await waitFor(() => {
      expect(dropped).toEqual(["k1"]);
    });
    await waitFor(() => {
      expect(mountedView(editor).hasFocus).toBe(true);
    });
    expect(docText(mountedView(editor).state)).toBe(CONTENT);
  });

  it("offers the reader's own draft text in a domain that reviews changes, even before a draft exists", async () => {
    serveKept([keptEntry({ id: "k0" }), keptEntry({ draft: true })], {
      "/domains": () => {
        const listing = domainsResponse();
        return {
          ...listing,
          domains: listing.domains.map((entry) => ({
            ...entry,
            review: "overlay",
          })),
        };
      },
    });
    renderApp("/d/eng/edit/alpha");
    await openBuffer();
    const notice = await screen.findByRole("note", { name: "Kept text" });
    expect(notice).toHaveTextContent(
      "The server kept unsaved text from your draft.",
    );
  });

  it("is not there for another engram, a comment or a draft text", async () => {
    serveKept([
      keptEntry({ path: "beta.md" }),
      keptEntry({ id: "k2", kind: "comment" }),
      keptEntry({ id: "k3", draft: true }),
    ]);
    renderApp("/d/eng/edit/alpha");
    await openBuffer();
    await waitFor(() => {
      expect(
        apiMock.mock.calls.some(([path]) => path === "/domains/eng/kept"),
      ).toBe(true);
    });
    expect(
      screen.queryByRole("note", { name: "Kept text" }),
    ).not.toBeInTheDocument();
  });

  it("is not there, and says nothing, without a right to kept texts", async () => {
    serveEditor({
      "/domains/eng/kept": () => {
        throw new ApiProblem(403, "forbidden", "kept texts need write access");
      },
    });
    renderApp("/d/eng/edit/alpha");
    await openBuffer();
    await waitFor(() => {
      expect(
        apiMock.mock.calls.some(([path]) => path === "/domains/eng/kept"),
      ).toBe(true);
    });
    expect(
      screen.queryByRole("note", { name: "Kept text" }),
    ).not.toBeInTheDocument();
    expect(
      screen.queryByText("kept texts need write access"),
    ).not.toBeInTheDocument();
  });
});

describe("the engram editor asking a room that is not live yet", () => {
  /** A room whose `live` the test turns on; `flush` answers like the hook. */
  function waitingRoom() {
    const flush = vi.fn(() => current.live);
    const first = joinedSession({ live: false, saveState: "pending", flush });
    let current: CollabSession = first.session;
    const listeners = new Set<() => void>();
    collabMock.mockImplementation(() =>
      useSyncExternalStore(
        (listener) => {
          listeners.add(listener);
          return () => listeners.delete(listener);
        },
        () => current,
      ),
    );
    return {
      flush,
      set: (next: Partial<CollabSession>) => {
        act(() => {
          current = { ...current, ...next };
          for (const listener of listeners) {
            listener();
          }
        });
      },
    };
  }

  it("asks again for a save pressed while not live, once it is", async () => {
    const room = waitingRoom();
    serveEditor();
    renderApp("/d/eng/edit/alpha");
    await openBuffer();
    screen.getByLabelText("Engram source").focus();
    await userEvent.keyboard("{Control>}s{/Control}");
    expect(room.flush).toHaveBeenCalledTimes(1);
    expect(room.flush).toHaveLastReturnedWith(false);
    room.set({ live: true });
    await waitFor(() => {
      expect(room.flush).toHaveBeenCalledTimes(2);
    });
    expect(room.flush).toHaveLastReturnedWith(true);
    // Asked once, not on every later render.
    room.set({ saveState: "ok" });
    await settled();
    expect(room.flush).toHaveBeenCalledTimes(2);
  });

  it("Done asks again once live, and leaves when the save lands without keeping a draft", async () => {
    const room = waitingRoom();
    serveEditor();
    renderApp("/d/eng/edit/alpha");
    await openBuffer();
    await userEvent.click(screen.getByRole("link", { name: "Done" }));
    expect(await screen.findByText("Saving before you leave.")).toBeVisible();
    expect(room.flush).toHaveLastReturnedWith(false);
    room.set({ live: true, status: "connected" });
    await waitFor(() => {
      expect(room.flush).toHaveLastReturnedWith(true);
    });
    room.set({ saveState: "ok" });
    expect(
      await screen.findByRole("heading", { name: "Alpha", level: 1 }),
    ).toBeInTheDocument();
    expect(readDraft("ada", "eng", "alpha")).toBeNull();
  });
});

describe("editing an engram that cannot be read", () => {
  it("says the engram is not found, with the way back the page has", async () => {
    serveEditor({
      "/domains/eng/engrams/alpha": () => {
        throw new ApiProblem(404, "not found", "no engram 'alpha' in 'eng'");
      },
    });
    renderApp("/d/eng/edit/alpha");
    expect(
      await screen.findByRole("heading", { name: "Engram not found" }),
    ).toBeVisible();
    expect(
      screen.getByRole("link", { name: "See what eng does hold" }),
    ).toHaveAttribute("href", "/d/eng/engrams");
    expect(within(screen.getByRole("main")).queryByRole("alert")).toBeNull();
    expect(within(screen.getByRole("main")).queryByText(/HTTP 404/)).toBeNull();
  });

  it("still shows any other failure as an error", async () => {
    serveEditor({
      "/domains/eng/engrams/alpha": () => {
        throw new ApiProblem(403, "forbidden", "this engram is shut");
      },
    });
    renderApp("/d/eng/edit/alpha");
    const main = await screen.findByRole("main");
    expect(await within(main).findByRole("alert")).toHaveTextContent(
      "this engram is shut",
    );
    expect(within(main).getByText(/HTTP 403/)).toBeVisible();
    expect(screen.queryByText("Engram not found")).toBeNull();
  });

  it("does not call the engram missing after a 404 that is not the server's own", async () => {
    serveEditor({
      "/domains/eng/engrams/alpha": () => {
        throw new ApiProblem(
          404,
          "Not Found",
          "the proxy knows no such path",
          {},
          false,
        );
      },
    });
    renderApp("/d/eng/edit/alpha");
    const main = await screen.findByRole("main");
    expect(await within(main).findByRole("alert")).toHaveTextContent(
      "the proxy knows no such path",
    );
    expect(screen.queryByText("Engram not found")).toBeNull();
  });
});
