/**
 * Which texts below an element are cut with an ellipsis now. Each text that
 * can be cut carries its name in `data-cut`.
 */

import type { RefObject } from "react";
import { useLayoutEffect, useRef, useState } from "react";

export function useCut<E extends HTMLElement>(
  /** Changes with the texts and their elements, so new ones are measured. */
  texts: string,
): [RefObject<E | null>, string[]] {
  const line = useRef<E>(null);
  const [cut, setCut] = useState("");
  useLayoutEffect(() => {
    const cells = [
      ...(line.current?.querySelectorAll<HTMLElement>("[data-cut]") ?? []),
    ];
    const measure = () => {
      // As one string, so the same answer draws nothing again.
      setCut(
        cells
          .filter((cell) => cell.scrollWidth > cell.clientWidth)
          .map((cell) => cell.dataset.cut ?? "")
          .join(" "),
      );
    };
    measure();
    const observer = new ResizeObserver(measure);
    for (const cell of cells) {
      observer.observe(cell);
    }
    return () => {
      observer.disconnect();
    };
  }, [texts]);
  return [line, cut === "" ? [] : cut.split(" ")];
}
