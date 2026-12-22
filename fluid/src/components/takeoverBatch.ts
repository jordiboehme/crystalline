/**
 * Several Reflections taken over from one page: which domains are selected,
 * what their checks found, and whose start is on its way. Only the order and
 * the rules; `useTakeoverBatch` asks the server, and each row sends its own
 * start when its turn comes.
 *
 * One check at a time and one start at a time, because each of them makes the
 * server download a whole backup. A check that already runs cannot be called
 * back; when its domain is no longer selected, its answer is dropped.
 *
 * A check counts for the home the server's list named when it began. The list
 * is held against that one and not against the home the check read, because
 * the list can be behind GitHub. A home that moved on GitHub only is refused
 * by the server, which gets the confirmed home with every start.
 */

import type { ReflectionTakeoverPreview } from "../api/reflectionTakeover";
import { homeKey } from "../api/reflectionTakeover";

export type CheckResult =
  | { state: "passed"; preview: ReflectionTakeoverPreview }
  | { state: "failed"; error: Error }
  /** The list names another home than when the check began. */
  | { state: "moved" };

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
  /** The home the list names for each domain that can be chosen. */
  homes: ReadonlyMap<string, string>;
  /** The finished checks of selected domains. */
  results: ReadonlyMap<string, CheckResult>;
  toCheck: readonly string[];
  /** A new object for every check, so a repeated one is a new one. `home` is
   *  the one the list named when it began. */
  checking: { domain: string; home: string | undefined } | null;
  /** The starts without an answer; the first one has its turn. The home is
   *  the one its check read, as the server wrote it. */
  starts: readonly FromServer[];
  /** The domains whose own status is asked, with their old server. */
  followed: ReadonlyMap<string, string>;
  /** The starts that were not sent, with their old server. */
  unsent: ReadonlyMap<string, { why: Unsent; home: string }>;
  /** How many of this round are behind us. */
  checksDone: number;
  startsDone: number;
  /** Whether a round of starts has ended, and nothing was checked since. */
  started: boolean;
}

export const EMPTY_BATCH: Batch = {
  selected: [],
  homes: new Map(),
  results: new Map(),
  toCheck: [],
  checking: null,
  starts: [],
  followed: new Map(),
  unsent: new Map(),
  checksDone: 0,
  startsDone: 0,
  started: false,
};

export type BatchAction =
  | { type: "select"; domains: readonly string[]; on: boolean }
  /** Check what is selected and has no good result, in the page's order. */
  | { type: "check"; order: readonly string[] }
  | { type: "checked"; domain: string; result: CheckResult }
  /** Start those of `domains` that passed their check. */
  | { type: "start"; domains: readonly string[] }
  | { type: "answered"; domain: string; unsent?: Unsent }
  /** What the server's list allows now. */
  | {
      type: "listed";
      choosable: readonly FromServer[];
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
          batch.results.get(domain)?.state !== "passed" &&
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
    case "checked": {
      const { domain, result } = action;
      const stands = sameHome(batch.checking?.home, batch.homes.get(domain));
      return {
        ...batch,
        checking: null,
        checksDone: batch.checksDone + 1,
        results: batch.selected.includes(domain)
          ? new Map(batch.results).set(
              domain,
              stands ? result : { state: "moved" },
            )
          : batch.results,
      };
    }
    case "start": {
      const { domains } = action;
      return {
        ...deselect(batch, domains),
        starts: [
          ...batch.starts,
          ...domains.flatMap((domain) => {
            const home = homeToTake(batch, domain);
            return home === null ||
              batch.starts.some((s) => s.domain === domain)
              ? []
              : [{ domain, home }];
          }),
        ],
        startsDone: batch.starts.length === 0 ? 0 : batch.startsDone,
        unsent: without(batch.unsent, domains),
      };
    }
    case "answered": {
      const { domain, unsent: why } = action;
      const home = batch.starts.find((s) => s.domain === domain)?.home ?? "";
      const starts = batch.starts.filter((s) => s.domain !== domain);
      return {
        ...batch,
        starts,
        startsDone: batch.startsDone + 1,
        started: starts.length === 0 || batch.started,
        unsent:
          why === undefined
            ? batch.unsent
            : new Map(batch.unsent).set(domain, { why, home }),
        followed:
          why === "unread" ? without(batch.followed, [domain]) : batch.followed,
      };
    }
    case "listed": {
      const { choosable } = action;
      const running = action.running.filter(
        ({ domain }) => !batch.followed.has(domain),
      );
      const listed =
        choosable.length === batch.homes.size &&
        choosable.every(({ domain, home }) => batch.homes.get(domain) === home);
      if (listed && running.length === 0) {
        return batch;
      }
      const homes = new Map(
        choosable.map(({ domain, home }) => [domain, home]),
      );
      const rest = deselect(
        batch,
        batch.selected.filter((domain) => !homes.has(domain)),
      );
      return {
        ...rest,
        homes,
        results: new Map(
          [...rest.results].map(([domain, result]) => [
            domain,
            result.state === "passed" &&
            !sameHome(batch.homes.get(domain), homes.get(domain))
              ? { state: "moved" }
              : result,
          ]),
        ),
        followed: new Map([
          ...batch.followed,
          ...running.map(({ domain, home }) => [domain, home] as const),
        ]),
      };
    }
  }
}

/** Give the next check, or the next start, its turn. */
function advance(batch: Batch): Batch {
  const [start] = batch.starts;
  if (start !== undefined) {
    return batch.followed.get(start.domain) === start.home
      ? batch
      : {
          ...batch,
          followed: new Map(batch.followed).set(start.domain, start.home),
        };
  }
  const [domain, ...toCheck] = batch.toCheck;
  return batch.checking === null && domain !== undefined
    ? {
        ...batch,
        checking: { domain, home: batch.homes.get(domain) },
        toCheck,
      }
    : batch;
}

function sameHome(one: string | undefined, other: string | undefined): boolean {
  return one === undefined || other === undefined
    ? one === other
    : homeKey(one) === homeKey(other);
}

/** The home a takeover of this domain was checked for; null without one. */
function homeToTake(batch: Batch, domain: string): string | null {
  const check = batch.results.get(domain);
  return check?.state === "passed" && check.preview.mode === "take_over"
    ? check.preview.home
    : null;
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
  map: ReadonlyMap<string, T>,
  keys: readonly string[],
): ReadonlyMap<string, T> {
  return new Map([...map].filter(([key]) => !keys.includes(key)));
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
  return batch.toCheck.includes(domain) ? "waiting" : batch.results.get(domain);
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
      (typeof check === "object" && check.state !== "passed")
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
    const home = homeToTake(batch, domain);
    if (home === null) {
      continue;
    }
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
