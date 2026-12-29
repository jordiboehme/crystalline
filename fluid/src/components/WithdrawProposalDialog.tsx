/**
 * The proposals card's seam for taking a proposal back.
 *
 * The dialog itself lives behind a lazy import in
 * `WithdrawProposalDialogBody.tsx`, the way every other dialog in this app
 * does: withdrawing is the rarest thing anybody does to a proposal, and a
 * session that only looks at the card should not pay for Radix's dialog code to
 * see a row. `open` is always true while this is mounted; the row mounts it
 * once "Withdraw" has been pressed and unmounts it again through `onClose`.
 */

import type { ReactElement, RefObject } from "react";

import type { SyncProposal } from "../api/admin";
import { lazyPart } from "./lazyPart";

const WithdrawProposalDialogBody = lazyPart(
  () => import("./WithdrawProposalDialogBody"),
);

export interface WithdrawProposalDialogProps {
  /** What the focus goes back to. */
  opener?: RefObject<HTMLElement | null>;
  /** What it goes to once the work is done, as the opener leaves then. */
  otherwise?: RefObject<HTMLElement | null>;
  /** The team domain the proposal belongs to. */
  domain: string;
  /** The proposal being taken back, for its number and its title. */
  proposal: SyncProposal;
  /**
   * How many open layers sit on this one, and so how many a withdraw here
   * would re-base. Zero for the top layer and for a proposal in no chain,
   * which is the same thing as far as this dialog is concerned: nothing is
   * rebuilt, so nothing is warned about.
   */
  layersAbove: number;
  /** Leave the dialog: cancelled, dismissed, or a withdraw that landed. */
  onClose: () => void;
  /**
   * What the withdraw could not do, though it landed - handed back for the
   * reason {@link WithdrawProposalDialogProps.onProblem} is: this dialog is
   * closed by the time there is anything to say.
   */
  onNotice: (detail: string) => void;
  /**
   * A refusal in the server's own words.
   *
   * Handed back rather than drawn here, because an open dialog `aria-hidden`s
   * the page behind it: a refusal announced under one is unreachable to
   * anything reading the screen. The row closes the dialog and says it.
   */
  onProblem: (problem: Error) => void;
}

export function WithdrawProposalDialog(
  props: WithdrawProposalDialogProps,
): ReactElement {
  return (
    <WithdrawProposalDialogBody
      overlay
      fallback={
        // Plain markup rather than another Radix dialog: reaching for the
        // primitive here would defeat the point of keeping it out of this
        // chunk.
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-slate-900/40">
          <p className="rounded border border-slate-200 bg-white px-4 py-2 text-sm text-slate-600 shadow-xl dark:border-slate-700 dark:bg-slate-900 dark:text-slate-300">
            Opening the withdraw dialog
          </p>
        </div>
      }
      {...props}
    />
  );
}
