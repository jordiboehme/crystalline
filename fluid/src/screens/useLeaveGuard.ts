/**
 * Holding an in-app navigation back while a page has text that would be lost.
 *
 * The app runs on `BrowserRouter`, which has no blocker. Every `Link` and every
 * `navigate()` goes through the navigator's `push` or `replace`, so those two
 * are wrapped while there is something to lose: a sidebar link, the palette
 * and the search box are all asked about. Back is heard at `backGates`, ahead
 * of the router, and a way out that is no navigation at `leaveGate`. Closing
 * or reloading the tab is the browser's own question.
 *
 * Only one guard may be active at a time: it puts back the `push` and
 * `replace` it found, so a second one released out of order would undo it.
 */

import { useContext, useEffect, useState } from "react";
import { UNSAFE_NavigationContext, useLocation } from "react-router";
import type { Navigator } from "react-router";

import { backGates, leaveGate } from "../backGates";

export interface LeaveGuard {
  /** The navigation that is waiting for an answer: call it to go. */
  leaving: (() => void) | null;
  /** Drop it and stay. */
  stay: () => void;
}

/** The router's place in the history, which it keeps in the entry's state. */
function historyIndex(): number | null {
  const state = window.history.state as { idx?: unknown } | null;
  return typeof state?.idx === "number" ? state.idx : null;
}

/** The navigator's two ways forward, as plain functions. */
type Sends = Record<
  "push" | "replace",
  (...args: Parameters<Navigator["push"]>) => void
>;

/**
 * Hand every `push` and `replace` away from `here` to `ask` instead of
 * taking it, until the returned function puts the two back.
 */
function holdNavigator(
  navigator: Navigator,
  here: string,
  ask: (go: () => void) => void,
): () => void {
  // Both close over the history rather than read `this`, so they can be held
  // and put back as they are.
  const history = navigator as Sends;
  const { push, replace } = history;
  const guarded =
    (send: typeof push): typeof push =>
    (...args) => {
      const [to] = args;
      const target = typeof to === "string" ? to : to.pathname;
      const go = () => {
        send(...args);
      };
      // The same page again loses nothing.
      if (target === here) {
        go();
      } else {
        ask(go);
      }
    };
  history.push = guarded(push);
  history.replace = guarded(replace);
  return () => {
    history.push = push;
    history.replace = replace;
  };
}

export function useLeaveGuard(holding: boolean): LeaveGuard {
  const { navigator, basename } = useContext(UNSAFE_NavigationContext);
  const { pathname } = useLocation();
  const [leaving, setLeaving] = useState<(() => void) | null>(null);
  // Nothing left to lose, so no question outlives it.
  if (!holding && leaving !== null) {
    setLeaving(null);
  }

  useEffect(() => {
    if (!holding) {
      return undefined;
    }
    const here = basename === "/" ? pathname : `${basename}${pathname}`;
    const ask = (go: () => void) => {
      setLeaving(() => go);
    };
    const release = holdNavigator(navigator, here, ask);
    leaveGate.ask = ask;

    const at = historyIndex();
    let restoring = false;
    const onBack = (event: PopStateEvent) => {
      if (restoring) {
        restoring = false;
        event.stopImmediatePropagation();
        return;
      }
      const now = historyIndex();
      // An entry the router did not number cannot be stepped back from, so
      // Back goes through without a question. No way to reach one is known.
      if (at === null || now === null || now === at) {
        return;
      }
      // Undo the step before the router sees it, and take it again on a yes.
      event.stopImmediatePropagation();
      restoring = true;
      window.history.go(at - now);
      ask(() => {
        backGates.delete(onBack);
        window.history.go(now - at);
      });
    };
    const onUnload = (event: BeforeUnloadEvent) => {
      event.preventDefault();
    };
    backGates.add(onBack);
    window.addEventListener("beforeunload", onUnload);
    return () => {
      release();
      leaveGate.ask = null;
      backGates.delete(onBack);
      window.removeEventListener("beforeunload", onUnload);
    };
  }, [holding, navigator, basename, pathname]);

  return {
    leaving,
    stay: () => {
      setLeaving(null);
    },
  };
}
