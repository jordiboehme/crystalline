/**
 * What a screen does with an answer it has when a later read fails.
 *
 * Pages are read again all the time: when the window gets the focus, and
 * after every change. If one of these reads fails, the text on screen is
 * still the last one there was, and a comment somebody is writing beside it
 * must not go. Only an answer about the person or the address takes the
 * screen away: nothing there, or not for them.
 */

import { ApiProblem } from "./api/client";

/** The failure that takes the place of the screen, null while there is none. */
export function endingError(read: {
  data: unknown;
  error: Error | null;
}): Error | null {
  const { data, error } = read;
  const refused =
    error instanceof ApiProblem &&
    error.described &&
    [401, 403, 404].includes(error.status);
  return data === undefined || refused ? error : null;
}
