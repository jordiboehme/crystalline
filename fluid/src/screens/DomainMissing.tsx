/**
 * What a domain's screens show for an address with no domain behind it, or a
 * domain whose engrams this caller cannot read: the front page and the
 * settings screen answer it the same way.
 */

import { useQuery } from "@tanstack/react-query";
import { Link, Navigate } from "react-router";

import {
  REFLECTION_DOMAINS_KEY,
  fetchReflectionDomains,
} from "../api/reflectionDomains";
import { Loading } from "../components/Loading";
import { PROBLEM_BOX, ProblemNotice } from "../components/ProblemNotice";
import { reflectionRoute } from "../paths";
import { usePageTitle } from "../usePageTitle";

/**
 * A domain whose engrams this caller cannot read. For a person with
 * knowledge `none` that is every domain it works on: the engram tree answers
 * 404 exactly as for a stranger, and the Reflection listing is what tells the
 * two apart. A listed domain goes to its Reflection; anything else is the
 * wrong address it always was, and nothing here says more than that.
 */
export function MissingOrReflection({ domain }: { domain: string }) {
  const listing = useQuery({
    queryKey: REFLECTION_DOMAINS_KEY,
    queryFn: fetchReflectionDomains,
  });
  if (listing.isPending) {
    return <Loading label="Loading the domain" subject={domain} />;
  }
  // A pending, homeless, hosted_elsewhere or restoring Reflection still goes to its
  // home, which shows the notice. One that lives elsewhere stays here: this
  // instance has neither its engrams nor its Reflection, and Home's
  // Reflection listing is where the home link is shown. A row whose engrams
  // the caller reads never redirects: for that caller the 404 is a missing
  // folder or domain, not a door to the Reflection.
  if (
    listing.data?.some(
      (row) =>
        row.domain === domain &&
        !row.engramsVisible &&
        row.state !== "elsewhere",
    )
  ) {
    return <Navigate to={reflectionRoute(domain)} replace />;
  }
  // Without the listing, "not registered" would be a guess: for a person who
  // reads only the Reflection the domain exists.
  if (listing.data === undefined && listing.error) {
    return (
      <ProblemNotice
        error={listing.error}
        message="The domain could not be read."
        className={PROBLEM_BOX}
      />
    );
  }
  return <DomainNotFound domain={domain} />;
}

/** The wrong-address screen, which is not the same thing as an empty domain. */
function DomainNotFound({ domain }: { domain: string }) {
  usePageTitle("Not found");
  return (
    <div className="flex flex-col items-start gap-3">
      <h1 className="text-display">Domain not found</h1>
      <p className="text-sm">
        No domain named {`"${domain}"`} is registered on this instance.
      </p>
      <Link
        to="/"
        className="text-sm text-link underline decoration-(--link-line) decoration-1 underline-offset-[3px] hover:no-underline"
      >
        All domains
      </Link>
    </div>
  );
}
