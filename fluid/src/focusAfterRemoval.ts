/**
 * A confirmed removal takes its row away, and the button that asked for it
 * goes with the row. The focus goes to the heading of the list then, not to
 * the page body. It stays with somebody who went on to another control while
 * the request ran.
 */
export function focusAfterRemoval(heading: HTMLElement | null): void {
  const at = document.activeElement;
  if (
    at === null ||
    at === document.body ||
    (at instanceof HTMLButtonElement && at.closest("tr, li") !== null)
  ) {
    heading?.focus();
  }
}
