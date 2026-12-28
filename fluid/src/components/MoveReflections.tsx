/**
 * "Reflections" on the page "Move homes here": every domain whose Reflection
 * has its home on another server, to make this server the home of several at
 * once.
 *
 * Three steps, each on a press: select, check the backups, confirm the old
 * server. Opening the page asks the server for the list and nothing else. The
 * order of checks and starts is in `useTakeoverBatch`, one domain is a
 * `TakeoverRow`, and a single domain can also be taken over in its settings.
 *
 * Every domain is one line, and the bar above the list stays in view: it has
 * the controls for the selection and the one line that says how far the page
 * is. That line is announced, so the rows stay quiet about their checks.
 */

import type { ReactElement } from "react";
import { useEffect, useRef } from "react";
import { Link } from "react-router";

import { problemDetail } from "../api/client";
import { useAuth } from "../auth/AuthContext";
import { NoticeLine } from "../screens/AdminParts";
import { READ_ONLY_REASON } from "./DestructiveAction";
import { TakeoverConfirm } from "./TakeoverConfirm";
import { OldServerNote } from "./TakeoverPreview";
import { SelectAll } from "./SelectAll";
import { TakeoverRows } from "./TakeoverRows";
import { BUTTON, CONTROL_HEIGHT, FOCUS_RING } from "./primitives";
import { canCheck, groupsToConfirm, progressOf } from "./takeoverBatch";
import { STAY_HERE, progressText } from "./takeoverRowWords";
import { useTakeoverBatch } from "./useTakeoverBatch";

export function MoveReflections({
  onSending,
}: {
  /** Whether starts are still being sent. */
  onSending: (sending: boolean) => void;
}): ReactElement {
  const { capabilities } = useAuth();
  const { rows, error, domains, open, batch, dispatch } = useTakeoverBatch(
    capabilities.readOnly,
  );
  const sending = batch.starts.length > 0;
  useEffect(() => {
    onSending(sending);
  }, [onSending, sending]);
  const progressLine = useRef<HTMLParagraphElement>(null);
  const question = useRef<HTMLHeadingElement>(null);

  const groups = groupsToConfirm(batch);
  const mayCheck = canCheck(batch);

  return (
    <>
      <p className="text-sm text-muted">
        The pages come back from the backup on GitHub.
      </p>

      {capabilities.readOnly && (
        <p className="text-sm text-muted">{READ_ONLY_REASON}</p>
      )}
      {error !== null && (
        <NoticeLine kind="problem" text={problemDetail(error)} error={error} />
      )}
      {rows === undefined && error === null && (
        <p className="text-sm text-muted">Loading...</p>
      )}
      {rows !== undefined && error === null && domains.length === 0 && (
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
          {!capabilities.readOnly && (
            <p id="takeover-check-does" className="text-sm text-muted">
              Check selected downloads the backups and shows what a takeover
              would change. Nothing is changed yet.
            </p>
          )}
          {!capabilities.readOnly && (
            // In view while the list scrolls, below the app's header.
            <div className="sticky top-14 z-10 -mb-3 flex flex-wrap items-center gap-x-4 gap-y-1.5 border-b border-hair bg-canvas/95 py-2 backdrop-blur">
              {open.length > 1 && (
                <SelectAll
                  domains={open}
                  selected={batch.selected}
                  onSelect={(on) => {
                    dispatch({ type: "select", domains: open, on });
                  }}
                />
              )}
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
              <div className="min-w-0 basis-full text-sm @2xl:flex-1 @2xl:basis-0">
                <p
                  ref={progressLine}
                  role="status"
                  tabIndex={-1}
                  data-testid="takeover-progress"
                  className={`rounded wrap-anywhere tabular-nums ${FOCUS_RING}`}
                >
                  {progressText(batch)}
                  {progressOf(batch) === null && groups.length > 0 && (
                    <>
                      {batch.started ? " " : ". "}
                      <Link
                        to="#takeover-confirm"
                        onClick={(event) => {
                          event.preventDefault();
                          question.current?.focus({ preventScroll: true });
                          question.current?.scrollIntoView();
                        }}
                        className={`rounded text-link underline underline-offset-2 hover:no-underline ${FOCUS_RING}`}
                      >
                        Confirm the takeover
                      </Link>
                    </>
                  )}
                </p>
                {sending && <p>{STAY_HERE}</p>}
              </div>
            </div>
          )}
          <TakeoverRows
            labelledBy="takeover-domains"
            rows={rows}
            domains={domains}
            batch={batch}
            dispatch={dispatch}
            readOnly={capabilities.readOnly}
          />
        </section>
      )}

      {groups.length > 0 && (
        <section
          aria-labelledby="takeover-confirm"
          className="flex flex-col gap-4 rounded border border-slate-200 p-4 dark:border-slate-800"
        >
          <h2
            ref={question}
            id="takeover-confirm"
            tabIndex={-1}
            className={`scroll-mt-44 rounded text-section ${FOCUS_RING}`}
          >
            Confirm the takeover
          </h2>
          <div className="max-w-prose text-sm">
            <OldServerNote />
          </div>
          <div className="flex flex-col divide-y divide-hair">
            {groups.map((group) => (
              <TakeoverConfirm
                key={group.home}
                group={group}
                onConfirm={() => {
                  // The form goes with the press.
                  progressLine.current?.focus();
                  dispatch({ type: "start", domains: group.domains });
                }}
              />
            ))}
          </div>
        </section>
      )}
    </>
  );
}
