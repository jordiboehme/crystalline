/**
 * What a browser sees when the probe that starts the app fails.
 *
 * A blank page is the failure this replaces: a request that never arrived
 * leaves the app with nothing to render, and "nothing" reads as a broken app
 * rather than an unreachable server. Two cases, told apart by the status:
 * no answer at all, or a proxy that answered 502, 503 or 504 for a server it
 * could not reach, is a server that is down ({@link ServerDown}). Any other
 * answer came from Crystalline, so saying it cannot be reached would be wrong;
 * that one shows the problem with its status ({@link ServerAnswered}). Both
 * print the details line and offer Copy details, so the person can report it.
 */

import { ApiProblem } from "../api/client";
import { ProblemDetails } from "./ProblemNotice";

export interface ServerDownProps {
  /** What went wrong. */
  error?: Error | undefined;
  /** Ask again. Omitted where there is nothing sensible to retry. */
  onRetry?: (() => void) | undefined;
}

export function ServerDown({ error, onRetry }: ServerDownProps) {
  return (
    <Frame
      title="Cannot reach Crystalline"
      lead="Fluid reached no answer from the server it talks to. It may be down or restarting."
      error={error}
      onRetry={onRetry}
    />
  );
}

/** The probe got an answer, and the answer was an error. */
export function ServerAnswered({ error, onRetry }: ServerDownProps) {
  return (
    <Frame
      title="Crystalline answered with an error"
      lead="The server answered, but it could not say who you are. Try again. If it repeats, copy the details and send them to your administrator."
      error={error}
      onRetry={onRetry}
    />
  );
}

function Frame({
  title,
  lead,
  error,
  onRetry,
}: ServerDownProps & { title: string; lead: string }) {
  return (
    <main className="flex min-h-screen items-center justify-center bg-slate-50 p-6 dark:bg-slate-950">
      <div className="w-full max-w-md rounded border border-amber-300 bg-amber-50 p-6 dark:border-amber-900 dark:bg-amber-950">
        <h1 className="text-lg font-semibold text-amber-900 dark:text-amber-100">
          {title}
        </h1>
        <p className="mt-2 text-sm text-amber-900 dark:text-amber-200">
          {lead}
        </p>
        {error && (
          <div className="mt-3 rounded bg-amber-100 px-3 py-2 text-amber-900 dark:bg-amber-900 dark:text-amber-100">
            <p className="font-mono text-xs">
              {error instanceof ApiProblem ? error.detail : error.message}
            </p>
            <ProblemDetails error={error} />
          </div>
        )}
        {onRetry && (
          <button
            type="button"
            onClick={onRetry}
            className="mt-4 rounded bg-amber-900 px-3 py-2 text-sm font-medium text-amber-50 hover:bg-amber-800 focus-visible:ring-2 focus-visible:ring-amber-500 focus-visible:outline-none dark:bg-amber-100 dark:text-amber-950 dark:hover:bg-white"
          >
            Try again
          </button>
        )}
      </div>
    </main>
  );
}
