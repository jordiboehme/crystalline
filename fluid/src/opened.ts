/**
 * Telling something a person opened from something a tab loads by itself.
 *
 * A query runs again when the window gets the focus, when the change stream
 * names its page and when a write invalidates it, and each of those requests
 * looks like the first one. The server counts only the ones that come with
 * the opened header (`openedInit` in `api/client.ts`), so a screen asks here
 * before it sends one.
 */

import type { QueryClient, QueryKey } from "@tanstack/react-query";
import { useState } from "react";
import { NavigationType, useNavigationType } from "react-router";

/**
 * The navigation state of a page somebody lands on because it moved there.
 * It is the page they had open, not another one they opened.
 */
export const FOLLOWS_MOVE = { followsMove: true } as const;

/**
 * Whether the page on screen was reached by following a move: `marked` says
 * that its navigation state does ({@link followsMove}). The browser keeps that
 * state with the history entry, so a reload and the back button bring it
 * along. Both are a `POP`, and both open the page anew.
 */
export function useFollowsMove(marked: boolean): boolean {
  const how = useNavigationType();
  return marked && how !== NavigationType.Pop;
}

/** Whether a navigation state is the one of a move ({@link FOLLOWS_MOVE}). */
export function followsMove(state: unknown): boolean {
  return (
    typeof state === "object" &&
    state !== null &&
    "followsMove" in state &&
    state.followsMove === true
  );
}

/** Whether nothing is loaded under `key` yet, so this request opens it. */
export function isOpening(queryClient: QueryClient, key: QueryKey): boolean {
  return queryClient.getQueryState(key)?.data === undefined;
}

/** How long after a search the next one belongs to it, in milliseconds. */
const SAME_SEARCH_MS = 10_000;

/**
 * Whether a search on this screen is one more search a person made. A search
 * screen asks at every pause in the typing, so of all it sends only one in ten
 * seconds is, beginning with the first of the visit. The same `key` again is
 * a retry of that one and keeps the answer.
 */
export function useSearchLimit(): (key: QueryKey) => boolean {
  const [limit] = useState(() => {
    let last: { at: number; key: string } | null = null;
    return (key: QueryKey) => {
      const now = Date.now();
      const asked = JSON.stringify(key);
      if (last !== null && now - last.at < SAME_SEARCH_MS) {
        return last.key === asked;
      }
      last = { at: now, key: asked };
      return true;
    };
  });
  return limit;
}
