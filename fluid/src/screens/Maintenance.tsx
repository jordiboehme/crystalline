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
 * sweep, it is said above the queue whether or not anybody asks, and the toggle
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
 * would answer a different question. Inside a family the rows stand under the
 * rule that fired, five of each until somebody asks for the rest: most of a
 * long queue is one rule said many times. The family of a row is read off its rule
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
 * the page exactly once. It is folded behind a button, so the first finding is
 * in view on a phone.
 *
 * Somebody who settles findings works down a group with the keyboard, so a
 * settled row goes at once and the focus moves on to the next one
 * (`settle` below). The sweep that follows is slow, and it ranks the rest
 * anew, so a row is known by what it is about and never by its rank.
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

import { isMissing } from "../api/client";
import { usePageTitle } from "../usePageTitle";
import { useQueries, useQuery, useQueryClient } from "@tanstack/react-query";
import { useCallback, useEffect, useId, useRef, useState } from "react";
import type { KeyboardEvent, ReactNode, RefObject } from "react";
import { flushSync } from "react-dom";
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
import { mayWriteIn } from "../domainWritable";
import { Loading } from "../components/Loading";
import {
  BUTTON,
  CHROME_LINK,
  Chip,
  FIELD,
  FOCUS_RING,
  TOGGLE,
  waiting,
} from "../components/primitives";
import type { ChipVariant } from "../components/primitives";
import { focusPageHeading } from "../focusHeading";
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
  rules: RuleFindings[];
}

/** The findings of one rule, in the order the queue ranks them. */
interface RuleFindings {
  rule: string;
  rows: Row[];
}

/** One finding with a name that stays the same when the queue is read again. */
interface Row {
  key: string;
  finding: EvolveFinding;
}

/** How many findings of a rule are drawn before somebody asks for the rest. */
const SHOWN_PER_RULE = 5;

/** What was done about a finding. */
type Settled = "acknowledged" | "taken back" | "deleted";

/** A write about a finding, and when it landed. */
interface Settlement {
  what: Settled;
  at: number;
  /** The note it was acknowledged with. */
  note: string;
}

/**
 * Where the focus goes once a finding is settled: the first of `to` that is
 * on the page. `read` is the read of the queue it was settled in.
 */
interface Trail {
  to: string[];
  read: number;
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
    queryFn: async () => {
      // Before the request: a write that lands while it runs is not in it.
      const askedAt = Date.now();
      const queue = await fetchEvolveQueue({
        domains: scopedDomains,
        families,
        includeAcknowledged: showAcknowledged,
      });
      return { queue, askedAt };
    },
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
  const queue = noDomain ? undefined : sweep.data?.queue;
  // Every row that came back, drawn as it came: the sweep was already scoped,
  // so there is nothing left here to filter and nothing a filter here could
  // reach.
  const findings = queue?.queue ?? [];
  // What was settled shows at once, and not only when the sweep after it
  // lands. The time decides, because another filter can bring back an answer
  // from before the write, and a read that began before it can land after it:
  // only a read that was asked for later says itself what is waiting. Rows
  // that stand in for a filter on its way have the time 0.
  const [settled, setSettled] = useState<ReadonlyMap<string, Settlement>>(
    new Map(),
  );
  const read = sweep.isPlaceholderData ? 0 : (sweep.data?.askedAt ?? 0);
  const { rows, gone, silenced } = afterWrites(
    rowsOf(findings),
    settled,
    read,
    showAcknowledged,
  );
  const groups = groupByFamily(rows);
  // The tally and the last runs count the same list.
  const counted = queue && without(queue, gone);
  // The rules somebody opened, by id: kept here, so they stay open when the
  // list is read again.
  const [opened, setOpened] = useState<ReadonlySet<string>>(new Set());
  const openRule = (rule: string, open: boolean) => {
    setOpened((was) => {
      const next = new Set(was);
      if (open) next.add(rule);
      else next.delete(rule);
      return next;
    });
  };

