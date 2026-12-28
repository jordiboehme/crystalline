/**
 * Which question a part is asking, for a part whose own buttons ask it: a
 * table row whose question stands under it, or one button that asks in one
 * state and acts at once in the other. The question itself is a
 * `DestructiveAction` without its trigger, which leaves the focus to its
 * caller; this gives it back to the button that asked.
 *
 * One question at a time: asking another one closes the first, also in
 * Safari, where a press on a button moves no focus that would close it. A
 * second press on the button that asked closes its question.
 */

import type { MouseEvent } from "react";
import { useRef, useState } from "react";

export function useQuestion<Name extends string>() {
  const [asking, setAsking] = useState<Name | null>(null);
  const asked = useRef<HTMLButtonElement | null>(null);

  function ask(name: Name, press: MouseEvent<HTMLButtonElement>) {
    // A double click asks once, it does not ask and take back.
    if (press.detail > 1) return;
    asked.current = press.currentTarget;
    if (asking === name) close();
    else setAsking(name);
  }

  /** `left`: the person went on to another control, which keeps the focus. */
  function close(_open = false, left = false) {
    setAsking(null);
    if (!left) asked.current?.focus();
  }

  return { asking, ask, close };
}
