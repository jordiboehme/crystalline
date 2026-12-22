/**
 * Several Reflections taken over from one page: which domains are selected,
 * what their checks found, and whose start is on its way. Only the order and
 * the rules; `useTakeoverBatch` asks the server, and each row sends its own
 * start when its turn comes.
 *
 * One check at a time and one start at a time, because each of them makes the
 * server download a whole backup. A check that already runs cannot be called
 * back; when its domain is no longer selected, its answer is dropped.
 */

import type { ReflectionTakeoverPreview } from "../api/reflectionTakeover";
import { homeKey } from "../api/reflectionTakeover";

export type CheckResult =
  | { state: "passed"; preview: ReflectionTakeoverPreview }
  | { state: "failed"; error: Error };

/** Why a start whose turn came was not sent. */
export type Unsent =
  /** The home is this server by now, so a start would only restore. */
  | "home_here"
  /** Its status could not be read. */
  | "unread";

/** A domain with the address of its old server. */
export interface FromServer {
  domain: string;
  home: string;
}

export interface Batch {
  selected: readonly string[];
  /** The finished checks of selected domains. */
  results: Readonly<Record<string, CheckResult>>;
  toCheck: readonly string[];
  /** A new object for every check, so a repeated one is a new one. */
  checking: { domain: string } | null;
  /** The starts without an answer; the first one has its turn. */
  starts: readonly FromServer[];
  /** The domains whose own status is asked, with their old server. */
  followed: Readonly<Record<string, string>>;
  unsent: Readonly<Record<string, Unsent>>;
  /** How many of this round are behind us. */
  checksDone: number;
  startsDone: number;
  /** Whether a round of starts has ended, and nothing was checked since. */
  started: boolean;
}

export const EMPTY_BATCH: Batch = {
  selected: [],
  results: {},
  toCheck: [],
  checking: null,
  starts: [],
  followed: {},
  unsent: {},
  checksDone: 0,
  startsDone: 0,
  started: false,
};

export type BatchAction =
  | { type: "select"; domains: readonly string[]; on: boolean }
  /** Check what is selected and has no good result, in the page's order. */
  | { type: "check"; order: readonly string[] }
  | { type: "checked"; domain: string; result: CheckResult }
  | { type: "start"; domains: readonly string[]; home: string }
  | { type: "answered"; domain: string; unsent?: Unsent }
  /** What the server's list allows now. */
  | {
      type: "listed";
      choosable: readonly string[];
      running: readonly FromServer[];
    };

export function batchReducer(batch: Batch, action: BatchAction): Batch {
  const next = apply(batch, action);
  return next === batch ? batch : advance(next);
}

function apply(batch: Batch, action: BatchAction): Batch {
  switch (action.type) {
    case "select": {
      if (!action.on) {
        return deselect(batch, action.domains);
      }
      return {
        ...batch,
        selected: [...new Set([...batch.selected, ...action.domains])],
        unsent: without(batch.unsent, action.domains),
      };
    }
    case "check": {
      const more = action.order.filter(
        (domain) =>
          batch.selected.includes(domain) &&
          batch.results[domain]?.state !== "passed" &&
          batch.checking?.domain !== domain &&
          !batch.toCheck.includes(domain),
      );
      const idle = batch.checking === null && batch.toCheck.length === 0;
      return {
        ...batch,
        results: without(batch.results, more),
        toCheck: [...batch.toCheck, ...more],
        checksDone: idle ? 0 : batch.checksDone,
        started: more.length === 0 && batch.started,
      };
    }
    case "checked":
      return {
        ...batch,
        checking: null,
        checksDone: batch.checksDone + 1,
        results: batch.selected.includes(action.domain)
          ? { ...batch.results, [action.domain]: action.result }
          : batch.results,
      };
    case "start": {
      const { domains, home } = action;
      return {
        ...deselect(batch, domains),
        starts: [
          ...batch.starts,
          ...domains
            .filter((domain) => !batch.starts.some((s) => s.domain === domain))
            .map((domain) => ({ domain, home })),
        ],
        startsDone: batch.starts.length === 0 ? 0 : batch.startsDone,
        unsent: without(batch.unsent, domains),
      };
    }
    case "answered": {
      const { domain, unsent } = action;
      const starts = batch.starts.filter((s) => s.domain !== domain);
      return {
        ...batch,
        starts,
        startsDone: batch.startsDone + 1,
        started: starts.length === 0 || batch.started,
        unsent:
          unsent === undefined
            ? batch.unsent
            : { ...batch.unsent, [domain]: unsent },
        followed:
          unsent === "unread"
            ? without(batch.followed, [domain])
            : batch.followed,
      };
    }
    case "listed": {
      const gone = batch.selected.filter(
        (domain) => !action.choosable.includes(domain),
      );
      const running = action.running.filter(
        ({ domain }) => batch.followed[domain] === undefined,
      );
      if (gone.length + running.length === 0) {
        return batch;
      }
      return {
        ...deselect(batch, gone),
        followed: {
          ...batch.followed,
          ...Object.fromEntries(
            running.map(({ domain, home }) => [domain, home]),
          ),
        },
      };
    }
  }
}

