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

/**
 * The navigation state of a page somebody lands on because it moved there.
 * It is the page they had open, not another one they opened.
 */
export const FOLLOWS_MOVE = { followsMove: true } as const;

/** Whether this navigation follows a move ({@link FOLLOWS_MOVE}). */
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
