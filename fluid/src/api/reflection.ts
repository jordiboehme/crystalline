/**
 * A domain's Reflection: the tree, one reflection, its threads, the reflect
 * queue, the review split and search, as the REST contract answers them.
 *
 * Imported only by the lazy Reflection screens (see `reflectionDomains.ts`
 * for the eager part). Every route passes the engine's JSON through, which
 * the OpenAPI document types as an opaque object, so every reader here reads
 * fields rather than casting. Every query key starts with
 * `reflectionKey(domain)`, so one invalidation refreshes a whole domain's
 * Reflection after a write.
 */

import { useQuery } from "@tanstack/react-query";

import { versionedUrl } from "./assetVersions";
import {
  API_BASE,
  api,
  encodePermalink,
  encodeSegment,
  openedInit,
} from "./client";
import { isWebLink } from "./domains";
import {
  type AssetHome,
  type AttachmentRow,
  type UploadedAttachment,
  readAttachmentRows,
  readUploaded,
} from "./files";
import {
  asArray,
  asNumber,
  asObject,
  asString,
  asStringMap,
  asStrings,
} from "./json";
import { reflectionDocKey, reflectionKey } from "./reflectionDomains";
import type { PageView } from "./reflectionPage";
import { readPageView } from "./reflectionPage";
import { reflectionTargetOf, relativeTo } from "../reflectionAssets";

export { reflectionDocKey, reflectionKey };

export type SourceState =
  "current" | "changed" | "retired" | "missing" | "unavailable";
export interface SourceView {
  permalink: string;
  title: string;
  state: SourceState;
  /**
   * The source's domain when it is not the page's, by the local name this
   * instance routes it by; null for the page's own.
   */
  domain: string | null;
  /**
   * The source's page on the connected server that serves it, opened there
   * because this instance holds no copy; null for a source held here, and
   * for an address that is not plain http or https.
   */
  webUrl: string | null;
  /**
   * Why an unavailable source cannot be checked here, in one sentence from
   * the server; null or absent for any other state.
   */
  note?: string | null;
}

export type TreeNode =
  | { kind: "folder"; name: string; path: string; children: TreeNode[] }
  | {
      kind: "reflection";
      name: string;
      path: string;
      title: string;
      openThreads: number;
      sections: number;
      /** Retired: hidden in the navigation unless asked for, set apart where listed. */
      retired: boolean;
      /** The page that owns it, by path; null for a page on its own. */
      owner: string | null;
    };

export interface ReflectionTree {
  domain: string;
  pact: { path: string; title: string; exists: boolean; openThreads: number };
  nodes: TreeNode[];
}

export interface SectionView {
  id: string | null;
  heading: string;
  line: number;
  changed: boolean;
  /** Null when the server left the field out: the caller reads no engrams. */
  sources: SourceView[] | null;
  /** Sources in a domain the reader may not open: a count, never named. */
  hiddenSources: number;
  /**
   * Who shared the section's text from a domain fewer people read on
   * purpose, and when. Only a curator is sent it.
   */
  disclosed: Disclosed | null;
}

export type AnchorState = "found" | "text_changed" | "section_gone";
export interface ThreadEntry {
  at: string;
  kind: "comment" | "resolve" | "reopen";
  /**
   * `name` is the login (or the agent's label); `display` the account's
   * display name, null when it has none other than its login.
   */
  author: { name: string; agent: boolean; display?: string | null };
  text: string;
}
export interface ThreadView {
  id: string;
  path: string;
  anchor: {
    section: string;
    quote: string | null;
    occurrence: number;
    state: AnchorState;
    /**
     * The section's heading, in the review only: null for the introduction,
     * the whole page and a section that is gone, undefined from an older
     * server and everywhere else.
     */
    heading?: string | null | undefined;
  };
  status: "open" | "resolved";
  waitingOn: "people" | "agent";
  openedAt: string;
  ageSecs: number;
  entries: ThreadEntry[];
}

export interface ReflectionDoc {
  domain: string;
  path: string;
  title: string;
  markdown: string;
  checksum: string;
  sections: SectionView[];
  threads: ThreadView[];
  /** Who is in the live room right now; empty when no room is open. */
  livePresent: string[];
  /**
   * The page's settings, owner, retirement and the pacts it follows; null
   * for `PACT.md` and a pact file, which are no pages.
   */
  page: PageView | null;
  /**
   * One sentence per connected server the page cites that could not be
   * asked; empty when every one answered.
   */
  notes: string[];
}

