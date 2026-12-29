/**
 * The held key guard of the dialogs. In a file of its own because the entry
 * bundle needs it (`PartBoundary`) and the rest of `useReturnFocus` it does not.
 */

import { useLayoutEffect } from "react";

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
      if (["Shift", "Control", "Alt", "Meta"].includes(event.key)) {
        return;
      }
      if (!event.repeat) {
        if (!closed) {
          // The Enter that ends a composition took a word and pressed nothing.
          const tookWord = event.isComposing && event.code.endsWith("Enter");
          held = tookWord ? null : event.code;
          pressedOn = event.target;
        } else if (event.code === held) {
          // macOS does not report every release, such as one under Cmd.
          release();
        }
        return;
      }
      if (event.isComposing) {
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
