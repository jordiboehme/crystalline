/**
 * Making this server the home of a domain's Reflection, and bringing the
 * Reflection back from GitHub. Instance admins only, on every route.
 *
 * The plain status asks GitHub nothing, so it may be read when a page opens
 * and polled while something runs ({@link takeoverPollMs}). The preview
 * downloads the backup and compares it, so it is asked only when a person is
 * about to confirm.
 *
 * A start answers as soon as its first step is saved. What fails later is in
 * the status, with the time of the next try, and the server goes on by itself.
 */

import { api, encodeSegment } from "./client";
import type {
  TakeoverChoice,
  TakeoverMode,
  TakeoverStartBody,
  TakeoverStep,
} from "./gen";
import { asArray, asNumber, asObject, asString, asStrings } from "./json";
import { reflectionStatusKey } from "./reflectionDomains";

export type { TakeoverChoice, TakeoverMode, TakeoverStep };

/** Every step the server names, so an unknown word is not drawn as one. */
const STEPS: readonly TakeoverStep[] = [
  "none",
  "changing_home",
  "waiting_merge",
  "restoring",
  "done",
  "declined",
  "backup_held",
];

/** Where the takeover of one domain's Reflection stands. */
export interface ReflectionTakeover {
  /** Null when the server cannot read its record; `lastError` says why. */
  step: TakeoverStep | null;
  /** Null when neither is offered: no GitHub repository, or no Reflection. */
  mode: TakeoverMode | null;
  /** Why none can start now, in the server's sentence. */
  refusal: string | null;
  /** The pull request that waits for its merge. */
  number: number | null;
  url: string | null;
  /** The home before the last takeover. */
  oldHome: string | null;
  /** How many files were restored; in a preview, how many would be. */
  files: number;
  /** The folder on the server that keeps the old Reflection. */
  setAside: string | null;
  finishedAt: string | null;
  /** Why the last try failed, or what the takeover waits for. */
  lastError: string | null;
  nextTry: string | null;
  /** Whether the server has something to cancel. */
  canCancel: boolean;
}

export interface TooLargeFile {
  path: string;
  bytes: number;
}

/** One domain whose home is another server, or whose takeover from it runs. */
export interface ReflectionTakeoverRow {
  domain: string;
  /** The other server, also while the takeover from it runs. */
  home: string;
  /** Null when the server cannot read its record; `lastError` says why. */
  step: TakeoverStep | null;
  /** Why it cannot be taken over now, in the server's sentence. */
  refusal: string | null;
  number: number | null;
  url: string | null;
  lastError: string | null;
  nextTry: string | null;
  canCancel: boolean;
}

/** What a start would do. The paths are below the Reflection folder. */
export interface ReflectionTakeoverPreview {
  mode: TakeoverMode;
  /** The home the MANIFEST on GitHub names now; null when it names none. */
  home: string | null;
  newHome: string;
  evolveMoves: boolean;
  /** The server evolve runs on now; null when none is named. */
  evolveHome: string | null;
  /** Null when the backup branch does not tell. */
  backupAt: string | null;
  files: number;
  onlyHere: string[];
  differs: string[];
  tooLarge: TooLargeFile[];
  /** A commit onto the connected branch rather than a pull request. */
  direct: boolean;
}

/** How many files here a start would set aside. */
export function setAsideCount(preview: ReflectionTakeoverPreview): number {
  return preview.onlyHere.length + preview.differs.length;
}

function readMode(value: unknown): TakeoverMode | null {
  return value === "take_over" || value === "restore" ? value : null;
}

export function readTakeover(payload: unknown): ReflectionTakeover {
  const record = asObject(payload);
  return {
    step: STEPS.find((step) => step === record?.step) ?? null,
    mode: readMode(record?.mode),
    refusal: asString(record?.refusal),
    number: asNumber(record?.number),
    url: asString(record?.url),
    oldHome: asString(record?.old_home),
    files: asNumber(record?.files) ?? 0,
    setAside: asString(record?.set_aside),
    finishedAt: asString(record?.finished_at),
    lastError: asString(record?.last_error),
    nextTry: asString(record?.next_try),
    canCancel: record?.can_cancel === true,
  };
}

export function readTakeoverPreview(
  payload: unknown,
): ReflectionTakeoverPreview {
  const record = asObject(payload);
  return {
    mode: readMode(record?.mode) ?? "take_over",
    home: asString(record?.home),
    newHome: asString(record?.new_home) ?? "",
    evolveMoves: record?.evolve_moves === true,
    evolveHome: asString(record?.evolve_home),
    backupAt: asString(record?.backup_at),
    files: asNumber(record?.files) ?? 0,
    onlyHere: asStrings(record?.only_here),
    differs: asStrings(record?.differs),
    tooLarge: asArray(record?.too_large).flatMap((value) => {
      const row = asObject(value);
      const path = asString(row?.path);
      return path === null ? [] : [{ path, bytes: asNumber(row?.bytes) ?? 0 }];
    }),
    direct: record?.direct === true,
  };
}

