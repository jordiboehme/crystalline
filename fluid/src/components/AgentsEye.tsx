/**
 * The same engram, read the way an agent reads it.
 *
 * Three facts, and none of them are on the page anywhere else in this shape.
 * The domain's routing lines are what sends an agent here in the first place,
 * and they live in the MANIFEST rather than in the engram, so a reader editing
 * knowledge nobody retrieves has no other way to see why. The salience is what
 * ranks this engram once it is in the running. The token cost is what reading
 * it spends out of a budget the reader never sees.
 *
 * The cost is an estimate and says so. Characters over four is the rule of
 * thumb, not a count from a tokenizer, and a number presented as measured would
 * be a number somebody plans against.
 *
 * Everything here is what the engram and its domain actually carry. A salience
 * nobody wrote has no row, in the same way an absent `valid_to` has none on the
 * frontmatter panel: the honest rendering of a fact nobody recorded is nothing
 * at all.
 *
 * Folded away by default, and opened from the Explore row in the details rail,
 * which owns the switch: this draws the panel only. This is a second way of
 * reading a page whose first job is the prose.
 */

import { useQuery } from "@tanstack/react-query";

import { DOMAINS_QUERY_KEY, fetchDomains } from "../api/domains";
import { AGENTS_EYE_PANEL_ID } from "./ExploreBlock";
import { ProblemNotice } from "./ProblemNotice";

/** How many characters one token is worth, as a rule of thumb. */
const CHARS_PER_TOKEN = 4;

/** Where this section writes down whether it was left open. */
export const AGENTS_EYE_KEY = "fluid.section.agents-eye";

export interface AgentsEyeProps {
  /** The domain this engram lives in, whose routing lines are read here. */
  domain: string;
  /** The engram's `salience`, or null when it carries none. */
  salience: number | null;
  /** The markdown as written, which is what an agent is handed. */
  content: string;
  /** Whether the Explore row has opened it. */
  open: boolean;
}

export function AgentsEye({ domain, salience, content, open }: AgentsEyeProps) {
  // The listing the sidebar already read, under the same key: the routing
  // lines cost nothing on the wire.
  const listing = useQuery({
    queryKey: DOMAINS_QUERY_KEY,
    queryFn: fetchDomains,
  });
  const routing =
    listing.data?.domains.find((entry) => entry.name === domain)?.whenToUse ??
    [];
  const tokens = Math.ceil(content.length / CHARS_PER_TOKEN);

  // The wrapper is always there, empty while closed, so the Explore row's
  // aria-controls resolves; an empty one takes no room and no gap.
  return (
    <div id={AGENTS_EYE_PANEL_ID} className="empty:hidden print:hidden">
      {open && (
        <section aria-labelledby="engram-agents-eye">
          <h2 id="engram-agents-eye" className="mb-2 text-section">
            Agent&apos;s eye
          </h2>
          <div className="flex flex-col gap-3 border-l-2 border-hair pl-4 text-sm">
            <p className="text-slate-500 dark:text-slate-400">
              This is what an agent is taught about this knowledge.
            </p>
            {listing.error && !listing.data && (
              <ProblemNotice
                error={listing.error}
                message="The routing lines could not be read."
              />
            )}
            <dl className="flex flex-col gap-3">
              {routing.length > 0 && (
                <div className="flex flex-col gap-1">
                  <dt className="text-xs text-slate-500 dark:text-slate-400">
                    Routing, from the {domain} MANIFEST
                  </dt>
                  <dd>
                    <ul className="list-disc pl-5">
                      {routing.map((line) => (
                        <li key={line}>{line}</li>
                      ))}
                    </ul>
                  </dd>
                </div>
              )}
              {salience !== null && (
                <div className="flex flex-col gap-1">
                  <dt className="text-xs text-slate-500 dark:text-slate-400">
                    Salience
                  </dt>
                  <dd className="tabular-nums">{salience}</dd>
                </div>
              )}
              <div className="flex flex-col gap-1">
                <dt className="text-xs text-slate-500 dark:text-slate-400">
                  Context cost
                </dt>
                <dd>
                  <span className="tabular-nums">About {tokens} tokens</span>
                  <span className="text-slate-500 dark:text-slate-400">
                    {" "}
                    (approximate: the characters of this engram over four, not a
                    count from a tokenizer)
                  </span>
                </dd>
              </div>
            </dl>
          </div>
        </section>
      )}
    </div>
  );
}
