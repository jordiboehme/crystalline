/**
 * The question a MANIFEST save asks when its text changes `domain_name`.
 *
 * Nothing has been written when this opens. Undoing puts the old name back in
 * the buffer, keeping saves the text as typed and keeps the old name as an
 * alias, renaming saves the text under the old name and then renames the
 * domain properly, which respells the links that named it. Escape and the
 * scrim only close the question: the text stays as typed and nothing is saved.
 *
 * The same Radix dialog the editor's other two questions use, drawn the same
 * way. The safe answer takes the keyboard: undoing changes nothing on disk.
 */

import { Dialog } from "radix-ui";
import type { ReactElement, RefObject } from "react";

import type { FocusTarget } from "../useReturnFocus";
import { useReturnFocus } from "../useReturnFocus";
import { BUTTON } from "./primitives";

export interface ManifestRenameDialogProps {
  /** The name the MANIFEST was loaded with. */
  from: string;
  /** The name the text says now. */
  to: string;
  /** Save when it was pressed, and nothing for Mod-S in the text. */
  opener: RefObject<HTMLElement | null>;
  /** The text, for when Save cannot take the focus back while it saves. */
  text: RefObject<FocusTarget | null>;
  /** Whether the save was asked for by Save and leave. */
  leaving: boolean;
  onUndo: () => void;
  onKeep: () => void;
  onRename: () => void;
  /** Close the question and change nothing. */
  onDismiss: () => void;
}

export function ManifestRenameDialog({
  from,
  to,
  opener,
  text,
  leaving,
  onUndo,
  onKeep,
  onRename,
  onDismiss,
}: ManifestRenameDialogProps): ReactElement {
  // On the way out the text is the opener: whoever stays goes on in it, and
  // `onKeep` leaves it, where a second press would hold the leave back.
  const { onCloseAutoFocus, openerLeaves } = useReturnFocus(
    leaving ? text : opener,
    leaving ? undefined : text,
  );
  return (
    <Dialog.Root
      open
      onOpenChange={(next) => {
        if (!next) {
          onDismiss();
        }
      }}
    >
      <Dialog.Portal>
        <Dialog.Overlay className="fixed inset-0 z-50 bg-slate-900/40" />
        <Dialog.Content
          onCloseAutoFocus={onCloseAutoFocus}
          className="fixed top-1/2 left-1/2 z-50 max-h-[calc(100dvh-2rem)] w-[min(28rem,calc(100vw-2rem))] -translate-x-1/2 -translate-y-1/2 overflow-y-auto rounded border border-slate-200 bg-white p-4 shadow-xl dark:border-slate-700 dark:bg-slate-900"
        >
          <Dialog.Title className="text-lg font-semibold">
            You changed the domain name
          </Dialog.Title>
          <Dialog.Description className="mt-1 text-sm text-slate-600 dark:text-slate-300">
            The MANIFEST now says {to} instead of {from}.
          </Dialog.Description>
          <div className="mt-4 flex flex-wrap justify-end gap-2">
            <button
              type="button"
              autoFocus
              onClick={onUndo}
              className={BUTTON.secondary}
            >
              Undo the name change
            </button>
            <button
              type="button"
              onClick={() => {
                if (leaving) {
                  openerLeaves();
                }
                onKeep();
              }}
              className={BUTTON.secondary}
            >
              Save without renaming
            </button>
            <button type="button" onClick={onRename} className={BUTTON.primary}>
              Rename the domain
            </button>
          </div>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
