/**
 * Administration > Take over Reflections: every domain whose Reflection has
 * its home on another server, to make this server the home of several at once.
 *
 * Three steps, each on a press: select, check the backups, confirm the old
 * server. Opening the page asks the server for the list and nothing else. The
 * order of checks and starts is in `useTakeoverBatch`, one domain is a
 * `TakeoverRow`, and a single domain can also be taken over in its settings.
 *
 * The page has one line that says how far it is. It is announced, so the rows
 * themselves stay quiet about their checks.
 */

import type { ReactElement } from "react";
import { useEffect, useRef } from "react";

import { problemDetail } from "../api/client";
import { useAuth } from "../auth/AuthContext";
import { READ_ONLY_REASON } from "../components/DestructiveAction";
import { TakeoverConfirm } from "../components/TakeoverConfirm";
import { OldServerNote } from "../components/TakeoverPreview";
import { BOX, TakeoverRow } from "../components/TakeoverRow";
import { BUTTON, CONTROL_HEIGHT, FOCUS_RING } from "../components/primitives";
import {
  canCheck,
  checkOf,
  groupsToConfirm,
  progressOf,
  uncheckedCount,
} from "../components/takeoverBatch";
import type { Batch } from "../components/takeoverBatch";
import { isChoosable, useTakeoverBatch } from "../components/useTakeoverBatch";
import { usePageTitle } from "../usePageTitle";
import { NoticeLine, PageHeader } from "./AdminParts";

const TITLE = "Take over Reflections";

export default function AdminReflections() {
  usePageTitle(TITLE);
  const { capabilities } = useAuth();
  const { rows, error, batch, dispatch } = useTakeoverBatch(
    capabilities.readOnly,
  );
  const progressLine = useRef<HTMLParagraphElement>(null);

  // A row that was confirmed or followed stays when its domain leaves the
  // list, and in its place: the server sorts by name in the same way.
  const byDomain = new Map((rows ?? []).map((row) => [row.domain, row]));
  const domains = [
    ...new Set([
      ...byDomain.keys(),
      ...batch.followed.keys(),
      ...batch.starts.map(({ domain }) => domain),
      ...batch.unsent.keys(),
    ]),
  ].toSorted();
  const groups = groupsToConfirm(batch);
  const mayCheck = canCheck(batch);
  // One that was started here is offered in its own row, once it has ended.
  const open = capabilities.readOnly
    ? []
    : (rows ?? [])
        .filter(
          (row) =>
            isChoosable(row) &&
            !batch.followed.has(row.domain) &&
            !batch.starts.some(({ domain }) => domain === row.domain),
        )
        .map(({ domain }) => domain);

  return (
    <div className="flex max-w-4xl flex-col gap-6">
      <PageHeader title={TITLE}>
        Make this server the home of Reflections that have their home on another
        server. Their pages come back from the backup on GitHub.
      </PageHeader>

      {capabilities.readOnly && (
        <p className="text-sm text-muted">{READ_ONLY_REASON}</p>
      )}
      {error !== null && (
        <NoticeLine kind="problem" text={problemDetail(error)} error={error} />
      )}
      {rows === undefined && error === null && (
        <p className="text-sm text-muted">Loading...</p>
      )}
      {rows !== undefined && domains.length === 0 && (
        <p className="max-w-prose text-sm text-muted">
          There is nothing to take over: no domain with a Reflection has its
          home on another server. To restore a Reflection whose home is this
          server, open the settings of the domain and go to the danger zone.
        </p>
      )}

      {domains.length > 0 && (
        <section
          aria-labelledby="takeover-domains"
          className="flex flex-col gap-3"
        >
          <h2 id="takeover-domains" className="text-section">
            Domains with their home on another server
          </h2>
          {open.length > 1 && (
            <SelectAll
              domains={open}
              selected={batch.selected}
              onSelect={(on) => {
                dispatch({ type: "select", domains: open, on });
              }}
            />
          )}
          <ul
            aria-labelledby="takeover-domains"
            className="flex flex-col divide-y divide-hair border-y border-hair"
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
                    batch.followed.get(domain) ??
                    batch.unsent.get(domain)?.home ??
                    row?.home ??
                    ""
                  }
                  row={row}
                  shut={capabilities.readOnly ? READ_ONLY_REASON : undefined}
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

          {!capabilities.readOnly && (
            <div className="flex flex-col items-start gap-2">
              <button
                type="button"
                aria-disabled={!mayCheck}
                aria-describedby="takeover-check-does"
                onClick={() => {
                  if (mayCheck) {
                    dispatch({ type: "check", order: domains });
                  }
                }}
                className={`${CONTROL_HEIGHT} ${BUTTON.primary} aria-disabled:cursor-default aria-disabled:opacity-50`}
              >
                Check selected
              </button>
              <p id="takeover-check-does" className="text-caption text-muted">
                Downloads the backup of each selected domain and shows what a
                takeover would change. Nothing is changed yet.
              </p>
            </div>
          )}
          <p
            ref={progressLine}
            role="status"
            tabIndex={-1}
            data-testid="takeover-progress"
            className={`rounded text-sm ${FOCUS_RING}`}
          >
            {progressText(batch, groups.length > 0)}
          </p>
          {batch.starts.length > 0 && (
            <p className="text-sm">
              Keep this page open until every start is sent. If you leave it,
              the rest is not started.
            </p>
          )}
        </section>
      )}

      {groups.length > 0 && (
        <section
          aria-labelledby="takeover-confirm"
          className="flex flex-col gap-4 rounded border border-slate-200 p-4 dark:border-slate-800"
        >
          <h2 id="takeover-confirm" className="text-section">
            Confirm the takeover
          </h2>
          <div className="max-w-prose text-sm">
            <OldServerNote />
          </div>
          {groups.map(({ home, domains: covered }) => (
            <TakeoverConfirm
              key={home}
              home={home}
              domains={covered}
              onConfirm={() => {
                // The form goes with the press.
                progressLine.current?.focus();
                dispatch({ type: "start", domains: covered });
              }}
            />
          ))}
        </section>
      )}
    </div>
  );
}

function progressText(batch: Batch, confirmable: boolean): string {
  const now = progressOf(batch);
  if (now !== null) {
    const at = `${String(now.at)} of ${String(now.of)}: ${now.domain}.`;
    return now.doing === "check"
      ? `Checking the backup ${at} This can take a while.`
      : `Sending start ${at}`;
  }
  if (confirmable) {
    return "The checks are done. Confirm the takeover below.";
  }
  if (batch.started) {
    return "Every start has its answer. Each row shows how its domain goes on.";
  }
  return batch.selected.length > 0 && uncheckedCount(batch) === 0
    ? "The checks are done. No selected domain can be taken over. Each row says why."
    : "";
}

function SelectAll({
  domains,
  selected,
  onSelect,
}: {
  domains: string[];
  selected: readonly string[];
  onSelect: (on: boolean) => void;
}): ReactElement {
  const box = useRef<HTMLInputElement>(null);
  const count = domains.filter((domain) => selected.includes(domain)).length;
  const all = count === domains.length;
  const some = count > 0 && !all;
  useEffect(() => {
    if (box.current) {
      box.current.indeterminate = some;
    }
  }, [some]);
  return (
    <label className="flex items-center gap-3 self-start text-sm">
      <input
        ref={box}
        type="checkbox"
        checked={all}
        onChange={(event) => {
          onSelect(event.target.checked);
        }}
        className={`${BOX} ${FOCUS_RING}`}
      />
      Select all
    </label>
  );
}
