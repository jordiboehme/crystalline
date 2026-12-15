/**
 * An error as a person can report it: the message, a small line with the
 * status, the request, the time and the request id, and a "Copy details"
 * button that puts those facts on the clipboard as plain text.
 *
 * The message alone is the alert, so a screen reader hears the sentence and
 * not a button name; the line and the button sit beside it in the same box.
 * A copy confirms in a polite live region that is in the document from the
 * start and empties itself (`useSaid`). It is not a `status` role, because
 * several screens already hold a status line and look for one. Inside a
 * dialog with a live region of its own (the share dialog) this is a second,
 * polite one, and it stays empty until Copy details is pressed.
 */

import { useMemo } from "react";

import { problemDetail } from "../api/client";
import { problemLine, problemReport } from "../api/problemReport";
import { FOCUS_RING } from "./primitives";
import { useSaid } from "./useSaid";

/** The look most screens give a failure. */
export const PROBLEM_BOX =
  "rounded bg-red-50 px-3 py-2 text-sm text-red-800 dark:bg-red-950 dark:text-red-200";

export function ProblemNotice({
  error,
  message,
  alert = true,
  inline = false,
  className = PROBLEM_BOX,
}: {
  /**
   * The failure, or the screen's own sentence for one. A sentence becomes
   * an error once, when it first shows, so its line keeps that time.
   */
  error: Error | string;
  /** The sentence to show when the screen words the failure itself; the
   *  failure's own detail by default. */
  message?: string | undefined;
  /** Whether the message is announced; false where the screen draws the
   *  failure in place of its content rather than as news. */
  alert?: boolean;
  /** Drawn inside a line of text: spans rather than blocks. */
  inline?: boolean;
  /** The box's classes; the message keeps the box's own text style. */
  className?: string;
}) {
  const failure = useMemo(
    () => (typeof error === "string" ? new Error(error) : error),
    [error],
  );
  const role = alert ? "alert" : undefined;
  const text = message ?? problemDetail(failure);
  if (inline) {
    return (
      <span className={className}>
        <span role={role}>{text}</span>{" "}
        <ProblemDetails error={failure} inline />
      </span>
    );
  }
  return (
    <div className={className}>
      <p role={role}>{text}</p>
      <ProblemDetails error={failure} />
    </div>
  );
}

/**
 * The details line and the copy button on their own, for a surface that
 * prints the message in its own words (the server-down screen, the page that
 * stopped working).
 */
export function ProblemDetails({
  error,
  inline = false,
}: {
  error: Error;
  inline?: boolean;
}) {
  const [said, say] = useSaid();
  const Box = inline ? "span" : "div";
  return (
    <Box
      className={`${inline ? "inline-flex" : "mt-1 flex"} flex-wrap items-baseline gap-x-3 gap-y-1 text-xs`}
    >
      <span className="min-w-0 font-mono wrap-anywhere opacity-90">
        {problemLine(error)}
      </span>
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
    </Box>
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
