/**
 * The words of the crawl behind the escape hatch: what the domain is
 * called and what it is for, as its own row of the domain listing says.
 *
 * The listing is the one this session may read (`domainsQuery`, the query
 * the airlock and a bridge use), so nothing is shown here that the airlock's
 * directory does not already stand on. A domain is looked up by any name it
 * answers to (`domainSpellings`); a name that leads to no row, or to two,
 * gives that name alone, never another domain's bullets.
 */

import type { QueryClient } from "@tanstack/react-query";

import type { DomainListing } from "../../api/domains";
import { domainSpellings } from "../../domainNames";
import { domainsQuery } from "./station";

/**
 * The domain's display name, then its routing bullets, in capitals. The
 * name alone without a listing, a row or bullets; no line for no name.
 */
export function crawlLines(
  listing: DomainListing | null,
  domain: string,
): string[] {
  if (domain === "") return [];
  const rows = listing?.domains ?? [];
  const local = domainSpellings(rows).get(domain);
  const row = rows.find((d) => d.name === local);
  return [
    row?.canonicalName ?? row?.name ?? domain,
    ...(row?.whenToUse ?? []),
  ].map((line) => line.toUpperCase());
}

/**
 * The crawl of `domain`, or null when the listing cannot be read, so that a
 * caller keeps what it shows.
 */
export async function loadCrawl(
  client: QueryClient,
  domain: string,
): Promise<string[] | null> {
  const listing = await client.fetchQuery(domainsQuery()).catch(() => null);
  return listing === null ? null : crawlLines(listing, domain);
}
