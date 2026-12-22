/**
 * One domain on the page that takes over several Reflections: a closed line
 * (`TakeoverLine`) with the details below it when they are asked for.
 *
 * It draws the server's list until its own takeover is followed. From then on
 * it asks the status of its domain, sends the start when its turn comes, and
 * stays, also when the domain has left the list.
 *
 * The details open by themselves once when the reader has to decide something,
 * when an answer was lost, and when a Cancel or a choice failed, because only
 * the details show it.
 */

import type { ReactElement } from "react";
import { useEffect, useEffectEvent, useId, useState } from "react";

import { problemDetail } from "../api/client";
import { takeoverOfRow, takeoverRuns } from "../api/reflectionTakeover";
import type {
  ReflectionTakeover,
  ReflectionTakeoverRow,
} from "../api/reflectionTakeover";
import { ProblemNotice } from "./ProblemNotice";
import { CheckNote, HomeHere } from "./TakeoverCheckNote";
import { TakeoverFailure } from "./TakeoverFailure";
import { TakeoverLine, shortAddress } from "./TakeoverLine";
import { TakeoverStep } from "./TakeoverStep";
import type { CheckResult, Unsent } from "./takeoverBatch";
import { useCut } from "./useCut";
import { lineOf } from "./takeoverRowWords";
import { failureText } from "./takeoverWords";
import { useReflectionTakeover } from "./useReflectionTakeover";
import type { TakeoverAct } from "./useReflectionTakeover";
import { isUnreadable } from "./useTakeoverBatch";
import { useTakeoverFocus } from "./useTakeoverFocus";

/** How long the step from the list is as good as an answer of its own. */
const LIST_IS_FRESH_MS = 2_000;

