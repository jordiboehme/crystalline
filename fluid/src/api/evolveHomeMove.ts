/**
 * Making this server the evolve home of a domain, and nothing else: a
 * Reflection stays where it is. Instance admins only, on every route.
 *
 * The steps are those of a takeover up to the merge, so an answer is read into
 * its shape ({@link ReflectionTakeover}) and one hook and one row serve both.
 * No route here asks GitHub anything except a start and a cancel.
 */

import { api, encodeSegment } from "./client";
import { asObject, asString } from "./json";
import { readTakeover, readTakeovers } from "./reflectionTakeover";
import type {
  ConfirmedTakeover,
  ReflectionTakeover,
  ReflectionTakeoverRow,
} from "./reflectionTakeover";

/** The list of every domain another server is the evolve home of. */
export const EVOLVE_MOVES_KEY = ["evolve-home-moves"] as const;

export function evolveMoveKey(domain: string): readonly unknown[] {
  return ["evolve-home-move", domain];
}

/**
 * Without another server as the home nothing can move, which is what the mode
 * `restore` says of a takeover. A home that is there is the old one, as in a
 * row of the list (`takeoverOfRow`): the last move may have had another.
 */
function readEvolveMove(payload: unknown): ReflectionTakeover {
  const home = asString(asObject(payload)?.home);
  const move = readTakeover(payload);
  return {
    ...move,
    mode: home === null ? "restore" : "take_over",
    oldHome: home ?? move.oldHome,
  };
}

function path(domain: string): string {
  return `/domains/${encodeSegment(domain)}/evolve-home/move`;
}

export async function fetchEvolveMoves(): Promise<ReflectionTakeoverRow[]> {
  return readTakeovers(await api<unknown>("/evolve-home/moves"));
}

export async function fetchEvolveMove(
  domain: string,
): Promise<ReflectionTakeover> {
  return readEvolveMove(await api<unknown>(path(domain)));
}

/** Refused, with nothing started, when GitHub names another home by now. */
export async function startEvolveMove(
  domain: string,
  { home }: ConfirmedTakeover,
): Promise<ReflectionTakeover> {
  return readEvolveMove(
    await api<unknown>(path(domain), {
      method: "POST",
      body: JSON.stringify({ home }),
    }),
  );
}

export async function cancelEvolveMove(
  domain: string,
): Promise<ReflectionTakeover> {
  return readEvolveMove(await api<unknown>(path(domain), { method: "DELETE" }));
}
