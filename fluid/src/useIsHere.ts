/**
 * Whether the component is still on the page, for an answer that can come
 * after the person went on: it must not navigate then, or say something in a
 * part that is gone.
 */

import type { RefObject } from "react";
import { useEffect, useRef } from "react";

export function useIsHere(): RefObject<boolean> {
  const here = useRef(false);
  useEffect(() => {
    here.current = true;
    return () => {
      here.current = false;
    };
  }, []);
  return here;
}
