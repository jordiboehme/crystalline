/**
 * Where the focus goes when a dialog closes: to what opened it, to something
 * near when that is gone, and nowhere when an action took the person away.
 */

import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Dialog } from "radix-ui";
import type { ReactNode, RefObject } from "react";
import { useRef, useState } from "react";
import { describe, expect, it } from "vitest";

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

  it("does not take the page itself for what opened the dialog", async () => {
    // Safari gives a clicked button no focus: the page around it has it.
    for (const text of [true, false]) {
      const { unmount } = render(<Page text={text} />);
      screen.getByRole("main").focus();
      fireEvent.click(button("Open"));
      await userEvent.keyboard("{Escape}");
      await waitFor(() => {
        expect(
          text
            ? screen.getByLabelText("Text")
            : screen.getByRole("heading", { name: "The page" }),
        ).toHaveFocus();
      });
      unmount();
    }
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
