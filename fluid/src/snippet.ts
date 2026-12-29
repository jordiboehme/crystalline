/**
 * Marking the searched-for words inside a search snippet.
 *
 * The engine sends a snippet as text: a window cut around the match, with no
 * highlight markers of any kind - though the window is cut out of the file, so
 * whatever markdown syntax it crossed comes along (see
 * {@link stripSnippetMarkup}). So the marking is done here, by finding the
 * query's own terms in the text the same way the engine found them -
 * whitespace-separated and case insensitively - and handing back the pieces for
 * a component to render as elements.
 *
 * Pieces rather than a string of markup, and that is the point: nothing in this
 * app ever turns a server string into HTML, so a snippet cut out of an engram
 * that happens to contain `<script>` is shown as the text it is.
 */

import { stripHtmlComments } from "./markdown/htmlComments";

/**
 * A snippet with the markdown syntax taken back out.
 *
 * The engine cuts its window from the raw file and puts it on one line, so a
 * hit near a heading arrives wearing `#`, a hit near a relation wears its
 * brackets, and a table arrives as one row of bars. Readers get the text,
 * searchers still get the mark - the terms are matched AFTER stripping, so a
 * word beside a marker is marked where it now sits.
 *
 * Only the syntax that survives a one-line cut is handled, and only when it
 * looks like syntax: a `#` with no space after it is a tag, not a heading, and
 * anything that is not markdown at all comes back exactly as it was written.
 * A code fence loses its mark and its language only: on one line the text
 * after it is the code, and maybe the words that were found. A code span keeps
 * what it holds as it is.
 *
 * Where it is not clear that something is markup it stays: a mark too many is
 * better than a sentence or a command that says something else.
 *
 * `terms` are the searched-for words. A language or a callout type that holds
 * one of them stays, so the found word can be marked.
 */
