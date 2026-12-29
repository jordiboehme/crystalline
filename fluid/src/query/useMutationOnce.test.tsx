/** One send at a time, also for two presses before the next draw. */

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, renderHook, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { expect, it, vi } from "vitest";

import { useMutationOnce } from "./useMutationOnce";

function mounted(mutationFn: (value: string) => Promise<string>) {
  const client = new QueryClient();
  return renderHook(() => useMutationOnce({ mutationFn }), {
    wrapper: ({ children }: { children: ReactNode }) => (
      <QueryClientProvider client={client}>{children}</QueryClientProvider>
    ),
  });
}

it("sends one of two calls in a row, and sends again after the answer", async () => {
  let answer: (value: string) => void = () => undefined;
  const send = vi.fn(
    () =>
      new Promise<string>((resolve) => {
        answer = resolve;
      }),
  );
  const { result, rerender } = mounted(send);
  act(() => {
    result.current.mutate("one");
    result.current.mutate("two");
  });
  // Drawn again for another reason, before the wait is seen or after.
  rerender();
  act(() => {
    result.current.mutate("three");
  });
  await waitFor(() => {
    expect(result.current.isPending).toBe(true);
    expect(send).toHaveBeenCalled();
  });
  expect(send).toHaveBeenCalledTimes(1);
  act(() => {
    result.current.mutate("four");
  });
  expect(send).toHaveBeenCalledTimes(1);

  answer("done");
  await waitFor(() => {
    expect(result.current.isSuccess).toBe(true);
  });
  act(() => {
    result.current.mutate("five");
  });
  await waitFor(() => {
    expect(send).toHaveBeenCalledTimes(2);
  });
});

it("sends again after a refusal", async () => {
  const send = vi.fn(() => Promise.reject(new Error("no")));
  const { result } = mounted(send);
  act(() => {
    result.current.mutate("one");
  });
  await waitFor(() => {
    expect(result.current.isError).toBe(true);
  });
  act(() => {
    result.current.mutate("two");
  });
  await waitFor(() => {
    expect(send).toHaveBeenCalledTimes(2);
  });
});

it("hands out no way around the guard", () => {
  const { result } = mounted(vi.fn(() => Promise.resolve("done")));
  expect(result.current).not.toHaveProperty("mutateAsync");
});