export interface QueueItem {
  n: number;
  kind: "feedback" | "update" | "review";
  what: string;
  path: string;
  section: string | null;
  heading: string | null;
  ageSecs: number;
  changedBy: string[];
  /** Display names of the logins in `changedBy` that have one. */
  changedByDisplay?: Record<string, string>;
  /** Id lines are left in by the engine; strip them before showing. */
  diff: string | null;
  sources: SourceView[] | null;
  /** Sources in a domain the reader may not open: a count, never named. */
  hiddenSources: number;
  /** `source_unavailable`: the domain that cannot be checked here. */
  sourceDomain: string | null;
  /**
   * `source_unavailable`: why, as its code (`not_registered`, `not_asked`,
   * `no_answer` or `cut`); null or absent when the server sent none.
   */
  reason?: string | null;
  folder: string | null;
  engrams: string[];
  count: number | null;
  thread: string | null;
  /** `off_structure` only: the pact's Structure globs the page is outside of. */
  structure: string[];
  /** `asset_missing`: the files the section names that are gone. Null when the server left the field out. */
  assets: string[] | null;
  /** `engram_attachment`: the link targets as written, each an engram file. Null when left out. */
  targets: string[] | null;
  /** `asset_unreferenced`: the file no page uses. */
  asset: string | null;
  /** `host_moved`: what exists only on the previous host. */
  onlyElsewhere: OnlyElsewhere | null;
  /**
   * `source_too_wide`: what a person is asked before they share the
   * section's text on purpose. Null when the server sent none.
   */
  question: string | null;
  /** `source_too_wide`: what the person's yes is bound to, sent back with it. */
  basis: string | null;
}
/** What a host move left on the previous host's disk, as counts. */
export interface OnlyElsewhere {
  previousHost: string | null;
  engrams: number;
  attachments: number;
  pages: number;
  files: number;
}
export interface ReflectQueue {
  total: number;
  kinds: { feedback: number; update: number; review: number };
  items: QueueItem[];
  guidance: string | null;
}

export interface ReviewGroup {
  path: string;
  title: string;
  threads: ThreadView[];
}
export interface ReflectionReview {
  waitingForPeople: ReviewGroup[];
  waitingForTheAgent: ReviewGroup[];
  queue: ReflectQueue;
}

export interface SearchHit {
  path: string;
  title: string;
  /** A section id, `_top` for the text before the first heading, or null for a heading with no id yet. */
  section: string | null;
  heading: string;
  snippet: string;
  /** A retired page: still found, drawn set apart. */
  retired: boolean;
}

/** The modes the Reflection's search runs (engram search's `title` is not one of them). */
export const REFLECTION_SEARCH_MODES = ["hybrid", "text", "semantic"] as const;
export type ReflectionSearchMode = (typeof REFLECTION_SEARCH_MODES)[number];
export const DEFAULT_REFLECTION_SEARCH_MODE: ReflectionSearchMode = "hybrid";

/** A mode from the address, the default for anything else. */
export function readReflectionSearchMode(
  value: string | null,
): ReflectionSearchMode {
  return (REFLECTION_SEARCH_MODES as readonly string[]).includes(value ?? "")
    ? (value as ReflectionSearchMode)
    : DEFAULT_REFLECTION_SEARCH_MODE;
}

/**
 * One page of hits. `mode` is what ran, not what was asked for: hybrid and
 * semantic answer as text while the pages are not embedded yet.
 */
export interface ReflectionSearch {
  mode: ReflectionSearchMode | null;
  total: number;
  page: number;
  limit: number;
  hits: SearchHit[];
}

export interface MoveReceipt {
  to: string;
  /** Pages that still link the old path because they could not be rewritten. */
  linksFailed: { path: string; reason: string }[];
}

function readLinksFailed(value: unknown): MoveReceipt["linksFailed"] {
  return asArray(value).flatMap((f) => {
    const row = asObject(f);
    const path = asString(row?.path);
    return path === null ? [] : [{ path, reason: asString(row?.reason) ?? "" }];
  });
}

