/**
 * Sharing one of your own drafts: mint a link, see who is holding one, take
 * one back.
 *
 * A dialog rather than a panel, and that is a decision rather than a default.
 * The editor's right-hand column is not rendered at full width at all
 * (`EngramEditor` drops the `<aside>`), so a sharing surface that lived there
 * would simply be missing for anybody working wide. The trigger sits in the
 * editor's header row, which both widths draw, and the dialog it opens is the
 * same dialog at either measure.
 *
 * The link is readable exactly once, in the reply that mints it - only its
 * hash is stored - so this is the one moment it can be copied, and the dialog
 * says so rather than letting somebody close it and come looking for it later.
 */

import { useQuery, useQueryClient } from "@tanstack/react-query";
import { Dialog } from "radix-ui";
import type { ReactElement, RefObject } from "react";
import { useRef, useState } from "react";

import { absoluteUrl } from "../base";
import {
  draftLinksKey,
  fetchDraftLinks,
  mintDraftLink,
  revokeDraftLink,
} from "../api/draftLinks";
import { refreshAfterWrite } from "../query/refreshAfterWrite";
import { personLabel } from "../people";
import { useReturnFocus } from "../useReturnFocus";
import { BUTTON, waiting } from "./primitives";
import { ProblemNotice } from "./ProblemNotice";
import { useMutationOnce } from "../query/useMutationOnce";
import { ShownOnce } from "../screens/AdminParts";

export interface DraftLinkDialogProps {
  /** The domain the draft lives in. */
  domain: string;
  /** The domain-relative path of the caller's own draft. */
  path: string;
  /** What the focus goes back to. */
  opener?: RefObject<HTMLElement | null>;
  onClose: () => void;
}

export function DraftLinkDialog({
  domain,
  path,
  opener,
  onClose,
}: DraftLinkDialogProps): ReactElement {
  const { onCloseAutoFocus } = useReturnFocus(opener);
  const queryClient = useQueryClient();
  const create = useRef<HTMLButtonElement>(null);
  const [minted, setMinted] = useState<string | null>(null);
  const [problem, setProblem] = useState<Error | string | null>(null);

  const links = useQuery({
    queryKey: draftLinksKey(domain, path),
    queryFn: () => fetchDraftLinks(domain, path),
  });

  const refresh = (): void => {
    void refreshAfterWrite(queryClient, {
      queryKey: draftLinksKey(domain, path),
    });
  };

  const mint = useMutationOnce({
    mutationFn: () => mintDraftLink(domain, path),
    onSuccess: (made) => {
      setProblem(null);
      // Held in this component and nowhere else: the token is never readable
      // again, and putting it in the query cache would keep a live credential
      // in memory long after the dialog that showed it is gone.
      setMinted(made.token);
      refresh();
    },
    onError: (error: Error) => {
      setProblem(error);
    },
  });

  const revoke = useMutationOnce({
    mutationFn: (id: number) => revokeDraftLink(id),
    onSuccess: refresh,
    onError: (error: Error) => {
      setProblem(error);
    },
  });

  return (
    <Dialog.Root
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <Dialog.Portal>
        <Dialog.Overlay className="fixed inset-0 z-50 bg-slate-900/40" />
        <Dialog.Content
          onCloseAutoFocus={onCloseAutoFocus}
          className="fixed top-1/2 left-1/2 z-50 max-h-[calc(100dvh-2rem)] w-[min(34rem,calc(100vw-2rem))] -translate-x-1/2 -translate-y-1/2 overflow-y-auto rounded border border-slate-200 bg-white p-4 shadow-xl dark:border-slate-700 dark:bg-slate-900"
        >
          <Dialog.Title className="text-base font-semibold">
            Share this draft
          </Dialog.Title>
          <Dialog.Description className="mt-1 text-sm text-slate-600 dark:text-slate-300">
            A link opens this one draft for the first person who uses it, and
            for nobody else. They can read it; editing it is a second step they
            take themselves. You can take the link back at any time, and it ends
            when the draft is folded or discarded.
          </Dialog.Description>

          {problem && (
            <ProblemNotice
              error={problem}
              className="mt-3 rounded bg-red-50 px-2 py-1 text-sm text-red-800 dark:bg-red-950 dark:text-red-200"
            />
          )}

          {minted && (
            <div className="mt-3">
              <ShownOnce
                // A second link takes the focus as the first one did.
                key={minted}
                label="Link to this draft"
                copyLabel="Copy the link"
                value={absoluteUrl(`/draft/${minted}`)}
                onDone={() => {
                  setMinted(null);
                  create.current?.focus();
                }}
              />
            </div>
          )}

          <div className="mt-4">
            <h3 className="text-sm">Links on this draft</h3>
            {links.isPending && (
              <p className="mt-1 text-sm text-slate-500 dark:text-slate-400">
                Reading the links
              </p>
            )}
            {links.isError && (
              <ProblemNotice
                error={links.error}
                className="mt-1 text-sm text-red-700 dark:text-red-300"
              />
            )}
            {links.data?.length === 0 && !links.isError && (
              <p className="mt-1 text-sm text-slate-500 dark:text-slate-400">
                Nobody is holding a link to this draft.
              </p>
            )}
            <ul className="mt-1 flex flex-col gap-1">
              {links.data?.map((link) => (
                <li
                  key={link.id}
                  className="flex flex-wrap items-center justify-between gap-2 text-sm"
                >
                  <span title={link.grantee ?? undefined}>
                    {link.grantee
                      ? `Held by ${personLabel(link.grantee, link.grantee_display)}`
                      : "Not opened yet"}
                  </span>
                  <button
                    type="button"
                    {...waiting(revoke.isPending)}
                    onClick={() => {
                      if (revoke.isPending) return;
                      revoke.mutate(link.id);
                    }}
                    className={BUTTON.secondary}
                  >
                    Revoke
                  </button>
                </li>
              ))}
            </ul>
          </div>

          <div className="mt-4 flex justify-end gap-2">
            <button
              type="button"
              onClick={onClose}
              className={BUTTON.secondary}
            >
              Close
            </button>
            <button
              ref={create}
              type="button"
              {...waiting(mint.isPending)}
              onClick={() => {
                if (mint.isPending) return;
                mint.mutate();
              }}
              className={BUTTON.primary}
            >
              Create link
            </button>
          </div>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}

export default DraftLinkDialog;
