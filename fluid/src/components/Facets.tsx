/**
 * The controls that narrow a search.
 *
 * The fields and the chips are the shared ones every filtering screen uses
 * (`FilterControls`); what search adds is the two axes only it has - which
 * domains to sweep, and how the engine should rank - and the translation from a
 * control to a change the screen can write to the URL.
 *
 * Domains are chips rather than a typed list because the instance enumerates
 * them: the set on screen is every domain there is, and none of them selected
 * means all of them, which is the engine's own default rather than a shortcut.
 *
 * Below `md` all of it waits behind one button, so the results start near the
 * top of a phone. The button says how many filters are active, and the mode
 * when it is not the usual one, because both still decide what is found.
 */

import { ListFilter } from "lucide-react";
import { useId, useState } from "react";

import type { SearchMode, SearchRequest } from "../api/search";
import {
  DEFAULT_SEARCH_MODE,
  SEARCH_MODES,
  activeFilters,
  hasSearchFilters,
} from "../api/search";
import type { TagCount } from "../api/vocabulary";
import { modeName } from "../searchWords";
import {
  Chip,
  ChipRow,
  FIELD_CLASSES,
  FilterFields,
  TagChips,
} from "./FilterControls";
import { FOCUS_RING, SECONDARY_ACTION } from "./primitives";

/** How many domain chips are drawn before the rest waits behind a button. */
const MAX_VISIBLE_DOMAINS = 8;

/** What a facet change says: only the axes it names, each one whole. */
export interface FacetChange {
  domains?: string[];
  type?: string | null;
  status?: string | null;
  tags?: string[];
  after?: string | null;
  mode?: SearchMode;
}

export interface FacetsProps {
  /** The search as it stands, which is the URL. */
  request: SearchRequest;
  /** Every registered domain, for the chips. */
  domains: string[];
  /** The tags in use, commonest first, or why they are not known. */
  tags: TagCount[] | Error;
  /** Apply a change. The screen writes it to the URL; this never navigates. */
  onChange: (next: FacetChange) => void;
}

export function Facets({ request, domains, tags, onChange }: FacetsProps) {
  const [open, setOpen] = useState(false);
  const id = useId();
  const active = activeFilters(request);
  const face = [
    "Filter",
    ...(request.mode === DEFAULT_SEARCH_MODE
      ? []
      : [`${modeName(request.mode)} mode`]),
    ...(active === 0 ? [] : [`${String(active)} active`]),
  ].join(", ");
  return (
    <div className="flex flex-col items-start gap-3">
      <button
        type="button"
        aria-expanded={open}
        aria-controls={id}
        onClick={() => {
          setOpen(!open);
        }}
        className={`md:hidden ${SECONDARY_ACTION}`}
      >
        <ListFilter aria-hidden="true" size={14} strokeWidth={1.75} />
        {face}
      </button>
      <div
        id={id}
        className={`flex flex-col gap-3 ${open ? "" : "max-md:hidden"}`}
      >
        <div className="flex flex-wrap items-end gap-3">
          <ModeSelect
            mode={request.mode}
            onChange={(mode) => {
              onChange({ mode });
            }}
          />
          <FilterFields
            // Keyed by what is applied, so the fields reset to it whenever the
            // URL moves under this screen: a back button, or a shared link.
            key={`${request.type ?? ""}|${request.status ?? ""}|${request.after ?? ""}`}
            type={request.type}
            status={request.status}
            after={request.after}
            clearable={hasSearchFilters(request)}
            onApply={({ type, status, after }) => {
              onChange({ type, status, after });
            }}
            onClear={() => {
              // The query itself survives: clearing the filters widens a search
              // rather than ending it.
              onChange({
                domains: [],
                type: null,
                status: null,
                tags: [],
                after: null,
              });
            }}
          />
        </div>

        {domains.length > 0 && (
          <DomainChips
            domains={domains}
            chosen={request.domains}
            onChange={(next) => {
              onChange({ domains: next });
            }}
          />
        )}

        <TagChips
          tags={tags}
          chosen={request.tags}
          onChange={(next) => {
            onChange({ tags: next });
          }}
        />
      </div>
    </div>
  );
}

/**
 * The domains to sweep. Of a long list the first ones are drawn and every
 * chosen one, however far down it stands: a filter that is on needs the chip
 * that turns it off. The chips keep the order of the list, so choosing one
 * moves none of the others. One that is turned off stays until the list is
 * folded again, because the focus is on it.
 */
function DomainChips({
  domains,
  chosen,
  onChange,
}: {
  domains: string[];
  chosen: string[];
  onChange: (next: string[]) => void;
}) {
  const [all, setAll] = useState(false);
  const overflowing = domains.length > MAX_VISIBLE_DOMAINS;
  const [turnedOff, setTurnedOff] = useState<string[]>([]);
  const on = domains.filter(
    (name) => chosen.includes(name) || turnedOff.includes(name),
  );
  const first = domains
    .filter((name) => !on.includes(name))
    .slice(0, Math.max(0, MAX_VISIBLE_DOMAINS - on.length));
  const shown =
    all || !overflowing
      ? domains
      : domains.filter((name) => on.includes(name) || first.includes(name));
  const more = domains.length - shown.length;
  return (
    <ChipRow
      label="Domains"
      control={
        overflowing &&
        (all || more > 0) && (
          <button
            type="button"
            aria-expanded={all}
            aria-label={
              all ? "Show fewer domains" : `+${String(more)} more domains`
            }
            onClick={() => {
              setAll(!all);
              setTurnedOff([]);
            }}
            className={`rounded text-xs text-slate-500 underline underline-offset-2 hover:no-underline dark:text-slate-400 ${FOCUS_RING}`}
          >
            {all ? "Show fewer" : `+${String(more)} more`}
          </button>
        )
      }
    >
      {shown.map((name) => (
        <Chip
          key={name}
          on={chosen.includes(name)}
          onClick={() => {
            if (chosen.includes(name)) setTurnedOff([...turnedOff, name]);
            onChange(
              chosen.includes(name)
                ? chosen.filter((each) => each !== name)
                : [...chosen, name],
            );
          }}
        >
          {name}
        </Chip>
      ))}
    </ChipRow>
  );
}

/**
 * How the engine should rank.
 *
 * Hybrid is the default because it is the engine's, and picking another is a
 * claim about this query rather than a preference: title when the words are a
 * name, text when they are exact, semantic when they are a description of
 * something whose words nobody remembers.
 */
function ModeSelect({
  mode,
  onChange,
}: {
  mode: SearchMode;
  onChange: (mode: SearchMode) => void;
}) {
  return (
    <label className="flex flex-col gap-1 text-xs text-slate-500 dark:text-slate-400">
      Mode
      <select
        value={mode}
        onChange={(event) => {
          onChange(event.target.value as SearchMode);
        }}
        className={FIELD_CLASSES}
      >
        {SEARCH_MODES.map((value) => (
          <option key={value} value={value}>
            {modeName(value)}
          </option>
        ))}
      </select>
    </label>
  );
}
