/**
 * The history of a page, beside it: who changed it and when, newest first,
 * from the domain's repository on GitHub.
 *
 * Closed until the reader opens it, and nothing is read before that: every
 * read costs the server a call to GitHub, whose number is limited. For the
 * same reason nothing is read again on its own. Opening the section a second
 * time reads the list again.
 *
 * A row opens the version in a dialog ({@link VersionDialog}), which can also
 * bring its text back. That is an ordinary save, so what follows for the page
 * is the caller's `onChanged`.
 */

import { useInfiniteQuery } from "@tanstack/react-query";
import { ChevronDown, ChevronRight } from "lucide-react";
import type { ReactElement, RefObject } from "react";
import { useEffect, useId, useRef, useState } from "react";

import type { HistoryPage, PageVersionRow } from "../api/history";
import { fetchHistory, historyKey, historyProblemText } from "../api/history";
import { formatInstant } from "../format";
import type { VersionDialogProps } from "./HistoryVersionDialog";
import { lazyPart } from "./lazyPart";
import { Loading } from "./Loading";
import { BUTTON, FOCUS_RING, RAIL_LABEL } from "./primitives";
import { ProblemNotice } from "./ProblemNotice";
import { useGithubHistory } from "./useGithubHistory";

const VersionDialog = lazyPart<VersionDialogProps>(
  () => import("./HistoryVersionDialog"),
);

export interface HistorySectionProps {
  domain: string;
  page: HistoryPage;
  /** The checksum of the page as the reader sees it. */
  checksum: string;
  /** Whether the reader may change the page here. */
  mayEdit: boolean;
  /**
   * What a save of this page is: an edit, the reader's draft in a domain
   * with reviews, or a change of the draft they have already.
   */
  saves: "edit" | "draft" | "own-draft";
  /** Read the page again: a version was restored, or the page had changed. */
  onChanged: () => void;
}

/** The server lists no page after this one. */
const LAST_PAGE = 100;

/** The second line of a row. Slate-600: it also stands on the hover wash. */
const QUIET = "text-caption text-slate-600 dark:text-muted";

/** The page is held back: the reader has to do something. */
const HELD =
  "mb-2 rounded bg-amber-50 px-2 py-1 text-amber-900 dark:bg-amber-950 dark:text-amber-200";

const PROBLEM =
  "rounded bg-red-50 px-2 py-1 text-red-800 dark:bg-red-950 dark:text-red-200";

export function HistorySection(
  props: HistorySectionProps,
): ReactElement | null {
  const offered = useGithubHistory(props.domain, props.page.kind);
  const [open, setOpen] = useState(false);
  const toggle = useRef<HTMLButtonElement>(null);
  const id = useId();
  if (!offered) {
    return null;
  }
  const Chevron = open ? ChevronDown : ChevronRight;
  return (
    <section aria-labelledby={`${id}-name`} className="text-sm">
      <h2>
        <button
          ref={toggle}
          id={`${id}-name`}
          type="button"
          aria-expanded={open}
          aria-controls={`${id}-list`}
          onClick={() => {
            setOpen(!open);
          }}
          // On the button: a button does not take the capitals of its heading.
          className={`flex w-full items-center justify-between gap-2 rounded text-left hover:text-ink ${RAIL_LABEL} ${FOCUS_RING}`}
        >
          History
          <Chevron aria-hidden="true" size={16} strokeWidth={1.75} />
        </button>
      </h2>
      <div id={`${id}-list`} className="mt-2 empty:hidden">
        {open && <Versions {...props} toggle={toggle} />}
      </div>
    </section>
  );
}

/** Every version once: a push between two reads moves rows down a page. */
function distinct(rows: PageVersionRow[]): PageVersionRow[] {
  const seen = new Set<string>();
  return rows.filter(
    ({ commit }) => !seen.has(commit) && seen.add(commit) !== undefined,
  );
}