function readSource(value: unknown): SourceView | null {
  const record = asObject(value);
  const permalink = asString(record?.permalink);
  if (permalink === null) {
    return null;
  }
  const state = asString(record?.state);
  return {
    permalink,
    title: asString(record?.title) ?? permalink,
    state:
      state === "changed" ||
      state === "retired" ||
      state === "missing" ||
      state === "unavailable"
        ? state
        : "current",
    domain: asString(record?.domain),
    webUrl: readWebUrl(record?.web_url),
    ...readNote(state, record?.note),
  };
}

/** The reason sentence of an unavailable source, when the server gave one. */
function readNote(state: string | null, value: unknown): { note?: string } {
  const note = asString(value);
  return state === "unavailable" && note !== null ? { note } : {};
}

/** A server-provided page address, kept only when it is plain http or https. */
function readWebUrl(value: unknown): string | null {
  const url = asString(value);
  return url !== null && isWebLink(url) ? url : null;
}

function readSources(value: unknown): SourceView[] | null {
  return Array.isArray(value)
    ? value.map(readSource).filter((s): s is SourceView => s !== null)
    : null;
}

function readNode(value: unknown): TreeNode | null {
  const record = asObject(value);
  const path = asString(record?.path);
  const name = asString(record?.name) ?? path;
  if (path === null || name === null) {
    return null;
  }
  if (record?.kind === "folder") {
    return {
      kind: "folder",
      name,
      path,
      children: asArray(record.children)
        .map(readNode)
        .filter((n): n is TreeNode => n !== null),
    };
  }
  if (record?.kind === "reflection") {
    return {
      kind: "reflection",
      name,
      path,
      title: asString(record.title) ?? name,
      openThreads: asNumber(record.open_threads) ?? 0,
      sections: asNumber(record.sections) ?? 0,
      retired: record.retired === true,
      owner: asString(record.owner),
    };
  }
  return null;
}

export function readTree(payload: unknown): ReflectionTree {
  const record = asObject(payload);
  const pact = asObject(record?.pact);
  return {
    domain: asString(record?.domain) ?? "",
    pact: {
      path: asString(pact?.path) ?? "PACT.md",
      title: asString(pact?.title) ?? "PACT.md",
      exists: pact?.exists === true,
      openThreads: asNumber(pact?.open_threads) ?? 0,
    },
    nodes: asArray(record?.nodes)
      .map(readNode)
      .filter((n): n is TreeNode => n !== null),
  };
}

/**
 * `{ [key]: display }` when the server sent a display name, else nothing, so a
 * name with none reads exactly as it did before display names were sent.
 */
function optionalDisplay<K extends string>(
  key: K,
  display: string | null,
): Partial<Record<K, string>> {
  return display === null ? {} : ({ [key]: display } as Record<K, string>);
}

function readEntry(value: unknown): ThreadEntry | null {
  const record = asObject(value);
  const at = asString(record?.at);
  const kind = asString(record?.kind);
  const author = asObject(record?.author);
  if (
    at === null ||
    (kind !== "comment" && kind !== "resolve" && kind !== "reopen")
  ) {
    return null;
  }
  return {
    at,
    kind,
    author: {
      name: asString(author?.name) ?? "someone",
      agent: author?.agent === true,
      ...optionalDisplay("display", asString(author?.display)),
    },
    text: typeof record?.text === "string" ? record.text : "",
  };
}

export function readThread(value: unknown): ThreadView | null {
  const record = asObject(value);
  const id = asString(record?.id);
  const anchor = asObject(record?.anchor);
  const section = asString(anchor?.section);
  if (id === null || section === null) {
    return null;
  }
  const state = asString(anchor?.state);
  return {
    id,
    path: asString(record?.path) ?? "",
    anchor: {
      section,
      quote: asString(anchor?.quote),
      occurrence: asNumber(anchor?.occurrence) ?? 1,
      // Anything unknown never paints: failing toward "the text changed"
      // shows the quote as text instead of highlighting a guess.
      state:
        state === "found" || state === "section_gone" ? state : "text_changed",
      ...(anchor?.heading === undefined
        ? {}
        : { heading: asString(anchor.heading) }),
    },
    status: record?.status === "resolved" ? "resolved" : "open",
    waitingOn: record?.waiting_on === "people" ? "people" : "agent",
    openedAt: asString(record?.opened_at) ?? "",
    ageSecs: asNumber(record?.age_secs) ?? 0,
    entries: asArray(record?.entries)
      .map(readEntry)
      .filter((e): e is ThreadEntry => e !== null),
  };
}

