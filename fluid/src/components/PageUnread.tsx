/**
 * What stands in the place of a Reflection page or an engram that cannot be
 * shown. An engram that is not there has its own screen, `EngramNotFound`.
 */

import type { ReactElement } from "react";
import { Link } from "react-router";

import { problemDetail, isMissing } from "../api/client";
import { engramsRoute, reflectionRoute } from "../paths";
import { ProblemNotice } from "./ProblemNotice";

export function PageUnread({
  domain,
  path,
  error,
  asks,
}: {
  domain: string;
  path: string;
  error: Error;
  /**
   * What was asked for: the page, the domain's Reflection before it, or an
   * engram.
   */
  asks: "page" | "domain" | "engram";
}): ReactElement {
  const missing = isMissing(error);
  return (
    <div className="flex flex-col items-start gap-3">
      <h1 className="text-display">
        {!missing
          ? `The ${asks === "engram" ? "engram" : "page"} could not be read`
          : asks === "page"
            ? "Page not found"
            : "Domain not found"}
      </h1>
      {missing ? (
        <p className="text-sm wrap-anywhere">
          {asks === "page"
            ? `No page at ${path} in ${domain}.`
            : problemDetail(error)}
        </p>
      ) : (
        <ProblemNotice
          error={error}
          className="text-sm text-red-800 dark:text-red-200"
        />
      )}
      {!(missing && asks === "domain") && (
        <Link
          to={
            asks === "engram" ? engramsRoute(domain) : reflectionRoute(domain)
          }
          className="text-sm wrap-anywhere text-link underline decoration-(--link-line) decoration-1 underline-offset-[3px] hover:no-underline"
        >
          {asks === "engram"
            ? `See what ${domain} does hold`
            : `See the Reflection of ${domain}`}
        </Link>
      )}
    </div>
  );
}
