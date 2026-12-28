/**
 * Maintenance: what the knowledge needs next.
 *
 * A report, not a workbench. The sweep behind it reads every registered domain
 * and changes nothing, and neither does looking at it: there is no button here
 * that edits an engram, because the work a finding names is work somebody does
 * in the engram itself, having read it. So every finding links to the engram it
 * fired on, and that link is the whole of what this screen asks of a reader.
 *
 * Three buttons are the exception, and each of them is about the QUEUE rather
 * than about the knowledge. Acknowledging rules a finding intentional so
 * future sweeps stop raising it; taking that back un-rules it; and deleting an
 * orphaned attachment settles the one finding whose whole resolution is that
 * the file should not exist. None of them fires on arrival, on a refetch or on
 * a toggle - only on a press.
 *
 * What an acknowledgment silences is never hidden. The count of it rides every
 * sweep, it is said under the queue whether or not anybody asks, and the toggle
 * beside it fetches the silenced rows and draws them muted with the note that
 * silenced each one. An acknowledgment given for evidence that has since moved
 * is not silence at all: that finding comes back saying so.
 *
 * A finding that names no engram - an orphaned attachment, a domain's drifted
 * tag vocabulary - is drawn like any other, with its subject in plain text
 * rather than as a link. Fabricating a link to an engram that does not exist
 * would be exactly the thing those findings are about, and dropping the rows
 * instead (which this screen used to do) left the tally counting findings
 * nobody could see.
 *
 * The queue arrives ranked across the whole result and is drawn under the
 * catalog's four families, in the catalog's own order, because the shape of a
 * backlog is what somebody opening this page came to see - a flat hundred rows
 * would answer a different question. The family of a row is read off its rule
 * id (`api/evolve.ts` says why), and a rule from a catalog newer than this
 * client is drawn under its own heading rather than guessed into one of the
 * four.
 *
 * Two things the page refuses to blur. A judgment finding wears its class on
 * its face, because it is a question for a person rather than a change to
 * apply. And an empty queue is good news: it is said in the words of good news
 * and never in the shape of a failure.
 *
 * What that class means is the engine's own sentence, and it rides the sweep
 * rather than the rows: it is the legend above the queue, said once, because
 * the chip on a finding is shorthand for it and a shorthand needs its key on
 * the page exactly once.
 *
 * The two filters are inputs to the sweep, not lenses over what it returned.
 * That is the whole of what makes them honest: the engine ranks the entire
 * result and answers with one capped page of it, so a page taken unfiltered is
 * whatever family and domain rank highest, and narrowing it here would only
 * ever show the part of a domain that already survived somebody else's
 * ranking. A queue that says "Temporal 8" and can draw one of them is the
 * shape of that bug. So both filters ride the query key and go to the server,
 * which re-sweeps scoped and ranks that.
 *
 * The domain choices come from the domain listing rather than from the
 * findings, for the same reason: a domain whose work never ranks into the page
 * is exactly the domain somebody needs to be able to ask about.
 */

import { usePageTitle } from "../usePageTitle";
import { useQueries, useQuery, useQueryClient } from "@tanstack/react-query";
import { useId, useState } from "react";
import { Link } from "react-router";

import { MissedPagesList } from "../components/MissedReflectionPages";

import {
  automationQuery,
  lastRunSentence,
  runUsageSentence,
} from "../api/automation";
import { DOMAINS_QUERY_KEY, fetchDomains } from "../api/domains";
import type {
  EvolveAction,
  EvolveFamily,
  EvolveFinding,
  EvolveQueue,
} from "../api/evolve";
import {
  EVOLVE_FAMILIES,
  EVOLVE_FAMILY_BLURBS,
  EVOLVE_FAMILY_TITLES,
  EVOLVE_KEY_ROOT,
  EVOLVE_STALE_MS,
  acknowledgeFinding,
  evolveFamily,
  evolveKey,
  fetchEvolveQueue,
  unacknowledgeFinding,
} from "../api/evolve";
import { deleteAttachment } from "../api/files";
import { useAuth } from "../auth/AuthContext";
import { isMissing } from "../domainRights";
import { mayWriteIn } from "../domainWritable";
import { Loading } from "../components/Loading";
import {
  BUTTON,
  CHROME_LINK,
  Chip,
  FIELD,
  TOGGLE,
} from "../components/primitives";
import type { ChipVariant } from "../components/primitives";
import { plural, relativeTime } from "../format";
import { engramRoute } from "../paths";
import { refreshAfterWrite } from "../query/refreshAfterWrite";
import { ProblemNotice } from "../components/ProblemNotice";
import { useSidebarAnnounces } from "../components/sidebarState";

