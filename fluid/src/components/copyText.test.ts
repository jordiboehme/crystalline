/** The copy that says how it went, where the clipboard refuses or is missing. */

import { afterEach, expect, it, vi } from "vitest";

import { copyText } from "./useSaid";

afterEach(() => {
  vi.unstubAllGlobals();
});

it.each([
  ["works", { writeText: () => Promise.resolve() }, "Copied"],
  [
    "is refused",
    { writeText: () => Promise.reject(new Error("no")) },
    "Could not copy",
  ],
  // A plain http address has no clipboard at all.
  ["has no clipboard", undefined, "Could not copy"],
])("a copy that %s says so", async (_what, clipboard, words) => {
  vi.stubGlobal("navigator", { clipboard });
  const say = vi.fn();
  copyText("a link", say);
  await vi.waitFor(() => {
    expect(say).toHaveBeenCalledWith(words);
  });
  expect(say).toHaveBeenCalledTimes(1);
});
