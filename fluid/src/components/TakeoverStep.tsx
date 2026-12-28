/**
 * Where the takeover of one domain's Reflection stands, in words, with what
 * the reader can do about it: cancel while it waits, or settle a backup that
 * is on hold.
 *
 * It draws what it is given and asks nothing, so one page can hold many. The
 * sentence sits in a status region that stays mounted from step to step,
 * which is how a screen reader hears of the next one. `ref` is the whole
 * block, for a caller that has to put the focus somewhere when the pressed
 * control is gone.
 */

import type { ReactElement, Ref } from "react";
import { useId } from "react";

import type { HomeKind } from "../api/homeMoves";
import { takeoverRuns } from "../api/reflectionTakeover";
import type {
  ReflectionTakeover,
  TakeoverChoice,
} from "../api/reflectionTakeover";
import { formatInstant, isWebAddress } from "../format";
import { DestructiveAction } from "./DestructiveAction";
import { TakeoverFailure } from "./TakeoverFailure";
import { PathText } from "./PathText";
import { BUTTON, Chip, FOCUS_RING } from "./primitives";
import { stepWords } from "./takeoverWords";
import type { TakeoverAct, TakeoverProblem } from "./useReflectionTakeover";

const SHUT =
  "aria-disabled:cursor-default aria-disabled:opacity-50 aria-disabled:hover:bg-transparent dark:aria-disabled:hover:bg-transparent";

const LINK = `rounded underline underline-offset-[3px] hover:no-underline ${FOCUS_RING}`;

const AGAIN = {
  label: "Restore again",
  does: "Replaces the pages here with the backup on GitHub. The pages here are set aside, not deleted.",
};

const KEEP = {
  label: "Keep this server's copy",
  does: "Keeps the pages here. The next backup writes them to GitHub and removes every page there that this server does not have. The branch history keeps the old backup.",
  asks: "The next backup removes every page from the backup on GitHub that is not here. If this server has no pages, it removes all of them.",
};

/** A pressed button says that it works, in front of the same name. */
// eslint-disable-next-line react-refresh/only-export-components
export function workingLabel(label: string, working: boolean): string {
  return working ? `${label} (working...)` : label;
}

