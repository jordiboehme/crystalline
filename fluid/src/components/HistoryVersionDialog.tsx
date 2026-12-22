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
import { ProblemNotice } from "./ProblemNotice";

const MergeView = lazyPart<MergeViewProps>(() =>
  import("./MergeView").then((module) => ({ default: module.MergeView })),
);

const PANE = "min-h-32 flex-1 overflow-auto rounded border border-hair";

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
  /** Whether the page has text that is not on GitHub. */
  newerHere: boolean;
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
  const [asking, setAsking] = useState(false);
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
  // A running restore cannot be taken back, and its answer is said here.
  const close = () => {
    if (!restore.isPending) onClose();
  };
  const offer = useRef<HTMLButtonElement>(null);
  // Cancel brings the button back, and the focus with it.
  const cancelled = useRef(false);
  useEffect(() => {
    if (!asking && cancelled.current) {
      cancelled.current = false;
      offer.current?.focus();
    }
  }, [asking]);

  return (
    <Dialog.Root
      open
      onOpenChange={(open) => {
        if (!open) close();
      }}
    >
      <Dialog.Portal>
        <Dialog.Overlay className="fixed inset-0 z-50 bg-slate-900/40" />
        <Dialog.Content
          onCloseAutoFocus={(event) => {
            event.preventDefault();
            (returnFocusTo.isConnected
              ? returnFocusTo
              : fallbackFocus.current
            )?.focus();
          }}
          className="fixed top-1/2 left-1/2 z-50 flex max-h-[calc(100dvh-2rem)] w-[min(64rem,calc(100vw-2rem))] -translate-x-1/2 -translate-y-1/2 flex-col gap-3 overflow-y-auto rounded border border-slate-200 bg-white p-4 shadow-xl dark:border-slate-700 dark:bg-slate-900"
        >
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
              <p className="text-caption wrap-anywhere text-muted">
                {row.message}
              </p>
            )}
          </div>
          {version.data !== undefined ? (
            <VersionText version={version.data} older={older} />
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
            <Loading compact label="Loading the version" />
          )}
          {reload !== null ? (
            <ProblemNotice error={restore.error ?? ""} message={reload} />
          ) : (
            asking && (
              <Question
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
                  setAsking(false);
                }}
              />
            )
          )}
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
                mayEdit &&
                !asking && (
                  <button
                    ref={offer}
                    type="button"
                    className={BUTTON.secondary}
                    onClick={() => {
                      setAsking(true);
                    }}
                  >
                    Restore this version
                  </button>
                )
              )}
              <button
                type="button"
                aria-disabled={restore.isPending}
                className={`${BUTTON.secondary} aria-disabled:opacity-50`}
                onClick={close}
              >
                Close
              </button>
            </div>
          </div>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}

/** The counts, the writer and the two views of a version that was read. */
function VersionText({
  version,
  older,
}: {
  version: PageVersion;
  older: VersionDialogProps["older"];
}): ReactElement {
  const { text, before, added, removed, writer, note } = version;
  const [full, setFull] = useState(false);
  const facts = [
    before !== null && added !== null && removed !== null
      ? `${plural(added, "line", "lines")} added, ${plural(removed, "line", "lines")} removed`
      : null,
    text !== null && before === null && note === null
      ? NOTHING_BEFORE[older]
      : null,
    note,
    writer === null ? null : `Written by ${writer}`,
  ].filter((fact) => fact !== null);
  return (
    <>
      <div className="flex flex-wrap items-center gap-x-4 gap-y-2 text-sm text-ink-3">
        {before !== null && text !== null && (
          <div role="group" aria-label="View" className="flex gap-1">
            {[false, true].map((whole) => (
              <button
                key={String(whole)}
                type="button"
                aria-pressed={full === whole}
                className={full === whole ? TOGGLE.on : TOGGLE.off}
                onClick={() => {
                  setFull(whole);
                }}
              >
                {whole ? "Full text" : "Changes"}
              </button>
            ))}
          </div>
        )}
        {facts.map((fact) => (
          <p key={fact}>{fact}</p>
        ))}
      </div>
      {text === null ? null : before === null || full ? (
        <pre
          role="region"
          aria-label="Text of this version"
          // Reachable by keyboard, so a long text scrolls without a mouse.
          tabIndex={0}
          className={`${PANE} bg-sunken p-3 font-mono text-sm break-words whitespace-pre-wrap text-ink ${FOCUS_RING}`}
        >
          {text}
        </pre>
      ) : text === before ? (
        <p className="text-sm">
          The text is the same as in the version before.
        </p>
      ) : (
        <MergeView
          layout="unified"
          base={before}
          current={text}
          label="Changes in this version"
          className={PANE}
          fallback={<Loading compact label="Loading the changes" />}
        />
      )}
    </>
  );
}

/** The one question before a restore. */
function Question({
  saves,
  newerHere,
  pending,
  error,
  onYes,
  onNo,
}: {
  saves: VersionDialogProps["saves"];
  newerHere: boolean;
  pending: boolean;
  error: Error | null;
  onYes: () => void;
  onNo: () => void;
}): ReactNode {
  const id = useId();
  const yes = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    yes.current?.focus();
  }, []);
  return (
    <div
      role="group"
      aria-labelledby={id}
      className="flex flex-col gap-2 rounded border border-hair p-3 text-sm"
    >
      <p id={id} className="font-semibold">
        Restore this version?
      </p>
      <p>
        {WHAT_HAPPENS[saves]} Nothing is removed from the history.
        {newerHere &&
          " The text the page has now is not on GitHub yet, so this history does not keep it."}
      </p>
      {error !== null && (
        <ProblemNotice
          error={error}
          message={historyProblemText(error, "version")}
        />
      )}
      <div className="flex flex-wrap gap-2">
        <button
          ref={yes}
          type="button"
          // Not `disabled`: that would drop the keyboard's place.
          aria-disabled={pending}
          className={`${BUTTON.primary} aria-disabled:opacity-50`}
          onClick={() => {
            if (!pending) onYes();
          }}
        >
          {pending ? "Restoring" : "Yes, restore it"}
        </button>
        <button
          type="button"
          aria-disabled={pending}
          className={`${BUTTON.secondary} aria-disabled:opacity-50`}
          onClick={() => {
            if (!pending) onNo();
          }}
        >
          Cancel
        </button>
      </div>
    </div>
  );
}

/** What a version with no text before it says. */
const NOTHING_BEFORE = {
  none: "This is the first version of the page.",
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
