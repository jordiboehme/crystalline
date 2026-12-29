/**
 * One version of a page: what changed in it, its whole text, and bringing
 * that text back.
 *
 * The version is read when the dialog opens and not kept, so whether it can
 * be restored is always the server's answer of now. A restore is asked once,
 * in the dialog, and carries the checksum the page had when the dialog
 * opened: a page that changed since is not written.
 */

import { useMutation, useQuery } from "@tanstack/react-query";
import { Dialog } from "radix-ui";
import type { ReactElement, ReactNode, RefObject } from "react";
import { useEffect, useId, useRef, useState } from "react";

import type { HistoryPage, PageVersion, PageVersionRow } from "../api/history";
import {
  fetchVersion,
  historyProblemText,
  isLostRestore,
  isStaleRestore,
  restoreVersion,
  versionKey,
} from "../api/history";
import { isWebAddress, plural } from "../format";
import { lazyPart } from "./lazyPart";
import { Loading } from "./Loading";
import type { MergeViewProps } from "./MergeView";
import { BUTTON, CHROME_LINK, FOCUS_RING, TOGGLE } from "./primitives";
import { PROBLEM_BOX, ProblemNotice } from "./ProblemNotice";
import { useKeyAnswersOnce } from "../useReturnFocus";

const MergeView = lazyPart<MergeViewProps>(() =>
  import("./MergeView").then((module) => ({ default: module.MergeView })),
);

const PANE = "overflow-auto rounded border border-hair";
/** The room of the text, also while it loads. */
const ROOM = "min-h-[min(16rem,40dvh)]";

export interface VersionDialogProps {
  domain: string;
  page: HistoryPage;
  row: PageVersionRow;
  /** The row's time and names, as the list says them. */
  when: string;
  names: string;
  /**
   * Whether the list has an older version: one is there, there is none, or
   * the older ones are not loaded.
   */
  older: "listed" | "none" | "unknown";
  /** The page's checksum when the dialog opened. */
  checksum: string;
  mayEdit: boolean;
  saves: "edit" | "draft" | "own-draft";
  /** Whether the page has text that the history does not have; null when the
   *  server does not say. */
  newerHere: boolean | null;
  /** The row, which gets the focus back. */
  returnFocusTo: HTMLElement;
  /** What gets it when the row is gone. */
  fallbackFocus: RefObject<HTMLElement | null>;
  onClose: () => void;
  /** The version was restored, or the reader wants the page read again. */
  onDone: (outcome: "reload" | { room: "conflict" | "waiting" | null }) => void;
}

