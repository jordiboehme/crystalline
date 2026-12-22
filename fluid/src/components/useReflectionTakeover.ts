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
import { useEffect, useRef } from "react";

import { syncStatusKey } from "../api/admin";
import { ApiProblem } from "../api/client";
import { manifestKey } from "../api/domain";
import { invalidateReflection } from "../api/reflectionDomains";
import {
  cancelTakeover,
  fetchTakeover,
  resolveTakeover,
  startTakeover,
  takeoverKey,
  takeoverPollMs,
  takeoverRuns,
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
}

export interface ReflectionTakeoverState {
  /** Undefined until the first answer. */
  takeover: ReflectionTakeover | undefined;
  /** Why the status could not be read; the last answer stays beside it. */
  error: Error | null;
  /** What was pressed and has not answered yet. */
  busy: TakeoverAct | null;
  problem: TakeoverProblem | null;
  run: (act: TakeoverAct) => void;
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

/** `enabled` is whether the caller is an instance admin: nobody else may ask. */
export function useReflectionTakeover(
  domain: string,
  enabled: boolean,
): ReflectionTakeoverState {
  const queryClient = useQueryClient();
  const status = useQuery({
    queryKey: takeoverKey(domain),
    queryFn: () => fetchTakeover(domain),
    enabled,
    refetchInterval: (query) =>
      isFinal(query.state.error)
        ? false
        : takeoverPollMs(query.state.data?.step),
  });

  const act = useMutation({
    mutationFn: (what: TakeoverAct) => send(domain, what),
    retry: false,
    onSuccess: (answer) => {
      const queryKey = takeoverKey(domain);
      // A read that left before this answer would put the old step back.
      void queryClient.cancelQueries({ queryKey, exact: true });
      queryClient.setQueryData(queryKey, answer);
    },
    onError: () => {
      // A refusal often means that the step moved on meanwhile.
      void refreshAfterWrite(queryClient, { queryKey: takeoverKey(domain) });
    },
  });

  // Once the home or the folder changed, everything drawn from them is old:
  // the Reflection and its state, the MANIFEST's policies and the sync card.
  const step = status.data?.step;
  const seen = useRef(step);
  useEffect(() => {
    const before = seen.current;
    seen.current = step;
    if (
      before !== undefined &&
      before !== step &&
      (step === "restoring" || step === "done" || step === "backup_held")
    ) {
      invalidateReflection(queryClient, domain);
      void refreshAfterWrite(queryClient, { queryKey: manifestKey(domain) });
      void refreshAfterWrite(queryClient, { queryKey: syncStatusKey(domain) });
    }
  }, [domain, queryClient, step]);

  // A refused cancel says nothing any more once the takeover is over.
  const problem =
    act.isError && (act.variables !== "cancel" || takeoverRuns(step))
      ? { act: act.variables, error: act.error }
      : null;

  return {
    takeover: status.data,
    error: status.error,
    busy: act.isPending ? act.variables : null,
    problem,
    run: act.mutate,
    clearProblem: act.reset,
  };
}
