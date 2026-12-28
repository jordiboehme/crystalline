/**
 * What the reflect and evolve loops did on a domain: when each last ran, what
 * it left for a person and whether the trigger webhook works.
 *
 * The server decides what a caller sees. A refusal or a missing domain only
 * means there is nothing to show, so {@link automationQuery} never retries and
 * the screens draw nothing when there is no answer. A run carries counts and
 * a short summary, never the items it left.
 */

import { queryOptions, useQuery } from "@tanstack/react-query";

import { api, encodeSegment } from "./client";
import type { AutomationResponse, LoopDelivery, LoopRun } from "./model";

export type {
  AutomationResponse,
  LoopDelivery,
  LoopRun,
  LoopState,
} from "./model";

/** What a read asks for. */
export interface AutomationAsk {
  /** Only this loop; both when absent. */
  loop?: "reflect" | "evolve";
  /**
   * Whether the server works out what waits for a person, which sweeps the
   * domain. Defaults to true; a screen that needs only the last run or the
   * delivery sends false.
   */
  counts?: boolean;
}

/** The cache key of one domain's automation state, for what was asked. */
export function automationKey(domain: string, ask: AutomationAsk = {}) {
  return [
    "automation",
    domain,
    ask.loop ?? "both",
    ask.counts ?? true,
  ] as const;
}

/** The loops asked for on `domain`, as this caller may see them. */
export async function fetchAutomation(
  domain: string,
  ask: AutomationAsk = {},
): Promise<AutomationResponse> {
  const query = new URLSearchParams();
  if (ask.loop !== undefined) {
    query.set("loop", ask.loop);
  }
  if (ask.counts === false) {
    query.set("counts", "false");
  }
  const suffix = query.size > 0 ? `?${query.toString()}` : "";
  return api<AutomationResponse>(
    `/domains/${encodeSegment(domain)}/automation${suffix}`,
  );
}

/**
 * The read, shared by the screens that show it. Fresh for a minute and not
 * refetched on a window focus: it can sweep the domain.
 */
export function automationQuery(
  domain: string,
  ask: AutomationAsk = {},
  enabled = true,
) {
  return queryOptions({
    queryKey: automationKey(domain, ask),
    queryFn: () => fetchAutomation(domain, ask),
    retry: false,
    staleTime: AUTOMATION_STALE_MS,
    refetchOnWindowFocus: false,
    enabled,
  });
}

/** How long an answer is fresh. */
export const AUTOMATION_STALE_MS = 60_000;

/** The automation state of `domain`; `data` is undefined when there is none to show. */
export function useAutomation(
  domain: string,
  ask: AutomationAsk = {},
  enabled = true,
) {
  return useQuery(automationQuery(domain, ask, enabled));
}

/** How a run's outcome reads after the runner's name. */
const OUTCOME_WORDS: Record<string, string> = {
  done: "done",
  stopped_at_cap: "stopped at its cap",
  failed: "failed",
  nothing_due: "nothing was due",
  expired: "the runner stopped",
};

/**
 * One sentence for the last run: "Last reflected 2 hours ago by n8n: done."
 * `verb` is "reflected" or "maintained". `ago` is the relative time, already
 * worded by the caller's clock.
 */
export function lastRunSentence(
  verb: string,
  run: LoopRun,
  ago: string | null,
): string {
  const when = ago === null ? "" : ` ${ago}`;
  const outcome = OUTCOME_WORDS[run.outcome] ?? run.outcome;
  return `Last ${verb}${when} by ${run.runner}: ${outcome}.`;
}

const NUMBER = new Intl.NumberFormat("en-US");
const DOLLARS = new Intl.NumberFormat("en-US", {
  style: "currency",
  currency: "USD",
});

/** A cent in the millionths of a dollar a cost comes in. */
const CENT_MICROUSD = 10_000;

/**
 * What the last run used, over all its models: "The run used 120,000 tokens,
 * about $0.42."
 * Null when no tokens were reported, which is also the answer for a caller who
 * may not see them. The cost is named only when every model has one. A run is
 * on a plan only when every model says so.
 */
export function runUsageSentence(run: LoopRun): string | null {
  const usage = run.usage ?? [];
  let tokens = 0;
  let cost: number | null = 0;
  for (const used of usage) {
    tokens +=
      (used.input ?? 0) +
      (used.output ?? 0) +
      (used.cache_read ?? 0) +
      (used.cache_write ?? 0);
    cost =
      cost === null || used.cost_microusd == null
        ? null
        : cost + used.cost_microusd;
  }
  if (tokens === 0) {
    return null;
  }
  const counted = `The run used ${NUMBER.format(tokens)} ${tokens === 1 ? "token" : "tokens"}`;
  const onPlan = usage.every((used) => used.billing === "plan");
  // A cost of 0 beside tokens is one nobody worked out.
  const price =
    cost === null || cost === 0
      ? null
      : cost < CENT_MICROUSD
        ? "less than $0.01"
        : `about ${DOLLARS.format(cost / 1_000_000)}`;
  if (onPlan) {
    const atList = price === null ? "" : ` (${price} at API prices)`;
    return `${counted} on a Claude plan${atList}.`;
  }
  return price === null ? `${counted}.` : `${counted}, ${price}.`;
}

/**
 * What the policies card says under a trigger row, or null when the loop's
 * webhook trigger is off (the server sends no delivery then). A recorded
 * error always shows, whether or not the instance counts as configured.
 */
export function deliverySentence(
  delivery: LoopDelivery | null | undefined,
  sentAgo: string | null,
): string | null {
  if (delivery === null || delivery === undefined) {
    return null;
  }
  if (delivery.last_error != null && delivery.last_error !== "") {
    return `Last delivery failed: ${delivery.last_error.replace(/\.+$/, "")}.`;
  }
  if (delivery.last_sent != null) {
    return sentAgo === null ? "Last sent." : `Last sent ${sentAgo}.`;
  }
  if (!delivery.configured) {
    return "No webhook URL is set on this instance.";
  }
  return "Nothing has been sent since this instance started.";
}
