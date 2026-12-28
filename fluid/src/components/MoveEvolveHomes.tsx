/**
 * "Only the evolve home" on the page "Move homes here": every domain whose
 * evolve home is another server, to make this server the evolve home of
 * several at once.
 *
 * Nothing is replaced, so there is no backup to check and no address to type:
 * select, press "Move selected", answer one question. The question is about
 * what it names. When the selection or an old server changes, it closes.
 *
 * The list, the order of the starts and the rows are those of the Reflections
 * (`useTakeoverBatch`, `TakeoverRows`), with `kind` at `evolve`.
 */

import type { ReactElement } from "react";
import { useEffect, useRef, useState } from "react";

import { problemDetail } from "../api/client";
import { useAuth } from "../auth/AuthContext";
import { plural } from "../format";
import { NoticeLine } from "../screens/AdminParts";
import { READ_ONLY_REASON } from "./DestructiveAction";
import { SelectAll } from "./SelectAll";
import { shortAddress } from "./TakeoverLine";
import { TakeoverRows } from "./TakeoverRows";
import { BUTTON, CONTROL_HEIGHT, FOCUS_RING } from "./primitives";
import type { FromServer } from "./takeoverBatch";
import { STAY_HERE, progressText } from "./takeoverRowWords";
import { useTakeoverBatch } from "./useTakeoverBatch";

export function MoveEvolveHomes({
  onSending,
}: {
  /** Whether starts are still being sent. */
  onSending: (sending: boolean) => void;
}): ReactElement {
  const {
    capabilities: { readOnly },
  } = useAuth();
  const { rows, error, domains, open, batch, dispatch } = useTakeoverBatch(
    readOnly,
    "evolve",
  );
  const sending = batch.starts.length > 0;
  useEffect(() => {
    onSending(sending);
  }, [onSending, sending]);

  const moveButton = useRef<HTMLButtonElement>(null);
  const progressLine = useRef<HTMLParagraphElement>(null);
  const emptyLine = useRef<HTMLParagraphElement>(null);
  const question = useRef<HTMLHeadingElement>(null);
  function goToQuestion() {
    question.current?.focus({ preventScroll: true });
    question.current?.scrollIntoView();
  }

  // The selected domains with the home the list names, in the page's order.
  const chosen = domains.flatMap((domain) => {
    const home = batch.homes.get(domain);
    return home !== undefined && batch.selected.includes(domain)
      ? [{ domain, home }]
      : [];
  });
  const [asked, setAsked] = useState<readonly FromServer[] | null>(null);
  if (asked !== null && !sameStarts(asked, chosen)) {
    setAsked(null);
  }
  const asks = asked !== null;
  const asksBefore = useRef(false);
  useEffect(() => {
    const before = asksBefore.current;
    asksBefore.current = asks;
    if (asks) {
      goToQuestion();
    } else if (before && document.activeElement === document.body) {
      // It closed by itself, with the focus in it. The progress line goes
      // with the last domain of the list.
      (progressLine.current ?? emptyLine.current)?.focus({
        preventScroll: true,
      });
    }
  }, [asks]);

  return (
    <>
      {readOnly && <p className="text-sm text-muted">{READ_ONLY_REASON}</p>}
      {error !== null && (
        <NoticeLine kind="problem" text={problemDetail(error)} error={error} />
      )}
      {rows === undefined && error === null && (
        <p className="text-sm text-muted">Loading...</p>
      )}
      {rows !== undefined && error === null && domains.length === 0 && (
        <p
          ref={emptyLine}
          tabIndex={-1}
          className={`max-w-prose rounded text-sm text-muted ${FOCUS_RING}`}
        >
          There is nothing to move: no domain has its evolve home on another
          server.
        </p>
      )}

      {domains.length > 0 && (
        <section
          aria-labelledby="evolve-domains"
          className="flex flex-col gap-3"
        >
          <h2 id="evolve-domains" className="text-section">
            Domains with their evolve home on another server
          </h2>
          {!readOnly && (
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
                ref={moveButton}
                type="button"
                aria-disabled={chosen.length === 0}
                aria-describedby={
                  chosen.length === 0 ? "evolve-none-selected" : undefined
                }
                onClick={() => {
                  if (asks) {
                    goToQuestion();
                  } else if (chosen.length > 0) {
                    setAsked(chosen);
                  }
                }}
                className={`${CONTROL_HEIGHT} ${BUTTON.primary} aria-disabled:cursor-default aria-disabled:opacity-50`}
              >
                Move selected
              </button>
              {chosen.length === 0 && (
                <span id="evolve-none-selected" className="sr-only">
                  Select a domain first.
                </span>
              )}
              <div className="min-w-0 basis-full text-sm @2xl:flex-1 @2xl:basis-0">
                <p
                  ref={progressLine}
                  role="status"
                  tabIndex={-1}
                  data-testid="takeover-progress"
                  className={`rounded wrap-anywhere tabular-nums ${FOCUS_RING}`}
                >
                  {progressText(batch)}
                </p>
                {sending && <p>{STAY_HERE}</p>}
              </div>
            </div>
          )}
          <TakeoverRows
            labelledBy="evolve-domains"
            rows={rows}
            domains={domains}
            batch={batch}
            dispatch={dispatch}
            readOnly={readOnly}
            kind="evolve"
          />
        </section>
      )}
      {rows !== undefined && (
        <p className="max-w-prose text-sm text-muted">
          A domain without an evolve home is not listed. The first scheduled
          evolve run picks one.
        </p>
      )}

      {asked !== null && (
        <section
          aria-labelledby="evolve-question"
          className="flex flex-col items-start gap-4 rounded border border-slate-200 p-4 text-sm dark:border-slate-800"
        >
          <h2
            ref={question}
            id="evolve-question"
            tabIndex={-1}
            className={`scroll-mt-44 rounded text-section ${FOCUS_RING}`}
          >
            {`Move the evolve home of ${plural(asked.length, "domain", "domains")} to this server?`}
          </h2>
          <ul id="evolve-asked" className="flex flex-col gap-1">
            {asked.map(({ domain, home }) => (
              <li key={domain} className="wrap-anywhere">
                {`${domain}, now on ${shortAddress(home)}`}
              </li>
            ))}
          </ul>
          <div className="flex flex-wrap gap-2">
            <button
              type="button"
              aria-describedby="evolve-asked"
              onClick={() => {
                // The question goes with the press.
                progressLine.current?.focus();
                setAsked(null);
                dispatch({ type: "send", starts: asked });
              }}
              className={BUTTON.primary}
            >
              Move
            </button>
            <button
              type="button"
              onClick={() => {
                moveButton.current?.focus();
                setAsked(null);
              }}
              className={BUTTON.secondary}
            >
              Cancel
            </button>
          </div>
        </section>
      )}
    </>
  );
}

function sameStarts(
  one: readonly FromServer[],
  other: readonly FromServer[],
): boolean {
  return (
    one.length === other.length &&
    one.every(
      ({ domain, home }, at) =>
        other[at]?.domain === domain && other[at].home === home,
    )
  );
}
