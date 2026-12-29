/**
 * The list of engrams every screen that shows more than one of them is built
 * from: a domain's folder, a domain's filtered listing, a page of search
 * results.
 *
 * It owns two things its callers should not have to repeat. Paging, because
 * every one of those sources answers with the same envelope and a reader
 * reaching the bottom means the same thing on all of them; and virtualization,
 * because nothing in this app is allowed to scroll an unvirtualized list. What
 * it does not own is where the rows come from: a caller hands it a loader for
 * one page and the cache key that loader belongs to.
 *
 * Rows are a fixed height on purpose. A measured row would let a long title
 * push the list around while a reader scrolls it, and the row is built to
 * truncate instead: everything a row says is one line of it. The height
 * follows the browser's text size alone.
 */

import { useInfiniteQuery } from "@tanstack/react-query";
import { useVirtualizer } from "@tanstack/react-virtual";
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import type { ReactNode } from "react";
import { Link } from "react-router";

import type { EngramPage, EngramRow } from "../api/engrams";
import { hasNextPage as envelopeHasNext } from "../api/engrams";
import { formatDayLong } from "../format";
import { endingError } from "../keptRead";
import { RETIRED_CLASS, isRetired } from "../lifecycle";
import { engramRoute } from "../paths";
import { ENGRAM_PREFETCH } from "../prefetch";
import { stripSnippetMarkup } from "../snippet";
import EndOfLine from "./EndOfLine";
import { Loading } from "./Loading";
import { Marked } from "./Marked";
import { BUTTON, Chip, statusVariant, waiting } from "./primitives";
import { ProblemNotice } from "./ProblemNotice";

/**
 * How tall one row is, in pixels, at the browser's default text size. The
 * tests scroll by it, so it is exported.
 */
export const ENGRAM_ROW_HEIGHT = 76;

/** The root font size `ENGRAM_ROW_HEIGHT` is meant for. */
const DEFAULT_ROOT_SIZE = 16;

/**
 * How tall one row is now: a reader who set larger text in the browser gets
 * rows that grow with it, so two neighbours never run into each other.
 */
function rowHeight(): number {
  const root = parseFloat(getComputedStyle(document.documentElement).fontSize);
  return Number.isFinite(root)
    ? (ENGRAM_ROW_HEIGHT * root) / DEFAULT_ROOT_SIZE
    : ENGRAM_ROW_HEIGHT;
}

/**
 * How many of a row's tags are drawn before the rest become a count.
 *
 * The row has one line for everything under the title, and the snippet is the
 * reason the row is there at all: on a well-tagged engram an uncapped tag list
 * ate that line and left the reader a row that never said what matched. Two
 * tags are a hint at what this is; the rest are a hover away.
 */
const MAX_ROW_TAGS = 2;

/** How many rows beyond the viewport are drawn, so a flick does not flash. */
const OVERSCAN = 4;

export interface EngramListProps {
  /** The cache key these pages live under. Changing it starts a new list. */
  queryKey: readonly unknown[];
  /** Fetch one page, one based. */
  loadPage: (page: number) => Promise<EngramPage>;
  /** What this list is, for the reader and for the accessibility tree. */
  label: string;
  /** What to say when the source answers with nothing. */
  emptyMessage: string;
  /**
   * Words to mark inside a row's snippet: the terms of the query that produced
   * these rows. Empty for a list nobody searched for.
   */
  highlight?: string[];
  /**
   * What the envelope itself says, drawn above the rows, given the envelope and
   * how many rows are in hand across the pages loaded so far. Search uses it for
   * the mode that actually ran, which is a fact about the page rather than about
   * any row, and which matters just as much when the page is empty.
   *
   * A caller that gives one owns the whole status line: the count this list
   * would otherwise draw is its to say, because two lines stacked above the
   * rows saying near enough the same thing is what that replaced.
   */
  summary?: (page: EngramPage, shown: number) => ReactNode;
  /**
   * The way out of an empty answer, drawn under the empty message. Only a
   * caller knows whether there is one: an empty search under a filter can be
   * widened, and an empty folder cannot.
   */
  emptyActions?: ReactNode;
  /**
   * Whether a row says which domain it lives in, on the front of its
   * permalink. Off by default, because a list of one domain's engrams would
   * repeat that domain on every row; a search that swept several has to say it.
   */
  showDomain?: boolean;
  /**
   * The domain front page's look (spec 5.3): rows split by hairlines with no
   * box around them, the folder beside the title, the description under it
   * and the type on the right. Search keeps the boxed list.
   */
  plain?: boolean;
  /**
   * A row this list leaves out: the domain's front page is its MANIFEST, so
   * the MANIFEST is not listed again under itself.
   */
  skip?: ((row: EngramRow) => boolean) | undefined;
}

