/**
 * What the check of a selected domain found, in the details of its row. The
 * closed row says the short of it, and the page announces it, so this stays
 * quiet. `NotSent` says why a start was not sent.
 */

import type { ReactElement, ReactNode } from "react";
import { Link } from "react-router";

import type { HomeKind } from "../api/homeMoves";
import { domainSettingsRoute } from "../paths";
import { ProblemNotice } from "./ProblemNotice";
import { TakeoverPreview } from "./TakeoverPreview";
import { FOCUS_RING } from "./primitives";
import type { CheckResult, Unsent } from "./takeoverBatch";

export function CheckNote({
  domain,
  check,
}: {
  domain: string;
  check: CheckResult;
}): ReactElement {
  if (check.state === "failed") {
    return (
      <>
        <ProblemNotice error={check.error} alert={false} />
        <p>This domain is left out. Press Check selected to check it again.</p>
      </>
    );
  }
  if (check.state === "moved") {
    return (
      <p>
        The home of this Reflection changed after the check, so this domain is
        left out. Press Check selected to check it again.
      </p>
    );
  }
  if (check.preview.mode === "restore") {
    return <HomeHere domain={domain}> This domain is left out.</HomeHere>;
  }
  if (check.preview.home === null) {
    return (
      <p>
        The domain names no home for its Reflection any more, so this domain is
        left out. Take it over in the <Settings domain={domain} />.
      </p>
    );
  }
  return <TakeoverPreview preview={check.preview} inRow />;
}

export function NotSent({
  domain,
  why,
  kind,
}: {
  domain: string;
  why: Unsent;
  kind: HomeKind;
}): ReactElement {
  if (why === "unread") {
    return (
      <p>
        {`Nothing was started, because the server could not say where the ${kind === "evolve" ? "move" : "takeover"} of this domain stands.`}
      </p>
    );
  }
  return kind === "evolve" ? (
    <p>
      No other server is the evolve home of this domain now. Nothing was
      started.
    </p>
  ) : (
    <HomeHere domain={domain}>{" Nothing was started."}</HomeHere>
  );
}

function HomeHere({
  domain,
  children,
}: {
  domain: string;
  children: ReactNode;
}): ReactElement {
  return (
    <p>
      The home of this Reflection is this server by now.{children} To restore it
      from GitHub, use the <Settings domain={domain} />.
    </p>
  );
}

function Settings({ domain }: { domain: string }): ReactElement {
  return (
    <Link
      to={domainSettingsRoute(domain, "danger-zone")}
      className={`rounded text-link underline underline-offset-2 hover:no-underline ${FOCUS_RING}`}
    >
      {`settings of ${domain}`}
    </Link>
  );
}
