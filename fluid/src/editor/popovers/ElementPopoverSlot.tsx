/**
 * Where a screen puts the element popover host. Small on purpose: the host
 * and its popovers are a chunk of their own (`ElementPopover.tsx`), asked for
 * only once a first request exists, so a page nobody clicks a link on never
 * loads it. After that it stays mounted and the request it is handed (null
 * included) decides whether it draws. A host that cannot load is missing: the
 * request is closed, and the next one asks for it again (`lazyAid`).
 */

import type { EditorView } from "@codemirror/view";

import type { ElementRequest } from "../elementEdit";
import { closeElementEdit } from "../elementEdit";
import { lazyAid } from "../lazyAid";
import type { TitleOption } from "../wikilinkChips";

export interface ElementPopoverProps {
  /** The main view; the request names the view it came from. */
  main: EditorView | null;
  /** The open request, as the buffer's element edit listener told it. */
  request: ElementRequest | null;
  /**
   * The title matches for a wikilink target, as the `[[` completion offers
   * them (`wikilinkTitleOptions`); absent on a Reflection page. Handed in by
   * the screen, which holds the query client.
   */
  titles?: (term: string) => Promise<TitleOption[]>;
}

export const ElementPopoverSlot = lazyAid<ElementPopoverProps>(
  () => import("./ElementPopover"),
  (props) => props.request,
  ({ main }) => {
    if (main !== null) {
      closeElementEdit(main);
    }
  },
);
