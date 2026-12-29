/**
 * A team domain's proposals: one row each, with the title linking to the review
 * on the forge, where it stands, what the review said and the way to take one
 * back.
 *
 * The sync card beside it says how many there are; this one says which they
 * are, which is the difference between knowing there is work waiting and being
 * able to act on it. Both read the same query - same key, same fetcher - so
 * mounting the pair costs one request rather than two.
 *
 * Drawn once the status behind it has answered, and not before: a domain with
 * no origin answers 404, and neither that nor a status still in flight is a
 * state worth a heading. A team domain between proposals is, though, because
 * the way to make one is in this card's header - a card that vanished when the
 * list emptied would take the share button with it, exactly when somebody has
 * something to share.
 *
 * Feedback is folded away behind a press. A proposal under review carries a
 * thread, and spreading every thread over the card would bury the row below it;
 * what the collapsed row keeps is the verdict, which is the part somebody
 * scanning the card is looking for.
 *
 * Both dialogs are behind the house lazy seam, so a session that only reads
 * this card never loads a dialog's worth of code: this file draws rows, and
 * `WithdrawProposalDialog` and `ShareDialog` are what mount once somebody
 * presses Withdraw or Share changes.
 *
 * A chain of stacked proposals is drawn as what it is: a rail with a node per
 * layer, newest at the top, the layers that are no longer open below them and
 * the branch the whole thing lands on at the foot. The order is the reverse of
 * the report's, which sends a chain bottom first, and it is deliberate - a
 * stack is drawn top down everywhere somebody has seen one before, the newest
 * layer is the one just shared and the one the next share sits on, and the
 * trunk at the bottom is what the chain is standing on. The positions are still
 * named, so the report's own order is never lost.
 *
 * Two rules decide what is said about the chain, and they are the same two the
 * CLI's own renderer follows. One: a lone proposal stands in no chain a reader
 * needs told about, so nothing says "layer 1 of 1". Two: the position is the
 * gate and the stack number is named only when there is one - a chain whose
 * linking call has not landed carries real positions with no number, and
 * "stack #null" would be worse than saying nothing about the number at all.
 *
 * A direct domain (`sharing: direct` in its MANIFEST) keeps the heading, the
 * Share button and every row with its Withdraw - a leftover proposal is
 * exactly what blocks a direct share - and loses the rail, the layer positions
 * and the trunk: there is no chain to draw.
 *
 * What is wrong with the chain is said where it can be acted on. A wedged layer
 * wears a badge on its own row, so a reader looking at the rail sees which node
 * is holding it up rather than matching a number in a sentence against a list;
 * the sentence itself stays once above the rail, because what it carries - the
 * two verbs that settle it - is not something a badge can say.
 */

import { useQuery } from "@tanstack/react-query";
import type { ReactElement, RefObject } from "react";
import { useRef, useState } from "react";

import type { KeptBranch, SyncProposal } from "../api/admin";
import { fetchSyncStatus, syncStatusKey } from "../api/admin";
import { isWebAddress } from "../format";
import { ShareDialog } from "./ShareDialog";
import { WithdrawProposalDialog } from "./WithdrawProposalDialog";
import { BUTTON, Chip } from "./primitives";
import type { ChipVariant } from "./primitives";
import { ProblemNotice } from "./ProblemNotice";

