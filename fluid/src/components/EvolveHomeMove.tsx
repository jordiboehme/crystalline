/**
 * Making this server the evolve home of one domain, and nothing else: the
 * danger zone's control beside the one for the Reflection, for instance
 * admins. Several domains at once are moved in Administration
 * (`MoveEvolveHomes`).
 *
 * Nothing is replaced, so there is no preview to load and no name to type. The
 * question is about the home the card shows. When that changes, it closes.
 *
 * It is drawn while another server is the evolve home or a move runs, and it
 * stays with the end of a move this page has seen.
 */

import type { ReactElement } from "react";
import { useId, useState } from "react";

import { ApiProblem } from "../api/client";
import { takeoverRuns } from "../api/reflectionTakeover";
import { useAuth } from "../auth/AuthContext";
import {
  DestructiveAction,
  READ_ONLY_REASON,
  RENAMING_REASON,
} from "./DestructiveAction";
import { ProblemNotice } from "./ProblemNotice";
import { TakeoverFailure } from "./TakeoverFailure";
import { TakeoverStep, workingLabel } from "./TakeoverStep";
import { useReflectionTakeover } from "./useReflectionTakeover";
import { useTakeoverFocus } from "./useTakeoverFocus";

export function EvolveHomeMove({
  domain,
  renaming = false,
}: {
  domain: string;
  /** Whether a rename has this domain paused. */
  renaming?: boolean;
}): ReactElement | null {
  const { capabilities } = useAuth();
  const {
    takeover: move,
    error,
    busy,
    problem,
    run,
    start,
    clearProblem,
  } = useReflectionTakeover(domain, capabilities.canAdminister, 0, "evolve");
  // The home the open question names; null while none is open.
  const [asked, setAsked] = useState<string | null>(null);
  const headingId = useId();
  const questionId = useId();
  const problemId = useId();

  const step = move?.step;
  const runs = takeoverRuns(step);
  // The other server, also while the move from it runs.
  const home = move?.mode === "take_over" ? move.oldHome : null;
  const offered = home !== null && !runs;
  const reason = capabilities.readOnly
    ? READ_ONLY_REASON
    : renaming
      ? RENAMING_REASON
      : (move?.refusal ?? undefined);
  if (asked !== null && (!offered || reason !== undefined || asked !== home)) {
    setAsked(null);
  }

  // What was here before the last answer. It decides whether the end of a move
  // is shown when no other server is the home: "declined" can be an old one
  // then, of a home that is here by now. While another home is offered, the
  // card is drawn anyway, with an old "declined" too.
  const [before, setBefore] = useState<"offered" | "ran" | null>(null);
  const at = runs ? "ran" : offered ? "offered" : before;
  if (at !== before) {
    setBefore(at);
  }
  const ended =
    (step === "done" && at !== null) || (step === "declined" && at === "ran");

  const {
    area,
    step: stepBlock,
    onBlur,
    pressed,
  } = useTakeoverFocus(move, problem);

  if (!capabilities.canAdminister) {
    return null;
  }
  if (move === undefined) {
    // No such domain is the screen's to say.
    return error === null ||
      (error instanceof ApiProblem && error.status === 404) ? null : (
      <ProblemNotice error={error} />
    );
  }
  if (!offered && !runs && !ended) {
    return null;
  }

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
        Home of the evolve loop
      </h3>
      {home !== null && (
        <p className="text-sm wrap-anywhere">{`Now: ${home}`}</p>
      )}
      <TakeoverStep
        ref={stepBlock}
        domain={domain}
        takeover={move}
        kind="evolve"
        busy={busy}
        problem={problem}
        onCancel={
          capabilities.readOnly
            ? undefined
            : () => {
                pressed();
                run("cancel");
              }
        }
      />
      {error !== null && <ProblemNotice error={error} />}
      {offered && (
        <div className="flex flex-col gap-1">
          <DestructiveAction
            label={workingLabel("Move the evolve home here", busy === "start")}
            confirmLabel="Move"
            keepLabel="Cancel"
            harmless
            pending={busy !== null}
            disabledReason={reason}
            describedBy={startFailed !== null ? problemId : undefined}
            confirmDescribedBy={questionId}
            confirming={asked !== null}
            onConfirmingChange={(next) => {
              if (next) {
                clearProblem();
              }
              setAsked(next ? home : null);
            }}
            details={
              <p id={questionId} className="py-1 text-sm wrap-anywhere">
                {`Move the evolve home of ${domain} to this server?`}
              </p>
            }
            onConfirm={() => {
              if (asked !== null) {
                pressed();
                start({ mode: "take_over", home: asked });
              }
            }}
          />
          <p
            role="status"
            className="text-caption text-slate-500 dark:text-slate-400"
          >
            {reason ??
              "After that, scheduled evolve runs of this domain run on this server. The Reflection stays where it is."}
          </p>
          {startFailed !== null && (
            <TakeoverFailure id={problemId} problem={startFailed} />
          )}
        </div>
      )}
    </section>
  );
}
