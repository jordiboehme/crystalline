/**
 * What a person can report about a failure: one short line to show under the
 * message, and a plain-text block to copy.
 *
 * Both are drawn from the same facts, so what the person sees and what they
 * send an administrator cannot disagree. A failure from the API carries its
 * status, request, time and request id ({@link ApiProblem}); an error the app
 * threw itself has only its message, so it gets the time it was first seen.
 *
 * Nothing secret goes in: the path is the one the problem kept, which has no
 * query, and it is cut again here, in case a caller built a problem by hand.
 * No header, cookie or token is ever read.
 */

import { ApiProblem } from "./client";

/** When each error the app threw itself was first seen. */
const firstSeen = new WeakMap<Error, string>();

/** The ISO time of a failure: the problem's own, or when this saw it first. */
function seenAt(error: Error): string {
  if (error instanceof ApiProblem) {
    return error.at;
  }
  let at = firstSeen.get(error);
  if (at === undefined) {
    at = new Date().toISOString();
    firstSeen.set(error, at);
  }
  return at;
}

/** The local clock time, `14:03:22`. */
function clock(iso: string): string {
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) {
    return iso;
  }
  return [date.getHours(), date.getMinutes(), date.getSeconds()]
    .map((part) => String(part).padStart(2, "0"))
    .join(":");
}

/** A path with no query and no fragment. */
function bare(path: string): string {
  return path.split(/[?#]/, 1)[0] ?? "";
}

/** What the person reads: the server's words, or the error's. */
function message(error: Error): string {
  return error instanceof ApiProblem
    ? error.detail || error.title
    : error.message;
}

/** `HTTP 502`, or `No answer` for a request that never reached the server. */
function statusWords(problem: ApiProblem): string {
  return problem.status === 0 ? "No answer" : `HTTP ${String(problem.status)}`;
}

/**
 * The small line under an error's message:
 * `HTTP 502 - POST /domains/eng/sync/share - 14:03:22 - request 3f2a9c`.
 * The request id is left out when the message already names it.
 */
export function problemLine(error: Error): string {
  const at = clock(seenAt(error));
  if (!(error instanceof ApiProblem)) {
    return at;
  }
  const parts = [statusWords(error)];
  if (error.method !== null && error.path !== null) {
    parts.push(`${error.method} ${bare(error.path)}`);
  }
  parts.push(at);
  if (error.requestId !== null && !message(error).includes(error.requestId)) {
    parts.push(`request ${error.requestId}`);
  }
  if (error.cause !== null) {
    parts.push(error.cause);
  }
  return parts.join(" - ");
}

/** The plain text "Copy details" puts on the clipboard. */
export function problemReport(error: Error): string {
  const lines = [`Message: ${message(error)}`];
  if (error instanceof ApiProblem) {
    lines.push(`Status: ${statusWords(error)}`);
    if (error.method !== null && error.path !== null) {
      lines.push(`Request: ${error.method} ${bare(error.path)}`);
    }
  } else {
    lines.push(`Error: ${error.name}`);
  }
  lines.push(`Time: ${seenAt(error)}`);
  if (error instanceof ApiProblem) {
    if (error.requestId !== null) {
      lines.push(`Request id: ${error.requestId}`);
    }
    if (error.cause !== null) {
      lines.push(`Cause: ${error.cause}`);
    }
  }
  lines.push(`Fluid: ${import.meta.env.VITE_APP_VERSION}`);
  return lines.join("\n");
}

/**
 * Whether a failure means the server is not there: no answer at all, or a
 * proxy that answered 502, 503 or 504 because it could not reach it. Any
 * other status is an answer from Crystalline.
 */
export function isServerDown(error: Error): boolean {
  return (
    !(error instanceof ApiProblem) ||
    error.status === 0 ||
    error.status === 502 ||
    error.status === 503 ||
    error.status === 504
  );
}