export function readTakeovers(payload: unknown): ReflectionTakeoverRow[] {
  return asArray(asObject(payload)?.domains).flatMap((value) => {
    const row = asObject(value);
    const domain = asString(row?.domain);
    if (domain === null) {
      return [];
    }
    // The two share their names, so one reader knows them.
    const { step, refusal, number, url, lastError, nextTry, canCancel } =
      readTakeover(value);
    return [
      {
        domain,
        home: asString(row?.home) ?? "",
        step,
        refusal,
        number,
        url,
        lastError,
        nextTry,
        canCancel,
      },
    ];
  });
}

/** A row as a status, for a domain whose own status was not asked yet. */
export function takeoverOfRow(row: ReflectionTakeoverRow): ReflectionTakeover {
  return {
    step: row.step,
    mode: "take_over",
    refusal: row.refusal,
    number: row.number,
    url: row.url,
    oldHome: row.home,
    files: 0,
    setAside: null,
    finishedAt: null,
    lastError: row.lastError,
    nextTry: row.nextTry,
    canCancel: row.canCancel,
  };
}

/**
 * One server for every way a person writes its address: spaces around it, a
 * slash at its end and the case of its name do not matter.
 */
export function homeKey(address: string): string {
  const typed = address.trim();
  let plain = typed;
  try {
    plain = new URL(typed).href;
  } catch {
    // No address at all: it is compared as it is.
  }
  return plain.replace(/\/+$/, "");
}

/** The list of every domain another server is the home of. */
export const TAKEOVERS_KEY = ["reflection-takeovers"] as const;

/**
 * Below the status of the Reflection on purpose: whatever makes that stale (a
 * switch in the MANIFEST, a restore that finished) makes this stale too, and
 * reading it again costs GitHub nothing.
 */
export function takeoverKey(domain: string): readonly unknown[] {
  return [...reflectionStatusKey(domain), "takeover"];
}

/** On its own, so no change event downloads the backup again. */
export function takeoverPreviewKey(domain: string): readonly unknown[] {
  return ["reflection-takeover-preview", domain];
}

/** While the server works on it. */
const WORKING_POLL_MS = 2_000;
/** While a person has to merge; the server itself looks every few minutes. */
const WAITING_POLL_MS = 15_000;

/** While something else has to end first, such as the old folder's way back. */
export const LOOKING_POLL_MS = 5_000;

/** How soon to ask for the status again; false once nothing moves by itself. */
export function takeoverPollMs(
  takeover: ReflectionTakeover | undefined,
): number | false {
  switch (takeover?.step) {
    case "changing_home":
    case "restoring":
      return WORKING_POLL_MS;
    case "waiting_merge":
      return WAITING_POLL_MS;
    case "backup_held":
      // No event tells that the reason against the choices is gone.
      return takeover.refusal === null ? false : LOOKING_POLL_MS;
    default:
      return false;
  }
}

/** Whether a takeover is on its way, so no other can start. */
export function takeoverRuns(step: TakeoverStep | null | undefined): boolean {
  return (
    step === "changing_home" || step === "waiting_merge" || step === "restoring"
  );
}

function path(domain: string): string {
  return `/domains/${encodeSegment(domain)}/reflection/takeover`;
}

/** Asks GitHub nothing. */
export async function fetchTakeovers(): Promise<ReflectionTakeoverRow[]> {
  return readTakeovers(await api<unknown>("/reflection/takeovers"));
}

export async function fetchTakeover(
  domain: string,
): Promise<ReflectionTakeover> {
  return readTakeover(await api<unknown>(path(domain)));
}

/** Asks GitHub and downloads the backup: only for a person who confirms. */
export async function fetchTakeoverPreview(
  domain: string,
): Promise<ReflectionTakeoverPreview> {
  return readTakeoverPreview(
    await api<unknown>(`${path(domain)}?preview=true`),
  );
}

/** What a person confirmed: the mode and the home the preview named. */
export type ConfirmedTakeover = TakeoverStartBody;

/** Refused, with nothing started, when GitHub says something else by now. */
export async function startTakeover(
  domain: string,
  confirmed: ConfirmedTakeover,
): Promise<ReflectionTakeover> {
  return readTakeover(
    await api<unknown>(path(domain), {
      method: "POST",
      body: JSON.stringify(confirmed),
    }),
  );
}

export async function cancelTakeover(
  domain: string,
): Promise<ReflectionTakeover> {
  return readTakeover(await api<unknown>(path(domain), { method: "DELETE" }));
}

/** Settle a backup that is on hold. */
export async function resolveTakeover(
  domain: string,
  choice: TakeoverChoice,
): Promise<ReflectionTakeover> {
  return readTakeover(
    await api<unknown>(`${path(domain)}/resolve`, {
      method: "POST",
      body: JSON.stringify({ choice }),
    }),
  );
}