/** Give the next check, or the next start, its turn. */
function advance(batch: Batch): Batch {
  const [start] = batch.starts;
  if (start !== undefined) {
    return batch.followed[start.domain] === start.home
      ? batch
      : {
          ...batch,
          followed: { ...batch.followed, [start.domain]: start.home },
        };
  }
  const [domain, ...toCheck] = batch.toCheck;
  return batch.checking === null && domain !== undefined
    ? { ...batch, checking: { domain }, toCheck }
    : batch;
}

function deselect(batch: Batch, domains: readonly string[]): Batch {
  const stays = (domain: string) => !domains.includes(domain);
  return {
    ...batch,
    selected: batch.selected.filter(stays),
    results: without(batch.results, domains),
    toCheck: batch.toCheck.filter(stays),
  };
}

function without<T>(
  record: Readonly<Record<string, T>>,
  keys: readonly string[],
): Readonly<Record<string, T>> {
  return Object.fromEntries(
    Object.entries(record).filter(([key]) => !keys.includes(key)),
  );
}

/** Where the check of one domain is; undefined when it has none. */
export function checkOf(
  batch: Batch,
  domain: string,
): CheckResult | "waiting" | "running" | undefined {
  if (!batch.selected.includes(domain)) {
    return undefined;
  }
  if (batch.checking?.domain === domain) {
    return "running";
  }
  return batch.toCheck.includes(domain) ? "waiting" : batch.results[domain];
}

/** How many selected domains have no finished check. */
export function uncheckedCount(batch: Batch): number {
  return batch.selected.filter((domain) => {
    const check = checkOf(batch, domain);
    return check === undefined || typeof check === "string";
  }).length;
}

/** Whether "Check selected" has something to do. */
export function canCheck(batch: Batch): boolean {
  return batch.selected.some((domain) => {
    const check = checkOf(batch, domain);
    return (
      check === undefined ||
      (typeof check === "object" && check.state === "failed")
    );
  });
}

/**
 * The selected domains that can be taken over, by old server; none before
 * every selected domain has its answer. The home is the one the check read on
 * GitHub, which is newer than the one in the list.
 */
export function groupsToConfirm(
  batch: Batch,
): { home: string; domains: string[] }[] {
  if (uncheckedCount(batch) > 0) {
    return [];
  }
  const groups = new Map<string, { home: string; domains: string[] }>();
  for (const domain of batch.selected.toSorted()) {
    const check = batch.results[domain];
    if (
      check?.state !== "passed" ||
      check.preview.mode !== "take_over" ||
      check.preview.home === null
    ) {
      continue;
    }
    const { home } = check.preview;
    const group = groups.get(homeKey(home));
    if (group === undefined) {
      groups.set(homeKey(home), { home, domains: [domain] });
    } else {
      group.domains.push(domain);
    }
  }
  return [...groups.values()];
}

/** What is on its way now, and how far this round is; null when nothing is. */
export function progressOf(batch: Batch): {
  doing: "check" | "start";
  domain: string;
  at: number;
  of: number;
} | null {
  const [start] = batch.starts;
  if (start !== undefined) {
    return {
      doing: "start",
      domain: start.domain,
      at: batch.startsDone + 1,
      of: batch.startsDone + batch.starts.length,
    };
  }
  return batch.checking === null
    ? null
    : {
        doing: "check",
        domain: batch.checking.domain,
        at: batch.checksDone + 1,
        of: batch.checksDone + 1 + batch.toCheck.length,
      };
}