export function TakeoverRow({
  domain,
  home,
  row,
  shut,
  selected,
  check,
  followed,
  start: place,
  unsent,
  onSelect,
  onAnswered,
}: {
  domain: string;
  /** The old server. With a start, the one that was confirmed. */
  home: string;
  /** Undefined once the domain has left the list. */
  row: ReflectionTakeoverRow | undefined;
  /** Why nothing here can be changed at all. */
  shut: string | undefined;
  selected: boolean;
  check: CheckResult | "waiting" | "running" | undefined;
  /** Whether to ask the status of this domain. */
  followed: boolean;
  /** Where its start is: waiting for the ones before it, or its turn. */
  start: "waiting" | "turn" | undefined;
  unsent: Unsent | undefined;
  onSelect: (on: boolean) => void;
  /** The start has its answer, or was not sent. */
  onAnswered: (unsent?: Unsent) => void;
}): ReactElement {
  const id = useId();
  const { takeover, error, read, busy, problem, run, start, clearProblem } =
    useReflectionTakeover(domain, followed, LIST_IS_FRESH_MS);
  const {
    area,
    step: stepBlock,
    onBlur,
    pressed,
  } = useTakeoverFocus<HTMLLIElement>(followed ? takeover : undefined, problem);

  // The start, once per turn and only after a new look at the status.
  const turn = place === "turn";
  const send = useEffectEvent((now: ReflectionTakeover | null) => {
    if (now === null) {
      onAnswered("unread");
    } else if (now.mode === "restore" && !takeoverRuns(now.step)) {
      onAnswered("home_here");
    } else {
      start({ mode: "take_over", home }, () => {
        onAnswered();
      });
    }
  });
  useEffect(() => {
    if (!turn) {
      return;
    }
    let here = true;
    void read().then((now) => {
      if (here) {
        send(now);
      }
    });
    return () => {
      here = false;
    };
  }, [read, turn]);

  function press(act: Exclude<TakeoverAct, "start">) {
    pressed();
    run(act);
  }

  // Whether a new takeover could be asked for here at all. A reason against it
  // shuts the box; everything else here takes it away.
  const settled =
    !followed ||
    (takeover !== undefined &&
      !takeoverRuns(takeover.step) &&
      takeover.mode !== "restore" &&
      busy === null &&
      problem?.outcome !== "looking");
  const offered =
    row !== undefined &&
    !takeoverRuns(row.step) &&
    !isUnreadable(row) &&
    place === undefined &&
    settled;
  const refusal = offered ? (row.refusal ?? undefined) : undefined;

  const startFailed = problem?.act === "start" ? problem : null;
  const drawn = followed
    ? busy === "start"
      ? undefined
      : takeover
    : row !== undefined && isUnreadable(row)
      ? takeoverOfRow(row)
      : undefined;
  const held = drawn?.step === "backup_held" && drawn.mode === "restore";
  const readError = followed || unsent === "unread" ? error : null;
  const result = offered && typeof check === "object" ? check : undefined;
  const line = lineOf({
    place,
    sending: busy === "start",
    failed:
      startFailed === null
        ? null
        : {
            says: failureText(startFailed),
            refused: startFailed.outcome === "refused",
          },
    unsent,
    takeover: drawn,
    readError: readError === null ? null : problemDetail(readError),
    refusal,
    check: offered ? check : undefined,
  });

  const [open, setOpen] = useState(false);
  const failure =
    problem === null
      ? null
      : problem.outcome === "looking"
        ? "looking"
        : problem.act === "start"
          ? null // The closed row says it.
          : problem.outcome === "refused"
            ? "refused"
            : "lost";
  const [called, setCalled] = useState<{
    held: boolean;
    failure: typeof failure;
  }>({ held: false, failure: null });
  if (called.held !== held || called.failure !== failure) {
    setCalled({ held, failure });
    if (
      (held && !called.held) ||
      (failure !== null && failure !== called.failure)
    ) {
      setOpen(true);
    }
  }
  const [closedLine, cut] = useCut<HTMLDivElement>(
    // With a checkbox the name stands in another element.
    [String(offered), domain, shortAddress(home), line.fact?.text].join("\n"),
  );
  const more =
    cut.length > 0 ||
    result !== undefined ||
    unsent !== undefined ||
    startFailed !== null ||
    readError !== null ||
    (drawn !== undefined && drawn.step !== "none");

  // The preview names the old server itself.
  const previewed =
    result?.state === "passed" &&
    result.preview.mode === "take_over" &&
    result.preview.home !== null;
  return (
    <li
      ref={area}
      onBlur={onBlur}
      aria-labelledby={`${id}-name`}
      className="text-sm @2xl:col-span-full @2xl:grid @2xl:grid-cols-subgrid"
    >
      <TakeoverLine
        id={id}
        domain={domain}
        home={home}
        line={line}
        box={
          offered
            ? {
                on: selected && shut === undefined && refusal === undefined,
                shut: shut !== undefined || refusal !== undefined,
                because:
                  shut ?? (line.fact?.text === refusal ? undefined : refusal),
                onChange: (on) => {
                  clearProblem();
                  onSelect(on);
                },
              }
            : null
        }
        ref={closedLine}
        more={more}
        open={open}
        onOpenChange={setOpen}
      />
      {open && (
        <div
          id={`${id}-details`}
          className="flex min-w-0 flex-col gap-3 pt-1 pb-4 pl-6.5 @2xl:col-span-full"
        >
          {cut.includes("name") && (
            <p className="font-medium wrap-anywhere">{domain}</p>
          )}
          {!previewed && (
            <p className="wrap-anywhere text-slate-600 dark:text-slate-400">
              {`From ${home}`}
            </p>
          )}
          {refusal !== undefined && <p className="wrap-anywhere">{refusal}</p>}
          {result !== undefined && <CheckNote domain={domain} check={result} />}
          {drawn !== undefined && (
            <TakeoverStep
              ref={stepBlock}
              domain={domain}
              takeover={drawn}
              announce={false}
              busy={busy}
              problem={problem}
              disabledReason={shut ?? drawn.refusal ?? undefined}
              onCancel={
                followed && shut === undefined
                  ? () => {
                      press("cancel");
                    }
                  : undefined
              }
              onResolve={held ? press : undefined}
            />
          )}
          {unsent === "home_here" && (
            <HomeHere domain={domain}>{" Nothing was started."}</HomeHere>
          )}
          {unsent === "unread" && (
            <p>
              Nothing was started, because the server could not say where the
              takeover of this domain stands.
            </p>
          )}
          {readError !== null && (
            <ProblemNotice error={readError} alert={false} />
          )}
          {startFailed !== null && (
            <TakeoverFailure
              id={`${id}-problem`}
              problem={startFailed}
              alert={false}
            />
          )}
        </div>
      )}
    </li>
  );
}
