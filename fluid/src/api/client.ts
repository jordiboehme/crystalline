/**
 * The one way this app talks to Crystalline.
 *
 * The OpenAPI snapshot the types are generated from carries no security scheme
 * and no CSRF parameter by design: the session is a cookie the browser attaches
 * on its own, and the token that guards it is a header only a same-origin
 * client can know. So the types are generated and this wrapper is written by
 * hand, and everything the transport needs lives here rather than at each call
 * site.
 */

import { API_BASE } from "../base";

// Where the API is mounted and the one way to leave the page both live in
// `src/base.ts`, which knows the path prefix; they are re-exported here so
// every screen keeps importing them from the transport.
export { API_BASE, navigateTo } from "../base";

/** The header a mutating request echoes the session's CSRF token in. */
export const CSRF_HEADER = "X-CSRF-Token";

/**
 * The header of a read somebody asked for by opening a page or searching. The
 * server counts how much an instance is used by it, and answers the same with
 * and without it.
 */
export const OPENED_HEADER = "X-Crystalline-Opened";

/** The request options of a read, with the header when a person opened it. */
export function openedInit(opened: boolean): RequestInit {
  return opened ? { headers: { [OPENED_HEADER]: "1" } } : {};
}

/** The methods that carry no side effect, so the server exempts them from CSRF. */
const SAFE_METHODS = new Set(["GET", "HEAD", "OPTIONS", "TRACE"]);

/**
 * A failure from the API, parsed from the RFC 9457 problem detail every route
 * answers with (`application/problem+json`, and no other failure shape exists
 * on this surface: extractor rejections, the 404 and the 405 fallback all take
 * this form).
 *
 * `status` is the only thing worth branching on. 400 and 422 both mean the
 * request was rejected and `detail` says why, so neither deserves special
 * casing, and 403 can arrive from any route including `GET /auth/me` when an
 * account behind an SSO proxy has been disabled. Nothing here retries: a
 * refused request is refused, and a client that retried a 403 probe would spin
 * forever.
 */
export class ApiProblem extends Error {
  /** The HTTP status. `0` when the request never reached the server. */
  readonly status: number;
  /** The short, stable summary of the problem type. */
  readonly title: string;
  /** The specific occurrence, safe to show to the person using the app. */
  readonly detail: string;
  /** Every other member of the problem body, verbatim. Empty when none arrived. */
  readonly extensions: Record<string, unknown>;
  /**
   * Whether the server described the problem in a problem body. False when
   * only the status is known: a proxy or a static file server answered, or
   * the body was not the problem detail it should be. A 404 without one says
   * nothing about whether the thing asked for exists.
   */
  readonly described: boolean;
  /** The request's method, upper case. Null when the request is not known. */
  readonly method: string | null;
  /**
   * The request's path below the API base, without its query: a query can
   * carry a token, and this field is shown and copied.
   */
  readonly path: string | null;
  /** When the failure was seen, as an ISO time. */
  readonly at: string;
  /**
   * The id the server gave the request (the `x-request-id` header, else the
   * body's `request_id`), so an operator can find it in the server's log.
   */
  readonly requestId: string | null;
  /** What the browser said when the request never reached the server. */
  override readonly cause: string | null;
  /**
   * How many seconds the server asks to wait (`Retry-After`). Null when it
   * named no number.
   */
  readonly retryAfter: number | null;

  constructor(
    status: number,
    title: string,
    detail: string,
    extensions: Record<string, unknown> = {},
    described = true,
    context: ProblemContext = {},
  ) {
    super(detail || title);
    this.name = "ApiProblem";
    this.status = status;
    this.title = title;
    this.detail = detail;
    this.extensions = extensions;
    this.described = described;
    this.method = context.method ?? null;
    this.path = context.path ?? null;
    this.at = context.at ?? new Date().toISOString();
    this.requestId = context.requestId ?? null;
    this.cause = context.cause ?? null;
    this.retryAfter = context.retryAfter ?? null;
  }
}

/**
 * Whether this failure is the server saying there is nothing at that address.
 * A 404 it did not describe came from something in front of it, and says
 * nothing about the address.
 */
export function isMissing(error: unknown): boolean {
  return error instanceof ApiProblem && error.status === 404 && error.described;
}

/**
 * An answer that came after somebody else signed in, or after a log out. It
 * belongs to the earlier account, so nobody gets it. It is never tried again:
 * the second try would go out as the new account.
 */
export class AccountChanged extends ApiProblem {
  constructor(context: ProblemContext) {
    super(
      0,
      "account changed",
      "The account changed before the answer came.",
      {},
      false,
      context,
    );
    this.name = "AccountChanged";
  }
}

