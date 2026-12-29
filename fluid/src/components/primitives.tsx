/**
 * The component tiers every screen draws from: exactly three button levels
 * plus a destructive variant, one icon-button shape, and one chip primitive
 * with semantic variants. Status colors are filled rather than outlined
 * because filled indicators scan faster; the mapping is guidance-shaped -
 * recommended values get semantic color, anything else is neutral, never an
 * error.
 */

import { Tooltip as TooltipPrimitive } from "radix-ui";
import type {
  ComponentPropsWithRef,
  ComponentType,
  ReactElement,
  ReactNode,
} from "react";

import { isRetired } from "../lifecycle";

/**
 * A link in chrome (breadcrumbs, sidebar, lists, rails): quiet ink, no
 * underline until the pointer is on it. Links inside rendered Markdown keep
 * the underlined prose style instead.
 */
export const CHROME_LINK =
  "text-ink-3 hover:text-ink hover:underline underline-offset-[3px]";

/** The one focus treatment, everywhere. */
export const FOCUS_RING =
  "focus-visible:ring-2 focus-visible:ring-accent-600 focus-visible:outline-none dark:focus-visible:ring-accent-400";

/** A secondary action (spec 3.1): 32px tall, a hairline border, an icon. */
export const SECONDARY_ACTION = `inline-flex h-8 items-center gap-1.5 rounded border border-slate-300 bg-white px-3 text-sm font-medium hover:bg-slate-100 aria-disabled:cursor-default aria-disabled:opacity-50 aria-disabled:hover:bg-white aria-expanded:bg-sunken dark:border-slate-700 dark:bg-transparent dark:hover:bg-slate-800 dark:aria-disabled:hover:bg-transparent ${FOCUS_RING}`;

/**
 * Room for a finger around a small text action below `md`: about 44px high,
 * with the padding taken back by the margin, so nothing beside it moves.
 */
export const PHONE_TARGET = "max-md:-my-3 max-md:py-3";

/**
 * The sidebar's rows (spec 4.4): 14px UI body in quiet ink, a sunken wash
 * under the pointer, and the current row in the accent tint. Shared by the
 * engram tree and the Reflection tree, so both modes read the same.
 */
// eslint-disable-next-line react-refresh/only-export-components
export const SIDE = {
  row: `flex min-h-8 min-w-0 items-center gap-2 rounded-[7px] px-2.5 text-sm text-ink-3 hover:bg-sunken ${FOCUS_RING}`,
  current:
    "bg-accent-tint font-medium text-accent-800 dark:text-accent-200 [&_svg]:text-accent-500 dark:[&_svg]:text-accent-300",
  icon: "shrink-0 text-faint",
  label:
    "px-2.5 pt-[18px] pb-1.5 text-[11.5px] font-semibold tracking-[0.04em] text-muted uppercase",
  // Slate-600 rather than muted in light: these sit on the sunken hover
  // wash, where slate-500 is 4.34:1, under the 4.5:1 floor.
  add: "text-slate-600 dark:text-muted",
  count: "ml-auto pl-2 text-xs text-slate-600 tabular-nums dark:text-muted",
  // A retired row: set apart by slant and a lighter ink rather than by
  // opacity, which took ink-3 down to 3.31:1. Slate-600 keeps 6.92:1 even on
  // the hover wash.
  retired: "italic [&>span]:text-slate-600 dark:[&>span]:text-muted",
};

/**
 * A block label in the engram details rail: the sidebar's small section
 * label, without the sidebar's row padding.
 */
export const RAIL_LABEL =
  "text-[11.5px] font-semibold tracking-[0.04em] text-muted uppercase";

/** The face of a button that waits, see `waiting`: no answer to the pointer. */
const WAITS =
  "aria-disabled:cursor-default aria-disabled:opacity-50 aria-disabled:hover:bg-transparent dark:aria-disabled:hover:bg-transparent";

/**
 * The filled button's two faces of being off. While it waits it keeps its
 * color, half transparent. While it is not ready it is grey, whether it is
 * `disabled` or says so with `readiness`.
 */
