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

import { useQuery, useQueryClient } from "@tanstack/react-query";
import type { ReactElement } from "react";
import { useEffect, useId, useRef, useState } from "react";

import { ApiProblem } from "../api/client";
import {
  fetchTakeoverPreview,
  takeoverKey,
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
import { TakeoverFailure } from "./TakeoverFailure";
import { TakeoverPreview } from "./TakeoverPreview";
import { TakeoverStep, workingLabel } from "./TakeoverStep";
import { BUTTON } from "./primitives";
import { refreshAfterWrite } from "../query/refreshAfterWrite";
import { useReflectionTakeover } from "./useReflectionTakeover";
import type { TakeoverAct } from "./useReflectionTakeover";
import { useTakeoverFocus } from "./useTakeoverFocus";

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
  const { takeover, error, busy, problem, run, start, clearProblem } =
    useReflectionTakeover(domain, capabilities.canAdminister);
  const queryClient = useQueryClient();
  // What the open question asks about; null while none is open.
  const [asked, setAsked] = useState<TakeoverMode | null>(null);
  const confirming = asked !== null;
  const headingId = useId();
  const problemId = useId();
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
  // itself when the control comes back. One whose button now does something
  // else is closed too: its text and the typed name were for the other thing.
  if (confirming && (!offered || reason !== undefined || asked !== mode)) {
    setAsked(null);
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
  const checked = check.isFetching ? undefined : check.data;
  // The preview can know of a new home before the status does. It is then no
  // answer to this question, and the status that is read again closes it.
  const otherMode =
    confirming && checked !== undefined && checked.mode !== asked;
  const preview = otherMode ? undefined : checked;
  useEffect(() => {
    if (otherMode) {
      void refreshAfterWrite(queryClient, { queryKey: takeoverKey(domain) });
    }
  }, [domain, otherMode, queryClient]);

  const {
    area,
    step: stepBlock,
    onBlur,
    pressed,
  } = useTakeoverFocus(takeover, problem);
  function press(act: Exclude<TakeoverAct, "start">) {
    pressed();
    run(act);
  }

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

  // Both sides must agree on the home before the pages here are replaced.
  const elsewhere =
    preview?.mode === "restore" &&
    preview.home !== null &&
    preview.home !== preview.newHome
      ? `On GitHub, the home of this Reflection is ${preview.home} and not this server. Sync or share this domain first, so that both name the same home.`
      : undefined;
  const startFailed = problem?.act === "start" ? problem : null;
  return (
    <section
      ref={area}
      onBlur={onBlur}
      aria-labelledby={headingId}
      // A new part of the zone: more space above its heading than below.
      className="mt-4 flex flex-col gap-3"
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
          press("cancel");
        }}
        onResolve={held ? press : undefined}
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
              setAsked(next ? mode : null);
            }}
            confirmBlockedReason={
              preview !== undefined
                ? elsewhere
                : check.isFetching || otherMode
                  ? "The backup is still being checked."
                  : "The backup could not be checked."
            }
            details={
              <div className="flex flex-col gap-3 py-2">
                <p
                  ref={checkLine}
                  role="status"
                  tabIndex={-1}
                  className="text-sm wrap-anywhere outline-none"
                >
                  {preview !== undefined
                    ? (elsewhere ?? "The backup is checked. This will happen:")
                    : check.isFetching || otherMode
                      ? "Checking the backup on GitHub. This can take a while."
                      : "The backup could not be checked."}
                </p>
                {preview !== undefined && elsewhere === undefined && (
                  <TakeoverPreview preview={preview} />
                )}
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
              if (preview !== undefined) {
                pressed();
                start({ mode: preview.mode, home: preview.home });
              }
            }}
          />
          <p
            role="status"
            className="text-caption text-slate-500 dark:text-slate-400"
          >
            {busy === "start"
              ? "The server checks the backup before it starts. This can take a while."
              : // The open question says it in full, right above.
                confirming
                ? ""
                : (reason ?? WORDS[mode].does)}
          </p>
          {startFailed !== null && (
            <TakeoverFailure id={problemId} problem={startFailed} />
          )}
        </div>
      )}
    </section>
  );
}