/** Counts the accounts this page has let go of, see {@link dropLateAnswers}. */
let accountTurn = 0;

/**
 * From now on no answer to a request already on its way reaches its caller,
 * except the sign-in's own. See `auth/forgetAccount.ts`.
 */
export function dropLateAnswers(): void {
  accountTurn += 1;
}

/** Which account this is, by count: another number later is another account. */
export function accountMark(): number {
  return accountTurn;
}

/** Where and when a failure happened, for {@link ApiProblem}. */
export interface ProblemContext {
  method?: string | null;
  path?: string | null;
  at?: string;
  requestId?: string | null;
  cause?: string | null;
  retryAfter?: number | null;
}

/** The header the server names each request's id in. */
export const REQUEST_ID_HEADER = "x-request-id";

/** When each request that could not reach the server was last logged. */
const unreachedSince = new Map<string, number>();

/** How long a request that keeps failing stays one failure in the console. */
const LOG_AGAIN_AFTER_MS = 60_000;

/** Whether this failure of `request` is new enough to write to the console. */
function firstFailure(request: string): boolean {
  const now = Date.now();
  const last = unreachedSince.get(request);
  if (last !== undefined && now - last < LOG_AGAIN_AFTER_MS) {
    return false;
  }
  unreachedSince.set(request, now);
  return true;
}