  const list = useRef<HTMLDivElement>(null);
  const [trail, setTrail] = useState<Trail | null>(null);
  useTrail(trail, read, list);
  // What is on the page when a write lands, which can be a later read than
  // the one its button was pressed in.
  const latest = useRef({ groups, read, showAcknowledged });
  useEffect(() => {
    latest.current = { groups, read, showAcknowledged };
  });

  /** A write about a finding landed: take it off the list, and move on. */
  const settle = (key: string, what: Settled, note: string) => {
    const now = latest.current;
    const leaves =
      what === "deleted" || (what === "acknowledged" && !now.showAcknowledged);
    const at = Date.now();
    setSettled((was) => new Map(was).set(key, { what, at, note }));
    // An earlier read can land between the write and its answer, and take the
    // row away first. Then its place is the one it had when it was pressed.
    const found = placeOf(now.groups, key) ?? placeOf(groups, key);
    if (found === null) {
      return;
    }
    const { family, group } = found;
    const place = group.rows.findIndex((row) => row.key === key);
    const after = group.rows
      .slice(place + 1)
      .filter((row) => !row.finding.acknowledged);
    // While acknowledged findings are shown the row keeps its place, so the
    // next one can be folded away.
    const next = after[0];
    if (
      what === "acknowledged" &&
      !leaves &&
      next !== undefined &&
      group.rows.indexOf(next) >= SHOWN_PER_RULE
    ) {
      openRule(group.rule, true);
    }
    setTrail({
      to: [
        // A finding that was taken back is waiting again, on its own row.
        ...(what === "taken back" ? [key] : after.map((row) => row.key)),
        ruleHeadingId(group.rule),
        familyHeadingId(family.key),
      ],
      read: now.read,
    });
  };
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
  const partial = queue !== undefined && findings.length < queue.total;
  const acknowledged = (queue?.acknowledged.total ?? 0) + silenced;
  // What can still narrow a queue that did not fit the page.
  const narrower = [
    ...(domain === EVERY_DOMAIN && domains.length > 1 ? ["a domain"] : []),
    ...(families.length === 0 ? ["a family"] : []),
    ...(families.length > 1 ? ["one family"] : []),
  ].join(" or ");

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

      {counted && (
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
          <Tally queue={counted} busy={stale} />
        </div>
      )}

      {listing.error && (
        <ProblemNotice
          error={listing.error}
          message="The domains could not be read."
          alert={!sidebarAnnounces}
        />
      )}

      {counted && (
        <LastRuns
          domains={domain === EVERY_DOMAIN ? domains : [domain]}
          findings={counted.queue}
          partial={partial}
        />
      )}

      {/*
        The Reflection pages a reflect run left behind, every one of them:
        the admin banner names the first few and points here. Its own read,
        so the sweep's filters do not narrow it.
      */}
      <MissedPagesList />