const PRIMARY_OFF =
  "disabled:bg-slate-200 disabled:text-slate-500 dark:disabled:bg-slate-800 dark:disabled:text-slate-500 aria-disabled:cursor-default aria-disabled:opacity-50 aria-disabled:hover:bg-accent-700 dark:aria-disabled:hover:bg-accent-400 data-off:bg-slate-200 data-off:text-slate-500 data-off:opacity-100 data-off:hover:bg-slate-200 dark:data-off:bg-slate-800 dark:data-off:text-slate-500 dark:data-off:hover:bg-slate-800";

// eslint-disable-next-line react-refresh/only-export-components
export const BUTTON = {
  primary: `rounded bg-accent-700 px-3 py-1 text-sm font-medium text-white hover:bg-accent-800 dark:bg-accent-400 dark:text-accent-950 dark:hover:bg-accent-300 ${PRIMARY_OFF} ${FOCUS_RING}`,
  secondary: `rounded border border-slate-300 px-3 py-1 text-sm hover:bg-slate-100 disabled:opacity-50 dark:border-slate-700 dark:hover:bg-slate-800 ${WAITS} ${FOCUS_RING}`,
  ghost: `rounded px-2 py-1 text-sm text-slate-600 hover:bg-slate-100 disabled:opacity-50 dark:text-slate-300 dark:hover:bg-slate-800 ${WAITS} ${FOCUS_RING}`,
  destructive: `rounded border border-red-300 px-3 py-1 text-sm text-red-700 hover:bg-red-50 disabled:opacity-50 dark:border-red-800 dark:text-red-300 dark:hover:bg-red-950 ${WAITS} ${FOCUS_RING}`,
} as const;

export type ButtonTier = keyof typeof BUTTON;

/**
 * For a button whose request runs: it says so and keeps the focus, which
 * `disabled` would drop on `body`. It stops nothing by itself: the handler,
 * and the form's `onSubmit`, return early while the request runs.
 */
// eslint-disable-next-line react-refresh/only-export-components
export function waiting(pending: boolean): { "aria-disabled"?: true } {
  return pending ? { "aria-disabled": true } : {};
}

/**
 * For a primary button that can be off for two reasons: something is still
 * missing, or its request runs. It stays focusable for both, so the handler
 * returns early here too.
 */
// eslint-disable-next-line react-refresh/only-export-components
export function readiness(
  notReady: boolean,
  pending = false,
): { "aria-disabled": boolean; "data-off"?: true } {
  return {
    "aria-disabled": notReady || pending,
    ...(notReady && !pending ? { "data-off": true } : {}),
  };
}

/**
 * A two-state toggle's two faces, for a button that carries `aria-pressed`.
 *
 * The pressed face is SELF-CONTAINED rather than accent utilities layered on
 * top of `BUTTON.ghost`, because that layering does not work and fails
 * silently. Tailwind decides same-specificity conflicts by the order the
 * utilities are emitted into the stylesheet, not by the order of names in a
 * class attribute: `.text-slate-600` is written after `.text-accent-800`, so
 * ghost's own color wins and the pressed label never turns accent. Worse,
 * ghost's `hover:bg-slate-100` is a (0,2,0) selector and beats a plain
 * `bg-accent-50` (0,1,0), so a pressed toggle under the pointer would be
 * pixel-identical to an unpressed one. The two faces therefore share only
 * the geometry and the focus ring, and every color - background, text and
 * hover, in both schemes - is declared exactly once, by exactly one of them.
 *
 * The pressed face carries a border as well as a wash, because the wash alone
 * is not a state indicator: accent-100 against a white page is 1.13:1, well
 * under the 3:1 floor for non-text UI, while the border is 3.74:1 (accent-600
 * on white) and 10.84:1 (accent-400 on slate-950). The off face reserves the
 * same border in `transparent`, so pressing changes color and nothing moves.
 */
// eslint-disable-next-line react-refresh/only-export-components
export const TOGGLE = {
  off: `${BUTTON.ghost} border border-transparent`,
  on: `rounded border border-accent-600 bg-accent-100 px-2 py-1 text-sm text-accent-900 hover:bg-accent-200 dark:border-accent-400 dark:bg-accent-900 dark:text-accent-50 dark:hover:bg-accent-800 ${FOCUS_RING}`,
} as const;

