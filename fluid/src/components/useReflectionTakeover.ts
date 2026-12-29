/**
 * One domain's Reflection takeover: its status, kept fresh while something
 * runs, and the four things an instance admin can do about it. The move of the
 * evolve home alone (`kind`) is followed the same way; it has no choices.
 *
 * One mutation for all four, because they exclude each other: while one is on
 * its way nothing else can be pressed, and the last failure belongs to the
 * press that caused it. None is sent twice by itself, since a failed start
 * has checked a whole backup before it answered.
 */

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useCallback, useEffect, useRef, useState } from "react";

import { syncStatusKey } from "../api/admin";
import { ApiProblem, isUnanswered } from "../api/client";
import { manifestKey } from "../api/domain";
import { HOME_MOVES } from "../api/homeMoves";
import type { HomeKind } from "../api/homeMoves";
import { invalidateReflection } from "../api/reflectionDomains";
import {
  LOOKING_POLL_MS,
  resolveTakeover,
  takeoverPollMs,
} from "../api/reflectionTakeover";
import type {
  ConfirmedTakeover,
  ReflectionTakeover,
  TakeoverChoice,
} from "../api/reflectionTakeover";
import { refreshAfterWrite } from "../query/refreshAfterWrite";

export type TakeoverAct = "start" | "cancel" | TakeoverChoice;

/** A failed press, with what was pressed. */
export interface TakeoverProblem {
  act: TakeoverAct;
  error: Error;
  /**
   * `refused`: the server said no, and nothing happened. `looking`: its answer
   * did not arrive, and the status is read until something moves. `lost`: that
   * was given up, and nothing had changed. `unread`: given up as well, but the
   * last read of the status failed, so nobody knows.
   */
  outcome: "refused" | "looking" | "lost" | "unread";
  /** Whether nothing that happens from here on follows from the press. */
  over: boolean;
}

export interface ReflectionTakeoverState {
  /** Undefined until the first answer. */
  takeover: ReflectionTakeover | undefined;
  /** Why the status could not be read; the last answer stays beside it. */
  error: Error | null;
  /** Read the status now, past every cache; null when that failed, also when
   *  an older answer is there. */
  read: () => Promise<ReflectionTakeover | null>;
  /** What was pressed and has not answered yet. */
  busy: TakeoverAct | null;
  /** Gone as soon as the takeover moves on from where it was pressed. */
  problem: TakeoverProblem | null;
  run: (act: Exclude<TakeoverAct, "start">) => void;
  /** Start what the preview said. `answered` is called once the press has
   *  ended, whichever way, and never after the caller is gone. */
  start: (confirmed: ConfirmedTakeover, answered?: () => void) => void;
  /** Forget a failure that is over; the look for a lost answer goes on. */
  clearProblem: () => void;
}

/** Whether asking again cannot help: signed out, no right, or no domain. */
function isFinal(error: unknown): boolean {
  return error instanceof ApiProblem && [401, 403, 404].includes(error.status);
}

/** What was pressed, with what the server needs for it. */
type Press =
  | { act: "start"; confirmed: ConfirmedTakeover }
  | { act: Exclude<TakeoverAct, "start"> };

function send(
  kind: HomeKind,
  domain: string,
  press: Press,
): Promise<ReflectionTakeover> {
  switch (press.act) {
    case "start":
      return HOME_MOVES[kind].start(domain, press.confirmed);
    case "cancel":
      return HOME_MOVES[kind].cancel(domain);
    default:
      return resolveTakeover(domain, press.act);
  }
}

/** How long the page looks for the effect of a press without an answer. */
const LOOK_FOR_MS = 10 * 60_000;

/** What tells one state of a takeover from the next, also at the same step. */
function markOf(takeover: ReflectionTakeover | undefined): string | undefined {
  return takeover === undefined
    ? undefined
    : JSON.stringify([
        takeover.step,
        takeover.number,
        takeover.finishedAt,
        takeover.setAside,
      ]);
}

/** A failed press, and the state it was pressed at. */
interface Failure extends TakeoverProblem {
  outcome: "refused" | "looking" | "lost";
  mark: string | undefined;
}

/**
 * `enabled` is whether to ask at all; only an instance admin may. A caller
 * that put a status into the cache itself says with `freshMs` how long that
 * one needs no second read.
 */