/** A path as it may be shown: the query and the fragment cut off. */
function shownPath(path: string): string {
  return path.split(/[?#]/, 1)[0] ?? "";
}

/**
 * The text for a request that never reached the server. "Offline" only when
 * the browser says so: a browser that is online and cannot connect is looking
 * at a server that is down or a network in between that dropped the request.
 */
function unreachedDetail(): string {
  if (typeof navigator !== "undefined" && navigator.onLine === false) {
    return "Could not reach the server: this browser is offline.";
  }
  return "Could not reach the server. It may be down or restarting.";
}

/**
 * What to show a reader about a failure: the server's own words where there
 * are any, and the error's message where there are not.
 *
 * Every failure a screen can hold is either an {@link ApiProblem} the server
 * described or an `Error` the app itself threw, and the rule for both is the
 * same everywhere: print what it says. This is that rule in one place, so a
 * surface cannot quietly opt out of it by writing its own sentence instead.
 */
export function problemDetail(error: Error): string {
  return error instanceof ApiProblem ? error.detail : error.message;
}

/**
 * Whether a write may have worked all the same: no answer came, or one that
 * is not the server's own, such as a proxy's that stopped waiting.
 */
export function isUnanswered(error: unknown): boolean {
  return (
    !(error instanceof ApiProblem) ||
    !error.described ||
    // 0 for no answer, a success with a body nobody can read, and the two a
    // proxy may describe in a body of its own.
    error.status < 400 ||
    error.status === 502 ||
    error.status === 504
  );
}

/**
 * The CSRF token of the current session, held in memory only.
 *
 * The session cookie is `HttpOnly`, so a reload cannot read the token back out
 * of it. Both `POST /auth/login` and `GET /auth/me` hand one out, and the probe
 * is what the app opens on, so a reloaded tab gets its token from there.
 * `GET /auth/me` answers `null` for the anonymous viewer and for a
 * trusted-header identity, neither of which has a session to protect: those
 * requests are guarded by the shape they are allowed to have instead, which is
 * why every request with a body here goes out as `application/json` and never
 * as a form content type.
 */
let csrfToken: string | null = null;

/** Remember the token from a login or a `GET /auth/me`, or forget it on logout. */
export function setCsrfToken(token: string | null): void {
  csrfToken = token;
}

/** The token currently held, if any. */
export function getCsrfToken(): string | null {
  return csrfToken;
}

/**
 * Encode one path segment. Slashes are escaped, because a segment that is not
 * a permalink must never widen the path it sits in.
 */
export function encodeSegment(value: string): string {
  return encodeURIComponent(value);
}

/**
 * Encode a permalink, which is itself a path: each of its segments is encoded
 * on its own and the separators stay literal slashes, because that is how the
 * route matches it (`/domains/{domain}/engrams/{*permalink}`).
 *
 * Encoding the whole permalink in one go would turn `notes/deep/gamma` into
 * `notes%2Fdeep%2Fgamma`, which is a different, missing engram: the silent 404
 * this function exists to prevent.
 */
export function encodePermalink(value: string): string {
  return value.split("/").map(encodeURIComponent).join("/");
}

/** The path of one engram, with the permalink's own slashes preserved. */
export function engramPath(domain: string, permalink: string): string {
  return `/domains/${encodeSegment(domain)}/engrams/${encodePermalink(permalink)}`;
}

/**
 * Call the API. `path` is relative to {@link API_BASE} and already encoded (see
 * {@link encodeSegment} and {@link engramPath}).
 *
 * Resolves with the parsed JSON body, or `undefined` when the response carries
 * none. Rejects with an {@link ApiProblem} for every failure: one the server
 * described in problem+json, one the network never delivered, and one wearing a
 * success status while carrying a body this client cannot read. An answer that
 * comes after the account changed is an {@link AccountChanged}.
 */
export async function api<T>(path: string, init: RequestInit = {}): Promise<T> {
  const turn = accountTurn;
  try {
    const answer = await send<T>(path, init);
    if (turn === accountTurn || path.startsWith("/auth/")) return answer;
  } catch (error) {
    if (turn === accountTurn || path.startsWith("/auth/")) throw error;
  }
  throw new AccountChanged({
    method: (init.method ?? "GET").toUpperCase(),
    path: shownPath(path),
  });
}

/** One request and its answer, for {@link api}. */
async function send<T>(path: string, init: RequestInit): Promise<T> {
  const method = (init.method ?? "GET").toUpperCase();
  const headers = new Headers(init.headers);
  if (!SAFE_METHODS.has(method)) {
    if (!headers.has("Content-Type")) {
      headers.set("Content-Type", "application/json");
    }
    if (csrfToken !== null) {
      headers.set(CSRF_HEADER, csrfToken);
    }
  }

  const where = { method, path: shownPath(path) };
  let response: Response;
  try {
    response = await fetch(`${API_BASE}${path}`, {
      ...init,
      method,
      headers,
      // The session is a cookie, and the API is same origin in development too
      // (Vite proxies /api). No CORS layer exists on that surface and none may
      // be added, so "same-origin" is both what is needed and all that works.
      credentials: "same-origin",
    });
  } catch (error) {
    const cause = error instanceof Error ? error.message : String(error);
    // Once per failure: the screens show the detail, and this is the line
    // an operator asks for. A retry or the next poll of the same request is
    // the same failure, so it is not written again until that request gets
    // through or a minute has passed. A cancelled request is the app's own
    // doing.
    if (
      !(error instanceof Error && error.name === "AbortError") &&
      firstFailure(`${method} ${where.path}`)
    ) {
      console.error(
        `Fluid: ${method} ${where.path} did not reach the server:`,
        error,
      );
    }
    throw new ApiProblem(0, "network error", unreachedDetail(), {}, true, {
      ...where,
      cause,
    });
  }

  unreachedSince.delete(`${method} ${where.path}`);
  if (!response.ok) {
    throw await problemFrom(response, where);
  }
  const body = await readBody(response);
  if (body.kind === "foreign" || body.kind === "unreadable") {
    throw unusableBodyProblem(response, body, where);
  }
  return (body.kind === "json" ? body.value : undefined) as T;
}

/**
 * Turn a failed response into an {@link ApiProblem}.
 *
 * The transport status wins over the one mirrored in the body: they agree by
 * contract, and when they cannot (a proxy answered, so there is no body at all)
 * the transport is the one telling the truth. A failure whose body is not the
 * problem detail it should be still becomes an `ApiProblem` on its status
 * alone: the request failed either way, and that is the fact the caller needs.
 */
async function problemFrom(
  response: Response,
  where: { method: string; path: string },
): Promise<ApiProblem> {
  const header = response.headers.get(REQUEST_ID_HEADER);
  const retryAfter = secondsIn(response.headers.get("retry-after"));
  const fallbackTitle = `The server answered ${String(response.status)}`;
  const sentence = statusSentence(response.status);
  const body = await readBody(response);
  if (
    body.kind === "json" &&
    body.value !== null &&
    typeof body.value === "object"
  ) {
    const problem = body.value as Partial<Record<"title" | "detail", unknown>>;
    const title =
      typeof problem.title === "string" && problem.title !== ""
        ? problem.title
        : fallbackTitle;
    const detail =
      typeof problem.detail === "string" && problem.detail !== ""
        ? problem.detail
        : title === fallbackTitle
          ? `${title}. ${sentence}`
          : title;
    const KNOWN = new Set([
      "type",
      "status",
      "title",
      "detail",
      "instance",
      "request_id",
    ]);
    const extensions: Record<string, unknown> = {};
    for (const [key, member] of Object.entries(body.value)) {
      if (!KNOWN.has(key)) {
        extensions[key] = member;
      }
    }
    const bodyId = (body.value as { request_id?: unknown }).request_id;
    return new ApiProblem(response.status, title, detail, extensions, true, {
      ...where,
      retryAfter,
      requestId: header ?? (typeof bodyId === "string" ? bodyId : null),
    });
  }
  return new ApiProblem(
    response.status,
    fallbackTitle,
    `${fallbackTitle}. ${sentence}`,
    {},
    false,
    { ...where, retryAfter, requestId: header },
  );
}

/** The seconds in a `Retry-After`. Its other form, a date, is not read. */
function secondsIn(header: string | null): number | null {
  return header !== null && /^\d+$/.test(header) ? Number(header) : null;
}

/**
 * What a status means when the body does not say. A proxy in front of
 * Crystalline is the usual author of these, so the sentence names it and says
 * what to do. Kept apart from {@link problemFrom} so the next field a failure
 * carries has one obvious place to be added.
 */
function statusSentence(status: number): string {
  switch (status) {
    case 502:
    case 503:
      return "A proxy in front of Crystalline could not reach it. Crystalline may be restarting. Try again in a minute.";
    case 504:
      return "A proxy in front of Crystalline stopped waiting for the answer. The work may still be running on the server. Check its state before you try again.";
    case 413:
      return "The request is larger than a proxy in front of Crystalline accepts.";
    case 429:
      return "Too many requests. Wait a minute and try again.";
    default:
      return "The answer did not come from Crystalline. If this repeats, report it with the time and this status.";
  }
}

/**
 * What a response body turned out to be. Four outcomes rather than two,
 * because "there was nothing to read", "there was something and it was not
 * JSON" and "the reading itself failed" are different facts and the caller
 * answers them differently.
 */
type Body =
  /** A 204, or a response that carried no bytes. */
  | { kind: "empty" }
  /** A JSON body, parsed. */
  | { kind: "json"; value: unknown }
  /** Bytes this client cannot use, with the content type that announced them. */
  | { kind: "foreign"; contentType: string; announcedJson: boolean }
  /** The headers arrived and the stream broke before the bytes did. */
  | { kind: "unreadable" };

/** Read the body once and classify it. Never throws. */
async function readBody(response: Response): Promise<Body> {
  if (response.status === 204) {
    return { kind: "empty" };
  }
  const contentType = response.headers.get("content-type") ?? "";
  // A read that fails is its own outcome, never an empty body. `fetch`
  // resolves as soon as the headers land, so a connection dropped mid-stream
  // rejects here on a 200, and calling that "empty" would hand the caller
  // `undefined` for a listing - which the screens above render as "no domains
  // are registered on this instance yet". That is a claim about the knowledge
  // base, made because a read failed.
  let text: string;
  try {
    text = await response.text();
  } catch {
    return { kind: "unreadable" };
  }
  if (text === "") {
    return { kind: "empty" };
  }
  if (!contentType.includes("json")) {
    return { kind: "foreign", contentType, announcedJson: false };
  }
  try {
    return { kind: "json", value: JSON.parse(text) as unknown };
  } catch {
    return { kind: "foreign", contentType, announcedJson: true };
  }
}

/**
 * The failure for a 2xx response whose body this client cannot use.
 *
 * A captive portal, a misconfigured proxy or an HTML sign-in page answered
 * with 200 all look like success to `fetch`, and so does a response whose
 * stream broke after the headers. Handing the caller `undefined` for one would
 * push the failure into whatever touches the missing field next, as a
 * `TypeError` naming nothing useful, or worse: on a list route `undefined`
 * reads as an empty list, and the screen says the instance holds nothing. It
 * is a failed request, so it leaves here as one.
 */
function unusableBodyProblem(
  response: Response,
  body: Extract<Body, { kind: "foreign" | "unreadable" }>,
  where: { method: string; path: string },
): ApiProblem {
  return new ApiProblem(
    response.status,
    "unexpected response",
    body.kind === "unreadable"
      ? "the response body could not be read: the connection may have dropped before the answer was complete"
      : foreignBodyDetail(body),
    {},
    true,
    { ...where, requestId: response.headers.get(REQUEST_ID_HEADER) },
  );
}

/** Why a body this client cannot parse is not the answer it was expecting. */
function foreignBodyDetail(body: Extract<Body, { kind: "foreign" }>): string {
  const named =
    body.contentType === ""
      ? "no content type"
      : `content type "${body.contentType}"`;
  return body.announcedJson
    ? `the server answered ${named} but the body is not valid JSON`
    : `expected a JSON body, but the server answered ${named}: something other than Crystalline may have answered this request`;
}