/**
 * `TOGGLE`'s two faces at `IconButton`'s size, for a two-state switch whose
 * name is its tooltip rather than its text.
 *
 * Self-contained for exactly the reason spelled out above `TOGGLE`, and doubly
 * so here: `IconButton` bakes its own `text-slate-600 hover:bg-slate-100` into
 * the element, so a pressed face passed to it through `className` would lose to
 * it in the emitted stylesheet and press silently. These are whole strings for
 * a plain button instead, and every color in them is one of the pairs `TOGGLE`
 * already carries - no new pair enters the app through this constant.
 */
// eslint-disable-next-line react-refresh/only-export-components
export const ICON_TOGGLE = {
  off: `inline-flex h-8 w-8 shrink-0 items-center justify-center rounded border border-transparent text-slate-600 hover:bg-slate-100 dark:text-slate-300 dark:hover:bg-slate-800 ${FOCUS_RING}`,
  on: `inline-flex h-8 w-8 shrink-0 items-center justify-center rounded border border-accent-600 bg-accent-100 text-accent-900 hover:bg-accent-200 dark:border-accent-400 dark:bg-accent-900 dark:text-accent-50 dark:hover:bg-accent-800 ${FOCUS_RING}`,
} as const;

/**
 * One height for every control that stands on a row beside another one, and
 * for the cells that are not controls at all.
 *
 * A row of an input, a select, a word and a handful of buttons gets a different
 * height for each from the browser. `h-8` is what the rest of the app's
 * controls stand at (`IconButton`, the filter bars), so a row reads as one line
 * rather than as six things that happen to be next to each other.
 */
export const CONTROL_HEIGHT = "h-8";

/**
 * The one text-input face: the admin forms' fields, the settings screen's, and
 * the domain dialog's.
 *
 * Width is the caller's, because that is the one thing that differs between
 * them - a login name is not as wide as a personal access token - and the rest
 * is shared to the character. Opaque rather than transparent, so a field inside
 * a dialog reads as a field rather than as a rectangle drawn on the panel.
 */
export const FIELD = `${CONTROL_HEIGHT} rounded border border-slate-300 bg-white px-2 text-sm outline-none focus-visible:ring-2 focus-visible:ring-accent-600 dark:focus-visible:ring-accent-400 dark:border-slate-700 dark:bg-slate-900`;

/**
 * One labelled field, with what the field is called kept apart from what is
 * worth knowing about it.
 *
 * The parenthetical labels used to carry - "Tags (optional, comma separated)" -
 * was help wearing a label's clothes: it made the name a reader hears longer
 * than the thing it names, and it made every label a different length for no
 * reason a reader could see. The helper is a description instead, tied on with
 * `aria-describedby` by the caller, so the name stays the word and the advice
 * still reaches a screen reader - after the name rather than inside it.
 */
export function Field({
  id,
  label,
  helper,
  children,
}: {
  id: string;
  label: string;
  helper?: string;
  children: ReactNode;
}): ReactElement {
  return (
    <div className="flex max-w-full flex-col gap-1 text-sm [&_input]:max-w-full">
      <label htmlFor={id}>{label}</label>
      {helper !== undefined && (
        <p
          id={`${id}-help`}
          className="text-caption text-slate-500 dark:text-slate-400"
        >
          {helper}
        </p>
      )}
      {children}
    </div>
  );
}

/**
 * How long the pointer has to rest on a control before it says its name.
 *
 * Long enough that crossing a row of icons on the way somewhere else says
 * nothing at all, short enough that pausing on one is answered rather than
 * waited out. The keyboard does not wait: focus opens a tooltip immediately,
 * because a control that was deliberately moved to has already been asked
 * about.
 */
const TOOLTIP_DELAY_MS = 600;