export function stripSnippetMarkup(text: string, terms: string[] = []): string {
  const kept = (word = "") =>
    terms.some((term) => word.toLowerCase().includes(term.toLowerCase()))
      ? word
      : "";
  // Code spans step aside for a mark no engram holds. A comment is matched
  // first, so a tick inside one opens no span.
  const spans: string[] = [];
  const outside = text.replace(
    /<!--[\s\S]*?-->|(?<!`)`([^`]+)`(?!`)/g,
    (found, code?: string) =>
      code === undefined ? found : `\uE000${spans.push(code) - 1}\uE001`,
  );
  return (
    stripTable(stripCallouts(stripHtmlComments(outside), kept))
      .replace(
        /```(?:([^\s`]*)(?=\s|$))?/g,
        (_, language?: string) => ` ${kept(language)} `,
      )
      .replace(/^#{1,6}[ \t]+/gm, "")
      .replace(/(^|\s)#{1,6}[ \t]+/g, "$1")
      .replace(/^\s*>[ \t]?/gm, "")
      .replace(/(^|\s|\.{3})(?:[-*+]|\d+[.)])[ \t]+\[[ xX]\](?=\s)/g, "$1")
      .replace(/:status\[([^\]]*)(?:\](?:\{\w*\}?)?|$)/g, "$1")
      .replace(/(?<![\w*/])\*\*(?=\S)([^*]*[^\s*/])\*\*(?![\w*])/g, "$1")
      // Half a pair, only beside the cut that took the other half.
      .replace(/(^|\s)\*\*(?=[^\s*/])([^*]*\.{3})$/, "$1$2")
      .replace(/^(\.{3}[^*]*[^\s*/])\*\*(?=[\s.,;:!?]|$)/, "$1")
      .replace(/(?<![\w*/])\*(?=\S)([^*]*[^\s*/])\*(?![\w*])/g, "$1")
      .replace(/\[\[([^\]]+)\]\]/g, "$1")
      .replace(/!?\[([^\]]*)\]\([^)]*\)/g, "$1")
      .replace(/^---[ \t]*$/gm, "")
      .replace(/[ \t]+/g, " ")
      .trim()
      .replace(/\uE000(\d+)\uE001/g, (found, n) => spans[Number(n)] ?? found)
  );
}

/**
 * The callout heads (`> [!NOTE]`) taken out, and the quote marks after the
 * first one. Anywhere else a `>` between two words may compare them.
 */
function stripCallouts(text: string, kept: (word?: string) => string): string {
  const head = /(^|\s|\.{3})>\s*\[!\w+\]/.exec(text);
  if (head === null) {
    return text;
  }
  return (
    text.slice(0, head.index) +
    text
      .slice(head.index)
      .replace(
        /(^|\s|\.{3})>(?:\s*\[!(\w+)\][+-]?)?(?=\s|$)/g,
        (_, before: string, type?: string) => `${before}${kept(type)}`,
      )
  );
}

/** The line under a table's head: two cells of dashes, or one between bars. */
const DELIMITER = /-{2,}:?\s*\|\s*:?-{2,}|\|\s*:?-{2,}:?\s*\|/;
/** A bar that stands alone. */
const BAR = /(?<=^|\s|^\.{3})\|(?=\s|\.{3}$|$)/g;
/** A bar between cells: `||` and `\|` are words of a cell. */
const CELL_BAR = /(?<![\\|])\|(?!\|)/g;
/** A cell of dashes: it touches a bar. */
const DASHES =
  /(?<=\|\s*):?-{2,}:?(?=[\s|]|\.{3}|$)|(?<=^|[\s|]|\.{3}):?-{2,}:?(?=\s*\|)/g;
/** A bar where the text begins or ends, or where it was cut. */
const EDGE_BAR = /^(?:\.{3})?\s*\||\|\s*(?:\.{3})?$/;

/**
 * The bars of a table and its line of dashes taken out, the cells kept.
 * Without the line of dashes it is a table only with a bar at an edge: in
 * `cat a | sort | uniq` the bars mean something.
 */
function stripTable(text: string): string {
  const table = DELIMITER.test(text);
  if (
    !table &&
    ((text.match(BAR) ?? []).length < 2 || !EDGE_BAR.test(text.trim()))
  ) {
    return text;
  }
  return (
    text
      .replace(table ? DASHES : BAR, " ")
      .replace(table ? CELL_BAR : BAR, " ")
      // The rest of a run of dashes that the window cut.
      .replace(/^\.{3}:?-+:?(?=\s)/, "...")
      .replace(/\s:?-+\.{3}$/, " ...")
  );
}

/** One piece of a snippet: either matched text, or the text between matches. */
export interface SnippetPart {
  /** The text of this piece. */
  text: string;
  /** Whether it is one of the searched-for words. */
  match: boolean;
}

/**
 * The terms of a query, as the engine splits them: whitespace separated,
 * lowercased, each one kept once.
 */
export function searchTerms(query: string): string[] {
  const seen = new Set<string>();
  for (const term of query.split(/\s+/)) {
    const lowered = term.toLowerCase();
    if (lowered !== "") {
      seen.add(lowered);
    }
  }
  return [...seen];
}

/** Cut `text` into matched and unmatched pieces, in order. */
export function snippetParts(text: string, terms: string[]): SnippetPart[] {
  const ranges = matchRanges(text, terms);
  if (ranges.length === 0) {
    return [{ text, match: false }];
  }
  const parts: SnippetPart[] = [];
  let at = 0;
  for (const [start, end] of ranges) {
    if (start > at) {
      parts.push({ text: text.slice(at, start), match: false });
    }
    parts.push({ text: text.slice(start, end), match: true });
    at = end;
  }
  if (at < text.length) {
    parts.push({ text: text.slice(at), match: false });
  }
  return parts;
}

/**
 * Where the terms sit in the text, merged and in order.
 *
 * Case folding is done on a copy and the offsets are read off that copy, which
 * only holds while folding preserves length. It does not for every character in
 * Unicode, so a text whose lowercase copy is a different length is left
 * unmarked rather than marked in the wrong places.
 */
function matchRanges(text: string, terms: string[]): [number, number][] {
  const haystack = text.toLowerCase();
  if (haystack.length !== text.length) {
    return [];
  }
  const found: [number, number][] = [];
  for (const term of terms) {
    const needle = term.toLowerCase();
    if (needle === "" || needle.length !== term.length) {
      continue;
    }
    let at = haystack.indexOf(needle);
    while (at !== -1) {
      found.push([at, at + needle.length]);
      at = haystack.indexOf(needle, at + needle.length);
    }
  }
  found.sort((a, b) => a[0] - b[0] || b[1] - a[1]);

  const merged: [number, number][] = [];
  for (const [start, end] of found) {
    const last = merged[merged.length - 1];
    if (last && start <= last[1]) {
      last[1] = Math.max(last[1], end);
    } else {
      merged.push([start, end]);
    }
  }
  return merged;
}
