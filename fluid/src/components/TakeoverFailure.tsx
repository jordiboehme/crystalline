/**
 * A press of a takeover that failed, for beside the control it belongs to.
 *
 * A refusal is the server's own sentence. A press whose answer never arrived
 * may have worked, so it is not called a failure: the text says what is known
 * and what the page does about it.
 */

import type { ReactElement } from "react";

import { problemDetail } from "../api/client";
import { PROBLEM_BOX, ProblemNotice } from "./ProblemNotice";
import type { TakeoverProblem } from "./useReflectionTakeover";

const OPEN_BOX =
  "rounded bg-amber-100 px-3 py-2 text-sm text-amber-800 dark:bg-amber-950 dark:text-amber-300";

export function TakeoverFailure({
  id,
  problem,
}: {
  /** What the pressed control names in its `aria-describedby`. */
  id: string;
  problem: TakeoverProblem;
}): ReactElement {
  const says = sentence(problem);
  return (
    <div>
      <ProblemNotice
        error={problem.error}
        message={says}
        className={problem.outcome === "refused" ? PROBLEM_BOX : OPEN_BOX}
      />
      <span id={id} hidden>
        {says}
      </span>
    </div>
  );
}

function sentence(problem: TakeoverProblem): string {
  switch (problem.outcome) {
    case "refused":
      return problemDetail(problem.error);
    case "looking":
      return "The answer of the server did not arrive, so it is not known yet whether this worked. This page keeps looking.";
    case "lost":
      return "The answer of the server did not arrive, and nothing has changed since then. You can try again.";
    case "unread":
      return "The answer of the server did not arrive, and the server could not be asked whether this worked. Look again when it answers.";
  }
}