export function useReflectionTakeover(
  domain: string,
  enabled: boolean,
  freshMs = 0,
  kind: HomeKind = "reflection",
): ReflectionTakeoverState {
  const { listKey, statusKey, fetchStatus } = HOME_MOVES[kind];
  // While one kind runs the other refuses, and both stand in one danger zone.
  // Its status is read with this one's, which asks only this server.
  const { statusKey: otherStatusKey } =
    HOME_MOVES[kind === "evolve" ? "reflection" : "evolve"];
  const queryClient = useQueryClient();
  const [failure, setFailure] = useState<Failure | null>(null);
  const looking = failure?.outcome === "looking";
  const status = useQuery({
    queryKey: statusKey(domain),
    queryFn: () => fetchStatus(domain),
    enabled,
    staleTime: freshMs,
    refetchInterval: (query) => {
      if (isFinal(query.state.error)) {
        return false;
      }
      const poll = takeoverPollMs(query.state.data);
      return looking
        ? Math.min(poll || LOOKING_POLL_MS, LOOKING_POLL_MS)
        : poll;
    },
  });
  const step = status.data?.step;
  const mark = markOf(status.data);

  const press = useMutation({
    mutationFn: ({ press }: { press: Press; mark: string | undefined }) =>
      send(kind, domain, press),
    retry: false,
    // Offline it fails at once, as a lost answer. Kept for later, it would go
    // out when nobody expects it any more.
    networkMode: "always",
    onSuccess: (answer) => {
      const queryKey = statusKey(domain);
      // A read that left before this answer would put the old step back.
      void queryClient.cancelQueries({ queryKey, exact: true });
      queryClient.setQueryData(queryKey, answer);
    },
    onError: (error, pressed) => {
      setFailure({
        act: pressed.press.act,
        mark: pressed.mark,
        error,
        outcome: isUnanswered(error) ? "looking" : "refused",
        over: false,
      });
      // A refusal often means that the step moved on meanwhile. Only what this
      // read brings still belongs to the press.
      void refreshAfterWrite(queryClient, {
        queryKey: statusKey(domain),
      }).then(() => {
        setFailure((was) =>
          was?.error === error && was.outcome === "refused"
            ? { ...was, over: true }
            : was,
        );
      });
      void refreshAfterWrite(queryClient, { queryKey: listKey });
      // The refusal can be the other kind's, started by somebody else.
      void refreshAfterWrite(queryClient, { queryKey: otherStatusKey(domain) });
    },
  });

  // A failure belongs to the state it was pressed at. Once that moved on it is
  // dropped for good, so it cannot come back when the same step does.
  if (failure !== null && failure.mark !== mark) {
    setFailure(null);
  }
  useEffect(() => {
    if (!looking) {
      return;
    }
    const timer = setTimeout(() => {
      setFailure((was) =>
        was === null ? null : { ...was, outcome: "lost", over: true },
      );
    }, LOOK_FOR_MS);
    return () => {
      clearTimeout(timer);
    };
  }, [looking]);

  // Once the home or the folder changed, everything drawn from them is old:
  // the Reflection and its state, the MANIFEST's policies and the sync card.
  // The evolve home is not the Reflection's, but says where the loop runs.
  const seen = useRef(mark);
  useEffect(() => {
    const before = seen.current;
    seen.current = mark;
    if (before === undefined || before === mark) {
      return;
    }
    // The list of all domains names the step too.
    void refreshAfterWrite(queryClient, { queryKey: listKey });
    void refreshAfterWrite(queryClient, { queryKey: otherStatusKey(domain) });
    if (kind === "evolve") {
      void refreshAfterWrite(queryClient, { queryKey: manifestKey(domain) });
      void refreshAfterWrite(queryClient, { queryKey: syncStatusKey(domain) });
      void refreshAfterWrite(queryClient, {
        // Whatever was asked for (`automationKey`).
        queryKey: ["automation", domain],
      });
    } else if (
      step === "restoring" ||
      step === "done" ||
      step === "backup_held"
    ) {
      invalidateReflection(queryClient, domain);
      void refreshAfterWrite(queryClient, { queryKey: manifestKey(domain) });
      void refreshAfterWrite(queryClient, { queryKey: syncStatusKey(domain) });
    }
  }, [domain, kind, listKey, mark, otherStatusKey, queryClient, step]);

  const { refetch } = status;
  const read = useCallback(async () => {
    const { data, isSuccess } = await refetch();
    return isSuccess ? data : null;
  }, [refetch]);

  function begin(what: Press, answered?: () => void) {
    setFailure(null);
    // From the cache: right after a `read` its answer is not drawn yet.
    const pressedAt = markOf(
      queryClient.getQueryData<ReflectionTakeover>(statusKey(domain)),
    );
    press.mutate(
      { press: what, mark: pressedAt },
      {
        onSettled: () => {
          answered?.();
        },
      },
    );
  }

  return {
    takeover: status.data,
    error: status.error,
    read,
    busy: press.isPending ? press.variables.press.act : null,
    problem:
      failure?.outcome === "lost" && status.error !== null
        ? { ...failure, outcome: "unread" }
        : failure,
    run: (act) => {
      begin({ act });
    },
    start: (confirmed, answered) => {
      begin({ act: "start", confirmed }, answered);
    },
    clearProblem: () => {
      setFailure((was) => (was?.outcome === "looking" ? was : null));
    },
  };
}
