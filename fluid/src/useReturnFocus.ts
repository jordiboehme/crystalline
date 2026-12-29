/**
 * Closing a dialog gives the focus back to what opened it.
 *
 * Radix does that alone only for a dialog with a `Dialog.Trigger`. Fluid's
 * dialogs are mounted by the page when they are asked for and have none, so
 * Radix leaves the focus on the document, and the next Tab starts at the top.
 */

import type { RefObject } from "react";
import { useEffect, useLayoutEffect, useRef, useState } from "react";

/** An element, or a text editor, which has to put its caret back itself. */
export type FocusTarget =
  HTMLElement | { contentDOM: HTMLElement; focus: () => void };

/** Focus `target` if it can still be used. Whether it has the focus now. */
function takesFocus(target: FocusTarget | null | undefined): boolean {
  if (!target) {
    return false;
  }
  const element = target instanceof HTMLElement ? target : target.contentDOM;
  if (
    !element.isConnected ||
    element === document.body ||
    // Behind another dialog that is still open, such as the phone's drawer.
    element.closest('[aria-hidden="true"]')
  ) {
    return false;
  }
  if (target instanceof HTMLElement) {
    // A heading or a region is no Tab stop, but it can hold the focus.
    if (target.tabIndex < 0 && !target.hasAttribute("tabindex")) {
      target.tabIndex = -1;
    }
    target.focus({ preventScroll: true });
  } else {
    target.focus();
  }
  return document.activeElement === element;
}

function focused(): HTMLElement | null {
  const now = document.activeElement;
  return now instanceof HTMLElement && now !== document.body ? now : null;
}

/**
 * Whether an element only holds the focus and is no place of its own, as
 * `<main>`, a heading and the phone's drawer. Safari gives a clicked button no
 * focus, so the nearest of these around it has it.
 */
function onlyHolds(element: HTMLElement | null): boolean {
  return element?.getAttribute("tabindex") === "-1";
}

/**
 * Gives the focus to the text a person stays with after all, if it still
 * waits on the page's heading or nowhere. Somebody who went on keeps theirs.
 */
export function focusStayedText(text: FocusTarget | null): void {
  const now = focused();
  if (now === null || now.matches("main h1")) {
    takesFocus(text);
  }
}

/**
 * One press of a key answers one question. Held, a key would go on into
 * whatever gets the focus: a button of the dialog it opened, the next question,
 * or the text as line breaks. So its repeats do nothing
 *
 * - in a dialog that was opened while the key was down,
 * - once Enter has moved the focus on inside the dialog, as a finished share
 *   does with its Close,
 * - after the key has answered the dialog, until it is let go.
 *
 * A key pressed in a field repeats there, and a new press is a press again.
 */
export function useKeyAnswersOnce(): void {
  // A layout effect, so that it knows of the close before the next key event.
  useLayoutEffect(() => {
    let closed = false;
    // The key that is down since a press in this dialog, and where it went.
    let held: string | null = null;
    let pressedOn: EventTarget | null = null;
    const stop = () => {
      window.removeEventListener("keydown", down, true);
      window.removeEventListener("keyup", up, true);
    };
    const release = () => {
      held = null;
      if (closed) {
        stop();
      }
    };
    const down = (event: KeyboardEvent) => {
      // A modifier stops no other key from repeating.
      if (
        event.isComposing ||
        ["Shift", "Control", "Alt", "Meta"].includes(event.key)
      ) {
        return;
      }
      if (!event.repeat) {
        if (!closed) {
          held = event.code;
          pressedOn = event.target;
        } else if (event.code === held) {
          // macOS does not report every release, such as one under Cmd.
          release();
        }
        return;
      }
      const spent = closed
        ? event.code === held
        : held === null ||
          // Only Enter: Tab and the arrows move the focus themselves.
          (event.key === "Enter" && event.target !== pressedOn);
      if (spent) {
        event.preventDefault();
        event.stopImmediatePropagation();
      }
    };
    const up = (event: KeyboardEvent) => {
      if (event.code === held) {
        release();
      }
    };
    window.addEventListener("keydown", down, true);
    window.addEventListener("keyup", up, true);
    return () => {
      closed = true;
      if (held === null) {
        stop();
      }
    };
  }, []);
}

/**
 * For the `onCloseAutoFocus` of a dialog's content.
 *
 * `opener` is what the focus goes to. Name it for a dialog opened from a menu,
 * whose row is gone by then, and for a button: Safari does not focus a button
 * that is clicked. Without it, or when it cannot take the focus any more, it is
 * what had the focus before the dialog, then `otherwise`, then the page's
 * heading. The page itself or a section's heading can have had it too, after a
 * page change or a press in the outline: these come after `otherwise`, as in
 * Safari they only stand for a clicked button. Nothing of this scrolls.
 *
 * It also holds back the repeats of a held key (`useKeyAnswersOnce`).
 *
 * `skip` is for an action that leaves the page: the new one takes the focus.
 * `openerLeaves` is for an action after which the opener goes away with the
 * next read, such as the row of a settled conflict: the focus goes to
 * `otherwise`, or to the page's heading, and not to an element about to go.
 * It is also for a page that is about to go, where a second Enter must not
 * reach what opened the dialog.
 */
export function useReturnFocus(
  opener?: RefObject<FocusTarget | null>,
  otherwise?: RefObject<FocusTarget | null>,
): {
  onCloseAutoFocus: (event: Event) => void;
  skip: () => void;
  openerLeaves: () => void;
} {
  useKeyAnswersOnce();
  // Read while rendering, because a field with `autoFocus` takes the focus
  // before any effect runs.
  const [before] = useState(focused);
  // The command palette that ran the dialog gives the focus back in an effect
  // of its own, which runs before this one.
  const handedBack = useRef<HTMLElement | null>(null);
  useEffect(() => {
    handedBack.current = focused();
  }, []);
  const skipped = useRef(false);
  const leaving = useRef(false);
  return {
    onCloseAutoFocus: (event) => {
      event.preventDefault();
      // A new page or a next dialog can have the focus already.
      if (skipped.current || focused() !== null) {
        return;
      }
      const own = leaving.current ? [] : [before, handedBack.current];
      if (
        (!leaving.current && takesFocus(opener?.current)) ||
        own.some((element) => !onlyHolds(element) && takesFocus(element)) ||
        takesFocus(otherwise?.current) ||
        own.some(takesFocus)
      ) {
        return;
      }
      if (leaving.current) {
        // Safari writes at the selection, also when the focus is elsewhere.
        window.getSelection()?.removeAllRanges();
      }
      // The heading is out of reach behind a dialog that is still open.
      if (!takesFocus(before?.closest<HTMLElement>('[role="dialog"]'))) {
        takesFocus(document.querySelector<HTMLElement>("main h1"));
      }
    },
    skip: () => {
      skipped.current = true;
    },
    openerLeaves: () => {
      leaving.current = true;
    },
  };
}
