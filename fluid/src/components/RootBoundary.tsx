/**
 * The last place an error can be caught before React unmounts the whole app.
 *
 * Without it a render error leaves a white page with no message and nothing
 * to report. This shows that the page stopped working, the error, a Reload
 * button and Copy details. It sits above every provider, so it draws with
 * plain classes and no context: whatever broke may be one of them.
 *
 * A chunk that never arrived is caught lower down by `LazyBoundary`, which
 * passes every other error on to here.
 */

import { Component } from "react";
import type { ErrorInfo, ReactNode } from "react";

import { ProblemDetails } from "./ProblemNotice";

export class RootBoundary extends Component<
  { children: ReactNode },
  { error: Error | null }
> {
  state: { error: Error | null } = { error: null };

  static getDerivedStateFromError(error: unknown): { error: Error } {
    return {
      error: error instanceof Error ? error : new Error(String(error)),
    };
  }

  componentDidCatch(error: unknown, info: ErrorInfo): void {
    console.error(
      "Fluid: the page stopped working:",
      error,
      info.componentStack,
    );
  }

  render() {
    const { error } = this.state;
    if (error === null) {
      return this.props.children;
    }
    return (
      <main className="flex min-h-screen items-center justify-center bg-slate-50 p-6 dark:bg-slate-950">
        <div className="w-full max-w-md rounded border border-red-300 bg-red-50 p-6 text-red-900 dark:border-red-900 dark:bg-red-950 dark:text-red-100">
          <h1 className="text-lg font-semibold">This page stopped working.</h1>
          <p className="mt-2 text-sm">
            Reload the page to start again. If it happens again, copy the
            details and send them to your administrator.
          </p>
          <div className="mt-3 rounded bg-red-100 px-3 py-2 dark:bg-red-900">
            <p className="font-mono text-xs wrap-anywhere">{error.message}</p>
            <ProblemDetails error={error} />
          </div>
          <button
            type="button"
            onClick={() => {
              location.reload();
            }}
            className="mt-4 rounded bg-red-900 px-3 py-2 text-sm font-medium text-red-50 hover:bg-red-800 focus-visible:ring-2 focus-visible:ring-red-500 focus-visible:outline-none dark:bg-red-100 dark:text-red-950 dark:hover:bg-white"
          >
            Reload
          </button>
        </div>
      </main>
    );
  }
}
