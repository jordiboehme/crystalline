/**
 * Review: what a domain's Reflection is waiting on.
 *
 * Open threads first, because those are people waiting: split into the ones
 * waiting for people (an agent spoke last) and the ones waiting for the
 * agent (a person spoke last), each grouped by page and oldest first with
 * its age, in the server's own order. Below them, the reflect queue an agent
 * works through (`reflect`), read-only in the way Maintenance shows the
 * evolve queue: a person reads here what is owed, and follows a row to the
 * page or the engram to do it. The queue's review rows are the threads
 * above, so they are not drawn twice.
 *
 * A person who may comment answers and resolves a thread right here, with the
 * same quiet actions the page's column draws, and the review is read again
 * after each step; "Open on the page" on each card leads to the thread on
 * its page. Chips above the threads narrow them by the opening comment's label,
 * to the blocking ones, or to the threads people or an agent opened; the
 * choice lives on this screen only. The one other write: a person may share a section the queue names as
 * citing a domain fewer people read, on purpose, after answering the
 * server's question (Share on purpose). The screen draws the server's
 * `anchor.state` as it is: it has no section text to judge an anchor against.
 */

import { usePageTitle } from "../usePageTitle";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import type { ReactElement } from "react";
import { useEffect, useRef, useState } from "react";
import { Link, useParams } from "react-router";

import type {
  QueueItem,
  ReviewGroup,
  ThreadView,
  TreeNode,
} from "../api/reflection";
import {
  fetchReflectionTree,
  fetchReview,
  reflectionAssetUrl,
  reflectionKey,
  reflectionReviewKey,
  reflectionTreeKey,
} from "../api/reflection";
import { atLeast } from "../api/reflectionDomains";
import { useAuth } from "../auth/AuthContext";
import { useReflectionStatus } from "../components/ReflectionModeSwitch";
import { ReflectionStateNotice } from "../components/ReflectionStateNotice";
import {
  KeptProvider,
  OpenActions,
  Switch,
  ThreadCard,
  openingHead,
  useKeptOn,
  wentOn,
} from "../components/ReflectionThreads";
import { LabelIcon } from "../components/CommentLabel";
import { Chip as FilterChip, ChipRow } from "../components/FilterControls";
import { SourceRow } from "../components/SourceRow";
import { ReviewDiff } from "../components/ReviewDiff";
import { Loading } from "../components/Loading";
import { DiscloseDialog } from "../components/DiscloseDialog";
import {
  BUTTON,
  Chip,
  FOCUS_RING,
  PHONE_TARGET,
  RAIL_LABEL,
} from "../components/primitives";
import { plural } from "../format";
import { reflectionPageRoute } from "../paths";
import { ageText } from "../reflectionText";
import {
  hiddenSourcesText,
  sourceKey,
  unavailableSourcesText,
} from "../reflectionSources";
import { displayFrom, personLabel } from "../people";
import { refreshAfterWrite } from "../query/refreshAfterWrite";
import { withoutHtmlComments } from "../markdown/htmlComments";
import type { Label } from "../markdown/conventionalComment";
import { LABELS, isBlocking } from "../markdown/conventionalComment";
import { ProblemNotice } from "../components/ProblemNotice";

const LINK =
  "wrap-anywhere text-link underline decoration-(--link-line) decoration-1 underline-offset-[3px] hover:no-underline";
/** One plain label per queue `what`; an unknown value is put into words. */
const WHAT_LABEL: Record<string, string> = {
  new: "New section",
  changed: "Section edited",
  removed: "Section removed",
  pact_changed: "Pact edited",
  source_changed: "A source changed",
  source_retired: "A source was retired",
  source_missing: "A source is gone",
  source_unavailable: "Sources not checked here",
  source_too_wide: "Cites a domain fewer people read",
  off_structure: "Outside the pact's structure",
  asset_missing: "Missing file",
  engram_attachment: "Links to an engram file",
  asset_unreferenced: "File no page uses",
  host_moved: "Domain moved to this instance",
  unreflected: "No page yet",
};

/**
 * The folder names of the pact's structure globs. A glob arrives as the
 * pact wrote it, often with a backticked folder and a few words after it
 * (`guides/` for how to do things), so only the leading folder is kept.
 */
