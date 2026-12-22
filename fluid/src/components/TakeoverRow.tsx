/**
 * One domain on the page that takes over several Reflections: its checkbox
 * with the reason against it, what its check found, and where its takeover
 * stands.
 *
 * It draws the server's list until its own takeover is followed. From then on
 * it asks the status of its domain, sends the start when its turn comes, and
 * stays, also when the domain has left the list.
 */

import type { ReactElement, ReactNode } from "react";
import { useEffect, useEffectEvent, useId } from "react";
import { Link } from "react-router";

import { takeoverOfRow, takeoverRuns } from "../api/reflectionTakeover";
import type {
  ReflectionTakeover,
  ReflectionTakeoverRow,
} from "../api/reflectionTakeover";
import { domainSettingsRoute } from "../paths";
import { ProblemNotice } from "./ProblemNotice";
import { TakeoverFailure } from "./TakeoverFailure";
import { TakeoverPreview } from "./TakeoverPreview";
import { TakeoverStep } from "./TakeoverStep";
import { FOCUS_RING } from "./primitives";
import type { CheckResult, Unsent } from "./takeoverBatch";
import { useReflectionTakeover } from "./useReflectionTakeover";
import type { TakeoverAct } from "./useReflectionTakeover";
import { isUnreadable } from "./useTakeoverBatch";
import { useTakeoverFocus } from "./useTakeoverFocus";

/** How long the step from the list is as good as an answer of its own. */
const LIST_IS_FRESH_MS = 2_000;

const QUIET = "text-slate-600 dark:text-slate-400";

const DOMAIN_NAME = "font-medium wrap-anywhere";

export const BOX =
  "size-3.5 shrink-0 accent-accent-600 aria-disabled:opacity-50 dark:accent-accent-400";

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

  const reason = shut ?? row?.refusal ?? undefined;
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

  const startFailed = problem?.act === "start" ? problem : null;
  const drawn = followed
    ? busy === "start"
      ? undefined
      : takeover
    : row !== undefined && isUnreadable(row)
      ? takeoverOfRow(row)
      : undefined;
  const held = drawn?.step === "backup_held" && drawn.mode === "restore";
  const described = [
    `${id}-home`,
    reason !== undefined ? `${id}-reason` : null,
    startFailed !== null ? `${id}-problem` : null,
  ].filter((one) => one !== null);

  return (
    <li
      ref={area}
      onBlur={onBlur}
      aria-labelledby={`${id}-name`}
      className="flex flex-col gap-2 py-3 text-sm"
    >
      <div className="flex items-start gap-3">
        {/* The box keeps its place in a row without one. */}
        <span className="flex h-5 w-3.5 shrink-0 items-center">
          {offered && (
            <input
              id={`${id}-box`}
              type="checkbox"
              checked={selected && reason === undefined}
              // Still reachable while it is shut, so its reason is heard.
              aria-disabled={reason !== undefined ? true : undefined}
              aria-describedby={described.join(" ")}
              onChange={(event) => {
                if (reason !== undefined) {
                  return;
                }
                clearProblem();
                onSelect(event.target.checked);
              }}
              className={`${BOX} ${FOCUS_RING}`}
            />
          )}
        </span>
        <div className="min-w-0">
          {offered ? (
            <label
              id={`${id}-name`}
              htmlFor={`${id}-box`}
              className={DOMAIN_NAME}
            >
              {domain}
            </label>
          ) : (
            <span id={`${id}-name`} className={DOMAIN_NAME}>
              {domain}
            </span>
          )}
          <p id={`${id}-home`} className={`wrap-anywhere ${QUIET}`}>
            {`From ${home}`}
          </p>
          {offered && reason !== undefined && (
            <p id={`${id}-reason`} className="mt-1 wrap-anywhere">
              {reason}
            </p>
          )}
        </div>
      </div>
      <div className="flex min-w-0 flex-col gap-2 pl-6.5 empty:hidden">
        {offered && <CheckNote domain={domain} check={check} />}
        {place === "waiting" && <p className={QUIET}>Waiting for its start.</p>}
        {turn && (
          <p className={QUIET}>
            The server checks the backup before it starts. This can take a
            while.
          </p>
        )}
        {drawn !== undefined && (
          <TakeoverStep
            ref={stepBlock}
            domain={domain}
            takeover={drawn}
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
        {(followed || unsent === "unread") && error !== null && (
          <ProblemNotice error={error} alert={false} />
        )}
        {startFailed !== null && (
          <TakeoverFailure id={`${id}-problem`} problem={startFailed} />
        )}
      </div>
    </li>
  );
}

/** What the check of a selected domain says. The page announces it, not this. */
function CheckNote({
  domain,
  check,
}: {
  domain: string;
  check: CheckResult | "waiting" | "running" | undefined;
}): ReactElement | null {
  if (check === undefined) {
    return null;
  }
  if (check === "waiting") {
    return <p className={QUIET}>Waiting for its check.</p>;
  }
  if (check === "running") {
    return <p className={QUIET}>Checking the backup on GitHub.</p>;
  }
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
  return <TakeoverPreview preview={check.preview} oldServerNote={false} />;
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
