/**
 * One domain's Reflection takeover: its status, kept fresh while something
 * runs, and the four things an instance admin can do about it.
 *
 * One mutation for all four, because they exclude each other: while one is on
 * its way nothing else can be pressed, and the last failure belongs to the
 * press that caused it. None is sent twice by itself, since a failed start
 * has checked a whole backup before it answered.
 */

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useEffect, useRef, useState } from "react";

import { syncStatusKey } from "../api/admin";
import { ApiProblem } from "../api/client";
import { manifestKey } from "../api/domain";
import { invalidateReflection } from "../api/reflectionDomains";
import {
  LOOKING_POLL_MS,
  TAKEOVERS_KEY,
  cancelTakeover,
  fetchTakeover,
  resolveTakeover,
  startTakeover,
  takeoverKey,
  takeoverPollMs,
} from "../api/reflectionTakeover";
import type {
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
  /** Whether the status is being read right now. */
  fetching: boolean;
  /** What was pressed and has not answered yet. */
  busy: TakeoverAct | null;
  /** Gone as soon as the takeover moves on from where it was pressed. */
  problem: TakeoverProblem | null;
  /** `answered` is called once the press has ended, whichever way, and never
   *  after the caller is gone. */
  run: (act: TakeoverAct, answered?: () => void) => void;
  /** Forget a failure that is over; the look for a lost answer goes on. */
  clearProblem: () => void;
}

/** Whether asking again cannot help: signed out, no right, or no domain. */
function isFinal(error: unknown): boolean {
  return error instanceof ApiProblem && [401, 403, 404].includes(error.status);
}

function send(domain: string, act: TakeoverAct): Promise<ReflectionTakeover> {
  switch (act) {
    case "start":
      return startTakeover(domain);
    case "cancel":
      return cancelTakeover(domain);
    default:
      return resolveTakeover(domain, act);
  }
}

/**
 * Whether the press may have worked all the same: no answer came, or one that
 * is not the server's own, such as a proxy's that stopped waiting. A start
 * checks a whole backup before it answers and goes on without its client, so
 * this is an ordinary end of one that worked.
 */
function isUnanswered(error: Error): boolean {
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
): ReflectionTakeoverState {
  const queryClient = useQueryClient();
  const [failure, setFailure] = useState<Failure | null>(null);
  const looking = failure?.outcome === "looking";
  const status = useQuery({
    queryKey: takeoverKey(domain),
    queryFn: () => fetchTakeover(domain),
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
    mutationFn: ({ act }: { act: TakeoverAct; mark: string | undefined }) =>
      send(domain, act),
    retry: false,
    onSuccess: (answer) => {
      const queryKey = takeoverKey(domain);
      // A read that left before this answer would put the old step back.
      void queryClient.cancelQueries({ queryKey, exact: true });
      queryClient.setQueryData(queryKey, answer);
    },
    onError: (error, pressed) => {
      setFailure({
        ...pressed,
        error,
        outcome: isUnanswered(error) ? "looking" : "refused",
        over: false,
      });
      // A refusal often means that the step moved on meanwhile. Only what this
      // read brings still belongs to the press.
      void refreshAfterWrite(queryClient, {
        queryKey: takeoverKey(domain),
      }).then(() => {
        setFailure((was) =>
          was?.error === error && was.outcome === "refused"
            ? { ...was, over: true }
            : was,
        );
      });
      void refreshAfterWrite(queryClient, { queryKey: TAKEOVERS_KEY });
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
  const seen = useRef(mark);
  useEffect(() => {
    const before = seen.current;
    seen.current = mark;
    if (before === undefined || before === mark) {
      return;
    }
    // The list of all domains names the step too.
    void refreshAfterWrite(queryClient, { queryKey: TAKEOVERS_KEY });
    if (step === "restoring" || step === "done" || step === "backup_held") {
      invalidateReflection(queryClient, domain);
      void refreshAfterWrite(queryClient, { queryKey: manifestKey(domain) });
      void refreshAfterWrite(queryClient, { queryKey: syncStatusKey(domain) });
    }
  }, [domain, mark, queryClient, step]);

  return {
    takeover: status.data,
    error: status.error,
    fetching: status.isFetching,
    busy: press.isPending ? press.variables.act : null,
    problem:
      failure?.outcome === "lost" && status.error !== null
        ? { ...failure, outcome: "unread" }
        : failure,
    run: (act, answered) => {
      setFailure(null);
      press.mutate(
        { act, mark },
        {
          onSettled: () => {
            answered?.();
          },
        },
      );
    },
    clearProblem: () => {
      setFailure((was) => (was?.outcome === "looking" ? was : null));
    },
  };
}
