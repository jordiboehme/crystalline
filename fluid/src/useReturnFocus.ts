/**
 * Closing a dialog gives the focus back to what opened it.
 *
 * Radix does that alone only for a dialog with a `Dialog.Trigger`. Fluid's
 * dialogs are mounted by the page when they are asked for and have none, so
 * Radix leaves the focus on the document, and the next Tab starts at the top.
 */

import type { RefObject } from "react";
import { useEffect, useRef, useState } from "react";

import { focusPageHeading } from "./focusHeading";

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
 * For the `onCloseAutoFocus` of a dialog's content.
 *
 * `opener` is what the focus goes to. Name it for a dialog opened from a menu,
 * whose row is gone by then, and for a button: Safari does not focus a button
 * that is clicked. Without it, or when it cannot take the focus any more, it is
 * what had the focus before the dialog, then `otherwise`, then the page's
 * heading.
 *
 * `skip` is for an action that leaves the page: the new one takes the focus.
 */
export function useReturnFocus(
  opener?: RefObject<FocusTarget | null>,
  otherwise?: RefObject<FocusTarget | null>,
): { onCloseAutoFocus: (event: Event) => void; skip: () => void } {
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
  return {
    onCloseAutoFocus: (event) => {
      event.preventDefault();
      // A new page or a next dialog can have the focus already.
      if (skipped.current || focused() !== null) {
        return;
      }
      if (
        !takesFocus(opener?.current) &&
        !takesFocus(before) &&
        !takesFocus(handedBack.current) &&
        !takesFocus(otherwise?.current)
      ) {
        focusPageHeading();
      }
    },
    skip: () => {
      skipped.current = true;
    },
  };
}