function readThreads(value: unknown): ThreadView[] {
  return asArray(value)
    .map(readThread)
    .filter((t): t is ThreadView => t !== null);
}

export function readDoc(payload: unknown): ReflectionDoc {
  const record = asObject(payload);
  return {
    domain: asString(record?.domain) ?? "",
    path: asString(record?.path) ?? "",
    title: asString(record?.title) ?? asString(record?.path) ?? "",
    markdown: typeof record?.markdown === "string" ? record.markdown : "",
    checksum: asString(record?.checksum) ?? "",
    sections: asArray(record?.sections).flatMap((value) => {
      const s = asObject(value);
      const line = asNumber(s?.line);
      if (line === null) {
        return [];
      }
      return [
        {
          id: asString(s?.id),
          heading: asString(s?.heading) ?? "",
          line,
          changed: s?.changed === true,
          sources: readSources(s?.sources),
          hiddenSources: asNumber(s?.hidden_sources) ?? 0,
          disclosed: readDisclosed(s?.disclosed),
        },
      ];
    }),
    threads: readThreads(record?.threads),
    livePresent: asStrings(asObject(record?.live)?.present),
    page: readPageView(record?.page),
    notes: asStrings(record?.notes),
  };
}

function readStringsOrNull(value: unknown): string[] | null {
  return Array.isArray(value) ? asStrings(value) : null;
}

function readOnlyElsewhere(value: unknown): OnlyElsewhere | null {
  const r = asObject(value);
  if (r === null) {
    return null;
  }
  return {
    previousHost: asString(r.previous_host),
    engrams: asNumber(r.engrams) ?? 0,
    attachments: asNumber(r.attachments) ?? 0,
    pages: asNumber(r.pages) ?? 0,
    files: asNumber(r.files) ?? 0,
  };
}

function readItem(value: unknown): QueueItem | null {
  const r = asObject(value);
  const kind = asString(r?.kind);
  if (kind !== "feedback" && kind !== "update" && kind !== "review") {
    return null;
  }
  return {
    n: asNumber(r?.n) ?? 0,
    kind,
    what: asString(r?.what) ?? "",
    path: asString(r?.path) ?? "",
    section: asString(r?.section),
    heading: asString(r?.heading),
    ageSecs: asNumber(r?.age_secs) ?? 0,
    changedBy: asStrings(r?.changed_by),
    changedByDisplay: asStringMap(r?.changed_by_display),
    diff: asString(r?.diff),
    sources: readSources(r?.sources),
    hiddenSources: asNumber(r?.hidden_sources) ?? 0,
    sourceDomain: asString(r?.source_domain),
    reason: asString(r?.reason),
    folder: asString(r?.folder),
    engrams: asStrings(r?.engrams),
    count: asNumber(r?.count),
    thread: asString(r?.thread),
    structure: asStrings(r?.structure),
    assets: readStringsOrNull(r?.assets),
    targets: readStringsOrNull(r?.targets),
    asset: asString(r?.asset),
    onlyElsewhere: readOnlyElsewhere(r?.only_elsewhere),
    question: asString(r?.question),
    basis: asString(r?.basis),
  };
}

export function readQueue(payload: unknown): ReflectQueue {
  const r = asObject(payload);
  const kinds = asObject(r?.kinds);
  return {
    total: asNumber(r?.total) ?? 0,
    kinds: {
      feedback: asNumber(kinds?.feedback) ?? 0,
      update: asNumber(kinds?.update) ?? 0,
      review: asNumber(kinds?.review) ?? 0,
    },
    items: asArray(r?.queue)
      .map(readItem)
      .filter((i): i is QueueItem => i !== null),
    guidance: asString(r?.guidance),
  };
}

function readGroups(value: unknown): ReviewGroup[] {
  return asArray(value).flatMap((g) => {
    const r = asObject(g);
    const path = asString(r?.path);
    return path === null
      ? []
      : [
          {
            path,
            title: asString(r?.title) ?? path,
            threads: readThreads(r?.threads),
          },
        ];
  });
}

export function readReview(payload: unknown): ReflectionReview {
  const r = asObject(payload);
  return {
    waitingForPeople: readGroups(r?.waiting_for_people),
    waitingForTheAgent: readGroups(r?.waiting_for_the_agent),
    queue: readQueue(r?.queue),
  };
}

