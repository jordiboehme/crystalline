/**
 * The question a person answers before a section's text from a domain fewer
 * people may read is shared with the page's readers on purpose. The server
 * wrote the question (who reads the page, what becomes readable, that the
 * source's name stays hidden); this dialog shows it as it is and asks for a
 * deliberate yes. Cancel, Escape and a click outside share nothing.
 */

import { useQueryClient } from "@tanstack/react-query";
import { Dialog } from "radix-ui";
import type { ReactElement, RefObject } from "react";
import { useRef } from "react";

import {
  discloseReflectionSection,
  reflectionReviewKey,
} from "../api/reflection";
import { invalidateReflection } from "../api/reflectionDomains";
import { BUTTON, waiting } from "./primitives";
import { refreshAfterWrite } from "../query/refreshAfterWrite";
import { focusSection } from "../useHashTarget";
import { useReturnFocus } from "../useReturnFocus";
import { ProblemNotice } from "./ProblemNotice";
import { useMutationOnce } from "../query/useMutationOnce";

export function DiscloseDialog({
  domain,
  path,
  section,
  question,
  basis,
  opener,
  onClose,
}: {
  domain: string;
  path: string;
  section: string;
  question: string;
  basis: string;
  /** What the focus goes back to. */
  opener: RefObject<HTMLElement | null>;
  onClose: () => void;
}): ReactElement {
  const { onCloseAutoFocus } = useReturnFocus(opener);
  // Shared text needs no question any more, so the button that opened this
  // goes away with the next read, and the focus goes to its section instead.
  const shared = useRef(false);
  const queryClient = useQueryClient();
  const share = useMutationOnce({
    mutationFn: () => discloseReflectionSection(domain, path, section, basis),
    onSuccess: () => {
      void refreshAfterWrite(queryClient, {
        queryKey: reflectionReviewKey(domain),
      });
      invalidateReflection(queryClient, domain);
      shared.current = true;
      onClose();
    },
    // A refusal stays in the dialog. When the page's readers changed since
    // the question was read (409), the review is read again, so the item
    // asks the new question the next time.
    onError: () => {
      void queryClient.invalidateQueries({
        queryKey: reflectionReviewKey(domain),
      });
    },
  });
  return (
    <Dialog.Root
      open
      onOpenChange={(next) => {
        if (!next) {
          onClose();
        }
      }}
    >
      <Dialog.Portal>
        <Dialog.Overlay className="fixed inset-0 z-50 bg-slate-900/40" />
        <Dialog.Content
          onCloseAutoFocus={(event) => {
            onCloseAutoFocus(event);
            if (shared.current) {
              focusSection(opener.current?.closest("section") ?? null);
            }
          }}
          className="fixed top-1/2 left-1/2 z-50 max-h-[calc(100dvh-2rem)] w-[min(32rem,calc(100vw-2rem))] -translate-x-1/2 -translate-y-1/2 overflow-y-auto rounded border border-slate-200 bg-white p-4 shadow-xl dark:border-slate-700 dark:bg-slate-900"
        >
          <Dialog.Title className="text-lg font-semibold">
            Share text from a domain fewer people read
          </Dialog.Title>
          <Dialog.Description className="mt-2 text-sm">
            {question}
          </Dialog.Description>
          {share.error && (
            <ProblemNotice
              error={share.error}
              className="mt-2 rounded bg-red-50 px-2 py-1 text-sm text-red-800 dark:bg-red-950 dark:text-red-200"
            />
          )}
          <div className="mt-4 flex justify-end gap-2">
            <button
              type="button"
              autoFocus
              onClick={onClose}
              className={BUTTON.secondary}
            >
              Cancel
            </button>
            <button
              type="button"
              {...waiting(share.isPending)}
              onClick={() => {
                if (share.isPending) return;
                share.mutate();
              }}
              className={BUTTON.destructive}
            >
              Share it
            </button>
          </div>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
