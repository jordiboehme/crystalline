/**
 * The closed row of one domain: checkbox, name, old server, one chip, one
 * short fact, and the button for the details when there are any.
 *
 * On a wide page it is one line whose columns belong to the whole list
 * (`TAKEOVER_COLUMNS`, a subgrid). On a narrow one it is two: name and chip,
 * then address and fact. With very large text (the `@max-2xs` classes) the
 * chip, the address and the fact take a line each. Long texts are cut to the eye only, and then the
 * details, which hold them in full, are offered too.
 */

import { ChevronDown, ChevronUp } from "lucide-react";
import type { ReactElement, Ref } from "react";

import { isWebAddress } from "../format";
import { Chip, FOCUS_RING, IconButton } from "./primitives";
import type { Line } from "./takeoverRowWords";

/**
 * The columns of the list, which its rows share. The chip has a fixed width,
 * so nothing moves sideways while the checks go on. The fact's column is never
 * narrower than its counts (the widths are at the fact below), so a long name
 * and a long address give way first.
 */
// eslint-disable-next-line react-refresh/only-export-components
export const TAKEOVER_COLUMNS =
  "@2xl:grid @2xl:grid-cols-[auto_fit-content(14rem)_fit-content(14rem)_8.5rem_1fr_auto] @2xl:gap-x-3";

// eslint-disable-next-line react-refresh/only-export-components
export const BOX =
  "size-3.5 shrink-0 accent-accent-600 aria-disabled:opacity-50 dark:accent-accent-400";

/** An address as the closed row shows it: https goes without saying. */
// eslint-disable-next-line react-refresh/only-export-components
export function shortAddress(home: string): string {
  return home.replace(/^https:\/\//i, "").replace(/\/+$/, "");
}

export interface LineBox {
  on: boolean;
  shut: boolean;
  /** Why it is shut, when the closed row does not say it. */
  because: string | undefined;
  onChange: (on: boolean) => void;
}

export function TakeoverLine({
  id,
  domain,
  home,
  line,
  box,
  ref,
  more,
  open,
  onOpenChange,
}: {
  /** The row's; the name is `<id>-name` and the details `<id>-details`. */
  id: string;
  domain: string;
  home: string;
  line: Line;
  /** Null for a domain that cannot be taken over at all now. */
  box: LineBox | null;
  ref: Ref<HTMLDivElement>;
  /** Whether the details hold more than this line. */
  more: boolean;
  open: boolean;
  onOpenChange: (open: boolean) => void;
}): ReactElement {
  const address = shortAddress(home);
  const { chip, fact, pullRequest, live } = line;
  const name = "flex min-h-10 min-w-0 items-center font-medium";
  const number =
    pullRequest === undefined
      ? null
      : `Pull request #${String(pullRequest.number)}`;
  return (
    <div
      ref={ref}
      className="grid grid-cols-[auto_minmax(0,1fr)_auto_2rem] items-center gap-x-3 @2xl:col-span-full @2xl:grid-cols-subgrid"
    >
      {/* The box keeps its place in a row without one. */}
      <span className="flex w-3.5">
        {box !== null && (
          <input
            id={`${id}-box`}
            type="checkbox"
            checked={box.on}
            // Still reachable while it is shut, so its reason is heard.
            aria-disabled={box.shut ? true : undefined}
            aria-describedby={[
              `${id}-home`,
              ...(fact !== null ? [`${id}-fact`] : []),
              ...(box.because !== undefined ? [`${id}-shut`] : []),
            ].join(" ")}
            onChange={(event) => {
              if (!box.shut) {
                box.onChange(event.target.checked);
              }
            }}
            className={`${BOX} ${FOCUS_RING}`}
          />
        )}
      </span>
      {box !== null ? (
        // Over the gap to the box too, so a finger hits it.
        <label htmlFor={`${id}-box`} className={`-ml-3 pl-3 ${name}`}>
          <span id={`${id}-name`} data-cut="name" className="truncate">
            {domain}
          </span>
        </label>
      ) : (
        <span className={name}>
          <span id={`${id}-name`} data-cut="name" className="truncate">
            {domain}
          </span>
        </span>
      )}
      {box?.because !== undefined && (
        <span id={`${id}-shut`} hidden>
          {box.because}
        </span>
      )}
      <span
        role={live ? "status" : undefined}
        className="col-start-3 row-start-1 flex whitespace-nowrap @max-2xs:col-span-3 @max-2xs:col-start-2 @max-2xs:row-start-2 @2xl:col-start-4"
      >
        {chip !== null && <Chip variant={chip.variant}>{chip.text}</Chip>}
        {/* A reason that comes later is announced with its step. */}
        {live && fact !== null && <span className="sr-only">{fact.text}</span>}
      </span>
      <div className="col-span-3 col-start-2 row-start-2 flex min-w-0 gap-x-3 pb-2 @max-2xs:row-start-3 @max-2xs:flex-col @2xl:contents">
        <span
          id={`${id}-home`}
          data-cut="home"
          className={`min-w-0 truncate text-slate-600 @2xl:col-start-3 @2xl:row-start-1 @2xl:max-w-none dark:text-slate-400 ${fact?.cut ? "max-w-[45%] shrink-0 @max-2xs:max-w-full" : ""}`}
        >
          <span className="sr-only">From </span>
          {address}
        </span>
        <div
          className={`flex min-w-0 gap-x-2 @max-2xs:flex-wrap @2xl:row-start-1 ${fact?.cut === false ? "shrink-0 @2xl:min-w-auto" : chip === null ? "flex-1 @2xl:min-w-91" : "flex-1 @2xl:min-w-54"} ${chip === null ? "@2xl:col-span-2 @2xl:col-start-4" : "@2xl:col-start-5"}`}
        >
          {number !== null &&
            (pullRequest?.url != null && isWebAddress(pullRequest.url) ? (
              <a
                href={pullRequest.url}
                target="_blank"
                rel="noopener noreferrer"
                className={`shrink-0 rounded underline underline-offset-[3px] hover:no-underline ${FOCUS_RING}`}
              >
                {number}
              </a>
            ) : (
              <span className="shrink-0">{number}</span>
            ))}
          {fact !== null && (
            <span
              id={`${id}-fact`}
              role={fact.alert ? "alert" : undefined}
              aria-hidden={live ? true : undefined}
              data-cut={fact.cut ? "fact" : undefined}
              className={
                fact.cut
                  ? "min-w-0 truncate"
                  : "whitespace-nowrap tabular-nums @max-2xs:whitespace-normal @2xl:min-w-54"
              }
            >
              {fact.text}
            </span>
          )}
        </div>
      </div>
      <span className="col-start-4 row-start-1 flex w-8 @2xl:col-start-6">
        {(more || open) && (
          <IconButton
            label={`Details of ${domain}`}
            icon={open ? ChevronUp : ChevronDown}
            aria-expanded={open}
            aria-controls={open ? `${id}-details` : undefined}
            onClick={() => {
              onOpenChange(!open);
            }}
          />
        )}
      </span>
    </div>
  );
}
