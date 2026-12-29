/**
 * Which statuses mean "retired", and what the app does about them.
 *
 * `status` is free form, so this is a recognition rule rather than an
 * enumeration: a status outside this set is shown as written and treated as
 * live. A retired engram is set apart wherever it is listed and never hidden - it
 * is part of what the domain holds, and a list that quietly dropped it would
 * misrepresent the domain to the person reading it.
 */

/** The statuses that mean an engram has been retired. */
export const RETIRED_STATUSES = [
  "deprecated",
  "superseded",
  "archived",
  "legacy",
] as const;

/** Whether this status is one of them. */
export function isRetired(status: string | null | undefined): boolean {
  return (
    status !== null &&
    status !== undefined &&
    (RETIRED_STATUSES as readonly string[]).includes(status.toLowerCase())
  );
}

/**
 * What sets a retired row apart, one definition for every list: slant and a
 * lighter ink, as `SIDE.retired` has it, and no opacity, which took the small
 * text under 4.5:1. It goes on the row: the child selector outranks a link's
 * own color. Slate-600 rather than muted in light, for the sunken hover wash.
 */
export const RETIRED_CLASS =
  "italic text-slate-600 dark:text-muted [&_a]:text-slate-600 dark:[&_a]:text-muted";
