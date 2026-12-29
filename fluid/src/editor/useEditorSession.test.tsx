/**
 * The shared session shell, exercised on its own rather than through a
 * screen: the save carries the token the session holds, a landed save clears
 * the draft, and a stored draft that differs from the served text is offered
 * back. The screens' own tests cover what they add on top of this.
 */

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { ReactElement, ReactNode } from "react";
import { Component, useEffect, useState } from "react";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { api } from "../api/client";
import { LOGOUT_EVENT } from "../auth/keys";
import CmEditor from "./CmEditor";
import { clearDraft, readDraft, writeDraft } from "./drafts";
import { baseExtensions, lineSeparatorFor } from "./setup";
import { useEditorSession } from "./useEditorSession";

/** The hook runs queries (the validation gate), so every render needs a
 *  client; retries off so a failing stub settles in one pass. */
function renderHost(host: ReactElement) {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  return render(
    <QueryClientProvider client={queryClient}>{host}</QueryClientProvider>,
  );
}

vi.mock("../api/client", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../api/client")>();
  return { ...actual, api: vi.fn() };
});
const apiMock = vi.mocked(api);

const CONTENT = "---\ntitle: A\n---\n\nbody\n";

/** The session of the mounted host, for the exits a screen would press. */
const hooked: { session: ReturnType<typeof useEditorSession> | null } = {
  session: null,
};

function Host({
  save,
  initialChecksum = "c1",
  ...room
}: {
  save: (
    content: string,
    token: string,
  ) => Promise<{ content: string; checksum: string }>;
  initialChecksum?: string;
  transport?: "solo" | "collab";
  atRisk?: boolean;
}) {
  const session = useEditorSession({
    initialContent: CONTENT,
    initialChecksum,
    draftUser: "ada",
    draftDomain: "eng",
    draftSlot: "alpha",
    validateDomain: "eng",
    validatePath: "alpha.md",
    save,
    extensionsFor: (content) => [
      ...lineSeparatorFor(content),
      ...baseExtensions(false),
    ],
    ariaLabel: "Test source",
    ...room,
  });
  useEffect(() => {
    hooked.session = session;
  });
  return (
    <div>
      <CmEditor
        initialDoc={CONTENT}
        extensions={[...lineSeparatorFor(CONTENT), ...baseExtensions(false)]}
        ariaLabel="Test source"
        onReady={session.onReady}
        onDocChanged={session.setBuffer}
      />
      <button
        onClick={session.requestSave}
        disabled={session.saving || session.hardErrors > 0}
      >
        Save
      </button>
      {session.notice && <p role="status">{session.notice.text}</p>}
      {session.offeredDraft && (
        <button onClick={session.restoreDraft}>Restore draft</button>
      )}
      {/* Plain spans, not `<output>`: that element carries an implicit
          `status` role, which would make the notice above ambiguous. */}
      <span data-testid="dirty">{String(session.dirty)}</span>
      <span data-testid="checksum">{session.checksum}</span>
    </div>
  );
}

beforeEach(() => {
  localStorage.clear();
  apiMock.mockReset();
  // /validate answers clean by default.
  apiMock.mockResolvedValue({ findings: [], errors: 0, warnings: 0 });
});

