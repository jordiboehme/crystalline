/**
 * An aid that stands over the editor and is a chunk of its own, asked for
 * with the first thing it is wanted for. An aid that cannot load (no network)
 * is simply missing: it never throws, because the nearest boundary above an
 * editor takes the page away, with the text in it. The next thing it is
 * wanted for asks again, and the console says why it did not load. So this is
 * no `lazy()`, which keeps its failure.
 */

import type { ComponentType, ReactElement } from "react";
import { createElement, useEffect, useEffectEvent, useState } from "react";

/**
 * The place for an aid. `wantedFor` reads from the props what the aid stands
 * by, null for nothing: nothing loads before the first one, and once there was
 * one the aid stays mounted. `onMissing` hears that it could not load for the
 * one it was asked for.
 */
export function lazyAid<P extends object>(
  load: () => Promise<{ default: ComponentType<P> }>,
  wantedFor: (props: P) => object | null,
  onMissing?: (props: P) => void,
): (props: P) => ReactElement | null {
  let aid: ComponentType<P> | null = null;
  let pending: Promise<void> | null = null;

  function start(): Promise<void> {
    pending ??= load().then(
      (module) => {
        aid = module.default;
        pending = null;
      },
      (cause: unknown) => {
        pending = null;
        // A module that threw while it evaluated is missing as well as a chunk
        // that never arrived; the console keeps the difference.
        console.error(cause);
        throw cause;
      },
    );
    return pending;
  }

  return function LazyAid(props) {
    const wanted = wantedFor(props);
    const [seen, setSeen] = useState(false);
    if (!seen && wanted !== null) {
      // Set during render, React's pattern for state derived from a prop.
      setSeen(true);
    }
    const [shown, setShown] = useState<ComponentType<P> | null>(() => aid);
    const missing = useEffectEvent(() => {
      onMissing?.(props);
    });
    useEffect(() => {
      if (wanted === null) {
        return undefined;
      }
      if (aid !== null) {
        // Loaded for an earlier wish, maybe since this one was drawn.
        setShown(() => aid);
        return undefined;
      }
      let current = true;
      start().then(
        () => {
          if (current) setShown(() => aid);
        },
        () => {
          if (current) missing();
        },
      );
      return () => {
        current = false;
      };
    }, [wanted]);
    return seen && shown !== null ? createElement(shown, props) : null;
  };
}