export function ProposalsCard({
  domain,
}: {
  domain: string;
}): ReactElement | null {
  const [sharing, setSharing] = useState(false);
  const shareRef = useRef<HTMLButtonElement | null>(null);
  const headingRef = useRef<HTMLHeadingElement | null>(null);

  // The sync card's own query, to the letter: react-query hands the second
  // subscriber the first one's result, so this is a cache read rather than a
  // second call. `retry: false` for the reason it gives - the two answers this
  // call has to distinguish are both immediate and final.
  const status = useQuery({
    queryKey: syncStatusKey(domain),
    queryFn: () => fetchSyncStatus(domain),
    retry: false,
  });

  // Both of the nothing-to-draw states in one condition: a status still in
  // flight, and a first read that was refused (404 for a domain with no
  // origin, and anything else the same way - the sync card beside this one is
  // where a refusal is reported). A refetch that failed after one succeeded
  // keeps its rows, the way that card keeps its numbers.
  const answered = status.data;
  if (!answered) {
    return null;
  }
  const proposals = answered.proposals;
  // The open layers in chain order, bottom first, which is the order the
  // report sends them in and the order reviewers merge them in.
  const open = proposals.filter((proposal) => proposal.status === "open");
  const chained = open.length > 1;
  // The number is named only when there is one. On the stacked path it is null
  // for as long as the call that groups the layers on the forge has not
  // landed, and the debt below says so instead.
  const stacked = chained && answered.stackNumber !== null;
  const linkPending =
    answered.stackLinkPending || (chained && answered.stackNumber === null);
  // What the MANIFEST says this domain does with a share. A domain that
  // commits has no chain, so everything the chain is drawn with goes.
  const direct = answered.sharing === "direct";

  return (
    <section
      aria-labelledby="page-domain-proposals"
      // A compact banner above the MANIFEST's lead (spec 5.3).
      className="flex flex-col gap-2 rounded-lg border border-hair bg-chrome px-4 py-3 text-sm wrap-anywhere"
    >
      <div className="flex flex-wrap items-baseline justify-between gap-3">
        <div className="flex flex-wrap items-baseline gap-2">
          <h2
            ref={headingRef}
            id="page-domain-proposals"
            className="text-sm font-semibold"
          >
            Proposals
          </h2>
          {/* The chain named once, beside its own heading, rather than
              repeated on every row that belongs to it. */}
          {stacked && (
            <Chip variant="accent">stack #{String(answered.stackNumber)}</Chip>
          )}
        </div>
        {/* Primary, and in the header rather than beside a row: sharing is
            what somebody opens this card to do, and it is about the domain
            rather than about any one proposal already on it. */}
        <button
          ref={shareRef}
          type="button"
          onClick={() => {
            setSharing(true);
          }}
          className={BUTTON.primary}
        >
          Share changes
        </button>
      </div>
      {direct && (
        <p className="text-sm text-slate-500 dark:text-slate-400">
          {`Sharing is direct on this domain: changes go straight to ${answered.branch ?? "the branch"} without a proposal.`}
        </p>
      )}
      {/* A direct domain has no chain to wedge, repair or link. */}
      {!direct && (
        <ChainNotices
          wedged={answered.stackWedged}
          repairPending={answered.repairPending}
          linkPending={linkPending}
        />
      )}
      <KeptBranchNotices kept={answered.keptBranches} />
      {proposals.length === 0 ? (
        !status.error && (
          <p className="text-sm text-slate-500 dark:text-slate-400">
            {direct
              ? `No open proposals; shares commit straight to ${answered.branch ?? "the branch"}.`
              : "No open proposals."}
          </p>
        )
      ) : (
        <ul className="flex flex-col">
          {railOrder(proposals, open).map((proposal, index) => {
            // Where this one sits, worked out once from the open list rather
            // than carried per row: the report orders the chain and says how
            // it stands, and a row is a position in that order.
            const layer = open.indexOf(proposal);
            return (
              <ProposalRow
                key={proposal.number}
                domain={domain}
                proposal={proposal}
                heading={headingRef}
                first={index === 0}
                wedged={answered.stackWedged.includes(proposal.number)}
                rail={!direct}
                position={
                  !direct && chained && layer >= 0
                    ? [layer + 1, open.length]
                    : null
                }
                // How much a withdraw would rebuild. Only the open layers
                // above this one, and only for a layer that is itself open: a
                // declined layer's place in the chain is not something this
                // report says, so nothing is claimed about it.
                layersAbove={layer >= 0 ? open.length - 1 - layer : 0}
              />
            );
          })}
          {/* What the whole rail stands on. The tracked branch is where
              merging the top of the chain lands, and a report that did not
              name one still has an origin the work goes to. Drawn only where
              there is a rail to stand on. */}
          {!direct && (
            <li className="flex items-center gap-3 py-1 text-sm">
              <Rail last node="trunk" />
              <Chip mono>
                <span className="sr-only">{"Trunk branch "}</span>
                {answered.branch ?? "origin"}
              </Chip>
            </li>
          )}
        </ul>
      )}
      {sharing && (
        <ShareDialog
          opener={shareRef}
          domain={domain}
          onClose={() => {
            setSharing(false);
          }}
        />
      )}
    </section>
  );
}

