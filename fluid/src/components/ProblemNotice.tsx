/**
 * An error as a person can report it: the message, a small line with the
 * status, the request, the time and the request id, and a "Copy details"
 * button that puts those facts on the clipboard as plain text.
 *
 * The message alone is the alert, so a screen reader hears the sentence and
 * not a button name; the line and the button sit beside it in the same box.
 * A copy confirms in a polite live region that is in the document from the
 * start and empties itself (`useSaid`). It is not a `status` role, because
 * several screens already hold a status line and look for one.
 */

import { problemDetail } from "../api/client";
import { problemLine, problemReport } from "../api/problemReport";
import { FOCUS_RING } from "./primitives";
import { useSaid } from "./useSaid";

/** The look most screens give a failure. */
export const PROBLEM_BOX =
  "rounded bg-red-50 px-3 py-2 text-sm text-red-800 dark:bg-red-950 dark:text-red-200";

export function ProblemNotice({
  error,
  className = PROBLEM_BOX,
}: {
  error: Error;
  /** The box's classes; the message keeps the box's own text style. */
  className?: string;
}) {
  return (
    <div className={className}>
      <p role="alert">{problemDetail(error)}</p>
      <ProblemDetails error={error} />
    </div>
  );
}

/**
 * The details line and the copy button on their own, for a surface that
 * prints the message in its own words (the server-down screen, the page that
 * stopped working).
 */
export function ProblemDetails({ error }: { error: Error }) {
  const [said, say] = useSaid();
  return (
    <div className="mt-1 flex flex-wrap items-baseline gap-x-3 gap-y-1 text-xs">
      <span className="font-mono opacity-90">{problemLine(error)}</span>
      <button
        type="button"
        onClick={() => {
          copyReport(problemReport(error), say);
        }}
        className={`rounded underline underline-offset-2 hover:no-underline ${FOCUS_RING}`}
      >
        Copy details
      </button>
      <span aria-live="polite">{said}</span>
    </div>
  );
}

/**
 * Copy and say how it went. A browser without a clipboard (an insecure
 * context has none) throws on the read itself, so the call is guarded.
 */
function copyReport(text: string, say: (text: string) => void): void {
  try {
    void navigator.clipboard.writeText(text).then(
      () => {
        say("Copied");
      },
      () => {
        say("Could not copy");
      },
    );
  } catch {
    say("Could not copy");
  }
}
