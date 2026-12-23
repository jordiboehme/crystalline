/**
 * A press of a takeover that failed, for beside the control it belongs to.
 *
 * A refusal is the server's own sentence. A press whose answer never arrived
 * may have worked, so it is not called a failure: the text says what is known
 * and what the page does about it.
 */

import type { ReactElement } from "react";

import { PROBLEM_BOX, ProblemNotice } from "./ProblemNotice";
import { failureText } from "./takeoverWords";
import type { TakeoverProblem } from "./useReflectionTakeover";

const OPEN_BOX =
  "rounded bg-amber-100 px-3 py-2 text-sm text-amber-800 dark:bg-amber-950 dark:text-amber-300";

export function TakeoverFailure({
  id,
  problem,
  alert = true,
}: {
  /** What the pressed control names in its `aria-describedby`. */
  id: string;
  problem: TakeoverProblem;
  /** False where the page has said it already. */
  alert?: boolean;
}): ReactElement {
  const says = failureText(problem);
  return (
    <div>
      <ProblemNotice
        error={problem.error}
        message={says}
        alert={alert}
        className={problem.outcome === "refused" ? PROBLEM_BOX : OPEN_BOX}
      />
      <span id={id} hidden>
        {says}
      </span>
    </div>
  );
}
