/**
 * What the users screen and an account's detail panel share: the roles in
 * order, the words for a sign-in kind, and the shape of a notice.
 */

import { ApiProblem, problemDetail } from "../api/client";
import type { Role, User } from "../api/model";
import { focusLeft } from "../focusLeft";

/** The roles an account can hold, least privileged first, as the API orders them. */
export const ROLES: readonly Role[] = ["none", "viewer", "editor", "admin"];

/** What the screen is currently saying, and whether it is bad news. */
export interface Notice {
  kind: "problem" | "done";
  text: string;
  /** The failure behind a problem, so it can be reported; absent for a
   *  sentence the screen wrote itself. */
  error?: Error | undefined;
  /** The pressed control goes away with this answer, so the answer takes the
   *  focus over from the part it stands in. */
  takesFocus?: boolean;
}

/** A failure as a notice: the server's own sentence, and what to report. */
export function problemOf(error: Error): Notice {
  return { kind: "problem", text: problemDetail(error), error };
}

/**
 * Put the focus on the field a refusal is about. The server names no field,
 * so the form says which status is about which of its fields: a 409 for a new
 * account is always about its name. Somebody who went on to another part
 * keeps their place.
 */
export function focusRefused(
  field: HTMLInputElement | null,
  error: Error,
  status: number,
): void {
  if (
    field?.form &&
    error instanceof ApiProblem &&
    error.status === status &&
    !focusLeft(field.form, document.activeElement)
  ) {
    field.focus();
  }
}

/** How an account signs in, in the words the table and the panel use. */
export function signInWords(kind: User["sign_in"]): string {
  switch (kind) {
    case "password":
      return "Password";
    case "oidc":
      return "SSO";
    case "proxy":
      return "Proxy";
    case "token_only":
      return "Token only";
    default:
      return "Unknown";
  }
}
