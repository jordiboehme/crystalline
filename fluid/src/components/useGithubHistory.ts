/**
 * Whether this reader gets a history of the pages of a domain. The server
 * says it, with the answers the page around it reads anyway: the row of the
 * domain listing for an engram, the Reflection status for a Reflection page.
 *
 * Nothing is asked here (`enabled: false`), the observers follow what the
 * frame reads. While that is on its way, and with an older server that does
 * not say it, there is no history.
 */

import { useQuery } from "@tanstack/react-query";

import { DOMAINS_QUERY_KEY, fetchDomains } from "../api/domains";
import type { HistoryPage } from "../api/history";
import {
  fetchReflectionStatus,
  reflectionStatusKey,
} from "../api/reflectionDomains";

export function useGithubHistory(
  domain: string,
  kind: HistoryPage["kind"],
): boolean {
  const listing = useQuery({
    queryKey: DOMAINS_QUERY_KEY,
    queryFn: fetchDomains,
    enabled: false,
  });
  const reflection = useQuery({
    queryKey: reflectionStatusKey(domain),
    queryFn: () => fetchReflectionStatus(domain),
    enabled: false,
  });
  const says =
    kind === "engram"
      ? listing.data?.domains.find((row) => row.name === domain)
      : reflection.data;
  return says?.history === true;
}