/** Every domain, as the filter writes it. */
const EVERY_DOMAIN = "";

/**
 * One group of findings under one heading.
 *
 * `title` rather than a family value, because the last group is the one whose
 * rules this client does not recognize and which therefore has no family at
 * all.
 */
interface FindingGroup {
  key: string;
  title: string;
  blurb: string;
  findings: EvolveFinding[];
}

export default function Maintenance() {
  const sidebarAnnounces = useSidebarAnnounces();
  usePageTitle("Maintenance");
  const [domain, setDomain] = useState(EVERY_DOMAIN);
  // Empty is every family, which is what the engine reads an empty filter as.
  // Kept as the catalog's own values rather than a set of booleans, because it
  // is a query parameter before it is a control.
  const [families, setFamilies] = useState<EvolveFamily[]>([]);
  const [showAcknowledged, setShowAcknowledged] = useState(false);
  const { capabilities } = useAuth();
  const queryClient = useQueryClient();

  // The listing the sidebar already read, under the same key: the domain
  // filter offers every registered domain rather than only the ones with
  // something on this page, and costs nothing on the wire to do it.
  const listing = useQuery({
    queryKey: DOMAINS_QUERY_KEY,
    queryFn: fetchDomains,
  });
  // The domains this caller may write into, by the listing row: the server
  // leaves a locked domain out of the queue, and this hides the controls for
  // one that is off the write list, or one GitHub governs where this
  // account only reads (and shows them where GitHub lets a viewer write).
  const canWriteIn = (name: string) =>
    mayWriteIn(
      capabilities,
      listing.data?.domains.find((d) => d.name === name),
    );
  // Fetched on arrival, on the Refresh button, when the acknowledged rows are
  // asked for or given back, and after a write that changes what the queue
  // holds. Never on anything else: the app's default is to refetch a stale
  // query whenever the window comes back, which is right for a listing and
  // wrong for this, because the sweep reads every engram of every domain and
  // alt-tabbing to a page somebody left open is not somebody asking for it
  // again. Both doors are shut rather than one, because they are different
  // doors - the flag stops a focus from re-sweeping a page that is already
  // open, and the freshness window stops the remount that following a finding
  // to its engram and coming back would otherwise cost.
  // What the filters narrow, named once: the query key and the request are the
  // same two values, so a cache entry can never stand for a different sweep
  // than the one it holds.
  const scopedDomains = domain === EVERY_DOMAIN ? [] : [domain];
  // Whether either filter is set, which decides what the page claims was swept.
  const scoped = scopedDomains.length > 0 || families.length > 0;
  const sweep = useQuery({
    queryKey: evolveKey(scopedDomains, showAcknowledged, families),
    queryFn: () =>
      fetchEvolveQueue({
        domains: scopedDomains,
        families,
        includeAcknowledged: showAcknowledged,
      }),
    staleTime: EVOLVE_STALE_MS,
    refetchOnWindowFocus: false,
    // Asking for the silenced rows is a new question with its own cache entry,
    // so the answer to the old one is held while the new one is on its way:
    // otherwise pressing the toggle replaces the whole queue with a skeleton,
    // including the toggle that was just pressed.
    placeholderData: (previous) => previous,
  });

  /** What a write does afterwards: ask the queue again, both ways of asking. */
  const resweep = async () => {
    await refreshAfterWrite(queryClient, { queryKey: EVOLVE_KEY_ROOT });
  };

  // The answer on screen is the previous scope's while a new one is on its
  // way: `placeholderData` holds it across the key change, which keeps the
  // controls under the reader's hand and would otherwise leave the rows
  // reading as the answer to a filter that has not been asked yet.
  const stale = sweep.isPlaceholderData && sweep.isFetching;

  const noDomain = domain === EVERY_DOMAIN && isMissing(sweep.error);
  // With no domain left, the findings of an earlier sweep are not this
  // account's to see any more.
  const queue = noDomain ? undefined : sweep.data;
  // Every row that came back, drawn as it came: the sweep was already scoped,
  // so there is nothing left here to filter and nothing a filter here could
  // reach.
  const findings = queue?.queue ?? [];
  const groups = groupByFamily(findings);
  // Every registered domain, in the order the listing gives them, which is
  // alphabetical.
  const domains = (listing.data?.domains ?? []).map((entry) => entry.name);
  // Keyed by rule and carried whole: a row wants the paragraph and the words
  // that head it, and splitting them into two lookups here would only put them
  // back together one component down.
  const actions = new Map(
    (queue?.actions ?? []).map((action) => [action.rule, action]),
  );
  const guidance = queue?.guidance ?? null;

  return (
    <div className="flex flex-col gap-6">
      <header className="flex flex-wrap items-start justify-between gap-3">
        <div className="flex flex-col gap-1">
          <h1 className="text-display">Maintenance</h1>
          <p className="text-sm text-slate-500 dark:text-slate-400">
            {/*
              What was actually swept, since the filters below narrow the
              request rather than the page: "every registered domain" is a
              claim, and it stops being true the moment one of them is set.
            */}
            What the knowledge needs next:{" "}
            {scoped
              ? "a sweep of what the filter names"
              : "a sweep of every registered domain"}
            , ranked. Reading it changes nothing: a finding names what to go and
            read, and the work mostly happens there.
          </p>
        </div>
        {/*
          Enabled while the sweep it started is running, deliberately. A
          control that disables under the keyboard drops the focus on the
          document, and this is the only button in the header: somebody who
          pressed it would have to find their way back into the page to press
          it again. So the busy state is said rather than drawn as an absence.
          A second press abandons the sweep in flight and asks again, which is
          what pressing Refresh means and is no worse than the first press was.
        */}
        <button
          type="button"
          className={BUTTON.secondary}
          aria-busy={sweep.isFetching}
          onClick={() => {
            void sweep.refetch();
          }}
        >
          Refresh
        </button>
      </header>

      {queue && (
        <div className="flex flex-wrap items-end justify-between gap-3">
          {/* The select is as wide as its longest option unless it may shrink. */}
          <span className="flex max-w-full min-w-0 items-center gap-2">
            <label
              htmlFor="maintenance-domain"
              className="text-xs text-slate-500 dark:text-slate-400"
            >
              Domain
            </label>
            <select
              id="maintenance-domain"
              value={domain}
              onChange={(event) => {
                setDomain(event.target.value);
              }}
              className={`min-w-0 flex-1 ${FIELD}`}
            >
              <option value={EVERY_DOMAIN}>Every domain</option>
              {domains.map((name) => (
                <option key={name} value={name}>
                  {name}
                </option>
              ))}
            </select>
          </span>
          <FamilyFilter
            selected={families}
            onToggle={(family) => {
              setFamilies((was) =>
                was.includes(family)
                  ? was.filter((entry) => entry !== family)
                  : [...was, family],
              );
            }}
          />
          <Tally queue={queue} busy={stale} />
        </div>
      )}

      {listing.error && (
        <ProblemNotice
          error={listing.error}
          message="The domains could not be read."
          alert={!sidebarAnnounces}
        />
      )}

      {queue && (
        <LastRuns
          domains={domain === EVERY_DOMAIN ? domains : [domain]}
          findings={findings}
          partial={findings.length < queue.total}
        />
      )}

      {/*
        The Reflection pages a reflect run left behind, every one of them:
        the admin banner names the first few and points here. Its own read,
        so the sweep's filters do not narrow it.
      */}
      <MissedPagesList />

      {guidance !== null && (
        <p className="text-caption wrap-anywhere text-slate-500 dark:text-slate-400">
          {/*
            The engine's own sentence, said once above the queue rather than
            per row: the class chip on a finding is shorthand for it, and a
            legend printed on every row would be the loudest thing on a page
            of a hundred.
          */}
          {guidance}
        </p>
      )}

      {sweep.isPending && (
        <Loading label="Sweeping the domains" subject="the domains" />
      )}

      {/*
        Asked about every domain, a 404 says this account sees none. With a
        domain in the filter it is about that domain, and stays an error.
      */}
      {noDomain && (
        <p className="text-sm text-slate-500 dark:text-slate-400">
          You have no domain here, so there is nothing to look after.
        </p>
      )}
      {sweep.error && !noDomain && (
        <ProblemNotice
          error={sweep.error}
          className="rounded bg-red-50 px-3 py-2 text-sm text-red-800 dark:bg-red-950 dark:text-red-200"
        />
      )}

      {/*
        Marked busy, and dimmed to say so without words, while a sweep started
        by a filter is still running. `placeholderData` holds the previous
        answer across a key change, which is right for the acknowledged toggle
        - the same question, one subset wider - and wrong for a scope change,
        where what is drawn is a different question's answer under a filter
        that already reads as chosen. Left drawn rather than replaced by a
        skeleton, because this is the heaviest read the API has and a reader
        watching rows they can still see is better served than one watching an
        empty page.
      */}
      <div
        aria-busy={stale}
        className={`flex flex-col gap-6 ${stale ? "opacity-50" : ""}`}
      >
        {queue && !sweep.error && findings.length === 0 && (
          <Nothing
            scanned={queue.engramsScanned}
            scoped={domain}
            families={families}
          />
        )}

        {groups.map((group) => (
          <FamilySection
            key={group.key}
            group={group}
            actions={actions}
            canWriteIn={canWriteIn}
            onChanged={resweep}
          />
        ))}
      </div>

      {queue && queue.acknowledged.total > 0 && (
        <Acknowledged
          total={queue.acknowledged.total}
          showing={showAcknowledged}
          onToggle={() => {
            setShowAcknowledged((was) => !was);
          }}
        />
      )}

      {queue && queue.truncations.length > 0 && (
        <p className="text-caption wrap-anywhere text-slate-500 dark:text-slate-400">
          {/*
            Quiet, and never left out: a cap that fired is the difference
            between a short queue and a finished one.
          */}
          Some domains were capped, so this is not the whole of what is waiting:{" "}
          {queue.truncations.join("; ")}.
        </p>
      )}
    </div>
  );
}

