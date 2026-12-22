/**
 * Taking over several Reflections from one page: the list, the checks and the
 * order of the starts (`takeoverBatch.ts` holds the rules).
 *
 * Opening asks the server once, for the list. The list also says where a
 * takeover that runs stands, so its row needs no request of its own until the
 * next look is due. A check belongs to no component: it is one request at a
 * time, and only a press makes it run again.
 *
 * A start is sent by its row, when its turn comes. Leaving the page takes the
 * rows away, so nothing more is sent; what was sent goes on in the server.
 */

import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useEffect, useReducer } from "react";
import type { Dispatch } from "react";

import {
  TAKEOVERS_KEY,
  fetchTakeoverPreview,
  fetchTakeovers,
  takeoverKey,
  takeoverOfRow,
  takeoverPreviewKey,
  takeoverRuns,
} from "../api/reflectionTakeover";
import type { ReflectionTakeoverRow } from "../api/reflectionTakeover";
import { EMPTY_BATCH, batchReducer } from "./takeoverBatch";
import type { Batch, BatchAction } from "./takeoverBatch";

export interface TakeoverBatch {
  /** Undefined until the first answer. */
  rows: ReflectionTakeoverRow[] | undefined;
  error: Error | null;
  batch: Batch;
  dispatch: Dispatch<BatchAction>;
}

/** Whether the server cannot read how the last takeover of a row ended. */
export function isUnreadable(row: ReflectionTakeoverRow): boolean {
  return row.step === null && row.lastError !== null;
}

/** Whether a row can be selected now. */
export function isChoosable(row: ReflectionTakeoverRow): boolean {
  return row.refusal === null && !takeoverRuns(row.step) && !isUnreadable(row);
}

export function useTakeoverBatch(readOnly: boolean): TakeoverBatch {
  const queryClient = useQueryClient();
  const [batch, dispatch] = useReducer(batchReducer, EMPTY_BATCH);
  const list = useQuery({
    queryKey: TAKEOVERS_KEY,
    queryFn: async () => {
      const rows = await fetchTakeovers();
      // Only with the first answer: later on each row knows its own better.
      if (queryClient.getQueryData(TAKEOVERS_KEY) === undefined) {
        for (const row of rows.filter(({ step }) => takeoverRuns(step))) {
          queryClient.setQueryData(takeoverKey(row.domain), takeoverOfRow(row));
        }
      }
      return rows;
    },
    // A new visit starts with a new list.
    gcTime: 0,
  });
  const rows = list.data;

  // The list moves while the page is open: a takeover that somebody else
  // started is followed, and what cannot be chosen any more is let go. The
  // reducer gives the same state back when nothing is new.
  if (rows !== undefined) {
    const listed: BatchAction = {
      type: "listed",
      choosable: readOnly
        ? []
        : rows.filter(isChoosable).map(({ domain }) => domain),
      running: rows.filter(({ step }) => takeoverRuns(step)),
    };
    if (batchReducer(batch, listed) !== batch) {
      dispatch(listed);
    }
  }

  const { checking } = batch;
  useEffect(() => {
    if (checking === null) {
      return;
    }
    const { domain } = checking;
    queryClient
      .fetchQuery({
        queryKey: takeoverPreviewKey(domain),
        queryFn: () => fetchTakeoverPreview(domain),
        retry: false,
        staleTime: 0,
        gcTime: 0,
      })
      .then(
        (preview) => {
          dispatch({
            type: "checked",
            domain,
            result: { state: "passed", preview },
          });
        },
        (error: unknown) => {
          dispatch({
            type: "checked",
            domain,
            result: {
              state: "failed",
              error: error instanceof Error ? error : new Error(String(error)),
            },
          });
        },
      );
  }, [checking, queryClient]);

  // The browser's own question before the tab closes, as in the editors. A
  // link inside the app asks nothing, so the page says it as well.
  const sending = batch.starts.length > 0;
  useEffect(() => {
    if (!sending) {
      return;
    }
    const prompt = (event: BeforeUnloadEvent) => {
      event.preventDefault();
    };
    window.addEventListener("beforeunload", prompt);
    return () => {
      window.removeEventListener("beforeunload", prompt);
    };
  }, [sending]);

  return { rows, error: list.error, batch, dispatch };
}
