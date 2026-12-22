/**
 * The last question before several Reflections move away from one old server:
 * its address is typed once for all of its domains.
 *
 * The server never sees what was typed, so it is compared here, the way a
 * person expects (`homeKey`). The text goes with the form, and the form goes
 * when the selection needs a new check.
 */

import type { ReactElement } from "react";
import { useId, useState } from "react";

import { homeKey } from "../api/reflectionTakeover";
import { plural } from "../format";
import { BUTTON, FIELD } from "./primitives";

export function TakeoverConfirm({
  home,
  domains,
  onConfirm,
}: {
  home: string;
  domains: string[];
  onConfirm: () => void;
}): ReactElement {
  const id = useId();
  const [typed, setTyped] = useState("");
  const matches = homeKey(typed) === homeKey(home);
  return (
    <form
      aria-label={`Old server ${home}`}
      onSubmit={(event) => {
        event.preventDefault();
        if (matches) {
          onConfirm();
        }
      }}
      className="flex flex-col items-start gap-2 text-sm"
    >
      <p id={`${id}-domains`} className="wrap-anywhere">
        {`${plural(domains.length, "domain", "domains")}: ${domains.join(", ")}`}
      </p>
      <label
        htmlFor={`${id}-typed`}
        className="wrap-anywhere text-slate-600 dark:text-slate-400"
      >
        Type{" "}
        <code className="rounded bg-slate-100 px-1 font-mono dark:bg-slate-800">
          {home}
        </code>{" "}
        to confirm
      </label>
      <div className="flex w-full flex-wrap items-center gap-2">
        <input
          id={`${id}-typed`}
          autoComplete="off"
          autoCapitalize="none"
          spellCheck={false}
          value={typed}
          onChange={(event) => {
            setTyped(event.target.value);
          }}
          className={`w-80 max-w-full ${FIELD}`}
        />
        <button
          type="submit"
          aria-disabled={!matches}
          aria-describedby={
            matches ? `${id}-domains` : `${id}-domains ${id}-blocked`
          }
          className={`${BUTTON.destructive} aria-disabled:cursor-default aria-disabled:opacity-50 aria-disabled:hover:bg-transparent dark:aria-disabled:hover:bg-transparent`}
        >
          {`Take over ${plural(domains.length, "domain", "domains")}`}
        </button>
        {!matches && (
          <span id={`${id}-blocked`} className="sr-only">
            Type the address of the old server first.
          </span>
        )}
      </div>
    </form>
  );
}
