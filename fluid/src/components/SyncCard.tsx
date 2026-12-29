/**
 * Where a team domain stands relative to its GitHub origin, and the one button
 * that closes the gap.
 *
 * Self-contained: it owns its query, so the domain screen mounts it and says
 * nothing else about sync. What it renders is decided by what the server
 * answers rather than by what the screen knows:
 *
 * - a 404 is a domain with no origin, which is most domains, and draws nothing
 *   at all - no card, no notice, no empty state. The status resource does not
 *   exist there, and a local domain has no sync story to tell;
 * - a status that has not landed yet also draws nothing, so the card appears
 *   once when it is known rather than reserving a box that jumps;
 * - any other refusal (GitHub switched off, and so on) keeps the card chrome
 *   and puts the server's own sentence where the numbers would be. The fix for
 *   those lives on the settings screen the message names, so the card quotes it
 *   rather than inventing its own advice.
 *
 * The one thing this card must never do is show stale numbers as fresh. The
 * engine answers a status call rather than failing it when the live check
 * cannot reach GitHub, retrying with no probe at all and reporting why as
 * `probe_error`; every number beside it is then local state alone. So the rows
 * still render - they are true about this copy - under a warning that says the
 * check failed in the server's words, and the checked day wears its staleness.
 *
 * "Sync now" is drawn only for a caller the server says may start a pull (an
 * instance admin or a manager of the domain). Everybody else reads when the
 * domain was synced last, whether that worked, and when the server syncs it
 * next: the server pulls every team domain on its own schedule.
 */

import { useQuery, useQueryClient } from "@tanstack/react-query";
import { Check, X } from "lucide-react";
import type { ReactElement } from "react";
import { useEffect, useRef, useState } from "react";

import {
  fetchSyncStatus,
  syncDomain,
  syncPullKey,
  syncStatusKey,
} from "../api/admin";
import type { SyncPullResult } from "../api/admin";
import { problemDetail } from "../api/client";
import { DOMAINS_QUERY_KEY } from "../api/domains";
import { isMissing } from "../domainRights";
import { formatInstant, plural, relativeTime } from "../format";
import { ConflictDialog } from "./ConflictDialog";
import { BUTTON, FOCUS_RING, waiting } from "./primitives";
import { refreshAfterWrite } from "../query/refreshAfterWrite";
import { PersonName } from "./PersonName";
import { ProblemNotice } from "./ProblemNotice";
import { useMutationOnce } from "../query/useMutationOnce";

/**
 * The warning face, for the one thing here that is neither fine nor a failure:
 * a report that arrived without the check behind it.
 *
 * The caution pair the chips already wear, at body size: amber-800 on
 * amber-100 is 6.41:1 and amber-300 on amber-950 is 10.37:1, both clear of the
 * 4.5:1 floor for text this size. Red is reserved for what actually failed to
 * answer, which is the branch below it.
 */
const STALE_CLASSES =
  "rounded bg-amber-100 px-3 py-2 text-sm text-amber-800 dark:bg-amber-950 dark:text-amber-300";

/** The words a failure is shown in, to tell two alike ones apart. */
function textOf(failure: Error | string | null): string | null {
  return failure === null || typeof failure === "string"
    ? failure
    : problemDetail(failure);
}

/** The refusal face, the same one every other screen announces a problem in. */
const ALERT_CLASSES =
  "rounded bg-red-50 px-3 py-2 text-sm text-red-800 dark:bg-red-950 dark:text-red-200";

/**
 * How many conflicting paths this line draws before it starts counting the
 * rest in words.
 *
 * A copy that drifted for a week can come back with dozens, and every one of
 * them is a button: uncapped, the line becomes a wall of paths that pushes the
 * rest of the card off the screen, and nobody settles thirty conflicts by
 * reading them all at once anyway. Eight is enough to start, and the count in
 * the lead sentence still says how many there really are.
 */
const CONFLICTS_SHOWN = 8;