/**
 * When the maintenance loop last ran on each domain, and the judgment
 * findings it leaves for a person. A domain it never ran on, or one this
 * caller gets no answer for, is left out, and so is the whole list when no
 * domain has a run. Counts only: the server never sends the items a run left.
 */
function LastRuns({
  domains,
  findings,
  partial,
}: {
  domains: string[];
  findings: EvolveFinding[];
  /** Whether the page holds only part of the queue, as the tally says. */
  partial: boolean;
}) {
  const answers = useQueries({
    // The last run only: what waits for judgment is counted from the queue
    // this page already loaded, so no request sweeps a domain again.
    queries: domains.map((name) =>
      automationQuery(name, { loop: "evolve", counts: false }),
    ),
  });
  const rows = domains.flatMap((name, index) => {
    const run = answers[index]?.data?.evolve?.last_run ?? null;
    if (run === null) {
      return [];
    }
    const sentence = lastRunSentence(
      "maintained",
      run,
      relativeTime(run.ended_at, new Date()),
    );
    const judgment = findings.filter(
      (f) => f.domain === name && f.class === "judgment",
    ).length;
    // A partial page may hold only some of a domain's findings: its count is
    // a lower bound, and a zero says nothing.
    const waiting =
      judgment === 0
        ? ""
        : partial
          ? ` At least ${plural(judgment, "finding waits", "findings wait")} for a person.`
          : ` ${plural(judgment, "finding waits", "findings wait")} for a person.`;
    const usage = runUsageSentence(run);
    const used = usage === null ? "" : ` ${usage}`;
    return [{ name, text: `${sentence}${used}${waiting}` }];
  });
  if (rows.length === 0) {
    return null;
  }
  return (
    <ul
      aria-label="Last maintenance runs"
      className="text-caption flex flex-col gap-1 wrap-anywhere text-slate-500 dark:text-slate-400"
    >
      {rows.map((row) => (
        <li key={row.name}>
          <span className="font-mono">{row.name}</span>
          {`: ${row.text}`}
        </li>
      ))}
    </ul>
  );
}

