/**
 * Taking the Reflection over from another server, or bringing it back from
 * GitHub when its home is here already: the danger zone's control for one
 * domain, for instance admins.
 *
 * Opening the page asks GitHub nothing. Only the opened question loads the
 * preview, which downloads the backup, and it is loaded once: the numbers a
 * person reads must not change under the typed name. The name is checked here
 * and nowhere else, the server does not see it.
 *
 * Everybody else causes no request and sees nothing.
 */

import { useQuery } from "@tanstack/react-query";
import type { ReactElement } from "react";
import { useEffect, useId, useRef, useState } from "react";

import { ApiProblem, problemDetail } from "../api/client";
import {
  fetchTakeoverPreview,
  takeoverPreviewKey,
  takeoverRuns,
} from "../api/reflectionTakeover";
import type { TakeoverMode } from "../api/reflectionTakeover";
import { useAuth } from "../auth/AuthContext";
import {
  DestructiveAction,
  READ_ONLY_REASON,
  RENAMING_REASON,
} from "./DestructiveAction";
import { ProblemNotice } from "./ProblemNotice";
import { TakeoverPreview } from "./TakeoverPreview";
import { TakeoverStep, workingLabel } from "./TakeoverStep";
import { BUTTON } from "./primitives";
import { useReflectionTakeover } from "./useReflectionTakeover";

const WORDS: Record<
  TakeoverMode,
  { label: string; confirm: string; does: string }
> = {
  take_over: {
    label: "Take over the Reflection",
    confirm: "Confirm takeover",
    does: "Makes this server the home of the Reflection and brings its pages back from the backup on GitHub.",
  },
  restore: {
    label: "Restore the Reflection from GitHub",
    confirm: "Confirm restore",
    does: "Replaces the pages here with the backup on GitHub. Pages that differ are set aside, not deleted.",
  },
};

export function ReflectionTakeover({
  domain,
  renaming = false,
}: {
  domain: string;
  /** Whether a rename has this domain paused. */
  renaming?: boolean;
}): ReactElement | null {
  const { capabilities } = useAuth();
  const { takeover, error, busy, problem, run, clearProblem } =
    useReflectionTakeover(domain, capabilities.canAdminister);
  const [confirming, setConfirming] = useState(false);
  const headingId = useId();
  const problemId = useId();
  const stepBlock = useRef<HTMLDivElement>(null);
  const checkLine = useRef<HTMLParagraphElement>(null);

  const step = takeover?.step;
  const mode = takeover?.mode ?? null;
  const runs = takeoverRuns(step);
  // A backup on hold has its own two choices, one of which is a restore.
  const held = step === "backup_held" && mode === "restore";
  const reason = capabilities.readOnly
    ? READ_ONLY_REASON
    : renaming
      ? RENAMING_REASON
      : (takeover?.refusal ?? undefined);
  const offered = mode !== null && !runs && !held;
  // A question whose control went away or was shut is not asked again by
  // itself when the control comes back.
  if (confirming && (!offered || reason !== undefined)) {
    setConfirming(false);
  }

  const check = useQuery({
    queryKey: takeoverPreviewKey(domain),
    queryFn: () => fetchTakeoverPreview(domain),
    enabled: confirming && offered && reason === undefined,
    retry: false,
    gcTime: 0,
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
  });
  // An answer from an earlier question is not shown while a new one loads.
  const preview = check.isFetching ? undefined : check.data;

  // The pressed control can go away with its step. The focus is then on the
  // next step rather than at the top of the page, but only for a reader who
  // was in here.
  const inside = useRef(false);
  useEffect(() => {
    const active = document.activeElement;
    if (inside.current && (active === null || active === document.body)) {
      stepBlock.current?.focus({ preventScroll: true });
    }
  }, [step]);

  if (!capabilities.canAdminister) {
    return null;
  }
  if (takeover === undefined) {
    // No such domain is the screen's to say.
    return error === null ||
      (error instanceof ApiProblem && error.status === 404) ? null : (
      <ProblemNotice error={error} />
    );
  }
  // Without a mode there is nothing to start, but one that runs goes on, for
  // example when the Reflection was switched off meanwhile.
  if (mode === null && !runs) {
    return null;
  }

  const startFailed = problem?.act === "start" ? problem.error : null;
  return (
    <section
      aria-labelledby={headingId}
      className="flex flex-col gap-3"
      onFocus={() => {
        inside.current = true;
      }}
      onBlur={(event) => {
        const next = event.relatedTarget;
        if (next instanceof Node && !event.currentTarget.contains(next)) {
          inside.current = false;
        }
      }}
    >
      <h3 id={headingId} className="text-sm font-semibold">
        Home of the Reflection
      </h3>
      <TakeoverStep
        ref={stepBlock}
        domain={domain}
        takeover={takeover}
        busy={busy}
        problem={problem}
        disabledReason={reason}
        onCancel={() => {
          run("cancel");
        }}
        onResolve={held ? run : undefined}
      />
      {error !== null && <ProblemNotice error={error} />}
      {offered && (
        <div className="flex flex-col gap-1">
          <DestructiveAction
            label={workingLabel(WORDS[mode].label, busy === "start")}
            confirmLabel={WORDS[mode].confirm}
            pending={busy !== null}
            disabledReason={reason}
            describedBy={startFailed !== null ? problemId : undefined}
            requireMatch={domain}
            confirming={confirming}
            onConfirmingChange={(next) => {
              if (next) {
                clearProblem();
              }
              setConfirming(next);
            }}
            confirmBlockedReason={
              preview !== undefined
                ? undefined
                : check.isFetching
                  ? "The backup is still being checked."
                  : "The backup could not be checked."
            }
            details={
              <div className="flex flex-col gap-3 py-2">
                <p
                  ref={checkLine}
                  role="status"
                  tabIndex={-1}
                  className="text-sm outline-none"
                >
                  {preview !== undefined
                    ? "The backup is checked. This will happen:"
                    : check.isFetching
                      ? "Checking the backup on GitHub. This can take a while."
                      : "The backup could not be checked."}
                </p>
                {preview !== undefined && <TakeoverPreview preview={preview} />}
                {!check.isFetching && check.error !== null && (
                  <>
                    <ProblemNotice error={check.error} />
                    <button
                      type="button"
                      onClick={() => {
                        // This button goes away while the check runs.
                        checkLine.current?.focus();
                        void check.refetch();
                      }}
                      className={`self-start ${BUTTON.secondary}`}
                    >
                      Check again
                    </button>
                  </>
                )}
              </div>
            }
            onConfirm={() => {
              run("start");
            }}
          />
          <p
            role="status"
            className="text-caption text-slate-500 dark:text-slate-400"
          >
            {busy === "start"
              ? "The server checks the backup before it starts. This can take a while."
              : (reason ?? WORDS[mode].does)}
          </p>
          {startFailed !== null && (
            <>
              <ProblemNotice error={startFailed} />
              <span id={problemId} hidden>
                {problemDetail(startFailed)}
              </span>
            </>
          )}
        </div>
      )}
    </section>
  );
}