function structureFolders(globs: string[]): string[] {
  return globs
    .map((glob) => /^[\s`'"]*([^\s`'"]+)/.exec(glob)?.[1] ?? "")
    .map((name) => name.replace(/[/*]+$/, ""))
    .filter((name) => name !== "");
}

function whatLabel(what: string): string {
  const known = WHAT_LABEL[what];
  if (known !== undefined) {
    return known;
  }
  const words = what.replace(/_/g, " ").trim();
  return words.charAt(0).toUpperCase() + words.slice(1);
}

const MUTED = "text-sm text-muted";

/** The quiet tier, as the thread actions draw it: accent text, no box. */
const QUIET = `rounded text-[13px] font-medium text-link hover:underline ${PHONE_TARGET} ${FOCUS_RING}`;

export default function ReflectionReview(): ReactElement {
  const { domain = "" } = useParams();
  const status = useReflectionStatus(domain);
  usePageTitle(`${domain} review`);
  const review = useQuery({
    queryKey: reflectionReviewKey(domain),
    queryFn: () => fetchReview(domain),
    enabled: status.data?.state === "on",
  });
  // Page titles for the queue's groups: the sidebar reads the same tree, so
  // this is usually already cached. A page the tree does not know shows its path.
  const tree = useQuery({
    queryKey: reflectionTreeKey(domain),
    queryFn: () => fetchReflectionTree(domain),
    enabled: status.data?.state === "on",
  });
  const queryClient = useQueryClient();
  const { user, capabilities } = useAuth();
  // As on the page: reading and commenting are one level, the anonymous
  // viewer never comments, and a server that serves read-only refuses every
  // thread write.
  const mayComment =
    status.data !== undefined &&
    atLeast(status.data.right, "read") &&
    user !== null &&
    !capabilities.readOnly;
  const threadsHeading = useRef<HTMLHeadingElement | null>(null);
  // The thread a person just answered. An answer can move it to the other
  // list, which draws it anew and loses the focus: then the card takes it.
  const answered = useRef<string | null>(null);
  useEffect(() => {
    const id = answered.current;
    if (id === null) {
      return;
    }
    answered.current = null;
    const focus = document.activeElement;
    if (focus === null || focus === document.body) {
      document.getElementById(id)?.focus();
    }
  }, [review.data]);
  // An answer in work outlives its card: a new message moves the thread to
  // the other list, and a filter hides it.
  const kept = useKeptOn(domain);
  useEffect(() => {
    if (review.data !== undefined) {
      const { waitingForPeople, waitingForTheAgent } = review.data;
      kept.store.keepOnly(
        kept.page,
        new Set(
          threadsOf([...waitingForPeople, ...waitingForTheAgent]).map(
            (thread) => thread.id,
          ),
        ),
      );
    }
  }, [review.data, kept]);
  const refresh = () =>
    refreshAfterWrite(queryClient, { queryKey: reflectionKey(domain) });
  const [filters, setFilters] = useState<Filters>(NO_FILTERS);
  const steps: Steps | null = mayComment
    ? {
        onAnswered: (id) => {
          answered.current = id;
          return refresh();
        },
        // A resolved thread leaves the list: focus waits on the heading
        // rather than on a control that is gone, unless the person went on.
        onResolved: (id) => {
          if (!wentOn(id)) {
            threadsHeading.current?.focus();
          }
          return refresh();
        },
      }
    : null;
  return (
    <div className="flex flex-col gap-8">
      <header className="flex flex-wrap items-center justify-between gap-2">
        <div>
          <h1 className="text-display">Review</h1>
          <p className="text-caption wrap-anywhere text-slate-500 dark:text-slate-400">
            {`${domain}, Reflection`}
          </p>
        </div>
      </header>
      {status.data && <ReflectionStateNotice status={status.data} />}
      {/* One failure is said once: the review says its own below. */}
      {status.error && !review.error && (
        <ProblemNotice
          error={status.error}
          className="rounded bg-red-50 px-2 py-1 text-sm text-red-800 dark:bg-red-950 dark:text-red-200"
        />
      )}
      {(status.isPending ||
        (status.data?.state === "on" && review.isPending)) && (
        <Loading label="Loading the review" subject={`${domain} review`} />
      )}
      {review.error && (
        <ProblemNotice
          error={review.error}
          className="rounded bg-red-50 px-2 py-1 text-sm text-red-800 dark:bg-red-950 dark:text-red-200"
        />
      )}
      {review.data && (
        <>
          <section
            aria-labelledby="review-threads"
            className="flex max-w-3xl flex-col gap-6"
          >
            <h2
              ref={threadsHeading}
              id="review-threads"
              tabIndex={-1}
              className="text-section outline-none"
            >
              Open threads
            </h2>
            <KeptProvider value={kept}>
              <OpenThreads
                domain={domain}
                failed={review.error !== null}
                people={review.data.waitingForPeople}
                agent={review.data.waitingForTheAgent}
                steps={steps}
                filters={filters}
                onFilters={setFilters}
                onCleared={() => threadsHeading.current?.focus()}
              />
            </KeptProvider>
          </section>
          <section
            aria-labelledby="review-queue"
            className="flex flex-col gap-3"
          >
            <h2 id="review-queue" className="text-section">
              Reflect queue
            </h2>
            <Queue
              domain={domain}
              failed={review.error !== null}
              items={review.data.queue.items}
              titles={titlesOf(tree.data?.nodes ?? [], [
                ...review.data.waitingForPeople,
                ...review.data.waitingForTheAgent,
              ])}
              engramsVisible={status.data?.engramsVisible === true}
              total={review.data.queue.total}
            />
          </section>
        </>
      )}
    </div>
  );
}

/** The filters over the open threads; each kind narrows what the others left. */
interface Filters {
  /** Opening labels to keep; a thread with any of them stays. Empty: all. */
  labels: Label[];
  blockingOnly: boolean;
  /** Who opened the thread: a person, an agent, or anyone. */
  opener: "anyone" | "people" | "agent";
}

const NO_FILTERS: Filters = {
  labels: [],
  blockingOnly: false,
  opener: "anyone",
};

/** Whether an agent wrote a thread's opening entry. */
function openedByAgent(thread: ThreadView): boolean {
  return thread.entries[0]?.author.agent === true;
}

/**
 * What the open threads offer to filter on: the labels their opening
 * comments carry (with how many threads carry each), whether any blocks, and
 * who opened them.
 */
function offered(threads: ThreadView[]): {
  labels: { label: Label; count: number }[];
  blocking: boolean;
  people: boolean;
  agent: boolean;
} {
  const counts = new Map<Label, number>();
  let blocking = false;
  for (const thread of threads) {
    const head = openingHead(thread);
    if (head !== null) {
      counts.set(head.label, (counts.get(head.label) ?? 0) + 1);
      blocking ||= isBlocking(head);
    }
  }
  return {
    labels: LABELS.flatMap((label) => {
      const count = counts.get(label);
      return count === undefined ? [] : [{ label, count }];
    }),
    blocking,
    people: threads.some((thread) => !openedByAgent(thread)),
    agent: threads.some(openedByAgent),
  };
}

/**
 * The filters that still hold: a filter holds only while its chip is there.
 * A label whose last thread was resolved, the blocking switch once nothing
 * blocks, and the opener once only one kind opened threads all let go, so
 * a step taken here never leaves a filter on that nothing can turn off.
 */
function holding(filters: Filters, offer: ReturnType<typeof offered>): Filters {
  const both = offer.people && offer.agent;
  return {
    labels: filters.labels.filter((label) =>
      offer.labels.some((l) => l.label === label),
    ),
    blockingOnly: filters.blockingOnly && offer.blocking,
    opener: both ? filters.opener : "anyone",
  };
}

function isFiltering(filters: Filters): boolean {
  return (
    filters.labels.length > 0 ||
    filters.blockingOnly ||
    filters.opener !== "anyone"
  );
}

function matches(thread: ThreadView, filters: Filters): boolean {
  const head = openingHead(thread);
  if (
    filters.labels.length > 0 &&
    (head === null || !filters.labels.includes(head.label))
  ) {
    return false;
  }
  if (filters.blockingOnly && (head === null || !isBlocking(head))) {
    return false;
  }
  if (filters.opener !== "anyone") {
    return openedByAgent(thread) === (filters.opener === "agent");
  }
  return true;
}

/** The groups with only the threads the filters keep; an emptied group goes. */
function kept(groups: ReviewGroup[], filters: Filters): ReviewGroup[] {
  return groups
    .map((group) => ({
      ...group,
      threads: group.threads.filter((thread) => matches(thread, filters)),
    }))
    .filter((group) => group.threads.length > 0);
}

function threadsOf(groups: ReviewGroup[]): ThreadView[] {
  return groups.flatMap((group) => group.threads);
}

/**
 * The open threads in their two lists, under the chips that filter them. The
 * chips are there only while there are threads, and each only while it can
 * change what is shown.
 */
function OpenThreads({
  domain,
  people,
  agent,
  steps,
  filters,
  onFilters,
  onCleared,
  failed,
}: {
  domain: string;
  people: ReviewGroup[];
  agent: ReviewGroup[];
  steps: Steps | null;
  filters: Filters;
  onFilters: (filters: Filters) => void;
  /** After Clear filters, which goes with the words it stood in. */
  onCleared: () => void;
  /** The last read failed: an empty list then claims nothing. */
  failed: boolean;
}): ReactElement {
  const all = [...threadsOf(people), ...threadsOf(agent)];
  const offer = offered(all);
  const active = holding(filters, offer);
  const filtering = isFiltering(active);
  const keptPeople = kept(people, active);
  const keptAgent = kept(agent, active);
  const shown = threadsOf(keptPeople).length + threadsOf(keptAgent).length;
  const chips =
    all.length > 0 &&
    (offer.labels.length > 0 ||
      offer.blocking ||
      (offer.people && offer.agent));
  const set = (next: Partial<Filters>) => {
    onFilters({ ...active, ...next });
  };
  const clear = (
    <button
      type="button"
      onClick={() => {
        onFilters(NO_FILTERS);
        onCleared();
      }}
      className={QUIET}
    >
      Clear filters
    </button>
  );
  return (
    <>
      {chips && (
        <div
          role="group"
          aria-label="Filter the open threads"
          className="flex flex-col gap-1"
        >
          {offer.labels.length > 0 && (
            <ChipRow label="Label">
              {offer.labels.map(({ label, count }) => {
                const on = active.labels.includes(label);
                return (
                  <FilterChip
                    key={label}
                    on={on}
                    onClick={() => {
                      set({
                        labels: on
                          ? active.labels.filter((l) => l !== label)
                          : [...active.labels, label],
                      });
                    }}
                  >
                    <span className="self-center">
                      <LabelIcon head={{ label, decorations: [] }} size={12} />
                    </span>
                    {label}
                    <span aria-hidden className="text-muted tabular-nums">
                      {count}
                    </span>
                    <span className="sr-only">
                      {`, ${plural(count, "thread", "threads")}`}
                    </span>
                  </FilterChip>
                );
              })}
            </ChipRow>
          )}
          {offer.people && offer.agent && (
            <ChipRow label="Opened by">
              {(["people", "agent"] as const).map((who) => {
                const on = active.opener === who;
                return (
                  <FilterChip
                    key={who}
                    on={on}
                    onClick={() => {
                      set({ opener: on ? "anyone" : who });
                    }}
                  >
                    {who === "people" ? "People" : "Agents"}
                  </FilterChip>
                );
              })}
            </ChipRow>
          )}
          {/* Room below md for the press area of Clear filters. */}
          <div className="flex flex-wrap items-center gap-x-4 gap-y-1.5 max-md:mt-2 max-md:gap-y-4">
            {offer.blocking && (
              <Switch
                on={active.blockingOnly}
                label="Show blocking threads only"
                words="Blocking only"
                onChange={(on) => {
                  set({ blockingOnly: on });
                }}
              />
            )}
            <p role="status" className="text-caption text-muted">
              {filtering
                ? `${String(shown)} of ${plural(all.length, "open thread", "open threads")} shown`
                : ""}
            </p>
            {filtering && shown > 0 && clear}
          </div>
        </div>
      )}
      {filtering && shown === 0 ? (
        <p className={MUTED}>No open thread matches these filters. {clear}</p>
      ) : (
        <>
          <Waiting
            domain={domain}
            id="review-people"
            title="Waiting for people"
            groups={keptPeople}
            failed={failed}
            filteredOut={filtering && people.length > 0}
            steps={steps}
          />
          <Waiting
            domain={domain}
            id="review-agent"
            title="Waiting for the agent"
            groups={keptAgent}
            failed={failed}
            filteredOut={filtering && agent.length > 0}
            steps={steps}
          />
        </>
      )}
    </>
  );
}

/** What a person may do to an open thread from here, and what follows. */
interface Steps {
  onAnswered: (id: string) => Promise<unknown>;
  onResolved: (id: string) => Promise<unknown>;
}

function Waiting({
  domain,
  id,
  title,
  groups,
  filteredOut = false,
  steps,
  failed,
}: {
  domain: string;
  id: string;
  title: string;
  groups: ReviewGroup[];
  /** Whether the filters hid threads this list had. */
  filteredOut?: boolean;
  /** Null for a reader who may not comment: the cards draw no actions. */
  steps: Steps | null;
  failed: boolean;
}): ReactElement {
  const { user } = useAuth();
  const link = (path: string, thread: string) => (
    <Link
      to={`${reflectionPageRoute(domain, path)}#${thread}`}
      className={QUIET}
    >
      Open on the page
    </Link>
  );
  return (
    <section aria-labelledby={id} className="flex flex-col">
      <h3 id={id} className={`mb-1 ${RAIL_LABEL}`}>
        {title}
      </h3>
      {groups.length === 0 && !failed && (
        <p className={MUTED}>
          {filteredOut
            ? "None here matches the filters."
            : "Nobody is waiting."}
        </p>
      )}
      {groups.map((group) => (
        <div key={group.path} className="flex flex-col">
          <Link
            to={reflectionPageRoute(domain, group.path)}
            className={`mt-3 text-[15px] font-semibold ${LINK}`}
          >
            {group.title}
          </Link>
          {group.threads.map((thread) => (
            <div key={thread.id} className="mt-3 border-t border-hair py-4">
              <ThreadCard
                thread={thread}
                // A comment in the heading is a note for whoever edits it.
                heading={withoutHtmlComments(
                  thread.anchor.heading ?? "",
                ).trim()}
                state={thread.anchor.state}
                viewer={user?.name ?? null}
                actions={
                  steps === null ? (
                    link(group.path, thread.id)
                  ) : (
                    <OpenActions
                      domain={domain}
                      path={thread.path}
                      thread={thread}
                      onAnswered={() => steps.onAnswered(thread.id)}
                      onResolved={() => steps.onResolved(thread.id)}
                      besides={link(group.path, thread.id)}
                    />
                  )
                }
              />
            </div>
          ))}
        </div>
      ))}
    </section>
  );
}

/** Page title by path: the tree's titles first, then the review's own groups. */
function titlesOf(
  nodes: TreeNode[],
  groups: ReviewGroup[],
): Map<string, string> {
  const titles = new Map<string, string>();
  for (const group of groups) {
    titles.set(group.path, group.title);
  }
  const walk = (list: TreeNode[]): void => {
    for (const node of list) {
      if (node.kind === "folder") {
        walk(node.children);
      } else {
        titles.set(node.path, node.title);
      }
    }
  };
  walk(nodes);
  return titles;
}

/**
 * The reflect queue, feedback and update rows only. An item with no path
 * (`asset_unreferenced`, `host_moved`) has no page, so it draws no page link.
 * `QueueDetail` draws the file fields of those items.
 */
function Queue({
  domain,
  items,
  titles,
  total,
  engramsVisible,
  failed,
}: {
  domain: string;
  items: QueueItem[];
  /** Page titles by path; a page missing here shows its path. */
  titles: Map<string, string>;
  /** Source engrams are named only to a reader who may see engrams. */
  engramsVisible: boolean;
  total: number;
  failed: boolean;
}): ReactElement {
  // An unreflected row is about engrams, so a reader who may not see them is
  // told nothing of it (the server already leaves it out; this is the gate).
  const shown = items.filter(
    (item) =>
      item.kind !== "review" && (engramsVisible || item.what !== "unreflected"),
  );
  // What the page left out, whatever its kind: the review rows it carried
  // count as carried.
  const more = total - items.length;
  // One group per page, in the server's order of first appearance; the items
  // that belong to no page come last.
  const pages = new Map<string, QueueItem[]>();
  for (const item of shown) {
    pages.set(item.path, [...(pages.get(item.path) ?? []), item]);
  }
  const grouped = [...pages.entries()].sort(
    ([a], [b]) => Number(a === "") - Number(b === ""),
  );
  return (
    <>
      {shown.length === 0 && !failed && (
        <p className={MUTED}>The queue is empty.</p>
      )}
      <ul aria-label="Pages in the queue" className="flex flex-col gap-6">
        {grouped.map(([path, list]) => {
          const title =
            titles.get(path) ?? (path === "PACT.md" ? "Pact" : path);
          return (
            <li key={path} className="flex flex-col">
              {path === "" ? (
                <h3 className={RAIL_LABEL}>Not on a page</h3>
              ) : (
                <h3 className="text-[15px] font-semibold">
                  <Link to={reflectionPageRoute(domain, path)} className={LINK}>
                    {title}
                  </Link>
                </h3>
              )}
              <ul
                aria-label={
                  path === "" ? "Queue items" : `Queue items for ${title}`
                }
                className="mt-2 flex flex-col"
              >
                {list.map((item) => (
                  <QueueRow
                    key={item.n}
                    domain={domain}
                    item={item}
                    pageTitle={title}
                    engramsVisible={engramsVisible}
                  />
                ))}
              </ul>
            </li>
          );
        })}
      </ul>
      {more > 0 && (
        <p className={MUTED}>{`${String(more)} more in the queue`}</p>
      )}
    </>
  );
}

/**
 * A too wide section may also stay, when a person who may read its source
 * shares it with the page's readers on purpose. The button opens the
 * server's question; the server refuses anyone who may not read the source
 * or curate the page, and says so in the dialog.
 */
function ShareOnPurpose({
  domain,
  path,
  section,
  question,
  basis,
}: {
  domain: string;
  path: string;
  section: string;
  question: string;
  basis: string;
}): ReactElement {
  const [open, setOpen] = useState(false);
  const opener = useRef<HTMLButtonElement | null>(null);
  return (
    <div className="mt-1">
      <button
        ref={opener}
        type="button"
        onClick={() => {
          setOpen(true);
        }}
        className={BUTTON.secondary}
      >
        Share on purpose
      </button>
      {open && (
        <DiscloseDialog
          domain={domain}
          path={path}
          section={section}
          question={question}
          basis={basis}
          opener={opener}
          onClose={() => {
            setOpen(false);
          }}
        />
      )}
    </div>
  );
}

function QueueRow({
  domain,
  item,
  pageTitle,
  engramsVisible,
}: {
  domain: string;
  item: QueueItem;
  pageTitle: string;
  engramsVisible: boolean;
}): ReactElement {
  const heading = item.heading !== null && item.heading !== "";
  return (
    <li className="border-t border-hair py-3 text-sm">
      <div className="flex flex-wrap items-baseline gap-2">
        <Chip variant="neutral">{whatLabel(item.what)}</Chip>
        {heading && item.path !== "" && (
          <Link
            to={`${reflectionPageRoute(domain, item.path)}${item.section !== null ? `#s-${item.section}` : ""}`}
            className={LINK}
          >
            {item.heading}
          </Link>
        )}
        <span className="text-caption text-muted">{ageText(item.ageSecs)}</span>
      </div>
      {item.changedBy.length > 0 && (
        <p
          className="text-caption mt-1 wrap-anywhere text-muted"
          title={item.changedBy.join(", ")}
        >
          {`changed by ${item.changedBy
            .map((login) =>
              personLabel(login, displayFrom(item.changedByDisplay, login)),
            )
            .join(", ")}`}
        </p>
      )}
      {item.structure.length > 0 && (
        <p className="text-caption mt-1 wrap-anywhere text-muted">
          {`This page is not in a folder the pact names (${structureFolders(item.structure).join(", ")}).`}
        </p>
      )}
      {item.what === "source_too_wide" && (
        <p className="mt-1">
          This section cites a domain fewer people may read than this one.
          Remove that source and the text drawn from it; the page stays as it is
          until then.
        </p>
      )}
      {item.what === "source_too_wide" &&
        item.question !== null &&
        item.basis !== null &&
        item.section !== null && (
          <ShareOnPurpose
            domain={domain}
            path={item.path}
            section={item.section}
            question={item.question}
            basis={item.basis}
          />
        )}
      {item.count !== null && item.what === "unreflected" && (
        <p className="mt-1 wrap-anywhere">{`${plural(item.count, "engram", "engrams")}${item.folder !== null && item.folder !== "" ? ` under ${item.folder}` : ""} ${item.count === 1 ? "has" : "have"} no page yet.`}</p>
      )}
      <QueueDetail
        domain={domain}
        item={item}
        engramsVisible={engramsVisible}
      />
      {item.diff !== null && (
        <ReviewDiff
          diff={item.diff}
          label={
            heading
              ? `Changes in ${item.heading ?? ""}, ${pageTitle}`
              : `Changes in ${pageTitle}`
          }
        />
      )}
      {engramsVisible &&
        item.what === "source_unavailable" &&
        item.sourceDomain !== null &&
        item.count !== null && (
          <p className="mt-1 wrap-anywhere">
            {unavailableSourcesText(item.count, item.sourceDomain, item.reason)}
          </p>
        )}
      {engramsVisible && item.sources !== null && item.sources.length > 0 && (
        <ul className="mt-1 flex flex-col gap-1">
          {item.sources.map((source) => (
            <SourceRow
              key={sourceKey(domain, source)}
              pageDomain={domain}
              source={source}
            />
          ))}
        </ul>
      )}
      {engramsVisible && item.hiddenSources > 0 && (
        <p className="text-caption mt-1 text-muted">
          {hiddenSourcesText(item.hiddenSources)}
        </p>
      )}
    </li>
  );
}

/** `a, b and c` for a list of two or more, the single word for one. */
function joinWords(parts: string[]): string {
  return parts.length < 2
    ? (parts[0] ?? "")
    : `${parts.slice(0, -1).join(", ")} and ${parts[parts.length - 1] ?? ""}`;
}

/**
 * The file fields of an item. Missing files are gone, so plain text; engram
 * attachment targets name engram files, so they are plain text too and only
 * for a reader who may see engrams; an unreferenced file opens in a new tab.
 */
function QueueDetail({
  domain,
  item,
  engramsVisible,
}: {
  domain: string;
  item: QueueItem;
  engramsVisible: boolean;
}): ReactElement | null {
  const names = (list: string[], label: string) =>
    list.length > 0 && (
      <ul aria-label={label} className="mt-1 flex flex-col gap-0.5">
        {list.map((name) => (
          <li key={name} className="font-mono text-xs break-all">
            {name}
          </li>
        ))}
      </ul>
    );
  const moved = item.onlyElsewhere;
  const counts =
    moved === null
      ? []
      : [
          moved.engrams > 0 && plural(moved.engrams, "engram", "engrams"),
          moved.attachments > 0 &&
            plural(moved.attachments, "attachment", "attachments"),
          moved.pages > 0 && plural(moved.pages, "page", "pages"),
          moved.files > 0 && plural(moved.files, "file", "files"),
        ].filter((part): part is string => part !== false);
  return (
    <>
      {names(item.assets ?? [], "Missing files")}
      {engramsVisible && names(item.targets ?? [], "Engram attachments")}
      {item.asset !== null && (
        <p className="mt-1">
          <a
            href={reflectionAssetUrl(domain, item.asset)}
            target="_blank"
            rel="noreferrer"
            className={LINK}
          >
            {item.asset}
          </a>
        </p>
      )}
      {moved !== null && (
        <>
          <p className="mt-1 wrap-anywhere">
            {counts.length === 0
              ? "This instance took over the domain."
              : `This instance took over the domain. Only on ${moved.previousHost ?? "the previous instance"}: ${joinWords(counts)}.`}
          </p>
          <p className="mt-1 wrap-anywhere">
            {`Copy the domain folder over and sync. If the files are gone for good, run crystalline sync --domain ${domain} --accept-disk.`}
          </p>
        </>
      )}
    </>
  );
}
