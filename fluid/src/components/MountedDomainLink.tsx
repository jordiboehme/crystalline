/**
 * A domain this machine offers from a connected server, as the sidebar lists
 * it under the local domains. Listed, not served: the whole row opens the
 * domain on its server's own Fluid, in a tab of its own, because this
 * instance holds none of it. A row whose server gave no page to open is plain
 * text with the same mark, dimmed.
 *
 * The listing that feeds it reads only what this machine keeps about its
 * connected servers, so drawing these rows never waits on a server.
 */

import { ExternalLink } from "lucide-react";
import type { ReactElement } from "react";

import type { MountedDomain } from "../api/domains";
import { SIDE } from "./primitives";

export function MountedDomainLink({
  mounted,
}: {
  mounted: MountedDomain;
}): ReactElement {
  const where = `${mounted.name} on ${mounted.source}`;
  if (mounted.webUrl === null) {
    return (
      // The row without its hover wash: there is nothing here to click.
      <span
        className={`${SIDE.row.replace("hover:bg-sunken ", "")} justify-between`}
      >
        <span className="truncate">{mounted.name}</span>
        {/* Spaces in the markup keep the row's text in words. */}{" "}
        <span className="sr-only">on {mounted.source}</span>
        <ExternalLink
          aria-hidden="true"
          size={13}
          strokeWidth={1.75}
          className={`${SIDE.icon} opacity-50`}
        />
      </span>
    );
  }
  return (
    <a
      href={mounted.webUrl}
      target="_blank"
      rel="noopener noreferrer"
      aria-label={`${where} (opens the server in a new tab)`}
      className={`${SIDE.row} justify-between`}
    >
      <span className="truncate">{mounted.name}</span>
      <ExternalLink
        aria-hidden="true"
        size={13}
        strokeWidth={1.75}
        className={SIDE.icon}
      />
    </a>
  );
}
