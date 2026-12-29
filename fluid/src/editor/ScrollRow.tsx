/**
 * The row of controls inside an editor bar. On a narrow screen it stays one
 * row and scrolls sideways, and a fade stands at each side that goes on, so a
 * person sees that more buttons follow. The bar around it is positioned and
 * keeps its own ground and border: only the row scrolls.
 */

import type { ReactElement, ReactNode, RefObject } from "react";
import { useCallback, useLayoutEffect, useRef, useState } from "react";

/** A row's sideways place, and which row it is the place of. */
export interface RowPlace {
  of: string;
  left: number;
}

/**
 * Decoration over the row's end: it takes no press and is not read out. Wider
 * than the room between two icons with a divider, so it always lies on one.
 */
const FADE =
  "pointer-events-none absolute inset-y-0 w-14 rounded-[inherit] to-transparent print:hidden";

export function ScrollRow({
  className,
  fade,
  placeRef,
  name = "",
  children,
}: {
  /** How the row wraps and its padding. */
  className: string;
  /** The gradient's start, which is the bar's own ground. */
  fade: string;
  /**
   * How far the row is scrolled, held by a bar that comes and goes: a menu's
   * focus hides the floating bar for a moment, and it stays where it was.
   */
  placeRef?: RefObject<RowPlace>;
  /** Which row this is: one with another name opens at its start. */
  name?: string;
  children: ReactNode;
}): ReactElement {
  const row = useRef<HTMLDivElement>(null);
  const [left, setLeft] = useState(false);
  const [right, setRight] = useState(false);

  const read = useCallback(() => {
    const el = row.current;
    if (!el) return;
    // A browser may stop a fraction of a pixel before the end.
    setLeft(el.scrollLeft > 1);
    setRight(el.scrollWidth - el.clientWidth - el.scrollLeft > 1);
  }, []);

  useLayoutEffect(() => {
    if (!row.current || !placeRef) return;
    if (placeRef.current.of !== name) placeRef.current = { of: name, left: 0 };
    row.current.scrollLeft = placeRef.current.left;
  }, [placeRef, name]);
  // After every render: the controls in the row may have changed.
  useLayoutEffect(read);
  useLayoutEffect(() => {
    const el = row.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    const sized = new ResizeObserver(read);
    sized.observe(el);
    return () => {
      sized.disconnect();
    };
  }, [read]);

  return (
    <>
      <div
        ref={row}
        onScroll={(event) => {
          if (placeRef) {
            const { scrollLeft } = event.currentTarget;
            placeRef.current = { of: name, left: scrollLeft };
          }
          read();
        }}
        className={`flex scroll-px-15 items-center gap-0.5 ${className}`}
      >
        {children}
      </div>
      {left && (
        <span
          aria-hidden="true"
          data-more="left"
          className={`${FADE} left-0 bg-linear-to-r ${fade}`}
        />
      )}
      {right && (
        <span
          aria-hidden="true"
          data-more="right"
          className={`${FADE} right-0 bg-linear-to-l ${fade}`}
        />
      )}
    </>
  );
}
