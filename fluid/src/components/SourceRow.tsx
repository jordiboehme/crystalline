/**
 * One source of a Reflection section, as the page's source list and the
 * review screen draw it: the engram's title linked into its own domain, a
 * quiet domain marker when that is not the page's domain, and the state chip.
 * A source a connected server serves links out to its page on that server,
 * in a tab of its own, whatever its state: this instance holds no copy, and
 * the server may well answer the browser when it did not answer this one.
 * Any other source that is missing, or whose domain cannot be checked here, is
 * not linked: there is no engram here to open. An unavailable source says why
 * in a short sentence the server gives.
 */

import { ExternalLink } from "lucide-react";
import type { ReactElement } from "react";
import { Link } from "react-router";

import type { SourceView } from "../api/reflection";
import { engramRoute } from "../paths";
import { sourceChip } from "./ReflectionThreads";

const LINK =
  "wrap-anywhere text-link underline decoration-(--link-line) decoration-1 underline-offset-[3px] hover:no-underline";

export function SourceRow({
  pageDomain,
  source,
  className = "",
}: {
  /** The domain of the page the source belongs to. */
  pageDomain: string;
  source: SourceView;
  className?: string;
}): ReactElement {
  // The server names another domain by the local name it is reached by.
  const domain = source.domain ?? pageDomain;
  const foreign = domain !== pageDomain;
  // Inside the link, so two sources of one title in two domains have two
  // names; the visible marker beside it is for the eye only.
  const name = (
    <>
      {source.title}
      {foreign && (
        <>
          {" "}
          <span className="sr-only">{`in domain ${domain}`}</span>
        </>
      )}
    </>
  );
  return (
    // The row wraps, so a long title does not break the words beside it.
    <li
      className={`flex flex-wrap items-center gap-x-2 gap-y-0.5 ${className}`}
    >
      {source.webUrl !== null ? (
        <a
          href={source.webUrl}
          target="_blank"
          rel="noopener noreferrer"
          className={`${LINK} inline-flex items-center gap-1`}
        >
          {name}{" "}
          <span className="sr-only">(opens the server in a new tab)</span>
          <ExternalLink
            aria-hidden="true"
            size={13}
            strokeWidth={1.75}
            className="shrink-0"
          />
        </a>
      ) : source.state === "unavailable" || source.state === "missing" ? (
        <span className="wrap-anywhere">{name}</span>
      ) : (
        <Link to={engramRoute(domain, source.permalink)} className={LINK}>
          {name}
        </Link>
      )}
      {foreign && (
        <span aria-hidden className="text-[12.5px] wrap-anywhere text-muted">
          {domain}
        </span>
      )}
      {sourceChip(source.state)}
      {source.state === "unavailable" &&
        source.note !== undefined &&
        source.note !== null && (
          <span className="text-[12.5px] wrap-anywhere text-muted">{`${source.note}.`}</span>
        )}
    </li>
  );
}