/**
 * Which families the sweep asks about.
 *
 * A filter rather than a legend, and pressing one narrows the request: the
 * engine ranks the whole result and answers with a capped page of it, so a
 * family that ranks low is not merely further down the page, it can be off it
 * entirely. Nothing pressed is every family, which is what the engine reads an
 * empty filter as and what a reader arriving at the page expects to see.
 */
function FamilyFilter({
  selected,
  onToggle,
}: {
  selected: EvolveFamily[];
  onToggle: (family: EvolveFamily) => void;
}) {
  return (
    <span className="flex flex-wrap items-center gap-2">
      <span className="text-xs text-slate-500 dark:text-slate-400">
        Families
      </span>
      {EVOLVE_FAMILIES.map((family) => {
        const on = selected.includes(family);
        return (
          <button
            key={family}
            type="button"
            aria-pressed={on}
            className={on ? TOGGLE.on : TOGGLE.off}
            onClick={() => {
              onToggle(family);
            }}
          >
            {EVOLVE_FAMILY_TITLES[family]}
          </button>
        );
      })}
    </span>
  );
}

/**
 * What the sweep read and what it found, on one line.
 *
 * Everything here counts the same sweep, which is the scoped one: the filters
 * above are inputs to it rather than a view of it, so there is no second,
 * smaller number to reconcile against the engine's own. What can still differ
 * is the page - the engine ranks the whole result and answers with a capped
 * slice of it - so the counts are named as the whole queue exactly when the
 * page is not all of it, which is when the shape of everything waiting is most
 * worth saying.
 */