describe("useEditorSession", () => {
  it("saves the buffer with the held token and adopts the receipt", async () => {
    const save = vi
      .fn()
      .mockResolvedValue({ content: CONTENT, checksum: "c2" });
    renderHost(<Host save={save} />);
    await userEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => {
      expect(save).toHaveBeenCalledWith(CONTENT, "c1");
    });
    await waitFor(() => {
      expect(screen.getByTestId("checksum")).toHaveTextContent("c2");
    });
    expect(screen.getByRole("status")).toHaveTextContent("Saved");
  });

  it("clears the draft on a successful save", async () => {
    writeDraft("ada", "eng", "alpha", {
      content: "older",
      baseChecksum: "c0",
      savedAt: "2026-08-09T00:00:00Z",
    });
    const save = vi
      .fn()
      .mockResolvedValue({ content: CONTENT, checksum: "c2" });
    renderHost(<Host save={save} />);
    await userEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => {
      expect(readDraft("ada", "eng", "alpha")).toBeNull();
    });
  });

  it("offers a stored draft that differs from the served content", () => {
    writeDraft("ada", "eng", "alpha", {
      content: "different text",
      baseChecksum: "c0",
      savedAt: "2026-08-09T00:00:00Z",
    });
    const save = vi.fn();
    renderHost(<Host save={save} />);
    expect(screen.getByRole("button", { name: "Restore draft" })).toBeVisible();
  });

  describe("the last words before the editor goes", () => {
    /** Types without a pause, so the draft's own second has not passed. */
    function type(text: string): void {
      const view = hooked.session?.viewRef.current;
      if (!view) throw new Error("no view");
      act(() => {
        view.dispatch({
          changes: { from: view.state.doc.length, insert: text },
        });
      });
    }
    const stored = () => readDraft("ada", "eng", "alpha");

    it("are kept as a draft when the page crashes", () => {
      vi.spyOn(console, "error").mockImplementation(() => {});
      const Fragile = () => {
        const [broken, setBroken] = useState(false);
        if (broken) throw new Error("a part of the page broke");
        return (
          <button
            onClick={() => {
              setBroken(true);
            }}
          >
            Break
          </button>
        );
      };
      class Boundary extends Component<{ children: ReactNode }> {
        state = { broken: false };
        static getDerivedStateFromError() {
          return { broken: true };
        }
        render() {
          return this.state.broken ? <p>stopped</p> : this.props.children;
        }
      }
      renderHost(
        <Boundary>
          <Host save={vi.fn()} />
          <Fragile />
        </Boundary>,
      );
      type("last words");
      expect(stored()).toBeNull();
      fireEvent.click(screen.getByRole("button", { name: "Break" }));
      expect(screen.getByText("stopped")).toBeInTheDocument();
      expect(stored()?.content).toBe(`${CONTENT}last words`);
      expect(stored()?.baseChecksum).toBe("c1");
      vi.restoreAllMocks();
    });

    it("are not written when nothing was typed or everything is saved", async () => {
      const first = renderHost(<Host save={vi.fn()} />);
      first.unmount();
      expect(stored()).toBeNull();

      const save = vi.fn((content: string) =>
        Promise.resolve({ content, checksum: "c2" }),
      );
      const second = renderHost(<Host save={save} />);
      type("saved words");
      await userEvent.click(screen.getByRole("button", { name: "Save" }));
      await screen.findByRole("status");
      second.unmount();
      expect(stored()).toBeNull();
    });

    it("leave no draft when the save that lands is what closes the editor", async () => {
      // The screen navigates inside the save, so the editor goes in the same
      // render that would tell it that the text is saved.
      const Screen = () => {
        const [open, setOpen] = useState(true);
        return open ? (
          <Host
            save={(content) => {
              setOpen(false);
              return Promise.resolve({ content, checksum: "c2" });
            }}
          />
        ) : (
          <p>left</p>
        );
      };
      renderHost(<Screen />);
      type("saved words");
      act(() => {
        hooked.session?.requestSave();
      });
      await screen.findByText("left");
      await waitFor(() => {
        expect(stored()).toBeNull();
      });
      await new Promise((resolve) => setTimeout(resolve, 20));
      expect(stored()).toBeNull();
    });

    it("are gone for good after a discard", () => {
      const { unmount } = renderHost(<Host save={vi.fn()} />);
      type("thrown away");
      act(() => {
        hooked.session?.abandon();
      });
      unmount();
      expect(stored()).toBeNull();
    });

    it("are not written on a log out", () => {
      const { unmount } = renderHost(<Host save={vi.fn()} />);
      type("not for the next person");
      window.dispatchEvent(new Event(LOGOUT_EVENT));
      unmount();
      expect(stored()).toBeNull();
    });

    it("are not written by the pause in typing after a log out either", () => {
      vi.useFakeTimers();
      try {
        renderHost(<Host save={vi.fn()} />);
        type("before");
        act(() => {
          vi.advanceTimersByTime(1500);
        });
        expect(stored()?.content).toBe(`${CONTENT}before`);
        type(" and after");
        window.dispatchEvent(new Event(LOGOUT_EVENT));
        act(() => {
          vi.advanceTimersByTime(1500);
        });
        // The draft from before the log out is the person's own and stays.
        expect(stored()?.content).toBe(`${CONTENT}before`);
      } finally {
        vi.useRealTimers();
      }
    });

    /** Takes the end of the text back to `CONTENT` plus `text`. */
    function backTo(text: string): void {
      const view = hooked.session?.viewRef.current;
      if (!view) throw new Error("no view");
      act(() => {
        view.dispatch({
          changes: {
            from: CONTENT.length,
            to: view.state.doc.length,
            insert: text,
          },
        });
      });
    }

    it("are kept when they go back to a text whose draft a save cleared", async () => {
      const save = vi.fn((content: string) =>
        Promise.resolve({ content, checksum: "c2" }),
      );
      const { unmount } = renderHost(<Host save={save} />);
      type("A");
      act(() => {
        hooked.session?.snapshotDraft();
      });
      for (const [times, more] of [
        [1, "B"],
        [2, ""],
      ] as const) {
        await userEvent.click(screen.getByRole("button", { name: "Save" }));
        await waitFor(() => {
          expect(hooked.session?.landedSave).toBe(times);
        });
        expect(stored()).toBeNull();
        type(more);
      }
      backTo("A");
      unmount();
      expect(stored()?.content).toBe(`${CONTENT}A`);
    });

    it("are kept when they go back to a text the room saved before", () => {
      const { unmount } = renderHost(
        <Host save={vi.fn()} transport="collab" atRisk />,
      );
      type("A");
      act(() => {
        hooked.session?.snapshotDraft();
      });
      act(() => {
        hooked.session?.noteSaved();
      });
      type("B");
      act(() => {
        hooked.session?.noteSaved();
      });
      backTo("A");
      unmount();
      expect(stored()?.content).toBe(`${CONTENT}A`);
    });

    it("are not written twice, so a draft that moved on stays moved", () => {
      const { unmount } = renderHost(<Host save={vi.fn()} />);
      type("carried along");
      act(() => {
        hooked.session?.snapshotDraft();
      });
      expect(stored()?.content).toBe(`${CONTENT}carried along`);
      clearDraft("ada", "eng", "alpha"); // as `moveDraft` does
      unmount();
      expect(stored()).toBeNull();
    });

    it("are kept in a room only when the room does not have them", () => {
      const held = renderHost(<Host save={vi.fn()} transport="collab" />);
      type("the room has it");
      held.unmount();
      expect(stored()).toBeNull();

      const cut = renderHost(<Host save={vi.fn()} transport="collab" atRisk />);
      type("only this tab has it");
      cut.unmount();
      expect(stored()?.content).toBe(`${CONTENT}only this tab has it`);
    });

    it("leave no draft in a room that said it saved them", () => {
      const { unmount } = renderHost(
        <Host save={vi.fn()} transport="collab" atRisk />,
      );
      type("saved by the room");
      act(() => {
        hooked.session?.noteSaved();
      });
      unmount();
      expect(stored()).toBeNull();
    });
  });
});
