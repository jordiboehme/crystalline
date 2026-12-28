/**
 * The rows of a list of homes on other servers, for either kind of home. What
 * a row shows comes from the server's list and from the batch.
 */

import type { Dispatch, ReactElement } from "react";

import type { HomeKind } from "../api/homeMoves";
import type { ReflectionTakeoverRow } from "../api/reflectionTakeover";
import { READ_ONLY_REASON } from "./DestructiveAction";
import { TAKEOVER_COLUMNS } from "./TakeoverLine";
import { TakeoverRow } from "./TakeoverRow";
import { checkOf, homeRead } from "./takeoverBatch";
import type { Batch, BatchAction } from "./takeoverBatch";

export function TakeoverRows({
  labelledBy,
  rows,
  domains,
  batch,
  dispatch,
  readOnly,
  kind = "reflection",
}: {
  labelledBy: string;
  /** The server's list. */
  rows: readonly ReflectionTakeoverRow[] | undefined;
  /** The domains to draw, also those that left the list. */
  domains: readonly string[];
  batch: Batch;
  dispatch: Dispatch<BatchAction>;
  readOnly: boolean;
  kind?: HomeKind;
}): ReactElement {
  const byDomain = new Map((rows ?? []).map((row) => [row.domain, row]));
  return (
    <ul
      aria-labelledby={labelledBy}
      // Whoever tabs through the rows sees them below the sticky bar.
      className={`flex flex-col divide-y divide-hair border-b border-hair [&_a]:scroll-mt-44 [&_button]:scroll-mt-44 [&_input]:scroll-mt-44 ${TAKEOVER_COLUMNS}`}
    >
      {domains.map((domain) => {
        const row = byDomain.get(domain);
        const at = batch.starts.findIndex((one) => one.domain === domain);
        return (
          <TakeoverRow
            key={domain}
            domain={domain}
            home={
              batch.starts[at]?.home ??
              homeRead(batch, domain) ??
              batch.followed.get(domain) ??
              row?.home ??
              batch.unsent.get(domain)?.home ??
              ""
            }
            row={row}
            kind={kind}
            shut={readOnly ? READ_ONLY_REASON : undefined}
            selected={batch.selected.includes(domain)}
            check={checkOf(batch, domain)}
            followed={batch.followed.has(domain)}
            start={at < 0 ? undefined : at === 0 ? "turn" : "waiting"}
            unsent={batch.unsent.get(domain)?.why}
            onSelect={(on) => {
              dispatch({ type: "select", domains: [domain], on });
            }}
            onAnswered={(unsent) => {
              dispatch({
                type: "answered",
                domain,
                ...(unsent === undefined ? {} : { unsent }),
              });
            }}
          />
        );
      })}
    </ul>
  );
}