function Tally({ queue, busy }: { queue: EvolveQueue; busy: boolean }) {
  // What arrived, which is the page rather than the result.
  const fetched = queue.queue.length;
  const breakdown = queue.families
    .map((count) => `${familyTitle(count.family)} ${String(count.findings)}`)
    .join(", ");
  const partial = fetched < queue.total;
  const page = partial
    ? `${String(fetched)} of ${plural(queue.total, "finding", "findings")}`
    : plural(queue.total, "finding", "findings");
  return (
    <p
      aria-busy={busy}
      className={`text-caption text-slate-500 tabular-nums dark:text-slate-400 ${busy ? "opacity-50" : ""}`}
    >
      {plural(queue.engramsScanned, "engram", "engrams")} swept, {page}
      {breakdown === ""
        ? "."
        : partial
          ? `. Everything waiting: ${breakdown}.`
          : `. ${breakdown}.`}
    </p>
  );
}

/**
 * A queue with nothing in it.
 *
 * Two different nothings, and only one of them is about the knowledge base: a
 * clean sweep is good news, while a filter that matches nothing is a fact about
 * the filter. Neither is a failure, and neither wears one - and the second is
 * never told in the words of the first, because "found nothing that needs
 * attention" said under a filter is a claim about a base the sweep never read.
 */
function Nothing({
  scanned,
  scoped,
  families,
}: {
  scanned: number;
  scoped: string;
  families: EvolveFamily[];
}) {
  const narrowed = [
    scoped === EVERY_DOMAIN ? null : scoped,
    families.length === 0
      ? null
      : families
          .map((family) => EVOLVE_FAMILY_TITLES[family].toLowerCase())
          .join(" and "),
  ]
    .filter((part): part is string => part !== null)
    .join(", ");
  return (
    <p className="rounded border border-dashed border-slate-300 px-3 py-6 text-sm wrap-anywhere text-slate-600 dark:border-slate-700 dark:text-slate-300">
      {narrowed === ""
        ? `Nothing is waiting. The sweep read ${plural(scanned, "engram", "engrams")} and found nothing that needs attention.`
        : `Nothing is waiting in ${narrowed}. The rest of the sweep may still have something; widen the filter to see it.`}
    </p>
  );
}

/**
 * What acknowledgments are holding out of the queue, and the way to look at it.
 *
 * Under the rows rather than over them, beside the note about any cap that
 * fired: both answer the same question - is this the whole of what is waiting -
 * and neither is what somebody opening the page came to read first. It is drawn
 * only above zero, because "0 acknowledged findings are staying quiet" is a
 * sentence about nothing.
 */
function Acknowledged({
  total,
  showing,
  onToggle,
}: {
  total: number;
  showing: boolean;
  onToggle: () => void;
}) {
  const counted = plural(
    total,
    "acknowledged finding is",
    "acknowledged findings are",
  );
  return (
    <p className="text-caption flex flex-wrap items-center gap-2 text-slate-500 dark:text-slate-400">
      <span>
        {showing
          ? `${counted} shown above, muted.`
          : `${counted} staying quiet.`}
      </span>
      <button
        type="button"
        aria-pressed={showing}
        className={showing ? TOGGLE.on : TOGGLE.off}
        onClick={onToggle}
      >
        {showing ? "Hide them" : "Show them"}
      </button>
    </p>
  );
}

/** One family, its findings under it. */
function FamilySection({
  group,
  actions,
  canWriteIn,
  onChanged,
}: {
  group: FindingGroup;
  actions: Map<string, EvolveAction>;
  canWriteIn: (domain: string) => boolean;
  onChanged: () => Promise<void>;
}) {
  const headingId = `maintenance-${group.key}`;
  return (
    <section aria-labelledby={headingId} className="flex flex-col gap-2">
      <div className="flex flex-col gap-0.5">
        <h2 id={headingId} className="text-section">
          {group.title}{" "}
          <span className="text-caption font-normal text-slate-500 tabular-nums dark:text-slate-400">
            {plural(group.findings.length, "finding", "findings")}
          </span>
        </h2>
        <p className="text-caption text-slate-500 dark:text-slate-400">
          {group.blurb}
        </p>
      </div>
      <ul className="flex flex-col gap-2">
        {group.findings.map((finding) => {
          const action = actions.get(finding.rule) ?? null;
          return (
            <FindingRow
              key={`${finding.domain}/${finding.permalink}/${finding.rule}/${String(finding.n)}`}
              finding={finding}
              instruction={action?.instruction ?? null}
              summary={action?.summary ?? null}
              canWrite={canWriteIn(finding.domain)}
              onChanged={onChanged}
            />
          );
        })}
      </ul>
    </section>
  );
}

