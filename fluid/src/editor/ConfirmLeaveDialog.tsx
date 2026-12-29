/**
 * The one question this editor asks before an in-app navigation.
 *
 * Close leaves; it does not save on the way. That makes a dirty buffer a fork
 * rather than a promise, and all three ways out of it are named here rather
 * than implied: keep the work, throw it away, or stay. Leaving silently was the
 * older behavior and it was the wrong shape of quiet - the text survived, but
 * in the draft store rather than in the file, and nobody was told which.
 *
 * Keeping the work leads, wears the tier that reads as the answer and takes the
 * keyboard, because a dialog that opened because something was about to be lost
 * should have the keeping answer under the first Enter. Discarding says what it
 * is and wears the destructive face: it clears the recovery draft too, so it is
 * the one answer here after which the text is genuinely gone.
 *
 * The count of what blocks the save is on screen whenever anything does, and it
 * says what Save and leave will do about it: that answer stays pressable rather
 * than being greyed out, because "this is why nothing happened" is worth more
 * than a control that cannot say why it is dead.
 *
 * Whoever stays goes on writing, so the focus goes to the text and not to the
 * button or the link that asked. Its caret is where it was. While Save and
 * leave waits for its answer the focus is on the page's heading, and a refusal
 * gives it to the text (`focusStayedText`).
 *
 * The same Radix dialog `ConflictDialog` next door uses, drawn the same way: a
 * second dialog idiom on one screen would be two answers to the same question,
 * and both of these live in the editor's own chunk already.
 */

import { Dialog } from "radix-ui";
import type { ReactElement, RefObject } from "react";

import { BUTTON } from "../components/primitives";
import type { FocusTarget } from "../useReturnFocus";
import { useReturnFocus } from "../useReturnFocus";

export interface ConfirmLeaveDialogProps {
  /** The text the question is about, which takes the focus when it closes. */
  text: RefObject<FocusTarget | null>;
  /** How many hard errors hold the save back, or zero when none do. */
  hardErrors: number;
  /**
   * Save the buffer, and leave on the server's receipt. Left out where the
   * buffer cannot be saved any more, and then the answer is not offered.
   */
  onSaveAndClose?: (() => void) | undefined;
  /** Whether a save is on its way, which leaving cannot call back. */
  saving?: boolean;
  /**
   * The question for a save that has had no answer for a long time: whether
   * the text sent is all there is to lose ("sent"), or there is newer text
   * beside it ("and-more"). "refused" is the same question after the save was
   * refused under it: only the words change, so that no button moves away
   * under a click.
   */
  unanswered?: "sent" | "and-more" | "refused" | undefined;
  /** Leave without saving, and take the recovery draft with it. */
  onDiscard: () => void;
  /** Stay here. The dialog closes and nothing else happens. */
  onKeepEditing: () => void;
}

const UNANSWERED_WORDS = {
  sent: "The save has not been answered yet. Leaving now may or may not lose your text.",
  "and-more":
    "The save has not been answered yet. Leaving now loses what you typed after it, and may or may not lose the rest.",
  refused:
    "The save was refused, so your text is not saved. Leaving now loses it.",
};

/** What the two ways out do with text that is not saved. */
function unsavedWords(saving: boolean, canSave: boolean): string {
  if (saving) {
    return [
      "A save is running and will still be written.",
      ...(canSave
        ? ["Save and leave also writes what you typed after it."]
        : []),
      "Discard changes throws away only what you typed after it.",
    ].join(" ");
  }
  return [
    "Your changes are not saved yet.",
    ...(canSave ? ["Save and leave writes them."] : []),
    "Discard changes throws them away.",
  ].join(" ");
}

export function ConfirmLeaveDialog({
  text,
  hardErrors,
  onSaveAndClose,
  saving = false,
  unanswered,
  onDiscard,
  onKeepEditing,
}: ConfirmLeaveDialogProps): ReactElement {
  const { onCloseAutoFocus, openerLeaves } = useReturnFocus(text);
  return (
    <Dialog.Root
      open
      onOpenChange={(next) => {
        if (!next) {
          // Escape and the scrim both mean "not that", which is the same
          // answer Keep editing gives.
          onKeepEditing();
        }
      }}
    >
      <Dialog.Portal>
        <Dialog.Overlay className="fixed inset-0 z-50 bg-slate-900/40" />
        <Dialog.Content
          onCloseAutoFocus={onCloseAutoFocus}
          className="fixed top-1/2 left-1/2 z-50 max-h-[calc(100dvh-2rem)] w-[min(28rem,calc(100vw-2rem))] -translate-x-1/2 -translate-y-1/2 overflow-y-auto rounded border border-slate-200 bg-white p-4 shadow-xl dark:border-slate-700 dark:bg-slate-900"
        >
          {/*
            A question rather than a statement, and deliberately not the words
            the header already carries: "Unsaved changes" is the standing line
            beside the Save button, and a dialog wearing the same phrase would
            be the same text in two places saying two different things.
          */}
          <Dialog.Title className="text-lg font-semibold">
            Leave the editor?
          </Dialog.Title>
          <Dialog.Description
            aria-live="polite"
            className="mt-1 text-sm text-slate-600 dark:text-slate-300"
          >
            {hardErrors > 0 ? (
              `${String(hardErrors)} hard ${
                hardErrors === 1 ? "error blocks" : "errors block"
              } saving, so Save and leave keeps you here with the findings. Discard changes throws them away.`
            ) : unanswered ? (
              // Every sentence of this question lies in the same cell, so that
              // a refusal under it moves no button up or down. The other ones
              // are drawn by the style sheet and are no text of the page.
              <span className="grid *:[grid-area:1/1]">
                <span>{UNANSWERED_WORDS[unanswered]}</span>
                {Object.values(UNANSWERED_WORDS).map((words) => (
                  <span
                    key={words}
                    aria-hidden="true"
                    data-words={words}
                    className="invisible before:content-[attr(data-words)]"
                  />
                ))}
              </span>
            ) : (
              unsavedWords(saving, onSaveAndClose !== undefined)
            )}
          </Dialog.Description>
          <div className="mt-4 flex flex-wrap justify-end gap-2">
            <button
              type="button"
              onClick={onKeepEditing}
              className={BUTTON.secondary}
            >
              Keep editing
            </button>
            <button
              type="button"
              onClick={onDiscard}
              className={BUTTON.destructive}
            >
              {unanswered ? "Leave now" : "Discard changes"}
            </button>
            {onSaveAndClose && (
              <button
                type="button"
                autoFocus
                onClick={() => {
                  // The page goes with the save, and a second Enter would
                  // write into the text and hold it back.
                  if (hardErrors === 0) {
                    openerLeaves();
                  }
                  onSaveAndClose();
                }}
                className={BUTTON.primary}
              >
                Save and leave
              </button>
            )}
          </div>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