export default function HistoryVersionDialog({
  domain,
  page,
  row,
  when,
  names,
  older,
  checksum,
  mayEdit,
  saves,
  newerHere,
  returnFocusTo,
  fallbackFocus,
  onClose,
  onDone,
}: VersionDialogProps): ReactElement {
  const version = useQuery({
    queryKey: versionKey(domain, page, row),
    queryFn: () => fetchVersion(domain, page, row.commit, row.page),
    staleTime: "static",
    gcTime: 0,
    retry: false,
  });
  /**
   * The question, null without one: the time of the click that asked it, and
   * the height of the dialog then. The height stays: the text gives the
   * question its room, and nothing moves.
   */
  const [asking, setAsking] = useState<{ at: number; height: number } | null>(
    null,
  );
  const dialog = useRef<HTMLDivElement>(null);
  const restore = useMutation({
    mutationFn: () =>
      restoreVersion(domain, page, row.commit, row.page, checksum),
    onSuccess: onDone,
    // A second try after a lost answer would meet the text the first saved.
    retry: false,
    // Offline it fails at once: by default it would wait for the network, and
    // the dialog with it.
    networkMode: "always",
  });
  // After these two only the page itself says what its text is.
  const reload = isStaleRestore(restore.error)
    ? "The page changed since you opened this version. Nothing was restored."
    : isLostRestore(restore.error)
      ? "It is not known whether this version was restored. Load the page again to see its text."
      : null;
  const offer = useRef<HTMLButtonElement>(null);
  // Cancel brings the button back, and the focus with it.
  const cancelled = useRef(false);
  useEffect(() => {
    if (asking === null && cancelled.current) {
      cancelled.current = false;
      offer.current?.focus();
    }
  }, [asking]);

  return (
    <Dialog.Root
      open
      onOpenChange={(open) => {
        // A running restore cannot be taken back, and its answer is said here.
        if (!open && !restore.isPending) onClose();
      }}
    >
      <Dialog.Portal>
        <Dialog.Overlay className="fixed inset-0 z-50 bg-slate-900/40" />
        <Dialog.Content
          ref={dialog}
          style={asking === null ? undefined : { height: asking.height }}
          onCloseAutoFocus={(event) => {
            event.preventDefault();
            (returnFocusTo.isConnected
              ? returnFocusTo
              : fallbackFocus.current
            )?.focus();
          }}
          className="fixed top-1/2 left-1/2 z-50 flex max-h-[calc(100dvh-2rem)] w-[min(64rem,calc(100vw-2rem))] -translate-x-1/2 -translate-y-1/2 flex-col gap-3 overflow-y-auto rounded border border-slate-200 bg-white p-4 shadow-xl dark:border-slate-700 dark:bg-slate-900"
        >
          {/* The head and the text scroll when there is little room, so the
              buttons stay in view. The edge is for the focus rings. */}
          <div className="-m-1 flex min-h-24 flex-1 flex-col gap-3 overflow-y-auto p-1">
            <div>
              <Dialog.Title className="text-lg font-semibold">
                {row.at === null
                  ? "Version without a date"
                  : `Version of ${when}`}
              </Dialog.Title>
              <Dialog.Description className="text-sm wrap-anywhere text-ink-3">
                {names}
              </Dialog.Description>
              {row.message !== null && (
                <p className="text-sm wrap-anywhere text-ink-3">
                  {row.message}
                </p>
              )}
            </div>
            {version.data !== undefined ? (
              <VersionText
                version={version.data}
                authors={row.authors}
                older={older}
                room={asking === null ? ROOM : "min-h-32"}
              />
            ) : version.error !== null ? (
              <>
                <ProblemNotice
                  error={version.error}
                  message={historyProblemText(version.error, "version")}
                />
                <div>
                  <button
                    type="button"
                    className={BUTTON.secondary}
                    onClick={() => {
                      void version.refetch();
                    }}
                  >
                    Try again
                  </button>
                </div>
              </>
            ) : (
              <div className={ROOM}>
                <Loading compact label="Loading the version" />
              </div>
            )}
          </div>
          {reload !== null && (
            <ProblemNotice error={restore.error ?? ""} message={reload} />
          )}
          {asking !== null && reload === null ? (
            <Question
              askedAt={asking.at}
              saves={saves}
              newerHere={newerHere}
              pending={restore.isPending}
              error={restore.error}
              onYes={() => {
                restore.mutate();
              }}
              onNo={() => {
                restore.reset();
                cancelled.current = true;
                setAsking(null);
              }}
            />
          ) : (
            <div className="flex flex-wrap items-center gap-2">
              {row.url !== null && isWebAddress(row.url) && (
                <a
                  href={row.url}
                  target="_blank"
                  rel="noreferrer"
                  className={`rounded text-sm underline underline-offset-[3px] ${CHROME_LINK} ${FOCUS_RING}`}
                >
                  Open the commit on GitHub
                </a>
              )}
              <div className="ml-auto flex flex-wrap items-center gap-2">
                {reload !== null ? (
                  <button
                    type="button"
                    autoFocus
                    className={BUTTON.primary}
                    onClick={() => {
                      onDone("reload");
                    }}
                  >
                    Load the page again
                  </button>
                ) : (
                  version.data?.restorable === true &&
                  mayEdit && (
                    <button
                      ref={offer}
                      type="button"
                      className={BUTTON.secondary}
                      onClick={(event) => {
                        setAsking({
                          at: event.timeStamp,
                          height: dialog.current?.offsetHeight ?? 0,
                        });
                      }}
                    >
                      Restore this version
                    </button>
                  )
                )}
                <button
                  type="button"
                  className={BUTTON.secondary}
                  onClick={onClose}
                >
                  Close
                </button>
              </div>
            </div>
          )}
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}

/** The two views of a version that was read, and what there is to say. */
function VersionText({
  version,
  authors,
  older,
  room,
}: {
  version: PageVersion;
  authors: string[];
  older: VersionDialogProps["older"];
  /** The class with the least height of the text. */
  room: string;
}): ReactElement {
  useKeyAnswersOnce();
  const { text, before, added, removed, writer, note } = version;
  const [full, setFull] = useState(false);
  const compared = before !== null && text !== null;
  const whole = full || !compared;
  const facts = [
    !whole && text !== before && added !== null && removed !== null
      ? `${plural(added, "line", "lines")} added, ${plural(removed, "line", "lines")} removed`
      : null,
    text !== null && before === null && note === null
      ? NOTHING_BEFORE[older]
      : null,
    note,
    // Of the text, not of the version: whoever saved it may be another.
    whole && writer !== null && !authors.includes(writer)
      ? `Written by ${writer}`
      : null,
  ].filter((fact) => fact !== null);
  return (
    <>
      <div className="flex flex-wrap items-center gap-x-4 gap-y-2 text-sm text-ink-3">
        {compared && (
          <div role="group" aria-label="View" className="flex gap-1">
            {[false, true].map((is) => (
              <button
                key={String(is)}
                type="button"
                aria-pressed={full === is}
                className={full === is ? TOGGLE.on : TOGGLE.off}
                onClick={() => {
                  setFull(is);
                }}
              >
                {is ? "Full text" : "Changes"}
              </button>
            ))}
          </div>
        )}
        {/* A line of its own on a phone, kept while it is empty. */}
        <div className="flex min-h-5 w-full flex-wrap gap-x-4 sm:w-auto">
          {facts.map((fact) => (
            <p key={fact}>{fact}</p>
          ))}
        </div>
      </div>
      {text !== null && (
        <div className={`relative flex flex-1 flex-col ${room}`}>
          {compared && (
            // Kept in its place under the full text, so the dialog keeps its
            // height and the changes their scroll position.
            <div
              className="flex min-h-0 flex-1 flex-col"
              style={{ visibility: full ? "hidden" : undefined }}
            >
              {text === before ? (
                <p className="text-sm">
                  The text is the same as in the version before.
                </p>
              ) : (
                <MergeView
                  layout="unified"
                  base={before}
                  current={text}
                  label="Changes in this version"
                  atFirstChange
                  className={`min-h-0 flex-1 ${PANE}`}
                  fallback={<Loading compact label="Loading the changes" />}
                />
              )}
            </div>
          )}
          {whole && (
            <pre
              role="region"
              aria-label="Text of this version"
              // Reachable by keyboard, so a long text scrolls without a mouse.
              tabIndex={0}
              className={`${compared ? "absolute inset-0" : "min-h-0 flex-1"} ${PANE} bg-sunken p-3 font-mono text-sm break-words whitespace-pre-wrap text-ink ${FOCUS_RING}`}
            >
              {text}
            </pre>
          )}
        </div>
      )}
    </>
  );
}

/** So long the question takes no yes: nobody has read it yet. */
const UNREAD_MS = 500;

/** The one question before a restore, in the place of the dialog's buttons. */
function Question({
  askedAt,
  saves,
  newerHere,
  pending,
  error,
  onYes,
  onNo,
}: {
  /** The time stamp of the click that asked. */
  askedAt: number;
  saves: VersionDialogProps["saves"];
  newerHere: boolean | null;
  pending: boolean;
  error: Error | null;
  onYes: () => void;
  onNo: () => void;
}): ReactNode {
  const id = useId();
  const what = useId();
  const yes = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    yes.current?.focus();
  }, []);
  return (
    <div
      role="group"
      aria-labelledby={id}
      aria-describedby={what}
      className="flex flex-wrap items-end gap-x-4 gap-y-3 text-sm"
    >
      <div className="min-w-0 flex-1 basis-72">
        <p id={id} className="font-semibold">
          Restore this version?
        </p>
        <p id={what} className="text-ink-3">
          {WHAT_HAPPENS[saves]} Nothing is removed from the history.
          {newerHere === null &&
            " The text the page has now may not be in this history yet. Copy it first if you want to keep it."}
          {newerHere === true &&
            " The text the page has now is not in this history yet, so you cannot bring it back from here."}
        </p>
        {error !== null && (
          <ProblemNotice
            error={error}
            message={historyProblemText(error, "version")}
            className={`mt-2 ${PROBLEM_BOX}`}
          />
        )}
      </div>
      <div className="ml-auto flex gap-2">
        <button
          type="button"
          // Not `disabled`: that would drop the keyboard's place.
          aria-disabled={pending}
          className={`${BUTTON.secondary} aria-disabled:opacity-50`}
          onClick={() => {
            if (!pending) onNo();
          }}
        >
          Cancel
        </button>
        <button
          ref={yes}
          type="button"
          aria-disabled={pending}
          className={`${BUTTON.primary} aria-disabled:opacity-50`}
          // This button lies where the one that asked was and has the focus,
          // so the rest of a double click, a double tap or a held key lands
          // here. None of them is an answer.
          onKeyDown={(event) => {
            if (event.repeat) event.preventDefault();
          }}
          onClick={(event) => {
            // The time, because Safari on a phone counts every tap as a first
            // one; the count, for a system with a slow double click.
            // A time before the question tells nothing, so it stops nobody.
            // For a click without a time React gives the time of now.
            const since = event.timeStamp - askedAt;
            const unread = since >= 0 && since < UNREAD_MS;
            if (!pending && !unread && event.detail <= 1) onYes();
          }}
        >
          {pending ? "Restoring" : "Yes, restore it"}
        </button>
      </div>
    </div>
  );
}

/** What a version with no text before it says. */
const NOTHING_BEFORE = {
  none: "This is the oldest version in this history.",
  listed: "The page was not on GitHub in the version before.",
  unknown: "There is no text before this version to compare it with.",
} as const;

const WHAT_HAPPENS = {
  edit: "The old text becomes a new edit by you.",
  draft:
    "This domain has reviews: the old text becomes your draft, and others see it after a review.",
  "own-draft":
    "The old text replaces the text of your draft. Others see it after a review.",
} as const;
