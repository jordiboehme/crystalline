/**
 * The two-step confirm this app uses for every destructive control: a trigger
 * that asks, a second press that means it, focus handed back to the trigger
 * on Escape or on losing the confirm without pressing it.
 *
 * Its own module because three surfaces now build on it - the members card's
 * remove, leave and transfer rows, and the domain page's danger zone - and a
 * second copy of the same machinery is exactly what this pattern exists to
 * prevent. The precedent it repeats is `Profile.tsx`'s `TokenRow`: a dialog
 * the browser owns cannot be reached by a test, styled, or dismissed by
 * keyboard the way this can.
 *
 * Things a caller can ask for beyond a plain confirm:
 *
 * * `children`, an extra control rendered between trigger and confirm that
 *   carries its own value through to `onConfirm` - the members card's
 *   "Transfer ownership" types a login name into one;
 * * `requireMatch`, a name that has to be typed exactly before the confirm
 *   will fire, for the losses no second press alone is proportionate to -
 *   unregistering a domain, or changing who may see it;
 * * `confirming`/`onConfirmingChange`, for a parent that arms the
 *   confirmation from somewhere else entirely, which is what the domain
 *   page's command palette row does. Left out, the control owns the flag
 *   itself and nothing about a caller that never passes it changes. A
 *   `disabledReason` wins over a parent's flag: the confirmation is never
 *   drawn for a disabled action;
 * * `hideTrigger`, for a caller whose own control IS the trigger - the domain
 *   policies card's select, which arms this by being changed. The confirm and
 *   the Keep press are then the whole control, and the focus that goes back
 *   when the question is given up is the caller's to hand over, since it owns
 *   what asked;
 * * `details` and `confirmBlockedReason`, for a question that needs more than
 *   a sentence: what will happen, drawn above the typed name, and why the
 *   confirm press waits while that is still being found out. The details are
 *   inside the control, so a press on something in them does not count as
 *   leaving the question;
 * * `keepLabel`, for a trigger that itself says "Keep";
 * * `harmless`, for a question about something that loses nothing: the same
 *   two steps without the red.
 */

import { focusLeft } from "../focusLeft";
import type { ReactElement, ReactNode } from "react";
import { useEffect, useId, useRef, useState } from "react";

import { BUTTON, FIELD } from "./primitives";

/**
 * Calls `over` when the mouse button is up again, and returns the way to stop.
 * A dragged link, a menu or the list of a native select can take the
 * `mouseup`; then the next move of the mouse says that no button is down.
 */
function onRelease(over: () => void): () => void {
  const moved = (event: MouseEvent) => {
    if (event.buttons === 0) over();
  };
  document.addEventListener("mouseup", over, true);
  document.addEventListener("mousemove", moved, true);
  return () => {
    document.removeEventListener("mouseup", over, true);
    document.removeEventListener("mousemove", moved, true);
  };
}

/**
 * `readOnly` is a certainty this side already holds, straight off the
 * capability probe - unlike a per-domain right, nothing is gained by
 * offering a control the client can prove is refused. A control carrying
 * this is disabled rather than removed, though, and the sentence rides along
 * as its accessible description: a door that will not open is still the
 * door, shown as one, not vanished the way a merely *derived* right's
 * absence is.
 *
 * Here rather than in one of the cards, because both of them say it and a
 * sentence the reader meets twice must not be able to drift into two.
 */
export const READ_ONLY_REASON =
  "This instance is read only, so nothing here can be changed.";

/**
 * A rename has this domain paused, so every write control on its page is
 * shown disabled rather than removed - it is a transient certainty, not a
 * right this side is guessing at, and it clears itself the moment the
 * domain listing says the rename is done.
 *
 * Shared for the reason `READ_ONLY_REASON` is: the domain page, the danger
 * zone and the backup card all say it, and a sentence met three times must
 * not be able to drift into three.
 */
export const RENAMING_REASON = "A rename of this domain is already running.";

const SHUT =
  "aria-disabled:cursor-default aria-disabled:opacity-50 aria-disabled:hover:bg-transparent dark:aria-disabled:hover:bg-transparent";

