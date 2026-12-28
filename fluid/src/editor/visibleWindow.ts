/**
 * The part of the window a person sees, from top to bottom, in the same
 * coordinates as `getBoundingClientRect`. An on-screen keyboard covers the
 * page without making the window smaller, so only the visual viewport knows
 * about it. Without one (jsdom) it is the whole window.
 */
export function visibleWindow(): { top: number; bottom: number } {
  const seen = window.visualViewport as VisualViewport | null | undefined;
  return seen
    ? { top: seen.offsetTop, bottom: seen.offsetTop + seen.height }
    : { top: 0, bottom: window.innerHeight };
}

/**
 * Runs `run` whenever that part changes: the window turned or resized, the
 * keyboard up or down, the page moved behind it. Returns the way to stop.
 */
export function onVisibleWindowChange(run: () => void): () => void {
  const seen = window.visualViewport as VisualViewport | null | undefined;
  window.addEventListener("resize", run);
  seen?.addEventListener("resize", run);
  seen?.addEventListener("scroll", run);
  return () => {
    window.removeEventListener("resize", run);
    seen?.removeEventListener("resize", run);
    seen?.removeEventListener("scroll", run);
  };
}
