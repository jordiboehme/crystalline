/**
 * The words for one takeover, shared by the full step and the closed row of
 * the list: the chip and the sentence of a step, and the text of a press that
 * failed.
 */

import { problemDetail } from "../api/client";
import type { ReflectionTakeover } from "../api/reflectionTakeover";
import type { ChipVariant } from "./primitives";
import type { TakeoverProblem } from "./useReflectionTakeover";

export function stepWords(step: ReflectionTakeover["step"]): {
  chip: string;
  variant: ChipVariant;
  says: string;
} {
  switch (step) {
    case "changing_home":
      return {
        chip: "Changing the home",
        variant: "accent",
        says: "This server becomes the home. The change must be on GitHub and on this server before the restore starts.",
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
        says: "The last takeover or restore is finished.",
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
        says: "This server does not back up its Reflection now. The backup on GitHub is a different one: another server changed it, or the restore was stopped.",
      };
    default:
      return {
        chip: "Not known",
        variant: "danger",
        says: "The server cannot read how the last takeover ended.",
      };
  }
}

/** What is known of a press that failed: the server's own sentence, or that no
 *  answer came and what the page does about it. */
export function failureText(problem: TakeoverProblem): string {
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