/**
 * The order the rail is read in: the open layers newest first, then whatever is
 * no longer open, in the order the report sent it.
 *
 * The reversal is the whole of it. A closed layer has no place in the chain the
 * report will vouch for, so nothing is invented for it - it follows the chain
 * rather than being threaded into it.
 */
function railOrder(
  proposals: SyncProposal[],
  open: SyncProposal[],
): SyncProposal[] {
  return [
    ...[...open].reverse(),
    ...proposals.filter((proposal) => !open.includes(proposal)),
  ];
}

/** The rail's own ink, and the three faces a node on it wears. */
const RAIL_INK = "bg-slate-200 dark:bg-slate-700";

const RAIL_NODE = {
  // Filled and accent: an open layer is live work.
  open: "bg-accent-600 dark:bg-accent-400",
  // Hollow: a layer that is no longer part of the chain.
  closed:
    "border border-slate-300 bg-white dark:border-slate-600 dark:bg-slate-950",
  trunk:
    "border border-slate-400 bg-white dark:border-slate-500 dark:bg-slate-950",
} as const;

/**
 * One row's piece of the rail: the line above the node, the node, the line
 * below it.
 *
 * Decorative to the letter - `aria-hidden`, no text - because everything it
 * draws is already said in words on the row beside it. The first row has no
 * line above its node and the trunk none below, so the rail begins and ends at
 * a node rather than trailing off the ends of the list.
 */
function Rail({
  first = false,
  last = false,
  node = "open",
}: {
  first?: boolean;
  last?: boolean;
  node?: keyof typeof RAIL_NODE;
}): ReactElement {
  return (
    <span
      aria-hidden="true"
      className="flex w-3 shrink-0 flex-col items-center self-stretch"
    >
      <span className={`h-2.5 w-px ${first ? "" : RAIL_INK}`} />
      <span className={`h-2 w-2 shrink-0 rounded-full ${RAIL_NODE[node]}`} />
      <span className={`w-px flex-1 ${last ? "" : RAIL_INK}`} />
    </span>
  );
}

/**
 * What the chain itself is owed, said in the words of the verbs that settle it.
 *
 * Three notes, none of which prints while the chain is sound. The wedged layers
 * are named by number in one line rather than one line each: the number is what
 * a reader withdraws or shares against, the row it belongs to wears a badge of
 * its own, and a banner per number would push the rail off the card on a chain
 * that is stuck in several places. The two debts below it are not blockages at
 * all: they are work the next write finishes by itself, so they read as notes
 * rather than as warnings.
 */
