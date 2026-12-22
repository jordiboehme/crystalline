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

import { problemDetail } from "../api/client";
import { takeoverRuns } from "../api/reflectionTakeover";
import type {
  ReflectionTakeover,
  TakeoverChoice,
} from "../api/reflectionTakeover";
import { formatInstant, isWebAddress } from "../format";
import { ProblemNotice } from "./ProblemNotice";
import { BUTTON, Chip, FOCUS_RING } from "./primitives";
import type { ChipVariant } from "./primitives";
import type { TakeoverAct, TakeoverProblem } from "./useReflectionTakeover";

const SHUT =
  "aria-disabled:cursor-default aria-disabled:opacity-50 aria-disabled:hover:bg-transparent dark:aria-disabled:hover:bg-transparent";

const LINK = `rounded underline underline-offset-[3px] hover:no-underline ${FOCUS_RING}`;

const CHOICES: readonly {
  choice: TakeoverChoice;
  label: string;
  does: string;
}[] = [
  {
    choice: "restore_again",
    label: "Restore again",
    does: "Replaces the pages here with the backup on GitHub. The pages here are set aside, not deleted.",
  },
  {
    choice: "keep_here",
    label: "Keep this server's copy",
    does: "Keeps the pages here. The next backup writes them over the backup on GitHub, and the branch history keeps the old one.",
  },
];

/** A pressed button says that it works, in front of the same name. */
// eslint-disable-next-line react-refresh/only-export-components
export function workingLabel(label: string, working: boolean): string {
  return working ? `${label} (working...)` : label;
}

function face(takeover: ReflectionTakeover): {
  chip: string;
  variant: ChipVariant;
  says: string;
} {
  switch (takeover.step) {
    case "changing_home":
      return {
        chip: "Changing the home",
        variant: "accent",
        says: "The server writes the new home to GitHub.",
      };
    case "waiting_merge":
      return {
        chip: "Waiting for the merge",
        variant: "caution",
        says: "The new home is in a pull request. The restore starts after the merge.",
      };
    case "restoring":
      return {
        chip: "Restoring",
        variant: "accent",
        says: "The Reflection comes back from GitHub. Nobody can change its pages until this is done.",
      };
    case "done":
      return {
        chip: "Done",
        variant: "positive",
        says: "The Reflection is on this server.",
      };
    case "declined":
      return {
        chip: "Ended",
        variant: "neutral",
        says: "The last takeover ended. Nothing was replaced.",
      };
    case "backup_held":
      return {
        chip: "Backup on hold",
        variant: "caution",
        says: "This server does not back up its Reflection now. The backup on GitHub is a different one: another server changed it, or the restore was stopped. Choose which one to keep.",
      };
    default:
      return {
        chip: "Not known",
        variant: "danger",
        says: "The server cannot read how the last takeover ended.",
      };
  }
}

export function TakeoverStep({
  domain,
  takeover,
  busy = null,
  problem = null,
  disabledReason,
  onCancel,
  onResolve,
  ref,
}: {
  domain: string;
  takeover: ReflectionTakeover;
  /** What was pressed and has not answered yet. */
  busy?: TakeoverAct | null;
  /** The last failed press; a failed start is the caller's to show. */
  problem?: TakeoverProblem | null;
  /** Why the two choices cannot be pressed now. */
  disabledReason?: string | undefined;
  /** Left out, no Cancel is offered. */
  onCancel?: () => void;
  /** Left out, the choices are not offered. */
  onResolve?: ((choice: TakeoverChoice) => void) | undefined;
  ref?: Ref<HTMLDivElement>;
}): ReactElement | null {
  const id = useId();
  if (takeover.step === "none") {
    return null;
  }
  const { chip, variant, says } = face(takeover);
  const runs = takeoverRuns(takeover.step);
  const failed = problem !== null && problem.act !== "start" ? problem : null;
  const failedId = (act: TakeoverAct) =>
    failed?.act === act ? `${id}-problem` : null;
  const choosing = takeover.step === "backup_held" && onResolve !== undefined;
  return (
    <div
      ref={ref}
      role="group"
      aria-label={`Reflection takeover of ${domain}`}
      tabIndex={-1}
      className={`flex flex-col gap-3 rounded bg-slate-50 px-3 py-2 text-sm text-slate-700 dark:bg-slate-900 dark:text-slate-300 ${FOCUS_RING}`}
    >
      <div role="status" className="flex flex-col items-start gap-1">
        <Chip variant={variant}>{chip}</Chip>
        <p>{says}</p>
        {takeover.lastError !== null && (
          <p className="rounded bg-amber-100 px-3 py-2 wrap-anywhere text-amber-800 dark:bg-amber-950 dark:text-amber-300">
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

      {choosing && disabledReason !== undefined && (
        <p id={`${id}-shut`}>{disabledReason}</p>
      )}
      {choosing && (
        <ul className="flex flex-col gap-3">
          {CHOICES.map(({ choice, label, does }) => (
            <li key={choice} className="flex flex-col items-start gap-1">
              <button
                type="button"
                aria-describedby={ids(
                  `${id}-${choice}`,
                  disabledReason !== undefined ? `${id}-shut` : null,
                  failedId(choice),
                )}
                aria-disabled={busy !== null || disabledReason !== undefined}
                onClick={() => {
                  if (busy === null && disabledReason === undefined) {
                    onResolve(choice);
                  }
                }}
                className={`${BUTTON.secondary} ${SHUT}`}
              >
                {workingLabel(label, busy === choice)}
              </button>
              <p id={`${id}-${choice}`}>{does}</p>
            </li>
          ))}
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
        <>
          <ProblemNotice error={failed.error} />
          <span id={`${id}-problem`} hidden>
            {problemDetail(failed.error)}
          </span>
        </>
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
          <dd className="wrap-anywhere tabular-nums">{value}</dd>
        </div>
      ))}
    </dl>
  );
}