export function readSearch(payload: unknown): ReflectionSearch {
  const record = asObject(payload);
  const mode = asString(record?.mode);
  const hits = asArray(record?.hits).flatMap((h) => {
    const r = asObject(h);
    const path = asString(r?.path);
    return path === null
      ? []
      : [
          {
            path,
            title: asString(r?.title) ?? path,
            section: asString(r?.section),
            heading: asString(r?.heading) ?? "",
            snippet: asString(r?.snippet) ?? "",
            retired: r?.retired === true,
          },
        ];
  });
  return {
    mode:
      mode !== null &&
      (REFLECTION_SEARCH_MODES as readonly string[]).includes(mode)
        ? (mode as ReflectionSearchMode)
        : null,
    total: asNumber(record?.total) ?? hits.length,
    page: asNumber(record?.page) ?? 1,
    limit: asNumber(record?.limit) ?? hits.length,
    hits,
  };
}

export function reflectionTreeKey(domain: string): readonly unknown[] {
  return [...reflectionKey(domain), "tree"];
}
export function reflectionThreadsKey(
  domain: string,
  path: string,
  status: "open" | "resolved" | "all",
): readonly unknown[] {
  return [...reflectionKey(domain), "threads", path, status];
}
export function reflectionReviewKey(domain: string): readonly unknown[] {
  return [...reflectionKey(domain), "review"];
}
export function reflectionSearchKey(
  domain: string,
  query: string,
  mode: ReflectionSearchMode,
  page: number,
): readonly unknown[] {
  return [...reflectionKey(domain), "search", query, mode, page];
}

function base(domain: string): string {
  return `/domains/${encodeSegment(domain)}`;
}
function pagePath(domain: string, path: string): string {
  return `${base(domain)}/reflections/${encodePermalink(path)}`;
}

export async function fetchReflectionTree(
  domain: string,
): Promise<ReflectionTree> {
  return readTree(await api<unknown>(`${base(domain)}/reflection/tree`));
}

/**
 * One page. `opened` is for the page a person just opened, never for a
 * refetch or the editor.
 */
export async function fetchReflection(
  domain: string,
  path: string,
  opened: boolean,
): Promise<ReflectionDoc> {
  return readDoc(
    await api<unknown>(pagePath(domain, path), openedInit(opened)),
  );
}

export interface SaveReceipt {
  checksum: string;
  created: boolean;
  idsAssigned: string[];
  /** Whether this write advanced the baseline. */
  curated: boolean;
  /** Set when the write landed in an open live room. */
  landedLive: boolean;
  /** Who is in the open room; empty when none is open. */
  present: string[];
  /** When the write is on disk only: what the room meets, `conflict` or `waiting`. */
  room: "conflict" | "waiting" | null;
  /** A sentence saying what the people in the room meet, as the server words it. */
  roomNote: string | null;
}

export async function saveReflection(
  domain: string,
  path: string,
  markdown: string,
  options: { expectedChecksum?: string; create?: boolean } = {},
): Promise<SaveReceipt> {
  const body: Record<string, unknown> = { markdown };
  if (options.expectedChecksum !== undefined) {
    body.expected_checksum = options.expectedChecksum;
  }
  if (options.create === true) {
    body.create = true;
  }
  const r = asObject(
    await api<unknown>(pagePath(domain, path), {
      method: "PUT",
      body: JSON.stringify(body),
    }),
  );
  return {
    checksum: asString(r?.checksum) ?? "",
    created: r?.created === true,
    idsAssigned: asStrings(r?.ids_assigned),
    curated: r?.curated === true,
    landedLive: r?.landed === "live",
    present: asStrings(r?.present),
    room: r?.room === "conflict" || r?.room === "waiting" ? r.room : null,
    roomNote: asString(r?.room_note),
  };
}

export async function deleteReflection(
  domain: string,
  path: string,
): Promise<void> {
  await api(pagePath(domain, path), { method: "DELETE" });
}

export async function moveReflection(
  domain: string,
  from: string,
  to: string,
): Promise<MoveReceipt> {
  const r = asObject(
    await api<unknown>(`${base(domain)}/reflection/move`, {
      method: "POST",
      body: JSON.stringify({ from, to }),
    }),
  );
  return {
    to: asString(r?.to) ?? to,
    linksFailed: readLinksFailed(r?.links_failed),
  };
}

