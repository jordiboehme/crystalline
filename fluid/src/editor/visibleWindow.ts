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

/** The Formatting toolbar nearest to `el`, which sticks to the window's top. */
export function stickyToolbar(el: Element): Element | null {
  for (let at = el.parentElement; at; at = at.parentElement) {
    const toolbar = at.querySelector(
      '[role="toolbar"][aria-label="Formatting"]',
    );
    if (toolbar) return toolbar;
  }
  return null;
}

/**
 * Where the part of the window below the editor's sticky bars begins, for a
 * bar or a menu drawn by `el`: the foot of the Formatting toolbar nearest to
 * it, which itself stands below the app header.
 */
export function belowStickyBars(el: Element): number {
  const { top } = visibleWindow();
  const toolbar = stickyToolbar(el);
  return toolbar ? Math.max(top, toolbar.getBoundingClientRect().bottom) : top;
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
