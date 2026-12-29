/**
 * Where a share-link lands.
 *
 * The two states a grant has, at both layout widths: read-only with the
 * server's own reason beside it, and joined, where the buffer takes typing and
 * a save says whose draft it landed in. Read-only is not drawn as a failure -
 * somebody who was invited to look is owed the page and the sentence, not an
 * error.
 */

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { BrowserRouter, Link, MemoryRouter, Route, Routes } from "react-router";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { ApiProblem, api } from "../api/client";
import { JOIN_KEY_STORAGE, rememberJoin } from "../api/draftLinks";
import { leaveThrough } from "../backGates";
import { LayoutWidthContext } from "../layoutWidth";
import GrantedDraft from "./GrantedDraft";

vi.mock("../api/client", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../api/client")>();
  return { ...actual, api: vi.fn() };
});

// The page asks who is here to keep the join under that name, no more.
vi.mock("../auth/AuthContext", () => ({
  useAuth: () => ({ user: { name: "bob" } }),
}));

const apiMock = vi.mocked(api);

const DRAFT = {
  domain: "team",
  path: "plan.md",
  owner: "alice",
  permalink: "plan",
  editable: true,
  reason: null,
  content: "---\ntitle: Plan\n---\n\nWhat alice is drafting.\n",
  checksum: "abc",
  join_key: null,
  joined: null,
};

function draw(fullWidth: boolean) {
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  return render(
    <QueryClientProvider client={client}>
      <LayoutWidthContext
        value={{ fullWidth, toggleFullWidth: () => undefined }}
      >
        <MemoryRouter initialEntries={["/draft/dl_token"]}>
          <Routes>
            <Route path="/draft/:token" element={<GrantedDraft />} />
          </Routes>
        </MemoryRouter>
      </LayoutWidthContext>
    </QueryClientProvider>,
  );
}

beforeEach(() => {
  apiMock.mockReset();
  sessionStorage.clear();
});

describe.each([
  { width: "the reading measure", fullWidth: false },
  { width: "full width", fullWidth: true },
])("a granted draft at $width", ({ fullWidth }) => {
  it("opens read-only with the server's reason, and offers no way in", async () => {
    apiMock.mockResolvedValue({
      ...DRAFT,
      editable: false,
      reason: "your access on this domain is viewer",
    });
    draw(fullWidth);
    const buffer = await screen.findByLabelText("alice's draft of plan.md");
    expect(buffer).toHaveAttribute("readonly");
    expect(screen.getByRole("status")).toHaveTextContent(
      "your access on this domain is viewer",
    );
    expect(
      screen.queryByRole("button", { name: "Join this draft" }),
    ).not.toBeInTheDocument();
  });

  it("joins, types and is told whose draft the save landed in", async () => {
    apiMock.mockImplementation((path: string) => {
      if (path === "/draft-links/accept")
        return Promise.resolve(DRAFT as never);
      if (path === "/draft-links/join")
        return Promise.resolve({ ...DRAFT, join_key: "key1" } as never);
      return Promise.resolve({
        ...DRAFT,
        checksum: "def",
        joined: "landed in alice's draft",
      } as never);
    });
    const user = userEvent.setup();
    draw(fullWidth);
    await user.click(
      await screen.findByRole("button", { name: "Join this draft" }),
    );
    const buffer = await screen.findByLabelText("alice's draft of plan.md");
    await waitFor(() => {
      expect(buffer).not.toHaveAttribute("readonly");
    });
    expect(sessionStorage.getItem(JOIN_KEY_STORAGE)).toContain("key1");
    await user.type(buffer, "!");
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(
      await screen.findByText("landed in alice's draft"),
    ).toBeInTheDocument();
  });

  it("prints the server's words when the link opens nothing", async () => {
    apiMock.mockRejectedValue(
      new (await import("../api/client")).ApiProblem(
        404,
        "not found",
        "this draft link opens nothing",
      ),
    );
    draw(fullWidth);
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "this draft link opens nothing",
    );
  });

  it("stays read-only when this window is inside a DIFFERENT draft", async () => {
    sessionStorage.setItem(
      JOIN_KEY_STORAGE,
      JSON.stringify({
        key: "keyA",
        domain: "team",
        path: "somewhere-else.md",
        owner: "carol",
        permalink: "somewhere-else",
      }),
    );
    apiMock.mockResolvedValue(DRAFT);
    draw(fullWidth);
    // Awaited, so the assertion is made against the draft on screen rather
    // than against the moment before it arrived, when there is no Save button
    // for any reason at all.
    await screen.findByLabelText("alice's draft of plan.md");
    // A join to another page is not a join to this one: a Save here would aim
    // at the join actually held and write the wrong draft.
    expect(
      screen.queryByRole("button", { name: "Save" }),
    ).not.toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: "Join this draft" }),
    ).toBeVisible();
  });

  it("stays read-only for another domain's page at the same path", async () => {
    // The same path in a different domain is a different draft, and a window
    // joined to that one saving this one would write the wrong page.
    sessionStorage.setItem(
      JOIN_KEY_STORAGE,
      JSON.stringify({
        key: "keyA",
        domain: "other",
        path: "plan.md",
        owner: "carol",
        permalink: "plan",
      }),
    );
    apiMock.mockResolvedValue(DRAFT);
    draw(fullWidth);
    await screen.findByLabelText("alice's draft of plan.md");
    expect(
      screen.queryByRole("button", { name: "Save" }),
    ).not.toBeInTheDocument();
  });

  it("goes read-only again when the join ends somewhere else", async () => {
    apiMock.mockImplementation((path: string) => {
      if (path === "/draft-links/accept")
        return Promise.resolve(DRAFT as never);
      return Promise.resolve({ ...DRAFT, join_key: "key1" } as never);
    });
    const user = userEvent.setup();
    draw(fullWidth);
    await user.click(
      await screen.findByRole("button", { name: "Join this draft" }),
    );
    expect(await screen.findByRole("button", { name: "Save" })).toBeVisible();
    // What Leave in the frame's bar does: forget the join and say so.
    act(() => {
      rememberJoin(null);
    });
    await waitFor(() => {
      expect(
        screen.queryByRole("button", { name: "Save" }),
      ).not.toBeInTheDocument();
    });
    expect(screen.getByLabelText("alice's draft of plan.md")).toHaveAttribute(
      "readonly",
    );
  });
});

