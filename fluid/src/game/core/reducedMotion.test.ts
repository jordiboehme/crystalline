import { afterEach, describe, expect, it, vi } from "vitest";

import { reducedMotionQuery } from "./reducedMotion";

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("reducedMotionQuery", () => {
  it("is null where there is no media query", () => {
    // Mutation caught: a throw where `matchMedia` is missing, as in jsdom.
    vi.stubGlobal("matchMedia", undefined);
    expect(reducedMotionQuery()).toBeNull();
  });

  it("asks for reduced motion and hands back the live query", () => {
    // Mutation caught: another query, or a boolean read once.
    const list = { matches: true } as MediaQueryList;
    const matchMedia = vi.fn(() => list);
    vi.stubGlobal("matchMedia", matchMedia);
    expect(reducedMotionQuery()).toBe(list);
    expect(matchMedia).toHaveBeenCalledWith("(prefers-reduced-motion: reduce)");
  });
});
