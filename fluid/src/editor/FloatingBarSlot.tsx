/**
 * Where a screen puts the floating action bar. Eager and tiny: the bar itself
 * is a chunk of its own (`FloatingBar.tsx`, with the grid's action path behind
 * it), asked for only once a first context exists, so a page nobody selects
 * on never loads it. After that it stays mounted and the context it is handed
 * (null included) decides whether it draws. A bar that cannot load is missing,
 * and the next context asks for it again (`lazyAid`).
 */

import type { FloatingBarProps } from "./FloatingBar";
import { lazyAid } from "./lazyAid";

export const FloatingBarSlot = lazyAid<FloatingBarProps>(
  () => import("./FloatingBar"),
  (props) => props.context,
);
