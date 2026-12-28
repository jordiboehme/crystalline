/**
 * The wrong-address screen, which is not the same thing as an empty engram.
 * The page and the editor both show it.
 */

import { Link } from "react-router";

import { engramsRoute } from "../paths";
import { usePageTitle } from "../usePageTitle";

export function EngramNotFound({
  domain,
  permalink,
}: {
  domain: string;
  permalink: string;
}) {
  usePageTitle("Not found");
  return (
    <div className="flex flex-col items-start gap-3">
      <h1 className="text-display">Engram not found</h1>
      <p className="text-sm">
        No engram at {`"${permalink}"`} in {`"${domain}"`}.
      </p>
      <Link
        to={engramsRoute(domain)}
        className="text-sm text-link underline decoration-(--link-line) decoration-1 underline-offset-[3px] hover:no-underline"
      >
        See what {domain} does hold
      </Link>
    </div>
  );
}
