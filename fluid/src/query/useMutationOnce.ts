import type {
  UseMutationOptions,
  UseMutationResult,
} from "@tanstack/react-query";
import { useMutation } from "@tanstack/react-query";
import { useCallback, useLayoutEffect, useRef } from "react";

/**
 * `useMutation` for a button: `mutate` does nothing while a send runs, also
 * for a second press that comes before `isPending` is drawn. Not for a
 * mutation whose own callbacks send again: it still runs then.
 */
export function useMutationOnce<TData, TVariables = void, TContext = unknown>(
  options: UseMutationOptions<TData, Error, TVariables, TContext>,
): UseMutationResult<TData, Error, TVariables, TContext> {
  const mutation = useMutation(options);
  const running = useRef(false);
  // At every draw, as each one reads the live state.
  useLayoutEffect(() => {
    running.current = mutation.isPending;
  });
  const send = mutation.mutate;
  const mutate = useCallback<typeof send>(
    (...args) => {
      if (!running.current) {
        running.current = true;
        send(...args);
      }
    },
    [send],
  );
  return { ...mutation, mutate };
}
