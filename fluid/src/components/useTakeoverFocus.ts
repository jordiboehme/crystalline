/**
 * Where the focus goes when a press of a takeover takes its own control away:
 * to the next step rather than to the top of the page.
 *
 * Only a change that follows a press here moves it. A press that failed keeps
 * that right only while its effect can still show, and only as long as the
 * reader has not gone elsewhere, so a step that moves later by itself, or by
 * somebody else, leaves the reader alone.
 */

import type { FocusEvent, RefObject } from "react";
import { useEffect, useRef } from "react";

import type { ReflectionTakeover } from "../api/reflectionTakeover";
import type { TakeoverProblem } from "./useReflectionTakeover";

export interface TakeoverFocus<Area extends HTMLElement> {
  /** The block that holds every control of the takeover. */
  area: RefObject<Area | null>;
  /** The step, which gets the focus. */
  step: RefObject<HTMLDivElement | null>;
  /** For the block's `onBlur`. */
  onBlur: (event: FocusEvent<HTMLElement>) => void;
  /** Call it with every press. */
  pressed: () => void;
}

export function useTakeoverFocus<Area extends HTMLElement = HTMLElement>(
  takeover: ReflectionTakeover | undefined,
  problem: TakeoverProblem | null,
): TakeoverFocus<Area> {
  const area = useRef<Area>(null);
  const step = useRef<HTMLDivElement>(null);
  const follows = useRef(false);
  const failed = problem !== null;

  // What a control comes and goes with.
  const at = takeover?.step;
  const canCancel = takeover?.canCancel;
  useEffect(() => {
    const active = document.activeElement;
    if (follows.current && (active === null || active === document.body)) {
      step.current?.focus({ preventScroll: true });
    }
    follows.current = false;
  }, [at, canCancel]);

  useEffect(() => {
    if (failed && !area.current?.contains(document.activeElement)) {
      follows.current = false;
    }
  }, [failed]);
  const over = problem?.over === true;
  useEffect(() => {
    if (over) {
      follows.current = false;
    }
  }, [over]);

  return {
    area,
    step,
    onBlur: (event) => {
      const next = event.relatedTarget;
      if (
        failed &&
        // The window lost the focus, not the control.
        document.activeElement !== event.target &&
        !(next instanceof Node && event.currentTarget.contains(next))
      ) {
        follows.current = false;
      }
    },
    pressed: () => {
      follows.current = true;
    },
  };
}
