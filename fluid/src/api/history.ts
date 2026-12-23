/**
 * The history of a page: its versions on GitHub, one version beside the one
 * before it, and bringing an old text back.
 *
 * Each read costs the server a call to GitHub, so only the reader's own click
 * starts one. The keys sit outside every prefix a change event invalidates
 * (`events/invalidation.ts`), and the queries are `static`, so a reset of the
 * stream, which invalidates everything, does not read again what is there.
 */

import {
  ApiProblem,
  api,
  encodeSegment,
  isUnanswered,
  problemDetail,
} from "./client";
import { asArray, asNumber, asObject, asString, asStrings } from "./json";

/** A page with a history: an engram by permalink, a Reflection page by path. */
export interface HistoryPage {
  readonly kind: "engram" | "reflection";
  readonly address: string;
}

export interface PageVersionRow {
  commit: string;
  at: string | null;
  authors: string[];
  /** A backup by the server that names nobody. */
  serverBackup: boolean;
  /** The first line of the commit message. */
  message: string | null;
  url: string | null;
  /** The page of the list that showed the row; the other two calls name it. */
  page: number;
}

export interface HistoryList {
  page: number;
  connected: boolean;
  versions: PageVersionRow[];
  more: boolean;
  /**
   * Whether the page has changes that the connected branch does not have. Null
   * when the server does not say: on a Reflection page only a curator learns
   * it.
   */
  newerHere: boolean | null;
  /** Why a Reflection page is not in the backup. */
  held: string | null;
}

export interface PageVersion {
  text: string | null;
  before: string | null;
  added: number | null;
  removed: number | null;
  /** Who the text names as its writer: for a restored one, who restored it. */
  writer: string | null;
  restorable: boolean;
  /** Why a text is missing. */
  note: string | null;
}

export function historyKey(
  domain: string,
  page: HistoryPage,
): readonly unknown[] {
  return ["page-history", domain, page.kind, page.address];
}

export function versionKey(
  domain: string,
  page: HistoryPage,
  row: PageVersionRow,
): readonly unknown[] {
  return [
    "page-version",
    domain,
    page.kind,
    page.address,
    row.commit,
    row.page,
  ];
}

function historyPath(
  domain: string,
  rest: string,
  page: HistoryPage,
  query: Record<string, string>,
): string {
  const asked = new URLSearchParams({ [page.kind]: page.address, ...query });
  return `/domains/${encodeSegment(domain)}/history${rest}?${asked.toString()}`;
}

function readRow(value: unknown, page: number): PageVersionRow[] {
  const r = asObject(value);
  const commit = asString(r?.commit);
  if (commit === null) {
    return [];
  }
  return [
    {
      commit,
      at: asString(r?.at),
      authors: asStrings(r?.authors),
      serverBackup: r?.server_backup === true,
      message: asString(r?.message),
      url: asString(r?.url),
      page,
    },
  ];
}

export async function fetchHistory(
  domain: string,
  page: HistoryPage,
  n: number,
): Promise<HistoryList> {
  const r = asObject(
    await api<unknown>(historyPath(domain, "", page, { page: String(n) })),
  );
  return {
    page: n,
    connected: r?.connected === true,
    versions: asArray(r?.versions).flatMap((row) => readRow(row, n)),
    more: r?.more === true,
    newerHere: typeof r?.newer_here === "boolean" ? r.newer_here : null,
    held: asString(r?.held),
  };
}

/** A page's text. An empty one is a text, which `asString` reads as none. */
function wholeText(value: unknown): string | null {
  return typeof value === "string" ? value : null;
}

export async function fetchVersion(
  domain: string,
  page: HistoryPage,
  commit: string,
  n: number,
): Promise<PageVersion> {
  const r = asObject(
    await api<unknown>(
      historyPath(domain, "/version", page, { page: String(n), commit }),
    ),
  );
  return {
    text: wholeText(r?.text),
    before: wholeText(r?.before),
    added: asNumber(r?.added),
    removed: asNumber(r?.removed),
    writer: asString(r?.writer),
    restorable: r?.restorable === true,
    note: asString(r?.note),
  };
}

/**
 * Save the text of `commit` as the page's text now, if the page is still at
 * `expectedChecksum`. `room` says what people who have a Reflection page open
 * in the editor meet, null when nothing waits for them.
 */
export async function restoreVersion(
  domain: string,
  page: HistoryPage,
  commit: string,
  n: number,
  expectedChecksum: string,
): Promise<{ room: "conflict" | "waiting" | null }> {
  const r = asObject(
    await api<unknown>(`/domains/${encodeSegment(domain)}/history/restore`, {
      method: "POST",
      body: JSON.stringify({
        [page.kind]: page.address,
        page: n,
        commit,
        expected_checksum: expectedChecksum,
      }),
    }),
  );
  const room = r?.room;
  return { room: room === "conflict" || room === "waiting" ? room : null };
}

/**
 * Whether a restore was refused because the page changed. An engram answers
 * 412. A Reflection page answers 409, and so does a Reflection that lives
 * elsewhere, so the words decide there.
 */
export function isStaleRestore(error: unknown): boolean {
  return (
    error instanceof ApiProblem &&
    (error.status === 412 ||
      (error.status === 409 && error.detail.startsWith("stale edit")))
  );
}

/**
 * Whether a restore failed in a way that does not say if it was saved: the
 * answer was lost, came from a proxy, or the server broke on the way.
 */
export function isLostRestore(error: unknown): boolean {
  return (
    error !== null &&
    (isUnanswered(error) ||
      (error instanceof ApiProblem && error.status === 500))
  );
}

/** "a minute", "12 minutes", "2 hours", rounded up. */
function waitWords(seconds: number): string {
  const minutes = Math.ceil(seconds / 60);
  if (minutes <= 1) {
    return "a minute";
  }
  return minutes < 120
    ? `${String(minutes)} minutes`
    : `${String(Math.ceil(minutes / 60))} hours`;
}

/** What a failure of one of the three calls says to the reader. */
export function historyProblemText(
  error: Error,
  asked: "list" | "version",
): string {
  if (error instanceof ApiProblem && error.described) {
    if (error.status === 401) {
      return "You are signed out. Sign in and try again.";
    }
    if (error.status === 404) {
      return asked === "list"
        ? "This page is gone, or you may not read it any more."
        : "This version is not there any more, or you may not read the page any more.";
    }
    if (error.status === 503 && error.retryAfter !== null) {
      return `GitHub limits how often this server may ask. Try again in ${waitWords(error.retryAfter)}.`;
    }
  }
  return problemDetail(error);
}