function ChainNotices({
  wedged,
  repairPending,
  linkPending,
}: {
  wedged: number[];
  repairPending: boolean;
  linkPending: boolean;
}): ReactElement | null {
  if (wedged.length === 0 && !repairPending && !linkPending) {
    return null;
  }
  return (
    <div className="flex flex-col gap-1 text-sm">
      {wedged.length > 0 && (
        <p className="rounded bg-amber-50 px-3 py-2 text-amber-900 dark:bg-amber-950 dark:text-amber-200">
          {`Stack wedged by ${wedged
            .map((number) => `#${String(number)}`)
            .join(", ")} - withdraw ${
            wedged.length === 1 ? "it" : "them"
          } or share again to repair the chain.`}
        </p>
      )}
      {repairPending && (
        <p className="text-caption text-slate-500 dark:text-slate-400">
          Repair pending - the next share or withdraw finishes it.
        </p>
      )}
      {linkPending && (
        <p className="text-caption text-slate-500 dark:text-slate-400">
          Stack link pending - the next share or status check finishes it.
        </p>
      )}
    </div>
  );
}

/**
 * Merged share branches kept on the forge because a pull request is still
 * based on them. Shown whatever the domain's sharing policy is now: a branch
 * kept before a switch to direct sharing is still there.
 */
function KeptBranchNotices({
  kept,
}: {
  kept: KeptBranch[];
}): ReactElement | null {
  if (kept.length === 0) {
    return null;
  }
  return (
    <div className="flex flex-col gap-1 text-sm">
      {kept.map((branch) => (
        <div
          key={branch.branch}
          className="rounded bg-amber-50 px-3 py-2 text-amber-900 dark:bg-amber-950 dark:text-amber-200"
        >
          <p>{branch.message}</p>
          {/* A refused delete's sentence already holds the forge's reason. */}
          {branch.reason !== null && branch.kind !== "delete_refused" && (
            <p className="text-caption break-words opacity-80">
              {branch.reason}
            </p>
          )}
        </div>
      ))}
    </div>
  );
}

/**
 * Which face a proposal's standing wears. Anything unrecognized stays plain.
 *
 * Named apart from `primitives.tsx`'s exported `statusVariant`, which this file
 * imports from: that one maps an engram's lifecycle status and these are a
 * proposal's four states, and two different tables under one name in one module
 * is a trap for whoever edits this next.
 */
function proposalStatusVariant(status: string): ChipVariant {
  if (status === "merged") {
    return "positive";
  }
  if (status === "declined" || status === "withdrawn") {
    return "retired";
  }
  return "neutral";
}

/**
 * Which face a review's verdict wears.
 *
 * Changes requested is the caution amber rather than the alert red: it is the
 * reviewer asking for something, which is how review works, not a failure.
 */
function reviewVariant(state: string): ChipVariant {
  if (state === "approved") {
    return "positive";
  }
  return state === "changes_requested" ? "caution" : "neutral";
}

function ProposalRow({
  domain,
  proposal,
  heading,
  first,
  rail,
  wedged,
  position,
  layersAbove,
}: {
  domain: string;
  proposal: SyncProposal;
  /** The card's heading, which takes the focus when this row leaves. */
  heading: RefObject<HTMLElement | null>;
  /** Whether this is the head of the rail, which has no line above its node. */
  first: boolean;
  /** Whether there is a chain to draw at all: a direct domain has none. */
  rail: boolean;
  /** Whether the chain is stuck behind this one. */
  wedged: boolean;
  /** `[layer, open layers]`, 1-based, or null when there is no chain to name. */
  position: [number, number] | null;
  /** How many open layers a withdraw here would re-base. */
  layersAbove: number;
}): ReactElement {
  const [confirming, setConfirming] = useState(false);
  const withdrawRef = useRef<HTMLButtonElement | null>(null);
  const [expanded, setExpanded] = useState(false);
  const [problem, setProblem] = useState<Error | string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  return (
    <li className={`flex py-1 text-sm ${rail ? "gap-3" : ""}`}>
      {rail && (
        <Rail
          first={first}
          node={proposal.status === "open" ? "open" : "closed"}
        />
      )}
      <div className="flex min-w-0 flex-1 flex-col gap-1">
        <div className="flex flex-wrap items-center gap-2">
          {/* The number first, the way a proposal is referred to everywhere
              else: it is what a share, a withdraw and a review thread are all
              addressed by. */}
          <span className="font-mono text-caption text-slate-500 dark:text-slate-400">
            #{String(proposal.number)}
          </span>
          {isWebAddress(proposal.url) ? (
            <a
              href={proposal.url}
              target="_blank"
              rel="noreferrer"
              className="font-medium underline underline-offset-2 hover:no-underline"
            >
              {proposal.title}
            </a>
          ) : (
            // The title is still worth reading; the link is not worth having.
            <span className="font-medium">{proposal.title}</span>
          )}
          {/* Whose layer this is, where the report says so. Muted and beside
              the title rather than in the standing at the far end: on a chain
              that several people share into, the author belongs to the layer's
              name rather than to its state, and a record that names nobody -
              anything shared before this was recorded, or by a credential with
              no login - draws nothing at all rather than a gap. */}
          {proposal.authorLogin !== null && (
            <span className="text-caption text-slate-500 dark:text-slate-400">
              {`@${proposal.authorLogin}`}
            </span>
          )}
          {/* Where this one stands, pushed to the far end of the row: the rail
              says the order, and this side says the standing. */}
          <span className="flex flex-wrap items-center gap-2 max-sm:w-full sm:ml-auto">
            {position !== null && (
              <span className="text-caption text-slate-500 dark:text-slate-400">
                layer {String(position[0])} of {String(position[1])}
              </span>
            )}
            {/* The chain is stuck behind this one, said on the row it is
                about rather than only in the banner above the rail. */}
            {wedged && <Chip variant="caution">wedged</Chip>}
            <Chip variant={proposalStatusVariant(proposal.status)}>
              {proposal.status}
            </Chip>
            {proposal.reviewState !== null && (
              <Chip variant={reviewVariant(proposal.reviewState)}>
                {/* The wire's underscores are a key, not a word somebody
                    reads. */}
                {proposal.reviewState.replaceAll("_", " ")}
              </Chip>
            )}
            {/* Only on the open list, and only when a reviewer actually moved
                the branch: it is the one fact that has to reach somebody
                before they share into this proposal again. */}
            {proposal.amendedUpstream && (
              <Chip variant="caution">amended upstream</Chip>
            )}
            {/* Secondary: withdrawing is the exception, and the row's own
                subject is the proposal rather than the button. */}
            <button
              ref={withdrawRef}
              type="button"
              onClick={() => {
                setProblem(null);
                setNotice(null);
                setConfirming(true);
              }}
              className={BUTTON.secondary}
            >
              Withdraw
            </button>
          </span>
        </div>

        {proposal.feedback.length > 0 && (
          <button
            type="button"
            aria-expanded={expanded}
            onClick={() => {
              setExpanded((open) => !open);
            }}
            className="self-start text-caption text-slate-500 underline underline-offset-2 hover:no-underline dark:text-slate-400"
          >
            {expanded
              ? "Hide feedback"
              : `Show feedback (${String(proposal.feedback.length)})`}
          </button>
        )}
        {expanded && (
          <ul className="flex flex-col gap-2 border-l-2 border-slate-200 pl-3 dark:border-slate-700">
            {proposal.feedback.map((item, index) => (
              // Keyed by position as well as instant: two comments can share a
              // timestamp, and the list arrives whole and is never reordered.
              <li key={`${String(index)}-${item.submittedAt ?? ""}`}>
                <p className="flex flex-wrap items-baseline gap-2">
                  <span className="font-medium">{item.author}</span>
                  {item.path !== null && (
                    <span className="font-mono text-caption text-slate-500 dark:text-slate-400">
                      {item.line === null
                        ? item.path
                        : `${item.path}:${String(item.line)}`}
                    </span>
                  )}
                </p>
                {/* Verbatim, wrapping preserved: a review body is somebody's
                  own paragraphs, and reflowing them loses the code and the
                  lists people write reviews in. */}
                <p className="whitespace-pre-wrap">{item.body}</p>
              </li>
            ))}
          </ul>
        )}

        {problem !== null && (
          <ProblemNotice
            error={problem}
            className="rounded bg-red-50 px-3 py-2 text-sm text-red-800 dark:bg-red-950 dark:text-red-200"
          />
        )}

        {/* What a withdraw that landed could not do. Not a refusal - the
          proposal is closed - so it is announced politely rather than as an
          alert, and it lands here for the same reason a refusal does: the
          dialog is gone by the time there is anything to say. */}
        {notice !== null && (
          <p
            role="status"
            className="rounded bg-amber-50 px-3 py-2 text-sm text-amber-900 dark:bg-amber-950 dark:text-amber-200"
          >
            {notice}
          </p>
        )}

        {confirming && (
          <WithdrawProposalDialog
            opener={withdrawRef}
            otherwise={heading}
            domain={domain}
            proposal={proposal}
            layersAbove={layersAbove}
            onClose={() => {
              setConfirming(false);
            }}
            onNotice={setNotice}
            onProblem={(failure) => {
              // The dialog closes with the refusal, so the message lands on the
              // row: an open dialog `aria-hidden`s the page behind it, and an
              // alert under one reaches nothing that reads the screen.
              setConfirming(false);
              setProblem(failure);
            }}
          />
        )}
      </div>
    </li>
  );
}