function Versions({
  domain,
  page,
  checksum,
  mayEdit,
  saves,
  onChanged,
  toggle,
}: HistorySectionProps & {
  toggle: RefObject<HTMLButtonElement | null>;
}): ReactElement {
  const history = useInfiniteQuery({
    queryKey: historyKey(domain, page),
    queryFn: ({ pageParam }) => fetchHistory(domain, page, pageParam),
    initialPageParam: 1,
    getNextPageParam: (last) =>
      last.more && last.page < LAST_PAGE ? last.page + 1 : undefined,
    // Read when opened, and then only when the reader asks.
    staleTime: "static",
    gcTime: 0,
    retry: false,
  });
  /** The open version, with the page's checksum of the moment it opened. */
  const [shown, setShown] = useState<{
    row: PageVersionRow;
    checksum: string;
    opener: HTMLElement;
  } | null>(null);
  const [said, setSaid] = useState("");
  const list = useRef<HTMLUListElement>(null);
  // How many rows there were when "Show older" was pressed.
  const before = useRef<number | null>(null);

  const pages = history.data?.pages ?? [];
  const rows = distinct(pages.flatMap((entry) => entry.versions));
  const loadingOlder = history.isFetchingNextPage;
  const failedOlder = history.isFetchNextPageError;

  // The first new row takes the focus from "Show older", so the keyboard
  // goes on where the list does.
  useEffect(() => {
    if (before.current === null || loadingOlder || failedOlder) {
      return;
    }
    const at = Math.min(before.current, rows.length - 1);
    before.current = null;
    list.current?.children[at]?.querySelector("button")?.focus();
  }, [loadingOlder, failedOlder, rows.length]);

  const showOlder = () => {
    if (!history.isFetching) {
      before.current = rows.length;
      void history.fetchNextPage();
    }
  };
  const failure = history.error !== null && (
    <div className="mt-2 flex flex-col items-start gap-2">
      <ProblemNotice
        error={history.error}
        message={historyProblemText(history.error, "list")}
        className={`w-full ${PROBLEM}`}
      />
      <button
        type="button"
        className={BUTTON.secondary}
        onClick={() => {
          // This button goes away with the failure.
          toggle.current?.focus();
          if (failedOlder) {
            showOlder();
          } else {
            void history.refetch();
          }
        }}
      >
        Try again
      </button>
    </div>
  );

  const first = pages[0];
  if (first === undefined) {
    return failure || <Loading compact label="Loading the history" />;
  }
  if (!first.connected) {
    return (
      <p className="text-muted">
        This domain is not connected to GitHub, so there is no history here.
      </p>
    );
  }
  return (
    <>
      {first.newerHere === true && (
        <p className="mb-2 text-muted">
          This page has changes that are not in this history yet.
        </p>
      )}
      {first.held !== null && <p className={HELD}>{first.held}</p>}
      {/* Rendered while it is empty too: some screen readers say only what
          changes in a region they know. */}
      <p aria-live="polite" className={said === "" ? undefined : "mb-2"}>
        {said}
      </p>
      {rows.length === 0 && !history.hasNextPage && (
        <p className="text-muted">This history has no version yet.</p>
      )}
      <ul ref={list} className="-mx-2 flex flex-col">
        {rows.map((row) => (
          <li key={row.commit}>
            <button
              type="button"
              aria-haspopup="dialog"
              onClick={(event) => {
                setSaid("");
                setShown({ row, checksum, opener: event.currentTarget });
              }}
              // The rows of Explore below: a finger's height where the rail
              // stands under the page.
              className={`flex min-h-11 w-full flex-col justify-center rounded-[7px] px-2 py-1.5 text-left hover:bg-sunken lg:min-h-8 ${FOCUS_RING}`}
            >
              <span className="flex flex-wrap items-baseline gap-x-2">
                <span className="line-clamp-2 wrap-anywhere text-ink">
                  {rowNames(row)}
                </span>{" "}
                <span className={`tabular-nums ${QUIET}`}>{rowTime(row)}</span>
              </span>
              {row.message !== null && (
                <>
                  {" "}
                  <span className={`line-clamp-2 wrap-anywhere ${QUIET}`}>
                    {row.message}
                  </span>
                </>
              )}
            </button>
          </li>
        ))}
      </ul>
      {failure}
      {history.hasNextPage && !failedOlder && (
        <button
          type="button"
          // Not `disabled`: that would drop the keyboard's place.
          aria-disabled={loadingOlder}
          className={`${BUTTON.secondary} mt-2 aria-disabled:opacity-50`}
          onClick={showOlder}
        >
          {loadingOlder ? "Loading older versions" : "Show older"}
        </button>
      )}
      {shown !== null && (
        <VersionDialog
          key={shown.row.commit}
          overlay
          fallback={
            <div className="fixed inset-0 z-50 flex items-center justify-center bg-slate-900/40">
              <p className="rounded border border-slate-200 bg-white px-4 py-2 text-sm text-slate-600 shadow-xl dark:border-slate-700 dark:bg-slate-900 dark:text-slate-300">
                Opening the version
              </p>
            </div>
          }
          domain={domain}
          page={page}
          row={shown.row}
          when={rowTime(shown.row)}
          names={rowNames(shown.row)}
          older={
            rows.at(-1)?.commit !== shown.row.commit
              ? "listed"
              : pages.at(-1)?.more === true
                ? "unknown"
                : "none"
          }
          checksum={shown.checksum}
          mayEdit={mayEdit}
          saves={saves}
          newerHere={first.newerHere}
          returnFocusTo={shown.opener}
          fallbackFocus={toggle}
          onClose={() => {
            setShown(null);
          }}
          onDone={(outcome) => {
            setShown(null);
            if (outcome !== "reload") {
              setSaid(restoredWords(saves, outcome.room));
            }
            onChanged();
            void history.refetch();
          }}
        />
      )}
    </>
  );
}

function rowTime(row: PageVersionRow): string {
  return row.at === null ? "No date" : formatInstant(row.at);
}

function rowNames(row: PageVersionRow): string {
  if (row.serverBackup) {
    return "Server backup";
  }
  return row.authors.length === 0 ? "Someone" : row.authors.join(", ");
}

function restoredWords(
  saves: HistorySectionProps["saves"],
  room: "conflict" | "waiting" | null,
): string {
  const done =
    saves === "edit"
      ? "The page has the old text again."
      : "Your draft has the old text now.";
  return room === null
    ? done
    : `${done} Somebody has unsaved text in the editor. It is not lost, the editor asks which text to keep.`;
}