      {queue && (guidance !== null || acknowledged > 0) && (
        <div className="flex flex-col gap-2">
          {guidance !== null && (
            <Disclosure label="How to work this: the whole queue">
              {/*
            The engine's own sentence, said once above the queue rather than
            per row: the class chip on a finding is shorthand for it, and a
            legend printed on every row would be the loudest thing on a page
            of a hundred.
          */}
              <p className="max-w-prose wrap-anywhere">{guidance}</p>
            </Disclosure>
          )}

          {acknowledged > 0 && (
            <Acknowledged
              total={acknowledged}
              showing={showAcknowledged}
              onToggle={() => {
                setShowAcknowledged((was) => !was);
              }}
            />
          )}
        </div>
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
        ref={list}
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

        {findings.length > 0 && rows.length === 0 && (
          <p className="text-sm text-slate-500 dark:text-slate-400">
            Every finding shown here is settled.{" "}
            {sweep.isFetching
              ? "The queue is being read again."
              : "Refresh reads the queue again."}
          </p>
        )}

        {partial && rows.length > 0 && (
          <p className="text-caption text-slate-500 dark:text-slate-400">
            {`The first ${plural(rows.length, "finding is", "findings are")} shown, and a group counts only these. `}
            {narrower === ""
              ? "The rest follows as these are settled."
              : `Choose ${narrower} to see what comes after them.`}
          </p>
        )}

        {groups.map((group) => (
          <FamilySection
            key={group.key}
            group={group}
            actions={actions}
            opened={opened}
            onOpen={openRule}
            canWriteIn={canWriteIn}
            onSettled={settle}
            onChanged={resweep}
          />
        ))}
      </div>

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
 * Moves the focus on once a finding is settled.
 *
 * The row, or its form, goes with what was pressed in it, and the focus would
 * fall to the page. It happens once when the write lands and once more when
 * the queue is read again, because that read can take the next finding away
 * as well. Somebody who went on to another control keeps the focus.
 */
function useTrail(
  trail: Trail | null,
  read: number,
  list: RefObject<HTMLElement | null>,
) {
  const finished = useRef<Trail | null>(null);
  useEffect(() => {
    if (trail === null || finished.current === trail) {
      return;
    }
    if (read !== trail.read) {
      finished.current = trail;
    }
    // The body, or a region around the list: Safari puts the focus there.
    const active = document.activeElement;
    if (active !== null && !active.contains(list.current)) {
      return;
    }
    const places = [
      ...(list.current?.querySelectorAll<HTMLElement>("[data-place]") ?? []),
    ];
    for (const name of trail.to) {
      const place = places.find((each) => each.dataset.place === name);
      if (place) {
        place.focus();
        return;
      }
    }
    focusPageHeading();
  }, [trail, read, list]);
}

/** A button and the panel it folds away. */
function Disclosure({
  label,
  children,
}: {
  label: string;
  children: ReactNode;
}) {
  const [open, setOpen] = useState(false);
  const id = useId();
  return (
    <div className="flex flex-col items-start gap-1">
      <button
        type="button"
        aria-expanded={open}
        aria-controls={id}
        className={`${BUTTON.secondary} text-left`}
        onClick={() => {
          setOpen((was) => !was);
        }}
      >
        {label}
      </button>
      <div
        id={id}
        hidden={!open}
        className="rounded bg-slate-50 px-3 py-2 text-sm text-slate-700 dark:bg-slate-900 dark:text-slate-300"
      >
        {children}
      </div>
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
      className="text-caption flex flex-col gap-2 wrap-anywhere text-slate-500 dark:text-slate-400"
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
 * Over the rows, beside the filters: it changes what stands under it, and a
 * switch below a long queue would change rows nobody can see from there. It is
 * drawn only above zero, because "0 acknowledged findings are staying quiet" is
 * a sentence about nothing.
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
          ? `${counted} in the list, muted.`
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

/** The names the headings carry, for the focus and for `aria-labelledby`. */
function familyHeadingId(family: string): string {
  return `maintenance-${family}`;
}

function ruleHeadingId(rule: string): string {
  return `maintenance-rule-${rule}`;
}

/** What a group and a family share, passed on as it came. */
interface QueueProps {
  actions: Map<string, EvolveAction>;
  onOpen: (rule: string, open: boolean) => void;
  canWriteIn: (domain: string) => boolean;
  onSettled: (key: string, what: Settled, note: string) => void;
  onChanged: () => Promise<void>;
}

/** One family, its findings under it by rule. */
function FamilySection({
  group,
  opened,
  ...queue
}: QueueProps & { group: FindingGroup; opened: ReadonlySet<string> }) {
  const headingId = familyHeadingId(group.key);
  const count = group.rules.reduce((sum, { rows }) => sum + rows.length, 0);
  return (
    <section aria-labelledby={headingId} className="flex flex-col gap-3">
      <div className="flex flex-col gap-0.5">
        <h2
          id={headingId}
          data-place={headingId}
          tabIndex={-1}
          className="scroll-mt-20 text-section focus:outline-none"
        >
          {group.title}{" "}
          <span className="text-caption font-normal text-slate-500 tabular-nums dark:text-slate-400">
            {plural(count, "finding", "findings")}
          </span>
        </h2>
        <p className="text-caption text-slate-500 dark:text-slate-400">
          {group.blurb}
        </p>
      </div>
      {group.rules.map(({ rule, rows }) => (
        <RuleGroup
          key={rule}
          rule={rule}
          rows={rows}
          open={opened.has(rule)}
          {...queue}
        />
      ))}
    </section>
  );
}

/**
 * The findings of one rule: the first ones, and the rest on request.
 *
 * Opening it puts the focus on the first finding that was folded.
 *
 * A finding somebody asked a question about stays drawn, wherever a read or a
 * fold puts it: a note half written is in it. It goes back under the fold when
 * the group is folded after the question is closed, so the focus never goes
 * with it.
 */
function RuleGroup({
  rule,
  rows,
  open,
  actions,
  onOpen,
  canWriteIn,
  onSettled,
  onChanged,
}: QueueProps & { rule: string; rows: Row[]; open: boolean }) {
  const list = useRef<HTMLUListElement>(null);
  const listId = useId();
  const headingId = ruleHeadingId(rule);
  const action = actions.get(rule) ?? null;
  const summary = action?.summary ?? null;
  const name = summary === null ? rule : `${rule} ${summary}`;
  const acknowledged = rows.filter((row) => row.finding.acknowledged).length;
  const reasonId = useId();
  const [asking, setAsking] = useState<ReadonlySet<string>>(new Set());
  const [kept, setKept] = useState<ReadonlySet<string>>(new Set());
  const onAsking = useCallback((key: string, on: boolean) => {
    setAsking((was) => {
      const now = new Set(was);
      if (on) now.add(key);
      else now.delete(key);
      return now;
    });
    if (on) setKept((was) => new Set(was).add(key));
  }, []);
  const isShown = (row: Row, index: number) =>
    open || index < SHOWN_PER_RULE || kept.has(row.key);
  // Also when the rows that are kept leave none to open.
  const unfolded = rows.every(isShown);
  // Folding would hide nothing: a question is open on every finding below.
  const held =
    unfolded &&
    rows.every((row, index) => index < SHOWN_PER_RULE || asking.has(row.key));
  const face = unfolded
    ? `Show the first ${String(SHOWN_PER_RULE)}`
    : `Show all ${String(rows.length)}`;
  return (
    <div className="flex flex-col items-start gap-2">
      <h3
        id={headingId}
        data-place={headingId}
        tabIndex={-1}
        className="scroll-mt-20 text-sm font-medium wrap-anywhere focus:outline-none"
      >
        <span className="font-mono">{rule}</span>{" "}
        {summary !== null && <>{summary} </>}
        <span className="text-caption font-normal text-slate-500 tabular-nums dark:text-slate-400">
          {plural(rows.length, "finding", "findings")}
          {acknowledged > 0 && `, ${String(acknowledged)} acknowledged`}
        </span>
      </h3>
      <ul
        ref={list}
        id={listId}
        aria-labelledby={headingId}
        className="flex w-full flex-col gap-2"
      >
        {rows.filter(isShown).map((row) => (
          <FindingRow
            key={row.key}
            place={row.key}
            finding={row.finding}
            instruction={action?.instruction ?? null}
            summary={summary}
            canWrite={canWriteIn(row.finding.domain)}
            onAsking={onAsking}
            onSettled={(what, note) => {
              onSettled(row.key, what, note);
            }}
            onChanged={onChanged}
          />
        ))}
      </ul>
      {rows.length > SHOWN_PER_RULE && (
        <button
          type="button"
          aria-expanded={unfolded}
          aria-controls={listId}
          aria-label={`${face}: ${name}`}
          aria-disabled={held}
          aria-describedby={held ? reasonId : undefined}
          className={BUTTON.secondary}
          onClick={(event) => {
            if (held) return;
            const button = event.currentTarget;
            const folded = rows.findIndex((row, index) => !isShown(row, index));
            flushSync(() => {
              if (unfolded) setKept(asking);
              onOpen(rule, !unfolded);
            });
            if (unfolded) {
              button.scrollIntoView({ block: "nearest" });
              return;
            }
            const first = list.current?.children[folded];
            if (first instanceof HTMLElement) first.focus();
          }}
        >
          {face}
        </button>
      )}
      {held && rows.length > SHOWN_PER_RULE && (
        <span
          id={reasonId}
          className="text-caption text-slate-500 dark:text-slate-400"
        >
          Answer or cancel the open question first.
        </span>
      )}
    </div>
  );
}

/**
 * What the detector read, in three lines until somebody asks for all of it: a
 * near-duplicate can name dozens of files. Whether the rest is cut depends on
 * the width, so the paragraph is measured and not its words counted.
 */
function Evidence({ text, about }: { text: string; about: string }) {
  const paragraph = useRef<HTMLParagraphElement>(null);
  const id = useId();
  const [open, setOpen] = useState(false);
  const [long, setLong] = useState(false);
  useEffect(() => {
    const element = paragraph.current;
    // Open, nothing is cut, and the button that closes it has to stay.
    if (element === null || open) {
      return;
    }
    const measure = () => {
      setLong(element.scrollHeight > element.clientHeight + 1);
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(element);
    return () => {
      observer.disconnect();
    };
  }, [open, text]);
  const face = open ? "Show less" : "Show all";
  return (
    <>
      <p
        ref={paragraph}
        id={id}
        className={`text-caption mt-0.5 font-mono text-slate-600 dark:text-slate-400 ${open ? "" : "line-clamp-3"}`}
      >
        {text}
      </p>
      {long && (
        <button
          type="button"
          aria-expanded={open}
          aria-controls={id}
          aria-label={`${face} evidence: ${about}`}
          className={`${BUTTON.ghost} -ml-2`}
          onClick={() => {
            setOpen(!open);
          }}
        >
          {face}
        </button>
      )}
    </>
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
  place,
  finding,
  instruction,
  summary,
  canWrite,
  onAsking,
  onSettled,
  onChanged,
}: {
  /** The name the focus finds this row by. */
  place: string;
  finding: EvolveFinding;
  instruction: string | null;
  /** The catalog's four-word name for the rule, heading the instruction. */
  summary: string | null;
  canWrite: boolean;
  /** Told when the row opens a question, and when it is closed. */
  onAsking: (place: string, on: boolean) => void;
  /** Told as soon as a write landed, before the queue is read again. */
  onSettled: (what: Settled, note: string) => void;
  onChanged: () => Promise<void>;
}) {
  const [open, setOpen] = useState(false);
  const [asking, setAsking] = useState<Asking | null>(null);
  const asks = asking !== null;
  useEffect(() => {
    if (!asks) {
      return;
    }
    onAsking(place, true);
    return () => {
      onAsking(place, false);
    };
  }, [asks, place, onAsking]);
  const [note, setNote] = useState("");
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState<Error | string | null>(null);
  const noteId = useId();
  const panelId = useId();
  const ackButton = useRef<HTMLButtonElement>(null);
  const deleteButton = useRef<HTMLButtonElement>(null);

  const anchored = finding.permalink !== "";
  // The path the sweep named, not the words the row is drawn with: what gets
  // deleted and what gets shown are read from different fields on purpose, so
  // a future prettier title cannot aim the delete somewhere else.
  const attachmentPath = finding.attachmentPath;
  // Re-acknowledging is the same write, given for what the row fires on now:
  // the entry it replaces is the one that stopped matching.
  const ackLabel = finding.ackStale ? "Re-acknowledge" : "Acknowledge";

  // A queue is many rows drawn from this one component, and a list of
  // controls all called the same is a list nobody can choose from: the rule
  // and its subject tell them apart, and the other half where a rule is about
  // a pair.
  const other = otherHalf(finding);
  const about = `${finding.rule} on ${finding.title}${other === null ? "" : ` with ${other}`}`;

  /** Give the question up: the focus goes back to the button that asked it. */
  const giveUp = () => {
    if (busy) {
      return;
    }
    const asked = asking === "ack" ? ackButton : deleteButton;
    flushSync(() => {
      setAsking(null);
    });
    asked.current?.focus();
  };
  const onQuestionKey = (event: KeyboardEvent) => {
    if (event.key === "Escape") {
      event.stopPropagation();
      giveUp();
    }
    // The focus is in the question as soon as it opens, so the rest of a held
    // Enter that opened it lands here. It is no answer.
    if (event.key === "Enter" && event.repeat) {
      event.preventDefault();
    }
  };

  /**
   * Run one write, then ask the queue what it looks like now. The row waits
   * for the write alone: a new question can be answered while the queue is
   * still being read.
   */
  const run = (what: Settled, work: () => Promise<void>) => {
    if (busy) {
      return;
    }
    void (async () => {
      setBusy(true);
      setFailure(null);
      try {
        await work();
      } catch (cause) {
        setFailure(cause instanceof Error ? cause : String(cause));
        return;
      } finally {
        setBusy(false);
      }
      setAsking(null);
      onSettled(what, note);
      await onChanged();
    })();
  };

  return (
    <li
      data-place={place}
      tabIndex={-1}
      // Every word of the row is somebody's or the sweep's, so all of it breaks.
      className={`scroll-my-20 ${FOCUS_RING} rounded border border-slate-200 px-3 py-2 wrap-anywhere dark:border-slate-800 ${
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
      <Evidence text={finding.evidence} about={about} />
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
            aria-label={`How to work this: ${about}`}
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
            ref={ackButton}
            type="button"
            aria-label={`${ackLabel}: ${about}`}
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
            aria-label={`Unacknowledge: ${about}`}
            className={BUTTON.ghost}
            {...waiting(busy)}
            onClick={() => {
              run("taken back", () =>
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
            ref={deleteButton}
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
        <form
          className="mt-2 flex flex-wrap items-end gap-2"
          onKeyDown={onQuestionKey}
          onSubmit={(event) => {
            event.preventDefault();
            run("acknowledged", () =>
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
              autoFocus
              className={FIELD}
              value={note}
              onChange={(event) => {
                setNote(event.target.value);
              }}
            />
          </span>
          <button
            type="submit"
            aria-label={`${ackLabel}: ${about}`}
            className={BUTTON.secondary}
            {...waiting(busy)}
          >
            {ackLabel}
          </button>
          <button
            type="button"
            className={BUTTON.ghost}
            {...waiting(busy)}
            onClick={giveUp}
          >
            Cancel
          </button>
        </form>
      )}
      {asking === "delete" && attachmentPath !== null && (
        <div className="mt-2 flex flex-col gap-2" onKeyDown={onQuestionKey}>
          <span className="text-caption text-slate-600 dark:text-slate-300">
            {`Delete ${attachmentPath}? Nothing references it, and the bytes do not come back.`}
          </span>
          <span className="flex flex-wrap gap-2">
            <button
              type="button"
              autoFocus
              className={BUTTON.destructive}
              {...waiting(busy)}
              onClick={() => {
                run("deleted", () =>
                  deleteAttachment(finding.domain, attachmentPath),
                );
              }}
            >
              Delete
            </button>
            <button
              type="button"
              className={BUTTON.ghost}
              {...waiting(busy)}
              onClick={giveUp}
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
 * The queue with a name for each row. The rank moves with every read, and so
 * does the line once an acknowledgment is written above it, so neither is in
 * the name: a row that kept its place keeps its open form and the focus.
 */
function rowsOf(findings: EvolveFinding[]): Row[] {
  const seen = new Map<string, number>();
  return findings.map((finding) => {
    const name = JSON.stringify([
      finding.rule,
      finding.domain,
      finding.permalink,
      finding.title,
      finding.scope,
    ]);
    const before = seen.get(name) ?? 0;
    seen.set(name, before + 1);
    return { key: `${name} ${String(before)}`, finding };
  });
}

/**
 * The rows as they stand after what was settled since `read`, the findings that
 * went, and by how many more findings are acknowledged than the read says.
 * `read` is the time the queue was asked for.
 */
function afterWrites(
  all: Row[],
  settled: ReadonlyMap<string, Settlement>,
  read: number,
  showAcknowledged: boolean,
): { rows: Row[]; gone: EvolveFinding[]; silenced: number } {
  const rows: Row[] = [];
  const gone: EvolveFinding[] = [];
  let silenced = 0;
  for (const row of all) {
    const { key, finding } = row;
    const settlement = settled.get(key);
    if (settlement === undefined || settlement.at <= read) {
      rows.push(row);
      continue;
    }
    const { what, note } = settlement;
    const acknowledged = what === "acknowledged";
    if (what !== "deleted") {
      silenced += Number(acknowledged) - Number(finding.acknowledged);
    }
    if (what === "deleted" || (acknowledged && !showAcknowledged)) {
      gone.push(finding);
      continue;
    }
    const said = note.trim();
    rows.push({
      key,
      finding: {
        ...finding,
        acknowledged,
        ackStale: false,
        ackNote: acknowledged && said !== "" ? said : null,
        ackScope: acknowledged ? finding.scope : null,
      },
    });
  }
  return { rows, gone, silenced };
}

/** The queue as the tally counts it: without the findings that went. */
function without(queue: EvolveQueue, gone: EvolveFinding[]): EvolveQueue {
  return {
    ...queue,
    queue: queue.queue.filter((finding) => !gone.includes(finding)),
    total: queue.total - gone.length,
    families: queue.families
      .map(({ family, findings }) => ({
        family,
        findings:
          findings -
          gone.filter(({ rule }) => evolveFamily(rule) === family).length,
      }))
      .filter(({ findings }) => findings > 0),
  };
}

/**
 * What a finding about a pair holds against its own engram: the other engram,
 * or the two folders of a folder pair. Null for a finding about one engram.
 */
function otherHalf(finding: EvolveFinding): string | null {
  if (finding.counterpart !== null) {
    return finding.counterpart.title;
  }
  const own = `${finding.domain}/${finding.permalink}`;
  const others = (finding.scope ?? "")
    .split(", ")
    .filter((half) => half !== "" && half !== own);
  return others.length === 0 ? null : others.join(" and ");
}

/**
 * The findings under their headings, families first in the catalog's own order
 * and anything from a newer catalog last. A family with nothing in it is left
 * out rather than drawn empty. The rules of a family stand in the order their
 * first findings are ranked.
 */
function groupByFamily(rows: Row[]): FindingGroup[] {
  const rulesOf = (family: EvolveFamily | null): RuleFindings[] => {
    const rules = new Map<string, Row[]>();
    for (const row of rows) {
      const { rule } = row.finding;
      if (evolveFamily(rule) === family) {
        rules.set(rule, [...(rules.get(rule) ?? []), row]);
      }
    }
    return [...rules].map(([rule, of]) => ({ rule, rows: of }));
  };
  const groups: FindingGroup[] = EVOLVE_FAMILIES.map((family) => ({
    key: family,
    title: EVOLVE_FAMILY_TITLES[family],
    blurb: EVOLVE_FAMILY_BLURBS[family],
    rules: rulesOf(family),
  }));
  groups.push({
    key: "other",
    title: "Other",
    blurb: "Rules this app does not have a family for yet.",
    rules: rulesOf(null),
  });
  return groups.filter((group) => group.rules.length > 0);
}

/** The family and the rule a row stands under, or null when it is gone. */
function placeOf(
  families: FindingGroup[],
  key: string,
): { family: FindingGroup; group: RuleFindings } | null {
  for (const family of families) {
    for (const group of family.rules) {
      if (group.rows.some((row) => row.key === key)) {
        return { family, group };
      }
    }
  }
  return null;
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