export function DestructiveAction({
  label,
  confirmLabel,
  ariaLabel,
  confirmAriaLabel,
  pending,
  disabledReason,
  describedBy,
  confirmDescribedBy,
  details,
  confirmBlockedReason,
  requireValue = false,
  requireMatch,
  hideTrigger = false,
  keepLabel = "Keep",
  harmless = false,
  confirming,
  onConfirmingChange,
  children,
  onConfirm,
}: {
  label: string;
  confirmLabel: string;
  /**
   * The trigger's accessible name, when the visible `label` alone would not
   * be unique on the page - a row's "Remove" beside every other row's own.
   * Defaults to `label`.
   */
  ariaLabel?: string;
  /** Same reason, for the confirm press. Defaults to `confirmLabel`. */
  confirmAriaLabel?: string;
  pending: boolean;
  /**
   * When set, the trigger is disabled and this is exposed as its accessible
   * description - a certainty already held, not a right this side is merely
   * guessing at, so the door is shown shut rather than removed.
   */
  disabledReason?: string | undefined;
  /** The id of what else describes the trigger, such as the last failure. */
  describedBy?: string | undefined;
  /** The id of the question, for a confirm press that says only "Move". */
  confirmDescribedBy?: string | undefined;
  /** What the confirmation shows above its field, in a block of its own. */
  details?: ReactNode;
  /**
   * When set, the confirm press waits: it is drawn disabled with this as its
   * accessible description, while the question stays open.
   */
  confirmBlockedReason?: string | undefined;
  /** Whether the confirm press needs a non-empty `value` before it may fire. */
  requireValue?: boolean;
  /**
   * The name that has to be typed before the confirm press will fire, shown
   * in code face in the field's own label. Compared exactly: no trimming and
   * no case folding, because the point of typing it is to have read it.
   */
  requireMatch?: string;
  /**
   * Whether to draw no trigger at all, because the caller's own control is
   * the one that arms this. Such a caller owns `confirming` too - there is
   * nothing left here to open the question - and owns the focus that goes
   * back to its control when the question is given up.
   */
  hideTrigger?: boolean;
  /** The press that gives the question up, where "Keep" could mean both. */
  keepLabel?: string;
  /** Whether nothing is lost, so the presses are not drawn as a danger. */
  harmless?: boolean;
  /** The confirmation's state, for a parent that arms it from elsewhere. */
  confirming?: boolean;
  /**
   * Told whenever the confirmation opens or closes, controlled or not.
   * `left` is true when it closes because the person went on to another
   * control, which then keeps the focus.
   */
  onConfirmingChange?: (confirming: boolean, left?: boolean) => void;
  /** An extra control rendered between trigger and confirm, e.g. a text field. */
  children?: (value: string, setValue: (value: string) => void) => ReactNode;
  onConfirm: (value: string) => void;
}): ReactElement {
  const [ownConfirming, setOwnConfirming] = useState(false);
  const [value, setValue] = useState("");
  const trigger = useRef<HTMLButtonElement>(null);
  const name = ariaLabel ?? label;
  const confirmName = confirmAriaLabel ?? confirmLabel;
  const reasonId = useId();
  const blockedId = useId();
  const fieldId = useId();
  // A disabled action never shows its second step, not even when a parent
  // holds `confirming` true: the door is shut, and a panel behind a shut door
  // would offer a press the trigger itself refuses.
  const open = (confirming ?? ownConfirming) && disabledReason === undefined;

  function setOpen(next: boolean, left = false) {
    // The parent hears about it either way; only an uncontrolled caller's
    // flag lives here, so a controlled one cannot end up with two answers.
    if (confirming === undefined) {
      setOwnConfirming(next);
    }
    if (left) onConfirmingChange?.(next, true);
    else onConfirmingChange?.(next);
  }

  // A press on a control further down closes this question at the mousedown,
  // the page moves up, and the mouseup lands beside the control: the press is
  // lost. So a question that a press closes waits until that press is over.
  // `mousedown` and not `pointerdown`: a tap moves the focus only with the
  // mouse events that follow it.
  const pressing = useRef(false);
  const cancelLeave = useRef<(() => void) | null>(null);
  useEffect(() => {
    if (!open) return;
    const down = (event: MouseEvent) => {
      pressing.current = true;
      // The second press of a double click on the button that asked: the focus
      // stays in the question the first one opened.
      if (
        event.detail > 1 &&
        event.target instanceof Element &&
        event.target.closest("button")
      ) {
        event.preventDefault();
      }
    };
    document.addEventListener("mousedown", down, true);
    const stop = onRelease(() => {
      pressing.current = false;
    });
    return () => {
      document.removeEventListener("mousedown", down, true);
      stop();
      pressing.current = false;
      cancelLeave.current?.();
    };
  }, [open]);

  function leaveAfterPress(box: HTMLElement) {
    cancelLeave.current?.();
    let timer: number | undefined;
    const stop = onRelease(() => {
      stop();
      // After the click, which follows the mouseup at once.
      timer = window.setTimeout(() => {
        cancelLeave.current = null;
        if (!box.contains(document.activeElement)) setOpen(false, true);
      }, 0);
    });
    cancelLeave.current = () => {
      stop();
      window.clearTimeout(timer);
      cancelLeave.current = null;
    };
  }

  // `aria-disabled`, not `disabled`, on both buttons below: `disabled` takes
  // a control out of the tab order entirely, so a keyboard user could never
  // land on it, let alone hear the reason `aria-describedby` attaches to it.
  // This repo already ruled on exactly this trade in `Layout.tsx`'s own
  // `ShareChanges` - reachable by pointer and by keyboard, says it will not
  // act, and does not, because the press is guarded as well as the face.
  const disabled = pending || disabledReason !== undefined;
  const confirmDisabled =
    pending ||
    disabledReason !== undefined ||
    confirmBlockedReason !== undefined ||
    (requireValue && value.trim() === "") ||
    (requireMatch !== undefined && value !== requireMatch);

  function abandon() {
    setOpen(false);
    setValue("");
    trigger.current?.focus();
  }

  // The safety net for every path that collapses the confirmation without
  // going through `abandon()` - a controlled parent whose mutation was
  // refused is the one that matters, since its `onError` sets the flag false
  // and has no way to reach this ref. Escape and "Keep" both already call
  // `abandon()` and focus the trigger synchronously, so by the time this
  // effect runs afterward focus is already there and the check below is a
  // no-op for them.
  //
  // The body check is the discriminator that keeps the deliberate blur path
  // honest: that path also collapses the confirmation, but BECAUSE focus
  // already moved somewhere else on purpose - stealing it back here would
  // undo that intent. When the confirm buttons unmount out from under a
  // refusal, the browser drops focus to the document body, which is exactly
  // what distinguishes "focus was lost" from "focus moved on purpose".
  //
  // The typed value goes with the closing, whichever path closed it: a
  // confirmation that re-opens pre-filled would be one press from the loss
  // it exists to slow down.
  const wasOpen = useRef(open);
  useEffect(() => {
    if (wasOpen.current && !open) {
      setValue("");
      const active = document.activeElement;
      if (active === document.body || active === null) {
        trigger.current?.focus();
      }
    }
    wasOpen.current = open;
  }, [open]);

  const described = [
    disabledReason !== undefined ? reasonId : null,
    describedBy ?? null,
  ].filter((id) => id !== null);
  // A block inside a span is no valid nesting, so the control is one too
  // where it holds details.
  const Box = details === undefined ? "span" : "div";

  return (
    <Box
      className={`${details === undefined ? "inline-flex" : "flex"} flex-wrap items-center gap-2`}
      onKeyDown={(event) => {
        if (event.key === "Escape" && open) {
          event.stopPropagation();
          abandon();
        }
        // A held key goes on into the button that gets the focus next, and a
        // repeat is no press of it.
        if (
          event.key === "Enter" &&
          event.repeat &&
          event.target instanceof HTMLButtonElement
        ) {
          event.preventDefault();
        }
      }}
      onBlur={(event) => {
        // Only when the focus actually landed somewhere the reader chose. A
        // `focusout` with no destination is what a click looks like
        // mid-flight, and taking the confirmation away there would eat the
        // second press this exists to require. Nor is a destination that is
        // out of the tab order a choice: a dialog closing behind this one
        // parks focus on a container of its own on the way out - which is
        // exactly what the command palette does to the row that armed this -
        // and that is the dialog leaving rather than the reader. Nor is an
        // ancestor of the group one (see focusLeft: Safari parks focus there
        // on a click).
        const next = event.relatedTarget;
        if (
          open &&
          next instanceof HTMLElement &&
          next.tabIndex >= 0 &&
          focusLeft(event.currentTarget, next)
        ) {
          if (pressing.current) leaveAfterPress(event.currentTarget);
          else setOpen(false, true);
        }
      }}
    >
      {!hideTrigger && (
        <button
          ref={trigger}
          type="button"
          aria-label={name}
          aria-expanded={open}
          aria-describedby={
            described.length > 0 ? described.join(" ") : undefined
          }
          aria-disabled={disabled}
          onClick={() => {
            if (disabled) {
              return;
            }
            setOpen(true);
          }}
          className={`${harmless ? BUTTON.secondary : BUTTON.destructive} ${SHUT}`}
        >
          {label}
        </button>
      )}
      {disabledReason !== undefined && (
        <span id={reasonId} className="sr-only">
          {disabledReason}
        </span>
      )}
      {open && (
        <>
          {details !== undefined && (
            <div className="min-w-0 basis-full">{details}</div>
          )}
          {requireMatch === undefined ? (
            children?.(value, setValue)
          ) : (
            <>
              <label
                htmlFor={fieldId}
                className="text-sm text-slate-600 dark:text-slate-400"
              >
                Type{" "}
                <code className="rounded bg-slate-100 px-1 font-mono dark:bg-slate-800">
                  {requireMatch}
                </code>{" "}
                to confirm
              </label>
              <input
                id={fieldId}
                autoFocus
                required
                autoComplete="off"
                value={value}
                onChange={(event) => {
                  setValue(event.target.value);
                }}
                className={`w-40 ${FIELD}`}
              />
            </>
          )}
          <button
            type="button"
            // The field, where there is one, is what the confirmation opens
            // on: a press that cannot fire yet is no place to land.
            autoFocus={children === undefined && requireMatch === undefined}
            aria-label={confirmName}
            aria-describedby={
              confirmBlockedReason !== undefined
                ? blockedId
                : confirmDescribedBy
            }
            aria-disabled={confirmDisabled}
            onClick={() => {
              if (confirmDisabled) {
                return;
              }
              setOpen(false);
              const confirmed = value;
              setValue("");
              onConfirm(confirmed);
            }}
            className={
              harmless ? `${BUTTON.primary}` : `${BUTTON.destructive} ${SHUT}`
            }
          >
            {confirmLabel}
          </button>
          {confirmBlockedReason !== undefined && (
            <span id={blockedId} className="sr-only">
              {confirmBlockedReason}
            </span>
          )}
          <button type="button" onClick={abandon} className={BUTTON.secondary}>
            {keepLabel}
          </button>
        </>
      )}
    </Box>
  );
}
