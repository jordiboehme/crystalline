/**
 * The viewer's reduced-motion preference, asked in one place.
 *
 * The query itself is handed back, not a yes or no: whoever reads it reads
 * `matches` when it matters, or listens for its `change`, so a preference
 * switched while the station runs is followed.
 */

/** The live media query, or null where there is none (jsdom). */
export function reducedMotionQuery(): MediaQueryList | null {
  return typeof window.matchMedia === "function"
    ? window.matchMedia("(prefers-reduced-motion: reduce)")
    : null;
}
