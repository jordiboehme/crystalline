/**
 * What a takeover, or a restore from GitHub, would do to one domain: the
 * homes, the backup, and the files that are set aside or stay on GitHub.
 *
 * Only the text: who loads the preview and what the reader does with it is
 * the caller's.
 */

import type { ReactElement, ReactNode } from "react";

import { setAsideCount } from "../api/reflectionTakeover";
import type { ReflectionTakeoverPreview } from "../api/reflectionTakeover";
import { formatBytes, formatInstant, plural } from "../format";
import { PathText } from "./PathText";
import { FOCUS_RING } from "./primitives";

/** A longer list is folded behind its count. */
const FILES_SHOWN = 5;

export function TakeoverPreview({
  preview,
  inRow = false,
}: {
  preview: ReflectionTakeoverPreview;
  /** In the list of several domains, whose page names this server and the
   *  note about the old one once for all. */
  inRow?: boolean;
}): ReactElement {
  const takeOver = preview.mode === "take_over";
  const setAside = setAsideCount(preview) > 0;
  return (
    <div className="flex flex-col gap-3 text-sm">
      <dl className="grid grid-cols-[max-content_minmax(0,1fr)] gap-x-4 gap-y-1">
        {inRow ? (
          <Row label="Old server">{preview.home ?? "none"}</Row>
        ) : takeOver ? (
          <>
            <Row label="Home now">{preview.home ?? "none"}</Row>
            <Row label="New home">{`${preview.newHome} (this server)`}</Row>
          </>
        ) : (
          <Row label="Home">{`${preview.newHome} (this server)`}</Row>
        )}
        <Row label="Backup">
          {`${preview.backupAt === null ? "time not known" : formatInstant(preview.backupAt)} - ${plural(preview.files, "file", "files")}`}
        </Row>
        {takeOver && <Row label="Evolve">{evolveLine(preview)}</Row>}
        <Row label="How">
          {!takeOver
            ? "the pages here go back to the backup, also pages changed since then"
            : preview.direct
              ? "commits to the connected branch, or opens a pull request if the branch refuses that; then the restore starts"
              : "opens a pull request; the restore starts after the merge"}
        </Row>
      </dl>

      {setAside ? (
        <div className="flex flex-col gap-2">
          <p className="font-medium">Set aside, not deleted:</p>
          <div className="flex flex-col gap-2 pl-4">
            <Files label="Not in the backup" files={preview.onlyHere} />
            <Files label="Different in the backup" files={preview.differs} />
          </div>
        </div>
      ) : (
        <p>No file here differs from the backup.</p>
      )}
      <Files
        heading
        label="Too large to restore, stays on GitHub"
        files={preview.tooLarge.map(
          (file) => `${file.path} (${formatBytes(file.bytes)})`,
        )}
      />

      {!inRow && takeOver && preview.home !== null && <OldServerNote />}
    </div>
  );
}

/** What a takeover asks of the old server, and what it cannot bring here. */
export function OldServerNote(): ReactElement {
  return (
    <p>
      If the old server still runs, stop it or let it pull this change. What is
      written there after its last backup does not arrive here, and neither do
      pages it holds back from the backup.
    </p>
  );
}

function evolveLine(preview: ReflectionTakeoverPreview): string {
  if (preview.evolveMoves) {
    return "moves here too";
  }
  if (preview.evolveHome === null) {
    return "has no server yet; the first scheduled run picks one";
  }
  return preview.evolveHome === preview.newHome
    ? "runs here already"
    : `stays on ${preview.evolveHome}`;
}

function Row({
  label,
  children,
}: {
  label: string;
  children: ReactNode;
}): ReactElement {
  return (
    <>
      <dt className="text-slate-500 dark:text-slate-400">{label}</dt>
      <dd className="wrap-anywhere tabular-nums">{children}</dd>
    </>
  );
}

function Files({
  label,
  files,
  heading = false,
}: {
  label: string;
  files: string[];
  /** Whether it is a group of its own rather than a part of one. */
  heading?: boolean;
}): ReactElement | null {
  if (files.length === 0) {
    return null;
  }
  const list = (
    <ul aria-label={label} className="flex flex-col gap-0.5 pl-4">
      {files.map((file) => (
        <li key={file} className="font-mono wrap-anywhere">
          <PathText path={file} />
        </li>
      ))}
    </ul>
  );
  if (files.length <= FILES_SHOWN) {
    return (
      <div className="flex flex-col gap-1">
        <p className={heading ? "font-medium" : undefined}>{`${label}:`}</p>
        {list}
      </div>
    );
  }
  return (
    <details>
      <summary
        className={`cursor-pointer rounded ${heading ? "font-medium" : ""} ${FOCUS_RING}`}
      >
        {`${label}: ${plural(files.length, "file", "files")}`}
      </summary>
      <div className="pt-1">{list}</div>
    </details>
  );
}
