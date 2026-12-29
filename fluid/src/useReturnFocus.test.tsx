/**
 * Where the focus goes when a dialog closes: to what opened it, to something
 * near when that is gone, and nowhere when an action took the person away.
 */

import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Dialog } from "radix-ui";
import type { ReactNode, RefObject } from "react";
import { useRef, useState } from "react";
import { describe, expect, it, onTestFinished, vi } from "vitest";

import { repeatEnter } from "./test/heldEnter";
import type { FocusTarget } from "./useReturnFocus";
import { useReturnFocus } from "./useReturnFocus";

function Asked({
  opener,
  otherwise,
  onClose,
}: {
  opener?: RefObject<FocusTarget | null> | undefined;
  otherwise?: RefObject<FocusTarget | null> | undefined;
  onClose: () => void;
}) {
  const { onCloseAutoFocus, skip } = useReturnFocus(opener, otherwise);
  return (
    <Dialog.Root open onOpenChange={onClose}>
      <Dialog.Portal>
        <Dialog.Content
          aria-describedby={undefined}
          onCloseAutoFocus={onCloseAutoFocus}
        >
          <Dialog.Title>Asked</Dialog.Title>
          <input autoFocus aria-label="Name" />
          <button
            type="button"
            onClick={() => {
              skip();
              onClose();
            }}
          >
            Go away
          </button>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}

function Page({
  named = false,
  text = false,
  gone = false,
  shut = false,
  after,
}: {
  /** Whether the dialog is told what opened it. */
  named?: boolean;
  /** Whether it is told about the text as well. */
  text?: boolean;
  /** Whether the opener goes away while the dialog is open. */
  gone?: boolean;
  /** Whether the opener is shut while the dialog closes. */
  shut?: boolean;
  /** What stands on the page once the dialog has closed. */
  after?: ReactNode;
}) {
  const [step, setStep] = useState<"before" | "open" | "closed">("before");
  const menu = useRef<HTMLButtonElement | null>(null);
  const field = useRef<HTMLTextAreaElement | null>(null);
  return (
    <>
      <main tabIndex={-1}>
        <h1>The page</h1>
        <button type="button" ref={menu}>
          Menu
        </button>
        <textarea ref={field} aria-label="Text" />
        {!(gone && step !== "before") && (
          <button
            type="button"
            disabled={shut && step === "closed"}
            onClick={() => {
              setStep("open");
            }}
          >
            Open
          </button>
        )}
        {step === "closed" && after}
      </main>
      {step === "open" && (
        <Asked
          opener={named ? menu : undefined}
          otherwise={text ? field : undefined}
          onClose={() => {
            setStep("closed");
          }}
        />
      )}
    </>
  );
}

/** Open the dialog with the keyboard. */
async function open(page: ReactNode) {
  const user = userEvent.setup();
  render(page);
  screen.getByRole("button", { name: "Open" }).focus();
  await user.keyboard("{Enter}");
  expect(screen.getByLabelText("Name")).toHaveFocus();
  return user;
}

const button = (name: string) => screen.getByRole("button", { name });

/** Let the timer pass in which Radix asks for the focus. */
function settled(): Promise<void> {
  return new Promise((resolve) => {
    setTimeout(resolve, 20);
  });
}

describe("useReturnFocus", () => {
  it("finds what opened the dialog by itself", async () => {
    const user = await open(<Page />);
    await user.keyboard("{Escape}");
    await waitFor(() => {
      expect(button("Open")).toHaveFocus();
    });
  });

  it("takes the opener it is given", async () => {
    const user = await open(<Page named />);
    await user.keyboard("{Escape}");
    await waitFor(() => {
      expect(button("Menu")).toHaveFocus();
    });
  });

  it("goes to the page's heading when the opener is gone", async () => {
    const user = await open(<Page gone />);
    await user.keyboard("{Escape}");
    await waitFor(() => {
      expect(screen.getByRole("heading", { name: "The page" })).toHaveFocus();
    });
  });

  it("goes to the other place first when it has one", async () => {
    const user = await open(<Page shut text />);
    await user.keyboard("{Escape}");
    await waitFor(() => {
      expect(screen.getByLabelText("Text")).toHaveFocus();
    });
  });

  it("takes the page itself only when nothing better is named", async () => {
    // Safari gives a clicked button no focus: the page around it has it. The
    // same after a page change, when the palette asks for the dialog.
    for (const text of [true, false]) {
      const { unmount } = render(<Page text={text} />);
      const main = screen.getByRole("main");
      main.focus();
      const focus = vi.spyOn(main, "focus");
      fireEvent.click(button("Open"));
      await userEvent.keyboard("{Escape}");
      await waitFor(() => {
        expect(text ? screen.getByLabelText("Text") : main).toHaveFocus();
      });
      if (!text) {
        expect(focus).toHaveBeenCalledWith({ preventScroll: true });
      }
      unmount();
    }
  });

  it("goes back to the section a person had gone to", async () => {
    render(<Page />);
    const section = document.createElement("h2");
    section.tabIndex = -1;
    screen.getByRole("main").append(section);
    section.focus();
    fireEvent.click(button("Open"));
    await userEvent.keyboard("{Escape}");
    await waitFor(() => {
      expect(section).toHaveFocus();
    });
  });

  it("does not move the page when it goes to the heading", async () => {
    const user = await open(<Page gone />);
    const heading = screen.getByText("The page");
    const focus = vi.spyOn(heading, "focus");
    await user.keyboard("{Escape}");
    await waitFor(() => {
      expect(heading).toHaveFocus();
    });
    expect(focus.mock.calls).toEqual([[{ preventScroll: true }]]);
  });

  it("does not go behind a dialog that is still open", async () => {
    const user = await open(<Page named />);
    const menu = screen.getByText("Menu");
    const still = document.createElement("div");
    menu.replaceWith(still);
    still.setAttribute("aria-hidden", "true");
    still.append(menu);
    await user.keyboard("{Escape}");
    await waitFor(() => {
      expect(button("Open")).toHaveFocus();
    });
  });

  it("skip leaves the focus alone", async () => {
    const user = await open(<Page />);
    await user.click(button("Go away"));
    await settled();
    expect(document.body).toHaveFocus();
  });

  it("leaves the focus where something new has taken it", async () => {
    const user = await open(
      <Page after={<input autoFocus aria-label="New" />} />,
    );
    await user.keyboard("{Escape}");
    await settled();
    expect(screen.getByLabelText("New")).toHaveFocus();
  });
});

describe("a key that answered a dialog", () => {
  /** What gets through to the page, as `Enter` or `Enter again`. */
  function heard() {
    const keys: string[] = [];
    const listen = (event: KeyboardEvent) => {
      keys.push(event.repeat ? `${event.key} again` : event.key);
    };
    document.addEventListener("keydown", listen);
    onTestFinished(() => {
      document.removeEventListener("keydown", listen);
    });
    return keys;
  }

  it("does nothing more while it is held", async () => {
    const user = await open(<Page named />);
    button("Go away").focus();
    const keys = heard();
    await user.keyboard("{Enter>}");
    expect(screen.queryByRole("dialog")).toBeNull();
    // Wherever the focus is: the repeats would write into the text.
    const text = screen.getByLabelText("Text");
    text.focus();
    expect([repeatEnter(), repeatEnter()]).toEqual([false, false]);
    expect(keys).toEqual(["Enter"]);

    // Let go, the key is a key again, and holding it is too.
    await user.keyboard("{/Enter}{Enter>}");
    expect(text).toHaveValue("\n");
    expect(repeatEnter()).toBe(true);
    expect(keys).toEqual(["Enter", "Enter", "Enter again"]);
  });

  it("does not hold back another key or a composition", async () => {
    const user = await open(<Page />);
    button("Go away").focus();
    await user.keyboard("{Enter>}");
    const keys = heard();
    fireEvent.keyDown(document.body, { key: "a", code: "KeyA", repeat: true });
    fireEvent.keyDown(document.body, {
      key: "Enter",
      code: "Enter",
      repeat: true,
      isComposing: true,
    });
    expect(keys).toEqual(["a again", "Enter again"]);
  });

  it("is a new press again when its release was not seen", async () => {
    const user = await open(<Page />);
    button("Go away").focus();
    await user.keyboard("{Enter>}");
    const keys = heard();
    const press = { key: "Enter", code: "Enter" };
    fireEvent.keyDown(document.body, press);
    fireEvent.keyDown(document.body, { ...press, repeat: true });
    expect(keys).toEqual(["Enter", "Enter again"]);
  });

  it("answers nothing when it was down before the dialog opened", async () => {
    const user = userEvent.setup();
    render(<Page />);
    button("Open").focus();
    await user.keyboard("{Enter>}");
    button("Go away").focus();
    const keys = heard();
    expect([repeatEnter(), repeatEnter()]).toEqual([false, false]);
    expect(keys).toEqual([]);
    // Let go and pressed in the dialog it is a press, and repeats there.
    await user.keyboard("{/Enter}");
    screen.getByLabelText("Name").focus();
    await user.keyboard("{Enter>}");
    expect([repeatEnter(), repeatEnter()]).toEqual([true, true]);
  });

  it("repeats in a field of the dialog", async () => {
    const user = await open(<Page />);
    const name = screen.getByLabelText("Name");
    const repeat = () =>
      fireEvent.keyDown(name, { key: "a", code: "KeyA", repeat: true });
    await user.keyboard("{Shift>}{a>}");
    expect(repeat()).toBe(true);
    // A modifier pressed or let go meanwhile changes nothing.
    await user.keyboard("{/Shift}{Shift}");
    expect(repeat()).toBe(true);
  });

  it("goes on repeating after a composition, but not the Enter that ended it", async () => {
    await open(<Page />);
    const name = screen.getByLabelText("Name");
    const key = (code: string, more: KeyboardEventInit) =>
      fireEvent.keyDown(name, { key: code, code, ...more });
    // Held on purpose, from the composition on until past its end.
    for (const code of ["Backspace", "ArrowLeft"]) {
      key(code, { isComposing: true });
      expect(key(code, { isComposing: true, repeat: true })).toBe(true);
      expect(key(code, { repeat: true })).toBe(true);
      fireEvent.keyUp(name, { key: code, code });
    }
    // Enter took the word. Its repeats would send the form, also when the
    // last letter is not let go yet.
    key("KeyA", {});
    key("Enter", { isComposing: true });
    expect(key("Enter", { repeat: true })).toBe(false);
  });

  it("does not press what a step in the dialog gave the focus to", async () => {
    const user = await open(<Page />);
    await user.keyboard("{Enter>}");
    button("Go away").focus();
    expect(repeatEnter()).toBe(false);
    // Tab moves the focus itself, and goes on while it is held.
    await user.keyboard("{/Enter}{Tab>}");
    expect(
      fireEvent.keyDown(document.activeElement as HTMLElement, {
        key: "Tab",
        code: "Tab",
        repeat: true,
      }),
    ).toBe(true);
  });

  it("leaves no listener behind", async () => {
    const add = vi.spyOn(window, "addEventListener");
    const remove = vi.spyOn(window, "removeEventListener");
    onTestFinished(() => {
      add.mockRestore();
      remove.mockRestore();
    });
    const left = () =>
      ["keydown", "keyup"].map(
        (type) =>
          add.mock.calls.filter(([name]) => name === type).length -
          remove.mock.calls.filter(([name]) => name === type).length,
      );
    const start = left();
    const user = await open(<Page />);
    expect(left()).not.toEqual(start);
    // By mouse nothing is held, so they go with the dialog.
    await user.click(button("Go away"));
    expect(left()).toEqual(start);
    // By key they go with its release.
    await user.click(button("Open"));
    button("Go away").focus();
    await user.keyboard("{Enter>}");
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(left()).not.toEqual(start);
    await user.keyboard("{/Enter}");
    expect(left()).toEqual(start);
  });
});