/**
 * The whole app's tooltip group, mounted once at the root.
 *
 * Once, rather than one per tooltip, for the thing only a shared group can
 * do: after one tooltip has been open, a neighbor within the skip window
 * opens instantly instead of making a reader who is scanning the row wait out
 * the delay again. Every `IconButton` and every `Tooltip` in the tree needs
 * this above it - Radix throws by name without it - so a test that mounts one
 * of those in isolation mounts this around it.
 */
export function Tooltips({ children }: { children: ReactNode }): ReactElement {
  return (
    <TooltipPrimitive.Provider delayDuration={TOOLTIP_DELAY_MS}>
      {children}
    </TooltipPrimitive.Provider>
  );
}

/**
 * The tooltip surface: a menu's face, sized for a word.
 *
 * Deliberately not `MENU_CLASSES` itself plus overrides. That constant carries
 * `min-w-48` and `p-1` because a menu is a column of rows, and a tooltip
 * holding two words is neither; overriding them from a second class string
 * would be the layering trap `TOGGLE` documents above - same specificity,
 * decided by the order Tailwind happens to emit the two utilities in. So the
 * border, the background, the radius, the shadow and the stacking are copied
 * exactly, the sizing is the tooltip's own, and nothing here is fighting
 * anything.
 */
const TOOLTIP_CLASSES =
  "text-caption z-50 max-w-64 rounded border border-slate-200 bg-white px-2 py-1 shadow-lg dark:border-slate-700 dark:bg-slate-900";

/**
 * A name for a control that has no room for one, on hover and on focus.
 *
 * No arrow: an arrow is for a surface a reader has to connect to a target
 * across distance, and this one opens under the control it names. Below by
 * default for the same reason - the row above a control is usually where the
 * page's own content is, and a label that covers what you were reading to
 * tell you what a button is called has traded down.
 *
 * The label is NOT the accessible name. `aria-label` on the control itself is
 * that, and it stays; this is the same words drawn for a pointer, tied on with
 * `aria-describedby` by Radix, so a screen reader hears the name once.
 *
 * One known edge, kept rather than fought: a control that also opens a menu -
 * the theme trigger, More actions, the toolbar's pickers - shows its tooltip
 * again the instant that menu closes. Radix returns the keyboard to the trigger
 * on dismissal, and a tooltip opens on focus with no delay, by design, because
 * a control somebody deliberately moved to has already been asked about. The
 * cure is worse than the noise: suppressing it means making every such trigger
 * carry the menu's open state into a controlled tooltip, which is state in a
 * dozen call sites to stop one label appearing a moment early. It goes as soon
 * as the pointer moves or the focus does.
 */
export function Tooltip({
  label,
  side = "bottom",
  children,
}: {
  label: string;
  side?: "top" | "right" | "bottom" | "left";
  children: ReactNode;
}): ReactElement {
  return (
    <TooltipPrimitive.Root>
      <TooltipPrimitive.Trigger asChild>{children}</TooltipPrimitive.Trigger>
      <TooltipPrimitive.Portal>
        <TooltipPrimitive.Content
          side={side}
          sideOffset={6}
          className={TOOLTIP_CLASSES}
        >
          {label}
        </TooltipPrimitive.Content>
      </TooltipPrimitive.Portal>
    </TooltipPrimitive.Root>
  );
}

/**
 * What an icon slot takes: the set the app draws from, plus the few glyphs
 * the app draws itself where that set has nothing for the verb.
 *
 * The four attributes below are every one an icon is ever handed here, so
 * this is the whole contract rather than a narrowed view of one. Written as
 * the props instead of as the icon set's own component type on purpose: that
 * type is a forwarding component, which carries a marker no plain function
 * component has, and a hand-drawn glyph that renders identically would be
 * refused for its provenance rather than for its shape.
 */
export type IconComponent = ComponentType<{
  size?: number | string;
  strokeWidth?: number | string;
  className?: string;
  "aria-hidden"?: boolean | "true" | "false";
}>;

/**
 * Every button attribute, `ref` included: a caller that has to move the
 * keyboard onto one of these - a control that replaces the control that was
 * pressed - needs the element itself, and React hands a function component's
 * `ref` through with the rest of its props.
 *
 * Every attribute except `title`, which is removed rather than merely unused.
 * It would ride `...rest` straight onto the button and draw the browser's own
 * label beside the tooltip below: one control, two surfaces, two delays, the
 * exact thing this component exists to stop. Made impossible here rather than
 * left to the discipline of every future call site.
 */