export function SyncCard({ domain }: { domain: string }): ReactElement | null {
  const queryClient = useQueryClient();
  const [problem, setProblem] = useState<Error | string | null>(null);
  // The conflict being settled, by id, or null while none is. One at a time:
  // settling one is a decision that wants the whole screen.
  const [openConflict, setOpenConflict] = useState<string | null>(null);
  const conflictOpener = useRef<HTMLElement | null>(null);
  const headingRef = useRef<HTMLHeadingElement | null>(null);

  // The clock "Last sync" and "Next sync" read their relative phrases against. A minute
  // tick rather than a refetch: the check itself does not move, only how long
  // ago it reads does, so this redraws the sentence without asking the server
  // anything.
  const [now, setNow] = useState(() => new Date());
  useEffect(() => {
    const id = setInterval(() => {
      setNow(new Date());
    }, 60_000);
    return () => {
      clearInterval(id);
    };
  }, []);

  // No retry: the two answers this call has to distinguish are both immediate
  // and final - a domain with no origin, and an instance with GitHub off - and
  // retrying either would only delay the card by the backoff.
  const status = useQuery({
    queryKey: syncStatusKey(domain),
    queryFn: () => fetchSyncStatus(domain),
    retry: false,
  });

  const pull = useMutationOnce({
    mutationKey: syncPullKey(domain),
    mutationFn: () => syncDomain(domain),
    onSuccess: () => {
      setProblem(null);
    },
    onError: (error: Error) => {
      setProblem(error);
    },
    onSettled: () => {
      // Both of the things a pull can have changed: this card's own status,
      // and the listing every sidebar, card and switcher draws from - a pull
      // that applied files moves a domain's engram count and its last sync.
      void refreshAfterWrite(queryClient, { queryKey: syncStatusKey(domain) });
      void refreshAfterWrite(queryClient, { queryKey: DOMAINS_QUERY_KEY });
    },
  });

  if (status.isPending || isMissing(status.error)) {
    return null;
  }

  // The two halves of an answered call, each named once: a refusal the card
  // quotes, or a report the card reads.
  const failure = status.error;
  const sync = status.data ?? null;
  const refusal = failure;
  return (
    // The home card's chrome, on the tag the screen's other blocks use: a
    // labelled `section` is a region somebody navigating by landmark can reach
    // as "Team sync", which an `article` is not, and this is one of the two
    // named blocks of the domain screen rather than a card in a list.
    <section
      aria-labelledby="page-domain-sync"
      // A compact banner above the MANIFEST's lead (spec 5.3).
      className="flex flex-col gap-2 rounded-lg border border-hair bg-chrome px-4 py-3 text-sm wrap-anywhere"
    >
      <div className="flex flex-wrap items-baseline justify-between gap-3">
        <h2
          ref={headingRef}
          id="page-domain-sync"
          className="text-sm font-semibold"
        >
          Team sync
        </h2>
        {/* Secondary: keeping up with the origin is maintenance, not the act
            this screen is about, and the poller does it unattended anyway.
            Only for a caller the server lets start a pull: anybody else would
            only be refused, and the rows below say when the next one runs. */}
        {sync?.maySync === true && (
          <button
            type="button"
            {...waiting(pull.isPending)}
            onClick={() => {
              if (pull.isPending) return;
              setProblem(null);
              pull.mutate();
            }}
            className={BUTTON.secondary}
          >
            Sync now
          </button>
        )}
      </div>

      {/*
        The refusal and the report are not alternatives. A first read that is
        refused leaves nothing to show and this is the whole card; but a read
        that is refused AFTER one succeeded - a "Sync now" against an instance
        whose GitHub was switched off in the meantime - is a card that could
        not be updated, not a card whose facts were withdrawn, so the rows it
        already showed stay under the refusal rather than vanishing from under
        the reader.
      */}
      {refusal !== null && (
        <ProblemNotice error={refusal} className={ALERT_CLASSES} />
      )}
      {sync !== null && (
        <>
          {/*
            Only at a literal false. The status route answers with the
            connection rather than refusing over it, so this is the one place
            a disconnected instance is ever told why its report is thin - and
            the probe error above it says the check failed without ever
            naming the cause. A report that carries no connection block says
            nothing, which is not the same as saying no.
          */}
          {sync.connected === false && (
            <p
              role="status"
              className="text-sm text-slate-500 dark:text-slate-400"
            >
              {
                "Not connected - connect GitHub in the avatar menu, under Administration > GitHub connection, to sync."
              }
            </p>
          )}
          {sync.probeError !== null && (
            <p role="alert" className={STALE_CLASSES}>
              {`The last origin check failed, so these numbers are this copy's own: ${sync.probeError}`}
            </p>
          )}
          <dl className="grid grid-cols-[max-content_1fr] gap-x-4 gap-y-1 text-sm">
            <dt className="text-slate-500 dark:text-slate-400">Repository</dt>
            <dd className="font-mono">{sync.repo}</dd>
            {sync.branch !== null && (
              <>
                <dt className="text-slate-500 dark:text-slate-400">Branch</dt>
                <dd className="font-mono">{sync.branch}</dd>
              </>
            )}
            <dt className="text-slate-500 dark:text-slate-400">Last sync</dt>
            <dd className="tabular-nums" title={lastSyncAt(sync) ?? undefined}>
              <ResultIcon mark={lastSyncMark(sync)} />
              {lastSync(sync, now)}
            </dd>
            {sync.nextDue !== null && (
              <>
                <dt className="text-slate-500 dark:text-slate-400">
                  Next sync
                </dt>
                <dd
                  className="tabular-nums"
                  title={nextWait(sync) ?? undefined}
                >
                  {nextSync(sync, now)}
                </dd>
              </>
            )}
          </dl>
          {/* Why the last pull failed, for a caller who may start the next
              one; the server sends the reason to nobody else, and the cross
              above already says that it failed. */}
          {sync.lastResult?.outcome === "error" &&
            sync.lastResult.error !== null && (
              <p role="status" className={STALE_CLASSES}>
                {`The last sync failed: ${sync.lastResult.error}`}
              </p>
            )}
          <p className="flex flex-wrap gap-x-4 gap-y-1 text-sm">
            <span>
              {plural(
                sync.localChanges,
                "pending local change",
                "pending local changes",
              )}
            </span>
            <span>
              {plural(sync.openProposals, "open proposal", "open proposals")}
            </span>
            {/* The two exceptional counts, each shown only when it is not
                zero: "0 declined proposals" and "0 conflicts to settle" are
                the normal state of every team domain, and a card that recites
                them teaches a reader to skim past the line that one day says
                something. Declined work is informational, a conflict is
                somebody's next task, and the wording is what says which. */}
            {sync.declinedProposals > 0 && (
              <span role="status">
                {plural(
                  sync.declinedProposals,
                  "declined proposal",
                  "declined proposals",
                )}
              </span>
            )}
            {sync.conflicts > 0 && (
              <span role="status" className="flex flex-wrap items-center gap-2">
                {/* The count is the sentence; the paths are what turns it
                    into somewhere to go. A report that carried a bare count,
                    or paths with no id to address a conflict by, still says
                    how many there are - it just has nothing to open, and the
                    colon goes with the list rather than promising one. */}
                {conflictLead(sync)}
                {sync.conflictList.slice(0, CONFLICTS_SHOWN).map((conflict) => (
                  <button
                    key={conflict.id}
                    type="button"
                    onClick={(event) => {
                      conflictOpener.current = event.currentTarget;
                      setOpenConflict(conflict.id);
                    }}
                    className={`text-left font-mono underline ${FOCUS_RING}`}
                  >
                    {conflict.path}
                  </button>
                ))}
                {/* Plain text, deliberately: there is nothing behind it to
                    press, and the ones it stands for are settled by working
                    through the eight above until the list runs short. */}
                {sync.conflictList.length > CONFLICTS_SHOWN && (
                  <span className="text-slate-500 dark:text-slate-400">
                    {`and ${String(sync.conflictList.length - CONFLICTS_SHOWN)} more`}
                  </span>
                )}
              </span>
            )}
          </p>
          {/*
            What no share would pick up. In review mode a write joins its
            author's own draft and never reaches the folder the team shares, so
            the line above is true at zero over a pile of unshared work; this is
            the sentence that says so. Drawn only on a domain the server says
            reviews changes - on any other one there is nothing to draw, since
            nobody can draft there.
          */}
          {sync.reviewing && <p className="text-sm">{draftLine(sync)}</p>}
          {/*
            And the coordination half, on the presence of the key rather than on
            anything this side works out: the server sends it to whoever holds
            the domain and to nobody else, which is a per-domain answer a
            browser cannot make. Names and counts, because a draft is unshared
            by definition and what is in it is its author's until they share it.
          */}
          {sync.drafts !== null && sync.drafts.length > 0 && (
            <table className="text-sm">
              <caption className="text-left text-slate-500 dark:text-slate-400">
                Drafts held here
              </caption>
              <tbody>
                {sync.drafts.map((holder) => (
                  <tr key={holder.actor}>
                    <th scope="row" className="pr-4 text-left font-normal">
                      <PersonName
                        login={holder.actor}
                        display={holder.display}
                      />
                    </th>
                    <td className="whitespace-nowrap tabular-nums">
                      {plural(holder.entries, "draft", "drafts")}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
          {/* Only when the origin is actually ahead: `behind` is null when
                nothing probed it, and "not behind" is not a fact then. */}
          {sync.behind === true && (
            <p className="text-sm">
              Behind upstream: the origin has work this copy does not.
            </p>
          )}
        </>
      )}

      {/*
        The pull's own refusal, unless the status is already saying the same
        sentence: an instance with GitHub switched off refuses both calls with
        one message, and two byte-identical alerts read as two problems. A
        pull that failed for its OWN reason still gets its own line - what is
        suppressed is the repetition, not the second cause.
      */}
      {problem !== null && textOf(problem) !== textOf(refusal) && (
        <ProblemNotice error={problem} className={ALERT_CLASSES} />
      )}

      {openConflict !== null && (
        <ConflictDialog
          opener={conflictOpener}
          otherwise={headingRef}
          domain={domain}
          conflictId={openConflict}
          onClose={() => {
            setOpenConflict(null);
          }}
        />
      )}
    </section>
  );
}

/**
 * What this session is holding in a reviewing domain, in words.
 *
 * Zero says so out loud here rather than staying silent the way the exceptional
 * counts above do, and the difference is what the reader is being told: a
 * reviewing domain is one where work can be under way that the sync numbers
 * cannot see, so "none of it is yours" is an answer somebody came here for. A
 * count the index could not answer says that instead, because it is neither.
 */
function draftLine(sync: { myDrafts: number | null }): string {
  if (sync.myDrafts === null) {
    return "Your drafts here could not be counted.";
  }
  if (sync.myDrafts === 0) {
    return "You are holding no drafts here.";
  }
  return sync.myDrafts === 1
    ? "1 draft change of yours awaits sharing."
    : `${String(sync.myDrafts)} draft changes of yours await sharing.`;
}

/**
 * The lead-in the conflict line wears: the count, and a colon exactly when
 * there are paths after it.
 *
 * The count and the list are read from the same field and can still disagree.
 * The status route embeds the conflicts themselves, but the poll overview
 * counts them and an older report lists bare paths with no id, and a conflict
 * with no id is one nothing on this side can open. So the sentence is drawn
 * from the count either way, and only the buttons depend on the list.
 */
function conflictLead(sync: {
  conflicts: number;
  conflictList: unknown[];
}): string {
  const line = plural(
    sync.conflicts,
    "conflict to settle",
    "conflicts to settle",
  );
  return sync.conflictList.length === 0 ? line : `${line}:`;
}

/**
 * When the domain was synced last: the time of the last pull attempt the
 * server recorded, or, with none recorded (the server restarted since), the
 * last successful check, which is a sync that worked.
 */
function lastSyncAt(sync: {
  lastResult: SyncPullResult | null;
  lastChecked: string | null;
}): string | null {
  return sync.lastResult?.at ?? sync.lastChecked;
}

/**
 * The mark before the last sync's time: how the last recorded attempt went,
 * else a success for a stored check, else nothing.
 */
function lastSyncMark(sync: {
  lastResult: SyncPullResult | null;
  lastChecked: string | null;
}): "succeeded" | "failed" | null {
  if (sync.lastResult !== null) {
    return sync.lastResult.outcome === "error" ? "failed" : "succeeded";
  }
  return sync.lastChecked === null ? null : "succeeded";
}

/**
 * The "Last sync" row's words. With a recorded attempt it is that attempt's
 * time; when the attempt failed and an earlier check succeeded, the time of
 * that success follows, so a cross is never read as the time of the last good
 * sync. Without a recorded attempt it is the last check, as [`lastChecked`]
 * words it.
 */
function lastSync(
  sync: {
    lastResult: SyncPullResult | null;
    lastChecked: string | null;
    probeError: string | null;
  },
  now: Date,
): string {
  const at = sync.lastResult?.at ?? null;
  if (sync.lastResult === null || at === null) {
    return lastChecked(sync, now);
  }
  const when = instantAndRelative(at, now);
  if (
    sync.lastResult.outcome === "error" &&
    sync.lastChecked !== null &&
    Date.parse(sync.lastChecked) < Date.parse(at)
  ) {
    return `${when}, last success ${formatInstant(sync.lastChecked)}`;
  }
  return when;
}

/** An instant as local date and time, with how long ago or ahead it is. */
function instantAndRelative(value: string, now: Date): string {
  const instant = formatInstant(value);
  const relative = relativeTime(value, now);
  return relative === null ? instant : `${instant}, ${relative}`;
}

/**
 * When the origin was last checked, in words, and whether that check still
 * stands.
 *
 * The instant reads as this browser's own local date and time, with how long
 * ago it was alongside it - "2026-09-17 14:32, 13 minutes ago" - because a
 * bare timestamp asks a reader to do the subtraction themselves. A failed
 * probe leaves the timestamp untouched - it is when the check last SUCCEEDED
 * - so that pair alone would read as fresh on a copy that has not reached
 * GitHub since; `(stale)` after it says otherwise. Never checked at all says
 * so instead: a day that does not exist gets neither a time nor a staleness
 * marker.
 */
function lastChecked(
  sync: { lastChecked: string | null; probeError: string | null },
  now: Date,
): string {
  if (sync.lastChecked === null) {
    return "not yet";
  }
  const instant = formatInstant(sync.lastChecked);
  const relative = relativeTime(sync.lastChecked, now);
  const when = relative === null ? instant : `${instant}, ${relative}`;
  return sync.probeError === null ? when : `${when} (stale)`;
}

/**
 * The small mark before "Last sync": a check when the last sync worked, a
 * cross when it failed, nothing when there is none to speak of. Each has a
 * name a screen reader reads, since the colour and the shape alone say
 * nothing to it.
 */
function ResultIcon({
  mark,
}: {
  mark: "succeeded" | "failed" | null;
}): ReactElement | null {
  if (mark === null) {
    return null;
  }
  const failed = mark === "failed";
  const Glyph = failed ? X : Check;
  return (
    <span
      role="img"
      aria-label={failed ? "failed" : "succeeded"}
      className={`mr-1.5 inline-flex align-[-2px] ${
        failed
          ? "text-red-700 dark:text-red-300"
          : "text-emerald-600 dark:text-emerald-400"
      }`}
    >
      <Glyph aria-hidden="true" size={14} strokeWidth={2.25} />
    </span>
  );
}

/**
 * The instant the next pull waits for: the rate limit's end when GitHub holds
 * every pull past the scheduled one, else the scheduled one.
 */
function nextWait(sync: {
  nextDue: string | null;
  rateLimitedUntil: string | null;
}): string | null {
  if (
    sync.nextDue !== null &&
    sync.rateLimitedUntil !== null &&
    Date.parse(sync.rateLimitedUntil) > Date.parse(sync.nextDue)
  ) {
    return sync.rateLimitedUntil;
  }
  return sync.nextDue;
}

/**
 * When the server pulls the domain next, in words, drawn like "Last sync": the
 * local date and time with how far off it is. A time already passed reads "due
 * now", since the server pulls it on its next round. While GitHub's rate limit
 * holds every pull past the scheduled time, the limit's end is the time, and
 * the row says why.
 */
function nextSync(
  sync: { nextDue: string | null; rateLimitedUntil: string | null },
  now: Date,
): string {
  const at = nextWait(sync);
  if (at === null) {
    return "not yet";
  }
  const instant = formatInstant(at);
  const due = Date.parse(at);
  const relative =
    !Number.isNaN(due) && due <= now.getTime()
      ? "due now"
      : relativeTime(at, now);
  const when = relative === null ? instant : `${instant}, ${relative}`;
  return at === sync.nextDue
    ? when
    : `${when} (waiting for GitHub's rate limit)`;
}
