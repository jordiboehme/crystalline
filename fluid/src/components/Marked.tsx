import { snippetParts } from "../snippet";

/**
 * Plain text with the searched-for words marked.
 *
 * The title is marked the same way the snippet is, and by the same code: a
 * reader scanning a page of results is looking for their own words, and a
 * result whose title is the match had been the one row that never said so.
 * Titles arrive as text rather than as a cut of a file, so nothing is stripped
 * out of them first.
 */
export function Marked({
  text,
  highlight,
}: {
  text: string;
  highlight: string[];
}) {
  if (highlight.length === 0) {
    return text;
  }
  return snippetParts(text, highlight).map((part, index) =>
    part.match ? (
      // Keyed by position: the pieces are a cut of one string, so a piece is
      // only ever itself and the list never reorders.
      <mark key={index} className="bg-amber-100 text-ink dark:bg-amber-900/60">
        {part.text}
      </mark>
    ) : (
      <span key={index}>{part.text}</span>
    ),
  );
}