/** Which question a row currently has open, if any. */
type Asking = "ack" | "delete";

/**
 * One finding: what fired, where, what was read to find it, on request the
 * catalog's own instruction for the rule, and the one or two things that can
 * be settled about it from here.
 *
 * The instruction is folded away rather than printed on every row, because it
 * is a paragraph written for whoever is about to do the work and the row above
 * it is what somebody scanning the queue reads. Each row holds its own open
 * state: the instruction belongs to the rule, but the act of asking for it
 * belongs to the finding in front of the reader.
 *
 * The subject is a link only when there is an engram behind it. An orphaned
 * attachment and a domain's drifted vocabulary have none, so their subject is
 * plain text - and for the same reason they are offered no acknowledgment: an
 * acknowledgment is an entry in an engram's frontmatter, and there is no
 * engram to put one in.
 *
 * The one destructive action lives here rather than on the attachment panel of
 * some engram, because no engram references this file - that is what the
 * finding says. It asks first, by name: the bytes do not come back.
 */
function FindingRow({
  finding,
  instruction,
  summary,
  canWrite,
  onChanged,
}: {
  finding: EvolveFinding;
  instruction: string | null;
  /** The catalog's four-word name for the rule, heading the instruction. */
  summary: string | null;
  canWrite: boolean;
  onChanged: () => Promise<void>;
}) {
  const [open, setOpen] = useState(false);
  const [asking, setAsking] = useState<Asking | null>(null);
  const [note, setNote] = useState("");
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState<Error | string | null>(null);
  const noteId = useId();
  const panelId = useId();

  const anchored = finding.permalink !== "";
  // The path the sweep named, not the words the row is drawn with: what gets
  // deleted and what gets shown are read from different fields on purpose, so
  // a future prettier title cannot aim the delete somewhere else.
  const attachmentPath = finding.attachmentPath;
  // Re-acknowledging is the same write, given for what the row fires on now:
  // the entry it replaces is the one that stopped matching.
  const ackLabel = finding.ackStale ? "Re-acknowledge" : "Acknowledge";

  /** Run one write, then ask the queue what it looks like now. */
  const run = (work: () => Promise<void>) => {
    void (async () => {
      setBusy(true);
      setFailure(null);
      try {
        await work();
        setAsking(null);
        await onChanged();
      } catch (cause) {
        setFailure(cause instanceof Error ? cause : String(cause));
      } finally {
        setBusy(false);
      }
    })();
  };

  return (
    <li
      // Every word of the row is somebody's or the sweep's, so all of it breaks.
      className={`rounded border border-slate-200 px-3 py-2 wrap-anywhere dark:border-slate-800 ${
        // Quieter, never hidden: a silenced finding is still a finding, and it
        // is only on the page at all because somebody asked to see it. The
        // ground says so beside the chip, and the text stays readable. The grey
        // chips have the ground's own color in light, so here they are raised, and
        // so is a quiet button under the pointer.
        finding.acknowledged
          ? "bg-sunken [&_.bg-slate-100]:bg-seg-on [&_[class*='hover:bg-slate-100']:hover]:bg-seg-on"
          : ""
      }`}
    >
      <div className="flex flex-wrap items-baseline gap-2">
        <Chip variant={priorityVariant(finding.priority)}>
          <span className="sr-only">{"Priority "}</span>
          <span className="tabular-nums">{finding.priority}</span>
        </Chip>
        {/*
          Every chip says what it is a value of. Color and position are what
          tell a reader looking at the row that `V005` is a rule and
          `judgment` a class; heard one after another they are three words in
          a line, and `judgment` on its own is not even a noun phrase.
        */}
        <Chip mono>
          <span className="sr-only">{"Rule "}</span>
          {finding.rule}
        </Chip>
        {/*
          Judgment is drawn in the accent so it stands out of a scan: it is the
          class that needs a person, and mechanical work is the quiet default.
        */}
        <Chip variant={finding.class === "judgment" ? "accent" : "neutral"}>
          <span className="sr-only">{"Finding class "}</span>
          {finding.class}
        </Chip>
        {finding.probability !== null && (
          <Chip>
            <span className="sr-only">{"Probability "}</span>
            <span className="tabular-nums">
              {finding.probability.toFixed(2)}
            </span>
          </Chip>
        )}
        {finding.acknowledged && <Chip>acknowledged</Chip>}
        {anchored ? (
          <Link
            to={engramRoute(finding.domain, finding.permalink)}
            className={`text-sm ${CHROME_LINK}`}
          >
            {finding.title}
          </Link>
        ) : (
          <span className="text-sm font-medium">{finding.title}</span>
        )}
        <span className="text-caption text-slate-600 dark:text-slate-400">
          {finding.domain}
          {finding.line !== null && ` line ${String(finding.line)}`}
        </span>
      </div>
      <p className="mt-1 text-sm">{finding.finding}</p>
      {finding.counterpart !== null && (
        <div className="mt-1">
          <ul aria-label="The two lines" className="space-y-0.5 text-sm">
            {/*
              The row's own engram is plain text here: the row header above
              already links it, and a second link of the same name in one row
              is noise for a screen reader. The counterpart is the link.
            */}
            <li>
              {finding.title}
              {finding.line !== null && ` line ${String(finding.line)}`}
              {finding.lineText !== null && `: "${finding.lineText}"`}
            </li>
            <li>
              <Link
                to={engramRoute(finding.domain, finding.counterpart.permalink)}
                className={CHROME_LINK}
              >
                {finding.counterpart.title}
              </Link>
              {finding.counterpart.line !== null &&
                ` line ${String(finding.counterpart.line)}`}
              {finding.counterpart.lineText !== null &&
                `: "${finding.counterpart.lineText}"`}
            </li>
          </ul>
          <p className="text-caption mt-0.5 text-slate-600 dark:text-slate-400">
            {/*
              "Read as", never "contradicts": every visible V302 sentence says
              "possible" or "read as" rather than stating the two engrams
              contradict.
            */}
            {"Read as contradicting"}
            {finding.similarity !== null &&
              `, line similarity ${finding.similarity.toFixed(2)}`}
            {finding.moreLinePairs > 0 &&
              `, and ${String(finding.moreLinePairs)} more line ${
                finding.moreLinePairs === 1 ? "pair" : "pairs"
              }`}
            {". A model's reading, never a verdict."}
          </p>
        </div>
      )}
      <p className="text-caption mt-0.5 font-mono text-slate-600 dark:text-slate-400">
        {finding.evidence}
      </p>
      {finding.acknowledged && (
        <p className="text-caption mt-1 text-slate-600 dark:text-slate-400">
          {finding.ackNote === null
            ? "Ruled intentional, with no note given."
            : `Ruled intentional: ${finding.ackNote}`}
        </p>
      )}
      {finding.ackStale && (
        <p className="text-caption mt-1 text-amber-700 dark:text-amber-300">
          Acknowledged earlier, but the evidence changed.
          {finding.ackNote !== null && ` The note said: ${finding.ackNote}`}
        </p>
      )}
      <div className="mt-1 flex flex-wrap items-center gap-2">
        {instruction !== null && (
          <button
            type="button"
            aria-expanded={open}
            aria-controls={panelId}
            // Named by the finding it belongs to rather than by its own words.
            // A queue is a hundred rows drawn from this one component, and a
            // list of controls all called "How to work this" is a list nobody
            // can choose from - the rule and its subject are what tell them
            // apart, and they are already on the row.
            aria-label={`How to work this: ${finding.rule} on ${finding.title}`}
            className={`${BUTTON.ghost} -ml-2`}
            onClick={() => {
              setOpen((was) => !was);
            }}
          >
            How to work this
          </button>
        )}
        {canWrite && anchored && asking === null && !finding.acknowledged && (
          <button
            type="button"
            className={BUTTON.ghost}
            onClick={() => {
              setFailure(null);
              // The note it was acknowledged with is the one to keep or to
              // correct, so a re-acknowledgment starts from it.
              setNote(finding.ackNote ?? "");
              setAsking("ack");
            }}
          >
            {ackLabel}
          </button>
        )}
        {canWrite && anchored && finding.acknowledged && (
          <button
            type="button"
            className={BUTTON.ghost}
            disabled={busy}
            onClick={() => {
              run(() =>
                unacknowledgeFinding(
                  finding.domain,
                  finding.permalink,
                  finding.rule,
                  // The entry this row was silenced by, so a twin pair is
                  // taken back on its own and the engram's other pairs stay
                  // acknowledged.
                  finding.ackScope,
                ),
              );
            }}
          >
            Unacknowledge
          </button>
        )}
        {canWrite && attachmentPath !== null && asking === null && (
          <button
            type="button"
            className={BUTTON.ghost}
            onClick={() => {
              setFailure(null);
              setAsking("delete");
            }}
          >
            Delete attachment
          </button>
        )}
      </div>
      {instruction !== null && (
        /*
          Drawn whenever the button above names it, folded away with `hidden`
          rather than taken out of the document. A control's `aria-controls`
          has to point at something that is there: an id that only exists once
          the panel is open is a dangling reference for exactly as long as the
          panel is closed, which is the state a reader meets it in.
        */
        <div
          id={panelId}
          hidden={!open}
          className="mt-1 rounded bg-slate-50 px-3 py-2 text-sm text-slate-700 dark:bg-slate-900 dark:text-slate-300"
        >
          {/* The catalog's own name for the rule, above its paragraph: the
              row says what fired here, and this says what the rule is, so
              whoever opened a panel three screens down still knows which
              instruction they are reading. A sweep that sent no summary gets
              no heading rather than a blank one. */}
          {summary !== null && (
            <strong className="mb-0.5 block font-medium">{summary}</strong>
          )}
          <p>{instruction}</p>
        </div>
      )}
      {asking === "ack" && (
        <div className="mt-2 flex flex-wrap items-end gap-2">
          <span className="flex min-w-0 flex-col gap-1">
            <label
              htmlFor={noteId}
              className="text-caption text-slate-600 dark:text-slate-400"
            >
              Why is this intentional? (optional)
            </label>
            <input
              id={noteId}
              type="text"
              className={FIELD}
              value={note}
              onChange={(event) => {
                setNote(event.target.value);
              }}
            />
          </span>
          <button
            type="button"
            className={BUTTON.secondary}
            disabled={busy}
            onClick={() => {
              run(() =>
                acknowledgeFinding(
                  finding.domain,
                  finding.permalink,
                  finding.rule,
                  note,
                  // The evidence this row fires on, so an engram raising two
                  // twin findings silences the one that was read rather than
                  // whichever the server would have picked.
                  finding.scope,
                ),
              );
            }}
          >
            {ackLabel}
          </button>
          <button
            type="button"
            className={BUTTON.ghost}
            disabled={busy}
            onClick={() => {
              setAsking(null);
            }}
          >
            Cancel
          </button>
        </div>
      )}
      {asking === "delete" && attachmentPath !== null && (
        <div className="mt-2 flex flex-col gap-2">
          <span className="text-caption text-slate-600 dark:text-slate-300">
            {`Delete ${attachmentPath}? Nothing references it, and the bytes do not come back.`}
          </span>
          <span className="flex flex-wrap gap-2">
            <button
              type="button"
              className={BUTTON.destructive}
              disabled={busy}
              onClick={() => {
                run(() => deleteAttachment(finding.domain, attachmentPath));
              }}
            >
              Delete
            </button>
            <button
              type="button"
              className={BUTTON.ghost}
              disabled={busy}
              onClick={() => {
                setAsking(null);
              }}
            >
              Cancel
            </button>
          </span>
        </div>
      )}
      {failure !== null && (
        <ProblemNotice
          error={failure}
          className="text-caption mt-1 text-red-700 dark:text-red-300"
        />
      )}
    </li>
  );
}

