/**
 * What the app knows about who is using it, and the hook that reads it.
 *
 * The provider that fills this in lives next door in `AuthProvider.tsx`: a
 * module that exports a component may export nothing else if fast refresh is
 * to work (the repo's lint config enforces it), and the hook is what screens
 * import, so the hook is what stays here.
 */

import { createContext, use } from "react";

import type { Role, User } from "../api/model";
import type { UpdateCheckState } from "./updateNote";

/**
 * What this session may do, resolved once so no screen has to re-derive it
 * from the raw probe.
 */
export interface Capabilities {
  /** Served without an account, because the instance allows anonymous reading. */
  anonymous: boolean;
  /** The instance refuses content mutations, whoever is asking. */
  readOnly: boolean;
  /** The account's role, or null for the anonymous viewer. */
  role: Role | null;
  /**
   * Whether this session may change content: an editor or an admin, on an
   * instance that is not read only. The anonymous viewer never may.
   */
  canWrite: boolean;
  /** Whether this session may administer accounts. */
  canAdminister: boolean;
  /**
   * Whether this session may reach the share surfaces: a team domain's sync
   * status, the share preview and share, a withdrawal and a conflict.
   *
   * The server's own answer rather than this side's arithmetic, because the
   * rule is not a property of the role alone: an admin always may, an editor
   * may on an instance that shares as the acting person rather than as the
   * machine, and that setting is not something a browser can see. A probe that
   * does not carry it - an older server - is read as the rule that has always
   * held, admin only, so nothing changes under a client that is ahead of its
   * instance.
   */
  canShare: boolean;
  /**
   * The instance holds no accounts at all, so first-run setup is still open
   * and the login screen asks for a first admin instead of credentials.
   */
  needsSetup: boolean;
  /**
   * Whether this instance serves OAuth for MCP clients, from the effective
   * `auth.oauth` setting.
   *
   * A rendering signal for the profile's connected-clients card
   * (`OauthGrantsCard`), the same role `canShare` plays for the share
   * surfaces: an instance that never turned OAuth on draws no card offering
   * to manage clients that can never exist. It is not the gate - the
   * server refuses `/me/oauth-grants` and `/oauth/*` on its own, off
   * `auth.oauth` itself, regardless of what this probe says.
   */
  oauth: boolean;
  /** The version of the server that answered the probe. */
  serverVersion: string;
  /**
   * A newer stable release the server's own update check found, as a plain
   * `x.y.z`, or null. The server names it to an admin only (spec S28); a
   * missing field (an older server) and any other shape read as null (S30).
   */
  updateAvailable: string | null;
  /**
   * Whether the server's daily update check is on, why it is off and what
   * its last run found, or null. Named to an admin only, like
   * `updateAvailable`; a missing field (an older server) and any other shape
   * read as null.
   */
  updateCheck: UpdateCheckState | null;
}

/** The auth surface every screen sees. */
export interface AuthValue {
  /** The signed-in account, or null when there is none. */
  user: User | null;
  /**
   * The account that was signed in last in this tab since the page loaded:
   * the present one, or the one before when nobody is signed in.
   */
  lastAccount: string | null;
  /**
   * The `location.key` of the page another person had open when this one took
   * over, while that page is still open. See `RequireAuth`.
   */
  leftPage: string | null;
  /** What this session may do. */
  capabilities: Capabilities;
  /** Exchange credentials for a session. Rejects with the `ApiProblem` the server sent. */
  login: (name: string, password: string) => Promise<void>;
  /**
   * Create the first admin of an instance that has none, and sign in as them.
   * `token` is the one-time setup token `serve` prints for a network bind, and
   * is left out entirely when the server never asked for one. Rejects with the
   * `ApiProblem` the server sent, which is what tells the screen whether a
   * token would help.
   */
  setup: (name: string, password: string, token?: string) => Promise<void>;
  /** End the session and drop everything it was allowed to see. */
  logout: () => Promise<void>;
}

export const AuthContext = createContext<AuthValue | null>(null);

/** Who is using the app. Throws outside an `AuthProvider`, which is a wiring bug. */
export function useAuth(): AuthValue {
  const value = use(AuthContext);
  if (!value) {
    throw new Error("useAuth was called outside an AuthProvider");
  }
  return value;
}
