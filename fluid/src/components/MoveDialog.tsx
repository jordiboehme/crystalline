/**
 * The launcher's own seam for the move flow.
 *
 * The dialog primitive lives behind a lazy import in `MoveDialogBody.tsx`, so
 * an engram page that never opens "Move" never pays for Radix's dialog code.
 * `open` is always true while this is mounted; the launcher mounts it only
 * once "Move" has been clicked and unmounts it again through `onClose`.
 */

import type { ReactElement, RefObject } from "react";

import type { EngramDetail } from "../api/engram";
import { lazyPart } from "./lazyPart";

const MoveDialogBody = lazyPart(() => import("./MoveDialogBody"));

/**
 * What a move hands the page it lands on, in the navigation state: how many
 * references followed the engram there and across how many engrams. Absent
 * when none did, so an ordinary move says nothing. Declared on this seam
 * rather than in the lazy body, so the page that reads it never has to name
 * the chunk it is trying not to load.
 */
export interface MovedState {
  moved: { references: number; engrams: number };
}

export interface MoveDialogProps {
  /** What the focus goes back to: the menu's button. */
  opener?: RefObject<HTMLElement | null>;
  engram: EngramDetail;
  /** Every registered domain name, for the optional cross-domain target. */
  domains: string[];
  /** Why `domains` is empty, when their read failed. */
  domainsError?: Error | null;
  /**
   * Whether the engram's domain reviews changes before they land. A move
   * there moves the author's draft, and a draft keeps the permalink it
   * carries unless one is asked for, so the preview has to say so.
   */
  reviewing?: boolean;
  onClose: () => void;
}

export function MoveDialog(props: MoveDialogProps): ReactElement {
  return (
    <MoveDialogBody
      overlay
      fallback={
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-slate-900/40">
          <p className="rounded border border-slate-200 bg-white px-4 py-2 text-sm text-slate-600 shadow-xl dark:border-slate-700 dark:bg-slate-900 dark:text-slate-300">
            Opening the move dialog
          </p>
        </div>
      }
      {...props}
    />
  );
}
