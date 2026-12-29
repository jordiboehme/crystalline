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
    ? "Searched by words only. Search by meaning is not available right now."
    : null;
}

/** What put the results in their order, by the mode that ran. */
export function rankedBy(ran: string): string {
  const words: Record<string, string> = {
    hybrid: "words and meaning",
    text: "words",
    semantic: "meaning",
  };
  return `ranked by ${words[ran] ?? ran}`;
}

/** A search mode's name in a select: the value itself, with a capital. */
export function modeName(mode: string): string {
  return mode.charAt(0).toUpperCase() + mode.slice(1);
}