/**
 * The joined page beside a link that leaves it, which is what a domain in the
 * sidebar is.
 */
function page() {
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  return (
    <QueryClientProvider client={client}>
      <Link to="/elsewhere">Elsewhere</Link>
      <Link to="/third">Third</Link>
      <main>
        <Routes>
          <Route path="/draft/:token" element={<GrantedDraft />} />
          <Route path="/third" element={<p>The third page</p>} />
          <Route path="*" element={<p>Another page</p>} />
        </Routes>
      </main>
    </QueryClientProvider>
  );
}

describe("what the page says about saving", () => {
  const LABEL = "alice's draft of plan.md";

  /** What each save sends, and how it is answered. */
  let sent: { content: string; checksum: string }[] = [];
  let answer: (count: number) => Promise<never>;
  const saved = (count: number) =>
    Promise.resolve({
      ...DRAFT,
      checksum: `c${String(count)}`,
      joined: "landed in alice's draft",
    } as never);

  beforeEach(() => {
    sent = [];
    answer = saved;
    apiMock.mockImplementation((path: string, init?: RequestInit) => {
      if (path === "/draft-links/accept")
        return Promise.resolve(DRAFT as never);
      if (path === "/draft-links/join")
        return Promise.resolve({ ...DRAFT, join_key: "key1" } as never);
      const headers = init?.headers as Record<string, string>;
      const body = JSON.parse(init?.body as string) as { content: string };
      sent.push({
        content: body.content,
        checksum: headers["If-Match"] ?? "",
      });
      return answer(sent.length);
    });
  });

  async function joinedPage() {
    const user = userEvent.setup();
    render(
      <MemoryRouter initialEntries={["/draft/dl_token"]}>
        {page()}
      </MemoryRouter>,
    );
    await user.click(
      await screen.findByRole("button", { name: "Join this draft" }),
    );
    const buffer = await screen.findByLabelText(LABEL);
    await waitFor(() => {
      expect(buffer).not.toHaveAttribute("readonly");
    });
    return { user, buffer };
  }

  const state = () =>
    document
      .querySelector("[data-save-state]")
      ?.getAttribute("data-save-state");
  const save = () => screen.getByRole("button", { name: "Save" });
  const dialog = () => screen.queryByRole("dialog");

  /** A save that waits until the test lets it go. */
  function held() {
    let release: () => void = () => undefined;
    let refuse: () => void = () => undefined;
    const gate = new Promise<void>((resolve, reject) => {
      release = () => {
        resolve();
      };
      refuse = () => {
        reject(new ApiProblem(500, "internal", "the save failed"));
      };
    });
    answer = (count) =>
      count === 1 ? gate.then(() => saved(1)) : saved(count);
    return {
      release: () => {
        act(release);
      },
      refuse: () => {
        act(refuse);
      },
    };
  }

  function unload(): boolean {
    const event = new Event("beforeunload", { cancelable: true });
    window.dispatchEvent(event);
    return event.defaultPrevented;
  }

  it("gives the focus to the text after a join", async () => {
    const { buffer } = await joinedPage();
    expect(buffer).toHaveFocus();
  });

  it("leaves the focus where the person moved it during a join", async () => {
    let join: () => void = () => undefined;
    const base = apiMock.getMockImplementation();
    apiMock.mockImplementation(async (path: string, init?: RequestInit) => {
      if (path.endsWith("/join")) {
        await new Promise<void>((resolve) => {
          join = resolve;
        });
      }
      return await base?.(path, init);
    });
    const user = userEvent.setup();
    render(
      <MemoryRouter initialEntries={["/draft/dl_token"]}>
        <button type="button">Elsewhere</button>
        {page()}
      </MemoryRouter>,
    );
    await user.click(
      await screen.findByRole("button", { name: "Join this draft" }),
    );
    const elsewhere = screen.getByRole("button", { name: "Elsewhere" });
    elsewhere.focus();
    act(() => {
      join();
    });
    await waitFor(() => {
      expect(screen.getByLabelText(LABEL)).not.toHaveAttribute("readonly");
    });
    expect(elsewhere).toHaveFocus();
  });

  it("typing after a save says there are unsaved changes", async () => {
    const { user, buffer } = await joinedPage();
    await user.type(buffer, "!");
    expect(state()).toBe("unsaved");
    await user.click(save());
    expect(
      await screen.findByText("landed in alice's draft"),
    ).toBeInTheDocument();
    expect(state()).toBe("saved");
    await user.type(buffer, "?");
    expect(state()).toBe("unsaved");
    expect(screen.queryByText("landed in alice's draft")).toBeNull();
    await user.type(buffer, "{Backspace}");
    expect(state()).toBe("saved");
  });

  it("text typed while a save runs stays unsaved", async () => {
    const request = held();
    const { user, buffer } = await joinedPage();
    await user.type(buffer, "!");
    await user.click(save());
    expect(state()).toBe("saving");
    await user.type(buffer, " more");
    request.release();
    await waitFor(() => {
      expect(state()).toBe("unsaved");
    });
    expect(buffer).toHaveValue(`${DRAFT.content}! more`);
    expect(screen.queryByText("landed in alice's draft")).toBeNull();
  });

  it("leaving with unsaved text asks first, and staying keeps it", async () => {
    const { user, buffer } = await joinedPage();
    await user.type(buffer, "!");
    await user.click(screen.getByRole("link", { name: "Elsewhere" }));
    await user.click(screen.getByRole("button", { name: "Keep editing" }));
    expect(dialog()).toBeNull();
    expect(screen.getByLabelText(LABEL)).toHaveValue(`${DRAFT.content}!`);
    await user.click(screen.getByRole("link", { name: "Elsewhere" }));
    await user.click(screen.getByRole("button", { name: "Discard changes" }));
    expect(screen.getByText("Another page")).toBeInTheDocument();
    expect(sent).toHaveLength(0);
  });

  it("staying gives the focus back to the text, with its caret", async () => {
    const { user, buffer } = await joinedPage();
    await user.type(buffer, "!");
    (buffer as HTMLTextAreaElement).setSelectionRange(4, 4);
    for (const stay of ["{Escape}", "{Enter}"]) {
      screen.getByRole("link", { name: "Elsewhere" }).focus();
      await user.keyboard("{Enter}");
      if (stay === "{Enter}") {
        screen.getByRole("button", { name: "Keep editing" }).focus();
      }
      await user.keyboard(stay);
      expect(dialog()).toBeNull();
      await waitFor(() => {
        expect(buffer).toHaveFocus();
      });
      expect((buffer as HTMLTextAreaElement).selectionStart).toBe(4);
    }
  });

  it("saves and leaves", async () => {
    const { user, buffer } = await joinedPage();
    await user.type(buffer, "!");
    await user.click(screen.getByRole("link", { name: "Elsewhere" }));
    await user.click(screen.getByRole("button", { name: "Save and leave" }));
    expect(await screen.findByText("Another page")).toBeInTheDocument();
    expect(sent.map((one) => one.content)).toEqual([`${DRAFT.content}!`]);
  });

  it("saves what was typed during a save before it leaves", async () => {
    const request = held();
    const { user, buffer } = await joinedPage();
    await user.type(buffer, "!");
    await user.click(save());
    await user.type(buffer, "?");
    await user.click(screen.getByRole("link", { name: "Elsewhere" }));
    await user.click(screen.getByRole("button", { name: "Save and leave" }));
    // One save at a time: the second waits for the first one's checksum.
    expect(sent).toHaveLength(1);
    request.release();
    expect(await screen.findByText("Another page")).toBeInTheDocument();
    expect(sent[1]).toEqual({
      content: `${DRAFT.content}!?`,
      checksum: '"c1"',
    });
  });

  it("asks while a save of typed-back text is still on its way", async () => {
    held();
    const { user, buffer } = await joinedPage();
    await user.type(buffer, "!");
    await user.click(save());
    await user.type(buffer, "{Backspace}");
    await user.click(screen.getByRole("link", { name: "Elsewhere" }));
    expect(dialog()).not.toBeNull();
    expect(unload()).toBe(true);
  });

  it("a second Enter on Save and leave does not reach the text", async () => {
    const request = held();
    const { user, buffer } = await joinedPage();
    await user.type(buffer, "!");
    await user.click(screen.getByRole("link", { name: "Elsewhere" }));
    screen.getByRole("button", { name: "Save and leave" }).focus();
    await user.keyboard("{Enter}");
    await waitFor(() => {
      expect(
        screen.getByRole("heading", { name: DRAFT.path, level: 1 }),
      ).toHaveFocus();
    });
    await user.keyboard("{Enter}");
    expect(buffer).toHaveValue(`${DRAFT.content}!`);
    // Refused, the person stays after all, with the text.
    request.refuse();
    await waitFor(() => {
      expect(buffer).toHaveFocus();
    });
  });

  it("leaves the focus where the person went while the save ran", async () => {
    const request = held();
    const { user, buffer } = await joinedPage();
    await user.type(buffer, "!");
    await user.click(screen.getByRole("link", { name: "Elsewhere" }));
    await user.click(screen.getByRole("button", { name: "Save and leave" }));
    const link = screen.getByRole("link", { name: "Elsewhere" });
    await waitFor(() => {
      expect(document.body).not.toHaveFocus();
    });
    link.focus();
    request.refuse();
    expect(await screen.findByRole("alert")).toBeVisible();
    expect(link).toHaveFocus();
  });

  it("stays when the save it was leaving on is refused", async () => {
    const request = held();
    const { user, buffer } = await joinedPage();
    await user.type(buffer, "!");
    await user.click(save());
    await user.type(buffer, "?");
    await user.click(screen.getByRole("link", { name: "Elsewhere" }));
    await user.click(screen.getByRole("button", { name: "Save and leave" }));
    request.refuse();
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "the save failed",
    );
    expect(screen.getByLabelText(LABEL)).toHaveValue(`${DRAFT.content}!?`);
    expect(sent).toHaveLength(1);
    // A later save is not a way out of the page.
    await user.click(save());
    await waitFor(() => {
      expect(state()).toBe("saved");
    });
    expect(screen.queryByText("Another page")).toBeNull();
  });

  it("a refused save is announced, keeps the text and still asks", async () => {
    answer = () =>
      Promise.reject(new ApiProblem(500, "internal", "the save failed"));
    const { user, buffer } = await joinedPage();
    await user.type(buffer, "!");
    await user.click(save());
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "the save failed",
    );
    expect(buffer).toHaveValue(`${DRAFT.content}!`);
    expect(state()).toBe("unsaved");
    await user.click(screen.getByRole("link", { name: "Elsewhere" }));
    expect(dialog()).not.toBeNull();
  });

  const elsewhere = () => screen.getByRole("link", { name: "Elsewhere" });

  /** Save "!" and hold the answer. */
  async function saving() {
    const request = held();
    const { user, buffer } = await joinedPage();
    await user.type(buffer, "!");
    await user.click(save());
    return { request, user, buffer };
  }

  it("a link pressed while the save runs leaves when it lands", async () => {
    const { request, user } = await saving();
    await user.click(elsewhere());
    expect(dialog()).toBeNull();
    expect(state()).toBe("saving");
    request.release();
    expect(await screen.findByText("Another page")).toBeInTheDocument();
    expect(dialog()).toBeNull();
    expect(sent).toHaveLength(1);
  });

  it("asks when the save a link waits for is refused", async () => {
    const { request, user, buffer } = await saving();
    await user.click(elsewhere());
    expect(dialog()).toBeNull();
    request.refuse();
    expect(await screen.findByRole("dialog")).toHaveTextContent(
      "Your changes are not saved yet.",
    );
    expect(buffer).toHaveValue(`${DRAFT.content}!`);
  });

  it("typing while a link waits for the save stays", async () => {
    const { request, user, buffer } = await saving();
    await user.click(elsewhere());
    await user.type(buffer, "?");
    request.release();
    await waitFor(() => {
      expect(state()).toBe("unsaved");
    });
    expect(dialog()).toBeNull();
    expect(screen.queryByText("Another page")).toBeNull();
  });

  it("says that newer text alone is thrown away while a save runs", async () => {
    const { request, user, buffer } = await saving();
    await user.type(buffer, "?");
    await user.click(elsewhere());
    expect(screen.getByRole("dialog")).toHaveTextContent(
      "A save is running and will still be written.",
    );
    expect(screen.getByRole("dialog")).toHaveTextContent(
      "Discard changes throws away only what you typed after it.",
    );
    // The save landing leaves the newer text unsaved, so the question stays.
    request.release();
    await waitFor(() => {
      expect(screen.getByRole("dialog")).toHaveTextContent(
        "Your changes are not saved yet.",
      );
    });
    expect(sent).toHaveLength(1);
  });

  it("a second link replaces the one a save and leave was waiting for", async () => {
    const request = held();
    const { user, buffer } = await joinedPage();
    await user.type(buffer, "!");
    await user.click(elsewhere());
    await user.click(screen.getByRole("button", { name: "Save and leave" }));
    await user.click(screen.getByRole("link", { name: "Third" }));
    expect(dialog()).toBeNull();
    request.release();
    expect(await screen.findByText("The third page")).toBeInTheDocument();
  });

  it("says how to go on after a save the draft moved past", async () => {
    answer = () =>
      Promise.reject(new ApiProblem(412, "conflict", "the draft moved on"));
    const { user, buffer } = await joinedPage();
    await user.type(buffer, "!");
    await user.click(save());
    expect(
      await screen.findByText(
        "The draft changed since you opened it. Copy your text, then open the link again.",
      ),
    ).toBeInTheDocument();
  });

  const WAITING = "Leaving when the save is done.";
  const waitingLine = () => screen.queryByText(WAITING);

  it("says that a link pressed during a save is waiting for it", async () => {
    const { user, buffer } = await saving();
    expect(waitingLine()).toBeNull();
    await user.click(elsewhere());
    expect(waitingLine()).toHaveAttribute("aria-live", "polite");
    await user.type(buffer, "?");
    expect(waitingLine()).toBeNull();
  });

  it("says that a log out is waiting for the save", async () => {
    const { request } = await saving();
    let went = false;
    act(() => {
      leaveThrough(() => {
        went = true;
      });
    });
    expect(waitingLine()).not.toBeNull();
    request.release();
    await waitFor(() => {
      expect(went).toBe(true);
    });
    expect(waitingLine()).toBeNull();
  });

  it("says that it is waiting after save and leave", async () => {
    held();
    const { user, buffer } = await joinedPage();
    await user.type(buffer, "!");
    await user.click(elsewhere());
    await user.click(screen.getByRole("button", { name: "Save and leave" }));
    expect(dialog()).toBeNull();
    expect(waitingLine()).not.toBeNull();
  });

  describe("a save that is not answered", () => {
    const WAIT = 10_000;

    beforeEach(() => {
      vi.useFakeTimers({ shouldAdvanceTime: true });
    });
    afterEach(() => {
      vi.useRealTimers();
    });

    function pass(milliseconds: number) {
      act(() => {
        vi.advanceTimersByTime(milliseconds);
      });
    }

    it("asks after all, and offers to stay or to leave", async () => {
      const { user } = await saving();
      await user.click(elsewhere());
      pass(WAIT - 1000);
      expect(dialog()).toBeNull();
      pass(1000);
      expect(dialog()).toHaveTextContent(
        "The save has not been answered yet. Leaving now may or may not lose your text.",
      );
      expect(
        screen.queryByRole("button", { name: "Save and leave" }),
      ).toBeNull();
      await user.click(screen.getByRole("button", { name: "Keep editing" }));
      expect(dialog()).toBeNull();
      expect(waitingLine()).toBeNull();
      pass(WAIT);
      expect(dialog()).toBeNull();
    });

    it("leaves on a yes", async () => {
      const { user } = await saving();
      await user.click(elsewhere());
      pass(WAIT);
      await user.click(screen.getByRole("button", { name: "Leave now" }));
      expect(screen.getByText("Another page")).toBeInTheDocument();
    });

    it("goes where the person wanted when it lands under the question", async () => {
      const { request, user } = await saving();
      await user.click(elsewhere());
      pass(WAIT);
      expect(dialog()).not.toBeNull();
      request.release();
      expect(await screen.findByText("Another page")).toBeInTheDocument();
      expect(dialog()).toBeNull();
    });

    it("says that newer text is lost when leaving now", async () => {
      held();
      const { user, buffer } = await joinedPage();
      await user.type(buffer, "!");
      await user.click(save());
      await user.type(buffer, "?");
      await user.click(elsewhere());
      await user.click(screen.getByRole("button", { name: "Save and leave" }));
      pass(WAIT);
      expect(dialog()).toHaveTextContent(
        "The save has not been answered yet. Leaving now loses what you typed after it, and may or may not lose the rest.",
      );
    });

    /** The question's buttons, by the element and by what they say. */
    const buttons = () =>
      within(screen.getByRole("dialog")).getAllByRole("button");

    async function refusedUnderTheQuestion(request: { refuse: () => void }) {
      pass(WAIT);
      const before = buttons();
      const names = before.map((one) => one.textContent);
      expect(names).toEqual(["Keep editing", "Leave now"]);
      expect(before[0]).toHaveFocus();
      request.refuse();
      await waitFor(() => {
        expect(dialog()).toHaveTextContent(
          "The save was refused, so your text is not saved. Leaving now loses it.",
        );
      });
      // Every sentence of the question holds its place, so the tallest one
      // decides the height at every width.
      expect(dialog()?.querySelectorAll("[data-words]")).toHaveLength(3);
      // Nothing moves under a click or an Enter that is on its way.
      expect(buttons()).toEqual(before);
      expect(buttons().map((one) => one.textContent)).toEqual(names);
      expect(before[0]).toHaveFocus();
    }

    it("a save refused under the question changes only its words, for a link", async () => {
      const { request, user, buffer } = await saving();
      await user.click(elsewhere());
      await refusedUnderTheQuestion(request);
      await user.keyboard("{Enter}");
      expect(dialog()).toBeNull();
      expect(buffer).toHaveValue(`${DRAFT.content}!`);
      await waitFor(() => {
        expect(buffer).toHaveFocus();
      });
      expect(screen.getByRole("alert")).toHaveTextContent("the save failed");
      // Asked again, it is the usual question.
      await user.click(elsewhere());
      expect(dialog()).toHaveTextContent("Your changes are not saved yet.");
      expect(
        screen.getByRole("button", { name: "Save and leave" }),
      ).toBeVisible();
    });

    it("a save refused under the question changes only its words, for save and leave", async () => {
      const request = held();
      const { user, buffer } = await joinedPage();
      await user.type(buffer, "!");
      await user.click(elsewhere());
      await user.click(screen.getByRole("button", { name: "Save and leave" }));
      await refusedUnderTheQuestion(request);
      await user.click(screen.getByRole("button", { name: "Keep editing" }));
      expect(buffer).toHaveValue(`${DRAFT.content}!`);
      // A later save is not a way out of the page.
      await user.click(save());
      await waitFor(() => {
        expect(state()).toBe("saved");
      });
      expect(screen.queryByText("Another page")).toBeNull();
    });

    it("leaves on a yes after the refusal", async () => {
      const { request, user } = await saving();
      await user.click(elsewhere());
      await refusedUnderTheQuestion(request);
      await user.click(screen.getByRole("button", { name: "Leave now" }));
      expect(screen.getByText("Another page")).toBeInTheDocument();
    });

    it("leaves no timer behind when the page goes away", async () => {
      const set = vi.spyOn(window, "setTimeout");
      const cleared = vi.spyOn(window, "clearTimeout");
      held();
      const user = userEvent.setup();
      const drawn = render(
        <MemoryRouter initialEntries={["/draft/dl_token"]}>
          {page()}
        </MemoryRouter>,
      );
      await user.click(
        await screen.findByRole("button", { name: "Join this draft" }),
      );
      await screen.findByRole("button", { name: "Save" });
      await user.type(screen.getByLabelText(LABEL), "!");
      await user.click(save());
      await user.click(elsewhere());
      const timer = set.mock.results[
        set.mock.calls.findIndex((call) => call[1] === WAIT)
      ]?.value as number;
      expect(timer).toBeDefined();
      drawn.unmount();
      expect(cleared).toHaveBeenCalledWith(timer);
      set.mockRestore();
      cleared.mockRestore();
    });
  });

  it("leaving after a save asks nothing", async () => {
    const { user, buffer } = await joinedPage();
    await user.type(buffer, "!");
    await user.click(save());
    await screen.findByText("landed in alice's draft");
    expect(unload()).toBe(false);
    await user.click(screen.getByRole("link", { name: "Elsewhere" }));
    expect(dialog()).toBeNull();
    expect(screen.getByText("Another page")).toBeInTheDocument();
  });

  it("closing the tab with unsaved text is held back", async () => {
    const { user, buffer } = await joinedPage();
    expect(unload()).toBe(false);
    await user.type(buffer, "!");
    expect(unload()).toBe(true);
  });

  it("keeps unsaved text through the end of the join, and a new join", async () => {
    const { user, buffer } = await joinedPage();
    await user.type(buffer, "!");
    act(() => {
      rememberJoin(null);
    });
    expect(state()).toBe("unsaved");
    expect(unload()).toBe(true);
    await user.click(screen.getByRole("link", { name: "Elsewhere" }));
    // Nothing here can save it now, so the question does not offer to.
    expect(screen.queryByRole("button", { name: "Save and leave" })).toBeNull();
    await user.click(screen.getByRole("button", { name: "Keep editing" }));
    await user.click(screen.getByRole("button", { name: "Join this draft" }));
    await screen.findByRole("button", { name: "Save" });
    expect(screen.getByLabelText(LABEL)).toHaveValue(`${DRAFT.content}!`);
    expect(state()).toBe("unsaved");
  });

  it("asks before Back leaves", async () => {
    window.history.replaceState(null, "", "/elsewhere");
    const user = userEvent.setup();
    render(<BrowserRouter>{page()}</BrowserRouter>);
    act(() => {
      window.history.pushState({ idx: 1 }, "", "/draft/dl_token");
      window.dispatchEvent(
        new PopStateEvent("popstate", { state: { idx: 1 } }),
      );
    });
    await user.click(
      await screen.findByRole("button", { name: "Join this draft" }),
    );
    await screen.findByRole("button", { name: "Save" });
    await user.type(screen.getByLabelText(LABEL), "!");
    act(() => {
      window.history.back();
    });
    await user.click(
      await screen.findByRole("button", { name: "Keep editing" }),
    );
    expect(window.location.pathname).toBe("/draft/dl_token");
    expect(screen.getByLabelText(LABEL)).toHaveValue(`${DRAFT.content}!`);
    act(() => {
      window.history.back();
    });
    await user.click(
      await screen.findByRole("button", { name: "Discard changes" }),
    );
    expect(await screen.findByText("Another page")).toBeInTheDocument();
    expect(window.location.pathname).toBe("/elsewhere");
  });
});