/** Whether some of `count` rows are left below the lower edge of `box`. */
function rowsBelow(box: HTMLElement, count: number, height: number): boolean {
  return count * height - box.scrollTop - box.clientHeight > 1;
}

export function EngramList({
  queryKey,
  loadPage,
  label,
  emptyMessage,
  highlight = [],
  summary,
  emptyActions,
  showDomain = false,
  plain = false,
  skip,
}: EngramListProps) {
  const scroller = useRef<HTMLDivElement>(null);
  // One rem wide, so it resizes when the browser's text size changes.
  const ruler = useRef<HTMLSpanElement>(null);
  const [height, setHeight] = useState(rowHeight);

  const query = useInfiniteQuery({
    queryKey,
    queryFn: ({ pageParam }) => loadPage(pageParam),
    initialPageParam: 1,
    getNextPageParam: (last: EngramPage) =>
      envelopeHasNext(last) ? last.page + 1 : undefined,
  });
  const { data, hasNextPage, isFetchingNextPage, fetchNextPage } = query;
  // A page that failed is asked for again by the button only, or the bottom
  // of the list would ask over and over.
  const nextFailed = query.isFetchNextPageError;

  const rows = useMemo(() => {
    const all = data?.pages.flatMap((page) => page.hits) ?? [];
    return skip === undefined ? all : all.filter((row) => !skip(row));
  }, [data, skip]);
  const total = data?.pages[data.pages.length - 1]?.total ?? rows.length;

  // The virtualizer hands back functions rather than values, which the React
  // Compiler cannot memoize, so it would skip this component. That is the
  // right trade here and it costs nothing today: the compiler is not enabled
  // in this app's Vite config, and the list re-renders on scroll by design.
  // eslint-disable-next-line react-hooks/incompatible-library
  const virtualizer = useVirtualizer({
    count: rows.length,
    getScrollElement: () => scroller.current,
    estimateSize: () => height,
    overscan: OVERSCAN,
  });
  // The virtualizer keeps the sizes it has read until it is told.
  useLayoutEffect(() => {
    virtualizer.measure();
  }, [virtualizer, height]);
  const drawn = virtualizer.getVirtualItems();

  // Whether the box had to scroll, which is the one condition the sign-off at
  // the bottom waits for besides the last page: a list that fit its box ends
  // where it ends. Measured after the rows land and again when the box
  // resizes, because both change the answer.
  const [scrolled, setScrolled] = useState(false);
  // Whether rows are left below the box's lower edge.
  const [below, setBelow] = useState(false);
  useEffect(() => {
    const box = scroller.current;
    if (box === null) {
      return;
    }
    const measure = () => {
      setHeight(rowHeight());
      setScrolled(box.scrollHeight - box.clientHeight > 1);
      setBelow(rowsBelow(box, rows.length, height));
    };
    measure();
    if (typeof ResizeObserver === "undefined") {
      return;
    }
    const observer = new ResizeObserver(measure);
    observer.observe(box);
    if (ruler.current !== null) {
      observer.observe(ruler.current);
    }
    return () => {
      observer.disconnect();
    };
  }, [rows.length, height]);

  // Reaching the last row is the request for the next page. Watching the drawn
  // window rather than a scroll handler is what makes that true whatever moved
  // it: a wheel, a keyboard, or a row that was removed under the reader.
  useEffect(() => {
    const last = drawn[drawn.length - 1];
    if (!last || rows.length === 0) {
      return;
    }
    const more = hasNextPage && !isFetchingNextPage && !nextFailed;
    if (last.index >= rows.length - 1 && more) {
      void fetchNextPage();
    }
  }, [
    drawn,
    rows.length,
    hasNextPage,
    isFetchingNextPage,
    nextFailed,
    fetchNextPage,
  ]);

  if (query.isPending) {
    return <Loading compact label="Loading engrams" className="py-6" />;
  }

  // A later failure keeps the rows read before, unless it refuses the list.
  const ending = endingError(query);
  if (ending) {
    return <ListProblem error={ending} />;
  }

  const envelope = data?.pages[0];

  if (rows.length === 0) {
    return (
      <div>
        {envelope && summary?.(envelope, 0)}
        {query.error ? (
          <ListProblem error={query.error} />
        ) : (
          <>
            <p className="py-6 text-sm text-slate-500 dark:text-slate-400">
              {emptyMessage}
            </p>
            {emptyActions && (
              <div className="flex flex-wrap gap-2">{emptyActions}</div>
            )}
          </>
        )}
      </div>
    );
  }

  return (
    <div>
      {query.error && !nextFailed && (
        <div className="pb-2">
          <ListProblem error={query.error} />
        </div>
      )}
      {envelope && summary?.(envelope, rows.length)}
      {summary === undefined && (
        <p className="text-caption pb-2 text-slate-500 tabular-nums dark:text-slate-400">
          {rows.length} of {total} shown
        </p>
      )}
      {/*
        The box hugs what is in it and only starts scrolling once there is
        more than a screenful: a fixed 60vh left three results sitting in a
        tall empty frame. The inner list carries its own measured height, so
        capping rather than fixing is all the virtualizer needs.
      */}
      <div className="relative">
        <span
          ref={ruler}
          aria-hidden="true"
          className="invisible absolute h-px w-4"
        />
        <div
          ref={scroller}
          // Takes the focus from "Try again", which goes away on success.
          tabIndex={-1}
          onScroll={(event) => {
            setBelow(rowsBelow(event.currentTarget, rows.length, height));
          }}
          // The scroll padding keeps a row the keyboard reaches off the fade.
          className={`max-h-[60vh] scroll-pb-8 overflow-y-auto ${
            plain
              ? "border-t border-hair"
              : "rounded border border-slate-200 dark:border-slate-800"
          }`}
        >
          <ul
            aria-label={label}
            className="relative w-full"
            style={{ height: `${String(virtualizer.getTotalSize())}px` }}
          >
            {drawn.map((item) => {
              const row = rows[item.index];
              // The virtualizer only ever hands back indices within `rows`;
              // this guards the type honestly rather than trusting that.
              if (!row) {
                return null;
              }
              return (
                <Row
                  key={`${row.domain}/${row.permalink}`}
                  row={row}
                  offset={item.start}
                  height={height}
                  highlight={highlight}
                  showDomain={showDomain}
                  plain={plain}
                />
              );
            })}
          </ul>
          {!hasNextPage && rows.length > 0 && scrolled && <EndOfLine />}
        </div>
        {(below || (hasNextPage && !nextFailed)) && (
          // The list goes on: its lower edge fades while rows follow.
          <div
            data-fade=""
            aria-hidden="true"
            className={`pointer-events-none absolute h-8 bg-linear-to-t from-canvas to-transparent print:hidden ${
              // Inside the border of the boxed list; the plain one has none.
              plain ? "inset-x-0 bottom-0" : "inset-x-px bottom-px"
            }`}
          />
        )}
      </div>
      {isFetchingNextPage && (
        <Loading compact label="Loading more" className="pt-2" />
      )}
      {nextFailed && query.error && (
        // Under the rows, where the reader is when the next page is asked for.
        <div className="flex flex-col items-start gap-2 pt-2">
          <div className="w-full">
            <ListProblem error={query.error} />
          </div>
          <button
            type="button"
            {...waiting(isFetchingNextPage)}
            className={BUTTON.secondary}
            onClick={() => {
              if (isFetchingNextPage) return;
              scroller.current?.focus();
              void fetchNextPage();
            }}
          >
            Try again
          </button>
        </div>
      )}
    </div>
  );
}

