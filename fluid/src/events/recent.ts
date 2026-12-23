/**
 * What the reading page says under its title for a minute: the last change
 * the stream announced for the engram it shows. An external store rather
 * than provider state, so one event re-renders the one page that reads its
 * key and nothing else.
 */

import { createContext, use, useSyncExternalStore } from "react";

import type { EngramChange } from "../api/events";

export interface RecentChange {
  /** `moved_away` is what the page at the OLD address sees, with `to` set. */
  kind: "updated" | "moved_here" | "moved_away";
  actor: string | null;
  /** The name a person reads for `actor`, when it is another one. */
  actorDisplay?: string | null;
  /** Whether `actorDisplay` names an agent. */
  actorAgent?: boolean;
  /** `Date.now()` when the frame arrived. */
  at: number;
  to: string | null;
}

const key = (domain: string, permalink: string) =>
  `${domain}\u0000${permalink}`;

/**
 * How long an entry is kept: the status line's own sixty seconds. Older
 * entries are dropped on the next `note`, so a tab open for days on a busy
 * instance holds only what changed in the last minute.
 */
export const RECENT_TTL_MS = 60_000;

export class RecentChanges {
  private entries = new Map<string, RecentChange>();
  private listeners = new Set<() => void>();

  note(change: EngramChange): void {
    const at = Date.now();
    for (const [entry, value] of this.entries) {
      if (at - value.at >= RECENT_TTL_MS) this.entries.delete(entry);
    }
    // A file under `assets/` is not an engram: its event names the file, so
    // it would record a change for a page that does not exist.
    if (change.kind === "files") return;
    if (change.kind === "moved" && change.from) {
      this.entries.set(key(change.domain, change.permalink), {
        kind: "moved_here",
        actor: change.actor,
        ...(change.actorDisplay ? { actorDisplay: change.actorDisplay } : {}),
        ...(change.actorAgent ? { actorAgent: true } : {}),
        at,
        to: null,
      });
      this.entries.set(key(change.domain, change.from.permalink), {
        kind: "moved_away",
        actor: change.actor,
        ...(change.actorDisplay ? { actorDisplay: change.actorDisplay } : {}),
        ...(change.actorAgent ? { actorAgent: true } : {}),
        at,
        to: change.permalink,
      });
    } else if (change.kind !== "deleted") {
      this.entries.set(key(change.domain, change.permalink), {
        kind: "updated",
        actor: change.actor,
        ...(change.actorDisplay ? { actorDisplay: change.actorDisplay } : {}),
        ...(change.actorAgent ? { actorAgent: true } : {}),
        at,
        to: null,
      });
    } else {
      this.entries.delete(key(change.domain, change.permalink));
    }
    for (const listener of this.listeners) listener();
  }

  /** How many entries are held; for the bound's test. */
  get size(): number {
    return this.entries.size;
  }

  get(domain: string, permalink: string): RecentChange | null {
    return this.entries.get(key(domain, permalink)) ?? null;
  }

  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  };
}

export const RecentChangesContext = createContext<RecentChanges>(
  new RecentChanges(),
);

export function useRecentChange(
  domain: string,
  permalink: string,
): RecentChange | null {
  const recent = use(RecentChangesContext);
  return useSyncExternalStore(recent.subscribe, () =>
    recent.get(domain, permalink),
  );
}