/** Who shared a section's text on purpose, and when. */
export interface Disclosed {
  by: string;
  /** The display name of `by`, null when it has none other than its login. */
  byDisplay?: string | null;
  at: string;
}

function readDisclosed(value: unknown): Disclosed | null {
  const r = asObject(value);
  const by = asString(r?.by);
  const at = asString(r?.at);
  return by === null || at === null
    ? null
    : { by, ...optionalDisplay("byDisplay", asString(r?.by_display)), at };
}

/**
 * Share the text of a section the queue names as `source_too_wide` with the
 * page's readers, on purpose: the person's answer to the item's question,
 * bound to its `basis`. A 409 means the page's readers changed since the
 * question was read. Null when the server found nothing left to confirm.
 */
export async function discloseReflectionSection(
  domain: string,
  path: string,
  section: string,
  basis: string,
): Promise<Disclosed | null> {
  const r = asObject(
    await api<unknown>(`${base(domain)}/reflection/disclose`, {
      method: "POST",
      body: JSON.stringify({ path, section, basis }),
    }),
  );
  return readDisclosed(r?.disclosed);
}

export async function fetchThreads(
  domain: string,
  options: { path?: string; status?: "open" | "resolved" | "all" } = {},
): Promise<ThreadView[]> {
  const query = new URLSearchParams();
  query.set("status", options.status ?? "open");
  if (options.path !== undefined) {
    query.set("path", options.path);
  }
  return readThreads(
    asObject(
      await api<unknown>(
        `${base(domain)}/reflection/threads?${query.toString()}`,
      ),
    )?.threads,
  );
}

export interface OpenThreadInput {
  path: string;
  /**
   * A section id, `_top` for the intro, the heading of a section with no id
   * yet, or `_page` for a thread on the whole page (which takes no quote).
   */
  section: string;
  quote?: string;
  occurrence?: number;
  text: string;
}

export async function openThread(
  domain: string,
  input: OpenThreadInput,
): Promise<ThreadView | null> {
  return readThread(
    await api<unknown>(`${base(domain)}/reflection/threads`, {
      method: "POST",
      body: JSON.stringify(input),
    }),
  );
}

export async function stepThread(
  domain: string,
  id: string,
  action: "answer" | "resolve" | "reopen",
  body: { path: string; text?: string; outcome?: string },
): Promise<ThreadView | null> {
  return readThread(
    await api<unknown>(
      `${base(domain)}/reflection/threads/${encodeSegment(id)}/${action}`,
      {
        method: "POST",
        body: JSON.stringify(body),
      },
    ),
  );
}

export async function fetchReview(domain: string): Promise<ReflectionReview> {
  return readReview(await api<unknown>(`${base(domain)}/reflection/review`));
}

/**
 * `GET .../reflection/search`. The default mode and the first page are left
 * out of the address, as engram search leaves them out of its own. `opened`
 * is for a search a person made, never for a refetch or a further page.
 */
export async function searchReflections(
  domain: string,
  options: {
    query: string;
    mode?: ReflectionSearchMode;
    page?: number;
    limit?: number;
  },
  opened: boolean,
): Promise<ReflectionSearch> {
  const q = new URLSearchParams({
    q: options.query,
    limit: String(options.limit ?? 20),
  });
  if (
    options.mode !== undefined &&
    options.mode !== DEFAULT_REFLECTION_SEARCH_MODE
  ) {
    q.set("search_type", options.mode);
  }
  if (options.page !== undefined && options.page > 1) {
    q.set("page", String(options.page));
  }
  return readSearch(
    await api<unknown>(
      `${base(domain)}/reflection/search?${q.toString()}`,
      openedInit(opened),
    ),
  );
}

/** The cache key of a domain's Reflection file listing. */
export function reflectionAssetsKey(domain: string): readonly unknown[] {
  return [...reflectionKey(domain), "assets"];
}

/** A Reflection file's path inside `reflections/` (`assets/...`) on the file route. */
function assetRoute(domain: string, path: string): string {
  const rest = path.startsWith("assets/") ? path.slice("assets/".length) : path;
  return `${base(domain)}/reflection/assets/${encodePermalink(rest)}`;
}

