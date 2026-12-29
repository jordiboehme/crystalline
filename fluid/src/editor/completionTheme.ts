/**
 * The completion list (the `/` menu, links, tags, categories) with the face
 * of the app's other menus: the values of the `menu-face` and `menu-row`
 * utilities and of `MENU_LABEL` (`components/menu.ts`), written out because
 * the library's own unlayered styles win over any utility class.
 */

import { EditorView } from "@codemirror/view";

export const completionTheme = EditorView.theme({
  ".cm-tooltip.cm-tooltip-autocomplete": {
    minWidth: "13rem",
    maxWidth: "calc(100vw - 1rem)",
    padding: "0.375rem",
    border: "1px solid var(--hair)",
    borderRadius: "0.75rem",
    background: "var(--raised)",
    boxShadow: "var(--pop)",
    color: "var(--ink-2)",
    fontSize: "13.5px",
    "& > ul": {
      minWidth: "0",
      maxWidth: "min(40rem, 100%)",
      maxHeight: "20rem",
      fontFamily: "inherit",
    },
    "& > ul > li": {
      display: "flex",
      alignItems: "center",
      gap: "0.625rem",
      height: "34px",
      padding: "0 0.625rem",
      borderRadius: "7px",
      lineHeight: "1.5",
    },
    "& > ul > li[aria-selected]": {
      background: "var(--sunken)",
      color: "inherit",
    },
    "& > ul > completion-section": {
      display: "block",
      padding: "0.5rem 0.625rem 0.25rem",
      border: "none",
      color: "var(--muted)",
      fontSize: "11.5px",
      fontWeight: "600",
      letterSpacing: "0.04em",
      lineHeight: "1.5",
      textTransform: "uppercase",
      opacity: "1",
    },
    // The row is a flex box, so its two texts shorten themselves.
    "& .cm-completionLabel, & .cm-completionDetail": {
      minWidth: "0",
      overflow: "hidden",
      textOverflow: "ellipsis",
    },
    "& .cm-completionDetail": {
      marginLeft: "auto",
      color: "var(--ink-3)",
      fontSize: "0.75rem",
      fontStyle: "normal",
    },
    "& .cm-completionMatchedText": {
      fontWeight: "600",
      textDecoration: "none",
    },
  },
  // A finger's row on a phone, as `menu-row` has it.
  "@media (width < 48rem)": {
    ".cm-tooltip.cm-tooltip-autocomplete > ul > li": { height: "2.75rem" },
  },
});
