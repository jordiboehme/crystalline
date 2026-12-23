/**
 * Two texts against each other, drawn by CodeMirror's merge view: unified or
 * side by side, markdown highlighting from the editor's own language,
 * read-only, with word-level marks inside a changed chunk.
 *
 * Only behind a lazy import, on its own or through the pane that holds it:
 * the merge package is a cost the reading path never pays.
 */

import { syntaxHighlighting } from "@codemirror/language";
import { MergeView as SplitView, unifiedMergeView } from "@codemirror/merge";
import { EditorState } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import type { ReactElement } from "react";
import { useEffect, useRef } from "react";

import {
  documentLanguage,
  editorHighlight,
  editorTheme,
} from "../editor/setup";
import { useTheme } from "../theme/context";
import type { PaneLayout } from "./diffFace";
import { FOCUS_RING } from "./primitives";

/**
 * The pane's own faces for the merge classes, as tokens both schemes define in
 * index.css. The box around the view is what caps and scrolls it, so nothing
 * here sets a height.
 *
 * Every selector is written at the shape the package's own base theme uses,
 * side class and all, because that is what decides which of the two paints.
 * A plain `.cm-changedLine` lands at two classes against the base theme's
 * three (`&.cm-merge-a .cm-changedLine`) and loses every time - specificity
 * is read before precedence, and a base theme is mounted first, so raising
 * this layer would not have rescued it either. The word marks use the
 * `background` shorthand for the same reason: the base theme paints them with
 * a gradient through the shorthand, and a `background-color` longhand under
 * it is not the same property.
 */
const diffTheme = EditorView.theme({
  // The team's copy, and the chunks a unified view draws in its place.
  "&.cm-merge-a .cm-changedLine, .cm-deletedChunk": {
    backgroundColor: "var(--color-diff-removed)",
  },
  // This copy: the right-hand pane, and the whole buffer in a unified view,
  // which is the `b` side.
  "&.cm-merge-b .cm-changedLine, .cm-inlineChangedLine": {
    backgroundColor: "var(--color-diff-added)",
  },
  // In a changed line the tones alone speak: the pale markers and the link
  // color of the editor are too weak on them.
  ".cm-changedLine *, .cm-deletedLine *": { color: "inherit" },
  // Word level: a stronger tone of the line's own color. What went is struck
  // through as well, so the color is not alone in saying it.
  "&.cm-merge-a .cm-changedText, .cm-deletedChunk .cm-deletedText": {
    background: "var(--color-diff-removed-word)",
    textDecoration: "line-through",
  },
  "&.cm-merge-b .cm-changedText": {
    background: "var(--color-diff-added-word)",
  },
  // A removed line starts where every other line does (`editorTheme`).
  ".cm-deletedChunk": { paddingLeft: "0" },
  ".cm-deletedLine": { padding: "0 0.75rem" },
  // The folded lines, in the app's grey instead of the package's.
  ".cm-collapsedLines": {
    background: "var(--color-sunken)",
    color: "var(--color-ink-3)",
  },
});

function readOnly(dark: boolean) {
  return [
    EditorState.readOnly.of(true),
    EditorView.editable.of(false),
    // An engram's paragraph is one long line, so without this the pane
    // scrolls sideways for nearly every change it shows. A merge view aligns
    // its chunks with wrapping on.
    EditorView.lineWrapping,
    documentLanguage,
    syntaxHighlighting(editorHighlight),
    editorTheme(dark),
    diffTheme,
  ];
}

/** Mount the view for a face into `parent`; the returned function tears it down. */
function mountView(
  parent: HTMLElement,
  layout: PaneLayout,
  base: string,
  current: string,
  dark: boolean,
): () => void {
  if (layout === "split") {
    const view = new SplitView({
      parent,
      orientation: "a-b",
      highlightChanges: true,
      gutter: true,
      collapseUnchanged: { margin: 3, minSize: 4 },
      a: { doc: base, extensions: readOnly(dark) },
      b: { doc: current, extensions: readOnly(dark) },
    });
    return () => {
      view.destroy();
    };
  }
  const view = new EditorView({
    parent,
    state: EditorState.create({
      doc: current,
      extensions: [
        unifiedMergeView({
          original: base,
          // There is nothing to accept: a chunk is not a decision here.
          mergeControls: false,
          highlightChanges: true,
          gutter: true,
          collapseUnchanged: { margin: 3, minSize: 4 },
        }),
        ...readOnly(dark),
      ],
    }),
  });
  return () => {
    view.destroy();
  };
}

/** What stays visible above the first change. */
const ABOVE_PX = 48;

/**
 * Scroll `box` to the first change when it is not in view: the unchanged lines
 * above it are folded, but the last three can be long paragraphs.
 */
function showFirstChange(box: HTMLElement): void {
  const change = box.querySelector(".cm-deletedChunk, .cm-changedLine");
  if (change === null) {
    return;
  }
  const top = change.getBoundingClientRect().top;
  const { top: from, bottom } = box.getBoundingClientRect();
  // A change that only peeps in at the end is not in view.
  if (top > bottom - 2 * ABOVE_PX) {
    box.scrollTop += top - from - ABOVE_PX;
  }
}

export interface MergeViewProps {
  layout: PaneLayout;
  /** The text before. */
  base: string;
  /** The text after. */
  current: string;
  /** The name of the box for a screen reader. */
  label: string;
  /** The box around the view, which caps and scrolls it. */
  className?: string;
  /** Open at the first change instead of at the top. */
  atFirstChange?: boolean;
}

export function MergeView({
  layout,
  base,
  current,
  label,
  className = "",
  atFirstChange = false,
}: MergeViewProps): ReactElement {
  const dark = useTheme().resolved === "dark";
  const host = useRef<HTMLDivElement>(null);
  // Rebuilt when any of these moves, so a re-read with different text is a
  // different diff rather than a stale one.
  useEffect(() => {
    const box = host.current;
    if (box === null) {
      return undefined;
    }
    const unmount = mountView(box, layout, base, current, dark);
    if (atFirstChange) {
      showFirstChange(box);
    }
    return unmount;
  }, [layout, base, current, dark, atFirstChange]);
  return (
    <div
      ref={host}
      role="region"
      aria-label={label}
      // Reachable by keyboard, so a long diff scrolls without a mouse.
      tabIndex={0}
      className={`${className} ${FOCUS_RING}`}
    />
  );
}
