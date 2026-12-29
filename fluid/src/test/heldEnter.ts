import { fireEvent } from "@testing-library/react";

/**
 * One repeat of an Enter that is held down, at what has the focus. False when
 * something held it back: a browser then presses no button and writes nothing.
 * jsdom does neither by itself for such an event.
 */
export function repeatEnter(): boolean {
  return fireEvent.keyDown(document.activeElement ?? document.body, {
    key: "Enter",
    code: "Enter",
    repeat: true,
  });
}
