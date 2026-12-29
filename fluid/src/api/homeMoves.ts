/**
 * The two homes of a domain that can move to this server, each with its own
 * routes and cache keys. What follows a move picks its entry by the kind.
 */

import {
  EVOLVE_MOVES_KEY,
  cancelEvolveMove,
  evolveMoveKey,
  fetchEvolveMove,
  fetchEvolveMoves,
  startEvolveMove,
} from "./evolveHomeMove";
import {
  TAKEOVERS_KEY,
  cancelTakeover,
  fetchTakeover,
  fetchTakeovers,
  startTakeover,
  takeoverKey,
} from "./reflectionTakeover";
import type {
  ConfirmedTakeover,
  ReflectionTakeover,
  ReflectionTakeoverRow,
} from "./reflectionTakeover";

/** `reflection` takes the evolve home along when both are the same server. */
export type HomeKind = "reflection" | "evolve";

export interface HomeMoves {
  listKey: readonly unknown[];
  fetchList: () => Promise<ReflectionTakeoverRow[]>;
  statusKey: (domain: string) => readonly unknown[];
  fetchStatus: (domain: string) => Promise<ReflectionTakeover>;
  start: (
    domain: string,
    confirmed: ConfirmedTakeover,
  ) => Promise<ReflectionTakeover>;
  cancel: (domain: string) => Promise<ReflectionTakeover>;
}

export const HOME_MOVES: Record<HomeKind, HomeMoves> = {
  reflection: {
    listKey: TAKEOVERS_KEY,
    fetchList: fetchTakeovers,
    statusKey: takeoverKey,
    fetchStatus: fetchTakeover,
    start: startTakeover,
    cancel: cancelTakeover,
  },
  evolve: {
    listKey: EVOLVE_MOVES_KEY,
    fetchList: fetchEvolveMoves,
    statusKey: evolveMoveKey,
    fetchStatus: fetchEvolveMove,
    start: startEvolveMove,
    cancel: cancelEvolveMove,
  },
};