export function TakeoverStep({
  domain,
  takeover,
  kind = "reflection",
  busy = null,
  problem = null,
  disabledReason,
  onCancel,
  onResolve,
  announce = true,
  ref,
}: {
  domain: string;
  takeover: ReflectionTakeover;
  /** Which home moves. */
  kind?: HomeKind;
  /** What was pressed and has not answered yet. */
  busy?: TakeoverAct | null;
  /** The last failed press; a failed start is the caller's to show. */
  problem?: TakeoverProblem | null;
  /** Why the two choices cannot be pressed now. */
  disabledReason?: string | undefined;
  /** Left out, no Cancel is offered. */
  onCancel?: (() => void) | undefined;
  /** Left out, the choices are not offered. */
  onResolve?: ((choice: TakeoverChoice) => void) | undefined;
  /** False where the closed row announces the step. */
  announce?: boolean;
  ref?: Ref<HTMLDivElement>;
}): ReactElement | null {
  const id = useId();
  if (takeover.step === "none") {
    return null;
  }
  const { chip, variant, says } = stepWords(takeover.step, kind);
  const runs = takeoverRuns(takeover.step);
  const failed = problem !== null && problem.act !== "start" ? problem : null;
  const failedId = (act: TakeoverAct) =>
    failed?.act === act ? `${id}-problem` : null;
  const choosing = takeover.step === "backup_held" && onResolve !== undefined;
  return (
    <div
      ref={ref}
      role="group"
      aria-label={
        kind === "evolve"
          ? `Move of the evolve home of ${domain}`
          : `Reflection takeover of ${domain}`
      }
      tabIndex={-1}
      className={`flex flex-col gap-3 rounded bg-slate-50 px-3 py-2 text-sm text-slate-700 dark:bg-slate-900 dark:text-slate-300 ${FOCUS_RING}`}
    >
      <div
        role={announce ? "status" : undefined}
        className="flex flex-col items-start gap-1"
      >
        <Chip variant={variant}>{chip}</Chip>
        <p>{says}</p>
        {takeover.lastError !== null && (
          <p className="wrap-anywhere text-amber-800 dark:text-amber-300">
            {`${runs ? "Not done yet. " : ""}Reason: ${takeover.lastError}`}
          </p>
        )}
      </div>

      {takeover.step === "waiting_merge" &&
        takeover.number !== null &&
        (takeover.url !== null && isWebAddress(takeover.url) ? (
          <a
            href={takeover.url}
            target="_blank"
            rel="noopener noreferrer"
            className={`self-start ${LINK}`}
          >
            {`Pull request #${String(takeover.number)}`}
          </a>
        ) : (
          <p>{`Pull request #${String(takeover.number)}`}</p>
        ))}
      {runs && takeover.nextTry !== null && (
        <p className="tabular-nums">
          {`${takeover.lastError === null ? "Next look at GitHub" : "Next try"}: ${formatInstant(takeover.nextTry)}`}
        </p>
      )}
      <Facts takeover={takeover} />

      {choosing && <p>Choose which one to keep.</p>}
      {choosing && disabledReason !== undefined && (
        <p id={`${id}-shut`}>{disabledReason}</p>
      )}
      {choosing && (
        <ul className="flex flex-col gap-3">
          <li className="flex flex-col items-start gap-1">
            <button
              type="button"
              aria-describedby={ids(
                `${id}-again`,
                disabledReason !== undefined ? `${id}-shut` : null,
                failedId("restore_again"),
              )}
              aria-disabled={busy !== null || disabledReason !== undefined}
              onClick={() => {
                if (busy === null && disabledReason === undefined) {
                  onResolve("restore_again");
                }
              }}
              className={`${BUTTON.secondary} ${SHUT}`}
            >
              {workingLabel(AGAIN.label, busy === "restore_again")}
            </button>
            <p id={`${id}-again`}>{AGAIN.does}</p>
          </li>
          <li className="flex flex-col gap-1">
            <DestructiveAction
              label={workingLabel(KEEP.label, busy === "keep_here")}
              confirmLabel="Confirm replacing the backup"
              keepLabel="Cancel"
              pending={busy !== null}
              disabledReason={disabledReason}
              describedBy={ids(`${id}-keep`, failedId("keep_here"))}
              requireMatch={domain}
              details={<p>{KEEP.asks}</p>}
              onConfirm={() => {
                onResolve("keep_here");
              }}
            />
            <p id={`${id}-keep`}>{KEEP.does}</p>
          </li>
        </ul>
      )}
      {takeover.canCancel && onCancel !== undefined && (
        <button
          type="button"
          aria-describedby={ids(failedId("cancel"))}
          aria-disabled={busy !== null}
          onClick={() => {
            if (busy === null) {
              onCancel();
            }
          }}
          className={`self-start ${BUTTON.secondary} ${SHUT}`}
        >
          {workingLabel("Cancel", busy === "cancel")}
        </button>
      )}
      {failed !== null && (
        <TakeoverFailure id={`${id}-problem`} problem={failed} />
      )}
    </div>
  );
}

function ids(...parts: (string | null)[]): string | undefined {
  const named = parts.filter((part) => part !== null);
  return named.length > 0 ? named.join(" ") : undefined;
}

/** What a finished restore left: how much, when, and where the old folder is. */
function Facts({
  takeover,
}: {
  takeover: ReflectionTakeover;
}): ReactElement | null {
  const rows: [string, string][] = [];
  if (takeover.step === "done" && takeover.finishedAt !== null) {
    rows.push(["Files restored", String(takeover.files)]);
    rows.push(["Finished", formatInstant(takeover.finishedAt)]);
  }
  if (takeover.setAside !== null) {
    rows.push(["Old folder on the server", takeover.setAside]);
  }
  if (rows.length === 0) {
    return null;
  }
  return (
    <dl className="grid grid-cols-1 gap-x-4 gap-y-1 sm:grid-cols-[max-content_minmax(0,1fr)]">
      {rows.map(([label, value]) => (
        <div key={label} className="contents">
          <dt className="text-slate-500 dark:text-slate-400">{label}</dt>
          <dd className="wrap-anywhere tabular-nums">
            <PathText path={value} />
          </dd>
        </div>
      ))}
    </dl>
  );
}
