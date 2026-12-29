/** The checkbox above a list of domains that selects all of them at once. */

import type { ReactElement } from "react";
import { useEffect, useRef } from "react";

import { BOX } from "./TakeoverLine";
import { FOCUS_RING } from "./primitives";

export function SelectAll({
  domains,
  selected,
  onSelect,
}: {
  domains: string[];
  selected: readonly string[];
  onSelect: (on: boolean) => void;
}): ReactElement {
  const box = useRef<HTMLInputElement>(null);
  const count = domains.filter((domain) => selected.includes(domain)).length;
  const all = count === domains.length;
  const some = count > 0 && !all;
  useEffect(() => {
    if (box.current) {
      box.current.indeterminate = some;
    }
  }, [some]);
  return (
    <label className="flex items-center gap-3 text-sm">
      <input
        ref={box}
        type="checkbox"
        checked={all}
        onChange={(event) => {
          onSelect(event.target.checked);
        }}
        className={`${BOX} ${FOCUS_RING}`}
      />
      Select all
    </label>
  );
}
