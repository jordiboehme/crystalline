/**
 * Whether a page of this domain can have a history on GitHub, from what the
 * app has already read. It never asks the server anything.
 *
 * The observers are switched off (`enabled: false`): they show what the frame
 * around the page reads anyway, and follow it when it changes.
 *
 * - The listing: a virtual domain has no files, so no origin.
 * - The Reflection status: its home is "local" without an origin, and "here"
 *   as good as always with one. Read for every reader of a domain with a Reflection.
 * - The sync status: a 404 says there is no origin. Read for people who may
 *   share.
 * - The GitHub settings: read for admins; with GitHub off nothing answers.
 *
 * A reader who may not share, in a domain of files without a Reflection, has
 * none of these. The section shows then, and the list itself says whether the
 * domain is connected.
 */

import { useQuery } from "@tanstack/react-query";

import {
  GITHUB_STATUS_KEY,
  fetchGithubStatus,
  fetchSyncStatus,
  syncStatusKey,
} from "../api/admin";
import { ApiProblem } from "../api/client";
import { DOMAINS_QUERY_KEY, fetchDomains } from "../api/domains";
import {
  fetchReflectionStatus,
  reflectionStatusKey,
} from "../api/reflectionDomains";
import { useAuth } from "../auth/AuthContext";

const CACHED = { enabled: false, retry: false } as const;

export function useGithubHistory(domain: string): boolean {
  const { capabilities } = useAuth();
  const listing = useQuery({
    queryKey: DOMAINS_QUERY_KEY,
    queryFn: fetchDomains,
    ...CACHED,
  });
  const reflection = useQuery({
    queryKey: reflectionStatusKey(domain),
    queryFn: () => fetchReflectionStatus(domain),
    ...CACHED,
  });
  const sync = useQuery({
    queryKey: syncStatusKey(domain),
    queryFn: () => fetchSyncStatus(domain),
    ...CACHED,
  });
  const github = useQuery({
    queryKey: GITHUB_STATUS_KEY,
    queryFn: fetchGithubStatus,
    ...CACHED,
  });

  const row = listing.data?.domains.find((entry) => entry.name === domain);
  if (
    capabilities.anonymous ||
    row?.kind === "virtual" ||
    github.data?.enabled === false ||
    reflection.data?.home === "local"
  ) {
    return false;
  }
  if (sync.error instanceof ApiProblem && sync.error.status === 404) {
    return false;
  }
  if (sync.data !== undefined || reflection.data?.home === "here") {
    return true;
  }
  // An answer is on its way: wait for it rather than draw the section and
  // take it away again.
  return !sync.isLoading && !reflection.isLoading;
}
