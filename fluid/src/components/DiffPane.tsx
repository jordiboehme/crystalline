/**
 * Both sides of one unshared change, drawn by {@link MergeView}: a unified
 * diff by default, two panes side by side from the large breakpoint. Nothing
 * in it is a control: accepting a chunk is not a verb here, discard is per
 * file.
 *
 * Lazy-loaded through `DiffPaneLazy.tsx`: the merge package is a cost the
 * reading path never pays.
 */

import { useQuery } from "@tanstack/react-query";
import type { ReactElement } from "react";
import { useSyncExternalStore } from "react";

import type { ChangeDetail } from "../api/admin";
import { fetchChange, localChangeKey } from "../api/admin";
import { SPLIT_QUERY, kindWord, paneFace, sizeSentence } from "./diffFace";
import { MergeView } from "./MergeView";
import { ProblemNotice } from "./ProblemNotice";

/** The refusal face, the same one every other screen announces a problem in. */
const ALERT_CLASSES =
  "rounded bg-red-50 px-2 py-1 text-sm text-red-800 dark:bg-red-950 dark:text-red-200";

/** The ceiling the conflict panes have: the pane scrolls, the dialog does not grow. */
const PANE_CLASSES =
  "max-h-[60vh] overflow-auto rounded border border-slate-200 dark:border-slate-800";

function wideNow(): boolean {
  return (
    typeof window.matchMedia === "function" &&
    window.matchMedia(SPLIT_QUERY).matches
  );
}

function subscribeWide(onChange: () => void): () => void {
  if (typeof window.matchMedia !== "function") {
    return () => undefined;
  }
  const query = window.matchMedia(SPLIT_QUERY);
  query.addEventListener("change", onChange);
  return () => {
    query.removeEventListener("change", onChange);
  };
}

/**
 * The line before the editor: what happened to the file, and how big it is.
 * A change whose sizes are both absent says only what happened.
 */
function caption(detail: ChangeDetail): string {
  const word = kindWord(detail.kind);
  const sizes = sizeSentence(
    detail.kind,
    detail.sizeBefore,
    detail.sizeAfter,
  ).replace(/^(Changed|Added|Deleted), /, "");
  return sizes === word ? word : `${word}, ${sizes}`;
}

export default function DiffPane({
  domain,
  path,
  headingId,
}: {
  domain: string;
  path: string;
  headingId: string;
}): ReactElement {
  const wide = useSyncExternalStore(subscribeWide, wideNow, () => false);
  // Filed under this domain's own prefix: reading a change is a plain GET with
  // no side effect, so a bulk invalidation costs a round trip and nothing
  // else. No retry - a refusal here is immediate and final.
  const detail = useQuery({
    queryKey: localChangeKey(domain, path),
    queryFn: () => fetchChange(domain, path),
    retry: false,
  });
  const face = detail.data ? paneFace(detail.data, wide) : null;
  return (
    <section aria-labelledby={headingId} className="flex flex-col gap-2">
      {detail.error !== null && (
        <ProblemNotice error={detail.error} className={ALERT_CLASSES} />
      )}
      {/* Plain text before the editor, so a screen reader hears what it is
          about to read: the kind and the sizes. A sentence face says the same
          figures in its own words, so the caption stands only above a pane. */}
      {detail.data && face?.kind !== "sentence" && (
        <p className="text-caption text-slate-500 dark:text-slate-400">
          {caption(detail.data)}
        </p>
      )}
      {face?.kind === "sentence" && (
        <div className="flex flex-col gap-1 text-sm">
          <p>{face.text}</p>
          {face.hint !== null && (
            <code className="rounded bg-slate-100 px-1 font-mono text-xs dark:bg-slate-800">
              {face.hint.replace("<domain>", domain)}
            </code>
          )}
        </div>
      )}
      {face?.kind === "editor" && (
        <MergeView
          layout={face.layout}
          base={face.base}
          current={face.current}
          label={`Changes in ${path}`}
          className={PANE_CLASSES}
        />
      )}
    </section>
  );
}