/**
 * One row.
 *
 * Everything the row knows is on it: what it is called, where it lives, what
 * kind of thing it is, what state it is in and what it is tagged with. A
 * retired one is set apart by slant and a lighter ink and still readable, which
 * is the whole point of marking rather than filtering.
 *
 * The second line is ordered by what earns the width. The snippet is the reason
 * a searched row is on screen, so it takes what is left of the line and
 * truncates last; the tags are a hint rather than the answer, so they are
 * capped and sit after it. Reading order is chips, line number, match, tags.
 */
function Row({
  row,
  offset,
  height,
  highlight,
  showDomain,
  plain,
}: {
  row: EngramRow;
  offset: number;
  height: number;
  highlight: string[];
  showDomain: boolean;
  plain: boolean;
}) {
  const retired = isRetired(row.status);
  const path = showDomain ? `${row.domain}/${row.permalink}` : row.permalink;
  const tags = row.tags.slice(0, MAX_ROW_TAGS);
  const overflow = row.tags.length - tags.length;
  if (plain) {
    return (
      <PlainRow
        row={row}
        offset={offset}
        height={height}
        path={path}
        retired={retired}
        tags={tags}
        overflow={overflow}
      />
    );
  }
  return (
    <li
      className={`absolute top-0 left-0 w-full px-1 ${retired ? RETIRED_CLASS : ""}`}
      style={{
        height: `${String(height)}px`,
        transform: `translateY(${String(offset)}px)`,
      }}
    >
      <Link
        to={engramRoute(row.domain, row.permalink)}
        {...ENGRAM_PREFETCH}
        // Named by what it points at. Without this the name is every badge on
        // the row run together, which is what a screen reader would read out
        // for each of a hundred rows.
        aria-label={`${row.title}, ${path}`}
        className="flex h-full flex-col justify-center gap-1 rounded px-3 py-2 hover:bg-slate-50 focus-visible:ring-2 focus-visible:ring-inset [--ring-offset:-2px] focus-visible:ring-accent-600 dark:focus-visible:ring-accent-400 focus-visible:outline-none dark:hover:bg-slate-900"
      >
        <span className="flex items-baseline gap-2">
          {/*
            The address starts at a share of the line that still names the
            domain, a shorter one at all of itself, and takes what the title
            leaves. It must not shrink beside the title: the title would lose
            a part of a pixel too, and with it whole letters.
          */}
          <span className="min-w-0 truncate font-medium">
            <Marked text={row.title} highlight={highlight} />
          </span>
          <span
            className="grow basis-0 truncate font-mono text-xs text-slate-500 dark:text-slate-400"
            style={{ minWidth: `min(30%, ${String(path.length)}ch + 1px)` }}
          >
            {path}
          </span>
        </span>
        <span className="flex items-center gap-1.5 overflow-hidden text-xs whitespace-nowrap">
          {row.type !== null && <Chip>{row.type}</Chip>}
          {row.status !== null && (
            <span {...(retired ? { title: "A retired status" } : {})}>
              <Chip variant={statusVariant(row.status)}>{row.status}</Chip>
            </span>
          )}
          {row.line !== null && (
            <span className="text-slate-500 tabular-nums dark:text-slate-400">
              line {row.line}
            </span>
          )}
          {row.snippet !== null && (
            // The one thing on the line that is allowed to take what is left
            // of it: everything beside it is sized by its own content.
            <span className="min-w-0 flex-1 truncate text-slate-500 dark:text-slate-400">
              <Snippet text={row.snippet} highlight={highlight} />
            </span>
          )}
          {tags.map((tag) => (
            <span
              key={tag}
              className="shrink-0 text-slate-500 dark:text-slate-400"
            >
              #{tag}
            </span>
          ))}
          {overflow > 0 && (
            // The whole list is in the tooltip: a native title is the entire
            // overflow affordance, and a row does not open a popover.
            <span
              title={row.tags.join(" ")}
              className="shrink-0 text-slate-500 dark:text-slate-400"
            >
              +{overflow}
            </span>
          )}
        </span>
      </Link>
    </li>
  );
}