export interface IconButtonProps extends Omit<
  ComponentPropsWithRef<"button">,
  "title"
> {
  /** The accessible name; also the tooltip. Mandatory by construction. */
  label: string;
  icon: IconComponent;
}

/**
 * One icon, one name, said two ways.
 *
 * The name is `aria-label` for anything that reads the page and a `Tooltip`
 * for anything that looks at it, and there is no `title` beside them: the
 * browser's own tooltip would be a second label for the same button, drawn a
 * beat later, in a font the page does not choose. One label, one delay, one
 * surface.
 */
export function IconButton({
  label,
  icon: Icon,
  className,
  ...rest
}: IconButtonProps): ReactElement {
  return (
    <Tooltip label={label}>
      <button
        type="button"
        aria-label={label}
        className={`inline-flex h-8 w-8 shrink-0 items-center justify-center rounded text-slate-600 hover:bg-slate-100 disabled:opacity-50 dark:text-slate-300 dark:hover:bg-slate-800 ${FOCUS_RING} ${className ?? ""}`}
        {...rest}
      >
        <Icon aria-hidden="true" size={16} strokeWidth={1.75} />
      </button>
    </Tooltip>
  );
}

export type ChipVariant =
  "neutral" | "positive" | "caution" | "danger" | "retired" | "accent";

/**
 * The one table of chip faces, exported because a second surface draws from it:
 * the share dialog's change-kind badges are the same filled blocks at a
 * different geometry, and a copy of these strings there would let a palette
 * retune drift the two apart silently.
 */
// eslint-disable-next-line react-refresh/only-export-components
export const CHIP_VARIANTS: Record<ChipVariant, string> = {
  neutral: "bg-slate-100 text-slate-700 dark:bg-slate-800 dark:text-slate-300",
  // Emerald rather than the accent: this is the semantic color for a good
  // outcome, not a stand-in for the brand hue, so it stays green regardless
  // of what the accent scale is tuned to.
  positive:
    "bg-emerald-100 text-emerald-800 dark:bg-emerald-950 dark:text-emerald-300",
  caution: "bg-amber-100 text-amber-800 dark:bg-amber-950 dark:text-amber-300",
  // The face for what was refused rather than merely held back, kept apart
  // from `caution` so a reader can tell "not written because something is
  // already there" from "cannot be written at all". The alert red one shade
  // deeper, because a chip is a filled block rather than a panel: red-800 on
  // red-100 is 6.85:1 and red-200 on red-950 is 11.12:1, both clear of the
  // 4.5:1 floor for text this size.
  danger: "bg-red-100 text-red-800 dark:bg-red-950 dark:text-red-200",
  retired: "bg-slate-100 text-slate-600 dark:bg-slate-800 dark:text-slate-400",
  accent:
    "bg-accent-100 text-accent-800 dark:bg-accent-950 dark:text-accent-300",
};

export function Chip({
  variant = "neutral",
  mono = false,
  children,
}: {
  variant?: ChipVariant;
  mono?: boolean;
  children: ReactNode;
}): ReactElement {
  return (
    <span
      className={`inline-flex items-center rounded px-1.5 py-0.5 text-caption ${
        mono ? "font-mono" : ""
      } ${CHIP_VARIANTS[variant]}`}
    >
      {children}
    </span>
  );
}

const POSITIVE = new Set(["current", "stable", "implemented"]);
const CAUTION = new Set(["draft", "proposed", "idea", "poc", "open"]);

/** Which chip a lifecycle status wears. Free-form values stay neutral. */
// eslint-disable-next-line react-refresh/only-export-components
export function statusVariant(status: string): ChipVariant {
  const lowered = status.toLowerCase();
  if (POSITIVE.has(lowered)) {
    return "positive";
  }
  if (CAUTION.has(lowered)) {
    return "caution";
  }
  if (isRetired(lowered)) {
    return "retired";
  }
  return "neutral";
}
