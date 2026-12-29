/**
 * A new page of a domain's Reflection: a title, a folder, and the path they
 * make, said before anything is written. The page is created with its title
 * as its heading and opens in the live editor.
 *
 * A create never overwrites: the request says it is one (`create: true`,
 * core Task 17), and a path somebody already holds is refused by the
 * server in its own words.
 */

import { useQueryClient } from "@tanstack/react-query";
import { Dialog } from "radix-ui";
import type { ReactElement } from "react";
import { useId, useRef, useState } from "react";
import { useNavigate } from "react-router";

import { saveReflection } from "../api/reflection";
import { invalidateReflection } from "../api/reflectionDomains";
import { reflectionEditRoute } from "../paths";
import { pathPermalink } from "../permalink";
import { BUTTON, FIELD, Field, waiting } from "./primitives";
import { ProblemNotice } from "./ProblemNotice";
import { useKeyAnswersOnce } from "../useReturnFocus";
import { useMutationOnce } from "../query/useMutationOnce";

// eslint-disable-next-line react-refresh/only-export-components
export function newPagePath(folder: string, title: string): string {
  const stem = pathPermalink(
    folder.trim() === "" ? title : `${folder.trim()}/${title}`,
  );
  const leaf = stem.split("/").pop() ?? "";
  return leaf === "" || pathPermalink(title) === "" ? "" : `${stem}.md`;
}

export function NewReflectionDialog({
  domain,
  folder,
  onClose,
  returnFocusTo,
}: {
  domain: string;
  folder: string;
  onClose: () => void;
  /** Where the keyboard goes back to when the dialog is dismissed. */
  returnFocusTo?: HTMLElement | null;
}): ReactElement {
  useKeyAnswersOnce();
  // A create moves on to the editor; only a dismissal returns the keyboard.
  const wasCreated = useRef(false);
  const [where, setWhere] = useState(folder);
  const [title, setTitle] = useState("");
  const folderId = useId();
  const titleId = useId();
  const queryClient = useQueryClient();
  const navigate = useNavigate();
  const path = newPagePath(where, title);
  const create = useMutationOnce({
    mutationFn: () =>
      saveReflection(domain, path, `# ${title.trim()}\n`, { create: true }),
    onSuccess: () => {
      invalidateReflection(queryClient, domain);
      wasCreated.current = true;
      onClose();
      void navigate(reflectionEditRoute(domain, path));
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
            if (!wasCreated.current && returnFocusTo?.isConnected === true) {
              event.preventDefault();
              returnFocusTo.focus();
            }
          }}
          className="fixed top-1/2 left-1/2 z-50 max-h-[calc(100dvh-2rem)] w-[min(28rem,calc(100vw-2rem))] -translate-x-1/2 -translate-y-1/2 overflow-y-auto rounded border border-slate-200 bg-white p-4 shadow-xl dark:border-slate-700 dark:bg-slate-900"
        >
          <Dialog.Title className="text-lg font-semibold">
            New page
          </Dialog.Title>
          <Dialog.Description className="mt-1 text-sm text-slate-500 dark:text-slate-400">
            {path !== ""
              ? `The page will be saved as ${path}.`
              : title.trim() === ""
                ? "Give the page a title."
                : "The title needs letters or digits from a to z."}
          </Dialog.Description>
          <form
            className="mt-3 flex flex-col gap-3"
            onSubmit={(event) => {
              event.preventDefault();
              if (path !== "" && !create.isPending) {
                create.mutate();
              }
            }}
          >
            <Field id={titleId} label="Title">
              <input
                id={titleId}
                // The page opens at the address these two name.
                readOnly={create.isPending}
                value={title}
                onChange={(e) => {
                  setTitle(e.target.value);
                }}
                className={FIELD}
              />
            </Field>
            <Field id={folderId} label="Folder" helper="Optional">
              <input
                id={folderId}
                aria-describedby={`${folderId}-help`}
                readOnly={create.isPending}
                value={where}
                onChange={(e) => {
                  setWhere(e.target.value);
                }}
                className={FIELD}
              />
            </Field>
            {create.error && (
              <ProblemNotice
                error={create.error}
                className="rounded bg-red-50 px-2 py-1 text-sm text-red-800 dark:bg-red-950 dark:text-red-200"
              />
            )}
            <div className="flex justify-end gap-2">
              <button type="button" onClick={onClose} className={BUTTON.ghost}>
                Cancel
              </button>
              <button
                type="submit"
                disabled={path === ""}
                {...waiting(create.isPending)}
                className={BUTTON.primary}
              >
                Create page
              </button>
            </div>
          </form>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