/** The URL the browser reads a Reflection file at; `path` is `assets/...`. */
export function reflectionAssetUrl(domain: string, path: string): string {
  return `${API_BASE}${assetRoute(domain, path)}`;
}

export async function fetchReflectionAssets(
  domain: string,
): Promise<AttachmentRow[]> {
  return readAttachmentRows(
    asObject(await api<unknown>(`${base(domain)}/reflection/assets`))?.assets,
  );
}

export type UploadedReflectionAsset = UploadedAttachment & {
  /** Whether the path held no file before. */
  created: boolean;
};

/**
 * One PUT of a file's bytes; the two callers below decide what it may
 * overwrite. `createOnly` sends `If-None-Match: *`, and the server then
 * answers 412 instead of replacing other bytes that are already at `path`.
 */
async function putReflectionAsset(
  domain: string,
  path: string,
  file: Blob,
  createOnly: boolean,
): Promise<UploadedReflectionAsset> {
  const type = { "Content-Type": file.type || "application/octet-stream" };
  const payload = await api<unknown>(assetRoute(domain, path), {
    method: "PUT",
    headers: createOnly ? { ...type, "If-None-Match": "*" } : type,
    body: file,
  });
  return {
    ...readUploaded(payload, path, file.size),
    created: asObject(payload)?.created === true,
  };
}

/**
 * A new file under a path the upload flow picked as free. Create-only: when
 * somebody stored other bytes there since the listing, the server answers 412
 * and the upload flow tries the next free name; the same bytes answer 200 with
 * `unchanged: true`.
 */
export async function uploadReflectionAsset(
  domain: string,
  path: string,
  file: Blob,
): Promise<UploadedReflectionAsset> {
  return putReflectionAsset(domain, path, file, true);
}

/**
 * New bytes for a file that exists, under its own path: a curator's Replace.
 * Kept apart from {@link uploadReflectionAsset} on purpose, so the create-only
 * precondition of new uploads never refuses a replace.
 */
export async function replaceReflectionAsset(
  domain: string,
  path: string,
  file: Blob,
): Promise<UploadedReflectionAsset> {
  return putReflectionAsset(domain, path, file, false);
}

export async function deleteReflectionAsset(
  domain: string,
  path: string,
): Promise<void> {
  await api(assetRoute(domain, path), { method: "DELETE" });
}

export interface AssetMoveReceipt extends MoveReceipt {
  from: string;
  /** Pages whose link was rewritten to the new path. */
  linksRewritten: number;
  /** A sentence from the server when the file moved but its index row did not follow. */
  note: string | null;
}

export async function moveReflectionAsset(
  domain: string,
  from: string,
  to: string,
): Promise<AssetMoveReceipt> {
  const r = asObject(
    await api<unknown>(`${base(domain)}/reflection/move-asset`, {
      method: "POST",
      body: JSON.stringify({ from, to }),
    }),
  );
  return {
    from: asString(r?.from) ?? from,
    to: asString(r?.to) ?? to,
    linksRewritten: asNumber(r?.links_rewritten) ?? 0,
    linksFailed: readLinksFailed(r?.links_failed),
    note: asString(r?.note),
  };
}

/** Said when a page links an engram attachment (proposal; see the B9 plan, open question 4). */
export const ENGRAM_FILE =
  "This file is not in the Reflection. A curator or an agent copies it into the Reflection's files.";

/**
 * The Reflection's file store for the page at `pagePath`: its listing, the
 * routes, and the page-relative links core's `classify_target` reads. Callers
 * pass a memoized home. Lazy only: the link rules are not in the entry bundle.
 * `versions` (path to sha256, {@link changedVersions} of the listing) makes
 * `url` name each file's current bytes.
 */
export function reflectionAssetHome(
  domain: string,
  pagePath: string,
  versions?: ReadonlyMap<string, string>,
): AssetHome {
  return {
    key: reflectionAssetsKey(domain),
    list: () => fetchReflectionAssets(domain),
    upload: (path, file) => uploadReflectionAsset(domain, path, file),
    replace: (path, file) => replaceReflectionAsset(domain, path, file),
    remove: (path) => deleteReflectionAsset(domain, path),
    // The version is for the browser only: a replaced file keeps its path,
    // so without it an <img> and the editor's preview keep the old picture.
    // Only the URL carries it; `linkTo` and `resolve` never do, so no
    // document is ever written with it.
    url: (path) => {
      return versionedUrl(
        reflectionAssetUrl(domain, path),
        versions?.get(path),
      );
    },
    resolve: (target) => {
      const r = reflectionTargetOf(target, pagePath);
      return r.kind === "reflection" ? r.path : null;
    },
    refused: (target) =>
      reflectionTargetOf(target, pagePath).kind === "engram"
        ? ENGRAM_FILE
        : null,
    linkTo: (path) => relativeTo(pagePath, path),
  };
}