/**
 * One row in the front page's look: title and folder, then the description
 * and the tags, with the type and a status worth naming on the right. The
 * link's name is the boxed row's, so a reader hears the same thing in both.
 *
 * In a narrow list, as on a phone, the title has the first line to itself, and
 * the date and the chips stand on the second. The height is the same at every
 * width. It goes by the list and not by the window, because the sidebar and
 * the rail take their share.
 *
 * The title goes before the folder: a folder that does not fit beside it
 * wraps out of the line's own height, so it is there whole or not at all.
 * In a list of middle width the date stands under the chips, which leaves the
 * title more room.
 */
function PlainRow({
  row,
  offset,
  height,
  path,
  retired,
  tags,
  overflow,
}: {
  row: EngramRow;
  offset: number;
  height: number;
  path: string;
  retired: boolean;
  tags: string[];
  overflow: number;
}) {
  const cut = row.permalink.lastIndexOf("/");
  const folder = cut === -1 ? null : row.permalink.slice(0, cut);
  return (
    <li
      className={`@container absolute top-0 left-0 w-full border-b border-hair ${retired ? RETIRED_CLASS : ""}`}
      style={{
        height: `${String(height)}px`,
        transform: `translateY(${String(offset)}px)`,
      }}
    >
      <Link
        to={engramRoute(row.domain, row.permalink)}
        {...ENGRAM_PREFETCH}
        aria-label={`${row.title}, ${path}`}
        className="flex h-full flex-col justify-center gap-1 rounded px-1.5 @md:flex-row @md:items-center @md:gap-3 hover:bg-sunken focus-visible:ring-2 focus-visible:ring-inset [--ring-offset:-2px] focus-visible:ring-accent-600 focus-visible:outline-none dark:focus-visible:ring-accent-400"
      >
        <span className="flex min-w-0 flex-col gap-0.5 @md:flex-1">
          <span className="flex h-6 min-w-0 flex-wrap content-start items-baseline gap-x-2 overflow-hidden">
            <span
              title={row.title}
              className={`max-w-full truncate font-semibold ${retired ? "" : "text-ink"}`}
            >
              {row.title}
            </span>
            {folder !== null && (
              <span className="hidden font-mono text-xs text-slate-600 @md:inline dark:text-muted">
                {folder}
              </span>
            )}
          </span>
          <span className="hidden min-w-0 items-baseline gap-1.5 overflow-hidden text-sm text-slate-600 @md:flex dark:text-muted">
            {row.snippet !== null && (
              <span className="min-w-0 truncate">
                {stripSnippetMarkup(row.snippet)}
              </span>
            )}
            {tags.map((tag) => (
              <span
                key={tag}
                className="shrink-0 text-xs text-slate-600 dark:text-muted"
              >
                #{tag}
              </span>
            ))}
            {overflow > 0 && (
              <span
                title={row.tags.join(" ")}
                className="shrink-0 text-xs text-slate-600 dark:text-muted"
              >
                +{overflow}
              </span>
            )}
          </span>
        </span>
        {/* Large text wraps the chips instead of cutting them. */}
        <span className="flex min-w-0 flex-wrap items-center gap-x-1.5 gap-y-1 overflow-hidden text-xs whitespace-nowrap @md:shrink-0 @md:flex-col @md:items-end @xl:flex-row @xl:items-center">
          <span className="flex items-center gap-1.5">
            {row.type !== null && <Chip>{row.type}</Chip>}
            {row.status !== null && (
              <span {...(retired ? { title: "A retired status" } : {})}>
                <Chip variant={statusVariant(row.status)}>{row.status}</Chip>
              </span>
            )}
          </span>
          {row.recordedAt !== null && (
            <span
              className="order-first mr-1 text-slate-600 tabular-nums @md:order-none @md:mr-0 @xl:ml-1 dark:text-muted"
              title={row.recordedAt}
            >
              {formatDayLong(row.recordedAt)}
            </span>
          )}
        </span>
      </Link>
    </li>
  );
}

/**
 * The matched text of a row, with the searched-for words marked.
 *
 * The snippet is text the engine cut out of an engram and it is rendered as
 * text: the pieces become elements here, and nothing turns a server string into
 * markup. An engram that talks about `<script>` reads the way it was written.
 *
 * The window was cut out of the file, though, so it arrives wearing whatever
 * markdown syntax it crossed. That comes back out first, and the terms are
 * matched against what is left, so the mark lands on the word the reader sees.
 */
function Snippet({ text, highlight }: { text: string; highlight: string[] }) {
  return (
    <Marked text={stripSnippetMarkup(text, highlight)} highlight={highlight} />
  );
}

/**
 * A failed page, said out loud where the rows would have been. Inline rather
 * than a redirect, for the reason the sidebar's is: a refusal mid-session is an
 * answer about this list, not a reason to bounce a reader to a login form.
 */
function ListProblem({ error }: { error: Error }) {
  return (
    <ProblemNotice
      error={error}
      className="rounded bg-red-50 px-3 py-2 text-sm text-red-800 dark:bg-red-950 dark:text-red-200"
    />
  );
}