/**
 * The findings under their headings, families first in the catalog's own order
 * and anything from a newer catalog last. A family with nothing in it is left
 * out rather than drawn empty.
 */
function groupByFamily(findings: EvolveFinding[]): FindingGroup[] {
  const groups: FindingGroup[] = EVOLVE_FAMILIES.map((family) => ({
    key: family,
    title: EVOLVE_FAMILY_TITLES[family],
    blurb: EVOLVE_FAMILY_BLURBS[family],
    findings: findings.filter(
      (finding) => evolveFamily(finding.rule) === family,
    ),
  }));
  groups.push({
    key: "other",
    title: "Other",
    blurb: "Rules this app does not have a family for yet.",
    findings: findings.filter((finding) => evolveFamily(finding.rule) === null),
  });
  return groups.filter((group) => group.findings.length > 0);
}

/** A family's heading, for a name that may come from a newer catalog. */
function familyTitle(family: string): string {
  return family in EVOLVE_FAMILY_TITLES
    ? EVOLVE_FAMILY_TITLES[family as keyof typeof EVOLVE_FAMILY_TITLES]
    : family;
}

/**
 * How loud a priority is drawn.
 *
 * Two faces rather than a scale of five: the number itself is the ranking, and
 * a chip that graded it into bands would be inventing a verdict the engine did
 * not make. The one thing the color says is "this is near the top of what is
 * waiting", at the threshold the catalog's own high base priorities sit above.
 */
function priorityVariant(priority: number): ChipVariant {
  return priority >= 70 ? "caution" : "neutral";
}
