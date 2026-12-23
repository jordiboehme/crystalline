/**
 * What the check of a selected domain found, in the details of its row. The
 * closed row says the short of it, and the page announces it, so this stays
 * quiet. `HomeHere` is also what a start that was not sent says.
 */

import type { ReactElement, ReactNode } from "react";
import { Link } from "react-router";

import { domainSettingsRoute } from "../paths";
import { ProblemNotice } from "./ProblemNotice";
import { TakeoverPreview } from "./TakeoverPreview";
import { FOCUS_RING } from "./primitives";
import type { CheckResult } from "./takeoverBatch";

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

export function HomeHere({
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
