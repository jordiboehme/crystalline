/**
 * The archive round trip, in a box of its own at the foot of the domain page.
 *
 * Both halves are admin-only endpoints, so the whole card is drawn under
 * `canAdminister` by the screen that mounts it - nothing here is offered to
 * somebody who would be refused at it. They sit together because they are one
 * round trip read from either end: a copy of everything in this domain, and a
 * copy written back into one.
 */

import type { ReactElement } from "react";
import { useId } from "react";

import { archiveDownloadUrl } from "../api/admin";
import { RENAMING_REASON } from "./DestructiveAction";
import { BUTTON } from "./primitives";

export function BackupCard({
  domain,
  onImport,
  canImport = true,
  renaming = false,
}: {
  domain: string;
  /** Open the import dialog, which the screen owns because its palette row opens it too. */
  onImport: (opener: HTMLElement) => void;
  /**
   * Whether this caller may write into the domain. False on a locked domain
   * or off the caller's write list: Import archive is not offered then, and
   * Download archive, a read, still is.
   */
  canImport?: boolean;
  /** Whether a rename has this domain paused, which withholds Import archive only. */
  renaming?: boolean;
}): ReactElement {
  const headingId = useId();
  const reasonId = useId();
  const disabledReason = renaming ? RENAMING_REASON : undefined;
  return (
    <section aria-labelledby={headingId} className="flex flex-col gap-4">
      <h2 id={headingId} className="text-section">
        Backup
      </h2>
      <p className="text-sm text-slate-600 dark:text-slate-400">
        A zip of every engram in this domain, as they are on disk. An import
        reads the same zip.
      </p>
      <div className="flex flex-wrap items-center gap-2">
        {/*
          An anchor rather than a button that fetches: the archive route is a
          cookie-authenticated GET, so the browser saves the file itself and
          this app never holds a whole domain in memory to hand it back.
          `download` is what makes it a save rather than a navigation into a
          zip. A read rather than a write, so it is never disabled here.
        */}
        <a
          href={archiveDownloadUrl(domain)}
          download
          className={`inline-flex items-center ${BUTTON.secondary}`}
        >
          Download archive
        </a>
        {canImport && (
          <button
            type="button"
            aria-disabled={disabledReason !== undefined}
            aria-describedby={
              disabledReason !== undefined ? reasonId : undefined
            }
            onClick={(event) => {
              if (disabledReason !== undefined) {
                return;
              }
              onImport(event.currentTarget);
            }}
            className={`${BUTTON.secondary} aria-disabled:cursor-default aria-disabled:opacity-50 aria-disabled:hover:bg-transparent dark:aria-disabled:hover:bg-transparent`}
          >
            Import archive
          </button>
        )}
        {canImport && disabledReason !== undefined && (
          <span id={reasonId} className="sr-only">
            {disabledReason}
          </span>
        )}
      </div>
    </section>
  );
}
