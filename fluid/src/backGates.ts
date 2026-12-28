/**
 * Who hears Back before the router does: an open rename field, which has to write
 * first (R95). It has to be in the first bundle, imported before the app mounts.
 * The router's listener goes in at mount and unmounts the editor in its own
 * dispatch, and a listener a lazy screen adds later runs after it, whatever its
 * capture flag says (seen in Chromium, on a popstate at the window).
 */

export const backGates = new Set<(event: PopStateEvent) => void>();

window.addEventListener("popstate", (event) => {
  for (const gate of [...backGates]) {
    gate(event);
  }
});

/**
 * The way out that is no navigation, such as logging out: a page with unsaved
 * text puts its question here while it has any.
 */
export const leaveGate: { ask: ((go: () => void) => void) | null } = {
  ask: null,
};

/** Take that way out, after the page's question where there is one. */
export function leaveThrough(go: () => void): void {
  if (leaveGate.ask) {
    leaveGate.ask(go);
  } else {
    go();
  }
}