/**
 * Every open thread in the tree, pact included: the count the Reflection
 * home links to the review screen with, and the sidebar's Review badge.
 */
export function openThreadCount(tree: ReflectionTree): number {
  const walk = (nodes: TreeNode[]): number =>
    nodes.reduce(
      (sum, node) =>
        sum + (node.kind === "folder" ? walk(node.children) : node.openThreads),
      0,
    );
  return tree.pact.openThreads + walk(tree.nodes);
}

/** Someone who wrote in a thread. */
export interface HomeThreadPerson {
  name: string;
  agent: boolean;
  /** The account's display name, null when it has none other than its login. */
  display?: string | null;
}

/** One open thread, as the Reflection home draws it: no entries. */
export interface HomeThread {
  id: string;
  /** The quoted passage, or null for a whole section. */
  quote: string | null;
  waitingOn: "people" | "agent";
  openedAt: string;
  /** Everyone who wrote in it, once, in the order they first wrote. */
  people: HomeThreadPerson[];
}

/** One page's open threads, as the Reflection home draws them. */
export interface HomeThreadGroup {
  path: string;
  title: string;
  threads: HomeThread[];
}

/** Exactly what the Reflection home needs of the review. */
export interface ReflectionHomeSummary {
  waitingForAgent: number;
  waitingForPeople: number;
  pagesToUpdate: number;
  openByPage: HomeThreadGroup[];
}

function readHomeThread(value: unknown): HomeThread | null {
  const t = asObject(value);
  const id = asString(t?.id);
  if (id === null) {
    return null;
  }
  return {
    id,
    quote: asString(t?.quote),
    waitingOn: asString(t?.waiting_on) === "people" ? "people" : "agent",
    openedAt: asString(t?.opened_at) ?? "",
    people: asArray(t?.people).flatMap((p) => {
      const person = asObject(p);
      const name = asString(person?.name);
      return name === null
        ? []
        : [
            {
              name,
              agent: person?.agent === true,
              ...optionalDisplay("display", asString(person?.display)),
            },
          ];
    }),
  };
}

/** Read `GET .../reflection/summary`. */
export function readSummary(payload: unknown): ReflectionHomeSummary {
  const r = asObject(payload);
  return {
    waitingForAgent: asNumber(r?.waiting_for_the_agent) ?? 0,
    waitingForPeople: asNumber(r?.waiting_for_people) ?? 0,
    pagesToUpdate: asNumber(r?.pages_to_update) ?? 0,
    openByPage: asArray(r?.open_by_page).flatMap((g) => {
      const group = asObject(g);
      const path = asString(group?.path);
      return path === null
        ? []
        : [
            {
              path,
              title: asString(group?.title) ?? path,
              threads: asArray(group?.threads)
                .map(readHomeThread)
                .filter((t): t is HomeThread => t !== null),
            },
          ];
    }),
  };
}

/** `GET .../reflection/summary`: the home's cut of the review. */
export async function fetchSummary(
  domain: string,
): Promise<ReflectionHomeSummary> {
  return readSummary(await api<unknown>(`${base(domain)}/reflection/summary`));
}

/**
 * The summary's cache key, under the review's: whatever refreshes the review
 * (a thread step, a save) refreshes the home too.
 */
export function reflectionSummaryKey(domain: string): readonly unknown[] {
  return [...reflectionReviewKey(domain), "summary"];
}

/**
 * What the Reflection home reads of the review, from the summary route: the
 * counts and the open threads by page, without the review's queue and thread
 * entries. A failure (an older server answers 404) leaves `data` undefined,
 * and the home falls back to the tree's own count.
 */
export function useReflectionHomeSummary(domain: string): {
  data: ReflectionHomeSummary | undefined;
} {
  const summary = useQuery({
    queryKey: reflectionSummaryKey(domain),
    queryFn: () => fetchSummary(domain),
  });
  return { data: summary.data };
}
