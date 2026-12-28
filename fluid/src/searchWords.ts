/**
 * What a search says when it did not run as it was asked: in words for the
 * person who searched, not in the engine's own.
 */

/**
 * The sentence for a search that was asked to go by meaning (`hybrid`,
 * `semantic`) and ran by words only, or null when there is nothing to say.
 * Only for a search with words in it: without any, meaning has no part in it.
 */
export function searchedAs(asked: string, ran: string | null): string | null {
  return ran === "text" && asked !== ran
    ? "Searched by words only: search by meaning is not ready on this server yet."
    : null;
}

/** A search mode's name in a select: the value itself, with a capital. */
export function modeName(mode: string): string {
  return mode.charAt(0).toUpperCase() + mode.slice(1);
}
